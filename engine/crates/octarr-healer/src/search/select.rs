//! Which releases of a search result to grab.
//!
//! Releases healer picks by itself are ranked the way the profile ranks them: by quality tier,
//! and within a tier by custom-format score. A seeder count only has to reach a minimum, and
//! beyond that it decides nothing but ties, so speed never buys a lower-ranked release.
//!
//! For a season, a pack is weighed against single episodes:
//!
//! - a pack wins when it holds every wanted episode, the distinct wanted episodes make up half
//!   or more of every episode the season has aired, and no single on offer ranks above it in
//!   quality (`F-S3`); it also wins, whatever the share, once episode searches have turned up
//!   no single at all (`F-S2`);
//! - otherwise the best singles are taken, never two that hold the same episode, and each
//!   wanted episode they leave is searched on its own (`F-S4`). What the season search saw for
//!   such an episode is only a [`Fallback`] hint, not an outcome: the episode search decides;
//! - an episode or movie nothing can be grabbed for once its own search is done is
//!   [`Unresolved`], classified by what that search saw, so the state machine can file it as
//!   `no_release` or as rejected by the profile.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use super::pacing::IndexerId;
use super::query::SearchQuery;
use crate::state::{ItemKey, SearchOutcome};

/// One release from an interactive search.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Release {
	/// The handle a grab names it by, with the indexer.
	pub guid: String,
	/// The indexer it came from.
	pub indexer: IndexerId,
	/// The profile accepts it.
	pub approved: bool,
	/// The rank of its quality in the profile; higher is better.
	pub quality_rank: i32,
	/// Its custom-format score; higher is better.
	pub custom_format_score: i32,
	/// Its seeders, `None` where the protocol has none.
	pub seeders: Option<u32>,
	/// It is a pack of a whole season.
	pub full_season: bool,
	/// The ids of the episodes it holds. A season pack with none listed holds the whole season.
	pub episodes: Vec<u64>,
}

impl Release {
	/// Its place in the profile's order; see [`Rank`].
	#[must_use]
	pub fn rank(&self) -> Rank {
		Rank {
			quality: self.quality_rank,
			custom_format_score: self.custom_format_score,
			seeders: self.seeders,
		}
	}

	/// Whether it holds `episode`.
	#[must_use]
	pub fn holds(&self, episode: u64) -> bool {
		self.episodes.contains(&episode) || (self.full_season && self.episodes.is_empty())
	}

	/// Whether healer may grab it: the profile accepts it and it meets the seeder floor, which
	/// is never below one. A release without a seeder count, as on usenet, meets any floor.
	#[must_use]
	pub fn usable(&self, policy: SelectionPolicy) -> bool {
		self.approved && self.seeders.is_none_or(|seeders| seeders >= policy.floor())
	}
}

/// A release's place in the profile's order. The derived order compares the fields top to
/// bottom: quality, then the custom-format score, then seeders, where a release without a
/// seeder count ranks below any count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Rank {
	/// The rank of its quality.
	pub quality: i32,
	/// Its custom-format score.
	pub custom_format_score: i32,
	/// Its seeders.
	pub seeders: Option<u32>,
}

/// The order releases are preferred in: the better rank first, then the handle, then the
/// indexer, so the choice is the same whatever order the results came in.
#[must_use]
pub fn preference(a: &Release, b: &Release) -> Ordering {
	b.rank()
		.cmp(&a.rank())
		.then_with(|| a.guid.cmp(&b.guid))
		.then_with(|| a.indexer.cmp(&b.indexer))
}

/// The values selection follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SelectionPolicy {
	/// The fewest seeders a release may have and still be grabbed. Default 1; a value of 0 is
	/// taken as 1, since a torrent nobody seeds cannot be downloaded.
	pub min_seeders: u32,
}

impl SelectionPolicy {
	/// The seeder floor in force: [`SelectionPolicy::min_seeders`], and never below one.
	#[must_use]
	pub const fn floor(self) -> u32 {
		if self.min_seeders == 0 {
			1
		} else {
			self.min_seeders
		}
	}
}

impl Default for SelectionPolicy {
	fn default() -> Self {
		Self { min_seeders: 1 }
	}
}

/// How a grabbed release relates to what was wanted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GrabKind {
	/// A season pack.
	Pack,
	/// One or a few episodes.
	Single,
	/// A movie.
	Movie,
}

/// A release to grab.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Grab {
	/// The release's handle.
	pub guid: String,
	/// Its indexer.
	pub indexer: IndexerId,
	/// What it is.
	pub kind: GrabKind,
	/// Its rank.
	pub rank: Rank,
	/// The wanted items it brings.
	pub covers: Vec<ItemKey>,
	/// Every episode id the release holds, wanted or not, in ascending order and once each.
	/// Empty for a movie, and for a season pack that lists none.
	pub holds: Vec<u64>,
}

