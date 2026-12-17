//! Every playbook of the service through a real kernel, against a mock qBittorrent and a mock
//! Transmission: what each sends, what the ledger keeps, and what the guards stop.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, SystemTime};

use octarr_core::actions::{
	APPROVE, ActionError, Actor, Answer, Authority, Filter, Kernel, Limits, Mode, Outcome,
	OutcomeKind, Proposal, Status, Target, UndoRequest, Via, WritePermit,
};
use octarr_core::apps::Apps;
use octarr_core::db::{Database, DbOptions};
use octarr_core::events::Events;
use octarr_core::metrics::Registry;
use octarr_core::service::{Head, Registrar, Services, SummaryThreads};
use octarr_mocks::Fault;
use octarr_mocks::qbittorrent::{self as qmock, MockQBittorrent, QBittorrentState};
use octarr_mocks::transmission::{self as tmock, MockTransmission, TransmissionState};
use octarr_tentacles::Instant;
use octarr_tentacles::download::{
	AddOptions, DownloadClient, TRANSFER, operation, parse_magnet, torrent_file_target,
};
use octarr_tentacles::http::{Connector, Secret};
use octarr_tentacles::qbittorrent::{self, QBittorrent};
use octarr_tentacles::transmission::{self, Transmission};
use serde_json::{Value, json};

use super::{STAGED_FILE_MAX, STAGED_MAX, STAGED_TTL, StageRefusal, Staged, playbook};
use crate::poll::TRANSFERS;
use crate::service::Downloads;
use crate::torrent;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const KEY: &str = "downloads-actions-key";
const USER: &str = "example-user";
const PASSWORD: &str = "example-password";
const START: i64 = 1_800_000_000_000;

/// A torrent file of one file, called `name`.
fn torrent_file(name: &str) -> Vec<u8> {
	format!(
		"d8:announce23:http://example.invalid/4:infod6:lengthi5e4:name{}:{name}12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaaee",
		name.len()
	)
	.into_bytes()
}

/// A directory of the test's own, removed at the end.
struct Scratch(PathBuf);

