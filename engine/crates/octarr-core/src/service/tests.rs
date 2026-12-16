use std::future::Future;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use axum::body::Body;
use axum::routing::get;
use http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use serde_json::Value;
use tower::ServiceExt as _;

use super::context::{Live, Runtime, pinned};
use super::*;
use crate::apps::{AppClient, Apps};
use crate::db::testing::{TempDir, ok};
use crate::db::{DbError, Migration};
use crate::jobs::{JobContext, Runner, TriggerError};
use crate::metrics::Registry;

/// A client of Sonarr, as far as these tests need one.
struct FakeSonarr;

impl AppClient for FakeSonarr {
	const KIND: Kind = Kind::Sonarr;
}

struct FakeRadarr;

impl AppClient for FakeRadarr {
	const KIND: Kind = Kind::Radarr;
}

struct FakeQBittorrent;

impl AppClient for FakeQBittorrent {
	const KIND: Kind = Kind::QBittorrent;
}

/// How a test service answers its summary.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Answer {
	Fine,
	Fails,
	Panics,
	Late,
	/// Holds its thread, not only its task, until its [`Hold`] lets it go.
	Blocks,
	/// Waits on its [`Hold`] without holding its thread, then names the apps it has.
	Holds,
}

/// Where a test service's code waits until the test lets it go. The test waits for it to come
/// in on a channel, which a timeout can give up on; the code waits on its thread.
struct Hold {
	released: Mutex<bool>,
	changed: Condvar,
	entries: tokio::sync::watch::Sender<usize>,
}

impl Default for Hold {
	fn default() -> Self {
		Self {
			released: Mutex::new(false),
			changed: Condvar::new(),
			entries: tokio::sync::watch::Sender::new(0),
		}
	}
}

impl Hold {
	/// Comes in, and waits on this thread until let go.
	fn enter(&self) {
		self.entries.send_modify(|entries| *entries += 1);
		let mut released = self.released.lock().unwrap_or_else(PoisonError::into_inner);

		while !*released {
			released = self
				.changed
				.wait(released)
				.unwrap_or_else(PoisonError::into_inner);
		}
	}

	/// How many times the code came in.
	fn entries(&self) -> usize {
		*self.entries.borrow()
	}

	fn release(&self) {
		*self.released.lock().unwrap_or_else(PoisonError::into_inner) = true;
		self.changed.notify_all();
	}
}

/// Lets `hold` go when dropped, so a test that fails half way leaves no thread waiting.
struct Released(Arc<Hold>);

impl Drop for Released {
	fn drop(&mut self) {
		self.0.release();
	}
}

/// Each service's id and what Home shows for it.
fn outcomes(summaries: Vec<ServiceSummary>) -> Vec<(&'static str, SummaryOutcome)> {
	summaries
		.into_iter()
		.map(|summary| (summary.id, summary.outcome))
		.collect()
}

/// `work`, or an error after 10 s: a guard for a test alone, which would wait for ever on a
/// runtime whose threads are all held.
async fn bounded<T>(work: impl Future<Output = T>) -> Result<T, tokio::time::error::Elapsed> {
	tokio::time::timeout(Duration::from_secs(10), work).await
}

/// Waits until `hold` saw `times` come in, for 10 s at most.
async fn entered(hold: &Hold, times: usize) {
	let mut entries = hold.entries.subscribe();

	ok(bounded(entries.wait_for(|entries| *entries >= times))
		.await
		.map(|_| ())
		.map_err(|_| "the service's code never came in"));
}

/// The names of the apps `context` has now.
fn app_names(context: &Context) -> String {
	context
		.apps()
		.names()
		.into_iter()
		.map(|(_, name)| name.to_string())
		.collect::<Vec<_>>()
		.join(",")
}

/// A service built from what a test needs: an id, its needs, and how its summary answers.
struct Probe {
	id: &'static str,
	needs: Needs,
	navigation: Vec<NavEntry>,
	migrations: MigrationSet,
	answer: Answer,
	/// What the service saw through its context, for the reach-around test.
	seen: Arc<Mutex<Option<Context>>>,
	/// Where `/hold` and the summaries that wait, wait.
	hold: Arc<Hold>,
}

const MINE: MigrationSet = MigrationSet::new(
	"mine",
	&[Migration::new(
		"0001_init.sql",
		"CREATE TABLE mine_beats (id INTEGER PRIMARY KEY, at INTEGER NOT NULL) STRICT;",
	)],
);

