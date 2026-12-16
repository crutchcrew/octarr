//! The tiers: each reads one file a different way, strongest first.

use std::collections::{BTreeSet, HashMap};
use std::fmt;

use crate::titles::{
	Basis, Carried, EpisodeId, Numbering, ParsedRelease, SeasonLayout, SeasonSlice, YearCheck,
	carried, parse,
};

use super::files::Video;
use super::model::{EpisodeKey, ImportInput, Rejection, TargetEpisode};
use super::text::{MAX_COMPACT, compact, similarity, words};

/// A file is matched by runtime when its duration is within this share of the episode's, in
/// percent (tier 7).
pub const RUNTIME_TOLERANCE_PERCENT: u64 = 3;

/// The cells the fuzzy tier may spend on one download, across every file and episode.
pub(super) const FUZZY_BUDGET: u64 = 20_000_000;

/// How a file was placed, strongest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Tier {
	/// 1: the arr read it, by name, by id or through its grab history.
	ArrParsed,
	/// 2: `SxxEyy`, `NxNN`, a multi-episode or a tracker's range, with the season and the
	/// count taken from the release that was grabbed when the file name lacks them.
	Numbers,
	/// 3: the file name holds an episode's title.
	EpisodeTitle,
	/// 4: the index and title of the folder the file stands in.
	Folder,
	/// 5: a production code or another episode order, looked up with a metadata provider.
	/// Reserved: the mapper does not run it, and until one is wired in its rows need approval.
	MetadataProvider,
	/// 6: a fuzzy episode title. Always needs approval.
	FuzzyTitle,
	/// 7: the order of the files, or their runtime. Always needs approval.
	OrderOrRuntime,
}

impl Tier {
	/// The tier's number, 1 the strongest.
	#[must_use]
	pub const fn number(self) -> u8 {
		match self {
			Self::ArrParsed => 1,
			Self::Numbers => 2,
			Self::EpisodeTitle => 3,
			Self::Folder => 4,
			Self::MetadataProvider => 5,
			Self::FuzzyTitle => 6,
			Self::OrderOrRuntime => 7,
		}
	}

	/// Whether a row of this tier may be imported without approval.
	#[must_use]
	pub const fn is_automatic(self) -> bool {
		match self {
			Self::ArrParsed | Self::Numbers | Self::EpisodeTitle | Self::Folder => true,
			Self::MetadataProvider | Self::FuzzyTitle | Self::OrderOrRuntime => false,
		}
	}
}

/// How sure a reading is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Confidence {
	/// Nothing contradicts it.
	High,
	/// It is a guess, or something disagrees with it. Needs approval.
	Low,
}

/// How the arr placed a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArrMatch {
	/// By its name.
	Parsed,
	/// By the series id (`F-I7`).
	MatchedById,
	/// Through its grab history (`F-I7`).
	GrabHistory,
}

/// Which name a reading came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NameSource {
	/// The file's own name.
	File,
	/// The folder that stands for the file.
	Folder,
}

/// Why a file maps where it does: the explanation column of the approval table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchReason {
	/// Tier 1.
	Arr(ArrMatch),
	/// Tier 2.
	Numbers {
		/// The name read.
		from: NameSource,
		/// How the episodes were worked out.
		basis: Basis,
		/// The release's years against the seasons'.
		year_check: YearCheck,
		/// Set when the count landed on other seasons than the release lists.
		seasons_differ: bool,
	},
	/// Tier 3.
	Title {
		/// The name read.
		from: NameSource,
	},
	/// Tier 4: a folder's title, and its index when it has one.
	Folder {
		/// The number the folder starts with.
		index: Option<u32>,
		/// Whether the index is the episode's number.
		index_agrees: bool,
	},
	/// Tier 6.
	FuzzyTitle {
		/// The similarity, in thousandths.
		permille: u16,
	},
	/// Tier 7: the file's place among the unplaced files.
	FileOrder {
		/// Its place, from 1.
		position: usize,
		/// Of how many.
		of: usize,
	},
	/// Tier 7: the file's duration against the episode's runtime.
	Runtime {
		/// The file's duration.
		duration_seconds: u32,
		/// The episode's runtime.
		runtime_minutes: u32,
	},
}

