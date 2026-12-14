//! The streaming reverse proxy to the web process, and the engine's own probe of it.
//!
//! Bodies stream both ways without buffering, over HTTP/1.1 to the web process whatever the client
//! spoke. Hop-by-hop headers are dropped in both directions, `Upgrade` among them: there are no
//! web sockets. Whatever a client sent as `X-Octarr-*` or `X-Forwarded-*` is removed; the engine
//! then says who the client is (`X-Forwarded-For`, one address), how the browser reached octarr
//! (`X-Forwarded-Proto`, `X-Forwarded-Host`), who is signed in (`X-Octarr-User`, absent for a
//! signed-out request) and proves the request came through it (`X-Octarr-Engine`, the per-boot
//! secret), with the version of the event bus beside (`X-Octarr-Events-Version`). `Host` passes
//! through as the client sent it, because the app builds its origin from it.

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use axum::body::Body;
use bytes::Bytes;
use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::{Request, Response, StatusCode, Uri, Version};
use http_body::{Frame, SizeHint};
use http_body_util::BodyExt as _;
use hyper::body::Incoming;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use tokio::net::TcpStream;

use crate::auth::USER_HEADER;
use crate::config::Secret;
use crate::log;

/// The header that proves a request came through this engine. The app refuses every request
/// without it when it runs behind the engine (`packages/app/src/server/engine.ts`).
pub const ENGINE_HEADER: &str = "x-octarr-engine";

/// What every header of the engine's own starts with. No client's request reaches the web process
/// with one, and no response of the web process reaches a client with one.
const ENGINE_PREFIX: &str = "x-octarr-";

/// The most a request body may hold, as `MAX_BODY_BYTES` in
/// `packages/app/src/server/body-limit.ts`. A test below reads that file and fails when the two
/// drift apart.
pub const MAX_BODY_BYTES: u64 = 256 * 1024;

/// How much of a refused body the engine still reads, and for how long, so the client gets to
/// finish sending and read the 413 instead of a reset connection.
const DISCARD_BYTES: u64 = 1024 * 1024;
const DISCARD_TIME: Duration = Duration::from_secs(2);

/// The web process's address as the engine reaches it.
pub const LOOPBACK: &str = "127.0.0.1";

/// What a client is told to wait before it asks again while the web process is down.
const RETRY_AFTER_SECONDS: &str = "5";

/// Headers that describe one connection rather than the message (RFC 9110 section 7.6.1), plus the
/// non-standard ones proxies conventionally drop.
const HOP_BY_HOP: [&str; 7] = [
	"connection",
	"keep-alive",
	"proxy-connection",
	"te",
	"trailer",
	"transfer-encoding",
	"upgrade",
];

/// Shown while the web process is starting or restarting. Self-contained: no script, no image, no
/// stylesheet to fetch, and system colours so it follows the browser's light or dark scheme. It
/// asks again on its own, which is what the visitor would do.
const UNAVAILABLE_PAGE: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="refresh" content="5">
<title>octarr is starting</title>
<style>
:root { color-scheme: light dark; font: 16px/1.5 system-ui, sans-serif; }
body { margin: 0; min-height: 100vh; display: grid; place-items: center; }
main { max-width: 28rem; padding: 2rem; text-align: center; }
h1 { margin: 0 0 0.5rem; font-size: 1.25rem; }
p { margin: 0; opacity: 0.7; }
</style>
</head>
<body>
<main>
<h1>octarr is starting</h1>
<p>It will be back in a moment. This page reloads on its own.</p>
</main>
</body>
</html>
"#;

/// The `'sha256-…'` source of the unavailable page's one inline style, for its policy.
#[must_use]
pub fn unavailable_style_hash() -> String {
	let style = UNAVAILABLE_PAGE
		.split_once("<style>")
		.and_then(|(_, rest)| rest.split_once("</style>"))
		.map_or("", |(style, _)| style);

	crate::server::policy::hash_source(style)
}

