//! The routes the engine answers for sign-in itself.
//!
//! # For browsers: `/api/passkeys/…`
//!
//! The pages' scripts call these directly, as JSON: the four steps of the two passkey ceremonies,
//! and the form post that removes a passkey. A refusal is a status and `{"message": "…"}`.
//!
//! # For the web process: `/internal/auth/…`
//!
//! The pages post their forms to themselves and pass what was typed on to these, as JSON, with the
//! per-boot secret and the visitor's cookies. Each answers 200 with a typed result:
//! `{"ok": true, …, "setCookie": […]}` when it is done, with the `Set-Cookie` lines for the page
//! to relay and, where the visitor goes next, a `location`; or `{"ok": false, "status": …,
//! "message": "…"}` with the status and the words the page shows. The typed client is
//! `packages/app/src/server/engine.ts`. The API tokens page's routes are in `token_routes.rs`.

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::routing::post;
use bytes::Bytes;
use http::header::HeaderMap;
use http::{Response, StatusCode, Uri};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::cookies::{self, CHALLENGE_COOKIE};
use super::gate::{SIGNED_OUT, failed, json_response, refused, see_other, set_cookie};
use super::next_path::safe_next_path;
use super::origin::host_of;
use super::webauthn::{AuthenticationBody, RegistrationBody, RelyingParty, relying_party};
use super::{Auth, Client, Failure, Outcome, Role, Session};
use crate::proxy::{self, MAX_BODY_BYTES};
use crate::server::RouteClass;

const MALFORMED: &str = "That request isn't one octarr understands.";

fn no_host() -> Failure {
	Failure::new(400, "Passkeys need a request that names the site's host.")
}

/// The routes, for mounting behind the gate.
pub fn routes(auth: Auth) -> Router {
	Router::new()
		.route(
			"/api/passkeys/registration/options",
			post(registration_options),
		)
		.route(
			"/api/passkeys/registration/verify",
			post(registration_verify),
		)
		.route(
			"/api/passkeys/authentication/options",
			post(authentication_options),
		)
		.route(
			"/api/passkeys/authentication/verify",
			post(authentication_verify),
		)
		.route("/api/passkeys/remove", post(remove_passkey))
		.route("/internal/auth/sign-in", post(sign_in))
		.route("/internal/auth/set-up", post(set_up))
		.route("/internal/auth/change-password", post(change_password))
		.route("/internal/auth/sign-out", post(sign_out))
		.route("/internal/auth/passkeys", post(list_passkeys))
		.merge(super::token_routes::routes())
		.layer(axum::middleware::map_response(classify))
		.with_state(auth)
}

async fn classify(response: Response<Body>) -> Response<Body> {
	RouteClass::AUTH.on(response)
}

/// The whole body, which the gate and this limit keep small.
async fn read(request: Request) -> Result<Bytes, Response<Body>> {
	let limit = usize::try_from(MAX_BODY_BYTES).unwrap_or(usize::MAX);

	axum::body::to_bytes(request.into_body(), limit)
		.await
		.map_err(|_| proxy::too_large())
}

fn site(auth: &Auth, client: &Client, headers: &HeaderMap, uri: &Uri) -> Option<RelyingParty> {
	relying_party(auth.public_origin(), host_of(headers, uri), client.proto)
}

fn malformed() -> Response<Body> {
	refused(&Failure::new(400, MALFORMED))
}

/// `POST /api/passkeys/registration/options`: what the browser needs to make a passkey.
async fn registration_options(
	State(auth): State<Auth>,
	client: Client,
	session: Session,
	request: Request,
) -> Response<Body> {
	let Some(rp) = site(&auth, &client, request.headers(), request.uri()) else {
		return refused(&no_host());
	};

	match auth.passkey_registration_options(&rp, &session).await {
		Ok(Ok(ceremony)) => {
			let mut response = json_response(StatusCode::OK, &ceremony.options);
			set_cookie(
				&mut response,
				&cookies::challenge(&ceremony.challenge_id, client.secure),
			);
			response
		}
		Ok(Err(failure)) => refused(&failure),
		Err(error) => failed(&error),
	}
}

