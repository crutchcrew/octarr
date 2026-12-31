//! The healer as a service of the head: what it needs, its tables, its routes, its jobs, its page
//! and what it says on Home. It observes and explains, and sends no write to any app itself:
//! every write it makes is an action of one of its playbooks, through the action kernel, which
//! alone lets a write reach an app.

pub(crate) mod heal;
mod reconcile;
#[cfg(test)]
mod tests;

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::get;
use octarr_core::apps::Kind;
use octarr_core::db::rusqlite::OptionalExtension as _;
use octarr_core::db::{DbError, MigrationSet, ServiceDatabase};
use octarr_core::jobs::{Job, JobError};
use octarr_core::metrics::Counter;
use octarr_core::service::{
	BoxFuture, Context, MountError, NavEntry, Needs, OpenRoute, Service, Summary, SummaryError,
	SummaryStatus, json,
};
use octarr_tentacles::Instant;
use octarr_tentacles::radarr::Radarr;
use octarr_tentacles::sonarr::Sonarr;
use serde::Serialize;

use crate::metrics::Metrics;
use crate::observe::inspect::DownloadFacts;
use crate::observe::model::{Library, QueueRead};
use crate::observe::pass::Memory;
use crate::observe::read::ReadBudgets;
use crate::playbooks::followup::settings::OutcomeSettings;
use crate::playbooks::followup::verdicts::HealerVerdicts;
use crate::playbooks::followup::{self, Outcomes};
use crate::reconcile::{RUNTIME_EVERY, RUNTIME_JOB, RUNTIME_TIMEOUT, Runtime};
use crate::settings::Settings;
use crate::store;

use self::reconcile::RECONCILE_EVERY;

const ID: &str = "healer";

/// The job that reads the apps and explains what it finds.
pub const RECONCILE_JOB: &str = "reconcile";

/// How often the heartbeat job runs.
const HEARTBEAT_EVERY: Duration = Duration::from_mins(5);

/// The job that maps the downloads the arr could not import and proposes their plans.
pub const IMPORT_JOB: &str = "import";

/// How often the import job runs.
const IMPORT_EVERY: Duration = Duration::from_mins(5);

pub(crate) const MIGRATIONS: MigrationSet = MigrationSet::new(
	ID,
	&[
		octarr_core::migration!("migrations/0001_heartbeat.sql"),
		octarr_core::migration!("migrations/0002_observe.sql"),
		octarr_core::migration!("migrations/0003_holds.sql"),
		octarr_core::migration!("migrations/0004_import_reviews.sql"),
		octarr_core::migration!("migrations/0005_releases_runtime.sql"),
		octarr_core::migration!("migrations/0006_outcomes.sql"),
		octarr_core::migration!("migrations/0007_incident_ids.sql"),
		octarr_core::migration!("migrations/0008_library_status.sql"),
		octarr_core::migration!("migrations/0009_series_type.sql"),
	],
);

/// The healer service.
#[derive(Debug, Clone, Default)]
pub struct Healer {
	shared: Arc<Shared>,
	outcomes: Arc<Outcomes>,
}

impl Healer {
	/// The healer with `settings`.
	#[must_use]
	pub fn new(settings: Settings) -> Self {
		Self::with_outcomes(settings, OutcomeSettings::default())
	}

	/// The healer with `settings`, following imports up with `outcomes`.
	#[must_use]
	pub fn with_outcomes(settings: Settings, outcomes: OutcomeSettings) -> Self {
		Self {
			shared: Arc::new(Shared {
				runtime: runtime_of(&settings),
				settings,
				..Shared::default()
			}),
			outcomes: Arc::new(Outcomes::new(outcomes)),
		}
	}

	/// The healer with `settings` whose reconcilers reach `fleet` in place of the tentacles.
	#[cfg(test)]
	pub(crate) fn with_fleet(
		settings: Settings,
		fleet: Arc<dyn crate::reconcile::fleet::Fleet>,
	) -> Self {
		let healer = Self::new(settings);
		*healer
			.shared
			.runtime
			.fixed
			.lock()
			.unwrap_or_else(PoisonError::into_inner) = Some(fleet);
		healer
	}

