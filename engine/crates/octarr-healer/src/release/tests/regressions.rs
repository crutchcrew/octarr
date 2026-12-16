//! One test per defect fixed after the first review, each of which failed before its fix.

use std::collections::BTreeSet;

use super::*;
use crate::diagnose::ActionClass;
use crate::import::{
	DownloadFile, ExistingFile, GrabbedRelease, ImportInput, Quality, QualityProfile,
	TargetEpisode, plan,
};
use crate::media::LanguageCode;
use crate::titles::{EpisodeId, Resolution, SeasonLayout, Source, parse};

fn eng() -> LanguageCode {
	language_code("eng").unwrap_or(LanguageCode::UNDETERMINED)
}

fn rus() -> LanguageCode {
	language_code("rus").unwrap_or(LanguageCode::UNDETERMINED)
}

fn track(language: Option<LanguageCode>, default: Option<bool>) -> AudioFact {
	AudioFact {
		language,
		channels: None,
		default,
	}
}

fn expectation(recycle_bin: bool) -> Expectation {
	Expectation {
		original: eng(),
		runtime_minutes: Some(45),
		recycle_bin,
	}
}

/// Every file of the module but this one, which names what it looks for.
const SOURCES: [(&str, &str); 14] = [
	("capability.rs", include_str!("../capability.rs")),
	("deadend.rs", include_str!("../deadend.rs")),
	("filecheck.rs", include_str!("../filecheck.rs")),
	("hygiene.rs", include_str!("../hygiene.rs")),
	("identity.rs", include_str!("../identity.rs")),
	("mod.rs", include_str!("../mod.rs")),
	("model.rs", include_str!("../model.rs")),
	("pack.rs", include_str!("../pack.rs")),
	("replace.rs", include_str!("../replace.rs")),
	("stopgap.rs", include_str!("../stopgap.rs")),
	("tests.rs", include_str!("../tests.rs")),
	("tests/cases.rs", include_str!("cases.rs")),
	("tests/properties.rs", include_str!("properties.rs")),
	("tests/replay.rs", include_str!("replay.rs")),
];

#[test]
fn no_file_cites_the_planning_documents() {
	let words = [
		["P", "RD"].concat(),
		["F", "R-"].concat(),
		["M", "5"].concat(),
	];
	let mut cited = Vec::new();
	for (name, source) in SOURCES {
		for word in &words {
			if source.contains(word.as_str()) {
				cited.push((name, word.clone()));
			}
		}
		// A requirement id: the letter, a dash, a capital and a digit
		let bytes = source.as_bytes();
		for window in bytes.windows(4) {
			if window[0] == b'F'
				&& window[1] == b'-'
				&& window[2].is_ascii_uppercase()
				&& window[3].is_ascii_digit()
			{
				cited.push((name, String::from_utf8_lossy(window).into_owned()));
			}
		}
	}

	assert_eq!(cited, []);
}

#[test]
fn a_rejection_outside_the_profile_keeps_an_offer_from_being_a_stopgap() {
	let offers = [Offer::new(
		"a",
		"Lantern.Harbor.S03E01.1080p.HDTV.x264-QUILLON",
		2 * GIB,
	)
	.speaking(EN)
	.seeded(40)
	.holding([301])
	.rejected([Rejection::QualityNotWanted, Rejection::Other])];

	assert!(matches!(
		decide(&offers, &waited()),
		Decision::NoCandidate { .. }
	));
	assert_eq!(offers[0].override_rules(), None);
}

#[test]
fn a_profile_rule_with_an_ownership_rejection_is_blocked_not_a_dead_end() {
	let offers = [Offer::new(
		"a",
		"Lantern.Harbor.S03E01.1080p.HDTV.x264-QUILLON",
		2 * GIB,
	)
	.speaking(EN)
	.seeded(40)
	.rejected([Rejection::QualityNotWanted, Rejection::ExistingFile])];

	assert_eq!(
		standing(&offers, MIN_SEEDERS),
		Standing::Blocked {
			reasons: BTreeSet::from([Rejection::ExistingFile]),
		}
	);
}

#[test]
fn an_unblock_set_that_holds_another_is_dropped() {
	let offers = [
		Offer::new(
			"a",
			"Lantern.Harbor.S03E01.1080p.HDTV.x264-QUILLON",
			2 * GIB,
		)
		.speaking(EN)
		.seeded(40)
		.rejected([Rejection::QualityNotWanted]),
		Offer::new("b", "Lantern.Harbor.S03E01.1080p.HDTV.x265-TALLOW", 2 * GIB)
			.speaking(EN)
			.seeded(40)
			.rejected([Rejection::QualityNotWanted, Rejection::ScoreBelowMinimum]),
	];

	let Standing::DeadEnd(dead_end) = standing(&offers, MIN_SEEDERS) else {
		panic!("both offers are turned down by the profile");
	};

	assert_eq!(dead_end.unblock, [BTreeSet::from([Rule::Hdtv])]);
}