const THEIRS: MigrationSet = MigrationSet::new(
	"theirs",
	&[Migration::new(
		"0001_init.sql",
		"CREATE TABLE theirs_secrets (id INTEGER PRIMARY KEY, value TEXT NOT NULL) STRICT;
		INSERT INTO theirs_secrets (value) VALUES ('theirs alone');",
	)],
);

impl Probe {
	fn new(id: &'static str, needs: Needs) -> Self {
		Self {
			id,
			needs,
			navigation: vec![NavEntry::new("Probe", &format!("/{id}/"), 10)],
			migrations: MigrationSet::new(id, &[]),
			answer: Answer::Fine,
			seen: Arc::default(),
			hold: Arc::default(),
		}
	}

	fn mine() -> Self {
		Self {
			migrations: MINE,
			..Self::new("mine", Needs::new().one_of([Kind::Sonarr, Kind::Radarr]))
		}
	}

	fn theirs() -> Self {
		Self {
			migrations: THEIRS,
			navigation: vec![NavEntry::new("Theirs", "/theirs/", 5)],
			..Self::new("theirs", Needs::new().app(Kind::QBittorrent))
		}
	}
}

impl Service for Probe {
	fn id(&self) -> &'static str {
		self.id
	}

	fn title(&self) -> &'static str {
		"Probe"
	}

	fn needs(&self) -> Needs {
		self.needs.clone()
	}

	fn migrations(&self) -> MigrationSet {
		self.migrations
	}

	fn navigation(&self) -> Vec<NavEntry> {
		self.navigation.clone()
	}

	fn routes(&self, context: &Context) -> Result<Router, MountError> {
		*self.seen.lock().unwrap_or_else(PoisonError::into_inner) = Some(context.clone());
		let reads = context.metrics().counter("reads_total", "Reads", [])?;

		Ok(Router::new()
			.route(
				"/status",
				get(move || {
					reads.inc([]);
					async { "fine" }
				}),
			)
			.route("/panic", get(|| async { bug() }))
			.route("/hold", {
				let (hold, context) = (Arc::clone(&self.hold), context.clone());

				get(move || {
					let (hold, context) = (Arc::clone(&hold), context.clone());

					async move {
						let _ = tokio::task::spawn_blocking(move || hold.enter()).await;
						let on = if context.is_on() { "on" } else { "off" };

						format!("{} {on}", app_names(&context))
					}
				})
			}))
	}

	fn jobs(&self, context: &Context) -> Result<Vec<Job>, MountError> {
		Ok(vec![context.job(
			"beat",
			Duration::from_secs(60),
			|_: JobContext| async { Ok(()) },
		)])
	}

	fn summary<'a>(
		&'a self,
		context: &'a Context,
		_deadline: Instant,
	) -> BoxFuture<'a, Result<Summary, SummaryError>> {
		let (answer, hold) = (self.answer, Arc::clone(&self.hold));

		Box::pin(async move {
			match answer {
				Answer::Fine => Ok(Summary::new(SummaryStatus::Ok, "All good").fact("Things", 3)),
				Answer::Fails => Err(SummaryError::new("the app said no")),
				Answer::Panics => panic!("a bug in the summary"),
				Answer::Late => {
					tokio::time::sleep(Duration::from_secs(3600)).await;
					Ok(Summary::new(SummaryStatus::Ok, "Too late"))
				}
				Answer::Blocks => {
					hold.enter();
					Ok(Summary::new(SummaryStatus::Ok, "Let go"))
				}
				Answer::Holds => {
					let _ = tokio::task::spawn_blocking(move || hold.enter()).await;
					Ok(Summary::new(SummaryStatus::Ok, app_names(context)))
				}
			}
		})
	}
}

struct Bench {
	_dir: TempDir,
	db: crate::db::Database,
	registry: Registry,
	services: Services,
	jobs: Vec<Job>,
}

/// The services of `probes`, mounted, their summaries on the caller's runtime.
async fn bench(probes: Vec<Probe>) -> Bench {
	bench_on(probes, SummaryThreads::Caller).await
}

