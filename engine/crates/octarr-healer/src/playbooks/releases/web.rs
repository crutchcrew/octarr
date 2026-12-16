//! The release playbooks' routes: the alias table, what the dead ends and grabs stand at, and
//! the owner's two asks of a dead end: fill it now, or grab one release against the profile.

use axum::Router;
use axum::body::Bytes;
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::{get, post};
use octarr_core::actions::{OutcomeKind, Proposal};
use octarr_core::apps::Kind;
use octarr_core::auth::Admin;
use octarr_core::db::{DbError, unix_ms};
use octarr_core::log;
use octarr_core::service::{Context, json};
use serde::{Deserialize, Serialize};

use crate::reconcile::write::OVERRIDE_GRAB;

use super::store::{self, AdviceRow, AliasRow, DeadEndRow, ForcedGrabRow, StopgapRow};

/// The longest alias taken.
const ALIAS_CHARACTERS: usize = 200;

/// What `GET /api/v1/healer/aliases` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-releases.ts"))]
pub struct AliasesView {
	pub aliases: Vec<AliasRow>,
	/// The Sonarr instances an alias can be added in.
	pub apps: Vec<String>,
}

/// What `GET /api/v1/healer/releases` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-releases.ts"))]
pub struct ReleasesView {
	pub dead_ends: Vec<DeadEndRow>,
	pub advice: Vec<AdviceRow>,
	pub stopgaps: Vec<StopgapRow>,
	pub forced_grabs: Vec<ForcedGrabRow>,
}

/// An alias the page adds or removes.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AliasAsk {
	app: String,
	series_id: i64,
	title: String,
}

/// A dead end the page asks about.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ItemAsk {
	app: String,
	item: String,
	#[serde(default)]
	guid: Option<String>,
}

/// What an ask came to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-releases.ts"))]
pub struct AskAnswer {
	pub ok: bool,
	pub message: String,
	pub action_id: Option<String>,
}

#[derive(Serialize)]
struct Problem {
	error: &'static str,
	message: String,
}

fn problem(status: StatusCode, error: &'static str, message: impl Into<String>) -> Response {
	json(
		status,
		&Problem {
			error,
			message: message.into(),
		},
	)
}

/// What a body says, or 400.
fn body<T: serde::de::DeserializeOwned>(bytes: &Bytes) -> Result<T, Response> {
	serde_json::from_slice(bytes).map_err(|_| {
		problem(
			StatusCode::BAD_REQUEST,
			"invalid",
			"The request's JSON doesn't fit.",
		)
	})
}

fn failed(error: &DbError) -> Response {
	log::warn(format_args!(
		"healer: a release route's database call failed: {error}"
	));
	problem(
		StatusCode::SERVICE_UNAVAILABLE,
		"unavailable",
		"The healer's database did not answer.",
	)
}

fn answer(message: impl Into<String>, action_id: Option<String>) -> Response {
	json(
		StatusCode::OK,
		&AskAnswer {
			ok: true,
			message: message.into(),
			action_id,
		},
	)
}

fn sonarrs(context: &Context) -> Vec<String> {
	context
		.apps()
		.names()
		.into_iter()
		.filter(|(kind, _)| *kind == Kind::Sonarr)
		.map(|(_, name)| name.to_string())
		.collect()
}

/// An alias a person typed, trimmed, or why it is refused.
fn alias_title(title: &str) -> Result<String, &'static str> {
	let title = title.trim();
	if title.is_empty() {
		return Err("An alias needs a title.");
	}
	if title.chars().count() > ALIAS_CHARACTERS {
		return Err("An alias is at most 200 characters.");
	}
	if title.chars().any(char::is_control) {
		return Err("An alias can't hold control characters.");
	}
	Ok(title.to_owned())
}

async fn add_alias(context: &Context, ask: AliasAsk, by: String) -> Response {
	if !sonarrs(context).contains(&ask.app) {
		return problem(StatusCode::NOT_FOUND, "not_found", "No such Sonarr.");
	}
	if ask.series_id <= 0 {
		return problem(StatusCode::BAD_REQUEST, "invalid", "No such series.");
	}
	let title = match alias_title(&ask.title) {
		Ok(title) => title,
		Err(why) => return problem(StatusCode::BAD_REQUEST, "invalid", why),
	};
	let row = AliasRow {
		app: ask.app,
		series_id: ask.series_id,
		title,
		source: "owner".to_owned(),
		added_at: unix_ms(),
		added_by: Some(by),
	};
	match store::add_alias(context.db(), row).await {
		Ok(true) => {
			context.publish([crate::reconcile::TOPIC]);
			answer("The alias was added.", None)
		}
		Ok(false) => problem(
			StatusCode::CONFLICT,
			"exists",
			"That alias is there already.",
		),
		Err(error) => failed(&error),
	}
}

async fn remove_alias(context: &Context, ask: AliasAsk) -> Response {
	match store::remove_alias(context.db(), ask.app, ask.series_id, ask.title).await {
		Ok(true) => {
			context.publish([crate::reconcile::TOPIC]);
			answer("The alias was removed.", None)
		}
		Ok(false) => problem(StatusCode::NOT_FOUND, "not_found", "No such alias."),
		Err(error) => failed(&error),
	}
}

