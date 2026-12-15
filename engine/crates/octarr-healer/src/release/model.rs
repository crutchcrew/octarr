//! What release intelligence reads: the releases a search offered, why the app turned each one
//! down, and the profile rules a grab past the profile would break.

use std::collections::BTreeSet;

use crate::classify::{Family, Finding, Matched, RejectionClass};
use crate::import::EpisodeKey;
use crate::titles::{Language, PackShape, ParsedRelease, Resolution, Source, VideoCodec, parse};

/// One mebibyte, in bytes.
pub const MIB: u64 = 1024 * 1024;

/// One gibibyte, in bytes.
pub const GIB: u64 = 1024 * MIB;

/// The fewest seeders a torrent needs to count as a source at a dead end, or to be grabbed past
/// the profile.
pub const MIN_SEEDERS: u32 = 5;

/// Why the app turned a release down, as precisely as release intelligence needs it.
///
/// It splits some [`RejectionClass`] values: [`RejectionClass::PackShape`] becomes
/// [`Rejection::FullSeason`], [`Rejection::MultiSeason`] or [`Rejection::WrongEpisodes`], and
/// [`RejectionClass::ExistingFile`] becomes [`Rejection::ExistingFile`] or
/// [`Rejection::NotAnUpgrade`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Rejection {
	/// The profile does not want this quality.
	QualityNotWanted,
	/// Smaller than the profile's minimum size.
	BelowMinimumSize,
	/// Larger than the profile's maximum size.
	AboveMaximumSize,
	/// The custom-format score is below the profile's minimum.
	ScoreBelowMinimum,
	/// Not in a language the profile wants.
	Language,
	/// A whole season offered to a search for some of its episodes.
	FullSeason,
	/// Several seasons in one release.
	MultiSeason,
	/// Other episodes or another season than the search asked for.
	WrongEpisodes,
	/// The app does not know which series the release is.
	UnknownSeries,
	/// The app cannot parse the name.
	Unparseable,
	/// A release in the queue is at least as good.
	InQueue,
	/// The app found an existing file it ranks equal or higher.
	ExistingFile,
	/// The release would be no upgrade of what is there.
	NotAnUpgrade,
	/// Too few seeders.
	NoSeeders,
	/// The runtime is zero, so the size cannot be judged.
	RuntimeUnknown,
	/// Anything else.
	Other,
}

impl Rejection {
	/// The class the search planner and the cause engine use.
	#[must_use]
	pub const fn class(self) -> Option<RejectionClass> {
		Some(match self {
			Self::QualityNotWanted => RejectionClass::QualityNotWanted,
			Self::BelowMinimumSize => RejectionClass::BelowMinimumSize,
			Self::AboveMaximumSize => RejectionClass::AboveMaximumSize,
			Self::ScoreBelowMinimum => RejectionClass::ScoreBelowMinimum,
			Self::Language => RejectionClass::Language,
			Self::FullSeason | Self::MultiSeason | Self::WrongEpisodes => RejectionClass::PackShape,
			Self::UnknownSeries => RejectionClass::UnknownSeries,
			Self::Unparseable => RejectionClass::Unparseable,
			Self::InQueue => RejectionClass::InQueue,
			Self::ExistingFile | Self::NotAnUpgrade => RejectionClass::ExistingFile,
			Self::NoSeeders => RejectionClass::NoSeeders,
			Self::RuntimeUnknown => RejectionClass::RuntimeUnknown,
			Self::Other => return None,
		})
	}

	/// Whether a rule of the profile turned the release down: the only rejections a stopgap
	/// may set aside.
	#[must_use]
	pub const fn is_profile_rule(self) -> bool {
		matches!(
			self,
			Self::QualityNotWanted
				| Self::BelowMinimumSize
				| Self::AboveMaximumSize
				| Self::ScoreBelowMinimum
				| Self::Language
		)
	}

