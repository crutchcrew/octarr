//! Tables over every mark, every name rule and every role, and properties over any input. Every
//! file is a few bytes made up here; every name is invented.

use std::io::{self, Read};

use proptest::collection::vec;
use proptest::prelude::*;

use super::*;

/// `len` bytes that start with `start`, the rest filled with spaces: text unless the start says
/// otherwise.
fn padded(start: &[u8], len: usize) -> Vec<u8> {
	let mut bytes = start.to_vec();
	bytes.resize(len.max(start.len()), b' ');

	bytes
}

/// `len` bytes of zeros with `magic` written at `offset`.
fn placed(offset: usize, magic: &[u8], len: usize) -> Vec<u8> {
	let mut bytes = vec![0; len.max(offset + magic.len())];

	for (target, byte) in bytes.iter_mut().skip(offset).zip(magic) {
		*target = *byte;
	}

	bytes
}

/// The fields a DOS program header opens with: 144 bytes in the last page, 3 pages, no
/// relocations, a header of 4 paragraphs, and memory wanted.
const DOS_HEADER: &[u8] = b"MZ\x90\x00\x03\x00\x00\x00\x04\x00\x00\x00\xFF\xFF\x00\x00";

/// A DOS program whose PE offset is in what was read and finds DOS code there, not a PE header.
fn dos_program() -> Vec<u8> {
	let mut bytes = placed(0, DOS_HEADER, 256);

	for (target, byte) in bytes.iter_mut().skip(0x3C).zip([0x40, 0, 0, 0]) {
		*target = byte;
	}

	for (target, byte) in bytes
		.iter_mut()
		.skip(0x40)
		.zip(b"\x0E\x1F\xBA\x0E\x00\xB4\x09\xCD\x21")
	{
		*target = *byte;
	}

	bytes
}

/// A Windows program header with its PE signature at 64.
fn portable_executable() -> Vec<u8> {
	let mut bytes = placed(0, DOS_HEADER, 256);

	for (target, byte) in bytes.iter_mut().skip(0x3C).zip([64, 0, 0, 0]) {
		*target = byte;
	}

	for (target, byte) in bytes.iter_mut().skip(64).zip(b"PE\0\0") {
		*target = *byte;
	}

	bytes
}

/// Transport stream packets of `size` bytes, the first sync byte at `first`.
fn packets(first: usize, size: usize) -> Vec<u8> {
	let mut bytes = vec![0xFF; first + 3 * size];

	for index in 0..3 {
		if let Some(byte) = bytes.get_mut(first + index * size) {
			*byte = 0x47;
		}
	}

	bytes
}

