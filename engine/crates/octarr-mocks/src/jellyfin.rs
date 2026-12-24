//! A mock Jellyfin: the reads octarr's tentacle uses, and the writes it sends.
//!
//! The records are JSON values in Jellyfin's own shape, so a test can bend one any way it likes:
//! `item["Type"] = json!("Hologram")`. The functions below build records that hold the fields the
//! real app sends for them, with invented content.
//!
//! Like the real app, the mock writes its fields in Pascal case, reads the token from the
//! `Authorization` header in the `MediaBrowser` scheme, and sends an item's path, provider ids,
//! streams, date and parent only to a request that names them in `fields`. A library is its own
//! item: what is in it is every item whose chain of `ParentId` leads to it.
//!
//! The writes change the state as far as a test can read it back: an item [hidden](JellyfinState::hide)
//! under a path is listed again once `/Library/Media/Updated` names that path, and an item whose
//! primary image was [dropped](JellyfinState::drop_primary_image) gets it back from a refresh of
//! its images. An item given a picture serves it, and its tag changes. Nothing else of an item
//! changes.
//!
//! The programmes of the live TV guide are [items](programme) too, under their channel and not a
//! library.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::net::SocketAddr;
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard};

use axum::extract::{Extension, Path, Query, State};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::server::{self, App, Fault, Mock, lock};

/// The scheme Jellyfin reads in the `Authorization` header.
const SCHEME: &str = "MediaBrowser";

/// The fields of an item that Jellyfin sends only to a request that asks for them, each with
/// its name in the `fields` parameter.
const ASKED_FIELDS: [&str; 5] = [
	"Path",
	"ProviderIds",
	"MediaStreams",
	"DateCreated",
	"ParentId",
];

/// How many items a page holds when the request sets no `limit`. The real app then sends all of
/// them.
const NO_LIMIT: usize = usize::MAX;

/// What the mock serves.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct JellyfinState {
	/// The API key a request must carry as the `Token` of its `Authorization` header.
	pub api_key: String,
	/// The version `/System/Info` reports.
	pub version: String,
	/// The product name `/System/Info` reports.
	pub product_name: String,
	/// The libraries, as `VirtualFolderInfo` values.
	pub virtual_folders: Vec<Value>,
	/// The users, as `UserDto` values.
	pub users: Vec<Value>,
	/// The items, as `BaseItemDto` values with every field, whatever a request asks for.
	pub items: Vec<Value>,
	/// Leaves `TotalRecordCount` out of every page of items, as a server that does not count
	/// them does.
	pub no_total_record_count: bool,
	/// Items Jellyfin has not found yet: on disk, but not listed until a media update names a
	/// path they are at or under. [`JellyfinState::hide`] puts them here.
	pub hidden: Vec<Value>,
	/// The tag of each primary image [`JellyfinState::drop_primary_image`] took away, by the
	/// item's id, for a refresh of the images to bring back.
	pub dropped_images: BTreeMap<String, String>,
	/// Queues a refresh of the images as the real app does: what it brings back is not there yet
	/// at the first read of the items after it.
	pub queues_refreshes: bool,
	/// The dropped images a queued refresh is about to bring back.
	#[serde(skip)]
	queued_images: BTreeMap<String, String>,
	/// The pictures items were given, by the item's id. Any other primary image is served as
	/// [`picture_of`] its item.
	pub given_images: BTreeMap<String, Vec<u8>>,
	/// How far the item list has been moved by [`Fault::ReorderPages`].
	#[serde(skip)]
	moved: usize,
}

impl JellyfinState {
	/// An empty Jellyfin 12 that takes `api_key`.
	#[must_use]
	pub fn new(api_key: &str) -> Self {
		Self {
			api_key: api_key.to_owned(),
			version: "12.4.0".to_owned(),
			product_name: "Jellyfin Server".to_owned(),
			..Self::default()
		}
	}

	/// A small Jellyfin: a library of three movies, a library with one show of one season and
	/// three episodes, the last of them not on disk, and two users.
	///
	/// The movie library's id is `id(1)` and the show library's is `id(2)`.
	#[must_use]
	pub fn example(api_key: &str) -> Self {
		let mut state = Self::new(api_key);
		let (movies, shows) = (id(1), id(2));
		let (movies_folder, shows_folder) = (id(11), id(12));

		let mut dubbed = movie(&id(102), &movies_folder, "Example Movie Two", 1002);
		dubbed["MediaStreams"] = json!([
			stream(0, "Video", "h264", None),
			stream(1, "Audio", "ac3", Some("jpn")),
			stream(2, "Audio", "aac", Some("eng")),
			stream(3, "Subtitle", "ass", Some("eng")),
		]);
		dubbed["MediaStreams"][2]["IsDefault"] = json!(false);
		dubbed["MediaStreams"][3]["IsForced"] = json!(true);

		let show = series(&id(201), &shows_folder, "Example Show", 2001);
		let first = season(&id(211), &show, 1);
		let mut missing = episode(&id(223), &first, 3);
		missing["LocationType"] = json!("Virtual");

		for field in ["Path", "Container", "RunTimeTicks"] {
			remove(&mut missing, field);
		}

		missing["MediaStreams"] = json!([]);

		let mut viewer = user(&id(902), "example-viewer");
		viewer["Configuration"]["AudioLanguagePreference"] = json!("jpn");
		viewer["Configuration"]["PlayDefaultAudioTrack"] = json!(false);
		viewer["Configuration"]["SubtitleLanguagePreference"] = json!("eng");
		viewer["Configuration"]["SubtitleMode"] = json!("Always");
		viewer["Policy"]["IsAdministrator"] = json!(false);

		state.virtual_folders = vec![
			virtual_folder(&movies, "Example Movies", "movies", "/media/movies"),
			virtual_folder(&shows, "Example Shows", "tvshows", "/media/shows"),
		];
		state.users = vec![user(&id(901), "example-admin"), viewer];
		state.items = vec![
			folder(&movies_folder, &movies, "/media/movies"),
			movie(&id(101), &movies_folder, "Example Movie One", 1001),
			dubbed,
			movie(&id(103), &movies_folder, "Example Movie Three", 1003),
			folder(&shows_folder, &shows, "/media/shows"),
			episode(&id(221), &first, 1),
			episode(&id(222), &first, 2),
			missing,
			first,
			show,
		];

		state
	}
}

