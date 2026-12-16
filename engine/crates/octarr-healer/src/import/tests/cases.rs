//! One download per test, mapped end to end.

use super::*;

const PACK: &str = "Example.Show.S01.1080p.WEB-DL.x264-GROUP";

fn first(episodes: usize) -> Vec<TargetEpisode> {
	season_one().into_iter().take(episodes).collect()
}

#[test]
fn tier_1_takes_what_the_arr_read() {
	let mut input = input(
		PACK,
		vec![file("Pack/one.mkv"), file("Pack/two.mkv")],
		first(2),
	);
	input.candidates = vec![
		candidate("Pack/one.mkv", &[101], &[]),
		candidate(
			"Pack/two.mkv",
			&[102],
			&["Episode matched by ID, not by name"],
		),
	];

	let plan = plan(&input);

	assert_eq!(plan.verdict, Verdict::Automatic);
	assert_eq!(
		rows(&plan),
		[
			("Pack/one.mkv", vec![101], Tier::ArrParsed),
			("Pack/two.mkv", vec![102], Tier::ArrParsed),
		]
	);
	assert_eq!(
		plan.rows.get(1).map(|row| row.reason),
		Some(MatchReason::Arr(ArrMatch::MatchedById))
	);
	assert!(plan.causes.contains(&Cause::ArrMatchedById));
}

#[test]
fn tier_1_steps_aside_when_the_arr_could_not_parse() {
	let mut input = input(PACK, vec![file("Pack/Example.Show.S01E02.mkv")], first(2));
	input.candidates = vec![candidate(
		"Pack/Example.Show.S01E02.mkv",
		&[101],
		&["Unable to parse file"],
	)];

	let plan = plan(&input);

	assert_eq!(
		rows(&plan),
		[("Pack/Example.Show.S01E02.mkv", vec![102], Tier::Numbers)]
	);
	assert!(plan.causes.contains(&Cause::UnparsedNames));
}

#[test]
fn tier_2_reads_scene_and_cross_numbers() {
	let input = input(
		PACK,
		vec![
			file("Pack/Example.Show.S01E01.1080p.WEB-DL.mkv"),
			file("Pack/Example Show - 1x02.mkv"),
			file("Pack/Example.Show.E03.mkv"),
		],
		first(3),
	);

	let plan = plan(&input);

	assert_eq!(plan.verdict, Verdict::Automatic);
	assert_eq!(
		rows(&plan),
		[
			("Pack/Example Show - 1x02.mkv", vec![102], Tier::Numbers),
			("Pack/Example.Show.E03.mkv", vec![103], Tier::Numbers),
			(
				"Pack/Example.Show.S01E01.1080p.WEB-DL.mkv",
				vec![101],
				Tier::Numbers
			),
		]
	);
}

#[test]
fn tier_2_maps_a_multi_episode_file_to_every_episode() {
	let input = input(
		PACK,
		vec![
			file("Pack/Example.Show.S01E01E02.mkv"),
			file("Pack/Example.Show.S01E03-E04.mkv"),
		],
		first(4),
	);

	let plan = plan(&input);

	assert_eq!(plan.verdict, Verdict::Automatic);
	assert_eq!(
		rows(&plan),
		[
			(
				"Pack/Example.Show.S01E01E02.mkv",
				vec![101, 102],
				Tier::Numbers
			),
			(
				"Pack/Example.Show.S01E03-E04.mkv",
				vec![103, 104],
				Tier::Numbers
			),
		]
	);
	assert!(plan.causes.contains(&Cause::MultiEpisode));
}

