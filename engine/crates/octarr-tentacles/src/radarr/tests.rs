//! The Radarr tentacle against the mock Radarr.
//!
//! Like the HTTP layer's tests, only the tests about time run on the paused clock.

use std::time::Duration;

use octarr_mocks::Fault;
use octarr_mocks::radarr::{self as mock, MockRadarr, RadarrState};
use octarr_mocks::sonarr as sonarr_mock;
use serde_json::json;

use super::*;
use crate::breaker::BreakerState;
use crate::contract::ContractStatus;
use crate::http::{Class, ErrorClass};
use crate::settings_write;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The API key of every mock. The redaction test searches for it.
const KEY: &str = "r4darr-key-7b1e93c0a2f5";

/// Every read the tentacle has, by name.
const READS: [&str; 10] = [
	"system_status",
	"movies",
	"movie_files",
	"queue",
	"wanted_missing",
	"quality_profiles",
	"collections",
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
	mock: MockRadarr,
	connector: Connector,
}

impl Rig {
	async fn start() -> Result<Self, Box<dyn std::error::Error>> {
		Ok(Self {
			mock: mock::start(RadarrState::example(KEY)).await?,
			connector: Connector::new()?,
		})
	}

	fn radarr(&self, options: Options) -> Result<Radarr, Error> {
		self.radarr_with_key(KEY, options)
	}

	fn radarr_with_key(&self, key: &str, options: Options) -> Result<Radarr, Error> {
		let settings = Radarr::settings(&self.mock.url(), Secret::new(key))?;

		Ok(Radarr::new(&self.connector, "main", settings, options))
	}

