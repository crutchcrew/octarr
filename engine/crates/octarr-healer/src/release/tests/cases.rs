//! Single rules, one at a time, and their edges.

use std::collections::BTreeSet;

use super::*;
use crate::classify::{App, AppVersion, Facts, Message, Origin, Source as MessageSource, classify};
use crate::diagnose::ActionClass;
use crate::media::LanguageCode;
use crate::state::Fact;
use crate::titles::{Numbering, parse};

fn eng() -> LanguageCode {
	language_code("eng").unwrap_or(LanguageCode::UNDETERMINED)
}

#[test]
fn no_seeded_release_is_no_dead_end() {
	let offers = [
		Offer::new("a", "Lantern.Harbor.S01E01.1080p.HDTV.x264-Q", GIB)
			.speaking(EN)
			.seeded(0)
			.rejected([Rejection::QualityNotWanted]),
	];

	assert_eq!(standing(&offers, MIN_SEEDERS), Standing::NoRelease);
	assert_eq!(standing(&[], MIN_SEEDERS), Standing::NoRelease);
}

#[test]
fn an_accepted_release_is_no_dead_end() {
	let offers = [
		Offer::new("a", "Lantern.Harbor.S01E01.1080p.HDTV.x264-Q", GIB)
			.speaking(EN)
			.seeded(9)
			.rejected([Rejection::QualityNotWanted]),
		Offer::new("b", "Lantern.Harbor.S01E01.1080p.WEB-DL.x264-Q", GIB)
			.speaking(EN)
			.seeded(9),
	];

	assert_eq!(standing(&offers, MIN_SEEDERS), Standing::Viable);
}

#[test]
fn a_rejection_outside_the_profile_is_no_dead_end_yet() {
	let offers = [
		Offer::new("a", "Lantern.Harbor.S01.1080p.WEB-DL.x264-Q", GIB)
			.speaking(EN)
			.seeded(9)
			.rejected([Rejection::FullSeason, Rejection::ExistingFile]),
		Offer::new("b", "Lantern.Harbor.S01E01.1080p.HDTV.x264-Q", GIB)
			.speaking(EN)
			.seeded(9)
			.rejected([Rejection::QualityNotWanted]),
	];

	assert_eq!(
		standing(&offers, MIN_SEEDERS),
		Standing::Blocked {
			reasons: BTreeSet::from([Rejection::FullSeason, Rejection::ExistingFile]),
		}
	);
}

#[test]
fn the_rules_a_rejection_breaks_follow_the_title() {
	let rules = |title: &str, rejections: &[Rejection]| {
		Offer::new("a", title, GIB)
			.rejected(rejections.iter().copied())
			.override_rules()
			.unwrap_or_default()
	};

	assert_eq!(
		rules(
			"Show.S01E01.480p.WEB-DL.x264-Q",
			&[Rejection::QualityNotWanted]
		),
		BTreeSet::from([Rule::StandardDefinition])
	);
	assert_eq!(
		rules(
			"Show.S01E01.2160p.WEB-DL.x264-Q",
			&[Rejection::QualityNotWanted]
		),
		BTreeSet::from([Rule::OtherQuality])
	);
	assert_eq!(
		rules(
			"Show.S01E01.1080p.WEB-DL.x264-Q",
			&[Rejection::ScoreBelowMinimum]
		),
		BTreeSet::from([Rule::Score])
	);
	assert_eq!(
		rules(
			"Show.S01E01.1080p.WEB-DL.x265-Q",
			&[Rejection::AboveMaximumSize]
		),
		BTreeSet::from([Rule::SizeCap])
	);
	assert_eq!(
		Offer::new("a", "Show.S01E01.1080p.WEB-DL.x265-Q", GIB)
			.rejected([Rejection::InQueue])
			.override_rules(),
		None
	);
}

