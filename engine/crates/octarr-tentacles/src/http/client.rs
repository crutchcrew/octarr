//! The connector every tentacle shares and the client each one owns.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use octarr_core::actions::WritePermit;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderName, HeaderValue};
use reqwest::redirect::Policy;
use reqwest::{Method, StatusCode, Url, multipart};
use serde::de::DeserializeOwned;
use tokio::time::timeout_at;

use super::audit::{Audit, Class, Outcome};
use super::{Error, Secret, decode};
use crate::Instant;
use crate::breaker::{Breaker, BreakerConfig, Signal};
use crate::health::{Kind, LastError, TentacleId};
use crate::sync::lock;

/// The largest response body a tentacle reads unless its settings say otherwise. A library of a
/// few thousand series is a few megabytes of JSON.
const DEFAULT_MAX_BODY: usize = 32 * 1024 * 1024;

/// How much of an error response's body an [`Error::Status`] keeps.
const ERROR_BODY_CHARS: usize = 200;

/// The connection pool, the TLS setup and the audit, shared by every tentacle. The head makes one
/// and hands it to each tentacle it builds.
#[derive(Debug, Clone)]
pub struct Connector {
	http: reqwest::Client,
	audit: Arc<Audit>,
}

impl Connector {
	/// A connector with no timeout of its own, no redirects and no proxy.
	///
	/// - No timeout: every call brings its deadline.
	/// - No redirects: a request that carries a credential must not follow an app, or a proxy in
	///   front of it, to another host. A redirect comes back as [`Error::Status`].
	/// - No proxy: reqwest would otherwise read proxy settings from the environment, and a
	///   tentacle reads no environment variable.
	///
	/// Fails with [`Error::Connect`] only when the TLS setup cannot be built.
	pub fn new() -> Result<Self, Error> {
		let http = reqwest::Client::builder()
			.redirect(Policy::none())
			.no_proxy()
			.pool_idle_timeout(Duration::from_secs(60))
			.build()
			.map_err(Error::from_transport)?;

		Ok(Self {
			http,
			audit: Arc::new(Audit::default()),
		})
	}

	/// The audit of every request made through this connector.
	#[must_use]
	pub fn audit(&self) -> &Audit {
		&self.audit
	}

	/// The client of the tentacle `id`, reaching the app at `settings`.
	#[must_use]
	pub fn client(&self, id: TentacleId, settings: Settings) -> Client {
		Client {
			inner: Arc::new(Inner {
				id,
				http: self.http.clone(),
				audit: Arc::clone(&self.audit),
				breaker: Breaker::new(settings.breaker),
				settings,
				vitals: Mutex::new(Vitals::default()),
				channel: AtomicBool::new(false),
			}),
		}
	}
}

/// How a tentacle proves who it is to its app.
#[derive(Debug, Clone)]
pub enum Credential {
	/// The app takes requests without one.
	None,
	/// `Authorization: Bearer <secret>`
	Bearer(Secret),
	/// `Authorization: MediaBrowser Token="<secret>"`, as Jellyfin reads it. The secret is the
	/// token alone, so an error that echoes it is still scrubbed.
	MediaBrowser(Secret),
	/// The secret as the value of a header the app names, such as `X-Api-Key`.
	Header {
		/// The header's name, in lower case.
		name: &'static str,
		/// The header's whole value.
		value: Secret,
	},
	/// `Authorization: Basic <base64 of user:password>`, as RFC 7617 writes it.
	Basic {
		/// The user name. It is not the secret, so `Debug` shows it.
		user: String,
		/// The password.
		password: Secret,
	},
}

impl Credential {
	/// `text` with the credential taken out: as it is, and percent-encoded with the hex digits in
	/// either case, which is how an app that repeats a URL or a header in an error writes it.
	/// For a user and a password that is the password and the base64 of the pair, which anyone
	/// can decode.
	fn scrub(&self, text: &str) -> String {
		let mut forms: Vec<String> = self
			.secrets()
			.into_iter()
			.flat_map(|secret| {
				[
					percent_encoded(&secret, Hex::Upper),
					percent_encoded(&secret, Hex::Lower),
					secret,
				]
			})
			.filter(|form| !form.is_empty())
			.collect();

		// The longest first. An encoded form can hold a shorter one, and with the shorter one
		// taken out first the rest of the longer one would stay
		forms.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
		forms.dedup();

		forms
			.into_iter()
			.fold(text.to_owned(), |text, form| Secret::new(form).scrub(&text))
	}

