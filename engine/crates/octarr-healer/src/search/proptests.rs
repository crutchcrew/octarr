//! Properties of the whole module over arbitrary input.

use std::collections::BTreeSet;
use std::time::Duration;

use proptest::prelude::*;

use super::*;
use crate::state::{ItemKey, SearchObservation, SearchOutcome, Timestamp};

const T0: Timestamp = Timestamp::from_unix_seconds(1_800_000_000);
const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;

fn at(seconds: u64) -> Timestamp {
	T0.saturating_add(Duration::from_secs(seconds))
}

fn any_timestamp() -> impl Strategy<Value = Timestamp> {
	prop_oneof![
		(0_u64..60 * DAY).prop_map(at),
		any::<i64>().prop_map(Timestamp::from_unix_seconds),
	]
}

fn bucket() -> impl Strategy<Value = Bucket> {
	(1_u32..6, 1_u32..40).prop_map(|(burst, per_hour)| Bucket { burst, per_hour })
}

fn policy() -> impl Strategy<Value = PacingPolicy> {
	(
		1_u32..12,
		0_u32..40,
		bucket(),
		proptest::option::of(bucket()),
		0_u64..300,
		0_u64..300,
	)
		.prop_map(
			|(hourly, extra, indexer_bucket, special, spacing, jitter)| {
				let mut policy = PacingPolicy {
					hourly_cap: hourly,
					daily_cap: hourly + extra,
					indexer_bucket,
					spacing: Duration::from_secs(spacing),
					jitter: Duration::from_secs(jitter),
					..PacingPolicy::default()
				};
				if let Some(special) = special {
					policy.indexer_buckets.insert(IndexerId(1), special);
				}
				policy
			},
		)
}

/// Indexers 1 to 4, each available, backed off for the whole run, or unhealthy.
fn indexers() -> impl Strategy<Value = Vec<IndexerStatus>> {
	proptest::collection::vec(0_u8..3, 1..5).prop_map(|kinds| {
		(1_u32..)
			.zip(kinds)
			.map(|(id, kind)| IndexerStatus {
				disabled_until: (kind == 1).then(|| at(365 * DAY)),
				healthy: kind != 2,
				..IndexerStatus::available(IndexerId(id))
			})
			.collect()
	})
}

/// Charges in `[from, to]` no more than a bucket allows over that stretch.
fn within_bucket(times: &[Timestamp], bucket: Bucket) -> bool {
	times.iter().enumerate().all(|(i, &from)| {
		times.iter().skip(i).enumerate().all(|(count, &to)| {
			let span = to.duration_since(from).unwrap_or_default().as_secs();
			let allowed = u64::from(bucket.burst) + u64::from(bucket.per_hour) * span / HOUR;
			u64::try_from(count + 1).unwrap_or(u64::MAX) <= allowed
		})
	})
}

/// No window `(t - length, t]` holds more than `cap` of `times`.
fn within_window(times: &[Timestamp], length: u64, cap: u32) -> bool {
	times.iter().all(|&end| {
		let start = end.saturating_sub(Duration::from_secs(length));
		let inside = times.iter().filter(|&&t| t > start && t <= end).count();
		inside <= usize::try_from(cap).unwrap_or(usize::MAX)
	})
}

fn wanted() -> impl Strategy<Value = Wanted> {
	let key = prop_oneof![
		(1_u64..4, 1_u64..30).prop_map(|(series, episode)| ItemKey::Episode {
			series,
			episode: series * 100 + episode,
		}),
		(1_u64..6).prop_map(|movie| ItemKey::Movie { movie }),
	];
	let search = (
		0_u64..60 * DAY,
		prop_oneof![
			Just(SearchOutcome::NothingFound),
			Just(SearchOutcome::OnlyRejected),
			Just(SearchOutcome::Grabbed),
		],
		0_u32..8,
	)
		.prop_map(|(ago, outcome, run)| SearchObservation {
			finished_at: at(60 * DAY).saturating_sub(Duration::from_secs(ago)),
			outcome,
			fruitless: run,
			outcome_run: run,
			outcome_since: None,
		});
	(
		key,
		0_u32..4,
		1_u32..10,
		proptest::option::of(0_u64..90 * DAY),
		prop_oneof![
			Just(Need::Missing),
			Just(Need::Coverage),
			Just(Need::Stopgap),
			Just(Need::Cutoff),
		],
		proptest::option::of(search),
		prop_oneof![
			Just(QueueHealth::Absent),
			Just(QueueHealth::Healthy),
			Just(QueueHealth::Blocked),
		],
		any::<bool>(),
	)
		.prop_map(
			|(key, season, number, due, need, last_search, queue, series_has_files)| Wanted {
				key,
				position: matches!(key, ItemKey::Episode { .. }).then_some(Position {
					season,
					episode: number,
				}),
				due_at: due.map(at),
				need,
				last_search,
				queue,
				series_has_files,
			},
		)
}

