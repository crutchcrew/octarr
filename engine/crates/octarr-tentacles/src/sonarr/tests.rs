//! The Sonarr tentacle against the mock Sonarr.
//!
//! Like the HTTP layer's tests, only the tests about time run on the paused clock.

use std::time::Duration;

use octarr_mocks::Fault;
use octarr_mocks::sonarr::{self as mock, MockSonarr, SonarrState};
use serde_json::json;

use super::*;
use crate::breaker::BreakerState;
use crate::contract::ContractStatus;
use crate::http::{Class, ErrorClass};
use crate::settings_write;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The API key of every mock. The redaction test searches for it.
const KEY: &str = "s0narr-key-41c7e2a9d05b";

/// Every read the tentacle has, by name.
const READS: [&str; 10] = [
	"system_status",
	"series",
	"episodes",
	"episode_files",
	"queue",
	"wanted_missing",
	"quality_profiles",
	"commands",
	"command",
	"media_management",
];

fn far() -> Instant {
	Instant::now() + Duration::from_secs(30)
}

/// Options that keep nothing, so a test sees each change of the mock at once.
fn no_cache() -> Options {
	Options {
		queue_ttl: Duration::ZERO,
		library_ttl: Duration::ZERO,
		walk: Walk::default(),
	}
}

struct Rig {
	mock: MockSonarr,
	connector: Connector,
}

impl Rig {
	async fn start() -> Result<Self, Box<dyn std::error::Error>> {
		Ok(Self {
			mock: mock::start(SonarrState::example(KEY)).await?,
			connector: Connector::new()?,
		})
	}

	fn sonarr(&self, options: Options) -> Result<Sonarr, Error> {
		self.sonarr_with_key(KEY, options)
	}

	fn sonarr_with_key(&self, key: &str, options: Options) -> Result<Sonarr, Error> {
		let settings = Sonarr::settings(&self.mock.url(), Secret::new(key))?;

		Ok(Sonarr::new(&self.connector, "main", settings, options))
	}

	/// Runs the read called `name` on a tentacle of its own, so one read's failure cannot open
	/// the breaker for the next.
	async fn read(&self, name: &str, deadline: Instant) -> Result<(), Error> {
		let sonarr = self.sonarr(no_cache())?;

		match name {
			"system_status" => sonarr.system_status(deadline).await.map(drop),
			"series" => sonarr.series(deadline).await.map(drop),
			"episodes" => sonarr.episodes(1, deadline).await.map(drop),
			"episode_files" => sonarr.episode_files(1, deadline).await.map(drop),
			"queue" => sonarr.queue(deadline).await.map(drop),
			"wanted_missing" => sonarr.wanted_missing(deadline).await.map(drop),
			"quality_profiles" => sonarr.quality_profiles(deadline).await.map(drop),
			"commands" => sonarr.commands(deadline).await.map(drop),
			"command" => sonarr.command(1, deadline).await.map(drop),
			"media_management" => sonarr.media_management(deadline).await.map(drop),
			_ => Err(Error::Invalid("no such read")),
		}
	}

	/// The class of error each read ends in, or `None` for a read that succeeds.
	async fn classes(&self, deadline: Duration) -> Result<Vec<Option<ErrorClass>>, Error> {
		let mut classes = Vec::new();

		for name in READS {
			let result = self.read(name, Instant::now() + deadline).await;

			classes.push(result.err().map(|error| error.class()));
		}

		Ok(classes)
	}
}

#[tokio::test]
async fn reads_the_library() -> TestResult {
	let rig = Rig::start().await?;
	let sonarr = rig.sonarr(Options::default())?;

	let status = sonarr.system_status(far()).await?;
	let series = sonarr.series(far()).await?;
	let episodes = sonarr.episodes(1, far()).await?;
	let files = sonarr.episode_files(1, far()).await?;
	let profiles = sonarr.quality_profiles(far()).await?;

	assert_eq!(status.version, "4.0.15.2941");
	assert_eq!(status.app_name.as_deref(), Some("Sonarr"));
	assert!(status.start_time.is_some());
	assert_eq!(
		series
			.iter()
			.map(|series| series.title.as_str())
			.collect::<Vec<_>>(),
		["Example Show", "Another Example Show"]
	);
	assert_eq!(series[0].status, SeriesStatus::Continuing);
	assert_eq!(series[0].series_type, SeriesType::Standard);
	assert!(series[0].monitored);
	assert_ne!(series[0].seasons, []);
	assert_eq!(
		episodes
			.iter()
			.map(|episode| episode.id)
			.collect::<Vec<_>>(),
		[101, 102]
	);
	assert_eq!(
		episodes
			.iter()
			.map(|episode| episode.has_file)
			.collect::<Vec<_>>(),
		[true, false]
	);
	assert_eq!(episodes[0].episode_file_id, 501);
	assert_eq!(files.iter().map(|file| file.id).collect::<Vec<_>>(), [501]);
	assert!(files[0].size > 0);
	assert!(files[0].media_info.is_some());
	assert_eq!(profiles[0].name.as_deref(), Some("Example Profile"));
	assert_eq!(profiles[0].items.len(), 2);
	Ok(())
}

