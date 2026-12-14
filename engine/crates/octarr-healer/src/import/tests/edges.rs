//! Edge cases: downloads built to break one rule each.

use std::time::{Duration, Instant};

use super::*;

const PACK: &str = "Example.Show.S01.1080p.WEB-DL.x264-GROUP";

fn first(episodes: usize) -> Vec<TargetEpisode> {
	season_one().into_iter().take(episodes).collect()
}

fn at_root(path: &str, episodes: &[u64]) -> ArrCandidate {
	ArrCandidate {
		path: format!("/downloads/complete/Pack/{path}"),
		..candidate(path, episodes, &[])
	}
}

#[test]
fn a_cross_season_file_never_imports_as_one_episode_by_itself() {
	let mut episodes = season_one();
	episodes.push(episode(2, 1, "First Light"));
	let input = input(
		PACK,
		vec![file("Pack/08-Last Harbour/Example.Show.S01E08-S02E01.mkv")],
		episodes,
	);

	let plan = plan(&input);

	assert_eq!(
		rows(&plan),
		[(
			"Pack/08-Last Harbour/Example.Show.S01E08-S02E01.mkv",
			vec![108],
			Tier::Folder
		)]
	);
	assert_eq!(
		plan.rows.first().map(|row| row.confidence),
		Some(Confidence::Low)
	);
	assert_eq!(
		plan.rows.first().map(|row| row.announces_more_episodes),
		Some(true)
	);
	assert_eq!(plan.verdict.class(), ActionClass::A3);
}

#[test]
fn a_single_episode_arr_reading_of_a_multi_episode_name_needs_approval() {
	let mut input = input(
		PACK,
		vec![file("Pack/Example.Show.S01E07E08.mkv")],
		first(8),
	);
	input.candidates = vec![candidate("Pack/Example.Show.S01E07E08.mkv", &[107], &[])];

	let plan = plan(&input);

	assert_eq!(
		plan.rows.first().map(|row| row.confidence),
		Some(Confidence::Low)
	);
	assert_eq!(plan.verdict.class(), ActionClass::A3);
}

#[test]
fn a_full_size_file_named_sample_that_the_arr_rules_a_sample_is_truncated() {
	let mut input = input(
		PACK,
		vec![
			file("Pack/Example.Show.S01E01.mkv"),
			sized("Pack/Example.Show.S01E02.sample.mkv", 600_000_000),
		],
		first(2),
	);
	input.candidates = vec![candidate(
		"Pack/Example.Show.S01E02.sample.mkv",
		&[102],
		&["Sample"],
	)];

	let plan = plan(&input);

	assert_eq!(
		plan.truncated,
		[Truncated {
			path: "Pack/Example.Show.S01E02.sample.mkv".to_owned(),
			episode_ids: vec![102],
			sign: TruncationSign::ArrSample,
		}]
	);
	assert_eq!(plan.verdict, Verdict::Automatic);
	assert_eq!(plan.episodes_to_search(), [102]);
}

#[test]
fn a_named_sample_with_no_sign_of_truncation_stays_a_sample() {
	let mut whole = sized("Pack/Example.Show.S01E02.sample.mkv", 600_000_000);
	whole.media = Some(MediaFacts {
		duration_seconds: Some(44 * 60),
		..MediaFacts::default()
	});
	let input = input(
		PACK,
		vec![file("Pack/Example.Show.S01E01.mkv"), whole],
		first(1),
	);

	let plan = plan(&input);

	assert_eq!(
		plan.excluded,
		[Excluded {
			path: "Pack/Example.Show.S01E02.sample.mkv".to_owned(),
			reason: Exclusion::Sample(SampleSign::Name),
		}]
	);
	assert_eq!(plan.verdict, Verdict::Automatic);
}

