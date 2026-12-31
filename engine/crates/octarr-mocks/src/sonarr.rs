//! A mock Sonarr: the read side of API v3 that octarr's tentacle uses, and the writes it makes,
//! which change the state as the real app would.
//!
//! The records are JSON values in Sonarr's own shape, so a test can bend one any way it likes:
//! `series["status"] = json!("deleted")`. The functions below build records that hold every
//! field the real app sends for them, with invented content.
//!
//! A `ManualImport` command imports at once: each file becomes an episode file of its series at
//! the path it names, its episodes have a file, and the command answers as completed. The
//! source is never moved or deleted, and every file the mock got is kept in
//! [`SonarrState::imported`]. A `DELETE` of a series with `deleteFiles=false` takes the series
//! and its episodes away and keeps the records of its files in
//! [`SonarrState::left_on_disk`]; with `deleteFiles=true` the mock answers 400, so a test sees
//! such a request in the log and nothing gone.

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
	Settings, authorized, bad_request, by_id, grab_release, moved, not_found, of_parent, page,
	releases_for, remove_queue_row, settings_routes, start_command,
};
pub use crate::arr::{command, download_client_config, indexer, indexer_config, release};
use crate::server::{self, App, Fault, Mock, lock};

/// What the mock serves.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SonarrState {
	/// The API key a request must carry in `X-Api-Key`.
	pub api_key: String,
	/// The version `system/status` reports.
	pub version: String,
	/// The series, as `SeriesResource` values.
	pub series: Vec<Value>,
	/// The episodes of every series, as `EpisodeResource` values.
	pub episodes: Vec<Value>,
	/// The episode files of every series, as `EpisodeFileResource` values.
	pub episode_files: Vec<Value>,
	/// Episodes only `wanted/missing` lists, after the ones it finds among `episodes`: what a
	/// library that changed between two reads shows.
	pub wanted_only: Vec<Value>,
	/// The queue, as `QueueResource` values.
	pub queue: Vec<Value>,
	/// The quality profiles, as `QualityProfileResource` values.
	pub quality_profiles: Vec<Value>,
	/// The root folders, as `RootFolderResource` values.
	pub root_folders: Vec<Value>,
	/// The tags, as `TagResource` values.
	pub tags: Vec<Value>,
	/// The commands, as `CommandResource` values.
	pub commands: Vec<Value>,
	/// The files `manualimport` offers, as `ManualImportResource` values, each with its
	/// `downloadId`.
	pub manual_import: Vec<Value>,
	/// What `parse` makes of a name, as `ParseResource` values by the name asked about. A name
	/// it does not hold parses to nothing.
	#[serde(default)]
	pub parsed: HashMap<String, Value>,
	/// How Sonarr handles files, as a `MediaManagementConfigResource` value.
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
	/// The release profiles, as `ReleaseProfileResource` values.
	pub release_profiles: Vec<Value>,
	/// Every file a `ManualImport` command named, as the command sent it, with the command's
	/// `importMode` added to each.
	pub imported: Vec<Value>,
	/// The episode files of the series a `DELETE` took away with `deleteFiles=false`: Sonarr
	/// forgot them, and they are still on disk.
	pub left_on_disk: Vec<Value>,
	/// How far a paged list has been moved by [`Fault::ReorderPages`].
	#[serde(skip)]
	moved: usize,
}

impl SonarrState {
	/// An empty Sonarr 4 that takes `api_key`.
	#[must_use]
	pub fn new(api_key: &str) -> Self {
		Self {
			api_key: api_key.to_owned(),
			version: "4.0.15.2941".to_owned(),
			media_management: media_management(),
			download_client: download_client_config(),
			indexer_config: indexer_config(),
			..Self::default()
		}
	}

