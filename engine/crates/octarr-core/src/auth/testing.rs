//! What the tests of this module share.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http::{Response, StatusCode, header};
use http_body_util::BodyExt as _;
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use rusqlite::Transaction;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::password::tests::CHEAP;
use super::webauthn::{AuthenticationBody, RegistrationBody, RelyingParty, relying_party};
use super::{
	Auth, Client, Clock, DevServer, Opened, Options, Role, Session, SetupCode, sessions, users,
};
use crate::config::{Config, Env, Secret};
pub(crate) use crate::db::testing::{TempDir, ok};
use crate::db::{Database, DbError};
use crate::net::{Peer, TrustedProxies};

/// A moment to start a test's clock at.
pub(crate) const NOW: i64 = 1_800_000_000_000;

/// Runs `work` in one write transaction of a new, migrated database.
pub(crate) async fn in_db<T: Send + 'static>(
	work: impl FnOnce(&Transaction<'_>) -> Result<T, DbError> + Send + 'static,
) -> T {
	let dir = TempDir::new();
	let db = dir.db().await;

	let value = ok(db.write(work).await);
	ok(db.close().await);
	value
}

/// One write transaction on `db`.
pub(crate) async fn write<T: Send + 'static>(
	db: &Database,
	work: impl FnOnce(&Transaction<'_>) -> Result<T, DbError> + Send + 'static,
) -> T {
	ok(db.write(work).await)
}

/// A clock that follows tokio's paused time from [`NOW`] on, so a test moves it with
/// `tokio::time::advance`.
pub(crate) fn paused_clock() -> Clock {
	let start = tokio::time::Instant::now();

	Arc::new(move || NOW + i64::try_from(start.elapsed().as_millis()).unwrap_or(i64::MAX))
}

pub(crate) const SETUP_CODE: &str = "the-setup-code";
pub(crate) const ENGINE_SECRET: &str = "the-engine-secret";
pub(crate) const PASSWORD: &str = "correct horse battery";

/// Auth over a database of its own, on the test's clock.
pub(crate) struct Bench {
	pub auth: Auth,
	pub db: Database,
	_dir: TempDir,
}

pub(crate) fn options() -> Options {
	Options {
		public_origin: None,
		trust_proxy: TrustedProxies::default(),
		secret: Secret::new(ENGINE_SECRET.to_owned()),
		setup_code: ok(SetupCode::new(Some(&Secret::new(SETUP_CODE.to_owned())))),
		cost: CHEAP,
		web_dev: None,
		events: crate::events::Events::new(0),
		token_metrics: ok(super::TokenMetrics::register(
			&crate::metrics::Registry::new(),
		)),
	}
}

/// The options a deployment with these settings gets.
pub(crate) fn options_with(settings: &[(&str, &str)]) -> Options {
	let env: Env = settings
		.iter()
		.copied()
		.chain([("OCTARR_WEB_COMMAND", "true")])
		.collect();
	let config = ok(Config::from_env(&env, Path::new("/srv/octarr")));

	Options {
		public_origin: config.http.public_origin,
		trust_proxy: config.http.trust_proxy,
		web_dev: config.web.dev.then(|| {
			DevServer::new(
				config.web.dir,
				config.storage.database_path,
				config.storage.backup_dir,
			)
		}),
		..options()
	}
}

pub(crate) async fn bench() -> Bench {
	bench_with(options()).await
}

/// A checkout on the disk as a development server finds one: a workspace under a folder named
/// like a source directory, with the app package it runs in, the package that one depends on,
/// and what an engine keeps beside them by default.
pub(crate) struct Checkout {
	_dir: TempDir,
	/// The folder the checkout is in, as the disk names it.
	outside: PathBuf,
	/// The workspace.
	pub root: PathBuf,
	/// The app package, where the development server runs.
	pub app: PathBuf,
}

