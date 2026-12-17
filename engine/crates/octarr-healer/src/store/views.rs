//! What the pages read: the last pass as the API answers it.

use std::collections::BTreeMap;

use octarr_core::db::rusqlite::{Connection, OptionalExtension as _, Row};
use octarr_core::db::{DbError, ServiceDatabase};

use crate::cause::Cause;
use crate::web::answers::{
	AppRow, HealerCounts, IncidentRow, LibraryAnswer, LibraryTotals, LooseTransfer, MovieRow,
	OverdueItem, OverviewAnswer, PassSummary, QueueAnswer, QueueRow, SeasonCell, SeriesProgress,
	SeriesRow, StateCount, TransferLink, WantedList,
};

/// The most overdue items the overview lists.
const OVERDUE_LISTED: i64 = 50;

fn cause_title(id: &str) -> String {
	Cause::from_id(id).map_or_else(|_| id.to_owned(), |cause| cause.description().to_owned())
}

fn strings(json: &str) -> Vec<String> {
	serde_json::from_str(json).unwrap_or_default()
}

fn last_pass(connection: &Connection) -> Result<Option<(PassSummary, HealerCounts)>, DbError> {
	Ok(connection
		.query_row(
			"SELECT kind, started_at, finished_at, duration_ms, complete, requests, items,
				missing, overdue, unexplained, not_covered, queue_rows, ghosts, unknown_series,
				transfers, unknown_messages, incidents_open, stale_sources, requests_approved,
				requests_unmatched
			FROM healer_passes ORDER BY id DESC LIMIT 1",
			[],
			|row| {
				Ok((
					PassSummary {
						kind: row.get(0)?,
						started_at: row.get(1)?,
						finished_at: row.get(2)?,
						duration_ms: row.get(3)?,
						complete: row.get::<_, i64>(4)? != 0,
						requests: row.get(5)?,
					},
					HealerCounts {
						items: row.get(6)?,
						missing: row.get(7)?,
						overdue: row.get(8)?,
						unexplained: row.get(9)?,
						not_covered: row.get(10)?,
						queue_rows: row.get(11)?,
						ghosts: row.get(12)?,
						unknown_series: row.get(13)?,
						transfers: row.get(14)?,
						unknown_messages: row.get(15)?,
						incidents_open: row.get(16)?,
						stale_sources: row.get(17)?,
						requests_approved: row.get(18)?,
						requests_unmatched: row.get(19)?,
					},
				))
			},
		)
		.optional()?)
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

/// The title of the item a row of `healer_items` joined to the library describes.
fn item_title(row: &Row<'_>, at: usize) -> Result<String, octarr_core::db::rusqlite::Error> {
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

/// The join that names an item of `healer_items`, aliased `i`.
const ITEM_NAMES: &str = "
	LEFT JOIN healer_episodes e ON e.app = i.app AND e.id = i.episode_id
	LEFT JOIN healer_series s ON s.app = i.app AND s.id = i.series_id
	LEFT JOIN healer_movies m ON m.app = i.app AND m.id = i.movie_id";

/// What the overview page shows.
#[expect(
	clippy::too_many_lines,
	reason = "One query per part of the page, read in one transaction"
)]
pub async fn overview(db: &ServiceDatabase) -> Result<OverviewAnswer, DbError> {
	db.read(|connection| {
		let (last_pass, counts) = match last_pass(connection)? {
			Some((pass, counts)) => (Some(pass), counts),
			None => (None, HealerCounts::default()),
		};
		let passes =
			connection.query_row("SELECT count(*) FROM healer_passes", [], |row| row.get(0))?;

		let mut statement = connection.prepare(
			"SELECT state, count(*) FROM healer_items WHERE state != 'unmonitored'
			GROUP BY state ORDER BY count(*) DESC, state",
		)?;
		let states = statement
			.query_map([], |row| {
				Ok(StateCount {
					state: row.get(0)?,
					count: row.get(1)?,
				})
			})?
			.collect::<Result<Vec<_>, _>>()?;
		drop(statement);

		let mut statement = connection.prepare(
			"SELECT key, cause, state, priority, items, scope, proposal, evidence, since,
				last_seen_at, id
			FROM healer_incidents WHERE resolved_at IS NULL ORDER BY since, key",
		)?;
		let incidents = statement
			.query_map([], |row| {
				let cause: String = row.get(1)?;
				let proposal: String = row.get(6)?;
				let summary = serde_json::from_str::<serde_json::Value>(&proposal)
					.ok()
					.and_then(|value| value["summary"].as_str().map(str::to_owned))
					.unwrap_or_default();
				Ok(IncidentRow {
					id: row.get(10)?,
					key: row.get(0)?,
					cause_title: cause_title(&cause),
					cause,
					state: row.get(2)?,
					priority: row.get(3)?,
					items: row.get(4)?,
					scope: row.get(5)?,
					proposal: summary,
					evidence: strings(&row.get::<_, String>(7)?),
					since: row.get(8)?,
					last_seen_at: row.get(9)?,
				})
			})?
			.collect::<Result<Vec<_>, _>>()?;
		drop(statement);

		let mut statement = connection.prepare(
			"SELECT name, kind, reach, vpn, last_ok_at, library_stale_since, queue_stale_since,
				wanted_stale_since
			FROM healer_apps ORDER BY name",
		)?;
		let apps = statement
			.query_map([], |row| {
				Ok(AppRow {
					name: row.get(0)?,
					kind: row.get(1)?,
					reach: row.get(2)?,
					vpn: row.get::<_, i64>(3)? != 0,
					last_ok_at: row.get(4)?,
					library_stale_since: row.get(5)?,
					queue_stale_since: row.get(6)?,
					wanted_stale_since: row.get(7)?,
				})
			})?
			.collect::<Result<Vec<_>, _>>()?;
		drop(statement);

		let mut statement = connection.prepare(&format!(
			"SELECT i.key, i.app, i.state, i.cause, i.explanation, i.state_since,
				s.title, e.season, e.number, m.title, m.year
			FROM healer_items i {ITEM_NAMES}
			WHERE i.overdue = 1 ORDER BY i.state_since, i.key LIMIT {OVERDUE_LISTED}"
		))?;
		let overdue = statement
			.query_map([], |row| {
				Ok(OverdueItem {
					key: row.get(0)?,
					app: row.get(1)?,
					state: row.get(2)?,
					cause: row.get(3)?,
					explanation: row.get(4)?,
					state_since: row.get(5)?,
					title: item_title(row, 6)?,
				})
			})?
			.collect::<Result<Vec<_>, _>>()?;
		drop(statement);

		Ok(OverviewAnswer {
			last_full_at: last_full_at(connection)?,
			last_pass,
			passes,
			counts,
			states,
			incidents,
			apps,
			overdue,
		})
	})
	.await
}

