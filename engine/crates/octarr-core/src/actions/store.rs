//! The kernel's SQL over the ledger and the switches. Every function runs inside a closure of
//! [`Database::read`](crate::db::Database::read) or [`Database::write`](crate::db::Database::write),
//! so what one write closure checks and records is one transaction.

use rusqlite::{Connection, OptionalExtension as _, Row, params};
use serde_json::Value;

use super::model::{Actor, ActorKind, Class, Mode, PlaybookMode, Policy, Preview, Status, Target};
use super::views::{ActionView, OutageView, RuleView, SafeModeView};
use crate::db::DbError;

/// The one row of switches.
#[derive(Debug, Clone)]
pub(super) struct Settings {
	pub(super) mode: Mode,
	pub(super) safe: SafeModeView,
	pub(super) key: String,
}

fn text_column(row: &Row<'_>, index: usize) -> rusqlite::Result<String> {
	row.get(index)
}

pub(super) fn settings(connection: &Connection) -> Result<Settings, DbError> {
	Ok(connection.query_row(
		"SELECT mode, safe_mode_engaged, safe_mode_reason, safe_mode_engaged_at,
			safe_mode_engaged_by, safe_mode_cleared_by, safe_mode_cleared_at, one_tap_key
		FROM action_settings WHERE id = 1",
		[],
		|row| {
			let mode = text_column(row, 0)?;

			Ok(Settings {
				// The table's check holds the value to the three; observe is the safe reading
				mode: Mode::parse(&mode).unwrap_or(Mode::Observe),
				safe: SafeModeView {
					engaged: row.get::<_, i64>(1)? == 1,
					reason: row.get(2)?,
					engaged_at: row.get(3)?,
					engaged_by: row.get(4)?,
					cleared_by: row.get(5)?,
					cleared_at: row.get(6)?,
				},
				key: row.get(7)?,
			})
		},
	)?)
}

pub(super) fn set_mode(
	connection: &Connection,
	mode: Mode,
	by: &str,
	now: i64,
) -> Result<bool, DbError> {
	Ok(connection.execute(
		"UPDATE action_settings SET mode = ?1, updated_at = ?2, updated_by = ?3
		WHERE id = 1 AND mode <> ?1",
		params![mode.as_str(), now, by],
	)? == 1)
}

/// Engages safe mode; false when it already was.
pub(super) fn engage(
	connection: &Connection,
	reason: &str,
	by: &str,
	now: i64,
) -> Result<bool, DbError> {
	Ok(connection.execute(
		"UPDATE action_settings SET safe_mode_engaged = 1, safe_mode_reason = ?1,
			safe_mode_engaged_at = ?2, safe_mode_engaged_by = ?3, safe_mode_cleared_by = NULL,
			safe_mode_cleared_at = NULL, updated_at = ?2, updated_by = ?3
		WHERE id = 1 AND safe_mode_engaged = 0",
		params![reason, now, by],
	)? == 1)
}

/// Clears safe mode; false when it was not engaged.
pub(super) fn clear(connection: &Connection, by: &str, now: i64) -> Result<bool, DbError> {
	Ok(connection.execute(
		"UPDATE action_settings SET safe_mode_engaged = 0, safe_mode_cleared_by = ?1,
			safe_mode_cleared_at = ?2, updated_at = ?2, updated_by = ?1
		WHERE id = 1 AND safe_mode_engaged = 1",
		params![by, now],
	)? == 1)
}

/// The modes services and playbooks have of their own: `(service, playbook, mode)`, the
/// playbook empty for a whole service.
pub(super) fn overrides(
	connection: &Connection,
) -> Result<Vec<(String, String, PlaybookMode)>, DbError> {
	let mut statement =
		connection.prepare("SELECT service, playbook, mode FROM action_modes ORDER BY 1, 2")?;
	let rows = statement.query_map([], |row| {
		Ok((
			row.get::<_, String>(0)?,
			row.get::<_, String>(1)?,
			row.get::<_, String>(2)?,
		))
	})?;
	let mut overrides = Vec::new();

	for row in rows {
		let (service, playbook, mode) = row?;

		if let Some(mode) = PlaybookMode::parse(&mode) {
			overrides.push((service, playbook, mode));
		}
	}

	Ok(overrides)
}

