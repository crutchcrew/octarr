use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use http::StatusCode;
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;

use super::*;
use crate::auth::testing::{Bench, HOST, TempDir, bench, ok, session_cookie};
use crate::auth::{Opened, gate};
use crate::metrics::Registry;
use crate::net::Peer;

/// A change as the bus sends it, on a subscription, within `wait`.
async fn next_change(subscription: &mut Subscription, wait: Duration) -> Option<Change> {
	tokio::time::timeout(wait, subscription.changes.recv())
		.await
		.ok()
		.and_then(Result::ok)
}

#[test]
fn knows_a_topic_from_what_is_not_one() {
	for topic in [
		"downloads",
		"healer.incidents",
		"core.sessions",
		"arr-2.queue",
	] {
		assert!(is_topic(topic), "{topic}");
	}

	for text in [
		"",
		"Downloads",
		"healer..incidents",
		".healer",
		"healer.",
		"2fa",
		"healer incidents",
		"héaler",
		&"a".repeat(65),
	] {
		assert!(!is_topic(text), "{text:?}");
	}
}

#[tokio::test(start_paused = true)]
async fn publishes_inside_the_window_leave_as_one_change() {
	let events = Events::new(100);
	let mut subscription = events.subscribe();

	events.publish(["downloads"]);
	tokio::time::sleep(COALESCE / 2).await;
	events.publish(["healer.incidents", "downloads"]);

	let change = next_change(&mut subscription, COALESCE * 2).await;

	assert_eq!(
		change,
		Some(Change {
			topics: vec!["downloads".to_owned(), "healer.incidents".to_owned()],
			version: 102,
		})
	);
	assert_eq!(subscription.version, 100);
	// One change for the two: nothing else comes
	assert_eq!(next_change(&mut subscription, COALESCE * 4).await, None);
}

#[tokio::test(start_paused = true)]
async fn publishes_apart_leave_apart() {
	let events = Events::new(0);
	let mut subscription = events.subscribe();

	events.publish(["downloads"]);
	let first = next_change(&mut subscription, COALESCE * 2).await;
	events.publish(["core.jobs"]);
	let second = next_change(&mut subscription, COALESCE * 2).await;

	assert_eq!(first.map(|change| change.version), Some(1));
	assert_eq!(
		second,
		Some(Change {
			topics: vec!["core.jobs".to_owned()],
			version: 2,
		})
	);
}

#[tokio::test(start_paused = true)]
async fn a_topic_that_is_not_one_is_dropped_and_takes_no_version() {
	let events = Events::new(7);
	let mut subscription = events.subscribe();

	events.publish(["Not A Topic"]);
	events.publish(["fine", "not fine"]);

	assert_eq!(events.version(), 8);
	assert_eq!(
		next_change(&mut subscription, COALESCE * 2).await,
		Some(Change {
			topics: vec!["fine".to_owned()],
			version: 8,
		})
	);
}

#[test]
fn publishing_outside_a_runtime_sends_at_once() {
	let events = Events::new(0);
	let mut subscription = events.subscribe();

	events.publish(["downloads"]);

	assert_eq!(
		subscription.changes.try_recv().ok(),
		Some(Change {
			topics: vec!["downloads".to_owned()],
			version: 1,
		})
	);
}

#[test]
fn versions_never_go_back_however_publishes_race() {
	let events = Events::new(0);
	let mut subscription = events.subscribe();
	let publishers: Vec<_> = (0..8)
		.map(|_| {
			let events = events.clone();

			// Outside a runtime every publish flushes at once, from its own thread
			std::thread::spawn(move || {
				for _ in 0..500 {
					events.publish(["downloads"]);
				}
			})
		})
		.collect();
	let mut seen = Vec::new();

	loop {
		match subscription.changes.try_recv() {
			Ok(change) => seen.push(change.version),
			// Changes this reader was too slow for: the order of the rest is what counts
			Err(broadcast::error::TryRecvError::Lagged(_)) => {}
			Err(_) if publishers.iter().all(std::thread::JoinHandle::is_finished) => break,
			Err(_) => std::thread::yield_now(),
		}
	}

	for publisher in publishers {
		ok(publisher.join().map_err(|_| "a publisher panicked"));
	}

	assert_ne!(seen.len(), 0);
	assert!(seen.windows(2).all(|pair| pair[0] < pair[1]), "{seen:?}");
}

