//! The order searches are made in.
//!
//! [`Planner::plan`] takes every item that may want a search and returns the queries to run,
//! most urgent first, with the items it left out and why. The plan is a queue, not a batch: the
//! caller runs its first search when the pacing allows, then plans again with what it learned.
//!
//! The order:
//!
//! 1. tiers strictly, highest first ([`Tier`]);
//! 2. within a tier, series and movies take turns, one query each per round. The one whose
//!    last search is oldest goes first, and one never searched is oldest of all, so a show
//!    with a long backlog cannot starve the others (`F-S5`);
//! 3. within a series, the earliest season first. In a series with no file at all, the one
//!    earliest missing episode of the whole series is searched on its own and before anything
//!    else in its tier, so the show can be started while the rest arrives. It leads only while
//!    it is itself eligible; no later episode takes its place.
//!
//! The episodes of a season that are wanted together become one season query; a single episode
//! becomes an episode query. A scope whose results the app still holds is not searched again:
//! the plan says to use the cached result. A scope whose result vanished before it could be
//! grabbed from is searched again at once, without waiting for its items' back-off.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::cache::{CacheStatus, ResultCache};
use super::priority::{Backoff, Need, Position, QueueHealth, Tier, Wanted, next_search, tier};
use super::query::SearchQuery;
use crate::state::{Budgets, ItemKey, Timestamp};

/// What to do with a planned query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
	/// Run the search. It spends budget.
	Search,
	/// Grab from the result the app still holds. It spends nothing.
	UseCached {
		/// The last moment the result can be grabbed from.
		expires_at: Timestamp,
	},
}

/// One query of the plan.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PlannedQuery {
	/// What to search for.
	pub query: SearchQuery,
	/// The tier of every item in it.
	pub tier: Tier,
	/// The items it is for, in the order the series is worked through.
	pub items: Vec<ItemKey>,
	/// Whether to search or to use a cached result.
	pub action: Action,
	/// It is the earliest missing episode of a series with no file at all. At most one query
	/// per series carries this.
	pub first_episode: bool,
}

/// Why an item is not in the plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SkipReason {
	/// It is not due yet.
	NotDue {
		/// When it becomes due.
		due_at: Timestamp,
	},
	/// A healthy download for it is queued already.
	InQueue,
	/// Its queued download is stuck (`F-D4`); the queue's repair decides what comes next.
	QueueBlocked,
	/// It was searched recently and waits for its next turn.
	Deferred {
		/// When it may be searched again.
		until: Timestamp,
		/// The wait that applies.
		backoff: Backoff,
	},
}

/// An item left out of the plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Skipped {
	/// The item.
	pub key: ItemKey,
	/// Why.
	pub reason: SkipReason,
}

/// The planned queries, most urgent first, and the items left out.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Plan {
	/// The queries in the order to run them.
	pub queries: Vec<PlannedQuery>,
	/// The items left out, in the order they were given.
	pub skipped: Vec<Skipped>,
}

impl Plan {
	/// The first query that needs a search, which is the one to ask the pacing about.
	#[must_use]
	pub fn next_search(&self) -> Option<&PlannedQuery> {
		self.queries
			.iter()
			.find(|planned| planned.action == Action::Search)
	}
}

/// Plans searches with the release-night window, the ladder and the back-off of a budget
/// policy.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Planner {
	budgets: Budgets,
}

/// What the queries of one series or movie are grouped under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Group {
	Series(u64),
	Movie(u64),
}

impl Group {
	const fn of(key: ItemKey) -> Self {
		match key {
			ItemKey::Episode { series, .. } => Self::Series(series),
			ItemKey::Movie { movie } => Self::Movie(movie),
		}
	}
}

/// What is known about a group across every item given, eligible or not.
#[derive(Debug, Clone, Copy, Default)]
struct GroupFacts {
	/// The most recent search of any of its items: how recently the group had a turn.
	last_turn: Option<Timestamp>,
	/// Whether any of its items says the series has a file.
	has_files: bool,
	/// The earliest missing episode given for the series, with where it sits.
	earliest_missing: Option<((bool, u32, u32), ItemKey)>,
}

