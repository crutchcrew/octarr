//! A mapping the owner reviews: the files of a download, what the mapper proposes for each, the
//! episodes they may go to, and the check of what the owner sends back.
//!
//! A review is opened when the mapper is not sure enough to import on its own: a fuzzy title,
//! the order of the files, a guess, or a plan that leaves files out. The owner's mapping is held
//! to the rules the mapper keeps: an episode gets one file at most, no file goes over one as good
//! or better, and nothing is taken for a download whose files changed since the review opened.

use std::collections::{BTreeMap, BTreeSet};

use octarr_core::actions::Outcome;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use super::arr::{FileId, OfferedFile};
use super::handlers::{FileParams, Replacing};

/// The value of a file's choice that leaves it out.
pub const SKIP: &str = "skip";

/// One file of a review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewFile {
	/// The file's id inside the review.
	pub id: String,
	/// Its path inside the download.
	pub path: String,
	/// Its full path, as the arr sees it.
	pub full_path: String,
	/// Its size, in bytes.
	pub size: u64,
	/// How long it plays, from a read of its headers.
	pub duration_seconds: Option<u32>,
	/// How many audio tracks it has.
	pub audio_tracks: Option<u32>,
	/// The languages of its audio tracks.
	pub audio_languages: Vec<String>,
	/// The tier that placed it, 1 the strongest; 7 for a file nothing placed.
	pub tier: u8,
	/// Whether the placement is sure.
	pub confident: bool,
	/// The target the mapper proposes, when it proposes one.
	pub proposed: Option<String>,
	/// `sample`, `extra`, `truncated` or `multi-episode`.
	pub flags: Vec<String>,
	/// What the owner should look at.
	pub note: Option<String>,
	/// The quality the arr read, as it wrote it.
	pub quality: Option<Value>,
	/// The languages the arr read, as it wrote them.
	pub languages: Option<Value>,
	/// The group that released it.
	pub release_group: Option<String>,
}

/// An episode, or a group of episodes, a file may be mapped to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewTarget {
	/// The choice's value: the episodes' ids joined by `+`.
	pub value: String,
	/// The episodes.
	pub episodes: Vec<i64>,
	/// How it reads, such as `S01E02 · A Title`.
	pub label: String,
	/// The season it is listed under.
	pub group: String,
	/// Whether it replaces a worse file one of its episodes has.
	pub replaces: bool,
}

impl ReviewTarget {
	/// The value of a choice of `episodes`.
	#[must_use]
	pub fn value_of(episodes: &[i64]) -> String {
		episodes
			.iter()
			.map(ToString::to_string)
			.collect::<Vec<_>>()
			.join("+")
	}
}

/// What a review is opened with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewDraft {
	/// The arr instance.
	pub app: String,
	/// The series.
	pub series: i64,
	/// The download, by the id the arr's queue gives it.
	pub download: String,
	/// The release's title.
	pub release: String,
	pub files: Vec<ReviewFile>,
	pub targets: Vec<ReviewTarget>,
	/// What the arr offered when the review was opened: an answer to another set of files is
	/// refused.
	pub fingerprint: String,
	/// The file each episode a target may replace had when the review was opened, by the arr's
	/// ids: only that very file is ever replaced, never one that came since.
	#[serde(default)]
	pub existing: BTreeMap<i64, FileId>,
}

impl ReviewDraft {
	/// The review's id: the same download with the same files is the same review.
	#[must_use]
	pub fn id(&self) -> String {
		let digest = Sha256::digest(format!(
			"{}\0{}\0{}",
			self.app, self.download, self.fingerprint
		));

		hex(digest.get(..12).unwrap_or_default())
	}

	/// The draft as the arr is now, `episodes` each episode's file: an episode whose file is gone,
	/// or is another than the review found, has none the review replaces, and a choice left with
	/// none to replace no longer says it replaces one.
	#[must_use]
	pub fn refreshed(&self, episodes: &BTreeMap<i64, Option<FileId>>) -> Self {
		let mut draft = self.clone();

		draft
			.existing
			.retain(|episode, file| episodes.get(episode) == Some(&Some(*file)));

		for target in &mut draft.targets {
			target.replaces = target.replaces
				&& target
					.episodes
					.iter()
					.any(|episode| draft.existing.contains_key(episode));
		}
		draft
	}
}

/// Where a review stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-mapping.ts"))]
pub enum ReviewStatus {
	/// Waiting for the owner.
	Open,
	/// The owner approved a mapping; the import runs through the decision.
	Approved,
	/// Nothing more to do.
	Closed,
}

impl ReviewStatus {
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Open => "open",
			Self::Approved => "approved",
			Self::Closed => "closed",
		}
	}

	#[must_use]
	pub fn parse(text: &str) -> Option<Self> {
		[Self::Open, Self::Approved, Self::Closed]
			.into_iter()
			.find(|status| status.as_str() == text)
	}
}

