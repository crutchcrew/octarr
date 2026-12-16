//! The reconcilers and the release playbooks, mounted in the head with a kernel of their own.
//!
//! The VPN tests run the engine's own fleet against a mock gluetun and a mock qBittorrent; the
//! others hand the healer a fleet of the test's own, whose apps are what the test says. Every
//! name, title and address here is invented.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use octarr_core::actions::{
	APPROVE, Actor, Answer, DENY, Kernel, Mode, OutcomeKind, PlaybookMode, Proposal, Replaced,
	Replacement, Via, WritePermit,
};
use octarr_core::apps::Apps;
use octarr_core::auth::{Role, Scopes, Session, TokenGrant, User};
use octarr_core::db::{Database, DbOptions};
use octarr_core::events::Events;
use octarr_core::jobs::{Job, JobContext};
use octarr_core::metrics::Registry;
use octarr_core::service::{BoxFuture, Head, Registrar, Services, SummaryThreads};
use octarr_mocks::gluetun::{self as gmock, GluetunState, MockGluetun};
use octarr_mocks::qbittorrent::{self as qmock, MockQBittorrent, QBittorrentState};
use octarr_mocks::sonarr::{self as smock, MockSonarr, SonarrState};
use octarr_tentacles::Instant;
use octarr_tentacles::gluetun::{self, Auth, Gluetun};
use octarr_tentacles::http::{Connector, Secret};
use octarr_tentacles::qbittorrent::{self, PreferenceChange, QBittorrent, tunnel_only};
use octarr_tentacles::sonarr::{self, Sonarr};
use serde_json::{Value as Json, json};
use tower::ServiceExt as _;

use crate::cause::Cause;
use crate::desired::{
	ArrKind, ArrLive, ClientLive, Completeness, Fields, JellyfinLive, ObjectKey, ObjectKind,
	ProfileLive, Value,
};
use crate::release::ArrMediaInfo;
use crate::service::Healer;
use crate::settings::Settings;

use super::changes::restore_write;
use super::fleet::{
	ClientVpn, ContractRead, Fleet, FleetError, HealthRead, Imported, LiveRead, ReleaseItem,
	ReleaseRead, ShowRead, Tunnel, VpnRead, Watched,
};
use super::store::{ChangeRow, RestoreRow};
use super::write::{AppNames, Arr, FleetWrite, PLAYBOOKS, spec};
use super::{RUNTIME_JOB, vpn};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const KEY: &str = "reconcile-test-key";

/// When the runs happen: a fixed day, so every row's time is known.
const NOW_MS: i64 = 1_800_000_000_000;

/// A directory of the test's own, removed at the end.
struct Scratch(PathBuf);

impl Scratch {
	fn new(name: &str) -> std::io::Result<Self> {
		let stamp = SystemTime::now()
			.duration_since(SystemTime::UNIX_EPOCH)
			.unwrap_or_default()
			.as_nanos();
		let path = std::env::temp_dir().join(format!(
			"octarr-reconcile-{}-{name}-{stamp}",
			std::process::id()
		));
		std::fs::create_dir_all(&path)?;
		Ok(Self(path))
	}
}

impl Drop for Scratch {
	fn drop(&mut self) {
		let _ = std::fs::remove_dir_all(&self.0);
	}
}

/// The healer mounted with a kernel the test holds.
struct Rig {
	_dir: Scratch,
	db: Database,
	kernel: Kernel,
	services: Services,
	jobs: Vec<Job>,
	router: Router,
	clock: Arc<AtomicI64>,
	/// What each run reported.
	problems: Mutex<Vec<String>>,
}

impl Rig {
	async fn start(name: &str, healer: Healer) -> Result<Self, Box<dyn std::error::Error>> {
		Self::start_in(Scratch::new(name)?, healer).await
	}

	async fn start_in(dir: Scratch, healer: Healer) -> Result<Self, Box<dyn std::error::Error>> {
		let db = Database::open(dir.0.join("octarr.db"), DbOptions::default()).await?;
		let kernel = Kernel::new(db.clone(), Events::new(0));
		let mut registrar = Registrar::new().with_actions(kernel.clone());
		registrar.register(healer)?;
		db.migrate(&registrar.migrations()).await?;
		let (services, jobs) = registrar.mount(&Head {
			db: db.clone(),
			registry: Registry::new(),
			summaries: SummaryThreads::Caller,
		})?;
		let router = services.router();
		Ok(Self {
			_dir: dir,
			db,
			kernel,
			services,
			jobs,
			router,
			clock: Arc::new(AtomicI64::new(NOW_MS)),
			problems: Mutex::new(Vec::new()),
		})
	}

	/// The healer with `desired` as its document and `fleet` as its apps.
	async fn with_fleet(
		name: &str,
		desired: Option<&str>,
		fleet: Arc<FakeFleet>,
	) -> Result<Self, Box<dyn std::error::Error>> {
		let dir = Scratch::new(name)?;
		let path = dir.0.join("desired.toml");
		if let Some(text) = desired {
			std::fs::write(&path, text)?;
		}
		let settings = Settings {
			desired: desired.map(|_| path),
			..Settings::default()
		};
		let rig = Self::start_in(dir, Healer::with_fleet(settings, fleet)).await?;
		// The service is on with a Sonarr configured; the fleet stands in for every app, so
		// nothing is ever sent to this address
		let sonarr = Sonarr::new(
			&Connector::new()?,
			"shows",
			Sonarr::settings("http://127.0.0.1:9", Secret::new(KEY))?,
			sonarr::Options::default(),
		);
		rig.services.apply(
			&Apps::new().with("shows", Arc::new(sonarr)),
			&BTreeSet::new(),
		);
		Ok(rig)
	}

	/// Every playbook of the healer on, and the kernel in auto.
	async fn switch_on(&self) -> TestResult {
		let owner = Actor::user("owner");
		self.kernel.set_mode(Mode::Auto, &owner).await?;
		for spec in PLAYBOOKS {
			self.kernel
				.set_playbook_mode("healer", Some(spec.name), Some(PlaybookMode::Auto), &owner)
				.await?;
		}
		Ok(())
	}

	/// One run of the reconcilers.
	async fn run(&self) -> TestResult {
		let job = self
			.jobs
			.iter()
			.find(|job| job.name() == RUNTIME_JOB)
			.ok_or("no runtime job")?;
		let clock = Arc::clone(&self.clock);
		// A pass that reports a problem still did its work; the tests read what it left
		let result = job
			.run_now(JobContext::detached_at(move || {
				clock.load(Ordering::Acquire)
			}))
			.await;
		self.problems
			.lock()
			.unwrap_or_else(PoisonError::into_inner)
			.extend(result.err().map(|error| error.to_string()));
		self.clock.fetch_add(60_000, Ordering::AcqRel);
		Ok(())
	}

	async fn send(
		&self,
		method: &str,
		path: &str,
		body: Option<Json>,
	) -> Result<(u16, Json), Box<dyn std::error::Error>> {
		self.send_as(Some(Role::Admin), method, path, body).await
	}

	/// As [`send`](Self::send), from a session of `role`, or from no session at all.
	async fn send_as(
		&self,
		role: Option<Role>,
		method: &str,
		path: &str,
		body: Option<Json>,
	) -> Result<(u16, Json), Box<dyn std::error::Error>> {
		let mut request = Request::builder()
			.method(method)
			.uri(path)
			.header("content-type", "application/json")
			.body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))?;
		// The gate puts the session there
		if let Some(role) = role {
			request.extensions_mut().insert(Session {
				user: User {
					id: uuid::Uuid::nil(),
					username: "owner".to_owned(),
					role,
				},
				id: "test-session".to_owned(),
			});
		}
		let response = self.router.clone().oneshot(request).await?;
		let status = response.status().as_u16();
		let bytes = to_bytes(response.into_body(), 1 << 22).await?;
		let json = if bytes.is_empty() {
			Json::Null
		} else {
			serde_json::from_slice(&bytes)?
		};
		Ok((status, json))
	}

	/// The incident `key`, as the runtime page reads it.
	async fn incident(&self, key: &str) -> Result<Option<Json>, Box<dyn std::error::Error>> {
		let (_, runtime) = self.send("GET", "/api/v1/healer/runtime", None).await?;
		Ok(runtime["incidents"].as_array().and_then(|incidents| {
			incidents
				.iter()
				.find(|incident| incident["key"] == key)
				.cloned()
		}))
	}
}

// --- The engine's fleet against the mocks -------------------------------------------------

/// gluetun, qBittorrent and Sonarr mocks, and the apps that reach them.
struct Stack {
	gluetun: MockGluetun,
	qbittorrent: MockQBittorrent,
	_sonarr: MockSonarr,
	apps: Apps,
}

