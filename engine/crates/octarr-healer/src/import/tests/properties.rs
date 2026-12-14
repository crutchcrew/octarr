//! The mapper's invariants, checked on generated downloads.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use proptest::collection::vec;
use proptest::option;
use proptest::prelude::*;
use proptest::sample::select;

use super::*;

const TITLES: &[&str] = &[
	"Copper Tide",
	"Lantern Night",
	"Lantern Nights",
	"The Glass Orchard",
	"Quiet Engines",
	"",
	"Пример",
	"Northbound",
];

const RELEASES: &[&str] = &[
	"Example.Show.S01.1080p.WEB-DL.x264-GROUP",
	"Example.Show.S01E01E02.720p.WEB-DL-GROUP",
	"Example Show / Пример / S1 / : 1-6 [2001, WEB-DL 1080p]",
	"Example Show Pack",
];

const REJECTIONS: &[&str] = &[
	"Sample",
	"Unable to parse file",
	"Episode matched by ID, not by name",
	"Not an upgrade",
	"Something else",
];

/// A file, and the arr's candidate for it: the episodes it read and its rejections.
type GeneratedFile = (DownloadFile, Option<(Vec<u64>, Vec<&'static str>)>);

fn quality() -> impl Strategy<Value = Quality> {
	select(
		&[
			WEB_720,
			WEB_1080,
			BLURAY_1080,
			Quality {
				source: Some(Source::Hdtv),
				resolution: None,
			},
		][..],
	)
}

fn existing() -> impl Strategy<Value = ExistingFile> {
	prop_oneof![
		Just(ExistingFile::None),
		(quality(), any::<bool>()).prop_map(|(quality, failed_file_check)| {
			ExistingFile::Present {
				quality,
				failed_file_check,
			}
		}),
	]
}

fn episodes() -> impl Strategy<Value = Vec<TargetEpisode>> {
	vec((select(TITLES), option::of(20_u32..70), existing()), 1..7).prop_map(|specs| {
		specs
			.into_iter()
			.zip(1..)
			.map(
				|((title, runtime_minutes, existing), number)| TargetEpisode {
					runtime_minutes,
					existing,
					..episode(1, number, title)
				},
			)
			.collect()
	})
}

/// A file name of the shapes downloads have.
fn name() -> impl Strategy<Value = String> {
	prop_oneof![
		6 => (1_u32..8).prop_map(|e| format!("Example.Show.S01E0{e}.mkv")),
		2 => (1_u32..8, 1_u32..8).prop_map(|(a, b)| format!("Example.Show.S01E0{a}E0{b}.mkv")),
		2 => (1_u32..8).prop_map(|e| format!("1x0{e}.mkv")),
		3 => (select(TITLES), 0_u32..99)
			.prop_map(|(title, code)| format!("1QRS{code:02}-{title}.mkv")),
		2 => (select(TITLES), 1_u32..8)
			.prop_map(|(title, index)| format!("0{index}-{title}/BDMV/STREAM/00001.m2ts")),
		1 => "[a-z0-9]{1,6}".prop_map(|stem| format!("{stem}.mkv")),
		1 => Just("grp-sample.mkv".to_owned()),
		1 => Just("Disc.iso".to_owned()),
		1 => Just("part.r00".to_owned()),
	]
}

fn files() -> impl Strategy<Value = Vec<GeneratedFile>> {
	vec(
		(
			name(),
			select(&[20_000_000_u64, GIB, 2 * GIB][..]),
			prop::bool::weighted(0.9),
			option::weighted(0.3, 60_u32..4000),
			option::weighted(
				0.3,
				(vec(100_u64..110, 0..3), vec(select(REJECTIONS), 0..2)),
			),
		),
		0..8,
	)
	.prop_map(|specs| {
		specs
			.into_iter()
			.enumerate()
			.map(|(index, (name, size, complete, duration, candidate))| {
				let file = DownloadFile {
					path: format!("Pack/{index}/{name}"),
					size,
					complete,
					hint: None,
					media: duration.map(|seconds| MediaFacts {
						duration_seconds: Some(seconds),
						..MediaFacts::default()
					}),
				};
				(file, candidate)
			})
			.collect()
	})
}

/// A pack with one file per episode, named by numbers or by title; arr candidates now and then.
fn clean_files() -> impl Strategy<Value = Vec<GeneratedFile>> {
	(
		proptest::sample::subsequence((1_u32..8).collect::<Vec<_>>(), 0..7),
		vec(
			(
				any::<bool>(),
				prop::bool::weighted(0.9),
				option::weighted(0.2, select(REJECTIONS)),
			),
			7,
		),
	)
		.prop_map(|(numbers, flags)| {
			numbers
				.into_iter()
				.zip(flags)
				.map(|(number, (by_title, complete, rejection))| {
					let name = match (by_title, TITLES.get(number as usize)) {
						(true, Some(title)) => format!("1QRS{number:02}-{title}.mkv"),
						_ => format!("Example.Show.S01E0{number}.mkv"),
					};
					let file = DownloadFile {
						complete,
						..file(&format!("Pack/{name}"))
					};
					let candidate =
						rejection.map(|message| (vec![100 + u64::from(number)], vec![message]));
					(file, candidate)
				})
				.collect()
		})
}

prop_compose! {
	fn download()(
		episodes in episodes(),
		files in prop_oneof![1 => files(), 2 => clean_files()],
		release in select(RELEASES),
		finished in prop::bool::weighted(0.7),
		requested in option::weighted(0.3, vec(101_u64..108, 0..4)),
		quality in option::of(quality()),
	) -> ImportInput {
		let mut input = input(release, Vec::new(), episodes);
		input.release.finished = finished;
		input.requested_episodes = requested.map(|keys| keys.into_iter().collect());
		for (file, candidate) in files {
			if let Some((episodes, rejections)) = candidate {
				let mut candidate = super::candidate(&file.path, &episodes, &rejections);
				candidate.quality = quality;
				input.candidates.push(candidate);
			}
			input.files.push(file);
		}
		input
	}
}

/// Titles no two of which are alike, so a pack named by them always maps cleanly.
const DISTINCT: &[&str] = &[
	"Copper Tide",
	"Lantern Night",
	"The Glass Orchard",
	"Quiet Engines",
	"A Map of Salt",
	"Northbound",
	"Пример",
];

/// A finished pack in which every file maps cleanly to a wanted episode, by numbers or by
/// title, some over a worse file. Each one has to make an automatic plan with a row per file.
fn automatic_pack() -> impl Strategy<Value = ImportInput> {
	(
		1_usize..=DISTINCT.len(),
		vec((any::<bool>(), any::<bool>()), DISTINCT.len()),
		proptest::sample::subsequence((1_u32..=7).collect::<Vec<_>>(), 1..=7),
	)
		.prop_map(|(count, flags, numbers)| {
			let episodes: Vec<TargetEpisode> = DISTINCT
				.iter()
				.zip(1..)
				.take(count)
				.zip(&flags)
				.map(|((title, number), (_, worse))| {
					let fresh = episode(1, number, title);
					if *worse {
						with_file(fresh, WEB_720, false)
					} else {
						fresh
					}
				})
				.collect();
			let files = numbers
				.iter()
				.filter(|number| (**number as usize) <= count)
				.map(|number| {
					let by_title = flags
						.get(*number as usize - 1)
						.is_some_and(|(title, _)| *title);
					match (by_title, DISTINCT.get(*number as usize - 1)) {
						(true, Some(title)) => file(&format!("Pack/9ZZ{number:02}-{title}.mkv")),
						_ => file(&format!("Pack/Example.Show.S01E0{number}.mkv")),
					}
				})
				.collect();
			input("Example.Show.S01.1080p.WEB-DL.x264-GROUP", files, episodes)
		})
		.prop_filter("a pack with at least one file", |input| {
			!input.files.is_empty()
		})
}

proptest! {
	#![proptest_config(ProptestConfig::with_cases(512))]

	#[test]
	fn a_clean_pack_always_imports_without_asking(input in automatic_pack()) {
		let plan = plan(&input);

		prop_assert_eq!(&plan.verdict, &Verdict::Automatic, "{:?}", plan);
		prop_assert_eq!(plan.rows.len(), input.files.len());
		prop_assert!(plan.rows.iter().all(|row| row.tier.is_automatic() && !row.conflict));
	}

	#[test]
	fn an_automatic_plan_never_maps_two_files_to_one_episode(input in download()) {
		let plan = plan(&input);

		if plan.verdict == Verdict::Automatic {
			let mut seen = BTreeSet::new();
			for row in &plan.rows {
				for key in &row.episode_ids {
					prop_assert!(seen.insert(*key), "episode {key} twice in {:?}", plan.rows);
				}
			}
		}
	}

	#[test]
	fn no_plan_replaces_a_file_that_is_as_good(input in download()) {
		let plan = plan(&input);

		for row in &plan.rows {
			for key in &row.episode_ids {
				let episode = input.episodes.iter().find(|episode| episode.id == *key);
				let allowed = match episode.map(|episode| episode.existing) {
					Some(
						ExistingFile::None
						| ExistingFile::Present {
							failed_file_check: true,
							..
						},
					) => true,
					Some(ExistingFile::Present { quality: old, failed_file_check: false }) => {
						let new = row.quality.and_then(|new| input.profile.rank(&new));
						matches!((new, input.profile.rank(&old)), (Some(new), Some(old)) if new > old)
					}
					None => false,
				};
				prop_assert!(allowed, "row {row:?} onto {episode:?}");
			}
		}
	}

	#[test]
	fn an_automatic_plan_holds_only_clean_finished_requested_rows(input in download()) {
		let plan = plan(&input);

		if plan.verdict == Verdict::Automatic {
			for row in &plan.rows {
				prop_assert!(row.tier.is_automatic(), "{row:?}");
				prop_assert_eq!(row.confidence, Confidence::High);
				let complete = input
					.files
					.iter()
					.filter(|file| file.path == row.path)
					.all(|file| file.complete);
				prop_assert!(complete, "{row:?}");
				if let Some(requested) = &input.requested_episodes {
					prop_assert!(row.episode_ids.iter().all(|key| requested.contains(key)));
				}
			}
		}
	}

	#[test]
	fn arbitrary_text_never_panics_and_stays_bounded(
		paths in vec(any::<String>(), 0..12),
		titles in vec(any::<String>(), 1..12),
		release in any::<String>(),
		series in any::<String>(),
		long in "\\PC{2000,4000}",
	) {
		let mut episodes: Vec<TargetEpisode> = titles
			.iter()
			.zip(1..)
			.map(|(title, number)| episode(1, number, title))
			.collect();
		if let Some(first) = episodes.first_mut() {
			first.title.clone_from(&long);
		}
		let mut files: Vec<DownloadFile> = paths.iter().map(|path| file(path)).collect();
		files.push(file(&format!("{long}/{long}.mkv")));
		let mut input = input(&release, files, episodes);
		input.release.series_titles = vec![series, long];

		let started = Instant::now();
		let plan = plan(&input);

		prop_assert!(started.elapsed() < Duration::from_secs(5));
		prop_assert!(plan.rows.len() <= input.files.len());
	}
}