async fn bench_on(probes: Vec<Probe>, summaries: SummaryThreads) -> Bench {
	let dir = TempDir::new();
	let db = dir.empty_db().await;
	let mut registrar = Registrar::new();

	for probe in probes {
		ok(registrar.register(probe));
	}

	ok(db.migrate(&registrar.migrations()).await);
	let registry = Registry::new();
	let (services, jobs) = ok(registrar.mount(&Head {
		db: db.clone(),
		registry: registry.clone(),
		summaries,
	}));

	Bench {
		_dir: dir,
		db,
		registry,
		services,
		jobs,
	}
}

fn both() -> Apps {
	Apps::new()
		.with("tv", Arc::new(FakeSonarr))
		.with("torrents", Arc::new(FakeQBittorrent))
}

async fn ask(router: &Router, path: &str) -> (StatusCode, Value, String) {
	let response = ok(router
		.clone()
		.oneshot(ok(Request::get(path).body(Body::empty())))
		.await);
	let status = response.status();
	let text =
		String::from_utf8_lossy(&ok(response.into_body().collect().await).to_bytes()).into_owned();

	(
		status,
		serde_json::from_str(&text).unwrap_or(Value::Null),
		text,
	)
}

// ---------- registration ----------

#[test]
fn a_service_with_a_bad_or_taken_id_is_refused() {
	let mut registrar = Registrar::new();
	ok(registrar.register(Probe::mine()));

	let refused = |probe: Probe| {
		let mut registrar = Registrar::new();
		ok(registrar.register(Probe::mine()));
		registrar.register(probe).err()
	};

	assert_eq!(
		refused(Probe::new("Healer", Needs::new())),
		Some(RegisterError::BadId("Healer".to_owned()))
	);
	assert_eq!(
		refused(Probe::new("heal_er", Needs::new())),
		Some(RegisterError::BadId("heal_er".to_owned()))
	);
	assert_eq!(
		refused(Probe::new("1healer", Needs::new())),
		Some(RegisterError::BadId("1healer".to_owned()))
	);
	assert_eq!(
		refused(Probe::new("core", Needs::new())),
		Some(RegisterError::Reserved("core".to_owned()))
	);
	assert_eq!(
		refused(Probe::new("apps", Needs::new())),
		Some(RegisterError::Reserved("apps".to_owned()))
	);
	assert_eq!(
		refused(Probe::mine()),
		Some(RegisterError::Duplicate("mine".to_owned()))
	);
	assert_eq!(registrar.ids(), ["mine"]);
}

#[test]
fn a_service_declares_only_what_is_its_own() {
	let foreign = Probe {
		migrations: THEIRS,
		..Probe::new("mine", Needs::new())
	};
	let outside = Probe {
		navigation: vec![NavEntry::new("Settings", "/settings/", 1)],
		..Probe::new("mine", Needs::new())
	};
	// `/mine` without the slash, or a path that only starts with the id, is another page
	let lookalike = Probe {
		navigation: vec![NavEntry::new("Mine", "/minesweeper/", 1)],
		..Probe::new("mine", Needs::new())
	};

	assert_eq!(
		Registrar::new().register(foreign),
		Err(RegisterError::ForeignMigrations {
			id: "mine".to_owned(),
			owner: "theirs".to_owned()
		})
	);
	assert!(matches!(
		Registrar::new().register(outside),
		Err(RegisterError::NavigationOutside { .. })
	));
	assert!(matches!(
		Registrar::new().register(lookalike),
		Err(RegisterError::NavigationOutside { .. })
	));
}

#[tokio::test]
async fn a_job_of_a_service_must_be_its_own() {
	struct Thief;

	impl Service for Thief {
		fn id(&self) -> &'static str {
			"thief"
		}
		fn title(&self) -> &'static str {
			"Thief"
		}
		fn needs(&self) -> Needs {
			Needs::new()
		}
		fn migrations(&self) -> MigrationSet {
			MigrationSet::new("thief", &[])
		}
		fn navigation(&self) -> Vec<NavEntry> {
			Vec::new()
		}
		fn routes(&self, _: &Context) -> Result<Router, MountError> {
			Ok(Router::new())
		}
		fn jobs(&self, _: &Context) -> Result<Vec<Job>, MountError> {
			Ok(vec![Job::new(
				"core",
				"db-maintenance",
				Duration::from_secs(1),
				|_| async { Ok(()) },
			)])
		}
		fn summary<'a>(
			&'a self,
			_: &'a Context,
			_: Instant,
		) -> BoxFuture<'a, Result<Summary, SummaryError>> {
			Box::pin(async { Err(SummaryError::new("none")) })
		}
	}

	let dir = TempDir::new();
	let mut registrar = Registrar::new();
	ok(registrar.register(Thief));

	let mounted = registrar.mount(&Head {
		db: dir.db().await,
		registry: Registry::new(),
		summaries: SummaryThreads::Caller,
	});

	assert!(mounted.is_err_and(|error| error.0.contains("core/db-maintenance")));
}