/// The mode a playbook follows: the narrowest of the global one, its service's and its own. A
/// switch of a service or a playbook only ever narrows: none lets a playbook go past the global
/// mode, so in observe nothing is written whatever a playbook's switch says. A playbook the owner
/// set no mode for follows the mode it `starts_in`, when it declares one.
pub(super) fn mode_of(
	overrides: &[(String, String, PlaybookMode)],
	global: Mode,
	service: &str,
	playbook: &str,
	starts_in: Option<PlaybookMode>,
) -> PlaybookMode {
	let own = |wanted: &str| {
		overrides
			.iter()
			.find(|(of, named, _)| of == service && named == wanted)
			.map(|(_, _, mode)| *mode)
	};

	[own(playbook).or(starts_in), own("")]
		.into_iter()
		.flatten()
		.fold(PlaybookMode::from(global), PlaybookMode::min)
}

/// Says `source` is down (`Some` with why) or back (`None`); false when that changes nothing.
pub(super) fn set_outage(
	connection: &Connection,
	source: &str,
	reason: Option<&str>,
	now: i64,
) -> Result<bool, DbError> {
	let changed = match reason {
		Some(reason) => connection.execute(
			"INSERT INTO action_outages (source, reason, since) VALUES (?1, ?2, ?3)
			ON CONFLICT (source) DO UPDATE SET reason = excluded.reason
			WHERE reason <> excluded.reason",
			params![source, reason, now],
		)?,
		None => connection.execute("DELETE FROM action_outages WHERE source = ?1", [source])?,
	};

	Ok(changed == 1)
}

/// Every outage said and not yet said to be over, the oldest first.
pub(super) fn outages(connection: &Connection) -> Result<Vec<OutageView>, DbError> {
	let mut statement =
		connection.prepare("SELECT source, reason FROM action_outages ORDER BY since, source")?;
	let rows = statement
		.query_map([], |row| {
			Ok(OutageView {
				source: row.get(0)?,
				reason: row.get(1)?,
			})
		})?
		.collect::<Result<Vec<_>, _>>()?;

	Ok(rows)
}

/// Gives a service (`playbook` empty) or a playbook a mode of its own, or takes it away.
pub(super) fn set_override(
	connection: &Connection,
	service: &str,
	playbook: &str,
	mode: Option<PlaybookMode>,
	by: &str,
	now: i64,
) -> Result<(), DbError> {
	match mode {
		Some(mode) => connection.execute(
			"INSERT INTO action_modes (service, playbook, mode, updated_at, updated_by)
			VALUES (?1, ?2, ?3, ?4, ?5)
			ON CONFLICT (service, playbook) DO UPDATE SET
				mode = excluded.mode, updated_at = excluded.updated_at,
				updated_by = excluded.updated_by",
			params![service, playbook, mode.as_str(), now, by],
		)?,
		None => connection.execute(
			"DELETE FROM action_modes WHERE service = ?1 AND playbook = ?2",
			params![service, playbook],
		)?,
	};

	Ok(())
}

/// Gives the playbook its own mode `observe` unless it has one already; true when it was given.
pub(super) fn observe_unless_set(
	connection: &Connection,
	service: &str,
	playbook: &str,
	now: i64,
) -> Result<bool, DbError> {
	let added = connection.execute(
		"INSERT INTO action_modes (service, playbook, mode, updated_at, updated_by)
		VALUES (?1, ?2, 'observe', ?3, 'default')
		ON CONFLICT (service, playbook) DO NOTHING",
		params![service, playbook, now],
	)?;

	Ok(added > 0)
}