impl fmt::Display for MatchReason {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		let name = |from: &NameSource| match from {
			NameSource::File => "file name",
			NameSource::Folder => "folder name",
		};
		match self {
			Self::Arr(ArrMatch::Parsed) => formatter.write_str("the arr read the file name"),
			Self::Arr(ArrMatch::MatchedById) => {
				formatter.write_str("the arr matched the series by id")
			}
			Self::Arr(ArrMatch::GrabHistory) => {
				formatter.write_str("the arr matched it through its grab history")
			}
			Self::Numbers {
				from,
				basis,
				year_check,
				seasons_differ,
			} => {
				write!(formatter, "episode numbers in the {}", name(from))?;
				match basis {
					Basis::ContinuousRange => formatter.write_str(", counted through the show")?,
					Basis::WholeSeasons | Basis::EpisodesInSeason | Basis::WholeShow => {}
				}
				match year_check {
					YearCheck::Consistent => formatter.write_str(", years agree")?,
					YearCheck::PremiereMatch => {
						formatter.write_str(", the year is the show's first")?;
					}
					YearCheck::Mismatch { .. } => formatter.write_str(", years disagree")?,
					YearCheck::Unchecked => {}
				}
				if *seasons_differ {
					formatter.write_str(", on other seasons than the release lists")?;
				}
				Ok(())
			}
			Self::Title { from } => write!(formatter, "the {} holds the episode title", name(from)),
			Self::Folder {
				index: Some(index),
				index_agrees: true,
			} => write!(formatter, "folder {index} with the episode's title"),
			Self::Folder {
				index: Some(index),
				index_agrees: false,
			} => write!(
				formatter,
				"folder title names the episode, its index {index} does not"
			),
			Self::Folder { index: None, .. } => {
				formatter.write_str("folder title names the episode, with no index")
			}
			Self::FuzzyTitle { permille } => write!(
				formatter,
				"title {}.{}% like the episode's",
				permille / 10,
				permille % 10
			),
			Self::FileOrder { position, of } => {
				write!(formatter, "file {position} of {of} in order")
			}
			Self::Runtime {
				duration_seconds,
				runtime_minutes,
			} => write!(
				formatter,
				"runs {} min, the episode {runtime_minutes} min",
				duration_seconds / 60
			),
		}
	}
}

/// One reading of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Mapping {
	/// Indices into the episodes, ascending.
	pub targets: Vec<usize>,
	pub tier: Tier,
	pub confidence: Confidence,
	pub reason: MatchReason,
}

/// What the tiers made of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Reading {
	Mapped(Mapping),
	/// More than one episode fits. Indices into the episodes.
	Ambiguous(Vec<usize>),
	/// The name places episodes the series does not list: the first few of them.
	NotInLibrary(Vec<EpisodeId>),
	None,
	/// The fuzzy tier spent its budget before it reached the file.
	OutOfBudget,
}

/// The most episodes outside the library a reading lists.
const MAX_LISTED_OUTSIDE: usize = 16;

/// How many episodes a file name announces, when it announces more than one: the count of its
/// episodes, or at least two for a range that crosses a season (`F-I15`).
pub(super) fn announced_episodes(name: &str) -> Option<u64> {
	let parsed = parse(name);
	if parsed.numbering == Numbering::CrossSeason {
		return Some(2);
	}
	let count = u64::from(parsed.episodes.as_ref()?.value.count());
	(count > 1).then_some(count)
}

enum Lookup {
	Unique(usize),
	Many(Vec<usize>),
	None,
}

/// What every tier reads besides the file.
pub(super) struct Context<'a> {
	pub episodes: &'a [TargetEpisode],
	pub release: ParsedRelease,
	pub carried: Option<Carried>,
	layout: &'a SeasonLayout,
	by_number: HashMap<EpisodeId, usize>,
	/// Every episode by number, ascending: ranges are looked up here, never walked.
	numbered: Vec<(EpisodeId, usize)>,
	by_key: HashMap<EpisodeKey, usize>,
	by_title: HashMap<String, Vec<usize>>,
	fuzzy_titles: Vec<(usize, Vec<char>)>,
	series: Vec<Vec<String>>,
	series_compact: BTreeSet<String>,
}

