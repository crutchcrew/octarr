//! The real `octarr` binary in front of a fake web process: this test binary itself, run again as
//! the child through `OCTARR_WEB_COMMAND` (see `fake_child`). Every engine gets two free loopback
//! ports and a directory of its own, and writes its log (the child's output included) to a file
//! there, so a test can read the lines in the order they were written.

use std::convert::Infallible;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Child, Command, Output, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{HeaderMap, Request, Response, StatusCode};
use http_body::Frame;
use http_body_util::BodyExt as _;
use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo};
use octarr_core::db::{Database, DbOptions, rusqlite};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::mpsc;

const FAKE_CHILD: &str = "OCTARR_FAKE_CHILD";
const TOKEN: &str = "0123456789abcdef0123456789abcdef";
const SETUP_CODE: &str = "the-setup-code";
const USERNAME: &str = "alex";
const PASSWORD: &str = "correct horse battery";
/// The app's limit on a request body, which the engine enforces too.
const MAX_BODY: usize = 256 * 1024;

/// Set by `/freeze`: from then on the fake child accepts connections but never answers, and
/// ignores SIGTERM, as a process whose event loop is stuck would.
static FROZEN: AtomicBool = AtomicBool::new(false);

/// How many bytes of the last `/upload` the fake child was handed, counted as they arrive: a body
/// the engine cuts off never ends, so there is no total to answer with.
static UPLOADED: AtomicUsize = AtomicUsize::new(0);

// ---------- bodies ----------

/// A body for both ends of a test: all at once, or chunk by chunk as a channel hands them over,
/// without a declared size.
enum TestBody {
	Whole(Option<Bytes>),
	Chunks(mpsc::UnboundedReceiver<Bytes>),
	/// The frames of another body, sent back as they arrive.
	Mirror(Incoming),
}

impl TestBody {
	fn empty() -> Self {
		Self::Whole(None)
	}

	fn whole(bytes: impl Into<Bytes>) -> Self {
		Self::Whole(Some(bytes.into()))
	}

	fn chunks() -> (mpsc::UnboundedSender<Bytes>, Self) {
		let (sender, receiver) = mpsc::unbounded_channel();

		(sender, Self::Chunks(receiver))
	}
}

impl http_body::Body for TestBody {
	type Data = Bytes;
	type Error = Infallible;

	fn poll_frame(
		mut self: Pin<&mut Self>,
		context: &mut Context<'_>,
	) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
		match &mut *self {
			Self::Whole(bytes) => Poll::Ready(bytes.take().map(|bytes| Ok(Frame::data(bytes)))),
			Self::Chunks(receiver) => receiver
				.poll_recv(context)
				.map(|chunk| chunk.map(|chunk| Ok(Frame::data(chunk)))),
			Self::Mirror(incoming) => Pin::new(incoming)
				.poll_frame(context)
				.map(|frame| frame.and_then(Result::ok).map(Ok)),
		}
	}

	fn is_end_stream(&self) -> bool {
		matches!(self, Self::Whole(None))
	}

	fn size_hint(&self) -> http_body::SizeHint {
		match self {
			Self::Whole(bytes) => http_body::SizeHint::with_exact(
				bytes.as_ref().map_or(0, |bytes| bytes.len() as u64),
			),
			Self::Chunks(_) | Self::Mirror(_) => http_body::SizeHint::default(),
		}
	}
}

// ---------- the fake child ----------

/// A page that says which nonce it was handed, under a policy of its own that would let anything
/// run.
fn page_of_its_own_policy(request: &Request<Incoming>) -> Response<TestBody> {
	let nonce = request
		.headers()
		.get("x-octarr-nonce")
		.and_then(|value| value.to_str().ok())
		.unwrap_or_default()
		.to_owned();
	let mut response = Response::new(TestBody::whole(nonce));
	let headers = response.headers_mut();
	headers.insert(
		http::header::CONTENT_TYPE,
		http::HeaderValue::from_static("text/html; charset=utf-8"),
	);
	headers.insert(
		"content-security-policy",
		http::HeaderValue::from_static("script-src * 'unsafe-inline' 'unsafe-eval'"),
	);
	headers.insert(
		"content-security-policy-report-only",
		http::HeaderValue::from_static("default-src 'none'"),
	);
	response
}

async fn child_routes(request: Request<Incoming>) -> Result<Response<TestBody>, Infallible> {
	let path = request.uri().path().to_owned();
	let mut response = Response::new(TestBody::empty());

	if FROZEN.load(Ordering::SeqCst) {
		std::future::pending::<()>().await;
	}

	// The pages with a form hand what was typed to the engine, as the real ones do
	let relayed: Option<(&str, &[&str])> = match (request.method().as_str(), path.as_str()) {
		("POST", "/setup") => Some(("set-up", &["code", "username", "password"])),
		("POST", "/login") => Some(("sign-in", &["username", "password"])),
		("POST", "/settings/password") => Some(("change-password", &["current", "next"])),
		("POST", "/logout") => Some(("sign-out", &[])),
		("GET", "/settings/passkeys") => Some(("passkeys", &[])),
		_ => None,
	};

	if let Some((route, fields)) = relayed {
		return Ok(relay(request, route, fields).await);
	}

	// What a development server does under these names: any file it can read, by its place on the
	// disk or under the directory it runs in, to whoever asks
	let named = path
		.strip_prefix("/@fs")
		.or_else(|| path.strip_prefix("/@id/"))
		.or_else(|| {
			path.strip_prefix("/")
				.filter(|file| file.starts_with("node_modules/") || file.starts_with("src/"))
		});

	if let Some(file) = named {
		match std::fs::read(file) {
			Ok(bytes) => *response.body_mut() = TestBody::whole(bytes),
			Err(_) => *response.status_mut() = StatusCode::NOT_FOUND,
		}

		return Ok(response);
	}

	match path.as_str() {
		"/healthz" => *response.body_mut() = TestBody::whole("ok\n"),
		"/pid" => *response.body_mut() = TestBody::whole(std::process::id().to_string()),
		"/hang" => std::future::pending::<()>().await,
		"/exit" => std::process::exit(3),
		"/freeze" => {
			FROZEN.store(true, Ordering::SeqCst);
			*response.body_mut() = TestBody::whole("frozen");
		}
		// The two pages a signed-out visitor gets say what reached them too
		"/echo" | "/login" | "/setup" => {
			let mut text = format!("{} {}\n", request.method(), request.uri());

			for (name, value) in request.headers() {
				let _ = writeln!(text, "{name}: {}", value.to_str().unwrap_or("?"));
			}

			*response.body_mut() = TestBody::whole(text);
		}
		"/env" => {
			let mut settings: Vec<String> = std::env::vars()
				.filter(|(name, _)| name.starts_with("OCTARR_"))
				.map(|(name, value)| format!("{name}={value}\n"))
				.collect();
			settings.sort();
			*response.body_mut() = TestBody::whole(settings.concat());
		}
		"/cookies" => {
			for cookie in ["a=1; Path=/", "b=2; Path=/; HttpOnly"] {
				response.headers_mut().append(
					http::header::SET_COOKIE,
					http::HeaderValue::from_static(cookie),
				);
			}

			response.headers_mut().insert(
				"x-frame-options",
				http::HeaderValue::from_static("SAMEORIGIN"),
			);
		}
		"/page" => return Ok(page_of_its_own_policy(&request)),
		"/stream" => {
			// One chunk now, the next after a second: the client must see the first before the
			// second exists
			let (sender, body) = TestBody::chunks();
			tokio::spawn(async move {
				let _ = sender.send(Bytes::from_static(b"first;"));
				tokio::time::sleep(Duration::from_secs(1)).await;
				let _ = sender.send(Bytes::from_static(b"second"));
			});
			*response.body_mut() = body;
		}
		"/mirror" => *response.body_mut() = TestBody::Mirror(request.into_body()),
		"/upload" => {
			let mut body = request.into_body();
			UPLOADED.store(0, Ordering::SeqCst);

			while let Some(Ok(frame)) = body.frame().await {
				UPLOADED.fetch_add(frame.data_ref().map_or(0, Bytes::len), Ordering::SeqCst);
			}

			let total = UPLOADED.load(Ordering::SeqCst);
			*response.body_mut() = TestBody::whole(total.to_string());
		}
		"/received" => {
			let received = UPLOADED.load(Ordering::SeqCst);
			*response.body_mut() = TestBody::whole(received.to_string());
		}
		_ => {
			*response.status_mut() = StatusCode::NOT_FOUND;
			*response.body_mut() = TestBody::whole("no such page\n");
		}
	}

	Ok(response)
}

/// What a page of the app does with a form: asks the engine at `/internal/auth/<route>`, with the
/// secret and what the engine said about the visitor, and relays the answer: the cookies, then
/// the way on, or the status and the words of a refusal.
async fn relay(request: Request<Incoming>, route: &str, fields: &[&str]) -> Response<TestBody> {
	let (parts, body) = request.into_parts();
	let typed = body
		.collect()
		.await
		.map_or_else(|_| Bytes::new(), http_body_util::Collected::to_bytes);
	let next = url::form_urlencoded::parse(parts.uri.query().unwrap_or_default().as_bytes())
		.find(|(name, _)| name == "next");
	let sent: serde_json::Map<String, Value> = url::form_urlencoded::parse(&typed)
		.filter(|(name, _)| fields.contains(&name.as_ref()))
		.chain(next)
		.map(|(name, value)| (name.into_owned(), Value::String(value.into_owned())))
		.collect();

	let engine = std::env::var("OCTARR_ENGINE_URL").unwrap_or_else(|e| panic!("{e}"));
	let secret = std::env::var("OCTARR_ENGINE_SECRET").unwrap_or_else(|e| panic!("{e}"));
	let mut ask = Request::post(format!("{engine}/internal/auth/{route}"))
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

	let (_, _, answered) = send(
		&client(),
		ask,
		TestBody::whole(Value::Object(sent).to_string()),
	)
	.await;
	let answer: Value =
		serde_json::from_str(&answered).unwrap_or_else(|e| panic!("{e}: {answered}"));
	let mut response = Response::new(TestBody::empty());

	for cookie in answer["setCookie"].as_array().into_iter().flatten() {
		if let Some(Ok(cookie)) = cookie.as_str().map(http::HeaderValue::from_str) {
			response
				.headers_mut()
				.append(http::header::SET_COOKIE, cookie);
		}
	}

	if answer["ok"] == true {
		match answer["location"].as_str().map(http::HeaderValue::from_str) {
			Some(Ok(location)) => {
				*response.status_mut() = StatusCode::SEE_OTHER;
				response
					.headers_mut()
					.insert(http::header::LOCATION, location);
			}
			_ => *response.body_mut() = TestBody::whole(answered),
		}
	} else {
		let status = answer["status"]
			.as_u64()
			.and_then(|status| u16::try_from(status).ok())
			.and_then(|status| StatusCode::from_u16(status).ok());

		*response.status_mut() = status.unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
		*response.body_mut() =
			TestBody::whole(answer["message"].as_str().unwrap_or_default().to_owned());
	}

	response
}

/// The fake web process. It does nothing unless the engine started it (`OCTARR_FAKE_CHILD`).
#[test]
#[ignore = "run by the engine as its child"]
fn fake_child() {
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
		eprintln!("fake-child: listening on {port}");

		// Exit with the engine if it is killed outright, as a failed test might leave it
		let parent = std::os::unix::process::parent_id();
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
				_ = terminate.recv() => {
					if FROZEN.load(Ordering::SeqCst) {
						eprintln!("fake-child: SIGTERM, ignored while frozen");
						continue;
					}

					eprintln!("fake-child: SIGTERM");
					std::process::exit(0);
				}
			}
		}
	});
}

/// The fake child's own command line.
fn fake_child_command() -> String {
	let exe = std::env::current_exe().unwrap_or_else(|e| panic!("{e}"));

	// On the command line: the engine hands the child only what a runtime needs of its own
	// environment
	format!(
		"env {FAKE_CHILD}=1 '{}' fake_child --exact --ignored --nocapture --test-threads=1",
		exe.display()
	)
}

// ---------- the engine under test ----------

/// A directory of one engine's own, under the system's temporary directory.
fn scratch() -> PathBuf {
	static NEXT: AtomicU32 = AtomicU32::new(0);

	let dir = std::env::temp_dir().join(format!(
		"octarr-engine-test-{}-{}",
		std::process::id(),
		NEXT.fetch_add(1, Ordering::Relaxed)
	));
	let _ = std::fs::remove_dir_all(&dir);
	std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
	dir
}

/// Two loopback ports nothing listens on: both are bound at once, so they differ, then let go.
fn free_ports() -> (u16, u16) {
	let bind = || std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap_or_else(|e| panic!("{e}"));
	let port = |listener: &std::net::TcpListener| {
		listener
			.local_addr()
			.unwrap_or_else(|e| panic!("{e}"))
			.port()
	};
	let (first, second) = (bind(), bind());

	(port(&first), port(&second))
}

/// The `octarr` binary with nothing in its environment but `PATH` and `settings`.
fn octarr(settings: &[(&str, String)]) -> Command {
	let mut command = Command::new(env!("CARGO_BIN_EXE_octarr"));
	command
		.env_clear()
		.env("PATH", std::env::var("PATH").unwrap_or_default())
		.envs(settings.iter().map(|(name, value)| (name, value)));
	command
}

