//! Profile dead ends, and the advice grouped from them.
//!
//! [`standing`] returns [`Standing::DeadEnd`] when at least one offer has enough seeders and
//! every such offer is rejected by quality-profile rules only. [`advise`] buckets dead ends by
//! their cheapest [`DeadEnd::unblock`] set and returns one [`Advice`] per bucket; it changes no
//! profile itself.

use std::collections::{BTreeMap, BTreeSet};

use super::model::{MIN_SEEDERS, Offer, Rejection, Rule};

/// What a search for one item found, as the dead-end check sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Standing {
	/// No release with enough seeders, by a known count: a search matter, not a profile one.
	NoRelease,
	/// At least one seeded offer has no rejection.
	Viable,
	/// Every release is turned down, and some for a reason outside the profile's own rules: a
	/// pack the app cannot place, a queue item in the way. The pack playbooks and the queue look
	/// at it before the profile is blamed.
	Blocked {
		/// The reasons outside the profile, every one seen.
		reasons: BTreeSet<Rejection>,
	},
	/// Every release is turned down by the profile's own rules alone.
	DeadEnd(DeadEnd),
}

/// A profile dead end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeadEnd {
	/// How many releases were turned down.
	pub releases: usize,
	/// Every rule that turned one down, with how many releases it turned down.
	pub rules: BTreeMap<Rule, usize>,
	/// The minimal sets of rules that, relaxed together, would admit a release: every rule that
	/// release breaks, and no set that holds another. Fewest rules first.
	pub unblock: Vec<BTreeSet<Rule>>,
}

/// Sorts what a search found for one item. Only releases that reach `min_seeders`, and never
/// fewer than [`MIN_SEEDERS`], by a known count, or have no seeders by their protocol, are
/// looked at.
#[must_use]
pub fn standing(offers: &[Offer], min_seeders: u32) -> Standing {
	let sources: Vec<&Offer> = offers
		.iter()
		.filter(|offer| offer.seeders.reach(min_seeders.max(MIN_SEEDERS)))
		.collect();
	if sources.is_empty() {
		return Standing::NoRelease;
	}
	if sources.iter().any(|offer| offer.approved()) {
		return Standing::Viable;
	}
	let outside: BTreeSet<Rejection> = sources
		.iter()
		.filter(|offer| offer.override_rules().is_none())
		.flat_map(|offer| offer.rejections.iter().copied())
		.filter(|rejection| !rejection.is_profile_rule())
		.collect();
	if !outside.is_empty() {
		return Standing::Blocked { reasons: outside };
	}
	let mut rules = BTreeMap::new();
	let mut sets: Vec<BTreeSet<Rule>> = Vec::new();
	for broken in sources.iter().filter_map(|offer| offer.override_rules()) {
		for rule in &broken {
			*rules.entry(*rule).or_insert(0) += 1;
		}
		if !sets.contains(&broken) {
			sets.push(broken);
		}
	}
	let mut unblock: Vec<BTreeSet<Rule>> = sets
		.iter()
		.filter(|set| {
			!sets
				.iter()
				.any(|other| other != *set && other.is_subset(set))
		})
		.cloned()
		.collect();
	unblock.sort_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
	Standing::DeadEnd(DeadEnd {
		releases: sources.len(),
		rules,
		unblock,
	})
}

/// One piece of profile advice: a set of rules and the items it blocks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Advice<K> {
	/// The rules that, relaxed together, would admit a release of every item listed.
	pub rules: BTreeSet<Rule>,
	/// The items, in order.
	pub items: Vec<K>,
	/// [`Rule::advice`] for each rule, in rule order.
	pub changes: Vec<&'static str>,
}