impl<'a> Context<'a> {
	pub fn new(input: &'a ImportInput) -> Self {
		let release = parse(&input.release.title);
		let carried = carried(&release, &input.release.layout).ok();
		let mut by_number = HashMap::new();
		let mut by_key = HashMap::new();
		let mut by_title: HashMap<String, Vec<usize>> = HashMap::new();
		let mut fuzzy_titles = Vec::new();
		for (index, episode) in input.episodes.iter().enumerate() {
			by_number.entry(episode.number).or_insert(index);
			by_key.entry(episode.id).or_insert(index);
			let title = compact(&episode.title);
			if !title.is_empty() {
				fuzzy_titles.push((index, title.chars().take(MAX_COMPACT).collect()));
				by_title.entry(title).or_default().push(index);
			}
		}
		let mut numbered: Vec<(EpisodeId, usize)> = by_number
			.iter()
			.map(|(number, index)| (*number, *index))
			.collect();
		numbered.sort_unstable();
		let series: Vec<Vec<String>> = input
			.release
			.series_titles
			.iter()
			.map(|title| words(title))
			.filter(|words| !words.is_empty())
			.collect();
		let series_compact = series.iter().map(|words| words.concat()).collect();
		Self {
			episodes: &input.episodes,
			release,
			carried,
			layout: &input.release.layout,
			by_number,
			numbered,
			by_key,
			by_title,
			fuzzy_titles,
			series,
			series_compact,
		}
	}

	/// The episode index for a key.
	pub fn by_key(&self, key: EpisodeKey) -> Option<usize> {
		self.by_key.get(&key).copied()
	}

	/// The episode index for a season and number.
	pub fn by_number(&self, number: EpisodeId) -> Option<usize> {
		self.by_number.get(&number).copied()
	}

	/// The episodes the series lists inside `slices`, ascending by number. Each slice is found
	/// by binary search, so a range as long as a season count allows costs no more than a
	/// short one.
	pub fn within(&self, slices: &[SeasonSlice]) -> Vec<usize> {
		let mut found = Vec::new();
		for slice in slices {
			let low = EpisodeId::new(slice.season, slice.first);
			let high = EpisodeId::new(slice.season, slice.last);
			let start = self.numbered.partition_point(|(number, _)| *number < low);
			let end = self.numbered.partition_point(|(number, _)| *number <= high);
			found.extend(
				self.numbered
					.get(start..end.max(start))
					.into_iter()
					.flatten()
					.map(|(_, index)| *index),
			);
		}
		found
	}

	/// The first few episodes inside `slices` that the series does not list. Each step either
	/// finds one or passes a listed episode, so the walk is bounded by the library.
	fn outside(&self, slices: &[SeasonSlice]) -> Vec<EpisodeId> {
		let mut outside = Vec::new();
		for slice in slices {
			let mut episode = slice.first;
			while episode <= slice.last && outside.len() < MAX_LISTED_OUTSIDE {
				let number = EpisodeId::new(slice.season, episode);
				if self.by_number(number).is_none() {
					outside.push(number);
				}
				let Some(next) = episode.checked_add(1) else {
					break;
				};
				episode = next;
			}
		}
		outside
	}

	/// Tiers 1 to 4, in order. A file whose name announces several episodes is never placed
	/// with confidence on fewer of them, whichever tier read it (`F-I15`).
	pub fn read(&self, video: &Video<'_>) -> Reading {
		let reading = self.read_tiers(video);
		match (reading, announced_episodes(&video.name)) {
			(Reading::Mapped(mut mapping), Some(announced))
				if (mapping.targets.len() as u64) < announced =>
			{
				mapping.confidence = Confidence::Low;
				Reading::Mapped(mapping)
			}
			(reading, _) => reading,
		}
	}

	fn read_tiers(&self, video: &Video<'_>) -> Reading {
		if let Some(reading) = self.arr(video) {
			return reading;
		}
		let file = parse(&video.name);
		let folder = video.folder.as_deref().map(parse);
		if let Some(reading) = self.numbers(&file, folder.as_ref()) {
			return reading;
		}
		let title = self.title_lookup(&title_texts(&file, &video.name));
		match title {
			Lookup::Unique(target) => Reading::Mapped(Mapping {
				targets: vec![target],
				tier: Tier::EpisodeTitle,
				confidence: Confidence::High,
				reason: MatchReason::Title {
					from: NameSource::File,
				},
			}),
			Lookup::Many(many) => match self.folder(video) {
				Some(Reading::Mapped(mapping))
					if mapping.confidence == Confidence::High
						&& mapping.targets.iter().all(|t| many.contains(t)) =>
				{
					Reading::Mapped(mapping)
				}
				_ => Reading::Ambiguous(many),
			},
			Lookup::None => self.folder(video).unwrap_or(Reading::None),
		}
	}

