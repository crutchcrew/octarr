//! The search playbooks: one paced interactive search at a time, chosen by the planner in its
//! priority order, and what it found turned into grabs, pack-aware. Never a search for everything
//! missing at once: each pass runs at most the one search the pacing allows.

use std::collections::{BTreeSet, HashMap};

use octarr_core::actions::Target;
use octarr_tentacles::sonarr::Release as Found;
use serde_json::json;

use super::catalogue::{self, Spec};
use super::detect::{Done, Step};
use super::handlers::GrabParams;
use super::pipeline::{Pipeline, PortError, Scope};
use super::world::{ItemView, Rules, World};
use crate::search::{
	GrabKind, IndexerId, IndexerStatus, Need, Pacing, Planner, Position, QueueHealth, Release,
	ResultCache, SearchLedger, SearchQuery, SearchRecord, SeasonScope, Selection, SelectionPolicy,
	Situation, Tier, Wanted, select_item, select_season,
};
use crate::state::{ItemKey, SearchObservation, SearchOutcome, Timestamp};

/// What the search playbooks remember between passes.
#[derive(Debug, Default)]
pub struct Memory {
	pacing: Pacing,
	ledger: SearchLedger,
	cache: ResultCache,
	/// The last search of each item.
	last: HashMap<(String, ItemKey), SearchObservation>,
	/// The seasons whose season search found no pack, so only singles are left.
	singles: BTreeSet<(String, i64, i64)>,
	/// The items whose starving behind upgrades was reported.
	starved: BTreeSet<(String, ItemKey)>,
}

/// One planned search and what it is for.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Chosen {
	app: String,
	query: SearchQuery,
	tier: Tier,
	items: Vec<ItemKey>,
	/// Upgrades the plan holds behind it.
	upgrades_waiting: usize,
}

fn at(ms: i64) -> Timestamp {
	Timestamp::from_unix_seconds(ms.div_euclid(1000))
}

fn id_of(value: i64) -> u64 {
	u64::try_from(value).unwrap_or_default()
}

fn signed(value: u64) -> i64 {
	i64::try_from(value).unwrap_or(i64::MAX)
}

impl Memory {
	/// The items of `app` as the planner takes them.
	fn wanted(&self, world: &World, app: &str) -> Vec<Wanted> {
		world
			.items
			.iter()
			.filter(|item| item.app == app)
			.map(|item| {
				let queued = world.rows.iter().find(|row| {
					row.app == item.app
						&& ((item.episode_id.is_some() && row.episode_id == item.episode_id)
							|| (item.movie_id.is_some() && row.movie_id == item.movie_id))
				});
				let queue = match queued {
					None => QueueHealth::Absent,
					Some(row) if row.cause.is_some() => QueueHealth::Blocked,
					Some(_) => QueueHealth::Healthy,
				};
				let has_files = item
					.series_id
					.and_then(|series| world.series_with_files.get(&(item.app.clone(), series)))
					.copied()
					.unwrap_or(true);

				Wanted {
					key: item.key,
					position: match (item.season, item.number) {
						(Some(season), Some(number)) => Some(Position {
							season: u32::try_from(season).unwrap_or_default(),
							episode: u32::try_from(number).unwrap_or_default(),
						}),
						_ => None,
					},
					due_at: item.due_at.map(at),
					need: if item.missing {
						Need::Missing
					} else {
						Need::Cutoff
					},
					last_search: self.last.get(&(item.app.clone(), item.key)).copied(),
					queue,
					series_has_files: has_files,
				}
			})
			.collect()
	}

	/// The one search to run now, across every arr: the most urgent of their plans.
	fn choose(&self, world: &World) -> Option<Chosen> {
		let apps: BTreeSet<&str> = world.items.iter().map(|item| item.app.as_str()).collect();
		let now = at(world.now);
		let mut best: Option<Chosen> = None;

		for app in apps {
			let plan = Planner::default().plan(&self.wanted(world, app), &self.cache, now);
			let upgrades = plan
				.queries
				.iter()
				.filter(|query| matches!(query.tier, Tier::StopgapUpgrade | Tier::CutoffUpgrade))
				.count();

			if let Some(next) = plan.next_search()
				&& best.as_ref().is_none_or(|best| next.tier < best.tier)
			{
				best = Some(Chosen {
					app: app.to_owned(),
					query: next.query,
					tier: next.tier,
					items: next.items.clone(),
					upgrades_waiting: upgrades,
				});
			}
		}

		best
	}

