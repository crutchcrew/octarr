//! The tables of the checks after import. Every statement touches `healer_*` tables only: the
//! library as the reconcile pass left it, and the outcome tables of `0003_outcomes.sql`.

use std::collections::{BTreeMap, BTreeSet};

use octarr_core::db::rusqlite::{self, OptionalExtension as _, params};
use octarr_core::db::{DbError, ServiceDatabase};

use super::web::{
	FileView, FindingView, Link, MergeView, MergesAnswer, OutcomesAnswer, RequestTimeline,
	SeriesRef, SpaceAnswer, SpaceCandidate, StageStamp, TimelineAnswer,
};

/// A file the arr has on record, as the reconcile pass stored it, with the item it is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArrFile {
	pub app: String,
	/// `episode` or `movie`.
	pub kind: String,
	/// The episode's or the movie's id in the arr.
	pub owner_id: u64,
	pub series_id: Option<u64>,
	pub file_id: u64,
	pub path: String,
	pub size: u64,
	pub audio_languages: Option<String>,
	pub subtitles: Option<String>,
	pub run_time: Option<String>,
	/// The title's own runtime, in minutes, when the arr gives one.
	pub runtime_minutes: Option<u64>,
	pub title: String,
	/// For an episode: its season and number.
	pub number: Option<(u32, u32)>,
	/// The provider ids of the series or the movie: TVDB for a series, TMDB for a movie.
	pub tvdb_id: Option<i64>,
	pub tmdb_id: Option<i64>,
}

/// What the outcome checks remember of one item's file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeenFile {
	pub app: String,
	pub kind: String,
	pub owner_id: u64,
	pub series_id: Option<u64>,
	pub file_id: u64,
	pub path: String,
	pub imported_at: i64,
	pub replaced: Option<String>,
	pub flags: Option<String>,
	pub checked_at: Option<i64>,
	pub in_library_at: Option<i64>,
	pub complete_at: Option<i64>,
	pub hook_status: Option<String>,
	pub hook_at: Option<i64>,
	/// The downloads the arr's queue named for the item before the import, any of which the
	/// file may have come from: `(client, hash)`.
	pub sources: Vec<(Option<String>, String)>,
}

/// A series as the reconcile pass stored it, with its episodes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredSeries {
	pub app: String,
	pub id: u64,
	pub title: String,
	pub path: Option<String>,
	pub tvdb_id: i64,
	pub monitored: bool,
	pub episodes: Vec<StoredEpisode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredEpisode {
	pub id: u64,
	pub season: u32,
	pub number: u32,
	pub title: Option<String>,
	pub air_date: Option<i64>,
	pub monitored: bool,
	/// The file, when it has one: id, path and size.
	pub file: Option<(u64, String, u64)>,
}

/// A transfer of a download client as the reconcile pass stored it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredTransfer {
	pub client: String,
	pub id: String,
	pub name: String,
	pub state: String,
	pub size: u64,
	pub category: Option<String>,
	pub completed_at: Option<i64>,
	pub starved_since: Option<i64>,
	pub save_path: Option<String>,
}

/// What the reconcile pass links to a transfer: the items its queue rows are for, and theirs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransferLinks {
	/// `(kind, series, episode or movie, label)`.
	pub items: Vec<(String, Option<u64>, u64, String)>,
	/// The same items with the arr that has them: `(arr, kind, episode or movie)`. Two arrs can
	/// number different items alike.
	pub arr_items: BTreeSet<ItemOf>,
	pub series: Option<u64>,
	pub incident: Option<String>,
	pub importing: bool,
	pub import_blocked: bool,
}

impl TransferLinks {
	fn merge(&mut self, other: &Self) {
		self.items.extend(other.items.iter().cloned());
		self.arr_items.extend(other.arr_items.iter().cloned());
		self.series = self.series.or(other.series);
		self.incident = self.incident.take().or_else(|| other.incident.clone());
		self.importing |= other.importing;
		self.import_blocked |= other.import_blocked;
	}
}

/// One item's state, as the reconcile pass stored it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredItem {
	pub app: String,
	pub kind: String,
	pub series_id: Option<u64>,
	pub season: Option<u32>,
	pub owner_id: u64,
	pub state: String,
}

fn unsigned(value: i64) -> u64 {
	u64::try_from(value).unwrap_or(0)
}

fn small(value: i64) -> u32 {
	u32::try_from(value).unwrap_or(0)
}

/// Every file the arrs have on record, with the item it is for.
pub async fn arr_files(db: &ServiceDatabase) -> Result<Vec<ArrFile>, DbError> {
	db.read(|connection| {
		let mut files = Vec::new();
		let mut episodes = connection.prepare(
			"SELECT f.app, e.id, e.series_id, f.id, f.path, f.size, f.audio_languages,
				f.subtitles, f.run_time, s.runtime_minutes, s.title, e.season, e.number, s.tvdb_id
			FROM healer_files f
			JOIN healer_episodes e ON e.app = f.app AND e.file_id = f.id AND e.has_file = 1
			JOIN healer_series s ON s.app = e.app AND s.id = e.series_id
			WHERE f.kind = 'episode' AND f.path IS NOT NULL",
		)?;
		let rows = episodes.query_map([], |row| {
			Ok(ArrFile {
				app: row.get(0)?,
				kind: "episode".to_owned(),
				owner_id: unsigned(row.get(1)?),
				series_id: Some(unsigned(row.get(2)?)),
				file_id: unsigned(row.get(3)?),
				path: row.get(4)?,
				size: unsigned(row.get(5)?),
				audio_languages: row.get(6)?,
				subtitles: row.get(7)?,
				run_time: row.get(8)?,
				runtime_minutes: row.get::<_, i64>(9).ok().map(unsigned).filter(|m| *m > 0),
				title: row.get(10)?,
				number: Some((small(row.get(11)?), small(row.get(12)?))),
				tvdb_id: Some(row.get(13)?),
				tmdb_id: None,
			})
		})?;
		for row in rows {
			files.push(row?);
		}
		let mut movies = connection.prepare(
			"SELECT f.app, m.id, f.id, f.path, f.size, f.audio_languages, f.subtitles,
				f.run_time, m.title, m.tmdb_id
			FROM healer_files f
			JOIN healer_movies m ON m.app = f.app AND m.file_id = f.id AND m.has_file = 1
			WHERE f.kind = 'movie' AND f.path IS NOT NULL",
		)?;
		let rows = movies.query_map([], |row| {
			Ok(ArrFile {
				app: row.get(0)?,
				kind: "movie".to_owned(),
				owner_id: unsigned(row.get(1)?),
				series_id: None,
				file_id: unsigned(row.get(2)?),
				path: row.get(3)?,
				size: unsigned(row.get(4)?),
				audio_languages: row.get(5)?,
				subtitles: row.get(6)?,
				run_time: row.get(7)?,
				runtime_minutes: None,
				title: row.get(8)?,
				number: None,
				tvdb_id: None,
				tmdb_id: Some(row.get(9)?),
			})
		})?;
		for row in rows {
			files.push(row?);
		}

		Ok::<_, DbError>(files)
	})
	.await
}

