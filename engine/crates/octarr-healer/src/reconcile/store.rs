//! The reconcilers' tables. Every statement touches `healer_*` tables only, and every object
//! written here was masked first.

use octarr_core::db::rusqlite::{self, OptionalExtension as _, params};
use octarr_core::db::{DbError, ServiceDatabase};
use serde::Serialize;
use serde_json::Value as Json;

use crate::desired::{Completeness, ObjectKey, ObjectKind, Snapshot};

use super::nodes::{json_of, stored_node};

/// One of the reconcilers' incidents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-runtime.ts"))]
pub struct RuntimeIncident {
	pub key: String,
	/// The cause's id in the failure catalogue.
	pub cause: String,
	pub summary: String,
	pub detail: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub opened_at: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub last_seen_at: i64,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub resolved_at: Option<i64>,
	/// How many passes saw it.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub seen: i64,
}

/// Opens the incident `key`, or notes it seen again: one row however often it is seen. True when
/// it was not open before.
pub(crate) async fn open_incident(
	db: &ServiceDatabase,
	key: &str,
	cause: &str,
	summary: &str,
	detail: &str,
	now: i64,
) -> Result<bool, DbError> {
	let (key, cause, summary, detail) = (
		key.to_owned(),
		cause.to_owned(),
		summary.to_owned(),
		detail.to_owned(),
	);
	db.write(move |tx| {
		let open: Option<Option<i64>> = tx
			.query_row(
				"SELECT resolved_at FROM healer_runtime_incidents WHERE key = ?1",
				[&key],
				|row| row.get(0),
			)
			.optional()?;
		match open {
			Some(None) => {
				tx.execute(
					"UPDATE healer_runtime_incidents SET last_seen_at = ?2, seen = seen + 1,
						summary = ?3, detail = ?4
					WHERE key = ?1",
					params![key, now, summary, detail],
				)?;
				Ok(false)
			}
			Some(Some(_)) => {
				tx.execute(
					"UPDATE healer_runtime_incidents SET opened_at = ?2, last_seen_at = ?2,
						resolved_at = NULL, seen = 1, summary = ?3, detail = ?4, cause = ?5
					WHERE key = ?1",
					params![key, now, summary, detail, cause],
				)?;
				Ok(true)
			}
			None => {
				tx.execute(
					"INSERT INTO healer_runtime_incidents
						(key, cause, summary, detail, opened_at, last_seen_at, resolved_at, seen)
					VALUES (?1, ?2, ?3, ?4, ?5, ?5, NULL, 1)",
					params![key, cause, summary, detail, now],
				)?;
				Ok(true)
			}
		}
	})
	.await
}

/// Resolves the incident `key` if it is open. True when it was.
pub(crate) async fn resolve_incident(
	db: &ServiceDatabase,
	key: &str,
	now: i64,
) -> Result<bool, DbError> {
	let key = key.to_owned();
	db.write(move |tx| {
		let changed = tx.execute(
			"UPDATE healer_runtime_incidents SET resolved_at = ?2
			WHERE key = ?1 AND resolved_at IS NULL",
			params![key, now],
		)?;
		Ok(changed > 0)
	})
	.await
}

/// Resolves every open incident whose key starts with `prefix` and is not in `keep`.
pub(crate) async fn resolve_others(
	db: &ServiceDatabase,
	prefix: &str,
	keep: Vec<String>,
	now: i64,
) -> Result<(), DbError> {
	let prefix = format!("{prefix}%");
	db.write(move |tx| {
		let open: Vec<String> = {
			let mut statement = tx.prepare(
				"SELECT key FROM healer_runtime_incidents
				WHERE resolved_at IS NULL AND key LIKE ?1",
			)?;
			statement
				.query_map([&prefix], |row| row.get(0))?
				.collect::<Result<_, _>>()?
		};
		for key in open.into_iter().filter(|key| !keep.contains(key)) {
			tx.execute(
				"UPDATE healer_runtime_incidents SET resolved_at = ?2 WHERE key = ?1",
				params![key, now],
			)?;
		}
		Ok(())
	})
	.await
}

