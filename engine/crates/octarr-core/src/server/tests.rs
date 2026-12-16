use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::routing::get;
use http_body_util::BodyExt as _;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::Notify;

use super::*;
use crate::auth::Auth;
use crate::auth::testing::{
	ENGINE_SECRET, PASSWORD, SETUP_CODE, TempDir, client, ok, options_with,
};
use crate::config::{Config, Env, Secret};
use crate::events::{StreamMetrics, Streams};
use crate::proxy::Upstream;
use crate::supervisor::WebStatus;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";
const LOOPBACK: &str = "127.0.0.1";
const STRANGER: &str = "203.0.113.9";

/// A front door whose web process is in `status`, and the sender that moves it.
struct Door {
	router: Router,
	metrics: HttpMetrics,
	registry: Registry,
	web: watch::Sender<WebStatus>,
	auth: Auth,
	_dir: TempDir,
}

async fn door(settings: &[(&str, &str)], status: WebStatus, checks: Vec<ReadyCheck>) -> Door {
	door_with(settings, status, checks, Router::new()).await
}

async fn door_with(
	settings: &[(&str, &str)],
	status: WebStatus,
	checks: Vec<ReadyCheck>,
	services: Router,
) -> Door {
	door_leading(settings, status, checks, services, None).await
}

async fn door_leading(
	settings: &[(&str, &str)],
	status: WebStatus,
	checks: Vec<ReadyCheck>,
	services: Router,
	pages: Option<PageRedirect>,
) -> Door {
	let env: Env = settings
		.iter()
		.copied()
		.chain([("OCTARR_WEB_COMMAND", "true")])
		.collect();
	let config = Config::from_env(&env, Path::new("/srv/octarr")).unwrap_or_else(|e| panic!("{e}"));
	let registry = Registry::new();
	let metrics = HttpMetrics::register(&registry).unwrap_or_else(|e| panic!("{e}"));
	let (web, receiver) = watch::channel(status);
	let upstream = Upstream::new(config.web.port, Secret::new(ENGINE_SECRET.to_owned()));
	let dir = TempDir::new();
	let options = options_with(settings);
	let events = options.events.clone();
	let auth = ok(Auth::new(dir.db().await, options).await);
	let streams = Streams::new(
		events,
		auth.clone(),
		ok(StreamMetrics::register(&registry)),
		config.events.max_streams,
	);
	let front = Arc::new(FrontDoor {
		config: Arc::new(config),
		auth: auth.clone(),
		upstream,
		registry: registry.clone(),
		web: receiver,
		checks,
		streams,
		pages,
	});

	Door {
		router: router(front, services),
		metrics,
		registry,
		web,
		auth,
		_dir: dir,
	}
}

impl Door {
	async fn ask(&self, request: http::request::Builder, from: &str) -> (Response<Body>, String) {
		let peer = Peer::new(from.parse().unwrap_or_else(|e| panic!("{e}")));
		let request = request
			.body(Body::empty())
			.unwrap_or_else(|e| panic!("{e}"));
		let response = handle(self.router.clone(), &self.metrics, peer, request).await;
		let (parts, body) = response.into_parts();
		let bytes = body
			.collect()
			.await
			.unwrap_or_else(|e| panic!("{e}"))
			.to_bytes();

		(
			Response::from_parts(parts, Body::empty()),
			String::from_utf8_lossy(&bytes).into_owned(),
		)
	}

	async fn get(&self, path: &str, from: &str) -> (Response<Body>, String) {
		self.ask(Request::get(path), from).await
	}
}

fn header<'a>(response: &'a Response<Body>, name: &str) -> Option<&'a str> {
	response.headers().get(name).and_then(|v| v.to_str().ok())
}

fn bearer(path: &str, token: &str) -> http::request::Builder {
	Request::get(path).header("authorization", format!("Bearer {token}"))
}

#[tokio::test]
async fn healthz_says_the_engine_is_up_whatever_the_web_process_does() {
	let door = door(&[], WebStatus::Down, Vec::new()).await;

	let (response, body) = door.get("/healthz", STRANGER).await;

	assert_eq!((response.status(), body.as_str()), (StatusCode::OK, "ok\n"));
	assert_eq!(header(&response, "cache-control"), Some("no-store"));
}

