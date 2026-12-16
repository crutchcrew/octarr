//! The file check of a forced grab.
//!
//! [`check`] reads [`FileFacts`] for each imported episode, built by
//! [`FileFacts::from_media_info`], [`FileFacts::from_media`] or both merged with
//! [`FileFacts::filled_from`], and reports which episodes still lack proof of the
//! [`Expectation::original`] audio language.
//!
//! [`Problem::OriginalAbsent`] needs a complete list with a tag on every track. An untagged
//! track proves nothing, so a file whose only track is untagged gives
//! [`Problem::OriginalUnknown`]. When the two sources list a different number of tracks and
//! cannot be lined up, the complete one is taken, and every language the other tagged is kept as
//! evidence of presence; a file whose original track one source saw is never failed on the
//! other's word.

use std::collections::BTreeSet;

use crate::diagnose::ActionClass;
use crate::import::EpisodeKey;
use crate::media::{self, LanguageCode, LanguageSource, Media, Part, TrackKind};
use crate::titles::Language;

/// A file shorter than this share of its episode's runtime, in percent, is flagged as short.
pub const SHORT_BELOW_PERCENT: u64 = 80;

/// One audio track of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioFact {
	/// Its language, `None` when untagged or undetermined.
	pub language: Option<LanguageCode>,
	/// Its channel count, when known.
	pub channels: Option<u32>,
	/// Whether players start with it, when a source says.
	pub default: Option<bool>,
}

impl AudioFact {
	/// A track nothing is known about.
	#[must_use]
	pub const fn unknown() -> Self {
		Self {
			language: None,
			channels: None,
			default: None,
		}
	}
}

/// What is known about one imported file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileFacts {
	/// The episode it was imported for.
	pub episode: EpisodeKey,
	/// Its audio tracks, in the order the file lists them when `positional` holds.
	pub audio: Vec<AudioFact>,
	/// Whether `audio` lists every audio track the file has.
	pub tracks_complete: bool,
	/// Whether the n-th entry of `audio` is known to be the file's n-th audio track. Only then
	/// can two sources be lined up track by track.
	pub positional: bool,
	/// Languages a source tagged on a track that could not be placed in `audio`, once each. They
	/// count as present, never as the order of the tracks.
	pub heard: Vec<LanguageCode>,
	/// The languages of its subtitle tracks, `None` for an untagged one.
	pub subtitles: Vec<Option<LanguageCode>>,
	/// How long it plays, in seconds.
	pub duration_seconds: Option<u32>,
}

/// The app's media info on a file record, as the app gives it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ArrMediaInfo {
	/// The audio languages, separated by `/`: names such as `English` or codes such as `eng`.
	pub audio_languages: String,
	/// How many audio streams the file has.
	pub audio_stream_count: Option<u32>,
	/// The channel count of the first audio stream, rounded down: 2 for 2.0, 5 for 5.1.
	pub audio_channels: Option<u32>,
	/// The subtitle languages, separated by `/`.
	pub subtitles: String,
	/// The run time as `m:ss` or `h:mm:ss`.
	pub run_time: String,
}

impl FileFacts {
	/// The facts the app's media info gives. The media info says nothing of which track plays
	/// first.
	///
	/// Its languages line up with the tracks only when there is one for each stream the app
	/// counted. Otherwise which stream a language belongs to is not known: the tracks are listed
	/// untagged, as many as the app counted, and the languages only as heard.
	#[must_use]
	pub fn from_media_info(episode: EpisodeKey, info: &ArrMediaInfo) -> Self {
		let tags = split_languages(&info.audio_languages);
		let streams = info
			.audio_stream_count
			.and_then(|count| usize::try_from(count).ok());
		let positional = streams == Some(tags.len());
		let mut facts = Self {
			episode,
			audio: Vec::new(),
			tracks_complete: streams.is_some(),
			positional,
			heard: Vec::new(),
			subtitles: split_languages(&info.subtitles),
			duration_seconds: run_time_seconds(&info.run_time),
		};
		if positional {
			facts.audio = tags
				.into_iter()
				.map(|language| AudioFact {
					language,
					..AudioFact::unknown()
				})
				.collect();
			if let Some(first) = facts.audio.first_mut() {
				first.channels = info.audio_channels;
			}
		} else {
			facts.audio = vec![AudioFact::unknown(); streams.unwrap_or(tags.len())];
			for language in tags.into_iter().flatten() {
				hear(&mut facts.heard, language);
			}
		}
		facts
	}

