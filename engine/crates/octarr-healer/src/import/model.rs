//! What the mapper reads: the download's files, the arr's manual-import candidates, the series'
//! episodes and the release that was grabbed.

use std::collections::BTreeSet;

use crate::titles::{EpisodeId, Language, Resolution, SeasonLayout, Source};

/// The arr's id for one episode.
pub type EpisodeKey = u64;

/// What a look at a file's bytes said it is. The mapper trusts it over the file's extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContentHint {
	/// A video stream in a container the mapper can hand to the arr.
	Video,
	/// A short excerpt of a video.
	Sample,
	/// A trailer, a featurette or another extra.
	Extra,
	/// A subtitle file.
	Subtitle,
	/// An archive, or a part of one.
	Archive,
	/// An image of a whole disc.
	DiscImage,
	/// Text, pictures and other files that describe the release.
	Metadata,
	/// A program.
	Executable,
	/// Nothing recognisable.
	Unknown,
}

/// What a header read of a video file gave.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MediaFacts {
	/// How long the video runs, in seconds.
	pub duration_seconds: Option<u32>,
	/// How many audio tracks the file has.
	pub audio_tracks: Option<u32>,
	/// The languages its audio tracks are tagged with, in track order.
	pub audio_languages: Vec<Language>,
}

/// One file of the download, as the downloader lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadFile {
	/// The path inside the download, with `/` between folders. A `\` is read as a `/`.
	pub path: String,
	/// The size in bytes, as the downloader declares it: the full size even while the file is
	/// still downloading.
	pub size: u64,
	/// Whether every byte of the file has arrived.
	pub complete: bool,
	/// What a look at the file's bytes said it is, when someone looked.
	pub hint: Option<ContentHint>,
	/// What a header read of the file gave, when one was made.
	pub media: Option<MediaFacts>,
}

/// Why the arr refused a manual-import candidate, sorted into the families the mapper acts on.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Rejection {
	/// The arr takes the file for a sample.
	Sample,
	/// The arr could not tell whether the file is a sample.
	UnableToDetermineSample,
	/// The arr matched the file to the series by id, not by name (`F-I7`).
	MatchedById,
	/// The arr found the series through its grab history (`F-I7`).
	ViaGrabHistory,
	/// The arr could not read the file name (`F-I2`).
	UnableToParse,
	/// The arr read a season or an episode that the series does not have (`F-I2`).
	InvalidSeasonOrEpisode,
	/// The file is no better than the one the episode has.
	NotAnUpgrade,
	/// The file was imported before.
	AlreadyImported,
	/// Anything else, as written.
	Other(String),
}

impl Rejection {
	/// Sorts one of the arr's rejection messages into its family.
	#[must_use]
	pub fn from_message(message: &str) -> Self {
		let lower = message.to_lowercase();
		let has = |needle: &str| lower.contains(needle);
		if has("unable to determine if file is a sample") {
			Self::UnableToDetermineSample
		} else if has("sample") {
			Self::Sample
		} else if has("matched by id") || has("matched to series by id") {
			Self::MatchedById
		} else if has("grab history") {
			Self::ViaGrabHistory
		} else if has("unable to parse") {
			Self::UnableToParse
		} else if has("invalid season or episode") {
			Self::InvalidSeasonOrEpisode
		} else if has("not an upgrade") || has("not a custom format upgrade") {
			Self::NotAnUpgrade
		} else if has("already imported") {
			Self::AlreadyImported
		} else {
			Self::Other(message.to_owned())
		}
	}

	/// Whether the arr could not read the episodes from the name.
	#[must_use]
	pub const fn is_parse_failure(&self) -> bool {
		matches!(self, Self::UnableToParse | Self::InvalidSeasonOrEpisode)
	}
}

/// A quality, as far as the mapper compares them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Quality {
	/// Where the video came from.
	pub source: Option<Source>,
	/// The resolution.
	pub resolution: Option<Resolution>,
}

/// The qualities of the series' profile, worst first. A quality the profile does not list has no
/// rank, and a file without a rank never replaces one that exists.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct QualityProfile {
	/// The qualities, worst first.
	pub order: Vec<Quality>,
}

impl QualityProfile {
	/// Where `quality` stands in the profile: higher is better.
	#[must_use]
	pub fn rank(&self, quality: &Quality) -> Option<usize> {
		self.order.iter().position(|listed| listed == quality)
	}
}

/// One file the arr offers for manual import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArrCandidate {
	/// The path as the arr gives it. It is joined to a [`DownloadFile`] when it ends with that
	/// file's path.
	pub path: String,
	/// The episodes the arr read from it, when it read any.
	pub episodes: Vec<EpisodeKey>,
	/// Why the arr refuses to import it on its own.
	pub rejections: Vec<Rejection>,
	/// The quality the arr read, when it read one.
	pub quality: Option<Quality>,
	/// The languages the arr read.
	pub languages: Vec<Language>,
}

/// The file an episode has in the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExistingFile {
	/// The episode has no file.
	None,
	/// The episode has a file.
	Present {
		/// Its quality.
		quality: Quality,
		/// Whether it did not pass the file check (`F-L10`). A failed file ranks below any other.
		failed_file_check: bool,
	},
}

/// One episode of the series.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetEpisode {
	/// The arr's id.
	pub id: EpisodeKey,
	/// Its season and number.
	pub number: EpisodeId,
	/// Its title; empty when unknown.
	pub title: String,
	/// How long it runs, in minutes.
	pub runtime_minutes: Option<u32>,
	/// The file it has.
	pub existing: ExistingFile,
}

/// The release that was grabbed, and what is known about the series it is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrabbedRelease {
	/// The release title, read with [`crate::titles::parse`].
	pub title: String,
	/// The series' seasons: their episode counts and years.
	pub layout: SeasonLayout,
	/// The series' titles: its own and its aliases. A file name that starts with one of them
	/// is read past it.
	pub series_titles: Vec<String>,
	/// Whether the downloader has every byte of the release.
	pub finished: bool,
}

/// Everything the mapper reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportInput {
	/// The download's files.
	pub files: Vec<DownloadFile>,
	/// The arr's manual-import candidates for the download.
	pub candidates: Vec<ArrCandidate>,
	/// The series' episodes.
	pub episodes: Vec<TargetEpisode>,
	/// For a forced grab, the episodes it was meant for (`F-I11`). Nothing else is imported.
	pub requested_episodes: Option<BTreeSet<EpisodeKey>>,
	/// The release.
	pub release: GrabbedRelease,
	/// The series' quality profile.
	pub profile: QualityProfile,
}