#[tokio::test]
async fn every_response_carries_the_security_headers() {
	let door = door(&[], WebStatus::Starting, Vec::new()).await;

	for request in [
		Request::get("/healthz"),
		Request::get("/readyz"),
		Request::get("/metrics"),
		Request::get("/any/page"),
		Request::post("/healthz"),
	] {
		let (response, _) = door.ask(request, STRANGER).await;

		assert_eq!(header(&response, "referrer-policy"), Some("same-origin"));
		assert_eq!(header(&response, "x-content-type-options"), Some("nosniff"));
		assert_eq!(header(&response, "x-frame-options"), Some("DENY"));
	}
}

#[tokio::test]
async fn the_engines_headers_replace_the_same_ones_from_a_service() {
	let services = Router::new().route(
		"/service",
		get(|| async {
			let mut response = Response::new(Body::from("served"));
			response
				.headers_mut()
				.insert("x-frame-options", HeaderValue::from_static("SAMEORIGIN"));
			response
		}),
	);
	let registry = Registry::new();
	let metrics = HttpMetrics::register(&registry).unwrap_or_else(|e| panic!("{e}"));
	let peer = Peer::new(STRANGER.parse().unwrap_or_else(|e| panic!("{e}")));
	let request = Request::get("/service")
		.body(Body::empty())
		.unwrap_or_else(|e| panic!("{e}"));

	let response = handle(services, &metrics, peer, request).await;

	let values: Vec<_> = response
		.headers()
		.get_all("x-frame-options")
		.iter()
		.collect();
	assert_eq!(values, ["DENY"]);
	assert!(
		registry
			.render()
			.contains("octarr_http_requests_total{route=\"other\",status=\"2xx\"} 1\n")
	);
}

#[tokio::test]
async fn readyz_follows_the_web_process() {
	let door = door(&[], WebStatus::Starting, Vec::new()).await;

	let (response, body) = door.get("/readyz", LOOPBACK).await;
	assert_eq!(
		(response.status(), body.as_str()),
		(StatusCode::SERVICE_UNAVAILABLE, "unavailable\n")
	);

	door.web.send_replace(WebStatus::Ready);
	let (response, body) = door.get("/readyz", LOOPBACK).await;
	assert_eq!(
		(response.status(), body.as_str()),
		(StatusCode::OK, "ready\n")
	);

	for status in [WebStatus::Down, WebStatus::Stopping] {
		door.web.send_replace(status);
		let (response, _) = door.get("/readyz", LOOPBACK).await;
		assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
	}
}

#[tokio::test]
async fn readyz_gives_details_only_for_the_metrics_token() {
	let door = door(
		&[("OCTARR_METRICS_TOKEN", TOKEN)],
		WebStatus::Ready,
		Vec::new(),
	)
	.await;

	let (response, body) = door.ask(bearer("/readyz", TOKEN), STRANGER).await;
	assert_eq!(response.status(), StatusCode::OK);
	assert_eq!(
		header(&response, "content-type"),
		Some("application/json; charset=utf-8")
	);
	assert_eq!(body, "{\"status\":\"ready\",\"checks\":{\"web\":true}}\n");

	for request in [
		Request::get("/readyz"),
		bearer("/readyz", "0123456789abcdef0123456789abcdeX"),
		Request::get("/readyz").header("authorization", TOKEN),
	] {
		let (response, body) = door.ask(request, LOOPBACK).await;

		assert_eq!(
			(response.status(), body.as_str()),
			(StatusCode::OK, "ready\n")
		);
	}
}

#[tokio::test]
async fn readyz_without_a_configured_token_never_gives_details() {
	let door = door(&[], WebStatus::Ready, Vec::new()).await;

	let (_, body) = door.ask(bearer("/readyz", ""), LOOPBACK).await;

	assert_eq!(body, "ready\n");
}

#[tokio::test]
async fn readyz_waits_for_every_other_check_too() {
	let database = Arc::new(AtomicBool::new(false));
	let check = ReadyCheck {
		name: "database",
		ready: Box::new({
			let database = Arc::clone(&database);
			move || database.load(Ordering::Relaxed)
		}),
	};
	let door = door(
		&[("OCTARR_METRICS_TOKEN", TOKEN)],
		WebStatus::Ready,
		vec![check],
	)
	.await;

	let (response, body) = door.ask(bearer("/readyz", TOKEN), STRANGER).await;
	assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
	assert_eq!(
		body,
		"{\"status\":\"unavailable\",\"checks\":{\"web\":true,\"database\":false}}\n"
	);

	database.store(true, Ordering::Relaxed);
	let (response, body) = door.ask(bearer("/readyz", TOKEN), STRANGER).await;
	assert_eq!(response.status(), StatusCode::OK);
	assert_eq!(
		body,
		"{\"status\":\"ready\",\"checks\":{\"web\":true,\"database\":true}}\n"
	);
}