	/// Whether the rejection only says the release holds episodes the library has or is getting
	/// already: a pack turned down for that alone is still the right source of the rest.
	#[must_use]
	pub const fn is_ownership(self) -> bool {
		matches!(
			self,
			Self::FullSeason | Self::ExistingFile | Self::InQueue | Self::NotAnUpgrade
		)
	}

	/// The rejection a classified message names, for a rejected release. `None` for findings
	/// about anything else.
	#[must_use]
	pub fn from_finding(finding: &Finding) -> Option<Self> {
		let class = finding.rejection?;
		let said = |needle: &str| match finding.matched {
			Matched::Reason(name) | Matched::Template(name) => {
				name.to_ascii_lowercase().replace(' ', "").contains(needle)
			}
		};
		Some(match class {
			RejectionClass::QualityNotWanted => Self::QualityNotWanted,
			RejectionClass::BelowMinimumSize => Self::BelowMinimumSize,
			RejectionClass::AboveMaximumSize => Self::AboveMaximumSize,
			RejectionClass::ScoreBelowMinimum => Self::ScoreBelowMinimum,
			RejectionClass::Language => Self::Language,
			RejectionClass::PackShape if said("fullseason") => Self::FullSeason,
			RejectionClass::PackShape if said("multi") => Self::MultiSeason,
			RejectionClass::PackShape => Self::WrongEpisodes,
			RejectionClass::UnknownSeries => Self::UnknownSeries,
			RejectionClass::Unparseable => Self::Unparseable,
			RejectionClass::InQueue => Self::InQueue,
			RejectionClass::ExistingFile if finding.family == Family::NotAnUpgrade => {
				Self::NotAnUpgrade
			}
			RejectionClass::ExistingFile => Self::ExistingFile,
			RejectionClass::NoSeeders => Self::NoSeeders,
			RejectionClass::RuntimeUnknown => Self::RuntimeUnknown,
		})
	}
}

/// A profile rule that a grab past the profile breaks. Dead ends are grouped by it, and the
/// stopgap allow-list is a set of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Rule {
	/// A broadcast tier: HDTV at any resolution.
	Hdtv,
	/// 720p from a tier the profile otherwise wants.
	Hd720,
	/// A standard-definition tier.
	StandardDefinition,
	/// Any other quality the profile does not want, such as 2160p.
	OtherQuality,
	/// Below the profile's minimum size.
	SizeFloor,
	/// Above the profile's maximum size.
	SizeCap,
	/// An x265 encode the profile scores down.
	X265,
	/// A custom format the profile scores down that is neither the codec nor the language, or a
	/// score shortfall nothing explains.
	Score,
	/// A language the profile does not want, by the language rule or by a language format.
	Language,
}

impl Rule {
	/// The name the rule is stored and shown under.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Hdtv => "hdtv",
			Self::Hd720 => "hd720",
			Self::StandardDefinition => "standard_definition",
			Self::OtherQuality => "other_quality",
			Self::SizeFloor => "size_floor",
			Self::SizeCap => "size_cap",
			Self::X265 => "x265",
			Self::Score => "score",
			Self::Language => "language",
		}
	}

	/// A one-line profile change that clears this rule. Text only; nothing applies it.
	#[must_use]
	pub const fn advice(self) -> &'static str {
		match self {
			Self::Hdtv => "allow the HDTV tier of the same resolution as the lowest tier",
			Self::Hd720 => "allow 720p as a fallback tier below 1080p",
			Self::StandardDefinition => {
				"allow an SD fallback tier for seasons that never aired in HD"
			}
			Self::OtherQuality => "add the offered quality to the profile, or move the items",
			Self::SizeFloor => "lower the minimum size of the quality definition",
			Self::SizeCap => "raise the maximum size of the quality definition",
			Self::X265 => "raise the score of x265 encodes to the minimum, or for these series",
			Self::Score => "lower the minimum custom-format score, or rescore the format",
			Self::Language => {
				"accept the offered language, or the original language of these series"
			}
		}
	}
}

