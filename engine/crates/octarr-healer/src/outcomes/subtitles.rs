//! Subtitles and the audit of each new file, and the event the import hooks receive.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;

use super::model::{extension, file_name, stem};
use crate::cause::Cause;
use crate::diagnose::ActionClass;
use crate::media::{Language, LanguageCode, LanguageSource};
use crate::state::{ItemKey, Timestamp};

/// An audio track, as the arr's media info and the media server's stream list report it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioTrack {
	/// `None` when the track carries no language, or `und`.
	pub language: Option<LanguageCode>,
	pub default: bool,
	pub channels: u8,
}

/// A subtitle track inside the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubtitleTrack {
	pub language: Option<LanguageCode>,
	/// A text track can be extracted to a sidecar; a picture track (such as PGS or `VobSub`)
	/// cannot, though a player still shows it.
	pub text: bool,
	pub forced: bool,
}

/// A file just imported, with what is known about its tracks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedFile {
	pub item: ItemKey,
	pub path: String,
	pub imported_at: Timestamp,
	/// Audio tracks in the file's order.
	pub audio: Vec<AudioTrack>,
	pub subtitles: Vec<SubtitleTrack>,
	/// The names of the files beside it.
	pub neighbours: Vec<String>,
	pub runtime: Option<Duration>,
	/// The runtime the metadata gives the title.
	pub expected_runtime: Option<Duration>,
	/// The title's original language, when the metadata names one.
	pub original_language: Option<LanguageCode>,
}

/// The subtitle languages a file has to have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubtitleRequirement {
	/// At least one of these.
	AnyOf(Vec<LanguageCode>),
	/// Every one of these.
	AllOf(Vec<LanguageCode>),
}

/// The limits of the subtitle rule and of the audit of a new file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitlePolicy {
	pub requirement: SubtitleRequirement,
	/// The language the household reads: a foreign first track needs subtitles in it.
	pub home_language: LanguageCode,
	/// How long after import missing subtitles are reported.
	pub report_after: Duration,
	/// How long after import the audit has to have run.
	pub file_check_within: Duration,
	/// A runtime below this share of the expected one, in percent, is short.
	pub short_runtime_percent: u8,
	/// Whether files the arr deletes go to its bin first, so they can be got back.
	pub recycle_bin: bool,
	/// Whether an embedded text stream counts, or only a sidecar does. A player that
	/// cannot read the file's own tracks needs the sidecar.
	pub count_text_tracks: bool,
}

impl SubtitlePolicy {
	/// The default limits for a requirement and a home language.
	#[must_use]
	pub const fn new(requirement: SubtitleRequirement, home_language: LanguageCode) -> Self {
		Self {
			requirement,
			home_language,
			report_after: Duration::from_hours(24),
			file_check_within: Duration::from_mins(30),
			short_runtime_percent: 85,
			recycle_bin: false,
			count_text_tracks: true,
		}
	}
}

/// What the subtitle manager says about the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubtitleManager {
	Unknown,
	/// Listed as wanted, with no search on record.
	Wanted,
	/// Searched at this time with no result.
	Searched {
		at: Timestamp,
	},
}

/// Whether subtitle extraction has run for the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Extraction {
	NotRun,
	Ran { at: Timestamp },
}

/// Where a language's subtitles come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Coverage {
	Sidecar {
		language: LanguageCode,
		name: String,
	},
	Track {
		language: LanguageCode,
	},
}

/// What to do about one missing language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubtitleAction {
	/// The file embeds a text stream in the language and no extraction has happened since this
	/// import: post it to the import hooks so it is extracted now.
	RunHook { path: String },
	/// Nothing to extract, or extraction ran and left nothing: ask the subtitle manager to
	/// search.
	Search { item: ItemKey },
	/// Searched since the import; wait for the result.
	Wait,
}

/// The work for one missing language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageWork {
	pub language: LanguageCode,
	pub action: SubtitleAction,
}

