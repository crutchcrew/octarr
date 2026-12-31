//! The healer's read routes through the real `octarr` binary, with a mock of every kind of app
//! and a credential for each: the incidents, one incident, the explanations and the completeness
//! report, as a signed-in reader and as a token with `read` alone, with their refusals, the
//! health routes and the metrics, and the engine's own log.
//!
//! What it shows: an agent whose token has the `read` scope alone gets every answer, and no
//! answer, header or log line holds a key, a password, a login, a token or a secret the engine was
//! given, in any form one could be encoded in.

use std::convert::Infallible;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE, URL_SAFE_NO_PAD};
use bytes::Bytes;
use http::{HeaderMap, Request, Response, StatusCode};
use http_body_util::{BodyExt as _, Full};
use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo};
use serde_json::{Value, json};

const FAKE_CHILD: &str = "OCTARR_FAKE_HEALER_READ_CHILD";
const SETUP_CODE: &str = "the-healer-read-setup-code";
const USERNAME: &str = "alex";
const PASSWORD: &str = "correct horse battery";
const METRICS_TOKEN: &str = "Metrics+Token/52c0aa1b9e77d4f3-long-enough";
const WEBHOOK_SECRET: &str = "Webhook+Secret/52c1-long-enough-for-the-check";
/// The login names the apps that sign in with a user are given. Neither is a word any answer
/// would say for another reason.
const TRANSMISSION_USER: &str = "tx-login-52c2";
const NTFY_USER: &str = "ntfy-login-52c3";
/// How long a step may take: a first pass reads every app.
const SETTLE: Duration = Duration::from_secs(90);

/// A credential for every kind: the variable, the value, and the user that signs in with it.
/// Recognisable, and with characters that percent-encoding changes.
const SECRETS: [(&str, &str, Option<&str>); 11] = [
	("BAZARR_API_KEY", "Bazarr+Key/52a1", None),
	("GLUETUN_API_KEY", "Gluetun+Key/52a2", None),
	("JELLYFIN_API_KEY", "Jellyfin+Key/52a3", None),
	("NTFY_TOKEN", "tk_Ntfy+Token/52a4", None),
	("PROWLARR_API_KEY", "Prowlarr+Key/52a5", None),
	("QBITTORRENT_API_KEY", "QBit+Key/52a6", None),
	("RADARR_API_KEY", "Radarr+Key/52a7", None),
	("SEERR_API_KEY", "Seerr+Key/52a8", None),
	("SONARR_API_KEY", "Sonarr+Key/52a9", None),
	(
		"TRANSMISSION_PASSWORD",
		"Transmission+Pass/52b0",
		Some(TRANSMISSION_USER),
	),
	("NTFY_PASSWORD", "Ntfy+Pass/52b1", Some(NTFY_USER)),
];

// ---------- the fake child ----------

type Body = Full<Bytes>;

fn text(status: StatusCode, body: impl Into<Bytes>) -> Response<Body> {
	let mut response = Response::new(Full::new(body.into()));
	*response.status_mut() = status;
	response
}

/// `POST /setup` hands the form to the engine as the real page does; `GET /env` answers with
/// the child's environment; any other page answers with its path.
async fn child_routes(request: Request<Incoming>) -> Result<Response<Body>, Infallible> {
	let path = request.uri().path().to_owned();

	Ok(match (request.method().as_str(), path.as_str()) {
		("POST", "/setup") => set_up(request).await,
		("GET", "/env") => {
			let mut lines: Vec<String> = std::env::vars()
				.map(|(name, value)| format!("{name}={value}"))
				.collect();
			lines.sort();
			text(StatusCode::OK, lines.join("\n"))
		}
		_ => text(StatusCode::OK, format!("page {path}")),
	})
}

