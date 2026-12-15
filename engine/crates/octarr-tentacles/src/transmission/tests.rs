//! The Transmission adapter against the mock Transmission.
//!
//! Like the HTTP layer's tests, only the tests about time run on the paused clock.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU32, Ordering};

use octarr_mocks::Fault;
use octarr_mocks::transmission::{
	self as mock, MockTransmission, NO_DATA_FOUND, RPC_PATH, Torrent, TransmissionState,
};

use super::*;
use crate::breaker::BreakerState;
use crate::contract::ContractStatus;
use crate::download::conformance::{self, Fixture, Verdict};
use crate::download::{FilePriority, Tracker, TrackerStatus, TransferState};
use crate::http::{Class, ErrorClass, Outcome};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The user of every mock.
const USER: &str = "octarr";

/// The password of every mock. The redaction test searches for it.
const PASSWORD: &str = "tr4n5-pass-6b1e9d0c47a2";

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

/// Options that keep nothing, so a test sees each change of the mock at once, and that never
/// start a port test, which would run beside the test.
const fn no_cache() -> Options {
	Options {
		transfers_ttl: Duration::ZERO,
		client_ttl: Duration::ZERO,
		port_test_ttl: None,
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

/// What a Basic credential of the mock's user and password sends.
fn token() -> String {
	BASE64.encode(format!("{USER}:{PASSWORD}"))
}

struct Rig {
	mock: MockTransmission,
	connector: Connector,
	permit: WritePermit,
}

impl Rig {
	/// A mock with one torrent in each state, numbered from 1 in the order of
	/// [`TransmissionState::example`]: 1 is downloading, 6 is stopped, 9 is seeding.
	async fn start() -> Result<Self, Box<dyn std::error::Error>> {
		Self::with(TransmissionState::example(USER, PASSWORD)).await
	}

	async fn with(state: TransmissionState) -> Result<Self, Box<dyn std::error::Error>> {
		Ok(Self {
			mock: mock::start(state).await?,
			connector: Connector::new()?,
			permit: WritePermit::for_tests(),
		})
	}

	fn client(&self, options: Options) -> Result<Transmission, Error> {
		self.client_with_password(PASSWORD, options)
	}

	fn client_with_password(
		&self,
		password: &str,
		options: Options,
	) -> Result<Transmission, Error> {
		let login = Some((USER, Secret::new(password)));
		let settings = Transmission::settings(&self.mock.url(), login)?;

		Ok(Transmission::new(
			&self.connector,
			"main",
			settings,
			options,
		))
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

	/// The status number of torrent `number` in the mock.
	fn status_of(&self, number: u32) -> Option<i64> {
		self.mock
			.state()
			.torrent(&mock::hash(number))
			.map(|torrent| torrent.status)
	}

	/// The labels of torrent `number` in the mock.
	fn labels_of(&self, number: u32) -> Vec<String> {
		self.mock
			.state()
			.torrent(&mock::hash(number))
			.map_or_default(|torrent| torrent.labels.clone())
	}

	/// How many times the mock was asked for `method`.
	fn asked(&self, method: &str) -> usize {
		self.mock
			.calls()
			.iter()
			.filter(|(name, _)| name == method)
			.count()
	}

	/// The method and the parameters of every write the mock got.
	fn written(&self) -> Vec<(String, Value)> {
		self.mock
			.writes()
			.iter()
			.filter_map(|request| serde_json::from_slice::<Value>(&request.body).ok())
			.map(|body| {
				let method = body["method"].as_str().unwrap_or_default().to_owned();

				(method, body["params"].clone())
			})
			.collect()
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

fn labels(names: &[&str]) -> Vec<String> {
	names.iter().map(|&name| name.to_owned()).collect()
}

fn find(list: &[Transfer], number: u32) -> Result<&Transfer, String> {
	list.iter()
		.find(|transfer| transfer.id == id(number))
		.ok_or(format!("no transfer {number}"))
}

/// Waits for the port test a status started, and returns what it found.
async fn port_tested(client: &Transmission) -> Option<Connectability> {
	let port = client.port.as_ref()?;

	port.get(&(), far()).await.ok().flatten()
}

#[tokio::test]
async fn lists_every_state_of_4_1_in_octarr_s_words() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;

	let list = client.list(far()).await?;

	let states: Vec<(TransferState, &str)> = list
		.iter()
		.map(|transfer| (transfer.state, transfer.raw_state.as_str()))
		.collect();
	assert_eq!(
		states,
		[
			(TransferState::Downloading, "download"),
			(TransferState::Stalled, "download"),
			(TransferState::Stalled, "download+stalled"),
			(TransferState::Metadata, "download"),
			(TransferState::Queued, "download_wait"),
			(TransferState::Paused, "stopped"),
			(TransferState::Checking, "check_wait"),
			(TransferState::Checking, "check"),
			(TransferState::Seeding, "seed"),
			(TransferState::Queued, "seed_wait"),
			(TransferState::Completed, "stopped"),
			(TransferState::Completed, "stopped"),
			(TransferState::Error, "stopped+local_error"),
			(TransferState::MissingFiles, "stopped+local_error"),
			(TransferState::Downloading, "download+tracker_warning"),
			(TransferState::Seeding, "seed+tracker_error"),
		]
	);
	assert!(
		list.iter()
			.all(|transfer| transfer.client.to_string() == "transmission/main")
	);
	Ok(())
}

#[tokio::test]
async fn normalises_a_transfer() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;
	{
		let mut state = rig.mock.state();
		let labelled = state.torrent(&mock::hash(1)).ok_or("no torrent 1")?;
		labelled.labels = vec!["example".to_owned(), "another".to_owned()];
		labelled.is_private = true;
	}

	let list = client.list(far()).await?;

	let downloading = find(&list, 1)?;
	let magnet = find(&list, 4)?;
	let seeding = find(&list, 9)?;
	assert_eq!(downloading.name, "Example Torrent 1");
	assert!((downloading.progress - 0.5).abs() < f64::EPSILON);
	assert_eq!(downloading.size, 2_000_000_000);
	assert_eq!(downloading.downloaded, 1_000_000_000);
	assert_eq!(downloading.uploaded, 250_000_000);
	assert_eq!(downloading.download_speed, 1_000_000);
	assert_eq!(downloading.upload_speed, 0);
	assert_eq!(downloading.eta, Some(Duration::from_secs(1000)));
	// The list does not ask for the peers, so it cannot count them
	assert_eq!((downloading.seeds, downloading.peers), (None, None));
	assert_eq!(downloading.ratio, Some(0.25));
	assert_eq!(downloading.category.as_deref(), Some("example"));
	assert_eq!(downloading.save_path.as_deref(), Some("/example/downloads"));
	assert_eq!(
		downloading.added.map(crate::time::Timestamp::as_second),
		Some(1_893_456_000)
	);
	assert_eq!(downloading.completed, None);
	assert_eq!(downloading.private, Some(true));
	assert_eq!(downloading.queue_position, Some(1));
	assert_eq!(downloading.forced, None);
	assert_eq!(magnet.private, None);
	assert_eq!(magnet.category, None);
	assert_eq!(magnet.eta, None);
	assert_eq!(magnet.queue_position, Some(4));
	assert_eq!(
		seeding.completed.map(crate::time::Timestamp::as_second),
		Some(1_893_459_600)
	);
	assert!((seeding.progress - 1.0).abs() < f64::EPSILON);
	assert_eq!(seeding.upload_speed, 250_000);
	Ok(())
}

#[tokio::test]
async fn learns_the_session_id_from_a_409_and_sends_it_from_then_on() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;

	client.list(far()).await?;
	let first = rig.mock.requests().len();
	client.list(far()).await?;
	let second = rig.mock.requests().len();
	client.detail(&id(1), far()).await?;
	let third = rig.mock.requests().len();

	// The first call is asked for the id and sent again. No later one is
	assert_eq!((first, second, third), (2, 3, 4));
	assert_eq!(rig.asked("torrent_get"), 4);
	Ok(())
}

#[tokio::test]
async fn takes_a_new_session_id_when_the_old_one_ran_out() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;
	client.list(far()).await?;
	rig.mock.forget_requests();

	rig.mock.state().session_id = "ExampleSessionId0000000000000000000000000000002".to_owned();
	let list = client.list(far()).await?;
	let after_change = rig.mock.requests().len();
	client.list(far()).await?;

	assert_eq!(list.len(), 16);
	assert_eq!(after_change, 2);
	assert_eq!(rig.mock.requests().len(), 3);
	Ok(())
}

#[tokio::test]
async fn a_daemon_that_refuses_its_own_session_id_is_asked_twice_and_no_more() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;
	rig.mock.state().refuses_sessions = true;

	let list = client.list(far()).await;
	let requests = rig.mock.requests().len();
	let paused = client.pause(&rig.permit, &id(1), far()).await;

	assert!(
		matches!(&list, Err(Error::Status { code: 409, body }) if !body.contains("ExampleSessionId")),
		"{list:?}"
	);
	assert_eq!(requests, 2);
	assert!(matches!(paused, Err(Error::Status { code: 409, .. })));
	// The pause had a session id to send, so it was the write that was refused, twice. Each
	// was answered 409, which the daemon does before it looks at the request
	assert_eq!(rig.mock.requests().len(), 4);
	assert_eq!(rig.mock.writes().len(), 2);
	assert_eq!(rig.connector.audit().snapshot().writes_sent(), 2);
	assert_eq!(rig.status_of(1), Some(mock::status::DOWNLOAD));
	// The daemon answered, so this is not what opens a breaker
	assert_eq!(client.health().breaker.state, BreakerState::Closed);
	Ok(())
}