/// The owner's standing answer for `scope` under the playbook, if there is one.
pub(super) fn rule(
	connection: &Connection,
	service: &str,
	playbook: &str,
	scope: &Target,
) -> Result<Option<Policy>, DbError> {
	let policy: Option<String> = connection
		.query_row(
			"SELECT policy FROM action_rules
			WHERE service = ?1 AND playbook = ?2 AND scope = ?3 AND target = ?4",
			params![service, playbook, scope.kind, scope.id],
			|row| row.get(0),
		)
		.optional()?;

	Ok(policy.as_deref().and_then(Policy::parse))
}

/// Every standing answer, newest first.
pub(super) fn rules(connection: &Connection) -> Result<Vec<RuleView>, DbError> {
	let mut statement = connection.prepare(
		"SELECT id, service, playbook, scope, target, policy, decision_id, created_at, created_by
		FROM action_rules ORDER BY created_at DESC, id",
	)?;
	let rows = statement
		.query_map([], |row| {
			let policy: String = row.get(5)?;

			Ok(RuleView {
				id: row.get(0)?,
				service: row.get(1)?,
				playbook: row.get(2)?,
				scope: Target::new(row.get::<_, String>(3)?, row.get::<_, String>(4)?),
				policy: Policy::parse(&policy).unwrap_or(Policy::Never),
				decision_id: row.get(6)?,
				created_at: row.get(7)?,
				created_by: row.get(8)?,
			})
		})?
		.collect::<Result<Vec<_>, _>>()?;

	Ok(rows)
}

/// Takes a standing answer away: what it covered follows the modes and the guards again. False
/// when there is no such rule.
pub(super) fn remove_rule(connection: &Connection, id: &str) -> Result<bool, DbError> {
	Ok(connection.execute("DELETE FROM action_rules WHERE id = ?1", [id])? == 1)
}

/// Records a standing answer, replacing an earlier one for the same thing.
#[expect(
	clippy::too_many_arguments,
	reason = "one column each, written in one statement"
)]
pub(super) fn add_rule(
	connection: &Connection,
	id: &str,
	service: &str,
	playbook: &str,
	scope: &Target,
	policy: Policy,
	decision: &str,
	by: &str,
	now: i64,
) -> Result<(), DbError> {
	connection.execute(
		"INSERT INTO action_rules
			(id, service, playbook, scope, target, policy, decision_id, created_at, created_by)
		VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
		ON CONFLICT (service, playbook, scope, target) DO UPDATE SET
			policy = excluded.policy, decision_id = excluded.decision_id,
			created_at = excluded.created_at, created_by = excluded.created_by",
		params![
			id,
			service,
			playbook,
			scope.kind,
			scope.id,
			policy.as_str(),
			decision,
			now,
			by
		],
	)?;

	Ok(())
}

/// How many actions of `class` the kernel let a call go out for since `since`. A row found
/// already done, a shadow, a report or a blocked one was never dispatched and spends nothing.
pub(super) fn sent_since(
	connection: &Connection,
	class: Class,
	since: i64,
) -> Result<u32, DbError> {
	let count: i64 = connection.query_row(
		"SELECT count(*) FROM action_ledger
		WHERE class = ?1 AND created_at > ?2 AND dispatched = 1",
		params![class.as_str(), since],
		|row| row.get(0),
	)?;

	Ok(u32::try_from(count).unwrap_or(u32::MAX))
}

/// How many times the playbook was dispatched at the target since it last recovered: since the
/// last row that found the target as wanted (a try that succeeded, or one that found it done
/// already), or since an owner reset the count, whichever is later. The
/// count never lapses with time alone. Undos don't count: they are not another try.
pub(super) fn attempts(connection: &Connection, attempt_key: &str) -> Result<u32, DbError> {
	let count: i64 = connection.query_row(
		"SELECT count(*) FROM action_ledger
		WHERE attempt_key = ?1 AND dispatched = 1 AND undo_of IS NULL
			AND created_at > max(
				coalesce((SELECT max(created_at) FROM action_ledger
					WHERE attempt_key = ?1 AND undo_of IS NULL
						AND status IN ('succeeded', 'undone')), -1),
				coalesce((SELECT reset_at FROM action_attempt_resets WHERE attempt_key = ?1), -1)
			)",
		[attempt_key],
		|row| row.get(0),
	)?;

	Ok(u32::try_from(count).unwrap_or(u32::MAX))
}

