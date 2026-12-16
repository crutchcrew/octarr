//! The import playbooks against the stack itself: Sonarr's tentacle behind the arr seam, and the
//! pass that looks at the downloads Sonarr could not import, maps them and proposes the plan.
//!
//! Everything a plan is made from is read here: what Sonarr offers for manual import and why it
//! refuses it, the series' episodes and files, the quality profile, how far each file of the
//! download is, and the headers of the files the healer can see on its mount of the media, which
//! it never writes.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use octarr_core::actions::WritePermit;
use octarr_core::db::unix_ms;
use octarr_core::log;
use octarr_core::service::{BoxFuture, Context};
use octarr_tentacles::Instant;
use octarr_tentacles::download::{DownloadClient, TransferId};
use octarr_tentacles::qbittorrent::QBittorrent;
use octarr_tentacles::sonarr::{
	CommandResult, CommandStatus, ImportFile, ImportMode, ManualImportItem, QueueItem, Sonarr,
	TrackedDownloadState,
};
use octarr_tentacles::transmission::Transmission;

use super::arr::{ArrError, Arrs, CommandState, FileId, ImportArr, OfferedFile, QueueNow};
use super::dispatch::{self, ArrFile, Download, Step, Ways};
use super::enrich::{self, Enricher};
use super::reviews::Reviews;
use crate::import::{
	self, ArrCandidate, DownloadFile, ExistingFile, GrabbedRelease, ImportInput, MediaFacts,
	Quality, QualityProfile, Rejection, TargetEpisode,
};
use crate::media::{self, Reading, TrackKind};
use crate::settings::Settings;
use crate::titles::{self, EpisodeId, SeasonInfo, SeasonLayout};

/// How long one read or write of the arr may take.
const CALL: Duration = Duration::from_secs(30);

/// The most downloads one pass maps: the rest wait for the next.
const DOWNLOADS_PER_PASS: usize = 4;

/// The most files of one download whose headers are read.
const HEADER_READS: usize = 64;

fn deadline() -> Instant {
	Instant::now() + CALL
}

/// One Sonarr behind the arr seam, and the healer's map of the paths it names.
pub struct SonarrArr(pub Arc<Sonarr>, pub Arc<Settings>);

