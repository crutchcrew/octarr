//! The completeness report: every show, every season, monitored or not, with what has aired,
//! what has a file and what does not, and why each gap is there.
//!
//! The episode counts come from the episodes as the last read of the app gave them, at the time
//! of the request, so they are what a count by hand in the app finds: what has aired, has a file,
//! has none, and has none in a season nobody monitors are one count of the same rows at one
//! time. What the pass made of the items (missing, not due, queued, overdue) comes from its
//! season rows.
//!
//! The shows come a page at a time, by title. A cursor names the last show of a page, so a show
//! added or dropped meanwhile moves no other from one page to the next.

use std::collections::BTreeMap;

use octarr_core::db::rusqlite::{Connection, OptionalExtension as _, params};
use octarr_core::db::{DbError, ServiceDatabase};

use crate::cause::Cause;

use super::answers::{
	CompletenessAnswer, CompletenessQuery, CompletenessTotals, Gap, SeasonReport, ShowReport,
};
use super::query::{BadQuery, Values, like};

/// The most shows a page lists when `limit` is not given, and at all.
const LIMIT: i64 = 100;
const LIMIT_MOST: i64 = 500;

/// Where a page starts: after the show the healer numbers `item`, the number its items are keyed
/// by. A cursor is that number alone: it holds no app's name, which is the owner's text and may be
/// anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct After {
	item: i64,
}

/// What `GET /completeness` was asked, from its query, and where its page starts.
pub fn query(values: &Values) -> Result<(CompletenessQuery, Option<After>), BadQuery> {
	let after = values
		.given("after")?
		.map(|cursor| {
			cursor
				.parse()
				.ok()
				.filter(|item| *item >= 0)
				.map(|item| After { item })
				.ok_or_else(|| BadQuery("`after` is no cursor this list gave.".to_owned()))
		})
		.transpose()?;

	Ok((
		CompletenessQuery {
			app: values.text("app")?,
			series: values.number("series")?,
			q: values.text("q")?,
			incomplete: values.flag("incomplete")?,
			limit: values.limit(LIMIT, LIMIT_MOST)?,
			after: after.map(|after| after.item.to_string()),
		},
		after,
	))
}

/// Where a show sorts: by title whatever its case, then by app and id.
type Order = (String, String, i64);

/// Where the show `title` of `app`, `id` sorts.
fn order(title: &str, app: &str, id: i64) -> Order {
	(title.to_lowercase(), app.to_owned(), id)
}

/// How a season reads, in one word, as the library grid says it.
fn status(season: &SeasonReport) -> &'static str {
	if !season.monitored {
		if season.not_covered > 0 || (season.number > 0 && season.absent > 0) {
			"not_covered"
		} else {
			"unmonitored"
		}
	} else if season.missing > 0 || season.absent > 0 {
		"missing"
	} else if season.episodes > 0 && season.not_due == season.episodes {
		"not_due"
	} else if season.files >= season.episodes {
		"complete"
	} else {
		"partial"
	}
}

/// The shows the query names.
fn shows(connection: &Connection, query: &CompletenessQuery) -> Result<Vec<ShowReport>, DbError> {
	let mut statement = connection.prepare(
		"SELECT app, id, title, monitored, item_series FROM healer_series
		WHERE (?1 IS NULL OR app = ?1) AND (?2 IS NULL OR id = ?2)
			AND (?3 IS NULL OR title LIKE ?3 ESCAPE '\\')",
	)?;
	let mut found = statement
		.query_map(
			params![query.app, query.series, query.q.as_deref().map(like)],
			|row| {
				Ok(ShowReport {
					app: row.get(0)?,
					id: row.get(1)?,
					title: row.get(2)?,
					monitored: row.get::<_, i64>(3)? != 0,
					item: row.get(4)?,
					progress: crate::web::answers::SeriesProgress::default(),
					complete: true,
					verdict: String::new(),
					totals: CompletenessTotals::default(),
					seasons: Vec::new(),
				})
			},
		)?
		.collect::<Result<Vec<ShowReport>, _>>()?;
	found.sort_by_cached_key(|show| order(&show.title, &show.app, show.id));
	Ok(found)
}

type SeasonKey = (String, i64, i64);

/// The seasons of every show, and the gaps of each, by season.
type Library = (
	BTreeMap<SeasonKey, SeasonReport>,
	BTreeMap<SeasonKey, Vec<Gap>>,
);

