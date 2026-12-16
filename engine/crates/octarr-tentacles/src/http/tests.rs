//! The HTTP layer against real sockets.
//!
//! Each test starts a small server on a loopback port that behaves in one way. The tests whose
//! subject is time run on tokio's paused clock. The others run on the real clock with a deadline
//! far away: under the paused clock tokio jumps to the next timer whenever the runtime is idle,
//! which can be before a socket event arrives, so a deadline would fire in a test that is not
//! about deadlines.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use octarr_core::actions::WritePermit;
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

use super::*;
use crate::Instant;
use crate::breaker::BreakerState;
use crate::health::{Base, Kind, TentacleId};
use crate::sync::lock;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The API key every test client sends. The redaction test searches for it.
const KEY: &str = "k3y-5f0c9a1e77b24d6a";

/// A server and the requests it has read. It stops accepting when it is dropped, and what it
/// was given to answer with goes once the last answer is written.
struct Server {
	address: SocketAddr,
	requests: Arc<Mutex<Vec<String>>>,
	accepting: JoinHandle<()>,
}

impl Server {
	/// Starts a server that reads each request whole and answers it with `reply`.
	async fn replying(reply: impl AsRef<[u8]> + Send + Sync + 'static) -> std::io::Result<Self> {
		let reply = Arc::new(reply);

		Self::start(move |mut stream, requests| {
			let reply = Arc::clone(&reply);

			async move {
				if let Some(request) = read_request(&mut stream).await {
					lock(&requests).push(request);
					let _ = stream.write_all((*reply).as_ref()).await;
					let _ = stream.shutdown().await;
				}
			}
		})
		.await
	}

	/// Starts a server that hands each connection to `behave`.
	async fn start<F, Fut>(behave: F) -> std::io::Result<Self>
	where
		F: Fn(TcpStream, Arc<Mutex<Vec<String>>>) -> Fut + Send + Sync + 'static,
		Fut: Future<Output = ()> + Send + 'static,
	{
		let listener = TcpListener::bind("127.0.0.1:0").await?;
		let address = listener.local_addr()?;
		let requests = Arc::new(Mutex::new(Vec::new()));
		let seen = Arc::clone(&requests);

		let accepting = tokio::spawn(async move {
			while let Ok((stream, _)) = listener.accept().await {
				tokio::spawn(behave(stream, Arc::clone(&seen)));
			}
		});

		Ok(Self {
			address,
			requests,
			accepting,
		})
	}

	fn requests(&self) -> Vec<String> {
		lock(&self.requests).clone()
	}

	fn settings(&self) -> Result<Settings, Error> {
		Settings::new(
			&format!("http://{}", self.address),
			Credential::Header {
				name: "x-api-key",
				value: Secret::new(KEY),
			},
		)
	}

	fn client(&self, connector: &Connector) -> Result<Client, Error> {
		Ok(connector.client(TentacleId::new(Kind::Sonarr, "main"), self.settings()?))
	}
}

impl Drop for Server {
	fn drop(&mut self) {
		self.accepting.abort();
	}
}