#[tokio::test]
async fn reads_the_queue_with_the_downloads_sonarr_could_not_match() -> TestResult {
	let rig = Rig::start().await?;
	let sonarr = rig.sonarr(Options::default())?;

	let queue = sonarr.queue(far()).await?;

	let blocked = queue
		.records
		.iter()
		.find(|item| item.id == 3)
		.ok_or("no item 3")?;
	let unmatched = queue
		.records
		.iter()
		.find(|item| item.id == 4)
		.ok_or("no item 4")?;
	assert!(!queue.shift_seen);
	assert_eq!(queue.records.len(), 4);
	assert_eq!(queue.records[0].status, QueueStatus::Downloading);
	assert_eq!(queue.records[0].protocol, DownloadProtocol::Torrent);
	assert_eq!(queue.records[0].series_id, Some(1));
	assert!(queue.records[0].added.is_some());
	assert_eq!(blocked.status, QueueStatus::Completed);
	assert_eq!(
		blocked.tracked_download_status,
		TrackedDownloadStatus::Warning
	);
	assert_eq!(
		blocked.tracked_download_state,
		TrackedDownloadState::ImportBlocked
	);
	assert_eq!(blocked.status_messages[0].messages.len(), 1);
	assert_eq!(unmatched.series_id, None);
	assert_eq!(
		unmatched.tracked_download_state,
		TrackedDownloadState::FailedPending
	);
	assert!(unmatched.error_message.is_some());
	assert!(
		rig.mock
			.requests_to("/api/v3/queue")
			.iter()
			.all(|request| request.query.contains("includeUnknownSeriesItems=true"))
	);
	Ok(())
}

#[tokio::test]
async fn reads_missing_episodes_and_commands() -> TestResult {
	let rig = Rig::start().await?;
	let sonarr = rig.sonarr(Options::default())?;

	let missing = sonarr.wanted_missing(far()).await?;
	let commands = sonarr.commands(far()).await?;
	let running = sonarr.command(2, far()).await?;
	let gone = sonarr.command(99, far()).await;

	assert!(!missing.shift_seen);
	assert_eq!(
		missing
			.records
			.iter()
			.map(|episode| episode.id)
			.collect::<Vec<_>>(),
		[102, 202]
	);
	assert_eq!(commands.len(), 2);
	assert_eq!(commands[0].status, CommandStatus::Completed);
	assert_eq!(commands[0].trigger, CommandTrigger::Scheduled);
	assert!(commands[0].ended.is_some());
	assert_eq!(running.status, CommandStatus::Started);
	assert_eq!(running.result, CommandResult::Unknown("unknown".to_owned()));
	assert_eq!(running.ended, None);
	assert!(matches!(gone, Err(Error::Status { code: 404, .. })));
	Ok(())
}

#[tokio::test]
async fn reads_where_a_deleted_file_goes() -> TestResult {
	let rig = Rig::start().await?;
	let sonarr = rig.sonarr(Options::default())?;

	let kept = sonarr.media_management(far()).await?;
	rig.mock.state().media_management["recycleBin"] = json!("");
	rig.mock.state().media_management["autoUnmonitorPreviouslyDownloadedEpisodes"] = json!(true);
	let gone = sonarr.media_management(far()).await?;
	rig.mock.state().media_management = json!({ "id": 1, "recycleBin": null });
	let bare = sonarr.media_management(far()).await?;

	assert_eq!(kept.recycle_bin.as_deref(), Some("/example/recycle"));
	assert_eq!(kept.recycle_bin_cleanup_days, 7);
	assert!(!kept.auto_unmonitor_previously_downloaded_episodes);
	assert!(kept.copy_using_hardlinks);
	assert_eq!(kept.minimum_free_space_when_importing, 100);
	assert_eq!(gone.recycle_bin.as_deref(), Some(""));
	assert!(gone.auto_unmonitor_previously_downloaded_episodes);
	assert_eq!(bare.recycle_bin, None);
	assert_eq!(bare.recycle_bin_cleanup_days, 0);
	assert_eq!(
		rig.mock.requests_to("/api/v3/config/mediamanagement").len(),
		3
	);
	Ok(())
}

#[tokio::test]
async fn every_read_sends_the_key_and_none_writes() -> TestResult {
	let rig = Rig::start().await?;

	for name in READS {
		rig.read(name, far()).await?;
	}

	let requests = rig.mock.requests();
	let audit = rig.connector.audit().snapshot();
	assert!(requests.len() >= READS.len());
	assert!(
		requests
			.iter()
			.all(|request| request.authorized && request.method == "GET")
	);
	assert_eq!(rig.mock.writes(), []);
	assert_eq!(audit.writes_sent(), 0);
	assert!(audit.rows.iter().all(|row| row.class == Class::Read));
	assert_eq!(audit.requests_sent(), u64::try_from(requests.len())?);
	Ok(())
}