impl JellyfinState {
	/// Takes every item at or under `path` out of the listing, as files Jellyfin has not scanned
	/// yet. A `POST /Library/Media/Updated` that names `path`, or a folder above it, lists them
	/// again. Returns how many it took.
	pub fn hide(&mut self, path: &str) -> usize {
		let (hidden, kept) = std::mem::take(&mut self.items)
			.into_iter()
			.partition::<Vec<_>, _>(|item| item_is_under(item, path));
		let count = hidden.len();

		self.items = kept;
		self.hidden.extend(hidden);

		count
	}

	/// Finishes the image refreshes that were asked for.
	fn finish_refreshes(&mut self) {
		for (id, tag) in std::mem::take(&mut self.queued_images) {
			if let Some(item) = self.items.iter_mut().find(|item| item["Id"] == id.as_str()) {
				if !item["ImageTags"].is_object() {
					item["ImageTags"] = json!({});
				}

				item["ImageTags"]["Primary"] = json!(tag);
			}
		}
	}

	/// Takes the primary image of the item `id` away, as when its file on disk was lost. A
	/// `POST /Items/{id}/Refresh` with `imageRefreshMode=FullRefresh` brings it back. Returns
	/// whether the item had one.
	pub fn drop_primary_image(&mut self, id: &str) -> bool {
		let Some(item) = self
			.items
			.iter_mut()
			.find(|item| item["Id"].as_str() == Some(id))
		else {
			return false;
		};
		let Some(tag) = item["ImageTags"]
			.as_object_mut()
			.and_then(|tags| tags.remove("Primary"))
		else {
			return false;
		};

		self.dropped_images
			.insert(id.to_owned(), tag.as_str().unwrap_or_default().to_owned());

		true
	}

	/// Whether `id` is the id of a library or of an item.
	fn has(&self, id: &str) -> bool {
		let libraries = self.virtual_folders.iter().map(|folder| &folder["ItemId"]);
		let items = self.items.iter().map(|item| &item["Id"]);

		libraries
			.chain(items)
			.any(|other| other.as_str() == Some(id))
	}
}

/// Whether the file or folder of `item` is `path` or under it.
fn item_is_under(item: &Value, path: &str) -> bool {
	let path = path.trim_end_matches('/');

	item["Path"].as_str().is_some_and(|own| {
		own == path
			|| own
				.strip_prefix(path)
				.is_some_and(|rest| rest.starts_with('/'))
	})
}

/// An id as Jellyfin writes one: 32 hex digits.
#[must_use]
pub fn id(number: u64) -> String {
	format!("{number:032x}")
}

fn remove(record: &mut Value, field: &str) {
	if let Some(fields) = record.as_object_mut() {
		fields.remove(field);
	}
}