/// The subtitle rule for one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubtitleVerdict {
	Covered(Vec<Coverage>),
	Missing {
		/// One entry per missing language, each with its own next step.
		work: Vec<LanguageWork>,
		/// Past the report time: the owner hears about it.
		overdue: bool,
	},
}

impl SubtitleVerdict {
	#[must_use]
	pub const fn cause(&self) -> Option<Cause> {
		match self {
			Self::Covered(_) => None,
			Self::Missing { .. } => Some(Cause::NoSubtitles),
		}
	}

	#[must_use]
	pub const fn class(&self) -> Option<ActionClass> {
		match self {
			Self::Covered(_) => None,
			Self::Missing { overdue: true, .. } => Some(ActionClass::A0),
			Self::Missing { .. } => Some(ActionClass::A1),
		}
	}
}

/// Checks the subtitle rule for one file: a sidecar named after the file or an embedded text
/// stream, in the required languages. Each missing language gets its own next step, so a
/// language that can be extracted never keeps another from reaching the subtitle manager.
#[must_use]
pub fn subtitle_coverage(
	file: &ImportedFile,
	manager: SubtitleManager,
	extraction: Extraction,
	policy: &SubtitlePolicy,
	now: Timestamp,
) -> SubtitleVerdict {
	let coverage: Vec<Coverage> = covered(file)
		.into_iter()
		.filter(|coverage| policy.count_text_tracks || matches!(coverage, Coverage::Sidecar { .. }))
		.collect();
	let languages: Vec<LanguageCode> = coverage.iter().map(Coverage::language).collect();
	let missing: Vec<LanguageCode> = match &policy.requirement {
		SubtitleRequirement::AnyOf(wanted) => {
			if wanted.iter().any(|language| languages.contains(language)) {
				Vec::new()
			} else {
				wanted.clone()
			}
		}
		SubtitleRequirement::AllOf(wanted) => wanted
			.iter()
			.filter(|language| !languages.contains(language))
			.copied()
			.collect(),
	};
	if missing.is_empty() {
		return SubtitleVerdict::Covered(coverage);
	}

	let extracted = matches!(extraction, Extraction::Ran { at } if at >= file.imported_at);
	let searched = matches!(manager, SubtitleManager::Searched { at } if at >= file.imported_at);
	let work = missing
		.into_iter()
		.map(|language| {
			let extractable = file
				.subtitles
				.iter()
				.any(|track| track.text && track.language == Some(language));
			let action = if extractable && !extracted {
				SubtitleAction::RunHook {
					path: file.path.clone(),
				}
			} else if searched {
				SubtitleAction::Wait
			} else {
				SubtitleAction::Search { item: file.item }
			};
			LanguageWork { language, action }
		})
		.collect();
	SubtitleVerdict::Missing {
		work,
		overdue: now >= file.imported_at.saturating_add(policy.report_after),
	}
}

impl Coverage {
	fn language(&self) -> LanguageCode {
		match self {
			Self::Sidecar { language, .. } | Self::Track { language } => *language,
		}
	}
}

fn sidecars(file: &ImportedFile) -> impl Iterator<Item = Coverage> + '_ {
	let video = stem(file_name(&file.path));
	file.neighbours.iter().filter_map(move |name| {
		let rest = name.strip_prefix(video)?.strip_prefix('.')?;
		if !super::jellyfin::is_sidecar(name) {
			return None;
		}
		let language = sidecar_language(stem(rest))?;
		Some(Coverage::Sidecar {
			language,
			name: name.clone(),
		})
	})
}

fn covered(file: &ImportedFile) -> Vec<Coverage> {
	let tracks = file
		.subtitles
		.iter()
		.filter(|track| track.text)
		.filter_map(|track| track.language)
		.map(|language| Coverage::Track { language });
	sidecars(file).chain(tracks).collect()
}

/// Whether a player can show subtitles in the language: a sidecar, or any embedded track,
/// text or picture.
fn playable_subtitles(file: &ImportedFile, language: LanguageCode) -> bool {
	sidecars(file).any(|coverage| coverage.language() == language)
		|| file
			.subtitles
			.iter()
			.any(|track| track.language == Some(language))
}

