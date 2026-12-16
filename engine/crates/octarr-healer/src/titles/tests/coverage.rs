//! The coverage question, on an invented show of 10, 12, 8 and 14 episodes.

use std::collections::BTreeSet;

use super::*;

fn ids(pairs: &[(u32, u32)]) -> Vec<EpisodeId> {
	pairs
		.iter()
		.map(|(season, episode)| EpisodeId::new(*season, *episode))
		.collect()
}

fn missing(pairs: &[(u32, u32)]) -> BTreeSet<EpisodeId> {
	ids(pairs).into_iter().collect()
}

fn whole_season(number: u32, episodes: u32) -> BTreeSet<EpisodeId> {
	(1..=episodes)
		.map(|episode| EpisodeId::new(number, episode))
		.collect()
}

#[test]
fn a_single_episode_is_an_exact_fit_for_itself() {
	let release = parse("Example.Show.S02E05.1080p.WEB-DL.x264-GROUP");
	let found = coverage(&release, &example_layout(), &missing(&[(2, 5)]));

	assert_eq!(found.fit, CoverageFit::Exact);
	assert_eq!(found.covered, ids(&[(2, 5)]));
	assert_eq!(found.extra, []);
	assert_eq!(found.uncovered, []);
	assert_eq!(
		found.carried.map(|carried| carried.basis),
		Ok(Basis::EpisodesInSeason)
	);
}

#[test]
fn a_season_pack_is_a_superset_of_a_gap() {
	let release = parse("Example.Show.S03.1080p.BluRay.x265-GROUP");
	let found = coverage(&release, &example_layout(), &missing(&[(3, 2), (3, 7)]));

	assert_eq!(found.fit, CoverageFit::Superset);
	assert_eq!(found.covered, ids(&[(3, 2), (3, 7)]));
	assert_eq!(
		found.extra,
		ids(&[(3, 1), (3, 3), (3, 4), (3, 5), (3, 6), (3, 8)])
	);
	assert_eq!(
		found.carried.map(|carried| carried.basis),
		Ok(Basis::WholeSeasons)
	);
}

#[test]
fn a_pack_that_misses_some_is_partial_and_one_that_misses_all_is_disjoint() {
	let release = parse("Example.Show.S02E05-E07.720p.HDTV.x264-GROUP");
	let partial = coverage(&release, &example_layout(), &missing(&[(2, 6), (2, 9)]));
	let disjoint = coverage(&release, &example_layout(), &missing(&[(4, 1)]));

	assert_eq!(partial.fit, CoverageFit::Partial);
	assert_eq!(partial.covered, ids(&[(2, 6)]));
	assert_eq!(partial.uncovered, ids(&[(2, 9)]));
	assert_eq!(partial.extra, ids(&[(2, 5), (2, 7)]));
	assert_eq!(disjoint.fit, CoverageFit::Disjoint);
	assert_eq!(disjoint.uncovered, ids(&[(4, 1)]));
}

#[test]
fn a_tracker_count_is_mapped_across_seasons() {
	let release =
		parse("Example Show / S1, 2, 3 / : 1-30 [2001-2003, WEB-DL 1080p] Dub + Original");
	let wanted: BTreeSet<EpisodeId> = whole_season(1, 10)
		.into_iter()
		.chain(whole_season(2, 12))
		.chain(whole_season(3, 8))
		.collect();
	let found = coverage(&release, &example_layout(), &wanted);
	let carried = found.carried.as_ref().ok();

	assert_eq!(found.fit, CoverageFit::Exact);
	assert_eq!(
		carried.map(|carried| carried.basis),
		Some(Basis::ContinuousRange)
	);
	assert_eq!(
		carried.map(|carried| carried.year_check),
		Some(YearCheck::Consistent)
	);
	assert_eq!(carried.map(|carried| carried.seasons_differ), Some(false));
	assert_eq!(
		carried
			.and_then(|carried| carried.mapping.as_ref())
			.map(ToString::to_string),
		Some("S1 to S3".to_owned())
	);
}