#[test]
fn an_unknown_seeder_count_is_not_enough_for_a_torrent() {
	let unknown = Offer::new(
		"a",
		"Lantern.Harbor.S03E01.1080p.HDTV.x264-QUILLON",
		2 * GIB,
	)
	.speaking(EN)
	.holding([301])
	.rejected([Rejection::QualityNotWanted]);
	let few = unknown.clone().seeded(3);
	let usenet = unknown.clone().unseeded_protocol();

	let screened = screened(std::slice::from_ref(&unknown));

	assert!(screened[0].toxic().contains(&Toxic::FewSeeders));
	assert_eq!(
		standing(std::slice::from_ref(&unknown), MIN_SEEDERS),
		Standing::NoRelease
	);
	assert_eq!(standing(&[few], MIN_SEEDERS), Standing::NoRelease);
	assert!(matches!(
		standing(std::slice::from_ref(&usenet), MIN_SEEDERS),
		Standing::DeadEnd(_)
	));
	assert!(matches!(decide(&[usenet], &waited()), Decision::Grab(_)));
}

#[test]
fn a_toxic_screen_cannot_be_planned_as_a_pack() {
	let missing = BTreeSet::from([301, 302]);
	let none = BTreeSet::new();
	let packs = [Offer::new(
		"a",
		"Lantern.Harbor.S03.1080p.AI.UPSCALE.x264-MOTHWING",
		10 * GIB,
	)
	.speaking(EN)
	.seeded(40)
	.holding([301, 302])
	.mapped(VALIDATED)
	.ranked(6, 0)
	.rejected([Rejection::FullSeason])];
	let screens = screened(&packs);

	assert_eq!(
		plan_pack(
			&screens[0],
			&context(&missing, &none, &[], Some(4)),
			PackPolicy::default()
		),
		Err(Refusal::NotClean)
	);
}

#[test]
fn a_renumbered_tracker_season_is_noise_until_the_mapper_vouches() {
	let title = "Lantern Harbor / S7 / : 1-10 [WEB-DL 1080p] + Original";
	let unmapped = Offer::new("a", title, 10 * GIB).speaking(EN).seeded(40);
	let mapped = unmapped.clone().mapped(VALIDATED);
	let doubtful = unmapped.clone().mapped(MapperEvidence {
		confident: true,
		counts_agree: false,
	});

	let offers = [unmapped, doubtful, mapped];
	let screens = screened(&offers);

	assert!(screens[0].toxic().contains(&Toxic::Noise));
	assert!(screens[1].toxic().contains(&Toxic::Noise));
	assert!(!screens[2].toxic().contains(&Toxic::Noise));
}

#[test]
fn a_native_multi_season_grab_needs_every_episode_the_pack_holds() {
	let missing = BTreeSet::from([101, 102, 201, 202]);
	let singles = BTreeSet::from([102]);
	let packs = [Offer::new(
		"a",
		"Lantern.Harbor.S01-S02.1080p.WEB-DL.x264-QUILLON",
		10 * GIB,
	)
	.speaking(EN)
	.seeded(40)
	.holding([101, 102, 201, 202])
	.mapped(VALIDATED)
	.ranked(6, 0)
	.rejected([Rejection::MultiSeason])];
	let screens = screened(&packs);

	let partial = plan_pack(
		&screens[0],
		&context(&missing, &singles, &[], Some(5)),
		PackPolicy::default(),
	);
	let whole = plan_pack(
		&screens[0],
		&context(&missing, &BTreeSet::new(), &[], Some(5)),
		PackPolicy::default(),
	);

	assert_eq!(partial.map(|plan| plan.route), Ok(Route::ForcedGrab));
	assert_eq!(whole.map(|plan| plan.route), Ok(Route::Native));
}

#[test]
fn a_wrong_episodes_rejection_does_not_ride_along_with_a_pack_shape() {
	let missing = BTreeSet::from([101, 201]);
	let none = BTreeSet::new();
	let packs = [Offer::new(
		"a",
		"Lantern.Harbor.S01-S02.1080p.WEB-DL.x264-QUILLON",
		10 * GIB,
	)
	.speaking(EN)
	.seeded(40)
	.holding([101, 201])
	.mapped(VALIDATED)
	.ranked(6, 0)
	.rejected([Rejection::MultiSeason, Rejection::WrongEpisodes])];
	let screens = screened(&packs);

	assert_eq!(
		plan_pack(
			&screens[0],
			&context(&missing, &none, &[], Some(5)),
			PackPolicy::default()
		),
		Err(Refusal::Other(BTreeSet::from([Rejection::WrongEpisodes])))
	);
}

const WEB_1080: Quality = Quality {
	source: Some(Source::WebDl),
	resolution: Some(Resolution::Hd1080),
};

fn download(path: &str) -> DownloadFile {
	DownloadFile {
		path: path.to_owned(),
		size: GIB,
		complete: true,
		hint: None,
		media: None,
	}
}

fn target(season: u32, number: u32) -> TargetEpisode {
	TargetEpisode {
		id: u64::from(season * 100 + number),
		number: EpisodeId::new(season, number),
		title: format!("Chapter {season}-{number}"),
		runtime_minutes: Some(45),
		existing: ExistingFile::None,
	}
}

