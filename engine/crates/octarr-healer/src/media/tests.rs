//! Tests that read whole files. Every file is built here, byte by byte, by the builders in
//! [`ebml`] and [`boxes`]; none is a real one and none comes from disk.

mod boxes;
mod ebml;
mod hostile;
mod matroska;
mod mp4;
mod properties;

use std::io::{self, Cursor, Read, Seek, SeekFrom};

use super::*;

/// A reader that counts what is asked of it.
struct Counting<R> {
	inner: R,
	bytes: u64,
	seeks: u32,
	/// The largest buffer it was ever handed to fill.
	largest_read: usize,
}

impl<R> Counting<R> {
	fn new(inner: R) -> Self {
		Self {
			inner,
			bytes: 0,
			seeks: 0,
			largest_read: 0,
		}
	}
}

impl<R: Read> Read for Counting<R> {
	fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
		let count = self.inner.read(buffer)?;
		self.bytes += size(count);
		self.largest_read = self.largest_read.max(buffer.len());

		Ok(count)
	}
}

impl<R: Seek> Seek for Counting<R> {
	fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
		self.seeks += 1;

		self.inner.seek(to)
	}
}

/// A length in memory as a length in a file.
fn size(len: usize) -> u64 {
	u64::try_from(len).unwrap_or(u64::MAX)
}

/// Reads `file` and checks that the reading stayed inside every budget, measured from outside by
/// a counting reader and from inside by the report.
fn reading(file: &[u8]) -> Reading {
	reading_as(file, size(file.len()))
}

/// Reads `file` as if it were `len` bytes long.
fn reading_as(file: &[u8], len: u64) -> Reading {
	let mut reader = Counting::new(Cursor::new(file));
	let reading = read(&mut reader, len).unwrap_or_else(|error| panic!("{error}"));

	assert!(
		reader.bytes <= MAX_BYTES_READ,
		"{} bytes read",
		reader.bytes
	);
	assert!(reader.seeks <= MAX_SEEKS, "{} seeks", reader.seeks);
	assert!(
		reader.largest_read <= MAX_BUFFER_BYTES,
		"{}",
		reader.largest_read
	);

	if let Some(media) = reading.media() {
		assert_eq!(media.usage.bytes_read, reader.bytes);
		assert_eq!(media.usage.seeks, reader.seeks);
		assert!(media.usage.elements <= MAX_ELEMENTS);
		assert!(media.tracks.len() <= MAX_TRACKS);
		assert!(media.truncation.len() <= MAX_FINDINGS);
		assert!(media.unread.len() <= 3, "{:?}", media.unread);

		for track in &media.tracks {
			let texts = [
				Some(&track.codec_id),
				track.name.as_ref(),
				track.language.as_ref().map(|language| &language.raw),
			];

			for text in texts.into_iter().flatten() {
				assert!(text.len() <= MAX_TEXT_BYTES, "{} bytes of text", text.len());
			}
		}
	}

	reading
}

/// The report of a file whose headers read to their end.
fn complete(file: &[u8]) -> Media {
	match reading(file) {
		Reading::Complete(media) => media,
		other => panic!("not complete: {other:?}"),
	}
}

/// The report of a file whose reading stopped early, and why it stopped.
fn partial(file: &[u8]) -> (Media, Stop) {
	match reading(file) {
		Reading::Partial { media, stop } => (media, stop),
		other => panic!("not partial: {other:?}"),
	}
}

/// The track with this number.
fn track(media: &Media, number: u64) -> &Track {
	media
		.tracks
		.iter()
		.find(|track| track.number == number)
		.unwrap_or_else(|| panic!("no track {number} in {:?}", media.tracks))
}

fn code(track: &Track) -> Option<String> {
	track
		.language
		.as_ref()
		.and_then(|language| language.code)
		.map(|code| code.to_string())
}

