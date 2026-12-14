//! Title matching: the alias sources, and the noise guard of `F-S12`.

use super::*;

fn show(id: u32, title: &str, first: u16, last: Option<u16>, seasons: u32) -> Show<u32> {
	Show {
		id,
		title: title.to_owned(),
		years: Some(ShowYears { first, last }),
		last_season: Some(seasons),
	}
}

/// A library of three invented shows. The first has a short, ordinary title on purpose.
fn library() -> AliasTable<u32> {
	let mut table = AliasTable::new();
	table.upsert_show(show(1, "Example Show", 2001, Some(2004), 4));
	table.upsert_show(show(2, "Placeholder Harbour", 2015, None, 3));
	table.upsert_show(show(3, "The Sample Winter", 2010, Some(2012), 2));
	table
}

/// The shows a release came close to, when it matched none.
fn near_misses(table: &AliasTable<u32>, input: &str) -> Vec<(u32, NearMissReason)> {
	match table.match_release(&parse(input)) {
		TitleMatch::NoMatch(misses) => misses.iter().map(|miss| (miss.show, miss.reason)).collect(),
		TitleMatch::Match(_) | TitleMatch::Ambiguous(_) => Vec::new(),
	}
}

fn matched(found: &TitleMatch<u32>) -> Option<(u32, AliasSource)> {
	found
		.matched()
		.map(|candidate| (candidate.show, candidate.source))
}

#[test]
fn near_misses_are_never_matches() {
	let table = library();
	let rows = [
		// Another show whose title contains this one's words.
		(
			"Another.Example.Show.S01E01.720p.HDTV.x264-GRP",
			1,
			NearMissReason::TitleContainsAlias,
		),
		// A spin-off.
		(
			"Example.Show.Junior.S01E01.720p.HDTV.x264-GRP",
			1,
			NearMissReason::TitleContainsAlias,
		),
		// A "making of".
		(
			"The.Making.of.Example.Show.2003.1080p.WEB-DL.x264-GRP",
			1,
			NearMissReason::TitleContainsAlias,
		),
		(
			"Example.Show.Behind.the.Scenes.720p.WEBRip",
			1,
			NearMissReason::TitleContainsAlias,
		),
		// A title that is only a part of the show's.
		(
			"Placeholder.S02E03.1080p.WEB.h264-GRP",
			2,
			NearMissReason::AliasContainsTitle,
		),
		(
			"Winter.S01E01.1080p.WEB.h264-GRP",
			3,
			NearMissReason::AliasContainsTitle,
		),
		// The same title from a year the show did not air in.
		(
			"Example.Show.2019.S01E01.1080p.WEB.h264-GRP",
			1,
			NearMissReason::YearMismatch,
		),
		// The same title with a season the show never had, and no year to vouch for it.
		(
			"Example.Show.S09E01.1080p.WEB.h264-GRP",
			1,
			NearMissReason::SeasonOutOfRange,
		),
		(
			"Пример / Placeholder Harbour Reunion / S1 / E1-6 of 6 [2021, WEB-DL 1080p] Original",
			2,
			NearMissReason::TitleContainsAlias,
		),
	];

	for (input, near, reason) in rows {
		let found = table.match_release(&parse(input));

		assert!(
			matches!(
				&found,
				TitleMatch::NoMatch(misses)
					if misses.iter().map(|miss| (miss.show, miss.reason)).eq([(near, reason)])
			),
			"{input}: {found:?}"
		);
	}
}

#[test]
fn unrelated_titles_match_nothing_and_miss_nothing() {
	let table = library();
	let rows = [
		// The show's words inside longer words are not its words.
		"Examples.Showdown.S01E01.720p.HDTV.x264-GRP",
		"Placeholders.Harbourside.S01E01.720p.HDTV.x264-GRP",
		"Something.Else.Entirely.S01E01.720p.HDTV.x264-GRP",
		"S01E01.720p.HDTV.x264-GRP",
		"",
	];

	for input in rows {
		let found = table.match_release(&parse(input));

		assert_eq!(found, TitleMatch::NoMatch(Vec::new()), "{input}");
	}
}

