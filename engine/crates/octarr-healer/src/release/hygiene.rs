//! [`screen`] tags each offer with every [`Toxic`] reason that applies. An offer with any tag
//! is not clean, and neither [`StopgapPolicy::decide`](super::StopgapPolicy::decide) nor
//! [`plan_pack`](super::plan_pack) will use it; no policy setting or approval clears a tag.
//!
//! [`Toxic::OriginalAudioElsewhere`] and [`Toxic::Undersized`] compare an offer with peers:
//! offers that are clean on their own tags and have the same [`Offer::is_pack`] value. The size
//! comparison also needs a known episode count on both sides.

use std::collections::BTreeSet;
use std::fmt::Debug;

use super::model::{MIN_SEEDERS, MapperEvidence, Offer};
use crate::titles::{
	AliasTable, AudioKind, Channels, DubSignal, Family, NearMissReason, TitleMatch, UpscaleSignal,
	normalize_title,
};

/// The values the candidate rules follow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HygienePolicy {
	/// The fewest seeders a torrent needs, by a known count. Default 5; a lower value is
	/// raised to [`MIN_SEEDERS`].
	pub min_seeders: u32,
	/// Group keys that mark an offer [`Toxic::DubGroup`], as normalised by
	/// [`HygienePolicy::with_dub_groups`].
	pub dub_groups: BTreeSet<String>,
	/// A candidate whose size per episode is below this share of the median of its peers, in
	/// percent, is taken for a dub or a cut-down encode. Default 40.
	pub undersized_below_percent: u64,
	/// How many peers, the candidate included when it is one, the size check needs before it
	/// judges. Default 3.
	pub min_peers_for_size: usize,
}

impl Default for HygienePolicy {
	fn default() -> Self {
		Self {
			min_seeders: MIN_SEEDERS,
			dub_groups: BTreeSet::new(),
			undersized_below_percent: 40,
			min_peers_for_size: 3,
		}
	}
}

impl HygienePolicy {
	/// The same policy with `groups` added to [`HygienePolicy::dub_groups`], each keyed by
	/// [`normalize_title`], so case, accents and punctuation are ignored.
	#[must_use]
	pub fn with_dub_groups<'a>(mut self, groups: impl IntoIterator<Item = &'a str>) -> Self {
		self.dub_groups.extend(
			groups
				.into_iter()
				.map(group_key)
				.filter(|key| !key.is_empty()),
		);
		self
	}
}

/// The form a group name is compared in.
fn group_key(name: &str) -> String {
	normalize_title(name).key
}

/// Why a release can never be a stopgap or a forced grab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Toxic {
	/// The name says the video was upscaled.
	UpscaleKeyword,
	/// A standard-definition source sold at a high-definition resolution, such as
	/// `DVDRip-1080p`.
	FakeResolution,
	/// The alias table does not match the title to the target show alone: it matches another
	/// show, matches several, or misses on year or season (a tracker season beyond the known
	/// last one is let through only with validated mapper evidence).
	Noise,
	/// The release group's key is in [`HygienePolicy::dub_groups`].
	DubGroup,
	/// The name announces a dub or a voice-over and no original audio.
	DubMarker,
	/// A `MULTi` release with no original-audio marker.
	Multi,
	/// A peer carries the original-audio marker and this one does not.
	OriginalAudioElsewhere,
	/// One stereo track and nothing else on a name that should announce the original audio and
	/// does not.
	StereoOnly,
	/// Its size per episode is far below the median of its peers.
	Undersized,
	/// A torrent with fewer seeders than the floor, or with no count at all.
	FewSeeders,
}

impl Toxic {
	/// The name the reason is stored and shown under.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::UpscaleKeyword => "upscale_keyword",
			Self::FakeResolution => "fake_resolution",
			Self::Noise => "noise",
			Self::DubGroup => "dub_group",
			Self::DubMarker => "dub_marker",
			Self::Multi => "multi",
			Self::OriginalAudioElsewhere => "original_audio_elsewhere",
			Self::StereoOnly => "stereo_only",
			Self::Undersized => "undersized",
			Self::FewSeeders => "few_seeders",
		}
	}

	/// Whether the reason is one of the signs of a probable dub.
	#[must_use]
	pub const fn is_dub_sign(self) -> bool {
		matches!(
			self,
			Self::DubGroup
				| Self::DubMarker
				| Self::Multi
				| Self::OriginalAudioElsewhere
				| Self::StereoOnly
		)
	}
}