/// The incidents, open ones first, newest first, at most `limit`.
pub(crate) async fn incidents(
	db: &ServiceDatabase,
	limit: u32,
) -> Result<Vec<RuntimeIncident>, DbError> {
	db.read(move |connection| {
		let mut statement = connection.prepare(
			"SELECT key, cause, summary, detail, opened_at, last_seen_at, resolved_at, seen
			FROM healer_runtime_incidents
			ORDER BY resolved_at IS NOT NULL, last_seen_at DESC LIMIT ?1",
		)?;
		let rows = statement
			.query_map([limit], |row| {
				Ok(RuntimeIncident {
					key: row.get(0)?,
					cause: row.get(1)?,
					summary: row.get(2)?,
					detail: row.get(3)?,
					opened_at: row.get(4)?,
					last_seen_at: row.get(5)?,
					resolved_at: row.get(6)?,
					seen: row.get(7)?,
				})
			})?
			.collect::<Result<_, _>>()?;
		Ok(rows)
	})
	.await
}

/// An app's version and contract as last checked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-runtime.ts"))]
pub struct ContractRow {
	pub app: String,
	pub kind: String,
	pub version: String,
	/// `ok` or `drift`.
	pub status: String,
	/// What differs, one line each.
	pub drift: Vec<String>,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub checked_at: i64,
}

pub(crate) async fn contracts(db: &ServiceDatabase) -> Result<Vec<ContractRow>, DbError> {
	db.read(|connection| {
		let mut statement = connection.prepare(
			"SELECT app, kind, version, status, drift, checked_at FROM healer_contracts
			ORDER BY app",
		)?;
		let rows = statement
			.query_map([], |row| {
				let drift: String = row.get(4)?;
				Ok(ContractRow {
					app: row.get(0)?,
					kind: row.get(1)?,
					version: row.get(2)?,
					status: row.get(3)?,
					drift: serde_json::from_str(&drift).unwrap_or_default(),
					checked_at: row.get(5)?,
				})
			})?
			.collect::<Result<_, _>>()?;
		Ok(rows)
	})
	.await
}

pub(crate) async fn save_contract(db: &ServiceDatabase, row: ContractRow) -> Result<(), DbError> {
	db.write(move |tx| {
		tx.execute(
			"INSERT INTO healer_contracts (app, kind, version, status, drift, checked_at)
			VALUES (?1, ?2, ?3, ?4, ?5, ?6)
			ON CONFLICT (app) DO UPDATE SET kind = excluded.kind, version = excluded.version,
				status = excluded.status, drift = excluded.drift, checked_at = excluded.checked_at",
			params![
				row.app,
				row.kind,
				row.version,
				row.status,
				Json::from(row.drift).to_string(),
				row.checked_at
			],
		)?;
		Ok(())
	})
	.await
}

/// The desired state as last loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DesiredRow {
	pub source: Option<String>,
	pub hash: Option<String>,
	pub assertions: Json,
	pub error: Option<String>,
	pub loaded_at: i64,
}

pub(crate) async fn save_desired(db: &ServiceDatabase, row: DesiredRow) -> Result<(), DbError> {
	db.write(move |tx| {
		tx.execute(
			"INSERT INTO healer_desired (id, source, hash, assertions, error, loaded_at)
			VALUES (1, ?1, ?2, ?3, ?4, ?5)
			ON CONFLICT (id) DO UPDATE SET source = excluded.source, hash = excluded.hash,
				assertions = excluded.assertions, error = excluded.error,
				loaded_at = excluded.loaded_at",
			params![
				row.source,
				row.hash,
				row.assertions.to_string(),
				row.error,
				row.loaded_at
			],
		)?;
		Ok(())
	})
	.await
}

pub(crate) async fn desired(db: &ServiceDatabase) -> Result<Option<DesiredRow>, DbError> {
	db.read(|connection| {
		Ok(connection
			.query_row(
				"SELECT source, hash, assertions, error, loaded_at FROM healer_desired WHERE id = 1",
				[],
				|row| {
					let assertions: String = row.get(2)?;
					Ok(DesiredRow {
						source: row.get(0)?,
						hash: row.get(1)?,
						assertions: serde_json::from_str(&assertions).unwrap_or(Json::Null),
						error: row.get(3)?,
						loaded_at: row.get(4)?,
					})
				},
			)
			.optional()?)
	})
	.await
}

/// One finding of the last evaluation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-runtime.ts"))]
pub struct DriftRow {
	pub cause: String,
	pub subject: String,
	pub key: String,
	/// The before-and-after line.
	pub diff: String,
	/// `enforce`, `recommend` or `escalate`.
	pub remedy: String,
	/// What octarr does or what only a person can, in words.
	pub detail: String,
	/// The kernel's ledger row of the enforcing action.
	pub action_id: Option<String>,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub evaluated_at: i64,
}

