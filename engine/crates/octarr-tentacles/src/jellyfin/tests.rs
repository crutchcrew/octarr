//! The Jellyfin tentacle against the mock Jellyfin.
//!
//! Like the HTTP layer's tests, only the tests about time run on the paused clock.

use std::time::Duration;

use octarr_mocks::Fault;
use octarr_mocks::jellyfin::{self as mock, JellyfinState, MockJellyfin};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use octarr_core::actions::Target;

use super::*;
use crate::breaker::BreakerState;
use crate::contract::ContractStatus;
use crate::http::{Class, ErrorClass};
use crate::time::Timestamp;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The API key of every mock. The redaction test searches for it.
const KEY: &str = "j3llyf1n-key-41c8e02d9a5b";

/// Every read the tentacle has that answers with JSON, by name. A picture is the other one.
const READS: [&str; 6] = [
	"system_info",
	"virtual_folders",
	"users",
	"items",
	"item",
	"programmes",
];

/// The query every read of items starts with.
const ITEMS_QUERY: &str = "fields=Path%2CProviderIds%2CMediaStreams%2CDateCreated%2CParentId&enableUserData=false&enableImages=true&enableImageTypes=Primary&imageTypeLimit=1";

fn far() -> Instant {
	Instant::now() + Duration::from_secs(30)
}

/// Options that keep nothing, so a test sees each change of the mock at once.
fn no_cache() -> Options {
	Options {
		libraries_ttl: Duration::ZERO,
		users_ttl: Duration::ZERO,
		items_ttl: Duration::ZERO,
		walk: Walk::default(),
	}
}

/// A walk in pages of `page_size`.
fn pages_of(page_size: u32, max_walks: u32, max_pages: u32) -> Options {
	Options {
		walk: Walk {
			page_size,
			max_walks,
			max_pages,
		},
		..no_cache()
	}
}

/// The id of the example's movie library.
fn movies() -> String {
	mock::id(1)
}

/// The id of the example's show library.
fn shows() -> String {
	mock::id(2)
}

const SHOW_KINDS: [ItemKind; 3] = [ItemKind::Series, ItemKind::Season, ItemKind::Episode];

struct Rig {
	mock: MockJellyfin,
	connector: Connector,
}

impl Rig {
	async fn start() -> Result<Self, Box<dyn std::error::Error>> {
		Ok(Self {
			mock: mock::start(JellyfinState::example(KEY)).await?,
			connector: Connector::new()?,
		})
	}

	fn jellyfin(&self, options: Options) -> Result<Jellyfin, Error> {
		self.jellyfin_with_key(KEY, options)
	}

	fn jellyfin_with_key(&self, key: &str, options: Options) -> Result<Jellyfin, Error> {
		let settings = Jellyfin::settings(&self.mock.url(), Secret::new(key))?;

		Ok(Jellyfin::new(&self.connector, "main", settings, options))
	}

	/// Runs the read called `name` on a tentacle of its own, so one read's failure cannot open
	/// the breaker for the next.
	async fn read(&self, name: &str, deadline: Instant) -> Result<(), Error> {
		let jellyfin = self.jellyfin(no_cache())?;

		match name {
			"system_info" => jellyfin.system_info(deadline).await.map(drop),
			"virtual_folders" => jellyfin.virtual_folders(deadline).await.map(drop),
			"users" => jellyfin.users(deadline).await.map(drop),
			"items" => jellyfin
				.items(&movies(), &[ItemKind::Movie], deadline)
				.await
				.map(drop),
			"item" => jellyfin.item(&mock::id(101), deadline).await.map(drop),
			"programmes" => jellyfin.programmes(deadline).await.map(drop),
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

fn ids(items: &[Item]) -> Vec<&str> {
	items.iter().map(|item| item.id.as_str()).collect()
}

#[tokio::test]
async fn reads_the_libraries_with_their_settings() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(Options::default())?;

	let info = jellyfin.system_info(far()).await?;
	let folders = jellyfin.virtual_folders(far()).await?;

	assert_eq!(info.version, "12.4.0");
	assert_eq!(info.product_name.as_deref(), Some("Jellyfin Server"));
	assert_eq!(info.server_name.as_deref(), Some("example-server"));
	assert_eq!(info.startup_wizard_completed, Some(true));
	assert!(!info.has_pending_restart);
	assert_eq!(
		folders
			.iter()
			.map(|folder| (
				folder.name.as_str(),
				folder.item_id.clone(),
				folder.collection_type.clone()
			))
			.collect::<Vec<_>>(),
		[
			("Example Movies", Some(movies()), CollectionType::Movies),
			("Example Shows", Some(shows()), CollectionType::TvShows),
		]
	);
	assert_eq!(folders[0].locations, ["/media/movies"]);
	assert_eq!(folders[0].refresh_status, RefreshStatus::Idle);
	assert_eq!(folders[0].refresh_progress, None);
	let options = folders[0].library_options.as_ref().ok_or("no options")?;
	assert_eq!(options.enabled, Some(true));
	assert_eq!(options.enable_realtime_monitor, Some(true));
	assert_eq!(
		options.path_infos.as_ref().map(|paths| paths
			.iter()
			.map(|path| path.path.as_deref())
			.collect::<Vec<_>>()),
		Some(vec![Some("/media/movies")])
	);
	assert_eq!(options.save_local_metadata, Some(false));
	assert_eq!(options.preferred_metadata_language.as_deref(), Some("en"));
	assert_eq!(options.metadata_country_code.as_deref(), Some("US"));
	assert_eq!(options.automatic_refresh_interval_days, Some(0));
	assert_eq!(
		options.subtitle_download_languages,
		Some(vec!["eng".to_owned()])
	);
	assert_eq!(
		options.skip_subtitles_if_embedded_subtitles_present,
		Some(false)
	);
	assert_eq!(options.skip_subtitles_if_audio_track_matches, Some(true));
	assert_eq!(options.require_perfect_subtitle_match, Some(true));
	assert_eq!(options.save_subtitles_with_media, Some(true));
	assert_eq!(
		options.allow_embedded_subtitles,
		Some(EmbeddedSubtitles::AllowAll)
	);
	assert_eq!(options.other["SeasonZeroDisplayName"], json!("Specials"));
	Ok(())
}

#[tokio::test]
async fn reads_the_users_with_what_each_set_for_playback() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(Options::default())?;
	let signed_in: Timestamp = "2029-12-04T08:00:00Z".parse()?;

	let users = jellyfin.users(far()).await?;

	assert_eq!(
		users
			.iter()
			.map(|user| (user.id.clone(), user.name.as_deref()))
			.collect::<Vec<_>>(),
		[
			(mock::id(901), Some("example-admin")),
			(mock::id(902), Some("example-viewer")),
		]
	);
	let admin = users[0].configuration.as_ref().ok_or("no configuration")?;
	let viewer = users[1].configuration.as_ref().ok_or("no configuration")?;
	// Jellyfin leaves a language that is not set out of the answer
	assert_eq!(admin.audio_language_preference, None);
	assert_eq!(admin.play_default_audio_track, Some(true));
	assert_eq!(admin.subtitle_language_preference, None);
	assert_eq!(admin.subtitle_mode, Some(SubtitleMode::Default));
	assert_eq!(admin.remember_audio_selections, Some(true));
	assert_eq!(admin.remember_subtitle_selections, Some(true));
	assert_eq!(viewer.audio_language_preference.as_deref(), Some("jpn"));
	assert_eq!(viewer.play_default_audio_track, Some(false));
	assert_eq!(viewer.subtitle_language_preference.as_deref(), Some("eng"));
	assert_eq!(viewer.subtitle_mode, Some(SubtitleMode::Always));
	assert_eq!(
		users
			.iter()
			.map(|user| user.policy.as_ref().map(|policy| policy.is_administrator))
			.collect::<Vec<_>>(),
		[Some(true), Some(false)]
	);
	assert_eq!(
		users[0].policy.as_ref().map(|policy| policy.is_disabled),
		Some(false)
	);
	assert_eq!(users[0].last_login_date, Some(signed_in));
	assert!(users[0].last_activity_date.is_some());
	Ok(())
}

#[tokio::test]
async fn reads_the_movies_of_a_library_with_their_files_and_streams() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(Options::default())?;
	let first_seen: Timestamp = "2029-12-01T01:41:00Z".parse()?;

	let library = jellyfin.items(&movies(), &[ItemKind::Movie], far()).await?;