#[test]
fn a_multi_episode_file_over_a_kept_episode_needs_approval() {
	let mut episodes = first(2);
	if let Some(kept) = episodes.first_mut() {
		*kept = with_file(kept.clone(), BLURAY_1080, false);
	}
	let input = input(
		PACK,
		vec![file("Pack/Example.Show.S01E01E02.mkv")],
		episodes,
	);

	let plan = plan(&input);

	assert_eq!(plan.rows, []);
	assert_eq!(
		plan.unmapped.first().map(|unmapped| &unmapped.reason),
		Some(&UnmappedReason::PartlyUnwanted {
			wanted: vec![102],
			unwanted: vec![101],
		})
	);
	assert_eq!(plan.verdict, approval(&[ApprovalReason::UnmappedVideo]));
}

#[test]
fn tier_2_places_a_tracker_count_across_seasons() {
	let mut episodes = first(3);
	episodes.extend([
		episode(2, 1, "Second One"),
		episode(2, 2, "Second Two"),
		episode(2, 3, "Second Three"),
	]);
	let input = input(
		"Example Show / Пример Шоу / S1-2 / : 1-6 [2001-2002, WEB-DL 1080p]",
		vec![
			file("Pack/Example.Show.E04.mkv"),
			file("Pack/Example.Show.E06.mkv"),
		],
		episodes,
	);

	let plan = plan(&input);

	assert_eq!(
		rows(&plan),
		[
			("Pack/Example.Show.E04.mkv", vec![201], Tier::Numbers),
			("Pack/Example.Show.E06.mkv", vec![203], Tier::Numbers),
		]
	);
	assert!(plan.causes.contains(&Cause::TrackerPack));
	assert!(plan.causes.contains(&Cause::IncompletePack));
}

#[test]
fn tier_3_follows_titles_over_production_codes_in_another_order() {
	let input = input(
		PACK,
		vec![
			file("Pack/1QRS01-Lantern Night.mkv"),
			file("Pack/1QRS02-Copper Tide.mkv"),
			file("Pack/1QRS03-Quiet Engines.mkv"),
			file("Pack/1QRS04-The Glass Orchard.mkv"),
		],
		first(4),
	);

	let plan = plan(&input);

	assert_eq!(plan.verdict, Verdict::Automatic);
	assert_eq!(
		rows(&plan),
		[
			(
				"Pack/1QRS01-Lantern Night.mkv",
				vec![102],
				Tier::EpisodeTitle
			),
			("Pack/1QRS02-Copper Tide.mkv", vec![101], Tier::EpisodeTitle),
			(
				"Pack/1QRS03-Quiet Engines.mkv",
				vec![104],
				Tier::EpisodeTitle
			),
			(
				"Pack/1QRS04-The Glass Orchard.mkv",
				vec![103],
				Tier::EpisodeTitle
			),
		]
	);
	assert!(plan.causes.contains(&Cause::UnparsedNames));
}

#[test]
fn tier_3_reads_past_the_series_title() {
	let input = input(
		PACK,
		vec![file("Pack/Example Show - Northbound.mkv")],
		first(6),
	);

	let plan = plan(&input);

	assert_eq!(
		rows(&plan),
		[(
			"Pack/Example Show - Northbound.mkv",
			vec![106],
			Tier::EpisodeTitle
		)]
	);
}

#[test]
fn numbers_and_a_title_that_disagree_are_not_guessed() {
	let input = input(
		PACK,
		vec![file("Pack/Example.Show.S01E01.Lantern.Night.mkv")],
		first(2),
	);

	let plan = plan(&input);

	assert_eq!(plan.rows, []);
	assert_eq!(
		plan.unmapped.first().map(|unmapped| &unmapped.reason),
		Some(&UnmappedReason::Ambiguous {
			episode_ids: vec![101, 102],
		})
	);
	assert_eq!(plan.verdict, approval(&[ApprovalReason::UnmappedVideo]));
}

#[test]
fn a_title_two_episodes_share_is_not_guessed() {
	let mut episodes = first(2);
	episodes.push(episode(1, 3, "Copper Tide"));
	let input = input(PACK, vec![file("Pack/XQ7-Copper Tide.mkv")], episodes);

	let plan = plan(&input);

	assert_eq!(plan.rows, []);
	assert_eq!(
		plan.unmapped.first().map(|unmapped| &unmapped.reason),
		Some(&UnmappedReason::Ambiguous {
			episode_ids: vec![101, 103],
		})
	);
}

