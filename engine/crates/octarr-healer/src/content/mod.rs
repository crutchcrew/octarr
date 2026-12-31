//! Library titles, their episode detail, and authenticated poster forwarding.

pub mod answers;
mod poster;
mod read;
mod status;

use answers::{ContentFilter, ContentKind, ContentQuery, ContentTab, ContentTitle};
use axum::{
	Router,
	extract::{Path, Request},
	http::StatusCode,
	response::Response,
	routing::get,
};
use octarr_core::{
	db::DbError,
	service::{Context, json},
};
use serde::{Deserialize, Serialize};

/// The tabs, in the order a page lists them.
const TABS: [ContentTab; 3] = [ContentTab::Movies, ContentTab::Shows, ContentTab::Anime];

/// A query as it was asked: only the library can say which tab one without a tab lands on.
struct Asked {
	tab: Option<ContentTab>,
	query: ContentQuery,
}

impl Asked {
	fn parse(raw: Option<&str>) -> Self {
		let mut tab = None;
		let mut query = ContentQuery {
			tab: ContentTab::Movies,
			status: None,
			q: None,
			page: 1,
			per_page: 60,
		};
		for (key, value) in url::form_urlencoded::parse(raw.unwrap_or_default().as_bytes()) {
			match key.as_ref() {
				"tab" => {
					tab = serde_json::from_value(serde_json::Value::String(value.to_string())).ok();
				}
				"status" => {
					query.status =
						serde_json::from_value(serde_json::Value::String(value.to_string())).ok();
				}
				"page" => query.page = value.parse::<i64>().ok().filter(|v| *v > 0).unwrap_or(1),
				"per" => {
					query.per_page = value
						.parse::<i64>()
						.ok()
						.filter(|v| *v > 0)
						.unwrap_or(60)
						.min(200);
				}
				"q" => {
					let text: String = value.trim().chars().take(200).collect();
					query.q = (!text.is_empty()).then_some(text);
				}
				_ => {}
			}
		}
		Self { tab, query }
	}
}
fn tab_matches(title: &ContentTitle, tab: ContentTab) -> bool {
	match tab {
		ContentTab::Movies => title.kind == ContentKind::Movie,
		ContentTab::Shows => title.kind == ContentKind::Series && !title.anime,
		ContentTab::Anime => title.anime,
	}
}
fn matches(title: &ContentTitle, filter: Option<ContentFilter>) -> bool {
	filter.is_none_or(|f| {
		if f == ContentFilter::Issues {
			title.issues > 0
		} else {
			status::filter(title.status) == f
				|| (!matches!(f, ContentFilter::Available | ContentFilter::Partial)
					&& title.statuses.iter().any(|c| c.status == f && c.count > 0))
		}
	})
}
fn rank(title: &ContentTitle) -> u8 {
	use answers::ContentStatus::{
		Available, Downloading, Importing, Missing, Partial, Queued, Upcoming,
	};
	if title.issues > 0 {
		return 0;
	}

	match title.status {
		Downloading | Queued | Importing => 1,
		Missing | Partial => 2,
		Available => 3,
		Upcoming => 4,
		_ => 5,
	}
}
/// Whether a field holds a word of the engine's own, or a transfer's reference. A credential that
/// is part of one, such as a login called `movie`, would otherwise take the whole page down.
fn is_own(name: &str, value: &serde_json::Value) -> bool {
	match name {
		"status" => ContentFilter::deserialize(value).is_ok(),
		"tab" => ContentTab::deserialize(value).is_ok(),
		"kind" => ContentKind::deserialize(value).is_ok(),
		"reference" => value
			.as_str()
			.and_then(|text| text.strip_prefix('t'))
			.is_some_and(|hash| hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit())),
		_ => false,
	}
}

fn answered<T: Serialize>(context: &Context, result: Result<T, DbError>) -> Response {
	let written = result.and_then(|answer| {
		let mut value =
			serde_json::to_value(answer).map_err(|error| DbError::Task(error.to_string()))?;
		crate::explain::scrubbed(context.apps().redactor(), &mut value, is_own);
		Ok(value)
	});
	match written {
		Ok(a) => json(StatusCode::OK, &a),
		Err(_) => json(
			StatusCode::SERVICE_UNAVAILABLE,
			&serde_json::json!({"error":"unavailable","message":"The healer's database did not answer."}),
		),
	}
}
fn not_found() -> Response {
	json(
		StatusCode::NOT_FOUND,
		&serde_json::json!({"error":"not_found","message":"The library has no such title."}),
	)
}

pub(crate) fn routes(context: &Context) -> Router {
	let list = context.clone();
	let detail = context.clone();
	Router::new()
		.merge(poster::routes(context))
		.route(
			"/content",
			get(move |request: Request| async move {
				answered(
					&list,
					read::list(list.db(), Asked::parse(request.uri().query())).await,
				)
			}),
		)
		.route(
			"/content/{app}/{kind}/{id}",
			get(
				move |Path((app, kind, id)): Path<(String, String, String)>| async move {
					let kind = match kind.as_str() {
						"movie" => ContentKind::Movie,
						"series" => ContentKind::Series,
						_ => return not_found(),
					};
					let Ok(id) = id.parse::<i64>() else {
						return not_found();
					};
					match read::detail(detail.db(), app, kind, id).await {
						Ok(Some(a)) => answered(&detail, Ok(a)),
						Ok(None) => not_found(),
						Err(e) => answered::<answers::ContentDetail>(&detail, Err(e)),
					}
				},
			),
		)
}

#[cfg(test)]
mod tests;
