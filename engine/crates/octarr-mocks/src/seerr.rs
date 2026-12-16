//! A mock Seerr: the read side of API v1 that octarr's tentacle uses.
//!
//! The records are JSON values in Seerr's own shape, so a test can bend one any way it likes:
//! `request["status"] = json!(99)`. The functions below build records that hold every field the
//! real app sends for them, with invented content.
//!
//! Like the real app, the mock refuses a query parameter its OpenAPI file does not list, and
//! fills in the defaults the file gives: an issue list without a `filter` is the open issues.
//! Unlike the real app, it asks for the key on every route: the real `/status` answers without
//! one.

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard};

use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::server::{self, App, Fault, Mock, lock};

/// The header Seerr reads its API key from.
const API_KEY_HEADER: &str = "x-api-key";

/// The JSON keys that hold Seerr's numbered enums.
const NUMBERED_ENUM_KEYS: [&str; 3] = ["status", "status4k", "issueType"];

/// The number the mock writes in place of a numbered enum value under [`Fault::UnknownEnum`].
/// Seerr writes its statuses as numbers, and no status has this one.
pub const UNKNOWN_ENUM_NUMBER: i64 = 99;

/// What the mock serves.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SeerrState {
	/// The API key a request must carry in `X-Api-Key`.
	pub api_key: String,
	/// The version `/status` reports.
	pub version: String,
	/// The Sonarr servers, as `SonarrSettings` values.
	pub sonarr_servers: Vec<Value>,
	/// The Radarr servers, as `RadarrSettings` values.
	pub radarr_servers: Vec<Value>,
	/// What Seerr tracks, as `Media` values with their seasons. `/movie/{id}` and `/tv/{id}`
	/// answer from here.
	pub media: Vec<Value>,
	/// The requests, as `MediaRequest` values, each with its media inside.
	pub requests: Vec<Value>,
	/// The issues, as `Issue` values, each with its media inside.
	pub issues: Vec<Value>,
	/// The TMDB ids TMDB does not give. The real app answers 500 for them, as it does for every
	/// id while it cannot reach TMDB.
	pub tmdb_gone: Vec<i64>,
	/// How far a paged list has been moved by [`Fault::ReorderPages`].
	#[serde(skip)]
	moved: usize,
}

impl SeerrState {
	/// An empty Seerr 3 that takes `api_key`.
	#[must_use]
	pub fn new(api_key: &str) -> Self {
		Self {
			api_key: api_key.to_owned(),
			version: "3.5.2".to_owned(),
			..Self::default()
		}
	}

	/// A small Seerr: two Sonarr servers, one of them for 4K, one Radarr server, three movies
	/// and a show in different states, five requests and two issues.
	#[must_use]
	pub fn example(api_key: &str) -> Self {
		let mut state = Self::new(api_key);
		let asker = user(2, "example-viewer");
		let admin = user(1, "example-admin");
		let mut sonarr_4k = sonarr_server(1, "Example Sonarr 4K");
		sonarr_4k["is4k"] = json!(true);
		sonarr_4k["activeProfileId"] = json!(5);
		sonarr_4k["activeProfileName"] = json!("Example Profile 4K");
		sonarr_4k["activeDirectory"] = json!("/media/shows-4k");

		let available = media(1, "movie", 1001, 5);
		let processing = media(2, "movie", 1002, 3);
		let mut show = media(3, "tv", 2001, 4);
		show["tvdbId"] = json!(300_001);
		show["seasons"] = json!([season(31, 1, 5), season(32, 2, 3)]);
		let deleted = media(4, "movie", 1003, 7);

		let mut done = request(1, &available, &asker, 5);
		done["modifiedBy"] = admin.clone();
		let waiting = request(2, &processing, &asker, 2);
		let mut seasons = request(3, &show, &asker, 2);
		seasons["seasons"] = json!([season_request(301, 1, 2), season_request(302, 2, 2)]);
		seasons["seasonCount"] = json!(2);
		let mut in_4k = request(4, &show, &admin, 1);
		in_4k["is4k"] = json!(true);
		in_4k["seasons"] = json!([season_request(401, 1, 1)]);
		in_4k["seasonCount"] = json!(1);
		let failed = request(5, &deleted, &asker, 4);

		let mut resolved = issue(2, &show, &asker, 3);
		resolved["status"] = json!(2);
		resolved["problemSeason"] = json!(1);
		resolved["problemEpisode"] = json!(2);
		resolved["modifiedBy"] = admin;

		state.sonarr_servers = vec![sonarr_server(0, "Example Sonarr"), sonarr_4k];
		state.radarr_servers = vec![radarr_server(0, "Example Radarr")];
		state.issues = vec![issue(1, &available, &asker, 1), resolved];
		state.requests = vec![done, waiting, seasons, in_4k, failed];
		state.media = vec![available, processing, show, deleted];

		state
	}
}

