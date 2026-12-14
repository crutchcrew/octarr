//! `GET /api/v1/events`: the bus as server-sent events, and the two internal routes of the page
//! that shows it at work.

use std::collections::HashMap;
use std::fmt;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::routing::{get, post};
use bytes::Bytes;
use http::header::{self, HeaderValue};
use http::{Response, StatusCode};
use http_body::Frame;
use serde_json::json;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc::{self, error::TrySendError};
use tokio::time::MissedTickBehavior;

use super::{Change, Events, SESSIONS, TEST, TOKENS};
use crate::auth::routes::{done, turned_down};
use crate::auth::{Auth, Failure, Role, Session};
use crate::metrics::{Counter, Gauge, RegisterError, Registry};
use crate::server::RouteClass;

/// Where the stream is.
pub const STREAM_PATH: &str = "/api/v1/events";

/// How often a quiet stream says it is still there. Under the minute after which proxies and
/// load balancers commonly drop a quiet connection, and the stream's session is checked as often.
pub const HEARTBEAT: Duration = Duration::from_secs(20);

/// Frames a stream holds for a client that is slow to read them. One more and it is closed: the
/// client opens it again and fetches what it shows, which is all a missed change would make it do.
pub const QUEUE: usize = 8;

/// Streams one session or token may have open at once: a few tabs, and one left over while a
/// closed one's connection ends.
pub const PER_PRINCIPAL: usize = 8;

/// Streams the engine keeps open in all, unless `OCTARR_EVENT_STREAMS_MAX` says otherwise.
pub const DEFAULT_MAX_STREAMS: usize = 256;

/// What a refused stream is told to wait before it asks again.
pub const RETRY_AFTER_SECONDS: &str = "10";

const PING: &[u8] = b": ping\n\n";

const ADMINS_ONLY: &str = "Only an admin can do that.";

/// Why a stream ended, as `octarr_event_stream_closes_total` counts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Closed {
	/// The client went away.
	Client,
	/// The client read too slowly and its queue filled up.
	Overflow,
	/// Its session ended: signed out, expired or revoked.
	Ended,
	/// The engine is shutting down.
	Shutdown,
}

impl Closed {
	fn as_str(self) -> &'static str {
		match self {
			Self::Client => "client",
			Self::Overflow => "overflow",
			Self::Ended => "ended",
			Self::Shutdown => "shutdown",
		}
	}
}

/// The stream's series: how many are open, and why the others closed.
#[derive(Debug, Clone)]
pub struct StreamMetrics {
	open: Gauge<0>,
	closed: Counter<1>,
}

impl StreamMetrics {
	pub fn register(registry: &Registry) -> Result<Self, RegisterError> {
		let metrics = Self {
			open: registry.gauge("octarr_event_streams_open", "Event streams open now", [])?,
			closed: registry.counter(
				"octarr_event_stream_closes_total",
				"Event streams that ended, by why: client, overflow, ended or shutdown",
				["reason"],
			)?,
		};

		metrics.open.set([], 0.0);

		Ok(metrics)
	}
}

#[derive(Debug, Default)]
struct Counts {
	total: usize,
	/// By session id; an entry goes when its last stream does.
	by: HashMap<String, usize>,
}

struct Inner {
	events: Events,
	auth: Auth,
	metrics: StreamMetrics,
	max: usize,
	counts: Mutex<Counts>,
}

/// The streams of the bus, and what they may take.
///
/// - **Who.** A request the gate let through with a session. Signed out or expired, the gate
///   answers 401 as for anything under `/api/`.
/// - **On open** an event `hello` with `{"version": n}`, the version then.
/// - **A change** is an event `change` with `{"topics": [...], "version": n}` on one line. The
///   stream never carries HTML or data, and has no `retry:` line or event ids: after a break the
///   client opens it again and fetches what it shows.
/// - **The heartbeat** is a `: ping` comment every [`HEARTBEAT`].
/// - **The session** is checked on every heartbeat, and at once when a change names
///   `core.sessions` or `core.tokens`, which is what signing out, a password change and a
///   revocation publish. A stream whose session ended is closed then: within the coalescing window
///   and one read for those, within a heartbeat for one that expired on its own.
/// - **A slow client** has [`QUEUE`] frames waiting for it at most. One more and its stream ends.
/// - **Limits.** [`PER_PRINCIPAL`] streams per session and a total, beyond which a new one is
///   answered 429 with `Retry-After`.
/// - **Shutdown.** [`Events::close`] ends every stream at once and refuses new ones (503).
#[derive(Clone)]
pub struct Streams {
	inner: Arc<Inner>,
}