#[test]
fn a_tracker_that_splits_the_show_differently_is_mapped_by_count() {
	// The tracker lists three seasons; the 44 episodes are the library's four.
	let release = parse("Example Show / S1, 2, 3 / : 1-44 [2001-2004, WEB-DL 1080p] Original");
	let found = coverage(&release, &example_layout(), &whole_season(4, 14));
	let carried = found.carried.as_ref().ok();

	assert_eq!(found.fit, CoverageFit::Superset);
	assert_eq!(found.covered.len(), 14);
	assert_eq!(found.extra.len(), 30);
	assert_eq!(carried.map(|carried| carried.seasons_differ), Some(true));
	assert_eq!(
		carried.map(|carried| carried.year_check),
		Some(YearCheck::Consistent)
	);
}

#[test]
fn a_count_that_ends_inside_a_season_carries_only_its_part() {
	let release = parse("Example Show / S1-4 / : 1-34 [2001-2004, WEB-DL 1080p] Original");
	let found = coverage(&release, &example_layout(), &missing(&[(4, 4), (4, 5)]));
	let summary = found
		.carried
		.ok()
		.and_then(|carried| carried.mapping)
		.map(|mapping| mapping.to_string());

	assert_eq!(found.fit, CoverageFit::Partial);
	assert_eq!(found.covered, ids(&[(4, 4)]));
	assert_eq!(found.uncovered, ids(&[(4, 5)]));
	assert_eq!(summary, Some("S1 to S3 and the first 4 of S4".to_owned()));
}

#[test]
fn a_pack_of_later_seasons_may_count_from_one_or_carry_the_count_over() {
	let restarted = parse("Example Show / S3, 4 / : 1-22 [2003-2004, WEB-DL 1080p] Original");
	let carried_over = parse("Example Show / S3, 4 / : 23-44 [2003-2004, WEB-DL 1080p] Original");
	let wanted: BTreeSet<EpisodeId> = whole_season(3, 8)
		.into_iter()
		.chain(whole_season(4, 14))
		.collect();
	let from_one = coverage(&restarted, &example_layout(), &wanted);
	let through = coverage(&carried_over, &example_layout(), &wanted);

	assert_eq!(from_one.fit, CoverageFit::Exact);
	assert_eq!(through.fit, CoverageFit::Exact);
}

#[test]
fn an_absolute_number_is_placed_by_count() {
	let release = parse("[Fansubs] Example Show - 25 [1080p].mkv");
	let found = coverage(&release, &example_layout(), &missing(&[(3, 3)]));

	assert_eq!(found.fit, CoverageFit::Exact);
	assert_eq!(
		found.carried.map(|carried| carried.basis),
		Ok(Basis::ContinuousRange)
	);
}

#[test]
fn an_episode_past_its_season_may_be_the_show_count() {
	// Season 2 has 12 episodes, numbered 11 to 22 when the count runs through the show.
	let release = parse("Example Show / S2 / E11-22 [2002, WEB-DL 1080p] Original");
	let found = coverage(&release, &example_layout(), &whole_season(2, 12));

	assert_eq!(found.fit, CoverageFit::Exact);
	assert_eq!(
		found.carried.map(|carried| carried.basis),
		Ok(Basis::ContinuousRange)
	);
}

#[test]
fn counts_that_do_not_add_up_cover_nothing() {
	let too_long = parse("Example Show / S1, 2 / : 1-60 [2001-2002, WEB-DL 1080p] Original");
	let wrong_whole = parse("Example Show / S2 / E1-7 of 9 [2002, WEB-DL 1080p] Original");
	let wrong_years = parse("Example Show / S1, 2 / : 1-22 [2010-2011, WEB-DL 1080p] Original");
	let wanted = whole_season(2, 12);

	for release in [too_long, wrong_whole, wrong_years] {
		let found = coverage(&release, &example_layout(), &wanted);

		assert_eq!(found.fit, CoverageFit::Unresolved);
		assert_eq!(found.covered, []);
		assert_eq!(found.uncovered.len(), 12);
		assert!(matches!(
			found.carried,
			Err(Unresolved::InconsistentRange(_))
		));
	}
}