/// Starts the attempt count of `attempt_key` again, as an owner said.
pub(super) fn reset_attempts(
	connection: &Connection,
	attempt_key: &str,
	by: &str,
	now: i64,
) -> Result<(), DbError> {
	connection.execute(
		"INSERT INTO action_attempt_resets (attempt_key, reset_at, reset_by) VALUES (?1, ?2, ?3)
		ON CONFLICT (attempt_key) DO UPDATE SET
			reset_at = excluded.reset_at, reset_by = excluded.reset_by",
		params![attempt_key, now, by],
	)?;

	Ok(())
}

/// A row about to be written.
#[derive(Debug, Clone)]
pub(super) struct NewRow {
	pub(super) id: String,
	pub(super) service: String,
	pub(super) playbook: String,
	pub(super) class: Class,
	pub(super) actor: Actor,
	pub(super) target: Target,
	pub(super) description: String,
	pub(super) params: Value,
	pub(super) preview: Option<Preview>,
	pub(super) destructive: bool,
	pub(super) attempt_key: String,
	pub(super) undo_of: Option<String>,
	pub(super) decision_id: Option<String>,
	pub(super) approved_by: Option<Actor>,
	/// What it takes to change it back, read before the call.
	pub(super) snapshot: Option<Value>,
}

/// Proof that a row went into the ledger as dispatched and stands as `executing`: what the kernel
/// mints a permit from, bound to what the row names. Only [`dispatch`] makes one.
#[derive(Debug)]
pub(super) struct Admitted {
	service: String,
	playbook: String,
	target: Target,
}

impl Admitted {
	pub(super) fn service(&self) -> &str {
		&self.service
	}

	pub(super) fn playbook(&self) -> &str {
		&self.playbook
	}

	pub(super) const fn target(&self) -> &Target {
		&self.target
	}
}

fn json(value: &impl serde::Serialize) -> Result<String, DbError> {
	serde_json::to_string(value)
		.map_err(|error| DbError::Task(format!("cannot write JSON: {error}")))
}

/// Writes `row` with `status`, which is not `pending`: a row that will not be sent.
pub(super) fn insert(
	connection: &Connection,
	row: &NewRow,
	status: Status,
	reason: Option<&str>,
	result: Option<&str>,
	now: i64,
) -> Result<(), DbError> {
	write_row(connection, row, status, false, reason, result, now)
}

fn write_row(
	connection: &Connection,
	row: &NewRow,
	status: Status,
	dispatched: bool,
	reason: Option<&str>,
	result: Option<&str>,
	now: i64,
) -> Result<(), DbError> {
	let done = !matches!(
		status,
		Status::Pending | Status::Executing | Status::NeedsReverify
	);
	let preview = row.preview.as_ref().map(json).transpose()?;
	let (approved_kind, approved_id) = row.approved_by.as_ref().map_or((None, None), |actor| {
		(Some(actor.kind.as_str()), actor.id.as_deref())
	});

	connection.execute(
		"INSERT INTO action_ledger (
			id, service, playbook, class, actor_kind, actor_id, target_kind, target_id,
			description, params_json, preview_json, destructive, status, guard_reason,
			attempt_key, undo_of, decision_id, approved_by_kind, approved_by_id, result,
			created_at, updated_at, completed_at, actor_principal, dispatched, undo_payload_json
		) VALUES (
			?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18,
			?19, ?20, ?21, ?21, ?22, ?23, ?24, ?25
		)",
		params![
			row.id,
			row.service,
			row.playbook,
			row.class.as_str(),
			row.actor.kind.as_str(),
			row.actor.id,
			row.target.kind,
			row.target.id,
			row.description,
			json(&row.params)?,
			preview,
			row.destructive,
			status.as_str(),
			reason,
			row.attempt_key,
			row.undo_of,
			row.decision_id,
			approved_kind,
			approved_id,
			result,
			now,
			done.then_some(now),
			row.actor.principal,
			dispatched,
			row.snapshot.as_ref().map(json).transpose()?,
		],
	)?;

	// Whatever became of an approved answer's run, the answer is settled with the row that
	// records it, so a restart after this commit never runs it again
	if let Some(decision) = &row.decision_id {
		super::decisions::mark_run(connection, decision, Some(&row.id))?;
	}

	Ok(())
}