impl fmt::Debug for Streams {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Streams")
			.field("open", &self.open())
			.field("max", &self.inner.max)
			.finish_non_exhaustive()
	}
}

impl Streams {
	/// Streams of `events`, at most `max` open at once, whose sessions `auth` checks.
	#[must_use]
	pub fn new(events: Events, auth: Auth, metrics: StreamMetrics, max: usize) -> Self {
		Self {
			inner: Arc::new(Inner {
				events,
				auth,
				metrics,
				max,
				counts: Mutex::new(Counts::default()),
			}),
		}
	}

	/// The bus the streams carry.
	#[must_use]
	pub fn events(&self) -> &Events {
		&self.inner.events
	}

	/// How many streams are open.
	#[must_use]
	pub fn open(&self) -> usize {
		self.counts().total
	}

	fn counts(&self) -> MutexGuard<'_, Counts> {
		// A poisoned lock only means a holder panicked between two plain updates
		self.inner
			.counts
			.lock()
			.unwrap_or_else(PoisonError::into_inner)
	}

	/// A place for one more stream of `holder`, or `None` when it or the engine has its fill.
	fn take(&self, holder: &str) -> Option<Slot> {
		let mut counts = self.counts();
		let held = counts.by.get(holder).copied().unwrap_or(0);

		if counts.total >= self.inner.max || held >= PER_PRINCIPAL {
			return None;
		}

		counts.total += 1;
		counts.by.insert(holder.to_owned(), held + 1);
		self.inner.metrics.open.add([], 1.0);

		Some(Slot {
			streams: self.clone(),
			holder: holder.to_owned(),
		})
	}

	/// Whether the stream's session is still open. A database that doesn't answer keeps it open:
	/// the stream carries no data, and the next check asks again.
	async fn still_open(&self, session: &Session) -> bool {
		self.inner
			.auth
			.session_is_open(session)
			.await
			.unwrap_or(true)
	}

	/// The stream, and the internal routes of the events page, for mounting behind the gate.
	pub fn routes(&self) -> Router {
		Router::new()
			.route(STREAM_PATH, get(stream))
			.route("/internal/events", post(status))
			.route("/internal/events/test", post(publish_test))
			.with_state(self.clone())
	}
}

/// One stream's place in the counts, given back when its body is dropped: when the connection
/// lets go of the stream, not when the engine decided to end it.
struct Slot {
	streams: Streams,
	holder: String,
}

impl Drop for Slot {
	fn drop(&mut self) {
		let mut counts = self.streams.counts();
		counts.total = counts.total.saturating_sub(1);

		if let Some(held) = counts.by.get_mut(&self.holder) {
			*held = held.saturating_sub(1);

			if *held == 0 {
				counts.by.remove(&self.holder);
			}
		}

		self.streams.inner.metrics.open.add([], -1.0);
	}
}

/// The response body: what the stream's task queued, until it lets go of the queue.
struct EventBody {
	frames: mpsc::Receiver<Bytes>,
	_slot: Slot,
}

impl http_body::Body for EventBody {
	type Data = Bytes;
	type Error = std::convert::Infallible;

	fn poll_frame(
		mut self: Pin<&mut Self>,
		context: &mut Context<'_>,
	) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
		self.frames
			.poll_recv(context)
			.map(|frame| frame.map(|bytes| Ok(Frame::data(bytes))))
	}
}

/// One server-sent event.
fn event(name: &str, data: &str) -> Bytes {
	Bytes::from(format!("event: {name}\ndata: {data}\n\n"))
}

fn json_answer(status: StatusCode, code: &str, message: &str) -> Response<Body> {
	crate::auth::json_response(status, &json!({ "code": code, "message": message }))
}

fn retry_after(mut response: Response<Body>, seconds: &'static str) -> Response<Body> {
	response
		.headers_mut()
		.insert(header::RETRY_AFTER, HeaderValue::from_static(seconds));
	response
}

/// `GET /api/v1/events`.
async fn stream(State(streams): State<Streams>, request: Request) -> Response<Body> {
	RouteClass::API.on(open_stream(&streams, &request))
}

