//! The engine as a whole and the download clients: nothing asks them anything while no page that
//! shows downloads is open, the Home summary and the health job included.

use std::collections::BTreeSet;
use std::error::Error;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::body::Body;
use http_body_util::BodyExt as _;
use octarr_core::config::Env;
use octarr_core::config::files::AppsConfig;
use octarr_core::db::{Database, DbOptions};
use octarr_core::jobs::JobContext;
use octarr_mocks::qbittorrent::{self as qmock, MockQBittorrent, QBittorrentState};
use octarr_mocks::sonarr::{self as smock, MockSonarr, SonarrState};
use octarr_mocks::transmission::{self as tmock, MockTransmission, TransmissionState};
use serde_json::Value;
use tokio::io::AsyncReadExt as _;
use tokio::net::TcpListener;
use tower::ServiceExt as _;

use super::*;

const KEY: &str = "engine-test-key";
const USER: &str = "example-user";
const PASSWORD: &str = "example-password";

/// A directory of its own, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
	fn new() -> Result<Self, std::io::Error> {
		static NEXT: AtomicU32 = AtomicU32::new(0);

		let dir = std::env::temp_dir().join(format!(
			"octarr-services-{}-{}",
			std::process::id(),
			NEXT.fetch_add(1, Ordering::Relaxed)
		));
		std::fs::create_dir_all(&dir)?;
		Ok(Self(dir))
	}
}

impl Drop for Scratch {
	fn drop(&mut self) {
		let _ = std::fs::remove_dir_all(&self.0);
	}
}

/// `work`, or an error after 10 s.
async fn bounded<T>(work: impl Future<Output = T>) -> Result<T, Box<dyn Error>> {
	tokio::time::timeout(Duration::from_secs(10), work)
		.await
		.map_err(|_| "waited too long".into())
}

/// The engine's services and apps, mounted as the binary mounts them, and a mock of each app.
struct Engine {
	scratch: Scratch,
	db: Database,
	events: Events,
	registry: Registry,
	mounted: Mounted,
	router: Router,
	sonarr: MockSonarr,
	qbittorrent: MockQBittorrent,
	transmission: MockTransmission,
}

impl Engine {
	async fn start() -> Result<Self, Box<dyn Error>> {
		let scratch = Scratch::new()?;
		// The app is not served here; the engine only needs to know where it would be
		let web = scratch.0.join("web");
		std::fs::create_dir_all(web.join("src"))?;
		std::fs::write(web.join("src/start.ts"), "")?;
		let env: Env = [("OCTARR_WEB_DIR", web.to_string_lossy().into_owned())]
			.into_iter()
			.collect();
		let config = Config::from_env(&env, &scratch.0)?;
		let db = Database::open(scratch.0.join("octarr.db"), DbOptions::default()).await?;
		let registrar = registrar()?;
		db.migrate(&registrar.migrations()).await?;
		let events = Events::new(0);
		let registry = Registry::new();
		let mounted = mount(registrar, &config, &db, &registry, events.clone()).await?;
		let router = mounted.routes();
		let engine = Self {
			scratch,
			db,
			events,
			registry,
			mounted,
			router,
			sonarr: smock::start(SonarrState::example(KEY)).await?,
			qbittorrent: qmock::start(QBittorrentState::example(KEY)).await?,
			transmission: tmock::start(TransmissionState::example(USER, PASSWORD)).await?,
		};
		engine.configure()?;

		Ok(engine)
	}

	/// The apps, as a config directory with their secrets in the environment would give them.
	fn configure(&self) -> Result<(), Box<dyn Error>> {
		self.configure_with("")
	}

