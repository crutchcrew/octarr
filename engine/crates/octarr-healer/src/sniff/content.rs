//! What the first bytes of a file say it is.

/// A kind of file, as its first bytes tell it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Content {
	// Video containers
	/// EBML with any document type: Matroska and `WebM` alike.
	Matroska,
	/// ISO base media: MP4, MOV, M4V, 3GP and the rest of the family.
	Mp4,
	Avi,
	/// MPEG transport stream, with 188-byte packets or the 192-byte packets of Blu-ray `.m2ts`.
	MpegTs,
	/// MPEG program stream: `.mpg`, `.vob`, and the `.sub` of `VobSub` subtitles.
	MpegPs,
	// Audio
	Flac,
	/// Ogg, which can hold video as well as sound.
	Ogg,
	Wave,
	/// MPEG audio, by its ID3 tag or a layer III frame header.
	Mp3,
	// Images
	Jpeg,
	Png,
	Gif,
	WebP,
	// Executables
	/// `MZ`, with the PE header of a Windows program behind it, or the header of a DOS one.
	WindowsExecutable,
	Elf,
	/// Mach-O, thin or fat.
	MachO,
	JavaClass,
	/// A text file that starts with `#!`.
	Script,
	/// A Windows shortcut (`.lnk`), which can run any command.
	WindowsShortcut,
	/// An OLE compound file: Windows Installer packages, and old Office documents. The first
	/// bytes do not tell them apart, and both can run code, so both count as executable.
	OleContainer,
	// Archives
	Zip,
	Rar4,
	Rar5,
	SevenZip,
	Gzip,
	Bzip2,
	Xz,
	/// POSIX or GNU tar, by the `ustar` mark of its first header.
	Tar,
	// Text
	SubRip,
	WebVtt,
	/// Advanced `SubStation` Alpha or SSA.
	Ass,
	/// UTF-8 or UTF-16 text with no control characters but line breaks and tabs. Text in an
	/// 8-bit code page is not recognised: the check would have to guess the code page.
	Text,
}

/// What a [`Content`] is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Family {
	Video,
	Audio,
	Image,
	Executable,
	Archive,
	Subtitle,
	Text,
}

impl Content {
	#[must_use]
	pub fn family(self) -> Family {
		match self {
			Self::Matroska | Self::Mp4 | Self::Avi | Self::MpegTs | Self::MpegPs => Family::Video,
			Self::Flac | Self::Ogg | Self::Wave | Self::Mp3 => Family::Audio,
			Self::Jpeg | Self::Png | Self::Gif | Self::WebP => Family::Image,
			Self::WindowsExecutable
			| Self::Elf
			| Self::MachO
			| Self::JavaClass
			| Self::Script
			| Self::WindowsShortcut
			| Self::OleContainer => Family::Executable,
			Self::Zip
			| Self::Rar4
			| Self::Rar5
			| Self::SevenZip
			| Self::Gzip
			| Self::Bzip2
			| Self::Xz
			| Self::Tar => Family::Archive,
			Self::SubRip | Self::WebVtt | Self::Ass => Family::Subtitle,
			Self::Text => Family::Text,
		}
	}

	/// The kind of file whose first bytes are `head`, or `None` when they match none of the
	/// kinds this module knows. Looks at no more than [`SNIFF_BYTES`](super::SNIFF_BYTES).
	///
	/// An ISO 9660 disc image is never recognised: its mark stands at byte 32 769, behind the
	/// sixteen sectors of its system area, far past what is read here.
	#[must_use]
	pub fn detect(head: &[u8]) -> Option<Self> {
		let head = head.get(..super::SNIFF_BYTES).unwrap_or(head);

		executable(head)
			.or_else(|| archive(head))
			.or_else(|| video(head))
			.or_else(|| audio(head))
			.or_else(|| image(head))
			.or_else(|| text(head))
	}
}

/// Whether `magic` stands at `offset`.
fn at(head: &[u8], offset: usize, magic: &[u8]) -> bool {
	offset
		.checked_add(magic.len())
		.and_then(|end| head.get(offset..end))
		.is_some_and(|bytes| bytes == magic)
}