#[test]
fn the_mapper_imports_only_the_episodes_a_pack_grab_requested() {
	let missing = BTreeSet::from([304, 306]);
	let none = BTreeSet::new();
	let packs = [Offer::new(
		"a",
		"Lantern.Harbor.S03.1080p.WEB-DL.x264-QUILLON",
		10 * GIB,
	)
	.speaking(EN)
	.seeded(40)
	.holding([304, 305, 306])
	.mapped(VALIDATED)
	.ranked(6, 0)
	.rejected([Rejection::FullSeason])];
	let screens = screened(&packs);
	let Ok(grab) = plan_pack(
		&screens[0],
		&context(&missing, &none, &[], Some(4)),
		PackPolicy::default(),
	) else {
		panic!("the pack fills two missing episodes");
	};
	let input = ImportInput {
		files: vec![
			download("Pack/Lantern.Harbor.S03E04E05.1080p.WEB-DL.x264-QUILLON.mkv"),
			download("Pack/Lantern.Harbor.S03E06.1080p.WEB-DL.x264-QUILLON.mkv"),
			download("Pack/Lantern.Harbor.S04E01.1080p.WEB-DL.x264-QUILLON.mkv"),
		],
		candidates: Vec::new(),
		episodes: (4..=6)
			.map(|number| target(3, number))
			.chain([target(4, 1)])
			.collect(),
		requested_episodes: Some(grab.handoff.requested.clone()),
		release: GrabbedRelease {
			title: "Lantern.Harbor.S03.1080p.WEB-DL.x264-QUILLON".to_owned(),
			layout: SeasonLayout::from_counts(&[0, 0, 6, 1]),
			series_titles: vec!["Lantern Harbor".to_owned()],
			finished: true,
		},
		profile: QualityProfile {
			order: vec![WEB_1080],
		},
	};

	let imported = plan(&input);

	assert_eq!(grab.handoff.requested, missing);
	assert!(
		imported
			.rows
			.iter()
			.all(|row| row.episode_ids.iter().all(|id| missing.contains(id))),
		"{:?}",
		imported.rows
	);
	let left_out: BTreeSet<u64> = imported
		.out_of_scope
		.iter()
		.flat_map(|out| out.episode_ids.iter().copied())
		.collect();
	assert!(left_out.contains(&401), "{left_out:?}");
	assert!(
		!imported
			.rows
			.iter()
			.any(|row| row.episode_ids.contains(&305))
	);
}

fn upgrade(quality_rank: i32, revision: u32, custom_format_score: i32) -> Incoming {
	Incoming {
		quality_rank,
		revision,
		custom_format_score,
	}
}

#[test]
fn replacement_follows_the_apps_upgrade_rules() {
	let held = file(301, 4, "HDTV-1080p");
	let defaults = UpgradeRules::default();
	let off = UpgradeRules {
		upgrades_allowed: false,
		..defaults
	};
	let cut = UpgradeRules {
		cutoff_rank: 4,
		..defaults
	};
	let no_propers = UpgradeRules {
		propers: false,
		..defaults
	};

	assert!(defaults.replaces(&held, upgrade(6, 1, 0)));
	assert!(!off.replaces(&held, upgrade(6, 1, 0)));
	assert!(!cut.replaces(&held, upgrade(6, 1, 0)));
	assert!(!defaults.replaces(&held, upgrade(2, 2, 500)));
	assert!(defaults.replaces(&held, upgrade(4, 2, 0)));
	assert!(!no_propers.replaces(&held, upgrade(4, 2, 0)));
	assert!(defaults.replaces(&held, upgrade(4, 1, 10)));
	assert!(!off.replaces(&held, upgrade(4, 1, 10)));
	assert!(!defaults.replaces(&held, upgrade(4, 1, 0)));
}

#[test]
fn a_stopgap_that_replaces_a_good_file_needs_approval() {
	let offers = [Offer::new(
		"a",
		"Lantern.Harbor.S03E01.1080p.HDTV.x264-QUILLON",
		2 * GIB,
	)
	.speaking(EN)
	.seeded(40)
	.holding([301])
	.ranked(4, 0)
	.rejected([Rejection::QualityNotWanted])];
	let held = Situation {
		library: vec![file(301, 2, "SDTV")],
		..waited()
	};
	let no_bin = Situation {
		recycle_bin: false,
		..held.clone()
	};

	let stopgap = grab(decide(&offers, &held));
	let unbinned = grab(decide(&offers, &no_bin));

	assert_eq!(stopgap.class, ActionClass::A3);
	assert!(stopgap.approvals.contains(&Approval::ReplacesFiles));
	assert!(!stopgap.approvals.contains(&Approval::NoRecycleBin));
	assert!(unbinned.approvals.contains(&Approval::NoRecycleBin));
}

#[test]
fn a_header_track_the_media_info_left_out_still_counts() {
	let info = FileFacts::from_media_info(
		1,
		&ArrMediaInfo {
			audio_languages: "Russian".to_owned(),
			audio_stream_count: Some(1),
			subtitles: String::new(),
			..ArrMediaInfo::default()
		},
	);
	let header = FileFacts {
		episode: 1,
		audio: vec![
			track(Some(rus()), Some(false)),
			track(Some(eng()), Some(true)),
		],
		tracks_complete: true,
		positional: true,
		heard: Vec::new(),
		subtitles: Vec::new(),
		duration_seconds: Some(2700),
	};

	let merged = info.filled_from(&header);
	let result = check(expectation(true), &BTreeSet::from([1]), &[merged]);

	assert!(result.may_close(), "{result:?}");
	assert_eq!(result.upgrade_wanted, BTreeSet::new());
}

#[test]
fn a_media_info_track_without_its_header_twin_is_not_given_a_default() {
	let info = FileFacts::from_media_info(
		1,
		&ArrMediaInfo {
			audio_languages: "English".to_owned(),
			audio_stream_count: Some(1),
			..ArrMediaInfo::default()
		},
	);

	assert_eq!(info.audio[0].default, None);
}