#[tokio::test]
async fn a_409_that_names_no_session_id_is_not_asked_again() -> TestResult {
	let mut state = TransmissionState::example(USER, PASSWORD);
	state.session_id = String::new();
	state.refuses_sessions = true;
	let rig = Rig::with(state).await?;
	let client = rig.client(no_cache())?;

	let list = client.list(far()).await;

	assert!(matches!(list, Err(Error::Status { code: 409, .. })));
	assert_eq!(rig.mock.requests().len(), 1);
	Ok(())
}

#[tokio::test]
async fn a_write_is_not_the_request_that_finds_the_session_id() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;

	client.pause(&rig.permit, &id(1), far()).await?;

	let methods: Vec<String> = rig
		.mock
		.calls()
		.into_iter()
		.map(|(method, _)| method)
		.collect();
	assert_eq!(methods, ["session_get", "session_get", "torrent_stop"]);
	assert_eq!(rig.mock.writes().len(), 1);
	assert_eq!(rig.connector.audit().snapshot().writes_sent(), 1);
	assert_eq!(rig.status_of(1), Some(mock::status::STOPPED));
	Ok(())
}

#[tokio::test]
async fn a_write_that_meets_a_session_id_that_ran_out_is_carried_out_once() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;
	client.list(far()).await?;
	rig.mock.forget_requests();
	rig.mock.state().session_id = "ExampleSessionId0000000000000000000000000000002".to_owned();

	client
		.remove_keeping_data(&rig.permit, &id(1), far())
		.await?;

	// Sent twice and counted twice. The first was answered 409, which the daemon does before it
	// looks at the request
	assert_eq!(rig.mock.writes().len(), 2);
	assert_eq!(rig.connector.audit().snapshot().writes_sent(), 2);
	assert_eq!(rig.mock.state().removed, [(mock::hash(1), false)]);
	assert_eq!(rig.mock.state().torrents.len(), 15);
	Ok(())
}

#[tokio::test]
async fn a_value_the_list_cannot_read_does_not_carry_the_password_into_the_error() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;
	let echo = |field: &str, value: String| -> TestResult {
		let mut state = rig.mock.state();
		let torrent = state.torrent(&mock::hash(1)).ok_or("no torrent 1")?;
		torrent.overrides.clear();
		torrent.overrides.insert(field.to_owned(), json!(value));
		Ok(())
	};

	echo("size_when_done", PASSWORD.to_owned())?;
	let plain = client.list(far()).await;
	echo("size_when_done", format!("Basic {}", token()))?;
	let encoded = client.list(far()).await;

	for (list, secret) in [(plain, PASSWORD.to_owned()), (encoded, token())] {
		let Err(Error::Decode(message)) = list else {
			return Err(format!("{list:?}").into());
		};
		assert!(!message.contains(&secret), "{message}");
		assert!(message.contains("[redacted]"), "{message}");
	}
	Ok(())
}