/// The settings of a library with one folder, as `LibraryOptions` is written at 12.4.
#[must_use]
pub fn library_options(location: &str) -> Value {
	json!({
		"Enabled": true,
		"EnablePhotos": true,
		"EnableRealtimeMonitor": true,
		"EnableLUFSScan": false,
		"EnableChapterImageExtraction": false,
		"ExtractChapterImagesDuringLibraryScan": false,
		"EnableTrickplayImageExtraction": false,
		"ExtractTrickplayImagesDuringLibraryScan": false,
		"PathInfos": [{ "Path": location }],
		"SaveLocalMetadata": false,
		"EnableInternetProviders": true,
		"EnableAutomaticSeriesGrouping": true,
		"EnableEmbeddedTitles": false,
		"EnableEmbeddedExtrasTitles": false,
		"EnableEmbeddedEpisodeInfos": false,
		"AutomaticRefreshIntervalDays": 0,
		"PreferredMetadataLanguage": "en",
		"MetadataCountryCode": "US",
		"SeasonZeroDisplayName": "Specials",
		"MetadataSavers": [],
		"DisabledLocalMetadataReaders": [],
		"LocalMetadataReaderOrder": ["Nfo"],
		"DisabledSubtitleFetchers": [],
		"SubtitleFetcherOrder": [],
		"DisabledMediaSegmentProviders": [],
		"MediaSegmentProviderOrder": [],
		"SkipSubtitlesIfEmbeddedSubtitlesPresent": false,
		"SkipSubtitlesIfAudioTrackMatches": true,
		"SubtitleDownloadLanguages": ["eng"],
		"RequirePerfectSubtitleMatch": true,
		"SaveSubtitlesWithMedia": true,
		"SaveLyricsWithMedia": false,
		"SaveTrickplayWithMedia": false,
		"DisabledLyricFetchers": [],
		"LyricFetcherOrder": [],
		"PreferNonstandardArtistsTag": false,
		"UseCustomTagDelimiters": false,
		"CustomTagDelimiters": ["/", "|", ";", "\\"],
		"DelimiterWhitelist": [],
		"AutomaticallyAddToCollection": false,
		"AllowEmbeddedSubtitles": "AllowAll",
		"TypeOptions": [{
			"Type": "Movie",
			"MetadataFetchers": ["An Invented Provider"],
			"MetadataFetcherOrder": ["An Invented Provider"],
			"ImageFetchers": ["An Invented Provider"],
			"ImageFetcherOrder": ["An Invented Provider"],
			"ImageOptions": [],
			"SimilarItemProviders": [],
			"SimilarItemProviderOrder": [],
		}],
	})
}

/// A scanned library with one folder. `collection_type` is one of `CollectionTypeOptions`, in
/// lower case as the real app writes it, such as `movies` or `tvshows`.
#[must_use]
pub fn virtual_folder(item_id: &str, name: &str, collection_type: &str, location: &str) -> Value {
	json!({
		"Name": name,
		"Locations": [location],
		"CollectionType": collection_type,
		"LibraryOptions": library_options(location),
		"ItemId": item_id,
		"PrimaryImageItemId": item_id,
		"RefreshStatus": "Idle",
	})
}

/// An administrator with the playback settings a new user has.
#[must_use]
pub fn user(id: &str, name: &str) -> Value {
	json!({
		"Name": name,
		"ServerId": "00000000000000000000000000000abc",
		"Id": id,
		"HasPassword": true,
		"HasConfiguredPassword": true,
		"HasConfiguredEasyPassword": false,
		"EnableAutoLogin": false,
		"LastLoginDate": "2029-12-04T08:00:00.0000000Z",
		"LastActivityDate": "2029-12-04T09:30:00.0000000Z",
		"Configuration": {
			"PlayDefaultAudioTrack": true,
			"DisplayMissingEpisodes": false,
			"GroupedFolders": [],
			"SubtitleMode": "Default",
			"DisplayCollectionsView": false,
			"EnableLocalPassword": false,
			"OrderedViews": [],
			"LatestItemsExcludes": [],
			"MyMediaExcludes": [],
			"HidePlayedInLatest": true,
			"RememberAudioSelections": true,
			"RememberSubtitleSelections": true,
			"EnableNextEpisodeAutoPlay": true,
		},
		"Policy": {
			"IsAdministrator": true,
			"IsHidden": true,
			"EnableCollectionManagement": false,
			"EnableSubtitleManagement": false,
			"EnableLyricManagement": false,
			"IsDisabled": false,
			"BlockedTags": [],
			"AllowedTags": [],
			"EnableUserPreferenceAccess": true,
			"AccessSchedules": [],
			"BlockUnratedItems": [],
			"EnableRemoteControlOfOtherUsers": false,
			"EnableSharedDeviceControl": true,
			"EnableRemoteAccess": true,
			"EnableLiveTvManagement": true,
			"EnableLiveTvAccess": true,
			"EnableMediaPlayback": true,
			"EnableAudioPlaybackTranscoding": true,
			"EnableVideoPlaybackTranscoding": true,
			"EnablePlaybackRemuxing": true,
			"ForceRemoteSourceTranscoding": false,
			"EnableContentDeletion": false,
			"EnableContentDeletionFromFolders": [],
			"EnableContentDownloading": true,
			"EnableSyncTranscoding": true,
			"EnableMediaConversion": true,
			"EnabledDevices": [],
			"EnableAllDevices": true,
			"EnabledChannels": [],
			"EnableAllChannels": true,
			"EnabledFolders": [],
			"EnableAllFolders": true,
			"InvalidLoginAttemptCount": 0,
			"LoginAttemptsBeforeLockout": -1,
			"MaxActiveSessions": 0,
			"EnablePublicSharing": true,
			"BlockedMediaFolders": [],
			"BlockedChannels": [],
			"RemoteClientBitrateLimit": 0,
			"AuthenticationProviderId": "An.Invented.AuthenticationProvider",
			"PasswordResetProviderId": "An.Invented.PasswordResetProvider",
			"SyncPlayAccess": "CreateAndJoinGroups",
		},
	})
}