#[test]
fn the_default_track_decides_what_plays_first() {
	let facts = FileFacts {
		episode: 1,
		audio: vec![
			track(Some(rus()), Some(false)),
			track(Some(eng()), Some(true)),
		],
		tracks_complete: true,
		positional: true,
		heard: Vec::new(),
		subtitles: Vec::new(),
		duration_seconds: Some(2700),
	};

	let result = check(expectation(true), &BTreeSet::from([1]), &[facts]);

	assert_eq!(result.files[0].problems, BTreeSet::new());
}

#[test]
fn an_absent_original_and_an_unknown_one_are_told_apart() {
	let absent = FileFacts {
		episode: 1,
		audio: vec![track(Some(rus()), Some(true))],
		tracks_complete: true,
		positional: true,
		heard: Vec::new(),
		subtitles: vec![Some(eng())],
		duration_seconds: Some(2700),
	};
	let incomplete = FileFacts {
		episode: 2,
		tracks_complete: false,
		positional: true,
		..absent.clone()
	};
	let untagged = FileFacts {
		episode: 3,
		audio: vec![track(None, Some(true))],
		..absent.clone()
	};

	let result = check(
		expectation(true),
		&BTreeSet::from([1, 2, 3, 4]),
		&[absent, incomplete, untagged],
	);

	assert_eq!(
		result.replace,
		Some(Reopening {
			episodes: BTreeSet::from([1]),
			playbook: Playbook::ReplaceRelease,
			class: ActionClass::A2,
		})
	);
	assert_eq!(
		result.verify,
		Some(Reopening {
			episodes: BTreeSet::from([2, 3, 4]),
			playbook: Playbook::NeedsVerification,
			class: ActionClass::A0,
		})
	);
}

fn penalty(name: &str, score: i32, penalty: Penalty) -> FormatScore {
	FormatScore {
		name: name.to_owned(),
		score,
		penalty,
	}
}

const MARKED: &str = "Lantern Harbor / S3 / : 1 [2021, WEB-DL 1080p] + Original";

#[test]
fn the_original_audio_marker_waives_only_a_language_penalty() {
	let language = Offer::new("a", MARKED, 2 * GIB)
		.seeded(40)
		.holding([301])
		.ranked(6, -100)
		.scored_against(0)
		.formats([penalty("Foreign audio", -100, Penalty::Language)])
		.rejected([Rejection::ScoreBelowMinimum]);
	let other = language.clone().ranked(6, -150).formats([
		penalty("Foreign audio", -100, Penalty::Language),
		penalty("Low bitrate", -50, Penalty::Other),
	]);

	let waived = grab(decide(&[language], &waited()));
	let kept = grab(decide(&[other], &waited()));

	assert_eq!(waived.broken, BTreeSet::from([Rule::Language]));
	assert_eq!(waived.class, ActionClass::A2);
	assert_eq!(kept.class, ActionClass::A3);
	assert!(kept.approvals.contains(&Approval::Rule(Rule::Score)));
}

#[test]
fn an_ambiguous_offer_without_language_evidence_is_not_automatic() {
	let silent = Offer::new(
		"a",
		"Lantern.Harbor.S03E01.1080p.HDTV.x264-QUILLON",
		2 * GIB,
	)
	.seeded(40)
	.holding([301])
	.rejected([Rejection::QualityNotWanted]);
	let english = silent.clone().speaking(EN);

	let unverified = grab(decide(&[silent], &waited()));
	let verified = grab(decide(&[english], &waited()));

	assert_eq!(unverified.class, ActionClass::A3);
	assert!(unverified.approvals.contains(&Approval::LanguageUnverified));
	assert_eq!(verified.class, ActionClass::A2);
}

#[test]
fn a_multi_audio_release_that_names_the_original_is_not_refused() {
	let offers = [
		Offer::new(
			"a",
			"Lantern Harbor / S3 / : 1 [2021, WEB-DL 1080p] MULTi + Original",
			2 * GIB,
		)
		.speaking(EN)
		.seeded(40),
		Offer::new(
			"b",
			"Lantern.Harbor.S03E01.MULTi.1080p.WEB-DL.x264-QUILLON",
			2 * GIB,
		)
		.speaking(EN)
		.seeded(40),
	];

	let screens = screened(&offers);

	assert_eq!(screens[0].original_audio(), OriginalAudio::Marked);
	assert!(
		!screens[0].toxic().contains(&Toxic::Multi),
		"{:?}",
		screens[0].toxic()
	);
	assert!(screens[1].toxic().contains(&Toxic::Multi));
}

#[test]
fn only_eligible_peers_of_the_same_shape_are_compared() {
	let offers = [
		Offer::new(
			"a",
			"Lantern.Harbor.S03E01.1080p.WEB-DL.x264-QUILLON",
			2 * GIB,
		)
		.speaking(EN)
		.seeded(40),
		// Marked, but an upscale: it says nothing of where the original audio is
		Offer::new(
			"b",
			"Lantern Harbor / S3 / : 1 [2021, WEB-DL 1080p] AI Upscale + Original",
			2 * GIB,
		)
		.speaking(EN)
		.seeded(40),
		// Packs are much larger per release and do not make a single look small
		Offer::new(
			"c",
			"Lantern.Harbor.S03.1080p.WEB-DL.x264-QUILLON",
			40 * GIB,
		)
		.speaking(EN)
		.seeded(40),
		Offer::new("d", "Lantern.Harbor.S03.1080p.WEB-DL.x264-TALLOW", 42 * GIB)
			.speaking(EN)
			.seeded(40),
		Offer::new("e", "Lantern.Harbor.S03.1080p.WEB-DL.x264-ORCHID", 41 * GIB)
			.speaking(EN)
			.seeded(40),
	];

	let screens = screened(&offers);

	assert!(!screens[1].is_clean(), "{:?}", screens[1].toxic());
	assert_eq!(screens[0].toxic(), &BTreeSet::new());
}

