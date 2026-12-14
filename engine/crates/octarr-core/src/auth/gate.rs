//! The gate: what every request passes before a route of the engine, of a service or the web
//! process sees it. In order: how the path is written, the size of the body, where a write came
//! from, who is asking, and whether they may open what they asked for.
//!
//! # The rules
//!
//! - A path the web process would read differently from the gate is refused (400): the rules
//!   below go by the path, so it has one spelling ([`super::canonical`]).
//! - A body that says it is larger than the engine forwards is refused (413).
//! - `/internal/…` exists only for a request that carries the per-boot secret: anything else gets
//!   404. With the secret, what the web process passes along is believed (the client's address,
//!   its user agent, the scheme, its cookies), because the engine is who told it.
//! - A request that changes something and did not come from octarr's own pages is refused (403).
//! - The built assets (`/_astro/…`) are open to anyone, as they were when the web process served
//!   them itself. So are a development server's modules, when the web process is one, and of the
//!   files it serves by their place on the disk only those of a source directory.
//! - While no account exists, every page leads to `/setup`. Once one does, `/setup` leads away.
//! - A signed-out visitor is sent to the sign-in page, which returns them to where they were
//!   headed. A signed-in one has no business on the sign-in page.
//! - Under `/api/` a signed-out request gets 401 as JSON, never a redirect: a script would take
//!   the sign-in page for the answer.
//!
//! Every response that passed the gate is marked `Cache-Control: private, no-store`: a page drawn
//! for one person, or one that carries a setup or sign-in form, must never be reused by a cache in
//! between.

use std::convert::Infallible;
use std::future::{Future, ready};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Component, Path};

use axum::body::Body;
use axum::extract::{FromRequestParts, OptionalFromRequestParts, Request, State};
use axum::middleware::Next;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http::header::{self, HeaderMap, HeaderValue};
use http::request::Parts;
use http::{Method, Response, StatusCode};
use serde_json::json;
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;

use super::canonical::{is_canonical, page_of};
use super::cookies::{self, SESSION_COOKIE};
use super::next_path::{safe_next_path, sign_in_path};
use super::origin::{host_of, is_same_origin};
use super::sessions::Session;
use super::users::{Role, User};
use super::{Auth, AuthError, Failure};
use crate::log;
use crate::net::{Peer, forwarded_proto};
use crate::proxy::{self, ENGINE_HEADER, MAX_BODY_BYTES};
use crate::server::RouteClass;

/// The header that tells the web process who is signed in: the user's id, username and role as
/// compact JSON, in base64url so any username fits a header. Only the engine sets it, on requests
/// that also carry its secret.
pub const USER_HEADER: &str = "x-octarr-user";

/// What a signed-out visitor may ask for: the two pages, and the two endpoints the sign-in page's
/// passkey button calls.
const PUBLIC: [&str; 4] = [
	"/login",
	"/setup",
	"/api/passkeys/authentication/options",
	"/api/passkeys/authentication/verify",
];

/// Where the web process keeps what it built: scripts, styles and fonts with hashed names.
const ASSETS: &str = "/_astro/";

/// What a development server serves besides: its modules, by a name of its own or by their place
/// under the directory it runs in.
const DEV_ASSETS: [&str; 5] = [
	"/@vite/",
	"/@id/",
	"/@vite-plugin-",
	"/src/",
	"/node_modules/",
];

/// Where a development server serves any file it may read, by its absolute path: the modules of
/// the workspace's other packages, and everything else the workspace holds, the database with it.
const DEV_FILES: &str = "/@fs/";

/// The directories whose files are modules: a package's source, and what it depends on.
const SOURCE_DIRECTORIES: [&str; 2] = ["src", "node_modules"];

/// What the name of a database ends in, and what the files SQLite keeps beside it (`-wal`,
/// `-shm`) and the copies the backup job writes carry inside theirs.
const DATABASE_SUFFIX: &str = ".db";

pub(crate) const SIGNED_OUT: &str = "You are signed out. Sign in and try again.";