struct Engine {
	process: Child,
	port: u16,
	web_port: u16,
	dir: PathBuf,
	settings: Vec<(&'static str, String)>,
	/// Whether its directory outlives it, for a test that looks at what the engine left.
	kept: bool,
	session: OnceLock<String>,
}

impl Engine {
	/// Starts an engine with `extra` settings on top of its own, running `command` as the web
	/// process (the fake child when `None`).
	fn start(extra: &[(&'static str, &str)], command: Option<String>) -> Self {
		Self::start_in(scratch(), extra, command)
	}

	/// The same in a directory the test has prepared: the engine's data is in its `data`.
	fn start_in(dir: PathBuf, extra: &[(&'static str, &str)], command: Option<String>) -> Self {
		Self::launch(dir, extra, command, &[])
	}

	/// `octarr dev` in a directory the test has prepared, the fake child as its development
	/// server.
	fn start_dev(dir: PathBuf, extra: &[(&'static str, &str)]) -> Self {
		Self::launch(dir, extra, None, &["dev"])
	}

	fn launch(
		dir: PathBuf,
		extra: &[(&'static str, &str)],
		command: Option<String>,
		arguments: &[&str],
	) -> Self {
		let (port, web_port) = free_ports();
		let mut settings = vec![
			("OCTARR_HOST", "127.0.0.1".to_owned()),
			("OCTARR_PORT", port.to_string()),
			("OCTARR_WEB_PORT", web_port.to_string()),
			(
				"OCTARR_WEB_COMMAND",
				command.unwrap_or_else(fake_child_command),
			),
			("OCTARR_WEB_DIR", dir.display().to_string()),
			("OCTARR_DATA_DIR", dir.join("data").display().to_string()),
			// The tests read the metrics, which are there only with a token
			("OCTARR_METRICS_TOKEN", TOKEN.to_owned()),
			("OCTARR_SETUP_TOKEN", SETUP_CODE.to_owned()),
		];

		for (name, value) in extra {
			settings.retain(|(set, _)| set != name);
			settings.push((name, (*value).to_owned()));
		}

		// One file for stdout and stderr, the child's included, appended to in the order written
		let log = std::fs::OpenOptions::new()
			.create(true)
			.append(true)
			.open(dir.join("log"))
			.unwrap_or_else(|e| panic!("{e}"));
		let process = octarr(&settings)
			.args(arguments)
			.stdin(Stdio::null())
			.stdout(log.try_clone().unwrap_or_else(|e| panic!("{e}")))
			.stderr(log)
			.spawn()
			.unwrap_or_else(|e| panic!("{e}"));

		Self {
			process,
			port,
			web_port,
			dir,
			settings,
			kept: false,
			session: OnceLock::new(),
		}
	}

	/// Leaves the engine's directory in place when the engine is gone; the test removes it.
	fn keep(mut self) -> Self {
		self.kept = true;
		self
	}

	fn url(&self, path: &str) -> String {
		format!("http://127.0.0.1:{}{path}", self.port)
	}

	/// What a page of this engine names as its origin.
	fn origin(&self) -> String {
		self.settings
			.iter()
			.find(|(name, _)| *name == "OCTARR_PUBLIC_ORIGIN")
			.map_or_else(
				|| format!("http://127.0.0.1:{}", self.port),
				|(_, origin)| origin.clone(),
			)
	}

	/// The `Cookie` line of the account `until_ready` set up, once it has.
	fn session(&self) -> Option<&str> {
		self.session.get().map(String::as_str)
	}

	fn signed_in(&self, request: http::request::Builder) -> http::request::Builder {
		match self.session() {
			Some(session) => request.header("cookie", session),
			None => request,
		}
	}

	/// A `GET` from the browser `until_ready` signed in.
	fn get(&self, path: &str) -> http::request::Builder {
		self.signed_in(Request::get(self.url(path)))
	}

	/// A `POST` from a page of the engine, in the browser `until_ready` signed in.
	fn post(&self, path: &str) -> http::request::Builder {
		self.signed_in(self.anonymous_post(path))
	}

	/// A `POST` from a page of the engine, in a browser with no cookies.
	fn anonymous_post(&self, path: &str) -> http::request::Builder {
		Request::post(self.url(path)).header("origin", self.origin())
	}

	fn signal(&self, signal: &str) {
		kill(signal, self.process.id());
	}

	/// Everything the engine and its child have printed so far.
	fn output(&self) -> String {
		std::fs::read_to_string(self.dir.join("log")).unwrap_or_default()
	}

	fn is_running(&mut self) -> bool {
		matches!(self.process.try_wait(), Ok(None))
	}

	/// Runs a command of the same binary with this engine's settings, to its end.
	fn run(&self, arguments: &[&str]) -> Output {
		octarr(&self.settings)
			.args(arguments)
			.output()
			.unwrap_or_else(|e| panic!("{e}"))
	}

	/// Waits for the exit; returns the code and the whole log.
	fn wait(mut self, deadline: Duration) -> (Option<i32>, String) {
		let started = Instant::now();

		loop {
			if let Ok(Some(status)) = self.process.try_wait() {
				return (status.code(), self.output());
			}

			assert!(
				started.elapsed() < deadline,
				"the engine did not exit in {deadline:?}:\n{}",
				self.output()
			);
			std::thread::sleep(Duration::from_millis(20));
		}
	}
}

impl Drop for Engine {
	/// SIGTERM first, so the engine stops its child, which runs in a process group of its own and
	/// would outlive a killed engine.
	fn drop(&mut self) {
		if self.is_running() {
			self.signal("TERM");
			let started = Instant::now();

			while self.is_running() && started.elapsed() < Duration::from_secs(25) {
				std::thread::sleep(Duration::from_millis(20));
			}
		}

		let _ = self.process.kill();
		let _ = self.process.wait();

		if !self.kept {
			let _ = std::fs::remove_dir_all(&self.dir);
		}
	}
}

fn kill(signal: &str, pid: u32) {
	let status = Command::new("kill")
		.arg(format!("-{signal}"))
		.arg(pid.to_string())
		.status();

	assert!(
		status.is_ok_and(|status| status.success()),
		"kill -{signal} {pid}"
	);
}

// ---------- the client ----------

type Client = hyper_util::client::legacy::Client<
	hyper_util::client::legacy::connect::HttpConnector,
	TestBody,
>;

fn client() -> Client {
	hyper_util::client::legacy::Client::builder(TokioExecutor::new()).build_http()
}

type Answer = (StatusCode, HeaderMap, String);

async fn send(client: &Client, request: http::request::Builder, body: TestBody) -> Answer {
	let response = client
		.request(request.body(body).unwrap_or_else(|e| panic!("{e}")))
		.await
		.unwrap_or_else(|e| panic!("{e}"));
	let (parts, body) = response.into_parts();
	let bytes = body
		.collect()
		.await
		.unwrap_or_else(|e| panic!("{e}"))
		.to_bytes();

	(
		parts.status,
		parts.headers,
		String::from_utf8_lossy(&bytes).into_owned(),
	)
}

/// A `GET` of the engine as [`Engine::get`] sends it.
async fn get(client: &Client, engine: &Engine, path: &str) -> Answer {
	send(client, engine.get(path), TestBody::empty()).await
}

/// A form's fields as a browser posts them.
fn form(fields: &[(&str, &str)]) -> TestBody {
	let mut encoded = url::form_urlencoded::Serializer::new(String::new());

	for (name, value) in fields {
		encoded.append_pair(name, value);
	}

	TestBody::whole(encoded.finish())
}

/// The `Cookie` line for the session an answer opened.
fn session_of(headers: &HeaderMap) -> Option<String> {
	headers
		.get_all("set-cookie")
		.iter()
		.filter_map(|value| value.to_str().ok())
		.filter_map(|line| line.split(';').next())
		.find(|pair| pair.starts_with("octarr_session=") && pair.len() > "octarr_session=".len())
		.map(str::to_owned)
}

/// Signs in through the sign-in page, as `username` from this machine. The answer as it came.
async fn sign_in(client: &Client, engine: &Engine, username: &str, password: &str) -> Answer {
	send(
		client,
		engine.anonymous_post("/login"),
		form(&[("username", username), ("password", password)]),
	)
	.await
}

/// Waits until the web process answers, then makes sure the browser of [`Engine::get`] is signed
/// in: sets up the first account, or signs in to the one an earlier engine left in the directory.
async fn until_ready(client: &Client, engine: &Engine) {
	until_up(client, engine).await;

	if engine.session().is_some() {
		return;
	}

	let (status, headers, body) = send(
		client,
		engine.anonymous_post("/setup"),
		form(&[
			("code", SETUP_CODE),
			("username", USERNAME),
			("password", PASSWORD),
		]),
	)
	.await;
	let session = match session_of(&headers) {
		Some(session) => session,
		// Sent away from `/setup`: the account is there already
		None if header(&headers, "location") == Some("/login") => {
			let (_, headers, body) = sign_in(client, engine, USERNAME, PASSWORD).await;

			session_of(&headers).unwrap_or_else(|| panic!("not signed in: {body}"))
		}
		None => panic!("no account: {status} {body}\n{}", engine.output()),
	};

	let _ = engine.session.set(session);
}

/// Asks for `/readyz` until the engine says the web process answers.
async fn until_up(client: &Client, engine: &Engine) {
	let started = Instant::now();

	loop {
		let asked = tokio::time::timeout(
			Duration::from_secs(2),
			client.request(
				engine
					.get("/readyz")
					.body(TestBody::empty())
					.unwrap_or_else(|e| panic!("{e}")),
			),
		)
		.await;

		if let Ok(Ok(response)) = asked
			&& response.status() == StatusCode::OK
		{
			return;
		}

		assert!(
			started.elapsed() < Duration::from_secs(20),
			"the web process never became ready:\n{}",
			engine.output()
		);
		tokio::time::sleep(Duration::from_millis(50)).await;
	}
}

/// Asks for `/healthz` until the engine is listening; its answer's status.
async fn until_listening(client: &Client, engine: &Engine) -> StatusCode {
	let started = Instant::now();

	loop {
		let asked = tokio::time::timeout(
			Duration::from_secs(1),
			client.request(
				engine
					.get("/healthz")
					.body(TestBody::empty())
					.unwrap_or_else(|e| panic!("{e}")),
			),
		)
		.await;

		if let Ok(Ok(response)) = asked {
			return response.status();
		}

		assert!(
			started.elapsed() < Duration::from_secs(10),
			"the engine never listened:\n{}",
			engine.output()
		);
		tokio::time::sleep(Duration::from_millis(20)).await;
	}
}

/// `/metrics`, asked for with the token every engine here is given.
async fn scrape(client: &Client, engine: &Engine) -> String {
	let (status, _, body) = send(
		client,
		engine
			.get("/metrics")
			.header("authorization", format!("Bearer {TOKEN}")),
		TestBody::empty(),
	)
	.await;

	assert_eq!(status, StatusCode::OK, "{body}");
	body
}

/// Waits until `line` is in the engine's log.
async fn until_logged(engine: &Engine, line: &str) {
	let started = Instant::now();

	while !engine.output().contains(line) {
		assert!(
			started.elapsed() < Duration::from_secs(15),
			"no {line:?} in:\n{}",
			engine.output()
		);
		tokio::time::sleep(Duration::from_millis(10)).await;
	}
}

/// Whether a process with this id exists.
fn alive(pid: u32) -> bool {
	Command::new("kill")
		.arg("-0")
		.arg(pid.to_string())
		.stderr(Stdio::null())
		.status()
		.is_ok_and(|status| status.success())
}

/// Asks for `/metrics` until `line` is in it.
async fn until_metric(client: &Client, engine: &Engine, line: &str) -> String {
	let started = Instant::now();

	loop {
		let metrics = scrape(client, engine).await;

		if metrics.contains(line) {
			return metrics;
		}

		assert!(
			started.elapsed() < Duration::from_secs(15),
			"no {line:?} in:\n{metrics}"
		);
		tokio::time::sleep(Duration::from_millis(50)).await;
	}
}

/// Who the engine told the fake child is signed in, from what `/echo` printed: the user name and
/// the role in `X-Octarr-User`.
fn said_user(echoed: &str) -> Option<(String, String)> {
	use base64::Engine as _;

	let value = echoed
		.lines()
		.find_map(|line| line.strip_prefix("x-octarr-user: "))?;
	let json = base64::engine::general_purpose::URL_SAFE_NO_PAD
		.decode(value)
		.ok()?;
	let user: Value = serde_json::from_slice(&json).ok()?;

	Some((
		user["username"].as_str()?.to_owned(),
		user["role"].as_str()?.to_owned(),
	))
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
	headers.get(name).and_then(|value| value.to_str().ok())
}

fn assert_security_headers(headers: &HeaderMap) {
	assert_eq!(header(headers, "referrer-policy"), Some("same-origin"));
	assert_eq!(header(headers, "x-content-type-options"), Some("nosniff"));
	assert_eq!(
		headers
			.get_all("x-frame-options")
			.iter()
			.collect::<Vec<_>>(),
		["DENY"]
	);
	assert_eq!(
		header(headers, "cross-origin-opener-policy"),
		Some("same-origin")
	);
	assert_eq!(
		header(headers, "cross-origin-resource-policy"),
		Some("same-origin")
	);
	assert!(
		header(headers, "permissions-policy")
			.is_some_and(|policy| policy.contains("publickey-credentials-get=(self)"))
	);
}

/// Asserts that `lines` appear in `output` in this order.
fn assert_in_order(output: &str, lines: &[&str]) {
	let mut from = 0;

	for line in lines {
		let at = output[from..]
			.find(line)
			.unwrap_or_else(|| panic!("no {line:?} after byte {from} in:\n{output}"));
		from += at + line.len();
	}
}

// ---------- tests ----------

#[tokio::test]
async fn proxies_a_page_and_says_who_asked() {
	let engine = Engine::start(&[("OCTARR_TRUST_PROXY", "127.0.0.1")], None);
	let client = client();
	until_ready(&client, &engine).await;

	// What the client claims about itself and the engine is replaced; the client's address comes
	// from the trusted proxy's X-Forwarded-For, read from the right
	let (status, headers, body) = send(
		&client,
		engine
			.get("/echo?page=1")
			.header("host", "octarr.example")
			.header("cookie", "session=abc")
			.header("x-forwarded-for", "6.6.6.6, 9.9.9.9")
			// The client said https; the proxy, which appends, said http
			.header("x-forwarded-proto", "https, http")
			.header("x-forwarded-host", "evil.example")
			.header("x-forwarded-port", "8443")
			.header("x-octarr-engine", "forged")
			.header("x-octarr-user", "admin")
			.header("forwarded", "for=6.6.6.6")
			.header("connection", "keep-alive, x-hop")
			.header("x-hop", "drop me")
			.header("upgrade", "websocket"),
		TestBody::empty(),
	)
	.await;

	assert_eq!(status, StatusCode::OK);
	assert_security_headers(&headers);
	assert!(body.starts_with("GET /echo?page=1\n"), "{body}");

	let cookies = format!(
		"cookie: {}; session=abc\n",
		engine.session().unwrap_or_default()
	);

	for line in [
		"host: octarr.example\n",
		cookies.as_str(),
		"x-forwarded-for: 9.9.9.9\n",
		"x-forwarded-proto: http\n",
		"x-forwarded-host: octarr.example\n",
	] {
		assert!(body.contains(line), "no {line:?} in:\n{body}");
	}

	// Who is signed in is the engine's word alone: what the client sent under that name is gone
	assert_eq!(
		said_user(&body),
		Some((USERNAME.to_owned(), "admin".to_owned()))
	);
	assert_eq!(body.matches("x-octarr-user: ").count(), 1, "{body}");

	for gone in [
		"forged",
		"x-octarr-user: admin",
		"x-forwarded-port",
		"evil.example",
		"6.6.6.6",
		"x-hop",
		"upgrade",
		"\nforwarded:",
	] {
		assert!(!body.contains(gone), "{gone:?} in:\n{body}");
	}

	// The secret of this boot reaches the child in the header and in its environment
	let secret = body
		.lines()
		.find_map(|line| line.strip_prefix("x-octarr-engine: "))
		.unwrap_or_else(|| panic!("no secret in:\n{body}"));
	assert_eq!(secret.len(), 64);
	assert!(secret.bytes().all(|byte| byte.is_ascii_hexdigit()));

	// The child's own answers pass through: status, every Set-Cookie line, and the engine's
	// security headers in place of the child's
	let (status, headers, body) = get(&client, &engine, "/missing").await;
	assert_eq!(
		(status, body.as_str()),
		(StatusCode::NOT_FOUND, "no such page\n")
	);
	assert_security_headers(&headers);

	let (_, headers, _) = get(&client, &engine, "/cookies").await;
	let cookies: Vec<&str> = headers
		.get_all("set-cookie")
		.iter()
		.filter_map(|value| value.to_str().ok())
		.collect();
	assert_eq!(cookies, ["a=1; Path=/", "b=2; Path=/; HttpOnly"]);
	assert_security_headers(&headers);

	// Without a proxy in between, the peer is the client whatever the header says
	let direct = Engine::start(&[], None);
	until_ready(&client, &direct).await;
	let (_, _, body) = send(
		&client,
		direct
			.get("/echo")
			.header("x-forwarded-for", "9.9.9.9")
			.header("x-forwarded-proto", "https"),
		TestBody::empty(),
	)
	.await;
	assert!(body.contains("x-forwarded-for: 127.0.0.1\n"), "{body}");
	assert!(body.contains("x-forwarded-proto: http\n"), "{body}");

	// The engine's own log never holds the secret
	engine.signal("TERM");
	let (code, output) = engine.wait(Duration::from_secs(10));
	assert_eq!(code, Some(0), "{output}");
	assert!(!output.contains(secret), "{output}");
}

#[tokio::test]
async fn the_web_process_is_told_how_to_reach_the_engine_and_not_what_only_the_engine_needs() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;
	let secret = secret_of(&client, &engine).await;

	let (_, _, env) = get(&client, &engine, "/env").await;

	for line in [
		format!("OCTARR_ENGINE_SECRET={secret}\n"),
		format!("OCTARR_ENGINE_URL=http://127.0.0.1:{}\n", engine.port),
		"OCTARR_HOST=127.0.0.1\n".to_owned(),
		format!("OCTARR_PORT={}\n", engine.web_port),
	] {
		assert!(env.contains(&line), "no {line:?} in:\n{env}");
	}

	// Nothing else of the engine's does: not its settings, not what only it has a use for
	for withheld in [
		"OCTARR_DATA_DIR",
		"OCTARR_WEB_PORT",
		"OCTARR_SETUP_TOKEN",
		SETUP_CODE,
		"OCTARR_METRICS_TOKEN",
		TOKEN,
	] {
		assert!(!env.contains(withheld), "{withheld:?} in:\n{env}");
	}
}

#[tokio::test]
async fn streams_bodies_in_both_directions() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;

	// Down: the first chunk arrives before the child has written the second
	let started = Instant::now();
	let response = client
		.request(
			engine
				.get("/stream")
				.body(TestBody::empty())
				.unwrap_or_else(|e| panic!("{e}")),
		)
		.await
		.unwrap_or_else(|e| panic!("{e}"));
	let mut body = response.into_body();
	let first = body
		.frame()
		.await
		.and_then(Result::ok)
		.and_then(|frame| frame.into_data().ok())
		.unwrap_or_default();
	assert_eq!(&first[..], b"first;");
	assert!(
		started.elapsed() < Duration::from_millis(800),
		"the first chunk took {:?}",
		started.elapsed()
	);
	let rest = body
		.collect()
		.await
		.unwrap_or_else(|e| panic!("{e}"))
		.to_bytes();
	assert_eq!(&rest[..], b"second");
	assert!(started.elapsed() >= Duration::from_millis(900));

	// Up and down at once: the child sends back each chunk of a request body as it arrives, and
	// the client reads it before it sends the next
	let (chunks, body) = TestBody::chunks();
	chunks
		.send(Bytes::from_static(b"one"))
		.unwrap_or_else(|e| panic!("{e}"));
	let response = client
		.request(
			engine
				.post("/mirror")
				.body(body)
				.unwrap_or_else(|e| panic!("{e}")),
		)
		.await
		.unwrap_or_else(|e| panic!("{e}"));
	let mut mirrored = response.into_body();

	for chunk in ["one", "two", "three"] {
		let back = tokio::time::timeout(Duration::from_secs(5), mirrored.frame())
			.await
			.unwrap_or_else(|_| panic!("{chunk} never came back"))
			.and_then(Result::ok)
			.and_then(|frame| frame.into_data().ok())
			.unwrap_or_default();
		assert_eq!(&back[..], chunk.as_bytes());

		let next = match chunk {
			"one" => "two",
			"two" => "three",
			_ => break,
		};
		chunks
			.send(Bytes::from(next))
			.unwrap_or_else(|e| panic!("{e}"));
	}

	drop(chunks);
	assert!(mirrored.frame().await.is_none());
}

#[tokio::test]
async fn refuses_a_body_over_the_apps_limit() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;

	// At the limit: through
	let (status, _, body) = send(
		&client,
		engine.post("/upload"),
		TestBody::whole(vec![b'x'; MAX_BODY]),
	)
	.await;
	assert_eq!((status, body), (StatusCode::OK, MAX_BODY.to_string()));

	// One byte over, with the size declared: refused before the child hears of it
	let (status, headers, body) = send(
		&client,
		engine.post("/upload"),
		TestBody::whole(vec![b'x'; MAX_BODY + 1]),
	)
	.await;
	assert_eq!(
		(status, body.as_str()),
		(StatusCode::PAYLOAD_TOO_LARGE, "Request too large\n")
	);
	assert_security_headers(&headers);

	// Over without saying so: cut off while it streams
	let (chunks, streamed) = TestBody::chunks();

	for _ in 0..5 {
		chunks
			.send(Bytes::from(vec![b'x'; 64 * 1024]))
			.unwrap_or_else(|e| panic!("{e}"));
	}

	drop(chunks);
	let (status, _, body) = send(&client, engine.post("/upload"), streamed).await;
	assert_eq!(
		(status, body.as_str()),
		(StatusCode::PAYLOAD_TOO_LARGE, "Request too large\n")
	);

	// Within the limit without saying so: through
	let (chunks, streamed) = TestBody::chunks();

	for _ in 0..4 {
		chunks
			.send(Bytes::from(vec![b'x'; 64 * 1024]))
			.unwrap_or_else(|e| panic!("{e}"));
	}

	drop(chunks);
	let (status, _, body) = send(&client, engine.post("/upload"), streamed).await;
	assert_eq!((status, body), (StatusCode::OK, MAX_BODY.to_string()));
}

/// The rule for a body that does not say its size: nothing above the limit is forwarded, whatever
/// the client spoke. The 413 comes because the web process was still reading when it was cut off.
#[tokio::test]
async fn no_more_than_the_limit_of_a_body_reaches_the_web_process() {
	let engine = Engine::start(&[], None);
	let http1 = client();
	until_ready(&http1, &engine).await;
	let http2: Client = hyper_util::client::legacy::Client::builder(TokioExecutor::new())
		.http2_only(true)
		.build_http();

	for (client, spoke) in [(&http1, "HTTP/1.1, chunked"), (&http2, "HTTP/2")] {
		// Twice the limit, in pieces
		let (chunks, streamed) = TestBody::chunks();

		for _ in 0..8 {
			chunks
				.send(Bytes::from(vec![b'x'; 64 * 1024]))
				.unwrap_or_else(|e| panic!("{e}"));
		}

		drop(chunks);
		let (status, _, body) = send(client, engine.post("/upload"), streamed).await;
		assert_eq!(
			(status, body.as_str()),
			(StatusCode::PAYLOAD_TOO_LARGE, "Request too large\n"),
			"{spoke}"
		);

		// What the web process was handed of it, once nothing more is on its way
		tokio::time::sleep(Duration::from_millis(200)).await;
		let (_, _, received) = get(&http1, &engine, "/received").await;
		let received: usize = received
			.parse()
			.unwrap_or_else(|e| panic!("{received}: {e}"));

		assert!(
			received > 0,
			"{spoke}: the web process saw none of the body"
		);
		assert!(
			received <= MAX_BODY,
			"{spoke}: {received} bytes reached the web process"
		);
	}
}

#[tokio::test]
async fn takes_host_from_the_authority_of_an_http2_request() {
	let engine = Engine::start(&[], None);
	until_ready(&client(), &engine).await;

	let http2: Client = hyper_util::client::legacy::Client::builder(TokioExecutor::new())
		.http2_only(true)
		.build_http();
	let (status, headers, body) = send(
		&http2,
		engine
			.get("/echo")
			.header("cookie", "a=1")
			.header("cookie", "b=2"),
		TestBody::empty(),
	)
	.await;

	assert_eq!(status, StatusCode::OK);
	assert_security_headers(&headers);
	assert!(
		body.contains(&format!("host: 127.0.0.1:{}\n", engine.port)),
		"{body}"
	);
	assert!(
		body.contains(&format!("x-forwarded-host: 127.0.0.1:{}\n", engine.port)),
		"{body}"
	);
	// One line of them, the session's first
	assert!(body.contains("; a=1; b=2\n"), "{body}");
	assert_eq!(body.matches("cookie: ").count(), 1, "{body}");
}

#[test]
fn a_web_process_that_exits_before_it_answers_ends_the_engine() {
	let engine = Engine::start(&[], Some("sh -c 'echo boom >&2; exit 7'".to_owned()));
	let (code, output) = engine.wait(Duration::from_secs(10));

	assert_eq!(code, Some(7), "{output}");
	assert_in_order(
		&output,
		&[
			"boom",
			"[engine] the web process exited with code 7 before it answered",
			"[engine] stopped in ",
		],
	);

	// Even one that exits with success: it was supposed to stay
	let engine = Engine::start(&[], Some("true".to_owned()));
	let (code, output) = engine.wait(Duration::from_secs(10));

	assert_eq!(code, Some(1), "{output}");
}

/// The id a web process started by one of the commands below wrote to the log.
fn web_pid(output: &str) -> u32 {
	output
		.lines()
		.find_map(|line| line.strip_prefix("web-pid "))
		.and_then(|pid| pid.parse().ok())
		.unwrap_or_else(|| panic!("no pid in:\n{output}"))
}

/// A web process that runs but never answers is no better than one that exited: the engine does
/// not show its own page forever. It stops the process and exits.
#[test]
fn a_web_process_that_never_answers_ends_the_engine() {
	let engine = Engine::start(
		&[("OCTARR_WEB_STARTUP_TIMEOUT_MS", "700")],
		Some("sh -c 'echo \"web-pid $$\" >&2; exec sleep 30'".to_owned()),
	);
	let (code, output) = engine.wait(Duration::from_secs(10));

	assert_eq!(code, Some(1), "{output}");
	assert_in_order(
		&output,
		&[
			"web-pid ",
			"[engine] the web process did not answer within 700 ms of starting; stopping it",
			"[engine] stopped in ",
		],
	);
	assert!(!output.contains("ignored SIGTERM"), "{output}");
	// It was reaped before the engine left
	assert!(!alive(web_pid(&output)), "{output}");
}

/// One that never answers and ignores SIGTERM too is killed after the ten seconds a shutdown
/// would give it. How long the watchdog lets a check take has no say in it: here that is an hour,
/// with the watchdog off.
#[test]
fn a_web_process_that_never_answers_and_will_not_stop_is_killed_in_bounded_time() {
	let engine = Engine::start(
		&[
			("OCTARR_WEB_STARTUP_TIMEOUT_MS", "700"),
			("OCTARR_WEB_LIVENESS_INTERVAL_MS", "0"),
			("OCTARR_WEB_LIVENESS_TIMEOUT_MS", "3600000"),
		],
		Some("sh -c 'echo \"web-pid $$\" >&2; trap \"\" TERM; sleep 60'".to_owned()),
	);
	let started = Instant::now();
	let (code, output) = engine.wait(Duration::from_secs(20));
	let took = started.elapsed();

	assert_eq!(code, Some(1), "{output}");
	assert!(took >= Duration::from_secs(10), "{took:?}");
	assert_in_order(
		&output,
		&[
			"web-pid ",
			"[engine] the web process did not answer within 700 ms of starting; stopping it",
			"[engine] the web process ignored SIGTERM for 10000 ms; killing it",
			"[engine] stopped in ",
		],
	);
	assert!(!alive(web_pid(&output)), "{output}");
}

#[test]
fn a_web_port_that_is_taken_ends_the_engine() {
	let (port, web_port) = free_ports();
	let taken =
		std::net::TcpListener::bind(("127.0.0.1", web_port)).unwrap_or_else(|e| panic!("{e}"));
	let engine = Engine::start(
		&[
			("OCTARR_PORT", &port.to_string()),
			("OCTARR_WEB_PORT", &web_port.to_string()),
		],
		None,
	);
	let (code, output) = engine.wait(Duration::from_secs(10));

	assert_eq!(code, Some(1), "{output}");
	assert!(
		output.contains(&format!(
			"[engine] port 127.0.0.1:{web_port} for the web process is in use (OCTARR_WEB_PORT)"
		)),
		"{output}"
	);
	assert!(!output.contains("fake-child"), "{output}");
	drop(taken);
}

#[tokio::test]
async fn brings_a_killed_web_process_back_without_restarting() {
	let mut engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;

	let (_, _, first) = get(&client, &engine, "/pid").await;
	let pid: u32 = first.parse().unwrap_or_else(|e| panic!("{first}: {e}"));
	kill("KILL", pid);

	// While it is down: the engine's own page, with when to ask again
	let mut saw_unavailable = false;
	let started = Instant::now();

	let second = loop {
		let (status, headers, body) = get(&client, &engine, "/pid").await;

		match status {
			StatusCode::OK if body != first => break body,
			StatusCode::SERVICE_UNAVAILABLE => {
				saw_unavailable = true;
				assert_eq!(header(&headers, "retry-after"), Some("5"));
				assert_eq!(
					header(&headers, "content-type"),
					Some("text/html; charset=utf-8")
				);
				assert_eq!(header(&headers, "cache-control"), Some("private, no-store"));
				assert_security_headers(&headers);
				assert!(body.starts_with("<!doctype html>"), "{body}");
				assert!(body.contains("octarr is starting"), "{body}");
			}
			// A request that was on its way to the child when it died
			_ => assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}"),
		}

		assert!(
			started.elapsed() < Duration::from_secs(15),
			"the web process never came back:\n{}",
			engine.output()
		);
		tokio::time::sleep(Duration::from_millis(20)).await;
	};

	assert!(saw_unavailable);
	assert_ne!(second, first);
	assert!(engine.is_running());

	// The health of the engine itself never wavered, and it counted the restart
	let (status, _, _) = get(&client, &engine, "/healthz").await;
	assert_eq!(status, StatusCode::OK);
	let metrics = until_metric(&client, &engine, "octarr_web_up 1\n").await;
	assert!(
		metrics.contains("octarr_web_restarts_total 1\n"),
		"{metrics}"
	);
	assert_in_order(
		&engine.output(),
		&[
			"[engine] web process ready on ",
			"[engine] the web process exited with code 137; restarting in 500 ms",
			"[engine] web process ready on ",
		],
	);
}

#[tokio::test]
async fn restarts_a_web_process_that_stops_answering() {
	let engine = Engine::start(
		&[
			("OCTARR_WEB_LIVENESS_INTERVAL_MS", "200"),
			("OCTARR_WEB_LIVENESS_TIMEOUT_MS", "300"),
			("OCTARR_WEB_LIVENESS_FAILURES", "2"),
		],
		None,
	);
	let client = client();
	until_ready(&client, &engine).await;

	// The child keeps running but stops answering, and ignores SIGTERM
	let (status, _, body) = get(&client, &engine, "/freeze").await;
	assert_eq!((status, body.as_str()), (StatusCode::OK, "frozen"));

	// A new child takes over
	until_metric(&client, &engine, "octarr_web_restarts_total 1\n").await;
	until_ready(&client, &engine).await;
	let (status, _, _) = get(&client, &engine, "/echo").await;
	assert_eq!(status, StatusCode::OK);

	engine.signal("TERM");
	let (code, output) = engine.wait(Duration::from_secs(10));

	assert_eq!(code, Some(0), "{output}");
	assert_in_order(
		&output,
		&[
			"[engine] liveness check 1/2 failed",
			"[engine] liveness check 2/2 failed",
			"[engine] the web process stopped answering (2 liveness checks in a row); stopping it",
			"fake-child: SIGTERM, ignored while frozen",
			"[engine] the web process ignored SIGTERM for 300 ms; killing it",
			"[engine] the web process exited with code 137; restarting in 500 ms",
			"[engine] web process ready on ",
		],
	);
}

#[tokio::test]
async fn leaves_a_slow_but_answering_web_process_alone() {
	// The child takes 1.5 s to listen; the checks would fail at once if they ran before it
	// answered
	let engine = Engine::start(
		&[
			("OCTARR_WEB_LIVENESS_INTERVAL_MS", "100"),
			("OCTARR_WEB_LIVENESS_TIMEOUT_MS", "100"),
			("OCTARR_WEB_LIVENESS_FAILURES", "1"),
		],
		Some(format!(
			"/bin/sh -c \"sleep 1.5; exec {}\"",
			fake_child_command()
		)),
	);
	let client = client();

	// Before it answers: the engine is healthy, not ready, and shows its own page
	let status = until_listening(&client, &engine).await;
	assert_eq!(status, StatusCode::OK);

	let (status, _, body) = get(&client, &engine, "/readyz").await;
	assert_eq!(
		(status, body.as_str()),
		(StatusCode::SERVICE_UNAVAILABLE, "unavailable\n")
	);
	// The page a fresh install leads every visitor to
	let (status, headers, _) = get(&client, &engine, "/setup").await;
	assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
	assert_eq!(header(&headers, "retry-after"), Some("5"));

	until_ready(&client, &engine).await;
	tokio::time::sleep(Duration::from_millis(500)).await;

	let (status, _, _) = get(&client, &engine, "/echo").await;
	assert_eq!(status, StatusCode::OK);
	let metrics = scrape(&client, &engine).await;
	assert!(
		metrics.contains("octarr_web_restarts_total 0\n"),
		"{metrics}"
	);
	assert!(
		!engine.output().contains("liveness check"),
		"{}",
		engine.output()
	);
}

#[tokio::test]
async fn metrics_are_not_there_when_no_token_is_set() {
	let engine = Engine::start(&[("OCTARR_METRICS_TOKEN", "")], None);
	let client = client();
	until_ready(&client, &engine).await;

	// Not even for this machine, which is where a proxy beside the engine connects from too
	for request in [
		engine.get("/metrics"),
		engine
			.get("/metrics")
			.header("authorization", format!("Bearer {TOKEN}")),
	] {
		let (status, headers, body) = send(&client, request, TestBody::empty()).await;

		assert_eq!(status, StatusCode::NOT_FOUND);
		assert_eq!(header(&headers, "www-authenticate"), None);
		assert!(!body.contains("octarr_"), "{body}");
		assert_security_headers(&headers);
	}

	// A token nobody configured opens nothing
	let (status, _, body) = send(
		&client,
		engine
			.get("/readyz")
			.header("authorization", format!("Bearer {TOKEN}")),
		TestBody::empty(),
	)
	.await;
	assert_eq!((status, body.as_str()), (StatusCode::OK, "ready\n"));
}

#[tokio::test]
async fn metrics_need_the_token_when_one_is_set() {
	let engine = Engine::start(
		&[
			("OCTARR_METRICS_TOKEN", TOKEN),
			("OCTARR_PUBLIC_ORIGIN", "https://octarr.example"),
		],
		None,
	);
	let client = client();
	until_ready(&client, &engine).await;
	let bearer = |path: &str, token: &str| {
		engine
			.get(path)
			.header("authorization", format!("Bearer {token}"))
	};

	let (status, headers, body) = get(&client, &engine, "/metrics").await;
	assert_eq!(status, StatusCode::UNAUTHORIZED);
	assert_eq!(header(&headers, "www-authenticate"), Some("Bearer"));
	assert!(!body.contains("octarr_"), "{body}");

	let (status, _, _) = send(
		&client,
		bearer("/metrics", "0123456789abcdef0123456789abcdeX"),
		TestBody::empty(),
	)
	.await;
	assert_eq!(status, StatusCode::UNAUTHORIZED);

	get(&client, &engine, "/some/page?with=query").await;
	let (status, headers, body) = send(&client, bearer("/metrics", TOKEN), TestBody::empty()).await;
	assert_eq!(status, StatusCode::OK);
	assert_eq!(
		header(&headers, "content-type"),
		Some("text/plain; version=0.0.4; charset=utf-8")
	);
	assert_security_headers(&headers);

	for line in [
		concat!(
			"octarr_build_info{version=\"",
			env!("CARGO_PKG_VERSION"),
			"\"} 1\n"
		),
		"# TYPE octarr_http_requests_total counter\n",
		"octarr_http_requests_total{route=\"web\",status=\"4xx\"} 1\n",
		"octarr_http_requests_total{route=\"health\",status=\"2xx\"} ",
		"octarr_http_requests_total{route=\"metrics\",status=\"4xx\"} 2\n",
		"# TYPE octarr_http_request_duration_seconds histogram\n",
		"octarr_http_request_duration_seconds_count{route=\"web\",status=\"4xx\"} 1\n",
		"octarr_web_up 1\n",
		"octarr_web_restarts_total 0\n",
	] {
		assert!(body.contains(line), "no {line:?} in:\n{body}");
	}

	// Never by path
	assert!(!body.contains("some/page"), "{body}");

	// The token also opens the details of /readyz
	let (status, headers, body) = send(&client, bearer("/readyz", TOKEN), TestBody::empty()).await;
	assert_eq!(status, StatusCode::OK);
	assert_eq!(
		header(&headers, "content-type"),
		Some("application/json; charset=utf-8")
	);
	assert_eq!(
		body,
		"{\"status\":\"ready\",\"checks\":{\"web\":true,\"database\":true}}\n"
	);
	let (_, _, body) = get(&client, &engine, "/readyz").await;
	assert_eq!(body, "ready\n");

	// The child never sees the token, and hears that browsers use https from the requests
	let (_, _, env) = get(&client, &engine, "/env").await;
	assert!(!env.contains("OCTARR_METRICS_TOKEN"), "{env}");
	assert!(!env.contains(TOKEN), "{env}");
	let (_, _, body) = get(&client, &engine, "/echo").await;
	assert!(body.contains("x-forwarded-proto: https\n"), "{body}");

	engine.signal("TERM");
	let (code, output) = engine.wait(Duration::from_secs(10));
	assert_eq!(code, Some(0), "{output}");
	assert!(!output.contains(TOKEN), "{output}");
}

#[tokio::test]
async fn drains_requests_then_stops_the_web_process_then_exits() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;

	// A response that is half sent when the signal comes
	let streaming = {
		let client = client.clone();
		let request = engine.get("/stream");
		tokio::spawn(async move { send(&client, request, TestBody::empty()).await })
	};
	tokio::time::sleep(Duration::from_millis(300)).await;

	let signalled = Instant::now();
	engine.signal("TERM");

	// It finishes, and nothing new is taken meanwhile
	let (status, _, body) = streaming.await.unwrap_or_else(|e| panic!("{e}"));
	assert_eq!((status, body.as_str()), (StatusCode::OK, "first;second"));

	let (code, output) = engine.wait(Duration::from_secs(10));
	let took = signalled.elapsed();

	assert_eq!(code, Some(0), "{output}");
	assert_in_order(
		&output,
		&[
			"[engine] SIGTERM received: draining requests, then stopping the web process",
			"fake-child: SIGTERM",
			"[engine] web process exited with code 0",
			"[engine] jobs stopped",
			"[engine] database closed",
			"[engine] stopped in ",
		],
	);
	// The child heard of the shutdown only after the request's last chunk, 700 ms after the signal
	assert!(took >= Duration::from_millis(600), "{took:?}");
	assert!(took < Duration::from_secs(5), "{took:?}");
}

/// The app has no handler for SIGTERM: it ends on the signal, and that is a clean stop. So is a
/// stop that comes before the web process ever answered.
#[tokio::test]
async fn a_web_process_that_ends_on_sigterm_stopped_as_asked() {
	let engine = Engine::start(&[], Some("sleep 30".to_owned()));
	let client = client();
	// The engine answers before its child does, which here never will
	assert_eq!(until_listening(&client, &engine).await, StatusCode::OK);

	engine.signal("TERM");
	let (code, output) = engine.wait(Duration::from_secs(10));

	assert_eq!(code, Some(0), "{output}");
	assert_in_order(
		&output,
		&[
			"[engine] SIGTERM received: draining requests, then stopping the web process",
			"[engine] web process stopped on SIGTERM",
			"[engine] stopped in ",
		],
	);
}

/// SIGHUP reloads the app configuration and stops nothing: a closing terminal that sends it
/// leaves the engine and its web process running.
#[tokio::test]
async fn a_hangup_reloads_and_stops_nothing() {
	let client = client();
	let mut engine = Engine::start(&[], None);
	until_ready(&client, &engine).await;

	engine.signal("HUP");
	until_logged(&engine, " unchanged on SIGHUP").await;
	let (status, _, _) = get(&client, &engine, "/healthz").await;

	assert!(engine.is_running(), "{}", engine.output());
	assert_eq!(status, StatusCode::OK);
	assert!(!engine.output().contains("draining requests"));
	assert!(!engine.output().contains("fake-child: SIGTERM"));
}

/// While the open requests finish, the web process stays up for them. One that ends then is not
/// started again: the new one would be stopped as soon as the requests are done.
#[tokio::test]
async fn a_web_process_that_ends_during_the_drain_is_not_started_again() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;
	let (_, _, pid) = get(&client, &engine, "/pid").await;
	let pid: u32 = pid.parse().unwrap_or_else(|e| panic!("{pid}: {e}"));

	// A request the engine itself keeps open for two seconds, whatever becomes of the web process:
	// it declares a body over the limit and sends none of it, and the engine waits that long for
	// the body before it refuses
	let mut held = tokio::net::TcpStream::connect(("127.0.0.1", engine.port))
		.await
		.unwrap_or_else(|e| panic!("{e}"));
	held.write_all(
		format!(
			"POST /upload HTTP/1.1\r\nhost: octarr\r\ncontent-length: {}\r\n\r\n",
			MAX_BODY + 1
		)
		.as_bytes(),
	)
	.await
	.unwrap_or_else(|e| panic!("{e}"));
	tokio::time::sleep(Duration::from_millis(200)).await;

	let signalled = Instant::now();
	engine.signal("TERM");
	until_logged(&engine, "[engine] SIGTERM received").await;
	kill("KILL", pid);

	let mut answer = String::new();
	let _ = held.read_to_string(&mut answer).await;
	let (code, output) = engine.wait(Duration::from_secs(10));
	let took = signalled.elapsed();

	// The drain outlasted the half second after which a web process is started again
	assert!(took >= Duration::from_millis(1500), "{took:?}");
	assert!(answer.starts_with("HTTP/1.1 413 "), "{answer}");
	assert_eq!(code, Some(0), "{output}");
	assert_eq!(
		output.matches("fake-child: listening on").count(),
		1,
		"{output}"
	);
	assert_in_order(
		&output,
		&[
			"[engine] SIGTERM received: draining requests, then stopping the web process",
			"[engine] the web process exited with code 137 during the shutdown; not starting it again",
			"[engine] stopped in ",
		],
	);
}

/// How long the watchdog waits for a web process to end on SIGTERM is a setting, and may be long.
/// A shutdown that comes meanwhile does not wait it out.
#[tokio::test]
async fn a_shutdown_does_not_wait_for_the_watchdog_to_lose_patience() {
	let engine = Engine::start(
		&[
			("OCTARR_WEB_LIVENESS_INTERVAL_MS", "100"),
			("OCTARR_WEB_LIVENESS_TIMEOUT_MS", "3000"),
			("OCTARR_WEB_LIVENESS_FAILURES", "1"),
		],
		None,
	);
	let client = client();
	until_ready(&client, &engine).await;
	let (status, _, _) = get(&client, &engine, "/freeze").await;
	assert_eq!(status, StatusCode::OK);

	// The watchdog has sent its SIGTERM and now gives the web process three seconds
	until_logged(&engine, "fake-child: SIGTERM, ignored while frozen").await;
	let signalled = Instant::now();
	engine.signal("TERM");
	let (code, output) = engine.wait(Duration::from_secs(10));
	let took = signalled.elapsed();

	assert!(took < Duration::from_millis(1500), "{took:?}:\n{output}");
	// Not a clean stop: the web process had to be killed
	assert_eq!(code, Some(1), "{output}");
	assert_in_order(
		&output,
		&[
			"[engine] the web process stopped answering (1 liveness checks in a row); stopping it",
			"fake-child: SIGTERM, ignored while frozen",
			"[engine] SIGTERM received: draining requests, then stopping the web process",
			"[engine] shutting down: killing the web process that does not answer",
			"[engine] stopped in ",
		],
	);
	assert!(!output.contains("ignored SIGTERM for 3000 ms"), "{output}");
}

/// The worst shutdown there is: a request that never ends and a web process that ignores SIGTERM.
/// Each phase runs to its bound, and the whole still fits the 30 s a container gets.
#[tokio::test]
async fn a_shutdown_with_everything_stuck_still_ends_within_its_budget() {
	let engine = Engine::start(&[("OCTARR_WEB_LIVENESS_INTERVAL_MS", "0")], None);
	let client = client();
	until_ready(&client, &engine).await;

	let hanging = {
		let client = client.clone();
		let request = engine.get("/hang");
		tokio::spawn(async move {
			client
				.request(
					request
						.body(TestBody::empty())
						.unwrap_or_else(|e| panic!("{e}")),
				)
				.await
				.map(|response| response.status())
		})
	};
	tokio::time::sleep(Duration::from_millis(300)).await;
	let (status, _, _) = get(&client, &engine, "/freeze").await;
	assert_eq!(status, StatusCode::OK);

	let signalled = Instant::now();
	engine.signal("TERM");
	let (code, output) = engine.wait(Duration::from_secs(30));
	let took = signalled.elapsed();

	assert!(took < Duration::from_secs(30), "{took:?}");
	assert!(took >= Duration::from_secs(19), "{took:?}");
	// Not a clean stop: the web process had to be killed
	assert_eq!(code, Some(1), "{output}");
	assert_in_order(
		&output,
		&[
			"[engine] SIGTERM received: draining requests, then stopping the web process",
			"[engine] connections still open after 10 s; closing them",
			"fake-child: SIGTERM, ignored while frozen",
			"[engine] web process still running after 10 s; killing it",
			"[engine] stopped in ",
		],
	);
	// The request that never ended was closed, not answered
	assert!(hanging.await.unwrap_or_else(|e| panic!("{e}")).is_err());
}

#[tokio::test]
async fn a_second_signal_hurries_the_shutdown() {
	let engine = Engine::start(&[("OCTARR_WEB_LIVENESS_INTERVAL_MS", "0")], None);
	let client = client();
	until_ready(&client, &engine).await;

	let hanging = {
		let client = client.clone();
		let request = engine.get("/hang");
		tokio::spawn(async move { send(&client, request, TestBody::empty()).await })
	};
	tokio::time::sleep(Duration::from_millis(300)).await;
	let (status, _, _) = get(&client, &engine, "/freeze").await;
	assert_eq!(status, StatusCode::OK);

	let signalled = Instant::now();
	engine.signal("TERM");
	tokio::time::sleep(Duration::from_millis(300)).await;
	engine.signal("INT");
	tokio::time::sleep(Duration::from_millis(300)).await;
	engine.signal("TERM");
	let (code, output) = engine.wait(Duration::from_secs(10));

	assert!(signalled.elapsed() < Duration::from_secs(5));
	assert_eq!(code, Some(1), "{output}");
	assert_in_order(
		&output,
		&[
			"[engine] SIGTERM received: draining requests, then stopping the web process",
			"[engine] SIGINT again: closing open requests now",
			"[engine] second signal: killing the web process",
			"[engine] stopped in ",
		],
	);
	hanging.abort();
}

// ---------- accounts, sessions and the gate ----------

/// What a signed-out answer of the gate looks like to a script.
const SIGNED_OUT: &str = r#"{"message":"You are signed out. Sign in and try again."}"#;

/// The engine's own count of something in its database, read beside it.
fn count(engine: &Engine, sql: &str) -> i64 {
	sqlite(&database_in(&engine.dir))
		.query_row(sql, [], |row| row.get(0))
		.unwrap_or_else(|e| panic!("{sql}: {e}"))
}

/// The secret of an engine's boot, as its web process is handed it with every request.
async fn secret_of(client: &Client, engine: &Engine) -> String {
	let (_, _, echoed) = get(client, engine, "/echo").await;

	echoed
		.lines()
		.find_map(|line| line.strip_prefix("x-octarr-engine: "))
		.unwrap_or_else(|| panic!("no secret in:\n{echoed}"))
		.to_owned()
}

/// A `POST` to `/internal/auth/…` as the web process sends it, with `secret`.
fn internal(engine: &Engine, route: &str, secret: &str) -> http::request::Builder {
	Request::post(engine.url(&format!("/internal/auth/{route}")))
		.header("x-octarr-engine", secret)
		.header("content-type", "application/json")
}

#[tokio::test]
async fn a_fresh_install_leads_to_setup_and_logs_the_code_once() {
	// Unset: the engine makes a code up and says it in its log
	let engine = Engine::start(&[("OCTARR_SETUP_TOKEN", "")], None).keep();
	let dir = engine.dir.clone();
	let client = client();
	until_up(&client, &engine).await;

	let (status, headers, body) = get(&client, &engine, "/").await;
	assert_eq!(
		(status, header(&headers, "location"), body.as_str()),
		(StatusCode::SEE_OTHER, Some("/setup"), "")
	);
	assert_eq!(header(&headers, "cache-control"), Some("private, no-store"));
	assert_security_headers(&headers);

	let (status, headers, _) = get(&client, &engine, "/settings/account?tab=1").await;
	assert_eq!(
		(status, header(&headers, "location")),
		(StatusCode::SEE_OTHER, Some("/setup"))
	);
	let (status, headers, body) = get(&client, &engine, "/api/anything").await;
	assert_eq!(
		(status, header(&headers, "location"), body.as_str()),
		(StatusCode::UNAUTHORIZED, None, SIGNED_OUT)
	);

	// The one line a container's log is searched for
	let output = engine.output();
	let lines: Vec<&str> = output
		.lines()
		.filter(|line| line.starts_with("[setup] "))
		.collect();
	assert_eq!(lines.len(), 1, "{output}");
	let code = lines[0]
		.strip_prefix("[setup] No account yet. Open /setup and enter this code: ")
		.unwrap_or_else(|| panic!("{output}"))
		.to_owned();
	assert_eq!(code.len(), 12, "{code}");

	// The page is open and shows nothing of the code; a wrong one is refused in words that don't
	// either
	let (status, _, page) = get(&client, &engine, "/setup").await;
	assert_eq!(status, StatusCode::OK);
	assert!(!page.contains(&code), "{page}");

	let set_up = |code: &str| {
		let typed = form(&[
			("code", code),
			("username", USERNAME),
			("password", PASSWORD),
		]);

		send(&client, engine.anonymous_post("/setup"), typed)
	};
	let (status, headers, body) = set_up("not-the-code").await;
	assert_eq!(
		(status, body.as_str()),
		(StatusCode::FORBIDDEN, "That setup code isn't right.")
	);
	assert_eq!(session_of(&headers), None);
	assert_eq!(count(&engine, "SELECT count(*) FROM users"), 0);

	let (status, headers, body) = set_up(&code).await;
	assert_eq!(
		(status, header(&headers, "location")),
		(StatusCode::SEE_OTHER, Some("/")),
		"{body}"
	);
	let line = header(&headers, "set-cookie").unwrap_or_default();
	assert!(
		line.starts_with("octarr_session=")
			&& line.ends_with("; Max-Age=2592000; Path=/; HttpOnly; SameSite=Lax"),
		"{line}"
	);
	assert_eq!(header(&headers, "cache-control"), Some("private, no-store"));
	let session = session_of(&headers).unwrap_or_else(|| panic!("{line}"));

	// Signed in, and setup is over for everyone
	let (status, _, echoed) = send(
		&client,
		engine.get("/echo").header("cookie", &session),
		TestBody::empty(),
	)
	.await;
	assert_eq!(status, StatusCode::OK);
	assert_eq!(
		said_user(&echoed),
		Some((USERNAME.to_owned(), "admin".to_owned()))
	);

	let (status, headers, _) = get(&client, &engine, "/setup").await;
	assert_eq!(
		(status, header(&headers, "location")),
		(StatusCode::SEE_OTHER, Some("/login"))
	);
	let (status, _, body) = set_up(&code).await;
	assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
	assert_eq!(count(&engine, "SELECT count(*) FROM users"), 1);

	engine.signal("TERM");
	let (exit, output) = engine.wait(Duration::from_secs(10));
	assert_eq!(exit, Some(0), "{output}");

	// With an account there is no code to say: the next boot says none
	let again = Engine::start_in(dir, &[("OCTARR_SETUP_TOKEN", "")], None);
	until_up(&client, &again).await;
	let output = again.output();
	assert_eq!(output.matches("[setup] ").count(), 1, "{output}");
}

#[tokio::test]
async fn only_the_hash_of_a_session_token_is_kept() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;
	let token = engine
		.session()
		.unwrap_or_default()
		.trim_start_matches("octarr_session=")
		.to_owned();

	assert_eq!(token.len(), 43);
	assert_eq!(
		count(
			&engine,
			"SELECT count(*) FROM sessions WHERE length(token_hash) = 64"
		),
		1
	);

	engine.signal("TERM");
	let dir = engine.dir.clone();
	let (exit, output) = engine.keep().wait(Duration::from_secs(10));
	assert_eq!(exit, Some(0), "{output}");
	assert!(!output.contains(&token), "{output}");

	// Closed, the one file is the whole database
	let stored = std::fs::read(database_in(&dir)).unwrap_or_else(|e| panic!("{e}"));
	assert!(
		!stored
			.windows(token.len())
			.any(|window| window == token.as_bytes())
	);

	let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn a_configured_setup_code_is_never_logged() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;

	let output = engine.output();

	assert!(!output.contains("[setup] "), "{output}");
	assert!(!output.contains(SETUP_CODE), "{output}");
}

#[tokio::test]
async fn the_gate_sends_a_signed_out_visitor_to_sign_in_and_a_script_away() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;
	let anonymous = |path: &str| send(&client, Request::get(engine.url(path)), TestBody::empty());

