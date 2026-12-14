//! The coverage question: which of a show's missing episodes does a release carry.

use std::collections::BTreeSet;

use super::model::{Episodes, Family, Numbering, PackShape, ParsedRelease, YearSpan};
use super::range::{
	EpisodeId, RangeFit, RangeMapping, RangeProblem, RangeRequest, SeasonLayout, SeasonSlice,
	YearCheck, check_years, map_range, years_corroborate,
};

/// How the episodes a release carries were worked out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Basis {
	/// The release names whole seasons.
	WholeSeasons,
	/// The release names episodes inside one season, numbered as the library numbers them.
	EpisodesInSeason,
	/// The release counts episodes straight through seasons, and the count was mapped.
	ContinuousRange,
	/// The release announces the whole show.
	WholeShow,
}

/// Why the episodes a release carries could not be worked out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unresolved {
	/// The release names no season and no episode.
	NotEpisodic,
	/// The release is named by air date; placing it needs the air dates of the episodes.
	DailyNumbering,
	/// The release names a range that starts in one season and ends in another.
	CrossSeasonRange,
	/// The release names seasons the show does not have, or that have no episodes yet.
	UnknownSeasons(Vec<u32>),
	/// The release's years are not the years its seasons aired in.
	YearMismatch(YearCheck),
	/// The episode numbers do not fit the show. The mapping says how.
	InconsistentRange(RangeMapping),
}

/// The episodes a release carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Carried {
	/// The episodes, as runs inside seasons: ascending, never overlapping.
	pub slices: Vec<SeasonSlice>,
	/// How they were worked out.
	pub basis: Basis,
	/// The mapping of the continuous count, when there was one.
	pub mapping: Option<RangeMapping>,
	/// The release's years held against the years of the carried seasons.
	pub year_check: YearCheck,
	/// Set when a continuous count landed on other seasons than the ones the release lists:
	/// on fewer of them, or on others where the release's years are the years of the seasons it
	/// landed on. Trackers split some shows differently from the library, so this is a note,
	/// not an error.
	pub seasons_differ: bool,
}

impl Carried {
	/// The episodes, ascending.
	pub fn episodes(&self) -> impl Iterator<Item = EpisodeId> + '_ {
		self.slices.iter().flat_map(SeasonSlice::episodes)
	}

	/// Whether the release carries this episode.
	#[must_use]
	pub fn contains(&self, id: EpisodeId) -> bool {
		self.slices.iter().any(|slice| {
			slice.season == id.season && (slice.first..=slice.last).contains(&id.episode)
		})
	}
}

/// How the episodes a release carries relate to the missing ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CoverageFit {
	/// The release carries exactly the missing episodes.
	Exact,
	/// The release carries every missing episode, and others.
	Superset,
	/// The release carries some of the missing episodes, not all.
	Partial,
	/// The release carries none of the missing episodes.
	Disjoint,
	/// What the release carries could not be worked out.
	Unresolved,
}

/// The answer to the coverage question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coverage {
	/// The verdict.
	pub fit: CoverageFit,
	/// The missing episodes the release carries.
	pub covered: Vec<EpisodeId>,
	/// The episodes the release carries that are not missing.
	pub extra: Vec<EpisodeId>,
	/// The missing episodes the release does not carry.
	pub uncovered: Vec<EpisodeId>,
	/// What the release carries, or why that is unknown.
	pub carried: Result<Carried, Unresolved>,
}

/// Works out which of the `missing` episodes of a show a release carries.
///
/// When what the release carries cannot be worked out, nothing counts as covered.
#[must_use]
pub fn coverage(
	release: &ParsedRelease,
	layout: &SeasonLayout,
	missing: &BTreeSet<EpisodeId>,
) -> Coverage {
	let carried = carried(release, layout);
	let Ok(known) = &carried else {
		return Coverage {
			fit: CoverageFit::Unresolved,
			covered: Vec::new(),
			extra: Vec::new(),
			uncovered: missing.iter().copied().collect(),
			carried,
		};
	};

	let (covered, uncovered): (Vec<EpisodeId>, Vec<EpisodeId>) =
		missing.iter().partition(|id| known.contains(**id));
	let extra: Vec<EpisodeId> = known
		.episodes()
		.filter(|id| !missing.contains(id))
		.collect();
	let fit = match (covered.is_empty(), uncovered.is_empty(), extra.is_empty()) {
		(true, _, _) => CoverageFit::Disjoint,
		(false, true, true) => CoverageFit::Exact,
		(false, true, false) => CoverageFit::Superset,
		(false, false, _) => CoverageFit::Partial,
	};
	Coverage {
		fit,
		covered,
		extra,
		uncovered,
		carried,
	}
}