/// Each show's seasons, counted from their episodes at `now`, with what the pass made of its
/// items, and every aired episode with no file with the cause of its gap.
///
/// It is one statement, so one snapshot of the tables: a pass that writes while it runs cannot
/// leave an episode counted as aired with no file and missing from the gaps, or the other way
/// round. A season nobody monitors leaves its aired episodes with no file not covered at `now`,
/// as the pass would count them then.
fn library(connection: &Connection, now: i64) -> Result<Library, DbError> {
	let mut statement = connection.prepare(
		"SELECT e.app, e.series_id, e.season, e.number, e.title, e.air_date, e.monitored,
			e.has_file, coalesce(s.monitored, 0), se.monitored, se.missing, se.not_due,
			se.queued, se.overdue, i.key, i.state, i.overdue, i.cause, i.explanation, s.runtime_minutes
		FROM healer_episodes e
		LEFT JOIN healer_series s ON s.app = e.app AND s.id = e.series_id
		LEFT JOIN healer_seasons se ON se.app = e.app AND se.series_id = e.series_id
			AND se.number = e.season
		LEFT JOIN healer_items i ON i.app = e.app AND i.episode_id = e.id
		ORDER BY e.app, e.series_id, e.season, e.number",
	)?;
	let mut seasons: BTreeMap<SeasonKey, SeasonReport> = BTreeMap::new();
	let mut gaps: BTreeMap<SeasonKey, Vec<Gap>> = BTreeMap::new();
	let mut rows = statement.query([])?;

	while let Some(row) = rows.next()? {
		let number: i64 = row.get(2)?;
		let key: SeasonKey = (row.get(0)?, row.get(1)?, number);
		let air_date: Option<i64> = row.get(5)?;
		let has_file = row.get::<_, i64>(7)? != 0;
		let series_monitored = row.get::<_, i64>(8)? != 0;
		let season_monitored = row.get::<_, Option<i64>>(9)?.unwrap_or(1) != 0;
		let runtime = row.get::<_, Option<i64>>(19)?.unwrap_or(0).max(0);
		let aired =
			air_date.is_some_and(|at| at.saturating_add(runtime.saturating_mul(60_000)) <= now);
		let season = seasons.entry(key.clone()).or_insert(SeasonReport {
			number,
			monitored: season_monitored,
			status: String::new(),
			episodes: 0,
			aired: 0,
			files: 0,
			absent: 0,
			missing: row.get::<_, Option<i64>>(10)?.unwrap_or(0),
			not_covered: 0,
			not_due: row.get::<_, Option<i64>>(11)?.unwrap_or(0),
			queued: row.get::<_, Option<i64>>(12)?.unwrap_or(0),
			overdue: row.get::<_, Option<i64>>(13)?.unwrap_or(0),
			gaps: Vec::new(),
		});
		season.episodes += 1;
		season.aired += i64::from(aired);
		season.files += i64::from(has_file);
		if has_file || !aired {
			continue;
		}
		season.absent += 1;
		season.not_covered += i64::from(!season_monitored && series_monitored && number > 0);

		let monitored = row.get::<_, i64>(6)? != 0 && series_monitored && season_monitored;
		let state: Option<String> = row.get(15)?;
		let stored: Option<String> = row.get(17)?;
		let cause = stored
			.as_deref()
			.and_then(|id| Cause::from_id(id).ok())
			.or_else(|| {
				(series_monitored && !season_monitored && number > 0)
					.then_some(Cause::UncoveredSeasons)
			});
		let explanation = row
			.get::<_, Option<String>>(18)?
			.filter(|text| !text.is_empty() && monitored)
			.unwrap_or_else(|| gap_explanation(series_monitored, season_monitored, monitored));
		gaps.entry(key).or_default().push(Gap {
			key: row.get(14)?,
			episode: row.get(3)?,
			title: row.get(4)?,
			aired_at: air_date,
			monitored,
			state: state
				.filter(|_| monitored)
				.unwrap_or_else(|| "unmonitored".to_owned()),
			overdue: row.get::<_, Option<i64>>(16)?.unwrap_or(0) != 0,
			cause_title: cause.map(|cause| cause.description().to_owned()),
			cause: cause.map(|cause| cause.id().to_owned()),
			explanation,
		});
	}
	Ok((seasons, gaps))
}

/// Why an aired episode with no file and no word of the pass on it is missing.
fn gap_explanation(series_monitored: bool, season_monitored: bool, monitored: bool) -> String {
	if !series_monitored {
		"Nobody monitors the series, so nothing looks for it.".to_owned()
	} else if !season_monitored {
		"Nobody monitors its season, so the app neither lists it as missing nor searches for it."
			.to_owned()
	} else if !monitored {
		"Nobody monitors the episode, so nothing looks for it.".to_owned()
	} else {
		"It has aired and has no file.".to_owned()
	}
}

fn add(totals: &mut CompletenessTotals, more: &CompletenessTotals) {
	totals.seasons += more.seasons;
	totals.seasons_unmonitored += more.seasons_unmonitored;
	totals.episodes += more.episodes;
	totals.aired += more.aired;
	totals.files += more.files;
	totals.missing += more.missing;
	totals.not_covered += more.not_covered;
	totals.absent += more.absent;
}

/// The show in one sentence.
fn verdict(show: &ShowReport) -> String {
	let totals = &show.totals;
	if show.complete {
		return format!(
			"Complete: all {} aired episodes in {} season{} have a file.",
			totals.aired - specials(show, |season| season.aired),
			totals.seasons,
			if totals.seasons == 1 { "" } else { "s" }
		);
	}
	let uncovered = if totals.not_covered > 0 {
		format!(
			", {} of them in {} season{} nobody monitors",
			totals.not_covered,
			totals.seasons_unmonitored,
			if totals.seasons_unmonitored == 1 {
				""
			} else {
				"s"
			}
		)
	} else {
		String::new()
	};
	format!(
		"Not complete: {} aired episode{} no file{uncovered}.",
		totals.absent,
		if totals.absent == 1 { " has" } else { "s have" }
	)
}

