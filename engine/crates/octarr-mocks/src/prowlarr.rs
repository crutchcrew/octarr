//! A mock Prowlarr: the read side of API v1 that octarr's tentacle uses.
//!
//! The records are JSON values in Prowlarr's own shape, so a test can bend one any way it likes:
//! `indexer["privacy"] = json!("somethingNew")`. The functions below build records that hold
//! every field the real app sends for them, with invented content.

use std::io;
use std::net::SocketAddr;
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::arr::{authorized, by_id, not_found};
use crate::server::{self, App, Mock, lock};

/// How long Prowlarr disables an indexer for after a failure, in seconds, by escalation level.
const BACK_OFF_SECONDS: [u32; 10] = [0, 60, 300, 900, 1800, 3600, 10800, 21600, 43200, 86400];

/// What the mock serves.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProwlarrState {
	/// The API key a request must carry in `X-Api-Key`.
	pub api_key: String,
	/// The version `system/status` reports.
	pub version: String,
	/// The indexers, as `IndexerResource` values.
	pub indexers: Vec<Value>,
	/// The back-off of the indexers that failed, as `IndexerStatusResource` values. The real app
	/// lists only the indexers it holds back right now; the mock lists whatever is here.
	pub indexer_statuses: Vec<Value>,
	/// The findings of the health checks, as `HealthResource` values.
	pub health: Vec<Value>,
}

impl ProwlarrState {
	/// An empty Prowlarr 3 that takes `api_key`.
	#[must_use]
	pub fn new(api_key: &str) -> Self {
		Self {
			api_key: api_key.to_owned(),
			version: "3.1.0.5799".to_owned(),
			..Self::default()
		}
	}

	/// Three indexers: a private torrent one that works, a public usenet one that failed three
	/// times and is held back, and one the user turned off. The health checks report the one
	/// that failed.
	#[must_use]
	pub fn example(api_key: &str) -> Self {
		let mut state = Self::new(api_key);
		let mut failing = indexer(2, "Another Example Indexer");
		failing["protocol"] = json!("usenet");
		failing["privacy"] = json!("public");
		failing["priority"] = json!(10);
		failing["tags"] = json!([1]);
		let mut off = indexer(3, "Disabled Example Indexer");
		off["enable"] = json!(false);

		state.indexers = vec![indexer(1, "Example Indexer"), failing, off];
		state.indexer_statuses = vec![indexer_status(2, 3)];
		state.health = vec![health(
			"IndexerStatusCheck",
			"warning",
			"Indexers unavailable due to failures: Another Example Indexer",
		)];

		state
	}
}

/// An enabled, private torrent indexer of the default priority.
#[must_use]
pub fn indexer(id: i64, name: &str) -> Value {
	json!({
		"id": id,
		"name": name,
		"fields": [
			{
				"order": 0,
				"name": "definitionFile",
				"value": "example-indexer",
				"type": "textbox",
				"advanced": false,
				"hidden": "hidden",
				"privacy": "normal",
				"isFloat": false,
			},
			{
				"order": 1,
				"name": "apiKey",
				"label": "API Key",
				"value": "********",
				"type": "textbox",
				"advanced": false,
				"privacy": "apiKey",
				"isFloat": false,
			},
		],
		"implementationName": "Example",
		"implementation": "Example",
		"configContract": "ExampleSettings",
		"infoLink": "https://wiki.example/prowlarr/supported#example",
		"tags": [],
		"indexerUrls": ["https://indexer.example/"],
		"legacyUrls": [],
		"definitionName": "example-indexer",
		"description": "An invented indexer for tests.",
		"language": "en-US",
		"encoding": "UTF-8",
		"enable": true,
		"redirect": false,
		"supportsRss": true,
		"supportsSearch": true,
		"supportsRedirect": false,
		"supportsPagination": false,
		"appProfileId": 1,
		"protocol": "torrent",
		"privacy": "private",
		"capabilities": {
			"limitsMax": 100,
			"limitsDefault": 100,
			"categories": [],
			"supportsRawSearch": false,
			"searchParams": ["q"],
			"tvSearchParams": ["q", "season", "ep"],
			"movieSearchParams": ["q"],
			"musicSearchParams": [],
			"bookSearchParams": [],
		},
		"priority": 25,
		"downloadClientId": 0,
		"added": "2021-03-04T05:06:07Z",
		"sortName": name.to_lowercase(),
	})
}

