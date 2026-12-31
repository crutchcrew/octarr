//! A mock Radarr: the read side of API v3 that octarr's tentacle uses.
//!
//! The records are JSON values in Radarr's own shape, so a test can bend one any way it likes:
//! `movie["status"] = json!("somethingNew")`. The functions below build records that hold every
//! field the real app sends for them, with invented content.

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard};

use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::arr::{
	Settings, authorized, by_id, grab_release, moved, not_found, of_parent, page, releases_for,
	remove_queue_row, set_record, settings_routes, start_command,
};
pub use crate::arr::{command, download_client_config, indexer, indexer_config, release};
use crate::server::{self, App, Fault, Mock, lock};

/// What the mock serves.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RadarrState {
	/// The API key a request must carry in `X-Api-Key`.
	pub api_key: String,
	/// The version `system/status` reports.
	pub version: String,
	/// The movies, as `MovieResource` values.
	pub movies: Vec<Value>,
	/// The movie files, as `MovieFileResource` values.
	pub movie_files: Vec<Value>,
	/// The queue, as `QueueResource` values.
	pub queue: Vec<Value>,
	/// The quality profiles, as `QualityProfileResource` values.
	pub quality_profiles: Vec<Value>,
	/// The root folders, as `RootFolderResource` values.
	pub root_folders: Vec<Value>,
	/// The tags, as `TagResource` values.
	pub tags: Vec<Value>,
	/// The collections, as `CollectionResource` values.
	pub collections: Vec<Value>,
	/// The commands, as `CommandResource` values.
	pub commands: Vec<Value>,
	/// How Radarr handles files, as a `MediaManagementConfigResource` value.
	#[serde(default = "media_management")]
	pub media_management: Value,
	/// What an interactive search finds, as `ReleaseResource` values.
	pub releases: Vec<Value>,
	/// The releases grabbed, in the order they were.
	pub grabbed: Vec<Value>,
	/// The rows taken out of the queue, with the flags each was taken out with.
	pub removed: Vec<Value>,
	/// The indexers, as `IndexerResource` values.
	pub indexers: Vec<Value>,
	/// The notifications, webhooks among them, as `NotificationResource` values.
	pub notifications: Vec<Value>,
	/// How finished downloads are handled, as a `DownloadClientConfigResource` value.
	#[serde(default = "download_client_config")]
	pub download_client: Value,
	/// What applies to every indexer, as an `IndexerConfigResource` value.
	#[serde(default = "indexer_config")]
	pub indexer_config: Value,
	/// How far a paged list has been moved by [`Fault::ReorderPages`].
	#[serde(skip)]
	moved: usize,
}

impl RadarrState {
	/// An empty Radarr 7 that takes `api_key`.
	#[must_use]
	pub fn new(api_key: &str) -> Self {
		Self {
			api_key: api_key.to_owned(),
			version: "7.0.3.10918".to_owned(),
			media_management: media_management(),
			download_client: download_client_config(),
			indexer_config: indexer_config(),
			..Self::default()
		}
	}

	/// A small library: a movie with its file, one that is out and missing, one that is not out
	/// yet and one nobody monitors, a queue with one item of each kind a state tracker has to
	/// tell apart, a quality profile, a collection and two commands.
	#[must_use]
	pub fn example(api_key: &str) -> Self {
		let mut state = Self::new(api_key);
		let mut announced = movie(3, "Unreleased Example Movie", None);
		announced["status"] = json!("announced");
		announced["isAvailable"] = json!(false);
		announced["inCinemas"] = json!("2031-06-01T00:00:00Z");
		announced["physicalRelease"] = Value::Null;
		announced["digitalRelease"] = Value::Null;
		announced["releaseDate"] = json!("2031-08-30T00:00:00Z");
		let mut ignored = movie(4, "Unmonitored Example Movie", None);
		ignored["monitored"] = json!(false);
		let mut blocked = queue_item(3, Some(2), "Another Example Movie 2020 Third Copy");
		blocked["status"] = json!("completed");
		blocked["trackedDownloadStatus"] = json!("warning");
		blocked["trackedDownloadState"] = json!("importBlocked");
		blocked["statusMessages"] = json!([{
			"title": "Another Example Movie 2020 Third Copy",
			"messages": ["No files found are eligible for import"],
		}]);
		let mut failed = queue_item(4, None, "Unknown Example Release");
		failed["status"] = json!("failed");
		failed["trackedDownloadStatus"] = json!("error");
		failed["trackedDownloadState"] = json!("failedPending");
		failed["errorMessage"] = json!("The download is missing files");

		state.movies = vec![
			movie(1, "Example Movie", Some(501)),
			movie(2, "Another Example Movie", None),
			announced,
			ignored,
		];
		state.movie_files = vec![movie_file(501, 1)];
		state.queue = vec![
			queue_item(1, Some(2), "Another Example Movie 2020"),
			queue_item(2, Some(2), "Another Example Movie 2020 Second Copy"),
			blocked,
			failed,
		];
		state.indexers = vec![
			indexer(1, "Example Indexer"),
			indexer(2, "Example Indexer Two"),
		];
		state.quality_profiles = vec![quality_profile(1, "Example Profile")];
		state.collections = vec![collection(1, "Example Collection", 1)];
		state.commands = vec![
			command(1, "RefreshMovie", "completed"),
			command(2, "RssSync", "started"),
		];

		state
	}
}

