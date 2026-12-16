//! The release playbooks' tables: aliases, dead ends, the stopgap ledger, forced grabs and the
//! advice of the last pass. Every statement touches `healer_*` tables only.

use octarr_core::db::rusqlite::{self, OptionalExtension as _, params};
use octarr_core::db::{DbError, ServiceDatabase};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

/// One alias of a series.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-releases.ts"))]
pub struct AliasRow {
	pub app: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub series_id: i64,
	pub title: String,
	/// `owner` or `learned`.
	pub source: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub added_at: i64,
	pub added_by: Option<String>,
}

/// One release a dead end's last search offered, as the page shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-releases.ts"))]
pub struct OfferRow {
	pub guid: String,
	pub title: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub indexer_id: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub size: u64,
	pub seeders: Option<u32>,
	/// The profile rules it breaks, when only those turn it down.
	pub broken: Option<Vec<String>>,
	/// Every episode it holds, as the app mapped it.
	#[serde(default)]
	#[cfg_attr(feature = "ts", ts(type = "number[]"))]
	pub covers: Vec<i64>,
	/// Why it can't be grabbed for what the search covered, when it can't.
	#[serde(default)]
	pub out_of_scope: Option<String>,
	/// The other series of the same name its title also fits, in words, when it fits one: the
	/// owner settles which series it is, with an alias that names its year, before it is grabbed.
	#[serde(default)]
	pub collision: Option<String>,
}

/// An item for which no release passes the profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-releases.ts"))]
pub struct DeadEndRow {
	pub app: String,
	pub item: String,
	pub title: String,
	/// The language it was made in, as the app names it.
	pub original_language: Option<String>,
	/// Unix seconds.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub since: i64,
	/// Unix seconds of each search that found only rejected releases.
	#[cfg_attr(feature = "ts", ts(type = "number[]"))]
	pub searches: Vec<i64>,
	pub fill_now: bool,
	/// What the last pass did about it, in words.
	pub next: String,
	pub offers: Vec<OfferRow>,
	#[cfg_attr(feature = "ts", ts(type = "number[]"))]
	pub episodes: Vec<i64>,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub updated_at: i64,
}

/// One stopgap in the ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-releases.ts"))]
pub struct StopgapRow {
	pub key: String,
	pub app: String,
	pub item: String,
	pub release_title: String,
	/// The rules it broke: what an upgrade has to satisfy to retire it.
	pub broken: Vec<String>,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub grabbed_at: i64,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub checked_at: Option<i64>,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub retired_at: Option<i64>,
	pub action_id: Option<String>,
}

/// A forced grab waiting for, or past, its file check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-releases.ts"))]
pub struct ForcedGrabRow {
	pub action_id: String,
	pub app: String,
	pub item: String,
	#[cfg_attr(feature = "ts", ts(type = "number[]"))]
	pub episodes: Vec<i64>,
	pub original_language: Option<String>,
	pub runtime_minutes: Option<u32>,
	/// `waiting`, `verified`, `reopened` or `dropped`.
	pub state: String,
	pub reason: Option<String>,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub opened_at: i64,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub checked_at: Option<i64>,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub closed_at: Option<i64>,
	/// The grab, as the kernel's action carried it.
	#[serde(skip)]
	#[cfg_attr(feature = "ts", ts(skip))]
	pub write: Json,
}

/// Dead ends grouped by the rules that block them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-releases.ts"))]
pub struct AdviceRow {
	pub app: String,
	pub rules: Vec<String>,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub items: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub releases: i64,
	/// What to change in the profile, one line per rule.
	pub advice: Vec<String>,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub advised_at: i64,
}

fn text<T: Serialize>(value: &T) -> String {
	serde_json::to_string(value).unwrap_or_else(|_| "[]".to_owned())
}

fn parsed<T: for<'de> Deserialize<'de> + Default>(raw: &str) -> T {
	serde_json::from_str(raw).unwrap_or_default()
}

pub(crate) async fn aliases(db: &ServiceDatabase) -> Result<Vec<AliasRow>, DbError> {
	db.read(|connection| {
		let mut statement = connection.prepare(
			"SELECT app, series_id, title, source, added_at, added_by FROM healer_aliases
			ORDER BY app, series_id, title",
		)?;
		let rows = statement
			.query_map([], |row| {
				Ok(AliasRow {
					app: row.get(0)?,
					series_id: row.get(1)?,
					title: row.get(2)?,
					source: row.get(3)?,
					added_at: row.get(4)?,
					added_by: row.get(5)?,
				})
			})?
			.collect::<Result<Vec<_>, rusqlite::Error>>()?;
		Ok(rows)
	})
	.await
}

/// Adds an alias; false when it was there already.
pub(crate) async fn add_alias(db: &ServiceDatabase, row: AliasRow) -> Result<bool, DbError> {
	db.write(move |tx| {
		let added = tx.execute(
			"INSERT INTO healer_aliases (app, series_id, title, source, added_at, added_by)
			VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT DO NOTHING",
			params![
				row.app,
				row.series_id,
				row.title,
				row.source,
				row.added_at,
				row.added_by
			],
		)?;
		Ok(added > 0)
	})
	.await
}