/// Whether every `Connection` field is what it must be, a list of header names. One that is not
/// cannot be told apart from one that names a header to drop, so its request is refused rather
/// than forwarded with headers the client meant for the engine alone.
fn connection_is_valid(headers: &HeaderMap) -> bool {
	headers.get_all(header::CONNECTION).iter().all(|value| {
		value.to_str().is_ok_and(|list| {
			list.split(',').map(str::trim).all(|option| {
				option.is_empty() || HeaderName::from_bytes(option.as_bytes()).is_ok()
			})
		})
	})
}

/// Removes hop-by-hop headers, including any a `Connection` header names.
pub fn strip_hop_by_hop(headers: &mut HeaderMap) {
	let named: Vec<HeaderName> = headers
		.get_all(header::CONNECTION)
		.iter()
		.filter_map(|value| value.to_str().ok())
		.flat_map(|value| value.split(','))
		.filter_map(|token| HeaderName::from_bytes(token.trim().as_bytes()).ok())
		.collect();

	for name in named {
		headers.remove(name);
	}

	for name in HOP_BY_HOP {
		headers.remove(name);
	}
}

/// Whether only the engine may set a header: its own `X-Octarr-*`, and every way of saying who
/// the client is.
fn engine_owned(name: &HeaderName) -> bool {
	let name = name.as_str();

	name.starts_with(ENGINE_PREFIX) || name.starts_with("x-forwarded-") || name == "forwarded"
}

/// What the engine tells the web process about a request it forwards.
#[derive(Debug, Clone, Copy)]
pub struct Forwarding<'a> {
	pub secret: &'a Secret,
	/// The one client address the engine settled on
	/// ([`TrustedProxies::client_address_of`](crate::net::TrustedProxies::client_address_of)).
	pub client: &'a str,
	/// `https` or `http` ([`forwarded_proto`](crate::net::forwarded_proto)).
	pub proto: &'static str,
	/// Who is signed in, as [`user_header`](crate::auth::user_header) writes it. `None` for a
	/// signed-out request.
	pub user: Option<&'a str>,
	/// What else the engine tells the web process, each an `X-Octarr-*` header of its own, such as
	/// [`EVENTS_VERSION_HEADER`].
	pub engine: &'a [(&'static str, HeaderValue)],
}

/// The version of the event bus when the engine forwarded a request. The page writes it into
/// `<meta name="oc-live-version">`, so a change between its render and its stream's `hello` is
/// not missed.
pub const EVENTS_VERSION_HEADER: &str = "x-octarr-events-version";

/// Rewrites a client's request headers for the web process: hop-by-hop headers, `Authorization`
/// and everything only the engine may say out, then the forwarding headers and the secret in. Keeps `Host`,
/// taking it from the target when an HTTP/2 client sent only `:authority`.
pub fn forward_headers(
	headers: &mut HeaderMap,
	uri: &Uri,
	forwarding: Forwarding<'_>,
) -> Result<(), http::Error> {
	strip_hop_by_hop(headers);

	let owned: Vec<HeaderName> = headers
		.keys()
		.filter(|name| engine_owned(name))
		.cloned()
		.collect();

	for name in owned {
		headers.remove(name);
	}

	// Credentials are the engine's to judge, and it has: the web process goes by the user header
	// alone, and has no use for a token or a password a client sent
	headers.remove(header::AUTHORIZATION);

	join_cookies(headers)?;

	if !headers.contains_key(header::HOST)
		&& let Some(authority) = uri.authority()
	{
		headers.insert(header::HOST, HeaderValue::from_str(authority.as_str())?);
	}

	let mut secret = HeaderValue::from_str(forwarding.secret.expose())?;
	// Keeps the value out of hyper's debug output and its HTTP/2 header tables
	secret.set_sensitive(true);

	headers.insert(ENGINE_HEADER, secret);
	headers.insert("x-forwarded-for", HeaderValue::from_str(forwarding.client)?);
	headers.insert(
		"x-forwarded-proto",
		HeaderValue::from_static(forwarding.proto),
	);

	if let Some(host) = headers.get(header::HOST).cloned() {
		headers.insert("x-forwarded-host", host);
	}

	// Whatever the client sent under this name went out with the rest of `X-Octarr-*` above
	if let Some(user) = forwarding.user {
		headers.insert(USER_HEADER, HeaderValue::from_str(user)?);
	}

	for (name, value) in forwarding.engine {
		// Only the engine's own names: nothing here may stand in for a header of the client's
		if name.starts_with(ENGINE_PREFIX) {
			headers.insert(*name, value.clone());
		}
	}

	Ok(())
}

