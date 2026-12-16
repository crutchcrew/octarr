//! The qBittorrent adapter against the mock qBittorrent.
//!
//! Like the HTTP layer's tests, only the tests about time run on the paused clock.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use octarr_mocks::Fault;
use octarr_mocks::qbittorrent::{self as mock, MockQBittorrent, QBittorrentState, Torrent};

use super::*;
use crate::breaker::BreakerState;
use crate::contract::ContractStatus;
use crate::download::conformance::{self, Fixture, Verdict};
use crate::download::{Connectability, FilePriority, TrackerStatus, TransferState, nzb_target};
use crate::http::{Class, ErrorClass};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The API key of every mock. The redaction test searches for it.
const KEY: &str = "qb1t-key-9e3a7c52f0d148";

/// Every call of the trait that can fail, by name: the reads, then one of each kind of action.
const CALLS: [&str; 8] = [
	"capabilities",
	"list",
	"detail",
	"pause",
	"remove",
	"set_category",
	"add_magnet",
	"add_file",
];

fn far() -> Instant {
	Instant::now() + Duration::from_secs(30)
}

/// Options that keep nothing, so a test sees each change of the mock at once.
const fn no_cache() -> Options {
	Options {
		transfers_ttl: Duration::ZERO,
		client_ttl: Duration::ZERO,
	}
}

fn id(number: u32) -> TransferId {
	TransferId::new(mock::hash(number))
}

fn magnet(number: u32) -> String {
	format!(
		"magnet:?xt=urn:btih:{}&dn=Example+Magnet",
		mock::hash(number)
	)
}

struct Rig {
	mock: MockQBittorrent,
	connector: Connector,
	permit: WritePermit,
}

impl Rig {
	/// A mock with one torrent in each state, numbered from 1 in the order of
	/// [`QBittorrentState::example`]: 1 is downloading, 7 is stopped, 9 is uploading.
	async fn start() -> Result<Self, Box<dyn std::error::Error>> {
		Self::with(QBittorrentState::example(KEY)).await
	}

	async fn with(state: QBittorrentState) -> Result<Self, Box<dyn std::error::Error>> {
		Ok(Self {
			mock: mock::start(state).await?,
			connector: Connector::new()?,
			permit: WritePermit::for_tests(),
		})
	}

	fn client(&self, options: Options) -> Result<QBittorrent, Error> {
		self.client_with_key(KEY, options)
	}

	fn client_with_key(&self, key: &str, options: Options) -> Result<QBittorrent, Error> {
		let settings = QBittorrent::settings(&self.mock.url(), Secret::new(key))?;

		Ok(QBittorrent::new(&self.connector, "main", settings, options))
	}

	/// Runs the call named `name` on an adapter of its own, so one call's failure cannot open
	/// the breaker for the next.
	async fn call(&self, name: &str, deadline: Instant) -> Result<(), Error> {
		let client = self.client(no_cache())?;
		let permit = &self.permit;
		let options = AddOptions::default();

		match name {
			"capabilities" => client.capabilities(deadline).await.map(drop),
			"list" => client.list(deadline).await.map(drop),
			"detail" => client.detail(&id(1), deadline).await.map(drop),
			"pause" => client.pause(permit, &id(1), deadline).await,
			"remove" => client.remove_keeping_data(permit, &id(2), deadline).await,
			// The capability is read first, so a fault on every route fails the call there
			"set_category" => {
				client
					.set_category(permit, &id(3), "example", deadline)
					.await
			}
			"add_magnet" => client
				.add_magnet(permit, &magnet(900), &options, deadline)
				.await
				.map(drop),
			"add_file" => client
				.add_torrent_file(permit, b"d4:infod4:name7:exampleee", &options, deadline)
				.await
				.map(drop),
			_ => Err(Error::Invalid("no such call")),
		}
	}

	/// The class of error each of `calls` ends in, or `None` for a call that succeeds.
	async fn classes(&self, calls: &[&str], deadline: Duration) -> Vec<Option<ErrorClass>> {
		let mut classes = Vec::new();

		for name in calls {
			let result = self.call(name, Instant::now() + deadline).await;

			classes.push(result.err().map(|error| error.class()));
		}

		classes
	}

	/// The state name of torrent `number` in the mock.
	fn state_of(&self, number: u32) -> Option<String> {
		self.mock
			.state()
			.torrent(&mock::hash(number))
			.map(|torrent| torrent.state.clone())
	}
}

/// Runs `call` until `sent` says its request has reached the mock, then drops it: a caller that
/// went away while the app was still working.
async fn abandon<T>(call: impl Future<Output = T>, sent: impl Fn() -> bool) -> Result<(), String> {
	let mut call = std::pin::pin!(call);

	while !sent() {
		tokio::select! {
			biased;
			_ = &mut call => return Err("the call ended before it could be dropped".to_owned()),
			() = tokio::task::yield_now() => {}
		}
	}

	Ok(())
}

fn find(list: &[Transfer], number: u32) -> Result<&Transfer, String> {
	list.iter()
		.find(|transfer| transfer.id == id(number))
		.ok_or(format!("no transfer {number}"))
}

#[tokio::test]
async fn a_permit_to_add_one_torrent_adds_no_other_and_a_link_without_a_hash_adds_nothing()
-> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;
	let instance = client.id().instance.to_string();
	let options = AddOptions::default();
	let (file, other_file) = (b"d4:infod4:name1:aee", b"d4:infod4:name1:bee");
	let link_target = crate::download::magnet_target(&magnet(900)).ok_or("no target")?;
	let file_target = crate::download::torrent_file_target(file).ok_or("no target")?;
	let by_link = WritePermit::for_tests_of(operation::ADD_MAGNET, &instance, link_target, 1);
	let by_file = WritePermit::for_tests_of(operation::ADD_TORRENT_FILE, &instance, file_target, 1);
	let two_hashes = format!(
		"magnet:?xt=urn:btih:{}&xt=urn:btih:{}",
		mock::hash(902),
		mock::hash(903)
	);

	let other_link = client
		.add_magnet(&by_link, &magnet(901), &options, far())
		.await;
	let other_torrent = client
		.add_torrent_file(&by_file, other_file, &options, far())
		.await;
	// Even a permit for anything sends no link whose torrent can't be named
	let mut nameless = Vec::new();
	for link in [
		"magnet:?dn=Example",
		"magnet:?xt=urn:btih:not-a-hash",
		&two_hashes,
	] {
		nameless.push(
			client
				.add_magnet(&rig.permit, link, &options, far())
				.await
				.err(),
		);
	}
	let empty = client
		.add_torrent_file(&rig.permit, b"", &options, far())
		.await
		.err();
	let refused_writes = rig.mock.writes().len();
	let own_link = client
		.add_magnet(&by_link, &magnet(900), &options, far())
		.await;
	let own_file = client
		.add_torrent_file(&by_file, file, &options, far())
		.await;

	let elsewhere = Err(Error::Invalid("the write permit is for another target"));
	assert_eq!(
		[other_link.map(drop), other_torrent.map(drop)],
		[elsewhere.clone(), elsewhere]
	);
	let nameless_link = Some(Error::Invalid(
		"a magnet link that names no one torrent hash",
	));
	assert_eq!(
		nameless,
		[nameless_link.clone(), nameless_link.clone(), nameless_link]
	);
	assert_eq!(empty, Some(Error::Invalid("an empty torrent file")));
	assert_eq!(refused_writes, 0);
	assert!(own_link.is_ok(), "{own_link:?}");
	assert!(own_file.is_ok(), "{own_file:?}");
	assert_eq!(rig.mock.writes().len(), 2);
	Ok(())
}

