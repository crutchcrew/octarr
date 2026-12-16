//! Presence and identity in the media server, and the follow-up after an upgrade.
//!
//! The media server cannot be asked for an item by path or by provider id, so these checks match
//! the arr's files against a cached item list on octarr's side.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use super::model::{
	EpisodeNumber, PathMap, Provider, ProviderIds, extension, file_name, normalize_path, stem,
};
use crate::cause::Cause;
use crate::diagnose::ActionClass;
use crate::state::{ItemKey, Timestamp};

/// What reading the file's size on the library mount showed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskStat {
	/// The mount was not read this pass.
	Unread,
	Missing,
	Present {
		size: u64,
	},
}

/// A file the arr has on record for a tracked item, as the arr's paths name it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryFile {
	pub item: ItemKey,
	pub path: String,
	/// The size the arr recorded at import.
	pub size: u64,
	/// The ids the arr holds: the series' for an episode, the movie's for a movie.
	pub ids: ProviderIds,
	/// The episode the file holds, for an episode.
	pub episode: Option<EpisodeNumber>,
	pub imported_at: Timestamp,
	pub disk: DiskStat,
}

/// The episodes one media server item covers: one, or a run for a multi-episode file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EpisodeSpan {
	pub season: u32,
	pub first: u32,
	pub last: u32,
}

impl EpisodeSpan {
	#[must_use]
	pub fn contains(self, number: EpisodeNumber) -> bool {
		number.season == self.season && (self.first..=self.last).contains(&number.episode)
	}
}

/// An item of the media server's library, from the cached item list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaItem {
	pub id: String,
	/// The path as the media server sees it.
	pub path: String,
	pub name: String,
	/// The ids the media server matched: the series' for an episode, the movie's for a movie.
	pub ids: ProviderIds,
	pub episodes: Option<EpisodeSpan>,
	pub has_primary_image: bool,
}

/// The media server's library as one pass read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LibrarySnapshot {
	/// The server did not answer.
	Unreachable,
	/// The item list. `complete` is false when a page of it failed or was cut short.
	Listed {
		items: Vec<MediaItem>,
		complete: bool,
	},
}

/// The limits the presence check works within.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresencePolicy {
	/// How long after an import a file may still be absent from the media server.
	pub grace: Duration,
	/// When at least this share of the checked files, in percent, is absent at once, the
	/// listing is taken as broken rather than the files as missing.
	pub mass_absence_percent: u8,
	/// The share above only counts from this many checked files on.
	pub mass_absence_floor: usize,
	/// A file on disk smaller than this share of its recorded size, in percent, is truncated.
	pub truncated_percent: u8,
}

impl Default for PresencePolicy {
	fn default() -> Self {
		Self {
			grace: Duration::from_mins(30),
			mass_absence_percent: 50,
			mass_absence_floor: 10,
			truncated_percent: 90,
		}
	}
}

/// Why the media server's answer cannot be read as "absent".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutageReason {
	Unreachable,
	/// A page of the item list failed.
	IncompleteListing,
	/// The listing came back empty while the arr has files to show.
	EmptyListing,
	/// Too many files are absent at once for that to be the files' fault.
	MassAbsence {
		absent: usize,
		checked: usize,
	},
}

/// One outage state in place of a finding per file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outage {
	pub reason: OutageReason,
	/// How many files' presence verdicts are held until the server answers in full.
	pub held: usize,
}

impl Outage {
	#[must_use]
	pub const fn cause(&self) -> Cause {
		Cause::MediaServerUnreachable
	}

	#[must_use]
	pub const fn class(&self) -> ActionClass {
		ActionClass::A0
	}
}

/// What is wrong with a file on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskCondition {
	Missing,
	Empty,
	Truncated { size: u64, recorded: u64 },
}

/// What the media server has to show before a refresh counts as done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresenceCondition {
	/// The path as the media server sees it.
	pub path: String,
	pub ids: ProviderIds,
	/// The episode the entry has to cover, for an episode.
	pub episode: Option<EpisodeNumber>,
	/// After this a file still absent is escalated.
	pub deadline: Timestamp,
}

/// A targeted refresh of one path, and how to read back that it worked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshPlan {
	/// The path to report as updated, as the media server sees it. Never the library root.
	pub path: String,
	pub verify: PresenceCondition,
}

/// One thing wrong with one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LibraryFinding {
	FileMissingOnDisk {
		item: ItemKey,
		path: String,
		condition: DiskCondition,
	},
	NotInMediaServer {
		item: ItemKey,
		path: String,
		plan: RefreshPlan,
	},
	/// The media server matched the file to another title.
	Misidentified {
		item: ItemKey,
		path: String,
		media_item: String,
		expected: ProviderIds,
		found: ProviderIds,
		providers: Vec<Provider>,
	},
	/// The right series, the wrong episode.
	WrongEpisode {
		item: ItemKey,
		path: String,
		media_item: String,
		expected: EpisodeNumber,
		found: EpisodeSpan,
	},
	/// More than one item for the same file.
	DuplicateEntries {
		item: ItemKey,
		path: String,
		media_items: Vec<String>,
	},
}

impl LibraryFinding {
	#[must_use]
	pub const fn item(&self) -> ItemKey {
		match self {
			Self::FileMissingOnDisk { item, .. }
			| Self::NotInMediaServer { item, .. }
			| Self::Misidentified { item, .. }
			| Self::WrongEpisode { item, .. }
			| Self::DuplicateEntries { item, .. } => *item,
		}
	}

