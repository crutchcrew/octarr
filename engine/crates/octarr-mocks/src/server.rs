//! What every mock app shares: the listener, the request log and the faults.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{Request, State};
use axum::http::header::{CONNECTION, CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use http_body::Frame;
use serde_json::Value;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio::time::{Instant, Sleep, sleep};

/// The largest request body a mock reads.
const MAX_BODY: usize = 8 * 1024 * 1024;

/// How many pieces a slow body is sent in.
const SLOW_PIECES: usize = 4;

/// The value a mock writes in place of an enum value under [`Fault::UnknownEnum`].
pub(crate) const UNKNOWN_ENUM_VALUE: &str = "valueFromTheFuture";

/// Something a mock does wrong on purpose, on one route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
	/// Never answers.
	Timeout,
	/// Answers 401, whatever the credential.
	Unauthorized,
	/// Answers with this status, which should be a 5xx, and no useful body.
	ServerError(u16),
	/// Resets the connection before any answer.
	Reset,
	/// Sends the right answer, with its body in pieces this far apart.
	SlowBody(Duration),
	/// Answers 200 with JSON that stops in the middle.
	MalformedJson,
	/// Sends the right answer with every enum value replaced by one no client knows.
	UnknownEnum,
	/// On a paged route, moves the records between two requests, so a walk over the pages sees
	/// one record twice and misses another.
	ReorderPages,
}

/// One request a mock got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recorded {
	/// The HTTP method.
	pub method: String,
	/// The path, without the query.
	pub path: String,
	/// The query string, without the `?`.
	pub query: String,
	/// The body. Empty for a request whose connection was reset.
	pub body: Vec<u8>,
	/// Whether the request could change the app's state. For most apps that is anything but a
	/// `GET`. An app that reads over `POST` is classed by what each request asks for.
	pub write: bool,
	/// Whether the request hands the app a message to pass on, as a notification channel takes
	/// them. Such a request is not a write.
	pub notification: bool,
	/// Whether it carried the right credential.
	pub authorized: bool,
	/// When it came, on tokio's clock: a test with the clock paused reads it on that clock.
	pub at: Instant,
}

impl Recorded {
	/// The body as text.
	#[must_use]
	pub fn body_text(&self) -> String {
		String::from_utf8_lossy(&self.body).into_owned()
	}
}

struct Injected {
	route: String,
	fault: Fault,
	/// Requests it still applies to, or `None` for every request.
	left: Option<u32>,
}

#[derive(Default)]
struct Shared {
	log: Mutex<Vec<Recorded>>,
	faults: Mutex<Vec<Injected>>,
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
	mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
	/// The fault that applies to a request for `path` among those `wanted` accepts, used up once.
	fn take(&self, path: &str, wanted: impl Fn(Fault) -> bool) -> Option<Fault> {
		let mut faults = lock(&self.faults);
		let at = faults.iter().position(|injected| {
			(injected.route == path || injected.route == "*") && wanted(injected.fault)
		})?;
		let fault = faults[at].fault;

		if let Some(left) = faults[at].left.as_mut() {
			*left -= 1;

			if *left == 0 {
				faults.remove(at);
			}
		}

		Some(fault)
	}

	fn resets(&self) -> bool {
		lock(&self.faults)
			.iter()
			.any(|injected| injected.fault == Fault::Reset)
	}
}

/// What an app's mock tells the shared server about its app.
pub(crate) struct App {
	/// Whether the headers carry the right credential.
	pub authorized: Box<dyn Fn(&HeaderMap) -> bool + Send + Sync>,
	/// The app's own answer to a wrong credential.
	pub refusal: fn() -> Response,
	/// The JSON keys that hold enum values, for [`Fault::UnknownEnum`].
	pub enum_keys: &'static [&'static str],
}

/// What a request asks of an app, as the request log classes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Asked {
	/// Nothing the app keeps can change.
	Read,
	/// The app's state could change.
	Write,
	/// The app is handed a message to pass on. For octarr that is not a write: it changes nothing
	/// in the media stack.
	Notification,
}

