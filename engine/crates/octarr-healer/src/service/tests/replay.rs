//! Replays of library and queue shapes through the whole service: invented libraries served by
//! the mock apps, read through the real tentacles, reconciled by the job and read back through
//! the API. Every name, path and hash is made up; what is kept is the shape: how many seasons,
//! episodes, rows and transfers, and how they relate.
//!
//! Every test ends by checking that no write left octarr.

use std::collections::BTreeSet;
use std::net::TcpListener;
use std::sync::atomic::{AtomicI64, Ordering};

use axum::http::header::CONTENT_TYPE;
use octarr_core::config::Secret as ConfigSecret;
use octarr_mocks::Fault;
use octarr_mocks::jellyfin::{self as mock_jellyfin, JellyfinState, MockJellyfin};
use octarr_mocks::prowlarr::{self as mock_prowlarr, MockProwlarr, ProwlarrState};
use octarr_mocks::qbittorrent::{
	self as mock_qbittorrent, MockQBittorrent, QBittorrentState, Torrent, hash,
};
use octarr_mocks::radarr::{self as mock_radarr, MockRadarr, RadarrState};
use octarr_mocks::seerr::{self as mock_seerr, MockSeerr, SeerrState};
use octarr_tentacles::http::pace::{PaceClock, Pacer};
use octarr_tentacles::jellyfin::{self, Jellyfin};
use octarr_tentacles::prowlarr::{self, Prowlarr};
use octarr_tentacles::qbittorrent::{self, QBittorrent};
use octarr_tentacles::radarr::{self, Radarr};
use octarr_tentacles::seerr::{self, Seerr};

use super::*;
use crate::observe::read::ReadBudgets;
use crate::settings::Settings;

/// The apps a replay runs against, and the ones it finds unreachable.
struct Setup {
	sonarr: SonarrState,
	radarr: RadarrState,
	qbittorrent: QBittorrentState,
	prowlarr: ProwlarrState,
	/// A Jellyfin and a Seerr, for a replay that reads them.
	jellyfin: Option<JellyfinState>,
	seerr: Option<SeerrState>,
	settings: Settings,
	budgets: ReadBudgets,
	/// Apps configured at an address nothing listens on.
	unreachable: &'static [&'static str],
}

impl Setup {
	fn new(sonarr: SonarrState) -> Self {
		Self {
			sonarr,
			radarr: RadarrState::new(KEY),
			qbittorrent: QBittorrentState::new(KEY),
			prowlarr: ProwlarrState::new(KEY),
			jellyfin: None,
			seerr: None,
			settings: Settings::default(),
			budgets: ReadBudgets::default(),
			unreachable: &[],
		}
	}
}

/// The healer with every kind of app it reads, each a mock.
struct Replay {
	dir: Scratch,
	db: Database,
	registry: Registry,
	services: Services,
	jobs: Vec<Job>,
	router: Router,
	/// The healer as mounted, to reach what it shares between its jobs and routes.
	healer: Healer,
	connector: Connector,
	apps: Apps,
	settings: Settings,
	budgets: ReadBudgets,
	sonarr: MockSonarr,
	radarr: MockRadarr,
	qbittorrent: MockQBittorrent,
	prowlarr: MockProwlarr,
	jellyfin: Option<MockJellyfin>,
	seerr: Option<MockSeerr>,
	/// The job clock, in Unix milliseconds: each pass runs a minute after the last.
	clock: Arc<AtomicI64>,
	/// The queue reads' pacer, on the job clock, keeping a log of every request it let through.
	pacer: Pacer,
}

/// The job clock as the pacer sees it: a wait moves it on, as the minutes would.
struct JobClock(Arc<AtomicI64>);

impl PaceClock for JobClock {
	fn now_ms(&self) -> i64 {
		self.0.load(Ordering::Relaxed)
	}

	fn sleep_until(
		&self,
		at_ms: i64,
	) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
		self.0.fetch_max(at_ms, Ordering::Relaxed);
		Box::pin(std::future::ready(()))
	}
}

/// An address on this machine that nothing listens on.
fn closed_address() -> Result<String, Box<dyn std::error::Error>> {
	let listener = TcpListener::bind("127.0.0.1:0")?;
	let port = listener.local_addr()?.port();
	drop(listener);

	Ok(format!("http://127.0.0.1:{port}"))
}

