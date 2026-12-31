//! What the mocks of Sonarr, Radarr and Prowlarr share: the credential check, the paging
//! envelope and the answers the three apps give in one shape.

use std::collections::HashMap;

use axum::Json;
use axum::extract::Extension;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::server::Fault;

/// The header the apps read their API key from.
const API_KEY_HEADER: &str = "x-api-key";

/// The check that a request carries `api_key` in `X-Api-Key`.
pub(crate) fn authorized(api_key: String) -> Box<dyn Fn(&HeaderMap) -> bool + Send + Sync> {
	Box::new(move |headers| {
		headers
			.get(API_KEY_HEADER)
			.is_some_and(|value| value.as_bytes() == api_key.as_bytes())
	})
}

pub(crate) async fn not_found() -> Response {
	(
		StatusCode::NOT_FOUND,
		Json(json!({ "message": "NotFound" })),
	)
		.into_response()
}

pub(crate) fn bad_request(message: &str) -> Response {
	(StatusCode::BAD_REQUEST, Json(json!({ "message": message }))).into_response()
}

/// The record of `records` with this `id`, or the app's 404.
pub(crate) fn by_id(records: &[Value], id: i64) -> Response {
	records
		.iter()
		.find(|record| record["id"] == json!(id))
		.map_or_else(
			|| {
				(
					StatusCode::NOT_FOUND,
					Json(json!({ "message": "NotFound" })),
				)
					.into_response()
			},
			|record| Json(record.clone()).into_response(),
		)
}

/// The records of `all` that belong to the parent named by the query parameter `key`, which is
/// also the field that holds the parent's id: `seriesId`, `movieId`.
pub(crate) fn of_parent(all: &[Value], params: &HashMap<String, String>, key: &str) -> Response {
	let Some(parent) = params.get(key).and_then(|id| id.parse::<i64>().ok()) else {
		return bad_request(&format!("{key} must be provided"));
	};
	let records: Vec<Value> = all
		.iter()
		.filter(|record| record[key] == json!(parent))
		.cloned()
		.collect();

	Json(records).into_response()
}

/// One page of `records`, in the apps' paging envelope.
pub(crate) fn page(
	mut records: Vec<Value>,
	params: &HashMap<String, String>,
	default_sort: &str,
	moved: usize,
) -> Json<Value> {
	let number = |name: &str, default: usize| {
		params
			.get(name)
			.and_then(|value| value.parse().ok())
			.filter(|n| *n > 0)
			.unwrap_or(default)
	};
	let (page, page_size) = (number("page", 1), number("pageSize", 10));
	let total = records.len();

	if total > 0 {
		records.rotate_left(moved % total);
	}

	let records: Vec<Value> = records
		.into_iter()
		.skip((page - 1) * page_size)
		.take(page_size)
		.collect();

	Json(json!({
		"page": page,
		"pageSize": page_size,
		"sortKey": params.get("sortKey").map_or(default_sort, String::as_str),
		"sortDirection": params.get("sortDirection").map_or("ascending", String::as_str),
		"totalRecords": total,
		"records": records,
	}))
}

/// How far to move a paged list for this request: one more record each time the fault applies.
/// `moved` is the count the mock's state keeps.
pub(crate) fn moved(moved: &mut usize, fault: Option<Extension<Fault>>) -> usize {
	if matches!(fault, Some(Extension(Fault::ReorderPages))) {
		*moved += 1;
	}

	*moved
}

/// A command in `status`. Sonarr and Radarr write commands in one shape.
#[must_use]
pub fn command(id: i64, name: &str, status: &str) -> Value {
	json!({
		"id": id,
		"name": name,
		"commandName": name,
		"message": "",
		"body": { "name": name, "trigger": "scheduled", "sendUpdatesToClient": false },
		"priority": "normal",
		"status": status,
		"result": "unknown",
		"queued": "2030-01-01T00:00:00Z",
		"started": "2030-01-01T00:00:01Z",
		"ended": if status == "completed" { json!("2030-01-01T00:00:05Z") } else { Value::Null },
		"duration": if status == "completed" { json!("00:00:04.0000000") } else { Value::Null },
		"trigger": "scheduled",
		"stateChangeTime": "2030-01-01T00:00:01Z",
		"sendUpdatesToClient": false,
		"updateScheduledTask": true,
	})
}

/// The command a `POST` to the command route starts, added to `commands` as queued and nothing
/// more. A command a mock runs, such as Sonarr's `ManualImport`, is handled by that mock; any
/// other is here so that a write that should not have been sent has an effect a test can see.
pub(crate) fn start_command(commands: &mut Vec<Value>, body: &Value) -> Response {
	let id = i64::try_from(commands.len())
		.unwrap_or(i64::MAX)
		.saturating_add(1);
	let name = body["name"].as_str().unwrap_or("Unknown");
	let started = command(id, name, "queued");

	commands.push(started.clone());

	(StatusCode::CREATED, Json(started)).into_response()
}