impl GroupFacts {
	/// The episode that leads a series with no file, if the series has none.
	fn lead(self) -> Option<ItemKey> {
		if self.has_files {
			return None;
		}
		self.earliest_missing.map(|(_, key)| key)
	}
}

impl Planner {
	/// A planner for a checked budget policy.
	#[must_use]
	pub const fn new(budgets: Budgets) -> Self {
		Self { budgets }
	}

	/// The plan at `now` for `items`. An item given twice is planned once, as first given.
	#[must_use]
	pub fn plan(&self, items: &[Wanted], cache: &ResultCache, now: Timestamp) -> Plan {
		let mut plan = Plan::default();
		let mut seen = BTreeSet::new();
		let mut facts: BTreeMap<Group, GroupFacts> = BTreeMap::new();
		let mut eligible: BTreeMap<(Tier, Group), Vec<&Wanted>> = BTreeMap::new();
		for item in items {
			if !seen.insert(item.key) {
				continue;
			}
			let group = Group::of(item.key);
			let group_facts = facts.entry(group).or_default();
			let searched_at = item.last_search.map(|last| last.finished_at);
			group_facts.last_turn = group_facts.last_turn.max(searched_at);
			group_facts.has_files |= item.series_has_files || matches!(group, Group::Movie(_));
			if let (ItemKey::Episode { .. }, Some(position), Need::Missing | Need::Coverage) =
				(item.key, item.position, item.need)
			{
				let candidate = (position.order_key(), item.key);
				if group_facts
					.earliest_missing
					.is_none_or(|earliest| candidate < earliest)
				{
					group_facts.earliest_missing = Some(candidate);
				}
			}
			match self.eligibility(item, cache, now) {
				Ok(tier) => eligible.entry((tier, group)).or_default().push(item),
				Err(reason) => plan.skipped.push(Skipped {
					key: item.key,
					reason,
				}),
			}
		}

		for tier in Tier::ALL {
			let mut groups: Vec<(GroupOrder, Vec<PlannedQuery>)> = eligible
				.range((tier, Group::Series(0))..=(tier, Group::Movie(u64::MAX)))
				.map(|(&(_, group), members)| {
					let group_facts = facts.get(&group).copied().unwrap_or_default();
					let queries = group_queries(tier, members, group_facts.lead());
					let order = GroupOrder {
						first_episode: !queries.first().is_some_and(|query| query.first_episode),
						last_turn: group_facts.last_turn,
						earliest_due: Earliest(members.iter().filter_map(|item| item.due_at).min()),
						group,
					};
					(order, queries)
				})
				.collect();
			groups.sort_by_key(|(order, _)| *order);
			// Turns go round the groups; a group with nothing left leaves the round, so the work
			// is one step per query however uneven the groups are.
			let mut turns: VecDeque<std::vec::IntoIter<PlannedQuery>> = groups
				.into_iter()
				.map(|(_, queries)| queries.into_iter())
				.collect();
			while let Some(mut group) = turns.pop_front() {
				if let Some(query) = group.next() {
					plan.queries.push(query);
					turns.push_back(group);
				}
			}
		}

		for planned in &mut plan.queries {
			if let CacheStatus::Fresh { expires_at } = cache.status(planned.query, now) {
				planned.action = Action::UseCached { expires_at };
			}
		}
		plan
	}

	/// The tier an item is searched in now, or why it is not.
	fn eligibility(
		&self,
		item: &Wanted,
		cache: &ResultCache,
		now: Timestamp,
	) -> Result<Tier, SkipReason> {
		match item.queue {
			QueueHealth::Healthy => return Err(SkipReason::InQueue),
			QueueHealth::Blocked => return Err(SkipReason::QueueBlocked),
			QueueHealth::Absent => {}
		}
		let Some(tier) = tier(item, now, &self.budgets) else {
			return Err(SkipReason::NotDue {
				due_at: item.due_at.unwrap_or(now),
			});
		};
		if let Some(last) = &item.last_search {
			let (until, backoff) = next_search(last, tier, &self.budgets);
			// The result of the search being waited out vanished before it could be grabbed
			// from, so there is nothing to wait for.
			let vanished = vanished_at(item, cache).is_some_and(|at| at >= last.finished_at);
			if now < until && !vanished {
				return Err(SkipReason::Deferred { until, backoff });
			}
		}
		Ok(tier)
	}
}

