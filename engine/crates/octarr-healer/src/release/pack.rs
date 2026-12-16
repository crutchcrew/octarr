//! The pack playbooks, and their handoff to the import mapper.
//!
//! A pack the app turns down can still be the right source: the app cannot place its title, it
//! holds several seasons, or it holds episodes the library has or is getting already. The
//! playbook grabs it with the episode ids named, for the missing episodes alone, and hands the
//! import mapper exactly those ids, so nothing else is imported. Each playbook sets aside only
//! the rejections that describe its own case; any other rejection leaves the pack alone.

use std::collections::BTreeSet;

use super::capability::Capabilities;
use super::hygiene::Screened;
use super::model::{GIB, MapperEvidence, Offer, Rejection};
use super::replace::{Incoming, LibraryFile, Preview, UpgradeRules, preview};
use crate::diagnose::ActionClass;
use crate::import::{EpisodeKey, Quality};
use crate::titles::{Language, PackShape, SeasonSanity, TitleMatch, YearSanity};

/// The values the pack playbooks follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackPolicy {
	/// The largest pack grabbed without asking, in bytes. Default 30 GiB.
	pub size_limit: u64,
}

impl Default for PackPolicy {
	fn default() -> Self {
		Self {
			size_limit: 30 * GIB,
		}
	}
}

/// Which playbook a pack falls under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PackKind {
	/// The app cannot place the title; octarr's alias table can.
	Unplaced,
	/// Several seasons in one release.
	MultiSeason,
	/// A season pack turned down only because some of its episodes are there or coming.
	PartlyOwned,
}

impl PackKind {
	/// The rejections this playbook sets aside. A pack with any other is left alone.
	#[must_use]
	pub const fn sets_aside(self, rejection: Rejection) -> bool {
		match self {
			Self::Unplaced => {
				matches!(rejection, Rejection::UnknownSeries | Rejection::Unparseable)
			}
			Self::MultiSeason => {
				matches!(
					rejection,
					Rejection::MultiSeason
						| Rejection::ExistingFile
						| Rejection::InQueue
						| Rejection::NotAnUpgrade
				)
			}
			Self::PartlyOwned => rejection.is_ownership(),
		}
	}
}

/// How sure octarr is that the pack is the show's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Confidence {
	/// The title matched, and the year, the seasons or the mapping do not all vouch for it.
	Low,
	/// The title matched, its year or seasons agree with the show, and the mapper placed it with
	/// confidence and an episode count that agrees.
	High,
}

impl Confidence {
	/// The confidence a title match gives for `show` with this offer's mapping, `None` when it
	/// is not the show's.
	#[must_use]
	pub fn of<K: PartialEq>(matched: &TitleMatch<K>, show: &K, offer: &Offer) -> Option<Self> {
		let candidate = matched
			.matched()
			.filter(|candidate| &candidate.show == show)?;
		let vouched = matches!(candidate.year, YearSanity::Named | YearSanity::Aired)
			|| candidate.season == SeasonSanity::Confirmed;
		let mapped = offer.mapper.is_some_and(MapperEvidence::is_validated);
		Some(if vouched && mapped {
			Self::High
		} else {
			Self::Low
		})
	}
}

/// What the playbook needs besides the pack.
#[derive(Debug, Clone, Copy)]
pub struct PackContext<'a> {
	/// The episodes that are missing.
	pub missing: &'a BTreeSet<EpisodeKey>,
	/// The missing episodes an approved single already brings.
	pub covered_by_singles: &'a BTreeSet<EpisodeKey>,
	/// The files the library has.
	pub library: &'a [LibraryFile],
	/// The profile's upgrade settings.
	pub upgrade_rules: UpgradeRules,
	/// How sure octarr is the pack is the show's, `None` when the alias table does not place it.
	/// High counts only when the offer's own mapper evidence is validated too.
	pub confidence: Option<Confidence>,
	/// What the app can do.
	pub capabilities: Capabilities,
}

/// Why the playbooks leave a pack alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
	/// The profile takes it: the normal selection grabs it.
	Approved,
	/// The profile turns it down for a rule of its own: a matter for the stopgap policy.
	ProfileRule,
	/// Rejections the playbook it falls under does not set aside.
	Other(BTreeSet<Rejection>),
	/// A candidate rule refuses it.
	NotClean,
	/// It is not the show's, by octarr's alias table either.
	NotPlaced,
	/// Nobody could map it to episode ids yet: the range mapper goes first.
	Unmapped,
	/// It holds no missing episode an approved single does not already bring.
	NothingToFill,
}

/// How the grab is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Route {
	/// A [`ForcedGrabRequest`] with explicit episode ids, imported through the mapper with
	/// [`Handoff::requested`] as its scope.
	ForcedGrab,
	/// The app's interactive-search grab, imported natively, every episode the pack holds. Only
	/// on an app that can, and only when every episode it holds is one the grab is for.
	Native,
}

/// Why a pack grab needs the owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PackApproval {
	/// Above the size limit.
	Oversized,
	/// It would replace files that passed the file check.
	ReplacesFiles,
	/// The match is not vouched for by year or seasons, and by the mapper.
	LowConfidence,
}

/// What the import mapper is handed for the grab: the episodes the grab is for, and nothing
/// else is imported. It goes into
/// [`ImportInput::requested_episodes`](crate::import::ImportInput::requested_episodes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handoff {
	/// The episodes to import.
	pub requested: BTreeSet<EpisodeKey>,
}

