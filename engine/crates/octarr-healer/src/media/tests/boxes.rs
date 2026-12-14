//! Builders for MP4 files: boxes, the containers the reader follows, and tracks.

/// A box with its true size in the usual four bytes.
pub(super) fn atom(kind: [u8; 4], content: &[u8]) -> Vec<u8> {
	let size = u32::try_from(content.len() + 8).unwrap_or(u32::MAX);

	[&size.to_be_bytes(), kind.as_slice(), content].concat()
}

/// A box with its true size in the eight bytes of the long form.
pub(super) fn wide_atom(kind: [u8; 4], content: &[u8]) -> Vec<u8> {
	let size = super::size(content.len() + 16);

	[
		&1_u32.to_be_bytes(),
		kind.as_slice(),
		&size.to_be_bytes(),
		content,
	]
	.concat()
}

/// A box that says it is `claimed` bytes long, whatever it holds. A claim of 0 means "to the end
/// of the file" and one of 1 that a long size follows.
pub(super) fn lying(kind: [u8; 4], claimed: u32, content: &[u8]) -> Vec<u8> {
	[&claimed.to_be_bytes(), kind.as_slice(), content].concat()
}

/// A box in the long form that says it is `claimed` bytes long.
pub(super) fn wide_lying(kind: [u8; 4], claimed: u64, content: &[u8]) -> Vec<u8> {
	[
		&1_u32.to_be_bytes(),
		kind.as_slice(),
		&claimed.to_be_bytes(),
		content,
	]
	.concat()
}

/// A box that opens with a version and flags.
pub(super) fn full(kind: [u8; 4], version: u8, flags: u32, content: &[u8]) -> Vec<u8> {
	let head = (u32::from(version) << 24) | flags;

	atom(kind, &[&head.to_be_bytes(), content].concat())
}

pub(super) fn ftyp(brand: [u8; 4]) -> Vec<u8> {
	atom(
		*b"ftyp",
		&[brand.as_slice(), &[0, 0, 2, 0], &brand, b"iso2"].concat(),
	)
}

/// Two dates, a time scale and a duration, as wide as `version` makes them.
fn times(version: u8, timescale: u32, duration: u64) -> Vec<u8> {
	if version == 0 {
		let duration = u32::try_from(duration).unwrap_or(u32::MAX);

		[
			[0; 8].as_slice(),
			&timescale.to_be_bytes(),
			&duration.to_be_bytes(),
		]
		.concat()
	} else {
		[
			[0; 16].as_slice(),
			&timescale.to_be_bytes(),
			&duration.to_be_bytes(),
		]
		.concat()
	}
}

pub(super) fn mvhd(version: u8, timescale: u32, duration: u64) -> Vec<u8> {
	// Rate, volume, reserved bytes, the matrix, six zeros and the next track id
	full(
		*b"mvhd",
		version,
		0,
		&[times(version, timescale, duration), vec![0; 80]].concat(),
	)
}

/// One track, as the fields a file writes for it.
#[derive(Debug, Clone)]
pub(super) struct Track {
	pub(super) id: u32,
	/// The version of `tkhd` and `mdhd`.
	pub(super) version: u8,
	pub(super) handler: [u8; 4],
	pub(super) codec: [u8; 4],
	pub(super) enabled: bool,
	/// The fifteen bits of `mdhd`.
	pub(super) language: u16,
	pub(super) extended_language: Option<&'static str>,
	pub(super) name: Option<String>,
	/// The content of the sample entry after its six reserved bytes and its data reference.
	pub(super) entry: Vec<u8>,
	/// How many sample entries `stsd` says it has.
	pub(super) entries: u32,
	/// The size the first sample entry claims, in place of its true one.
	pub(super) entry_size: Option<u32>,
	/// A sample table to skip, of this many bytes.
	pub(super) table: usize,
}

/// A language code packed the way `mdhd` holds it.
pub(super) fn packed(code: [u8; 3]) -> u16 {
	code.iter().fold(0, |packed, letter| {
		(packed << 5) | (u16::from(*letter) - 0x60)
	})
}

impl Track {
	fn new(id: u32, handler: [u8; 4], codec: [u8; 4], entry: Vec<u8>) -> Self {
		Self {
			id,
			version: 0,
			handler,
			codec,
			enabled: true,
			language: packed(*b"und"),
			extended_language: None,
			name: None,
			entry,
			entries: 1,
			entry_size: None,
			table: 0,
		}
	}

	pub(super) fn video(id: u32, codec: [u8; 4], width: u16, height: u16) -> Self {
		// Version, revision, vendor and two qualities; then the size; then resolutions, a data
		// size, a frame count, the compressor's name, a depth and a color table id
		let entry = [
			[0; 16].as_slice(),
			&width.to_be_bytes(),
			&height.to_be_bytes(),
			&[0; 50],
		];

		Self::new(id, *b"vide", codec, entry.concat())
	}