/// A release an interactive search finds, in the shape both apps write it. `episodes` are its
/// episode numbers in `season`; a release of a movie has none.
#[must_use]
pub fn release(
	guid: &str,
	indexer_id: i64,
	title: &str,
	season: Option<i64>,
	episodes: &[i64],
) -> Value {
	json!({
		"guid": guid,
		"indexerId": indexer_id,
		"indexer": "Example Indexer",
		"title": title,
		"size": 1_500_000_000_i64,
		"approved": true,
		"rejected": false,
		"rejections": [],
		"downloadAllowed": true,
		"fullSeason": season.is_some() && episodes.is_empty(),
		"seasonNumber": season,
		"episodeNumbers": episodes,
		"quality": { "quality": { "id": 7, "name": "WEBDL-1080p", "resolution": 1080 } },
		"customFormatScore": 0,
		"seeders": 25,
		"protocol": "torrent",
	})
}

/// The releases of `releases` a search with `params` finds: those whose fields match every
/// parameter the mock reads.
pub(crate) fn releases_for(releases: &[Value], params: &HashMap<String, String>) -> Json<Value> {
	let matches = |release: &&Value| {
		["episodeId", "seriesId", "seasonNumber", "movieId"]
			.iter()
			.all(
				|key| match params.get(*key).and_then(|value| value.parse::<i64>().ok()) {
					Some(wanted) => release.get(*key).is_none_or(|have| *have == json!(wanted)),
					None => true,
				},
			)
	};

	Json(Value::Array(
		releases.iter().filter(matches).cloned().collect(),
	))
}

/// A grab of the release `body` names: the release must be one a search found, and the grab is
/// kept, as the app keeps what it handed to a client.
pub(crate) fn grab_release(releases: &[Value], grabbed: &mut Vec<Value>, body: &Value) -> Response {
	let found = releases.iter().find(|release| {
		release["guid"] == body["guid"] && release["indexerId"] == body["indexerId"]
	});

	match found {
		Some(release) => {
			grabbed.push(release.clone());
			Json(release.clone()).into_response()
		}
		// The app's cache of the search's answers expired, or never held it
		None => not_found_now(),
	}
}

fn not_found_now() -> Response {
	(
		StatusCode::NOT_FOUND,
		Json(json!({ "message": "Couldn't find requested release in cache, cache timeout probably expired." })),
	)
		.into_response()
}

/// Takes the row `id` out of `queue`, keeping the flags it was asked with in `removed`.
pub(crate) fn remove_queue_row(
	queue: &mut Vec<Value>,
	removed: &mut Vec<Value>,
	id: i64,
	params: &HashMap<String, String>,
) -> Response {
	let Some(index) = queue.iter().position(|row| row["id"] == json!(id)) else {
		return (
			StatusCode::NOT_FOUND,
			Json(json!({ "message": "NotFound" })),
		)
			.into_response();
	};
	let row = queue.remove(index);
	let flag = |name: &str| params.get(name).map(|value| value == "true");

	removed.push(json!({
		"id": id,
		"downloadId": row["downloadId"],
		"removeFromClient": flag("removeFromClient"),
		"blocklist": flag("blocklist"),
		"skipRedownload": flag("skipRedownload"),
		"changeCategory": flag("changeCategory"),
	}));

	StatusCode::OK.into_response()
}

/// The settings both arr mocks keep, for the routes they have in common.
pub(crate) trait Settings: Send + 'static {
	/// The indexers, as `IndexerResource` values.
	fn indexers(&mut self) -> &mut Vec<Value>;
	/// The notifications, as `NotificationResource` values.
	fn notifications(&mut self) -> &mut Vec<Value>;
	/// The config section called `section`, if the mock has it.
	fn config(&mut self, section: &str) -> Option<&mut Value>;
	/// The records whose quality profile a write may change, by kind: `series` or `movie`.
	fn records(&mut self) -> &mut Vec<Value>;
}

type Settled<S> = axum::extract::State<std::sync::Arc<std::sync::Mutex<S>>>;

/// The settings routes both arr mocks answer. Each routes its own record, and the releases a
/// search finds.
pub(crate) fn settings_routes<S: Settings>(
	router: axum::Router<std::sync::Arc<std::sync::Mutex<S>>>,
) -> axum::Router<std::sync::Arc<std::sync::Mutex<S>>> {
	use axum::routing::{get, put};

	router
		.route(
			"/api/v3/indexer",
			get(indexers::<S>).post(create_indexer::<S>),
		)
		.route("/api/v3/indexer/{id}", put(update_indexer::<S>))
		.route(
			"/api/v3/notification",
			get(notifications::<S>).post(create_notification::<S>),
		)
		.route("/api/v3/config/{section}", get(config::<S>))
		.route("/api/v3/config/{section}/{id}", put(set_config::<S>))
}

/// The next id after the highest in `records`.
fn next_id(records: &[Value]) -> i64 {
	records
		.iter()
		.filter_map(|record| record["id"].as_i64())
		.max()
		.unwrap_or(0)
		.saturating_add(1)
}