#[tokio::test]
async fn a_permit_for_one_pause_of_one_transfer_at_one_client_sends_nothing_else() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;
	let instance = client.id().instance.to_string();
	let target = || octarr_core::actions::Target::new(crate::download::TRANSFER, id(1).as_str());
	let permit = WritePermit::for_tests_of(operation::PAUSE, &instance, target(), 1);
	let elsewhere = WritePermit::for_tests_of(operation::PAUSE, "another", target(), 1);

	let other = client.pause(&permit, &id(2), far()).await;
	let removal = client.remove_with_data(&permit, &id(1), far()).await;
	let other_app = client.pause(&elsewhere, &id(1), far()).await;
	let own = client.pause(&permit, &id(1), far()).await;
	let again = client.pause(&permit, &id(1), far()).await;

	assert_eq!(
		[other, removal, other_app, own, again],
		[
			Err(Error::Invalid("the write permit is for another target")),
			Err(Error::Invalid("the write permit is for another operation")),
			Err(Error::Invalid("the write permit is for another app")),
			Ok(()),
			Err(Error::Invalid("the write permit allows no more requests")),
		]
	);
	assert_eq!(rig.mock.writes().len(), 1);
	assert_eq!(permit.remaining(), 0);
	Ok(())
}

#[tokio::test]
async fn lists_every_state_of_5_2_in_octarr_s_words() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(Options::default())?;

	let list = client.list(far()).await?;

	let mut states: Vec<(&str, TransferState)> = list
		.iter()
		.map(|transfer| (transfer.raw_state.as_str(), transfer.state))
		.collect();
	states.sort_by_key(|(raw, _)| *raw);
	assert_eq!(
		states,
		[
			("checkingDL", TransferState::Checking),
			("checkingResumeData", TransferState::Checking),
			("checkingUP", TransferState::Checking),
			("downloading", TransferState::Downloading),
			("error", TransferState::Error),
			("forcedDL", TransferState::Downloading),
			("forcedMetaDL", TransferState::Metadata),
			("forcedUP", TransferState::Seeding),
			("metaDL", TransferState::Metadata),
			("missingFiles", TransferState::MissingFiles),
			("moving", TransferState::Moving),
			("queuedDL", TransferState::Queued),
			("queuedUP", TransferState::Queued),
			("stalledDL", TransferState::Stalled),
			("stalledUP", TransferState::Seeding),
			("stoppedDL", TransferState::Paused),
			("stoppedUP", TransferState::Completed),
			("uploading", TransferState::Seeding),
		]
	);
	assert_eq!(rig.mock.writes(), []);
	Ok(())
}

#[tokio::test]
async fn normalises_a_transfer() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(Options::default())?;
	{
		let mut state = rig.mock.state();
		let seeding = state.torrent(&mock::hash(9)).ok_or("no torrent 9")?;
		seeding.ratio = -1.0;
		seeding.category = "example".to_owned();
		seeding.private = Some(true);
	}

	let list = client.list(far()).await?;

	let downloading = find(&list, 1)?;
	let fetching = find(&list, 3)?;
	let forced = find(&list, 5)?;
	let seeding = find(&list, 9)?;
	assert_eq!(downloading.client.to_string(), "qbittorrent/main");
	assert_eq!(downloading.name, "Example Torrent 1");
	assert!((downloading.progress - 0.5).abs() < f64::EPSILON);
	assert_eq!(downloading.size, 2_000_000_000);
	assert_eq!(downloading.downloaded, 1_000_000_000);
	assert_eq!(downloading.uploaded, 250_000_000);
	assert_eq!(downloading.download_speed, 1_000_000);
	assert_eq!(downloading.eta, Some(Duration::from_secs(1000)));
	assert_eq!((downloading.seeds, downloading.peers), (Some(5), Some(2)));
	assert_eq!(downloading.ratio, Some(0.25));
	assert_eq!(downloading.category, None);
	assert_eq!(downloading.save_path.as_deref(), Some("/example/downloads"));
	assert_eq!(
		downloading.added.map(crate::time::Timestamp::as_second),
		Some(1_893_456_000)
	);
	assert_eq!(downloading.completed, None);
	assert_eq!(downloading.private, Some(false));
	assert_eq!(downloading.queue_position, Some(1));
	assert_eq!(downloading.forced, Some(false));
	assert_eq!(fetching.private, None);
	assert_eq!(fetching.eta, None);
	assert_eq!(forced.forced, Some(true));
	assert_eq!(seeding.ratio, None);
	assert_eq!(seeding.category.as_deref(), Some("example"));
	assert_eq!(seeding.private, Some(true));
	assert_eq!(seeding.queue_position, None);
	assert_eq!(
		seeding.completed.map(crate::time::Timestamp::as_second),
		Some(1_893_459_600)
	);
	assert_eq!(seeding.upload_speed, 250_000);
	Ok(())
}

#[tokio::test]
async fn follows_the_client_with_rid_and_asks_only_for_changes() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;

	let first = client.list(far()).await?;
	{
		let mut state = rig.mock.state();
		state.torrent(&mock::hash(1)).ok_or("no torrent 1")?.state = "stalledDL".to_owned();
		state
			.torrents
			.retain(|torrent| torrent.hash != mock::hash(2));
		state.add(Torrent::new(
			&mock::hash(50),
			"Example Torrent 50",
			"queuedDL",
		));
	}
	let second = client.list(far()).await?;
	let third = client.list(far()).await?;

	let rids: Vec<String> = rig
		.mock
		.requests_to("/api/v2/sync/maindata")
		.into_iter()
		.map(|request| request.query)
		.collect();
	assert_eq!(first.len(), 18);
	assert_eq!(second.len(), 18);
	assert_eq!(find(&second, 1)?.state, TransferState::Stalled);
	assert_eq!(find(&second, 1)?.name, "Example Torrent 1");
	assert!(find(&second, 2).is_err());
	assert_eq!(find(&second, 50)?.state, TransferState::Queued);
	assert_eq!(second, third);
	assert_eq!(rids, ["rid=0", "rid=1", "rid=2"]);
	Ok(())
}

#[tokio::test]
async fn takes_everything_again_when_another_user_of_the_key_moved_the_rid() -> TestResult {
	let rig = Rig::start().await?;
	let ours = rig.client(no_cache())?;
	let theirs = rig.client(no_cache())?;

	ours.list(far()).await?;
	theirs.list(far()).await?;
	rig.mock
		.state()
		.torrents
		.retain(|torrent| torrent.hash != mock::hash(4));
	let after = ours.list(far()).await?;

	assert_eq!(after.len(), 17);
	assert!(find(&after, 4).is_err());
	Ok(())
}

