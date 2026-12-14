//! The MP4 and `QuickTime` header reader.
//!
//! It walks the top-level boxes for `ftyp` and `moov`, wherever in the file `moov` is, and inside
//! `moov` follows one fixed path per track:
//!
//! ```text
//! moov ─ mvhd
//!      ├ mvex                      (its presence: the file is fragmented)
//!      └ trak ─ tkhd
//!             ├ udta ─ name
//!             └ mdia ─ mdhd, hdlr, elng
//!                    └ minf ─ stbl ─ stsd ─ the first sample entry
//! ```
//!
//! Every other box is skipped by its size, the sample tables and `mdat` among them. Past `moov`,
//! the top-level boxes are walked only to check their ends against the length of the file, and
//! only while [`Source::spare`] says the walk has budget to spare: the fragments of a long
//! fragmented file run to thousands.

use std::io::{Read, Seek};
use std::time::Duration;

use super::source::{Halt, Source, deeper};
use super::{
	Codec, Container, Language, LanguageSource, Limit, MAX_TRACKS, Media, Part, Reason, Stop,
	Track, TrackKind, Truncation, whole_number,
};

/// The box types a file of this family starts with. A file that starts with anything else is not
/// taken for one, whatever follows.
const FIRST_BOXES: [&[u8; 4]; 7] = [
	b"ftyp", b"moov", b"mdat", b"free", b"skip", b"wide", b"pnot",
];

/// How much of a sample entry is read, after its size and type: enough for the picture size of a
/// video entry and for the channel count and sample rate of every version of a sound entry.
const ENTRY_BYTES: usize = 44;

/// The display flag of a `tx3g` entry that says every sample of the track is forced.
const ALL_SAMPLES_FORCED: u32 = 0x8000_0000;

/// Whether the four bytes after a file's first size field name a box this family starts with.
pub(super) fn starts_with(kind: [u8; 4]) -> bool {
	FIRST_BOXES.contains(&&kind)
}

/// The header of one box.
#[derive(Debug, Clone, Copy)]
struct Atom {
	kind: [u8; 4],
	/// Where its content starts, after the size, the type and any extended type.
	data: u64,
	/// Where the header says it ends, which can be past the end of the file.
	end: u64,
	/// Written with the size 0 at the top level: it runs to the end of the file, however long
	/// that is.
	open: bool,
}

/// The next box before `scope_end`, inside `parent`. `None` when no box header fits, or when the
/// terminator of zeros that `QuickTime` ends user data with is next.
fn next<R: Read + Seek>(
	source: &mut Source<R>,
	scope_end: u64,
	parent: [u8; 4],
) -> Result<Option<Atom>, Halt> {
	match head(source, scope_end, Some(parent))? {
		Head::Whole(atom) => Ok(Some(atom)),
		Head::End => Ok(None),
		// Only the top level, which the file ends, has headers cut short
		Head::Short { .. } => Err(Stop::UnexpectedEnd.into()),
	}
}

/// A box header, or the lack of one.
#[derive(Debug, Clone, Copy)]
enum Head {
	Whole(Atom),
	/// The boxes end here.
	End,
	/// At the top level, the file ends inside a header that would end at `needed` at the least,
	/// as far as its first bytes tell.
	Short {
		needed: u64,
	},
}