#[test]
fn the_library_title_matches_through_spelling_noise() {
	let table = library();
	let rows = [
		("Example.Show.S02E05.1080p.WEB-DL.x264-GROUP", 1),
		("the example show s02e05 720p hdtv", 1),
		("EXAMPLE_SHOW_2002_S02_1080p_BluRay_x265-GRP", 1),
		("Placeholder.Harbour.S03E01.2160p.WEB.h265-GRP", 2),
		("Sample Winter, The S01 720p BluRay x264-GRP", 3),
		(
			"Example Show / S1, 2, 3 / : 1-30 [2001-2003, WEB-DL 1080p] Original",
			1,
		),
	];

	for (input, id) in rows {
		let found = table.match_release(&parse(input));

		assert_eq!(
			matched(&found),
			Some((id, AliasSource::Canonical)),
			"{input}"
		);
	}
}

#[test]
fn each_alias_source_matches_and_is_reported() {
	let mut table = library();
	table.add_alias(&2, "Puerto de Prueba", AliasSource::App);
	table.add_alias(&2, "Тестовая Гавань", AliasSource::Owner);
	let grabbed =
		parse("Пробная Зима / The Sample Winter / S1 / E1-9 of 9 [2010, BDRip 1080p] Original");
	let learned = table.learn(&3, &grabbed);
	let from_app =
		table.match_release(&parse("Puerto.de.Prueba.S01E01.SPANISH.720p.HDTV.x264-GRP"));
	let from_owner = table.match_release(&parse(
		"Тестовая гавань / S2 / E1-8 of 8 [2017, WEB-DL 1080p] Original",
	));
	let from_grab =
		table.match_release(&parse("Пробная зима / S2 / : 1-9 [2011, HDTVRip 720p] Dub"));

	assert_eq!(learned, 1);
	assert_eq!(matched(&from_app), Some((2, AliasSource::App)));
	assert_eq!(matched(&from_owner), Some((2, AliasSource::Owner)));
	assert_eq!(matched(&from_grab), Some((3, AliasSource::Learned)));
}

#[test]
fn a_tracker_name_matches_through_any_of_its_titles() {
	let table = library();
	let input = "Неизвестное Название / Placeholder Harbour / S1 / E1-10 of 10 [2015, WEB-DL 1080p] Original";
	let found = table.match_release(&parse(input));

	assert_eq!(
		found,
		TitleMatch::Match(Candidate {
			show: 2,
			alias: "Placeholder Harbour".to_owned(),
			source: AliasSource::Canonical,
			title_index: 1,
			year: YearSanity::Aired,
			season: SeasonSanity::Confirmed,
		})
	);
}

#[test]
fn titles_of_two_shows_in_one_name_are_ambiguous() {
	let table = library();
	let input =
		"Example Show / Placeholder Harbour / S1 / E1-10 of 10 [2015, WEB-DL 1080p] Original";
	let found = table.match_release(&parse(input));

	// The year rules the first show out, so only one is left: not ambiguous after all.
	assert_eq!(matched(&found), Some((2, AliasSource::Canonical)));

	let undated = "Example Show / Placeholder Harbour / S1 / E1-10 of 10";
	let found = table.match_release(&parse(undated));

	assert!(matches!(
		found,
		TitleMatch::Ambiguous(candidates)
			if candidates.iter().map(|candidate| candidate.show).eq([1, 2])
	));
}

#[test]
fn a_remake_needs_its_year() {
	let mut table = library();
	table.upsert_show(show(4, "Example Show (2019)", 2019, None, 2));
	let remake = table.match_release(&parse("Example.Show.2019.S01E01.1080p.WEB.h264-GRP"));
	let original = table.match_release(&parse("Example.Show.2002.S02E01.1080p.WEB.h264-GRP"));
	let undated = table.match_release(&parse("Example.Show.S01E01.1080p.WEB.h264-GRP"));

	assert_eq!(
		remake
			.matched()
			.map(|candidate| (candidate.show, candidate.year)),
		Some((4, YearSanity::Named))
	);
	assert_eq!(
		original
			.matched()
			.map(|candidate| (candidate.show, candidate.year)),
		Some((1, YearSanity::Aired))
	);
	// With no year the release cannot be the show whose title demands one.
	assert_eq!(
		undated
			.matched()
			.map(|candidate| (candidate.show, candidate.year)),
		Some((1, YearSanity::Unknown))
	);
}

