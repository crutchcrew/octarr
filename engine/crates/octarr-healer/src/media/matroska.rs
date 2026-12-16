//! The Matroska and `WebM` header reader.
//!
//! It reads the EBML header for the document type, then walks the Segment's children in file
//! order, reading Info and Tracks where it meets them and skipping everything else by its size:
//! Clusters, Cues, Tags, Attachments, Chapters, Void, CRC-32 and any element it has no name for.
//! Clusters are never entered. Once it has both headers, or has passed the first Cluster, the walk
//! goes on only to check each end against the length of the file, and only while
//! [`Source::spare`] says it has budget to spare. What it did not pass it looks up in the
//! `SeekHead`, whose targets must lie inside the Segment.
//!
//! A master element of unknown size ends where an element begins that cannot be its child, which
//! [`level`] decides for the elements this reader knows.

use std::io::{Read, Seek};
use std::time::Duration;

use super::source::{Halt, Source, deeper};
use super::{
	Codec, Container, Language, LanguageSource, Limit, MAX_SEEK_HEADS, MAX_TRACKS, Media, Part,
	Reason, Stop, Track, TrackKind, Truncation, whole_number,
};

const EBML: u32 = 0x1A45_DFA3;
const EBML_MAX_ID_LENGTH: u32 = 0x42F2;
const EBML_MAX_SIZE_LENGTH: u32 = 0x42F3;
const DOC_TYPE: u32 = 0x4282;
const SEGMENT: u32 = 0x1853_8067;
const SEEK_HEAD: u32 = 0x114D_9B74;
const SEEK: u32 = 0x4DBB;
const SEEK_ID: u32 = 0x53AB;
const SEEK_POSITION: u32 = 0x53AC;
const INFO: u32 = 0x1549_A966;
const TIMESTAMP_SCALE: u32 = 0x002A_D7B1;
const DURATION: u32 = 0x4489;
const TRACKS: u32 = 0x1654_AE6B;
const TRACK_ENTRY: u32 = 0xAE;
const TRACK_NUMBER: u32 = 0xD7;
const TRACK_TYPE: u32 = 0x83;
const FLAG_DEFAULT: u32 = 0x88;
const FLAG_FORCED: u32 = 0x55AA;
const NAME: u32 = 0x536E;
const LANGUAGE: u32 = 0x0022_B59C;
const LANGUAGE_BCP47: u32 = 0x0022_B59D;
const CODEC_ID: u32 = 0x86;
const VIDEO: u32 = 0xE0;
const PIXEL_WIDTH: u32 = 0xB0;
const PIXEL_HEIGHT: u32 = 0xBA;
const AUDIO: u32 = 0xE1;
const SAMPLING_FREQUENCY: u32 = 0xB5;
const OUTPUT_SAMPLING_FREQUENCY: u32 = 0x78B5;
const CHANNELS: u32 = 0x9F;
const CLUSTER: u32 = 0x1F43_B675;
const CUES: u32 = 0x1C53_BB6B;
const ATTACHMENTS: u32 = 0x1941_A469;
const CHAPTERS: u32 = 0x1043_A770;
const TAGS: u32 = 0x1254_C367;

/// The first four bytes of every EBML file: the id of the EBML header.
pub(super) const MAGIC: [u8; 4] = EBML.to_be_bytes();

/// The longest element id Matroska allows, in bytes.
const MAX_ID_BYTES: u32 = 4;
/// The longest element size EBML allows, in bytes.
const MAX_SIZE_BYTES: u32 = 8;
/// The time scale of a file that writes none: a millisecond, in nanoseconds.
const DEFAULT_TIMESTAMP_SCALE: u64 = 1_000_000;

/// The header of one element.
#[derive(Debug, Clone, Copy)]
struct Element {
	id: u32,
	/// Where its header starts.
	start: u64,
	/// Where its content starts.
	data: u64,
	/// `None` for the "unknown size" a master element may be written with.
	size: Option<u64>,
}

impl Element {
	fn end(&self) -> Option<u64> {
		self.size.map(|size| self.data.saturating_add(size))
	}

	fn malformed(&self) -> Halt {
		Stop::Malformed { offset: self.start }.into()
	}
}

/// The inside of a master element.
#[derive(Debug, Clone, Copy)]
struct Scope {
	/// `None` when the master has no known size.
	end: Option<u64>,
	level: u8,
}

impl Scope {
	fn of(master: &Element) -> Self {
		Self {
			end: master.end(),
			level: level(master.id).unwrap_or(u8::MAX),
		}
	}
}