/// The daemon words its own error, at any length it likes. The error keeps the start of it,
/// read as the body of an error response is: the password comes out where it begins in the
/// kept text, however it is spelled and however far it runs, and what comes after the kept text
/// costs nothing and shows nowhere.
#[tokio::test]
async fn a_fault_message_keeps_its_start_whatever_length_the_daemon_gave_it() -> TestResult {
	/// How much text an error keeps, in characters.
	const KEPT: usize = 200;
	let prefix = "RPC error 8: HTTP error from backend service: ";
	// The password as a JSON writer that escapes every character writes it
	let mut spelled = String::new();
	for (index, unit) in PASSWORD.encode_utf16().enumerate() {
		if index % 2 == 0 {
			write!(spelled, "\\u{unit:04X}")?;
		} else {
			write!(spelled, "\\u{unit:04x}")?;
		}
	}
	// The password begins the message, begins at the last kept character, and begins after it
	let places = [0, KEPT - 1 - prefix.len(), KEPT - prefix.len()];
	let mut rows = Vec::new();

	for before in places {
		// A message longer than what is read of it, and one four thousand times that
		for tail in [1024, 4 * 1024 * 1024] {
			let rig = Rig::start().await?;
			let client = rig.client(no_cache())?;
			rig.mock.state().refusal = Some(format!(
				"{}{spelled} {}",
				"x".repeat(before),
				"y".repeat(tail)
			));

			rows.push(client.pause(&rig.permit, &id(1), far()).await);
		}
	}

	let status = |body: String| Err(Error::Status { code: 400, body });
	let at_the_start = format!(
		"{prefix}[redacted] {}",
		"y".repeat(KEPT - prefix.len() - spelled.len() - 1)
	);
	let at_the_end = format!("{prefix}{}[", "x".repeat(places[1]));
	let after = format!("{prefix}{}", "x".repeat(places[2]));
	assert_eq!(spelled.len(), PASSWORD.len() * 6);
	// The same from the message of a kilobyte and from the one of four megabytes
	assert_eq!(
		rows,
		[
			status(at_the_start.clone()),
			status(at_the_start),
			status(at_the_end.clone()),
			status(at_the_end),
			status(after.clone()),
			status(after),
		]
	);
	Ok(())
}

#[tokio::test]
async fn an_action_that_is_dropped_on_the_way_still_expires_the_list() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(Options::default())?;
	let permit = &rig.permit;
	// Read first: the capability and the session id are asked for on the route that gets a fault
	client.capabilities(far()).await?;
	client.list(far()).await?;
	client.list(far()).await?;
	let kept = rig.asked("torrent_get");

	rig.mock.inject(RPC_PATH, Fault::Timeout);
	abandon(client.pause(permit, &id(1), far()), || {
		rig.mock.writes().len() == 1
	})
	.await?;
	rig.mock.clear_faults();
	client.list(far()).await?;
	let after_action = rig.asked("torrent_get");

	rig.mock.inject(RPC_PATH, Fault::Timeout);
	let options = AddOptions::default();
	abandon(
		client.add_magnet(permit, &magnet(900), &options, far()),
		|| rig.mock.writes().len() == 2,
	)
	.await?;
	rig.mock.clear_faults();
	client.list(far()).await?;
	let after_add = rig.asked("torrent_get");

	assert_eq!((kept, after_action, after_add), (1, 2, 3));
	Ok(())
}

/// The status holds the speeds and the counts of the whole client, which a transfer that was
/// stopped or removed changes. It is read again after a write, like the list.
#[tokio::test]
async fn an_action_expires_the_status_too_whether_it_ended_or_was_dropped() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(Options {
		port_test_ttl: None,
		..Options::default()
	})?;
	let permit = &rig.permit;
	client.capabilities(far()).await?;
	client.status(far()).await;
	client.status(far()).await;
	let kept = rig.asked("session_stats");

	client.pause(permit, &id(1), far()).await?;
	client.status(far()).await;
	let after_action = rig.asked("session_stats");

	rig.mock.inject(RPC_PATH, Fault::Timeout);
	abandon(client.remove_with_data(permit, &id(2), far()), || {
		rig.mock.writes().len() == 2
	})
	.await?;
	rig.mock.clear_faults();
	client.status(far()).await;
	let after_dropped = rig.asked("session_stats");

	assert_eq!((kept, after_action, after_dropped), (1, 2, 3));
	Ok(())
}

#[tokio::test]
async fn callers_inside_the_freshness_window_share_one_request() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(Options::default())?;
	client.capabilities(far()).await?;

	let (first, second, status, again) = tokio::join!(
		client.list(far()),
		client.list(far()),
		client.status(far()),
		client.status(far())
	);

	assert_eq!(first?, second?);
	assert_eq!(status, again);
	assert!(status.reachable);
	assert_eq!(rig.asked("torrent_get"), 1);
	assert_eq!(rig.asked("session_stats"), 1);
	Ok(())
}

#[tokio::test]
async fn what_it_can_do_is_read_from_a_fresh_status_without_asking_again() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(Options::default())?;
	rig.mock.state().rpc_version = 17;

	let status = client.status(far()).await;
	let before = rig.mock.requests().len();
	let capabilities = client.capabilities(far()).await?;

	assert!(status.reachable);
	assert_eq!(rig.mock.requests().len(), before);
	assert!(!capabilities.sequential);
	Ok(())
}

#[tokio::test]
async fn a_version_check_keeps_what_it_can_do_from_a_status_read_before_it() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(Options::default())?;
	rig.mock.state().rpc_version = 17;
	client.status(far()).await;

	// The daemon is replaced by a build with a newer RPC, which the version check finds
	rig.mock.state().rpc_version = 18;
	client.probe(far()).await;
	let before = rig.asked("session_get");
	let capabilities = client.capabilities(far()).await?;

	assert!(capabilities.sequential);
	assert_eq!(rig.asked("session_get"), before + 1);
	Ok(())
}

#[tokio::test]
async fn what_it_can_do_is_asked_once_the_status_is_no_longer_fresh() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;

	client.status(far()).await;
	let before = rig.asked("session_get");
	let capabilities = client.capabilities(far()).await?;

	assert_eq!(rig.asked("session_get"), before + 1);
	assert!(capabilities.sequential);
	Ok(())
}

#[tokio::test]
async fn describes_one_transfer_with_files_trackers_and_peers() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;
	{
		let mut state = rig.mock.state();
		let stopped = state.torrent(&mock::hash(6)).ok_or("no torrent 6")?;
		stopped.files[0].wanted = false;
		stopped.files[1].priority = -1;
	}

	let detail = client.detail(&id(1), far()).await?;
	let stopped = client.detail(&id(6), far()).await?;
	let magnet = client.detail(&id(4), far()).await?;
	let absent = client.detail(&id(999), far()).await;

	assert_eq!(detail.transfer.id, id(1));
	assert_eq!(detail.transfer.state, TransferState::Downloading);
	assert_eq!(
		(detail.transfer.seeds, detail.transfer.peers),
		(Some(1), Some(1))
	);
	let files: Vec<(u32, &str, u64, FilePriority)> = detail
		.files
		.iter()
		.map(|file| (file.index, file.name.as_str(), file.size, file.priority))
		.collect();
	assert_eq!(
		files,
		[
			(
				0,
				"Example Torrent 1/example-part-1.bin",
				1_000_000_000,
				FilePriority::Normal
			),
			(
				1,
				"Example Torrent 1/example-part-2.bin",
				1_000_000_000,
				FilePriority::High
			),
		]
	);
	assert!((detail.files[0].progress - 1.0).abs() < f64::EPSILON);
	assert!(detail.files[1].progress.abs() < f64::EPSILON);
	assert_eq!(
		detail.trackers,
		Some(vec![Tracker {
			url: "http://tracker.example/announce".to_owned(),
			status: TrackerStatus::Working,
			tier: Some(0),
			message: "Success".to_owned(),
			seeds: Some(5),
			peers: Some(2),
		}])
	);
	let peers = detail.peers.ok_or("no peers")?;
	let addresses: Vec<&str> = peers.iter().map(|peer| peer.address.as_str()).collect();
	assert_eq!(addresses, ["192.0.2.10:51413", "[2001:db8::10]:51413"]);
	assert_eq!(peers[0].client, "Example Client 1.0");
	assert_eq!(peers[0].download_speed, 500_000);
	assert_eq!(peers[1].upload_speed, 100_000);
	assert_eq!(peers[0].flags, "D");
	let priorities: Vec<FilePriority> = stopped.files.iter().map(|file| file.priority).collect();
	assert_eq!(priorities, [FilePriority::Skip, FilePriority::Unknown(-1)]);
	assert_eq!(
		(stopped.transfer.seeds, stopped.transfer.peers),
		(Some(0), Some(0))
	);
	assert_eq!(magnet.files, []);
	assert!(matches!(absent, Err(Error::Status { code: 404, .. })));
	assert_eq!(rig.mock.writes(), []);
	Ok(())
}