	/// Remembers what the search for `items` came to.
	fn record(&mut self, app: &str, items: &[ItemKey], outcome: SearchOutcome, now: i64) {
		for key in items {
			let before = self.last.get(&(app.to_owned(), *key)).copied();
			let same = before.filter(|last| last.outcome == outcome);

			self.last.insert(
				(app.to_owned(), *key),
				SearchObservation {
					finished_at: at(now),
					outcome,
					fruitless: if outcome == SearchOutcome::Grabbed {
						0
					} else {
						before.map_or(1, |last| last.fruitless + 1)
					},
					outcome_run: same.map_or(1, |last| last.outcome_run + 1),
					outcome_since: same.and_then(|last| last.outcome_since).or(Some(at(now))),
				},
			);
		}
	}
}

/// What a search found, as the selection reads it: each release with the episode ids it holds.
fn releases(found: &[Found], world: &World, app: &str, series: Option<i64>) -> Vec<Release> {
	found
		.iter()
		.filter(|release| !release.guid.is_empty())
		.map(|release| {
			let episodes = release
				.episode_numbers
				.iter()
				.filter_map(|number| {
					world.items.iter().find(|item| {
						item.app == app
							&& item.series_id == series
							&& item.season == release.season_number
							&& item.number == Some(*number)
					})
				})
				.filter_map(|item| item.episode_id.map(id_of))
				.collect();
			let resolution = release
				.quality
				.as_ref()
				.and_then(|quality| quality.quality.as_ref())
				.map_or(0, |quality| quality.resolution);

			Release {
				guid: release.guid.clone(),
				indexer: IndexerId(u32::try_from(release.indexer_id).unwrap_or_default()),
				approved: release.approved && !release.rejected,
				quality_rank: i32::try_from(resolution).unwrap_or_default(),
				custom_format_score: i32::try_from(release.custom_format_score).unwrap_or_default(),
				seeders: release.seeders,
				full_season: release.full_season,
				episodes,
			}
		})
		.collect()
}

/// Which playbook grabs `kind` for a search of `chosen`.
fn spec_of(chosen: &Chosen, kind: GrabKind, singles_exhausted: bool) -> Spec {
	match (chosen.tier, kind, chosen.query) {
		(Tier::NewlyDue, ..) => catalogue::RELEASE_NIGHT,
		(Tier::StopgapUpgrade | Tier::CutoffUpgrade, ..) => catalogue::UPGRADE,
		(_, GrabKind::Pack, _) if singles_exhausted => catalogue::PACK_ONLY,
		(_, GrabKind::Pack, _) => catalogue::PACK_BEATS_SINGLES,
		(_, GrabKind::Single, SearchQuery::Episode { .. }) => catalogue::SINGLES_ONLY,
		_ => catalogue::SEARCH_OVERDUE,
	}
}

/// The grab of one release the selection picked.
fn grab_step(
	spec: Spec,
	app: &str,
	found: &Found,
	chosen: &Chosen,
	covers: &[ItemKey],
	world: &World,
) -> Step {
	let episodes: Vec<i64> = covers
		.iter()
		.filter_map(|key| match key {
			ItemKey::Episode { episode, .. } => Some(signed(*episode)),
			ItemKey::Movie { .. } => None,
		})
		.collect();
	let movie = covers.iter().find_map(|key| match key {
		ItemKey::Movie { movie } => Some(signed(*movie)),
		ItemKey::Episode { .. } => None,
	});
	let series = chosen.query.series_id().map(signed);
	let season = match chosen.query {
		SearchQuery::Season { season_number, .. } => Some(i64::from(season_number)),
		_ => world
			.items
			.iter()
			.find(|item| {
				item.app == app && item.episode_id.is_some_and(|id| episodes.contains(&id))
			})
			.and_then(|item| item.season),
	};
	let params = GrabParams {
		app: app.to_owned(),
		indexer_id: found.indexer_id,
		guid: found.guid.clone(),
		title: found.title.clone(),
		info_hash: found.info_hash.clone(),
		series_id: series,
		season,
		episodes,
		movie_id: movie,
		size: found.size,
		upgrade: matches!(chosen.tier, Tier::StopgapUpgrade | Tier::CutoffUpgrade),
	};
	let title = found.title.as_deref().unwrap_or("a release");

	Step {
		spec,
		proposal: octarr_core::actions::Proposal::new(
			spec.name,
			found.target(),
			format!("Grab {title}"),
		)
		.params(json!(params)),
	}
}