	/// Every text of this credential that must not show anywhere.
	fn secrets(&self) -> Vec<String> {
		match self {
			Self::None => Vec::new(),
			Self::Bearer(secret)
			| Self::MediaBrowser(secret)
			| Self::Header { value: secret, .. } => vec![secret.expose().to_owned()],
			Self::Basic { user, password } => {
				vec![password.expose().to_owned(), basic_token(user, password)]
			}
		}
	}

	/// The header this credential is sent as, marked sensitive so the HTTP stack never prints it.
	fn header(&self) -> Result<Option<(HeaderName, HeaderValue)>, Error> {
		const UNUSABLE: Error = Error::Invalid("the credential cannot be sent as a header");

		let (name, text) = match self {
			Self::None => return Ok(None),
			Self::Bearer(secret) => (AUTHORIZATION, format!("Bearer {}", secret.expose())),
			Self::MediaBrowser(secret) => (
				AUTHORIZATION,
				format!(
					"MediaBrowser Token=\"{}\"",
					percent_encoded(secret.expose(), Hex::Upper)
				),
			),
			Self::Header { name, value } => {
				let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| UNUSABLE)?;
				(name, value.expose().to_owned())
			}
			// The colon ends the user name, so one inside it would move part of it to the password
			Self::Basic { user, .. } if user.contains(':') => return Err(UNUSABLE),
			Self::Basic { user, password } => (
				AUTHORIZATION,
				format!("Basic {}", basic_token(user, password)),
			),
		};
		let mut value = HeaderValue::from_str(&text).map_err(|_| UNUSABLE)?;
		value.set_sensitive(true);

		Ok(Some((name, value)))
	}
}

/// `text` with every byte outside the unreserved set of RFC 3986 percent-encoded. Jellyfin
/// URL-decodes each value of its `Authorization` header, and a quote or a comma would end one.
fn percent_encoded(text: &str, hex: Hex) -> String {
	text.bytes()
		.map(|byte| {
			if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
				char::from(byte).to_string()
			} else {
				match hex {
					Hex::Upper => format!("%{byte:02X}"),
					Hex::Lower => format!("%{byte:02x}"),
				}
			}
		})
		.collect()
}

/// The case of the hex digits of a percent-encoded byte. RFC 3986 asks for upper case and takes
/// both, and apps write both.
#[derive(Clone, Copy)]
enum Hex {
	Upper,
	Lower,
}

/// What a Basic credential sends after the word `Basic`.
fn basic_token(user: &str, password: &Secret) -> String {
	BASE64.encode(format!("{user}:{}", password.expose()))
}

/// Where one app is and how to reach it. The head builds this from its configuration: a tentacle
/// reads no environment variable.
#[derive(Debug, Clone)]
pub struct Settings {
	base_url: Url,
	/// The credential the app asks for.
	pub credential: Credential,
	/// The largest response body to read, in bytes. A larger one fails with [`Error::Decode`].
	pub max_body: usize,
	/// When the tentacle's breaker opens.
	pub breaker: BreakerConfig,
}

impl Settings {
	/// Settings for the app at `base_url`, which may have a path when the app is served under
	/// one. The URL must be `http` or `https` and hold no user, password, query or fragment: a
	/// credential belongs in `credential`, where it cannot be printed.
	pub fn new(base_url: &str, credential: Credential) -> Result<Self, Error> {
		let base_url =
			Url::parse(base_url).map_err(|_| Error::Invalid("the base URL is not a URL"))?;

		if !matches!(base_url.scheme(), "http" | "https") {
			return Err(Error::Invalid("the base URL must be http or https"));
		}

		if !base_url.username().is_empty() || base_url.password().is_some() {
			return Err(Error::Invalid(
				"the base URL must not hold a user or a password",
			));
		}

		if base_url.query().is_some() || base_url.fragment().is_some() {
			return Err(Error::Invalid(
				"the base URL must not hold a query or a fragment",
			));
		}

		Ok(Self {
			base_url,
			credential,
			max_body: DEFAULT_MAX_BODY,
			breaker: BreakerConfig::default(),
		})
	}