	/// The apps, and the `[[apps]]` tables of `more`.
	fn configure_with(&self, more: &str) -> Result<(), Box<dyn Error>> {
		let dir = self.scratch.0.join("config");
		std::fs::create_dir_all(&dir)?;
		std::fs::write(
			dir.join("apps.toml"),
			format!(
				"[[apps]]\nkind = \"sonarr\"\nname = \"tv\"\nurl = \"{}\"\nkey_env = \"TV_KEY\"\n\n\
				 [[apps]]\nkind = \"qbittorrent\"\nname = \"torrents\"\nurl = \"{}\"\n\
				 key_env = \"TORRENTS_KEY\"\n\n\
				 [[apps]]\nkind = \"transmission\"\nname = \"daemon\"\nurl = \"{}\"\n\
				 username = \"{USER}\"\npassword_env = \"DAEMON_PASSWORD\"\n\n{more}",
				self.sonarr.url(),
				self.qbittorrent.url(),
				self.transmission.url()
			),
		)?;
		let env: Env = [
			("TV_KEY", KEY),
			("TORRENTS_KEY", KEY),
			("DAEMON_PASSWORD", PASSWORD),
		]
		.into_iter()
		.collect();
		let config = AppsConfig::load(Some(&dir), &env, &[])?;
		let services = self.mounted.services.clone();

		self.mounted
			.apps
			.apply(config, |apps| services.apply(apps, &BTreeSet::new()))
			.map_err(|problems| problems.join("; "))?;
		Ok(())
	}

	/// One run of the job that probes the apps, as each minute brings.
	async fn health_job(&self) -> Result<(), Box<dyn Error>> {
		AppRegistry::job(&self.mounted.apps)
			.run_now(JobContext::detached())
			.await?;
		Ok(())
	}

	async fn get(&self, path: &str) -> Result<Value, Box<dyn Error>> {
		let response = self
			.router
			.clone()
			.oneshot(http::Request::get(path).body(Body::empty())?)
			.await?;
		let bytes = response.into_body().collect().await?.to_bytes();

		Ok(serde_json::from_slice(&bytes)?)
	}

	/// Home drawn a few times, and the health job's minute come round as often.
	async fn a_few_minutes_of_home(&self) -> Result<Value, Box<dyn Error>> {
		let mut home = Value::Null;

		for _ in 0..3 {
			self.health_job().await?;
			home = self.get("/api/v1/core/home").await?;
		}

		Ok(home)
	}

	/// The value of `octarr_app_up` for the app `name` of `kind`, as a scrape of `/metrics` reads it.
	fn up(&self, name: &str, kind: &str) -> Option<String> {
		let series = format!("octarr_app_up{{app=\"{name}\",kind=\"{kind}\"}} ");

		self.registry
			.render()
			.lines()
			.find_map(|line| line.strip_prefix(&series).map(str::to_owned))
	}

	/// The requests each download client got.
	fn asked(&self) -> (usize, usize) {
		(
			self.qbittorrent.requests().len(),
			self.transmission.requests().len(),
		)
	}
}

/// The app called `name` in the Apps page's answer.
fn app<'a>(apps: &'a Value, name: &str) -> &'a Value {
	apps["apps"]
		.as_array()
		.and_then(|apps| apps.iter().find(|app| app["name"] == name))
		.unwrap_or(&Value::Null)
}

#[tokio::test]
async fn the_download_clients_hear_nothing_until_a_downloads_page_watches()
-> Result<(), Box<dyn Error>> {
	let engine = Engine::start().await?;

	// No Downloads page: Home is drawn, the health job runs, minute after minute
	let home = engine.a_few_minutes_of_home().await?;
	let apps = engine.get("/api/v1/core/apps").await?;
	let unwatched = engine.asked();
	let sonarr_probed = engine.sonarr.requests().len();

	// A Downloads page opens its stream
	let mut subscription = engine.events.subscribe();
	let page = engine.events.watches().hold(&["downloads".to_owned()]);
	bounded(async {
		loop {
			let change = subscription.next().await?;

			if change
				.topics
				.iter()
				.any(|topic| topic.starts_with("downloads."))
			{
				return Ok::<_, Box<dyn Error>>(());
			}
		}
	})
	.await??;
	engine.health_job().await?;
	let watched = engine.asked();
	let watched_apps = engine.get("/api/v1/core/apps").await?;

	// It closes: nothing more, however often Home is drawn and the job runs
	drop(page);
	for _ in 0..100 {
		tokio::task::yield_now().await;
	}
	let closed = engine.asked();
	let home_after = engine.a_few_minutes_of_home().await?;

	assert_eq!(unwatched, (0, 0));
	// The other apps are probed as ever
	assert!(sonarr_probed > 0);
	assert_eq!(
		home["apps"]["idle"],
		serde_json::json!(["daemon", "torrents"])
	);
	assert_eq!(home["apps"]["unreachable"], serde_json::json!([]));
	let downloads = home["services"]
		.as_array()
		.and_then(|services| services.iter().find(|one| one["id"] == "downloads"))
		.cloned()
		.unwrap_or_default();
	assert!(
		downloads["outcome"]["summary"]["headline"]
			.as_str()
			.is_some_and(|headline| headline.starts_with("Not asked yet")),
		"{downloads}"
	);
	for name in ["torrents", "daemon"] {
		assert_eq!(app(&apps, name)["health"]["onDemand"], true);
		assert_eq!(app(&apps, name)["health"]["idle"], true);
		assert_eq!(app(&apps, name)["health"]["checkedAt"], Value::Null);
		// Asked, and probed, while the page watched
		assert_eq!(app(&watched_apps, name)["health"]["idle"], false);
		assert_ne!(app(&watched_apps, name)["health"]["checkedAt"], Value::Null);
	}
	assert_eq!(app(&apps, "tv")["health"]["onDemand"], false);
	assert!(watched.0 > 0 && watched.1 > 0, "{watched:?}");
	assert_eq!(engine.asked(), closed);
	// Home now sums up what the clients said while the page was open
	assert_eq!(home_after["apps"]["idle"], serde_json::json!([]));
	assert_eq!(engine.qbittorrent.writes(), Vec::new());
	assert_eq!(engine.transmission.writes(), Vec::new());
	engine.db.close().await?;
	Ok(())
}

