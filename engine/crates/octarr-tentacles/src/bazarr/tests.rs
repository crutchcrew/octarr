//! The Bazarr tentacle against the mock Bazarr.
//!
//! Like the HTTP layer's tests, only the tests about time run on the paused clock.

use std::time::Duration;

use octarr_core::actions::Target;
use octarr_mocks::Fault;
use octarr_mocks::bazarr::{self as mock, BazarrState, MockBazarr, Offer};
use octarr_mocks::radarr as radarr_mock;
use serde_json::json;

use super::*;
use crate::breaker::BreakerState;
use crate::contract::ContractStatus;
use crate::http::{Class, ErrorClass};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The API key of every mock. The redaction test searches for it.
const KEY: &str = "b4zarr-key-91d7e2c05fa8";

/// Every read the tentacle has, by name.
const READS: [&str; 9] = [
	"system_status",
	"wanted_episodes",
	"wanted_movies",
	"episodes",
	"movie",
	"episode_history",
	"episode_history_of",
	"movie_history",
	"movie_history_of",
];

fn far() -> Instant {
	Instant::now() + Duration::from_secs(30)
}

/// Options that keep nothing, so a test sees each change of the mock at once.
fn no_cache() -> Options {
	Options {
		wanted_ttl: Duration::ZERO,
		subtitles_ttl: Duration::ZERO,
		walk: Walk::default(),
	}
}

/// A walk of the wanted lists in windows of two.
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

/// Four episodes that each lack English, with the ids 201 to 204.
fn four_wanted() -> Vec<serde_json::Value> {
	(1..=4)
		.map(|number| {
			let mut episode = mock::episode(2, 200 + number, 1, number, "Example Episode");
			episode["missing_subtitles"] = json!([mock::language("en", "English")]);

			mock::wanted_episode(&episode, "Another Example Show")
		})
		.collect()
}

struct Rig {
	mock: MockBazarr,
	connector: Connector,
}

impl Rig {
	async fn start() -> Result<Self, Box<dyn std::error::Error>> {
		Ok(Self {
			mock: mock::start(BazarrState::example(KEY)).await?,
			connector: Connector::new()?,
		})
	}

	fn bazarr(&self, options: Options) -> Result<Bazarr, Error> {
		self.bazarr_with_key(KEY, options)
	}

	fn bazarr_with_key(&self, key: &str, options: Options) -> Result<Bazarr, Error> {
		let settings = Bazarr::settings(&self.mock.url(), Secret::new(key))?;

		Ok(Bazarr::new(&self.connector, "main", settings, options))
	}

