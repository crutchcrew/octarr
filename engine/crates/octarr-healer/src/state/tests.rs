//! Properties that hold for every observation, checked on generated ones.

use std::collections::BTreeSet;
use std::time::Duration;

use proptest::prelude::*;
use proptest::sample::select;

use super::testing::T0;
use super::*;

/// Mostly times within a few years of [`T0`], where budgets are decided, and now and then any
/// time at all, where the arithmetic has to saturate.
fn timestamp() -> impl Strategy<Value = Timestamp> {
	let near = (-100_000_000_i64..100_000_000)
		.prop_map(|offset| Timestamp::from_unix_seconds(T0.as_unix_seconds() + offset));
	let anywhere = any::<i64>().prop_map(Timestamp::from_unix_seconds);
	prop_oneof![9 => near, 1 => anywhere]
}

fn maybe_timestamp() -> impl Strategy<Value = Option<Timestamp>> {
	proptest::option::of(timestamp())
}

fn fact<S>(known: S) -> impl Strategy<Value = Fact<S::Value>>
where
	S: Strategy,
	S::Value: Clone,
{
	prop_oneof![1 => Just(Fact::Unknown), 3 => known.prop_map(Fact::Known)]
}

fn key() -> impl Strategy<Value = ItemKey> {
	prop_oneof![
		(0_u64..4, 0_u64..12).prop_map(|(series, episode)| ItemKey::Episode { series, episode }),
		(0_u64..12).prop_map(|movie| ItemKey::Movie { movie }),
	]
}

fn schedule() -> impl Strategy<Value = Schedule> {
	let availability = select(vec![
		MinimumAvailability::Announced,
		MinimumAvailability::InCinemas,
		MinimumAvailability::Released,
	]);
	let runtime = fact((0_u64..10_800).prop_map(Duration::from_secs));
	let year = fact(prop_oneof![Just(0_i32), 1900_i32..2100, -5_i32..5]);
	prop_oneof![
		(maybe_timestamp(), runtime)
			.prop_map(|(air_date, runtime)| Schedule::Episode { air_date, runtime }),
		(
			year,
			availability,
			maybe_timestamp(),
			maybe_timestamp(),
			maybe_timestamp()
		)
			.prop_map(
				|(year, minimum_availability, in_cinemas, digital_release, physical_release)| {
					Schedule::Movie {
						year,
						minimum_availability,
						in_cinemas,
						digital_release,
						physical_release,
					}
				}
			),
	]
}

fn file() -> impl Strategy<Value = FileObservation> {
	let quality = fact(select(vec![
		FileQuality::MeetsProfile,
		FileQuality::BelowProfile,
	]));
	(maybe_timestamp(), quality, fact(any::<bool>())).prop_map(
		|(first_seen_at, quality, upgrade_wanted)| FileObservation {
			first_seen_at,
			quality,
			upgrade_wanted,
		},
	)
}

fn queue() -> impl Strategy<Value = QueueObservation> {
	let status = fact(select(vec![
		QueueStatus::Queued,
		QueueStatus::Paused,
		QueueStatus::Downloading,
		QueueStatus::Completed,
		QueueStatus::Delayed,
		QueueStatus::ClientUnavailable,
		QueueStatus::Warning,
		QueueStatus::Failed,
	]));
	let tracked_status = fact(select(vec![
		TrackedStatus::Ok,
		TrackedStatus::Warning,
		TrackedStatus::Error,
	]));
	let tracked_state = fact(select(vec![
		TrackedState::Downloading,
		TrackedState::ImportPending,
		TrackedState::ImportBlocked,
		TrackedState::Importing,
		TrackedState::Imported,
		TrackedState::FailedPending,
		TrackedState::Failed,
		TrackedState::Ignored,
	]));
	(
		maybe_timestamp(),
		status,
		tracked_status,
		tracked_state,
		fact(any::<bool>()),
	)
		.prop_map(
			|(first_seen_at, status, tracked_status, tracked_state, has_metadata)| {
				QueueObservation {
					first_seen_at,
					status,
					tracked_status,
					tracked_state,
					has_metadata,
				}
			},
		)
}

