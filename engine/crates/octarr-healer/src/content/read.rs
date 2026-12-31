//! Bulk reads over the mirror; list aggregation never retains episode detail.

use super::{
	Asked,
	answers::{
		ContentAnswer, ContentDetail, ContentDownload, ContentFile, ContentFilter, ContentItem,
		ContentKind, ContentSeason, ContentStatus, ContentStatusCount, ContentTab, ContentTabCount,
		ContentTitle,
	},
	status::{self, QueueState},
};
use octarr_core::db::{
	DbError, ServiceDatabase,
	rusqlite::{Connection, Row, params},
};
use std::collections::{BTreeMap, BTreeSet};

type TitleKey = (String, ContentKind, i64);
struct Queue {
	app: String,
	id: i64,
	/// The app's name for the download: a pack has a row for each episode, all with the same.
	pack: Option<String>,
	series: Option<i64>,
	episode: Option<i64>,
	movie: Option<i64>,
	season: Option<i64>,
	state: QueueState,
	download: ContentDownload,
}
fn cause_title(id: &str) -> String {
	crate::cause::Cause::from_id(id).map_or_else(|_| id.to_owned(), |c| c.description().to_owned())
}
fn queues(connection: &Connection) -> Result<Vec<Queue>, DbError> {
	let mut statement = connection.prepare(
		"SELECT q.app, q.id, q.kind, q.series_id, q.episode_id, q.movie_id, q.season,
			q.tracked_state, q.link, q.cause, q.title, q.client_name, q.size, q.sizeleft,
			q.messages, t.client, t.id, t.state, t.progress_permille, t.size, t.downloaded, t.seeds, q.tracked_status,
			q.download_id
		FROM healer_queue q
		LEFT JOIN healer_transfers t ON t.client = q.transfer_client AND t.id = q.transfer_id
		WHERE coalesce(q.movie_id, q.episode_id, q.series_id) IS NOT NULL ORDER BY q.app, q.id",
	)?;
	let rows = statement
		.query_map([], |r| {
			let client: Option<String> = r.get(15)?;
			let transfer: Option<String> = r.get(16)?;
			let size = r.get::<_, Option<i64>>(19)?.unwrap_or(r.get(12)?).max(0);
			let left = r
				.get::<_, Option<i64>>(20)?
				.map_or(r.get::<_, i64>(13)?, |done| size.saturating_sub(done))
				.max(0);
			let cause: Option<String> = r.get(9)?;
			let mut messages = Vec::new();
			for message in
				serde_json::from_str::<Vec<String>>(&r.get::<_, String>(14)?).unwrap_or_default()
			{
				if !messages.contains(&message) {
					messages.push(message);
				}
			}
			Ok(Queue {
				app: r.get(0)?,
				id: r.get(1)?,
				pack: r.get(23)?,
				series: r.get(3)?,
				episode: r.get(4)?,
				movie: r.get(5)?,
				season: r.get(6)?,
				state: QueueState {
					tracked: r.get(7)?,
					troubled: matches!(
						status::normalized(&r.get::<_, String>(22)?).as_str(),
						"warning" | "error"
					),
					ghost: r.get::<_, String>(8)? == "ghost",
					cause: cause.is_some(),
					transfer: r.get(17)?,
				},
				download: ContentDownload {
					reference: client
						.as_deref()
						.zip(transfer.as_deref())
						.map(|(c, id)| octarr_tentacles::download::transfer_reference(c, id)),
					client: client.or(r.get(11)?),
					release: r.get(10)?,
					state: r.get(17)?,
					progress: r
						.get::<_, Option<i64>>(18)?
						.unwrap_or_else(|| {
							if size > 0 {
								size.saturating_sub(left).saturating_mul(1000) / size
							} else {
								0
							}
						})
						.clamp(0, 1000),
					size,
					size_left: left,
					seeds: r.get(21)?,
					problem: cause.as_deref().map(cause_title),
					cause,
					messages,
				},
			})
		})?
		.collect::<Result<Vec<_>, _>>()?;
	Ok(rows)
}
#[derive(Default)]
struct Aggregate {
	counts: BTreeMap<ContentStatus, i64>,
	issues: i64,
	aired: i64,
	present: i64,
	next: Option<i64>,
	downloads: BTreeSet<usize>,
}
impl Aggregate {
	fn counts(&self) -> Vec<ContentStatusCount> {
		status::STATUSES
			.iter()
			.filter_map(|s| {
				self.counts.get(s).map(|count| ContentStatusCount {
					status: status::filter(*s),
					count: *count,
				})
			})
			.collect()
	}
	fn add(
		&mut self,
		status: ContentStatus,
		issue: bool,
		aired: bool,
		file: bool,
		next: Option<i64>,
		queue: &[usize],
	) {
		*self.counts.entry(status).or_default() += 1;
		self.issues += i64::from(issue);
		self.aired += i64::from(aired);
		self.present += i64::from(aired && file);
		if let Some(air) = next {
			self.next = Some(self.next.map_or(air, |old| old.min(air)));
		}
		self.downloads.extend(queue);
	}
	fn apply(&self, title: &mut ContentTitle, queue: &[Queue]) {
		title.statuses = self.counts();
		title.status = status::aggregate(&title.statuses, title.monitored);
		title.issues = self.issues;
		title.aired = self.aired;
		title.present = self.present;
		title.next_air_at = if title.kind == ContentKind::Series {
			self.next
		} else {
			None
		};
		title.downloads = downloads(&self.downloads, queue);
		// The items have them all
		for download in &mut title.downloads {
			download.messages.truncate(5);
		}
	}
}
fn downloads(indices: &BTreeSet<usize>, queue: &[Queue]) -> Vec<ContentDownload> {
	let mut seen = BTreeMap::new();
	let mut result: Vec<ContentDownload> = Vec::new();
	for &index in indices {
		let q = &queue[index];
		let key = q
			.download
			.reference
			.clone()
			.unwrap_or_else(|| match &q.pack {
				Some(pack) => format!("{}:pack:{pack}", q.app),
				None => format!("{}:{}", q.app, q.id),
			});
		let Some(&at) = seen.get(&key) else {
			seen.insert(key, result.len());
			result.push(q.download.clone());
			continue;
		};
		// A pack has a row for each episode, and what is wrong may be with a later one
		let first = &mut result[at];
		if first.cause.is_none() {
			first.cause.clone_from(&q.download.cause);
			first.problem.clone_from(&q.download.problem);
		}
		for message in &q.download.messages {
			if !first.messages.contains(message) {
				first.messages.push(message.clone());
			}
		}
	}
	result
}
fn title(r: &Row<'_>, kind: ContentKind) -> Result<ContentTitle, octarr_core::db::rusqlite::Error> {
	Ok(ContentTitle {
		app: r.get(0)?,
		id: r.get(1)?,
		kind,
		title: r.get(2)?,
		year: if kind == ContentKind::Movie {
			r.get::<_, Option<i64>>(4)?.filter(|y| *y > 0)
		} else {
			None
		},
		anime: kind == ContentKind::Series && r.get::<_, String>(4)? == "anime",
		monitored: r.get(3)?,
		status: ContentStatus::Upcoming,
		statuses: Vec::new(),
		issues: 0,
		aired: 0,
		present: 0,
		next_air_at: None,
		note: None,
		cause: None,
		downloads: Vec::new(),
	})
}
struct Mirror {
	titles: BTreeMap<TitleKey, ContentTitle>,
	seasons: BTreeMap<(String, i64, i64), ContentSeason>,
	movie: Option<ContentItem>,
	last: Option<i64>,
	library_stale: bool,
	queue_stale: bool,
	unmatched: i64,
}