/// The language a sidecar's tags name, as in `en`, `en.forced` or `eng.sdh`.
fn sidecar_language(tags: &str) -> Option<LanguageCode> {
	tags.split('.')
		.filter(|tag| {
			!matches!(
				tag.to_ascii_lowercase().as_str(),
				"forced" | "sdh" | "cc" | "hi" | "default" | "full" | "signs"
			)
		})
		.find_map(|tag| {
			(2..=3)
				.contains(&tag.len())
				.then(|| Language::new(tag, LanguageSource::Bcp47).code)
				.flatten()
		})
		.filter(|code| *code != LanguageCode::UNDETERMINED)
}

/// What the audit of a new file found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileFlag {
	/// Every audio track is tagged, and none is in the original language.
	OriginalAudioAbsent { original: LanguageCode },
	/// The track that plays first is foreign, and no subtitles in the home language exist.
	ForeignFirstWithoutHomeSubtitles { first: LanguageCode },
	RuntimeShort {
		runtime: Duration,
		expected: Duration,
	},
	/// The track that plays first has no language, or the file has no audio: what plays
	/// cannot be confirmed.
	EffectiveAudioUnknown,
	/// Some tracks are untagged and none of the tagged ones is original: the original language
	/// cannot be confirmed.
	OriginalAudioUnconfirmed,
}

/// The audit of one new file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileCheck {
	pub flags: Vec<FileFlag>,
	/// The time by which the check has to have run.
	pub due_by: Timestamp,
}

impl FileCheck {
	#[must_use]
	pub fn passed(&self) -> bool {
		self.flags.is_empty()
	}

	#[must_use]
	pub const fn cause(&self) -> Cause {
		Cause::UnverifiedFile
	}

	/// Replacing a dub-only file deletes a file: automatic only when the arr keeps deleted
	/// files in a bin. The rest is reported and marks the item for an upgrade.
	#[must_use]
	pub fn class(&self, policy: &SubtitlePolicy) -> ActionClass {
		let original_absent = self
			.flags
			.iter()
			.any(|flag| matches!(flag, FileFlag::OriginalAudioAbsent { .. }));
		match (original_absent, policy.recycle_bin) {
			(true, true) => ActionClass::A2,
			(true, false) => ActionClass::A3,
			(false, _) => ActionClass::A0,
		}
	}
}

/// Checks a just-imported file's audio, its subtitles for a foreign first track, and its
/// runtime.
///
/// The track that plays first is the default one, or the first when none is marked. Its
/// language has to be known: an untagged first track is reported however the later tracks
/// are tagged.
#[must_use]
pub fn check_file(file: &ImportedFile, policy: &SubtitlePolicy) -> FileCheck {
	let mut flags = Vec::new();

	let effective = file
		.audio
		.iter()
		.find(|track| track.default)
		.or_else(|| file.audio.first())
		.and_then(|track| track.language);
	if effective.is_none() {
		flags.push(FileFlag::EffectiveAudioUnknown);
	}

	if let Some(original) = file.original_language {
		let present = file
			.audio
			.iter()
			.any(|track| track.language == Some(original));
		let tagged = file.audio.iter().all(|track| track.language.is_some());
		if !present && tagged && !file.audio.is_empty() {
			flags.push(FileFlag::OriginalAudioAbsent { original });
		} else if !present && !file.audio.is_empty() {
			flags.push(FileFlag::OriginalAudioUnconfirmed);
		}
	}

	if let Some(first) = effective
		&& first != policy.home_language
		&& !playable_subtitles(file, policy.home_language)
	{
		flags.push(FileFlag::ForeignFirstWithoutHomeSubtitles { first });
	}

	if let (Some(runtime), Some(expected)) = (file.runtime, file.expected_runtime)
		&& u128::from(runtime.as_secs()) * 100
			< u128::from(expected.as_secs()) * u128::from(policy.short_runtime_percent)
	{
		flags.push(FileFlag::RuntimeShort { runtime, expected });
	}

	FileCheck {
		flags,
		due_by: file.imported_at.saturating_add(policy.file_check_within),
	}
}

