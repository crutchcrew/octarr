//! The state of every tracked item, as pure logic.
//!
//! Healer follows each monitored episode and movie from wanted to playable. This module is the
//! part of that with no side effects: it takes what has been observed about an item and the
//! current time, and says where the item stands and how long it may stay there. It reads no
//! clock, no database and no network, so the same input always gives the same answer.
//!
//! - [`ItemObservation`] is the input: what is known about one item, with "not known yet" kept
//!   apart from "known to be false" by [`Fact`].
//! - [`derive()`] gives the item's [`ItemState`], its [`Flags`], its due time and the budget
//!   [`Clock`] that runs for it.
//! - [`Budgets`] holds the time budgets and turns a clock into a deadline: [`Budgets::assess`].
//! - [`transitions`] compares two passes and yields the [`Event`]s to store.
//! - [`missing_set`] gives the items Sonarr or Radarr would list as wanted and missing.
//!
//! A pass derives every item of the library, tens of thousands of them, so the work per item is
//! a handful of comparisons with no allocation.
//!
//! ```
//! use std::time::Duration;
//!
//! use octarr_healer::state::{
//!     BudgetRule, Budgets, Event, Fact, ItemKey, ItemObservation, ItemState, Schedule, Standing,
//!     Timestamp, derive, missing_set, transitions,
//! };
//!
//! # fn example() -> Option<()> {
//! let budgets = Budgets::default();
//! let aired = Timestamp::from_unix_seconds(1_750_000_000);
//!
//! // An episode that aired an hour ago, with no file, nothing queued and no search on record.
//! let mut episode = ItemObservation::new(
//!     ItemKey::Episode { series: 1, episode: 101 },
//!     Schedule::Episode {
//!         air_date: Some(aired),
//!         runtime: Fact::Known(Duration::from_mins(45)),
//!     },
//! );
//! episode.monitored = Fact::Known(true);
//! episode.series_monitored = Fact::Known(true);
//! episode.file = Fact::Known(None);
//! episode.queue = Fact::Known(None);
//! episode.transfer = Fact::Known(None);
//! episode.running_search = Fact::Known(None);
//! episode.last_search = Fact::Known(None);
//!
//! // `derive` gives `None` only for an episode or a series that is not monitored.
//! let first_pass = aired.saturating_add(Duration::from_hours(1));
//! let derived = derive(&episode, first_pass, &budgets)?;
//! assert_eq!(derived.state, ItemState::Wanted);
//! assert_eq!(derived.due_at, Some(aired));
//!
//! // The caller remembers when it first observed the item in this state, for the budgets with
//! // nothing better to count from. This one counts from the due time. `assess` gives `None`
//! // when no budget runs.
//! let first_observed = first_pass;
//! let check = budgets.assess(&derived, first_observed, first_pass)?;
//! assert_eq!(check.rule, BudgetRule::FirstSearch);
//! assert!(!check.overdue);
//! let before = Standing::new(&derived, Some(&check));
//!
//! // Eight hours after it aired nothing has searched for it: the six-hour budget has run out.
//! let later = first_pass.saturating_add(Duration::from_hours(7));
//! let derived = derive(&episode, later, &budgets)?;
//! let check = budgets.assess(&derived, first_observed, later)?;
//! let after = Standing::new(&derived, Some(&check));
//! let events: Vec<Event> = transitions(Some(before), after).collect();
//! assert_eq!(events, [Event::BecameOverdue { rule: BudgetRule::FirstSearch }]);
//! assert_eq!(check.rule.cause().id(), "F-S1");
//!
//! assert!(missing_set([&episode], later).contains(&episode.key));
//! # Some(())
//! # }
//! # assert!(example().is_some());
//! ```

mod budget;
mod derive;
mod item;
mod missing;
mod observation;
mod time;
mod transition;

#[cfg(test)]
mod testing;
#[cfg(test)]
mod tests;

pub use budget::{
	BudgetCause, BudgetCheck, BudgetError, BudgetPolicy, BudgetRule, Budgets, LONGEST_BUDGET,
	SHORTEST_BUDGET, Then,
};
pub use derive::derive;
pub use item::{Clock, Derived, Flags, ItemState};
pub use missing::{is_missing, missing_set};
pub use observation::{
	CINEMA_TO_HOME, Check, CheckResult, Fact, FileObservation, FileQuality, ItemKey, ItemKind,
	ItemObservation, Listing, MinimumAvailability, OwnerFlags, Progress, QueueObservation,
	QueueStatus, RunningSearch, Schedule, Scheduled, SearchObservation, SearchOutcome,
	TrackedState, TrackedStatus, TransferObservation, TransferState,
};
pub use time::Timestamp;
pub use transition::{Event, Events, Standing, transitions};