/// How deep in the document an element sits, for the elements this reader knows: the Segment is
/// 0, its children 1, and so on. An element at a master's own level or above cannot be inside it,
/// which is what ends a master of unknown size.
fn level(id: u32) -> Option<u8> {
	match id {
		EBML | SEGMENT => Some(0),
		SEEK_HEAD | INFO | TRACKS | CLUSTER | CUES | ATTACHMENTS | CHAPTERS | TAGS => Some(1),
		SEEK | TRACK_ENTRY | TIMESTAMP_SCALE | DURATION => Some(2),
		SEEK_ID | SEEK_POSITION | TRACK_NUMBER | TRACK_TYPE | FLAG_DEFAULT | FLAG_FORCED | NAME
		| LANGUAGE | LANGUAGE_BCP47 | CODEC_ID | VIDEO | AUDIO => Some(3),
		PIXEL_WIDTH | PIXEL_HEIGHT | SAMPLING_FREQUENCY | OUTPUT_SAMPLING_FREQUENCY | CHANNELS => {
			Some(4)
		}
		_ => None,
	}
}

/// Reads the element header at the current position.
fn element<R: Read + Seek>(source: &mut Source<R>) -> Result<Element, Halt> {
	match head(source, source.len())? {
		Head::Whole(element) => Ok(element),
		Head::Short { .. } => Err(Stop::UnexpectedEnd.into()),
	}
}

/// An element header, or as much of one as there was room for.
#[derive(Debug, Clone, Copy)]
enum Head {
	Whole(Element),
	/// The header does not end before the bound, or the file ends inside it. `needed` is where
	/// it ends at the least, as far as its first bytes tell: always past the last byte there is.
	Short {
		needed: u64,
	},
}

/// The next byte before `bound`, or `None` when there is none, there or in the file.
fn byte<R: Read + Seek>(source: &mut Source<R>, bound: u64) -> Result<Option<u8>, Halt> {
	if source.position() >= bound {
		return Ok(None);
	}

	match source.read_array() {
		Ok([byte]) => Ok(Some(byte)),
		// The file was shorter than its length said
		Err(Halt::Stop(Stop::UnexpectedEnd)) => Ok(None),
		Err(halt) => Err(halt),
	}
}

/// Reads the element header at the current position, from no byte at or past `bound`.
fn head<R: Read + Seek>(source: &mut Source<R>, bound: u64) -> Result<Head, Halt> {
	source.visit()?;

	let start = source.position();
	let malformed = || Halt::Stop(Stop::Malformed { offset: start });
	// The shortest header there is: one byte of id, one of size
	let mut needed = start.saturating_add(2);

	let Some(first) = byte(source, bound)? else {
		return Ok(Head::Short { needed });
	};
	// The count of leading zero bits says how many bytes follow, in ids and in sizes alike
	let id_bytes = first.leading_zeros() + 1;

	if id_bytes > MAX_ID_BYTES {
		return Err(malformed());
	}

	needed = start.saturating_add(u64::from(id_bytes) + 1);
	let mut id = u32::from(first);

	for _ in 1..id_bytes {
		let Some(byte) = byte(source, bound)? else {
			return Ok(Head::Short { needed });
		};
		id = (id << 8) | u32::from(byte);
	}

	if !canonical(id, id_bytes) {
		return Err(malformed());
	}

	let Some(first) = byte(source, bound)? else {
		return Ok(Head::Short { needed });
	};
	let size_bytes = first.leading_zeros() + 1;

	if size_bytes > MAX_SIZE_BYTES {
		return Err(malformed());
	}

	needed = start.saturating_add(u64::from(id_bytes + size_bytes));
	// A size, unlike an id, is read without its length marker
	let mask = 0xFF_u8.checked_shr(size_bytes).unwrap_or(0);
	let mut size = u64::from(first & mask);
	let mut all_ones = first & mask == mask;

	for _ in 1..size_bytes {
		let Some(byte) = byte(source, bound)? else {
			return Ok(Head::Short { needed });
		};
		size = (size << 8) | u64::from(byte);
		all_ones &= byte == 0xFF;
	}

	// Matroska lets the Segment and Clusters be written before their size is known, and
	// nothing else
	if all_ones && !matches!(id, SEGMENT | CLUSTER) {
		return Err(malformed());
	}

	Ok(Head::Whole(Element {
		id,
		start,
		data: source.position(),
		size: (!all_ones).then_some(size),
	}))
}