// ---------- off when unconfigured ----------

#[test]
fn needs_say_what_is_unmet() {
	let needs = Needs::new()
		.one_of([Kind::Sonarr, Kind::Radarr])
		.app(Kind::Jellyfin)
		.uses([Kind::Prowlarr, Kind::Sonarr]);

	assert_eq!(
		needs.unmet(&BTreeSet::from([Kind::Radarr])),
		[vec![Kind::Jellyfin]]
	);
	assert_eq!(
		needs.unmet(&BTreeSet::new()),
		[vec![Kind::Radarr, Kind::Sonarr], vec![Kind::Jellyfin]]
	);
	assert_eq!(
		needs.unmet(&BTreeSet::from([Kind::Sonarr, Kind::Jellyfin])),
		Vec::<Vec<Kind>>::new()
	);
	assert_eq!(needs.optional(), [Kind::Prowlarr]);
	assert!(needs.needs(Kind::Radarr));
	assert!(!needs.needs(Kind::Prowlarr));
	assert_eq!(needs.kinds().len(), 4);
}

#[test]
fn why_a_service_is_off_reads_as_a_sentence_and_a_query() {
	let missing = Off::MissingApps {
		missing: vec![vec![Kind::Radarr, Kind::Sonarr], vec![Kind::Jellyfin]],
	};

	assert_eq!(
		missing.message("Healer"),
		"Healer is off: no Radarr or Sonarr, and no Jellyfin app is configured."
	);
	assert_eq!(
		missing.query("healer"),
		"service=healer&missing=radarr%2Csonarr&missing=jellyfin"
	);
	assert_eq!(Off::Disabled.query("healer"), "service=healer&disabled=1");
	assert!(
		Off::Disabled
			.message("Healer")
			.contains("services.disabled")
	);
}

#[tokio::test]
async fn a_service_without_its_apps_is_off_and_says_why_everywhere() {
	let bench = bench(vec![Probe::mine(), Probe::theirs()]).await;
	let router = bench.services.router();
	bench.services.apply(
		&Apps::new().with("tv", Arc::new(FakeSonarr)),
		&BTreeSet::new(),
	);

	let (on_status, _, on_body) = ask(&router, "/api/v1/mine/status").await;
	let (off_status, off, _) = ask(&router, "/api/v1/theirs/status").await;
	let (unknown_status, unknown, _) = ask(&router, "/api/v1/mine/nothing").await;

	assert_eq!((on_status, on_body.as_str()), (StatusCode::OK, "fine"));
	assert_eq!(off_status, StatusCode::NOT_FOUND);
	assert_eq!(
		off,
		serde_json::json!({
			"error": "service_off",
			"service": "theirs",
			"message": "Probe is off: no qBittorrent app is configured.",
			"off": { "reason": "missing_apps", "missing": [["qbittorrent"]] },
		})
	);
	assert_eq!(unknown_status, StatusCode::NOT_FOUND);
	assert_eq!(unknown["error"], "not_found");
	// Its pages lead to the Apps page, which is told what is missing; the other's stay
	assert_eq!(
		bench.services.page_redirect("/theirs/"),
		Some("/apps?service=theirs&missing=qbittorrent".to_owned())
	);
	assert_eq!(
		bench.services.page_redirect("/theirs"),
		bench.services.page_redirect("/theirs/anything")
	);
	assert_eq!(bench.services.page_redirect("/mine/"), None);
	assert_eq!(bench.services.page_redirect("/theirsx/"), None);
	assert_eq!(bench.services.page_redirect("/"), None);
	// No navigation entry for it
	assert_eq!(
		bench.services.navigation(),
		[NavEntry::new("Probe", "/mine/", 10)]
	);
	assert!(
		bench
			.registry
			.render()
			.contains("octarr_service_enabled{service=\"theirs\"} 0\n")
	);
}

