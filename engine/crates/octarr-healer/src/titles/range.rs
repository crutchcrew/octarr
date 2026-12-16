//! Range mapping: from a tracker's continuous episode numbers to seasons and episodes.
//!
//! A tracker counts "episodes 1-45" straight through the seasons. Given how many episodes each
//! season of the show has, the range falls onto seasons by arithmetic alone; the years the
//! release gives are then held against the years those seasons aired.

use std::fmt;

use super::model::YearSpan;

/// One episode of a show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EpisodeId {
	/// The season number; 0 is the specials.
	pub season: u32,
	/// The episode number inside the season, from 1.
	pub episode: u32,
}

impl EpisodeId {
	/// Episode `episode` of season `season`.
	#[must_use]
	pub const fn new(season: u32, episode: u32) -> Self {
		Self { season, episode }
	}
}

/// What the library knows about one season.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeasonInfo {
	/// The season number; 0 is the specials.
	pub number: u32,
	/// How many episodes the season has, numbered from 1.
	pub episodes: u32,
	/// The years the season aired in, when known.
	pub years: Option<YearSpan>,
}

/// The seasons of a show, in order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SeasonLayout {
	seasons: Vec<SeasonInfo>,
}

impl SeasonLayout {
	/// Builds the layout. Seasons are sorted; when a number is given twice, the last one stands.
	#[must_use]
	pub fn new(seasons: impl IntoIterator<Item = SeasonInfo>) -> Self {
		let mut seasons: Vec<SeasonInfo> = seasons.into_iter().collect();
		// A stable sort keeps the given order inside one number, so the last given is the last.
		seasons.sort_by_key(|season| season.number);
		seasons.reverse();
		seasons.dedup_by_key(|season| season.number);
		seasons.reverse();
		Self { seasons }
	}

	/// A layout from episode counts alone: the first count is season 1.
	#[must_use]
	pub fn from_counts(counts: &[u32]) -> Self {
		Self::new(
			counts
				.iter()
				.zip(1_u32..)
				.map(|(episodes, number)| SeasonInfo {
					number,
					episodes: *episodes,
					years: None,
				}),
		)
	}

	/// Every season, specials included, ascending.
	#[must_use]
	pub fn seasons(&self) -> &[SeasonInfo] {
		&self.seasons
	}

	/// One season by its number.
	#[must_use]
	pub fn season(&self, number: u32) -> Option<&SeasonInfo> {
		self.seasons.iter().find(|season| season.number == number)
	}

	/// The seasons that have episodes, specials aside.
	pub fn regular(&self) -> impl Iterator<Item = &SeasonInfo> {
		self.seasons
			.iter()
			.filter(|season| season.number > 0 && season.episodes > 0)
	}

	/// Whether the show has this episode.
	#[must_use]
	pub fn contains(&self, id: EpisodeId) -> bool {
		self.season(id.season)
			.is_some_and(|season| (1..=season.episodes).contains(&id.episode))
	}
}

/// A continuous range to place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RangeRequest {
	/// The first number of the range, counted from 1.
	pub first: u32,
	/// The last number of the range.
	pub last: u32,
	/// The season whose first episode is number 1. Season 1 for a count through the whole show;
	/// a later season for a pack that starts its count there.
	pub anchor_season: u32,
	/// The whole the release claims, as in "1-7 of 9".
	pub declared_total: Option<u32>,
	/// The years the release gives.
	pub years: Option<YearSpan>,
}

impl RangeRequest {
	/// A range counted from the first episode of season 1.
	#[must_use]
	pub const fn through_show(first: u32, last: u32) -> Self {
		Self {
			first,
			last,
			anchor_season: 1,
			declared_total: None,
			years: None,
		}
	}
}

/// A run of episodes inside one season.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeasonSlice {
	/// The season.
	pub season: u32,
	/// The first episode of the run.
	pub first: u32,
	/// The last episode of the run.
	pub last: u32,
	/// How many episodes the season has.
	pub of: u32,
}

impl SeasonSlice {
	/// Whether the run is the whole season.
	#[must_use]
	pub const fn is_whole(&self) -> bool {
		self.first == 1 && self.last == self.of
	}

	/// The episodes of the run.
	pub fn episodes(&self) -> impl Iterator<Item = EpisodeId> + use<> {
		let season = self.season;
		(self.first..=self.last).map(move |episode| EpisodeId { season, episode })
	}
}