/// The longest path an import hook event carries.
pub const MAX_HOOK_PATH_BYTES: usize = 1024;

/// What happened to the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HookKind {
	Imported,
	Upgraded,
}

/// The title the file belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum HookItem {
	Episode { series: u64, episode: u64 },
	Movie { movie: u64 },
}

/// The event posted to the import hooks after each import.
///
/// It carries the path, the title and the time, and nothing else: no address, no key and no
/// name from the outside, so it is safe to post to any internal listener.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImportHookEvent {
	pub version: u8,
	pub event: HookKind,
	pub path: String,
	pub item: HookItem,
	/// Seconds since the Unix epoch.
	pub at: i64,
}

/// Why a path cannot go into an import hook event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookError {
	Empty,
	TooLong,
	NotAbsolute,
	/// A `..` segment.
	ParentSegment,
	ControlCharacter,
	/// It looks like an address, which could carry credentials.
	NotAPath,
}

impl fmt::Display for HookError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(match self {
			Self::Empty => "the path is empty",
			Self::TooLong => "the path is too long",
			Self::NotAbsolute => "the path is not absolute",
			Self::ParentSegment => "the path climbs out of its folder",
			Self::ControlCharacter => "the path holds a control character",
			Self::NotAPath => "the value is an address, not a path",
		})
	}
}

impl std::error::Error for HookError {}

/// The import hook event for a new or upgraded file.
///
/// This checks the path's form only. Before the event is sent, the caller confirms where the
/// path really leads with [`verify_hook_path_under_root`].
pub fn import_hook_event(
	item: ItemKey,
	path: &str,
	upgraded: bool,
	at: Timestamp,
) -> Result<ImportHookEvent, HookError> {
	if path.is_empty() {
		return Err(HookError::Empty);
	}
	if path.len() > MAX_HOOK_PATH_BYTES {
		return Err(HookError::TooLong);
	}
	if path.chars().any(char::is_control) {
		return Err(HookError::ControlCharacter);
	}
	if path.contains("://") || path.contains('?') || path.contains('@') && path.contains(':') {
		return Err(HookError::NotAPath);
	}
	if !path.starts_with('/') {
		return Err(HookError::NotAbsolute);
	}
	if path.split('/').any(|segment| segment == "..") {
		return Err(HookError::ParentSegment);
	}

	Ok(ImportHookEvent {
		version: 1,
		event: if upgraded {
			HookKind::Upgraded
		} else {
			HookKind::Imported
		},
		path: path.to_owned(),
		item: match item {
			ItemKey::Episode { series, episode } => HookItem::Episode { series, episode },
			ItemKey::Movie { movie } => HookItem::Movie { movie },
		},
		at: at.as_unix_seconds(),
	})
}

/// Why a hook's path fails the check on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookPathError {
	/// The media root cannot be resolved.
	RootUnreadable,
	/// Nothing is at the path, or it cannot be resolved.
	Unresolvable,
	/// Once every link is followed, the path is outside the media root.
	OutsideRoot,
	NotAFile,
}

impl fmt::Display for HookPathError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(match self {
			Self::RootUnreadable => "the media root cannot be resolved",
			Self::Unresolvable => "the path cannot be resolved",
			Self::OutsideRoot => "the path leads outside the media root",
			Self::NotAFile => "the path is not a file",
		})
	}
}

impl std::error::Error for HookPathError {}

/// Confirms on disk that a hook's path leads to a file inside the media root, with every
/// symlink followed, and gives the resolved path to send on.
///
/// This is the one function in the module that reads the disk: it belongs at the boundary,
/// right before the event is dispatched. The comparison is by whole path components, so a
/// sibling folder whose name starts with the root's name is outside it.
pub fn verify_hook_path_under_root(
	root: &Path,
	event: &ImportHookEvent,
) -> Result<PathBuf, HookPathError> {
	let root = std::fs::canonicalize(root).map_err(|_| HookPathError::RootUnreadable)?;
	let path = std::fs::canonicalize(&event.path).map_err(|_| HookPathError::Unresolvable)?;
	if !path.starts_with(&root) {
		return Err(HookPathError::OutsideRoot);
	}
	let metadata = std::fs::metadata(&path).map_err(|_| HookPathError::Unresolvable)?;
	if !metadata.is_file() {
		return Err(HookPathError::NotAFile);
	}
	Ok(path)
}

