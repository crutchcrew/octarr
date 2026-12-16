//! Properties of the outcome checks over arbitrary input.

use std::collections::BTreeSet;
use std::time::Duration;

use proptest::prelude::*;

use super::*;
use crate::state::{ItemKey, Timestamp};

const T0: Timestamp = Timestamp::from_unix_seconds(1_900_000_000);
const DAY: u64 = 24 * 3600;

fn at(seconds: u64) -> Timestamp {
	T0.saturating_add(Duration::from_secs(seconds))
}

fn stage() -> impl Strategy<Value = Stage> {
	(0..Stage::ALL.len()).prop_map(|index| Stage::ALL[index])
}

fn records() -> impl Strategy<Value = Vec<(Stage, u64)>> {
	prop::collection::vec((stage(), 0..30 * DAY), 0..20)
}

fn timeline(records: &[(Stage, u64)]) -> Timeline {
	let mut timeline = Timeline::new();
	for (stage, seconds) in records {
		timeline.record(*stage, at(*seconds));
	}
	timeline
}

fn ordered(timeline: &Timeline) -> bool {
	let stamps: Vec<Option<Timestamp>> = Stage::ALL
		.iter()
		.map(|stage| timeline.reached(*stage))
		.collect();
	let reached = stamps.iter().take_while(|stamp| stamp.is_some()).count();
	stamps[reached..].iter().all(Option::is_none)
		&& stamps.windows(2).all(|pair| match (pair[0], pair[1]) {
			(Some(a), Some(b)) => a <= b,
			_ => true,
		})
}

fn hash(index: usize) -> TransferHash {
	TransferHash::parse(&format!("{index:040x}")).unwrap_or_else(|| unreachable!())
}

prop_compose! {
	fn transfer(index: usize)(
		episodes in prop::collection::btree_set(1_u32..12, 0..6),
		links in prop::collection::vec(0_u32..3, 6),
		completed in prop::option::of(0..20 * DAY),
		queued in any::<bool>(),
		series in prop::option::of(1_u64..3),
	) -> TransferRecord {
		TransferRecord {
			hash: hash(index),
			name: format!("Transfer.{index}"),
			category: "tv".to_owned(),
			completed_at: completed.map(at),
			seeding_for: Duration::from_secs(10 * DAY),
			ratio_permille: 1_000,
			queue_referenced: queued,
			series,
			files: episodes
				.iter()
				.zip(&links)
				.map(|(episode, links)| TransferFile {
					path: format!("/downloads/{index}/E{episode}.mkv"),
					size: u64::from(*episode) * 100,
					link_count: *links,
					file_id: None,
					episodes: vec![EpisodeNumber::new(1, *episode)],
				})
				.collect(),
		}
	}
}

fn transfers() -> impl Strategy<Value = Vec<TransferRecord>> {
	(0_usize..8).prop_flat_map(|count| (0..count).map(transfer).collect::<Vec<_>>())
}

fn merge_inputs() -> impl Strategy<Value = (SeriesRecord, SeriesRecord)> {
	let episodes = |prefix: u64| {
		prop::collection::vec((0_u64..6, 0_u64..10, any::<bool>()), 0..10).prop_map(move |rows| {
			rows.into_iter()
				.enumerate()
				.map(|(index, (title, day, file))| {
					let id = prefix + index as u64;
					merge::EpisodeRecord {
						id,
						number: EpisodeNumber::new(1, u32::try_from(index).unwrap_or(0)),
						title: format!("Chapter Title {title}"),
						air_date: Some(at(day * DAY)),
						aired: true,
						monitored: true,
						file: file.then(|| FileRecord {
							id: id + 1_000,
							path: format!("/library/{id}.mkv"),
							size: 1,
							file_id: Some(FileId {
								device: 1,
								inode: id,
							}),
						}),
					}
				})
				.collect::<Vec<_>>()
		})
	};
	(episodes(100), episodes(200)).prop_map(|(ours, theirs)| {
		(
			SeriesRecord {
				id: 1,
				title: "Survivor".to_owned(),
				path: "/library/survivor".to_owned(),
				ids: ProviderIds::default(),
				removed_upstream: false,
				related: vec![2],
				episodes: ours,
			},
			SeriesRecord {
				id: 2,
				title: "Source".to_owned(),
				path: "/library/source".to_owned(),
				ids: ProviderIds::default(),
				removed_upstream: true,
				related: Vec::new(),
				episodes: theirs,
			},
		)
	})
}

