//! What a header reading says about a file.

use std::time::Duration;

use super::{Codec, Language};

/// How a reading ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Reading {
	/// The reader went through the headers to their end. The file can still be cut short: see
	/// [`Media::truncation`].
	Complete(Media),
	/// The reader stopped early. `media` holds what it had by then, and [`Media::unread`] names
	/// what is missing from it.
	Partial {
		media: Media,
		/// Why it stopped.
		stop: Stop,
	},
	/// Neither a Matroska nor an MP4 file, as far as its first bytes and its document type tell.
	Unrecognised,
}

impl Reading {
	/// What was read, whether the reading was complete or not.
	#[must_use]
	pub fn media(&self) -> Option<&Media> {
		match self {
			Self::Complete(media) | Self::Partial { media, .. } => Some(media),
			Self::Unrecognised => None,
		}
	}
}

/// Why a reading stopped before the end of the headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
	/// One of the budgets ran out.
	Budget(Limit),
	/// The file ends inside a header, or inside something a header says is there.
	UnexpectedEnd,
	/// A size or an id at `offset` cannot be right, and nothing after it can be found.
	Malformed { offset: u64 },
}

/// The budgets of one reading. The numbers are the constants of [`crate::media`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit {
	/// [`MAX_BYTES_READ`](super::MAX_BYTES_READ).
	BytesRead,
	/// [`MAX_ELEMENTS`](super::MAX_ELEMENTS).
	Elements,
	/// [`MAX_DEPTH`](super::MAX_DEPTH).
	Depth,
	/// [`MAX_TRACKS`](super::MAX_TRACKS).
	Tracks,
	/// [`MAX_SEEKS`](super::MAX_SEEKS).
	Seeks,
	/// [`MAX_SEEK_HEADS`](super::MAX_SEEK_HEADS): more distinct `SeekHead` elements than that.
	SeekHeads,
	/// [`MAX_TEXT_BYTES`](super::MAX_TEXT_BYTES): a string longer than that once decoded.
	Text,
}

/// What a reading cost.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
	/// Bytes taken from the reader.
	pub bytes_read: u64,
	/// Seeks asked of the reader.
	pub seeks: u32,
	/// Elements or boxes whose header was read.
	pub elements: u32,
}

/// The container formats the reader knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Container {
	/// EBML with the document type `matroska`.
	Matroska,
	/// EBML with the document type `webm`.
	WebM,
	/// ISO base media with any major brand but `QuickTime`'s.
	Mp4,
	/// ISO base media with the major brand `qt  `, or with no `ftyp` box at all.
	QuickTime,
}

/// The headers of one file.
#[derive(Debug, Clone, PartialEq)]
pub struct Media {
	pub container: Container,
	/// How long the file says it plays. `None` has its reason in [`Media::unread`].
	pub duration: Option<Duration>,
	/// The tracks in the order the file lists them.
	pub tracks: Vec<Track>,
	/// What this report lacks, and why.
	pub unread: Vec<Unread>,
	/// Every sign the headers give that the file is shorter than it was written. Empty means no
	/// sign was found, not that the file is whole: neither format carries a checksum of its
	/// payload in the headers.
	pub truncation: Vec<Truncation>,
	/// The length the headers account for, where they give one: the end of a Matroska Segment of
	/// known size, or the end of the last top-level box of an MP4 file. Longer than the file
	/// means cut short; shorter means bytes follow that no header describes.
	pub expected_len: Option<u64>,
	pub usage: Usage,
}

impl Media {
	pub(super) fn new(container: Container) -> Self {
		Self {
			container,
			duration: None,
			tracks: Vec::new(),
			unread: Vec::new(),
			truncation: Vec::new(),
			expected_len: None,
			usage: Usage::default(),
		}
	}

	/// Whether the headers show the file to be cut short.
	#[must_use]
	pub fn is_truncated(&self) -> bool {
		!self.truncation.is_empty()
	}

	/// The reason `part` is missing from this report, if it is.
	#[must_use]
	pub fn why_unread(&self, part: Part) -> Option<Reason> {
		self.unread
			.iter()
			.find(|unread| unread.part == part)
			.map(|unread| unread.reason)
	}

	pub(super) fn note_unread(&mut self, part: Part, reason: Reason) {
		if self.why_unread(part).is_none() {
			self.unread.push(Unread { part, reason });
		}
	}

