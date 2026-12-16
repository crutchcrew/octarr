//! Properties of release intelligence over arbitrary offers, libraries and mappings.

use std::collections::BTreeSet;

use proptest::prelude::*;

use super::*;
use crate::classify::App;
use crate::diagnose::ActionClass;

const TITLES: [&str; 12] = [
	"Lantern.Harbor.S03.1080p.HDTV.x264-QUILLON",
	"Lantern.Harbor.S03.720p.HDTV.x264-TALLOW",
	"Lantern.Harbor.S03.1080p.WEB-DL.x265-BRASSOWL",
	"Lantern.Harbor.S03.720p.WEB-DL.x265-BRASSOWL",
	"Lantern.Harbor.S03.1080p.AI.UPSCALE.x264-MOTHWING",
	"Lantern.Harbor.S03.DVDRip-1080p.x264-FENWICK",
	"Lantern.Harbor.S03.MULTi.1080p.WEB-DL.x264-QUILLON",
	"Lantern.Harbor.S03.1080p.WEB-DL.DD2.0.x264-VOXDUB",
	"Lantern.Harbor.Rising.S03.1080p.HDTV.x264-PIKE",
	"Lantern.Harbor.S03.480p.WEB-DL.x264-QUILLON",
	"Lantern Harbor / S3 / : 1-10 [2021, HDTV 1080p] + Original",
	"Lantern.Harbor.S03.2160p.WEB-DL.x264-ORCHID",
];

const REJECTIONS: [Rejection; 9] = [
	Rejection::QualityNotWanted,
	Rejection::BelowMinimumSize,
	Rejection::AboveMaximumSize,
	Rejection::ScoreBelowMinimum,
	Rejection::Language,
	Rejection::FullSeason,
	Rejection::ExistingFile,
	Rejection::InQueue,
	Rejection::NotAnUpgrade,
];

fn offer() -> impl Strategy<Value = Offer> {
	(
		0..TITLES.len(),
		1_u64..60 * 1024,
		seeders(),
		proptest::collection::btree_set(301_u64..=310, 0..10),
		0_i32..10,
		-100_i32..100,
		proptest::collection::btree_set(0..REJECTIONS.len(), 0..3),
	)
		.prop_map(|(title, mib, seeders, holds, rank, score, rejections)| {
			let mut offer = Offer::new(&format!("g{title}-{mib}"), TITLES[title], mib * MIB)
				.speaking(EN)
				.holding(holds)
				.ranked(rank, score)
				.rejected(rejections.into_iter().map(|index| REJECTIONS[index]));
			offer.seeders = seeders;
			offer
		})
}

fn seeders() -> impl Strategy<Value = Seeders> {
	prop_oneof![
		Just(Seeders::Unknown),
		Just(Seeders::NotApplicable),
		(0_u32..100).prop_map(Seeders::Count),
	]
}

fn offers() -> impl Strategy<Value = Vec<Offer>> {
	proptest::collection::vec(offer(), 0..8)
}

fn situation() -> impl Strategy<Value = Situation> {
	(
		0_u32..40,
		proptest::option::of(0_u32..40),
		proptest::collection::vec(0_u32..40, 0..4),
		any::<bool>(),
		proptest::option::of(1_u32..90),
		proptest::collection::btree_map(301_u64..=310, 0_i32..10, 0..5),
		any::<bool>(),
	)
		.prop_map(
			|(since, released, searches, fill_now, runtime, library, recycle_bin)| Situation {
				now: T0,
				dead_end_since: days_ago(since),
				released_at: released.map(days_ago),
				rejected_searches: searches.into_iter().map(days_ago).collect(),
				fill_now,
				runtime_minutes: runtime,
				episodes: (301..=310).collect(),
				library: library
					.into_iter()
					.map(|(episode, rank)| file(episode, rank, "q"))
					.collect(),
				upgrade_rules: UpgradeRules::default(),
				recycle_bin,
				accepted_languages: EN.to_vec(),
				import_scoped: false,
			},
		)
}

fn dub_policy() -> HygienePolicy {
	HygienePolicy::default().with_dub_groups(["voxdub"])
}

