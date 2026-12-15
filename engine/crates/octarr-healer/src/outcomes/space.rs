//! Space the download client holds for nothing: orphans, superseded transfers and copies.
//!
//! A transfer's file that the library uses is a hardlink, so its link count is above one. A
//! finished transfer whose every video file has a link count of one gives the library nothing,
//! and once it is old enough and no exemption holds it, its space can be reclaimed on approval.
//!
//! A transfer is only called superseded when the library itself holds every episode it carries,
//! from files that can be traced to where they came from. A file name alone never makes a
//! transfer the last copy of an episode can be deleted from.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use super::model::{EpisodeNumber, TransferHash, file_name, is_video, normalize_path};
use crate::cause::Cause;
use crate::diagnose::ActionClass;
use crate::state::Timestamp;

/// The identity of a file on disk. Two paths with the same identity are hardlinks of one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FileId {
	pub device: u64,
	pub inode: u64,
}

/// A file of a transfer, as the download client and a stat of it report it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferFile {
	pub path: String,
	pub size: u64,
	/// The file's link count. Zero when it could not be read.
	pub link_count: u32,
	/// The file's identity, when the stat gave one.
	pub file_id: Option<FileId>,
	/// The episodes the file holds, from its name. Empty when they are not known.
	pub episodes: Vec<EpisodeNumber>,
}

/// A transfer in the download client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferRecord {
	pub hash: TransferHash,
	pub name: String,
	pub category: String,
	/// `None` while it is still downloading.
	pub completed_at: Option<Timestamp>,
	pub seeding_for: Duration,
	/// The upload ratio in thousandths.
	pub ratio_permille: u32,
	/// An arr's queue still lists it.
	pub queue_referenced: bool,
	/// The series the transfer is for, when known.
	pub series: Option<u64>,
	pub files: Vec<TransferFile>,
}

impl TransferRecord {
	fn videos(&self) -> impl Iterator<Item = &TransferFile> {
		let any_video = self
			.files
			.iter()
			.any(|file| is_video(file_name(&file.path)));
		self.files
			.iter()
			.filter(move |file| !any_video || is_video(file_name(&file.path)))
	}

	fn episodes(&self) -> BTreeSet<EpisodeNumber> {
		self.videos()
			.flat_map(|file| file.episodes.iter().copied())
			.collect()
	}

	fn holds(&self, id: FileId) -> bool {
		self.files.iter().any(|file| file.file_id == Some(id))
	}
}

/// A file in the library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryEntry {
	pub path: String,
	pub size: u64,
	pub link_count: u32,
	pub file_id: Option<FileId>,
	/// The transfer the arr imported it from, from its import history.
	pub source: Option<TransferHash>,
	pub series: Option<u64>,
	pub episodes: Vec<EpisodeNumber>,
}

impl LibraryEntry {
	/// Whether the entry can be traced to the transfer: by import history, or by being the
	/// same file on disk as one of the transfer's.
	fn comes_from(&self, transfer: &TransferRecord) -> bool {
		self.source.as_ref() == Some(&transfer.hash)
			|| self.file_id.is_some_and(|id| transfer.holds(id))
	}
}

/// The library as the space checks need it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LibraryIndex {
	entries: Vec<LibraryEntry>,
	paths: BTreeSet<String>,
	file_ids: BTreeSet<FileId>,
	covered: BTreeMap<(u64, EpisodeNumber), Vec<usize>>,
}

impl LibraryIndex {
	#[must_use]
	pub fn new(entries: &[LibraryEntry]) -> Self {
		let mut index = Self {
			entries: entries.to_vec(),
			..Self::default()
		};
		for (position, entry) in entries.iter().enumerate() {
			index.paths.insert(normalize_path(&entry.path));
			index.file_ids.extend(entry.file_id);
			if let Some(series) = entry.series {
				for episode in &entry.episodes {
					index
						.covered
						.entry((series, *episode))
						.or_default()
						.push(position);
				}
			}
		}
		index
	}

	fn covering(&self, series: u64, episode: EpisodeNumber) -> impl Iterator<Item = &LibraryEntry> {
		self.covered
			.get(&(series, episode))
			.into_iter()
			.flatten()
			.filter_map(|position| self.entries.get(*position))
	}

	/// Whether anything in the library comes from the transfer.
	fn references(&self, transfer: &TransferRecord) -> bool {
		transfer.files.iter().any(|file| {
			self.paths.contains(&normalize_path(&file.path))
				|| file.file_id.is_some_and(|id| self.file_ids.contains(&id))
		}) || self
			.entries
			.iter()
			.any(|entry| entry.source.as_ref() == Some(&transfer.hash))
	}
}

