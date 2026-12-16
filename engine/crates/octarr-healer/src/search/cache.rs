//! Which interactive-search results the app still holds.
//!
//! An app keeps the results of an interactive search for a while, and a grab names a release
//! from them. Searching the same scope again inside that window spends indexer budget for
//! nothing, so the planner reuses a fresh result instead. When a grab finds the result gone
//! anyway (the app answers that it no longer knows the release), the scope is marked
//! [`CacheStatus::Vanished`], and the planner searches it again at once rather than waiting out
//! the items' back-off: the search they would have waited for never got to be grabbed from.
//!
//! The cache bounds itself. Once it holds more than its capacity it drops what is no longer
//! fresh, then the oldest entries, so a caller never has to prune it to keep memory in check.

use std::collections::BTreeMap;
use std::time::Duration;

use super::query::SearchQuery;
use crate::state::Timestamp;

/// How long the apps keep the results of an interactive search: 30 minutes.
pub const RESULT_CACHE_TTL: Duration = Duration::from_mins(30);

/// How many scopes a cache keeps by default. Searches are paced at a few dozen an hour, so this
/// is days of them.
pub const RESULT_CACHE_CAPACITY: usize = 4096;

/// Whether a scope has results the app still holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CacheStatus {
	/// The scope has not been searched, or its entry was dropped.
	Missing,
	/// Searched, and the result is gone by now.
	Expired {
		/// When the result went.
		expired_at: Timestamp,
	},
	/// Searched recently enough that the app still holds the result.
	Fresh {
		/// The last moment the result can be grabbed from.
		expires_at: Timestamp,
	},
	/// A grab from the result found it gone before it was expected to go. The scope is due for
	/// a new search now, whatever back-off its items are on.
	Vanished {
		/// When the grab found it gone.
		at: Timestamp,
	},
}

impl CacheStatus {
	/// Whether the scope can be grabbed from without searching again.
	#[must_use]
	pub const fn is_fresh(self) -> bool {
		matches!(self, Self::Fresh { .. })
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Entry {
	Searched(Timestamp),
	Vanished(Timestamp),
}

impl Entry {
	const fn at(self) -> Timestamp {
		match self {
			Self::Searched(at) | Self::Vanished(at) => at,
		}
	}
}

/// When each scope was last searched, as far as the app's result cache is concerned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultCache {
	ttl: Duration,
	capacity: usize,
	entries: BTreeMap<SearchQuery, Entry>,
}

impl Default for ResultCache {
	fn default() -> Self {
		Self::new(RESULT_CACHE_TTL)
	}
}

impl ResultCache {
	/// An empty cache whose entries last `ttl`, holding up to [`RESULT_CACHE_CAPACITY`].
	#[must_use]
	pub const fn new(ttl: Duration) -> Self {
		Self::with_capacity(ttl, RESULT_CACHE_CAPACITY)
	}

	/// An empty cache whose entries last `ttl`, holding up to `capacity` scopes. A capacity of
	/// zero is taken as one.
	#[must_use]
	pub const fn with_capacity(ttl: Duration, capacity: usize) -> Self {
		Self {
			ttl,
			capacity: if capacity == 0 { 1 } else { capacity },
			entries: BTreeMap::new(),
		}
	}

	/// How many scopes the cache holds now.
	#[must_use]
	pub fn len(&self) -> usize {
		self.entries.len()
	}

	/// Whether the cache holds nothing.
	#[must_use]
	pub fn is_empty(&self) -> bool {
		self.entries.is_empty()
	}

	/// Notes that `query` was searched at `at`. A later search replaces an earlier one, and
	/// clears a vanished mark; an earlier one arriving late changes nothing. A vanished mark
	/// wins a tie: times are whole seconds, so a search noted in the same second the result was
	/// found gone is most likely the very search whose result vanished, reported late.
	pub fn record(&mut self, query: SearchQuery, at: Timestamp) {
		match self.entries.get(&query) {
			Some(Entry::Searched(earlier)) if *earlier > at => return,
			Some(Entry::Vanished(gone)) if *gone >= at => return,
			_ => {}
		}
		self.entries.insert(query, Entry::Searched(at));
		self.bound(at);
	}

	/// Notes that a grab from the result of `query` found it gone at `at`. The planner then
	/// searches the scope again without waiting for its items' back-off.
	pub fn vanished(&mut self, query: SearchQuery, at: Timestamp) {
		match self.entries.get(&query) {
			Some(entry) if entry.at() > at => return,
			_ => {}
		}
		self.entries.insert(query, Entry::Vanished(at));
		self.bound(at);
	}

	/// Drops every searched entry that is no longer fresh at `now`. A vanished mark stays until
	/// the scope is searched again or the capacity pushes it out.
	pub fn prune(&mut self, now: Timestamp) {
		let ttl = self.ttl;
		self.entries.retain(|_, entry| match *entry {
			Entry::Searched(at) => now < at.saturating_add(ttl),
			Entry::Vanished(_) => true,
		});
	}

	/// Keeps the cache within its capacity: stale results go first, then the oldest entries.
	fn bound(&mut self, now: Timestamp) {
		if self.entries.len() <= self.capacity {
			return;
		}
		self.prune(now);
		let excess = self.entries.len().saturating_sub(self.capacity);
		if excess == 0 {
			return;
		}
		let mut by_age: Vec<(Timestamp, SearchQuery)> = self
			.entries
			.iter()
			.map(|(query, entry)| (entry.at(), *query))
			.collect();
		by_age.sort_unstable();
		for (_, query) in by_age.into_iter().take(excess) {
			self.entries.remove(&query);
		}
	}