impl Stack {
	async fn start(interface: &str) -> Result<Self, Box<dyn std::error::Error>> {
		let mut client = QBittorrentState::example(KEY);
		client.interface = interface.to_owned();
		client.listen_port = 6881;
		let gluetun = gmock::start(GluetunState::example(KEY)).await?;
		let qbittorrent = qmock::start(client).await?;
		let sonarr_mock = smock::start(SonarrState::example(KEY)).await?;
		let connector = Connector::new()?;
		let gluetun_client = Gluetun::new(
			&connector,
			"tunnel",
			Gluetun::settings(&gluetun.url(), Auth::ApiKey(Secret::new(KEY)))?,
			gluetun::Options {
				status_ttl: Duration::ZERO,
				public_ip_ttl: Duration::ZERO,
			},
		);
		let qbittorrent_client = QBittorrent::new(
			&connector,
			"torrents",
			QBittorrent::settings(&qbittorrent.url(), Secret::new(KEY))?,
			qbittorrent::Options {
				transfers_ttl: Duration::ZERO,
				client_ttl: Duration::ZERO,
			},
		);
		let sonarr_client = Sonarr::new(
			&connector,
			"shows",
			Sonarr::settings(&sonarr_mock.url(), Secret::new(KEY))?,
			sonarr::Options::default(),
		);
		let apps = Apps::new()
			.with("tunnel", Arc::new(gluetun_client))
			.with("torrents", Arc::new(qbittorrent_client))
			.with("shows", Arc::new(sonarr_client));
		Ok(Self {
			gluetun,
			qbittorrent,
			_sonarr: sonarr_mock,
			apps,
		})
	}

	async fn rig(&self, name: &str) -> Result<Rig, Box<dyn std::error::Error>> {
		let rig = Rig::start(name, Healer::new(Settings::default())).await?;
		rig.services.apply(&self.apps, &BTreeSet::new());
		Ok(rig)
	}

	fn preference_writes(&self) -> usize {
		self.qbittorrent
			.requests_to("/api/v2/app/setPreferences")
			.len()
	}
}

#[tokio::test]
async fn a_client_on_another_interface_is_bound_back_to_tun0() -> TestResult {
	let stack = Stack::start("eth0").await?;
	let rig = stack.rig("tun0").await?;
	rig.switch_on().await?;

	rig.run().await?;

	let client = stack.qbittorrent.state().clone();
	assert_eq!(client.interface, "tun0");
	assert_eq!(client.listen_port, 45_678);
	assert_ne!(client.interface_writes, Vec::<String>::new());
	assert!(
		client
			.interface_writes
			.iter()
			.all(|written| written == "tun0"),
		"an interface other than tun0 was written: {:?}",
		client.interface_writes
	);
	Ok(())
}

#[tokio::test]
async fn while_observing_nothing_is_written() -> TestResult {
	let stack = Stack::start("eth0").await?;
	let rig = stack.rig("observe").await?;

	rig.run().await?;

	assert_eq!(stack.preference_writes(), 0);
	assert_eq!(stack.qbittorrent.state().interface, "eth0");
	let shadows = rig
		.kernel
		.list(octarr_core::actions::Filter::default())
		.await?;
	assert!(
		shadows
			.iter()
			.any(|action| action.playbook == "client-tunnel"
				&& action.status == octarr_core::actions::Status::Shadow)
	);
	Ok(())
}

#[test]
fn no_path_can_write_an_interface_other_than_tun0() {
	// A write the healer is handed can't name an interface: the field is refused
	let named = FleetWrite::from_params(&json!({
		"op": "client_preferences",
		"client": "torrents",
		"bind_tunnel": false,
		"current_network_interface": "eth0",
	}));
	assert!(named.is_err());

	// The one write that binds an interface binds tun0
	let bind = FleetWrite::ClientPreferences {
		client: "torrents".to_owned(),
		bind_tunnel: true,
		listen_port: None,
		max_active_downloads: None,
		dont_count_slow_torrents: None,
		excluded_file_names: None,
	};
	assert_eq!(
		bind.binds().map(|interface| interface.to_string()),
		Some("tun0".to_owned())
	);

	// The tentacle sends nothing whose interface keys are not tun0
	assert!(tunnel_only(&PreferenceChange::new().bind_tunnel().body()));
	let mut wrong = PreferenceChange::new().bind_tunnel().body();
	wrong.insert("current_network_interface".to_owned(), json!("eth0"));
	assert!(!tunnel_only(&wrong));

	// A restore of a client's preferences carries no interface, whatever the change held
	let row = ChangeRow {
		id: 1,
		app: "torrents".to_owned(),
		object_kind: ObjectKind::ClientPreferences.as_str().to_owned(),
		object_id: "preferences".to_owned(),
		change: "modified".to_owned(),
		before: None,
		after: None,
		fields: Vec::new(),
		restore: RestoreRow {
			kind: "revert".to_owned(),
			payload: Some(json!({
				"current_network_interface": "eth0",
				"current_interface_address": "192.0.2.1",
				"listen_port": 6881,
			})),
			reenter: Vec::new(),
			reason: None,
			offered: true,
		},
		urgent: false,
		detected_at: NOW_MS,
		restore_action: None,
		restore_status: None,
	};
	let apps = AppNames {
		clients: vec!["torrents".to_owned()],
		..AppNames::default()
	};
	let Ok((_, write)) = restore_write(&row, &apps) else {
		panic!("the restore was refused")
	};
	assert_eq!(write.binds(), None);
	let params = write.params().to_string();
	assert!(!params.contains("eth0"));
	assert!(!params.contains("interface"));

	// The playbook that binds the client is one the kernel knows
	assert!(spec("client-tunnel").is_some());
}

#[tokio::test]
async fn the_client_follows_the_forwarded_port_through_a_reconnect() -> TestResult {
	let stack = Stack::start("tun0").await?;
	let rig = stack.rig("reconnect").await?;
	rig.switch_on().await?;

	rig.run().await?;
	assert_eq!(stack.qbittorrent.state().listen_port, 45_678);

	// The tunnel reconnects and the provider forwards another port
	stack.gluetun.state().forwarded_ports = Some(vec![51_234]);
	rig.run().await?;

	assert_eq!(stack.qbittorrent.state().listen_port, 51_234);
	assert!(
		stack
			.qbittorrent
			.state()
			.interface_writes
			.iter()
			.all(|written| written == "tun0")
	);
	Ok(())
}

#[tokio::test]
async fn no_forwarded_port_escalates_once_and_retries_nothing() -> TestResult {
	let stack = Stack::start("tun0").await?;
	stack.gluetun.state().forwarded_ports = Some(Vec::new());
	let rig = stack.rig("no-port").await?;
	rig.switch_on().await?;

	rig.run().await?;
	rig.run().await?;

	let incident = rig
		.incident(vpn::PORT_INCIDENT)
		.await?
		.ok_or("no incident")?;
	assert_eq!(incident["cause"], Cause::ClientNotConnectable.id());
	assert_eq!(incident["seen"], 2);
	assert!(incident["resolvedAt"].is_null());
	assert_eq!(stack.preference_writes(), 0);
	assert_eq!(stack.qbittorrent.state().listen_port, 6881);
	Ok(())
}

#[tokio::test]
async fn a_stopped_tunnel_is_one_incident_with_no_strikes_until_it_resumes() -> TestResult {
	let stack = Stack::start("eth0").await?;
	stack.gluetun.state().vpn_status = "stopped".to_owned();
	let rig = stack.rig("stopped").await?;
	rig.switch_on().await?;

	rig.run().await?;
	rig.run().await?;

	let (_, runtime) = rig.send("GET", "/api/v1/healer/runtime", None).await?;
	let open: Vec<&Json> = runtime["incidents"]
		.as_array()
		.ok_or("no incidents")?
		.iter()
		.filter(|incident| incident["resolvedAt"].is_null())
		.collect();
	assert_eq!(open.len(), 1);
	assert_eq!(open[0]["key"], vpn::TUNNEL_INCIDENT);
	assert_eq!(open[0]["seen"], 2);
	// The outage holds every playbook's strikes, and nothing is sent to the client
	assert!(rig.kernel.outage_active().await?);
	assert_eq!(stack.preference_writes(), 0);

	stack.gluetun.state().vpn_status = "running".to_owned();
	rig.run().await?;

	let tunnel = rig
		.incident(vpn::TUNNEL_INCIDENT)
		.await?
		.ok_or("no incident")?;
	assert!(!tunnel["resolvedAt"].is_null());
	assert!(!rig.kernel.outage_active().await?);
	assert_eq!(stack.qbittorrent.state().interface, "tun0");
	Ok(())
}

// --- A fleet of the test's own ------------------------------------------------------------