/// The box header at the current position, inside `parent` or at the top level when that is
/// `None`. Inside a box, a few bytes too few for a header end its children; at the top level,
/// where `scope_end` is the end of the file, they are a header the file ends inside.
fn head<R: Read + Seek>(
	source: &mut Source<R>,
	scope_end: u64,
	parent: Option<[u8; 4]>,
) -> Result<Head, Halt> {
	let start = source.position();
	let room = scope_end.saturating_sub(start);
	let short = |header: u64| Head::Short {
		needed: start.saturating_add(header),
	};

	if room == 0 || (room < 8 && parent.is_some()) {
		return Ok(Head::End);
	}

	if room < 8 {
		source.visit()?;

		// A size of 1 already says a large size follows the type
		return Ok(match room {
			4.. if source.read_array::<4>()? == [0, 0, 0, 1] => short(16),
			_ => short(8),
		});
	}

	source.visit()?;

	let malformed = || Halt::Stop(Stop::Malformed { offset: start });
	let [s0, s1, s2, s3, kind @ ..] = source.read_array::<8>()?;
	let size = u32::from_be_bytes([s0, s1, s2, s3]);

	if size == 0 && kind == [0; 4] && parent == Some(*b"udta") {
		return Ok(Head::End);
	}

	// A large size takes eight bytes after the type, and `uuid` sixteen of its own type
	let large = size == 1;
	let header = 8 + if large { 8 } else { 0 } + if &kind == b"uuid" { 16 } else { 0 };

	if room < header {
		return match parent {
			Some(_) => Err(malformed()),
			None => Ok(short(header)),
		};
	}

	let end = match size {
		// To the end of what holds it: the file at the top level
		0 => scope_end,
		1 => start
			.checked_add(u64::from_be_bytes(source.read_array()?))
			.ok_or_else(malformed)?,
		size => start.checked_add(u64::from(size)).ok_or_else(malformed)?,
	};

	// A size smaller than the header that holds it would send the walk backwards
	if end < start.saturating_add(header) {
		return Err(malformed());
	}

	if &kind == b"uuid" {
		source.read_array::<16>()?;
	}

	if parent.is_some() {
		if end > scope_end {
			return Err(malformed());
		}

		// Its parent runs past the end of the file, and so does it
		if end > source.len() {
			return Err(Stop::UnexpectedEnd.into());
		}
	}

	Ok(Head::Whole(Atom {
		kind,
		data: source.position(),
		end,
		open: size == 0 && parent.is_none(),
	}))
}