async fn indexers<S: Settings>(axum::extract::State(state): Settled<S>) -> Json<Value> {
	Json(Value::Array(crate::server::lock(&state).indexers().clone()))
}

async fn create_indexer<S: Settings>(
	axum::extract::State(state): Settled<S>,
	Json(mut body): Json<Value>,
) -> Response {
	let mut state = crate::server::lock(&state);
	let id = next_id(state.indexers());
	body["id"] = json!(id);
	state.indexers().push(body.clone());

	(StatusCode::CREATED, Json(body)).into_response()
}

async fn update_indexer<S: Settings>(
	axum::extract::State(state): Settled<S>,
	axum::extract::Path(id): axum::extract::Path<i64>,
	Json(body): Json<Value>,
) -> Response {
	replace(crate::server::lock(&state).indexers(), id, body)
}

async fn notifications<S: Settings>(axum::extract::State(state): Settled<S>) -> Json<Value> {
	Json(Value::Array(
		crate::server::lock(&state).notifications().clone(),
	))
}

async fn create_notification<S: Settings>(
	axum::extract::State(state): Settled<S>,
	Json(mut body): Json<Value>,
) -> Response {
	let mut state = crate::server::lock(&state);
	let id = next_id(state.notifications());
	body["id"] = json!(id);
	state.notifications().push(body.clone());

	(StatusCode::CREATED, Json(body)).into_response()
}

async fn config<S: Settings>(
	axum::extract::State(state): Settled<S>,
	axum::extract::Path(section): axum::extract::Path<String>,
) -> Response {
	match crate::server::lock(&state).config(&section) {
		Some(config) => Json(config.clone()).into_response(),
		None => missing(),
	}
}

async fn set_config<S: Settings>(
	axum::extract::State(state): Settled<S>,
	axum::extract::Path((section, id)): axum::extract::Path<(String, i64)>,
	Json(body): Json<Value>,
) -> Response {
	let mut state = crate::server::lock(&state);
	let Some(config) = state.config(&section) else {
		return missing();
	};
	if config["id"] != json!(id) || body["id"] != json!(id) {
		return bad_request("the id does not match");
	}
	*config = body.clone();

	(StatusCode::ACCEPTED, Json(body)).into_response()
}

/// Replaces a record whole, as a `PUT` of the app's record route does.
pub(crate) async fn set_record<S: Settings>(
	axum::extract::State(state): Settled<S>,
	axum::extract::Path(id): axum::extract::Path<i64>,
	Json(body): Json<Value>,
) -> Response {
	replace(crate::server::lock(&state).records(), id, body)
}

/// Replaces the record of `records` with this `id` by `body`, as a `PUT` does.
fn replace(records: &mut [Value], id: i64, body: Value) -> Response {
	if body["id"] != json!(id) {
		return bad_request("the id does not match");
	}
	match records.iter_mut().find(|record| record["id"] == json!(id)) {
		Some(record) => {
			*record = body.clone();
			(StatusCode::ACCEPTED, Json(body)).into_response()
		}
		None => missing(),
	}
}

/// The apps' 404.
fn missing() -> Response {
	(
		StatusCode::NOT_FOUND,
		Json(json!({ "message": "NotFound" })),
	)
		.into_response()
}

/// An invented indexer, `enable`d, with a base URL and a key that are made up.
#[must_use]
pub fn indexer(id: i64, name: &str) -> Value {
	json!({
		"id": id,
		"name": name,
		"enableRss": true,
		"enableAutomaticSearch": true,
		"enableInteractiveSearch": true,
		"supportsRss": true,
		"supportsSearch": true,
		"protocol": "torrent",
		"priority": 25,
		"downloadClientId": 0,
		"implementation": "Torznab",
		"implementationName": "Torznab",
		"configContract": "TorznabSettings",
		"enable": true,
		"tags": [],
		"fields": [
			{ "name": "baseUrl", "value": format!("https://indexer{id}.example/api") },
			{ "name": "apiPath", "value": "/api" },
			{ "name": "apiKey", "value": format!("example-indexer-key-{id}0f3a") },
			{ "name": "minimumSeeders", "value": 1 },
		],
	})
}

/// The download client settings of a fresh install.
#[must_use]
pub fn download_client_config() -> Value {
	json!({ "id": 1, "enableCompletedDownloadHandling": true, "autoRedownloadFailed": true })
}

/// The indexer settings of a fresh install.
#[must_use]
pub fn indexer_config() -> Value {
	json!({ "id": 1, "minimumAge": 0, "retention": 0, "maximumSize": 0, "rssSyncInterval": 60 })
}

/// A valid one-pixel PNG so image consumers can decode the mock's answer.
pub(crate) fn poster() -> Response {
	use base64::Engine as _;
	let png = base64::engine::general_purpose::STANDARD
		.decode(
			"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGNgYGD4DwABBAEAX+XDSwAAAABJRU5ErkJggg==",
		)
		.unwrap_or_default();
	([("content-type", "image/png")], png).into_response()
}
