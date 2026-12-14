//! A mock ntfy: the JSON publishing form and the health check, which is all octarr's tentacle
//! uses.
//!
//! It keeps every message it takes, so a test can see what arrived. It can also be told to
//! repeat what it was sent in its answers, as a server or a proxy in front of one might, for
//! the tests that no error holds the text of a message.
//!
//! For octarr a notification is not a write to the media stack, and its audit counts it apart.
//! The request log does the same: a published message shows in [`Mock::notifications`] and not
//! in [`Mock::writes`], which holds every other request that is not a `GET`.
//!
//! The answers follow `server/server.go` and `server/errors.go` in ntfy's source at the tag
//! `v2.38.4`.

use std::io;
use std::net::SocketAddr;
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::header::AUTHORIZATION;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::server::{self, App, Asked, Mock, all_but_get, lock};

/// The moment the mock says it took every message, in Unix seconds: the start of 2030.
const NOW: i64 = 1_893_456_000;

/// How long ntfy keeps a message by default, in seconds.
const KEPT_FOR: i64 = 12 * 60 * 60;

/// What the mock repeats of a published message.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Echo {
	/// Nothing beyond what ntfy does: the stored message, in the answer to a publish.
	#[default]
	Nothing,
	/// Refuses every publish with a 400 whose error text is the whole request body.
	InRefusal,
	/// Answers every publish with the whole request body as one JSON string, where the stored
	/// message should be.
	InAnswer,
}

/// What the mock serves.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct NtfyState {
	/// The `Authorization` header a request must carry, whole: `Bearer tk_example`, or `Basic`
	/// and the base64 of `user:password`. Empty for a server that lets anyone publish.
	pub authorization: String,
	/// Whether `/v1/health` says the server is healthy.
	pub healthy: bool,
	/// Every message the mock took, oldest first, as ntfy stores one.
	pub messages: Vec<Value>,
	/// What the mock repeats of a published message.
	pub echo: Echo,
}

impl NtfyState {
	/// A healthy ntfy that takes `authorization` as the whole `Authorization` header, or lets
	/// anyone publish when it is empty.
	#[must_use]
	pub fn new(authorization: &str) -> Self {
		Self {
			authorization: authorization.to_owned(),
			healthy: true,
			..Self::default()
		}
	}

	/// A healthy ntfy that takes the access token `token`, or lets anyone publish when it is
	/// empty. It holds no message: there is nothing to read from an ntfy.
	#[must_use]
	pub fn example(token: &str) -> Self {
		if token.is_empty() {
			Self::new("")
		} else {
			Self::new(&format!("Bearer {token}"))
		}
	}
}

/// A running mock ntfy. It is a [`Mock`], plus a way to change what it serves.
#[derive(Debug)]
pub struct MockNtfy {
	mock: Mock,
	state: Arc<Mutex<NtfyState>>,
}

impl MockNtfy {
	/// The state the mock serves, to read or change while it runs.
	pub fn state(&self) -> MutexGuard<'_, NtfyState> {
		lock(&self.state)
	}
}

impl Deref for MockNtfy {
	type Target = Mock;

	fn deref(&self) -> &Mock {
		&self.mock
	}
}

/// Starts a mock ntfy on a free loopback port.
pub async fn start(state: NtfyState) -> io::Result<MockNtfy> {
	start_on(SocketAddr::from(([127, 0, 0, 1], 0)), state).await
}

/// Starts a mock ntfy on `listen`.
pub async fn start_on(listen: SocketAddr, state: NtfyState) -> io::Result<MockNtfy> {
	let authorization = state.authorization.clone();
	let state = Arc::new(Mutex::new(state));
	let routes = Router::new()
		.route("/", get(not_found).post(publish).put(publish))
		.route("/v1/health", get(health))
		.fallback(not_found)
		.with_state(Arc::clone(&state));
	let app = App {
		authorized: Box::new(move |headers: &HeaderMap| {
			authorization.is_empty()
				|| headers
					.get(AUTHORIZATION)
					.is_some_and(|value| value.as_bytes() == authorization.as_bytes())
		}),
		refusal: || {
			refusal(
				StatusCode::UNAUTHORIZED,
				40101,
				"unauthorized",
				"https://ntfy.sh/docs/publish/#authentication",
			)
		},
		enum_keys: &[],
	};

	Ok(MockNtfy {
		mock: server::start_classed(listen, routes, app, asked).await?,
		state,
	})
}

/// What a request asks of ntfy. A message for the publishing route is a notification, taken or
/// not. Anything else is classed as for any app.
fn asked(method: &Method, path: &str, body: &[u8]) -> Asked {
	if path == "/" && (method == Method::POST || method == Method::PUT) {
		Asked::Notification
	} else {
		all_but_get(method, path, body)
	}
}