	/// The facts parsed from a [`Media`] probe of the file. `tracks_complete` holds when the
	/// probe read the track list; tracks are positional.
	#[must_use]
	pub fn from_media(episode: EpisodeKey, media: &Media) -> Self {
		let known = |language: Option<&media::Language>| {
			language
				.filter(|language| {
					// An implied language is the format's default, not the file's word
					!language.is_undetermined() && language.source != LanguageSource::Implied
				})
				.and_then(|language| language.code)
		};
		Self {
			episode,
			audio: media
				.tracks
				.iter()
				.filter(|track| track.kind == TrackKind::Audio)
				.map(|track| AudioFact {
					language: known(track.language.as_ref()),
					channels: track.channels,
					default: Some(track.default),
				})
				.collect(),
			tracks_complete: media.why_unread(Part::Tracks).is_none(),
			positional: true,
			heard: Vec::new(),
			subtitles: media
				.tracks
				.iter()
				.filter(|track| track.kind == TrackKind::Subtitle)
				.map(|track| known(track.language.as_ref()))
				.collect(),
			duration_seconds: media
				.duration
				.and_then(|duration| u32::try_from(duration.as_secs()).ok()),
		}
	}

	/// These facts and `other`'s, put together.
	///
	/// Two positional track lists of the same length are lined up track by track, each filling
	/// what the other left out. Any other pair cannot be lined up: one list is kept, the
	/// complete one first, then the positional one, then the longer, and every language the
	/// other tagged is kept in [`FileFacts::heard`]. A track neither source places stays
	/// untagged. The result is complete only when the kept list is and the two counts agree.
	#[must_use]
	pub fn filled_from(mut self, other: &Self) -> Self {
		if self.positional && other.positional && self.audio.len() == other.audio.len() {
			for (mine, theirs) in self.audio.iter_mut().zip(&other.audio) {
				// Two sources that tag one track differently both stay as evidence
				if let (Some(own), Some(their)) = (mine.language, theirs.language)
					&& own != their
				{
					hear(&mut self.heard, their);
				}
				mine.language = mine.language.or(theirs.language);
				mine.channels = mine.channels.or(theirs.channels);
				mine.default = mine.default.or(theirs.default);
			}
			self.tracks_complete |= other.tracks_complete;
		} else {
			let rank = |facts: &Self| (facts.tracks_complete, facts.positional, facts.audio.len());
			let take_other = rank(other) > rank(&self);
			let counts_differ = self.tracks_complete
				&& other.tracks_complete
				&& self.audio.len() != other.audio.len();
			let (kept, dropped) = if take_other {
				(other.clone(), std::mem::take(&mut self.audio))
			} else {
				(self.clone(), other.audio.clone())
			};
			self.audio = kept.audio;
			self.positional = kept.positional;
			self.tracks_complete = kept.tracks_complete && !counts_differ;
			for language in dropped.iter().filter_map(|track| track.language) {
				hear(&mut self.heard, language);
			}
		}
		for language in &other.heard {
			hear(&mut self.heard, *language);
		}
		if self.subtitles.is_empty() {
			self.subtitles.clone_from(&other.subtitles);
		}
		self.duration_seconds = self.duration_seconds.or(other.duration_seconds);
		self
	}
}

fn hear(heard: &mut Vec<LanguageCode>, language: LanguageCode) {
	if !heard.contains(&language) {
		heard.push(language);
	}
}

/// What a forced grab was for, as the file check holds the files against it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Expectation {
	/// The language the series was made in.
	pub original: LanguageCode,
	/// The runtime of one episode, in minutes, when known.
	pub runtime_minutes: Option<u32>,
	/// Whether the app has a recycle bin, so a replaced file can be brought back.
	pub recycle_bin: bool,
}

/// What the file check found wrong with one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Problem {
	/// The complete track list is tagged throughout, and no track is in the original language:
	/// a dub only.
	OriginalAbsent,
	/// No source shows the original language, and the track list is incomplete or has an
	/// untagged track. Unknown, not original.
	OriginalUnknown,
	/// The track players start with is another language, and no subtitle track is in English.
	ForeignFirstWithoutEnglishSubtitles,
	/// It plays for less than [`SHORT_BELOW_PERCENT`] of the episode's runtime.
	Short,
}