/// How sure the name is that the original audio is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OriginalAudio {
	/// Nothing says either way, or a single stereo track that says nothing of its language.
	Ambiguous,
	/// The name carries the original-audio marker.
	Marked,
}

/// What the candidate rules say of one offer. Only [`screen`] makes one, and it holds the offer
/// it speaks for, so a verdict cannot be paired with another offer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Screened<'a> {
	offer: &'a Offer,
	index: usize,
	toxic: BTreeSet<Toxic>,
	original_audio: OriginalAudio,
	single_stereo: bool,
}

impl<'a> Screened<'a> {
	/// The offer screened.
	#[must_use]
	pub const fn offer(&self) -> &'a Offer {
		self.offer
	}

	/// The offer's position in the list screened.
	#[must_use]
	pub const fn index(&self) -> usize {
		self.index
	}

	/// Every reason it is refused, in order. Empty for a clean candidate.
	#[must_use]
	pub const fn toxic(&self) -> &BTreeSet<Toxic> {
		&self.toxic
	}

	/// What the name says of the original audio.
	#[must_use]
	pub const fn original_audio(&self) -> OriginalAudio {
		self.original_audio
	}

	/// The name announces a single stereo track and nothing else. With a dub sign or a small
	/// size it is the shape of a dub-only pack; alone it only lowers the release's standing.
	#[must_use]
	pub const fn single_stereo(&self) -> bool {
		self.single_stereo
	}

	/// Whether the offer may be a stopgap or a forced grab.
	#[must_use]
	pub fn is_clean(&self) -> bool {
		self.toxic.is_empty()
	}
}

/// Screens every offer of one search for `show`.
///
/// Pass every offer for the same scope at once, the ones the profile accepts included: the
/// original-audio check and the size check compare an offer with its peers.
#[must_use]
pub fn screen<'a, K: Ord + Clone + Debug>(
	offers: &'a [Offer],
	show: &K,
	aliases: &AliasTable<K>,
	policy: &HygienePolicy,
) -> Vec<Screened<'a>> {
	let own: Vec<BTreeSet<Toxic>> = offers
		.iter()
		.map(|offer| own_toxic(offer, show, aliases, policy))
		.collect();
	let clean: Vec<bool> = own.iter().map(BTreeSet::is_empty).collect();
	let eligible = |shape: bool| {
		offers
			.iter()
			.zip(clean.iter().copied())
			.filter(move |(offer, clean)| *clean && offer.is_pack() == shape)
			.map(|(offer, _)| offer)
	};
	// A size per episode needs a known count of episodes to divide by
	let counted =
		|shape: bool| eligible(shape).filter(|offer| offer.known_episode_count().is_some());
	offers
		.iter()
		.zip(own)
		.enumerate()
		.map(|(index, (offer, mut toxic))| {
			let marked = offer_marked(offer);
			let pack = offer.is_pack();
			if !marked && eligible(pack).any(offer_marked) {
				toxic.insert(Toxic::OriginalAudioElsewhere);
			}
			let mut per_episode: Vec<u64> = counted(pack).map(Offer::size_per_episode).collect();
			if offer.known_episode_count().is_some()
				&& per_episode.len() >= policy.min_peers_for_size
				&& let Some(median) = median(&mut per_episode)
				&& below_share(
					offer.size_per_episode(),
					median,
					policy.undersized_below_percent,
				) {
				toxic.insert(Toxic::Undersized);
			}
			Screened {
				offer,
				index,
				toxic,
				original_audio: if marked {
					OriginalAudio::Marked
				} else {
					OriginalAudio::Ambiguous
				},
				single_stereo: single_stereo(offer),
			}
		})
		.collect()
}