/// One stream of a file. `kind` is a `MediaStreamType`, such as `Audio`. An audio or a video
/// stream is the file's default one.
#[must_use]
pub fn stream(index: i64, kind: &str, codec: &str, language: Option<&str>) -> Value {
	let mut stream = json!({
		"Codec": codec,
		"IsInterlaced": false,
		"IsDefault": kind != "Subtitle",
		"IsForced": false,
		"IsHearingImpaired": false,
		"Type": kind,
		"Index": index,
		"IsExternal": false,
		"IsTextSubtitleStream": kind == "Subtitle",
		"SupportsExternalStream": kind == "Subtitle",
	});

	if let Some(language) = language {
		stream["Language"] = json!(language);
	}

	match kind {
		"Video" => {
			stream["Width"] = json!(1920);
			stream["Height"] = json!(1080);
			stream["BitRate"] = json!(8_000_000);
		}
		"Audio" => {
			stream["Channels"] = json!(6);
			stream["BitRate"] = json!(640_000);
		}
		_ => {}
	}

	stream
}

/// What every item has. The later the id, the later Jellyfin first saw the item.
fn item(id: &str, parent_id: &str, name: &str, kind: &str) -> Value {
	let order = u64::from_str_radix(id, 16).unwrap_or_default();

	json!({
		"Name": name,
		"ServerId": "00000000000000000000000000000abc",
		"Id": id,
		"DateCreated": format!(
			"2029-12-{:02}T{:02}:{:02}:00.0000000Z",
			1 + order / 1440 % 28,
			order / 60 % 24,
			order % 60,
		),
		"ParentId": parent_id,
		"Type": kind,
		"IsFolder": true,
		"LocationType": "FileSystem",
		"ProviderIds": {},
		"MediaStreams": [],
	})
}

/// `record` with a primary image, whose tag is made from its id as Jellyfin makes one from the
/// image's file.
fn with_image(mut record: Value) -> Value {
	let order =
		u64::from_str_radix(record["Id"].as_str().unwrap_or_default(), 16).unwrap_or_default();

	record["ImageTags"] = json!({ "Primary": format!("{:032x}", order ^ 0x1a2b_3c4d) });

	record
}

/// `record` as a file: a container, a running time and three streams, one of each kind.
fn with_file(mut record: Value, path: &str) -> Value {
	record["Path"] = json!(path);
	record["Container"] = json!("mkv");
	record["IsFolder"] = json!(false);
	record["MediaType"] = json!("Video");
	record["VideoType"] = json!("VideoFile");
	record["RunTimeTicks"] = json!(54_000_000_000_i64);
	record["MediaStreams"] = json!([
		stream(0, "Video", "hevc", None),
		stream(1, "Audio", "eac3", Some("eng")),
		stream(2, "Subtitle", "subrip", Some("eng")),
	]);

	record
}

/// A folder on disk, such as the one a library reads. Jellyfin puts it between a library and
/// what is in it, so a movie's `ParentId` is this folder's id and not the library's.
#[must_use]
pub fn folder(id: &str, parent_id: &str, path: &str) -> Value {
	let name = path.rsplit('/').next().unwrap_or(path);
	let mut folder = item(id, parent_id, name, "Folder");

	folder["Path"] = json!(path);

	folder
}

/// A movie with a file, known at TMDB and IMDb.
#[must_use]
pub fn movie(id: &str, parent_id: &str, name: &str, tmdb_id: i64) -> Value {
	let mut movie = with_file(
		with_image(item(id, parent_id, name, "Movie")),
		&format!("/media/movies/{name} (2029)/{name} (2029).mkv"),
	);

	movie["ProviderIds"] = json!({
		"Tmdb": tmdb_id.to_string(),
		"Imdb": format!("tt{tmdb_id:07}"),
	});
	movie["PremiereDate"] = json!("2029-01-01T00:00:00.0000000Z");
	movie["ProductionYear"] = json!(2029);

	movie
}

/// A show, known at TMDB and TVDB.
#[must_use]
pub fn series(id: &str, parent_id: &str, name: &str, tmdb_id: i64) -> Value {
	let mut series = with_image(item(id, parent_id, name, "Series"));

	series["Path"] = json!(format!("/media/shows/{name}"));
	series["ProviderIds"] = json!({
		"Tmdb": tmdb_id.to_string(),
		"Tvdb": (tmdb_id + 298_000).to_string(),
	});
	series["PremiereDate"] = json!("2029-01-01T00:00:00.0000000Z");
	series["ProductionYear"] = json!(2029);

	series
}

/// A season of `series`.
#[must_use]
pub fn season(id: &str, series: &Value, number: i64) -> Value {
	let parent = series["Id"].as_str().unwrap_or_default();
	let mut season = item(id, parent, &format!("Season {number}"), "Season");

	season["Path"] = json!(format!(
		"{}/Season {number:02}",
		series["Path"].as_str().unwrap_or_default()
	));
	season["IndexNumber"] = json!(number);
	season["SeriesId"] = series["Id"].clone();
	season["SeriesName"] = series["Name"].clone();

	season
}