/// The apps as a test sets them, and every write the healer made to them.
#[derive(Default)]
struct FakeState {
	names: AppNames,
	live: LiveRead,
	vpn: Option<VpnRead>,
	contracts: Vec<ContractRead>,
	health: Vec<HealthRead>,
	watched: Vec<(ObjectKey, Json)>,
	releases: ReleaseRead,
	imported: Vec<Imported>,
	replaces: Vec<Replaced>,
	/// The library's file of each episode, read as a real fleet reads it: over what a grab
	/// touches. Unused when empty.
	files: Vec<(i64, Replaced)>,
	applied: Vec<FleetWrite>,
}

#[derive(Default)]
struct FakeFleet {
	state: Mutex<FakeState>,
}

impl FakeFleet {
	fn with(set: impl FnOnce(&mut FakeState)) -> Arc<Self> {
		let fleet = Self::default();
		set(&mut fleet.lock());
		Arc::new(fleet)
	}

	fn lock(&self) -> std::sync::MutexGuard<'_, FakeState> {
		self.state.lock().unwrap_or_else(PoisonError::into_inner)
	}

	fn applied(&self) -> Vec<FleetWrite> {
		self.lock().applied.clone()
	}
}

impl Fleet for FakeFleet {
	fn names(&self) -> AppNames {
		self.lock().names.clone()
	}

	fn live(&self, _: Instant) -> BoxFuture<'_, LiveRead> {
		Box::pin(async move { self.lock().live.clone() })
	}

	fn vpn(&self, _: Instant) -> BoxFuture<'_, VpnRead> {
		Box::pin(async move {
			self.lock().vpn.clone().unwrap_or(VpnRead {
				tunnel: Tunnel::Absent,
				clients: Vec::new(),
			})
		})
	}

	fn contracts(&self, _: Instant) -> BoxFuture<'_, Vec<ContractRead>> {
		Box::pin(async move { self.lock().contracts.clone() })
	}

	fn health(&self, _: Instant) -> BoxFuture<'_, Vec<HealthRead>> {
		Box::pin(async move { self.lock().health.clone() })
	}

	fn watched(&self, revision: u64, _: Instant) -> BoxFuture<'_, Watched> {
		Box::pin(async move {
			let state = self.lock();
			let mut watched = Watched::new(revision);
			let kinds: BTreeSet<(String, ObjectKind)> = state
				.names
				.sonarr
				.iter()
				.map(|app| (app.clone(), ObjectKind::Indexer))
				.collect();
			for (app, kind) in &kinds {
				watched.read(app, *kind, Completeness::Complete);
			}
			for (key, object) in &state.watched {
				watched.whole(key.clone(), object);
			}
			watched
		})
	}

	fn apply<'a>(
		&'a self,
		write: &'a FleetWrite,
		_: &'a WritePermit,
		_: Instant,
	) -> BoxFuture<'a, Result<(), FleetError>> {
		Box::pin(async move {
			let mut state = self.lock();
			state.applied.push(write.clone());
			if let FleetWrite::RecreateIndexer { payload, .. } = write {
				let app = state.names.sonarr.clone().unwrap_or_default();
				state.watched.push((
					ObjectKey::new(app, ObjectKind::Indexer, "9"),
					payload.clone(),
				));
			}
			Ok(())
		})
	}

	fn landed<'a>(
		&'a self,
		write: &'a FleetWrite,
		_: Instant,
	) -> BoxFuture<'a, Result<bool, FleetError>> {
		Box::pin(async move { Ok(self.lock().applied.contains(write)) })
	}

	fn replacement<'a>(
		&'a self,
		write: &'a FleetWrite,
		_: Instant,
	) -> BoxFuture<'a, Result<Replacement, FleetError>> {
		Box::pin(async move {
			let state = self.lock();
			let replaces = if state.files.is_empty() {
				state.replaces.clone()
			} else {
				let touched = write.touched();
				state
					.files
					.iter()
					.filter(|(episode, _)| touched.contains(episode))
					.map(|(_, file)| file.clone())
					.collect()
			};
			drop(state);
			Ok(Replacement {
				summary: Some(format!(
					"Replaces {} file(s) in the library",
					replaces.len()
				)),
				replaces,
				recycle_bin: true,
				downgrade: false,
			})
		})
	}

	fn releases(&self, _: usize, _: Instant) -> BoxFuture<'_, ReleaseRead> {
		Box::pin(async move { self.lock().releases.clone() })
	}

	fn imported<'a>(
		&'a self,
		_: &'a FleetWrite,
		_: Instant,
	) -> BoxFuture<'a, Result<Vec<Imported>, FleetError>> {
		Box::pin(async move { Ok(self.lock().imported.clone()) })
	}
}

fn sonarr_names() -> AppNames {
	AppNames {
		sonarr: Some("shows".to_owned()),
		seerr: Some("requests".to_owned()),
		jellyfin: Some("media".to_owned()),
		..AppNames::default()
	}
}

#[tokio::test]
async fn enforced_drift_is_written_and_report_only_drift_is_not() -> TestResult {
	let document = r#"
[sonarr]
propers_and_repacks = { enforce = true, want = "doNotPrefer" }
recycle_bin_cleanup_days = { enforce = false, want = 7 }
"#;
	let fleet = FakeFleet::with(|state| {
		state.names = sonarr_names();
		let mut settings = Fields::new();
		settings.insert(
			"propers_and_repacks".to_owned(),
			Value::Text("preferAndUpgrade".to_owned()),
		);
		settings.insert("recycle_bin_cleanup_days".to_owned(), Value::Int(30));
		state.live.state.arrs.insert(
			ArrKind::Sonarr,
			ArrLive {
				settings,
				..ArrLive::default()
			},
		);
	});
	let rig = Rig::with_fleet("drift", Some(document), Arc::clone(&fleet)).await?;
	rig.switch_on().await?;

	rig.run().await?;

	let applied = fleet.applied();
	assert_eq!(applied.len(), 1, "{applied:?}");
	assert!(matches!(
		&applied[0],
		FleetWrite::ArrSetting { arr: Arr::Sonarr, key, value }
			if key == "propers_and_repacks" && value == "doNotPrefer"
	));
	let (status, desired) = rig.send("GET", "/api/v1/healer/desired", None).await?;
	assert_eq!(status, 200);
	let remedies: BTreeMap<String, String> = desired["drift"]
		.as_array()
		.ok_or("no drift")?
		.iter()
		.map(|row| {
			(
				row["key"].as_str().unwrap_or_default().to_owned(),
				row["remedy"].as_str().unwrap_or_default().to_owned(),
			)
		})
		.collect();
	assert_eq!(
		remedies.get("propers_and_repacks").map(String::as_str),
		Some("enforce")
	);
	assert_eq!(
		remedies.get("recycle_bin_cleanup_days").map(String::as_str),
		Some("recommend")
	);
	assert_eq!(desired["hashShort"].as_str().map(str::len), Some(12));
	Ok(())
}

#[tokio::test]
async fn a_request_app_on_a_legacy_profile_is_moved_to_the_managed_one() -> TestResult {
	let document = r#"
[seerr.sonarr]
default_profile = { enforce = true, want = "Example Managed" }
"#;
	let fleet = FakeFleet::with(|state| {
		state.names = sonarr_names();
		let mut seerr = Fields::new();
		seerr.insert(
			"default_profile".to_owned(),
			Value::Text("Example Legacy".to_owned()),
		);
		state.live.state.seerr.insert(ArrKind::Sonarr, seerr);
		let profile = |name: &str| ProfileLive {
			name: name.to_owned(),
			allowed: BTreeSet::new(),
			scores: BTreeMap::new(),
		};
		state.live.state.arrs.insert(
			ArrKind::Sonarr,
			ArrLive {
				profiles: Some(vec![profile("Example Managed"), profile("Example Legacy")]),
				..ArrLive::default()
			},
		);
		state.live.ids.seerr_servers.insert(ArrKind::Sonarr, 3);
	});
	let rig = Rig::with_fleet("seerr", Some(document), Arc::clone(&fleet)).await?;
	rig.switch_on().await?;

	rig.run().await?;

	let applied = fleet.applied();
	let (_, desired) = rig.send("GET", "/api/v1/healer/desired", None).await?;
	assert!(
		applied.iter().any(|write| matches!(
			write,
			FleetWrite::SeerrDefault { arr: Arr::Sonarr, server_id: 3, key, value }
				if key == "default_profile" && value == "Example Managed"
		)),
		"{applied:?} {desired}"
	);
	Ok(())
}

