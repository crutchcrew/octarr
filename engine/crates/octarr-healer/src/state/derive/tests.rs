use super::*;
use crate::state::budget::{BudgetCheck, BudgetRule};
use crate::state::observation::{
	ItemKey, Listing, MinimumAvailability, OwnerFlags, Progress, RunningSearch, Schedule,
	SearchObservation,
};
use crate::state::testing::{
	T0, ago, airing, days, episode, file_seen, hours, listed, minutes, queued, searched,
	transfer_in, unaired, undated,
};

fn movie(
	minimum_availability: MinimumAvailability,
	digital_release: Option<Timestamp>,
) -> Schedule {
	Schedule::Movie {
		year: Fact::Known(2025),
		minimum_availability,
		in_cinemas: None,
		digital_release,
		physical_release: None,
	}
}

fn carried_by(transfer: TransferObservation) -> ItemObservation {
	ItemObservation {
		transfer: Fact::Known(Some(transfer)),
		..episode()
	}
}

fn row(queue: QueueObservation) -> ItemObservation {
	ItemObservation {
		queue: Fact::Known(Some(queue)),
		..episode()
	}
}

fn tracked(state: TrackedState, status: TrackedStatus) -> QueueObservation {
	QueueObservation {
		tracked_state: Fact::Known(state),
		tracked_status: Fact::Known(status),
		..QueueObservation::default()
	}
}

fn with_file() -> ItemObservation {
	ItemObservation {
		file: file_seen(hours(3)),
		..episode()
	}
}

#[test]
fn not_due_is_an_item_nothing_points_at_yet() {
	let tomorrow = T0.saturating_add(days(1));
	let cases = [
		("no air date and no release", unaired(), None),
		(
			"airs tomorrow",
			ItemObservation {
				schedule: airing(tomorrow),
				..episode()
			},
			Some(tomorrow),
		),
		(
			"a movie whose release is still ahead",
			ItemObservation {
				schedule: movie(MinimumAvailability::Released, Some(tomorrow)),
				..episode()
			},
			Some(tomorrow),
		),
		(
			"a movie with no dates",
			ItemObservation {
				schedule: movie(MinimumAvailability::Released, None),
				..episode()
			},
			None,
		),
		(
			"searched early and nothing found",
			ItemObservation {
				last_search: searched(SearchOutcome::NothingFound, hours(1)),
				..unaired()
			},
			None,
		),
		(
			"a search running early",
			ItemObservation {
				running_search: Fact::Known(Some(RunningSearch::default())),
				..unaired()
			},
			None,
		),
		(
			"nothing read yet",
			ItemObservation::new(ItemKey::Movie { movie: 9 }, undated()),
			None,
		),
	];

	for (label, observation, expected_date) in cases {
		let derived = derive(&observation, T0, &Budgets::default());

		let Some(derived) = derived else {
			panic!("{label}: not an item")
		};
		assert_eq!(derived.state, ItemState::NotDue, "{label}");
		assert_eq!(derived.due_at, expected_date, "{label}");
		assert_eq!(derived.entered_at, None, "{label}");
		assert_eq!(derived.clock, Clock::None, "{label}");
	}
}

#[test]
fn wanted_is_due_with_no_file_and_nothing_on_its_way() {
	let rejected_an_hour_ago = searched(SearchOutcome::OnlyRejected, hours(1));
	let cases = [
		(
			"aired, with no search on record",
			episode(),
			Clock::FirstSearch,
		),
		(
			"airs this instant",
			ItemObservation {
				schedule: airing(T0),
				..episode()
			},
			Clock::FirstSearch,
		),
		(
			"a release seen before the air date",
			ItemObservation {
				schedule: airing(T0.saturating_add(days(2))),
				first_release_seen_at: Some(ago(hours(1))),
				..episode()
			},
			Clock::FirstSearch,
		),
		(
			"a movie wanted from its announcement",
			ItemObservation {
				schedule: movie(MinimumAvailability::Announced, None),
				..episode()
			},
			Clock::FirstSearch,
		),
		(
			"a grab that left no trace",
			ItemObservation {
				last_search: searched(SearchOutcome::Grabbed, hours(2)),
				..episode()
			},
			Clock::BacklogSearch {
				last_search_at: ago(hours(2)),
				fruitless: 0,
			},
		),
		(
			"release night: due for five hours, only rejected releases",
			ItemObservation {
				schedule: airing(ago(hours(5))),
				last_search: rejected_an_hour_ago,
				..episode()
			},
			Clock::ReleaseNight {
				last_search_at: ago(hours(1)),
				rejected: 1,
			},
		),
		(
			"release night counted from an early release, not the air date",
			ItemObservation {
				schedule: airing(T0.saturating_add(days(1))),
				first_release_seen_at: Some(ago(hours(47))),
				last_search: rejected_an_hour_ago,
				..episode()
			},
			Clock::ReleaseNight {
				last_search_at: ago(hours(1)),
				rejected: 1,
			},
		),
	];

	for (label, observation, expected_clock) in cases {
		let derived = derive(&observation, T0, &Budgets::default());

		let Some(derived) = derived else {
			panic!("{label}: not an item")
		};
		assert_eq!(derived.state, ItemState::Wanted, "{label}");
		assert_eq!(derived.clock, expected_clock, "{label}");
		assert_eq!(derived.entered_at, None, "{label}");
	}
}