/// When the result of a scope that holds `item` was last found gone, if it was.
fn vanished_at(item: &Wanted, cache: &ResultCache) -> Option<Timestamp> {
	let own = SearchQuery::for_item(item.key);
	let season = match (item.key, item.position) {
		(ItemKey::Episode { series, .. }, Some(position)) => Some(SearchQuery::Season {
			series_id: series,
			season_number: position.season,
		}),
		_ => None,
	};
	[Some(own), season]
		.into_iter()
		.flatten()
		.filter_map(|query| cache.vanished_at(query))
		.max()
}

/// The order groups take their turns in within a tier. The derived order compares the fields
/// top to bottom.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct GroupOrder {
	/// `false` for a series whose first episode leads, so it sorts first.
	first_episode: bool,
	/// The group's last turn; never, which is `None`, sorts first.
	last_turn: Option<Timestamp>,
	/// The earliest due time among its items.
	earliest_due: Earliest,
	group: Group,
}

/// A due time where unknown sorts after every known time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Earliest(Option<Timestamp>);

impl Ord for Earliest {
	fn cmp(&self, other: &Self) -> std::cmp::Ordering {
		match (self.0, other.0) {
			(Some(a), Some(b)) => a.cmp(&b),
			(Some(_), None) => std::cmp::Ordering::Less,
			(None, Some(_)) => std::cmp::Ordering::Greater,
			(None, None) => std::cmp::Ordering::Equal,
		}
	}
}

impl PartialOrd for Earliest {
	fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
		Some(self.cmp(other))
	}
}

/// The queries for one series or movie in one tier, in the order to run them.
fn group_queries(tier: Tier, members: &[&Wanted], lead: Option<ItemKey>) -> Vec<PlannedQuery> {
	let mut members: Vec<&Wanted> = members.to_vec();
	members.sort_by_key(|item| {
		(
			item.position.is_none(),
			item.position.map(Position::order_key),
			item.key,
		)
	});
	let mut queries = Vec::new();
	let mut rest = members.as_slice();
	// The lead is the earliest episode of the whole series, so when it is here it sorts first.
	if let Some((first, after)) = rest.split_first()
		&& Some(first.key) == lead
	{
		queries.push(planned(
			SearchQuery::for_item(first.key),
			tier,
			vec![first.key],
			true,
		));
		rest = after;
	}
	while let Some(first) = rest.first() {
		let season = match (first.key, first.position) {
			(ItemKey::Episode { series, .. }, Some(position)) => Some((series, position.season)),
			_ => None,
		};
		let together = season.map_or(1, |(_, number)| {
			rest.iter()
				.take_while(|item| item.position.map(|p| p.season) == Some(number))
				.count()
		});
		let (batch, after) = rest.split_at(together.min(rest.len()));
		let keys: Vec<ItemKey> = batch.iter().map(|item| item.key).collect();
		let query = match (season, batch) {
			(Some((series_id, season_number)), [_, _, ..]) => SearchQuery::Season {
				series_id,
				season_number,
			},
			_ => SearchQuery::for_item(first.key),
		};
		queries.push(planned(query, tier, keys, false));
		rest = after;
	}
	queries
}

fn planned(
	query: SearchQuery,
	tier: Tier,
	items: Vec<ItemKey>,
	first_episode: bool,
) -> PlannedQuery {
	PlannedQuery {
		query,
		tier,
		items,
		action: Action::Search,
		first_episode,
	}
}

#[cfg(test)]
mod tests;