/// What one mount of the healer over a database holds.
struct Mounted {
	db: Database,
	registry: Registry,
	services: Services,
	jobs: Vec<Job>,
	router: Router,
	healer: Healer,
}

async fn mount(
	dir: &Scratch,
	settings: &Settings,
	budgets: ReadBudgets,
	apps: &Apps,
	pacer: &Pacer,
) -> Result<Mounted, Box<dyn std::error::Error>> {
	let db = Database::open(dir.0.join("octarr.db"), DbOptions::default()).await?;
	let healer = Healer::with_read_budgets(settings.clone(), budgets, pacer.clone());
	let mut registrar = Registrar::new();
	registrar.register(healer.clone())?;
	db.migrate(&registrar.migrations()).await?;
	let registry = Registry::new();
	let (services, jobs) = registrar.mount(&Head {
		db: db.clone(),
		registry: registry.clone(),
		summaries: SummaryThreads::Caller,
	})?;
	let router = services.router();
	services.apply(apps, &BTreeSet::new());

	Ok(Mounted {
		db,
		registry,
		services,
		jobs,
		router,
		healer,
	})
}

impl Replay {
	#[expect(
		clippy::too_many_lines,
		reason = "Every mock started and configured, one after the other"
	)]
	async fn start(name: &str, setup: Setup) -> Result<Self, Box<dyn std::error::Error>> {
		let dir = Scratch::new(name)?;
		let sonarr = mock::start(setup.sonarr).await?;
		let radarr = mock_radarr::start(setup.radarr).await?;
		let qbittorrent = mock_qbittorrent::start(setup.qbittorrent).await?;
		let prowlarr = mock_prowlarr::start(setup.prowlarr).await?;
		let jellyfin = match setup.jellyfin {
			Some(state) => Some(mock_jellyfin::start(state).await?),
			None => None,
		};
		let seerr = match setup.seerr {
			Some(state) => Some(mock_seerr::start(state).await?),
			None => None,
		};

		let url = |name: &str, url: String| -> Result<String, Box<dyn std::error::Error>> {
			if setup.unreachable.contains(&name) {
				closed_address()
			} else {
				Ok(url)
			}
		};
		let connector = Connector::new()?;
		let mut apps = Apps::new()
			.with(
				"sonarr",
				Arc::new(Sonarr::new(
					&connector,
					"sonarr",
					Sonarr::settings(&url("sonarr", sonarr.url())?, Secret::new(KEY))?,
					// The job clock steps a minute a pass while the caches run on the real
					// one: every pass reads afresh, as minutes apart it would
					Options {
						queue_ttl: Duration::ZERO,
						library_ttl: Duration::ZERO,
						..Options::default()
					},
				)),
			)
			.with(
				"radarr",
				Arc::new(Radarr::new(
					&connector,
					"radarr",
					Radarr::settings(&url("radarr", radarr.url())?, Secret::new(KEY))?,
					radarr::Options {
						queue_ttl: Duration::ZERO,
						library_ttl: Duration::ZERO,
						..radarr::Options::default()
					},
				)),
			)
			.with(
				"qbittorrent",
				Arc::new(QBittorrent::new(
					&connector,
					"qbittorrent",
					QBittorrent::settings(
						&url("qbittorrent", qbittorrent.url())?,
						Secret::new(KEY),
					)?,
					qbittorrent::Options {
						transfers_ttl: Duration::ZERO,
						..qbittorrent::Options::default()
					},
				)),
			)
			.with(
				"prowlarr",
				Arc::new(Prowlarr::new(
					&connector,
					"prowlarr",
					Prowlarr::settings(&url("prowlarr", prowlarr.url())?, Secret::new(KEY))?,
					prowlarr::Options {
						indexers_ttl: Duration::ZERO,
						status_ttl: Duration::ZERO,
					},
				)),
			);
		if let Some(jellyfin) = &jellyfin {
			apps = apps.with(
				"jellyfin",
				Arc::new(Jellyfin::new(
					&connector,
					"jellyfin",
					Jellyfin::settings(&jellyfin.url(), Secret::new(KEY))?,
					jellyfin::Options::default(),
				)),
			);
		}
		if let Some(seerr) = &seerr {
			apps = apps.with(
				"seerr",
				Arc::new(Seerr::new(
					&connector,
					"seerr",
					Seerr::settings(&seerr.url(), Secret::new(KEY))?,
					seerr::Options::default(),
				)),
			);
		}
		let clock = Arc::new(AtomicI64::new(octarr_core::db::unix_ms()));
		let pacer = Pacer::with_clock(
			usize::try_from(crate::service::reconcile::QUEUE_REQUESTS_PER_MINUTE)?,
			Duration::from_mins(1),
			Arc::new(JobClock(Arc::clone(&clock))),
			true,
		);
		let mounted = mount(&dir, &setup.settings, setup.budgets, &apps, &pacer).await?;

		Ok(Self {
			dir,
			db: mounted.db,
			registry: mounted.registry,
			services: mounted.services,
			jobs: mounted.jobs,
			router: mounted.router,
			healer: mounted.healer,
			connector,
			apps,
			settings: setup.settings,
			budgets: setup.budgets,
			sonarr,
			radarr,
			qbittorrent,
			prowlarr,
			jellyfin,
			seerr,
			clock,
			pacer,
		})
	}

	/// The healer stopped and started again over the same database: nothing of the last
	/// passes is left but what they saved.
	async fn restart(self) -> Result<Self, Box<dyn std::error::Error>> {
		self.db.close().await?;
		let mounted = mount(
			&self.dir,
			&self.settings,
			self.budgets,
			&self.apps,
			&self.pacer,
		)
		.await?;

		Ok(Self {
			db: mounted.db,
			registry: mounted.registry,
			services: mounted.services,
			jobs: mounted.jobs,
			router: mounted.router,
			healer: mounted.healer,
			..self
		})
	}

	/// One run of the reconcile job, the next a minute later.
	async fn pass(&self) -> TestResult {
		self.pass_then(60_000).await
	}

	/// One run of the reconcile job, the next `ms` later: a webhook's refresh comes as soon as
	/// it is asked for.
	async fn pass_then(&self, ms: i64) -> TestResult {
		let job = self
			.jobs
			.iter()
			.find(|job| job.name() == RECONCILE_JOB)
			.ok_or("no reconcile job")?;
		let clock = Arc::clone(&self.clock);
		job.run_now(JobContext::detached_at(move || {
			clock.load(Ordering::Relaxed)
		}))
		.await?;
		self.clock.fetch_add(ms, Ordering::Relaxed);
		Ok(())
	}

	/// Moves the job clock on by `ms` besides the minute each pass takes.
	fn wait(&self, ms: i64) {
		self.clock.fetch_add(ms, Ordering::Relaxed);
	}

	async fn get(&self, path: &str) -> Result<Value, Box<dyn std::error::Error>> {
		let response = self
			.router
			.clone()
			.oneshot(Request::get(path).body(Body::empty())?)
			.await?;
		if !response.status().is_success() {
			return Err(format!("{path} answered {}", response.status()).into());
		}
		let body = to_bytes(response.into_body(), 16 << 20).await?;

		Ok(serde_json::from_slice(&body)?)
	}

	async fn overview(&self) -> Result<Value, Box<dyn std::error::Error>> {
		self.get("/api/v1/healer/overview").await
	}

	async fn post(
		&self,
		path: &str,
		secret: Option<&str>,
		body: Vec<u8>,
	) -> Result<(u16, Value), Box<dyn std::error::Error>> {
		let mut request = Request::post(path).header(CONTENT_TYPE, "application/json");
		if let Some(secret) = secret {
			request = request.header(crate::web::SECRET_HEADER, secret);
		}
		let response = self
			.router
			.clone()
			.oneshot(request.body(Body::from(body))?)
			.await?;
		let status = response.status().as_u16();
		let body = to_bytes(response.into_body(), 1 << 20).await?;

		Ok((status, serde_json::from_slice(&body).unwrap_or(Value::Null)))
	}

	/// Checks that no write reached any app, by the tentacles' own count and by what the mocks
	/// saw, and closes the database.
	async fn finish(self) -> TestResult {
		assert_eq!(self.connector.audit().snapshot().writes_sent(), 0);
		assert_eq!(self.sonarr.writes().len(), 0);
		assert_eq!(self.radarr.writes().len(), 0);
		assert_eq!(self.qbittorrent.writes().len(), 0);
		assert_eq!(self.prowlarr.writes().len(), 0);
		self.db.close().await?;
		Ok(())
	}
}

