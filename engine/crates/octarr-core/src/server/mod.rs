//! The public listener: accepts connections, serves them with HTTP/1.1 or HTTP/2, and on shutdown
//! stops accepting and lets the requests it has finish, within a bound.
//!
//! Every response leaves through [`handle`], whoever made it: the engine's own routes, a service's,
//! or the web process behind the proxy. That is where the security headers go on and where the
//! request is counted.

pub mod policy;
mod routes;

use std::convert::Infallible;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use http::header::{HeaderMap, HeaderName, HeaderValue};
use http::{Request, Response, StatusCode};
use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto;
use hyper_util::server::graceful::{GracefulShutdown, Watcher};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tower::ServiceExt as _;

use crate::log;
use crate::metrics::{Counter, DURATION_BUCKETS, Histogram, RegisterError, Registry};
use crate::net::Peer;

pub use routes::{FrontDoor, PageRedirect, ReadyCheck, router};

/// What the engine puts on every response, replacing the same header from the web process. The
/// web process sets none of them itself.
///
/// The Content-Security-Policy is not among them: it goes on HTML alone, with the nonce of the
/// page ([`policy`]).
pub const SECURITY_HEADERS: [(&str, &str); 6] = [
	// Same-origin referrers keep paths from leaking to sites octarr links to
	("referrer-policy", "same-origin"),
	("x-content-type-options", "nosniff"),
	// No other site may frame octarr, so nothing can be laid over its buttons
	("x-frame-options", "DENY"),
	// A window octarr opens, or that opens octarr, gets no handle on the other
	("cross-origin-opener-policy", "same-origin"),
	// No other site may load octarr's responses into its own pages, scripts and images included
	("cross-origin-resource-policy", "same-origin"),
	// The browser features octarr never uses are off, for it and anything it might embed. Passkeys
	// are its own to ask for
	(
		"permissions-policy",
		"accelerometer=(), camera=(), geolocation=(), gyroscope=(), magnetometer=(), \
		 microphone=(), payment=(), usb=(), publickey-credentials-create=(self), \
		 publickey-credentials-get=(self)",
	),
];

/// Puts [`SECURITY_HEADERS`] on a response.
pub fn secure(headers: &mut HeaderMap) {
	for (name, value) in SECURITY_HEADERS {
		headers.insert(
			HeaderName::from_static(name),
			HeaderValue::from_static(value),
		);
	}
}

/// What kind of route answered, for the request metrics: a handler puts one in its response's
/// extensions. A small fixed set of names, never a path, so the series stay few however many URLs
/// are asked for. A response without one counts as `other`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RouteClass(pub &'static str);

impl RouteClass {
	/// `/healthz` and `/readyz`.
	pub const HEALTH: Self = Self("health");
	/// `/metrics`.
	pub const METRICS: Self = Self("metrics");
	/// The sign-in routes the engine answers itself: the passkey endpoints and `/internal/auth/…`.
	pub const AUTH: Self = Self("auth");
	/// Everything that goes to the web process, and the engine's answers in its place.
	pub const WEB: Self = Self("web");
	/// The engine's own API under `/api/v1/`, the event stream among it.
	pub const API: Self = Self("api");
	/// The API of a service, and of the head's own `/api/v1/core`.
	pub const SERVICE: Self = Self("service");
	const OTHER: Self = Self("other");

	/// Marks `response` as this class's.
	#[must_use]
	pub fn on(self, mut response: Response<Body>) -> Response<Body> {
		response.extensions_mut().insert(self);
		response
	}
}

fn status_class(status: StatusCode) -> &'static str {
	match status.as_u16() / 100 {
		1 => "1xx",
		2 => "2xx",
		3 => "3xx",
		4 => "4xx",
		_ => "5xx",
	}
}

/// The request series: how many, and how long until the response's headers were ready, by route
/// class and status class.
#[derive(Debug, Clone)]
pub struct HttpMetrics {
	requests: Counter<2>,
	duration: Histogram<2>,
}