#[tokio::test]
async fn reports_the_client_s_status() -> TestResult {
	let rig = Rig::start().await?;
	let options = Options {
		port_test_ttl: Options::default().port_test_ttl,
		..no_cache()
	};
	let client = rig.client(options)?;

	let first = client.status(far()).await;
	let tested = port_tested(&client).await;
	let usual = client.status(far()).await;
	rig.mock.state().alt_speed_enabled = true;
	let alternative = client.status(far()).await;

	// The first status does not wait for the port test it starts
	assert_eq!(first.connectability, None);
	assert_eq!(tested, Some(Connectability::Connectable));
	assert_eq!(
		usual,
		ClientStatus {
			client: client.id().clone(),
			reachable: true,
			error: None,
			version: Some("4.1.5 (004527f8d1)".to_owned()),
			download_speed: Some(2_000_000),
			upload_speed: Some(500_000),
			download_limit: None,
			upload_limit: Some(1_000_000),
			alternative_speeds: Some(false),
			free_space: Some(50_000_000_000),
			listen_port: Some(51413),
			bound_interface: None,
			connectability: Some(Connectability::Connectable),
		}
	);
	assert_eq!(alternative.download_limit, Some(500_000));
	assert_eq!(alternative.upload_limit, Some(100_000));
	assert_eq!(alternative.alternative_speeds, Some(true));
	// One test for three statuses: its answer is kept
	assert_eq!(rig.asked("port_test"), 1);
	assert_eq!(rig.mock.writes(), []);
	Ok(())
}

#[tokio::test]
async fn a_port_test_that_fails_or_is_switched_off_leaves_the_rest_of_the_status() -> TestResult {
	let mut state = TransmissionState::example(USER, PASSWORD);
	state.port_is_open = None;
	let closed = Rig::start().await?;
	closed.mock.state().port_is_open = Some(false);
	let rig = Rig::with(state).await?;
	let options = Options {
		port_test_ttl: Options::default().port_test_ttl,
		..no_cache()
	};
	let failing = rig.client(options)?;
	let firewalled = closed.client(options)?;
	let silent = rig.client(no_cache())?;

	failing.status(far()).await;
	let failed = port_tested(&failing).await;
	let after = failing.status(far()).await;
	let asked = rig.asked("port_test");
	firewalled.status(far()).await;
	let blocked = port_tested(&firewalled).await;
	let never = silent.status(far()).await;

	assert_eq!(failed, None);
	assert!(after.reachable);
	assert_eq!(after.error, None);
	assert_eq!(after.connectability, None);
	assert_eq!(after.free_space, Some(50_000_000_000));
	assert_eq!(blocked, Some(Connectability::Firewalled));
	assert!(never.reachable);
	assert_eq!(never.connectability, None);
	// The test that failed is kept as an answer, and the adapter told not to ask never asked
	assert_eq!((asked, rig.asked("port_test")), (1, 1));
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
async fn reads_what_the_client_can_do_without_a_write() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;

	let capabilities = client.capabilities(far()).await?;
	rig.mock.state().rpc_version = 17;
	let older = client.capabilities(far()).await?;

	assert_eq!(
		capabilities,
		Capabilities {
			reorder: true,
			force_start: false,
			sequential: true,
			file_priority: true,
			categories: true,
			speed_limits: true,
			add_magnet: true,
			add_torrent_file: true,
			add_nzb: false,
		}
	);
	assert_eq!(
		older,
		Capabilities {
			sequential: false,
			..capabilities
		}
	);
	assert_eq!(rig.mock.writes(), []);
	Ok(())
}

/// Every request of Transmission's RPC is a `POST`, so the method cannot tell a read from a
/// write. The audit and the mock both class a request by what its RPC method does.
#[tokio::test]
async fn a_read_is_audited_as_a_read_although_it_is_a_post() -> TestResult {
	let rig = Rig::start().await?;
	let options = Options {
		port_test_ttl: Options::default().port_test_ttl,
		..no_cache()
	};
	let client = rig.client(options)?;

	client.capabilities(far()).await?;
	client.list(far()).await?;
	client.detail(&id(1), far()).await?;
	client.status(far()).await;
	port_tested(&client).await;
	client.probe(far()).await;

	let requests = rig.mock.requests();
	let audit = rig.connector.audit().snapshot();
	let mut methods: Vec<String> = rig
		.mock
		.calls()
		.into_iter()
		.map(|(method, _)| method)
		.collect();
	methods.sort();
	methods.dedup();
	assert!(
		requests
			.iter()
			.all(|request| request.method == "POST" && request.authorized)
	);
	assert_eq!(
		methods,
		[
			"free_space",
			"port_test",
			"session_get",
			"session_stats",
			"torrent_get"
		]
	);
	assert_eq!(rig.mock.writes(), []);
	assert_eq!(audit.writes_sent(), 0);
	assert!(
		audit
			.rows
			.iter()
			.all(|row| row.class == Class::Read && row.method == "POST")
	);
	assert_eq!(audit.requests_sent(), u64::try_from(requests.len())?);
	// Ten: each call above once, and the first once more to be told the session id
	assert_eq!(requests.len(), 10);
	Ok(())
}

