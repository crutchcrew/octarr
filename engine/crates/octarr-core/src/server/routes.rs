//! The routes the engine answers itself (`/healthz`, `/readyz`, `/metrics`) and the catch-all that
//! forwards everything else to the web process.

use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::routing::get;
use http::header::{self, HeaderMap, HeaderValue};
use http::{Response, StatusCode};
use subtle::ConstantTimeEq as _;
use tokio::sync::watch;

use super::RouteClass;
use super::policy::{self, PagePolicy};
use crate::auth::{self, Auth, Client, Session, TokenGrant};
use crate::config::{Config, Secret};
use crate::events::Streams;
use crate::metrics::{self, Registry};
use crate::net::Peer;
use crate::proxy::{self, Upstream};
use crate::supervisor::WebStatus;

/// One thing that must hold before octarr is ready, beside the web process answering. `/readyz`
/// names each in its details.
pub struct ReadyCheck {
	/// A short lower-case word, such as `database`.
	pub name: &'static str,
	pub ready: Box<dyn Fn() -> bool + Send + Sync>,
}

/// Where a page leads instead of the web process, by its path; `None` shows the page. The
/// services' registry answers it: the pages of a service that is off lead to `/apps`.
pub type PageRedirect = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// What the engine's own routes and the proxy share.
pub struct FrontDoor {
	pub config: Arc<Config>,
	/// Who may ask for what: the gate in front of everything but the health and metrics routes.
	pub auth: Auth,
	pub upstream: Upstream,
	pub registry: Registry,
	/// The web process's status, as its supervisor reports it.
	pub web: watch::Receiver<WebStatus>,
	/// What else `/readyz` waits for. Later parts add theirs, the database first.
	pub checks: Vec<ReadyCheck>,
	/// The event bus and its stream, `/api/v1/events`.
	pub streams: Streams,
	/// Asked before a page goes to the web process.
	pub pages: Option<PageRedirect>,
}

impl FrontDoor {
	fn web_ready(&self) -> bool {
		*self.web.borrow() == WebStatus::Ready
	}
}

/// The engine's routes around `services`, the routes of everything else the engine answers
/// itself; what none of them takes goes to the web process. `services` must not set a fallback of
/// its own: there is one catch-all, and it is the proxy.
///
/// Everything but `/healthz`, `/readyz` and `/metrics` is behind the gate ([`auth::gate`]): a
/// service's route is only reached by a request the gate let through, and asks who that is with
/// the extractors of [`auth`].
pub fn router(door: Arc<FrontDoor>, services: Router) -> Router {
	let gated = Router::new()
		.fallback(proxy)
		.with_state(Arc::clone(&door))
		.merge(auth::routes::routes(door.auth.clone()))
		.merge(door.streams.routes())
		.merge(services)
		.layer(axum::middleware::from_fn_with_state(
			door.auth.clone(),
			auth::gate,
		));

	Router::new()
		.route("/healthz", get(healthz))
		.route("/readyz", get(readyz))
		.route("/metrics", get(metrics))
		.with_state(door)
		.merge(gated)
}

/// The other end of the connection. A request that reached a handler without one (only a test
/// can make that) is treated as a stranger's.
fn peer(request: &Request) -> Peer {
	request
		.extensions()
		.get::<Peer>()
		.copied()
		.unwrap_or_else(|| Peer::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED)))
}

fn plain(status: StatusCode, content_type: &'static str, body: impl Into<Body>) -> Response<Body> {
	let mut response = Response::new(body.into());
	*response.status_mut() = status;
	let headers = response.headers_mut();
	headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
	headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
	response
}

/// Whether the request carries `Authorization: Bearer <token>`, compared in time that doesn't
/// depend on where the two differ.
fn bearer_matches(token: &Secret, headers: &HeaderMap) -> bool {
	let Some((scheme, sent)) = headers
		.get(header::AUTHORIZATION)
		.and_then(|value| value.to_str().ok())
		.and_then(|value| value.split_once(' '))
	else {
		return false;
	};

	scheme.eq_ignore_ascii_case("bearer")
		&& bool::from(sent.trim().as_bytes().ct_eq(token.expose().as_bytes()))
}

/// 303 to `location`, a path the registry wrote. One that is no header value leads home.
fn see_other(location: &str) -> Response<Body> {
	let mut response = plain(StatusCode::SEE_OTHER, "text/plain; charset=utf-8", "");
	response.headers_mut().insert(
		header::LOCATION,
		HeaderValue::from_str(location).unwrap_or_else(|_| HeaderValue::from_static("/")),
	);
	response
}

/// `GET /healthz`: the engine is up. It says nothing about the web process, so a container's
/// health check doesn't restart an engine that is busy restarting its child.
async fn healthz() -> Response<Body> {
	RouteClass::HEALTH.on(plain(StatusCode::OK, "text/plain; charset=utf-8", "ok\n"))
}