#[tokio::test]
async fn metrics_without_a_token_are_there_for_nobody() {
	let door = door(&[], WebStatus::Ready, Vec::new()).await;

	// This machine included: a proxy beside the engine connects from loopback too
	for from in [LOOPBACK, "::1", "::ffff:127.0.0.1", STRANGER, "10.0.0.2"] {
		for request in [Request::get("/metrics"), bearer("/metrics", TOKEN)] {
			let (response, body) = door.ask(request, from).await;

			assert_eq!(response.status(), StatusCode::NOT_FOUND, "{from}");
			assert_eq!(header(&response, "www-authenticate"), None);
			assert!(!body.contains("octarr_"), "{body}");
		}
	}
}

#[tokio::test]
async fn metrics_with_a_token_need_it_from_everyone() {
	let door = door(
		&[("OCTARR_METRICS_TOKEN", TOKEN)],
		WebStatus::Ready,
		Vec::new(),
	)
	.await;

	for from in [LOOPBACK, STRANGER] {
		let (response, body) = door.get("/metrics", from).await;
		assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{from}");
		assert_eq!(header(&response, "www-authenticate"), Some("Bearer"));
		assert!(!body.contains("octarr_"), "{body}");

		let (response, _) = door
			.ask(bearer("/metrics", "0123456789abcdef0123456789abcdeX"), from)
			.await;
		assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{from}");

		let (response, _) = door.ask(bearer("/metrics", &TOKEN[..31]), from).await;
		assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{from}");

		let (response, body) = door.ask(bearer("/metrics", TOKEN), from).await;
		assert_eq!(response.status(), StatusCode::OK, "{from}");
		assert_eq!(
			header(&response, "content-type"),
			Some("text/plain; version=0.0.4; charset=utf-8")
		);
		assert!(
			body.contains("# TYPE octarr_http_requests_total counter\n"),
			"{body}"
		);
	}

	let (response, _) = door
		.ask(
			Request::get("/metrics").header("authorization", format!("bearer {TOKEN}")),
			STRANGER,
		)
		.await;
	assert_eq!(
		response.status(),
		StatusCode::OK,
		"the scheme's case does not matter"
	);
}

#[tokio::test]
async fn a_request_for_the_web_process_gets_the_engines_page_while_it_is_down() {
	let door = door(&[], WebStatus::Starting, Vec::new()).await;

	// The one page the gate lets a visitor of a fresh install through to
	for request in [
		Request::get("/setup"),
		Request::post("/setup?from=/settings")
			.header("host", "octarr.example")
			.header("origin", "http://octarr.example"),
	] {
		let (response, body) = door.ask(request, STRANGER).await;

		assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
		assert_eq!(header(&response, "retry-after"), Some("5"));
		assert_eq!(
			header(&response, "content-type"),
			Some("text/html; charset=utf-8")
		);
		assert!(body.contains("octarr is starting"), "{body}");
		// Its one inline style is allowed by its hash, and nothing else inline is
		let style = body
			.split_once("<style>")
			.and_then(|(_, rest)| rest.split_once("</style>"))
			.map_or("", |(style, _)| style);
		let policy = header(&response, "content-security-policy").unwrap_or_default();
		assert!(
			policy.contains(&format!(
				"style-src 'self' {};",
				super::policy::hash_source(style)
			)),
			"{policy}"
		);
		assert!(policy.contains("script-src 'self';"), "{policy}");
		assert!(!policy.contains("nonce"), "{policy}");
	}
}

#[tokio::test]
async fn the_page_for_a_web_process_that_cant_be_reached_keeps_its_own_policy() {
	// Ready, with nothing listening: every forwarded request comes back as the engine's 502 page,
	// an asset's among them, which passes the gate without a session
	let door = door(&[], WebStatus::Ready, Vec::new()).await;

	for path in ["/setup", "/_astro/page.js"] {
		let (response, body) = door.get(path, STRANGER).await;
		let style = body
			.split_once("<style>")
			.and_then(|(_, rest)| rest.split_once("</style>"))
			.map_or("", |(style, _)| style);
		let policy = header(&response, "content-security-policy").unwrap_or_default();

		assert_eq!(response.status(), StatusCode::BAD_GATEWAY, "{path}");
		assert!(
			policy.contains(&format!(
				"style-src 'self' {};",
				super::policy::hash_source(style)
			)),
			"{path}: {policy}"
		);
		assert!(!policy.contains("nonce"), "{path}: {policy}");
		assert_eq!(
			header(&response, "cache-control"),
			Some("private, no-store"),
			"{path}"
		);
	}
}