impl ImportArr for SonarrArr {
	fn episode_files(
		&self,
		series: i64,
	) -> BoxFuture<'_, Result<BTreeMap<i64, Option<FileId>>, ArrError>> {
		Box::pin(async move {
			let episodes = self.0.episodes_now(series, deadline()).await?;

			Ok(episodes
				.into_iter()
				.map(|episode| {
					let file = episode.episode_file_id;
					(episode.id, (episode.has_file && file != 0).then_some(file))
				})
				.collect())
		})
	}

	fn queue_rows<'a>(&'a self, download: &'a str) -> BoxFuture<'a, Result<Vec<i64>, ArrError>> {
		Box::pin(async move {
			Ok(self
				.0
				.queue_rows(download, deadline())
				.await?
				.into_iter()
				.map(|row| row.id)
				.collect())
		})
	}

	fn queue_now<'a>(&'a self, download: &'a str) -> BoxFuture<'a, Result<QueueNow, ArrError>> {
		Box::pin(async move {
			let read = self.0.queue_rows_now(download, deadline()).await?;

			Ok(QueueNow {
				rows: read.records.into_iter().map(|row| row.id).collect(),
				shift_seen: read.shift_seen,
			})
		})
	}

	fn offered<'a>(
		&'a self,
		download: &'a str,
	) -> BoxFuture<'a, Result<Vec<OfferedFile>, ArrError>> {
		Box::pin(async move {
			Ok(self
				.0
				.manual_import_candidates(download, deadline())
				.await?
				.into_iter()
				.map(|item| OfferedFile {
					path: item.path,
					size: u64::try_from(item.size).unwrap_or(0),
				})
				.collect())
		})
	}

	fn command(&self, id: i64) -> BoxFuture<'_, Result<CommandState, ArrError>> {
		Box::pin(async move {
			let command = self.0.command(id, deadline()).await?;

			Ok(match (command.status, command.result) {
				(CommandStatus::Completed, CommandResult::Unsuccessful)
				| (
					CommandStatus::Failed
					| CommandStatus::Aborted
					| CommandStatus::Cancelled
					| CommandStatus::Orphaned,
					_,
				) => CommandState::Failed,
				(CommandStatus::Completed, _) => CommandState::Completed,
				_ => CommandState::Waiting,
			})
		})
	}

	fn import<'a>(
		&'a self,
		permit: &'a WritePermit,
		download: &'a str,
		files: &'a [ImportFile],
		mode: ImportMode,
	) -> BoxFuture<'a, Result<i64, ArrError>> {
		Box::pin(async move {
			Ok(self
				.0
				.manual_import(permit, Some(download), files, mode, deadline())
				.await?
				.id)
		})
	}

	fn release<'a>(
		&'a self,
		permit: &'a WritePermit,
		download: &'a str,
		queue: i64,
		blocklist: bool,
	) -> BoxFuture<'a, Result<(), ArrError>> {
		Box::pin(async move {
			Ok(self
				.0
				.release(permit, download, queue, blocklist, deadline())
				.await?)
		})
	}

	fn search<'a>(
		&'a self,
		permit: &'a WritePermit,
		episode: i64,
	) -> BoxFuture<'a, Result<i64, ArrError>> {
		Box::pin(async move { Ok(self.0.search_episode(permit, episode, deadline()).await?.id) })
	}

	fn refresh<'a>(
		&'a self,
		permit: &'a WritePermit,
		series: i64,
	) -> BoxFuture<'a, Result<i64, ArrError>> {
		Box::pin(async move { Ok(self.0.refresh_series(permit, series, deadline()).await?.id) })
	}

	fn parsed<'a>(
		&'a self,
		name: &'a str,
	) -> BoxFuture<'a, Result<Option<super::arr::Parsed>, ArrError>> {
		Box::pin(async move {
			let parsed = self.0.parse(name, deadline()).await?;

			Ok(parsed.series.map(|series| {
				(
					series.id,
					parsed.episodes.iter().map(|episode| episode.id).collect(),
				)
			}))
		})
	}

	fn hardlink_refusal<'a>(
		&'a self,
		paths: &'a [String],
		series: i64,
	) -> BoxFuture<'a, Result<Option<String>, ArrError>> {
		Box::pin(async move {
			let links = self
				.0
				.media_management(deadline())
				.await?
				.copy_using_hardlinks;
			let all = self.0.series(deadline()).await?;
			let library = all
				.iter()
				.find(|one| one.id == series)
				.and_then(|one| one.path.as_deref())
				.and_then(|path| self.1.local_path(path));
			let (settings, paths) = (Arc::clone(&self.1), paths.to_vec());
			let verdict = tokio::task::spawn_blocking(move || {
				let library = library.as_deref().and_then(folder_device);
				link_check(&settings, links, &paths, library, file_device)
			})
			.await
			.unwrap_or_else(|_| Some("The filesystems could not be read.".to_owned()));

			Ok(verdict)
		})
	}
}

/// Why importing the files at `paths`, as the arr names them, would copy them rather than link
/// them into a series' folder on `library`: each file is read where the healer sees it, and one
/// it can't place or read is never taken to be on the same filesystem.
pub fn link_check(
	settings: &Settings,
	links: bool,
	paths: &[String],
	library: Option<u64>,
	device: impl Fn(&std::path::Path) -> Option<u64>,
) -> Option<String> {
	let files: Vec<Option<u64>> = paths
		.iter()
		.map(|path| settings.local_path(path).and_then(|local| device(&local)))
		.collect();

	super::arr::hardlink_verdict(links, &files, library)
}

/// The filesystem the file at `path` is on, read from the file opened: one the healer can't open
/// is never taken to be on the library's, whatever its folder says.
#[must_use]
pub fn file_device(path: &std::path::Path) -> Option<u64> {
	device(&std::fs::File::open(path).ok()?.metadata().ok()?)
}

