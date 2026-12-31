//! The healer's tables: what a pass writes, and the clocks read back after a restart.
//!
//! Every statement here touches `healer_*` tables only, and only with data statements: the
//! head's authorizer holds a service to that, and a statement that reached further would fail
//! the whole transaction.

mod views;

use std::collections::{BTreeMap, BTreeSet, HashMap};

use octarr_core::db::rusqlite::{self, OptionalExtension as _, Transaction, params};
use octarr_core::db::{DbError, ServiceDatabase};
use octarr_tentacles::download::TransferState as ClientState;
use serde_json::json;
use sha2::{Digest as _, Sha256};

pub(crate) use views::series_progress;
pub use views::{library, overview, queue, summary};

use crate::observe::inspect::DownloadFacts;
use octarr_core::apps::Kind;

use crate::diagnose::Incident;
use crate::observe::model::{AppHealth, Library, LibraryApp, QueueRead, Reach};
use crate::observe::pass::{ItemMemory, Memory, PassOutcome, RowMemory, TransferMemory};
use crate::playbooks::repair::heal::{Carried, Holds};
use crate::state::{ItemKey, ItemState};

/// Passes kept on record.
const PASSES_KEPT: i64 = 500;

/// How long a resolved incident is kept: ninety days.
const RESOLVED_KEPT_MS: i64 = 90 * 24 * 60 * 60 * 1000;

/// The key an item is stored under.
#[must_use]
pub fn item_key(key: ItemKey) -> String {
	match key {
		ItemKey::Episode { series, episode } => format!("episode:{series}:{episode}"),
		ItemKey::Movie { movie } => format!("movie:{movie}"),
	}
}

/// The item a stored key names.
#[must_use]
pub fn parse_item_key(key: &str) -> Option<ItemKey> {
	let mut parts = key.split(':');

	match (parts.next()?, parts.next(), parts.next(), parts.next()) {
		("episode", Some(series), Some(episode), None) => Some(ItemKey::Episode {
			series: series.parse().ok()?,
			episode: episode.parse().ok()?,
		}),
		("movie", Some(movie), None, None) => Some(ItemKey::Movie {
			movie: movie.parse().ok()?,
		}),
		_ => None,
	}
}

fn state_named(name: &str) -> Option<ItemState> {
	ItemState::ALL
		.into_iter()
		.find(|state| state.as_str() == name)
}

const CLIENT_STATES: [ClientState; 12] = [
	ClientState::Queued,
	ClientState::Metadata,
	ClientState::Downloading,
	ClientState::Stalled,
	ClientState::Checking,
	ClientState::Moving,
	ClientState::Paused,
	ClientState::Seeding,
	ClientState::Completed,
	ClientState::Error,
	ClientState::MissingFiles,
	ClientState::Unknown,
];

/// The word a transfer state is stored under.
#[must_use]
pub const fn client_state(state: ClientState) -> &'static str {
	match state {
		ClientState::Queued => "queued",
		ClientState::Metadata => "metadata",
		ClientState::Downloading => "downloading",
		ClientState::Stalled => "stalled",
		ClientState::Checking => "checking",
		ClientState::Moving => "moving",
		ClientState::Paused => "paused",
		ClientState::Seeding => "seeding",
		ClientState::Completed => "completed",
		ClientState::Error => "error",
		ClientState::MissingFiles => "missing_files",
		ClientState::Unknown => "unknown",
	}
}

fn client_state_named(name: &str) -> ClientState {
	CLIENT_STATES
		.into_iter()
		.find(|state| client_state(*state) == name)
		.unwrap_or(ClientState::Unknown)
}