proptest! {
	#[test]
	fn a_stopgap_is_always_clean_and_its_class_matches_its_approvals(
		offers in offers(),
		situation in situation(),
	) {
		let screened = screen(&offers, &HARBOR, &aliases(), &dub_policy());
		let policy = StopgapPolicy::default();

		let decision = policy.decide(&situation, &screened);

		if let Decision::Grab(stopgap) = decision {
			let screen = &screened[stopgap.index];
			let offer = screen.offer();
			prop_assert!(screen.is_clean());
			prop_assert!(!stopgap.broken.is_empty());
			prop_assert_eq!(&offer.guid, &stopgap.guid);
			prop_assert!(offer.rejections.iter().all(|rejection| rejection.is_profile_rule()));
			prop_assert!(offer.seeders.reach(MIN_SEEDERS));
			prop_assert_eq!(stopgap.class == ActionClass::A2, stopgap.approvals.is_empty());
			if stopgap.class == ActionClass::A2 {
				let allowed = |rule: &Rule| {
					policy.allow.contains(rule)
						|| (*rule == Rule::Language
							&& screen.original_audio() == OriginalAudio::Marked)
				};
				prop_assert!(stopgap.broken.iter().all(allowed));
				prop_assert!(offer.size <= policy.max_automatic_size);
				prop_assert!(!stopgap.broken.contains(&Rule::X265));
				prop_assert!(!stopgap.preview.replaces_good_files());
			}
		}
	}

	#[test]
	fn no_stopgap_comes_before_the_wait_unless_the_owner_asks(
		offers in offers(),
		situation in situation(),
	) {
		let screened = screen(&offers, &HARBOR, &aliases(), &dub_policy());
		let policy = StopgapPolicy::default();
		let start = situation
			.released_at
			.map_or(situation.dead_end_since, |released| released.max(situation.dead_end_since));

		let decision = policy.decide(&situation, &screened);

		let waited = situation
			.now
			.duration_since(start)
			.is_some_and(|waited| waited >= policy.wait);
		if !waited && !situation.fill_now {
			prop_assert!(matches!(decision, Decision::Wait { .. }), "{:?}", decision);
		}
	}

	#[test]
	fn the_stopgap_does_not_depend_on_the_order_of_the_offers(
		offers in offers(),
		situation in situation(),
		rotate in 0_usize..8,
	) {
		let mut rotated = offers.clone();
		if !rotated.is_empty() {
			let by = rotate % rotated.len();
			rotated.rotate_left(by);
		}
		let guid = |offers: &[Offer]| match StopgapPolicy::default()
			.decide(&situation, &screen(offers, &HARBOR, &aliases(), &dub_policy()))
		{
			Decision::Grab(stopgap) => Some(stopgap.guid),
			_ => None,
		};

		prop_assert_eq!(guid(&offers), guid(&rotated));
	}

	#[test]
	fn upscales_and_dub_groups_are_never_clean(offers in offers()) {
		let screened = screen(&offers, &HARBOR, &aliases(), &dub_policy());

		for screen in &screened {
			let offer = screen.offer();
			let dub_group = offer
				.parsed
				.group
				.as_ref()
				.is_some_and(|group| group.value.eq_ignore_ascii_case("voxdub"));
			if offer.parsed.is_probable_upscale() || dub_group {
				prop_assert!(!screen.is_clean());
			}
		}
	}

	#[test]
	fn a_preview_accounts_for_every_episode_once(
		holds in proptest::collection::btree_set(1_u64..30, 0..20),
		library in proptest::collection::btree_map(1_u64..30, (0_i32..10, any::<bool>()), 0..20),
		rank in 0_i32..10,
	) {
		let incoming = Incoming { quality_rank: rank, revision: 1, custom_format_score: 0 };
		let library: Vec<LibraryFile> = library
			.into_iter()
			.map(|(episode, (quality_rank, failed))| LibraryFile {
				failed_file_check: failed,
				..file(episode, quality_rank, "q")
			})
			.collect();

		let preview = preview(&holds, incoming, &library, &UpgradeRules::default());

		let replaced: BTreeSet<u64> = preview.replaces.iter().map(|file| file.episode).collect();
		prop_assert_eq!(replaced.len(), preview.replaces.len());
		prop_assert!(preview.fills.is_disjoint(&replaced));
		prop_assert!(preview.fills.is_disjoint(&preview.keeps));
		prop_assert!(replaced.is_disjoint(&preview.keeps));
		let all: BTreeSet<u64> = preview
			.fills
			.iter()
			.chain(&preview.keeps)
			.chain(&replaced)
			.copied()
			.collect();
		prop_assert_eq!(all, holds);
		for kept in &preview.keeps {
			let file = library.iter().find(|file| file.episode == *kept);
			prop_assert!(file.is_some_and(|file| file.quality_rank >= rank));
		}
	}

	#[test]
	fn the_mapping_check_never_lets_an_extra_episode_through(
		requested in proptest::collection::btree_set(1_u64..20, 0..10),
		mapped in proptest::collection::btree_set(1_u64..20, 0..10),
	) {
		let (check, verdict) = check_mapping(&requested, &mapped);

		prop_assert!(check.extra.is_disjoint(&requested));
		prop_assert!(check.missing.is_disjoint(&mapped));
		prop_assert_eq!(verdict.may_import_as_mapped(), mapped.is_subset(&requested));
		if let MappingVerdict::OverMapped { extra, import_only } = verdict {
			prop_assert!(import_only.is_subset(&requested));
			prop_assert!(import_only.is_subset(&mapped));
			prop_assert!(!extra.is_empty());
		}
	}

	#[test]
	fn a_pack_grab_names_only_missing_episodes_it_holds(
		offer in offer(),
		missing in proptest::collection::btree_set(301_u64..=310, 0..10),
		singles in proptest::collection::btree_set(301_u64..=310, 0..4),
	) {
		let screened = screen(std::slice::from_ref(&offer), &HARBOR, &aliases(), &dub_policy());
		let context = PackContext {
			missing: &missing,
			covered_by_singles: &singles,
			library: &[],
			upgrade_rules: UpgradeRules::default(),
			confidence: Some(Confidence::High),
			capabilities: Capabilities { app: App::Sonarr, version: None },
		};

		if let Ok(plan) = plan_pack(&screened[0], &context, PackPolicy::default()) {
			prop_assert!(screened[0].is_clean());
			prop_assert!(!plan.episodes.is_empty());
			prop_assert!(plan.episodes.is_subset(&missing));
			prop_assert!(plan.episodes.is_subset(&offer.holds()));
			prop_assert!(plan.episodes.is_disjoint(&singles));
			prop_assert_eq!(&plan.handoff.requested, &plan.episodes);
			prop_assert!(offer.rejections.iter().all(|rejection| !rejection.is_profile_rule()));
			prop_assert_eq!(plan.class == ActionClass::A2, plan.approvals.is_empty());
		}
	}

	#[test]
	fn a_file_with_an_original_track_never_keeps_the_incident_open(
		languages in proptest::collection::vec(proptest::option::of(0_usize..3), 1..4),
		subtitles in proptest::collection::vec(proptest::option::of(0_usize..3), 0..3),
		seconds in proptest::option::of(0_u32..4000),
	) {
		let codes = ["eng", "rus", "fra"];
		let code = |index: Option<usize>| index.and_then(|index| language_code(codes[index]));
		let facts = FileFacts {
			episode: 1,
			audio: languages
				.iter()
				.map(|language| AudioFact {
					language: code(*language),
					channels: None,
					default: Some(false),
				})
				.collect(),
			tracks_complete: true,
			positional: true,
			heard: Vec::new(),
			subtitles: subtitles.into_iter().map(code).collect(),
			duration_seconds: seconds,
		};
		let original = language_code("eng").unwrap_or(crate::media::LanguageCode::UNDETERMINED);
		let has_original = facts.audio.iter().any(|track| track.language == Some(original));

		let result = check(
			Expectation { original, runtime_minutes: Some(45), recycle_bin: true },
			&BTreeSet::from([1]),
			&[facts],
		);

		prop_assert_eq!(result.may_close(), has_original);
	}
}