/// A monitored series with these seasons, each `(number, monitored)`.
fn show(id: i64, seasons: &[(i64, bool)]) -> Value {
	let mut value = mock::series(id, &format!("Invented Show {id}"));
	value["seasons"] = Value::Array(
		seasons
			.iter()
			.map(|(number, monitored)| json!({ "seasonNumber": number, "monitored": monitored }))
			.collect(),
	);
	value
}

/// An episode that aired years ago, with its file or without.
fn aired(
	id: i64,
	series: i64,
	season: i64,
	number: i64,
	file: Option<i64>,
	watched: bool,
) -> Value {
	let mut value = mock::episode(id, series, season, number, file);
	let day = number.clamp(1, 28);
	value["airDate"] = json!(format!("20{:02}-03-{day:02}", 10 + season));
	value["airDateUtc"] = json!(format!("20{:02}-03-{day:02}T02:00:00Z", 10 + season));
	value["monitored"] = json!(watched);
	value
}

/// Adds a season of `episodes` episodes, of which the first `present` have their file.
fn season(
	state: &mut SonarrState,
	series: i64,
	number: i64,
	episodes: i64,
	present: i64,
	monitored: bool,
) {
	for episode in 1..=episodes {
		let id = series * 10_000 + number * 100 + episode;
		let file = (episode <= present).then_some(id);
		state
			.episodes
			.push(aired(id, series, number, episode, file, monitored));
		if let Some(file) = file {
			state
				.episode_files
				.push(mock::episode_file(file, series, number));
		}
	}
}