#[test]
fn no_search_budget_runs_until_everything_is_read() {
	let rejected_on_release_night = ItemObservation {
		schedule: airing(ago(hours(5))),
		last_search: searched(SearchOutcome::OnlyRejected, hours(1)),
		..episode()
	};
	let found_nothing = ItemObservation {
		last_search: searched(SearchOutcome::NothingFound, days(9)),
		..episode()
	};
	let rejected_for_good = ItemObservation {
		last_search: searched(SearchOutcome::OnlyRejected, days(9)),
		..episode()
	};
	let wanted = ItemState::Wanted;
	let cases = [
		(
			"search history not read",
			ItemObservation {
				last_search: Fact::Unknown,
				..episode()
			},
			wanted,
		),
		(
			"queue not read",
			ItemObservation {
				queue: Fact::Unknown,
				..episode()
			},
			wanted,
		),
		(
			"file not read",
			ItemObservation {
				file: Fact::Unknown,
				..episode()
			},
			wanted,
		),
		(
			"transfer not read",
			ItemObservation {
				transfer: Fact::Unknown,
				..episode()
			},
			wanted,
		),
		(
			"running search not read",
			ItemObservation {
				running_search: Fact::Unknown,
				..episode()
			},
			wanted,
		),
		(
			"rejected on release night, queue not read",
			ItemObservation {
				queue: Fact::Unknown,
				..rejected_on_release_night
			},
			wanted,
		),
		(
			"nothing found, transfer not read",
			ItemObservation {
				transfer: Fact::Unknown,
				..found_nothing
			},
			ItemState::NoRelease,
		),
		(
			"rejected for good, running search not read",
			ItemObservation {
				running_search: Fact::Unknown,
				..rejected_for_good
			},
			ItemState::RejectedByProfile,
		),
	];
	let budgets = Budgets::default();

	for (label, observation, expected_state) in cases {
		let derived = derive(&observation, T0, &budgets);
		let check = derived.and_then(|derived| budgets.assess(&derived, ago(days(60)), T0));

		assert_eq!(
			derived.map(|derived| derived.state),
			Some(expected_state),
			"{label}"
		);
		assert_eq!(
			derived.map(|derived| derived.clock),
			Some(Clock::None),
			"{label}"
		);
		assert_eq!(check, None, "{label}");
	}
}

#[test]
fn the_release_night_ladder_counts_only_the_rejected_searches() {
	// Two searches found nothing; then the first release turned up and the profile rejected it.
	let observation = ItemObservation {
		schedule: airing(ago(hours(5))),
		last_search: Fact::Known(Some(SearchObservation {
			finished_at: ago(minutes(10)),
			outcome: SearchOutcome::OnlyRejected,
			fruitless: 3,
			outcome_run: 1,
			outcome_since: Some(ago(minutes(10))),
		})),
		..episode()
	};
	let budgets = Budgets::default();

	let derived = derive(&observation, T0, &budgets);
	let check = derived.and_then(|derived| budgets.assess(&derived, T0, T0));

	let first_step = Clock::ReleaseNight {
		last_search_at: ago(minutes(10)),
		rejected: 1,
	};
	assert_eq!(derived.map(|derived| derived.clock), Some(first_step));
	assert_eq!(
		check.map(|check| check.deadline),
		Some(ago(minutes(10)).saturating_add(hours(1)))
	);
}

#[test]
fn searching_is_a_search_that_is_running() {
	let started = |started_at| Fact::Known(Some(RunningSearch { started_at }));
	let cases = [
		(
			"the first search",
			ItemObservation {
				running_search: started(Some(ago(minutes(2)))),
				..episode()
			},
			Some(ago(minutes(2))),
		),
		(
			"another search after a fruitless one",
			ItemObservation {
				running_search: started(Some(ago(minutes(1)))),
				last_search: searched(SearchOutcome::NothingFound, days(7)),
				..episode()
			},
			Some(ago(minutes(1))),
		),
		(
			"a search with no known start",
			ItemObservation {
				running_search: started(None),
				..episode()
			},
			None,
		),
	];

	for (label, observation, expected_entry) in cases {
		let derived = derive(&observation, T0, &Budgets::default());

		let Some(derived) = derived else {
			panic!("{label}: not an item")
		};
		assert_eq!(derived.state, ItemState::Searching, "{label}");
		assert_eq!(derived.entered_at, expected_entry, "{label}");
		assert_eq!(derived.clock, Clock::None, "{label}");
	}
}