#[tokio::test]
async fn a_method_that_changes_something_cannot_be_sent_as_a_read() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;
	let all = json!({});
	let before = rig.mock.state().torrents.clone();

	let mut results = Vec::new();
	for method in [
		"torrent_remove",
		"torrent_stop",
		"torrent_start_now",
		"torrent_set",
		"torrent_add",
		"session_set",
		"queue_move_top",
		"torrent-get",
		"a_method_from_the_future",
	] {
		results.push(client.rpc.read::<Value>(method, all.clone(), far()).await);
	}

	assert!(
		results
			.iter()
			.all(|result| matches!(result, Err(Error::Invalid(_)))),
		"{results:?}"
	);
	assert_eq!(rig.mock.requests().len(), 0);
	assert_eq!(rig.connector.audit().snapshot().requests_sent(), 0);
	assert_eq!(rig.mock.state().torrents, before);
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
	client.resume(permit, &id(6), far()).await?;
	client.recheck(permit, &id(11), far()).await?;
	let forced = client.force_start(permit, &id(5), true, far()).await;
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
	client.remove_keeping_data(permit, &id(12), far()).await?;
	client.remove_with_data(permit, &id(13), far()).await?;

	let one = |number: u32| json!({ "ids": [mock::hash(number)] });
	let expected = [
		("torrent_stop", one(1)),
		("torrent_start", one(6)),
		("torrent_verify", one(11)),
		(
			"torrent_set",
			json!({ "ids": [mock::hash(2)], "labels": ["example"] }),
		),
		("queue_move_top", one(6)),
		("queue_move_down", one(6)),
		("queue_move_up", one(6)),
		("queue_move_bottom", one(6)),
		(
			"torrent_remove",
			json!({ "ids": [mock::hash(12)], "delete_local_data": false }),
		),
		(
			"torrent_remove",
			json!({ "ids": [mock::hash(13)], "delete_local_data": true }),
		),
	]
	.map(|(method, params)| (method.to_owned(), params));
	assert_eq!(rig.written(), expected);
	assert_eq!(
		forced,
		Err(Error::Unsupported(
			"Transmission keeps no force start to set or clear"
		))
	);
	// The one read is the labels the category is laid over
	assert_eq!(rig.mock.requests().len(), 11);
	assert_eq!(rig.asked("torrent_get"), 1);
	let audit = rig.connector.audit().snapshot();
	assert_eq!(audit.writes_sent(), 10);
	// Every request is a `POST`, a read as much as a write
	assert!(audit.rows.iter().all(|row| row.method == "POST"));
	// The capability, asked twice to be told the session id, and the labels
	assert_eq!(audit.count(|row| row.class == Class::Read), 3);
	assert_eq!(rig.status_of(1), Some(mock::status::STOPPED));
	assert_eq!(rig.status_of(6), Some(mock::status::DOWNLOAD));
	assert_eq!(rig.status_of(11), Some(mock::status::CHECK));
	assert_eq!(rig.labels_of(2), ["example"]);
	assert_eq!(rig.status_of(12), None);
	assert_eq!(rig.status_of(13), None);
	assert_eq!(
		rig.mock.state().removed,
		[(mock::hash(12), false), (mock::hash(13), true)]
	);
	// Nothing else changed: the eleven that were not stopped, started, checked or removed
	let untouched = (1..=16).filter(|number| ![1, 6, 11, 12, 13].contains(number));
	let example = TransmissionState::example(USER, PASSWORD);
	for number in untouched {
		let was = example
			.torrents
			.iter()
			.find(|torrent| torrent.hash_string == mock::hash(number));
		assert_eq!(rig.status_of(number), was.map(|torrent| torrent.status));
	}
	Ok(())
}

#[tokio::test]
async fn a_category_is_the_first_label_and_the_other_labels_stay() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;
	let permit = &rig.permit;
	{
		let mut state = rig.mock.state();
		let labelled = state.torrent(&mock::hash(1)).ok_or("no torrent 1")?;
		labelled.labels = vec!["first".to_owned(), "second".to_owned(), "third".to_owned()];
	}

	client
		.set_category(permit, &id(1), "example", far())
		.await?;
	let replaced = rig.labels_of(1);
	client.set_category(permit, &id(1), "third", far()).await?;
	let moved = rig.labels_of(1);
	client.set_category(permit, &id(6), "", far()).await?;
	let comma = client.set_category(permit, &id(6), "one,two", far()).await;
	let spaced = client.set_category(permit, &id(6), " example", far()).await;
	let absent = client
		.set_category(permit, &id(999), "example", far())
		.await;

	assert_eq!(replaced, ["example", "second", "third"]);
	assert_eq!(moved, ["third", "second"]);
	assert_eq!(rig.labels_of(6), Vec::<String>::new());
	assert!(matches!(comma, Err(Error::Invalid(_))));
	assert!(matches!(spaced, Err(Error::Invalid(_))));
	assert!(matches!(absent, Err(Error::Status { code: 404, .. })));
	assert_eq!(rig.mock.writes().len(), 3);
	Ok(())
}

/// The trait promises no category after one is cleared, or a refusal that changes nothing. With
/// other labels left the first of them would read as the category, and no label can say "none"
/// where every program writes labels. So that clearing is refused, and nothing is written.
#[tokio::test]
async fn clearing_a_category_beside_other_labels_is_refused_and_writes_nothing() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;
	let permit = &rig.permit;
	let category_of = |list: &[Transfer], number: u32| -> Result<Option<String>, String> {
		Ok(find(list, number)?.category.clone())
	};
	{
		let mut state = rig.mock.state();
		let labelled = state.torrent(&mock::hash(1)).ok_or("no torrent 1")?;
		labelled.labels = vec!["first".to_owned(), "second".to_owned(), "third".to_owned()];
		// A torrent only another program labelled
		let foreign = state.torrent(&mock::hash(2)).ok_or("no torrent 2")?;
		foreign.labels = vec!["tv-example".to_owned()];
	}

	let refused = client.set_category(permit, &id(1), "", far()).await;
	let after_refusal = (
		rig.mock.writes().len(),
		rig.labels_of(1),
		category_of(&client.list(far()).await?, 1)?,
	);
	let foreign = category_of(&client.list(far()).await?, 2)?;
	client.set_category(permit, &id(2), "", far()).await?;
	let alone = (
		rig.labels_of(2),
		category_of(&client.list(far()).await?, 2)?,
	);
	// No name is kept back to mean "none": this one is a category like any other
	client
		.set_category(permit, &id(1), "octarr-no-category", far())
		.await?;
	let named = (
		rig.labels_of(1),
		category_of(&client.list(far()).await?, 1)?,
	);

	assert!(matches!(refused, Err(Error::Unsupported(_))), "{refused:?}");
	assert_eq!(
		after_refusal,
		(
			0,
			labels(&["first", "second", "third"]),
			Some("first".to_owned())
		)
	);
	assert_eq!(foreign.as_deref(), Some("tv-example"));
	// With no other label there is nothing that could read as the category afterwards
	assert_eq!(alone, (Vec::new(), None));
	assert_eq!(
		named,
		(
			labels(&["octarr-no-category", "second", "third"]),
			Some("octarr-no-category".to_owned())
		)
	);
	assert_eq!(rig.mock.writes().len(), 2);
	Ok(())
}