/// An episode of `season`, with a file.
#[must_use]
pub fn episode(id: &str, season: &Value, number: i64) -> Value {
	let parent = season["Id"].as_str().unwrap_or_default();
	let season_number = season["IndexNumber"].as_i64().unwrap_or_default();
	let show = season["SeriesName"].as_str().unwrap_or_default();
	let mut episode = with_file(
		with_image(item(
			id,
			parent,
			&format!("Example Episode {number}"),
			"Episode",
		)),
		&format!(
			"{}/{show} - S{season_number:02}E{number:02}.mkv",
			season["Path"].as_str().unwrap_or_default()
		),
	);

	episode["IndexNumber"] = json!(number);
	episode["ParentIndexNumber"] = json!(season_number);
	episode["SeasonId"] = season["Id"].clone();
	episode["SeasonName"] = season["Name"].clone();
	episode["SeriesId"] = season["SeriesId"].clone();
	episode["SeriesName"] = season["SeriesName"].clone();
	episode["ProviderIds"] = json!({ "Tvdb": format!("9{season_number:02}{number:03}") });

	episode
}

/// An airing in the live TV guide of episode `number` of season `season` of `show`, without a
/// picture.
#[must_use]
pub fn programme(id: &str, show: &str, season: i64, number: i64, title: &str) -> Value {
	// The API says `Program` here, though it is asked for `LiveTvProgram`
	let mut programme = item(id, &self::id(9001), show, "Program");

	remove(&mut programme, "LocationType");
	programme["EpisodeTitle"] = json!(title);
	programme["ParentIndexNumber"] = json!(season);
	programme["IndexNumber"] = json!(number);
	programme["IsSeries"] = json!(true);
	programme["ImageTags"] = json!({});

	programme
}

/// The picture the mock serves for the item `id` until it is given another.
#[must_use]
pub fn picture_of(id: &str) -> Vec<u8> {
	format!("the picture of {id}").into_bytes()
}

/// A running mock Jellyfin. It is a [`Mock`], plus a way to change what it serves.
#[derive(Debug)]
pub struct MockJellyfin {
	mock: Mock,
	state: Arc<Mutex<JellyfinState>>,
}

impl MockJellyfin {
	/// The state the mock serves, to read or change while it runs.
	pub fn state(&self) -> MutexGuard<'_, JellyfinState> {
		lock(&self.state)
	}
}

impl Deref for MockJellyfin {
	type Target = Mock;

	fn deref(&self) -> &Mock {
		&self.mock
	}
}

/// Starts a mock Jellyfin on a free loopback port.
pub async fn start(state: JellyfinState) -> io::Result<MockJellyfin> {
	start_on(SocketAddr::from(([127, 0, 0, 1], 0)), state).await
}

/// Starts a mock Jellyfin on `listen`.
pub async fn start_on(listen: SocketAddr, state: JellyfinState) -> io::Result<MockJellyfin> {
	let api_key = state.api_key.clone();
	let state = Arc::new(Mutex::new(state));
	let routes = Router::new()
		.route("/System/Info", get(system_info))
		.route("/Library/VirtualFolders", get(virtual_folders))
		.route("/Users", get(users))
		.route("/Users/{id}", get(one_user))
		.route("/Users/Configuration", post(set_user_configuration))
		.route(
			"/Library/VirtualFolders/LibraryOptions",
			post(set_library_options),
		)
		.route("/Items", get(items))
		.route("/Library/Media/Updated", post(media_updated))
		.route("/Items/{id}/Refresh", post(refresh_item))
		.route(
			"/Items/{id}/Images/Primary",
			get(primary_image).post(set_primary_image),
		)
		.route("/LiveTv/Programs", get(programmes))
		.fallback(not_found)
		.with_state(Arc::clone(&state));
	let app = App {
		authorized: Box::new(move |headers: &HeaderMap| {
			headers
				.get(AUTHORIZATION)
				.and_then(|value| value.to_str().ok())
				.and_then(token)
				.is_some_and(|token| token == api_key)
		}),
		// Jellyfin answers a token it does not know with 401 and no body
		refusal: || StatusCode::UNAUTHORIZED.into_response(),
		enum_keys: &[
			"Type",
			"CollectionType",
			"LocationType",
			"RefreshStatus",
			"SubtitleMode",
			"AllowEmbeddedSubtitles",
		],
	};

	Ok(MockJellyfin {
		mock: server::start(listen, routes, app).await?,
		state,
	})
}

/// The `Token` of an `Authorization` header in the `MediaBrowser` scheme, read as the real app
/// reads it: the values are split at the commas outside quotes, stripped of their quotes and
/// URL-decoded.
fn token(header: &str) -> Option<String> {
	let (scheme, parts) = header.split_once(' ')?;

	if !scheme.eq_ignore_ascii_case(SCHEME) {
		return None;
	}

	let mut quoted = false;

	parts
		.split(|letter| {
			quoted ^= letter == '"';

			letter == ',' && !quoted
		})
		.filter_map(|pair| pair.split_once('='))
		.find(|(name, _)| name.trim() == "Token")
		.map(|(_, value)| url_decoded(value.trim_matches('"')))
}