#[test]
fn a_stopgap_below_five_mib_a_minute_asks() {
	// 45 minutes at 4 MiB a minute
	let offers = [
		Offer::new("a", "Lantern.Harbor.S03E04.1080p.WEB-DL.x264-Q", 180 * MIB)
			.speaking(EN)
			.seeded(9)
			.rejected([Rejection::BelowMinimumSize]),
	];
	let unknown_runtime = Situation {
		runtime_minutes: None,
		..waited()
	};

	let Decision::Grab(known) = decide(&offers, &waited()) else {
		panic!("a stopgap");
	};
	let Decision::Grab(unknown) = decide(&offers, &unknown_runtime) else {
		panic!("a stopgap");
	};

	assert_eq!(known.approvals, BTreeSet::from([Approval::BelowSizeFloor]));
	assert_eq!(
		unknown.approvals,
		BTreeSet::from([Approval::BelowSizeFloor])
	);
	assert_eq!(known.class, ActionClass::A3);
}

#[test]
fn fill_now_skips_the_wait_and_never_the_candidate_rules() {
	let offers = [
		Offer::new("ai", "Lantern.Harbor.S03E01.1080p.AI.UPSCALE.x264-M", GIB)
			.speaking(EN)
			.seeded(9)
			.rejected([Rejection::QualityNotWanted]),
		Offer::new("tv", "Lantern.Harbor.S03E01.1080p.HDTV.x264-Q", GIB)
			.speaking(EN)
			.seeded(9)
			.rejected([Rejection::QualityNotWanted]),
	];
	let now = Situation {
		dead_end_since: T0,
		released_at: Some(T0),
		rejected_searches: Vec::new(),
		fill_now: true,
		..waited()
	};
	let not_now = Situation {
		fill_now: false,
		..now.clone()
	};

	let Decision::Grab(stopgap) = decide(&offers, &now) else {
		panic!("fill now grabs at once");
	};
	let only_toxic = decide(&offers[..1], &now);

	assert_eq!(stopgap.guid, "tv");
	assert!(stopgap.filled_now);
	assert!(matches!(decide(&offers, &not_now), Decision::Wait { .. }));
	assert_eq!(
		only_toxic,
		Decision::NoCandidate {
			refused: vec![(0, BTreeSet::from([Toxic::UpscaleKeyword]))],
		}
	);
}

#[test]
fn the_wait_counts_from_the_release_when_it_came_after_the_dead_end() {
	let offers = [
		Offer::new("tv", "Lantern.Harbor.S03E01.1080p.HDTV.x264-Q", GIB)
			.speaking(EN)
			.seeded(9)
			.rejected([Rejection::QualityNotWanted]),
	];
	let late_release = Situation {
		dead_end_since: days_ago(30),
		released_at: Some(days_ago(3)),
		..waited()
	};

	assert_eq!(
		decide(&offers, &late_release),
		Decision::Wait {
			until: Some(days_ago(3).saturating_add(DAY * 14)),
			searches_needed: 0,
		}
	);
}

#[test]
fn two_searches_close_together_are_not_enough() {
	let offers = [
		Offer::new("tv", "Lantern.Harbor.S03E01.1080p.HDTV.x264-Q", GIB)
			.speaking(EN)
			.seeded(9)
			.rejected([Rejection::QualityNotWanted]),
	];
	let close = Situation {
		rejected_searches: vec![days_ago(2), days_ago(2).saturating_add(DAY / 2)],
		..waited()
	};

	assert_eq!(
		decide(&offers, &close),
		Decision::Wait {
			until: None,
			searches_needed: 1,
		}
	);
}

#[test]
fn the_ledger_reports_a_stopgap_never_upgraded_after_ninety_days() {
	let offer = Offer::new("tv", "Lantern.Harbor.S03E01.1080p.HDTV.x264-Q", GIB)
		.speaking(EN)
		.seeded(9)
		.rejected([Rejection::QualityNotWanted]);
	let Decision::Grab(stopgap) = decide(std::slice::from_ref(&offer), &waited()) else {
		panic!("a stopgap");
	};
	let old = LedgerEntry::record(&stopgap, &offer, [301], days_ago(91));
	let young = LedgerEntry::record(&stopgap, &offer, [302], days_ago(10));
	let upgraded = LedgerEntry {
		upgraded_at: Some(days_ago(1)),
		..LedgerEntry::record(&stopgap, &offer, [303], days_ago(120))
	};
	let ledger = [young, old.clone(), upgraded];

	let report = overdue(&ledger, T0, STOPGAP_REPORT_AFTER);

	assert_eq!(report, [&old]);
	assert_eq!(old.broken, BTreeSet::from([Rule::Hdtv]));
	assert_eq!(old.title, offer.title);
}