#[test]
fn tier_4_maps_disc_folders_by_index_and_title() {
	let input = input(
		PACK,
		vec![
			sized("Pack/01-Copper Tide/BDMV/STREAM/00000.m2ts", 200_000_000),
			sized("Pack/01-Copper Tide/BDMV/STREAM/00001.m2ts", 9 * GIB),
			sized("Pack/01-Copper Tide/BDMV/index.bdmv", 1_000),
			sized("Pack/02-Lantern Night/BDMV/STREAM/00003.m2ts", 8 * GIB),
			sized("Pack/02-Lantern Night/BDMV/STREAM/00004.m2ts", 50_000_000),
		],
		first(2),
	);

	let plan = plan(&input);

	assert_eq!(plan.verdict, Verdict::Automatic);
	assert_eq!(
		rows(&plan),
		[
			(
				"Pack/01-Copper Tide/BDMV/STREAM/00001.m2ts",
				vec![101],
				Tier::Folder
			),
			(
				"Pack/02-Lantern Night/BDMV/STREAM/00003.m2ts",
				vec![102],
				Tier::Folder
			),
		]
	);
	let secondary: Vec<&str> = plan
		.excluded
		.iter()
		.filter(|excluded| excluded.reason == Exclusion::SecondaryDiscStream)
		.map(|excluded| excluded.path.as_str())
		.collect();
	assert_eq!(
		secondary,
		[
			"Pack/01-Copper Tide/BDMV/STREAM/00000.m2ts",
			"Pack/02-Lantern Night/BDMV/STREAM/00004.m2ts",
		]
	);
	assert!(plan.causes.contains(&Cause::DiscStructure));
}

#[test]
fn tier_4_with_an_index_that_disagrees_needs_approval() {
	let input = input(
		PACK,
		vec![file("Pack/05-Copper Tide/BDMV/STREAM/00001.m2ts")],
		first(2),
	);

	let plan = plan(&input);

	assert_eq!(
		rows(&plan),
		[(
			"Pack/05-Copper Tide/BDMV/STREAM/00001.m2ts",
			vec![101],
			Tier::Folder
		)]
	);
	assert_eq!(
		plan.rows.first().map(|row| row.confidence),
		Some(Confidence::Low)
	);
	assert_eq!(plan.verdict, approval(&[ApprovalReason::WeakTier]));
}

#[test]
fn disc_images_go_to_the_owner() {
	let only = input(PACK, vec![sized("Pack/Disc1.iso", 40 * GIB)], first(2));
	let mixed = input(
		PACK,
		vec![
			sized("Pack/Disc1.iso", 40 * GIB),
			file("Pack/Example.Show.S01E02.mkv"),
		],
		first(2),
	);
	let dvd = input(
		PACK,
		vec![
			sized("Pack/VIDEO_TS/VTS_01_1.VOB", GIB),
			sized("Pack/VIDEO_TS/VTS_01_0.IFO", 10_000),
		],
		first(2),
	);

	let only = plan(&only);
	let mixed = plan(&mixed);
	let dvd = plan(&dvd);

	assert_eq!(
		only.verdict,
		Verdict::Escalate(EscalateReason::DiscImageOnly)
	);
	assert_eq!(only.disc_images, ["Pack/Disc1.iso"]);
	assert_eq!(mixed.verdict, approval(&[ApprovalReason::DiscImage]));
	assert_eq!(mixed.rows.len(), 1);
	assert_eq!(
		dvd.verdict,
		Verdict::Escalate(EscalateReason::DiscImageOnly)
	);
	assert_eq!(dvd.disc_images, ["Pack/VIDEO_TS"]);
}