#[tokio::test]
async fn callers_inside_the_freshness_window_share_one_request() -> TestResult {
	let rig = Rig::start().await?;
	let sonarr = rig.sonarr(Options::default())?;

	let (first, second) = tokio::join!(sonarr.series(far()), sonarr.series(far()));
	let third = sonarr.series(far()).await?;
	let (one, other) = tokio::join!(sonarr.episodes(1, far()), sonarr.episodes(2, far()));

	assert!(Arc::ptr_eq(&first?, &second?));
	assert_eq!(third.len(), 2);
	assert_eq!(rig.mock.requests_to("/api/v3/series").len(), 1);
	assert_eq!(one?.len(), 2);
	assert_eq!(other?.len(), 2);
	assert_eq!(rig.mock.requests_to("/api/v3/episode").len(), 2);
	Ok(())
}

#[tokio::test]
async fn a_refused_key_is_auth_and_is_not_sent_again() -> TestResult {
	let rig = Rig::start().await?;
	let sonarr = rig.sonarr_with_key("not-the-key", no_cache())?;

	let first = sonarr.series(far()).await;
	let second = sonarr.series(far()).await;

	assert_eq!(first, Err(Error::Auth { code: 401 }));
	assert!(matches!(second, Err(Error::BreakerOpen { .. })));
	assert_eq!(rig.mock.requests().len(), 1);
	assert_eq!(sonarr.health().breaker.state, BreakerState::Open);
	assert!(sonarr.health().breaker.refused_credential);
	Ok(())
}

#[tokio::test]
async fn an_injected_401_is_auth_on_every_read() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::Unauthorized);

	let classes = rig.classes(Duration::from_secs(30)).await?;

	assert_eq!(classes, [Some(ErrorClass::Auth); 10]);
	Ok(())
}

#[tokio::test]
async fn an_injected_5xx_is_status_on_every_read() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::ServerError(503));

	let classes = rig.classes(Duration::from_secs(30)).await?;
	let one = rig.read("queue", far()).await;

	assert_eq!(classes, [Some(ErrorClass::Status); 10]);
	assert!(matches!(one, Err(Error::Status { code: 503, .. })));
	Ok(())
}

#[tokio::test]
async fn an_injected_reset_is_reset_on_every_read() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::Reset);

	let classes = rig.classes(Duration::from_secs(30)).await?;

	assert_eq!(classes, [Some(ErrorClass::Reset); 10]);
	Ok(())
}

#[tokio::test]
async fn injected_malformed_json_is_decode_on_every_read() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::MalformedJson);

	let classes = rig.classes(Duration::from_secs(30)).await?;

	assert_eq!(classes, [Some(ErrorClass::Decode); 10]);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_injected_timeout_is_timeout_on_every_read_at_the_deadline() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::Timeout);
	let started = Instant::now();

	let classes = rig.classes(Duration::from_secs(5)).await?;

	assert_eq!(classes, [Some(ErrorClass::Timeout); 10]);
	assert_eq!(started.elapsed(), Duration::from_secs(50));
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_injected_slow_body_is_cut_off_at_the_deadline() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock
		.inject("*", Fault::SlowBody(Duration::from_secs(60)));

	let classes = rig.classes(Duration::from_secs(5)).await?;

	assert_eq!(classes, [Some(ErrorClass::Timeout); 10]);
	Ok(())
}

#[tokio::test]
async fn an_injected_slow_body_that_arrives_in_time_is_read_whole() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::SlowBody(Duration::ZERO));
	let sonarr = rig.sonarr(no_cache())?;

	let classes = rig.classes(Duration::from_secs(30)).await?;
	let queue = sonarr.queue(far()).await?;

	assert_eq!(classes, [None; 10]);
	assert_eq!(queue.records.len(), 4);
	Ok(())
}

#[tokio::test]
async fn an_injected_unknown_enum_value_reads_as_unknown() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::UnknownEnum);
	let sonarr = rig.sonarr(no_cache())?;
	let future = "valueFromTheFuture".to_owned();

	let classes = rig.classes(Duration::from_secs(30)).await?;
	let series = sonarr.series(far()).await?;
	let queue = sonarr.queue(far()).await?;
	let command = sonarr.command(1, far()).await?;

	assert_eq!(classes, [None; 10]);
	assert_eq!(series[0].status, SeriesStatus::Unknown(future.clone()));
	assert_eq!(series[0].series_type, SeriesType::Unknown(future.clone()));
	assert_eq!(queue.records.len(), 4);
	assert_eq!(
		queue.records[0].status,
		QueueStatus::Unknown(future.clone())
	);
	assert_eq!(
		queue.records[0].tracked_download_state.as_str(),
		"valueFromTheFuture"
	);
	assert_eq!(
		queue.records[0].tracked_download_status.as_str(),
		"valueFromTheFuture"
	);
	assert_eq!(
		queue.records[0].protocol,
		DownloadProtocol::Unknown(future.clone())
	);
	assert_eq!(command.status, CommandStatus::Unknown(future.clone()));
	assert_eq!(command.trigger, CommandTrigger::Unknown(future));
	Ok(())
}