#[test]
fn a_profile_that_contradicts_itself_is_linted_first() {
	let profile = ProfileShape {
		allowed_tiers: 1,
		upgrades_allowed: false,
		fallback_tier: false,
		min_score: 100,
		max_reachable_score: 40,
		min_mib_per_minute: Some(20),
		max_mib_per_minute: Some(20),
	};
	let healthy = ProfileShape {
		allowed_tiers: 4,
		upgrades_allowed: true,
		fallback_tier: true,
		min_score: 0,
		max_reachable_score: 40,
		min_mib_per_minute: Some(5),
		max_mib_per_minute: Some(400),
	};

	assert_eq!(
		lint(&profile),
		[
			Lint::UnreachableScore,
			Lint::EmptySizeWindow,
			Lint::SingleTier,
			Lint::UpgradesOff,
			Lint::NoFallbackTier,
		]
	);
	assert_eq!(lint(&healthy), []);
	assert_eq!(lint(&ProfileShape::default())[0], Lint::NoTier);
}

#[test]
fn a_classified_rejection_keeps_the_pack_shapes_apart() {
	let origin = Origin {
		app: App::Sonarr,
		version: Some(AppVersion::new(4, 0, 0, 0)),
	};
	let facts = Facts {
		has_file: Fact::Known(false),
	};
	let read = |text: &str| -> Vec<Rejection> {
		classify(
			origin,
			facts,
			&[Message::new(MessageSource::ReleaseRejection, text)],
		)
		.findings
		.iter()
		.filter_map(Rejection::from_finding)
		.collect()
	};

	assert_eq!(read("Full season pack"), [Rejection::FullSeason]);
	assert_eq!(
		read("Multi-season releases are not supported"),
		[Rejection::MultiSeason]
	);
	assert_eq!(read("Wrong season"), [Rejection::WrongEpisodes]);
	assert_eq!(read("Not an upgrade"), [Rejection::NotAnUpgrade]);
	assert_eq!(
		read("HDTV-720p is not wanted in profile"),
		[Rejection::QualityNotWanted]
	);
}

#[test]
fn typed_reasons_are_read_only_on_an_app_that_sends_them() {
	let v5 = Capabilities {
		app: App::Sonarr,
		version: Some(AppVersion::new(5, 0, 1, 0)),
	};
	let v4 = Capabilities {
		version: Some(AppVersion::new(4, 0, 20, 0)),
		..v5
	};
	let unprobed = Capabilities {
		version: None,
		..v5
	};
	let radarr = Capabilities {
		app: App::Radarr,
		..v5
	};

	assert_eq!(
		typed_rejection(v5, "CustomFormatMinimumScore"),
		Some(Rejection::ScoreBelowMinimum)
	);
	assert_eq!(
		typed_rejection(v5, "DiskNotUpgrade"),
		Some(Rejection::NotAnUpgrade)
	);
	assert_eq!(
		typed_rejection(v5, "QueueCutoffMet"),
		Some(Rejection::InQueue)
	);
	assert_eq!(typed_rejection(v5, "SomethingNew"), None);
	assert_eq!(typed_rejection(v4, "FullSeason"), None);
	assert_eq!(typed_rejection(unprobed, "FullSeason"), None);
	assert!(!radarr.native_multi_season());
	assert!(v5.native_multi_season());
}

#[test]
fn an_untagged_stereo_track_is_unknown_and_keeps_the_incident_open() {
	let expectation = Expectation {
		original: eng(),
		runtime_minutes: Some(45),
		recycle_bin: false,
	};
	let untagged = FileFacts {
		episode: 5,
		audio: vec![AudioFact {
			language: None,
			channels: Some(2),
			default: Some(true),
		}],
		tracks_complete: true,
		positional: true,
		heard: Vec::new(),
		subtitles: Vec::new(),
		duration_seconds: Some(2700),
	};

	let result = check(expectation, &BTreeSet::from([5]), &[untagged]);

	assert_eq!(
		result.verify,
		Some(Reopening {
			episodes: BTreeSet::from([5]),
			playbook: Playbook::NeedsVerification,
			class: ActionClass::A0,
		})
	);
}