/// Every series with its episodes.
pub async fn series(db: &ServiceDatabase) -> Result<Vec<StoredSeries>, DbError> {
	db.read(|connection| {
		let mut by_key: BTreeMap<(String, u64), StoredSeries> = BTreeMap::new();
		let mut statement = connection
			.prepare("SELECT app, id, title, path, tvdb_id, monitored FROM healer_series")?;
		let rows = statement.query_map([], |row| {
			Ok(StoredSeries {
				app: row.get(0)?,
				id: unsigned(row.get(1)?),
				title: row.get(2)?,
				path: row.get(3)?,
				tvdb_id: row.get(4)?,
				monitored: row.get(5)?,
				episodes: Vec::new(),
			})
		})?;
		for row in rows {
			let series = row?;
			by_key.insert((series.app.clone(), series.id), series);
		}
		let mut statement = connection.prepare(
			"SELECT e.app, e.series_id, e.id, e.season, e.number, e.title, e.air_date,
				e.monitored, e.has_file, f.id, f.path, f.size
			FROM healer_episodes e
			LEFT JOIN healer_files f ON f.app = e.app AND f.kind = 'episode' AND f.id = e.file_id
			ORDER BY e.app, e.series_id, e.season, e.number",
		)?;
		let rows = statement.query_map([], |row| {
			let has_file: bool = row.get(8)?;
			let file = match (has_file, row.get::<_, Option<i64>>(9)?, row.get(10)?) {
				(true, Some(id), Some(path)) => Some((
					unsigned(id),
					path,
					unsigned(row.get::<_, Option<i64>>(11)?.unwrap_or(0)),
				)),
				_ => None,
			};
			Ok((
				row.get::<_, String>(0)?,
				unsigned(row.get(1)?),
				StoredEpisode {
					id: unsigned(row.get(2)?),
					season: small(row.get(3)?),
					number: small(row.get(4)?),
					title: row.get(5)?,
					air_date: row.get(6)?,
					monitored: row.get(7)?,
					file,
				},
			))
		})?;
		for row in rows {
			let (app, series, episode) = row?;
			if let Some(series) = by_key.get_mut(&(app, series)) {
				series.episodes.push(episode);
			}
		}

		Ok::<_, DbError>(by_key.into_values().collect())
	})
	.await
}

/// Every movie: `(app, id, tmdb id, title, monitored)`.
pub async fn movies(
	db: &ServiceDatabase,
) -> Result<Vec<(String, u64, i64, String, bool)>, DbError> {
	db.read(|connection| {
		let mut statement =
			connection.prepare("SELECT app, id, tmdb_id, title, monitored FROM healer_movies")?;
		let rows = statement.query_map([], |row| {
			Ok((
				row.get(0)?,
				unsigned(row.get(1)?),
				row.get(2)?,
				row.get(3)?,
				row.get(4)?,
			))
		})?;
		let mut movies = Vec::new();
		for row in rows {
			movies.push(row?);
		}
		Ok::<_, DbError>(movies)
	})
	.await
}

/// Every tracked item's state.
pub async fn items(db: &ServiceDatabase) -> Result<Vec<StoredItem>, DbError> {
	db.read(|connection| {
		let mut statement = connection.prepare(
			"SELECT app, kind, series_id, season, COALESCE(episode_id, movie_id), state
			FROM healer_items",
		)?;
		let rows = statement.query_map([], |row| {
			Ok(StoredItem {
				app: row.get(0)?,
				kind: row.get(1)?,
				series_id: row.get::<_, Option<i64>>(2)?.map(unsigned),
				season: row.get::<_, Option<i64>>(3)?.map(small),
				owner_id: unsigned(row.get::<_, Option<i64>>(4)?.unwrap_or(0)),
				state: row.get(5)?,
			})
		})?;
		let mut items = Vec::new();
		for row in rows {
			items.push(row?);
		}
		Ok::<_, DbError>(items)
	})
	.await
}

/// Every transfer, with what the queue links to it.
pub async fn transfers(
	db: &ServiceDatabase,
) -> Result<Vec<(StoredTransfer, TransferLinks)>, DbError> {
	db.read(|connection| {
		let mut statement = connection.prepare(
			"SELECT client, id, name, state, size, category, completed_at, starved_since,
				save_path
			FROM healer_transfers",
		)?;
		let rows = statement.query_map([], |row| {
			Ok(StoredTransfer {
				client: row.get(0)?,
				id: row.get(1)?,
				name: row.get(2)?,
				state: row.get(3)?,
				size: unsigned(row.get(4)?),
				category: row.get(5)?,
				completed_at: row.get(6)?,
				starved_since: row.get(7)?,
				save_path: row.get(8)?,
			})
		})?;
		let mut transfers = Vec::new();
		for row in rows {
			transfers.push(row?);
		}
		// By the client the reconcile pass found the download in, when it found it, and by
		// download id: the same hash on two clients is two transfers
		let mut links: BTreeMap<(Option<String>, String), TransferLinks> = BTreeMap::new();
		let mut statement = connection.prepare(
			"SELECT q.download_id, q.kind, q.series_id, COALESCE(q.episode_id, q.movie_id),
				q.title, i.incident, i.state, q.transfer_client, q.app
			FROM healer_queue q
			LEFT JOIN healer_items i ON i.app = q.app
				AND ((q.kind = 'episode' AND i.kind = 'episode' AND i.episode_id = q.episode_id)
				OR (q.kind = 'movie' AND i.kind = 'movie' AND i.movie_id = q.movie_id))
			WHERE q.download_id IS NOT NULL",
		)?;
		let rows = statement.query_map([], |row| {
			Ok((
				row.get::<_, String>(0)?,
				row.get::<_, String>(1)?,
				row.get::<_, Option<i64>>(2)?.map(unsigned),
				row.get::<_, Option<i64>>(3)?.map(unsigned),
				row.get::<_, Option<String>>(4)?,
				row.get::<_, Option<String>>(5)?,
				row.get::<_, Option<String>>(6)?,
				row.get::<_, Option<String>>(7)?,
				row.get::<_, String>(8)?,
			))
		})?;
		for row in rows {
			let (download, kind, series, owner, title, incident, state, client, app) = row?;
			let link = links
				.entry((client, download.to_ascii_lowercase()))
				.or_default();
			if let Some(owner) = owner {
				link.arr_items.insert((app, kind.clone(), owner));
				link.items
					.push((kind, series, owner, title.unwrap_or_default()));
			}
			link.series = link.series.or(series);
			link.incident = link.incident.take().or(incident);
			match state.as_deref() {
				Some("downloaded") => link.importing = true,
				Some("import_blocked") => link.import_blocked = true,
				_ => {}
			}
		}

		Ok::<_, DbError>(
			transfers
				.into_iter()
				.map(|transfer| {
					let id = transfer.id.to_ascii_lowercase();
					let mut link = links
						.get(&(Some(transfer.client.clone()), id.clone()))
						.cloned()
						.unwrap_or_default();
					// A queue row whose download was not found in a client is the transfer's
					// on every client that lists it
					if let Some(loose) = links.get(&(None, id)) {
						link.merge(loose);
					}
					(transfer, link)
				})
				.collect(),
		)
	})
	.await
}