#[test]
fn knows_every_binary_mark() {
	let rows: Vec<(Vec<u8>, Option<Content>)> = vec![
		(placed(0, b"\x1A\x45\xDF\xA3", 64), Some(Content::Matroska)),
		(
			placed(0, b"\x00\x00\x00\x20ftypisom", 64),
			Some(Content::Mp4),
		),
		(placed(0, b"\x00\x00\x00\x08moov", 64), Some(Content::Mp4)),
		(
			placed(
				0,
				b"\x00\x00\x00\x01mdat\x00\x00\x00\x00\x00\x01\x00\x00",
				64,
			),
			Some(Content::Mp4),
		),
		(
			placed(0, b"\x00\x00\x00\x08wide\x00\x00\x10\x00mdat", 64),
			Some(Content::Mp4),
		),
		(placed(0, b"\x00\x00\x00\x00wide", 64), None),
		(placed(0, b"\x00\x00\x00\x04free", 64), None),
		(
			placed(0, b"RIFF\x00\x00\x00\x00AVI LIST", 64),
			Some(Content::Avi),
		),
		(packets(0, 188), Some(Content::MpegTs)),
		(packets(4, 192), Some(Content::MpegTs)),
		(placed(0, b"\x00\x00\x01\xBA", 64), Some(Content::MpegPs)),
		(placed(0, b"fLaC", 64), Some(Content::Flac)),
		(placed(0, b"OggS", 64), Some(Content::Ogg)),
		(
			placed(0, b"RIFF\x00\x00\x00\x00WAVEfmt ", 64),
			Some(Content::Wave),
		),
		(placed(0, b"ID3\x04", 64), Some(Content::Mp3)),
		(placed(0, b"\xFF\xFB\x90", 64), Some(Content::Mp3)),
		(placed(0, b"\xFF\xD8\xFF\xE0", 64), Some(Content::Jpeg)),
		(placed(0, b"\x89PNG\r\n\x1A\n", 64), Some(Content::Png)),
		(placed(0, b"GIF89a", 64), Some(Content::Gif)),
		(placed(0, b"GIF87a", 64), Some(Content::Gif)),
		(
			placed(0, b"RIFF\x00\x00\x00\x00WEBPVP8 ", 64),
			Some(Content::WebP),
		),
		(portable_executable(), Some(Content::WindowsExecutable)),
		// A DOS header whose PE offset lies past what was read
		(placed(0, DOS_HEADER, 32), Some(Content::WindowsExecutable)),
		// `MZ` whose PE offset is inside and finds no PE header: two letters of text
		(padded(b"MZ is a postal code", 128), Some(Content::Text)),
		(placed(0, b"\x7FELF\x02\x01\x01", 64), Some(Content::Elf)),
		(placed(0, b"\xCF\xFA\xED\xFE", 64), Some(Content::MachO)),
		(placed(0, b"\xFE\xED\xFA\xCE", 64), Some(Content::MachO)),
		(
			placed(0, b"\xCA\xFE\xBA\xBE\x00\x00\x00\x02", 64),
			Some(Content::MachO),
		),
		(placed(0, b"\xCA\xFE\xBA\xBF", 64), Some(Content::MachO)),
		(
			placed(0, b"\xCA\xFE\xBA\xBE\x00\x00\x00\x34", 64),
			Some(Content::JavaClass),
		),
		(padded(b"#!/bin/sh\nrm -rf ~\n", 64), Some(Content::Script)),
		(
			placed(
				0,
				b"\x4C\0\0\0\x01\x14\x02\0\0\0\0\0\xC0\0\0\0\0\0\0\x46",
				76,
			),
			Some(Content::WindowsShortcut),
		),
		(
			placed(0, b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1", 512),
			Some(Content::OleContainer),
		),
		(placed(0, b"PK\x03\x04\x14\x00", 64), Some(Content::Zip)),
		(placed(0, b"PK\x05\x06", 64), Some(Content::Zip)),
		(placed(0, b"PK\x07\x08", 64), Some(Content::Zip)),
		(placed(0, b"Rar!\x1A\x07\x00", 64), Some(Content::Rar4)),
		(placed(0, b"Rar!\x1A\x07\x01\x00", 64), Some(Content::Rar5)),
		(
			placed(0, b"7z\xBC\xAF\x27\x1C", 64),
			Some(Content::SevenZip),
		),
		(placed(0, b"\x1F\x8B\x08", 64), Some(Content::Gzip)),
		(placed(0, b"BZh9", 64), Some(Content::Bzip2)),
		(padded(b"BZh0", 64), Some(Content::Text)),
		(placed(0, b"\xFD7zXZ\x00", 64), Some(Content::Xz)),
		(placed(257, b"ustar\x0000", 1024), Some(Content::Tar)),
		(placed(257, b"ustar  \0", 1024), Some(Content::Tar)),
	];

	for (index, (bytes, expected)) in rows.iter().enumerate() {
		assert_eq!(Content::detect(bytes), *expected, "row {index}");
	}
}

#[test]
fn knows_every_text_mark() {
	let rows: Vec<(Vec<u8>, Option<Content>)> = vec![
		// An ISO 9660 image: its mark is past the bytes read, so the zeros match nothing
		(vec![0; SNIFF_BYTES], None),
		(
			b"1\n00:00:01,000 --> 00:00:02,000\nHello\n".to_vec(),
			Some(Content::SubRip),
		),
		(
			b"\xEF\xBB\xBF\r\n12\r\n00:01:00,000 --> 00:01:02,500\r\n".to_vec(),
			Some(Content::SubRip),
		),
		(
			b"WEBVTT\n\n00:01.000 --> 00:02.000\nHi\n".to_vec(),
			Some(Content::WebVtt),
		),
		(b"WEBVTT - with a title\n".to_vec(), Some(Content::WebVtt)),
		(b"WEBVTTX\n".to_vec(), Some(Content::Text)),
		(
			b"[Script Info]\nScriptType: v4.00+\n".to_vec(),
			Some(Content::Ass),
		),
		(b"[script info]\n".to_vec(), Some(Content::Ass)),
		(
			b"Release notes\n\tSource: invented\n".to_vec(),
			Some(Content::Text),
		),
		// The read ends in the middle of a character
		(b"Caf\xC3".to_vec(), Some(Content::Text)),
		(b"\xFF\xFEH\0i\0".to_vec(), Some(Content::Text)),
		(b"text with a \x00 NUL".to_vec(), None),
		(b"text with an \x1B escape".to_vec(), None),
		(b"\xC9\xCD\xBB code page art".to_vec(), None),
	];

	for (index, (bytes, expected)) in rows.iter().enumerate() {
		assert_eq!(Content::detect(bytes), *expected, "row {index}");
	}
}

#[test]
fn puts_every_kind_in_a_family() {
	let rows = [
		(Content::Matroska, Family::Video),
		(Content::MpegTs, Family::Video),
		(Content::Ogg, Family::Audio),
		(Content::WebP, Family::Image),
		(Content::Script, Family::Executable),
		(Content::OleContainer, Family::Executable),
		(Content::WindowsShortcut, Family::Executable),
		(Content::Tar, Family::Archive),
		(Content::Ass, Family::Subtitle),
		(Content::Text, Family::Text),
	];

	for (content, family) in rows {
		assert_eq!(content.family(), family, "{content:?}");
	}
}

#[test]
fn reads_every_class_of_extension() {
	let rows = [
		("Film.2020.1080p.mkv", NameClass::Video),
		("Film.webm", NameClass::Video),
		("episode.M2TS", NameClass::Video),
		("VTS_01_1.VOB", NameClass::Video),
		("Film.en.forced.srt", NameClass::Subtitle),
		("Film.sup", NameClass::Subtitle),
		("Film.idx", NameClass::Subtitle),
		("Film.ass", NameClass::Subtitle),
		("Film.flac", NameClass::Audio),
		("Film.dts", NameClass::Audio),
		("cover.jpg", NameClass::Image),
		("folder.JPEG", NameClass::Image),
		("poster.png", NameClass::Image),
		("film.rar", NameClass::Archive),
		("film.7z", NameClass::Archive),
		("film.tar.gz", NameClass::Archive),
		("film.iso", NameClass::Archive),
		("film.r00", NameClass::Archive),
		("film.s01", NameClass::Archive),
		("film.z01", NameClass::Archive),
		("film.001", NameClass::Archive),
		("film.zip.001", NameClass::Archive),
		("film.part01.rar", NameClass::Archive),
		("setup.exe", NameClass::Executable),
		("screen.scr", NameClass::Executable),
		("run.bat", NameClass::Executable),
		("run.cmd", NameClass::Executable),
		("command.com", NameClass::Executable),
		("installer.msi", NameClass::Executable),
		("script.ps1", NameClass::Executable),
		("script.vbs", NameClass::Executable),
		("script.js", NameClass::Executable),
		("tool.jar", NameClass::Executable),
		("Film.lnk", NameClass::Executable),
		("install.sh", NameClass::Executable),
		("app.apk", NameClass::Executable),
		("image.dmg", NameClass::Executable),
		("film.nfo", NameClass::Metadata),
		("readme.txt", NameClass::Metadata),
		("film.sfv", NameClass::Metadata),
		("film.srr", NameClass::Metadata),
		("film.unknown", NameClass::Other),
		("no extension", NameClass::Other),
		("", NameClass::Other),
		("film.", NameClass::Other),
		(".mkv", NameClass::Video),
	];

	for (name, class) in rows {
		let report = inspect_name(name);

		assert_eq!(report.class, class, "{name:?}");
		assert_eq!(report.apparent, class, "{name:?}");
	}
}

#[test]
fn marks_the_parts_of_split_archives() {
	let rows = [
		("film.r00", true),
		("film.r42", true),
		("film.001", true),
		("film.zip.001", true),
		("film.7z.002", true),
		("film.part01.rar", true),
		("film.part1.rar", true),
		("film.rar", false),
		("film.zip", false),
		("film.partial.rar", false),
		("film.part01.mkv", false),
	];

	for (name, split) in rows {
		assert_eq!(inspect_name(name).split_volume, split, "{name}");
	}
}

#[test]
fn reports_what_a_name_hides() {
	let rows: [(&str, NameClass, NameClass, &[NameIssue]); 14] = [
		(
			"episode.mkv.exe",
			NameClass::Executable,
			NameClass::Video,
			&[NameIssue::DoubleExtension {
				inner: NameClass::Video,
			}],
		),
		(
			"readme.txt.scr",
			NameClass::Executable,
			NameClass::Metadata,
			&[NameIssue::DoubleExtension {
				inner: NameClass::Metadata,
			}],
		),
		(
			"episode.mkv.exe. . .",
			NameClass::Executable,
			NameClass::Video,
			&[
				NameIssue::DoubleExtension {
					inner: NameClass::Video,
				},
				NameIssue::TrailingDotsOrSpaces,
			],
		),
		(
			"setup.exe  ",
			NameClass::Executable,
			NameClass::Executable,
			&[NameIssue::TrailingDotsOrSpaces],
		),
		(
			"Episode.MkV",
			NameClass::Video,
			NameClass::Video,
			&[NameIssue::MixedCaseExtension],
		),
		("EPISODE.MKV", NameClass::Video, NameClass::Video, &[]),
		// Shown as `episodeexe.mkv`
		(
			"episode\u{202E}vkm.exe",
			NameClass::Executable,
			NameClass::Video,
			&[NameIssue::BidiControls],
		),
		// The override ends before the extension: shown as `episode.mkv` backwards
		(
			"\u{202E}episode\u{202C}.mkv",
			NameClass::Video,
			NameClass::Video,
			&[NameIssue::BidiControls],
		),
		(
			"episode\u{2066}.mkv",
			NameClass::Video,
			NameClass::Video,
			&[NameIssue::BidiControls],
		),
		(
			"episode\u{0007}.mkv",
			NameClass::Video,
			NameClass::Video,
			&[NameIssue::ControlCharacters],
		),
		(
			"episode\n.mkv",
			NameClass::Video,
			NameClass::Video,
			&[NameIssue::ControlCharacters],
		),
		(
			"episode.mk\u{200B}v",
			NameClass::Other,
			NameClass::Other,
			&[NameIssue::InvisibleCharacters],
		),
		(
			"episode\u{2024}mkv",
			NameClass::Other,
			NameClass::Other,
			&[NameIssue::LookalikeDot],
		),
		// A download in progress: the inner extension shows through
		(
			"episode.mkv.part",
			NameClass::Other,
			NameClass::Video,
			&[NameIssue::DoubleExtension {
				inner: NameClass::Video,
			}],
		),
	];

	for (name, class, apparent, issues) in rows {
		let report = inspect_name(name);

		assert_eq!(
			(report.class, report.apparent, report.issues.as_slice()),
			(class, apparent, issues),
			"{name:?}"
		);
	}
}

#[test]
fn leaves_honest_names_alone() {
	let names = [
		"Film.2020.1080p.BluRay.x264-GROUP.mkv",
		"Show.S01E01.720.mkv",
		"Film (2020).en.srt",
		"film.tar.gz",
		"film.zip.001",
		"Film.mkv.mka",
		"www.example.com.mkv",
		"Фильм.2020.mkv",
		"映画.mkv",
	];

	for name in names {
		let report = inspect_name(name);

		assert_eq!(report.issues, [], "{name}");
		assert_eq!(report.apparent, report.class, "{name}");
	}
}

#[test]
fn judges_name_against_bytes() {
	let matroska = placed(0, b"\x1A\x45\xDF\xA3", 64);
	let mp4 = placed(0, b"\x00\x00\x00\x20ftypisom", 64);
	let rar = placed(0, b"Rar!\x1A\x07\x01\x00", 64);
	let zip = placed(0, b"PK\x03\x04", 64);
	let elf = placed(0, b"\x7FELF", 64);
	let program = portable_executable();
	let script = padded(b"#!/bin/sh\n", 64);
	let srt = b"1\n00:00:01,000 --> 00:00:02,000\nHi\n".to_vec();
	let text = padded(b"Invented release notes", 64);
	let jpeg = placed(0, b"\xFF\xD8\xFF\xE0", 64);
	let ps = placed(0, b"\x00\x00\x01\xBA", 64);
	let ogg = placed(0, b"OggS", 64);
	let unknown = vec![0; 64];

	let rows: [(&str, &[u8], Verdict); 36] = [
		("Film.mkv", &matroska, Verdict::Consistent),
		("Film.webm", &matroska, Verdict::Consistent),
		("Film.mp4", &mp4, Verdict::Consistent),
		("Film.mkv", &mp4, Verdict::Consistent),
		("Film.ogv", &ogg, Verdict::Consistent),
		("Film.mka", &matroska, Verdict::Consistent),
		("Film.m4a", &mp4, Verdict::Consistent),
		("Film.sub", &ps, Verdict::Consistent),
		("Film.srt", &srt, Verdict::Consistent),
		("Film.srt", &text, Verdict::Consistent),
		("cover.jpg", &jpeg, Verdict::Consistent),
		("Film.nfo", &text, Verdict::Consistent),
		("Film.rar", &rar, Verdict::Consistent),
		("Film.r00", &rar, Verdict::Consistent),
		("setup.exe", &program, Verdict::Consistent),
		("tool.jar", &zip, Verdict::Consistent),
		("install.sh", &script, Verdict::Consistent),
		("run.bat", &text, Verdict::Consistent),
		("no extension", &matroska, Verdict::Consistent),
		// The bytes are something else, and harmless
		("Film.mkv", &text, Verdict::Mismatch),
		("Film.mkv", &jpeg, Verdict::Mismatch),
		("cover.jpg", &matroska, Verdict::Mismatch),
		("Film.rar", &matroska, Verdict::Mismatch),
		// The dangerous cases
		("Film.mkv", &program, Verdict::Disguised),
		("Film.mkv", &elf, Verdict::Disguised),
		("Film.mkv", &script, Verdict::Disguised),
		("Film.mkv", &rar, Verdict::Disguised),
		("Film.srt", &zip, Verdict::Disguised),
		("Film.nfo", &program, Verdict::Disguised),
		("Film.rar", &program, Verdict::Disguised),
		("no extension", &elf, Verdict::Disguised),
		("Film.mkv.exe", &program, Verdict::Disguised),
		("Film\u{202E}vkm.exe", &program, Verdict::Disguised),
		// The name alone gives it away, whatever the bytes
		("Film.mkv.exe", &matroska, Verdict::Disguised),
		("Film.mkv", &unknown, Verdict::UnknownContent),
		("Film.iso", &unknown, Verdict::UnknownContent),
	];

	for (name, bytes, verdict) in rows {
		assert_eq!(sniff_bytes(name, bytes).verdict, verdict, "{name:?}");
	}
}

#[test]
fn says_when_there_is_nothing_or_too_little_to_tell() {
	let rows: [(&str, &[u8], Verdict); 6] = [
		("Film.mkv", b"", Verdict::Empty),
		("Film.mkv.exe", b"", Verdict::Empty),
		("Film.mkv", b"\x00\x01\x02", Verdict::TooShort),
		("Film.mkv", &[0; MIN_BYTES - 1], Verdict::TooShort),
		("Film.mkv", &[0; MIN_BYTES], Verdict::UnknownContent),
		// A short file that matches is no longer too short
		("Film.mkv", b"\x1A\x45\xDF\xA3", Verdict::Consistent),
	];

	for (name, bytes, verdict) in rows {
		assert_eq!(
			sniff_bytes(name, bytes).verdict,
			verdict,
			"{name:?} {bytes:?}"
		);
	}
}

#[test]
fn reads_no_more_than_it_needs() {
	struct Counting {
		left: usize,
		read: usize,
		calls: u32,
	}

	impl Read for Counting {
		fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
			self.calls += 1;

			// One byte at a time, and an interruption now and then
			if self.calls.is_multiple_of(5) {
				return Err(io::ErrorKind::Interrupted.into());
			}

			let count = buffer.len().min(self.left).min(1);
			for byte in buffer.iter_mut().take(count) {
				*byte = b'a';
			}
			self.left -= count;
			self.read += count;

			Ok(count)
		}
	}

	let mut long = Counting {
		left: 1_000_000,
		read: 0,
		calls: 0,
	};
	let mut short = Counting {
		left: 100,
		read: 0,
		calls: 0,
	};

	let long_found = sniff("notes.txt", &mut long);
	let short_found = sniff("notes.txt", &mut short);

	// The interruptions are spread out: each read that is tried again succeeds
	assert_eq!(
		long_found.map(|found| found.bytes_read).ok(),
		Some(SNIFF_BYTES)
	);
	assert_eq!(long.read, SNIFF_BYTES);
	assert_eq!(
		short_found
			.map(|found| (found.bytes_read, found.verdict))
			.ok(),
		Some((100, Verdict::Consistent))
	);
	assert_eq!(short.read, 100);
}