#[tokio::test]
async fn odd_records_do_not_fail_a_list() -> TestResult {
	let rig = Rig::start().await?;
	let sonarr = rig.sonarr(no_cache())?;
	rig.mock.state().series.push(json!({
		"id": 3,
		"title": null,
		"seasons": null,
		"added": "0001-01-01T00:00:00",
		"firstAired": "",
		"statistics": null,
		"aFieldFromTheFuture": { "nested": [1, 2, 3] },
	}));
	rig.mock
		.state()
		.queue
		.push(json!({ "id": 5, "statusMessages": null, "size": 12 }));

	let series = sonarr.series(far()).await?;
	let queue = sonarr.queue(far()).await?;

	let odd = series
		.iter()
		.find(|series| series.id == 3)
		.ok_or("no series 3")?;
	let bare = queue
		.records
		.iter()
		.find(|item| item.id == 5)
		.ok_or("no item 5")?;
	assert_eq!(odd.title, "");
	assert_eq!(odd.seasons, []);
	assert_eq!(odd.added, None);
	assert_eq!(odd.first_aired, None);
	assert_eq!(odd.status, SeriesStatus::default());
	assert_eq!(bare.status_messages, []);
	assert_eq!(bare.series_id, None);
	assert_eq!(bare.title, None);
	Ok(())
}

/// A walk of the example queue in pages of two.
fn small_pages() -> Options {
	Options {
		walk: Walk {
			page_size: 2,
			max_walks: 3,
			max_pages: 10,
		},
		..no_cache()
	}
}

#[tokio::test]
async fn a_queue_that_moves_between_two_pages_is_read_again_and_is_whole() -> TestResult {
	let rig = Rig::start().await?;
	let sonarr = rig.sonarr(small_pages())?;
	rig.mock
		.inject_times("/api/v3/queue", Fault::ReorderPages, 2);

	let queue = sonarr.queue(far()).await?;

	let mut ids: Vec<i64> = queue.records.iter().map(|item| item.id).collect();
	ids.sort_unstable();
	assert!(!queue.shift_seen);
	assert_eq!(queue.walks, 2);
	assert_eq!(ids, [1, 2, 3, 4]);
	assert_eq!(rig.mock.requests_to("/api/v3/queue").len(), 4);
	Ok(())
}

#[tokio::test]
async fn a_queue_that_never_holds_still_is_returned_and_flagged() -> TestResult {
	let rig = Rig::start().await?;
	let sonarr = rig.sonarr(small_pages())?;
	rig.mock.inject("/api/v3/queue", Fault::ReorderPages);

	let queue = sonarr.queue(far()).await?;

	assert!(queue.shift_seen);
	assert_eq!(queue.walks, 3);
	assert_ne!(queue.records, []);
	assert_eq!(rig.mock.requests_to("/api/v3/queue").len(), 6);
	Ok(())
}

#[tokio::test]
async fn the_queue_read_now_sees_a_row_the_kept_read_does_not() -> TestResult {
	let rig = Rig::start().await?;
	let sonarr = rig.sonarr(Options {
		queue_ttl: Duration::from_secs(60),
		..no_cache()
	})?;
	let download = "D0WNL0AD00000000000000000000000000000042";

	let before = sonarr.queue_rows(download, far()).await?;
	rig.mock
		.state()
		.queue
		.push(json!({ "id": 42, "downloadId": download, "size": 12 }));
	let kept = sonarr.queue_rows(download, far()).await?;
	let now = sonarr.queue_rows_now(download, far()).await?;

	assert_eq!(before, []);
	assert_eq!(kept, []);
	assert!(!now.shift_seen);
	assert_eq!(
		now.records.iter().map(|row| row.id).collect::<Vec<_>>(),
		[42]
	);
	Ok(())
}

#[tokio::test]
async fn the_queue_read_now_says_when_it_saw_the_queue_shift() -> TestResult {
	let rig = Rig::start().await?;
	let sonarr = rig.sonarr(small_pages())?;
	rig.mock.inject("/api/v3/queue", Fault::ReorderPages);

	let now = sonarr
		.queue_rows_now("D0WNL0AD00000000000000000000000000000042", far())
		.await?;

	assert!(now.shift_seen);
	Ok(())
}

#[tokio::test]
async fn the_probe_reads_the_version_and_checks_it_again_when_it_changes() -> TestResult {
	let rig = Rig::start().await?;
	let sonarr = rig.sonarr(no_cache())?;
	let before = sonarr.health();

	let first = sonarr.probe(far()).await;
	let after_first = rig.mock.requests_to("/api/v3/system/status").len();
	let same = sonarr.probe(far()).await;
	let after_same = rig.mock.requests_to("/api/v3/system/status").len();
	rig.mock.state().version = "5.0.0.3100".to_owned();
	let newer = sonarr.probe(far()).await;
	rig.mock.state().version = "4.0.16.2950".to_owned();
	let back = sonarr.probe(far()).await;

	assert_eq!(before.version, None);
	assert_eq!(before.contract, ContractStatus::Unknown);
	assert!(!before.reachable);
	assert_eq!(first.id.to_string(), "sonarr/main");
	assert_eq!(first.version.as_deref(), Some("4.0.15.2941"));
	assert_eq!(first.contract, ContractStatus::Ok);
	assert!(first.reachable);
	assert!(first.last_success.is_some());
	assert_eq!(after_first, 2);
	assert_eq!(same.contract, ContractStatus::Ok);
	assert_eq!(after_same, 3);
	assert_eq!(newer.version.as_deref(), Some("5.0.0.3100"));
	assert_eq!(
		newer.contract,
		ContractStatus::Drift(vec![Drift {
			what: "version".to_owned(),
			expected: "3 or later, below 5".to_owned(),
			found: "5.0.0.3100".to_owned(),
		}])
	);
	assert_eq!(back.version.as_deref(), Some("4.0.16.2950"));
	assert_eq!(back.contract, ContractStatus::Ok);
	Ok(())
}