/// What the Sonarr and the Radarr settings have in common: `DVRSettings` in the source.
fn dvr_server(id: i64, name: &str, port: u16) -> Value {
	json!({
		"id": id,
		"name": name,
		"hostname": "arr.example",
		"port": port,
		"apiKey": "an-invented-server-key-0000000000",
		"useSsl": false,
		"baseUrl": "",
		"activeProfileId": 1,
		"activeProfileName": "Example Profile",
		"activeDirectory": "/media/library",
		"tags": [],
		"is4k": false,
		"isDefault": true,
		"externalUrl": "",
		"syncEnabled": true,
		"preventSearch": false,
		"tagRequests": false,
		"overrideRule": [],
	})
}

/// A default Sonarr server for the standard resolution, with season folders.
#[must_use]
pub fn sonarr_server(id: i64, name: &str) -> Value {
	let mut server = dvr_server(id, name, 8989);

	server["activeDirectory"] = json!("/media/shows");
	server["seriesType"] = json!("standard");
	server["animeSeriesType"] = json!("anime");
	server["activeAnimeProfileId"] = json!(2);
	server["activeAnimeProfileName"] = json!("Example Anime Profile");
	server["activeAnimeDirectory"] = json!("/media/anime");
	server["activeLanguageProfileId"] = Value::Null;
	server["activeAnimeLanguageProfileId"] = Value::Null;
	server["animeTags"] = json!([]);
	server["enableSeasonFolders"] = json!(true);
	server["monitorNewItems"] = json!("all");

	server
}

/// A default Radarr server for the standard resolution.
#[must_use]
pub fn radarr_server(id: i64, name: &str) -> Value {
	let mut server = dvr_server(id, name, 7878);

	server["activeDirectory"] = json!("/media/movies");
	server["minimumAvailability"] = json!("released");

	server
}

/// A user who signed in through Jellyfin.
#[must_use]
pub fn user(id: i64, name: &str) -> Value {
	json!({
		"permissions": if id == 1 { 2 } else { 32 },
		"id": id,
		"email": format!("{name}@mail.example"),
		"plexUsername": null,
		"jellyfinUsername": name,
		"username": null,
		"recoveryLinkExpirationDate": null,
		"userType": 3,
		"plexId": null,
		"jellyfinUserId": format!("{id:032x}"),
		"avatar": format!("/avatarproxy/{id:032x}"),
		"avatarETag": null,
		"avatarVersion": null,
		"movieQuotaLimit": null,
		"movieQuotaDays": null,
		"tvQuotaLimit": null,
		"tvQuotaDays": null,
		"createdAt": "2029-06-01T00:00:00.000Z",
		"updatedAt": "2029-06-01T00:00:00.000Z",
		"requestCount": 4,
		"displayName": name,
		"warnings": [],
	})
}