	/// The app's base URL.
	#[must_use]
	pub const fn base_url(&self) -> &Url {
		&self.base_url
	}

	/// The URL of `path` under the base URL, with `query` as its query string.
	fn url(&self, path: &str, query: &[(String, String)]) -> Url {
		let mut url = self.base_url.clone();
		let base = self.base_url.path().trim_end_matches('/');

		url.set_path(&format!("{base}/{}", path.trim_start_matches('/')));

		if !query.is_empty() {
			url.query_pairs_mut().extend_pairs(query);
		}

		url
	}
}

/// A file sent as one part of a form.
#[derive(Clone)]
struct FilePart {
	field: String,
	name: String,
	bytes: Vec<u8>,
}

/// One request to an app, classed as a read, a write or a notification when it is built.
///
/// Only the tentacles in this crate build requests, so only they decide what is a read. Another
/// crate gets a tentacle's typed operations and can name this type, which is all it can do with
/// it:
///
/// ```
/// use octarr_tentacles::http::{Class, Request};
/// fn class_of(request: &Request) -> Class {
///     request.class()
/// }
/// ```
///
/// It cannot build a request, as a read or as anything else:
///
/// ```compile_fail,E0624
/// use octarr_tentacles::http::{Class, Request};
/// let request = Request::get("/api/v2/torrents/delete");
/// ```
///
/// ```compile_fail,E0624
/// use octarr_tentacles::http::{Class, Method, Request};
/// let request = Request::read(Method::POST, "/api/v2/torrents/delete");
/// ```
///
/// ```compile_fail,E0624
/// use octarr_tentacles::http::{Method, Request};
/// let request = Request::notify(Method::POST, "/");
/// ```
///
/// Inside this crate a write takes a `&WritePermit`, and the class is fixed when the request is
/// built.
#[derive(Clone)]
pub struct Request {
	class: Class,
	method: Method,
	path: String,
	query: Vec<(String, String)>,
	headers: Vec<(&'static str, String)>,
	form: Vec<(String, String)>,
	files: Vec<FilePart>,
	json: Option<Vec<u8>>,
	accepted: Vec<StatusCode>,
	kept: Vec<&'static str>,
}

impl Request {
	/// A request that only reads. `path` is relative to the app's base URL.
	///
	/// The method is a parameter because some apps read over `POST`. Classing a request that
	/// changes something as a read is the one way around the write block, so a tentacle checks
	/// each call against the app's source or documentation before it uses this.
	#[must_use]
	pub(crate) fn read(method: Method, path: impl Into<String>) -> Self {
		Self::new(Class::Read, method, path.into())
	}

	/// A `GET` that only reads.
	#[must_use]
	pub(crate) fn get(path: impl Into<String>) -> Self {
		Self::read(Method::GET, path)
	}

	/// A request that can change something in the app. The permit proves the action kernel
	/// allowed it.
	#[must_use]
	pub(crate) fn write(_permit: &WritePermit, method: Method, path: impl Into<String>) -> Self {
		Self::new(Class::Write, method, path.into())
	}

	/// A request that hands a notification to a notification channel, such as ntfy.
	///
	/// A notification changes nothing in the media stack, so it takes no permit and the audit
	/// counts it apart from the writes. That makes this the second way around the write block,
	/// and it is closed twice: only the tentacle of a channel calls this, which a test of the
	/// crate's sources holds, and a [`Client`] of any other kind of tentacle refuses to send
	/// what it returns.
	#[must_use]
	pub(crate) fn notify(method: Method, path: impl Into<String>) -> Self {
		Self::new(Class::Notify, method, path.into())
	}

