//! The replay suite: synthetic cases with the shapes of the dead ends, packs and forced grabs
//! release intelligence exists for, and the outcome each must have.

use std::collections::BTreeSet;

use super::*;
use crate::diagnose::ActionClass;
use crate::titles::{SeasonSanity, TitleMatch, YearSanity, parse};

fn ids(range: std::ops::RangeInclusive<u64>) -> BTreeSet<u64> {
	range.collect()
}

#[test]
fn a_season_below_the_size_floor_becomes_an_automatic_stopgap_after_the_wait() {
	let offers = [Offer::new(
		"small",
		"Lantern.Harbor.S03E04.1080p.WEB-DL.x264-QUILLON",
		400 * MIB,
	)
	.speaking(EN)
	.seeded(12)
	.holding([304])
	.rejected([Rejection::BelowMinimumSize])];
	let early = Situation {
		dead_end_since: days_ago(5),
		released_at: Some(days_ago(6)),
		rejected_searches: vec![days_ago(5), days_ago(1)],
		..waited()
	};

	let before = decide(&offers, &early);
	let after = grab(decide(&offers, &waited()));

	assert_eq!(
		before,
		Decision::Wait {
			until: Some(days_ago(5).saturating_add(DAY * 14)),
			searches_needed: 0,
		}
	);
	assert_eq!(after.guid, "small");
	assert_eq!(after.broken, BTreeSet::from([Rule::SizeFloor]));
	assert_eq!(after.class, ActionClass::A2);
	assert!(matches!(
		standing(&offers, MIN_SEEDERS),
		Standing::DeadEnd(_)
	));
}

#[test]
fn a_season_offered_only_as_x265_asks_the_owner() {
	let offers = [x265_penalised(
		Offer::new(
			"hevc",
			"Lantern.Harbor.S04E01.1080p.WEB-DL.x265-BRASSOWL",
			1200 * MIB,
		)
		.speaking(EN)
		.seeded(30)
		.rejected([Rejection::ScoreBelowMinimum]),
	)];

	let stopgap = grab(decide(&offers, &waited()));

	assert_eq!(stopgap.class, ActionClass::A3);
	assert_eq!(
		stopgap.approvals,
		BTreeSet::from([Approval::Rule(Rule::X265)])
	);
}

#[test]
fn a_season_offered_only_as_720p_broadcast_becomes_an_automatic_stopgap() {
	let offers = [Offer::new(
		"tv",
		"Quiet.Meridian.S02E03.720p.HDTV.x264-TALLOW",
		900 * MIB,
	)
	.speaking(EN)
	.seeded(8)
	.rejected([Rejection::QualityNotWanted])];

	let stopgap = StopgapPolicy::default().decide(
		&waited(),
		&screen(&offers, &MERIDIAN, &aliases(), &HygienePolicy::default()),
	);

	let stopgap = grab(stopgap);
	assert_eq!(stopgap.broken, BTreeSet::from([Rule::Hdtv]));
	assert_eq!(stopgap.class, ActionClass::A2);
}

#[test]
fn a_small_x265_offer_hours_after_release_waits_for_time_and_searches() {
	let offers = [x265_penalised(
		Offer::new(
			"night",
			"Quiet.Meridian.S05E03.1080p.WEB-DL.x265-BRASSOWL",
			300 * MIB,
		)
		.speaking(EN)
		.seeded(50)
		.rejected([Rejection::BelowMinimumSize, Rejection::ScoreBelowMinimum]),
	)];
	let air_day = Situation {
		dead_end_since: T0.saturating_sub(DAY / 4),
		released_at: Some(T0.saturating_sub(DAY / 2)),
		rejected_searches: vec![T0.saturating_sub(DAY / 4)],
		..waited()
	};

	let decision = StopgapPolicy::default().decide(
		&air_day,
		&screen(&offers, &MERIDIAN, &aliases(), &HygienePolicy::default()),
	);

	let Standing::DeadEnd(dead_end) = standing(&offers, MIN_SEEDERS) else {
		panic!("the profile blocks the only release");
	};
	assert_eq!(
		dead_end.unblock,
		[BTreeSet::from([Rule::SizeFloor, Rule::X265])]
	);
	assert!(matches!(
		decision,
		Decision::Wait {
			until: Some(_),
			searches_needed: 1,
		}
	));
}