/// A queue row for an episode whose download id is the torrent [`hash`] of `id`.
fn row(id: i64, series: Option<i64>, episode: Option<i64>, season: Option<i64>) -> Value {
	let mut value = mock::queue_item(id, series, episode, &format!("Invented.Release.{id}"));
	value["seasonNumber"] = json!(season);
	value
}

fn count(value: &Value, field: &str) -> i64 {
	value["counts"][field].as_i64().unwrap_or(-1)
}

fn state_count(overview: &Value, state: &str) -> i64 {
	overview["states"]
		.as_array()
		.into_iter()
		.flatten()
		.find(|entry| entry["state"] == state)
		.and_then(|entry| entry["count"].as_i64())
		.unwrap_or(0)
}

fn incidents_of(overview: &Value, cause: &str) -> usize {
	overview["incidents"]
		.as_array()
		.into_iter()
		.flatten()
		.filter(|incident| incident["cause"] == cause)
		.count()
}

/// Nine series with three monitored seasons each, every one of them short a few episodes, and a
/// fourth season that is whole: `(episodes, present)` per season comes from the series and the
/// season number, so the gaps differ.
fn gapped_library() -> (SonarrState, i64, usize) {
	let mut state = SonarrState::new(KEY);
	let mut missing = 0;
	let mut gaps = 0;

	for series in 1..=9 {
		state.series.push(show(
			series,
			&[(0, false), (1, true), (2, true), (3, true), (4, true)],
		));
		for number in 1..=3 {
			let episodes = 6 + (series + number) % 5;
			let present = (series * 3 + number) % episodes;
			season(&mut state, series, number, episodes, present, true);
			missing += episodes - present;
			gaps += 1;
		}
		season(&mut state, series, 4, 8, 8, true);
	}

	(state, missing, gaps)
}