fn release() -> impl Strategy<Value = Release> {
	(
		0_u32..30,
		any::<bool>(),
		-2_i32..4,
		-2_i32..3,
		proptest::option::of(0_u32..4),
		any::<bool>(),
		proptest::collection::vec(1_u64..8, 0..4),
	)
		.prop_map(
			|(
				guid,
				approved,
				quality_rank,
				custom_format_score,
				seeders,
				full_season,
				episodes,
			)| {
				Release {
					guid: format!("r{guid}"),
					indexer: IndexerId(1),
					approved,
					quality_rank,
					custom_format_score,
					seeders,
					full_season,
					episodes,
				}
			},
		)
}

proptest! {
	#![proptest_config(ProptestConfig::with_cases(256))]

	/// (a) and (b): driven through arbitrary moments, the pacing never lets the searches
	/// exceed the hourly, daily or per-indexer limits, and never charges a disabled indexer.
	#[test]
	fn pacing_never_exceeds_a_limit(
		policy in policy(),
		indexers in indexers(),
		gaps in proptest::collection::vec(0_u64..900, 1..300),
		seed in any::<u64>(),
	) {
		let pacing = Pacing::new(policy.clone()).unwrap_or_default();
		prop_assume!(pacing.policy() == &policy);
		let mut history: Vec<SearchRecord> = Vec::new();
		let mut ledger = SearchLedger::new();
		let mut now = T0;
		for gap in gaps {
			now = now.saturating_add(Duration::from_secs(gap));
			let situation = Situation {
				now,
				history: &ledger,
				indexers: &indexers,
				active_downloads: 0,
				in_flight: false,
				seed,
			};
			match pacing.check(&situation) {
				Ok(clearance) => {
					let record = SearchRecord { started_at: now, indexers: clearance.charge };
					ledger.record(&pacing, &record);
					history.push(record);
				}
				Err(pause) => {
					// A clock that only runs forward is never behind what the ledger let go.
					prop_assert!(!matches!(pause, Pause::ClockBehind { .. }), "{pause:?}");
				}
			}
		}

		let times: Vec<Timestamp> = history.iter().map(|r| r.started_at).collect();
		prop_assert!(within_window(&times, HOUR, policy.hourly_cap));
		prop_assert!(within_window(&times, DAY, policy.daily_cap));
		for status in &indexers {
			let charged: Vec<Timestamp> = history
				.iter()
				.filter(|r| r.indexers.contains(&status.id))
				.map(|r| r.started_at)
				.collect();
			if status.is_available(T0) {
				prop_assert!(within_bucket(&charged, pacing.bucket(status.id)));
			} else {
				prop_assert!(charged.is_empty(), "{:?} was charged", status.id);
			}
		}
	}

	/// (e): the pacing answers anything, however odd the history and the clock.
	#[test]
	fn pacing_never_panics(
		now in any_timestamp(),
		history in proptest::collection::vec(
			(any_timestamp(), proptest::collection::vec(0_u32..5, 0..4)),
			0..30,
		),
		statuses in proptest::collection::vec(
			(0_u32..5, proptest::option::of(any_timestamp()), any::<bool>(),
				proptest::option::of(any_timestamp())),
			0..5,
		),
		active_downloads in any::<u32>(),
		in_flight in any::<bool>(),
		seed in any::<u64>(),
		spread in any::<u64>(),
		spacing in (any::<u64>(), 0_u32..1_000_000_000),
		policy in policy(),
	) {
		let history: Vec<SearchRecord> = history
			.into_iter()
			.map(|(started_at, ids)| SearchRecord {
				started_at,
				indexers: ids.into_iter().map(IndexerId).collect(),
			})
			.collect();
		let indexers: Vec<IndexerStatus> = statuses
			.into_iter()
			.map(|(id, disabled_until, healthy, down_since)| IndexerStatus {
				id: IndexerId(id),
				disabled_until,
				healthy,
				down_since,
			})
			.collect();
		let pacing = Pacing::new(policy).unwrap_or_default();
		let ledger = SearchLedger::from_history(&pacing, &history);
		// The same searches recorded in the order given, however odd, must not panic either.
		let mut unordered = SearchLedger::new();
		for record in &history {
			unordered.record(&pacing, record);
		}
		let situation = Situation {
			now,
			history: &ledger,
			indexers: &indexers,
			active_downloads,
			in_flight,
			seed,
		};

		let result = pacing.check(&situation);
		let unordered_result = pacing.check(&Situation { history: &unordered, ..situation });

		// Whatever the ledger let go of, a clearance never comes while the whole history, at
		// any clock reading, already fills a window.
		if result.is_ok() {
			let counted = |window: u64| {
				history
					.iter()
					.filter(|r| {
						now.duration_since(r.started_at)
							.is_none_or(|age| age < Duration::from_secs(window))
					})
					.count()
			};
			let cap = |cap: u32| usize::try_from(cap).unwrap_or(usize::MAX);
			prop_assert!(counted(DAY) < cap(pacing.policy().daily_cap));
			prop_assert!(counted(HOUR) < cap(pacing.policy().hourly_cap));
			prop_assert!(ledger.retained() <= pacing.retained_starts());
		}
		let drawn = jitter(Duration::from_secs(spread), seed, now);
		let gap = Duration::new(spacing.0, spacing.1);
		let next = next_eligible(now, gap, Duration::from_secs(spread), seed);

		for result in [result, unordered_result] {
			if let Err(pause) = result {
				prop_assert!(!pause.as_str().is_empty());
				// A pause that ends by itself ends after now, so retrying at its end makes
				// progress; one that cannot end in range says so.
				if let Pause::DailyCap { resume_at }
				| Pause::HourlyCap { resume_at }
				| Pause::IndexerBudgetExhausted { resume_at, .. }
				| Pause::Spacing { resume_at } = pause
				{
					prop_assert!(resume_at.is_after(now), "{pause:?} at {now:?}");
				}
			}
		}
		prop_assert!(next.at().is_none_or(|at| at >= now));
		prop_assert!(spread == 0 || drawn < Duration::from_secs(spread));
	}

	/// (c) and (e): the plan keeps the tiers in order, never asks for a whole series, puts every
	/// item in exactly one query or one skip, and keeps each query to its own scope.
	#[test]
	fn plans_keep_priority_and_scope(
		items in proptest::collection::vec(wanted(), 0..40),
		now_offset in 0_u64..90 * DAY,
	) {
		let now = at(now_offset);
		let plan = Planner::default().plan(&items, &ResultCache::default(), now);

		let tiers: Vec<Tier> = plan.queries.iter().map(|planned| planned.tier).collect();
		prop_assert!(tiers.is_sorted());

		let given: BTreeSet<ItemKey> = items.iter().map(|item| item.key).collect();
		let mut placed = BTreeSet::new();
		for planned in &plan.queries {
			prop_assert!(!planned.items.is_empty());
			for &key in &planned.items {
				let season = items
					.iter()
					.find(|item| item.key == key)
					.and_then(|item| item.position)
					.map(|position| position.season);
				prop_assert!(planned.query.covers(key, season), "{planned:?}");
				prop_assert!(placed.insert(key), "{key:?} planned twice");
			}
			if let SearchQuery::Season { .. } = planned.query {
				prop_assert!(planned.items.len() >= 2);
			}
		}
		for skipped in &plan.skipped {
			prop_assert!(placed.insert(skipped.key), "{:?} planned and skipped", skipped.key);
		}
		prop_assert_eq!(placed, given);
	}

	/// (d) and (e): a season selection grabs only releases healer may grab, the best pack when
	/// it takes one, never two singles that hold the same episode, and no single passed over a
	/// better one for anything but such an overlap. Every wanted episode is brought, handed on
	/// to an episode search, or, once the episodes were searched, left as final.
	#[test]
	fn season_selection_follows_the_profile_order(
		releases in proptest::collection::vec(release(), 0..12),
		missing in proptest::collection::vec(1_u64..8, 0..6),
		aired_episodes in 0_u32..10,
		singles_exhausted in any::<bool>(),
		min_seeders in 0_u32..3,
	) {
		let policy = SelectionPolicy { min_seeders };
		let scope = SeasonScope {
			series_id: 1,
			season_number: 1,
			missing: &missing,
			aired_episodes,
			singles_exhausted,
		};
		let wanted: BTreeSet<u64> = missing.iter().copied().collect();
		let episode_of = |key: &ItemKey| match *key {
			ItemKey::Episode { episode, .. } => Some(episode),
			ItemKey::Movie { .. } => None,
		};

		let selection = select_season(&scope, &releases, policy);

		let mut brought = BTreeSet::new();
		let mut on_the_way = BTreeSet::new();
		for grab in &selection.grabs {
			let usable = releases.iter().any(|r| {
				r.guid == grab.guid
					&& r.indexer == grab.indexer
					&& r.rank() == grab.rank
					&& r.usable(policy)
			});
			prop_assert!(usable, "{} is not usable", grab.guid);
			prop_assert!(grab.rank.seeders != Some(0), "{} has no seeder", grab.guid);
			prop_assert!(!grab.covers.is_empty());
			for key in &grab.covers {
				prop_assert!(brought.insert(*key), "{key:?} brought twice");
			}
			if grab.kind == GrabKind::Single {
				for episode in &grab.holds {
					prop_assert!(on_the_way.insert(*episode), "episode {episode} grabbed twice");
				}
			}
		}
		if let Some(grab) = selection.grabs.first().filter(|grab| grab.kind == GrabKind::Pack) {
			prop_assert_eq!(selection.grabs.len(), 1);
			let better_pack = releases.iter().any(|r| {
				r.full_season
					&& r.usable(policy)
					&& wanted.iter().all(|&e| r.holds(e))
					&& r.rank() > grab.rank
			});
			prop_assert!(!better_pack);
			let better_single = releases.iter().any(|r| {
				!r.full_season
					&& r.usable(policy)
					&& wanted.iter().any(|&e| r.holds(e))
					&& r.quality_rank > grab.rank.quality
			});
			prop_assert!(!better_single);
		}
		let singles = selection
			.grabs
			.iter()
			.enumerate()
			.filter(|(_, grab)| grab.kind == GrabKind::Single);
		for (index, grab) in singles {
			let better = releases
				.iter()
				.filter(|r| !r.full_season && r.usable(policy) && r.rank() > grab.rank);
			for r in better {
				let shares = grab.covers.iter().filter_map(episode_of).any(|e| r.holds(e));
				if shares {
					// The better single was left only because a grab ranked at least as well
					// already brings one of the episodes it holds.
					let blocked = selection.grabs.iter().enumerate().any(|(other_index, other)| {
						other_index != index
							&& other.rank >= r.rank()
							&& other.holds.iter().any(|e| r.episodes.contains(e))
					});
					prop_assert!(blocked, "{} passed over {}", grab.guid, r.guid);
				}
			}
		}
		let left: Vec<ItemKey> = selection
			.fallback
			.iter()
			.map(|fallback| fallback.key)
			.chain(selection.unresolved.iter().map(|unresolved| unresolved.key))
			.collect();
		for key in &left {
			prop_assert!(!brought.contains(key));
		}
		if singles_exhausted {
			prop_assert_eq!(selection.fallback.len(), 0);
		} else {
			prop_assert_eq!(selection.unresolved.len(), 0);
		}
		for fallback in &selection.fallback {
			let expected = episode_of(&fallback.key)
				.map(|episode_id| SearchQuery::Episode { series_id: 1, episode_id });
			prop_assert_eq!(Some(fallback.query), expected);
		}
		prop_assert_eq!(brought.len() + left.len(), wanted.len());
	}

	/// (d): an item selection grabs the best usable release that holds the item, or nothing
	/// when there is none.
	#[test]
	fn item_selection_takes_the_best_usable_release(
		releases in proptest::collection::vec(release(), 0..12),
		episode in 1_u64..8,
		min_seeders in 0_u32..3,
	) {
		let policy = SelectionPolicy { min_seeders };
		let key = ItemKey::Episode { series: 1, episode };

		let selection = select_item(key, &releases, policy);

		let candidates: Vec<&Release> = releases
			.iter()
			.filter(|r| !r.full_season && r.holds(episode) && r.usable(policy))
			.collect();
		let best = candidates.iter().map(|r| r.rank()).max();
		prop_assert_eq!(selection.grabs.first().map(|grab| grab.rank), best);
		prop_assert_eq!(selection.grabs.len() + selection.unresolved.len(), 1);
	}
}