/// Says what a request asks of the app, from its method, its path and its body. The body is empty
/// for a request whose connection was reset before it was read.
pub(crate) type Classify = fn(&Method, &str, &[u8]) -> Asked;

/// How most apps tell: anything but a `GET` can change something.
pub(crate) fn all_but_get(method: &Method, _path: &str, _body: &[u8]) -> Asked {
	if method == Method::GET {
		Asked::Read
	} else {
		Asked::Write
	}
}

struct Gate {
	shared: Arc<Shared>,
	app: App,
	classify: Classify,
}

/// A running mock: its address, its request log and its faults. Dropping it stops the server.
pub struct Mock {
	address: SocketAddr,
	shared: Arc<Shared>,
	task: JoinHandle<()>,
}

impl Mock {
	/// The address the mock listens on.
	#[must_use]
	pub const fn address(&self) -> SocketAddr {
		self.address
	}

	/// The mock's base URL.
	#[must_use]
	pub fn url(&self) -> String {
		format!("http://{}", self.address)
	}

	/// Every request the mock got, oldest first.
	#[must_use]
	pub fn requests(&self) -> Vec<Recorded> {
		lock(&self.shared.log).clone()
	}

	/// The requests for `path`, oldest first.
	#[must_use]
	pub fn requests_to(&self, path: &str) -> Vec<Recorded> {
		self.requests()
			.into_iter()
			.filter(|request| request.path == path)
			.collect()
	}

	/// The requests that could change the app's state. A test that proves a read sends no write
	/// asserts that this is empty.
	#[must_use]
	pub fn writes(&self) -> Vec<Recorded> {
		self.requests()
			.into_iter()
			.filter(|request| request.write)
			.collect()
	}

	/// The requests that handed the app a message to pass on. They are not in [`Mock::writes`].
	#[must_use]
	pub fn notifications(&self) -> Vec<Recorded> {
		self.requests()
			.into_iter()
			.filter(|request| request.notification)
			.collect()
	}

	/// Empties the request log.
	pub fn forget_requests(&self) {
		lock(&self.shared.log).clear();
	}

	/// Makes every request for `route` meet `fault`, until [`Mock::clear_faults`]. `route` is a
	/// path such as `/api/v3/queue`, or `*` for every route.
	pub fn inject(&self, route: &str, fault: Fault) {
		lock(&self.shared.faults).push(Injected {
			route: route.to_owned(),
			fault,
			left: None,
		});
	}

	/// Makes the next `times` requests for `route` meet `fault`.
	pub fn inject_times(&self, route: &str, fault: Fault, times: u32) {
		if times > 0 {
			lock(&self.shared.faults).push(Injected {
				route: route.to_owned(),
				fault,
				left: Some(times),
			});
		}
	}

	/// Removes every fault.
	pub fn clear_faults(&self) {
		lock(&self.shared.faults).clear();
	}
}

impl Drop for Mock {
	fn drop(&mut self) {
		self.task.abort();
	}
}

impl std::fmt::Debug for Mock {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Mock")
			.field("address", &self.address)
			.finish_non_exhaustive()
	}
}

/// Serves `routes` on `listen` behind the request log, the credential check and the faults.
pub(crate) async fn start(listen: SocketAddr, routes: Router, app: App) -> io::Result<Mock> {
	start_classed(listen, routes, app, all_but_get).await
}

/// [`start`] for an app that does not tell reads from writes by the HTTP method, or that takes
/// notifications: `classify` says what the log marks each request as.
pub(crate) async fn start_classed(
	listen: SocketAddr,
	routes: Router,
	app: App,
	classify: Classify,
) -> io::Result<Mock> {
	let listener = TcpListener::bind(listen).await?;
	let address = listener.local_addr()?;
	let shared = Arc::new(Shared::default());
	let gate = Arc::new(Gate {
		shared: Arc::clone(&shared),
		app,
		classify,
	});
	let served = routes.layer(middleware::from_fn_with_state(gate, pass));
	let door = Door {
		listener,
		shared: Arc::clone(&shared),
		classify,
	};

	let task = tokio::spawn(async move {
		// The server runs until the handle is dropped, and its only error is a closed listener
		let _ = axum::serve(door, served).await;
	});

	Ok(Mock {
		address,
		shared,
		task,
	})
}

