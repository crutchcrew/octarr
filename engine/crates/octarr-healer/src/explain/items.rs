//! "Why is it missing?": one item, a season, a series or a title search, each item with its
//! state, its clocks, its named cause, the evidence and what healer would do.

use std::collections::BTreeMap;

use octarr_core::db::rusqlite::{Connection, Row};
use octarr_core::db::{DbError, ServiceDatabase};

use crate::cause::Cause;
use crate::diagnose::Incident;

use super::answers::{ExplainAnswer, ExplainQuery, IncidentLink, ItemExplanation};
use super::prose::{self, Facts};
use super::query::{BadQuery, Values, like};

/// The most items one answer lists.
pub const LISTED: i64 = 100;

/// What `GET /explain` was asked, from its query. Something has to name what to explain.
pub fn query(values: &Values) -> Result<ExplainQuery, BadQuery> {
	let query = ExplainQuery {
		key: values.text("key")?,
		kind: values.one_of("type", &["episode", "movie"])?,
		app: values.text("app")?,
		series: values.number("series")?,
		season: values.number("season")?,
		episode: values.number("episode")?,
		movie: values.number("movie")?,
		q: values.text("q")?,
	};

	if (query.season.is_some() || query.episode.is_some())
		&& query.series.is_none()
		&& query.q.is_none()
	{
		return Err(BadQuery(
			"`season` and `episode` need a `series` or a title in `q`.".to_owned(),
		));
	}
	if let Some(key) = &query.key
		&& crate::store::parse_item_key(key).is_none()
	{
		return Err(BadQuery(
			"`key` is no item key: they read `episode:…:…` or `movie:…`.".to_owned(),
		));
	}
	if query.key.is_none() && query.series.is_none() && query.movie.is_none() && query.q.is_none() {
		return Err(BadQuery(
			"Name what to explain: `key`, `series`, `movie` or a title in `q`.".to_owned(),
		));
	}
	Ok(query)
}

/// Which kinds of item the query reaches.
fn kinds(query: &ExplainQuery) -> (bool, bool) {
	if let Some(key) = &query.key {
		let movie = key.starts_with("movie:");
		return (!movie, movie);
	}
	let episodes = query.series.is_some() || query.season.is_some() || query.episode.is_some();
	let movies = query.movie.is_some();
	match query.kind.as_deref() {
		Some("episode") => (!movies, false),
		Some("movie") => (false, !episodes),
		_ if episodes || movies => (episodes, movies),
		_ => (true, true),
	}
}

/// The tracked side of an item: `healer_items`, by column from `at`.
struct Tracked {
	key: Option<String>,
	state: Option<String>,
	state_since: Option<i64>,
	missing: bool,
	overdue: bool,
	due_at: Option<i64>,
	deadline_at: Option<i64>,
	cause: Option<String>,
	explanation: Option<String>,
	incident: Option<String>,
}

fn tracked(row: &Row<'_>, at: usize) -> Result<Tracked, octarr_core::db::rusqlite::Error> {
	Ok(Tracked {
		key: row.get(at)?,
		state: row.get(at + 1)?,
		state_since: row.get(at + 2)?,
		missing: row.get::<_, Option<i64>>(at + 3)?.unwrap_or(0) != 0,
		overdue: row.get::<_, Option<i64>>(at + 4)?.unwrap_or(0) != 0,
		due_at: row.get(at + 5)?,
		deadline_at: row.get(at + 6)?,
		cause: row.get(at + 7)?,
		explanation: row.get(at + 8)?,
		incident: row.get(at + 9)?,
	})
}

const TRACKED: &str = "i.key, i.state, i.state_since, i.missing, i.overdue, i.due_at,
	i.deadline_at, i.cause, i.explanation, i.incident";