/// `GET /readyz`: 200 when the web process has answered and every other check holds, else 503.
/// The body says which only to a request that carries the metrics token.
async fn readyz(State(door): State<Arc<FrontDoor>>, request: Request) -> Response<Body> {
	let checks: Vec<(&str, bool)> = std::iter::once(("web", door.web_ready()))
		.chain(
			door.checks
				.iter()
				.map(|check| (check.name, (check.ready)())),
		)
		.collect();
	let ready = checks.iter().all(|(_, ready)| *ready);
	let (status, word) = if ready {
		(StatusCode::OK, "ready")
	} else {
		(StatusCode::SERVICE_UNAVAILABLE, "unavailable")
	};
	let detailed = door
		.config
		.metrics
		.token
		.as_ref()
		.is_some_and(|token| bearer_matches(token, request.headers()));

	let response = if detailed {
		// Check names are the engine's own words, so they need no escaping
		let mut body = format!("{{\"status\":\"{word}\",\"checks\":{{");

		for (index, (name, ready)) in checks.iter().enumerate() {
			let comma = if index == 0 { "" } else { "," };
			let _ = write!(body, "{comma}\"{name}\":{ready}");
		}

		body.push_str("}}\n");
		plain(status, "application/json; charset=utf-8", body)
	} else {
		plain(status, "text/plain; charset=utf-8", format!("{word}\n"))
	};

	RouteClass::HEALTH.on(response)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scrape {
	Allowed,
	/// A token is set and the request doesn't carry it.
	Unauthorized,
	/// No token is set: there is nothing here, for anyone.
	Hidden,
}

/// Who may read the metrics: whoever carries the token, and nobody when none is set. Where a
/// request came from opens nothing, because the engine cannot tell: one from a proxy on the same
/// machine arrives from loopback like a local one, and no header proves it was not forwarded.
fn scrape(token: Option<&Secret>, headers: &HeaderMap) -> Scrape {
	match token {
		Some(token) if bearer_matches(token, headers) => Scrape::Allowed,
		Some(_) => Scrape::Unauthorized,
		None => Scrape::Hidden,
	}
}

/// `GET /metrics`: every registered family in the Prometheus text format.
async fn metrics(State(door): State<Arc<FrontDoor>>, request: Request) -> Response<Body> {
	let access = scrape(door.config.metrics.token.as_ref(), request.headers());

	let response = match access {
		Scrape::Allowed => plain(
			StatusCode::OK,
			metrics::CONTENT_TYPE,
			door.registry.render(),
		),
		Scrape::Unauthorized => {
			let mut response = plain(
				StatusCode::UNAUTHORIZED,
				"text/plain; charset=utf-8",
				"Unauthorized\n",
			);
			response
				.headers_mut()
				.insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
			response
		}
		Scrape::Hidden => plain(
			StatusCode::NOT_FOUND,
			"text/plain; charset=utf-8",
			"Not found\n",
		),
	};

	RouteClass::METRICS.on(response)
}

/// Everything else: to the web process, with the client, the scheme and the user the gate settled
/// on, or the engine's own page while the web process is starting or restarting.
async fn proxy(State(door): State<Arc<FrontDoor>>, request: Request) -> Response<Body> {
	// The web process has no such routes, and must never be asked for one on a visitor's behalf
	if request.uri().path() == "/internal" || request.uri().path().starts_with("/internal/") {
		return RouteClass::WEB.on(proxy::text(StatusCode::NOT_FOUND, "Not found\n"));
	}

	// A token is the engine's alone: the web process knows nothing of tokens, so what no route
	// of the engine takes doesn't exist for one
	if request.extensions().get::<TokenGrant>().is_some() {
		return RouteClass::API.on(auth::api_not_found());
	}

	// Behind the gate, so a stranger learns nothing of which services are on
	if let Some(to) = door
		.pages
		.as_ref()
		.and_then(|pages| pages(request.uri().path()))
	{
		return RouteClass::WEB.on(see_other(&to));
	}

	if !door.web_ready() {
		return RouteClass::WEB.on(proxy::unavailable(StatusCode::SERVICE_UNAVAILABLE));
	}

	// The gate put both there. A request that came around it (only a test can make that) is
	// forwarded as a stranger's, signed out.
	let client = request.extensions().get::<Client>().cloned();
	let user = request
		.extensions()
		.get::<Session>()
		.map(|session| auth::user_header(&session.user));
	let (address, proto) = client.map_or_else(
		|| (peer(&request).to_string(), "http"),
		|client| (client.address, client.proto),
	);

	// The page writes it down, so its live regions can tell a change they missed
	let version = HeaderValue::from(door.streams.events().version());
	// A nonce for this response alone, which the page puts on what it writes inline
	let page = PagePolicy {
		nonce: policy::new_nonce(),
		dev_port: door.config.web.dev.then_some(door.config.web.port),
		style_hashes: Vec::new(),
	};
	let mut engine = vec![(proxy::EVENTS_VERSION_HEADER, version)];

	if let Some(nonce) = page
		.nonce
		.as_deref()
		.and_then(|nonce| HeaderValue::try_from(nonce).ok())
	{
		engine.push((policy::NONCE_HEADER, nonce));
	}

	let mut response = door
		.upstream
		.forward_with(request, &address, proto, user.as_deref(), &engine)
		.await;

	// The engine's own page in the web process's place (it could not be reached) has its own
	if response.extensions().get::<PagePolicy>().is_none() {
		response.extensions_mut().insert(page);
	}

	RouteClass::WEB.on(response)
}