#[test]
fn a_720p_x265_single_asks_the_owner() {
	let offers = [x265_penalised(
		Offer::new(
			"one",
			"Lantern.Harbor.S02E07.720p.WEB-DL.x265-BRASSOWL",
			350 * MIB,
		)
		.speaking(EN)
		.seeded(9)
		.rejected([Rejection::QualityNotWanted, Rejection::ScoreBelowMinimum]),
	)];

	let stopgap = grab(decide(&offers, &waited()));

	assert_eq!(stopgap.broken, BTreeSet::from([Rule::Hd720, Rule::X265]));
	assert_eq!(stopgap.class, ActionClass::A3);
	assert_eq!(
		stopgap.approvals,
		BTreeSet::from([Approval::Rule(Rule::X265)])
	);
}

#[test]
fn the_broadcast_1080p_release_wins_over_the_x265_one() {
	let offers = [
		Offer::new(
			"hevc",
			"Lantern.Harbor.S03.1080p.WEB-DL.x265-BRASSOWL",
			9 * GIB,
		)
		.speaking(EN)
		.seeded(80)
		.holding(301..=306)
		.ranked(8, -500)
		.rejected([Rejection::ScoreBelowMinimum]),
		Offer::new("tv", "Lantern.Harbor.S03.1080p.HDTV.x264-QUILLON", 11 * GIB)
			.speaking(EN)
			.seeded(6)
			.holding(301..=306)
			.ranked(4, 0)
			.rejected([Rejection::QualityNotWanted]),
	];

	let stopgap = grab(decide(&offers, &waited()));

	assert_eq!(stopgap.guid, "tv");
	assert_eq!(stopgap.class, ActionClass::A2);
	assert_eq!(
		stopgap.candidate(),
		crate::diagnose::StopgapCandidate::AllowListed
	);
}

#[test]
fn toxic_releases_are_never_candidates_even_when_they_rank_best() {
	let offers = [
		Offer::new(
			"ai",
			"Lantern.Harbor.S03.1080p.AI.UPSCALE.x264-MOTHWING",
			12 * GIB,
		)
		.speaking(EN)
		.seeded(200)
		.ranked(9, 50)
		.rejected([Rejection::QualityNotWanted]),
		Offer::new(
			"dvd",
			"Lantern.Harbor.S03.DVDRip-1080p.x264-FENWICK",
			10 * GIB,
		)
		.speaking(EN)
		.seeded(150)
		.ranked(9, 40)
		.rejected([Rejection::QualityNotWanted]),
		Offer::new(
			"spin",
			"Lantern.Harbor.Rising.S03.720p.HDTV.x264-PIKE",
			7 * GIB,
		)
		.speaking(EN)
		.seeded(150)
		.ranked(9, 40)
		.rejected([Rejection::QualityNotWanted]),
		Offer::new("ok", "Lantern.Harbor.S03.720p.HDTV.x264-QUILLON", 8 * GIB)
			.speaking(EN)
			.seeded(6)
			.ranked(2, 0)
			.rejected([Rejection::QualityNotWanted]),
	];

	let screened = screened(&offers);
	let stopgap = grab(decide(&offers, &waited()));

	let toxic: Vec<&BTreeSet<Toxic>> = screened.iter().map(Screened::toxic).collect();
	assert_eq!(
		toxic,
		[
			&BTreeSet::from([Toxic::UpscaleKeyword]),
			&BTreeSet::from([Toxic::FakeResolution]),
			&BTreeSet::from([Toxic::Noise]),
			&BTreeSet::new(),
		]
	);
	assert_eq!(stopgap.guid, "ok");
}