#[tokio::test]
async fn asks_for_everything_after_an_answer_it_could_not_use() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;

	client.list(far()).await?;
	rig.mock
		.inject_times("/api/v2/sync/maindata", Fault::MalformedJson, 1);
	let broken = client.list(far()).await;
	let mended = client.list(far()).await?;

	let rids: Vec<String> = rig
		.mock
		.requests_to("/api/v2/sync/maindata")
		.into_iter()
		.map(|request| request.query)
		.collect();
	assert!(matches!(broken, Err(Error::Decode(_))));
	assert_eq!(mended.len(), 18);
	assert_eq!(rids, ["rid=0", "rid=1", "rid=0"]);
	Ok(())
}

#[tokio::test]
async fn asks_for_everything_after_a_read_that_was_dropped_on_the_way() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;
	let http = client.base.client();
	let mirror = Mutex::new(Mirror::default());
	let asked = || rig.mock.requests_to("/api/v2/sync/maindata");

	sync(http, &mirror, far()).await?;
	rig.mock.inject("/api/v2/sync/maindata", Fault::Timeout);
	abandon(sync(http, &mirror, far()), || asked().len() == 2).await?;
	rig.mock.clear_faults();
	let mended = sync(http, &mirror, far()).await?;

	let rids: Vec<String> = asked().into_iter().map(|request| request.query).collect();
	assert_eq!(rids, ["rid=0", "rid=1", "rid=0"]);
	assert_eq!(mended.transfers.len(), 18);
	Ok(())
}

#[test]
fn an_answer_that_cannot_be_followed_is_not_applied() -> TestResult {
	let client = TentacleId::new(Kind::QBittorrent, "main");
	let no_rid = serde_json::from_str::<Maindata>(r#"{"full_update":true}"#);
	let changes: Maindata = serde_json::from_str(r#"{"rid":4}"#)?;
	let mut mirror = Mirror::default();

	let sent = mirror.begin();
	let first_is_not_full = mirror.follow(&client, sent, changes);

	assert!(no_rid.is_err());
	assert_eq!(sent, 0);
	assert!(matches!(first_is_not_full, Err(Error::Decode(_))));
	assert_eq!(mirror.begin(), 0);
	Ok(())
}

#[tokio::test]
async fn a_value_the_list_cannot_read_does_not_carry_the_key_into_the_error() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;
	{
		let mut state = rig.mock.state();
		let echo = state.torrent(&mock::hash(1)).ok_or("no torrent 1")?;
		echo.overrides
			.insert("size".to_owned(), serde_json::json!(KEY));
	}

	let list = client.list(far()).await;

	let Err(Error::Decode(message)) = list else {
		return Err(format!("{list:?}").into());
	};
	assert!(!message.contains(KEY), "{message}");
	assert!(message.contains("[redacted]"), "{message}");
	Ok(())
}

#[tokio::test]
async fn an_action_that_is_dropped_on_the_way_still_expires_the_list() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(Options::default())?;
	let permit = &rig.permit;
	let listed = || rig.mock.requests_to("/api/v2/sync/maindata").len();
	// Read first: the probes are `GET`s to the routes that get a fault below
	client.capabilities(far()).await?;
	client.list(far()).await?;
	client.list(far()).await?;
	let kept = listed();

	rig.mock.inject("/api/v2/torrents/stop", Fault::Timeout);
	abandon(client.pause(permit, &id(1), far()), || {
		rig.mock.writes().len() == 1
	})
	.await?;
	client.list(far()).await?;
	let after_action = listed();

	rig.mock.inject("/api/v2/torrents/add", Fault::Timeout);
	let options = AddOptions::default();
	abandon(
		client.add_magnet(permit, &magnet(900), &options, far()),
		|| rig.mock.writes().len() == 2,
	)
	.await?;
	client.list(far()).await?;
	let after_add = listed();

	assert_eq!((kept, after_action, after_add), (1, 2, 3));
	Ok(())
}

#[tokio::test]
async fn callers_inside_the_freshness_window_share_one_request() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(Options::default())?;

	let (first, second, status) =
		tokio::join!(client.list(far()), client.list(far()), client.status(far()));

	assert_eq!(first?, second?);
	assert!(status.reachable);
	assert_eq!(rig.mock.requests_to("/api/v2/sync/maindata").len(), 1);
	Ok(())
}

#[tokio::test]
async fn describes_one_transfer_with_files_trackers_and_peers() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(Options::default())?;

	let detail = client.detail(&id(1), far()).await?;
	let upper = client
		.detail(&TransferId::new(mock::hash(10).to_uppercase()), far())
		.await?;
	let absent = client.detail(&id(999), far()).await;

	let trackers = detail.trackers.ok_or("no trackers")?;
	let peers = detail.peers.ok_or("no peers")?;
	assert_eq!(detail.transfer.id, id(1));
	assert_eq!(detail.transfer.state, TransferState::Downloading);
	assert_eq!(detail.files.len(), 2);
	assert_eq!(detail.files[0].index, 0);
	assert_eq!(detail.files[0].name, "Example Torrent 1/example-part-1.bin");
	assert_eq!(detail.files[0].priority, FilePriority::Normal);
	assert_eq!(detail.files[1].priority, FilePriority::High);
	assert_eq!(trackers.len(), 4);
	assert_eq!(trackers[0].url, "** [DHT] **");
	assert_eq!(trackers[0].tier, None);
	assert_eq!(trackers[3].url, "http://tracker.example/announce");
	assert_eq!(trackers[3].status, TrackerStatus::Working);
	assert_eq!(trackers[3].tier, Some(0));
	assert_eq!((trackers[3].seeds, trackers[3].peers), (Some(5), Some(2)));
	assert_eq!(peers.len(), 1);
	assert_eq!(peers[0].address, "192.0.2.10:51413");
	assert_eq!(peers[0].download_speed, 500_000);
	assert_eq!(upper.transfer.id, id(10));
	assert!(matches!(absent, Err(Error::Status { code: 404, .. })));
	assert_eq!(rig.mock.writes(), []);
	Ok(())
}

#[tokio::test]
async fn reports_the_client_s_status() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;

	let status = client.status(far()).await;
	{
		let mut state = rig.mock.state();
		state.alt_speeds = true;
		state.interface = String::new();
		state.connection_status = "firewalled".to_owned();
	}
	let changed = client.status(far()).await;

	assert_eq!(&status.client, client.id());
	assert!(status.reachable);
	assert_eq!(status.error, None);
	assert_eq!(status.version.as_deref(), Some("v5.2.4"));
	assert_eq!(status.download_speed, Some(2_000_000));
	assert_eq!(status.upload_speed, Some(250_000));
	assert_eq!(status.download_limit, None);
	assert_eq!(status.upload_limit, Some(1_000_000));
	assert_eq!(status.alternative_speeds, Some(false));
	assert_eq!(status.free_space, Some(50_000_000_000));
	assert_eq!(status.listen_port, Some(51413));
	assert_eq!(status.bound_interface.as_deref(), Some("tun0"));
	assert_eq!(status.connectability, Some(Connectability::Connectable));
	assert_eq!(changed.alternative_speeds, Some(true));
	assert_eq!(changed.download_limit, Some(500_000));
	assert_eq!(changed.upload_limit, Some(100_000));
	assert_eq!(changed.bound_interface, None);
	assert_eq!(changed.connectability, Some(Connectability::Firewalled));
	assert_eq!(rig.mock.writes(), []);
	Ok(())
}