/// Whether an id of `width` bytes is spelled the one way EBML allows: what follows its length
/// marker is not all ones, which is reserved, and could not be written in fewer bytes. All zeros
/// is reserved as well, except in one byte, where Matroska's `ChapterDisplay` is `0x80`.
fn canonical(id: u32, width: u32) -> bool {
	let bits = 7 * width;
	let all_ones = 1_u32.checked_shl(bits).map_or(u32::MAX, |bound| bound - 1);
	let value = id & all_ones;

	if value == all_ones {
		return false;
	}

	// The largest value the next shorter width holds is its own all ones, which is reserved
	let shorter = 1_u32.checked_shl(bits - 7).map_or(0, |bound| bound - 1);

	width == 1 || value >= shorter
}

/// The next child of a master, or `None` at its end.
fn child<R: Read + Seek>(source: &mut Source<R>, scope: Scope) -> Result<Option<Element>, Halt> {
	match scope.end {
		Some(end) if source.position() >= end => return Ok(None),
		// A master of unknown size can also end with the file
		None if source.position() >= source.len() => return Ok(None),
		_ => {}
	}

	let element = element(source)?;

	match (scope.end, element.end()) {
		(None, _) if level(element.id).is_some_and(|level| level <= scope.level) => {
			source.seek(element.start);

			Ok(None)
		}
		// A child cannot outgrow its master, and neither can its header
		(Some(scope_end), _) if element.data > scope_end => Err(element.malformed()),
		(Some(scope_end), Some(end)) if end > scope_end => Err(element.malformed()),
		_ => Ok(Some(element)),
	}
}

/// Moves past an element that was read or is not wanted.
fn skip<R: Read + Seek>(source: &mut Source<R>, element: &Element) -> Result<(), Halt> {
	// Only a master this reader enters can go without a size: nothing else says where it ends
	let end = element.end().ok_or_else(|| element.malformed())?;

	if end > source.len() {
		return Err(Stop::UnexpectedEnd.into());
	}

	source.seek(end);

	Ok(())
}

/// Moves past a master whose children were read. One of unknown size ended with its last child.
fn close<R: Read + Seek>(source: &mut Source<R>, master: &Element) -> Result<(), Halt> {
	if master.size.is_some() {
		skip(source, master)?;
	}

	Ok(())
}

/// An unsigned integer of up to eight bytes; an empty one is `default`, which for an element
/// with no default in the schema is zero. `None` for a size no integer has.
fn unsigned<R: Read + Seek>(
	source: &mut Source<R>,
	element: &Element,
	default: u64,
) -> Result<Option<u64>, Halt> {
	let size = element
		.size
		.and_then(|size| usize::try_from(size).ok())
		.filter(|size| *size <= 8);

	match size {
		None => Ok(None),
		Some(0) => Ok(Some(default)),
		Some(size) => {
			let mut bytes = [0; 8];
			source.seek(element.data);
			source.read_into(bytes.get_mut(8 - size..).unwrap_or_default())?;

			Ok(Some(u64::from_be_bytes(bytes)))
		}
	}
}

/// A float of four or eight bytes; an empty one is `default`. `None` for any other size.
fn float<R: Read + Seek>(
	source: &mut Source<R>,
	element: &Element,
	default: f64,
) -> Result<Option<f64>, Halt> {
	source.seek(element.data);

	Ok(match element.size {
		Some(0) => Some(default),
		Some(4) => Some(f64::from(f32::from_be_bytes(source.read_array()?))),
		Some(8) => Some(f64::from_be_bytes(source.read_array()?)),
		_ => None,
	})
}

/// A string; an empty one is `default`.
fn string<R: Read + Seek>(
	source: &mut Source<R>,
	element: &Element,
	default: &str,
) -> Result<String, Halt> {
	let size = element.size.ok_or_else(|| element.malformed())?;

	if size == 0 {
		return Ok(default.to_owned());
	}

	source.seek(element.data);

	source.read_text(size)
}

/// What the reader learned on its way through the Segment.
#[derive(Debug, Default)]
struct State {
	/// Where the Segment's content starts: `SeekHead` positions count from here.
	origin: u64,
	/// Where the Segment ends; `None` when its size is unknown.
	segment_end: Option<u64>,
	info_read: bool,
	tracks_read: bool,
	/// Where the `SeekHead` says Info and Tracks are.
	info_at: Option<Target>,
	tracks_at: Option<Target>,
	/// Every `SeekHead` position met or named so far. A position is tried once, whether or not
	/// a `SeekHead` turns out to be there, and the count is held to [`MAX_SEEK_HEADS`].
	seek_heads: Vec<u64>,
	/// Those of them not tried yet.
	seek_heads_waiting: Vec<u64>,
	clusters_reached: bool,
	walk: WalkEnd,
}