pub(crate) async fn save_drift(db: &ServiceDatabase, rows: Vec<DriftRow>) -> Result<(), DbError> {
	db.write(move |tx| {
		tx.execute("DELETE FROM healer_drift", [])?;
		for (position, row) in rows.into_iter().enumerate() {
			tx.execute(
				"INSERT INTO healer_drift
					(position, cause, subject, key, diff, remedy, detail, action_id, evaluated_at)
				VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
				params![
					i64::try_from(position).unwrap_or(i64::MAX),
					row.cause,
					row.subject,
					row.key,
					row.diff,
					row.remedy,
					row.detail,
					row.action_id,
					row.evaluated_at
				],
			)?;
		}
		Ok(())
	})
	.await
}

pub(crate) async fn drift(db: &ServiceDatabase) -> Result<Vec<DriftRow>, DbError> {
	db.read(|connection| {
		let mut statement = connection.prepare(
			"SELECT cause, subject, key, diff, remedy, detail, action_id, evaluated_at
			FROM healer_drift ORDER BY position",
		)?;
		let rows = statement
			.query_map([], |row| {
				Ok(DriftRow {
					cause: row.get(0)?,
					subject: row.get(1)?,
					key: row.get(2)?,
					diff: row.get(3)?,
					remedy: row.get(4)?,
					detail: row.get(5)?,
					action_id: row.get(6)?,
					evaluated_at: row.get(7)?,
				})
			})?
			.collect::<Result<_, _>>()?;
		Ok(rows)
	})
	.await
}

const KINDS: [ObjectKind; 6] = [
	ObjectKind::Indexer,
	ObjectKind::QualityProfile,
	ObjectKind::ReleaseProfile,
	ObjectKind::Tag,
	ObjectKind::ClientPreferences,
	ObjectKind::MediaManagement,
];

/// The kind an object is stored under.
pub(crate) fn kind_named(name: &str) -> Option<ObjectKind> {
	KINDS.into_iter().find(|kind| kind.as_str() == name)
}

const fn read_name(read: Completeness) -> &'static str {
	match read {
		Completeness::Complete => "complete",
		Completeness::Incomplete => "incomplete",
		Completeness::Failed => "failed",
	}
}

fn read_named(name: &str) -> Completeness {
	match name {
		"complete" => Completeness::Complete,
		"failed" => Completeness::Failed,
		_ => Completeness::Incomplete,
	}
}

/// The watched objects as last read, or `None` before the first read.
pub(crate) async fn load_snapshot(db: &ServiceDatabase) -> Result<Option<Snapshot>, DbError> {
	db.read(|connection| {
		let Some(revision) = connection
			.query_row(
				"SELECT revision FROM healer_watched_at WHERE id = 1",
				[],
				|row| row.get::<_, i64>(0),
			)
			.optional()?
		else {
			return Ok(None);
		};
		let mut snapshot = Snapshot::new(u64::try_from(revision).unwrap_or(0));
		{
			let mut statement =
				connection.prepare("SELECT app, kind, read FROM healer_watched_reads")?;
			let reads: Vec<(String, String, String)> = statement
				.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
				.collect::<Result<_, _>>()?;
			for (app, kind, read) in reads {
				if let Some(kind) = kind_named(&kind) {
					snapshot.record_read(app, kind, read_named(&read));
				}
			}
		}
		let mut statement =
			connection.prepare("SELECT app, kind, id, body, whole FROM healer_watched")?;
		let objects: Vec<(String, String, String, String, bool)> = statement
			.query_map([], |row| {
				Ok((
					row.get(0)?,
					row.get(1)?,
					row.get(2)?,
					row.get(3)?,
					row.get(4)?,
				))
			})?
			.collect::<Result<_, rusqlite::Error>>()?;
		for (app, kind, id, body, whole) in objects {
			let Some(kind) = kind_named(&kind) else {
				continue;
			};
			let Ok(body) = serde_json::from_str::<Json>(&body) else {
				continue;
			};
			let key = ObjectKey::new(app, kind, id);
			if whole {
				snapshot.insert(key, stored_node(&body));
			} else {
				snapshot.insert_partial(key, stored_node(&body));
			}
		}
		Ok(Some(snapshot))
	})
	.await
}