#[tokio::test]
async fn every_gapped_season_is_found_and_the_missing_count_is_the_apps() -> TestResult {
	let (state, missing, gaps) = gapped_library();
	let replay = Replay::start("gaps", Setup::new(state)).await?;

	replay.pass().await?;

	let overview = replay.overview().await?;
	assert_eq!(count(&overview, "missing"), missing);
	assert_eq!(count(&overview, "notCovered"), 0);
	assert_eq!(overview["lastPass"]["kind"], "full");
	assert_eq!(overview["lastPass"]["complete"], true);

	let library = replay.get("/api/v1/healer/library").await?;
	let cells: Vec<&Value> = library["series"]
		.as_array()
		.into_iter()
		.flatten()
		.flat_map(|series| series["seasons"].as_array().into_iter().flatten())
		.collect();
	let gapped = cells
		.iter()
		.filter(|cell| cell["status"] == "missing")
		.count();
	let whole = cells
		.iter()
		.filter(|cell| cell["status"] == "complete")
		.count();
	let summed: i64 = cells
		.iter()
		.filter_map(|cell| cell["missing"].as_i64())
		.sum();

	assert_eq!(gapped, gaps);
	assert_eq!(whole, 9);
	assert_eq!(summed, missing);
	assert_eq!(library["totals"]["missing"], missing);
	replay.finish().await
}

#[tokio::test]
async fn downloads_that_are_starting_are_joined_to_their_rows() -> TestResult {
	let mut state = SonarrState::new(KEY);
	let mut client = QBittorrentState::new(KEY);
	let starting = 10;
	state.series.push(show(1, &[(1, true)]));
	season(&mut state, 1, 1, starting, 0, true);
	for n in 1..=starting {
		let episode = 10_000 + 100 + n;
		let mut queued = row(n, Some(1), Some(episode), Some(1));
		queued["status"] = json!("queued");
		state.queue.push(queued);
		// Half fetch their metadata, half have it and wait for their first piece
		let torrent_state = if n % 2 == 0 { "metaDL" } else { "downloading" };
		let mut torrent = Torrent::new(
			&hash(u32::try_from(n)?),
			&format!("Invented.Release.{n}"),
			torrent_state,
		);
		torrent.progress = 0.0;
		torrent.downloaded = 0;
		client.add(torrent);
	}
	let mut setup = Setup::new(state);
	setup.qbittorrent = client;
	let replay = Replay::start("starting", setup).await?;

	replay.pass().await?;

	let queue = replay.get("/api/v1/healer/queue").await?;
	let rows = queue["rows"].as_array().ok_or("rows")?;
	assert_eq!(rows.len(), usize::try_from(starting)?);
	assert!(rows.iter().all(|row| row["link"] == "joined"));
	assert!(rows.iter().all(|row| row["transfer"].is_object()));
	assert_eq!(queue["transfers"].as_array().map(Vec::len), Some(0));

	let overview = replay.overview().await?;
	assert_eq!(count(&overview, "ghosts"), 0);
	assert_eq!(
		state_count(&overview, "no_metadata") + state_count(&overview, "downloading"),
		starting
	);
	replay.finish().await
}

#[tokio::test]
async fn rows_the_client_no_longer_has_turn_ghost_after_the_reads_the_policy_asks() -> TestResult {
	let mut state = SonarrState::new(KEY);
	let redundant = 97;
	let orphans = 2;
	state.series.push(show(1, &[(1, true)]));
	season(&mut state, 1, 1, redundant, redundant, true);
	for n in 1..=redundant {
		// Rows for episodes that already have their file, whose downloads are long gone
		let mut dead = row(n, Some(1), Some(10_000 + 100 + n), Some(1));
		dead["status"] = json!("completed");
		dead["trackedDownloadState"] = json!("importPending");
		dead["episodeHasFile"] = json!(true);
		state.queue.push(dead);
	}
	for n in 1..=orphans {
		// Rows the app could not match to a series
		let mut orphan = row(1_000 + n, None, None, None);
		orphan["status"] = json!("completed");
		orphan["trackedDownloadStatus"] = json!("warning");
		orphan["trackedDownloadState"] = json!("importBlocked");
		state.queue.push(orphan);
	}
	let mut setup = Setup::new(state);
	setup.qbittorrent = QBittorrentState::new(KEY);
	let replay = Replay::start("ghosts", setup).await?;

	replay.pass().await?;
	let first = replay.overview().await?;
	assert_eq!(count(&first, "queueRows"), redundant + orphans);
	assert_eq!(count(&first, "unknownSeries"), orphans);
	assert_eq!(count(&first, "ghosts"), 0);

	replay.pass().await?;
	let second = replay.overview().await?;
	assert_eq!(count(&second, "ghosts"), redundant + orphans);
	assert_eq!(second["lastPass"]["kind"], "queue");

	let queue = replay.get("/api/v1/healer/queue").await?;
	let rows = queue["rows"].as_array().ok_or("rows")?;
	let unknown = rows
		.iter()
		.filter(|row| row["unknownSeries"] == true && row["kind"] == "unknown")
		.count();
	assert_eq!(unknown, usize::try_from(orphans)?);
	assert!(rows.iter().all(|row| row["link"] == "ghost"));
	assert!(rows.iter().all(|row| row["cause"] == "F-Q9"));
	replay.finish().await
}