/// Where the walk through the Segment's children ended.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum WalkEnd {
	/// At the end of the Segment, or of a file whose Segment has no size.
	#[default]
	Segment,
	/// At a Cluster of unknown size, which only its content ends.
	Stopped,
	/// Where the walk had used its share of the budget.
	Budget,
	/// Where the file ends before the Segment's children do.
	Cut,
}

/// What a `SeekHead` says about where an element is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
	At(u64),
	/// Inside the Segment, and past the end of the file.
	PastEnd,
	/// Outside the Segment, or holding something other than what the entry names.
	Invalid,
}

impl State {
	/// What a `SeekHead` position, relative to the Segment, points at. A position outside the
	/// Segment, or too near its end for the shortest header, is wrong, not a sign of a cut:
	/// whatever follows the Segment is no part of it.
	fn target(&self, position: u64, len: u64) -> Target {
		let Some(at) = self.origin.checked_add(position) else {
			return Target::Invalid;
		};
		// One byte of id and one of size
		let least_end = at.checked_add(2);

		match self.segment_end {
			Some(end) if least_end.is_none_or(|least_end| least_end > end) => Target::Invalid,
			_ if at >= len => Target::PastEnd,
			_ => Target::At(at),
		}
	}

	/// Whether an element an index led to lies wholly inside the Segment.
	fn inside(&self, element: &Element) -> bool {
		match (self.segment_end, element.end()) {
			(Some(end), Some(element_end)) => element_end <= end,
			(Some(_), None) => false,
			(None, _) => true,
		}
	}

	/// Notes a `SeekHead` position; `true` when it is new.
	fn note_seek_head(&mut self, at: u64) -> Result<bool, Halt> {
		if self.seek_heads.contains(&at) {
			return Ok(false);
		}

		if self.seek_heads.len() >= MAX_SEEK_HEADS {
			return Err(Stop::Budget(Limit::SeekHeads).into());
		}

		self.seek_heads.push(at);

		Ok(true)
	}

	/// Whether the walk should read the `SeekHead` it met at `at`: one that is waiting is read
	/// now instead of later, one already tried is not read again.
	fn visit_seek_head(&mut self, at: u64) -> Result<bool, Halt> {
		if let Some(index) = self
			.seek_heads_waiting
			.iter()
			.position(|waiting| *waiting == at)
		{
			self.seek_heads_waiting.swap_remove(index);

			return Ok(true);
		}

		self.note_seek_head(at)
	}

	/// Names what the report lacks once the reading is over.
	fn settle(&self, media: &mut Media, finished: bool) {
		let reason = |target: Option<Target>| match target {
			_ if !finished => Reason::Stopped,
			Some(Target::PastEnd) => Reason::PastEnd,
			Some(Target::Invalid) => Reason::Invalid,
			_ => match self.walk {
				WalkEnd::Cut => Reason::PastEnd,
				WalkEnd::Stopped => Reason::NotIndexed,
				WalkEnd::Budget => Reason::Budget,
				WalkEnd::Segment => Reason::Absent,
			},
		};

		if !self.tracks_read {
			media.note_unread(Part::Tracks, reason(self.tracks_at));
		}

		if media.duration.is_none() {
			media.note_unread(Part::Duration, reason(self.info_at));
		}

		if media.expected_len.is_none() {
			media.note_unread(Part::ExpectedLen, Reason::Stopped);
		}
	}
}

pub(super) fn read<R: Read + Seek>(source: &mut Source<R>, media: &mut Media) -> Result<(), Halt> {
	let mut state = State::default();
	let result = document(source, media, &mut state);
	state.settle(media, result.is_ok());

	result
}

fn document<R: Read + Seek>(
	source: &mut Source<R>,
	media: &mut Media,
	state: &mut State,
) -> Result<(), Halt> {
	media.container = header(source)?;

	loop {
		if source.position() >= source.len() {
			// A header and no Segment: the file ends before its content begins
			return Err(Stop::UnexpectedEnd.into());
		}

		let element = element(source)?;

		if element.id == SEGMENT {
			return segment(source, &element, media, state);
		}

		skip(source, &element)?;
	}
}