/// The listener. It resets a connection before the HTTP server sees it when the request it
/// carries is due a [`Fault::Reset`].
struct Door {
	listener: TcpListener,
	shared: Arc<Shared>,
	classify: Classify,
}

impl axum::serve::Listener for Door {
	type Io = TcpStream;
	type Addr = SocketAddr;

	async fn accept(&mut self) -> (TcpStream, SocketAddr) {
		loop {
			let Ok((stream, address)) = self.listener.accept().await else {
				tokio::task::yield_now().await;
				continue;
			};

			if self.shared.resets()
				&& let Some((method, target)) = request_line(&stream).await
			{
				let (path, query) = target.split_once('?').unwrap_or((&target, ""));

				if self
					.shared
					.take(path, |fault| fault == Fault::Reset)
					.is_some()
				{
					// A method that is not one counts as a write: the mock cannot tell
					let asked = Method::from_bytes(method.as_bytes())
						.map_or(Asked::Write, |method| (self.classify)(&method, path, &[]));

					lock(&self.shared.log).push(Recorded {
						write: asked == Asked::Write,
						notification: asked == Asked::Notification,
						method,
						path: path.to_owned(),
						query: query.to_owned(),
						body: Vec::new(),
						authorized: false,
						at: Instant::now(),
					});
					// The request is still unread, and closing a socket with unread bytes sends a
					// reset instead of a clean close
					drop(stream);
					continue;
				}
			}

			return (stream, address);
		}
	}

	fn local_addr(&self) -> io::Result<SocketAddr> {
		self.listener.local_addr()
	}
}

/// The method and the target of the request waiting on `stream`, read without consuming it.
async fn request_line(stream: &TcpStream) -> Option<(String, String)> {
	let mut buffer = [0_u8; 2048];
	let read = stream.peek(&mut buffer).await.ok()?;
	let text = String::from_utf8_lossy(&buffer[..read]);
	let mut words = text.lines().next()?.split(' ');

	Some((words.next()?.to_owned(), words.next()?.to_owned()))
}

/// Logs the request, checks the credential and applies the route's fault, around the app's routes.
async fn pass(State(gate): State<Arc<Gate>>, request: Request, next: Next) -> Response {
	let (parts, body) = request.into_parts();
	let body = to_bytes(body, MAX_BODY).await.unwrap_or_default();
	let path = parts.uri.path().to_owned();
	let authorized = (gate.app.authorized)(&parts.headers);
	let asked = (gate.classify)(&parts.method, &path, &body);

	lock(&gate.shared.log).push(Recorded {
		method: parts.method.to_string(),
		path: path.clone(),
		query: parts.uri.query().unwrap_or_default().to_owned(),
		body: body.to_vec(),
		write: asked == Asked::Write,
		notification: asked == Asked::Notification,
		authorized,
		at: Instant::now(),
	});

	let fault = gate.shared.take(&path, |fault| fault != Fault::Reset);
	let mut request = Request::from_parts(parts, Body::from(body));

	if let Some(fault) = fault {
		request.extensions_mut().insert(fault);
	}

	let mut response = match fault {
		Some(Fault::Timeout) => std::future::pending().await,
		Some(Fault::Unauthorized) => StatusCode::UNAUTHORIZED.into_response(),
		Some(Fault::ServerError(code)) => StatusCode::from_u16(code)
			.unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
			.into_response(),
		Some(Fault::MalformedJson) => (
			[(CONTENT_TYPE, "application/json")],
			r#"{"records":[{"id":1,"#,
		)
			.into_response(),
		_ if !authorized => (gate.app.refusal)(),
		Some(Fault::SlowBody(delay)) => trickle(next.run(request).await, delay).await,
		Some(Fault::UnknownEnum) => {
			unknown_enums(next.run(request).await, gate.app.enum_keys).await
		}
		Some(Fault::Reset | Fault::ReorderPages) | None => next.run(request).await,
	};

	response
		.headers_mut()
		.insert(CONNECTION, HeaderValue::from_static("close"));

	response
}