/// Whether a file name is one the subtitle extraction reads: a video container.
#[must_use]
pub fn extractable(name: &str) -> bool {
	matches!(extension(name).as_str(), "mkv" | "mp4" | "m4v")
}

#[cfg(test)]
mod tests {
	use super::*;

	const T0: Timestamp = Timestamp::from_unix_seconds(1_900_000_000);

	fn code(letters: &str) -> LanguageCode {
		LanguageCode::new(letters).unwrap_or(LanguageCode::UNDETERMINED)
	}

	fn policy() -> SubtitlePolicy {
		SubtitlePolicy::new(
			SubtitleRequirement::AnyOf(vec![code("eng"), code("rus")]),
			code("eng"),
		)
	}

	fn audio(letters: Option<&str>, default: bool) -> AudioTrack {
		AudioTrack {
			language: letters.map(code),
			default,
			channels: 6,
		}
	}

	fn track(letters: &str, text: bool) -> SubtitleTrack {
		SubtitleTrack {
			language: Some(code(letters)),
			text,
			forced: false,
		}
	}

	fn imported() -> ImportedFile {
		ImportedFile {
			item: ItemKey::Episode {
				series: 9,
				episode: 90,
			},
			path: "/arr/tv/Harbour Clock/Season 02/Harbour Clock - S02E04.mkv".to_owned(),
			imported_at: T0,
			audio: vec![audio(Some("jpn"), true)],
			subtitles: Vec::new(),
			neighbours: vec!["Harbour Clock - S02E04.mkv".to_owned()],
			runtime: Some(Duration::from_mins(24)),
			expected_runtime: Some(Duration::from_mins(24)),
			original_language: Some(code("jpn")),
		}
	}

	fn coverage(file: &ImportedFile, manager: SubtitleManager) -> SubtitleVerdict {
		subtitle_coverage(file, manager, Extraction::NotRun, &policy(), T0)
	}

	#[test]
	fn a_sidecar_or_a_text_track_covers_the_rule() {
		let mut sidecar = imported();
		sidecar
			.neighbours
			.push("Harbour Clock - S02E04.ru.forced.srt".to_owned());
		let mut text = imported();
		text.subtitles.push(track("eng", true));

		assert_eq!(
			coverage(&sidecar, SubtitleManager::Unknown),
			SubtitleVerdict::Covered(vec![Coverage::Sidecar {
				language: code("rus"),
				name: "Harbour Clock - S02E04.ru.forced.srt".to_owned(),
			}])
		);
		assert!(matches!(
			coverage(&text, SubtitleManager::Unknown),
			SubtitleVerdict::Covered(_)
		));
	}

	#[test]
	fn a_picture_track_is_searched_for_and_a_sidecar_of_another_file_does_not_count() {
		let mut picture = imported();
		picture.subtitles.push(track("eng", false));
		let mut sidecar_of_another = imported();
		sidecar_of_another
			.neighbours
			.push("Harbour Clock - S02E05.en.srt".to_owned());

		let verdict = coverage(&picture, SubtitleManager::Wanted);

		assert_eq!(
			verdict,
			SubtitleVerdict::Missing {
				work: [code("eng"), code("rus")]
					.map(|language| LanguageWork {
						language,
						action: SubtitleAction::Search { item: picture.item },
					})
					.to_vec(),
				overdue: false,
			}
		);
		assert_eq!(verdict.cause().map(Cause::id), Some("F-L7"));
		assert_eq!(verdict.class(), Some(ActionClass::A1));
		assert!(matches!(
			coverage(&sidecar_of_another, SubtitleManager::Unknown),
			SubtitleVerdict::Missing { .. }
		));
	}