	/// Runs the read called `name` on a tentacle of its own, so one read's failure cannot open
	/// the breaker for the next.
	async fn read(&self, name: &str, deadline: Instant) -> Result<(), Error> {
		let bazarr = self.bazarr(no_cache())?;
		let window = HistoryWindow::newest(50);

		match name {
			"system_status" => bazarr.system_status(deadline).await.map(drop),
			"wanted_episodes" => bazarr.wanted_episodes(deadline).await.map(drop),
			"wanted_movies" => bazarr.wanted_movies(deadline).await.map(drop),
			"episodes" => bazarr.episodes(1, deadline).await.map(drop),
			"movie" => bazarr.movie(7, deadline).await.map(drop),
			"episode_history" => bazarr.episode_history(window, deadline).await.map(drop),
			"episode_history_of" => bazarr.episode_history_of(101, deadline).await.map(drop),
			"movie_history" => bazarr.movie_history(window, deadline).await.map(drop),
			"movie_history_of" => bazarr.movie_history_of(7, deadline).await.map(drop),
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
async fn reads_what_bazarr_says_about_itself() -> TestResult {
	let rig = Rig::start().await?;
	let bazarr = rig.bazarr(Options::default())?;

	let status = bazarr.system_status(far()).await?;

	assert_eq!(status.bazarr_version, "1.6.3");
	assert_eq!(status.package_version.as_deref(), Some(""));
	assert_eq!(status.sonarr_version.as_deref(), Some("4.0.15.2941"));
	assert_eq!(status.python_version.as_deref(), Some("3.12.0"));
	assert_eq!(status.timezone.as_deref(), Some("Etc/UTC"));
	// Bazarr writes the time it started as seconds with a fraction
	assert_eq!(
		status
			.start_time
			.map(crate::time::Timestamp::as_millisecond),
		Some(1_893_456_000_250)
	);
	Ok(())
}

#[tokio::test]
async fn reads_the_subtitles_of_every_file_of_a_series() -> TestResult {
	let rig = Rig::start().await?;
	let bazarr = rig.bazarr(Options::default())?;

	let episodes = bazarr.episodes(1, far()).await?;
	let unknown = bazarr.episodes(99, far()).await?;

	let has = &episodes[0];
	let lacks = &episodes[1];
	assert_eq!(
		episodes
			.iter()
			.map(|episode| (episode.sonarr_episode_id, episode.season, episode.episode))
			.collect::<Vec<_>>(),
		[(101, 1, 1), (102, 1, 2)]
	);
	assert_eq!(has.sonarr_series_id, 1);
	assert_eq!(has.title.as_deref(), Some("Example Pilot"));
	assert!(has.monitored);
	assert_eq!(
		has.path.as_deref(),
		Some("/tv/Example Show/Season 01/Example Show - S01E01.mkv")
	);
	assert_eq!(has.audio_language[0].code2, "en");
	assert_eq!(has.subtitles.len(), 2);
	assert!(has.subtitles[0].is_embedded());
	assert_eq!(has.subtitles[0].embedded_track_id, Some(2));
	assert_eq!(has.subtitles[0].file_size, 0);
	assert!(!has.subtitles[1].is_embedded());
	assert_eq!(has.subtitles[1].code2, "en");
	assert_eq!(has.subtitles[1].code3.as_deref(), Some("eng"));
	assert_eq!(
		has.subtitles[1].path.as_deref(),
		Some("/tv/Example Show/Season 01/Example Show - S01E01.en.srt")
	);
	assert!(!has.subtitles[1].forced && !has.subtitles[1].hi);
	assert_eq!(has.subtitles[1].file_size, 48_213);
	assert_eq!(has.missing_subtitles, []);
	assert_eq!(lacks.subtitles, []);
	assert_eq!(
		lacks
			.missing_subtitles
			.iter()
			.map(|language| (language.code2.as_str(), language.forced, language.hi))
			.collect::<Vec<_>>(),
		[("en", false, false), ("fr", true, false)]
	);
	assert_eq!(*unknown, []);
	Ok(())
}

#[tokio::test]
async fn reads_the_subtitles_of_a_movie() -> TestResult {
	let rig = Rig::start().await?;
	let bazarr = rig.bazarr(Options::default())?;

	let movie = bazarr.movie(7, far()).await?.ok_or("no movie 7")?;
	let unknown = bazarr.movie(99, far()).await?;

	assert_eq!(movie.radarr_id, 7);
	assert_eq!(movie.title.as_deref(), Some("Example Movie"));
	assert_eq!(movie.year.as_deref(), Some("2030"));
	assert_eq!(movie.profile_id, Some(1));
	assert_eq!(
		movie.path.as_deref(),
		Some("/movies/Example Movie (2030)/Example Movie (2030).mkv")
	);
	assert_eq!(movie.subtitles.len(), 1);
	assert!(movie.subtitles[0].hi);
	assert!(!movie.subtitles[0].forced);
	assert_eq!(
		movie.subtitles[0].path.as_deref(),
		Some("/movies/Example Movie (2030)/Example Movie (2030).en.hi.srt")
	);
	assert_eq!(movie.missing_subtitles.len(), 1);
	assert_eq!(movie.missing_subtitles[0].code2, "fr");
	assert_eq!(unknown, None);
	Ok(())
}

#[tokio::test]
async fn reads_what_lacks_subtitles() -> TestResult {
	let rig = Rig::start().await?;
	let bazarr = rig.bazarr(Options::default())?;

	let episodes = bazarr.wanted_episodes(far()).await?;
	let movies = bazarr.wanted_movies(far()).await?;

	assert!(!episodes.shift_seen);
	assert_eq!(episodes.records.len(), 1);
	assert_eq!(episodes.records[0].sonarr_episode_id, 102);
	assert_eq!(episodes.records[0].sonarr_series_id, 1);
	assert_eq!(
		episodes.records[0].series_title.as_deref(),
		Some("Example Show")
	);
	assert_eq!(episodes.records[0].episode_number.as_deref(), Some("1x2"));
	assert_eq!(episodes.records[0].series_type, SeriesType::Standard);
	assert_eq!(
		episodes.records[0]
			.missing_subtitles
			.iter()
			.map(|language| (language.name.as_deref(), language.forced))
			.collect::<Vec<_>>(),
		[(Some("English"), false), (Some("French"), true)]
	);
	assert!(!movies.shift_seen);
	assert_eq!(movies.records.len(), 1);
	assert_eq!(movies.records[0].radarr_id, 7);
	assert_eq!(movies.records[0].title.as_deref(), Some("Example Movie"));
	assert_eq!(movies.records[0].missing_subtitles[0].code2, "fr");
	Ok(())
}

#[tokio::test]
async fn reads_the_history_a_window_at_a_time_or_for_one_record() -> TestResult {
	let rig = Rig::start().await?;
	let bazarr = rig.bazarr(Options::default())?;

	let episodes = bazarr
		.episode_history(HistoryWindow::newest(10), far())
		.await?;
	let newest = bazarr
		.movie_history(HistoryWindow::newest(1), far())
		.await?;
	let window = HistoryWindow {
		start: 1,
		length: 1,
	};
	let older = bazarr.movie_history(window, far()).await?;
	let of_movie = bazarr.movie_history_of(7, far()).await?;
	let of_episode = bazarr.episode_history_of(101, far()).await?;
	let of_another = bazarr.episode_history_of(102, far()).await?;

	assert_eq!(episodes.total, Some(1));
	assert_eq!(episodes.records.len(), 1);
	assert_eq!(episodes.records[0].sonarr_episode_id, 101);
	assert_eq!(episodes.records[0].action, HistoryAction::Downloaded);
	assert_eq!(
		episodes.records[0].provider.as_deref(),
		Some("exampleprovider")
	);
	assert_eq!(episodes.records[0].score.as_deref(), Some("95.83%"));
	assert_eq!(
		episodes.records[0]
			.language
			.as_ref()
			.map(|language| language.code2.as_str()),
		Some("en")
	);
	assert_eq!(
		episodes.records[0].subtitles_path.as_deref(),
		Some("/tv/Example Show/Season 01/Example Show - S01E01.en.srt")
	);
	assert_eq!(episodes.records[0].at.as_deref(), Some("01/31/30 13:45:00"));
	assert_eq!(episodes.records[0].ago.as_deref(), Some("3 hours ago"));
	assert_eq!(episodes.records[0].matches.len(), 4);
	assert_eq!(episodes.records[0].dont_matches, ["hash"]);
	// The total counts every event, whatever the window
	assert_eq!((newest.total, newest.records.len()), (Some(2), 1));
	assert_eq!(newest.records[0].action, HistoryAction::Upgraded);
	assert!(newest.records[0].upgradable);
	assert_eq!(older.records[0].action, HistoryAction::Downloaded);
	assert_eq!(older.records[0].at.as_deref(), Some("01/29/30 08:00:00"));
	assert_eq!(of_movie.len(), 2);
	assert!(of_movie.iter().all(|event| event.radarr_id == 7));
	assert_eq!(of_episode, episodes.records);
	assert_eq!(of_another, []);
	Ok(())
}

/// Bazarr takes an id of 0 as no id and a length of 0 as no window, and answers either with
/// everything it has. Such a call is refused before it is sent.
#[tokio::test]
async fn refuses_an_id_or_a_window_that_bazarr_would_read_as_everything() -> TestResult {
	let rig = Rig::start().await?;
	let bazarr = rig.bazarr(no_cache())?;
	let empty = HistoryWindow::newest(0);

	let refused = [
		bazarr.episodes(0, far()).await.err(),
		bazarr.movie(-7, far()).await.err(),
		bazarr.episode_history_of(0, far()).await.err(),
		bazarr.movie_history_of(0, far()).await.err(),
		bazarr.episode_history(empty, far()).await.err(),
		bazarr.movie_history(empty, far()).await.err(),
	];

	assert!(
		refused
			.iter()
			.all(|error| matches!(error, Some(Error::Invalid(_)))),
		"{refused:?}"
	);
	assert_eq!(rig.mock.requests(), []);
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
			.map(|request| (request.path.as_str(), request.query.as_str()))
			.collect::<Vec<_>>(),
		[
			("/api/system/status", ""),
			("/api/episodes/wanted", "start=0&length=250"),
			("/api/movies/wanted", "start=0&length=250"),
			("/api/episodes", "seriesid%5B%5D=1"),
			("/api/movies", "radarrid%5B%5D=7"),
			("/api/episodes/history", "start=0&length=50"),
			("/api/episodes/history", "episodeid=101"),
			("/api/movies/history", "start=0&length=50"),
			("/api/movies/history", "radarrid=7"),
		]
	);
	assert!(
		requests
			.iter()
			.all(|request| request.authorized && request.method == "GET")
	);
	assert_eq!(rig.mock.writes(), []);
	assert_eq!(audit.writes_sent(), 0);
	assert_eq!(audit.notifications_sent(), 0);
	assert!(audit.rows.iter().all(|row| row.class == Class::Read));
	assert_eq!(audit.requests_sent(), u64::try_from(requests.len())?);
	Ok(())
}

#[tokio::test]
async fn a_wanted_list_is_read_window_by_window() -> TestResult {
	let rig = Rig::start().await?;
	let bazarr = rig.bazarr(small_pages())?;
	rig.mock.state().wanted_episodes = four_wanted();
	rig.mock.state().wanted_episodes.push(mock::wanted_episode(
		&mock::episode(2, 205, 1, 5, "Example Episode"),
		"Another Example Show",
	));

	let wanted = bazarr.wanted_episodes(far()).await?;

	assert!(!wanted.shift_seen);
	assert_eq!(wanted.walks, 1);
	// Bazarr lists the newest id first
	assert_eq!(
		wanted
			.records
			.iter()
			.map(|episode| episode.sonarr_episode_id)
			.collect::<Vec<_>>(),
		[205, 204, 203, 202, 201]
	);
	assert_eq!(
		rig.mock
			.requests_to("/api/episodes/wanted")
			.iter()
			.map(|request| request.query.clone())
			.collect::<Vec<_>>(),
		["start=0&length=2", "start=2&length=2", "start=4&length=2"]
	);
	Ok(())
}

#[tokio::test]
async fn a_wanted_list_that_moves_between_two_windows_is_read_again_and_is_whole() -> TestResult {
	let rig = Rig::start().await?;
	let bazarr = rig.bazarr(small_pages())?;
	rig.mock.state().wanted_episodes = four_wanted();
	rig.mock
		.inject_times("/api/episodes/wanted", Fault::ReorderPages, 2);

	let wanted = bazarr.wanted_episodes(far()).await?;

	let mut ids: Vec<i64> = wanted
		.records
		.iter()
		.map(|episode| episode.sonarr_episode_id)
		.collect();
	ids.sort_unstable();
	assert!(!wanted.shift_seen);
	assert_eq!(wanted.walks, 2);
	assert_eq!(ids, [201, 202, 203, 204]);
	assert_eq!(rig.mock.requests_to("/api/episodes/wanted").len(), 4);
	Ok(())
}

#[tokio::test]
async fn a_wanted_list_that_never_holds_still_is_returned_and_flagged() -> TestResult {
	let rig = Rig::start().await?;
	let bazarr = rig.bazarr(small_pages())?;
	rig.mock.state().wanted_episodes = four_wanted();
	rig.mock.inject("/api/episodes/wanted", Fault::ReorderPages);

	let wanted = bazarr.wanted_episodes(far()).await?;

	assert!(wanted.shift_seen);
	assert_eq!(wanted.walks, 3);
	assert_ne!(wanted.records, []);
	assert_eq!(rig.mock.requests_to("/api/episodes/wanted").len(), 6);
	Ok(())
}

#[tokio::test]
async fn callers_inside_the_freshness_window_share_one_request() -> TestResult {
	let rig = Rig::start().await?;
	let bazarr = rig.bazarr(Options::default())?;

	let (first, second) = tokio::join!(bazarr.episodes(1, far()), bazarr.episodes(1, far()));
	let third = bazarr.episodes(1, far()).await?;
	let other_series = bazarr.episodes(2, far()).await?;
	let (wanted, movie) = tokio::join!(bazarr.wanted_episodes(far()), bazarr.movie(7, far()));
	let wanted_again = bazarr.wanted_episodes(far()).await?;
	let movie_again = bazarr.movie(7, far()).await?.ok_or("no movie 7")?;

	assert!(Arc::ptr_eq(&first?, &second?));
	assert_eq!(third.len(), 2);
	assert_eq!(*other_series, []);
	assert!(Arc::ptr_eq(&wanted?, &wanted_again));
	assert!(Arc::ptr_eq(&movie?.ok_or("no movie 7")?, &movie_again));
	// One request per series, and one each for the list and the movie
	assert_eq!(rig.mock.requests_to("/api/episodes").len(), 2);
	assert_eq!(rig.mock.requests_to("/api/episodes/wanted").len(), 1);
	assert_eq!(rig.mock.requests_to("/api/movies").len(), 1);
	Ok(())
}

#[tokio::test]
async fn a_refused_key_is_auth_and_is_not_sent_again() -> TestResult {
	let rig = Rig::start().await?;
	let bazarr = rig.bazarr_with_key("not-the-key", no_cache())?;

	let first = bazarr.episodes(1, far()).await;
	let second = bazarr.episodes(1, far()).await;

	assert_eq!(first, Err(Error::Auth { code: 401 }));
	assert!(matches!(second, Err(Error::BreakerOpen { .. })));
	assert_eq!(rig.mock.requests().len(), 1);
	assert_eq!(bazarr.health().breaker.state, BreakerState::Open);
	assert!(bazarr.health().breaker.refused_credential);
	Ok(())
}

#[tokio::test]
async fn an_injected_401_is_auth_on_every_read() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::Unauthorized);