/// The clocks the last passes left, for the first pass after a restart.
#[expect(
	clippy::too_many_lines,
	reason = "One query per clock the passes keep, read in one transaction"
)]
pub async fn load_memory(db: &ServiceDatabase) -> Result<Memory, DbError> {
	db.read(|connection| {
		let mut memory = Memory::default();

		let mut items = connection.prepare(
			"SELECT key, state, first_seen_at, state_since, file_since, listed_since
			FROM healer_items",
		)?;
		let mut rows = items.query([])?;
		while let Some(row) = rows.next()? {
			let key: String = row.get(0)?;
			let Some(key) = parse_item_key(&key) else {
				continue;
			};
			let state: String = row.get(1)?;
			memory.items.insert(
				key,
				ItemMemory {
					first_seen_at: row.get(2)?,
					state: state_named(&state),
					state_since: row.get(3)?,
					file_since: row.get(4)?,
					listed_since: row.get(5)?,
				},
			);
		}
		drop(rows);
		drop(items);

		// The incidents still open, whole, so a first pass that cannot see their recovery
		// keeps them open
		let mut incidents =
			connection.prepare("SELECT body FROM healer_incidents WHERE resolved_at IS NULL")?;
		let found = incidents.query_map([], |row| row.get::<_, String>(0))?;
		for body in found {
			if let Ok(incident) = serde_json::from_str::<Incident>(&body?) {
				memory.incidents.push(incident);
			}
		}
		drop(incidents);

		let mut apps = connection.prepare("SELECT name, kind, reach, vpn FROM healer_apps")?;
		let found = apps.query_map([], |row| {
			Ok((
				row.get::<_, String>(0)?,
				row.get::<_, String>(1)?,
				row.get::<_, String>(2)?,
				row.get::<_, i64>(3)?,
			))
		})?;
		for one in found {
			let (name, kind, reach, vpn) = one?;
			if let (Some(kind), Some(reach)) = (Kind::parse(&kind), Reach::parse(&reach)) {
				memory.health.insert(
					name.clone(),
					AppHealth {
						name,
						kind,
						reach,
						vpn: vpn != 0,
					},
				);
			}
		}
		drop(apps);

		memory.with_file = connection
			.query_row(
				"SELECT with_file FROM healer_passes ORDER BY id DESC LIMIT 1",
				[],
				|row| row.get::<_, i64>(0),
			)
			.optional()?
			.map(|count| u64::try_from(count).unwrap_or(0));

		let mut queue =
			connection.prepare("SELECT app, id, first_seen_at, absent_reads FROM healer_queue")?;
		let found = queue.query_map([], |row| {
			Ok((
				(row.get::<_, String>(0)?, row.get::<_, i64>(1)?),
				RowMemory {
					first_seen_at: row.get(2)?,
					absent_reads: row.get(3)?,
				},
			))
		})?;
		for one in found {
			let (key, row) = one?;
			memory.rows.insert(key, row);
		}
		drop(queue);

		let mut transfers = connection.prepare(
			"SELECT client, id, state, first_seen_at, state_since, downloaded, last_progress_at,
				starved_since
			FROM healer_transfers",
		)?;
		let found = transfers.query_map([], |row| {
			Ok((
				(row.get::<_, String>(0)?, row.get::<_, String>(1)?),
				TransferMemory {
					state: client_state_named(&row.get::<_, String>(2)?),
					first_seen_at: row.get(3)?,
					state_since: row.get(4)?,
					downloaded: u64::try_from(row.get::<_, i64>(5)?).unwrap_or(0),
					last_progress_at: row.get(6)?,
					starved_since: row.get(7)?,
				},
			))
		})?;
		for one in found {
			let (key, transfer) = one?;
			memory.transfers.insert(key, transfer);
		}
		drop(transfers);

		Ok(memory)
	})
	.await
}

/// The wanted lists the last passes read, by app: the ids each app listed as wanted and
/// missing. An app whose list was never read is not in it.
pub async fn load_wanted(
	db: &ServiceDatabase,
) -> Result<BTreeMap<String, (BTreeSet<i64>, Option<i64>)>, DbError> {
	db.read(|connection| {
		let mut wanted: BTreeMap<String, (BTreeSet<i64>, Option<i64>)> = BTreeMap::new();
		let mut lists = connection.prepare("SELECT app, stale_since FROM healer_wanted_lists")?;
		let found = lists.query_map([], |row| {
			Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?))
		})?;
		for one in found {
			let (app, stale_since) = one?;
			wanted.insert(app, (BTreeSet::new(), stale_since));
		}
		drop(lists);

		let mut ids = connection.prepare("SELECT app, id FROM healer_wanted")?;
		let found = ids.query_map([], |row| {
			Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
		})?;
		for one in found {
			let (app, id) = one?;
			if let Some(entry) = wanted.get_mut(&app) {
				entry.0.insert(id);
			}
		}
		drop(ids);

		Ok(wanted)
	})
	.await
}

/// A hash of what an app's library holds, to tell whether it changed since it was written.
#[must_use]
pub fn inventory_hash(app: &LibraryApp) -> String {
	let mut hasher = Sha256::new();
	hasher.update(format!(
		"{:?}",
		(&app.series, &app.episodes, &app.movies, &app.files)
	));
	hasher
		.finalize()
		.iter()
		.fold(String::with_capacity(64), |mut text, byte| {
			use std::fmt::Write as _;
			let _ = write!(text, "{byte:02x}");
			text
		})
}

/// What a pass hands the store.
#[derive(Debug, Clone)]
pub struct Written<'a> {
	pub kind: &'static str,
	pub started_at: i64,
	pub finished_at: i64,
	pub requests: u64,
	pub outcome: &'a PassOutcome,
	/// The library the pass ran on: this pass's read, or the last one where none was due.
	pub library: &'a Library,
	/// Whether this pass read any library.
	pub library_read: bool,
	/// The queue and transfer lists the pass ran on.
	pub queue: &'a QueueRead,
	pub downloads: &'a HashMap<(String, String), DownloadFacts>,
}

/// Writes one pass. Whether any app's library changed since it was last written.
pub async fn save(db: &ServiceDatabase, written: Written<'_>) -> Result<bool, DbError> {
	let rows = Rows::of(&written);

	db.write(move |tx| rows.write(tx)).await
}

