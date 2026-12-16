use std::collections::VecDeque;
use std::convert::Infallible;
use std::path::PathBuf;

use tokio::io::AsyncReadExt as _;
use tokio::net::TcpListener;

use super::*;

fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
	let mut map = HeaderMap::new();

	for (name, value) in pairs {
		map.append(
			HeaderName::from_bytes(name.as_bytes()).unwrap_or_else(|e| panic!("{e}")),
			HeaderValue::from_str(value).unwrap_or_else(|e| panic!("{e}")),
		);
	}

	map
}

fn value<'a>(map: &'a HeaderMap, name: &str) -> Option<&'a str> {
	map.get(name).and_then(|v| v.to_str().ok())
}

fn forwarded(map: &mut HeaderMap, uri: &str, client: &str, proto: &'static str) {
	forwarded_for(map, uri, client, proto, None);
}

fn forwarded_for(
	map: &mut HeaderMap,
	uri: &str,
	client: &str,
	proto: &'static str,
	user: Option<&str>,
) {
	let secret = Secret::new("s3cret".to_owned());
	let uri: Uri = uri.parse().unwrap_or_else(|e| panic!("{e}"));

	forward_headers(
		map,
		&uri,
		Forwarding {
			secret: &secret,
			client,
			proto,
			user,
			engine: &[],
		},
	)
	.unwrap_or_else(|e| panic!("{e}"));
}

/// A body of `chunks` without a declared size, as a client that streams sends it.
struct Chunks(VecDeque<Bytes>);

impl http_body::Body for Chunks {
	type Data = Bytes;
	type Error = Infallible;

	fn poll_frame(
		mut self: Pin<&mut Self>,
		_: &mut Context<'_>,
	) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
		Poll::Ready(self.0.pop_front().map(|chunk| Ok(Frame::data(chunk))))
	}
}

fn streamed(chunks: Vec<Bytes>) -> Body {
	Body::new(Chunks(chunks.into()))
}

#[test]
fn strips_hop_by_hop_headers_and_those_connection_names() {
	let mut map = headers(&[
		("connection", "keep-alive, x-private"),
		("keep-alive", "timeout=5"),
		("x-private", "1"),
		("transfer-encoding", "chunked"),
		("te", "trailers"),
		("upgrade", "websocket"),
		("content-type", "text/html"),
		("set-cookie", "a=1"),
		("set-cookie", "b=2"),
	]);

	strip_hop_by_hop(&mut map);

	let mut names: Vec<&str> = map.keys().map(HeaderName::as_str).collect();
	names.sort_unstable();
	assert_eq!(names, ["content-type", "set-cookie"]);
	assert_eq!(map.get_all("set-cookie").iter().count(), 2);
}

#[test]
fn a_credential_the_client_sent_never_reaches_the_web_process() {
	let mut map = headers(&[
		("authorization", "Bearer oct_0123456789abcdef_secret"),
		("authorization", "Basic YWxleDpwYXNz"),
		("accept", "text/html"),
	]);

	forwarded(&mut map, "/account", "203.0.113.1", "https");

	assert_eq!(map.get_all("authorization").iter().count(), 0);
	assert_eq!(value(&map, "accept"), Some("text/html"));
}

#[tokio::test]
async fn a_connection_field_that_is_not_a_list_of_names_is_refused() {
	// Nothing listens there: a request that is forwarded gets a 502, one that is refused never
	// gets that far
	let upstream = Upstream::new(1, Secret::new("s3cret".to_owned()));
	let asked = |connection: &'static [u8]| {
		let request = Request::get("/")
			.header(
				header::CONNECTION,
				HeaderValue::from_bytes(connection).unwrap_or_else(|e| panic!("{e}")),
			)
			.header("x-private", "for the engine only")
			.body(Body::empty())
			.unwrap_or_else(|e| panic!("{e}"));

		async {
			upstream
				.forward(request, "203.0.113.9", "http", None)
				.await
				.status()
		}
	};

	// One opaque byte would hide `x-private` from the list of headers to drop
	assert_eq!(asked(b"x-private, \xff").await, StatusCode::BAD_REQUEST);
	assert_eq!(
		asked(b"x-private, not a name").await,
		StatusCode::BAD_REQUEST
	);
	assert_eq!(asked(b"\"x-private\"").await, StatusCode::BAD_REQUEST);

	assert_eq!(
		asked(b"keep-alive, X-Private").await,
		StatusCode::BAD_GATEWAY
	);
	assert_eq!(asked(b" close ,, ").await, StatusCode::BAD_GATEWAY);
}