	pub(super) fn audio(id: u32, codec: [u8; 4], channels: u16, rate: u16) -> Self {
		// Version, revision and vendor; channels and sample size; a compression id and a packet
		// size; then the rate as 16.16
		let entry = [
			[0; 8].as_slice(),
			&channels.to_be_bytes(),
			&16_u16.to_be_bytes(),
			&[0; 4],
			&rate.to_be_bytes(),
			&[0; 2],
		];

		Self::new(id, *b"soun", codec, entry.concat())
	}

	/// An audio track with version 2 of the sound sample entry.
	pub(super) fn audio_v2(id: u32, codec: [u8; 4], channels: u32, rate: f64) -> Self {
		let entry: [&[u8]; 12] = [
			&2_u16.to_be_bytes(),
			&[0; 6],
			&3_u16.to_be_bytes(),
			&16_u16.to_be_bytes(),
			&(-2_i16).to_be_bytes(),
			&[0; 2],
			&65_536_u32.to_be_bytes(),
			&72_u32.to_be_bytes(),
			&rate.to_be_bytes(),
			&channels.to_be_bytes(),
			&0x7F00_0000_u32.to_be_bytes(),
			&[0; 16],
		];

		Self::new(id, *b"soun", codec, entry.concat())
	}

	/// A text track; `flags` are the display flags of its entry.
	pub(super) fn text(id: u32, codec: [u8; 4], flags: u32) -> Self {
		let entry: [&[u8]; 2] = [&flags.to_be_bytes(), &[0; 26]];

		Self::new(id, *b"sbtl", codec, entry.concat())
	}

	fn tkhd(&self) -> Vec<u8> {
		// Two dates, the id, four reserved bytes and a duration
		let head = if self.version == 0 {
			[[0; 8].as_slice(), &self.id.to_be_bytes(), &[0; 8]].concat()
		} else {
			[[0; 16].as_slice(), &self.id.to_be_bytes(), &[0; 12]].concat()
		};

		// Reserved bytes, layer, group, volume, the matrix and the presentation size
		full(
			*b"tkhd",
			self.version,
			u32::from(self.enabled),
			&[head, vec![0; 60]].concat(),
		)
	}

	fn stsd(&self) -> Vec<u8> {
		let mut entry = atom(
			self.codec,
			&[&[0, 0, 0, 0, 0, 0, 0, 1], self.entry.as_slice()].concat(),
		);

		if let Some(claimed) = self.entry_size {
			for (target, byte) in entry.iter_mut().zip(claimed.to_be_bytes()) {
				*target = byte;
			}
		}

		full(
			*b"stsd",
			0,
			0,
			&[self.entries.to_be_bytes().as_slice(), &entry].concat(),
		)
	}

	pub(super) fn mdia(&self) -> Vec<u8> {
		let mdhd = [
			times(self.version, 48_000, 0),
			self.language.to_be_bytes().to_vec(),
			vec![0; 2],
		];
		let hdlr = [[0; 4].as_slice(), &self.handler, &[0; 12], b"A handler\0"];
		let stbl = [self.stsd(), full(*b"stsz", 0, 0, &vec![0; self.table])];
		let minf = [
			full(*b"vmhd", 0, 1, &[0; 8]),
			atom(*b"dinf", &full(*b"dref", 0, 0, &[0; 4])),
			atom(*b"stbl", &stbl.concat()),
		];
		let mut children = vec![
			full(*b"mdhd", self.version, 0, &mdhd.concat()),
			full(*b"hdlr", 0, 0, &hdlr.concat()),
		];

		if let Some(tag) = self.extended_language {
			children.push(full(*b"elng", 0, 0, &[tag.as_bytes(), &[0]].concat()));
		}

		children.push(atom(*b"minf", &minf.concat()));

		atom(*b"mdia", &children.concat())
	}

	pub(super) fn trak(&self) -> Vec<u8> {
		let mut children = vec![self.tkhd(), atom(*b"edts", &full(*b"elst", 0, 0, &[0; 16]))];

		if let Some(name) = &self.name {
			// QuickTime ends user data with four zero bytes
			children.push(atom(
				*b"udta",
				&[atom(*b"name", name.as_bytes()), vec![0; 4]].concat(),
			));
		}

		children.push(self.mdia());

		atom(*b"trak", &children.concat())
	}
}

/// A `moov` box with this movie header, these tracks and whatever else is in `extra`.
pub(super) fn moov(header: &[u8], tracks: &[Track], extra: &[u8]) -> Vec<u8> {
	let boxes: Vec<u8> = tracks.iter().flat_map(Track::trak).collect();

	atom(*b"moov", &[header, &boxes, extra].concat())
}

/// A media data box of `len` bytes of content.
pub(super) fn mdat(len: usize) -> Vec<u8> {
	atom(*b"mdat", &vec![0x5A; len])
}

/// A plain file with these tracks: `ftyp`, `moov`, then `mdat`. A minute long.
pub(super) fn file(tracks: &[Track]) -> Vec<u8> {
	[
		ftyp(*b"isom"),
		moov(&mvhd(0, 1000, 60_000), tracks, &[]),
		mdat(64),
	]
	.concat()
}