impl Checkout {
	pub(crate) fn new() -> Self {
		let dir = TempDir::new();
		let outside = ok(dir.path().canonicalize()).join("src");
		let root = outside.join("octarr");
		let app = root.join("packages").join("app");
		let checkout = Self {
			_dir: dir,
			outside,
			root,
			app,
		};

		for file in [
			"package.json",
			".env",
			"node_modules/.bun/astro@7.5.1/node_modules/astro/dist/runtime/client/idle.js",
			"packages/ui/package.json",
			"packages/ui/src/components/field/field.astro",
			"packages/app/package.json",
			"packages/app/astro.config.ts",
			"packages/app/README.md",
			"packages/app/src/main.css",
			"packages/app/src/lib/passkey-json.ts",
			"packages/app/node_modules/.vite/deps/valibot.js",
			"packages/app/data/octarr.db",
			"packages/app/data/octarr.db-wal",
			"packages/app/data/octarr.db-shm",
			"packages/app/data/backups/octarr-2026-01-01T00-00-00Z.db",
			"packages/app/data/notes.txt",
			// Beside the workspace, under the same folder
			"../other/notes.txt",
		] {
			checkout.write(file);
		}

		// What makes the folder a workspace, as the development server looks for one
		ok(std::fs::write(
			checkout.root.join("package.json"),
			"{ \"name\": \"octarr\", \"workspaces\": [\"packages/*\"] }\n",
		));

		// The package the app depends on, linked where its modules are looked for, and the app
		// linked there too, as a workspace does with every package it has
		checkout.link("../../../ui", "packages/app/node_modules/@octarr/ui");
		checkout.link("../../packages/app", "node_modules/@octarr/app");
		checkout.link("..", "packages/app/node_modules/app");

		checkout
	}

	/// Writes a file at `file` under the workspace.
	pub(crate) fn write(&self, file: &str) {
		let path = self.root.join(file);

		if let Some(parent) = path.parent() {
			ok(std::fs::create_dir_all(parent));
		}

		ok(std::fs::write(path, format!("what {file} holds\n")));
	}

	/// Writes a file at `file` in the folder the checkout is in, beside the workspace, and returns
	/// its place.
	pub(crate) fn write_beside(&self, file: &str) -> PathBuf {
		let path = self.outside.join(file);

		if let Some(parent) = path.parent() {
			ok(std::fs::create_dir_all(parent));
		}

		ok(std::fs::write(&path, format!("what {file} beside holds\n")));

		path
	}

	/// Makes `at`, under the workspace, a link that leads to `to`.
	pub(crate) fn link(&self, to: &str, at: &str) {
		let path = self.root.join(at);

		if let Some(parent) = path.parent() {
			ok(std::fs::create_dir_all(parent));
		}

		ok(std::os::unix::fs::symlink(to, path));
	}

	/// The development server of the checkout, beside an engine with its default settings.
	pub(crate) fn dev(&self) -> DevServer {
		self.dev_keeping("data/octarr.db", "data/backups")
	}

	/// The development server beside an engine that keeps its database and its backups at these
	/// places under the app package.
	pub(crate) fn dev_keeping(&self, database: &str, backups: &str) -> DevServer {
		DevServer::new(
			self.app.clone(),
			self.app.join(database),
			self.app.join(backups),
		)
	}

	/// The path a development server serves `file` of the workspace at by its place on the disk.
	pub(crate) fn placed(&self, file: &str) -> String {
		format!("/@fs{}", self.root.join(file).display())
	}

	/// The same for a file beside the workspace, in the folder the checkout is in.
	pub(crate) fn placed_beside(&self, file: &str) -> String {
		format!("/@fs{}", self.outside.join(file).display())
	}
}

pub(crate) async fn bench_with(options: Options) -> Bench {
	let dir = TempDir::new();
	let db = dir.db().await;
	let auth = ok(Auth::with_clock(db.clone(), options, paused_clock()).await);

	Bench {
		auth,
		db,
		_dir: dir,
	}
}

/// A visitor at `address`.
pub(crate) fn client(address: &str) -> Client {
	Client {
		address: address.to_owned(),
		proto: "https",
		secure: true,
		user_agent: Some("Firefox".to_owned()),
	}
}

impl Bench {
	/// Creates the first account, `alex` with [`PASSWORD`], and returns the session it opened.
	pub(crate) async fn set_up(&self) -> Opened {
		match ok(self
			.auth
			.set_up(&client("10.0.0.1"), SETUP_CODE, "alex", PASSWORD)
			.await)
		{
			Ok(opened) => opened,
			Err(failure) => panic!("setup refused: {failure:?}"),
		}
	}

	/// Creates a user without a password and opens a session for them.
	pub(crate) async fn signed_in(&self, username: &'static str) -> Session {
		let now = (self.auth.inner.clock)();

		write(&self.db, move |tx| {
			let user = users::create(tx, username, None, Role::Admin, now)?;
			let id = sessions::create(tx, &ok(sessions::new_token()), user.id, None, now)?;

			Ok(Session { user, id })
		})
		.await
	}