#[tokio::test]
async fn the_probe_of_an_app_that_fails_shows_in_the_health() -> TestResult {
	let rig = Rig::start().await?;
	let sonarr = rig.sonarr(no_cache())?;
	rig.mock.inject("*", Fault::ServerError(500));

	let failing = sonarr.probe(far()).await;
	rig.mock.clear_faults();
	let working = sonarr.probe(far()).await;

	assert_eq!(failing.contract, ContractStatus::Unknown);
	assert_eq!(failing.version, None);
	assert!(failing.reachable);
	assert_eq!(
		failing.last_error.map(|error| error.class),
		Some(ErrorClass::Status)
	);
	assert_eq!(failing.breaker.consecutive_failures, 1);
	assert_eq!(working.contract, ContractStatus::Ok);
	assert_eq!(working.breaker.consecutive_failures, 0);
	Ok(())
}

#[tokio::test]
async fn no_error_or_debug_output_holds_the_key() -> TestResult {
	let rig = Rig::start().await?;
	let sonarr = rig.sonarr(no_cache())?;
	let settings = Sonarr::settings(&rig.mock.url(), Secret::new(KEY))?;
	let mut outputs = vec![format!("{sonarr:?}"), format!("{settings:?}")];

	for fault in [
		Fault::Unauthorized,
		Fault::ServerError(502),
		Fault::Reset,
		Fault::MalformedJson,
	] {
		rig.mock.clear_faults();
		rig.mock.inject("*", fault);

		for name in READS {
			if let Err(error) = rig.read(name, far()).await {
				outputs.push(format!("{error} {error:?}"));
			}
		}
	}

	outputs.push(format!("{:?}", sonarr.health()));
	outputs.push(format!("{:?}", rig.connector.audit().snapshot()));
	assert_eq!(outputs.len(), 4 + 4 * READS.len());
	assert!(
		outputs.iter().all(|output| !output.contains(KEY)),
		"{outputs:?}"
	);
	Ok(())
}

/// The poller asks on the paused clock. A poll can meet its timeout before the mock's answer
/// arrives, which only shows as one more change, so the test waits for the change it wants.
#[tokio::test(start_paused = true)]
async fn watching_the_queue_reports_a_new_item_and_stops_asking_when_dropped() -> TestResult {
	let rig = Rig::start().await?;
	let sonarr = rig.sonarr(no_cache())?;
	let mut watch = sonarr.watch_queue(Duration::from_secs(10));
	let mut seen = 0;

	for round in 0..50 {
		watch.changed().await;
		seen = watch.latest().value.map_or(0, |queue| queue.records.len());

		if seen == 4 && round < 49 {
			rig.mock.state().queue.push(mock::queue_item(
				9,
				Some(1),
				Some(101),
				"Example Show S01E01",
			));
		}

		if seen == 5 {
			break;
		}
	}

	drop(watch);
	rig.mock.forget_requests();
	tokio::time::sleep(Duration::from_secs(600)).await;

	assert_eq!(seen, 5);
	assert_eq!(rig.mock.requests(), []);
	Ok(())
}

/// A permit as the kernel binds one: one operation, at the tentacle's instance, at one target.
fn permit_for(operation: &str, target: octarr_core::actions::Target) -> WritePermit {
	WritePermit::for_tests_of(operation, "main", target, 1)
}

#[tokio::test]
async fn a_queue_row_leaves_with_every_flag_sent_as_asked() -> TestResult {
	let rig = Rig::start().await?;
	let sonarr = rig.sonarr(no_cache())?;
	let removal = Removal {
		remove_from_client: true,
		blocklist: true,
		skip_redownload: true,
		change_category: false,
	};

	sonarr
		.remove_from_queue(
			&permit_for(operation::REMOVE_FROM_QUEUE, queue_row_target(1)),
			1,
			removal,
			far(),
		)
		.await?;

	let writes = rig.mock.writes();
	let removed = rig.mock.state().removed.clone();
	assert_eq!(writes.len(), 1);
	assert_eq!(
		writes
			.first()
			.map(|write| (write.method.as_str(), write.path.as_str())),
		Some(("DELETE", "/api/v3/queue/1"))
	);
	assert_eq!(
		writes.first().map(|write| write.query.clone()),
		Some(
			"removeFromClient=true&blocklist=true&skipRedownload=true&changeCategory=false"
				.to_owned()
		)
	);
	let flags = removed.first().map(|row| {
		(
			row["id"].clone(),
			row["removeFromClient"].clone(),
			row["blocklist"].clone(),
			row["skipRedownload"].clone(),
			row["changeCategory"].clone(),
		)
	});
	assert_eq!(removed.len(), 1);
	assert_eq!(
		flags,
		Some((
			json!(1),
			json!(true),
			json!(true),
			json!(true),
			json!(false)
		))
	);
	assert!(
		sonarr
			.queue(far())
			.await?
			.records
			.iter()
			.all(|row| row.id != 1)
	);
	Ok(())
}

