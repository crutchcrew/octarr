//! `/internal/auth/tokens…`: the API tokens page's questions, for an admin's session only. A token
//! never gets here: `/internal/` is the web process's, and only with the per-boot secret.

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::routing::post;
use http::Response;
use serde::Deserialize;
use serde_json::json;

use super::gate::failed;
use super::routes::{admin_of, done, sent, turned_down};
use super::tokens::{Listed, Scope, Scopes};
use super::{Auth, Failure, Session};

/// The routes, for merging into [`super::routes::routes`].
pub(super) fn routes() -> Router<Auth> {
	Router::new()
		.route("/internal/auth/tokens", post(list))
		.route("/internal/auth/tokens/create", post(create))
		.route("/internal/auth/tokens/revoke", post(revoke))
}

fn listed(token: &Listed) -> serde_json::Value {
	json!({
		"id": token.id,
		"name": token.name,
		"scopes": token.scopes.iter().map(Scope::as_str).collect::<Vec<_>>(),
		"createdBy": token.created_by,
		"agent": token.agent,
		"createdAt": token.created_at,
		"lastUsedAt": token.last_used_at,
		"expiresAt": token.expires_at,
		"revokedAt": token.revoked_at,
	})
}

/// `POST /internal/auth/tokens`: every token, and the scopes there are.
async fn list(State(auth): State<Auth>, session: Option<Session>) -> Response<Body> {
	if let Err(response) = admin_of(session) {
		return response;
	}

	match auth.tokens().await {
		Ok(tokens) => done(
			json!({
				"tokens": tokens.iter().map(listed).collect::<Vec<_>>(),
				"scopes": Scope::ALL.map(Scope::as_str),
				"defaultScopes": Scopes::DEFAULT.iter().map(Scope::as_str).collect::<Vec<_>>(),
			}),
			&[],
		),
		Err(error) => failed(&error),
	}
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Create {
	name: String,
	/// The scopes by name; [`Scopes::DEFAULT`] when left out.
	#[serde(default)]
	scopes: Option<Vec<String>>,
	/// Days until it expires; never when left out.
	#[serde(default)]
	expires_in_days: Option<i64>,
	/// The agent it is for; an agent of its own when left out or empty.
	#[serde(default)]
	agent: Option<String>,
}

/// `POST /internal/auth/tokens/create`: makes a token and answers with it, the one time it is
/// ever shown.
async fn create(
	State(auth): State<Auth>,
	session: Option<Session>,
	request: Request,
) -> Response<Body> {
	let admin = match admin_of(session) {
		Ok(admin) => admin,
		Err(response) => return response,
	};
	let form: Create = match sent(request).await {
		Ok(form) => form,
		Err(response) => return response,
	};
	let scopes = match &form.scopes {
		Some(names) => match Scopes::parse(names.iter().map(String::as_str)) {
			Ok(scopes) => scopes,
			Err(problem) => return turned_down(&Failure::new(422, problem)),
		},
		None => Scopes::DEFAULT,
	};

	match auth
		.create_agent_token(
			&admin,
			&form.name,
			form.agent.as_deref(),
			scopes,
			form.expires_in_days,
		)
		.await
	{
		Ok(Ok(minted)) => done(
			json!({ "id": minted.id, "token": minted.token.expose() }),
			&[],
		),
		Ok(Err(failure)) => turned_down(&failure),
		Err(error) => failed(&error),
	}
}

#[derive(Debug, Deserialize)]
struct Revoke {
	id: String,
}

/// `POST /internal/auth/tokens/revoke`: ends a token at once.
async fn revoke(
	State(auth): State<Auth>,
	session: Option<Session>,
	request: Request,
) -> Response<Body> {
	let admin = match admin_of(session) {
		Ok(admin) => admin,
		Err(response) => return response,
	};
	let form: Revoke = match sent(request).await {
		Ok(form) => form,
		Err(response) => return response,
	};

	match auth.revoke_token(&admin, &form.id).await {
		Ok(Ok(())) => done(json!({}), &[]),
		Ok(Err(failure)) => turned_down(&failure),
		Err(error) => failed(&error),
	}
}