proptest! {
	#[test]
	fn a_timeline_stays_in_order(records in records()) {
		prop_assert!(ordered(&timeline(&records)));
	}

	#[test]
	fn recording_never_moves_a_time_later(records in records(), next in (stage(), 0..30 * DAY)) {
		let before = timeline(&records);
		let mut after = before.clone();

		after.record(next.0, at(next.1));

		for stage in Stage::ALL {
			if let Some(earlier) = before.reached(stage) {
				prop_assert!(after.reached(stage).is_some_and(|now| now <= earlier));
			}
		}
	}

	#[test]
	fn merging_is_order_free_and_idempotent(a in records(), b in records()) {
		let (a, b) = (timeline(&a), timeline(&b));
		let mut ab = a.clone();
		ab.merge(&b);
		let mut ba = b.clone();
		ba.merge(&a);
		let mut twice = ab.clone();
		twice.merge(&b);

		prop_assert_eq!(&ab, &ba);
		prop_assert_eq!(&ab, &twice);
		prop_assert!(ordered(&ab));
	}

	#[test]
	fn an_outage_never_lists_a_file_as_absent(
		count in 0_usize..60,
		listed in 0_usize..60,
		reachable in any::<bool>(),
		complete in any::<bool>(),
	) {
		let files: Vec<LibraryFile> = (0..count)
			.map(|index| LibraryFile {
				item: ItemKey::Movie { movie: index as u64 },
				path: format!("/films/{index}.mkv"),
				size: 10,
				ids: ProviderIds::default(),
				episode: None,
				imported_at: T0,
				disk: DiskStat::Present { size: 10 },
			})
			.collect();
		let items = files
			.iter()
			.take(listed)
			.map(|file| MediaItem {
				id: file.path.clone(),
				path: file.path.clone(),
				name: String::new(),
				ids: ProviderIds::default(),
				episodes: None,
				has_primary_image: true,
			})
			.collect();
		let snapshot = if reachable {
			LibrarySnapshot::Listed { items, complete }
		} else {
			LibrarySnapshot::Unreachable
		};
		let policy = PresencePolicy::default();

		let report = check_library(&files, &snapshot, &PathMap::new(), &policy, at(DAY));

		let absent = report
			.findings
			.iter()
			.filter(|finding| matches!(finding, LibraryFinding::NotInMediaServer { .. }))
			.count();
		if report.outage.is_some() {
			prop_assert_eq!(absent, 0);
		}
		if !reachable || !complete {
			prop_assert!(report.outage.is_some());
		}
		prop_assert!(absent < policy.mass_absence_floor.max(count / 2 + 1));
	}

	#[test]
	fn a_migration_never_deletes_a_file((survivor, source) in merge_inputs()) {
		let explanation = explain_gaps(&survivor, std::slice::from_ref(&source), &MergePolicy::default());

		if let Some(explanation) = explanation {
			let plan = prepare_migration(&explanation, &survivor, &source, &BTreeSet::new());
			prop_assert!(plan.is_ok());
			let Ok(plan) = plan else { return Ok(()) };
			let outcome = simulate_migration(&plan, &explanation, &survivor, &source, &BTreeSet::new());
			prop_assert!(outcome.is_ok(), "{:?}", outcome);
			let Ok(outcome) = outcome else { return Ok(()) };

			prop_assert!(!plan.deletes_files());
			prop_assert!(outcome.deleted().is_empty());
			prop_assert!(explanation.suppressed().is_subset(&survivor.gaps()));
			let blocked: BTreeSet<u64> = plan.blocked.iter().map(|(episode, _)| *episode).collect();
			let placed: BTreeSet<u64> = explanation.suppressed().difference(&blocked).copied().collect();
			prop_assert!(outcome.survivor_gaps.is_disjoint(&placed));
			prop_assert_eq!(outcome.source_removed, plan.removes_source());
			if plan.completes_survivor {
				prop_assert!(outcome.survivor_gaps.is_empty());
			}
		}
	}

	#[test]
	fn only_unused_finished_transfers_are_reclaimed(
		transfers in transfers(),
		sentinel in any::<bool>(),
	) {
		let storage = if sentinel { StorageSentinel::Present } else { StorageSentinel::Missing };

		let report = reclaimable_space(
			&transfers,
			&LibraryIndex::default(),
			&SpacePolicy::default(),
			storage,
			at(30 * DAY),
		);

		let candidates: BTreeSet<&TransferHash> =
			report.candidates.iter().map(|candidate| &candidate.hash).collect();
		for transfer in &transfers {
			if candidates.contains(&transfer.hash) {
				prop_assert!(sentinel);
				prop_assert!(transfer.completed_at.is_some());
				prop_assert!(!transfer.queue_referenced);
				prop_assert!(transfer.files.iter().all(|file| file.link_count == 1));
			}
		}
		let total: u64 = report.candidates.iter().map(|candidate| candidate.bytes).sum();
		prop_assert_eq!(report.reclaimable_bytes(), total);
		let verdicts = transfer_verdicts(&[], &report, &[]);
		prop_assert_eq!(verdicts.len(), report.candidates.len() + report.copies.len());
	}

	#[test]
	fn a_hook_event_is_bounded_and_plain(path in "/?\\PC{0,1200}") {
		if let Ok(event) = import_hook_event(ItemKey::Movie { movie: 1 }, &path, false, T0) {
			prop_assert!(event.path.len() <= MAX_HOOK_PATH_BYTES);
			prop_assert!(event.path.starts_with('/'));
			prop_assert!(!event.path.chars().any(char::is_control));
			prop_assert!(!event.path.contains("://"));
		}
	}
}