/// The filesystem the folder at `path` is on, or the nearest folder above it that exists: a
/// series' folder is made by its first import.
#[must_use]
pub fn folder_device(path: &std::path::Path) -> Option<u64> {
	let found = path
		.ancestors()
		.find_map(|folder| std::fs::metadata(folder).ok())?;

	device(&found)
}

#[cfg(unix)]
#[expect(
	clippy::unnecessary_wraps,
	reason = "Where the filesystem can't be read the same function answers None"
)]
fn device(metadata: &std::fs::Metadata) -> Option<u64> {
	use std::os::unix::fs::MetadataExt as _;

	Some(metadata.dev())
}

// Elsewhere the filesystem can't be read: an early import is refused rather than copied
#[cfg(not(unix))]
fn device(_metadata: &std::fs::Metadata) -> Option<u64> {
	None
}

/// The Sonarr instances the configuration holds now, and the healer's map of their paths.
pub struct ContextArrs(pub Context, pub Arc<Settings>);

impl Arrs for ContextArrs {
	fn arr(&self, name: &str) -> Option<Arc<dyn ImportArr>> {
		self.0
			.latest_apps()
			.get::<Sonarr>(name)
			.map(|sonarr| Arc::new(SonarrArr(sonarr, Arc::clone(&self.1))) as Arc<dyn ImportArr>)
	}
}

/// Whether the arr has a download its import waits on, or one still downloading whose finished
/// files may go in early.
fn waits(row: &QueueItem, early: bool) -> bool {
	match row.tracked_download_state {
		TrackedDownloadState::ImportBlocked | TrackedDownloadState::ImportPending => true,
		TrackedDownloadState::Downloading => early,
		_ => false,
	}
}

/// A quality as the arr names it, such as `WEBDL-1080p`.
fn quality_named(name: &str) -> Quality {
	let parsed = titles::parse(name);

	Quality {
		source: parsed.source.map(|source| source.value),
		resolution: parsed.resolution.map(|resolution| resolution.value),
	}
}

fn quality_of(value: Option<&serde_json::Value>) -> Option<Quality> {
	let name = value?.get("quality")?.get("name")?.as_str()?;

	Some(quality_named(name))
}

fn profile_of(profile: Option<&octarr_tentacles::sonarr::QualityProfile>) -> QualityProfile {
	fn walk(items: &[octarr_tentacles::sonarr::QualityProfileItem], out: &mut Vec<Quality>) {
		for item in items {
			if !item.items.is_empty() {
				walk(&item.items, out);
			} else if item.allowed
				&& let Some(name) = item
					.quality
					.as_ref()
					.and_then(|quality| quality.name.as_deref())
			{
				out.push(quality_named(name));
			}
		}
	}

	let mut order = Vec::new();
	if let Some(profile) = profile {
		walk(&profile.items, &mut order);
	}

	QualityProfile { order }
}

/// The path of a candidate inside its download.
fn inside(item: &ManualImportItem) -> String {
	item.relative_path
		.clone()
		.unwrap_or_else(|| item.path.rsplit('/').next().unwrap_or_default().to_owned())
}

/// What the headers of the file at `path`, as the arr sees it, say: read from the healer's own
/// mount of the media, never following a link, on a blocking thread.
async fn header(settings: &Settings, path: &str) -> Option<MediaFacts> {
	let local = settings.local_path(path)?;
	let map = settings
		.download_paths
		.iter()
		.filter(|map| local.starts_with(&map.local))
		.max_by_key(|map| map.local.as_os_str().len())?;
	let parts: Vec<String> = local
		.strip_prefix(&map.local)
		.ok()?
		.components()
		.map(|part| part.as_os_str().to_string_lossy().into_owned())
		.collect();
	let root = map.local.clone();

	tokio::task::spawn_blocking(move || {
		let file = crate::observe::inspect::confined(&root, &parts)?.into_file()?;
		let len = file.metadata().ok()?.len();
		let reading = media::read(std::io::BufReader::new(file), len).ok()?;
		let media = match reading {
			Reading::Complete(media) => media,
			partial => partial.media()?.clone(),
		};
		let audio: Vec<_> = media
			.tracks
			.iter()
			.filter(|track| track.kind == TrackKind::Audio)
			.collect();

		Some(MediaFacts {
			duration_seconds: media
				.duration
				.and_then(|duration| u32::try_from(duration.as_secs()).ok()),
			audio_tracks: u32::try_from(audio.len()).ok(),
			audio_languages: Vec::new(),
		})
	})
	.await
	.ok()
	.flatten()
}