/// Reads the EBML header and says which of the two document types the file is.
fn header<R: Read + Seek>(source: &mut Source<R>) -> Result<Container, Halt> {
	let header = element(source)?;

	if header.id != EBML {
		return Err(Halt::Unrecognised);
	}

	deeper(0)?;

	let scope = Scope::of(&header);
	let mut doc_type = None;

	while let Some(child) = child(source, scope)? {
		match child.id {
			DOC_TYPE => doc_type = Some(string(source, &child, "matroska")?),
			// Longer ids or sizes than this reader takes would be read wrong, not just slowly
			EBML_MAX_ID_LENGTH if unsigned(source, &child, 4)? > Some(u64::from(MAX_ID_BYTES)) => {
				return Err(Halt::Unrecognised);
			}
			EBML_MAX_SIZE_LENGTH
				if unsigned(source, &child, 8)? > Some(u64::from(MAX_SIZE_BYTES)) =>
			{
				return Err(Halt::Unrecognised);
			}
			_ => {}
		}

		skip(source, &child)?;
	}

	close(source, &header)?;

	match doc_type.as_deref() {
		// A header without a document type means Matroska
		None | Some("matroska") => Ok(Container::Matroska),
		Some("webm") => Ok(Container::WebM),
		Some(_) => Err(Halt::Unrecognised),
	}
}

fn segment<R: Read + Seek>(
	source: &mut Source<R>,
	segment: &Element,
	media: &mut Media,
	state: &mut State,
) -> Result<(), Halt> {
	let depth = deeper(0)?;
	let len = source.len();
	state.origin = segment.data;
	state.segment_end = segment.end();

	if let Some(end) = segment.end() {
		media.expected_len = Some(end);

		if end > len {
			media.note_truncation(Truncation::SegmentPastEnd { expected_len: end });
		}
	}

	let walked = walk(source, media, state, depth);

	// A walk stopped early says more about the length than a size that is unknown
	if walked.is_ok() && state.walk == WalkEnd::Budget {
		media.note_unread(Part::ExpectedLen, Reason::Budget);
	}

	if segment.size.is_none() {
		media.note_unread(Part::ExpectedLen, Reason::UnknownSize);
	}

	walked?;

	// What the walk did not reach, the index may still point at
	while !(state.info_read && state.tracks_read) {
		let Some(at) = state.seek_heads_waiting.pop() else {
			break;
		};

		if let Ok(pointed) = pointed(source, at, media, state)?
			&& pointed.id == SEEK_HEAD
			&& state.inside(&pointed)
		{
			seek_head(source, &pointed, media, state, depth)?;
		}
	}

	if !state.info_read
		&& let Some(Target::At(at)) = state.info_at
	{
		state.info_at = Some(follow(source, at, INFO, media, state, depth)?);
	}

	if !state.tracks_read
		&& let Some(Target::At(at)) = state.tracks_at
	{
		state.tracks_at = Some(follow(source, at, TRACKS, media, state, depth)?);
	}

	Ok(())
}

