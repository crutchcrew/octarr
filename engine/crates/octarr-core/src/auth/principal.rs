//! Who a request under `/api/v1/` acts for: a signed-in browser or an API token, and what it may
//! do there.
//!
//! ```no_run
//! use axum::Router;
//! use axum::routing::{get, post};
//! use octarr_core::auth::{Principal, RequireScope, scope};
//!
//! /// Anyone who may read: a session, or a token with `read`.
//! async fn list(principal: Principal) -> String {
//!     principal.ledger_id()
//! }
//!
//! /// A token without `act:a2` gets 403, and so does a viewer's session.
//! async fn apply(RequireScope(principal, ..): RequireScope<scope::ActA2>) -> String {
//!     principal.ledger_id()
//! }
//!
//! let routes: Router = Router::new()
//!     .route("/api/v1/things", get(list))
//!     .route("/api/v1/things/apply", post(apply));
//! ```
//!
//! A token never gets a [`Session`], so a route that takes one (or [`super::Admin`]) refuses every
//! token: tokens can't manage tokens, accounts or sessions.

use std::convert::Infallible;
use std::future::{Future, ready};
use std::marker::PhantomData;

use axum::body::Body;
use axum::extract::{FromRequestParts, OptionalFromRequestParts};
use http::request::Parts;
use http::{Response, StatusCode};
use serde_json::json;

use super::gate::{SIGNED_OUT, json_response};
use super::sessions::Session;
use super::tokens::{Scope, TokenGrant};
use super::users::Role;

/// Who a request acts for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Principal {
	Session(Session),
	Token(TokenGrant),
}

impl Principal {
	/// The principal a request that passed the gate carries, if any.
	#[must_use]
	pub fn of(parts: &http::Extensions) -> Option<Self> {
		parts
			.get::<Session>()
			.cloned()
			.map(Self::Session)
			.or_else(|| parts.get::<TokenGrant>().cloned().map(Self::Token))
	}

	/// Who to write in a ledger: `user:<id>` for a session, `token:<id>` for a token.
	#[must_use]
	pub fn ledger_id(&self) -> String {
		match self {
			Self::Session(session) => format!("user:{}", session.user.id),
			Self::Token(grant) => format!("token:{}", grant.id),
		}
	}

	/// What limits per principal count by: the session's id or the token's. Neither opens
	/// anything.
	#[must_use]
	pub fn key(&self) -> &str {
		match self {
			Self::Session(session) => &session.id,
			Self::Token(grant) => &grant.id,
		}
	}

	/// Whether it may do what `scope` covers. An admin's session may do everything, a viewer's
	/// may read; a token may do what its scopes say.
	#[must_use]
	pub fn allows(&self, scope: Scope) -> bool {
		match self {
			Self::Session(session) => session.user.role.allows(Role::Admin) || scope == Scope::Read,
			Self::Token(grant) => grant.scopes.contains(scope),
		}
	}
}

/// A refusal under `/api/v1/`: the status, a `code` a script can branch on, and words for a person.
pub(crate) fn api_error(status: StatusCode, code: &str, message: &str) -> Response<Body> {
	json_response(status, &json!({ "code": code, "message": message }))
}

/// 404 for a path under `/api/v1/` that no route takes.
#[must_use]
pub fn api_not_found() -> Response<Body> {
	api_error(StatusCode::NOT_FOUND, "not_found", "There's nothing here.")
}

/// 403 for a principal without `scope`, naming it.
pub(crate) fn missing_scope(scope: Scope) -> Response<Body> {
	json_response(
		StatusCode::FORBIDDEN,
		&json!({
			"code": "missing_scope",
			"message": format!("This needs the {scope} scope."),
			"scope": scope.as_str(),
		}),
	)
}

impl<S: Send + Sync> FromRequestParts<S> for Principal {
	type Rejection = Response<Body>;

	fn from_request_parts(
		parts: &mut Parts,
		_: &S,
	) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
		ready(
			Self::of(&parts.extensions)
				.ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "signed_out", SIGNED_OUT)),
		)
	}
}

impl<S: Send + Sync> OptionalFromRequestParts<S> for Principal {
	type Rejection = Infallible;

	fn from_request_parts(
		parts: &mut Parts,
		_: &S,
	) -> impl Future<Output = Result<Option<Self>, Self::Rejection>> + Send {
		ready(Ok(Self::of(&parts.extensions)))
	}
}

/// A scope a route can ask for by type, with [`RequireScope`].
pub trait ScopeName: Send + Sync {
	const SCOPE: Scope;
}

/// The scopes as types, for [`RequireScope`].
pub mod scope {
	use super::{Scope, ScopeName};

	/// `read`.
	#[derive(Debug)]
	pub struct Read;

	/// `act:a1`.
	#[derive(Debug)]
	pub struct ActA1;

	/// `act:a2`.
	#[derive(Debug)]
	pub struct ActA2;

	/// `approve`.
	#[derive(Debug)]
	pub struct Approve;

	impl ScopeName for Read {
		const SCOPE: Scope = Scope::Read;
	}

	impl ScopeName for ActA1 {
		const SCOPE: Scope = Scope::ActA1;
	}

	impl ScopeName for ActA2 {
		const SCOPE: Scope = Scope::ActA2;
	}

	impl ScopeName for Approve {
		const SCOPE: Scope = Scope::Approve;
	}
}

/// The principal of a request that may do what `S` covers. A route that takes it answers 401
/// without a principal and 403, naming the scope, to one that lacks it.
#[derive(Debug)]
pub struct RequireScope<S: ScopeName>(pub Principal, pub PhantomData<S>);

impl<S: ScopeName> RequireScope<S> {
	#[must_use]
	pub fn into_inner(self) -> Principal {
		self.0
	}
}

impl<S: ScopeName, State: Send + Sync> FromRequestParts<State> for RequireScope<S> {
	type Rejection = Response<Body>;

	fn from_request_parts(
		parts: &mut Parts,
		_: &State,
	) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
		ready(match Principal::of(&parts.extensions) {
			Some(principal) if principal.allows(S::SCOPE) => Ok(Self(principal, PhantomData)),
			Some(_) => Err(missing_scope(S::SCOPE)),
			None => Err(api_error(
				StatusCode::UNAUTHORIZED,
				"signed_out",
				SIGNED_OUT,
			)),
		})
	}
}
