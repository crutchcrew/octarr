//! What the parser returns.

use super::normalize::NormalizedTitle;
use super::span::{Span, Spanned};

/// Which of the two naming conventions the input follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Family {
	/// `Example.Show.S02E05.1080p.WEB-DL.x264-GROUP`: one title, then tags.
	Scene,
	/// `Title / Title / S1, 2 / : 1-20 [2001-2002, WEB-DL 1080p] + Original`: slashes, a
	/// bracketed block and a tail of audio markers.
	Tracker,
}

/// One title of a release. A tracker name can carry several: the original and translations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedTitle {
	/// The title as written.
	pub raw: String,
	/// The title as the matcher compares it.
	pub normalized: NormalizedTitle,
	/// Where it was written.
	pub span: Span,
}

/// The seasons a release names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Seasons {
	/// Named one by one: `S02`, `S1, 2, 4`.
	List(Vec<u32>),
	/// Named by the ends: `S01-S03`, `Seasons 1-4`.
	Range {
		/// The first season.
		first: u32,
		/// The last season.
		last: u32,
	},
}

impl Seasons {
	/// Every season number, ascending and without repeats.
	#[must_use]
	pub fn numbers(&self) -> Vec<u32> {
		let mut numbers = match self {
			Self::List(list) => list.clone(),
			Self::Range { first, last } => (*first..=*last).collect(),
		};
		numbers.sort_unstable();
		numbers.dedup();
		numbers
	}
}

/// The episodes a release names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Episodes {
	/// Named one by one: `E05`, `E05E06`.
	List(Vec<u32>),
	/// Named by the ends: `E05-E08`, `: 1-45`.
	Range {
		/// The first episode.
		first: u32,
		/// The last episode.
		last: u32,
	},
	/// A part of a known whole: `E1-7 of 9`.
	Partial {
		/// The first episode the release carries.
		first: u32,
		/// The last episode the release carries.
		last: u32,
		/// How many episodes the whole has.
		of: u32,
	},
}

impl Episodes {
	/// The lowest and highest episode number, or `None` for an empty list.
	#[must_use]
	pub fn bounds(&self) -> Option<(u32, u32)> {
		match self {
			Self::List(list) => Some((*list.iter().min()?, *list.iter().max()?)),
			Self::Range { first, last } | Self::Partial { first, last, .. } => {
				Some((*first, *last))
			}
		}
	}

	/// How many episodes are named.
	#[must_use]
	pub fn count(&self) -> u32 {
		match self {
			Self::List(list) => u32::try_from(list.len()).unwrap_or(u32::MAX),
			Self::Range { first, last } | Self::Partial { first, last, .. } => {
				if last < first {
					0
				} else {
					(last - first).saturating_add(1)
				}
			}
		}
	}
}

/// How the episodes of a release are numbered, as far as the name tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Numbering {
	/// Nothing episodic was read.
	None,
	/// Seasons, with or without episodes inside them.
	Seasonal,
	/// Episodes with no season: a count that runs through the whole show.
	Absolute,
	/// An air date.
	Daily,
	/// A range that starts in one season and ends in another. The name says so and nothing
	/// else here can hold it, so `seasons` and `episodes` stay empty.
	CrossSeason,
}

/// The air date of a daily release. The parser checks the ranges, not the calendar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AirDate {
	/// The year.
	pub year: u16,
	/// The month, 1 to 12.
	pub month: u8,
	/// The day, 1 to 31.
	pub day: u8,
}

/// A year or a run of years, both ends included.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct YearSpan {
	/// The first year.
	pub first: u16,
	/// The last year; equal to `first` for a single year.
	pub last: u16,
}

impl YearSpan {
	/// A single year.
	#[must_use]
	pub const fn single(year: u16) -> Self {
		Self {
			first: year,
			last: year,
		}
	}

	/// A run of years. The ends are swapped when given in the wrong order.
	#[must_use]
	pub fn new(first: u16, last: u16) -> Self {
		Self {
			first: first.min(last),
			last: first.max(last),
		}
	}

	/// Whether `year` lies inside the run.
	#[must_use]
	pub const fn contains(self, year: u16) -> bool {
		self.first <= year && year <= self.last
	}

	/// Whether the two runs share a year.
	#[must_use]
	pub const fn overlaps(self, other: Self) -> bool {
		self.first <= other.last && other.first <= self.last
	}
}