	#[must_use]
	pub const fn cause(&self) -> Cause {
		match self {
			Self::FileMissingOnDisk { .. } => Cause::FileMissingOnDisk,
			Self::NotInMediaServer { .. } => Cause::NotInMediaServer,
			Self::Misidentified { .. }
			| Self::WrongEpisode { .. }
			| Self::DuplicateEntries { .. } => Cause::Misidentified,
		}
	}

	/// A rescan or a path refresh is safe; a truncated file and a re-identify need the owner.
	#[must_use]
	pub const fn class(&self) -> ActionClass {
		match self {
			Self::FileMissingOnDisk {
				condition: DiskCondition::Truncated { .. },
				..
			}
			| Self::Misidentified { .. }
			| Self::WrongEpisode { .. }
			| Self::DuplicateEntries { .. } => ActionClass::A3,
			Self::FileMissingOnDisk { .. } | Self::NotInMediaServer { .. } => ActionClass::A1,
		}
	}
}

/// What one presence pass found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresenceReport {
	/// Set when the media server's answer cannot be trusted. Then `findings` holds only what the
	/// disk said, and nothing about the media server.
	pub outage: Option<Outage>,
	pub findings: Vec<LibraryFinding>,
}

/// Checks every file on disk and in the media server.
///
/// A file is looked for in the media server only once its grace after import has passed, and
/// only when the disk has it. When the server is down, a page of its listing failed, or so many
/// files are absent at once that the listing must be at fault, the report carries one outage and
/// no "absent" finding at all.
#[must_use]
pub fn check_library(
	files: &[LibraryFile],
	snapshot: &LibrarySnapshot,
	paths: &PathMap,
	policy: &PresencePolicy,
	now: Timestamp,
) -> PresenceReport {
	let mut findings = Vec::new();
	let mut on_disk = Vec::new();
	for file in files {
		match disk_condition(file, policy) {
			Some(condition) => findings.push(LibraryFinding::FileMissingOnDisk {
				item: file.item,
				path: file.path.clone(),
				condition,
			}),
			None => on_disk.push(file),
		}
	}
	let eligible: Vec<&LibraryFile> = on_disk
		.into_iter()
		.filter(|file| now >= file.imported_at.saturating_add(policy.grace))
		.collect();

	let items = match snapshot {
		LibrarySnapshot::Unreachable => {
			return outage(findings, OutageReason::Unreachable, eligible.len());
		}
		LibrarySnapshot::Listed {
			complete: false, ..
		} => {
			return outage(findings, OutageReason::IncompleteListing, eligible.len());
		}
		// An empty listing is never read as "the library is empty", whatever the arr holds or
		// however recent its imports are.
		LibrarySnapshot::Listed { items, .. } if items.is_empty() => {
			return outage(findings, OutageReason::EmptyListing, eligible.len());
		}
		LibrarySnapshot::Listed { items, .. } => items,
	};

	let mut by_path: BTreeMap<String, Vec<&MediaItem>> = BTreeMap::new();
	for item in items {
		by_path
			.entry(normalize_path(&item.path))
			.or_default()
			.push(item);
	}

	let mut media = Vec::new();
	let mut absent = 0;
	for file in &eligible {
		let path = paths.translate(&file.path);
		match by_path.get(&path).map(Vec::as_slice) {
			None | Some([]) => {
				absent += 1;
				media.push(LibraryFinding::NotInMediaServer {
					item: file.item,
					path: file.path.clone(),
					plan: refresh_plan(file, path, now, policy),
				});
			}
			Some([item]) => media.extend(identity(file, item)),
			Some(several) => media.push(LibraryFinding::DuplicateEntries {
				item: file.item,
				path: file.path.clone(),
				media_items: several.iter().map(|item| item.id.clone()).collect(),
			}),
		}
	}

	let checked = eligible.len();
	if checked >= policy.mass_absence_floor
		&& checked > 0
		&& absent * 100 >= checked * usize::from(policy.mass_absence_percent)
	{
		return outage(
			findings,
			OutageReason::MassAbsence { absent, checked },
			checked,
		);
	}

	findings.extend(media);
	PresenceReport {
		outage: None,
		findings,
	}
}

fn outage(findings: Vec<LibraryFinding>, reason: OutageReason, held: usize) -> PresenceReport {
	PresenceReport {
		outage: Some(Outage { reason, held }),
		findings,
	}
}

fn disk_condition(file: &LibraryFile, policy: &PresencePolicy) -> Option<DiskCondition> {
	match file.disk {
		DiskStat::Missing => Some(DiskCondition::Missing),
		DiskStat::Present { size: 0 } if file.size > 0 => Some(DiskCondition::Empty),
		DiskStat::Present { size }
			if u128::from(size) * 100
				< u128::from(file.size) * u128::from(policy.truncated_percent) =>
		{
			Some(DiskCondition::Truncated {
				size,
				recorded: file.size,
			})
		}
		DiskStat::Unread | DiskStat::Present { .. } => None,
	}
}

fn refresh_plan(
	file: &LibraryFile,
	path: String,
	now: Timestamp,
	policy: &PresencePolicy,
) -> RefreshPlan {
	RefreshPlan {
		verify: PresenceCondition {
			path: path.clone(),
			ids: file.ids.clone(),
			episode: file.episode,
			deadline: now.saturating_add(policy.grace),
		},
		path,
	}
}

fn identity(file: &LibraryFile, item: &MediaItem) -> Option<LibraryFinding> {
	let providers = file.ids.conflicts(&item.ids);
	if !providers.is_empty() {
		return Some(LibraryFinding::Misidentified {
			item: file.item,
			path: file.path.clone(),
			media_item: item.id.clone(),
			expected: file.ids.clone(),
			found: item.ids.clone(),
			providers,
		});
	}
	match (file.episode, item.episodes) {
		(Some(expected), Some(found)) if !found.contains(expected) => {
			Some(LibraryFinding::WrongEpisode {
				item: file.item,
				path: file.path.clone(),
				media_item: item.id.clone(),
				expected,
				found,
			})
		}
		_ => None,
	}
}