#[test]
fn archives_without_video_are_blocklisted() {
	let input = input(
		PACK,
		vec![
			sized("Pack/example.show.s01.rar", 50_000_000),
			sized("Pack/example.show.s01.r00", 50_000_000),
			sized("Pack/example.show.s01.r01", 50_000_000),
			sized("Pack/Sample/example.show.s01.sample.mkv", 20_000_000),
			sized("Pack/example.show.s01.nfo", 2_000),
		],
		first(2),
	);

	let plan = plan(&input);

	assert_eq!(plan.verdict, Verdict::ArchiveOnly);
	assert_eq!(plan.verdict.class(), ActionClass::A2);
	assert_eq!(plan.archives.len(), 3);
	assert!(plan.causes.contains(&Cause::ArchiveOnly));
}

#[test]
fn nothing_at_all_escalates() {
	let input = input(PACK, vec![sized("Pack/readme.txt", 10)], first(2));

	assert_eq!(
		plan(&input).verdict,
		Verdict::Escalate(EscalateReason::NoVideo)
	);
}

#[test]
fn samples_extras_and_other_files_are_left_out() {
	let mut hinted = file("Pack/clip.mkv");
	hinted.hint = Some(ContentHint::Sample);
	let input = input(
		PACK,
		vec![
			file("Pack/Example.Show.S01E01.mkv"),
			file("Pack/Example.Show.S01E02.mkv"),
			sized("Pack/Example.Show.S01E03.mkv", GIB / 10),
			sized("Pack/grp-sample.mkv", 900_000_000),
			file("Pack/Featurettes/Making Of.mkv"),
			file("Pack/Example Show-trailer.mkv"),
			hinted,
			sized("Pack/Example.Show.S01E01.en.srt", 40_000),
			sized("Pack/cover.jpg", 40_000),
		],
		first(3),
	);

	let plan = plan(&input);

	let excluded: Vec<(&str, Exclusion)> = plan
		.excluded
		.iter()
		.map(|excluded| (excluded.path.as_str(), excluded.reason))
		.collect();
	assert_eq!(
		excluded,
		[
			("Pack/clip.mkv", Exclusion::Sample(SampleSign::Hint)),
			("Pack/cover.jpg", Exclusion::NotVideo),
			("Pack/Example Show-trailer.mkv", Exclusion::Extra),
			("Pack/Example.Show.S01E01.en.srt", Exclusion::Subtitle),
			(
				"Pack/Example.Show.S01E03.mkv",
				Exclusion::Sample(SampleSign::Size)
			),
			("Pack/Featurettes/Making Of.mkv", Exclusion::Extra),
			("Pack/grp-sample.mkv", Exclusion::Sample(SampleSign::Name)),
		]
	);
	assert_eq!(plan.rows.len(), 2);
	assert_eq!(plan.uncovered, [103]);
	assert_eq!(plan.verdict, Verdict::Automatic);
	assert!(plan.causes.contains(&Cause::SamplesOrExtras));
}

#[test]
fn tier_6_matches_a_near_title_for_approval() {
	let input = input(
		PACK,
		vec![file("Pack/The Lantern Keeper Return.mkv")],
		first(8),
	);

	let plan = plan(&input);

	assert_eq!(
		rows(&plan),
		[(
			"Pack/The Lantern Keeper Return.mkv",
			vec![107],
			Tier::FuzzyTitle
		)]
	);
	assert!(matches!(
		plan.rows.first().map(|row| row.reason),
		Some(MatchReason::FuzzyTitle { permille }) if permille >= FUZZY_MIN_PERMILLE
	));
	assert_eq!(plan.verdict, approval(&[ApprovalReason::WeakTier]));
}

