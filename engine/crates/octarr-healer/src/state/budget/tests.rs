use super::*;
use crate::state::derive;
use crate::state::item::{Flags, ItemState};
use crate::state::observation::{ItemObservation, SearchObservation, SearchOutcome};
use crate::state::testing::{T0, ago, airing, days, episode, hours, minutes, searched, seconds};
use crate::state::{Fact, Standing};

fn derived(state: ItemState, clock: Clock) -> Derived {
	Derived {
		state,
		flags: Flags::NONE,
		entered_at: None,
		not_before: None,
		due_at: None,
		clock,
	}
}

#[test]
fn the_defaults_are_the_documented_ones_and_valid() {
	let policy = BudgetPolicy::default();

	let checked = Budgets::new(policy.clone());

	assert_eq!(checked.as_ref(), Ok(&Budgets::default()));
	assert_eq!(policy.first_search, hours(6));
	assert_eq!(policy.backlog_search, days(7));
	assert_eq!(policy.backlog_search_max, days(30));
	assert_eq!(policy.metadata, hours(2));
	assert_eq!(policy.stalled, hours(12));
	assert_eq!(policy.import, minutes(30));
	assert_eq!(policy.media_server, minutes(30));
	assert_eq!(policy.file_check, minutes(30));
	assert_eq!(policy.subtitles, hours(24));
	assert_eq!(policy.release_night_window, hours(48));
	assert_eq!(
		policy.release_night_ladder,
		[hours(1), hours(3), hours(6), hours(12), hours(24)]
	);
	assert_eq!(policy.rejected_by_profile, days(14));
}

#[test]
fn a_budget_out_of_range_is_refused_with_a_clear_message() {
	let default = BudgetPolicy::default;
	let cases = [
		(
			BudgetPolicy {
				stalled: Duration::ZERO,
				..default()
			},
			BudgetError::OutOfRange {
				budget: "stalled",
				value: Duration::ZERO,
			},
			"budget `stalled` is zero; a budget must be between 1 min and 365 d",
		),
		(
			BudgetPolicy {
				import: seconds(59),
				..default()
			},
			BudgetError::OutOfRange {
				budget: "import",
				value: seconds(59),
			},
			"budget `import` is 59 s, which is too short; a budget must be between 1 min and 365 d",
		),
		(
			BudgetPolicy {
				rejected_by_profile: days(366),
				..default()
			},
			BudgetError::OutOfRange {
				budget: "rejected_by_profile",
				value: days(366),
			},
			"budget `rejected_by_profile` is 366 d, which is too long; a budget must be between 1 min \
			 and 365 d",
		),
		(
			BudgetPolicy {
				release_night_window: Duration::ZERO,
				..default()
			},
			BudgetError::OutOfRange {
				budget: "release_night_window",
				value: Duration::ZERO,
			},
			"budget `release_night_window` is zero; a budget must be between 1 min and 365 d",
		),
	];

	for (policy, expected, message) in cases {
		let result = Budgets::new(policy);

		assert_eq!(result.as_ref(), Err(&expected));
		assert_eq!(expected.to_string(), message);
	}
}