#[test]
fn the_median_and_the_share_hold_at_the_edges() {
	assert_eq!(super::super::hygiene::median(&mut []), None);
	assert_eq!(super::super::hygiene::median(&mut [7]), Some(7));
	assert_eq!(super::super::hygiene::median(&mut [9, 1, 5]), Some(5));
	assert_eq!(super::super::hygiene::median(&mut [8, 2, 4, 6]), Some(5));
	assert_eq!(
		super::super::hygiene::median(&mut [u64::MAX, u64::MAX]),
		Some(u64::MAX)
	);
	assert!(super::super::hygiene::below_share(
		u64::MAX / 50,
		u64::MAX / 10,
		40
	));
	assert!(!super::super::hygiene::below_share(
		u64::MAX / 2,
		u64::MAX / 2,
		40
	));
}

#[test]
fn a_dub_group_matches_whatever_its_case_or_accents() {
	let policy = HygienePolicy::default().with_dub_groups(["VOXDÜB"]);
	let offers = [Offer::new(
		"a",
		"Lantern.Harbor.S03E01.1080p.WEB-DL.x264-VoxDub",
		2 * GIB,
	)
	.speaking(EN)
	.seeded(40)];

	let screens = screen(&offers, &HARBOR, &aliases(), &policy);

	assert!(screens[0].toxic().contains(&Toxic::DubGroup));
}

#[test]
fn searches_before_the_dead_end_do_not_count() {
	let offers = [Offer::new(
		"a",
		"Lantern.Harbor.S03E01.1080p.HDTV.x264-QUILLON",
		2 * GIB,
	)
	.speaking(EN)
	.seeded(40)
	.holding([301])
	.rejected([Rejection::QualityNotWanted])];
	let stale = Situation {
		rejected_searches: vec![days_ago(25), days_ago(22)],
		..waited()
	};

	assert!(matches!(
		decide(&offers, &stale),
		Decision::Wait {
			searches_needed: 2,
			..
		}
	));
}

fn entry() -> LedgerEntry {
	LedgerEntry {
		guid: "a".to_owned(),
		title: "Lantern.Harbor.S03E01.1080p.HDTV.x264-QUILLON".to_owned(),
		episodes: BTreeSet::from([301, 302]),
		broken: BTreeSet::from([Rule::Hdtv]),
		class: ActionClass::A2,
		filled_now: false,
		grabbed_at: days_ago(40),
		checked_at: None,
		upgraded_at: None,
	}
}

#[test]
fn a_ledger_entry_is_rechecked_monthly() {
	let mut ledger = vec![entry()];

	let due = recheck_due(&ledger, T0, STOPGAP_RECHECK_EVERY).len();
	ledger[0].checked(days_ago(10));
	let after_check = recheck_due(&ledger, T0, STOPGAP_RECHECK_EVERY).len();

	assert_eq!((due, after_check), (1, 0));
}

#[test]
fn a_ledger_entry_retires_only_on_a_verified_covering_upgrade() {
	let good = InstalledUpgrade {
		episodes: BTreeSet::from([301, 302]),
		installed_at: days_ago(5),
		broken: BTreeSet::new(),
		passed_file_check: true,
	};
	let partial = InstalledUpgrade {
		episodes: BTreeSet::from([301]),
		..good.clone()
	};
	let earlier = InstalledUpgrade {
		installed_at: days_ago(50),
		..good.clone()
	};
	let another_stopgap = InstalledUpgrade {
		broken: BTreeSet::from([Rule::Hd720]),
		..good.clone()
	};
	let unchecked = InstalledUpgrade {
		passed_file_check: false,
		..good.clone()
	};

	let refused: Vec<bool> = [partial, earlier, another_stopgap, unchecked]
		.iter()
		.map(|upgrade| entry().retire(upgrade))
		.collect();
	let mut retired = entry();

	assert_eq!(refused, [false; 4]);
	assert!(retired.retire(&good));
	assert_eq!(retired.upgraded_at, Some(days_ago(5)));
}

#[test]
fn an_unmapped_title_match_is_low_confidence() {
	let pack = Offer::new(
		"a",
		"Lantern.Harbor.2019.S03.1080p.WEB-DL.x264-QUILLON",
		10 * GIB,
	)
	.speaking(EN)
	.holding([301, 302]);
	let mapped = pack.clone().mapped(VALIDATED);
	let matched = aliases().match_release(&pack.parsed);

	assert_eq!(
		Confidence::of(&matched, &HARBOR, &pack),
		Some(Confidence::Low)
	);
	assert_eq!(
		Confidence::of(&matched, &HARBOR, &mapped),
		Some(Confidence::High)
	);
}