async fn set_up(request: Request<Incoming>) -> Response<Body> {
	let (parts, body) = request.into_parts();
	let typed = body
		.collect()
		.await
		.map_or_else(|_| Bytes::new(), http_body_util::Collected::to_bytes);
	let sent: serde_json::Map<String, Value> = url::form_urlencoded::parse(&typed)
		.map(|(name, value)| (name.into_owned(), Value::String(value.into_owned())))
		.collect();
	let engine = std::env::var("OCTARR_ENGINE_URL").unwrap_or_else(|e| panic!("{e}"));
	let secret = std::env::var("OCTARR_ENGINE_SECRET").unwrap_or_else(|e| panic!("{e}"));
	let mut ask = Request::post(format!("{engine}/internal/auth/set-up"))
		.header("x-octarr-engine", secret)
		.header("content-type", "application/json");

	for name in [
		"cookie",
		"user-agent",
		"x-forwarded-for",
		"x-forwarded-proto",
	] {
		if let Some(value) = parts.headers.get(name) {
			ask = ask.header(name, value);
		}
	}

	let (_, _, answered) = send(ask, Value::Object(sent).to_string()).await;
	let answer: Value = serde_json::from_str(&answered).unwrap_or(Value::Null);
	let mut response = text(StatusCode::SEE_OTHER, "");

	for cookie in answer["setCookie"].as_array().into_iter().flatten() {
		if let Some(Ok(cookie)) = cookie.as_str().map(http::HeaderValue::from_str) {
			response
				.headers_mut()
				.append(http::header::SET_COOKIE, cookie);
		}
	}

	response
}

/// The fake web process. It does nothing unless the engine started it.
#[test]
#[ignore = "run by the engine as its child"]
fn healer_read_fake_child() {
	if std::env::var(FAKE_CHILD).is_err() {
		return;
	}

	let port: u16 = std::env::var("OCTARR_PORT")
		.ok()
		.and_then(|port| port.parse().ok())
		.unwrap_or_else(|| panic!("OCTARR_PORT"));
	let runtime = tokio::runtime::Runtime::new().unwrap_or_else(|e| panic!("{e}"));

	runtime.block_on(async move {
		let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
			.await
			.unwrap_or_else(|e| panic!("{e}"));
		let parent = std::os::unix::process::parent_id();

		// Gone with the engine, however it ended
		tokio::spawn(async move {
			loop {
				tokio::time::sleep(Duration::from_millis(200)).await;

				if std::os::unix::process::parent_id() != parent {
					std::process::exit(0);
				}
			}
		});

		let mut terminate =
			tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
				.unwrap_or_else(|e| panic!("{e}"));

		loop {
			tokio::select! {
				accepted = listener.accept() => {
					let Ok((stream, _)) = accepted else { continue };
					tokio::spawn(async move {
						let _ = hyper::server::conn::http1::Builder::new()
							.serve_connection(
								TokioIo::new(stream),
								hyper::service::service_fn(child_routes),
							)
							.await;
					});
				}
				_ = terminate.recv() => std::process::exit(0),
			}
		}
	});
}

// ---------- the engine under test ----------

fn scratch() -> PathBuf {
	static NEXT: AtomicU32 = AtomicU32::new(0);

	let dir = std::env::temp_dir().join(format!(
		"octarr-healer-read-test-{}-{}",
		std::process::id(),
		NEXT.fetch_add(1, Ordering::Relaxed)
	));
	let _ = std::fs::remove_dir_all(&dir);
	std::fs::create_dir_all(dir.join("config")).unwrap_or_else(|e| panic!("{e}"));
	dir
}

fn free_ports() -> (u16, u16) {
	let bind = || std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap_or_else(|e| panic!("{e}"));
	let (first, second) = (bind(), bind());
	let port = |listener: &std::net::TcpListener| {
		listener
			.local_addr()
			.unwrap_or_else(|e| panic!("{e}"))
			.port()
	};

	(port(&first), port(&second))
}

struct Engine {
	process: Child,
	port: u16,
	dir: PathBuf,
	session: Option<String>,
}