	const fn new(class: Class, method: Method, path: String) -> Self {
		Self {
			class,
			method,
			path,
			query: Vec::new(),
			headers: Vec::new(),
			form: Vec::new(),
			files: Vec::new(),
			json: None,
			accepted: Vec::new(),
			kept: Vec::new(),
		}
	}

	/// Makes `status` an answer to this request instead of an [`Error::Status`]. For a request
	/// that asks a question with its status, such as whether an endpoint exists. 401 and 403 stay
	/// [`Error::Auth`].
	#[must_use]
	pub(crate) fn accept(mut self, status: StatusCode) -> Self {
		self.accepted.push(status);
		self
	}

	/// Adds one query parameter.
	#[must_use]
	#[expect(
		clippy::needless_pass_by_value,
		reason = "callers pass numbers, flags and text alike, and a reference at every call would be noise"
	)]
	pub(crate) fn query(mut self, name: &str, value: impl ToString) -> Self {
		self.query.push((name.to_owned(), value.to_string()));
		self
	}

	/// Adds one header, for what an app asks for beside its credential, such as a session id.
	/// `name` is in lower case.
	#[must_use]
	pub(crate) fn header(mut self, name: &'static str, value: impl Into<String>) -> Self {
		self.headers.push((name, value.into()));
		self
	}

	/// Keeps the header `name` of the answer, for [`Response::header`]. No other header of an
	/// answer is kept: an app can repeat a credential in one. `name` is in lower case.
	#[must_use]
	pub(crate) fn keep_header(mut self, name: &'static str) -> Self {
		self.kept.push(name);
		self
	}

	/// Adds one form field. The body is sent URL-encoded, or as a multipart form once a
	/// [`Request::file`] is added.
	#[must_use]
	#[expect(
		clippy::needless_pass_by_value,
		reason = "callers pass numbers, flags and text alike, and a reference at every call would be noise"
	)]
	pub(crate) fn form(mut self, name: &str, value: impl ToString) -> Self {
		self.form.push((name.to_owned(), value.to_string()));
		self
	}

	/// Adds one file, which makes the body a multipart form.
	#[must_use]
	pub(crate) fn file(mut self, field: &str, name: &str, bytes: Vec<u8>) -> Self {
		self.files.push(FilePart {
			field: field.to_owned(),
			name: name.to_owned(),
			bytes,
		});
		self
	}

	/// Sets a JSON body. It replaces any form field.
	#[must_use]
	pub(crate) fn json(mut self, body: &serde_json::Value) -> Self {
		self.json = Some(body.to_string().into_bytes());
		self
	}

	/// Whether the request reads, writes or notifies.
	#[must_use]
	pub const fn class(&self) -> Class {
		self.class
	}

	/// The HTTP method.
	#[must_use]
	pub const fn method(&self) -> &Method {
		&self.method
	}

	/// The path, relative to the app's base URL.
	#[must_use]
	pub fn path(&self) -> &str {
		&self.path
	}
}

/// Prints the class, the method and the path. Parameter and field values can be anything a caller
/// passed, a credential included, so only their names are printed.
impl fmt::Debug for Request {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		let names = |pairs: &[(String, String)]| -> Vec<String> {
			pairs.iter().map(|(name, _)| name.clone()).collect()
		};

		f.debug_struct("Request")
			.field("class", &self.class)
			.field("method", &self.method)
			.field("path", &self.path)
			.field("query", &names(&self.query))
			.field(
				"headers",
				&self
					.headers
					.iter()
					.map(|(name, _)| *name)
					.collect::<Vec<_>>(),
			)
			.field("form", &names(&self.form))
			.field("files", &self.files.len())
			.field("json", &self.json.is_some())
			.field("accepted", &self.accepted)
			.field("kept", &self.kept)
			.finish()
	}
}

