//! A series folded into another by the metadata provider: the gap that is not a gap, and the
//! way out of it.
//!
//! When the metadata provider folds one series into another, the arr keeps the old series with
//! its files while the series that remains lists those episodes as missing. Searching for them
//! would fetch what is already on disk. This module finds the old series' files that fill the
//! survivor's gaps, takes those gaps out of the search, and prepares a migration that moves the
//! files over without deleting any.
//!
//! The owner approves the explanation and the plan together. Before anything runs, every step is
//! checked against that approval and against the series and the disk as they are at that
//! moment, and the old series is only removed once each of its live files is provably in place.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use super::model::{EpisodeNumber, ProviderIds, file_name};
use super::space::FileId;
use crate::cause::Cause;
use crate::diagnose::ActionClass;
use crate::state::Timestamp;

/// A file the arr has on record for an episode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRecord {
	pub id: u64,
	pub path: String,
	pub size: u64,
	/// The file's identity on disk, when a stat gave one. A hardlink shares it.
	pub file_id: Option<FileId>,
}

impl FileRecord {
	/// Whether two records name the same file: the same id, path, size and identity. Paths
	/// are compared by their separators only.
	fn same_as(&self, other: &Self) -> bool {
		self.id == other.id
			&& self.size == other.size
			&& self.file_id == other.file_id
			&& clean_path(&self.path) == clean_path(&other.path)
	}

	/// Whether two records are provably one file on disk: the same known identity.
	fn same_file_on_disk(&self, other: &Self) -> bool {
		self.file_id.is_some() && self.file_id == other.file_id && self.size == other.size
	}
}

/// An episode of a series in the arr.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeRecord {
	pub id: u64,
	pub number: EpisodeNumber,
	pub title: String,
	pub air_date: Option<Timestamp>,
	pub aired: bool,
	pub monitored: bool,
	pub file: Option<FileRecord>,
}

/// A series in the arr.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesRecord {
	pub id: u64,
	pub title: String,
	/// The series' folder.
	pub path: String,
	pub ids: ProviderIds,
	/// The provider no longer has it: deleted, or the arr's health check says it was removed.
	pub removed_upstream: bool,
	/// Series the provider names as the same franchise, by their arr ids.
	pub related: Vec<u64>,
	pub episodes: Vec<EpisodeRecord>,
}

impl SeriesRecord {
	/// The aired, monitored episodes with no file.
	#[must_use]
	pub fn gaps(&self) -> BTreeSet<u64> {
		self.episodes
			.iter()
			.filter(|episode| episode.aired && episode.monitored && episode.file.is_none())
			.map(|episode| episode.id)
			.collect()
	}

	fn relates_to(&self, other: &Self) -> bool {
		self.related.contains(&other.id)
			|| other.related.contains(&self.id)
			|| self.ids.shares_any(&other.ids)
	}

	fn episode(&self, id: u64) -> Option<&EpisodeRecord> {
		self.episodes.iter().find(|episode| episode.id == id)
	}

	fn files(&self) -> impl Iterator<Item = (&EpisodeRecord, &FileRecord)> {
		self.episodes
			.iter()
			.filter_map(|episode| Some((episode, episode.file.as_ref()?)))
	}
}

/// How close two episodes' air dates must be to be the same episode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MergePolicy {
	pub date_tolerance: Duration,
}

impl Default for MergePolicy {
	fn default() -> Self {
		Self {
			date_tolerance: Duration::from_hours(36),
		}
	}
}

/// One of the survivor's episodes and the old series' file that belongs to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeMatch {
	pub survivor_episode: u64,
	pub number: EpisodeNumber,
	pub source_series: u64,
	pub source_episode: u64,
	pub file: FileRecord,
	/// The path in the survivor's folder the file goes to, as approved. A run refuses to
	/// place it anywhere else, even where the survivor's folder or numbering has moved since.
	pub destination: String,
}

/// Why the survivor's gaps are not gaps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeExplanation {
	pub survivor: u64,
	/// The series removed upstream whose files fill the gaps.
	pub source: u64,
	/// Gaps the source fills: the placements the owner approves.
	pub filled: Vec<EpisodeMatch>,
	/// Episodes the survivor already holds as the very same file on disk as the source's.
	pub already_placed: Vec<EpisodeMatch>,
	/// Gaps more than one episode could fill, in this source or across sources, left for the
	/// owner.
	pub ambiguous: Vec<u64>,
	/// Gaps the source does not explain: these are still searched for.
	pub unexplained: Vec<u64>,
	/// Source files with no verified place in the survivor: the source is then kept.
	pub unplaced: Vec<u64>,
}

impl MergeExplanation {
	/// The gaps to take out of the search.
	#[must_use]
	pub fn suppressed(&self) -> BTreeSet<u64> {
		self.filled
			.iter()
			.map(|filled| filled.survivor_episode)
			.collect()
	}

	#[must_use]
	pub const fn cause(&self) -> Cause {
		Cause::SeriesRemovedUpstream
	}

	/// Whether the survivor's episode holds the source episode's file, as one file on disk.
	fn proves_placed(
		&self,
		survivor: &SeriesRecord,
		source_episode: u64,
		file: &FileRecord,
	) -> bool {
		self.already_placed.iter().any(|placed| {
			placed.source_episode == source_episode
				&& survivor
					.episode(placed.survivor_episode)
					.and_then(|ours| ours.file.as_ref())
					.is_some_and(|ours| ours.same_file_on_disk(file))
		})
	}
}

/// Explains a series' gaps by a related series removed upstream, or `None` when no such series
/// fills any of them.
///
/// Two episodes are the same when their titles agree and both air dates are known and close.
/// Where a title says nothing (empty, or a placeholder such as "Episode 4"), a unique air date
/// alone is enough. Numbers are not compared: a merge renumbers seasons and moves episodes into
/// specials. A gap that more than one candidate could fill, within one removed series or across
/// several, is not filled by any of them, and that is settled before a source is chosen.
#[must_use]
pub fn explain_gaps(
	survivor: &SeriesRecord,
	candidates: &[SeriesRecord],
	policy: &MergePolicy,
) -> Option<MergeExplanation> {
	let gaps = survivor.gaps();
	if gaps.is_empty() {
		return None;
	}
	let mut explanations: Vec<MergeExplanation> = candidates
		.iter()
		.filter(|source| {
			source.id != survivor.id && source.removed_upstream && source.relates_to(survivor)
		})
		.map(|source| explain_by(survivor, source, &gaps, policy))
		.collect();

	let mut claimed: BTreeMap<u64, usize> = BTreeMap::new();
	for explanation in &explanations {
		for gap in explanation
			.filled
			.iter()
			.map(|filled| filled.survivor_episode)
			.chain(explanation.ambiguous.iter().copied())
		{
			*claimed.entry(gap).or_default() += 1;
		}
	}
	for explanation in &mut explanations {
		let (contested, filled): (Vec<EpisodeMatch>, Vec<EpisodeMatch>) =
			std::mem::take(&mut explanation.filled)
				.into_iter()
				.partition(|filled| {
					claimed.get(&filled.survivor_episode).copied().unwrap_or(0) > 1
				});
		explanation.filled = filled;
		for lost in contested {
			explanation.ambiguous.push(lost.survivor_episode);
			explanation.unplaced.push(lost.source_episode);
		}
		explanation.ambiguous.sort_unstable();
		explanation.unplaced.sort_unstable();
	}

	explanations
		.into_iter()
		.filter(|explanation| !explanation.filled.is_empty())
		.max_by(|a, b| {
			a.filled
				.len()
				.cmp(&b.filled.len())
				.then(b.source.cmp(&a.source))
		})
}