/// A review as it is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Review {
	pub id: String,
	/// The decision in the inbox that runs the import.
	pub decision: Option<String>,
	pub status: ReviewStatus,
	pub draft: ReviewDraft,
	/// The mapping the owner approved.
	pub approved: Option<Vec<FileParams>>,
	pub created_at: i64,
}

/// The fingerprint of what the arr offers for a download.
#[must_use]
pub fn fingerprint(files: &[OfferedFile]) -> String {
	let mut sorted = files.to_vec();
	sorted.sort();
	let mut hasher = Sha256::new();

	for file in &sorted {
		hasher.update(file.path.as_bytes());
		hasher.update([0]);
		hasher.update(file.size.to_be_bytes());
	}

	hex(&hasher.finalize())
}

/// `bytes` in lower-case hex.
pub(super) fn hex(bytes: &[u8]) -> String {
	use std::fmt::Write as _;

	bytes.iter().fold(String::new(), |mut out, byte| {
		let _ = write!(out, "{byte:02x}");
		out
	})
}

/// The owner's mapping, as the review page sends it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Submission {
	/// The fingerprint the page was drawn from.
	pub fingerprint: String,
	/// Each file's choice, by the file's id: a target's value, or [`SKIP`]. A file left out is
	/// skipped.
	pub mapping: BTreeMap<String, String>,
}

/// What is wrong with a mapping the owner sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-mapping.ts"))]
pub struct Problem {
	/// `not_open`, `stale`, `unknown_file`, `unknown_target`, `duplicate`, `overwrite`,
	/// `gone`, `nothing_mapped`, `not_answered` or `asked_again`.
	pub kind: String,
	/// The file it is about.
	pub file: Option<String>,
	/// The episode it is about.
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub episode: Option<i64>,
	/// In a sentence.
	pub message: String,
}

impl Problem {
	pub(crate) fn new(kind: &str, message: impl Into<String>) -> Self {
		Self {
			kind: kind.to_owned(),
			file: None,
			episode: None,
			message: message.into(),
		}
	}

	fn file(mut self, file: &str) -> Self {
		self.file = Some(file.to_owned());
		self
	}

	fn episode(mut self, episode: i64) -> Self {
		self.episode = Some(episode);
		self
	}
}

/// Checks the owner's mapping against the review and against the arr as it is now: `offered`
/// is what it offers for the download, `episodes` each episode's file. The files to import, or
/// every problem found.
///
/// # Errors
///
/// Every [`Problem`] of the mapping; nothing is imported while there is one.
pub fn validate(
	review: &Review,
	submission: &Submission,
	offered: &[OfferedFile],
	episodes: &BTreeMap<i64, Option<FileId>>,
) -> Result<Vec<FileParams>, Vec<Problem>> {
	// A file gone since the review opened is not one the import replaces: the episode has none
	let draft = &review.draft.refreshed(episodes);

	// An approved review takes its own mapping again, so a page that failed halfway can retry
	if review.status == ReviewStatus::Closed {
		return Err(vec![Problem::new(
			"not_open",
			"The review was answered already.",
		)]);
	}

	if submission.fingerprint != draft.fingerprint || fingerprint(offered) != draft.fingerprint {
		return Err(vec![Problem::new(
			"stale",
			"The download's files changed since the review was opened: load it again.",
		)]);
	}

	let files: BTreeMap<&str, &ReviewFile> = draft
		.files
		.iter()
		.map(|file| (file.id.as_str(), file))
		.collect();
	let targets: BTreeMap<&str, &ReviewTarget> = draft
		.targets
		.iter()
		.map(|target| (target.value.as_str(), target))
		.collect();
	let mut problems = Vec::new();
	let mut chosen: Vec<(&ReviewFile, &ReviewTarget)> = Vec::new();

	for (id, value) in &submission.mapping {
		let Some(file) = files.get(id.as_str()) else {
			problems.push(Problem::new("unknown_file", "The review has no such file.").file(id));
			continue;
		};

		if value == SKIP {
			continue;
		}

		match targets.get(value.as_str()) {
			Some(target) => chosen.push((file, target)),
			None => problems.push(
				Problem::new("unknown_target", "The review offers no such episode.").file(id),
			),
		}
	}

	let mut claimed: BTreeMap<i64, &str> = BTreeMap::new();
	let mut reported = BTreeSet::new();

	for (file, target) in &chosen {
		for episode in &target.episodes {
			if let Some(first) = claimed.insert(*episode, &file.id)
				&& reported.insert(*episode)
			{
				problems.push(
					Problem::new(
						"duplicate",
						format!(
							"Two files are mapped to one episode: {first} and {}.",
							file.id
						),
					)
					.file(&file.id)
					.episode(*episode),
				);
			}

			match episodes.get(episode) {
				None => problems.push(
					Problem::new("gone", "The episode is not in the series any more.")
						.file(&file.id)
						.episode(*episode),
				),
				Some(Some(now)) if !target.replaces || draft.existing.get(episode) != Some(now) => {
					problems.push(
						Problem::new(
							"overwrite",
							"The episode has a file the review did not plan to replace: it stays.",
						)
						.file(&file.id)
						.episode(*episode),
					);
				}
				Some(_) => {}
			}
		}
	}

	if chosen.is_empty() && problems.is_empty() {
		problems.push(Problem::new(
			"nothing_mapped",
			"No file is mapped to an episode.",
		));
	}

	if !problems.is_empty() {
		return Err(problems);
	}

	Ok(chosen
		.into_iter()
		.map(|(file, target)| FileParams {
			path: file.full_path.clone(),
			episodes: target.episodes.clone(),
			quality: file.quality.clone(),
			languages: file.languages.clone(),
			release_group: file.release_group.clone(),
			replaces: target.replaces,
			replacing: replacing_of(draft, &target.episodes),
		})
		.collect())
}