impl Engine {
	/// An engine reading `dir/config`, with `credentials` in its environment.
	fn start(dir: PathBuf, credentials: &[(&str, &str)]) -> Self {
		let (port, web_port) = free_ports();
		let exe = std::env::current_exe().unwrap_or_else(|e| panic!("{e}"));
		let mut settings: Vec<(String, String)> = [
			("OCTARR_HOST", "127.0.0.1".to_owned()),
			("OCTARR_PORT", port.to_string()),
			("OCTARR_WEB_PORT", web_port.to_string()),
			(
				"OCTARR_WEB_COMMAND",
				format!(
					"env {FAKE_CHILD}=1 '{}' healer_read_fake_child --exact --ignored --nocapture --test-threads=1",
					exe.display()
				),
			),
			("OCTARR_WEB_DIR", dir.display().to_string()),
			("OCTARR_DATA_DIR", dir.join("data").display().to_string()),
			(
				"OCTARR_CONFIG_DIR",
				dir.join("config").display().to_string(),
			),
			("OCTARR_METRICS_TOKEN", METRICS_TOKEN.to_owned()),
			("OCTARR_SETUP_TOKEN", SETUP_CODE.to_owned()),
			("OCTARR_HEALER_WEBHOOK_SECRET", WEBHOOK_SECRET.to_owned()),
		]
		.into_iter()
		.map(|(name, value)| (name.to_owned(), value))
		.collect();
		settings.extend(
			credentials
				.iter()
				.map(|(name, value)| ((*name).to_owned(), (*value).to_owned())),
		);

		let log = std::fs::OpenOptions::new()
			.create(true)
			.append(true)
			.open(dir.join("log"))
			.unwrap_or_else(|e| panic!("{e}"));
		let process = Command::new(env!("CARGO_BIN_EXE_octarr"))
			.env_clear()
			.env("PATH", std::env::var("PATH").unwrap_or_default())
			.envs(settings.iter().map(|(name, value)| (name, value)))
			.stdin(Stdio::null())
			.stdout(log.try_clone().unwrap_or_else(|e| panic!("{e}")))
			.stderr(log)
			.spawn()
			.unwrap_or_else(|e| panic!("{e}"));

		Self {
			process,
			port,
			dir,
			session: None,
		}
	}

	fn url(&self, path: &str) -> String {
		format!("http://127.0.0.1:{}{path}", self.port)
	}

	fn output(&self) -> String {
		std::fs::read_to_string(self.dir.join("log")).unwrap_or_default()
	}

	/// A `GET` from the browser that set up the account.
	async fn get(&self, path: &str) -> (StatusCode, HeaderMap, String) {
		let mut request = Request::get(self.url(path));

		if let Some(session) = &self.session {
			request = request.header("cookie", session);
		}

		send(request, String::new()).await
	}

	/// A `GET` with `token` and no cookie, as a script sends it.
	async fn with_token(&self, path: &str, token: &str) -> (StatusCode, HeaderMap, String) {
		send(
			Request::get(self.url(path)).header("authorization", format!("Bearer {token}")),
			String::new(),
		)
		.await
	}

	/// Waits for the web process, then sets up the account and keeps its session.
	async fn until_ready(&mut self) {
		let started = Instant::now();

		loop {
			let ready = tokio::time::timeout(
				Duration::from_secs(2),
				try_send(Request::get(self.url("/readyz")), String::new()),
			)
			.await;

			if matches!(ready, Ok(Some((StatusCode::OK, _, _)))) {
				break;
			}

			assert!(
				started.elapsed() < SETTLE,
				"never ready:\n{}",
				self.output()
			);
			tokio::time::sleep(Duration::from_millis(50)).await;
		}

		let form = url::form_urlencoded::Serializer::new(String::new())
			.append_pair("code", SETUP_CODE)
			.append_pair("username", USERNAME)
			.append_pair("password", PASSWORD)
			.finish();
		let (_, headers, body) = send(
			Request::post(self.url("/setup"))
				.header("origin", format!("http://127.0.0.1:{}", self.port))
				.header("content-type", "application/x-www-form-urlencoded"),
			form,
		)
		.await;

		self.session = headers
			.get_all("set-cookie")
			.iter()
			.filter_map(|value| value.to_str().ok())
			.filter_map(|line| line.split(';').next())
			.find(|pair| pair.starts_with("octarr_session=") && pair.len() > 15)
			.map(str::to_owned);
		assert!(
			self.session.is_some(),
			"no session: {body}\n{}",
			self.output()
		);
	}