	/// Tier 1.
	fn arr(&self, video: &Video<'_>) -> Option<Reading> {
		let candidate = video.candidate?;
		if candidate.episodes.is_empty()
			|| candidate.rejections.iter().any(Rejection::is_parse_failure)
		{
			return None;
		}
		let mut targets = candidate
			.episodes
			.iter()
			.map(|key| self.by_key(*key))
			.collect::<Option<Vec<usize>>>()?;
		targets.sort_unstable();
		targets.dedup();
		let via = if candidate.rejections.contains(&Rejection::MatchedById) {
			ArrMatch::MatchedById
		} else if candidate.rejections.contains(&Rejection::ViaGrabHistory) {
			ArrMatch::GrabHistory
		} else {
			ArrMatch::Parsed
		};
		Some(Reading::Mapped(Mapping {
			targets,
			tier: Tier::ArrParsed,
			confidence: Confidence::High,
			reason: MatchReason::Arr(via),
		}))
	}

	/// Tier 2: the file's numbers, or the folder's when the file has none. A missing season
	/// comes from the folder, then from the release; a title in the name that names another
	/// episode makes the reading ambiguous.
	fn numbers(&self, file: &ParsedRelease, folder: Option<&ParsedRelease>) -> Option<Reading> {
		let (named, from) = if file.episodes.is_some() {
			(file, NameSource::File)
		} else {
			(
				folder.filter(|folder| folder.episodes.is_some())?,
				NameSource::Folder,
			)
		};
		let mut reading = named.clone();
		if reading.seasons.is_none() {
			if let Some(seasons) = folder.and_then(|folder| folder.seasons.clone()) {
				reading.seasons = Some(seasons);
			} else if let Some(seasons) = self.release.seasons.clone() {
				reading.seasons = Some(seasons);
				reading.family = self.release.family;
				reading.years = self.release.years.clone().or(reading.years);
			}
		}
		// Numbers that cannot be placed say nothing; a title may still.
		let carried = carried(&reading, self.layout).ok()?;
		let mut targets = self.within(&carried.slices);
		let placed: u64 = carried
			.slices
			.iter()
			.map(|slice| u64::from(slice.last.saturating_sub(slice.first)) + 1)
			.sum();
		if (targets.len() as u64) < placed {
			return Some(Reading::NotInLibrary(self.outside(&carried.slices)));
		}
		if targets.is_empty() {
			return None;
		}
		targets.sort_unstable();
		targets.dedup();

		// A production code beside a title can carry numbers in another order than the library:
		// when the title names an episode the numbers do not, neither reading is taken.
		if let Lookup::Unique(titled) = self.title_lookup(&title_texts(named, ""))
			&& !targets.contains(&titled)
		{
			let mut both = targets;
			both.push(titled);
			both.sort_unstable();
			return Some(Reading::Ambiguous(both));
		}

		let years_agree = match carried.year_check {
			YearCheck::Consistent | YearCheck::PremiereMatch | YearCheck::Unchecked => true,
			YearCheck::Mismatch { .. } => false,
		};
		let confidence = if years_agree && !carried.seasons_differ {
			Confidence::High
		} else {
			Confidence::Low
		};
		Some(Reading::Mapped(Mapping {
			targets,
			tier: Tier::Numbers,
			confidence,
			reason: MatchReason::Numbers {
				from,
				basis: carried.basis,
				year_check: carried.year_check,
				seasons_differ: carried.seasons_differ,
			},
		}))
	}

	/// Tier 4: a folder named `<index> <title>`. Index and title have to name the same
	/// episode; a title alone, or one the index disagrees with, is a low-confidence reading.
	fn folder(&self, video: &Video<'_>) -> Option<Reading> {
		let folder = video.folder.as_deref()?;
		let (index, title) = match leading_index(folder) {
			Some((index, title)) => (Some(index), title),
			None => (None, folder),
		};
		let agrees = |target: &usize| {
			self.episodes
				.get(*target)
				.is_some_and(|episode| Some(episode.number.episode) == index)
		};
		let mapped = |target: usize, index_agrees: bool| {
			Reading::Mapped(Mapping {
				targets: vec![target],
				tier: Tier::Folder,
				confidence: if index_agrees {
					Confidence::High
				} else {
					Confidence::Low
				},
				reason: MatchReason::Folder {
					index,
					index_agrees,
				},
			})
		};
		match self.title_lookup(&[title]) {
			Lookup::Unique(target) => Some(mapped(target, agrees(&target))),
			Lookup::Many(many) => {
				let fitting: Vec<usize> = many.iter().copied().filter(agrees).collect();
				match fitting.as_slice() {
					[only] => Some(mapped(*only, true)),
					_ => Some(Reading::Ambiguous(many)),
				}
			}
			Lookup::None => None,
		}
	}

