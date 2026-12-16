//! The Seerr tentacle against the mock Seerr.
//!
//! Like the HTTP layer's tests, only the tests about time run on the paused clock.

use std::time::Duration;

use octarr_mocks::Fault;
use octarr_mocks::seerr::{self as mock, MockSeerr, SeerrState};
use serde_json::json;

use super::*;
use crate::breaker::BreakerState;
use crate::contract::ContractStatus;
use crate::http::{Class, ErrorClass};
use crate::time::Timestamp;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The API key of every mock. The redaction test searches for it.
const KEY: &str = "s33rr-key-7d20b94fe1c6";

/// Every read the tentacle has, by name.
const READS: [&str; 7] = [
	"status",
	"sonarr_servers",
	"radarr_servers",
	"requests",
	"issues",
	"movie",
	"tv",
];

fn far() -> Instant {
	Instant::now() + Duration::from_secs(30)
}

/// Options that keep nothing, so a test sees each change of the mock at once.
fn no_cache() -> Options {
	Options {
		servers_ttl: Duration::ZERO,
		requests_ttl: Duration::ZERO,
		issues_ttl: Duration::ZERO,
		walk: Walk::default(),
	}
}

struct Rig {
	mock: MockSeerr,
	connector: Connector,
}

impl Rig {
	async fn start() -> Result<Self, Box<dyn std::error::Error>> {
		Ok(Self {
			mock: mock::start(SeerrState::example(KEY)).await?,
			connector: Connector::new()?,
		})
	}

	fn seerr(&self, options: Options) -> Result<Seerr, Error> {
		self.seerr_with_key(KEY, options)
	}

	fn seerr_with_key(&self, key: &str, options: Options) -> Result<Seerr, Error> {
		let settings = Seerr::settings(&self.mock.url(), Secret::new(key))?;

		Ok(Seerr::new(&self.connector, "main", settings, options))
	}