type Shared = State<Arc<Mutex<NtfyState>>>;

/// One of ntfy's errors: its own number, the HTTP status, a text and a link to the docs.
fn refusal(status: StatusCode, code: u32, error: &str, link: &str) -> Response {
	let mut body = json!({ "code": code, "http": status.as_u16(), "error": error });

	if !link.is_empty() {
		body["link"] = json!(link);
	}

	(status, Json(body)).into_response()
}

fn bad_request(code: u32, error: &str) -> Response {
	refusal(StatusCode::BAD_REQUEST, code, error, "")
}

async fn not_found() -> Response {
	refusal(StatusCode::NOT_FOUND, 40401, "page not found", "")
}

async fn health(State(state): Shared) -> Response {
	let healthy = lock(&state).healthy;
	let status = if healthy {
		StatusCode::OK
	} else {
		StatusCode::SERVICE_UNAVAILABLE
	};

	(status, Json(json!({ "healthy": healthy }))).into_response()
}

/// Whether `name` is one ntfy takes for a topic or a sequence id.
fn is_name(name: &str) -> bool {
	(1..=64).contains(&name.len())
		&& name
			.bytes()
			.all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// Takes a message in the JSON publishing form, as `transformBodyJSON` and the publish handler
/// behind it do.
async fn publish(State(state): Shared, body: Bytes) -> Response {
	let mut state = lock(&state);
	let text = String::from_utf8_lossy(&body).into_owned();

	match state.echo {
		Echo::Nothing => {}
		Echo::InRefusal => {
			return bad_request(40024, &format!("invalid request: {text}"));
		}
		Echo::InAnswer => return Json(json!(text)).into_response(),
	}

	let Ok(form) = serde_json::from_slice::<Value>(&body) else {
		return bad_request(40024, "invalid request: request body must be valid JSON");
	};
	let Some(topic) = form["topic"].as_str().filter(|topic| is_name(topic)) else {
		return bad_request(40009, "invalid request: topic invalid");
	};
	let priority = form["priority"].as_i64().unwrap_or(0);

	if !(0..=5).contains(&priority) {
		return bad_request(40007, "invalid priority parameter");
	}

	let actions = form["actions"].as_array().cloned().unwrap_or_default();

	if actions.len() > 3 {
		return bad_request(
			40018,
			"invalid request: actions invalid: only 3 actions allowed",
		);
	}

	let number = state.messages.len() + 1;
	let id = format!("msg{number:09}");
	let sequence_id = form["sequence_id"].as_str().unwrap_or(&id);

	if !is_name(sequence_id) {
		return bad_request(40049, "invalid request: sequence ID invalid");
	}

	let mut message = json!({
		"id": id,
		"time": NOW,
		"expires": NOW + KEPT_FOR,
		"event": "message",
		"topic": topic,
		// ntfy writes this in place of an empty message
		"message": form["message"].as_str().filter(|text| !text.is_empty()).unwrap_or("triggered"),
	});

	// ntfy leaves the sequence id out when it is the message's own id
	if sequence_id != id {
		message["sequence_id"] = json!(sequence_id);
	}

	for field in ["title", "click"] {
		if let Some(text) = form[field].as_str().filter(|text| !text.is_empty()) {
			message[field] = json!(text);
		}
	}

	if priority != 0 {
		message["priority"] = json!(priority);
	}

	if form["tags"].as_array().is_some_and(|tags| !tags.is_empty()) {
		message["tags"] = form["tags"].clone();
	}

	if !actions.is_empty() {
		let with_ids: Vec<Value> = actions
			.into_iter()
			.enumerate()
			.map(|(at, mut action)| {
				action["id"] = json!(format!("act{number:06}{at}"));
				action
			})
			.collect();
		message["actions"] = Value::Array(with_ids);
	}

	state.messages.push(message.clone());

	Json(message).into_response()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn classes_a_published_message_apart_from_a_write() {
		let published = [
			asked(&Method::POST, "/", b"{}"),
			asked(&Method::PUT, "/", b"{}"),
			// A request whose connection was reset is classed without its body
			asked(&Method::POST, "/", b""),
		];
		let read = asked(&Method::GET, "/v1/health", b"");
		let written = [
			asked(&Method::DELETE, "/", b""),
			asked(&Method::POST, "/v1/account/token", b""),
			asked(&Method::PUT, "/v1/users", b"{}"),
		];

		assert_eq!(published, [Asked::Notification; 3]);
		assert_eq!(read, Asked::Read);
		assert_eq!(written, [Asked::Write; 3]);
	}
}