fn explain_by(
	survivor: &SeriesRecord,
	source: &SeriesRecord,
	gaps: &BTreeSet<u64>,
	policy: &MergePolicy,
) -> MergeExplanation {
	let mut matches: BTreeMap<u64, Vec<&EpisodeRecord>> = BTreeMap::new();
	let mut claims: BTreeMap<u64, usize> = BTreeMap::new();
	for episode in &survivor.episodes {
		let found: Vec<&EpisodeRecord> = source
			.episodes
			.iter()
			.filter(|theirs| theirs.file.is_some())
			.filter(|theirs| same_episode(episode, theirs, source, policy))
			.collect();
		for theirs in &found {
			*claims.entry(theirs.id).or_default() += 1;
		}
		matches.insert(episode.id, found);
	}

	let mut explanation = MergeExplanation {
		survivor: survivor.id,
		source: source.id,
		filled: Vec::new(),
		already_placed: Vec::new(),
		ambiguous: Vec::new(),
		unexplained: Vec::new(),
		unplaced: Vec::new(),
	};
	let mut placed = BTreeSet::new();
	for episode in &survivor.episodes {
		let found = matches.get(&episode.id).map_or(&[][..], Vec::as_slice);
		let unique = match found {
			[theirs] if claims.get(&theirs.id) == Some(&1) => Some(*theirs),
			_ => None,
		};
		let Some(theirs) = unique else {
			if gaps.contains(&episode.id) {
				if found.is_empty() {
					explanation.unexplained.push(episode.id);
				} else {
					explanation.ambiguous.push(episode.id);
				}
			}
			continue;
		};
		let Some(file) = &theirs.file else {
			continue;
		};
		let pairing = EpisodeMatch {
			survivor_episode: episode.id,
			number: episode.number,
			source_series: source.id,
			source_episode: theirs.id,
			file: file.clone(),
			destination: destination(survivor, episode.number, file),
		};
		if gaps.contains(&episode.id) {
			placed.insert(theirs.id);
			explanation.filled.push(pairing);
		} else if episode
			.file
			.as_ref()
			.is_some_and(|ours| ours.same_file_on_disk(file))
		{
			// Only the very same file on disk at the matched episode proves the source file is
			// already in place: a file of the same name and size proves nothing.
			placed.insert(theirs.id);
			explanation.already_placed.push(pairing);
		}
	}
	explanation.unplaced = source
		.files()
		.map(|(theirs, _)| theirs.id)
		.filter(|id| !placed.contains(id))
		.collect();
	explanation
}

fn same_episode(
	ours: &EpisodeRecord,
	theirs: &EpisodeRecord,
	source: &SeriesRecord,
	policy: &MergePolicy,
) -> bool {
	let (Some(a), Some(b)) = (ours.air_date, theirs.air_date) else {
		return false;
	};
	if a.max(b).duration_since(a.min(b)) > Some(policy.date_tolerance) {
		return false;
	}
	match (title_key(&ours.title), title_key(&theirs.title)) {
		(Some(a), Some(b)) => a == b,
		_ => {
			source
				.episodes
				.iter()
				.filter(|other| other.file.is_some() && other.air_date == theirs.air_date)
				.count()
				== 1
		}
	}
}

/// A title reduced to lowercase words, or `None` when it names no episode in particular.
fn title_key(title: &str) -> Option<String> {
	let words: Vec<String> = title
		.split(|character: char| !character.is_alphanumeric())
		.filter(|word| !word.is_empty())
		.map(str::to_lowercase)
		.collect();
	let placeholder = match words.as_slice() {
		[] => true,
		[word] => matches!(word.as_str(), "tba" | "tbd" | "untitled"),
		[word, number] => {
			matches!(word.as_str(), "episode" | "chapter" | "part")
				&& number.chars().all(|character| character.is_ascii_digit())
		}
		_ => false,
	};
	(!placeholder).then(|| words.join(" "))
}

/// How a file is brought into the survivor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportMode {
	/// A hardlink where the disk allows it, else a copy. The original stays where it is.
	HardlinkOrCopy,
}

/// What has to hold at the destination before a file is placed there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Precondition {
	/// The target episode has no file, and nothing exists at the destination path.
	DestinationEmpty,
}

/// One step of a migration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MigrationStep {
	/// A manual import of the old series' file into the survivor's episode.
	ImportFile {
		from_series: u64,
		from_episode: u64,
		/// The file as it was on record when the plan was made.
		file: FileRecord,
		to_series: u64,
		to_episode: u64,
		destination: String,
		precondition: Precondition,
		mode: ImportMode,
	},
	/// Check that these episodes of the survivor now hold the placed files before going on.
	VerifyPlacements {
		series: u64,
		placements: Vec<(u64, String)>,
	},
	/// Remove the old series from the arr. There is no variant that deletes its files.
	RemoveSeriesKeepFiles { series: u64 },
}

impl MigrationStep {
	/// Whether the step deletes a file from the library. No step does; this is what the
	/// migration's checks assert.
	#[must_use]
	pub const fn deletes_files(&self) -> bool {
		match self {
			Self::ImportFile {
				mode: ImportMode::HardlinkOrCopy,
				..
			}
			| Self::VerifyPlacements { .. }
			| Self::RemoveSeriesKeepFiles { .. } => false,
		}
	}
}

/// Why a filled gap gets no placement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Blocker {
	/// The target episode has a file now.
	Occupied {
		existing: FileRecord,
	},
	/// Something is, or would be, at the destination path.
	Collision {
		destination: String,
	},
	/// The survivor would now put the file somewhere other than the approved path.
	DestinationChanged {
		approved: String,
		current: String,
	},
	/// The source file is not the one the explanation named.
	FileChanged,
	MissingEpisode,
}

