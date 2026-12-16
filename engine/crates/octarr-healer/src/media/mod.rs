//! What a video file says about itself: container, duration, tracks and languages, read from the
//! headers of Matroska, `WebM`, MP4 and `QuickTime` files.
//!
//! The files come from the internet and are read before anything else has looked at them, so
//! every one is treated as built to break its reader. Nothing a file says is followed without a
//! check, and one reading costs at most the budget below however large the file is and whatever
//! it claims:
//!
//! | Budget                | Limit                | What it bounds                                 |
//! | --------------------- | -------------------- | ---------------------------------------------- |
//! | [`MAX_BYTES_READ`]    | 4 MiB                | Bytes taken from the reader                    |
//! | [`MAX_SEEKS`]         | 512                  | Seeks asked of the reader                      |
//! | [`MAX_ELEMENTS`]      | 16 384               | Element and box headers read                   |
//! | [`MAX_DEPTH`]         | 8                    | How deep the reader goes into nested elements  |
//! | [`MAX_TRACKS`]        | 128                  | Tracks in the report                           |
//! | [`MAX_BUFFER_BYTES`]  | 4 KiB                | The one buffer the file is read through        |
//! | [`MAX_TEXT_BYTES`]    | 256                  | Any string in the report                       |
//! | [`MAX_SEEK_HEADS`]    | 4                    | Distinct Matroska `SeekHead` elements          |
//!
//! Running out of a budget is an answer, not an error: [`Reading::Partial`] with what was read
//! and the [`Limit`] that ended it. Sizes and offsets from the file are added with saturating or
//! checked arithmetic and compared with the file's length before they are used; no buffer and no
//! collection is sized by a number from the file. The reader moves forward through each structure
//! and jumps only where a Matroska `SeekHead` sends it, to each target once. Once it has the
//! headers, it goes on through the top-level elements or boxes only to check where they end,
//! by their sizes and without entering them, and stops that check at half of each budget.
//!
//! [`read`] takes any `Read + Seek` and the file's length, makes no file-system call and never
//! blocks on anything but the reader, so run it on a blocking thread.
//!
//! ```
//! use std::io::Cursor;
//!
//! use octarr_healer::media::{Part, Reading, Reason, Truncation, read};
//!
//! // A file that starts as MP4 and whose media data box says it is 64 KiB long, in 24 bytes.
//! let mut file = Vec::new();
//! file.extend_from_slice(&16_u32.to_be_bytes());
//! file.extend_from_slice(b"ftypisom");
//! file.extend_from_slice(&[0, 0, 2, 0]);
//! file.extend_from_slice(&65_536_u32.to_be_bytes());
//! file.extend_from_slice(b"mdat");
//!
//! let len = file.len() as u64;
//! let Reading::Complete(media) = read(Cursor::new(file), len)? else {
//!     panic!("the headers read to their end");
//! };
//!
//! assert!(media.is_truncated());
//! assert_eq!(
//!     media.truncation,
//!     [Truncation::BoxPastEnd { kind: *b"mdat", expected_len: 16 + 65_536 }]
//! );
//! // The track list of this file would have come after the media data.
//! assert_eq!(media.why_unread(Part::Tracks), Some(Reason::PastEnd));
//! assert!(media.usage.bytes_read <= 24);
//! # Ok::<(), std::io::Error>(())
//! ```

mod codec;
mod language;
mod matroska;
mod model;
mod mp4;
mod source;

#[cfg(test)]
mod tests;

use std::io::{self, Read, Seek};

pub use codec::Codec;
pub use language::{Language, LanguageCode, LanguageSource};
pub use model::{
	Container, Limit, Media, Part, Reading, Reason, Stop, Track, TrackKind, Truncation, Unread,
	Usage,
};
use source::{Halt, Source};