/// The files of finished downloads the inspection looked into: `(client, transfer, path, size,
/// links)`.
pub async fn download_files(
	db: &ServiceDatabase,
) -> Result<Vec<(String, String, String, u64, u32)>, DbError> {
	db.read(|connection| {
		let mut statement = connection
			.prepare("SELECT client, transfer_id, path, size, links FROM healer_download_files")?;
		let rows = statement.query_map([], |row| {
			Ok((
				row.get(0)?,
				row.get(1)?,
				row.get(2)?,
				unsigned(row.get(3)?),
				small(row.get(4)?),
			))
		})?;
		let mut files = Vec::new();
		for row in rows {
			files.push(row?);
		}
		Ok::<_, DbError>(files)
	})
	.await
}

/// When the library was first taken as it was, and every file seen since.
pub async fn seen(db: &ServiceDatabase) -> Result<(Option<i64>, Vec<SeenFile>), DbError> {
	db.read(|connection| {
		let baselined = connection
			.query_row(
				"SELECT baselined_at FROM healer_outcome_meta WHERE id = 1",
				[],
				|row| row.get::<_, Option<i64>>(0),
			)
			.optional()?
			.flatten();
		let mut statement = connection.prepare(
			"SELECT app, kind, owner_id, series_id, file_id, path, imported_at, replaced, flags,
				checked_at, in_library_at, complete_at, hook_status, hook_at, sources
			FROM healer_outcome_files",
		)?;
		let rows = statement.query_map([], |row| {
			Ok(SeenFile {
				app: row.get(0)?,
				kind: row.get(1)?,
				owner_id: unsigned(row.get(2)?),
				series_id: row.get::<_, Option<i64>>(3)?.map(unsigned),
				file_id: unsigned(row.get(4)?),
				path: row.get(5)?,
				imported_at: row.get(6)?,
				replaced: row.get(7)?,
				flags: row.get(8)?,
				checked_at: row.get(9)?,
				in_library_at: row.get(10)?,
				complete_at: row.get(11)?,
				hook_status: row.get(12)?,
				hook_at: row.get(13)?,
				sources: serde_json::from_str(&row.get::<_, String>(14)?).unwrap_or_default(),
			})
		})?;
		let mut files = Vec::new();
		for row in rows {
			files.push(row?);
		}
		Ok::<_, DbError>((baselined, files))
	})
	.await
}

fn signed(value: u64) -> i64 {
	i64::try_from(value).unwrap_or(i64::MAX)
}

/// Keeps `files` as the files seen, drops the items that no longer have one, and marks the
/// library as taken at `now` when it was not yet. The hook's posts for the imports among them go
/// into the outbox in the same write: an import is never on record as seen without its post.
pub async fn keep_seen(
	db: &ServiceDatabase,
	(files, deliveries): (Vec<SeenFile>, Vec<HookDelivery>),
	now: i64,
) -> Result<(), DbError> {
	db.write(move |tx| {
		tx.execute(
			"INSERT INTO healer_outcome_meta (id, baselined_at, last_run_at) VALUES (1, ?1, ?1)
			ON CONFLICT (id) DO UPDATE SET last_run_at = excluded.last_run_at,
				baselined_at = COALESCE(baselined_at, excluded.baselined_at)",
			[now],
		)?;
		tx.execute("DELETE FROM healer_outcome_files", [])?;
		let mut insert = tx.prepare(
			"INSERT INTO healer_outcome_files (app, kind, owner_id, series_id, file_id, path,
				imported_at, replaced, flags, checked_at, in_library_at, complete_at, hook_status,
				hook_at, sources)
			VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
		)?;
		for file in files {
			insert.execute(params![
				file.app,
				file.kind,
				signed(file.owner_id),
				file.series_id.map(signed),
				signed(file.file_id),
				file.path,
				file.imported_at,
				file.replaced,
				file.flags,
				file.checked_at,
				file.in_library_at,
				file.complete_at,
				file.hook_status,
				file.hook_at,
				serde_json::to_string(&file.sources).unwrap_or_else(|_| "[]".to_owned()),
			])?;
		}
		queue_hooks(tx, deliveries, now)?;
		Ok::<_, DbError>(())
	})
	.await
}

/// One finding, as the job hands it over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
	pub key: String,
	pub kind: String,
	pub item: String,
	pub path: Option<String>,
	pub message: String,
}

/// Keeps `findings` as what is open now: one already open keeps when it was first seen, and one
/// no longer found is dropped.
pub async fn keep_findings(
	db: &ServiceDatabase,
	findings: Vec<Finding>,
	media_outage: Option<String>,
	now: i64,
) -> Result<(), DbError> {
	db.write(move |tx| {
		tx.execute(
			"UPDATE healer_outcome_meta SET media_outage = ?1 WHERE id = 1",
			params![media_outage],
		)?;
		let keys: Vec<String> = findings.iter().map(|finding| finding.key.clone()).collect();
		for finding in findings {
			tx.execute(
				"INSERT INTO healer_outcome_findings (key, kind, item, path, message,
					first_seen_at, last_seen_at)
				VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)
				ON CONFLICT (key) DO UPDATE SET message = excluded.message,
					last_seen_at = excluded.last_seen_at",
				params![
					finding.key,
					finding.kind,
					finding.item,
					finding.path,
					finding.message,
					now
				],
			)?;
		}
		let open: Vec<String> = {
			let mut statement = tx.prepare("SELECT key FROM healer_outcome_findings")?;
			let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
			rows.collect::<Result<_, _>>()?
		};
		for key in open.into_iter().filter(|key| !keys.contains(key)) {
			tx.execute("DELETE FROM healer_outcome_findings WHERE key = ?1", [key])?;
		}
		Ok::<_, DbError>(())
	})
	.await
}