	/// The healer with `settings` that gives each app `budgets` to answer, for a test that waits
	/// out a timeout on the real clock: the mocks answer over real sockets, which a paused
	/// clock would not wait for.
	#[cfg(test)]
	pub(crate) fn with_read_budgets(
		settings: Settings,
		budgets: ReadBudgets,
		pacer: octarr_tentacles::http::pace::Pacer,
	) -> Self {
		Self {
			shared: Arc::new(Shared {
				runtime: runtime_of(&settings),
				settings,
				read_budgets: budgets,
				pacer: QueuePacer(pacer),
				..Shared::default()
			}),
			outcomes: Arc::default(),
		}
	}

	/// The healer with the settings of the process's environment.
	#[must_use]
	pub fn from_process() -> Self {
		Self::with_outcomes(Settings::from_process(), OutcomeSettings::from_process())
	}
}

fn runtime_of(settings: &Settings) -> Arc<Runtime> {
	Arc::new(Runtime::new(
		settings.desired.clone(),
		settings.webhook_url.clone(),
	))
}

/// What the passes hand on to each other, and what a webhook tells them.
#[derive(Debug, Default)]
pub struct Shared {
	settings: Settings,
	/// The reconcilers' state, shared with the kernel's handlers of the healer's playbooks.
	pub(crate) runtime: Arc<Runtime>,
	observed: Mutex<Observed>,
	/// The apps a webhook named since their library was last read.
	hints: Mutex<Hints>,
	/// The webhook calls taken per app in the current window.
	calls: Mutex<HashMap<String, (i64, u32)>>,
	metrics: Mutex<Option<Arc<Metrics>>>,
	read_budgets: ReadBudgets,
	/// The windows every queue and client read is paced by, for the service's life.
	pub(crate) pacer: QueuePacer,
	/// The last pass's world, for the playbooks, and what they keep between passes.
	heal: Mutex<heal::Slot>,
	/// The newest world, for the agent's requests.
	latest: crate::playbooks::repair::proposals::Latest,
}

/// The pacer of the queue and client reads: [`crate::service::reconcile::QUEUE_REQUESTS_PER_MINUTE`]
/// to each source in any minute.
#[derive(Debug, Clone)]
pub(crate) struct QueuePacer(pub(crate) octarr_tentacles::http::pace::Pacer);

impl Default for QueuePacer {
	fn default() -> Self {
		Self(octarr_tentacles::http::pace::Pacer::new(
			usize::try_from(reconcile::QUEUE_REQUESTS_PER_MINUTE).unwrap_or(1),
			reconcile::RECONCILE_EVERY,
		))
	}
}

/// What the last pass left for the next.
#[derive(Debug, Default)]
pub(crate) struct Observed {
	/// The last full read of the libraries.
	pub library: Option<Library>,
	/// The clocks; `None` until read back from the database.
	pub memory: Option<Memory>,
	/// What each finished download held when it was looked at.
	pub downloads: std::collections::HashMap<(String, String), DownloadFacts>,
	/// The last read of the queues and the download clients.
	pub queue: Option<QueueRead>,
	/// How many requests that read sent, which sets when the next may run.
	pub queue_cost: u64,
}

/// The webhooks' asks for a library read.
#[derive(Debug, Default)]
struct Hints {
	/// The apps named and not read since.
	pending: BTreeSet<String>,
	/// When each app's library was last read on a webhook's ask.
	read_at: HashMap<String, i64>,
}

/// How many webhook calls one app may make in [`WEBHOOK_WINDOW_MS`]. An app sends one per event;
/// a flood is not one.
pub const WEBHOOK_CALLS_PER_WINDOW: u32 = 20;

/// The window [`WEBHOOK_CALLS_PER_WINDOW`] counts over: a minute.
pub const WEBHOOK_WINDOW_MS: i64 = 60_000;