	/// Runs the read called `name` on a tentacle of its own, so one read's failure cannot open
	/// the breaker for the next.
	async fn read(&self, name: &str, deadline: Instant) -> Result<(), Error> {
		let seerr = self.seerr(no_cache())?;

		match name {
			"status" => seerr.status(deadline).await.map(drop),
			"sonarr_servers" => seerr.sonarr_servers(deadline).await.map(drop),
			"radarr_servers" => seerr.radarr_servers(deadline).await.map(drop),
			"requests" => seerr.requests(deadline).await.map(drop),
			"issues" => seerr.issues(deadline).await.map(drop),
			"movie" => seerr.movie(1001, deadline).await.map(drop),
			"tv" => seerr.tv(2001, deadline).await.map(drop),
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
async fn reads_the_servers_with_what_a_request_gets_by_default() -> TestResult {
	let rig = Rig::start().await?;
	let seerr = rig.seerr(Options::default())?;

	let status = seerr.status(far()).await?;
	let sonarr = seerr.sonarr_servers(far()).await?;
	let radarr = seerr.radarr_servers(far()).await?;

	assert_eq!(status.version, "3.5.2");
	assert!(!status.restart_required);
	assert_eq!(
		sonarr
			.iter()
			.map(|server| (
				server.id,
				server.name.as_deref(),
				server.is_default,
				server.is_4k
			))
			.collect::<Vec<_>>(),
		[
			(0, Some("Example Sonarr"), true, false),
			(1, Some("Example Sonarr 4K"), true, true),
		]
	);
	assert_eq!(sonarr[0].active_profile_id, 1);
	assert_eq!(
		sonarr[0].active_profile_name.as_deref(),
		Some("Example Profile")
	);
	assert_eq!(sonarr[0].active_directory.as_deref(), Some("/media/shows"));
	assert_eq!(sonarr[0].active_language_profile_id, None);
	assert_eq!(sonarr[0].tags, Vec::<i64>::new());
	assert_eq!(sonarr[0].series_type, SeriesType::Standard);
	assert_eq!(sonarr[0].anime_series_type, SeriesType::Anime);
	assert_eq!(sonarr[0].active_anime_profile_id, Some(2));
	assert_eq!(
		sonarr[0].active_anime_directory.as_deref(),
		Some("/media/anime")
	);
	assert!(sonarr[0].enable_season_folders);
	assert_eq!(sonarr[0].monitor_new_items, MonitorNewItems::All);
	assert!(sonarr[0].sync_enabled);
	assert!(!sonarr[0].prevent_search);
	assert_eq!(sonarr[1].active_profile_id, 5);
	assert_eq!(
		sonarr[1].active_directory.as_deref(),
		Some("/media/shows-4k")
	);
	assert_eq!(radarr.len(), 1);
	assert_eq!(radarr[0].id, 0);
	assert_eq!(radarr[0].port, 7878);
	assert_eq!(radarr[0].active_profile_id, 1);
	assert_eq!(radarr[0].active_directory.as_deref(), Some("/media/movies"));
	assert_eq!(radarr[0].minimum_availability.as_deref(), Some("released"));
	assert!(radarr[0].is_default);
	assert!(!radarr[0].is_4k);
	Ok(())
}

#[tokio::test]
async fn reads_the_requests_oldest_first_with_who_asked_for_what() -> TestResult {
	let rig = Rig::start().await?;
	let seerr = rig.seerr(Options::default())?;
	let made: Timestamp = "2029-12-01T00:03:00Z".parse()?;

	let requests = seerr.requests(far()).await?;

	assert!(!requests.shift_seen);
	assert_eq!(requests.walks, 1);
	assert_eq!(
		requests
			.records
			.iter()
			.map(|request| (
				request.id,
				request.status.clone(),
				request.media_type.clone()
			))
			.collect::<Vec<_>>(),
		[
			(1, RequestStatus::Completed, MediaType::Movie),
			(2, RequestStatus::Approved, MediaType::Movie),
			(3, RequestStatus::Approved, MediaType::Tv),
			(4, RequestStatus::Pending, MediaType::Tv),
			(5, RequestStatus::Failed, MediaType::Movie),
		]
	);
	let done = &requests.records[0];
	let show = &requests.records[2];
	let in_4k = &requests.records[3];
	let media = show.media.as_ref().ok_or("no media")?;
	let asker = show.requested_by.as_ref().ok_or("nobody asked")?;
	assert_eq!(media.tmdb_id, 2001);
	assert_eq!(media.tvdb_id, Some(300_001));
	assert_eq!(media.media_type, MediaType::Tv);
	assert_eq!(media.status, MediaStatus::PartiallyAvailable);
	assert_eq!(media.status_4k, MediaStatus::Unknown("1".to_owned()));
	assert_eq!(media.seasons, [], "a list holds no media seasons");
	assert_eq!(media.service_id, Some(0));
	assert_eq!(media.external_service_id, Some(103));
	assert_eq!(
		show.seasons
			.iter()
			.map(|season| (season.season_number, season.status.clone()))
			.collect::<Vec<_>>(),
		[(1, RequestStatus::Approved), (2, RequestStatus::Approved)]
	);
	assert_eq!(asker.id, 2);
	assert_eq!(asker.display_name.as_deref(), Some("example-viewer"));
	assert_eq!(asker.jellyfin_user_id.as_deref().map(str::len), Some(32));
	assert_eq!(show.created_at, Some(made));
	assert_eq!(show.server_id, Some(0));
	assert_eq!(show.profile_id, Some(1));
	assert_eq!(show.profile_name.as_deref(), Some("Example Profile"));
	assert_eq!(show.root_folder.as_deref(), Some("/media/library"));
	assert!(!show.is_4k);
	assert!(in_4k.is_4k);
	assert_eq!(
		done.media.as_ref().map(|media| media.status.clone()),
		Some(MediaStatus::Available)
	);
	assert_eq!(done.modified_by.as_ref().map(|user| user.id), Some(1));
	assert_eq!(
		requests.records[4]
			.media
			.as_ref()
			.map(|media| media.status.clone()),
		Some(MediaStatus::Deleted)
	);
	assert_eq!(
		rig.mock.requests_to("/api/v1/request")[0].query,
		"take=250&skip=0&filter=all&sort=added&sortDirection=asc&mediaType=all"
	);
	Ok(())
}

#[tokio::test]
async fn reads_the_issues_open_and_resolved() -> TestResult {
	let rig = Rig::start().await?;
	let seerr = rig.seerr(Options::default())?;

	let issues = seerr.issues(far()).await?;

	assert!(!issues.shift_seen);
	assert_eq!(
		issues
			.records
			.iter()
			.map(|issue| (issue.id, issue.issue_type.clone(), issue.status.clone()))
			.collect::<Vec<_>>(),
		[
			(2, IssueType::Subtitles, IssueStatus::Resolved),
			(1, IssueType::Video, IssueStatus::Open),
		]
	);
	let resolved = &issues.records[0];
	assert_eq!(resolved.problem_season, 1);
	assert_eq!(resolved.problem_episode, 2);
	assert_eq!(
		resolved.media.as_ref().map(|media| media.tmdb_id),
		Some(2001)
	);
	assert_eq!(resolved.created_by.as_ref().map(|user| user.id), Some(2));
	assert_eq!(resolved.modified_by.as_ref().map(|user| user.id), Some(1));
	assert!(resolved.created_at.is_some());
	assert_eq!(issues.records[1].problem_season, 0);
	assert_eq!(
		rig.mock.requests_to("/api/v1/issue")[0].query,
		"take=250&skip=0&filter=all&sort=added"
	);
	Ok(())
}

#[tokio::test]
async fn reads_what_seerr_tracks_of_a_title_with_each_season() -> TestResult {
	let rig = Rig::start().await?;
	let seerr = rig.seerr(no_cache())?;

	let movie = seerr.movie(1001, far()).await?.ok_or("no movie")?;
	let show = seerr.tv(2001, far()).await?.ok_or("no show")?;
	let untracked = seerr.movie(4242, far()).await?;
	// TMDB numbers movies and shows apart: the movie 2001 is not the show 2001
	let other_kind = seerr.movie(2001, far()).await?;

	assert_eq!(movie.id, 1);
	assert_eq!(movie.tmdb_id, 1001);
	assert_eq!(movie.media_type, MediaType::Movie);
	assert_eq!(movie.status, MediaStatus::Available);
	assert_eq!(movie.status_4k.number(), Some(1));
	assert_eq!(movie.imdb_id.as_deref(), Some("tt0001001"));
	assert_eq!(movie.seasons, []);
	assert_eq!(movie.jellyfin_media_id.as_deref().map(str::len), Some(32));
	assert!(movie.media_added_at.is_some());
	assert_eq!(show.status, MediaStatus::PartiallyAvailable);
	assert_eq!(
		show.seasons
			.iter()
			.map(|season| (
				season.season_number,
				season.status.clone(),
				season.status_4k.number()
			))
			.collect::<Vec<_>>(),
		[
			(1, MediaStatus::Available, Some(1)),
			(2, MediaStatus::Processing, Some(1)),
		]
	);
	assert_eq!(show.media_added_at, None);
	assert_eq!(untracked, None);
	assert_eq!(other_kind, None);
	Ok(())
}

#[tokio::test]
async fn a_title_tmdb_does_not_give_is_a_500_that_counts_against_the_breaker() -> TestResult {
	let rig = Rig::start().await?;
	let seerr = rig.seerr(no_cache())?;
	rig.mock.state().tmdb_gone = vec![1001, 2001];

	let movie = seerr.movie(1001, far()).await;
	let show = seerr.tv(2001, far()).await;
	let failures = seerr.health().breaker.consecutive_failures;
	let other = seerr.movie(1002, far()).await?;

	assert_eq!(
		movie,
		Err(Error::Status {
			code: 500,
			body: r#"{"message":"Unable to retrieve movie."}"#.to_owned(),
		})
	);
	assert!(matches!(show, Err(Error::Status { code: 500, .. })));
	assert_eq!(failures, 2);
	assert_eq!(
		other.map(|media| media.status),
		Some(MediaStatus::Processing)
	);
	assert_eq!(seerr.health().breaker.consecutive_failures, 0);
	Ok(())
}

#[test]
fn a_status_is_read_from_its_number_and_written_back_as_it() -> TestResult {
	let status = |value| serde_json::from_value::<MediaStatus>(value);

	let listed: Vec<MediaStatus> = (2..=7).map(MediaStatus::from).collect();
	let own_unknown = status(json!(1))?;
	let as_text = status(json!("5"))?;
	let newer = status(json!(8))?;
	let word = status(json!("available"))?;
	let null = status(json!(null))?;
	let fraction = status(json!(2.5))?;
	let flag = status(json!(true))?;
	let request: Vec<RequestStatus> = (1..=5).map(RequestStatus::from).collect();

	assert_eq!(
		listed,
		[
			MediaStatus::Pending,
			MediaStatus::Processing,
			MediaStatus::PartiallyAvailable,
			MediaStatus::Available,
			MediaStatus::Blocklisted,
			MediaStatus::Deleted,
		]
	);
	assert_eq!(own_unknown, MediaStatus::Unknown("1".to_owned()));
	assert_eq!(as_text, MediaStatus::Available);
	assert_eq!(newer, MediaStatus::Unknown("8".to_owned()));
	assert_eq!(newer.number(), Some(8));
	assert_eq!(word, MediaStatus::Unknown("available".to_owned()));
	assert_eq!(word.number(), None);
	assert_eq!(null, MediaStatus::default());
	assert_eq!(fraction, MediaStatus::Unknown("2.5".to_owned()));
	assert_eq!(flag, MediaStatus::Unknown("true".to_owned()));
	assert_eq!(
		request,
		[
			RequestStatus::Pending,
			RequestStatus::Approved,
			RequestStatus::Declined,
			RequestStatus::Failed,
			RequestStatus::Completed,
		]
	);
	assert_eq!(serde_json::to_value(MediaStatus::Blocklisted)?, json!(6));
	assert_eq!(serde_json::to_value(&newer)?, json!(8));
	assert_eq!(serde_json::to_value(&word)?, json!("available"));
	assert_eq!(serde_json::to_value(&null)?, json!(null));
	assert_eq!(IssueType::from(3), IssueType::Subtitles);
	assert_eq!(IssueStatus::from(2).number(), Some(2));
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
	assert_eq!(
		requests
			.iter()
			.map(|request| request.path.as_str())
			.collect::<Vec<_>>(),
		[
			"/api/v1/status",
			"/api/v1/settings/sonarr",
			"/api/v1/settings/radarr",
			"/api/v1/request",
			"/api/v1/issue",
			"/api/v1/movie/1001",
			"/api/v1/tv/2001",
		]
	);
	// Left to its default, the status read makes Seerr ask GitHub for a newer release
	assert_eq!(requests[0].query, "checkUpdateAvailable=false");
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
	let seerr = rig.seerr(Options::default())?;

	let (first, second) = tokio::join!(seerr.requests(far()), seerr.requests(far()));
	let third = seerr.requests(far()).await?;
	let (sonarr, radarr, issues) = tokio::join!(
		seerr.sonarr_servers(far()),
		seerr.radarr_servers(far()),
		seerr.issues(far())
	);
	let sonarr_again = seerr.sonarr_servers(far()).await?;
	let radarr_again = seerr.radarr_servers(far()).await?;
	let issues_again = seerr.issues(far()).await?;

	assert!(Arc::ptr_eq(&first?, &second?));
	assert_eq!(third.records.len(), 5);
	assert!(Arc::ptr_eq(&sonarr?, &sonarr_again));
	assert!(Arc::ptr_eq(&radarr?, &radarr_again));
	assert!(Arc::ptr_eq(&issues?, &issues_again));
	assert_eq!(rig.mock.requests_to("/api/v1/request").len(), 1);
	assert_eq!(rig.mock.requests_to("/api/v1/settings/sonarr").len(), 1);
	assert_eq!(rig.mock.requests_to("/api/v1/settings/radarr").len(), 1);
	assert_eq!(rig.mock.requests_to("/api/v1/issue").len(), 1);
	Ok(())
}

#[tokio::test]
async fn a_refused_key_is_auth_and_is_not_sent_again() -> TestResult {
	let rig = Rig::start().await?;
	let seerr = rig.seerr_with_key("not-the-key", no_cache())?;

	let first = seerr.requests(far()).await;
	let second = seerr.requests(far()).await;

	assert_eq!(first, Err(Error::Auth { code: 403 }));
	assert!(matches!(second, Err(Error::BreakerOpen { .. })));
	assert_eq!(rig.mock.requests().len(), 1);
	assert_eq!(seerr.health().breaker.state, BreakerState::Open);
	assert!(seerr.health().breaker.refused_credential);
	Ok(())
}

#[tokio::test]
async fn an_injected_401_is_auth_on_every_read() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::Unauthorized);

	let classes = rig.classes(Duration::from_secs(30)).await?;

	assert_eq!(classes, [Some(ErrorClass::Auth); 7]);
	Ok(())
}

#[tokio::test]
async fn an_injected_5xx_is_status_on_every_read() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::ServerError(503));

	let classes = rig.classes(Duration::from_secs(30)).await?;
	let one = rig.read("requests", far()).await;

	assert_eq!(classes, [Some(ErrorClass::Status); 7]);
	assert!(matches!(one, Err(Error::Status { code: 503, .. })));
	Ok(())
}