	#[test]
	fn each_missing_language_gets_its_own_work() {
		let mut file = imported();
		file.subtitles.push(track("eng", true));
		let mut sidecars_only = SubtitlePolicy::new(
			SubtitleRequirement::AllOf(vec![code("eng"), code("rus")]),
			code("eng"),
		);
		sidecars_only.count_text_tracks = false;

		let fresh = subtitle_coverage(
			&file,
			SubtitleManager::Wanted,
			Extraction::NotRun,
			&sidecars_only,
			T0,
		);
		let extracted = subtitle_coverage(
			&file,
			SubtitleManager::Wanted,
			Extraction::Ran { at: T0 },
			&sidecars_only,
			T0,
		);

		assert_eq!(
			fresh,
			SubtitleVerdict::Missing {
				work: vec![
					LanguageWork {
						language: code("eng"),
						action: SubtitleAction::RunHook {
							path: file.path.clone()
						},
					},
					LanguageWork {
						language: code("rus"),
						action: SubtitleAction::Search { item: file.item },
					},
				],
				overdue: false,
			}
		);
		assert!(matches!(
			extracted,
			SubtitleVerdict::Missing { ref work, .. } if work.iter().all(|work| matches!(work.action, SubtitleAction::Search { .. }))
		));
	}

	#[test]
	fn an_extraction_before_this_import_does_not_count() {
		let mut file = imported();
		file.subtitles.push(track("eng", true));
		let mut sidecars_only = policy();
		sidecars_only.count_text_tracks = false;
		let earlier = T0.saturating_sub(Duration::from_hours(1));

		let verdict = subtitle_coverage(
			&file,
			SubtitleManager::Searched { at: earlier },
			Extraction::Ran { at: earlier },
			&sidecars_only,
			T0,
		);

		assert!(matches!(
			verdict,
			SubtitleVerdict::Missing { ref work, .. }
				if work[0].action == SubtitleAction::RunHook { path: file.path.clone() }
				&& work[1].action == SubtitleAction::Search { item: file.item }
		));
	}

	#[test]
	fn a_search_since_the_import_waits_and_is_overdue_a_day_on() {
		let file = imported();

		let verdict = subtitle_coverage(
			&file,
			SubtitleManager::Searched { at: T0 },
			Extraction::NotRun,
			&policy(),
			T0.saturating_add(Duration::from_hours(24)),
		);

		assert!(matches!(
			verdict,
			SubtitleVerdict::Missing { ref work, overdue: true }
				if work.iter().all(|work| work.action == SubtitleAction::Wait)
		));
		assert_eq!(verdict.class(), Some(ActionClass::A0));
	}

	#[test]
	fn every_language_counts_under_all_of() {
		let mut file = imported();
		file.neighbours
			.push("Harbour Clock - S02E04.en.srt".to_owned());
		let policy = SubtitlePolicy::new(
			SubtitleRequirement::AllOf(vec![code("eng"), code("rus")]),
			code("eng"),
		);

		assert!(matches!(
			subtitle_coverage(&file, SubtitleManager::Unknown, Extraction::NotRun, &policy, T0),
			SubtitleVerdict::Missing { work, .. } if work.len() == 1 && work[0].language == code("rus")
		));
	}

	#[test]
	fn a_foreign_first_track_without_home_subtitles_is_flagged_in_time() {
		let mut file = imported();
		file.original_language = Some(code("eng"));
		file.audio = vec![audio(Some("fra"), true), audio(Some("eng"), false)];

		let check = check_file(&file, &policy());

		assert_eq!(
			check.flags,
			[FileFlag::ForeignFirstWithoutHomeSubtitles { first: code("fra") }]
		);
		assert_eq!(check.due_by, T0.saturating_add(Duration::from_mins(30)));
		assert_eq!(check.cause().id(), "F-L10");
		assert_eq!(check.class(&policy()), ActionClass::A0);

		file.neighbours
			.push("Harbour Clock - S02E04.en.srt".to_owned());
		assert!(check_file(&file, &policy()).passed());
	}