/// Removes an alias; false when there was none.
pub(crate) async fn remove_alias(
	db: &ServiceDatabase,
	app: String,
	series_id: i64,
	title: String,
) -> Result<bool, DbError> {
	db.write(move |tx| {
		let removed = tx.execute(
			"DELETE FROM healer_aliases WHERE app = ?1 AND series_id = ?2 AND title = ?3",
			params![app, series_id, title],
		)?;
		Ok(removed > 0)
	})
	.await
}

const DEAD_END_COLUMNS: &str = "app, item, title, since, searches, fill_now, next, offers, \
	episodes, updated_at, original_language";

fn dead_end(row: &rusqlite::Row<'_>) -> rusqlite::Result<DeadEndRow> {
	Ok(DeadEndRow {
		app: row.get(0)?,
		item: row.get(1)?,
		title: row.get(2)?,
		since: row.get(3)?,
		searches: parsed(&row.get::<_, String>(4)?),
		fill_now: row.get::<_, i64>(5)? != 0,
		next: row.get(6)?,
		offers: parsed(&row.get::<_, String>(7)?),
		episodes: parsed(&row.get::<_, String>(8)?),
		updated_at: row.get(9)?,
		original_language: row.get(10)?,
	})
}

pub(crate) async fn dead_ends(db: &ServiceDatabase) -> Result<Vec<DeadEndRow>, DbError> {
	db.read(|connection| {
		let mut statement = connection.prepare(&format!(
			"SELECT {DEAD_END_COLUMNS} FROM healer_dead_ends ORDER BY since"
		))?;
		let rows = statement
			.query_map([], dead_end)?
			.collect::<Result<Vec<_>, rusqlite::Error>>()?;
		Ok(rows)
	})
	.await
}

pub(crate) async fn dead_end_of(
	db: &ServiceDatabase,
	app: String,
	item: String,
) -> Result<Option<DeadEndRow>, DbError> {
	db.read(move |connection| {
		Ok(connection
			.query_row(
				&format!(
					"SELECT {DEAD_END_COLUMNS} FROM healer_dead_ends WHERE app = ?1 AND item = ?2"
				),
				params![app, item],
				dead_end,
			)
			.optional()?)
	})
	.await
}

pub(crate) async fn save_dead_end(db: &ServiceDatabase, row: DeadEndRow) -> Result<(), DbError> {
	db.write(move |tx| {
		tx.execute(
			"INSERT INTO healer_dead_ends
			(app, item, title, since, searches, fill_now, next, offers, episodes, updated_at,
				original_language)
			VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
			ON CONFLICT (app, item) DO UPDATE SET title = excluded.title,
				since = excluded.since, searches = excluded.searches,
				fill_now = excluded.fill_now, next = excluded.next, offers = excluded.offers,
				episodes = excluded.episodes, updated_at = excluded.updated_at,
				original_language = excluded.original_language",
			params![
				row.app,
				row.item,
				row.title,
				row.since,
				text(&row.searches),
				i64::from(row.fill_now),
				row.next,
				text(&row.offers),
				text(&row.episodes),
				row.updated_at,
				row.original_language
			],
		)?;
		Ok(())
	})
	.await
}

/// Forgets the dead end of `item`: a release that passes the profile turned up, or it is no longer
/// wanted.
pub(crate) async fn clear_dead_end(
	db: &ServiceDatabase,
	app: String,
	item: String,
) -> Result<(), DbError> {
	db.write(move |tx| {
		tx.execute(
			"DELETE FROM healer_dead_ends WHERE app = ?1 AND item = ?2",
			params![app, item],
		)?;
		Ok(())
	})
	.await
}

/// Asks the next pass to fill `item` now; false when it is no dead end.
pub(crate) async fn fill_now(
	db: &ServiceDatabase,
	app: String,
	item: String,
) -> Result<bool, DbError> {
	db.write(move |tx| {
		let changed = tx.execute(
			"UPDATE healer_dead_ends SET fill_now = 1 WHERE app = ?1 AND item = ?2",
			params![app, item],
		)?;
		Ok(changed > 0)
	})
	.await
}

pub(crate) async fn add_stopgap(db: &ServiceDatabase, row: StopgapRow) -> Result<(), DbError> {
	db.write(move |tx| {
		tx.execute(
			"INSERT OR REPLACE INTO healer_stopgaps
			(key, app, item, release_title, broken, grabbed_at, checked_at, retired_at, action_id)
			VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
			params![
				row.key,
				row.app,
				row.item,
				row.release_title,
				text(&row.broken),
				row.grabbed_at,
				row.checked_at,
				row.retired_at,
				row.action_id
			],
		)?;
		Ok(())
	})
	.await
}

