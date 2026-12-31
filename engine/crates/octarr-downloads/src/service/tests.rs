//! The downloads service against the head it plugs into, and a mock qBittorrent and a mock
//! Transmission.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::{Body, to_bytes};
use axum::http::Request;
use octarr_core::apps::Apps;
use octarr_core::db::{Database, DbOptions};
use octarr_core::events::{Events, Watch};
use octarr_core::jobs::{Job, JobContext};
use octarr_core::metrics::Registry;
use octarr_core::service::verdicts::{
	StrikeCount, TransferVerdict, VerdictKind, VerdictLink, VerdictSource,
};
use octarr_core::service::{
	Head, RegisterError, Registrar, Services, SummaryOutcome, SummaryThreads,
};
use octarr_mocks::Fault;
use octarr_mocks::qbittorrent::{self as qmock, MockQBittorrent, QBittorrentState};
use octarr_mocks::transmission::{self as tmock, MockTransmission, TransmissionState};
use octarr_tentacles::download::DownloadClient;
use octarr_tentacles::http::{Connector, Secret};
use octarr_tentacles::qbittorrent::{self, QBittorrent};
use octarr_tentacles::transmission::{self, Transmission};
use serde_json::{Value, json};
use tower::ServiceExt as _;

use super::*;
use crate::poll::{self, BUDGET, Progress, SPAN_TICKS, TICK, transfer_topic};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const KEY: &str = "downloads-test-key";
const USER: &str = "example-user";
const PASSWORD: &str = "example-password";

/// How often the tests' service asks a watched page's clients.
const QUICK: Duration = Duration::from_millis(20);

/// A directory of the test's own, removed at the end.
struct Scratch(PathBuf);