#[tokio::test]
async fn a_user_preference_meant_for_where_none_is_set_never_overwrites_one() -> TestResult {
	let document = r#"
[jellyfin.user."*"]
AudioLanguagePreference = { enforce = "if_unset", want = "eng" }
"#;
	let fleet = FakeFleet::with(|state| {
		state.names = sonarr_names();
		let mut set = Fields::new();
		set.insert(
			"AudioLanguagePreference".to_owned(),
			Value::Text("jpn".to_owned()),
		);
		let mut unset = Fields::new();
		unset.insert(
			"AudioLanguagePreference".to_owned(),
			Value::Text(String::new()),
		);
		let users = BTreeMap::from([
			("Example Viewer".to_owned(), set),
			("Example Guest".to_owned(), unset),
		]);
		state.live.state.jellyfin = Some(JellyfinLive {
			users,
			..JellyfinLive::default()
		});
		state
			.live
			.ids
			.users
			.insert("Example Viewer".to_owned(), "a".repeat(32));
		state
			.live
			.ids
			.users
			.insert("Example Guest".to_owned(), "b".repeat(32));
	});
	let rig = Rig::with_fleet("if-unset", Some(document), Arc::clone(&fleet)).await?;
	rig.switch_on().await?;

	rig.run().await?;

	let applied = fleet.applied();
	assert_eq!(applied.len(), 1, "{applied:?}");
	let FleetWrite::UserPreference {
		user,
		if_unset,
		value,
		..
	} = &applied[0]
	else {
		panic!("not a user preference: {applied:?}")
	};
	assert_eq!(user, "Example Guest");
	assert!(*if_unset);
	assert_eq!(value, "eng");
	Ok(())
}

#[tokio::test]
async fn a_renamed_enum_opens_an_incident_and_pauses_what_writes_to_the_app() -> TestResult {
	let fleet = FakeFleet::with(|state| {
		state.names = AppNames {
			clients: vec!["torrents".to_owned()],
			..sonarr_names()
		};
		state.contracts = vec![ContractRead {
			app: "torrents".to_owned(),
			kind: "qbittorrent".to_owned(),
			version: Some("9.0.0".to_owned()),
			drift: Vec::new(),
			unknown: vec!["a state called renamedDL".to_owned()],
		}];
		state.vpn = Some(VpnRead {
			tunnel: Tunnel::Up {
				running: true,
				unknown_status: None,
				forwarded_port: Some(40_000),
			},
			clients: vec![ClientVpn {
				name: "torrents".to_owned(),
				reachable: true,
				listen_port: Some(6881),
				interface: Some("eth0".to_owned()),
			}],
		});
		state.live.state.client = Some(ClientLive {
			interface: Some("eth0".to_owned()),
			settings: Fields::new(),
		});
	});
	let rig = Rig::with_fleet("contract", None, Arc::clone(&fleet)).await?;
	rig.switch_on().await?;

	rig.run().await?;

	assert!(fleet.applied().is_empty(), "{:?}", fleet.applied());
	let incident = rig
		.incident("contract:torrents")
		.await?
		.ok_or("no incident")?;
	assert!(incident["resolvedAt"].is_null());
	let (_, runtime) = rig.send("GET", "/api/v1/healer/runtime", None).await?;
	assert_eq!(runtime["paused"], json!(["torrents"]));

	// The app answers as expected again: the pause lifts and the client is bound back
	fleet.lock().contracts[0].unknown.clear();
	rig.run().await?;

	let (_, runtime) = rig.send("GET", "/api/v1/healer/runtime", None).await?;
	assert_eq!(runtime["paused"], json!([]));
	assert!(fleet.applied().iter().any(|write| matches!(
		write,
		FleetWrite::ClientPreferences {
			bind_tunnel: true,
			..
		}
	)));
	Ok(())
}

fn indexer(id: i64, name: &str) -> Json {
	json!({
		"id": id,
		"name": name,
		"enable": true,
		"enableRss": true,
		"implementation": "Torznab",
		"fields": [
			{ "name": "baseUrl", "value": "https://indexer.example" },
			{ "name": "apiKey", "value": "an-invented-indexer-key-123456" },
		],
	})
}

#[tokio::test]
async fn a_deleted_indexer_is_told_at_once_and_can_be_put_back() -> TestResult {
	let fleet = FakeFleet::with(|state| {
		state.names = sonarr_names();
		state.watched = vec![
			(
				ObjectKey::new("shows", ObjectKind::Indexer, "1"),
				indexer(1, "Example Indexer"),
			),
			(
				ObjectKey::new("shows", ObjectKind::Indexer, "2"),
				indexer(2, "Example Indexer Two"),
			),
		];
	});
	let rig = Rig::with_fleet("deleted", None, Arc::clone(&fleet)).await?;
	rig.switch_on().await?;
	rig.run().await?;

	// Someone deletes the first indexer in the app
	fleet.lock().watched.remove(0);
	rig.run().await?;

	let (_, changes) = rig.send("GET", "/api/v1/healer/changes", None).await?;
	let rows = changes["changes"].as_array().ok_or("no changes")?;
	assert_eq!(rows.len(), 1, "{rows:?}");
	let row = &rows[0];
	assert_eq!(row["change"], "deleted");
	assert_eq!(row["urgent"], true);
	assert_eq!(row["restore"]["kind"], "recreate");
	// The credential never reaches the log: it is masked, and only a person can enter it again
	let text = row.to_string();
	assert!(!text.contains("an-invented-indexer-key"));
	assert!(text.contains("[redacted]"));

	let id = row["id"].as_i64().ok_or("no id")?;
	let (status, answer) = rig
		.send(
			"POST",
			&format!("/api/v1/healer/changes/{id}/restore"),
			None,
		)
		.await?;
	assert_eq!(status, 200, "{answer}");
	assert_eq!(answer["status"], "waiting_for_owner");
	assert_eq!(fleet.applied(), Vec::new());

	let decisions = rig.kernel.decisions().await?;
	let decision = decisions
		.open
		.iter()
		.find(|decision| decision.playbook == "restore-indexer")
		.ok_or("no decision")?;
	rig.kernel
		.answer(
			&decision.id,
			Answer {
				choice: APPROVE.to_owned(),
				remember: None,
				confirmed: false,
				via: Via::Page,
			},
			Actor::user("owner"),
		)
		.await?;

	let applied = fleet.applied();
	let Some(FleetWrite::RecreateIndexer { payload, .. }) = applied.first() else {
		panic!("nothing was recreated: {applied:?}")
	};
	assert_eq!(payload["name"], "Example Indexer");
	assert!(!payload.to_string().contains("[redacted]"));

	// Asking twice is refused
	let (status, _) = rig
		.send(
			"POST",
			&format!("/api/v1/healer/changes/{id}/restore"),
			None,
		)
		.await?;
	assert_eq!(status, 409);
	Ok(())
}

// --- The release playbooks ---------------------------------------------------------------

fn dead_end_item(version: &str) -> ReleaseItem {
	let gib: i64 = 1 << 30;
	ReleaseItem {
		arr: Arr::Sonarr,
		app: "shows".to_owned(),
		item: "series:7".to_owned(),
		scope: "series:7/season:1".to_owned(),
		season: Some(1),
		id: 7,
		title: "Example Show".to_owned(),
		episodes: vec![701],
		original_language: Some("English".to_owned()),
		runtime_minutes: Some(45),
		released_at: Some(NOW_MS / 1000 - 30 * 86_400),
		recycle_bin: true,
		version: Some(version.to_owned()),
		releases: vec![json!({
			"guid": "example-guid-1",
			"title": "Example.Show.S01E01.1080p.HDTV.x264-EXAMPLE",
			"size": 2 * gib,
			"seeders": 25,
			"protocol": "torrent",
			"indexerId": 1,
			"episodeIds": [701],
			"languages": [{ "id": 1, "name": "English" }],
			"rejected": true,
			"rejections": [{ "reason": "QualityNotWanted", "message": "Quality is not wanted" }],
		})],
	}
}

fn media(languages: &str) -> ArrMediaInfo {
	ArrMediaInfo {
		audio_languages: languages.to_owned(),
		audio_stream_count: Some(1),
		audio_channels: Some(2),
		subtitles: String::new(),
		run_time: "45:00".to_owned(),
	}
}

