use std::time::Duration;

use super::*;
use crate::search::priority::{Need, Position};
use crate::state::{SearchObservation, SearchOutcome};

const NOW: Timestamp = Timestamp::from_unix_seconds(1_800_000_000);
const HOUR: Duration = Duration::from_hours(1);
const DAY: Duration = Duration::from_hours(24);

fn ago(duration: Duration) -> Timestamp {
	NOW.saturating_sub(duration)
}

/// Episode ids are made from the series, season and number so a failing test reads at once:
/// series 3, season 2, episode 5 is `3_02_05`.
fn episode(series: u64, season: u32, number: u32) -> Wanted {
	Wanted::missing(
		ItemKey::Episode {
			series,
			episode: series * 10_000 + u64::from(season) * 100 + u64::from(number),
		},
		Some(Position {
			season,
			episode: number,
		}),
		Some(ago(30 * DAY)),
	)
}

fn movie(id: u64) -> Wanted {
	Wanted::missing(ItemKey::Movie { movie: id }, None, Some(ago(30 * DAY)))
}

fn searched(item: Wanted, at: Timestamp, outcome: SearchOutcome, run: u32) -> Wanted {
	Wanted {
		last_search: Some(SearchObservation {
			finished_at: at,
			outcome,
			fruitless: run,
			outcome_run: run,
			outcome_since: Some(at),
		}),
		..item
	}
}

fn plan(items: &[Wanted]) -> Plan {
	Planner::default().plan(items, &ResultCache::default(), NOW)
}

fn queries(plan: &Plan) -> Vec<SearchQuery> {
	plan.queries.iter().map(|planned| planned.query).collect()
}

fn season(series_id: u64, season_number: u32) -> SearchQuery {
	SearchQuery::Season {
		series_id,
		season_number,
	}
}

fn single(item: &Wanted) -> SearchQuery {
	SearchQuery::for_item(item.key)
}

#[test]
fn the_four_tiers_come_in_strict_order() {
	let cutoff = Wanted {
		need: Need::Cutoff,
		..movie(1)
	};
	let stopgap = Wanted {
		need: Need::Stopgap,
		..movie(2)
	};
	let backlog = movie(3);
	let newly_due = Wanted {
		due_at: Some(ago(2 * HOUR)),
		..movie(4)
	};

	let plan = plan(&[cutoff, stopgap, backlog, newly_due]);

	let tiers: Vec<Tier> = plan.queries.iter().map(|planned| planned.tier).collect();
	assert_eq!(tiers, Tier::ALL);
	assert_eq!(
		queries(&plan),
		[
			single(&newly_due),
			single(&backlog),
			single(&stopgap),
			single(&cutoff)
		]
	);
}

#[test]
fn newly_monitored_coverage_joins_the_backlog() {
	let coverage = Wanted {
		need: Need::Coverage,
		due_at: Some(ago(HOUR)),
		..movie(1)
	};

	let plan = plan(&[coverage]);

	assert_eq!(
		plan.queries.first().map(|planned| planned.tier),
		Some(Tier::BacklogMissing)
	);
}

#[test]
fn series_take_turns_oldest_search_first_and_never_searched_before_all() {
	let busy = [
		searched(episode(1, 1, 1), ago(8 * DAY), SearchOutcome::Grabbed, 0),
		episode(1, 2, 1),
		episode(1, 3, 1),
	];
	let older = searched(episode(2, 1, 1), ago(20 * DAY), SearchOutcome::Grabbed, 0);
	let never = episode(3, 1, 1);
	let mut items = busy.to_vec();
	items.extend([older, never]);

	let plan = plan(&items);

	assert_eq!(
		queries(&plan),
		[
			single(&never),
			single(&older),
			single(&busy[0]),
			single(&busy[1]),
			single(&busy[2]),
		]
	);
}

#[test]
fn a_series_works_from_its_earliest_season() {
	let items = [
		episode(1, 3, 1),
		episode(1, 3, 2),
		episode(1, 1, 4),
		episode(1, 2, 7),
		episode(1, 1, 2),
		episode(1, 0, 1),
	];

	let plan = plan(&items);

	assert_eq!(
		queries(&plan),
		[
			season(1, 1),
			single(&items[3]),
			season(1, 3),
			single(&items[5])
		]
	);
	assert_eq!(
		plan.queries.first().map(|planned| planned.items.clone()),
		Some(vec![items[4].key, items[2].key])
	);
}

#[test]
fn a_series_with_no_file_gets_its_first_episode_first() {
	let empty: Vec<Wanted> = [(2, 1), (1, 3), (1, 1), (1, 2)]
		.into_iter()
		.map(|(season, number)| Wanted {
			series_has_files: false,
			..episode(1, season, number)
		})
		.collect();
	let other = searched(episode(2, 1, 1), ago(30 * DAY), SearchOutcome::Grabbed, 0);
	let mut items = vec![other];
	items.extend(empty.iter().copied());

	let plan = plan(&items);

	let first = plan.queries.first();
	assert_eq!(first.map(|planned| planned.query), Some(single(&empty[2])));
	assert_eq!(first.map(|planned| planned.first_episode), Some(true));
	assert_eq!(
		queries(&plan),
		[
			single(&empty[2]),
			single(&other),
			season(1, 1),
			single(&empty[0])
		]
	);
}