pub(crate) async fn stopgaps(db: &ServiceDatabase) -> Result<Vec<StopgapRow>, DbError> {
	db.read(|connection| {
		let mut statement = connection.prepare(
			"SELECT key, app, item, release_title, broken, grabbed_at, checked_at, retired_at,
				action_id
			FROM healer_stopgaps ORDER BY grabbed_at DESC",
		)?;
		let rows = statement
			.query_map([], |row| {
				Ok(StopgapRow {
					key: row.get(0)?,
					app: row.get(1)?,
					item: row.get(2)?,
					release_title: row.get(3)?,
					broken: parsed(&row.get::<_, String>(4)?),
					grabbed_at: row.get(5)?,
					checked_at: row.get(6)?,
					retired_at: row.get(7)?,
					action_id: row.get(8)?,
				})
			})?
			.collect::<Result<Vec<_>, rusqlite::Error>>()?;
		Ok(rows)
	})
	.await
}

/// Whether `item` has a grab of these playbooks still open: one is enough at a time.
pub(crate) async fn grab_open(
	db: &ServiceDatabase,
	app: String,
	item: String,
) -> Result<bool, DbError> {
	db.read(move |connection| {
		let open: i64 = connection.query_row(
			"SELECT COUNT(*) FROM healer_forced_grabs
			WHERE app = ?1 AND item = ?2 AND state IN ('waiting', 'reopened')",
			params![app, item],
			|row| row.get(0),
		)?;
		Ok(open > 0)
	})
	.await
}

pub(crate) async fn add_forced_grab(
	db: &ServiceDatabase,
	row: ForcedGrabRow,
) -> Result<(), DbError> {
	db.write(move |tx| {
		tx.execute(
			"INSERT OR IGNORE INTO healer_forced_grabs
			(action_id, app, item, episodes, original_language, runtime_minutes, write, state,
				reason, opened_at, checked_at, closed_at)
			VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
			params![
				row.action_id,
				row.app,
				row.item,
				text(&row.episodes),
				row.original_language,
				row.runtime_minutes,
				row.write.to_string(),
				row.state,
				row.reason,
				row.opened_at,
				row.checked_at,
				row.closed_at
			],
		)?;
		Ok(())
	})
	.await
}

pub(crate) async fn forced_grabs(db: &ServiceDatabase) -> Result<Vec<ForcedGrabRow>, DbError> {
	db.read(|connection| {
		let mut statement = connection.prepare(
			"SELECT action_id, app, item, episodes, original_language, runtime_minutes, write,
				state, reason, opened_at, checked_at, closed_at
			FROM healer_forced_grabs ORDER BY opened_at DESC",
		)?;
		let rows = statement
			.query_map([], |row| {
				Ok(ForcedGrabRow {
					action_id: row.get(0)?,
					app: row.get(1)?,
					item: row.get(2)?,
					episodes: parsed(&row.get::<_, String>(3)?),
					original_language: row.get(4)?,
					runtime_minutes: row.get(5)?,
					write: serde_json::from_str(&row.get::<_, String>(6)?).unwrap_or(Json::Null),
					state: row.get(7)?,
					reason: row.get(8)?,
					opened_at: row.get(9)?,
					checked_at: row.get(10)?,
					closed_at: row.get(11)?,
				})
			})?
			.collect::<Result<Vec<_>, rusqlite::Error>>()?;
		Ok(rows)
	})
	.await
}

/// Notes what a file check found: `closed` when the grab is done with, verified or dropped.
pub(crate) async fn set_forced_state(
	db: &ServiceDatabase,
	action_id: String,
	state: &'static str,
	reason: Option<String>,
	now: i64,
	closed: bool,
) -> Result<(), DbError> {
	db.write(move |tx| {
		tx.execute(
			"UPDATE healer_forced_grabs SET state = ?2, reason = ?3, checked_at = ?4,
				closed_at = CASE WHEN ?5 THEN ?4 ELSE NULL END
			WHERE action_id = ?1",
			params![action_id, state, reason, now, closed],
		)?;
		Ok(())
	})
	.await
}

pub(crate) async fn save_advice(db: &ServiceDatabase, rows: Vec<AdviceRow>) -> Result<(), DbError> {
	db.write(move |tx| {
		tx.execute("DELETE FROM healer_advice", [])?;
		for row in rows {
			tx.execute(
				"INSERT OR REPLACE INTO healer_advice
				(app, rules, items, releases, advice, advised_at)
				VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
				params![
					row.app,
					text(&row.rules),
					row.items,
					row.releases,
					text(&row.advice),
					row.advised_at
				],
			)?;
		}
		Ok(())
	})
	.await
}

pub(crate) async fn advice(db: &ServiceDatabase) -> Result<Vec<AdviceRow>, DbError> {
	db.read(|connection| {
		let mut statement = connection.prepare(
			"SELECT app, rules, items, releases, advice, advised_at FROM healer_advice
			ORDER BY items DESC, app",
		)?;
		let rows = statement
			.query_map([], |row| {
				Ok(AdviceRow {
					app: row.get(0)?,
					rules: parsed(&row.get::<_, String>(1)?),
					items: row.get(2)?,
					releases: row.get(3)?,
					advice: parsed(&row.get::<_, String>(4)?),
					advised_at: row.get(5)?,
				})
			})?
			.collect::<Result<Vec<_>, rusqlite::Error>>()?;
		Ok(rows)
	})
	.await
}