/// Each connection's request line, and whether its client hung up.
type Connections = Arc<Mutex<Vec<(String, Arc<AtomicBool>)>>>;

/// An app that takes every connection and never answers: the request line of each, and whether
/// its client hung up.
struct Stuck {
	url: String,
	asked: Connections,
}

impl Stuck {
	async fn start() -> Result<Self, Box<dyn Error>> {
		let listener = TcpListener::bind("127.0.0.1:0").await?;
		let url = format!("http://{}", listener.local_addr()?);
		let asked: Connections = Arc::new(Mutex::new(Vec::new()));
		let seen = Arc::clone(&asked);

		tokio::spawn(async move {
			while let Ok((mut stream, _)) = listener.accept().await {
				let seen = Arc::clone(&seen);

				tokio::spawn(async move {
					let closed = Arc::new(AtomicBool::new(false));
					let mut buffer = [0_u8; 1024];
					let mut first = true;

					// Reads until the client hangs up, and notes the request line on the way
					while let Ok(read) = stream.read(&mut buffer).await {
						let Some(bytes) = buffer.get(..read).filter(|bytes| !bytes.is_empty())
						else {
							break;
						};

						if std::mem::take(&mut first) {
							let line = String::from_utf8_lossy(bytes);
							let path = line.split_whitespace().nth(1).unwrap_or_default();
							seen.lock()
								.unwrap_or_else(PoisonError::into_inner)
								.push((path.to_owned(), Arc::clone(&closed)));
						}
					}

					closed.store(true, Ordering::SeqCst);
				});
			}
		});

		Ok(Self { url, asked })
	}

	/// The path of every request so far.
	fn asked(&self) -> Vec<String> {
		self.lock().iter().map(|(path, _)| path.clone()).collect()
	}

	/// Whether every connection that asked for `path` was hung up on.
	fn hung_up(&self, path: &str) -> bool {
		self.lock()
			.iter()
			.filter(|(asked, _)| asked == path)
			.all(|(_, closed)| closed.load(Ordering::SeqCst))
	}

	fn lock(&self) -> std::sync::MutexGuard<'_, Vec<(String, Arc<AtomicBool>)>> {
		self.asked.lock().unwrap_or_else(PoisonError::into_inner)
	}
}

