//! The only door between a container reader and the file: every byte, seek and element goes
//! through [`Source`], which counts them against the budget.
//!
//! The source keeps one window of [`MAX_BUFFER_BYTES`] over the file. A read is served from the
//! window; a read outside it moves the window, which costs one seek (when the file is not already
//! standing there or just short of there) and one window of bytes. Moving the position itself
//! costs nothing: skipping ten elements and reading the eleventh is one seek, not ten.

use std::io::{self, ErrorKind, Read, Seek, SeekFrom};

use super::{
	Limit, MAX_BUFFER_BYTES, MAX_BYTES_READ, MAX_DEPTH, MAX_ELEMENTS, MAX_SEEKS, MAX_TEXT_BYTES,
	Stop, Usage,
};

/// How often in a row a read that reports [`ErrorKind::Interrupted`] is tried again before the
/// interruption is passed on as the error it is. A signal interrupts a read once or twice; a
/// reader that answers this way forever must not hang the caller.
const INTERRUPTED_RETRIES: u32 = 16;

/// Why a reader gave up.
#[derive(Debug)]
pub(super) enum Halt {
	/// The file is to blame, or the budget: the caller gets what was read so far.
	Stop(Stop),
	/// The reader under the source failed: the caller gets the error.
	Io(io::Error),
	/// The file is not of the container it first looked like.
	Unrecognised,
}

impl From<Stop> for Halt {
	fn from(stop: Stop) -> Self {
		Self::Stop(stop)
	}
}

/// A file behind its budget.
pub(super) struct Source<R> {
	reader: R,
	len: u64,
	/// Where the next read is taken from. Moving it reads nothing.
	position: u64,
	/// Where the reader itself stands; unknown until the first seek.
	reader_at: Option<u64>,
	window: [u8; MAX_BUFFER_BYTES],
	window_start: u64,
	window_len: usize,
	usage: Usage,
}

impl<R: Read + Seek> Source<R> {
	pub(super) fn new(reader: R, len: u64) -> Self {
		Self {
			reader,
			len,
			position: 0,
			reader_at: None,
			window: [0; MAX_BUFFER_BYTES],
			window_start: 0,
			window_len: 0,
			usage: Usage::default(),
		}
	}

	/// The length of the file, as the caller gave it.
	pub(super) fn len(&self) -> u64 {
		self.len
	}

	pub(super) fn position(&self) -> u64 {
		self.position
	}

	pub(super) fn usage(&self) -> Usage {
		self.usage
	}

	/// Moves to `position` without touching the file. A position past the end is allowed; the
	/// read that follows it is what fails.
	pub(super) fn seek(&mut self, position: u64) {
		self.position = position;
	}

	/// Counts one element or box against the budget. Readers call it once per header they read.
	pub(super) fn visit(&mut self) -> Result<(), Halt> {
		if self.usage.elements >= MAX_ELEMENTS {
			return Err(Stop::Budget(Limit::Elements).into());
		}

		self.usage.elements += 1;

		Ok(())
	}

	/// The next `N` bytes.
	pub(super) fn read_array<const N: usize>(&mut self) -> Result<[u8; N], Halt> {
		let mut bytes = [0; N];
		self.read_into(&mut bytes)?;

		Ok(bytes)
	}

	/// Fills `out` from the current position. Nothing past the file's length is ever asked of the
	/// reader, so a size the file made up fails here, before any byte is read for it.
	pub(super) fn read_into(&mut self, out: &mut [u8]) -> Result<(), Halt> {
		let wanted = u64::try_from(out.len()).unwrap_or(u64::MAX);
		let fits = self
			.position
			.checked_add(wanted)
			.is_some_and(|end| end <= self.len);

		if !fits {
			return Err(Stop::UnexpectedEnd.into());
		}

		let mut filled = 0;

		while filled < out.len() {
			let available = self.window_at(self.position)?;
			let rest = out.get_mut(filled..).unwrap_or_default();
			let count = available.len().min(rest.len());

			for (to, from) in rest.iter_mut().zip(available) {
				*to = *from;
			}

			filled += count;
			self.position += u64::try_from(count).unwrap_or(u64::MAX);
		}

		Ok(())
	}

	/// A string of `size` bytes at the current position, up to its first NUL, which is how both
	/// formats pad a string. A string longer than [`MAX_TEXT_BYTES`] once decoded stops the
	/// reading: a codec id or a language tag cut short would be a different one.
	pub(super) fn read_text(&mut self, size: u64) -> Result<String, Halt> {
		let whole = self
			.position
			.checked_add(size)
			.is_some_and(|end| end <= self.len);

		if !whole {
			return Err(Stop::UnexpectedEnd.into());
		}

		// One byte past the budget tells a string at the budget from one longer
		let mut bytes = [0; MAX_TEXT_BYTES + 1];
		let kept = usize::try_from(size).map_or(bytes.len(), |size| size.min(bytes.len()));
		let target = bytes.get_mut(..kept).unwrap_or_default();
		self.read_into(target)?;

		text(target).ok_or(Halt::Stop(Stop::Budget(Limit::Text)))
	}