	/// Creates a user with `role` and no password, opens a session for them, and returns the
	/// token for its cookie.
	pub(crate) async fn signed_in_as(&self, username: &'static str, role: Role) -> String {
		let now = (self.auth.inner.clock)();
		let token = ok(sessions::new_token());
		let cookie = token.clone();

		write(&self.db, move |tx| {
			let user = users::create(tx, username, None, role, now)?;
			sessions::create(tx, &token, user.id, None, now)?;

			Ok(())
		})
		.await;

		cookie
	}

	/// One integer from a read.
	pub(crate) async fn number(&self, sql: &'static str) -> i64 {
		crate::db::testing::number(&self.db, sql).await
	}
}

/// The site the tests' authenticators belong to.
pub(crate) fn site() -> RelyingParty {
	match relying_party(Some("https://octarr.example"), None, "https") {
		Some(rp) => rp,
		None => panic!("no relying party"),
	}
}

// The bits of an authenticator's flags byte
const USER_PRESENT: u8 = 0x01;
const USER_VERIFIED: u8 = 0x04;
const BACKUP_ELIGIBLE: u8 = 0x08;
const BACKED_UP: u8 = 0x10;
const HAS_CREDENTIAL: u8 = 0x40;

fn encode(bytes: impl AsRef<[u8]>) -> String {
	URL_SAFE_NO_PAD.encode(bytes)
}

fn text<'a>(options: &'a Value, path: &[&str]) -> &'a str {
	let value = path.iter().fold(options, |value, key| &value[*key]);

	value
		.as_str()
		.unwrap_or_else(|| panic!("no {path:?} in {options}"))
}

/// An authenticator in software: one ES256 passkey, answers in the shape a browser sends.
pub(crate) struct Authenticator {
	key: SigningKey,
	credential_id: [u8; 16],
	/// The id of the one passkey it holds, in base64url.
	pub id: String,
	/// Its signature counter. A test winds it back to play a copy of the authenticator.
	pub counter: u32,
	/// Whether it counts its signatures. One that doesn't keeps the counter at 0, as a synced
	/// passkey's does.
	pub counts: bool,
	/// Whether it checks who is using it, as a fingerprint reader or a PIN does.
	pub verifies_user: bool,
	/// Whether its passkey may be synced to other devices, and is.
	pub synced: bool,
	/// The origin of the page that is asking. A test changes it to play a page on another site.
	pub origin: String,
	/// The site it believes it is making its passkey for.
	pub rp_id: String,
	/// The user its passkey answers for, as the options to make it named them.
	pub user_handle: String,
}

impl Authenticator {
	pub(crate) fn new() -> Self {
		let mut credential_id = [0_u8; 16];
		ok(getrandom::fill(&mut credential_id));

		let key = loop {
			let mut secret = [0_u8; 32];
			ok(getrandom::fill(&mut secret));

			// All but a sliver of the 32-byte values are keys
			if let Ok(key) = SigningKey::from_slice(&secret) {
				break key;
			}
		};

		Self {
			key,
			credential_id,
			id: encode(credential_id),
			counter: 0,
			counts: false,
			verifies_user: true,
			synced: false,
			origin: "https://octarr.example".to_owned(),
			rp_id: "octarr.example".to_owned(),
			user_handle: String::new(),
		}
	}

	fn client_data(&self, kind: &str, challenge: &str) -> Vec<u8> {
		json!({ "type": kind, "challenge": challenge, "origin": self.origin, "crossOrigin": false })
			.to_string()
			.into_bytes()
	}

	fn flags(&self) -> u8 {
		USER_PRESENT
			+ if self.verifies_user { USER_VERIFIED } else { 0 }
			+ if self.synced {
				BACKUP_ELIGIBLE + BACKED_UP
			} else {
				0
			}
	}

	/// The public key as COSE: an EC2 key (1: 2) for ES256 (3: -7) on P-256 (-1: 1), then its
	/// point (-2 and -3), in CBOR.
	fn cose_key(&self) -> Vec<u8> {
		let point = self.key.verifying_key().to_sec1_point(false);
		let (Some(x), Some(y)) = (point.x(), point.y()) else {
			panic!("the key has no point");
		};

		let mut key = vec![0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58, 0x20];
		key.extend_from_slice(x);
		key.extend_from_slice(&[0x22, 0x58, 0x20]);
		key.extend_from_slice(y);
		key
	}