/// Goes through the Segment's children in file order: reads the ones the report needs and
/// skips the rest by their size, Clusters included, which it never enters. Every end it passes
/// is checked against the length of the file. Once Info and Tracks are read it reads no more than
/// headers, and once they are read or the first Cluster is passed, the walk stops where
/// [`Source::spare`] says its share of the budget is used.
fn walk<R: Read + Seek>(
	source: &mut Source<R>,
	media: &mut Media,
	state: &mut State,
	depth: u8,
) -> Result<(), Halt> {
	let len = source.len();
	let bound = state.segment_end.map_or(len, |end| end.min(len));

	loop {
		let start = source.position();

		// The end of the Segment, or of the file, comes before any budget
		if state.segment_end.is_some_and(|end| start >= end) {
			state.walk = WalkEnd::Segment;

			return Ok(());
		}

		if start >= len {
			let cut = state.segment_end.is_some_and(|end| end > len);
			state.walk = if cut { WalkEnd::Cut } else { WalkEnd::Segment };

			return Ok(());
		}

		let headers_read = state.info_read && state.tracks_read;
		let needed = !(state.clusters_reached || headers_read);

		if !needed && !source.spare() {
			state.walk = WalkEnd::Budget;

			return Ok(());
		}

		let child = match head(source, bound)? {
			Head::Whole(child) => child,
			// A header that cannot end inside its Segment is not a child of it
			Head::Short { needed: end }
				if state.segment_end.is_some_and(|segment| end > segment) =>
			{
				return Err(Stop::Malformed { offset: start }.into());
			}
			Head::Short { .. } if needed => return Err(Stop::UnexpectedEnd.into()),
			// The file ends inside the header of an element the report does not need
			Head::Short { needed: end } => {
				media.note_truncation(Truncation::HeaderPastEnd {
					offset: start,
					expected_len: end,
				});
				state.walk = WalkEnd::Cut;

				return Ok(());
			}
		};

		match (state.segment_end, child.end()) {
			// A Segment of unknown size ends where the next one, or another EBML header, begins
			(None, _) if level(child.id) == Some(0) => {
				source.seek(start);
				state.walk = WalkEnd::Segment;

				return Ok(());
			}
			(Some(segment), Some(end)) if end > segment => return Err(child.malformed()),
			_ => {}
		}

		if child.id == CLUSTER {
			state.clusters_reached = true;
		}

		if child.id != CLUSTER && !headers_read {
			if !top_level(source, &child, media, state, depth)? {
				state.walk = WalkEnd::Cut;

				return Ok(());
			}

			continue;
		}

		// Only a header: the element is skipped by its size, whatever it is
		match child.end() {
			Some(end) if end <= len => source.seek(end),
			Some(end) => {
				media.note_truncation(Truncation::ElementPastEnd {
					id: child.id,
					expected_len: end,
				});
				state.walk = WalkEnd::Cut;

				return Ok(());
			}
			// A Cluster can come without a size, and only its content ends it
			None if child.id == CLUSTER => {
				state.walk = WalkEnd::Stopped;

				return Ok(());
			}
			// A Segment of unknown size inside one of known size
			None => return Err(child.malformed()),
		}
	}
}

/// Reads the element a `SeekHead` entry points at, if it is the one the entry names and lies
/// inside the Segment.
fn follow<R: Read + Seek>(
	source: &mut Source<R>,
	at: u64,
	id: u32,
	media: &mut Media,
	state: &mut State,
	depth: u8,
) -> Result<Target, Halt> {
	match pointed(source, at, media, state)? {
		Ok(pointed) if pointed.id == id && state.inside(&pointed) => {
			top_level(source, &pointed, media, state, depth)?;

			Ok(Target::At(at))
		}
		Ok(_) => Ok(Target::Invalid),
		Err(target) => Ok(target),
	}
}

/// The header of the element at a position the index names, read from no byte past the end of
/// the Segment. An index that points into the middle of something, or at a header that cannot
/// end inside the Segment, is wrong about that one entry ([`Target::Invalid`]); it does not make
/// the rest of the file unreadable. A header the Segment has room for and the file ends inside
/// is a cut ([`Target::PastEnd`]).
fn pointed<R: Read + Seek>(
	source: &mut Source<R>,
	at: u64,
	media: &mut Media,
	state: &State,
) -> Result<Result<Element, Target>, Halt> {
	let len = source.len();
	let bound = state.segment_end.map_or(len, |end| end.min(len));
	source.seek(at);

	match head(source, bound) {
		Ok(Head::Whole(element)) => Ok(Ok(element)),
		Ok(Head::Short { needed }) if state.segment_end.is_none_or(|end| needed <= end) => {
			media.note_truncation(Truncation::HeaderPastEnd {
				offset: at,
				expected_len: needed,
			});

			Ok(Err(Target::PastEnd))
		}
		Ok(Head::Short { .. }) | Err(Halt::Stop(Stop::Malformed { .. })) => {
			Ok(Err(Target::Invalid))
		}
		Err(halt) => Err(halt),
	}
}

/// Reads or skips one child of the Segment. `false` when nothing can follow it in the file.
fn top_level<R: Read + Seek>(
	source: &mut Source<R>,
	element: &Element,
	media: &mut Media,
	state: &mut State,
	depth: u8,
) -> Result<bool, Halt> {
	let len = source.len();
	let end = element.end();

	if let Some(end) = end
		&& end > len
	{
		media.note_truncation(Truncation::ElementPastEnd {
			id: element.id,
			expected_len: end,
		});
	}

	match element.id {
		SEEK_HEAD if state.visit_seek_head(element.start)? => {
			seek_head(source, element, media, state, depth)?;
		}
		INFO if !state.info_read => {
			info(source, element, media, depth)?;
			state.info_read = true;
		}
		TRACKS if !state.tracks_read => {
			tracks(source, element, media, depth)?;
			state.tracks_read = true;
		}
		_ => match end {
			Some(end) if end <= len => source.seek(end),
			Some(_) => return Ok(false),
			None => return Err(element.malformed()),
		},
	}

	Ok(true)
}