/// The one route open without a session or a token: an app's webhook, posted.
static OPEN_ROUTES: [OpenRoute; 1] = [OpenRoute {
	method: axum::http::Method::POST,
	path: "/webhooks/{app}",
}];

impl Shared {
	/// A healer's shared state with `settings`, for a test that hands it worlds itself.
	#[cfg(test)]
	pub(crate) fn with(settings: Settings) -> Self {
		Self {
			settings,
			..Self::default()
		}
	}

	pub(crate) const fn settings(&self) -> &Settings {
		&self.settings
	}

	/// Asks a coming pass to read `app`'s library again.
	pub(crate) fn hint(&self, app: &str) {
		self.hints
			.lock()
			.unwrap_or_else(PoisonError::into_inner)
			.pending
			.insert(app.to_owned());
	}

	/// The apps whose library this pass reads on a webhook's ask: every app named whose last such
	/// read is `cooldown` old. The others stay asked for. With `all`, a full read answers every
	/// ask.
	pub(crate) fn take_hints(&self, now: i64, cooldown: i64, all: bool) -> BTreeSet<String> {
		let mut hints = self.hints.lock().unwrap_or_else(PoisonError::into_inner);
		let hints = &mut *hints;
		let due: BTreeSet<String> = hints
			.pending
			.iter()
			.filter(|app| {
				all || hints
					.read_at
					.get(*app)
					.is_none_or(|last| now - last >= cooldown)
			})
			.cloned()
			.collect();
		for app in &due {
			hints.pending.remove(app);
			hints.read_at.insert(app.clone(), now);
		}
		due
	}

	/// Counts a webhook call of `app` at `now`; `false` once the app has used its window.
	pub(crate) fn admit(&self, app: &str, now: i64) -> bool {
		let mut calls = self.calls.lock().unwrap_or_else(PoisonError::into_inner);
		let (start, count) = calls.entry(app.to_owned()).or_insert((now, 0));
		if now - *start >= WEBHOOK_WINDOW_MS {
			*start = now;
			*count = 0;
		}
		if *count >= WEBHOOK_CALLS_PER_WINDOW {
			return false;
		}
		*count += 1;
		true
	}

	/// What the last pass left; the next pass gives it back with [`Shared::keep`]. A pass that
	/// never does (it timed out) leaves the next to start from the database.
	pub(crate) fn take(&self) -> Observed {
		std::mem::take(&mut *self.observed.lock().unwrap_or_else(PoisonError::into_inner))
	}

	/// Hands the playbooks the world a pass saw. One they have not taken yet is replaced: they
	/// act on the newest only, and on each at most once.
	pub(crate) fn offer(&self, world: crate::playbooks::repair::world::World) {
		// The owner's coverage choices are part of the world before anything acts on it
		let world = world.covered_as(&self.settings.coverage);
		*self.latest.lock().unwrap_or_else(PoisonError::into_inner) = Some(world.clone());
		self.heal
			.lock()
			.unwrap_or_else(PoisonError::into_inner)
			.world = Some(world);
	}

	pub(crate) fn keep(&self, observed: Observed) {
		*self.observed.lock().unwrap_or_else(PoisonError::into_inner) = observed;
	}

	fn metrics(&self, context: &Context) -> Result<Arc<Metrics>, MountError> {
		let mut slot = self.metrics.lock().unwrap_or_else(PoisonError::into_inner);
		if let Some(metrics) = slot.as_ref() {
			return Ok(Arc::clone(metrics));
		}
		let metrics = Arc::new(Metrics::register(context.metrics())?);
		*slot = Some(Arc::clone(&metrics));

		Ok(metrics)
	}
}

/// What `GET /api/v1/healer/status` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-status.ts"))]
pub struct HealerStatus {
	/// How many times the heartbeat job ran.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub beats: i64,
	/// When it last ran, in Unix milliseconds.
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub last_beat_at: Option<i64>,
	/// The apps the healer reaches, by name: the Sonarrs and Radarrs it needs one of, and the
	/// others it uses.
	pub apps: Vec<StatusApp>,
}

