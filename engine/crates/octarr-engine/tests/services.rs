//! The services and the apps through the real `octarr` binary: a config directory, mock apps in
//! this process, and a fake web process (this test binary run again, see `services_fake_child`).
//!
//! What it shows: the services turn on and off as the directory changes, without a restart; a
//! version with a problem is turned down and the running one stays; a panic stays with its
//! service; and no credential leaves the engine, whichever way one looks.

use std::convert::Infallible;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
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

const FAKE_CHILD: &str = "OCTARR_FAKE_SERVICES_CHILD";
const SETUP_CODE: &str = "the-setup-code";
const USERNAME: &str = "alex";
const PASSWORD: &str = "correct horse battery";
const TOKEN: &str = "0123456789abcdef0123456789abcdef";
/// Long enough for a poll of the directory and a reload, with room to spare.
const SETTLE: Duration = Duration::from_secs(20);

// ---------- the fake child ----------

type Body = Full<Bytes>;

fn text(status: StatusCode, body: impl Into<Bytes>) -> Response<Body> {
	let mut response = Response::new(Full::new(body.into()));
	*response.status_mut() = status;
	response
}

/// `POST /setup` hands the form to the engine as the real page does; `POST /mint` asks it for an
/// API token as the settings page does; `GET /env` answers with the child's environment; any
/// other page answers with its path.
async fn child_routes(request: Request<Incoming>) -> Result<Response<Body>, Infallible> {
	let path = request.uri().path().to_owned();

	Ok(match (request.method().as_str(), path.as_str()) {
		("POST", "/setup") => set_up(request).await,
		("POST", "/mint") => mint(request).await,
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

/// Asks the engine for a token that reads, for the signed-in owner, and answers with what it
/// said.
async fn mint(request: Request<Incoming>) -> Response<Body> {
	let engine = std::env::var("OCTARR_ENGINE_URL").unwrap_or_else(|e| panic!("{e}"));
	let secret = std::env::var("OCTARR_ENGINE_SECRET").unwrap_or_else(|e| panic!("{e}"));
	let mut ask = Request::post(format!("{engine}/internal/auth/tokens/create"))
		.header("x-octarr-engine", secret)
		.header("content-type", "application/json");

	if let Some(cookie) = request.headers().get("cookie") {
		ask = ask.header("cookie", cookie);
	}

	let (status, _, answered) = send(
		ask,
		json!({ "name": "command line", "scopes": ["read"] }).to_string(),
	)
	.await;

	text(status, answered)
}

/// The fake web process. It does nothing unless the engine started it.
#[test]
#[ignore = "run by the engine as its child"]
fn services_fake_child() {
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
		"octarr-services-test-{}-{}",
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
	settings: Vec<(String, String)>,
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
				// On the command line: the engine hands the child only what a runtime needs of
				// its own environment
				format!(
					"env {FAKE_CHILD}=1 '{}' services_fake_child --exact --ignored --nocapture --test-threads=1",
					exe.display()
				),
			),
			("OCTARR_WEB_DIR", dir.display().to_string()),
			("OCTARR_DATA_DIR", dir.join("data").display().to_string()),
			(
				"OCTARR_CONFIG_DIR",
				dir.join("config").display().to_string(),
			),
			("OCTARR_METRICS_TOKEN", TOKEN.to_owned()),
			("OCTARR_SETUP_TOKEN", SETUP_CODE.to_owned()),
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
		let process = octarr(&settings)
			.stdin(Stdio::null())
			.stdout(log.try_clone().unwrap_or_else(|e| panic!("{e}")))
			.stderr(log)
			.spawn()
			.unwrap_or_else(|e| panic!("{e}"));

		Self {
			process,
			port,
			dir,
			settings,
			session: None,
		}
	}

	fn url(&self, path: &str) -> String {
		format!("http://127.0.0.1:{}{path}", self.port)
	}

	fn output(&self) -> String {
		std::fs::read_to_string(self.dir.join("log")).unwrap_or_default()
	}

	fn config(&self, file: &str, text: &str) {
		std::fs::write(self.dir.join("config").join(file), text).unwrap_or_else(|e| panic!("{e}"));
	}

	fn remove(&self, file: &str) {
		std::fs::remove_file(self.dir.join("config").join(file)).unwrap_or_else(|e| panic!("{e}"));
	}

	/// Runs a command of the same binary with this engine's settings.
	fn run(&self, arguments: &[&str]) -> Output {
		octarr(&self.settings)
			.args(arguments)
			.output()
			.unwrap_or_else(|e| panic!("{e}"))
	}

	/// A `GET` from the browser that set up the account.
	async fn get(&self, path: &str) -> (StatusCode, HeaderMap, String) {
		let mut request = Request::get(self.url(path));

		if let Some(session) = &self.session {
			request = request.header("cookie", session);
		}

		send(request, String::new()).await
	}

	/// A `GET` of the engine's JSON, which must answer 200.
	async fn json(&self, path: &str) -> Value {
		let (status, _, body) = self.get(path).await;

		assert_eq!(status, StatusCode::OK, "{path}: {body}");
		serde_json::from_str(&body).unwrap_or_else(|e| panic!("{e}: {body}"))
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

	/// Asks for `path` until `holds` says yes.
	async fn until(&self, path: &str, holds: impl Fn(&Value) -> bool) -> Value {
		let started = Instant::now();

		loop {
			let answer = self.json(path).await;

			if holds(&answer) {
				return answer;
			}

			assert!(
				started.elapsed() < SETTLE,
				"{path} never got there: {answer}\n{}",
				self.output()
			);
			tokio::time::sleep(Duration::from_millis(100)).await;
		}
	}

	async fn metrics(&self) -> String {
		let (status, _, body) = send(
			Request::get(self.url("/metrics")).header("authorization", format!("Bearer {TOKEN}")),
			String::new(),
		)
		.await;

		assert_eq!(status, StatusCode::OK);
		body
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

fn octarr(settings: &[(String, String)]) -> Command {
	let mut command = Command::new(env!("CARGO_BIN_EXE_octarr"));
	command
		.env_clear()
		.env("PATH", std::env::var("PATH").unwrap_or_default())
		.envs(settings.iter().map(|(name, value)| (name, value)));
	command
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

fn services_by_id(answer: &Value) -> Vec<(String, bool)> {
	answer["services"]
		.as_array()
		.into_iter()
		.flatten()
		.map(|service| {
			(
				service["id"].as_str().unwrap_or_default().to_owned(),
				service["on"] == true,
			)
		})
		.collect()
}

fn on(answer: &Value, id: &str) -> bool {
	services_by_id(answer)
		.iter()
		.any(|(service, on)| service == id && *on)
}

// ---------- tests ----------

#[tokio::test]
async fn the_services_follow_the_config_directory_without_a_restart() {
	let sonarr =
		octarr_mocks::sonarr::start(octarr_mocks::sonarr::SonarrState::example("sonarr-key-1"))
			.await
			.unwrap_or_else(|e| panic!("{e}"));
	let qbittorrent = octarr_mocks::qbittorrent::start(
		octarr_mocks::qbittorrent::QBittorrentState::example("qbittorrent-key-1"),
	)
	.await
	.unwrap_or_else(|e| panic!("{e}"));
	let dir = scratch();
	let sonarr_file = app(
		"sonarr",
		"sonarr",
		&sonarr.url(),
		"key_env = \"SONARR_API_KEY\"",
	);
	let qbittorrent_file = app(
		"qbittorrent",
		"torrents",
		&qbittorrent.url(),
		"key_env = \"QBITTORRENT_API_KEY\"",
	);
	std::fs::write(dir.join("config/sonarr.toml"), &sonarr_file).unwrap_or_else(|e| panic!("{e}"));
	std::fs::write(dir.join("config/torrents.toml"), &qbittorrent_file)
		.unwrap_or_else(|e| panic!("{e}"));
	let mut engine = Engine::start(
		dir,
		&[
			("SONARR_API_KEY", "sonarr-key-1"),
			("QBITTORRENT_API_KEY", "qbittorrent-key-1"),
			("LATER_API_KEY", "later-key-1"),
			("OCTARR_HEALER_WEBHOOK_SECRET", WEBHOOK_SECRET),
		],
	);
	engine.until_ready().await;

	// Both on, in the navigation, and on Home
	let services = engine.json("/api/v1/core/services").await;
	assert_eq!(
		services_by_id(&services),
		[("healer".to_owned(), true), ("downloads".to_owned(), true)]
	);
	assert_eq!(
		services["navigation"],
		json!([
			{ "label": "Healer", "path": "/healer/", "order": 10 },
			{ "label": "Downloads", "path": "/downloads/", "order": 20 },
		])
	);
	let home = engine.json("/api/v1/core/home").await;
	assert_eq!(home["services"][0]["outcome"]["state"], "on", "{home}");
	assert_eq!(
		home["services"][0]["outcome"]["summary"]["headline"],
		"Watching 2 series and 0 movies"
	);
	assert_eq!(home["services"][1]["outcome"]["state"], "on", "{home}");
	assert_eq!(home["apps"]["total"], 2);

	// The first look at the apps happened at boot; a download client is looked at only while a
	// Downloads page needs it
	let apps = engine
		.until("/api/v1/core/apps", |apps| {
			apps["apps"].as_array().is_some_and(|apps| {
				apps.iter()
					.all(|app| app["health"]["checkedAt"].is_i64() || app["health"]["idle"] == true)
			})
		})
		.await;
	assert_eq!(apps["apps"][1]["health"]["onDemand"], true, "{apps}");
	assert_eq!(apps["apps"][0]["name"], "sonarr");
	assert_eq!(apps["apps"][0]["health"]["reachable"], true, "{apps}");
	assert_eq!(apps["apps"][0]["usedBy"], json!(["Healer"]));
	assert_eq!(apps["apps"][1]["usedBy"], json!(["Healer", "Downloads"]));
	assert_eq!(apps["missing"], json!([]));
	let metrics = engine.metrics().await;
	assert!(
		metrics.contains("octarr_app_up{app=\"sonarr\",kind=\"sonarr\"} 1\n"),
		"{metrics}"
	);
	assert!(metrics.contains("octarr_service_enabled{service=\"downloads\"} 1\n"));

	the_web_process_got_no_key(&engine).await;
	a_webhook_needs_its_secret_and_nothing_else(&engine).await;
	the_download_client_goes(&engine).await;
	a_version_with_a_problem_is_turned_down(&engine).await;

	// Fixed, with the download client back: on again, still without a restart
	engine.remove("broken.toml");
	engine.config("torrents.toml", &qbittorrent_file);
	engine
		.until("/api/v1/core/services", |services| {
			on(services, "downloads")
		})
		.await;
	let config = engine.json("/api/v1/core/config").await;
	assert!(config["rejected"].is_null(), "{config}");
	assert_eq!(config["files"], json!(["sonarr.toml", "torrents.toml"]));
	let (status, _, _) = engine.get("/api/v1/downloads/status").await;
	assert_eq!(status, StatusCode::OK);
	assert_eq!(engine.output().matches("[engine] listening on").count(), 1);
}

/// The secret an app's webhook carries in these tests.
const WEBHOOK_SECRET: &str = "an-invented-webhook-secret-for-the-front-door";

/// A webhook through the public front door, as an app sends it: its secret in its header, and
/// no session or token.
async fn a_webhook_needs_its_secret_and_nothing_else(engine: &Engine) {
	let post =
		|path: &str| Request::post(engine.url(path)).header("content-type", "application/json");
	let grab = r#"{"eventType":"Grab"}"#.to_owned();

	let (taken, _, answer) = send(
		post("/api/v1/healer/webhooks/sonarr").header("x-octarr-webhook-secret", WEBHOOK_SECRET),
		grab.clone(),
	)
	.await;
	assert_eq!(taken, StatusCode::ACCEPTED, "{answer}");
	assert_eq!(answer, r#"{"refresh":true}"#);

	// A token the gate would refuse is not looked at: the webhook's secret is what counts
	let (with_token, _, _) = send(
		post("/api/v1/healer/webhooks/sonarr")
			.header("x-octarr-webhook-secret", WEBHOOK_SECRET)
			.header("authorization", "Bearer act:a1.not-a-token")
			.header("origin", "https://elsewhere.invalid"),
		grab.clone(),
	)
	.await;
	assert_eq!(with_token, StatusCode::ACCEPTED);

	let (wrong, _, _) = send(
		post("/api/v1/healer/webhooks/sonarr").header("x-octarr-webhook-secret", "not-it"),
		grab.clone(),
	)
	.await;
	let (none, _, _) = send(post("/api/v1/healer/webhooks/sonarr"), grab.clone()).await;
	let (unknown, _, _) = send(
		post("/api/v1/healer/webhooks/nobody").header("x-octarr-webhook-secret", WEBHOOK_SECRET),
		grab.clone(),
	)
	.await;
	let (large, _, _) = send(
		post("/api/v1/healer/webhooks/sonarr").header("x-octarr-webhook-secret", WEBHOOK_SECRET),
		" ".repeat(64 * 1024 + 1),
	)
	.await;
	assert_eq!(
		(wrong, none, unknown, large),
		(
			StatusCode::UNAUTHORIZED,
			StatusCode::UNAUTHORIZED,
			StatusCode::NOT_FOUND,
			StatusCode::PAYLOAD_TOO_LARGE,
		)
	);

	// The gate opens a post to one app's webhook and nothing else: another method, a path
	// below it or another route of the healer meets the gate's usual rules. A read wants a
	// session; a post from no page of the site is refused before that
	for (request, refused, said) in [
		(
			Request::get(engine.url("/api/v1/healer/overview")),
			StatusCode::UNAUTHORIZED,
			"signed out",
		),
		(
			Request::get(engine.url("/api/v1/healer/webhooks/sonarr")),
			StatusCode::UNAUTHORIZED,
			"signed out",
		),
		(
			post("/api/v1/healer/webhooks/sonarr/extra"),
			StatusCode::FORBIDDEN,
			"Cross-site request refused",
		),
		(
			post("/api/v1/healer/webhooks/sonarr/"),
			StatusCode::FORBIDDEN,
			"Cross-site request refused",
		),
	] {
		let (status, _, body) = send(
			request.header("x-octarr-webhook-secret", WEBHOOK_SECRET),
			grab.clone(),
		)
		.await;
		assert_eq!(status, refused, "{body}");
		assert!(body.contains(said), "{body}");
	}
}

/// The web process got neither key, nor one no file names yet, and what a runtime needs.
async fn the_web_process_got_no_key(engine: &Engine) {
	let (_, _, environment) = engine.get("/env").await;
	assert!(environment.contains("OCTARR_ENGINE_URL="), "{environment}");
	assert!(
		environment.lines().any(|line| line.starts_with("PATH=")),
		"{environment}"
	);
	for withheld in [
		"SONARR_API_KEY",
		"QBITTORRENT_API_KEY",
		"LATER_API_KEY",
		"later-key-1",
	] {
		assert!(
			!environment.contains(withheld),
			"{withheld} in {environment}"
		);
	}
}

/// The download client goes: the downloads service is off everywhere, the healer is not.
async fn the_download_client_goes(engine: &Engine) {
	engine.remove("torrents.toml");
	let services = engine
		.until("/api/v1/core/services", |services| {
			!on(services, "downloads")
		})
		.await;
	assert!(on(&services, "healer"));
	assert_eq!(
		services["navigation"],
		json!([{ "label": "Healer", "path": "/healer/", "order": 10 }])
	);
	let (status, _, body) = engine.get("/api/v1/downloads/status").await;
	assert_eq!(status, StatusCode::NOT_FOUND);
	assert_eq!(
		serde_json::from_str::<Value>(&body).unwrap_or(Value::Null),
		json!({
			"error": "service_off",
			"service": "downloads",
			"message": "Downloads is off: no qBittorrent or Transmission app is configured.",
			"off": { "reason": "missing_apps", "missing": [["qbittorrent", "transmission"]] },
		})
	);
	let (status, headers, _) = engine.get("/downloads/").await;
	assert_eq!(status, StatusCode::SEE_OTHER);
	assert_eq!(
		headers
			.get("location")
			.and_then(|value| value.to_str().ok()),
		Some("/apps?service=downloads&missing=qbittorrent%2Ctransmission")
	);
	let (status, _, page) = engine.get("/healer/").await;
	assert_eq!((status, page.as_str()), (StatusCode::OK, "page /healer/"));
	let (status, _, _) = engine.get("/api/v1/healer/status").await;
	assert_eq!(status, StatusCode::OK);
	let apps = engine.json("/api/v1/core/apps").await;
	assert_eq!(apps["missing"][0]["service"], "downloads");
	assert_eq!(
		apps["missing"][0]["snippets"][0],
		"[[apps]]\nkind = \"qbittorrent\"\nname = \"qbittorrent\"\nurl = \"http://qbittorrent.example\"\nkey_env = \"QBITTORRENT_API_KEY\"\n"
	);
	let metrics = engine.metrics().await;
	assert!(metrics.contains("octarr_service_enabled{service=\"downloads\"} 0\n"));
	assert!(!metrics.contains("app=\"torrents\""), "{metrics}");
}

/// A version with a problem is turned down whole, and the running one stays.
async fn a_version_with_a_problem_is_turned_down(engine: &Engine) {
	let running = engine.json("/api/v1/core/config").await;
	engine.config(
		"broken.toml",
		"[[apps]]\nkind = \"plex\"\nname = \"plex\"\n",
	);
	let config = engine
		.until("/api/v1/core/config", |config| {
			!config["rejected"].is_null()
		})
		.await;
	assert_eq!(config["hash"], running["hash"]);
	assert_eq!(
		config["rejected"]["problems"],
		json!([
			"broken.toml: app \"plex\": kind \"plex\" is not one octarr knows: bazarr, flaresolverr, gluetun, jellyfin, ntfy, prowlarr, qbittorrent, radarr, seerr, sonarr, transmission",
			"broken.toml: app \"plex\": url is missing",
		])
	);
	assert!(on(&engine.json("/api/v1/core/services").await, "healer"));
	assert!(
		engine
			.metrics()
			.await
			.contains("octarr_config_reloads_total{outcome=\"rejected\"} 1\n")
	);
	assert_eq!(
		engine
			.output()
			.matches("app configuration rejected after a change in the config directory")
			.count(),
		1,
		"{}",
		engine.output()
	);
}

#[tokio::test]
async fn a_panic_in_a_route_stays_with_its_service() {
	let sonarr = octarr_mocks::sonarr::start(octarr_mocks::sonarr::SonarrState::example("key"))
		.await
		.unwrap_or_else(|e| panic!("{e}"));
	let dir = scratch();
	std::fs::write(
		dir.join("config/apps.toml"),
		app(
			"sonarr",
			"sonarr",
			&sonarr.url(),
			"key_env = \"SONARR_API_KEY\"",
		),
	)
	.unwrap_or_else(|e| panic!("{e}"));
	let mut engine = Engine::start(dir, &[("SONARR_API_KEY", "key")]);
	engine.until_ready().await;

	let (status, _, body) = engine.get("/api/v1/healer/panic").await;
	let (after, _, _) = engine.get("/api/v1/healer/status").await;
	let services = engine.json("/api/v1/core/services").await;

	assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
	assert_eq!(
		serde_json::from_str::<Value>(&body).unwrap_or(Value::Null)["error"],
		"service_failed"
	);
	assert_eq!(after, StatusCode::OK);
	assert!(on(&services, "healer"));
	assert!(
		engine
			.output()
			.contains("[engine] service healer panicked on GET /api/v1/healer/panic\n"),
		"{}",
		engine.output()
	);
	// Where it happened, and not what the panic said: that is written by whoever panicked
	assert!(
		engine.output().contains("[engine] a panic at "),
		"{}",
		engine.output()
	);
	assert!(
		!engine.output().contains("panics on purpose"),
		"{}",
		engine.output()
	);
	assert!(
		engine
			.metrics()
			.await
			.contains("octarr_service_panics_total{service=\"healer\",where=\"route\"} 1\n")
	);
}

#[tokio::test]
async fn what_an_app_says_of_itself_is_shown_with_care() {
	let mut state = octarr_mocks::sonarr::SonarrState::example("key");
	state.version = "4.0.15\u{1b}[2J<b>loud</b>".to_owned();
	let sonarr = octarr_mocks::sonarr::start(state)
		.await
		.unwrap_or_else(|e| panic!("{e}"));
	let dir = scratch();
	std::fs::write(
		dir.join("config/apps.toml"),
		format!(
			"{}{}",
			app(
				"sonarr",
				"sonarr",
				&sonarr.url(),
				"key_env = \"SONARR_API_KEY\"",
			),
			app(
				"flaresolverr",
				"solver",
				&format!("{}/solver/v1", sonarr.url()),
				""
			),
		),
	)
	.unwrap_or_else(|e| panic!("{e}"));
	let mut engine = Engine::start(dir, &[("SONARR_API_KEY", "key")]);
	engine.until_ready().await;

	let apps = engine
		.until("/api/v1/core/apps", |apps| {
			apps["apps"].as_array().is_some_and(|apps| {
				apps.iter()
					.all(|app| app["health"]["checkedAt"].is_i64() || app["health"]["idle"] == true)
			})
		})
		.await;
	let by_name = |name: &str| {
		apps["apps"]
			.as_array()
			.into_iter()
			.flatten()
			.find(|app| app["name"] == name)
			.cloned()
			.unwrap_or(Value::Null)
	};

	// The address without the path it is served under
	assert_eq!(by_name("solver")["url"], json!(sonarr.url()), "{apps}");
	assert_eq!(by_name("sonarr")["url"], json!(sonarr.url()), "{apps}");
	// A version that does not read like one is not shown at all
	assert_eq!(by_name("sonarr")["health"]["reachable"], true, "{apps}");
	assert!(by_name("sonarr")["health"]["version"].is_null(), "{apps}");
	assert!(!apps.to_string().contains("loud"), "{apps}");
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

fn assert_hidden(place: &str, text: &str, secrets: &[(&str, Option<&str>)]) {
	for (secret, user) in secrets {
		for form in forms(secret, *user) {
			assert!(!text.contains(&form), "{place} holds {form:?}:\n{text}");
		}
	}
}

/// A credential for every kind: the variable, the value, and the user that signs in with it.
/// Recognisable, and with characters that percent-encoding changes.
const SECRETS: [(&str, &str, Option<&str>); 11] = [
	("BAZARR_API_KEY", "Bazarr+Key/71a1", None),
	("GLUETUN_API_KEY", "Gluetun+Key/71a2", None),
	("JELLYFIN_API_KEY", "Jellyfin+Key/71a3", None),
	("NTFY_TOKEN", "tk_Ntfy+Token/71a4", None),
	("PROWLARR_API_KEY", "Prowlarr+Key/71a5", None),
	("QBITTORRENT_API_KEY", "QBit+Key/71a6", None),
	("RADARR_API_KEY", "Radarr+Key/71a7", None),
	("SEERR_API_KEY", "Seerr+Key/71a8", None),
	("SONARR_API_KEY", "Sonarr+Key/71a9", None),
	(
		"TRANSMISSION_PASSWORD",
		"Transmission+Pass/71b0",
		Some("octarr"),
	),
	("NTFY_PASSWORD", "Ntfy+Pass/71b1", Some("notifier")),
];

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
	mock!(
		"sonarr",
		sonarr::start(sonarr::SonarrState::example(key("SONARR_API_KEY")))
	);
	mock!(
		"transmission",
		transmission::start(transmission::TransmissionState::example(
			"octarr",
			key("TRANSMISSION_PASSWORD")
		))
	);
	let mut file = String::new();

	for (kind, url) in &urls {
		let credential = match *kind {
			"flaresolverr" => String::new(),
			"ntfy" => "key_env = \"NTFY_TOKEN\"".to_owned(),
			"transmission" => {
				"username = \"octarr\"\npassword_env = \"TRANSMISSION_PASSWORD\"".to_owned()
			}
			other => format!("key_env = \"{}_API_KEY\"", other.to_ascii_uppercase()),
		};
		let _ = writeln!(file, "{}", app(kind, kind, url, &credential));
	}

	// A second ntfy that signs in with a user and a password, on a server that is not there
	let _ = writeln!(
		file,
		"{}",
		app(
			"ntfy",
			"ntfy-login",
			"http://127.0.0.1:9",
			"username = \"notifier\"\npassword_env = \"NTFY_PASSWORD\""
		)
	);

	(kept, file)
}

#[tokio::test]
async fn no_credential_leaves_the_engine() {
	let (kept, file) = every_kind().await;
	let dir = scratch();
	std::fs::write(dir.join("config/apps.toml"), file).unwrap_or_else(|e| panic!("{e}"));
	let environment: Vec<(&str, &str)> = SECRETS
		.iter()
		.map(|(variable, secret, _)| (*variable, *secret))
		.collect();
	let hidden: Vec<(&str, Option<&str>)> = SECRETS
		.iter()
		.map(|(_, secret, user)| (*secret, *user))
		.collect();
	let mut engine = Engine::start(dir, &environment);
	engine.until_ready().await;

	// Every app was probed, or for a download client asked for the Downloads page, so every
	// credential was sent at least once
	engine
		.until("/api/v1/core/apps", |apps| {
			apps["apps"].as_array().is_some_and(|apps| {
				apps.len() == 12
					&& apps.iter().all(|app| {
						app["health"]["checkedAt"].is_i64() || app["health"]["onDemand"] == true
					})
			})
		})
		.await;
	let (listed, _, _) = engine.get("/api/v1/downloads/transfers").await;
	assert_eq!(listed, StatusCode::OK);
	engine
		.until("/api/v1/core/apps", |apps| {
			apps["apps"]
				.as_array()
				.is_some_and(|apps| apps.iter().all(|app| app["health"]["idle"] == false))
		})
		.await;
	// And a reload that changes nothing but the order of the files reads them all again
	engine.config("zz-empty.toml", "");
	engine
		.until("/api/v1/core/config", |config| {
			config["files"]
				.as_array()
				.is_some_and(|files| files.len() == 2)
		})
		.await;

	for path in [
		"/api/v1/core/apps",
		"/api/v1/core/services",
		"/api/v1/core/home",
		"/api/v1/core/config",
		"/api/v1/healer/status",
		"/api/v1/downloads/status",
		"/api/v1/downloads/transfers",
	] {
		let (status, _, body) = engine.get(path).await;

		assert_eq!(status, StatusCode::OK, "{path}");
		assert_hidden(path, &body, &hidden);
	}

	let checked = engine.run(&["config", "check"]);
	let printed = String::from_utf8_lossy(&checked.stdout).into_owned();
	assert!(checked.status.success(), "{checked:?}");
	assert!(
		printed.contains("sonarr (sonarr) at http://127.0.0.1:"),
		"{printed}"
	);
	assert!(
		printed.contains("key from SONARR_API_KEY (***)"),
		"{printed}"
	);
	assert_hidden("octarr config check", &printed, &hidden);
	assert_hidden(
		"octarr config check's errors",
		&String::from_utf8_lossy(&checked.stderr),
		&hidden,
	);

	let (_, _, child) = engine.get("/env").await;
	assert!(child.contains("OCTARR_ENGINE_URL="), "{child}");
	assert_hidden("the web process's environment", &child, &hidden);

	assert_hidden("/metrics", &engine.metrics().await, &hidden);
	assert_hidden("the log", &engine.output(), &hidden);
	drop(kept);
}

/// The command line asks the running engine with a token and nothing else: with every app's
/// credential in its environment, no command prints one, nor the token.
#[tokio::test]
async fn the_command_line_reads_a_running_engine_and_prints_no_secret() {
	let (kept, file) = every_kind().await;
	let dir = scratch();
	std::fs::write(dir.join("config/apps.toml"), file).unwrap_or_else(|e| panic!("{e}"));
	let environment: Vec<(&str, &str)> = SECRETS
		.iter()
		.map(|(variable, secret, _)| (*variable, *secret))
		.collect();
	let mut engine = Engine::start(dir, &environment);
	engine.until_ready().await;
	let (status, _, minted) = send(
		Request::post(engine.url("/mint"))
			.header("origin", format!("http://127.0.0.1:{}", engine.port))
			.header("cookie", engine.session.clone().unwrap_or_default()),
		String::new(),
	)
	.await;
	assert_eq!(status, StatusCode::OK, "{minted}");
	let token = serde_json::from_str::<Value>(&minted)
		.ok()
		.and_then(|answer| answer["token"].as_str().map(str::to_owned))
		.unwrap_or_else(|| panic!("no token: {minted}"));
	let mut hidden: Vec<(&str, Option<&str>)> = SECRETS
		.iter()
		.map(|(_, secret, user)| (*secret, *user))
		.collect();
	hidden.push((&token, None));
	let ask = |words: &[&str]| {
		octarr(&engine.settings)
			.args(words)
			.env("OCTARR_URL", engine.url(""))
			.env("OCTARR_TOKEN", &token)
			.output()
			.unwrap_or_else(|e| panic!("{e}"))
	};

	for words in [
		&["status"][..],
		&["status", "--json"],
		&["incidents"],
		&["decisions"],
		&["actions"],
		&["timeline"],
		&["timeline", "--json"],
		&["space"],
		&["space", "--json"],
	] {
		let ran = ask(words);
		let printed = String::from_utf8_lossy(&ran.stdout).into_owned();
		let said = String::from_utf8_lossy(&ran.stderr).into_owned();

		assert!(ran.status.success(), "{words:?}: {printed}{said}");
		assert!(!printed.is_empty(), "{words:?}");
		assert_hidden(&format!("octarr {words:?}"), &printed, &hidden);
		assert_hidden(&format!("octarr {words:?}'s errors"), &said, &hidden);
	}

	// A token the engine does not know is refused with its own exit code, and not repeated
	let refused = octarr(&engine.settings)
		.arg("status")
		.env("OCTARR_URL", engine.url(""))
		.env("OCTARR_TOKEN", "act:zz.a-token-nobody-made")
		.output()
		.unwrap_or_else(|e| panic!("{e}"));
	let said = String::from_utf8_lossy(&refused.stderr).into_owned();
	assert_eq!(refused.status.code(), Some(4), "{said}");
	assert!(!said.contains("a-token-nobody-made"), "{said}");
	assert_hidden("a refused command", &said, &hidden);
	drop(kept);
}

/// What the head says when there is no directory: no apps, every service off, and why.
#[tokio::test]
async fn without_a_config_directory_every_service_is_off_and_says_why() {
	let dir = scratch();
	std::fs::remove_dir_all(dir.join("config")).unwrap_or_else(|e| panic!("{e}"));
	let mut engine = Engine::start(dir.clone(), &[]);
	engine.until_ready().await;

	let services = engine.json("/api/v1/core/services").await;
	let config = engine.json("/api/v1/core/config").await;
	let home = engine.json("/api/v1/core/home").await;

	assert_eq!(
		services_by_id(&services),
		[
			("healer".to_owned(), false),
			("downloads".to_owned(), false)
		]
	);
	assert_eq!(services["navigation"], json!([]));
	assert_eq!(config["found"], false);
	assert_eq!(
		config["dir"],
		Value::String(dir.join("config").display().to_string())
	);
	assert_eq!(home["services"][0]["outcome"]["state"], "off");
	assert_eq!(
		home["services"][0]["link"],
		"/apps?service=healer&missing=radarr%2Csonarr"
	);
	assert!(Path::new(&dir).join("data").exists());
}