#[tokio::test]
async fn a_client_that_cannot_be_asked_is_a_status_too() -> TestResult {
	let rig = Rig::start().await?;
	let failing = rig.client(no_cache())?;
	let cut_off = rig.client(no_cache())?;

	rig.mock.inject("*", Fault::ServerError(502));
	let answered = failing.status(far()).await;
	rig.mock.clear_faults();
	rig.mock.inject("*", Fault::Reset);
	let silent = cut_off.status(far()).await;

	assert!(answered.reachable);
	assert_eq!(answered.error, Some(ErrorClass::Status));
	assert_eq!(answered.version, None);
	assert!(!silent.reachable);
	assert_eq!(silent.error, Some(ErrorClass::Reset));
	Ok(())
}

#[tokio::test]
async fn probes_what_the_client_can_do_without_a_write() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(Options::default())?;

	let capabilities = client.capabilities(far()).await?;
	let again = client.capabilities(far()).await?;

	let probes = rig.mock.requests();
	assert_eq!(
		capabilities,
		Capabilities {
			reorder: true,
			force_start: true,
			sequential: true,
			file_priority: true,
			categories: true,
			speed_limits: true,
			add_magnet: true,
			add_torrent_file: true,
			add_nzb: false,
		}
	);
	assert_eq!(again, capabilities);
	assert_eq!(probes.len(), 11);
	assert!(
		probes
			.iter()
			.all(|request| request.method == "GET" && request.query.is_empty())
	);
	assert_eq!(rig.mock.writes(), []);
	assert_eq!(rig.connector.audit().snapshot().writes_sent(), 0);
	assert_eq!(client.health().last_error, None);
	Ok(())
}

#[tokio::test]
async fn an_endpoint_a_build_lacks_is_a_capability_it_lacks() -> TestResult {
	let mut state = QBittorrentState::example(KEY);
	state.missing_endpoints = vec![
		"torrents/topPrio".to_owned(),
		"torrents/setForceStart".to_owned(),
		"torrents/setCategory".to_owned(),
		"torrents/add".to_owned(),
		"torrents/filePrio".to_owned(),
	];
	let rig = Rig::with(state).await?;
	let client = rig.client(Options::default())?;
	let options = AddOptions::default();

	let capabilities = client.capabilities(far()).await?;
	let refused = [
		client
			.reorder(&rig.permit, &id(1), QueueMove::Top, far())
			.await,
		client.force_start(&rig.permit, &id(1), true, far()).await,
		client
			.set_category(&rig.permit, &id(1), "example", far())
			.await,
		client
			.add_magnet(&rig.permit, &magnet(900), &options, far())
			.await
			.map(drop),
		client
			.add_torrent_file(&rig.permit, b"d4:infodee", &options, far())
			.await
			.map(drop),
		client
			.add_nzb(&rig.permit, b"<nzb/>", &options, far())
			.await
			.map(drop),
	];

	assert_eq!(
		capabilities,
		Capabilities {
			sequential: true,
			speed_limits: true,
			..Capabilities::default()
		}
	);
	assert!(
		refused
			.iter()
			.all(|result| matches!(result, Err(Error::Unsupported(_)))),
		"{refused:?}"
	);
	assert_eq!(rig.mock.writes(), []);
	assert_eq!(rig.connector.audit().snapshot().writes_sent(), 0);
	Ok(())
}

#[tokio::test]
async fn a_client_with_queueing_off_cannot_reorder() -> TestResult {
	let mut state = QBittorrentState::example(KEY);
	state.queueing = false;
	let rig = Rig::with(state).await?;
	let client = rig.client(Options::default())?;

	let capabilities = client.capabilities(far()).await?;
	let moved = client
		.reorder(&rig.permit, &id(1), QueueMove::Bottom, far())
		.await;

	assert!(!capabilities.reorder);
	assert!(capabilities.force_start);
	assert!(matches!(moved, Err(Error::Unsupported(_))));
	assert_eq!(rig.mock.writes(), []);
	Ok(())
}

#[tokio::test]
async fn no_read_sends_a_write() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;

	client.capabilities(far()).await?;
	client.list(far()).await?;
	client.detail(&id(1), far()).await?;
	client.status(far()).await;
	client.probe(far()).await;

	let requests = rig.mock.requests();
	let audit = rig.connector.audit().snapshot();
	assert!(
		requests
			.iter()
			.all(|request| request.method == "GET" && request.authorized)
	);
	assert_eq!(rig.mock.writes(), []);
	assert_eq!(audit.writes_sent(), 0);
	assert!(audit.rows.iter().all(|row| row.class == Class::Read));
	assert_eq!(audit.requests_sent(), u64::try_from(requests.len())?);
	Ok(())
}

#[tokio::test]
async fn each_action_sends_one_write_for_its_one_transfer() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(Options::default())?;
	let permit = &rig.permit;
	// Read before any action, so the log below holds the actions and nothing else
	client.capabilities(far()).await?;
	rig.mock.forget_requests();

	client.pause(permit, &id(1), far()).await?;
	client.resume(permit, &id(7), far()).await?;
	client.recheck(permit, &id(13), far()).await?;
	client.force_start(permit, &id(6), true, far()).await?;
	client
		.set_category(permit, &id(2), "example", far())
		.await?;
	client
		.reorder(permit, &id(6), QueueMove::Top, far())
		.await?;
	client
		.reorder(permit, &id(6), QueueMove::Down, far())
		.await?;
	client.reorder(permit, &id(6), QueueMove::Up, far()).await?;
	client
		.reorder(permit, &id(6), QueueMove::Bottom, far())
		.await?;
	client.remove_keeping_data(permit, &id(16), far()).await?;
	client.remove_with_data(permit, &id(17), far()).await?;

	let sent: Vec<(String, String)> = rig
		.mock
		.requests()
		.into_iter()
		.map(|request| (request.path.clone(), request.body_text()))
		.collect();
	let expected = [
		("stop", format!("hashes={}", mock::hash(1))),
		("start", format!("hashes={}", mock::hash(7))),
		("recheck", format!("hashes={}", mock::hash(13))),
		(
			"setForceStart",
			format!("hashes={}&value=true", mock::hash(6)),
		),
		(
			"setCategory",
			format!("hashes={}&category=example", mock::hash(2)),
		),
		("topPrio", format!("hashes={}", mock::hash(6))),
		("decreasePrio", format!("hashes={}", mock::hash(6))),
		("increasePrio", format!("hashes={}", mock::hash(6))),
		("bottomPrio", format!("hashes={}", mock::hash(6))),
		(
			"delete",
			format!("hashes={}&deleteFiles=false", mock::hash(16)),
		),
		(
			"delete",
			format!("hashes={}&deleteFiles=true", mock::hash(17)),
		),
	]
	.map(|(action, body)| (format!("/api/v2/torrents/{action}"), body));
	assert_eq!(sent, expected);
	assert_eq!(rig.mock.writes().len(), 11);
	assert_eq!(rig.connector.audit().snapshot().writes_sent(), 11);
	// Each request is classed by what it does: every `POST` here is a write, every `GET` a read
	let audit = rig.connector.audit().snapshot();
	assert!(
		audit
			.rows
			.iter()
			.all(|row| (row.class == Class::Write) == (row.method == "POST"))
	);
	assert_eq!(rig.state_of(1).as_deref(), Some("stoppedDL"));
	assert_eq!(rig.state_of(7).as_deref(), Some("stalledDL"));
	assert_eq!(rig.state_of(13).as_deref(), Some("checkingUP"));
	assert_eq!(rig.state_of(16), None);
	assert_eq!(rig.state_of(17), None);
	assert_eq!(
		rig.mock.state().removed,
		[(mock::hash(16), false), (mock::hash(17), true)]
	);
	// Nothing else changed: the fourteen that were not stopped, started, rechecked or forced
	let untouched = (1..=18).filter(|number| ![1, 6, 7, 13, 16, 17].contains(number));
	let example = QBittorrentState::example(KEY);
	for number in untouched {
		let was = example
			.torrents
			.iter()
			.find(|torrent| torrent.hash == mock::hash(number));
		assert_eq!(
			rig.state_of(number),
			was.map(|torrent| torrent.state.clone())
		);
	}
	Ok(())
}

