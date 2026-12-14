//! A mock gluetun: the HTTP control server, as far as octarr's tentacle reads it.
//!
//! It guards its routes the way gluetun does: one role, with an API key or with none, and a 401
//! for a route the role does not open. It can also serve the forwarded port the way gluetun did
//! before 3.41, for the tentacle's contract check.
//!
//! Checked against `internal/server` in gluetun's source at the tags `v3.38.0`, `v3.40.0` and
//! `v3.41.3`.

use std::io;
use std::net::SocketAddr;
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard};

use axum::extract::{Request, State};
use axum::http::header::LOCATION;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::server::{self, App, Mock, lock};

/// The header gluetun reads an API key from.
const API_KEY_HEADER: &str = "x-api-key";

/// What the mock serves.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GluetunState {
	/// The API key a request must carry in `X-API-Key`. Empty for a role whose authentication is
	/// `none`: every request passes.
	pub api_key: String,
	/// The version `/v1/version` reports: a tag such as `v3.41.3`, or `latest`.
	pub version: String,
	/// Where the VPN stands: `running`, `stopped` and so on.
	pub vpn_status: String,
	/// The forwarded ports. `None` is a gluetun whose port forwarding is off, which writes the
	/// list as null. An empty list is one that waits for the provider to give a port.
	pub forwarded_ports: Option<Vec<u16>>,
	/// What `/v1/publicip/ip` answers, as a `PublicIP` value.
	pub public_ip: Value,
	/// Makes the mock a gluetun older than 3.41, which has no `/v1/portforward`: that route
	/// answers with this status, and `/v1/openvpn/portforwarded` answers with the one port
	/// instead of redirecting. 3.39 and 3.40 answer 401, from a role check that knows no such
	/// route, and older ones 400.
	pub no_port_forward_route: Option<u16>,
	/// Paths the role does not open. gluetun answers 401 there, whatever the key.
	pub closed_routes: Vec<String>,
}

impl GluetunState {
	/// A gluetun 3.41 whose tunnel is up and forwards no port. `api_key` is the key of its role,
	/// or empty for a role without authentication.
	#[must_use]
	pub fn new(api_key: &str) -> Self {
		Self {
			api_key: api_key.to_owned(),
			version: "v3.41.3".to_owned(),
			vpn_status: "running".to_owned(),
			public_ip: public_ip("203.0.113.7"),
			..Self::default()
		}
	}

	/// The same gluetun with one forwarded port.
	#[must_use]
	pub fn example(api_key: &str) -> Self {
		Self {
			forwarded_ports: Some(vec![45_678]),
			..Self::new(api_key)
		}
	}
}

/// A `PublicIP` value for `address`, somewhere invented. The address is from a range reserved
/// for documentation.
#[must_use]
pub fn public_ip(address: &str) -> Value {
	json!({
		"public_ip": address,
		"region": "Example Region",
		"country": "Exampleland",
		"city": "Example City",
		"hostname": "host.vpn.example",
		"location": "0.0000,0.0000",
		"organization": "AS64496 Example VPN",
		"postal_code": "00000",
		"timezone": "Etc/UTC",
	})
}

/// A running mock gluetun. It is a [`Mock`], plus a way to change what it serves.
#[derive(Debug)]
pub struct MockGluetun {
	mock: Mock,
	state: Arc<Mutex<GluetunState>>,
}

impl MockGluetun {
	/// The state the mock serves, to read or change while it runs.
	pub fn state(&self) -> MutexGuard<'_, GluetunState> {
		lock(&self.state)
	}
}

impl Deref for MockGluetun {
	type Target = Mock;

	fn deref(&self) -> &Mock {
		&self.mock
	}
}

/// Starts a mock gluetun on a free loopback port.
pub async fn start(state: GluetunState) -> io::Result<MockGluetun> {
	start_on(SocketAddr::from(([127, 0, 0, 1], 0)), state).await
}