/// The scope an app's search takes for `query`.
fn scope_of(query: SearchQuery) -> Scope {
	match query {
		SearchQuery::Season {
			series_id,
			season_number,
		} => Scope::Season {
			series: signed(series_id),
			season: i64::from(season_number),
		},
		SearchQuery::Episode { episode_id, .. } => Scope::Episode(signed(episode_id)),
		SearchQuery::Movie { movie_id } => Scope::Movie(signed(movie_id)),
	}
}

impl Memory {
	/// Whether the pacing lets a search of `query` start now; if so, it is counted as started.
	fn clear(&mut self, world: &World, query: SearchQuery) -> bool {
		let now = at(world.now);
		let indexers = [IndexerStatus::available(IndexerId(0))];
		let active = world
			.transfers
			.iter()
			.filter(|transfer| transfer.active())
			.count();
		let situation = Situation {
			now,
			history: &self.ledger,
			indexers: &indexers,
			active_downloads: u32::try_from(active).unwrap_or(u32::MAX),
			in_flight: false,
			seed: u64::try_from(world.now).unwrap_or_default(),
		};
		let Ok(clearance) = self.pacing.check(&situation) else {
			return false;
		};

		self.ledger.record(
			&self.pacing,
			&SearchRecord {
				started_at: now,
				indexers: clearance.charge,
			},
		);
		self.cache.record(query, now);
		true
	}

	/// What to grab of `releases` for `chosen`, and whether only singles were left to try.
	fn select(&self, world: &World, chosen: &Chosen, releases: &[Release]) -> (Selection, bool) {
		let SearchQuery::Season {
			series_id,
			season_number,
		} = chosen.query
		else {
			let selection = chosen.items.first().map_or_else(Selection::default, |key| {
				select_item(*key, releases, SelectionPolicy::default())
			});

			return (selection, false);
		};
		let missing: Vec<u64> = chosen
			.items
			.iter()
			.filter_map(|key| match key {
				ItemKey::Episode { episode, .. } => Some(*episode),
				ItemKey::Movie { .. } => None,
			})
			.collect();
		let aired = world
			.seasons
			.iter()
			.find(|season| {
				season.app == chosen.app
					&& season.series_id == signed(series_id)
					&& season.number == i64::from(season_number)
			})
			.map_or(0, |season| season.aired);
		let exhausted = self.singles.contains(&(
			chosen.app.clone(),
			signed(series_id),
			i64::from(season_number),
		));
		let scope = SeasonScope {
			series_id,
			season_number,
			missing: &missing,
			aired_episodes: aired,
			singles_exhausted: exhausted,
		};

		(
			select_season(&scope, releases, SelectionPolicy::default()),
			exhausted,
		)
	}

	/// Records what the search of `chosen` came to for each of its items, and returns the items
	/// grabbed and the ones only refused releases held.
	fn settle(
		&mut self,
		world: &World,
		chosen: &Chosen,
		selection: &Selection,
	) -> (BTreeSet<ItemKey>, BTreeSet<ItemKey>) {
		// A season search with no pack sends the leftovers to searches of their own
		if let SearchQuery::Season {
			series_id,
			season_number,
		} = chosen.query
			&& !selection.fallback.is_empty()
		{
			self.singles.insert((
				chosen.app.clone(),
				signed(series_id),
				i64::from(season_number),
			));
		}

		let grabbed: BTreeSet<ItemKey> = selection
			.grabs
			.iter()
			.flat_map(|grab| grab.covers.iter().copied())
			.collect();
		let rejected: BTreeSet<ItemKey> = selection
			.unresolved
			.iter()
			.filter(|unresolved| unresolved.evidence.outcome() == Some(SearchOutcome::OnlyRejected))
			.map(|unresolved| unresolved.key)
			.collect();

		for key in &chosen.items {
			let outcome = if grabbed.contains(key) {
				SearchOutcome::Grabbed
			} else if rejected.contains(key) {
				SearchOutcome::OnlyRejected
			} else {
				SearchOutcome::NothingFound
			};
			self.record(&chosen.app, &[*key], outcome, world.now);
		}

		(grabbed, rejected)
	}
}