/// Six monitored series with seasons nobody monitors after the ones that are: `(monitored
/// seasons, unmonitored seasons)` per series, sixteen unmonitored seasons in all.
const UNCOVERED: [(i64, i64); 6] = [(1, 4), (2, 3), (1, 3), (3, 2), (2, 2), (1, 2)];

/// The episodes of each unmonitored season, in the order [`UNCOVERED`] lists them: 156 aired
/// episodes nobody watches for.
const UNCOVERED_EPISODES: [i64; 16] = [10, 9, 10, 8, 12, 9, 10, 8, 10, 11, 10, 9, 9, 10, 11, 10];

#[tokio::test]
async fn aired_seasons_nobody_monitors_are_not_covered_and_not_missing() -> TestResult {
	let mut state = SonarrState::new(KEY);
	let mut unmonitored = 0;
	let mut sizes = UNCOVERED_EPISODES.into_iter();

	for (series, (watched, unwatched)) in (1..).zip(UNCOVERED) {
		let seasons: Vec<(i64, bool)> = std::iter::once((0, false))
			.chain((1..=watched).map(|number| (number, true)))
			.chain((watched + 1..=watched + unwatched).map(|number| (number, false)))
			.collect();
		state.series.push(show(series, &seasons));
		for number in 1..=watched + unwatched {
			let monitored = number <= watched;
			let episodes = if monitored {
				5 + (series + number) % 7
			} else {
				sizes.next().ok_or("a size for every unmonitored season")?
			};
			let present = if monitored { episodes } else { 0 };
			season(&mut state, series, number, episodes, present, monitored);
			unmonitored += i64::from(!monitored);
		}
		// A special nobody monitors is never counted
		season(&mut state, series, 0, 2, 0, false);
	}
	let replay = Replay::start("coverage", Setup::new(state)).await?;

	replay.pass().await?;

	let overview = replay.overview().await?;
	assert_eq!(sizes.next(), None);
	assert_eq!(unmonitored, 16);
	assert_eq!(count(&overview, "missing"), 0);
	assert_eq!(count(&overview, "notCovered"), 156);
	assert_eq!(incidents_of(&overview, "F-R7"), UNCOVERED.len());

	let library = replay.get("/api/v1/healer/library").await?;
	assert_eq!(library["totals"]["seasonsUnmonitored"], 16);
	assert_eq!(library["totals"]["notCovered"], 156);
	assert_eq!(library["totals"]["missing"], 0);
	let cells = library["series"]
		.as_array()
		.into_iter()
		.flatten()
		.flat_map(|series| series["seasons"].as_array().into_iter().flatten())
		.filter(|cell| cell["status"] == "not_covered")
		.count();
	assert_eq!(cells, usize::try_from(unmonitored)?);
	replay.finish().await
}