impl HttpMetrics {
	pub fn register(registry: &Registry) -> Result<Self, RegisterError> {
		Ok(Self {
			requests: registry.counter(
				"octarr_http_requests_total",
				"HTTP requests by route class and status class",
				["route", "status"],
			)?,
			duration: registry.histogram(
				"octarr_http_request_duration_seconds",
				"Time until a response's headers were ready, by route class and status class",
				["route", "status"],
				&DURATION_BUCKETS,
			)?,
		})
	}

	fn record(&self, route: RouteClass, status: StatusCode, elapsed: Duration) {
		let labels = [route.0, status_class(status)];

		self.requests.inc(labels);
		self.duration.observe(labels, elapsed.as_secs_f64());
	}
}

/// Answers one request from `peer` with `router`, then puts the security headers on the response
/// and counts it. Every response of the listener passes through here.
pub async fn handle(
	router: Router,
	metrics: &HttpMetrics,
	peer: Peer,
	mut request: Request<Body>,
) -> Response<Body> {
	let started = Instant::now();
	request.extensions_mut().insert(peer);

	let mut response = match router.oneshot(request).await {
		Ok(response) => response,
		Err(never) => match never {},
	};

	secure(response.headers_mut());
	let page = response.extensions().get::<policy::PagePolicy>().cloned();
	policy::apply(response.headers_mut(), page.as_ref());

	let route = response
		.extensions()
		.get::<RouteClass>()
		.copied()
		.unwrap_or(RouteClass::OTHER);
	metrics.record(route, response.status(), started.elapsed());

	response
}

/// What the listener is told to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Listening {
	/// Accept connections.
	Open,
	/// Accept no more, and let the open requests finish within the drain time.
	Draining,
	/// Close what is still open now.
	Closing,
}

/// Accepts until `told` leaves [`Listening::Open`] (or its sender is gone), then lets open
/// requests finish for at most `drain`, or until [`Listening::Closing`], and closes what is left.
/// It returns only once every connection has ended, so whoever waits for it may take away what the
/// requests were using.
pub async fn serve(
	listener: TcpListener,
	router: Router,
	metrics: HttpMetrics,
	mut told: watch::Receiver<Listening>,
	drain: Duration,
) {
	let graceful = GracefulShutdown::new();
	let mut connections = JoinSet::new();

	loop {
		let accepted = tokio::select! {
			accepted = listener.accept() => accepted,
			_ = told.wait_for(|told| *told != Listening::Open) => break,
			// Reaped as they end, so the set holds only the connections that are open
			Some(_) = connections.join_next(), if !connections.is_empty() => continue,
		};

		let (stream, address) = match accepted {
			Ok(connection) => connection,
			Err(error) => {
				// Out of file descriptors and the like: back off instead of spinning
				log::error(format_args!("accept failed: {error}"));
				tokio::time::sleep(Duration::from_millis(50)).await;
				continue;
			}
		};

		let _ = stream.set_nodelay(true);

		connections.spawn(connection(
			stream,
			Peer::new(address.ip()),
			router.clone(),
			metrics.clone(),
			graceful.watcher(),
		));
	}

	drop(listener);

	tokio::select! {
		drained = tokio::time::timeout(drain, graceful.shutdown()) => {
			if drained.is_err() {
				log::warn(format_args!(
					"connections still open after {} s; closing them",
					drain.as_secs()
				));
			}
		}
		_ = told.wait_for(|told| *told == Listening::Closing) => {}
	}

	// Aborts what is left and waits until it is gone: an aborted task only ends when it is next
	// polled, and a request must not outlive the listener it came in on
	connections.shutdown().await;
}

async fn connection(
	stream: TcpStream,
	peer: Peer,
	router: Router,
	metrics: HttpMetrics,
	watcher: Watcher,
) {
	let service = hyper::service::service_fn(move |request: Request<Incoming>| {
		let router = router.clone();
		let metrics = metrics.clone();

		async move { Ok::<_, Infallible>(handle(router, &metrics, peer, request.map(Body::new)).await) }
	});

	let mut builder = auto::Builder::new(TokioExecutor::new());
	builder.http1().timer(TokioTimer::new());
	builder.http2().timer(TokioTimer::new());

	let served = builder
		.serve_connection(TokioIo::new(stream), service)
		.into_owned();

	// A client that drops its connection mid-request is ordinary; nothing to report
	let _ = watcher.watch(served).await;
}

#[cfg(test)]
mod tests;