#[tokio::test]
async fn an_injected_reset_is_reset_on_every_read() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::Reset);

	let classes = rig.classes(Duration::from_secs(30)).await?;

	assert_eq!(classes, [Some(ErrorClass::Reset); 7]);
	Ok(())
}

#[tokio::test]
async fn injected_malformed_json_is_decode_on_every_read() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::MalformedJson);

	let classes = rig.classes(Duration::from_secs(30)).await?;

	assert_eq!(classes, [Some(ErrorClass::Decode); 7]);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_injected_timeout_is_timeout_on_every_read_at_the_deadline() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::Timeout);
	let started = Instant::now();

	let classes = rig.classes(Duration::from_secs(5)).await?;

	assert_eq!(classes, [Some(ErrorClass::Timeout); 7]);
	assert_eq!(started.elapsed(), Duration::from_secs(35));
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_injected_slow_body_is_cut_off_at_the_deadline() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock
		.inject("*", Fault::SlowBody(Duration::from_secs(60)));

	let classes = rig.classes(Duration::from_secs(5)).await?;

	assert_eq!(classes, [Some(ErrorClass::Timeout); 7]);
	Ok(())
}

#[tokio::test]
async fn an_injected_slow_body_that_arrives_in_time_is_read_whole() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::SlowBody(Duration::ZERO));
	let seerr = rig.seerr(no_cache())?;

	let classes = rig.classes(Duration::from_secs(30)).await?;
	let requests = seerr.requests(far()).await?;

	assert_eq!(classes, [None; 7]);
	assert_eq!(requests.records.len(), 5);
	Ok(())
}

