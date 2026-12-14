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

/// The command a `POST` to the command route starts, added to `commands`. No tentacle sends one
/// yet: the route is there so that a write that should not have been sent has an effect a test
/// can see.
pub(crate) fn start_command(commands: &mut Vec<Value>, body: &Value) -> Response {
	let id = i64::try_from(commands.len())
		.unwrap_or(i64::MAX)
		.saturating_add(1);
	let name = body["name"].as_str().unwrap_or("Unknown");
	let started = command(id, name, "queued");

	commands.push(started.clone());

	(StatusCode::CREATED, Json(started)).into_response()
}