#[test]
fn a_change_is_one_line_of_json() {
	let change = Change {
		topics: vec!["downloads".to_owned(), "healer.incidents".to_owned()],
		version: 123,
	};

	assert_eq!(
		change.to_json(),
		r#"{"topics":["downloads","healer.incidents"],"version":123}"#
	);
}

#[tokio::test]
async fn every_boot_starts_above_the_last() {
	let dir = TempDir::new();
	let db = dir.db().await;

	let first = ok(boot_version(&db).await);
	let second = ok(boot_version(&db).await);

	assert_eq!(first, 1 << 32);
	assert_eq!(second, 2 << 32);
	// A boot's room for publishes ends where the next one starts
	assert!(first + u64::from(u32::MAX) < second);
	ok(db.close().await);
}

// ---------- the stream ----------

/// The stream behind the gate, over a database with one account signed in.
struct Live {
	bench: Bench,
	streams: Streams,
	registry: Registry,
	router: Router,
	opened: Opened,
}

async fn live(max: usize) -> Live {
	let bench = bench().await;
	let opened = bench.set_up().await;
	// The setup's own `core.sessions` leaves before any test's stream opens
	tokio::time::sleep(COALESCE * 2).await;
	let registry = Registry::new();
	let streams = Streams::new(
		bench.auth.options().events.clone(),
		bench.auth.clone(),
		ok(StreamMetrics::register(&registry)),
		max,
	);
	// The services a stream may watch, as the head admits them: only one here
	streams
		.events()
		.watches()
		.admit(|owner| owner == "downloads");
	let router = streams.routes().layer(axum::middleware::from_fn_with_state(
		bench.auth.clone(),
		gate,
	));

	Live {
		bench,
		streams,
		registry,
		router,
		opened,
	}
}

impl Live {
	fn events(&self) -> &Events {
		self.streams.events()
	}

	async fn open_with(&self, cookie: Option<&str>) -> http::Response<Body> {
		self.open_at(STREAM_PATH, cookie).await
	}

	async fn open_at(&self, path: &str, cookie: Option<&str>) -> http::Response<Body> {
		let mut request = Request::get(path)
			.header("host", HOST)
			.header("accept", "text/event-stream");

		if let Some(cookie) = cookie {
			request = request.header("cookie", cookie);
		}

		let mut request = ok(request.body(Body::empty()));
		request
			.extensions_mut()
			.insert(Peer::new(ok("203.0.113.9".parse())));

		match self.router.clone().oneshot(request).await {
			Ok(response) => response,
			Err(never) => match never {},
		}
	}

	async fn open(&self) -> http::Response<Body> {
		self.open_with(Some(&session_cookie(&self.opened.token)))
			.await
	}

	async fn open_watching(&self, query: &str) -> http::Response<Body> {
		self.open_at(
			&format!("{STREAM_PATH}?{query}"),
			Some(&session_cookie(&self.opened.token)),
		)
		.await
	}

	fn metric(&self, line: &str) -> bool {
		self.registry.render().contains(line)
	}
}

/// The next frame of a stream as text, `None` once it ended, or `"<nothing>"` when none came
/// within `wait`.
async fn frame(body: &mut Body, wait: Duration) -> Option<String> {
	match tokio::time::timeout(wait, body.frame()).await {
		Ok(Some(Ok(frame))) => frame
			.into_data()
			.ok()
			.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()),
		Ok(Some(Err(error))) => panic!("{error}"),
		Ok(None) => None,
		Err(_) => Some("<nothing>".to_owned()),
	}
}

const SOON: Duration = Duration::from_secs(1);