#[test]
fn noise_titles_that_only_share_words_are_refused() {
	let offers = [
		Offer::new(
			"a",
			"The.Quiet.Meridian.Files.S01E02.1080p.HDTV.x264-PIKE",
			GIB,
		)
		.speaking(EN)
		.seeded(9),
		Offer::new("b", "Meridian.S01E02.1080p.HDTV.x264-PIKE", GIB)
			.speaking(EN)
			.seeded(9),
		Offer::new("c", "Quiet.Meridian.2031.S01E02.1080p.HDTV.x264-PIKE", GIB)
			.speaking(EN)
			.seeded(9),
		Offer::new("d", "Quiet.Meridian.S01E02.1080p.HDTV.x264-PIKE", GIB)
			.speaking(EN)
			.seeded(9),
	];

	let screened = screen(&offers, &MERIDIAN, &aliases(), &HygienePolicy::default());

	let noise: Vec<bool> = screened
		.iter()
		.map(|screen| screen.toxic().contains(&Toxic::Noise))
		.collect();
	assert_eq!(noise, [true, true, true, false]);
}

#[test]
fn the_marked_offer_beats_the_unmarked_peer_and_has_its_language_rule_waived() {
	let offers = [
		Offer::new(
			"plain",
			"Lantern Harbor / S2 / : 1-10 [2020, WEB-DL 1080p] Dub",
			14 * GIB,
		)
		.speaking(EN)
		.seeded(60)
		.ranked(6, 0)
		.rejected([Rejection::Language]),
		Offer::new(
			"marked",
			"Lantern Harbor / S2 / : 1-10 [2020, HDTV 1080p] + Original + Sub Eng",
			13 * GIB,
		)
		.speaking(EN)
		.seeded(7)
		.holding(201..=210)
		.ranked(4, 0)
		.rejected([Rejection::QualityNotWanted, Rejection::Language]),
	];

	let screened = screened(&offers);
	let stopgap = grab(decide(&offers, &waited()));

	assert!(screened[0].toxic().contains(&Toxic::OriginalAudioElsewhere));
	assert_eq!(screened[1].original_audio(), OriginalAudio::Marked);
	assert_eq!(stopgap.guid, "marked");
	// The language penalty on a release that carries the original track is set aside, and
	// still recorded
	assert_eq!(stopgap.broken, BTreeSet::from([Rule::Hdtv, Rule::Language]));
	assert!(stopgap.approvals.is_empty());
	assert_eq!(stopgap.class, ActionClass::A2);
}