/// Each way a Sonarr can fail a pass: how the pass records it, and the incident it opens. A
/// hanging Sonarr is waited for on the real clock, a second for each read, since the other
/// mocks answer over sockets a paused clock would not wait for.
#[tokio::test]
async fn an_app_that_fails_is_one_incident_and_the_pass_goes_on() -> TestResult {
	let cases = [
		(Some(Fault::Timeout), "timeout", "F-C6"),
		(Some(Fault::Unauthorized), "unauthorized", "F-C9"),
		(Some(Fault::ServerError(503)), "server_error", "F-C6"),
		(None, "unreachable", "F-C6"),
	];

	for (fault, reach, cause) in cases {
		let (state, _, _) = gapped_library();
		let mut setup = Setup::new(state);
		setup.budgets = ReadBudgets {
			library: Duration::from_secs(1),
			queue: Duration::from_secs(1),
		};
		if fault.is_none() {
			setup.unreachable = &["sonarr"];
		}
		let replay = Replay::start(reach, setup).await?;
		if let Some(fault) = fault {
			replay.sonarr.inject("*", fault);
		}

		replay.pass().await?;

		let overview = replay.overview().await?;
		let sonarr = overview["apps"]
			.as_array()
			.into_iter()
			.flatten()
			.find(|app| app["name"] == "sonarr")
			.ok_or("no sonarr row")?;
		assert_eq!(sonarr["reach"], reach, "{reach}");
		assert_eq!(overview["lastPass"]["complete"], false, "{reach}");
		let expected = crate::cause::Cause::from_id(cause)?;
		assert_eq!(incidents_of(&overview, expected.id()), 1, "{reach}");
		// The other apps were read all the same
		let radarr = overview["apps"]
			.as_array()
			.into_iter()
			.flatten()
			.find(|app| app["name"] == "radarr")
			.ok_or("no radarr row")?;
		assert_eq!(radarr["reach"], "up", "{reach}");
		replay.finish().await?;
	}
	Ok(())
}

#[tokio::test]
async fn everything_behind_the_vpn_down_at_once_is_a_single_incident() -> TestResult {
	let (state, _, _) = gapped_library();
	let mut setup = Setup::new(state);
	setup.settings.vpn_apps = BTreeSet::from(["qbittorrent".to_owned(), "prowlarr".to_owned()]);
	setup.unreachable = &["qbittorrent", "prowlarr"];
	let replay = Replay::start("vpn", setup).await?;

	replay.pass().await?;

	let overview = replay.overview().await?;
	assert_eq!(incidents_of(&overview, "F-Q7"), 1);
	assert_eq!(incidents_of(&overview, "F-C6"), 0);
	assert_eq!(count(&overview, "incidentsOpen"), 1);
	replay.finish().await
}

#[tokio::test]
async fn a_minute_s_pass_reads_each_queue_and_client_once_and_quickly() -> TestResult {
	let (state, _, _) = gapped_library();
	let replay = Replay::start("load", Setup::new(state)).await?;
	replay.pass().await?;
	replay.sonarr.forget_requests();
	replay.radarr.forget_requests();
	replay.qbittorrent.forget_requests();
	replay.prowlarr.forget_requests();
	let started = std::time::Instant::now();

	replay.pass().await?;

	let took = started.elapsed();
	let overview = replay.overview().await?;
	assert_eq!(overview["lastPass"]["kind"], "queue");
	let queue_reads = replay.sonarr.requests().len()
		+ replay.radarr.requests().len()
		+ replay.qbittorrent.requests().len();
	assert!(queue_reads <= 6, "{queue_reads} requests");
	assert_eq!(replay.prowlarr.requests().len(), 0);
	assert!(took < Duration::from_secs(10), "{took:?}");
	replay.finish().await
}

#[tokio::test]
async fn a_full_pass_over_the_mocks_takes_seconds() -> TestResult {
	let (state, _, _) = gapped_library();
	let replay = Replay::start("full", Setup::new(state)).await?;
	let started = std::time::Instant::now();

	replay.pass().await?;

	assert!(started.elapsed() < Duration::from_secs(10));
	replay.finish().await
}

#[tokio::test]
async fn the_webhook_is_not_there_without_a_secret() -> TestResult {
	let replay = Replay::start("webhook-off", Setup::new(SonarrState::new(KEY))).await?;

	let (status, _) = replay
		.post(
			"/api/v1/healer/webhooks/sonarr",
			Some("anything"),
			b"{}".to_vec(),
		)
		.await?;

	assert_eq!(status, 404);
	Ok(())
}