/// How a season reads in the grid, in one word.
fn season_status(cell: &SeasonCell) -> &'static str {
	if !cell.monitored {
		if cell.not_covered > 0 {
			"not_covered"
		} else {
			"unmonitored"
		}
	} else if cell.missing > 0 {
		"missing"
	} else if cell.episodes > 0 && cell.not_due == cell.episodes {
		"not_due"
	} else if cell.present >= cell.episodes {
		"complete"
	} else {
		"partial"
	}
}

/// Every season, by app and series.
fn seasons(connection: &Connection) -> Result<BTreeMap<(String, i64), Vec<SeasonCell>>, DbError> {
	let mut seasons: BTreeMap<(String, i64), Vec<SeasonCell>> = BTreeMap::new();
	let mut statement = connection.prepare(
		"SELECT app, series_id, number, monitored, episodes, aired, present, missing, queued,
			not_covered, not_due, overdue
		FROM healer_seasons ORDER BY app, series_id, number",
	)?;
	let found = statement.query_map([], |row| {
		let mut cell = SeasonCell {
			number: row.get(2)?,
			monitored: row.get::<_, i64>(3)? != 0,
			status: String::new(),
			episodes: row.get(4)?,
			aired: row.get(5)?,
			present: row.get(6)?,
			missing: row.get(7)?,
			queued: row.get(8)?,
			not_covered: row.get(9)?,
			not_due: row.get(10)?,
			overdue: row.get(11)?,
		};
		season_status(&cell).clone_into(&mut cell.status);
		Ok(((row.get::<_, String>(0)?, row.get::<_, i64>(1)?), cell))
	})?;
	for one in found {
		let (key, cell) = one?;
		seasons.entry(key).or_default().push(cell);
	}

	Ok(seasons)
}