#[test]
fn a_stereo_dub_pack_is_refused_and_the_x265_disc_needs_approval_for_replacing_files() {
	let season = 201..=216;
	// Nine episodes have good WEB-DL files; seven are missing
	let library: Vec<LibraryFile> = (201..=209)
		.map(|episode| file(episode, 6, "WEBDL-1080p"))
		.collect();
	let missing = ids(210..=216);
	let web = |guid: &str, gib: u64, seeders: u32| {
		Offer::new(
			guid,
			"Lantern.Harbor.S02.1080p.WEB-DL.DDP5.1.x264-QUILLON",
			gib * GIB,
		)
		.speaking(EN)
		.seeded(seeders)
		.holding(season.clone())
		.ranked(6, 0)
		.rejected([Rejection::FullSeason, Rejection::ExistingFile])
	};
	let offers = [
		Offer::new(
			"dub",
			"Lantern.Harbor.S02.1080p.WEB-DL.DD2.0.x264-VOXDUB",
			6 * GIB,
		)
		.seeded(40)
		.holding(season.clone())
		.ranked(6, 0)
		.rejected([Rejection::FullSeason, Rejection::ExistingFile]),
		x265_penalised(
			Offer::new(
				"disc",
				"Lantern.Harbor.S02.1080p.BluRay.x265-ORCHID",
				38 * GIB,
			)
			.speaking(EN)
			.seeded(25)
			.holding(season.clone())
			.ranked(9, 0)
			.rejected([Rejection::ScoreBelowMinimum]),
		),
		web("web-thin", 30, 3),
		web("web-a", 28, 20),
		web("web-b", 26, 12),
	];
	let policy = HygienePolicy::default().with_dub_groups(["voxdub"]);
	let screened = screen(&offers, &HARBOR, &aliases(), &policy);
	let situation = Situation {
		episodes: missing.clone(),
		library: library.clone(),
		..waited()
	};
	let replaced = |preview: &Preview| -> Vec<u64> {
		preview.replaces.iter().map(|file| file.episode).collect()
	};

	let stopgap = grab(StopgapPolicy::default().decide(&situation, &screened));
	let dub = plan_pack(
		&screened[0],
		&context(&missing, &BTreeSet::new(), &library, Some(4)),
		PackPolicy::default(),
	);

	assert!(screened[0].toxic().contains(&Toxic::DubGroup));
	assert!(screened[0].toxic().contains(&Toxic::Undersized));
	assert!(screened[0].single_stereo());
	assert_eq!(dub, Err(Refusal::NotClean));
	assert_eq!(stopgap.guid, "disc");
	assert_eq!(stopgap.class, ActionClass::A3);
	assert_eq!(
		stopgap.approvals,
		BTreeSet::from([
			Approval::Rule(Rule::X265),
			Approval::Oversized,
			Approval::ReplacesFiles,
		])
	);
	assert_eq!(replaced(&stopgap.preview), (201..=209).collect::<Vec<_>>());
	assert_eq!(stopgap.preview.fills, missing);
	assert!(
		stopgap
			.preview
			.replaces
			.iter()
			.all(|file| file.quality == "WEBDL-1080p")
	);
}

#[test]
fn the_x265_pack_preview_lists_exactly_the_six_lower_files_it_would_replace() {
	// Six episodes hold WEB-DL files below the pack's tier, three hold Blu-ray files as good as it
	let mut library: Vec<LibraryFile> = (201..=206)
		.map(|episode| file(episode, 6, "WEBDL-1080p"))
		.collect();
	library.extend((207..=209).map(|episode| file(episode, 9, "Bluray-1080p")));
	let pack = Offer::new(
		"disc",
		"Lantern.Harbor.S02.1080p.BluRay.x265-ORCHID",
		20 * GIB,
	)
	.speaking(EN)
	.seeded(25)
	.holding(201..=216)
	.ranked(9, -500)
	.rejected([Rejection::FullSeason, Rejection::ExistingFile]);
	let missing = ids(210..=216);
	let packs = [pack];

	let plan = plan_pack(
		&screened(&packs)[0],
		&context(&missing, &BTreeSet::new(), &library, Some(4)),
		PackPolicy::default(),
	);

	let Ok(plan) = plan else {
		panic!("the pack fills the missing ids");
	};
	let paths: Vec<&str> = plan
		.preview
		.replaces
		.iter()
		.map(|file| file.path.as_str())
		.collect();
	assert_eq!(plan.preview.replaces.len(), 6);
	assert_eq!(paths[0], "Season 02/Lantern Harbor - S02E01.mkv");
	assert_eq!(plan.preview.keeps, ids(207..=209));
	assert_eq!(plan.class, ActionClass::A3);
	assert_eq!(
		plan.approvals,
		BTreeSet::from([PackApproval::ReplacesFiles])
	);
	assert_eq!(plan.handoff.requested, missing);
}

