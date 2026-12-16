//! The import playbooks replayed against a real action kernel and an arr in memory. Every show,
//! title, file and group in them is invented; only the shapes of the downloads are real.

mod replay;
mod review;
mod safety;
mod store;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use octarr_core::actions::{
	Actor, Kernel, Mode, Outcome, OutcomeKind, PlaybookMode, Proposal, Status,
};
use octarr_core::db::{Database, DbOptions};
use octarr_core::events::Events;
use octarr_core::service::BoxFuture;
use serde_json::json;

use super::arr::OfferedFile;
use super::dispatch::{ArrFile, Download, Proposer};
use super::enrich::Disabled;
use super::handlers::Polling;
use super::memory::{MemoryArr, MemoryArrs, State};
use super::reviews::{MemoryReviews, Reviews};
use super::{live, playbooks};
use crate::import::{
	DownloadFile, ExistingFile, GrabbedRelease, ImportInput, MediaFacts, Quality, QualityProfile,
	TargetEpisode,
};
use crate::settings::{ImportPolicy, Settings};
use crate::titles::{EpisodeId, Resolution, SeasonLayout, Source};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const SERVICE: &str = "healer";
const APP: &str = "main";
const SERIES: i64 = 7;
const DOWNLOAD: &str = "C0FFEE00000000000000000000000000000000AB";
const QUEUE_ROW: i64 = 41;
const GIB: u64 = 1 << 30;
const FOLDER: &str = "/downloads/pack";

const WEB_1080: Quality = Quality {
	source: Some(Source::WebDl),
	resolution: Some(Resolution::Hd1080),
};

static SCRATCHES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A folder of the test's own, removed at the end.
struct Scratch(PathBuf);

impl Scratch {
	fn new() -> std::io::Result<Self> {
		let stamp = SystemTime::now()
			.duration_since(SystemTime::UNIX_EPOCH)
			.unwrap_or_default()
			.as_nanos();
		// Tests run at once, and two can read one clock tick
		let count = SCRATCHES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
		let path = std::env::temp_dir().join(format!(
			"octarr-import-{}-{stamp}-{count}",
			std::process::id()
		));
		std::fs::create_dir_all(&path)?;
		Ok(Self(path))
	}
}

impl Drop for Scratch {
	fn drop(&mut self) {
		let _ = std::fs::remove_dir_all(&self.0);
	}
}

/// The kernel as a service's playbook proposes to it.
struct AsPlaybook(Kernel);

impl Proposer for AsPlaybook {
	fn propose(
		&self,
		proposal: Proposal,
	) -> BoxFuture<'_, Result<Outcome, octarr_core::actions::ActionError>> {
		Box::pin(self.0.propose(SERVICE, proposal, Actor::playbook()))
	}

	fn mode<'a>(
		&'a self,
		playbook: &'a str,
	) -> BoxFuture<'a, Result<PlaybookMode, octarr_core::actions::ActionError>> {
		Box::pin(self.0.effective_mode(SERVICE, playbook))
	}

	fn status<'a>(
		&'a self,
		action: &'a str,
	) -> BoxFuture<'a, Result<Status, octarr_core::actions::ActionError>> {
		Box::pin(async move { Ok(self.0.action(action).await?.status) })
	}
}

/// A kernel on a migrated database, the import playbooks registered with an arr in memory, and
/// the reviews in memory.
struct Rig {
	_dir: Scratch,
	kernel: AsPlaybook,
	arr: Arc<MemoryArr>,
	reviews: Arc<MemoryReviews>,
	settings: Settings,
	/// The review page's locks.
	gate: crate::web::mapping::Gate,
}

impl Rig {
	/// The playbooks in the mode they start in, under `policy`, and the global mode `auto`.
	async fn new(state: State, policy: ImportPolicy) -> Result<Self, Box<dyn std::error::Error>> {
		let dir = Scratch::new()?;
		let db = Database::open(dir.0.join("octarr.db"), DbOptions::default()).await?;
		db.migrate(&[]).await?;
		let kernel = Kernel::new(db, Events::new(0));
		kernel.set_mode(Mode::Auto, &Actor::user("owner")).await?;
		let arr = MemoryArr::new(APP, state);
		let reviews = Arc::new(MemoryReviews::default());
		let arrs: Arc<dyn super::arr::Arrs> = Arc::new(MemoryArrs(Arc::clone(&arr)));
		let store: Arc<dyn Reviews> = Arc::clone(&reviews) as Arc<dyn Reviews>;
		let polling = Polling {
			looks: 1,
			every: Duration::ZERO,
		};

		for (name, playbook) in playbooks(&arrs, &store, &policy, polling) {
			kernel.register(SERVICE, name, playbook)?;
		}

		Ok(Self {
			_dir: dir,
			kernel: AsPlaybook(kernel),
			arr,
			reviews,
			settings: Settings {
				import: policy,
				..Settings::default()
			},
			gate: crate::web::mapping::Gate::default(),
		})
	}

	/// The same, with every import playbook switched to `mode` by the owner.
	async fn in_mode(
		state: State,
		policy: ImportPolicy,
		mode: PlaybookMode,
	) -> Result<Self, Box<dyn std::error::Error>> {
		let rig = Self::new(state, policy).await?;

		for name in [
			super::IMPORT,
			super::IMPORT_EARLY,
			super::IMPORT_REVIEWED,
			super::RELEASE,
			super::SEARCH,
			super::REFRESH,
		] {
			rig.kernel
				.0
				.set_playbook_mode(SERVICE, Some(name), Some(mode), &Actor::user("owner"))
				.await?;
		}

		Ok(rig)
	}

	async fn act(
		&self,
		input: &ImportInput,
		download: &Download,
	) -> Result<Vec<Outcome>, octarr_core::actions::ActionError> {
		self.act_at(input, download, 1_000).await
	}