#[tokio::test]
async fn closing_the_last_downloads_page_stops_a_probe_in_flight_and_the_job_sends_nothing()
-> Result<(), Box<dyn Error>> {
	const VERSION: &str = "/api/v2/app/version";
	let engine = Engine::start().await?;
	let stuck = Stuck::start().await?;
	engine.configure_with(&format!(
		"[[apps]]\nkind = \"qbittorrent\"\nname = \"stuck\"\nurl = \"{}\"\nkey_env = \"TORRENTS_KEY\"\n",
		stuck.url
	))?;
	engine.health_job().await?;
	let before = stuck.asked();

	// A Downloads page opens, and the stuck client's probe goes out and hangs
	let page = engine.events.watches().hold(&["downloads".to_owned()]);
	bounded(async {
		while !stuck.asked().iter().any(|path| path == VERSION) {
			tokio::time::sleep(Duration::from_millis(10)).await;
		}
	})
	.await?;
	let in_flight = !stuck.hung_up(VERSION);

	// The page closes: the probe stops at once, well before its deadline
	let started = std::time::Instant::now();
	drop(page);
	bounded(async {
		while !stuck.hung_up(VERSION) {
			tokio::time::sleep(Duration::from_millis(10)).await;
		}
	})
	.await?;
	let stopped_in = started.elapsed();
	let asked = (stuck.asked().len(), engine.asked());

	// Unwatched, the health job runs as each minute brings it, again and again: it probes the
	// other apps and sends the download clients nothing, however long since they were probed
	for _ in 0..3 {
		engine.health_job().await?;
	}
	let sonarr = engine.sonarr.requests().len();

	assert_eq!(before, Vec::<String>::new());
	assert!(in_flight);
	assert!(stopped_in < Duration::from_secs(2), "{stopped_in:?}");
	assert_eq!((stuck.asked().len(), engine.asked()), asked);
	assert!(sonarr > 0);
	engine.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn the_metrics_show_a_download_client_up_once_a_page_s_reads_found_it_so()
-> Result<(), Box<dyn Error>> {
	let engine = Engine::start().await?;
	engine.health_job().await?;
	let before = engine.up("torrents", "qbittorrent");

	// A Downloads page opens, its first reads find the clients, and it closes
	let mut subscription = engine.events.subscribe();
	let page = engine.events.watches().hold(&["downloads".to_owned()]);
	bounded(async {
		loop {
			let change = subscription.next().await?;

			if change
				.topics
				.iter()
				.any(|topic| topic == "downloads.transfers")
			{
				return Ok::<_, Box<dyn Error>>(());
			}
		}
	})
	.await??;
	drop(page);
	for _ in 0..100 {
		tokio::task::yield_now().await;
	}
	let asked = engine.asked();

	// Unwatched: the next health job and the scrapes read what the reads found from memory
	engine.health_job().await?;
	let after = (
		engine.up("torrents", "qbittorrent"),
		engine.up("daemon", "transmission"),
	);
	let scraped_again = engine.up("torrents", "qbittorrent");

	assert_eq!(before.as_deref(), Some("0"));
	assert_eq!(after, (Some("1".to_owned()), Some("1".to_owned())));
	assert_eq!(scraped_again.as_deref(), Some("1"));
	assert_eq!(engine.asked(), asked);
	engine.db.close().await?;
	Ok(())
}

/// The apps of `toml`, with every key the files name set to the same value.
fn apps(scratch: &Scratch, toml: &str) -> Result<AppsConfig, Box<dyn std::error::Error>> {
	let dir = scratch.0.join("config");
	std::fs::create_dir_all(&dir)?;
	std::fs::write(dir.join("apps.toml"), toml)?;
	let env = [("KEY".to_owned(), "a-key".to_owned())]
		.into_iter()
		.collect();

	Ok(AppsConfig::load(Some(&dir), &env, &[])?)
}

#[tokio::test]
async fn the_watch_tells_the_kernel_what_is_down_and_what_is_missing()
-> Result<(), Box<dyn std::error::Error>> {
	let scratch = Scratch::new()?;
	let db = Database::open(scratch.0.join("octarr.db"), DbOptions::default()).await?;
	db.migrate(&[]).await?;
	let kernel = Kernel::new(db, Events::new(0));
	let registry = AppRegistry::new(&Registry::new())?;
	let sentinel = scratch.0.join(".mounted");
	std::fs::write(&sentinel, "")?;
	// Nothing listens on port 1: the probe can't reach the app
	let config = apps(
		&scratch,
		"[[apps]]\nkind = \"sonarr\"\nname = \"tv\"\nurl = \"http://127.0.0.1:1\"\nkey_env = \"KEY\"\n",
	)?;
	let _ = registry.apply(config, |_| {});

	// Not probed yet: nothing is said either way
	watch(&kernel, &registry, std::slice::from_ref(&sentinel)).await?;
	let before = kernel.outages().await?;
	registry
		.probe(octarr_tentacles::Instant::now() + Duration::from_secs(5))
		.await;
	watch(&kernel, &registry, std::slice::from_ref(&sentinel)).await?;
	let down = kernel.outages().await?;
	// The app is taken out of the configuration
	let _ = registry.apply(apps(&scratch, "")?, |_| {});
	watch(&kernel, &registry, std::slice::from_ref(&sentinel)).await?;
	let gone = kernel.outages().await?;
	let calm = kernel.settings().await?.safe_mode.engaged;
	std::fs::remove_file(&sentinel)?;
	watch(&kernel, &registry, std::slice::from_ref(&sentinel)).await?;
	let safe = kernel.settings().await?.safe_mode;

	assert_eq!(before, []);
	assert_eq!(
		down.iter()
			.map(|outage| outage.source.as_str())
			.collect::<Vec<_>>(),
		["app:tv"]
	);
	assert_eq!(gone, []);
	assert!(!calm);
	assert!(safe.engaged);
	assert!(
		safe.reason
			.unwrap_or_default()
			.contains(&sentinel.display().to_string())
	);
	Ok(())
}

/// A playbook's handler that counts its calls and finds each one landed.
struct Counting(std::sync::Arc<AtomicU32>);

impl actions::Handler for Counting {
	fn pre_check<'a>(
		&'a self,
		_: &'a actions::Planned,
	) -> octarr_core::service::BoxFuture<'a, Result<actions::PreCheck, actions::HandlerError>> {
		Box::pin(async { Ok(actions::PreCheck::Proceed) })
	}

	fn execute<'a>(
		&'a self,
		_: &'a actions::Planned,
		_: &'a actions::WritePermit,
	) -> octarr_core::service::BoxFuture<'a, Result<(), actions::HandlerError>> {
		Box::pin(async move {
			self.0.fetch_add(1, Ordering::AcqRel);
			Ok(())
		})
	}

	fn verify<'a>(
		&'a self,
		_: &'a actions::Planned,
	) -> octarr_core::service::BoxFuture<'a, Result<actions::Verified, actions::HandlerError>> {
		Box::pin(async { Ok(actions::Verified::Landed("read back".to_owned())) })
	}
}