#[test]
fn a_forced_grab_asks_the_app_to_override_with_the_release_quality_and_languages() {
	let offer = Offer::new(
		"a",
		"Lantern.Harbor.S03.1080p.WEB-DL.x264-QUILLON",
		10 * GIB,
	)
	.speaking(EN);

	let request = ForcedGrabRequest::new(1, &offer, BTreeSet::from([301]));

	assert_eq!(
		request.map(|request| (request.should_override, request.quality, request.languages)),
		Some((true, WEB_1080, EN.to_vec()))
	);
}

fn velvet(id: u64, first: u16, last: Option<u16>) -> SeriesIdentity {
	SeriesIdentity {
		id,
		title: "Velvet Orchard".to_owned(),
		years: Some(ShowYears { first, last }),
		..SeriesIdentity::default()
	}
}

#[test]
fn a_release_range_overlapping_the_run_is_inside_it() {
	let target = velvet(10, 2004, Some(2010));
	let claims = Claims {
		release: Some(parse(
			"Velvet Orchard / S1, 2 / : 1-20 [2003-2006, WEB-DL 1080p] + Original",
		)),
		..Claims::default()
	};

	let verdict = guard(&target, &[], &claims);

	assert_eq!(verdict, Verdict::Clear);
}

#[test]
fn siblings_come_back_in_order() {
	let target = velvet(10, 1998, Some(2004));
	let claims = Claims {
		release: Some(parse(
			"Velvet.Orchard.2024.S01E01.1080p.WEB-DL.x264-QUILLON",
		)),
		..Claims::default()
	};

	let Verdict::Hold(collision) = guard(
		&target,
		&[
			velvet(12, 2024, None),
			velvet(11, 2023, None),
			velvet(12, 2024, None),
		],
		&claims,
	) else {
		panic!("the year is a sibling's");
	};

	assert_eq!(collision.siblings, [11, 12]);
}

#[test]
fn only_an_embedded_date_before_the_air_year_is_a_clue() {
	let claims = |year, source| Claims {
		file_date: Some(FileDate { year, source }),
		aired_year: Some(2020),
		..Claims::default()
	};
	let clues = |claims: &Claims| match guard(
		&velvet(10, 2019, None),
		&[velvet(11, 1990, Some(1995))],
		claims,
	) {
		Verdict::Hold(collision) => collision.clues,
		Verdict::Clear => BTreeSet::new(),
	};

	assert_eq!(
		clues(&claims(2018, DateSource::Embedded)),
		BTreeSet::from([Clue::FileYearOff {
			files: 2018,
			aired: 2020
		}])
	);
	assert_eq!(
		clues(&claims(2018, DateSource::FileSystem)),
		BTreeSet::new()
	);
	assert_eq!(clues(&claims(2023, DateSource::Embedded)), BTreeSet::new());
}

#[test]
fn every_typed_reason_maps_to_its_exact_rejection() {
	let expected = [
		(TypedReason::QualityNotWanted, Rejection::QualityNotWanted),
		(TypedReason::BelowMinimumSize, Rejection::BelowMinimumSize),
		(TypedReason::AboveMaximumSize, Rejection::AboveMaximumSize),
		(
			TypedReason::CustomFormatMinimumScore,
			Rejection::ScoreBelowMinimum,
		),
		(TypedReason::WantedLanguage, Rejection::Language),
		(TypedReason::FullSeason, Rejection::FullSeason),
		(TypedReason::MultiSeason, Rejection::MultiSeason),
		(TypedReason::WrongSeason, Rejection::WrongEpisodes),
		(TypedReason::UnknownSeries, Rejection::UnknownSeries),
		(TypedReason::UnableToParse, Rejection::Unparseable),
		(TypedReason::QueueHigherPreference, Rejection::InQueue),
		(TypedReason::QueueCustomFormatScore, Rejection::InQueue),
		(TypedReason::QueueHigherRevision, Rejection::InQueue),
		(TypedReason::QueueCutoffMet, Rejection::InQueue),
		(TypedReason::QueueCustomFormatCutoffMet, Rejection::InQueue),
		(
			TypedReason::QueueCustomFormatScoreIncrement,
			Rejection::InQueue,
		),
		(TypedReason::QueueUpgradesNotAllowed, Rejection::InQueue),
		(TypedReason::DiskHigherPreference, Rejection::ExistingFile),
		(TypedReason::DiskCustomFormatScore, Rejection::ExistingFile),
		(TypedReason::DiskHigherRevision, Rejection::ExistingFile),
		(TypedReason::DiskCutoffMet, Rejection::ExistingFile),
		(
			TypedReason::DiskCustomFormatCutoffMet,
			Rejection::ExistingFile,
		),
		(
			TypedReason::DiskCustomFormatScoreIncrement,
			Rejection::ExistingFile,
		),
		(TypedReason::DiskUpgradesNotAllowed, Rejection::ExistingFile),
		(TypedReason::DiskNotUpgrade, Rejection::NotAnUpgrade),
		(
			TypedReason::QualityUpgradesDisabled,
			Rejection::ExistingFile,
		),
		(TypedReason::MinimumSeeders, Rejection::NoSeeders),
		(TypedReason::UnknownRuntime, Rejection::RuntimeUnknown),
	];
	let v5 = sonarr(Some(5));

	let mapped: Vec<(TypedReason, Option<Rejection>)> = TypedReason::ALL
		.into_iter()
		.map(|reason| (reason, typed_rejection(v5, reason.as_str())))
		.collect();
	let expected: Vec<(TypedReason, Option<Rejection>)> = expected
		.into_iter()
		.map(|(reason, rejection)| (reason, Some(rejection)))
		.collect();

	assert_eq!(mapped, expected);
	assert_eq!(typed_rejection(sonarr(Some(4)), "FullSeason"), None);
	assert_eq!(typed_rejection(sonarr(None), "FullSeason"), None);
	assert_eq!(typed_rejection(v5, "SomethingNew"), None);
}