/// What makes a transfer worth keeping however idle it looks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpacePolicy {
	/// A transfer finished more recently than this is left alone.
	pub min_age: Duration,
	/// Categories the owner keeps seeding on purpose.
	pub exempt_categories: BTreeSet<String>,
	pub min_seed_time: Duration,
	pub min_ratio_permille: u32,
}

impl Default for SpacePolicy {
	fn default() -> Self {
		Self {
			min_age: Duration::from_hours(7 * 24),
			exempt_categories: BTreeSet::new(),
			min_seed_time: Duration::ZERO,
			min_ratio_permille: 0,
		}
	}
}

/// Whether the storage sentinel was found: without it the mounts may be missing, and a link
/// count read through them means nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageSentinel {
	Present,
	Missing,
}

/// What took over a superseded transfer's episodes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Superseder {
	/// A larger transfer the library's files for every one of its episodes came from.
	Pack { name: String, hash: TransferHash },
	/// Other files in the library, such as upgrades.
	LibraryFiles,
}

/// Why a transfer's space can be reclaimed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReclaimReason {
	/// No arr tracks it, nothing in the library comes from it, and no queue lists it.
	Orphan,
	/// Every episode it holds is in the library, from other files.
	Superseded(Superseder),
}

/// A transfer that can be removed with its data, on approval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReclaimCandidate {
	pub hash: TransferHash,
	pub name: String,
	/// The bytes freed: the files with a single link.
	pub bytes: u64,
	pub reason: ReclaimReason,
}

impl ReclaimCandidate {
	#[must_use]
	pub const fn cause(&self) -> Cause {
		Cause::OrphanTransfer
	}

	#[must_use]
	pub const fn class(&self) -> ActionClass {
		ActionClass::A3
	}

	/// The reason as the report shows it.
	#[must_use]
	pub fn explain(&self) -> String {
		match &self.reason {
			ReclaimReason::Orphan => "Nothing in the library comes from it.".to_owned(),
			ReclaimReason::Superseded(Superseder::Pack { name, .. }) => {
				format!("Replaced by pack {name}.")
			}
			ReclaimReason::Superseded(Superseder::LibraryFiles) => {
				"Every episode in it has since been replaced in the library.".to_owned()
			}
		}
	}
}

/// Why a transfer is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hold {
	/// A video file's episodes are not known, so what it holds cannot be checked.
	UnknownEpisodes,
	/// The library lacks some of its episodes: it may be the last copy of them.
	LastCopy {
		episodes: Vec<EpisodeNumber>,
	},
	TooRecent {
		until: Timestamp,
	},
	ExemptCategory,
	SeedGoal,
}

/// A transfer's file and the library file imported from it as a copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyPair {
	pub download: String,
	pub library: String,
	pub bytes: u64,
}

/// A transfer the library imported files from as copies rather than hardlinks, so their data
/// is on disk twice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopiedImport {
	pub hash: TransferHash,
	pub name: String,
	pub pairs: Vec<CopyPair>,
}

impl CopiedImport {
	/// The bytes held twice: the confirmed pairs only.
	#[must_use]
	pub fn bytes(&self) -> u64 {
		self.pairs
			.iter()
			.map(|pair| pair.bytes)
			.fold(0, u64::saturating_add)
	}

	#[must_use]
	pub const fn cause(&self) -> Cause {
		Cause::ImportCopied
	}

	#[must_use]
	pub const fn class(&self) -> ActionClass {
		ActionClass::A0
	}
}

/// The reclaimable-space report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReclaimReport {
	pub storage: StorageSentinel,
	pub candidates: Vec<ReclaimCandidate>,
	pub held: Vec<(TransferHash, Hold)>,
	pub copies: Vec<CopiedImport>,
}

impl ReclaimReport {
	/// The bytes the candidates would free.
	#[must_use]
	pub fn reclaimable_bytes(&self) -> u64 {
		self.candidates
			.iter()
			.map(|candidate| candidate.bytes)
			.fold(0, u64::saturating_add)
	}

	/// The candidates another download replaced.
	pub fn superseded(&self) -> impl Iterator<Item = &ReclaimCandidate> {
		self.candidates
			.iter()
			.filter(|candidate| matches!(candidate.reason, ReclaimReason::Superseded(_)))
	}
}