#[test]
fn no_release_is_a_search_that_found_nothing() {
	let third_in_a_row = Fact::Known(Some(SearchObservation {
		finished_at: ago(days(2)),
		outcome: SearchOutcome::NothingFound,
		fruitless: 3,
		outcome_run: 3,
		outcome_since: Some(ago(days(23))),
	}));
	let cases = [
		(
			"the first search found nothing",
			ItemObservation {
				last_search: searched(SearchOutcome::NothingFound, days(1)),
				..episode()
			},
			Some(ago(days(1))),
			Clock::BacklogSearch {
				last_search_at: ago(days(1)),
				fruitless: 1,
			},
		),
		(
			"the third search in a row found nothing",
			ItemObservation {
				last_search: third_in_a_row,
				..episode()
			},
			Some(ago(days(23))),
			Clock::BacklogSearch {
				last_search_at: ago(days(2)),
				fruitless: 3,
			},
		),
		(
			"nothing found on release night is still nothing found",
			ItemObservation {
				schedule: airing(ago(hours(2))),
				last_search: searched(SearchOutcome::NothingFound, hours(1)),
				..episode()
			},
			Some(ago(hours(1))),
			Clock::BacklogSearch {
				last_search_at: ago(hours(1)),
				fruitless: 1,
			},
		),
	];

	for (label, observation, expected_entry, expected_clock) in cases {
		let derived = derive(&observation, T0, &Budgets::default());

		let Some(derived) = derived else {
			panic!("{label}: not an item")
		};
		assert_eq!(derived.state, ItemState::NoRelease, "{label}");
		assert_eq!(derived.entered_at, expected_entry, "{label}");
		assert_eq!(derived.clock, expected_clock, "{label}");
	}
}

#[test]
fn rejected_by_profile_is_only_rejected_releases_after_release_night() {
	let run_start_unknown = Fact::Known(Some(SearchObservation {
		finished_at: ago(days(1)),
		outcome: SearchOutcome::OnlyRejected,
		fruitless: 2,
		outcome_run: 2,
		outcome_since: None,
	}));
	let cases = [
		(
			"due for ten days, rejected since yesterday",
			ItemObservation {
				last_search: searched(SearchOutcome::OnlyRejected, days(1)),
				..episode()
			},
			Some(ago(days(1))),
		),
		(
			"release night ends this instant",
			ItemObservation {
				schedule: airing(ago(hours(48))),
				last_search: searched(SearchOutcome::OnlyRejected, hours(40)),
				..episode()
			},
			Some(T0),
		),
		(
			"a movie wanted from its announcement has no release night",
			ItemObservation {
				schedule: movie(MinimumAvailability::Announced, None),
				last_search: searched(SearchOutcome::OnlyRejected, minutes(5)),
				..episode()
			},
			Some(ago(minutes(5))),
		),
		(
			"the start of the run is not on record",
			ItemObservation {
				last_search: run_start_unknown,
				..episode()
			},
			None,
		),
	];

	for (label, observation, expected_entry) in cases {
		let derived = derive(&observation, T0, &Budgets::default());

		let Some(derived) = derived else {
			panic!("{label}: not an item")
		};
		assert_eq!(derived.state, ItemState::RejectedByProfile, "{label}");
		assert_eq!(derived.entered_at, expected_entry, "{label}");
		assert_eq!(derived.clock, Clock::RejectedByProfile, "{label}");
	}
}

#[test]
fn grabbed_is_with_the_client_and_not_started() {
	let waiting = TransferObservation {
		first_seen_at: Some(ago(minutes(4))),
		progress: Fact::Known(Progress::NONE),
		..transfer_in(TransferState::Queued)
	};
	let seen_five_minutes_ago = QueueObservation {
		first_seen_at: Some(ago(minutes(5))),
		..QueueObservation::default()
	};
	let cases = [
		(
			"a queue row and nothing else",
			row(seen_five_minutes_ago),
			Some(ago(minutes(5))),
		),
		(
			"a row and a transfer waiting for a slot",
			ItemObservation {
				queue: Fact::Known(Some(seen_five_minutes_ago)),
				..carried_by(waiting)
			},
			Some(ago(minutes(5))),
		),
		(
			"a transfer waiting for a slot",
			carried_by(waiting),
			Some(ago(minutes(4))),
		),
		(
			"a paused transfer with nothing downloaded",
			carried_by(transfer_in(TransferState::Paused)),
			None,
		),
		(
			"a transfer in a state not read",
			carried_by(TransferObservation::default()),
			None,
		),
		(
			"a row held back by a delay",
			row(QueueObservation {
				status: Fact::Known(QueueStatus::Delayed),
				..QueueObservation::default()
			}),
			None,
		),
		(
			"a row without metadata whose transfer has not started",
			ItemObservation {
				queue: Fact::Known(Some(QueueObservation {
					has_metadata: Fact::Known(false),
					..QueueObservation::default()
				})),
				..carried_by(transfer_in(TransferState::Queued))
			},
			None,
		),
		(
			"a failed download still in the queue",
			row(tracked(TrackedState::Failed, TrackedStatus::Error)),
			None,
		),
		(
			"grabbed before any air date",
			ItemObservation {
				queue: queued(),
				..unaired()
			},
			None,
		),
	];

	for (label, observation, expected_entry) in cases {
		let derived = derive(&observation, T0, &Budgets::default());

		let Some(derived) = derived else {
			panic!("{label}: not an item")
		};
		assert_eq!(derived.state, ItemState::Grabbed, "{label}");
		assert_eq!(derived.entered_at, expected_entry, "{label}");
		assert_eq!(derived.clock, Clock::None, "{label}");
	}
}