/// The filter of the episodes; `?7` is now, `?6` whether every episode is listed or only the
/// aired ones with no file.
const EPISODES: &str = "
	FROM healer_episodes e
	JOIN healer_series s ON s.app = e.app AND s.id = e.series_id
	LEFT JOIN healer_seasons se ON se.app = e.app AND se.series_id = e.series_id
		AND se.number = e.season
	LEFT JOIN healer_items i ON i.app = e.app AND i.episode_id = e.id
	WHERE (?1 IS NULL OR e.app = ?1) AND (?2 IS NULL OR e.series_id = ?2)
		AND (?3 IS NULL OR e.season = ?3) AND (?4 IS NULL OR e.number = ?4)
		AND (?5 IS NULL OR s.title LIKE ?5 ESCAPE '\\')
		AND (?6 = 1 OR (e.has_file = 0 AND ((e.air_date IS NOT NULL AND e.air_date + max(0, s.runtime_minutes) * 60000 <= ?7)
			OR i.missing = 1 OR i.overdue = 1)))
		AND (?8 IS NULL OR i.key = ?8)";

const MOVIES: &str = "
	FROM healer_movies m
	LEFT JOIN healer_items i ON i.app = m.app AND i.movie_id = m.id
	WHERE (?1 IS NULL OR m.app = ?1) AND (?2 IS NULL OR m.id = ?2)
		AND (?3 IS NULL OR m.title LIKE ?3 ESCAPE '\\') AND (?4 IS NULL OR i.key = ?4)";

/// An item before its incident is looked up.
struct Found {
	item: ItemExplanation,
	tracked: Tracked,
	season_unmonitored: bool,
}

fn episodes(
	connection: &Connection,
	query: &ExplainQuery,
	now: i64,
) -> Result<(i64, Vec<Found>), DbError> {
	// A season needs to open even if all its episodes have files or have yet to air.
	let every = i64::from(query.key.is_some() || query.episode.is_some() || query.season.is_some());
	let pattern = query.q.as_deref().map(like);
	let params = octarr_core::db::rusqlite::params![
		query.app,
		query.series,
		query.season,
		query.episode,
		pattern,
		every,
		now,
		query.key,
	];
	let matched: i64 =
		connection.query_row(&format!("SELECT count(*) {EPISODES}"), params, |row| {
			row.get(0)
		})?;
	let mut statement = connection.prepare(&format!(
		"SELECT e.app, e.series_id, e.season, e.number, e.air_date, e.monitored, e.has_file,
			e.last_search_at, s.title, s.monitored, coalesce(se.monitored, 1), {TRACKED}
		{EPISODES}
		ORDER BY coalesce(i.overdue, 0) DESC, coalesce(i.missing, 0) DESC, s.title COLLATE NOCASE, e.app, e.season, e.number
		LIMIT {LISTED}"
	))?;
	let found = statement
		.query_map(params, |row| {
			let series_title: String = row.get(8)?;
			let season: i64 = row.get(2)?;
			let number: i64 = row.get(3)?;
			let series_monitored = row.get::<_, i64>(9)? != 0;
			let season_monitored = row.get::<_, i64>(10)? != 0;
			let tracked = tracked(row, 11)?;
			let monitored = row.get::<_, i64>(5)? != 0 && series_monitored && season_monitored;
			Ok(Found {
				season_unmonitored: series_monitored && !season_monitored && season > 0,
				item: ItemExplanation {
					key: tracked.key.clone(),
					app: row.get(0)?,
					kind: "episode".to_owned(),
					title: format!("{series_title} S{season:02}E{number:02}"),
					series_id: Some(row.get(1)?),
					season: Some(season),
					episode: Some(number),
					movie_id: None,
					state: String::new(),
					state_since: tracked.state_since,
					monitored,
					has_file: row.get::<_, i64>(6)? != 0,
					released_at: row.get(4)?,
					missing: tracked.missing,
					overdue: tracked.overdue,
					due_at: tracked.due_at,
					deadline_at: tracked.deadline_at,
					overdue_by_ms: None,
					last_search_at: row.get(7)?,
					cause: None,
					cause_title: None,
					stage: None,
					explanation: String::new(),
					why: String::new(),
					incident: None,
					evidence: Vec::new(),
					proposal: None,
				},
				tracked,
			})
		})?
		.collect::<Result<Vec<_>, _>>()?;

	Ok((matched, found))
}