	assert!(!library.shift_seen());
	assert_eq!(library.walks(), 1);
	assert_eq!(
		ids(library.items()),
		[mock::id(101), mock::id(102), mock::id(103)]
	);
	let movie = &library.items()[0];
	assert_eq!(movie.name.as_deref(), Some("Example Movie One"));
	assert_eq!(movie.kind, ItemKind::Movie);
	assert_eq!(movie.location_type, LocationType::FileSystem);
	assert_eq!(
		movie.path.as_deref(),
		Some("/media/movies/Example Movie One (2029)/Example Movie One (2029).mkv")
	);
	assert_eq!(movie.container.as_deref(), Some("mkv"));
	assert_eq!(movie.provider_id("tmdb"), Some("1001"));
	assert_eq!(movie.provider_id("IMDB"), Some("tt0001001"));
	assert_eq!(movie.provider_id("tvdb"), None);
	assert_eq!(movie.run_time_ticks, Some(54_000_000_000));
	assert_eq!(movie.run_time(), Some(Duration::from_mins(90)));
	assert_eq!(movie.date_created, Some(first_seen));
	assert_eq!(movie.production_year, Some(2029));
	assert!(movie.premiere_date.is_some());
	// A movie hangs under the folder its library reads, not under the library
	assert_eq!(movie.parent_id, Some(mock::id(11)));
	assert_eq!(movie.series_id, None);
	assert_eq!(movie.index_number, None);
	assert_eq!(
		movie
			.media_streams
			.iter()
			.map(|stream| (
				stream.index,
				stream.kind.clone(),
				stream.codec.as_deref(),
				stream.language.as_deref(),
				stream.is_default
			))
			.collect::<Vec<_>>(),
		[
			(0, StreamKind::Video, Some("hevc"), None, true),
			(1, StreamKind::Audio, Some("eac3"), Some("eng"), true),
			(2, StreamKind::Subtitle, Some("subrip"), Some("eng"), false),
		]
	);
	assert_eq!(movie.media_streams[0].width, Some(1920));
	assert_eq!(movie.media_streams[0].height, Some(1080));
	assert_eq!(movie.media_streams[1].channels, Some(6));
	assert_eq!(movie.media_streams[1].bit_rate, Some(640_000));
	let dubbed = &library.items()[1];
	assert_eq!(
		dubbed
			.media_streams
			.iter()
			.map(|stream| (
				stream.language.as_deref(),
				stream.is_default,
				stream.is_forced
			))
			.collect::<Vec<_>>(),
		[
			(None, true, false),
			(Some("jpn"), true, false),
			(Some("eng"), false, false),
			(Some("eng"), false, true),
		]
	);
	assert_eq!(
		rig.mock.requests_to("/Items")[0].query,
		format!(
			"{ITEMS_QUERY}&parentId={}&includeItemTypes=Movie&recursive=true&sortBy=DateCreated\
			 &sortOrder=Ascending&enableTotalRecordCount=true&startIndex=0&limit=250",
			movies()
		)
	);
	Ok(())
}

#[tokio::test]
async fn reads_a_show_with_its_seasons_and_episodes() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(Options::default())?;

	let library = jellyfin.items(&shows(), &SHOW_KINDS, far()).await?;
	let episodes = jellyfin
		.items(&shows(), &[ItemKind::Episode], far())
		.await?;

	assert_eq!(
		library
			.items()
			.iter()
			.map(|item| (
				item.kind.clone(),
				item.index_number,
				item.parent_index_number
			))
			.collect::<Vec<_>>(),
		[
			(ItemKind::Series, None, None),
			(ItemKind::Season, Some(1), None),
			(ItemKind::Episode, Some(1), Some(1)),
			(ItemKind::Episode, Some(2), Some(1)),
			(ItemKind::Episode, Some(3), Some(1)),
		]
	);
	let (show, season, episode, missing) = (
		&library.items()[0],
		&library.items()[1],
		&library.items()[2],
		&library.items()[4],
	);
	assert_eq!(show.provider_id("Tmdb"), Some("2001"));
	assert_eq!(show.provider_id("Tvdb"), Some("300001"));
	assert_eq!(show.path.as_deref(), Some("/media/shows/Example Show"));
	assert_eq!(show.media_streams, []);
	assert_eq!(season.parent_id.as_ref(), Some(&show.id));
	assert_eq!(season.series_id.as_ref(), Some(&show.id));
	assert_eq!(episode.parent_id.as_ref(), Some(&season.id));
	assert_eq!(episode.season_id.as_ref(), Some(&season.id));
	assert_eq!(episode.series_id.as_ref(), Some(&show.id));
	assert_eq!(episode.series_name.as_deref(), Some("Example Show"));
	assert_eq!(
		episode.path.as_deref(),
		Some("/media/shows/Example Show/Season 01/Example Show - S01E01.mkv")
	);
	assert_eq!(episode.index_number_end, None);
	assert_eq!(episode.media_streams.len(), 3);
	// An episode that has aired and has no file
	assert_eq!(missing.location_type, LocationType::Virtual);
	assert_eq!(missing.path, None);
	assert_eq!(missing.run_time(), None);
	assert_eq!(missing.media_streams, []);
	assert_eq!(
		ids(episodes.items()),
		[mock::id(221), mock::id(222), mock::id(223)]
	);
	Ok(())
}

#[tokio::test]
async fn looks_an_item_up_by_path_by_provider_id_and_by_id_without_a_request() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(Options::default())?;
	let hyphened = "00000000-0000-0000-0000-0000000000DD";

	let library = jellyfin.items(&shows(), &SHOW_KINDS, far()).await?;
	let walked = rig.mock.requests().len();
	let by_path: Vec<&Item> = library
		.by_path("/media/shows/Example Show/Season 01/Example Show - S01E02.mkv")
		.collect();
	let other_case = library
		.by_path("/media/shows/example show/Season 01/Example Show - S01E02.mkv")
		.count();
	let the_show: Vec<&Item> = library.by_provider_id("tmdb", "2001").collect();
	let an_episode: Vec<&Item> = library.by_provider_id("TVDB", "901002").collect();
	let no_such_id = library.by_provider_id("tmdb", "9999").count();
	let no_such_provider = library.by_provider_id("imdb", "2001").count();
	let by_id = library.by_id(&mock::id(211));
	let by_hyphened_id = library.by_id(hyphened);
	let not_there = library.by_id(&mock::id(101));

	assert_eq!(walked, 1);
	assert_eq!(by_path.len(), 1);
	assert_eq!(by_path[0].id, mock::id(222));
	assert_eq!(other_case, 0);
	assert_eq!(the_show.len(), 1);
	assert_eq!(the_show[0].kind, ItemKind::Series);
	assert_eq!(an_episode.len(), 1);
	assert_eq!(an_episode[0].id, mock::id(222));
	assert_eq!(no_such_id, 0);
	assert_eq!(no_such_provider, 0);
	assert_eq!(by_id.map(|item| item.kind.clone()), Some(ItemKind::Season));
	assert_eq!(
		by_hyphened_id.map(|item| item.id.clone()),
		Some(mock::id(221))
	);
	assert_eq!(not_there, None);
	assert_eq!(rig.mock.requests().len(), walked);
	Ok(())
}

#[tokio::test]
async fn two_items_with_one_path_or_one_provider_id_are_both_found() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(no_cache())?;
	{
		let mut state = rig.mock.state();
		// One file that holds two episodes is two items with one path
		let path = state.items[5]["Path"].clone();
		state.items[6]["Path"] = path;
		// A movie that is in the library twice
		let provider_ids = state.items[1]["ProviderIds"].clone();
		state.items[3]["ProviderIds"] = provider_ids;
	}

	let episodes = jellyfin
		.items(&shows(), &[ItemKind::Episode], far())
		.await?;
	let films = jellyfin.items(&movies(), &[ItemKind::Movie], far()).await?;
	let at_path: Vec<&Item> = episodes
		.by_path("/media/shows/Example Show/Season 01/Example Show - S01E01.mkv")
		.collect();
	let with_id: Vec<&Item> = films.by_provider_id("tmdb", "1001").collect();

	assert_eq!(
		at_path
			.iter()
			.map(|item| item.index_number)
			.collect::<Vec<_>>(),
		[Some(1), Some(2)]
	);
	assert_eq!(
		with_id
			.iter()
			.map(|item| item.id.clone())
			.collect::<Vec<_>>(),
		[mock::id(101), mock::id(103)]
	);
	Ok(())
}