/// Every app's wanted list, from what its last complete read of the list said: every id it
/// listed, whether an inventory row holds it or not, and a list read empty as an empty list.
fn wanted(connection: &Connection) -> Result<Vec<WantedList>, DbError> {
	let mut lists: BTreeMap<String, WantedList> = BTreeMap::new();
	let mut statement = connection
		.prepare("SELECT app, kind, stale_since FROM healer_wanted_lists ORDER BY app")?;
	let found = statement.query_map([], |row| {
		Ok(WantedList {
			app: row.get(0)?,
			kind: row.get(1)?,
			ids: Vec::new(),
			stale_since: row.get(2)?,
		})
	})?;
	for list in found {
		let list = list?;
		lists.insert(list.app.clone(), list);
	}
	drop(statement);

	let mut statement = connection.prepare("SELECT app, id FROM healer_wanted ORDER BY app, id")?;
	let found = statement.query_map([], |row| {
		Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
	})?;
	for one in found {
		let (app, id) = one?;
		if let Some(list) = lists.get_mut(&app) {
			list.ids.push(id);
		}
	}

	Ok(lists.into_values().collect())
}

/// Which episodes are missing now, separate from a request's highest historical stage.
/// Several episodes can premiere together, so break ties by season and episode number.
pub(crate) fn series_progress(
	connection: &Connection,
	now: i64,
) -> Result<BTreeMap<(String, i64), SeriesProgress>, DbError> {
	let mut statement = connection.prepare(
		"SELECT s.app, s.id, s.airing, e.season, e.number, e.air_date, e.has_file, s.runtime_minutes
		FROM healer_series s LEFT JOIN healer_episodes e
			ON e.app = s.app AND e.series_id = s.id AND e.season > 0 AND e.air_date IS NOT NULL
		ORDER BY s.app, s.id, e.air_date, e.season, e.number",
	)?;
	let mut progress = BTreeMap::new();
	let mut rows = statement.query([])?;
	while let Some(row) = rows.next()? {
		let key = (row.get::<_, String>(0)?, row.get::<_, i64>(1)?);
		let show = progress.entry(key).or_insert_with(SeriesProgress::default);
		if show.airing.is_empty() {
			show.airing = row.get(2)?;
		}
		let Some(air_date) = row.get::<_, Option<i64>>(5)? else {
			continue;
		};
		let runtime = row.get::<_, i64>(7)?.max(0).saturating_mul(60_000);
		if air_date.saturating_add(runtime) <= now {
			show.aired += 1;
			show.latest_missing = !row.get::<_, bool>(6)?;
			show.absent += i64::from(show.latest_missing);
			show.latest_season = row.get(3)?;
			show.latest_episode = row.get(4)?;
		} else if air_date > now {
			show.next_air_at.get_or_insert(air_date);
		}
	}
	Ok(progress)
}