/// HTTP/2 clients may split `Cookie` into one field per cookie; HTTP/1.1 allows one line, so they
/// are joined with `; ` before the request goes on (RFC 9113 section 8.2.3).
fn join_cookies(headers: &mut HeaderMap) -> Result<(), http::Error> {
	if headers.get_all(header::COOKIE).iter().count() < 2 {
		return Ok(());
	}

	let joined = headers
		.get_all(header::COOKIE)
		.iter()
		.map(HeaderValue::as_bytes)
		.collect::<Vec<_>>()
		.join(&b"; "[..]);

	headers.insert(header::COOKIE, HeaderValue::from_bytes(&joined)?);
	Ok(())
}

/// A request body that went over [`MAX_BODY_BYTES`].
#[derive(Debug)]
struct TooLarge;

impl std::fmt::Display for TooLarge {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str("the request body is too large")
	}
}

impl std::error::Error for TooLarge {}

fn length(frame: &Frame<Bytes>) -> u64 {
	frame
		.data_ref()
		.map_or(0, |data| u64::try_from(data.len()).unwrap_or(u64::MAX))
}

/// A request body cut off at a size while it streams. A body that says its size up front is
/// refused before this; this is for the one that doesn't. Past the limit it raises `tripped`,
/// reads on for a while without passing anything along, and then fails, which ends the request to
/// the web process.
///
/// The rule: a body above the limit is never forwarded; the 413 is sent when the app was still
/// reading. The frame that crosses the limit and everything after it stay here, so the web process
/// gets at most the limit. Nothing is buffered to decide first, so when the app answered without
/// waiting for the body (a redirect, a refusal), that answer is the client's: the app made it
/// without the bytes it never got.
struct Capped {
	inner: Body,
	/// Bytes the body may still hold.
	left: u64,
	/// Bytes still read and dropped once it went over.
	spare: u64,
	tripped: Arc<AtomicBool>,
}

impl Capped {
	fn new(inner: Body, limit: u64, tripped: Arc<AtomicBool>) -> Self {
		Self {
			inner,
			left: limit,
			spare: DISCARD_BYTES,
			tripped,
		}
	}
}

impl http_body::Body for Capped {
	type Data = Bytes;
	type Error = axum::BoxError;

	fn poll_frame(
		mut self: Pin<&mut Self>,
		context: &mut Context<'_>,
	) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
		loop {
			let over = self.tripped.load(Ordering::Relaxed);

			let frame = match ready!(Pin::new(&mut self.inner).poll_frame(context)) {
				None if over => return Poll::Ready(Some(Err(TooLarge.into()))),
				None => return Poll::Ready(None),
				Some(Err(error)) => return Poll::Ready(Some(Err(error.into()))),
				Some(Ok(frame)) => frame,
			};

			let length = length(&frame);

			if !over && length <= self.left {
				self.left -= length;
				return Poll::Ready(Some(Ok(frame)));
			}

			self.tripped.store(true, Ordering::Relaxed);
			self.spare = self.spare.saturating_sub(length);

			if self.spare == 0 {
				return Poll::Ready(Some(Err(TooLarge.into())));
			}
		}
	}

	fn is_end_stream(&self) -> bool {
		self.inner.is_end_stream()
	}

	// The inner body's own, so a request without a body goes on without one
	fn size_hint(&self) -> SizeHint {
		self.inner.size_hint()
	}
}

/// Reads and drops what is left of a refused body, within [`DISCARD_BYTES`] and [`DISCARD_TIME`].
async fn discard(mut body: Body) {
	let drain = async {
		let mut spare = DISCARD_BYTES;

		while let Some(Ok(frame)) = body.frame().await {
			spare = spare.saturating_sub(length(&frame));

			if spare == 0 {
				break;
			}
		}
	};

	let _ = tokio::time::timeout(DISCARD_TIME, drain).await;
}