	/// A token with `read` alone, made the way the tokens page makes one.
	async fn read_token(&self) -> String {
		let (_, _, environment) = self.get("/env").await;
		let secret = environment
			.lines()
			.find_map(|line| line.strip_prefix("OCTARR_ENGINE_SECRET="))
			.unwrap_or_else(|| panic!("no secret in the web process's environment"))
			.to_owned();
		let (status, _, body) = send(
			Request::post(self.url("/internal/auth/tokens/create"))
				.header("x-octarr-engine", secret)
				.header("content-type", "application/json")
				.header("cookie", self.session.clone().unwrap_or_default()),
			json!({ "name": "agent", "scopes": ["read"] }).to_string(),
		)
		.await;
		let made: Value = serde_json::from_str(&body).unwrap_or_else(|e| panic!("{e}: {body}"));

		assert_eq!(status, StatusCode::OK, "{body}");
		made["token"]
			.as_str()
			.unwrap_or_else(|| panic!("no token: {body}"))
			.to_owned()
	}

	/// Asks for `path` until `holds` says yes.
	async fn until(&self, path: &str, holds: impl Fn(&Value) -> bool) -> Value {
		let started = Instant::now();

		loop {
			let (status, _, body) = self.get(path).await;
			let answer: Value = serde_json::from_str(&body).unwrap_or(Value::Null);

			if status == StatusCode::OK && holds(&answer) {
				return answer;
			}

			assert!(
				started.elapsed() < SETTLE,
				"{path} never got there: {body}\n{}",
				self.output()
			);
			tokio::time::sleep(Duration::from_millis(250)).await;
		}
	}
}

impl Drop for Engine {
	fn drop(&mut self) {
		if matches!(self.process.try_wait(), Ok(None)) {
			let _ = Command::new("kill")
				.arg("-TERM")
				.arg(self.process.id().to_string())
				.status();
			let started = Instant::now();

			while matches!(self.process.try_wait(), Ok(None))
				&& started.elapsed() < Duration::from_secs(25)
			{
				std::thread::sleep(Duration::from_millis(20));
			}
		}

		let _ = self.process.kill();
		let _ = self.process.wait();
		let _ = std::fs::remove_dir_all(&self.dir);
	}
}

async fn send(request: http::request::Builder, body: String) -> (StatusCode, HeaderMap, String) {
	try_send(request, body)
		.await
		.unwrap_or_else(|| panic!("no answer"))
}

/// The answer, or `None` when nothing listens yet.
async fn try_send(
	request: http::request::Builder,
	body: String,
) -> Option<(StatusCode, HeaderMap, String)> {
	let client =
		hyper_util::client::legacy::Client::builder(TokioExecutor::new()).build_http::<Body>();
	let response = client
		.request(
			request
				.body(Full::new(Bytes::from(body)))
				.unwrap_or_else(|e| panic!("{e}")),
		)
		.await
		.ok()?;
	let (parts, body) = response.into_parts();
	let bytes = body
		.collect()
		.await
		.unwrap_or_else(|e| panic!("{e}"))
		.to_bytes();

	Some((
		parts.status,
		parts.headers,
		String::from_utf8_lossy(&bytes).into_owned(),
	))
}

/// The lines of a file of the config directory that declare one app.
fn app(kind: &str, name: &str, url: &str, credential: &str) -> String {
	format!("[[apps]]\nkind = \"{kind}\"\nname = \"{name}\"\nurl = \"{url}\"\n{credential}\n")
}