/// Starts a mock gluetun on `listen`.
pub async fn start_on(listen: SocketAddr, state: GluetunState) -> io::Result<MockGluetun> {
	let api_key = state.api_key.clone();
	let state = Arc::new(Mutex::new(state));
	let routes = Router::new()
		.route("/v1/version", get(version))
		.route("/v1/vpn/status", get(vpn_status).put(set_vpn_status))
		.route("/v1/portforward", get(port_forward))
		.route("/v1/openvpn/portforwarded", get(old_port_forward))
		.route("/v1/publicip/ip", get(public_ip_now))
		.fallback(not_found)
		.layer(axum::middleware::from_fn_with_state(
			Arc::clone(&state),
			role,
		))
		.with_state(Arc::clone(&state));
	let app = App {
		authorized: Box::new(move |headers: &HeaderMap| {
			api_key.is_empty()
				|| headers
					.get(API_KEY_HEADER)
					.is_some_and(|value| value.as_bytes() == api_key.as_bytes())
		}),
		refusal: unauthorized,
		enum_keys: &["status"],
	};

	Ok(MockGluetun {
		mock: server::start(listen, routes, app).await?,
		state,
	})
}

type Shared = State<Arc<Mutex<GluetunState>>>;

/// gluetun's 401: the status text as plain text. The same for a wrong key and for a route no
/// role opens.
fn unauthorized() -> Response {
	(StatusCode::UNAUTHORIZED, "Unauthorized\n").into_response()
}

/// gluetun's answer to a path it does not serve.
async fn not_found() -> Response {
	(StatusCode::NOT_FOUND, "Not Found\n").into_response()
}

/// Refuses the routes the role does not open.
async fn role(State(state): Shared, request: Request, next: axum::middleware::Next) -> Response {
	let closed = lock(&state)
		.closed_routes
		.iter()
		.any(|path| path == request.uri().path());

	if closed {
		return unauthorized();
	}

	next.run(request).await
}

async fn version(State(state): Shared) -> Json<Value> {
	Json(json!({
		"version": lock(&state).version,
		"commit": "0a1b2c3",
		"created": "2030-01-01T00:00:00Z",
	}))
}

async fn vpn_status(State(state): Shared) -> Json<Value> {
	Json(json!({ "status": lock(&state).vpn_status }))
}

/// Starts or stops the VPN. No tentacle sends this: the route is there so that a write that
/// should not have been sent has an effect a test can see.
async fn set_vpn_status(State(state): Shared, Json(body): Json<Value>) -> Response {
	let Some(status) = body["status"]
		.as_str()
		.filter(|status| matches!(*status, "running" | "stopped"))
	else {
		return (StatusCode::BAD_REQUEST, "invalid status\n").into_response();
	};

	status.clone_into(&mut lock(&state).vpn_status);

	Json(json!({ "outcome": status })).into_response()
}

async fn port_forward(State(state): Shared) -> Response {
	let state = lock(&state);

	if let Some(code) = state.no_port_forward_route {
		let status = StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_REQUEST);

		return (status, "GET /portforward not found\n").into_response();
	}

	let first = state
		.forwarded_ports
		.as_ref()
		.and_then(|ports| ports.first().copied())
		.unwrap_or(0);

	Json(json!({ "port": first, "ports": state.forwarded_ports })).into_response()
}

async fn old_port_forward(State(state): Shared) -> Response {
	let state = lock(&state);

	if state.no_port_forward_route.is_none() {
		return (
			StatusCode::MOVED_PERMANENTLY,
			[(LOCATION, "/v1/portforward")],
		)
			.into_response();
	}

	let first = state
		.forwarded_ports
		.as_ref()
		.and_then(|ports| ports.first().copied())
		.unwrap_or(0);

	Json(json!({ "port": first })).into_response()
}

async fn public_ip_now(State(state): Shared) -> Json<Value> {
	Json(lock(&state).public_ip.clone())
}