	/// Tier 3's lookup: the episodes whose title equals a reading of the texts.
	fn title_lookup(&self, texts: &[&str]) -> Lookup {
		let mut found: BTreeSet<usize> = BTreeSet::new();
		for text in texts {
			for variant in self.variants(text) {
				if let Some(targets) = self.by_title.get(&variant) {
					found.extend(targets.iter().copied());
				}
			}
		}
		let found: Vec<usize> = found.into_iter().collect();
		match found.as_slice() {
			[] => Lookup::None,
			[only] => Lookup::Unique(*only),
			_ => Lookup::Many(found),
		}
	}

	/// The ways a name may hold an episode title: whole, and with the series' title and leading
	/// codes or numbers taken off the front one at a time. The series' own title is never one.
	fn variants(&self, text: &str) -> Vec<String> {
		let mut words = words(text);
		let mut out = Vec::new();
		for _ in 0..6 {
			let joined = words.concat();
			if joined.is_empty() {
				break;
			}
			if !self.series_compact.contains(&joined) && !out.contains(&joined) {
				out.push(joined);
			}
			if let Some(series) = self
				.series
				.iter()
				.find(|series| words.len() > series.len() && words.starts_with(series))
			{
				words.drain(..series.len());
			} else if words
				.first()
				.is_some_and(|word| word.chars().any(|c| c.is_ascii_digit()))
			{
				words.remove(0);
			} else {
				break;
			}
		}
		out
	}

	/// Tier 6: a title within the fuzzy threshold of exactly one episode's. `None` when the
	/// budget had no room for a comparison the file needed: nothing is guessed from half a
	/// look. A budget spent to the last step by comparisons that were all made is no reason:
	/// that file keeps its answer, and only the files after it find nothing left.
	pub fn fuzzy(&self, video: &Video<'_>, budget: &mut u64) -> Option<Reading> {
		// Once nothing is left, no file is read at all: comparisons a length rules out cost no
		// steps, and scanning every title for each later file would still cost time.
		if *budget == 0 {
			return None;
		}
		let file = parse(&video.name);
		let mut texts = title_texts(&file, &video.name);
		if let Some(folder) = video.folder.as_deref() {
			texts.push(leading_index(folder).map_or(folder, |(_, title)| title));
		}
		let variants: Vec<Vec<char>> = texts
			.iter()
			.flat_map(|text| self.variants(text))
			.map(|variant| variant.chars().take(MAX_COMPACT).collect())
			.collect();
		let mut best: Vec<(usize, u16)> = Vec::new();
		for (target, title) in &self.fuzzy_titles {
			let mut score = None;
			for variant in &variants {
				score = score.max(similarity(variant, title, budget).ok()?);
			}
			if let Some(score) = score {
				best.push((*target, score));
			}
		}
		Some(match best.as_slice() {
			[] => Reading::None,
			[(target, permille)] => Reading::Mapped(Mapping {
				targets: vec![*target],
				tier: Tier::FuzzyTitle,
				confidence: Confidence::Low,
				reason: MatchReason::FuzzyTitle {
					permille: *permille,
				},
			}),
			_ => Reading::Ambiguous(best.iter().map(|(target, _)| *target).collect()),
		})
	}