// Columns after the inventory prefix are identical for episodes and movies.
const ITEM_COLUMNS: &str = "i.key, i.state, coalesce(i.overdue,0), i.explanation, i.cause, n.id,
	i.state_since, f.quality, f.size, f.resolution, f.video_codec, f.audio_codec, f.audio_languages,
	f.subtitles, f.cutoff_unmet";
fn file(r: &Row<'_>) -> Result<Option<ContentFile>, octarr_core::db::rusqlite::Error> {
	let Some(size) = r.get::<_, Option<i64>>(18)? else {
		return Ok(None);
	};
	Ok(Some(ContentFile {
		quality: r.get(17)?,
		size: size.max(0),
		resolution: r.get(19)?,
		video_codec: r.get(20)?,
		audio_codec: r.get(21)?,
		audio_languages: r.get(22)?,
		subtitles: r.get(23)?,
		cutoff_unmet: r.get(24)?,
	}))
}

fn metadata(connection: &Connection, selected: Option<&TitleKey>) -> Result<Mirror, DbError> {
	let mut lib = Mirror {
		titles: BTreeMap::new(),
		seasons: BTreeMap::new(),
		movie: None,
		last: connection.query_row(
			"SELECT max(finished_at) FROM healer_passes WHERE kind='full'",
			[],
			|r| r.get(0),
		)?,
		library_stale: false,
		queue_stale: false,
		unmatched: connection.query_row(
			"SELECT count(*) FROM healer_queue
			WHERE coalesce(movie_id, episode_id, series_id) IS NULL",
			[],
			|r| r.get(0),
		)?,
	};
	// One title is as old as its own app's last read; its downloads may be with any client
	(lib.library_stale, lib.queue_stale) = connection.query_row(
		"SELECT coalesce(max(kind IN ('sonarr','radarr') AND library_stale_since IS NOT NULL
				AND (?1 IS NULL OR name = ?1)),0),
			coalesce(max(queue_stale_since IS NOT NULL),0) FROM healer_apps",
		[selected.map(|(app, _, _)| app)],
		|r| Ok((r.get(0)?, r.get(1)?)),
	)?;
	// The rows of an app taken out of the configuration stay behind; the library is of those in it
	for (sql, kind) in [
		(
			"SELECT app,id,title,monitored,series_type FROM healer_series
			WHERE app IN (SELECT name FROM healer_apps)",
			ContentKind::Series,
		),
		(
			"SELECT app,id,title,monitored,year FROM healer_movies
			WHERE app IN (SELECT name FROM healer_apps)",
			ContentKind::Movie,
		),
	] {
		let mut stmt = connection.prepare(sql)?;
		for result in stmt.query_map([], |r| title(r, kind))? {
			let t = result?;
			lib.titles.insert((t.app.clone(), kind, t.id), t);
		}
	}
	read_seasons(connection, selected, &mut lib)?;
	Ok(lib)
}