/// How well a range fits the show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RangeFit {
	/// The range is whole seasons, nothing more and nothing less.
	Exact,
	/// The range starts or ends inside a season.
	Partial,
	/// The range and the show disagree; see [`RangeMapping::problems`].
	Inconsistent,
}

/// The release's years held against the years of the mapped seasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum YearCheck {
	/// The years are the years of the mapped seasons.
	Consistent,
	/// The single year lies outside the mapped seasons and is the year the show began, as the
	/// library knows it. That agrees on which show this is, and says nothing about whether
	/// the episodes belong in the mapped seasons.
	PremiereMatch,
	/// The years disagree.
	Mismatch {
		/// The years the release gives.
		release: YearSpan,
		/// The years the mapped seasons aired in.
		mapped: YearSpan,
	},
	/// Nothing could be held against anything: the release gives no year, the library knows
	/// none for a season at either end, or the year is earlier than the mapped seasons and the
	/// library cannot say whether it is the year the show began.
	Unchecked,
}

/// Why a range and a show disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RangeProblem {
	/// The range is empty: it starts at 0 or ends before it starts.
	EmptyRange,
	/// The show has no season to start the count in.
	UnknownAnchor,
	/// The range runs past the last episode the show has, by this many numbers.
	BeyondShow(u32),
	/// The range runs into a season whose episode count is not known: one with no episodes
	/// yet, or one the library does not list. Nothing past it can be placed.
	UnknownCount {
		/// The season the count stops at.
		season: u32,
		/// How many numbers of the range lie past it.
		beyond: u32,
	},
	/// The whole the release claims is not the size of any run of seasons from the anchor.
	TotalMismatch {
		/// The whole the release claims.
		declared: u32,
	},
	/// The release's years are not the years of the mapped seasons.
	YearMismatch,
}

/// Where a continuous range falls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangeMapping {
	/// The verdict.
	pub fit: RangeFit,
	/// The part of each season the range covers, ascending. Never outside the show's counts, and
	/// never the same episode twice.
	pub slices: Vec<SeasonSlice>,
	/// The year check.
	pub year_check: YearCheck,
	/// Every disagreement found. Empty unless the fit is inconsistent.
	pub problems: Vec<RangeProblem>,
}

impl RangeMapping {
	/// The episodes the range covers, ascending.
	pub fn episodes(&self) -> impl Iterator<Item = EpisodeId> + '_ {
		self.slices.iter().flat_map(SeasonSlice::episodes)
	}
}

/// "S1 to S3 and the first 4 of S4": the slices in words, for the incident view.
impl fmt::Display for RangeMapping {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		let mut parts: Vec<String> = Vec::new();
		let mut whole: Option<(u32, u32)> = None;
		let close = |whole: &mut Option<(u32, u32)>, parts: &mut Vec<String>| match whole.take() {
			Some((first, last)) if first == last => parts.push(format!("S{first}")),
			Some((first, last)) => parts.push(format!("S{first} to S{last}")),
			None => {}
		};
		for slice in &self.slices {
			if slice.is_whole() {
				whole = Some(whole.map_or((slice.season, slice.season), |(first, _)| {
					(first, slice.season)
				}));
				continue;
			}
			close(&mut whole, &mut parts);
			let count = slice.last - slice.first + 1;
			parts.push(if slice.first == 1 {
				format!("the first {count} of S{}", slice.season)
			} else if slice.last == slice.of {
				format!("the last {count} of S{}", slice.season)
			} else {
				format!("S{}E{} to E{}", slice.season, slice.first, slice.last)
			});
		}
		close(&mut whole, &mut parts);

		match parts.split_last() {
			None => formatter.write_str("nothing"),
			Some((only, [])) => formatter.write_str(only),
			Some((last, rest)) => write!(formatter, "{} and {last}", rest.join(", ")),
		}
	}
}