	pub(super) fn note_truncation(&mut self, finding: Truncation) {
		// A SeekHead can hold thousands of entries, all of them past the end
		if self.truncation.len() < super::MAX_FINDINGS {
			self.truncation.push(finding);
		}
	}
}

/// One part a report lacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unread {
	pub part: Part,
	pub reason: Reason,
}

/// The parts of a report that can be missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Part {
	/// [`Media::duration`].
	Duration,
	/// [`Media::tracks`], as a whole or from some track on.
	Tracks,
	/// [`Media::expected_len`], and the check of where the file's elements or boxes end against
	/// the length of the file.
	ExpectedLen,
}

/// Why a part is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Reason {
	/// The file does not carry it where it belongs.
	Absent,
	/// The file is fragmented: its movie header gives no duration, the fragments would have to be
	/// walked for one, and this reader does not walk them.
	Fragmented,
	/// The file gives no size to check against: a Matroska Segment of unknown size, or a last MP4
	/// box that runs "to the end of the file".
	UnknownSize,
	/// The value is there and cannot be right: a time scale of zero, a duration that is not a
	/// number, a box version this reader does not know.
	Invalid,
	/// It would lie past the end of the file: the file points at it there, or is cut short
	/// before the place it belongs.
	PastEnd,
	/// It is not in front of the media data and the file has no index entry for it.
	NotIndexed,
	/// The walk through the rest of the file, which goes on past the media data to check where
	/// elements and boxes end and to find headers written behind it, stopped at its share of the
	/// budget: half of each. Whatever lies further on was neither checked nor searched.
	Budget,
	/// The reading stopped before it got there; [`Reading::Partial`] says why.
	Stopped,
}

/// A sign that a file is shorter than it was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Truncation {
	/// A top-level MP4 box of this type ends past the end of the file.
	BoxPastEnd { kind: [u8; 4], expected_len: u64 },
	/// The Matroska Segment has a known size and ends past the end of the file.
	SegmentPastEnd { expected_len: u64 },
	/// A top-level Matroska element with this id ends past the end of the file.
	ElementPastEnd { id: u32, expected_len: u64 },
	/// A `SeekHead` entry for the element with this id points at or past the end of the file.
	SeekPastEnd { id: u32, target: u64 },
	/// The header of a top-level Matroska element or MP4 box starts at `offset` and the file ends
	/// inside it. `expected_len` is the least the file must hold for the header to be whole, as
	/// far as the bytes that are there tell, so always more than the file has.
	HeaderPastEnd { offset: u64, expected_len: u64 },
}

impl Truncation {
	/// The shortest the whole file can be for this finding not to hold.
	#[must_use]
	pub fn implied_len(&self) -> u64 {
		match *self {
			Self::BoxPastEnd { expected_len, .. }
			| Self::SegmentPastEnd { expected_len }
			| Self::ElementPastEnd { expected_len, .. }
			| Self::HeaderPastEnd { expected_len, .. } => expected_len,
			Self::SeekPastEnd { target, .. } => target.saturating_add(1),
		}
	}
}

/// What a track carries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum TrackKind {
	Video,
	Audio,
	Subtitle,
	/// Chapters, timecode, metadata, buttons, or a type this reader has no name for.
	#[default]
	Other,
}

/// One track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
	/// The track's number in the file: Matroska's `TrackNumber`, MP4's `track_ID`.
	pub number: u64,
	pub kind: TrackKind,
	/// The codec as the file writes it: a Matroska codec id such as `V_MPEGH/ISO/HEVC`, or the
	/// four characters of an MP4 sample entry such as `hvc1`. Empty when the file gives none.
	pub codec_id: String,
	pub codec: Codec,
	pub language: Option<Language>,
	/// Matroska's `FlagDefault`. MP4 has no such flag; there it is the "enabled" bit of `tkhd`,
	/// which is what players go by.
	pub default: bool,
	/// Matroska's `FlagForced`. In MP4 only a `tx3g` text track can say it, with the "all samples
	/// are forced" display flag.
	pub forced: bool,
	/// Matroska's `Name`, or the `udta/name` box of an MP4 track.
	pub name: Option<String>,
	/// The coded picture size of a video track, in pixels.
	pub width: Option<u32>,
	pub height: Option<u32>,
	/// The channel count of an audio track, as the header gives it. MP4 headers often say 2 for
	/// codecs that describe their real layout in a box of their own, which this reader skips.
	pub channels: Option<u32>,
	/// The output sample rate of an audio track, in hertz.
	pub sample_rate: Option<u32>,
}