/// What a release's seeders are known to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Seeders {
	/// A torrent whose indexer gave no seeder count. Nothing vouches that anyone seeds it.
	Unknown,
	/// A torrent with this many seeders.
	Count(u32),
	/// A protocol without seeders, such as usenet.
	NotApplicable,
}

impl Seeders {
	/// Whether the release is a source by this floor: a torrent with a known count at or above
	/// it, or a protocol that has no seeders. An unknown count never is.
	#[must_use]
	pub const fn reach(self, floor: u32) -> bool {
		match self {
			Self::Count(count) => count >= floor,
			Self::NotApplicable => true,
			Self::Unknown => false,
		}
	}
}

/// What a custom format a release matched penalises, as far as the stopgap rules tell them
/// apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Penalty {
	/// The video codec: an x265 format.
	X265,
	/// The language of the audio.
	Language,
	/// Anything else.
	Other,
}

/// One custom format a release matched, with its score in the profile.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FormatScore {
	/// The format's name, as the app gives it.
	pub name: String,
	/// Its score in the profile.
	pub score: i32,
	/// What it penalises, when it is a penalty.
	pub penalty: Penalty,
}

/// How a release came to be mapped to episode ids, and how far that mapping is vouched for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MapperEvidence {
	/// The mapper placed it without guessing: whole seasons, or a range that fits the layout.
	pub confident: bool,
	/// The episode count the release declares agrees with the episodes it was mapped to.
	pub counts_agree: bool,
}

impl MapperEvidence {
	/// Whether the mapping is vouched for on both counts.
	#[must_use]
	pub const fn is_validated(self) -> bool {
		self.confident && self.counts_agree
	}
}

/// One release an interactive search offered for the item in question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
	/// The handle a grab names it by.
	pub guid: String,
	/// The release title, as the indexer gives it.
	pub title: String,
	/// The title, read by [`parse`].
	pub parsed: ParsedRelease,
	/// The size in bytes.
	pub size: u64,
	/// Its seeders.
	pub seeders: Seeders,
	/// The ids of the episodes the release holds, as mapped by the app or by the range mapper.
	/// Empty while nobody could map it.
	pub episodes: Vec<EpisodeKey>,
	/// How the range mapper placed it, when the app could not.
	pub mapper: Option<MapperEvidence>,
	/// The rank of its quality in the profile; higher is better. The app ranks quality before
	/// any custom-format score.
	pub quality_rank: i32,
	/// Its revision: 1 for a first release, higher for a proper or a repack.
	pub revision: u32,
	/// Its custom-format score.
	pub custom_format_score: i32,
	/// The profile's minimum custom-format score, when the app gave it.
	pub min_format_score: Option<i32>,
	/// The custom formats behind the score, when the app listed them.
	pub formats: Vec<FormatScore>,
	/// The audio languages the app read from it.
	pub languages: Vec<Language>,
	/// Why the app turned it down. Empty when the profile accepts it.
	pub rejections: Vec<Rejection>,
}

impl Offer {
	/// A release with this handle, title and size, accepted, with an unknown seeder count and no
	/// episodes mapped.
	#[must_use]
	pub fn new(guid: &str, title: &str, size: u64) -> Self {
		let parsed = parse(title);
		let revision = if parsed.revision.is_some() { 2 } else { 1 };
		Self {
			guid: guid.to_owned(),
			title: title.to_owned(),
			parsed,
			size,
			seeders: Seeders::Unknown,
			episodes: Vec::new(),
			mapper: None,
			quality_rank: 0,
			revision,
			custom_format_score: 0,
			min_format_score: None,
			formats: Vec::new(),
			languages: Vec::new(),
			rejections: Vec::new(),
		}
	}