/// Groups dead ends by the rules that block them.
///
/// Each item goes under the cheapest set of rules that would admit one of its releases: the
/// fewest rules, then the first in order. Groups come largest first. Items that are not at a
/// dead end are left out.
#[must_use]
pub fn advise<K: Ord + Clone>(standings: &[(K, Standing)]) -> Vec<Advice<K>> {
	let mut groups: BTreeMap<BTreeSet<Rule>, BTreeSet<K>> = BTreeMap::new();
	for (item, standing) in standings {
		if let Standing::DeadEnd(dead_end) = standing
			&& let Some(cheapest) = dead_end.unblock.first()
		{
			groups
				.entry(cheapest.clone())
				.or_default()
				.insert(item.clone());
		}
	}
	let mut advice: Vec<Advice<K>> = groups
		.into_iter()
		.map(|(rules, items)| Advice {
			changes: rules.iter().map(|rule| rule.advice()).collect(),
			rules,
			items: items.into_iter().collect(),
		})
		.collect();
	advice.sort_by(|a, b| {
		b.items
			.len()
			.cmp(&a.items.len())
			.then_with(|| a.rules.cmp(&b.rules))
	});
	advice
}

/// What the profile lint reads of one quality profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProfileShape {
	/// How many quality tiers the profile allows.
	pub allowed_tiers: usize,
	/// Whether upgrades are on.
	pub upgrades_allowed: bool,
	/// Whether a tier below the cutoff is allowed, to take while nothing better exists.
	pub fallback_tier: bool,
	/// The minimum custom-format score.
	pub min_score: i32,
	/// The highest score any release can reach: the sum of the positive scores.
	pub max_reachable_score: i32,
	/// The quality definition's minimum size, in MiB per minute, when one is set.
	pub min_mib_per_minute: Option<u32>,
	/// The quality definition's maximum size, in MiB per minute, when one is set.
	pub max_mib_per_minute: Option<u32>,
}

/// A quality-profile setting that leaves [`advise`] or a stopgap with nothing to offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Lint {
	/// No tier at all: every release is turned down.
	NoTier,
	/// One tier only: a season that never came out in it is a dead end for good.
	SingleTier,
	/// Upgrades are off, so a stopgap stays a stopgap.
	UpgradesOff,
	/// No tier below the cutoff: nothing can be taken while the wanted tier is missing.
	NoFallbackTier,
	/// The minimum score is above anything a release can score.
	UnreachableScore,
	/// The minimum size is at or above the maximum size.
	EmptySizeWindow,
}

impl Lint {
	/// The name the lint is stored and shown under.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::NoTier => "no_tier",
			Self::SingleTier => "single_tier",
			Self::UpgradesOff => "upgrades_off",
			Self::NoFallbackTier => "no_fallback_tier",
			Self::UnreachableScore => "unreachable_score",
			Self::EmptySizeWindow => "empty_size_window",
		}
	}

	/// Whether the profile turns every release down by itself, whatever is offered.
	#[must_use]
	pub const fn is_contradiction(self) -> bool {
		matches!(
			self,
			Self::NoTier | Self::UnreachableScore | Self::EmptySizeWindow
		)
	}
}

/// Lints one profile. The answer is in order, contradictions first.
#[must_use]
pub fn lint(profile: &ProfileShape) -> Vec<Lint> {
	let mut lints = BTreeSet::new();
	match profile.allowed_tiers {
		0 => {
			lints.insert(Lint::NoTier);
		}
		1 => {
			lints.insert(Lint::SingleTier);
		}
		_ => {}
	}
	if !profile.upgrades_allowed {
		lints.insert(Lint::UpgradesOff);
	}
	if !profile.fallback_tier {
		lints.insert(Lint::NoFallbackTier);
	}
	if profile.min_score > profile.max_reachable_score {
		lints.insert(Lint::UnreachableScore);
	}
	if let (Some(min), Some(max)) = (profile.min_mib_per_minute, profile.max_mib_per_minute)
		&& min >= max
	{
		lints.insert(Lint::EmptySizeWindow);
	}
	let mut lints: Vec<Lint> = lints.into_iter().collect();
	lints.sort_by_key(|lint| (!lint.is_contradiction(), *lint));
	lints
}