	/// A small library: two series, one with a missing episode, a queue with one item of each
	/// kind a state tracker has to tell apart, a quality profile and two commands.
	#[must_use]
	pub fn example(api_key: &str) -> Self {
		let mut state = Self::new(api_key);
		let mut blocked = queue_item(3, Some(2), Some(202), "Another Example Show S01E02");
		blocked["status"] = json!("completed");
		blocked["trackedDownloadStatus"] = json!("warning");
		blocked["trackedDownloadState"] = json!("importBlocked");
		blocked["statusMessages"] = json!([{
			"title": "Another Example Show S01E02",
			"messages": ["No files found are eligible for import"],
		}]);
		// A release title is whatever an indexer named it, markup included, so a page that shows
		// one has to escape it
		let mut failed = queue_item(4, None, None, "Unknown <i>Example</i> Release & Co");
		failed["status"] = json!("failed");
		failed["trackedDownloadStatus"] = json!("error");
		failed["trackedDownloadState"] = json!("failedPending");
		failed["errorMessage"] = json!("The download is missing files");

		state.series = vec![series(1, "Example Show"), series(2, "Another Example Show")];
		state.episodes = vec![
			episode(101, 1, 1, 1, Some(501)),
			episode(102, 1, 1, 2, None),
			episode(201, 2, 1, 1, Some(502)),
			episode(202, 2, 1, 2, None),
		];
		state.episode_files = vec![episode_file(501, 1, 1), episode_file(502, 2, 1)];
		state.queue = vec![
			queue_item(1, Some(1), Some(102), "Example Show S01E02"),
			queue_item(
				2,
				Some(2),
				Some(202),
				"Another Example Show S01E02 Second Copy",
			),
			blocked,
			failed,
		];
		state.indexers = vec![
			indexer(1, "Example Indexer"),
			indexer(2, "Example Indexer Two"),
		];
		state.quality_profiles = vec![quality_profile(1, "Example Profile")];
		state.commands = vec![
			command(1, "RefreshSeries", "completed"),
			command(2, "RssSync", "started"),
		];

		state
	}

	/// The example, and one more show whose second episode aired long ago, is monitored, has no
	/// file and is in no queue: overdue for a search, so the first pass opens an incident for it.
	#[must_use]
	pub fn overdue(api_key: &str) -> Self {
		let mut state = Self::example(api_key);
		state.series.push(series(3, "Overdue Example Show"));
		state.episodes.extend([
			episode(301, 3, 1, 1, Some(503)),
			episode(302, 3, 1, 2, None),
		]);
		state.episode_files.push(episode_file(503, 3, 1));
		state
	}
}

/// A continuing, monitored series with one season.
#[must_use]
pub fn series(id: i64, title: &str) -> Value {
	json!({
		"id": id,
		"title": title,
		"alternateTitles": [],
		"sortTitle": title.to_lowercase(),
		"status": "continuing",
		"ended": false,
		"overview": "An invented series for tests.",
		"network": "Example Network",
		"airTime": "21:00",
		"images": [],
		"originalLanguage": { "id": 1, "name": "English" },
		"seasons": [
			{ "seasonNumber": 0, "monitored": false },
			{
				"seasonNumber": 1,
				"monitored": true,
				"statistics": {
					"episodeFileCount": 1,
					"episodeCount": 2,
					"totalEpisodeCount": 2,
					"sizeOnDisk": 1_500_000_000_i64,
					"releaseGroups": [],
					"percentOfEpisodes": 50.0,
				},
			},
		],
		"year": 2020,
		"path": format!("/example/tv/{title}"),
		"qualityProfileId": 1,
		"seasonFolder": true,
		"monitored": true,
		"monitorNewItems": "all",
		"useSceneNumbering": false,
		"runtime": 45,
		"tvdbId": 900_000 + id,
		"tvRageId": 0,
		"tvMazeId": 0,
		"tmdbId": 0,
		"firstAired": "2020-01-05T00:00:00Z",
		"lastAired": "2020-01-12T00:00:00Z",
		"seriesType": "standard",
		"cleanTitle": title.to_lowercase().replace(' ', ""),
		"imdbId": format!("tt{:07}", 9_000_000 + id),
		"titleSlug": title.to_lowercase().replace(' ', "-"),
		"rootFolderPath": "/example/tv/",
		"genres": ["Drama"],
		"tags": [],
		"added": "2021-03-04T05:06:07Z",
		"ratings": { "votes": 0, "value": 0.0 },
		"statistics": {
			"seasonCount": 1,
			"episodeFileCount": 1,
			"episodeCount": 2,
			"totalEpisodeCount": 2,
			"sizeOnDisk": 1_500_000_000_i64,
			"releaseGroups": [],
			"percentOfEpisodes": 50.0,
		},
		"languageProfileId": 1,
	})
}