#[tokio::test]
async fn a_forced_grab_previews_what_it_replaces_and_reopens_without_the_original_audio()
-> TestResult {
	let fleet = FakeFleet::with(|state| {
		state.names = sonarr_names();
		state.releases = ReleaseRead {
			items: vec![dead_end_item("5.0.0")],
			shows: vec![ShowRead {
				app: "shows".to_owned(),
				id: 7,
				title: "Example Show".to_owned(),
				tvdb_id: Some(70_001),
				runtime_minutes: Some(45),
			}],
			problems: Vec::new(),
		};
		state.replaces = vec![Replaced {
			kind: Replaced::LIBRARY_FILE.to_owned(),
			name: "Season 01/Example Show - S01E01.mkv".to_owned(),
			size: Some(1 << 29),
		}];
	});
	let rig = Rig::with_fleet("forced", None, Arc::clone(&fleet)).await?;
	rig.switch_on().await?;

	// The first pass finds the dead end and waits
	rig.run().await?;
	assert_eq!(fleet.applied(), Vec::new());
	let (_, releases) = rig.send("GET", "/api/v1/healer/releases", None).await?;
	assert_eq!(releases["deadEnds"].as_array().map(Vec::len), Some(1));
	assert!(
		releases["deadEnds"][0]["next"]
			.as_str()
			.is_some_and(|next| next.starts_with("waiting"))
	);
	assert_eq!(releases["advice"][0]["rules"], json!(["hdtv"]));

	// The owner asks to fill it now
	let (status, _) = rig
		.send(
			"POST",
			"/api/v1/healer/releases/fill-now",
			Some(json!({ "app": "shows", "item": "series:7/season:1" })),
		)
		.await?;
	assert_eq!(status, 200);
	rig.run().await?;

	// It replaces a file, so it waits for the owner, who sees what it replaces
	assert_eq!(fleet.applied(), Vec::new());
	let decisions = rig.kernel.decisions().await?;
	let decision = decisions
		.open
		.iter()
		.find(|decision| decision.playbook == "fill-now")
		.ok_or("no decision")?;
	let preview = decision.preview.as_ref().ok_or("no preview")?;
	assert_eq!(preview.replaces.len(), 1);
	assert_eq!(
		preview.replaces[0].name,
		"Season 01/Example Show - S01E01.mkv"
	);
	let incident_key = format!("forced:decision:{}", decision.id);
	rig.kernel
		.answer(
			&decision.id,
			Answer {
				choice: APPROVE.to_owned(),
				remember: None,
				confirmed: true,
				via: Via::Page,
			},
			Actor::user("owner"),
		)
		.await?;

	let applied = fleet.applied();
	let Some(FleetWrite::GrabRelease { guid, episodes, .. }) = applied.first() else {
		panic!("nothing was grabbed: {applied:?}")
	};
	assert_eq!(guid, "example-guid-1");
	assert_eq!(episodes, &vec![701]);

	// The import carries a dub only: the incident stays open and the grab is reopened
	fleet.lock().imported = vec![Imported {
		owner: 701,
		info: Some(media("ger")),
	}];
	rig.run().await?;
	let (_, releases) = rig.send("GET", "/api/v1/healer/releases", None).await?;
	assert_eq!(releases["forcedGrabs"][0]["state"], "reopened");
	let incident = rig.incident(&incident_key).await?.ok_or("no incident")?;
	assert!(incident["resolvedAt"].is_null());
	assert_eq!(incident["cause"], Cause::UnverifiedFile.id());

	// A file with the original audio closes it
	fleet.lock().imported = vec![Imported {
		owner: 701,
		info: Some(media("eng")),
	}];
	rig.run().await?;
	let (_, releases) = rig.send("GET", "/api/v1/healer/releases", None).await?;
	assert_eq!(releases["forcedGrabs"][0]["state"], "verified");
	let incident = rig.incident(&incident_key).await?.ok_or("no incident")?;
	assert!(!incident["resolvedAt"].is_null());
	Ok(())
}

fn example_show(id: i64, tvdb_id: u32) -> ShowRead {
	ShowRead {
		app: "shows".to_owned(),
		id,
		title: "Example Show".to_owned(),
		tvdb_id: Some(tvdb_id),
		runtime_minutes: Some(45),
	}
}

fn library_file(name: &str) -> Replaced {
	Replaced {
		kind: Replaced::LIBRARY_FILE.to_owned(),
		name: name.to_owned(),
		size: Some(1 << 29),
	}
}

#[tokio::test]
async fn a_pack_shows_every_file_it_reaches_in_its_decision() -> TestResult {
	for version in ["5.0.0", "4.0.15.2941"] {
		let mut item = dead_end_item(version);
		item.releases = vec![json!({
			"guid": "example-pack-1",
			"title": "Example.Show.S01.1080p.WEB-DL.x264-EXAMPLE",
			"size": 4_000_000_000_u64,
			"seeders": 25,
			"protocol": "torrent",
			"indexerId": 1,
			"episodeIds": [701, 702],
			"mappedEpisodeInfo": [
				{ "id": 701, "seasonNumber": 1 },
				{ "id": 702, "seasonNumber": 1 },
			],
			"languages": [{ "id": 1, "name": "English" }],
			"rejected": true,
			"rejections": [{ "reason": "FullSeason", "message": "Full season pack" }],
		})];
		let fleet = FakeFleet::with(|state| {
			state.names = sonarr_names();
			state.releases = ReleaseRead {
				items: vec![item],
				shows: vec![example_show(7, 70_001)],
				problems: Vec::new(),
			};
			// Only the episode the pack holds beside the missing one has a file
			state.files = vec![(702, library_file("Season 01/Example Show - S01E02.mkv"))];
		});
		let rig = Rig::with_fleet("pack", None, Arc::clone(&fleet)).await?;
		rig.switch_on().await?;

		rig.run().await?;

		assert_eq!(fleet.applied(), Vec::new(), "{version}");
		let decisions = rig.kernel.decisions().await?;
		let decision = decisions
			.open
			.iter()
			.find(|decision| decision.playbook == "pack-grab")
			.ok_or("no decision")?;
		let preview = decision.preview.as_ref().ok_or("no preview")?;
		let names: Vec<&str> = preview
			.replaces
			.iter()
			.map(|file| file.name.as_str())
			.collect();
		assert_eq!(
			names,
			vec!["Season 01/Example Show - S01E02.mkv"],
			"{version}"
		);
	}
	Ok(())
}

#[tokio::test]
async fn each_season_of_a_series_keeps_its_own_dead_end() -> TestResult {
	let mut viable = dead_end_item("5.0.0");
	viable.scope = "series:7/season:2".to_owned();
	viable.season = Some(2);
	viable.episodes = vec![801];
	viable.releases = vec![json!({
		"guid": "example-guid-2",
		"title": "Example.Show.S02E01.1080p.WEB-DL.x264-EXAMPLE",
		"size": 2_000_000_000_u64,
		"seeders": 25,
		"protocol": "torrent",
		"indexerId": 1,
		"episodeIds": [801],
		"languages": [{ "id": 1, "name": "English" }],
		"rejected": false,
		"rejections": [],
	})];
	let fleet = FakeFleet::with(|state| {
		state.names = sonarr_names();
		state.releases = ReleaseRead {
			items: vec![dead_end_item("5.0.0"), viable],
			shows: vec![example_show(7, 70_001)],
			problems: Vec::new(),
		};
	});
	let rig = Rig::with_fleet("seasons", None, Arc::clone(&fleet)).await?;
	rig.switch_on().await?;

	rig.run().await?;
	let (_, first) = rig.send("GET", "/api/v1/healer/releases", None).await?;
	rig.run().await?;
	let (_, second) = rig.send("GET", "/api/v1/healer/releases", None).await?;

	// The viable second season leaves the first one's wait where it was
	for releases in [&first, &second] {
		assert_eq!(releases["deadEnds"].as_array().map(Vec::len), Some(1));
		assert_eq!(releases["deadEnds"][0]["item"], "series:7/season:1");
	}
	assert_eq!(
		first["deadEnds"][0]["since"],
		second["deadEnds"][0]["since"]
	);
	assert_eq!(
		second["deadEnds"][0]["searches"].as_array().map(Vec::len),
		Some(2)
	);
	Ok(())
}

#[tokio::test]
async fn an_approved_override_is_held_to_the_same_file_check() -> TestResult {
	let fleet = FakeFleet::with(|state| {
		state.names = sonarr_names();
		state.releases = ReleaseRead {
			items: vec![dead_end_item("5.0.0")],
			shows: vec![example_show(7, 70_001)],
			problems: Vec::new(),
		};
	});
	let rig = Rig::with_fleet("override", None, Arc::clone(&fleet)).await?;
	rig.switch_on().await?;
	rig.run().await?;

	let (status, answer) = rig
		.send(
			"POST",
			"/api/v1/healer/releases/override",
			Some(json!({ "app": "shows", "item": "series:7/season:1", "guid": "example-guid-1" })),
		)
		.await?;
	assert_eq!(status, 200, "{answer}");
	let decisions = rig.kernel.decisions().await?;
	let decision = decisions
		.open
		.iter()
		.find(|decision| decision.playbook == "override-grab")
		.ok_or("no decision")?;
	let incident_key = format!("forced:decision:{}", decision.id);
	rig.kernel
		.answer(
			&decision.id,
			Answer {
				choice: APPROVE.to_owned(),
				remember: None,
				confirmed: true,
				via: Via::Page,
			},
			Actor::user("owner"),
		)
		.await?;
	let applied = fleet.applied();
	let Some(FleetWrite::GrabRelease { item, guid, .. }) = applied.first() else {
		panic!("nothing was grabbed: {applied:?}")
	};
	assert_eq!(
		(item.as_str(), guid.as_str()),
		("series:7", "example-guid-1")
	);

	// The import carries a dub only: the override is reopened and its incident stays open
	fleet.lock().imported = vec![Imported {
		owner: 701,
		info: Some(media("ger")),
	}];
	rig.run().await?;

	let (_, releases) = rig.send("GET", "/api/v1/healer/releases", None).await?;
	assert_eq!(releases["forcedGrabs"].as_array().map(Vec::len), Some(1));
	assert_eq!(releases["forcedGrabs"][0]["state"], "reopened");
	let incident = rig.incident(&incident_key).await?.ok_or("no incident")?;
	assert!(incident["resolvedAt"].is_null());
	assert_eq!(incident["cause"], Cause::UnverifiedFile.id());
	Ok(())
}