#[tokio::test]
async fn an_injected_unknown_enum_value_reads_as_unknown() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::UnknownEnum);
	let seerr = rig.seerr(no_cache())?;
	let future = "valueFromTheFuture".to_owned();
	let number = mock::UNKNOWN_ENUM_NUMBER.to_string();

	let classes = rig.classes(Duration::from_secs(30)).await?;
	let sonarr = seerr.sonarr_servers(far()).await?;
	let requests = seerr.requests(far()).await?;
	let issues = seerr.issues(far()).await?;
	let show = seerr.tv(2001, far()).await?.ok_or("no show")?;

	assert_eq!(classes, [None; 7]);
	assert_eq!(sonarr[0].series_type, SeriesType::Unknown(future.clone()));
	assert_eq!(
		sonarr[0].monitor_new_items,
		MonitorNewItems::Unknown(future.clone())
	);
	assert!(sonarr[0].enable_season_folders);
	assert_eq!(requests.records.len(), 5);
	assert_eq!(
		requests.records[2].status,
		RequestStatus::Unknown(number.clone())
	);
	assert_eq!(
		requests.records[2].media_type,
		MediaType::Unknown(future.clone())
	);
	assert_eq!(
		requests.records[2].seasons[0].status,
		RequestStatus::Unknown(number.clone())
	);
	assert_eq!(
		requests.records[2]
			.media
			.as_ref()
			.map(|media| (media.status.clone(), media.media_type.clone())),
		Some((
			MediaStatus::Unknown(number.clone()),
			MediaType::Unknown(future)
		))
	);
	assert_eq!(
		issues.records[0].issue_type,
		IssueType::Unknown(number.clone())
	);
	assert_eq!(
		issues.records[0].status,
		IssueStatus::Unknown(number.clone())
	);
	assert_eq!(show.status, MediaStatus::Unknown(number.clone()));
	assert_eq!(show.seasons[0].status_4k, MediaStatus::Unknown(number));
	assert_eq!(show.status.number(), Some(mock::UNKNOWN_ENUM_NUMBER));
	Ok(())
}