/// Works out which finished transfers give the library nothing, and why.
///
/// Without the storage sentinel nothing is a candidate: link counts read through a missing mount
/// would make every transfer look unused.
#[must_use]
pub fn reclaimable_space(
	transfers: &[TransferRecord],
	library: &LibraryIndex,
	policy: &SpacePolicy,
	storage: StorageSentinel,
	now: Timestamp,
) -> ReclaimReport {
	let mut report = ReclaimReport {
		storage,
		candidates: Vec::new(),
		held: Vec::new(),
		copies: Vec::new(),
	};
	if storage == StorageSentinel::Missing {
		return report;
	}

	for transfer in transfers {
		let Some(completed_at) = transfer.completed_at else {
			continue;
		};
		let pairs = copy_pairs(transfer, library);
		if !pairs.is_empty() {
			report.copies.push(CopiedImport {
				hash: transfer.hash.clone(),
				name: transfer.name.clone(),
				pairs,
			});
		}
		if transfer.queue_referenced
			|| transfer.videos().any(|file| file.link_count != 1)
			|| library.references(transfer)
		{
			continue;
		}

		let reason = match reason(transfer, transfers, library) {
			Ok(reason) => reason,
			Err(hold) => {
				report.held.push((transfer.hash.clone(), hold));
				continue;
			}
		};
		let ripe = completed_at.saturating_add(policy.min_age);
		let hold = if now < ripe {
			Some(Hold::TooRecent { until: ripe })
		} else if policy.exempt_categories.contains(&transfer.category) {
			Some(Hold::ExemptCategory)
		} else if transfer.seeding_for < policy.min_seed_time
			|| transfer.ratio_permille < policy.min_ratio_permille
		{
			Some(Hold::SeedGoal)
		} else {
			None
		};
		match hold {
			Some(hold) => report.held.push((transfer.hash.clone(), hold)),
			None => report.candidates.push(ReclaimCandidate {
				hash: transfer.hash.clone(),
				name: transfer.name.clone(),
				bytes: freed_bytes(transfer),
				reason,
			}),
		}
	}
	report
}

/// The transfer's single-link files that the library holds a copy of. A pair needs the import
/// history to name this transfer, a single link on both sides, positive proof of two different
/// files (two different paths, and two known, different file identities), the same size, and
/// the same episodes or the same name.
fn copy_pairs(transfer: &TransferRecord, library: &LibraryIndex) -> Vec<CopyPair> {
	let mut used = BTreeSet::new();
	let mut pairs = Vec::new();
	for file in transfer.videos().filter(|file| file.link_count == 1) {
		let found = library
			.entries
			.iter()
			.enumerate()
			.find(|(position, entry)| {
				!used.contains(position)
					&& entry.source.as_ref() == Some(&transfer.hash)
					&& entry.link_count == 1
					&& entry.size == file.size
					&& normalize_path(&entry.path) != normalize_path(&file.path)
					&& matches!((entry.file_id, file.file_id), (Some(a), Some(b)) if a != b)
					&& if file.episodes.is_empty() {
						file_name(&entry.path) == file_name(&file.path)
					} else {
						entry.episodes == file.episodes
					}
			});
		if let Some((position, entry)) = found {
			used.insert(position);
			pairs.push(CopyPair {
				download: file.path.clone(),
				library: entry.path.clone(),
				bytes: file.size,
			});
		}
	}
	pairs
}

fn freed_bytes(transfer: &TransferRecord) -> u64 {
	transfer
		.files
		.iter()
		.filter(|file| file.link_count == 1)
		.map(|file| file.size)
		.fold(0, u64::saturating_add)
}