#[tokio::test]
async fn an_override_of_a_title_two_series_share_waits_for_an_alias() -> TestResult {
	let mut item = dead_end_item("5.0.0");
	let mut dated = item.releases[0].clone();
	dated["guid"] = json!("example-guid-2");
	dated["title"] = json!("Example.Show.2019.S01E01.1080p.HDTV.x264-EXAMPLE");
	item.releases.push(dated);
	let fleet = FakeFleet::with(|state| {
		state.names = sonarr_names();
		state.releases = ReleaseRead {
			items: vec![item],
			shows: vec![example_show(7, 70_001), example_show(9, 90_001)],
			problems: Vec::new(),
		};
	});
	let rig = Rig::with_fleet("collision", None, Arc::clone(&fleet)).await?;
	rig.switch_on().await?;
	rig.run().await?;

	let (status, answer) = rig
		.send(
			"POST",
			"/api/v1/healer/releases/override",
			Some(json!({ "app": "shows", "item": "series:7/season:1", "guid": "example-guid-1" })),
		)
		.await?;

	assert_eq!(status, 422, "{answer}");
	assert!(
		answer["message"]
			.as_str()
			.is_some_and(|message| message.contains("other series of the same name"))
	);
	let (_, releases) = rig.send("GET", "/api/v1/healer/releases", None).await?;
	assert!(releases["deadEnds"][0]["offers"][0]["collision"].is_string());
	assert_eq!(rig.kernel.decisions().await?.open.len(), 0);
	assert_eq!(fleet.applied(), Vec::new());

	// An alias with its year sets the series apart: a release naming that year may go on, and
	// one naming none stays held
	let (status, _) = rig
		.send(
			"POST",
			"/api/v1/healer/aliases",
			Some(json!({ "app": "shows", "seriesId": 7, "title": "Example Show (2019)" })),
		)
		.await?;
	assert_eq!(status, 200);
	rig.run().await?;
	let (_, releases) = rig.send("GET", "/api/v1/healer/releases", None).await?;
	assert!(releases["deadEnds"][0]["offers"][0]["collision"].is_string());
	assert!(releases["deadEnds"][0]["offers"][1]["collision"].is_null());
	let (status, answer) = rig
		.send(
			"POST",
			"/api/v1/healer/releases/override",
			Some(json!({ "app": "shows", "item": "series:7/season:1", "guid": "example-guid-2" })),
		)
		.await?;
	assert_eq!(status, 200, "{answer}");
	Ok(())
}

#[tokio::test]
async fn an_approved_override_waiting_on_its_run_or_asked_again_keeps_its_file_check() -> TestResult
{
	for handoff in ["paused", "asked again"] {
		let fleet = FakeFleet::with(|state| {
			state.names = sonarr_names();
			state.releases = ReleaseRead {
				items: vec![dead_end_item("5.0.0")],
				shows: vec![example_show(7, 70_001)],
				problems: Vec::new(),
			};
		});
		let rig = Rig::with_fleet("override-pending", None, Arc::clone(&fleet)).await?;
		rig.switch_on().await?;
		rig.run().await?;
		let (status, answer) = rig
			.send(
				"POST",
				"/api/v1/healer/releases/override",
				Some(
					json!({ "app": "shows", "item": "series:7/season:1", "guid": "example-guid-1" }),
				),
			)
			.await?;
		assert_eq!(status, 200, "{answer}");
		let first = rig
			.kernel
			.decisions()
			.await?
			.open
			.first()
			.map(|decision| decision.id.clone())
			.ok_or("no decision")?;
		let incident_key = format!("forced:decision:{first}");

		if handoff == "paused" {
			rig.approve_without_running("override-grab").await?;
		} else {
			// What it replaces changed since the owner saw it: the approval asks again
			fleet.lock().replaces = vec![library_file("Season 01/Example Show - S01E01.mkv")];
			rig.answer_open("override-grab", APPROVE).await?;
			assert_eq!(rig.kernel.decisions().await?.open.len(), 1, "{handoff}");
		}
		rig.run().await?;

		// The grab is still followed, and its incident stays open
		let (_, releases) = rig.send("GET", "/api/v1/healer/releases", None).await?;
		assert_eq!(releases["forcedGrabs"][0]["state"], "waiting", "{handoff}");
		let incident = rig.incident(&incident_key).await?.ok_or("no incident")?;
		assert!(incident["resolvedAt"].is_null(), "{handoff}");

		if handoff == "paused" {
			rig.kernel.recover().await?;
		} else {
			rig.answer_open("override-grab", APPROVE).await?;
		}
		assert_eq!(fleet.applied().len(), 1, "{handoff}");
		fleet.lock().imported = vec![Imported {
			owner: 701,
			info: Some(media("ger")),
		}];
		rig.run().await?;

		let (_, releases) = rig.send("GET", "/api/v1/healer/releases", None).await?;
		assert_eq!(releases["forcedGrabs"][0]["state"], "reopened", "{handoff}");
		let incident = rig.incident(&incident_key).await?.ok_or("no incident")?;
		assert!(incident["resolvedAt"].is_null(), "{handoff}");
	}
	Ok(())
}

#[tokio::test]
async fn an_override_of_a_release_mapped_into_another_season_is_refused() -> TestResult {
	let mut item = dead_end_item("5.0.0");
	// The ids name the episode asked for alone; the mapping also places one in season 2
	item.releases[0]["episodeIds"] = json!([701]);
	item.releases[0]["mappedEpisodeInfo"] = json!([
		{ "id": 701, "seasonNumber": 1 },
		{ "id": 801, "seasonNumber": 2 },
	]);
	let fleet = FakeFleet::with(|state| {
		state.names = sonarr_names();
		state.releases = ReleaseRead {
			items: vec![item],
			shows: vec![example_show(7, 70_001)],
			problems: Vec::new(),
		};
	});
	let rig = Rig::with_fleet("override-scope", None, Arc::clone(&fleet)).await?;
	rig.switch_on().await?;
	rig.run().await?;

	let (status, answer) = rig
		.send(
			"POST",
			"/api/v1/healer/releases/override",
			Some(json!({ "app": "shows", "item": "series:7/season:1", "guid": "example-guid-1" })),
		)
		.await?;

	assert_eq!(status, 422, "{answer}");
	let (_, releases) = rig.send("GET", "/api/v1/healer/releases", None).await?;
	let offer = &releases["deadEnds"][0]["offers"][0];
	assert_eq!(offer["covers"], json!([701, 801]));
	assert!(
		offer["outOfScope"]
			.as_str()
			.is_some_and(|why| why.contains("season(s) 2"))
	);
	assert_eq!(rig.kernel.decisions().await?.open.len(), 0);
	assert_eq!(fleet.applied(), Vec::new());
	Ok(())
}

#[tokio::test]
async fn an_override_of_a_release_naming_several_seasons_is_refused() -> TestResult {
	for version in ["5.0.0", "4.0.15.2941"] {
		let mut item = dead_end_item(version);
		item.releases[0]["title"] = json!("Example.Show.S01.S02.1080p.WEB-DL.x264-EXAMPLE");
		item.releases[0]["mappedEpisodeInfo"] = json!([{ "id": 701, "seasonNumber": 1 }]);
		let fleet = FakeFleet::with(|state| {
			state.names = sonarr_names();
			state.releases = ReleaseRead {
				items: vec![item],
				shows: vec![example_show(7, 70_001)],
				problems: Vec::new(),
			};
		});
		let rig = Rig::with_fleet("override-seasons", None, Arc::clone(&fleet)).await?;
		rig.switch_on().await?;
		rig.run().await?;

		let (status, answer) = rig
			.send(
				"POST",
				"/api/v1/healer/releases/override",
				Some(
					json!({ "app": "shows", "item": "series:7/season:1", "guid": "example-guid-1" }),
				),
			)
			.await?;

		assert_eq!(status, 422, "{version}: {answer}");
		assert_eq!(rig.kernel.decisions().await?.open.len(), 0, "{version}");
		assert_eq!(fleet.applied(), Vec::new(), "{version}");
	}
	Ok(())
}