async fn releases(context: &Context) -> Result<ReleasesView, DbError> {
	Ok(ReleasesView {
		dead_ends: store::dead_ends(context.db()).await?,
		advice: store::advice(context.db()).await?,
		stopgaps: store::stopgaps(context.db()).await?,
		forced_grabs: store::forced_grabs(context.db()).await?,
	})
}

async fn fill_now(context: &Context, ask: ItemAsk) -> Response {
	match store::fill_now(context.db(), ask.app, ask.item).await {
		Ok(true) => {
			context.publish([crate::reconcile::TOPIC]);
			answer(
				"The next pass skips the waiting period for it; the candidate rules still apply.",
				None,
			)
		}
		Ok(false) => problem(StatusCode::NOT_FOUND, "not_found", "No such dead end."),
		Err(error) => failed(&error),
	}
}

/// Proposes the override grab of one release a dead end's last search offered. The playbook is
/// `A3`: the kernel asks the owner, and the decision shows what the grab replaces.
async fn override_grab(context: &Context, ask: ItemAsk) -> Response {
	let Some(guid) = ask.guid.as_deref() else {
		return problem(
			StatusCode::BAD_REQUEST,
			"invalid",
			"Name the release to grab.",
		);
	};
	let row = match store::dead_end_of(context.db(), ask.app.clone(), ask.item.clone()).await {
		Ok(Some(row)) => row,
		Ok(None) => return problem(StatusCode::NOT_FOUND, "not_found", "No such dead end."),
		Err(error) => return failed(&error),
	};
	let write = match super::override_write(&row, guid) {
		Ok(write) => write,
		Err(why) => return problem(StatusCode::UNPROCESSABLE_ENTITY, "not_offered", why),
	};
	let description = format!("Override grab for {}: {guid}", row.title);
	let proposal =
		Proposal::new(OVERRIDE_GRAB.name, write.target(), description).params(write.params());
	let outcome = match context.actions().propose(proposal).await {
		Ok(outcome) => outcome,
		Err(error) => {
			return problem(
				StatusCode::UNPROCESSABLE_ENTITY,
				"refused",
				error.to_string(),
			);
		}
	};
	// The owner's grab is followed and checked exactly as one a pass makes: through its decision
	// to the action, and on to the file check that holds its incident open
	if super::may_land(outcome.result)
		&& let Some(id) = super::followed_by(&outcome)
	{
		let forced = super::forced_row(&row, &write, &id, row.original_language.clone(), unix_ms());
		if let Err(error) = super::hold_forced(context.db(), forced, &row.title).await {
			return failed(&error);
		}
	}
	context.publish([crate::reconcile::TOPIC]);
	let message = match outcome.result {
		OutcomeKind::NeedsDecision => "The grab waits for your decision.",
		OutcomeKind::Shadow => "The override playbook observes: the grab was only recorded.",
		OutcomeKind::Succeeded => "The release was grabbed.",
		_ => "The kernel did not let the grab run.",
	};
	answer(message, outcome.action_id)
}

/// The release playbooks' routes under `/api/v1/healer`.
pub(crate) fn routes(context: &Context) -> Router {
	let list = context.clone();
	let add = context.clone();
	let remove = context.clone();
	let read = context.clone();
	let fill = context.clone();
	let grab = context.clone();

	Router::new()
		.route(
			"/aliases",
			get(move || {
				let context = list.clone();
				async move {
					match store::aliases(context.db()).await {
						Ok(aliases) => json(
							StatusCode::OK,
							&AliasesView {
								aliases,
								apps: sonarrs(&context),
							},
						),
						Err(error) => failed(&error),
					}
				}
			})
			.post(move |Admin(session): Admin, bytes: Bytes| {
				let context = add.clone();
				async move {
					match body::<AliasAsk>(&bytes) {
						Ok(ask) => add_alias(&context, ask, session.user.username).await,
						Err(response) => response,
					}
				}
			}),
		)
		.route(
			"/aliases/remove",
			post(move |_: Admin, bytes: Bytes| {
				let context = remove.clone();
				async move {
					match body::<AliasAsk>(&bytes) {
						Ok(ask) => remove_alias(&context, ask).await,
						Err(response) => response,
					}
				}
			}),
		)
		.route(
			"/releases",
			get(move || {
				let context = read.clone();
				async move {
					match releases(&context).await {
						Ok(view) => json(StatusCode::OK, &view),
						Err(error) => failed(&error),
					}
				}
			}),
		)
		.route(
			"/releases/fill-now",
			post(move |_: Admin, bytes: Bytes| {
				let context = fill.clone();
				async move {
					match body::<ItemAsk>(&bytes) {
						Ok(ask) => fill_now(&context, ask).await,
						Err(response) => response,
					}
				}
			}),
		)
		.route(
			"/releases/override",
			post(move |_: Admin, bytes: Bytes| {
				let context = grab.clone();
				async move {
					match body::<ItemAsk>(&bytes) {
						Ok(ask) => override_grab(&context, ask).await,
						Err(response) => response,
					}
				}
			}),
		)
}