/// One app in [`HealerStatus`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-status.ts"))]
pub struct StatusApp {
	pub kind: Kind,
	pub name: String,
}

/// What the status route answers when the database does not.
#[derive(Serialize)]
struct Unanswered {
	error: &'static str,
	message: String,
}

/// The heartbeat as the table holds it: the runs and the last one.
async fn heartbeat(db: &ServiceDatabase) -> Result<(i64, Option<i64>), DbError> {
	db.read(|connection| {
		let row = connection
			.query_row(
				"SELECT beats, beat_at FROM healer_heartbeat WHERE id = 1",
				[],
				|row| Ok((row.get(0)?, row.get(1)?)),
			)
			.optional()?;

		Ok::<_, DbError>(row.map_or((0, None), |(beats, at)| (beats, Some(at))))
	})
	.await
}

/// The heartbeat and the apps the healer reads. Scrubbed like every answer of the healer: an
/// app's name is the owner's text, and nothing keeps it from matching another app's login.
async fn status(context: Context) -> Response {
	let answer = match heartbeat(context.db()).await {
		Ok((beats, last_beat_at)) => {
			let status = HealerStatus {
				beats,
				last_beat_at,
				apps: context
					.apps()
					.names()
					.into_iter()
					.map(|(kind, name)| StatusApp {
						kind,
						name: name.to_string(),
					})
					.collect(),
			};
			crate::explain::scrubbed_value(&context, status).map(|status| (StatusCode::OK, status))
		}
		Err(error) => Err(error),
	};
	match answer {
		Ok((code, status)) => json(code, &status),
		Err(error) => json(
			StatusCode::SERVICE_UNAVAILABLE,
			&Unanswered {
				error: "unavailable",
				message: context.apps().redactor().scrub(&error.to_string()),
			},
		),
	}
}

/// What Home says first of a pass that found `open` problems and `overdue` items past their
/// wait. The words agree with the status: whatever asks for attention is named.
fn headline(open: i64, overdue: i64, complete: bool, watching: &str) -> String {
	match (open, overdue) {
		(0, 0) if complete => format!("{watching}. Nothing needs attention."),
		(0, 0) => format!("{watching}. An app did not answer the last check."),
		// Past its wait with no problem opened for it yet
		(0, 1) => format!("1 item has waited too long. {watching}."),
		(0, overdue) => format!("{overdue} items have waited too long. {watching}."),
		(1, _) => format!("1 problem needs attention. {watching}."),
		(open, _) => format!("{open} problems need attention. {watching}."),
	}
}

/// What the last pass found; before the first, what each Sonarr and Radarr holds.
async fn summarize(context: &Context, deadline: Instant) -> Result<Summary, SummaryError> {
	let Some((pass, counts, series, movies)) = store::summary(context.db()).await? else {
		return counted(context, deadline).await;
	};
	let attention = counts.overdue > 0 || counts.incidents_open > 0 || !pass.complete;
	let status = if attention {
		SummaryStatus::Attention
	} else {
		SummaryStatus::Ok
	};
	// What wants a person comes first: the size of the library is the same every day
	let watching = format!("Watching {series} series and {movies} movies");
	let headline = headline(
		counts.incidents_open,
		counts.overdue,
		pass.complete,
		&watching,
	);
	let fact = |value: i64| usize::try_from(value).unwrap_or(0);

	Ok(Summary::new(status, headline)
		.fact("Problems", fact(counts.incidents_open))
		.fact("Missing", fact(counts.missing))
		.fact("Waiting too long", fact(counts.overdue))
		.fact("Not monitored", fact(counts.not_covered)))
}