impl Scratch {
	fn new(name: &str) -> std::io::Result<Self> {
		let stamp = SystemTime::now()
			.duration_since(SystemTime::UNIX_EPOCH)
			.unwrap_or_default()
			.as_nanos();
		let path = std::env::temp_dir().join(format!(
			"octarr-downloads-{}-{name}-{stamp}",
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

/// `work`, or an error after 10 s: a guard, so a test that fails waits for nothing for ever.
async fn bounded<T>(work: impl Future<Output = T>) -> Result<T, Box<dyn std::error::Error>> {
	tokio::time::timeout(Duration::from_secs(10), work)
		.await
		.map_err(|_| "waited too long".into())
}

/// Lets a minute pass on a paused clock, and every task run that wants to.
async fn a_minute_passes() {
	tokio::time::pause();

	for _ in 0..6 {
		tokio::time::advance(TICK).await;

		for _ in 0..10 {
			tokio::task::yield_now().await;
		}
	}

	tokio::time::resume();
}

/// The service, mounted on a database of its own, and a mock of each client.
struct Rig {
	_dir: Scratch,
	db: Database,
	registry: Registry,
	events: Events,
	services: Services,
	jobs: Vec<Job>,
	router: Router,
	downloads: Downloads,
	qbittorrent: MockQBittorrent,
	transmission: MockTransmission,
	connector: Connector,
}

impl Rig {
	async fn start(name: &str) -> Result<Self, Box<dyn std::error::Error>> {
		Self::start_with(
			name,
			Downloads::polling_every(QUICK),
			QBittorrentState::example(KEY),
		)
		.await
	}

	async fn start_with(
		name: &str,
		downloads: Downloads,
		qbittorrent: QBittorrentState,
	) -> Result<Self, Box<dyn std::error::Error>> {
		Self::start_beside(name, downloads, qbittorrent, |_| Ok(())).await
	}

	/// The rig, with whatever other services `others` registers beside the downloads service.
	async fn start_beside(
		name: &str,
		downloads: Downloads,
		qbittorrent: QBittorrentState,
		others: impl FnOnce(&mut Registrar) -> Result<(), RegisterError>,
	) -> Result<Self, Box<dyn std::error::Error>> {
		let dir = Scratch::new(name)?;
		let db = Database::open(dir.0.join("octarr.db"), DbOptions::default()).await?;
		let events = Events::new(0);
		let mut registrar = Registrar::new().telling(events.clone());
		registrar.register(downloads.clone())?;
		others(&mut registrar)?;
		db.migrate(&registrar.migrations()).await?;
		let registry = Registry::new();
		let (services, jobs) = registrar.mount(&Head {
			db: db.clone(),
			registry: registry.clone(),
			summaries: SummaryThreads::Caller,
		})?;
		let router = services.router();
		// A page may watch the service while it is on, as the engine admits it
		events.watches().admit(services.admission());

		Ok(Self {
			_dir: dir,
			db,
			registry,
			events,
			services,
			jobs,
			router,
			downloads,
			qbittorrent: qmock::start(qbittorrent).await?,
			transmission: tmock::start(TransmissionState::example(USER, PASSWORD)).await?,
			connector: Connector::new()?,
		})
	}

	fn qbittorrent_client(&self) -> Result<QBittorrent, Box<dyn std::error::Error>> {
		let settings = QBittorrent::settings(&self.qbittorrent.url(), Secret::new(KEY))?;

		// Fresh at every look, so a change in the mock shows at the next one
		Ok(QBittorrent::new(
			&self.connector,
			"torrents",
			settings,
			qbittorrent::Options {
				transfers_ttl: Duration::ZERO,
				..qbittorrent::Options::default()
			},
		))
	}

	fn transmission_client(&self, url: &str) -> Result<Transmission, Box<dyn std::error::Error>> {
		let settings = Transmission::settings(url, Some((USER, Secret::new(PASSWORD))))?;

		Ok(Transmission::new(
			&self.connector,
			"daemon",
			settings,
			transmission::Options {
				transfers_ttl: Duration::ZERO,
				port_test_ttl: None,
				..transmission::Options::default()
			},
		))
	}

	/// Only the qBittorrent.
	fn with_qbittorrent(&self) -> Result<(), Box<dyn std::error::Error>> {
		self.services.apply(
			&Apps::new().with("torrents", Arc::new(self.qbittorrent_client()?)),
			&BTreeSet::new(),
		);
		Ok(())
	}

	/// Both clients, the Transmission at `url`.
	fn with_both_at(&self, url: &str) -> Result<(), Box<dyn std::error::Error>> {
		self.services.apply(
			&Apps::new()
				.with("torrents", Arc::new(self.qbittorrent_client()?))
				.with("daemon", Arc::new(self.transmission_client(url)?)),
			&BTreeSet::new(),
		);
		Ok(())
	}

	fn with_both(&self) -> Result<(), Box<dyn std::error::Error>> {
		self.with_both_at(&self.transmission.url())
	}

	/// A qBittorrent whose every cache is cold at every read: each read sends all it can.
	fn cold_qbittorrent(&self) -> Result<QBittorrent, Box<dyn std::error::Error>> {
		Ok(QBittorrent::new(
			&self.connector,
			"torrents",
			QBittorrent::settings(&self.qbittorrent.url(), Secret::new(KEY))?,
			qbittorrent::Options {
				transfers_ttl: Duration::ZERO,
				client_ttl: Duration::ZERO,
			},
		))
	}

	/// A Transmission `name` at `url` whose every cache is cold at every read.
	fn cold_transmission(
		&self,
		name: &str,
		url: &str,
	) -> Result<Transmission, Box<dyn std::error::Error>> {
		Ok(Transmission::new(
			&self.connector,
			name,
			Transmission::settings(url, Some((USER, Secret::new(PASSWORD))))?,
			transmission::Options {
				transfers_ttl: Duration::ZERO,
				client_ttl: Duration::ZERO,
				port_test_ttl: None,
			},
		))
	}

	/// The id of the daemon's first transfer.
	fn daemon_transfer(&self) -> Result<String, Box<dyn std::error::Error>> {
		Ok(self
			.transmission
			.state()
			.torrents
			.first()
			.map(|torrent| torrent.hash_string.clone())
			.ok_or("no transfer")?)
	}

	fn progress(
		&self,
	) -> Result<tokio::sync::watch::Receiver<Progress>, Box<dyn std::error::Error>> {
		Ok(self
			.downloads
			.poller()
			.ok_or("the service was not mounted")?
			.progress())
	}

	/// What a page that names `topics` in its stream counts as, for as long as it is held.
	fn watch(&self, topics: &[&str]) -> Vec<Watch> {
		let topics: Vec<String> = topics.iter().map(|topic| (*topic).to_owned()).collect();

		self.events.watches().hold(&topics)
	}

	/// The requests both clients got.
	fn asked(&self) -> (usize, usize) {
		(
			self.qbittorrent.requests().len(),
			self.transmission.requests().len(),
		)
	}

	/// The page of the transfer `id` of the client `app`.
	async fn transfer(
		&self,
		app: &str,
		id: &str,
	) -> Result<(u16, Value), Box<dyn std::error::Error>> {
		self.get(&format!("/api/v1/downloads/transfers/{app}/{id}"))
			.await
	}

	async fn get(&self, path: &str) -> Result<(u16, Value), Box<dyn std::error::Error>> {
		let response = self
			.router
			.clone()
			.oneshot(Request::get(path).body(Body::empty())?)
			.await?;
		let status = response.status().as_u16();
		let body = to_bytes(response.into_body(), 1 << 22).await?;

		Ok((status, serde_json::from_slice(&body)?))
	}

	/// Nothing either client got could have changed it.
	fn assert_no_write(&self) {
		assert_eq!(self.qbittorrent.writes(), Vec::new());
		assert_eq!(self.transmission.writes(), Vec::new());

		let methods: BTreeSet<String> = self
			.transmission
			.calls()
			.into_iter()
			.map(|(method, _)| method)
			.collect();

		for method in &methods {
			assert!(
				matches!(
					method.as_str(),
					"session-get"
						| "session_get"
						| "torrent-get"
						| "torrent_get"
						| "session-stats"
						| "session_stats"
						| "free-space"
						| "free_space"
				),
				"a call that is not a read: {method}"
			);
		}
	}
}

/// Lets a span of the budget pass, so what the clients were charged so far is forgotten: each
/// page drawn after is drawn as the first in a while.
async fn forget_charges() {
	tokio::time::pause();
	tokio::time::advance(QUICK * SPAN_TICKS).await;
	tokio::time::resume();
}

/// The count of each state in `answer`'s `counts`.
fn counted(answer: &Value) -> BTreeMap<String, u64> {
	answer["counts"]
		.as_array()
		.into_iter()
		.flatten()
		.filter_map(|one| Some((one["state"].as_str()?.to_owned(), one["count"].as_u64()?)))
		.collect()
}

#[tokio::test]
async fn it_is_off_without_a_download_client() -> TestResult {
	let rig = Rig::start("off").await?;
	rig.services.apply(&Apps::new(), &BTreeSet::new());

	let (status, body) = rig.get("/api/v1/downloads/status").await?;
	let (list, _) = rig.get("/api/v1/downloads/transfers").await?;

	assert_eq!(status, 404);
	assert_eq!(list, 404);
	assert_eq!(body["error"], "service_off");
	assert_eq!(
		body["off"]["missing"],
		json!([["qbittorrent", "transmission"]])
	);
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn the_heartbeat_shows_in_the_status_and_the_metric() -> TestResult {
	let rig = Rig::start("beat").await?;
	rig.with_qbittorrent()?;

	for job in &rig.jobs {
		job.run_now(JobContext::detached()).await?;
	}
	let (status, body) = rig.get("/api/v1/downloads/status").await?;

	assert_eq!(status, 200);
	assert_eq!(body["beats"], 1);
	assert_eq!(
		body["clients"],
		json!([{ "kind": "qbittorrent", "name": "torrents" }])
	);
	assert!(
		rig.registry
			.render()
			.contains("octarr_downloads_heartbeats_total 1\n")
	);
	// The heartbeat asks no client anything
	assert_eq!(rig.asked(), (0, 0));
	rig.db.close().await?;
	Ok(())
}

/// The summary Home shows of the service.
async fn summary(rig: &Rig) -> Result<Summary, Box<dyn std::error::Error>> {
	let summaries = rig
		.services
		.summaries(tokio::time::Instant::now() + Duration::from_secs(10))
		.await;

	match summaries.into_iter().next().map(|one| one.outcome) {
		Some(SummaryOutcome::On { summary }) => Ok(summary),
		other => Err(format!("{other:?}").into()),
	}
}

#[tokio::test]
async fn home_asks_no_client_and_says_so_until_a_page_has() -> TestResult {
	let rig = Rig::start("summary").await?;
	rig.with_qbittorrent()?;

	// Home is drawn again and again before any Downloads page: nobody is asked anything
	let mut unasked = Vec::new();
	for _ in 0..3 {
		unasked.push(summary(&rig).await?);
	}
	let after_home = rig.asked();
	// A page is drawn: the client is asked for it, and Home sums up what it said
	let (status, _) = rig.get("/api/v1/downloads/transfers").await?;
	let after_page = rig.asked();
	let counted = summary(&rig).await?;

	assert_eq!(after_home, (0, 0));
	assert!(unasked.iter().all(|summary| {
		summary.status == SummaryStatus::Ok
			&& summary.headline.starts_with("Not asked yet")
			&& summary.facts.is_empty()
	}));
	assert_eq!(status, 200);
	// The example has a transfer in every state, some of them in trouble
	assert_eq!(counted.status, SummaryStatus::Attention);
	assert!(
		counted.headline.ends_with(" of 18 transfers need a look"),
		"{}",
		counted.headline
	);
	assert!(
		counted
			.facts
			.iter()
			.any(|fact| fact.label == "Clients answering" && fact.count == 1)
	);
	// Summing up asked nothing more
	assert_eq!(rig.asked(), after_page);
	rig.assert_no_write();
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn the_clients_hear_nothing_until_a_page_watches_and_nothing_after_it_closes() -> TestResult {
	let rig = Rig::start("watched").await?;
	rig.with_both()?;
	let mut progress = rig.progress()?;

	// Nobody watches: a minute goes by, and neither client is asked anything
	a_minute_passes().await;
	let unwatched = rig.asked();
	let looks_unwatched = progress.borrow().looks;

	// A page opens its stream as `?watch=downloads`: the clients are asked at once, and again
	// while it stays open
	let watch = rig.watch(&["downloads"]);
	bounded(progress.wait_for(|progress| progress.looks >= 3)).await??;
	let watched = rig.asked();

	// The page closes: the loop stops before its next look, and a minute later nobody has
	// asked anything more
	drop(watch);
	bounded(progress.wait_for(|progress| progress.idle)).await??;
	let closed = rig.asked();
	let looks_closed = progress.borrow().looks;
	a_minute_passes().await;

	assert_eq!(unwatched, (0, 0));
	assert_eq!(looks_unwatched, 0);
	assert!(watched.0 > 0 && watched.1 > 0, "{watched:?}");
	assert_eq!(rig.asked(), closed);
	assert_eq!(progress.borrow().looks, looks_closed);
	assert!(
		rig.registry
			.render()
			.contains("octarr_downloads_polls_total{why=\"watched\"}")
	);
	rig.assert_no_write();
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn both_clients_make_one_list_with_the_counts_per_state_and_no_write() -> TestResult {
	let rig = Rig::start("merged").await?;
	rig.with_both()?;
	let deadline = Instant::now() + Duration::from_secs(10);
	let mut expected: BTreeMap<String, u64> = BTreeMap::new();
	let mut each = Vec::new();

	// What each client lists through the trait, counted by state
	for client in [
		Arc::new(rig.qbittorrent_client()?) as Arc<dyn DownloadClient>,
		Arc::new(rig.transmission_client(&rig.transmission.url())?),
	] {
		let transfers = client.list(deadline).await?;
		each.push(transfers.len());

		for transfer in transfers {
			*expected
				.entry(DownloadState::from(transfer.state).as_str().to_owned())
				.or_default() += 1;
		}
	}
	rig.qbittorrent.forget_requests();
	rig.transmission.forget_requests();

	let (status, answer) = rig.get("/api/v1/downloads/transfers?per=200").await?;

	let rows = answer["transfers"].as_array().cloned().unwrap_or_default();
	let from = |client: &str| rows.iter().filter(|row| row["client"] == client).count();
	assert_eq!(status, 200);
	assert_eq!(each, [18, 16]);
	assert_eq!(answer["total"], 34);
	assert_eq!(answer["matched"], 34);
	assert_eq!((from("torrents"), from("daemon")), (18, 16));
	assert_eq!(counted(&answer), expected);
	assert_eq!(answer["clients"][0]["name"], "daemon");
	assert_eq!(answer["clients"][0]["kind"], "transmission");
	assert_eq!(answer["clients"][0]["health"], "ok");
	assert_eq!(answer["clients"][0]["transfers"], 16);
	assert_eq!(answer["clients"][1]["name"], "torrents");
	assert_eq!(answer["clients"][1]["kind"], "qbittorrent");
	assert_eq!(answer["clients"][1]["health"], "ok");
	assert_eq!(answer["clients"][1]["version"], "v5.2.4");
	assert_eq!(answer["clients"][1]["listenPort"], 51413);
	assert_eq!(answer["clients"][1]["boundInterface"], "tun0");
	// What a client can do is read after what the page shows, once there is room
	forget_charges().await;
	let mut progress = rig.progress()?;
	let _ = rig.get("/api/v1/downloads/transfers").await?;
	settle(&mut progress).await?;
	let (_, again) = rig.get("/api/v1/downloads/transfers?per=200").await?;
	// Transmission says what it can do in one request; qBittorrent would take more than it may be
	// asked in a minute, so it is not asked
	assert_eq!(again["clients"][0]["capabilities"]["categories"], true);
	assert_eq!(again["clients"][1]["capabilities"], Value::Null);
	assert_eq!(
		rig.qbittorrent
			.requests_to("/api/v2/torrents/topPrio")
			.len(),
		0
	);
	rig.assert_no_write();
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn the_list_filters_and_sorts_across_both_clients() -> TestResult {
	let rig = Rig::start("filtered").await?;
	rig.with_both()?;

	let (_, seeding) = rig
		.get("/api/v1/downloads/transfers?state=seeding&sort=client&dir=desc")
		.await?;
	let (_, daemon) = rig
		.get("/api/v1/downloads/transfers?client=daemon&per=5&page=2")
		.await?;
	let (_, searched) = rig
		.get("/api/v1/downloads/transfers?q=torrent%2012")
		.await?;

	let clients: Vec<&str> = seeding["transfers"]
		.as_array()
		.into_iter()
		.flatten()
		.filter_map(|row| row["client"].as_str())
		.collect();
	assert!(
		seeding["transfers"]
			.as_array()
			.into_iter()
			.flatten()
			.all(|row| row["state"] == "seeding")
	);
	assert_eq!(clients.first(), Some(&"torrents"));
	assert_eq!(clients.last(), Some(&"daemon"));
	assert_eq!(daemon["matched"], 16);
	assert_eq!(daemon["pages"], 4);
	assert_eq!(daemon["query"]["page"], 2);
	assert_eq!(daemon["transfers"].as_array().map(Vec::len), Some(5));
	// One from each client is called so
	assert_eq!(searched["matched"], 2);
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn a_client_that_fails_is_shown_degraded_and_the_others_still_list() -> TestResult {
	let rig = Rig::start("faults").await?;
	rig.with_both()?;

	rig.transmission.inject("*", Fault::Unauthorized);
	let (status, refused) = rig.get("/api/v1/downloads/transfers").await?;
	rig.transmission.clear_faults();

	assert_eq!(status, 200);
	assert_eq!(refused["total"], 18);
	assert_eq!(refused["clients"][0]["health"], "degraded");
	assert_eq!(refused["clients"][0]["transfers"], Value::Null);
	assert!(
		refused["clients"][0]["problem"]
			.as_str()
			.is_some_and(|problem| problem.contains("credential")),
		"{}",
		refused["clients"][0]
	);
	assert_eq!(refused["clients"][1]["health"], "ok");
	rig.db.close().await?;

	let rig = Rig::start("faults-5xx").await?;
	rig.with_both()?;
	rig.transmission.inject("*", Fault::ServerError(503));
	let (_, failing) = rig.get("/api/v1/downloads/transfers").await?;

	assert_eq!(failing["total"], 18);
	assert_eq!(failing["clients"][0]["health"], "degraded");
	assert_eq!(failing["clients"][1]["health"], "ok");
	rig.db.close().await?;

	// A port nothing listens on
	let rig = Rig::start("faults-gone").await?;
	let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
	let url = format!("http://{}", closed.local_addr()?);
	drop(closed);
	rig.with_both_at(&url)?;
	let (_, gone) = rig.get("/api/v1/downloads/transfers").await?;

	assert_eq!(gone["total"], 18);
	assert_eq!(gone["clients"][0]["health"], "unreachable");
	assert_eq!(gone["clients"][1]["health"], "ok");
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn a_client_that_does_not_answer_in_time_is_unreachable() -> TestResult {
	let rig = Rig::start("timeout").await?;
	rig.with_both()?;
	rig.transmission.inject("*", Fault::Timeout);

	let poller = rig.downloads.poller().ok_or("not mounted")?;
	let started = Instant::now();

	let (status, answer) = rig.get("/api/v1/downloads/transfers").await?;

	// The page waits for the deadline, and no longer
	assert!(started.elapsed() < POLL_DEADLINE + Duration::from_secs(2));
	assert_eq!(status, 200);
	assert_eq!(answer["total"], 18);
	assert_eq!(answer["clients"][0]["health"], "unreachable");
	// One ask of each client
	assert_eq!(poller.progress().borrow().looks, 2);
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn one_transfer_shows_its_files_trackers_and_client() -> TestResult {
	let rig = Rig::start("detail").await?;
	rig.with_both()?;
	let (_, list) = rig
		.get("/api/v1/downloads/transfers?client=daemon&per=1")
		.await?;
	let id = list["transfers"][0]["id"]
		.as_str()
		.unwrap_or_default()
		.to_owned();
	let (_, torrents) = rig
		.get("/api/v1/downloads/transfers?client=torrents&per=1")
		.await?;
	let other = torrents["transfers"][0]["id"]
		.as_str()
		.unwrap_or_default()
		.to_owned();
	forget_charges().await;

	let (status, detail) = rig
		.get(&format!("/api/v1/downloads/transfers/daemon/{id}"))
		.await?;
	forget_charges().await;
	let (other_status, other_detail) = rig
		.get(&format!("/api/v1/downloads/transfers/torrents/{other}"))
		.await?;
	let (unknown_client, _) = rig
		.get(&format!("/api/v1/downloads/transfers/nobody/{id}"))
		.await?;
	forget_charges().await;
	let (unknown_id, missing) = rig
		.get("/api/v1/downloads/transfers/torrents/0000000000000000000000000000000000000000")
		.await?;
	// Ids neither client can have: a transfer they do not have, not a client that failed
	forget_charges().await;
	let (malformed, not_a_hash) = rig
		.get("/api/v1/downloads/transfers/torrents/not-a-hash")
		.await?;
	forget_charges().await;
	let (malformed_other, _) = rig
		.get("/api/v1/downloads/transfers/daemon/%2F..%2Fx%25")
		.await?;

	assert_eq!(status, 200);
	assert_eq!(detail["transfer"]["id"], id.as_str());
	assert_eq!(detail["transfer"]["clientKind"], "transmission");
	assert!(detail["files"].is_array());
	assert!(detail["trackers"].is_array());
	assert_eq!(detail["client"]["name"], "daemon");
	assert_eq!(other_status, 200);
	assert_eq!(other_detail["transfer"]["clientKind"], "qbittorrent");
	assert_eq!(unknown_client, 404);
	assert_eq!(unknown_id, 404);
	assert_eq!(missing["error"], "gone");
	assert_eq!((malformed, malformed_other), (404, 404));
	assert_eq!(not_a_hash["error"], "gone");
	// The page watches the transfer's own topic
	assert_eq!(detail["topic"], transfer_topic("daemon", &id));
	rig.assert_no_write();
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn a_watched_page_hears_when_a_transfer_changes() -> TestResult {
	let rig = Rig::start("changes").await?;
	rig.with_both()?;
	let mut progress = rig.progress()?;
	let watch = rig.watch(&["downloads"]);
	bounded(progress.wait_for(|progress| progress.looks >= 1)).await??;
	// What the first look told is not what this test waits for
	bounded(progress.wait_for(|progress| progress.looks >= 2)).await??;
	let mut subscription = rig.events.subscribe();

	if let Some(torrent) = rig.qbittorrent.state().torrent(&qmock::hash(1)) {
		torrent.name = "Example Torrent Renamed".to_owned();
	}
	let change = bounded(async {
		loop {
			match subscription.next().await {
				Ok(change) if change.topics.iter().any(|topic| topic == poll::TRANSFERS) => {
					return Ok(change);
				}
				Ok(_) => {}
				Err(error) => return Err(error),
			}
		}
	})
	.await??;
	let (_, answer) = rig.get("/api/v1/downloads/transfers?q=renamed").await?;
	drop(watch);

	assert!(change.topics.contains(&poll::TRANSFERS.to_owned()));
	assert_eq!(answer["matched"], 1);
	rig.db.close().await?;
	Ok(())
}

/// Keeps tokio's paused clock from moving by itself while a request is on the wire. With a
/// blocking task in flight the runtime waits for the mock instead of skipping ahead to the next
/// timer, which would time the request out; time moves only as the test advances it.
struct Still {
	_release: std::sync::mpsc::Sender<()>,
}

impl Still {
	fn hold() -> Self {
		let (release, held) = std::sync::mpsc::channel::<()>();
		tokio::task::spawn_blocking(move || {
			let _ = held.recv();
		});

		Self { _release: release }
	}
}

/// Lets every task that woke run to its next wait, then waits for every ask in flight to end.
async fn settle(
	progress: &mut tokio::sync::watch::Receiver<Progress>,
) -> Result<(), Box<dyn std::error::Error>> {
	for _ in 0..50 {
		tokio::task::yield_now().await;
	}

	progress.wait_for(|progress| progress.asking == 0).await?;

	for _ in 0..50 {
		tokio::task::yield_now().await;
	}

	Ok(())
}

/// The most requests any span of a minute holds among `requests`, by when each came.
fn busiest_minute(requests: &[octarr_mocks::Recorded]) -> usize {
	requests
		.iter()
		.map(|first| {
			requests
				.iter()
				.filter(|other| other.at >= first.at && other.at.duration_since(first.at) <= SPAN)
				.count()
		})
		.max()
		.unwrap_or_default()
}

/// A minute: the span of the budget.
const SPAN: Duration = Duration::from_mins(1);

#[tokio::test(start_paused = true)]
async fn each_client_gets_at_most_six_requests_a_minute_with_the_list_and_transfers_watched()
-> TestResult {
	let _still = Still::hold();
	let rig = Rig::start_with(
		"budget",
		Downloads::default(),
		QBittorrentState::example(KEY),
	)
	.await?;
	// And a Transmission from before JSON-RPC, whose every call goes out once in the new form
	// and once more in the old
	let legacy = tmock::start(TransmissionState::example(USER, PASSWORD).before_json_rpc()).await?;
	rig.services.apply(
		&Apps::new()
			.with("torrents", Arc::new(rig.cold_qbittorrent()?))
			.with(
				"daemon",
				Arc::new(rig.cold_transmission("daemon", &rig.transmission.url())?),
			)
			.with(
				"legacy",
				Arc::new(rig.cold_transmission("legacy", &legacy.url())?),
			),
		&BTreeSet::new(),
	);
	let mut progress = rig.progress()?;
	let torrents_id = qmock::hash(1);
	let daemon_id = rig.daemon_transfer()?;

	// A page of each client's transfer, and the list, drawn and left open
	let (torrents_status, _) = rig.transfer("torrents", &torrents_id).await?;
	let (daemon_status, _) = rig.transfer("daemon", &daemon_id).await?;
	let (list_status, _) = rig.get("/api/v1/downloads/transfers").await?;
	let torrents_topic = transfer_topic("torrents", &torrents_id);
	let daemon_topic = transfer_topic("daemon", &daemon_id);
	let _pages = (
		rig.watch(&["downloads"]),
		rig.watch(&["downloads", &torrents_topic]),
		rig.watch(&["downloads", &daemon_topic]),
	);
	settle(&mut progress).await?;
	let files_before = rig.qbittorrent.requests_to("/api/v2/torrents/files").len();
	let mut last_minute = rig.asked();
	let mut restarted = None;

	// Fifteen minutes, a second at a time: past the time a watched client is probed again. In
	// the seventh the daemon restarts and names a new session id, which costs a 409 and a retry
	for second in 0..(15 * 60) {
		if second == 7 * 60 {
			"ExampleSessionId0000000000000000000000000000002"
				.clone_into(&mut rig.transmission.state().session_id);
			restarted = Some(tokio::time::Instant::now());
		}
		if second == 14 * 60 {
			last_minute = rig.asked();
		}
		tokio::time::advance(Duration::from_secs(1)).await;
		settle(&mut progress).await?;
	}

	let busiest = [
		busiest_minute(&rig.qbittorrent.requests()),
		busiest_minute(&rig.transmission.requests()),
		busiest_minute(&legacy.requests()),
	];
	let asked = rig.asked();
	let restarted = restarted.ok_or("the daemon never restarted")?;
	let renewed = rig
		.transmission
		.requests()
		.iter()
		.filter(|request| request.at >= restarted)
		.count();
	let old_calls = legacy
		.calls()
		.iter()
		.filter(|(method, _)| method == "session-get")
		.count();

	assert_eq!(
		(torrents_status, daemon_status, list_status),
		(200, 200, 200)
	);
	// Every request each client got, from the first page drawn on, the retries and the calls in
	// the old form included
	assert!(
		busiest.iter().all(|most| *most <= BUDGET),
		"the most requests in a minute: {busiest:?}"
	);
	assert!(renewed > 0);
	assert!(
		old_calls > 0,
		"the old daemon was never asked in its own form"
	);
	// Both clients were probed once the pages' first reads left room, and again once that was
	// due, within the same budget
	let probes = progress.borrow().probes;
	assert!(probes >= 4, "{probes}");
	// What qBittorrent can do is never asked: it would take more than a minute's requests
	assert_eq!(
		rig.qbittorrent
			.requests_to("/api/v2/torrents/topPrio")
			.len(),
		0
	);
	// And the pages are still kept fresh: both clients are asked in the last minute, and the
	// transfer's details again
	assert!(
		asked.0 > last_minute.0 && asked.1 > last_minute.1,
		"{asked:?} {last_minute:?}"
	);
	assert_ne!(legacy.requests().len(), 0);
	assert!(rig.qbittorrent.requests_to("/api/v2/torrents/files").len() > files_before);
	rig.assert_no_write();
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn a_request_that_went_out_stays_charged_when_the_breaker_stops_its_retry() -> TestResult {
	let rig = Rig::start("charged").await?;
	// A daemon whose breaker opens at its first failure
	let mut settings =
		Transmission::settings(&rig.transmission.url(), Some((USER, Secret::new(PASSWORD))))?;
	settings.breaker.failures_to_open = 1;
	rig.services.apply(
		&Apps::new().with(
			"daemon",
			Arc::new(Transmission::new(
				&rig.connector,
				"daemon",
				settings,
				transmission::Options::default(),
			)),
		),
		&BTreeSet::new(),
	);
	// The first two reads go out together without a session: one meets a server error that
	// opens the breaker, the other is answered 409, and the breaker stops its retry
	rig.transmission
		.inject_times("/transmission/rpc", Fault::ServerError(500), 1);
	let id = rig.daemon_transfer()?;

	let (status, _) = rig
		.get(&format!("/api/v1/downloads/transfers/daemon/{id}"))
		.await?;
	let sent = rig.transmission.requests().len();
	let charged = rig
		.downloads
		.poller()
		.ok_or("the service was not mounted")?
		.spent("daemon");

	assert_ne!(status, 200);
	assert_eq!(sent, 2, "{:?}", rig.transmission.requests());
	// Each request that went out is in the client's minute, the one before the 409 too
	assert_eq!(charged, sent);
	rig.db.close().await?;
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_load_on_its_way_when_the_last_page_closes_sends_nothing_after() -> TestResult {
	let _still = Still::hold();
	let rig = Rig::start_with(
		"closed",
		Downloads::default(),
		QBittorrentState::example(KEY),
	)
	.await?;
	rig.services.apply(
		&Apps::new().with(
			"daemon",
			Arc::new(rig.cold_transmission("daemon", &rig.transmission.url())?),
		),
		&BTreeSet::new(),
	);
	let mut progress = rig.progress()?;
	let page = rig.watch(&["downloads"]);
	settle(&mut progress).await?;

	// Then the daemon answers slowly, so the session it is asked for is still on its way when the
	// page closes; the rest of its state would follow it
	rig.transmission.inject(
		"/transmission/rpc",
		Fault::SlowBody(Duration::from_millis(100)),
	);
	let asked = |method: &str| {
		rig.transmission
			.calls()
			.iter()
			.filter(|(called, _)| called == method)
			.count()
	};
	for _ in 0..(3 * 60 * 10) {
		if asked("session_get") > 0 {
			break;
		}
		tokio::time::advance(Duration::from_millis(100)).await;
		tokio::task::yield_now().await;
	}
	drop(page);
	settle(&mut progress).await?;
	let sent = rig.transmission.requests().len();
	rig.transmission.clear_faults();
	for _ in 0..1200 {
		tokio::time::advance(Duration::from_millis(100)).await;
		for _ in 0..20 {
			tokio::task::yield_now().await;
		}
	}
	let rest = (asked("session_stats"), asked("free_space"));

	assert_eq!(asked("session_get"), 1);
	assert_eq!(rig.transmission.requests().len(), sent);
	assert_eq!(rest, (0, 0));
	rig.assert_no_write();
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn a_private_tracker_s_key_reaches_no_answer() -> TestResult {
	const PASSKEY: &str = "5f0c3a9e2b7d4c1a8e6f0b3d9a2c7e41";
	// Plain letters, and short: no word of a message looks like a key, so only the tracker's
	// own address gives it away
	const PLAIN: &str = "mySecretPasskeyXYZ";
	const SHORT: &str = "k7q";
	const TINY: &str = "xy";
	let mut state = QBittorrentState::example(KEY);
	if let Some(torrent) = state.torrent(&qmock::hash(1)) {
		torrent.trackers = vec![qmock::Tracker {
			url: format!(
				"https://tracker.example:8443/{PASSKEY}/announce?passkey={PASSKEY}&uid={PLAIN}&pin={SHORT}&t={TINY}&c=%7A"
			),
			status: 4,
			tier: 0,
			msg: format!(
				"Unregistered torrent (https://tracker.example/announce.php?passkey={PASSKEY}) for {PLAIN} {SHORT}, {TINY}, code z, keys yxy"
			),
			num_seeds: 0,
			num_leeches: 0,
		}];
	}
	let rig = Rig::start_with("secrets", Downloads::polling_every(QUICK), state).await?;
	rig.with_qbittorrent()?;

	let (status, detail) = rig
		.get(&format!(
			"/api/v1/downloads/transfers/torrents/{}",
			qmock::hash(1)
		))
		.await?;
	let (_, list) = rig.get("/api/v1/downloads/transfers?per=200").await?;

	let own = detail["trackers"]
		.as_array()
		.into_iter()
		.flatten()
		.find(|tracker| tracker["tier"] == 0)
		.cloned()
		.unwrap_or_default();
	assert_eq!(status, 200);
	// The two short ones only where they stand alone: the message below shows the rest kept
	for secret in [PASSKEY, PLAIN, SHORT] {
		assert!(!detail.to_string().contains(secret), "{detail}");
		assert!(!list.to_string().contains(secret));
	}
	assert_eq!(own["url"], "https://tracker.example:8443");
	assert_eq!(
		own["message"],
		"Unregistered torrent (https://tracker.example) for [hidden] [hidden], [hidden], code [hidden], keys yxy"
	);
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn the_engine_stopping_ends_the_loop_and_what_it_was_asking_at_once() -> TestResult {
	let rig = Rig::start("stopping").await?;
	rig.with_qbittorrent()?;
	rig.qbittorrent.inject("*", Fault::Timeout);
	let mut progress = rig.progress()?;
	let _page = rig.watch(&["downloads"]);
	bounded(progress.wait_for(|progress| progress.asking == 1)).await??;

	let started = Instant::now();
	rig.events.close();
	bounded(progress.wait_for(|progress| progress.stopped && progress.asking == 0)).await??;

	// Well before the ask's own deadline
	assert!(started.elapsed() < Duration::from_secs(2));
	assert_eq!(progress.borrow().looks, 0);
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn the_last_page_closing_stops_what_is_being_asked_at_once() -> TestResult {
	let rig = Rig::start("closing").await?;
	rig.with_qbittorrent()?;
	rig.qbittorrent.inject("*", Fault::Timeout);
	let mut progress = rig.progress()?;
	let page = rig.watch(&["downloads"]);
	bounded(progress.wait_for(|progress| progress.asking == 1)).await??;

	let started = Instant::now();
	drop(page);
	bounded(progress.wait_for(|progress| progress.idle && progress.asking == 0)).await??;

	assert!(started.elapsed() < Duration::from_secs(2));
	assert!(!progress.borrow().stopped);
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn a_client_a_reload_replaced_is_not_asked_again_and_its_late_answer_is_dropped() -> TestResult
{
	let rig = Rig::start("reload").await?;
	let mut replacement = QBittorrentState::new(KEY);
	replacement.add(qmock::Torrent::new(
		&qmock::hash(99),
		"Replacement",
		"uploading",
	));
	let other = qmock::start(replacement).await?;
	rig.with_qbittorrent()?;
	rig.qbittorrent.inject("*", Fault::Timeout);
	let mut progress = rig.progress()?;
	let _page = rig.watch(&["downloads"]);
	bounded(progress.wait_for(|progress| progress.asking == 1)).await??;

	// The reload points the same name at another address
	rig.services.apply(
		&Apps::new().with(
			"torrents",
			Arc::new(QBittorrent::new(
				&rig.connector,
				"torrents",
				QBittorrent::settings(&other.url(), Secret::new(KEY))?,
				qbittorrent::Options::default(),
			)),
		),
		&BTreeSet::new(),
	);
	let started = Instant::now();
	bounded(progress.wait_for(|progress| progress.asking == 0)).await??;
	let stopped_in = started.elapsed();
	let asked_before = rig.qbittorrent.requests().len();
	// The old address answers again, should anything still ask it
	rig.qbittorrent.clear_faults();
	bounded(progress.wait_for(|progress| progress.looks >= 3)).await??;
	let (_, answer) = rig.get("/api/v1/downloads/transfers").await?;

	assert!(stopped_in < Duration::from_secs(2), "{stopped_in:?}");
	assert_eq!(rig.qbittorrent.requests().len(), asked_before);
	assert_ne!(other.requests().len(), 0);
	assert_eq!(answer["total"], 1);
	assert_eq!(answer["transfers"][0]["name"], "Replacement");
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn a_client_that_hangs_delays_and_wipes_out_no_other_client() -> TestResult {
	let rig = Rig::start("hanging").await?;
	rig.with_both()?;
	let (_, first) = rig.get("/api/v1/downloads/transfers").await?;
	rig.transmission.inject("*", Fault::Timeout);
	// Past a tick, so both lists are due again
	tokio::time::pause();
	tokio::time::advance(QUICK * 2).await;
	tokio::time::resume();

	let started = Instant::now();
	let (status, again) = rig.get("/api/v1/downloads/transfers?per=200").await?;
	let took = started.elapsed();
	let home = summary(&rig).await?;

	let rows = again["transfers"].as_array().cloned().unwrap_or_default();
	let from = |client: &str| rows.iter().filter(|row| row["client"] == client).count();
	assert_eq!(first["total"], 34);
	assert_eq!(status, 200);
	// The page does not wait for the client that hangs, and shows what it said last
	assert!(took < Duration::from_secs(2), "{took:?}");
	assert_eq!((from("torrents"), from("daemon")), (18, 16));
	assert!(
		home.facts
			.iter()
			.any(|fact| fact.label == "Clients answering" && fact.count == 2)
	);
	rig.db.close().await?;
	Ok(())
}

/// The next change on `subscription` that names `topic`.
async fn heard(
	subscription: &mut octarr_core::events::Subscription,
	topic: &str,
) -> Result<octarr_core::events::Change, Box<dyn std::error::Error>> {
	loop {
		let change = subscription.next().await?;

		if change.topics.iter().any(|one| one == topic) {
			return Ok(change);
		}
	}
}

#[tokio::test]
async fn a_watched_transfer_s_page_hears_of_its_details_and_of_its_end() -> TestResult {
	let rig = Rig::start("detail-live").await?;
	rig.with_qbittorrent()?;
	let id = qmock::hash(1);
	let path = format!("/api/v1/downloads/transfers/torrents/{id}");
	let (_, drawn) = rig.get(&path).await?;
	let topic = drawn["topic"].as_str().unwrap_or_default().to_owned();
	let mut progress = rig.progress()?;
	let _page = rig.watch(&["downloads", &topic]);
	bounded(progress.wait_for(|progress| progress.looks >= 3)).await??;
	let mut subscription = rig.events.subscribe();

	// A tracker's message changes; the transfer's row does not
	if let Some(tracker) = rig
		.qbittorrent
		.state()
		.torrent(&id)
		.and_then(|torrent| torrent.trackers.first_mut())
	{
		tracker.msg = "A new message".to_owned();
	}
	bounded(heard(&mut subscription, &topic)).await??;
	let (_, told) = rig.get(&path).await?;

	// The transfer goes
	rig.qbittorrent
		.state()
		.torrents
		.retain(|torrent| torrent.hash != id);
	bounded(heard(&mut subscription, &topic)).await??;
	let (gone_status, gone) = rig.get(&path).await?;

	assert!(told.to_string().contains("A new message"));
	assert_eq!(gone_status, 404);
	assert_eq!(gone["error"], "gone");
	rig.assert_no_write();
	rig.db.close().await?;
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_transfer_s_page_drawn_while_its_client_was_asked_enough_fills_in_once_it_may_be_asked()
-> TestResult {
	let _still = Still::hold();
	let rig = Rig::start_with("busy", Downloads::default(), QBittorrentState::example(KEY)).await?;
	rig.with_qbittorrent()?;
	let mut progress = rig.progress()?;
	let id = qmock::hash(1);
	let path = format!("/api/v1/downloads/transfers/torrents/{id}");
	let topic = transfer_topic("torrents", &id);

	// The list, then at once a transfer: more than the client may be asked in a minute
	let (list_status, _) = rig.get("/api/v1/downloads/transfers").await?;
	let (busy_status, busy) = rig.get(&path).await?;
	// An id the list just did not have is answered without asking, however busy the client is
	let asked = rig.asked();
	let (malformed, _) = rig
		.get("/api/v1/downloads/transfers/torrents/not-a-hash")
		.await?;
	let asked_for_malformed = rig.asked();
	let _page = rig.watch(&["downloads", &topic]);
	let mut subscription = rig.events.subscribe();
	settle(&mut progress).await?;

	// The page waits; the loop asks for the transfer as soon as the client may be asked again,
	// and tells the page
	let mut waited = 0;
	let mut told = false;
	while !told && waited < 120 {
		tokio::time::advance(Duration::from_secs(1)).await;
		settle(&mut progress).await?;
		waited += 1;

		while let Ok(change) = subscription.changes.try_recv() {
			told |= change.topics.contains(&topic);
		}
	}
	let (filled_status, filled) = rig.get(&path).await?;

	assert_eq!((list_status, busy_status), (200, 503));
	assert_eq!(busy["error"], "busy");
	assert_eq!(malformed, 404);
	assert_eq!(asked_for_malformed, asked);
	assert!(told, "the page was never told");
	// A minute after the first charge, at the next tick
	assert!(waited <= 71, "{waited} s");
	assert_eq!(filled_status, 200);
	assert_eq!(filled["transfer"]["id"], id.as_str());
	rig.assert_no_write();
	rig.db.close().await?;
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_malformed_id_is_not_found_however_busy_the_client_and_old_its_list() -> TestResult {
	let _still = Still::hold();
	let rig = Rig::start_with(
		"malformed",
		Downloads::default(),
		QBittorrentState::example(KEY),
	)
	.await?;
	rig.with_qbittorrent()?;
	let mut progress = rig.progress()?;

	// The list and a transfer spend the client's minute, and the list grows old
	let (listed, _) = rig.get("/api/v1/downloads/transfers").await?;
	let (shown, _) = rig
		.get(&format!(
			"/api/v1/downloads/transfers/torrents/{}",
			qmock::hash(1)
		))
		.await?;
	settle(&mut progress).await?;
	tokio::time::advance(TICK * 2).await;
	settle(&mut progress).await?;
	let asked = rig.asked();

	let mut statuses = Vec::new();
	for id in ["not-a-hash", "abc", &"g".repeat(40), &"0".repeat(41)] {
		let (status, answer) = rig
			.get(&format!("/api/v1/downloads/transfers/torrents/{id}"))
			.await?;
		statuses.push((status, answer["error"].clone()));
	}

	assert_eq!((listed, shown), (200, 503));
	assert!(
		statuses
			.iter()
			.all(|(status, error)| *status == 404 && error == "gone"),
		"{statuses:?}"
	);
	// Nothing was asked, and nothing is remembered to be kept fresh
	assert_eq!(rig.asked(), asked);
	rig.db.close().await?;
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn four_clients_that_hang_do_not_keep_a_fifth_from_being_asked() -> TestResult {
	let _still = Still::hold();
	let rig = Rig::start_with(
		"starved",
		Downloads::default(),
		QBittorrentState::example(KEY),
	)
	.await?;
	let mut hanging = Vec::new();
	let mut apps = Apps::new();
	for name in ["a1", "a2", "a3", "a4"] {
		let mock = qmock::start(QBittorrentState::example(KEY)).await?;
		mock.inject("*", Fault::Timeout);
		apps = apps.with(
			name,
			Arc::new(QBittorrent::new(
				&rig.connector,
				name,
				QBittorrent::settings(&mock.url(), Secret::new(KEY))?,
				qbittorrent::Options::default(),
			)),
		);
		hanging.push(mock);
	}
	// Named last, so it is last in every turn that starts at the first client
	rig.services.apply(
		&apps.with("zz", Arc::new(rig.qbittorrent_client()?)),
		&BTreeSet::new(),
	);
	let _page = rig.watch(&["downloads"]);

	// Two turns of the loop
	let mut waited = 0;
	while rig.qbittorrent.requests().is_empty() && waited < 25 {
		tokio::time::advance(Duration::from_secs(1)).await;
		for _ in 0..200 {
			tokio::task::yield_now().await;
		}
		waited += 1;
	}

	assert_ne!(rig.qbittorrent.requests().len(), 0, "never asked");
	assert!(waited <= 20, "{waited} s");
	assert!(hanging.iter().all(|mock| !mock.requests().is_empty()));
	rig.db.close().await?;
	Ok(())
}

/// A service that keeps verdicts on two of the qBittorrent's transfers, as healer would, and
/// shares them through the head while it mounts.
struct Judge {
	superseded: String,
	dead: String,
}

impl VerdictSource for Judge {
	fn transfers<'a>(&'a self, ids: &'a [String]) -> BoxFuture<'a, Vec<TransferVerdict>> {
		Box::pin(async move {
			let mut superseded = TransferVerdict::new(
				&self.superseded,
				VerdictKind::Superseded,
				"Replaced by pack Example.Show.S01.",
			);
			superseded.decision = VerdictLink::new("Decision", "/decisions/?id=action-1");
			let mut dead = TransferVerdict::new(&self.dead, VerdictKind::Dead, "No seeds.");
			dead.strikes = Some(StrikeCount {
				count: 2,
				deadline_at: 1_900_000_000_000,
			});
			dead.incident = VerdictLink::new("Incident", "/healer/queue?incident=7");

			[superseded, dead]
				.into_iter()
				.filter(|verdict| ids.contains(&verdict.id))
				.collect()
		})
	}
}

struct Judging(Arc<std::sync::Mutex<Option<Judge>>>);

impl Service for Judging {
	fn id(&self) -> &'static str {
		"judge"
	}

	fn title(&self) -> &'static str {
		"Judge"
	}

	fn needs(&self) -> Needs {
		Needs::new()
	}

	fn migrations(&self) -> MigrationSet {
		MigrationSet::new("judge", &[])
	}

	fn navigation(&self) -> Vec<NavEntry> {
		Vec::new()
	}

	fn jobs(&self, _context: &Context) -> Result<Vec<Job>, MountError> {
		Ok(Vec::new())
	}

	fn routes(&self, context: &Context) -> Result<Router, MountError> {
		if let Some(judge) = self
			.0
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner)
			.take()
		{
			context.verdicts().provide("judge", judge);
		}

		Ok(Router::new())
	}

	fn summary<'a>(
		&'a self,
		_context: &'a Context,
		_deadline: Instant,
	) -> BoxFuture<'a, Result<Summary, SummaryError>> {
		Box::pin(async { Ok(Summary::new(SummaryStatus::Ok, "Judging")) })
	}
}

#[tokio::test]
async fn the_list_and_a_transfer_carry_the_verdicts_another_service_shares() -> TestResult {
	let plain = Rig::start("verdicts-none").await?;
	plain.with_qbittorrent()?;
	let (_, before) = plain
		.get("/api/v1/downloads/transfers?client=torrents")
		.await?;
	let ids: Vec<String> = before["transfers"]
		.as_array()
		.ok_or("no transfers")?
		.iter()
		.filter_map(|transfer| transfer["id"].as_str().map(str::to_owned))
		.collect();
	let [superseded, dead, ..] = ids.as_slice() else {
		return Err("fewer than two transfers".into());
	};
	plain.db.close().await?;
	let judge = Judge {
		superseded: superseded.clone(),
		dead: dead.clone(),
	};
	let slot = Arc::new(std::sync::Mutex::new(Some(judge)));
	let rig = Rig::start_beside(
		"verdicts",
		Downloads::polling_every(QUICK),
		QBittorrentState::example(KEY),
		|registrar| registrar.register(Judging(Arc::clone(&slot))),
	)
	.await?;
	rig.with_qbittorrent()?;

	let (status, list) = rig
		.get("/api/v1/downloads/transfers?client=torrents")
		.await?;
	forget_charges().await;
	let (_, detail) = rig
		.get(&format!("/api/v1/downloads/transfers/torrents/{dead}"))
		.await?;

	// Without a service that keeps verdicts there are none, and the list is the same
	assert_eq!(before["verdicts"], json!([]));
	assert_eq!(status, 200);
	let verdicts = list["verdicts"].as_array().ok_or("no verdicts")?;
	assert_eq!(verdicts.len(), 2);
	let of = |id: &str| verdicts.iter().find(|verdict| verdict["id"] == id);
	let first = of(superseded).ok_or("no verdict on the superseded transfer")?;
	assert_eq!(first["verdict"], "superseded");
	assert_eq!(first["decision"]["href"], "/decisions/?id=action-1");
	assert_eq!(first["by"], "judge");
	let second = of(dead).ok_or("no verdict on the dead transfer")?;
	assert_eq!(second["strikes"]["count"], 2);
	assert_eq!(second["incident"]["href"], "/healer/queue?incident=7");
	assert_eq!(detail["verdicts"][0]["verdict"], "dead");
	assert_eq!(detail["verdicts"].as_array().map(Vec::len), Some(1));
	rig.assert_no_write();
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn active_downloads_omit_finished_transfers_and_private_fields() -> TestResult {
	let rig = Rig::start("active-downloads").await?;
	rig.with_qbittorrent()?;
	let (code, answer) = rig.get("/api/v1/downloads/active").await?;
	assert_eq!(code, 200);
	let transfers = answer["transfers"].as_array().ok_or("missing transfers")?;
	assert_ne!(transfers.len(), 0);
	for transfer in transfers {
		assert_ne!(transfer["state"], "seeding");
		assert_ne!(transfer["state"], "completed");
		assert!(transfer.get("id").is_none());
		assert!(transfer.get("name").is_none());
		assert!(transfer.get("savePath").is_none());
		assert!(
			transfer["reference"]
				.as_str()
				.is_some_and(|r| !r.is_empty())
		);
	}
	assert!(answer["polledAt"].is_i64());
	rig.assert_no_write();
	rig.db.close().await?;
	Ok(())
}