#[test]
fn a_malformed_back_off_or_ladder_is_refused_with_a_clear_message() {
	let default = BudgetPolicy::default;
	let ladder = |release_night_ladder| BudgetPolicy {
		release_night_ladder,
		..default()
	};
	let cases = [
		(
			BudgetPolicy {
				backlog_search_max: days(3),
				..default()
			},
			BudgetError::BackoffBelowBase {
				base: days(7),
				max: days(3),
			},
			"`backlog_search_max` (3 d) is shorter than `backlog_search` (7 d); the back-off can \
			 only lengthen the interval between searches",
		),
		(
			ladder(Vec::new()),
			BudgetError::EmptyLadder,
			"`release_night_ladder` is empty; it needs at least one step",
		),
		(
			ladder(vec![hours(1), Duration::ZERO]),
			BudgetError::LadderStepOutOfRange {
				step: 2,
				value: Duration::ZERO,
			},
			"step 2 of `release_night_ladder` is zero; a budget must be between 1 min and 365 d",
		),
		(
			ladder(vec![hours(1), hours(3), minutes(90)]),
			BudgetError::LadderNotAscending {
				step: 3,
				value: minutes(90),
				previous: hours(3),
			},
			"step 3 of `release_night_ladder` (90 min) is not longer than the step before it \
			 (3 h); each wait must be longer than the last",
		),
		(
			ladder(vec![hours(1), hours(1)]),
			BudgetError::LadderNotAscending {
				step: 2,
				value: hours(1),
				previous: hours(1),
			},
			"step 2 of `release_night_ladder` (1 h) is not longer than the step before it (1 h); \
			 each wait must be longer than the last",
		),
	];

	for (policy, expected, message) in cases {
		let result = Budgets::new(policy);

		assert_eq!(result.as_ref(), Err(&expected));
		assert_eq!(expected.to_string(), message);
	}
}

/// The default policy with the named budget set to zero.
fn with_zero(budget: &str) -> BudgetPolicy {
	let mut policy = BudgetPolicy::default();
	let field = match budget {
		"first_search" => &mut policy.first_search,
		"backlog_search" => &mut policy.backlog_search,
		"backlog_search_max" => &mut policy.backlog_search_max,
		"metadata" => &mut policy.metadata,
		"stalled" => &mut policy.stalled,
		"import" => &mut policy.import,
		"media_server" => &mut policy.media_server,
		"file_check" => &mut policy.file_check,
		"subtitles" => &mut policy.subtitles,
		"release_night_window" => &mut policy.release_night_window,
		"rejected_by_profile" => &mut policy.rejected_by_profile,
		other => panic!("no budget is called {other}"),
	};
	*field = Duration::ZERO;
	policy
}

#[test]
fn every_single_budget_is_checked_for_zero() {
	let cases = [
		"first_search",
		"backlog_search",
		"backlog_search_max",
		"metadata",
		"stalled",
		"import",
		"media_server",
		"file_check",
		"subtitles",
		"release_night_window",
		"rejected_by_profile",
	];

	for budget in cases {
		let result = Budgets::new(with_zero(budget));

		assert_eq!(
			result,
			Err(BudgetError::OutOfRange {
				budget,
				value: Duration::ZERO
			})
		);
	}
}

#[test]
fn the_bounds_themselves_are_accepted() {
	let cases = [
		BudgetPolicy {
			import: SHORTEST_BUDGET,
			..BudgetPolicy::default()
		},
		BudgetPolicy {
			rejected_by_profile: LONGEST_BUDGET,
			..BudgetPolicy::default()
		},
		BudgetPolicy {
			backlog_search_max: days(7),
			..BudgetPolicy::default()
		},
		BudgetPolicy {
			release_night_ladder: vec![SHORTEST_BUDGET],
			..BudgetPolicy::default()
		},
	];

	for policy in cases {
		let result = Budgets::new(policy.clone());

		assert_eq!(result.map(|budgets| budgets.policy().clone()), Ok(policy));
	}
}