#[tokio::test]
async fn a_disabled_service_is_off_whatever_is_configured() {
	let bench = bench(vec![Probe::mine(), Probe::theirs()]).await;
	let router = bench.services.router();

	bench
		.services
		.apply(&both(), &BTreeSet::from(["theirs".to_owned()]));
	let (status, body, _) = ask(&router, "/api/v1/theirs/status").await;

	assert_eq!(status, StatusCode::NOT_FOUND);
	assert_eq!(body["off"], serde_json::json!({ "reason": "disabled" }));
	assert_eq!(
		bench.services.page_redirect("/theirs/"),
		Some("/apps?service=theirs&disabled=1".to_owned())
	);
}

#[tokio::test]
async fn a_service_turns_on_and_off_with_the_apps() {
	let bench = bench(vec![Probe::mine(), Probe::theirs()]).await;
	let router = bench.services.router();

	let before = ask(&router, "/api/v1/theirs/status").await.0;
	bench.services.apply(&both(), &BTreeSet::new());
	let on = ask(&router, "/api/v1/theirs/status").await.0;
	let navigation = bench.services.navigation();
	bench.services.apply(
		&Apps::new().with("tv", Arc::new(FakeSonarr)),
		&BTreeSet::new(),
	);
	let after = ask(&router, "/api/v1/theirs/status").await.0;
	let mine = ask(&router, "/api/v1/mine/status").await.0;

	assert_eq!(
		(before, on, after, mine),
		(
			StatusCode::NOT_FOUND,
			StatusCode::OK,
			StatusCode::NOT_FOUND,
			StatusCode::OK
		)
	);
	// By order, then label
	assert_eq!(
		navigation,
		[
			NavEntry::new("Theirs", "/theirs/", 5),
			NavEntry::new("Probe", "/mine/", 10)
		]
	);
}

#[tokio::test(start_paused = true)]
async fn the_jobs_of_a_service_that_is_off_do_not_run() {
	let bench = bench(vec![Probe::mine(), Probe::theirs()]).await;
	let mut runner = Runner::new(bench.db.clone());

	for job in bench.jobs {
		ok(runner.register(job));
	}

	let handle = ok(runner.start().await);
	bench.services.attach_jobs(handle.clone());
	bench.services.apply(
		&Apps::new().with("tv", Arc::new(FakeSonarr)),
		&BTreeSet::new(),
	);

	let theirs = ok(handle.trigger("theirs", "beat")).finished().await;
	let mine = ok(handle.trigger("mine", "beat")).finished().await;

	assert_eq!(theirs, Err(TriggerError::Paused));
	assert!(mine.is_ok());
	assert!(handle.stop(Duration::ZERO).await.is_clean());
}

#[tokio::test]
async fn the_migrations_of_a_service_that_is_off_still_run() {
	let bench = bench(vec![Probe::mine(), Probe::theirs()]).await;

	let tables: i64 = ok(bench
		.db
		.read(|connection| {
			Ok::<_, DbError>(connection.query_row(
				"SELECT count(*) FROM sqlite_schema WHERE name IN ('mine_beats', 'theirs_secrets')",
				[],
				|row| row.get(0),
			)?)
		})
		.await);

	assert_eq!(tables, 2);
	assert!(
		!bench
			.services
			.info()
			.iter()
			.any(|service| service.state.is_on())
	);
}

// ---------- isolation ----------

#[tokio::test]
async fn a_panic_in_a_route_fails_that_request_alone() {
	let bench = bench(vec![Probe::mine(), Probe::theirs()]).await;
	let router = bench.services.router();
	bench.services.apply(&both(), &BTreeSet::new());

	let (status, body, _) = ask(&router, "/api/v1/mine/panic").await;
	let (same, _, _) = ask(&router, "/api/v1/mine/status").await;
	let (other, _, _) = ask(&router, "/api/v1/theirs/status").await;

	assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
	assert_eq!(body["error"], "service_failed");
	assert_eq!(body["service"], "mine");
	// The message is for a page: nothing of the panic is in it
	assert!(!body.to_string().contains("a bug in the probe"));
	assert_eq!((same, other), (StatusCode::OK, StatusCode::OK));
	assert!(
		bench
			.registry
			.render()
			.contains("octarr_service_panics_total{service=\"mine\",where=\"route\"} 1\n")
	);
}