/// Why a plan cannot be made, or cannot run, against the series and the disk given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MigrationError {
	/// A series is not the one the plan or the explanation is for.
	WrongSeries,
	/// A step places something the explanation did not approve, or not where it said.
	NotApproved { episode: u64 },
	/// A step comes where it must not: removal before the end, a second removal, or an import
	/// after the placements were checked.
	OutOfOrder,
	/// Imports are not followed by a check of the placements before the old series is removed
	/// or the run ends.
	Unverified,
	/// The check of the placements names an episode twice.
	DuplicatePlacement { episode: u64 },
	/// A placement's precondition fails.
	Blocked { episode: u64, blocker: Blocker },
	/// The check of the placements does not match what was placed.
	NotPlaced { episode: u64 },
	/// The old series would be removed with a live file that is provably nowhere else.
	UnplacedSourceFile { episode: u64 },
}

/// The migration from the old series to the survivor, for the owner to approve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationPlan {
	pub survivor: u64,
	pub source: u64,
	pub steps: Vec<MigrationStep>,
	/// Filled gaps left out of the plan, by survivor episode.
	pub blocked: Vec<(u64, Blocker)>,
	/// Whether every gap of the survivor is filled once the plan has run.
	pub completes_survivor: bool,
}

impl MigrationPlan {
	#[must_use]
	pub fn deletes_files(&self) -> bool {
		self.steps.iter().any(MigrationStep::deletes_files)
	}

	#[must_use]
	pub fn removes_source(&self) -> bool {
		self.steps
			.iter()
			.any(|step| matches!(step, MigrationStep::RemoveSeriesKeepFiles { .. }))
	}

	#[must_use]
	pub const fn class(&self) -> ActionClass {
		ActionClass::A3
	}
}

/// Prepares the migration: import each approved file into an empty episode at a free path, check
/// the survivor holds them, then remove the old series and keep its files.
///
/// `disk` holds the paths that exist under the survivor's folder beyond what the arr has on
/// record. Every placement is checked against the series and the disk as they are now. The old
/// series is only removed when every one of its live files is placed by this plan or is
/// provably the same file on disk as one the survivor holds.
pub fn prepare_migration(
	explanation: &MergeExplanation,
	survivor: &SeriesRecord,
	source: &SeriesRecord,
	disk: &BTreeSet<String>,
) -> Result<MigrationPlan, MigrationError> {
	if explanation.survivor != survivor.id || explanation.source != source.id {
		return Err(MigrationError::WrongSeries);
	}
	let mut taken = occupied(survivor, source, disk);
	let mut steps = Vec::new();
	let mut placements = Vec::new();
	let mut placed_from: BTreeMap<u64, &FileRecord> = BTreeMap::new();
	let mut blocked: Vec<(u64, Blocker)> = Vec::new();

	for filled in &explanation.filled {
		let target = match placement(survivor, source, filled, &taken) {
			Ok(target) => target,
			Err(reason) => {
				blocked.push((filled.survivor_episode, reason));
				continue;
			}
		};
		taken.insert(target.clone());
		placements.push((filled.survivor_episode, target.clone()));
		placed_from.insert(filled.source_episode, &filled.file);
		steps.push(MigrationStep::ImportFile {
			from_series: source.id,
			from_episode: filled.source_episode,
			file: filled.file.clone(),
			to_series: survivor.id,
			to_episode: filled.survivor_episode,
			destination: target,
			precondition: Precondition::DestinationEmpty,
			mode: ImportMode::HardlinkOrCopy,
		});
	}
	steps.push(MigrationStep::VerifyPlacements {
		series: survivor.id,
		placements,
	});
	let every_file_placed = source.files().all(|(theirs, file)| {
		placed_from
			.get(&theirs.id)
			.is_some_and(|placed| placed.same_as(file))
			|| explanation.proves_placed(survivor, theirs.id, file)
	});
	if every_file_placed && explanation.ambiguous.is_empty() && blocked.is_empty() {
		steps.push(MigrationStep::RemoveSeriesKeepFiles { series: source.id });
	}
	Ok(MigrationPlan {
		survivor: survivor.id,
		source: source.id,
		steps,
		completes_survivor: explanation.ambiguous.is_empty()
			&& explanation.unexplained.is_empty()
			&& blocked.is_empty(),
		blocked,
	})
}

/// Every path that is in use: the files on record in both series, and what the disk holds.
///
/// Paths are normalized, so a doubled separator or a trailing slash cannot hide one in use.
fn occupied(
	survivor: &SeriesRecord,
	source: &SeriesRecord,
	disk: &BTreeSet<String>,
) -> BTreeSet<String> {
	survivor
		.files()
		.chain(source.files())
		.map(|(_, file)| file.path.as_str())
		.chain(disk.iter().map(String::as_str))
		.map(clean_path)
		.collect()
}

/// A path with forward separators, each run of them collapsed to one and no trailing
/// separator, the root excepted. A share path keeps its leading pair of backslashes, so it is
/// not read as a local path.
/// Nothing else changes: whitespace is part of a name on disk.
fn clean_path(path: &str) -> String {
	// The share prefix stays in backslashes, which no later pass collapses, so cleaning a
	// clean path changes nothing.
	let (mut cleaned, rest) = match path.strip_prefix(r"\\") {
		Some(rest) => (r"\\".to_owned(), rest.trim_start_matches(['/', '\\'])),
		None => (String::with_capacity(path.len()), path),
	};
	for character in rest.chars() {
		let character = if character == '\\' { '/' } else { character };
		if !(character == '/' && cleaned.ends_with('/')) {
			cleaned.push(character);
		}
	}
	if cleaned.len() > 1 && cleaned.ends_with('/') {
		cleaned.pop();
	}
	cleaned
}

/// Where the arr would put the file in the survivor's folder, with clean separators.
fn destination(survivor: &SeriesRecord, number: EpisodeNumber, file: &FileRecord) -> String {
	clean_path(&format!(
		"{}/Season {:02}/{}",
		survivor.path,
		number.season,
		file_name(&clean_path(&file.path))
	))
}

/// Checks one approved placement against the series and the paths in use, and gives its
/// approved destination.
fn placement(
	survivor: &SeriesRecord,
	source: &SeriesRecord,
	filled: &EpisodeMatch,
	taken: &BTreeSet<String>,
) -> Result<String, Blocker> {
	let theirs = source
		.episode(filled.source_episode)
		.ok_or(Blocker::MissingEpisode)?;
	if !theirs
		.file
		.as_ref()
		.is_some_and(|file| file.same_as(&filled.file))
	{
		return Err(Blocker::FileChanged);
	}
	let ours = survivor
		.episode(filled.survivor_episode)
		.ok_or(Blocker::MissingEpisode)?;
	if let Some(existing) = &ours.file {
		return Err(Blocker::Occupied {
			existing: existing.clone(),
		});
	}
	let current = destination(survivor, ours.number, &filled.file);
	if current != filled.destination {
		return Err(Blocker::DestinationChanged {
			approved: filled.destination.clone(),
			current,
		});
	}
	if taken.contains(&current) {
		return Err(Blocker::Collision {
			destination: current,
		});
	}
	Ok(current)
}