#[tokio::test]
async fn reads_one_item_by_its_id() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(no_cache())?;

	let movie = jellyfin
		.item(&mock::id(102), far())
		.await?
		.ok_or("no movie")?;
	let hyphened = jellyfin
		.item("00000000-0000-0000-0000-0000000000D3", far())
		.await?
		.ok_or("no season")?;
	let absent = jellyfin.item(&mock::id(4242), far()).await?;

	assert_eq!(movie.name.as_deref(), Some("Example Movie Two"));
	assert_eq!(movie.provider_id("tmdb"), Some("1002"));
	assert_eq!(movie.media_streams.len(), 4);
	assert!(movie.path.is_some());
	assert!(movie.date_created.is_some());
	assert_eq!(movie.parent_id, Some(mock::id(11)));
	assert_eq!(hyphened.kind, ItemKind::Season);
	assert_eq!(hyphened.index_number, Some(1));
	assert_eq!(absent, None);
	let requests = rig.mock.requests();
	assert_eq!(
		requests
			.iter()
			.map(|request| (request.path.as_str(), request.query.clone()))
			.collect::<Vec<_>>(),
		[
			("/Items", format!("{ITEMS_QUERY}&ids={}", mock::id(102))),
			("/Items", format!("{ITEMS_QUERY}&ids={}", mock::id(211))),
			("/Items", format!("{ITEMS_QUERY}&ids={}", mock::id(4242))),
		]
	);
	Ok(())
}

#[tokio::test]
async fn an_id_or_a_kind_that_would_ask_for_more_is_refused_before_anything_is_sent() -> TestResult
{
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(no_cache())?;
	let two_ids = format!("{},{}", mock::id(101), mock::id(102));
	let two_kinds = [ItemKind::Unknown("Movie,Series".to_owned())];
	let no_name = [ItemKind::Movie, ItemKind::default()];

	let not_an_id = jellyfin.item("not-an-id", far()).await;
	let several = jellyfin.item(&two_ids, far()).await;
	let short = jellyfin.item("abc123", far()).await;
	let no_library = jellyfin.items("", &[ItemKind::Movie], far()).await;
	let no_kinds = jellyfin.items(&movies(), &[], far()).await;
	let smuggled = jellyfin.items(&movies(), &two_kinds, far()).await;
	let nameless = jellyfin.items(&movies(), &no_name, far()).await;
	let sent = rig.mock.requests().len();
	// A kind this build does not know is still a kind to ask for
	let newer = jellyfin
		.items(
			&movies(),
			&[ItemKind::Unknown("Hologram".to_owned())],
			far(),
		)
		.await?;

	assert!(matches!(not_an_id, Err(Error::Invalid(_))));
	assert!(matches!(several, Err(Error::Invalid(_))));
	assert!(matches!(short, Err(Error::Invalid(_))));
	assert!(matches!(no_library, Err(Error::Invalid(_))));
	assert!(matches!(no_kinds, Err(Error::Invalid(_))));
	assert!(matches!(smuggled, Err(Error::Invalid(_))));
	assert!(matches!(nameless, Err(Error::Invalid(_))));
	assert_eq!(sent, 0);
	assert_eq!(newer.items(), []);
	assert!(
		rig.mock.requests()[0]
			.query
			.contains("&includeItemTypes=Hologram&")
	);
	assert_eq!(
		jellyfin.health().breaker.state,
		BreakerState::Closed,
		"a refused argument is not the app's failure"
	);
	Ok(())
}

#[tokio::test]
async fn a_library_jellyfin_does_not_have_is_a_400_that_leaves_the_breaker_closed() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(no_cache())?;

	let removed = jellyfin
		.items(&mock::id(77), &[ItemKind::Movie], far())
		.await;
	let breaker = jellyfin.health().breaker;

	assert_eq!(
		removed.map(drop),
		Err(Error::Status {
			code: 400,
			body: "Error processing request.".to_owned(),
		})
	);
	assert_eq!(breaker.state, BreakerState::Closed);
	assert_eq!(breaker.consecutive_failures, 0);
	Ok(())
}

/// What a whole-object write needs: the object written again is the object that was read, with
/// the fields this build does not model and without a field Jellyfin did not send.
#[tokio::test]
async fn library_options_and_a_user_configuration_are_written_back_as_they_were_read() -> TestResult
{
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(no_cache())?;
	{
		let mut state = rig.mock.state();
		let options = &mut state.virtual_folders[0]["LibraryOptions"];
		options["AFieldFromTheFuture"] = json!({ "Nested": [1, 2.5, null, "text"] });
		options["PathInfos"][0]["NetworkPath"] = json!("smb://files.example/movies");
		options["AllowEmbeddedSubtitles"] = json!("AllowSomeFromTheFuture");
		let configuration = &mut state.users[1]["Configuration"];
		configuration["AFieldFromTheFuture"] = json!([{ "Deep": true }]);
		configuration["SubtitleMode"] = json!("ModeFromTheFuture");
		configuration["CastReceiverId"] = json!("AN1NVENTED");
	}

	let folders = jellyfin.virtual_folders(far()).await?;
	let users = jellyfin.users(far()).await?;

	let served_folders = rig.mock.state().virtual_folders.clone();
	let served_users = rig.mock.state().users.clone();
	let options: Vec<serde_json::Value> = folders
		.iter()
		.map(|folder| serde_json::to_value(&folder.library_options))
		.collect::<Result<_, _>>()?;
	let configurations: Vec<serde_json::Value> = users
		.iter()
		.map(|user| serde_json::to_value(&user.configuration))
		.collect::<Result<_, _>>()?;
	assert_eq!(
		options,
		[
			served_folders[0]["LibraryOptions"].clone(),
			served_folders[1]["LibraryOptions"].clone(),
		]
	);
	assert_eq!(
		configurations,
		[
			served_users[0]["Configuration"].clone(),
			served_users[1]["Configuration"].clone(),
		]
	);
	// The admin set no language, and none is written back as an empty one
	assert_eq!(configurations[0].get("AudioLanguagePreference"), None);
	assert_eq!(
		options[0]["TypeOptions"][0]["MetadataFetchers"],
		json!(["An Invented Provider"])
	);
	assert_eq!(
		options[0]["CustomTagDelimiters"],
		json!(["/", "|", ";", "\\"])
	);
	// A change to one field leaves the rest as it was
	let mut changed = users[1].configuration.clone().ok_or("no configuration")?;
	changed.subtitle_mode = Some(SubtitleMode::OnlyForced);
	let mut expected = served_users[1]["Configuration"].clone();
	expected["SubtitleMode"] = json!("OnlyForced");
	assert_eq!(serde_json::to_value(&changed)?, expected);
	// Read again from what was written, it is the same object
	let again: LibraryOptions = serde_json::from_value(options[0].clone())?;
	assert_eq!(Some(again), folders[0].library_options);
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
			"/System/Info",
			"/Library/VirtualFolders",
			"/Users",
			"/Items",
			"/Items",
			"/LiveTv/Programs",
		]
	);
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