/// Places a continuous range on the seasons of a show.
///
/// The count runs from the anchor through seasons with consecutive numbers and known counts.
/// Specials take no numbers. A season with no episodes, or a number the library does not list,
/// stops the count: guessing past it would shift every later episode. Numbers that cannot be
/// placed are not mapped anywhere; they are counted in [`RangeProblem::BeyondShow`] or
/// [`RangeProblem::UnknownCount`].
#[must_use]
pub fn map_range(layout: &SeasonLayout, request: &RangeRequest) -> RangeMapping {
	let mut problems = Vec::new();
	let mut slices = Vec::new();

	let mut seasons: Vec<&SeasonInfo> = Vec::new();
	let mut barrier = None;
	let mut expected = request.anchor_season;
	for season in layout.seasons() {
		if season.number == 0 || season.number < request.anchor_season {
			continue;
		}
		if season.number != expected || season.episodes == 0 {
			barrier = Some(expected);
			break;
		}
		seasons.push(season);
		expected = season.number.saturating_add(1);
	}

	let anchored = !seasons.is_empty();
	if request.first == 0 || request.last < request.first {
		problems.push(RangeProblem::EmptyRange);
	} else if !anchored {
		problems.push(RangeProblem::UnknownAnchor);
	} else {
		let (first, last) = (u64::from(request.first), u64::from(request.last));
		// The numbers a season holds are `before + 1 ..= before + episodes`.
		let mut before = 0_u64;
		for season in &seasons {
			let after = before + u64::from(season.episodes);
			let from = first.max(before + 1);
			let to = last.min(after);
			if from <= to {
				slices.push(SeasonSlice {
					season: season.number,
					first: narrow(from - before),
					last: narrow(to - before),
					of: season.episodes,
				});
			}
			before = after;
		}
		if last > before {
			let beyond = narrow(last - before.max(first - 1));
			problems.push(match barrier {
				Some(season) => RangeProblem::UnknownCount { season, beyond },
				None => RangeProblem::BeyondShow(beyond),
			});
		}
	}

	if let Some(declared) = request.declared_total {
		let mut total = 0_u64;
		let fits = seasons.iter().any(|season| {
			total += u64::from(season.episodes);
			total == u64::from(declared)
		});
		// The whole has to be a run of seasons, and the part has to lie inside the whole.
		if anchored && (!fits || request.last > declared) {
			problems.push(RangeProblem::TotalMismatch { declared });
		}
	}

	let year_check = check_years(layout, &slices, request.years);
	if matches!(year_check, YearCheck::Mismatch { .. }) {
		problems.push(RangeProblem::YearMismatch);
	}

	let fit = if !problems.is_empty() {
		RangeFit::Inconsistent
	} else if slices.iter().all(SeasonSlice::is_whole) {
		RangeFit::Exact
	} else {
		RangeFit::Partial
	};
	RangeMapping {
		fit,
		slices,
		year_check,
		problems,
	}
}

/// A count that fits a season is at most `u32::MAX`; anything else saturates.
fn narrow(value: u64) -> u32 {
	u32::try_from(value).unwrap_or(u32::MAX)
}

/// Holds the release's years against the seasons at both ends of the mapping.
///
/// A run of years has to start in the years of the first mapped season and end in the years of
/// the last. A single year has to fall anywhere in the mapped seasons, or be the year the show
/// began: many names carry the premiere year to tell a show from its namesakes.
///
/// Each end is judged on what the library knows about it. An end that contradicts the release
/// is a mismatch whatever is missing at the other; the years are consistent only when both ends
/// are known and agree. A single year outside the mapped seasons that is the premiere year the
/// library knows is reported as [`YearCheck::PremiereMatch`]: no mismatch, and no agreement
/// with the seasons either.
pub(super) fn check_years(
	layout: &SeasonLayout,
	slices: &[SeasonSlice],
	release: Option<YearSpan>,
) -> YearCheck {
	let years_of = |slice: Option<&SeasonSlice>| layout.season(slice?.season)?.years;
	let (first, last) = (years_of(slices.first()), years_of(slices.last()));
	let (Some(release), Some(known)) = (release, first.or(last)) else {
		return YearCheck::Unchecked;
	};

	let mismatch = || YearCheck::Mismatch {
		release,
		mapped: YearSpan::new(first.unwrap_or(known).first, last.unwrap_or(known).last),
	};
	let both_known = first.is_some() && last.is_some();
	if release.first != release.last {
		let contradicted = first.is_some_and(|first| !first.contains(release.first))
			|| last.is_some_and(|last| !last.contains(release.last));
		return match (contradicted, both_known) {
			(true, _) => mismatch(),
			(false, true) => YearCheck::Consistent,
			(false, false) => YearCheck::Unchecked,
		};
	}

	let year = release.first;
	let before = first.is_some_and(|first| year < first.first);
	let after = last.is_some_and(|last| year > last.last);
	if !before && !after {
		return if both_known {
			YearCheck::Consistent
		} else {
			YearCheck::Unchecked
		};
	}
	// Outside the mapped seasons the year can only be the premiere year, and only the library
	// can say that it is. While the library does not know when the show began, an earlier year
	// may be it or may be wrong: that is not agreement.
	let premiere = layout
		.seasons()
		.iter()
		.find(|season| season.number > 0)
		.and_then(|season| season.years)
		.map(|years| years.first);
	match premiere {
		Some(premiere) if premiere == year => YearCheck::PremiereMatch,
		None if before => YearCheck::Unchecked,
		_ => mismatch(),
	}
}

