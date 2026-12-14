//! What to search for, in which order, how often, and what to grab from the result, as pure
//! logic.
//!
//! Like [`state`](crate::state), nothing here reads a clock, a database or the network. The
//! caller passes the current time, the search history, the indexers' availability and a seed
//! for the jitter, and gets the same answer for the same input.
//!
//! - [`Planner::plan`] orders the wanted items into [`SearchQuery`]s by [`Tier`], turn-taking
//!   across series and earliest season first, and skips what is queued or backing off.
//! - [`Pacing::check`] says whether a search may start now, or which [`Pause`] holds it, from
//!   a [`SearchLedger`] of the searches made.
//! - [`ResultCache`] remembers which results the app still holds, so a scope is not searched
//!   twice in its 30 minutes.
//! - [`select_season`] and [`select_item`] pick what to grab from a result, by the profile's
//!   order, a pack against singles.
//!
//! ```
//! use octarr_healer::search::{
//!     Action, IndexerId, IndexerStatus, Pacing, Planner, Position, ResultCache, SearchLedger,
//!     SearchQuery, SearchRecord, Situation, Tier, Wanted,
//! };
//! use octarr_healer::state::{ItemKey, Timestamp};
//!
//! let now = Timestamp::from_unix_seconds(1_800_000_000);
//! let aired = Timestamp::from_unix_seconds(1_700_000_000);
//! let episode = |episode, number| {
//!     Wanted::missing(
//!         ItemKey::Episode { series: 5, episode },
//!         Some(Position { season: 1, episode: number }),
//!         Some(aired),
//!     )
//! };
//!
//! // Two missing episodes of one season become one season search, never a series-wide one.
//! let items = [episode(51, 1), episode(52, 2)];
//! let plan = Planner::default().plan(&items, &ResultCache::default(), now);
//! let next = plan.next_search().cloned();
//! assert_eq!(
//!     next.as_ref().map(|planned| (planned.query, planned.tier, planned.action)),
//!     Some((
//!         SearchQuery::Season { series_id: 5, season_number: 1 },
//!         Tier::BacklogMissing,
//!         Action::Search,
//!     )),
//! );
//!
//! // Nothing has been searched yet, so the search may start, charged to the one indexer.
//! let pacing = Pacing::default();
//! let mut ledger = SearchLedger::new();
//! let indexers = [IndexerStatus::available(IndexerId(1))];
//! let check = |ledger: &SearchLedger| {
//!     pacing.check(&Situation {
//!         now,
//!         history: ledger,
//!         indexers: &indexers,
//!         active_downloads: 0,
//!         in_flight: false,
//!         seed: 7,
//!     })
//! };
//! let clearance = check(&ledger);
//! assert_eq!(clearance.clone().map(|clearance| clearance.charge), Ok(vec![IndexerId(1)]));
//!
//! // Once it has started, the next has to wait out the jittered gap.
//! if let Ok(clearance) = clearance {
//!     ledger.record(&pacing, &SearchRecord { started_at: now, indexers: clearance.charge });
//! }
//! let pause = check(&ledger);
//! assert_eq!(pause.err().map(|pause| pause.as_str()), Some("spacing"));
//! ```

mod cache;
mod pacing;
mod plan;
mod priority;
mod query;
mod select;

#[cfg(test)]
mod proptests;

pub use cache::{CacheStatus, RESULT_CACHE_CAPACITY, RESULT_CACHE_TTL, ResultCache};
pub use pacing::{
	Bucket, Clearance, IndexerId, IndexerStatus, Pacing, PacingError, PacingPolicy, Pause, Resume,
	SearchLedger, SearchRecord, Situation, jitter, next_eligible,
};
pub use plan::{Action, Plan, PlannedQuery, Planner, SkipReason, Skipped};
pub use priority::{
	Backoff, Need, Position, QueueHealth, Tier, Wanted, next_search, on_release_night,
	stopgap_allowed, tier,
};
pub use query::SearchQuery;
pub use select::{
	Evidence, Fallback, Grab, GrabKind, Rank, Release, SeasonScope, Selection, SelectionPolicy,
	Unresolved, preference, select_item, select_season,
};