fn transfer() -> impl Strategy<Value = TransferObservation> {
	let state = fact(select(vec![
		TransferState::FetchingMetadata,
		TransferState::Queued,
		TransferState::Downloading,
		TransferState::Stalled,
		TransferState::Paused,
		TransferState::Checking,
		TransferState::Completed,
		TransferState::Error,
		TransferState::MissingFiles,
	]));
	let progress = fact(prop_oneof![
		Just(Progress::NONE),
		Just(Progress::COMPLETE),
		(0_u16..=1000).prop_map(Progress::from_permille),
	]);
	let seeds = fact(prop_oneof![Just(0_u32), 0_u32..50]);
	let times = (
		maybe_timestamp(),
		maybe_timestamp(),
		maybe_timestamp(),
		maybe_timestamp(),
	);
	(state, progress, seeds, times).prop_map(|(state, progress, connected_seeds, times)| {
		let (first_seen_at, state_since, last_progress_at, starved_since) = times;
		TransferObservation {
			first_seen_at,
			state,
			state_since,
			progress,
			connected_seeds,
			last_progress_at,
			starved_since,
		}
	})
}

fn search() -> impl Strategy<Value = SearchObservation> {
	let outcome = select(vec![
		SearchOutcome::NothingFound,
		SearchOutcome::OnlyRejected,
		SearchOutcome::Grabbed,
	]);
	let count = || prop_oneof![4 => 0_u32..8, 1 => any::<u32>()];
	(timestamp(), outcome, count(), count(), maybe_timestamp()).prop_map(
		|(finished_at, outcome, fruitless, outcome_run, outcome_since)| SearchObservation {
			finished_at,
			outcome,
			fruitless,
			outcome_run,
			outcome_since,
		},
	)
}

fn check() -> impl Strategy<Value = Check> {
	(
		select(vec![CheckResult::Passed, CheckResult::Failed]),
		maybe_timestamp(),
	)
		.prop_map(|(result, at)| Check { result, at })
}

fn maybe<S>(present: S) -> impl Strategy<Value = Fact<Option<S::Value>>>
where
	S: Strategy,
	S::Value: Clone,
{
	fact(proptest::option::of(present))
}

fn observation() -> impl Strategy<Value = ItemObservation> {
	let flags = (fact(any::<bool>()), fact(any::<bool>()));
	let identity = (key(), flags, schedule(), maybe_timestamp());
	let download = (maybe(file()), maybe(queue()), maybe(transfer()));
	let searches = (
		maybe(maybe_timestamp().prop_map(|started_at| RunningSearch { started_at })),
		maybe(search()),
	);
	let library = (
		maybe(maybe_timestamp().prop_map(|first_seen_at| Listing { first_seen_at })),
		fact(check()),
		fact(check()),
	);
	let owner =
		(any::<bool>(), any::<bool>()).prop_map(|(held, excluded)| OwnerFlags { held, excluded });
	(identity, download, searches, library, owner).prop_map(
		|(
			(key, (monitored, series_monitored), schedule, first_release_seen_at),
			(file, queue, transfer),
			(running_search, last_search),
			(media_server, file_check, subtitle_check),
			owner,
		)| ItemObservation {
			key,
			monitored,
			series_monitored,
			schedule,
			first_release_seen_at,
			file,
			queue,
			transfer,
			running_search,
			last_search,
			media_server,
			file_check,
			subtitle_check,
			owner,
		},
	)
}