/// Every form a credential could leak in: as it is, percent-encoded, and in base64 with and
/// without padding, alone and as a Basic credential with its user.
fn forms(secret: &str, user: Option<&str>) -> Vec<String> {
	let mut forms = vec![
		secret.to_owned(),
		url::form_urlencoded::byte_serialize(secret.as_bytes()).collect(),
		STANDARD.encode(secret),
		URL_SAFE.encode(secret),
		URL_SAFE_NO_PAD.encode(secret),
	];

	if let Some(user) = user {
		forms.push(STANDARD.encode(format!("{user}:{secret}")));
	}

	forms
}

fn assert_hidden(place: &str, text: &str, secrets: &[(String, Option<&str>)]) {
	for (secret, user) in secrets {
		for form in forms(secret, *user) {
			assert!(!text.contains(&form), "{place} holds {form:?}:\n{text}");
		}
	}
}

/// The headers of an answer, one per line, to be searched like its body.
fn lines(headers: &HeaderMap) -> String {
	headers
		.iter()
		.map(|(name, value)| format!("{name}: {}", String::from_utf8_lossy(value.as_bytes())))
		.collect::<Vec<_>>()
		.join("\n")
}

/// A mock of every kind, kept running while the handles live, and a file of the config
/// directory that declares them all, and one more ntfy that signs in with a user.
async fn every_kind() -> (Vec<Box<dyn std::any::Any>>, String) {
	use octarr_mocks::{
		bazarr, flaresolverr, gluetun, jellyfin, ntfy, prowlarr, qbittorrent, radarr, seerr,
		sonarr, transmission,
	};

	let key = |name: &str| {
		SECRETS
			.iter()
			.find(|(variable, _, _)| *variable == name)
			.map_or("", |(_, secret, _)| *secret)
	};
	// The handles stay alive to the end: a mock stops when its handle goes
	let mut kept: Vec<Box<dyn std::any::Any>> = Vec::new();
	let mut urls: Vec<(&str, String)> = Vec::new();

	macro_rules! mock {
		($kind:literal, $start:expr) => {{
			let mock = $start.await.unwrap_or_else(|e| panic!("{e}"));
			urls.push(($kind, mock.url()));
			kept.push(Box::new(mock));
		}};
	}

	mock!(
		"bazarr",
		bazarr::start(bazarr::BazarrState::example(key("BAZARR_API_KEY")))
	);
	mock!(
		"flaresolverr",
		flaresolverr::start(flaresolverr::FlareSolverrState::example())
	);
	mock!(
		"gluetun",
		gluetun::start(gluetun::GluetunState::example(key("GLUETUN_API_KEY")))
	);
	mock!(
		"jellyfin",
		jellyfin::start(jellyfin::JellyfinState::example(key("JELLYFIN_API_KEY")))
	);
	mock!(
		"ntfy",
		ntfy::start(ntfy::NtfyState::example(key("NTFY_TOKEN")))
	);
	mock!(
		"prowlarr",
		prowlarr::start(prowlarr::ProwlarrState::example(key("PROWLARR_API_KEY")))
	);
	mock!(
		"qbittorrent",
		qbittorrent::start(qbittorrent::QBittorrentState::example(key(
			"QBITTORRENT_API_KEY"
		)))
	);
	mock!(
		"radarr",
		radarr::start(radarr::RadarrState::example(key("RADARR_API_KEY")))
	);
	mock!(
		"seerr",
		seerr::start(seerr::SeerrState::example(key("SEERR_API_KEY")))
	);
	// What an app sends is its own text and may hold anything: here, the key of another app and
	// a login, in the title of a show
	let mut library = sonarr::SonarrState::example(key("SONARR_API_KEY"));
	for series in &mut library.series {
		let title = series["title"].as_str().unwrap_or_default().to_owned();
		series["title"] = serde_json::json!(format!(
			"{title} {} {TRANSMISSION_USER}",
			key("QBITTORRENT_API_KEY")
		));
	}
	mock!("sonarr", sonarr::start(library));
	mock!(
		"transmission",
		transmission::start(transmission::TransmissionState::example(
			TRANSMISSION_USER,
			key("TRANSMISSION_PASSWORD")
		))
	);
	let mut file = String::new();

	for (kind, url) in &urls {
		let credential = match *kind {
			"flaresolverr" => String::new(),
			"ntfy" => "key_env = \"NTFY_TOKEN\"".to_owned(),
			"transmission" => format!(
				"username = \"{TRANSMISSION_USER}\"\npassword_env = \"TRANSMISSION_PASSWORD\""
			),
			other => format!("key_env = \"{}_API_KEY\"", other.to_ascii_uppercase()),
		};
		// An app's name is the owner's to choose, and nothing keeps it from being another app's
		// login: the Radarr is named after the ntfy login's user
		let name = if *kind == "radarr" { NTFY_USER } else { kind };
		let _ = writeln!(file, "{}", app(kind, name, url, &credential));
	}

	// A second ntfy that signs in with a user and a password, on a server that is not there
	let _ = writeln!(
		file,
		"{}",
		app(
			"ntfy",
			"ntfy-login",
			"http://127.0.0.1:9",
			&format!("username = \"{NTFY_USER}\"\npassword_env = \"NTFY_PASSWORD\"")
		)
	);

	(kept, file)
}