impl Problem {
	/// Whether the problem keeps the incident open: the original audio is not shown present.
	#[must_use]
	pub const fn blocks_closing(self) -> bool {
		matches!(self, Self::OriginalAbsent | Self::OriginalUnknown)
	}
}

/// What the file check found for one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileVerdict {
	/// The episode.
	pub episode: EpisodeKey,
	/// Every problem found. Empty for a file that passes.
	pub problems: BTreeSet<Problem>,
}

/// What to do about files that keep a forced grab open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Playbook {
	/// Every episode listed has [`Problem::OriginalAbsent`]; the caller may swap in another
	/// release for them.
	ReplaceRelease,
	/// Every episode listed has [`Problem::OriginalUnknown`]; more track facts are needed
	/// before any swap.
	NeedsVerification,
}

/// Episodes that keep a forced-grab incident open, and what to do about them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reopening {
	/// The episodes.
	pub episodes: BTreeSet<EpisodeKey>,
	/// The playbook.
	pub playbook: Playbook,
	/// [`Playbook::ReplaceRelease`] is `A2` when [`Expectation::recycle_bin`] holds, else `A3`;
	/// [`Playbook::NeedsVerification`] is `A0`.
	pub class: ActionClass,
}

/// The outcome of the file check of one forced grab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileCheck {
	/// Every file, by episode.
	pub files: Vec<FileVerdict>,
	/// Episodes whose files carry the original audio and still want an upgrade: a foreign track
	/// first without English subtitles, or a short file.
	pub upgrade_wanted: BTreeSet<EpisodeKey>,
	/// Episodes with [`Problem::OriginalAbsent`].
	pub replace: Option<Reopening>,
	/// Episodes whose files are not shown either way, kept apart from the failures.
	pub verify: Option<Reopening>,
}

impl FileCheck {
	/// Whether the incident may close.
	#[must_use]
	pub const fn may_close(&self) -> bool {
		self.replace.is_none() && self.verify.is_none()
	}
}

/// Checks the files a forced grab imported. Episodes asked for with no file among `files` are
/// unknown and keep the incident open.
#[must_use]
pub fn check(
	expectation: Expectation,
	requested: &BTreeSet<EpisodeKey>,
	files: &[FileFacts],
) -> FileCheck {
	let mut verdicts: Vec<FileVerdict> = files
		.iter()
		.map(|file| FileVerdict {
			episode: file.episode,
			problems: problems(expectation, file),
		})
		.collect();
	for episode in requested {
		if !files.iter().any(|file| file.episode == *episode) {
			verdicts.push(FileVerdict {
				episode: *episode,
				problems: BTreeSet::from([Problem::OriginalUnknown]),
			});
		}
	}
	verdicts.sort_by_key(|verdict| verdict.episode);
	let with = |problem: Problem| -> BTreeSet<EpisodeKey> {
		verdicts
			.iter()
			.filter(|verdict| verdict.problems.contains(&problem))
			.map(|verdict| verdict.episode)
			.collect()
	};
	let absent = with(Problem::OriginalAbsent);
	let unknown = with(Problem::OriginalUnknown);
	let replace = (!absent.is_empty()).then_some(Reopening {
		episodes: absent,
		playbook: Playbook::ReplaceRelease,
		class: if expectation.recycle_bin {
			ActionClass::A2
		} else {
			ActionClass::A3
		},
	});
	let verify = (!unknown.is_empty()).then_some(Reopening {
		episodes: unknown,
		playbook: Playbook::NeedsVerification,
		class: ActionClass::A0,
	});
	let upgrade_wanted = verdicts
		.iter()
		.filter(|verdict| {
			!verdict.problems.is_empty()
				&& !verdict
					.problems
					.iter()
					.any(|problem| problem.blocks_closing())
		})
		.map(|verdict| verdict.episode)
		.collect();
	FileCheck {
		files: verdicts,
		upgrade_wanted,
		replace,
		verify,
	}
}

