//! What a downloaded file really is, without trusting its name.
//!
//! - [`sniff`] reads the first [`SNIFF_BYTES`] of a file and sets what its name claims
//!   ([`inspect_name`]) against what its bytes are ([`Content::detect`]), in a [`Verdict`].
//! - [`role`] says what a file is for inside a release folder, from its path alone, and
//!   [`is_sample_sized`] is the size rule to apply on top of it.
//!
//! The bytes are matched against fixed marks at fixed places; nothing is parsed and nothing is
//! sized by the file. A kind that has no mark in the first [`SNIFF_BYTES`] is not recognised:
//! ISO 9660 disc images, whose mark is at byte 32 769, raw AC-3 and DTS streams, and text in an
//! 8-bit code page, such as most `.nfo` files.
//!
//! ```
//! use octarr_healer::sniff::{Content, NameClass, NameIssue, Verdict, sniff};
//!
//! // A Windows program behind a name that reads as a video
//! let mut program = vec![0; 128];
//! program[..2].copy_from_slice(b"MZ");
//! program[0x3C] = 64;
//! program[64..68].copy_from_slice(b"PE\0\0");
//!
//! let found = sniff("Show.S01E01.1080p.mkv.exe", program.as_slice())?;
//!
//! assert_eq!(found.content, Some(Content::WindowsExecutable));
//! assert_eq!(found.name.class, NameClass::Executable);
//! assert_eq!(found.name.apparent, NameClass::Video);
//! assert!(found.name.issues.contains(&NameIssue::DoubleExtension { inner: NameClass::Video }));
//! assert_eq!(found.verdict, Verdict::Disguised);
//! # Ok::<(), std::io::Error>(())
//! ```

mod content;
mod name;
mod role;

#[cfg(test)]
mod tests;

use std::io::{self, ErrorKind, Read};

pub use content::{Content, Family};
pub use name::{NameClass, NameIssue, NameReport, inspect_name};
pub use role::{ExtraKind, Role, SAMPLE_FRACTION, SAMPLE_MAX_BYTES, is_sample_sized, role};

/// How much of a file [`sniff`] reads: one page. Every mark it looks for lies in the first
/// 512 bytes; the rest lets the text checks see a few lines.
pub const SNIFF_BYTES: usize = 4096;

/// A file shorter than this that matches nothing is too short to tell: the longest mark at the
/// start of a file, a Windows shortcut's, is 20 bytes.
pub const MIN_BYTES: usize = 20;

/// How often in a row a read that reports [`ErrorKind::Interrupted`] is tried again.
const INTERRUPTED_RETRIES: u32 = 16;

/// How what a name claims and what the bytes are compare.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Verdict {
	/// The bytes are what the name says, or the name says nothing.
	Consistent,
	/// The bytes are something else than the name says, and nothing that runs or unpacks.
	Mismatch,
	/// The dangerous case: the bytes are a program under any name but a program's, or an
	/// archive under the name of media; or the name reads as media to a person while the system
	/// will run it (`episode.mkv.exe`, a right-to-left override), whatever the bytes.
	Disguised,
	/// The bytes match no kind this module knows.
	UnknownContent,
	/// The file has no bytes.
	Empty,
	/// Fewer than [`MIN_BYTES`] bytes that match nothing.
	TooShort,
}

/// What [`sniff`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sniff {
	pub name: NameReport,
	/// `None` when the bytes match no known kind.
	pub content: Option<Content>,
	pub verdict: Verdict,
	/// How many bytes were looked at, [`SNIFF_BYTES`] at most.
	pub bytes_read: usize,
}

/// Reads up to [`SNIFF_BYTES`] of `reader` and judges them against `name`, the file's name
/// without its folders. A name that is not UTF-8 is passed lossily converted.
///
/// # Errors
///
/// Only what the reader itself returns.
pub fn sniff<R: Read>(name: &str, mut reader: R) -> io::Result<Sniff> {
	let mut head = [0; SNIFF_BYTES];
	let mut filled = 0;
	let mut interruptions = 0;

	while let Some(rest) = head.get_mut(filled..).filter(|rest| !rest.is_empty()) {
		match reader.read(rest) {
			Ok(0) => break,
			Ok(count) => {
				filled = filled.saturating_add(count).min(SNIFF_BYTES);
				interruptions = 0;
			}
			Err(error)
				if error.kind() == ErrorKind::Interrupted
					&& interruptions < INTERRUPTED_RETRIES =>
			{
				interruptions += 1;
			}
			Err(error) => return Err(error),
		}
	}

	Ok(sniff_bytes(name, head.get(..filled).unwrap_or_default()))
}

/// [`sniff`] for bytes already in memory: the first [`SNIFF_BYTES`] of `head` are looked at.
#[must_use]
pub fn sniff_bytes(name: &str, head: &[u8]) -> Sniff {
	let head = head.get(..SNIFF_BYTES).unwrap_or(head);
	let name = inspect_name(name);
	let content = Content::detect(head);

	Sniff {
		verdict: verdict(&name, content, head.len()),
		name,
		content,
		bytes_read: head.len(),
	}
}

fn verdict(name: &NameReport, content: Option<Content>, len: usize) -> Verdict {
	if len == 0 {
		return Verdict::Empty;
	}

	let family = content.map(Content::family);
	let dressed_up = name.class == NameClass::Executable && name.apparent.is_media();

	match family {
		Some(Family::Executable) if name.class != NameClass::Executable || dressed_up => {
			Verdict::Disguised
		}
		Some(Family::Archive) if name.apparent.is_media() => Verdict::Disguised,
		_ if dressed_up => Verdict::Disguised,
		None if len < MIN_BYTES => Verdict::TooShort,
		None => Verdict::UnknownContent,
		Some(family) if fits(name.class, content, family) => Verdict::Consistent,
		Some(_) => Verdict::Mismatch,
	}
}

/// Whether bytes of this kind can honestly carry a name of this class.
fn fits(class: NameClass, content: Option<Content>, family: Family) -> bool {
	let container = |kinds: &[Content]| content.is_some_and(|content| kinds.contains(&content));

	match class {
		NameClass::Video => family == Family::Video || container(&[Content::Ogg]),
		// `.mka`, `.m4a`
		NameClass::Audio => {
			family == Family::Audio || container(&[Content::Matroska, Content::Mp4])
		}
		// `.mks`, and `VobSub`'s `.sub`, which is a program stream
		NameClass::Subtitle => {
			matches!(family, Family::Subtitle | Family::Text)
				|| container(&[Content::Matroska, Content::MpegPs])
		}
		NameClass::Image => family == Family::Image,
		NameClass::Archive => family == Family::Archive,
		// `.jar` and `.apk` are ZIP files, `.bat` and `.ps1` text
		NameClass::Executable => {
			matches!(family, Family::Executable | Family::Archive | Family::Text)
		}
		NameClass::Metadata => matches!(family, Family::Text | Family::Subtitle),
		NameClass::Other => true,
	}
}