/// Why an unused transfer can go, or why it is kept.
///
/// Every video file's episodes have to be known first, whatever the transfer is for: a video
/// nobody can place may be the only copy of something. Then a transfer for no known series is an
/// orphan, and one for a series needs every one of its episodes held by the library from other
/// files.
fn reason(
	transfer: &TransferRecord,
	transfers: &[TransferRecord],
	library: &LibraryIndex,
) -> Result<ReclaimReason, Hold> {
	if transfer
		.files
		.iter()
		.any(|file| is_video(file_name(&file.path)) && file.episodes.is_empty())
	{
		return Err(Hold::UnknownEpisodes);
	}
	let Some(series) = transfer.series else {
		return Ok(ReclaimReason::Orphan);
	};
	// With no video at all, every file stands in for one, and a transfer that names no
	// episode has nothing the library can be shown to cover.
	let episodes = transfer.episodes();
	if episodes.is_empty() || transfer.videos().any(|file| file.episodes.is_empty()) {
		return Err(Hold::UnknownEpisodes);
	}
	let uncovered: Vec<EpisodeNumber> = episodes
		.iter()
		.filter(|episode| library.covering(series, **episode).next().is_none())
		.copied()
		.collect();
	if !uncovered.is_empty() {
		return Err(Hold::LastCopy {
			episodes: uncovered,
		});
	}

	let pack = transfers
		.iter()
		.filter(|other| other.hash != transfer.hash && other.completed_at.is_some())
		.filter(|other| other.episodes().len() > episodes.len())
		.filter(|other| {
			episodes.iter().all(|episode| {
				library
					.covering(series, *episode)
					.any(|entry| entry.comes_from(other))
			})
		})
		.max_by(|a, b| {
			a.episodes()
				.len()
				.cmp(&b.episodes().len())
				.then_with(|| b.name.cmp(&a.name))
				.then_with(|| b.hash.cmp(&a.hash))
		});
	Ok(ReclaimReason::Superseded(pack.map_or(
		Superseder::LibraryFiles,
		|pack| Superseder::Pack {
			name: pack.name.clone(),
			hash: pack.hash.clone(),
		},
	)))
}

#[cfg(test)]
mod tests {
	use super::*;

	const DAY: u64 = 24 * 3600;
	const T0: Timestamp = Timestamp::from_unix_seconds(1_900_000_000);

	fn hash(digit: char) -> TransferHash {
		TransferHash::parse(&digit.to_string().repeat(40)).unwrap_or_else(|| unreachable!())
	}

	fn inode(digit: char, episode: u32) -> FileId {
		FileId {
			device: 1,
			inode: u64::from(digit) * 1_000 + u64::from(episode),
		}
	}

	fn transfer(digit: char, name: &str, episodes: &[u32], links: u32) -> TransferRecord {
		TransferRecord {
			hash: hash(digit),
			name: name.to_owned(),
			category: "tv".to_owned(),
			completed_at: Some(T0),
			seeding_for: Duration::from_secs(10 * DAY),
			ratio_permille: 1_500,
			queue_referenced: false,
			series: Some(7),
			files: episodes
				.iter()
				.map(|episode| TransferFile {
					path: format!("/downloads/{name}/Quiet.Valley.S02E{episode:02}.mkv"),
					size: 1_000 + u64::from(*episode),
					link_count: links,
					file_id: Some(inode(digit, *episode)),
					episodes: vec![EpisodeNumber::new(2, *episode)],
				})
				.chain([TransferFile {
					path: format!("/downloads/{name}/info.nfo"),
					size: 5,
					link_count: 1,
					file_id: None,
					episodes: Vec::new(),
				}])
				.collect(),
		}
	}

	/// A library file for an episode, hardlinked from the given transfer's file.
	fn linked(digit: char, episode: u32) -> LibraryEntry {
		LibraryEntry {
			path: format!("/library/Quiet Valley/Season 02/Quiet Valley - S02E{episode:02}.mkv"),
			size: 1_000 + u64::from(episode),
			link_count: 2,
			file_id: Some(inode(digit, episode)),
			source: Some(hash(digit)),
			series: Some(7),
			episodes: vec![EpisodeNumber::new(2, episode)],
		}
	}

	fn later() -> Timestamp {
		T0.saturating_add(Duration::from_secs(8 * DAY))
	}

	fn run(transfers: &[TransferRecord], library: &[LibraryEntry]) -> ReclaimReport {
		reclaimable_space(
			transfers,
			&LibraryIndex::new(library),
			&SpacePolicy::default(),
			StorageSentinel::Present,
			later(),
		)
	}

	#[test]
	fn a_single_episode_replaced_by_an_imported_pack_names_the_pack() {
		let single = transfer('a', "Quiet.Valley.S02E03.1080p", &[3], 1);
		let pack = transfer('b', "Quiet.Valley.S02.1080p", &[1, 2, 3, 4], 2);
		let library: Vec<LibraryEntry> = (1..=4).map(|episode| linked('b', episode)).collect();

		let report = run(&[single, pack], &library);

		let [candidate] = report.candidates.as_slice() else {
			panic!("one candidate: {report:?}");
		};
		assert_eq!(
			candidate.reason,
			ReclaimReason::Superseded(Superseder::Pack {
				name: "Quiet.Valley.S02.1080p".to_owned(),
				hash: hash('b'),
			})
		);
		assert_eq!(candidate.bytes, 1_008);
		assert_eq!(
			candidate.explain(),
			"Replaced by pack Quiet.Valley.S02.1080p."
		);
		assert_eq!(candidate.cause().id(), "F-Q8");
		assert_eq!(candidate.class(), ActionClass::A3);
		assert_eq!(report.superseded().count(), 1);
		assert_eq!(report.reclaimable_bytes(), 1_008);
	}