#[test]
fn replaces_what_only_the_engine_may_say() {
	let mut map = headers(&[
		("host", "octarr.example"),
		("x-forwarded-for", "6.6.6.6"),
		("x-forwarded-for", "7.7.7.7"),
		("x-forwarded-proto", "https"),
		("x-forwarded-host", "evil.example"),
		("x-forwarded-port", "443"),
		("forwarded", "for=6.6.6.6"),
		("x-octarr-engine", "guess"),
		("x-octarr-user", "admin"),
		("x-octarrr", "kept"),
		("cookie", "session=1"),
	]);

	forwarded(&mut map, "/settings?tab=1", "9.9.9.9", "http");

	assert_eq!(value(&map, "x-octarr-engine"), Some("s3cret"));
	assert_eq!(value(&map, "x-forwarded-for"), Some("9.9.9.9"));
	assert_eq!(map.get_all("x-forwarded-for").iter().count(), 1);
	assert_eq!(value(&map, "x-forwarded-proto"), Some("http"));
	assert_eq!(value(&map, "x-forwarded-host"), Some("octarr.example"));
	assert_eq!(value(&map, "host"), Some("octarr.example"));
	assert_eq!(value(&map, "cookie"), Some("session=1"));
	assert_eq!(value(&map, "x-octarrr"), Some("kept"));

	for gone in ["x-forwarded-port", "forwarded", "x-octarr-user"] {
		assert!(!map.contains_key(gone), "{gone}");
	}
}

#[test]
fn nothing_of_the_engines_own_leaves_with_a_response() {
	let mut map = headers(&[
		("content-type", "text/html; charset=utf-8"),
		("x-octarr-engine", "the-secret"),
		("X-Octarr-User", "eyJpZCI6IjEifQ"),
		("x-octarr-anything", "else"),
		("x-octarrr", "not the engine's"),
		("set-cookie", "octarr_session=abc; Path=/; HttpOnly"),
		("set-cookie", "theme=dark; Path=/"),
		("connection", "keep-alive, x-private"),
		("x-private", "1"),
		("cache-control", "public, max-age=31536000, immutable"),
	]);

	relay_headers(&mut map);

	let mut left: Vec<&str> = map.keys().map(HeaderName::as_str).collect();
	left.sort_unstable();

	assert_eq!(
		left,
		["cache-control", "content-type", "set-cookie", "x-octarrr"]
	);
	assert_eq!(
		map.get_all("set-cookie")
			.iter()
			.filter_map(|value| value.to_str().ok())
			.collect::<Vec<_>>(),
		["octarr_session=abc; Path=/; HttpOnly", "theme=dark; Path=/"]
	);
}

#[test]
fn the_secret_stays_out_of_a_debug_print() {
	let mut map = HeaderMap::new();

	forwarded(&mut map, "/", "1.2.3.4", "http");

	let printed = format!("{map:?}");
	assert!(!printed.contains("s3cret"), "{printed}");
}

#[test]
fn takes_host_from_an_http2_authority() {
	let mut map = HeaderMap::new();

	forwarded(&mut map, "https://octarr.example/", "1.2.3.4", "https");

	assert_eq!(value(&map, "host"), Some("octarr.example"));
	assert_eq!(value(&map, "x-forwarded-host"), Some("octarr.example"));
	assert_eq!(value(&map, "x-forwarded-proto"), Some("https"));
}

#[test]
fn joins_http2_cookie_crumbs_into_one_line() {
	let mut map = headers(&[("cookie", "a=1"), ("cookie", "b=2"), ("cookie", "c=3")]);

	forwarded(&mut map, "/", "1.2.3.4", "https");

	assert_eq!(map.get_all("cookie").iter().count(), 1);
	assert_eq!(value(&map, "cookie"), Some("a=1; b=2; c=3"));
}

#[tokio::test]
async fn a_body_within_the_limit_passes_whole() {
	let tripped = Arc::new(AtomicBool::new(false));
	let body = streamed(vec![Bytes::from(vec![b'x'; 6]), Bytes::from(vec![b'y'; 4])]);
	let capped = Capped::new(body, 10, Arc::clone(&tripped));

	let collected = capped.collect().await.unwrap_or_else(|e| panic!("{e}"));

	assert_eq!(&collected.to_bytes()[..], b"xxxxxxyyyy");
	assert!(!tripped.load(Ordering::Relaxed));
}

#[tokio::test]
async fn a_body_over_the_limit_fails_after_it_was_read_to_its_end() {
	let tripped = Arc::new(AtomicBool::new(false));
	let body = streamed(vec![
		Bytes::from(vec![b'x'; 6]),
		Bytes::from(vec![b'y'; 5]),
		Bytes::from(vec![b'z'; 100]),
	]);
	let mut capped = Capped::new(body, 10, Arc::clone(&tripped));

	// What fits goes on; the chunk that goes over and the rest are read and dropped
	let first = capped.frame().await;
	assert!(
		first.is_some_and(|frame| frame.is_ok_and(|frame| length(&frame) == 6)),
		"the first chunk fits"
	);

	let second = capped.frame().await;
	assert!(
		second.is_some_and(|frame| frame.is_err_and(|error| error.is::<TooLarge>())),
		"the body ends in the error"
	);
	assert!(tripped.load(Ordering::Relaxed));
}