impl Grab {
	fn of(release: &Release, kind: GrabKind, covers: Vec<ItemKey>) -> Self {
		Self {
			guid: release.guid.clone(),
			indexer: release.indexer,
			kind,
			rank: release.rank(),
			covers,
			holds: release
				.episodes
				.iter()
				.copied()
				.collect::<BTreeSet<u64>>()
				.into_iter()
				.collect(),
		}
	}
}

/// What a search saw for an item nothing was grabbed for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Evidence {
	/// No release holds it.
	NoRelease,
	/// Releases hold it and the profile rejects every one.
	RejectedByProfile,
	/// The profile accepts a release of it, and none meets the seeder floor.
	BelowSeederFloor,
	/// Only a season pack the rule did not take holds it (`F-S2`).
	PackOnly,
	/// An accepted single holds it, and was left because it also holds an episode a better
	/// single already brings.
	Overlapping,
}

impl Evidence {
	/// The search outcome to record for the item, where the evidence is one the state machine
	/// files: nothing found, or only releases the profile rejects. The other cases had a
	/// release healer could not take for a reason of its own and are left to the caller.
	#[must_use]
	pub const fn outcome(self) -> Option<SearchOutcome> {
		match self {
			Self::NoRelease => Some(SearchOutcome::NothingFound),
			Self::RejectedByProfile => Some(SearchOutcome::OnlyRejected),
			Self::BelowSeederFloor | Self::PackOnly | Self::Overlapping => None,
		}
	}
}

/// An item its own search brought nothing for: final evidence, to be recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Unresolved {
	/// The item.
	pub key: ItemKey,
	/// What the search saw for it.
	pub evidence: Evidence,
}

/// A wanted episode a season search left, to be searched on its own next (`F-S4`).
///
/// This is provisional. The season search was not the episode's own search, so what it saw is
/// a hint and not an outcome: record nothing for the episode until the episode search has run
/// and [`select_item`] has answered for it. Recording it as nothing found would put the episode
/// on the back-off before the very search meant to find it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Fallback {
	/// The search to run.
	pub query: SearchQuery,
	/// The episode it is for.
	pub key: ItemKey,
	/// What the season search saw for it.
	pub seen: Evidence,
}

/// What to do with a search result.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Selection {
	/// The releases to grab, best first.
	pub grabs: Vec<Grab>,
	/// The narrower searches to run next for the episodes left (`F-S4`). Empty after an episode
	/// or a movie search, which are as narrow as a search gets.
	pub fallback: Vec<Fallback>,
	/// The items nothing was grabbed for once their own search is done, with what it saw.
	pub unresolved: Vec<Unresolved>,
}

/// A season search and what it was for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SeasonScope<'a> {
	/// The series.
	pub series_id: u64,
	/// The season.
	pub season_number: u32,
	/// The ids of its missing episodes that are wanted. Duplicates count once.
	pub missing: &'a [u64],
	/// How many of its episodes have aired, monitored or not, with a file or without.
	pub aired_episodes: u32,
	/// The wanted episodes were each searched on their own already, and no single was found.
	/// A pack may then be taken however little of the season is missing (`F-S2`), and what is
	/// left is final rather than handed to another episode search.
	pub singles_exhausted: bool,
}

impl SeasonScope<'_> {
	/// The distinct wanted episodes.
	fn wanted(&self) -> BTreeSet<u64> {
		self.missing.iter().copied().collect()
	}

	/// Whether the distinct wanted episodes make up half or more of the aired season.
	#[must_use]
	pub fn half_missing(&self) -> bool {
		half_of(self.wanted().len(), self.aired_episodes)
	}
}

fn half_of(wanted: usize, aired: u32) -> bool {
	let wanted = u64::try_from(wanted).unwrap_or(u64::MAX);
	let season = u64::from(aired).max(wanted);
	wanted.saturating_mul(2) >= season
}

/// A release with what it holds of the wanted set, worked out once.
struct Indexed<'r> {
	release: &'r Release,
	/// The wanted episodes it holds, in ascending order.
	held: Vec<u64>,
	usable: bool,
}