fn problems(expectation: Expectation, file: &FileFacts) -> BTreeSet<Problem> {
	let mut problems = BTreeSet::new();
	let original = file.heard.contains(&expectation.original)
		|| file
			.audio
			.iter()
			.any(|track| track.language == Some(expectation.original));
	if !original {
		let shown_absent = file.tracks_complete
			&& !file.audio.is_empty()
			&& file.audio.iter().all(|track| track.language.is_some());
		problems.insert(if shown_absent {
			Problem::OriginalAbsent
		} else {
			Problem::OriginalUnknown
		});
	}
	let playing = file
		.audio
		.iter()
		.find(|track| track.default == Some(true))
		.or_else(|| file.audio.first());
	let english = LanguageCode::new("eng");
	let foreign_first = playing
		.and_then(|track| track.language)
		.is_some_and(|language| language != expectation.original);
	if foreign_first && !file.subtitles.contains(&english) {
		problems.insert(Problem::ForeignFirstWithoutEnglishSubtitles);
	}
	if let (Some(seconds), Some(minutes)) = (file.duration_seconds, expectation.runtime_minutes)
		&& u64::from(seconds) * 100 < u64::from(minutes) * 60 * SHORT_BELOW_PERCENT
	{
		problems.insert(Problem::Short);
	}
	problems
}

/// The languages of a `/`-separated list, `None` for each one that cannot be placed.
fn split_languages(list: &str) -> Vec<Option<LanguageCode>> {
	list.split(['/', ','])
		.map(str::trim)
		.filter(|part| !part.is_empty())
		.map(language_code)
		.collect()
}

/// The code of a language name or code, `None` for one that cannot be placed or that says it is
/// not known.
#[must_use]
pub fn language_code(raw: &str) -> Option<LanguageCode> {
	let by_name = NAMES
		.iter()
		.find(|(name, _)| name.eq_ignore_ascii_case(raw.trim()))
		.and_then(|(_, code)| LanguageCode::new(code));
	by_name
		.or_else(|| media::Language::new(raw, LanguageSource::Iso639).code)
		.filter(|code| *code != LanguageCode::UNDETERMINED)
}

/// The code of a language a release title names.
#[must_use]
pub fn title_language_code(language: Language) -> Option<LanguageCode> {
	let code = match language {
		Language::Chinese => "zho",
		Language::Czech => "ces",
		Language::Danish => "dan",
		Language::Dutch => "nld",
		Language::English => "eng",
		Language::Finnish => "fin",
		Language::French => "fra",
		Language::German => "deu",
		Language::Hindi => "hin",
		Language::Hungarian => "hun",
		Language::Italian => "ita",
		Language::Japanese => "jpn",
		Language::Korean => "kor",
		Language::Norwegian => "nor",
		Language::Polish => "pol",
		Language::Portuguese => "por",
		Language::Russian => "rus",
		Language::Spanish => "spa",
		Language::Swedish => "swe",
		Language::Turkish => "tur",
		Language::Ukrainian => "ukr",
	};
	LanguageCode::new(code)
}

/// The language names the apps write in media info, with their codes.
const NAMES: [(&str, &str); 21] = [
	("Chinese", "zho"),
	("Czech", "ces"),
	("Danish", "dan"),
	("Dutch", "nld"),
	("English", "eng"),
	("Finnish", "fin"),
	("French", "fra"),
	("German", "deu"),
	("Hindi", "hin"),
	("Hungarian", "hun"),
	("Italian", "ita"),
	("Japanese", "jpn"),
	("Korean", "kor"),
	("Norwegian", "nor"),
	("Polish", "pol"),
	("Portuguese", "por"),
	("Russian", "rus"),
	("Spanish", "spa"),
	("Swedish", "swe"),
	("Turkish", "tur"),
	("Ukrainian", "ukr"),
];

/// Seconds in a run time written `m:ss` or `h:mm:ss`.
fn run_time_seconds(run_time: &str) -> Option<u32> {
	let parts: Vec<u32> = run_time
		.trim()
		.split(':')
		.map(|part| part.trim().parse().ok())
		.collect::<Option<_>>()?;
	match parts.as_slice() {
		[minutes, seconds] => minutes.checked_mul(60)?.checked_add(*seconds),
		[hours, minutes, seconds] => hours
			.checked_mul(3600)?
			.checked_add(minutes.checked_mul(60)?)?
			.checked_add(*seconds),
		_ => None,
	}
}
