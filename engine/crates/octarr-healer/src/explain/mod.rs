//! What a person or an agent asks the healer before touching an app: the incidents and what
//! octarr would do about each, why an item is missing, and whether a show is complete.
//!
//! Every route here reads the healer's own tables and nothing else: no app is asked, and no
//! answer carries an app's key, a path on disk or a header. Every text of an answer is scrubbed
//! of the credentials of every configured app on the way out, whatever app it came from. A signed-in reader and a token with
//! the `read` scope reach the same routes.
//!
//! - `GET /incidents`: filtered by `status` (`active` by default, `all`, or a state), `cause`,
//!   `app` and `stage`, a page of `limit` at a time from `after`, the `nextCursor` of the last.
//! - `GET /incidents/{id}`: one incident, by the `id` a list gave or by its key, with its
//!   evidence, its items and the proposal record.
//! - `GET /explain`: by `key`, by `series` with `season` and `episode`, by `movie`, or by a title
//!   in `q`; `type` and `app` narrow it.
//! - `GET /completeness`: every show, or the ones `series` or `q` names with each gap listed;
//!   `incomplete=1` keeps the shows with a gap; a page of `limit` at a time, as the incidents.

pub mod answers;
pub mod prose;
pub mod query;

mod completeness;
mod incidents;
mod items;

#[cfg(test)]
mod tests;

use axum::Router;
use axum::extract::{Path, Request};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::get;
use octarr_core::db::rusqlite::{Connection, OptionalExtension as _, Row};
use octarr_core::db::{DbError, unix_ms};
use octarr_core::log;
use octarr_core::notify::Redactor;
use octarr_core::service::{Context, json};
use serde::Serialize;
use serde_json::Value;

use self::answers::Refusal;
use self::query::{BadQuery, Values};

/// The join that names an item of `healer_items`, aliased `i`.
const ITEM_NAMES: &str = "
	LEFT JOIN healer_episodes e ON e.app = i.app AND e.id = i.episode_id
	LEFT JOIN healer_series s ON s.app = i.app AND s.id = i.series_id
	LEFT JOIN healer_movies m ON m.app = i.app AND m.id = i.movie_id";

/// The title of an item joined with [`ITEM_NAMES`], from the columns at `at`: the series title,
/// the season, the episode, the movie title and its year.
fn title(row: &Row<'_>, at: usize) -> Result<String, octarr_core::db::rusqlite::Error> {
	let series: Option<String> = row.get(at)?;
	let season: Option<i64> = row.get(at + 1)?;
	let number: Option<i64> = row.get(at + 2)?;
	let movie: Option<String> = row.get(at + 3)?;
	let year: Option<i64> = row.get(at + 4)?;

	Ok(match (series, movie) {
		(Some(series), _) => format!(
			"{series} S{:02}E{:02}",
			season.unwrap_or(0),
			number.unwrap_or(0)
		),
		(None, Some(movie)) => match year {
			Some(year) if year > 0 => format!("{movie} ({year})"),
			_ => movie,
		},
		(None, None) => "An item no longer in the library".to_owned(),
	})
}

fn last_full_at(connection: &Connection) -> Result<Option<i64>, DbError> {
	Ok(connection
		.query_row(
			"SELECT max(finished_at) FROM healer_passes WHERE kind = 'full'",
			[],
			|row| row.get(0),
		)
		.optional()?
		.flatten())
}

fn refused(status: StatusCode, error: &'static str, message: impl Into<String>) -> Response {
	json(
		status,
		&Refusal {
			error,
			message: message.into(),
		},
	)
}

fn bad(BadQuery(message): BadQuery) -> Response {
	refused(StatusCode::BAD_REQUEST, "bad_query", message)
}

/// `value` with every text in it scrubbed of the configured apps' credentials. What the tables
/// hold came from the apps (a title, a message an indexer wrote), and an app's text can hold a
/// key; what the query asked is echoed back, and a query can hold one too.
///
/// A field `keep` answers for is the engine's own and stays as it is.
pub(crate) fn scrubbed(redactor: &Redactor, value: &mut Value, keep: fn(&str, &Value) -> bool) {
	match value {
		Value::String(text) => *text = redactor.scrub(text),
		Value::Array(values) => {
			for value in values {
				scrubbed(redactor, value, keep);
			}
		}
		Value::Object(fields) => {
			for (name, value) in fields.iter_mut() {
				if !keep(name, value) {
					scrubbed(redactor, value, keep);
				}
			}
		}
		Value::Null | Value::Bool(_) | Value::Number(_) => {}
	}
}