fn declared_length(headers: &HeaderMap) -> Option<u64> {
	headers
		.get(header::CONTENT_LENGTH)?
		.to_str()
		.ok()?
		.trim()
		.parse()
		.ok()
}

/// Aborts a spawned task when dropped: a probe's connection task must not outlive the probe,
/// which a timeout drops mid-exchange.
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
	fn drop(&mut self) {
		self.0.abort();
	}
}

/// The web process's address, the secret it checks, and the pooled client that reaches it.
#[derive(Debug, Clone)]
pub struct Upstream {
	client: Client<HttpConnector, Body>,
	port: u16,
	authority: String,
	secret: Secret,
}

impl Upstream {
	#[must_use]
	pub fn new(port: u16, secret: Secret) -> Self {
		let mut connector = HttpConnector::new();
		connector.set_nodelay(true);
		connector.set_connect_timeout(Some(Duration::from_secs(5)));

		// A Node-style server closes an idle keep-alive connection after 5 s; dropping ours sooner
		// keeps a request from landing on a connection the web process is closing
		let client = Client::builder(TokioExecutor::new())
			.pool_timer(TokioTimer::new())
			.pool_idle_timeout(Duration::from_secs(3))
			.pool_max_idle_per_host(256)
			.build(connector);

		Self {
			client,
			port,
			authority: format!("{LOOPBACK}:{port}"),
			secret,
		}
	}

	/// The web process's loopback port.
	#[must_use]
	pub fn port(&self) -> u16 {
		self.port
	}

	fn uri(&self, path_and_query: &str) -> Result<Uri, http::Error> {
		Ok(format!("http://{}{path_and_query}", self.authority).parse::<Uri>()?)
	}

	/// One check that the web process answers: `GET /healthz` with the secret, on a connection of
	/// its own, so it never waits behind proxied requests for a pooled connection and never lands
	/// on one the web process is closing. Any answer within `deadline` counts; `Err` says what went
	/// wrong.
	pub async fn probe(&self, deadline: Duration) -> Result<StatusCode, String> {
		let exchange = async {
			let stream = TcpStream::connect((LOOPBACK, self.port))
				.await
				.map_err(|error| format!("connect: {error}"))?;
			let _ = stream.set_nodelay(true);
			let (mut sender, connection) =
				hyper::client::conn::http1::handshake(TokioIo::new(stream))
					.await
					.map_err(|error| error.to_string())?;
			let _connection = AbortOnDrop(tokio::spawn(connection));

			let request = Request::get("/healthz")
				.header(header::HOST, &self.authority)
				.header(header::CONNECTION, HeaderValue::from_static("close"))
				.header(ENGINE_HEADER, self.secret.expose())
				.body(Body::empty())
				.map_err(|error| error.to_string())?;

			sender
				.send_request(request)
				.await
				.map(|response| response.status())
				.map_err(|error| error.to_string())
		};

		tokio::time::timeout(deadline, exchange)
			.await
			.map_err(|_| format!("no answer in {} ms", deadline.as_millis()))?
	}

	/// Forwards a client's request and streams the web process's answer back. `client`, `proto` and
	/// `user` are what the engine settled on for this request. Answers itself when the body is too large
	/// (413), the `Connection` field is not valid (400) or the web process can't be reached (502).
	pub async fn forward(
		&self,
		request: Request<Body>,
		client: &str,
		proto: &'static str,
		user: Option<&str>,
	) -> Response<Body> {
		self.forward_with(request, client, proto, user, &[]).await
	}