/// `response` with its body sent in pieces, `delay` apart.
async fn trickle(response: Response, delay: Duration) -> Response {
	let (mut parts, body) = response.into_parts();
	let body = to_bytes(body, usize::MAX).await.unwrap_or_default();
	let piece = body.len().div_ceil(SLOW_PIECES).max(1);
	let pieces = body.chunks(piece).map(Bytes::copy_from_slice).collect();

	// The pieces go out chunked: the length is no longer known up front
	parts.headers.remove(CONTENT_LENGTH);

	Response::from_parts(
		parts,
		Body::new(Trickle {
			pieces,
			delay,
			wait: Box::pin(sleep(delay)),
		}),
	)
}

/// A body that waits before each piece.
struct Trickle {
	pieces: VecDeque<Bytes>,
	delay: Duration,
	wait: Pin<Box<Sleep>>,
}

impl http_body::Body for Trickle {
	type Data = Bytes;
	type Error = Infallible;

	fn poll_frame(
		mut self: Pin<&mut Self>,
		context: &mut Context<'_>,
	) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
		if self.pieces.is_empty() {
			return Poll::Ready(None);
		}

		ready!(self.wait.as_mut().poll(context));

		let delay = self.delay;
		self.wait.as_mut().reset(Instant::now() + delay);

		Poll::Ready(self.pieces.pop_front().map(|piece| Ok(Frame::data(piece))))
	}
}

/// `response` with the value of every key in `keys` replaced by one no client knows.
async fn unknown_enums(response: Response, keys: &[&str]) -> Response {
	let (mut parts, body) = response.into_parts();
	let body = to_bytes(body, usize::MAX).await.unwrap_or_default();

	let Ok(mut json) = serde_json::from_slice::<Value>(&body) else {
		return Response::from_parts(parts, Body::from(body));
	};

	replace_enums(&mut json, keys);
	parts.headers.remove(CONTENT_LENGTH);

	Response::from_parts(parts, Body::from(json.to_string()))
}

fn replace_enums(value: &mut Value, keys: &[&str]) {
	match value {
		Value::Array(items) => items.iter_mut().for_each(|item| replace_enums(item, keys)),
		Value::Object(fields) => {
			for (key, field) in fields.iter_mut() {
				if keys.contains(&key.as_str()) && field.is_string() {
					*field = Value::from(UNKNOWN_ENUM_VALUE);
				} else {
					replace_enums(field, keys);
				}
			}
		}
		_ => {}
	}
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;

	#[test]
	fn replaces_enum_values_at_any_depth() {
		let mut value = json!({
			"status": "queued",
			"records": [{ "status": "paused", "title": "Example Show", "size": 1 }],
			"torrents": { "aa": { "state": "stalledUP", "status": 3 } },
		});

		replace_enums(&mut value, &["status", "state"]);

		assert_eq!(
			value,
			json!({
				"status": UNKNOWN_ENUM_VALUE,
				"records": [{ "status": UNKNOWN_ENUM_VALUE, "title": "Example Show", "size": 1 }],
				"torrents": { "aa": { "state": UNKNOWN_ENUM_VALUE, "status": 3 } },
			})
		);
	}

	#[test]
	fn a_fault_with_a_count_is_used_up() {
		let shared = Shared::default();
		lock(&shared.faults).push(Injected {
			route: "/a".to_owned(),
			fault: Fault::Timeout,
			left: Some(2),
		});

		let taken: Vec<Option<Fault>> = (0..3)
			.map(|_| shared.take("/a", |fault| fault != Fault::Reset))
			.collect();
		let other = shared.take("/b", |_| true);

		assert_eq!(taken, [Some(Fault::Timeout), Some(Fault::Timeout), None]);
		assert_eq!(other, None);
	}
}
