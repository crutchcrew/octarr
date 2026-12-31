//! Poster requests keep app credentials on the server and bound concurrent work.

use axum::{
	Router,
	body::Body,
	extract::Path,
	http::{StatusCode, header},
	response::Response,
	routing::get,
};
use octarr_core::service::{Context, json};
use octarr_tentacles::{Instant, http::Error, radarr::Radarr, sonarr::Sonarr};
use std::{sync::Arc, time::Duration};
use tokio::{sync::Semaphore, time::timeout_at};

pub(super) fn routes(context: &Context) -> Router {
	let context = context.clone();
	let slots = Arc::new(Semaphore::new(8));
	Router::new().route(
		"/poster/{app}/{kind}/{id}",
		get(
			move |Path((app, kind, id)): Path<(String, String, String)>| {
				let context = context.clone();
				let slots = Arc::clone(&slots);
				async move { poster(&context, &slots, &app, &kind, &id).await }
			},
		),
	)
}
async fn poster(context: &Context, slots: &Semaphore, app: &str, kind: &str, id: &str) -> Response {
	let sonarr = context
		.apps()
		.all::<Sonarr>()
		.into_iter()
		.find(|a| a.name.as_ref() == app);
	let radarr = context
		.apps()
		.all::<Radarr>()
		.into_iter()
		.find(|a| a.name.as_ref() == app);
	let Ok(id) = id.parse::<i64>() else {
		return failure(StatusCode::NOT_FOUND, "The library has no such poster.");
	};
	if id <= 0
		|| !matches!(
			(kind, sonarr.is_some(), radarr.is_some()),
			("series", true, _) | ("movie", _, true)
		) {
		return failure(StatusCode::NOT_FOUND, "The library has no such poster.");
	}
	let deadline = Instant::now() + Duration::from_secs(5);
	let result = timeout_at(deadline, async {
		let _permit = slots.acquire().await.map_err(|_| Error::Timeout)?;
		match (kind, sonarr, radarr) {
			("series", Some(a), _) => a.client.poster(id, deadline).await,
			("movie", _, Some(a)) => a.client.poster(id, deadline).await,
			_ => Err(Error::Invalid("unknown poster app")),
		}
	})
	.await
	.unwrap_or(Err(Error::Timeout));
	match result {
		Ok(image) => {
			let mut response = Response::new(Body::from(image.bytes));
			if let Ok(value) = image.content_type.parse() {
				response.headers_mut().insert(header::CONTENT_TYPE, value);
			}
			response.headers_mut().insert(
				header::CACHE_CONTROL,
				header::HeaderValue::from_static("private, max-age=86400"),
			);
			response.headers_mut().insert(
				header::X_CONTENT_TYPE_OPTIONS,
				header::HeaderValue::from_static("nosniff"),
			);
			response
		}
		Err(Error::Status { code: 404, .. }) => {
			failure(StatusCode::NOT_FOUND, "The app has no such poster.")
		}
		Err(error) => failure(
			StatusCode::BAD_GATEWAY,
			&context.apps().redactor().scrub(&error.to_string()),
		),
	}
}
fn failure(code: StatusCode, message: &str) -> Response {
	let mut response = json(
		code,
		&serde_json::json!({"error":if code==StatusCode::NOT_FOUND {"not_found"}else {"unavailable"},"message":message}),
	);
	response.headers_mut().insert(
		header::CACHE_CONTROL,
		header::HeaderValue::from_static("no-store"),
	);
	response
}