#[test]
fn no_metadata_is_a_transfer_still_fetching_its_metadata() {
	let fetching = TransferObservation {
		state_since: Some(ago(minutes(20))),
		..transfer_in(TransferState::FetchingMetadata)
	};
	let row_without_metadata = QueueObservation {
		has_metadata: Fact::Known(false),
		..QueueObservation::default()
	};
	let cases = [
		(
			"the transfer is fetching metadata",
			carried_by(fetching),
			Some(ago(minutes(20))),
			Clock::Metadata,
		),
		(
			"the row says so and the client has not been read",
			ItemObservation {
				transfer: Fact::Unknown,
				..row(row_without_metadata)
			},
			None,
			Clock::None,
		),
		(
			"the row says so and the client does not know the transfer",
			ItemObservation {
				transfer: Fact::Known(None),
				..row(row_without_metadata)
			},
			None,
			Clock::None,
		),
	];

	for (label, observation, expected_entry, expected_clock) in cases {
		let derived = derive(&observation, T0, &Budgets::default());

		let Some(derived) = derived else {
			panic!("{label}: not an item")
		};
		assert_eq!(derived.state, ItemState::NoMetadata, "{label}");
		assert_eq!(derived.entered_at, expected_entry, "{label}");
		assert_eq!(derived.clock, expected_clock, "{label}");
	}
}

#[test]
fn downloading_is_a_transfer_under_way() {
	let stalled_with = |connected_seeds| TransferObservation {
		connected_seeds,
		..transfer_in(TransferState::Stalled)
	};
	let at = |permille, state| TransferObservation {
		progress: Fact::Known(Progress::from_permille(permille)),
		..transfer_in(state)
	};
	let cases = [
		(
			"receiving data",
			carried_by(transfer_in(TransferState::Downloading)),
		),
		(
			"stalled with seeds connected",
			carried_by(stalled_with(Fact::Known(3))),
		),
		(
			"stalled with an unknown number of seeds",
			carried_by(stalled_with(Fact::Unknown)),
		),
		(
			"paused part-way",
			carried_by(at(400, TransferState::Paused)),
		),
		("queued part-way", carried_by(at(1, TransferState::Queued))),
		(
			"checking data that looks complete",
			carried_by(at(1000, TransferState::Checking)),
		),
		(
			"the client reports an error",
			carried_by(transfer_in(TransferState::Error)),
		),
		(
			"files are missing",
			carried_by(at(1000, TransferState::MissingFiles)),
		),
		(
			"the row says downloading and the client has not been read",
			ItemObservation {
				transfer: Fact::Unknown,
				..row(QueueObservation {
					status: Fact::Known(QueueStatus::Downloading),
					..QueueObservation::default()
				})
			},
		),
	];

	for (label, observation) in cases {
		let derived = derive(&observation, T0, &Budgets::default());

		let Some(derived) = derived else {
			panic!("{label}: not an item")
		};
		assert_eq!(derived.state, ItemState::Downloading, "{label}");
		assert_eq!(derived.entered_at, None, "{label}");
		assert_eq!(derived.clock, Clock::None, "{label}");
	}
}

#[test]
fn stalled_is_a_transfer_with_nothing_to_receive_from() {
	let seedless = TransferObservation {
		connected_seeds: Fact::Known(0),
		..transfer_in(TransferState::Stalled)
	};
	let cases = [
		(
			"the spell began three hours ago",
			carried_by(TransferObservation {
				last_progress_at: Some(ago(hours(9))),
				starved_since: Some(ago(hours(3))),
				..seedless
			}),
			Some(ago(hours(3))),
		),
		(
			"it never made progress",
			carried_by(TransferObservation {
				starved_since: Some(ago(hours(5))),
				..seedless
			}),
			Some(ago(hours(5))),
		),
		(
			"progress was made after the spell is said to have begun",
			carried_by(TransferObservation {
				last_progress_at: Some(ago(hours(2))),
				starved_since: Some(ago(hours(5))),
				..seedless
			}),
			Some(ago(hours(2))),
		),
		(
			"the start of the spell was not seen",
			carried_by(TransferObservation {
				first_seen_at: Some(ago(hours(20))),
				last_progress_at: Some(ago(hours(13))),
				..seedless
			}),
			None,
		),
		(
			"part-way and seedless",
			carried_by(TransferObservation {
				progress: Fact::Known(Progress::from_permille(730)),
				..seedless
			}),
			None,
		),
	];

	for (label, observation, expected_entry) in cases {
		let derived = derive(&observation, T0, &Budgets::default());

		let Some(derived) = derived else {
			panic!("{label}: not an item")
		};
		assert_eq!(derived.state, ItemState::Stalled, "{label}");
		assert_eq!(derived.entered_at, expected_entry, "{label}");
		assert_eq!(derived.clock, Clock::Stalled, "{label}");
	}
}

#[test]
fn a_transfer_that_has_just_lost_its_last_seed_is_not_overdue_yet() {
	// Idle with seeds connected for thirteen hours, and the last seed left a minute ago.
	let just_starved = TransferObservation {
		connected_seeds: Fact::Known(0),
		first_seen_at: Some(ago(days(2))),
		last_progress_at: Some(ago(hours(13))),
		starved_since: Some(ago(minutes(1))),
		..transfer_in(TransferState::Stalled)
	};
	let start_not_seen = TransferObservation {
		starved_since: None,
		..just_starved
	};
	let budgets = Budgets::default();

	let dated = derive(&carried_by(just_starved), T0, &budgets);
	let dated = dated.and_then(|derived| budgets.assess(&derived, T0, T0));
	let undated = derive(&carried_by(start_not_seen), T0, &budgets);
	let undated = undated.and_then(|derived| budgets.assess(&derived, T0, T0));

	let rule = BudgetRule::Stalled;
	let from_the_spell = ago(minutes(1)).saturating_add(hours(12));
	let from_first_sight = T0.saturating_add(hours(12));
	assert_eq!(
		dated,
		Some(BudgetCheck {
			rule,
			deadline: from_the_spell,
			overdue: false
		})
	);
	assert_eq!(
		undated,
		Some(BudgetCheck {
			rule,
			deadline: from_first_sight,
			overdue: false
		})
	);
}