/// The header as it goes over the wire, read by a listener that is not the mock: the token is
/// the only field, so Jellyfin has no device name or version to write over a user's device.
#[tokio::test]
async fn sends_the_token_alone_in_the_media_browser_scheme() -> TestResult {
	let listener = TcpListener::bind("127.0.0.1:0").await?;
	let address = listener.local_addr()?;
	let body = r#"{"Version":"12.4.0","ProductName":"Jellyfin Server"}"#;
	let server = tokio::spawn(async move {
		let (mut stream, _) = listener.accept().await?;
		let mut request = Vec::new();
		let mut buffer = [0_u8; 1024];

		while !request.windows(4).any(|window| window == b"\r\n\r\n") {
			let read = stream.read(&mut buffer).await?;

			if read == 0 {
				break;
			}

			request.extend_from_slice(buffer.get(..read).unwrap_or_default());
		}

		let reply = format!(
			"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
			 connection: close\r\n\r\n{body}",
			body.len()
		);
		stream.write_all(reply.as_bytes()).await?;
		stream.shutdown().await?;

		Ok::<_, std::io::Error>(String::from_utf8_lossy(&request).into_owned())
	});
	let connector = Connector::new()?;
	let settings = Jellyfin::settings(&format!("http://{address}"), Secret::new(KEY))?;
	let jellyfin = Jellyfin::new(&connector, "main", settings, no_cache());

	let info = jellyfin.system_info(far()).await?;

	let sent = server.await??;
	let authorization: Vec<&str> = sent
		.lines()
		.filter(|line| line.to_ascii_lowercase().starts_with("authorization:"))
		.collect();
	assert_eq!(info.version, "12.4.0");
	assert!(sent.starts_with("GET /System/Info HTTP/1.1\r\n"), "{sent}");
	assert_eq!(
		authorization,
		[format!(r#"authorization: MediaBrowser Token="{KEY}""#)]
	);
	assert!(!sent.to_ascii_lowercase().contains("x-emby"), "{sent}");
	Ok(())
}

/// Jellyfin splits the header at commas and quotes and URL-decodes each value, so a token with
/// such letters goes out percent-encoded and still arrives as itself.
#[tokio::test]
async fn a_token_with_quotes_commas_and_spaces_arrives_whole() -> TestResult {
	let odd = r#"a "quoted", token+with=signs % ü"#;
	let mock = mock::start(JellyfinState::example(odd)).await?;
	let connector = Connector::new()?;
	let settings = Jellyfin::settings(&mock.url(), Secret::new(odd))?;
	let jellyfin = Jellyfin::new(&connector, "odd", settings, no_cache());

	let users = jellyfin.users(far()).await?;

	assert_eq!(users.len(), 2);
	assert!(mock.requests().iter().all(|request| request.authorized));
	Ok(())
}

#[tokio::test]
async fn callers_inside_the_freshness_window_share_one_walk() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(Options::default())?;
	let in_another_order = [
		ItemKind::Episode,
		ItemKind::Series,
		ItemKind::Season,
		ItemKind::Episode,
	];

	let library = shows();

	let (first, second) = tokio::join!(
		jellyfin.items(&library, &SHOW_KINDS, far()),
		jellyfin.items(&library, &in_another_order, far())
	);
	let third = jellyfin
		.items("00000000-0000-0000-0000-000000000002", &SHOW_KINDS, far())
		.await?;
	let other_kinds = jellyfin
		.items(&library, &[ItemKind::Episode], far())
		.await?;
	let other_library = jellyfin.items(&movies(), &SHOW_KINDS, far()).await?;
	let (folders, users) = tokio::join!(jellyfin.virtual_folders(far()), jellyfin.users(far()));
	let folders_again = jellyfin.virtual_folders(far()).await?;
	let users_again = jellyfin.users(far()).await?;

	let first = first?;
	assert!(Arc::ptr_eq(&first, &second?));
	assert!(Arc::ptr_eq(&first, &third));
	assert_eq!(first.items().len(), 5);
	assert_eq!(other_kinds.items().len(), 3);
	assert_eq!(other_library.items(), []);
	assert!(Arc::ptr_eq(&folders?, &folders_again));
	assert!(Arc::ptr_eq(&users?, &users_again));
	let walks = rig.mock.requests_to("/Items");
	assert_eq!(walks.len(), 3);
	assert!(
		walks[0]
			.query
			.contains("&includeItemTypes=Episode%2CSeason%2CSeries&")
	);
	assert_eq!(rig.mock.requests_to("/Library/VirtualFolders").len(), 1);
	assert_eq!(rig.mock.requests_to("/Users").len(), 1);
	Ok(())
}

#[tokio::test]
async fn a_library_is_one_request_a_page() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(pages_of(2, 3, 10))?;
	rig.mock
		.state()
		.items
		.retain(|item| item["Type"] != json!("Movie"));

	let shows_walk = jellyfin.items(&shows(), &SHOW_KINDS, far()).await?;
	let after_shows = rig.mock.requests().len();
	let empty = jellyfin.items(&movies(), &[ItemKind::Movie], far()).await?;

	let starts: Vec<String> = rig
		.mock
		.requests()
		.iter()
		.map(|request| {
			request
				.query
				.rsplit_once("&startIndex=")
				.map_or_default(|(_, paging)| paging.to_owned())
		})
		.collect();
	assert_eq!(shows_walk.items().len(), 5);
	assert_eq!(shows_walk.walks(), 1);
	// Five items in pages of two are three requests, and no items are one
	assert_eq!(after_shows, 3);
	assert_eq!(empty.items(), []);
	assert!(!empty.shift_seen());
	assert_eq!(starts, ["0&limit=2", "2&limit=2", "4&limit=2", "0&limit=2"]);
	Ok(())
}

#[tokio::test]
async fn items_that_move_between_two_pages_are_read_again_and_are_whole() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(pages_of(2, 3, 10))?;
	rig.mock.inject_times("/Items", Fault::ReorderPages, 2);

	let library = jellyfin.items(&movies(), &[ItemKind::Movie], far()).await?;

	let mut read = ids(library.items());
	read.sort_unstable();
	assert!(!library.shift_seen());
	assert_eq!(library.walks(), 2);
	assert_eq!(read, [mock::id(101), mock::id(102), mock::id(103)]);
	assert_eq!(rig.mock.requests_to("/Items").len(), 4);
	// The index is built from the walk that was kept
	assert_eq!(library.by_provider_id("tmdb", "1003").count(), 1);
	Ok(())
}

/// A count that is left out is not a count of zero: the walk goes on until a page that is not
/// full, and what it kept is the whole library.
#[tokio::test]
async fn a_server_that_sends_no_count_is_read_to_the_last_page() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.state().no_total_record_count = true;
	let jellyfin = rig.jellyfin(pages_of(2, 3, 10))?;

	let library = jellyfin.items(&movies(), &[ItemKind::Movie], far()).await?;

	assert_eq!(
		ids(library.items()),
		[mock::id(101), mock::id(102), mock::id(103)]
	);
	assert!(!library.shift_seen());
	assert_eq!(library.walks(), 1);
	// A full page, then the page that is not
	assert_eq!(rig.mock.requests_to("/Items").len(), 2);
	Ok(())
}

#[tokio::test]
async fn a_library_that_never_holds_still_is_returned_and_flagged() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(pages_of(2, 3, 10))?;
	rig.mock.inject("/Items", Fault::ReorderPages);

	let library = jellyfin.items(&shows(), &SHOW_KINDS, far()).await?;

	assert!(library.shift_seen());
	assert_eq!(library.walks(), 3);
	assert_ne!(library.items(), []);
	assert_eq!(rig.mock.requests_to("/Items").len(), 9);
	Ok(())
}

#[tokio::test]
async fn a_library_larger_than_a_walk_may_read_is_flagged() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(pages_of(1, 2, 2))?;

	let library = jellyfin.items(&movies(), &[ItemKind::Movie], far()).await?;

	assert!(library.shift_seen());
	assert_eq!(ids(library.items()), [mock::id(101), mock::id(102)]);
	assert_eq!(library.by_id(&mock::id(103)), None);
	assert_eq!(rig.mock.requests_to("/Items").len(), 4);
	Ok(())
}

#[tokio::test]
async fn a_refused_key_is_auth_and_is_not_sent_again() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin_with_key("not-the-key", no_cache())?;

	let first = jellyfin.users(far()).await;
	let second = jellyfin.users(far()).await;

	assert_eq!(first, Err(Error::Auth { code: 401 }));
	assert!(matches!(second, Err(Error::BreakerOpen { .. })));
	assert_eq!(rig.mock.requests().len(), 1);
	assert_eq!(jellyfin.health().breaker.state, BreakerState::Open);
	assert!(jellyfin.health().breaker.refused_credential);
	Ok(())
}

#[tokio::test]
async fn an_injected_401_is_auth_on_every_read() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::Unauthorized);

	let classes = rig.classes(Duration::from_secs(30)).await?;

	assert_eq!(classes, [Some(ErrorClass::Auth); READS.len()]);
	Ok(())
}

#[tokio::test]
async fn an_injected_5xx_is_status_on_every_read() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::ServerError(503));

	let classes = rig.classes(Duration::from_secs(30)).await?;
	let one = rig.read("items", far()).await;

	assert_eq!(classes, [Some(ErrorClass::Status); READS.len()]);
	assert!(matches!(one, Err(Error::Status { code: 503, .. })));
	Ok(())
}

#[tokio::test]
async fn an_injected_reset_is_reset_on_every_read() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::Reset);

	let classes = rig.classes(Duration::from_secs(30)).await?;

	assert_eq!(classes, [Some(ErrorClass::Reset); READS.len()]);
	Ok(())
}