#[test]
fn the_search_rows_of_the_table_hold_to_the_second() {
	let backlog = Clock::BacklogSearch {
		last_search_at: T0,
		fruitless: 1,
	};
	let release_night = Clock::ReleaseNight {
		last_search_at: T0,
		rejected: 1,
	};
	let rejected = Clock::RejectedByProfile;
	let cases = [
		(
			ItemState::Wanted,
			Clock::FirstSearch,
			BudgetRule::FirstSearch,
			hours(6),
			"F-S1",
		),
		(
			ItemState::Wanted,
			backlog,
			BudgetRule::BacklogSearch,
			days(7),
			"F-S1",
		),
		(
			ItemState::NoRelease,
			backlog,
			BudgetRule::BacklogSearch,
			days(7),
			"F-S1",
		),
		(
			ItemState::Wanted,
			release_night,
			BudgetRule::ReleaseNight,
			hours(1),
			"F-S15",
		),
		(
			ItemState::RejectedByProfile,
			rejected,
			BudgetRule::RejectedByProfile,
			days(14),
			"F-D1",
		),
	];
	let budgets = Budgets::default();

	for (state, clock, rule, budget, cause) in cases {
		let item = derived(state, clock);
		let deadline = T0.saturating_add(budget);

		let just_inside = budgets.assess(&item, T0, deadline.saturating_sub(seconds(1)));
		let exactly_at = budgets.assess(&item, T0, deadline);
		let just_past = budgets.assess(&item, T0, deadline.saturating_add(seconds(1)));

		let inside = Some(BudgetCheck {
			rule,
			deadline,
			overdue: false,
		});
		let past = Some(BudgetCheck {
			rule,
			deadline,
			overdue: true,
		});
		assert_eq!(just_inside, inside, "{state} {rule}");
		assert_eq!(exactly_at, inside, "{state} {rule}");
		assert_eq!(just_past, past, "{state} {rule}");
		assert_eq!(rule.cause().id(), cause, "{state} {rule}");
	}
}

#[test]
fn the_download_rows_of_the_table_hold_to_the_second() {
	let finished = Clock::Import {
		finished_at: Some(T0),
	};
	let undated = Clock::Import { finished_at: None };
	let cases = [
		(
			ItemState::NoMetadata,
			Clock::Metadata,
			BudgetRule::Metadata,
			hours(2),
			"F-Q2",
		),
		(
			ItemState::Stalled,
			Clock::Stalled,
			BudgetRule::Stalled,
			hours(12),
			"F-Q1",
		),
		(
			ItemState::Downloaded,
			finished,
			BudgetRule::Import,
			minutes(30),
			"F-I0",
		),
		(
			ItemState::ImportBlocked,
			undated,
			BudgetRule::Import,
			minutes(30),
			"F-I0",
		),
	];
	let budgets = Budgets::default();

	for (state, clock, rule, budget, cause) in cases {
		let item = derived(state, clock);
		let deadline = T0.saturating_add(budget);

		let just_inside = budgets.assess(&item, T0, deadline.saturating_sub(seconds(1)));
		let exactly_at = budgets.assess(&item, T0, deadline);
		let just_past = budgets.assess(&item, T0, deadline.saturating_add(seconds(1)));

		let inside = Some(BudgetCheck {
			rule,
			deadline,
			overdue: false,
		});
		let past = Some(BudgetCheck {
			rule,
			deadline,
			overdue: true,
		});
		assert_eq!(just_inside, inside, "{state} {rule}");
		assert_eq!(exactly_at, inside, "{state} {rule}");
		assert_eq!(just_past, past, "{state} {rule}");
		assert_eq!(rule.cause().id(), cause, "{state} {rule}");
	}
}

#[test]
fn the_library_rows_of_the_table_hold_to_the_second() {
	let unlisted = Clock::MediaServer;
	let both_checks = Clock::Checks {
		file_check: true,
		subtitles: true,
	};
	let file_check = Clock::Checks {
		file_check: true,
		subtitles: false,
	};
	let subtitles = Clock::Checks {
		file_check: false,
		subtitles: true,
	};
	let cases = [
		(
			ItemState::Imported,
			unlisted,
			BudgetRule::MediaServer,
			minutes(30),
			"F-L3",
		),
		(
			ItemState::Visible,
			both_checks,
			BudgetRule::FileCheck,
			minutes(30),
			"F-L10",
		),
		(
			ItemState::Visible,
			file_check,
			BudgetRule::FileCheck,
			minutes(30),
			"F-L10",
		),
		(
			ItemState::Visible,
			subtitles,
			BudgetRule::Subtitles,
			hours(24),
			"F-L7",
		),
	];
	let budgets = Budgets::default();

	for (state, clock, rule, budget, cause) in cases {
		let item = derived(state, clock);
		let deadline = T0.saturating_add(budget);

		let just_inside = budgets.assess(&item, T0, deadline.saturating_sub(seconds(1)));
		let exactly_at = budgets.assess(&item, T0, deadline);
		let just_past = budgets.assess(&item, T0, deadline.saturating_add(seconds(1)));

		let inside = Some(BudgetCheck {
			rule,
			deadline,
			overdue: false,
		});
		let past = Some(BudgetCheck {
			rule,
			deadline,
			overdue: true,
		});
		assert_eq!(just_inside, inside, "{state} {rule}");
		assert_eq!(exactly_at, inside, "{state} {rule}");
		assert_eq!(just_past, past, "{state} {rule}");
		assert_eq!(rule.cause().id(), cause, "{state} {rule}");
	}
}