#[test]
fn progress_between_two_stalled_passes_starts_the_stalled_budget_again() {
	// Found stalled thirteen hours ago and stalled again now, with the start of neither spell
	// seen. In between, an hour ago, the transfer received data.
	let first_observed_at = ago(hours(13));
	let moved_since = TransferObservation {
		connected_seeds: Fact::Known(0),
		last_progress_at: Some(ago(hours(1))),
		starved_since: None,
		..transfer_in(TransferState::Stalled)
	};
	let idle_throughout = TransferObservation {
		last_progress_at: Some(ago(days(2))),
		..moved_since
	};
	let budgets = Budgets::default();

	let moved = derive(&carried_by(moved_since), T0, &budgets);
	let moved = moved.and_then(|derived| budgets.assess(&derived, first_observed_at, T0));
	let idle = derive(&carried_by(idle_throughout), T0, &budgets);
	let idle = idle.and_then(|derived| budgets.assess(&derived, first_observed_at, T0));

	let rule = BudgetRule::Stalled;
	let from_the_progress = ago(hours(1)).saturating_add(hours(12));
	let from_first_sight = first_observed_at.saturating_add(hours(12));
	assert_eq!(
		moved,
		Some(BudgetCheck {
			rule,
			deadline: from_the_progress,
			overdue: false
		})
	);
	assert_eq!(
		idle,
		Some(BudgetCheck {
			rule,
			deadline: from_first_sight,
			overdue: true
		})
	);
}

#[test]
fn the_metadata_budget_starts_when_a_transfer_is_first_seen_fetching() {
	let row_without_metadata = QueueObservation {
		has_metadata: Fact::Known(false),
		..QueueObservation::default()
	};
	// Three hours ago only the row was there. Now the client knows the transfer, which is
	// fetching its metadata, and nothing says since when.
	let first_pass_at = ago(hours(3));
	let queue_only = row(row_without_metadata);
	let fetching = ItemObservation {
		transfer: Fact::Known(Some(TransferObservation {
			first_seen_at: Some(T0),
			state_since: None,
			..transfer_in(TransferState::FetchingMetadata)
		})),
		..row(row_without_metadata)
	};
	let budgets = Budgets::default();

	let before = derive(&queue_only, first_pass_at, &budgets);
	let after = derive(&fetching, T0, &budgets);
	let check = after.and_then(|derived| budgets.assess(&derived, first_pass_at, T0));

	// The state is the same in both passes, so the caller's first observation of it is the
	// earlier one, from before any fetch was seen.
	let states = [before, after].map(|derived| derived.map(|derived| derived.state));
	assert_eq!(states, [Some(ItemState::NoMetadata); 2]);
	assert_eq!(before.map(|derived| derived.clock), Some(Clock::None));
	assert_eq!(
		check,
		Some(BudgetCheck {
			rule: BudgetRule::Metadata,
			deadline: T0.saturating_add(hours(2)),
			overdue: false
		})
	);
}

#[test]
fn a_download_runs_no_budget_until_the_file_is_known_to_be_absent() {
	let unread = |observation| ItemObservation {
		file: Fact::Unknown,
		..observation
	};
	let finished = TransferObservation {
		state_since: Some(ago(hours(2))),
		..transfer_in(TransferState::Completed)
	};
	let fetching = TransferObservation {
		state_since: Some(ago(hours(3))),
		..transfer_in(TransferState::FetchingMetadata)
	};
	let starved = TransferObservation {
		connected_seeds: Fact::Known(0),
		starved_since: Some(ago(hours(13))),
		..transfer_in(TransferState::Stalled)
	};
	let blocked = tracked(TrackedState::ImportBlocked, TrackedStatus::Warning);
	let cases = [
		(
			"a finished transfer",
			unread(carried_by(finished)),
			ItemState::Downloaded,
		),
		(
			"a blocked import",
			unread(row(blocked)),
			ItemState::ImportBlocked,
		),
		(
			"a transfer fetching metadata",
			unread(carried_by(fetching)),
			ItemState::NoMetadata,
		),
		(
			"a transfer with nothing to receive from",
			unread(carried_by(starved)),
			ItemState::Stalled,
		),
	];
	let budgets = Budgets::default();

	for (label, observation, expected_state) in cases {
		let derived = derive(&observation, T0, &budgets);
		let check = derived.and_then(|derived| budgets.assess(&derived, ago(days(1)), T0));

		assert_eq!(
			derived.map(|derived| derived.state),
			Some(expected_state),
			"{label}"
		);
		assert_eq!(
			derived.map(|derived| derived.clock),
			Some(Clock::None),
			"{label}"
		);
		assert_eq!(check, None, "{label}");
	}
}