	let classes = rig.classes(Duration::from_secs(30)).await?;

	assert_eq!(classes, [Some(ErrorClass::Auth); 9]);
	Ok(())
}

#[tokio::test]
async fn an_injected_5xx_is_status_on_every_read() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::ServerError(503));

	let classes = rig.classes(Duration::from_secs(30)).await?;
	let one = rig.read("wanted_movies", far()).await;

	assert_eq!(classes, [Some(ErrorClass::Status); 9]);
	assert!(matches!(one, Err(Error::Status { code: 503, .. })));
	Ok(())
}

#[tokio::test]
async fn an_injected_reset_is_reset_on_every_read() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::Reset);

	let classes = rig.classes(Duration::from_secs(30)).await?;

	assert_eq!(classes, [Some(ErrorClass::Reset); 9]);
	Ok(())
}

#[tokio::test]
async fn injected_malformed_json_is_decode_on_every_read() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::MalformedJson);

	let classes = rig.classes(Duration::from_secs(30)).await?;

	assert_eq!(classes, [Some(ErrorClass::Decode); 9]);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_injected_timeout_is_timeout_on_every_read_at_the_deadline() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::Timeout);
	let started = Instant::now();

	let classes = rig.classes(Duration::from_secs(5)).await?;

	assert_eq!(classes, [Some(ErrorClass::Timeout); 9]);
	assert_eq!(started.elapsed(), Duration::from_secs(45));
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_injected_slow_body_is_cut_off_at_the_deadline() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock
		.inject("*", Fault::SlowBody(Duration::from_secs(60)));

	let classes = rig.classes(Duration::from_secs(5)).await?;

	assert_eq!(classes, [Some(ErrorClass::Timeout); 9]);
	Ok(())
}