#[test]
fn passes_on_what_the_reader_fails_with() {
	struct Broken;

	impl Read for Broken {
		fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
			Err(io::Error::other("the disk is gone"))
		}
	}

	struct Interrupted;

	impl Read for Interrupted {
		fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
			Err(io::ErrorKind::Interrupted.into())
		}
	}

	let broken = sniff("Film.mkv", Broken);
	let interrupted = sniff("Film.mkv", Interrupted);

	assert_eq!(
		broken.map_err(|error| error.to_string()),
		Err("the disk is gone".to_owned())
	);
	assert_eq!(
		interrupted.map_err(|error| error.kind()),
		Err(io::ErrorKind::Interrupted)
	);
}

#[test]
fn tells_each_file_its_role() {
	let rows = [
		("Film.2020.1080p.mkv", Role::MainFeature),
		("Film.2020.1080p/Film.2020.1080p.mkv", Role::MainFeature),
		("Film.2020.en.srt", Role::Subtitle),
		("Subs/2_English.srt", Role::Subtitle),
		("Film.2020.nfo", Role::Other),
		("cover.jpg", Role::Other),
		// Samples, by folder and by name
		("Sample/film.2020.mkv", Role::Sample),
		("SAMPLES/film.mkv", Role::Sample),
		("group-film.2020-sample.mkv", Role::Sample),
		("film.2020.sample.mkv", Role::Sample),
		("sample-film.mkv", Role::Sample),
		("Sample.mkv", Role::Sample),
		// The word inside a title is not a sample
		("The.Sample.Collector.2020.mkv", Role::MainFeature),
		("Samples.Of.Life.mkv", Role::MainFeature),
		// Extras folders, as media servers name them
		("Trailers/Film.mkv", Role::Extra(ExtraKind::Trailer)),
		(
			"Behind The Scenes/Making Of.mkv",
			Role::Extra(ExtraKind::BehindTheScenes),
		),
		(
			"behind_the_scenes/one.mkv",
			Role::Extra(ExtraKind::BehindTheScenes),
		),
		(
			"Deleted Scenes/one.mkv",
			Role::Extra(ExtraKind::DeletedScene),
		),
		("Featurettes/one.mkv", Role::Extra(ExtraKind::Featurette)),
		("Interviews/one.mkv", Role::Extra(ExtraKind::Interview)),
		("Scenes/one.mkv", Role::Extra(ExtraKind::Scene)),
		("Shorts/one.mkv", Role::Extra(ExtraKind::Short)),
		("Clips/one.mkv", Role::Extra(ExtraKind::Clip)),
		("Extras/one.mkv", Role::Extra(ExtraKind::Other)),
		("Other/one.mkv", Role::Extra(ExtraKind::Other)),
		("Extras\\Trailers\\one.mkv", Role::Extra(ExtraKind::Trailer)),
		// Extras suffixes
		("Film (2020)-trailer.mkv", Role::Extra(ExtraKind::Trailer)),
		("Film (2020) - Trailer.mkv", Role::Extra(ExtraKind::Trailer)),
		(
			"Film-behindthescenes.mkv",
			Role::Extra(ExtraKind::BehindTheScenes),
		),
		("Film-deleted.mkv", Role::Extra(ExtraKind::DeletedScene)),
		("Film-featurette.mkv", Role::Extra(ExtraKind::Featurette)),
		("Film-interview.mkv", Role::Extra(ExtraKind::Interview)),
		("Film-scene.mkv", Role::Extra(ExtraKind::Scene)),
		("Film-short.mkv", Role::Extra(ExtraKind::Short)),
		("Film-clip.mkv", Role::Extra(ExtraKind::Clip)),
		("Film-other.mkv", Role::Extra(ExtraKind::Other)),
		("trailer.mkv", Role::Extra(ExtraKind::Trailer)),
		// The word with a dot is a title, not a suffix
		("The.Big.Short.2015.mkv", Role::MainFeature),
		("The.Interview.mkv", Role::MainFeature),
		("Film.2020.1080p.WEB-DL.x264-GROUP.mkv", Role::MainFeature),
		// Disc structures
		("BDMV/STREAM/00000.m2ts", Role::DiscStructure),
		("Film/BDMV/index.bdmv", Role::DiscStructure),
		("CERTIFICATE/../BDMV/MovieObject.bdmv", Role::DiscStructure),
		("VIDEO_TS/VTS_01_1.VOB", Role::DiscStructure),
		("video_ts/video_ts.ifo", Role::DiscStructure),
		("VIDEO_TS.IFO", Role::DiscStructure),
		("VTS_01_0.BUP", Role::DiscStructure),
		("", Role::Other),
		("///", Role::Other),
	];

	for (path, expected) in rows {
		assert_eq!(role(path), expected, "{path:?}");
	}
}