/// The files a mapping to `episodes` replaces: each one's file as the review found it.
#[must_use]
pub fn replacing_of(draft: &ReviewDraft, episodes: &[i64]) -> Vec<Replacing> {
	episodes
		.iter()
		.filter_map(|episode| {
			draft.existing.get(episode).map(|file| Replacing {
				episode: *episode,
				file: *file,
			})
		})
		.collect()
}

/// One file, as the review page shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-mapping.ts"))]
pub struct MappingFileView {
	pub id: String,
	pub path: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub size: u64,
	pub duration_seconds: Option<u32>,
	pub audio_tracks: Option<u32>,
	pub audio_languages: Vec<String>,
	pub tier: u8,
	pub confident: bool,
	pub proposed: Option<String>,
	pub flags: Vec<String>,
	pub note: Option<String>,
}

/// One target, as the review page shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-mapping.ts"))]
pub struct MappingTargetView {
	pub value: String,
	pub label: String,
	pub group: String,
	/// The episodes' ids, for a target of more than one.
	pub episodes: Vec<String>,
	pub replaces: bool,
}

/// `GET /api/v1/healer/mapping/{id}`: one review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-mapping.ts"))]
pub struct MappingView {
	pub id: String,
	/// The decision in the inbox that runs the import once a mapping is approved.
	pub decision_id: Option<String>,
	pub status: ReviewStatus,
	pub release: String,
	pub fingerprint: String,
	pub files: Vec<MappingFileView>,
	pub targets: Vec<MappingTargetView>,
	/// The files whose proposals share an episode.
	pub conflicts: Vec<String>,
	/// Whether the page offers the mapping to approve: an open review, or one approved whose
	/// decision still waits because answering it did not go through.
	pub answerable: bool,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub created_at: i64,
}

/// `POST /api/v1/healer/mapping/{id}`: what became of a mapping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-mapping.ts"))]
pub struct MappingAnswer {
	/// Whether the mapping was taken.
	pub approved: bool,
	/// The decision to answer to run the import.
	pub decision_id: Option<String>,
	/// What is wrong with it, when it was not taken.
	pub problems: Vec<Problem>,
	/// What became of the import its decision ran, once approved.
	pub outcome: Option<Outcome>,
}

impl MappingView {
	/// The page's view of `review`, offered to approve while `answerable`.
	#[must_use]
	pub fn of(review: &Review, answerable: bool) -> Self {
		let draft = &review.draft;
		let episodes_of: BTreeMap<&str, &[i64]> = draft
			.targets
			.iter()
			.map(|target| (target.value.as_str(), target.episodes.as_slice()))
			.collect();
		let mut owners: BTreeMap<i64, Vec<&str>> = BTreeMap::new();

		for file in &draft.files {
			let proposed = file
				.proposed
				.as_deref()
				.and_then(|value| episodes_of.get(value));

			for episode in proposed.into_iter().flat_map(|episodes| episodes.iter()) {
				owners.entry(*episode).or_default().push(&file.id);
			}
		}

		let conflicts: BTreeSet<String> = owners
			.values()
			.filter(|files| files.len() > 1)
			.flatten()
			.map(|file| (*file).to_owned())
			.collect();

		Self {
			answerable,
			id: review.id.clone(),
			decision_id: review.decision.clone(),
			status: review.status,
			release: draft.release.clone(),
			fingerprint: draft.fingerprint.clone(),
			files: draft
				.files
				.iter()
				.map(|file| MappingFileView {
					id: file.id.clone(),
					path: file.path.clone(),
					size: file.size,
					duration_seconds: file.duration_seconds,
					audio_tracks: file.audio_tracks,
					audio_languages: file.audio_languages.clone(),
					tier: file.tier,
					confident: file.confident,
					proposed: file.proposed.clone(),
					flags: file.flags.clone(),
					note: file.note.clone(),
				})
				.collect(),
			targets: draft
				.targets
				.iter()
				.map(|target| MappingTargetView {
					value: target.value.clone(),
					label: target.label.clone(),
					group: target.group.clone(),
					episodes: if target.episodes.len() > 1 {
						target.episodes.iter().map(ToString::to_string).collect()
					} else {
						Vec::new()
					},
					replaces: target.replaces,
				})
				.collect(),
			conflicts: conflicts.into_iter().collect(),
			created_at: review.created_at,
		}
	}
}