#[tokio::test]
async fn a_permit_for_one_row_removes_no_other_and_sends_nothing() -> TestResult {
	let rig = Rig::start().await?;
	let sonarr = rig.sonarr(no_cache())?;
	let permit = permit_for(operation::REMOVE_FROM_QUEUE, queue_row_target(1));

	let other = sonarr
		.remove_from_queue(&permit, 2, Removal::default(), far())
		.await;
	let grab = sonarr.grab(&permit, 1, "guid-1", far()).await;

	assert!(matches!(other, Err(Error::Invalid(_))), "{other:?}");
	assert!(matches!(grab, Err(Error::Invalid(_))), "{grab:?}");
	assert_eq!(rig.mock.writes(), []);
	assert_eq!(permit.remaining(), 1);
	Ok(())
}

#[tokio::test]
async fn a_release_a_search_found_is_grabbed_by_its_digest() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.state().releases = vec![
		mock::release("guid-pack", 3, "Example Show S01 1080p", Some(1), &[]),
		mock::release("guid-one", 3, "Example Show S01E02 1080p", Some(1), &[2]),
	];
	let sonarr = rig.sonarr(no_cache())?;

	let found = sonarr.releases_for_season(1, 1, far()).await?;
	let pack = found
		.iter()
		.find(|release| release.full_season)
		.ok_or("no pack")?;
	let permit = permit_for(operation::GRAB, pack.target());
	let wrong = sonarr.grab(&permit, 3, "guid-one", far()).await;
	sonarr
		.grab(&permit, pack.indexer_id, &pack.guid, far())
		.await?;

	assert_eq!(found.len(), 2);
	assert!(matches!(wrong, Err(Error::Invalid(_))), "{wrong:?}");
	assert_eq!(rig.mock.state().grabbed.len(), 1);
	assert_eq!(
		rig.mock.state().grabbed[0]["guid"],
		json!("guid-pack"),
		"only the release the permit names was grabbed"
	);
	assert_eq!(pack.target(), release_target(3, "guid-pack"));
	assert_eq!(pack.target().id.len(), 64);
	Ok(())
}

#[tokio::test]
async fn a_season_is_monitored_with_its_episodes_and_nothing_else_changes() -> TestResult {
	let rig = Rig::start().await?;
	{
		let mut state = rig.mock.state();
		if let Some(seasons) = state.series[0]["seasons"].as_array_mut() {
			seasons.push(json!({ "seasonNumber": 2, "monitored": false }));
		}
		let mut unmonitored = mock::episode(103, 1, 2, 1, None);
		unmonitored["monitored"] = json!(false);
		state.episodes.push(unmonitored);
	}
	let sonarr = rig.sonarr(no_cache())?;

	let refused = sonarr
		.monitor_season(
			&permit_for(operation::MONITOR_SEASON, season_target(1, 1)),
			1,
			2,
			far(),
		)
		.await;
	sonarr
		.monitor_season(
			&permit_for(operation::MONITOR_SEASON, season_target(1, 2)),
			1,
			2,
			far(),
		)
		.await?;

	let series = sonarr.series(far()).await?;
	let season = series
		.iter()
		.find(|series| series.id == 1)
		.and_then(|series| {
			series
				.seasons
				.iter()
				.find(|season| season.season_number == 2)
		})
		.map(|season| season.monitored);
	let episodes = sonarr.episodes(1, far()).await?;

	assert!(matches!(refused, Err(Error::Invalid(_))), "{refused:?}");
	assert_eq!(season, Some(true));
	assert!(
		episodes
			.iter()
			.any(|episode| episode.id == 103 && episode.monitored)
	);
	assert_eq!(
		rig.mock
			.writes()
			.iter()
			.map(|write| (write.method.clone(), write.path.clone()))
			.collect::<Vec<_>>(),
		[("PUT".to_owned(), "/api/v3/series/1".to_owned())]
	);
	Ok(())
}