/// A proposal on record: its result, action and decision ids, and when it was made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposed {
	pub result: String,
	pub action: Option<String>,
	pub decision: Option<String>,
	pub at: i64,
}

/// Every proposal on record, by playbook and target.
pub async fn proposals(
	db: &ServiceDatabase,
) -> Result<BTreeMap<(String, String), Proposed>, DbError> {
	db.read(|connection| {
		let mut statement = connection.prepare(
			"SELECT playbook, target, result, action, decision, proposed_at
			FROM healer_outcome_proposals",
		)?;
		let rows = statement.query_map([], |row| {
			Ok((
				(row.get(0)?, row.get(1)?),
				Proposed {
					result: row.get(2)?,
					action: row.get(3)?,
					decision: row.get(4)?,
					at: row.get(5)?,
				},
			))
		})?;
		rows.collect::<Result<BTreeMap<_, _>, rusqlite::Error>>()
			.map_err(DbError::from)
	})
	.await
}

/// Records a proposal of `playbook` for `target`.
pub async fn proposed(
	db: &ServiceDatabase,
	playbook: String,
	target: String,
	proposed: Proposed,
) -> Result<(), DbError> {
	db.write(move |tx| {
		tx.execute(
			"INSERT INTO healer_outcome_proposals (playbook, target, action, decision, result,
				proposed_at)
			VALUES (?1, ?2, ?3, ?4, ?5, ?6)
			ON CONFLICT (playbook, target) DO UPDATE SET action = excluded.action,
				decision = excluded.decision, result = excluded.result,
				proposed_at = excluded.proposed_at",
			params![
				playbook,
				target,
				proposed.action,
				proposed.decision,
				proposed.result,
				proposed.at
			],
		)?;
		Ok::<_, DbError>(())
	})
	.await
}

/// A stored timeline: the first time of each stage by name, and the latest ending.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoredTimeline {
	pub stages: BTreeMap<String, i64>,
	pub ending: Option<(String, i64)>,
}

/// Every stored timeline, by request.
pub async fn timelines(db: &ServiceDatabase) -> Result<BTreeMap<u64, StoredTimeline>, DbError> {
	db.read(|connection| {
		let mut statement = connection
			.prepare("SELECT request, stages, ending, ending_at FROM healer_timelines")?;
		let rows = statement.query_map([], |row| {
			let stages: String = row.get(1)?;
			let ending = match (row.get::<_, Option<String>>(2)?, row.get(3)?) {
				(Some(ending), Some(at)) => Some((ending, at)),
				_ => None,
			};
			Ok((
				unsigned(row.get(0)?),
				StoredTimeline {
					stages: serde_json::from_str(&stages).unwrap_or_default(),
					ending,
				},
			))
		})?;
		rows.collect::<Result<BTreeMap<_, _>, rusqlite::Error>>()
			.map_err(DbError::from)
	})
	.await
}

/// Replaces every timeline with `timelines`: a request the request app no longer lists goes.
pub async fn keep_timelines(
	db: &ServiceDatabase,
	timelines: Vec<RequestTimeline>,
) -> Result<(), DbError> {
	db.write(move |tx| {
		tx.execute("DELETE FROM healer_timelines", [])?;
		for timeline in timelines {
			let stages: BTreeMap<&str, i64> = timeline
				.stages
				.iter()
				.map(|stamp| (stamp.stage.as_str(), stamp.at))
				.collect();
			tx.execute(
				"INSERT INTO healer_timelines (request, title, media_type, stages, ending,
					ending_at, stage, next_step, findings, held, updated_at, app, media_id)
				VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
				params![
					signed(timeline.request),
					timeline.title,
					timeline.media_type,
					serde_json::to_string(&stages).unwrap_or_default(),
					timeline.ending,
					timeline.ending_at,
					timeline.stage,
					timeline.next_step,
					serde_json::to_string(&timeline.findings).unwrap_or_default(),
					timeline.held,
					timeline.updated_at,
					timeline.app,
					timeline.media_id,
				],
			)?;
		}
		Ok::<_, DbError>(())
	})
	.await
}

/// The timeline page's answer.
pub async fn timeline_answer(db: &ServiceDatabase) -> Result<TimelineAnswer, DbError> {
	db.read(|connection| {
		let progress = crate::store::series_progress(connection, octarr_core::db::unix_ms())?;
		let mut statement = connection.prepare(
			"SELECT request, title, media_type, stages, ending, ending_at, stage, next_step,
				findings, held, updated_at, app, media_id
			FROM healer_timelines ORDER BY updated_at DESC, request DESC",
		)?;
		let rows = statement.query_map([], |row| {
			let stages: BTreeMap<String, i64> =
				serde_json::from_str(&row.get::<_, String>(3)?).unwrap_or_default();
			let mut stages: Vec<StageStamp> = stages
				.into_iter()
				.map(|(stage, at)| StageStamp { stage, at })
				.collect();
			stages.sort_by_key(|stamp| (stamp.at, super::job::stage_order(&stamp.stage)));
			let media_type: String = row.get(2)?;
			let app: Option<String> = row.get(11)?;
			let media_id: Option<i64> = row.get(12)?;
			let show = app.clone().zip(media_id).filter(|_| media_type == "tv");
			Ok(RequestTimeline {
				progress: show.and_then(|key| progress.get(&key).cloned()),
				app,
				media_id,
				request: unsigned(row.get(0)?),
				title: row.get(1)?,
				media_type,
				stages,
				ending: row.get(4)?,
				ending_at: row.get(5)?,
				stage: row.get(6)?,
				next_step: row.get(7)?,
				findings: serde_json::from_str(&row.get::<_, String>(8)?).unwrap_or_default(),
				held: row.get(9)?,
				updated_at: row.get(10)?,
			})
		})?;
		let requests = rows.collect::<Result<Vec<_>, rusqlite::Error>>()?;
		Ok::<_, DbError>(TimelineAnswer { requests })
	})
	.await
}

/// Each source file of a merge and the survivor's episode it goes to.
pub type Placements = Vec<(String, i64)>;