#[test]
fn a_titleless_pack_maps_by_order_for_approval() {
	let input = input(
		PACK,
		vec![
			file("Pack/b7f2.mkv"),
			file("Pack/a91c.mkv"),
			file("Pack/c03d.mkv"),
		],
		first(3),
	);

	let plan = plan(&input);

	assert_eq!(
		rows(&plan),
		[
			("Pack/a91c.mkv", vec![101], Tier::OrderOrRuntime),
			("Pack/b7f2.mkv", vec![102], Tier::OrderOrRuntime),
			("Pack/c03d.mkv", vec![103], Tier::OrderOrRuntime),
		]
	);
	assert_eq!(plan.verdict, approval(&[ApprovalReason::WeakTier]));
	assert_eq!(plan.verdict.class(), ActionClass::A3);
}

#[test]
fn tier_7_matches_a_runtime_when_only_one_episode_fits() {
	let mut episodes = first(3);
	for (episode, minutes) in episodes.iter_mut().zip([22, 44, 61]) {
		episode.runtime_minutes = Some(minutes);
	}
	let mut long = file("Pack/zz-unnamed.mkv");
	long.media = Some(MediaFacts {
		duration_seconds: Some(61 * 60 + 20),
		..MediaFacts::default()
	});
	let input = input(
		PACK,
		vec![long, file("Pack/Example.Show.S01E01.mkv")],
		episodes,
	);

	let plan = plan(&input);

	assert_eq!(
		rows(&plan),
		[
			("Pack/Example.Show.S01E01.mkv", vec![101], Tier::Numbers),
			("Pack/zz-unnamed.mkv", vec![103], Tier::OrderOrRuntime),
		]
	);
	assert_eq!(plan.verdict, approval(&[ApprovalReason::WeakTier]));
}

#[test]
fn an_unreadable_file_in_a_finished_pack_needs_approval() {
	let input = input(
		"Example.Show.1080p.WEB-DL-GROUP",
		vec![file("Pack/Example.Show.S01E01.mkv"), file("Pack/qqq.mkv")],
		first(2),
	);

	let plan = plan(&input);

	assert_eq!(plan.rows.len(), 1);
	assert_eq!(
		plan.unmapped,
		[Unmapped {
			path: "Pack/qqq.mkv".to_owned(),
			reason: UnmappedReason::NoReading,
		}]
	);
	assert_eq!(plan.verdict, approval(&[ApprovalReason::UnmappedVideo]));
}

#[test]
fn an_incomplete_pack_imports_what_is_there_and_lists_the_rest() {
	let input = input(
		PACK,
		vec![
			file("Pack/Example.Show.S01E01.mkv"),
			file("Pack/Example.Show.S01E02.mkv"),
		],
		first(4),
	);

	let plan = plan(&input);

	assert_eq!(plan.verdict, Verdict::Automatic);
	assert_eq!(plan.rows.len(), 2);
	assert_eq!(plan.uncovered, [103, 104]);
	assert_eq!(plan.episodes_to_search(), [103, 104]);
	assert!(plan.causes.contains(&Cause::IncompletePack));
}

#[test]
fn a_partly_redundant_pack_imports_only_wanted_files() {
	let mut episodes = first(3);
	if let Some(kept) = episodes.first_mut() {
		*kept = with_file(kept.clone(), WEB_1080, false);
	}
	if let Some(worse) = episodes.get_mut(1) {
		*worse = with_file(worse.clone(), WEB_720, false);
	}
	let input = input(
		PACK,
		vec![
			file("Pack/Example.Show.S01E01.mkv"),
			file("Pack/Example.Show.S01E02.mkv"),
			file("Pack/Example.Show.S01E03.mkv"),
		],
		episodes,
	);

	let plan = plan(&input);

	assert_eq!(plan.verdict, Verdict::Automatic);
	assert_eq!(
		plan.rows
			.iter()
			.map(|row| (row.episode_ids.clone(), row.replaces_existing))
			.collect::<Vec<_>>(),
		[(vec![102], true), (vec![103], false)]
	);
	assert_eq!(
		plan.redundant,
		[Redundant {
			path: "Pack/Example.Show.S01E01.mkv".to_owned(),
			episode_ids: vec![101],
			reason: Satisfied::EqualOrBetter,
		}]
	);
	assert!(plan.causes.contains(&Cause::PartlyRedundant));
}