/// The library after a migration, worked out without touching it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationOutcome {
	pub files_before: BTreeSet<String>,
	pub files_after: BTreeSet<String>,
	/// The survivor's gaps once the plan has run.
	pub survivor_gaps: BTreeSet<u64>,
	pub source_removed: bool,
}

impl MigrationOutcome {
	/// Files on disk before and not after. The plan's guarantee is that this is empty.
	#[must_use]
	pub fn deleted(&self) -> BTreeSet<String> {
		self.files_before
			.difference(&self.files_after)
			.cloned()
			.collect()
	}
}

/// Runs a plan against a copy of the two series and the disk, checking every step against the
/// approved explanation and each precondition as the arr would meet it.
///
/// A step that names another series, places a file the explanation did not approve, puts it
/// anywhere but the approved episode's own path, overwrites a path in use, or removes the old
/// series before each of its live files is in place, stops the run with an error.
pub fn simulate_migration(
	plan: &MigrationPlan,
	explanation: &MergeExplanation,
	survivor: &SeriesRecord,
	source: &SeriesRecord,
	disk: &BTreeSet<String>,
) -> Result<MigrationOutcome, MigrationError> {
	if plan.survivor != survivor.id
		|| plan.source != source.id
		|| explanation.survivor != survivor.id
		|| explanation.source != source.id
	{
		return Err(MigrationError::WrongSeries);
	}
	let files_before = occupied(survivor, source, disk);
	let mut run = Run {
		explanation,
		survivor,
		source,
		files_after: files_before.clone(),
		held: survivor
			.files()
			.map(|(episode, file)| (episode.id, file.clone()))
			.collect(),
		placed: Vec::new(),
		placed_from: BTreeMap::new(),
	};
	let mut source_removed = false;
	let mut verified = false;

	for (index, step) in plan.steps.iter().enumerate() {
		if source_removed {
			return Err(MigrationError::OutOfOrder);
		}
		match step {
			MigrationStep::ImportFile { .. } => {
				// Every import comes before the check, so the check covers all of them.
				if verified {
					return Err(MigrationError::OutOfOrder);
				}
				run.import(step)?;
			}
			MigrationStep::VerifyPlacements { series, placements } => {
				run.verify(*series, placements)?;
				verified = true;
			}
			MigrationStep::RemoveSeriesKeepFiles { series } => {
				if index + 1 != plan.steps.len() {
					return Err(MigrationError::OutOfOrder);
				}
				if !verified {
					return Err(MigrationError::Unverified);
				}
				run.remove(*series)?;
				source_removed = true;
			}
		}
	}
	if !run.placed.is_empty() && !verified {
		return Err(MigrationError::Unverified);
	}
	let survivor_gaps = survivor
		.gaps()
		.into_iter()
		.filter(|episode| !run.held.contains_key(episode))
		.collect();
	Ok(MigrationOutcome {
		files_before,
		files_after: run.files_after,
		survivor_gaps,
		source_removed,
	})
}

/// The state of a simulated migration between steps.
struct Run<'a> {
	explanation: &'a MergeExplanation,
	survivor: &'a SeriesRecord,
	source: &'a SeriesRecord,
	files_after: BTreeSet<String>,
	/// The survivor's file per episode.
	held: BTreeMap<u64, FileRecord>,
	/// Each import's episode and destination, in order.
	placed: Vec<(u64, String)>,
	/// The file each source episode gave.
	placed_from: BTreeMap<u64, FileRecord>,
}