#[tokio::test]
async fn an_id_that_is_not_a_hash_is_refused_before_anything_is_sent() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(Options::default())?;
	let permit = &rig.permit;
	let two = format!("{},{}", mock::hash(1), mock::hash(2));
	let longer = format!("{}{}", mock::hash(1), &mock::hash(2)[..24]);
	let before = rig.mock.state().torrents.clone();

	let mut results = Vec::new();
	for text in [
		"recently_active",
		"recently-active",
		// The daemon's own number for a torrent
		"1",
		"17",
		"",
		"all",
		"*",
		two.as_str(),
		// A hash of the second version of the protocol, which Transmission does not have
		longer.as_str(),
		// The same hash in the other form a magnet link writes it in
		"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab",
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
		results.push(client.set_category(permit, &id, "example", far()).await);
		results.push(client.detail(&id, far()).await.map(drop));
	}

	assert_eq!(results.len(), 96);
	assert!(
		results
			.iter()
			.all(|result| matches!(result, Err(Error::Invalid(_)))),
		"{results:?}"
	);
	assert_eq!(rig.mock.requests().len(), 0);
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
		.await?;
	let written = rig.mock.writes().len();
	let two_links = format!("{}\n{}", magnet(901), magnet(902));
	let labelled = AddOptions {
		category: Some("one,two".to_owned()),
		..AddOptions::default()
	};
	let mut refused = Vec::new();
	for link in [
		two_links.as_str(),
		// The daemon would fetch the first and open the second from its own disk
		"http://tracker.example/file.torrent",
		"/example/watch/file.torrent",
		&mock::hash(903),
	] {
		refused.push(client.add_magnet(permit, link, &options, far()).await);
	}
	let comma = client
		.add_magnet(permit, &magnet(904), &labelled, far())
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
	// The daemon answers with the torrent it has already
	assert_eq!(twice.id, Some(id(900)));
	assert_eq!(from_magnet.state, TransferState::Paused);
	assert_eq!(from_magnet.category.as_deref(), Some("example"));
	assert_eq!(from_magnet.save_path.as_deref(), Some("/example/elsewhere"));
	assert_eq!(from_file.state, TransferState::Stalled);
	assert_eq!(from_file.save_path.as_deref(), Some("/example/downloads"));
	assert_eq!(
		refused,
		[
			Err(Error::Invalid("not one magnet link")),
			Err(Error::Invalid("not one magnet link")),
			Err(Error::Invalid("not one magnet link")),
			Err(Error::Invalid("not one magnet link"))
		]
	);
	assert!(matches!(comma, Err(Error::Invalid(_))));
	assert!(matches!(nzb, Err(Error::Unsupported(_))));
	assert_eq!((written, rig.mock.writes().len()), (3, 3));
	assert_eq!(list.len(), 18);
	let sent = rig.written();
	assert_eq!(
		sent[0],
		(
			"torrent_add".to_owned(),
			json!({
				"filename": magnet(900), "labels": ["example"],
				"download_dir": "/example/elsewhere", "paused": true,
			})
		)
	);
	assert_eq!(
		sent[1],
		(
			"torrent_add".to_owned(),
			json!({ "metainfo": BASE64.encode(file) })
		)
	);
	Ok(())
}

#[tokio::test]
async fn an_error_of_the_rpc_is_a_status_and_is_counted_as_one() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;
	let options = AddOptions {
		save_path: Some("not/absolute".to_owned()),
		..AddOptions::default()
	};

	let added = client
		.add_magnet(&rig.permit, &magnet(900), &options, far())
		.await;

	let audit = rig.connector.audit().snapshot();
	assert_eq!(
		added,
		Err(Error::Status {
			code: 400,
			body: "RPC error 3: path is not absolute: download directory path is not absolute"
				.to_owned(),
		})
	);
	assert_eq!(
		audit.count(|row| row.class == Class::Write && row.outcome == Outcome::Status),
		1
	);
	assert_eq!(audit.count(|row| row.class == Class::Write), 1);
	assert_eq!(rig.mock.state().torrents.len(), 16);
	// The daemon is there and said no: nothing for the breaker
	assert_eq!(client.health().breaker.consecutive_failures, 0);
	Ok(())
}

#[tokio::test]
async fn a_refused_password_is_auth_and_is_not_sent_again() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client_with_password("not-the-password", no_cache())?;

	let first = client.list(far()).await;
	let second = client.pause(&rig.permit, &id(1), far()).await;
	let status = client.status(far()).await;

	assert_eq!(first, Err(Error::Auth { code: 401 }));
	assert!(matches!(second, Err(Error::BreakerOpen { .. })));
	assert_eq!(status.error, Some(ErrorClass::BreakerOpen));
	assert_eq!(rig.mock.requests().len(), 1);
	assert!(
		rig.mock
			.requests()
			.iter()
			.all(|request| !request.authorized)
	);
	assert_eq!(rig.mock.writes(), []);
	assert_eq!(client.health().breaker.state, BreakerState::Open);
	assert!(client.health().breaker.refused_credential);
	Ok(())
}

#[tokio::test]
async fn a_daemon_without_a_password_is_asked_without_a_credential() -> TestResult {
	let rig = Rig::with(TransmissionState::example("", "")).await?;
	let settings = Transmission::settings(&rig.mock.url(), None)?;
	let client = Transmission::new(&rig.connector, "open", settings, no_cache());
	let colon = Transmission::settings(&rig.mock.url(), Some(("a:b", Secret::new(PASSWORD))))?;
	let unusable = Transmission::new(&rig.connector, "colon", colon, no_cache());

	let list = client.list(far()).await?;
	let refused = unusable.list(far()).await;

	assert_eq!(list.len(), 16);
	assert_eq!(client.id().to_string(), "transmission/open");
	// A user name with a colon cannot be written as a Basic credential
	assert!(matches!(refused, Err(Error::Invalid(_))));
	Ok(())
}

#[tokio::test]
async fn an_injected_401_is_auth_on_every_call() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::Unauthorized);

	let classes = rig.classes(&CALLS, Duration::from_secs(30)).await;

	assert_eq!(classes, [Some(ErrorClass::Auth); 8]);
	assert_eq!(rig.mock.requests().len(), 8);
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

/// Every call: Transmission answers each one with a body, the 409 that names the session id too.
#[tokio::test(start_paused = true)]
async fn an_injected_slow_body_is_cut_off_at_the_deadline() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock
		.inject("*", Fault::SlowBody(Duration::from_secs(60)));

	let classes = rig.classes(&CALLS, Duration::from_secs(5)).await;

	assert_eq!(classes, [Some(ErrorClass::Timeout); 8]);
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
	assert_eq!(list.len(), 17);
	Ok(())
}