	/// Makes its passkey, as a browser would answer `navigator.credentials.create()` with the
	/// options of `/api/passkeys/registration/options`.
	pub(crate) fn register(&mut self, options: &Value) -> Value {
		let mut data = Sha256::digest(self.rp_id.as_bytes()).to_vec();
		data.push(self.flags() + HAS_CREDENTIAL);
		data.extend_from_slice(&self.counter.to_be_bytes());
		// The model of the authenticator, which this one doesn't tell
		data.extend_from_slice(&[0; 16]);
		data.extend_from_slice(&[0, 16]);
		data.extend_from_slice(&self.credential_id);
		data.extend_from_slice(&self.cose_key());

		// {"fmt": "none", "attStmt": {}, "authData": <bytes>} in CBOR
		let mut attestation = vec![0xa3, 0x63];
		attestation.extend_from_slice(b"fmt");
		attestation.push(0x64);
		attestation.extend_from_slice(b"none");
		attestation.push(0x67);
		attestation.extend_from_slice(b"attStmt");
		attestation.push(0xa0);
		attestation.push(0x68);
		attestation.extend_from_slice(b"authData");
		attestation.push(0x58);
		attestation.push(u8::try_from(data.len()).unwrap_or_else(|e| panic!("{e}")));
		attestation.extend_from_slice(&data);

		text(options, &["user", "id"]).clone_into(&mut self.user_handle);

		json!({
			"id": self.id,
			"rawId": self.id,
			"type": "public-key",
			"clientExtensionResults": {},
			"response": {
				"clientDataJSON": encode(self.client_data("webauthn.create", text(options, &["challenge"]))),
				"attestationObject": encode(attestation),
				"transports": ["internal"],
			},
		})
	}

	/// Signs with its passkey, as a browser would answer `navigator.credentials.get()` with the
	/// options of `/api/passkeys/authentication/options`.
	pub(crate) fn authenticate(&mut self, options: &Value) -> Value {
		if self.counts {
			self.counter += 1;
		}

		let mut data = Sha256::digest(self.rp_id.as_bytes()).to_vec();
		data.push(self.flags());
		data.extend_from_slice(&self.counter.to_be_bytes());

		let client_data = self.client_data("webauthn.get", text(options, &["challenge"]));
		let mut signed = data.clone();
		signed.extend_from_slice(&Sha256::digest(&client_data));
		let signature: Signature = self.key.sign(&signed);

		json!({
			"id": self.id,
			"rawId": self.id,
			"type": "public-key",
			"clientExtensionResults": {},
			"response": {
				"clientDataJSON": encode(client_data),
				"authenticatorData": encode(data),
				"signature": encode(signature.to_der().as_bytes()),
				"userHandle": self.user_handle,
			},
		})
	}
}

/// What the account page posts with an authenticator's answer.
pub(crate) fn registration(response: &Value, name: &str) -> RegistrationBody {
	let body = json!({ "name": name, "response": response }).to_string();

	RegistrationBody::parse(body.as_bytes()).unwrap_or_else(|| panic!("no registration: {body}"))
}

/// What the sign-in page posts with an authenticator's answer.
pub(crate) fn authentication(response: &Value) -> AuthenticationBody {
	let body = json!({ "response": response }).to_string();

	AuthenticationBody::parse(body.as_bytes())
		.unwrap_or_else(|| panic!("no authentication: {body}"))
}

/// The host the tests' requests name.
pub(crate) const HOST: &str = "octarr.example";
pub(crate) const ORIGIN: &str = "https://octarr.example";

/// What the stand-in for the web process marks its answers with: the gate has to replace it on a
/// page, and leave it on a built asset.
pub(crate) const WEB_CACHE: &str = "public, max-age=31536000, immutable";

/// Stands in for everything behind the gate that is not the engine's own: answers with what it
/// was told about the request.
async fn web(request: Request) -> Response<Body> {
	let client = request.extensions().get::<Client>();
	let session = request.extensions().get::<Session>();
	let token = request.extensions().get::<super::TokenGrant>();
	let mut seen = json!({
		"path": request.uri().path(),
		"user": session.map(|session| session.user.username.clone()),
		"address": client.map(|client| client.address.clone()),
		"proto": client.map(|client| client.proto),
		"secure": client.map(|client| client.secure),
		"userAgent": client.and_then(|client| client.user_agent.clone()),
	});

	if let Some(grant) = token {
		seen["token"] = json!(grant.id);
	}

	let mut response = Response::new(Body::from(seen.to_string()));
	response.headers_mut().insert(
		header::CACHE_CONTROL,
		http::HeaderValue::from_static(WEB_CACHE),
	);

	// The sign-out page relays the engine's line that ends the session
	if request.uri().path() == "/logout" {
		super::gate::set_cookie(&mut response, &super::cookies::end_session());
	}

	response
}