/// The secret of the variable `name`.
fn key_of(name: &str) -> &'static str {
	SECRETS
		.iter()
		.find(|(variable, _, _)| *variable == name)
		.map_or("", |(_, secret, _)| *secret)
}

// ---------- the test ----------

#[tokio::test]
#[expect(
	clippy::too_many_lines,
	reason = "One engine, every read route, then the log: each step needs the last"
)]
async fn no_read_route_of_the_healer_gives_away_a_credential() {
	let (kept, file) = every_kind().await;
	let dir = scratch();
	std::fs::write(dir.join("config/apps.toml"), file).unwrap_or_else(|e| panic!("{e}"));
	let environment: Vec<(&str, &str)> = SECRETS
		.iter()
		.map(|(variable, secret, _)| (*variable, *secret))
		.collect();
	let mut engine = Engine::start(dir, &environment);
	engine.until_ready().await;
	let token = engine.read_token().await;

	// What must never come back: every credential, the logins, the webhook's secret, the
	// metrics token and the read token itself
	let mut hidden: Vec<(String, Option<&str>)> = SECRETS
		.iter()
		.map(|(_, secret, user)| ((*secret).to_owned(), *user))
		.collect();
	hidden.extend(
		[
			TRANSMISSION_USER,
			NTFY_USER,
			WEBHOOK_SECRET,
			METRICS_TOKEN,
			token.as_str(),
		]
		.map(|secret| (secret.to_owned(), None)),
	);

	// A pass at once, as an app's webhook asks for one, and then the libraries are read
	let (asked, _, body) = send(
		Request::post(engine.url("/api/v1/healer/webhooks/sonarr"))
			.header("content-type", "application/json")
			.header("x-octarr-webhook-secret", WEBHOOK_SECRET),
		r#"{"eventType":"Grab"}"#.to_owned(),
	)
	.await;
	assert_eq!(asked, StatusCode::ACCEPTED, "{body}");
	engine
		.until("/api/v1/healer/overview", |overview| {
			overview["lastFullAt"].is_i64()
		})
		.await;

	// The keys the answers name, to ask for each in turn
	let (_, _, incidents) = engine
		.with_token("/api/v1/healer/incidents?status=all", &token)
		.await;
	let incidents: Value = serde_json::from_str(&incidents).unwrap_or(Value::Null);
	assert!(
		incidents["total"].as_i64().is_some_and(|total| total > 0),
		"the mocks' overdue items open an incident: {incidents}"
	);
	let (_, _, explained) = engine
		.with_token("/api/v1/healer/explain?q=Example", &token)
		.await;
	let explained: Value = serde_json::from_str(&explained).unwrap_or(Value::Null);
	assert!(
		explained["items"]
			.as_array()
			.is_some_and(|items| !items.is_empty()),
		"the mocks' libraries have something missing: {explained}"
	);
	// The titles held another app's key and a login, and come back with them scrubbed
	assert!(
		explained["items"]
			.as_array()
			.into_iter()
			.flatten()
			.any(|item| item["title"]
				.as_str()
				.is_some_and(|title| title.contains("[redacted]"))),
		"the titles come back scrubbed: {explained}"
	);
	let mut keys: Vec<String> = explained["items"]
		.as_array()
		.into_iter()
		.flatten()
		.filter_map(|item| item["key"].as_str())
		.map(|key| format!("/api/v1/healer/explain?key={}", encode(key)))
		.collect();
	keys.extend(
		incidents["incidents"]
			.as_array()
			.into_iter()
			.flatten()
			.filter_map(|incident| incident["key"].as_str())
			.map(|key| format!("/api/v1/healer/incidents/{}", encode(key))),
	);
	let series = explained["items"]
		.as_array()
		.into_iter()
		.flatten()
		.find_map(|item| item["seriesId"].as_i64())
		.unwrap_or_else(|| panic!("no series: {explained}"));

	let mut answered = vec![
		("/api/v1/healer/incidents".to_owned(), StatusCode::OK),
		(
			"/api/v1/healer/incidents?status=all".to_owned(),
			StatusCode::OK,
		),
		(
			"/api/v1/healer/incidents?stage=search&app=sonarr".to_owned(),
			StatusCode::OK,
		),
		(
			"/api/v1/healer/explain?q=Example".to_owned(),
			StatusCode::OK,
		),
		(
			"/api/v1/healer/explain?type=movie&q=Example".to_owned(),
			StatusCode::OK,
		),
		(
			format!("/api/v1/healer/explain?series={series}"),
			StatusCode::OK,
		),
		(
			format!("/api/v1/healer/explain?series={series}&season=1&episode=1"),
			StatusCode::OK,
		),
		("/api/v1/healer/completeness".to_owned(), StatusCode::OK),
		(
			"/api/v1/healer/completeness?q=Example&incomplete=1".to_owned(),
			StatusCode::OK,
		),
		(
			format!("/api/v1/healer/completeness?series={series}"),
			StatusCode::OK,
		),
		// A credential asked for is a search like any other, and is not echoed back
		(
			format!(
				"/api/v1/healer/explain?q={}",
				encode(key_of("PROWLARR_API_KEY"))
			),
			StatusCode::OK,
		),
		(
			format!(
				"/api/v1/healer/completeness?q={}",
				encode(key_of("QBITTORRENT_API_KEY"))
			),
			StatusCode::OK,
		),
		(
			format!(
				"/api/v1/healer/incidents?app={}",
				encode(key_of("SONARR_API_KEY"))
			),
			StatusCode::OK,
		),
		("/api/v1/healer/overview".to_owned(), StatusCode::OK),
		("/api/v1/healer/library".to_owned(), StatusCode::OK),
		("/api/v1/healer/content".to_owned(), StatusCode::OK),
		(
			"/api/v1/healer/content/sonarr/series/1".to_owned(),
			StatusCode::OK,
		),
		(
			format!("/api/v1/healer/content/{NTFY_USER}/movie/1"),
			StatusCode::OK,
		),
		(
			format!(
				"/api/v1/healer/content?q={}",
				encode(key_of("SONARR_API_KEY"))
			),
			StatusCode::OK,
		),
		("/api/v1/downloads/active".to_owned(), StatusCode::OK),
		(
			"/api/v1/healer/content/no-app/series/1".to_owned(),
			StatusCode::NOT_FOUND,
		),
		(
			"/api/v1/healer/poster/no-app/series/1".to_owned(),
			StatusCode::NOT_FOUND,
		),
		("/api/v1/healer/queue".to_owned(), StatusCode::OK),
		("/api/v1/healer/status".to_owned(), StatusCode::OK),
		// The refusals say why, and nothing more
		("/api/v1/healer/explain".to_owned(), StatusCode::BAD_REQUEST),
		(
			"/api/v1/healer/explain?key=apikey%3DSonarr%2BKey%2F52a9".to_owned(),
			StatusCode::BAD_REQUEST,
		),
		(
			"/api/v1/healer/incidents?cause=F-ZZ".to_owned(),
			StatusCode::BAD_REQUEST,
		),
		(
			"/api/v1/healer/incidents/no-such-incident".to_owned(),
			StatusCode::NOT_FOUND,
		),
		(
			"/api/v1/healer/no-such-route".to_owned(),
			StatusCode::NOT_FOUND,
		),
	];
	answered.extend(keys.into_iter().map(|path| (path, StatusCode::OK)));

	for (path, expected) in &answered {
		for (who, (status, headers, body)) in [
			("a session", engine.get(path).await),
			("a read token", engine.with_token(path, &token).await),
		] {
			assert_eq!(status, *expected, "{path} as {who}: {body}");
			assert_hidden(&format!("{path} as {who}"), &body, &hidden);
			assert_hidden(
				&format!("the headers of {path} as {who}"),
				&lines(&headers),
				&hidden,
			);
		}
	}

	// The healer's own list of its apps names the Radarr, and scrubs the login it is named after
	let (_, _, status) = engine.with_token("/api/v1/healer/status", &token).await;
	let status: Value = serde_json::from_str(&status).unwrap_or(Value::Null);
	assert!(
		status["apps"]
			.as_array()
			.into_iter()
			.flatten()
			.any(|app| app["kind"] == "radarr" && app["name"] == "[redacted]"),
		"{status}"
	);

	// A read token reads, and is refused anything else; a wrong one is refused outright
	let (refused, _, body) = send(
		Request::post(engine.url("/api/v1/healer/incidents"))
			.header("authorization", format!("Bearer {token}")),
		String::new(),
	)
	.await;
	assert_eq!(refused, StatusCode::FORBIDDEN, "{body}");
	assert_hidden("a write with a read token", &body, &hidden);
	let (unknown, _, body) = engine
		.with_token(
			"/api/v1/healer/incidents",
			"oct_0000000000000000_not-a-token",
		)
		.await;
	assert_eq!(unknown, StatusCode::UNAUTHORIZED, "{body}");
	assert_hidden("a token octarr does not know", &body, &hidden);

	// Health and metrics
	for path in ["/healthz", "/readyz"] {
		let (status, headers, body) = engine.get(path).await;
		assert_eq!(status, StatusCode::OK, "{path}");
		assert_hidden(path, &body, &hidden);
		assert_hidden(path, &lines(&headers), &hidden);
	}
	let (status, _, metrics) = send(
		Request::get(engine.url("/metrics"))
			.header("authorization", format!("Bearer {METRICS_TOKEN}")),
		String::new(),
	)
	.await;
	assert_eq!(status, StatusCode::OK);
	assert!(metrics.contains("octarr_healer_"), "{metrics}");
	// The metrics and the log are the operator's, not a reader's: they name each app by the
	// name its owner gave it, here the login the Radarr is named after. Every credential stays
	// hidden from them all the same
	let named: Vec<(String, Option<&str>)> = hidden
		.iter()
		.filter(|(secret, _)| secret != NTFY_USER)
		.cloned()
		.collect();
	assert_hidden("/metrics", &metrics, &named);

	// And the engine's log, every line of it, the web process's included
	let log = engine.output();
	assert!(log.contains("[engine] listening on"), "{log}");
	assert_hidden("the log", &log, &named);
	drop(kept);
}

/// A path segment or a query value, percent-encoded.
fn encode(text: &str) -> String {
	url::form_urlencoded::byte_serialize(text.as_bytes()).collect()
}
