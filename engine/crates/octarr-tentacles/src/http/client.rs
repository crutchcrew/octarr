//! The connector every tentacle shares and the client each one owns.

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use octarr_core::actions::WriteSpend;
use reqwest::header::{AUTHORIZATION, HeaderName, HeaderValue};
use reqwest::redirect::Policy;
use reqwest::{Method, StatusCode, Url, multipart};
use serde::de::DeserializeOwned;
use tokio::time::timeout_at;

use super::audit::{Audit, Class, Outcome, Traffic};
use super::{Error, Secret, decode, gate, secret};
use crate::Instant;
use crate::breaker::{Breaker, BreakerConfig, Signal};
use crate::health::{Kind, LastError, TentacleId};
use crate::sync::lock;

/// The largest response body a tentacle reads unless its settings say otherwise. A library of a
/// few thousand series is a few megabytes of JSON.
const DEFAULT_MAX_BODY: usize = 32 * 1024 * 1024;

/// How much text an [`Error`] keeps of what an app sent, in characters: the start of an error
/// response's body, of an error the app reports in its own form, or of what a decoder quotes.
const ERROR_TEXT_CHARS: usize = 200;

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
	/// The start of a text an app sent as one line, with the credential taken out. Every text
	/// of an app that an [`Error`] keeps is made by this and by nothing else: an error
	/// response's body, an error the app reports in its own form, and what a decoder quotes.
	///
	/// Only the excerpt is kept, so only the start of the text is read: what the excerpt holds,
	/// and as much after it as a credential that begins inside it can reach. A text of any
	/// size costs the same.
	fn excerpt(&self, text: &[u8]) -> String {
		secret::scrub_start(text, &self.secrets(), ERROR_TEXT_CHARS)
			.chars()
			.map(|c| if breaks_a_line(c) { ' ' } else { c })
			.take(ERROR_TEXT_CHARS)
			.collect::<String>()
			.trim()
			.to_owned()
	}

	/// Every text of this credential that must not show anywhere. For a user and a password
	/// that is the password and the base64 of the pair, which anyone can decode.
	fn secrets(&self) -> Vec<Secret> {
		match self {
			Self::None => Vec::new(),
			Self::Bearer(secret)
			| Self::MediaBrowser(secret)
			| Self::Header { value: secret, .. } => vec![secret.clone()],
			Self::Basic { user, password } => {
				vec![Secret::new(basic_token(user, password)), password.clone()]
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
					percent_encoded(secret.expose())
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
fn percent_encoded(text: &str) -> String {
	text.bytes()
		.map(|byte| {
			if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
				char::from(byte).to_string()
			} else {
				format!("%{byte:02X}")
			}
		})
		.collect()
}

/// Whether `c` would start a new line, or do something else than print, where an error is
/// shown. Unicode's line and paragraph separators are not control characters, and break a line
/// as one does.
const fn breaks_a_line(c: char) -> bool {
	c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')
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
/// Inside this crate a write takes a [`WriteSpend`], which only `WritePermit::take` gives, for
/// the one operation, app instance and target the kernel admitted. The class is fixed when the
/// request is built. A request can't be cloned, and [`Client`] consumes it when it sends it, so
/// one spend is one request on the wire:
///
/// ```compile_fail,E0599
/// fn twice(request: &octarr_tentacles::http::Request) -> octarr_tentacles::http::Request {
///     request.clone()
/// }
/// ```
pub struct Request {
	class: Class,
	/// For a write: the one request its permit allowed, spent by sending it.
	spend: Option<WriteSpend>,
	method: Method,
	path: String,
	query: Vec<(String, String)>,
	headers: Vec<(&'static str, String)>,
	form: Vec<(String, String)>,
	files: Vec<FilePart>,
	json: Option<Vec<u8>>,
	raw: Option<(String, Vec<u8>)>,
	accepted: Vec<StatusCode>,
	kept: Vec<&'static str>,
	/// What comes of it says nothing to the breaker.
	aside: bool,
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

	/// A request that can change something in the app. The spend proves the action kernel
	/// allowed this one request.
	#[must_use]
	pub(crate) fn write(spend: WriteSpend, method: Method, path: impl Into<String>) -> Self {
		let mut request = Self::new(Class::Write, method, path.into());
		request.spend = Some(spend);
		request
	}

	/// A request that hands a notification to a notification channel, such as ntfy.
	///
	/// A notification changes nothing in the media stack, so it takes no permit and the audit
	/// counts it apart from the writes. That makes this the second way around the write block,
	/// and it is closed twice: only the tentacle of a channel calls this, which a test of the
	/// crate's sources holds, and a [`Client`] of any other kind of tentacle refuses to send
	/// what it returns. Neither says whose the address is: the channel's tentacle asks that
	/// before each notification it sends.
	#[must_use]
	pub(crate) fn notify(method: Method, path: impl Into<String>) -> Self {
		Self::new(Class::Notify, method, path.into())
	}

	const fn new(class: Class, method: Method, path: String) -> Self {
		Self {
			class,
			spend: None,
			method,
			path,
			query: Vec::new(),
			headers: Vec::new(),
			form: Vec::new(),
			files: Vec::new(),
			json: None,
			raw: None,
			accepted: Vec::new(),
			kept: Vec::new(),
			aside: false,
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

	/// Keeps what comes of the request out of the breaker and the app's health. For what is nice
	/// to have, such as a picture: a page of broken ones must not cut off the reads that matter.
	#[must_use]
	pub(crate) const fn aside(mut self) -> Self {
		self.aside = true;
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

	/// Sets a body that is sent as it is, under `content_type`, for an app that takes a file as
	/// the whole body. It replaces any form field, and a JSON body replaces it.
	#[must_use]
	pub(crate) fn raw(mut self, content_type: impl Into<String>, body: Vec<u8>) -> Self {
		self.raw = Some((content_type.into(), body));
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
			.field("spent", &self.spend.is_some())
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
			.field("raw", &self.raw.is_some())
			.field("accepted", &self.accepted)
			.field("kept", &self.kept)
			.field("aside", &self.aside)
			.finish()
	}
}

/// A response with a success status, or one the request accepted, read whole.
///
/// Its `Debug` output is the status and the length of the body. The body and every header are
/// what an app sent, and an app can repeat a secret in any of them, one octarr does not know as
/// well as its own credential.
#[derive(Clone, PartialEq, Eq)]
pub struct Response {
	/// The status: a success, or one the request said it accepts. Anything else is an [`Error`].
	pub status: StatusCode,
	/// The body, no larger than the size cap.
	pub body: Vec<u8>,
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

	/// What this tentacle has sent so far, by the connector's audit.
	#[must_use]
	pub fn traffic(&self) -> Traffic {
		self.inner.audit.snapshot().traffic_of(&self.inner.id)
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
		let aside = request.aside;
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
		if request.class == Class::Notify && !notifies(inner.id.kind) {
			flight.outcome = Outcome::Blocked;
			return Err(Error::Invalid(
				"only a notification channel sends a notification",
			));
		}

		// Only `write` makes a write, and it takes a spend; this holds the type's promise even so
		if request.class == Class::Write && request.spend.is_none() {
			flight.outcome = Outcome::Blocked;
			return Err(Error::Invalid("a write without a permit's spend"));
		}

		// A paced caller's request waits its turn; one whose turn would come too late is not
		// sent, and says nothing about the app
		let Some(per_request) = super::pace::admit(&inner.id).await else {
			flight.outcome = Outcome::Expired;
			return Err(Error::Timeout);
		};
		let deadline = per_request.map_or(deadline, |most| deadline.min(Instant::now() + most));

		let admission = match inner.breaker.admit() {
			Ok(admission) => admission,
			Err(retry_at) => {
				flight.outcome = Outcome::Blocked;
				return Err(Error::BreakerOpen { retry_at });
			}
		};

		// Last, so a send the gate takes is one that goes out. A refusal gives the breaker's
		// leave back as the admission drops, and says nothing about the app
		if let Some(gate) = gate::current()
			&& let Err(retry_at) = gate.admit()
		{
			flight.outcome = Outcome::Blocked;
			return Err(Error::Throttled { retry_at });
		}

		let result = match timeout_at(deadline, self.exchange(request)).await {
			Ok(result) => result.and_then(finish),
			Err(_) => Err(Error::Timeout),
		}
		.map_err(|error| self.redact(error));

		flight.outcome = Outcome::of(&result);

		// Dropped unrecorded, the admission gives the breaker's leave back
		if !aside {
			admission.record(signal(&result));
			self.remember(&result);
		}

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
		} else if let Some((content_type, body)) = request.raw {
			builder = builder.header("content-type", content_type).body(body);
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
				headers,
			});
		}

		Err(Error::Status {
			code: status.as_u16(),
			body: settings.credential.excerpt(&body),
		})
	}

	/// `error` with any text it holds cut to its start, and the credential taken out of that.
	/// Every error of a request goes through this. A tentacle that makes an error of its own
	/// from what an app sent, such as a second decoding step, passes it through here too.
	///
	/// The text can be the app's and of any length: a daemon's own error message, or a value a
	/// decoder quotes. So it is read as an error response's body is, by the same helper, and no
	/// further than that reads.
	pub(crate) fn redact(&self, error: Error) -> Error {
		let excerpt = |text: String| self.inner.settings.credential.excerpt(text.as_bytes());

		match error {
			Error::Reset(detail) => Error::Reset(excerpt(detail)),
			Error::Connect(detail) => Error::Connect(excerpt(detail)),
			Error::Decode(detail) => Error::Decode(excerpt(detail)),
			Error::Status { code, body } => Error::Status {
				code,
				body: excerpt(body),
			},
			other => other,
		}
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
		self.client.audit.record(
			&self.client.id,
			self.class,
			&self.method,
			self.outcome,
			self.started.elapsed(),
		);
	}
}