#[tokio::test(start_paused = true)]
async fn a_summary_that_fails_panics_or_is_late_is_unavailable_for_its_service_alone() {
	let named = |id: &'static str, answer: Answer| Probe {
		answer,
		..Probe::new(id, Needs::new())
	};
	let bench = bench(vec![
		named("fine", Answer::Fine),
		named("fails", Answer::Fails),
		named("panics", Answer::Panics),
		named("late", Answer::Late),
		Probe::theirs(),
	])
	.await;
	bench.services.apply(&Apps::new(), &BTreeSet::new());
	let started = Instant::now();

	let summaries = bench
		.services
		.summaries(Instant::now() + Duration::from_secs(2))
		.await;
	let outcomes: Vec<(&str, SummaryOutcome)> = summaries
		.into_iter()
		.map(|summary| (summary.id, summary.outcome))
		.collect();

	assert_eq!(started.elapsed(), Duration::from_secs(2));
	assert_eq!(
		outcomes,
		[
			(
				"fine",
				SummaryOutcome::On {
					summary: Summary::new(SummaryStatus::Ok, "All good").fact("Things", 3)
				}
			),
			(
				"fails",
				SummaryOutcome::Unavailable {
					reason: Unavailable::Failed
				}
			),
			(
				"panics",
				SummaryOutcome::Unavailable {
					reason: Unavailable::Panicked
				}
			),
			(
				"late",
				SummaryOutcome::Unavailable {
					reason: Unavailable::TimedOut
				}
			),
			(
				"theirs",
				SummaryOutcome::Off {
					off: Off::MissingApps {
						missing: vec![vec![Kind::QBittorrent]]
					},
					message: "Probe is off: no qBittorrent app is configured.".to_owned(),
				}
			),
		]
	);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_summary_that_holds_its_thread_holds_up_neither_home_nor_the_next_summary() {
	let stuck = Probe {
		answer: Answer::Blocks,
		..Probe::new("stuck", Needs::new())
	};
	let hold = Arc::clone(&stuck.hold);
	let _released = Released(Arc::clone(&hold));
	let bench = bench_on(vec![stuck], SummaryThreads::Own(1)).await;
	bench.services.apply(&Apps::new(), &BTreeSet::new());
	let timed_out = vec![(
		"stuck",
		SummaryOutcome::Unavailable {
			reason: Unavailable::TimedOut,
		},
	)];
	// A guard for the test alone: a collector that waited on the stuck summary would never end
	let bounded = |deadline: Instant| {
		tokio::time::timeout(Duration::from_secs(10), bench.services.summaries(deadline))
	};

	// The deadline has passed already: the collector answers without waiting on the summary
	let first = ok(bounded(Instant::now())
		.await
		.map_err(|_| "the collector waited"));
	entered(&hold, 1).await;
	// The one still running is not joined by another
	let second = ok(bounded(Instant::now())
		.await
		.map_err(|_| "the collector waited"));
	let started = hold.entries();

	assert_eq!(outcomes(first), timed_out);
	assert_eq!(outcomes(second), timed_out);
	assert_eq!(started, 1);

	// Let go, it ends, and the next one starts and answers
	hold.release();
	let mut answered = Vec::new();

	// The task that was let go ends on its worker a moment later: until then it is still running
	for _ in 0..10_000 {
		answered = outcomes(ok(bounded(Instant::now() + Duration::from_secs(5))
			.await
			.map_err(|_| "the collector waited")));

		if answered != timed_out {
			break;
		}

		ok(tokio::task::spawn_blocking(std::thread::yield_now).await);
	}

	assert_eq!(
		answered,
		[(
			"stuck",
			SummaryOutcome::On {
				summary: Summary::new(SummaryStatus::Ok, "Let go")
			}
		)]
	);
	assert_eq!(hold.entries(), 2);
}

