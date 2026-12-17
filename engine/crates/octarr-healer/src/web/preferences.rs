//! The waits Healer uses before raising a problem. Saved values are validated by the same
//! policy that computes the deadlines, including on restart.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::{get, post};
use octarr_core::apps::Kind;
use octarr_core::auth::{Principal, Role};
use octarr_core::db::rusqlite::OptionalExtension as _;
use octarr_core::db::{DbError, ServiceDatabase};
use octarr_core::service::{Context, json};
use serde::{Deserialize, Serialize};

use crate::service::{RECONCILE_JOB, Shared};
use crate::state::{BudgetError, BudgetPolicy, Budgets};

use super::{Unanswered, answered};

/// All values are minutes. The form can choose a more readable unit for each field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-preferences.ts"))]
pub struct Waits {
	pub first_search: u32,
	pub backlog_search: u32,
	pub metadata: u32,
	pub stalled: u32,
	pub import: u32,
	pub media_server: u32,
	pub file_check: u32,
	pub subtitles: u32,
}

impl Default for Waits {
	fn default() -> Self {
		let policy = BudgetPolicy::default();
		let minutes =
			|duration: Duration| u32::try_from(duration.as_secs() / 60).unwrap_or(u32::MAX);
		Self {
			first_search: minutes(policy.first_search),
			backlog_search: minutes(policy.backlog_search),
			metadata: minutes(policy.metadata),
			stalled: minutes(policy.stalled),
			import: minutes(policy.import),
			media_server: minutes(policy.media_server),
			file_check: minutes(policy.file_check),
			subtitles: minutes(policy.subtitles),
		}
	}
}

impl Waits {
	fn budgets(self) -> Result<Budgets, BudgetError> {
		let minutes = |value: u32| Duration::from_mins(u64::from(value));
		Budgets::new(BudgetPolicy {
			first_search: minutes(self.first_search),
			backlog_search: minutes(self.backlog_search),
			metadata: minutes(self.metadata),
			stalled: minutes(self.stalled),
			import: minutes(self.import),
			media_server: minutes(self.media_server),
			file_check: minutes(self.file_check),
			subtitles: minutes(self.subtitles),
			..BudgetPolicy::default()
		})
	}
}

#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-preferences.ts"))]
pub struct Preferences {
	pub waits: Waits,
	pub defaults: Waits,
}

async fn read(db: &ServiceDatabase) -> Result<Waits, DbError> {
	db.read(|connection| {
		let value: Option<String> = connection
			.query_row(
				"SELECT waits FROM healer_preferences WHERE id = 1",
				[],
				|row| row.get(0),
			)
			.optional()?;
		value.map_or_else(
			|| Ok(Waits::default()),
			|value| serde_json::from_str(&value).map_err(|error| DbError::Task(error.to_string())),
		)
	})
	.await
}

pub(crate) async fn budgets(db: &ServiceDatabase) -> Result<Budgets, DbError> {
	read(db)
		.await?
		.budgets()
		.map_err(|error| DbError::Task(error.to_string()))
}

async fn save(db: &ServiceDatabase, waits: Waits) -> Result<Waits, DbError> {
	let value = serde_json::to_string(&waits).map_err(|error| DbError::Task(error.to_string()))?;
	db.write(move |tx| {
		tx.execute(
			"INSERT INTO healer_preferences (id, waits) VALUES (1, ?1)
			ON CONFLICT(id) DO UPDATE SET waits = excluded.waits",
			[value],
		)?;
		Ok::<_, DbError>(waits)
	})
	.await
}

fn admin(principal: &Principal) -> bool {
	matches!(principal, Principal::Session(session) if session.user.role.allows(Role::Admin))
}

fn forbidden() -> Response {
	json(
		StatusCode::FORBIDDEN,
		&Unanswered {
			error: "forbidden",
			message: "Sign in as an admin to change Healer settings or start a check.",
		},
	)
}

async fn change(context: Context, principal: Principal, body: Bytes) -> Response {
	if !admin(&principal) {
		return forbidden();
	}
	let Ok(waits) = serde_json::from_slice::<Waits>(&body) else {
		return json(
			StatusCode::BAD_REQUEST,
			&Unanswered {
				error: "invalid_settings",
				message: "Enter a whole number of minutes for each wait.",
			},
		);
	};
	if let Err(error) = waits.budgets() {
		return json(
			StatusCode::BAD_REQUEST,
			&serde_json::json!({"error":"invalid_settings","message": error.to_string()}),
		);
	}
	let saved = save(context.db(), waits).await;
	if saved.is_ok() {
		// If the worker is busy the next scheduled pass still uses the new waits.
		let _ = context.jobs().trigger(RECONCILE_JOB);
	}
	answered(&context, saved)
}

fn recheck(context: &Context, shared: &Shared, principal: &Principal) -> Response {
	if !admin(principal) {
		return forbidden();
	}
	for (kind, name) in context.apps().names() {
		if matches!(kind, Kind::Sonarr | Kind::Radarr) {
			shared.hint(&name);
		}
	}
	match context.jobs().trigger(RECONCILE_JOB) {
		Ok(_) => json(StatusCode::ACCEPTED, &serde_json::json!({"requested":true})),
		Err(_) => json(
			StatusCode::SERVICE_UNAVAILABLE,
			&Unanswered {
				error: "unavailable",
				message: "Healer could not start a check right now. Try again after the next scheduled check.",
			},
		),
	}
}

pub(super) fn routes(context: &Context, shared: &Arc<Shared>) -> Router {
	let current = context.clone();
	let update = context.clone();
	let check = context.clone();
	let shared = Arc::clone(shared);
	Router::new()
		.route(
			"/settings",
			get(move || async move {
				answered(
					&current,
					read(current.db()).await.map(|waits| Preferences {
						waits,
						defaults: Waits::default(),
					}),
				)
			})
			.post(move |principal: Principal, body: Bytes| change(update.clone(), principal, body)),
		)
		.route(
			"/recheck",
			post(move |principal: Principal| async move { recheck(&check, &shared, &principal) }),
		)
}

#[cfg(test)]
mod tests {
	use super::Waits;
	use crate::state::{BudgetError, Budgets};
	use std::time::Duration;

	#[test]
	fn the_form_defaults_are_the_policy_the_engine_runs() {
		assert_eq!(Waits::default().budgets(), Ok(Budgets::default()));
	}

	#[test]
	fn a_wait_cannot_disable_checks_or_overrun_the_backlog_limit() {
		let zero = Waits {
			import: 0,
			..Waits::default()
		};
		let long = Waits {
			backlog_search: 31 * 24 * 60,
			..Waits::default()
		};
		assert!(
			matches!(zero.budgets(), Err(BudgetError::OutOfRange { budget: "import", value }) if value == Duration::ZERO)
		);
		assert!(matches!(
			long.budgets(),
			Err(BudgetError::BackoffBelowBase { .. })
		));
	}
}