#[tokio::test]
async fn writes_only_what_the_permit_names_and_keeps_the_download() -> TestResult {
	use octarr_core::actions::{Target, WritePermit};

	let rig = Rig::start().await?;
	let download = format!("{:040X}", 7);
	{
		let mut state = rig.mock.state();
		state
			.queue
			.push(mock::queue_item(7, Some(1), Some(11), "Example.Show.S01"));
		state.manual_import.push(json!({
			"path": "/example/downloads/Example.Show.S01/one.mkv",
			"relativePath": "one.mkv",
			"size": 900,
			"series": { "id": 1 },
			"episodes": [{ "id": 11 }],
			"quality": { "quality": { "id": 3, "name": "WEBDL-1080p" } },
			"languages": [{ "id": 1, "name": "English" }],
			"downloadId": download,
			"rejections": [{ "reason": "Unable to parse file", "type": "permanent" }],
		}));
	}
	let sonarr = rig.sonarr(no_cache())?;
	let candidates = sonarr
		.manual_import_candidates(&download.to_lowercase(), far())
		.await?;
	let file = ImportFile {
		path: candidates[0].path.clone(),
		series_id: 1,
		episode_ids: vec![11],
		quality: candidates[0].quality.clone(),
		languages: candidates[0].languages.clone(),
		release_group: None,
	};
	let target = Target::new(target::DOWNLOAD, download.clone());
	let import = WritePermit::for_tests_of(operation::MANUAL_IMPORT, "main", target.clone(), 1);
	let release = WritePermit::for_tests_of(operation::RELEASE, "main", target, 1);

	let command = sonarr
		.manual_import(&import, &download, &[file], ImportMode::Copy, far())
		.await?;
	// The import's permit is spent, and a release's permit sends no import
	let again = sonarr
		.manual_import(&import, &download, &[], ImportMode::Copy, far())
		.await
		.err();
	sonarr.release(&release, &download, 7, true, far()).await?;
	let elsewhere = sonarr
		.release(&release, &download, 7, true, far())
		.await
		.err();
	let state = rig.mock.state();

	assert_eq!(candidates.len(), 1);
	assert_eq!(
		candidates[0].rejections[0].reason.as_deref(),
		Some("Unable to parse file")
	);
	assert_eq!(command.name.as_deref(), Some("ManualImport"));
	assert!(again.is_some());
	assert!(elsewhere.is_some());
	assert!(state.queue.iter().all(|row| row["id"] != 7));
	assert_eq!(state.removed[0]["removeFromClient"], json!(false));
	assert_eq!(state.removed[0]["blocklist"], json!(true));
	Ok(())
}

#[tokio::test]
async fn the_parser_says_which_series_and_episodes_a_name_is() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.state().parsed.insert(
		"reel one.mkv".to_owned(),
		json!({ "series": { "id": 1 }, "episodes": [{ "id": 11 }, { "id": 12 }] }),
	);
	let sonarr = rig.sonarr(no_cache())?;

	let known = sonarr.parse("reel one.mkv", far()).await?;
	let unknown = sonarr.parse("nothing.mkv", far()).await?;

	assert_eq!(known.series.map(|series| series.id), Some(1));
	assert_eq!(
		known
			.episodes
			.iter()
			.map(|episode| episode.id)
			.collect::<Vec<_>>(),
		[11, 12]
	);
	assert_eq!(unknown, super::ParsedName::default());
	Ok(())
}

fn permit(operation: &str, kind: &str, id: &str) -> octarr_core::actions::WritePermit {
	octarr_core::actions::WritePermit::for_tests_of(
		operation,
		"main",
		octarr_core::actions::Target::new(kind, id),
		1,
	)
}