fn seek_head<R: Read + Seek>(
	source: &mut Source<R>,
	head: &Element,
	media: &mut Media,
	state: &mut State,
	depth: u8,
) -> Result<(), Halt> {
	let depth = deeper(depth)?;
	let scope = Scope::of(head);

	while let Some(child) = child(source, scope)? {
		if child.id == SEEK {
			seek_entry(source, &child, media, state, depth)?;
		} else {
			skip(source, &child)?;
		}
	}

	close(source, head)
}

fn seek_entry<R: Read + Seek>(
	source: &mut Source<R>,
	entry: &Element,
	media: &mut Media,
	state: &mut State,
	depth: u8,
) -> Result<(), Halt> {
	deeper(depth)?;

	let scope = Scope::of(entry);
	let mut id = None;
	let mut position = None;

	while let Some(child) = child(source, scope)? {
		match child.id {
			// The id is written as the bytes it has in the file, which read as a number give it
			SEEK_ID => id = unsigned(source, &child, 0)?,
			SEEK_POSITION => position = unsigned(source, &child, 0)?,
			_ => {}
		}

		skip(source, &child)?;
	}

	close(source, entry)?;

	let id = id.and_then(|id| u32::try_from(id).ok());
	let (Some(id), Some(position)) = (id, position) else {
		return Ok(());
	};

	let target = state.target(position, source.len());

	if target == Target::PastEnd {
		media.note_truncation(Truncation::SeekPastEnd {
			id,
			target: state.origin.saturating_add(position),
		});
	}

	match (id, target) {
		(INFO, _) => state.info_at = state.info_at.or(Some(target)),
		(TRACKS, _) => state.tracks_at = state.tracks_at.or(Some(target)),
		(SEEK_HEAD, Target::At(at)) if state.note_seek_head(at)? => {
			state.seek_heads_waiting.push(at);
		}
		_ => {}
	}

	Ok(())
}

fn info<R: Read + Seek>(
	source: &mut Source<R>,
	info: &Element,
	media: &mut Media,
	depth: u8,
) -> Result<(), Halt> {
	deeper(depth)?;

	let scope = Scope::of(info);
	let mut scale = Some(DEFAULT_TIMESTAMP_SCALE);
	let mut ticks = None;
	let mut written = false;

	while let Some(child) = child(source, scope)? {
		match child.id {
			TIMESTAMP_SCALE => scale = unsigned(source, &child, DEFAULT_TIMESTAMP_SCALE)?,
			// Duration has no default: an empty one is zero, which is no duration
			DURATION => {
				written = true;
				ticks = float(source, &child, 0.0)?;
			}
			_ => {}
		}

		skip(source, &child)?;
	}

	close(source, info)?;

	media.duration = play_time(scale, ticks);

	if media.duration.is_none() {
		let reason = if written {
			Reason::Invalid
		} else {
			Reason::Absent
		};
		media.note_unread(Part::Duration, reason);
	}

	Ok(())
}

/// A duration in ticks of `scale` nanoseconds, as a time. The format wants a time scale above
/// zero and a duration above zero.
fn play_time(scale: Option<u64>, ticks: Option<f64>) -> Option<Duration> {
	let scale = scale.filter(|scale| *scale > 0)?;
	let ticks = ticks.filter(|ticks| ticks.is_finite() && *ticks > 0.0)?;
	// The scale as a float from its two halves, each of which a float holds exactly
	let high = u32::try_from(scale >> 32).ok()?;
	let low = u32::try_from(scale & u64::from(u32::MAX)).ok()?;
	let nanoseconds_per_tick = f64::from(high) * 4_294_967_296.0 + f64::from(low);

	// Refuses what is too long for a duration
	Duration::try_from_secs_f64(ticks * nanoseconds_per_tick / 1e9).ok()
}

fn tracks<R: Read + Seek>(
	source: &mut Source<R>,
	tracks: &Element,
	media: &mut Media,
	depth: u8,
) -> Result<(), Halt> {
	let depth = deeper(depth)?;
	let scope = Scope::of(tracks);

	while let Some(child) = child(source, scope)? {
		if child.id != TRACK_ENTRY {
			skip(source, &child)?;

			continue;
		}

		if media.tracks.len() >= MAX_TRACKS {
			return Err(Stop::Budget(Limit::Tracks).into());
		}

		let track = track_entry(source, &child, depth)?;
		media.tracks.push(track);
	}

	close(source, tracks)
}