/// A pack grab the playbook prepared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackGrab {
	/// The release's handle.
	pub guid: String,
	/// The playbook.
	pub kind: PackKind,
	/// The episode ids the grab names: the missing ones it holds and no single brings.
	pub episodes: BTreeSet<EpisodeKey>,
	/// What the grab would do to the library, every episode it holds counted.
	pub preview: Preview,
	/// Why it needs the owner. Empty for an automatic grab.
	pub approvals: BTreeSet<PackApproval>,
	/// `A2` when automatic, `A3` when it asks.
	pub class: ActionClass,
	/// How it is grabbed.
	pub route: Route,
	/// What the import mapper is handed.
	pub handoff: Handoff,
}

/// Runs the pack playbooks on the offer [`screen`](super::screen) judged.
pub fn plan_pack(
	screened: &Screened<'_>,
	context: &PackContext<'_>,
	policy: PackPolicy,
) -> Result<PackGrab, Refusal> {
	let offer = screened.offer();
	let kind = kind(offer)?;
	if !screened.is_clean() {
		return Err(Refusal::NotClean);
	}
	// High confidence is rechecked against the offer itself: the caller's word alone does not
	// stand in for the mapper's evidence
	let confidence = match context.confidence.ok_or(Refusal::NotPlaced)? {
		Confidence::High if offer.mapper.is_some_and(MapperEvidence::is_validated) => {
			Confidence::High
		}
		_ => Confidence::Low,
	};
	let holds = offer.holds();
	if holds.is_empty() {
		return Err(Refusal::Unmapped);
	}
	let episodes: BTreeSet<EpisodeKey> = holds
		.intersection(context.missing)
		.filter(|episode| !context.covered_by_singles.contains(episode))
		.copied()
		.collect();
	if episodes.is_empty() {
		return Err(Refusal::NothingToFill);
	}
	let preview = preview(
		&holds,
		Incoming::of(offer),
		context.library,
		&context.upgrade_rules,
	);
	let mut approvals = BTreeSet::new();
	if offer.size > policy.size_limit {
		approvals.insert(PackApproval::Oversized);
	}
	if preview.replaces_good_files() {
		approvals.insert(PackApproval::ReplacesFiles);
	}
	if kind == PackKind::Unplaced && confidence == Confidence::Low {
		approvals.insert(PackApproval::LowConfidence);
	}
	// The native import takes every episode the pack holds, so it is only right when that is
	// exactly what the grab is for
	let route = if kind == PackKind::MultiSeason
		&& context.capabilities.native_multi_season()
		&& holds == episodes
	{
		Route::Native
	} else {
		Route::ForcedGrab
	};
	Ok(PackGrab {
		guid: offer.guid.clone(),
		kind,
		class: if approvals.is_empty() {
			ActionClass::A2
		} else {
			ActionClass::A3
		},
		handoff: Handoff {
			requested: episodes.clone(),
		},
		episodes,
		preview,
		approvals,
		route,
	})
}

/// Which playbook the offer's rejections put it under.
fn kind(offer: &Offer) -> Result<PackKind, Refusal> {
	if offer.approved() {
		return Err(Refusal::Approved);
	}
	if offer
		.rejections
		.iter()
		.any(|rejection| rejection.is_profile_rule())
	{
		return Err(Refusal::ProfileRule);
	}
	let has = |rejection: Rejection| offer.rejections.contains(&rejection);
	let kind = if has(Rejection::UnknownSeries) || has(Rejection::Unparseable) {
		PackKind::Unplaced
	} else if has(Rejection::MultiSeason)
		|| matches!(
			offer.parsed.shape,
			PackShape::MultiSeasonPack | PackShape::CompleteSeries
		) {
		PackKind::MultiSeason
	} else {
		PackKind::PartlyOwned
	};
	let other: BTreeSet<Rejection> = offer
		.rejections
		.iter()
		.filter(|rejection| !kind.sets_aside(**rejection))
		.copied()
		.collect();
	if other.is_empty() {
		Ok(kind)
	} else {
		Err(Refusal::Other(other))
	}
}

/// What a forced grab sends: the release, the series and the episode ids, never none, with the
/// override set and the quality and languages the app is told the release has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForcedGrabRequest {
	/// The series.
	pub series_id: u64,
	/// The release's handle.
	pub guid: String,
	/// The episodes, never empty.
	pub episode_ids: BTreeSet<EpisodeKey>,
	/// The grab sets the profile aside. Always set: a forced grab is an override.
	pub should_override: bool,
	/// The quality the release is grabbed as.
	pub quality: Quality,
	/// The audio languages the release is grabbed with.
	pub languages: Vec<Language>,
}

impl ForcedGrabRequest {
	/// The request for `offer` and `episode_ids`, or `None` when no episode is named: a forced
	/// grab without episode ids would let the app map it to whatever it likes.
	#[must_use]
	pub fn new(series_id: u64, offer: &Offer, episode_ids: BTreeSet<EpisodeKey>) -> Option<Self> {
		(!episode_ids.is_empty()).then(|| Self {
			series_id,
			guid: offer.guid.clone(),
			episode_ids,
			should_override: true,
			quality: Quality {
				source: offer.parsed.source.as_ref().map(|source| source.value),
				resolution: offer
					.parsed
					.resolution
					.as_ref()
					.map(|resolution| resolution.value),
			},
			languages: offer.languages.clone(),
		})
	}
}