#[tokio::test(start_paused = true)]
async fn says_hello_with_the_version_then_each_change() {
	let live = live(8).await;
	let version = live.events().version();

	let response = live.open().await;
	let content_type = response.headers().get("content-type").cloned();
	let mut body = response.into_body();
	let hello = frame(&mut body, SOON).await;
	live.events().publish(["downloads", "healer.incidents"]);
	let change = frame(&mut body, SOON).await;

	assert_eq!(
		content_type.as_ref().map(http::HeaderValue::as_bytes),
		Some(&b"text/event-stream"[..])
	);
	assert_eq!(
		hello.as_deref(),
		Some(format!("event: hello\ndata: {{\"version\":{version}}}\n\n").as_str())
	);
	assert_eq!(
		change.as_deref(),
		Some(
			format!(
				"event: change\ndata: {{\"topics\":[\"downloads\",\"healer.incidents\"],\"version\":{}}}\n\n",
				version + 1
			)
			.as_str()
		)
	);
	assert!(live.metric("octarr_event_streams_open 1\n"));
}

#[tokio::test(start_paused = true)]
async fn a_quiet_stream_pings_every_heartbeat() {
	let live = live(8).await;
	let mut body = live.open().await.into_body();
	let _hello = frame(&mut body, SOON).await;

	let early = frame(&mut body, HEARTBEAT.saturating_sub(SOON)).await;
	let ping = frame(&mut body, SOON * 2).await;
	let next = frame(&mut body, HEARTBEAT + SOON).await;

	assert_eq!(early.as_deref(), Some("<nothing>"));
	assert_eq!(ping.as_deref(), Some(": ping\n\n"));
	assert_eq!(next.as_deref(), Some(": ping\n\n"));
}

#[tokio::test(start_paused = true)]
async fn a_signed_out_request_gets_401_never_a_redirect() {
	let live = live(8).await;

	let response = live.open_with(None).await;
	let status = response.status();
	let location = response.headers().get("location").cloned();
	let body = ok(response.into_body().collect().await).to_bytes();

	assert_eq!(status, StatusCode::UNAUTHORIZED);
	assert_eq!(location, None);
	assert!(String::from_utf8_lossy(&body).contains("signed out"));
}

#[tokio::test(start_paused = true)]
async fn signing_out_ends_the_stream_within_the_window() {
	let live = live(8).await;
	let mut body = live.open().await.into_body();
	let _hello = frame(&mut body, SOON).await;

	ok(live.bench.auth.sign_out(&live.opened.session.id).await);
	let started = tokio::time::Instant::now();
	let end = frame(&mut body, HEARTBEAT).await;

	assert_eq!(end, None);
	assert!(started.elapsed() < SOON, "{:?}", started.elapsed());
	// The place is given back as the engine ends the stream, before the connection lets go
	assert!(live.metric("octarr_event_streams_open 0\n"));
	// The stream is counted as its body goes
	drop(body);
	assert!(live.metric("octarr_event_stream_closes_total{reason=\"ended\"} 1\n"));
}

#[tokio::test(start_paused = true)]
async fn a_session_that_expires_ends_its_stream_by_the_next_heartbeat() {
	let live = live(8).await;
	let mut body = live.open().await.into_body();
	let _hello = frame(&mut body, SOON).await;

	// Past the session's whole lifetime, as a stream left open on a sleeping laptop would be
	tokio::time::advance(Duration::from_millis(
		u64::try_from(crate::auth::sessions::SESSION_TTL_MS).unwrap_or(u64::MAX),
	))
	.await;
	let end = frame(&mut body, HEARTBEAT + SOON).await;

	assert_eq!(end, None);
}

#[tokio::test(start_paused = true)]
async fn a_client_that_reads_nothing_is_closed_once_its_queue_is_full() {
	let live = live(8).await;
	let mut body = live.open().await.into_body();

	// The hello waits in the queue; each change below takes one more place, unread
	for index in 0..QUEUE {
		live.events().publish([format!("topic{index}").as_str()]);
		tokio::time::sleep(COALESCE * 2).await;
	}

	// The place is free before the client reads a thing, and what was queued is not sent: the
	// client opens the stream again and fetches what it shows
	let open = live.streams.open();
	let first = frame(&mut body, SOON).await;
	drop(body);

	assert_eq!(open, 0);
	assert_eq!(first, None);
	assert!(live.metric("octarr_event_stream_closes_total{reason=\"overflow\"} 1\n"));
}