/// A response with a success status, or one the request accepted, read whole.
///
/// Its `Debug` output is the status, the length of the body and the content type. The body and
/// the headers are what an app sent, and an app can repeat a credential in either.
#[derive(Clone, PartialEq, Eq)]
pub struct Response {
	/// The status: a success, or one the request said it accepts. Anything else is an [`Error`].
	pub status: StatusCode,
	/// The body, no larger than the size cap.
	pub body: Vec<u8>,
	/// The content type the app named, with the credential taken out.
	content_type: Option<String>,
	/// The headers the request asked to keep, by their names in lower case.
	headers: Vec<(&'static str, String)>,
}

impl Response {
	/// The value of the header `name`, when the request asked to keep it with
	/// [`Request::keep_header`] and the app sent one that is text.
	#[must_use]
	pub(crate) fn header(&self, name: &str) -> Option<&str> {
		self.headers
			.iter()
			.find(|(kept, _)| kept.eq_ignore_ascii_case(name))
			.map(|(_, value)| value.as_str())
	}

	/// The body as text. Bytes that are not UTF-8 are replaced.
	#[must_use]
	pub fn text(&self) -> String {
		String::from_utf8_lossy(&self.body).into_owned()
	}
}

impl fmt::Debug for Response {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Response")
			.field("status", &self.status)
			.field("length", &self.body.len())
			.field("content_type", &self.content_type)
			.finish_non_exhaustive()
	}
}

/// What the client remembers about its last requests, for the health snapshot.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Vitals {
	pub reachable: bool,
	pub last_error: Option<LastError>,
	pub last_success: Option<Instant>,
}

#[derive(Debug)]
struct Inner {
	id: TentacleId,
	http: reqwest::Client,
	audit: Arc<Audit>,
	breaker: Breaker,
	settings: Settings,
	vitals: Mutex<Vitals>,
	/// Whether the app at the base URL has proved to be the notification channel its kind names.
	channel: AtomicBool,
}

/// One tentacle's HTTP client: the shared connector plus this tentacle's base URL, credential,
/// breaker and size cap. Cheap to clone, and clones share all of it.
///
/// Another crate can hold a client and read its id and its breaker:
///
/// ```
/// use octarr_tentacles::http::{Client, Request};
/// use octarr_tentacles::{health::TentacleId, Instant};
/// fn id_of(client: &Client, _: Request, _: Instant) -> &TentacleId {
///     client.id()
/// }
/// ```
///
/// It cannot send anything through it. Sending stays inside this crate, behind the tentacles'
/// typed operations:
///
/// ```compile_fail,E0624
/// use octarr_tentacles::http::{Client, Request};
/// use octarr_tentacles::{health::TentacleId, Instant};
/// async fn raw(client: &Client, request: Request, deadline: Instant) {
///     let _ = client.send(request, deadline).await;
/// }
/// ```
#[derive(Debug, Clone)]
pub struct Client {
	inner: Arc<Inner>,
}

impl Client {
	/// Which tentacle this client belongs to.
	#[must_use]
	pub fn id(&self) -> &TentacleId {
		&self.inner.id
	}

	/// The tentacle's breaker.
	#[must_use]
	pub fn breaker(&self) -> &Breaker {
		&self.inner.breaker
	}

	pub(crate) fn vitals(&self) -> Vitals {
		*lock(&self.inner.vitals)
	}

	/// Sends `request` and returns the response once its whole body has arrived.
	pub(crate) async fn send(
		&self,
		request: Request,
		deadline: Instant,
	) -> Result<Response, Error> {
		self.run(request, deadline, Ok).await
	}

	/// Sends `request` and decodes the JSON body into `T`.
	pub(crate) async fn json<T: DeserializeOwned>(
		&self,
		request: Request,
		deadline: Instant,
	) -> Result<T, Error> {
		self.run(request, deadline, |response| decode::json(&response.body))
			.await
	}

	/// Sends `request` and returns the body as text.
	pub(crate) async fn text(&self, request: Request, deadline: Instant) -> Result<String, Error> {
		self.run(request, deadline, |response| Ok(response.text()))
			.await
	}