/// What a read-back after a path refresh says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verification {
	/// One entry at the path, with the right ids and the right episode.
	Confirmed { media_item: String },
	/// Not there yet, and the deadline has not passed.
	Waiting,
	/// Still absent after the deadline.
	Escalate,
	/// The only entry at the path is another title or another episode.
	Mismatch { media_item: String },
	/// More than one entry at the path.
	Duplicate { media_items: Vec<String> },
	/// The server's answer cannot say either way: an outage, a listing cut short, or an empty
	/// one.
	Unknown,
}

/// Reads back whether a refreshed path is now in the media server, once, under the right ids
/// and the right episode.
///
/// The outage the presence check found, if any, is passed in: while it lasts nothing is read
/// back, so a broken listing never escalates a file.
#[must_use]
pub fn verify_presence(
	condition: &PresenceCondition,
	snapshot: &LibrarySnapshot,
	outage: Option<&Outage>,
	now: Timestamp,
) -> Verification {
	if outage.is_some() {
		return Verification::Unknown;
	}
	let LibrarySnapshot::Listed {
		items,
		complete: true,
	} = snapshot
	else {
		return Verification::Unknown;
	};
	if items.is_empty() {
		return Verification::Unknown;
	}
	let path = normalize_path(&condition.path);
	let found: Vec<&MediaItem> = items
		.iter()
		.filter(|item| normalize_path(&item.path) == path)
		.collect();
	match found.as_slice() {
		[] if now < condition.deadline => Verification::Waiting,
		[] => Verification::Escalate,
		[item] => {
			// With ids to compare, at least one has to agree: an entry with no ids, or only ids
			// of other providers, is not confirmed just because nothing contradicts it.
			let right_title = condition.ids.conflicts(&item.ids).is_empty()
				&& (condition.ids == ProviderIds::default() || condition.ids.shares_any(&item.ids));
			let right_episode = match (condition.episode, item.episodes) {
				(Some(expected), Some(span)) => span.contains(expected),
				(Some(_), None) => false,
				(None, _) => true,
			};
			if right_title && right_episode {
				Verification::Confirmed {
					media_item: item.id.clone(),
				}
			} else {
				Verification::Mismatch {
					media_item: item.id.clone(),
				}
			}
		}
		several => Verification::Duplicate {
			media_items: several.iter().map(|item| item.id.clone()).collect(),
		},
	}
}

/// The file an import replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplacedFile {
	pub path: String,
}

/// An import the arr reported, by webhook or from its history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedImport {
	pub item: ItemKey,
	/// The new file, as the arr's paths name it.
	pub path: String,
	/// Set when an older file made way for this one: an upgrade.
	pub replaced: Option<ReplacedFile>,
	/// The media server's item for the title, when it is known.
	pub media_item: Option<String>,
	pub at: Timestamp,
}

/// How an item refresh may touch the item.
///
/// The only value is [`RefreshOptions::IMAGES_ONLY`]: missing images are fetched, and the title,
/// the overview and every other field stay as they are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefreshOptions {
	pub metadata_mode: RefreshMode,
	pub image_mode: RefreshMode,
	pub replace_all_metadata: bool,
	pub replace_all_images: bool,
}

impl RefreshOptions {
	pub const IMAGES_ONLY: Self = Self {
		metadata_mode: RefreshMode::None,
		image_mode: RefreshMode::FullRefresh,
		replace_all_metadata: false,
		replace_all_images: false,
	};
}

/// A refresh mode of the media server's item refresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshMode {
	None,
	FullRefresh,
}

/// The item an image refresh is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshTarget {
	Item(String),
	/// The item is resolved by path once the path update has listed it.
	Path(String),
}

/// One step of the follow-up after an upgrade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FollowUpStep {
	/// Report the new file's path as updated, as the media server sees it.
	PathUpdate { path: String },
	/// Only sent while the library has embedded titles off: with them on, a refresh renames
	/// the item after the file. The executor checks again right before it sends.
	ImageRefresh {
		target: RefreshTarget,
		options: RefreshOptions,
		precondition: RefreshPrecondition,
	},
	/// Post the new file to the import hooks, so subtitles are extracted for it at once.
	SubtitleHook { path: String },
}

/// What has to hold before an item refresh is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshPrecondition {
	EmbeddedTitlesDisabled,
}

/// Whether the library takes item titles from the files' embedded titles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbeddedTitles {
	Disabled,
	Enabled,
	/// The library options were not read.
	Unknown,
}

/// The follow-up for one upgraded item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradeFollowUp {
	pub item: ItemKey,
	pub steps: Vec<FollowUpStep>,
	/// When the artwork and sidecars are checked for.
	pub check_by: Timestamp,
	/// Set when the image refresh is left out because embedded titles are not known to be off.
	pub refresh_held: Option<EmbeddedTitles>,
}

impl UpgradeFollowUp {
	#[must_use]
	pub const fn cause(&self) -> Cause {
		Cause::UpgradeRemovedSidecars
	}

	#[must_use]
	pub const fn class(&self) -> ActionClass {
		ActionClass::A1
	}
}