/// How far each file of the download is, by its path inside it, from the client that holds it.
async fn progress(context: &Context, download: &str) -> BTreeMap<String, bool> {
	let apps = context.apps();
	let mut clients: Vec<Arc<dyn DownloadClient>> = Vec::new();
	for one in apps.all::<QBittorrent>() {
		clients.push(one.client);
	}
	for one in apps.all::<Transmission>() {
		clients.push(one.client);
	}
	let id = TransferId::new(download.to_lowercase());

	for client in clients {
		if let Ok(detail) = client.detail(&id, deadline()).await {
			return detail
				.files
				.into_iter()
				.map(|file| (file.name, file.progress >= 1.0))
				.collect();
		}
	}

	BTreeMap::new()
}

/// Whether the client says the file at `path` inside the download is complete; `fallback` when
/// the client does not list it.
fn complete(progress: &BTreeMap<String, bool>, path: &str, fallback: bool) -> bool {
	progress
		.iter()
		.find(|(name, _)| name.ends_with(path) || path.ends_with(name.as_str()))
		.map_or(fallback, |(_, done)| *done)
}

/// The series' episodes as the mapper reads them, and its seasons.
fn episodes_of(
	series: &octarr_tentacles::sonarr::Series,
	episodes: &[octarr_tentacles::sonarr::Episode],
	files: &[octarr_tentacles::sonarr::EpisodeFile],
) -> (Vec<TargetEpisode>, SeasonLayout) {
	let file_quality: BTreeMap<i64, Quality> = files
		.iter()
		.filter_map(|file| {
			let name = file.quality.as_ref()?.quality.as_ref()?.name.as_deref()?;
			Some((file.id, quality_named(name)))
		})
		.collect();
	let mut counts: BTreeMap<u32, u32> = BTreeMap::new();
	let target_episodes = episodes
		.iter()
		.filter_map(|episode| {
			let id = u64::try_from(episode.id).ok()?;
			let number = EpisodeId::new(
				u32::try_from(episode.season_number).ok()?,
				u32::try_from(episode.episode_number).ok()?,
			);
			*counts.entry(number.season).or_default() += 1;

			Some(TargetEpisode {
				id,
				number,
				title: episode.title.clone().unwrap_or_default(),
				runtime_minutes: u32::try_from(series.runtime)
					.ok()
					.filter(|minutes| *minutes > 0),
				existing: if episode.has_file && episode.episode_file_id != 0 {
					file_quality.get(&episode.episode_file_id).map_or(
						ExistingFile::Present {
							quality: Quality {
								source: None,
								resolution: None,
							},
							failed_file_check: false,
						},
						|quality| ExistingFile::Present {
							quality: *quality,
							failed_file_check: false,
						},
					)
				} else {
					ExistingFile::None
				},
			})
		})
		.collect();
	let layout = SeasonLayout::new(counts.iter().filter(|(season, _)| **season > 0).map(
		|(season, episodes)| SeasonInfo {
			number: *season,
			episodes: *episodes,
			years: None,
		},
	));

	(target_episodes, layout)
}

/// What the arr offers for a download, read four ways.
struct Gathered {
	files: Vec<DownloadFile>,
	candidates: Vec<ArrCandidate>,
	arr: BTreeMap<String, ArrFile>,
	offered: Vec<OfferedFile>,
}