#[test]
fn one_file_anywhere_in_the_series_switches_the_first_episode_rule_off() {
	let items = [
		Wanted {
			series_has_files: false,
			..episode(1, 1, 1)
		},
		episode(1, 1, 2),
	];

	let plan = plan(&items);

	assert_eq!(queries(&plan), [season(1, 1)]);
	assert!(plan.queries.iter().all(|planned| !planned.first_episode));
}

#[test]
fn queued_items_are_skipped_and_blocked_ones_flagged() {
	let healthy = Wanted {
		queue: QueueHealth::Healthy,
		..movie(1)
	};
	let blocked = Wanted {
		queue: QueueHealth::Blocked,
		..movie(2)
	};

	let plan = plan(&[healthy, blocked]);

	assert_eq!(plan.queries, Vec::new());
	assert_eq!(
		plan.skipped,
		[
			Skipped {
				key: healthy.key,
				reason: SkipReason::InQueue
			},
			Skipped {
				key: blocked.key,
				reason: SkipReason::QueueBlocked
			},
		]
	);
}

#[test]
fn an_item_not_due_yet_is_skipped() {
	let later = Wanted {
		due_at: Some(NOW.saturating_add(HOUR)),
		..movie(1)
	};

	let plan = plan(&[later]);

	assert_eq!(
		plan.skipped.first().map(|skipped| skipped.reason),
		Some(SkipReason::NotDue {
			due_at: NOW.saturating_add(HOUR)
		})
	);
}

#[test]
fn release_night_retries_climb_the_ladder() {
	let due = Wanted {
		due_at: Some(ago(20 * HOUR)),
		..movie(1)
	};
	// Run n waits the n-th step: 1, 3, 6, 12, 24 hours.
	let cases = [(1, 1), (2, 3), (3, 6), (4, 12), (5, 24)];

	for (run, hours) in cases {
		let wait = u32::try_from(hours).map_or(HOUR, |hours| HOUR * hours);
		let waiting = searched(
			due,
			ago(wait.saturating_sub(Duration::from_secs(1))),
			SearchOutcome::OnlyRejected,
			run,
		);
		let ready = searched(due, ago(wait), SearchOutcome::OnlyRejected, run);

		let held = plan(&[waiting]);
		let free = plan(&[ready]);

		assert_eq!(
			held.skipped.first().map(|skipped| skipped.reason),
			Some(SkipReason::Deferred {
				until: NOW.saturating_add(Duration::from_secs(1)),
				backoff: Backoff::ReleaseNight,
			}),
			"run {run}"
		);
		assert_eq!(
			free.queries.first().map(|planned| planned.tier),
			Some(Tier::NewlyDue),
			"run {run}"
		);
	}
}

#[test]
fn empty_results_back_off_seven_fourteen_and_thirty_days() {
	let cases = [(1, 7), (2, 14), (3, 30), (6, 30)];

	for (run, days) in cases {
		let wait = DAY * days;
		let waiting = searched(
			movie(1),
			ago(wait.saturating_sub(HOUR)),
			SearchOutcome::NothingFound,
			run,
		);
		let ready = searched(movie(1), ago(wait), SearchOutcome::NothingFound, run);

		let held = plan(&[waiting]);
		let free = plan(&[ready]);

		assert_eq!(
			held.skipped.first().map(|skipped| skipped.reason),
			Some(SkipReason::Deferred {
				until: NOW.saturating_add(HOUR),
				backoff: Backoff::EmptyResults,
			}),
			"run {run}"
		);
		assert_eq!(free.queries.len(), 1, "run {run}");
	}
}

#[test]
fn a_fresh_cached_result_is_used_instead_of_searching() {
	let items = [episode(1, 1, 1), episode(1, 1, 2), movie(9)];
	let mut cache = ResultCache::default();
	cache.record(season(1, 1), ago(Duration::from_mins(10)));
	cache.record(single(&items[2]), ago(Duration::from_mins(30)));

	let plan = Planner::default().plan(&items, &cache, NOW);

	assert_eq!(
		plan.queries.first().map(|planned| planned.action),
		Some(Action::UseCached {
			expires_at: NOW.saturating_add(Duration::from_secs(20 * 60 - 1))
		})
	);
	assert_eq!(
		plan.next_search().map(|planned| planned.query),
		Some(single(&items[2]))
	);
}