/// The follow-up when an import took the place of an older file, or `None` for a first import.
///
/// Every step names that one item or its one path: an upgrade never leads to a refresh of a
/// folder, a series or a library. The image refresh is only planned while embedded titles are
/// off in the library.
#[must_use]
pub fn upgrade_follow_up(
	import: &CompletedImport,
	paths: &PathMap,
	policy: &PresencePolicy,
	embedded_titles: EmbeddedTitles,
) -> Option<UpgradeFollowUp> {
	import.replaced.as_ref()?;
	let server_path = paths.translate(&import.path);
	let target = import.media_item.clone().map_or_else(
		|| RefreshTarget::Path(server_path.clone()),
		RefreshTarget::Item,
	);

	let mut steps = vec![FollowUpStep::PathUpdate { path: server_path }];
	let refresh_held = if embedded_titles == EmbeddedTitles::Disabled {
		steps.push(FollowUpStep::ImageRefresh {
			target,
			options: RefreshOptions::IMAGES_ONLY,
			precondition: RefreshPrecondition::EmbeddedTitlesDisabled,
		});
		None
	} else {
		Some(embedded_titles)
	};
	steps.push(FollowUpStep::SubtitleHook {
		path: import.path.clone(),
	});

	Some(UpgradeFollowUp {
		item: import.item,
		steps,
		check_by: import.at.saturating_add(policy.grace),
		refresh_held,
	})
}

/// A media folder and the names of the files in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderListing {
	pub folder: String,
	pub files: Vec<String>,
}

/// A folder that holds the media server's artwork beside the media, where the next upgrade can
/// delete it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExposedFolder {
	pub folder: String,
	pub artwork: Vec<String>,
}

/// The folders that still hold local artwork, in the order given.
#[must_use]
pub fn exposed_folders(listings: &[FolderListing]) -> Vec<ExposedFolder> {
	listings
		.iter()
		.filter_map(|listing| {
			let artwork: Vec<String> = listing
				.files
				.iter()
				.filter(|name| is_artwork(name))
				.cloned()
				.collect();
			(!artwork.is_empty()).then(|| ExposedFolder {
				folder: listing.folder.clone(),
				artwork,
			})
		})
		.collect()
}

/// What an upgrade took with it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpgradeLoss {
	/// Artwork, by its role: the file name, or the part after the video's name.
	pub artwork: Vec<String>,
	/// Sidecars, by the part after the video's name, such as `.en.srt`.
	pub sidecars: Vec<String>,
}

impl UpgradeLoss {
	#[must_use]
	pub fn is_empty(&self) -> bool {
		self.artwork.is_empty() && self.sidecars.is_empty()
	}
}

/// What was beside the old file and is not beside the new one.
///
/// Files named after the video are compared by what follows the name, so the old file's
/// `.en.srt` is found again as the new file's `.en.srt`.
#[must_use]
pub fn upgrade_loss(
	before: &FolderListing,
	after: &FolderListing,
	old_video: &str,
	new_video: &str,
) -> UpgradeLoss {
	let old_stem = stem(file_name(old_video));
	let new_stem = stem(file_name(new_video));
	let roles = |listing: &FolderListing, video: &str| {
		let mut artwork = BTreeSet::new();
		let mut sidecars = BTreeSet::new();
		for name in &listing.files {
			let role = name
				.strip_prefix(video)
				.filter(|rest| rest.starts_with(['.', '-']))
				.map_or_else(|| name.to_ascii_lowercase(), str::to_ascii_lowercase);
			if is_sidecar(name) {
				sidecars.insert(role);
			} else if is_artwork(name) {
				artwork.insert(role);
			}
		}
		(artwork, sidecars)
	};
	let (artwork_before, sidecars_before) = roles(before, old_stem);
	let (artwork_after, sidecars_after) = roles(after, new_stem);

	UpgradeLoss {
		artwork: artwork_before.difference(&artwork_after).cloned().collect(),
		sidecars: sidecars_before
			.difference(&sidecars_after)
			.cloned()
			.collect(),
	}
}

/// The fields of an item a follow-up must leave as they were.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemMetadata {
	pub name: String,
	pub original_title: Option<String>,
	pub sort_name: Option<String>,
	pub overview: Option<String>,
	pub production_year: Option<u32>,
	pub premiere_date: Option<Timestamp>,
	pub ids: ProviderIds,
	pub genres: Vec<String>,
	pub tags: Vec<String>,
}

impl ItemMetadata {
	/// The names of the fields that differ.
	#[must_use]
	pub fn changed_fields(&self, after: &Self) -> Vec<&'static str> {
		[
			("name", self.name != after.name),
			(
				"original_title",
				self.original_title != after.original_title,
			),
			("sort_name", self.sort_name != after.sort_name),
			("overview", self.overview != after.overview),
			(
				"production_year",
				self.production_year != after.production_year,
			),
			("premiere_date", self.premiere_date != after.premiere_date),
			("provider_ids", self.ids != after.ids),
			("genres", self.genres != after.genres),
			("tags", self.tags != after.tags),
		]
		.into_iter()
		.filter_map(|(field, changed)| changed.then_some(field))
		.collect()
	}
}

/// How an upgrade's follow-up ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FollowUpOutcome {
	Restored,
	Pending,
	/// Still missing after the check time.
	Lost(UpgradeLoss),
	/// Metadata changed: a refresh touched fields it must leave alone.
	MetadataChanged {
		fields: Vec<&'static str>,
	},
}