#[tokio::test]
async fn requests_are_counted_by_route_class_and_status_class_never_by_path() {
	let door = door(&[], WebStatus::Starting, Vec::new()).await;

	door.get("/healthz", STRANGER).await;
	door.get("/readyz", STRANGER).await;
	door.get("/metrics", STRANGER).await;
	door.get("/setup?token=abc", STRANGER).await;
	door.get("/setup", STRANGER).await;
	door.get("/secret/path?token=abc", STRANGER).await;
	door.get("/api/secret/path?token=abc", STRANGER).await;
	door.ask(Request::post("/healthz"), STRANGER).await;

	let rendered = door.registry.render();

	for line in [
		"octarr_http_requests_total{route=\"health\",status=\"2xx\"} 1\n",
		"octarr_http_requests_total{route=\"health\",status=\"5xx\"} 1\n",
		"octarr_http_requests_total{route=\"metrics\",status=\"4xx\"} 1\n",
		"octarr_http_requests_total{route=\"web\",status=\"5xx\"} 2\n",
		// The gate's own answers count as the web process's, which they stand in front of
		"octarr_http_requests_total{route=\"web\",status=\"3xx\"} 1\n",
		"octarr_http_requests_total{route=\"web\",status=\"4xx\"} 1\n",
		"octarr_http_requests_total{route=\"other\",status=\"4xx\"} 1\n",
		"octarr_http_request_duration_seconds_count{route=\"web\",status=\"5xx\"} 2\n",
		"octarr_http_request_duration_seconds_bucket{route=\"web\",status=\"5xx\",le=\"+Inf\"} 2\n",
	] {
		assert!(rendered.contains(line), "no {line:?} in:\n{rendered}");
	}

	assert!(!rendered.contains("path"), "{rendered}");
	assert!(!rendered.contains("abc"), "{rendered}");
}

#[tokio::test]
async fn the_engines_three_routes_are_in_front_of_the_gate() {
	let door = door(&[], WebStatus::Ready, Vec::new()).await;

	// No account yet: behind the gate each of these would lead to `/setup`
	for (path, status) in [
		("/healthz", StatusCode::OK),
		("/readyz", StatusCode::OK),
		("/metrics", StatusCode::NOT_FOUND),
	] {
		let (response, _) = door.get(path, STRANGER).await;

		assert_eq!(response.status(), status, "{path}");
		assert_eq!(
			header(&response, "cache-control"),
			Some("no-store"),
			"{path}"
		);
	}

	let (response, _) = door.get("/healthz/more", STRANGER).await;
	assert_eq!(
		(response.status(), header(&response, "location")),
		(StatusCode::SEE_OTHER, Some("/setup"))
	);
}

#[tokio::test]
async fn a_fresh_install_answers_its_front_page_with_the_way_to_setup() {
	let door = door(&[], WebStatus::Starting, Vec::new()).await;

	let (response, body) = door.get("/", STRANGER).await;

	// Whatever the web process is doing: the engine knows there is no account
	assert_eq!(
		(
			response.status(),
			header(&response, "location"),
			body.as_str()
		),
		(StatusCode::SEE_OTHER, Some("/setup"), "")
	);
	assert_eq!(
		header(&response, "cache-control"),
		Some("private, no-store")
	);
}

#[tokio::test]
async fn a_services_routes_are_behind_the_gate() {
	let services = Router::new().route(
		"/api/service",
		get(|session: crate::auth::Session| async move { session.user.username }),
	);
	let door = door_with(&[], WebStatus::Ready, Vec::new(), services).await;
	let opened = match ok(door
		.auth
		.set_up(&client(STRANGER), SETUP_CODE, "alex", PASSWORD)
		.await)
	{
		Ok(opened) => opened,
		Err(failure) => panic!("{failure:?}"),
	};

	let (signed_out, body) = door.get("/api/service", STRANGER).await;
	let (signed_in, name) = door
		.ask(
			Request::get("/api/service")
				.header("cookie", format!("octarr_session={}", opened.token)),
			STRANGER,
		)
		.await;

	assert_eq!(signed_out.status(), StatusCode::UNAUTHORIZED);
	assert_eq!(
		body,
		r#"{"message":"You are signed out. Sign in and try again."}"#
	);
	assert_eq!(
		(signed_in.status(), name.as_str()),
		(StatusCode::OK, "alex")
	);
}