#[test]
fn an_ownership_rejected_pack_hands_off_only_missing_ids() {
	let library: Vec<LibraryFile> = [301, 302, 303, 305, 306, 307, 308, 309]
		.into_iter()
		.map(|episode| file(episode, 6, "WEBDL-1080p"))
		.collect();
	let missing = BTreeSet::from([304, 310]);
	let queued_single = BTreeSet::new();
	let pack = Offer::new(
		"season",
		"Lantern.Harbor.S03.1080p.WEB-DL.x264-QUILLON",
		14 * GIB,
	)
	.speaking(EN)
	.seeded(31)
	.holding(301..=310)
	.ranked(6, 0)
	.rejected([
		Rejection::FullSeason,
		Rejection::ExistingFile,
		Rejection::InQueue,
		Rejection::NotAnUpgrade,
	]);

	let packs = [pack];

	let plan = plan_pack(
		&screened(&packs)[0],
		&context(&missing, &queued_single, &library, Some(4)),
		PackPolicy::default(),
	);

	let Ok(plan) = plan else {
		panic!("the pack is grabbed");
	};
	assert_eq!(plan.kind, PackKind::PartlyOwned);
	assert_eq!(plan.episodes, missing);
	assert_eq!(plan.handoff.requested, missing);
	assert_eq!(plan.preview.replaces, []);
	assert_eq!(plan.class, ActionClass::A2);
	assert_eq!(plan.route, Route::ForcedGrab);
	assert_eq!(
		ForcedGrabRequest::new(HARBOR, &packs[0], plan.episodes.clone())
			.map(|request| (request.episode_ids, request.should_override)),
		Some((missing, true))
	);
}

#[test]
fn a_season_pack_below_the_size_limit_fills_one_missing_episode() {
	let library: Vec<LibraryFile> = (601..=609)
		.map(|episode| file(episode, 6, "WEBDL-1080p"))
		.collect();
	let missing = BTreeSet::from([606]);
	let library: Vec<LibraryFile> = library
		.into_iter()
		.filter(|file| file.episode != 606)
		.collect();
	let pack = Offer::new(
		"s6",
		"Lantern.Harbor.S06.1080p.WEB-DL.x264-QUILLON",
		12 * GIB,
	)
	.speaking(EN)
	.seeded(15)
	.holding(601..=609)
	.ranked(6, 0)
	.rejected([Rejection::FullSeason, Rejection::ExistingFile]);
	let none = BTreeSet::new();
	let context = context(&missing, &none, &library, Some(4));
	let small = PackPolicy::default();
	let tight = PackPolicy {
		size_limit: 10 * GIB,
	};
	let packs = [pack];
	let screen = &screened(&packs)[0];

	let within = plan_pack(screen, &context, small).map(|plan| plan.class);
	let above = plan_pack(screen, &context, tight).map(|plan| plan.approvals);

	assert_eq!(within, Ok(ActionClass::A2));
	assert_eq!(above, Ok(BTreeSet::from([PackApproval::Oversized])));
}

#[test]
fn check_mapping_flags_extra_mapped_ids() {
	let requested = BTreeSet::from([203, 205, 206]);
	let mapped = ids(201..=208);

	let (check, verdict) = check_mapping(&requested, &mapped);

	assert_eq!(check.extra, BTreeSet::from([201, 202, 204, 207, 208]));
	assert!(check.missing.is_empty());
	assert!(!verdict.may_import_as_mapped());
	assert_eq!(
		verdict,
		MappingVerdict::OverMapped {
			extra: check.extra.clone(),
			import_only: requested,
		}
	);
}

