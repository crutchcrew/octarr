//! Quality and languages for a file, and whether an episode wants it.

use crate::titles::{Language, ParsedRelease};

use super::model::{
	ArrCandidate, ExistingFile, MediaFacts, Quality, QualityProfile, Rejection, TargetEpisode,
};

/// Where a row's quality or languages come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Provenance {
	/// The arr's candidate for the file.
	Candidate,
	/// Another file of the download the arr did read.
	Sibling,
	/// The grabbed release title.
	ReleaseTitle,
	/// The file's own header read. Languages only, and only when the rest say nothing.
	Probe,
	/// Nothing said.
	Unknown,
}

/// A file's quality and languages, with where each came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Resolved {
	pub quality: Option<Quality>,
	pub quality_from: Provenance,
	pub languages: Vec<Language>,
	pub languages_from: Provenance,
}

/// The candidates of the download the arr did read, worked out once per download: for each
/// field, the first two in path order that carry it. A file's own candidate is never its
/// sibling, and with two kept one is always left to fall back on.
#[derive(Debug, Default)]
pub(super) struct Siblings<'a> {
	quality: Vec<(&'a ArrCandidate, Quality)>,
	languages: Vec<&'a ArrCandidate>,
}

impl<'a> Siblings<'a> {
	/// Reads the candidates, in path order. One the arr could not parse is no sibling, even
	/// with episodes filled in.
	pub fn new(candidates: impl IntoIterator<Item = &'a ArrCandidate>) -> Self {
		let mut siblings = Self::default();
		let parsed = candidates.into_iter().filter(|candidate| {
			!candidate.episodes.is_empty()
				&& !candidate.rejections.iter().any(Rejection::is_parse_failure)
		});
		for candidate in parsed {
			if let Some(quality) = candidate.quality
				&& siblings.quality.len() < 2
			{
				siblings.quality.push((candidate, quality));
			}
			if !candidate.languages.is_empty() && siblings.languages.len() < 2 {
				siblings.languages.push(candidate);
			}
			if siblings.quality.len() == 2 && siblings.languages.len() == 2 {
				break;
			}
		}
		siblings
	}

	fn quality(&self, own: Option<&ArrCandidate>) -> Option<Quality> {
		self.quality
			.iter()
			.find(|(sibling, _)| !own.is_some_and(|own| std::ptr::eq(own, *sibling)))
			.map(|(_, quality)| *quality)
	}

	fn languages(&self, own: Option<&ArrCandidate>) -> Option<&'a [Language]> {
		self.languages
			.iter()
			.find(|sibling| !own.is_some_and(|own| std::ptr::eq(own, **sibling)))
			.map(|sibling| sibling.languages.as_slice())
	}
}

/// Resolves a file's quality and languages: the arr's candidate, then a sibling the arr read
/// (the first in path order), then the release title. Languages fall back last to the file's
/// header read.
pub(super) fn resolve(
	candidate: Option<&ArrCandidate>,
	siblings: &Siblings<'_>,
	release: &ParsedRelease,
	media: Option<&MediaFacts>,
) -> Resolved {
	let from_release = Quality {
		source: release.source.as_ref().map(|source| source.value),
		resolution: release
			.resolution
			.as_ref()
			.map(|resolution| resolution.value),
	};
	let (quality, quality_from) = if let Some(quality) = candidate.and_then(|c| c.quality) {
		(Some(quality), Provenance::Candidate)
	} else if let Some(quality) = siblings.quality(candidate) {
		(Some(quality), Provenance::Sibling)
	} else if from_release.source.is_some() || from_release.resolution.is_some() {
		(Some(from_release), Provenance::ReleaseTitle)
	} else {
		(None, Provenance::Unknown)
	};

	let release_languages: Vec<Language> = release.audio_languages().collect();
	let (languages, languages_from) = if let Some(c) = candidate.filter(|c| !c.languages.is_empty())
	{
		(c.languages.clone(), Provenance::Candidate)
	} else if let Some(languages) = siblings.languages(candidate) {
		(languages.to_vec(), Provenance::Sibling)
	} else if !release_languages.is_empty() {
		(release_languages, Provenance::ReleaseTitle)
	} else if let Some(media) = media.filter(|m| !m.audio_languages.is_empty()) {
		(media.audio_languages.clone(), Provenance::Probe)
	} else {
		(Vec::new(), Provenance::Unknown)
	};
	Resolved {
		quality,
		quality_from,
		languages,
		languages_from,
	}
}

/// Why an episode does not want a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Satisfied {
	/// Its file is as good as the new one, or better.
	EqualOrBetter,
	/// Its file or the new one has no rank in the profile, so the new one cannot be shown to be
	/// better.
	Unranked,
}

/// What an episode makes of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Want {
	/// The episode has no file.
	Missing,
	/// The file is better than the one the episode has.
	Upgrade,
	/// The episode's file did not pass the file check (`F-L10`).
	ReplacesFailed,
	/// The episode keeps what it has.
	Satisfied(Satisfied),
}

impl Want {
	pub const fn replaces(self) -> bool {
		matches!(self, Self::Upgrade | Self::ReplacesFailed)
	}
}

/// Whether `episode` wants a file of `quality`.
pub(super) fn want(
	episode: &TargetEpisode,
	quality: Option<&Quality>,
	profile: &QualityProfile,
) -> Want {
	match episode.existing {
		ExistingFile::None => Want::Missing,
		ExistingFile::Present {
			failed_file_check: true,
			..
		} => Want::ReplacesFailed,
		ExistingFile::Present {
			quality: existing,
			failed_file_check: false,
		} => {
			let new = quality.and_then(|quality| profile.rank(quality));
			match (new, profile.rank(&existing)) {
				(Some(new), Some(old)) if new > old => Want::Upgrade,
				(Some(_), Some(_)) => Want::Satisfied(Satisfied::EqualOrBetter),
				_ => Want::Satisfied(Satisfied::Unranked),
			}
		}
	}
}
