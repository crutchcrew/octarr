//! The end-to-end suite's rehearsal of a review: an arr in memory with one invented series and a
//! pack whose file names say nothing of their episodes. Only a build with the `e2e-rehearsal`
//! feature has it, and only `OCTARR_HEALER_IMPORT_REHEARSAL=1` turns it on. Nothing leaves the
//! process.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::json;

use super::arr::OfferedFile;
use super::dispatch::{ArrFile, Download};
use super::memory::{MemoryArr, State};
use crate::import::{
	DownloadFile, ExistingFile, GrabbedRelease, ImportInput, MediaFacts, QualityProfile,
	TargetEpisode,
};
use crate::titles::{EpisodeId, SeasonLayout};

/// The variable that turns the rehearsal on.
pub const SWITCH: &str = "OCTARR_HEALER_IMPORT_REHEARSAL";

/// The arr instance of the rehearsal.
pub const INSTANCE: &str = "rehearsal";

/// The rehearsal's download.
pub const DOWNLOAD: &str = "5EA1D0C0FFEE0000000000000000000000000001";

const TITLES: [&str; 4] = [
	"Harbor Lights",
	"The Quiet Mill",
	"Glass Orchard",
	"Ninth Bell",
];

const FOLDER: &str = "/downloads/Paper.Lanterns.Reels";

/// The arr in memory, before anything was imported.
#[must_use]
pub fn arr() -> Arc<MemoryArr> {
	let (state, ..) = pack(0);
	MemoryArr::new(INSTANCE, state)
}

/// What the arr holds, and the mapper's and the dispatcher's view of the pack. Each `variant` is
/// a pack of its own, with files of other sizes: a review of its own.
#[must_use]
pub fn pack(variant: u64) -> (State, ImportInput, Download) {
	let names: Vec<String> = ["amber", "cobalt", "dune", "ember"]
		.iter()
		.map(|name| format!("{name}.mkv"))
		.collect();
	let size = |n: u64| 700_000_000 + variant * 10_000 + n * 1_000;
	let files = names
		.iter()
		.zip(1_u64..)
		.map(|(name, n)| DownloadFile {
			path: name.clone(),
			size: size(n),
			complete: true,
			hint: None,
			media: Some(MediaFacts {
				duration_seconds: Some(1_380),
				audio_tracks: Some(1),
				audio_languages: Vec::new(),
			}),
		})
		.collect();
	let episodes = TITLES
		.iter()
		.zip(1_u32..)
		.map(|(title, n)| TargetEpisode {
			id: u64::from(100 + n),
			number: EpisodeId::new(1, n),
			title: (*title).to_owned(),
			runtime_minutes: Some(23),
			existing: ExistingFile::None,
		})
		.collect();
	let offered: Vec<OfferedFile> = names
		.iter()
		.zip(1_u64..)
		.map(|(name, n)| OfferedFile {
			path: format!("{FOLDER}/{name}"),
			size: size(n),
		})
		.collect();
	let arr_files = names
		.iter()
		.map(|name| {
			(
				name.clone(),
				ArrFile {
					full_path: format!("{FOLDER}/{name}"),
					quality: Some(json!({ "quality": { "id": 3, "name": "WEBDL-1080p" } })),
					languages: Some(json!([{ "id": 1, "name": "English" }])),
					release_group: None,
				},
			)
		})
		.collect();
	let input = ImportInput {
		files,
		candidates: Vec::new(),
		episodes,
		requested_episodes: None,
		release: GrabbedRelease {
			title: "Paper.Lanterns.S01.1080p.WEB-DL".to_owned(),
			layout: SeasonLayout::from_counts(&[4]),
			series_titles: vec!["Paper Lanterns".to_owned()],
			finished: true,
		},
		profile: QualityProfile::default(),
	};
	let download = Download {
		app: INSTANCE.to_owned(),
		series: 1,
		id: DOWNLOAD.to_owned(),
		queue: vec![1],
		queued_episodes: vec![101, 102, 103, 104],
		messages: Vec::new(),
		offered: offered.clone(),
		files: arr_files,
		episode_files: (101..=104).map(|episode| (episode, None)).collect(),
	};
	let state = State {
		episodes: (101..=104).map(|episode| (episode, None)).collect(),
		queue: BTreeMap::from([(DOWNLOAD.to_owned(), vec![1])]),
		offered: BTreeMap::from([(DOWNLOAD.to_owned(), offered)]),
		..State::default()
	};

	(state, input, download)
}