/// A pass flattened into rows, so the write owns everything it needs.
struct Rows {
	pass: [i64; 4],
	kind: &'static str,
	requests: i64,
	complete: bool,
	with_file: i64,
	/// Per app: since when its library, its queue or transfer list, and its wanted list are
	/// stale.
	stale: Vec<(String, [Option<i64>; 3])>,
	/// Every library app's wanted list: its kind, the ids when this pass read the list in full,
	/// and since when the list is stale.
	wanted: Vec<WantedRows>,
	/// The apps and clients whose rows stay as they are: stale, with no earlier read in their
	/// place.
	kept_libraries: BTreeSet<String>,
	kept_queues: BTreeSet<String>,
	kept_clients: BTreeSet<String>,
	/// The queues and clients whose lists are older reads.
	carried_queues: BTreeSet<String>,
	carried_clients: BTreeSet<String>,
	counts: crate::observe::pass::Counts,
	health: Vec<(String, String, String, bool)>,
	libraries: Vec<(LibraryApp, String)>,
	snapshots: Vec<(String, &'static str, String, String)>,
	seasons: Vec<(String, crate::observe::pass::SeasonOutcome)>,
	items: Vec<crate::observe::pass::ItemOutcome>,
	queue: Vec<crate::observe::pass::RowOutcome>,
	transfers: Vec<crate::observe::pass::TransferOutcome>,
	downloads: Vec<((String, String), DownloadFacts)>,
	incidents: Vec<crate::diagnose::Incident>,
	unknown: Vec<(String, String, String, i64)>,
	/// The clocks the pass leaves, for the columns that carry them over a restart.
	memory: HashMap<ItemKey, ItemMemory>,
}

fn count(value: u64) -> i64 {
	i64::try_from(value).unwrap_or(i64::MAX)
}

fn flag(value: bool) -> i64 {
	i64::from(value)
}

impl Rows {
	#[expect(
		clippy::too_many_lines,
		reason = "One row shape per table the pass writes, each a few lines"
	)]
	fn of(written: &Written<'_>) -> Self {
		let outcome = written.outcome;
		let now = outcome.now;

		Self {
			pass: [
				written.started_at,
				written.finished_at,
				written.finished_at.saturating_sub(written.started_at),
				now,
			],
			kind: written.kind,
			requests: count(written.requests),
			complete: outcome.complete,
			with_file: count(outcome.memory.with_file.unwrap_or(0)),
			stale: stale_of(written.library, written.queue),
			wanted: written
				.library
				.apps
				.iter()
				.map(|app| WantedRows {
					app: app.name.clone(),
					kind: if app.kind == Some(Kind::Radarr) {
						"movie"
					} else {
						"episode"
					},
					ids: app
						.wanted_missing
						.as_ref()
						.filter(|_| app.wanted_read)
						.map(|ids| ids.iter().copied().collect()),
					stale_since: app.wanted_stale_since,
				})
				.collect(),
			kept_libraries: written
				.library
				.apps
				.iter()
				.filter(|app| app.stale_since.is_some() && !app.carried)
				.map(|app| app.name.clone())
				.collect(),
			// Only a list this pass read in full replaces its rows
			kept_queues: written
				.queue
				.apps
				.iter()
				.filter(|app| app.stale_since.is_some() || app.carried)
				.map(|app| app.name.clone())
				.collect(),
			kept_clients: written
				.queue
				.clients
				.iter()
				.filter(|client| client.stale_since.is_some() || client.carried)
				.map(|client| client.name.clone())
				.collect(),
			carried_queues: written
				.queue
				.apps
				.iter()
				.filter(|app| app.carried)
				.map(|app| app.name.clone())
				.collect(),
			carried_clients: written
				.queue
				.clients
				.iter()
				.filter(|client| client.carried)
				.map(|client| client.name.clone())
				.collect(),
			counts: outcome.counts.clone(),
			health: outcome
				.health
				.iter()
				.map(|health| {
					(
						health.name.clone(),
						health.kind.as_str().to_owned(),
						health.reach.as_str().to_owned(),
						health.vpn,
					)
				})
				.collect(),
			// Only a library read in full this pass is written over the last one
			libraries: if written.library_read {
				written
					.library
					.apps
					.iter()
					.filter(|app| app.complete && !app.carried && app.stale_since.is_none())
					.map(|app| (app.clone(), inventory_hash(app)))
					.collect()
			} else {
				Vec::new()
			},
			snapshots: (if written.library_read {
				Some(written.library)
			} else {
				None
			})
			.map_or_default(|library| {
				library
					.settings
					.iter()
					.map(|snapshot| {
						let hash = Sha256::digest(snapshot.body.as_bytes())
							.iter()
							.take(16)
							.fold(String::new(), |mut text, byte| {
								use std::fmt::Write as _;
								let _ = write!(text, "{byte:02x}");
								text
							});
						(
							snapshot.app.clone(),
							snapshot.name,
							snapshot.body.clone(),
							hash,
						)
					})
					.collect()
			}),
			seasons: outcome
				.seasons
				.iter()
				.flat_map(|(app, seasons)| seasons.iter().map(|season| (app.clone(), *season)))
				.collect(),
			items: outcome.items.clone(),
			queue: outcome.rows.clone(),
			transfers: outcome.transfers.clone(),
			downloads: written
				.downloads
				.iter()
				.map(|(key, facts)| (key.clone(), facts.clone()))
				.collect(),
			incidents: outcome.incidents.clone(),
			memory: outcome.memory.items.clone(),
			unknown: outcome
				.unknown
				.iter()
				.map(|sighting| {
					(
						sighting.source.as_str().to_owned(),
						sighting.fingerprint.to_string(),
						sighting.local_skeleton().to_owned(),
						i64::try_from(sighting.count).unwrap_or(i64::MAX),
					)
				})
				.collect(),
		}
	}

	fn memory_of(&self, key: ItemKey) -> Option<&ItemMemory> {
		self.memory.get(&key)
	}

	#[expect(
		clippy::too_many_lines,
		reason = "One transaction in the order the tables depend on each other"
	)]
	fn write(self, tx: &Transaction<'_>) -> Result<bool, DbError> {
		let [started_at, finished_at, duration, now] = self.pass;
		let counts = &self.counts;

		tx.execute(
			"INSERT INTO healer_passes (kind, started_at, finished_at, duration_ms, complete,
				changed, items, missing, overdue, unexplained, not_covered, incidents_open,
				unknown_messages, queue_rows, ghosts, unknown_series, transfers, requests,
				with_file, stale_sources, requests_approved, requests_unmatched)
			VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
				?18, ?19, ?20, ?21)",
			params![
				self.kind,
				started_at,
				finished_at,
				duration,
				flag(self.complete),
				count(counts.items),
				count(counts.missing),
				count(counts.overdue),
				count(counts.unexplained),
				count(counts.not_covered),
				count(counts.incidents_open),
				count(counts.unknown_messages),
				count(counts.queue_rows),
				count(counts.ghosts),
				count(counts.unknown_series),
				count(counts.transfers),
				self.requests,
				self.with_file,
				count(counts.stale_sources),
				count(counts.requests),
				count(counts.requests_unmatched),
			],
		)?;
		let pass_id = tx.last_insert_rowid();
		tx.execute(
			"DELETE FROM healer_passes WHERE id <= ?1",
			[pass_id.saturating_sub(PASSES_KEPT)],
		)?;

		for (name, kind, reach, vpn) in &self.health {
			let ok = reach == "up";
			tx.execute(
				"INSERT INTO healer_apps (name, kind, reach, vpn, last_ok_at, last_error_at,
					observed_at)
				VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
				ON CONFLICT (name) DO UPDATE SET kind = excluded.kind, reach = excluded.reach,
					vpn = excluded.vpn,
					last_ok_at = coalesce(excluded.last_ok_at, healer_apps.last_ok_at),
					last_error_at = coalesce(excluded.last_error_at, healer_apps.last_error_at),
					observed_at = excluded.observed_at",
				params![
					name,
					kind,
					reach,
					flag(*vpn),
					ok.then_some(now),
					(!ok).then_some(now),
					now,
				],
			)?;
		}
		let names: BTreeSet<&str> = self.health.iter().map(|(name, ..)| name.as_str()).collect();
		let gone: Vec<String> = {
			let mut statement = tx.prepare("SELECT name FROM healer_apps")?;
			let found = statement.query_map([], |row| row.get::<_, String>(0))?;
			found
				.filter_map(Result::ok)
				.filter(|name| !names.contains(name.as_str()))
				.collect()
		};
		for name in gone {
			tx.execute("DELETE FROM healer_apps WHERE name = ?1", [&name])?;
		}
		for (name, [library, queue, wanted]) in &self.stale {
			tx.execute(
				"UPDATE healer_apps SET library_stale_since = ?2, queue_stale_since = ?3,
					wanted_stale_since = ?4
				WHERE name = ?1",
				params![name, library, queue, wanted],
			)?;
		}

		write_wanted(tx, &self.wanted, now_of(&self.pass))?;

		let mut changed = false;
		for (app, hash) in &self.libraries {
			let before: Option<Option<String>> = tx
				.query_row(
					"SELECT inventory_hash FROM healer_apps WHERE name = ?1",
					[&app.name],
					|row| row.get(0),
				)
				.optional()?;
			if before.flatten().as_deref() == Some(hash.as_str()) {
				continue;
			}
			changed = true;
			write_library(tx, app)?;
			tx.execute(
				"UPDATE healer_apps SET inventory_hash = ?2 WHERE name = ?1",
				params![app.name, hash],
			)?;
		}
		if changed {
			tx.execute(
				"UPDATE healer_passes SET changed = 1 WHERE id = ?1",
				[pass_id],
			)?;
		}

		for (app, name, body, hash) in &self.snapshots {
			tx.execute(
				"INSERT INTO healer_settings_snapshots (app, name, body, hash, observed_at,
					changed_at)
				VALUES (?1, ?2, ?3, ?4, ?5, ?5)
				ON CONFLICT (app, name) DO UPDATE SET body = excluded.body,
					observed_at = excluded.observed_at,
					changed_at = CASE WHEN healer_settings_snapshots.hash = excluded.hash
						THEN healer_settings_snapshots.changed_at ELSE excluded.changed_at END,
					hash = excluded.hash",
				params![app, name, body, hash, now],
			)?;
		}

		self.write_items(tx, now)?;
		self.write_queue(tx, now)?;
		self.write_incidents(tx, now)?;

		for (source, fingerprint, skeleton, seen) in &self.unknown {
			tx.execute(
				"INSERT INTO healer_unknown_messages (source, fingerprint, skeleton, seen,
					first_seen_at, last_seen_at)
				VALUES (?1, ?2, ?3, ?4, ?5, ?5)
				ON CONFLICT (source, fingerprint) DO UPDATE SET seen = seen + excluded.seen,
					skeleton = excluded.skeleton, last_seen_at = excluded.last_seen_at",
				params![source, fingerprint, skeleton, seen, now],
			)?;
		}

		Ok(changed)
	}

	fn write_items(&self, tx: &Transaction<'_>, now: i64) -> Result<(), DbError> {
		// The rows of an app that could not be read stay as its last complete read left them
		let kept = |app: &str| self.kept_libraries.contains(app);
		delete_unless(tx, "healer_seasons", "app", &self.kept_libraries)?;
		let mut season = tx.prepare(
			"INSERT OR REPLACE INTO healer_seasons (app, series_id, number, monitored, episodes,
				aired, present, missing, queued, not_covered, not_due, overdue)
			VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
		)?;
		for (app, one) in self.seasons.iter().filter(|(app, _)| !kept(app)) {
			season.execute(params![
				app,
				one.series_id,
				one.number,
				flag(one.monitored),
				one.episodes,
				one.aired,
				one.present,
				one.missing,
				one.queued,
				one.not_covered,
				one.not_due,
				one.overdue,
			])?;
		}
		drop(season);

		let written: BTreeSet<String> = self
			.items
			.iter()
			.filter(|one| !kept(&one.app))
			.map(|one| item_key(one.key))
			.collect();
		let gone: Vec<String> = {
			let mut statement = tx.prepare("SELECT key, app FROM healer_items")?;
			let found = statement.query_map([], |row| {
				Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
			})?;
			found
				.filter_map(Result::ok)
				.filter(|(key, app)| !kept(app) && !written.contains(key))
				.map(|(key, _)| key)
				.collect()
		};
		for key in gone {
			tx.execute("DELETE FROM healer_items WHERE key = ?1", [&key])?;
		}

		let mut item = tx.prepare(
			"INSERT INTO healer_items (key, kind, app, series_id, season, episode_id, movie_id,
				state, missing, wanted, overdue, cause, incident, explanation, due_at,
				deadline_at, first_seen_at, state_since, last_observed_at, last_progress_at,
				file_since, listed_since)
			VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
				?18, ?19, ?20, ?21, ?22)
			ON CONFLICT (key) DO UPDATE SET kind = excluded.kind, app = excluded.app,
				series_id = excluded.series_id, season = excluded.season,
				episode_id = excluded.episode_id, movie_id = excluded.movie_id,
				state = excluded.state, missing = excluded.missing, wanted = excluded.wanted,
				overdue = excluded.overdue, cause = excluded.cause, incident = excluded.incident,
				explanation = excluded.explanation, due_at = excluded.due_at,
				deadline_at = excluded.deadline_at, first_seen_at = excluded.first_seen_at,
				state_since = excluded.state_since,
				last_observed_at = max(healer_items.last_observed_at, excluded.last_observed_at),
				last_progress_at = excluded.last_progress_at, file_since = excluded.file_since,
				listed_since = excluded.listed_since",
		)?;
		for one in self.items.iter().filter(|one| !kept(&one.app)) {
			let memory = self.memory_of(one.key);
			item.execute(params![
				item_key(one.key),
				if one.movie_id.is_some() {
					"movie"
				} else {
					"episode"
				},
				one.app,
				one.series_id,
				one.season,
				one.episode_id,
				one.movie_id,
				one.state.map_or("unmonitored", ItemState::as_str),
				flag(one.missing),
				one.wanted.map(flag),
				flag(one.overdue),
				one.cause.map(crate::cause::Cause::id),
				one.incident,
				one.explanation,
				one.due_at,
				one.deadline_at,
				one.first_seen_at,
				one.state_since,
				// An item seen only in an older read was not observed now
				if one.observed { now } else { 0 },
				one.last_progress_at,
				memory.and_then(|memory| memory.file_since),
				memory.and_then(|memory| memory.listed_since),
			])?;
		}

		Ok(())
	}

	#[expect(
		clippy::too_many_lines,
		reason = "The queue rows and the transfers they join are written together"
	)]
	fn write_queue(&self, tx: &Transaction<'_>, now: i64) -> Result<(), DbError> {
		// Only a list read in full this pass replaces its rows. One that could not be read keeps
		// its rows as they were; one this pass did not ask for again, or carried from an older
		// complete read, keeps them too, with what this pass made of them updated
		delete_unless(tx, "healer_queue", "app", &self.kept_queues)?;
		let mut queue = tx.prepare(
			"INSERT OR REPLACE INTO healer_queue (app, id, kind, series_id, episode_id, movie_id,
				season, title, status, tracked_status, tracked_state, download_id, protocol,
				client_name, size, sizeleft, messages, added_at, first_seen_at, last_observed_at,
				transfer_client, transfer_id, link, absent_reads, cause)
			VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
				?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25)",
		)?;
		let mut refresh = tx.prepare(
			"UPDATE healer_queue SET transfer_client = ?3, transfer_id = ?4, link = ?5,
				absent_reads = ?6, cause = ?7
			WHERE app = ?1 AND id = ?2",
		)?;
		for one in &self.queue {
			let (client, transfer) = one
				.row
				.transfer
				.clone()
				.map_or((None, None), |(client, id)| (Some(client), Some(id)));
			if self.carried_queues.contains(&one.row.app) {
				// An older read's rows stay as they were read; only what this pass made of them
				// changes
				refresh.execute(params![
					one.row.app,
					one.row.record.id,
					client,
					transfer,
					one.row.link.as_str(),
					one.row.absent_reads,
					one.cause.map(crate::cause::Cause::id),
				])?;
				continue;
			}
			if self.kept_queues.contains(&one.row.app) {
				continue;
			}
			let seen = now;
			let record = &one.row.record;
			let kind = if record.episode_id.is_some() {
				"episode"
			} else if record.movie_id.is_some() {
				"movie"
			} else {
				"unknown"
			};
			queue.execute(params![
				one.row.app,
				record.id,
				kind,
				record.series_id,
				record.episode_id,
				record.movie_id,
				record.season,
				record.title,
				record.status,
				record.tracked_status,
				record.tracked_state,
				record.download_id,
				record.protocol,
				record.client_name,
				count(record.size),
				count(record.sizeleft),
				json!(record.messages).to_string(),
				record.added_at,
				one.first_seen_at,
				seen,
				client,
				transfer,
				one.row.link.as_str(),
				one.row.absent_reads,
				one.cause.map(crate::cause::Cause::id),
			])?;
		}
		drop(queue);
		drop(refresh);

		delete_unless(tx, "healer_transfers", "client", &self.kept_clients)?;
		let mut transfer = tx.prepare(
			"INSERT OR REPLACE INTO healer_transfers (client, id, name, state, progress_permille,
				size, downloaded, seeds, save_path, category, added_at, completed_at,
				first_seen_at, last_observed_at, last_progress_at, state_since, starved_since,
				joined)
			VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
				?18)",
		)?;
		let mut refresh = tx.prepare(
			"UPDATE healer_transfers SET last_progress_at = ?3, state_since = ?4,
				starved_since = ?5, joined = ?6
			WHERE client = ?1 AND id = ?2",
		)?;
		for one in &self.transfers {
			let record = &one.record;
			if self.carried_clients.contains(&one.client) {
				refresh.execute(params![
					one.client,
					record.id,
					one.memory.last_progress_at,
					one.memory.state_since,
					one.memory.starved_since,
					flag(one.joined),
				])?;
				continue;
			}
			if self.kept_clients.contains(&one.client) {
				continue;
			}
			let seen = now;
			transfer.execute(params![
				one.client,
				record.id,
				record.name,
				client_state(record.state),
				record.progress_permille,
				count(record.size),
				count(record.downloaded),
				record.seeds,
				record.save_path,
				record.category,
				record.added_at,
				record.completed_at,
				one.memory.first_seen_at,
				seen,
				one.memory.last_progress_at,
				one.memory.state_since,
				one.memory.starved_since,
				flag(one.joined),
			])?;
		}
		drop(transfer);
		drop(refresh);

		delete_unless(tx, "healer_download_files", "client", &self.kept_clients)?;
		let mut file = tx.prepare(
			"INSERT OR REPLACE INTO healer_download_files (client, transfer_id, path, size, links, content,
				verdict, duration_ms, truncated, observed_at)
			VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
		)?;
		for ((client, id), facts) in self.downloads.iter().filter(|((client, _), _)| {
			!self.kept_clients.contains(client) || self.carried_clients.contains(client)
		}) {
			for one in &facts.files {
				file.execute(params![
					client,
					id,
					one.path,
					count(one.size),
					count(one.links),
					one.content,
					one.verdict,
					one.duration_ms,
					flag(one.truncated),
					now,
				])?;
			}
		}

		Ok(())
	}

	fn write_incidents(&self, tx: &Transaction<'_>, now: i64) -> Result<(), DbError> {
		let mut active = BTreeSet::new();

		for incident in &self.incidents {
			let key = incident.key.to_string();
			let resolved = incident.resolved_at.map(|at| at.as_unix_seconds() * 1000);
			if resolved.is_none() {
				active.insert(key.clone());
			}
			let evidence: Vec<String> = incident.evidence.iter().map(ToString::to_string).collect();
			let proposal = json!({
				"playbook": incident.proposal.playbook,
				"class": incident.proposal.class.as_str(),
				"summary": incident.proposal.summary,
				"oneTap": incident.proposal.one_tap,
			});
			let body = serde_json::to_string(incident)
				.map_err(|error| DbError::Task(format!("an incident did not encode: {error}")))?;
			tx.execute(
				"INSERT INTO healer_incidents (key, cause, state, priority, items, scope,
					evidence, proposal, opened_at, since, last_seen_at, resolved_at, body)
				VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
				ON CONFLICT (key) DO UPDATE SET cause = excluded.cause, state = excluded.state,
					priority = excluded.priority, items = excluded.items, scope = excluded.scope,
					evidence = excluded.evidence, proposal = excluded.proposal,
					body = excluded.body,
					opened_at = CASE WHEN healer_incidents.resolved_at IS NULL
						THEN healer_incidents.opened_at ELSE excluded.opened_at END,
					since = min(excluded.since, CASE WHEN healer_incidents.resolved_at IS NULL
						THEN healer_incidents.since ELSE excluded.since END),
					last_seen_at = excluded.last_seen_at, resolved_at = excluded.resolved_at",
				params![
					key,
					incident.cause.id(),
					incident.state.as_str(),
					format!("{:?}", incident.priority).to_lowercase(),
					count(u64::try_from(incident.items.len()).unwrap_or(u64::MAX)),
					incident.key.describe(),
					json!(evidence).to_string(),
					proposal.to_string(),
					incident.opened_at.as_unix_seconds() * 1000,
					incident.since.as_unix_seconds() * 1000,
					incident.last_seen_at.as_unix_seconds() * 1000,
					resolved,
					body,
				],
			)?;
		}

		// An incident on record that this pass no longer holds is over, but only a pass that
		// read everything in full can say so: a partial one may simply not have seen it
		let open: Vec<String> = if self.complete {
			let mut statement =
				tx.prepare("SELECT key FROM healer_incidents WHERE resolved_at IS NULL")?;
			let found = statement.query_map([], |row| row.get::<_, String>(0))?;
			found.filter_map(Result::ok).collect()
		} else {
			Vec::new()
		};
		for key in open.iter().filter(|key| !active.contains(*key)) {
			tx.execute(
				"UPDATE healer_incidents SET resolved_at = ?2, state = 'resolved'
				WHERE key = ?1",
				params![key, now],
			)?;
		}
		tx.execute(
			"DELETE FROM healer_incidents WHERE resolved_at IS NOT NULL AND resolved_at < ?1",
			[now.saturating_sub(RESOLVED_KEPT_MS)],
		)?;

		Ok(())
	}
}