#[test]
fn an_expired_grab_puts_the_search_back_in_the_plan() {
	let items = [episode(1, 1, 1), episode(1, 1, 2)];
	let mut cache = ResultCache::default();
	cache.record(season(1, 1), ago(Duration::from_mins(5)));

	cache.vanished(season(1, 1), ago(Duration::from_mins(1)));
	let plan = Planner::default().plan(&items, &cache, NOW);

	assert_eq!(
		plan.next_search().map(|planned| planned.query),
		Some(season(1, 1))
	);
}

#[test]
fn an_item_given_twice_is_planned_once() {
	let item = movie(1);

	let plan = plan(&[item, item]);

	assert_eq!(queries(&plan), [single(&item)]);
}

#[test]
fn no_query_is_ever_for_a_whole_series() {
	let items: Vec<Wanted> = (1..=4)
		.flat_map(|season| (1..=3).map(move |number| episode(1, season, number)))
		.collect();

	let plan = plan(&items);

	assert_eq!(plan.queries.len(), 4);
	for planned in &plan.queries {
		assert!(
			matches!(
				planned.query,
				SearchQuery::Season { .. } | SearchQuery::Episode { .. }
			),
			"{planned:?}"
		);
	}
}

#[test]
fn a_series_with_no_file_has_one_lead_episode_across_every_tier() {
	let backlog = Wanted {
		series_has_files: false,
		..episode(1, 1, 1)
	};
	let later = Wanted {
		series_has_files: false,
		due_at: Some(ago(2 * HOUR)),
		..episode(1, 3, 5)
	};

	let plan = plan(&[later, backlog]);

	let leads: Vec<SearchQuery> = plan
		.queries
		.iter()
		.filter(|planned| planned.first_episode)
		.map(|planned| planned.query)
		.collect();
	assert_eq!(leads, [single(&backlog)]);
	assert_eq!(queries(&plan), [single(&later), single(&backlog)]);
}

#[test]
fn a_deferred_first_episode_lets_no_later_one_lead() {
	let first = searched(
		Wanted {
			series_has_files: false,
			..episode(1, 1, 1)
		},
		ago(HOUR),
		SearchOutcome::NothingFound,
		1,
	);
	let rest = [2, 3].map(|number| Wanted {
		series_has_files: false,
		..episode(1, 1, number)
	});

	let plan = plan(&[first, rest[0], rest[1]]);

	assert!(plan.queries.iter().all(|planned| !planned.first_episode));
	assert_eq!(queries(&plan), [season(1, 1)]);
	assert_eq!(
		plan.queries.first().map(|planned| planned.items.clone()),
		Some(vec![rest[0].key, rest[1].key])
	);
}

#[test]
fn a_vanished_result_lifts_the_back_off_of_the_search_it_came_from() {
	let searched_at = ago(Duration::from_mins(5));
	let items = [1, 2].map(|number| {
		searched(
			episode(1, 1, number),
			searched_at,
			SearchOutcome::NothingFound,
			1,
		)
	});
	let mut cache = ResultCache::default();
	cache.record(season(1, 1), searched_at);

	let waiting = Planner::default().plan(&items, &cache, NOW);
	cache.vanished(season(1, 1), ago(Duration::from_mins(1)));
	let retried = Planner::default().plan(&items, &cache, NOW);

	assert_eq!(waiting.queries, Vec::new());
	assert_eq!(
		retried.next_search().map(|planned| planned.query),
		Some(season(1, 1))
	);
	assert_eq!(retried.skipped, Vec::new());
}

#[test]
fn a_vanish_older_than_the_last_search_does_not_lift_its_back_off() {
	let item = searched(movie(1), ago(HOUR), SearchOutcome::NothingFound, 1);
	let mut cache = ResultCache::default();
	cache.vanished(single(&item), ago(2 * HOUR));

	let plan = Planner::default().plan(&[item], &cache, NOW);

	assert_eq!(plan.queries, Vec::new());
}

/// One series with a long run of seasons beside many movies of one query each. Turns retire a
/// group once it is done, so the plan costs one step per query rather than one per group per
/// round, and the order is still one query per group per round.
#[test]
fn turns_stay_fair_and_linear_with_uneven_groups() {
	let seasons: u32 = 3000;
	let movies: u64 = 3000;
	let mut items: Vec<Wanted> = (1..=seasons).map(|season| episode(1, season, 1)).collect();
	items.extend((1..=movies).map(movie));

	let plan = plan(&items);

	// The first round gives the series and every movie a turn; the series then runs alone.
	let order = queries(&plan);
	assert_eq!(order.len(), 6000);
	assert_eq!(
		order.get(..2),
		Some([single(&items[0]), single(&movie(1))].as_slice())
	);
	assert_eq!(order.get(3000), Some(&single(&movie(movies))));
	assert_eq!(order.get(3001), Some(&single(&episode(1, 2, 1))));
	assert_eq!(order.last(), Some(&single(&episode(1, seasons, 1))));
}
