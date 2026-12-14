//! A mock `FlareSolverr`: the index and the health check, which is all octarr's tentacle reads.
//!
//! The endpoint that solves a challenge is not here. A request for it gets `FlareSolverr`'s 404
//! and shows in the request log as a write.

use std::io;
use std::net::SocketAddr;
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::server::{self, App, Mock, lock};

/// What the mock serves.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FlareSolverrState {
	/// The greeting the index sends as `msg`.
	pub message: String,
	/// The version the index reports.
	pub version: String,
	/// The user agent of the browser, as the index reports it.
	pub user_agent: String,
}

impl FlareSolverrState {
	/// A `FlareSolverr` 3 that is ready.
	#[must_use]
	pub fn example() -> Self {
		Self {
			message: "FlareSolverr is ready!".to_owned(),
			version: "3.5.2".to_owned(),
			user_agent: "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) \
			             Chrome/140.0.0.0 Safari/537.36"
				.to_owned(),
		}
	}
}

/// A running mock `FlareSolverr`. It is a [`Mock`], plus a way to change what it serves.
#[derive(Debug)]
pub struct MockFlareSolverr {
	mock: Mock,
	state: Arc<Mutex<FlareSolverrState>>,
}

impl MockFlareSolverr {
	/// The state the mock serves, to read or change while it runs.
	pub fn state(&self) -> MutexGuard<'_, FlareSolverrState> {
		lock(&self.state)
	}
}

impl Deref for MockFlareSolverr {
	type Target = Mock;

	fn deref(&self) -> &Mock {
		&self.mock
	}
}

/// Starts a mock `FlareSolverr` on a free loopback port.
pub async fn start(state: FlareSolverrState) -> io::Result<MockFlareSolverr> {
	start_on(SocketAddr::from(([127, 0, 0, 1], 0)), state).await
}

/// Starts a mock `FlareSolverr` on `listen`.
pub async fn start_on(
	listen: SocketAddr,
	state: FlareSolverrState,
) -> io::Result<MockFlareSolverr> {
	let state = Arc::new(Mutex::new(state));
	let routes = Router::new()
		.route("/", get(index))
		.route("/health", get(health))
		.fallback(not_found)
		.with_state(Arc::clone(&state));
	let app = App {
		// FlareSolverr takes no credential
		authorized: Box::new(|_| true),
		refusal: || StatusCode::UNAUTHORIZED.into_response(),
		enum_keys: &[],
	};

	Ok(MockFlareSolverr {
		mock: server::start(listen, routes, app).await?,
		state,
	})
}

type Shared = State<Arc<Mutex<FlareSolverrState>>>;

async fn index(State(state): Shared) -> Json<Value> {
	let state = lock(&state);

	Json(json!({
		"msg": state.message,
		"version": state.version,
		"userAgent": state.user_agent,
	}))
}

async fn health() -> Json<Value> {
	Json(json!({ "status": "ok" }))
}

/// `FlareSolverr`'s own 404: JSON, with the status repeated in the body.
async fn not_found() -> Response {
	(
		StatusCode::NOT_FOUND,
		Json(json!({ "error": "Not found", "status_code": 404 })),
	)
		.into_response()
}