	/// The same release, a torrent with this many seeders.
	#[must_use]
	pub const fn seeded(mut self, seeders: u32) -> Self {
		self.seeders = Seeders::Count(seeders);
		self
	}

	/// The same release, on a protocol without seeders.
	#[must_use]
	pub const fn unseeded_protocol(mut self) -> Self {
		self.seeders = Seeders::NotApplicable;
		self
	}

	/// The same release, holding these episodes.
	#[must_use]
	pub fn holding(mut self, episodes: impl IntoIterator<Item = EpisodeKey>) -> Self {
		self.episodes = episodes.into_iter().collect();
		self
	}

	/// The same release, placed by the range mapper.
	#[must_use]
	pub const fn mapped(mut self, evidence: MapperEvidence) -> Self {
		self.mapper = Some(evidence);
		self
	}

	/// The same release, ranked so by the profile.
	#[must_use]
	pub const fn ranked(mut self, quality_rank: i32, custom_format_score: i32) -> Self {
		self.quality_rank = quality_rank;
		self.custom_format_score = custom_format_score;
		self
	}

	/// The same release, held to this minimum custom-format score by the profile.
	#[must_use]
	pub const fn scored_against(mut self, minimum: i32) -> Self {
		self.min_format_score = Some(minimum);
		self
	}

	/// The same release, with these custom formats behind its score.
	#[must_use]
	pub fn formats(mut self, formats: impl IntoIterator<Item = FormatScore>) -> Self {
		self.formats = formats.into_iter().collect();
		self
	}

	/// The same release, in which the app read these audio languages.
	#[must_use]
	pub fn speaking(mut self, languages: impl IntoIterator<Item = Language>) -> Self {
		self.languages = languages.into_iter().collect();
		self
	}

	/// The same release, turned down for these reasons.
	#[must_use]
	pub fn rejected(mut self, rejections: impl IntoIterator<Item = Rejection>) -> Self {
		self.rejections = rejections.into_iter().collect();
		self
	}

	/// Whether the profile accepts it.
	#[must_use]
	pub fn approved(&self) -> bool {
		self.rejections.is_empty()
	}

	/// The distinct episodes it holds, in order.
	#[must_use]
	pub fn holds(&self) -> BTreeSet<EpisodeKey> {
		self.episodes.iter().copied().collect()
	}

	/// How many episodes it holds, by its mapping, by what its name counts, or one for a name
	/// shaped as a single episode (a dated one included). `None` when none of these says.
	#[must_use]
	pub fn known_episode_count(&self) -> Option<u64> {
		let held = u64::try_from(self.holds().len()).unwrap_or(u64::MAX);
		let named = self
			.parsed
			.episodes
			.as_ref()
			.map_or(0, |episodes| u64::from(episodes.value.count()));
		let single = u64::from(self.parsed.shape == PackShape::SingleEpisode);
		Some(held.max(named).max(single)).filter(|count| *count > 0)
	}

	/// How many episodes its size is spread over: the episodes it holds, else what its name
	/// counts, and never fewer than one.
	#[must_use]
	pub fn episode_count(&self) -> u64 {
		let held = self.holds().len();
		let named = self
			.parsed
			.episodes
			.as_ref()
			.map_or(0, |episodes| episodes.value.count());
		u64::try_from(held)
			.unwrap_or(u64::MAX)
			.max(u64::from(named))
			.max(1)
	}

	/// Whether it holds more than one episode, by what it holds or by the shape of its name.
	#[must_use]
	pub fn is_pack(&self) -> bool {
		self.episode_count() > 1
			|| matches!(
				self.parsed.shape,
				PackShape::MultiEpisode
					| PackShape::SeasonPack
					| PackShape::MultiSeasonPack
					| PackShape::CompleteSeries
			)
	}

	/// Its size per episode, in bytes.
	#[must_use]
	pub fn size_per_episode(&self) -> u64 {
		self.size / self.episode_count()
	}