#[test]
fn takes_neither_format_for_anything_else() {
	let files: [&[u8]; 6] = [
		b"",
		b"\x1A\x45\xDF",
		b"\x00\x00\x00\x18ftyp",
		b"MZ\x90\x00\x03\x00\x00\x00\x04\x00\x00\x00",
		b"RIFF\x24\x00\x00\x00AVI LIST",
		b"\x00\x00\x00\x10styp\x00\x00\x00\x00\x00\x00\x00\x00",
	];

	let readings = files.map(reading);

	for (index, reading) in readings.iter().enumerate() {
		// The first eight bytes of an MP4 file are one, if one that ends inside its first box
		if index == 2 {
			assert!(
				matches!(
					reading,
					Reading::Partial {
						stop: Stop::UnexpectedEnd,
						..
					}
				),
				"{reading:?}"
			);
		} else {
			assert_eq!(*reading, Reading::Unrecognised, "file {index}");
		}
	}
}

#[test]
fn passes_on_what_the_reader_fails_with() {
	struct Broken;

	impl Read for Broken {
		fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
			Err(io::Error::other("the disk is gone"))
		}
	}

	impl Seek for Broken {
		fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
			Ok(0)
		}
	}

	let result = read(Broken, 4096);

	assert_eq!(
		result.map_err(|error| error.to_string()),
		Err("the disk is gone".to_owned())
	);
}

#[test]
fn gives_up_on_a_reader_that_is_interrupted_forever() {
	struct Interrupted(u32);

	impl Read for Interrupted {
		fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
			self.0 += 1;

			Err(io::ErrorKind::Interrupted.into())
		}
	}

	impl Seek for Interrupted {
		fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
			Ok(0)
		}
	}

	let mut reader = Interrupted(0);
	let result = read(&mut reader, 4096);

	assert_eq!(
		result.map_err(|error| error.kind()),
		Err(io::ErrorKind::Interrupted)
	);
	assert!(reader.0 < 100, "{} reads", reader.0);
}

#[test]
fn rides_out_an_interruption_or_two() {
	struct Stuttering {
		inner: Cursor<Vec<u8>>,
		interruptions_left: u32,
	}

	impl Read for Stuttering {
		fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
			if self.interruptions_left > 0 {
				self.interruptions_left -= 1;

				return Err(io::ErrorKind::Interrupted.into());
			}

			self.inner.read(buffer)
		}
	}

	impl Seek for Stuttering {
		fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
			self.inner.seek(to)
		}
	}

	let file = boxes::file(&[boxes::Track::video(1, *b"avc1", 1920, 1080)]);
	let len = size(file.len());
	let reader = Stuttering {
		inner: Cursor::new(file),
		interruptions_left: 3,
	};

	let result = read(reader, len);

	assert!(matches!(result, Ok(Reading::Complete(_))), "{result:?}");
}

#[test]
fn stops_descending_at_the_depth_limit() {
	let mut depth = 0;

	for _ in 0..MAX_DEPTH {
		depth = source::deeper(depth).unwrap_or_else(|halt| panic!("{halt:?}"));
	}

	let deeper = source::deeper(depth);

	assert_eq!(depth, MAX_DEPTH);
	assert!(
		matches!(deeper, Err(Halt::Stop(Stop::Budget(Limit::Depth)))),
		"{deeper:?}"
	);
}

#[test]
fn decodes_text_only_inside_the_budget() {
	let at_budget = "é".repeat(MAX_TEXT_BYTES / 2);
	let past_budget = "é".repeat(MAX_TEXT_BYTES / 2 + 1);
	// Each byte that is not UTF-8 becomes three
	let undecodable = [0xFF; MAX_TEXT_BYTES / 3 + 1];

	let decoded = source::text(at_budget.as_bytes());
	let too_long = source::text(past_budget.as_bytes());
	let replaced = source::text(&undecodable);
	let padded = source::text(b"und\0\0\0junk");
	let broken = source::text(b"Caf\xC3");

	assert_eq!(decoded, Some(at_budget));
	assert_eq!(too_long, None);
	assert_eq!(replaced, None);
	assert_eq!(padded.as_deref(), Some("und"));
	assert_eq!(broken.as_deref(), Some("Caf\u{FFFD}"));
}

#[test]
fn takes_a_sample_rate_only_when_it_is_one() {
	let rows = [
		(48_000.0, Some(48_000)),
		(44_099.6, Some(44_100)),
		(0.0, Some(0)),
		(-1.0, None),
		(f64::NAN, None),
		(f64::INFINITY, None),
		(1e12, None),
	];

	for (value, expected) in rows {
		assert_eq!(whole_number(value), expected, "{value}");
	}
}