/// Who a request is from, as the engine settled it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Client {
	/// The one client address ([`TrustedProxies::client_address_of`]).
	///
	/// [`TrustedProxies::client_address_of`]: crate::net::TrustedProxies::client_address_of
	pub address: String,
	/// `https` or `http`: how the browser reached octarr ([`forwarded_proto`]).
	pub proto: &'static str,
	/// Whether cookies are marked `Secure`: the public origin's scheme when one is configured,
	/// otherwise [`proto`](Self::proto).
	pub secure: bool,
	pub user_agent: Option<String>,
}

/// The session of a request that passed the gate. A route that takes it answers 401 to a request
/// without one, which the gate lets through only on the few public paths.
impl<S: Send + Sync> FromRequestParts<S> for Session {
	type Rejection = Response<Body>;

	fn from_request_parts(
		parts: &mut Parts,
		_: &S,
	) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
		ready(
			parts
				.extensions
				.get::<Self>()
				.cloned()
				.ok_or_else(|| refused(&Failure::new(401, SIGNED_OUT))),
		)
	}
}

/// The session of a request, for a route that also answers a request without one.
impl<S: Send + Sync> OptionalFromRequestParts<S> for Session {
	type Rejection = Infallible;

	fn from_request_parts(
		parts: &mut Parts,
		_: &S,
	) -> impl Future<Output = Result<Option<Self>, Self::Rejection>> + Send {
		ready(Ok(parts.extensions.get::<Self>().cloned()))
	}
}

/// The session of a request from an admin. A route that takes it answers 403 to anyone else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Admin(pub Session);

impl<S: Send + Sync> FromRequestParts<S> for Admin {
	type Rejection = Response<Body>;

	async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
		let session = <Session as FromRequestParts<S>>::from_request_parts(parts, state).await?;

		if session.user.role.allows(Role::Admin) {
			Ok(Self(session))
		} else {
			Err(refused(&Failure::new(403, "Only an admin can do that.")))
		}
	}
}

impl<S: Send + Sync> FromRequestParts<S> for Client {
	type Rejection = Response<Body>;

	fn from_request_parts(
		parts: &mut Parts,
		_: &S,
	) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
		// Only a route mounted outside the gate gets here, which is a mistake in the wiring
		ready(parts.extensions.get::<Self>().cloned().ok_or_else(|| {
			proxy::text(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error\n")
		}))
	}
}

/// What the web process is told about the signed-in user: [`USER_HEADER`]'s value.
#[must_use]
pub fn user_header(user: &User) -> String {
	URL_SAFE_NO_PAD.encode(
		json!({ "id": user.id.to_string(), "username": user.username, "role": user.role.as_str() })
			.to_string(),
	)
}

/// A small JSON answer, never cached.
pub(crate) fn json_response(status: StatusCode, body: &serde_json::Value) -> Response<Body> {
	let mut response = Response::new(Body::from(body.to_string()));
	*response.status_mut() = status;
	let headers = response.headers_mut();
	headers.insert(
		header::CONTENT_TYPE,
		HeaderValue::from_static("application/json; charset=utf-8"),
	);
	headers.insert(
		header::CACHE_CONTROL,
		HeaderValue::from_static("private, no-store"),
	);
	response
}

/// Tells a script its request was turned down: the status, and a message it can show as it is.
pub(crate) fn refused(failure: &Failure) -> Response<Body> {
	json_response(
		StatusCode::from_u16(failure.status).unwrap_or(StatusCode::BAD_REQUEST),
		&json!({ "message": failure.message }),
	)
}

/// 303 to a path of this site.
pub(crate) fn see_other(location: &str) -> Response<Body> {
	let mut response = Response::new(Body::empty());
	*response.status_mut() = StatusCode::SEE_OTHER;

	// Every location is a path the engine wrote or `safe_next_path` let through, without control
	// characters; one that is no header value all the same leads home
	response.headers_mut().insert(
		header::LOCATION,
		HeaderValue::from_str(location).unwrap_or_else(|_| HeaderValue::from_static("/")),
	);
	response
}