	#[test]
	fn a_pack_never_imported_does_not_make_the_last_copy_deletable() {
		let single = transfer('a', "Quiet.Valley.S02E03.1080p", &[3], 1);
		let pack = transfer('b', "Quiet.Valley.S02.1080p", &[1, 2, 3, 4], 1);

		let report = run(&[single, pack], &[]);

		assert_eq!(report.candidates, []);
		assert_eq!(
			report.held[0],
			(
				hash('a'),
				Hold::LastCopy {
					episodes: vec![EpisodeNumber::new(2, 3)]
				}
			)
		);
	}

	#[test]
	fn a_pack_is_named_only_with_provenance() {
		let single = transfer('a', "Quiet.Valley.S02E03.720p", &[3], 1);
		let pack = transfer('b', "Quiet.Valley.S02.1080p", &[1, 2, 3, 4], 1);
		let mut by_inode = linked('b', 3);
		by_inode.source = None;
		let mut elsewhere = linked('f', 3);
		elsewhere.source = Some(hash('f'));

		let traced = run(&[single.clone(), pack.clone()], &[by_inode]);
		let untraced = run(&[single, pack], &[elsewhere]);

		assert!(matches!(
			traced.candidates[0].reason,
			ReclaimReason::Superseded(Superseder::Pack { .. })
		));
		assert_eq!(
			untraced.candidates[0].reason,
			ReclaimReason::Superseded(Superseder::LibraryFiles)
		);
	}

	#[test]
	fn a_file_with_unknown_episodes_is_held() {
		let mut unknown = transfer('a', "Quiet.Valley.Extras", &[3], 1);
		unknown.files[0].episodes.clear();

		let report = run(&[unknown], &[linked('f', 3)]);

		assert_eq!(report.candidates, []);
		assert_eq!(report.held, [(hash('a'), Hold::UnknownEpisodes)]);
	}

	#[test]
	fn an_untagged_video_for_no_series_is_held_not_orphaned() {
		let mut untagged = transfer('c', "Unlabelled.Upload", &[1], 1);
		untagged.series = None;
		untagged.files[0].episodes.clear();

		let report = run(&[untagged], &[]);

		assert_eq!(report.candidates, []);
		assert_eq!(report.held, [(hash('c'), Hold::UnknownEpisodes)]);
	}

	#[test]
	fn a_transfer_for_a_series_with_no_known_episode_is_held() {
		let mut no_video = transfer('d', "Quiet.Valley.Notes", &[], 1);
		no_video.files[0].path = "/downloads/Quiet.Valley.Notes/notes.bin".to_owned();
		let mut tagged_none = transfer('e', "Quiet.Valley.Bonus", &[], 1);
		tagged_none.files[0].episodes = vec![EpisodeNumber::new(2, 1)];
		tagged_none.files[0].path = "/downloads/Quiet.Valley.Bonus/bonus.bin".to_owned();
		tagged_none.files.push(TransferFile {
			path: "/downloads/Quiet.Valley.Bonus/readme.txt".to_owned(),
			size: 3,
			link_count: 1,
			file_id: None,
			episodes: Vec::new(),
		});

		let report = run(&[no_video, tagged_none], &[linked('f', 1)]);

		assert_eq!(report.candidates, []);
		assert_eq!(
			report.held,
			[
				(hash('d'), Hold::UnknownEpisodes),
				(hash('e'), Hold::UnknownEpisodes)
			]
		);
	}

	#[test]
	fn a_transfer_for_no_series_is_an_orphan() {
		let mut stray = transfer('c', "Unrelated.Bundle", &[], 1);
		stray.series = None;

		let report = run(&[stray], &[]);

		assert_eq!(report.candidates[0].reason, ReclaimReason::Orphan);
	}