/// What to grab from the result of a season search.
#[must_use]
pub fn select_season(
	scope: &SeasonScope<'_>,
	releases: &[Release],
	policy: SelectionPolicy,
) -> Selection {
	let wanted = scope.wanted();
	if wanted.is_empty() {
		return Selection::default();
	}
	let key = |episode| ItemKey::Episode {
		series: scope.series_id,
		episode,
	};

	// One pass over the result: what each release holds of the wanted set, and which releases
	// hold each wanted episode.
	let indexed: Vec<Indexed<'_>> = releases
		.iter()
		.map(|release| {
			let held: Vec<u64> = if release.full_season && release.episodes.is_empty() {
				wanted.iter().copied().collect()
			} else {
				let listed: BTreeSet<u64> = release.episodes.iter().copied().collect();
				listed.intersection(&wanted).copied().collect()
			};
			Indexed {
				release,
				held,
				usable: release.usable(policy),
			}
		})
		.collect();
	let mut holders: BTreeMap<u64, Vec<&Indexed<'_>>> = BTreeMap::new();
	for entry in &indexed {
		for &episode in &entry.held {
			holders.entry(episode).or_default().push(entry);
		}
	}

	let mut usable: Vec<&Indexed<'_>> = indexed.iter().filter(|entry| entry.usable).collect();
	usable.sort_by(|a, b| preference(a.release, b.release));
	let best_pack = usable
		.iter()
		.find(|entry| entry.release.full_season && entry.held.len() == wanted.len());
	let singles: Vec<&Indexed<'_>> = usable
		.iter()
		.copied()
		.filter(|entry| !entry.release.full_season && !entry.held.is_empty())
		.collect();
	if let Some(pack) = best_pack {
		let best_single = singles.first();
		let pack_allowed = half_of(wanted.len(), scope.aired_episodes)
			|| (scope.singles_exhausted && best_single.is_none());
		let quality_holds = best_single
			.is_none_or(|single| pack.release.quality_rank >= single.release.quality_rank);
		if pack_allowed && quality_holds {
			let covers = wanted.iter().map(|&e| key(e)).collect();
			return Selection {
				grabs: vec![Grab::of(pack.release, GrabKind::Pack, covers)],
				..Selection::default()
			};
		}
	}

	// Singles best first. One is taken only when nothing it holds, wanted or not, is already
	// on its way, so no episode is downloaded twice.
	let mut selection = Selection::default();
	let mut on_the_way: BTreeSet<u64> = BTreeSet::new();
	let mut brought: BTreeSet<u64> = BTreeSet::new();
	for single in singles {
		if single
			.release
			.episodes
			.iter()
			.any(|episode| on_the_way.contains(episode))
		{
			continue;
		}
		on_the_way.extend(single.release.episodes.iter().copied());
		brought.extend(single.held.iter().copied());
		let covers = single.held.iter().map(|&e| key(e)).collect();
		selection
			.grabs
			.push(Grab::of(single.release, GrabKind::Single, covers));
	}
	for &episode in wanted.difference(&brought) {
		let seen = holders
			.get(&episode)
			.map_or(Evidence::NoRelease, |held_by| {
				evidence(held_by.iter().map(|entry| entry.release), policy)
			});
		if scope.singles_exhausted {
			selection.unresolved.push(Unresolved {
				key: key(episode),
				evidence: seen,
			});
		} else {
			selection.fallback.push(Fallback {
				query: SearchQuery::Episode {
					series_id: scope.series_id,
					episode_id: episode,
				},
				key: key(episode),
				seen,
			});
		}
	}
	selection
}

/// What to grab from the result of a search for one episode or one movie.
///
/// For an episode only releases that hold it and are not season packs count: a pack brings a
/// whole season, which is the season search's call to make. Whatever is not grabbed is final.
#[must_use]
pub fn select_item(key: ItemKey, releases: &[Release], policy: SelectionPolicy) -> Selection {
	let holds = |release: &Release| match key {
		ItemKey::Episode { episode, .. } => release.holds(episode),
		ItemKey::Movie { .. } => true,
	};
	let kind = match key {
		ItemKey::Episode { .. } => GrabKind::Single,
		ItemKey::Movie { .. } => GrabKind::Movie,
	};
	let best = releases
		.iter()
		.filter(|release| {
			holds(release)
				&& release.usable(policy)
				&& !(release.full_season && kind == GrabKind::Single)
		})
		.min_by(|a, b| preference(a, b));
	match best {
		Some(release) => Selection {
			grabs: vec![Grab::of(release, kind, vec![key])],
			..Selection::default()
		},
		None => Selection {
			unresolved: vec![Unresolved {
				key,
				evidence: evidence(releases.iter().filter(|release| holds(release)), policy),
			}],
			..Selection::default()
		},
	}
}

/// What the releases that hold an item say about why none was grabbed.
fn evidence<'r>(holding: impl Iterator<Item = &'r Release>, policy: SelectionPolicy) -> Evidence {
	let (mut any, mut single, mut pack, mut approved) = (false, false, false, false);
	for release in holding {
		any = true;
		let usable = release.usable(policy);
		single |= usable && !release.full_season;
		pack |= usable && release.full_season;
		approved |= release.approved;
	}
	if !any {
		Evidence::NoRelease
	} else if single {
		Evidence::Overlapping
	} else if pack {
		Evidence::PackOnly
	} else if approved {
		Evidence::BelowSeederFloor
	} else {
		Evidence::RejectedByProfile
	}
}

#[cfg(test)]
mod tests;