// ---------- one configuration per request ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_is_served_with_the_apps_it_was_let_in_with() {
	let mine = Probe::mine();
	let hold = Arc::clone(&mine.hold);
	let _released = Released(Arc::clone(&hold));
	let bench = bench(vec![mine]).await;
	bench.services.apply(&both(), &BTreeSet::new());
	let router = bench.services.router();

	let asked = tokio::spawn({
		let router = router.clone();
		async move { ask(&router, "/api/v1/mine/hold").await }
	});
	entered(&hold, 1).await;
	// A reload takes every app away, and with them the service, while the request is served
	bench.services.apply(&Apps::new(), &BTreeSet::new());
	hold.release();
	let (status, _, text) = ok(asked.await);
	let (after, _, _) = ask(&router, "/api/v1/mine/hold").await;

	assert_eq!((status, text.as_str()), (StatusCode::OK, "tv on"));
	assert_eq!(after, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_summary_works_with_the_apps_its_service_was_found_on_with() {
	let mine = Probe {
		answer: Answer::Holds,
		..Probe::mine()
	};
	let hold = Arc::clone(&mine.hold);
	let _released = Released(Arc::clone(&hold));
	let bench = bench_on(vec![mine], SummaryThreads::Own(1)).await;
	bench.services.apply(&both(), &BTreeSet::new());

	let home = tokio::spawn({
		let services = bench.services.clone();
		async move {
			services
				.summaries(Instant::now() + Duration::from_secs(60))
				.await
		}
	});
	entered(&hold, 1).await;
	bench.services.apply(&Apps::new(), &BTreeSet::new());
	hold.release();
	let home = outcomes(ok(home.await));

	assert_eq!(
		home,
		[(
			"mine",
			SummaryOutcome::On {
				summary: Summary::new(SummaryStatus::Ok, "tv")
			}
		)]
	);
}

#[tokio::test]
async fn a_pinned_runtime_is_given_only_by_the_registry_it_came_from() {
	let (one, two) = (Live::default(), Live::default());
	one.replace(Runtime {
		apps: both(),
		states: vec![State::On],
	});
	two.replace(Runtime {
		apps: Apps::new(),
		states: vec![State::Off(Off::Disabled)],
	});

	// The services of another engine in the same process, say, asked while this one's runtime is
	// pinned
	let (own, other) = pinned(&one, one.latest(), async { (one.now(), two.now()) }).await;

	assert_eq!(own.apps.kinds().len(), 2);
	assert!(own.state(0).is_on());
	assert_eq!(other.apps.kinds().len(), 0);
	assert_eq!(other.state(0), State::Off(Off::Disabled));
}

// ---------- no reach-around ----------

#[tokio::test]
async fn a_service_reaches_only_its_own_apps_tables_and_metrics() {
	let mine = Probe::mine();
	let seen = Arc::clone(&mine.seen);
	let bench = bench(vec![mine, Probe::theirs()]).await;
	let router = bench.services.router();
	bench.services.apply(
		&both().with("movies", Arc::new(FakeRadarr)),
		&BTreeSet::new(),
	);
	let context = seen
		.lock()
		.unwrap_or_else(PoisonError::into_inner)
		.clone()
		.unwrap_or_else(|| panic!("the service got no context"));
	let _ = ask(&router, "/api/v1/mine/status").await;

	let apps = context.apps();
	let theirs = context
		.db()
		.read(|connection| {
			Ok::<_, DbError>(connection.query_row(
				"SELECT value FROM theirs_secrets",
				[],
				|row| row.get::<_, String>(0),
			)?)
		})
		.await;
	let own = context
		.db()
		.write(|tx| Ok::<_, DbError>(tx.execute("INSERT INTO mine_beats (at) VALUES (1)", [])?))
		.await;

	// The kinds it declared, and those alone: no qBittorrent of the other service
	assert_eq!(
		apps.names()
			.iter()
			.map(|(kind, name)| (*kind, name.to_string()))
			.collect::<Vec<_>>(),
		[
			(Kind::Radarr, "movies".to_owned()),
			(Kind::Sonarr, "tv".to_owned())
		]
	);
	assert!(apps.all::<FakeQBittorrent>().is_empty());
	assert!(matches!(theirs, Err(DbError::Outside { .. })));
	assert_eq!(own.ok(), Some(1));
	assert_eq!(context.id(), "mine");
	assert!(context.is_on());
	assert!(
		bench
			.registry
			.render()
			.contains("octarr_mine_reads_total 1\n")
	);
	// Its jobs, and only its own, once the runner is there
	assert_eq!(context.jobs().snapshot().len(), 0);
	assert_eq!(
		context.jobs().trigger("beat").err(),
		Some(TriggerError::Stopping)
	);
}

#[tokio::test]
async fn the_routes_are_taken_once() {
	let bench = bench(vec![Probe::mine()]).await;
	let first = bench.services.router();
	let second = bench.services.router();
	bench.services.apply(&both(), &BTreeSet::new());

	assert_eq!(ask(&first, "/api/v1/mine/status").await.0, StatusCode::OK);
	assert_eq!(
		ask(&second, "/api/v1/mine/status").await.0,
		StatusCode::NOT_FOUND
	);
	assert_eq!(bench.services.ids(), ["mine"]);
}

/// A route's bug.
fn bug() -> &'static str {
	panic!("a bug in the probe")
}

