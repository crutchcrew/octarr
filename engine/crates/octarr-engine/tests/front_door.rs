//! The real `octarr` binary in front of a fake web process: this test binary itself, run again as
//! the child through `OCTARR_WEB_COMMAND` (see `fake_child`). Every engine gets two free loopback
//! ports and a directory of its own, and writes its log (the child's output included) to a file
//! there, so a test can read the lines in the order they were written.

use std::convert::Infallible;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Child, Command, Output, Stdio};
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
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::mpsc;

const FAKE_CHILD: &str = "OCTARR_FAKE_CHILD";
const TOKEN: &str = "0123456789abcdef0123456789abcdef";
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

async fn child_routes(request: Request<Incoming>) -> Result<Response<TestBody>, Infallible> {
	let path = request.uri().path().to_owned();
	let mut response = Response::new(TestBody::empty());

	if FROZEN.load(Ordering::SeqCst) {
		std::future::pending::<()>().await;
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
		"/echo" => {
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

	format!(
		"'{}' fake_child --exact --ignored --nocapture --test-threads=1",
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
}

impl Engine {
	/// Starts an engine with `extra` settings on top of its own, running `command` as the web
	/// process (the fake child when `None`).
	fn start(extra: &[(&'static str, &str)], command: Option<String>) -> Self {
		Self::start_in(scratch(), extra, command)
	}

	/// The same in a directory the test has prepared: the engine's data is in its `data`.
	fn start_in(dir: PathBuf, extra: &[(&'static str, &str)], command: Option<String>) -> Self {
		let (port, web_port) = free_ports();
		let mut settings = vec![
			(FAKE_CHILD, "1".to_owned()),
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

async fn get(client: &Client, url: &str) -> Answer {
	send(client, Request::get(url), TestBody::empty()).await
}

/// Asks for `/readyz` until the engine says the web process answers.
async fn until_ready(client: &Client, engine: &Engine) {
	let started = Instant::now();

	loop {
		let asked = tokio::time::timeout(
			Duration::from_secs(2),
			client.request(
				Request::get(engine.url("/readyz"))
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
				Request::get(engine.url("/healthz"))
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
		Request::get(engine.url("/metrics")).header("authorization", format!("Bearer {TOKEN}")),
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
		Request::get(engine.url("/echo?page=1"))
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

	for line in [
		"host: octarr.example\n",
		"cookie: session=abc\n",
		"x-forwarded-for: 9.9.9.9\n",
		"x-forwarded-proto: http\n",
		"x-forwarded-host: octarr.example\n",
	] {
		assert!(body.contains(line), "no {line:?} in:\n{body}");
	}

	for gone in [
		"forged",
		"x-octarr-user",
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

	let (_, _, env) = get(&client, &engine.url("/env")).await;
	let data = engine.dir.join("data");

	for line in [
		format!("OCTARR_ENGINE_SECRET={secret}\n"),
		format!("OCTARR_ENGINE_URL=http://127.0.0.1:{}\n", engine.port),
		"OCTARR_HOST=127.0.0.1\n".to_owned(),
		format!("OCTARR_PORT={}\n", engine.web_port),
		"OCTARR_TRUST_PROXY=127.0.0.1,::1\n".to_owned(),
		format!("OCTARR_DATA_DIR={}\n", data.display()),
		// Its own file, not the engine's
		format!(
			"OCTARR_DATABASE_PATH={}\n",
			data.join("accounts.db").display()
		),
		// The rest of the engine's environment is the child's too
		format!("OCTARR_WEB_PORT={}\n", engine.web_port),
	] {
		assert!(env.contains(&line), "no {line:?} in:\n{env}");
	}

	// The child's own answers pass through: status, every Set-Cookie line, and the engine's
	// security headers in place of the child's
	let (status, headers, body) = get(&client, &engine.url("/missing")).await;
	assert_eq!(
		(status, body.as_str()),
		(StatusCode::NOT_FOUND, "no such page\n")
	);
	assert_security_headers(&headers);

	let (_, headers, _) = get(&client, &engine.url("/cookies")).await;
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
		Request::get(direct.url("/echo"))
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
async fn streams_bodies_in_both_directions() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;

	// Down: the first chunk arrives before the child has written the second
	let started = Instant::now();
	let response = client
		.request(
			Request::get(engine.url("/stream"))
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
			Request::post(engine.url("/mirror"))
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
		Request::post(engine.url("/upload")),
		TestBody::whole(vec![b'x'; MAX_BODY]),
	)
	.await;
	assert_eq!((status, body), (StatusCode::OK, MAX_BODY.to_string()));

	// One byte over, with the size declared: refused before the child hears of it
	let (status, headers, body) = send(
		&client,
		Request::post(engine.url("/upload")),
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
	let (status, _, body) = send(&client, Request::post(engine.url("/upload")), streamed).await;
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
	let (status, _, body) = send(&client, Request::post(engine.url("/upload")), streamed).await;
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
		let (status, _, body) = send(client, Request::post(engine.url("/upload")), streamed).await;
		assert_eq!(
			(status, body.as_str()),
			(StatusCode::PAYLOAD_TOO_LARGE, "Request too large\n"),
			"{spoke}"
		);

		// What the web process was handed of it, once nothing more is on its way
		tokio::time::sleep(Duration::from_millis(200)).await;
		let (_, _, received) = get(&http1, &engine.url("/received")).await;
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
		Request::get(engine.url("/echo"))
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
	assert!(body.contains("cookie: a=1; b=2\n"), "{body}");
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

	let (_, _, first) = get(&client, &engine.url("/pid")).await;
	let pid: u32 = first.parse().unwrap_or_else(|e| panic!("{first}: {e}"));
	kill("KILL", pid);

	// While it is down: the engine's own page, with when to ask again
	let mut saw_unavailable = false;
	let started = Instant::now();

	let second = loop {
		let (status, headers, body) = get(&client, &engine.url("/pid")).await;

		match status {
			StatusCode::OK if body != first => break body,
			StatusCode::SERVICE_UNAVAILABLE => {
				saw_unavailable = true;
				assert_eq!(header(&headers, "retry-after"), Some("5"));
				assert_eq!(
					header(&headers, "content-type"),
					Some("text/html; charset=utf-8")
				);
				assert_eq!(header(&headers, "cache-control"), Some("no-store"));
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
	let (status, _, _) = get(&client, &engine.url("/healthz")).await;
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
	let (status, _, body) = get(&client, &engine.url("/freeze")).await;
	assert_eq!((status, body.as_str()), (StatusCode::OK, "frozen"));

	// A new child takes over
	until_metric(&client, &engine, "octarr_web_restarts_total 1\n").await;
	until_ready(&client, &engine).await;
	let (status, _, _) = get(&client, &engine.url("/echo")).await;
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

	let (status, _, body) = get(&client, &engine.url("/readyz")).await;
	assert_eq!(
		(status, body.as_str()),
		(StatusCode::SERVICE_UNAVAILABLE, "unavailable\n")
	);
	let (status, headers, _) = get(&client, &engine.url("/")).await;
	assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
	assert_eq!(header(&headers, "retry-after"), Some("5"));

	until_ready(&client, &engine).await;
	tokio::time::sleep(Duration::from_millis(500)).await;

	let (status, _, _) = get(&client, &engine.url("/echo")).await;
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
		Request::get(engine.url("/metrics")),
		Request::get(engine.url("/metrics")).header("authorization", format!("Bearer {TOKEN}")),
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
		Request::get(engine.url("/readyz")).header("authorization", format!("Bearer {TOKEN}")),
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
		Request::get(engine.url(path)).header("authorization", format!("Bearer {token}"))
	};

	let (status, headers, body) = get(&client, &engine.url("/metrics")).await;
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

	get(&client, &engine.url("/some/page?with=query")).await;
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
	let (_, _, body) = get(&client, &engine.url("/readyz")).await;
	assert_eq!(body, "ready\n");

	// The child never sees the token, and hears that browsers use https
	let (_, _, env) = get(&client, &engine.url("/env")).await;
	assert!(!env.contains("OCTARR_METRICS_TOKEN"), "{env}");
	assert!(!env.contains(TOKEN), "{env}");
	assert!(
		env.contains("OCTARR_PUBLIC_ORIGIN=https://octarr.example\n"),
		"{env}"
	);
	let (_, _, body) = get(&client, &engine.url("/echo")).await;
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
		let url = engine.url("/stream");
		tokio::spawn(async move { get(&client, &url).await })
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

/// A closing terminal sends SIGHUP, which would otherwise end the engine at once and leave the
/// web process behind.
#[tokio::test]
async fn a_hangup_stops_the_engine_in_order_too() {
	let engine = Engine::start(&[], None);
	until_ready(&client(), &engine).await;

	engine.signal("HUP");
	let (code, output) = engine.wait(Duration::from_secs(10));

	assert_eq!(code, Some(0), "{output}");
	assert_in_order(
		&output,
		&[
			"[engine] SIGHUP received: draining requests, then stopping the web process",
			"fake-child: SIGTERM",
			"[engine] web process exited with code 0",
			"[engine] stopped in ",
		],
	);
}

/// While the open requests finish, the web process stays up for them. One that ends then is not
/// started again: the new one would be stopped as soon as the requests are done.
#[tokio::test]
async fn a_web_process_that_ends_during_the_drain_is_not_started_again() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;
	let (_, _, pid) = get(&client, &engine.url("/pid")).await;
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
	let (status, _, _) = get(&client, &engine.url("/freeze")).await;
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
		let url = engine.url("/hang");
		tokio::spawn(async move {
			client
				.request(
					Request::get(url)
						.body(TestBody::empty())
						.unwrap_or_else(|e| panic!("{e}")),
				)
				.await
				.map(|response| response.status())
		})
	};
	tokio::time::sleep(Duration::from_millis(300)).await;
	let (status, _, _) = get(&client, &engine.url("/freeze")).await;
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
		let url = engine.url("/hang");
		tokio::spawn(async move { get(&client, &url).await })
	};
	tokio::time::sleep(Duration::from_millis(300)).await;
	let (status, _, _) = get(&client, &engine.url("/freeze")).await;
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

#[tokio::test]
async fn opens_and_migrates_the_database_before_the_web_process_starts() {
	let engine = Engine::start(&[], None);
	let client = client();
	until_ready(&client, &engine).await;

	let database = database_in(&engine.dir);
	assert_eq!(
		tables(&database),
		["job_leases", "job_runs", "schema_migrations", "settings"]
	);
	assert_in_order(
		&engine.output(),
		&[
			&format!(
				"[engine] database {} open, migrations applied: core 0001_init\n",
				database.display()
			),
			"[engine] jobs scheduled: core/db-maintenance, core/job-runs-prune\n",
			"fake-child: listening on ",
		],
	);

	// Ready means the database answers too, and the details say so
	let (status, _, body) = send(
		&client,
		Request::get(engine.url("/readyz")).header("authorization", format!("Bearer {TOKEN}")),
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
	assert!(!metrics.contains("octarr_job_runs_total{"), "{metrics}");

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
				VALUES ('core', 2, 'later', 'unknown', 0)",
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
			"the database has migration 2 of core, but this binary only knows up to 1",
		],
	);
	// Nothing was left listening where the web process would be
	assert!(
		std::net::TcpStream::connect(("127.0.0.1", web_port)).is_err(),
		"{output}"
	);
}

#[tokio::test]
async fn the_apps_own_database_at_the_engines_path_stops_the_boot() {
	let dir = scratch();
	let database = database_in(&dir);
	std::fs::create_dir_all(dir.join("data")).unwrap_or_else(|e| panic!("{e}"));
	// The app's file from before the engine: the same table name, another shape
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
		&[
			&format!(
				"{} holds the tables of the app from when it ran without the engine",
				database.display()
			),
			&format!(
				"move the file to {}",
				dir.join("data").join("accounts.db").display()
			),
		],
	);
	// The file is as it was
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
	assert_eq!((sound.as_str(), migrations), ("ok", 1));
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
async fn the_web_process_gets_a_database_of_its_own_and_nothing_of_the_engines() {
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

	// The engine's file is where it was told to be, in a directory it made
	assert!(database.is_file(), "{}", engine.output());

	let (_, _, env) = get(&client, &engine.url("/env")).await;
	let line = format!(
		"OCTARR_DATABASE_PATH={}\n",
		dir.join("data").join("accounts.db").display()
	);
	assert!(env.contains(&line), "no {line:?} in:\n{env}");
	assert_eq!(env.matches("OCTARR_DATABASE_PATH=").count(), 1, "{env}");

	for engines in [
		"engine.db",
		"OCTARR_BACKUP_DIR",
		"OCTARR_BACKUP_KEEP",
		"copies",
	] {
		assert!(!env.contains(engines), "{engines:?} in:\n{env}");
	}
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
	// Both jobs last ran two days ago, for a second and a half
	sqlite(&database)
		.execute(
			"INSERT INTO job_runs (owner, job, started_at, ended_at, duration_ms, outcome)
				SELECT 'core', job, ended - 1500, ended, 1500, 'succeeded'
				FROM (SELECT (unixepoch() - 2 * 86400) * 1000 AS ended),
					(SELECT 'db-maintenance' AS job UNION ALL SELECT 'job-runs-prune')",
			[],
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
	assert!(!metrics.contains("octarr_job_runs_total{"), "{metrics}");

	let started = Instant::now();
	let finished = |output: &str| {
		output.contains("[engine] job core/db-maintenance succeeded in ")
			&& output.contains("[engine] job core/job-runs-prune succeeded in ")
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
		"octarr_job_running{owner=\"core\",job=\"db-maintenance\"} 0\n",
	] {
		assert!(metrics.contains(line), "no {line:?} in:\n{metrics}");
	}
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
	assert!(
		checked.stdout.is_empty() && checked.stderr.is_empty(),
		"{checked:?}"
	);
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