/// Works out which episodes of a show a release carries.
pub fn carried(release: &ParsedRelease, layout: &SeasonLayout) -> Result<Carried, Unresolved> {
	let years = release.years.as_ref().map(|years| years.value);
	let listed = release
		.seasons
		.as_ref()
		.map_or_default(|seasons| seasons.value.numbers());
	let episodes = release.episodes.as_ref().map(|episodes| &episodes.value);

	match (release.numbering, episodes) {
		(Numbering::Daily, _) => Err(Unresolved::DailyNumbering),
		(Numbering::CrossSeason, _) => Err(Unresolved::CrossSeasonRange),
		(Numbering::None, _) if release.shape == PackShape::CompleteSeries => {
			let all: Vec<u32> = layout.regular().map(|season| season.number).collect();
			whole_seasons(layout, &all, years, Basis::WholeShow)
		}
		(Numbering::None, _) => Err(Unresolved::NotEpisodic),
		(_, None) => whole_seasons(layout, &listed, years, Basis::WholeSeasons),
		(_, Some(episodes)) => {
			let request = |first, last, anchor_season| RangeRequest {
				first,
				last,
				anchor_season,
				declared_total: match episodes {
					Episodes::Partial { of, .. } => Some(*of),
					Episodes::List(_) | Episodes::Range { .. } => None,
				},
				years,
			};
			// The count through the show starts at its first season, whatever is known about
			// that season: a count cannot skip a season to find one that has episodes.
			let show_start = layout
				.seasons()
				.iter()
				.find(|season| season.number > 0)
				.map_or(1, |season| season.number);
			let scene = release.family == Family::Scene;
			match listed.as_slice() {
				[] => numbered(layout, episodes, &[show_start], &listed, years, &request),
				// Specials are outside every count: their numbers are taken as they stand.
				[0] => specials(layout, episodes, years),
				// `S02E12` says season 2, episode 12, and nothing else. Only a tracker, which
				// may carry the show's count into a season, gets the second reading.
				[season] if scene => {
					numbered(layout, episodes, &[*season], &listed, years, &request)
				}
				[season] => {
					let anchors = [*season, show_start];
					numbered(layout, episodes, &anchors, &listed, years, &request)
				}
				[first, ..] => {
					// A pack of later seasons that counts from 1 started its count there; one
					// that counts from further on carried the show's count over.
					let from_one = episodes.bounds().is_some_and(|(start, _)| start == 1);
					let anchors = if from_one {
						[*first, show_start]
					} else {
						[show_start, *first]
					};
					numbered(layout, episodes, &anchors, &listed, years, &request)
				}
			}
		}
	}
}

fn whole_seasons(
	layout: &SeasonLayout,
	seasons: &[u32],
	years: Option<YearSpan>,
	basis: Basis,
) -> Result<Carried, Unresolved> {
	let mut slices = Vec::new();
	let mut unknown = Vec::new();
	for number in seasons {
		match layout.season(*number).filter(|season| season.episodes > 0) {
			Some(season) => slices.push(SeasonSlice {
				season: season.number,
				first: 1,
				last: season.episodes,
				of: season.episodes,
			}),
			None => unknown.push(*number),
		}
	}
	if !unknown.is_empty() || slices.is_empty() {
		return Err(Unresolved::UnknownSeasons(unknown));
	}
	let year_check = check_years(layout, &slices, years);
	if matches!(year_check, YearCheck::Mismatch { .. }) {
		return Err(Unresolved::YearMismatch(year_check));
	}
	Ok(Carried {
		slices,
		basis,
		mapping: None,
		year_check,
		seasons_differ: false,
	})
}

fn specials(
	layout: &SeasonLayout,
	episodes: &Episodes,
	years: Option<YearSpan>,
) -> Result<Carried, Unresolved> {
	let count = layout.season(0).map_or(0, |season| season.episodes);
	let slices: Vec<SeasonSlice> = runs(episodes)
		.into_iter()
		.map(|(first, last)| SeasonSlice {
			season: 0,
			first,
			last,
			of: count,
		})
		.collect();
	if slices.is_empty()
		|| slices
			.iter()
			.any(|slice| slice.first == 0 || slice.last > count)
	{
		return Err(Unresolved::UnknownSeasons(vec![0]));
	}

	// The same two checks a regular season gets: the declared whole and the years.
	let mut problems = Vec::new();
	if let Episodes::Partial { last, of, .. } = episodes
		&& (*of != count || last > of)
	{
		problems.push(RangeProblem::TotalMismatch { declared: *of });
	}
	let year_check = check_years(layout, &slices, years);
	if matches!(year_check, YearCheck::Mismatch { .. }) {
		problems.push(RangeProblem::YearMismatch);
	}
	if !problems.is_empty() {
		return Err(Unresolved::InconsistentRange(RangeMapping {
			fit: RangeFit::Inconsistent,
			slices,
			year_check,
			problems,
		}));
	}
	Ok(Carried {
		slices,
		basis: Basis::EpisodesInSeason,
		mapping: None,
		year_check,
		seasons_differ: false,
	})
}