/// 500, with the reason in the log and not in the answer.
pub(crate) fn failed(error: &AuthError) -> Response<Body> {
	log::error(format_args!("auth failed: {error}"));

	proxy::text(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error\n")
}

/// Adds a `Set-Cookie` line. The values written here are always header-safe.
pub(crate) fn set_cookie(response: &mut Response<Body>, cookie: &str) {
	if let Ok(value) = HeaderValue::from_str(cookie) {
		response.headers_mut().append(header::SET_COOKIE, value);
	}
}

fn private(mut response: Response<Body>) -> Response<Body> {
	response.headers_mut().insert(
		header::CACHE_CONTROL,
		HeaderValue::from_static("private, no-store"),
	);
	response
}

fn sets_session_cookie(response: &Response<Body>) -> bool {
	response
		.headers()
		.get_all(header::SET_COOKIE)
		.iter()
		.any(|value| {
			value
				.as_bytes()
				.strip_prefix(SESSION_COOKIE.as_bytes())
				.is_some_and(|rest| rest.starts_with(b"="))
		})
}

fn is_internal(path: &str) -> bool {
	path == "/internal" || path.starts_with("/internal/")
}

fn text(headers: &HeaderMap, name: &str) -> Option<String> {
	headers
		.get(name)
		.and_then(|value| value.to_str().ok())
		.map(str::to_owned)
}

fn query_value(query: Option<&str>, name: &str) -> Option<String> {
	url::form_urlencoded::parse(query?.as_bytes())
		.find(|(key, _)| key == name)
		.map(|(_, value)| value.into_owned())
}

impl Auth {
	/// Whether the request carries the per-boot secret. Compared on digests, which have one length
	/// whatever was sent, so how long the comparison takes says nothing about the secret, not even
	/// its length.
	fn carries_secret(&self, headers: &HeaderMap) -> bool {
		// Sent twice, it is not the engine's own request coming back
		let mut sent = headers.get_all(ENGINE_HEADER).iter();

		let (Some(sent), None) = (sent.next(), sent.next()) else {
			return false;
		};

		let expected = Sha256::digest(self.options().secret.expose().as_bytes());
		let sent = Sha256::digest(sent.as_bytes());

		bool::from(expected.as_slice().ct_eq(sent.as_slice()))
	}

	/// Who a request from outside is from.
	fn client_of(&self, peer: Peer, headers: &HeaderMap) -> Client {
		let options = self.options();
		let origin_is_https = self.origin_is_https();
		let proto = forwarded_proto(
			&options.trust_proxy,
			peer,
			headers,
			origin_is_https.unwrap_or(false),
		);

		Client {
			address: options.trust_proxy.client_address_of(peer, headers),
			proto,
			// A configured origin settles it; a proxy's word counts only without one
			secure: origin_is_https.unwrap_or(proto == "https"),
			user_agent: text(headers, "user-agent"),
		}
	}

	/// Who the web process says its own request is for. Believed because the request carries the
	/// secret: these are the values the engine handed it.
	fn forwarded_client(&self, peer: Peer, headers: &HeaderMap) -> Client {
		let https = headers
			.get("x-forwarded-proto")
			.is_some_and(|proto| proto.as_bytes() == b"https");

		Client {
			address: text(headers, "x-forwarded-for").unwrap_or_else(|| peer.to_string()),
			proto: if https { "https" } else { "http" },
			// The same rule as for a request from outside: a cookie set by a page's form and one
			// set by a passkey or a renewal must not differ
			secure: self.origin_is_https().unwrap_or(https),
			user_agent: text(headers, "user-agent"),
		}
	}

	/// The scheme of the configured origin, which settles whether a cookie is `Secure`. Without
	/// one it is the scheme the request came over.
	fn origin_is_https(&self) -> Option<bool> {
		self.options()
			.public_origin
			.as_ref()
			.map(crate::config::PublicOrigin::is_https)
	}

	fn is_asset(&self, method: &Method, path: &str) -> bool {
		matches!(*method, Method::GET | Method::HEAD)
			&& (path.starts_with(ASSETS)
				|| self
					.options()
					.web_dev
					.as_deref()
					.is_some_and(|web_dir| is_dev_module(web_dir, path)))
	}

	/// The session of the request's cookie, if it opens one.
	async fn session_of(&self, headers: &HeaderMap) -> Result<Option<super::Found>, AuthError> {
		match cookies::read(headers, SESSION_COOKIE) {
			Some(token) => self.session(token).await,
			None => Ok(None),
		}
	}
}

/// Whether a development server answers `path` with a module, which a signed-out visitor's
/// sign-in page needs, and not with some other file of the machine.
///
/// The server reads a file for more names than its place on the disk: a module's name is tried
/// as a path under the directory it runs in, and a package of the workspace is linked into
/// `node_modules`. The database and its backups are in that directory by default, so nothing
/// named like one passes, under any prefix. Under [`DEV_FILES`] the path is a file's place on the
/// disk, and the server hands out whatever its workspace holds. So such a file passes only from a
/// source directory, counted from where it leaves the web directory's own path: a checkout under
/// `~/src` doesn't make everything in it source.
fn is_dev_module(web_dir: &Path, path: &str) -> bool {
	if is_database_file(path) {
		return false;
	}

	let Some(file) = path.strip_prefix(DEV_FILES) else {
		return DEV_ASSETS.iter().any(|prefix| path.starts_with(prefix));
	};

	let mut own = web_dir
		.components()
		.filter_map(|component| match component {
			Component::Normal(name) => name.to_str(),
			_ => None,
		})
		.peekable();
	let mut segments = file.split('/').peekable();

	while let (Some(ours), Some(theirs)) = (own.peek(), segments.peek()) {
		if ours != theirs {
			break;
		}

		own.next();
		segments.next();
	}

	let mut in_source = false;

	// The last segment is the file itself: a file named `src` is in no source directory
	while let Some(segment) = segments.next() {
		if segments.peek().is_some() && SOURCE_DIRECTORIES.contains(&segment) {
			in_source = true;
		}
	}

	in_source
}

/// Whether `path` names a database, a file SQLite keeps beside one, or a copy of one: the suffix
/// at the end of the file's name or before anything that isn't a letter or a digit, in any case
/// (a disk may not tell `.DB` from `.db`). `client.dbus.js` is a module still.
fn is_database_file(path: &str) -> bool {
	let name = page_of(path).rsplit('/').next().unwrap_or_default();
	let name = name.to_ascii_lowercase();

	name.match_indices(DATABASE_SUFFIX).any(|(at, suffix)| {
		name.get(at + suffix.len()..)
			.and_then(|rest| rest.chars().next())
			.is_none_or(|next| !next.is_ascii_alphanumeric())
	})
}

/// The other end of the connection. A request that got here without one (only a test can make
/// that) is treated as a stranger's.
fn peer(request: &Request) -> Peer {
	request
		.extensions()
		.get::<Peer>()
		.copied()
		.unwrap_or_else(|| Peer::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED)))
}