#[test]
fn a_missing_file_and_a_dub_without_a_recycle_bin_ask_the_owner() {
	let expectation = Expectation {
		original: eng(),
		runtime_minutes: None,
		recycle_bin: false,
	};
	let dub = FileFacts::from_media_info(
		1,
		&ArrMediaInfo {
			audio_languages: "fra".to_owned(),
			audio_stream_count: Some(1),
			subtitles: "fra".to_owned(),
			..ArrMediaInfo::default()
		},
	);

	let result = check(expectation, &BTreeSet::from([1, 2]), &[dub]);

	assert_eq!(
		result.replace,
		Some(Reopening {
			episodes: BTreeSet::from([1]),
			playbook: Playbook::ReplaceRelease,
			class: ActionClass::A3,
		})
	);
	assert_eq!(
		result.verify,
		Some(Reopening {
			episodes: BTreeSet::from([2]),
			playbook: Playbook::NeedsVerification,
			class: ActionClass::A0,
		})
	);
}

#[test]
fn a_foreign_first_or_short_file_with_the_original_closes_with_an_upgrade_wanted() {
	let expectation = Expectation {
		original: eng(),
		runtime_minutes: Some(45),
		recycle_bin: true,
	};
	let foreign_first = FileFacts::from_media_info(
		1,
		&ArrMediaInfo {
			audio_languages: "French/English".to_owned(),
			audio_stream_count: Some(2),
			subtitles: "French".to_owned(),
			run_time: "45:00".to_owned(),
			..ArrMediaInfo::default()
		},
	);
	let short = FileFacts::from_media_info(
		2,
		&ArrMediaInfo {
			audio_languages: "eng".to_owned(),
			run_time: "20:00".to_owned(),
			..ArrMediaInfo::default()
		},
	);

	let result = check(
		expectation,
		&BTreeSet::from([1, 2]),
		&[foreign_first, short],
	);

	assert!(result.may_close());
	assert_eq!(result.upgrade_wanted, BTreeSet::from([1, 2]));
	assert_eq!(
		result.files[0].problems,
		BTreeSet::from([Problem::ForeignFirstWithoutEnglishSubtitles])
	);
	assert_eq!(result.files[1].problems, BTreeSet::from([Problem::Short]));
}

#[test]
fn header_facts_fill_what_the_media_info_left_out() {
	let info = FileFacts::from_media_info(
		1,
		&ArrMediaInfo {
			audio_languages: String::new(),
			audio_stream_count: Some(2),
			..ArrMediaInfo::default()
		},
	);
	let header = FileFacts {
		episode: 1,
		audio: vec![
			AudioFact {
				language: language_code("rus"),
				channels: Some(2),
				default: Some(false),
			},
			AudioFact {
				language: language_code("en"),
				channels: Some(6),
				default: Some(false),
			},
		],
		tracks_complete: true,
		positional: true,
		heard: Vec::new(),
		subtitles: vec![language_code("eng")],
		duration_seconds: Some(2600),
	};

	let merged = info.filled_from(&header);

	assert_eq!(merged.audio[1].language, Some(eng()));
	assert_eq!(merged.duration_seconds, Some(2600));
	assert_eq!(merged.subtitles, [Some(eng())]);
}

#[test]
fn language_names_codes_and_title_languages_agree() {
	assert_eq!(language_code("English"), Some(eng()));
	assert_eq!(language_code(" en "), Some(eng()));
	assert_eq!(language_code("und"), None);
	assert_eq!(
		title_language_code(crate::titles::Language::English),
		Some(eng())
	);
	assert_eq!(
		title_language_code(crate::titles::Language::German),
		language_code("ger")
	);
}