#[test]
fn dead_end_advice_lists_only_rules_the_profile_applied() {
	let offers = [
		Offer::new("a", "Lantern.Harbor.S03E01.1080p.HDTV.x265-TALLOW", 2 * GIB)
			.speaking(EN)
			.seeded(40)
			.holding([301])
			.rejected([Rejection::QualityNotWanted]),
	];

	let Standing::DeadEnd(dead_end) = standing(&offers, MIN_SEEDERS) else {
		panic!("the profile rejects the only offer");
	};
	let stopgap = grab(decide(&offers, &waited()));

	assert_eq!(dead_end.unblock, [BTreeSet::from([Rule::Hdtv])]);
	assert_eq!(
		offers[0].override_rules(),
		Some(BTreeSet::from([Rule::Hdtv]))
	);
	assert_eq!(stopgap.broken, BTreeSet::from([Rule::Hdtv, Rule::X265]));
	assert_eq!(
		stopgap.approvals,
		BTreeSet::from([Approval::Rule(Rule::X265)])
	);
}

#[test]
fn a_seeder_floor_below_five_is_raised_to_five() {
	let offers = [Offer::new(
		"a",
		"Lantern.Harbor.S03E01.1080p.HDTV.x264-QUILLON",
		2 * GIB,
	)
	.speaking(EN)
	.seeded(3)
	.rejected([Rejection::QualityNotWanted])];
	let lax = HygienePolicy {
		min_seeders: 1,
		..HygienePolicy::default()
	};

	let screens = screen(&offers, &HARBOR, &aliases(), &lax);

	assert_eq!(standing(&offers, 1), Standing::NoRelease);
	assert_eq!(standing(&offers, 0), Standing::NoRelease);
	assert!(screens[0].toxic().contains(&Toxic::FewSeeders));
}

#[test]
fn an_unmapped_pack_stopgap_needs_approval_unless_its_import_is_scoped() {
	let offers = [
		Offer::new("a", "Lantern.Harbor.S03.1080p.HDTV.x264-QUILLON", 10 * GIB)
			.speaking(EN)
			.seeded(40)
			.rejected([Rejection::QualityNotWanted]),
	];
	let library = vec![file(302, 2, "SDTV")];
	let unscoped = Situation {
		library: library.clone(),
		..waited()
	};
	let scoped = Situation {
		library,
		import_scoped: true,
		..waited()
	};

	let held = grab(decide(&offers, &unscoped));
	let automatic = grab(decide(&offers, &scoped));

	assert_eq!(held.class, ActionClass::A3);
	assert_eq!(held.approvals, BTreeSet::from([Approval::UnknownScope]));
	assert_eq!(automatic.class, ActionClass::A2);
	assert_eq!(automatic.preview.fills, BTreeSet::from([301]));
}

#[test]
fn a_pack_mapped_without_validation_needs_approval() {
	let pack = Offer::new("a", "Lantern.Harbor.S03.1080p.HDTV.x264-QUILLON", 10 * GIB)
		.speaking(EN)
		.seeded(40)
		.holding([301, 302])
		.rejected([Rejection::QualityNotWanted]);
	let doubtful = [pack.clone().mapped(MapperEvidence {
		confident: true,
		counts_agree: false,
	})];
	let validated = [pack.mapped(VALIDATED)];

	assert!(
		grab(decide(&doubtful, &waited()))
			.approvals
			.contains(&Approval::UnknownScope)
	);
	assert_eq!(grab(decide(&validated, &waited())).class, ActionClass::A2);
}

#[test]
fn unaligned_media_info_tags_never_tag_an_untagged_header_track() {
	let info = FileFacts::from_media_info(
		1,
		&ArrMediaInfo {
			audio_languages: "Russian".to_owned(),
			audio_stream_count: Some(2),
			..ArrMediaInfo::default()
		},
	);
	let header = FileFacts {
		episode: 1,
		audio: vec![track(None, Some(true)), track(Some(rus()), Some(false))],
		tracks_complete: true,
		positional: true,
		heard: Vec::new(),
		subtitles: Vec::new(),
		duration_seconds: Some(2700),
	};

	let merged = info.clone().filled_from(&header);
	let reversed = header.clone().filled_from(&info);
	let result = check(
		expectation(true),
		&BTreeSet::from([1]),
		std::slice::from_ref(&merged),
	);

	assert!(!info.positional);
	assert_eq!(info.audio, vec![AudioFact::unknown(); 2]);
	assert_eq!(info.heard, [rus()]);
	assert_eq!(merged.audio, header.audio);
	assert_eq!(reversed.audio, header.audio);
	assert_eq!(result.replace, None);
	assert_eq!(
		result.verify.map(|verify| verify.episodes),
		Some(BTreeSet::from([1]))
	);
}