fn queue_index(queue: &[Queue]) -> QueueIndex {
	let mut direct = BTreeMap::<TitleKey, Vec<usize>>::new();
	let mut packs: BTreeMap<(String, i64, Option<i64>), Vec<usize>> = BTreeMap::new();
	for (index, q) in queue.iter().enumerate() {
		if let Some(id) = q.movie {
			direct
				.entry((q.app.clone(), ContentKind::Movie, id))
				.or_default()
				.push(index);
		} else if let Some(id) = q.episode {
			direct
				.entry((q.app.clone(), ContentKind::Series, id))
				.or_default()
				.push(index);
		} else if let Some(id) = q.series {
			packs
				.entry((q.app.clone(), id, q.season))
				.or_default()
				.push(index);
		}
	}
	QueueIndex { direct, packs }
}

struct QueueIndex {
	direct: BTreeMap<TitleKey, Vec<usize>>,
	packs: BTreeMap<(String, i64, Option<i64>), Vec<usize>>,
}

fn read_seasons(
	connection: &Connection,
	selected: Option<&TitleKey>,
	lib: &mut Mirror,
) -> Result<(), DbError> {
	let mut stmt = connection.prepare(
		"SELECT app,series_id,number,monitored FROM healer_seasons ORDER BY app,series_id,number",
	)?;
	for row in stmt.query_map([], |r| {
		Ok((
			r.get::<_, String>(0)?,
			r.get::<_, i64>(1)?,
			r.get::<_, i64>(2)?,
			r.get::<_, bool>(3)?,
		))
	})? {
		let (app, id, number, monitored) = row?;
		if selected == Some(&(app.clone(), ContentKind::Series, id)) {
			lib.seasons.insert(
				(app, id, number),
				ContentSeason {
					number,
					monitored,
					status: ContentStatus::Upcoming,
					statuses: Vec::new(),
					issues: 0,
					aired: 0,
					present: 0,
					episodes: Vec::new(),
				},
			);
		}
	}
	drop(stmt);
	Ok(())
}