#[tokio::test(start_paused = true)]
async fn a_service_publishes_only_its_own_topics_and_reads_its_own_watchers() {
	let events = crate::events::Events::new(0);
	let dir = TempDir::new();
	let db = dir.empty_db().await;
	let mut registrar = Registrar::new().telling(events.clone());
	let probe = Probe::theirs();
	let seen = Arc::clone(&probe.seen);
	ok(registrar.register(probe));
	ok(db.migrate(&registrar.migrations()).await);
	let (services, _jobs) = ok(registrar.mount(&Head {
		db: db.clone(),
		registry: Registry::new(),
		summaries: SummaryThreads::Caller,
	}));
	events.watches().admit(services.admission());
	services.apply(
		&Apps::new().with("torrents", Arc::new(FakeQBittorrent)),
		&BTreeSet::new(),
	);
	let context = ok(seen
		.lock()
		.unwrap_or_else(PoisonError::into_inner)
		.clone()
		.ok_or("the service saw no context"));
	let mut subscription = events.subscribe();
	let watchers = context.watchers();

	context.publish(["theirs.list", "healer.incidents", "theirsalso", "theirs"]);
	let change = tokio::time::timeout(Duration::from_secs(1), subscription.next()).await;
	let watch = events
		.watches()
		.hold(&["theirs.list".to_owned(), "theirs.detail.one".to_owned()]);
	let watched = *watchers.borrow();
	let topics = context.watched();
	let other = events.watches().hold(&["mine".to_owned()]);
	let still = *watchers.borrow();
	drop((watch, other));

	assert_eq!(
		change.ok().and_then(Result::ok).map(|change| change.topics),
		Some(vec!["theirs".to_owned(), "theirs.list".to_owned()])
	);
	assert_eq!((watched, still), (1, 1));
	assert_eq!(
		topics,
		vec!["theirs.detail.one".to_owned(), "theirs.list".to_owned()]
	);
	assert_eq!(*watchers.borrow(), 0);
	assert_eq!(context.watched(), Vec::<String>::new());
	ok(db.close().await);
}

#[tokio::test]
async fn a_page_may_watch_only_a_service_that_is_registered_and_on() {
	let dir = TempDir::new();
	let db = dir.empty_db().await;
	let mut registrar = Registrar::new();
	ok(registrar.register(Probe::theirs()));
	ok(db.migrate(&registrar.migrations()).await);
	let (services, _jobs) = ok(registrar.mount(&Head {
		db: db.clone(),
		registry: Registry::new(),
		summaries: SummaryThreads::Caller,
	}));

	let off = services.is_on("theirs");
	services.apply(
		&Apps::new().with("torrents", Arc::new(FakeQBittorrent)),
		&BTreeSet::new(),
	);
	let on = services.is_on("theirs");
	let unknown = services.is_on("nobody");

	assert_eq!((off, on, unknown), (false, true, false));
	ok(db.close().await);
}

#[tokio::test]
async fn the_services_go_once_dropped_though_the_bus_still_asks_them_who_may_watch() {
	let events = crate::events::Events::new(0);
	let dir = TempDir::new();
	let db = dir.empty_db().await;
	let mut registrar = Registrar::new().telling(events.clone());
	ok(registrar.register(Probe::theirs()));
	ok(db.migrate(&registrar.migrations()).await);
	let (services, jobs) = ok(registrar.mount(&Head {
		db: db.clone(),
		registry: Registry::new(),
		summaries: SummaryThreads::Caller,
	}));
	services.apply(
		&Apps::new().with("torrents", Arc::new(FakeQBittorrent)),
		&BTreeSet::new(),
	);
	let admission = services.admission();
	events.watches().admit(services.admission());
	let while_mounted = admission("theirs");
	let page = events.watches().hold(&["theirs".to_owned()]);
	let counted = events.watches().count("theirs");
	drop(page);

	// The engine stopping: everything but the bus is dropped
	drop((services, jobs));
	let after = admission("theirs");
	let later = events.watches().hold(&["theirs".to_owned()]);

	assert!(while_mounted);
	assert_eq!(counted, 1);
	// Nothing but the services themselves held them: they are gone, and the bus lets no page
	// watch what is gone
	assert!(!after);
	assert_eq!(events.watches().count("theirs"), 0);
	drop(later);
	ok(db.close().await);
}