/// Deletes every row of `table` except those whose `column` is one of `kept`.
fn delete_unless(
	tx: &Transaction<'_>,
	table: &'static str,
	column: &'static str,
	kept: &BTreeSet<String>,
) -> Result<(), rusqlite::Error> {
	if kept.is_empty() {
		tx.execute(&format!("DELETE FROM {table}"), [])?;
		return Ok(());
	}
	let names: Vec<String> = {
		let mut statement = tx.prepare(&format!("SELECT DISTINCT {column} FROM {table}"))?;
		let found = statement.query_map([], |row| row.get::<_, String>(0))?;
		found.filter_map(Result::ok).collect()
	};
	for name in names.iter().filter(|name| !kept.contains(*name)) {
		tx.execute(&format!("DELETE FROM {table} WHERE {column} = ?1"), [name])?;
	}
	Ok(())
}

/// One app's wanted list as a pass leaves it.
struct WantedRows {
	app: String,
	kind: &'static str,
	/// The ids, when this pass read the list in full; otherwise the stored ones stay.
	ids: Option<Vec<i64>>,
	stale_since: Option<i64>,
}

const fn now_of(pass: &[i64; 4]) -> i64 {
	pass[3]
}

/// Each app's wanted list: replaced whole by a complete read, an empty one included, and
/// otherwise kept as the last complete read left it with only its staleness updated. The lists
/// of apps no longer read go.
fn write_wanted(tx: &Transaction<'_>, wanted: &[WantedRows], now: i64) -> Result<(), DbError> {
	for list in wanted {
		if let Some(ids) = &list.ids {
			tx.execute("DELETE FROM healer_wanted WHERE app = ?1", [&list.app])?;
			tx.execute(
				"INSERT INTO healer_wanted_lists (app, kind, read_at, stale_since)
				VALUES (?1, ?2, ?3, NULL)
				ON CONFLICT (app) DO UPDATE SET kind = excluded.kind, read_at = excluded.read_at,
					stale_since = NULL",
				params![list.app, list.kind, now],
			)?;
			let mut insert =
				tx.prepare_cached("INSERT INTO healer_wanted (app, id) VALUES (?1, ?2)")?;
			for id in ids {
				insert.execute(params![list.app, id])?;
			}
		} else {
			tx.execute(
				"UPDATE healer_wanted_lists SET stale_since = ?2 WHERE app = ?1",
				params![list.app, list.stale_since],
			)?;
		}
	}
	let names: BTreeSet<&str> = wanted.iter().map(|list| list.app.as_str()).collect();
	let gone: Vec<String> = {
		let mut statement = tx.prepare("SELECT app FROM healer_wanted_lists")?;
		let found = statement.query_map([], |row| row.get::<_, String>(0))?;
		found
			.filter_map(Result::ok)
			.filter(|app| !names.contains(app.as_str()))
			.collect()
	};
	for app in gone {
		tx.execute("DELETE FROM healer_wanted WHERE app = ?1", [&app])?;
		tx.execute("DELETE FROM healer_wanted_lists WHERE app = ?1", [&app])?;
	}
	Ok(())
}