#[test]
fn downloaded_is_a_finished_transfer_that_is_not_imported() {
	let completed = TransferObservation {
		state_since: Some(ago(minutes(10))),
		last_progress_at: Some(ago(minutes(11))),
		..transfer_in(TransferState::Completed)
	};
	let paused_when_full = TransferObservation {
		progress: Fact::Known(Progress::COMPLETE),
		state_since: Some(ago(minutes(2))),
		last_progress_at: Some(ago(minutes(7))),
		..transfer_in(TransferState::Paused)
	};
	let cases = [
		(
			"the client says completed",
			carried_by(completed),
			Some(ago(minutes(10))),
		),
		(
			"everything is there though it is paused",
			carried_by(paused_when_full),
			Some(ago(minutes(7))),
		),
		(
			"the row says completed and the client has not been read",
			ItemObservation {
				transfer: Fact::Unknown,
				..row(QueueObservation {
					status: Fact::Known(QueueStatus::Completed),
					..QueueObservation::default()
				})
			},
			None,
		),
		(
			"the import is pending",
			row(tracked(TrackedState::ImportPending, TrackedStatus::Ok)),
			None,
		),
		(
			"the import is running",
			row(tracked(TrackedState::Importing, TrackedStatus::Ok)),
			None,
		),
		(
			"the row says imported and the file is not on record yet",
			row(tracked(TrackedState::Imported, TrackedStatus::Ok)),
			None,
		),
	];

	for (label, observation, finished) in cases {
		let derived = derive(&observation, T0, &Budgets::default());

		let Some(derived) = derived else {
			panic!("{label}: not an item")
		};
		assert_eq!(derived.state, ItemState::Downloaded, "{label}");
		assert_eq!(derived.entered_at, finished, "{label}");
		assert_eq!(
			derived.clock,
			Clock::Import {
				finished_at: finished
			},
			"{label}"
		);
	}
}

#[test]
fn import_blocked_is_an_import_that_cannot_go_ahead() {
	let completed = TransferObservation {
		state_since: Some(ago(minutes(10))),
		..transfer_in(TransferState::Completed)
	};
	let blocked = tracked(TrackedState::ImportBlocked, TrackedStatus::Warning);
	let cases = [
		(
			"blocked, and the transfer finished ten minutes ago",
			ItemObservation {
				queue: Fact::Known(Some(blocked)),
				..carried_by(completed)
			},
			Some(ago(minutes(10))),
		),
		(
			"blocked, and the client has not been read",
			row(blocked),
			None,
		),
		(
			"pending with a warning",
			row(tracked(TrackedState::ImportPending, TrackedStatus::Warning)),
			None,
		),
		(
			"pending with an error",
			row(tracked(TrackedState::ImportPending, TrackedStatus::Error)),
			None,
		),
	];

	for (label, observation, finished) in cases {
		let derived = derive(&observation, T0, &Budgets::default());

		let Some(derived) = derived else {
			panic!("{label}: not an item")
		};
		assert_eq!(derived.state, ItemState::ImportBlocked, "{label}");
		assert_eq!(derived.entered_at, None, "{label}");
		assert_eq!(
			derived.clock,
			Clock::Import {
				finished_at: finished
			},
			"{label}"
		);
	}
}

#[test]
fn imported_is_a_file_the_media_server_does_not_list() {
	let pack_still_downloading = TransferObservation {
		progress: Fact::Known(Progress::from_permille(600)),
		..transfer_in(TransferState::Downloading)
	};
	let cases = [
		("looked up and not listed", with_file(), Clock::MediaServer),
		(
			"the media server has not been asked",
			ItemObservation {
				media_server: Fact::Unknown,
				..with_file()
			},
			Clock::None,
		),
		(
			"its file came out of an unfinished pack",
			ItemObservation {
				queue: queued(),
				transfer: Fact::Known(Some(pack_still_downloading)),
				..with_file()
			},
			Clock::MediaServer,
		),
		(
			"checked already and not listed yet",
			ItemObservation {
				file_check: Fact::Known(Check::passed(Some(ago(hours(1))))),
				subtitle_check: Fact::Known(Check::passed(Some(ago(hours(1))))),
				..with_file()
			},
			Clock::MediaServer,
		),
		(
			"a file ahead of the air date",
			ItemObservation {
				schedule: airing(T0.saturating_add(days(2))),
				..with_file()
			},
			Clock::MediaServer,
		),
	];

	for (label, observation, expected_clock) in cases {
		let derived = derive(&observation, T0, &Budgets::default());

		let Some(derived) = derived else {
			panic!("{label}: not an item")
		};
		assert_eq!(derived.state, ItemState::Imported, "{label}");
		assert_eq!(derived.entered_at, Some(ago(hours(3))), "{label}");
		assert_eq!(derived.clock, expected_clock, "{label}");
	}
}