#[tokio::test]
async fn odd_records_do_not_fail_a_list() -> TestResult {
	let rig = Rig::start().await?;
	let seerr = rig.seerr(no_cache())?;
	rig.mock.state().sonarr_servers.push(json!({
		"id": 7,
		"name": null,
		"port": null,
		"activeProfileId": null,
		"tags": null,
		"animeTags": null,
		"seriesType": 3,
		"aFieldFromTheFuture": { "nested": [1, 2, 3] },
	}));
	rig.mock.state().radarr_servers.push(json!({ "id": 8 }));
	rig.mock.state().requests.push(json!({
		"id": 9,
		"status": null,
		"type": 7,
		"media": { "id": 90, "tmdbId": null, "status": "5", "seasons": null },
		"seasons": null,
		"requestedBy": null,
		"createdAt": "",
		"updatedAt": "not a date",
		"tags": null,
		"aFieldFromTheFuture": true,
	}));
	rig.mock.state().requests.push(json!({ "id": 10 }));
	rig.mock
		.state()
		.issues
		.push(json!({ "id": 9, "media": null, "createdBy": { "id": 3 } }));

	let sonarr = seerr.sonarr_servers(far()).await?;
	let radarr = seerr.radarr_servers(far()).await?;
	let requests = seerr.requests(far()).await?;
	let issues = seerr.issues(far()).await?;

	let odd_server = sonarr
		.iter()
		.find(|server| server.id == 7)
		.ok_or("no server 7")?;
	let bare_server = radarr
		.iter()
		.find(|server| server.id == 8)
		.ok_or("no server 8")?;
	let odd = requests
		.records
		.iter()
		.find(|request| request.id == 9)
		.ok_or("no request 9")?;
	let bare = requests
		.records
		.iter()
		.find(|request| request.id == 10)
		.ok_or("no request 10")?;
	let issue = issues
		.records
		.iter()
		.find(|issue| issue.id == 9)
		.ok_or("no issue 9")?;
	assert_eq!(odd_server.name, None);
	assert_eq!(odd_server.port, 0);
	assert_eq!(odd_server.active_profile_id, 0);
	assert_eq!(odd_server.tags, Vec::<i64>::new());
	assert_eq!(odd_server.anime_tags, Vec::<i64>::new());
	assert_eq!(odd_server.series_type, SeriesType::Unknown("3".to_owned()));
	assert_eq!(odd_server.monitor_new_items, MonitorNewItems::default());
	assert!(!odd_server.is_default);
	assert_eq!(bare_server.active_directory, None);
	assert_eq!(bare_server.minimum_availability, None);
	assert_eq!(odd.status, RequestStatus::default());
	assert_eq!(odd.media_type, MediaType::Unknown("7".to_owned()));
	assert_eq!(odd.seasons, []);
	assert_eq!(odd.requested_by, None);
	assert_eq!(odd.created_at, None);
	assert_eq!(odd.updated_at, None);
	assert_eq!(odd.tags, Vec::<i64>::new());
	let media = odd.media.as_ref().ok_or("no media")?;
	assert_eq!(media.tmdb_id, 0);
	assert_eq!(media.status, MediaStatus::Available);
	assert_eq!(media.status_4k, MediaStatus::default());
	assert_eq!(media.seasons, []);
	assert_eq!(bare.media, None);
	assert_eq!(bare.status.number(), None);
	assert!(!bare.is_4k);
	assert_eq!(issue.media, None);
	assert_eq!(issue.issue_type, IssueType::default());
	assert_eq!(issue.created_by.as_ref().map(|user| user.id), Some(3));
	assert_eq!(
		issue
			.created_by
			.as_ref()
			.and_then(|user| user.display_name.as_deref()),
		None
	);
	Ok(())
}