fn open_stream(streams: &Streams, request: &Request) -> Response<Body> {
	// The gate let nobody signed out this far; one that got around it is told the same
	let Some(session) = request.extensions().get::<Session>().cloned() else {
		return json_answer(
			StatusCode::UNAUTHORIZED,
			"signed_out",
			crate::auth::SIGNED_OUT,
		);
	};

	if streams.events().is_closed() {
		return retry_after(
			json_answer(
				StatusCode::SERVICE_UNAVAILABLE,
				"shutting_down",
				"octarr is stopping. Try again in a moment.",
			),
			"5",
		);
	}

	let Some(slot) = streams.take(&session.id) else {
		return retry_after(
			json_answer(
				StatusCode::TOO_MANY_REQUESTS,
				"too_many_streams",
				"Too many event streams are open. Close one and try again.",
			),
			RETRY_AFTER_SECONDS,
		);
	};

	let subscription = streams.events().subscribe();
	let (sender, frames) = mpsc::channel(QUEUE);
	let hello = event(
		"hello",
		&json!({ "version": subscription.version }).to_string(),
	);

	// The queue is empty: the first frame always fits
	let _ = sender.try_send(hello);

	tokio::spawn(forward(
		streams.clone(),
		session,
		subscription.changes,
		sender,
	));

	let mut response = Response::new(Body::new(EventBody {
		frames,
		_slot: slot,
	}));
	let headers = response.headers_mut();
	headers.insert(
		header::CONTENT_TYPE,
		HeaderValue::from_static("text/event-stream"),
	);
	headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
	// A proxy in front that buffers responses (nginx does by default) would hold every event back
	headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
	response
}

/// Moves changes and heartbeats into one stream's queue until the stream ends, and counts why it
/// did. Dropping the queue's sender ends the response.
async fn forward(
	streams: Streams,
	session: Session,
	mut changes: tokio::sync::broadcast::Receiver<Change>,
	sender: mpsc::Sender<Bytes>,
) {
	let mut heartbeat =
		tokio::time::interval_at(tokio::time::Instant::now() + HEARTBEAT, HEARTBEAT);
	heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
	let events = streams.events().clone();

	let send = |frame: Bytes| match sender.try_send(frame) {
		Ok(()) => None,
		Err(TrySendError::Full(_)) => Some(Closed::Overflow),
		Err(TrySendError::Closed(_)) => Some(Closed::Client),
	};

	let closed = loop {
		tokio::select! {
			biased;
			() = events.closed() => break Closed::Shutdown,
			() = sender.closed() => break Closed::Client,
			change = changes.recv() => match change {
				Ok(change) => {
					let ending = change.topics.iter().any(|topic| topic == SESSIONS || topic == TOKENS);

					if ending && !streams.still_open(&session).await {
						break Closed::Ended;
					}

					if let Some(closed) = send(event("change", &change.to_json())) {
						break closed;
					}
				}
				// More changes than a queue holds went by while this task did not run
				Err(RecvError::Lagged(_)) => break Closed::Overflow,
				Err(RecvError::Closed) => break Closed::Shutdown,
			},
			_ = heartbeat.tick() => {
				if !streams.still_open(&session).await {
					break Closed::Ended;
				}

				if let Some(closed) = send(Bytes::from_static(PING)) {
					break closed;
				}
			}
		}
	};

	streams.inner.metrics.closed.inc([closed.as_str()]);
}

/// The admin of an internal request, or the answer for anyone else.
fn admin(session: Option<Session>) -> Result<Session, Response<Body>> {
	match session {
		Some(session) if session.user.role.allows(Role::Admin) => Ok(session),
		Some(_) => Err(turned_down(&Failure::new(403, ADMINS_ONLY))),
		None => Err(turned_down(&Failure::new(401, crate::auth::SIGNED_OUT))),
	}
}

/// `POST /internal/events`: the version and how many streams are open, for the events page.
async fn status(State(streams): State<Streams>, session: Option<Session>) -> Response<Body> {
	RouteClass::AUTH.on(match admin(session) {
		Ok(_) => done(
			json!({ "version": streams.events().version(), "streams": streams.open() }),
			&[],
		),
		Err(response) => response,
	})
}

/// `POST /internal/events/test`: publishes `core.test`, to see the stream at work.
async fn publish_test(State(streams): State<Streams>, session: Option<Session>) -> Response<Body> {
	RouteClass::AUTH.on(match admin(session) {
		Ok(_) => {
			streams.events().publish([TEST]);
			done(json!({ "version": streams.events().version() }), &[])
		}
		Err(response) => response,
	})
}