#[tokio::test]
async fn a_grab_asked_again_many_times_then_turned_down_is_dropped() -> TestResult {
	let fleet = FakeFleet::with(|state| {
		state.names = sonarr_names();
		state.releases = ReleaseRead {
			items: vec![dead_end_item("5.0.0")],
			shows: vec![example_show(7, 70_001)],
			problems: Vec::new(),
		};
	});
	let rig = Rig::with_fleet("override-chain", None, Arc::clone(&fleet)).await?;
	rig.switch_on().await?;
	rig.run().await?;
	let (status, answer) = rig
		.send(
			"POST",
			"/api/v1/healer/releases/override",
			Some(json!({ "app": "shows", "item": "series:7/season:1", "guid": "example-guid-1" })),
		)
		.await?;
	assert_eq!(status, 200, "{answer}");
	let first = rig
		.kernel
		.decisions()
		.await?
		.open
		.first()
		.map(|decision| decision.id.clone())
		.ok_or("no decision")?;
	let incident_key = format!("forced:decision:{first}");

	// Each approval finds something else to replace, and asks again
	for round in 0..20 {
		fleet.lock().replaces = vec![library_file(&format!("Season 01/Example {round}.mkv"))];
		rig.answer_open("override-grab", APPROVE).await?;
	}
	rig.run().await?;
	let (_, releases) = rig.send("GET", "/api/v1/healer/releases", None).await?;
	assert_eq!(releases["forcedGrabs"][0]["state"], "waiting");

	rig.answer_open("override-grab", DENY).await?;
	rig.run().await?;

	let (_, releases) = rig.send("GET", "/api/v1/healer/releases", None).await?;
	assert_eq!(releases["forcedGrabs"][0]["state"], "dropped");
	let incident = rig.incident(&incident_key).await?.ok_or("no incident")?;
	assert!(!incident["resolvedAt"].is_null());
	assert_eq!(fleet.applied(), Vec::new());
	Ok(())
}

#[tokio::test]
async fn aliases_are_added_listed_and_removed() -> TestResult {
	let stack_sonarr = smock::start(SonarrState::example(KEY)).await?;
	let connector = Connector::new()?;
	let sonarr_client = Sonarr::new(
		&connector,
		"shows",
		Sonarr::settings(&stack_sonarr.url(), Secret::new(KEY))?,
		sonarr::Options::default(),
	);
	let rig = Rig::start("aliases", Healer::new(Settings::default())).await?;
	rig.services.apply(
		&Apps::new().with("shows", Arc::new(sonarr_client)),
		&BTreeSet::new(),
	);
	let alias = json!({ "app": "shows", "seriesId": 7, "title": "Example Show Abroad" });

	let (status, _) = rig
		.send("POST", "/api/v1/healer/aliases", Some(alias.clone()))
		.await?;
	assert_eq!(status, 200);
	let (status, _) = rig
		.send("POST", "/api/v1/healer/aliases", Some(alias.clone()))
		.await?;
	assert_eq!(status, 409);
	let (status, _) = rig
		.send(
			"POST",
			"/api/v1/healer/aliases",
			Some(json!({ "app": "nowhere", "seriesId": 7, "title": "Example" })),
		)
		.await?;
	assert_eq!(status, 404);

	let (_, list) = rig.send("GET", "/api/v1/healer/aliases", None).await?;
	assert_eq!(list["aliases"][0]["title"], "Example Show Abroad");
	assert_eq!(list["aliases"][0]["source"], "owner");
	assert_eq!(list["apps"], json!(["shows"]));

	let (status, _) = rig
		.send("POST", "/api/v1/healer/aliases/remove", Some(alias))
		.await?;
	assert_eq!(status, 200);
	let (_, list) = rig.send("GET", "/api/v1/healer/aliases", None).await?;
	assert_eq!(list["aliases"], json!([]));
	Ok(())
}

#[tokio::test]
async fn only_an_admin_writes_and_the_pages_write_through_internal() -> TestResult {
	let stack_sonarr = smock::start(SonarrState::example(KEY)).await?;
	let connector = Connector::new()?;
	let sonarr_client = Sonarr::new(
		&connector,
		"shows",
		Sonarr::settings(&stack_sonarr.url(), Secret::new(KEY))?,
		sonarr::Options::default(),
	);
	let rig = Rig::start("admin", Healer::new(Settings::default())).await?;
	rig.services.apply(
		&Apps::new().with("shows", Arc::new(sonarr_client)),
		&BTreeSet::new(),
	);
	let alias = json!({ "app": "shows", "seriesId": 3, "title": "Example Elsewhere" });

	let (status, _) = rig
		.send_as(None, "POST", "/api/v1/healer/aliases", Some(alias.clone()))
		.await?;
	assert_eq!(status, 401);
	let (status, _) = rig
		.send_as(
			Some(Role::Viewer),
			"POST",
			"/internal/healer/aliases",
			Some(alias.clone()),
		)
		.await?;
	assert_eq!(status, 403);
	for path in [
		"/internal/healer/runtime/check",
		"/internal/healer/changes/1/restore",
	] {
		let (status, _) = rig
			.send_as(Some(Role::Viewer), "POST", path, Some(json!({})))
			.await?;
		assert_eq!(status, 403, "{path}");
	}
	let (_, listed) = rig.send("GET", "/api/v1/healer/aliases", None).await?;
	assert_eq!(listed["aliases"], json!([]));

	let (status, _) = rig
		.send("POST", "/internal/healer/aliases", Some(alias))
		.await?;
	assert_eq!(status, 200);
	let (_, listed) = rig.send("GET", "/api/v1/healer/aliases", None).await?;
	assert_eq!(listed["aliases"][0]["addedBy"], "owner");
	Ok(())
}

#[tokio::test]
async fn a_token_cannot_send_a_restore_through_a_settings_playbook() -> TestResult {
	let fleet = FakeFleet::with(|state| state.names = sonarr_names());
	let rig = Rig::with_fleet("token", None, Arc::clone(&fleet)).await?;
	rig.switch_on().await?;
	let mut fields = serde_json::Map::new();
	fields.insert("recycleBin".to_owned(), json!("/elsewhere"));
	// A restore-only write that shares its operation and its target with a settings write
	let write = FleetWrite::ConfigFields {
		arr: Arr::Sonarr,
		section: super::write::MEDIA_MANAGEMENT.to_owned(),
		fields,
	};
	let item = json!({
		"playbook": super::write::ARR_SETTING.name,
		"target": write.target(),
		"description": "Put the recycle bin elsewhere",
		"params": write.params(),
	});
	let grant = TokenGrant {
		id: "tok1".to_owned(),
		name: "script".to_owned(),
		scopes: Scopes::DEFAULT,
		created_by: User {
			id: uuid::Uuid::nil(),
			username: "owner".to_owned(),
			role: Role::Admin,
		},
		agent: "script".to_owned(),
	};
	let mut request = Request::builder()
		.method("POST")
		.uri("/api/v1/core/actions")
		.header("content-type", "application/json")
		.body(Body::from(
			json!({ "service": "healer", "items": [item.clone()] }).to_string(),
		))?;
	request.extensions_mut().insert(grant);
	let response = octarr_core::actions::routes(rig.kernel.clone())
		.oneshot(request)
		.await?;
	let status = response.status().as_u16();
	let body: Json = serde_json::from_slice(&to_bytes(response.into_body(), 1 << 20).await?)?;
	assert_eq!(status, 403, "{body}");
	assert_eq!(body["code"], "service_only");

	// The healer's own proposal of that write through the settings playbook is refused too
	let proposal = Proposal::new(
		super::write::ARR_SETTING.name,
		write.target(),
		"Put the recycle bin elsewhere",
	)
	.params(write.params());
	let outcome = rig
		.kernel
		.propose("healer", proposal, Actor::playbook())
		.await?;
	assert_eq!(outcome.result, OutcomeKind::Blocked, "{outcome:?}");
	assert_eq!(outcome.guard.as_deref(), Some("pre_check"));
	assert_eq!(fleet.applied(), Vec::<FleetWrite>::new());
	Ok(())
}