/// A walk of the five example requests in pages of two.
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
async fn requests_that_move_between_two_pages_are_read_again_and_are_whole() -> TestResult {
	let rig = Rig::start().await?;
	let seerr = rig.seerr(small_pages())?;
	rig.mock
		.inject_times("/api/v1/request", Fault::ReorderPages, 2);

	let requests = seerr.requests(far()).await?;

	let mut ids: Vec<i64> = requests.records.iter().map(|request| request.id).collect();
	ids.sort_unstable();
	let pages = rig.mock.requests_to("/api/v1/request");
	assert!(!requests.shift_seen);
	assert_eq!(requests.walks, 2);
	assert_eq!(ids, [1, 2, 3, 4, 5]);
	assert_eq!(pages.len(), 6);
	assert!(pages[1].query.starts_with("take=2&skip=2&"));
	assert!(pages[2].query.starts_with("take=2&skip=4&"));
	Ok(())
}

#[tokio::test]
async fn issues_that_never_hold_still_are_returned_and_flagged() -> TestResult {
	let rig = Rig::start().await?;
	let seerr = rig.seerr(Options {
		walk: Walk {
			page_size: 1,
			max_walks: 3,
			max_pages: 10,
		},
		..no_cache()
	})?;
	rig.mock.inject("/api/v1/issue", Fault::ReorderPages);

	let issues = seerr.issues(far()).await?;

	assert!(issues.shift_seen);
	assert_eq!(issues.walks, 3);
	assert_ne!(issues.records, []);
	assert_eq!(rig.mock.requests_to("/api/v1/issue").len(), 6);
	Ok(())
}