/// An answer, read to the end.
#[derive(Debug)]
pub(crate) struct Answer {
	pub status: StatusCode,
	pub headers: http::HeaderMap,
	pub body: String,
}

impl Answer {
	pub(crate) fn header(&self, name: &str) -> Option<&str> {
		self.headers.get(name).and_then(|value| value.to_str().ok())
	}

	pub(crate) fn location(&self) -> Option<&str> {
		self.header("location")
	}

	/// The `Set-Cookie` lines.
	pub(crate) fn cookies(&self) -> Vec<&str> {
		self.headers
			.get_all(header::SET_COOKIE)
			.iter()
			.filter_map(|value| value.to_str().ok())
			.collect()
	}

	/// The value a `Set-Cookie` line gives the cookie `name`.
	pub(crate) fn cookie(&self, name: &str) -> Option<&str> {
		self.cookies().into_iter().find_map(|line| {
			let (key, rest) = line.split_once('=')?;

			(key == name).then(|| rest.split(';').next().unwrap_or_default())
		})
	}

	pub(crate) fn json(&self) -> Value {
		serde_json::from_str(&self.body).unwrap_or_else(|error| panic!("{error}: {:?}", self.body))
	}

	/// What the stand-in for the web process saw, when the request got to it.
	pub(crate) fn seen(&self) -> Option<Value> {
		serde_json::from_str::<Value>(&self.body)
			.ok()
			.filter(|seen| seen.get("path").is_some())
	}
}

/// The gate with the engine's own routes and a stand-in for the web process behind it.
pub(crate) struct Site {
	pub bench: Bench,
	router: Router,
}

pub(crate) async fn site_with(options: Options) -> Site {
	site_with_routes(options, Router::new()).await
}

/// [`site_with`], with `extra` routes beside the engine's own, as a service would add them.
pub(crate) async fn site_with_routes(options: Options, extra: Router) -> Site {
	let bench = bench_with(options).await;
	let router = Router::new()
		.fallback(web)
		.merge(super::routes::routes(bench.auth.clone()))
		.merge(extra)
		.layer(axum::middleware::from_fn_with_state(
			bench.auth.clone(),
			super::gate,
		));

	Site { bench, router }
}

/// A `GET` as a browser on the site sends it.
pub(crate) fn get(path: &str) -> http::request::Builder {
	Request::get(path).header("host", HOST)
}

/// A `POST` as a page of the site sends it.
pub(crate) fn post(path: &str) -> http::request::Builder {
	Request::post(path)
		.header("host", HOST)
		.header("origin", ORIGIN)
}

/// A `POST` as the web process sends it to `/internal/…`.
pub(crate) fn internal(path: &str) -> http::request::Builder {
	Request::post(path)
		.header("x-octarr-engine", ENGINE_SECRET)
		.header("content-type", "application/json")
}

pub(crate) fn session_cookie(token: &str) -> String {
	format!("octarr_session={token}")
}

impl Site {
	/// Sends a request from `peer` through the gate.
	pub(crate) async fn send_from(&self, peer: &str, request: Request) -> Answer {
		use tower::ServiceExt as _;

		let mut request = request;
		request.extensions_mut().insert(Peer::new(ok(peer.parse())));

		let response = match self.router.clone().oneshot(request).await {
			Ok(response) => response,
			Err(never) => match never {},
		};
		let (parts, body) = response.into_parts();
		let bytes = ok(body.collect().await).to_bytes();

		Answer {
			status: parts.status,
			headers: parts.headers,
			body: String::from_utf8_lossy(&bytes).into_owned(),
		}
	}

	pub(crate) async fn send(&self, request: http::request::Builder) -> Answer {
		self.send_from("203.0.113.9", ok(request.body(Body::empty())))
			.await
	}

	pub(crate) async fn send_body(
		&self,
		request: http::request::Builder,
		body: impl Into<Body>,
	) -> Answer {
		self.send_from("203.0.113.9", ok(request.body(body.into())))
			.await
	}

	pub(crate) async fn send_json(&self, request: http::request::Builder, body: &Value) -> Answer {
		self.send_body(request, body.to_string()).await
	}
}