/// Keeps `snapshot` as the last read, with which objects were whole.
pub(crate) async fn save_snapshot(
	db: &ServiceDatabase,
	snapshot: &Snapshot,
	whole: &std::collections::BTreeSet<ObjectKey>,
	reads: Vec<(String, ObjectKind, Completeness)>,
) -> Result<(), DbError> {
	let revision = i64::try_from(snapshot.revision()).unwrap_or(i64::MAX);
	let objects: Vec<(String, String, String, String, bool)> = snapshot
		.iter()
		.map(|(key, object)| {
			(
				key.app.clone(),
				key.kind.as_str().to_owned(),
				key.id.clone(),
				json_of(object.node()).to_string(),
				whole.contains(key),
			)
		})
		.collect();
	db.write(move |tx| {
		tx.execute("DELETE FROM healer_watched", [])?;
		tx.execute("DELETE FROM healer_watched_reads", [])?;
		for (app, kind, read) in reads {
			tx.execute(
				"INSERT INTO healer_watched_reads (app, kind, read) VALUES (?1, ?2, ?3)",
				params![app, kind.as_str(), read_name(read)],
			)?;
		}
		for (app, kind, id, body, whole) in objects {
			tx.execute(
				"INSERT INTO healer_watched (app, kind, id, body, whole) VALUES (?1, ?2, ?3, ?4, ?5)",
				params![app, kind, id, body, whole],
			)?;
		}
		tx.execute(
			"INSERT INTO healer_watched_at (id, revision) VALUES (1, ?1)
			ON CONFLICT (id) DO UPDATE SET revision = excluded.revision",
			[revision],
		)?;
		Ok(())
	})
	.await
}

/// Notes an object the healer created itself.
pub(crate) async fn add_own_created(
	db: &ServiceDatabase,
	key: ObjectKey,
	revision: i64,
) -> Result<(), DbError> {
	db.write(move |tx| {
		tx.execute(
			"INSERT OR REPLACE INTO healer_own_created (app, kind, id, revision)
			VALUES (?1, ?2, ?3, ?4)",
			params![key.app, key.kind.as_str(), key.id, revision],
		)?;
		Ok(())
	})
	.await
}

pub(crate) async fn own_created(db: &ServiceDatabase) -> Result<Vec<(ObjectKey, i64)>, DbError> {
	db.read(|connection| {
		let mut statement =
			connection.prepare("SELECT app, kind, id, revision FROM healer_own_created")?;
		let rows: Vec<(String, String, String, i64)> = statement
			.query_map([], |row| {
				Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
			})?
			.collect::<Result<_, _>>()?;
		Ok(rows
			.into_iter()
			.filter_map(|(app, kind, id, revision)| {
				Some((ObjectKey::new(app, kind_named(&kind)?, id), revision))
			})
			.collect())
	})
	.await
}

/// One outside change as the log keeps it. Every object and field in it was masked.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-runtime.ts"))]
pub struct ChangeRow {
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub id: i64,
	pub app: String,
	pub object_kind: String,
	pub object_id: String,
	/// `added`, `deleted` or `modified`.
	pub change: String,
	/// The object before, masked.
	#[cfg_attr(feature = "ts", ts(type = "unknown"))]
	pub before: Option<Json>,
	/// The object after, masked.
	#[cfg_attr(feature = "ts", ts(type = "unknown"))]
	pub after: Option<Json>,
	/// Each changed field: its path, and its value before and after, masked.
	pub fields: Vec<FieldRow>,
	/// The offer to put it back, as the restore preview shows it.
	pub restore: RestoreRow,
	/// Whether it was told at once rather than in the digest.
	pub urgent: bool,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub detected_at: i64,
	/// The kernel's action that puts it back, once asked for.
	pub restore_action: Option<String>,
	/// How that action stands.
	pub restore_status: Option<String>,
}

/// One changed field, masked.
#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-runtime.ts"))]
pub struct FieldRow {
	pub path: String,
	#[cfg_attr(feature = "ts", ts(type = "unknown"))]
	pub before: Option<Json>,
	#[cfg_attr(feature = "ts", ts(type = "unknown"))]
	pub after: Option<Json>,
}