	// A page: to the sign-in page, which leads back
	for (path, to) in [
		("/", "/login"),
		("/echo", "/login?next=%2Fecho"),
		(
			"/settings/account?tab=security",
			"/login?next=%2Fsettings%2Faccount%3Ftab%3Dsecurity",
		),
		("/setup", "/login"),
	] {
		let (status, headers, body) = anonymous(path).await;

		assert_eq!(
			(status, header(&headers, "location"), body.as_str()),
			(StatusCode::SEE_OTHER, Some(to), ""),
			"{path}"
		);
		assert_eq!(header(&headers, "cache-control"), Some("private, no-store"));
		assert_security_headers(&headers);
	}

	// An endpoint: 401 as JSON, never a redirect
	for path in [
		"/api/anything",
		"/api/passkeys/remove",
		"/api/passkeys/registration/options",
	] {
		let (status, headers, body) = anonymous(path).await;

		assert_eq!(
			(status, header(&headers, "location"), body.as_str()),
			(StatusCode::UNAUTHORIZED, None, SIGNED_OUT),
			"{path}"
		);
		assert_eq!(
			header(&headers, "content-type"),
			Some("application/json; charset=utf-8")
		);
	}

	// The public set: the sign-in page, and the two endpoints of its passkey button
	let (status, headers, page) = anonymous("/login?next=%2Fecho").await;
	assert_eq!(status, StatusCode::OK);
	assert!(page.starts_with("GET /login?next=%2Fecho\n"), "{page}");
	assert_eq!(header(&headers, "cache-control"), Some("private, no-store"));
	let (status, headers, options) = send(
		&client,
		Request::post(engine.url("/api/passkeys/authentication/options"))
			.header("host", "localhost")
			.header("origin", "http://localhost"),
		TestBody::empty(),
	)
	.await;
	assert_eq!(status, StatusCode::OK, "{options}");
	assert!(options.contains(r#""rpId":"localhost""#), "{options}");
	assert!(
		header(&headers, "set-cookie")
			.is_some_and(|line| line.starts_with("octarr_passkey_challenge=")
				&& line.ends_with("; Max-Age=300; Path=/api/passkeys; HttpOnly; SameSite=Strict")),
		"{headers:?}"
	);

	// The built assets, which the sign-in page needs before anyone is signed in
	let (status, _, body) = anonymous("/_astro/page.abc.js").await;
	assert_eq!(
		(status, body.as_str()),
		(StatusCode::NOT_FOUND, "no such page\n")
	);

	// Signed in: through, and away from the two pages that are for the signed out
	let (status, _, echoed) = get(&client, &engine, "/echo").await;
	assert_eq!(status, StatusCode::OK);
	assert_eq!(
		said_user(&echoed),
		Some((USERNAME.to_owned(), "admin".to_owned()))
	);

	for (path, to) in [
		("/login", "/"),
		("/login?next=%2Fecho%3Fpage%3D2", "/echo?page=2"),
		("/login?next=%2F%2Fevil.example", "/"),
		("/setup", "/"),
	] {
		let (status, headers, _) = get(&client, &engine, path).await;

		assert_eq!(
			(status, header(&headers, "location")),
			(StatusCode::SEE_OTHER, Some(to)),
			"{path}"
		);
	}
}

/// Sends a `GET` for `target` exactly as written, which no HTTP client would: one of those
/// tidies a path before it leaves. The status, and the body.
async fn raw_get(engine: &Engine, target: &str, cookie: Option<&str>) -> (u16, String) {
	let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", engine.port))
		.await
		.unwrap_or_else(|e| panic!("{e}"));
	let cookie = cookie.map_or_else(String::new, |cookie| format!("Cookie: {cookie}\r\n"));
	let request = format!(
		"GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n{cookie}Connection: close\r\n\r\n",
		engine.port
	);

	stream
		.write_all(request.as_bytes())
		.await
		.unwrap_or_else(|e| panic!("{e}"));

	let mut answer = Vec::new();
	stream
		.read_to_end(&mut answer)
		.await
		.unwrap_or_else(|e| panic!("{e}"));
	let answer = String::from_utf8_lossy(&answer).into_owned();
	let status = answer
		.split(' ')
		.nth(1)
		.and_then(|code| code.parse().ok())
		.unwrap_or_else(|| panic!("no status in {answer:?}"));
	let body = answer
		.split_once("\r\n\r\n")
		.map_or("", |(_, body)| body)
		.to_owned();

	(status, body)
}

#[tokio::test]
async fn a_path_the_web_process_would_read_differently_never_reaches_it() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;
	let session = engine.session().map(str::to_owned);

	// As written, the path gets to the web process as it is: the engine changes nothing in it
	let (status, plain) = raw_get(&engine, "/echo?a=%2e%2e", session.as_deref()).await;
	assert_eq!(status, 200);
	assert!(plain.starts_with("GET /echo?a=%2e%2e\n"), "{plain}");

	for target in [
		"/_astro/../echo",
		"/_astro/%2e%2e/echo",
		"/_astro/.%2E/echo",
		"/_astro/%2E./echo",
		"/_astro/./../echo",
		"/_astro/..%2fecho",
		"/_astro/..%5cecho",
		"/_astro\\..\\echo",
		"/_astro//echo",
		"//echo",
		"/%65cho",
		"/%2565cho",
		"/echo%00",
	] {
		for cookie in [None, session.as_deref()] {
			let (status, body) = raw_get(&engine, target, cookie).await;

			// The engine's own answer: the web process, which echoes or says "no such page",
			// never heard of it
			assert_eq!(
				(status, body.as_str()),
				(400, "Bad request\n"),
				"{target} with {cookie:?}"
			);
		}
	}
}

#[tokio::test]
async fn a_development_server_gives_a_signed_out_visitor_its_modules_and_no_other_file() {
	// As a development server names its files: by their real place on the disk
	let dir = scratch().canonicalize().unwrap_or_else(|e| panic!("{e}"));
	let module = dir.join("src").join("page.js");
	let backup = dir.join("data").join("backups").join("octarr-1.db");
	std::fs::create_dir_all(dir.join("src")).unwrap_or_else(|e| panic!("{e}"));
	std::fs::create_dir_all(dir.join("data").join("backups")).unwrap_or_else(|e| panic!("{e}"));
	std::fs::write(&module, "export default 1\n").unwrap_or_else(|e| panic!("{e}"));
	std::fs::write(&backup, "SQLite format 3\0 of a backup").unwrap_or_else(|e| panic!("{e}"));
	// What a package holds besides its source
	std::fs::write(dir.join("package.json"), "{}\n").unwrap_or_else(|e| panic!("{e}"));
	std::fs::write(dir.join("data").join("notes.txt"), "notes\n").unwrap_or_else(|e| panic!("{e}"));
	// A workspace links its own packages where their modules are looked for
	std::fs::create_dir_all(dir.join("node_modules")).unwrap_or_else(|e| panic!("{e}"));
	std::os::unix::fs::symlink(&dir, dir.join("node_modules").join("app"))
		.unwrap_or_else(|e| panic!("{e}"));

	let engine = Engine::start_dev(dir.clone(), &[]);
	let client = client();
	until_ready(&client, &engine).await;
	let session = engine.session().map(str::to_owned);
	let database = database_in(&dir);
	let served = |file: &Path| format!("/@fs{}", file.display());
	let beside = |suffix: &str| format!("/@fs{}{suffix}", database.display());

	// The write-ahead log is there while the engine runs, and holds the account just made
	assert!(Path::new(&format!("{}-wal", database.display())).is_file());

	// The sign-in page's own modules come without a session, by each name they have
	for target in [
		served(&module),
		"/src/page.js".to_owned(),
		"/@id/src/page.js".to_owned(),
		"/node_modules/app/src/page.js?v=1".to_owned(),
	] {
		let (status, body) = raw_get(&engine, &target, None).await;

		assert_eq!(
			(status, body.as_str()),
			(200, "export default 1\n"),
			"{target}"
		);
	}

	// The database, its log and a backup do not, whatever is put after the name
	for target in [
		served(&database),
		beside("-wal"),
		beside("-shm"),
		served(&backup),
		beside("?raw"),
		beside("?import&raw"),
		beside("?url"),
		format!("/@fs{}/data/", dir.display()),
		// By a module's name, which a development server tries as a path under its directory
		"/@id/data/octarr.db?import&raw".to_owned(),
		"/@id/data/octarr.db-wal?import&raw".to_owned(),
		"/@id/data/backups/octarr-1.db?import&raw".to_owned(),
		// Through a link in a source directory, as a workspace's own package is linked
		format!("/@fs{}/node_modules/app/data/octarr.db", dir.display()),
		format!("/@fs{}/node_modules/app/data/octarr.db-wal", dir.display()),
		format!(
			"/@fs{}/node_modules/app/data/backups/octarr-1.db",
			dir.display()
		),
		"/node_modules/app/data/octarr.db".to_owned(),
		// Nor a file of the package that is neither its source nor a dependency, by any of
		// those names
		"/@id/package.json?import&raw".to_owned(),
		"/@id/data/notes.txt?import&raw".to_owned(),
		"/@id/log".to_owned(),
		"/node_modules/app/package.json".to_owned(),
		format!("/@fs{}/package.json", dir.display()),
		format!("/@fs{}/node_modules/app/data/notes.txt", dir.display()),
	] {
		let (status, body) = raw_get(&engine, &target, None).await;

		// Only the start of what came, which may be a whole database
		assert_eq!(
			(status, body.get(..16).unwrap_or(&body)),
			(303, ""),
			"{target}"
		);
	}

	// Nor by a path that only starts in a source directory
	for target in [
		format!("/@fs{}/src/../data/octarr.db", dir.display()),
		format!("/@fs{}/src/%2e%2e/data/octarr.db", dir.display()),
		format!("/@fs{}/src/..%2fdata/octarr.db", dir.display()),
		"/src/../data/octarr.db".to_owned(),
		"/node_modules/%2e%2e/data/octarr.db".to_owned(),
	] {
		let (status, body) = raw_get(&engine, &target, None).await;

		assert_eq!((status, body.as_str()), (400, "Bad request\n"), "{target}");
	}

	// This web process would have handed the file over: signed in, the request reaches it
	for target in [
		served(&database),
		"/@id/data/octarr.db?import&raw".to_owned(),
		"/node_modules/app/data/octarr.db".to_owned(),
		format!("/@fs{}/node_modules/app/data/octarr.db", dir.display()),
	] {
		let (status, body) = raw_get(&engine, &target, session.as_deref()).await;

		assert_eq!(status, 200, "{target}");
		assert!(
			body.starts_with("SQLite format 3\0"),
			"{target}: {:?}",
			body.get(..32)
		);
	}
}

#[tokio::test]
async fn a_development_server_follows_no_link_out_of_its_workspace() {
	let dir = scratch().canonicalize().unwrap_or_else(|e| panic!("{e}"));
	// Another checkout beside this one, with a source file of its own
	let other = scratch().canonicalize().unwrap_or_else(|e| panic!("{e}"));
	std::fs::create_dir_all(other.join("src")).unwrap_or_else(|e| panic!("{e}"));
	std::fs::write(
		other.join("src").join("secret.ts"),
		"export const secret = 1\n",
	)
	.unwrap_or_else(|e| panic!("{e}"));
	std::fs::create_dir_all(dir.join("src")).unwrap_or_else(|e| panic!("{e}"));
	std::fs::create_dir_all(dir.join("node_modules")).unwrap_or_else(|e| panic!("{e}"));
	std::fs::write(dir.join("src").join("page.js"), "export default 1\n")
		.unwrap_or_else(|e| panic!("{e}"));
	// Links in this workspace's source directories that lead into the other one
	std::os::unix::fs::symlink(&other, dir.join("node_modules").join("other"))
		.unwrap_or_else(|e| panic!("{e}"));
	std::os::unix::fs::symlink(
		other.join("src").join("secret.ts"),
		dir.join("src").join("secret.ts"),
	)
	.unwrap_or_else(|e| panic!("{e}"));

	let engine = Engine::start_dev(dir.clone(), &[]);
	let client = client();
	until_ready(&client, &engine).await;
	let session = engine.session().map(str::to_owned);

	let (status, body) = raw_get(&engine, "/src/page.js", None).await;
	assert_eq!((status, body.as_str()), (200, "export default 1\n"));

	for target in [
		"/node_modules/other/src/secret.ts".to_owned(),
		"/@id/node_modules/other/src/secret.ts".to_owned(),
		"/src/secret.ts".to_owned(),
		format!("/@fs{}/node_modules/other/src/secret.ts", dir.display()),
		format!("/@fs{}/src/secret.ts", other.display()),
	] {
		let (status, body) = raw_get(&engine, &target, None).await;

		assert_eq!((status, body.as_str()), (303, ""), "{target}");
	}

	// This web process would have handed the file over: signed in, the request reaches it
	let (status, body) = raw_get(
		&engine,
		"/node_modules/other/src/secret.ts",
		session.as_deref(),
	)
	.await;
	assert_eq!((status, body.as_str()), (200, "export const secret = 1\n"));
}

#[tokio::test]
async fn a_development_server_keeps_a_backup_made_after_the_start_under_a_modules_name() {
	let dir = scratch().canonicalize().unwrap_or_else(|e| panic!("{e}"));
	let backups = dir.join("data").join("backups");
	std::fs::create_dir_all(dir.join("src")).unwrap_or_else(|e| panic!("{e}"));

	let engine = Engine::start_dev(dir.clone(), &[]);
	let client = client();
	until_ready(&client, &engine).await;
	let session = engine.session().map(str::to_owned);

	// A backup written while the engine runs, and a second name for it among the modules that
	// says nothing of a database
	std::fs::create_dir_all(&backups).unwrap_or_else(|e| panic!("{e}"));
	let backup = backups.join("octarr-2026-02-01T00-00-00Z.db");
	std::fs::write(&backup, "SQLite format 3\0 of a backup").unwrap_or_else(|e| panic!("{e}"));
	std::fs::hard_link(&backup, dir.join("src").join("later.ts")).unwrap_or_else(|e| panic!("{e}"));

	for target in [
		"/src/later.ts".to_owned(),
		"/@id/src/later.ts".to_owned(),
		format!("/@fs{}/src/later.ts", dir.display()),
	] {
		let (status, body) = raw_get(&engine, &target, None).await;

		assert_eq!(
			(status, body.get(..16).unwrap_or(&body)),
			(303, ""),
			"{target}"
		);
	}

	// This web process would have handed the file over: signed in, the request reaches it
	let (status, body) = raw_get(&engine, "/src/later.ts", session.as_deref()).await;
	assert_eq!(status, 200);
	assert!(
		body.starts_with("SQLite format 3\0"),
		"{:?}",
		body.get(..32)
	);
}

#[tokio::test]
async fn a_development_server_keeps_a_copy_of_the_database_under_a_modules_name() {
	let dir = scratch().canonicalize().unwrap_or_else(|e| panic!("{e}"));
	std::fs::create_dir_all(dir.join("src")).unwrap_or_else(|e| panic!("{e}"));

	let engine = Engine::start_dev(dir.clone(), &[]);
	let client = client();
	until_ready(&client, &engine).await;
	let session = engine.session().map(str::to_owned);

	// A copy of the database and of its log among the modules, each the one name of its file
	let database = database_in(&dir);
	let copy = dir.join("src").join("copy.ts");
	let log = dir.join("src").join("log.ts");
	std::fs::copy(&database, &copy).unwrap_or_else(|e| panic!("{e}"));
	std::fs::copy(format!("{}-wal", database.display()), &log).unwrap_or_else(|e| panic!("{e}"));

	for target in [
		"/src/copy.ts".to_owned(),
		"/src/log.ts".to_owned(),
		"/@id/src/copy.ts".to_owned(),
		format!("/@fs{}", copy.display()),
	] {
		let (status, body) = raw_get(&engine, &target, None).await;

		assert_eq!(
			(status, body.get(..16).unwrap_or(&body)),
			(303, ""),
			"{target}"
		);
	}

	// This web process would have handed the file over: signed in, the request reaches it
	let (status, body) = raw_get(&engine, "/src/copy.ts", session.as_deref()).await;
	assert_eq!(status, 200);
	assert!(
		body.starts_with("SQLite format 3\0"),
		"{:?}",
		body.get(..32)
	);
}

#[tokio::test]
async fn a_development_server_keeps_the_database_whatever_it_is_called() {
	// A database among the source files and under a name of its own, as the settings allow
	let dir = scratch().canonicalize().unwrap_or_else(|e| panic!("{e}"));
	let source = dir.join("src");
	let database = source.join("state.sqlite");
	let backups = source.join("kept");
	std::fs::create_dir_all(&backups).unwrap_or_else(|e| panic!("{e}"));
	std::fs::write(source.join("page.js"), "export default 1\n").unwrap_or_else(|e| panic!("{e}"));
	std::fs::write(backups.join("monday.copy"), "SQLite format 3\0 of a backup")
		.unwrap_or_else(|e| panic!("{e}"));

	let engine = Engine::start_dev(
		dir.clone(),
		&[
			("OCTARR_DATABASE_PATH", &database.display().to_string()),
			("OCTARR_BACKUP_DIR", &backups.display().to_string()),
		],
	);
	let client = client();
	until_ready(&client, &engine).await;
	let session = engine.session().map(str::to_owned);

	assert!(database.is_file());
	assert!(source.join("state.sqlite-wal").is_file());

	// A module beside them still comes without a session
	let (status, body) = raw_get(&engine, "/src/page.js", None).await;
	assert_eq!((status, body.as_str()), (200, "export default 1\n"));

	for target in [
		"/src/state.sqlite".to_owned(),
		"/src/state.sqlite-wal".to_owned(),
		"/src/state.sqlite-shm".to_owned(),
		"/src/kept/monday.copy".to_owned(),
		"/@id/src/state.sqlite?import&raw".to_owned(),
		"/@id/src/kept/monday.copy?import&raw".to_owned(),
		format!("/@fs{}", database.display()),
		format!("/@fs{}-wal", database.display()),
		format!("/@fs{}/monday.copy", backups.display()),
	] {
		let (status, body) = raw_get(&engine, &target, None).await;

		assert_eq!(
			(status, body.get(..16).unwrap_or(&body)),
			(303, ""),
			"{target}"
		);
	}

	// This web process would have handed the file over: signed in, the request reaches it
	let (status, body) = raw_get(&engine, "/src/state.sqlite", session.as_deref()).await;
	assert_eq!(status, 200);
	assert!(
		body.starts_with("SQLite format 3\0"),
		"{:?}",
		body.get(..32)
	);
}

#[tokio::test]
async fn escapes_that_spell_no_text_never_reach_the_web_process() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;
	let session = engine.session().map(str::to_owned);