#[test]
fn a_changed_policy_moves_each_deadline() {
	let policy = BudgetPolicy {
		first_search: hours(1),
		backlog_search: days(2),
		backlog_search_max: days(5),
		metadata: minutes(10),
		stalled: hours(3),
		import: minutes(5),
		media_server: minutes(7),
		file_check: minutes(9),
		subtitles: hours(2),
		release_night_window: hours(24),
		release_night_ladder: vec![minutes(15), minutes(45)],
		rejected_by_profile: days(3),
	};
	let Ok(budgets) = Budgets::new(policy) else {
		panic!("the policy is valid")
	};
	let cases = [
		(Clock::FirstSearch, hours(1)),
		(
			Clock::BacklogSearch {
				last_search_at: T0,
				fruitless: 2,
			},
			days(4),
		),
		(
			Clock::BacklogSearch {
				last_search_at: T0,
				fruitless: 3,
			},
			days(5),
		),
		(
			Clock::ReleaseNight {
				last_search_at: T0,
				rejected: 2,
			},
			minutes(45),
		),
		(Clock::Metadata, minutes(10)),
		(Clock::Stalled, hours(3)),
		(Clock::Import { finished_at: None }, minutes(5)),
		(Clock::MediaServer, minutes(7)),
		(
			Clock::Checks {
				file_check: true,
				subtitles: true,
			},
			minutes(9),
		),
		(
			Clock::Checks {
				file_check: false,
				subtitles: true,
			},
			hours(2),
		),
		(Clock::RejectedByProfile, days(3)),
	];

	for (clock, budget) in cases {
		let check = budgets.assess(&derived(ItemState::Wanted, clock), T0, T0);

		assert_eq!(
			check.map(|check| check.deadline),
			Some(T0.saturating_add(budget)),
			"{clock:?}"
		);
	}
}

#[test]
fn what_follows_each_rule_is_the_tables_last_column() {
	let cases = [
		(BudgetRule::FirstSearch, Then::Search, "F-S1"),
		(BudgetRule::BacklogSearch, Then::Search, "F-S1"),
		(
			BudgetRule::ReleaseNight,
			Then::Cause(BudgetCause::ReleaseNight),
			"F-S15",
		),
		(
			BudgetRule::Metadata,
			Then::Cause(BudgetCause::NoMetadata),
			"F-Q2",
		),
		(
			BudgetRule::Stalled,
			Then::Cause(BudgetCause::StalledTransfer),
			"F-Q1",
		),
		(
			BudgetRule::Import,
			Then::Cause(BudgetCause::NotImported),
			"F-I0",
		),
		(
			BudgetRule::MediaServer,
			Then::Cause(BudgetCause::NotInMediaServer),
			"F-L3",
		),
		(
			BudgetRule::FileCheck,
			Then::Cause(BudgetCause::UnverifiedFile),
			"F-L10",
		),
		(
			BudgetRule::Subtitles,
			Then::Cause(BudgetCause::NoSubtitles),
			"F-L7",
		),
		(BudgetRule::RejectedByProfile, Then::StopgapPolicy, "F-D1"),
	];

	assert_eq!(cases.map(|(rule, _, _)| rule), BudgetRule::ALL);
	for (rule, then, cause) in cases {
		assert_eq!(rule.then(), then, "{rule}");
		assert_eq!(rule.cause().to_string(), cause, "{rule}");
	}
}