#[tokio::test]
async fn an_id_that_is_not_a_hash_is_refused_before_anything_is_sent() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(Options::default())?;
	let permit = &rig.permit;
	let two = format!("{}|{}", mock::hash(1), mock::hash(2));
	let before = rig.mock.state().torrents.clone();

	let mut results = Vec::new();
	for text in [
		"all",
		"ALL",
		"",
		"*",
		two.as_str(),
		"not-a-hash",
		&mock::hash(1)[..39],
	] {
		let id = TransferId::new(text);

		results.push(client.pause(permit, &id, far()).await);
		results.push(client.resume(permit, &id, far()).await);
		results.push(client.remove_keeping_data(permit, &id, far()).await);
		results.push(client.remove_with_data(permit, &id, far()).await);
		results.push(client.recheck(permit, &id, far()).await);
		results.push(client.reorder(permit, &id, QueueMove::Top, far()).await);
		results.push(client.force_start(permit, &id, true, far()).await);
		results.push(client.set_category(permit, &id, "example", far()).await);
		results.push(client.detail(&id, far()).await.map(drop));
	}

	assert_eq!(results.len(), 63);
	assert!(
		results
			.iter()
			.all(|result| matches!(result, Err(Error::Invalid(_)))),
		"{results:?}"
	);
	assert_eq!(rig.mock.writes(), []);
	assert_eq!(rig.mock.state().torrents, before);
	Ok(())
}

#[tokio::test]
async fn adds_by_magnet_and_by_torrent_file_and_not_by_nzb() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;
	let permit = &rig.permit;
	let file = b"d4:infod4:name7:exampleee";
	let options = AddOptions {
		category: Some("example".to_owned()),
		save_path: Some("/example/elsewhere".to_owned()),
		paused: Some(true),
	};

	let by_magnet = client
		.add_magnet(permit, &magnet(900), &options, far())
		.await?;
	let by_file = client
		.add_torrent_file(permit, file, &AddOptions::default(), far())
		.await?;
	let twice = client
		.add_magnet(permit, &magnet(900), &options, far())
		.await;
	let two_links = format!("{}\n{}", magnet(901), magnet(902));
	let two = client.add_magnet(permit, &two_links, &options, far()).await;
	let no_link = client
		.add_magnet(permit, "http://tracker.example/file", &options, far())
		.await;
	let nzb = client.add_nzb(permit, b"<nzb/>", &options, far()).await;
	let list = client.list(far()).await?;

	let from_magnet = find(&list, 900)?;
	let file_id = TransferId::new(mock::hash_of_file(file));
	let from_file = list
		.iter()
		.find(|transfer| transfer.id == file_id)
		.ok_or("no upload")?;
	assert_eq!(by_magnet.id, Some(id(900)));
	assert_eq!(by_file.id, Some(file_id));
	assert_eq!(from_magnet.state, TransferState::Paused);
	assert_eq!(from_magnet.category.as_deref(), Some("example"));
	assert_eq!(from_magnet.save_path.as_deref(), Some("/example/elsewhere"));
	assert_eq!(from_file.state, TransferState::Downloading);
	assert!(matches!(twice, Err(Error::Status { code: 409, .. })));
	assert_eq!(two, Err(Error::Invalid("not one magnet link")));
	assert_eq!(no_link, Err(Error::Invalid("not one magnet link")));
	assert!(matches!(nzb, Err(Error::Unsupported(_))));
	assert_eq!(rig.mock.writes().len(), 3);
	assert_eq!(list.len(), 20);
	Ok(())
}

#[tokio::test]
async fn a_refused_key_is_auth_and_is_not_sent_again() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client_with_key("not-the-key", no_cache())?;

	let first = client.list(far()).await;
	let second = client.pause(&rig.permit, &id(1), far()).await;
	let status = client.status(far()).await;

	assert_eq!(first, Err(Error::Auth { code: 403 }));
	assert!(matches!(second, Err(Error::BreakerOpen { .. })));
	assert_eq!(status.error, Some(ErrorClass::BreakerOpen));
	assert_eq!(rig.mock.requests().len(), 1);
	assert_eq!(rig.mock.writes(), []);
	assert_eq!(client.health().breaker.state, BreakerState::Open);
	assert!(client.health().breaker.refused_credential);
	Ok(())
}

#[tokio::test]
async fn an_injected_401_is_auth_on_every_call() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::Unauthorized);

	let classes = rig.classes(&CALLS, Duration::from_secs(30)).await;

	assert_eq!(classes, [Some(ErrorClass::Auth); 8]);
	Ok(())
}

#[tokio::test]
async fn an_injected_5xx_is_status_on_every_call() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::ServerError(500));

	let classes = rig.classes(&CALLS, Duration::from_secs(30)).await;

	assert_eq!(classes, [Some(ErrorClass::Status); 8]);
	Ok(())
}

#[tokio::test]
async fn an_injected_reset_is_reset_on_every_call() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::Reset);

	let classes = rig.classes(&CALLS, Duration::from_secs(30)).await;

	assert_eq!(classes, [Some(ErrorClass::Reset); 8]);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_injected_timeout_is_timeout_on_every_call_at_the_deadline() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::Timeout);
	let started = Instant::now();

	let classes = rig.classes(&CALLS, Duration::from_secs(5)).await;

	assert_eq!(classes, [Some(ErrorClass::Timeout); 8]);
	assert_eq!(started.elapsed(), Duration::from_secs(40));
	Ok(())
}

/// Only the calls that read a body: qBittorrent answers `stop` and `delete` with an empty one,
/// which cannot arrive slowly.
#[tokio::test(start_paused = true)]
async fn an_injected_slow_body_is_cut_off_at_the_deadline() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock
		.inject("*", Fault::SlowBody(Duration::from_secs(60)));
	let calls = [
		"capabilities",
		"list",
		"detail",
		"set_category",
		"add_magnet",
		"add_file",
	];

	let classes = rig.classes(&calls, Duration::from_secs(5)).await;

	assert_eq!(classes, [Some(ErrorClass::Timeout); 6]);
	Ok(())
}