/// A released, monitored movie. With a file id it has its file, without one it is missing.
#[must_use]
pub fn movie(id: i64, title: &str, file: Option<i64>) -> Value {
	json!({
		"id": id,
		"title": title,
		"originalTitle": title,
		"originalLanguage": { "id": 1, "name": "English" },
		"alternateTitles": [],
		"secondaryYear": null,
		"secondaryYearSourceId": 0,
		"sortTitle": title.to_lowercase(),
		"sizeOnDisk": if file.is_some() { 4_500_000_000_i64 } else { 0 },
		"status": "released",
		"overview": "An invented movie for tests.",
		"inCinemas": "2020-01-10T00:00:00Z",
		"physicalRelease": "2020-04-20T00:00:00Z",
		"digitalRelease": "2020-03-15T00:00:00Z",
		"releaseDate": "2020-03-15T00:00:00Z",
		"images": [],
		"website": "",
		"year": 2020,
		"youTubeTrailerId": "",
		"studio": "Example Studio",
		"path": format!("/example/movies/{title} (2020)"),
		"qualityProfileId": 1,
		"hasFile": file.is_some(),
		"movieFileId": file.unwrap_or(0),
		"monitored": true,
		"minimumAvailability": "released",
		"isAvailable": true,
		"folderName": format!("/example/movies/{title} (2020)"),
		"runtime": 110,
		"cleanTitle": title.to_lowercase().replace(' ', ""),
		"imdbId": format!("tt{:07}", 9_100_000 + id),
		"tmdbId": 9_200_000 + id,
		"titleSlug": (9_200_000 + id).to_string(),
		"rootFolderPath": "/example/movies/",
		"certification": "PG",
		"genres": ["Drama"],
		"keywords": [],
		"tags": [],
		"added": "2021-03-04T05:06:07Z",
		"ratings": {},
		"movieFile": file.map(|file| movie_file(file, id)),
		"collection": { "title": "Example Collection", "tmdbId": 9_300_001 },
		"popularity": 1.5,
		"lastSearchTime": "2024-05-06T07:08:09Z",
		"statistics": {
			"movieFileCount": i64::from(file.is_some()),
			"sizeOnDisk": if file.is_some() { 4_500_000_000_i64 } else { 0 },
			"releaseGroups": [],
		},
	})
}

/// A movie file with its media info.
#[must_use]
pub fn movie_file(id: i64, movie_id: i64) -> Value {
	json!({
		"id": id,
		"movieId": movie_id,
		"relativePath": "Example Movie (2020).mkv",
		"path": "/example/movies/Example Movie (2020)/Example Movie (2020).mkv",
		"size": 4_500_000_000_i64,
		"dateAdded": "2021-03-05T06:07:08Z",
		"sceneName": "Example.Movie.2020",
		"releaseGroup": "EXAMPLE",
		"edition": "",
		"languages": [{ "id": 1, "name": "English" }],
		"quality": {
			"quality": {
				"id": 3,
				"name": "WEBDL-1080p",
				"source": "webdl",
				"resolution": 1080,
				"modifier": "none",
			},
			"revision": { "version": 1, "real": 0, "isRepack": false },
		},
		"customFormats": [],
		"customFormatScore": 0,
		"indexerFlags": 0,
		"mediaInfo": {
			"id": 0,
			"audioBitrate": 640_000,
			"audioChannels": 5.1,
			"audioCodec": "EAC3",
			"audioLanguages": "eng",
			"audioStreamCount": 1,
			"videoBitDepth": 8,
			"videoBitrate": 8_000_000,
			"videoCodec": "h264",
			"videoFps": 23.976,
			"videoDynamicRange": "",
			"videoDynamicRangeType": "",
			"resolution": "1920x1080",
			"runTime": "1:50:00",
			"scanType": "Progressive",
			"subtitles": "eng",
		},
		"originalFilePath": "Example.Movie.2020/example.movie.2020.mkv",
		"qualityCutoffNotMet": false,
	})
}