#[tokio::test]
async fn a_body_far_over_the_limit_is_not_read_to_its_end() {
	let tripped = Arc::new(AtomicBool::new(false));
	let chunk = Bytes::from(vec![b'x'; 512 * 1024]);
	let body = streamed(vec![chunk.clone(), chunk.clone(), chunk.clone(), chunk]);
	let mut capped = Capped::new(body, 10, Arc::clone(&tripped));

	assert!(
		capped
			.frame()
			.await
			.is_some_and(|frame| frame.is_err_and(|error| error.is::<TooLarge>()))
	);
	// Two chunks used up the megabyte the engine reads on for; two more were never asked for
	assert!(
		capped
			.inner
			.frame()
			.await
			.is_some_and(|frame| frame.is_ok())
	);
}

#[test]
fn a_request_without_a_body_goes_on_without_one() {
	let capped = Capped::new(Body::empty(), 10, Arc::new(AtomicBool::new(false)));

	assert!(http_body::Body::is_end_stream(&capped));
	assert_eq!(http_body::Body::size_hint(&capped).exact(), Some(0));
}

#[test]
fn reads_the_size_a_request_declares() {
	assert_eq!(
		declared_length(&headers(&[("content-length", "262145")])),
		Some(262_145)
	);
	assert_eq!(
		declared_length(&headers(&[("content-length", "many")])),
		None
	);
	assert_eq!(declared_length(&HeaderMap::new()), None);
}

#[test]
fn the_body_limit_is_the_apps() {
	let source = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
		.join("../../../packages/core/src/server/body-limit.ts");
	let text = std::fs::read_to_string(&source)
		.unwrap_or_else(|error| panic!("{}: {error}", source.display()));
	let expression = text
		.lines()
		.find_map(|line| line.strip_prefix("export const MAX_BODY_BYTES = "))
		.unwrap_or_else(|| panic!("no MAX_BODY_BYTES in {}", source.display()));
	let product: u64 = expression
		.split('*')
		.map(|factor| {
			factor
				.trim()
				.replace('_', "")
				.parse::<u64>()
				.unwrap_or_else(|error| panic!("{expression}: {error}"))
		})
		.product();

	assert_eq!(
		MAX_BODY_BYTES, product,
		"the engine and the app must refuse a body at the same size"
	);
}

#[tokio::test]
async fn the_unavailable_page_is_self_contained_and_says_when_to_retry() {
	let response = unavailable(StatusCode::SERVICE_UNAVAILABLE);

	assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
	assert_eq!(value(response.headers(), "retry-after"), Some("5"));
	assert_eq!(value(response.headers(), "cache-control"), Some("no-store"));
	assert_eq!(
		value(response.headers(), "content-type"),
		Some("text/html; charset=utf-8")
	);

	let body = response
		.into_body()
		.collect()
		.await
		.unwrap_or_else(|e| panic!("{e}"))
		.to_bytes();
	let page = String::from_utf8_lossy(&body);

	assert!(page.starts_with("<!doctype html>"), "{page}");

	// Nothing to fetch: the web process that would serve it is the thing that is down
	for external in [
		"http://", "https://", "src=", "href=", "url(", "@import", "<script",
	] {
		assert!(!page.contains(external), "{external} in {page}");
	}
}

#[test]
fn refusals_are_never_cached() {
	let response = too_large();

	assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
	assert_eq!(value(response.headers(), "cache-control"), Some("no-store"));
}

#[tokio::test(start_paused = true)]
async fn a_probe_that_gets_no_answer_gives_up_and_closes_its_connection() {
	let listener = TcpListener::bind((LOOPBACK, 0))
		.await
		.unwrap_or_else(|e| panic!("{e}"));
	let port = listener
		.local_addr()
		.unwrap_or_else(|e| panic!("{e}"))
		.port();

	// A web process that takes the connection and never answers
	let server = tokio::spawn(async move {
		let (mut stream, _) = listener.accept().await.unwrap_or_else(|e| panic!("{e}"));
		let mut buffer = [0_u8; 4096];

		while stream.read(&mut buffer).await.is_ok_and(|read| read > 0) {}
	});

	let upstream = Upstream::new(port, Secret::new("secret".to_owned()));
	let result = upstream.probe(Duration::from_secs(5)).await;

	assert_eq!(result, Err("no answer in 5000 ms".to_owned()));

	// The probe gave up: the other end must see the connection close, not wait forever
	tokio::time::timeout(Duration::from_secs(60), server)
		.await
		.unwrap_or_else(|_| panic!("the probe's connection outlived its timeout"))
		.unwrap_or_else(|e| panic!("{e}"));
}

#[tokio::test]
async fn a_probe_of_a_port_nobody_listens_on_says_so() {
	// Bound and dropped: the port is free again, and nothing listens on it
	let port = TcpListener::bind((LOOPBACK, 0))
		.await
		.and_then(|listener| listener.local_addr())
		.unwrap_or_else(|e| panic!("{e}"))
		.port();
	let upstream = Upstream::new(port, Secret::new("secret".to_owned()));

	let result = upstream.probe(Duration::from_secs(5)).await;

	assert!(
		result
			.as_ref()
			.is_err_and(|error| error.starts_with("connect: ")),
		"{result:?}"
	);
}