#[test]
fn a_truncated_copy_beside_a_healthy_one_is_not_searched_again() {
	let mut input = input(
		PACK,
		vec![
			file("Pack/a/Example.Show.S01E01.mkv"),
			sized("Pack/b/Example.Show.S01E01.mkv", 700_000_000),
		],
		first(1),
	);
	input.candidates = vec![ArrCandidate {
		path: "/downloads/complete/Pack/b/Example.Show.S01E01.mkv".to_owned(),
		..candidate("unused", &[101], &["Sample"])
	}];

	let plan = plan(&input);

	assert_eq!(plan.rows.len(), 1);
	assert_eq!(plan.truncated.len(), 1);
	assert_eq!(plan.episodes_to_search(), Vec::<u64>::new());
	assert_eq!(plan.verdict, Verdict::Automatic);
}

#[test]
fn a_candidate_for_a_nested_file_does_not_leak_to_a_shorter_path() {
	let mut input = input(PACK, vec![file("Ep.mkv"), file("disc/Ep.mkv")], first(2));
	input.candidates = vec![at_root("disc/Ep.mkv", &[102])];

	let plan = plan(&input);

	let arr_rows: Vec<&str> = plan
		.rows
		.iter()
		.filter(|row| row.tier == Tier::ArrParsed)
		.map(|row| row.path.as_str())
		.collect();
	assert_eq!(arr_rows, ["disc/Ep.mkv"]);
	assert!(plan.rows.iter().all(|row| !row.conflict));
}

#[test]
fn a_candidate_at_the_download_root_wins_over_a_suffix() {
	let mut input = input(PACK, vec![file("Ep.mkv"), file("disc/Ep.mkv")], first(2));
	input.candidates = vec![at_root("disc/Ep.mkv", &[102]), at_root("Ep.mkv", &[101])];

	let plan = plan(&input);

	assert_eq!(
		rows(&plan),
		[
			("disc/Ep.mkv", vec![102], Tier::ArrParsed),
			("Ep.mkv", vec![101], Tier::ArrParsed),
		]
	);
	assert_eq!(plan.verdict, Verdict::Automatic);
}

#[test]
fn a_sibling_the_arr_could_not_parse_lends_no_quality() {
	let mut input = input(
		PACK,
		vec![
			file("Pack/Example.Show.S01E01.mkv"),
			file("Pack/Example.Show.S01E02.mkv"),
		],
		first(2),
	);
	let mut unparsed = candidate(
		"Pack/Example.Show.S01E01.mkv",
		&[101],
		&["Unable to parse file"],
	);
	unparsed.quality = Some(WEB_720);
	unparsed.languages = vec![crate::titles::Language::English];
	input.candidates = vec![unparsed];

	let plan = plan(&input);

	let second = plan.rows.get(1);
	assert_eq!(
		second.map(|row| row.quality_from),
		Some(Provenance::ReleaseTitle)
	);
	assert_eq!(second.map(|row| row.quality), Some(Some(WEB_1080)));
	assert_eq!(
		second.map(|row| row.languages_from),
		Some(Provenance::Unknown)
	);
}

#[test]
fn an_exhausted_fuzzy_budget_leaves_files_for_the_owner() {
	let input = input(
		PACK,
		vec![
			file("Pack/The Lantern Keeper Return.mkv"),
			file("Pack/Quiet Engine.mkv"),
		],
		first(8),
	);

	let plan = super::super::plan::plan_with_budget(&input, 1);

	assert_eq!(
		plan.unmapped
			.iter()
			.map(|unmapped| &unmapped.reason)
			.collect::<Vec<_>>(),
		[&UnmappedReason::WorkLimit, &UnmappedReason::WorkLimit]
	);
	assert_eq!(plan.verdict, approval(&[ApprovalReason::UnmappedVideo]));
}

#[test]
fn a_runtime_two_episodes_share_places_nothing() {
	let mut episodes = first(3);
	for (episode, minutes) in episodes.iter_mut().zip([30, 30, 61]) {
		episode.runtime_minutes = Some(minutes);
	}
	let mut short = file("Pack/zz-unnamed.mkv");
	short.media = Some(MediaFacts {
		duration_seconds: Some(30 * 60),
		..MediaFacts::default()
	});
	let input = input(
		PACK,
		vec![short, file("Pack/Example.Show.S01E03.mkv")],
		episodes,
	);

	let plan = plan(&input);

	assert_eq!(plan.rows.len(), 1);
	assert_eq!(
		plan.unmapped.first().map(|unmapped| &unmapped.reason),
		Some(&UnmappedReason::NoReading)
	);
}