#[tokio::test(start_paused = true)]
async fn one_session_gets_so_many_streams_and_the_engine_so_many_in_all() {
	let live = live(PER_PRINCIPAL + 1).await;
	let mut open = Vec::new();

	for _ in 0..PER_PRINCIPAL {
		let response = live.open().await;
		assert_eq!(response.status(), StatusCode::OK);
		open.push(response);
	}

	let refused = live.open().await;

	assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
	assert_eq!(
		refused
			.headers()
			.get("retry-after")
			.map(http::HeaderValue::as_bytes),
		Some(RETRY_AFTER_SECONDS.as_bytes())
	);
	assert_eq!(live.streams.open(), PER_PRINCIPAL);

	// One stream let go of is a place again
	open.pop();
	let again = live.open().await;

	assert_eq!(again.status(), StatusCode::OK);
}

#[tokio::test(start_paused = true)]
async fn the_total_caps_every_session_together() {
	let live = live(1).await;
	let first = live.open().await;

	let second = live.open().await;

	assert_eq!(first.status(), StatusCode::OK);
	assert_eq!(second.status(), StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test(start_paused = true)]
async fn closing_the_bus_ends_every_stream_at_once_and_refuses_new_ones() {
	let live = live(8).await;
	let mut first = live.open().await.into_body();
	let mut second = live.open().await.into_body();
	let _ = (
		frame(&mut first, SOON).await,
		frame(&mut second, SOON).await,
	);

	live.events().close();
	let ended = (
		frame(&mut first, SOON).await,
		frame(&mut second, SOON).await,
	);
	let refused = live.open().await;

	let open = live.streams.open();
	drop((first, second));

	assert_eq!(ended, (None, None));
	assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);
	assert_eq!(open, 0);
	assert!(live.metric("octarr_event_stream_closes_total{reason=\"shutdown\"} 2\n"));
}

#[tokio::test(start_paused = true)]
async fn a_client_that_goes_away_gives_its_place_back() {
	let live = live(8).await;
	let body = live.open().await.into_body();

	drop(body);
	// Counted as the body goes, before the stream's task has run again
	let counted = live.metric("octarr_event_stream_closes_total{reason=\"client\"} 1\n");
	tokio::time::sleep(SOON).await;

	assert!(counted);
	assert_eq!(live.streams.open(), 0);
	assert!(live.metric("octarr_event_stream_closes_total{reason=\"client\"} 1\n"));
}

#[tokio::test(start_paused = true)]
async fn a_stream_whose_session_cannot_be_checked_ends() {
	let live = live(8).await;
	let mut body = live.open().await.into_body();
	let _hello = frame(&mut body, SOON).await;

	ok(live.bench.db.close().await);
	let end = frame(&mut body, HEARTBEAT + SOON).await;
	drop(body);

	assert_eq!(end, None);
	assert_eq!(live.streams.open(), 0);
	assert!(live.metric("octarr_event_stream_closes_total{reason=\"ended\"} 1\n"));
}

#[tokio::test(start_paused = true)]
async fn a_session_that_ended_after_the_gate_looked_gets_no_stream() {
	let live = live(8).await;
	let session = live.opened.session.clone();
	// The gate saw the session; it ends before the stream opens
	let router = live.streams.routes().layer(axum::middleware::from_fn(
		move |mut request: Request, next: axum::middleware::Next| {
			request.extensions_mut().insert(session.clone());
			next.run(request)
		},
	));
	ok(live.bench.auth.sign_out(&live.opened.session.id).await);

	let request = ok(Request::get(STREAM_PATH).body(Body::empty()));
	let response = match router.oneshot(request).await {
		Ok(response) => response,
		Err(never) => match never {},
	};

	assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
	assert_eq!(live.streams.open(), 0);
}