	// Escapes that do spell text pass as they are
	let (status, plain) = raw_get(&engine, "/echo?caf%C3%A9", session.as_deref()).await;
	assert_eq!(status, 200);
	assert!(plain.starts_with("GET /echo?caf%C3%A9\n"), "{plain}");

	for target in [
		// Among the built assets, which pass without a session
		"/_astro/%C0%AE%C0%AE/echo",
		"/_astro/main%FF.css",
		"/_astro/%ED%A0%80",
		// A page only a signed-in visitor gets
		"/settings/%C3",
		"/settings/account%80",
		"/echo/%E2%82",
	] {
		for cookie in [None, session.as_deref()] {
			let (status, body) = raw_get(&engine, target, cookie).await;

			// The engine's own answer, not the web process's and not a way to the sign-in page
			assert_eq!(
				(status, body.as_str()),
				(400, "Bad request\n"),
				"{target} with {cookie:?}"
			);
		}
	}
}

#[test]
fn development_is_refused_where_strangers_could_reach_the_source() {
	let dir = scratch();
	let settings = |extra: &[(&'static str, &str)]| -> Vec<(&'static str, String)> {
		[
			("OCTARR_WEB_COMMAND", "true"),
			("OCTARR_WEB_DIR", &dir.display().to_string()),
			("OCTARR_DATA_DIR", &dir.join("data").display().to_string()),
		]
		.into_iter()
		.chain(extra.iter().copied())
		.map(|(name, value)| (name, value.to_owned()))
		.collect()
	};

	let allowed = octarr(&settings(&[]))
		.args(["dev", "config", "check"])
		.output()
		.unwrap_or_else(|e| panic!("{e}"));
	assert_eq!(allowed.status.code(), Some(0), "{allowed:?}");

	for (extra, said) in [
		(
			("OCTARR_HOST", "0.0.0.0"),
			"octarr dev: needs OCTARR_HOST to be a loopback address, and it is \"0.0.0.0\"",
		),
		(
			("OCTARR_TRUST_PROXY", "10.0.0.2"),
			"octarr dev: can't be set together with OCTARR_TRUST_PROXY",
		),
		(
			("OCTARR_WEB_COMMAND", "bun src/start.ts"),
			"octarr dev: is for a development server, and the web process is the built app",
		),
	] {
		// Serving refuses as the check does, before it opens or starts anything
		for arguments in [&["dev", "config", "check"][..], &["dev"]] {
			let refused = octarr(&settings(&[extra]))
				.args(arguments)
				.output()
				.unwrap_or_else(|e| panic!("{e}"));
			let output = String::from_utf8_lossy(&refused.stderr).into_owned();

			assert_eq!(refused.status.code(), Some(1), "{extra:?}: {output}");
			assert!(
				output.starts_with("Invalid configuration:\n") && output.contains(said),
				"{extra:?}: {output}"
			);
		}
	}

	// A setting can't turn development on: wrapped around a release, it is refused, set empty too
	for value in ["1", ""] {
		for arguments in [&["config", "check"][..], &[]] {
			let refused = octarr(&settings(&[("OCTARR_WEB_DEV", value)]))
				.args(arguments)
				.output()
				.unwrap_or_else(|e| panic!("{e}"));
			let output = String::from_utf8_lossy(&refused.stderr).into_owned();

			assert_eq!(
				refused.status.code(),
				Some(1),
				"{value:?} {arguments:?}: {output}"
			);
			assert!(
				output.contains("OCTARR_WEB_DEV: is read by nothing"),
				"{value:?} {arguments:?}: {output}"
			);
		}
	}

	assert!(!dir.join("data").exists());
	let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn a_write_from_another_site_is_refused_before_it_reaches_anything() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;
	let session = engine.session().unwrap_or_default().to_owned();

	for (path, origin) in [
		("/logout", Some("https://evil.example")),
		("/upload", Some("https://evil.example")),
		("/api/passkeys/remove", Some("https://evil.example")),
		("/login", Some("https://evil.example")),
		// Another port of this machine is another site
		("/logout", Some("http://127.0.0.1:1")),
		// And a write that doesn't say where it came from is no page's
		("/logout", None),
	] {
		let mut request = Request::post(engine.url(path)).header("cookie", &session);

		if let Some(origin) = origin {
			request = request.header("origin", origin);
		}

		let (status, headers, body) = send(&client, request, TestBody::whole("id=x")).await;

		assert_eq!(
			(status, body.as_str()),
			(StatusCode::FORBIDDEN, "Cross-site request refused\n"),
			"{path} {origin:?}"
		);
		assert_eq!(header(&headers, "cache-control"), Some("private, no-store"));
	}

	// Nothing got as far as the web process, and the session is as it was
	let (_, _, received) = get(&client, &engine, "/received").await;
	assert_eq!(received, "0");
	assert_eq!(count(&engine, "SELECT count(*) FROM sessions"), 1);

	// The site's own page may
	let (status, _, body) = send(&client, engine.post("/upload"), TestBody::whole("abc")).await;
	assert_eq!((status, body.as_str()), (StatusCode::OK, "3"));
}

#[tokio::test]
async fn internal_routes_exist_only_for_the_web_process() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;
	let secret = secret_of(&client, &engine).await;
	let credentials = serde_json::json!({ "username": USERNAME, "password": PASSWORD }).to_string();
	let wrong = format!("{}0", &secret[..secret.len() - 1]);

	for request in [
		// A browser, signed in, on the site's own origin
		engine.post("/internal/auth/sign-in"),
		engine.post("/internal/auth/sign-out"),
		engine.get("/internal/auth/passkeys"),
		engine.get("/internal"),
		engine.get("/internal/anything"),
		// A guess at the secret, of the right length
		internal(
			&engine,
			"sign-in",
			if wrong == secret { "0" } else { &wrong },
		),
		internal(&engine, "sign-in", ""),
		// The right one, twice
		internal(&engine, "sign-in", &secret).header("x-octarr-engine", &secret),
	] {
		let (status, headers, body) =
			send(&client, request, TestBody::whole(credentials.clone())).await;

		assert_eq!(
			(status, body.as_str()),
			(StatusCode::NOT_FOUND, "Not found\n")
		);
		assert_security_headers(&headers);
	}

	// None of them signed anyone in or out
	assert_eq!(count(&engine, "SELECT count(*) FROM sessions"), 1);

	// With the secret it answers, with the typed result and the cookie to relay
	let (status, _, body) = send(
		&client,
		internal(&engine, "sign-in", &secret).header("x-forwarded-proto", "https"),
		TestBody::whole(credentials),
	)
	.await;
	let answer: Value = serde_json::from_str(&body).unwrap_or_else(|e| panic!("{e}: {body}"));
	assert_eq!(status, StatusCode::OK);
	assert_eq!(
		(&answer["ok"], &answer["location"]),
		(&Value::Bool(true), &Value::from("/"))
	);
	assert!(
		answer["setCookie"][0]
			.as_str()
			.is_some_and(|line| line.starts_with("octarr_session=") && line.contains("; Secure")),
		"{body}"
	);

	// A path of that prefix the engine has no route for is not the web process's either
	let (status, _, body) = send(
		&client,
		Request::get(engine.url("/internal/echo")).header("x-octarr-engine", &secret),
		TestBody::empty(),
	)
	.await;
	assert_eq!(
		(status, body.as_str()),
		(StatusCode::NOT_FOUND, "Not found\n")
	);

	// And the secret is in no log
	assert!(!engine.output().contains(&secret));
}

#[tokio::test]
async fn who_is_signed_in_is_never_the_clients_word() {
	use base64::Engine as _;

	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;
	let forged = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
		r#"{"id":"00000000-0000-0000-0000-000000000000","username":"mallory","role":"admin"}"#,
	);