/// What Seerr tracks of a title: `media_type` is `movie` or `tv`, and `status` is a
/// `MediaStatus` number, such as 5 for available.
#[must_use]
pub fn media(id: i64, media_type: &str, tmdb_id: i64, status: i64) -> Value {
	json!({
		"downloadStatus": [],
		"downloadStatus4k": [],
		"id": id,
		"mediaType": media_type,
		"tmdbId": tmdb_id,
		"tvdbId": null,
		"imdbId": format!("tt{tmdb_id:07}"),
		"status": status,
		"status4k": 1,
		"createdAt": "2029-12-01T00:00:00.000Z",
		"updatedAt": "2029-12-02T00:00:00.000Z",
		"lastSeasonChange": "2029-12-01T00:00:00.000Z",
		"mediaAddedAt": if status == 5 { json!("2029-12-02T00:00:00.000Z") } else { Value::Null },
		"serviceId": 0,
		"serviceId4k": null,
		"externalServiceId": id + 100,
		"externalServiceId4k": null,
		"externalServiceSlug": format!("example-title-{tmdb_id}"),
		"externalServiceSlug4k": null,
		"ratingKey": null,
		"ratingKey4k": null,
		"jellyfinMediaId": if status == 5 { json!(format!("{id:032x}")) } else { Value::Null },
		"jellyfinMediaId4k": null,
		"seasons": [],
		"serviceUrl": format!("http://arr.example/title/example-title-{tmdb_id}"),
	})
}

/// One season of a show Seerr tracks, with a `MediaStatus` number.
#[must_use]
pub fn season(id: i64, season_number: i64, status: i64) -> Value {
	json!({
		"id": id,
		"seasonNumber": season_number,
		"status": status,
		"status4k": 1,
		"createdAt": "2029-12-01T00:00:00.000Z",
		"updatedAt": "2029-12-02T00:00:00.000Z",
	})
}

/// One season a request asks for, with a `MediaRequestStatus` number.
#[must_use]
pub fn season_request(id: i64, season_number: i64, status: i64) -> Value {
	json!({
		"id": id,
		"seasonNumber": season_number,
		"status": status,
		"createdAt": "2029-12-01T00:00:00.000Z",
		"updatedAt": "2029-12-01T00:00:00.000Z",
	})
}

/// A request by `requested_by` for `media`, with a `MediaRequestStatus` number. The later the
/// id, the later it was made.
#[must_use]
pub fn request(id: i64, media: &Value, requested_by: &Value, status: i64) -> Value {
	let made = format!("2029-12-01T00:{:02}:00.000Z", id.rem_euclid(60));

	json!({
		"id": id,
		"status": status,
		"createdAt": made,
		"updatedAt": made,
		"type": media["mediaType"],
		"is4k": false,
		"serverId": 0,
		"profileId": 1,
		"rootFolder": "/media/library",
		"languageProfileId": null,
		"tags": [],
		"isAutoRequest": false,
		"ignoreQuota": false,
		"media": media,
		"seasons": [],
		"modifiedBy": null,
		"requestedBy": requested_by,
		"seasonCount": 0,
		"profileName": "Example Profile",
		"canRemove": true,
	})
}

/// An open issue about `media`, with an `IssueType` number.
#[must_use]
pub fn issue(id: i64, media: &Value, created_by: &Value, issue_type: i64) -> Value {
	let made = format!("2029-12-03T00:{:02}:00.000Z", id.rem_euclid(60));

	json!({
		"id": id,
		"issueType": issue_type,
		"status": 1,
		"problemSeason": 0,
		"problemEpisode": 0,
		"createdAt": made,
		"updatedAt": made,
		"createdBy": created_by,
		"media": media,
		"modifiedBy": null,
		"comments": [{
			"id": id * 10,
			"message": "An invented remark about the picture.",
			"createdAt": made,
			"updatedAt": made,
		}],
	})
}

/// A running mock Seerr. It is a [`Mock`], plus a way to change what it serves.
#[derive(Debug)]
pub struct MockSeerr {
	mock: Mock,
	state: Arc<Mutex<SeerrState>>,
}

impl MockSeerr {
	/// The state the mock serves, to read or change while it runs.
	pub fn state(&self) -> MutexGuard<'_, SeerrState> {
		lock(&self.state)
	}
}