/// `text` as the real app's URL decoding leaves it: every `%XX` is the byte it stands for, and a
/// plus sign is a space.
fn url_decoded(text: &str) -> String {
	let mut bytes = Vec::with_capacity(text.len());
	let mut rest = text.as_bytes();

	while let Some((&first, after)) = rest.split_first() {
		let escaped = (first == b'%')
			.then(|| after.get(..2))
			.flatten()
			.and_then(|digits| std::str::from_utf8(digits).ok())
			.and_then(|digits| u8::from_str_radix(digits, 16).ok());

		if let Some(byte) = escaped {
			bytes.push(byte);
			rest = after.get(2..).unwrap_or_default();
		} else {
			bytes.push(if first == b'+' { b' ' } else { first });
			rest = after;
		}
	}

	String::from_utf8_lossy(&bytes).into_owned()
}

type Shared = State<Arc<Mutex<JellyfinState>>>;
type Params = Query<HashMap<String, String>>;
type Injected = Option<Extension<Fault>>;

async fn not_found() -> Response {
	StatusCode::NOT_FOUND.into_response()
}

async fn system_info(State(state): Shared) -> Response {
	let state = lock(&state);

	Json(json!({
		"LocalAddress": "http://192.0.2.10:8096",
		"ServerName": "example-server",
		"Version": state.version,
		"ProductName": state.product_name,
		"OperatingSystem": "",
		"Id": "00000000000000000000000000000abc",
		"StartupWizardCompleted": true,
		"OperatingSystemDisplayName": "",
		"PackageName": "an-invented-package",
		"HasPendingRestart": false,
		"IsShuttingDown": false,
		"SupportsLibraryMonitor": true,
		"WebSocketPortNumber": 8096,
		"CompletedInstallations": [],
		"CanSelfRestart": true,
		"CanLaunchWebBrowser": false,
		"ProgramDataPath": "/var/lib/example",
		"WebPath": "/usr/share/example/web",
		"ItemsByNamePath": "/var/lib/example/metadata",
		"CachePath": "/var/cache/example",
		"LogPath": "/var/log/example",
		"InternalMetadataPath": "/var/lib/example/metadata",
		"TranscodingTempPath": "/var/cache/example/transcodes",
		"CastReceiverApplications": [],
		"HasUpdateAvailable": false,
		"EncoderLocation": "System",
		"SystemArchitecture": "X64",
	}))
	.into_response()
}

async fn virtual_folders(State(state): Shared) -> Response {
	Json(Value::Array(lock(&state).virtual_folders.clone())).into_response()
}

async fn users(State(state): Shared) -> Response {
	Json(Value::Array(lock(&state).users.clone())).into_response()
}

/// An id from a query, as the real app reads a GUID: with or without hyphens, in any case. `Err`
/// is the 400 the real app answers for anything else.
fn guid(raw: &str) -> Result<String, Response> {
	let digits: String = raw
		.chars()
		.filter(|letter| *letter != '-')
		.map(|letter| letter.to_ascii_lowercase())
		.collect();

	if digits.len() == 32 && digits.bytes().all(|digit| digit.is_ascii_hexdigit()) {
		Ok(digits)
	} else {
		Err(StatusCode::BAD_REQUEST.into_response())
	}
}

/// Whether the chain of `ParentId` from `item` leads to `ancestor`. `direct` stops at the first
/// link.
fn is_under(items: &[Value], item: &Value, ancestor: &str, direct: bool) -> bool {
	let mut parent = item["ParentId"].as_str();

	// A chain is never longer than the list, and the count stops one that loops
	for _ in 0..=items.len() {
		let Some(id) = parent else {
			return false;
		};

		if id == ancestor {
			return true;
		}

		if direct {
			return false;
		}

		parent = items
			.iter()
			.find(|other| other["Id"].as_str() == Some(id))
			.and_then(|other| other["ParentId"].as_str());
	}

	false
}