/// `answer` as JSON, every text in it scrubbed of the credentials of every configured app.
///
/// # Errors
///
/// When `answer` cannot be written as JSON.
pub(crate) fn scrubbed_value<T: Serialize>(context: &Context, answer: T) -> Result<Value, DbError> {
	let mut value =
		serde_json::to_value(answer).map_err(|error| DbError::Task(error.to_string()))?;
	scrubbed(context.apps().redactor(), &mut value, is_cursor);
	Ok(value)
}

/// The fields that hold a cursor the engine made.
const CURSORS: [&str; 2] = ["nextCursor", "after"];

/// Whether `value` is a cursor the engine made: numbers and `:`, nothing of an app's text. A
/// credential that is a number, `2`, would otherwise turn a page's cursor into `[redacted]`.
fn is_cursor(name: &str, value: &Value) -> bool {
	CURSORS.contains(&name)
		&& value.as_str().is_some_and(|cursor| {
			!cursor.is_empty()
				&& cursor
					.bytes()
					.all(|byte| byte.is_ascii_digit() || byte == b':')
		})
}

/// The answer, scrubbed, or a refusal when the database did not answer or the answer could not
/// be written as JSON.
fn answered<T: Serialize>(context: &Context, result: Result<T, DbError>) -> Response {
	match result.and_then(|answer| scrubbed_value(context, answer)) {
		Ok(answer) => json(StatusCode::OK, &answer),
		Err(error) => {
			log::warn(format_args!(
				"healer: a read for an explanation failed: {error}"
			));
			refused(
				StatusCode::SERVICE_UNAVAILABLE,
				"unavailable",
				"The healer's database did not answer.",
			)
		}
	}
}

async fn incident_list(context: Context, request: Request) -> Response {
	let values = Values::of(request.uri().query());
	match incidents::filters(&values).and_then(|filters| Ok((filters, incidents::after(&values)?)))
	{
		Ok((filters, after)) => answered(
			&context,
			incidents::list(context.db(), filters, after).await,
		),
		Err(error) => bad(error),
	}
}

async fn incident(context: Context, reference: String) -> Response {
	match incidents::detail(context.db(), incidents::Reference::of(reference)).await {
		Ok(Some(detail)) => answered(&context, Ok(detail)),
		Ok(None) => refused(
			StatusCode::NOT_FOUND,
			"not_found",
			"No incident has that key. A resolved one is kept for ninety days.",
		),
		Err(error) => answered::<()>(&context, Err(error)),
	}
}

async fn explain(context: Context, request: Request) -> Response {
	match items::query(&Values::of(request.uri().query())) {
		Ok(query) => answered(
			&context,
			items::explain(context.db(), query, unix_ms()).await,
		),
		Err(error) => bad(error),
	}
}

async fn completeness(context: Context, request: Request) -> Response {
	match completeness::query(&Values::of(request.uri().query())) {
		Ok((query, after)) => {
			match completeness::report(context.db(), query, after, unix_ms()).await {
				Ok(Err(error)) => bad(error),
				Ok(Ok(answer)) => answered(&context, Ok(answer)),
				Err(error) => answered::<()>(&context, Err(error)),
			}
		}
		Err(error) => bad(error),
	}
}

/// The routes under `/api/v1/healer` that explain.
pub fn routes(context: &Context) -> Router {
	let (list, one, why, complete) = (
		context.clone(),
		context.clone(),
		context.clone(),
		context.clone(),
	);

	Router::new()
		.route(
			"/incidents",
			get(move |request: Request| incident_list(list.clone(), request)),
		)
		.route(
			"/incidents/{reference}",
			get(move |Path(reference): Path<String>| incident(one.clone(), reference)),
		)
		.route(
			"/explain",
			get(move |request: Request| explain(why.clone(), request)),
		)
		.route(
			"/completeness",
			get(move |request: Request| completeness(complete.clone(), request)),
		)
}