	// Signed out, on a page that is open to anyone: the child is told of nobody
	for request in [
		Request::get(engine.url("/login")).header("x-octarr-user", &forged),
		Request::get(engine.url("/login"))
			.header("x-octarr-user", &forged)
			.header("X-Octarr-User", &forged),
		Request::get(engine.url("/login"))
			.header("x-octarr-user", &forged)
			.header("x-octarr-engine", "guess"),
		// Named in `Connection`, so a proxy would drop it: the engine's own must not go with it
		Request::get(engine.url("/login"))
			.header("x-octarr-user", &forged)
			.header("connection", "x-octarr-user"),
	] {
		let (status, _, echoed) = send(&client, request, TestBody::empty()).await;

		assert_eq!(status, StatusCode::OK);
		assert!(!echoed.contains("x-octarr-user"), "{echoed}");
		assert!(!echoed.contains(&forged), "{echoed}");
	}

	// Signed in: told of the session's user, once, whatever was sent
	for request in [
		engine.get("/echo").header("x-octarr-user", &forged),
		engine
			.get("/echo")
			.header("x-octarr-user", &forged)
			.header("connection", "x-octarr-user"),
	] {
		let (_, _, echoed) = send(&client, request, TestBody::empty()).await;

		assert_eq!(
			said_user(&echoed),
			Some((USERNAME.to_owned(), "admin".to_owned()))
		);
		assert_eq!(echoed.matches("x-octarr-user: ").count(), 1, "{echoed}");
		assert!(!echoed.contains(&forged), "{echoed}");
	}