/// Runs the one search the pacing allows now, if any, and returns what to propose: the grabs it
/// found, the stuck row that blocks them, or the report that a release night waits for a release
/// its profile takes.
///
/// # Errors
///
/// The search's [`PortError`]: nothing is proposed, and the item is searched again on its turn.
pub async fn search(
	world: &World,
	rules: &Rules,
	memory: &mut Memory,
	pipeline: &dyn Pipeline,
	done: &Done,
) -> Result<Vec<Step>, PortError> {
	// Under the disk floor no new grab is made: the disk playbook holds the largest instead
	if world.clients.iter().any(|client| {
		client
			.free_space
			.is_some_and(|free| free < rules.disk_floor)
	}) {
		return Ok(Vec::new());
	}

	let Some(chosen) = memory.choose(world) else {
		return Ok(Vec::new());
	};
	if !memory.clear(world, chosen.query) {
		return Ok(Vec::new());
	}

	let found = pipeline
		.releases(&chosen.app, scope_of(chosen.query))
		.await?;
	let series = chosen.query.series_id().map(signed);
	let (selection, exhausted) = memory.select(
		world,
		&chosen,
		&releases(&found, world, &chosen.app, series),
	);
	let mut steps = Vec::new();

	for grab in &selection.grabs {
		let Some(release) = found.iter().find(|release| {
			release.guid == grab.guid && i64::from(grab.indexer.0) == release.indexer_id
		}) else {
			continue;
		};

		// A release grabbed as often as one may be is a loop, which the loop playbook stops
		if release
			.title
			.as_ref()
			.and_then(|title| done.grabs.get(title))
			.is_some_and(|grabs| *grabs >= rules.loop_grabs)
		{
			continue;
		}

		let spec = spec_of(&chosen, grab.kind, exhausted);
		steps.push(grab_step(
			spec,
			&chosen.app,
			release,
			&chosen,
			&grab.covers,
			world,
		));
	}

	// A season search with no pack sends the leftovers to searches of their own
	if let SearchQuery::Season {
		series_id,
		season_number,
	} = chosen.query
		&& !selection.fallback.is_empty()
	{
		memory.singles.insert((
			chosen.app.clone(),
			signed(series_id),
			i64::from(season_number),
		));
	}

	let (grabbed, rejected) = memory.settle(world, &chosen, &selection);

	// Release night with only releases the profile refuses: wait on the short ladder, and take
	// no stopgap inside the window
	if chosen.tier == Tier::NewlyDue {
		for key in rejected.iter().filter(|key| !grabbed.contains(key)) {
			steps.push(wait_step(&chosen.app, *key));
		}
	}

	// Missing items went ahead of upgrades the plan holds back: said once per item
	if matches!(chosen.tier, Tier::NewlyDue | Tier::BacklogMissing) && chosen.upgrades_waiting > 0 {
		for key in &chosen.items {
			if memory.starved.insert((chosen.app.clone(), *key)) {
				steps.push(starved_step(&chosen, *key));
			}
		}
	}

	Ok(steps)
}

fn key_target(key: ItemKey) -> Target {
	match key {
		ItemKey::Episode { episode, .. } => Target::new("episode", episode.to_string()),
		ItemKey::Movie { movie } => Target::new("movie", movie.to_string()),
	}
}

fn wait_step(app: &str, key: ItemKey) -> Step {
	Step {
		spec: catalogue::RELEASE_NIGHT_WAIT,
		proposal: octarr_core::actions::Proposal::new(
			catalogue::RELEASE_NIGHT_WAIT.name,
			key_target(key),
			"Holding until the profile takes a release; the planner tries again on its release-night ladder",
		)
		.params(json!({ "app": app })),
	}
}

fn starved_step(chosen: &Chosen, key: ItemKey) -> Step {
	Step {
		spec: catalogue::STARVATION,
		proposal: octarr_core::actions::Proposal::new(
			catalogue::STARVATION.name,
			key_target(key),
			format!(
				"Searched a missing item ahead of {} upgrade searches",
				chosen.upgrades_waiting
			),
		)
		.params(json!({ "app": chosen.app })),
	}
}