	/// One request from the breaker's leave to the audit's record. `finish` turns the response
	/// into the caller's value, so a body that does not decode is counted as this request's
	/// outcome. A tentacle whose app reports its errors inside a success status calls this itself,
	/// so that such an error is this request's outcome too.
	pub(crate) async fn run<T>(
		&self,
		request: Request,
		deadline: Instant,
		finish: impl FnOnce(Response) -> Result<T, Error>,
	) -> Result<T, Error> {
		let inner = &*self.inner;
		let mut flight = Flight {
			client: inner,
			class: request.class,
			method: request.method.clone(),
			started: Instant::now(),
			outcome: Outcome::Abandoned,
		};

		// A deadline that has already passed sends nothing, and says nothing about the app
		if deadline <= flight.started {
			flight.outcome = Outcome::Expired;
			return Err(Error::Timeout);
		}

		// Before the breaker: a request that must never be sent says nothing about the app
		if request.class == Class::Notify {
			let refusal = if !notifies(inner.id.kind) {
				Some("only a notification channel sends a notification")
			} else if inner.channel.load(Ordering::Relaxed) {
				None
			} else {
				Some("the app at this address has not proved to be the notification channel")
			};

			if let Some(refusal) = refusal {
				flight.outcome = Outcome::Blocked;
				return Err(Error::Invalid(refusal));
			}
		}

		let admission = match inner.breaker.admit() {
			Ok(admission) => admission,
			Err(retry_at) => {
				flight.outcome = Outcome::Blocked;
				return Err(Error::BreakerOpen { retry_at });
			}
		};

		let result = match timeout_at(deadline, self.exchange(request)).await {
			Ok(result) => result.and_then(finish),
			Err(_) => Err(Error::Timeout),
		}
		.map_err(|error| self.redact(error));

		flight.outcome = Outcome::of(&result);
		admission.record(signal(&result));
		self.remember(&result);

		result
	}

	/// The exchange itself: the request out, the status checked, the body in under the cap.
	async fn exchange(&self, request: Request) -> Result<Response, Error> {
		let settings = &self.inner.settings;
		let url = settings.url(&request.path, &request.query);
		let accepted = request.accepted;
		let kept = request.kept;
		let mut builder = self.inner.http.request(request.method, url);

		if let Some((name, value)) = settings.credential.header()? {
			builder = builder.header(name, value);
		}

		for (name, value) in request.headers {
			const UNUSABLE: Error = Error::Invalid("a header of the request cannot be sent");

			let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| UNUSABLE)?;
			let value = HeaderValue::from_str(&value).map_err(|_| UNUSABLE)?;

			builder = builder.header(name, value);
		}

		if let Some(json) = request.json {
			builder = builder
				.header("content-type", "application/json")
				.body(json);
		} else if !request.files.is_empty() {
			let mut form = multipart::Form::new();

			for (name, value) in request.form {
				form = form.text(name, value);
			}

			for file in request.files {
				form = form.part(
					file.field,
					multipart::Part::bytes(file.bytes).file_name(file.name),
				);
			}

			builder = builder.multipart(form);
		} else if !request.form.is_empty() {
			builder = builder.form(&request.form);
		}

		let mut response = builder.send().await.map_err(Error::from_transport)?;
		let status = response.status();
		let max = settings.max_body;