#[test]
fn applies_the_sample_size_rule() {
	let megabyte = 1024 * 1024;
	let rows = [
		(50 * megabyte, None, true),
		(SAMPLE_MAX_BYTES - 1, None, true),
		(SAMPLE_MAX_BYTES, None, false),
		(100 * megabyte, Some(800 * megabyte), true),
		(101 * megabyte, Some(800 * megabyte), false),
		// A remux sample over the absolute limit is still small beside its feature
		(900 * megabyte, Some(40_000 * megabyte), true),
		(u64::MAX, Some(u64::MAX), false),
		(0, Some(0), true),
	];

	for (len, feature, expected) in rows {
		assert_eq!(
			is_sample_sized(len, feature),
			expected,
			"{len} beside {feature:?}"
		);
	}
}

proptest! {
	#[test]
	fn any_bytes_and_any_name_give_a_verdict(name in any::<String>(), bytes in vec(any::<u8>(), 0..6000)) {
		let found = sniff_bytes(&name, &bytes);

		prop_assert!(found.bytes_read <= SNIFF_BYTES);
		prop_assert_eq!(found.verdict == Verdict::Empty, bytes.is_empty());
		prop_assert!(found.name.extension.as_ref().is_none_or(|extension| extension.chars().count() <= 12));
		prop_assert_eq!(sniff(&name, bytes.as_slice()).ok(), Some(found));
	}

	#[test]
	fn names_built_from_tricky_pieces_give_a_report(
		pieces in vec(
			prop_oneof![
				Just("."), Just(" "), Just("mkv"), Just("exe"), Just("rar"), Just("001"),
				Just("part01"), Just("\u{202E}"), Just("\u{202C}"), Just("\u{200B}"),
				Just("\u{2024}"), Just("\u{0}"), Just("/"), Just("\\"), Just("Sample"),
				Just("-trailer"), Just("BDMV"), Just("Ж"), Just("MkV"),
			],
			0..12,
		),
	) {
		let name = pieces.concat();

		let report = inspect_name(&name);
		let _ = role(&name);

		let doubled = report.issues.iter().any(|issue| matches!(issue, NameIssue::DoubleExtension { .. }));
		prop_assert!(report.apparent == report.class || doubled || report.issues.contains(&NameIssue::BidiControls));
	}

	#[test]
	fn a_disguised_program_is_found_under_any_media_name(
		stem in "[A-Za-z0-9 ._-]{0,40}",
		extension in prop_oneof![Just("mkv"), Just("mp4"), Just("srt"), Just("jpg"), Just("nfo"), Just("flac")],
	) {
		let name = format!("{stem}.{extension}");

		prop_assert_eq!(sniff_bytes(&name, &portable_executable()).verdict, Verdict::Disguised);
		prop_assert_eq!(sniff_bytes(&name, &placed(0, b"\x7FELF", 64)).verdict, Verdict::Disguised);
	}
}