	/// Whether the reading has used less than half of each budget. Once what a report needs is
	/// read, the walk that only checks the file's layout goes on while this holds, so that it
	/// never turns a complete reading into a partial one.
	pub(super) fn spare(&self) -> bool {
		self.usage.bytes_read < MAX_BYTES_READ / 2
			&& self.usage.seeks < MAX_SEEKS / 2
			&& self.usage.elements < MAX_ELEMENTS / 2
	}

	/// The bytes of the window from `position` on, at least one, moving the window when it does
	/// not hold that position.
	fn window_at(&mut self, position: u64) -> Result<&[u8], Halt> {
		let held = position
			.checked_sub(self.window_start)
			.and_then(|offset| usize::try_from(offset).ok())
			.filter(|offset| *offset < self.window_len);

		let offset = if let Some(offset) = held {
			offset
		} else {
			// A short hop forward lands in the bytes the reader would hand over next anyway:
			// taking them in order is cheaper than a seek, and a file of many small skipped
			// elements reads like one stream
			let ahead = self
				.reader_at
				.and_then(|at| position.checked_sub(at))
				.and_then(|ahead| usize::try_from(ahead).ok())
				.filter(|ahead| *ahead < MAX_BUFFER_BYTES);

			if let (Some(at), Some(ahead)) = (self.reader_at, ahead) {
				self.fill(at)?;
				ahead
			} else {
				self.fill(position)?;
				0
			}
		};

		self.window
			.get(offset..self.window_len)
			.filter(|bytes| !bytes.is_empty())
			.ok_or(Halt::Stop(Stop::UnexpectedEnd))
	}

	/// Moves the window to start at `position` and fills it, up to the end of the file.
	fn fill(&mut self, position: u64) -> Result<(), Halt> {
		let left = self.len.saturating_sub(position);
		let wanted =
			usize::try_from(left).map_or(MAX_BUFFER_BYTES, |left| left.min(MAX_BUFFER_BYTES));

		if wanted == 0 {
			return Err(Stop::UnexpectedEnd.into());
		}

		let wanted_bytes = u64::try_from(wanted).unwrap_or(u64::MAX);

		if self.usage.bytes_read.saturating_add(wanted_bytes) > MAX_BYTES_READ {
			return Err(Stop::Budget(Limit::BytesRead).into());
		}

		if self.reader_at != Some(position) {
			if self.usage.seeks >= MAX_SEEKS {
				return Err(Stop::Budget(Limit::Seeks).into());
			}

			self.usage.seeks += 1;
			// The window no longer says where the reader stands if the seek fails halfway
			self.reader_at = None;
			self.window_len = 0;

			let reached = self
				.reader
				.seek(SeekFrom::Start(position))
				.map_err(Halt::Io)?;

			if reached != position {
				return Err(Halt::Io(io::Error::other(
					"the reader did not seek where it was told to",
				)));
			}
		}

		let mut filled = 0;
		let mut interruptions = 0;

		while filled < wanted {
			let target = self.window.get_mut(filled..wanted).unwrap_or_default();

			match self.reader.read(target) {
				Ok(0) => break,
				// A reader that claims more than it was given room for is broken, not short
				Ok(count) if count > target.len() => {
					return Err(Halt::Io(io::Error::other(
						"the reader returned more bytes than it was asked for",
					)));
				}
				Ok(count) => {
					filled += count;
					interruptions = 0;
				}
				Err(error)
					if error.kind() == ErrorKind::Interrupted
						&& interruptions < INTERRUPTED_RETRIES =>
				{
					interruptions += 1;
				}
				Err(error) => {
					self.reader_at = None;
					self.window_len = 0;

					return Err(Halt::Io(error));
				}
			}
		}

		let filled_bytes = u64::try_from(filled).unwrap_or(u64::MAX);
		self.usage.bytes_read = self.usage.bytes_read.saturating_add(filled_bytes);
		self.window_start = position;
		self.window_len = filled;
		self.reader_at = Some(position.saturating_add(filled_bytes));

		if filled == 0 {
			// The file is shorter than the length the caller gave
			return Err(Stop::UnexpectedEnd.into());
		}

		Ok(())
	}
}

/// One level deeper into the file's structure. The readers descend along fixed paths, so the
/// deepest descent is known when they are written; this is the guard that keeps a later change
/// from recursing as deep as a file tells it to.
pub(super) fn deeper(depth: u8) -> Result<u8, Halt> {
	if depth >= MAX_DEPTH {
		return Err(Stop::Budget(Limit::Depth).into());
	}

	Ok(depth + 1)
}

/// Bytes as text: up to the first NUL, with each run that is not UTF-8 replaced by U+FFFD.
/// `None` when the text, decoded, is longer than [`MAX_TEXT_BYTES`]: the string grows a piece at
/// a time and stops at the budget, so nothing larger is ever allocated.
pub(super) fn text(bytes: &[u8]) -> Option<String> {
	let written = bytes.split(|byte| *byte == 0).next().unwrap_or_default();
	let mut text = String::new();

	for chunk in written.utf8_chunks() {
		push_within_budget(&mut text, chunk.valid())?;

		if !chunk.invalid().is_empty() {
			push_within_budget(&mut text, "\u{FFFD}")?;
		}
	}

	Some(text)
}

fn push_within_budget(text: &mut String, piece: &str) -> Option<()> {
	let fits = text
		.len()
		.checked_add(piece.len())
		.is_some_and(|len| len <= MAX_TEXT_BYTES);

	fits.then(|| text.push_str(piece))
}