/// The quality tier: where the video came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
	/// A Blu-ray disc or a rip of one.
	BluRay,
	/// A stream saved as delivered.
	WebDl,
	/// A stream captured and encoded again.
	WebRip,
	/// A high-definition broadcast.
	Hdtv,
	/// A standard-definition broadcast.
	Sdtv,
	/// A DVD or a rip of one.
	Dvd,
	/// A tape.
	Vhs,
	/// Filmed or copied in a cinema.
	Cam,
	/// A preview copy.
	Screener,
}

impl Source {
	/// Whether the source cannot hold more than standard definition.
	#[must_use]
	pub const fn is_standard_definition(self) -> bool {
		matches!(self, Self::Sdtv | Self::Dvd | Self::Vhs)
	}
}

/// The vertical resolution a release claims.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Resolution {
	/// 480 lines.
	Sd480,
	/// 576 lines.
	Sd576,
	/// 720 lines.
	Hd720,
	/// 1080 lines.
	Hd1080,
	/// 2160 lines.
	Uhd2160,
	/// 4320 lines.
	Uhd4320,
}

impl Resolution {
	/// The number of lines.
	#[must_use]
	pub const fn lines(self) -> u16 {
		match self {
			Self::Sd480 => 480,
			Self::Sd576 => 576,
			Self::Hd720 => 720,
			Self::Hd1080 => 1080,
			Self::Uhd2160 => 2160,
			Self::Uhd4320 => 4320,
		}
	}
}

/// The video codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoCodec {
	/// H.264, also written AVC or x264.
	H264,
	/// H.265, also written HEVC or x265.
	H265,
	/// AV1.
	Av1,
	/// VP9.
	Vp9,
	/// Xvid.
	Xvid,
	/// `DivX`.
	DivX,
	/// MPEG-2.
	Mpeg2,
	/// VC-1.
	Vc1,
}

/// The audio codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AudioCodec {
	/// AAC.
	Aac,
	/// Dolby Digital (AC-3).
	Ac3,
	/// Dolby Digital Plus (E-AC-3).
	Eac3,
	/// DTS.
	Dts,
	/// DTS-HD, with or without Master Audio.
	DtsHd,
	/// Dolby `TrueHD`.
	TrueHd,
	/// FLAC.
	Flac,
	/// Opus.
	Opus,
	/// MP3.
	Mp3,
	/// Uncompressed PCM.
	Pcm,
}

/// An audio channel layout, such as 5.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Channels {
	/// Full-range channels.
	pub main: u8,
	/// Low-frequency channels.
	pub lfe: u8,
}

/// A language a release names for its audio or subtitles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Language {
	Chinese,
	Czech,
	Danish,
	Dutch,
	English,
	Finnish,
	French,
	German,
	Hindi,
	Hungarian,
	Italian,
	Japanese,
	Korean,
	Norwegian,
	Polish,
	Portuguese,
	Russian,
	Spanish,
	Swedish,
	Turkish,
	Ukrainian,
}

/// What kind of audio track a marker announces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AudioKind {
	/// The language the work was made in.
	Original,
	/// A full dub.
	Dub,
	/// A voice-over on top of the original track.
	VoiceOver,
	/// A language tag that does not say which of the above it is.
	Unspecified,
}

/// One audio track a release announces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioTrack {
	/// What kind of track it is.
	pub kind: AudioKind,
	/// Its language, when the name says.
	pub language: Option<Language>,
	/// The studio a tracker name credits for a dub or a voice-over, as written.
	pub studio: Option<String>,
}

/// One subtitle track a release announces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubtitleTrack {
	/// Its language, when the name says.
	pub language: Option<Language>,
}

/// A second release of the same content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Revision {
	/// Another group's corrected release.
	Proper,
	/// The same group's corrected release.
	Repack,
}

/// What a release holds, by shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PackShape {
	/// One episode.
	SingleEpisode,
	/// Several episodes that do not make a whole season.
	MultiEpisode,
	/// One whole season.
	SeasonPack,
	/// Several seasons.
	MultiSeasonPack,
	/// The whole show, announced as such.
	CompleteSeries,
	/// Nothing episodic: a film.
	Movie,
}