/// The reasons an offer is refused by itself, before any peer is looked at.
fn own_toxic<K: Ord + Clone + Debug>(
	offer: &Offer,
	show: &K,
	aliases: &AliasTable<K>,
	policy: &HygienePolicy,
) -> BTreeSet<Toxic> {
	let mut toxic = BTreeSet::new();
	for signal in &offer.parsed.upscale {
		toxic.insert(match signal.value {
			UpscaleSignal::Keyword => Toxic::UpscaleKeyword,
			UpscaleSignal::SourceBelowResolution => Toxic::FakeResolution,
		});
	}
	if is_noise(offer, show, aliases) {
		toxic.insert(Toxic::Noise);
	}
	let group = offer
		.parsed
		.group
		.as_ref()
		.map(|group| group_key(&group.value));
	if group.is_some_and(|group| policy.dub_groups.contains(&group)) {
		toxic.insert(Toxic::DubGroup);
	}
	let marked = offer_marked(offer);
	for signal in &offer.parsed.dub {
		match signal {
			// A multi-audio release that names the original track carries it
			DubSignal::Multi(_) if !marked => {
				toxic.insert(Toxic::Multi);
			}
			DubSignal::Dubbed(_) => {
				toxic.insert(Toxic::DubMarker);
			}
			// Ambiguous on its own; it counts only against a marked peer, or with a lone stereo
			// track
			DubSignal::Multi(_) | DubSignal::NoOriginalMarker => {}
		}
	}
	let unmarked_tracker = offer
		.parsed
		.dub
		.iter()
		.any(|signal| matches!(signal, DubSignal::NoOriginalMarker));
	if single_stereo(offer) && unmarked_tracker {
		toxic.insert(Toxic::StereoOnly);
	}
	if !offer.seeders.reach(policy.min_seeders.max(MIN_SEEDERS)) {
		toxic.insert(Toxic::FewSeeders);
	}
	toxic
}

/// Whether the name carries the original-audio marker.
fn offer_marked(offer: &Offer) -> bool {
	offer.parsed.original_audio.is_some()
		|| offer
			.parsed
			.audio
			.iter()
			.any(|track| track.value.kind == AudioKind::Original)
}

/// Whether the name announces one stereo track and nothing else.
fn single_stereo(offer: &Offer) -> bool {
	let stereo = offer
		.parsed
		.audio_channels
		.as_ref()
		.is_some_and(|channels| channels.value == Channels { main: 2, lfe: 0 });
	stereo && offer.parsed.audio.len() <= 1
}

/// Whether the title is not the show's. Only a whole-title match on this show passes. A tracker
/// title that names a season the show does not have passes only when the range mapper placed it
/// with confidence and its episode count agrees: tracker seasons are often numbered apart from
/// the library's.
fn is_noise<K: Ord + Clone + Debug>(offer: &Offer, show: &K, aliases: &AliasTable<K>) -> bool {
	match aliases.match_release(&offer.parsed) {
		TitleMatch::Match(candidate) => &candidate.show != show,
		TitleMatch::Ambiguous(_) => true,
		TitleMatch::NoMatch(near) => {
			let renumbered = offer.parsed.family == Family::Tracker
				&& offer.mapper.is_some_and(MapperEvidence::is_validated)
				&& near.iter().any(|miss| {
					&miss.show == show && miss.reason == NearMissReason::SeasonOutOfRange
				});
			!renumbered
		}
	}
}

/// Whether `value` is below `percent` percent of `of`, without overflow.
pub(super) fn below_share(value: u64, of: u64, percent: u64) -> bool {
	u128::from(value) * 100 < u128::from(of) * u128::from(percent)
}

/// The median of `values`, the lower-middle and upper-middle averaged for an even count, or
/// `None` for none. The order of `values` is changed.
pub(super) fn median(values: &mut [u64]) -> Option<u64> {
	values.sort_unstable();
	let middle = values.len() / 2;
	match values.len() {
		0 => None,
		len if len % 2 == 1 => values.get(middle).copied(),
		_ => Some(u64::midpoint(
			*values.get(middle.checked_sub(1)?)?,
			*values.get(middle)?,
		)),
	}
}