#[test]
fn knows_a_dos_program_without_a_pe_header() {
	assert_eq!(
		Content::detect(&dos_program()),
		Some(Content::WindowsExecutable)
	);
	assert_eq!(
		sniff_bytes("Film.mkv", &dos_program()).verdict,
		Verdict::Disguised
	);
}

#[test]
fn wants_more_than_a_box_name_at_byte_four() {
	let rows: [(&[u8], Option<Content>); 6] = [
		(
			b"The freedom of the press is invented here.\n",
			Some(Content::Text),
		),
		(b"Yes skip this line.\n", Some(Content::Text)),
		(b"Too wide a road.\n", Some(Content::Text)),
		// A long size smaller than its own header
		(
			b"\x00\x00\x00\x01mdat\x00\x00\x00\x00\x00\x00\x00\x08",
			None,
		),
		// A file type box of a size no file type box has
		(b"\x00\x00\x00\x09ftypisom\x00", None),
		// A free box with a real box behind it
		(
			b"\x00\x00\x00\x08free\x00\x00\x00\x10ftypisom\x00\x00\x02\x00",
			Some(Content::Mp4),
		),
	];

	for (bytes, expected) in rows {
		assert_eq!(
			Content::detect(bytes),
			expected,
			"{:?}",
			String::from_utf8_lossy(bytes)
		);
	}
}