#[tokio::test]
async fn injected_malformed_json_is_decode_on_every_read() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::MalformedJson);

	let classes = rig.classes(Duration::from_secs(30)).await?;

	assert_eq!(classes, [Some(ErrorClass::Decode); READS.len()]);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_injected_timeout_is_timeout_on_every_read_at_the_deadline() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::Timeout);
	let started = Instant::now();

	let classes = rig.classes(Duration::from_secs(5)).await?;

	assert_eq!(classes, [Some(ErrorClass::Timeout); READS.len()]);
	assert_eq!(started.elapsed(), Duration::from_secs(30));
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_injected_slow_body_is_cut_off_at_the_deadline() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock
		.inject("*", Fault::SlowBody(Duration::from_secs(60)));

	let classes = rig.classes(Duration::from_secs(5)).await?;

	assert_eq!(classes, [Some(ErrorClass::Timeout); READS.len()]);
	Ok(())
}

#[tokio::test]
async fn an_injected_slow_body_that_arrives_in_time_is_read_whole() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::SlowBody(Duration::ZERO));
	let jellyfin = rig.jellyfin(no_cache())?;

	let classes = rig.classes(Duration::from_secs(30)).await?;
	let library = jellyfin.items(&shows(), &SHOW_KINDS, far()).await?;

	assert_eq!(classes, [None; READS.len()]);
	assert_eq!(library.items().len(), 5);
	Ok(())
}

#[tokio::test]
async fn an_injected_unknown_enum_value_reads_as_unknown() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::UnknownEnum);
	let jellyfin = rig.jellyfin(no_cache())?;
	let future = "valueFromTheFuture".to_owned();

	let classes = rig.classes(Duration::from_secs(30)).await?;
	let folders = jellyfin.virtual_folders(far()).await?;
	let users = jellyfin.users(far()).await?;
	let library = jellyfin.items(&movies(), &[ItemKind::Movie], far()).await?;
	let item = jellyfin
		.item(&mock::id(221), far())
		.await?
		.ok_or("no episode")?;

	assert_eq!(classes, [None; READS.len()]);
	assert_eq!(
		folders[0].collection_type,
		CollectionType::Unknown(future.clone())
	);
	assert_eq!(
		folders[0].refresh_status,
		RefreshStatus::Unknown(future.clone())
	);
	assert_eq!(folders[0].locations, ["/media/movies"]);
	assert_eq!(
		folders[0]
			.library_options
			.as_ref()
			.and_then(|options| options.allow_embedded_subtitles.clone()),
		Some(EmbeddedSubtitles::Unknown(future.clone()))
	);
	assert_eq!(
		users[0]
			.configuration
			.as_ref()
			.and_then(|configuration| configuration.subtitle_mode.clone()),
		Some(SubtitleMode::Unknown(future.clone()))
	);
	assert_eq!(library.items().len(), 3);
	assert_eq!(library.items()[0].kind, ItemKind::Unknown(future.clone()));
	assert_eq!(
		library.items()[0].location_type,
		LocationType::Unknown(future.clone())
	);
	assert_eq!(
		library.items()[0].media_streams[1].kind,
		StreamKind::Unknown(future.clone())
	);
	assert_eq!(
		library.items()[0].media_streams[1].language.as_deref(),
		Some("eng")
	);
	assert_eq!(item.kind, ItemKind::Unknown(future));
	assert_eq!(item.index_number, Some(1));
	Ok(())
}

#[tokio::test]
async fn odd_libraries_and_users_do_not_fail_a_list() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(no_cache())?;
	{
		let mut state = rig.mock.state();

		// A library Jellyfin has not scanned yet has no item and no settings
		state.virtual_folders.push(json!({ "Name": "Bare" }));
		state.virtual_folders.push(json!({
			"Name": "Odd",
			"Locations": null,
			"CollectionType": null,
			"LibraryOptions": { "PathInfos": null, "AFieldFromTheFuture": 1 },
			"ItemId": null,
			"RefreshProgress": 41.5,
			"RefreshStatus": 7,
			"AFieldFromTheFuture": { "Nested": [1, 2, 3] },
		}));
		state.users.push(json!({ "Id": mock::id(903) }));
		state.users.push(json!({
			"Id": mock::id(904),
			"Name": null,
			"Configuration": { "SubtitleMode": 3 },
			"Policy": null,
			"LastLoginDate": "",
			"LastActivityDate": "not a date",
		}));
	}

	let folders = jellyfin.virtual_folders(far()).await?;
	let users = jellyfin.users(far()).await?;

	let folder = |name: &str| folders.iter().find(|folder| folder.name == name);
	let user = |id: String| users.iter().find(|user| user.id == id);
	let bare_folder = folder("Bare").ok_or("no bare folder")?;
	let odd_folder = folder("Odd").ok_or("no odd folder")?;
	let bare_user = user(mock::id(903)).ok_or("no bare user")?;
	let odd_user = user(mock::id(904)).ok_or("no odd user")?;
	assert_eq!(folders.len(), 4);
	assert_eq!(bare_folder.item_id, None);
	assert_eq!(bare_folder.library_options, None);
	assert_eq!(bare_folder.collection_type, CollectionType::default());
	assert_eq!(bare_folder.locations, Vec::<String>::new());
	assert_eq!(odd_folder.locations, Vec::<String>::new());
	assert_eq!(odd_folder.collection_type, CollectionType::default());
	assert_eq!(
		odd_folder.refresh_status,
		RefreshStatus::Unknown("7".to_owned())
	);
	assert_eq!(odd_folder.refresh_progress, Some(41.5));
	assert_eq!(
		odd_folder
			.library_options
			.as_ref()
			.map(|options| (options.path_infos.clone(), options.enabled)),
		Some((None, None))
	);
	assert_eq!(users.len(), 4);
	assert_eq!(bare_user.name, None);
	assert_eq!(bare_user.configuration, None);
	assert_eq!(bare_user.policy, None);
	assert_eq!(odd_user.policy, None);
	assert_eq!(odd_user.last_login_date, None);
	assert_eq!(odd_user.last_activity_date, None);
	assert_eq!(
		odd_user
			.configuration
			.as_ref()
			.map(|configuration| configuration.subtitle_mode.clone()),
		Some(Some(SubtitleMode::Unknown("3".to_owned())))
	);
	Ok(())
}

#[tokio::test]
async fn odd_items_do_not_fail_a_library() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(no_cache())?;
	{
		let mut state = rig.mock.state();

		state.items.push(json!({
			"Id": mock::id(150),
			"ParentId": mock::id(11),
			"Type": "Movie",
		}));
		state.items.push(json!({
			"Id": mock::id(151),
			"ParentId": mock::id(11),
			"Type": "Movie",
			"Name": null,
			"LocationType": 4,
			"Path": null,
			"ProviderIds": { "Tmdb": null, "Imdb": "tt0000151" },
			"MediaStreams": null,
			"RunTimeTicks": -5,
			"DateCreated": "not a date",
			"PremiereDate": "",
			"IndexNumber": null,
			"AFieldFromTheFuture": true,
		}));
		state.items.push(json!({
			"Id": mock::id(152),
			"ParentId": mock::id(11),
			"Type": "Movie",
			"ProviderIds": null,
			"MediaStreams": [{}, { "Type": null, "Index": null, "Language": null }],
		}));
	}

	let library = jellyfin.items(&movies(), &[ItemKind::Movie], far()).await?;

	let bare = library.by_id(&mock::id(150)).ok_or("no bare item")?;
	let odd = library.by_id(&mock::id(151)).ok_or("no odd item")?;
	let streams = library.by_id(&mock::id(152)).ok_or("no item of streams")?;
	assert_eq!(library.items().len(), 6);
	assert_eq!(bare.kind, ItemKind::Movie);
	assert_eq!(bare.location_type, LocationType::default());
	assert_eq!(bare.path, None);
	assert_eq!(bare.provider_ids.len(), 0);
	assert_eq!(bare.media_streams, []);
	assert_eq!(bare.date_created, None);
	assert_eq!(odd.name, None);
	assert_eq!(odd.location_type, LocationType::Unknown("4".to_owned()));
	assert_eq!(odd.provider_id("tmdb"), None);
	assert_eq!(odd.provider_id("imdb"), Some("tt0000151"));
	assert_eq!(library.by_provider_id("imdb", "tt0000151").count(), 1);
	assert_eq!(odd.media_streams, []);
	assert_eq!(odd.run_time(), None);
	assert_eq!(odd.date_created, None);
	assert_eq!(odd.premiere_date, None);
	assert_eq!(streams.provider_ids.len(), 0);
	assert_eq!(
		streams
			.media_streams
			.iter()
			.map(|stream| (stream.index, stream.kind.clone(), stream.is_default))
			.collect::<Vec<_>>(),
		[
			(0, StreamKind::default(), false),
			(0, StreamKind::default(), false),
		]
	);
	Ok(())
}