#[tokio::test]
async fn an_injected_slow_body_that_arrives_in_time_is_read_whole() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::SlowBody(Duration::ZERO));
	let bazarr = rig.bazarr(no_cache())?;

	let classes = rig.classes(Duration::from_secs(30)).await?;
	let episodes = bazarr.episodes(1, far()).await?;

	assert_eq!(classes, [None; 9]);
	assert_eq!(episodes.len(), 2);
	Ok(())
}

#[tokio::test]
async fn an_injected_unknown_enum_value_reads_as_unknown() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::UnknownEnum);
	let bazarr = rig.bazarr(no_cache())?;

	let classes = rig.classes(Duration::from_secs(30)).await?;
	let wanted = bazarr.wanted_episodes(far()).await?;

	assert_eq!(classes, [None; 9]);
	assert_eq!(wanted.records.len(), 1);
	assert_eq!(
		wanted.records[0].series_type,
		SeriesType::Unknown("valueFromTheFuture".to_owned())
	);
	assert_eq!(wanted.records[0].missing_subtitles.len(), 2);
	Ok(())
}

/// The action of a history event is a number, which the fault that rewrites enum values leaves
/// alone. This bends the records instead.
#[tokio::test]
async fn an_action_this_build_does_not_know_is_kept_as_bazarr_wrote_it() -> TestResult {
	let rig = Rig::start().await?;
	let bazarr = rig.bazarr(no_cache())?;
	let mut actions = Vec::new();

	for action in [
		json!(0),
		json!(7),
		json!(99),
		json!("3"),
		json!("merged"),
		json!(null),
	] {
		let mut event = mock::episode_history_event(1, 101, "Example Show", 1);
		event["action"] = action;
		rig.mock.state().episode_history = vec![event];

		let history = bazarr.episode_history_of(101, far()).await?;
		actions.push(history[0].action.clone());
	}

	assert_eq!(
		actions,
		[
			HistoryAction::Deleted,
			HistoryAction::Extracted,
			HistoryAction::Unknown("99".to_owned()),
			HistoryAction::Upgraded,
			HistoryAction::Unknown("merged".to_owned()),
			HistoryAction::default(),
		]
	);
	Ok(())
}