	// A session that ended tells the child of nobody either
	let (status, _, _) = send(&client, engine.post("/logout"), TestBody::empty()).await;
	assert_eq!(status, StatusCode::SEE_OTHER);
	let (status, headers, _) = send(
		&client,
		engine.get("/echo").header("x-octarr-user", &forged),
		TestBody::empty(),
	)
	.await;
	assert_eq!(
		(status, header(&headers, "location")),
		(StatusCode::SEE_OTHER, Some("/login?next=%2Fecho"))
	);
}

#[tokio::test]
async fn signing_in_out_and_changing_the_password_through_the_pages() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;
	let new_password = "a much better password";

	// Wrong, then right: the same words for a wrong password and an unknown user
	let (status, headers, body) = sign_in(&client, &engine, USERNAME, "not the password").await;
	assert_eq!(
		(status, body.as_str()),
		(
			StatusCode::UNAUTHORIZED,
			"That username and password don't match."
		)
	);
	assert_eq!(session_of(&headers), None);
	let (status, _, body) = sign_in(&client, &engine, "nobody", PASSWORD).await;
	assert_eq!(
		(status, body.as_str()),
		(
			StatusCode::UNAUTHORIZED,
			"That username and password don't match."
		)
	);

	let (status, headers, _) = send(
		&client,
		engine.anonymous_post("/login?next=%2Fecho%3Fpage%3D2"),
		form(&[("username", "ALEX"), ("password", PASSWORD)]),
	)
	.await;
	assert_eq!(
		(status, header(&headers, "location")),
		(StatusCode::SEE_OTHER, Some("/echo?page=2"))
	);
	let other = session_of(&headers).unwrap_or_else(|| panic!("{headers:?}"));
	assert_eq!(count(&engine, "SELECT count(*) FROM sessions"), 2);

	// The password: the current one is asked for, and the other device is signed out with the change
	let change = |current: &str, next: &str| {
		let typed = form(&[("current", current), ("next", next)]);

		send(&client, engine.post("/settings/password"), typed)
	};
	let (status, _, body) = change("not the password", new_password).await;
	assert_eq!(
		(status, body.as_str()),
		(StatusCode::FORBIDDEN, "That isn't your current password.")
	);
	let (status, _, body) = change(PASSWORD, "short").await;
	assert_eq!(
		(status, body.as_str()),
		(
			StatusCode::UNPROCESSABLE_ENTITY,
			"Use at least 10 characters."
		)
	);
	let (status, _, body) = change(PASSWORD, new_password).await;
	assert_eq!(status, StatusCode::OK, "{body}");

	let (status, _, _) = get(&client, &engine, "/echo").await;
	assert_eq!(status, StatusCode::OK);
	let (status, _, _) = send(
		&client,
		Request::get(engine.url("/echo")).header("cookie", &other),
		TestBody::empty(),
	)
	.await;
	assert_eq!(status, StatusCode::SEE_OTHER);
	assert_eq!(count(&engine, "SELECT count(*) FROM sessions"), 1);

	let (status, _, _) = sign_in(&client, &engine, USERNAME, PASSWORD).await;
	assert_eq!(status, StatusCode::UNAUTHORIZED);
	let (status, _, _) = sign_in(&client, &engine, USERNAME, new_password).await;
	assert_eq!(status, StatusCode::SEE_OTHER);

	// Signing out ends this session and its cookie; the other one stays
	let (status, headers, _) = send(&client, engine.post("/logout"), TestBody::empty()).await;
	assert_eq!(
		(
			status,
			header(&headers, "location"),
			header(&headers, "set-cookie")
		),
		(
			StatusCode::SEE_OTHER,
			Some("/login"),
			Some("octarr_session=; Max-Age=0; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT")
		)
	);
	let (status, _, _) = get(&client, &engine, "/echo").await;
	assert_eq!(status, StatusCode::SEE_OTHER);
	assert_eq!(count(&engine, "SELECT count(*) FROM sessions"), 1);

	// The hash is argon2id, and no password is in the database or the log
	let hash: String = sqlite(&database_in(&engine.dir))
		.query_row("SELECT password_hash FROM users", [], |row| row.get(0))
		.unwrap_or_else(|e| panic!("{e}"));
	assert!(
		hash.starts_with("$argon2id$v=19$m=65536,t=2,p=1$"),
		"{hash}"
	);
	let output = engine.output();
	assert!(
		!output.contains(PASSWORD) && !output.contains(new_password),
		"{output}"
	);
}

#[tokio::test]
async fn a_burst_of_wrong_passwords_sent_together_is_stopped_at_five() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;
	let mut burst = tokio::task::JoinSet::new();

	for _ in 0..40 {
		let client = client.clone();
		let request = engine.anonymous_post("/login");

		burst.spawn(async move {
			let typed = form(&[("username", USERNAME), ("password", "not the password")]);

			send(&client, request, typed).await
		});
	}

	let answers = burst.join_all().await;
	let with = |status: StatusCode| answers.iter().filter(|answer| answer.0 == status).count();

	assert_eq!(
		(
			with(StatusCode::UNAUTHORIZED),
			with(StatusCode::TOO_MANY_REQUESTS)
		),
		(5, 35),
		"{:?}",
		answers.iter().map(|answer| answer.0).collect::<Vec<_>>()
	);
	assert!(answers.iter().all(|answer| session_of(&answer.1).is_none()));

	// The right password waits too, in words that say how long
	let (status, headers, body) = sign_in(&client, &engine, USERNAME, PASSWORD).await;
	assert_eq!(
		(status, body.as_str()),
		(
			StatusCode::TOO_MANY_REQUESTS,
			"Too many attempts. Try again in 15 min."
		)
	);
	assert_eq!(session_of(&headers), None);
	assert_eq!(count(&engine, "SELECT count(*) FROM sessions"), 1);

	// Counted per user name: another name from the same address is not locked out with it
	let (status, _, _) = sign_in(&client, &engine, "sam", "not the password").await;
	assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn of_setups_sent_together_one_makes_the_account() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_up(&client, &engine).await;
	let mut setups = tokio::task::JoinSet::new();

	for number in 0..12 {
		let client = client.clone();
		let request = engine.anonymous_post("/setup");

		setups.spawn(async move {
			let username = format!("user-{number}");
			let typed = form(&[
				("code", SETUP_CODE),
				("username", &username),
				("password", PASSWORD),
			]);

			send(&client, request, typed).await
		});
	}

	let answers = setups.join_all().await;
	let won: Vec<&Answer> = answers
		.iter()
		.filter(|answer| session_of(&answer.1).is_some())
		.collect();

	assert_eq!(
		won.len(),
		1,
		"{:?}",
		answers.iter().map(|answer| answer.0).collect::<Vec<_>>()
	);
	assert_eq!(won[0].0, StatusCode::SEE_OTHER);

	for (status, headers, body) in &answers {
		if session_of(headers).is_none() {
			// Told that setup is done, or, once the gate knew of the account, sent to sign in
			assert!(
				(*status == StatusCode::CONFLICT
					&& body == "Setup is already done. Sign in instead.")
					|| (*status == StatusCode::SEE_OTHER
						&& header(headers, "location") == Some("/login")),
				"{status} {body}"
			);
		}
	}

	assert_eq!(count(&engine, "SELECT count(*) FROM users"), 1);
	assert_eq!(count(&engine, "SELECT count(*) FROM sessions"), 1);
}