/// Every merge on record with its placements, by key.
pub async fn stored_merges(
	db: &ServiceDatabase,
) -> Result<BTreeMap<String, (String, u64, u64, Placements)>, DbError> {
	db.read(|connection| {
		let mut statement = connection
			.prepare("SELECT key, app, survivor, source, placements FROM healer_merges")?;
		let rows = statement.query_map([], |row| {
			Ok((
				row.get::<_, String>(0)?,
				(
					row.get::<_, String>(1)?,
					unsigned(row.get(2)?),
					unsigned(row.get(3)?),
					serde_json::from_str(&row.get::<_, String>(4)?).unwrap_or_default(),
				),
			))
		})?;
		rows.collect::<Result<BTreeMap<_, _>, rusqlite::Error>>()
			.map_err(DbError::from)
	})
	.await
}

/// Replaces every merge with `merges`.
pub async fn keep_merges(
	db: &ServiceDatabase,
	merges: Vec<(MergeView, Placements)>,
	now: i64,
) -> Result<(), DbError> {
	db.write(move |tx| {
		tx.execute("DELETE FROM healer_merges", [])?;
		for (merge, placements) in merges {
			tx.execute(
				"INSERT INTO healer_merges (key, app, survivor, survivor_title, source,
					source_title, suppressed, unexplained, steps, placements, completes,
					deletes_files, status, updated_at)
				VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
				params![
					merge.key,
					merge.app,
					signed(merge.survivor.id),
					merge.survivor.title,
					signed(merge.source.id),
					merge.source.title,
					serde_json::to_string(&merge.suppressed).unwrap_or_default(),
					serde_json::to_string(&merge.unexplained).unwrap_or_default(),
					serde_json::to_string(&merge.steps).unwrap_or_default(),
					serde_json::to_string(&placements).unwrap_or_default(),
					merge.completes_survivor,
					merge.deletes_files,
					merge.status,
					now,
				],
			)?;
		}
		Ok::<_, DbError>(())
	})
	.await
}

/// The decision link of the latest proposal of `playbooks` for `target`, from `connection`.
fn decision_of(
	connection: &rusqlite::Connection,
	playbooks: &[&str],
	target: &str,
) -> Result<(Option<String>, Option<Link>), rusqlite::Error> {
	let mut found: Option<(i64, Option<String>, Option<String>, String)> = None;
	for playbook in playbooks {
		let row = connection
			.query_row(
				"SELECT proposed_at, action, decision, result FROM healer_outcome_proposals
				WHERE playbook = ?1 AND target = ?2",
				params![playbook, target],
				|row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
			)
			.optional()?;
		if let Some(row) = row
			&& found.as_ref().is_none_or(|known| known.0 <= row.0)
		{
			found = Some(row);
		}
	}
	Ok(found.map_or((None, None), |(_, action, decision, result)| {
		let link = decision
			.as_deref()
			.and_then(|id| Link::new("Decision", format!("/decisions#decision-{id}")))
			.or_else(|| {
				action
					.as_deref()
					.and_then(|id| Link::new("Ledger", format!("/ledger#action-{id}")))
			});
		(Some(result), link)
	}))
}

/// The merges page's answer.
pub async fn merges_answer(db: &ServiceDatabase) -> Result<MergesAnswer, DbError> {
	db.read(|connection| {
		let mut statement = connection.prepare(
			"SELECT key, app, survivor, survivor_title, source, source_title, suppressed,
				unexplained, steps, completes, deletes_files, status
			FROM healer_merges ORDER BY survivor_title, key",
		)?;
		let rows = statement.query_map([], |row| {
			Ok(MergeView {
				key: row.get(0)?,
				app: row.get(1)?,
				survivor: SeriesRef {
					id: unsigned(row.get(2)?),
					title: row.get(3)?,
				},
				source: SeriesRef {
					id: unsigned(row.get(4)?),
					title: row.get(5)?,
				},
				suppressed: serde_json::from_str(&row.get::<_, String>(6)?).unwrap_or_default(),
				unexplained: serde_json::from_str(&row.get::<_, String>(7)?).unwrap_or_default(),
				steps: serde_json::from_str(&row.get::<_, String>(8)?).unwrap_or_default(),
				completes_survivor: row.get(9)?,
				deletes_files: row.get(10)?,
				status: row.get(11)?,
				proposal: None,
				decision: None,
			})
		})?;
		let mut merges = rows.collect::<Result<Vec<_>, rusqlite::Error>>()?;
		for merge in &mut merges {
			let import = super::job::series_target(&merge.app, merge.survivor.id);
			let retire = super::job::series_target(&merge.app, merge.source.id);
			let (result, link) = decision_of(connection, &[super::MERGE_IMPORT], &import)?;
			let (retired, retire_link) = decision_of(connection, &[super::MERGE_RETIRE], &retire)?;
			merge.proposal = retired.or(result);
			merge.decision = retire_link.or(link);
		}
		Ok::<_, DbError>(MergesAnswer { merges })
	})
	.await
}

/// The space report, as the job hands it over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceRow {
	pub client: String,
	pub hash: String,
	pub name: String,
	pub bytes: u64,
	pub reason: String,
	pub pack: Option<String>,
	pub explanation: String,
}

/// Replaces the space report.
pub async fn keep_space(
	db: &ServiceDatabase,
	rows: Vec<SpaceRow>,
	held: usize,
	copies: usize,
) -> Result<(), DbError> {
	db.write(move |tx| {
		let total: u64 = rows
			.iter()
			.map(|row| row.bytes)
			.fold(0, u64::saturating_add);
		tx.execute(
			"UPDATE healer_outcome_meta SET reclaimable_bytes = ?1, held = ?2, copies = ?3
			WHERE id = 1",
			params![
				signed(total),
				i64::try_from(held).unwrap_or(i64::MAX),
				i64::try_from(copies).unwrap_or(i64::MAX)
			],
		)?;
		tx.execute("DELETE FROM healer_space", [])?;
		for row in rows {
			tx.execute(
				"INSERT INTO healer_space (client, hash, name, bytes, reason, pack, explanation)
				VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
				params![
					row.client,
					row.hash,
					row.name,
					signed(row.bytes),
					row.reason,
					row.pack,
					row.explanation
				],
			)?;
		}
		Ok::<_, DbError>(())
	})
	.await
}