fn load(connection: &Connection, selected: Option<&TitleKey>) -> Result<Mirror, DbError> {
	// The service handle forbids transaction control. An unfinished read pins SQLite's implicit
	// read transaction, so every following statement sees the same committed mirror.
	let mut snapshot =
		connection.prepare("SELECT count(*) FROM healer_series UNION ALL SELECT 0")?;
	let mut pinned = snapshot.query([])?;
	let _ = pinned.next()?;
	let mut lib = metadata(connection, selected)?;
	let queue = queues(connection)?;
	let index = queue_index(&queue);
	let mut aggregates = BTreeMap::new();
	let mut season_aggregates = BTreeMap::new();
	let mut scan = Scan {
		selected,
		lib: &mut lib,
		queue: &queue,
		index: &index,
		aggregates: &mut aggregates,
		season_aggregates: &mut season_aggregates,
		now: octarr_core::db::unix_ms(),
	};
	scan.read(connection)?;
	for (position, row) in queue.iter().enumerate() {
		let owner = row
			.movie
			.map(|id| (ContentKind::Movie, id))
			.or_else(|| row.series.map(|id| (ContentKind::Series, id)));
		if let Some((kind, id)) = owner {
			let title = aggregates.entry((row.app.clone(), kind, id)).or_default();
			// No item carries it, so what is wrong with it is the title's own issue
			if title.downloads.insert(position)
				&& status::issue(ContentStatus::Upcoming, false, false, &[&row.state])
			{
				title.issues += 1;
			}
		}
	}

	for (key, t) in &mut lib.titles {
		aggregates.remove(key).unwrap_or_default().apply(t, &queue);
	}
	for (key, s) in &mut lib.seasons {
		let a = season_aggregates.remove(key).unwrap_or_default();
		s.statuses = a.counts();
		s.status = status::aggregate(&s.statuses, s.monitored);
		s.issues = a.issues;
		s.aired = a.aired;
		s.present = a.present;
	}
	Ok(lib)
}
pub(super) async fn list(
	db: &ServiceDatabase,
	Asked { tab, mut query }: Asked,
) -> Result<ContentAnswer, DbError> {
	db.read(move |connection| {
		let lib = load(connection, None)?;
		let search = |t: &&ContentTitle| {
			query.q.as_ref().is_none_or(|q| {
				let title = t.title.to_lowercase();
				q.split_whitespace()
					.all(|w| title.contains(&w.to_lowercase()))
			})
		};
		let all: Vec<_> = lib.titles.values().filter(search).collect();
		let holds = |tab| lib.titles.values().any(|t| super::tab_matches(t, tab));
		let listed = |tab, status| {
			all.iter()
				.filter(|t| super::tab_matches(t, tab) && super::matches(t, status))
				.count()
		};
		query.tab = tab.unwrap_or_else(|| {
			super::TABS
				.into_iter()
				.find(|tab| listed(*tab, query.status) > 0)
				.or_else(|| super::TABS.into_iter().find(|tab| holds(*tab)))
				.unwrap_or(ContentTab::Movies)
		});
		let tabs = super::TABS
			.into_iter()
			.filter(|tab| *tab == query.tab || holds(*tab))
			.map(|tab| ContentTabCount {
				tab,
				count: count(listed(tab, query.status)),
				issues: count(listed(tab, Some(ContentFilter::Issues))),
			})
			.collect();
		let mut filters = vec![ContentFilter::Issues];
		filters.extend(status::STATUSES.map(status::filter));
		let statuses = filters
			.into_iter()
			.filter_map(|status| {
				let n = count(listed(query.tab, Some(status)));
				(n > 0 || query.status == Some(status))
					.then_some(ContentStatusCount { status, count: n })
			})
			.collect();
		let mut titles: Vec<_> = all
			.into_iter()
			.filter(|t| super::tab_matches(t, query.tab) && super::matches(t, query.status))
			.cloned()
			.collect();
		titles.sort_by(|a, b| {
			super::rank(a)
				.cmp(&super::rank(b))
				.then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
				.then_with(|| a.app.cmp(&b.app))
				.then_with(|| a.id.cmp(&b.id))
		});
		let matched = count(titles.len());
		let pages = ((matched + query.per_page - 1) / query.per_page).max(1);
		query.page = query.page.min(pages);
		let start = usize::try_from((query.page - 1) * query.per_page).unwrap_or(0);
		let per = usize::try_from(query.per_page).unwrap_or(60);
		let titles = titles.into_iter().skip(start).take(per).collect();
		Ok(ContentAnswer {
			query,
			last_full_at: lib.last,
			library_stale: lib.library_stale,
			queue_stale: lib.queue_stale,
			tabs,
			statuses,
			matched,
			pages,
			titles,
			unmatched_downloads: lib.unmatched,
		})
	})
	.await
}
fn count(n: usize) -> i64 {
	i64::try_from(n).unwrap_or(i64::MAX)
}
pub(super) async fn detail(
	db: &ServiceDatabase,
	app: String,
	kind: ContentKind,
	id: i64,
) -> Result<Option<ContentDetail>, DbError> {
	db.read(move |connection| {
		let key = (app, kind, id);
		let mut lib = load(connection, Some(&key))?;
		let Some(title) = lib.titles.remove(&key) else {
			return Ok(None);
		};
		let mut seasons: Vec<_> = lib.seasons.into_values().collect();
		seasons.sort_by_key(|s| (s.number == 0, std::cmp::Reverse(s.number)));
		Ok(Some(ContentDetail {
			last_full_at: lib.last,
			library_stale: lib.library_stale,
			queue_stale: lib.queue_stale,
			title,
			seasons,
			movie: lib.movie,
		}))
	})
	.await
}