#[tokio::test(start_paused = true)]
async fn an_opening_stream_whose_check_is_slow_gives_way_to_shutdown() {
	let live = live(8).await;
	let session = live.opened.session.clone();
	// The gate saw the session, so nothing but the stream's own check reads the database
	let router = live.streams.routes().layer(axum::middleware::from_fn(
		move |mut request: Request, next: axum::middleware::Next| {
			request.extensions_mut().insert(session.clone());
			next.run(request)
		},
	));
	// Every reader busy, as a slow disk leaves them
	let (release, hold) = std::sync::mpsc::channel::<()>();
	let hold = std::sync::Arc::new(std::sync::Mutex::new(hold));
	let (started, mut busy) = tokio::sync::mpsc::unbounded_channel::<()>();
	let readers: Vec<_> = (0..crate::db::DEFAULT_READERS)
		.map(|_| {
			let (db, hold, started) = (live.bench.db.clone(), hold.clone(), started.clone());

			tokio::spawn(async move {
				db.read(move |_| {
					let _ = started.send(());
					let _ = hold.lock().map(|hold| hold.recv());
					Ok::<_, crate::db::DbError>(())
				})
				.await
			})
		})
		.collect();
	for _ in 0..crate::db::DEFAULT_READERS {
		busy.recv().await;
	}

	let request = ok(Request::get(STREAM_PATH).body(Body::empty()));
	let opening = tokio::spawn(router.oneshot(request));
	// No clock moves while the readers are held, so everything here is given turns, not time:
	// plenty for what is meant to happen, and a bound for what is not
	let mut placed = false;
	for _ in 0..10_000 {
		placed = live.streams.open() == 1;
		if placed || opening.is_finished() {
			break;
		}
		tokio::task::yield_now().await;
	}
	live.events().close();
	for _ in 0..10_000 {
		if opening.is_finished() {
			break;
		}
		tokio::task::yield_now().await;
	}
	let answered = opening.is_finished();
	let open = live.streams.open();
	// The readers are let go either way, so a stream that waits ends and the test with it
	drop(release);
	for reader in readers {
		let _ = reader.await;
	}
	let response = match ok(opening.await) {
		Ok(response) => response,
		Err(never) => match never {},
	};

	assert!(placed, "the opening never took its place");
	assert!(answered, "the opening waited for the database");
	assert_eq!(open, 0);
	assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test(start_paused = true)]
async fn a_change_the_hello_already_counts_is_not_sent_again() {
	let live = live(8).await;

	// Gathering as the stream opens: the hello's version counts it already
	live.events().publish(["downloads"]);
	let mut body = live.open().await.into_body();
	let hello = frame(&mut body, SOON).await;
	let gathered = frame(&mut body, COALESCE * 2).await;
	live.events().publish(["healer.incidents"]);
	let newer = frame(&mut body, SOON).await;
	let version = live.events().version();

	assert_eq!(
		hello.as_deref(),
		Some(format!("event: hello\ndata: {{\"version\":{}}}\n\n", version - 1).as_str())
	);
	assert_eq!(gathered.as_deref(), Some("<nothing>"));
	assert!(
		newer
			.as_deref()
			.is_some_and(|text| text.contains(&format!("\"version\":{version}")))
	);
}

// ---------- watching ----------

#[test]
fn a_query_names_a_few_topics_to_watch_each_once() {
	assert_eq!(
		watched_topics(Some(
			"watch=downloads&watch=downloads&other=healer&watch=Bad&watch=healer.queue"
		)),
		vec!["downloads".to_owned(), "healer.queue".to_owned()]
	);
	assert_eq!(watched_topics(None), Vec::<String>::new());
	assert_eq!(
		watched_topics(Some("watch=a&watch=b&watch=c&watch=d&watch=e")).len(),
		WATCHES_PER_STREAM
	);
}

#[test]
fn a_watch_counts_once_per_owner_until_it_is_dropped() {
	let watches = Watches::default();
	watches.admit(|owner| owner == "downloads");
	let watching = watches.watching("downloads");
	let page = |topics: &[&str]| -> Vec<String> {
		topics.iter().map(|topic| (*topic).to_owned()).collect()
	};

	let first = watches.hold(&page(&[
		"downloads",
		"downloads.transfers",
		"healer",
		"Not a topic",
	]));
	let second = watches.hold(&page(&["downloads.transfer.t1"]));
	let both = *watching.borrow();
	let named = watches.topics("downloads");
	drop(first);
	let one = watches.count("downloads");
	let left = watches.topics("downloads");
	drop(second);

	// One stream is one watcher of its owner, however many of its topics it names
	assert_eq!((both, one), (2, 1));
	assert_eq!(
		named,
		page(&["downloads", "downloads.transfer.t1", "downloads.transfers"])
	);
	assert_eq!(left, page(&["downloads.transfer.t1"]));
	assert_eq!(*watching.borrow(), 0);
	assert_eq!(watches.topics("downloads"), Vec::<String>::new());
	assert_eq!(watches.count("healer"), 0);
}