impl Deref for MockSeerr {
	type Target = Mock;

	fn deref(&self) -> &Mock {
		&self.mock
	}
}

/// Starts a mock Seerr on a free loopback port.
pub async fn start(state: SeerrState) -> io::Result<MockSeerr> {
	start_on(SocketAddr::from(([127, 0, 0, 1], 0)), state).await
}

/// Starts a mock Seerr on `listen`.
pub async fn start_on(listen: SocketAddr, state: SeerrState) -> io::Result<MockSeerr> {
	let api_key = state.api_key.clone();
	let state = Arc::new(Mutex::new(state));
	let routes = Router::new()
		.route("/api/v1/status", get(status))
		.route("/api/v1/settings/sonarr", get(sonarr_servers))
		.route("/api/v1/settings/radarr", get(radarr_servers))
		.route("/api/v1/settings/{kind}/{id}", put(set_server))
		.route("/api/v1/request", get(requests))
		.route("/api/v1/issue", get(issues))
		.route("/api/v1/movie/{id}", get(movie))
		.route("/api/v1/tv/{id}", get(tv))
		.fallback(not_found)
		.with_state(Arc::clone(&state));
	let app = App {
		authorized: Box::new(move |headers: &HeaderMap| {
			headers
				.get(API_KEY_HEADER)
				.is_some_and(|value| value.as_bytes() == api_key.as_bytes())
		}),
		// Seerr answers a request without a user, which is what a wrong key is, with 403
		refusal: || {
			(
				StatusCode::FORBIDDEN,
				Json(json!({
					"status": 403,
					"error": "You do not have permission to access this endpoint",
				})),
			)
				.into_response()
		},
		enum_keys: &[
			"mediaType",
			"type",
			"seriesType",
			"animeSeriesType",
			"monitorNewItems",
		],
	};

	Ok(MockSeerr {
		mock: server::start(listen, routes, app).await?,
		state,
	})
}

type Shared = State<Arc<Mutex<SeerrState>>>;
type Params = Query<HashMap<String, String>>;
type Injected = Option<Extension<Fault>>;

async fn not_found() -> Response {
	error(StatusCode::NOT_FOUND, "not found")
}

/// An error as Seerr's error handler writes it.
fn error(status: StatusCode, message: &str) -> Response {
	(status, Json(json!({ "message": message }))).into_response()
}

/// The refusal of a query parameter the OpenAPI file does not list for the route, which the
/// real app's request validator sends before the route runs.
fn unlisted(params: &HashMap<String, String>, listed: &[&str]) -> Option<Response> {
	let name = params
		.keys()
		.find(|name| !listed.contains(&name.as_str()))?;

	Some(error(
		StatusCode::BAD_REQUEST,
		&format!("Unknown query parameter '{name}'"),
	))
}

/// `value` as the answer, with every numbered enum replaced under [`Fault::UnknownEnum`]. The
/// shared server replaces the enums Seerr writes as text.
fn answer(mut value: Value, fault: &Injected) -> Response {
	if matches!(fault, Some(Extension(Fault::UnknownEnum))) {
		renumber(&mut value);
	}

	Json(value).into_response()
}

fn renumber(value: &mut Value) {
	match value {
		Value::Array(items) => items.iter_mut().for_each(renumber),
		Value::Object(fields) => {
			for (key, field) in fields.iter_mut() {
				if NUMBERED_ENUM_KEYS.contains(&key.as_str()) && field.is_number() {
					*field = json!(UNKNOWN_ENUM_NUMBER);
				} else {
					renumber(field);
				}
			}
		}
		_ => {}
	}
}