impl Scratch {
	fn new(name: &str) -> std::io::Result<Self> {
		let stamp = SystemTime::now()
			.duration_since(SystemTime::UNIX_EPOCH)
			.unwrap_or_default()
			.as_nanos();
		let path = std::env::temp_dir().join(format!(
			"octarr-downloads-actions-{}-{name}-{stamp}",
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

/// A client of each mock, as the configuration would name them.
fn clients(
	qbittorrent: &MockQBittorrent,
	transmission: &MockTransmission,
) -> Result<(Apps, Arc<Transmission>), Box<dyn std::error::Error>> {
	let connector = Connector::new()?;
	let qbittorrent_client = QBittorrent::new(
		&connector,
		"torrents",
		QBittorrent::settings(&qbittorrent.url(), Secret::new(KEY))?,
		qbittorrent::Options {
			transfers_ttl: Duration::ZERO,
			client_ttl: Duration::ZERO,
		},
	);
	let transmission_client = Arc::new(Transmission::new(
		&connector,
		"daemon",
		Transmission::settings(&transmission.url(), Some((USER, Secret::new(PASSWORD))))?,
		transmission::Options {
			transfers_ttl: Duration::ZERO,
			client_ttl: Duration::ZERO,
			port_test_ttl: None,
		},
	));
	let apps = Apps::new()
		.with("torrents", Arc::new(qbittorrent_client))
		.with("daemon", Arc::clone(&transmission_client));

	Ok((apps, transmission_client))
}

/// The service mounted with a kernel in `mode`, and a mock of each client.
struct Rig {
	_dir: Scratch,
	db: Database,
	kernel: Kernel,
	downloads: Downloads,
	services: Services,
	events: Events,
	qbittorrent: MockQBittorrent,
	transmission: MockTransmission,
	transmission_client: Arc<Transmission>,
}

impl Rig {
	async fn start(name: &str, mode: Mode) -> Result<Self, Box<dyn std::error::Error>> {
		Self::start_with(name, mode, QBittorrentState::example(KEY)).await
	}

	async fn start_with(
		name: &str,
		mode: Mode,
		qbittorrent: QBittorrentState,
	) -> Result<Self, Box<dyn std::error::Error>> {
		let dir = Scratch::new(name)?;
		let db = Database::open(dir.0.join("octarr.db"), DbOptions::default()).await?;
		let clock = Arc::new(AtomicI64::new(START));
		let kernel = Kernel::with(
			db.clone(),
			Events::new(0),
			Limits::default(),
			Arc::new(move || clock.load(Ordering::Acquire)),
		);
		let downloads = Downloads::default();
		let events = Events::new(0);
		let mut registrar = Registrar::new()
			.with_actions(kernel.clone())
			.telling(events.clone());
		registrar.register(downloads.clone())?;
		db.migrate(&registrar.migrations()).await?;
		let (services, _) = registrar.mount(&Head {
			db: db.clone(),
			registry: Registry::new(),
			summaries: SummaryThreads::Caller,
		})?;
		kernel.set_mode(mode, &Actor::user("owner")).await?;

		let qbittorrent = qmock::start(qbittorrent).await?;
		let transmission = tmock::start(TransmissionState::example(USER, PASSWORD)).await?;
		let (apps, transmission_client) = clients(&qbittorrent, &transmission)?;
		services.apply(&apps, &BTreeSet::new());

		Ok(Self {
			_dir: dir,
			db,
			kernel,
			downloads,
			services,
			events,
			qbittorrent,
			transmission,
			transmission_client,
		})
	}

	/// Proposes `playbook` for the transfer `id` of `client`, as an admin signed in.
	async fn propose(
		&self,
		playbook: &str,
		client: &str,
		id: &str,
		more: Value,
	) -> Result<Outcome, ActionError> {
		self.propose_at(playbook, Target::new(TRANSFER, id), client, more)
			.await
	}

	async fn propose_at(
		&self,
		playbook: &str,
		target: Target,
		client: &str,
		more: Value,
	) -> Result<Outcome, ActionError> {
		let mut params = json!({ "client": client });

		if let (Some(params), Value::Object(more)) = (params.as_object_mut(), more) {
			params.extend(more);
		}

		self.kernel
			.propose_as(
				crate::ID,
				Proposal::new(playbook, target, format!("{playbook} from a test")).params(params),
				Actor::user("owner"),
				Authority::FULL,
			)
			.await
	}

	async fn row(
		&self,
		outcome: &Outcome,
	) -> Result<octarr_core::actions::ActionView, ActionError> {
		self.kernel
			.action(outcome.action_id.as_deref().unwrap_or_default())
			.await
	}

	/// Proposes `playbook` to qBittorrent, which takes the call but can't be read after it: the
	/// row is left to be read back later, as a restart between the call and its read-back would.
	/// `reads` is how many reads the pre-check makes before the call.
	async fn propose_unread(
		&self,
		playbook: &str,
		target: Target,
		more: Value,
		reads: u32,
	) -> Result<Outcome, ActionError> {
		const LIST: &str = "/api/v2/sync/maindata";

		self.qbittorrent
			.inject_times(LIST, Fault::SlowBody(Duration::ZERO), reads);
		self.qbittorrent.inject(LIST, Fault::ServerError(500));
		let outcome = self.propose_at(playbook, target, "torrents", more).await;
		self.qbittorrent.clear_faults();

		outcome
	}

	/// How many reads of the list qBittorrent got before its first write since the log was last
	/// emptied.
	fn reads_before_write(&self) -> u32 {
		let reads = self
			.qbittorrent
			.requests()
			.into_iter()
			.take_while(|request| !request.write)
			.filter(|request| request.path == "/api/v2/sync/maindata")
			.count();

		u32::try_from(reads).unwrap_or(u32::MAX)
	}

	/// The engine started again on the same database: a kernel, a service and clients of their
	/// own, which remember nothing of the calls before. The services are kept for as long as the
	/// kernel is used, as they hold the clients.
	fn restart(&self) -> Result<(Kernel, Services), Box<dyn std::error::Error>> {
		let clock = Arc::new(AtomicI64::new(START + 60_000));
		let kernel = Kernel::with(
			self.db.clone(),
			Events::new(0),
			Limits::default(),
			Arc::new(move || clock.load(Ordering::Acquire)),
		);
		let mut registrar = Registrar::new().with_actions(kernel.clone());
		registrar.register(Downloads::default())?;
		let (services, _) = registrar.mount(&Head {
			db: self.db.clone(),
			registry: Registry::new(),
			summaries: SummaryThreads::Caller,
		})?;
		let (apps, _) = clients(&self.qbittorrent, &self.transmission)?;
		services.apply(&apps, &BTreeSet::new());

		Ok((kernel, services))
	}

	fn transmission_place(&self, hash: &str) -> Option<i64> {
		self.transmission
			.state()
			.torrent(hash)
			.map(|torrent| torrent.queue_position)
	}

	fn qbittorrent_state(&self, hash: &str) -> Option<String> {
		self.qbittorrent
			.state()
			.torrent(hash)
			.map(|torrent| torrent.state.clone())
	}

	fn transmission_writes(&self) -> Vec<String> {
		self.transmission
			.calls()
			.into_iter()
			.map(|(method, _)| method.replace('-', "_"))
			.filter(|method| {
				!matches!(
					method.as_str(),
					"session_get" | "torrent_get" | "session_stats" | "free_space"
				)
			})
			.collect()
	}
}

fn ok(outcome: &Outcome, kind: OutcomeKind) {
	assert_eq!(outcome.result, kind, "{:?}", outcome.message);
}

#[tokio::test]
async fn a_pause_is_written_down_sent_read_back_and_undone() -> TestResult {
	let rig = Rig::start("pause", Mode::Auto).await?;
	let hash = qmock::hash(1);

	let outcome = rig
		.propose(playbook::PAUSE, "torrents", &hash, json!({}))
		.await?;
	let row = rig.row(&outcome).await?;
	let paused = rig.qbittorrent_state(&hash);
	let undone = rig
		.kernel
		.undo(&row.id, Actor::user("owner"), UndoRequest::default())
		.await?;
	let resumed = rig.qbittorrent_state(&hash);

	ok(&outcome, OutcomeKind::Succeeded);
	assert_eq!(row.service, "downloads");
	assert_eq!(row.playbook, "pause");
	assert_eq!(row.status, Status::Succeeded);
	assert_eq!(row.actor, Actor::user("owner"));
	assert_eq!(paused.as_deref(), Some("stoppedDL"));
	ok(&undone, OutcomeKind::Succeeded);
	assert_ne!(resumed.as_deref(), Some("stoppedDL"));
	assert_eq!(
		rig.kernel.action(&row.id).await?.status,
		Status::Undone,
		"the pause is undone once the resume is read back"
	);
	Ok(())
}

#[tokio::test]
async fn in_observe_mode_every_action_is_a_shadow_and_nothing_is_sent() -> TestResult {
	let rig = Rig::start("observe", Mode::Observe).await?;
	let hash = qmock::hash(1);
	rig.qbittorrent.forget_requests();

	let outcomes = [
		rig.propose(playbook::PAUSE, "torrents", &hash, json!({}))
			.await?,
		rig.propose(playbook::REMOVE_KEEPING_DATA, "torrents", &hash, json!({}))
			.await?,
		rig.propose(
			playbook::REORDER,
			"daemon",
			&tmock_hash(5),
			json!({ "to": "top" }),
		)
		.await?,
	];
	let rows = rig
		.kernel
		.list(Filter {
			service: Some("downloads".to_owned()),
			..Filter::default()
		})
		.await?;

	for outcome in &outcomes {
		ok(outcome, OutcomeKind::Shadow);
	}

	assert_eq!(rows.len(), 3);
	assert!(rows.iter().all(|row| row.status == Status::Shadow));
	assert_eq!(rig.qbittorrent.writes(), Vec::new());
	assert_eq!(rig.transmission_writes(), Vec::<String>::new());
	Ok(())
}

fn tmock_hash(number: u32) -> String {
	qmock::hash(number)
}

#[tokio::test]
async fn removing_with_data_waits_for_the_owner_who_confirms_it_on_the_page() -> TestResult {
	let rig = Rig::start("remove-with-data", Mode::Auto).await?;
	let hash = qmock::hash(2);

	let outcome = rig
		.propose(playbook::REMOVE_WITH_DATA, "torrents", &hash, json!({}))
		.await?;
	let id = outcome.decision_id.clone().unwrap_or_default();
	let decision = rig.kernel.decision(&id).await?;
	let untouched = rig.qbittorrent.state().removed.clone();
	let unconfirmed = rig
		.kernel
		.answer(
			&id,
			Answer {
				choice: APPROVE.to_owned(),
				remember: None,
				confirmed: false,
				via: Via::Page,
			},
			Actor::user("owner"),
		)
		.await;
	let confirmed = rig
		.kernel
		.answer(
			&id,
			Answer {
				choice: APPROVE.to_owned(),
				remember: None,
				confirmed: true,
				via: Via::Page,
			},
			Actor::user("owner"),
		)
		.await?;

	ok(&outcome, OutcomeKind::NeedsDecision);
	assert_eq!(decision.service, "downloads");
	assert!(
		decision
			.choices
			.iter()
			.any(|choice| choice.id == APPROVE && choice.destructive)
	);
	assert_eq!(
		decision
			.preview
			.as_ref()
			.map(|preview| (preview.replaces.len(), preview.verified)),
		Some((1, true))
	);
	assert_eq!(untouched, Vec::new());
	assert!(matches!(
		unconfirmed,
		Err(ActionError::Conflict("confirmation_required", _))
	));
	assert_eq!(
		confirmed.outcome.map(|outcome| outcome.result),
		Some(OutcomeKind::Succeeded)
	);
	assert_eq!(rig.qbittorrent.state().removed, vec![(hash, true)]);
	Ok(())
}

#[tokio::test]
async fn both_removals_take_act_a2_even_as_a_question() -> TestResult {
	let rig = Rig::start("removals-a2", Mode::Auto).await?;
	let removal = |name: &str| {
		let mut proposal = Proposal::new(
			name,
			Target::new(TRANSFER, qmock::hash(9)),
			"Remove from a test",
		);
		proposal.ask = true;
		rig.kernel.removes(crate::ID, &proposal)
	};

	assert!(removal(playbook::REMOVE_KEEPING_DATA)?);
	assert!(removal(playbook::REMOVE_WITH_DATA)?);
	assert!(!removal(playbook::PAUSE)?);
	Ok(())
}

#[tokio::test]
async fn a_removal_judges_the_list_as_it_reads_now_not_a_copy_kept() -> TestResult {
	let rig = Rig::start("remove-kept-list", Mode::Auto).await?;
	// The client keeps its list for a while, as the engine's does
	let connector = Connector::new()?;
	let kept = Arc::new(QBittorrent::new(
		&connector,
		"torrents",
		QBittorrent::settings(&rig.qbittorrent.url(), Secret::new(KEY))?,
		qbittorrent::Options {
			transfers_ttl: Duration::from_secs(3600),
			client_ttl: Duration::from_secs(3600),
		},
	));
	rig.services.apply(
		&Apps::new()
			.with("torrents", Arc::clone(&kept))
			.with("daemon", Arc::clone(&rig.transmission_client)),
		&BTreeSet::new(),
	);
	let hash = qmock::hash(9);
	// The kept list is read while the transfer is gone, then it comes back
	let back = {
		let mut state = rig.qbittorrent.state();
		let at = state
			.torrents
			.iter()
			.position(|torrent| torrent.hash.eq_ignore_ascii_case(&hash))
			.ok_or("no torrent 9")?;
		state.torrents.remove(at)
	};
	let gone = kept.list(Instant::now() + Duration::from_secs(10)).await?;
	rig.qbittorrent.state().add(back);

	let outcome = rig
		.propose(playbook::REMOVE_KEEPING_DATA, "torrents", &hash, json!({}))
		.await?;

	assert!(
		gone.iter()
			.all(|transfer| !transfer.id.as_str().eq_ignore_ascii_case(&hash))
	);
	ok(&outcome, OutcomeKind::Succeeded);
	assert_eq!(rig.qbittorrent.state().removed, vec![(hash, false)]);
	Ok(())
}

#[tokio::test]
async fn removing_a_transfer_the_client_lost_already_tells_the_pages_that_show_it() -> TestResult {
	let rig = Rig::start("remove-gone", Mode::Auto).await?;
	let hash = qmock::hash(9);
	rig.qbittorrent
		.state()
		.torrents
		.retain(|torrent| !torrent.hash.eq_ignore_ascii_case(&hash));
	let mut heard = rig.events.subscribe();

	let outcome = rig
		.propose(playbook::REMOVE_KEEPING_DATA, "torrents", &hash, json!({}))
		.await?;
	let change = tokio::time::timeout(Duration::from_secs(10), heard.next()).await??;

	ok(&outcome, OutcomeKind::AlreadyDone);
	assert_eq!(rig.qbittorrent.state().removed, Vec::new());
	assert!(
		change.topics.iter().any(|topic| topic == TRANSFERS),
		"{:?}",
		change.topics
	);
	Ok(())
}

#[tokio::test]
async fn removing_keeping_the_data_runs_in_auto_and_keeps_the_files() -> TestResult {
	let rig = Rig::start("remove-keeping", Mode::Auto).await?;
	let hash = qmock::hash(9);

	let outcome = rig
		.propose(playbook::REMOVE_KEEPING_DATA, "torrents", &hash, json!({}))
		.await?;
	let row = rig.row(&outcome).await?;

	ok(&outcome, OutcomeKind::Succeeded);
	assert!(!row.destructive);
	assert_eq!(rig.qbittorrent.state().removed, vec![(hash, false)]);
	Ok(())
}

#[tokio::test]
async fn a_reorder_moves_the_transfer_and_is_refused_where_the_client_has_no_queue() -> TestResult {
	let mut without_queue = QBittorrentState::example(KEY);
	without_queue.queueing = false;
	let rig = Rig::start_with("reorder", Mode::Auto, without_queue).await?;
	let daemon = tmock_hash(5);
	rig.qbittorrent.forget_requests();

	let moved = rig
		.propose(playbook::REORDER, "daemon", &daemon, json!({ "to": "top" }))
		.await?;
	let place = rig
		.transmission
		.state()
		.torrent(&daemon)
		.map(|torrent| torrent.queue_position);
	let refused = rig
		.propose(
			playbook::REORDER,
			"torrents",
			&qmock::hash(6),
			json!({ "to": "top" }),
		)
		.await?;
	let nowhere = rig
		.propose(
			playbook::REORDER,
			"daemon",
			&daemon,
			json!({ "to": "sideways" }),
		)
		.await?;

	ok(&moved, OutcomeKind::Succeeded);
	assert_eq!(place, Some(0));
	ok(&refused, OutcomeKind::Blocked);
	assert_eq!(refused.guard.as_deref(), Some("pre_check"));
	assert_eq!(rig.qbittorrent.writes(), Vec::new());
	ok(&nowhere, OutcomeKind::Blocked);
	Ok(())
}

#[tokio::test]
async fn a_force_start_runs_where_the_client_can_and_is_refused_where_it_cannot() -> TestResult {
	let rig = Rig::start("force-start", Mode::Auto).await?;
	let hash = qmock::hash(6);

	let forced = rig
		.propose(
			playbook::FORCE_START,
			"torrents",
			&hash,
			json!({ "forced": true }),
		)
		.await?;
	let state = rig
		.qbittorrent
		.state()
		.torrent(&hash)
		.map(|torrent| torrent.force_start);
	let row = rig.row(&forced).await?;
	let undone = rig
		.kernel
		.undo(&row.id, Actor::user("owner"), UndoRequest::default())
		.await?;
	let after_undo = rig
		.qbittorrent
		.state()
		.torrent(&hash)
		.map(|torrent| torrent.force_start);
	let refused = rig
		.propose(
			playbook::FORCE_START,
			"daemon",
			&tmock_hash(5),
			json!({ "forced": true }),
		)
		.await?;

	ok(&forced, OutcomeKind::Succeeded);
	assert_eq!(state, Some(true));
	ok(&undone, OutcomeKind::Succeeded);
	assert_eq!(after_undo, Some(false));
	ok(&refused, OutcomeKind::Blocked);
	assert_eq!(rig.transmission_writes(), Vec::<String>::new());
	Ok(())
}

#[tokio::test]
async fn a_category_is_set_read_back_and_changed_back() -> TestResult {
	let rig = Rig::start("category", Mode::Auto).await?;
	let hash = qmock::hash(1);

	let set = rig
		.propose(
			playbook::SET_CATEGORY,
			"torrents",
			&hash,
			json!({ "category": "example" }),
		)
		.await?;
	let category = |rig: &Rig| {
		rig.qbittorrent
			.state()
			.torrent(&hash)
			.map(|torrent| torrent.category.clone())
	};
	let after = category(&rig);
	let again = rig
		.propose(
			playbook::SET_CATEGORY,
			"torrents",
			&hash,
			json!({ "category": "example" }),
		)
		.await?;
	let row = rig.row(&set).await?;
	let undone = rig
		.kernel
		.undo(&row.id, Actor::user("owner"), UndoRequest::default())
		.await?;

	ok(&set, OutcomeKind::Succeeded);
	assert_eq!(after.as_deref(), Some("example"));
	ok(&again, OutcomeKind::AlreadyDone);
	ok(&undone, OutcomeKind::Succeeded);
	assert_eq!(category(&rig).as_deref(), Some(""));
	Ok(())
}

#[tokio::test]
async fn a_recheck_and_a_resume_reach_the_one_transfer_they_name() -> TestResult {
	let rig = Rig::start("recheck", Mode::Auto).await?;
	let running = qmock::hash(1);
	let stopped = qmock::hash(7);

	let rechecked = rig
		.propose(playbook::RECHECK, "torrents", &running, json!({}))
		.await?;
	let resumed = rig
		.propose(playbook::RESUME, "torrents", &stopped, json!({}))
		.await?;
	let resumed_again = rig
		.propose(playbook::RESUME, "torrents", &stopped, json!({}))
		.await?;
	let writes = rig.qbittorrent.writes();

	ok(&rechecked, OutcomeKind::Succeeded);
	ok(&resumed, OutcomeKind::Succeeded);
	ok(&resumed_again, OutcomeKind::AlreadyDone);
	assert_ne!(
		rig.qbittorrent_state(&stopped).as_deref(),
		Some("stoppedDL")
	);
	assert_eq!(
		writes.len(),
		2,
		"one request for each action, none for the one done"
	);
	Ok(())
}

#[tokio::test]
async fn an_action_on_a_transfer_the_client_lacks_or_on_everything_sends_nothing() -> TestResult {
	let rig = Rig::start("gone", Mode::Auto).await?;
	rig.qbittorrent.forget_requests();

	let gone = rig
		.propose(playbook::PAUSE, "torrents", &qmock::hash(99), json!({}))
		.await?;
	let no_client = rig
		.propose(playbook::PAUSE, "elsewhere", &qmock::hash(1), json!({}))
		.await?;
	let everything = rig
		.propose(playbook::REMOVE_WITH_DATA, "torrents", "all", json!({}))
		.await;
	let pattern = rig
		.kernel
		.propose_each(
			crate::ID,
			vec![Proposal::new(
				playbook::REMOVE_WITH_DATA,
				Target::new(TRANSFER, "*"),
				"every transfer",
			)],
			&Actor::user("owner"),
			Authority::FULL,
		)
		.await;

	ok(&gone, OutcomeKind::Blocked);
	ok(&no_client, OutcomeKind::Blocked);
	assert!(matches!(everything, Err(ActionError::NotConcrete(_))));
	assert!(matches!(pattern, Err(ActionError::NotConcrete(_))));
	assert_eq!(rig.qbittorrent.writes(), Vec::new());
	Ok(())
}

/// A magnet link of the torrent hash `hash`.
fn magnet(hash: &str) -> String {
	format!("magnet:?xt=urn:btih:{hash}&dn=Example")
}

#[tokio::test]
async fn a_magnet_link_is_added_only_for_the_hash_its_action_names() -> TestResult {
	let rig = Rig::start("magnet", Mode::Auto).await?;
	let wanted = "1234567890abcdef1234567890abcdef12345678";
	let other = "abcdefabcdefabcdefabcdefabcdefabcdefabcd";
	let target = parse_magnet(&magnet(wanted))?.target;

	let added = rig
		.propose_at(
			playbook::ADD_MAGNET,
			target.clone(),
			"daemon",
			json!({ "link": magnet(wanted) }),
		)
		.await?;
	// A proposal whose link names another torrent than its target sends nothing
	let mismatched = rig
		.propose_at(
			playbook::ADD_MAGNET,
			Target::new(TRANSFER, other),
			"daemon",
			json!({ "link": magnet(wanted) }),
		)
		.await?;
	// A permit for one hash adds no other
	let permit = WritePermit::for_tests_of(operation::ADD_MAGNET, "daemon", target, 1);
	let deadline = Instant::now() + Duration::from_secs(10);
	let refused = rig
		.transmission_client
		.add_magnet(&permit, &magnet(other), &AddOptions::default(), deadline)
		.await;
	let has = |hash: &str| rig.transmission.state().torrent(hash).is_some();

	ok(&added, OutcomeKind::Succeeded);
	assert!(has(wanted));
	ok(&mismatched, OutcomeKind::Blocked);
	assert!(refused.is_err());
	assert!(!has(other));
	assert_eq!(permit.remaining(), 1);
	Ok(())
}

#[tokio::test]
async fn a_torrent_file_is_added_by_its_digest_once_it_was_sent_ahead() -> TestResult {
	let rig = Rig::start("torrent-file", Mode::Auto).await?;
	let file = torrent_file("example");
	let digest = torrent_file_target(&file).ok_or("an empty file")?;

	let unstaged = rig
		.propose_at(
			playbook::ADD_TORRENT_FILE,
			digest.clone(),
			"daemon",
			json!({}),
		)
		.await?;
	let staged = rig
		.downloads
		.staged()
		.stage(file)
		.map_err(StageRefusal::as_str)?;
	let added = rig
		.propose_at(
			playbook::ADD_TORRENT_FILE,
			staged.target.clone(),
			"daemon",
			json!({ "infoHash": staged.info_hash }),
		)
		.await?;

	ok(&unstaged, OutcomeKind::Blocked);
	assert_eq!(staged.target, digest);
	ok(&added, OutcomeKind::Succeeded);
	assert_eq!(rig.transmission.state().torrents.len(), 17);
	assert!(
		rig.transmission
			.state()
			.torrent(&staged.info_hash)
			.is_some()
	);
	Ok(())
}

#[tokio::test]
async fn an_addition_of_a_torrent_file_names_its_info_hash_and_is_read_back_by_it_after_a_restart()
-> TestResult {
	let rig = Rig::start("torrent-file-restart", Mode::Auto).await?;
	let staged = rig
		.downloads
		.staged()
		.stage(torrent_file("example"))
		.map_err(StageRefusal::as_str)?;
	let other = "0123456789abcdef0123456789abcdef01234567";
	rig.qbittorrent.forget_requests();

	let unnamed = rig
		.propose_at(
			playbook::ADD_TORRENT_FILE,
			staged.target.clone(),
			"torrents",
			json!({}),
		)
		.await?;
	let misnamed = rig
		.propose_at(
			playbook::ADD_TORRENT_FILE,
			staged.target.clone(),
			"torrents",
			json!({ "infoHash": other }),
		)
		.await?;
	let writes_refused = rig.qbittorrent.writes();
	let other_file = rig
		.downloads
		.staged()
		.stage(torrent_file("another"))
		.map_err(StageRefusal::as_str)?;
	rig.qbittorrent.forget_requests();
	let other_added = rig
		.propose_at(
			playbook::ADD_TORRENT_FILE,
			other_file.target,
			"torrents",
			json!({ "infoHash": other_file.info_hash }),
		)
		.await?;
	let reads = rig.reads_before_write();
	let added = rig
		.propose_unread(
			playbook::ADD_TORRENT_FILE,
			staged.target.clone(),
			json!({ "infoHash": staged.info_hash.to_uppercase() }),
			reads,
		)
		.await?;
	let (kernel, _services) = rig.restart()?;
	let recovered = kernel.recover().await?;
	let row = kernel
		.action(added.action_id.as_deref().unwrap_or_default())
		.await?;

	ok(&unnamed, OutcomeKind::Blocked);
	ok(&misnamed, OutcomeKind::Blocked);
	assert_eq!(writes_refused, Vec::new());
	ok(&other_added, OutcomeKind::Succeeded);
	ok(&added, OutcomeKind::Unverified);
	assert!(rig.qbittorrent.state().torrent(&staged.info_hash).is_some());
	assert_eq!(recovered.landed, 1);
	assert_eq!(row.status, Status::Succeeded);
	Ok(())
}

#[tokio::test]
async fn a_torrent_file_already_added_is_not_sent_again() -> TestResult {
	let rig = Rig::start("torrent-file-twice", Mode::Auto).await?;
	let stage = || {
		rig.downloads
			.staged()
			.stage(torrent_file("example"))
			.map_err(StageRefusal::as_str)
	};
	let staged = stage()?;
	let first = rig
		.propose_at(
			playbook::ADD_TORRENT_FILE,
			staged.target.clone(),
			"daemon",
			json!({ "infoHash": staged.info_hash }),
		)
		.await?;
	let staged = stage()?;
	let writes = rig.transmission_writes().len();

	let second = rig
		.propose_at(
			playbook::ADD_TORRENT_FILE,
			staged.target.clone(),
			"daemon",
			json!({ "infoHash": staged.info_hash }),
		)
		.await?;

	ok(&first, OutcomeKind::Succeeded);
	ok(&second, OutcomeKind::AlreadyDone);
	assert_eq!(rig.transmission_writes().len(), writes);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_torrent_file_waits_for_its_action_fifteen_minutes_and_then_makes_room() -> TestResult {
	let staged = Staged::default();
	let files: Vec<Vec<u8>> = (0..=STAGED_MAX)
		.map(|number| torrent_file(&format!("example-{number}")))
		.collect();
	let (last, waiting) = files.split_last().ok_or("no files")?;

	for file in waiting {
		staged.stage(file.clone()).map_err(StageRefusal::as_str)?;
	}

	let full = staged.stage(last.clone());
	tokio::time::advance(STAGED_TTL.saturating_sub(Duration::from_secs(1))).await;
	let still_full = staged.stage(last.clone());
	let first = torrent_file_target(&files[0]).ok_or("an empty file")?;
	let kept = staged.get(&first.id).is_some();
	tokio::time::advance(Duration::from_secs(1)).await;
	let gone = staged.get(&first.id).is_none();
	let room = staged.stage(last.clone());

	assert_eq!(full, Err(StageRefusal::Full));
	assert_eq!(still_full, Err(StageRefusal::Full));
	assert!(kept);
	assert!(gone);
	assert!(room.is_ok());
	Ok(())
}

#[test]
fn only_torrent_metainfo_is_staged_and_no_larger_than_the_front_door_takes() -> TestResult {
	let staged = Staged::default();
	let file = torrent_file("example");
	let info_hash = torrent::read(&file)?.info_hash;
	let mut large = file.clone();
	large.resize(STAGED_FILE_MAX + 1, b' ');

	let taken = staged.stage(file).map_err(StageRefusal::as_str)?;

	assert_eq!(taken.info_hash, info_hash);
	assert_eq!(
		staged.stage(b"d4:infod4:name7:examplee".to_vec()),
		Err(StageRefusal::NotATorrent)
	);
	assert_eq!(
		staged.stage(b"not a torrent".to_vec()),
		Err(StageRefusal::NotATorrent)
	);
	assert_eq!(staged.stage(Vec::new()), Err(StageRefusal::Empty));
	assert_eq!(staged.stage(large), Err(StageRefusal::TooLarge));
	assert_eq!(
		u64::try_from(STAGED_FILE_MAX)?,
		octarr_core::proxy::MAX_BODY_BYTES
	);
	Ok(())
}

#[tokio::test]
async fn every_row_names_the_downloads_service_and_who_asked() -> TestResult {
	let rig = Rig::start("ledger", Mode::Auto).await?;

	rig.propose(playbook::PAUSE, "torrents", &qmock::hash(1), json!({}))
		.await?;
	rig.kernel
		.propose_as(
			crate::ID,
			Proposal::new(
				playbook::PAUSE,
				Target::new(TRANSFER, tmock_hash(1)),
				"pause from a script",
			)
			.params(json!({ "client": "daemon" })),
			Actor::token("token-1", "ops"),
			Authority::FULL,
		)
		.await?;
	let rows = rig
		.kernel
		.list(Filter {
			service: Some("downloads".to_owned()),
			..Filter::default()
		})
		.await?;
	let actors: Vec<Option<String>> = rows.iter().map(|row| row.actor.id.clone()).collect();

	assert_eq!(rows.len(), 2);
	assert!(rows.iter().all(|row| row.service == "downloads"));
	assert!(actors.contains(&Some("token-1".to_owned())));
	assert!(actors.contains(&Some("owner".to_owned())));
	Ok(())
}

#[tokio::test]
async fn a_magnet_link_is_read_without_a_client_and_a_file_is_taken_only_from_an_actor()
-> TestResult {
	use axum::body::{Body, to_bytes};
	use axum::http::Request;
	use tower::ServiceExt as _;

	let rig = Rig::start("routes", Mode::Auto).await?;
	let hash = "1234567890abcdef1234567890abcdef12345678";
	let router = rig.services.router();
	rig.transmission.forget_requests();
	rig.qbittorrent.forget_requests();

	let query = url::form_urlencoded::Serializer::new(String::new())
		.append_pair("link", &magnet(hash))
		.finish();
	let read = router
		.clone()
		.oneshot(Request::get(format!("/api/v1/downloads/magnet?{query}")).body(Body::empty())?)
		.await?;
	let read_status = read.status().as_u16();
	let target: Value = serde_json::from_slice(&to_bytes(read.into_body(), 1 << 16).await?)?;
	let not_a_magnet = router
		.clone()
		.oneshot(Request::get("/api/v1/downloads/magnet?link=nothing").body(Body::empty())?)
		.await?
		.status()
		.as_u16();
	let anonymous = router
		.oneshot(
			Request::post("/api/v1/downloads/files")
				.body(Body::from(b"d4:infod4:name7:examplee".to_vec()))?,
		)
		.await?
		.status()
		.as_u16();

	assert_eq!(read_status, 200);
	assert_eq!(target, json!({ "kind": "download", "id": hash }));
	assert_eq!(not_a_magnet, 422);
	assert_eq!(anonymous, 401);
	assert_eq!(rig.qbittorrent.requests().len(), 0);
	assert_eq!(rig.transmission.requests().len(), 0);
	Ok(())
}

#[tokio::test]
async fn a_script_stages_a_torrent_file_up_to_what_the_front_door_takes() -> TestResult {
	use axum::body::{Body, to_bytes};
	use axum::http::Request;
	use octarr_core::auth::{Role, Scope, Scopes, TokenGrant, User};
	use tower::ServiceExt as _;

	let rig = Rig::start("stage-route", Mode::Auto).await?;
	let router = rig.services.router();
	let grant = TokenGrant {
		id: "token-1".to_owned(),
		name: "script".to_owned(),
		scopes: Scopes::empty().with(Scope::ActA1),
		created_by: User {
			id: uuid::Uuid::new_v4(),
			username: "owner".to_owned(),
			role: Role::Admin,
		},
		agent: "script".to_owned(),
	};
	let post = |body: Vec<u8>| -> Result<Request<Body>, axum::http::Error> {
		let mut request = Request::post("/api/v1/downloads/files").body(Body::from(body))?;
		request.extensions_mut().insert(grant.clone());
		Ok(request)
	};
	let file = torrent_file("example");
	let info_hash = torrent::read(&file)?.info_hash;
	let digest = torrent_file_target(&file).ok_or("an empty file")?;

	let staged = router.clone().oneshot(post(file)?).await?;
	let staged_status = staged.status().as_u16();
	let answer: Value = serde_json::from_slice(&to_bytes(staged.into_body(), 1 << 16).await?)?;
	let not_a_torrent = router
		.clone()
		.oneshot(post(b"d4:infod4:name7:examplee".to_vec())?)
		.await?
		.status()
		.as_u16();
	let too_large = router
		.oneshot(post(vec![b'd'; STAGED_FILE_MAX + 1])?)
		.await?
		.status()
		.as_u16();

	assert_eq!(staged_status, 200);
	assert_eq!(
		answer,
		json!({ "kind": digest.kind, "id": digest.id, "infoHash": info_hash })
	);
	assert_eq!(not_a_torrent, 422);
	assert_eq!(too_large, 413);
	Ok(())
}

#[tokio::test]
async fn a_move_up_or_down_is_read_back_against_the_place_it_names_after_a_restart() -> TestResult {
	let rig = Rig::start("reorder-restart", Mode::Auto).await?;
	let hash = qmock::hash(3);
	let place = |rig: &Rig| {
		rig.qbittorrent
			.state()
			.torrent(&hash)
			.map(|torrent| torrent.priority)
			.ok_or("no torrent 3")
	};
	let from = place(&rig)?;
	rig.qbittorrent.forget_requests();

	let down = rig
		.propose(
			playbook::REORDER,
			"torrents",
			&hash,
			json!({ "to": "down", "from": from }),
		)
		.await?;
	let reads = rig.reads_before_write();
	let up = rig
		.propose_unread(
			playbook::REORDER,
			Target::new(TRANSFER, &hash),
			json!({ "to": "up", "from": from + 1 }),
			reads,
		)
		.await?;
	let after_up = place(&rig)?;
	let (kernel, services) = rig.restart()?;
	let landed = kernel.recover().await?;
	drop((kernel, services));
	let unmoved = rig
		.propose_unread(
			playbook::REORDER,
			Target::new(TRANSFER, &hash),
			json!({ "to": "down", "from": from }),
			reads,
		)
		.await?;
	// As if the call never took: the transfer is where it was before it
	if let Some(torrent) = rig.qbittorrent.state().torrent(&hash) {
		torrent.priority = from;
	}
	let (kernel, _services) = rig.restart()?;
	let missing = kernel.recover().await?;

	ok(&down, OutcomeKind::Succeeded);
	ok(&up, OutcomeKind::Unverified);
	assert_eq!(after_up, from);
	assert_eq!((landed.landed, landed.missing), (1, 0));
	ok(&unmoved, OutcomeKind::Unverified);
	assert_eq!((missing.landed, missing.missing), (0, 1));
	Ok(())
}

#[tokio::test]
async fn a_move_is_refused_without_a_place_to_read_back_or_from_a_place_it_left() -> TestResult {
	let rig = Rig::start("reorder-refused", Mode::Auto).await?;
	let daemon = tmock_hash(5);
	let unplaced = tmock_hash(6);
	let from = rig.transmission_place(&daemon).ok_or("no torrent 5")?;
	if let Some(torrent) = rig.transmission.state().torrent(&unplaced) {
		torrent.queue_position = -1;
	}

	let outcomes = [
		rig.propose(
			playbook::REORDER,
			"daemon",
			&unplaced,
			json!({ "to": "top" }),
		)
		.await?,
		rig.propose(playbook::REORDER, "daemon", &daemon, json!({ "to": "up" }))
			.await?,
		rig.propose(
			playbook::REORDER,
			"daemon",
			&daemon,
			json!({ "to": "down", "from": from + 2 }),
		)
		.await?,
	];

	for outcome in &outcomes {
		ok(outcome, OutcomeKind::Blocked);
		assert_eq!(outcome.guard.as_deref(), Some("pre_check"));
	}

	assert_eq!(rig.transmission_writes(), Vec::<String>::new());
	assert_eq!(rig.transmission_place(&daemon), Some(from));
	Ok(())
}

#[tokio::test]
async fn a_reorder_judges_a_place_and_the_queue_s_ends_from_one_listing() -> TestResult {
	let rig = Rig::start("reorder-one-listing", Mode::Auto).await?;
	let hash = qmock::hash(3);
	rig.qbittorrent.forget_requests();

	let outcome = rig
		.propose(
			playbook::REORDER,
			"torrents",
			&hash,
			json!({ "to": "bottom" }),
		)
		.await?;
	let requests = rig.qbittorrent.requests();
	let written = requests
		.iter()
		.position(|request| request.write)
		.ok_or("no write")?;
	let lists = |requests: &[octarr_mocks::Recorded]| {
		requests
			.iter()
			.filter(|request| request.path == "/api/v2/sync/maindata")
			.count()
	};

	ok(&outcome, OutcomeKind::Succeeded);
	// A second listing could show the queue another moment than the place was read at
	assert_eq!(lists(requests.get(..written).unwrap_or_default()), 1);
	assert_eq!(lists(requests.get(written..).unwrap_or_default()), 1);
	Ok(())
}