#[tokio::test]
async fn of_two_password_changes_sent_together_one_wins() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;
	let here = engine.session().unwrap_or_default().to_owned();
	let (_, headers, _) = sign_in(&client, &engine, USERNAME, PASSWORD).await;
	let there = session_of(&headers).unwrap_or_else(|| panic!("{headers:?}"));
	let mut changes = tokio::task::JoinSet::new();

	for (session, next) in [
		(here.clone(), "the first new password"),
		(there.clone(), "the second new password"),
	] {
		let client = client.clone();
		let request = engine
			.anonymous_post("/settings/password")
			.header("cookie", session.clone());

		changes.spawn(async move {
			let typed = form(&[("current", PASSWORD), ("next", next)]);

			(send(&client, request, typed).await.0, session, next)
		});
	}

	let outcomes = changes.join_all().await;
	let won: Vec<&(StatusCode, String, &str)> = outcomes
		.iter()
		.filter(|outcome| outcome.0 == StatusCode::OK)
		.collect();

	assert_eq!(won.len(), 1, "{outcomes:?}");

	for (status, _, _) in &outcomes {
		// Beaten to the write (409), checked after it (403), or signed out by it before it got
		// to ask (401)
		assert!(
			matches!(status.as_u16(), 200 | 401 | 403 | 409),
			"{outcomes:?}"
		);
	}

	// The winner's password is the password, and the winner's session the one left
	let (_, winner, password) = won[0];
	assert_eq!(count(&engine, "SELECT count(*) FROM sessions"), 1);

	for session in [&here, &there] {
		let (status, _, _) = send(
			&client,
			Request::get(engine.url("/echo")).header("cookie", session),
			TestBody::empty(),
		)
		.await;
		let expected = if session == winner {
			StatusCode::OK
		} else {
			StatusCode::SEE_OTHER
		};

		assert_eq!(status, expected);
	}

	let (status, _, _) = sign_in(&client, &engine, USERNAME, PASSWORD).await;
	assert_eq!(status, StatusCode::UNAUTHORIZED);
	let (status, _, _) = sign_in(&client, &engine, USERNAME, password).await;
	assert_eq!(status, StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn no_session_opened_with_the_old_password_outlives_a_change() {
	// Each sign-in from an address of its own, as a proxy reports them, so the limiter stays out
	let engine = Engine::start(&[("OCTARR_TRUST_PROXY", "127.0.0.1")], None);
	let client = client();
	until_ready(&client, &engine).await;
	let mut racing = tokio::task::JoinSet::new();

	for number in 0..16 {
		let signing_in = client.clone();
		let request = engine
			.anonymous_post("/login")
			.header("x-forwarded-for", format!("10.0.1.{number}"));

		racing.spawn(async move {
			let typed = form(&[("username", USERNAME), ("password", PASSWORD)]);

			session_of(&send(&signing_in, request, typed).await.1)
		});

		if number == 6 {
			let client = client.clone();
			let request = engine.post("/settings/password");

			racing.spawn(async move {
				let typed = form(&[("current", PASSWORD), ("next", "a much better password")]);
				let (status, _, body) = send(&client, request, typed).await;

				assert_eq!(status, StatusCode::OK, "{body}");
				None
			});
		}
	}

	let opened: Vec<String> = racing.join_all().await.into_iter().flatten().collect();

	// Whatever the old password opened before the change, the change ended; whatever was being
	// checked when it landed never opened
	assert_eq!(count(&engine, "SELECT count(*) FROM sessions"), 1);

	for session in &opened {
		let (status, _, _) = send(
			&client,
			Request::get(engine.url("/echo")).header("cookie", session),
			TestBody::empty(),
		)
		.await;

		assert_eq!(status, StatusCode::SEE_OTHER, "{session}");
	}

	let (status, _, _) = get(&client, &engine, "/echo").await;
	assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn a_session_that_was_signed_out_opens_nothing_however_the_requests_race() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;
	let mut racing = tokio::task::JoinSet::new();

	for number in 0..24 {
		let client = client.clone();
		let request = if number == 8 {
			engine.post("/logout")
		} else {
			engine.get("/echo")
		};

		racing.spawn(async move { send(&client, request, TestBody::empty()).await });
	}

	for (status, _, echoed) in racing.join_all().await {
		// Before the sign-out a page for the user, after it the way to sign in, never an error
		// and never a page for nobody
		match status {
			StatusCode::OK => assert_eq!(
				said_user(&echoed),
				Some((USERNAME.to_owned(), "admin".to_owned())),
				"{echoed}"
			),
			status => assert_eq!(status, StatusCode::SEE_OTHER, "{echoed}"),
		}
	}

	assert_eq!(count(&engine, "SELECT count(*) FROM sessions"), 0);
	let (status, headers, _) = get(&client, &engine, "/echo").await;
	assert_eq!(
		(status, header(&headers, "location")),
		(StatusCode::SEE_OTHER, Some("/login?next=%2Fecho"))
	);
	let (status, _, body) =
		send(&client, engine.get("/settings/passkeys"), TestBody::empty()).await;
	assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
}

// ---------- the database and the jobs ----------

/// Where an engine started in `dir` keeps its database.
fn database_in(dir: &Path) -> PathBuf {
	dir.join("data").join("octarr.db")
}

/// A database at `path` as an engine leaves it: every table of the head, cleanly closed.
async fn engines_database(path: &Path) {
	std::fs::create_dir_all(
		path.parent()
			.unwrap_or_else(|| panic!("{}", path.display())),
	)
	.unwrap_or_else(|e| panic!("{e}"));

	let db = Database::open(path, DbOptions::default())
		.await
		.unwrap_or_else(|e| panic!("{e}"));
	db.migrate(&[]).await.unwrap_or_else(|e| panic!("{e}"));
	db.close().await.unwrap_or_else(|e| panic!("{e}"));
}

/// Opens a database file directly, beside whatever engine has it open.
fn sqlite(path: &Path) -> rusqlite::Connection {
	rusqlite::Connection::open(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The names of the tables in the database at `path`, sorted.
fn tables(path: &Path) -> Vec<String> {
	let connection = sqlite(path);
	let mut statement = connection
		.prepare("SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name")
		.unwrap_or_else(|e| panic!("{e}"));

	statement
		.query_map([], |row| row.get(0))
		.and_then(Iterator::collect)
		.unwrap_or_else(|e| panic!("{e}"))
}

/// The size of the file beside the database whose name ends in `suffix`, when there is one.
fn beside(database: &Path, suffix: &str) -> Option<u64> {
	let mut path = database.as_os_str().to_owned();
	path.push(suffix);

	std::fs::metadata(path).ok().map(|file| file.len())
}

/// Asserts that a boot failed with one line that has every one of `parts`, and that the web
/// process was never started.
fn assert_refused_to_boot(code: Option<i32>, output: &str, parts: &[&str]) {
	assert_eq!(code, Some(1), "{output}");
	assert_eq!(output.lines().count(), 1, "{output}");
	assert!(output.starts_with("[engine] "), "{output}");

	for part in parts {
		assert!(output.contains(part), "no {part:?} in:\n{output}");
	}

	assert!(!output.contains("fake-child"), "{output}");
}

/// Every table a fresh database holds once the head and every service migrated it.
const TABLES: [&str; 72] = [
	"action_attempt_resets",
	"action_ledger",
	"action_modes",
	"action_outages",
	"action_rules",
	"action_settings",
	"api_tokens",
	"decision_notifications",
	"decisions",
	"downloads_heartbeat",
	"healer_advice",
	"healer_aliases",
	"healer_apps",
	"healer_contracts",
	"healer_dead_ends",
	"healer_desired",
	"healer_download_files",
	"healer_drift",
	"healer_episodes",
	"healer_files",
	"healer_forced_grabs",
	"healer_heartbeat",
	"healer_held_items",
	"healer_holds",
	"healer_import_hooks",
	"healer_import_plans",
	"healer_import_reviews",
	"healer_import_runs",
	"healer_import_searches",
	"healer_import_steps",
	"healer_incidents",
	"healer_items",
	"healer_merges",
	"healer_movies",
	"healer_outcome_files",
	"healer_outcome_findings",
	"healer_outcome_grabs",
	"healer_outcome_meta",
	"healer_outcome_proposals",
	"healer_outside_changes",
	"healer_own_created",
	"healer_passes",
	"healer_preferences",
	"healer_queue",
	"healer_runtime_incidents",
	"healer_seasons",
	"healer_series",
	"healer_settings_snapshots",
	"healer_space",
	"healer_stopgaps",
	"healer_swaps",
	"healer_swarm_watch",
	"healer_timelines",
	"healer_transfer_verdicts",
	"healer_transfers",
	"healer_unknown_messages",
	"healer_wanted",
	"healer_wanted_lists",
	"healer_watched",
	"healer_watched_at",
	"healer_watched_reads",
	"healer_webhooks",
	"job_leases",
	"job_runs",
	"passkey_challenges",
	"passkeys",
	"saved_apps",
	"schema_migrations",
	"sessions",
	"settings",
	// SQLite's own, kept for the healer's incident ids, which are never given twice
	"sqlite_sequence",
	"users",
];

#[tokio::test]
async fn opens_and_migrates_the_database_before_the_web_process_starts() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;

	let database = database_in(&engine.dir);
	assert_eq!(tables(&database), TABLES);
	assert_in_order(
		&engine.output(),
		&[
			&format!(
				"[engine] database {} open, migrations applied: core 0001_init, core 0002_auth, \
				 core 0003_api_tokens, core 0004_action_kernel, core 0005_decision_successor, core \
				 0006_saved_apps, healer 0001_heartbeat, healer 0002_observe, healer 0003_holds, \
				 healer 0004_import_reviews, healer 0005_releases_runtime, healer 0006_outcomes, \
				 healer 0007_incident_ids, healer 0008_library_status, healer 0009_series_type, downloads 0001_heartbeat\n",
				database.display()
			),
			"[engine] jobs scheduled: core/actions-sweep, core/actions-watch, core/apps-health, \
			 core/db-maintenance, core/job-runs-prune, core/notify, core/sessions-sweep, \
			 downloads/heartbeat, healer/heal, healer/heartbeat, healer/import, healer/outcomes, \
			 healer/reconcile, healer/runtime\n",
			"fake-child: listening on ",
		],
	);

	// Ready means the database answers too, and the details say so
	let (status, _, body) = send(
		&client,
		engine
			.get("/readyz")
			.header("authorization", format!("Bearer {TOKEN}")),
		TestBody::empty(),
	)
	.await;
	assert_eq!(
		(status, body.as_str()),
		(
			StatusCode::OK,
			"{\"status\":\"ready\",\"checks\":{\"web\":true,\"database\":true}}\n"
		)
	);

	// Both jobs are known to the metrics before either has run, and nothing runs at boot
	let metrics = scrape(&client, &engine).await;

	for line in [
		"octarr_job_running{owner=\"core\",job=\"db-maintenance\"} 0\n",
		"octarr_job_running{owner=\"core\",job=\"job-runs-prune\"} 0\n",
	] {
		assert!(metrics.contains(line), "no {line:?} in:\n{metrics}");
	}
	// Only the first look at the apps runs at boot
	assert!(
		!metrics
			.lines()
			.any(|line| line.starts_with("octarr_job_runs_total{")
				&& !line.contains("job=\"apps-health\"")),
		"{metrics}"
	);

	let size: f64 = metrics
		.lines()
		.find_map(|line| line.strip_prefix("octarr_database_size_bytes "))
		.and_then(|size| size.parse().ok())
		.unwrap_or_else(|| panic!("no octarr_database_size_bytes in:\n{metrics}"));
	assert!(size >= 4096.0, "{size}");

	// A second boot finds the schema there and applies nothing
	engine.signal("TERM");
	let dir = engine.dir.clone();
	let (code, output) = engine.keep().wait(Duration::from_secs(10));
	assert_eq!(code, Some(0), "{output}");

	let engine = Engine::start_in(dir, &[], None);
	until_ready(&client, &engine).await;
	assert!(
		engine.output().contains(&format!(
			"[engine] database {} open, schema up to date\n",
			database.display()
		)),
		"{}",
		engine.output()
	);
}

#[tokio::test]
async fn a_database_ahead_of_the_binary_stops_the_boot_before_the_web_process() {
	let dir = scratch();
	let database = database_in(&dir);
	engines_database(&database).await;
	// What a newer octarr leaves behind: a migration this binary has never heard of
	sqlite(&database)
		.execute(
			"INSERT INTO schema_migrations (owner, version, name, checksum, applied_at)
				VALUES ('core', 7, 'later', 'unknown', 0)",
			[],
		)
		.unwrap_or_else(|e| panic!("{e}"));

	let engine = Engine::start_in(dir, &[], None);
	let web_port = engine.web_port;
	let (code, output) = engine.wait(Duration::from_secs(10));

	assert_refused_to_boot(
		code,
		&output,
		&[
			&format!("[engine] cannot migrate {}: ", database.display()),
			"the database has migration 7 of core, but this binary only knows up to 6",
		],
	);
	// Nothing was left listening where the web process would be
	assert!(
		std::net::TcpStream::connect(("127.0.0.1", web_port)).is_err(),
		"{output}"
	);
}

#[tokio::test]
async fn a_database_that_is_not_the_engines_stops_the_boot_and_is_left_as_it_was() {
	let dir = scratch();
	let database = database_in(&dir);
	std::fs::create_dir_all(dir.join("data")).unwrap_or_else(|e| panic!("{e}"));
	// Some other program's file: a table of the same name, in another shape
	sqlite(&database)
		.execute_batch(
			"CREATE TABLE schema_migrations (name TEXT PRIMARY KEY, applied_at INTEGER NOT NULL);
			CREATE TABLE users (id TEXT PRIMARY KEY);
			INSERT INTO schema_migrations VALUES ('0001_init', 0);",
		)
		.unwrap_or_else(|e| panic!("{e}"));

	let engine = Engine::start_in(dir.clone(), &[], None);
	let (code, output) = engine.keep().wait(Duration::from_secs(10));

	assert_refused_to_boot(
		code,
		&output,
		&[&format!("cannot migrate {}", database.display())],
	);
	assert_eq!(tables(&database), ["schema_migrations", "users"]);

	let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn a_shutdown_stops_the_jobs_then_closes_the_database_after_the_web_process() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;

	let database = database_in(&engine.dir);
	let dir = engine.dir.clone();
	// While the engine runs the database is in WAL mode, with its log beside it
	assert!(beside(&database, "-wal").is_some(), "{}", engine.output());

	let signalled = Instant::now();
	engine.signal("TERM");
	let (code, output) = engine.keep().wait(Duration::from_secs(10));
	let took = signalled.elapsed();

	assert_eq!(code, Some(0), "{output}");
	assert_in_order(
		&output,
		&[
			"fake-child: SIGTERM\n",
			"[engine] web process exited with code 0\n",
			"[engine] jobs stopped\n",
			"[engine] database closed\n",
			"[engine] stopped in ",
		],
	);
	assert!(took < Duration::from_secs(5), "{took:?}");

	// A clean close checkpoints the log into the file and removes it, and the shared memory
	// with it: the one file is the whole database
	assert_eq!(beside(&database, "-wal"), None);
	assert_eq!(beside(&database, "-shm"), None);

	let connection = sqlite(&database);
	let sound: String = connection
		.query_row("PRAGMA integrity_check", [], |row| row.get(0))
		.unwrap_or_else(|e| panic!("{e}"));
	let migrations: i64 = connection
		.query_row(
			"SELECT count(*) FROM schema_migrations WHERE owner = 'core'",
			[],
			|row| row.get(0),
		)
		.unwrap_or_else(|e| panic!("{e}"));
	assert_eq!((sound.as_str(), migrations), ("ok", 6));
	// No job was running, so none left its lease behind
	let leases: i64 = connection
		.query_row("SELECT count(*) FROM job_leases", [], |row| row.get(0))
		.unwrap_or_else(|e| panic!("{e}"));
	assert_eq!(leases, 0);

	drop(connection);
	let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn a_database_that_cannot_be_closed_cleanly_is_not_a_clean_exit() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;

	// Another process is in the middle of reading the file, and stays there: the engine can't
	// put the write-ahead log back into it
	let reader = sqlite(&database_in(&engine.dir));
	reader
		.execute_batch("BEGIN; SELECT count(*) FROM schema_migrations")
		.unwrap_or_else(|e| panic!("{e}"));

	let signalled = Instant::now();
	engine.signal("TERM");
	let (code, output) = engine.wait(Duration::from_secs(20));
	let took = signalled.elapsed();

	// Everything else stopped as ever, and in time; the exit says something was left undone
	assert_eq!(code, Some(1), "{output}");
	assert_in_order(
		&output,
		&[
			"[engine] web process exited with code 0\n",
			"[engine] jobs stopped\n",
			"[engine] closing the database: the WAL checkpoint could not finish",
			"[engine] stopped in ",
		],
	);
	assert!(!output.contains("[engine] database closed"), "{output}");
	assert!(took < Duration::from_secs(10), "{took:?}");

	drop(reader);
}

#[tokio::test]
async fn the_web_process_is_told_nothing_of_the_database_and_opens_no_file_of_it() {
	let dir = scratch();
	let database = dir.join("elsewhere").join("engine.db");
	let backups = dir.join("copies");
	let engine = Engine::start_in(
		dir.clone(),
		&[
			("OCTARR_DATABASE_PATH", &database.display().to_string()),
			("OCTARR_BACKUP_DIR", &backups.display().to_string()),
			("OCTARR_BACKUP_KEEP", "3"),
		],
		None,
	);
	let client = client();
	until_ready(&client, &engine).await;

	// The engine's file is where it was told to be, in a directory it made, with the account in it
	assert!(database.is_file(), "{}", engine.output());
	let users: i64 = sqlite(&database)
		.query_row("SELECT count(*) FROM users", [], |row| row.get(0))
		.unwrap_or_else(|e| panic!("{e}"));
	assert_eq!(users, 1);

	let (_, _, env) = get(&client, &engine, "/env").await;

	for engines in [
		"OCTARR_DATABASE_PATH",
		"engine.db",
		"OCTARR_BACKUP_DIR",
		"OCTARR_BACKUP_KEEP",
		"copies",
		"accounts.db",
	] {
		assert!(!env.contains(engines), "{engines:?} in:\n{env}");
	}

	// And the data directory, which nothing was told to use, holds no database of anyone's
	let left: Vec<String> = std::fs::read_dir(dir.join("data"))
		.into_iter()
		.flatten()
		.filter_map(Result::ok)
		.map(|entry| entry.file_name().to_string_lossy().into_owned())
		.collect();
	assert_eq!(left, Vec::<String>::new());
}

#[test]
fn a_data_directory_that_cannot_be_made_stops_the_boot() {
	let dir = scratch();
	let file = dir.join("file");
	std::fs::write(&file, "in the way").unwrap_or_else(|e| panic!("{e}"));
	let data = file.join("data");

	let engine = Engine::start_in(
		dir,
		&[("OCTARR_DATA_DIR", &data.display().to_string())],
		None,
	);
	let (code, output) = engine.wait(Duration::from_secs(10));

	assert_refused_to_boot(
		code,
		&output,
		&[&format!(
			"[engine] cannot create the data directory {}: ",
			data.display()
		)],
	);
}

#[test]
fn a_data_directory_that_cannot_be_written_stops_the_boot() {
	use std::os::unix::fs::PermissionsExt as _;

	let dir = scratch();
	let data = dir.join("data");
	std::fs::create_dir_all(&data).unwrap_or_else(|e| panic!("{e}"));
	std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o555))
		.unwrap_or_else(|e| panic!("{e}"));

	// Whoever may write anywhere (root) can't have a directory closed to them this way
	if std::fs::write(data.join("probe"), "").is_ok() {
		let _ = std::fs::remove_dir_all(dir);
		return;
	}

	let engine = Engine::start_in(dir, &[], None);
	let (code, output) = engine.wait(Duration::from_secs(10));

	assert_refused_to_boot(
		code,
		&output,
		&[
			&format!("[engine] cannot open {}", data.join("octarr.db").display()),
			&format!("octarr must be able to write to {}\n", data.display()),
		],
	);
}

/// A job that is overdue runs half a minute after the boot, however overdue: the one wait in real
/// time here that long, for the one proof that a run of the real runner reaches the log, the
/// metrics and the backup directory.
#[tokio::test]
async fn an_overdue_job_runs_and_shows_in_the_log_and_the_metrics() {
	let dir = scratch();
	let database = database_in(&dir);
	engines_database(&database).await;
	// The three jobs last ran two days ago, for a second and a half, and a sign-in challenge of
	// back then was never answered
	sqlite(&database)
		.execute_batch(
			"INSERT INTO job_runs (owner, job, started_at, ended_at, duration_ms, outcome)
				SELECT 'core', job, ended - 1500, ended, 1500, 'succeeded'
				FROM (SELECT (unixepoch() - 2 * 86400) * 1000 AS ended),
					(SELECT 'db-maintenance' AS job UNION ALL SELECT 'job-runs-prune'
						UNION ALL SELECT 'sessions-sweep');
			INSERT INTO passkey_challenges (id, purpose, state, session_id, expires_at)
				VALUES ('stale', 'authentication', '{}', NULL, 1);",
		)
		.unwrap_or_else(|e| panic!("{e}"));

	let engine = Engine::start_in(dir, &[("OCTARR_BACKUP_KEEP", "2")], None);
	let client = client();
	until_ready(&client, &engine).await;

	// What the database remembers is in the metrics before anything runs
	let metrics = scrape(&client, &engine).await;

	for line in [
		"octarr_job_last_duration_seconds{owner=\"core\",job=\"db-maintenance\"} 1.5\n",
		"octarr_job_last_duration_seconds{owner=\"core\",job=\"job-runs-prune\"} 1.5\n",
	] {
		assert!(metrics.contains(line), "no {line:?} in:\n{metrics}");
	}
	// Only the first look at the apps runs at boot
	assert!(
		!metrics
			.lines()
			.any(|line| line.starts_with("octarr_job_runs_total{")
				&& !line.contains("job=\"apps-health\"")),
		"{metrics}"
	);

	let started = Instant::now();
	let finished = |output: &str| {
		output.contains("[engine] job core/db-maintenance succeeded in ")
			&& output.contains("[engine] job core/job-runs-prune succeeded in ")
			&& output.contains("[engine] job core/sessions-sweep succeeded in ")
	};

	while !finished(&engine.output()) {
		assert!(
			started.elapsed() < Duration::from_secs(50),
			"the jobs never ran:\n{}",
			engine.output()
		);
		tokio::time::sleep(Duration::from_millis(100)).await;
	}

	let metrics = scrape(&client, &engine).await;

	for line in [
		"octarr_job_runs_total{owner=\"core\",job=\"db-maintenance\",outcome=\"succeeded\"} 1\n",
		"octarr_job_runs_total{owner=\"core\",job=\"job-runs-prune\",outcome=\"succeeded\"} 1\n",
		"octarr_job_runs_total{owner=\"core\",job=\"sessions-sweep\",outcome=\"succeeded\"} 1\n",
		"octarr_job_running{owner=\"core\",job=\"db-maintenance\"} 0\n",
	] {
		assert!(metrics.contains(line), "no {line:?} in:\n{metrics}");
	}

	// The sweep took what had expired, and left the session of the browser that is signed in
	assert_eq!(count(&engine, "SELECT count(*) FROM passkey_challenges"), 0);
	assert_eq!(count(&engine, "SELECT count(*) FROM sessions"), 1);
	assert!(
		!metrics.contains(
			"octarr_job_last_duration_seconds{owner=\"core\",job=\"db-maintenance\"} 1.5\n"
		),
		"{metrics}"
	);

	// The backup is a database of its own, with what the engine's had
	let backups: Vec<PathBuf> = std::fs::read_dir(engine.dir.join("data").join("backups"))
		.unwrap_or_else(|e| panic!("{e}"))
		.filter_map(|entry| entry.ok().map(|entry| entry.path()))
		.collect();
	let [backup] = &backups[..] else {
		panic!("{backups:?}");
	};
	assert!(
		tables(backup).contains(&"job_runs".to_owned()),
		"{backup:?}"
	);

	engine.signal("TERM");
	let (code, output) = engine.wait(Duration::from_secs(10));
	assert_eq!(code, Some(0), "{output}");
}