/// The items of `world` an agent's "fill this season" names: the missing episodes of one season.
#[must_use]
pub fn season_items<'a>(
	world: &'a World,
	app: &str,
	series: i64,
	season: i64,
) -> Vec<&'a ItemView> {
	world
		.items
		.iter()
		.filter(|item| {
			item.app == app
				&& item.series_id == Some(series)
				&& item.season == Some(season)
				&& item.missing
		})
		.collect()
}

/// Only the app's own ids belong in a search or a proposed grab. The stored key also
/// includes the app instance, so it is used solely to identify the item in the snapshot.
pub(super) async fn fill_item(
	world: &World,
	pipeline: &dyn Pipeline,
	item: &ItemView,
) -> Result<Vec<Step>, PortError> {
	let (query, key) = match (item.series_id, item.episode_id, item.movie_id) {
		(Some(series), Some(episode), None) => (
			SearchQuery::Episode {
				series_id: id_of(series),
				episode_id: id_of(episode),
			},
			ItemKey::Episode {
				series: id_of(series),
				episode: id_of(episode),
			},
		),
		(None, None, Some(movie)) => (
			SearchQuery::Movie {
				movie_id: id_of(movie),
			},
			ItemKey::Movie {
				movie: id_of(movie),
			},
		),
		_ => return Ok(Vec::new()),
	};
	let chosen = Chosen {
		app: item.app.clone(),
		query,
		tier: Tier::BacklogMissing,
		items: vec![key],
		upgrades_waiting: 0,
	};
	let found = pipeline.releases(&item.app, scope_of(query)).await?;
	let selection = select_item(
		key,
		&releases(&found, world, &item.app, item.series_id),
		SelectionPolicy::default(),
	);
	Ok(selection
		.grabs
		.iter()
		.filter_map(|grab| {
			let release = found.iter().find(|release| {
				release.guid == grab.guid && i64::from(grab.indexer.0) == release.indexer_id
			})?;
			Some(grab_step(
				catalogue::SEARCH_OVERDUE,
				&item.app,
				release,
				&chosen,
				&grab.covers,
				world,
			))
		})
		.collect())
}

/// The grabs a search of one season found for an agent, pack-aware, under `spec`, each one
/// release: never a search of everything.
///
/// # Errors
///
/// The search's [`PortError`].
pub async fn fill_season(
	world: &World,
	pipeline: &dyn Pipeline,
	app: &str,
	series: i64,
	season: i64,
	spec: Spec,
) -> Result<Vec<Step>, PortError> {
	let items = season_items(world, app, series, season);
	let chosen = Chosen {
		app: app.to_owned(),
		query: SearchQuery::Season {
			series_id: id_of(series),
			season_number: u32::try_from(season).unwrap_or_default(),
		},
		tier: Tier::BacklogMissing,
		items: items.iter().map(|item| item.key).collect(),
		upgrades_waiting: 0,
	};

	if chosen.items.is_empty() {
		return Ok(Vec::new());
	}

	let found = pipeline
		.releases(app, Scope::Season { series, season })
		.await?;
	let missing: Vec<u64> = items
		.iter()
		.filter_map(|item| item.episode_id.map(id_of))
		.collect();
	let aired = world
		.seasons
		.iter()
		.find(|entry| entry.app == app && entry.series_id == series && entry.number == season)
		.map_or(u32::try_from(missing.len()).unwrap_or(u32::MAX), |entry| {
			entry.aired
		});
	let scope = SeasonScope {
		series_id: id_of(series),
		season_number: u32::try_from(season).unwrap_or_default(),
		missing: &missing,
		aired_episodes: aired,
		singles_exhausted: false,
	};
	let selection = select_season(
		&scope,
		&releases(&found, world, app, Some(series)),
		SelectionPolicy::default(),
	);

	Ok(selection
		.grabs
		.iter()
		.filter_map(|grab| {
			let release = found.iter().find(|release| {
				release.guid == grab.guid && i64::from(grab.indexer.0) == release.indexer_id
			})?;

			Some(grab_step(spec, app, release, &chosen, &grab.covers, world))
		})
		.collect())
}