fn movies(connection: &Connection, query: &ExplainQuery) -> Result<(i64, Vec<Found>), DbError> {
	let pattern = query.q.as_deref().map(like);
	let params = octarr_core::db::rusqlite::params![query.app, query.movie, pattern, query.key];
	let matched: i64 =
		connection.query_row(&format!("SELECT count(*) {MOVIES}"), params, |row| {
			row.get(0)
		})?;
	let mut statement = connection.prepare(&format!(
		"SELECT m.app, m.id, m.title, m.year, m.monitored, m.has_file,
			coalesce(m.digital_release, m.physical_release, m.in_cinemas), m.last_search_at,
			{TRACKED}
		{MOVIES}
		ORDER BY coalesce(i.overdue, 0) DESC, m.title COLLATE NOCASE, m.app
		LIMIT {LISTED}"
	))?;
	let found = statement
		.query_map(params, |row| {
			let title: String = row.get(2)?;
			let year: i64 = row.get(3)?;
			let tracked = tracked(row, 8)?;
			Ok(Found {
				season_unmonitored: false,
				item: ItemExplanation {
					key: tracked.key.clone(),
					app: row.get(0)?,
					kind: "movie".to_owned(),
					title: if year > 0 {
						format!("{title} ({year})")
					} else {
						title
					},
					series_id: None,
					season: None,
					episode: None,
					movie_id: Some(row.get(1)?),
					state: String::new(),
					state_since: tracked.state_since,
					monitored: row.get::<_, i64>(4)? != 0,
					has_file: row.get::<_, i64>(5)? != 0,
					released_at: row.get(6)?,
					missing: tracked.missing,
					overdue: tracked.overdue,
					due_at: tracked.due_at,
					deadline_at: tracked.deadline_at,
					overdue_by_ms: None,
					last_search_at: row.get(7)?,
					cause: None,
					cause_title: None,
					stage: None,
					explanation: String::new(),
					why: String::new(),
					incident: None,
					evidence: Vec::new(),
					proposal: None,
				},
				tracked,
			})
		})?
		.collect::<Result<Vec<_>, _>>()?;

	Ok((matched, found))
}

/// The incidents the items name, read once each.
fn incidents(
	connection: &Connection,
	keys: impl Iterator<Item = String>,
) -> Result<BTreeMap<String, (i64, Incident)>, DbError> {
	let mut statement =
		connection.prepare("SELECT body, state, id FROM healer_incidents WHERE key = ?1")?;
	let mut found = BTreeMap::new();
	for key in keys {
		if found.contains_key(&key) {
			continue;
		}
		let mut rows = statement.query([&key])?;
		if let Some(row) = rows.next()? {
			let body: String = row.get(0)?;
			let state: String = row.get(1)?;
			let id: i64 = row.get(2)?;
			if let Ok(mut incident) = serde_json::from_str::<Incident>(&body) {
				if state == "resolved" {
					incident.state = crate::diagnose::IncidentState::Resolved;
				}
				found.insert(key, (id, incident));
			}
		}
	}
	Ok(found)
}