#[tokio::test]
async fn a_page_the_registry_turns_away_leads_where_it_says_once_signed_in() {
	let pages: PageRedirect = Arc::new(|path: &str| {
		(path == "/off" || path.starts_with("/off/")).then(|| "/apps?service=off".to_owned())
	});
	// Ready, with nothing listening: a page that was forwarded would come back as 502
	let door = door_leading(
		&[],
		WebStatus::Ready,
		Vec::new(),
		Router::new(),
		Some(pages),
	)
	.await;
	let opened = match ok(door
		.auth
		.set_up(&client(STRANGER), SETUP_CODE, "alex", PASSWORD)
		.await)
	{
		Ok(opened) => opened,
		Err(failure) => panic!("{failure:?}"),
	};
	let cookie = format!("octarr_session={}", opened.token);

	let (signed_out, _) = door.get("/off/", STRANGER).await;
	let (off, _) = door
		.ask(Request::get("/off/").header("cookie", &cookie), STRANGER)
		.await;
	let (on, _) = door
		.ask(Request::get("/on/").header("cookie", &cookie), STRANGER)
		.await;

	assert_eq!(signed_out.status(), StatusCode::SEE_OTHER);
	assert_eq!(
		header(&signed_out, "location"),
		Some("/login?next=%2Foff%2F")
	);
	assert_eq!(off.status(), StatusCode::SEE_OTHER);
	assert_eq!(header(&off, "location"), Some("/apps?service=off"));
	assert_eq!(on.status(), StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn an_internal_path_never_goes_to_the_web_process() {
	// Ready, with nothing listening: a request that was forwarded would come back as 502
	let door = door(&[], WebStatus::Ready, Vec::new()).await;

	for request in [
		Request::get("/internal/anything").header("x-octarr-engine", ENGINE_SECRET),
		Request::post("/internal/auth/nothing").header("x-octarr-engine", ENGINE_SECRET),
		Request::get("/internal").header("x-octarr-engine", ENGINE_SECRET),
		Request::get("/internal/anything"),
	] {
		let (response, body) = door.ask(request, LOOPBACK).await;

		assert_eq!(
			(response.status(), body.as_str()),
			(StatusCode::NOT_FOUND, "Not found\n")
		);
	}
}

#[test]
fn a_status_has_one_of_five_classes() {
	let class =
		|code: u16| status_class(StatusCode::from_u16(code).unwrap_or_else(|e| panic!("{e}")));

	assert_eq!(class(101), "1xx");
	assert_eq!(class(204), "2xx");
	assert_eq!(class(303), "3xx");
	assert_eq!(class(413), "4xx");
	assert_eq!(class(503), "5xx");
}

/// A listener on a free loopback port, served by `router` until it is told otherwise.
async fn listening(
	router: Router,
	drain: Duration,
) -> (
	std::net::SocketAddr,
	watch::Sender<Listening>,
	tokio::task::JoinHandle<()>,
) {
	let listener = TcpListener::bind((LOOPBACK, 0))
		.await
		.unwrap_or_else(|e| panic!("{e}"));
	let address = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
	let metrics = HttpMetrics::register(&Registry::new()).unwrap_or_else(|e| panic!("{e}"));
	let (shutdown, receiver) = watch::channel(Listening::Open);
	let served = tokio::spawn(serve(listener, router, metrics, receiver, drain));

	(address, shutdown, served)
}

/// A route that says it started, then waits to be let go.
fn held(started: &Arc<Notify>, release: &Arc<Notify>) -> Router {
	let started = Arc::clone(started);
	let release = Arc::clone(release);

	Router::new().route(
		"/held",
		get(move || {
			let started = Arc::clone(&started);
			let release = Arc::clone(&release);

			async move {
				started.notify_one();
				release.notified().await;
				"done"
			}
		}),
	)
}

async fn read_to_end(stream: &mut TcpStream) -> String {
	let mut answer = Vec::new();
	let _ = stream.read_to_end(&mut answer).await;

	String::from_utf8_lossy(&answer).into_owned()
}

#[tokio::test]
async fn a_shutdown_lets_a_request_in_flight_finish_and_takes_no_new_one() {
	let started = Arc::new(Notify::new());
	let release = Arc::new(Notify::new());
	let (address, shutdown, served) =
		listening(held(&started, &release), Duration::from_secs(60)).await;

	let mut stream = TcpStream::connect(address)
		.await
		.unwrap_or_else(|e| panic!("{e}"));
	stream
		.write_all(b"GET /held HTTP/1.1\r\nhost: octarr\r\n\r\n")
		.await
		.unwrap_or_else(|e| panic!("{e}"));
	started.notified().await;

	shutdown.send_replace(Listening::Draining);

	// The listener is closed once the port refuses a connection; the request is still open
	while TcpStream::connect(address).await.is_ok() {
		tokio::task::yield_now().await;
	}

	assert!(!served.is_finished());

	release.notify_one();
	let answer = read_to_end(&mut stream).await;

	assert!(answer.starts_with("HTTP/1.1 200 OK\r\n"), "{answer}");
	assert!(answer.ends_with("done"), "{answer}");
	assert!(answer.contains("x-frame-options: DENY\r\n"), "{answer}");
	served.await.unwrap_or_else(|e| panic!("{e}"));
}

#[tokio::test(start_paused = true)]
async fn a_request_that_outlives_the_drain_is_closed() {
	let started = Arc::new(Notify::new());
	let release = Arc::new(Notify::new());
	let (address, shutdown, served) =
		listening(held(&started, &release), Duration::from_secs(10)).await;

	let mut stream = TcpStream::connect(address)
		.await
		.unwrap_or_else(|e| panic!("{e}"));
	stream
		.write_all(b"GET /held HTTP/1.1\r\nhost: octarr\r\n\r\n")
		.await
		.unwrap_or_else(|e| panic!("{e}"));
	started.notified().await;

	let before = tokio::time::Instant::now();
	shutdown.send_replace(Listening::Draining);
	served.await.unwrap_or_else(|e| panic!("{e}"));

	// Nobody let the request go: the drain ran its ten seconds on the paused clock, then closed it
	assert_eq!(before.elapsed(), Duration::from_secs(10));
	assert_eq!(read_to_end(&mut stream).await, "");
}

#[tokio::test]
async fn an_idle_connection_does_not_hold_a_shutdown_up() {
	let (address, shutdown, served) = listening(Router::new(), Duration::from_secs(60)).await;
	let mut stream = TcpStream::connect(address)
		.await
		.unwrap_or_else(|e| panic!("{e}"));
	stream
		.write_all(b"GET / HTTP/1.1\r\nhost: octarr\r\n\r\n")
		.await
		.unwrap_or_else(|e| panic!("{e}"));
	let mut first = [0_u8; 12];
	stream
		.read_exact(&mut first)
		.await
		.unwrap_or_else(|e| panic!("{e}"));
	assert_eq!(&first, b"HTTP/1.1 404");

	// The connection is kept alive with nothing on it
	shutdown.send_replace(Listening::Draining);

	served.await.unwrap_or_else(|e| panic!("{e}"));
}

/// Says so when it is dropped: the handler that holds one will not be polled again.
struct Gone(Arc<AtomicBool>);

impl Drop for Gone {
	fn drop(&mut self) {
		self.0.store(true, Ordering::SeqCst);
	}
}

#[tokio::test(start_paused = true)]
async fn told_to_close_the_listener_returns_only_once_the_open_requests_are_gone() {
	let started = Arc::new(Notify::new());
	let gone = Arc::new(AtomicBool::new(false));
	let never_ends = Router::new().route(
		"/held",
		get({
			let started = Arc::clone(&started);
			let gone = Arc::clone(&gone);

			move || {
				let started = Arc::clone(&started);
				let held = Gone(Arc::clone(&gone));

				async move {
					started.notify_one();
					std::future::pending::<()>().await;
					drop(held);
				}
			}
		}),
	);
	let (address, shutdown, served) = listening(never_ends, Duration::from_secs(60)).await;
	let mut stream = TcpStream::connect(address)
		.await
		.unwrap_or_else(|e| panic!("{e}"));
	stream
		.write_all(b"GET /held HTTP/1.1\r\nhost: octarr\r\n\r\n")
		.await
		.unwrap_or_else(|e| panic!("{e}"));
	started.notified().await;

	let before = tokio::time::Instant::now();
	shutdown.send_replace(Listening::Draining);
	shutdown.send_replace(Listening::Closing);
	served.await.unwrap_or_else(|e| panic!("{e}"));

	// Not after the drain's minute, and not with the request still on its way out: whoever waited
	// for the listener may now stop what the request was using
	assert!(before.elapsed() < Duration::from_secs(60));
	assert!(gone.load(Ordering::SeqCst));
	assert_eq!(read_to_end(&mut stream).await, "");
}