#[test]
fn a_fully_redundant_pack_wants_nothing() {
	let episodes: Vec<TargetEpisode> = first(2)
		.into_iter()
		.map(|episode| with_file(episode, BLURAY_1080, false))
		.collect();
	let input = input(
		PACK,
		vec![
			file("Pack/Example.Show.S01E01.mkv"),
			file("Pack/Example.Show.S01E02.mkv"),
		],
		episodes,
	);

	let plan = plan(&input);

	assert_eq!(plan.verdict, Verdict::NothingWanted);
	assert_eq!(plan.verdict.class(), ActionClass::A1);
	assert_eq!(plan.redundant.len(), 2);
	assert!(plan.causes.contains(&Cause::Redundant));
}

#[test]
fn an_episode_whose_file_did_not_pass_the_check_takes_an_equal_one() {
	let mut episodes = first(1);
	if let Some(failed) = episodes.first_mut() {
		*failed = with_file(failed.clone(), BLURAY_1080, true);
	}
	let input = input(PACK, vec![file("Pack/Example.Show.S01E01.mkv")], episodes);

	let plan = plan(&input);

	assert_eq!(plan.verdict, Verdict::Automatic);
	assert_eq!(
		plan.rows.first().map(|row| row.replaces_existing),
		Some(true)
	);
}

#[test]
fn a_quality_outside_the_profile_never_replaces_a_file() {
	let mut episodes = first(1);
	if let Some(kept) = episodes.first_mut() {
		*kept = with_file(kept.clone(), WEB_720, false);
	}
	let input = input(
		"Example.Show.S01.2160p.HDTV-GROUP",
		vec![file("Pack/Example.Show.S01E01.mkv")],
		episodes,
	);

	let plan = plan(&input);

	assert_eq!(plan.rows, []);
	assert_eq!(
		plan.redundant.first().map(|redundant| redundant.reason),
		Some(Satisfied::Unranked)
	);
}

#[test]
fn an_unfinished_pack_imports_finished_clean_files_only() {
	let mut downloading = file("Pack/Example.Show.S01E02.mkv");
	downloading.complete = false;
	let mut input = input(
		PACK,
		vec![
			file("Pack/Example.Show.S01E01.mkv"),
			downloading,
			file("Pack/f00d.mkv"),
		],
		first(4),
	);
	input.release.finished = false;

	let plan = plan(&input);

	assert_eq!(plan.verdict, Verdict::Automatic);
	assert_eq!(
		rows(&plan),
		[("Pack/Example.Show.S01E01.mkv", vec![101], Tier::Numbers)]
	);
	assert_eq!(plan.pending, ["Pack/Example.Show.S01E02.mkv"]);
	assert_eq!(
		plan.unmapped,
		[Unmapped {
			path: "Pack/f00d.mkv".to_owned(),
			reason: UnmappedReason::Deferred,
		}]
	);
	assert_eq!(plan.uncovered, Vec::<u64>::new());
	assert!(plan.causes.contains(&Cause::UnfinishedPack));
	assert!(!plan.causes.contains(&Cause::IncompletePack));
}

#[test]
fn an_unfinished_pack_defers_conflicting_files() {
	let mut input = input(
		PACK,
		vec![
			file("Pack/720p/Example.Show.S01E01.mkv"),
			file("Pack/1080p/Example.Show.S01E01.mkv"),
		],
		first(2),
	);
	input.release.finished = false;

	let plan = plan(&input);

	assert_eq!(plan.rows, []);
	assert_eq!(plan.unmapped.len(), 2);
	assert_eq!(plan.verdict, Verdict::Wait);
}