/// Places numbered episodes by trying each anchor season in turn. With one listed season the
/// numbers have to land inside it; with several, or none, they land where the count puts them.
///
/// No reading is taken that puts episodes outside the seasons the release lists, unless the
/// release's years are the years of the seasons it lands on.
fn numbered(
	layout: &SeasonLayout,
	episodes: &Episodes,
	anchors: &[u32],
	listed: &[u32],
	years: Option<YearSpan>,
	request: &impl Fn(u32, u32, u32) -> RangeRequest,
) -> Result<Carried, Unresolved> {
	let runs = runs(episodes);
	let mut first_failure: Option<RangeMapping> = None;

	for (attempt, anchor) in anchors.iter().enumerate() {
		if anchors
			.iter()
			.take(attempt)
			.any(|earlier| earlier == anchor)
		{
			continue;
		}
		let mut slices: Vec<SeasonSlice> = Vec::new();
		let mut mappings: Vec<RangeMapping> = Vec::new();
		for (first, last) in &runs {
			let mapping = map_range(layout, &request(*first, *last, *anchor));
			slices.extend(mapping.slices.iter().copied());
			mappings.push(mapping);
		}
		let inside = match listed {
			[only] => slices.iter().all(|slice| slice.season == *only),
			_ => true,
		};
		let mapped: BTreeSet<u32> = slices.iter().map(|slice| slice.season).collect();
		let seasons_differ = !listed.is_empty() && !mapped.iter().eq(listed.iter());
		let year_check = mappings
			.first()
			.map_or(YearCheck::Unchecked, |mapping| mapping.year_check);
		// A pack may carry less than the seasons it lists, never other seasons: whichever
		// anchor put episodes outside them, only the years of those very seasons can say that
		// the library splits the show differently.
		let outside =
			!listed.is_empty() && slices.iter().any(|slice| !listed.contains(&slice.season));
		let unvouched = outside && !years_corroborate(layout, &slices, years);

		let failure = mappings
			.iter()
			.position(|mapping| mapping.fit == RangeFit::Inconsistent);
		let refused = !inside || unvouched || mappings.is_empty();
		if let Some(failed) = failure.or_else(|| refused.then_some(0)) {
			if first_failure.is_none() && failed < mappings.len() {
				first_failure = Some(mappings.swap_remove(failed));
			}
			continue;
		}

		let in_season = matches!(listed, [only] if only == anchor);
		let mapping = if mappings.len() == 1 {
			mappings.pop()
		} else {
			None
		};
		return Ok(Carried {
			slices: merged(slices),
			basis: if in_season {
				Basis::EpisodesInSeason
			} else {
				Basis::ContinuousRange
			},
			mapping: if in_season { None } else { mapping },
			year_check,
			seasons_differ,
		});
	}

	Err(match first_failure {
		Some(mapping) => Unresolved::InconsistentRange(mapping),
		None => Unresolved::NotEpisodic,
	})
}

/// The episode numbers as ascending runs of consecutive numbers.
fn runs(episodes: &Episodes) -> Vec<(u32, u32)> {
	let Episodes::List(given) = episodes else {
		return episodes.bounds().into_iter().collect();
	};
	let mut numbers = given.clone();
	numbers.sort_unstable();
	numbers.dedup();
	let mut runs: Vec<(u32, u32)> = Vec::new();
	for number in numbers {
		match runs.last_mut() {
			Some((_, last)) if last.checked_add(1) == Some(number) => *last = number,
			_ => runs.push((number, number)),
		}
	}
	runs
}

/// Sorts the slices and joins the ones that touch or overlap, so no episode is carried twice.
fn merged(mut slices: Vec<SeasonSlice>) -> Vec<SeasonSlice> {
	slices.sort_by_key(|slice| (slice.season, slice.first));
	let mut out: Vec<SeasonSlice> = Vec::new();
	for slice in slices {
		match out.last_mut() {
			Some(previous)
				if previous.season == slice.season
					&& slice.first <= previous.last.saturating_add(1) =>
			{
				previous.last = previous.last.max(slice.last);
			}
			_ => out.push(slice),
		}
	}
	out
}