async fn items(State(state): Shared, Query(params): Params, fault: Injected) -> Response {
	let param = |name: &str| params.get(name).map(String::as_str);
	let list = |name: &str| -> Vec<&str> {
		param(name)
			.into_iter()
			.flat_map(|value| value.split(','))
			.filter(|value| !value.is_empty())
			.collect()
	};
	let number = |name: &str, default: usize| {
		param(name)
			.and_then(|value| value.parse().ok())
			.unwrap_or(default)
	};
	let ids = match list("ids")
		.into_iter()
		.map(guid)
		.collect::<Result<Vec<_>, _>>()
	{
		Ok(ids) => ids,
		Err(refusal) => return refusal,
	};
	let parent = match param("parentId").map(guid).transpose() {
		Ok(parent) => parent,
		Err(refusal) => return refusal,
	};
	let (kinds, fields) = (list("includeItemTypes"), list("fields"));
	let recursive = param("recursive") == Some("true");
	let mut state = lock(&state);

	// The real app looks the parent up first, and what it throws for one it does not have comes
	// out as a 400 with this text
	if let Some(parent) = &parent
		&& !state.has(parent)
	{
		return (StatusCode::BAD_REQUEST, "Error processing request.").into_response();
	}

	let mut records: Vec<Value> = state
		.items
		.iter()
		.filter(|item| {
			let id = item["Id"].as_str().unwrap_or_default();

			if !ids.is_empty() {
				return ids.iter().any(|wanted| wanted == id);
			}

			parent
				.as_deref()
				.is_none_or(|parent| is_under(&state.items, item, parent, !recursive))
		})
		.filter(|item| kinds.is_empty() || kinds.iter().any(|kind| item["Type"] == json!(kind)))
		.cloned()
		.collect();
	state.finish_refreshes();

	// The real app sorts by the name unless it is asked for another order, and by the name last
	// in any order
	records.sort_by(|a, b| {
		let key = |item: &Value| {
			let created = if param("sortBy") == Some("DateCreated") {
				item["DateCreated"].as_str().unwrap_or_default().to_owned()
			} else {
				String::new()
			};

			(
				created,
				item["Name"].as_str().unwrap_or_default().to_owned(),
			)
		};

		key(a).cmp(&key(b))
	});

	if param("sortOrder") == Some("Descending") {
		records.reverse();
	}

	let total = records.len();

	if matches!(fault, Some(Extension(Fault::ReorderPages))) {
		state.moved += 1;
	}

	if total > 0 {
		records.rotate_left(state.moved % total);
	}

	let images = (param("enableImages") != Some("false")).then(|| list("enableImageTypes"));
	let page: Vec<Value> = records
		.into_iter()
		.skip(number("startIndex", 0))
		.take(number("limit", NO_LIMIT))
		.map(|item| asked_of(item, &fields, images.as_deref()))
		.collect();

	let mut answer = json!({
		"Items": page,
		"TotalRecordCount": total,
		"StartIndex": number("startIndex", 0),
	});

	if state.no_total_record_count {
		remove(&mut answer, "TotalRecordCount");
	}

	Json(answer).into_response()
}

/// The user `id`, or the real app's 404.
async fn one_user(State(state): Shared, Path(id): Path<String>) -> Response {
	let id = match guid(&id) {
		Ok(id) => id,
		Err(refused) => return refused,
	};

	lock(&state)
		.users
		.iter()
		.find(|user| user["Id"] == json!(id))
		.map_or_else(
			|| StatusCode::NOT_FOUND.into_response(),
			|user| Json(user.clone()).into_response(),
		)
}

/// Replaces the configuration of the user the query names.
async fn set_user_configuration(
	State(state): Shared,
	Query(params): Params,
	Json(body): Json<Value>,
) -> Response {
	let id = match guid(params.get("userId").map_or("", String::as_str)) {
		Ok(id) => id,
		Err(refused) => return refused,
	};

	match lock(&state)
		.users
		.iter_mut()
		.find(|user| user["Id"] == json!(id))
	{
		Some(user) => {
			user["Configuration"] = body;
			StatusCode::NO_CONTENT.into_response()
		}
		None => StatusCode::NOT_FOUND.into_response(),
	}
}

/// Replaces the options of the library the body names.
async fn set_library_options(State(state): Shared, Json(body): Json<Value>) -> Response {
	let id = match guid(body["Id"].as_str().unwrap_or_default()) {
		Ok(id) => id,
		Err(refused) => return refused,
	};

	match lock(&state)
		.virtual_folders
		.iter_mut()
		.find(|folder| folder["ItemId"] == json!(id))
	{
		Some(folder) => {
			folder["LibraryOptions"] = body["LibraryOptions"].clone();
			StatusCode::NO_CONTENT.into_response()
		}
		None => StatusCode::NOT_FOUND.into_response(),
	}
}

/// `item` with the fields a request did not ask for taken out. `images` is `None` when the
/// request asked for no images, or the types it asked for, all of them when it named none: the
/// real app fills the tags only when images are asked for, and then only of those types.
fn asked_of(mut item: Value, fields: &[&str], images: Option<&[&str]>) -> Value {
	for field in ASKED_FIELDS {
		if !fields.contains(&field) {
			remove(&mut item, field);
		}
	}

	match images {
		None => remove(&mut item, "ImageTags"),
		Some(types) if !types.is_empty() => {
			if let Some(tags) = item["ImageTags"].as_object_mut() {
				tags.retain(|kind, _| types.contains(&kind.as_str()));
			}
		}
		Some(_) => {}
	}

	item
}

/// `POST /Library/Media/Updated`: every hidden item at or under a path it names is listed
/// again. The real app answers 204 before it scans, and 400 for a body it can't read.
async fn media_updated(State(state): Shared, body: Option<Json<Value>>) -> Response {
	let Some(Json(body)) = body else {
		return StatusCode::BAD_REQUEST.into_response();
	};
	let Some(updates) = body["Updates"].as_array() else {
		return StatusCode::BAD_REQUEST.into_response();
	};
	let paths: Vec<&str> = updates
		.iter()
		.filter_map(|update| update["Path"].as_str())
		.filter(|path| !path.is_empty())
		.collect();
	let mut state = lock(&state);
	let (found, still) = std::mem::take(&mut state.hidden)
		.into_iter()
		.partition::<Vec<_>, _>(|item| paths.iter().any(|path| item_is_under(item, path)));

	state.hidden = still;
	state.items.extend(found);

	StatusCode::NO_CONTENT.into_response()
}