/// Why a release is probably not the resolution it claims (`F-D8`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UpscaleSignal {
	/// The name says so: "upscale", "AI upscaled" and the like.
	Keyword,
	/// A standard-definition source beside a high-definition resolution.
	SourceBelowResolution,
}

/// Why a release probably lacks the original audio (`F-D10`). Only signals that still stand are
/// reported: a dub marker beside an original-audio marker is not one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DubSignal {
	/// A `MULTi` marker.
	Multi(Span),
	/// A dub or voice-over marker and no original-audio marker.
	Dubbed(Span),
	/// A tracker-style name with no original-audio marker at all.
	NoOriginalMarker,
}

/// A tag the parser knows but no rule reads yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Marker {
	/// High dynamic range.
	Hdr,
	/// Dolby Vision.
	DolbyVision,
	/// Ten-bit colour.
	TenBit,
	/// A disc or stream copied without encoding again.
	Remux,
	/// A longer, uncut or remastered edition.
	Edition,
	/// A group's internal release.
	Internal,
	/// A season or a show announced as complete.
	Complete,
	/// Two audio tracks, by convention a dub and another one.
	DualAudio,
}

/// Everything the parser read from one name, and what it could not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedRelease {
	/// The naming convention.
	pub family: Family,
	/// Every title, in the order written.
	pub titles: Vec<ParsedTitle>,
	/// The seasons named.
	pub seasons: Option<Spanned<Seasons>>,
	/// The episodes named.
	pub episodes: Option<Spanned<Episodes>>,
	/// The air date of a daily release.
	pub air_date: Option<Spanned<AirDate>>,
	/// How the episodes are numbered.
	pub numbering: Numbering,
	/// The episode title of a scene-style file name: the words between the episode and the tags.
	pub episode_title: Option<ParsedTitle>,
	/// The year, or the run of years, the release gives.
	pub years: Option<Spanned<YearSpan>>,
	/// The quality tier.
	pub source: Option<Spanned<Source>>,
	/// The resolution.
	pub resolution: Option<Spanned<Resolution>>,
	/// The video codec.
	pub codec: Option<Spanned<VideoCodec>>,
	/// The audio codec.
	pub audio_codec: Option<Spanned<AudioCodec>>,
	/// The audio channel layout.
	pub audio_channels: Option<Spanned<Channels>>,
	/// The audio tracks announced, in the order written.
	pub audio: Vec<Spanned<AudioTrack>>,
	/// Set when the name says the original audio is present, with the marker that says so.
	pub original_audio: Option<Span>,
	/// The subtitle tracks announced.
	pub subtitles: Vec<Spanned<SubtitleTrack>>,
	/// The release group of a scene-style name.
	pub group: Option<Spanned<String>>,
	/// Proper or repack.
	pub revision: Option<Spanned<Revision>>,
	/// What the release holds.
	pub shape: PackShape,
	/// Signs of an upscale.
	pub upscale: Vec<Spanned<UpscaleSignal>>,
	/// Signs of a release with dubbed audio only.
	pub dub: Vec<DubSignal>,
	/// Free-form bracketed tags of a tracker-style name, as written.
	pub source_tags: Vec<Spanned<String>>,
	/// Known tags no rule reads yet.
	pub markers: Vec<Spanned<Marker>>,
	/// The file extension, lower-cased.
	pub container: Option<Spanned<String>>,
	/// The words the parser could not place.
	pub unrecognised: Vec<Spanned<String>>,
	/// Set when the input was longer than the parser reads: the byte where it stopped.
	pub truncated_at: Option<usize>,
}

impl ParsedRelease {
	/// Whether any upscale signal was found (`F-D8`).
	#[must_use]
	pub fn is_probable_upscale(&self) -> bool {
		!self.upscale.is_empty()
	}

	/// Whether any dub-only signal was found (`F-D10`). The size check and the owner's list of
	/// dub groups are the caller's.
	#[must_use]
	pub fn is_probable_dub(&self) -> bool {
		!self.dub.is_empty()
	}

	/// The languages of the announced audio tracks, in the order written.
	pub fn audio_languages(&self) -> impl Iterator<Item = Language> + '_ {
		self.audio.iter().filter_map(|track| track.value.language)
	}

	/// The languages of the announced subtitle tracks, in the order written.
	pub fn subtitle_languages(&self) -> impl Iterator<Item = Language> + '_ {
		self.subtitles
			.iter()
			.filter_map(|track| track.value.language)
	}
}