#[tokio::test]
async fn an_injected_slow_body_that_arrives_in_time_is_read_whole() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::SlowBody(Duration::ZERO));
	let client = rig.client(no_cache())?;

	let classes = rig.classes(&CALLS, Duration::from_secs(30)).await;
	let list = client.list(far()).await?;

	assert_eq!(classes, [None; 8]);
	assert_eq!(list.len(), 19);
	Ok(())
}

/// Malformed JSON fails the calls that read JSON. An action's answer is not read as JSON, and an
/// answer to `torrents/add` that is not JSON is how older builds answered.
#[tokio::test]
async fn injected_malformed_json_is_decode_where_json_is_read() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock
		.inject("/api/v2/sync/maindata", Fault::MalformedJson);
	rig.mock
		.inject("/api/v2/torrents/info", Fault::MalformedJson);
	rig.mock
		.inject("/api/v2/app/preferences", Fault::MalformedJson);
	rig.mock
		.inject("/api/v2/torrents/add", Fault::MalformedJson);
	let client = rig.client(no_cache())?;

	let classes = rig.classes(&CALLS, Duration::from_secs(30)).await;
	let status = client.status(far()).await;

	let decode = Some(ErrorClass::Decode);
	assert_eq!(
		classes,
		[decode, decode, decode, None, None, decode, decode, decode]
	);
	assert_eq!(status.error, decode);
	assert!(status.reachable);
	Ok(())
}

#[tokio::test]
async fn an_injected_unknown_enum_value_reads_as_unknown() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::UnknownEnum);
	let client = rig.client(no_cache())?;

	let list = client.list(far()).await?;
	let detail = client.detail(&id(1), far()).await?;
	let status = client.status(far()).await;

	assert_eq!(list.len(), 18);
	assert!(
		list.iter()
			.all(|transfer| transfer.state == TransferState::Unknown)
	);
	assert!(
		list.iter()
			.all(|transfer| transfer.raw_state == "valueFromTheFuture")
	);
	assert_eq!(detail.transfer.state, TransferState::Unknown);
	assert!(status.reachable);
	assert_eq!(status.connectability, None);
	Ok(())
}

#[tokio::test]
async fn odd_values_do_not_fail_the_list() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;
	{
		let mut state = rig.mock.state();
		let odd = state.torrent(&mock::hash(1)).ok_or("no torrent 1")?;
		odd.progress = 1.5;
		odd.size = -1;
		odd.eta = -1;
		odd.num_seeds = -1;
		odd.added_on = 0;
		odd.priority = -1;
		odd.state = String::new();
	}

	let list = client.list(far()).await?;

	let odd = find(&list, 1)?;
	assert!((odd.progress - 1.0).abs() < f64::EPSILON);
	assert_eq!(odd.size, 0);
	assert_eq!(odd.eta, None);
	assert_eq!(odd.seeds, Some(0));
	assert_eq!(odd.added, None);
	assert_eq!(odd.queue_position, None);
	assert_eq!(odd.state, TransferState::Unknown);
	assert_eq!(odd.raw_state, "unknown");
	Ok(())
}

#[tokio::test]
async fn the_probe_checks_both_versions_and_probes_the_endpoints_again() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(Options::default())?;

	let first = client.probe(far()).await;
	let with_all = client.capabilities(far()).await?;
	{
		let mut state = rig.mock.state();
		state.version = "v5.2.5".to_owned();
		state.missing_endpoints = vec!["torrents/setForceStart".to_owned()];
	}
	let unchecked = client.capabilities(far()).await?;
	let second = client.probe(far()).await;
	let with_less = client.capabilities(far()).await?;
	{
		let mut state = rig.mock.state();
		state.version = "v4.6.7".to_owned();
		state.webapi_version = "2.9.3".to_owned();
	}
	let old = client.probe(far()).await;

	assert_eq!(first.id.to_string(), "qbittorrent/main");
	assert_eq!(first.version.as_deref(), Some("v5.2.4"));
	assert_eq!(first.contract, ContractStatus::Ok);
	assert!(with_all.force_start);
	assert!(unchecked.force_start);
	assert_eq!(second.version.as_deref(), Some("v5.2.5"));
	assert_eq!(second.contract, ContractStatus::Ok);
	assert!(!with_less.force_start);
	assert_eq!(
		old.contract,
		ContractStatus::Drift(vec![
			Drift {
				what: "version".to_owned(),
				expected: "5.2 or later, below 6".to_owned(),
				found: "v4.6.7".to_owned(),
			},
			Drift {
				what: "web API version".to_owned(),
				expected: "2.14.1 or later, below 3".to_owned(),
				found: "2.9.3".to_owned(),
			},
		])
	);
	assert_eq!(rig.mock.writes(), []);
	Ok(())
}

#[tokio::test]
async fn no_error_or_debug_output_holds_the_key() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;
	let settings = QBittorrent::settings(&rig.mock.url(), Secret::new(KEY))?;
	let mut outputs = vec![format!("{client:?}"), format!("{settings:?}")];

	for fault in [Fault::Unauthorized, Fault::ServerError(502), Fault::Reset] {
		rig.mock.clear_faults();
		rig.mock.inject("*", fault);

		for name in CALLS {
			if let Err(error) = rig.call(name, far()).await {
				outputs.push(format!("{error} {error:?}"));
			}
		}

		outputs.push(format!("{:?}", client.status(far()).await));
	}

	outputs.push(format!("{:?}", client.health()));
	outputs.push(format!("{:?}", rig.connector.audit().snapshot()));
	assert_eq!(outputs.len(), 4 + 3 * (CALLS.len() + 1));
	assert!(
		outputs.iter().all(|output| !output.contains(KEY)),
		"{outputs:?}"
	);
	Ok(())
}

/// What the fixture puts on a transfer beside its category.
const BESIDE_THE_CATEGORY: [&str; 2] = ["kept-one", "kept-two"];

/// Puts the mock into the states the conformance suite asks for.
struct MockFixture<'a> {
	mock: &'a MockQBittorrent,
	next: AtomicU32,
	/// Whether it can see the tags of a transfer. Every fixture of a mock can: this is how a
	/// test stands in for one that cannot.
	sees_tags: bool,
}

impl<'a> MockFixture<'a> {
	const fn new(mock: &'a MockQBittorrent) -> Self {
		Self {
			mock,
			next: AtomicU32::new(5000),
			sees_tags: true,
		}
	}
}