#[test]
fn what_cannot_be_placed_is_said_so() {
	let layout = example_layout();
	let carried_by = |input| carried(&parse(input), &layout).err();

	assert_eq!(
		carried_by("Example.Movie.2019.1080p.BluRay.x264-GRP"),
		Some(Unresolved::NotEpisodic)
	);
	assert_eq!(
		carried_by("Example.Show.2024.03.15.720p.HDTV.x264-GROUP"),
		Some(Unresolved::DailyNumbering)
	);
	assert_eq!(
		carried_by("Example.Show.S07.1080p.BluRay.x265-GROUP"),
		Some(Unresolved::UnknownSeasons(vec![7]))
	);
	assert!(matches!(
		carried_by("Example.Show.S02.1080p.BluRay.x265-GROUP [1990, BDRip 1080p]"),
		Some(Unresolved::YearMismatch(YearCheck::Mismatch { .. }))
	));
}

#[test]
fn specials_and_whole_shows() {
	let special = parse("Example.Show.S00E02.720p.WEB-DL.x264-GRP");
	let everything = parse("Example.Show.COMPLETE.SERIES.720p.WEB-DL.AAC2.0-GRP");
	let one = coverage(&special, &example_layout(), &missing(&[(0, 2)]));
	let all = coverage(&everything, &example_layout(), &missing(&[(1, 1), (4, 14)]));

	assert_eq!(one.fit, CoverageFit::Exact);
	assert_eq!(all.fit, CoverageFit::Superset);
	assert_eq!(all.extra.len(), 42);
	assert_eq!(
		all.carried.map(|carried| carried.basis),
		Ok(Basis::WholeShow)
	);
}

#[test]
fn a_range_across_seasons_covers_nothing_until_it_can_be_placed() {
	let release = parse("Example.Show.S01E08-S02E10.1080p.WEB-DL.x264-GRP");
	let found = coverage(&release, &example_layout(), &missing(&[(1, 8), (2, 10)]));

	assert_eq!(found.fit, CoverageFit::Unresolved);
	assert_eq!(found.covered, []);
	assert_eq!(found.carried, Err(Unresolved::CrossSeasonRange));
}

#[test]
fn a_scene_episode_past_its_season_is_not_moved_by_the_show_count() {
	let layout = SeasonLayout::from_counts(&[10, 10]);
	let release = parse("Example.Show.S02E12.1080p.WEB-DL.x264-GROUP");
	let found = coverage(&release, &layout, &missing(&[(2, 2)]));

	assert_eq!(found.fit, CoverageFit::Unresolved);
	assert_eq!(found.covered, []);
	assert!(matches!(
		found.carried,
		Err(Unresolved::InconsistentRange(_))
	));
}

#[test]
fn a_second_reading_that_changes_the_seasons_needs_the_years() {
	let counts = SeasonLayout::from_counts(&[10, 10, 10]);
	let dated = SeasonLayout::new([
		season(1, 10, 2001, 2001),
		season(2, 10, 2002, 2002),
		season(3, 10, 2003, 2003),
	]);
	// Seasons 2 and 3 hold 20 episodes, so 25 can only be counted from season 1.
	let undated = parse("Example Show / S2, 3 / : 1-25 [WEB-DL 1080p] Original");
	let vouched = parse("Example Show / S2, 3 / : 1-25 [2001-2003, WEB-DL 1080p] Original");
	let guessed = carried(&undated, &counts);
	let unconfirmed = carried(&vouched, &counts);
	let confirmed = carried(&vouched, &dated);

	assert!(matches!(guessed, Err(Unresolved::InconsistentRange(_))));
	assert!(matches!(unconfirmed, Err(Unresolved::InconsistentRange(_))));
	assert_eq!(
		confirmed
			.as_ref()
			.map(|carried| (carried.seasons_differ, carried.year_check)),
		Ok((true, YearCheck::Consistent))
	);
	assert_eq!(
		confirmed
			.ok()
			.and_then(|carried| carried.mapping)
			.map(|mapping| mapping.to_string()),
		Some("S1 to S2 and the first 5 of S3".to_owned())
	);
}