#[test]
fn an_unfinished_pack_with_nothing_finished_waits() {
	let mut downloading = file("Pack/Example.Show.S01E01.mkv");
	downloading.complete = false;
	let mut input = input(PACK, vec![downloading], first(2));
	input.release.finished = false;

	let plan = plan(&input);

	assert_eq!(plan.verdict, Verdict::Wait);
	assert_eq!(plan.verdict.class(), ActionClass::A0);
}

#[test]
fn a_truncated_file_is_released_and_the_rest_imported() {
	let mut short = file("Pack/Example.Show.S01E03.mkv");
	short.media = Some(MediaFacts {
		duration_seconds: Some(9 * 60),
		..MediaFacts::default()
	});
	let mut input = input(
		PACK,
		vec![
			file("Pack/Example.Show.S01E01.mkv"),
			sized("Pack/Example.Show.S01E02.mkv", 600_000_000),
			short,
		],
		first(3),
	);
	input.candidates = vec![candidate(
		"Pack/Example.Show.S01E02.mkv",
		&[102],
		&["Sample"],
	)];

	let plan = plan(&input);

	assert_eq!(plan.verdict, Verdict::Automatic);
	assert_eq!(
		rows(&plan),
		[("Pack/Example.Show.S01E01.mkv", vec![101], Tier::Numbers)]
	);
	assert_eq!(
		plan.truncated,
		[
			Truncated {
				path: "Pack/Example.Show.S01E02.mkv".to_owned(),
				episode_ids: vec![102],
				sign: TruncationSign::ArrSample,
			},
			Truncated {
				path: "Pack/Example.Show.S01E03.mkv".to_owned(),
				episode_ids: vec![103],
				sign: TruncationSign::ShortDuration {
					duration_seconds: 540,
					runtime_seconds: 2640,
				},
			},
		]
	);
	assert_eq!(plan.uncovered, Vec::<u64>::new());
	assert_eq!(plan.episodes_to_search(), [102, 103]);
	assert!(plan.causes.contains(&Cause::Truncated));
}

#[test]
fn a_sample_sized_file_the_arr_calls_a_sample_stays_a_sample() {
	let mut input = input(
		PACK,
		vec![
			file("Pack/Example.Show.S01E01.mkv"),
			sized("Pack/Example.Show.S01E02.mkv", 30_000_000),
		],
		first(2),
	);
	input.candidates = vec![candidate(
		"Pack/Example.Show.S01E02.mkv",
		&[102],
		&["Sample"],
	)];

	let plan = plan(&input);

	assert_eq!(plan.truncated, []);
	assert_eq!(
		plan.excluded.first().map(|excluded| excluded.reason),
		Some(Exclusion::Sample(SampleSign::Size))
	);
}

#[test]
fn a_forced_grab_imports_only_what_was_requested() {
	let mut input = input(
		PACK,
		(1..=4)
			.map(|number| file(&format!("Pack/Example.Show.S01E0{number}.mkv")))
			.collect(),
		first(4),
	);
	input.requested_episodes = Some([101, 102].into());

	let plan = plan(&input);

	assert_eq!(plan.verdict, Verdict::Automatic);
	assert_eq!(
		plan.rows
			.iter()
			.map(|row| row.episode_ids.clone())
			.collect::<Vec<_>>(),
		[vec![101], vec![102]]
	);
	assert_eq!(
		plan.out_of_scope
			.iter()
			.map(|out| out.episode_ids.clone())
			.collect::<Vec<_>>(),
		[vec![103], vec![104]]
	);
	assert_eq!(plan.uncovered, Vec::<u64>::new());
	assert!(plan.causes.contains(&Cause::ForcedGrabExtra));
}