#[test]
fn visible_is_listed_by_the_media_server_with_a_check_still_open() {
	let listed_file = ItemObservation {
		media_server: listed(hours(2)),
		..with_file()
	};
	let passed = Fact::Known(Check::passed(Some(ago(hours(1)))));
	let failed = Fact::Known(Check::failed(Some(ago(hours(1)))));
	let cases = [
		(
			"no check made yet",
			listed_file,
			Clock::Checks {
				file_check: false,
				subtitles: false,
			},
		),
		(
			"the file check passed, subtitles not looked at",
			ItemObservation {
				file_check: passed,
				..listed_file
			},
			Clock::Checks {
				file_check: false,
				subtitles: false,
			},
		),
		(
			"the file check failed",
			ItemObservation {
				file_check: failed,
				subtitle_check: passed,
				..listed_file
			},
			Clock::Checks {
				file_check: true,
				subtitles: false,
			},
		),
		(
			"no subtitles",
			ItemObservation {
				file_check: passed,
				subtitle_check: failed,
				..listed_file
			},
			Clock::Checks {
				file_check: false,
				subtitles: true,
			},
		),
	];

	for (label, observation, expected_clock) in cases {
		let derived = derive(&observation, T0, &Budgets::default());

		let Some(derived) = derived else {
			panic!("{label}: not an item")
		};
		assert_eq!(derived.state, ItemState::Visible, "{label}");
		assert_eq!(derived.entered_at, Some(ago(hours(2))), "{label}");
		assert_eq!(derived.clock, expected_clock, "{label}");
	}
}

#[test]
fn an_unchecked_library_does_not_generate_overdue_incidents() {
	let file = ItemObservation {
		media_server: listed(days(7)),
		..with_file()
	};
	let budgets = Budgets::default();
	let assessment = |item: &ItemObservation| {
		derive(item, T0, &budgets).and_then(|item| budgets.assess(&item, ago(days(7)), T0))
	};
	assert_eq!(assessment(&file), None);
	let failed = ItemObservation {
		subtitle_check: Fact::Known(Check::failed(Some(ago(days(2))))),
		..file
	};
	assert!(assessment(&failed).is_some_and(|check|
		check.overdue && check.rule == crate::state::BudgetRule::Subtitles));
}

#[test]
fn complete_is_visible_with_both_checks_passed() {
	let checked = |file_checked_at, subtitles_checked_at| ItemObservation {
		media_server: listed(hours(2)),
		file_check: Fact::Known(Check::passed(file_checked_at)),
		subtitle_check: Fact::Known(Check::passed(subtitles_checked_at)),
		..with_file()
	};
	let below_profile = FileObservation {
		quality: Fact::Known(FileQuality::BelowProfile),
		upgrade_wanted: Fact::Known(true),
		..FileObservation::default()
	};
	let cases = [
		(
			"the subtitles came last",
			checked(Some(ago(minutes(90))), Some(ago(minutes(30)))),
			Some(ago(minutes(30))),
		),
		(
			"checked before the media server listed it",
			checked(Some(ago(hours(3))), Some(ago(hours(3)))),
			Some(ago(hours(2))),
		),
		(
			"a check with no date",
			checked(Some(ago(hours(1))), None),
			None,
		),
		(
			"a stopgap file that is to be upgraded",
			ItemObservation {
				file: Fact::Known(Some(below_profile)),
				media_server: Fact::Known(Some(Listing::default())),
				..checked(None, None)
			},
			None,
		),
	];

	for (label, observation, expected_entry) in cases {
		let derived = derive(&observation, T0, &Budgets::default());

		let Some(derived) = derived else {
			panic!("{label}: not an item")
		};
		assert_eq!(derived.state, ItemState::Complete, "{label}");
		assert_eq!(derived.entered_at, expected_entry, "{label}");
		assert_eq!(derived.clock, Clock::None, "{label}");
	}
}

#[test]
fn an_unmonitored_observation_is_not_an_item() {
	let unmonitored = |observation| ItemObservation {
		monitored: Fact::Known(false),
		..observation
	};
	let in_unmonitored_series = |observation| ItemObservation {
		series_monitored: Fact::Known(false),
		..observation
	};
	let cases = [
		("aired and missing", unmonitored(episode())),
		("unaired", unmonitored(unaired())),
		("with a file", unmonitored(with_file())),
		(
			"downloading",
			unmonitored(carried_by(transfer_in(TransferState::Downloading))),
		),
		(
			"monitored, in a series that is not",
			in_unmonitored_series(episode()),
		),
		(
			"in an unmonitored series, its own flag not read",
			in_unmonitored_series(ItemObservation {
				monitored: Fact::Unknown,
				..episode()
			}),
		),
	];

	for (label, observation) in cases {
		let derived = derive(&observation, T0, &Budgets::default());

		assert_eq!(derived, None, "{label}");
	}
}

#[test]
fn a_movie_is_an_item_whatever_is_said_about_a_series() {
	let observation = ItemObservation {
		schedule: movie(MinimumAvailability::Announced, None),
		series_monitored: Fact::Known(false),
		..episode()
	};

	let derived = derive(&observation, T0, &Budgets::default());

	assert_eq!(
		derived.map(|derived| derived.state),
		Some(ItemState::Wanted)
	);
}

#[test]
fn an_item_whose_monitoring_is_not_known_is_still_derived() {
	let observation = ItemObservation {
		monitored: Fact::Unknown,
		..episode()
	};

	let derived = derive(&observation, T0, &Budgets::default());

	assert_eq!(
		derived.map(|derived| derived.state),
		Some(ItemState::Wanted)
	);
}