#[test]
fn a_language_penalty_is_waived_only_when_adding_it_back_reaches_the_minimum() {
	let base = || {
		Offer::new("a", MARKED, 2 * GIB)
			.seeded(40)
			.holding([301])
			.rejected([Rejection::ScoreBelowMinimum])
	};
	let foreign = || penalty("Foreign audio", -100, Penalty::Language);
	let short_of_minimum = base()
		.ranked(6, -100)
		.scored_against(50)
		.formats([foreign()]);
	let partial_breakdown = base()
		.ranked(6, -300)
		.scored_against(0)
		.formats([foreign()]);
	let unknown_minimum = base().ranked(6, -100).formats([foreign()]);
	let enough = base()
		.ranked(6, -100)
		.scored_against(0)
		.formats([foreign()]);

	let rules = |offer: &Offer| offer.override_rules().unwrap_or_default();

	assert_eq!(
		rules(&short_of_minimum),
		BTreeSet::from([Rule::Score, Rule::Language])
	);
	assert_eq!(
		rules(&partial_breakdown),
		BTreeSet::from([Rule::Score, Rule::Language])
	);
	assert_eq!(
		rules(&unknown_minimum),
		BTreeSet::from([Rule::Score, Rule::Language])
	);
	assert_eq!(rules(&enough), BTreeSet::from([Rule::Language]));
	assert_eq!(
		grab(decide(&[short_of_minimum], &waited())).class,
		ActionClass::A3
	);
	assert_eq!(grab(decide(&[enough], &waited())).class, ActionClass::A2);
}

#[test]
fn a_pack_with_no_episode_count_stays_out_of_the_size_median() {
	let counted = |guid: &str, gib: u64| {
		Offer::new(
			guid,
			"Lantern.Harbor.S03.1080p.WEB-DL.x264-QUILLON",
			gib * GIB,
		)
		.speaking(EN)
		.seeded(40)
		.holding(301..=310)
	};
	let uncounted = |guid: &str| {
		Offer::new(
			guid,
			"Lantern.Harbor.S03.1080p.WEB-DL.x264-TALLOW",
			40 * GIB,
		)
		.speaking(EN)
		.seeded(40)
	};
	let offers = [
		counted("a", 10),
		counted("b", 10),
		counted("c", 10),
		counted("d", 6),
		uncounted("u1"),
		uncounted("u2"),
		uncounted("u3"),
		uncounted("u4"),
	];

	let screens = screened(&offers);

	assert!(
		screens
			.iter()
			.all(|screen| !screen.toxic().contains(&Toxic::Undersized)),
		"{screens:?}"
	);
	assert_eq!(offers[4].known_episode_count(), None);
}

#[test]
fn a_caller_high_confidence_does_not_stand_without_mapper_evidence() {
	let missing = BTreeSet::from([301, 302, 303]);
	let none = BTreeSet::new();
	let pack = Offer::new(
		"a",
		"Lantern Harbor / S3 / : 1-3 of 10 [2021, WEB-DL 1080p] + Original",
		5 * GIB,
	)
	.speaking(EN)
	.seeded(10)
	.holding(301..=303)
	.ranked(6, 0)
	.rejected([Rejection::UnknownSeries]);
	let packs = [
		pack.clone(),
		pack.clone().mapped(MapperEvidence {
			confident: true,
			counts_agree: false,
		}),
		pack.mapped(VALIDATED),
	];
	let screens = screened(&packs);

	let plans: Vec<_> = screens
		.iter()
		.map(|screen| {
			plan_pack(
				screen,
				&context(&missing, &none, &[], Some(4)),
				PackPolicy::default(),
			)
			.map(|plan| (plan.class, plan.approvals))
		})
		.collect();

	let low = Ok((
		ActionClass::A3,
		BTreeSet::from([PackApproval::LowConfidence]),
	));
	assert_eq!(
		plans,
		[low.clone(), low, Ok((ActionClass::A2, BTreeSet::new()))]
	);
}

#[test]
fn a_score_rejection_already_at_the_minimum_keeps_the_score_rule() {
	let contradictory = Offer::new("a", MARKED, 2 * GIB)
		.seeded(40)
		.holding([301])
		.ranked(6, 0)
		.scored_against(0)
		.formats([penalty("Neutral tag", 0, Penalty::Other)])
		.rejected([Rejection::ScoreBelowMinimum]);

	let stopgap = grab(decide(std::slice::from_ref(&contradictory), &waited()));

	assert_eq!(
		contradictory.override_rules(),
		Some(BTreeSet::from([Rule::Score]))
	);
	assert_eq!(stopgap.class, ActionClass::A3);
	assert!(stopgap.approvals.contains(&Approval::Rule(Rule::Score)));
}

#[test]
fn an_undersized_dated_single_is_flagged() {
	let dated = |guid: &str, group: &str, size: u64| {
		Offer::new(
			guid,
			&format!("Lantern.Harbor.2026.03.14.1080p.WEB-DL.x264-{group}"),
			size,
		)
		.speaking(EN)
		.seeded(40)
	};
	let offers = [
		dated("a", "QUILLON", 2 * GIB),
		dated("b", "TALLOW", 2 * GIB),
		dated("c", "ORCHID", 2 * GIB),
		dated("thin", "FENWICK", 300 * MIB),
	];

	let screens = screened(&offers);

	assert_eq!(offers[3].known_episode_count(), Some(1));
	assert!(
		screens[3].toxic().contains(&Toxic::Undersized),
		"{:?}",
		screens[3].toxic()
	);
	assert!(!screens[0].toxic().contains(&Toxic::Undersized));
}