/// What the specials (season 0) add to a count; they are listed and not held against a show.
fn specials(show: &ShowReport, count: impl Fn(&SeasonReport) -> i64) -> i64 {
	show.seasons
		.iter()
		.filter(|season| season.number == 0)
		.map(count)
		.sum()
}

/// Where the page after the show `after` names starts in the order of the shows; a refusal when
/// the show is no longer in the library, as where it was cannot be known.
fn start(
	connection: &Connection,
	after: Option<&After>,
) -> Result<Result<Option<Order>, BadQuery>, DbError> {
	let Some(after) = after else {
		return Ok(Ok(None));
	};
	let show: Option<(String, String, i64)> = connection
		.query_row(
			"SELECT title, app, id FROM healer_series WHERE item_series = ?1",
			[after.item],
			|row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
		)
		.optional()?;

	Ok(show
		.map(|(title, app, id)| Some(order(&title, &app, id)))
		.ok_or_else(|| {
			BadQuery(
				"`after` names a show no longer in the library: start from the first page."
					.to_owned(),
			)
		}))
}

/// Moves the seasons of `show` out of `seasons` into it, and counts them into its totals.
fn fill(show: &mut ShowReport, seasons: &mut BTreeMap<SeasonKey, SeasonReport>) {
	let keys: Vec<SeasonKey> = seasons
		.range((show.app.clone(), show.id, i64::MIN)..=(show.app.clone(), show.id, i64::MAX))
		.map(|(key, _)| key.clone())
		.collect();
	for key in keys {
		let Some(mut season) = seasons.remove(&key) else {
			continue;
		};
		status(&season).clone_into(&mut season.status);
		let counted = season.number > 0;
		show.totals.seasons += i64::from(counted);
		show.totals.seasons_unmonitored +=
			i64::from(counted && !season.monitored && season.aired > 0);
		show.totals.episodes += season.episodes;
		show.totals.aired += season.aired;
		show.totals.files += season.files;
		show.totals.missing += season.missing;
		show.totals.not_covered += season.not_covered;
		if counted {
			show.totals.absent += season.absent;
		}
		show.seasons.push(season);
	}
	show.complete = show.totals.absent == 0;
	show.verdict = verdict(show);
}

/// The completeness report the query asks for, at `now`, from the page after `after`. A cursor
/// that names a show no longer in the library is turned down: where it was cannot be known.
pub async fn report(
	db: &ServiceDatabase,
	query: CompletenessQuery,
	after: Option<After>,
	now: i64,
) -> Result<Result<CompletenessAnswer, BadQuery>, DbError> {
	db.read(move |connection| {
		let start = match start(connection, after.as_ref())? {
			Ok(start) => start,
			Err(refused) => return Ok(Err(refused)),
		};
		let detailed = query.series.is_some() || query.q.is_some();
		let mut shows = shows(connection, &query)?;
		let (mut seasons, mut gaps) = library(connection, now)?;

		let mut progress = crate::store::series_progress(connection, now)?;
		for show in &mut shows {
			show.progress = progress
				.remove(&(show.app.clone(), show.id))
				.unwrap_or_default();
			fill(show, &mut seasons);
		}
		if query.incomplete {
			shows.retain(|show| !show.complete);
		}

		let mut totals = CompletenessTotals::default();
		for show in &shows {
			add(&mut totals, &show.totals);
		}
		let matched = i64::try_from(shows.len()).unwrap_or(i64::MAX);
		let shows_complete =
			i64::try_from(shows.iter().filter(|show| show.complete).count()).unwrap_or(i64::MAX);
		let limit = usize::try_from(query.limit).unwrap_or(usize::MAX);
		let mut page: Vec<ShowReport> = shows
			.into_iter()
			.filter(|show| {
				start
					.as_ref()
					.is_none_or(|start| order(&show.title, &show.app, show.id) > *start)
			})
			.take(limit.saturating_add(1))
			.collect();
		let next_cursor = if page.len() > limit {
			page.truncate(limit);
			page.last().map(|last| last.item.to_string())
		} else {
			None
		};
		// The gaps are listed for the shows of the page alone
		if detailed {
			for show in &mut page {
				for season in &mut show.seasons {
					season.gaps = gaps
						.remove(&(show.app.clone(), show.id, season.number))
						.unwrap_or_default();
				}
			}
		}
		let library_stale = connection.query_row(
			"SELECT coalesce(max(library_stale_since IS NOT NULL), 0)
			FROM healer_apps WHERE kind = 'sonarr'",
			[],
			|row| row.get::<_, i64>(0),
		)? != 0;

		Ok(Ok(CompletenessAnswer {
			last_full_at: super::last_full_at(connection)?,
			library_stale,
			detailed,
			totals,
			shows_complete,
			matched,
			shows: page,
			next_cursor,
			query,
		}))
	})
	.await
}
