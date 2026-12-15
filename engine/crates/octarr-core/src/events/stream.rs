//! `GET /api/v1/events`: the bus as server-sent events, and the two internal routes of the page
//! that shows it at work.

use std::collections::HashMap;
use std::fmt;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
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

use super::{Events, SESSIONS, Subscription, TEST, TOKENS, Watch, watched_topics};
use crate::auth::routes::{admin_of, done};
use crate::auth::{Auth, Principal, Session};
use crate::log;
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

/// How long a check of the stream's session or token may take. One that takes longer, or fails,
/// ends the stream: the client opens it again, and the gate checks it from the start.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(5);

const PING: &[u8] = b": ping\n\n";

/// Why a stream ended, as `octarr_event_stream_closes_total` counts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Closed {
	/// The client went away.
	Client,
	/// The client read too slowly and its queue filled up.
	Overflow,
	/// Its session or token ended (signed out, expired or revoked), or could not be checked.
	Ended,
	/// The engine is shutting down.
	Shutdown,
	/// The stream's task ended without saying why: it panicked, or the runtime dropped it.
	Aborted,
}

impl Closed {
	fn as_str(self) -> &'static str {
		match self {
			Self::Client => "client",
			Self::Overflow => "overflow",
			Self::Ended => "ended",
			Self::Shutdown => "shutdown",
			Self::Aborted => "aborted",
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
				"Event streams that ended, by why: client, overflow, ended, shutdown or aborted",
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
	/// By session or token id ([`Principal::key`]); an entry goes when its last stream does.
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
/// - **Who.** A request the gate let through with a session, or with an API token that has
///   `read`. Signed out, or with a token that opens nothing, the gate answers 401.
/// - **On open** the stream subscribes to the bus, then checks the session (or the token) once
///   more, so one that ended after the gate looked gets 401 and nothing published in between is
///   lost. Its first frame is an event `hello` with `{"version": n}`, the version as it
///   subscribed; no change it already counts is sent after it.
/// - **A change** is an event `change` with `{"topics": [...], "version": n}` on one line, the
///   versions only ever growing. The stream never carries HTML or data, and has no `retry:` line
///   or event ids: after a break the client opens it again and fetches what it shows.
/// - **The heartbeat** is a `: ping` comment after [`HEARTBEAT`] with nothing else.
/// - **The session** (or the token) is checked on every heartbeat, and at once when a change
///   names `core.sessions` or `core.tokens`, which is what signing out, a password change and a
///   revocation publish. A stream whose session or token ended is closed then: within the
///   coalescing window and one read for those, within a heartbeat for one that expired on its own.
///   A check that fails, or takes longer than [`CHECK_TIMEOUT`], closes the stream too: a stream
///   that can't be shown to be allowed isn't. A check gives way to shutdown and to the client
///   leaving.
/// - **A slow client** has [`QUEUE`] frames waiting for it at most. One more and its stream ends.
/// - **Closing.** A stream the engine ends (the session ended, overflow, shutdown) sends nothing
///   more, frames already queued included, and gives its place back at once. Every stream is
///   counted in `octarr_event_stream_closes_total` as its body goes, by why: `aborted` when its
///   task ended without saying.
/// - **Limits.** [`PER_PRINCIPAL`] streams per session or token and a total, beyond which a new one is
///   answered 429 with `Retry-After`.
/// - **Shutdown.** [`Events::close`] ends every stream at once and refuses new ones (503).
/// - **Watching.** The `watch=<topic>` pairs of the query, up to
///   [`WATCHES_PER_STREAM`](super::WATCHES_PER_STREAM), count once per admitted owner in
///   [`Events::watches`] from the moment the stream is let in, and no longer from the moment it
///   ends, however it ends. A name no service answers to is dropped without a word.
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
			watches: Vec::new(),
		})
	}

	/// Whether the stream's session is still open, or its token still good. A check that fails
	/// or takes longer than [`CHECK_TIMEOUT`] says no: a stream is only kept while it is known to
	/// be its holder's.
	async fn still_open(&self, principal: &Principal) -> bool {
		let auth = &self.inner.auth;
		let check = async {
			match principal {
				Principal::Session(session) => auth.session_is_open(session).await,
				Principal::Token(grant) => auth.token_is_valid(&grant.id).await,
			}
		};

		match tokio::time::timeout(CHECK_TIMEOUT, check).await {
			Ok(Ok(open)) => open,
			Ok(Err(error)) => {
				log::warn(format_args!(
					"events: cannot check a stream's session, so it ends: {error}"
				));
				false
			}
			Err(_) => {
				log::warn(format_args!(
					"events: a stream's session took too long to check, so it ends"
				));
				false
			}
		}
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

/// One stream's place in the counts, given back when the engine ends the stream or, when the
/// client did, as the connection lets go of it.
struct Slot {
	streams: Streams,
	holder: String,
	/// What the stream's page watches, counted for as long as the place is held, from the moment
	/// the stream is let in.
	watches: Vec<Watch>,
}

impl Drop for Slot {
	fn drop(&mut self) {
		self.watches.clear();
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

/// What a stream's task and its body share.
struct Life {
	metrics: StreamMetrics,
	/// The stream's place, until the engine ends the stream or the body goes.
	slot: Mutex<Option<Slot>>,
	/// Why the task ended the stream, once it did.
	closed: Mutex<Option<Closed>>,
	/// The engine ended the stream: what is still queued is not sent.
	cut: AtomicBool,
}

impl Life {
	fn new(slot: Slot, metrics: StreamMetrics) -> Self {
		Self {
			metrics,
			slot: Mutex::new(Some(slot)),
			closed: Mutex::new(None),
			cut: AtomicBool::new(false),
		}
	}

	/// The task ended the stream, for `closed`. Unless the client went away, the engine decided:
	/// the place is given back now, not when a client that reads slowly or not at all gets to the
	/// end of its queue, and the body sends nothing more.
	fn end(&self, closed: Closed) {
		lock(&self.closed).get_or_insert(closed);

		if closed != Closed::Client {
			// Before the task lets go of the queue, which is what wakes the body
			self.cut.store(true, Ordering::Release);
			drop(lock(&self.slot).take());
		}
	}
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
	// A poisoned lock only means a holder panicked between two plain updates
	mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The response body: what the stream's task queued, until the task lets go of the queue or the
/// engine cuts the stream. Whichever way it goes, the stream is counted as it is dropped.
struct EventBody {
	frames: mpsc::Receiver<Bytes>,
	life: Arc<Life>,
	/// The task let go of the queue, or the stream was cut: the body came to its end.
	finished: bool,
}

impl http_body::Body for EventBody {
	type Data = Bytes;
	type Error = std::convert::Infallible;

	fn poll_frame(
		mut self: Pin<&mut Self>,
		context: &mut Context<'_>,
	) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
		if self.life.cut.load(Ordering::Acquire) {
			self.finished = true;
			return Poll::Ready(None);
		}

		let frame = std::task::ready!(self.frames.poll_recv(context));

		if frame.is_none() {
			self.finished = true;
		}

		Poll::Ready(frame.map(|bytes| Ok(Frame::data(bytes))))
	}

	fn is_end_stream(&self) -> bool {
		self.finished
	}
}

impl Drop for EventBody {
	fn drop(&mut self) {
		// The task said why. When it didn't, the body tells: dropped before its end, the client
		// went away; at its end, the task is gone without a word (a panic, or a runtime that
		// dropped it)
		let closed = (*lock(&self.life.closed)).unwrap_or(if self.finished {
			Closed::Aborted
		} else {
			Closed::Client
		});

		self.life.metrics.closed.inc([closed.as_str()]);
		drop(lock(&self.life.slot).take());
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
	let principal = Principal::of(request.extensions());
	let watched = watched_topics(request.uri().query());
	// The request is let go of before the wait: only who asked, and what the page watches, is
	// needed
	drop(request);

	RouteClass::API.on(open_stream(&streams, principal, &watched).await)
}

fn shutting_down() -> Response<Body> {
	retry_after(
		json_answer(
			StatusCode::SERVICE_UNAVAILABLE,
			"shutting_down",
			"octarr is stopping. Try again in a moment.",
		),
		"5",
	)
}

async fn open_stream(
	streams: &Streams,
	principal: Option<Principal>,
	watched: &[String],
) -> Response<Body> {
	// The gate let nobody signed out this far, and a token only with `read`; one that got around
	// it is told the same
	let Some(principal) = principal else {
		return json_answer(
			StatusCode::UNAUTHORIZED,
			"signed_out",
			crate::auth::SIGNED_OUT,
		);
	};

	if streams.events().is_closed() {
		return shutting_down();
	}

	let Some(mut slot) = streams.take(principal.key()) else {
		return retry_after(
			json_answer(
				StatusCode::TOO_MANY_REQUESTS,
				"too_many_streams",
				"Too many event streams are open. Close one and try again.",
			),
			RETRY_AFTER_SECONDS,
		);
	};

	// Listening first, then the last look at the session: a sign-out or a revocation that lands
	// between the gate's look and this one is either seen here or heard on the bus
	let subscription = streams.events().subscribe();

	// Shutdown first, as for a stream already open: an opening that waits on a slow check while
	// the engine stops would hold its place for as long as the check may take
	let open = tokio::select! {
		biased;
		() = streams.events().closed() => return shutting_down(),
		open = streams.still_open(&principal) => open,
	};

	if !open {
		return json_answer(
			StatusCode::UNAUTHORIZED,
			"signed_out",
			crate::auth::SIGNED_OUT,
		);
	}

	// Shutdown began as the check ended: its end is not heard by a stream not yet started
	if streams.events().is_closed() {
		return shutting_down();
	}

	// Counted only now that the stream is let in: one turned away never made a service ask an
	// app anything
	slot.watches = streams.events().watches().hold(watched);

	let (sender, frames) = mpsc::channel(QUEUE);
	let hello = event(
		"hello",
		&json!({ "version": subscription.version }).to_string(),
	);

	// The queue is empty: the first frame always fits
	let _ = sender.try_send(hello);

	let life = Arc::new(Life::new(slot, streams.inner.metrics.clone()));

	tokio::spawn(forward(
		streams.clone(),
		principal,
		subscription,
		sender,
		Arc::clone(&life),
	));

	let mut response = Response::new(Body::new(EventBody {
		frames,
		life,
		finished: false,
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

/// Checks the session again, as long as the stream is worth it: shutdown and a client that went
/// away end the check, which is then not waited for. `None` while the session holds.
async fn recheck(
	streams: &Streams,
	principal: &Principal,
	sender: &mpsc::Sender<Bytes>,
) -> Option<Closed> {
	tokio::select! {
		biased;
		() = streams.events().closed() => Some(Closed::Shutdown),
		() = sender.closed() => Some(Closed::Client),
		open = streams.still_open(principal) => (!open).then_some(Closed::Ended),
	}
}

/// Moves changes and heartbeats into one stream's queue until the stream ends, and says why it
/// did. Dropping the queue's sender ends the response.
async fn forward(
	streams: Streams,
	principal: Principal,
	mut subscription: Subscription,
	sender: mpsc::Sender<Bytes>,
	life: Arc<Life>,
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
			change = subscription.next() => match change {
				Ok(change) => {
					let ending = change.topics.iter().any(|topic| topic == SESSIONS || topic == TOKENS);

					if ending && let Some(closed) = recheck(&streams, &principal, &sender).await {
						break closed;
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
				if let Some(closed) = recheck(&streams, &principal, &sender).await {
					break closed;
				}

				if let Some(closed) = send(Bytes::from_static(PING)) {
					break closed;
				}
			}
		}
	};

	life.end(closed);
}

/// `POST /internal/events`: the version and how many streams are open, for the events page.
async fn status(State(streams): State<Streams>, session: Option<Session>) -> Response<Body> {
	RouteClass::AUTH.on(match admin_of(session) {
		Ok(_) => done(
			json!({ "version": streams.events().version(), "streams": streams.open() }),
			&[],
		),
		Err(response) => response,
	})
}

/// `POST /internal/events/test`: publishes `core.test`, to see the stream at work.
async fn publish_test(State(streams): State<Streams>, session: Option<Session>) -> Response<Body> {
	RouteClass::AUTH.on(match admin_of(session) {
		Ok(_) => {
			streams.events().publish([TEST]);
			done(json!({ "version": streams.events().version() }), &[])
		}
		Err(response) => response,
	})
}

#[cfg(test)]
mod tests {
	use http_body_util::BodyExt as _;

	use super::*;
	use crate::auth::testing::ok;
	use crate::metrics::Registry;

	#[tokio::test]
	async fn a_stream_whose_task_dies_without_a_word_is_counted_as_it_goes() {
		let registry = Registry::new();
		let life = Arc::new(Life {
			metrics: ok(StreamMetrics::register(&registry)),
			slot: Mutex::new(None),
			closed: Mutex::new(None),
			cut: AtomicBool::new(false),
		});
		let (sender, frames) = mpsc::channel::<Bytes>(QUEUE);
		let mut body = EventBody {
			frames,
			life,
			finished: false,
		};

		// The task holds the queue and panics with it, as a bug in it would
		let task = tokio::spawn(async move {
			let _sender = sender;
			panic!("the stream's task broke");
		});
		let panicked = task.await.is_err();
		let end = body.frame().await;
		drop(body);

		assert!(panicked);
		assert!(end.is_none());
		assert!(
			registry
				.render()
				.contains("octarr_event_stream_closes_total{reason=\"aborted\"} 1\n")
		);
	}
}