#[tokio::test]
async fn the_probe_reads_the_version_and_checks_it_again_when_it_changes() -> TestResult {
	let rig = Rig::start().await?;
	let seerr = rig.seerr(no_cache())?;
	let before = seerr.health();

	let first = seerr.probe(far()).await;
	let after_first = rig.mock.requests_to("/api/v1/status").len();
	let same = seerr.probe(far()).await;
	let after_same = rig.mock.requests_to("/api/v1/status").len();
	rig.mock.state().version = "4.0.0".to_owned();
	let newer = seerr.probe(far()).await;
	rig.mock.state().version = "3.4.1".to_owned();
	let back = seerr.probe(far()).await;
	// What a build from the development branch calls itself
	rig.mock.state().version = "develop-0a1b2c3".to_owned();
	let develop = seerr.probe(far()).await;

	assert_eq!(before.version, None);
	assert_eq!(before.contract, ContractStatus::Unknown);
	assert!(!before.reachable);
	assert_eq!(first.id.to_string(), "seerr/main");
	assert_eq!(first.version.as_deref(), Some("3.5.2"));
	assert_eq!(first.contract, ContractStatus::Ok);
	assert!(first.reachable);
	assert!(first.last_success.is_some());
	// The check compares the version it was handed, so a probe is one request
	assert_eq!(after_first, 1);
	assert_eq!(same.contract, ContractStatus::Ok);
	assert_eq!(after_same, 2);
	assert_eq!(newer.version.as_deref(), Some("4.0.0"));
	assert_eq!(
		newer.contract,
		ContractStatus::Drift(vec![Drift {
			what: "version".to_owned(),
			expected: "3 or later, below 4".to_owned(),
			found: "4.0.0".to_owned(),
		}])
	);
	assert_eq!(back.version.as_deref(), Some("3.4.1"));
	assert_eq!(back.contract, ContractStatus::Ok);
	assert!(matches!(develop.contract, ContractStatus::Drift(_)));
	assert_eq!(rig.mock.writes(), []);
	Ok(())
}