#[test]
fn two_files_for_one_episode_need_approval() {
	let input = input(
		PACK,
		vec![
			file("Pack/720p/Example.Show.S01E01.mkv"),
			file("Pack/1080p/Example.Show.S01E01.mkv"),
		],
		first(1),
	);

	let plan = plan(&input);

	assert!(plan.rows.iter().all(|row| row.conflict));
	assert_eq!(plan.rows.len(), 2);
	assert_eq!(plan.verdict, approval(&[ApprovalReason::DuplicateTarget]));
}

#[test]
fn quality_and_languages_fall_back_in_order() {
	let mut input = input(
		"Example.Show.S01.1080p.BluRay.x264.Rus.Eng-GROUP",
		vec![
			file("Pack/Example.Show.S01E01.mkv"),
			file("Pack/Example.Show.S01E02.mkv"),
		],
		first(2),
	);
	let mut own = candidate("Pack/Example.Show.S01E01.mkv", &[101], &[]);
	own.quality = Some(WEB_720);
	own.languages = vec![crate::titles::Language::English];
	input.candidates = vec![own];
	let parsed = plan(&input);
	input.candidates = Vec::new();
	let titled = plan(&input);
	input.release.title = "Example Show Pack".to_owned();
	let mut probed = input.clone();
	if let Some(first) = probed.files.first_mut() {
		first.media = Some(MediaFacts {
			audio_languages: vec![crate::titles::Language::Japanese],
			..MediaFacts::default()
		});
	}
	let nothing = plan(&probed);

	let sources = |plan: &ImportPlan| -> Vec<(Option<Quality>, Provenance, Provenance)> {
		plan.rows
			.iter()
			.map(|row| (row.quality, row.quality_from, row.languages_from))
			.collect()
	};
	assert_eq!(
		sources(&parsed),
		[
			(Some(WEB_720), Provenance::Candidate, Provenance::Candidate),
			(Some(WEB_720), Provenance::Sibling, Provenance::Sibling),
		]
	);
	assert_eq!(
		sources(&titled),
		[
			(
				Some(BLURAY_1080),
				Provenance::ReleaseTitle,
				Provenance::ReleaseTitle
			),
			(
				Some(BLURAY_1080),
				Provenance::ReleaseTitle,
				Provenance::ReleaseTitle
			),
		]
	);
	assert_eq!(
		sources(&nothing),
		[
			(None, Provenance::Unknown, Provenance::Probe),
			(None, Provenance::Unknown, Provenance::Unknown),
		]
	);
}

#[test]
fn rejection_messages_sort_into_families() {
	let table = [
		(
			"Unable to determine if file is a sample",
			Rejection::UnableToDetermineSample,
		),
		("Sample", Rejection::Sample),
		("Episode matched by ID, not by name", Rejection::MatchedById),
		("Series matched via grab history", Rejection::ViaGrabHistory),
		("Unable to parse file", Rejection::UnableToParse),
		(
			"Invalid season or episode",
			Rejection::InvalidSeasonOrEpisode,
		),
		("Not a Custom Format upgrade", Rejection::NotAnUpgrade),
		("Episode file already imported", Rejection::AlreadyImported),
		(
			"Something new",
			Rejection::Other("Something new".to_owned()),
		),
	];

	for (message, family) in table {
		assert_eq!(Rejection::from_message(message), family, "{message}");
	}
}

#[test]
fn reasons_read_as_sentences() {
	let table = [
		(
			MatchReason::Arr(ArrMatch::GrabHistory),
			"the arr matched it through its grab history",
		),
		(
			MatchReason::Title {
				from: NameSource::File,
			},
			"the file name holds the episode title",
		),
		(
			MatchReason::Folder {
				index: Some(2),
				index_agrees: true,
			},
			"folder 2 with the episode's title",
		),
		(
			MatchReason::FuzzyTitle { permille: 934 },
			"title 93.4% like the episode's",
		),
		(
			MatchReason::FileOrder { position: 2, of: 5 },
			"file 2 of 5 in order",
		),
	];

	for (reason, text) in table {
		assert_eq!(reason.to_string(), text);
	}
}