/// Every answer of the RPC is JSON, an action's too, so every call fails.
#[tokio::test]
async fn injected_malformed_json_is_decode_on_every_call() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::MalformedJson);
	let client = rig.client(no_cache())?;

	let classes = rig.classes(&CALLS, Duration::from_secs(30)).await;
	let status = client.status(far()).await;

	assert_eq!(classes, [Some(ErrorClass::Decode); 8]);
	assert_eq!(status.error, Some(ErrorClass::Decode));
	assert!(status.reachable);
	assert_eq!(rig.mock.writes(), []);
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

	assert_eq!(list.len(), 16);
	assert!(
		list.iter()
			.all(|transfer| transfer.state == TransferState::Unknown)
	);
	assert!(list.iter().all(|transfer| {
		transfer.raw_state.starts_with("99") && transfer.raw_state.ends_with("+error_99")
	}));
	assert_eq!(detail.transfer.state, TransferState::Unknown);
	assert_eq!(
		detail
			.trackers
			.ok_or("no trackers")?
			.iter()
			.map(|tracker| tracker.status)
			.collect::<Vec<_>>(),
		[TrackerStatus::Unknown(99)]
	);
	assert_eq!(
		detail
			.files
			.iter()
			.map(|file| file.priority)
			.collect::<Vec<_>>(),
		[FilePriority::Unknown(99), FilePriority::Unknown(99)]
	);
	assert!(status.reachable);
	Ok(())
}

#[tokio::test]
async fn odd_values_do_not_fail_the_list() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;
	{
		let mut state = rig.mock.state();
		let odd = state.torrent(&mock::hash(1)).ok_or("no torrent 1")?;
		odd.percent_done = 1.5;
		odd.size_when_done = -1;
		odd.eta = -2;
		odd.upload_ratio = -1.0;
		odd.added_date = 0;
		odd.queue_position = -1;
		for (field, value) in [
			("status", Value::Null),
			("labels", Value::Null),
			("name", Value::Null),
			("download_dir", Value::Null),
			("a_field_from_the_future", json!({ "nested": [1, 2] })),
		] {
			odd.overrides.insert(field.to_owned(), value);
		}
		let endless = state.torrent(&mock::hash(9)).ok_or("no torrent 9")?;
		endless.upload_ratio = -2.0;
		endless.overrides.insert(
			"hash_string".to_owned(),
			json!(mock::hash(9).to_uppercase()),
		);
	}

	let list = client.list(far()).await?;

	let odd = find(&list, 1)?;
	assert!((odd.progress - 1.0).abs() < f64::EPSILON);
	assert_eq!(odd.size, 0);
	assert_eq!(odd.eta, None);
	assert_eq!(odd.ratio, None);
	assert_eq!(odd.added, None);
	assert_eq!(odd.queue_position, None);
	assert_eq!(odd.category, None);
	assert_eq!(odd.save_path, None);
	assert_eq!(odd.name, "");
	assert_eq!(odd.state, TransferState::Unknown);
	assert_eq!(odd.raw_state, "unknown");
	// The id is the hash in lower case, however the daemon writes it
	assert_eq!(find(&list, 9)?.ratio, None);
	assert_eq!(list.len(), 16);
	Ok(())
}

#[tokio::test]
async fn a_torrent_without_a_hash_fails_the_list() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;
	{
		let mut state = rig.mock.state();
		let nameless = state.torrent(&mock::hash(1)).ok_or("no torrent 1")?;
		nameless
			.overrides
			.insert("hash_string".to_owned(), json!(""));
	}

	let list = client.list(far()).await;

	assert!(matches!(list, Err(Error::Decode(_))), "{list:?}");
	Ok(())
}

#[tokio::test]
async fn the_probe_checks_both_versions_and_reads_what_the_client_can_do_again() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(Options::default())?;

	let first = client.probe(far()).await;
	let with_all = client.capabilities(far()).await?;
	{
		let mut state = rig.mock.state();
		state.version = "4.1.6 (0000000000)".to_owned();
		state.rpc_version = 17;
	}
	let unchecked = client.capabilities(far()).await?;
	let second = client.probe(far()).await;
	let with_less = client.capabilities(far()).await?;
	{
		let mut state = rig.mock.state();
		state.version = "5.0.0 (0000000000)".to_owned();
		state.rpc_version_semver = "7.0.0".to_owned();
	}
	let newer = client.probe(far()).await;

	assert_eq!(first.id.to_string(), "transmission/main");
	assert_eq!(first.version.as_deref(), Some("4.1.5 (004527f8d1)"));
	assert_eq!(first.contract, ContractStatus::Ok);
	assert!(with_all.sequential);
	assert!(unchecked.sequential);
	assert_eq!(second.version.as_deref(), Some("4.1.6 (0000000000)"));
	assert_eq!(second.contract, ContractStatus::Ok);
	assert!(!with_less.sequential);
	assert_eq!(
		newer.contract,
		ContractStatus::Drift(vec![
			Drift {
				what: "version".to_owned(),
				expected: "4.1 or later, below 5".to_owned(),
				found: "5.0.0 (0000000000)".to_owned(),
			},
			Drift {
				what: "RPC version".to_owned(),
				expected: "6 or later, below 7".to_owned(),
				found: "7.0.0".to_owned(),
			},
		])
	);
	assert_eq!(rig.mock.writes(), []);
	Ok(())
}

#[tokio::test]
async fn a_daemon_without_json_rpc_is_named_and_reported_as_drift() -> TestResult {
	let state = TransmissionState::example(USER, PASSWORD).before_json_rpc();
	let rig = Rig::with(state).await?;
	let client = rig.client(no_cache())?;

	let health = client.probe(far()).await;
	let list = client.list(far()).await;
	let status = client.status(far()).await;
	let paused = client.pause(&rig.permit, &id(1), far()).await;

	assert_eq!(health.version.as_deref(), Some("4.0.6 (38c164933e)"));
	assert_eq!(
		health.contract,
		ContractStatus::Drift(vec![
			Drift {
				what: "version".to_owned(),
				expected: "4.1 or later, below 5".to_owned(),
				found: "4.0.6 (38c164933e)".to_owned(),
			},
			Drift {
				what: "RPC version".to_owned(),
				expected: "6 or later, below 7".to_owned(),
				found: "5.3.0".to_owned(),
			},
		])
	);
	assert!(health.reachable);
	assert_eq!(list, Err(Error::Decode(NOT_JSON_RPC.to_owned())));
	assert!(status.reachable);
	assert_eq!(status.error, Some(ErrorClass::Decode));
	// The write is sent, and counted. A daemon from before 4.1 knows no method by these names,
	// so it carries nothing out
	assert_eq!(paused, Err(Error::Decode(NOT_JSON_RPC.to_owned())));
	assert_eq!(rig.mock.writes().len(), 1);
	assert_eq!(rig.connector.audit().snapshot().writes_sent(), 1);
	assert_eq!(rig.status_of(1), Some(mock::status::DOWNLOAD));
	Ok(())
}

