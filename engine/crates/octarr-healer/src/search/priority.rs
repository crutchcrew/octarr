//! Which wanted items come first, and when each may be searched again.
//!
//! Search budget goes to four tiers in strict order (`F-S5`): items that have just become due,
//! then the missing backlog, then stopgap upgrades, then cutoff upgrades. No upgrade search is
//! made while a missing item is eligible, so the missing never starve behind upgrades.
//!
//! An item that has been searched waits before the next search:
//!
//! - on release night, the first 48 hours after it became due, a search that saw only releases
//!   the profile turns down climbs the short ladder of
//!   [`BudgetPolicy::release_night_ladder`](crate::state::BudgetPolicy::release_night_ladder),
//!   by default waits of 1, 3, 6, 12, then 24 hours (`F-S15`);
//! - every other search, on release night or not, waits the backlog interval: after an empty
//!   result 7 days, a second in a row 14, a third 30, and after a grab the first of those steps
//!   ([`Budgets::backlog_interval`](crate::state::Budgets::backlog_interval)).
//!
//! These are the very deadlines [`derive`](crate::state::derive()) and
//! [`Budgets::assess`](crate::state::Budgets::assess) give the same observation, so the planner
//! never retries an item sooner, or later, than its budget says it is due.

use std::time::Duration;

use crate::state::{Budgets, ItemKey, SearchObservation, SearchOutcome, Timestamp};

/// The four priority tiers, highest first. The derived order is the priority order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Tier {
	/// Missing and due for less than the release-night window, 48 hours by default (`F-S15`).
	NewlyDue,
	/// Missing for longer (`F-S1`), including seasons the coverage policy has just monitored
	/// (`F-R7`).
	BacklogMissing,
	/// A file is in place and is below what the profile accepts.
	StopgapUpgrade,
	/// A file is in place and the profile's cutoff is not met (`F-S13`).
	CutoffUpgrade,
}

impl Tier {
	/// Every tier, highest priority first.
	pub const ALL: [Self; 4] = [
		Self::NewlyDue,
		Self::BacklogMissing,
		Self::StopgapUpgrade,
		Self::CutoffUpgrade,
	];

	/// The name the tier is stored and shown under.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::NewlyDue => "newly_due",
			Self::BacklogMissing => "backlog_missing",
			Self::StopgapUpgrade => "stopgap_upgrade",
			Self::CutoffUpgrade => "cutoff_upgrade",
		}
	}
}

/// What an item needs from a search.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Need {
	/// It has no file.
	Missing,
	/// It has no file and sits in a season the coverage policy has just monitored (`F-R7`). It
	/// is paced as backlog, sharing its budget, however recently it aired, so a newly covered
	/// show cannot flood the search budget in one night.
	Coverage,
	/// Its file is below what the profile accepts.
	Stopgap,
	/// Its file is accepted and below the profile's cutoff.
	Cutoff,
}

/// Where an episode sits in its series.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Position {
	/// The season number. Season 0 holds the specials.
	pub season: u32,
	/// The episode number within the season.
	pub episode: u32,
}

impl Position {
	/// The order a series is worked through in: regular seasons from the earliest, episodes
	/// from the earliest, and the specials of season 0 after every regular season.
	#[must_use]
	pub const fn order_key(self) -> (bool, u32, u32) {
		(self.season == 0, self.season, self.episode)
	}
}

/// How the item's download stands in the client's queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum QueueHealth {
	/// Nothing for the item is queued.
	#[default]
	Absent,
	/// A download for it is queued and doing fine: searching again would only duplicate it.
	Healthy,
	/// A download for it is queued and stuck (`F-D4`). It is reported, not searched past
	/// blindly: the queue's own repair decides whether a new search is right.
	Blocked,
}