#[test]
fn a_count_does_not_cross_a_season_with_no_episodes_yet() {
	// The show count would reach season 3 only by stepping over a season nothing is known of.
	let layout = SeasonLayout::from_counts(&[8, 0, 8]);
	let release = parse("[Fansubs] Example Show - 09 [1080p].mkv");
	let found = coverage(&release, &layout, &missing(&[(3, 1)]));

	assert_eq!(found.fit, CoverageFit::Unresolved);
	assert_eq!(found.covered, []);
	assert!(matches!(
		found.carried,
		Err(Unresolved::InconsistentRange(mapping))
			if mapping.problems == [RangeProblem::UnknownCount { season: 2, beyond: 1 }]
	));
}

#[test]
fn specials_answer_to_their_declared_whole_and_their_years() {
	let layout = example_layout();
	let carried_by = |input| carried(&parse(input), &layout);
	let fine = carried_by("Example Show / S0 / E1-3 of 3 [2001-2004, WEB-DL 1080p] Original");
	let wrong_whole =
		carried_by("Example Show / S0 / E1-2 of 5 [2001-2004, WEB-DL 1080p] Original");
	let wrong_years = carried_by("Example Show / S0 / E1-3 of 3 [2010, WEB-DL 1080p] Original");

	assert_eq!(
		fine.map(|carried| carried.year_check),
		Ok(YearCheck::Consistent)
	);
	assert!(matches!(
		wrong_whole,
		Err(Unresolved::InconsistentRange(mapping))
			if mapping.problems == [RangeProblem::TotalMismatch { declared: 5 }]
	));
	assert!(matches!(
		wrong_years,
		Err(Unresolved::InconsistentRange(mapping))
			if mapping.problems == [RangeProblem::YearMismatch]
	));
}

#[test]
fn no_reading_leaves_the_listed_seasons_without_the_years() {
	let layout = example_layout();
	// Three seasons are listed, and the count needs the library's fourth.
	let over = parse("Example Show / S1, 2, 3 / : 1-44 [WEB-DL 1080p] Original");
	// Counted from the start of the show these are season 1; the name lists seasons 3 and 4.
	let later = parse("Example Show / S3, 4 / : 5-8 [WEB-DL 1080p] Original");
	// Less than the listed seasons is still inside them.
	let part = parse("Example Show / S1-4 / : 1-20 [WEB-DL 1080p] Original");
	let found = coverage(&over, &layout, &whole_season(4, 14));
	let placed = carried(&later, &layout).map(|carried| carried.episodes().collect::<Vec<_>>());
	let inside = carried(&part, &layout).map(|carried| {
		carried
			.slices
			.iter()
			.map(|slice| (slice.season, slice.first, slice.last))
			.collect::<Vec<_>>()
	});

	assert_eq!(found.fit, CoverageFit::Unresolved);
	assert_eq!(found.covered, []);
	assert!(matches!(
		found.carried,
		Err(Unresolved::InconsistentRange(_))
	));
	assert_eq!(placed, Ok(ids(&[(3, 5), (3, 6), (3, 7), (3, 8)])));
	assert_eq!(inside, Ok(vec![(1, 1, 10), (2, 1, 10)]));
}

#[test]
fn the_premiere_year_does_not_place_a_count_outside_the_listed_seasons() {
	// The seasons aired from 2001 to 2004, one a year.
	let layout = example_layout();
	let carried_by = |input| carried(&parse(input), &layout);
	// Seasons 3 and 4 hold 22 episodes, so 40 can only be counted from season 1.
	let premiere = carried_by("Example Show / S3, 4 / : 1-40 [2001, WEB-DL 1080p] Original");
	let both_ends = carried_by("Example Show / S3, 4 / : 1-40 [2001-2004, WEB-DL 1080p] Original");
	// Counted from the start these land in season 4, three years after the year given.
	let later = carried_by("Example Show / S2, 3 / : 31-44 [2001, WEB-DL 1080p] Original");

	assert!(matches!(premiere, Err(Unresolved::InconsistentRange(_))));
	assert!(matches!(later, Err(Unresolved::InconsistentRange(_))));
	assert_eq!(
		both_ends.map(|carried| (carried.seasons_differ, carried.year_check)),
		Ok((true, YearCheck::Consistent))
	);
}