#[test]
fn each_playbook_makes_only_its_own_writes() {
	use super::write::{
		ARR_SETTING, CLIENT_ACTIVE_LIMIT, CLIENT_PORT, CLIENT_TUNNEL, RESTORE_CLIENT,
		RESTORE_INDEXER,
	};

	let preferences = |bind_tunnel, listen_port, max| FleetWrite::ClientPreferences {
		client: "torrents".to_owned(),
		bind_tunnel,
		listen_port,
		max_active_downloads: max,
		dont_count_slow_torrents: None,
		excluded_file_names: None,
	};
	assert!(CLIENT_TUNNEL.makes(&preferences(true, None, None)));
	assert!(!CLIENT_TUNNEL.makes(&preferences(true, Some(1), None)));
	assert!(CLIENT_PORT.makes(&preferences(false, Some(1), None)));
	assert!(!CLIENT_PORT.makes(&preferences(false, Some(1), Some(3))));
	assert!(CLIENT_ACTIVE_LIMIT.makes(&preferences(false, None, Some(3))));
	assert!(!CLIENT_ACTIVE_LIMIT.makes(&preferences(false, Some(1), Some(3))));
	assert!(!RESTORE_CLIENT.makes(&preferences(true, None, None)));
	let recreate = |payload| FleetWrite::RecreateIndexer {
		arr: Arr::Sonarr,
		payload,
	};
	assert!(RESTORE_INDEXER.makes(&recreate(json!({ "name": "Example" }))));
	// A masked credential is never written back, whoever proposes it
	assert!(!RESTORE_INDEXER.makes(&recreate(json!({ "apiKey": "[redacted]" }))));
	assert!(!ARR_SETTING.makes(&FleetWrite::ConfigFields {
		arr: Arr::Sonarr,
		section: super::write::MEDIA_MANAGEMENT.to_owned(),
		fields: serde_json::Map::new(),
	}));
}

#[tokio::test]
async fn a_login_never_reaches_a_snapshot_a_diff_a_preview_or_the_api() -> TestResult {
	let preferences = |user: &str, password: &str, max: i64| {
		json!({
			"proxy_username": user,
			"proxy_password": password,
			"web_ui_username": user,
			"max_active_downloads": max,
			"rss_feed_url": format!("https://{user}:{password}@feeds.example/rss"),
		})
	};
	let key = ObjectKey::new("torrents", ObjectKind::ClientPreferences, "preferences");
	let fleet = FakeFleet::with(|state| {
		state.names = AppNames {
			clients: vec!["torrents".to_owned()],
			..sonarr_names()
		};
		state.watched = vec![(key.clone(), preferences("firstlogin", "firstpass", 3))];
	});
	let rig = Rig::with_fleet("login", None, Arc::clone(&fleet)).await?;
	rig.run().await?;
	// Someone signs the client's proxy in as another account, and lets more run at once
	fleet.lock().watched = vec![(key, preferences("secondlogin", "secondpass", 5))];
	rig.run().await?;

	let stored: Vec<String> = rig
		.db
		.read(|connection| {
			let mut rows = Vec::new();
			for sql in [
				"SELECT body FROM healer_watched",
				"SELECT coalesce(before, '') || coalesce(after, '') || fields || restore \
				 FROM healer_outside_changes",
			] {
				let mut statement = connection.prepare(sql)?;
				let found = statement
					.query_map([], |row| row.get::<_, String>(0))?
					.collect::<Result<Vec<_>, _>>()?;
				rows.extend(found);
			}
			Ok::<_, octarr_core::db::DbError>(rows)
		})
		.await?;
	let (_, api) = rig.send("GET", "/api/v1/healer/changes", None).await?;
	let rows = api["changes"].as_array().ok_or("no changes")?;
	assert_eq!(rows.len(), 1, "{api}");
	assert!(stored.len() >= 2, "{stored:?}");
	for text in stored
		.iter()
		.map(String::as_str)
		.chain([api.to_string().as_str()])
	{
		for login in ["firstlogin", "secondlogin", "firstpass", "secondpass"] {
			assert!(!text.contains(login), "{login} shows in {text}");
		}
	}
	// The preview puts back only what can be read: the setting, never a login
	assert_eq!(
		rows[0]["restore"]["payload"]["max_active_downloads"], 3,
		"{api}"
	);
	assert!(api.to_string().contains("feeds.example"));
	Ok(())
}

#[tokio::test]
async fn a_restore_shows_how_its_decision_settled_and_a_declined_one_can_be_asked_again()
-> TestResult {
	let fleet = FakeFleet::with(|state| {
		state.names = sonarr_names();
		state.watched = vec![(
			ObjectKey::new("shows", ObjectKind::Indexer, "1"),
			indexer(1, "Example Indexer"),
		)];
	});
	let rig = Rig::with_fleet("settle", None, Arc::clone(&fleet)).await?;
	rig.switch_on().await?;
	rig.run().await?;
	fleet.lock().watched.clear();
	rig.run().await?;
	let (_, changes) = rig.send("GET", "/api/v1/healer/changes", None).await?;
	let id = changes["changes"][0]["id"].as_i64().ok_or("no change")?;
	let restore = format!("/api/v1/healer/changes/{id}/restore");
	let (status, _) = rig.send("POST", &restore, None).await?;
	assert_eq!(status, 200);
	assert_eq!(rig.first_restore_status().await?, "waiting_for_owner");

	// Turned down: the row says so, and the restore can be asked for again
	rig.answer_open("restore-indexer", DENY).await?;
	assert_eq!(rig.first_restore_status().await?, "declined");
	assert_eq!(fleet.applied(), Vec::new());
	let (status, again) = rig.send("POST", &restore, None).await?;
	assert_eq!(status, 200, "{again}");
	assert_eq!(again["status"], "waiting_for_owner");

	// Approved: the row follows the decision to the action it led to
	rig.answer_open("restore-indexer", APPROVE).await?;
	assert_eq!(rig.first_restore_status().await?, "restored");
	assert_eq!(fleet.applied().len(), 1);
	let (status, _) = rig.send("POST", &restore, None).await?;
	assert_eq!(status, 409);
	Ok(())
}

#[tokio::test]
async fn an_approved_restore_not_run_yet_stays_asked_for() -> TestResult {
	let fleet = FakeFleet::with(|state| {
		state.names = sonarr_names();
		state.watched = vec![(
			ObjectKey::new("shows", ObjectKind::Indexer, "1"),
			indexer(1, "Example Indexer"),
		)];
	});
	let rig = Rig::with_fleet("pending-restore", None, Arc::clone(&fleet)).await?;
	rig.switch_on().await?;
	rig.run().await?;
	fleet.lock().watched.clear();
	rig.run().await?;
	let (_, changes) = rig.send("GET", "/api/v1/healer/changes", None).await?;
	let id = changes["changes"][0]["id"].as_i64().ok_or("no change")?;
	let restore = format!("/api/v1/healer/changes/{id}/restore");
	let (status, _) = rig.send("POST", &restore, None).await?;
	assert_eq!(status, 200);

	// Approved, but its run is not in the ledger yet: the page shows it still asked for
	rig.approve_without_running("restore-indexer").await?;
	assert_eq!(rig.first_restore_status().await?, "waiting_for_owner");
	let (status, _) = rig.send("POST", &restore, None).await?;
	assert_eq!(status, 409);
	assert_eq!(rig.kernel.decisions().await?.open.len(), 0);

	// Once it runs, the row follows it to where it landed
	rig.kernel.recover().await?;
	assert_eq!(rig.first_restore_status().await?, "restored");
	assert_eq!(fleet.applied().len(), 1);
	Ok(())
}

impl Rig {
	/// How the newest outside change's restore stands, as the changes page reads it.
	async fn first_restore_status(&self) -> Result<Json, Box<dyn std::error::Error>> {
		let (_, changes) = self.send("GET", "/api/v1/healer/changes", None).await?;
		Ok(changes["changes"][0]["restoreStatus"].clone())
	}

	/// Approves the open decision of `playbook` as the owner, and stops there: the answer is
	/// kept, but its run has not put the action in the ledger yet, as when the engine stops in
	/// between. `Kernel::recover` runs it.
	async fn approve_without_running(
		&self,
		playbook: &str,
	) -> Result<String, Box<dyn std::error::Error>> {
		let decisions = self.kernel.decisions().await?;
		let id = decisions
			.open
			.iter()
			.find(|decision| decision.playbook == playbook)
			.ok_or("no decision")?
			.id
			.clone();
		let at = NOW_MS;
		let decision = id.clone();
		self.db
			.write(move |connection| {
				connection.execute(
					"UPDATE decisions SET status = 'answered', chosen = 'approve',
						answered_by_kind = 'user', answered_by_id = 'owner', answered_via = 'page',
						answered_at = ?2, one_tap_token_hash = NULL, execution = 'pending'
					WHERE id = ?1",
					octarr_core::db::rusqlite::params![decision, at],
				)?;
				Ok::<_, octarr_core::db::DbError>(())
			})
			.await?;
		Ok(id)
	}

	/// Answers the open decision of `playbook` with `choice`, as the owner, confirming it.
	async fn answer_open(&self, playbook: &str, choice: &str) -> TestResult {
		let decisions = self.kernel.decisions().await?;
		let decision = decisions
			.open
			.iter()
			.find(|decision| decision.playbook == playbook)
			.ok_or("no decision")?;
		self.kernel
			.answer(
				&decision.id,
				Answer {
					choice: choice.to_owned(),
					remember: None,
					confirmed: true,
					via: Via::Page,
				},
				Actor::user("owner"),
			)
			.await?;
		Ok(())
	}
}