#[test]
fn a_year_in_the_title_does_not_answer_for_the_years_beside_it() {
	let mut table = library();
	table.upsert_show(show(5, "Sample Meadow (2018)", 2018, Some(2019), 2));
	let near = |input| match table.match_release(&parse(input)) {
		TitleMatch::NoMatch(misses) => misses.iter().map(|miss| (miss.show, miss.reason)).collect(),
		TitleMatch::Match(_) | TitleMatch::Ambiguous(_) => Vec::new(),
	};
	let aired = table.match_release(&parse(
		"Sample Meadow (2018) / S2 / E1-8 of 8 [2019, WEB-DL 1080p] Original",
	));
	// The title names the show, but the episodes are from six years after it ended.
	let after_the_end = near("Sample Meadow (2018) / S1 / E1-8 of 8 [2025, WEB-DL 1080p] Original");
	// The title names the show, and nothing says when a season it never had aired.
	let unknown_season = near("Sample Meadow (2018) / S5 / E1-8 of 8");

	assert_eq!(
		aired
			.matched()
			.map(|candidate| (candidate.show, candidate.year)),
		Some((5, YearSanity::Named))
	);
	assert_eq!(after_the_end, [(5, NearMissReason::YearMismatch)]);
	assert_eq!(unknown_season, [(5, NearMissReason::SeasonOutOfRange)]);
}

#[test]
fn a_grab_cannot_teach_a_title_another_show_owns() {
	let mut table = library();
	table.add_alias(&2, "Test Harbour", AliasSource::Owner);
	table.upsert_show(show(6, "Unrelated Meadow", 2014, None, 3));
	// An approved grab of show 6 whose name also carries show 2's alias, with a year.
	let grabbed = parse(
		"Test Harbour (2016) / Unrelated Meadow / S1 / E1-8 of 8 [2016, WEB-DL 1080p] Original",
	);
	let learned = table.learn(&6, &grabbed);
	let found = table.match_release(&parse(
		"Test Harbour (2016) / S2 / E1-8 of 8 [2016, WEB-DL 1080p] Original",
	));

	assert_eq!(learned, 0);
	assert_eq!(table.aliases(&6).len(), 1);
	assert_eq!(matched(&found), Some((2, AliasSource::Owner)));
}

#[test]
fn a_title_given_after_it_was_learned_goes_to_the_show_it_was_given_to() {
	let mut table = library();
	let grabbed = parse(
		"Пробная Гавань / Placeholder Harbour / S1 / E1-10 of 10 [2015, WEB-DL 1080p] Original",
	);
	let learned = table.learn(&2, &grabbed);
	let before = table.match_release(&parse(
		"Пробная Гавань / S1 / E1-6 of 6 [2017, WEB-DL 1080p] Dub",
	));
	table.upsert_show(show(7, "Пробная Гавань", 2016, None, 1));
	let after = table.match_release(&parse(
		"Пробная Гавань / S1 / E1-6 of 6 [2017, WEB-DL 1080p] Dub",
	));

	assert_eq!(learned, 1);
	assert_eq!(matched(&before), Some((2, AliasSource::Learned)));
	assert_eq!(matched(&after), Some((7, AliasSource::Canonical)));
}