#[tokio::test]
async fn the_probe_of_an_app_that_fails_shows_in_the_health() -> TestResult {
	let rig = Rig::start().await?;
	let seerr = rig.seerr(no_cache())?;
	rig.mock.inject("*", Fault::ServerError(500));

	let failing = seerr.probe(far()).await;
	rig.mock.clear_faults();
	let working = seerr.probe(far()).await;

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
	let seerr = rig.seerr(no_cache())?;
	let settings = Seerr::settings(&rig.mock.url(), Secret::new(KEY))?;
	let mut outputs = vec![format!("{seerr:?}"), format!("{settings:?}")];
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

	// A Seerr that sends the key where a number should be: the decoder quotes what it found
	rig.mock.clear_faults();
	{
		let mut state = rig.mock.state();

		state.sonarr_servers.push(json!({ "id": KEY }));
		state.radarr_servers.push(json!({ "id": KEY }));
		state.requests.push(json!({ "id": KEY }));
		state.issues.push(json!({ "id": KEY }));
		state.media[0]["id"] = json!(KEY);
		state.media[2]["id"] = json!(KEY);
	}

	for name in READS {
		if let Err(error) = rig.read(name, far()).await {
			echoes.push(format!("{error} {error:?}"));
		}
	}

	outputs.push(format!("{:?}", seerr.health()));
	outputs.push(format!("{:?}", rig.connector.audit().snapshot()));
	assert_eq!(outputs.len(), 4 + 4 * READS.len());
	// Every read but the status, which holds no number the state can bend
	assert_eq!(echoes.len(), READS.len() - 1);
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

/// The settings answer with the API key of each Sonarr and Radarr server. No model reads it, so
/// nothing the tentacle returns can hold it.
#[tokio::test]
async fn the_keys_of_the_servers_seerr_uses_are_not_read() -> TestResult {
	let rig = Rig::start().await?;
	let seerr = rig.seerr(no_cache())?;
	let server_key = "an-invented-server-key-0000000000";

	let sonarr = seerr.sonarr_servers(far()).await?;
	let radarr = seerr.radarr_servers(far()).await?;
	let requests = seerr.requests(far()).await?;

	let served = serde_json::to_string(&rig.mock.state().sonarr_servers)?;
	let outputs = [
		format!("{sonarr:?} {}", serde_json::to_string(&*sonarr)?),
		format!("{radarr:?} {}", serde_json::to_string(&*radarr)?),
		format!("{requests:?} {}", serde_json::to_string(&requests.records)?),
	];
	assert!(served.contains(server_key));
	assert!(
		outputs
			.iter()
			.all(|output| !output.contains(server_key) && !output.contains("@mail.example")),
		"{outputs:?}"
	);
	Ok(())
}

fn server_permit(id: &str) -> octarr_core::actions::WritePermit {
	octarr_core::actions::WritePermit::for_tests_of(
		crate::settings_write::operation::SET_SERVER_DEFAULTS,
		"main",
		octarr_core::actions::Target::new(crate::settings_write::target::SERVER, id),
		1,
	)
}

#[tokio::test]
async fn sets_a_servers_defaults_keeping_its_other_settings() -> TestResult {
	let rig = Rig::start().await?;
	let seerr = rig.seerr(no_cache())?;
	let before = seerr.server_settings_raw(ServerKind::Sonarr, far()).await?;
	let changes = serde_json::Map::from_iter([
		("activeProfileId".to_owned(), json!(7)),
		("activeProfileName".to_owned(), json!("Example Managed")),
	]);

	seerr
		.set_server_defaults(
			&server_permit("sonarr:0"),
			ServerKind::Sonarr,
			0,
			&changes,
			far(),
		)
		.await?;

	let after = seerr.server_settings_raw(ServerKind::Sonarr, far()).await?;
	assert_eq!(after[0]["activeProfileId"], json!(7));
	assert_eq!(after[0]["activeProfileName"], json!("Example Managed"));
	assert_eq!(after[0]["activeDirectory"], before[0]["activeDirectory"]);
	assert_eq!(after[1], before[1]);
	assert_eq!(rig.mock.writes().len(), 1);
	Ok(())
}

#[tokio::test]
async fn a_permit_for_another_server_sends_nothing() -> TestResult {
	let rig = Rig::start().await?;
	let seerr = rig.seerr(no_cache())?;
	let changes = serde_json::Map::from_iter([("activeProfileId".to_owned(), json!(7))]);
	let naming_id = serde_json::Map::from_iter([("id".to_owned(), json!(3))]);

	let other = seerr
		.set_server_defaults(
			&server_permit("sonarr:1"),
			ServerKind::Sonarr,
			0,
			&changes,
			far(),
		)
		.await;
	let kind = seerr
		.set_server_defaults(
			&server_permit("sonarr:0"),
			ServerKind::Radarr,
			0,
			&changes,
			far(),
		)
		.await;
	let id = seerr
		.set_server_defaults(
			&server_permit("sonarr:0"),
			ServerKind::Sonarr,
			0,
			&naming_id,
			far(),
		)
		.await;

	for refused in [other, kind, id] {
		assert!(matches!(refused, Err(Error::Invalid(_))));
	}
	assert_eq!(rig.mock.requests().len(), 0);
	Ok(())
}