/// Reads back an upgrade's follow-up: what is still lost, whether the item has its primary
/// image, and whether every metadata field is the one it had before.
#[must_use]
pub fn follow_up_outcome(
	follow_up: &UpgradeFollowUp,
	loss: &UpgradeLoss,
	primary_image: bool,
	before: &ItemMetadata,
	after: &ItemMetadata,
	now: Timestamp,
) -> FollowUpOutcome {
	let fields = before.changed_fields(after);
	if !fields.is_empty() {
		return FollowUpOutcome::MetadataChanged { fields };
	}
	let mut loss = loss.clone();
	if !primary_image && !loss.artwork.iter().any(|role| role == "primary") {
		loss.artwork.push("primary".to_owned());
	}
	match (loss.is_empty(), now < follow_up.check_by) {
		(true, _) => FollowUpOutcome::Restored,
		(false, true) => FollowUpOutcome::Pending,
		(false, false) => FollowUpOutcome::Lost(loss),
	}
}

const IMAGE_EXTENSIONS: [&str; 5] = ["jpg", "jpeg", "png", "webp", "tbn"];
const SIDECAR_EXTENSIONS: [&str; 8] = ["srt", "ass", "ssa", "sub", "idx", "vtt", "sup", "smi"];
const ARTWORK_NAMES: [&str; 14] = [
	"poster",
	"folder",
	"cover",
	"fanart",
	"backdrop",
	"background",
	"banner",
	"logo",
	"clearlogo",
	"clearart",
	"landscape",
	"thumb",
	"disc",
	"discart",
];

/// Whether a file name is artwork the media server saves beside the media.
pub(crate) fn is_artwork(name: &str) -> bool {
	if !IMAGE_EXTENSIONS.contains(&extension(name).as_str()) {
		return false;
	}
	let base = stem(name).to_ascii_lowercase();
	let numbered = |prefix: &str| {
		base.strip_prefix(prefix)
			.is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit()))
	};
	ARTWORK_NAMES.contains(&base.as_str())
		|| numbered("backdrop")
		|| numbered("fanart")
		|| base.starts_with("season")
		|| ARTWORK_NAMES.iter().any(|role| {
			base.strip_suffix(role)
				.is_some_and(|rest| rest.ends_with('-'))
		})
}

/// Whether a file name is a subtitle sidecar.
pub(crate) fn is_sidecar(name: &str) -> bool {
	SIDECAR_EXTENSIONS.contains(&extension(name).as_str())
}

#[cfg(test)]
mod tests {
	use super::*;

	const T0: Timestamp = Timestamp::from_unix_seconds(1_900_000_000);

	fn episode(id: u64) -> ItemKey {
		ItemKey::Episode {
			series: 41,
			episode: id,
		}
	}

	fn ids(tvdb: u64) -> ProviderIds {
		ProviderIds {
			tvdb: Some(tvdb),
			..ProviderIds::default()
		}
	}

	fn file(id: u32) -> LibraryFile {
		LibraryFile {
			item: episode(u64::from(id)),
			path: format!("/arr/tv/Meadow Lantern/Season 01/Meadow Lantern - S01E{id:02}.mkv"),
			size: 1_000,
			ids: ids(810_001),
			episode: Some(EpisodeNumber::new(1, id)),
			imported_at: T0,
			disk: DiskStat::Present { size: 1_000 },
		}
	}

	fn listed(file: &LibraryFile, paths: &PathMap) -> MediaItem {
		let number = file.episode.unwrap_or(EpisodeNumber::new(0, 0));
		MediaItem {
			id: format!("item-{}", number.episode),
			path: paths.translate(&file.path),
			name: format!("Episode {}", number.episode),
			ids: file.ids.clone(),
			episodes: Some(EpisodeSpan {
				season: number.season,
				first: number.episode,
				last: number.episode,
			}),
			has_primary_image: true,
		}
	}

	fn paths() -> PathMap {
		PathMap::new().with("/arr/tv", "/media/tv")
	}

	fn after_grace() -> Timestamp {
		T0.saturating_add(Duration::from_hours(1))
	}

	#[test]
	fn a_file_missing_from_the_server_gets_a_targeted_refresh() {
		let files: Vec<LibraryFile> = (1..=3).map(file).collect();
		let items = files[..2]
			.iter()
			.map(|file| listed(file, &paths()))
			.collect();
		let snapshot = LibrarySnapshot::Listed {
			items,
			complete: true,
		};

		let report = check_library(
			&files,
			&snapshot,
			&paths(),
			&PresencePolicy::default(),
			after_grace(),
		);

		assert_eq!(report.outage, None);
		let [LibraryFinding::NotInMediaServer { item, plan, .. }] = report.findings.as_slice()
		else {
			panic!("one absent file: {:?}", report.findings);
		};
		assert_eq!(*item, episode(3));
		assert_eq!(
			plan.path,
			"/media/tv/Meadow Lantern/Season 01/Meadow Lantern - S01E03.mkv"
		);
		assert_eq!(report.findings[0].cause().id(), "F-L3");
		assert_eq!(report.findings[0].class(), ActionClass::A1);
	}

	#[test]
	fn the_read_back_confirms_waits_and_escalates() {
		let absent = file(3);
		let condition = PresenceCondition {
			path: paths().translate(&absent.path),
			ids: absent.ids.clone(),
			episode: absent.episode,
			deadline: after_grace(),
		};
		let other = LibrarySnapshot::Listed {
			items: vec![listed(&file(1), &paths())],
			complete: true,
		};
		let fixed = LibrarySnapshot::Listed {
			items: vec![listed(&absent, &paths())],
			complete: true,
		};

		assert_eq!(
			verify_presence(&condition, &fixed, None, T0),
			Verification::Confirmed {
				media_item: "item-3".to_owned()
			}
		);
		assert_eq!(
			verify_presence(&condition, &other, None, T0),
			Verification::Waiting
		);
		assert_eq!(
			verify_presence(&condition, &other, None, after_grace()),
			Verification::Escalate
		);
		assert_eq!(
			verify_presence(&condition, &LibrarySnapshot::Unreachable, None, T0),
			Verification::Unknown
		);
	}