/// The space page's answer.
pub async fn space_answer(db: &ServiceDatabase) -> Result<SpaceAnswer, DbError> {
	db.read(|connection| {
		let (bytes, held, copies) = connection
			.query_row(
				"SELECT reclaimable_bytes, held, copies FROM healer_outcome_meta WHERE id = 1",
				[],
				|row| {
					Ok((
						row.get::<_, i64>(0)?,
						row.get::<_, i64>(1)?,
						row.get::<_, i64>(2)?,
					))
				},
			)
			.optional()?
			.unwrap_or((0, 0, 0));
		let mut statement = connection.prepare(
			"SELECT client, hash, name, bytes, reason, pack, explanation FROM healer_space
			ORDER BY bytes DESC, name",
		)?;
		let rows = statement.query_map([], |row| {
			Ok(SpaceCandidate {
				client: row.get(0)?,
				hash: row.get(1)?,
				name: row.get(2)?,
				bytes: unsigned(row.get(3)?),
				reason: row.get(4)?,
				pack: row.get(5)?,
				explanation: row.get(6)?,
				proposal: None,
				decision: None,
			})
		})?;
		let mut candidates = rows.collect::<Result<Vec<_>, rusqlite::Error>>()?;
		for candidate in &mut candidates {
			let target = super::job::transfer_target(&candidate.client, &candidate.hash);
			let (result, link) = decision_of(connection, &[super::SPACE_REMOVE], &target)?;
			candidate.proposal = result;
			candidate.decision = link;
		}
		Ok::<_, DbError>(SpaceAnswer {
			reclaimable_bytes: unsigned(bytes),
			held: unsigned(held),
			copies: unsigned(copies),
			candidates,
		})
	})
	.await
}

/// One verdict, as the job hands it over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerdictRow {
	pub client: String,
	pub hash: String,
	pub verdict: String,
	pub summary: String,
	pub items: Vec<Link>,
	pub strikes: Option<(u32, i64)>,
	pub incident: Option<String>,
}

/// Replaces every verdict.
pub async fn keep_verdicts(
	db: &ServiceDatabase,
	rows: Vec<VerdictRow>,
	now: i64,
) -> Result<(), DbError> {
	db.write(move |tx| {
		tx.execute("DELETE FROM healer_transfer_verdicts", [])?;
		for row in rows {
			tx.execute(
				"INSERT INTO healer_transfer_verdicts (client, hash, verdict, summary, items,
					strikes, deadline_at, incident, updated_at)
				VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
				params![
					row.client,
					row.hash.to_ascii_lowercase(),
					row.verdict,
					row.summary,
					serde_json::to_string(&row.items).unwrap_or_default(),
					row.strikes.map(|(count, _)| count),
					row.strikes.map(|(_, deadline)| deadline),
					row.incident,
					now,
				],
			)?;
		}
		Ok::<_, DbError>(())
	})
	.await
}

/// The verdicts on the transfers `ids`, with the decision about each when there is one.
pub async fn verdicts_of(
	db: &ServiceDatabase,
	ids: Vec<String>,
) -> Result<Vec<(VerdictRow, Option<Link>)>, DbError> {
	db.read(move |connection| {
		let mut statement = connection.prepare(
			"SELECT client, hash, verdict, summary, items, strikes, deadline_at, incident
			FROM healer_transfer_verdicts WHERE hash = ?1",
		)?;
		let mut found = Vec::new();
		for id in ids {
			let rows = statement.query_map([&id], |row| {
				let strikes = match (row.get::<_, Option<i64>>(5)?, row.get(6)?) {
					(Some(count), Some(deadline)) => Some((small(count), deadline)),
					_ => None,
				};
				Ok(VerdictRow {
					client: row.get(0)?,
					hash: row.get(1)?,
					verdict: row.get(2)?,
					summary: row.get(3)?,
					items: serde_json::from_str(&row.get::<_, String>(4)?).unwrap_or_default(),
					strikes,
					incident: row.get(7)?,
				})
			})?;
			for row in rows {
				let row = row?;
				let target = super::job::transfer_target(&row.client, &row.hash);
				let (_, decision) = decision_of(
					connection,
					&[super::SPACE_REMOVE, super::SWARM_SWAP],
					&target,
				)?;
				found.push((row, decision));
			}
		}
		Ok::<_, DbError>(found)
	})
	.await
}

/// The outcome page's answer: the files seen lately and what is open about them.
pub async fn outcomes_answer(db: &ServiceDatabase) -> Result<OutcomesAnswer, DbError> {
	db.read(|connection| {
		let (last_run_at, media_outage) = connection
			.query_row(
				"SELECT last_run_at, media_outage FROM healer_outcome_meta WHERE id = 1",
				[],
				|row| Ok((row.get(0)?, row.get(1)?)),
			)
			.optional()?
			.unwrap_or((None, None));
		let mut statement = connection.prepare(
			"SELECT app, kind, owner_id, path, imported_at, replaced, flags, in_library_at,
				complete_at, hook_status
			FROM healer_outcome_files ORDER BY imported_at DESC LIMIT 100",
		)?;
		let files = statement
			.query_map([], |row| {
				let flags: Option<String> = row.get(6)?;
				Ok(FileView {
					app: row.get(0)?,
					kind: row.get(1)?,
					owner: unsigned(row.get(2)?),
					path: row.get(3)?,
					imported_at: row.get(4)?,
					replaced: row.get(5)?,
					flags: flags.map_or_else(Vec::new, |flags| {
						serde_json::from_str(&flags).unwrap_or_default()
					}),
					in_library_at: row.get(7)?,
					complete_at: row.get(8)?,
					hook: row.get(9)?,
				})
			})?
			.collect::<Result<Vec<_>, rusqlite::Error>>()?;
		let mut statement = connection.prepare(
			"SELECT key, kind, item, path, message, first_seen_at FROM healer_outcome_findings
			ORDER BY first_seen_at DESC, key",
		)?;
		let findings = statement
			.query_map([], |row| {
				Ok(FindingView {
					key: row.get(0)?,
					kind: row.get(1)?,
					item: row.get(2)?,
					path: row.get(3)?,
					message: row.get(4)?,
					since: row.get(5)?,
				})
			})?
			.collect::<Result<Vec<_>, rusqlite::Error>>()?;
		Ok::<_, DbError>(OutcomesAnswer {
			last_run_at,
			media_outage,
			files,
			findings,
		})
	})
	.await
}

/// An item of an arr: `(app, kind, episode or movie id)`.
pub type ItemOf = (String, String, u64);

/// Notes every download the arr's queue names for each item now, so the file one of them brings
/// in can be traced back to it once the queue row is gone. A download named before stays noted.
pub async fn keep_grabs(db: &ServiceDatabase, now: i64) -> Result<(), DbError> {
	db.write(move |tx| {
		tx.execute(
			"INSERT INTO healer_outcome_grabs (app, kind, owner_id, client, hash, title, size,
				seen_at)
			SELECT app, kind, COALESCE(episode_id, movie_id), COALESCE(transfer_client, ''),
				lower(download_id), title, size, ?1
			FROM healer_queue
			WHERE download_id IS NOT NULL AND kind IN ('episode', 'movie')
				AND COALESCE(episode_id, movie_id) IS NOT NULL
			ON CONFLICT (app, kind, owner_id, client, hash) DO UPDATE SET
				title = excluded.title, size = excluded.size, seen_at = excluded.seen_at",
			[now],
		)?;
		Ok::<_, DbError>(())
	})
	.await
}