#[tokio::test]
async fn no_error_or_debug_output_holds_the_password() -> TestResult {
	let rig = Rig::start().await?;
	let client = rig.client(no_cache())?;
	let login = Some((USER, Secret::new(PASSWORD)));
	let settings = Transmission::settings(&rig.mock.url(), login)?;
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
	// Neither as it is, nor in the form the header carries it in
	assert!(
		outputs
			.iter()
			.all(|output| !output.contains(PASSWORD) && !output.contains(&token())),
		"{outputs:?}"
	);
	// The requests did carry it: the mock saw the credential it asks for
	assert!(rig.mock.requests().iter().any(|request| request.authorized));
	Ok(())
}

/// Puts the mock into the states the conformance suite asks for.
struct MockFixture<'a> {
	mock: &'a MockTransmission,
	next: AtomicU32,
}

impl<'a> MockFixture<'a> {
	const fn new(mock: &'a MockTransmission) -> Self {
		Self {
			mock,
			next: AtomicU32::new(5000),
		}
	}
}

/// What the fixture puts on a transfer beside its category.
const BESIDE_THE_CATEGORY: [&str; 2] = ["kept-one", "kept-two"];

impl Fixture for MockFixture<'_> {
	fn transfer_in(&self, state: TransferState) -> BoxFuture<'_, Option<TransferId>> {
		let number = self.next.fetch_add(1, Ordering::Relaxed);
		let hash = mock::hash(number);
		let torrent =
			|status: i64| Torrent::new(&hash, &format!("Example Torrent {number}"), status);
		let torrent = match state {
			TransferState::Queued => torrent(mock::status::DOWNLOAD_WAIT),
			TransferState::Metadata => torrent(mock::status::DOWNLOAD).without_metadata(),
			TransferState::Downloading => torrent(mock::status::DOWNLOAD),
			TransferState::Stalled => torrent(mock::status::DOWNLOAD).without_peers(),
			TransferState::Checking => torrent(mock::status::CHECK),
			TransferState::Paused => torrent(mock::status::STOPPED),
			TransferState::Seeding => torrent(mock::status::SEED),
			TransferState::Completed => torrent(mock::status::STOPPED).finished(),
			TransferState::Error => torrent(mock::status::STOPPED)
				.with_error(mock::error::LOCAL_ERROR, "Permission denied"),
			TransferState::MissingFiles => {
				torrent(mock::status::STOPPED).with_error(mock::error::LOCAL_ERROR, NO_DATA_FOUND)
			}
			// Transmission does not say that it is moving a torrent, so no torrent reads so
			TransferState::Moving | TransferState::Unknown => return Box::pin(async { None }),
		};

		self.mock.state().add(torrent);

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
		// A label needs no registering
		Some("example".to_owned())
	}

	fn transfer_with_labels<'a>(&'a self, category: &'a str) -> BoxFuture<'a, Option<TransferId>> {
		let number = self.next.fetch_add(1, Ordering::Relaxed);
		let hash = mock::hash(number);
		// The category is the first label, and the others are what has to stay
		let labels = [&[category][..], &BESIDE_THE_CATEGORY[..]].concat();
		let torrent = Torrent::new(
			&hash,
			&format!("Example Torrent {number}"),
			mock::status::STOPPED,
		)
		.labelled(&labels);

		self.mock.state().add(torrent);

		Box::pin(async move { Some(TransferId::new(hash)) })
	}

	fn labels_kept<'a>(&'a self, id: &'a TransferId) -> BoxFuture<'a, Option<bool>> {
		let kept = self.mock.state().torrent(id.as_str()).map(|torrent| {
			BESIDE_THE_CATEGORY
				.iter()
				.all(|kept| torrent.labels.iter().any(|label| label == kept))
		});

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
	let rig = Rig::with(TransmissionState::new(USER, PASSWORD)).await?;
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
		.into_iter()
		.map(|check| (check.name, &check.verdict))
		.collect();
	assert_eq!(report.failures().len(), 0, "\n{report}");
	// The one state Transmission cannot be in, as far as its RPC tells
	assert_eq!(
		skipped,
		[(
			"a transfer being moved reads as moving",
			&Verdict::Skipped("the fixture cannot make a transfer that is Moving".to_owned())
		)],
		"\n{report}"
	);
	assert_eq!(report.passed().len(), 28, "\n{report}");
	// What the suite sent for the transfers it did not ask to change went nowhere: every write
	// named one hash
	assert!(rig.written().iter().all(|(method, params)| {
		method == "torrent_add" || params["ids"].as_array().is_some_and(|ids| ids.len() == 1)
	}));
	Ok(())
}

/// A run of the scope for real clients, here against the mock: the suite leaves out the states
/// no client reaches without peers, each by name and with its reason, and runs the rest.
#[tokio::test]
async fn a_run_for_a_real_client_names_the_checks_it_leaves_out() -> TestResult {
	let rig = Rig::with(TransmissionState::new(USER, PASSWORD)).await?;
	let client = rig.client(no_cache())?;
	let fixture = MockFixture::new(&rig.mock);
	let options = conformance::Options {
		scope: conformance::Scope::RealClient,
		..conformance::Options::default()
	};

	let report = conformance::run(&client, &fixture, &rig.permit, options).await;

	let skipped: Vec<&str> = report.skipped().iter().map(|check| check.name).collect();
	assert_eq!(report.failures().len(), 0, "\n{report}");
	assert_eq!(
		skipped,
		[
			"a queued transfer reads as queued",
			"a downloading transfer reads as downloading",
			"a transfer being checked reads as checking",
			"a transfer being moved reads as moving",
			"a transfer with an error reads as error",
			"a transfer without its files reads as missing_files",
			"clearing a category beside other labels leaves none or is refused",
		],
		"\n{report}"
	);
	assert_eq!(skipped, conformance::Scope::RealClient.left_out());
	assert_eq!(
		conformance::Scope::Everything.left_out(),
		Vec::<&str>::new()
	);
	assert!(report.skipped().iter().all(|check| matches!(
		&check.verdict,
		Verdict::Skipped(why) if why.starts_with("left out of a run against a real client: ")
	)));
	assert_eq!(report.passed().len(), 22, "\n{report}");
	// The report names them where a person reads it
	assert!(
		report.to_string().contains(
			"skipped  a downloading transfer reads as downloading: left out of a run against a real client: nothing downloads without a peer to download from"
		),
		"\n{report}"
	);
	Ok(())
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
		.filter_map(|request| serde_json::from_slice::<Value>(&request.body).ok())
		.filter(|body| body["method"] == "torrent_add")
		.filter_map(|body| body["params"]["filename"].as_str().map(str::to_owned))
		.collect();

	assert_eq!(links, [expected]);
	assert!(added.id.is_some());
	assert_eq!(
		refusals,
		[
			Some(Error::Invalid("a magnet link that can't be decoded")),
			Some(Error::Invalid("not one magnet link")),
		]
	);
	Ok(())
}