/// A `TrackEntry` as the file writes it, before the format's defaults are applied.
#[derive(Debug, Default)]
struct Entry {
	number: Option<u64>,
	kind: Option<u64>,
	default: Option<u64>,
	forced: Option<u64>,
	name: Option<String>,
	language: Option<String>,
	language_bcp47: Option<String>,
	codec_id: Option<String>,
	width: Option<u64>,
	height: Option<u64>,
	channels: Option<u64>,
	rate: Option<f64>,
	output_rate: Option<f64>,
}

impl Entry {
	fn into_track(self) -> Track {
		let kind = match self.kind {
			Some(1) => TrackKind::Video,
			Some(2) => TrackKind::Audio,
			Some(0x11) => TrackKind::Subtitle,
			_ => TrackKind::Other,
		};
		let audio = kind == TrackKind::Audio;
		let codec_id = self.codec_id.unwrap_or_default();
		let language = match (self.language_bcp47, self.language) {
			(Some(tag), _) if !tag.is_empty() => Language::new(&tag, LanguageSource::Bcp47),
			(_, Some(code)) => Language::new(&code, LanguageSource::Iso639),
			_ => Language::new("eng", LanguageSource::Implied),
		};
		let narrow = |value: Option<u64>| value.and_then(|value| u32::try_from(value).ok());
		// The rate after a decoder has doubled it, where the file tells the two apart
		let rate = self.output_rate.or(self.rate).and_then(whole_number);

		Track {
			number: self.number.unwrap_or_default(),
			kind,
			codec: Codec::from_matroska(&codec_id),
			codec_id,
			language: Some(language),
			// A muxer may leave out an element that holds the format's default: a track is the
			// default one unless it says otherwise, and an audio track is 8 kHz mono
			default: self.default != Some(0),
			forced: self.forced.is_some_and(|forced| forced != 0),
			name: self.name.filter(|name| !name.is_empty()),
			width: narrow(self.width),
			height: narrow(self.height),
			channels: narrow(self.channels).or(audio.then_some(1)),
			sample_rate: rate.or(audio.then_some(8000)),
		}
	}
}

fn track_entry<R: Read + Seek>(
	source: &mut Source<R>,
	entry: &Element,
	depth: u8,
) -> Result<Track, Halt> {
	let depth = deeper(depth)?;
	let scope = Scope::of(entry);
	let mut read = Entry::default();

	while let Some(child) = child(source, scope)? {
		match child.id {
			TRACK_NUMBER => read.number = unsigned(source, &child, 0)?,
			TRACK_TYPE => read.kind = unsigned(source, &child, 0)?,
			FLAG_DEFAULT => read.default = unsigned(source, &child, 1)?,
			FLAG_FORCED => read.forced = unsigned(source, &child, 0)?,
			NAME => read.name = Some(string(source, &child, "")?),
			LANGUAGE => read.language = Some(string(source, &child, "eng")?),
			LANGUAGE_BCP47 => read.language_bcp47 = Some(string(source, &child, "")?),
			CODEC_ID => read.codec_id = Some(string(source, &child, "")?),
			VIDEO | AUDIO => {
				settings(source, &child, &mut read, depth)?;

				continue;
			}
			_ => {}
		}

		skip(source, &child)?;
	}

	close(source, entry)?;

	Ok(read.into_track())
}

/// Reads the Video or the Audio master of a track.
fn settings<R: Read + Seek>(
	source: &mut Source<R>,
	master: &Element,
	read: &mut Entry,
	depth: u8,
) -> Result<(), Halt> {
	deeper(depth)?;

	let scope = Scope::of(master);

	while let Some(child) = child(source, scope)? {
		match child.id {
			PIXEL_WIDTH => read.width = unsigned(source, &child, 0)?,
			PIXEL_HEIGHT => read.height = unsigned(source, &child, 0)?,
			CHANNELS => read.channels = unsigned(source, &child, 1)?,
			SAMPLING_FREQUENCY => read.rate = float(source, &child, 8000.0)?,
			// Empty, it is the sampling frequency, which is what an absent one means too
			OUTPUT_SAMPLING_FREQUENCY if child.size == Some(0) => {}
			OUTPUT_SAMPLING_FREQUENCY => read.output_rate = float(source, &child, 0.0)?,
			_ => {}
		}

		skip(source, &child)?;
	}

	close(source, master)
}