	/// Runs the read called `name` on a tentacle of its own, so one read's failure cannot open
	/// the breaker for the next.
	async fn read(&self, name: &str, deadline: Instant) -> Result<(), Error> {
		let radarr = self.radarr(no_cache())?;

		match name {
			"system_status" => radarr.system_status(deadline).await.map(drop),
			"movies" => radarr.movies(deadline).await.map(drop),
			"movie_files" => radarr.movie_files(1, deadline).await.map(drop),
			"queue" => radarr.queue(deadline).await.map(drop),
			"wanted_missing" => radarr.wanted_missing(deadline).await.map(drop),
			"quality_profiles" => radarr.quality_profiles(deadline).await.map(drop),
			"collections" => radarr.collections(deadline).await.map(drop),
			"commands" => radarr.commands(deadline).await.map(drop),
			"command" => radarr.command(1, deadline).await.map(drop),
			"media_management" => radarr.media_management(deadline).await.map(drop),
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
	let radarr = rig.radarr(Options::default())?;

	let status = radarr.system_status(far()).await?;
	let movies = radarr.movies(far()).await?;
	let files = radarr.movie_files(1, far()).await?;
	let none = radarr.movie_files(2, far()).await?;
	let profiles = radarr.quality_profiles(far()).await?;

	let unreleased = movies
		.iter()
		.find(|movie| movie.id == 3)
		.ok_or("no movie 3")?;
	assert_eq!(status.version, "7.0.3.10918");
	assert_eq!(status.app_name.as_deref(), Some("Radarr"));
	assert!(status.start_time.is_some());
	assert_eq!(
		movies
			.iter()
			.map(|movie| movie.title.as_str())
			.collect::<Vec<_>>(),
		[
			"Example Movie",
			"Another Example Movie",
			"Unreleased Example Movie",
			"Unmonitored Example Movie"
		]
	);
	assert_eq!(
		movies
			.iter()
			.map(|movie| (movie.has_file, movie.monitored))
			.collect::<Vec<_>>(),
		[(true, true), (false, true), (false, true), (false, false)]
	);
	assert_eq!(movies[0].tmdb_id, 9_200_001);
	assert_eq!(movies[0].imdb_id.as_deref(), Some("tt9100001"));
	assert_eq!(movies[0].status, MovieStatus::Released);
	assert_eq!(movies[0].minimum_availability, MovieStatus::Released);
	assert!(movies[0].is_available);
	assert_eq!(movies[0].movie_file_id, 501);
	assert!(movies[0].in_cinemas < movies[0].digital_release);
	assert!(movies[0].digital_release < movies[0].physical_release);
	assert_eq!(movies[0].release_date, movies[0].digital_release);
	assert_eq!(movies[0].movie_file.as_ref().map(|file| file.id), Some(501));
	assert_eq!(
		movies[0].collection.as_ref().map(|found| found.tmdb_id),
		Some(9_300_001)
	);
	assert_eq!(
		movies[0]
			.statistics
			.as_ref()
			.map(|counts| counts.movie_file_count),
		Some(1)
	);
	assert_eq!(movies[1].movie_file, None);
	assert_eq!(unreleased.status, MovieStatus::Announced);
	assert!(!unreleased.is_available);
	assert_eq!(unreleased.digital_release, None);
	assert_eq!(files.iter().map(|file| file.id).collect::<Vec<_>>(), [501]);
	assert_eq!(files[0].movie_id, 1);
	assert!(files[0].size > 0);
	assert_eq!(
		files[0]
			.media_info
			.as_ref()
			.and_then(|info| info.resolution.as_deref()),
		Some("1920x1080")
	);
	assert_eq!(*none, []);
	assert_eq!(profiles[0].name.as_deref(), Some("Example Profile"));
	assert_eq!(profiles[0].items.len(), 2);
	Ok(())
}

#[tokio::test]
async fn reads_the_queue_with_the_downloads_radarr_could_not_match() -> TestResult {
	let rig = Rig::start().await?;
	let radarr = rig.radarr(Options::default())?;

	let queue = radarr.queue(far()).await?;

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
	assert_eq!(queue.records[0].movie_id, Some(2));
	assert_eq!(
		queue.records[0].download_id.as_deref().map(str::len),
		Some(40)
	);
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
	assert_eq!(unmatched.movie_id, None);
	assert_eq!(
		unmatched.tracked_download_state,
		TrackedDownloadState::FailedPending
	);
	assert!(unmatched.error_message.is_some());
	assert!(
		rig.mock
			.requests_to("/api/v3/queue")
			.iter()
			.all(|request| request.query.contains("includeUnknownMovieItems=true"))
	);
	Ok(())
}

#[tokio::test]
async fn reads_missing_movies_and_commands() -> TestResult {
	let rig = Rig::start().await?;
	let radarr = rig.radarr(Options::default())?;

	let missing = radarr.wanted_missing(far()).await?;
	let commands = radarr.commands(far()).await?;
	let running = radarr.command(2, far()).await?;
	let gone = radarr.command(99, far()).await;

	assert!(!missing.shift_seen);
	assert_eq!(
		missing
			.records
			.iter()
			.map(|movie| (movie.id, movie.is_available))
			.collect::<Vec<_>>(),
		[(2, true), (3, false)]
	);
	assert!(
		rig.mock
			.requests_to("/api/v3/wanted/missing")
			.iter()
			.all(|request| request.query.contains("monitored=true"))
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
async fn reads_the_collections_with_the_profile_their_movies_get() -> TestResult {
	let rig = Rig::start().await?;
	let radarr = rig.radarr(Options::default())?;
	rig.mock
		.state()
		.collections
		.push(mock::collection(2, "Another Example Collection", 4));

	let collections = radarr.collections(far()).await?;

	assert_eq!(
		collections
			.iter()
			.map(|collection| (collection.id, collection.quality_profile_id))
			.collect::<Vec<_>>(),
		[(1, 1), (2, 4)]
	);
	assert_eq!(collections[0].title.as_deref(), Some("Example Collection"));
	assert_eq!(collections[0].tmdb_id, 9_300_001);
	assert!(collections[0].monitored);
	assert!(collections[0].search_on_add);
	assert_eq!(collections[0].minimum_availability, MovieStatus::Released);
	assert_eq!(collections[0].missing_movies, 1);
	assert_eq!(
		collections[0]
			.movies
			.iter()
			.map(|movie| (movie.tmdb_id, movie.is_existing))
			.collect::<Vec<_>>(),
		[(9_200_001, true), (9_200_009, false)]
	);
	Ok(())
}

#[tokio::test]
async fn reads_where_a_deleted_file_goes() -> TestResult {
	let rig = Rig::start().await?;
	let radarr = rig.radarr(Options::default())?;

	let kept = radarr.media_management(far()).await?;
	rig.mock.state().media_management["recycleBin"] = json!("");
	rig.mock.state().media_management["autoUnmonitorPreviouslyDownloadedMovies"] = json!(true);
	let gone = radarr.media_management(far()).await?;
	rig.mock.state().media_management = json!({ "id": 1, "recycleBin": null });
	let bare = radarr.media_management(far()).await?;

	assert_eq!(kept.recycle_bin.as_deref(), Some("/example/recycle"));
	assert_eq!(kept.recycle_bin_cleanup_days, 7);
	assert!(!kept.auto_unmonitor_previously_downloaded_movies);
	assert!(kept.copy_using_hardlinks);
	assert_eq!(kept.minimum_free_space_when_importing, 100);
	assert_eq!(gone.recycle_bin.as_deref(), Some(""));
	assert!(gone.auto_unmonitor_previously_downloaded_movies);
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
	let radarr = rig.radarr(Options::default())?;

	let (first, second) = tokio::join!(radarr.movies(far()), radarr.movies(far()));
	let third = radarr.movies(far()).await?;
	let (one, other) = tokio::join!(radarr.movie_files(1, far()), radarr.movie_files(2, far()));
	let again = radarr.movie_files(1, far()).await?;

	assert!(Arc::ptr_eq(&first?, &second?));
	assert_eq!(third.len(), 4);
	assert_eq!(rig.mock.requests_to("/api/v3/movie").len(), 1);
	assert_eq!(one?.len(), 1);
	assert_eq!(other?.len(), 0);
	assert_eq!(again.len(), 1);
	assert_eq!(rig.mock.requests_to("/api/v3/moviefile").len(), 2);
	Ok(())
}

#[tokio::test]
async fn a_refused_key_is_auth_and_is_not_sent_again() -> TestResult {
	let rig = Rig::start().await?;
	let radarr = rig.radarr_with_key("not-the-key", no_cache())?;

	let first = radarr.movies(far()).await;
	let second = radarr.movies(far()).await;

	assert_eq!(first, Err(Error::Auth { code: 401 }));
	assert!(matches!(second, Err(Error::BreakerOpen { .. })));
	assert_eq!(rig.mock.requests().len(), 1);
	assert_eq!(radarr.health().breaker.state, BreakerState::Open);
	assert!(radarr.health().breaker.refused_credential);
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
	let radarr = rig.radarr(no_cache())?;

	let classes = rig.classes(Duration::from_secs(30)).await?;
	let queue = radarr.queue(far()).await?;

	assert_eq!(classes, [None; 10]);
	assert_eq!(queue.records.len(), 4);
	Ok(())
}

#[tokio::test]
async fn an_injected_unknown_enum_value_reads_as_unknown() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::UnknownEnum);
	let radarr = rig.radarr(no_cache())?;
	let future = "valueFromTheFuture".to_owned();

	let classes = rig.classes(Duration::from_secs(30)).await?;
	let movies = radarr.movies(far()).await?;
	let queue = radarr.queue(far()).await?;
	let collections = radarr.collections(far()).await?;
	let command = radarr.command(1, far()).await?;

	assert_eq!(classes, [None; 10]);
	assert_eq!(movies[0].status, MovieStatus::Unknown(future.clone()));
	assert_eq!(
		movies[0].minimum_availability,
		MovieStatus::Unknown(future.clone())
	);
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
	assert_eq!(
		collections[0].minimum_availability,
		MovieStatus::Unknown(future.clone())
	);
	assert_eq!(
		collections[0].movies[0].status,
		MovieStatus::Unknown(future.clone())
	);
	assert_eq!(command.status, CommandStatus::Unknown(future.clone()));
	assert_eq!(command.trigger, CommandTrigger::Unknown(future));
	Ok(())
}

#[tokio::test]
async fn odd_records_do_not_fail_a_list() -> TestResult {
	let rig = Rig::start().await?;
	let radarr = rig.radarr(no_cache())?;
	rig.mock.state().movies.push(json!({
		"id": 9,
		"title": null,
		"hasFile": null,
		"sizeOnDisk": null,
		"imdbId": null,
		"added": "0001-01-01T00:00:00",
		"inCinemas": "",
		"movieFile": null,
		"collection": null,
		"statistics": null,
		"aFieldFromTheFuture": { "nested": [1, 2, 3] },
	}));
	rig.mock
		.state()
		.queue
		.push(json!({ "id": 5, "statusMessages": null, "size": 12 }));
	rig.mock
		.state()
		.collections
		.push(json!({ "id": 7, "movies": null, "tags": null }));

	let movies = radarr.movies(far()).await?;
	let queue = radarr.queue(far()).await?;
	let collections = radarr.collections(far()).await?;

	let odd = movies
		.iter()
		.find(|movie| movie.id == 9)
		.ok_or("no movie 9")?;
	let bare = queue
		.records
		.iter()
		.find(|item| item.id == 5)
		.ok_or("no item 5")?;
	let empty = collections
		.iter()
		.find(|collection| collection.id == 7)
		.ok_or("no collection 7")?;
	assert_eq!(odd.title, "");
	assert!(!odd.has_file);
	assert_eq!(odd.size_on_disk, 0);
	assert_eq!(odd.imdb_id, None);
	assert_eq!(odd.added, None);
	assert_eq!(odd.in_cinemas, None);
	assert_eq!(odd.movie_file, None);
	assert_eq!(odd.status, MovieStatus::default());
	assert_eq!(bare.status_messages, []);
	assert_eq!(bare.movie_id, None);
	assert_eq!(bare.title, None);
	assert_eq!(empty.movies, []);
	assert_eq!(empty.tags, Vec::<i64>::new());
	assert_eq!(empty.quality_profile_id, 0);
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
	let radarr = rig.radarr(small_pages())?;
	rig.mock
		.inject_times("/api/v3/queue", Fault::ReorderPages, 2);

	let queue = radarr.queue(far()).await?;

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
	let radarr = rig.radarr(small_pages())?;
	rig.mock.inject("/api/v3/queue", Fault::ReorderPages);

	let queue = radarr.queue(far()).await?;

	assert!(queue.shift_seen);
	assert_eq!(queue.walks, 3);
	assert_ne!(queue.records, []);
	assert_eq!(rig.mock.requests_to("/api/v3/queue").len(), 6);
	Ok(())
}

#[tokio::test]
async fn the_probe_reads_the_version_and_checks_it_again_when_it_changes() -> TestResult {
	let rig = Rig::start().await?;
	let radarr = rig.radarr(no_cache())?;
	let before = radarr.health();
	let outside = |found: &str| {
		ContractStatus::Drift(vec![Drift {
			what: "version".to_owned(),
			expected: "5.6 or later, below 8".to_owned(),
			found: found.to_owned(),
		}])
	};

	let first = radarr.probe(far()).await;
	let after_first = rig.mock.requests_to("/api/v3/system/status").len();
	let same = radarr.probe(far()).await;
	let after_same = rig.mock.requests_to("/api/v3/system/status").len();
	rig.mock.state().version = "8.0.0.11200".to_owned();
	let newer = radarr.probe(far()).await;
	rig.mock.state().version = "5.5.3.8819".to_owned();
	let older = radarr.probe(far()).await;
	rig.mock.state().version = "5.6.0.8846".to_owned();
	let oldest_that_fits = radarr.probe(far()).await;
	rig.mock.state().version = "7.1.1.11035".to_owned();
	let back = radarr.probe(far()).await;

	assert_eq!(before.version, None);
	assert_eq!(before.contract, ContractStatus::Unknown);
	assert!(!before.reachable);
	assert_eq!(first.id.to_string(), "radarr/main");
	assert_eq!(first.version.as_deref(), Some("7.0.3.10918"));
	assert_eq!(first.contract, ContractStatus::Ok);
	assert!(first.reachable);
	assert!(first.last_success.is_some());
	assert_eq!(after_first, 2);
	assert_eq!(same.contract, ContractStatus::Ok);
	assert_eq!(after_same, 3);
	assert_eq!(newer.version.as_deref(), Some("8.0.0.11200"));
	assert_eq!(newer.contract, outside("8.0.0.11200"));
	assert_eq!(older.contract, outside("5.5.3.8819"));
	assert_eq!(oldest_that_fits.contract, ContractStatus::Ok);
	assert_eq!(back.version.as_deref(), Some("7.1.1.11035"));
	assert_eq!(back.contract, ContractStatus::Ok);
	Ok(())
}

#[tokio::test]
async fn the_probe_of_a_sonarr_at_the_address_is_drift() -> TestResult {
	let sonarr = sonarr_mock::start(sonarr_mock::SonarrState::example(KEY)).await?;
	let connector = Connector::new()?;
	let settings = Radarr::settings(&sonarr.url(), Secret::new(KEY))?;
	let radarr = Radarr::new(&connector, "main", settings, no_cache());

	let health = radarr.probe(far()).await;

	assert_eq!(
		health.contract,
		ContractStatus::Drift(vec![
			Drift {
				what: "version".to_owned(),
				expected: "5.6 or later, below 8".to_owned(),
				found: "4.0.15.2941".to_owned(),
			},
			Drift {
				what: "app name".to_owned(),
				expected: "Radarr".to_owned(),
				found: "Sonarr".to_owned(),
			},
		])
	);
	assert_eq!(sonarr.writes(), []);
	Ok(())
}

#[tokio::test]
async fn the_probe_of_an_app_that_fails_shows_in_the_health() -> TestResult {
	let rig = Rig::start().await?;
	let radarr = rig.radarr(no_cache())?;
	rig.mock.inject("*", Fault::ServerError(500));

	let failing = radarr.probe(far()).await;
	rig.mock.clear_faults();
	let working = radarr.probe(far()).await;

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
	let radarr = rig.radarr(no_cache())?;
	let settings = Radarr::settings(&rig.mock.url(), Secret::new(KEY))?;
	let mut outputs = vec![format!("{radarr:?}"), format!("{settings:?}")];
	let mut echoes = Vec::new();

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

	// A Radarr that sends the key where a number should be: the decoder quotes what it found
	rig.mock.clear_faults();
	{
		let mut state = rig.mock.state();
		state
			.movies
			.push(json!({ "id": KEY, "hasFile": false, "monitored": true }));
		state.movie_files.push(json!({ "id": KEY, "movieId": 1 }));
		state.queue.push(json!({ "id": KEY }));
		state.quality_profiles.push(json!({ "id": KEY }));
		state.collections.push(json!({ "id": KEY }));
		state.commands.push(json!({ "id": KEY }));
		state.media_management = json!({ "recycleBinCleanupDays": KEY });
	}

	for name in READS {
		if let Err(error) = rig.read(name, far()).await {
			echoes.push(format!("{error} {error:?}"));
		}
	}

	outputs.push(format!("{:?}", radarr.health()));
	outputs.push(format!("{:?}", rig.connector.audit().snapshot()));
	assert_eq!(outputs.len(), 4 + 4 * READS.len());
	// Every read but the status and the one command, where the state holds no number to bend
	assert_eq!(echoes.len(), READS.len() - 2);
	assert!(
		echoes.iter().all(|echo| echo.contains("[redacted]")),
		"{echoes:?}"
	);
	assert!(
		outputs
			.iter()
			.chain(&echoes)
			.all(|output| !output.contains(KEY)),
		"{outputs:?} {echoes:?}"
	);
	Ok(())
}

/// The poller asks on the paused clock. A poll can meet its timeout before the mock's answer
/// arrives, which only shows as one more change, so the test waits for the change it wants.
#[tokio::test(start_paused = true)]
async fn watching_the_queue_reports_a_new_item_and_stops_asking_when_dropped() -> TestResult {
	let rig = Rig::start().await?;
	let radarr = rig.radarr(no_cache())?;
	let mut watch = radarr.watch_queue(Duration::from_secs(10));
	let mut seen = 0;

	for round in 0..50 {
		watch.changed().await;
		seen = watch.latest().value.map_or(0, |queue| queue.records.len());

		if seen == 4 && round < 49 {
			rig.mock
				.state()
				.queue
				.push(mock::queue_item(9, Some(1), "Example Movie 2020"));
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

#[tokio::test]
async fn a_movie_release_is_grabbed_and_its_row_leaves_with_every_flag() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.state().releases = vec![mock::release(
		"guid-movie",
		4,
		"Example Movie 1080p",
		None,
		&[],
	)];
	let radarr = rig.radarr(no_cache())?;

	let found = radarr.releases_for_movie(1, far()).await?;
	let release = found.first().ok_or("no release")?;
	radarr
		.grab(
			&WritePermit::for_tests_of(operation::GRAB, "main", release.target(), 1),
			release.indexer_id,
			&release.guid,
			far(),
		)
		.await?;
	radarr
		.remove_from_queue(
			&WritePermit::for_tests_of(
				operation::REMOVE_FROM_QUEUE,
				"main",
				queue_row_target(1),
				1,
			),
			1,
			Removal::default(),
			far(),
		)
		.await?;

	let writes = rig.mock.writes();
	assert_eq!(rig.mock.state().grabbed.len(), 1);
	assert_eq!(
		writes
			.iter()
			.map(|write| write.query.clone())
			.collect::<Vec<_>>(),
		[
			String::new(),
			"removeFromClient=false&blocklist=false&skipRedownload=false&changeCategory=false"
				.to_owned()
		]
	);
	Ok(())
}

#[tokio::test]
async fn a_movie_and_the_queue_read_now_are_never_a_kept_copy() -> TestResult {
	let rig = Rig::start().await?;
	let radarr = rig.radarr(Options::default())?;
	let kept_movies = radarr.movies(far()).await?;
	let kept_queue = radarr.queue(far()).await?;
	let first = kept_movies.first().ok_or("no movie")?.clone();
	{
		let mut state = rig.mock.state();
		for movie in &mut state.movies {
			if movie["id"] == first.id {
				movie["hasFile"] = (!first.has_file).into();
			}
		}
		state.queue.clear();
	}

	let movie = radarr.movie_now(first.id, far()).await?;
	let queue = radarr.queue_now(far()).await?;
	let still = radarr.queue(far()).await?;

	assert_eq!(movie.has_file, !first.has_file);
	assert_ne!(kept_queue.records.len(), 0);
	assert_eq!(queue.records.len(), 0);
	assert_eq!(still.records.len(), 0);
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
	let app = rig.radarr(no_cache())?;

	let indexers = app.indexers_raw(far()).await?;
	let config = app.config_raw(ConfigSection::DownloadClient, far()).await?;
	let profiles = app.quality_profiles_raw(far()).await?;

	assert_eq!(indexers.len(), 2);
	assert_eq!(indexers[0]["name"], json!("Example Indexer"));
	assert_eq!(config["enableCompletedDownloadHandling"], json!(true));
	assert_eq!(profiles.len(), 1);
	assert_eq!(app.notifications_raw(far()).await?.len(), 0);
	assert_eq!(app.tags_raw(far()).await?.len(), 0);

	assert_eq!(rig.mock.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn sets_a_config_section() -> TestResult {
	let rig = Rig::start().await?;
	let app = rig.radarr(no_cache())?;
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
	let app = rig.radarr(no_cache())?;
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
	let app = rig.radarr(no_cache())?;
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
async fn moves_a_movie_to_another_profile_keeping_every_other_field() -> TestResult {
	let rig = Rig::start().await?;
	let app = rig.radarr(no_cache())?;
	let permit = permit(
		settings_write::operation::MOVE_TO_PROFILE,
		settings_write::target::MOVIE,
		"1",
	);

	app.set_movie_profile(&permit, 1, 7, far()).await?;

	let state = rig.mock.state();
	let record = state.movies.iter().find(|record| record["id"] == json!(1));
	assert_eq!(
		record.map(|record| record["qualityProfileId"].clone()),
		Some(json!(7))
	);
	assert_eq!(
		record.map(|record| record["title"].clone()),
		Some(json!("Example Movie"))
	);
	Ok(())
}

#[tokio::test]
async fn registers_the_webhook() -> TestResult {
	let rig = Rig::start().await?;
	let app = rig.radarr(no_cache())?;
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
	let app = rig.radarr(no_cache())?;
	let permit = octarr_core::actions::WritePermit::for_tests_of(
		crate::arr::operation::GRAB,
		"main",
		crate::arr::release_target(1, "example-guid-1"),
		1,
	);

	let releases = app
		.releases_raw(&[("movieId", "1".to_owned())], far())
		.await?;
	app.grab(&permit, 1, "example-guid-1", far()).await?;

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
		Some("movieId=1".to_owned())
	);
	Ok(())
}

#[tokio::test]
async fn a_permit_for_another_target_sends_nothing() -> TestResult {
	let rig = Rig::start().await?;
	let app = rig.radarr(no_cache())?;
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
		settings_write::target::MOVIE,
		"2",
	);
	let grab = octarr_core::actions::WritePermit::for_tests_of(
		crate::arr::operation::GRAB,
		"main",
		crate::arr::release_target(1, "example-guid-2"),
		1,
	);
	rig.mock.forget_requests();

	let updated = app.update_indexer(&for_two, 1, &indexer, far()).await;
	let config_set = app
		.set_config(&for_two, ConfigSection::MediaManagement, &config, far())
		.await;
	let moved = app.set_movie_profile(&for_another, 1, 7, far()).await;
	let grabbed = app.grab(&grab, 1, "example-guid-1", far()).await;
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