#[test]
fn flags_come_from_the_file_and_the_owner() {
	let file = |quality, upgrade_wanted| {
		Fact::Known(Some(FileObservation {
			first_seen_at: None,
			quality,
			upgrade_wanted,
		}))
	};
	let below = Fact::Known(FileQuality::BelowProfile);
	let meets = Fact::Known(FileQuality::MeetsProfile);
	let cases = [
		("no file", episode(), Flags::NONE),
		(
			"a file the profile accepts",
			ItemObservation {
				file: file(meets, Fact::Known(false)),
				..episode()
			},
			Flags::NONE,
		),
		(
			"a file below the profile",
			ItemObservation {
				file: file(below, Fact::Known(false)),
				..episode()
			},
			Flags::STOPGAP,
		),
		(
			"a file below the profile that is to be upgraded",
			ItemObservation {
				file: file(below, Fact::Known(true)),
				..episode()
			},
			Flags::STOPGAP.with(Flags::UPGRADE_WANTED),
		),
		(
			"a good file under the cutoff",
			ItemObservation {
				file: file(meets, Fact::Known(true)),
				..episode()
			},
			Flags::UPGRADE_WANTED,
		),
		(
			"a file nothing is known about",
			ItemObservation {
				file: file(Fact::Unknown, Fact::Unknown),
				..episode()
			},
			Flags::NONE,
		),
		(
			"held",
			ItemObservation {
				owner: OwnerFlags {
					held: true,
					excluded: false,
				},
				..episode()
			},
			Flags::HELD,
		),
		(
			"excluded, with a stopgap file",
			ItemObservation {
				file: file(below, Fact::Unknown),
				owner: OwnerFlags {
					held: false,
					excluded: true,
				},
				..episode()
			},
			Flags::STOPGAP.with(Flags::EXCLUDED),
		),
	];

	for (label, observation, expected) in cases {
		let derived = derive(&observation, T0, &Budgets::default());

		assert_eq!(
			derived.map(|derived| derived.flags),
			Some(expected),
			"{label}"
		);
	}
}

#[test]
fn the_owners_flags_do_not_change_the_state() {
	let cases = [
		episode(),
		unaired(),
		with_file(),
		carried_by(transfer_in(TransferState::Stalled)),
	];

	for plain in cases {
		let flagged = ItemObservation {
			owner: OwnerFlags {
				held: true,
				excluded: true,
			},
			..plain
		};

		let derived = derive(&flagged, T0, &Budgets::default());

		let expected = derive(&plain, T0, &Budgets::default()).map(|derived| derived.state);
		assert_eq!(derived.map(|derived| derived.state), expected);
	}
}

#[test]
fn the_due_time_is_the_date_or_the_first_sighting_whichever_comes_first() {
	let air_date = ago(days(1));
	let aired_yesterday = ItemObservation {
		schedule: airing(air_date),
		..episode()
	};
	let cases = [
		("the air date alone", aired_yesterday, Some(air_date)),
		(
			"a release seen before the air date",
			ItemObservation {
				first_release_seen_at: Some(ago(days(3))),
				..aired_yesterday
			},
			Some(ago(days(3))),
		),
		(
			"a release seen after the air date",
			ItemObservation {
				first_release_seen_at: Some(ago(hours(2))),
				..aired_yesterday
			},
			Some(air_date),
		),
		(
			"a release seen and no air date",
			ItemObservation {
				first_release_seen_at: Some(ago(hours(2))),
				..unaired()
			},
			Some(ago(hours(2))),
		),
		(
			"a file is a sighting",
			ItemObservation {
				file: file_seen(days(2)),
				..aired_yesterday
			},
			Some(ago(days(2))),
		),
		(
			"a queue row is a sighting",
			ItemObservation {
				queue: Fact::Known(Some(QueueObservation {
					first_seen_at: Some(ago(days(4))),
					..QueueObservation::default()
				})),
				..aired_yesterday
			},
			Some(ago(days(4))),
		),
		(
			"a transfer is a sighting",
			carried_by(TransferObservation {
				first_seen_at: Some(ago(days(40))),
				..TransferObservation::default()
			}),
			Some(ago(days(40))),
		),
		("nothing dated", unaired(), None),
	];

	for (label, observation, expected) in cases {
		let derived = derive(&observation, T0, &Budgets::default());

		assert_eq!(
			derived.map(|derived| derived.due_at),
			Some(expected),
			"{label}"
		);
	}
}

#[test]
fn release_night_lasts_as_long_as_the_policy_says() {
	let observation = ItemObservation {
		schedule: airing(ago(hours(60))),
		last_search: searched(SearchOutcome::OnlyRejected, hours(1)),
		..episode()
	};
	let longer = crate::state::BudgetPolicy {
		release_night_window: hours(72),
		..crate::state::BudgetPolicy::default()
	};
	let Ok(longer) = Budgets::new(longer) else {
		panic!("the policy is valid")
	};

	let by_default = derive(&observation, T0, &Budgets::default());
	let with_longer = derive(&observation, T0, &longer);

	assert_eq!(
		by_default.map(|derived| derived.state),
		Some(ItemState::RejectedByProfile)
	);
	assert_eq!(
		with_longer.map(|derived| derived.state),
		Some(ItemState::Wanted)
	);
}