#[test]
fn a_multi_season_pack_above_the_size_limit_asks_and_takes_the_native_path_on_v5() {
	let missing = ids(101..=160);
	let pack = Offer::new(
		"all",
		"Lantern Harbor / Season 1-5 / : 1-60 [2019-2023, WEB-DL 1080p] + Original",
		58 * GIB,
	)
	.speaking(EN)
	.seeded(14)
	.holding(101..=160)
	.ranked(6, 0)
	.rejected([Rejection::MultiSeason]);
	let packs = [pack];
	let screen = &screened(&packs)[0];
	let none = BTreeSet::new();

	let v4 = plan_pack(
		screen,
		&context(&missing, &none, &[], Some(4)),
		PackPolicy::default(),
	);
	let v5 = plan_pack(
		screen,
		&context(&missing, &none, &[], Some(5)),
		PackPolicy::default(),
	);

	let (Ok(v4), Ok(v5)) = (v4, v5) else {
		panic!("the pack fills the missing id");
	};
	assert_eq!(v4.kind, PackKind::MultiSeason);
	assert_eq!(v4.class, ActionClass::A3);
	assert_eq!(v4.approvals, BTreeSet::from([PackApproval::Oversized]));
	assert_eq!(v4.route, Route::ForcedGrab);
	assert_eq!(v5.route, Route::Native);
	assert_eq!(v5.episodes.len(), 60);
}

#[test]
fn a_pack_the_app_cannot_place_is_grabbed_by_alias_with_confidence_deciding_the_class() {
	let missing = ids(301..=303);
	let pack = Offer::new(
		"tracker",
		"Lantern Harbor / S3 / : 1-3 of 10 [2021, WEB-DL 1080p] + Original",
		5 * GIB,
	)
	.speaking(EN)
	.seeded(10)
	.holding(301..=303)
	.mapped(VALIDATED)
	.ranked(6, 0)
	.rejected([Rejection::UnknownSeries]);
	let matched = aliases().match_release(&pack.parsed);
	let confidence = Confidence::of(&matched, &HARBOR, &pack);
	let low = Confidence::of(
		&TitleMatch::Match(crate::titles::Candidate {
			show: HARBOR,
			alias: "Lantern Harbor".to_owned(),
			source: crate::titles::AliasSource::Canonical,
			title_index: 0,
			year: YearSanity::Unknown,
			season: SeasonSanity::Unknown,
		}),
		&HARBOR,
		&pack,
	);
	let packs = [pack];
	let screen = &screened(&packs)[0];
	let none = BTreeSet::new();
	let plan = |confidence| {
		plan_pack(
			screen,
			&PackContext {
				confidence,
				..context(&missing, &none, &[], Some(4))
			},
			PackPolicy::default(),
		)
	};

	assert_eq!(confidence, Some(Confidence::High));
	assert_eq!(plan(confidence).map(|plan| plan.class), Ok(ActionClass::A2));
	assert_eq!(
		plan(low).map(|plan| plan.approvals),
		Ok(BTreeSet::from([PackApproval::LowConfidence]))
	);
	assert_eq!(plan(None), Err(Refusal::NotPlaced));
}

#[test]
fn check_splits_absent_and_unknown_original_tracks() {
	let english = language_code("eng");
	let expectation = Expectation {
		original: english.unwrap_or(crate::media::LanguageCode::UNDETERMINED),
		runtime_minutes: Some(45),
		recycle_bin: true,
	};
	let dub = FileFacts::from_media_info(
		211,
		&ArrMediaInfo {
			audio_languages: "Russian".to_owned(),
			audio_stream_count: Some(1),
			audio_channels: Some(2),
			subtitles: String::new(),
			run_time: "44:10".to_owned(),
		},
	);
	let good = FileFacts::from_media_info(
		212,
		&ArrMediaInfo {
			audio_languages: "English / Russian".to_owned(),
			audio_stream_count: Some(2),
			audio_channels: Some(6),
			subtitles: "English".to_owned(),
			run_time: "44:02".to_owned(),
		},
	);
	let requested = BTreeSet::from([211, 212]);

	let failed = check(expectation, &requested, &[dub, good.clone()]);
	let passed = check(expectation, &BTreeSet::from([212]), &[good]);

	assert!(!failed.may_close());
	assert_eq!(
		failed.replace,
		Some(Reopening {
			episodes: BTreeSet::from([211]),
			playbook: Playbook::ReplaceRelease,
			class: ActionClass::A2,
		})
	);
	assert_eq!(
		failed.files[0].problems,
		BTreeSet::from([
			Problem::OriginalAbsent,
			Problem::ForeignFirstWithoutEnglishSubtitles,
		])
	);
	assert_eq!(failed.verify, None);
	assert!(passed.may_close());
	assert!(passed.files[0].problems.is_empty());
}