/// The most bytes one reading takes from the reader. The headers of a real file come to tens of
/// kilobytes, a few hundred when its tracks are many and each read lands in a new place; this is
/// an order of magnitude above that and still a burst a slow disk serves in well under a second.
pub const MAX_BYTES_READ: u64 = 4 * 1024 * 1024;

/// The most seeks one reading asks of the reader. An MP4 track costs up to four, one for each
/// large sample table skipped, so a file of thirty tracks needs some hundred and twenty. A seek
/// costs a buffer of bytes as well, so this ends a reading that jumps around at half of
/// [`MAX_BYTES_READ`]; only one that reads in order can use the whole of that.
pub const MAX_SEEKS: u32 = 512;

/// The most element or box headers one reading looks at. A track is some twenty to forty of
/// them, so a file at the track limit needs about a third of this.
pub const MAX_ELEMENTS: u32 = 16_384;

/// How deep into nested elements the reader goes. The paths it follows are fixed, seven deep in
/// MP4 (`moov/trak/mdia/minf/stbl/stsd` and the entry) and four in Matroska; what is nested
/// anywhere else is skipped by its size, never entered.
pub const MAX_DEPTH: u8 = 8;

/// The most tracks a report holds. Files with dozens of subtitle tracks exist; files with more
/// than a hundred tracks do not.
pub const MAX_TRACKS: usize = 128;

/// The size of the buffer the file is read through, and so the most the reader is ever asked
/// for at once: one page.
pub const MAX_BUFFER_BYTES: usize = 4096;

/// The longest string a report holds, in bytes: track names, codec ids and language tags are cut
/// here, on a character boundary. No real one is close to it.
pub const MAX_TEXT_BYTES: usize = 256;

/// The most distinct Matroska `SeekHead` elements one reading visits. Files have one, or a short
/// first one that points at a second; more than a few is a chain built to be followed.
pub const MAX_SEEK_HEADS: usize = 4;

/// The most truncation findings a report holds.
const MAX_FINDINGS: usize = 16;

/// Reads the headers of the file behind `reader`, which is `len` bytes long.
///
/// The length is the caller's word for where the file ends: nothing past it is read, and a
/// reader that ends before it reads as a file cut short.
///
/// # Errors
///
/// Only what the reader itself returns. Everything a file can do wrong is a [`Reading`].
pub fn read<R: Read + Seek>(reader: R, len: u64) -> io::Result<Reading> {
	let mut source = Source::new(reader, len);
	let (magic, kind) = match source.read_array::<8>() {
		Ok([m0, m1, m2, m3, kind @ ..]) => ([m0, m1, m2, m3], kind),
		Err(Halt::Io(error)) => return Err(error),
		// Shorter than the shortest header of either format
		Err(_) => return Ok(Reading::Unrecognised),
	};

	source.seek(0);

	let mut media;
	let result = if magic == matroska::MAGIC {
		media = Media::new(Container::Matroska);
		matroska::read(&mut source, &mut media)
	} else if mp4::starts_with(kind) {
		media = Media::new(Container::QuickTime);
		mp4::read(&mut source, &mut media)
	} else {
		return Ok(Reading::Unrecognised);
	};

	media.usage = source.usage();

	match result {
		Ok(()) => Ok(Reading::Complete(media)),
		Err(Halt::Stop(stop)) => Ok(Reading::Partial { media, stop }),
		Err(Halt::Io(error)) => Err(error),
		Err(Halt::Unrecognised) => Ok(Reading::Unrecognised),
	}
}

/// A float from a file as the whole number it should be: a sample rate. `None` for what is not a
/// number, is negative or does not fit.
fn whole_number(value: f64) -> Option<u32> {
	let rounded = value.round();

	#[expect(
		clippy::cast_possible_truncation,
		clippy::cast_sign_loss,
		reason = "the value was just checked to be whole and inside the range of the type"
	)]
	(rounded >= 0.0 && rounded <= f64::from(u32::MAX)).then_some(rounded as u32)
}