#[test]
fn a_scene_year_names_the_show_and_cannot_speak_for_a_season() {
	let table = library();
	let near = |input| match table.match_release(&parse(input)) {
		TitleMatch::NoMatch(misses) => misses.iter().map(|miss| (miss.show, miss.reason)).collect(),
		TitleMatch::Match(_) | TitleMatch::Ambiguous(_) => Vec::new(),
	};
	// The show has three seasons so far. The year is inside its run in both names.
	let scene = near("Placeholder.Harbour.2016.S04E01.1080p.WEB.h264-GRP");
	let known_season =
		table.match_release(&parse("Placeholder.Harbour.2016.S02E01.1080p.WEB.h264-GRP"));
	// A tracker's block says when these episodes aired: a season the library has yet to list.
	let tracker = table.match_release(&parse(
		"Placeholder Harbour / S4 / E1-8 of 8 [2024, WEB-DL 1080p] Original",
	));

	assert_eq!(scene, [(2, NearMissReason::SeasonOutOfRange)]);
	assert_eq!(
		known_season
			.matched()
			.map(|candidate| (candidate.show, candidate.year, candidate.season)),
		Some((2, YearSanity::Aired, SeasonSanity::Confirmed))
	);
	assert_eq!(
		tracker
			.matched()
			.map(|candidate| (candidate.show, candidate.year, candidate.season)),
		Some((2, YearSanity::Aired, SeasonSanity::Unknown))
	);
}

#[test]
fn a_learned_title_the_owner_then_gives_is_the_owners() {
	let mut table = library();
	let grabbed = parse(
		"Пробная Гавань / Placeholder Harbour / S1 / E1-10 of 10 [2015, WEB-DL 1080p] Original",
	);
	let learned = table.learn(&2, &grabbed);
	let given = table.add_alias(&2, "Пробная гавань", AliasSource::Owner);
	let again = table.add_alias(&2, "Пробная гавань", AliasSource::Owner);
	let sources: Vec<AliasSource> = table.aliases(&2).iter().map(|alias| alias.source).collect();
	table.upsert_show(show(7, "Пробная Гавань", 2016, None, 1));
	let found = table.match_release(&parse(
		"Пробная Гавань / S1 / E1-6 of 6 [2017, WEB-DL 1080p] Dub",
	));

	assert_eq!(learned, 1);
	assert!(given);
	assert!(!again);
	assert_eq!(sources, [AliasSource::Canonical, AliasSource::Owner]);
	// Both shows were given the title, so neither is picked for the other.
	assert!(matches!(
		found,
		TitleMatch::Ambiguous(candidates)
			if candidates
				.iter()
				.map(|candidate| (candidate.show, candidate.source))
				.eq([(2, AliasSource::Owner), (7, AliasSource::Canonical)])
	));
}

#[test]
fn a_scene_year_has_to_be_the_year_a_dated_alias_names() {
	let mut table = library();
	table.upsert_show(show(5, "Sample Meadow (2018)", 2018, Some(2021), 3));
	let named = table.match_release(&parse("Sample.Meadow.2018.S02E01.1080p.WEB.h264-GRP"));
	// 2020 is inside the show's run, and it is still not the year the title names.
	let another = near_misses(&table, "Sample.Meadow.2020.S02E01.1080p.WEB.h264-GRP");

	assert_eq!(
		named
			.matched()
			.map(|candidate| (candidate.show, candidate.year)),
		Some((5, YearSanity::Named))
	);
	assert_eq!(another, [(5, NearMissReason::YearMismatch)]);
}

#[test]
fn a_year_cannot_vouch_for_a_season_of_a_show_that_ended() {
	let table = library();
	let seasons = |input| {
		table
			.match_release(&parse(input))
			.matched()
			.map(|candidate| (candidate.show, candidate.season))
	};
	// This show ended in 2012 with two seasons: a third is not one the library has yet to list.
	let never_made = near_misses(
		&table,
		"The Sample Winter / S3 / E1-8 of 8 [2012, WEB-DL 1080p] Original",
	);
	let last = seasons("The Sample Winter / S2 / E1-8 of 8 [2012, WEB-DL 1080p] Original");
	// This one is still running with three.
	let not_listed_yet =
		seasons("Placeholder Harbour / S4 / E1-8 of 8 [2024, WEB-DL 1080p] Original");

	assert_eq!(never_made, [(3, NearMissReason::SeasonOutOfRange)]);
	assert_eq!(last, Some((3, SeasonSanity::Confirmed)));
	assert_eq!(not_listed_yet, Some((2, SeasonSanity::Unknown)));
}