#[tokio::test]
async fn the_probe_reads_the_version_and_checks_it_again_when_it_changes() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(no_cache())?;
	let before = jellyfin.health();

	let first = jellyfin.probe(far()).await;
	let after_first = rig.mock.requests_to("/System/Info").len();
	let same = jellyfin.probe(far()).await;
	let after_same = rig.mock.requests_to("/System/Info").len();
	rig.mock.state().version = "13.0.0".to_owned();
	let newer = jellyfin.probe(far()).await;
	rig.mock.state().version = "10.11.9".to_owned();
	let older = jellyfin.probe(far()).await;
	rig.mock.state().version = "10.10.7".to_owned();
	let too_old = jellyfin.probe(far()).await;

	assert_eq!(before.version, None);
	assert_eq!(before.contract, ContractStatus::Unknown);
	assert!(!before.reachable);
	assert_eq!(first.id.to_string(), "jellyfin/main");
	assert_eq!(first.version.as_deref(), Some("12.4.0"));
	assert_eq!(first.contract, ContractStatus::Ok);
	assert!(first.reachable);
	assert!(first.last_success.is_some());
	// One request for the version and one for the check
	assert_eq!(after_first, 2);
	assert_eq!(same.contract, ContractStatus::Ok);
	assert_eq!(after_same, 3);
	assert_eq!(newer.version.as_deref(), Some("13.0.0"));
	assert_eq!(
		newer.contract,
		ContractStatus::Drift(vec![Drift {
			what: "version".to_owned(),
			expected: "10.11 or later, below 13".to_owned(),
			found: "13.0.0".to_owned(),
		}])
	);
	assert_eq!(older.version.as_deref(), Some("10.11.9"));
	assert_eq!(older.contract, ContractStatus::Ok);
	assert!(matches!(too_old.contract, ContractStatus::Drift(_)));
	assert_eq!(rig.mock.writes(), []);
	Ok(())
}

#[tokio::test]
async fn the_probe_of_another_product_on_the_same_path_is_drift() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(no_cache())?;
	rig.mock.state().product_name = "Another Server".to_owned();

	let health = jellyfin.probe(far()).await;

	assert_eq!(
		health.contract,
		ContractStatus::Drift(vec![Drift {
			what: "product name".to_owned(),
			expected: "Jellyfin Server".to_owned(),
			found: "Another Server".to_owned(),
		}])
	);
	Ok(())
}

#[tokio::test]
async fn the_probe_of_an_app_that_fails_shows_in_the_health() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(no_cache())?;
	rig.mock.inject("*", Fault::ServerError(500));

	let failing = jellyfin.probe(far()).await;
	rig.mock.clear_faults();
	let working = jellyfin.probe(far()).await;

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

/// Unlike Seerr's status, Jellyfin's system info asks for the key, so a probe shows a refused one.
#[tokio::test]
async fn the_probe_with_a_refused_key_shows_it() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin_with_key("not-the-key", no_cache())?;

	let health = jellyfin.probe(far()).await;

	assert_eq!(health.contract, ContractStatus::Unknown);
	assert_eq!(
		health.last_error.map(|error| error.class),
		Some(ErrorClass::Auth)
	);
	assert!(health.breaker.refused_credential);
	Ok(())
}

#[tokio::test]
async fn no_error_or_debug_output_holds_the_key() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(no_cache())?;
	let settings = Jellyfin::settings(&rig.mock.url(), Secret::new(KEY))?;
	let mut outputs = vec![format!("{jellyfin:?}"), format!("{settings:?}")];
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

	// A Jellyfin that sends the key where a number or a flag should be: the decoder quotes what
	// it found
	rig.mock.clear_faults();
	{
		let mut state = rig.mock.state();

		state.virtual_folders[0]["RefreshProgress"] = json!(KEY);
		state.users[0]["Policy"]["IsAdministrator"] = json!(KEY);
		state.items[1]["RunTimeTicks"] = json!(KEY);
		let mut programme = mock::programme(&mock::id(951), "Example Show", 1, 1, "A Title");
		programme["IndexNumber"] = json!(KEY);
		state.items.push(programme);
	}

	for name in READS {
		if let Err(error) = rig.read(name, far()).await {
			echoes.push(format!("{error} {error:?}"));
		}
	}

	outputs.push(format!("{:?}", jellyfin.health()));
	outputs.push(format!("{:?}", rig.connector.audit().snapshot()));
	assert_eq!(outputs.len(), 4 + 4 * READS.len());
	// Every read but the system info, which holds no number the state can bend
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

fn write_permit(operation: &str, kind: &str, id: &str) -> octarr_core::actions::WritePermit {
	octarr_core::actions::WritePermit::for_tests_of(
		operation,
		"main",
		octarr_core::actions::Target::new(kind, id),
		1,
	)
}

#[tokio::test]
async fn sets_a_librarys_options() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(no_cache())?;
	let libraries = jellyfin.library_options_raw(far()).await?;
	let Some((name, id, mut options)) = libraries.into_iter().next() else {
		return Err("no library".into());
	};
	options["SaveSubtitlesWithMedia"] = json!(false);
	let permit = write_permit(
		crate::settings_write::operation::SET_LIBRARY_OPTIONS,
		crate::settings_write::target::LIBRARY,
		&id,
	);

	jellyfin
		.set_library_options(&permit, &id, &options, far())
		.await?;

	let read = jellyfin.library_options_raw(far()).await?;
	assert_eq!(name, "Example Movies");
	assert_eq!(read[0].2["SaveSubtitlesWithMedia"], json!(false));
	assert_eq!(rig.mock.writes().len(), 1);
	Ok(())
}

#[tokio::test]
async fn sets_a_users_configuration() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(no_cache())?;
	let user = mock::id(901);
	let mut configuration = jellyfin.user_configuration_raw(&user, far()).await?;
	configuration["SubtitleLanguagePreference"] = json!("eng");
	let permit = write_permit(
		crate::settings_write::operation::SET_USER_CONFIGURATION,
		crate::settings_write::target::USER,
		&user,
	);

	jellyfin
		.set_user_configuration(&permit, &user, &configuration, far())
		.await?;

	let read = jellyfin.user_configuration_raw(&user, far()).await?;
	assert_eq!(read["SubtitleLanguagePreference"], json!("eng"));
	assert_eq!(read["SubtitleMode"], json!("Default"));
	assert_eq!(rig.mock.writes().len(), 1);
	Ok(())
}

#[tokio::test]
async fn a_permit_for_another_library_or_user_sends_nothing() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(no_cache())?;
	let library = write_permit(
		crate::settings_write::operation::SET_LIBRARY_OPTIONS,
		crate::settings_write::target::LIBRARY,
		&mock::id(2),
	);
	let user = write_permit(
		crate::settings_write::operation::SET_USER_CONFIGURATION,
		crate::settings_write::target::USER,
		&mock::id(902),
	);

	let options = jellyfin
		.set_library_options(&library, &mock::id(1), &json!({}), far())
		.await;
	let configuration = jellyfin
		.set_user_configuration(&user, &mock::id(901), &json!({}), far())
		.await;
	let not_an_id = jellyfin
		.set_user_configuration(&user, "all", &json!({}), far())
		.await;

	for refused in [options, configuration, not_an_id] {
		assert!(matches!(refused, Err(Error::Invalid(_))));
	}
	assert_eq!(rig.mock.requests().len(), 0);
	Ok(())
}

/// The path of the example's first movie, as the mock writes it.
const MOVIE_ONE: &str = "/media/movies/Example Movie One (2029)/Example Movie One (2029).mkv";

fn path_permit(instance: &str, path: &str) -> WritePermit {
	WritePermit::for_tests_of(
		operation::MEDIA_UPDATED,
		instance,
		Target::new(PATH_TARGET, path),
		1,
	)
}

fn item_permit(instance: &str, id: &str) -> WritePermit {
	WritePermit::for_tests_of(
		operation::REFRESH_ITEM,
		instance,
		Target::new(ITEM_TARGET, id),
		1,
	)
}