fn declared_length(headers: &HeaderMap) -> Option<u64> {
	headers
		.get(header::CONTENT_LENGTH)?
		.to_str()
		.ok()?
		.trim()
		.parse()
		.ok()
}

/// The gate itself, for `axum::middleware::from_fn_with_state` over the routes behind it.
pub async fn gate(State(auth): State<Auth>, mut request: Request, next: Next) -> Response<Body> {
	// 1. How the path is written. Every rule below goes by it, and the web process routes by what
	// it makes of it: a path the two would read differently gets no further
	if !is_canonical(request.uri().path()) {
		return private(RouteClass::WEB.on(proxy::text(StatusCode::BAD_REQUEST, "Bad request\n")));
	}

	// 2. The body's size, when it says it
	if declared_length(request.headers()).is_some_and(|length| length > MAX_BODY_BYTES) {
		return private(RouteClass::WEB.on(proxy::refuse_too_large(request).await));
	}

	let peer = peer(&request);
	let path = request.uri().path().to_owned();

	if is_internal(&path) {
		return private(RouteClass::AUTH.on(internal(&auth, peer, request, next).await));
	}

	// 3. Where a write came from, before any session work: a cross-site post never gets to act as
	// the signed-in user
	let host = host_of(request.headers(), request.uri());

	if !is_same_origin(
		request.method(),
		request.headers(),
		host,
		auth.public_origin(),
	) {
		return private(RouteClass::WEB.on(proxy::text(
			StatusCode::FORBIDDEN,
			"Cross-site request refused\n",
		)));
	}

	let client = auth.client_of(peer, request.headers());

	if auth.is_asset(request.method(), &path) {
		request.extensions_mut().insert(client);

		// Hashed names and no visitor's data: the web process says how long these may be kept
		return next.run(request).await;
	}

	// 4. Who is asking
	let found = match auth.session_of(request.headers()).await {
		Ok(found) => found,
		Err(error) => return private(RouteClass::WEB.on(failed(&error))),
	};
	let has_account = match auth.has_account().await {
		Ok(has_account) => has_account,
		Err(error) => return private(RouteClass::WEB.on(failed(&error))),
	};

	// 5. Whether they may open it. A page is the same page with a slash after it
	let page = page_of(&path);
	let signed_in = found.is_some();
	let api = path.starts_with("/api/");
	// To a page, or, for an endpoint a script calls, with a status the script can read
	let turned_away = |to: &str| {
		if api {
			refused(&Failure::new(401, SIGNED_OUT))
		} else {
			see_other(to)
		}
	};

	let answer = if !has_account {
		(page != "/setup").then(|| turned_away("/setup"))
	} else if page == "/setup" {
		Some(see_other(if signed_in { "/" } else { "/login" }))
	} else if !signed_in && !PUBLIC.contains(&page) {
		let asked = request
			.uri()
			.path_and_query()
			.map_or(path.as_str(), http::uri::PathAndQuery::as_str);

		Some(turned_away(&sign_in_path(asked)))
	} else if signed_in && page == "/login" {
		let next = query_value(request.uri().query(), "next");

		Some(see_other(&safe_next_path(next.as_deref())))
	} else {
		None
	};

	let extended = found.as_ref().is_some_and(|found| found.extended);
	let token = extended
		.then(|| cookies::read(request.headers(), SESSION_COOKIE).map(str::to_owned))
		.flatten();
	let secure = client.secure;

	let mut response = if let Some(answer) = answer {
		RouteClass::WEB.on(answer)
	} else {
		request.extensions_mut().insert(client);

		if let Some(found) = found {
			request.extensions_mut().insert(found.session);
		}

		next.run(request).await
	};

	// Extending a session also pushes the cookie's expiry out, unless the answer ends or replaces
	// the session itself
	if let Some(token) = token
		&& !sets_session_cookie(&response)
	{
		set_cookie(&mut response, &cookies::session(&token, secure));
	}

	private(response)
}

/// A request to `/internal/…`: the web process asking on behalf of a visitor.
async fn internal(auth: &Auth, peer: Peer, mut request: Request, next: Next) -> Response<Body> {
	if !auth.carries_secret(request.headers()) {
		// Not refused, absent: without the secret there is nothing here to find
		return proxy::text(StatusCode::NOT_FOUND, "Not found\n");
	}

	let client = auth.forwarded_client(peer, request.headers());
	let found = match auth.session_of(request.headers()).await {
		Ok(found) => found,
		Err(error) => return failed(&error),
	};

	request.extensions_mut().insert(client);

	if let Some(found) = found {
		request.extensions_mut().insert(found.session);
	}

	next.run(request).await
}

#[cfg(test)]
mod tests;