	#[test]
	fn the_read_back_never_escalates_through_an_outage() {
		let absent = file(3);
		let condition = PresenceCondition {
			path: paths().translate(&absent.path),
			ids: absent.ids.clone(),
			episode: absent.episode,
			deadline: T0,
		};
		let empty = LibrarySnapshot::Listed {
			items: Vec::new(),
			complete: true,
		};
		let other = LibrarySnapshot::Listed {
			items: vec![listed(&file(1), &paths())],
			complete: true,
		};
		let outage = Outage {
			reason: OutageReason::MassAbsence {
				absent: 30,
				checked: 40,
			},
			held: 40,
		};

		assert_eq!(
			verify_presence(&condition, &empty, None, after_grace()),
			Verification::Unknown
		);
		assert_eq!(
			verify_presence(&condition, &other, Some(&outage), after_grace()),
			Verification::Unknown
		);
	}

	#[test]
	fn the_read_back_needs_a_shared_provider_id() {
		let absent = file(3);
		let condition = PresenceCondition {
			path: paths().translate(&absent.path),
			ids: absent.ids.clone(),
			episode: absent.episode,
			deadline: after_grace(),
		};
		let mut bare = listed(&absent, &paths());
		bare.ids = ProviderIds::default();
		let mut unrelated = listed(&absent, &paths());
		unrelated.ids = ProviderIds {
			tmdb: Some(31_337),
			..ProviderIds::default()
		};
		let unconstrained = PresenceCondition {
			ids: ProviderIds::default(),
			..condition.clone()
		};
		let snapshot = |item: &MediaItem| LibrarySnapshot::Listed {
			items: vec![item.clone()],
			complete: true,
		};
		let mismatch = Verification::Mismatch {
			media_item: "item-3".to_owned(),
		};

		assert_eq!(
			verify_presence(&condition, &snapshot(&bare), None, T0),
			mismatch
		);
		assert_eq!(
			verify_presence(&condition, &snapshot(&unrelated), None, T0),
			mismatch
		);
		assert!(matches!(
			verify_presence(&unconstrained, &snapshot(&bare), None, T0),
			Verification::Confirmed { .. }
		));
	}

	#[test]
	fn an_empty_listing_is_an_outage_even_with_only_fresh_imports() {
		let empty = LibrarySnapshot::Listed {
			items: Vec::new(),
			complete: true,
		};

		for files in [vec![file(1)], Vec::new()] {
			let report = check_library(&files, &empty, &paths(), &PresencePolicy::default(), T0);

			assert_eq!(
				report.outage,
				Some(Outage {
					reason: OutageReason::EmptyListing,
					held: 0
				})
			);
			assert_eq!(
				super::super::timeline::MediaVisibility::of(&report),
				super::super::timeline::MediaVisibility::Outage
			);
		}
	}

	#[test]
	fn the_read_back_confirms_only_one_right_entry() {
		let absent = file(3);
		let condition = PresenceCondition {
			path: paths().translate(&absent.path),
			ids: absent.ids.clone(),
			episode: absent.episode,
			deadline: after_grace(),
		};
		let mut wrong_episode = listed(&absent, &paths());
		wrong_episode.episodes = Some(EpisodeSpan {
			season: 1,
			first: 4,
			last: 4,
		});
		let mut wrong_show = listed(&absent, &paths());
		wrong_show.ids = ids(899_999);
		let mut twin = listed(&absent, &paths());
		twin.id = "item-3b".to_owned();
		let snapshot = |items| LibrarySnapshot::Listed {
			items,
			complete: true,
		};

		assert_eq!(
			verify_presence(&condition, &snapshot(vec![wrong_episode]), None, T0),
			Verification::Mismatch {
				media_item: "item-3".to_owned()
			}
		);
		assert_eq!(
			verify_presence(&condition, &snapshot(vec![wrong_show]), None, T0),
			Verification::Mismatch {
				media_item: "item-3".to_owned()
			}
		);
		assert_eq!(
			verify_presence(
				&condition,
				&snapshot(vec![listed(&absent, &paths()), twin]),
				None,
				T0
			),
			Verification::Duplicate {
				media_items: vec!["item-3".to_owned(), "item-3b".to_owned()]
			}
		);
	}

	#[test]
	fn a_fresh_import_has_its_grace() {
		let files = [file(1)];
		let snapshot = LibrarySnapshot::Listed {
			items: vec![listed(&file(2), &paths())],
			complete: true,
		};

		let report = check_library(
			&files,
			&snapshot,
			&paths(),
			&PresencePolicy::default(),
			T0.saturating_add(Duration::from_mins(29)),
		);

		assert_eq!(report.findings, []);
	}

	#[test]
	fn an_outage_is_one_state_not_a_flood() {
		let files: Vec<LibraryFile> = (1..=40).map(file).collect();
		let policy = PresencePolicy::default();
		let partial = LibrarySnapshot::Listed {
			items: vec![listed(&files[0], &paths())],
			complete: false,
		};
		let empty = LibrarySnapshot::Listed {
			items: Vec::new(),
			complete: true,
		};
		let few = LibrarySnapshot::Listed {
			items: files[..5]
				.iter()
				.map(|file| listed(file, &paths()))
				.collect(),
			complete: true,
		};

		for (snapshot, reason) in [
			(&LibrarySnapshot::Unreachable, OutageReason::Unreachable),
			(&partial, OutageReason::IncompleteListing),
			(&empty, OutageReason::EmptyListing),
			(
				&few,
				OutageReason::MassAbsence {
					absent: 35,
					checked: 40,
				},
			),
		] {
			let report = check_library(&files, snapshot, &paths(), &policy, after_grace());

			assert_eq!(report.outage, Some(Outage { reason, held: 40 }));
			assert_eq!(report.findings, []);
			assert_eq!(
				report.outage.map(|outage| outage.cause().id()),
				Some("F-R5")
			);
		}
	}