	/// Tier 7, over the files no other tier placed. When as many of them are left as episodes
	/// of the release are left, they are matched in order; otherwise each is matched by
	/// runtime when exactly one left episode fits it.
	pub fn order(&self, videos: &[&Video<'_>], claimed: &BTreeSet<usize>) -> Vec<Reading> {
		let left: Vec<usize> = self
			.carried
			.iter()
			.flat_map(|carried| self.within(&carried.slices))
			.filter(|index| !claimed.contains(index))
			.collect();
		if !left.is_empty() && left.len() == videos.len() {
			let of = videos.len();
			return left
				.into_iter()
				.enumerate()
				.map(|(position, target)| {
					Reading::Mapped(Mapping {
						targets: vec![target],
						tier: Tier::OrderOrRuntime,
						confidence: Confidence::Low,
						reason: MatchReason::FileOrder {
							position: position + 1,
							of,
						},
					})
				})
				.collect();
		}
		let pool: Vec<usize> = if self.carried.is_some() {
			left
		} else {
			(0..self.episodes.len())
				.filter(|index| !claimed.contains(index))
				.collect()
		};
		// Runtimes in seconds, ascending, so each file finds its fits by binary search.
		let mut runtimes: Vec<(u64, usize)> = pool
			.iter()
			.filter_map(|index| {
				let minutes = self.episodes.get(*index)?.runtime_minutes?;
				(minutes > 0).then_some((u64::from(minutes) * 60, *index))
			})
			.collect();
		runtimes.sort_unstable();
		videos
			.iter()
			.map(|video| self.runtime(video, &runtimes))
			.collect()
	}

	/// Tier 7 by runtime: the one episode whose runtime the file's duration is within
	/// [`RUNTIME_TOLERANCE_PERCENT`] of. `runtimes` is in seconds, ascending.
	fn runtime(&self, video: &Video<'_>, runtimes: &[(u64, usize)]) -> Reading {
		let Some(duration) = video
			.file
			.media
			.as_ref()
			.and_then(|media| media.duration_seconds)
		else {
			return Reading::None;
		};
		// `|duration - runtime| * 100 <= runtime * tolerance`, as two bounds on the runtime.
		let scaled = u64::from(duration) * 100;
		let start = runtimes
			.partition_point(|(seconds, _)| seconds * (100 + RUNTIME_TOLERANCE_PERCENT) < scaled);
		let end = runtimes
			.partition_point(|(seconds, _)| seconds * (100 - RUNTIME_TOLERANCE_PERCENT) <= scaled);
		match runtimes.get(start..end.max(start)) {
			Some([(_, target)]) => Reading::Mapped(Mapping {
				targets: vec![*target],
				tier: Tier::OrderOrRuntime,
				confidence: Confidence::Low,
				reason: MatchReason::Runtime {
					duration_seconds: duration,
					runtime_minutes: self
						.episodes
						.get(*target)
						.and_then(|episode| episode.runtime_minutes)
						.unwrap_or_default(),
				},
			}),
			_ => Reading::None,
		}
	}
}

/// The texts of a parsed name that may hold an episode title: the episode title the parser
/// found, then every show title it read. With neither, the name without its extension.
fn title_texts<'a>(parsed: &'a ParsedRelease, name: &'a str) -> Vec<&'a str> {
	let mut texts: Vec<&str> = parsed
		.episode_title
		.iter()
		.chain(&parsed.titles)
		.map(|title| title.raw.as_str())
		.collect();
	if texts.is_empty() && !name.is_empty() {
		texts.push(name.rsplit_once('.').map_or(name, |(stem, _)| stem));
	}
	texts
}

/// A folder name that starts with a number of up to four digits and a separator, then a
/// title: `01-Some Title`, `3. Title`.
fn leading_index(name: &str) -> Option<(u32, &str)> {
	let digits = name.chars().take_while(char::is_ascii_digit).count();
	if digits == 0 || digits > 4 {
		return None;
	}
	let (number, rest) = name.split_at(digits);
	let title = rest.trim_start_matches(|c: char| !c.is_alphanumeric());
	if title.len() == rest.len() || title.is_empty() {
		return None;
	}
	Some((number.parse().ok()?, title))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn leading_index_needs_a_separator_and_a_title() {
		assert_eq!(leading_index("01-Some Title"), Some((1, "Some Title")));
		assert_eq!(leading_index("3. Other"), Some((3, "Other")));
		assert_eq!(leading_index("1080p.Something"), None);
		assert_eq!(leading_index("02"), None);
		assert_eq!(leading_index("Title"), None);
	}

	#[test]
	fn every_tier_has_its_number() {
		let tiers = [
			Tier::ArrParsed,
			Tier::Numbers,
			Tier::EpisodeTitle,
			Tier::Folder,
			Tier::MetadataProvider,
			Tier::FuzzyTitle,
			Tier::OrderOrRuntime,
		];
		let numbers: Vec<u8> = tiers.iter().map(|tier| tier.number()).collect();
		let automatic: Vec<bool> = tiers.iter().map(|tier| tier.is_automatic()).collect();

		assert_eq!(numbers, [1, 2, 3, 4, 5, 6, 7]);
		assert_eq!(automatic, [true, true, true, true, false, false, false]);
	}
}