	/// When a grab found the result of `query` gone, if it did and the scope has not been
	/// searched since.
	#[must_use]
	pub fn vanished_at(&self, query: SearchQuery) -> Option<Timestamp> {
		match self.entries.get(&query) {
			Some(Entry::Vanished(at)) => Some(*at),
			_ => None,
		}
	}

	/// How `query` stands at `now`. A result is fresh up to, not including, the moment the
	/// time to live has passed.
	#[must_use]
	pub fn status(&self, query: SearchQuery, now: Timestamp) -> CacheStatus {
		match self.entries.get(&query) {
			None => CacheStatus::Missing,
			Some(Entry::Vanished(at)) => CacheStatus::Vanished { at: *at },
			Some(Entry::Searched(at)) => {
				let end = at.saturating_add(self.ttl);
				if now < end {
					CacheStatus::Fresh {
						expires_at: end.saturating_sub(Duration::from_secs(1)),
					}
				} else {
					CacheStatus::Expired { expired_at: end }
				}
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	const T0: Timestamp = Timestamp::from_unix_seconds(1_800_000_000);
	const SEASON: SearchQuery = SearchQuery::Season {
		series_id: 7,
		season_number: 1,
	};

	fn at(seconds: u64) -> Timestamp {
		T0.saturating_add(Duration::from_secs(seconds))
	}

	#[test]
	fn a_result_is_fresh_for_thirty_minutes() {
		let mut cache = ResultCache::default();
		cache.record(SEASON, T0);

		let inside = cache.status(SEASON, at(29 * 60 + 59));
		let edge = cache.status(SEASON, at(30 * 60));

		assert_eq!(
			inside,
			CacheStatus::Fresh {
				expires_at: at(1799)
			}
		);
		assert_eq!(
			edge,
			CacheStatus::Expired {
				expired_at: at(1800)
			}
		);
		assert!(!edge.is_fresh());
	}

	#[test]
	fn an_unsearched_scope_is_missing() {
		let cache = ResultCache::default();

		assert_eq!(cache.status(SEASON, T0), CacheStatus::Missing);
	}

	#[test]
	fn a_grab_that_finds_the_result_gone_marks_it_vanished_until_searched_again() {
		let mut cache = ResultCache::default();
		cache.record(SEASON, T0);

		cache.vanished(SEASON, at(60));
		let marked = cache.status(SEASON, at(120));
		cache.prune(at(86_400));
		let kept = cache.status(SEASON, at(86_400));
		cache.record(SEASON, at(90_000));

		assert_eq!(marked, CacheStatus::Vanished { at: at(60) });
		assert_eq!(kept, marked);
		assert!(cache.status(SEASON, at(90_001)).is_fresh());
	}

	#[test]
	fn a_late_record_of_the_vanished_search_in_the_same_second_keeps_the_mark() {
		let mut cache = ResultCache::default();
		cache.vanished(SEASON, at(60));

		cache.record(SEASON, at(60));
		let tied = cache.status(SEASON, at(61));
		cache.record(SEASON, at(61));

		assert_eq!(tied, CacheStatus::Vanished { at: at(60) });
		assert!(cache.status(SEASON, at(62)).is_fresh());
	}

	#[test]
	fn the_cache_keeps_itself_within_its_capacity() {
		let mut cache = ResultCache::with_capacity(RESULT_CACHE_TTL, 3);

		for movie_id in 0..100 {
			cache.record(SearchQuery::Movie { movie_id }, at(movie_id));
		}

		assert_eq!(cache.len(), 3);
		assert!(
			cache
				.status(SearchQuery::Movie { movie_id: 99 }, at(100))
				.is_fresh()
		);
		assert_eq!(
			cache.status(SearchQuery::Movie { movie_id: 96 }, at(100)),
			CacheStatus::Missing
		);
	}

	#[test]
	fn stale_results_go_before_fresh_ones_when_the_cache_is_full() {
		let mut cache = ResultCache::with_capacity(RESULT_CACHE_TTL, 2);
		let stale = SearchQuery::Movie { movie_id: 1 };
		let fresh = SearchQuery::Movie { movie_id: 2 };
		let newest = SearchQuery::Movie { movie_id: 3 };
		cache.record(stale, T0);
		cache.record(fresh, at(3000));

		cache.record(newest, at(3600));

		assert_eq!(cache.status(stale, at(3600)), CacheStatus::Missing);
		assert!(cache.status(fresh, at(3600)).is_fresh());
		assert!(cache.status(newest, at(3600)).is_fresh());
	}

	#[test]
	fn a_late_record_does_not_move_the_entry_back() {
		let mut cache = ResultCache::default();
		cache.record(SEASON, at(600));

		cache.record(SEASON, T0);

		assert_eq!(
			cache.status(SEASON, at(1900)),
			CacheStatus::Fresh {
				expires_at: at(2399)
			}
		);
	}

	#[test]
	fn pruning_keeps_only_fresh_entries() {
		let mut cache = ResultCache::default();
		let movie = SearchQuery::Movie { movie_id: 3 };
		cache.record(SEASON, T0);
		cache.record(movie, at(1200));

		cache.prune(at(1800));

		assert_eq!(cache.status(SEASON, at(1800)), CacheStatus::Missing);
		assert!(cache.status(movie, at(1800)).is_fresh());
	}
}