#[test]
fn a_huge_season_count_is_never_walked_episode_by_episode() {
	let mut input = input(
		PACK,
		vec![file("Pack/Example.Show.S01E01.mkv"), file("Pack/zz.mkv")],
		first(2),
	);
	input.release.layout = SeasonLayout::from_counts(&[u32::MAX]);

	let started = Instant::now();
	let plan = plan(&input);

	assert!(started.elapsed() < Duration::from_secs(2));
	assert_eq!(
		rows(&plan),
		[
			("Pack/Example.Show.S01E01.mkv", vec![101], Tier::Numbers),
			("Pack/zz.mkv", vec![102], Tier::OrderOrRuntime),
		]
	);
	assert_eq!(plan.uncovered, Vec::<u64>::new());
}

#[test]
fn a_long_range_outside_the_library_is_reported_in_short() {
	let mut input = input(
		"Example Show / S1 / : 1-9999 [2001, WEB-DL 1080p]",
		vec![file("Pack/Example.Show.S01E01-E9999.mkv")],
		first(2),
	);
	input.release.layout = SeasonLayout::from_counts(&[u32::MAX]);

	let started = Instant::now();
	let plan = plan(&input);

	assert!(started.elapsed() < Duration::from_secs(2));
	let Some(UnmappedReason::NotInLibrary { episodes }) =
		plan.unmapped.first().map(|unmapped| &unmapped.reason)
	else {
		panic!(
			"expected a file outside the library, got {:?}",
			plan.unmapped
		);
	};
	assert_eq!(episodes.first(), Some(&EpisodeId::new(1, 3)));
	assert_eq!(episodes.len(), 16);
}

#[test]
fn an_iso_hinted_as_video_is_still_a_disc_image() {
	let mut image = sized("Pack/Example.Show.S01E01.iso", 4 * GIB);
	image.hint = Some(ContentHint::Video);
	let input = input(PACK, vec![image], first(1));

	let plan = plan(&input);

	assert_eq!(
		plan.verdict,
		Verdict::Escalate(EscalateReason::DiscImageOnly)
	);
	assert_eq!(plan.disc_images, ["Pack/Example.Show.S01E01.iso"]);
}

#[test]
fn long_titles_that_share_a_prefix_keep_their_identity() {
	let stem = "Longword".repeat(40);
	let episodes = vec![
		episode(1, 1, &format!("{stem} Alpha")),
		episode(1, 2, &format!("{stem} Beta")),
	];
	let input = input(
		PACK,
		vec![file(&format!("Pack/QX1-{stem} Beta.mkv"))],
		episodes,
	);

	let plan = plan(&input);

	assert_eq!(
		plan.rows
			.iter()
			.map(|row| (row.episode_ids.clone(), row.tier))
			.collect::<Vec<_>>(),
		[(vec![102], Tier::EpisodeTitle)]
	);
}

#[test]
fn a_guess_beside_a_truncated_copy_does_not_cancel_the_search() {
	let mut input = input(
		PACK,
		vec![
			sized("Pack/Example.Show.S01E01.mkv", 700_000_000),
			file("Pack/Copper Tid.mkv"),
		],
		first(1),
	);
	input.candidates = vec![candidate(
		"Pack/Example.Show.S01E01.mkv",
		&[101],
		&["Sample"],
	)];

	let plan = plan(&input);

	assert_eq!(
		rows(&plan),
		[("Pack/Copper Tid.mkv", vec![101], Tier::FuzzyTitle)]
	);
	assert_eq!(plan.truncated.len(), 1);
	assert_eq!(plan.episodes_to_search(), [101]);
}