/// A monitored episode that has aired. With a file id it has its file, without one it is missing.
#[must_use]
pub fn episode(id: i64, series_id: i64, season: i64, number: i64, file: Option<i64>) -> Value {
	json!({
		"id": id,
		"seriesId": series_id,
		"tvdbId": 8_000_000 + id,
		"episodeFileId": file.unwrap_or(0),
		"seasonNumber": season,
		"episodeNumber": number,
		"title": format!("Example Episode {number}"),
		"airDate": format!("2020-01-{:02}", 5 + (number - 1) * 7),
		"airDateUtc": format!("2020-01-{:02}T02:00:00Z", 6 + (number - 1) * 7),
		"lastSearchTime": "2024-05-06T07:08:09Z",
		"runtime": 45,
		"overview": "An invented episode for tests.",
		"hasFile": file.is_some(),
		"monitored": true,
		"absoluteEpisodeNumber": number,
		"unverifiedSceneNumbering": false,
		"images": [],
	})
}

/// An episode file with its media info.
#[must_use]
pub fn episode_file(id: i64, series_id: i64, season: i64) -> Value {
	json!({
		"id": id,
		"seriesId": series_id,
		"seasonNumber": season,
		"relativePath": format!("Season {season:02}/Example Episode.mkv"),
		"path": format!("/example/tv/Example/Season {season:02}/Example Episode.mkv"),
		"size": 1_500_000_000_i64,
		"dateAdded": "2021-03-05T06:07:08Z",
		"sceneName": "Example.Episode",
		"releaseGroup": "EXAMPLE",
		"languages": [{ "id": 1, "name": "English" }],
		"quality": {
			"quality": { "id": 3, "name": "WEBDL-1080p", "source": "web", "resolution": 1080 },
			"revision": { "version": 1, "real": 0, "isRepack": false },
		},
		"customFormats": [],
		"customFormatScore": 0,
		"indexerFlags": 0,
		"releaseType": "singleEpisode",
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
			"runTime": "45:00",
			"scanType": "Progressive",
			"subtitles": "eng",
		},
		"qualityCutoffNotMet": false,
	})
}

/// A queue item that is downloading without trouble. With no series it is an item Sonarr could
/// not match, which the queue lists only when asked to.
#[must_use]
pub fn queue_item(id: i64, series_id: Option<i64>, episode_id: Option<i64>, title: &str) -> Value {
	json!({
		"id": id,
		"seriesId": series_id,
		"episodeId": episode_id,
		"seasonNumber": series_id.map(|_| 1),
		"languages": [{ "id": 1, "name": "English" }],
		"quality": {
			"quality": { "id": 3, "name": "WEBDL-1080p", "source": "web", "resolution": 1080 },
			"revision": { "version": 1, "real": 0, "isRepack": false },
		},
		"customFormats": [],
		"customFormatScore": 0,
		"size": 1_500_000_000.0,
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
		"episodeHasFile": false,
		"sizeleft": 750_000_000.0,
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
				"quality": { "id": 1, "name": "SDTV", "source": "television", "resolution": 480 },
				"items": [],
				"allowed": false,
			},
			{
				"quality": { "id": 3, "name": "WEBDL-1080p", "source": "web", "resolution": 1080 },
				"items": [],
				"allowed": true,
			},
		],
		"minFormatScore": 0,
		"cutoffFormatScore": 0,
		"minUpgradeFormatScore": 1,
		"formatItems": [],
	})
}