/// Every download noted for each item: `(client, hash)`, in no order that means anything.
pub async fn grabs(
	db: &ServiceDatabase,
) -> Result<BTreeMap<ItemOf, Vec<(Option<String>, String)>>, DbError> {
	db.read(|connection| {
		let mut statement = connection.prepare(
			"SELECT app, kind, owner_id, client, hash FROM healer_outcome_grabs
			ORDER BY app, kind, owner_id, client, hash",
		)?;
		let rows = statement.query_map([], |row| {
			let client: String = row.get(3)?;
			Ok((
				(row.get(0)?, row.get(1)?, unsigned(row.get(2)?)),
				((!client.is_empty()).then_some(client), row.get(4)?),
			))
		})?;
		let mut grabs: BTreeMap<ItemOf, Vec<(Option<String>, String)>> = BTreeMap::new();
		for row in rows {
			let (item, grab) = row?;
			grabs.entry(item).or_default().push(grab);
		}
		Ok::<_, DbError>(grabs)
	})
	.await
}

/// Forgets the downloads noted for `items`, once their files came in and took them along.
pub async fn forget_grabs(db: &ServiceDatabase, items: Vec<ItemOf>) -> Result<(), DbError> {
	db.write(move |tx| {
		for (app, kind, owner) in items {
			tx.execute(
				"DELETE FROM healer_outcome_grabs WHERE app = ?1 AND kind = ?2 AND owner_id = ?3",
				params![app, kind, signed(owner)],
			)?;
		}
		Ok::<_, DbError>(())
	})
	.await
}

/// One post of the import hook, as the outbox keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookDelivery {
	/// The id every try carries.
	pub key: String,
	pub app: String,
	pub kind: String,
	pub owner_id: u64,
	pub series_id: Option<u64>,
	pub file_id: u64,
	pub path: String,
	pub upgraded: bool,
	pub imported_at: i64,
	pub status: String,
	pub attempts: i64,
}

/// Adds the posts of `deliveries` to the outbox, each once: one already there is left as it is.
fn queue_hooks(
	tx: &rusqlite::Transaction<'_>,
	deliveries: Vec<HookDelivery>,
	now: i64,
) -> Result<(), DbError> {
	for one in deliveries {
		tx.execute(
			"INSERT INTO healer_import_hooks (key, app, kind, owner_id, series_id, file_id, path,
				upgraded, imported_at, status, attempts, next_retry_at, created_at)
			VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0, ?11, ?11)
			ON CONFLICT (key) DO NOTHING",
			params![
				one.key,
				one.app,
				one.kind,
				signed(one.owner_id),
				one.series_id.map(signed),
				signed(one.file_id),
				one.path,
				one.upgraded,
				one.imported_at,
				one.status,
				now
			],
		)?;
	}
	Ok(())
}

/// The posts due at `now`, the oldest first, at most `limit`: not taken, not given up on, tried
/// fewer than `attempts` times, and past their wait.
pub async fn hooks_due(
	db: &ServiceDatabase,
	now: i64,
	attempts: i64,
	limit: usize,
) -> Result<Vec<HookDelivery>, DbError> {
	db.read(move |connection| {
		let mut statement = connection.prepare(
			"SELECT key, app, kind, owner_id, series_id, file_id, path, upgraded, imported_at,
				status, attempts
			FROM healer_import_hooks
			WHERE accepted_at IS NULL AND next_retry_at <= ?1 AND attempts < ?2
				AND (status IN ('pending', 'sending', 'failed', 'refused 408', 'refused 429')
					OR status GLOB 'refused 5[0-9][0-9]')
			ORDER BY created_at, key LIMIT ?3",
		)?;
		let rows = statement.query_map(
			params![now, attempts, i64::try_from(limit).unwrap_or(i64::MAX)],
			|row| {
				Ok(HookDelivery {
					key: row.get(0)?,
					app: row.get(1)?,
					kind: row.get(2)?,
					owner_id: unsigned(row.get(3)?),
					series_id: row.get::<_, Option<i64>>(4)?.map(unsigned),
					file_id: unsigned(row.get(5)?),
					path: row.get(6)?,
					upgraded: row.get(7)?,
					imported_at: row.get(8)?,
					status: row.get(9)?,
					attempts: row.get(10)?,
				})
			},
		)?;
		rows.collect::<Result<Vec<_>, rusqlite::Error>>()
			.map_err(DbError::from)
	})
	.await
}

/// Records a try of the post `key` before it is sent: should the result be lost, it is tried
/// again with the same id after `retry_at`, and never more than its tries allow.
pub async fn hook_sending(
	db: &ServiceDatabase,
	key: String,
	attempts: i64,
	now: i64,
	retry_at: i64,
) -> Result<(), DbError> {
	db.write(move |tx| {
		tx.execute(
			"UPDATE healer_import_hooks SET status = 'sending', attempts = ?2,
				last_attempt_at = ?3, next_retry_at = ?4
			WHERE key = ?1",
			params![key, attempts, now, retry_at],
		)?;
		Ok::<_, DbError>(())
	})
	.await
}

/// Records what became of the post `key`: taken when `accepted`, else `status`, tried again after
/// `retry_at` if it is worth it. The file's own row shows the latest word.
pub async fn hook_settled(
	db: &ServiceDatabase,
	delivery: HookDelivery,
	status: String,
	accepted: bool,
	now: i64,
	retry_at: i64,
) -> Result<(), DbError> {
	db.write(move |tx| {
		tx.execute(
			"UPDATE healer_import_hooks SET status = ?2, next_retry_at = ?3,
				accepted_at = CASE WHEN ?4 THEN ?5 ELSE accepted_at END
			WHERE key = ?1",
			params![delivery.key, status, retry_at, accepted, now],
		)?;
		tx.execute(
			"UPDATE healer_outcome_files SET hook_status = ?5, hook_at = ?6
			WHERE app = ?1 AND kind = ?2 AND owner_id = ?3 AND file_id = ?4",
			params![
				delivery.app,
				delivery.kind,
				signed(delivery.owner_id),
				signed(delivery.file_id),
				status,
				now
			],
		)?;
		Ok::<_, DbError>(())
	})
	.await
}