/// What the library page shows.
pub async fn library(db: &ServiceDatabase) -> Result<LibraryAnswer, DbError> {
	db.read(|connection| {
		let mut seasons = seasons(connection)?;
		let mut progress = series_progress(connection, octarr_core::db::unix_ms())?;
		let mut totals = LibraryTotals::default();
		let mut statement = connection.prepare(
			"SELECT app, id, title, monitored FROM healer_series ORDER BY title COLLATE NOCASE, app",
		)?;
		let series = statement
			.query_map([], |row| {
				Ok(SeriesRow {
					app: row.get(0)?,
					id: row.get(1)?,
					title: row.get(2)?,
					monitored: row.get::<_, i64>(3)? != 0,
					progress: progress
						.remove(&(row.get(0)?, row.get(1)?))
						.unwrap_or_default(),
					seasons: Vec::new(),
				})
			})?
			.collect::<Result<Vec<_>, _>>()?
			.into_iter()
			.map(|mut one| {
				one.seasons = seasons
					.remove(&(one.app.clone(), one.id))
					.unwrap_or_default();
				for cell in &one.seasons {
					totals.present += cell.present;
					totals.missing += cell.missing;
					totals.not_covered += cell.not_covered;
					totals.seasons_unmonitored +=
						i64::from(!cell.monitored && cell.number > 0 && cell.aired > 0);
				}
				one
			})
			.collect::<Vec<_>>();
		drop(statement);

		let mut statement = connection.prepare(
			"SELECT m.app, m.id, m.title, m.year, m.monitored, m.has_file, i.state, i.missing,
				i.overdue, i.cause
			FROM healer_movies m
			LEFT JOIN healer_items i ON i.app = m.app AND i.movie_id = m.id
			ORDER BY m.title COLLATE NOCASE, m.app",
		)?;
		let movies = statement
			.query_map([], |row| {
				let state: Option<String> = row.get(6)?;
				Ok(MovieRow {
					app: row.get(0)?,
					id: row.get(1)?,
					title: row.get(2)?,
					year: row.get(3)?,
					monitored: row.get::<_, i64>(4)? != 0,
					has_file: row.get::<_, i64>(5)? != 0,
					state: state.filter(|state| state != "unmonitored"),
					missing: row.get::<_, Option<i64>>(7)?.unwrap_or(0) != 0,
					overdue: row.get::<_, Option<i64>>(8)?.unwrap_or(0) != 0,
					cause: row.get(9)?,
				})
			})?
			.collect::<Result<Vec<_>, _>>()?;
		drop(statement);

		for movie in &movies {
			totals.present += i64::from(movie.has_file);
			totals.missing += i64::from(movie.missing);
		}
		(totals.wanted_stale, totals.library_stale) = connection.query_row(
			"SELECT coalesce(max(wanted_stale_since IS NOT NULL), 0),
				coalesce(max(library_stale_since IS NOT NULL), 0)
			FROM healer_apps WHERE kind IN ('sonarr', 'radarr')",
			[],
			|row| Ok((row.get::<_, i64>(0)? != 0, row.get::<_, i64>(1)? != 0)),
		)?;
		totals.series = i64::try_from(series.len()).unwrap_or(i64::MAX);
		totals.movies = i64::try_from(movies.len()).unwrap_or(i64::MAX);

		Ok(LibraryAnswer {
			last_full_at: last_full_at(connection)?,
			totals,
			wanted: wanted(connection)?,
			series,
			movies,
		})
	})
	.await
}