/// One page of `records`, in Seerr's paging envelope. Seerr reads the media of a listed record
/// without its seasons.
fn page(
	mut records: Vec<Value>,
	params: &HashMap<String, String>,
	default_take: usize,
	moved: usize,
) -> Value {
	let number = |name: &str, default: usize| {
		params
			.get(name)
			.and_then(|value| value.parse().ok())
			.unwrap_or(default)
	};
	let (take, skip) = (number("take", default_take).max(1), number("skip", 0));
	let total = records.len();

	if total > 0 {
		records.rotate_left(moved % total);
	}

	let results: Vec<Value> = records
		.into_iter()
		.skip(skip)
		.take(take)
		.map(|mut record| {
			if let Some(media) = record.get_mut("media").and_then(Value::as_object_mut) {
				media.remove("seasons");
			}

			record
		})
		.collect();

	json!({
		"pageInfo": {
			"pages": total.div_ceil(take),
			"pageSize": take,
			"results": total,
			"page": skip.div_ceil(take) + 1,
		},
		"results": results,
	})
}

/// How far to move a paged list for this request: one more record each time the fault applies.
fn moved(moved: &mut usize, fault: &Injected) -> usize {
	if matches!(fault, Some(Extension(Fault::ReorderPages))) {
		*moved += 1;
	}

	*moved
}

async fn status(State(state): Shared, Query(params): Params) -> Response {
	if let Some(refusal) = unlisted(&params, &["checkUpdateAvailable"]) {
		return refusal;
	}

	let check = match params.get("checkUpdateAvailable").map(String::as_str) {
		// The real app then follows its `versionCheck` setting, which is on unless a user
		// turned it off
		None | Some("true") => true,
		Some("false") => false,
		Some(_) => {
			return error(
				StatusCode::BAD_REQUEST,
				"request/query/checkUpdateAvailable must be boolean",
			);
		}
	};
	let mut status = json!({
		"version": lock(&state).version,
		"commitTag": "0000000000000000000000000000000000000000",
		"restartRequired": false,
	});

	// What the real app adds after it asked GitHub
	if check {
		status["updateAvailable"] = json!(false);
		status["commitsBehind"] = json!(0);
	}

	Json(status).into_response()
}

async fn sonarr_servers(State(state): Shared, fault: Injected) -> Response {
	answer(Value::Array(lock(&state).sonarr_servers.clone()), &fault)
}

async fn radarr_servers(State(state): Shared, fault: Injected) -> Response {
	answer(Value::Array(lock(&state).radarr_servers.clone()), &fault)
}

async fn requests(State(state): Shared, Query(params): Params, fault: Injected) -> Response {
	let listed = [
		"take",
		"skip",
		"filter",
		"sort",
		"sortDirection",
		"requestedBy",
		"mediaType",
	];

	if let Some(refusal) = unlisted(&params, &listed) {
		return refusal;
	}

	let mut state = lock(&state);
	let statuses: &[i64] = match params.get("filter").map(String::as_str) {
		Some("pending") => &[1],
		Some("approved" | "processing") => &[2],
		Some("unavailable") => &[1, 2],
		Some("failed") => &[4],
		Some("completed" | "available" | "deleted") => &[5],
		_ => &[1, 2, 3, 4, 5],
	};
	let media_type = params.get("mediaType").map_or("all", String::as_str);
	let mut records: Vec<Value> = state
		.requests
		.iter()
		.filter(|request| {
			request["status"]
				.as_i64()
				.is_none_or(|status| statuses.contains(&status))
		})
		.filter(|request| media_type == "all" || request["type"] == json!(media_type))
		// A request for a title on the blocklist is in no list
		.filter(|request| request["media"]["status"] != json!(6))
		.cloned()
		.collect();

	records.sort_by_key(|request| request["id"].as_i64());

	// The real app lists the newest first unless it is asked for `asc`
	if params.get("sortDirection").map(String::as_str) != Some("asc") {
		records.reverse();
	}

	let moved = moved(&mut state.moved, &fault);

	answer(page(records, &params, 10, moved), &fault)
}