	#[test]
	fn what_feeds_the_library_or_a_queue_stays() {
		let linked_transfer = transfer('a', "Linked", &[1], 2);
		let mut queued = transfer('b', "Queued", &[2], 1);
		queued.queue_referenced = true;
		let mut downloading = transfer('c', "Downloading", &[3], 1);
		downloading.completed_at = None;
		let unread = transfer('d', "Unread", &[4], 0);

		let report = run(&[linked_transfer, queued, downloading, unread], &[]);

		assert_eq!(report.candidates, []);
		assert_eq!(report.held, []);
	}

	#[test]
	fn age_category_and_seed_goals_hold_a_transfer() {
		let mut fresh = transfer('a', "Fresh", &[1], 1);
		fresh.series = None;
		let mut kept = transfer('b', "Kept", &[2], 1);
		kept.series = None;
		kept.category = "keep".to_owned();
		let mut thin = transfer('c', "Thin", &[3], 1);
		thin.series = None;
		thin.ratio_permille = 200;
		let policy = SpacePolicy {
			exempt_categories: BTreeSet::from(["keep".to_owned()]),
			min_ratio_permille: 1_000,
			..SpacePolicy::default()
		};

		let soon = reclaimable_space(
			std::slice::from_ref(&fresh),
			&LibraryIndex::default(),
			&policy,
			StorageSentinel::Present,
			T0,
		);
		let report = reclaimable_space(
			&[kept, thin],
			&LibraryIndex::default(),
			&policy,
			StorageSentinel::Present,
			later(),
		);

		assert_eq!(
			soon.held,
			[(
				hash('a'),
				Hold::TooRecent {
					until: T0.saturating_add(Duration::from_secs(7 * DAY))
				}
			)]
		);
		assert_eq!(
			report.held,
			[
				(hash('b'), Hold::ExemptCategory),
				(hash('c'), Hold::SeedGoal)
			]
		);
		assert_eq!(report.candidates, []);
	}

	#[test]
	fn a_copy_is_found_per_file_and_only_confirmed_pairs_count() {
		let mut pack = transfer('a', "Quiet.Valley.S02.1080p", &[5, 6], 1);
		pack.files[0].link_count = 2;
		let hardlinked = linked('a', 5);
		let copied = LibraryEntry {
			link_count: 1,
			file_id: Some(inode('z', 6)),
			..linked('a', 6)
		};

		let report = run(&[pack], &[hardlinked, copied]);

		assert_eq!(report.candidates, []);
		let [copy] = report.copies.as_slice() else {
			panic!("one copy: {report:?}");
		};
		assert_eq!(
			copy.pairs,
			[CopyPair {
				download: "/downloads/Quiet.Valley.S02.1080p/Quiet.Valley.S02E06.mkv".to_owned(),
				library: "/library/Quiet Valley/Season 02/Quiet Valley - S02E06.mkv".to_owned(),
				bytes: 1_006,
			}]
		);
		assert_eq!(copy.bytes(), 1_006);
		assert_eq!(copy.cause().id(), "F-I13");
		assert_eq!(copy.class(), ActionClass::A0);
	}

	#[test]
	fn a_size_mismatch_or_the_same_inode_is_no_copy() {
		let single = transfer('a', "Quiet.Valley.S02E05", &[5], 1);
		let resized = LibraryEntry {
			link_count: 1,
			size: 7,
			file_id: Some(inode('z', 5)),
			..linked('a', 5)
		};
		let same_file = LibraryEntry {
			link_count: 1,
			..linked('a', 5)
		};

		let unidentified = LibraryEntry {
			link_count: 1,
			file_id: None,
			..linked('a', 5)
		};
		let mut same_path = LibraryEntry {
			link_count: 1,
			file_id: Some(inode('z', 5)),
			..linked('a', 5)
		};
		same_path.path = single.files[0].path.clone();

		assert_eq!(run(std::slice::from_ref(&single), &[resized]).copies, []);
		assert_eq!(run(std::slice::from_ref(&single), &[same_file]).copies, []);
		assert_eq!(
			run(std::slice::from_ref(&single), &[unidentified]).copies,
			[]
		);
		assert_eq!(run(&[single], &[same_path]).copies, []);
	}

	#[test]
	fn without_the_sentinel_nothing_is_reclaimable() {
		let mut orphan = transfer('a', "Orphan", &[1], 1);
		orphan.series = None;

		let report = reclaimable_space(
			&[orphan],
			&LibraryIndex::default(),
			&SpacePolicy::default(),
			StorageSentinel::Missing,
			later(),
		);

		assert_eq!(report.candidates, []);
		assert_eq!(report.reclaimable_bytes(), 0);
	}
}