/// Every queue row, with the download, the library item and the open incident it belongs to.
fn queue_rows(connection: &Connection) -> Result<Vec<QueueRow>, DbError> {
	let mut statement = connection.prepare(
			"SELECT q.app, q.id, q.kind, q.title, q.status, q.tracked_state, q.tracked_status,
				q.link, q.cause, q.messages, q.first_seen_at, q.absent_reads,
				t.client, t.id, t.name, t.state, t.progress_permille, t.seeds,
				t.last_progress_at,
				s.title, e.season, e.number, m.title, m.year,
				coalesce(ep.key, movie.key), n.id
			FROM healer_queue q
			LEFT JOIN healer_transfers t ON t.client = q.transfer_client AND t.id = q.transfer_id
			LEFT JOIN healer_episodes e ON e.app = q.app AND e.id = q.episode_id
			LEFT JOIN healer_series s ON s.app = q.app AND s.id = q.series_id
			LEFT JOIN healer_movies m ON m.app = q.app AND m.id = q.movie_id
			LEFT JOIN healer_items ep ON ep.app = q.app AND ep.episode_id = q.episode_id
			LEFT JOIN healer_items movie ON movie.app = q.app AND movie.movie_id = q.movie_id
			LEFT JOIN healer_incidents n ON n.key = coalesce(ep.incident, movie.incident) AND n.resolved_at IS NULL
			ORDER BY q.app, q.first_seen_at, q.id",
		)?;
	let rows = statement
		.query_map([], |row| {
			let kind: String = row.get(2)?;
			let cause: Option<String> = row.get(8)?;
			let client: Option<String> = row.get(12)?;
			let transfer = match client {
				Some(client) => Some(TransferLink {
					reference: octarr_tentacles::download::transfer_reference(
						&client,
						&row.get::<_, String>(13)?,
					),
					client,
					id: row.get(13)?,
					name: row.get(14)?,
					state: row.get(15)?,
					progress: row.get(16)?,
					seeds: row.get(17)?,
					last_progress_at: row.get(18)?,
				}),
				None => None,
			};
			let item = if kind == "unknown" {
				None
			} else {
				Some(item_title(row, 19)?)
			};
			Ok(QueueRow {
				item_key: row.get(24)?,
				incident_id: row.get(25)?,
				app: row.get(0)?,
				id: row.get(1)?,
				unknown_series: kind == "unknown",
				kind,
				title: row.get(3)?,
				item,
				status: row.get(4)?,
				tracked_state: row.get(5)?,
				tracked_status: row.get(6)?,
				link: row.get(7)?,
				transfer,
				cause_title: cause.as_deref().map(cause_title),
				cause,
				messages: strings(&row.get::<_, String>(9)?),
				first_seen_at: row.get(10)?,
				absent_reads: row.get(11)?,
			})
		})?
		.collect::<Result<Vec<_>, _>>()?;

	Ok(rows)
}

/// What the queue page shows.
pub async fn queue(db: &ServiceDatabase) -> Result<QueueAnswer, DbError> {
	db.read(|connection| {
		let rows = queue_rows(connection)?;

		let mut statement = connection.prepare(
			"SELECT client, id, name, state, progress_permille, category FROM healer_transfers
			WHERE joined = 0 ORDER BY client, first_seen_at, id",
		)?;
		let transfers = statement
			.query_map([], |row| {
				Ok(LooseTransfer {
					reference: octarr_tentacles::download::transfer_reference(
						&row.get::<_, String>(0)?,
						&row.get::<_, String>(1)?,
					),
					client: row.get(0)?,
					id: row.get(1)?,
					name: row.get(2)?,
					state: row.get(3)?,
					progress: row.get(4)?,
					category: row.get(5)?,
				})
			})?
			.collect::<Result<Vec<_>, _>>()?;
		drop(statement);

		let observed_at = connection
			.query_row("SELECT max(finished_at) FROM healer_passes", [], |row| {
				row.get(0)
			})
			.optional()?
			.flatten();

		let stale_since = connection.query_row(
			"SELECT min(queue_stale_since) FROM healer_apps",
			[],
			|row| row.get(0),
		)?;

		Ok(QueueAnswer {
			observed_at,
			stale_since,
			rows,
			transfers,
		})
	})
	.await
}

/// What Home says: the last pass's numbers, when it finished, and how many series and movies
/// the libraries hold.
pub async fn summary(
	db: &ServiceDatabase,
) -> Result<Option<(PassSummary, HealerCounts, i64, i64)>, DbError> {
	db.read(|connection| {
		let Some((pass, counts)) = last_pass(connection)? else {
			return Ok(None);
		};
		let series =
			connection.query_row("SELECT count(*) FROM healer_series", [], |row| row.get(0))?;
		let movies =
			connection.query_row("SELECT count(*) FROM healer_movies", [], |row| row.get(0))?;

		Ok(Some((pass, counts, series, movies)))
	})
	.await
}