async fn issues(State(state): Shared, Query(params): Params, fault: Injected) -> Response {
	if let Some(refusal) = unlisted(&params, &["take", "skip", "sort", "filter", "requestedBy"]) {
		return refusal;
	}

	let mut state = lock(&state);
	// The OpenAPI file's default, which the real app's validator fills in
	let statuses: &[i64] = match params.get("filter").map_or("open", String::as_str) {
		"open" => &[1],
		"resolved" => &[2],
		_ => &[1, 2],
	};
	let mut records: Vec<Value> = state
		.issues
		.iter()
		.filter(|issue| {
			issue["status"]
				.as_i64()
				.is_none_or(|status| statuses.contains(&status))
		})
		.cloned()
		.collect();

	// Newest first, and the real app takes no direction here
	records.sort_by_key(|issue| issue["id"].as_i64());
	records.reverse();

	let moved = moved(&mut state.moved, &fault);

	answer(page(records, &params, 10, moved), &fault)
}

async fn movie(State(state): Shared, Path(id): Path<i64>, fault: Injected) -> Response {
	details(&lock(&state), "movie", id, &fault)
}

async fn tv(State(state): Shared, Path(id): Path<i64>, fault: Injected) -> Response {
	details(&lock(&state), "tv", id, &fault)
}

/// The details of a title as TMDB would give them, with what Seerr tracks of it in `mediaInfo`.
/// The real app answers 500 when TMDB does not give the title.
fn details(state: &SeerrState, media_type: &str, tmdb_id: i64, fault: &Injected) -> Response {
	if state.tmdb_gone.contains(&tmdb_id) {
		let what = if media_type == "movie" {
			"movie"
		} else {
			"series"
		};

		return error(
			StatusCode::INTERNAL_SERVER_ERROR,
			&format!("Unable to retrieve {what}."),
		);
	}

	let title = format!("Example Title {tmdb_id}");
	let mut details = if media_type == "movie" {
		json!({
			"id": tmdb_id,
			"adult": false,
			"title": title,
			"originalTitle": title,
			"originalLanguage": "en",
			"overview": "An invented title for tests.",
			"releaseDate": "2029-01-01",
			"runtime": 100,
			"status": "Released",
			"genres": [],
			"onUserWatchlist": false,
		})
	} else {
		json!({
			"id": tmdb_id,
			"name": title,
			"originalName": title,
			"originalLanguage": "en",
			"overview": "An invented title for tests.",
			"firstAirDate": "2029-01-01",
			"numberOfSeasons": 2,
			"numberOfEpisodes": 4,
			"status": "Returning Series",
			"genres": [],
			"onUserWatchlist": false,
		})
	};
	let tracked = state
		.media
		.iter()
		.find(|media| media["mediaType"] == json!(media_type) && media["tmdbId"] == json!(tmdb_id));

	// The real app leaves `mediaInfo` out for a title it has no row for
	if let Some(media) = tracked {
		let of_media = |records: &[Value]| -> Vec<Value> {
			records
				.iter()
				.filter(|record| record["media"]["id"] == media["id"])
				.map(|record| {
					let mut record = record.clone();

					if let Some(fields) = record.as_object_mut() {
						fields.remove("media");
					}

					record
				})
				.collect()
		};
		let mut media = media.clone();

		media["requests"] = Value::Array(of_media(&state.requests));
		media["issues"] = Value::Array(of_media(&state.issues));
		details["mediaInfo"] = media;
	}

	answer(details, fault)
}

/// Replaces one server's settings, as Seerr's settings page does.
async fn set_server(
	State(state): Shared,
	Path((kind, id)): Path<(String, i64)>,
	Json(body): Json<Value>,
) -> Response {
	let mut state = lock(&state);
	let servers = match kind.as_str() {
		"sonarr" => &mut state.sonarr_servers,
		"radarr" => &mut state.radarr_servers,
		_ => return StatusCode::NOT_FOUND.into_response(),
	};
	if body["id"] != json!(id) {
		return StatusCode::BAD_REQUEST.into_response();
	}
	match servers.iter_mut().find(|server| server["id"] == json!(id)) {
		Some(server) => {
			*server = body.clone();
			Json(body).into_response()
		}
		None => StatusCode::NOT_FOUND.into_response(),
	}
}