#[test]
fn the_release_night_ladder_climbs_and_then_repeats_its_last_step() {
	let budgets = Budgets::default();
	let expected = [1, 1, 3, 6, 12, 24, 24, 24].map(hours);

	let steps: Vec<Duration> = (0..8)
		.map(|fruitless| budgets.release_night_step(fruitless))
		.collect();

	assert_eq!(steps, expected);
	assert_eq!(budgets.release_night_step(u32::MAX), hours(24));
}

#[test]
fn the_backlog_waits_seven_then_fourteen_then_thirty_days() {
	let budgets = Budgets::default();
	let expected = [7, 7, 14, 30, 30, 30, 30].map(days);

	let intervals: Vec<Duration> = (0..7)
		.map(|fruitless| budgets.backlog_interval(fruitless))
		.collect();

	assert_eq!(intervals, expected);
	assert_eq!(budgets.backlog_interval(u32::MAX), days(30));
}

#[test]
fn the_second_backlog_wait_stops_at_the_longest_interval() {
	let policy = BudgetPolicy {
		backlog_search_max: days(10),
		..BudgetPolicy::default()
	};
	let Ok(budgets) = Budgets::new(policy) else {
		panic!("the policy is valid")
	};

	let intervals = [1, 2, 3].map(|fruitless| budgets.backlog_interval(fruitless));

	assert_eq!(intervals, [days(7), days(10), days(10)]);
}

#[test]
fn the_first_search_budget_counts_from_the_due_time() {
	let budgets = Budgets::default();
	let first_search = derived(ItemState::Wanted, Clock::FirstSearch);
	// Due eight hours ago and seen for the first time now: there is no fresh six hours.
	let seen_late = ItemObservation {
		schedule: airing(ago(hours(8))),
		..episode()
	};
	// Due an hour ago by a date that moved, with an observation of `wanted` three days old.
	let date_moved = Derived {
		due_at: Some(ago(hours(1))),
		..first_search
	};

	let late = derive(&seen_late, T0, &budgets).and_then(|item| budgets.assess(&item, T0, T0));
	let moved = budgets.assess(&date_moved, ago(days(3)), T0);
	let undated = budgets.assess(&first_search, ago(hours(2)), T0);

	let rule = BudgetRule::FirstSearch;
	let in_five_hours = T0.saturating_add(hours(5));
	let in_four_hours = T0.saturating_add(hours(4));
	assert_eq!(
		late,
		Some(BudgetCheck {
			rule,
			deadline: ago(hours(2)),
			overdue: true
		})
	);
	assert_eq!(
		moved,
		Some(BudgetCheck {
			rule,
			deadline: in_five_hours,
			overdue: false
		})
	);
	assert_eq!(
		undated,
		Some(BudgetCheck {
			rule,
			deadline: in_four_hours,
			overdue: false
		})
	);
}

#[test]
fn a_release_night_plays_out_search_by_search() {
	// The episode aired at T0. Every search finds only releases the profile rejects, and each
	// one happens exactly when the ladder asks for it.
	let aired = ItemObservation {
		schedule: airing(T0),
		..episode()
	};
	let budgets = Budgets::default();
	let first_search_at = T0.saturating_add(minutes(10));
	let waits = [hours(1), hours(3), hours(6), hours(12), hours(24)];
	let mut searched_at = first_search_at;
	let mut seen = Vec::new();

	for (fruitless, wait) in (1..).zip(waits) {
		let observation = ItemObservation {
			last_search: Fact::Known(Some(SearchObservation {
				finished_at: searched_at,
				outcome: SearchOutcome::OnlyRejected,
				fruitless,
				outcome_run: fruitless,
				outcome_since: Some(first_search_at),
			})),
			..aired
		};
		let now = searched_at.saturating_add(minutes(1));
		let Some(item) = derive(&observation, now, &budgets) else {
			panic!("an item")
		};
		let check = budgets.assess(&item, first_search_at, now);
		seen.push((item.state, check.map(|check| (check.rule, check.deadline))));
		searched_at = searched_at.saturating_add(wait);
	}

	// The first four searches fall inside the 48 hours after the air date. The fifth comes
	// 22 hours and 10 minutes in, so its 24-hour wait is still a release-night wait.
	let on_the_ladder = |at: Timestamp, wait| {
		(
			ItemState::Wanted,
			Some((BudgetRule::ReleaseNight, at.saturating_add(wait))),
		)
	};
	let at = |offset| first_search_at.saturating_add(offset);
	assert_eq!(
		seen,
		[
			on_the_ladder(at(hours(0)), hours(1)),
			on_the_ladder(at(hours(1)), hours(3)),
			on_the_ladder(at(hours(4)), hours(6)),
			on_the_ladder(at(hours(10)), hours(12)),
			on_the_ladder(at(hours(22)), hours(24)),
		]
	);
}