#[test]
fn an_id_that_names_another_show_holds_the_import_on_its_own() {
	let target = SeriesIdentity {
		id: 1,
		title: "Lantern Harbor".to_owned(),
		tvdb_id: Some(500),
		..SeriesIdentity::default()
	};
	let claims = Claims {
		tvdb_id: Some(501),
		..Claims::default()
	};
	let agreeing = Claims {
		tvdb_id: Some(500),
		..Claims::default()
	};

	let Verdict::Hold(collision) = guard(&target, &[], &claims) else {
		panic!("held");
	};

	assert_eq!(
		collision.clues,
		BTreeSet::from([Clue::IdDiffers(IdKind::Tvdb)])
	);
	assert_eq!(guard(&target, &[], &agreeing), Verdict::Clear);
}

#[test]
fn a_clue_without_a_same_title_sibling_does_not_hold() {
	let target = SeriesIdentity {
		id: 1,
		title: "Lantern Harbor".to_owned(),
		runtime_minutes: Some(45),
		..SeriesIdentity::default()
	};
	let other = SeriesIdentity {
		id: 2,
		title: "Quiet Meridian".to_owned(),
		..SeriesIdentity::default()
	};
	let claims = Claims {
		runtime_minutes: Some(22),
		..Claims::default()
	};

	assert_eq!(guard(&target, &[other], &claims), Verdict::Clear);
}

#[test]
fn a_series_whose_releases_count_through_the_show_is_proposed_as_anime() {
	let absolute: Vec<_> = (1..=4)
		.map(|episode| parse(&format!("[Q] Lantern Harbor - {episode:03} [1080p].mkv")))
		.collect();
	let numbering: Vec<Numbering> = absolute.iter().map(|release| release.numbering).collect();

	let proposal = propose_type(SeriesType::Standard, &absolute, 0);

	assert!(
		numbering
			.iter()
			.all(|numbering| *numbering == Numbering::Absolute),
		"{numbering:?}"
	);
	assert_eq!(
		proposal,
		Some(TypeProposal {
			to: SeriesType::Anime,
			releases: 4,
			class: ActionClass::A3,
		})
	);
	assert_eq!(propose_type(SeriesType::Anime, &absolute, 0), None);
	assert_eq!(propose_type(SeriesType::Standard, &absolute, 1), None);
	assert_eq!(propose_type(SeriesType::Standard, &absolute[..2], 0), None);
}

#[test]
fn a_forced_grab_request_never_goes_out_without_episode_ids() {
	let offer = Offer::new("a", "Lantern.Harbor.S03E01.1080p.WEB-DL.x264-Q", GIB).speaking(EN);

	assert_eq!(ForcedGrabRequest::new(1, &offer, BTreeSet::new()), None);
	assert!(ForcedGrabRequest::new(1, &offer, BTreeSet::from([3])).is_some());
}

#[test]
fn a_pack_with_a_profile_rejection_is_left_to_the_stopgap_policy() {
	let pack = Offer::new("p", "Lantern.Harbor.S03.1080p.HDTV.x264-Q", GIB)
		.speaking(EN)
		.seeded(9)
		.holding(301..=303)
		.rejected([Rejection::FullSeason, Rejection::QualityNotWanted]);
	let approved = Offer::new("q", "Lantern.Harbor.S03.1080p.WEB-DL.x264-Q", GIB)
		.speaking(EN)
		.seeded(9)
		.holding(301..=303);
	let unmapped = Offer::new("r", "Lantern.Harbor.S03.1080p.WEB-DL.x264-Q", GIB)
		.speaking(EN)
		.seeded(9)
		.rejected([Rejection::FullSeason]);
	let missing = BTreeSet::from([302]);
	let covered = Offer {
		rejections: vec![Rejection::FullSeason],
		..approved.clone()
	};
	let offers = [pack, approved, unmapped, covered];
	let screens = screened(&offers);
	let plan = |index: usize| {
		plan_pack(
			&screens[index],
			&context(&missing, &missing, &[], None),
			PackPolicy::default(),
		)
		.map(|plan| plan.guid)
	};

	assert_eq!(plan(0), Err(Refusal::ProfileRule));
	assert_eq!(plan(1), Err(Refusal::Approved));
	assert_eq!(plan(2), Err(Refusal::Unmapped));
	assert_eq!(plan(3), Err(Refusal::NothingToFill));
}