#[tokio::test]
async fn odd_records_do_not_fail_a_list() -> TestResult {
	let rig = Rig::start().await?;
	let bazarr = rig.bazarr(no_cache())?;
	// Bazarr writes null for whatever it does not know, booleans and numbers included
	rig.mock.state().episodes.push(json!({
		"sonarrEpisodeId": 109,
		"sonarrSeriesId": 1,
		"season": null,
		"episode": null,
		"title": null,
		"monitored": null,
		"path": null,
		"audio_language": null,
		"subtitles": [{ "code2": null, "path": null, "forced": null, "hi": null, "file_size": null }],
		"missing_subtitles": null,
		"aFieldFromTheFuture": { "nested": [1, 2, 3] },
	}));
	rig.mock
		.state()
		.wanted_movies
		.push(json!({ "radarrId": 9 }));
	rig.mock.state().movie_history.push(json!({
		"radarrId": 9,
		"language": { "name": null, "code2": null, "code3": null, "forced": null, "hi": null },
		"matches": null,
	}));

	let episodes = bazarr.episodes(1, far()).await?;
	let wanted = bazarr.wanted_movies(far()).await?;
	let history = bazarr.movie_history_of(9, far()).await?;

	let odd = episodes
		.iter()
		.find(|episode| episode.sonarr_episode_id == 109)
		.ok_or("no episode 109")?;
	let bare = wanted
		.records
		.iter()
		.find(|movie| movie.radarr_id == 9)
		.ok_or("no wanted movie 9")?;
	assert_eq!(episodes.len(), 3);
	assert_eq!((odd.season, odd.episode), (0, 0));
	assert_eq!(odd.title, None);
	assert!(!odd.monitored);
	assert_eq!(odd.path, None);
	assert_eq!(odd.audio_language, []);
	assert_eq!(odd.missing_subtitles, []);
	assert_eq!(odd.subtitles.len(), 1);
	assert_eq!(odd.subtitles[0].code2, "");
	assert!(odd.subtitles[0].is_embedded());
	assert!(!odd.subtitles[0].forced && !odd.subtitles[0].hi);
	assert_eq!(odd.subtitles[0].file_size, 0);
	assert_eq!(bare.title, None);
	assert_eq!(bare.missing_subtitles, []);
	assert_eq!(history.len(), 1);
	assert_eq!(history[0].action, HistoryAction::default());
	assert_eq!(
		history[0]
			.language
			.as_ref()
			.map(|language| language.code2.as_str()),
		Some("")
	);
	assert_eq!(history[0].matches, Vec::<String>::new());
	assert_eq!(history[0].at, None);
	Ok(())
}