/// Counts what each Sonarr and Radarr holds. One that does not answer makes the summary ask for
/// attention, and the others still count.
async fn counted(context: &Context, deadline: Instant) -> Result<Summary, SummaryError> {
	let apps = context.apps();
	let mut series = 0;
	let mut movies = 0;
	let mut silent = Vec::new();

	for sonarr in apps.all::<Sonarr>() {
		match sonarr.client.series(deadline).await {
			Ok(list) => series += list.len(),
			Err(_) => silent.push(sonarr.name.to_string()),
		}
	}

	for radarr in apps.all::<Radarr>() {
		match radarr.client.movies(deadline).await {
			Ok(list) => movies += list.len(),
			Err(_) => silent.push(radarr.name.to_string()),
		}
	}

	let (beats, _) = heartbeat(context.db()).await?;
	let summary = if silent.is_empty() {
		Summary::new(
			SummaryStatus::Ok,
			format!("Watching {series} series and {movies} movies"),
		)
	} else {
		Summary::new(
			SummaryStatus::Attention,
			format!("No answer from {}", silent.join(", ")),
		)
	};

	Ok(summary
		.fact("Series", series)
		.fact("Movies", movies)
		.fact("Heartbeats", usize::try_from(beats).unwrap_or(0)))
}

/// One beat: the row says when, and how many there were.
async fn beat(db: ServiceDatabase, beats: Counter<0>, now: i64) -> Result<(), JobError> {
	db.write(move |tx| {
		tx.execute(
			"INSERT INTO healer_heartbeat (id, beat_at, beats) VALUES (1, ?1, 1)
			ON CONFLICT (id) DO UPDATE SET beat_at = excluded.beat_at, beats = beats + 1",
			[now],
		)?;
		Ok::<_, DbError>(())
	})
	.await?;
	beats.inc([]);

	Ok(())
}

/// One pass of the import playbooks over the arrs' stuck downloads.
async fn import_pass(context: Context, shared: Arc<Shared>) -> Result<(), JobError> {
	use crate::playbooks::imports::{enrich, live, reviews::DbReviews};

	let reviews = DbReviews(context.db().clone());
	let arrs = Arc::new(live::ContextArrs(
		context.clone(),
		Arc::new(shared.settings.clone()),
	));
	let enricher = enrich::live(&shared.settings.import, arrs);
	live::pass(&context, &shared.settings, &reviews, enricher.as_ref()).await;
	Ok(())
}