	/// The plan's `steps` for the download, proposed at `now`.
	async fn run(
		&self,
		steps: Vec<super::dispatch::Step>,
		now: i64,
	) -> Result<Vec<Outcome>, octarr_core::actions::ActionError> {
		let arrs = MemoryArrs(Arc::clone(&self.arr));
		let ways = super::dispatch::Ways {
			proposer: &self.kernel,
			reviews: self.reviews.as_ref(),
			arrs: &arrs,
		};

		super::dispatch::run(ways, DOWNLOAD, steps, now).await
	}

	/// The searches kept, made at `now` where they are due.
	async fn follow_ups(
		&self,
		now: i64,
	) -> Result<Vec<Outcome>, octarr_core::actions::ActionError> {
		let arrs = MemoryArrs(Arc::clone(&self.arr));
		let ways = super::dispatch::Ways {
			proposer: &self.kernel,
			reviews: self.reviews.as_ref(),
			arrs: &arrs,
		};

		super::dispatch::follow_ups(ways, now).await
	}

	/// One pass over the download at `now`.
	async fn act_at(
		&self,
		input: &ImportInput,
		download: &Download,
		now: i64,
	) -> Result<Vec<Outcome>, octarr_core::actions::ActionError> {
		let arrs = MemoryArrs(Arc::clone(&self.arr));
		let ways = super::dispatch::Ways {
			proposer: &self.kernel,
			reviews: self.reviews.as_ref(),
			arrs: &arrs,
		};

		live::act(ways, &Disabled, &self.settings, input, download, now).await
	}

	/// The playbook and status of each row of the ledger, oldest first.
	async fn ledger(&self) -> Result<Vec<(String, Status)>, Box<dyn std::error::Error>> {
		let mut rows: Vec<(String, Status)> = self
			.kernel
			.0
			.list(octarr_core::actions::Filter::default())
			.await?
			.into_iter()
			.map(|row| (row.playbook, row.status))
			.collect();
		rows.reverse();
		Ok(rows)
	}
}

/// What each outcome came to.
fn results(outcomes: &[Outcome]) -> Vec<OutcomeKind> {
	outcomes.iter().map(|outcome| outcome.result).collect()
}

/// Episode `number` of `season`, with id `season * 100 + number`, running 23 minutes.
fn episode(season: u32, number: u32, title: &str) -> TargetEpisode {
	TargetEpisode {
		id: u64::from(season * 100 + number),
		number: EpisodeId::new(season, number),
		title: title.to_owned(),
		runtime_minutes: Some(23),
		existing: ExistingFile::None,
	}
}

fn with_file(mut episode: TargetEpisode) -> TargetEpisode {
	episode.existing = ExistingFile::Present {
		quality: WEB_1080,
		failed_file_check: false,
	};
	episode
}

fn file(path: &str, complete: bool, seconds: Option<u32>) -> DownloadFile {
	DownloadFile {
		path: path.to_owned(),
		size: GIB,
		complete,
		hint: None,
		media: seconds.map(|seconds| MediaFacts {
			duration_seconds: Some(seconds),
			audio_tracks: Some(1),
			audio_languages: Vec::new(),
		}),
	}
}

fn input(
	files: Vec<DownloadFile>,
	episodes: Vec<TargetEpisode>,
	release: &str,
	counts: &[u32],
	finished: bool,
) -> ImportInput {
	ImportInput {
		files,
		candidates: Vec::new(),
		episodes,
		requested_episodes: None,
		release: GrabbedRelease {
			title: release.to_owned(),
			layout: SeasonLayout::from_counts(counts),
			series_titles: vec!["Copperline".to_owned()],
			finished,
		},
		profile: QualityProfile {
			order: vec![WEB_1080],
		},
	}
}

/// The download as the arr has it, offering every file of `input`.
fn download(input: &ImportInput, queued: &[i64]) -> Download {
	let offered: Vec<OfferedFile> = input
		.files
		.iter()
		.map(|file| OfferedFile {
			path: format!("{FOLDER}/{}", file.path),
			size: file.size,
		})
		.collect();

	Download {
		app: APP.to_owned(),
		series: SERIES,
		id: DOWNLOAD.to_owned(),
		queue: vec![QUEUE_ROW],
		queued_episodes: queued.to_vec(),
		messages: Vec::new(),
		offered,
		files: input
			.files
			.iter()
			.map(|file| {
				(
					file.path.clone(),
					ArrFile {
						full_path: format!("{FOLDER}/{}", file.path),
						quality: Some(json!({ "quality": { "id": 3, "name": "WEBDL-1080p" } })),
						languages: Some(json!([{ "id": 1, "name": "English" }])),
						release_group: Some("NOGRP".to_owned()),
					},
				)
			})
			.collect(),
		episode_files: files_of(input),
	}
}

/// The file each episode of `input` has, by a file id equal to the episode's.
fn files_of(input: &ImportInput) -> BTreeMap<i64, Option<i64>> {
	input
		.episodes
		.iter()
		.map(|episode| {
			let file = match episode.existing {
				ExistingFile::None => None,
				ExistingFile::Present { .. } => Some(i64::try_from(episode.id).unwrap_or(0)),
			};
			(i64::try_from(episode.id).unwrap_or(0), file)
		})
		.collect()
}

/// What the arr holds for `input`: each episode with a file or none, and the download's row.
fn state(input: &ImportInput, download: &Download) -> State {
	State {
		episodes: files_of(input),
		queue: BTreeMap::from([(DOWNLOAD.to_owned(), vec![QUEUE_ROW])]),
		offered: BTreeMap::from([(DOWNLOAD.to_owned(), download.offered.clone())]),
		..State::default()
	}
}