#[tokio::test]
async fn the_probe_reads_the_version_and_checks_it_again_when_it_changes() -> TestResult {
	let rig = Rig::start().await?;
	let bazarr = rig.bazarr(no_cache())?;
	let before = bazarr.health();

	let first = bazarr.probe(far()).await;
	let after_first = rig.mock.requests_to("/api/system/status").len();
	let same = bazarr.probe(far()).await;
	let after_same = rig.mock.requests_to("/api/system/status").len();
	rig.mock.state().version = "2.0.0".to_owned();
	let newer = bazarr.probe(far()).await;
	rig.mock.state().version = "1.4.0".to_owned();
	let back = bazarr.probe(far()).await;
	rig.mock.state().version = "1.3.1".to_owned();
	let older = bazarr.probe(far()).await;

	assert_eq!(before.version, None);
	assert_eq!(before.contract, ContractStatus::Unknown);
	assert!(!before.reachable);
	assert_eq!(first.id.to_string(), "bazarr/main");
	assert_eq!(first.version.as_deref(), Some("1.6.3"));
	assert_eq!(first.contract, ContractStatus::Ok);
	assert!(first.reachable);
	assert!(first.last_success.is_some());
	// The check compares the version it was handed and asks nothing more
	assert_eq!(after_first, 1);
	assert_eq!(same.contract, ContractStatus::Ok);
	assert_eq!(after_same, 2);
	assert_eq!(newer.version.as_deref(), Some("2.0.0"));
	assert_eq!(
		newer.contract,
		ContractStatus::Drift(vec![Drift {
			what: "version".to_owned(),
			expected: "1.4 or later, below 2".to_owned(),
			found: "2.0.0".to_owned(),
		}])
	);
	assert_eq!(back.version.as_deref(), Some("1.4.0"));
	assert_eq!(back.contract, ContractStatus::Ok);
	assert!(matches!(older.contract, ContractStatus::Drift(_)));
	assert_eq!(rig.mock.writes(), []);
	Ok(())
}

/// Radarr has no `/api/system/status`, so a Bazarr tentacle pointed at one gets no version at
/// all: the contract stays unknown and the health shows the 404.
#[tokio::test]
async fn the_probe_of_a_radarr_at_the_address_finds_no_bazarr() -> TestResult {
	let radarr = radarr_mock::start(radarr_mock::RadarrState::example(KEY)).await?;
	let connector = Connector::new()?;
	let settings = Bazarr::settings(&radarr.url(), Secret::new(KEY))?;
	let bazarr = Bazarr::new(&connector, "main", settings, no_cache());

	let health = bazarr.probe(far()).await;

	assert_eq!(health.contract, ContractStatus::Unknown);
	assert_eq!(health.version, None);
	assert!(health.reachable);
	assert_eq!(
		health.last_error.map(|error| error.class),
		Some(ErrorClass::Status)
	);
	assert_eq!(radarr.writes(), []);
	Ok(())
}