/// Reads one request: the head, then as many body bytes as `content-length` says.
async fn read_request(stream: &mut TcpStream) -> Option<String> {
	let mut bytes = Vec::new();
	let mut buffer = [0_u8; 4096];

	let head_end = loop {
		if let Some(at) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
			break at + 4;
		}

		match stream.read(&mut buffer).await {
			Ok(0) | Err(_) => return None,
			Ok(read) => bytes.extend_from_slice(&buffer[..read]),
		}
	};

	let head = String::from_utf8_lossy(&bytes[..head_end]).to_lowercase();
	let length = head
		.lines()
		.find_map(|line| line.strip_prefix("content-length:"))
		.and_then(|value| value.trim().parse::<usize>().ok())
		.unwrap_or(0);

	while bytes.len() < head_end + length {
		match stream.read(&mut buffer).await {
			Ok(0) | Err(_) => return None,
			Ok(read) => bytes.extend_from_slice(&buffer[..read]),
		}
	}

	Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn far() -> Instant {
	Instant::now() + Duration::from_secs(30)
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct Version {
	version: String,
}

const OK_JSON: &[u8] = b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 19\r\nconnection: close\r\n\r\n{\"version\":\"4.0.1\"}";

#[tokio::test]
async fn sends_the_request_and_decodes_the_answer() -> TestResult {
	let server = Server::replying(OK_JSON).await?;
	let connector = Connector::new()?;
	let mut settings = server.settings()?;
	settings = Settings::new(&format!("{}app/", settings.base_url()), settings.credential)?;
	let client = connector.client(TentacleId::new(Kind::Sonarr, "main"), settings);

	let request = Request::get("/api/v3/system/status").query("page size", "a&b");
	let version: Version = client.json(request, far()).await?;

	let requests = server.requests();
	let sent = requests.first().ok_or("no request arrived")?;
	assert_eq!(
		version,
		Version {
			version: "4.0.1".to_owned()
		}
	);
	assert!(
		sent.starts_with("GET /app/api/v3/system/status?page+size=a%26b HTTP/1.1\r\n"),
		"{sent}"
	);
	assert!(sent.contains(&format!("x-api-key: {KEY}\r\n")), "{sent}");
	Ok(())
}

#[tokio::test]
async fn sends_a_bearer_credential_and_a_form() -> TestResult {
	let server =
		Server::replying(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
			.await?;
	let connector = Connector::new()?;
	let settings = Settings::new(
		&format!("http://{}", server.address),
		Credential::Bearer(Secret::new(KEY)),
	)?;
	let client = connector.client(TentacleId::new(Kind::QBittorrent, "main"), settings);
	let permit = WritePermit::for_tests();

	let request = Request::write(
		permit.take("pause", "main", ("download", "ab"))?,
		Method::POST,
		"/api/v2/torrents/stop",
	)
	.form("hashes", "ab|cd");
	let response = client.send(request, far()).await?;

	let requests = server.requests();
	let sent = requests.first().ok_or("no request arrived")?;
	assert_eq!(response.status, StatusCode::OK);
	assert!(
		sent.starts_with("POST /api/v2/torrents/stop HTTP/1.1\r\n"),
		"{sent}"
	);
	assert!(
		sent.contains(&format!("authorization: Bearer {KEY}\r\n")),
		"{sent}"
	);
	assert!(
		sent.contains("content-type: application/x-www-form-urlencoded\r\n"),
		"{sent}"
	);
	assert!(sent.ends_with("\r\n\r\nhashes=ab%7Ccd"), "{sent}");
	Ok(())
}

#[tokio::test]
async fn a_permit_gives_one_spend_per_request_and_only_for_what_it_names() -> TestResult {
	use octarr_core::actions::{PermitRefusal, Target};

	let server =
		Server::replying(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
			.await?;
	let connector = Connector::new()?;
	let settings = Settings::new(
		&format!("http://{}", server.address),
		Credential::Bearer(Secret::new(KEY)),
	)?;
	let client = connector.client(TentacleId::new(Kind::QBittorrent, "main"), settings);
	let permit = WritePermit::for_tests_of("pause", "main", Target::new("download", "ab"), 1);
	let target = ("download", "ab");

	// A pause permit is not a removal's, nor another app's, nor another transfer's
	let removal = permit.take("remove_with_data", "main", target).err();
	let elsewhere = permit.take("pause", "other", target).err();
	let other = permit.take("pause", "main", ("download", "cd")).err();
	let nothing = permit.take("pause", "main", ("download", "")).err();
	let first = client
		.send(
			Request::write(
				permit.take("pause", "main", target)?,
				Method::POST,
				"/api/v2/torrents/stop",
			),
			far(),
		)
		.await;
	// The one request it allowed is spent: the same one again gets no spend
	let second = permit.take("pause", "main", target).err();

	assert_eq!(
		[removal, elsewhere, other, nothing, second],
		[
			Some(PermitRefusal::Operation),
			Some(PermitRefusal::App),
			Some(PermitRefusal::Target),
			Some(PermitRefusal::Target),
			Some(PermitRefusal::Spent),
		]
	);
	assert!(first.is_ok());
	assert_eq!(server.requests().len(), 1);
	assert_eq!(permit.remaining(), 0);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn honours_the_deadline_when_the_app_never_answers() -> TestResult {
	let server = Server::start(|mut stream, _| async move {
		let _ = read_request(&mut stream).await;
		std::future::pending::<()>().await;
	})
	.await?;
	let client = server.client(&Connector::new()?)?;
	let started = Instant::now();

	let result = client
		.send(Request::get("/slow"), started + Duration::from_secs(5))
		.await;

	assert_eq!(result, Err(Error::Timeout));
	assert_eq!(started.elapsed(), Duration::from_secs(5));
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn the_deadline_covers_the_body() -> TestResult {
	let server = Server::start(|mut stream, _| async move {
		let _ = read_request(&mut stream).await;
		let _ = stream
			.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n{\"version\":")
			.await;
		std::future::pending::<()>().await;
	})
	.await?;
	let client = server.client(&Connector::new()?)?;
	let started = Instant::now();

	let result = client
		.json::<Version>(Request::get("/slow"), started + Duration::from_secs(5))
		.await;

	assert_eq!(result, Err(Error::Timeout));
	assert_eq!(started.elapsed(), Duration::from_secs(5));
	Ok(())
}

#[tokio::test]
async fn a_deadline_that_has_passed_sends_nothing_and_does_not_count_against_the_app() -> TestResult
{
	let server = Server::replying(OK_JSON).await?;
	let connector = Connector::new()?;
	let client = server.client(&connector)?;

	let result = client.send(Request::get("/"), Instant::now()).await;
	// A request that had left would be answered here, before the next one
	client.send(Request::get("/after"), far()).await?;

	let requests = server.requests();
	let audit = connector.audit().snapshot();
	assert_eq!(result, Err(Error::Timeout));
	assert_eq!(requests.len(), 1, "{requests:?}");
	assert!(requests[0].starts_with("GET /after "), "{requests:?}");
	assert_eq!(audit.requests_sent(), 1);
	assert_eq!(audit.count(|row| row.outcome == Outcome::Expired), 1);
	assert_eq!(client.breaker().snapshot().consecutive_failures, 0);
	assert_eq!(client.vitals().last_error, None);
	Ok(())
}

#[tokio::test]
async fn maps_a_refused_connection_to_connect() -> TestResult {
	// A port that was just free: bound, then closed again
	let listener = TcpListener::bind("127.0.0.1:0").await?;
	let address = listener.local_addr()?;
	drop(listener);
	let settings = Settings::new(&format!("http://{address}"), Credential::None)?;
	let client = Connector::new()?.client(TentacleId::new(Kind::Sonarr, "main"), settings);

	let result = client.send(Request::get("/"), far()).await;

	assert!(matches!(result, Err(Error::Connect(_))), "{result:?}");
	Ok(())
}

#[tokio::test]
async fn maps_a_name_that_does_not_resolve_to_connect() -> TestResult {
	// `.invalid` never resolves (RFC 2606), so this asks no real host
	let settings = Settings::new("http://octarr-test.invalid:8989", Credential::None)?;
	let client = Connector::new()?.client(TentacleId::new(Kind::Sonarr, "main"), settings);

	let result = client.send(Request::get("/"), far()).await;

	assert!(matches!(result, Err(Error::Connect(_))), "{result:?}");
	Ok(())
}

#[tokio::test]
async fn maps_a_reset_connection_to_reset() -> TestResult {
	let server = Server::start(|stream, _| async move {
		// Closing a socket that still holds unread bytes sends a reset, not a clean close
		let mut first = [0_u8; 1];
		let _ = stream.peek(&mut first).await;
		drop(stream);
	})
	.await?;
	let client = server.client(&Connector::new()?)?;

	let result = client.send(Request::get("/"), far()).await;

	assert!(matches!(result, Err(Error::Reset(_))), "{result:?}");
	Ok(())
}

#[tokio::test]
async fn maps_a_connection_closed_before_the_answer_to_reset() -> TestResult {
	let server = Server::start(|mut stream, _| async move {
		let _ = read_request(&mut stream).await;
		let _ = stream.shutdown().await;
	})
	.await?;
	let client = server.client(&Connector::new()?)?;

	let result = client.send(Request::get("/"), far()).await;

	assert!(matches!(result, Err(Error::Reset(_))), "{result:?}");
	Ok(())
}

#[tokio::test]
async fn maps_a_connection_cut_inside_the_body_to_reset() -> TestResult {
	let server =
		Server::replying(b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n{\"version\":").await?;
	let client = server.client(&Connector::new()?)?;

	let result = client.json::<Version>(Request::get("/"), far()).await;

	assert!(matches!(result, Err(Error::Reset(_))), "{result:?}");
	Ok(())
}

#[tokio::test]
async fn maps_a_cut_chunked_body_to_reset() -> TestResult {
	let server =
		Server::replying(b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n5\r\n{\"ver\r\n")
			.await?;
	let client = server.client(&Connector::new()?)?;

	let result = client.json::<Version>(Request::get("/"), far()).await;

	assert!(matches!(result, Err(Error::Reset(_))), "{result:?}");
	Ok(())
}

#[tokio::test]
async fn a_refusal_is_auth_as_soon_as_its_headers_arrive() -> TestResult {
	// One refusal never sends the body it announced, the other sends more than the size cap
	let silent = Server::start(|mut stream, _| async move {
		let _ = read_request(&mut stream).await;
		let _ = stream
			.write_all(b"HTTP/1.1 401 Unauthorized\r\ncontent-length: 4096\r\n\r\n")
			.await;
		std::future::pending::<()>().await;
	})
	.await?;
	let endless = Server::replying(
		b"HTTP/1.1 403 Forbidden\r\ntransfer-encoding: chunked\r\n\r\n40\r\n\
		0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\r\n0\r\n\r\n",
	)
	.await?;
	let connector = Connector::new()?;
	let slow = silent.client(&connector)?;
	let mut small = endless.settings()?;
	small.max_body = 16;
	let capped = connector.client(TentacleId::new(Kind::Sonarr, "small"), small);

	let first = slow.send(Request::get("/"), far()).await;
	let second = capped.send(Request::get("/"), far()).await;

	assert_eq!(first, Err(Error::Auth { code: 401 }));
	assert_eq!(second, Err(Error::Auth { code: 403 }));
	assert!(slow.breaker().snapshot().refused_credential);
	assert!(capped.breaker().snapshot().refused_credential);
	Ok(())
}

#[tokio::test]
async fn a_credential_that_lies_across_the_cut_of_an_error_body_leaves_nothing() -> TestResult {
	// The key starts five characters before the place where the body is cut
	let filler = "x".repeat(195);
	let reply = format!("HTTP/1.1 500 Oops\r\nconnection: close\r\n\r\n{filler}{KEY} and more");
	let server = Server::replying(reply).await?;
	let client = server.client(&Connector::new()?)?;

	let result = client.send(Request::get("/"), far()).await;

	let Err(Error::Status { code: 500, body }) = result else {
		return Err(format!("not a 500: {result:?}").into());
	};
	assert!(body.starts_with(&filler), "{body}");
	assert!(!body.contains(&KEY[..4]), "{body}");
	assert_eq!(body.chars().count(), 200);
	Ok(())
}

#[tokio::test]
async fn maps_401_and_403_to_auth() -> TestResult {
	let unauthorized =
		Server::replying(b"HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\n\r\n").await?;
	let forbidden =
		Server::replying(b"HTTP/1.1 403 Forbidden\r\ncontent-length: 9\r\n\r\nForbidden").await?;
	let connector = Connector::new()?;

	let first = unauthorized
		.client(&connector)?
		.send(Request::get("/"), far())
		.await;
	let second = forbidden
		.client(&connector)?
		.send(Request::get("/"), far())
		.await;

	assert_eq!(first, Err(Error::Auth { code: 401 }));
	assert_eq!(second, Err(Error::Auth { code: 403 }));
	Ok(())
}

#[tokio::test]
async fn maps_another_status_to_status_with_its_code_and_body() -> TestResult {
	let missing = Server::replying(
		b"HTTP/1.1 404 Not Found\r\ncontent-length: 23\r\n\r\nEndpoint does not exist",
	)
	.await?;
	let broken =
		Server::replying(b"HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\n\r\n").await?;
	let connector = Connector::new()?;

	let first = missing
		.client(&connector)?
		.send(Request::get("/"), far())
		.await;
	let second = broken
		.client(&connector)?
		.send(Request::get("/"), far())
		.await;

	assert_eq!(
		first,
		Err(Error::Status {
			code: 404,
			body: "Endpoint does not exist".to_owned()
		})
	);
	assert_eq!(
		second,
		Err(Error::Status {
			code: 503,
			body: String::new()
		})
	);
	Ok(())
}

#[tokio::test]
async fn a_status_the_request_accepts_is_an_answer_and_no_failure() -> TestResult {
	let missing = Server::replying(
		b"HTTP/1.1 405 Method Not Allowed\r\ncontent-length: 18\r\n\r\nMethod Not Allowed",
	)
	.await?;
	let refusing = Server::replying(b"HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\n\r\n").await?;
	let connector = Connector::new()?;
	let client = missing.client(&connector)?;
	let probe = || Request::get("/").accept(StatusCode::METHOD_NOT_ALLOWED);

	let answer = client.send(probe(), far()).await?;
	let refused = refusing
		.client(&connector)?
		.send(Request::get("/").accept(StatusCode::FORBIDDEN), far())
		.await;

	assert_eq!(answer.status, StatusCode::METHOD_NOT_ALLOWED);
	assert_eq!(answer.text(), "Method Not Allowed");
	assert_eq!(client.vitals().last_error, None);
	assert!(client.vitals().last_success.is_some());
	assert_eq!(refused, Err(Error::Auth { code: 403 }));
	Ok(())
}

#[tokio::test]
async fn does_not_follow_a_redirect() -> TestResult {
	let target = Server::replying(OK_JSON).await?;
	let reply = format!(
		"HTTP/1.1 302 Found\r\nlocation: http://{}/login\r\ncontent-length: 0\r\n\r\n",
		target.address
	);
	let server = Server::replying(reply).await?;
	let client = server.client(&Connector::new()?)?;

	let result = client.send(Request::get("/"), far()).await;

	assert_eq!(
		result,
		Err(Error::Status {
			code: 302,
			body: String::new()
		})
	);
	assert_eq!(
		target.requests(),
		Vec::<String>::new(),
		"the credential went nowhere else"
	);
	Ok(())
}

#[tokio::test]
async fn maps_a_body_that_is_not_the_expected_json_to_decode() -> TestResult {
	let truncated = Server::replying(
		b"HTTP/1.1 200 OK\r\ncontent-length: 11\r\nconnection: close\r\n\r\n{\"version\":",
	)
	.await?;
	let html = Server::replying(
		b"HTTP/1.1 200 OK\r\ncontent-length: 13\r\nconnection: close\r\n\r\n<html></html>",
	)
	.await?;
	let wrong_type = Server::replying(
		b"HTTP/1.1 200 OK\r\ncontent-length: 13\r\nconnection: close\r\n\r\n{\"version\":7}",
	)
	.await?;
	let connector = Connector::new()?;

	let first = truncated
		.client(&connector)?
		.json::<Version>(Request::get("/"), far())
		.await;
	let second = html
		.client(&connector)?
		.json::<Version>(Request::get("/"), far())
		.await;
	let third = wrong_type
		.client(&connector)?
		.json::<Version>(Request::get("/"), far())
		.await;

	assert!(matches!(first, Err(Error::Decode(_))), "{first:?}");
	assert!(matches!(second, Err(Error::Decode(_))), "{second:?}");
	assert!(matches!(third, Err(Error::Decode(_))), "{third:?}");
	Ok(())
}

#[tokio::test]
async fn maps_an_answer_that_is_not_http_to_decode() -> TestResult {
	let server = Server::replying(b"SSH-2.0-not-a-web-server\r\n\r\n").await?;
	let client = server.client(&Connector::new()?)?;

	let result = client.send(Request::get("/"), far()).await;

	assert!(matches!(result, Err(Error::Decode(_))), "{result:?}");
	Ok(())
}

#[tokio::test]
async fn refuses_a_body_over_the_size_cap() -> TestResult {
	let announced = Server::replying(
		b"HTTP/1.1 200 OK\r\ncontent-length: 65\r\nconnection: close\r\n\r\n0123456789012345678901234567890123456789012345678901234567890123\n",
	)
	.await?;
	let chunked = Server::replying(
		b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n28\r\n0123456789012345678901234567890123456789\r\n28\r\n0123456789012345678901234567890123456789\r\n0\r\n\r\n",
	)
	.await?;
	let at_the_cap = Server::replying(
		b"HTTP/1.1 200 OK\r\ncontent-length: 64\r\nconnection: close\r\n\r\n0123456789012345678901234567890123456789012345678901234567890123",
	)
	.await?;
	let connector = Connector::new()?;
	let client = |server: &Server| -> Result<Client, Error> {
		let mut settings = server.settings()?;
		settings.max_body = 64;
		Ok(connector.client(TentacleId::new(Kind::Sonarr, "main"), settings))
	};

	let first = client(&announced)?.send(Request::get("/"), far()).await;
	let second = client(&chunked)?.send(Request::get("/"), far()).await;
	let third = client(&at_the_cap)?.send(Request::get("/"), far()).await;

	let too_large = Err(Error::Decode(
		"the response is larger than 64 bytes".to_owned(),
	));
	assert_eq!(first, too_large);
	assert_eq!(second, too_large);
	assert_eq!(third.map(|response| response.body.len()), Ok(64));
	Ok(())
}

#[tokio::test]
async fn no_error_or_config_output_holds_the_credential() -> TestResult {
	// An app that echoes the key back wherever it can
	let echo_status =
		format!("HTTP/1.1 500 Oops\r\nconnection: close\r\n\r\nbad key {KEY} in /api/{KEY}");
	let echo_json = format!("HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n{{\"version\": {KEY}}}");
	let echo_type =
		format!("HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n{{\"version\": [\"{KEY}\"]}}");
	let connector = Connector::new()?;
	let permit = WritePermit::for_tests();
	let mut outputs = Vec::new();
	let mut errors = Vec::new();

	for reply in [echo_status, echo_json, echo_type] {
		let server = Server::replying(reply).await?;
		let client = server.client(&connector)?;
		// A caller that wrongly puts the key in the query, a form field and a JSON body
		let request = Request::write(
			permit.take("command", "main", ("download", "ab"))?,
			Method::POST,
			"/api/v3/command",
		)
		.query("apikey", KEY)
		.form("password", KEY)
		.json(&serde_json::json!({ "key": KEY }));
		outputs.push(format!("{request:?}"));
		errors.extend(client.json::<Version>(request, far()).await.err());
		outputs.push(format!("{client:?} {:?}", server.settings()?));
	}

	let refused = Settings::new("http://127.0.0.1:1", Credential::Bearer(Secret::new(KEY)))?;
	let base = Base::new(
		&connector,
		TentacleId::new(Kind::QBittorrent, "main"),
		refused.clone(),
	);
	errors.extend(
		base.client()
			.send(Request::get("/").query("apikey", KEY), far())
			.await
			.err(),
	);
	errors.extend(Settings::new(&format!("http://user:{KEY}@127.0.0.1"), Credential::None).err());
	errors
		.extend(Settings::new(&format!("http://127.0.0.1/?apikey={KEY}"), Credential::None).err());
	errors.extend([
		Error::Timeout,
		Error::Auth { code: 401 },
		Error::BreakerOpen {
			retry_at: Instant::now(),
		},
		Error::Unsupported("nzb"),
		Error::Invalid("id"),
	]);

	for error in &errors {
		outputs.push(format!("{error} {error:?} {:?}", error.class()));
	}
	outputs.push(format!(
		"{refused:?} {:?} {}",
		refused.credential,
		Secret::new(KEY)
	));
	outputs.push(format!(
		"{:?} {:?}",
		Secret::new(KEY),
		Credential::Header {
			name: "x-api-key",
			value: Secret::new(KEY)
		}
	));
	outputs.push(format!("{base:?} {:?} {connector:?}", base.health()));
	outputs.push(format!("{:?}", connector.audit().snapshot()));

	assert_eq!(
		errors.iter().map(Error::class).collect::<Vec<_>>().len(),
		11,
		"{errors:?}"
	);
	for output in &outputs {
		assert!(!output.contains(KEY), "the credential shows in: {output}");
		assert!(!output.contains("apikey="), "a query shows in: {output}");
	}
	assert!(outputs.iter().any(|output| output.contains("[redacted]")));
	Ok(())
}

#[tokio::test]
async fn counts_reads_and_writes_apart() -> TestResult {
	let server = Server::replying(OK_JSON).await?;
	let connector = Connector::new()?;
	let client = server.client(&connector)?;
	let permit = WritePermit::for_tests();

	client.send(Request::get("/api/v3/series"), far()).await?;
	// A read over POST is still a read: the tentacle says what a request is, not the method
	client
		.send(Request::read(Method::POST, "/api/v3/search"), far())
		.await?;
	let before = connector.audit().snapshot();
	client
		.send(
			Request::write(
				permit.take("command", "main", ("download", "ab"))?,
				Method::POST,
				"/api/v3/command",
			),
			far(),
		)
		.await?;
	let after = connector.audit().snapshot();

	assert_eq!(before.writes_sent(), 0);
	assert_eq!(before.requests_sent(), 2);
	assert_eq!(after.writes_sent(), 1);
	assert_eq!(after.requests_sent(), 3);
	assert_eq!(
		after
			.rows
			.iter()
			.map(|row| (
				row.tentacle.to_string(),
				row.class,
				row.method.as_str(),
				row.outcome,
				row.requests
			))
			.collect::<Vec<_>>(),
		[
			("sonarr/main".to_owned(), Class::Read, "GET", Outcome::Ok, 1),
			(
				"sonarr/main".to_owned(),
				Class::Read,
				"POST",
				Outcome::Ok,
				1
			),
			(
				"sonarr/main".to_owned(),
				Class::Write,
				"POST",
				Outcome::Ok,
				1
			),
		]
	);
	Ok(())
}

#[tokio::test]
async fn counts_a_notification_apart_from_the_writes() -> TestResult {
	let server = Server::replying(OK_JSON).await?;
	let connector = Connector::new()?;
	let ntfy = connector.client(TentacleId::new(Kind::Ntfy, "main"), server.settings()?);

	ntfy.send(Request::notify(Method::POST, "/"), far()).await?;

	let snapshot = connector.audit().snapshot();
	assert_eq!(Request::notify(Method::POST, "/").class(), Class::Notify);
	assert_eq!(snapshot.writes_sent(), 0);
	assert_eq!(snapshot.notifications_sent(), 1);
	assert_eq!(snapshot.requests_sent(), 1);
	assert_eq!(
		snapshot
			.rows
			.iter()
			.map(|row| (
				row.tentacle.to_string(),
				row.class,
				row.method.as_str(),
				row.outcome
			))
			.collect::<Vec<_>>(),
		[("ntfy/main".to_owned(), Class::Notify, "POST", Outcome::Ok)]
	);
	assert!(server.requests()[0].starts_with("POST / HTTP/1.1"));
	Ok(())
}

/// A notification needs no permit, so it must not be a way to change an app octarr manages: the
/// client of any tentacle that is not a notification channel refuses to send one.
#[tokio::test]
async fn only_a_notification_channel_sends_a_notification() -> TestResult {
	let server = Server::replying(OK_JSON).await?;
	let connector = Connector::new()?;
	let mut refused = Vec::new();

	// Every kind but ntfy. A new kind is refused too unless `notifies` names it
	for kind in [
		Kind::Bazarr,
		Kind::FlareSolverr,
		Kind::Gluetun,
		Kind::Jellyfin,
		Kind::Prowlarr,
		Kind::QBittorrent,
		Kind::Radarr,
		Kind::Seerr,
		Kind::Sonarr,
		Kind::Transmission,
	] {
		let client = connector.client(TentacleId::new(kind, "main"), server.settings()?);
		let request = Request::notify(Method::POST, "/api/v3/command");

		refused.push(client.send(request, far()).await);
		// Refused before the breaker and the wire: the client learned nothing about the app
		assert!(!client.vitals().reachable);
		assert_eq!(client.breaker().snapshot().state, BreakerState::Closed);
	}

	let snapshot = connector.audit().snapshot();
	assert_eq!(refused.len(), 10);
	assert!(
		refused
			.iter()
			.all(|result| matches!(result, Err(Error::Invalid(_)))),
		"{refused:?}"
	);
	assert_eq!(server.requests(), Vec::<String>::new());
	assert_eq!(snapshot.requests_sent(), 0);
	assert_eq!(snapshot.notifications_sent(), 0);
	assert_eq!(snapshot.count(|row| row.outcome == Outcome::Blocked), 10);
	Ok(())
}

/// The other half of the block: no tentacle but a notification channel's builds a notification
/// at all. The compiler cannot hold that inside one crate, so this reads the crate's sources.
#[test]
fn only_the_ntfy_tentacle_builds_a_notification() -> TestResult {
	fn sources(
		directory: &std::path::Path,
		found: &mut Vec<std::path::PathBuf>,
	) -> std::io::Result<()> {
		for entry in std::fs::read_dir(directory)? {
			let path = entry?.path();

			if path.is_dir() {
				sources(&path, found)?;
			} else if path.extension().is_some_and(|extension| extension == "rs") {
				found.push(path);
			}
		}

		Ok(())
	}

	let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
	let mut files = Vec::new();
	sources(&root, &mut files)?;
	let mut builders = Vec::new();

	for file in &files {
		let relative = file.strip_prefix(&root)?;
		let text = std::fs::read_to_string(file)?;

		// Any spelling of the call, also through an alias of `Request`
		if text.contains("notify(") {
			let module = relative
				.components()
				.next()
				.map(|part| part.as_os_str().to_string_lossy().into_owned());
			builders.push(module.unwrap_or_default());
		}
	}

	builders.sort();
	builders.dedup();
	assert!(files.len() > 20, "the sources were not found: {files:?}");
	// `http` defines the constructor and tests it
	assert_eq!(builders, ["http", "ntfy"]);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn the_audit_records_outcome_and_duration() -> TestResult {
	let server = Server::start(|mut stream, _| async move {
		let _ = read_request(&mut stream).await;
		std::future::pending::<()>().await;
	})
	.await?;
	let connector = Connector::new()?;
	let client = server.client(&connector)?;

	let _ = client
		.send(Request::get("/"), Instant::now() + Duration::from_secs(3))
		.await;
	let _ = client
		.send(Request::get("/"), Instant::now() + Duration::from_secs(7))
		.await;

	let snapshot = connector.audit().snapshot();
	let row = snapshot.rows.first().ok_or("no row")?;
	assert_eq!(snapshot.rows.len(), 1);
	assert_eq!((row.outcome, row.requests), (Outcome::Timeout, 2));
	assert_eq!(
		(row.total, row.slowest),
		(Duration::from_secs(10), Duration::from_secs(7))
	);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_write_whose_caller_stopped_waiting_is_still_counted() -> TestResult {
	let server = Server::start(|mut stream, _| async move {
		let _ = read_request(&mut stream).await;
		std::future::pending::<()>().await;
	})
	.await?;
	let connector = Connector::new()?;
	let client = server.client(&connector)?;
	let permit = WritePermit::for_tests();

	let request = Request::write(
		permit.take("command", "main", ("download", "ab"))?,
		Method::POST,
		"/api/v3/command",
	);
	let call = client.send(request, Instant::now() + Duration::from_secs(60));
	let abandoned = tokio::time::timeout(Duration::from_secs(1), call).await;

	let snapshot = connector.audit().snapshot();
	assert!(abandoned.is_err());
	assert_eq!(snapshot.writes_sent(), 1);
	assert_eq!(
		snapshot.rows.first().map(|row| row.outcome),
		Some(Outcome::Abandoned)
	);
	Ok(())
}

#[tokio::test]
async fn the_breaker_opens_after_failures_and_stops_the_requests() -> TestResult {
	let server =
		Server::replying(b"HTTP/1.1 500 Oops\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
			.await?;
	let connector = Connector::new()?;
	let client = server.client(&connector)?;
	let mut results = Vec::new();

	for _ in 0..8 {
		results.push(
			client
				.send(Request::get("/"), far())
				.await
				.map_err(|error| error.class()),
		);
	}

	assert_eq!(results[..5], [const { Err(ErrorClass::Status) }; 5]);
	assert_eq!(results[5..], [const { Err(ErrorClass::BreakerOpen) }; 3]);
	assert_eq!(server.requests().len(), 5, "an open breaker sends nothing");
	assert_eq!(client.breaker().snapshot().state, BreakerState::Open);
	assert_eq!(
		connector
			.audit()
			.snapshot()
			.count(|row| row.outcome == Outcome::Blocked),
		3
	);
	assert_eq!(connector.audit().snapshot().requests_sent(), 5);
	Ok(())
}

#[tokio::test]
async fn a_refused_credential_is_sent_once() -> TestResult {
	let server = Server::replying(
		b"HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
	)
	.await?;
	let client = server.client(&Connector::new()?)?;
	let mut results = Vec::new();

	for _ in 0..10 {
		results.push(
			client
				.send(Request::get("/"), far())
				.await
				.map_err(|error| error.class()),
		);
	}

	assert_eq!(results[0], Err(ErrorClass::Auth));
	assert_eq!(results[1..], [const { Err(ErrorClass::BreakerOpen) }; 9]);
	assert_eq!(server.requests().len(), 1);
	assert!(client.breaker().snapshot().refused_credential);
	Ok(())
}

#[tokio::test]
async fn a_client_error_does_not_open_the_breaker() -> TestResult {
	let server = Server::replying(
		b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
	)
	.await?;
	let client = server.client(&Connector::new()?)?;

	for _ in 0..10 {
		let _ = client.send(Request::get("/"), far()).await;
	}

	assert_eq!(client.breaker().snapshot().state, BreakerState::Closed);
	assert_eq!(server.requests().len(), 10);
	Ok(())
}

#[tokio::test]
async fn the_health_follows_the_last_requests() -> TestResult {
	let up = Server::replying(OK_JSON).await?;
	let connector = Connector::new()?;
	let healthy = Base::new(
		&connector,
		TentacleId::new(Kind::Sonarr, "main"),
		up.settings()?,
	);
	let listener = TcpListener::bind("127.0.0.1:0").await?;
	let gone = Settings::new(
		&format!("http://{}", listener.local_addr()?),
		Credential::None,
	)?;
	drop(listener);
	let unreachable = Base::new(&connector, TentacleId::new(Kind::Sonarr, "second"), gone);

	let before = healthy.health();
	healthy.client().send(Request::get("/"), far()).await?;
	let after = healthy.health();
	let _ = unreachable.client().send(Request::get("/"), far()).await;
	let down = unreachable.health();

	assert!(!before.reachable);
	assert_eq!((before.last_success, before.last_error), (None, None));
	assert!(after.reachable);
	assert!(after.last_success.is_some());
	assert_eq!(after.breaker.state, BreakerState::Closed);
	assert!(!down.reachable);
	assert_eq!(
		down.last_error.map(|error| error.class),
		Some(ErrorClass::Connect)
	);
	assert_eq!(down.last_success, None);
	assert_eq!(down.id.to_string(), "sonarr/second");
	Ok(())
}

#[test]
fn settings_refuse_a_url_that_could_hold_a_credential() {
	let credential = || Credential::None;

	assert!(Settings::new("http://127.0.0.1:8989", credential()).is_ok());
	assert!(Settings::new("https://sonarr.example/base", credential()).is_ok());
	assert!(matches!(
		Settings::new("ftp://127.0.0.1", credential()),
		Err(Error::Invalid(_))
	));
	assert!(matches!(
		Settings::new("not a url", credential()),
		Err(Error::Invalid(_))
	));
	assert!(matches!(
		Settings::new("http://user:pw@127.0.0.1", credential()),
		Err(Error::Invalid(_))
	));
	assert!(matches!(
		Settings::new("http://127.0.0.1/?apikey=x", credential()),
		Err(Error::Invalid(_))
	));
	assert!(matches!(
		Settings::new("http://127.0.0.1/#x", credential()),
		Err(Error::Invalid(_))
	));
}

#[test]
fn a_secret_scrubs_itself_out_of_text() {
	let secret = Secret::new("hunter2");

	assert_eq!(
		secret.scrub("key hunter2 and hunter2 again"),
		"key [redacted] and [redacted] again"
	);
	assert_eq!(Secret::new("").scrub("nothing to hide"), "nothing to hide");
	assert_eq!(secret.expose(), "hunter2");
}

/// What a Basic credential of `user` and [`KEY`] sends after the word `Basic`.
fn basic(user: &str) -> String {
	use base64::Engine as _;

	base64::engine::general_purpose::STANDARD.encode(format!("{user}:{KEY}"))
}

fn basic_settings(server: &Server, user: &str) -> Result<Settings, Error> {
	Settings::new(
		&format!("http://{}", server.address),
		Credential::Basic {
			user: user.to_owned(),
			password: Secret::new(KEY),
		},
	)
}

#[tokio::test]
async fn sends_a_basic_credential_a_header_and_json_and_reads_a_header_of_the_answer() -> TestResult
{
	let server = Server::replying(
		b"HTTP/1.1 409 Conflict\r\nx-example-session: abc123\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
	)
	.await?;
	let connector = Connector::new()?;
	let client = connector.client(
		TentacleId::new(Kind::Transmission, "main"),
		basic_settings(&server, "octarr")?,
	);

	let request = Request::read(Method::POST, "/transmission/rpc")
		.header("x-example-session", "old")
		.json(&serde_json::json!({ "method": "example" }))
		.accept(StatusCode::CONFLICT)
		.keep_header("x-example-session");
	let shown = format!("{request:?}");
	let response = client.send(request, far()).await?;

	let requests = server.requests();
	let sent = requests.first().ok_or("no request arrived")?;
	assert!(
		sent.contains(&format!("authorization: Basic {}\r\n", basic("octarr"))),
		"{sent}"
	);
	assert!(sent.contains("x-example-session: old\r\n"), "{sent}");
	assert!(
		sent.contains("content-type: application/json\r\n"),
		"{sent}"
	);
	assert!(sent.ends_with("\r\n\r\n{\"method\":\"example\"}"), "{sent}");
	assert_eq!(response.status, StatusCode::CONFLICT);
	assert_eq!(response.header("x-example-session"), Some("abc123"));
	assert_eq!(response.header("X-Example-Session"), Some("abc123"));
	assert_eq!(response.header("x-not-sent"), None);
	// A header's value can be anything a caller passed, so only its name is printed
	assert!(
		shown.contains("x-example-session") && !shown.contains("old"),
		"{shown}"
	);
	// A read stays a read whatever its method is
	assert_eq!(connector.audit().snapshot().writes_sent(), 0);
	Ok(())
}

#[tokio::test]
async fn a_basic_credential_is_scrubbed_as_it_is_and_as_the_header_carries_it() -> TestResult {
	let token = basic("octarr");
	let reply = format!(
		"HTTP/1.1 500 Oops\r\nconnection: close\r\n\r\nheader Basic {token} of octarr:{KEY}"
	);
	let server = Server::replying(reply).await?;
	let settings = basic_settings(&server, "octarr")?;
	let shown = format!("{settings:?}");
	let client = Connector::new()?.client(TentacleId::new(Kind::Transmission, "main"), settings);

	let result = client.send(Request::get("/"), far()).await;
	let decoded = client.redact(Error::Decode(format!("unexpected {token} and {KEY}")));

	assert_eq!(
		result,
		Err(Error::Status {
			code: 500,
			body: "header Basic [redacted] of octarr:[redacted]".to_owned(),
		})
	);
	assert_eq!(
		decoded,
		Error::Decode("unexpected [redacted] and [redacted]".to_owned())
	);
	// The user is no secret and shows. The password does not
	assert!(shown.contains("octarr") && !shown.contains(KEY), "{shown}");
	Ok(())
}

#[tokio::test]
async fn a_media_browser_credential_is_scrubbed_as_it_is_and_as_the_header_carries_it() -> TestResult
{
	// A token with a space and a quote, which the header carries percent-encoded
	let token = "zq7 media\"token";
	let settings = Settings::new(
		"http://jellyfin.example",
		Credential::MediaBrowser(Secret::new(token)),
	)?;
	let client = Connector::new()?.client(TentacleId::new(Kind::Jellyfin, "main"), settings);

	let redacted = client.redact(Error::Decode(format!(
		"unexpected {token} and zq7%20media%22token"
	)));

	assert_eq!(
		redacted,
		Error::Decode("unexpected [redacted] and [redacted]".to_owned())
	);
	Ok(())
}

/// An app that repeats a URL, a form or a JSON body in an error writes the credential as that
/// one spells it: percent-encoded with the hex digits in either case, with a plus for a space,
/// or escaped as a JSON writer escapes it. Every kind of credential comes out in each of those
/// spellings, and before the text is cut.
#[tokio::test]
async fn every_kind_of_credential_is_scrubbed_however_an_app_spells_it() -> TestResult {
	// A secret with what each spelling changes: a quote, a backslash, a slash, a space and a
	// control character. It is still one a header can hold
	let secret = "zq7/s3\"cret\\+key=&x y\tz9";
	let forms = |raw: &str| -> Result<Vec<String>, serde_json::Error> {
		let encoded = |upper: bool| -> String {
			raw.bytes()
				.map(|byte| match byte {
					b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
						char::from(byte).to_string()
					}
					_ if upper => format!("%{byte:02X}"),
					_ => format!("%{byte:02x}"),
				})
				.collect()
		};
		// As `serde_json` writes it, without the quotes around it
		let json = serde_json::to_string(raw)?.trim_matches('"').to_owned();
		// As a writer that escapes more than it has to writes it
		let escaped: String = raw
			.chars()
			.map(|c| match c {
				'"' | '\\' | '\t' => format!("\\u{:04X}", u32::from(c)),
				'/' | '=' => format!("\\u{:04x}", u32::from(c)),
				_ => c.to_string(),
			})
			.collect();

		Ok(vec![
			raw.to_owned(),
			encoded(true),
			encoded(false),
			// A form
			encoded(true).replace("%20", "+"),
			encoded(false).replace("%20", "+"),
			json.replace('/', "\\/"),
			json,
			escaped,
		])
	};
	let token = {
		use base64::Engine as _;

		base64::engine::general_purpose::STANDARD.encode(format!("octarr:{secret}"))
	};
	let kinds = [
		(
			"bearer",
			Credential::Bearer(Secret::new(secret)),
			forms(secret)?,
		),
		(
			"header",
			Credential::Header {
				name: "x-api-key",
				value: Secret::new(secret),
			},
			forms(secret)?,
		),
		(
			"media browser",
			Credential::MediaBrowser(Secret::new(secret)),
			forms(secret)?,
		),
		(
			"basic",
			Credential::Basic {
				user: "octarr".to_owned(),
				password: Secret::new(secret),
			},
			[forms(secret)?, forms(&token)?].concat(),
		),
	];
	// The lower-case form starts five characters before the place where the body is cut
	let filler = "x".repeat(195);
	let mut rows = Vec::new();

	for (kind, credential, forms) in kinds {
		let reply = format!(
			"HTTP/1.1 500 Oops\r\nconnection: close\r\n\r\n{filler}{} and more",
			forms[2]
		);
		let server = Server::replying(reply).await?;
		let settings = Settings::new(&format!("http://{}", server.address), credential)?;
		let client = Connector::new()?.client(TentacleId::new(Kind::Sonarr, "main"), settings);

		let cut = client.send(Request::get("/"), far()).await;
		// One error for each spelling: an error keeps only the start of its text
		let redact = |form: &String| client.redact(Error::Decode(format!("a {form} b")));
		let redacted: Vec<Error> = forms.iter().map(redact).collect();

		rows.push((kind, forms.len(), cut, redacted));
	}

	// The token of a user and a password has bytes that the spellings change too
	assert!(token.ends_with('='), "{token}");
	for (kind, forms, cut, redacted) in rows {
		assert_eq!(
			redacted,
			vec![Error::Decode("a [redacted] b".to_owned()); forms],
			"{kind}"
		);
		assert_eq!(
			cut,
			Err(Error::Status {
				code: 500,
				body: format!("{filler}[reda"),
			}),
			"{kind}"
		);
	}
	Ok(())
}

/// What an app sent is kept as one line. Unicode's line and paragraph separators break a line
/// as a newline does, and are not control characters.
#[tokio::test]
async fn the_text_of_an_app_in_an_error_is_one_line() -> TestResult {
	let text = "one\u{2028}two\u{2029}three\r\nfour\tfive";
	let server = Server::replying(format!(
		"HTTP/1.1 500 Oops\r\nconnection: close\r\n\r\n{text}"
	))
	.await?;
	let client = server.client(&Connector::new()?)?;

	let status = client.send(Request::get("/"), far()).await;
	let decoded = client.redact(Error::Decode(format!("{text}\u{2028}")));

	assert_eq!(
		status,
		Err(Error::Status {
			code: 500,
			body: "one two three  four five".to_owned(),
		})
	);
	assert_eq!(
		decoded,
		Error::Decode("one two three  four five".to_owned())
	);
	Ok(())
}

/// A test server owns what it answers with, and lets go of it once it is dropped: a test that
/// answers with megabytes does not keep them for the rest of the run.
#[tokio::test]
async fn a_test_server_lets_go_of_its_reply_when_it_is_dropped() -> TestResult {
	struct Reply(Vec<u8>, Arc<AtomicBool>);

	impl AsRef<[u8]> for Reply {
		fn as_ref(&self) -> &[u8] {
			&self.0
		}
	}

	impl Drop for Reply {
		fn drop(&mut self) {
			self.1.store(true, Ordering::SeqCst);
		}
	}

	let released = Arc::new(AtomicBool::new(false));
	let server = Server::replying(Reply(OK_JSON.to_vec(), Arc::clone(&released))).await?;
	let client = server.client(&Connector::new()?)?;

	client.send(Request::get("/"), far()).await?;
	let while_up = released.load(Ordering::SeqCst);
	drop(server);
	// The accepting task is dropped the next time the runtime gets to it
	for _ in 0..100 {
		if released.load(Ordering::SeqCst) {
			break;
		}

		tokio::task::yield_now().await;
	}

	assert!(!while_up);
	assert!(released.load(Ordering::SeqCst));
	Ok(())
}

/// A decoder quotes the value it could not read, and the app chose that value and its length.
/// The error keeps the start of it, read as the body of an error response is: the key comes out
/// where it begins in the kept text, however it is spelled and however far it runs, and what
/// comes after the kept text costs nothing and shows nowhere.
#[tokio::test]
async fn a_decode_error_keeps_its_start_whatever_length_the_app_gave_it() -> TestResult {
	/// How much text an error keeps, in characters.
	const KEPT: usize = 200;
	let prefix = "invalid type: string \"";
	// The key with every character percent-encoded, the hex digits in either case
	let mut spelled = String::new();
	for (index, byte) in KEY.bytes().enumerate() {
		if index % 2 == 0 {
			write!(spelled, "%{byte:02X}")?;
		} else {
			write!(spelled, "%{byte:02x}")?;
		}
	}
	// The key begins the value, begins at the last kept character, and begins after it
	let places = [0, KEPT - 1 - prefix.len(), KEPT - prefix.len()];
	let mut rows = Vec::new();

	for before in places {
		// A value longer than what is read of it, and one four thousand times that
		for tail in [1024, 4 * 1024 * 1024] {
			let body = format!(
				"{{\"n\":\"{}{spelled} {}\"}}",
				"x".repeat(before),
				"y".repeat(tail)
			);
			let reply = format!(
				"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
					 connection: close\r\n\r\n{body}",
				body.len()
			);
			let server = Server::replying(reply).await?;
			let client = server.client(&Connector::new()?)?;

			rows.push(
				client
					.json::<BTreeMap<String, u64>>(Request::get("/"), far())
					.await,
			);
		}
	}

	let decode = |text: String| Err(Error::Decode(text));
	let at_the_start = format!(
		"{prefix}[redacted] {}",
		"y".repeat(KEPT - prefix.len() - spelled.len() - 1)
	);
	let at_the_end = format!("{prefix}{}[", "x".repeat(places[1]));
	let after = format!("{prefix}{}", "x".repeat(places[2]));
	assert_eq!(spelled.len(), KEY.len() * 3);
	// The same from the value of a kilobyte and from the one of four megabytes
	assert_eq!(
		rows,
		[
			decode(at_the_start.clone()),
			decode(at_the_start),
			decode(at_the_end.clone()),
			decode(at_the_end),
			decode(after.clone()),
			decode(after),
		]
	);
	Ok(())
}

/// A response's headers and body are what an app sent, and an app can repeat a secret in any
/// of them, the content type too, and not only the credential octarr could take out. Its
/// `Debug` output says how the exchange ended and no more, and only a header the request asked
/// for is kept at all.
#[tokio::test]
async fn a_response_prints_neither_its_headers_nor_its_body() -> TestResult {
	let reply = format!(
		"HTTP/1.1 200 OK\r\ncontent-type: application/json; echo=zq7-another-secret\r\n\
			 x-echo: {KEY}\r\n\
			 set-cookie: session={KEY}\r\nx-wanted: abc123\r\nconnection: close\r\n\r\n\
			 {{\"key\":\"{KEY}\"}}"
	);
	let server = Server::replying(reply).await?;
	let client = server.client(&Connector::new()?)?;

	let response = client
		.send(Request::get("/").keep_header("x-wanted"), far())
		.await?;

	let length = response.body.len();
	assert_eq!(
		format!("{response:?}"),
		format!("Response {{ status: 200, length: {length}, .. }}")
	);
	assert_eq!(response.header("x-wanted"), Some("abc123"));
	assert_eq!(response.header("X-Wanted"), Some("abc123"));
	// Not asked for, so not kept
	assert_eq!(response.header("x-echo"), None);
	assert_eq!(response.header("set-cookie"), None);
	assert_eq!(response.header("content-type"), None);
	Ok(())
}

#[tokio::test]
async fn a_user_name_with_a_colon_is_refused_before_anything_is_sent() -> TestResult {
	let server = Server::replying(OK_JSON).await?;
	let connector = Connector::new()?;
	let client = connector.client(
		TentacleId::new(Kind::Transmission, "main"),
		basic_settings(&server, "oct:arr")?,
	);

	let result = client.send(Request::get("/"), far()).await;

	assert!(matches!(result, Err(Error::Invalid(_))), "{result:?}");
	assert_eq!(server.requests(), Vec::<String>::new());
	Ok(())
}

#[tokio::test]
async fn an_error_found_in_a_good_answer_is_the_outcome_of_its_request() -> TestResult {
	let server = Server::replying(OK_JSON).await?;
	let connector = Connector::new()?;
	let client = server.client(&connector)?;

	let result: Result<(), Error> = client
		.run(Request::read(Method::POST, "/rpc"), far(), |response| {
			Err(Error::Status {
				code: 400,
				body: format!("refused inside a {}: {KEY}", response.status.as_u16()),
			})
		})
		.await;

	let snapshot = connector.audit().snapshot();
	let row = snapshot.rows.first().ok_or("no row")?;
	assert_eq!(
		result,
		Err(Error::Status {
			code: 400,
			body: "refused inside a 200: [redacted]".to_owned(),
		})
	);
	assert_eq!(snapshot.rows.len(), 1);
	assert_eq!(
		(row.class, row.method.as_str(), row.outcome, row.requests),
		(Class::Read, "POST", Outcome::Status, 1)
	);
	// The app answered and said no, which is nothing for a breaker
	assert_eq!(client.breaker().snapshot().consecutive_failures, 0);
	Ok(())
}