	#[test]
	fn the_disk_is_still_read_during_an_outage() {
		let mut gone = file(1);
		gone.disk = DiskStat::Missing;
		let mut short = file(2);
		short.disk = DiskStat::Present { size: 400 };
		let mut empty = file(3);
		empty.disk = DiskStat::Present { size: 0 };

		let report = check_library(
			&[gone, short, empty],
			&LibrarySnapshot::Unreachable,
			&paths(),
			&PresencePolicy::default(),
			after_grace(),
		);

		let conditions: Vec<DiskCondition> = report
			.findings
			.iter()
			.filter_map(|finding| match finding {
				LibraryFinding::FileMissingOnDisk { condition, .. } => Some(*condition),
				_ => None,
			})
			.collect();
		assert_eq!(
			conditions,
			[
				DiskCondition::Missing,
				DiskCondition::Truncated {
					size: 400,
					recorded: 1_000
				},
				DiskCondition::Empty
			]
		);
		assert_eq!(report.findings[0].cause().id(), "F-L2");
		assert_eq!(report.findings[1].class(), ActionClass::A3);
		assert_eq!(report.outage.map(|outage| outage.held), Some(0));
	}

	#[test]
	fn identity_mismatches_need_a_decision() {
		let files = [file(1), file(2), file(3)];
		let mut wrong_show = listed(&files[0], &paths());
		wrong_show.ids = ids(899_999);
		let mut wrong_episode = listed(&files[1], &paths());
		wrong_episode.episodes = Some(EpisodeSpan {
			season: 1,
			first: 5,
			last: 5,
		});
		let twin = listed(&files[2], &paths());
		let mut twin_copy = twin.clone();
		twin_copy.id = "item-3b".to_owned();
		let snapshot = LibrarySnapshot::Listed {
			items: vec![wrong_show, wrong_episode, twin, twin_copy],
			complete: true,
		};

		let report = check_library(
			&files,
			&snapshot,
			&paths(),
			&PresencePolicy::default(),
			after_grace(),
		);

		assert!(matches!(
			&report.findings[0],
			LibraryFinding::Misidentified { providers, .. } if providers == &[Provider::Tvdb]
		));
		assert!(matches!(
			&report.findings[1],
			LibraryFinding::WrongEpisode { expected, .. } if *expected == EpisodeNumber::new(1, 2)
		));
		assert!(matches!(
			&report.findings[2],
			LibraryFinding::DuplicateEntries { media_items, .. } if media_items.len() == 2
		));
		assert!(report.findings.iter().all(|finding| {
			finding.cause().id() == "F-L4" && finding.class() == ActionClass::A3
		}));
	}

	#[test]
	fn a_multi_episode_item_covers_its_run() {
		let files = [file(4)];
		let mut item = listed(&files[0], &paths());
		item.episodes = Some(EpisodeSpan {
			season: 1,
			first: 3,
			last: 4,
		});
		let snapshot = LibrarySnapshot::Listed {
			items: vec![item],
			complete: true,
		};

		let report = check_library(
			&files,
			&snapshot,
			&paths(),
			&PresencePolicy::default(),
			after_grace(),
		);

		assert_eq!(report.findings, []);
	}

	fn upgrade(media_item: Option<&str>) -> CompletedImport {
		CompletedImport {
			item: ItemKey::Movie { movie: 77 },
			path: "/arr/films/Copper Orchard (2031)/Copper Orchard (2031) 2160p.mkv".to_owned(),
			replaced: Some(ReplacedFile {
				path: "/arr/films/Copper Orchard (2031)/Copper Orchard (2031) 1080p.mkv".to_owned(),
			}),
			media_item: media_item.map(str::to_owned),
			at: T0,
		}
	}

	#[test]
	fn an_upgrade_touches_only_its_own_item() {
		let paths = PathMap::new().with("/arr/films", "/media/films");

		let follow_up = upgrade_follow_up(
			&upgrade(Some("m-77")),
			&paths,
			&PresencePolicy::default(),
			EmbeddedTitles::Disabled,
		);

		let Some(follow_up) = follow_up else {
			panic!("an upgrade gets a follow-up");
		};
		assert_eq!(
			follow_up.steps,
			[
				FollowUpStep::PathUpdate {
					path: "/media/films/Copper Orchard (2031)/Copper Orchard (2031) 2160p.mkv"
						.to_owned()
				},
				FollowUpStep::ImageRefresh {
					target: RefreshTarget::Item("m-77".to_owned()),
					options: RefreshOptions::IMAGES_ONLY,
					precondition: RefreshPrecondition::EmbeddedTitlesDisabled,
				},
				FollowUpStep::SubtitleHook {
					path: "/arr/films/Copper Orchard (2031)/Copper Orchard (2031) 2160p.mkv"
						.to_owned()
				},
			]
		);
		let FollowUpStep::ImageRefresh { options, .. } = &follow_up.steps[1] else {
			panic!("the second step refreshes images");
		};
		assert!(!options.replace_all_metadata);
		assert!(!options.replace_all_images);
		assert_eq!(options.metadata_mode, RefreshMode::None);
		assert_eq!(
			follow_up.check_by,
			T0.saturating_add(Duration::from_mins(30))
		);
		assert_eq!(follow_up.cause().id(), "F-L6");
		assert_eq!(follow_up.class(), ActionClass::A1);
		assert_eq!(follow_up.refresh_held, None);
	}

