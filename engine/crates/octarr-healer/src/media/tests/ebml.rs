//! Builders for Matroska files: elements, the masters the reader looks into, and tracks.

/// Element ids, written out a second time on purpose: the reader's own table is what is tested.
pub(super) mod id {
	pub(in super::super) const EBML: u32 = 0x1A45_DFA3;
	pub(in super::super) const DOC_TYPE: u32 = 0x4282;
	pub(in super::super) const MAX_ID_LENGTH: u32 = 0x42F2;
	pub(in super::super) const SEGMENT: u32 = 0x1853_8067;
	pub(in super::super) const SEEK_HEAD: u32 = 0x114D_9B74;
	pub(in super::super) const SEEK: u32 = 0x4DBB;
	pub(in super::super) const SEEK_ID: u32 = 0x53AB;
	pub(in super::super) const SEEK_POSITION: u32 = 0x53AC;
	pub(in super::super) const INFO: u32 = 0x1549_A966;
	pub(in super::super) const TIMESTAMP_SCALE: u32 = 0x2A_D7B1;
	pub(in super::super) const DURATION: u32 = 0x4489;
	pub(in super::super) const TRACKS: u32 = 0x1654_AE6B;
	pub(in super::super) const TRACK_ENTRY: u32 = 0xAE;
	pub(in super::super) const TRACK_NUMBER: u32 = 0xD7;
	pub(in super::super) const TRACK_UID: u32 = 0x73C5;
	pub(in super::super) const TRACK_TYPE: u32 = 0x83;
	pub(in super::super) const FLAG_DEFAULT: u32 = 0x88;
	pub(in super::super) const FLAG_FORCED: u32 = 0x55AA;
	pub(in super::super) const NAME: u32 = 0x536E;
	pub(in super::super) const LANGUAGE: u32 = 0x22_B59C;
	pub(in super::super) const LANGUAGE_BCP47: u32 = 0x22_B59D;
	pub(in super::super) const CODEC_ID: u32 = 0x86;
	pub(in super::super) const CODEC_PRIVATE: u32 = 0x63A2;
	pub(in super::super) const VIDEO: u32 = 0xE0;
	pub(in super::super) const PIXEL_WIDTH: u32 = 0xB0;
	pub(in super::super) const PIXEL_HEIGHT: u32 = 0xBA;
	pub(in super::super) const AUDIO: u32 = 0xE1;
	pub(in super::super) const SAMPLING_FREQUENCY: u32 = 0xB5;
	pub(in super::super) const OUTPUT_SAMPLING_FREQUENCY: u32 = 0x78B5;
	pub(in super::super) const CHANNELS: u32 = 0x9F;
	pub(in super::super) const CLUSTER: u32 = 0x1F43_B675;
	pub(in super::super) const CUES: u32 = 0x1C53_BB6B;
	pub(in super::super) const TAGS: u32 = 0x1254_C367;
	pub(in super::super) const VOID: u32 = 0xEC;
	pub(in super::super) const CRC32: u32 = 0xBF;
}

/// The one-byte size that means "unknown".
pub(super) const UNKNOWN_SIZE: u8 = 0xFF;

/// An id as the bytes it has in a file: itself, without leading zeros.
pub(super) fn id_bytes(id: u32) -> Vec<u8> {
	id.to_be_bytes()
		.into_iter()
		.skip_while(|byte| *byte == 0)
		.collect()
}

/// A size in `width` bytes, with its length marker.
pub(super) fn size_in(width: u32, size: u64) -> Vec<u8> {
	let marker = 1_u64 << (7 * width);
	let bytes = (marker | size).to_be_bytes();

	bytes
		.into_iter()
		.skip(8 - usize::try_from(width).unwrap_or(8))
		.collect()
}

/// A size in the fewest bytes that hold it without reading as "unknown".
fn size_bytes(size: u64) -> Vec<u8> {
	let width = (1..8)
		.find(|width| size < (1 << (7 * width)) - 1)
		.unwrap_or(8);

	size_in(width, size)
}

/// An element with its true size.
pub(super) fn element(id: u32, content: &[u8]) -> Vec<u8> {
	[
		id_bytes(id),
		size_bytes(super::size(content.len())),
		content.to_vec(),
	]
	.concat()
}

/// An element that says it is `claimed` bytes long, whatever it holds.
pub(super) fn lying(id: u32, claimed: u64, content: &[u8]) -> Vec<u8> {
	[id_bytes(id), size_in(8, claimed), content.to_vec()].concat()
}

/// A master of unknown size.
pub(super) fn unsized_master(id: u32, content: &[u8]) -> Vec<u8> {
	[id_bytes(id), vec![UNKNOWN_SIZE], content.to_vec()].concat()
}

pub(super) fn unsigned(id: u32, value: u64) -> Vec<u8> {
	let bytes: Vec<u8> = value
		.to_be_bytes()
		.into_iter()
		.skip_while(|byte| *byte == 0)
		.collect();

	element(id, if bytes.is_empty() { &[0] } else { &bytes })
}

pub(super) fn float(id: u32, value: f64) -> Vec<u8> {
	element(id, &value.to_be_bytes())
}

pub(super) fn string(id: u32, value: &str) -> Vec<u8> {
	element(id, value.as_bytes())
}