/// When each unfinished transfer was first watched, and how much it had then:
/// `(client, hash) -> (since, downloaded)`.
pub type Watched = BTreeMap<(String, String), (i64, u64)>;

/// Every transfer being watched for speed.
pub async fn swarm_watch(db: &ServiceDatabase) -> Result<Watched, DbError> {
	db.read(|connection| {
		let mut statement =
			connection.prepare("SELECT client, hash, since, downloaded FROM healer_swarm_watch")?;
		let rows = statement.query_map([], |row| {
			Ok((
				(row.get(0)?, row.get(1)?),
				(row.get(2)?, unsigned(row.get(3)?)),
			))
		})?;
		rows.collect::<Result<BTreeMap<_, _>, rusqlite::Error>>()
			.map_err(DbError::from)
	})
	.await
}

/// Replaces the transfers being watched.
pub async fn keep_swarm_watch(db: &ServiceDatabase, watched: Watched) -> Result<(), DbError> {
	db.write(move |tx| {
		tx.execute("DELETE FROM healer_swarm_watch", [])?;
		for ((client, hash), (since, downloaded)) in watched {
			tx.execute(
				"INSERT INTO healer_swarm_watch (client, hash, since, downloaded)
				VALUES (?1, ?2, ?3, ?4)",
				params![client, hash, since, signed(downloaded)],
			)?;
		}
		Ok::<_, DbError>(())
	})
	.await
}

/// A slow transfer and the faster one of the same items that would take its place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwapRow {
	pub client: String,
	pub hash: String,
	pub replacement_client: String,
	pub replacement_hash: String,
	pub explanation: String,
}

/// Replaces the swaps on offer.
pub async fn keep_swaps(db: &ServiceDatabase, rows: Vec<SwapRow>, now: i64) -> Result<(), DbError> {
	db.write(move |tx| {
		tx.execute("DELETE FROM healer_swaps", [])?;
		for row in rows {
			tx.execute(
				"INSERT INTO healer_swaps (client, hash, replacement_client, replacement_hash,
					explanation, updated_at)
				VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
				params![
					row.client,
					row.hash,
					row.replacement_client,
					row.replacement_hash,
					row.explanation,
					now
				],
			)?;
		}
		Ok::<_, DbError>(())
	})
	.await
}

/// The swap on offer for the transfer `hash` of `client`.
pub async fn swap_of(
	db: &ServiceDatabase,
	client: String,
	hash: String,
) -> Result<Option<SwapRow>, DbError> {
	db.read(move |connection| {
		connection
			.query_row(
				"SELECT client, hash, replacement_client, replacement_hash, explanation
				FROM healer_swaps WHERE client = ?1 AND hash = ?2",
				params![client, hash.to_ascii_lowercase()],
				|row| {
					Ok(SwapRow {
						client: row.get(0)?,
						hash: row.get(1)?,
						replacement_client: row.get(2)?,
						replacement_hash: row.get(3)?,
						explanation: row.get(4)?,
					})
				},
			)
			.optional()
			.map_err(DbError::from)
	})
	.await
}

/// The space report's row for the transfer `hash` of `client`.
pub async fn space_row(
	db: &ServiceDatabase,
	client: String,
	hash: String,
) -> Result<Option<SpaceRow>, DbError> {
	db.read(move |connection| {
		connection
			.query_row(
				"SELECT client, hash, name, bytes, reason, pack, explanation FROM healer_space
				WHERE client = ?1 AND hash = ?2",
				params![client, hash.to_ascii_lowercase()],
				|row| {
					Ok(SpaceRow {
						client: row.get(0)?,
						hash: row.get(1)?,
						name: row.get(2)?,
						bytes: unsigned(row.get(3)?),
						reason: row.get(4)?,
						pack: row.get(5)?,
						explanation: row.get(6)?,
					})
				},
			)
			.optional()
			.map_err(DbError::from)
	})
	.await
}

/// The merge of `source` into `survivor` in `app` the pass prepared: its status and placements.
pub async fn merge_of(
	db: &ServiceDatabase,
	app: String,
	survivor: u64,
	source: u64,
) -> Result<Option<(String, Placements)>, DbError> {
	db.read(move |connection| {
		connection
			.query_row(
				"SELECT status, placements FROM healer_merges
				WHERE app = ?1 AND survivor = ?2 AND source = ?3",
				params![app, signed(survivor), signed(source)],
				|row| {
					Ok((
						row.get::<_, String>(0)?,
						serde_json::from_str(&row.get::<_, String>(1)?).unwrap_or_default(),
					))
				},
			)
			.optional()
			.map_err(DbError::from)
	})
	.await
}

/// Forgets the proposals of `playbook` made before `before`.
pub async fn forget_proposals(
	db: &ServiceDatabase,
	playbook: &'static str,
	before: i64,
) -> Result<(), DbError> {
	db.write(move |tx| {
		tx.execute(
			"DELETE FROM healer_outcome_proposals WHERE playbook = ?1 AND proposed_at < ?2",
			params![playbook, before],
		)?;
		Ok::<_, DbError>(())
	})
	.await
}

/// What a proposal can still turn into: one waiting for its owner, approved and not done, or
/// under way.
pub const UNSETTLED: [&str; 5] = [
	"needs_decision",
	"approved",
	"pending",
	"executing",
	"needs_reverify",
];

/// Every proposal on record that has not settled: `(playbook, target, proposal)`.
pub async fn unsettled(db: &ServiceDatabase) -> Result<Vec<(String, String, Proposed)>, DbError> {
	db.read(|connection| {
		let mut statement = connection.prepare(
			"SELECT playbook, target, result, action, decision, proposed_at
			FROM healer_outcome_proposals WHERE result IN (?1, ?2, ?3, ?4, ?5)",
		)?;
		let rows = statement.query_map(UNSETTLED, |row| {
			Ok((
				row.get(0)?,
				row.get(1)?,
				Proposed {
					result: row.get(2)?,
					action: row.get(3)?,
					decision: row.get(4)?,
					at: row.get(5)?,
				},
			))
		})?;
		rows.collect::<Result<Vec<_>, rusqlite::Error>>()
			.map_err(DbError::from)
	})
	.await
}

/// Records where a proposal of `playbook` for `target` stands now.
pub async fn settle(
	db: &ServiceDatabase,
	playbook: String,
	target: String,
	result: String,
) -> Result<(), DbError> {
	db.write(move |tx| {
		tx.execute(
			"UPDATE healer_outcome_proposals SET result = ?3 WHERE playbook = ?1 AND target = ?2",
			params![playbook, target, result],
		)?;
		Ok::<_, DbError>(())
	})
	.await
}