// ---------- the commands ----------

#[tokio::test]
async fn healthcheck_exits_with_the_engines_health() {
	let engine = Engine::start(&[], None);
	until_ready(&client(), &engine).await;

	let healthy = engine.run(&["healthcheck"]);
	assert_eq!(healthy.status.code(), Some(0), "{healthy:?}");
	assert!(
		healthy.stdout.is_empty() && healthy.stderr.is_empty(),
		"{healthy:?}"
	);

	// The same settings, with nobody listening any more
	engine.signal("TERM");
	let started = Instant::now();
	let mut engine = engine;

	while engine.is_running() {
		assert!(started.elapsed() < Duration::from_secs(10));
		tokio::time::sleep(Duration::from_millis(20)).await;
	}

	let down = engine.run(&["healthcheck"]);
	assert_eq!(down.status.code(), Some(1), "{down:?}");
	assert!(
		String::from_utf8_lossy(&down.stderr).starts_with(&format!(
			"octarr healthcheck: cannot connect to 127.0.0.1:{}: ",
			engine.port
		)),
		"{down:?}"
	);
}

#[test]
fn config_check_reports_every_problem_and_serving_refuses_the_same() {
	let dir = scratch();
	let valid = [
		("OCTARR_WEB_COMMAND", "true".to_owned()),
		("OCTARR_WEB_DIR", dir.display().to_string()),
		("OCTARR_DATA_DIR", dir.join("data").display().to_string()),
	];

	let checked = octarr(&valid)
		.args(["config", "check"])
		.output()
		.unwrap_or_else(|e| panic!("{e}"));
	assert_eq!(checked.status.code(), Some(0), "{checked:?}");
	assert_eq!(
		String::from_utf8_lossy(&checked.stdout),
		"The settings are valid.\nOCTARR_CONFIG_DIR is not set: no apps are configured.\n"
	);
	assert!(checked.stderr.is_empty(), "{checked:?}");
	// It reads the settings and nothing else: no directory, no database
	assert!(!dir.join("data").exists());

	let invalid = [
		("OCTARR_PORT", "seventy".to_owned()),
		("OCTARR_PUBLIC_ORIGIN", "octarr.example".to_owned()),
		("OCTARR_TRUST_PROXY", "10.0.0.2, proxy.lan".to_owned()),
		("OCTARR_METRICS_TOKEN", "hunter2".to_owned()),
		("OCTARR_WEB_COMMAND", "true".to_owned()),
		("OCTARR_WEB_DIR", dir.display().to_string()),
		("OCTARR_WEB_LIVENESS_FAILURES", "0".to_owned()),
		("OCTARR_BACKUP_KEEP", "none".to_owned()),
	];
	let expected = "Invalid configuration:\n\
		OCTARR_PUBLIC_ORIGIN: \"octarr.example\" is not a URL\n\
		OCTARR_TRUST_PROXY: \"proxy.lan\" is not an IP address or a network such as 10.0.0.0/24\n\
		OCTARR_PORT: \"seventy\" is not a port number from 1 to 65535\n\
		OCTARR_BACKUP_KEEP: \"none\" is not a whole number of at least 1\n\
		OCTARR_METRICS_TOKEN: must have at least 32 characters\n\
		OCTARR_WEB_LIVENESS_FAILURES: \"0\" is not a whole number of at least 1\n";

	for arguments in [&["config", "check"][..], &[], &["healthcheck"]] {
		let refused = octarr(&invalid)
			.args(arguments)
			.output()
			.unwrap_or_else(|e| panic!("{e}"));

		assert_eq!(refused.status.code(), Some(1), "{arguments:?}: {refused:?}");
		assert!(refused.stdout.is_empty(), "{arguments:?}: {refused:?}");
		assert_eq!(
			String::from_utf8_lossy(&refused.stderr),
			expected,
			"{arguments:?}"
		);
	}

	let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn prints_its_version_and_its_help_and_refuses_other_words() {
	// Neither needs a configuration
	let version = octarr(&[("OCTARR_PORT", "nonsense".to_owned())])
		.arg("--version")
		.output()
		.unwrap_or_else(|e| panic!("{e}"));
	assert_eq!(version.status.code(), Some(0));
	assert_eq!(
		String::from_utf8_lossy(&version.stdout),
		concat!("octarr ", env!("CARGO_PKG_VERSION"), "\n")
	);
	assert!(version.stderr.is_empty(), "{version:?}");

	let help = octarr(&[])
		.arg("--help")
		.output()
		.unwrap_or_else(|e| panic!("{e}"));
	assert_eq!(help.status.code(), Some(0));
	assert!(
		String::from_utf8_lossy(&help.stdout).starts_with("Usage: octarr [COMMAND]\n"),
		"{help:?}"
	);

	let unknown = octarr(&[])
		.arg("serve")
		.output()
		.unwrap_or_else(|e| panic!("{e}"));
	assert_eq!(unknown.status.code(), Some(2));
	assert!(unknown.stdout.is_empty(), "{unknown:?}");
	assert!(
		String::from_utf8_lossy(&unknown.stderr).starts_with("octarr: unknown command \"serve\"\n"),
		"{unknown:?}"
	);
}

// ---------- the event stream ----------

/// Opens `/api/v1/events` with `client` as the browser `until_ready` signed in.
async fn open_events(client: &Client, engine: &Engine) -> Response<Incoming> {
	client
		.request(
			engine
				.get("/api/v1/events")
				.header("accept", "text/event-stream")
				.body(TestBody::empty())
				.unwrap_or_else(|e| panic!("{e}")),
		)
		.await
		.unwrap_or_else(|e| panic!("{e}"))
}

/// The next frame of an event stream as text, or `None` once it ended. Fails when nothing comes
/// within `wait`.
async fn next_event(body: &mut Incoming, wait: Duration) -> Option<String> {
	match tokio::time::timeout(wait, body.frame()).await {
		Ok(Some(Ok(frame))) => frame
			.into_data()
			.ok()
			.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()),
		Ok(Some(Err(_)) | None) => None,
		Err(elapsed) => panic!("nothing on the stream: {elapsed}"),
	}
}

/// The version a `hello` frame names.
fn hello_version(frame: Option<&str>) -> u64 {
	frame
		.and_then(|frame| frame.strip_prefix("event: hello\ndata: {\"version\":"))
		.and_then(|rest| rest.strip_suffix("}\n\n"))
		.and_then(|version| version.parse().ok())
		.unwrap_or_else(|| panic!("no hello: {frame:?}"))
}

/// The version the engine told the web process with a page, as `/echo` saw it.
async fn forwarded_version(client: &Client, engine: &Engine) -> u64 {
	let (_, _, body) = send(
		client,
		engine.get("/echo").header("x-octarr-events-version", "1"),
		TestBody::empty(),
	)
	.await;

	assert_eq!(
		body.matches("x-octarr-events-version: ").count(),
		1,
		"{body}"
	);
	body.lines()
		.find_map(|line| line.strip_prefix("x-octarr-events-version: "))
		.and_then(|version| version.parse().ok())
		.unwrap_or_else(|| panic!("no version in {body}"))
}

#[tokio::test]
async fn the_event_stream_says_hello_then_what_changed_over_http1_and_http2() {
	let engine = Engine::start(&[], None);
	let http1 = client();
	until_ready(&http1, &engine).await;
	let http2: Client = hyper_util::client::legacy::Client::builder(TokioExecutor::new())
		.http2_only(true)
		.build_http();

	for client in [&http1, &http2] {
		let response = open_events(client, &engine).await;
		let (status, headers) = (response.status(), response.headers().clone());
		let mut body = response.into_body();
		let hello = next_event(&mut body, Duration::from_secs(2)).await;
		let version = hello_version(hello.as_deref());

		// Another sign-in opens a session, which the bus is told of
		sign_in(&http1, &engine, USERNAME, PASSWORD).await;
		let change = next_event(&mut body, Duration::from_secs(2)).await;

		assert_eq!(status, StatusCode::OK);
		assert_eq!(header(&headers, "content-type"), Some("text/event-stream"));
		assert_eq!(header(&headers, "content-encoding"), None);
		assert_security_headers(&headers);
		// The first boot of this database starts its version at 2^32
		assert!(version >= 1 << 32, "{version}");
		assert_eq!(
			change,
			Some(format!(
				"event: change\ndata: {{\"topics\":[\"core.sessions\"],\"version\":{}}}\n\n",
				version + 1
			))
		);
	}

	// The engine answers the stream itself: the web process never heard of it
	assert!(!engine.output().contains("/api/v1/events"));
}

#[tokio::test]
async fn a_signed_out_event_stream_is_401_and_never_a_redirect() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;

	let (status, headers, body) = send(
		&client,
		Request::get(engine.url("/api/v1/events")),
		TestBody::empty(),
	)
	.await;

	assert_eq!(status, StatusCode::UNAUTHORIZED);
	assert_eq!(header(&headers, "location"), None);
	assert!(body.contains("signed out"), "{body}");
}

#[tokio::test]
async fn signing_out_ends_the_event_stream() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;
	let mut body = open_events(&client, &engine).await.into_body();
	let _hello = next_event(&mut body, Duration::from_secs(2)).await;

	let (status, _, _) = send(&client, engine.post("/logout"), TestBody::empty()).await;
	let started = Instant::now();
	let end = next_event(&mut body, Duration::from_secs(5)).await;

	assert_eq!(status, StatusCode::SEE_OTHER);
	assert_eq!(end, None);
	assert!(
		started.elapsed() < Duration::from_secs(1),
		"{:?}",
		started.elapsed()
	);
}

#[tokio::test]
async fn every_page_hears_the_version_of_the_bus_and_no_client_sets_it() {
	let engine = Engine::start(&[], None).keep();
	let client = client();
	until_ready(&client, &engine).await;

	let mut body = open_events(&client, &engine).await.into_body();
	let hello = hello_version(
		next_event(&mut body, Duration::from_secs(2))
			.await
			.as_deref(),
	);
	drop(body);
	let first = forwarded_version(&client, &engine).await;

	let dir = engine.dir.clone();
	engine.signal("TERM");
	let (code, output) = engine.wait(Duration::from_secs(10));
	assert_eq!(code, Some(0), "{output}");

	// The next boot on the same database starts above anything the last one said
	let again = Engine::start_in(dir.clone(), &[], None);
	until_ready(&client, &again).await;
	let second = forwarded_version(&client, &again).await;
	drop(again);
	let _ = std::fs::remove_dir_all(dir);

	assert_eq!(first, hello);
	assert!(second > first, "{second} after {first}");
}

#[tokio::test]
async fn a_shutdown_ends_open_event_streams_at_once() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;
	let mut bodies = Vec::new();

	for _ in 0..3 {
		let mut body = open_events(&client, &engine).await.into_body();
		let _hello = next_event(&mut body, Duration::from_secs(2)).await;
		bodies.push(body);
	}

	let signalled = Instant::now();
	engine.signal("TERM");

	for body in &mut bodies {
		assert_eq!(next_event(body, Duration::from_secs(5)).await, None);
	}

	let ended = signalled.elapsed();
	let (code, output) = engine.wait(Duration::from_secs(10));
	let stopped = signalled.elapsed();

	assert_eq!(code, Some(0), "{output}");
	// Nowhere near the drain's 10 s: the streams did not hold it open
	assert!(ended < Duration::from_secs(1), "{ended:?}");
	assert!(stopped < Duration::from_secs(5), "{stopped:?}\n{output}");
}

// --- API tokens ---

/// Makes an API token as the first account, through the route the tokens page asks.
async fn make_token(client: &Client, engine: &Engine, scopes: &[&str]) -> (String, String) {
	let secret = secret_of(client, engine).await;
	let cookie = engine
		.session()
		.unwrap_or_else(|| panic!("not signed in"))
		.to_owned();
	let (_, _, body) = send(
		client,
		internal(engine, "tokens/create", &secret).header("cookie", cookie),
		TestBody::whole(json!({ "name": "ci", "scopes": scopes }).to_string()),
	)
	.await;
	let made: Value = serde_json::from_str(&body).unwrap_or_else(|e| panic!("{e}: {body}"));

	match (made["id"].as_str(), made["token"].as_str()) {
		(Some(id), Some(token)) => (id.to_owned(), token.to_owned()),
		_ => panic!("no token: {body}"),
	}
}

/// A request with `token` and no cookie, as a script sends it.
fn with_token(engine: &Engine, method: &str, path: &str, token: &str) -> http::request::Builder {
	Request::builder()
		.method(method)
		.uri(engine.url(path))
		.header("authorization", format!("Bearer {token}"))
}

#[tokio::test]
async fn an_api_token_reaches_the_engine_and_never_the_web_process() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;
	let (id, token) = make_token(&client, &engine, &["read"]).await;

	// The stream is the engine's, and a token with read may open it
	let response = client
		.request(
			with_token(&engine, "GET", "/api/v1/events", &token)
				.body(TestBody::empty())
				.unwrap_or_else(|e| panic!("{e}")),
		)
		.await
		.unwrap_or_else(|e| panic!("{e}"));
	assert_eq!(response.status(), StatusCode::OK);
	let mut stream = response.into_body();
	let _hello = hello_version(
		next_event(&mut stream, Duration::from_secs(2))
			.await
			.as_deref(),
	);

	// What no engine route takes doesn't exist for a token, and the web process never hears of it
	let (status, headers, body) = send(
		&client,
		with_token(&engine, "GET", "/api/v1/no-such-thing", &token),
		TestBody::empty(),
	)
	.await;
	assert_eq!(status, StatusCode::NOT_FOUND);
	assert_eq!(
		header(&headers, "content-type"),
		Some("application/json; charset=utf-8")
	);
	assert!(body.contains("\"code\":\"not_found\""), "{body}");
	assert_security_headers(&headers);

	// Read only: a write is refused before any route, naming the scope
	let (status, _, body) = send(
		&client,
		with_token(&engine, "POST", "/api/v1/no-such-thing", &token),
		TestBody::empty(),
	)
	.await;
	assert_eq!(status, StatusCode::FORBIDDEN);
	assert!(body.contains("\"scope\":\"act:a1\""), "{body}");

	// On a page a token is nothing: the visitor is signed out
	let (status, headers, _) = send(
		&client,
		with_token(&engine, "GET", "/echo", &token),
		TestBody::empty(),
	)
	.await;
	assert_eq!(status, StatusCode::SEE_OTHER);
	assert_eq!(header(&headers, "location"), Some("/login?next=%2Fecho"));
	assert!(!engine.output().contains("/api/v1/no-such-thing"));

	// Revoking ends the stream at once, and the token with it
	let started = Instant::now();
	let secret = secret_of(&client, &engine).await;
	let cookie = engine.session().unwrap_or_default().to_owned();
	let (_, _, body) = send(
		&client,
		internal(&engine, "tokens/revoke", &secret).header("cookie", cookie),
		TestBody::whole(json!({ "id": id }).to_string()),
	)
	.await;
	assert!(body.contains("\"ok\":true"), "{body}");
	let mut end = next_event(&mut stream, Duration::from_secs(2)).await;
	while end
		.as_deref()
		.is_some_and(|frame| frame.starts_with("event: change"))
	{
		end = next_event(&mut stream, Duration::from_secs(2)).await;
	}
	assert_eq!(end, None);
	assert!(
		started.elapsed() < Duration::from_secs(1),
		"{:?}",
		started.elapsed()
	);

	let (status, _, body) = send(
		&client,
		with_token(&engine, "GET", "/api/v1/events", &token),
		TestBody::empty(),
	)
	.await;
	assert_eq!(status, StatusCode::UNAUTHORIZED);
	assert!(body.contains("token_revoked"), "{body}");

	let metrics = scrape(&client, &engine).await;
	assert!(
		metrics.contains("octarr_api_token_requests_total{result=\"revoked\"} 1"),
		"{metrics}"
	);
	assert!(!metrics.contains(&token) && !engine.output().contains(&token));
	assert!(
		engine
			.output()
			.contains(&format!("api token {id} revoked by"))
	);
}

// --- The content security policy ---

#[tokio::test]
async fn every_page_gets_the_engines_policy_with_a_nonce_of_its_own() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;

	let mut nonces = Vec::new();

	for _ in 0..2 {
		let (status, headers, handed) = get(&client, &engine, "/page").await;
		let policy = header(&headers, "content-security-policy").unwrap_or_default();

		assert_eq!(status, StatusCode::OK);
		assert_security_headers(&headers);
		assert_eq!(headers.get_all("content-security-policy").iter().count(), 1);
		assert_eq!(
			header(&headers, "content-security-policy-report-only"),
			None
		);
		assert_eq!(header(&headers, "x-octarr-nonce"), None);
		assert_eq!(header(&headers, "cache-control"), Some("private, no-store"));
		// The web process asked for anything to run; the engine's policy is what the browser gets
		assert_eq!(
			policy,
			format!(
				"default-src 'none'; script-src 'self' 'nonce-{handed}'; \
				 style-src 'self' 'nonce-{handed}'; img-src 'self' data:; font-src 'self'; \
				 connect-src 'self'; manifest-src 'self'; form-action 'self'; base-uri 'none'; \
				 frame-ancestors 'none'; frame-src 'none'; object-src 'none'"
			)
		);
		assert_eq!(handed.len(), 24, "{handed}");
		nonces.push(handed);
	}

	assert_ne!(nonces[0], nonces[1]);

	// A nonce a client sent is not the one the page is handed
	let (_, _, handed) = send(
		&client,
		engine.get("/page").header("x-octarr-nonce", "Y2hvc2Vu"),
		TestBody::empty(),
	)
	.await;
	assert_ne!(handed, "Y2hvc2Vu");

	// What isn't a page has no policy, the web process's included
	let (_, headers, _) = get(&client, &engine, "/echo").await;
	assert_eq!(header(&headers, "content-security-policy"), None);
}