/// The rest of an item's explanation, from what it is tracked as and its incident.
fn finish(
	found: Found,
	incidents: &BTreeMap<String, (i64, Incident)>,
	now: i64,
) -> ItemExplanation {
	let Found {
		mut item,
		tracked,
		season_unmonitored,
	} = found;
	let cause = tracked
		.cause
		.as_deref()
		.and_then(|id| Cause::from_id(id).ok())
		// An episode nobody tracks because its season is not monitored has its gap named too
		.or_else(|| {
			(season_unmonitored && !item.has_file && item.released_at.is_some_and(|at| at <= now))
				.then_some(Cause::UncoveredSeasons)
		});
	let incident = tracked.incident.as_ref().and_then(|key| {
		incidents
			.get(key)
			.map(|(id, incident)| (key, *id, incident))
	});

	item.state = tracked.state.unwrap_or_else(|| "unmonitored".to_owned());
	if item.state == "unmonitored" {
		item.monitored = false;
	}
	item.overdue_by_ms = item
		.overdue
		.then_some(item.deadline_at)
		.flatten()
		.map(|deadline| (now - deadline).max(0));
	item.cause = cause.map(|cause| cause.id().to_owned());
	item.cause_title = cause.map(|cause| cause.description().to_owned());
	item.stage = cause.map(|cause| cause.area().as_str().to_owned());
	item.explanation = tracked.explanation.unwrap_or_default();
	item.why = prose::why(
		&Facts {
			state: &item.state,
			monitored: item.monitored,
			has_file: item.has_file,
			released_at: item.released_at,
			missing: item.missing,
			overdue: item.overdue,
			deadline_at: item.deadline_at,
			cause,
			explanation: &item.explanation,
			season_unmonitored,
			proposal: incident.map(|(_, _, incident)| &incident.proposal),
			incident: incident.map(|(key, _, _)| key.as_str()),
		},
		now,
	);
	if item.explanation.is_empty() {
		item.explanation.clone_from(&item.why);
	}
	if let Some((key, id, incident)) = incident {
		item.incident = Some(IncidentLink {
			id,
			key: key.clone(),
			state: incident.state.as_str().to_owned(),
			cause: incident.cause.id().to_owned(),
		});
		item.evidence = prose::evidence(incident);
		item.proposal = Some(prose::shadow(&incident.proposal));
	}
	item
}

fn message(items: &[ItemExplanation], matched: i64) -> String {
	if items.is_empty() {
		return "Nothing matches: no such item, or nothing of it has aired and is without a file."
			.to_owned();
	}
	let missing = items.iter().filter(|item| !item.has_file).count();
	let overdue = items.iter().filter(|item| item.overdue).count();
	let unexplained = items
		.iter()
		.filter(|item| item.overdue && item.cause.is_none())
		.count();
	let listed = items.len();
	let first = if i64::try_from(listed).unwrap_or(i64::MAX) < matched {
		format!(", the first {listed} listed")
	} else {
		String::new()
	};
	format!(
		"{matched} item{} match{}{first}: {missing} without a file, {overdue} overdue, \
		 {unexplained} overdue with no named cause.",
		if matched == 1 { "" } else { "s" },
		if matched == 1 { "es" } else { "" }
	)
}

/// The answer of `GET /explain`, at `now`.
pub async fn explain(
	db: &ServiceDatabase,
	query: ExplainQuery,
	now: i64,
) -> Result<ExplainAnswer, DbError> {
	db.read(move |connection| {
		let (with_episodes, with_movies) = kinds(&query);
		let (mut matched, mut found) = if with_episodes {
			episodes(connection, &query, now)?
		} else {
			(0, Vec::new())
		};
		if with_movies {
			let (more, rows) = movies(connection, &query)?;
			matched += more;
			found.extend(rows);
		}
		let incidents = incidents(
			connection,
			found.iter().filter_map(|one| one.tracked.incident.clone()),
		)?;
		let mut items: Vec<ItemExplanation> = found
			.into_iter()
			.map(|one| finish(one, &incidents, now))
			.collect();
		// Overdue first, then the rest without a file, each group as the queries ordered it
		items.sort_by_key(|item| (!item.overdue, item.has_file));
		items.truncate(usize::try_from(LISTED).unwrap_or(usize::MAX));

		Ok(ExplainAnswer {
			message: message(&items, matched),
			last_full_at: super::last_full_at(connection)?,
			query,
			items,
			matched,
		})
	})
	.await
}