	/// [`forward`](Self::forward), with `engine`'s `X-Octarr-*` headers besides
	/// ([`Forwarding::engine`]).
	pub async fn forward_with(
		&self,
		request: Request<Body>,
		client: &str,
		proto: &'static str,
		user: Option<&str>,
		engine: &[(&'static str, HeaderValue)],
	) -> Response<Body> {
		let (mut parts, body) = request.into_parts();

		if declared_length(&parts.headers).is_some_and(|length| length > MAX_BODY_BYTES) {
			return refuse_too_large(Request::from_parts(parts, body)).await;
		}

		if !connection_is_valid(&parts.headers) {
			return text(StatusCode::BAD_REQUEST, "Bad request\n");
		}

		let path = parts
			.uri
			.path_and_query()
			.map_or_else(|| "/".to_owned(), ToString::to_string);

		let prepared = forward_headers(
			&mut parts.headers,
			&parts.uri,
			Forwarding {
				secret: &self.secret,
				client,
				proto,
				user,
				engine,
			},
		)
		.and_then(|()| self.uri(&path));

		parts.uri = match prepared {
			Ok(uri) => uri,
			Err(error) => {
				log::warn(format_args!("cannot forward a request: {error}"));
				return text(StatusCode::BAD_REQUEST, "Bad request\n");
			}
		};
		// The connection to the web process is HTTP/1.1, whatever the client spoke
		parts.version = Version::HTTP_11;

		let tripped = Arc::new(AtomicBool::new(false));
		let body = Body::new(Capped::new(body, MAX_BODY_BYTES, Arc::clone(&tripped)));

		match self.client.request(Request::from_parts(parts, body)).await {
			Ok(response) => relay(response),
			Err(_) if tripped.load(Ordering::Relaxed) => too_large(),
			Err(error) => {
				// The path is the client's own and may carry a token in its query: not logged
				log::error(format_args!(
					"the web process did not answer a request: {error}"
				));
				unavailable(StatusCode::BAD_GATEWAY)
			}
		}
	}
}

/// The web process's response as the engine sends it on: same status, its headers as
/// [`relay_headers`] leaves them, body streamed.
#[must_use]
pub fn relay(response: Response<Incoming>) -> Response<Body> {
	let (mut parts, body) = response.into_parts();
	relay_headers(&mut parts.headers);
	parts.version = Version::HTTP_11;

	Response::from_parts(parts, Body::new(body))
}

/// Rewrites the web process's response headers for the client: hop-by-hop headers out, and with
/// them every `X-Octarr-*`. Those are the engine's words to the web process, the secret among
/// them, and nothing the web process answers with may carry them back out. Everything else
/// passes, each `Set-Cookie` line included.
pub fn relay_headers(headers: &mut HeaderMap) {
	strip_hop_by_hop(headers);

	let owned: Vec<HeaderName> = headers
		.keys()
		.filter(|name| name.as_str().starts_with(ENGINE_PREFIX))
		.cloned()
		.collect();

	for name in owned {
		headers.remove(name);
	}
}

/// A small plain-text answer of the engine's own, never cached.
#[must_use]
pub fn text(status: StatusCode, body: &'static str) -> Response<Body> {
	answer(status, "text/plain; charset=utf-8", body)
}

fn answer(status: StatusCode, content_type: &'static str, body: &'static str) -> Response<Body> {
	let mut response = Response::new(Body::from(body));
	*response.status_mut() = status;
	let headers = response.headers_mut();
	headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
	headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
	response
}

/// 413, in the app's own words for the same refusal.
#[must_use]
pub fn too_large() -> Response<Body> {
	text(StatusCode::PAYLOAD_TOO_LARGE, "Request too large\n")
}

/// Refuses a request whose body is too large: reads on for a while, so the client gets to finish
/// sending and read the 413 instead of a reset connection, then answers.
pub async fn refuse_too_large(request: Request<Body>) -> Response<Body> {
	// A client that waits for `100 Continue` has sent nothing there is to read
	if !request.headers().contains_key(header::EXPECT) {
		discard(request.into_body()).await;
	}

	too_large()
}

/// The page for a request the web process can't take: 503 with `Retry-After` while it is starting
/// or restarting, 502 when it went away mid-request.
#[must_use]
pub fn unavailable(status: StatusCode) -> Response<Body> {
	let mut response = answer(status, "text/html; charset=utf-8", UNAVAILABLE_PAGE);
	response.headers_mut().insert(
		header::RETRY_AFTER,
		HeaderValue::from_static(RETRY_AFTER_SECONDS),
	);
	// Its style is inline, so its policy names it, wherever the page is answered from
	response
		.extensions_mut()
		.insert(crate::server::policy::PagePolicy {
			style_hashes: vec![unavailable_style_hash()],
			..crate::server::policy::PagePolicy::default()
		});
	response
}

#[cfg(test)]
mod tests;