	/// The profile rules that turned it down, when every rejection it has is one a stopgap may
	/// set aside. `None` when it is accepted, or when any rejection is outside the profile's own
	/// rules: such a release is never a stopgap, however few rules it breaks. Only what the
	/// profile rejected is listed; see [`Offer::stopgap_rules`] for what a stopgap must clear.
	#[must_use]
	pub fn override_rules(&self) -> Option<BTreeSet<Rule>> {
		if self.rejections.is_empty()
			|| !self
				.rejections
				.iter()
				.all(|rejection| rejection.is_profile_rule())
		{
			return None;
		}
		let mut rules = BTreeSet::new();
		for rejection in &self.rejections {
			match rejection {
				Rejection::QualityNotWanted => {
					rules.insert(self.quality_rule());
				}
				Rejection::BelowMinimumSize => {
					rules.insert(Rule::SizeFloor);
				}
				Rejection::AboveMaximumSize => {
					rules.insert(Rule::SizeCap);
				}
				Rejection::ScoreBelowMinimum => rules.extend(self.score_rules()),
				Rejection::Language => {
					rules.insert(Rule::Language);
				}
				_ => {}
			}
		}
		Some(rules)
	}

	/// The rules a grab of it as a stopgap breaks: the profile's, and the x265 codec whatever
	/// the profile said of it, since the owner approves an x265 encode and it is never assumed.
	#[must_use]
	pub fn stopgap_rules(&self) -> Option<BTreeSet<Rule>> {
		let mut rules = self.override_rules()?;
		if self.is_x265() {
			rules.insert(Rule::X265);
		}
		Some(rules)
	}

	/// The rules a score below the minimum breaks.
	///
	/// Each penalising format listed names its rule. The general score rule is dropped only when
	/// the breakdown accounts for the whole score, the minimum is known, and adding back the
	/// codec and language penalties alone reaches it; otherwise the score itself stays a rule.
	fn score_rules(&self) -> BTreeSet<Rule> {
		let mut rules: BTreeSet<Rule> = self
			.formats
			.iter()
			.filter(|format| format.score < 0)
			.filter_map(|format| match format.penalty {
				Penalty::X265 => Some(Rule::X265),
				Penalty::Language => Some(Rule::Language),
				Penalty::Other => None,
			})
			.collect();
		let listed: i64 = self
			.formats
			.iter()
			.map(|format| i64::from(format.score))
			.sum();
		let complete = !self.formats.is_empty() && listed == i64::from(self.custom_format_score);
		let attributable: i64 = self
			.formats
			.iter()
			.filter(|format| format.score < 0 && format.penalty != Penalty::Other)
			.map(|format| i64::from(format.score))
			.sum();
		// A score already at the minimum contradicts the rejection, so nothing explains it
		let explained = complete
			&& self.min_format_score.is_some_and(|minimum| {
				let score = i64::from(self.custom_format_score);
				score < i64::from(minimum) && score - attributable >= i64::from(minimum)
			});
		if !explained {
			rules.insert(Rule::Score);
		}
		rules
	}

	/// Whether the video is an x265 encode.
	#[must_use]
	pub fn is_x265(&self) -> bool {
		self.parsed
			.codec
			.as_ref()
			.is_some_and(|codec| codec.value == VideoCodec::H265)
	}

	fn quality_rule(&self) -> Rule {
		let source = self.parsed.source.as_ref().map(|source| source.value);
		let resolution = self
			.parsed
			.resolution
			.as_ref()
			.map(|resolution| resolution.value);
		if source.is_some_and(Source::is_standard_definition)
			|| resolution.is_some_and(|resolution| resolution < Resolution::Hd720)
		{
			Rule::StandardDefinition
		} else if source == Some(Source::Hdtv) {
			Rule::Hdtv
		} else if resolution == Some(Resolution::Hd720) {
			Rule::Hd720
		} else {
			Rule::OtherQuality
		}
	}
}