#[test]
fn reads_the_role_of_a_name_with_trailing_dots_and_spaces() {
	let rows = [
		("Film.sample.mkv. ", Role::Sample),
		("Film.2020-sample.mkv...", Role::Sample),
		("Film (2020)-trailer.mkv  ", Role::Extra(ExtraKind::Trailer)),
		("trailer.mkv.", Role::Extra(ExtraKind::Trailer)),
		("VIDEO_TS.IFO. ", Role::DiscStructure),
		("Film.2020.mkv . ", Role::MainFeature),
	];

	for (path, expected) in rows {
		assert_eq!(role(path), expected, "{path:?}");
	}
}

#[test]
fn checks_a_file_type_box_wherever_it_stands() {
	let rows: [(&[u8], Option<Content>); 6] = [
		// A large size: the brand follows the sixteen bytes of header
		(
			b"\x00\x00\x00\x01ftyp\x00\x00\x00\x00\x00\x00\x00\x18isom\x00\x00\x00\x00",
			Some(Content::Mp4),
		),
		// Too short for a brand and a minor version behind a large size
		(
			b"\x00\x00\x00\x01ftyp\x00\x00\x00\x00\x00\x00\x00\x10isom",
			None,
		),
		// A free box vouched for by a file type box with no brand
		(
			b"\x00\x00\x00\x08free\x00\x00\x00\x08ftyp\x00\x00\x00\x00",
			None,
		),
		// Or by one with a brand of control bytes
		(
			b"\x00\x00\x00\x08free\x00\x00\x00\x10ftyp\x01\x02\x03\x04\x00\x00\x00\x00",
			None,
		),
		// Or by a sound one, in either form
		(
			b"\x00\x00\x00\x08free\x00\x00\x00\x10ftypmp42\x00\x00\x00\x00",
			Some(Content::Mp4),
		),
		(
			b"\x00\x00\x00\x08free\x00\x00\x00\x01ftyp\x00\x00\x00\x00\x00\x00\x00\x18mp42\x00\x00\x00\x00",
			Some(Content::Mp4),
		),
	];

	for (bytes, expected) in rows {
		assert_eq!(Content::detect(bytes), expected, "{bytes:?}");
	}
}