#[test]
fn a_revival_with_the_same_title_is_held_before_import() {
	let original = SeriesIdentity {
		id: 10,
		title: "Velvet Orchard".to_owned(),
		years: Some(ShowYears {
			first: 1998,
			last: Some(2004),
		}),
		tvdb_id: Some(70_001),
		seasons: Some(6),
		runtime_minutes: Some(25),
		..SeriesIdentity::default()
	};
	let revival = SeriesIdentity {
		id: 11,
		title: "Velvet Orchard (2024)".to_owned(),
		years: Some(ShowYears {
			first: 2024,
			last: None,
		}),
		tvdb_id: Some(90_002),
		seasons: Some(2),
		runtime_minutes: Some(50),
		..SeriesIdentity::default()
	};
	let claims = Claims {
		release: Some(parse(
			"Velvet.Orchard.2024.S02E03.1080p.WEB-DL.x264-QUILLON",
		)),
		runtime_minutes: Some(51),
		..Claims::default()
	};

	let wrong = guard(&original, std::slice::from_ref(&revival), &claims);
	let right = guard(&revival, std::slice::from_ref(&original), &claims);

	let Verdict::Hold(collision) = wrong else {
		panic!("the earlier series is held");
	};
	assert_eq!(collision.siblings, [11]);
	assert_eq!(collision.class, ActionClass::A3);
	assert!(collision.clues.contains(&Clue::YearOutsideRun {
		first: 2024,
		last: 2024
	}));
	assert!(collision.clues.contains(&Clue::YearInSiblingRun {
		first: 2024,
		last: 2024,
		sibling: 11
	}));
	assert!(collision.clues.contains(&Clue::RuntimeDiffers {
		files: 51,
		target: 25
	}));
	assert_eq!(collision.options[0], HoldOption::AddOtherSeries);
	assert_eq!(right, Verdict::Clear);
}

#[test]
fn a_dead_end_season_groups_into_advice_with_its_neighbours() {
	let hdtv = |guid: &str| {
		Offer::new(guid, "Lantern.Harbor.S03E01.1080p.HDTV.x264-QUILLON", GIB)
			.speaking(EN)
			.seeded(9)
			.rejected([Rejection::QualityNotWanted])
	};
	let hevc = x265_penalised(
		Offer::new("h", "Lantern.Harbor.S04E01.1080p.WEB-DL.x265-BRASSOWL", GIB)
			.speaking(EN)
			.seeded(9)
			.rejected([Rejection::ScoreBelowMinimum]),
	);
	let standings = [
		(301, standing(&[hdtv("a")], MIN_SEEDERS)),
		(302, standing(&[hdtv("b"), hevc.clone()], MIN_SEEDERS)),
		(401, standing(std::slice::from_ref(&hevc), MIN_SEEDERS)),
		(
			402,
			standing(
				&[
					Offer::new("ok", "Lantern.Harbor.S04E02.1080p.WEB-DL.x264-Q", GIB)
						.speaking(EN)
						.seeded(3),
				],
				MIN_SEEDERS,
			),
		),
	];

	let advice = advise(&standings);

	assert_eq!(advice.len(), 2);
	assert_eq!(advice[0].rules, BTreeSet::from([Rule::Hdtv]));
	assert_eq!(advice[0].items, [301, 302]);
	assert_eq!(advice[1].rules, BTreeSet::from([Rule::X265]));
	assert_eq!(advice[1].items, [401]);
	assert_eq!(advice[0].changes, [Rule::Hdtv.advice()]);
}