/// Since when each app's library, queue or transfer list, and wanted list are stale.
fn stale_of(library: &Library, queue: &QueueRead) -> Vec<(String, [Option<i64>; 3])> {
	let mut stale: BTreeMap<String, [Option<i64>; 3]> = BTreeMap::new();
	for app in &library.apps {
		let entry = stale.entry(app.name.clone()).or_default();
		entry[0] = app.stale_since;
		entry[2] = app.wanted_stale_since;
	}
	for app in &queue.apps {
		stale.entry(app.name.clone()).or_default()[1] = app.stale_since;
	}
	for client in &queue.clients {
		stale.entry(client.name.clone()).or_default()[1] = client.stale_since;
	}
	stale.into_iter().collect()
}

fn write_library(tx: &Transaction<'_>, app: &LibraryApp) -> Result<(), rusqlite::Error> {
	for table in [
		"healer_series",
		"healer_episodes",
		"healer_movies",
		"healer_files",
	] {
		tx.execute(&format!("DELETE FROM {table} WHERE app = ?1"), [&app.name])?;
	}

	write_series(tx, app)?;

	let mut episode = tx.prepare(
		"INSERT INTO healer_episodes (app, id, series_id, season, number, title, air_date,
			monitored, has_file, file_id, last_search_at)
		VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
	)?;
	for one in &app.episodes {
		episode.execute(params![
			app.name,
			one.id,
			one.series_id,
			one.season,
			one.number,
			one.title,
			one.air_date,
			flag(one.monitored),
			flag(one.has_file),
			one.file_id,
			one.last_search_at,
		])?;
	}
	drop(episode);

	let mut movie = tx.prepare(
		"INSERT INTO healer_movies (app, id, item_movie, title, year, tmdb_id, monitored,
			has_file, file_id, minimum_availability, in_cinemas, digital_release,
			physical_release, path, last_search_at)
		VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
	)?;
	for one in &app.movies {
		movie.execute(params![
			app.name,
			one.id,
			count(crate::observe::model::item_id(app.instance, one.id)),
			one.title,
			one.year,
			one.tmdb_id,
			flag(one.monitored),
			flag(one.has_file),
			one.file_id,
			format!("{:?}", one.minimum_availability).to_lowercase(),
			one.in_cinemas,
			one.digital_release,
			one.physical_release,
			one.path,
			one.last_search_at,
		])?;
	}
	drop(movie);

	let mut file = tx.prepare(
		"INSERT INTO healer_files (app, kind, id, owner_id, path, size, quality, cutoff_unmet,
			video_codec, audio_codec, audio_languages, subtitles, resolution, run_time)
		VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
	)?;
	for one in &app.files {
		let media = one.media.clone().unwrap_or_default();
		file.execute(params![
			app.name,
			one.kind.as_str(),
			one.id,
			one.owner_id,
			one.path,
			one.size,
			one.quality,
			flag(one.cutoff_unmet),
			media.video_codec,
			media.audio_codec,
			media.audio_languages,
			media.subtitles,
			media.resolution,
			media.run_time,
		])?;
	}

	Ok(())
}