/// A queue item that is downloading without trouble. With no movie it is an item Radarr could
/// not match, which the queue lists only when asked to.
#[must_use]
pub fn queue_item(id: i64, movie_id: Option<i64>, title: &str) -> Value {
	json!({
		"id": id,
		"movieId": movie_id,
		"languages": [{ "id": 1, "name": "English" }],
		"quality": {
			"quality": {
				"id": 3,
				"name": "WEBDL-1080p",
				"source": "webdl",
				"resolution": 1080,
				"modifier": "none",
			},
			"revision": { "version": 1, "real": 0, "isRepack": false },
		},
		"customFormats": [],
		"customFormatScore": 0,
		"size": 4_500_000_000.0,
		"title": title,
		"estimatedCompletionTime": "2030-01-01T01:00:00Z",
		"added": format!("2030-01-01T00:{:02}:00Z", id % 60),
		"status": "downloading",
		"trackedDownloadStatus": "ok",
		"trackedDownloadState": "downloading",
		"statusMessages": [],
		"downloadId": format!("{id:040X}"),
		"protocol": "torrent",
		"downloadClient": "Example Client",
		"downloadClientHasPostImportCategory": false,
		"indexer": "Example Indexer",
		"outputPath": format!("/example/downloads/{title}"),
		"sizeleft": 2_250_000_000.0,
		"timeleft": "00:30:00",
	})
}

/// A quality profile that allows two qualities.
#[must_use]
pub fn quality_profile(id: i64, name: &str) -> Value {
	json!({
		"id": id,
		"name": name,
		"upgradeAllowed": true,
		"cutoff": 3,
		"items": [
			{
				"quality": {
					"id": 1,
					"name": "SDTV",
					"source": "tv",
					"resolution": 480,
					"modifier": "none",
				},
				"items": [],
				"allowed": false,
			},
			{
				"quality": {
					"id": 3,
					"name": "WEBDL-1080p",
					"source": "webdl",
					"resolution": 1080,
					"modifier": "none",
				},
				"items": [],
				"allowed": true,
			},
		],
		"minFormatScore": 0,
		"cutoffFormatScore": 0,
		"minUpgradeFormatScore": 1,
		"formatItems": [],
		"language": { "id": 1, "name": "English" },
	})
}

/// A monitored collection of two movies, one of which Radarr has. A movie added from it gets
/// the quality profile `quality_profile_id`.
#[must_use]
pub fn collection(id: i64, title: &str, quality_profile_id: i64) -> Value {
	let member = |tmdb_id: i64, title: &str, existing: bool| {
		json!({
			"tmdbId": tmdb_id,
			"imdbId": format!("tt{:07}", tmdb_id - 100_000),
			"title": title,
			"cleanTitle": title.to_lowercase().replace(' ', ""),
			"sortTitle": title.to_lowercase(),
			"status": "released",
			"overview": "An invented movie for tests.",
			"runtime": 110,
			"images": [],
			"year": 2020,
			"ratings": {},
			"genres": ["Drama"],
			"folder": format!("{title} (2020)"),
			"isExisting": existing,
			"isExcluded": false,
		})
	};

	json!({
		"id": id,
		"title": title,
		"sortTitle": title.to_lowercase(),
		"tmdbId": 9_300_000 + id,
		"images": [],
		"overview": "An invented collection for tests.",
		"monitored": true,
		"rootFolderPath": "/example/movies/",
		"qualityProfileId": quality_profile_id,
		"searchOnAdd": true,
		"minimumAvailability": "released",
		"movies": [
			member(9_200_001, "Example Movie", true),
			member(9_200_009, "Example Movie Returns", false),
		],
		"missingMovies": 1,
		"tags": [],
	})
}