/// The back-off of an indexer that last failed at midnight on the first day of 2030 and stands
/// at escalation level `level`. Prowlarr disables it for that level's period from the failure,
/// and does not send the level itself.
#[must_use]
pub fn indexer_status(indexer_id: i64, level: usize) -> Value {
	let period = BACK_OFF_SECONDS[level.min(BACK_OFF_SECONDS.len() - 1)];
	let (day, second) = (1 + period / 86_400, period % 86_400);

	json!({
		"id": 0,
		"indexerId": indexer_id,
		"disabledTill": format!(
			"2030-01-{day:02}T{:02}:{:02}:{:02}Z",
			second / 3600,
			second % 3600 / 60,
			second % 60
		),
		"mostRecentFailure": "2030-01-01T00:00:00Z",
		"initialFailure": "2029-12-31T12:00:00Z",
	})
}

/// One finding of the health checks. `kind` is the API's `type`: `notice`, `warning`, `error`.
#[must_use]
pub fn health(source: &str, kind: &str, message: &str) -> Value {
	json!({
		"id": 0,
		"source": source,
		"type": kind,
		"message": message,
		"wikiUrl": "https://wiki.example/prowlarr/system#indexers-are-unavailable-due-to-failures",
	})
}

/// A running mock Prowlarr. It is a [`Mock`], plus a way to change what it serves.
#[derive(Debug)]
pub struct MockProwlarr {
	mock: Mock,
	state: Arc<Mutex<ProwlarrState>>,
}

impl MockProwlarr {
	/// The state the mock serves, to read or change while it runs.
	pub fn state(&self) -> MutexGuard<'_, ProwlarrState> {
		lock(&self.state)
	}
}

impl Deref for MockProwlarr {
	type Target = Mock;

	fn deref(&self) -> &Mock {
		&self.mock
	}
}

/// Starts a mock Prowlarr on a free loopback port.
pub async fn start(state: ProwlarrState) -> io::Result<MockProwlarr> {
	start_on(SocketAddr::from(([127, 0, 0, 1], 0)), state).await
}

/// Starts a mock Prowlarr on `listen`.
pub async fn start_on(listen: SocketAddr, state: ProwlarrState) -> io::Result<MockProwlarr> {
	let api_key = state.api_key.clone();
	let state = Arc::new(Mutex::new(state));
	let routes = Router::new()
		.route("/api/v1/system/status", get(system_status))
		.route("/api/v1/indexer", get(indexers))
		.route("/api/v1/indexer/{id}", get(one_indexer))
		.route("/api/v1/indexerstatus", get(indexer_statuses))
		.route("/api/v1/health", get(health_checks))
		.fallback(not_found)
		.with_state(Arc::clone(&state));
	let app = App {
		authorized: authorized(api_key),
		// Prowlarr answers a wrong key with the status alone
		refusal: || StatusCode::UNAUTHORIZED.into_response(),
		enum_keys: &["protocol", "privacy", "type", "authentication"],
	};

	Ok(MockProwlarr {
		mock: server::start(listen, routes, app).await?,
		state,
	})
}

type Shared = State<Arc<Mutex<ProwlarrState>>>;

async fn system_status(State(state): Shared) -> Json<Value> {
	let state = lock(&state);

	Json(json!({
		"appName": "Prowlarr",
		"instanceName": "Prowlarr",
		"version": state.version,
		"buildTime": "2030-01-01T00:00:00Z",
		"isDebug": false,
		"isProduction": true,
		"isAdmin": false,
		"isUserInteractive": false,
		"startupPath": "/app/prowlarr/bin",
		"appData": "/config",
		"osName": "alpine",
		"osVersion": "3.20",
		"isNetCore": true,
		"isLinux": true,
		"isOsx": false,
		"isWindows": false,
		"isDocker": true,
		"mode": "console",
		"branch": "master",
		"databaseType": "sqLite",
		"databaseVersion": "3.45.0",
		"authentication": "forms",
		"migrationVersion": 43,
		"urlBase": "",
		"runtimeVersion": "8.0.0",
		"runtimeName": "netcore",
		"startTime": "2030-01-01T00:00:00Z",
		"packageVersion": state.version,
		"packageAuthor": "Example",
		"packageUpdateMechanism": "docker",
	}))
}

async fn indexers(State(state): Shared) -> Json<Value> {
	Json(Value::Array(lock(&state).indexers.clone()))
}

async fn one_indexer(State(state): Shared, Path(id): Path<i64>) -> Response {
	by_id(&lock(&state).indexers, id)
}

async fn indexer_statuses(State(state): Shared) -> Json<Value> {
	Json(Value::Array(lock(&state).indexer_statuses.clone()))
}

async fn health_checks(State(state): Shared) -> Json<Value> {
	Json(Value::Array(lock(&state).health.clone()))
}
