//! The gate's way for a request that brings an API token: `Authorization: Bearer oct_…` under
//! `/api/v1/`, and nowhere else.
//!
//! Such a request is judged by the token alone. A cookie beside it is ignored, so a bad token is
//! 401 even next to a good session, and the origin rule is skipped: a browser can't send another
//! site's request with this header without asking first, and octarr allows no such asking. How
//! the path is written and the body's size were checked before, as for every request.
//!
//! The floor every request meets, before any route: `GET` and `HEAD` need `read`, any other
//! method `act:a1`. A route asks for more with [`super::RequireScope`]. A path under `/api/v1/`
//! that no route of the engine takes answers 404: the web process knows nothing of tokens.

use axum::body::Body;
use axum::extract::Request;
use axum::middleware::Next;
use http::header::{self, HeaderMap, HeaderValue};
use http::{Method, Response, StatusCode};

use super::gate::failed;
use super::principal::{api_error, missing_scope};
use super::tokens::{Checked, Scope};
use super::{Auth, AuthError};
use crate::metrics::{Counter, RegisterError, Registry};
use crate::net::Peer;

/// Where tokens work.
pub const API_V1: &str = "/api/v1";

/// What the failed attempts of one address are counted under, beside the password and passkey
/// limiters, so a script that lost its token can't use up anyone's sign-in attempts.
const ATTEMPTS_KEY: &str = "\u{0}api-token";

/// Whether a path is under `/api/v1/`.
#[must_use]
pub fn is_api_v1(path: &str) -> bool {
	path == API_V1
		|| path
			.strip_prefix(API_V1)
			.is_some_and(|rest| rest.starts_with('/'))
}

/// `octarr_api_token_requests_total`.
#[derive(Debug, Clone)]
pub struct TokenMetrics {
	requests: Counter<1>,
}

impl TokenMetrics {
	/// Registers the series: requests that brought a token, by `result` (`ok`, `unknown`,
	/// `revoked`, `expired`, `scope`).
	pub fn register(registry: &Registry) -> Result<Self, RegisterError> {
		Ok(Self {
			requests: registry.counter(
				"octarr_api_token_requests_total",
				"Requests that brought an API token, by how the gate judged them.",
				["result"],
			)?,
		})
	}

	fn count(&self, result: &str) {
		self.requests.inc([result]);
	}
}

/// The token of an `Authorization: Bearer` header, when there is exactly one such header.
fn bearer_token(headers: &HeaderMap) -> Option<&str> {
	let mut values = headers.get_all(header::AUTHORIZATION).iter();
	let (Some(value), None) = (values.next(), values.next()) else {
		return None;
	};
	let (scheme, token) = value.to_str().ok()?.split_once(' ')?;

	scheme.eq_ignore_ascii_case("bearer").then_some(token)
}

/// 401 for a token that opens nothing, with the challenge a client expects.
fn unauthorized(code: &str, message: &str) -> Response<Body> {
	let mut response = api_error(StatusCode::UNAUTHORIZED, code, message);
	response.headers_mut().insert(
		header::WWW_AUTHENTICATE,
		HeaderValue::from_static("Bearer error=\"invalid_token\""),
	);
	response
}

/// The gate for a request under `/api/v1/` that has an `Authorization` header.
pub(super) async fn bearer(
	auth: &Auth,
	peer: Peer,
	mut request: Request,
	next: Next,
) -> Response<Body> {
	let client = auth.client_of(peer, request.headers());
	let now = auth.now();
	let attempts = &auth.inner.token_attempts;
	let wait = attempts.retry_after(ATTEMPTS_KEY, &client.address, now);

	if wait > 0 {
		let mut response = api_error(
			StatusCode::TOO_MANY_REQUESTS,
			"too_many_attempts",
			"Too many requests with a token that opens nothing. Try again later.",
		);

		if let Ok(seconds) = HeaderValue::try_from(((wait + 999) / 1000).to_string()) {
			response.headers_mut().insert(header::RETRY_AFTER, seconds);
		}

		return response;
	}

	let checked = match bearer_token(request.headers()) {
		Some(token) => auth.check_token(token).await,
		None => Ok::<_, AuthError>(Checked::Unknown),
	};
	let metrics = &auth.options().token_metrics;

	let grant = match checked {
		Ok(Checked::Granted(grant)) => grant,
		Ok(refused) => {
			metrics.count(refused.result());
			attempts.failed(ATTEMPTS_KEY, &client.address, now);

			return match refused {
				Checked::Revoked => unauthorized("token_revoked", "This token was revoked."),
				Checked::Expired => unauthorized("token_expired", "This token has expired."),
				_ => unauthorized("invalid_token", "That isn't a token octarr knows."),
			};
		}
		Err(error) => return failed(&error),
	};

	let needed = if matches!(*request.method(), Method::GET | Method::HEAD) {
		Scope::Read
	} else {
		Scope::ActA1
	};

	if !grant.scopes.contains(needed) {
		metrics.count("scope");
		return missing_scope(needed);
	}

	metrics.count("ok");
	request.extensions_mut().insert(client);
	request.extensions_mut().insert(grant);

	next.run(request).await
}