#[tokio::test]
async fn the_webhook_takes_the_right_secret_and_asks_for_a_full_pass() -> TestResult {
	let secret = "an-invented-secret-long-enough";
	let mut setup = Setup::new(gapped_library().0);
	setup.settings.webhook_secret = Some(ConfigSecret::new(secret.to_owned()));
	let replay = Replay::start("webhook", setup).await?;
	replay.pass().await?;
	let path = "/api/v1/healer/webhooks/sonarr";

	let (wrong, _) = replay
		.post(path, Some("not-the-secret"), b"{}".to_vec())
		.await?;
	let (missing, _) = replay.post(path, None, b"{}".to_vec()).await?;
	let (unknown, _) = replay
		.post(
			"/api/v1/healer/webhooks/elsewhere",
			Some(secret),
			b"{}".to_vec(),
		)
		.await?;
	let (large, _) = replay
		.post(
			path,
			Some(secret),
			vec![b' '; crate::web::WEBHOOK_BODY_LIMIT + 1],
		)
		.await?;
	let (test, test_body) = replay
		.post(path, Some(secret), br#"{"eventType":"Test"}"#.to_vec())
		.await?;
	replay.pass().await?;
	let after_test = replay.overview().await?;
	let (grab, grab_body) = replay
		.post(path, Some(secret), br#"{"eventType":"Grab"}"#.to_vec())
		.await?;
	replay.pass().await?;
	let after_grab = replay.overview().await?;

	assert_eq!((wrong, missing, unknown, large), (401, 401, 404, 413));
	assert_eq!((test, grab), (202, 202));
	assert_eq!(test_body, json!({ "refresh": false }));
	assert_eq!(grab_body, json!({ "refresh": true }));
	assert_eq!(after_test["lastPass"]["kind"], "queue");
	assert_eq!(after_grab["lastPass"]["kind"], "full");
	replay.finish().await
}

#[tokio::test]
async fn home_says_what_the_last_pass_found() -> TestResult {
	let (state, missing, _) = gapped_library();
	let replay = Replay::start("summary", Setup::new(state)).await?;
	replay.pass().await?;

	let summaries = replay
		.services
		.summaries(tokio::time::Instant::now() + Duration::from_secs(10))
		.await;

	let [summary] = summaries.as_slice() else {
		return Err("one summary".into());
	};
	let SummaryOutcome::On { summary } = &summary.outcome else {
		return Err(format!("{:?}", summary.outcome).into());
	};
	let fact = |label: &str| {
		summary
			.facts
			.iter()
			.find(|fact| fact.label == label)
			.map(|fact| fact.count)
	};
	// Episodes that aired years ago are long past their budget, so every gap is a problem
	let problems = fact("Problems").unwrap_or_default();
	assert!(problems > 0, "{summary:?}");
	assert_eq!(
		summary.headline,
		format!(
			"{problems} problem{} attention. Watching 9 series and 0 movies.",
			if problems == 1 { " needs" } else { "s need" }
		)
	);
	assert_eq!(fact("Missing"), Some(u64::try_from(missing)?));
	assert_eq!(fact("Waiting too long"), Some(u64::try_from(missing)?));
	replay.finish().await
}

#[tokio::test]
async fn a_pass_writes_the_healer_s_metrics() -> TestResult {
	let (state, missing, _) = gapped_library();
	let replay = Replay::start("metrics", Setup::new(state)).await?;

	replay.pass().await?;

	let text = replay.registry.render();
	for line in [
		format!("octarr_healer_items_missing {missing}"),
		format!("octarr_healer_items_overdue {missing}"),
		"octarr_healer_items_unexplained ".to_owned(),
		"octarr_healer_items_total{state=\"complete\"} ".to_owned(),
		"octarr_healer_incidents_open".to_owned(),
		"octarr_healer_unknown_messages_total".to_owned(),
		"octarr_healer_last_reconcile_timestamp_seconds ".to_owned(),
		"octarr_healer_reconcile_runs_total{pass=\"full\",result=\"complete\"} 1".to_owned(),
		"octarr_healer_reconcile_duration_seconds_count{pass=\"full\"} 1".to_owned(),
		"octarr_healer_tentacle_writes_total{app=\"sonarr\"} 0".to_owned(),
		"octarr_healer_tentacle_reads_total{app=\"sonarr\"} ".to_owned(),
	] {
		assert!(text.contains(&line), "{line} is not in\n{text}");
	}
	replay.finish().await
}

mod sources;