#[test]
fn an_item_has_a_primary_image_when_it_holds_a_tag_for_one() -> TestResult {
	let with: Item = serde_json::from_value(json!({
		"Id": mock::id(1),
		"ImageTags": { "primary": "0f1e2d3c", "Backdrop": "4b5a6978" },
	}))?;
	let without: Item = serde_json::from_value(json!({
		"Id": mock::id(2),
		"ImageTags": { "Backdrop": "4b5a6978", "Primary": null },
	}))?;
	let unasked: Item = serde_json::from_value(json!({ "Id": mock::id(3) }))?;
	let null: Item = serde_json::from_value(json!({ "Id": mock::id(4), "ImageTags": null }))?;

	assert!(with.has_primary_image());
	assert!(!without.has_primary_image());
	assert!(!unasked.has_primary_image());
	assert!(!null.has_primary_image());
	assert_eq!(without.image_tags.len(), 1);
	Ok(())
}

#[tokio::test]
async fn reads_whether_each_item_has_a_primary_image() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(no_cache())?;
	rig.mock.state().drop_primary_image(&mock::id(102));

	let library = jellyfin.items(&movies(), &[ItemKind::Movie], far()).await?;

	let images: Vec<(&str, bool)> = library
		.items()
		.iter()
		.map(|item| (item.id.as_str(), item.has_primary_image()))
		.collect();
	assert_eq!(
		images,
		[
			(mock::id(101).as_str(), true),
			(mock::id(102).as_str(), false),
			(mock::id(103).as_str(), true),
		]
	);
	Ok(())
}

#[tokio::test]
async fn media_updated_sends_one_post_naming_the_path() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(no_cache())?;
	let permit = path_permit("main", MOVIE_ONE);

	jellyfin.media_updated(&permit, MOVIE_ONE, far()).await?;

	let writes = rig.mock.writes();
	assert_eq!(writes.len(), 1);
	assert_eq!(
		(writes[0].method.as_str(), writes[0].path.as_str()),
		("POST", "/Library/Media/Updated")
	);
	assert!(writes[0].authorized);
	assert_eq!(
		serde_json::from_slice::<serde_json::Value>(&writes[0].body)?,
		json!({ "Updates": [{ "Path": MOVIE_ONE, "UpdateType": "Modified" }] })
	);
	assert_eq!(rig.connector.audit().snapshot().writes_sent(), 1);
	assert_eq!(permit.remaining(), 0);
	Ok(())
}

#[tokio::test]
async fn a_media_update_lists_what_was_under_the_path_and_drops_the_kept_walks() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(Options::default())?;
	let folder = "/media/movies/Example Movie One (2029)";
	let hidden = rig.mock.state().hide(folder);
	let before = jellyfin.items(&movies(), &[ItemKind::Movie], far()).await?;

	jellyfin
		.media_updated(&path_permit("main", folder), folder, far())
		.await?;
	let after = jellyfin.items(&movies(), &[ItemKind::Movie], far()).await?;

	assert_eq!(hidden, 1);
	assert_eq!(ids(before.items()), [mock::id(102), mock::id(103)]);
	assert_eq!(
		ids(after.items()),
		[mock::id(101), mock::id(102), mock::id(103)]
	);
	assert_eq!(after.by_path(MOVIE_ONE).count(), 1);
	assert_eq!(rig.mock.state().hidden, Vec::<serde_json::Value>::new());
	Ok(())
}

#[tokio::test]
async fn a_media_update_of_another_path_lists_nothing_hidden() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(no_cache())?;
	rig.mock
		.state()
		.hide("/media/movies/Example Movie One (2029)");
	let other = "/media/movies/Example Movie One (2029) Extended";

	jellyfin
		.media_updated(&path_permit("main", other), other, far())
		.await?;
	let library = jellyfin.items(&movies(), &[ItemKind::Movie], far()).await?;

	assert_eq!(ids(library.items()), [mock::id(102), mock::id(103)]);
	assert_eq!(rig.mock.state().hidden.len(), 1);
	Ok(())
}

#[tokio::test]
async fn refresh_item_sends_one_post_with_the_modes_in_the_query() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(no_cache())?;
	let full = ItemRefresh {
		metadata: RefreshMode::Default,
		images: RefreshMode::ValidationOnly,
		replace_all_metadata: true,
		replace_all_images: true,
	};

	// The id as a caller may hold it, with hyphens and in upper case
	let held = "00000000-0000-0000-0000-00000000000B";
	jellyfin
		.refresh_item(&item_permit("main", &mock::id(11)), held, full, far())
		.await?;
	jellyfin
		.refresh_item(
			&item_permit("main", &mock::id(102)),
			&mock::id(102),
			ItemRefresh::IMAGES_ONLY,
			far(),
		)
		.await?;

	let writes: Vec<(String, String, String)> = rig
		.mock
		.writes()
		.into_iter()
		.map(|write| (write.method, write.path, write.query))
		.collect();
	assert_eq!(
		writes,
		[
			(
				"POST".to_owned(),
				format!("/Items/{}/Refresh", mock::id(11)),
				"metadataRefreshMode=Default&imageRefreshMode=ValidationOnly\
				 &replaceAllMetadata=true&replaceAllImages=true"
					.to_owned()
			),
			(
				"POST".to_owned(),
				format!("/Items/{}/Refresh", mock::id(102)),
				"metadataRefreshMode=None&imageRefreshMode=FullRefresh\
				 &replaceAllMetadata=false&replaceAllImages=false"
					.to_owned()
			),
		]
	);
	Ok(())
}

#[tokio::test]
async fn a_refresh_of_the_images_brings_back_a_lost_poster_and_keeps_the_name() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(no_cache())?;
	let id = mock::id(102);
	rig.mock.state().items[2]["Name"] = json!("A Name A User Set");
	let dropped = rig.mock.state().drop_primary_image(&id);
	let before = jellyfin.item(&id, far()).await?.ok_or("no item")?;

	jellyfin
		.refresh_item(
			&item_permit("main", &id),
			&id,
			ItemRefresh::IMAGES_ONLY,
			far(),
		)
		.await?;
	let after = jellyfin.item(&id, far()).await?.ok_or("no item")?;

	assert!(dropped);
	assert!(!before.has_primary_image());
	assert!(after.has_primary_image());
	assert_eq!(after.name.as_deref(), Some("A Name A User Set"));
	assert_eq!(
		Item {
			image_tags: before.image_tags.clone(),
			..after.clone()
		},
		before
	);
	Ok(())
}

#[tokio::test]
async fn a_refresh_of_the_metadata_alone_brings_back_no_poster() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(no_cache())?;
	let id = mock::id(102);
	rig.mock.state().drop_primary_image(&id);
	let metadata = ItemRefresh {
		metadata: RefreshMode::FullRefresh,
		images: RefreshMode::None,
		..ItemRefresh::IMAGES_ONLY
	};

	jellyfin
		.refresh_item(&item_permit("main", &id), &id, metadata, far())
		.await?;
	let after = jellyfin.item(&id, far()).await?.ok_or("no item")?;

	assert!(!after.has_primary_image());
	Ok(())
}

#[tokio::test]
async fn a_refresh_drops_the_kept_walks() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(Options::default())?;
	let id = mock::id(103);
	rig.mock.state().drop_primary_image(&id);
	let before = jellyfin.items(&movies(), &[ItemKind::Movie], far()).await?;

	jellyfin
		.refresh_item(
			&item_permit("main", &id),
			&id,
			ItemRefresh::IMAGES_ONLY,
			far(),
		)
		.await?;
	let after = jellyfin.items(&movies(), &[ItemKind::Movie], far()).await?;

	let poster = |library: &LibraryItems| library.by_id(&id).is_some_and(Item::has_primary_image);
	assert!(!poster(&before));
	assert!(poster(&after));
	Ok(())
}

#[tokio::test]
async fn forget_items_drops_every_kept_walk_and_sends_nothing() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(Options::default())?;
	jellyfin.items(&movies(), &[ItemKind::Movie], far()).await?;
	jellyfin.items(&shows(), &SHOW_KINDS, far()).await?;
	rig.mock.state().hide("/media");

	let kept_movies = jellyfin.items(&movies(), &[ItemKind::Movie], far()).await?;
	let sent_before = rig.mock.requests().len();
	jellyfin.forget_items();
	let sent_by_forgetting = rig.mock.requests().len() - sent_before;
	let movies_after = jellyfin.items(&movies(), &[ItemKind::Movie], far()).await?;
	let shows_after = jellyfin.items(&shows(), &SHOW_KINDS, far()).await?;

	assert_eq!(kept_movies.items().len(), 3);
	assert_eq!(sent_by_forgetting, 0);
	assert_eq!(movies_after.items(), []);
	assert_eq!(shows_after.items(), []);
	assert_eq!(rig.mock.requests().len(), sent_before + 2);
	assert_eq!(rig.mock.writes(), []);
	Ok(())
}