#[test]
fn after_release_night_the_rejection_counts_fourteen_days() {
	let observation = ItemObservation {
		schedule: airing(ago(days(20))),
		last_search: Fact::Known(Some(SearchObservation {
			finished_at: ago(days(1)),
			outcome: SearchOutcome::OnlyRejected,
			fruitless: 4,
			outcome_run: 4,
			outcome_since: Some(ago(days(19))),
		})),
		..episode()
	};
	let budgets = Budgets::default();

	let item = derive(&observation, T0, &budgets);
	let check = item.and_then(|item| budgets.assess(&item, T0, T0));

	// The run of rejections began a day after the air date, inside release night, so the state
	// is dated from the end of release night: 18 days ago.
	assert_eq!(item.map(|item| item.entered_at), Some(Some(ago(days(18)))));
	assert_eq!(
		check,
		Some(BudgetCheck {
			rule: BudgetRule::RejectedByProfile,
			deadline: ago(days(4)),
			overdue: true
		})
	);
}

#[test]
fn a_backlog_plays_out_search_by_search() {
	let budgets = Budgets::default();
	let expected = [days(7), days(14), days(30), days(30), days(30)];

	for (fruitless, interval) in (1..).zip(expected) {
		let observation = ItemObservation {
			last_search: Fact::Known(Some(SearchObservation {
				finished_at: ago(days(3)),
				outcome: SearchOutcome::NothingFound,
				fruitless,
				outcome_run: fruitless,
				outcome_since: None,
			})),
			..episode()
		};

		let item = derive(&observation, T0, &budgets);
		let check = item.and_then(|item| budgets.assess(&item, T0, T0));

		let deadline = ago(days(3)).saturating_add(interval);
		assert_eq!(
			check,
			Some(BudgetCheck {
				rule: BudgetRule::BacklogSearch,
				deadline,
				overdue: false
			}),
			"search {fruitless}"
		);
	}
}

#[test]
fn the_entry_time_from_the_observations_wins_over_the_first_observation() {
	let stalled_since = ago(hours(13));
	let item = Derived {
		entered_at: Some(stalled_since),
		..derived(ItemState::Stalled, Clock::Stalled)
	};
	let first_observed_at = ago(hours(1));

	let check = Budgets::default().assess(&item, first_observed_at, T0);

	assert_eq!(
		check,
		Some(BudgetCheck {
			rule: BudgetRule::Stalled,
			deadline: ago(hours(1)),
			overdue: true
		})
	);
}

#[test]
fn the_import_budget_counts_from_the_end_of_the_transfer() {
	let finished_at = Some(ago(minutes(40)));
	let blocked_since = ago(minutes(5));
	let item = derived(ItemState::ImportBlocked, Clock::Import { finished_at });

	let check = Budgets::default().assess(&item, blocked_since, T0);

	assert_eq!(
		check,
		Some(BudgetCheck {
			rule: BudgetRule::Import,
			deadline: ago(minutes(10)),
			overdue: true
		})
	);
}