	#[test]
	fn a_picture_track_in_the_home_language_is_enough_to_watch() {
		let mut file = imported();
		file.subtitles.push(track("eng", false));

		assert!(check_file(&file, &policy()).passed());
	}

	#[test]
	fn a_dub_only_file_needs_the_owner_without_a_bin() {
		let mut file = imported();
		file.audio = vec![audio(Some("rus"), true)];
		file.neighbours
			.push("Harbour Clock - S02E04.en.srt".to_owned());
		let mut with_bin = policy();
		with_bin.recycle_bin = true;

		let check = check_file(&file, &policy());

		assert_eq!(
			check.flags,
			[FileFlag::OriginalAudioAbsent {
				original: code("jpn")
			}]
		);
		assert_eq!(check.class(&policy()), ActionClass::A3);
		assert_eq!(check.class(&with_bin), ActionClass::A2);
	}

	#[test]
	fn an_untagged_track_that_plays_first_is_unknown() {
		let mut later_original = imported();
		later_original.audio = vec![audio(None, true), audio(Some("jpn"), false)];
		later_original.subtitles.push(track("eng", true));
		let mut no_original = imported();
		no_original.original_language = None;
		no_original.audio = vec![audio(None, false)];
		let mut silent = imported();
		silent.audio.clear();
		silent.original_language = None;

		assert_eq!(
			check_file(&later_original, &policy()).flags,
			[FileFlag::EffectiveAudioUnknown]
		);
		assert_eq!(
			check_file(&no_original, &policy()).flags,
			[FileFlag::EffectiveAudioUnknown]
		);
		assert_eq!(
			check_file(&silent, &policy()).flags,
			[FileFlag::EffectiveAudioUnknown]
		);
	}

	#[test]
	fn an_untagged_mix_cannot_confirm_the_original_and_a_short_file_is_flagged() {
		let mut file = imported();
		file.audio = vec![audio(Some("eng"), true), audio(None, false)];
		file.runtime = Some(Duration::from_mins(12));

		let check = check_file(&file, &policy());

		assert_eq!(
			check.flags,
			[
				FileFlag::OriginalAudioUnconfirmed,
				FileFlag::RuntimeShort {
					runtime: Duration::from_mins(12),
					expected: Duration::from_mins(24)
				}
			]
		);
	}

	#[test]
	fn huge_runtimes_compare_without_overflow() {
		let mut file = imported();
		file.runtime = Some(Duration::from_secs(u64::MAX - 1));
		file.expected_runtime = Some(Duration::from_secs(u64::MAX));
		let mut short = file.clone();
		short.runtime = Some(Duration::from_secs(u64::MAX / 2));

		let short_flag = |flag: &FileFlag| matches!(flag, FileFlag::RuntimeShort { .. });

		assert!(!check_file(&file, &policy()).flags.iter().any(short_flag));
		assert!(check_file(&short, &policy()).flags.iter().any(short_flag));
	}

	#[test]
	fn the_hook_event_is_small_and_plain() {
		let event = import_hook_event(
			ItemKey::Movie { movie: 3 },
			"/arr/films/Tin Lantern (2030)/Tin Lantern (2030).mkv",
			true,
			T0,
		);

		let Ok(event) = event else {
			panic!("a plain path is accepted");
		};
		let json = serde_json::to_value(&event).unwrap_or_default();
		assert_eq!(
			json,
			serde_json::json!({
				"version": 1,
				"event": "upgraded",
				"path": "/arr/films/Tin Lantern (2030)/Tin Lantern (2030).mkv",
				"item": { "kind": "movie", "movie": 3 },
				"at": 1_900_000_000,
			})
		);
		assert!(extractable(&event.path));
	}

	#[test]
	fn the_hook_refuses_what_is_not_a_plain_path() {
		let item = ItemKey::Movie { movie: 3 };
		let long = format!("/{}", "a".repeat(MAX_HOOK_PATH_BYTES));

		for (path, error) in [
			("", HookError::Empty),
			(long.as_str(), HookError::TooLong),
			("relative/x.mkv", HookError::NotAbsolute),
			("/a/../etc/x.mkv", HookError::ParentSegment),
			("/a/x\n.mkv", HookError::ControlCharacter),
			("http://user:pw@host/x.mkv", HookError::NotAPath),
			("/a/x.mkv?token=1", HookError::NotAPath),
		] {
			assert_eq!(
				import_hook_event(item, path, false, T0),
				Err(error),
				"{path}"
			);
		}
	}