#[tokio::test]
async fn a_write_whose_permit_is_for_something_else_sends_nothing() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(no_cache())?;
	let id = mock::id(101);
	let refresh = item_permit("main", &id);
	let update = path_permit("main", MOVIE_ONE);

	let results = [
		// Another operation
		jellyfin.media_updated(&refresh, MOVIE_ONE, far()).await,
		jellyfin
			.refresh_item(&update, &id, ItemRefresh::IMAGES_ONLY, far())
			.await,
		// Another app
		jellyfin
			.media_updated(&path_permit("another", MOVIE_ONE), MOVIE_ONE, far())
			.await,
		jellyfin
			.refresh_item(
				&item_permit("another", &id),
				&id,
				ItemRefresh::IMAGES_ONLY,
				far(),
			)
			.await,
		// Another target
		jellyfin
			.media_updated(&update, "/media/movies", far())
			.await,
		jellyfin
			.refresh_item(&refresh, &mock::id(102), ItemRefresh::IMAGES_ONLY, far())
			.await,
	];

	assert_eq!(
		results,
		[
			Err(Error::Invalid("the write permit is for another operation")),
			Err(Error::Invalid("the write permit is for another operation")),
			Err(Error::Invalid("the write permit is for another app")),
			Err(Error::Invalid("the write permit is for another app")),
			Err(Error::Invalid("the write permit is for another target")),
			Err(Error::Invalid("the write permit is for another target")),
		]
	);
	assert_eq!(rig.mock.requests(), []);
	assert_eq!((refresh.remaining(), update.remaining()), (1, 1));
	Ok(())
}

#[tokio::test]
async fn a_write_of_an_input_that_is_not_one_sends_nothing() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(no_cache())?;
	let permit = WritePermit::for_tests();

	let results = [
		jellyfin.media_updated(&permit, "", far()).await,
		jellyfin
			.media_updated(&permit, "media/movies/Example Movie One (2029)", far())
			.await,
		jellyfin
			.refresh_item(&permit, "", ItemRefresh::IMAGES_ONLY, far())
			.await,
		jellyfin
			.refresh_item(
				&permit,
				&format!("{},{}", mock::id(101), mock::id(102)),
				ItemRefresh::IMAGES_ONLY,
				far(),
			)
			.await,
	];

	assert_eq!(
		results,
		[
			Err(Error::Invalid("the path is not an absolute path")),
			Err(Error::Invalid("the path is not an absolute path")),
			Err(Error::Invalid("the id is not a Jellyfin item id")),
			Err(Error::Invalid("the id is not a Jellyfin item id")),
		]
	);
	assert_eq!(rig.mock.requests(), []);
	Ok(())
}

#[tokio::test]
async fn a_refresh_of_an_item_jellyfin_does_not_have_is_its_404() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(no_cache())?;
	let id = mock::id(4242);

	let result = jellyfin
		.refresh_item(
			&item_permit("main", &id),
			&id,
			ItemRefresh::IMAGES_ONLY,
			far(),
		)
		.await;

	assert!(
		matches!(result, Err(Error::Status { code: 404, .. })),
		"{result:?}"
	);
	assert_eq!(rig.mock.writes().len(), 1);
	Ok(())
}

fn image_permit(instance: &str, id: &str) -> WritePermit {
	WritePermit::for_tests_of(
		operation::SET_PRIMARY_IMAGE,
		instance,
		Target::new(ITEM_TARGET, id),
		1,
	)
}

/// The example with an airing of the show's second episode, without a picture, in its guide.
fn airing(rig: &Rig) -> String {
	let id = mock::id(951);
	let programme = mock::programme(&id, "Example Show", 1, 2, "Example Episode 2");
	rig.mock.state().items.push(programme);
	id
}

#[tokio::test]
async fn the_guide_is_what_has_not_ended_soonest_first() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(pages_of(1, 1, 10))?;
	let first = airing(&rig);
	let second = mock::id(952);
	let film = json!({ "Id": second, "Name": "A Film", "Type": "Program" });
	rig.mock.state().items.push(film);

	let guide = jellyfin.programmes(far()).await?;

	assert_eq!(
		guide.iter().map(|one| one.id.clone()).collect::<Vec<_>>(),
		[first, second]
	);
	assert_eq!(guide[0].name.as_deref(), Some("Example Show"));
	assert_eq!(guide[0].episode_title.as_deref(), Some("Example Episode 2"));
	assert_eq!(
		(guide[0].parent_index_number, guide[0].index_number),
		(Some(1), Some(2))
	);
	assert!(!guide[0].has_primary_image());
	assert_eq!(guide[1].index_number, None);
	assert_eq!(
		rig.mock
			.requests()
			.iter()
			.map(|request| request.query.clone())
			.collect::<Vec<_>>(),
		[0, 1].map(|start| format!(
			"enableUserData=false&enableImages=true&enableImageTypes=Primary&imageTypeLimit=1\
			 &hasAired=false&sortBy=StartDate&sortOrder=Ascending&enableTotalRecordCount=true\
			 &startIndex={start}&limit=1"
		))
	);
	Ok(())
}

#[tokio::test]
async fn a_picture_read_from_one_item_is_given_to_another_in_base64() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(no_cache())?;
	let (episode, programme) = (mock::id(222), airing(&rig));

	let picture = jellyfin.primary_image(&episode, far()).await?;
	jellyfin
		.set_primary_image(
			&image_permit("main", &programme),
			&programme,
			&picture,
			far(),
		)
		.await?;
	let given = jellyfin.primary_image(&programme, far()).await?;

	assert_eq!(picture.content_type, "image/jpeg");
	assert_eq!(picture.bytes, mock::picture_of(&episode));
	assert_eq!(given, picture);
	let writes = rig.mock.writes();
	assert_eq!(writes.len(), 1);
	assert_eq!(writes[0].path, format!("/Items/{programme}/Images/Primary"));
	assert_eq!(writes[0].body, BASE64.encode(&picture.bytes).into_bytes());
	assert!(
		jellyfin
			.item(&programme, far())
			.await?
			.is_some_and(|item| item.has_primary_image())
	);
	Ok(())
}

#[tokio::test]
async fn an_item_without_a_picture_has_none_to_read() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(no_cache())?;
	let programme = airing(&rig);

	let missing = jellyfin.primary_image(&programme, far()).await;

	assert!(matches!(missing, Err(Error::Status { code: 404, .. })));
	Ok(())
}

#[tokio::test]
async fn an_answer_that_is_not_a_picture_is_never_passed_on_as_one() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(no_cache())?;
	let mut classes = Vec::new();

	for fault in [Fault::MalformedJson, Fault::ServerError(503), Fault::Reset] {
		rig.mock.clear_faults();
		rig.mock.inject("*", fault);
		let read = jellyfin.primary_image(&mock::id(221), far()).await;
		classes.push(read.err().map(|error| error.class()));
	}

	assert_eq!(
		classes,
		[ErrorClass::Decode, ErrorClass::Status, ErrorClass::Reset].map(Some)
	);
	Ok(())
}

#[tokio::test]
async fn a_picture_under_a_permit_for_something_else_is_not_sent() -> TestResult {
	let rig = Rig::start().await?;
	let jellyfin = rig.jellyfin(no_cache())?;
	let id = mock::id(101);
	let picture = Image {
		content_type: "image/png".to_owned(),
		bytes: vec![1, 2, 3],
	};

	for (permit, why) in [
		(
			item_permit("main", &id),
			"the write permit is for another operation",
		),
		(
			image_permit("another", &id),
			"the write permit is for another app",
		),
		(
			image_permit("main", &mock::id(102)),
			"the write permit is for another target",
		),
	] {
		let refused = jellyfin
			.set_primary_image(&permit, &id, &picture, far())
			.await;
		assert_eq!(refused, Err(Error::Invalid(why)));
	}

	assert_eq!(rig.mock.requests(), []);
	Ok(())
}