/// `POST /api/passkeys/registration/verify`: adds the passkey the browser made.
async fn registration_verify(
	State(auth): State<Auth>,
	client: Client,
	session: Session,
	request: Request,
) -> Response<Body> {
	let rp = site(&auth, &client, request.headers(), request.uri());
	let challenge_id = cookies::read(request.headers(), CHALLENGE_COOKIE).map(str::to_owned);

	let body = match read(request).await {
		Ok(body) => body,
		Err(response) => return response,
	};

	let Some(body) = RegistrationBody::parse(&body) else {
		return malformed();
	};

	let Some(rp) = rp else {
		return refused(&no_host());
	};

	let mut response = match auth
		.register_passkey(&rp, &session, challenge_id.as_deref(), &body)
		.await
	{
		Ok(Ok(())) => json_response(StatusCode::OK, &json!({})),
		Ok(Err(failure)) => refused(&failure),
		Err(error) => failed(&error),
	};

	// The cookie goes with the answer: a challenge is answered once
	set_cookie(&mut response, &cookies::end_challenge());
	response
}

/// `POST /api/passkeys/authentication/options`: what the browser needs to ask for a passkey.
async fn authentication_options(
	State(auth): State<Auth>,
	client: Client,
	request: Request,
) -> Response<Body> {
	let Some(rp) = site(&auth, &client, request.headers(), request.uri()) else {
		return refused(&no_host());
	};

	match auth.passkey_sign_in_options(&rp).await {
		Ok(ceremony) => {
			let mut response = json_response(StatusCode::OK, &ceremony.options);
			set_cookie(
				&mut response,
				&cookies::challenge(&ceremony.challenge_id, client.secure),
			);
			response
		}
		Err(error) => failed(&error),
	}
}

/// `POST /api/passkeys/authentication/verify`: signs in with the passkey that answered.
async fn authentication_verify(
	State(auth): State<Auth>,
	client: Client,
	request: Request,
) -> Response<Body> {
	let rp = site(&auth, &client, request.headers(), request.uri());
	let challenge_id = cookies::read(request.headers(), CHALLENGE_COOKIE).map(str::to_owned);

	let body = match read(request).await {
		Ok(body) => body,
		Err(response) => return response,
	};

	let Some(body) = AuthenticationBody::parse(&body) else {
		return malformed();
	};

	let Some(rp) = rp else {
		return refused(&no_host());
	};

	match auth
		.sign_in_with_passkey(&rp, &client, challenge_id.as_deref(), &body)
		.await
	{
		Ok(Ok(opened)) => {
			// A script can't be redirected to a page, so it is told where the sign-in form would
			// have gone
			let mut response = json_response(
				StatusCode::OK,
				&json!({ "location": safe_next_path(body.next.as_deref()) }),
			);
			set_cookie(&mut response, &cookies::end_challenge());
			set_cookie(
				&mut response,
				&cookies::session(&opened.token, client.secure),
			);
			response
		}
		Ok(Err(refusal)) => {
			let mut response = refused(&refusal.failure);

			if refusal.challenge_spent {
				set_cookie(&mut response, &cookies::end_challenge());
			}

			response
		}
		Err(error) => failed(&error),
	}
}

/// `POST /api/passkeys/remove`: a form post, so a passkey can be removed without JavaScript.
async fn remove_passkey(
	State(auth): State<Auth>,
	session: Session,
	request: Request,
) -> Response<Body> {
	let body = match read(request).await {
		Ok(body) => body,
		Err(response) => return response,
	};

	let id = url::form_urlencoded::parse(&body)
		.find(|(name, _)| name == "id")
		.map_or_else(String::new, |(_, value)| value.into_owned());

	match auth.forget_passkey(&session, &id).await {
		Ok(_) => see_other("/settings/account"),
		Err(error) => failed(&error),
	}
}

/// What an internal route answers when it is done.
pub(crate) fn done(mut fields: Value, cookies: &[String]) -> Response<Body> {
	fields["ok"] = json!(true);
	fields["setCookie"] = json!(cookies);

	json_response(StatusCode::OK, &fields)
}

/// What an internal route answers when it refuses: the status and the words for the page.
pub(crate) fn turned_down(failure: &Failure) -> Response<Body> {
	json_response(
		StatusCode::OK,
		&json!({ "ok": false, "status": failure.status, "message": failure.message }),
	)
}

/// The JSON the web process sent. A body of another shape is its bug, not a visitor's doing.
pub(crate) async fn sent<Body_: DeserializeOwned>(
	request: Request,
) -> Result<Body_, Response<Body>> {
	let body = read(request).await?;

	serde_json::from_slice(&body).map_err(|_| {
		json_response(
			StatusCode::BAD_REQUEST,
			&json!({ "ok": false, "status": 400, "message": MALFORMED }),
		)
	})
}