impl Run<'_> {
	fn import(&mut self, step: &MigrationStep) -> Result<(), MigrationError> {
		let MigrationStep::ImportFile {
			from_series,
			from_episode,
			file,
			to_series,
			to_episode,
			destination: target,
			precondition: Precondition::DestinationEmpty,
			mode: ImportMode::HardlinkOrCopy,
		} = step
		else {
			return Err(MigrationError::OutOfOrder);
		};
		if *from_series != self.source.id || *to_series != self.survivor.id {
			return Err(MigrationError::WrongSeries);
		}
		let not_approved = MigrationError::NotApproved {
			episode: *to_episode,
		};
		let target = clean_path(target);
		let Some(approved) = self.explanation.filled.iter().find(|filled| {
			filled.survivor_episode == *to_episode
				&& filled.source_episode == *from_episode
				&& filled.file.same_as(file)
				&& filled.destination == target
		}) else {
			return Err(not_approved);
		};
		if self.placed_from.contains_key(from_episode) {
			return Err(not_approved);
		}
		let blocked_by = |reason| MigrationError::Blocked {
			episode: *to_episode,
			blocker: reason,
		};
		let theirs = self
			.source
			.episode(*from_episode)
			.ok_or_else(|| blocked_by(Blocker::MissingEpisode))?;
		if !theirs
			.file
			.as_ref()
			.is_some_and(|current| current.same_as(file))
		{
			return Err(blocked_by(Blocker::FileChanged));
		}
		let ours = self
			.survivor
			.episode(*to_episode)
			.ok_or_else(|| blocked_by(Blocker::MissingEpisode))?;
		let current = destination(self.survivor, ours.number, file);
		if current != approved.destination {
			return Err(blocked_by(Blocker::DestinationChanged {
				approved: approved.destination.clone(),
				current,
			}));
		}
		if let Some(existing) = self.held.get(to_episode) {
			return Err(blocked_by(Blocker::Occupied {
				existing: existing.clone(),
			}));
		}
		if self.files_after.contains(&target) {
			return Err(blocked_by(Blocker::Collision {
				destination: target.clone(),
			}));
		}
		self.files_after.insert(target.clone());
		self.held.insert(
			*to_episode,
			FileRecord {
				path: target.clone(),
				..file.clone()
			},
		);
		self.placed.push((*to_episode, target));
		self.placed_from.insert(*from_episode, file.clone());
		Ok(())
	}

	fn verify(&self, series: u64, placements: &[(u64, String)]) -> Result<(), MigrationError> {
		if series != self.survivor.id {
			return Err(MigrationError::WrongSeries);
		}
		let mut claimed: BTreeSet<(u64, String)> = BTreeSet::new();
		for (episode, target) in placements {
			let target = clean_path(target);
			if claimed.iter().any(|(seen, _)| seen == episode) {
				return Err(MigrationError::DuplicatePlacement { episode: *episode });
			}
			if self.held.get(episode).map(|file| &file.path) != Some(&target) {
				return Err(MigrationError::NotPlaced { episode: *episode });
			}
			claimed.insert((*episode, target));
		}
		let expected: BTreeSet<(u64, String)> = self.placed.iter().cloned().collect();
		if let Some((episode, _)) = expected.symmetric_difference(&claimed).next() {
			return Err(MigrationError::NotPlaced { episode: *episode });
		}
		Ok(())
	}

	fn remove(&self, series: u64) -> Result<(), MigrationError> {
		if series != self.source.id {
			return Err(MigrationError::WrongSeries);
		}
		for (theirs, file) in self.source.files() {
			let kept = self
				.placed_from
				.get(&theirs.id)
				.is_some_and(|placed| placed.same_as(file))
				|| self
					.explanation
					.proves_placed(self.survivor, theirs.id, file);
			if !kept {
				return Err(MigrationError::UnplacedSourceFile { episode: theirs.id });
			}
		}
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	const DAY: u64 = 24 * 3600;
	const T0: Timestamp = Timestamp::from_unix_seconds(1_900_000_000);

	fn aired(days: u64) -> Timestamp {
		T0.saturating_add(Duration::from_secs(days * DAY))
	}

	fn inode(id: u64) -> FileId {
		FileId {
			device: 1,
			inode: id,
		}
	}

	fn episode(id: u64, number: (u32, u32), title: &str, day: u64, file: bool) -> EpisodeRecord {
		EpisodeRecord {
			id,
			number: EpisodeNumber::new(number.0, number.1),
			title: title.to_owned(),
			air_date: Some(aired(day)),
			aired: true,
			monitored: true,
			file: file.then(|| FileRecord {
				id: id + 10_000,
				path: format!("/arr/tv/Old Road Atlas/Season 03/Old Road Atlas - {id}.mkv"),
				size: 2_000,
				file_id: Some(inode(id)),
			}),
		}
	}

	fn survivor() -> SeriesRecord {
		SeriesRecord {
			id: 1,
			title: "Road Atlas".to_owned(),
			path: "/arr/tv/Road Atlas".to_owned(),
			ids: ProviderIds {
				tvdb: Some(600_100),
				..ProviderIds::default()
			},
			removed_upstream: false,
			related: Vec::new(),
			episodes: vec![
				episode(11, (5, 1), "The Salt Flats", 0, false),
				episode(12, (5, 2), "Lighthouse Run", 7, false),
				episode(13, (5, 3), "Episode 3", 14, false),
				episode(14, (5, 4), "Glacier Pass", 21, false),
			],
		}
	}

	fn source() -> SeriesRecord {
		SeriesRecord {
			id: 2,
			title: "Old Road Atlas".to_owned(),
			path: "/arr/tv/Old Road Atlas".to_owned(),
			ids: ProviderIds::default(),
			removed_upstream: true,
			related: vec![1],
			episodes: vec![
				episode(21, (1, 1), "The Salt Flats", 0, true),
				episode(22, (1, 2), "Lighthouse  run!", 7, true),
				episode(23, (0, 4), "", 14, true),
				episode(24, (1, 4), "Glacier Pass", 21, true),
			],
		}
	}

	/// The survivor with its first episode already migrated as a hardlink of the source's
	/// file, in the survivor's own folder.
	fn survivor_with_first_moved() -> SeriesRecord {
		let mut survivor = survivor();
		survivor.episodes[0].file = Some(FileRecord {
			id: 99,
			path: "/arr/tv/Road Atlas/Season 05/Old Road Atlas - 21.mkv".to_owned(),
			size: 2_000,
			file_id: Some(inode(21)),
		});
		survivor
	}

	fn no_disk() -> BTreeSet<String> {
		BTreeSet::new()
	}

	fn explained(survivor: &SeriesRecord, sources: &[SeriesRecord]) -> MergeExplanation {
		explain_gaps(survivor, sources, &MergePolicy::default())
			.unwrap_or_else(|| panic!("the gaps are explained"))
	}

	fn plan_for(
		explanation: &MergeExplanation,
		survivor: &SeriesRecord,
		source: &SeriesRecord,
	) -> MigrationPlan {
		prepare_migration(explanation, survivor, source, &no_disk())
			.unwrap_or_else(|error| panic!("a plan: {error:?}"))
	}

	/// The moved-first survivor, its explanation and its plan.
	fn approved() -> (SeriesRecord, MergeExplanation, MigrationPlan) {
		let survivor = survivor_with_first_moved();
		let explanation = explained(&survivor, &[source()]);
		let plan = plan_for(&explanation, &survivor, &source());
		(survivor, explanation, plan)
	}

	fn step_mut(plan: &mut MigrationPlan, to: u64) -> Option<(&mut u64, &mut String, &mut u64)> {
		plan.steps.iter_mut().find_map(|step| match step {
			MigrationStep::ImportFile {
				to_episode,
				destination,
				to_series,
				..
			} if *to_episode == to => Some((to_episode, destination, to_series)),
			_ => None,
		})
	}

	#[test]
	fn the_gap_is_explained_by_the_removed_series() {
		let explanation = explained(&survivor_with_first_moved(), &[source()]);

		assert_eq!(explanation.source, 2);
		assert_eq!(explanation.suppressed(), BTreeSet::from([12, 13, 14]));
		assert_eq!(explanation.already_placed.len(), 1);
		assert_eq!(explanation.unexplained, [0_u64; 0]);
		assert_eq!(explanation.unplaced, [0_u64; 0]);
		assert_eq!(explanation.cause().id(), "F-M1");
	}

	#[test]
	fn the_migration_completes_the_survivor_and_deletes_nothing() {
		let (survivor, explanation, plan) = approved();

		let outcome = simulate_migration(&plan, &explanation, &survivor, &source(), &no_disk());

		assert_eq!(plan.class(), ActionClass::A3);
		assert!(plan.completes_survivor);
		assert!(!plan.deletes_files());
		assert!(plan.removes_source());
		let Ok(outcome) = outcome else {
			panic!("the plan runs: {outcome:?}");
		};
		assert_eq!(outcome.survivor_gaps, BTreeSet::new());
		assert!(outcome.source_removed);
		assert_eq!(outcome.deleted(), BTreeSet::new());
		assert_eq!(outcome.files_before.len(), 5);
		assert_eq!(outcome.files_after.len(), 8);
	}

	#[test]
	fn the_same_name_and_size_is_no_proof_of_placement() {
		let mut lookalike = survivor();
		lookalike.episodes[0].file = Some(FileRecord {
			id: 98,
			path: "/arr/tv/Road Atlas/Season 05/Old Road Atlas - 21.mkv".to_owned(),
			size: 2_000,
			file_id: Some(inode(500)),
		});

		let explanation = explained(&lookalike, &[source()]);
		let plan = plan_for(&explanation, &lookalike, &source());

		assert_eq!(explanation.unplaced, [21]);
		assert!(!plan.removes_source());
	}

	#[test]
	fn a_matching_file_on_the_wrong_episode_proves_nothing() {
		let mut wrong = survivor();
		wrong.episodes.push(EpisodeRecord {
			id: 15,
			number: EpisodeNumber::new(5, 9),
			title: "Unrelated".to_owned(),
			air_date: Some(aired(60)),
			aired: true,
			monitored: true,
			file: Some(FileRecord {
				id: 97,
				path: "/arr/tv/Road Atlas/Season 05/Old Road Atlas - 21.mkv".to_owned(),
				size: 2_000,
				file_id: Some(inode(21)),
			}),
		});
		wrong.episodes[0].monitored = false;

		let explanation = explained(&wrong, &[source()]);
		let plan = plan_for(&explanation, &wrong, &source());

		assert_eq!(explanation.already_placed, []);
		assert_eq!(explanation.unplaced, [21]);
		assert!(!plan.removes_source());
	}

	#[test]
	fn a_source_file_added_after_the_explanation_keeps_the_source() {
		let survivor = survivor_with_first_moved();
		let explanation = explained(&survivor, &[source()]);
		let mut grown = source();
		grown
			.episodes
			.push(episode(26, (1, 9), "A Late Extra", 90, true));

		let plan = plan_for(&explanation, &survivor, &grown);
		let stale = plan_for(&explanation, &survivor, &source());

		assert!(!plan.removes_source());
		assert_eq!(
			simulate_migration(&stale, &explanation, &survivor, &grown, &no_disk()),
			Err(MigrationError::UnplacedSourceFile { episode: 26 })
		);
	}

	#[test]
	fn an_unrelated_file_in_the_survivor_does_not_place_a_source_file() {
		let mut survivor = survivor();
		survivor.episodes[0].file = Some(FileRecord {
			id: 98,
			path: "/arr/tv/Road Atlas/Season 05/Something Else.mkv".to_owned(),
			size: 7,
			file_id: Some(inode(98)),
		});

		let explanation = explained(&survivor, &[source()]);

		assert_eq!(explanation.unplaced, [21]);
		assert!(!plan_for(&explanation, &survivor, &source()).removes_source());
	}

	#[test]
	fn an_episode_filled_since_the_explanation_is_not_clobbered() {
		let explanation = explained(&survivor_with_first_moved(), &[source()]);
		let mut now = survivor_with_first_moved();
		let unrelated = FileRecord {
			id: 77,
			path: "/arr/tv/Road Atlas/Season 05/Fresh Download.mkv".to_owned(),
			size: 5,
			file_id: Some(inode(77)),
		};
		now.episodes[1].file = Some(unrelated.clone());

		let plan = plan_for(&explanation, &now, &source());

		assert_eq!(
			plan.blocked,
			[(
				12,
				Blocker::Occupied {
					existing: unrelated
				}
			)]
		);
		assert!(!plan.removes_source());
		assert!(!plan.completes_survivor);
		assert!(
			simulate_migration(&plan, &explanation, &now, &source(), &no_disk())
				.is_ok_and(|outcome| outcome.deleted().is_empty())
		);
	}

	#[test]
	fn a_path_in_use_on_record_or_on_disk_blocks_the_placement() {
		let survivor = survivor_with_first_moved();
		let explanation = explained(&survivor, &[source()]);
		let disk =
			BTreeSet::from(["/arr/tv/Road Atlas/Season 05/Old Road Atlas - 22.mkv".to_owned()]);

		let plan = prepare_migration(&explanation, &survivor, &source(), &disk);

		let Ok(plan) = plan else {
			panic!("a plan");
		};
		assert_eq!(
			plan.blocked,
			[(
				12,
				Blocker::Collision {
					destination: "/arr/tv/Road Atlas/Season 05/Old Road Atlas - 22.mkv".to_owned()
				}
			)]
		);
		assert!(!plan.removes_source());
		let (_, _, full) = approved();
		assert!(matches!(
			simulate_migration(&full, &explanation, &survivor, &source(), &disk),
			Err(MigrationError::Blocked {
				blocker: Blocker::Collision { .. },
				..
			})
		));
	}

	#[test]
	fn a_plan_against_the_wrong_series_or_a_changed_one_fails() {
		let (survivor, explanation, plan) = approved();
		let mut stranger = source();
		stranger.id = 3;
		let mut moved_file = source();
		if let Some(file) = &mut moved_file.episodes[1].file {
			file.size = 1;
		}
		let mut occupied = survivor.clone();
		occupied.episodes[2].file = Some(FileRecord {
			id: 5,
			path: "/elsewhere.mkv".to_owned(),
			size: 1,
			file_id: Some(inode(5)),
		});

		assert_eq!(
			simulate_migration(&plan, &explanation, &survivor, &stranger, &no_disk()),
			Err(MigrationError::WrongSeries)
		);
		assert_eq!(
			prepare_migration(&explanation, &survivor, &stranger, &no_disk()),
			Err(MigrationError::WrongSeries)
		);
		assert!(matches!(
			simulate_migration(&plan, &explanation, &survivor, &moved_file, &no_disk()),
			Err(MigrationError::Blocked {
				blocker: Blocker::FileChanged,
				..
			})
		));
		assert!(matches!(
			simulate_migration(&plan, &explanation, &occupied, &source(), &no_disk()),
			Err(MigrationError::Blocked {
				blocker: Blocker::Occupied { .. },
				..
			})
		));
	}

	#[test]
	fn a_tampered_destination_episode_or_series_is_refused() {
		let (survivor, explanation, plan) = approved();
		let run = |plan: &MigrationPlan| {
			simulate_migration(plan, &explanation, &survivor, &source(), &no_disk())
		};
		let mut moved = plan.clone();
		if let Some((_, destination, _)) = step_mut(&mut moved, 12) {
			*destination = "/arr/tv/Road Atlas/Season 05/Old Road Atlas - 21.mkv".to_owned();
		}
		let mut redirected = plan.clone();
		if let Some((to_episode, _, _)) = step_mut(&mut redirected, 12) {
			*to_episode = 11;
		}
		let mut elsewhere = plan.clone();
		if let Some((_, _, to_series)) = step_mut(&mut elsewhere, 12) {
			*to_series = 9;
		}
		let mut wrong_removal = plan.clone();
		if let Some(MigrationStep::RemoveSeriesKeepFiles { series }) =
			wrong_removal.steps.last_mut()
		{
			*series = 1;
		}
		let mut wrong_check = plan.clone();
		if let Some(MigrationStep::VerifyPlacements { series, .. }) = wrong_check
			.steps
			.iter_mut()
			.find(|step| matches!(step, MigrationStep::VerifyPlacements { .. }))
		{
			*series = 2;
		}
		let mut early_removal = plan.clone();
		early_removal.steps.rotate_right(1);

		assert_eq!(
			run(&moved),
			Err(MigrationError::NotApproved { episode: 12 })
		);
		assert_eq!(
			run(&redirected),
			Err(MigrationError::NotApproved { episode: 11 })
		);
		assert_eq!(run(&elsewhere), Err(MigrationError::WrongSeries));
		assert_eq!(run(&wrong_removal), Err(MigrationError::WrongSeries));
		assert_eq!(run(&wrong_check), Err(MigrationError::WrongSeries));
		assert_eq!(run(&early_removal), Err(MigrationError::OutOfOrder));
	}

	#[test]
	fn a_check_of_placements_that_differs_from_the_imports_fails() {
		let (survivor, explanation, mut plan) = approved();
		if let Some(MigrationStep::VerifyPlacements { placements, .. }) = plan
			.steps
			.iter_mut()
			.find(|step| matches!(step, MigrationStep::VerifyPlacements { .. }))
		{
			placements.retain(|(episode, _)| *episode != 14);
		}

		assert_eq!(
			simulate_migration(&plan, &explanation, &survivor, &source(), &no_disk()),
			Err(MigrationError::NotPlaced { episode: 14 })
		);
	}

	fn check_mut(plan: &mut MigrationPlan) -> Option<&mut Vec<(u64, String)>> {
		plan.steps.iter_mut().find_map(|step| match step {
			MigrationStep::VerifyPlacements { placements, .. } => Some(placements),
			_ => None,
		})
	}

	#[test]
	fn every_import_is_checked_once_before_the_removal() {
		let (survivor, explanation, plan) = approved();
		let run = |plan: &MigrationPlan| {
			simulate_migration(plan, &explanation, &survivor, &source(), &no_disk())
		};
		let is_check =
			|step: &MigrationStep| matches!(step, MigrationStep::VerifyPlacements { .. });
		let mut unchecked = plan.clone();
		unchecked.steps.retain(|step| !is_check(step));
		let mut unchecked_kept = unchecked.clone();
		unchecked_kept.steps.pop();
		let mut late_import = plan.clone();
		let position = late_import
			.steps
			.iter()
			.position(|step| matches!(step, MigrationStep::ImportFile { to_episode: 14, .. }));
		if let Some(position) = position {
			let step = late_import.steps.remove(position);
			late_import.steps.insert(late_import.steps.len() - 1, step);
		}
		if let Some(placements) = check_mut(&mut late_import) {
			placements.retain(|(episode, _)| *episode != 14);
		}
		let mut doubled = plan.clone();
		if let Some(placements) = check_mut(&mut doubled) {
			let first = placements[0].clone();
			placements.push(first);
		}

		assert_eq!(run(&unchecked), Err(MigrationError::Unverified));
		assert_eq!(run(&unchecked_kept), Err(MigrationError::Unverified));
		assert_eq!(run(&late_import), Err(MigrationError::OutOfOrder));
		assert_eq!(
			run(&doubled),
			Err(MigrationError::DuplicatePlacement { episode: 12 })
		);
		assert!(run(&plan).is_ok());
	}

	#[test]
	fn a_survivor_moved_since_approval_places_nothing() {
		let (survivor, explanation, plan) = approved();
		let mut moved = survivor.clone();
		moved.path = "/arr/tv/Road Atlas (2031)".to_owned();
		let mut renumbered = survivor;
		renumbered.episodes[1].number = EpisodeNumber::new(6, 2);

		let prepared = prepare_migration(&explanation, &moved, &source(), &no_disk());

		for live in [&moved, &renumbered] {
			assert!(matches!(
				simulate_migration(&plan, &explanation, live, &source(), &no_disk()),
				Err(MigrationError::Blocked {
					episode: 12,
					blocker: Blocker::DestinationChanged { .. },
				})
			));
		}
		let Ok(prepared) = prepared else {
			panic!("a plan");
		};
		assert_eq!(prepared.blocked.len(), 3);
		assert!(
			prepared
				.blocked
				.iter()
				.all(|(_, blocker)| matches!(blocker, Blocker::DestinationChanged { .. }))
		);
		assert!(!prepared.removes_source());
	}

	#[test]
	fn a_doubled_separator_does_not_hide_a_path_in_use() {
		let (survivor, explanation, plan) = approved();
		let disk =
			BTreeSet::from(["/arr/tv//Road Atlas/Season 05//Old Road Atlas - 22.mkv/".to_owned()]);
		let mut on_record = survivor.clone();
		on_record.episodes.push(EpisodeRecord {
			id: 16,
			number: EpisodeNumber::new(5, 9),
			title: "Unrelated".to_owned(),
			air_date: Some(aired(90)),
			aired: true,
			monitored: true,
			file: Some(FileRecord {
				id: 77,
				path: "/arr/tv/Road Atlas//Season 05/Old Road Atlas - 22.mkv".to_owned(),
				size: 9,
				file_id: Some(inode(77)),
			}),
		});
		let collision = Blocker::Collision {
			destination: "/arr/tv/Road Atlas/Season 05/Old Road Atlas - 22.mkv".to_owned(),
		};

		let from_disk = prepare_migration(&explanation, &survivor, &source(), &disk);
		let from_record = prepare_migration(&explanation, &on_record, &source(), &no_disk());

		for prepared in [from_disk, from_record] {
			let Ok(prepared) = prepared else {
				panic!("a plan");
			};
			assert_eq!(prepared.blocked, [(12, collision.clone())]);
			assert!(!prepared.removes_source());
		}
		assert_eq!(
			simulate_migration(&plan, &explanation, &survivor, &source(), &disk),
			Err(MigrationError::Blocked {
				episode: 12,
				blocker: collision.clone(),
			})
		);
		assert_eq!(
			simulate_migration(&plan, &explanation, &on_record, &source(), &no_disk()),
			Err(MigrationError::Blocked {
				episode: 12,
				blocker: collision,
			})
		);
	}

	#[test]
	fn separators_on_a_live_record_change_nothing() {
		let (survivor, explanation, plan) = approved();
		let mut untidy = source();
		for episode in &mut untidy.episodes {
			if let Some(file) = &mut episode.file {
				file.path = format!("{}/", file.path.replace("/Season", "//Season"));
			}
		}

		let prepared = prepare_migration(&explanation, &survivor, &untidy, &no_disk());
		let outcome = simulate_migration(&plan, &explanation, &survivor, &untidy, &no_disk());

		assert_eq!(prepared, Ok(plan));
		assert!(outcome.is_ok_and(|outcome| outcome.source_removed));
		assert_eq!(
			explained(&survivor, &[untidy]).filled[0].destination,
			"/arr/tv/Road Atlas/Season 05/Old Road Atlas - 22.mkv"
		);
	}

	#[test]
	fn backslashes_are_separators() {
		let mut windows = survivor_with_first_moved();
		windows.path = "C:/TV/Road Atlas".to_owned();
		let explanation = explained(&windows, &[source()]);
		let disk =
			BTreeSet::from([r"C:\TV\Road Atlas\Season 05\Old Road Atlas - 22.mkv".to_owned()]);

		let plan = prepare_migration(&explanation, &windows, &source(), &disk);

		let Ok(plan) = plan else {
			panic!("a plan");
		};
		assert_eq!(
			plan.blocked,
			[(
				12,
				Blocker::Collision {
					destination: "C:/TV/Road Atlas/Season 05/Old Road Atlas - 22.mkv".to_owned()
				}
			)]
		);
		assert_eq!(
			clean_path(r"C:\TV\Show\Season 01\episode.mkv"),
			clean_path("C:/TV/Show/Season 01/episode.mkv")
		);
		assert_eq!(
			clean_path(r"\\nas\tv\\Show \episode.mkv "),
			r"\\nas/tv/Show /episode.mkv "
		);
		assert_eq!(clean_path("//arr/tv/"), "/arr/tv");
	}

	#[test]
	fn cleaning_a_clean_path_changes_nothing() {
		for path in [
			"/arr/tv/Road Atlas/Season 05/ episode.mkv ",
			"//arr/tv/",
			r"C:\TV\Road Atlas\\Season 05\episode.mkv",
			r"\\nas\tv\Road Atlas\Season 05\episode.mkv",
			r"\\\nas\\tv\",
		] {
			let once = clean_path(path);

			assert_eq!(clean_path(&once), once, "{path}");
		}
	}

	#[test]
	fn a_migration_into_a_share_runs_to_the_end() {
		let mut shared = survivor_with_first_moved();
		shared.path = r"\\nas\tv\Road Atlas".to_owned();
		let explanation = explained(&shared, &[source()]);

		let plan = plan_for(&explanation, &shared, &source());
		let outcome = simulate_migration(&plan, &explanation, &shared, &source(), &no_disk());

		assert_eq!(plan.blocked, []);
		assert!(plan.removes_source());
		assert_eq!(
			explanation.filled[0].destination,
			r"\\nas/tv/Road Atlas/Season 05/Old Road Atlas - 22.mkv"
		);
		assert!(
			outcome.is_ok_and(|outcome| outcome.source_removed && outcome.survivor_gaps.is_empty())
		);
	}

	#[test]
	fn whitespace_in_a_name_is_kept() {
		let mut spaced = source();
		if let Some(file) = &mut spaced.episodes[1].file {
			file.path = "/arr/tv/Old Road Atlas/Season 01/ Lighthouse.mkv ".to_owned();
		}
		let survivor = survivor_with_first_moved();
		let explanation = explained(&survivor, &[spaced.clone()]);
		let wanted = "/arr/tv/Road Atlas/Season 05/ Lighthouse.mkv ";

		let plan = plan_for(&explanation, &survivor, &spaced);

		assert_eq!(explanation.filled[0].destination, wanted);
		assert_eq!(
			step_mut(&mut plan.clone(), 12).map(|(_, destination, _)| destination.clone()),
			Some(wanted.to_owned())
		);
		assert!(simulate_migration(&plan, &explanation, &survivor, &spaced, &no_disk()).is_ok());
	}

	#[test]
	fn removal_without_a_place_for_every_file_is_refused() {
		let survivor = survivor();
		let (_, explanation, mut plan) = approved();
		plan.steps
			.retain(|step| !matches!(step, MigrationStep::ImportFile { to_episode: 14, .. }));
		if let Some(MigrationStep::VerifyPlacements { placements, .. }) = plan
			.steps
			.iter_mut()
			.find(|step| matches!(step, MigrationStep::VerifyPlacements { .. }))
		{
			placements.retain(|(episode, _)| *episode != 14);
		}

		assert!(matches!(
			simulate_migration(&plan, &explanation, &survivor, &source(), &no_disk()),
			Err(MigrationError::UnplacedSourceFile { .. })
		));
	}

	#[test]
	fn an_unrelated_or_living_series_explains_nothing() {
		let mut living = source();
		living.removed_upstream = false;
		let mut stranger = source();
		stranger.related.clear();

		assert_eq!(
			explain_gaps(&survivor(), &[living, stranger], &MergePolicy::default()),
			None
		);
	}

	#[test]
	fn a_shared_provider_id_relates_two_series() {
		let mut cousin = source();
		cousin.related.clear();
		cousin.ids.tvdb = Some(600_100);

		assert!(explain_gaps(&survivor(), &[cousin], &MergePolicy::default()).is_some());
	}

	#[test]
	fn a_title_alone_does_not_match_without_both_dates() {
		let mut survivor = survivor();
		survivor.episodes[3].air_date = None;
		let mut source = source();
		source.episodes[1].air_date = None;

		let explanation = explained(&survivor, &[source]);

		assert_eq!(explanation.suppressed(), BTreeSet::from([11, 13]));
		assert_eq!(explanation.unexplained, [12, 14]);
	}

	#[test]
	fn a_wrong_date_or_a_double_claim_is_not_filled() {
		let mut source = source();
		source.episodes[3].air_date = Some(aired(90));
		source
			.episodes
			.push(episode(25, (1, 2), "Lighthouse Run", 7, true));

		let explanation = explained(&survivor(), &[source.clone()]);
		let plan = prepare_migration(&explanation, &survivor(), &source, &no_disk());

		assert_eq!(explanation.suppressed(), BTreeSet::from([11, 13]));
		assert_eq!(explanation.ambiguous, [12]);
		assert_eq!(explanation.unexplained, [14]);
		assert_eq!(explanation.unplaced, [22, 24, 25]);
		assert!(plan.is_ok_and(|plan| !plan.completes_survivor
			&& !plan.removes_source()
			&& !plan.deletes_files()));
	}

	fn renamed(mut series: SeriesRecord, id: u64, offset: u64) -> SeriesRecord {
		series.id = id;
		for episode in &mut series.episodes {
			episode.id += offset;
			if let Some(file) = &mut episode.file {
				file.id += offset;
				file.file_id = Some(inode(file.id));
				file.path = file
					.path
					.replace("Old Road Atlas", &format!("Old Road Atlas {id}"));
			}
		}
		series
	}

	#[test]
	fn a_gap_two_removed_series_could_fill_is_ambiguous() {
		let mut other = renamed(source(), 3, 10);
		other.episodes.truncate(2);

		let explanation = explained(&survivor(), &[source(), other]);

		assert_eq!(explanation.source, 2);
		assert_eq!(explanation.suppressed(), BTreeSet::from([13, 14]));
		assert_eq!(explanation.ambiguous, [11, 12]);
		assert_eq!(explanation.unplaced, [21, 22]);
	}

	#[test]
	fn a_source_whose_matches_are_all_contested_does_not_win() {
		// The first source claims three gaps, all of them also claimed by a third source; the
		// second claims one gap nobody else does.
		let mut contested = renamed(source(), 3, 10);
		contested.episodes.truncate(3);
		let mut rival = renamed(source(), 5, 30);
		rival.episodes.truncate(3);
		let mut clean = renamed(source(), 4, 20);
		clean.episodes.drain(..3);

		let explanation = explained(&survivor(), &[contested, clean, rival]);

		assert_eq!(explanation.source, 4);
		assert_eq!(explanation.suppressed(), BTreeSet::from([14]));
	}

	#[test]
	fn placeholders_are_not_titles() {
		assert_eq!(title_key("Episode 12"), None);
		assert_eq!(title_key("  TBA "), None);
		assert_eq!(title_key(""), None);
		assert_eq!(
			title_key("Part of the Plan"),
			Some("part of the plan".to_owned())
		);
	}
}