/// The media management settings of a fresh install, plus a recycle bin.
#[must_use]
pub fn media_management() -> Value {
	json!({
		"id": 1,
		"autoUnmonitorPreviouslyDownloadedEpisodes": false,
		"recycleBin": "/example/recycle",
		"recycleBinCleanupDays": 7,
		"downloadPropersAndRepacks": "preferAndUpgrade",
		"createEmptySeriesFolders": false,
		"deleteEmptyFolders": false,
		"fileDate": "none",
		"rescanAfterRefresh": "always",
		"setPermissionsLinux": false,
		"chmodFolder": "755",
		"chownGroup": "",
		"episodeTitleRequired": "always",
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

/// A running mock Sonarr. It is a [`Mock`], plus a way to change what it serves.
#[derive(Debug)]
pub struct MockSonarr {
	mock: Mock,
	state: Arc<Mutex<SonarrState>>,
}

impl MockSonarr {
	/// The state the mock serves, to read or change while it runs.
	pub fn state(&self) -> MutexGuard<'_, SonarrState> {
		lock(&self.state)
	}
}

impl Deref for MockSonarr {
	type Target = Mock;

	fn deref(&self) -> &Mock {
		&self.mock
	}
}

/// Starts a mock Sonarr on a free loopback port.
pub async fn start(state: SonarrState) -> io::Result<MockSonarr> {
	start_on(SocketAddr::from(([127, 0, 0, 1], 0)), state).await
}

/// Starts a mock Sonarr on `listen`.
pub async fn start_on(listen: SocketAddr, state: SonarrState) -> io::Result<MockSonarr> {
	let api_key = state.api_key.clone();
	let state = Arc::new(Mutex::new(state));
	let routes = settings_routes(Router::new())
		.route("/api/v3/system/status", get(system_status))
		.route("/api/v3/mediacover/{id}/{file}", get(poster))
		.route("/api/v3/series", get(all_series))
		.route(
			"/api/v3/series/{id}",
			get(one_series).put(update_series).delete(remove_series),
		)
		.route("/api/v3/episode", get(episodes))
		.route("/api/v3/episodefile", get(episode_files))
		.route("/api/v3/queue", get(queue))
		.route("/api/v3/queue/{id}", delete(remove_from_queue))
		.route("/api/v3/release", get(releases).post(grab))
		.route("/api/v3/manualimport", get(manual_import))
		.route("/api/v3/parse", get(parse))
		.route("/api/v3/wanted/missing", get(wanted_missing))
		.route("/api/v3/qualityprofile", get(quality_profiles))
		.route("/api/v3/rootfolder", get(root_folders))
		.route("/api/v3/tag", get(tags))
		.route("/api/v3/command", get(commands).post(start_command_route))
		.route("/api/v3/command/{id}", get(one_command))
		.route(
			"/api/v3/config/mediamanagement",
			get(media_management_config),
		)
		.route("/api/v3/releaseprofile", get(release_profiles))
		.fallback(not_found)
		.with_state(Arc::clone(&state));
	let app = App {
		authorized: authorized(api_key),
		refusal: || {
			(
				StatusCode::UNAUTHORIZED,
				Json(json!({ "error": "Unauthorized" })),
			)
				.into_response()
		},
		enum_keys: &[
			"status",
			"seriesType",
			"trackedDownloadStatus",
			"trackedDownloadState",
			"protocol",
			"priority",
			"result",
			"trigger",
			"authentication",
			"downloadPropersAndRepacks",
			"fileDate",
			"rescanAfterRefresh",
			"episodeTitleRequired",
		],
	};

	Ok(MockSonarr {
		mock: server::start(listen, routes, app).await?,
		state,
	})
}

type Shared = State<Arc<Mutex<SonarrState>>>;
type Params = Query<HashMap<String, String>>;

async fn system_status(State(state): Shared) -> Json<Value> {
	let state = lock(&state);

	Json(json!({
		"appName": "Sonarr",
		"instanceName": "Sonarr",
		"version": state.version,
		"buildTime": "2030-01-01T00:00:00Z",
		"isDebug": false,
		"isProduction": true,
		"isAdmin": false,
		"isUserInteractive": false,
		"startupPath": "/app/sonarr/bin",
		"appData": "/config",
		"osName": "alpine",
		"osVersion": "3.20",
		"isNetCore": true,
		"isLinux": true,
		"isOsx": false,
		"isWindows": false,
		"isDocker": true,
		"mode": "console",
		"branch": "main",
		"authentication": "forms",
		"sqliteVersion": "3.45.0",
		"migrationVersion": 214,
		"urlBase": "",
		"runtimeVersion": "8.0.0",
		"runtimeName": ".NET",
		"startTime": "2030-01-01T00:00:00Z",
		"packageVersion": state.version,
		"packageAuthor": "Example",
		"packageUpdateMechanism": "docker",
		"databaseVersion": "3.45.0",
		"databaseType": "sqLite",
	}))
}

async fn all_series(State(state): Shared) -> Json<Value> {
	Json(Value::Array(lock(&state).series.clone()))
}

async fn one_series(State(state): Shared, Path(id): Path<i64>) -> Response {
	by_id(&lock(&state).series, id)
}

async fn episodes(State(state): Shared, Query(params): Params) -> Response {
	of_parent(&lock(&state).episodes, &params, "seriesId")
}

async fn episode_files(State(state): Shared, Query(params): Params) -> Response {
	of_parent(&lock(&state).episode_files, &params, "seriesId")
}

async fn queue(
	State(state): Shared,
	Query(params): Params,
	fault: Option<Extension<Fault>>,
) -> Json<Value> {
	let mut state = lock(&state);
	let unknown = params
		.get("includeUnknownSeriesItems")
		.is_some_and(|value| value == "true");
	let records = state
		.queue
		.iter()
		.filter(|item| unknown || !item["seriesId"].is_null())
		.cloned()
		.collect();
	let moved = moved(&mut state.moved, fault);

	page(records, &params, "timeleft", moved)
}

/// The files of one download, as the real app offers them for manual import.
async fn manual_import(State(state): Shared, Query(params): Params) -> Json<Value> {
	let wanted = params.get("downloadId").map(|id| id.to_lowercase());
	let files = lock(&state)
		.manual_import
		.iter()
		.filter(|file| {
			wanted.as_deref().is_none_or(|wanted| {
				file["downloadId"]
					.as_str()
					.is_some_and(|id| id.to_lowercase() == wanted)
			})
		})
		.cloned()
		.collect();

	Json(Value::Array(files))
}

/// What the parser makes of the name in `title`.
async fn parse(State(state): Shared, Query(params): Params) -> Json<Value> {
	let title = params.get("title").cloned().unwrap_or_default();
	let parsed = lock(&state)
		.parsed
		.get(&title)
		.cloned()
		.unwrap_or_else(|| json!({ "title": title, "episodes": [] }));

	Json(parsed)
}

async fn wanted_missing(
	State(state): Shared,
	Query(params): Params,
	fault: Option<Extension<Fault>>,
) -> Json<Value> {
	let mut state = lock(&state);
	let monitored = params.get("monitored").is_none_or(|value| value == "true");
	let series_monitored = |episode: &Value| {
		state
			.series
			.iter()
			.find(|series| series["id"] == episode["seriesId"])
			.is_some_and(|series| series["monitored"] == json!(true))
	};
	let records = state
		.episodes
		.iter()
		.filter(|episode| episode["hasFile"] == json!(false))
		.filter(|episode| {
			(episode["monitored"] == json!(true) && series_monitored(episode)) == monitored
		})
		.chain(state.wanted_only.iter().filter(|_| monitored))
		.cloned()
		.collect();
	let moved = moved(&mut state.moved, fault);

	page(records, &params, "episodes.airDateUtc", moved)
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

async fn commands(State(state): Shared) -> Json<Value> {
	Json(Value::Array(lock(&state).commands.clone()))
}

async fn one_command(State(state): Shared, Path(id): Path<i64>) -> Response {
	by_id(&lock(&state).commands, id)
}

async fn media_management_config(State(state): Shared) -> Json<Value> {
	Json(lock(&state).media_management.clone())
}

/// Starts a command, as the real app does on this route. A `ManualImport` runs at once; any
/// other command is only queued, so that a write that should not have been sent has an effect a
/// test can see.
async fn start_command_route(State(state): Shared, Json(body): Json<Value>) -> Response {
	let mut state = lock(&state);

	if body["name"] != json!("ManualImport") {
		return start_command(&mut state.commands, &body);
	}

	let Some(files) = body["files"].as_array() else {
		return bad_request("Files must not be empty");
	};

	for file in files {
		let mut kept = file.clone();

		kept["importMode"] = body["importMode"].clone();
		state.imported.push(kept);
		state.import(file);
	}

	let id = state
		.commands
		.iter()
		.filter_map(|command| command["id"].as_i64())
		.max()
		.unwrap_or(0)
		+ 1;
	let mut done = command(id, "ManualImport", "completed");

	done["result"] = json!("successful");
	done["trigger"] = json!("manual");
	done["body"] = body;
	state.commands.push(done.clone());

	(StatusCode::CREATED, Json(done)).into_response()
}

impl SonarrState {
	/// One file of a manual import: an episode file at its path, under its series, for each of
	/// its episodes that belongs to that series. A file whose series Sonarr does not have, or
	/// that names none of its episodes, imports nothing.
	fn import(&mut self, file: &Value) {
		let series_id = &file["seriesId"];
		let Some(series) = self.series.iter().find(|series| series["id"] == *series_id) else {
			return;
		};
		let path = file["path"].as_str().unwrap_or_default();
		let folder = series["path"].as_str().unwrap_or_default();
		let relative = path
			.strip_prefix(folder)
			.and_then(|rest| rest.strip_prefix('/'))
			.unwrap_or_else(|| path.rsplit('/').next().unwrap_or(path))
			.to_owned();
		let wanted: &[Value] = file["episodeIds"].as_array().map_or(&[], Vec::as_slice);
		let episodes: Vec<&mut Value> = self
			.episodes
			.iter_mut()
			.filter(|episode| episode["seriesId"] == *series_id && wanted.contains(&episode["id"]))
			.collect();

		let Some(season) = episodes
			.first()
			.map(|episode| episode["seasonNumber"].clone())
		else {
			return;
		};
		let id = self
			.episode_files
			.iter()
			.chain(&self.left_on_disk)
			.filter_map(|record| record["id"].as_i64())
			.max()
			.unwrap_or(0)
			+ 1;

		for episode in episodes {
			episode["hasFile"] = json!(true);
			episode["episodeFileId"] = json!(id);
		}

		let mut record = episode_file(id, series_id.as_i64().unwrap_or(0), 0);

		record["seasonNumber"] = season;
		record["path"] = json!(path);
		record["relativePath"] = json!(relative);

		for field in ["quality", "languages", "releaseGroup"] {
			if !file[field].is_null() {
				record[field] = file[field].clone();
			}
		}

		self.episode_files.push(record);
	}
}

/// `DELETE /api/v3/series/{id}`. Sonarr reads a missing `deleteFiles` as `false`.
async fn remove_series(
	State(state): Shared,
	Path(id): Path<i64>,
	Query(params): Params,
) -> Response {
	if params
		.get("deleteFiles")
		.is_some_and(|value| value.eq_ignore_ascii_case("true"))
	{
		return bad_request("The mock never deletes files: a request that would was sent");
	}

	let mut state = lock(&state);
	let state = &mut *state;
	let Some(at) = state
		.series
		.iter()
		.position(|series| series["id"] == json!(id))
	else {
		// The same answer as the read of a series it does not have
		return by_id(&[], id);
	};

	state.series.remove(at);
	state
		.episodes
		.retain(|episode| episode["seriesId"] != json!(id));

	let (left, kept) = std::mem::take(&mut state.episode_files)
		.into_iter()
		.partition::<Vec<_>, _>(|file| file["seriesId"] == json!(id));

	state.episode_files = kept;
	state.left_on_disk.extend(left);

	Json(json!({})).into_response()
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

/// Replaces a series whole, as the app does, and monitors or unmonitors the episodes of each
/// season whose monitoring changed.
async fn update_series(
	State(state): Shared,
	Path(id): Path<i64>,
	Json(body): Json<Value>,
) -> Response {
	let mut state = lock(&state);
	let Some(index) = state
		.series
		.iter()
		.position(|series| series["id"] == json!(id))
	else {
		return crate::arr::bad_request("NotFound");
	};
	let before = state.series.get(index).cloned().unwrap_or_default();
	let monitored = |series: &Value, season: &Value| {
		series["seasons"]
			.as_array()
			.and_then(|seasons| {
				seasons
					.iter()
					.find(|entry| entry["seasonNumber"] == *season)
			})
			.map(|entry| entry["monitored"] == json!(true))
	};

	for season in body["seasons"].as_array().cloned().unwrap_or_default() {
		let number = season["seasonNumber"].clone();
		let now = monitored(&body, &number);

		if now.is_some() && now != monitored(&before, &number) {
			for episode in &mut state.episodes {
				if episode["seriesId"] == json!(id) && episode["seasonNumber"] == number {
					episode["monitored"] = json!(now);
				}
			}
		}
	}

	if let Some(series) = state.series.get_mut(index) {
		*series = body.clone();
	}

	(StatusCode::ACCEPTED, Json(body)).into_response()
}

impl Settings for SonarrState {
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
		&mut self.series
	}
}

async fn release_profiles(State(state): Shared) -> Json<Value> {
	Json(Value::Array(lock(&state).release_profiles.clone()))
}

impl SonarrState {
	/// Removes the indexer `id`, as someone deleting it in Sonarr's settings does. Whether there
	/// was one.
	pub fn remove_indexer(&mut self, id: i64) -> bool {
		let before = self.indexers.len();
		self.indexers.retain(|indexer| indexer["id"] != json!(id));

		self.indexers.len() != before
	}
}

async fn poster(State(state): Shared, Path((id, _file)): Path<(i64, String)>) -> Response {
	let known = lock(&state).series.iter().any(|record| record["id"] == id);
	if known {
		crate::arr::poster()
	} else {
		not_found().await
	}
}