#[tokio::test]
async fn a_boot_looks_for_the_storage_before_it_runs_an_approved_answer()
-> Result<(), Box<dyn std::error::Error>> {
	let scratch = Scratch::new()?;
	let db = Database::open(scratch.0.join("octarr.db"), DbOptions::default()).await?;
	db.migrate(&[]).await?;
	let calls = std::sync::Arc::new(AtomicU32::new(0));
	let boot = |db: &Database| -> Result<Kernel, actions::ActionError> {
		let kernel = Kernel::new(db.clone(), Events::new(0));
		kernel.register(
			actions::CORE_SERVICE,
			"tidy",
			actions::Playbook::new(
				"Tidy",
				actions::Class::A3,
				Counting(std::sync::Arc::clone(&calls)),
			),
		)?;
		Ok(kernel)
	};
	let before = boot(&db)?;
	before
		.set_mode(actions::Mode::Auto, &actions::Actor::user("owner"))
		.await?;
	let asked = before
		.propose(
			actions::CORE_SERVICE,
			actions::Proposal::new(
				"tidy",
				actions::Target::new("download", "abc"),
				"Tidy one download",
			),
			actions::Actor::playbook(),
		)
		.await?;
	let decision = asked.decision_id.clone().unwrap_or_default();
	// The owner approved it, and octarr stopped before it ran; the storage went away meanwhile
	db.write(move |tx| {
		tx.execute(
			"UPDATE decisions SET status = 'answered', chosen = 'approve',
				answered_by_kind = 'user', answered_by_id = 'owner', answered_via = 'page',
				answered_at = 1, execution = 'pending'
			WHERE id = ?1",
			[&decision],
		)?;
		Ok::<_, octarr_core::db::DbError>(())
	})
	.await?;
	let missing = scratch.0.join(".mounted");

	let after = boot(&db)?;
	let recovered = recover(&after, std::slice::from_ref(&missing)).await?;
	let safe = after.settings().await?.safe_mode;
	let ledger = after.list(actions::Filter::default()).await?;

	// The answer was taken up, and safe mode, engaged first, held it
	assert_eq!(recovered.resumed, 1);
	assert!(safe.engaged);
	assert_eq!(calls.load(Ordering::Acquire), 0);
	assert_eq!(
		ledger.first().and_then(|row| row.guard_reason.clone()),
		Some("safe_mode".to_owned())
	);
	Ok(())
}