/// A valid policy with room above every value, so that [`raised`] stays valid.
fn policy() -> impl Strategy<Value = BudgetPolicy> {
	let budget = || 60_u64..=15_000_000;
	let ladder = (
		60_u64..100_000,
		proptest::collection::vec(1_u64..100_000, 0..5),
	);
	(
		(budget(), budget(), 0_u64..=1_000_000, budget(), budget()),
		(budget(), budget(), budget(), budget(), budget(), budget()),
		ladder,
	)
		.prop_map(
			|(
				(first_search, backlog_search, backlog_extra, metadata, stalled),
				(
					import,
					media_server,
					file_check,
					subtitles,
					release_night_window,
					rejected_by_profile,
				),
				(first_step, further_steps),
			)| {
				let mut step = first_step;
				let mut release_night_ladder = vec![Duration::from_secs(step)];
				for further in further_steps {
					step += further;
					release_night_ladder.push(Duration::from_secs(step));
				}
				BudgetPolicy {
					first_search: Duration::from_secs(first_search),
					backlog_search: Duration::from_secs(backlog_search),
					backlog_search_max: Duration::from_secs(backlog_search + backlog_extra),
					metadata: Duration::from_secs(metadata),
					stalled: Duration::from_secs(stalled),
					import: Duration::from_secs(import),
					media_server: Duration::from_secs(media_server),
					file_check: Duration::from_secs(file_check),
					subtitles: Duration::from_secs(subtitles),
					release_night_window: Duration::from_secs(release_night_window),
					release_night_ladder,
					rejected_by_profile: Duration::from_secs(rejected_by_profile),
				}
			},
		)
}

fn budgets() -> impl Strategy<Value = Budgets> {
	policy().prop_filter_map("a generated policy is valid", |policy| {
		Budgets::new(policy).ok()
	})
}

/// The policy with every budget raised by its own amount. The release-night window is left
/// alone: it is not a budget but the line between two rows of the table, and moving it changes
/// which row an item is under.
fn raised(policy: &BudgetPolicy, by: [u64; 11]) -> BudgetPolicy {
	let more = |budget: Duration, extra: u64| budget + Duration::from_secs(extra);
	BudgetPolicy {
		first_search: more(policy.first_search, by[0]),
		backlog_search: more(policy.backlog_search, by[1]),
		backlog_search_max: more(policy.backlog_search_max, by[1] + by[2]),
		metadata: more(policy.metadata, by[3]),
		stalled: more(policy.stalled, by[4]),
		import: more(policy.import, by[5]),
		media_server: more(policy.media_server, by[6]),
		file_check: more(policy.file_check, by[7]),
		subtitles: more(policy.subtitles, by[8]),
		release_night_window: policy.release_night_window,
		release_night_ladder: policy
			.release_night_ladder
			.iter()
			.map(|&step| more(step, by[9]))
			.collect(),
		rejected_by_profile: more(policy.rejected_by_profile, by[10]),
	}
}

/// A budget clock that runs, with a state that carries it.
fn running() -> impl Strategy<Value = (ItemState, Clock)> {
	let count = || prop_oneof![4 => 0_u32..8, 1 => any::<u32>()];
	let checks = select(vec![(true, false), (false, true), (true, true)]);
	prop_oneof![
		Just((ItemState::Wanted, Clock::FirstSearch)),
		(timestamp(), count()).prop_map(|(last_search_at, fruitless)| {
			(
				ItemState::NoRelease,
				Clock::BacklogSearch {
					last_search_at,
					fruitless,
				},
			)
		}),
		(timestamp(), count()).prop_map(|(last_search_at, rejected)| {
			(
				ItemState::Wanted,
				Clock::ReleaseNight {
					last_search_at,
					rejected,
				},
			)
		}),
		Just((ItemState::NoMetadata, Clock::Metadata)),
		Just((ItemState::Stalled, Clock::Stalled)),
		maybe_timestamp()
			.prop_map(|finished_at| (ItemState::Downloaded, Clock::Import { finished_at })),
		Just((ItemState::Imported, Clock::MediaServer)),
		checks.prop_map(|(file_check, subtitles)| {
			(
				ItemState::Visible,
				Clock::Checks {
					file_check,
					subtitles,
				},
			)
		}),
		Just((ItemState::RejectedByProfile, Clock::RejectedByProfile)),
	]
}