/// The offer to put an outside change back, as it is shown before anyone asks for it.
#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-runtime.ts"))]
pub struct RestoreRow {
	/// `recreate`, `revert`, `remove` or `unavailable`.
	pub kind: String,
	/// What it would write, masked: fields a person must enter again are left out of it.
	#[cfg_attr(feature = "ts", ts(type = "unknown"))]
	pub payload: Option<Json>,
	/// Fields only a person can put back: their old value was masked.
	pub reenter: Vec<String>,
	/// Why there is nothing to offer, when there is not.
	pub reason: Option<String>,
	/// Whether octarr can carry it out through the kernel.
	pub offered: bool,
}

pub(crate) async fn insert_changes(
	db: &ServiceDatabase,
	rows: Vec<ChangeRow>,
) -> Result<(), DbError> {
	db.write(move |tx| {
		for row in rows {
			tx.execute(
				"INSERT INTO healer_outside_changes (app, object_kind, object_id, change, before,
					after, fields, restore, urgent, detected_at, restore_action, restore_status)
				VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL, NULL)",
				params![
					row.app,
					row.object_kind,
					row.object_id,
					row.change,
					row.before.map(|json| json.to_string()),
					row.after.map(|json| json.to_string()),
					serde_json::to_string(&row.fields).unwrap_or_else(|_| "[]".to_owned()),
					serde_json::to_string(&row.restore).unwrap_or_else(|_| "{}".to_owned()),
					row.urgent,
					row.detected_at
				],
			)?;
		}
		Ok(())
	})
	.await
}

fn change_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ChangeRow> {
	let json = |text: Option<String>| text.and_then(|text| serde_json::from_str(&text).ok());
	let fields: String = row.get(7)?;
	let restore: String = row.get(8)?;
	Ok(ChangeRow {
		id: row.get(0)?,
		app: row.get(1)?,
		object_kind: row.get(2)?,
		object_id: row.get(3)?,
		change: row.get(4)?,
		before: json(row.get(5)?),
		after: json(row.get(6)?),
		fields: serde_json::from_str(&fields).unwrap_or_default(),
		restore: serde_json::from_str(&restore).unwrap_or(RestoreRow {
			kind: "unavailable".to_owned(),
			payload: None,
			reenter: Vec::new(),
			reason: Some("the offer could not be read back".to_owned()),
			offered: false,
		}),
		urgent: row.get(9)?,
		detected_at: row.get(10)?,
		restore_action: row.get(11)?,
		restore_status: row.get(12)?,
	})
}

const CHANGE_COLUMNS: &str = "id, app, object_kind, object_id, change, before, after, fields, \
	restore, urgent, detected_at, restore_action, restore_status";

pub(crate) async fn changes(db: &ServiceDatabase, limit: u32) -> Result<Vec<ChangeRow>, DbError> {
	db.read(move |connection| {
		let mut statement = connection.prepare(&format!(
			"SELECT {CHANGE_COLUMNS} FROM healer_outside_changes
			ORDER BY detected_at DESC, id DESC LIMIT ?1"
		))?;
		let rows = statement
			.query_map([limit], change_row)?
			.collect::<Result<_, _>>()?;
		Ok(rows)
	})
	.await
}

pub(crate) async fn change(db: &ServiceDatabase, id: i64) -> Result<Option<ChangeRow>, DbError> {
	db.read(move |connection| {
		Ok(connection
			.query_row(
				&format!("SELECT {CHANGE_COLUMNS} FROM healer_outside_changes WHERE id = ?1"),
				[id],
				change_row,
			)
			.optional()?)
	})
	.await
}

/// Moves a restore on from what was read, `from`, to where it settled: only while the row still
/// names `from`, so a later ask is never overwritten by an older read. Whether it moved.
pub(crate) async fn settle_restore(
	db: &ServiceDatabase,
	id: i64,
	from: Option<String>,
	action: Option<String>,
	status: String,
) -> Result<bool, DbError> {
	db.write(move |tx| {
		let changed = tx.execute(
			"UPDATE healer_outside_changes SET restore_action = ?3, restore_status = ?4
			WHERE id = ?1 AND restore_action IS ?2",
			params![id, from, action, status],
		)?;
		Ok(changed == 1)
	})
	.await
}

pub(crate) async fn set_restore(
	db: &ServiceDatabase,
	id: i64,
	action: Option<String>,
	status: String,
) -> Result<(), DbError> {
	db.write(move |tx| {
		tx.execute(
			"UPDATE healer_outside_changes SET restore_action = ?2, restore_status = ?3
			WHERE id = ?1",
			params![id, action, status],
		)?;
		Ok(())
	})
	.await
}