impl Fixture for MockFixture<'_> {
	fn transfer_in(&self, state: TransferState) -> BoxFuture<'_, Option<TransferId>> {
		let name = match state {
			TransferState::Queued => "queuedDL",
			TransferState::Metadata => "metaDL",
			TransferState::Downloading => "downloading",
			TransferState::Stalled => "stalledDL",
			TransferState::Checking => "checkingDL",
			TransferState::Moving => "moving",
			TransferState::Paused => "stoppedDL",
			TransferState::Seeding => "uploading",
			TransferState::Completed => "stoppedUP",
			TransferState::Error => "error",
			TransferState::MissingFiles => "missingFiles",
			TransferState::Unknown => return Box::pin(async { None }),
		};
		let number = self.next.fetch_add(1, Ordering::Relaxed);
		let hash = mock::hash(number);

		self.mock.state().add(Torrent::new(
			&hash,
			&format!("Example Torrent {number}"),
			name,
		));

		Box::pin(async move { Some(TransferId::new(hash)) })
	}

	fn absent_id(&self) -> TransferId {
		id(0xdead_beef)
	}

	fn magnet(&self) -> Option<String> {
		Some(magnet(self.next.fetch_add(1, Ordering::Relaxed)))
	}

	fn torrent_file(&self) -> Option<Vec<u8>> {
		Some(b"d4:infod4:name12:example-filee".to_vec())
	}

	fn nzb(&self) -> Option<Vec<u8>> {
		None
	}

	fn category(&self) -> Option<String> {
		self.mock.state().categories.first().cloned()
	}

	fn transfer_with_labels<'a>(&'a self, category: &'a str) -> BoxFuture<'a, Option<TransferId>> {
		let number = self.next.fetch_add(1, Ordering::Relaxed);
		let hash = mock::hash(number);
		let mut torrent = Torrent::new(&hash, &format!("Example Torrent {number}"), "stoppedDL");
		// qBittorrent keeps tags apart from the category, so nothing can take one for the other
		torrent.category = category.to_owned();
		torrent.tags = BESIDE_THE_CATEGORY.map(str::to_owned).to_vec();

		self.mock.state().add(torrent);

		Box::pin(async move { Some(TransferId::new(hash)) })
	}

	fn labels_kept<'a>(&'a self, id: &'a TransferId) -> BoxFuture<'a, Option<bool>> {
		let kept = self
			.mock
			.state()
			.torrent(id.as_str())
			.filter(|_| self.sees_tags)
			.map(|torrent| torrent.tags == BESIDE_THE_CATEGORY);

		Box::pin(async move { kept })
	}

	fn data_kept<'a>(&'a self, id: &'a TransferId) -> BoxFuture<'a, Option<bool>> {
		let removed = self.mock.state().removed.clone();

		Box::pin(async move {
			removed
				.iter()
				.find(|(hash, _)| hash == id.as_str())
				.map(|(_, with_data)| !with_data)
		})
	}

	fn writes_seen(&self) -> Option<u64> {
		u64::try_from(self.mock.writes().len()).ok()
	}
}

#[tokio::test]
async fn passes_the_conformance_suite() -> TestResult {
	let rig = Rig::with(QBittorrentState::new(KEY)).await?;
	let client = rig.client(no_cache())?;
	let fixture = MockFixture::new(&rig.mock);

	let report = conformance::run(
		&client,
		&fixture,
		&rig.permit,
		conformance::Options::default(),
	)
	.await;

	assert_eq!(
		report.failures().len() + report.skipped().len(),
		0,
		"\n{report}"
	);
	assert_eq!(report.passed().len(), 29, "\n{report}");
	Ok(())
}

/// The client clears the category and the fixture cannot see what else the transfer carries.
/// Nothing was verified then, so the check is a skip with its reason, never a pass.
#[tokio::test]
async fn a_fixture_that_cannot_see_the_other_labels_is_a_skip_and_not_a_pass() -> TestResult {
	let rig = Rig::with(QBittorrentState::new(KEY)).await?;
	let client = rig.client(no_cache())?;
	let fixture = MockFixture {
		sees_tags: false,
		..MockFixture::new(&rig.mock)
	};

	let report = conformance::run(
		&client,
		&fixture,
		&rig.permit,
		conformance::Options::default(),
	)
	.await;

	let skipped: Vec<(&str, &Verdict)> = report
		.skipped()
		.iter()
		.map(|check| (check.name, &check.verdict))
		.collect();
	assert_eq!(report.failures().len(), 0, "\n{report}");
	assert_eq!(
		skipped,
		[(
			"clearing a category beside other labels leaves none or is refused",
			&Verdict::Skipped("the fixture cannot see whether the other labels stayed".to_owned())
		)],
		"\n{report}"
	);
	assert_eq!(report.passed().len(), 28, "\n{report}");
	Ok(())
}

#[tokio::test]
async fn passes_the_conformance_suite_as_a_build_that_can_do_less() -> TestResult {
	let mut state = QBittorrentState::new(KEY);
	state.queueing = false;
	state.missing_endpoints = vec![
		"torrents/setForceStart".to_owned(),
		"torrents/setCategory".to_owned(),
		"torrents/add".to_owned(),
	];
	let rig = Rig::with(state).await?;
	let client = rig.client(no_cache())?;
	let fixture = MockFixture::new(&rig.mock);

	let report = conformance::run(
		&client,
		&fixture,
		&rig.permit,
		conformance::Options::default(),
	)
	.await;

	let skipped: Vec<(&str, &Verdict)> = report
		.skipped()
		.iter()
		.map(|check| (check.name, &check.verdict))
		.collect();
	assert_eq!(report.failures().len(), 0, "\n{report}");
	// A build without categories has no category to clear, and the suite says so
	assert_eq!(
		skipped,
		[(
			"clearing a category beside other labels leaves none or is refused",
			&Verdict::Skipped("the client has no categories".to_owned())
		)],
		"\n{report}"
	);
	assert_eq!(report.passed().len(), 28, "\n{report}");
	assert!(rig.mock.writes().iter().all(|write| {
		["stop", "start", "recheck", "delete"]
			.iter()
			.any(|action| write.path == format!("/api/v2/torrents/{action}"))
	}));
	Ok(())
}

/// What is wrong with a [`Broken`] adapter.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Flaw {
	/// Its pause reaches every transfer.
	PausesAll,
	/// It sends an add it cannot do and only then says so.
	SendsWhatItRefuses,
}

/// The adapter with one thing wrong, which the conformance suite must catch.
struct Broken {
	inner: QBittorrent,
	flaw: Flaw,
}

impl Tentacle for Broken {
	fn id(&self) -> &TentacleId {
		self.inner.id()
	}

	fn traffic(&self) -> crate::http::Traffic {
		Tentacle::traffic(&self.inner)
	}

	fn health(&self) -> Health {
		self.inner.health()
	}

	fn probe(&self, deadline: Instant) -> BoxFuture<'_, Health> {
		Tentacle::probe(&self.inner, deadline)
	}
}

macro_rules! forward {
	($($name:ident($($arg:ident: $kind:ty),*) -> $out:ty;)*) => {
		$(fn $name<'a>(
			&'a self,
			permit: &'a WritePermit,
			$($arg: $kind,)*
			deadline: Instant,
		) -> BoxFuture<'a, Result<$out, Error>> {
			self.inner.$name(permit, $($arg,)* deadline)
		})*
	};
}