fn u32_be(head: &[u8], offset: usize) -> Option<u32> {
	let bytes = head.get(offset..offset.checked_add(4)?)?;

	Some(u32::from_be_bytes(bytes.try_into().ok()?))
}

fn u16_le(head: &[u8], offset: usize) -> Option<u16> {
	let bytes = head.get(offset..offset.checked_add(2)?)?;

	Some(u16::from_le_bytes(bytes.try_into().ok()?))
}

fn u64_be(head: &[u8], offset: usize) -> Option<u64> {
	let bytes = head.get(offset..offset.checked_add(8)?)?;

	Some(u64::from_be_bytes(bytes.try_into().ok()?))
}

fn u32_le(head: &[u8], offset: usize) -> Option<u32> {
	let bytes = head.get(offset..offset.checked_add(4)?)?;

	Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

/// The first Java class file version, 1.0.2. A fat Mach-O file has the count of its
/// architectures in the same place, which is never near it.
const FIRST_JAVA_VERSION: u32 = 45;

/// The 20 bytes every shell link starts with: its header size and its class id.
const SHELL_LINK: [u8; 20] = [
	0x4C, 0, 0, 0, 0x01, 0x14, 0x02, 0, 0, 0, 0, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0x46,
];

/// Whether the header behind `MZ` holds numbers a DOS program has: fewer than 512 bytes on its
/// last page, at least one page, and a header of at least two paragraphs that fits in those
/// pages. Text that starts with `MZ` fails the first of them on its next two letters.
fn dos_header(head: &[u8]) -> bool {
	let field = |offset| u16_le(head, offset).map(u32::from);
	let (Some(last_page), Some(pages), Some(paragraphs)) = (field(2), field(4), field(8)) else {
		return false;
	};

	last_page < 512 && pages >= 1 && paragraphs >= 2 && paragraphs * 16 <= pages * 512
}

fn executable(head: &[u8]) -> Option<Content> {
	if at(head, 0, b"MZ") {
		// A Windows program has its PE header where the DOS header points. A DOS program has
		// none, or points at its own code, and is known by its header alone
		let pe = u32_le(head, 0x3C)
			.and_then(|offset| usize::try_from(offset).ok())
			.is_some_and(|offset| at(head, offset, b"PE\0\0"));

		return (pe || dos_header(head)).then_some(Content::WindowsExecutable);
	}

	let mach_o: [&[u8]; 4] = [
		b"\xFE\xED\xFA\xCE",
		b"\xFE\xED\xFA\xCF",
		b"\xCE\xFA\xED\xFE",
		b"\xCF\xFA\xED\xFE",
	];

	if at(head, 0, b"\xCA\xFE\xBA\xBE") {
		return match u32_be(head, 4) {
			Some(count) if count < FIRST_JAVA_VERSION => Some(Content::MachO),
			Some(_) => Some(Content::JavaClass),
			None => Some(Content::MachO),
		};
	}

	if at(head, 0, b"\xCA\xFE\xBA\xBF") || mach_o.iter().any(|magic| at(head, 0, magic)) {
		return Some(Content::MachO);
	}

	if at(head, 0, b"\x7FELF") {
		return Some(Content::Elf);
	}

	if at(head, 0, &SHELL_LINK) {
		return Some(Content::WindowsShortcut);
	}

	if at(head, 0, b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1") {
		return Some(Content::OleContainer);
	}

	at(head, 0, b"#!").then_some(Content::Script)
}

fn archive(head: &[u8]) -> Option<Content> {
	let rows: [(usize, &[u8], Content); 9] = [
		(0, b"PK\x03\x04", Content::Zip),
		// An empty archive, and the first part of one split across files
		(0, b"PK\x05\x06", Content::Zip),
		(0, b"PK\x07\x08", Content::Zip),
		(0, b"Rar!\x1A\x07\x01\x00", Content::Rar5),
		(0, b"Rar!\x1A\x07\x00", Content::Rar4),
		(0, b"7z\xBC\xAF\x27\x1C", Content::SevenZip),
		(0, b"\x1F\x8B\x08", Content::Gzip),
		(0, b"\xFD7zXZ\x00", Content::Xz),
		(257, b"ustar", Content::Tar),
	];

	let found = rows
		.iter()
		.find(|(offset, magic, _)| at(head, *offset, magic))
		.map(|(_, _, content)| *content);

	// The block size of bzip2 is one digit, 1 to 9
	let bzip2 = at(head, 0, b"BZh")
		&& head
			.get(3)
			.is_some_and(|digit| (b'1'..=b'9').contains(digit));

	found.or(bzip2.then_some(Content::Bzip2))
}

/// The box types an ISO base media file starts with that are seldom four letters of text at
/// byte four.
const STRONG_BOXES: [&[u8; 4]; 3] = [b"ftyp", b"moov", b"mdat"];

/// The ones that are often words: they count only with another box header behind them.
const WEAK_BOXES: [&[u8; 4]; 4] = [b"free", b"skip", b"wide", b"pnot"];

/// The most a file type box holds: its major brand, minor version and a thousand compatible
/// brands.
const MAX_FTYP: u64 = 4096;

/// The size and the length of the box header at `offset`, if `head` holds the size and it is
/// one a box can have: a size of 0, "to the end of the file", comes back as 0.
fn box_header(head: &[u8], offset: usize) -> Option<(u64, usize)> {
	match u32_be(head, offset)? {
		0 => Some((0, 8)),
		1 => u64_be(head, offset.checked_add(8)?)
			.filter(|size| *size >= 16)
			.map(|size| (size, 16)),
		2..8 => None,
		size => Some((u64::from(size), 8)),
	}
}

/// Whether the box at `offset` is a box a file of this family can start with, of a size that
/// type can have. A file type box must also hold a major brand and a minor version, be a whole
/// number of brands long and name a brand in printable letters.
fn known_box(head: &[u8], offset: usize) -> bool {
	let Some(kind) = offset
		.checked_add(4)
		.and_then(|at| head.get(at..at.checked_add(4)?))
	else {
		return false;
	};
	let Some((size, header)) = box_header(head, offset) else {
		return false;
	};

	if kind == b"ftyp" {
		let brand = offset
			.checked_add(header)
			.and_then(|at| head.get(at..at.checked_add(4)?))
			.unwrap_or_default();
		let least = u64::try_from(header).map_or(u64::MAX, |header| header + 8);

		return (least..=MAX_FTYP).contains(&size)
			&& size.is_multiple_of(4)
			&& brand.len() == 4
			&& brand
				.iter()
				.all(|byte| byte.is_ascii_graphic() || *byte == b' ');
	}

	STRONG_BOXES
		.iter()
		.chain(&WEAK_BOXES)
		.any(|known| kind == known.as_slice())
}

/// Whether `head` starts like an ISO base media file: a box of a type such a file starts with,
/// of a size that type can have, and for the types that are often words, a box behind it that
/// passes the same checks.
fn iso_media(head: &[u8]) -> bool {
	if !known_box(head, 0) {
		return false;
	}

	let weak = head
		.get(4..8)
		.is_some_and(|kind| WEAK_BOXES.iter().any(|weak| kind == weak.as_slice()));

	if !weak {
		return true;
	}

	// A weak box of size 0 would be the whole file, with nothing behind it to vouch for it
	match box_header(head, 0) {
		Some((size, _)) if size > 0 => {
			usize::try_from(size).is_ok_and(|next| known_box(head, next))
		}
		_ => false,
	}
}

/// Transport stream packets, and Blu-ray's, which put a four-byte time stamp in front.
const TS_PACKET: usize = 188;
const M2TS_PACKET: usize = 192;
/// How many packets in a row must start with the sync byte: `G` alone starts a lot of text.
const TS_PACKETS_CHECKED: usize = 3;

fn transport_stream(head: &[u8], first: usize, packet: usize) -> bool {
	(0..TS_PACKETS_CHECKED).all(|index| {
		index
			.checked_mul(packet)
			.and_then(|offset| offset.checked_add(first))
			.and_then(|offset| head.get(offset))
			== Some(&0x47)
	})
}

fn video(head: &[u8]) -> Option<Content> {
	if at(head, 0, b"\x1A\x45\xDF\xA3") {
		return Some(Content::Matroska);
	}

	if iso_media(head) {
		return Some(Content::Mp4);
	}

	if at(head, 0, b"RIFF") && at(head, 8, b"AVI ") {
		return Some(Content::Avi);
	}

	if transport_stream(head, 0, TS_PACKET) || transport_stream(head, 4, M2TS_PACKET) {
		return Some(Content::MpegTs);
	}

	at(head, 0, b"\x00\x00\x01\xBA").then_some(Content::MpegPs)
}

fn audio(head: &[u8]) -> Option<Content> {
	if at(head, 0, b"fLaC") {
		return Some(Content::Flac);
	}

	if at(head, 0, b"OggS") {
		return Some(Content::Ogg);
	}

	if at(head, 0, b"RIFF") && at(head, 8, b"WAVE") {
		return Some(Content::Wave);
	}

	// A layer III frame of MPEG-1 or MPEG-2, with and without a checksum
	let frames: [&[u8]; 4] = [b"\xFF\xFB", b"\xFF\xFA", b"\xFF\xF3", b"\xFF\xF2"];

	(at(head, 0, b"ID3") || frames.iter().any(|frame| at(head, 0, frame))).then_some(Content::Mp3)
}

fn image(head: &[u8]) -> Option<Content> {
	let rows: [(&[u8], Content); 4] = [
		(b"\xFF\xD8\xFF", Content::Jpeg),
		(b"\x89PNG\r\n\x1A\n", Content::Png),
		(b"GIF87a", Content::Gif),
		(b"GIF89a", Content::Gif),
	];

	let found = rows
		.iter()
		.find(|(magic, _)| at(head, 0, magic))
		.map(|(_, content)| *content);

	found.or((at(head, 0, b"RIFF") && at(head, 8, b"WEBP")).then_some(Content::WebP))
}

/// Text, and the subtitle formats that are text with a mark of their own.
fn text(head: &[u8]) -> Option<Content> {
	// UTF-16 is left at "text": the subtitle checks below read UTF-8
	if at(head, 0, b"\xFF\xFE") || at(head, 0, b"\xFE\xFF") {
		return Some(Content::Text);
	}

	let body = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
	let text = match str::from_utf8(body) {
		Ok(text) => text,
		// The read can end inside a character
		Err(error) if error.error_len().is_none() => {
			str::from_utf8(body.get(..error.valid_up_to()).unwrap_or_default()).ok()?
		}
		Err(_) => return None,
	};

	let clean = !text.is_empty()
		&& text.chars().all(|character| {
			!character.is_control() || matches!(character, '\t' | '\n' | '\r' | '\x0C')
		});

	if !clean {
		return None;
	}

	if text.starts_with("WEBVTT")
		&& text
			.get(6..)
			.is_none_or(|rest| rest.is_empty() || rest.starts_with([' ', '\t', '\r', '\n']))
	{
		return Some(Content::WebVtt);
	}

	if text
		.get(..13)
		.is_some_and(|start| start.eq_ignore_ascii_case("[script info]"))
	{
		return Some(Content::Ass);
	}

	// A cue number on a line of its own, then a line with the time range
	let mut lines = text
		.lines()
		.map(str::trim)
		.skip_while(|line| line.is_empty());
	let number = lines.next().is_some_and(|line| {
		(1..=9).contains(&line.len()) && line.bytes().all(|byte| byte.is_ascii_digit())
	});

	if number && lines.next().is_some_and(|line| line.contains("-->")) {
		return Some(Content::SubRip);
	}

	Some(Content::Text)
}