/// The media management settings of a fresh install, plus a recycle bin.
#[must_use]
pub fn media_management() -> Value {
	json!({
		"id": 1,
		"autoUnmonitorPreviouslyDownloadedMovies": false,
		"recycleBin": "/example/recycle",
		"recycleBinCleanupDays": 7,
		"downloadPropersAndRepacks": "preferAndUpgrade",
		"createEmptyMovieFolders": false,
		"deleteEmptyFolders": false,
		"fileDate": "none",
		"rescanAfterRefresh": "always",
		"autoRenameFolders": false,
		"pathsDefaultStatic": false,
		"setPermissionsLinux": false,
		"chmodFolder": "755",
		"chownGroup": "",
		"skipFreeSpaceCheckWhenImporting": false,
		"minimumFreeSpaceWhenImporting": 100,
		"copyUsingHardlinks": true,
		"useScriptImport": false,
		"scriptImportPath": "",
		"importExtraFiles": false,
		"extraFileExtensions": "srt",
		"enableMediaInfo": true,
	})
}

/// A running mock Radarr. It is a [`Mock`], plus a way to change what it serves.
#[derive(Debug)]
pub struct MockRadarr {
	mock: Mock,
	state: Arc<Mutex<RadarrState>>,
}

impl MockRadarr {
	/// The state the mock serves, to read or change while it runs.
	pub fn state(&self) -> MutexGuard<'_, RadarrState> {
		lock(&self.state)
	}
}

impl Deref for MockRadarr {
	type Target = Mock;

	fn deref(&self) -> &Mock {
		&self.mock
	}
}

/// Starts a mock Radarr on a free loopback port.
pub async fn start(state: RadarrState) -> io::Result<MockRadarr> {
	start_on(SocketAddr::from(([127, 0, 0, 1], 0)), state).await
}

/// Starts a mock Radarr on `listen`.
pub async fn start_on(listen: SocketAddr, state: RadarrState) -> io::Result<MockRadarr> {
	let api_key = state.api_key.clone();
	let state = Arc::new(Mutex::new(state));
	let routes = settings_routes(Router::new())
		.route("/api/v3/system/status", get(system_status))
		.route("/api/v3/mediacover/{id}/{file}", get(poster))
		.route("/api/v3/movie", get(movies))
		.route(
			"/api/v3/movie/{id}",
			get(one_movie).put(set_record::<RadarrState>),
		)
		.route("/api/v3/moviefile", get(movie_files))
		.route("/api/v3/queue", get(queue))
		.route("/api/v3/queue/{id}", delete(remove_from_queue))
		.route("/api/v3/release", get(releases).post(grab))
		.route("/api/v3/wanted/missing", get(wanted_missing))
		.route("/api/v3/qualityprofile", get(quality_profiles))
		.route("/api/v3/rootfolder", get(root_folders))
		.route("/api/v3/tag", get(tags))
		.route("/api/v3/collection", get(collections))
		.route("/api/v3/command", get(commands).post(start_command_route))
		.route("/api/v3/command/{id}", get(one_command))
		.route(
			"/api/v3/config/mediamanagement",
			get(media_management_config),
		)
		.fallback(not_found)
		.with_state(Arc::clone(&state));
	let app = App {
		authorized: authorized(api_key),
		// Radarr answers a wrong key with the status alone
		refusal: || StatusCode::UNAUTHORIZED.into_response(),
		enum_keys: &[
			"status",
			"minimumAvailability",
			"trackedDownloadStatus",
			"trackedDownloadState",
			"protocol",
			"priority",
			"result",
			"trigger",
			"authentication",
			"source",
			"modifier",
			"downloadPropersAndRepacks",
			"fileDate",
			"rescanAfterRefresh",
		],
	};

	Ok(MockRadarr {
		mock: server::start(listen, routes, app).await?,
		state,
	})
}

type Shared = State<Arc<Mutex<RadarrState>>>;
type Params = Query<HashMap<String, String>>;

async fn system_status(State(state): Shared) -> Json<Value> {
	let state = lock(&state);

	Json(json!({
		"appName": "Radarr",
		"instanceName": "Radarr",
		"version": state.version,
		"buildTime": "2030-01-01T00:00:00Z",
		"isDebug": false,
		"isProduction": true,
		"isAdmin": false,
		"isUserInteractive": false,
		"startupPath": "/app/radarr/bin",
		"appData": "/config",
		"osName": "alpine",
		"osVersion": "3.20",
		"isNetCore": true,
		"isLinux": true,
		"isOsx": false,
		"isWindows": false,
		"isDocker": true,
		"isContainerized": true,
		"mode": "console",
		"branch": "master",
		"databaseType": "sqLite",
		"databaseVersion": "3.45.0",
		"authentication": "forms",
		"migrationVersion": 242,
		"urlBase": "",
		"runtimeVersion": "8.0.0",
		"runtimeName": "netcore",
		"startTime": "2030-01-01T00:00:00Z",
		"packageVersion": state.version,
		"packageAuthor": "Example",
		"packageUpdateMechanism": "docker",
	}))
}