#[tokio::test]
async fn reads_the_settings_as_the_app_writes_them() -> TestResult {
	let rig = Rig::start().await?;
	let app = rig.sonarr(no_cache())?;

	let indexers = app.indexers_raw(far()).await?;
	let config = app.config_raw(ConfigSection::DownloadClient, far()).await?;
	let profiles = app.quality_profiles_raw(far()).await?;

	assert_eq!(indexers.len(), 2);
	assert_eq!(indexers[0]["name"], json!("Example Indexer"));
	assert_eq!(config["enableCompletedDownloadHandling"], json!(true));
	assert_eq!(profiles.len(), 1);
	assert_eq!(app.notifications_raw(far()).await?.len(), 0);
	assert_eq!(app.tags_raw(far()).await?.len(), 0);
	assert_eq!(app.release_profiles_raw(far()).await?.len(), 0);
	assert_eq!(rig.mock.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn sets_a_config_section() -> TestResult {
	let rig = Rig::start().await?;
	let app = rig.sonarr(no_cache())?;
	let mut config = app
		.config_raw(ConfigSection::MediaManagement, far())
		.await?;
	config["recycleBinCleanupDays"] = json!(30);
	let permit = permit(
		settings_write::operation::SET_CONFIG,
		settings_write::target::CONFIG,
		"mediamanagement",
	);

	app.set_config(&permit, ConfigSection::MediaManagement, &config, far())
		.await?;

	let read = app
		.config_raw(ConfigSection::MediaManagement, far())
		.await?;
	assert_eq!(read["recycleBinCleanupDays"], json!(30));
	assert_eq!(rig.mock.writes().len(), 1);
	Ok(())
}

#[tokio::test]
async fn updates_one_indexer_and_refuses_a_body_of_another() -> TestResult {
	let rig = Rig::start().await?;
	let app = rig.sonarr(no_cache())?;
	let mut indexer = app.indexers_raw(far()).await?.remove(0);
	indexer["enable"] = json!(false);
	let permit = permit(
		settings_write::operation::UPDATE_INDEXER,
		settings_write::target::INDEXER,
		"1",
	);

	let other = app.update_indexer(&permit, 2, &indexer, far()).await;
	app.update_indexer(&permit, 1, &indexer, far()).await?;

	assert!(matches!(other, Err(Error::Invalid(_))));
	assert_eq!(app.indexers_raw(far()).await?[0]["enable"], json!(false));
	assert_eq!(rig.mock.writes().len(), 1);
	Ok(())
}

#[tokio::test]
async fn creates_an_indexer_by_its_name_and_reads_its_new_id() -> TestResult {
	let rig = Rig::start().await?;
	let app = rig.sonarr(no_cache())?;
	let mut indexer = app.indexers_raw(far()).await?.remove(0);
	indexer["name"] = json!("Example Indexer Again");
	let permit = permit(
		settings_write::operation::CREATE_INDEXER,
		settings_write::target::INDEXER,
		"Example Indexer Again",
	);

	let id = app.create_indexer(&permit, &indexer, far()).await?;

	assert_eq!(id, Some(3));
	let writes = rig.mock.writes();
	assert_eq!(writes.len(), 1);
	let sent: serde_json::Value = serde_json::from_slice(&writes[0].body)?;
	assert!(sent.get("id").is_none());
	Ok(())
}

#[tokio::test]
async fn moves_a_series_to_another_profile_keeping_every_other_field() -> TestResult {
	let rig = Rig::start().await?;
	let app = rig.sonarr(no_cache())?;
	let permit = permit(
		settings_write::operation::MOVE_TO_PROFILE,
		settings_write::target::SERIES,
		"1",
	);

	app.set_series_profile(&permit, 1, 7, far()).await?;

	let state = rig.mock.state();
	let record = state.series.iter().find(|record| record["id"] == json!(1));
	assert_eq!(
		record.map(|record| record["qualityProfileId"].clone()),
		Some(json!(7))
	);
	assert_eq!(
		record.map(|record| record["title"].clone()),
		Some(json!("Example Show"))
	);
	Ok(())
}

#[tokio::test]
async fn registers_the_webhook() -> TestResult {
	let rig = Rig::start().await?;
	let app = rig.sonarr(no_cache())?;
	let permit = permit(
		settings_write::operation::REGISTER_WEBHOOK,
		settings_write::target::WEBHOOK,
		"octarr",
	);

	app.register_webhook(&permit, "octarr", "http://192.0.2.5:8686/hook", far())
		.await?;

	let notifications = app.notifications_raw(far()).await?;
	assert_eq!(notifications.len(), 1);
	assert_eq!(notifications[0]["implementation"], json!("Webhook"));
	assert_eq!(
		notifications[0]["fields"][0]["value"],
		json!("http://192.0.2.5:8686/hook")
	);
	Ok(())
}

#[tokio::test]
async fn reads_the_releases_and_grabs_one() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.state().releases = vec![json!({ "guid": "example-guid-1", "indexerId": 1 })];
	let app = rig.sonarr(no_cache())?;
	let permit = permit(
		settings_write::operation::GRAB_RELEASE,
		settings_write::target::RELEASE,
		"example-guid-1",
	);

	let releases = app
		.releases_raw(&[("episodeId", "1".to_owned())], far())
		.await?;
	app.grab_release(&permit, "example-guid-1", 1, far())
		.await?;

	assert_eq!(releases.len(), 1);
	assert_eq!(
		rig.mock
			.state()
			.grabbed
			.iter()
			.map(|release| release["guid"].clone())
			.collect::<Vec<_>>(),
		[json!("example-guid-1")]
	);
	let read = rig.mock.requests_to("/api/v3/release");
	assert_eq!(
		read.first().map(|request| request.query.clone()),
		Some("episodeId=1".to_owned())
	);
	Ok(())
}

#[tokio::test]
async fn a_permit_for_another_target_sends_nothing() -> TestResult {
	let rig = Rig::start().await?;
	let app = rig.sonarr(no_cache())?;
	let indexer = app.indexers_raw(far()).await?.remove(0);
	let config = app
		.config_raw(ConfigSection::MediaManagement, far())
		.await?;
	let for_two = permit(
		settings_write::operation::UPDATE_INDEXER,
		settings_write::target::INDEXER,
		"2",
	);
	let for_another = permit(
		settings_write::operation::MOVE_TO_PROFILE,
		settings_write::target::SERIES,
		"2",
	);
	let grab = permit(
		settings_write::operation::GRAB_RELEASE,
		settings_write::target::RELEASE,
		"example-guid-2",
	);
	rig.mock.forget_requests();

	let updated = app.update_indexer(&for_two, 1, &indexer, far()).await;
	let config_set = app
		.set_config(&for_two, ConfigSection::MediaManagement, &config, far())
		.await;
	let moved = app.set_series_profile(&for_another, 1, 7, far()).await;
	let grabbed = app.grab_release(&grab, "example-guid-1", 1, far()).await;
	let webhook = app
		.register_webhook(&grab, "octarr", "http://192.0.2.5/hook", far())
		.await;

	for refused in [updated, config_set, moved, grabbed, webhook] {
		assert!(matches!(refused, Err(Error::Invalid(_))));
	}
	// The profile move reads the record first only when the permit covers it
	assert_eq!(rig.mock.requests().len(), 0);
	Ok(())
}