#[test]
fn a_visible_item_reports_the_check_whose_deadline_comes_first() {
	let both = derived(
		ItemState::Visible,
		Clock::Checks {
			file_check: true,
			subtitles: true,
		},
	);
	let subtitles_sooner = BudgetPolicy {
		subtitles: minutes(10),
		..BudgetPolicy::default()
	};
	let Ok(subtitles_sooner) = Budgets::new(subtitles_sooner) else {
		panic!("the policy is valid")
	};
	let equal = BudgetPolicy {
		subtitles: minutes(30),
		..BudgetPolicy::default()
	};
	let Ok(equal) = Budgets::new(equal) else {
		panic!("the policy is valid")
	};

	let by_default = Budgets::default().assess(&both, T0, T0);
	let reversed = subtitles_sooner.assess(&both, T0, T0);
	let tied = equal.assess(&both, T0, T0);

	assert_eq!(
		by_default.map(|check| check.rule),
		Some(BudgetRule::FileCheck)
	);
	assert_eq!(
		reversed.map(|check| check.rule),
		Some(BudgetRule::Subtitles)
	);
	assert_eq!(tied.map(|check| check.rule), Some(BudgetRule::FileCheck));
}

#[test]
fn no_budget_runs_without_a_clock() {
	let budgets = Budgets::default();
	let cases = [
		derived(ItemState::NotDue, Clock::None),
		derived(ItemState::Searching, Clock::None),
		derived(ItemState::Grabbed, Clock::None),
		derived(ItemState::Downloading, Clock::None),
		derived(ItemState::Complete, Clock::None),
		derived(
			ItemState::Visible,
			Clock::Checks {
				file_check: false,
				subtitles: false,
			},
		),
	];

	for item in cases {
		let check = budgets.assess(&item, ago(days(300)), T0);

		assert_eq!(check, None, "{}", item.state);
	}
}

#[test]
fn a_held_or_excluded_item_is_never_overdue() {
	let budgets = Budgets::default();
	let long_ago = ago(days(300));
	let cases = [
		Flags::HELD,
		Flags::EXCLUDED,
		Flags::HELD.with(Flags::EXCLUDED),
	];

	for flags in cases {
		let item = Derived {
			flags,
			..derived(ItemState::Stalled, Clock::Stalled)
		};

		let check = budgets.assess(&item, long_ago, T0);

		assert_eq!(check, None, "{flags:?}");
	}
}

#[test]
fn the_other_flags_leave_the_budget_running() {
	let flags = Flags::STOPGAP.with(Flags::UPGRADE_WANTED);
	let item = Derived {
		flags,
		..derived(ItemState::Imported, Clock::MediaServer)
	};

	let check = Budgets::default().assess(&item, ago(hours(1)), T0);

	assert_eq!(check.map(|check| check.overdue), Some(true));
}

#[test]
fn a_standing_is_overdue_only_past_the_deadline() {
	let item = derived(ItemState::Imported, Clock::MediaServer);
	let budgets = Budgets::default();
	let inside = budgets.assess(&item, T0, T0.saturating_add(minutes(30)));
	let past = budgets.assess(&item, T0, T0.saturating_add(minutes(31)));

	let standing_inside = Standing::new(&item, inside.as_ref());
	let standing_past = Standing::new(&item, past.as_ref());
	let standing_without = Standing::new(&item, None);

	assert_eq!(
		standing_inside,
		Standing {
			state: ItemState::Imported,
			overdue: None
		}
	);
	assert_eq!(
		standing_past,
		Standing {
			state: ItemState::Imported,
			overdue: Some(BudgetRule::MediaServer)
		}
	);
	assert_eq!(
		standing_without,
		Standing {
			state: ItemState::Imported,
			overdue: None
		}
	);
}

#[test]
fn a_grab_that_left_no_trace_waits_one_backlog_interval() {
	let observation = ItemObservation {
		last_search: searched(SearchOutcome::Grabbed, days(8)),
		..episode()
	};
	let budgets = Budgets::default();

	let item = derive(&observation, T0, &budgets);
	let check = item.and_then(|item| budgets.assess(&item, T0, T0));

	assert_eq!(
		check,
		Some(BudgetCheck {
			rule: BudgetRule::BacklogSearch,
			deadline: ago(days(1)),
			overdue: true
		})
	);
}