async fn movies(State(state): Shared) -> Json<Value> {
	Json(Value::Array(lock(&state).movies.clone()))
}

async fn one_movie(State(state): Shared, Path(id): Path<i64>) -> Response {
	by_id(&lock(&state).movies, id)
}

async fn movie_files(State(state): Shared, Query(params): Params) -> Response {
	of_parent(&lock(&state).movie_files, &params, "movieId")
}

async fn queue(
	State(state): Shared,
	Query(params): Params,
	fault: Option<Extension<Fault>>,
) -> Json<Value> {
	let mut state = lock(&state);
	let unknown = params
		.get("includeUnknownMovieItems")
		.is_some_and(|value| value == "true");
	let records = state
		.queue
		.iter()
		.filter(|item| unknown || !item["movieId"].is_null())
		.cloned()
		.collect();
	let moved = moved(&mut state.moved, fault);

	page(records, &params, "timeleft", moved)
}

/// The movies without a file that are monitored, or with `monitored=false` those that are not.
/// As in the real app, whether a movie is out yet plays no part.
async fn wanted_missing(
	State(state): Shared,
	Query(params): Params,
	fault: Option<Extension<Fault>>,
) -> Json<Value> {
	let mut state = lock(&state);
	let monitored = params.get("monitored").is_none_or(|value| value == "true");
	let records = state
		.movies
		.iter()
		.filter(|movie| movie["hasFile"] == json!(false))
		.filter(|movie| (movie["monitored"] == json!(true)) == monitored)
		.cloned()
		.collect();
	let moved = moved(&mut state.moved, fault);

	page(records, &params, "movieMetadata.sortTitle", moved)
}

async fn quality_profiles(State(state): Shared) -> Json<Value> {
	Json(Value::Array(lock(&state).quality_profiles.clone()))
}

async fn root_folders(State(state): Shared) -> Json<Value> {
	Json(Value::Array(lock(&state).root_folders.clone()))
}

async fn tags(State(state): Shared) -> Json<Value> {
	Json(Value::Array(lock(&state).tags.clone()))
}

async fn collections(State(state): Shared) -> Json<Value> {
	Json(Value::Array(lock(&state).collections.clone()))
}

async fn commands(State(state): Shared) -> Json<Value> {
	Json(Value::Array(lock(&state).commands.clone()))
}

async fn one_command(State(state): Shared, Path(id): Path<i64>) -> Response {
	by_id(&lock(&state).commands, id)
}

async fn media_management_config(State(state): Shared) -> Json<Value> {
	Json(lock(&state).media_management.clone())
}

/// Starts a command, as the real app does on this route. octarr's tentacle never calls it: it is
/// here so that a write that should not have been sent has an effect a test can see.
async fn start_command_route(State(state): Shared, Json(body): Json<Value>) -> Response {
	start_command(&mut lock(&state).commands, &body)
}

async fn releases(State(state): Shared, Query(params): Params) -> Json<Value> {
	releases_for(&lock(&state).releases, &params)
}

async fn grab(State(state): Shared, Json(body): Json<Value>) -> Response {
	let mut state = lock(&state);
	let state = &mut *state;

	grab_release(&state.releases, &mut state.grabbed, &body)
}

async fn remove_from_queue(
	State(state): Shared,
	Path(id): Path<i64>,
	Query(params): Params,
) -> Response {
	let mut state = lock(&state);
	let state = &mut *state;

	remove_queue_row(&mut state.queue, &mut state.removed, id, &params)
}

impl Settings for RadarrState {
	fn indexers(&mut self) -> &mut Vec<Value> {
		&mut self.indexers
	}

	fn notifications(&mut self) -> &mut Vec<Value> {
		&mut self.notifications
	}

	fn config(&mut self, section: &str) -> Option<&mut Value> {
		match section {
			"mediamanagement" => Some(&mut self.media_management),
			"downloadclient" => Some(&mut self.download_client),
			"indexer" => Some(&mut self.indexer_config),
			_ => None,
		}
	}

	fn records(&mut self) -> &mut Vec<Value> {
		&mut self.movies
	}
}

async fn poster(State(state): Shared, Path((id, _file)): Path<(i64, String)>) -> Response {
	let known = lock(&state).movies.iter().any(|record| record["id"] == id);
	if known {
		crate::arr::poster()
	} else {
		not_found().await
	}
}