impl Service for Healer {
	fn id(&self) -> &'static str {
		ID
	}

	fn title(&self) -> &'static str {
		"Healer"
	}

	fn needs(&self) -> Needs {
		Needs::new().one_of([Kind::Sonarr, Kind::Radarr]).uses([
			Kind::Prowlarr,
			Kind::QBittorrent,
			Kind::Transmission,
			Kind::Seerr,
			Kind::Jellyfin,
			Kind::Bazarr,
			// Watched for their health and counted in the request metrics
			Kind::FlareSolverr,
			Kind::Gluetun,
			Kind::Ntfy,
		])
	}

	fn migrations(&self) -> MigrationSet {
		MIGRATIONS
	}

	fn navigation(&self) -> Vec<NavEntry> {
		vec![NavEntry::new("Healer", "/healer/", 10)]
	}

	fn open_routes(&self) -> &'static [OpenRoute] {
		// The apps call their webhooks with the webhook's own secret, never a session or a token
		&OPEN_ROUTES
	}

	fn routes(&self, context: &Context) -> Result<Router, MountError> {
		self.shared
			.runtime
			.register(context.actions())
			.map_err(MountError)?;
		followup::register(context, &self.shared, &self.outcomes)?;
		context
			.verdicts()
			.provide(ID, HealerVerdicts::new(context.clone()));
		let import = crate::playbooks::imports::live::mount(context, &self.shared.settings)?;
		let router = crate::web::routes(context, &self.shared)
			.merge(crate::explain::routes(context))
			.merge(crate::content::routes(context))
			.merge(crate::reconcile::web::routes(context, &self.shared.runtime))
			.merge(followup::web::routes(context))
			.merge(import.router);
		let context = context.clone();
		let router = router.merge(crate::playbooks::repair::proposals::routes(
			&crate::playbooks::repair::proposals::Desk {
				actions: context.actions().clone(),
				pipeline: Arc::new(crate::playbooks::repair::pipeline::Live::new(
					context.clone(),
				)),
				latest: Arc::clone(&self.shared.latest),
			},
		));
		let router = router.route("/status", get(move || status(context.clone())));

		// A route that panics, for the end-to-end suite to show that a panic stays with the
		// service. A release build has no such route.
		#[cfg(debug_assertions)]
		let router = router.route("/panic", get(|| async { panic_on_purpose() }));

		Ok(router)
	}

	fn jobs(&self, context: &Context) -> Result<Vec<Job>, MountError> {
		let db = context.db().clone();
		let beats = context.metrics().counter(
			"heartbeats_total",
			"Runs of the healer's heartbeat job",
			[],
		)?;

		let metrics = self.shared.metrics(context)?;
		{
			// The request counts are the tentacles' audit's, read at every scrape
			let metrics = Arc::clone(&metrics);
			let context = context.clone();
			context
				.metrics()
				.clone()
				.collect_with(move || metrics.sent(|| crate::traffic::of(&context.apps())));
		}
		let reconcile = {
			let context = context.clone();
			let shared = Arc::clone(&self.shared);
			move |job| {
				reconcile::run(
					context.clone(),
					Arc::clone(&shared),
					Arc::clone(&metrics),
					job,
				)
			}
		};

		let pipeline: Arc<dyn crate::playbooks::repair::pipeline::Pipeline> = Arc::new(
			crate::playbooks::repair::pipeline::Live::new(context.clone()),
		);
		crate::playbooks::repair::heal::register(context.actions(), &pipeline)
			.map_err(|error| MountError(format!("the healer's playbooks: {error}")))?;
		let heal = {
			let context = context.clone();
			let shared = Arc::clone(&self.shared);
			move |job| {
				heal::run(
					context.clone(),
					Arc::clone(&shared),
					Arc::clone(&pipeline),
					job,
				)
			}
		};

		let import = {
			let context = context.clone();
			let shared = Arc::clone(&self.shared);
			move |_job| import_pass(context.clone(), Arc::clone(&shared))
		};

		let runtime = {
			let context = context.clone();
			let runtime = Arc::clone(&self.shared.runtime);
			move |job| crate::reconcile::run(context.clone(), Arc::clone(&runtime), job)
		};

		let outcomes = {
			let context = context.clone();
			let shared = Arc::clone(&self.shared);
			let outcomes = Arc::clone(&self.outcomes);
			move |job| {
				followup::job::run(
					context.clone(),
					Arc::clone(&shared),
					Arc::clone(&outcomes),
					job,
				)
			}
		};

		Ok(vec![
			context
				.job(heal::HEAL_JOB, heal::HEAL_EVERY, heal)
				.timeout(heal::TIMEOUT),
			context
				.job(RUNTIME_JOB, RUNTIME_EVERY, runtime)
				.timeout(RUNTIME_TIMEOUT),
			context.job("heartbeat", HEARTBEAT_EVERY, move |job| {
				beat(db.clone(), beats.clone(), job.now_ms())
			}),
			context.job(IMPORT_JOB, IMPORT_EVERY, import),
			context
				.job(RECONCILE_JOB, RECONCILE_EVERY, reconcile)
				.timeout(reconcile::TIMEOUT),
			context
				.job(
					followup::OUTCOMES_JOB,
					followup::job::OUTCOMES_EVERY,
					outcomes,
				)
				.timeout(followup::job::OUTCOMES_TIMEOUT),
		])
	}

	fn summary<'a>(
		&'a self,
		context: &'a Context,
		deadline: Instant,
	) -> BoxFuture<'a, Result<Summary, SummaryError>> {
		Box::pin(summarize(context, deadline))
	}
}

#[cfg(debug_assertions)]
fn panic_on_purpose() -> &'static str {
	panic!("the healer's test route panics on purpose")
}