/// The files the arr offers for a download: as the mapper reads them, with their headers read
/// where the healer can see them, and as the arr wrote them.
async fn offered(
	settings: &Settings,
	candidates: &[ManualImportItem],
	progress: &BTreeMap<String, bool>,
	finished: bool,
) -> Gathered {
	let mut download_files = Vec::new();
	let mut arr_files = BTreeMap::new();
	let mut arr_candidates = Vec::new();
	let mut offered = Vec::new();

	for (index, item) in candidates.iter().enumerate() {
		let path = inside(item);
		let media = if index < HEADER_READS {
			header(settings, &item.path).await
		} else {
			None
		};

		download_files.push(DownloadFile {
			path: path.clone(),
			size: u64::try_from(item.size).unwrap_or(0),
			complete: complete(progress, &path, finished),
			hint: None,
			media,
		});
		arr_candidates.push(ArrCandidate {
			path: path.clone(),
			episodes: item
				.episodes
				.iter()
				.filter_map(|episode| u64::try_from(episode.id).ok())
				.collect(),
			rejections: item
				.rejections
				.iter()
				.filter_map(|rejection| rejection.reason.as_deref().map(Rejection::from_message))
				.collect(),
			quality: quality_of(item.quality.as_ref()),
			languages: Vec::new(),
		});
		arr_files.insert(
			path,
			ArrFile {
				full_path: item.path.clone(),
				quality: item.quality.clone(),
				languages: item.languages.clone(),
				release_group: item.release_group.clone(),
			},
		);
		offered.push(OfferedFile {
			path: item.path.clone(),
			size: u64::try_from(item.size).unwrap_or(0),
		});
	}

	Gathered {
		files: download_files,
		candidates: arr_candidates,
		arr: arr_files,
		offered,
	}
}

/// What the mapper and the dispatcher read for the download whose queue rows are `rows`.
async fn gather(
	context: &Context,
	settings: &Settings,
	name: &str,
	sonarr: &Sonarr,
	rows: &[QueueItem],
) -> Result<Option<(ImportInput, Download)>, ArrError> {
	let Some(first) = rows.first() else {
		return Ok(None);
	};
	let (Some(series_id), Some(download_id)) = (first.series_id, first.download_id.clone()) else {
		return Ok(None);
	};
	let candidates = sonarr
		.manual_import_candidates(&download_id, deadline())
		.await?;

	if candidates.is_empty() {
		return Ok(None);
	}

	let all_series = sonarr.series(deadline()).await?;
	let Some(series) = all_series.iter().find(|series| series.id == series_id) else {
		return Ok(None);
	};
	let episodes = sonarr.episodes_now(series_id, deadline()).await?;
	let files = sonarr.episode_files(series_id, deadline()).await?;
	let profiles = sonarr.quality_profiles(deadline()).await?;
	let finished = first.tracked_download_state != TrackedDownloadState::Downloading;
	let progress = progress(context, &download_id).await;

	let (target_episodes, layout) = episodes_of(series, &episodes, &files);

	let Gathered {
		files: download_files,
		candidates: arr_candidates,
		arr: arr_files,
		offered,
	} = offered(settings, &candidates, &progress, finished).await;

	let input = ImportInput {
		files: download_files,
		candidates: arr_candidates,
		episodes: target_episodes,
		requested_episodes: None,
		release: GrabbedRelease {
			title: first.title.clone().unwrap_or_default(),
			layout,
			series_titles: vec![series.title.clone()],
			finished,
		},
		profile: profile_of(
			profiles
				.iter()
				.find(|profile| profile.id == series.quality_profile_id),
		),
	};
	let download = Download {
		app: name.to_owned(),
		series: series_id,
		id: download_id,
		queue: rows.iter().map(|row| row.id).collect(),
		queued_episodes: rows
			.iter()
			.filter_map(|row| row.episode_id)
			.collect::<BTreeSet<_>>()
			.into_iter()
			.collect(),
		messages: rows
			.iter()
			.flat_map(|row| row.status_messages.iter())
			.flat_map(|status| status.messages.iter().cloned())
			.collect(),
		offered,
		files: arr_files,
		episode_files: episodes
			.iter()
			.map(|episode| {
				let file = episode.episode_file_id;
				(episode.id, (episode.has_file && file != 0).then_some(file))
			})
			.collect(),
	};

	Ok(Some((input, download)))
}