#[test]
fn nothing_is_watched_before_the_head_admits_an_owner() {
	let watches = Watches::default();

	let held = watches.hold(&["downloads".to_owned()]);

	assert!(held.is_empty());
	assert_eq!(watches.count("downloads"), 0);
}

#[tokio::test(start_paused = true)]
async fn a_stream_watches_what_its_query_names_while_it_is_open() {
	let live = live(8).await;
	let mut watching = live.events().watches().watching("downloads");

	let plain = live.open().await;
	let unwatched = *watching.borrow_and_update();
	let response = live.open_watching("watch=downloads").await;
	let status = response.status();
	let watched = *watching.borrow_and_update();
	drop(response);
	let gone = *watching.borrow_and_update();
	drop(plain);

	assert_eq!(status, StatusCode::OK);
	assert_eq!((unwatched, watched, gone), (0, 1, 0));
}

#[tokio::test(start_paused = true)]
async fn a_stream_the_engine_ends_stops_watching_at_once() {
	let live = live(8).await;
	let mut body = live.open_watching("watch=downloads").await.into_body();
	let _hello = frame(&mut body, SOON).await;
	let watched = live.events().watches().count("downloads");

	live.events().close();
	let ended = frame(&mut body, SOON).await;

	assert_eq!(watched, 1);
	assert_eq!(ended, None);
	assert_eq!(live.events().watches().count("downloads"), 0);
}

#[tokio::test(start_paused = true)]
async fn a_refused_stream_watches_nothing() {
	let live = live(1).await;
	let first = live.open().await;

	let refused = live.open_watching("watch=downloads").await;

	assert_eq!(first.status(), StatusCode::OK);
	assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
	assert_eq!(live.events().watches().count("downloads"), 0);
}

#[tokio::test(start_paused = true)]
async fn a_name_no_service_answers_to_is_dropped_and_the_stream_answers_the_same() {
	let live = live(8).await;

	let known = live.open_watching("watch=downloads").await;
	let unknown = live.open_watching("watch=secret&watch=secret.things").await;
	let several = live
		.open_watching("watch=downloads&watch=downloads.transfers&watch=downloads.clients")
		.await;

	assert_eq!(known.status(), unknown.status());
	assert_eq!(known.headers().len(), unknown.headers().len());
	assert_eq!(live.events().watches().count("secret"), 0);
	assert_eq!(
		live.events().watches().topics("secret"),
		Vec::<String>::new()
	);
	// Two streams, each one watcher however many topics of the owner it names
	assert_eq!(live.events().watches().count("downloads"), 2);
	drop((known, unknown, several));
}

#[tokio::test(start_paused = true)]
async fn a_stream_is_counted_as_watching_only_once_it_is_let_in() {
	let live = live(8).await;
	let session = live.opened.session.clone();
	// The gate saw the session; it ends before the stream's own check
	let router = live.streams.routes().layer(axum::middleware::from_fn(
		move |mut request: Request, next: axum::middleware::Next| {
			request.extensions_mut().insert(session.clone());
			next.run(request)
		},
	));
	let watching = live.events().watches().watching("downloads");
	ok(live.bench.auth.sign_out(&live.opened.session.id).await);

	let request = ok(Request::get(format!("{STREAM_PATH}?watch=downloads")).body(Body::empty()));
	let response = match router.oneshot(request).await {
		Ok(response) => response,
		Err(never) => match never {},
	};

	assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
	// Not even for the moment the check took
	assert!(!ok(watching.has_changed()));
	assert_eq!(*watching.borrow(), 0);
}
