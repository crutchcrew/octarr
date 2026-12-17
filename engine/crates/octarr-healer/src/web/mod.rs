//! The healer's API: what the pages read, and the webhooks the apps call.
//!
//! A webhook only says that something changed. It is never taken as what changed: it asks for a
//! pass, and the pass reads the apps.

pub mod answers;
pub mod mapping;
pub mod preferences;

use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use octarr_core::auth::api_not_found;
use octarr_core::db::{DbError, unix_ms};
use octarr_core::log;
use octarr_core::service::{Context, json};
use serde::Serialize;
use subtle::ConstantTimeEq as _;

use self::answers::WebhookAnswer;
use crate::service::{RECONCILE_JOB, Shared};
use crate::store;

/// The header that carries the webhook's shared secret.
pub const SECRET_HEADER: &str = "x-octarr-webhook-secret";

/// The largest webhook body taken. The apps send a few kilobytes; anything larger is not theirs.
pub const WEBHOOK_BODY_LIMIT: usize = 64 * 1024;

/// What a route answers when the database does not.
#[derive(Serialize)]
struct Unanswered {
	error: &'static str,
	message: &'static str,
}

/// The answer, every text in it scrubbed of the apps' credentials: a title or a message is the
/// app's text, and can hold one.
fn answered<T: Serialize>(context: &Context, result: Result<T, DbError>) -> Response {
	match result.and_then(|answer| crate::explain::scrubbed_value(context, answer)) {
		Ok(answer) => json(StatusCode::OK, &answer),
		Err(error) => {
			log::warn(format_args!("healer: a page's read failed: {error}"));
			json(
				StatusCode::SERVICE_UNAVAILABLE,
				&Unanswered {
					error: "unavailable",
					message: "The healer's database did not answer.",
				},
			)
		}
	}
}

/// The routes under `/api/v1/healer`, besides the service's own.
pub fn routes(context: &Context, shared: &Arc<Shared>) -> Router {
	let overview = context.clone();
	let library = context.clone();
	let queue = context.clone();
	let webhook = (context.clone(), Arc::clone(shared));

	Router::new()
		.merge(preferences::routes(context, shared))
		.route(
			"/overview",
			get(move || async move { answered(&overview, store::overview(overview.db()).await) }),
		)
		.route(
			"/library",
			get(move || async move { answered(&library, store::library(library.db()).await) }),
		)
		.route(
			"/queue",
			get(move || async move { answered(&queue, store::queue(queue.db()).await) }),
		)
		.route(
			"/webhooks/{app}",
			post(
				move |Path(app): Path<String>, headers: HeaderMap, body: Bytes| {
					let (context, shared) = webhook.clone();
					async move { called(&context, &shared, app, &headers, &body).await }
				},
			)
			.layer(DefaultBodyLimit::max(WEBHOOK_BODY_LIMIT)),
		)
}

/// Whether the secret the call carries is the one configured, compared in constant time.
fn holds_secret(headers: &HeaderMap, secret: &str) -> bool {
	headers
		.get(SECRET_HEADER)
		.is_some_and(|given| bool::from(given.as_bytes().ct_eq(secret.as_bytes())))
}

/// The kind of event a webhook body names, as the apps write it: `Grab`, `Download`, `Test`.
fn event_type(body: &[u8]) -> Option<String> {
	let value: serde_json::Value = serde_json::from_slice(body).ok()?;
	let event = value.get("eventType")?.as_str()?;

	// The name goes to the database: keep it to a word
	(event.len() <= 64 && event.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
		.then(|| event.to_owned())
}

async fn called(
	context: &Context,
	shared: &Shared,
	app: String,
	headers: &HeaderMap,
	body: &[u8],
) -> Response {
	// With no secret configured the route is not there, and an app name nobody configured is
	// not either: neither says more than a missing page would
	let Some(secret) = shared.settings().webhook_secret.as_ref() else {
		return api_not_found();
	};
	let known = context
		.apps()
		.names()
		.into_iter()
		.any(|(_, name)| *name == *app);
	if !known {
		return api_not_found();
	}

	let now = unix_ms();
	// Counted before the secret is: a caller guessing it gets as few tries as an app gets calls
	if !shared.admit(&app, now) {
		return json(
			StatusCode::TOO_MANY_REQUESTS,
			&Unanswered {
				error: "rate_limited",
				message: "Too many webhook calls for this app; the healer reads it anyway.",
			},
		);
	}
	if !holds_secret(headers, secret.expose()) {
		if let Err(error) = store::webhook(context.db(), app, false, None, now).await {
			log::warn(format_args!("healer: a webhook was not counted: {error}"));
		}
		return json(
			StatusCode::UNAUTHORIZED,
			&Unanswered {
				error: "unauthorized",
				message: "The webhook's secret is not the one configured.",
			},
		);
	}

	let event = event_type(body);
	let refresh = event.as_deref() != Some("Test");
	if let Err(error) = store::webhook(context.db(), app.clone(), true, event, now).await {
		log::warn(format_args!("healer: a webhook was not counted: {error}"));
	}

	if refresh {
		// Many calls in a burst are one ask: the pass reads the app once its cooldown is over
		shared.hint(&app);
		// The pass runs when the runner can: a pass already running, or a paused service, is
		// not an error of the caller's
		let _ = context.jobs().trigger(RECONCILE_JOB);
	}

	json(StatusCode::ACCEPTED, &WebhookAnswer { refresh })
}

#[cfg(test)]
mod tests {
	use axum::http::HeaderValue;

	use super::*;

	#[test]
	fn the_secret_is_compared_whole() {
		let mut headers = HeaderMap::new();
		let secret = "a-secret-long-enough-for-the-check";

		assert!(!holds_secret(&headers, secret));
		headers.insert(SECRET_HEADER, HeaderValue::from_static("a-secret"));
		assert!(!holds_secret(&headers, secret));
		headers.insert(SECRET_HEADER, HeaderValue::from_static(secret));
		assert!(holds_secret(&headers, secret));
	}

	#[test]
	fn an_event_name_is_kept_only_when_it_is_a_word() {
		assert_eq!(
			event_type(br#"{"eventType":"Grab"}"#).as_deref(),
			Some("Grab")
		);
		assert_eq!(event_type(br#"{"eventType":"Grab; DROP"}"#), None);
		assert_eq!(event_type(b"not json"), None);
		assert_eq!(event_type(br"{}"), None);
	}
}