/// Whether the release's years are the years of the seasons at both ends of a placement: the
/// first year in the years of the first season, the last in the years of the last.
///
/// This is stricter than [`check_years`] on purpose. The premiere year tells which show a
/// release is of, and a year somewhere inside a run of seasons tells little; neither says that
/// the episodes belong in these seasons.
pub(super) fn years_corroborate(
	layout: &SeasonLayout,
	slices: &[SeasonSlice],
	release: Option<YearSpan>,
) -> bool {
	let years_of = |slice: Option<&SeasonSlice>| layout.season(slice?.season)?.years;
	let first = years_of(slices.iter().min_by_key(|slice| slice.season));
	let last = years_of(slices.iter().max_by_key(|slice| slice.season));
	match (release, first, last) {
		(Some(release), Some(first), Some(last)) => {
			first.contains(release.first) && last.contains(release.last)
		}
		_ => false,
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn season(number: u32, episodes: u32, first: u16, last: u16) -> SeasonInfo {
		SeasonInfo {
			number,
			episodes,
			years: Some(YearSpan::new(first, last)),
		}
	}

	/// Four seasons of 10, 12, 8 and 14 episodes, a new one each year from 2001, and 3 specials.
	fn layout() -> SeasonLayout {
		SeasonLayout::new([
			season(0, 3, 2001, 2004),
			season(1, 10, 2001, 2001),
			season(2, 12, 2002, 2003),
			season(3, 8, 2003, 2003),
			season(4, 14, 2004, 2004),
		])
	}

	fn slice(season: u32, first: u32, last: u32, of: u32) -> SeasonSlice {
		SeasonSlice {
			season,
			first,
			last,
			of,
		}
	}

	#[test]
	fn whole_seasons_are_an_exact_fit() {
		let request = RangeRequest {
			years: Some(YearSpan::new(2001, 2003)),
			..RangeRequest::through_show(1, 30)
		};
		let mapping = map_range(&layout(), &request);

		assert_eq!(mapping.fit, RangeFit::Exact);
		assert_eq!(
			mapping.slices,
			[slice(1, 1, 10, 10), slice(2, 1, 12, 12), slice(3, 1, 8, 8)]
		);
		assert_eq!(mapping.year_check, YearCheck::Consistent);
		assert_eq!(mapping.to_string(), "S1 to S3");
	}

	#[test]
	fn a_range_that_ends_inside_a_season_is_partial() {
		let mapping = map_range(&layout(), &RangeRequest::through_show(1, 34));

		assert_eq!(mapping.fit, RangeFit::Partial);
		assert_eq!(mapping.slices.last(), Some(&slice(4, 1, 4, 14)));
		assert_eq!(mapping.to_string(), "S1 to S3 and the first 4 of S4");
	}

	#[test]
	fn a_range_that_starts_after_one_skips_what_came_before() {
		let whole = map_range(&layout(), &RangeRequest::through_show(11, 22));
		let inside = map_range(&layout(), &RangeRequest::through_show(15, 25));

		assert_eq!(whole.fit, RangeFit::Exact);
		assert_eq!(whole.slices, [slice(2, 1, 12, 12)]);
		assert_eq!(inside.fit, RangeFit::Partial);
		assert_eq!(inside.slices, [slice(2, 5, 12, 12), slice(3, 1, 3, 8)]);
		assert_eq!(inside.to_string(), "the last 8 of S2 and the first 3 of S3");
	}

	#[test]
	fn specials_take_no_numbers() {
		let mapping = map_range(&layout(), &RangeRequest::through_show(1, 10));

		assert_eq!(mapping.slices, [slice(1, 1, 10, 10)]);
		assert!(mapping.episodes().all(|episode| episode.season != 0));
	}

	#[test]
	fn a_range_longer_than_the_show_is_inconsistent() {
		let mapping = map_range(&layout(), &RangeRequest::through_show(1, 50));
		let past_the_end = map_range(&layout(), &RangeRequest::through_show(60, 70));

		assert_eq!(mapping.fit, RangeFit::Inconsistent);
		assert_eq!(mapping.problems, [RangeProblem::BeyondShow(6)]);
		assert_eq!(mapping.episodes().count(), 44);
		assert_eq!(past_the_end.problems, [RangeProblem::BeyondShow(11)]);
		assert_eq!(past_the_end.slices, []);
	}

	#[test]
	fn an_anchor_restarts_the_count_at_a_later_season() {
		let request = RangeRequest {
			anchor_season: 3,
			..RangeRequest::through_show(1, 22)
		};
		let unknown = RangeRequest {
			anchor_season: 7,
			..RangeRequest::through_show(1, 5)
		};
		let mapping = map_range(&layout(), &request);
		let missing = map_range(&layout(), &unknown);

		assert_eq!(mapping.fit, RangeFit::Exact);
		assert_eq!(mapping.slices, [slice(3, 1, 8, 8), slice(4, 1, 14, 14)]);
		assert_eq!(missing.problems, [RangeProblem::UnknownAnchor]);
	}

	#[test]
	fn the_declared_whole_has_to_be_a_run_of_seasons() {
		let fits = RangeRequest {
			declared_total: Some(22),
			..RangeRequest::through_show(1, 15)
		};
		let odd = RangeRequest {
			declared_total: Some(25),
			..RangeRequest::through_show(1, 15)
		};
		let fitting = map_range(&layout(), &fits);
		let mismatched = map_range(&layout(), &odd);

		assert_eq!(fitting.fit, RangeFit::Partial);
		assert_eq!(mismatched.fit, RangeFit::Inconsistent);
		assert_eq!(
			mismatched.problems,
			[RangeProblem::TotalMismatch { declared: 25 }]
		);
	}

	#[test]
	fn years_that_do_not_belong_to_the_mapped_seasons_are_a_mismatch() {
		let request = RangeRequest {
			years: Some(YearSpan::new(2010, 2012)),
			..RangeRequest::through_show(1, 30)
		};
		let mapping = map_range(&layout(), &request);

		assert_eq!(mapping.fit, RangeFit::Inconsistent);
		assert_eq!(
			mapping.year_check,
			YearCheck::Mismatch {
				release: YearSpan::new(2010, 2012),
				mapped: YearSpan::new(2001, 2003)
			}
		);
		assert_eq!(mapping.problems, [RangeProblem::YearMismatch]);
	}

	#[test]
	fn the_premiere_year_is_told_apart_from_the_years_of_the_mapped_seasons() {
		// Season 4, which aired in 2004. The show began in 2001.
		let in_the_year = |year| RangeRequest {
			years: Some(YearSpan::single(year)),
			..RangeRequest::through_show(31, 44)
		};
		let premiere = map_range(&layout(), &in_the_year(2001));
		let own_year = map_range(&layout(), &in_the_year(2004));
		let mismatch = map_range(&layout(), &in_the_year(1995));

		assert_eq!(premiere.year_check, YearCheck::PremiereMatch);
		// It names the show, so it is no reason to refuse the mapping.
		assert_eq!(premiere.fit, RangeFit::Exact);
		assert_eq!(premiere.problems, []);
		assert_eq!(own_year.year_check, YearCheck::Consistent);
		assert_eq!(mismatch.fit, RangeFit::Inconsistent);
	}

	#[test]
	fn a_season_with_no_count_stops_the_range() {
		let unaired = SeasonLayout::from_counts(&[8, 0, 8]);
		let unlisted = SeasonLayout::new([
			SeasonInfo {
				number: 1,
				episodes: 8,
				years: None,
			},
			SeasonInfo {
				number: 3,
				episodes: 8,
				years: None,
			},
		]);
		let stopped = RangeProblem::UnknownCount {
			season: 2,
			beyond: 1,
		};
		let past_unaired = map_range(&unaired, &RangeRequest::through_show(9, 9));
		let past_unlisted = map_range(&unlisted, &RangeRequest::through_show(9, 9));
		let before = map_range(&unaired, &RangeRequest::through_show(1, 8));
		let from_the_gap = RangeRequest {
			anchor_season: 2,
			..RangeRequest::through_show(1, 4)
		};
		let unanchored = map_range(&unaired, &from_the_gap);

		assert_eq!(past_unaired.fit, RangeFit::Inconsistent);
		assert_eq!(past_unaired.slices, []);
		assert_eq!(past_unaired.problems, [stopped]);
		assert_eq!(past_unlisted.problems, [stopped]);
		assert_eq!(before.fit, RangeFit::Exact);
		assert_eq!(unanchored.problems, [RangeProblem::UnknownAnchor]);
	}

	#[test]
	fn a_known_end_contradicts_the_years_whatever_the_other_end_lacks() {
		let layout = SeasonLayout::new([
			SeasonInfo {
				number: 1,
				episodes: 10,
				years: None,
			},
			season(2, 12, 2002, 2003),
		]);
		let with_years = |first, last| RangeRequest {
			years: Some(YearSpan::new(first, last)),
			..RangeRequest::through_show(1, 22)
		};
		let contradicted = map_range(&layout, &with_years(2001, 2010));
		let late = map_range(&layout, &with_years(2010, 2010));
		let unknown = map_range(&layout, &with_years(2001, 2003));

		assert_eq!(
			contradicted.year_check,
			YearCheck::Mismatch {
				release: YearSpan::new(2001, 2010),
				mapped: YearSpan::new(2002, 2003)
			}
		);
		assert_eq!(contradicted.fit, RangeFit::Inconsistent);
		assert_eq!(late.problems, [RangeProblem::YearMismatch]);
		assert_eq!(unknown.year_check, YearCheck::Unchecked);
		assert_eq!(unknown.fit, RangeFit::Exact);
	}

	#[test]
	fn an_earlier_year_is_not_agreement_while_the_premiere_is_unknown() {
		let later_seasons = [season(2, 12, 2002, 2003), season(3, 8, 2004, 2004)];
		let with_first = |first: SeasonInfo| {
			SeasonLayout::new([first].into_iter().chain(later_seasons.iter().copied()))
		};
		let unknown = with_first(SeasonInfo {
			number: 1,
			episodes: 10,
			years: None,
		});
		// Seasons 2 and 3, from a release that says 2000.
		let request = RangeRequest {
			anchor_season: 2,
			years: Some(YearSpan::single(2000)),
			..RangeRequest::through_show(1, 20)
		};
		let possible = map_range(&unknown, &request);
		let verified = map_range(&with_first(season(1, 10, 2000, 2000)), &request);
		let refuted = map_range(&with_first(season(1, 10, 2001, 2001)), &request);

		assert_eq!(possible.year_check, YearCheck::Unchecked);
		assert_eq!(possible.fit, RangeFit::Exact);
		assert_eq!(verified.year_check, YearCheck::PremiereMatch);
		assert_eq!(refuted.problems, [RangeProblem::YearMismatch]);
	}

	#[test]
	fn a_part_cannot_run_past_its_declared_whole() {
		let layout = SeasonLayout::from_counts(&[10, 10]);
		let request = RangeRequest {
			declared_total: Some(10),
			..RangeRequest::through_show(1, 12)
		};
		let mapping = map_range(&layout, &request);

		assert_eq!(mapping.fit, RangeFit::Inconsistent);
		assert_eq!(
			mapping.problems,
			[RangeProblem::TotalMismatch { declared: 10 }]
		);
	}

	#[test]
	fn empty_and_inverted_ranges_map_nothing() {
		let zero = map_range(&layout(), &RangeRequest::through_show(0, 5));
		let inverted = map_range(&layout(), &RangeRequest::through_show(9, 3));

		assert_eq!(zero.problems, [RangeProblem::EmptyRange]);
		assert_eq!(inverted.problems, [RangeProblem::EmptyRange]);
		assert_eq!(inverted.to_string(), "nothing");
	}

	#[test]
	fn a_layout_keeps_the_last_of_a_repeated_season() {
		let layout = SeasonLayout::new([
			SeasonInfo {
				number: 2,
				episodes: 5,
				years: None,
			},
			SeasonInfo {
				number: 1,
				episodes: 3,
				years: None,
			},
			SeasonInfo {
				number: 2,
				episodes: 9,
				years: None,
			},
		]);
		let counts: Vec<(u32, u32)> = layout
			.seasons()
			.iter()
			.map(|season| (season.number, season.episodes))
			.collect();

		assert_eq!(counts, [(1, 3), (2, 9)]);
	}
}