/// One item the planner may search for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Wanted {
	/// The item.
	pub key: ItemKey,
	/// Where an episode sits in its series. `None` for a movie, or an episode whose numbers
	/// are not known; such an episode is searched on its own, after the rest of its series.
	pub position: Option<Position>,
	/// When the item became, or becomes, due. `None` when no time says.
	pub due_at: Option<Timestamp>,
	/// What it needs.
	pub need: Need,
	/// The last search for it that finished, `None` when it was never searched.
	pub last_search: Option<SearchObservation>,
	/// Its download, if one is queued.
	pub queue: QueueHealth,
	/// For an episode, whether any episode of its series has a file. In a series with none,
	/// the earliest episode leads the series' queries. Ignored for a movie.
	pub series_has_files: bool,
}

impl Wanted {
	/// An item that is missing, never searched and not queued, in a series that has files.
	#[must_use]
	pub const fn missing(
		key: ItemKey,
		position: Option<Position>,
		due_at: Option<Timestamp>,
	) -> Self {
		Self {
			key,
			position,
			due_at,
			need: Need::Missing,
			last_search: None,
			queue: QueueHealth::Absent,
			series_has_files: true,
		}
	}
}

/// Which wait holds an item back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Backoff {
	/// The release-night ladder (`F-S15`).
	ReleaseNight,
	/// The back-off after empty results: 7 days, then 14, then 30.
	EmptyResults,
	/// The backlog pace after any other search.
	Backlog,
}

/// Whether an item is due at all, and if so in which tier.
#[must_use]
pub fn tier(item: &Wanted, now: Timestamp, budgets: &Budgets) -> Option<Tier> {
	match item.need {
		Need::Stopgap => Some(Tier::StopgapUpgrade),
		Need::Cutoff => Some(Tier::CutoffUpgrade),
		Need::Coverage => Some(Tier::BacklogMissing),
		Need::Missing => match item.due_at {
			Some(due_at) if due_at > now => None,
			Some(due_at) if on_release_night(due_at, now, budgets) => Some(Tier::NewlyDue),
			_ => Some(Tier::BacklogMissing),
		},
	}
}

/// Whether `now` lies inside the release-night window that opens at `due_at`.
#[must_use]
pub fn on_release_night(due_at: Timestamp, now: Timestamp, budgets: &Budgets) -> bool {
	let window = budgets.policy().release_night_window;
	due_at <= now && now < due_at.saturating_add(window)
}

/// Whether the stopgap policy may act on an item that became due at `due_at`. Never on release
/// night: inside the window the item keeps to the ladder until an acceptable release shows up.
#[must_use]
pub fn stopgap_allowed(due_at: Option<Timestamp>, now: Timestamp, budgets: &Budgets) -> bool {
	!due_at.is_some_and(|due_at| due_at > now || on_release_night(due_at, now, budgets))
}