/// `N` bytes of a box's content at `offset`, or `None` when the box is too short to hold them.
fn field<R: Read + Seek, const N: usize>(
	source: &mut Source<R>,
	atom: &Atom,
	offset: u64,
) -> Result<Option<[u8; N]>, Halt> {
	let start = atom.data.saturating_add(offset);
	let end = start.saturating_add(u64::try_from(N).unwrap_or(u64::MAX));

	if end > atom.end {
		return Ok(None);
	}

	source.seek(start);

	source.read_array().map(Some)
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
	let field = bytes.get(at..at.checked_add(2)?)?;

	Some(u16::from_be_bytes(field.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
	let field = bytes.get(at..at.checked_add(4)?)?;

	Some(u32::from_be_bytes(field.try_into().ok()?))
}

fn f64_at(bytes: &[u8], at: usize) -> Option<f64> {
	let field = bytes.get(at..at.checked_add(8)?)?;

	Some(f64::from_be_bytes(field.try_into().ok()?))
}

/// The two numbers of `mvhd` the duration is made of.
#[derive(Debug, Clone, Copy)]
struct MovieHeader {
	timescale: u32,
	duration: u64,
	/// All bits set: the writer did not know the duration.
	indefinite: bool,
}

/// What is known of `mvhd`.
#[derive(Debug, Clone, Copy, Default)]
enum Header {
	#[default]
	Missing,
	/// It is there in a version this reader does not know, or too short for its version.
	Invalid,
	Read(MovieHeader),
}

/// What the reader learned on its way through the file.
#[derive(Debug, Default)]
struct State {
	movie_read: bool,
	header: Header,
	fragmented: bool,
	/// Why there is no `moov`, if the file says: a top-level box ran past the end of the file
	/// before one was found, or fragments came first.
	no_movie: Option<Reason>,
}

impl State {
	/// Names what the report lacks once the reading is over.
	fn settle(&self, media: &mut Media, finished: bool) {
		let missing = if finished {
			self.no_movie.unwrap_or(Reason::Absent)
		} else {
			Reason::Stopped
		};

		if !self.movie_read {
			media.note_unread(Part::Tracks, missing);
		}

		match self.header {
			Header::Read(header) if header.timescale == 0 || header.indefinite => {
				media.note_unread(Part::Duration, Reason::Invalid);
			}
			Header::Read(header) if header.duration == 0 && self.fragmented => {
				media.note_unread(Part::Duration, Reason::Fragmented);
			}
			Header::Read(header) => media.duration = play_time(header),
			Header::Invalid => media.note_unread(Part::Duration, Reason::Invalid),
			Header::Missing => media.note_unread(Part::Duration, missing),
		}

		if media.expected_len.is_none() {
			media.note_unread(Part::ExpectedLen, Reason::Stopped);
		}
	}
}

/// A duration in units of `1 / timescale` seconds, as a time.
fn play_time(header: MovieHeader) -> Option<Duration> {
	let timescale = u64::from(header.timescale);
	let seconds = header.duration.checked_div(timescale)?;
	let rest = u128::from(header.duration.checked_rem(timescale)?);
	let nanoseconds = rest * 1_000_000_000 / u128::from(timescale);

	Some(Duration::new(seconds, u32::try_from(nanoseconds).ok()?))
}

pub(super) fn read<R: Read + Seek>(source: &mut Source<R>, media: &mut Media) -> Result<(), Halt> {
	let mut state = State::default();
	let result = file(source, media, &mut state);
	state.settle(media, result.is_ok());

	result
}

fn file<R: Read + Seek>(
	source: &mut Source<R>,
	media: &mut Media,
	state: &mut State,
) -> Result<(), Halt> {
	let len = source.len();

	loop {
		// With the movie read, the rest is only a check of where the boxes end
		if state.movie_read && !source.spare() {
			media.note_unread(Part::ExpectedLen, Reason::Budget);

			return Ok(());
		}

		let start = source.position();
		let atom = match head(source, len, None)? {
			Head::Whole(atom) => atom,
			Head::End => {
				media.expected_len = Some(start);

				return Ok(());
			}
			Head::Short { needed } => {
				media.note_truncation(Truncation::HeaderPastEnd {
					offset: start,
					expected_len: needed,
				});
				media.note_unread(Part::ExpectedLen, Reason::PastEnd);

				if !state.movie_read {
					state.no_movie = Some(Reason::PastEnd);
				}

				return Ok(());
			}
		};

		if atom.end > len {
			media.note_truncation(Truncation::BoxPastEnd {
				kind: atom.kind,
				expected_len: atom.end,
			});
			if !state.movie_read {
				state.no_movie = Some(Reason::PastEnd);
			}
		}

		match &atom.kind {
			b"ftyp" => {
				// A file with no `ftyp` at all is one from before MP4, and stays QuickTime
				if field(source, &atom, 0)? != Some(*b"qt  ") {
					media.container = Container::Mp4;
				}
			}
			b"moov" if !state.movie_read => {
				movie(source, &atom, media, state)?;
				state.movie_read = true;
				state.no_movie = None;
			}
			b"moof" => state.fragmented = true,
			_ => {}
		}

		if atom.end >= len {
			if atom.open {
				media.note_unread(Part::ExpectedLen, Reason::UnknownSize);
			} else {
				media.expected_len = Some(atom.end);
			}

			return Ok(());
		}

		// Fragments with no movie in front of them: whatever the movie would say about them is
		// somewhere among thousands of them, if anywhere
		if &atom.kind == b"moof" && !state.movie_read {
			// They are not walked to look for one
			state.no_movie = Some(Reason::NotIndexed);
			media.note_unread(Part::ExpectedLen, Reason::Fragmented);

			return Ok(());
		}

		source.seek(atom.end);
	}
}

fn movie<R: Read + Seek>(
	source: &mut Source<R>,
	moov: &Atom,
	media: &mut Media,
	state: &mut State,
) -> Result<(), Halt> {
	let depth = deeper(0)?;

	while let Some(child) = next(source, moov.end, *b"moov")? {
		match &child.kind {
			b"mvhd" => {
				state.header = movie_header(source, &child)?.map_or(Header::Invalid, Header::Read);
			}
			b"trak" => {
				if media.tracks.len() >= MAX_TRACKS {
					return Err(Stop::Budget(Limit::Tracks).into());
				}

				let track = track(source, &child, depth)?;
				media.tracks.push(track);
			}
			b"mvex" => state.fragmented = true,
			_ => {}
		}

		source.seek(child.end);
	}

	Ok(())
}

fn movie_header<R: Read + Seek>(
	source: &mut Source<R>,
	mvhd: &Atom,
) -> Result<Option<MovieHeader>, Halt> {
	// After the version and flags come two dates, four bytes each in version 0 and eight in 1
	Ok(match field(source, mvhd, 0)? {
		Some([0, _, _, _]) => {
			field::<R, 8>(source, mvhd, 12)?.map(|[t0, t1, t2, t3, duration @ ..]| {
				let duration = u32::from_be_bytes(duration);

				MovieHeader {
					timescale: u32::from_be_bytes([t0, t1, t2, t3]),
					duration: u64::from(duration),
					indefinite: duration == u32::MAX,
				}
			})
		}
		Some([1, _, _, _]) => {
			field::<R, 12>(source, mvhd, 20)?.map(|[t0, t1, t2, t3, duration @ ..]| {
				let duration = u64::from_be_bytes(duration);

				MovieHeader {
					timescale: u32::from_be_bytes([t0, t1, t2, t3]),
					duration,
					indefinite: duration == u64::MAX,
				}
			})
		}
		_ => None,
	})
}

/// The first sample entry of a track: its type and the start of its content.
#[derive(Debug, Clone, Copy)]
struct SampleEntry {
	kind: [u8; 4],
	body: [u8; ENTRY_BYTES],
	len: usize,
}

/// A `trak` as the file writes it.
#[derive(Debug, Default)]
struct Draft {
	id: Option<u32>,
	enabled: Option<bool>,
	handler: Option<[u8; 4]>,
	packed_language: Option<u16>,
	extended_language: Option<String>,
	name: Option<String>,
	entry: Option<SampleEntry>,
}

impl Draft {
	fn into_track(self) -> Track {
		let kind = match self.handler.as_ref() {
			Some(b"vide") => TrackKind::Video,
			Some(b"soun") => TrackKind::Audio,
			Some(b"sbtl" | b"subt" | b"text" | b"subp" | b"clcp") => TrackKind::Subtitle,
			_ => TrackKind::Other,
		};
		let language = match (self.extended_language, self.packed_language) {
			(Some(tag), _) if !tag.is_empty() => Some(Language::new(&tag, LanguageSource::Bcp47)),
			// Unspecified
			(_, Some(0x7FFF)) => None,
			// Below the smallest packed code, `aaa`, are the numbered Macintosh codes
			(_, Some(number @ ..0x400)) => Some(Language::macintosh(number)),
			(_, Some(packed)) => {
				unpack_language(packed).map(|code| Language::new(&code, LanguageSource::Iso639))
			}
			_ => None,
		};
		let mut track = Track {
			number: self.id.map_or_default(u64::from),
			kind,
			codec_id: String::new(),
			codec: Codec::Unknown,
			language,
			default: self.enabled.unwrap_or(true),
			forced: false,
			name: self.name.filter(|name| !name.is_empty()),
			width: None,
			height: None,
			channels: None,
			sample_rate: None,
		};

		let Some(entry) = self.entry else {
			return track;
		};

		let body = entry.body.get(..entry.len).unwrap_or_default();
		let written = |value: u32| (value != 0).then_some(value);
		track.codec_id = String::from_utf8_lossy(&entry.kind).into_owned();
		track.codec = Codec::from_sample_entry(entry.kind);

		// Six reserved bytes and a data reference index open every entry; what follows depends
		// on the kind of track
		match kind {
			TrackKind::Video => {
				track.width = u16_at(body, 24).map(u32::from).and_then(written);
				track.height = u16_at(body, 26).map(u32::from).and_then(written);
			}
			// Version 2 of QuickTime's sound entry moves both numbers behind the fixed part
			TrackKind::Audio if u16_at(body, 8) == Some(2) => {
				track.sample_rate = f64_at(body, 32).and_then(whole_number).and_then(written);
				track.channels = u32_at(body, 40).and_then(written);
			}
			TrackKind::Audio => {
				track.channels = u16_at(body, 16).map(u32::from).and_then(written);
				// A 16.16 fixed-point number; rates are whole
				track.sample_rate = u16_at(body, 24).map(u32::from).and_then(written);
			}
			TrackKind::Subtitle => {
				track.forced = &entry.kind == b"tx3g"
					&& u32_at(body, 8).is_some_and(|flags| flags & ALL_SAMPLES_FORCED != 0);
			}
			TrackKind::Other => {}
		}

		track
	}
}

/// The ISO 639-2 code `mdhd` packs into fifteen bits, five a letter. `None` for bits that do not
/// spell three letters.
fn unpack_language(packed: u16) -> Option<String> {
	let letters = [10_u16, 5, 0].map(|shift| {
		let letter = u8::try_from((packed >> shift) & 0x1F).unwrap_or_default();

		char::from(letter + 0x60)
	});

	(packed >> 15 == 0 && letters.iter().all(char::is_ascii_lowercase))
		.then(|| letters.iter().collect())
}

fn track<R: Read + Seek>(source: &mut Source<R>, trak: &Atom, depth: u8) -> Result<Track, Halt> {
	let depth = deeper(depth)?;
	let mut draft = Draft::default();

	while let Some(child) = next(source, trak.end, *b"trak")? {
		match &child.kind {
			b"tkhd" => track_header(source, &child, &mut draft)?,
			b"mdia" => media_box(source, &child, &mut draft, depth)?,
			b"udta" => match user_data(source, &child, &mut draft, depth) {
				// User data is free-form, and a broken box in it says nothing about the track
				Err(Halt::Stop(Stop::Malformed { .. })) => {}
				other => other?,
			},
			_ => {}
		}

		source.seek(child.end);
	}

	Ok(draft.into_track())
}

fn track_header<R: Read + Seek>(
	source: &mut Source<R>,
	tkhd: &Atom,
	draft: &mut Draft,
) -> Result<(), Halt> {
	let Some([version, _, _, flags]) = field(source, tkhd, 0)? else {
		return Ok(());
	};

	// The track id follows two dates, as wide as the version makes them
	let id = match version {
		0 => field(source, tkhd, 12)?,
		1 => field(source, tkhd, 20)?,
		_ => None,
	};

	draft.id = id.map(u32::from_be_bytes);
	draft.enabled = Some(flags & 1 != 0);

	Ok(())
}

fn user_data<R: Read + Seek>(
	source: &mut Source<R>,
	udta: &Atom,
	draft: &mut Draft,
	depth: u8,
) -> Result<(), Halt> {
	deeper(depth)?;

	while let Some(child) = next(source, udta.end, *b"udta")? {
		if &child.kind == b"name" {
			source.seek(child.data);
			draft.name = Some(source.read_text(child.end.saturating_sub(child.data))?);
		}

		source.seek(child.end);
	}

	Ok(())
}

fn media_box<R: Read + Seek>(
	source: &mut Source<R>,
	mdia: &Atom,
	draft: &mut Draft,
	depth: u8,
) -> Result<(), Halt> {
	let depth = deeper(depth)?;

	while let Some(child) = next(source, mdia.end, *b"mdia")? {
		match &child.kind {
			b"mdhd" => {
				// The language follows two dates, a time scale and a duration
				let language = match field(source, &child, 0)? {
					Some([0, _, _, _]) => field(source, &child, 20)?,
					Some([1, _, _, _]) => field(source, &child, 32)?,
					_ => None,
				};
				draft.packed_language = language.map(u16::from_be_bytes);
			}
			b"hdlr" => {
				// Behind the version and flags and four bytes that are zero in MP4
				draft.handler = field(source, &child, 8)?;
			}
			b"elng" => {
				let tag = child.data.saturating_add(4);

				if tag <= child.end {
					source.seek(tag);
					draft.extended_language = Some(source.read_text(child.end - tag)?);
				}
			}
			b"minf" => sample_description(source, &child, draft, depth)?,
			_ => {}
		}

		source.seek(child.end);
	}

	Ok(())
}

/// Follows `minf` down to `stsd` and keeps the first sample entry.
fn sample_description<R: Read + Seek>(
	source: &mut Source<R>,
	minf: &Atom,
	draft: &mut Draft,
	depth: u8,
) -> Result<(), Halt> {
	let depth = deeper(depth)?;

	while let Some(stbl) = next(source, minf.end, *b"minf")? {
		if &stbl.kind == b"stbl" {
			let depth = deeper(depth)?;

			while let Some(stsd) = next(source, stbl.end, *b"stbl")? {
				if &stsd.kind == b"stsd" {
					deeper(depth)?;
					draft.entry = first_entry(source, &stsd)?;
				}

				source.seek(stsd.end);
			}
		}

		source.seek(stbl.end);
	}

	Ok(())
}

fn first_entry<R: Read + Seek>(
	source: &mut Source<R>,
	stsd: &Atom,
) -> Result<Option<SampleEntry>, Halt> {
	// Version and flags, then the entry count
	let Some([_, _, _, _, count @ ..]) = field::<R, 8>(source, stsd, 0)? else {
		return Ok(None);
	};

	if u32::from_be_bytes(count) == 0 {
		return Ok(None);
	}

	// The count is not followed: one entry is read however many the box says it has. It is a
	// box like any other and must fit inside the description
	source.seek(stsd.data.saturating_add(8));

	let Some(entry) = next(source, stsd.end, *b"stsd")? else {
		return Ok(None);
	};

	let available = entry.end.saturating_sub(entry.data);
	let len =
		usize::try_from(available).map_or(ENTRY_BYTES, |available| available.min(ENTRY_BYTES));
	let mut body = [0; ENTRY_BYTES];

	source.read_into(body.get_mut(..len).unwrap_or_default())?;

	Ok(Some(SampleEntry {
		kind: entry.kind,
		body,
		len,
	}))
}