		// Decided on the headers. A refusal whose body is slow, endless or missing is still a
		// refusal, and the breaker has to hear of it
		if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
			return Err(Error::Auth {
				code: status.as_u16(),
			});
		}
		let too_large = || Error::Decode(format!("the response is larger than {max} bytes"));

		// An app that announces a body over the cap is not read at all
		if !status.is_client_error()
			&& !status.is_server_error()
			&& response
				.content_length()
				.is_some_and(|length| length > max as u64)
		{
			return Err(too_large());
		}

		let content_type = response
			.headers()
			.get(CONTENT_TYPE)
			.and_then(|value| value.to_str().ok())
			.map(|value| settings.credential.scrub(value));
		let headers = kept
			.into_iter()
			.filter_map(|name| {
				let value = response.headers().get(name)?.to_str().ok()?;

				Some((name, value.to_owned()))
			})
			.collect();
		let mut body = Vec::new();

		while let Some(chunk) = response.chunk().await.map_err(Error::from_transport)? {
			if body.len() + chunk.len() > max {
				return Err(too_large());
			}

			body.extend_from_slice(&chunk);
		}

		if status.is_success() || accepted.contains(&status) {
			return Ok(Response {
				status,
				body,
				content_type,
				headers,
			});
		}

		// The credential comes out of the whole body before the body is cut: cut first, and a
		// credential that lies across the cut would leave its start behind
		let text = settings.credential.scrub(&String::from_utf8_lossy(&body));

		Err(Error::Status {
			code: status.as_u16(),
			body: excerpt(&text),
		})
	}

	/// `error` with the credential taken out of any text it holds. Every error of a request goes
	/// through this. A tentacle that makes an error of its own from what an app sent, such as a
	/// second decoding step, passes it through here too.
	pub(crate) fn redact(&self, error: Error) -> Error {
		let credential = &self.inner.settings.credential;

		match error {
			Error::Reset(detail) => Error::Reset(credential.scrub(&detail)),
			Error::Connect(detail) => Error::Connect(credential.scrub(&detail)),
			Error::Decode(detail) => Error::Decode(credential.scrub(&detail)),
			Error::Status { code, body } => Error::Status {
				code,
				body: credential.scrub(&body),
			},
			other => other,
		}
	}

	/// Says whether the app at the base URL has just proved to be the notification channel this
	/// tentacle's kind names, by an answer only that app gives. A notification needs no permit,
	/// so the kind of the tentacle is not enough: the address in its settings could be any app's,
	/// and the request would be a `POST` to that app.
	///
	/// The proof is kept until a notification fails or is dropped on its way: either can mean
	/// that another app answers at the address now, so the next one has to prove it again.
	pub(crate) fn set_channel_proved(&self, proved: bool) {
		self.inner.channel.store(proved, Ordering::Relaxed);
	}

	/// Whether a notification would be sent now: see [`Client::set_channel_proved`].
	pub(crate) fn channel_proved(&self) -> bool {
		self.inner.channel.load(Ordering::Relaxed)
	}

	fn remember<T>(&self, result: &Result<T, Error>) {
		let mut vitals = lock(&self.inner.vitals);
		let now = Instant::now();

		match result {
			Ok(_) => {
				vitals.reachable = true;
				vitals.last_success = Some(now);
			}
			Err(error) => {
				vitals.reachable = error.answered();
				vitals.last_error = Some(LastError {
					at: now,
					class: error.class(),
				});
			}
		}
	}
}

/// Whether `kind` is a notification channel: an app octarr tells things, not one it manages.
/// Only a tentacle of such a kind may send a [`Class::Notify`] request.
const fn notifies(kind: Kind) -> bool {
	matches!(kind, Kind::Ntfy)
}

/// What a request's result tells the breaker.
fn signal<T>(result: &Result<T, Error>) -> Signal {
	match result {
		Err(Error::Auth { .. }) => Signal::Refused,
		// The app is there but cannot serve, or asks octarr to slow down
		Err(Error::Status { code, .. }) if *code >= 500 || *code == 408 || *code == 429 => {
			Signal::Failure
		}
		Err(Error::Timeout | Error::Reset(_) | Error::Connect(_)) => Signal::Failure,
		// Any other answer shows the app is up, even one octarr could not use
		Ok(_) | Err(_) => Signal::Success,
	}
}

/// The start of an error body as one line of text.
fn excerpt(body: &str) -> String {
	body.chars()
		.map(|c| if c.is_control() { ' ' } else { c })
		.take(ERROR_BODY_CHARS)
		.collect::<String>()
		.trim()
		.to_owned()
}

/// One request on its way. It reports to the audit when it is dropped, so a request whose caller
/// stopped waiting is still counted: it may have reached the app.
struct Flight<'a> {
	client: &'a Inner,
	class: Class,
	method: Method,
	started: Instant,
	outcome: Outcome,
}

impl Drop for Flight<'_> {
	fn drop(&mut self) {
		// A notification that left and did not end well may have met another app
		if self.class == Class::Notify && self.outcome != Outcome::Ok && self.outcome.sent() {
			self.client.channel.store(false, Ordering::Relaxed);
		}

		self.client.audit.record(
			&self.client.id,
			self.class,
			&self.method,
			self.outcome,
			self.started.elapsed(),
		);
	}
}