	#[test]
	fn no_image_refresh_unless_embedded_titles_are_off() {
		for state in [EmbeddedTitles::Enabled, EmbeddedTitles::Unknown] {
			let follow_up = upgrade_follow_up(
				&upgrade(Some("m-77")),
				&PathMap::new(),
				&PresencePolicy::default(),
				state,
			);

			let Some(follow_up) = follow_up else {
				panic!("an upgrade gets a follow-up");
			};
			assert_eq!(follow_up.refresh_held, Some(state));
			assert!(
				!follow_up
					.steps
					.iter()
					.any(|step| matches!(step, FollowUpStep::ImageRefresh { .. }))
			);
			assert_eq!(follow_up.steps.len(), 2);
		}
	}

	#[test]
	fn a_first_import_needs_no_follow_up_and_an_unknown_item_is_found_by_path() {
		let mut first = upgrade(None);
		first.replaced = None;

		assert_eq!(
			upgrade_follow_up(
				&first,
				&PathMap::new(),
				&PresencePolicy::default(),
				EmbeddedTitles::Disabled
			),
			None
		);
		let follow_up = upgrade_follow_up(
			&upgrade(None),
			&PathMap::new(),
			&PresencePolicy::default(),
			EmbeddedTitles::Disabled,
		);
		assert!(follow_up.is_some_and(|follow_up| matches!(
			&follow_up.steps[1],
			FollowUpStep::ImageRefresh {
				target: RefreshTarget::Path(_),
				..
			}
		)));
	}

	fn listing(files: &[&str]) -> FolderListing {
		FolderListing {
			folder: "/arr/films/Copper Orchard (2031)".to_owned(),
			files: files.iter().map(|name| (*name).to_owned()).collect(),
		}
	}

	#[test]
	fn folders_with_local_artwork_are_exposed() {
		let bare = listing(&["Copper Orchard (2031) 1080p.mkv"]);
		let dressed = listing(&[
			"Copper Orchard (2031) 1080p.mkv",
			"poster.jpg",
			"backdrop2.png",
			"Copper Orchard (2031) 1080p-thumb.jpg",
			"notes.txt",
			"still.jpg",
		]);

		let exposed = exposed_folders(&[bare, dressed]);

		assert_eq!(exposed.len(), 1);
		assert_eq!(
			exposed[0].artwork,
			[
				"poster.jpg",
				"backdrop2.png",
				"Copper Orchard (2031) 1080p-thumb.jpg"
			]
		);
	}

	#[test]
	fn an_upgrade_loss_is_read_by_role() {
		let before = listing(&[
			"Copper Orchard (2031) 1080p.mkv",
			"Copper Orchard (2031) 1080p.en.srt",
			"Copper Orchard (2031) 1080p.de.forced.srt",
			"Copper Orchard (2031) 1080p-thumb.jpg",
			"poster.jpg",
			"fanart.jpg",
		]);
		let after = listing(&[
			"Copper Orchard (2031) 2160p.mkv",
			"Copper Orchard (2031) 2160p.en.srt",
			"fanart.jpg",
		]);

		let loss = upgrade_loss(
			&before,
			&after,
			"Copper Orchard (2031) 1080p.mkv",
			"Copper Orchard (2031) 2160p.mkv",
		);

		assert_eq!(loss.artwork, ["-thumb.jpg", "poster.jpg"]);
		assert_eq!(loss.sidecars, [".de.forced.srt"]);
	}

	#[test]
	fn the_follow_up_outcome_reads_losses_images_and_titles() {
		let Some(follow_up) = upgrade_follow_up(
			&upgrade(Some("m-77")),
			&PathMap::new(),
			&PresencePolicy::default(),
			EmbeddedTitles::Disabled,
		) else {
			panic!("an upgrade gets a follow-up");
		};
		let none = UpgradeLoss::default();
		let some = UpgradeLoss {
			artwork: vec!["poster.jpg".to_owned()],
			sidecars: Vec::new(),
		};
		let late = T0.saturating_add(Duration::from_mins(31));
		let meta = ItemMetadata {
			name: "Copper Orchard".to_owned(),
			overview: Some("A synthetic overview.".to_owned()),
			production_year: Some(2031),
			..ItemMetadata::default()
		};
		let renamed = ItemMetadata {
			name: "copper.orchard.2160p".to_owned(),
			..meta.clone()
		};
		let rewritten = ItemMetadata {
			overview: None,
			tags: vec!["fetched".to_owned()],
			..meta.clone()
		};

		assert_eq!(
			follow_up_outcome(&follow_up, &none, true, &meta, &meta, late),
			FollowUpOutcome::Restored
		);
		assert_eq!(
			follow_up_outcome(&follow_up, &some, true, &meta, &meta, T0),
			FollowUpOutcome::Pending
		);
		assert_eq!(
			follow_up_outcome(&follow_up, &none, false, &meta, &meta, late),
			FollowUpOutcome::Lost(UpgradeLoss {
				artwork: vec!["primary".to_owned()],
				sidecars: Vec::new()
			})
		);
		assert_eq!(
			follow_up_outcome(&follow_up, &none, true, &meta, &renamed, late),
			FollowUpOutcome::MetadataChanged {
				fields: vec!["name"]
			}
		);
		assert_eq!(
			follow_up_outcome(&follow_up, &none, true, &meta, &rewritten, late),
			FollowUpOutcome::MetadataChanged {
				fields: vec!["overview", "tags"]
			}
		);
	}
}
