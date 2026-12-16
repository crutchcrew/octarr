//! Tests that map whole downloads. Every title, show and group in them is invented; only the
//! shapes of the downloads are real.

mod cases;
mod edges;
mod properties;

use crate::titles::{EpisodeId, Resolution, SeasonLayout, Source};

use super::*;

const GIB: u64 = 1 << 30;

const WEB_720: Quality = Quality {
	source: Some(Source::WebDl),
	resolution: Some(Resolution::Hd720),
};
const WEB_1080: Quality = Quality {
	source: Some(Source::WebDl),
	resolution: Some(Resolution::Hd1080),
};
const BLURAY_1080: Quality = Quality {
	source: Some(Source::BluRay),
	resolution: Some(Resolution::Hd1080),
};

fn profile() -> QualityProfile {
	QualityProfile {
		order: vec![WEB_720, WEB_1080, BLURAY_1080],
	}
}

/// A finished video file of about a gigabyte.
fn file(path: &str) -> DownloadFile {
	sized(path, GIB)
}

fn sized(path: &str, size: u64) -> DownloadFile {
	DownloadFile {
		path: path.to_owned(),
		size,
		complete: true,
		hint: None,
		media: None,
	}
}

/// Episode `number` of `season`, with id `season * 100 + number`.
fn episode(season: u32, number: u32, title: &str) -> TargetEpisode {
	TargetEpisode {
		id: u64::from(season * 100 + number),
		number: EpisodeId::new(season, number),
		title: title.to_owned(),
		runtime_minutes: Some(44),
		existing: ExistingFile::None,
	}
}

fn with_file(mut episode: TargetEpisode, quality: Quality, failed: bool) -> TargetEpisode {
	episode.existing = ExistingFile::Present {
		quality,
		failed_file_check: failed,
	};
	episode
}

/// Season 1 of eight invented titles.
fn season_one() -> Vec<TargetEpisode> {
	[
		"Copper Tide",
		"Lantern Night",
		"The Glass Orchard",
		"Quiet Engines",
		"A Map of Salt",
		"Northbound",
		"The Lantern Keepers Return",
		"Last Harbour",
	]
	.iter()
	.zip(1..)
	.map(|(title, number)| episode(1, number, title))
	.collect()
}

fn input(release: &str, files: Vec<DownloadFile>, episodes: Vec<TargetEpisode>) -> ImportInput {
	let mut counts: Vec<u32> = Vec::new();
	for episode in &episodes {
		let season = usize::try_from(episode.number.season).unwrap_or(0);
		if season == 0 {
			continue;
		}
		if counts.len() < season {
			counts.resize(season, 0);
		}
		if let Some(count) = counts.get_mut(season - 1) {
			*count = (*count).max(episode.number.episode);
		}
	}
	ImportInput {
		files,
		candidates: Vec::new(),
		episodes,
		requested_episodes: None,
		release: GrabbedRelease {
			title: release.to_owned(),
			layout: SeasonLayout::from_counts(&counts),
			series_titles: vec!["Example Show".to_owned()],
			finished: true,
		},
		profile: profile(),
	}
}

fn candidate(path: &str, episodes: &[u64], rejections: &[&str]) -> ArrCandidate {
	ArrCandidate {
		path: format!("/downloads/complete/{path}"),
		episodes: episodes.to_vec(),
		rejections: rejections
			.iter()
			.map(|message| Rejection::from_message(message))
			.collect(),
		quality: None,
		languages: Vec::new(),
	}
}

/// The rows as `(path, episode ids, tier)`.
fn rows(plan: &ImportPlan) -> Vec<(&str, Vec<u64>, Tier)> {
	plan.rows
		.iter()
		.map(|row| (row.path.as_str(), row.episode_ids.clone(), row.tier))
		.collect()
}

fn approval(reasons: &[ApprovalReason]) -> Verdict {
	Verdict::Approval(reasons.to_vec())
}