/// One track, as the fields a file may write for it. `None` leaves the element out.
#[derive(Debug, Clone, Default)]
pub(super) struct Track {
	pub(super) number: u64,
	pub(super) kind: u64,
	pub(super) codec: &'static str,
	pub(super) language: Option<&'static str>,
	pub(super) bcp47: Option<&'static str>,
	pub(super) default: Option<bool>,
	pub(super) forced: Option<bool>,
	pub(super) name: Option<String>,
	pub(super) picture: Option<(u64, u64)>,
	pub(super) channels: Option<u64>,
	pub(super) rate: Option<f64>,
	pub(super) output_rate: Option<f64>,
	/// Elements to put between the ones above, as they are.
	pub(super) extra: Vec<u8>,
}

impl Track {
	pub(super) fn video(number: u64, codec: &'static str, width: u64, height: u64) -> Self {
		Self {
			number,
			kind: 1,
			codec,
			picture: Some((width, height)),
			..Self::default()
		}
	}

	pub(super) fn audio(number: u64, codec: &'static str, channels: u64, rate: f64) -> Self {
		Self {
			number,
			kind: 2,
			codec,
			channels: Some(channels),
			rate: Some(rate),
			..Self::default()
		}
	}

	pub(super) fn subtitle(number: u64, codec: &'static str) -> Self {
		Self {
			number,
			kind: 0x11,
			codec,
			..Self::default()
		}
	}

	/// The children of the `TrackEntry`.
	pub(super) fn fields(&self) -> Vec<u8> {
		let mut fields = unsigned(id::TRACK_NUMBER, self.number);
		fields.extend(unsigned(id::TRACK_UID, 0x1000 + self.number));
		fields.extend(unsigned(id::TRACK_TYPE, self.kind));
		fields.extend(&self.extra);

		if let Some(default) = self.default {
			fields.extend(unsigned(id::FLAG_DEFAULT, u64::from(default)));
		}

		if let Some(forced) = self.forced {
			fields.extend(unsigned(id::FLAG_FORCED, u64::from(forced)));
		}

		if let Some(name) = &self.name {
			fields.extend(string(id::NAME, name));
		}

		if let Some(language) = self.language {
			fields.extend(string(id::LANGUAGE, language));
		}

		if let Some(tag) = self.bcp47 {
			fields.extend(string(id::LANGUAGE_BCP47, tag));
		}

		// An empty codec leaves the element out, so a test can write its own
		if !self.codec.is_empty() {
			fields.extend(string(id::CODEC_ID, self.codec));
		}

		if let Some((width, height)) = self.picture {
			let picture = [
				unsigned(id::PIXEL_WIDTH, width),
				unsigned(id::PIXEL_HEIGHT, height),
			];
			fields.extend(element(id::VIDEO, &picture.concat()));
		}

		if self.channels.is_some() || self.rate.is_some() || self.output_rate.is_some() {
			let sound = [
				self.rate.map(|rate| float(id::SAMPLING_FREQUENCY, rate)),
				self.output_rate
					.map(|rate| float(id::OUTPUT_SAMPLING_FREQUENCY, rate)),
				self.channels
					.map(|channels| unsigned(id::CHANNELS, channels)),
			];
			let sound: Vec<u8> = sound.into_iter().flatten().flatten().collect();
			fields.extend(element(id::AUDIO, &sound));
		}

		fields
	}

	pub(super) fn entry(&self) -> Vec<u8> {
		element(id::TRACK_ENTRY, &self.fields())
	}
}

pub(super) fn header(doc_type: &str) -> Vec<u8> {
	element(id::EBML, &string(id::DOC_TYPE, doc_type))
}

/// An Info element with this time scale and this duration in ticks of it.
pub(super) fn info(scale: u64, ticks: f64) -> Vec<u8> {
	let fields = [
		unsigned(id::TIMESTAMP_SCALE, scale),
		float(id::DURATION, ticks),
	];

	element(id::INFO, &fields.concat())
}

pub(super) fn tracks(tracks: &[Track]) -> Vec<u8> {
	let entries: Vec<u8> = tracks.iter().flat_map(Track::entry).collect();

	element(id::TRACKS, &entries)
}

/// A `SeekHead` whose entries are all the same length, so that its own length depends on their
/// count alone and positions behind it can be worked out before it is built.
pub(super) fn seek_head(entries: &[(u32, u64)]) -> Vec<u8> {
	let entries: Vec<u8> = entries
		.iter()
		.flat_map(|(target, position)| {
			let fields = [
				element(id::SEEK_ID, &target.to_be_bytes()),
				element(id::SEEK_POSITION, &position.to_be_bytes()),
			];

			element(id::SEEK, &fields.concat())
		})
		.collect();

	element(id::SEEK_HEAD, &entries)
}

/// A Cluster of `len` bytes of content that is no element at all: the reader must not look.
pub(super) fn cluster(len: usize) -> Vec<u8> {
	element(id::CLUSTER, &vec![0xA5; len])
}

/// A Matroska file: the header, and a Segment of known size around `children`.
pub(super) fn file(children: &[u8]) -> Vec<u8> {
	[header("matroska"), element(id::SEGMENT, children)].concat()
}

/// A plain file with these tracks: Info, Tracks, then one Cluster.
pub(super) fn plain(list: &[Track]) -> Vec<u8> {
	file(&[info(1_000_000, 60_000.0), tracks(list), cluster(64)].concat())
}