/// When an item in `tier` may be searched again after `last`, and which wait applies.
///
/// Only a search that saw nothing but releases the profile turns down climbs the ladder, and
/// only on release night, stepping on the run of such searches. Every other search waits the
/// backlog interval, stepping on the run of searches without a grab. The answer matches the
/// deadline the state machine's budget gives the same search.
#[must_use]
pub fn next_search(
	last: &SearchObservation,
	tier: Tier,
	budgets: &Budgets,
) -> (Timestamp, Backoff) {
	let (wait, backoff): (Duration, Backoff) = match (tier, last.outcome) {
		(Tier::NewlyDue, SearchOutcome::OnlyRejected) => (
			budgets.release_night_step(last.outcome_run),
			Backoff::ReleaseNight,
		),
		(_, SearchOutcome::NothingFound) => (
			budgets.backlog_interval(last.fruitless),
			Backoff::EmptyResults,
		),
		(_, SearchOutcome::OnlyRejected | SearchOutcome::Grabbed) => {
			(budgets.backlog_interval(last.fruitless), Backoff::Backlog)
		}
	};
	(last.finished_at.saturating_add(wait), backoff)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::state::{BudgetRule, Fact, ItemObservation, Schedule, derive};

	const T0: Timestamp = Timestamp::from_unix_seconds(1_800_000_000);
	const HOUR: Duration = Duration::from_hours(1);
	const DAY: Duration = Duration::from_hours(24);

	fn episode() -> ItemKey {
		ItemKey::Episode {
			series: 1,
			episode: 11,
		}
	}

	fn searched(outcome: SearchOutcome, run: u32) -> SearchObservation {
		SearchObservation {
			finished_at: T0,
			outcome,
			fruitless: if outcome == SearchOutcome::Grabbed {
				0
			} else {
				run
			},
			outcome_run: run,
			outcome_since: Some(T0),
		}
	}

	#[test]
	fn tiers_follow_need_and_due_time() {
		let budgets = Budgets::default();
		let now = T0.saturating_add(3 * DAY);
		let mut item = Wanted::missing(episode(), None, Some(now.saturating_sub(HOUR)));
		let cases = [
			(
				Need::Missing,
				Some(now.saturating_sub(HOUR)),
				Some(Tier::NewlyDue),
			),
			(
				Need::Missing,
				Some(now.saturating_sub(48 * HOUR)),
				Some(Tier::BacklogMissing),
			),
			(Need::Missing, None, Some(Tier::BacklogMissing)),
			(Need::Missing, Some(now.saturating_add(HOUR)), None),
			(
				Need::Coverage,
				Some(now.saturating_sub(HOUR)),
				Some(Tier::BacklogMissing),
			),
			(
				Need::Stopgap,
				Some(now.saturating_sub(HOUR)),
				Some(Tier::StopgapUpgrade),
			),
			(Need::Cutoff, None, Some(Tier::CutoffUpgrade)),
		];

		for (need, due_at, expected) in cases {
			item.need = need;
			item.due_at = due_at;
			assert_eq!(tier(&item, now, &budgets), expected, "{need:?} {due_at:?}");
		}
	}

	#[test]
	fn tiers_sort_in_priority_order() {
		let mut tiers = [
			Tier::CutoffUpgrade,
			Tier::NewlyDue,
			Tier::StopgapUpgrade,
			Tier::BacklogMissing,
		];

		tiers.sort();

		assert_eq!(tiers, Tier::ALL);
		assert_eq!(Tier::NewlyDue.as_str(), "newly_due");
	}

	#[test]
	fn release_night_climbs_one_three_six_twelve_and_twenty_four_hours() {
		let budgets = Budgets::default();
		let expected = [1, 3, 6, 12, 24, 24, 24];

		for (run, hours) in (1_u32..).zip(expected) {
			let last = searched(SearchOutcome::OnlyRejected, run);
			let (at, backoff) = next_search(&last, Tier::NewlyDue, &budgets);
			assert_eq!(at, T0.saturating_add(hours * HOUR), "run {run}");
			assert_eq!(backoff, Backoff::ReleaseNight);
		}
	}

	#[test]
	fn empty_results_back_off_seven_fourteen_and_thirty_days() {
		let budgets = Budgets::default();
		let expected = [7, 14, 30, 30];

		for (run, days) in (1_u32..).zip(expected) {
			let last = searched(SearchOutcome::NothingFound, run);
			let (at, backoff) = next_search(&last, Tier::BacklogMissing, &budgets);
			assert_eq!(at, T0.saturating_add(days * DAY), "run {run}");
			assert_eq!(backoff, Backoff::EmptyResults);
		}
	}

	#[test]
	fn release_night_without_a_rejection_keeps_the_backlog_pace() {
		let budgets = Budgets::default();
		let empty = searched(SearchOutcome::NothingFound, 1);
		let grabbed = searched(SearchOutcome::Grabbed, 1);

		let after_empty = next_search(&empty, Tier::NewlyDue, &budgets);
		let after_grab = next_search(&grabbed, Tier::NewlyDue, &budgets);

		assert_eq!(
			after_empty,
			(T0.saturating_add(7 * DAY), Backoff::EmptyResults)
		);
		assert_eq!(after_grab, (T0.saturating_add(7 * DAY), Backoff::Backlog));
	}

	/// The planner's next search for an item is the deadline the state machine's budget gives
	/// the same observation, for every outcome, on release night and after it.
	#[test]
	fn the_next_search_is_the_state_budget_deadline() {
		let budgets = Budgets::default();
		let aired = T0;
		let outcomes = [
			SearchOutcome::NothingFound,
			SearchOutcome::OnlyRejected,
			SearchOutcome::Grabbed,
		];
		// Ten hours after airing is release night; ten days after it is the backlog.
		let moments = [10 * HOUR, 10 * DAY];

		for since_air in moments {
			let now = aired.saturating_add(since_air);
			for outcome in outcomes {
				for run in 1..=4 {
					let last = SearchObservation {
						finished_at: now.saturating_sub(HOUR),
						fruitless: if outcome == SearchOutcome::Grabbed {
							0
						} else {
							run
						},
						outcome_run: run,
						outcome_since: Some(now.saturating_sub(HOUR)),
						outcome,
					};
					let mut observed = ItemObservation::new(
						episode(),
						Schedule::Episode {
							air_date: Some(aired),
							runtime: Fact::Known(Duration::from_mins(30)),
						},
					);
					observed.monitored = Fact::Known(true);
					observed.series_monitored = Fact::Known(true);
					observed.file = Fact::Known(None);
					observed.queue = Fact::Known(None);
					observed.transfer = Fact::Known(None);
					observed.running_search = Fact::Known(None);
					observed.last_search = Fact::Known(Some(last));
					let item = Wanted::missing(episode(), None, Some(aired));
					let label = format!("{outcome:?} run {run} at {since_air:?}");

					let derived = derive(&observed, now, &budgets);
					let check = derived.and_then(|derived| budgets.assess(&derived, now, now));
					let planned =
						tier(&item, now, &budgets).map(|tier| next_search(&last, tier, &budgets).0);

					match check.map(|check| (check.rule, check.deadline)) {
						Some((BudgetRule::FirstSearch | BudgetRule::RejectedByProfile, _))
						| None => {
							// A lasting rejection hands over to the stopgap policy; there is
							// no search deadline to match, and the backlog pace applies.
							assert_eq!(outcome, SearchOutcome::OnlyRejected, "{label}");
							assert_eq!(
								planned,
								Some(
									last.finished_at
										.saturating_add(budgets.backlog_interval(run))
								),
								"{label}"
							);
						}
						Some((_, deadline)) => assert_eq!(planned, Some(deadline), "{label}"),
					}
				}
			}
		}
	}

	#[test]
	fn a_search_with_a_grab_waits_the_backlog_pace() {
		let budgets = Budgets::default();
		let last = searched(SearchOutcome::Grabbed, 1);

		let next = next_search(&last, Tier::CutoffUpgrade, &budgets);

		assert_eq!(next, (T0.saturating_add(7 * DAY), Backoff::Backlog));
	}

	#[test]
	fn no_stopgap_on_release_night() {
		let budgets = Budgets::default();
		let due = T0;

		assert!(!stopgap_allowed(
			Some(due),
			T0.saturating_add(47 * HOUR),
			&budgets
		));
		assert!(!stopgap_allowed(
			Some(due),
			T0.saturating_sub(HOUR),
			&budgets
		));
		assert!(stopgap_allowed(
			Some(due),
			T0.saturating_add(48 * HOUR),
			&budgets
		));
		assert!(stopgap_allowed(None, T0, &budgets));
	}

	#[test]
	fn specials_come_after_every_regular_season() {
		let special = Position {
			season: 0,
			episode: 1,
		};
		let late = Position {
			season: 9,
			episode: 30,
		};
		let early = Position {
			season: 1,
			episode: 2,
		};

		assert!(early.order_key() < late.order_key());
		assert!(late.order_key() < special.order_key());
	}
}