#[test]
fn colliding_candidates_do_not_decide_the_download_root() {
	let at = |path: &str, episodes: &[u64]| ArrCandidate {
		path: path.to_owned(),
		..candidate("unused", episodes, &[])
	};
	let mut input = input(
		PACK,
		vec![file("Ep.mkv"), file("disc/Ep.mkv"), file("Other.mkv")],
		first(3),
	);
	input.candidates = vec![
		at("/good/disc/Ep.mkv", &[102]),
		at("/good/Other.mkv", &[103]),
		at("/good/disc/Other.mkv", &[101]),
		at("/good/disc/Other.mkv", &[101]),
	];

	let plan = plan(&input);

	let arr_rows: Vec<(&str, Vec<u64>)> = plan
		.rows
		.iter()
		.filter(|row| row.tier == Tier::ArrParsed)
		.map(|row| (row.path.as_str(), row.episode_ids.clone()))
		.collect();
	assert_eq!(
		arr_rows,
		[("disc/Ep.mkv", vec![102]), ("Other.mkv", vec![103])]
	);
}

#[test]
fn a_whole_named_sample_does_not_hold_back_the_real_file() {
	let mut whole = sized("Pack/Example.Show.S01E01.sample.mkv", 600_000_000);
	whole.media = Some(MediaFacts {
		duration_seconds: Some(44 * 60),
		..MediaFacts::default()
	});
	let input = input(PACK, vec![whole, file("Pack/zz.mkv")], first(1));

	let plan = plan(&input);

	assert_eq!(
		rows(&plan),
		[("Pack/zz.mkv", vec![101], Tier::OrderOrRuntime)]
	);
}

#[test]
fn a_named_sample_lends_no_quality_to_its_siblings() {
	let mut whole = sized("Pack/Example.Show.S01E01.sample.mkv", 600_000_000);
	whole.media = Some(MediaFacts {
		duration_seconds: Some(44 * 60),
		..MediaFacts::default()
	});
	let mut input = input(
		PACK,
		vec![whole, file("Pack/Example.Show.S01E02.mkv")],
		first(2),
	);
	let mut sampled = candidate("Pack/Example.Show.S01E01.sample.mkv", &[101], &[]);
	sampled.quality = Some(WEB_720);
	input.candidates = vec![sampled];

	let plan = plan(&input);

	assert_eq!(
		plan.rows
			.iter()
			.map(|row| (row.path.as_str(), row.quality_from))
			.collect::<Vec<_>>(),
		[("Pack/Example.Show.S01E02.mkv", Provenance::ReleaseTitle)]
	);
}

#[test]
fn a_disc_image_beside_a_whole_named_sample_goes_to_the_owner() {
	let mut whole = sized("Pack/Example.Show.S01E01.sample.mkv", 600_000_000);
	whole.media = Some(MediaFacts {
		duration_seconds: Some(44 * 60),
		..MediaFacts::default()
	});
	let input = input(
		PACK,
		vec![sized("Pack/Disc.iso", 40 * GIB), whole],
		first(1),
	);

	let plan = plan(&input);

	assert_eq!(
		plan.verdict,
		Verdict::Escalate(EscalateReason::DiscImageOnly)
	);
}

#[test]
fn a_fuzzy_budget_spent_to_the_last_step_still_counts() {
	let input = input(PACK, vec![file("Pack/Copper Tid.mkv")], first(1));

	// Comparing "coppertid" with "coppertide" takes 30 steps: 10 rows of a band 3 wide.
	let plan = super::super::plan::plan_with_budget(&input, 30);

	assert_eq!(
		rows(&plan),
		[("Pack/Copper Tid.mkv", vec![101], Tier::FuzzyTitle)]
	);
}

#[test]
fn files_after_the_fuzzy_budget_is_spent_are_not_scanned() {
	let input = input(
		PACK,
		vec![file("Pack/Copper Tid.mkv"), file("Pack/zz.mkv")],
		first(1),
	);

	// The first file spends all 30 steps. The second would need none, as no title is near its
	// length, but it is not compared at all once nothing is left.
	let plan = super::super::plan::plan_with_budget(&input, 30);

	assert_eq!(
		rows(&plan),
		[("Pack/Copper Tid.mkv", vec![101], Tier::FuzzyTitle)]
	);
	assert_eq!(
		plan.unmapped,
		[Unmapped {
			path: "Pack/zz.mkv".to_owned(),
			reason: UnmappedReason::WorkLimit,
		}]
	);
}