/// The holds the playbooks kept, for the first heal run after a restart. A row that no longer
/// reads is left out rather than failing the rest.
pub async fn load_holds(db: &ServiceDatabase) -> Result<Holds, DbError> {
	db.read(|connection| {
		let mut holds = Holds::default();
		let mut transfers =
			connection.prepare("SELECT client, transfer_id, title, removed FROM healer_holds")?;
		let mut rows = transfers.query([])?;
		while let Some(row) = rows.next()? {
			let removed: i64 = row.get(3)?;
			holds.0.insert(
				(row.get(0)?, row.get(1)?),
				Carried {
					title: row.get(2)?,
					items: Vec::new(),
					removed: removed != 0,
				},
			);
		}

		let mut items =
			connection.prepare("SELECT client, transfer_id, app, item FROM healer_held_items")?;
		let mut rows = items.query([])?;
		while let Some(row) = rows.next()? {
			let key: String = row.get(3)?;
			let Some(key) = parse_item_key(&key) else {
				continue;
			};
			if let Some(carried) = holds.0.get_mut(&(row.get(0)?, row.get(1)?)) {
				carried.items.push((row.get(2)?, key));
			}
		}

		Ok::<_, DbError>(holds)
	})
	.await
}

/// Writes the holds the playbooks keep in place of the last.
pub async fn save_holds(db: &ServiceDatabase, holds: Holds) -> Result<(), DbError> {
	db.write(move |tx| {
		tx.execute("DELETE FROM healer_held_items", [])?;
		tx.execute("DELETE FROM healer_holds", [])?;
		let mut transfer = tx.prepare(
			"INSERT INTO healer_holds (client, transfer_id, title, removed) VALUES (?1, ?2, ?3, ?4)",
		)?;
		let mut item = tx.prepare(
			"INSERT OR IGNORE INTO healer_held_items (client, transfer_id, app, item)
			VALUES (?1, ?2, ?3, ?4)",
		)?;
		for ((client, id), carried) in &holds.0 {
			transfer.execute(params![client, id, carried.title, flag(carried.removed)])?;
			for (app, key) in &carried.items {
				item.execute(params![client, id, app, item_key(*key)])?;
			}
		}

		Ok::<_, DbError>(())
	})
	.await
}