#[tokio::test]
async fn the_probe_of_an_app_that_fails_shows_in_the_health() -> TestResult {
	let rig = Rig::start().await?;
	let bazarr = rig.bazarr(no_cache())?;
	rig.mock.inject("*", Fault::ServerError(500));

	let failing = bazarr.probe(far()).await;
	rig.mock.clear_faults();
	let working = bazarr.probe(far()).await;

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
	let bazarr = rig.bazarr(no_cache())?;
	let settings = Bazarr::settings(&rig.mock.url(), Secret::new(KEY))?;
	let mut outputs = vec![format!("{bazarr:?}"), format!("{settings:?}")];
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

	// A Bazarr that sends the key where a number should be: the decoder quotes what it found
	rig.mock.clear_faults();
	rig.mock
		.state()
		.wanted_episodes
		.push(json!({ "sonarrEpisodeId": KEY }));
	rig.mock
		.state()
		.wanted_movies
		.push(json!({ "radarrId": KEY }));
	rig.mock
		.state()
		.episode_history
		.push(json!({ "sonarrEpisodeId": KEY }));
	rig.mock
		.state()
		.movie_history
		.push(json!({ "radarrId": KEY }));

	for name in READS {
		if let Err(error) = rig.read(name, far()).await {
			echoes.push(format!("{error} {error:?}"));
		}
	}

	outputs.push(format!("{:?}", bazarr.health()));
	outputs.push(format!("{:?}", rig.connector.audit().snapshot()));
	assert_eq!(outputs.len(), 4 + 4 * READS.len());
	// The two wanted lists and the two windows of history: the mock leaves a record whose id is
	// not a number out of the reads that name one
	assert_eq!(echoes.len(), 4);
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

fn search_permit(instance: &str, kind: &str, id: i64) -> WritePermit {
	WritePermit::for_tests_of(
		operation::SEARCH_SUBTITLES,
		instance,
		Target::new(kind, id.to_string()),
		1,
	)
}

/// The language codes of what `subtitles` holds, in order.
fn codes(subtitles: &[Subtitle]) -> Vec<&str> {
	subtitles
		.iter()
		.map(|subtitle| subtitle.code2.as_str())
		.collect()
}

#[tokio::test]
async fn an_episode_search_sends_one_patch_for_the_one_language() -> TestResult {
	let rig = Rig::start().await?;
	let bazarr = rig.bazarr(no_cache())?;
	let permit = search_permit("main", EPISODE_TARGET, 102);

	bazarr
		.search_episode_subtitles(&permit, 1, 102, "en", far())
		.await?;

	let writes = rig.mock.writes();
	assert_eq!(writes.len(), 1);
	assert_eq!(
		(
			writes[0].method.as_str(),
			writes[0].path.as_str(),
			writes[0].query.as_str()
		),
		(
			"PATCH",
			"/api/episodes/subtitles",
			"seriesid=1&episodeid=102&language=en&forced=False&hi=False"
		)
	);
	assert!(writes[0].authorized);
	assert_eq!(writes[0].body, b"");
	assert_eq!(permit.remaining(), 0);
	assert_eq!(rig.connector.audit().snapshot().writes_sent(), 1);
	Ok(())
}

#[tokio::test]
async fn a_movie_search_sends_one_patch_for_the_one_language() -> TestResult {
	let rig = Rig::start().await?;
	let bazarr = rig.bazarr(no_cache())?;
	let permit = search_permit("main", MOVIE_TARGET, 7);

	bazarr
		.search_movie_subtitles(&permit, 7, "fr", far())
		.await?;

	let writes = rig.mock.writes();
	assert_eq!(writes.len(), 1);
	assert_eq!(
		(
			writes[0].method.as_str(),
			writes[0].path.as_str(),
			writes[0].query.as_str()
		),
		(
			"PATCH",
			"/api/movies/subtitles",
			"radarrid=7&language=fr&forced=False&hi=False"
		)
	);
	assert_eq!(permit.remaining(), 0);
	Ok(())
}

#[tokio::test]
async fn an_episode_search_that_finds_a_subtitle_shows_in_the_next_read() -> TestResult {
	let rig = Rig::start().await?;
	let bazarr = rig.bazarr(Options::default())?;
	rig.mock.state().offer(Offer::Episode(102), "en");
	let before = bazarr.episodes(1, far()).await?;
	let wanted_before = bazarr.wanted_episodes(far()).await?;

	bazarr
		.search_episode_subtitles(
			&search_permit("main", EPISODE_TARGET, 102),
			1,
			102,
			"en",
			far(),
		)
		.await?;
	let after = bazarr.episodes(1, far()).await?;
	let wanted_after = bazarr.wanted_episodes(far()).await?;

	assert_eq!(codes(&before[1].subtitles), Vec::<&str>::new());
	assert_eq!(codes(&after[1].subtitles), ["en"]);
	assert_eq!(
		after[1].subtitles[0].path.as_deref(),
		Some("/tv/Example Show/Season 01/Example Show - S01E02.en.srt")
	);
	// Only the forced French is still missing
	assert_eq!(
		after[1]
			.missing_subtitles
			.iter()
			.map(|language| (language.code2.as_str(), language.forced))
			.collect::<Vec<_>>(),
		[("fr", true)]
	);
	assert_eq!(wanted_before.records[0].missing_subtitles.len(), 2);
	assert_eq!(wanted_after.records[0].missing_subtitles.len(), 1);
	assert_eq!(rig.mock.state().offers, []);
	Ok(())
}

#[tokio::test]
async fn a_movie_search_that_finds_a_subtitle_shows_in_the_next_read() -> TestResult {
	let rig = Rig::start().await?;
	let bazarr = rig.bazarr(Options::default())?;
	rig.mock.state().offer(Offer::Movie(7), "fr");
	let before = bazarr.movie(7, far()).await?.ok_or("no movie")?;

	bazarr
		.search_movie_subtitles(&search_permit("main", MOVIE_TARGET, 7), 7, "fr", far())
		.await?;
	let after = bazarr.movie(7, far()).await?.ok_or("no movie")?;
	let wanted = bazarr.wanted_movies(far()).await?;

	assert_eq!(codes(&before.subtitles), ["en"]);
	assert_eq!(codes(&after.subtitles), ["en", "fr"]);
	assert_eq!(after.missing_subtitles, []);
	assert_eq!(wanted.records, []);
	Ok(())
}

#[tokio::test]
async fn a_search_that_finds_nothing_changes_nothing() -> TestResult {
	let rig = Rig::start().await?;
	let bazarr = rig.bazarr(no_cache())?;
	// An offer for another language and one for another episode
	rig.mock.state().offer(Offer::Episode(102), "de");
	rig.mock.state().offer(Offer::Episode(101), "en");
	rig.mock.state().offer(Offer::Movie(102), "en");
	let before = bazarr.episodes(1, far()).await?;

	bazarr
		.search_episode_subtitles(
			&search_permit("main", EPISODE_TARGET, 102),
			1,
			102,
			"en",
			far(),
		)
		.await?;
	let after = bazarr.episodes(1, far()).await?;

	assert_eq!(after, before);
	assert_eq!(rig.mock.state().offers.len(), 3);
	Ok(())
}

#[tokio::test]
async fn a_search_whose_permit_is_for_something_else_sends_nothing() -> TestResult {
	let rig = Rig::start().await?;
	let bazarr = rig.bazarr(no_cache())?;
	let episode = search_permit("main", EPISODE_TARGET, 102);
	let movie = search_permit("main", MOVIE_TARGET, 7);
	let other_operation = WritePermit::for_tests_of(
		"refresh_item",
		"main",
		Target::new(EPISODE_TARGET, "102"),
		1,
	);

	let results = [
		bazarr
			.search_episode_subtitles(&other_operation, 1, 102, "en", far())
			.await,
		bazarr
			.search_episode_subtitles(
				&search_permit("another", EPISODE_TARGET, 102),
				1,
				102,
				"en",
				far(),
			)
			.await,
		bazarr
			.search_episode_subtitles(&episode, 1, 101, "en", far())
			.await,
		// A movie's permit for an episode of the same number, and the other way
		bazarr
			.search_episode_subtitles(
				&search_permit("main", MOVIE_TARGET, 102),
				1,
				102,
				"en",
				far(),
			)
			.await,
		bazarr
			.search_movie_subtitles(&episode, 102, "en", far())
			.await,
		bazarr
			.search_movie_subtitles(&search_permit("another", MOVIE_TARGET, 7), 7, "en", far())
			.await,
		bazarr.search_movie_subtitles(&movie, 8, "en", far()).await,
	];

	assert_eq!(
		results,
		[
			Err(Error::Invalid("the write permit is for another operation")),
			Err(Error::Invalid("the write permit is for another app")),
			Err(Error::Invalid("the write permit is for another target")),
			Err(Error::Invalid("the write permit is for another target")),
			Err(Error::Invalid("the write permit is for another target")),
			Err(Error::Invalid("the write permit is for another app")),
			Err(Error::Invalid("the write permit is for another target")),
		]
	);
	assert_eq!(rig.mock.requests(), []);
	assert_eq!((episode.remaining(), movie.remaining()), (1, 1));
	Ok(())
}

#[tokio::test]
async fn a_search_for_a_language_or_an_id_that_is_not_one_sends_nothing() -> TestResult {
	let rig = Rig::start().await?;
	let bazarr = rig.bazarr(no_cache())?;
	let permit = WritePermit::for_tests();
	let not_a_code = Err(Error::Invalid(
		"the language is not a code of two or three letters",
	));
	let not_an_id = Err(Error::Invalid("an id is a positive number"));

	let mut results = Vec::new();

	for language in ["", "e", "EN", "engl", "en&hi=True", "e1", "pt-BR"] {
		results.push(
			bazarr
				.search_episode_subtitles(&permit, 1, 102, language, far())
				.await,
		);
		results.push(
			bazarr
				.search_movie_subtitles(&permit, 7, language, far())
				.await,
		);
	}

	let ids = [
		bazarr
			.search_episode_subtitles(&permit, 0, 102, "en", far())
			.await,
		bazarr
			.search_episode_subtitles(&permit, 1, -1, "en", far())
			.await,
		bazarr.search_movie_subtitles(&permit, 0, "en", far()).await,
	];

	assert!(
		results.iter().all(|result| *result == not_a_code),
		"{results:?}"
	);
	assert_eq!(ids, [not_an_id.clone(), not_an_id.clone(), not_an_id]);
	assert_eq!(rig.mock.requests(), []);
	Ok(())
}

#[tokio::test]
async fn a_three_letter_code_is_sent_as_it_is() -> TestResult {
	let rig = Rig::start().await?;
	let bazarr = rig.bazarr(no_cache())?;

	bazarr
		.search_movie_subtitles(&search_permit("main", MOVIE_TARGET, 7), 7, "fra", far())
		.await?;

	assert_eq!(
		rig.mock.writes()[0].query,
		"radarrid=7&language=fra&forced=False&hi=False"
	);
	Ok(())
}

#[tokio::test]
async fn a_search_for_what_bazarr_does_not_know_is_its_404() -> TestResult {
	let rig = Rig::start().await?;
	let bazarr = rig.bazarr(no_cache())?;

	let episode = bazarr
		.search_episode_subtitles(
			&search_permit("main", EPISODE_TARGET, 999),
			1,
			999,
			"en",
			far(),
		)
		.await;
	let movie = bazarr
		.search_movie_subtitles(&search_permit("main", MOVIE_TARGET, 999), 999, "en", far())
		.await;

	assert!(
		matches!(episode, Err(Error::Status { code: 404, .. })),
		"{episode:?}"
	);
	assert!(
		matches!(movie, Err(Error::Status { code: 404, .. })),
		"{movie:?}"
	);
	assert_eq!(rig.mock.writes().len(), 2);
	Ok(())
}