/// Writes `row` as `pending` and dispatched, with the snapshot that changes it back, then moves it
/// to `executing`, all in the caller's transaction: once that commits, the row is on disk before
/// anything is sent, and a restart finds it and reads it back rather than sending it again.
pub(super) fn dispatch(
	connection: &Connection,
	row: &NewRow,
	now: i64,
) -> Result<Admitted, DbError> {
	write_row(connection, row, Status::Pending, true, None, None, now)?;

	if !transition(
		connection,
		&row.id,
		&[Status::Pending],
		Status::Executing,
		None,
		None,
		now,
	)? {
		return Err(DbError::Task(
			"the row the kernel admitted moved on in its own transaction".to_owned(),
		));
	}

	Ok(Admitted {
		service: row.service.clone(),
		playbook: row.playbook.clone(),
		target: row.target.clone(),
	})
}

/// Moves a row on from one of `from` to `to`; false when it was in none of them.
pub(super) fn transition(
	connection: &Connection,
	id: &str,
	from: &[Status],
	to: Status,
	reason: Option<&str>,
	result: Option<&str>,
	now: i64,
) -> Result<bool, DbError> {
	let done = !matches!(
		to,
		Status::Pending | Status::Executing | Status::NeedsReverify
	);
	let from: Vec<String> = from
		.iter()
		.map(|status| format!("'{}'", status.as_str()))
		.collect();
	let changed = connection.execute(
		&format!(
			"UPDATE action_ledger SET status = ?2,
				guard_reason = coalesce(?3, guard_reason), result = coalesce(?4, result),
				updated_at = ?5, completed_at = ?6
			WHERE id = ?1 AND status IN ({})",
			from.join(", ")
		),
		params![id, to.as_str(), reason, result, now, done.then_some(now)],
	)?;

	Ok(changed == 1)
}

pub(super) fn undo_payload(connection: &Connection, id: &str) -> Result<Option<Value>, DbError> {
	let payload: Option<Option<String>> = connection
		.query_row(
			"SELECT undo_payload_json FROM action_ledger WHERE id = ?1",
			[id],
			|row| row.get(0),
		)
		.optional()?;

	Ok(payload
		.flatten()
		.and_then(|text| serde_json::from_str(&text).ok()))
}

/// Whether the row `id` stands at `status`.
pub(super) fn is_status(
	connection: &Connection,
	id: &str,
	status: Status,
) -> Result<bool, DbError> {
	Ok(connection
		.query_row(
			"SELECT 1 FROM action_ledger WHERE id = ?1 AND status = ?2",
			params![id, status.as_str()],
			|_| Ok(()),
		)
		.optional()?
		.is_some())
}

/// Whether an undo of `id` is on its way or done.
pub(super) fn undo_in_flight(connection: &Connection, id: &str) -> Result<bool, DbError> {
	Ok(connection
		.query_row(
			"SELECT 1 FROM action_ledger WHERE undo_of = ?1
			AND status IN ('pending', 'executing', 'needs_reverify', 'succeeded')",
			[id],
			|_| Ok(()),
		)
		.optional()?
		.is_some())
}

/// Every row a restart interrupted, moved to `needs_reverify`.
pub(super) fn interrupted(connection: &Connection, now: i64) -> Result<Vec<String>, DbError> {
	let mut statement = connection.prepare(
		"UPDATE action_ledger SET status = 'needs_reverify', updated_at = ?1,
			result = 'Interrupted by a restart: it may have been applied'
		WHERE status IN ('pending', 'executing') RETURNING id",
	)?;
	let ids = statement
		.query_map([now], |row| row.get(0))?
		.collect::<Result<Vec<String>, _>>()?;

	Ok(ids)
}