/// Counts a webhook call for `app`: taken, or turned away.
pub async fn webhook(
	db: &ServiceDatabase,
	app: String,
	taken: bool,
	event: Option<String>,
	now: i64,
) -> Result<(), DbError> {
	db.write(move |tx| {
		tx.execute(
			"INSERT INTO healer_webhooks (app, received, refused, last_event, last_at)
			VALUES (?1, ?2, ?3, ?4, ?5)
			ON CONFLICT (app) DO UPDATE SET received = received + excluded.received,
				refused = refused + excluded.refused,
				last_event = coalesce(excluded.last_event, healer_webhooks.last_event),
				last_at = excluded.last_at",
			params![app, flag(taken), flag(!taken), event, now],
		)?;
		Ok::<_, DbError>(())
	})
	.await
}

fn write_series(tx: &Transaction<'_>, app: &LibraryApp) -> Result<(), rusqlite::Error> {
	let mut series = tx.prepare(
		"INSERT INTO healer_series (app, id, item_series, title, monitored, tvdb_id, path,
			runtime_minutes, quality_profile_id, airing, series_type)
		VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
	)?;
	for one in &app.series {
		series.execute(params![
			app.name,
			one.id,
			count(crate::observe::model::item_id(app.instance, one.id)),
			one.title,
			flag(one.monitored),
			one.tvdb_id,
			one.path,
			one.runtime_minutes,
			one.quality_profile_id,
			one.airing,
			one.series_type,
		])?;
	}
	drop(series);

	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn an_item_key_reads_back_as_it_was_written() {
		let keys = [
			ItemKey::Episode {
				series: 7,
				episode: 1 << 40 | 0xc,
			},
			ItemKey::Movie { movie: 3 },
		];

		for key in keys {
			assert_eq!(parse_item_key(&item_key(key)), Some(key));
		}
		assert_eq!(parse_item_key("episode:1"), None);
		assert_eq!(parse_item_key("movie:x"), None);
	}

	#[test]
	fn every_transfer_state_reads_back() {
		for state in CLIENT_STATES {
			assert_eq!(client_state_named(client_state(state)), state);
		}
	}
}