/// Seconds from a moment that matters: half the time within two of it, where an off-by-one
/// shows, and otherwise as far off as the largest raise of a budget reaches.
fn offset() -> impl Strategy<Value = i64> {
	prop_oneof![-2_i64..=2, -20_000_000_i64..=20_000_000]
}

fn shifted(from: Timestamp, offset: i64) -> Timestamp {
	Timestamp::from_unix_seconds(from.as_unix_seconds().saturating_add(offset))
}

/// The moment a generated "now" is taken relative to.
#[derive(Debug, Clone, Copy)]
enum Anchor {
	Due,
	WindowEnd,
	Deadline,
}

proptest! {
	#[test]
	fn derive_is_total_and_deterministic(
		observation in observation(),
		now in timestamp(),
		first_observed_at in timestamp(),
		budgets in budgets(),
	) {
		let first = derive(&observation, now, &budgets);
		let second = derive(&observation, now, &budgets);

		prop_assert_eq!(first, second);
		prop_assert_eq!(first.is_none(), observation.monitoring().is(false));
		if let Some(derived) = first {
			let check = budgets.assess(&derived, first_observed_at, now);
			prop_assert_eq!(check, budgets.assess(&derived, first_observed_at, now));
			prop_assert_eq!(check.is_some_and(|check| check.overdue), check.is_some_and(|check| now > check.deadline));
			if derived.state == ItemState::NotDue {
				prop_assert_eq!(check, None);
			}
			let standing = Standing::new(&derived, check.as_ref());
			prop_assert_eq!(transitions(Some(standing), standing).count(), 0);
		}
	}

	#[test]
	fn a_file_never_yields_a_state_before_import(
		observation in observation(),
		file in file(),
		now in timestamp(),
		budgets in budgets(),
	) {
		// Stronger than "unless an upgrade is wanted": a wanted upgrade is a flag, and the
		// generated files include ones with it set.
		let observation = ItemObservation {
			monitored: Fact::Known(true),
			series_monitored: Fact::Known(true),
			file: Fact::Known(Some(file)),
			..observation
		};

		let derived = derive(&observation, now, &budgets);

		prop_assert!(derived.is_some_and(|derived| derived.state.has_file()));
	}

	#[test]
	fn no_known_file_never_yields_a_state_with_a_file(
		observation in observation(),
		read in any::<bool>(),
		now in timestamp(),
		budgets in budgets(),
	) {
		let file = if read { Fact::Known(None) } else { Fact::Unknown };
		let observation = ItemObservation {
			monitored: Fact::Known(true),
			series_monitored: Fact::Known(true),
			file,
			..observation
		};

		let derived = derive(&observation, now, &budgets);

		prop_assert!(derived.is_some_and(|derived| !derived.state.has_file()));
	}

	#[test]
	fn an_item_not_yet_due_is_never_overdue(
		observation in observation(),
		lead in 1_i64..100_000_000,
		first_observed_at in timestamp(),
		budgets in budgets(),
	) {
		// Nothing has been seen of the item, and what dates it has are still ahead.
		let observation = ItemObservation {
			monitored: Fact::Known(true),
			series_monitored: Fact::Known(true),
			file: Fact::Known(None),
			queue: Fact::Known(None),
			transfer: Fact::Known(None),
			..observation
		};
		let dates = [observation.schedule.scheduled().at(), observation.first_release_seen_at];
		let earliest = dates.into_iter().flatten().min();
		prop_assume!(observation.schedule.scheduled() != Scheduled::Always);
		let now = earliest.map_or(T0, |earliest| {
			Timestamp::from_unix_seconds(earliest.as_unix_seconds().saturating_sub(lead))
		});
		prop_assume!(earliest.is_none_or(|earliest| now < earliest));

		let derived = derive(&observation, now, &budgets);
		let check = derived.and_then(|derived| budgets.assess(&derived, first_observed_at, now));

		prop_assert_eq!(derived.map(|derived| derived.state), Some(ItemState::NotDue));
		prop_assert_eq!(derived.and_then(|derived| derived.due_at), earliest);
		prop_assert_eq!(check, None);
	}

	#[test]
	fn held_and_excluded_items_never_become_overdue(
		observation in observation(),
		owner in select(vec![(true, false), (false, true), (true, true)]),
		now in timestamp(),
		first_observed_at in timestamp(),
		budgets in budgets(),
	) {
		let (held, excluded) = owner;
		let observation = ItemObservation { owner: OwnerFlags { held, excluded }, ..observation };

		let derived = derive(&observation, now, &budgets);
		let check = derived.and_then(|derived| budgets.assess(&derived, first_observed_at, now));

		prop_assert_eq!(check, None);
	}

	#[test]
	fn raising_a_budget_never_makes_a_running_clock_overdue_earlier(
		running in running(),
		times in (maybe_timestamp(), maybe_timestamp(), maybe_timestamp(), timestamp()),
		policy in policy(),
		by in proptest::array::uniform11(0_u64..=7_000_000),
		at_raised_deadline in any::<bool>(),
		offset in offset(),
	) {
		let (state, clock) = running;
		let (entered_at, not_before, due_at, first_observed_at) = times;
		let flags = Flags::NONE;
		let derived = Derived { state, flags, entered_at, not_before, due_at, clock };
		let base = Budgets::new(policy.clone());
		let higher = Budgets::new(raised(&policy, by));
		prop_assert!(base.is_ok() && higher.is_ok(), "{base:?} {higher:?}");
		let (Ok(base), Ok(higher)) = (base, higher) else { return Ok(()) };
		// The deadline does not depend on the time asked about, so any time finds it. The
		// time that matters is one around it: under either policy, to the second.
		let around = if at_raised_deadline { &higher } else { &base };
		let deadline = around.assess(&derived, first_observed_at, T0).map(|check| check.deadline);
		prop_assert!(deadline.is_some(), "{derived:?}");
		let now = shifted(deadline.unwrap_or(T0), offset);

		let before = base.assess(&derived, first_observed_at, now);
		let after = higher.assess(&derived, first_observed_at, now);

		prop_assert!(before.is_some() && after.is_some(), "{before:?} {after:?}");
		if let (Some(before), Some(after)) = (before, after) {
			prop_assert!(after.deadline >= before.deadline, "{before:?} {after:?}");
			prop_assert!(before.overdue || !after.overdue, "{before:?} {after:?}");
		}
	}

	#[test]
	fn raising_a_budget_never_makes_a_searched_item_overdue_earlier(
		search in proptest::option::of(search()),
		times in (timestamp(), 0_u64..2_000_000, timestamp()),
		policy in policy(),
		by in proptest::array::uniform11(0_u64..=7_000_000),
		anchor in select(vec![Anchor::Due, Anchor::WindowEnd, Anchor::Deadline]),
		offset in offset(),
	) {
		let (due_at, searched_after, first_observed_at) = times;
		let finished_at = due_at.saturating_add(Duration::from_secs(searched_after));
		let last_search = search.map(|search| SearchObservation { finished_at, ..search });
		let observation = ItemObservation {
			schedule: Schedule::Episode { air_date: Some(due_at), runtime: Fact::Unknown },
			last_search: Fact::Known(last_search),
			..testing::episode()
		};
		let base = Budgets::new(policy.clone());
		let higher = Budgets::new(raised(&policy, by));
		prop_assert!(base.is_ok() && higher.is_ok(), "{base:?} {higher:?}");
		let (Ok(base), Ok(higher)) = (base, higher) else { return Ok(()) };
		// Release night ends a fixed time after the item is due, and which budget runs turns
		// on it, so the times that matter are the due time, the end of release night and the
		// deadline that stands once the search is in.
		let now = shifted(
			match anchor {
				Anchor::Due => due_at,
				Anchor::WindowEnd => due_at.saturating_add(policy.release_night_window),
				Anchor::Deadline => derive(&observation, finished_at, &base)
					.and_then(|derived| base.assess(&derived, first_observed_at, finished_at))
					.map_or(finished_at, |check| check.deadline),
			},
			offset,
		);

		let derived = derive(&observation, now, &base);
		let before = derived.and_then(|derived| base.assess(&derived, first_observed_at, now));
		let after = derived.and_then(|derived| higher.assess(&derived, first_observed_at, now));

		// The window is the same in both, so the state is too.
		prop_assert_eq!(derived, derive(&observation, now, &higher));
		// Everything about the item has been read, so a budget runs from the moment it is due.
		prop_assert_eq!(before.is_some(), now >= due_at, "{:?}", derived);
		prop_assert_eq!(before.is_some(), after.is_some());
		if let (Some(before), Some(after)) = (before, after) {
			prop_assert!(after.deadline >= before.deadline, "{before:?} {after:?}");
			prop_assert!(before.overdue || !after.overdue, "{before:?} {after:?}");
		}
	}

	#[test]
	fn the_missing_set_is_exactly_what_the_two_apps_would_list(
		observations in proptest::collection::vec(observation(), 0..40),
		now in timestamp(),
	) {
		let missing = missing_set(&observations, now);

		// The two rules, spelled out again without the function under test.
		let mut expected = BTreeSet::new();
		for observation in &observations {
			let monitored = observation.monitored == Fact::Known(true);
			let without_file = observation.file == Fact::Known(None);
			let listed = match observation.schedule {
				Schedule::Episode { air_date: Some(air_date), runtime: Fact::Known(runtime) } => {
					observation.series_monitored == Fact::Known(true)
						&& air_date.saturating_add(runtime) <= now
				}
				Schedule::Episode { .. } => false,
				Schedule::Movie { year, .. } => matches!(year, Fact::Known(year) if year > 0),
			};
			if monitored && without_file && listed {
				expected.insert(observation.key);
			}
		}
		prop_assert_eq!(missing, expected);
	}

	#[test]
	fn a_missing_episode_is_an_item_past_not_due_and_without_a_file(
		observation in observation(),
		broadcast in (timestamp(), 0_u64..10_800, 0_u64..100_000_000),
		budgets in budgets(),
	) {
		// A movie can be missing for Radarr and not due for healer, so this holds for
		// episodes alone.
		let (air_date, runtime, lag) = broadcast;
		let runtime = Duration::from_secs(runtime);
		let observation = ItemObservation {
			monitored: Fact::Known(true),
			series_monitored: Fact::Known(true),
			schedule: Schedule::Episode { air_date: Some(air_date), runtime: Fact::Known(runtime) },
			file: Fact::Known(None),
			..observation
		};
		let now = air_date.saturating_add(runtime).saturating_add(Duration::from_secs(lag));

		let missing = is_missing(&observation, now);
		let state = derive(&observation, now, &budgets).map(|derived| derived.state);

		prop_assert!(missing);
		prop_assert!(state.is_some_and(|state| state != ItemState::NotDue && !state.has_file()));
	}

	#[test]
	fn events_tell_two_standings_apart(
		previous in proptest::option::of(standing()),
		current in standing(),
	) {
		let events: Vec<Event> = transitions(previous, current).collect();

		prop_assert_eq!(events.is_empty(), previous == Some(current));
		let state_changed = events.iter().any(|event| matches!(event, Event::StateChanged { .. }));
		prop_assert_eq!(state_changed, previous.map(|previous| previous.state) != Some(current.state));
		let became_overdue = events.iter().find_map(|event| match event {
			Event::BecameOverdue { rule } => Some(*rule),
			_ => None,
		});
		let was_overdue = previous.and_then(|previous| previous.overdue);
		let newly_overdue = current.overdue.filter(|_| current.overdue != was_overdue);
		prop_assert_eq!(became_overdue, newly_overdue);
	}
}

fn standing() -> impl Strategy<Value = Standing> {
	(
		select(ItemState::ALL.to_vec()),
		proptest::option::of(select(BudgetRule::ALL.to_vec())),
	)
		.prop_map(|(state, overdue)| Standing { state, overdue })
}