/// `POST /Items/{id}/Refresh`: a refresh of the images brings back a primary image that was
/// dropped. Nothing else of the item changes. The real app answers 204, and 404 for an item it
/// does not have.
async fn refresh_item(
	State(state): Shared,
	Path(raw): Path<String>,
	Query(params): Params,
) -> Response {
	let id = match guid(&raw) {
		Ok(id) => id,
		Err(refusal) => return refusal,
	};
	let mut state = lock(&state);
	let state = &mut *state;

	if !state.has(&id) {
		return StatusCode::NOT_FOUND.into_response();
	}

	if params.get("imageRefreshMode").map(String::as_str) == Some("FullRefresh")
		&& let Some(tag) = state.dropped_images.remove(&id)
	{
		state.queued_images.insert(id, tag);
		if !state.queues_refreshes {
			state.finish_refreshes();
		}
	}

	StatusCode::NO_CONTENT.into_response()
}

/// `GET /LiveTv/Programs`: the guide, a page of it at a time, in the order it was written.
async fn programmes(State(state): Shared, Query(params): Params) -> Response {
	let number = |name: &str, default: usize| {
		params
			.get(name)
			.and_then(|value| value.parse().ok())
			.unwrap_or(default)
	};
	let all: Vec<Value> = lock(&state)
		.items
		.iter()
		.filter(|item| item["Type"] == "Program")
		.cloned()
		.collect();
	let page: Vec<&Value> = all
		.iter()
		.skip(number("startIndex", 0))
		.take(number("limit", NO_LIMIT))
		.collect();

	Json(json!({
		"Items": page,
		"TotalRecordCount": all.len(),
		"StartIndex": number("startIndex", 0),
	}))
	.into_response()
}

/// `GET /Items/{id}/Images/Primary`: the picture, or the real app's 404 for an item without one.
async fn primary_image(State(state): Shared, Path(raw): Path<String>) -> Response {
	let id = match guid(&raw) {
		Ok(id) => id,
		Err(refusal) => return refusal,
	};
	let state = lock(&state);
	let has_one = state
		.items
		.iter()
		.any(|item| item["Id"] == json!(id) && item["ImageTags"]["Primary"].is_string());

	if !has_one {
		return StatusCode::NOT_FOUND.into_response();
	}

	let picture = state
		.given_images
		.get(&id)
		.cloned()
		.unwrap_or_else(|| picture_of(&id));

	([(CONTENT_TYPE, "image/jpeg")], picture).into_response()
}

/// `POST /Items/{id}/Images/Primary`: the item has the picture in the body from then on. The real
/// app answers 400 for a body that does not say it is a picture, and fails with a 500 on one that
/// is not base64.
async fn set_primary_image(
	State(state): Shared,
	Path(raw): Path<String>,
	headers: HeaderMap,
	body: String,
) -> Response {
	let id = match guid(&raw) {
		Ok(id) => id,
		Err(refusal) => return refusal,
	};
	let mut state = lock(&state);
	let state = &mut *state;
	let Some(item) = state.items.iter_mut().find(|item| item["Id"] == json!(id)) else {
		return StatusCode::NOT_FOUND.into_response();
	};
	let is_a_picture = headers
		.get(CONTENT_TYPE)
		.and_then(|value| value.to_str().ok())
		.is_some_and(|kind| kind.starts_with("image/"));

	if !is_a_picture {
		return (StatusCode::BAD_REQUEST, "Incorrect ContentType.").into_response();
	}

	let Ok(picture) = STANDARD.decode(body) else {
		return StatusCode::INTERNAL_SERVER_ERROR.into_response();
	};

	if !item["ImageTags"].is_object() {
		item["ImageTags"] = json!({});
	}

	item["ImageTags"]["Primary"] = json!(format!("{:032x}", picture.len()));
	state.given_images.insert(id, picture);

	StatusCode::NO_CONTENT.into_response()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn reads_the_token_as_the_real_app_does() {
		let plain = token(r#"MediaBrowser Token="abc123""#);
		let among = token(r#"MediaBrowser Client="A Client", Device="A, B", Token="a%22b%2Cc""#);
		let bare = token("mediabrowser Token=abc+123");
		let other_scheme = token(r#"Bearer Token="abc123""#);
		let no_token = token(r#"MediaBrowser Client="A Client""#);

		assert_eq!(plain.as_deref(), Some("abc123"));
		assert_eq!(among.as_deref(), Some("a\"b,c"));
		assert_eq!(bare.as_deref(), Some("abc 123"));
		assert_eq!(other_scheme, None);
		assert_eq!(no_token, None);
	}

	#[test]
	fn a_library_holds_what_its_folders_hold_at_any_depth() {
		let state = JellyfinState::example("key");
		let of = |library: &str, direct: bool| -> Vec<String> {
			state
				.items
				.iter()
				.filter(|item| is_under(&state.items, item, library, direct))
				.filter_map(|item| item["Name"].as_str().map(str::to_owned))
				.collect()
		};

		let shows = of(&id(2), false);
		let directly = of(&id(2), true);

		assert_eq!(
			shows,
			[
				"shows",
				"Example Episode 1",
				"Example Episode 2",
				"Example Episode 3",
				"Season 1",
				"Example Show",
			]
		);
		assert_eq!(directly, ["shows"]);
	}
}