impl DownloadClient for Broken {
	fn capabilities(&self, deadline: Instant) -> BoxFuture<'_, Result<Capabilities, Error>> {
		self.inner.capabilities(deadline)
	}

	fn list(&self, deadline: Instant) -> BoxFuture<'_, Result<Vec<Transfer>, Error>> {
		self.inner.list(deadline)
	}

	fn list_now(&self, deadline: Instant) -> BoxFuture<'_, Result<Vec<Transfer>, Error>> {
		self.inner.list_now(deadline)
	}

	fn detail<'a>(
		&'a self,
		id: &'a TransferId,
		deadline: Instant,
	) -> BoxFuture<'a, Result<TransferDetail, Error>> {
		self.inner.detail(id, deadline)
	}

	fn status(&self, deadline: Instant) -> BoxFuture<'_, ClientStatus> {
		self.inner.status(deadline)
	}

	fn pause<'a>(
		&'a self,
		permit: &'a WritePermit,
		id: &'a TransferId,
		deadline: Instant,
	) -> BoxFuture<'a, Result<(), Error>> {
		if self.flaw != Flaw::PausesAll {
			return self.inner.pause(permit, id, deadline);
		}

		Box::pin(async move {
			let client = self.inner.base.client();
			let spend = spend(permit, operation::PAUSE, client.id(), &id.target())?;
			let request =
				Request::write(spend, Method::POST, "/api/v2/torrents/stop").form("hashes", "all");

			client.send(request, deadline).await.map(drop)
		})
	}

	fn add_nzb<'a>(
		&'a self,
		permit: &'a WritePermit,
		file: &'a [u8],
		options: &'a AddOptions,
		deadline: Instant,
	) -> BoxFuture<'a, Result<Added, Error>> {
		if self.flaw != Flaw::SendsWhatItRefuses {
			return self.inner.add_nzb(permit, file, options, deadline);
		}

		Box::pin(async move {
			let client = self.inner.base.client();
			let target = nzb_target(file).ok_or(Error::Invalid("an empty NZB file"))?;
			let spend = spend(permit, operation::ADD_NZB, client.id(), &target)?;
			let request = Request::write(spend, Method::POST, "/api/v2/torrents/add").file(
				"torrents",
				"example.nzb",
				file.to_vec(),
			);

			// The answer does not matter: the request has left by now
			let _ = client.send(request, deadline).await;
			self.inner.add_nzb(permit, file, options, deadline).await
		})
	}

	forward! {
		resume(id: &'a TransferId) -> ();
		remove_keeping_data(id: &'a TransferId) -> ();
		remove_with_data(id: &'a TransferId) -> ();
		recheck(id: &'a TransferId) -> ();
		reorder(id: &'a TransferId, to: QueueMove) -> ();
		force_start(id: &'a TransferId, forced: bool) -> ();
		set_category(id: &'a TransferId, category: &'a str) -> ();
		add_magnet(magnet: &'a str, options: &'a AddOptions) -> Added;
		add_torrent_file(file: &'a [u8], options: &'a AddOptions) -> Added;
	}
}

/// The names of the checks a [`Broken`] adapter with `flaw` fails.
async fn failed_by(flaw: Flaw) -> Result<Vec<&'static str>, Box<dyn std::error::Error>> {
	let rig = Rig::with(QBittorrentState::new(KEY)).await?;
	let client = Broken {
		inner: rig.client(no_cache())?,
		flaw,
	};
	let fixture = MockFixture::new(&rig.mock);

	let report = conformance::run(
		&client,
		&fixture,
		&rig.permit,
		conformance::Options::default(),
	)
	.await;

	Ok(report.failures().iter().map(|check| check.name).collect())
}

#[tokio::test]
async fn the_conformance_suite_fails_an_adapter_that_pauses_them_all() -> TestResult {
	let failed = failed_by(Flaw::PausesAll).await?;

	assert_eq!(failed, ["pause stops one transfer and no other"]);
	Ok(())
}

#[tokio::test]
async fn the_conformance_suite_fails_an_adapter_that_sends_what_it_refuses() -> TestResult {
	let failed = failed_by(Flaw::SendsWhatItRefuses).await?;

	assert_eq!(failed, ["add by NZB follows the capability"]);
	Ok(())
}

#[tokio::test]
async fn the_traffic_counts_each_read_and_each_write_it_sent() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(Options {
		transfers_ttl: Duration::ZERO,
		..Options::default()
	})?;
	let before = client.traffic();

	client.list(far()).await?;
	client.pause(&rig.permit, &id(1), far()).await?;
	let after = client.traffic();

	let sent = rig.mock.requests();
	let writes = u64::try_from(rig.mock.writes().len())?;
	assert_eq!(writes, 1);
	assert_eq!(after.writes - before.writes, writes);
	assert_eq!(
		after.reads - before.reads + after.writes - before.writes,
		u64::try_from(sent.len())?
	);
	Ok(())
}

#[tokio::test]
async fn sends_the_magnet_link_as_read_with_the_one_hash_the_permit_names() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;
	let hash = mock::hash(905);
	let sent = format!(
		"magnet:?dn=Two%20words&%58T=urn%3Abtih%3A{}&tr=udp%3A%2F%2Ftracker.example",
		hash.to_ascii_uppercase()
	);
	let expected = format!(
		"magnet:?xt=urn:btih:{}&dn=Two%20words&tr=udp%3A%2F%2Ftracker.example",
		hash.to_ascii_lowercase()
	);

	let added = client
		.add_magnet(&rig.permit, &sent, &AddOptions::default(), far())
		.await?;
	let refused = [
		format!("magnet:?xt=urn:btih:{hash}&dn=%ZZ"),
		format!("magnet:?dn=example#&xt=urn:btih:{hash}"),
	];
	let mut refusals = Vec::new();
	for link in &refused {
		refusals.push(
			client
				.add_magnet(&rig.permit, link, &AddOptions::default(), far())
				.await
				.err(),
		);
	}
	let links: Vec<String> = rig
		.mock
		.writes()
		.iter()
		.filter(|request| request.path == "/api/v2/torrents/add")
		.flat_map(|request| {
			String::from_utf8_lossy(&request.body)
				.split('&')
				.filter_map(|pair| pair.strip_prefix("urls="))
				.filter_map(crate::download::percent_decoded)
				.collect::<Vec<_>>()
		})
		.collect();

	assert_eq!(links, [expected]);
	assert_eq!(added.id, Some(TransferId::new(hash.to_ascii_lowercase())));
	assert_eq!(
		refusals,
		[
			Some(Error::Invalid("a magnet link that can't be decoded")),
			Some(Error::Invalid("not one magnet link")),
		]
	);
	Ok(())
}

#[tokio::test]
async fn a_list_read_now_sees_a_change_a_kept_one_does_not() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(Options::default())?;
	let hash = mock::hash(9);
	let category = |list: &[Transfer]| {
		list.iter()
			.find(|transfer| transfer.id.as_str().eq_ignore_ascii_case(&hash))
			.and_then(|transfer| transfer.category.clone())
	};
	let before = client.list(far()).await?;
	if let Some(torrent) = rig.mock.state().torrent(&hash) {
		torrent.category = "kept".to_owned();
	}

	let kept = client.list(far()).await?;
	let now = client.list_now(far()).await?;

	assert_ne!(category(&before), Some("kept".to_owned()));
	assert_eq!(category(&kept), category(&before));
	assert_eq!(category(&now), Some("kept".to_owned()));
	Ok(())
}

#[tokio::test]
async fn a_list_now_reads_past_the_kept_list_and_keeps_its_read() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(Options {
		transfers_ttl: Duration::from_mins(10),
		client_ttl: Duration::from_mins(10),
	})?;

	let before = client.list(far()).await?.len();
	rig.mock.state().torrents.clear();
	let kept = client.list(far()).await?.len();
	let now = client.list_now(far()).await?.len();
	let after = client.list(far()).await?.len();

	assert!(before > 0);
	assert_eq!(kept, before);
	assert_eq!(now, 0);
	assert_eq!(after, 0);
	Ok(())
}