/// Maps `input`, and proposes what the plan takes from where the last pass left it. The outcome
/// of each step proposed.
///
/// # Errors
///
/// When the kernel or the reviews' store fails.
pub async fn act(
	ways: Ways<'_>,
	enricher: &dyn Enricher,
	settings: &Settings,
	input: &ImportInput,
	download: &Download,
	now: i64,
) -> Result<Vec<octarr_core::actions::Outcome>, octarr_core::actions::ActionError> {
	let plan = import::plan(input);
	let mut steps = dispatch::steps(&plan, input, download, &settings.import);

	for step in &mut steps {
		if let Step::Review { draft, .. } = step {
			enrich::enrich(draft, enricher).await;
		}
	}

	dispatch::run(ways, &download.id, steps, now).await
}

/// One pass over every Sonarr's queue: each download whose import waits, up to a few per pass,
/// is mapped and its plan proposed. Then the searches plans still owe are made, whatever the
/// queues hold now.
pub async fn pass(
	context: &Context,
	settings: &Settings,
	reviews: &dyn Reviews,
	enricher: &dyn Enricher,
) {
	let arrs = ContextArrs(context.clone(), Arc::new(settings.clone()));
	let ways = Ways {
		proposer: context.actions(),
		reviews,
		arrs: &arrs,
	};

	queues(context, settings, ways, enricher).await;

	if let Err(error) = dispatch::follow_ups(ways, unix_ms()).await {
		log::warn(format_args!(
			"healer: the import pass could not make the searches it owes: {error}"
		));
	}
}

async fn queues(context: &Context, settings: &Settings, ways: Ways<'_>, enricher: &dyn Enricher) {
	let early = settings.import.early_import;
	let mut left = DOWNLOADS_PER_PASS;

	for sonarr in context.apps().all::<Sonarr>() {
		let queue = match sonarr.client.queue(deadline()).await {
			Ok(queue) => queue,
			Err(error) => {
				log::warn(format_args!(
					"healer: the import pass could not read the queue of {}: {:?}",
					sonarr.name,
					error.class()
				));
				continue;
			}
		};
		let mut downloads: BTreeMap<String, Vec<QueueItem>> = BTreeMap::new();

		for row in queue.records.iter().filter(|row| waits(row, early)) {
			if let Some(id) = &row.download_id {
				downloads.entry(id.clone()).or_default().push(row.clone());
			}
		}

		for rows in downloads.values() {
			if left == 0 {
				return;
			}
			left -= 1;

			let gathered = gather(context, settings, &sonarr.name, &sonarr.client, rows).await;
			let (input, download) = match gathered {
				Ok(Some(found)) => found,
				Ok(None) => continue,
				Err(error) => {
					log::warn(format_args!(
						"healer: the import pass could not read a download: {error}"
					));
					continue;
				}
			};

			if let Err(error) = act(ways, enricher, settings, &input, &download, unix_ms()).await {
				log::warn(format_args!(
					"healer: the import pass could not propose: {error}"
				));
			}
		}
	}
}

/// What the service mounts of the import playbooks.
pub struct Mounted {
	/// The arr instances the handlers and the review page reach.
	pub arrs: Arc<dyn Arrs>,
	/// The reviews.
	pub reviews: Arc<dyn Reviews>,
	/// The review page's routes.
	pub router: axum::Router,
}