struct Classified {
	status: ContentStatus,
	state: Option<String>,
	issue: bool,
	overdue: bool,
	incident: Option<i64>,
	note: Option<String>,
}
struct Scan<'a> {
	selected: Option<&'a TitleKey>,
	lib: &'a mut Mirror,
	queue: &'a [Queue],
	index: &'a QueueIndex,
	aggregates: &'a mut BTreeMap<TitleKey, Aggregate>,
	season_aggregates: &'a mut BTreeMap<(String, i64, i64), Aggregate>,
	now: i64,
}
impl Scan<'_> {
	fn read(&mut self, connection: &Connection) -> Result<(), DbError> {
		// One title reads its own rows alone; the list reads every one
		let (of_series, of_movie) = if self.selected.is_some() {
			(
				"WHERE e.app=?1 AND e.series_id=?2",
				"WHERE m.app=?1 AND m.id=?2",
			)
		} else {
			("", "")
		};

		for (kind, sql) in [
			(
				ContentKind::Series,
				format!(
					"SELECT e.app, e.id, e.series_id, e.season, e.number, e.title, e.air_date,
						(e.monitored AND s.monitored AND coalesce(z.monitored,1)), e.has_file,
						s.runtime_minutes, {ITEM_COLUMNS}
					FROM healer_episodes e JOIN healer_series s ON s.app=e.app AND s.id=e.series_id
					LEFT JOIN healer_seasons z ON z.app=e.app AND z.series_id=e.series_id AND z.number=e.season
					LEFT JOIN healer_items i ON i.app=e.app AND i.episode_id=e.id
					LEFT JOIN healer_incidents n ON n.key=i.incident AND n.resolved_at IS NULL
					LEFT JOIN healer_files f ON f.app=e.app AND f.kind='episode' AND f.id=e.file_id
					{of_series}
					ORDER BY e.app,e.series_id,e.season,e.number,e.id"
				),
			),
			(
				ContentKind::Movie,
				format!(
					"SELECT m.app, m.id, m.id, NULL, NULL, NULL,
						coalesce(min(m.digital_release,m.physical_release),m.digital_release,
							m.physical_release,m.in_cinemas), m.monitored, m.has_file, 0, {ITEM_COLUMNS}
					FROM healer_movies m
					LEFT JOIN healer_items i ON i.app=m.app AND i.movie_id=m.id
					LEFT JOIN healer_incidents n ON n.key=i.incident AND n.resolved_at IS NULL
					LEFT JOIN healer_files f ON f.app=m.app AND f.kind='movie' AND f.id=m.file_id
					{of_movie}
					ORDER BY m.app,m.id"
				),
			),
		] {
			let mut statement = connection.prepare(&sql)?;
			let mut rows = match self.selected {
				Some((_, wanted, _)) if *wanted != kind => continue,
				Some((app, _, id)) => statement.query(params![app, id])?,
				None => statement.query([])?,
			};
			while let Some(r) = rows.next()? {
				self.consume(r, kind)?;
			}
		}
		Ok(())
	}
	fn consume(&mut self, r: &Row<'_>, kind: ContentKind) -> Result<(), DbError> {
		let app: String = r.get(0)?;
		let id: i64 = r.get(1)?;
		let parent: i64 = r.get(2)?;
		let season: Option<i64> = r.get(3)?;
		let key = (app.clone(), kind, parent);
		let monitored: bool = r.get(7)?;
		let has_file: bool = r.get(8)?;
		let air: Option<i64> = r.get(6)?;
		let runtime = r.get::<_, i64>(9)?.max(0).saturating_mul(60_000);
		let aired = air.is_some_and(|air| air.saturating_add(runtime) <= self.now)
			|| (kind == ContentKind::Movie && has_file);
		let mut indices = self
			.index
			.direct
			.get(&(app.clone(), kind, id))
			.cloned()
			.unwrap_or_default();
		if kind == ContentKind::Series {
			indices.extend(
				self.index
					.packs
					.get(&(app.clone(), parent, season))
					.into_iter()
					.flatten(),
			);
			// Nobody can tell which episodes it is for, but not ones that have yet to air
			if season.is_some() && aired {
				indices.extend(
					self.index
						.packs
						.get(&(app.clone(), parent, None))
						.into_iter()
						.flatten(),
				);
			}
		}
		let queue_states: Vec<_> = indices.iter().map(|&i| &self.queue[i].state).collect();
		let state: Option<String> = r.get(11)?;
		let state = state.filter(|s| s != "unmonitored" && monitored);
		let status = status::item(has_file, monitored, aired, state.as_deref(), &queue_states);
		let overdue: bool = r.get(12)?;
		let incident: Option<i64> = r.get(15)?;
		let issue = status::issue(status, overdue, incident.is_some(), &queue_states);
		let explanation: Option<String> = r.get(13)?;
		let note = explanation.filter(|s| {
			!s.is_empty()
				&& (issue
					|| !matches!(
						status,
						ContentStatus::Available
							| ContentStatus::Upcoming
							| ContentStatus::Unmonitored
					))
		});
		let counted = season != Some(0) || monitored || has_file || !indices.is_empty();
		if counted {
			self.aggregates.entry(key.clone()).or_default().add(
				status,
				issue,
				aired,
				has_file,
				air.filter(|air| *air > self.now),
				&indices,
			);
			if let Some(season) = season {
				self.season_aggregates
					.entry((app.clone(), parent, season))
					.or_default()
					.add(
						status,
						issue,
						aired,
						has_file,
						air.filter(|air| *air > self.now),
						&indices,
					);
			}
		}
		if let Some(title) = self.lib.titles.get_mut(&key)
			&& (kind == ContentKind::Movie
				|| (issue && counted && title.note.is_none() && title.cause.is_none()))
		{
			title.note.clone_from(&note);
			title.cause = r.get(14)?;
		}
		if self.selected == Some(&key) {
			self.keep_detail(
				r,
				&indices,
				Classified {
					status,
					state,
					issue,
					overdue,
					incident,
					note,
				},
			)?;
		}
		Ok(())
	}

	fn keep_detail(
		&mut self,
		r: &Row<'_>,
		indices: &[usize],
		facts: Classified,
	) -> Result<(), DbError> {
		let Classified {
			status,
			state,
			issue,
			overdue,
			incident,
			note,
		} = facts;
		let app: String = r.get(0)?;
		let id = r.get(1)?;
		let parent = r.get(2)?;
		let season: Option<i64> = r.get(3)?;
		let air = r.get(6)?;
		let monitored = r.get(7)?;

		let cause: Option<String> = r.get(14)?;
		let item = ContentItem {
			id,
			key: r.get(10)?,
			season,
			number: r.get(4)?,
			title: r.get(5)?,
			air_date: air,
			monitored,
			status,
			state,
			issue,
			overdue,
			note,
			cause_title: cause.as_deref().map(cause_title),
			cause,
			incident_id: incident,
			since: r.get(16)?,
			file: file(r)?,
			downloads: downloads(&indices.iter().copied().collect(), self.queue),
		};
		if let Some(season) = season {
			self.lib
				.seasons
				.entry((app, parent, season))
				.or_insert_with(|| ContentSeason {
					number: season,
					monitored,
					status: ContentStatus::Upcoming,
					statuses: Vec::new(),
					issues: 0,
					aired: 0,
					present: 0,
					episodes: Vec::new(),
				})
				.episodes
				.push(item);
		} else {
			self.lib.movie = Some(item);
		}
		Ok(())
	}
}