fn answer(outcome: Result<Outcome<(Value, Vec<String>)>, super::AuthError>) -> Response<Body> {
	match outcome {
		Ok(Ok((fields, cookies))) => done(fields, &cookies),
		Ok(Err(failure)) => turned_down(&failure),
		Err(error) => failed(&error),
	}
}

#[derive(Debug, Deserialize)]
struct SignIn {
	username: String,
	password: String,
	/// Where the visitor was headed, as the sign-in page's `next` parameter has it.
	#[serde(default)]
	next: Option<String>,
}

/// `POST /internal/auth/sign-in`.
async fn sign_in(State(auth): State<Auth>, client: Client, request: Request) -> Response<Body> {
	let form: SignIn = match sent(request).await {
		Ok(form) => form,
		Err(response) => return response,
	};

	let outcome = auth
		.sign_in(&client, form.username.trim(), &form.password)
		.await;

	answer(outcome.map(|outcome| {
		outcome.map(|opened| {
			(
				json!({ "location": safe_next_path(form.next.as_deref()) }),
				vec![cookies::session(&opened.token, client.secure)],
			)
		})
	}))
}

#[derive(Debug, Deserialize)]
struct SetUp {
	code: String,
	username: String,
	password: String,
}

/// `POST /internal/auth/set-up`.
async fn set_up(State(auth): State<Auth>, client: Client, request: Request) -> Response<Body> {
	let form: SetUp = match sent(request).await {
		Ok(form) => form,
		Err(response) => return response,
	};

	let outcome = auth
		.set_up(&client, &form.code, form.username.trim(), &form.password)
		.await;

	answer(outcome.map(|outcome| {
		outcome.map(|opened| {
			(
				json!({ "location": "/" }),
				vec![cookies::session(&opened.token, client.secure)],
			)
		})
	}))
}

#[derive(Debug, Deserialize)]
struct ChangePassword {
	current: String,
	next: String,
}

/// The session the web process's request is for, or the refusal for a visitor without one. The
/// gate lets no signed-out visitor reach a page that asks, so this is a session that ended while
/// the page was open.
fn signed_in(session: Option<Session>) -> Result<Session, Response<Body>> {
	session.ok_or_else(|| turned_down(&Failure::new(401, SIGNED_OUT)))
}

/// The admin an internal request is for, or the answer for anyone else.
pub(crate) fn admin_of(session: Option<Session>) -> Result<Session, Response<Body>> {
	match session {
		Some(session) if session.user.role.allows(Role::Admin) => Ok(session),
		Some(_) => Err(turned_down(&Failure::new(403, ADMINS_ONLY))),
		None => Err(turned_down(&Failure::new(401, SIGNED_OUT))),
	}
}

const ADMINS_ONLY: &str = "Only an admin can do that.";

/// `POST /internal/auth/change-password`.
async fn change_password(
	State(auth): State<Auth>,
	session: Option<Session>,
	request: Request,
) -> Response<Body> {
	let session = match signed_in(session) {
		Ok(session) => session,
		Err(response) => return response,
	};
	let form: ChangePassword = match sent(request).await {
		Ok(form) => form,
		Err(response) => return response,
	};

	let outcome = auth
		.change_password(&session, &form.current, &form.next)
		.await;

	answer(outcome.map(|outcome| outcome.map(|()| (json!({}), Vec::new()))))
}

/// `POST /internal/auth/sign-out`: ends the session, if there is one, and the cookie either way.
async fn sign_out(State(auth): State<Auth>, session: Option<Session>) -> Response<Body> {
	if let Some(session) = session
		&& let Err(error) = auth.sign_out(&session.id).await
	{
		return failed(&error);
	}

	done(json!({ "location": "/login" }), &[cookies::end_session()])
}

/// `POST /internal/auth/passkeys`: the visitor's passkeys, for the account page.
async fn list_passkeys(State(auth): State<Auth>, session: Option<Session>) -> Response<Body> {
	let session = match signed_in(session) {
		Ok(session) => session,
		Err(response) => return response,
	};

	match auth.passkeys(&session).await {
		Ok(passkeys) => done(
			json!({
				"passkeys": passkeys
					.iter()
					.map(|passkey| json!({
						"id": passkey.id,
						"name": passkey.name,
						"transports": passkey.transports,
						"backedUp": passkey.backed_up,
						"createdAt": passkey.created_at,
						"lastUsedAt": passkey.last_used_at,
					}))
					.collect::<Vec<_>>(),
			}),
			&[],
		),
		Err(error) => failed(&error),
	}
}

#[cfg(test)]
mod tests;