/// Registers the import playbooks with the kernel and builds the review page's routes.
///
/// # Errors
///
/// When a playbook can't be registered.
pub fn mount(
	context: &Context,
	settings: &Settings,
) -> Result<Mounted, octarr_core::service::MountError> {
	let reviews: Arc<dyn Reviews> = Arc::new(super::reviews::DbReviews(context.db().clone()));
	let arrs: Arc<dyn Arrs> = Arc::new(ContextArrs(context.clone(), Arc::new(settings.clone())));
	#[cfg(feature = "e2e-rehearsal")]
	let (arrs, rehearsal) = rehearsal(arrs);

	for (name, playbook) in super::playbooks(
		&arrs,
		&reviews,
		&settings.import,
		super::handlers::Polling::default(),
	) {
		context
			.actions()
			.register(name, playbook)
			.map_err(|error| {
				octarr_core::service::MountError(format!("the {name} playbook: {error}"))
			})?;
	}

	let desk: Arc<dyn crate::web::mapping::Desk> = Arc::new(context.actions().clone());
	let router = crate::web::mapping::routes(Arc::clone(&reviews), Arc::clone(&arrs), desk);
	#[cfg(feature = "e2e-rehearsal")]
	let router = match rehearsal {
		Some(arr) => router.merge(rehearse(context, settings, &reviews, arr)),
		None => router,
	};

	Ok(Mounted {
		arrs,
		reviews,
		router,
	})
}

/// The rehearsal's arr in place of the configured ones, when the rehearsal is on.
#[cfg(feature = "e2e-rehearsal")]
fn rehearsal(arrs: Arc<dyn Arrs>) -> (Arc<dyn Arrs>, Option<Arc<super::memory::MemoryArr>>) {
	let on = octarr_core::config::Env::from_process()
		.get(super::rehearsal::SWITCH)
		.is_some_and(|value| value == "1");

	if on {
		let arr = super::rehearsal::arr();
		(
			Arc::new(super::memory::MemoryArrs(Arc::clone(&arr))),
			Some(arr),
		)
	} else {
		(arrs, None)
	}
}

/// `POST /api/v1/healer/mapping/rehearse`: maps the rehearsal's pack and proposes its plan, as a
/// pass would. The body may name a `variant`, a pack of its own.
#[cfg(feature = "e2e-rehearsal")]
fn rehearse(
	context: &Context,
	settings: &Settings,
	reviews: &Arc<dyn Reviews>,
	arr: Arc<super::memory::MemoryArr>,
) -> axum::Router {
	use axum::http::StatusCode;
	use octarr_core::auth::{Principal, Role};

	let (context, settings, reviews) = (context.clone(), settings.clone(), Arc::clone(reviews));

	axum::Router::new().route(
		"/mapping/rehearse",
		axum::routing::post(
			move |principal: Principal, body: axum::body::Bytes| {
				let (context, settings, reviews, arr) = (
					context.clone(),
					settings.clone(),
					Arc::clone(&reviews),
					Arc::clone(&arr),
				);

				async move {
					let admin = matches!(&principal, Principal::Session(session) if session.user.role.allows(Role::Admin));
					if !admin {
						return octarr_core::service::json(
							StatusCode::FORBIDDEN,
							&serde_json::json!({ "error": "forbidden" }),
						);
					}

					let body: serde_json::Value =
						serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
					let variant = body
						.get("variant")
						.and_then(serde_json::Value::as_u64)
						.unwrap_or(0);
					let (state, input, download) = super::rehearsal::pack(variant);
					*arr.state() = state;
					let draft = super::dispatch::draft(&import::plan(&input), &input, &download);
					let arrs = super::memory::MemoryArrs(Arc::clone(&arr));
					let ways = Ways {
						proposer: context.actions(),
						reviews: reviews.as_ref(),
						arrs: &arrs,
					};
					let outcomes = act(
						ways,
						&super::enrich::Disabled,
						&settings,
						&input,
						&download,
						unix_ms(),
					)
					.await;

					match outcomes {
						Ok(outcomes) => octarr_core::service::json(
							StatusCode::OK,
							&serde_json::json!({ "reviewId": draft.id(), "outcomes": outcomes }),
						),
						Err(error) => octarr_core::service::json(
							StatusCode::CONFLICT,
							&serde_json::json!({ "error": error.to_string() }),
						),
					}
				}
			},
		),
	)
}