	/// A scratch folder for one test, removed when dropped.
	struct Scratch(PathBuf);

	impl Scratch {
		fn new(name: &str) -> Self {
			let path =
				std::env::temp_dir().join(format!("octarr-outcomes-{}-{name}", std::process::id()));
			// A folder left by an earlier run is replaced
			let _ = std::fs::remove_dir_all(&path);
			Self(path)
		}

		fn file(&self, relative: &str) -> PathBuf {
			let path = self.0.join(relative);
			if let Some(parent) = path.parent() {
				std::fs::create_dir_all(parent).unwrap_or_else(|error| panic!("{error}"));
			}
			std::fs::write(&path, b"x").unwrap_or_else(|error| panic!("{error}"));
			path
		}
	}

	impl Drop for Scratch {
		fn drop(&mut self) {
			let _ = std::fs::remove_dir_all(&self.0);
		}
	}

	fn event_for(path: &Path) -> ImportHookEvent {
		import_hook_event(
			ItemKey::Movie { movie: 1 },
			&path.to_string_lossy(),
			false,
			T0,
		)
		.unwrap_or_else(|error| panic!("{error}"))
	}

	#[test]
	fn a_file_inside_the_root_is_confirmed_and_a_sibling_folder_is_not() {
		let scratch = Scratch::new("inside");
		let inside = scratch.file("media/Tin Lantern.mkv");
		let sibling = scratch.file("media2/Tin Lantern.mkv");
		std::fs::create_dir_all(scratch.0.join("media/folder.mkv"))
			.unwrap_or_else(|error| panic!("{error}"));
		let root = scratch.0.join("media");

		assert!(verify_hook_path_under_root(&root, &event_for(&inside)).is_ok());
		assert_eq!(
			verify_hook_path_under_root(&root, &event_for(&sibling)),
			Err(HookPathError::OutsideRoot)
		);
		assert_eq!(
			verify_hook_path_under_root(&root, &event_for(&root.join("folder.mkv"))),
			Err(HookPathError::NotAFile)
		);
		assert_eq!(
			verify_hook_path_under_root(&root, &event_for(&root.join("missing.mkv"))),
			Err(HookPathError::Unresolvable)
		);
		assert_eq!(
			verify_hook_path_under_root(&scratch.0.join("nowhere"), &event_for(&inside)),
			Err(HookPathError::RootUnreadable)
		);
	}

	#[cfg(unix)]
	#[test]
	fn a_symlink_out_of_the_root_is_refused() {
		let scratch = Scratch::new("symlink");
		let outside = scratch.file("private/secret.mkv");
		let root = scratch.0.join("media");
		std::fs::create_dir_all(&root).unwrap_or_else(|error| panic!("{error}"));
		let escape = root.join("escape.mkv");
		std::os::unix::fs::symlink(&outside, &escape).unwrap_or_else(|error| panic!("{error}"));
		let folder_link = root.join("linked");
		std::os::unix::fs::symlink(scratch.0.join("private"), &folder_link)
			.unwrap_or_else(|error| panic!("{error}"));
		let inner = scratch.file("media/real.mkv");
		std::os::unix::fs::symlink(&inner, root.join("alias.mkv"))
			.unwrap_or_else(|error| panic!("{error}"));

		assert_eq!(
			verify_hook_path_under_root(&root, &event_for(&escape)),
			Err(HookPathError::OutsideRoot)
		);
		assert_eq!(
			verify_hook_path_under_root(&root, &event_for(&folder_link.join("secret.mkv"))),
			Err(HookPathError::OutsideRoot)
		);
		assert!(verify_hook_path_under_root(&root, &event_for(&root.join("alias.mkv"))).is_ok());
	}
}