const COLUMNS: &str = "id, service, playbook, class, actor_kind, actor_id, target_kind, target_id,
	description, params_json, preview_json, destructive, status, guard_reason, undo_payload_json,
	undo_of, decision_id, approved_by_kind, approved_by_id, result, created_at, updated_at,
	completed_at, actor_principal";

fn view(row: &Row<'_>) -> rusqlite::Result<ActionView> {
	let class: String = row.get(3)?;
	let actor_kind: String = row.get(4)?;
	let params: String = row.get(9)?;
	let preview: Option<String> = row.get(10)?;
	let status: String = row.get(12)?;
	let undo: Option<String> = row.get(14)?;
	let approved_kind: Option<String> = row.get(17)?;
	let status = Status::parse(&status).unwrap_or(Status::Failed);

	Ok(ActionView {
		id: row.get(0)?,
		service: row.get(1)?,
		playbook: row.get(2)?,
		class: Class::parse(&class).unwrap_or(Class::A3),
		actor: Actor {
			kind: ActorKind::parse(&actor_kind).unwrap_or(ActorKind::Playbook),
			id: row.get(5)?,
			principal: row.get(23)?,
		},
		target: Target {
			kind: row.get(6)?,
			id: row.get(7)?,
		},
		description: row.get(8)?,
		params: serde_json::from_str(&params).unwrap_or(Value::Null),
		preview: preview.and_then(|text| serde_json::from_str(&text).ok()),
		destructive: row.get(11)?,
		status,
		guard_reason: row.get(13)?,
		undoable: status == Status::Succeeded && undo.is_some(),
		// The kernel says, from the playbook: until then, as much as the action destroyed
		undo_destroys: row.get(11)?,
		undo_of: row.get(15)?,
		decision_id: row.get(16)?,
		approved_by: approved_kind
			.as_deref()
			.and_then(ActorKind::parse)
			.map(|kind| -> rusqlite::Result<Actor> {
				Ok(Actor {
					kind,
					id: row.get(18)?,
					principal: None,
				})
			})
			.transpose()?,
		result: row.get(19)?,
		created_at: row.get(20)?,
		updated_at: row.get(21)?,
		completed_at: row.get(22)?,
	})
}

/// What the ledger is listed by.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
	pub service: Option<String>,
	pub class: Option<Class>,
	pub status: Option<Status>,
	/// At most this many, newest first.
	pub limit: Option<u32>,
}

/// The longest list one read gives.
pub const MAX_LISTED: u32 = 500;

pub(super) fn list(connection: &Connection, filter: &Filter) -> Result<Vec<ActionView>, DbError> {
	let limit = filter.limit.unwrap_or(200).clamp(1, MAX_LISTED);
	let mut statement = connection.prepare(&format!(
		"SELECT {COLUMNS} FROM action_ledger
		WHERE (?1 IS NULL OR service = ?1) AND (?2 IS NULL OR class = ?2)
			AND (?3 IS NULL OR status = ?3)
		ORDER BY created_at DESC, rowid DESC LIMIT ?4"
	))?;
	let rows = statement
		.query_map(
			params![
				filter.service,
				filter.class.map(Class::as_str),
				filter.status.map(Status::as_str),
				limit
			],
			view,
		)?
		.collect::<Result<Vec<_>, _>>()?;

	Ok(rows)
}

pub(super) fn get(connection: &Connection, id: &str) -> Result<Option<ActionView>, DbError> {
	Ok(connection
		.query_row(
			&format!("SELECT {COLUMNS} FROM action_ledger WHERE id = ?1"),
			[id],
			view,
		)
		.optional()?)
}

pub(super) fn needing_reverify(connection: &Connection) -> Result<Vec<ActionView>, DbError> {
	let mut statement = connection.prepare(&format!(
		"SELECT {COLUMNS} FROM action_ledger WHERE status = 'needs_reverify' ORDER BY created_at"
	))?;
	let rows = statement
		.query_map([], view)?
		.collect::<Result<Vec<_>, _>>()?;

	Ok(rows)
}
