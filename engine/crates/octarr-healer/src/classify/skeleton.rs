//! What is kept of a message no template reads: its skeleton, and the fingerprint of it.
//!
//! A skeleton keeps the words the apps write themselves and puts a slot, `{}`, in place of
//! everything else. Some things are slots whatever they hold:
//!
//! - a quoted segment, between single, double, typographic, angle or corner quotes or
//!   backticks, and a segment the apps put a value in, between brackets, parentheses or
//!   braces. A quote opens one at the start of a piece or right after punctuation, as in
//!   `Error:"…"`, but not after a letter or a digit, where it is an apostrophe;
//! - a piece that looks like a path, a URL or an address, or that holds a digit: a number, a
//!   size, a duration, a version, most hashes. A path may have spaces in it, so a path runs on
//!   to the last later piece that has a path separator in it or a dot inside it, as a file name
//!   has, and everything between is in its slot.
//!
//! Any other word is a slot unless the apps write it, spelled and cased as they would. Runs of
//! slots are one slot.
//!
//! This makes the skeleton coarse, but it does not make it free of what the message is about.
//! A title made only of words the apps use reads like the apps' own words and stays, and so
//! do the last words of a path that ends in a folder with spaces in its name, which nothing
//! tells from the words of the message after the path. The [`Fingerprint`] is a plain hash of the
//! skeleton, so it hides none of that: anyone who guesses a skeleton can check the guess
//! against it. Both are diagnostic data for the owner's machine. The fingerprint groups and
//! counts unknown messages there, where a title that stays can at worst split a group in two,
//! and the skeleton is for the signed-in owner to read beside the raw message. Neither is a
//! metric label or a log field.

use std::fmt;

use super::text::step;
use super::vocabulary;

/// What stands in a skeleton for everything that is not a word of the apps.
pub(super) const SLOT: &str = "{}";

/// How many pieces of a message a skeleton reads, a quoted segment being one piece. A message
/// longer than that is known by its start.
pub(super) const LONGEST_SKELETON: usize = 48;

/// A run of fixed words this short between two slots is taken to belong to them. The small
/// words inside a title ("of the") are words of the apps too, and they must not split it.
const SHORTEST_KEPT_RUN: usize = 3;

/// The quotes and brackets a segment opens with, and what may close it.
const QUOTES: [(char, &[char]); 15] = [
	('\'', &['\'', '\u{2019}']),
	('"', &['"']),
	('`', &['`']),
	('\u{2018}', &['\u{2019}']),
	('\u{201c}', &['\u{201d}', '\u{201c}']),
	('\u{201e}', &['\u{201c}', '\u{201d}']),
	('\u{ab}', &['\u{bb}']),
	('\u{2039}', &['\u{203a}']),
	('\u{300c}', &['\u{300d}']),
	('\u{300e}', &['\u{300f}']),
	('<', &['>']),
	('[', &[']']),
	('(', &[')']),
	('{', &['}']),
	('\u{ff08}', &['\u{ff09}']),
];

/// The brackets, which may hold more of themselves: `(Example (2024))` is one segment.
const fn nests(open: char) -> bool {
	matches!(open, '<' | '[' | '(' | '{' | '\u{ff08}')
}

/// The quotes that also serve as an apostrophe, and so close a segment only where no letter
/// or digit follows them: `'Example's Show'` is one segment.
const fn doubles_as_apostrophe(close: char) -> bool {
	matches!(close, '\'' | '\u{2019}')
}

/// One piece of a skeleton.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Piece {
	/// A word of the apps, in lower case.
	Fixed(String),
	Slot,
}

/// Reads a message into pieces, one character at a time and never twice.
struct Reader {
	pieces: Vec<Piece>,
	/// The piece being read, up to the next space.
	current: String,
	/// Whether the piece being read opens a sentence.
	opens_sentence: bool,
	/// How many pieces have been read, a quoted segment and a word alike.
	read: usize,
	/// Where in `pieces` the slot of the last path stands, so that a later piece of the same
	/// path takes in everything since.
	path: Option<usize>,
}

impl Reader {
	fn push(&mut self, piece: Piece) {
		self.read += 1;
		match (self.pieces.last(), &piece) {
			(Some(Piece::Slot), Piece::Slot) => {}
			_ => self.pieces.push(piece),
		}
	}

	/// Ends the piece being read.
	fn flush(&mut self) {
		let piece = std::mem::take(&mut self.current);
		if piece.is_empty() {
			return;
		}
		let opens_sentence = self.opens_sentence;
		self.opens_sentence = piece.ends_with(['.', '!', '?']);
		let core = piece.trim_matches(|c: char| !c.is_alphanumeric());
		if core.is_empty() {
			return;
		}
		// A path with spaces in it reads as several pieces. Every piece from the first that has
		// a path separator to the last that has one, or that has a dot inside it as a file
		// name does, is taken to be part of it.
		let continues = self.path.is_some() && core.contains('.');
		if continues || piece.contains(['/', '\\']) {
			self.read += 1;
			if let Some(slot) = self.path {
				self.pieces.truncate(slot + 1);
			} else {
				if self.pieces.last() != Some(&Piece::Slot) {
					self.pieces.push(Piece::Slot);
				}
				self.path = self.pieces.len().checked_sub(1);
			}
			return;
		}
		// "file(s)" is the one way the apps put punctuation inside a word.
		let core = core.strip_suffix("(s").unwrap_or(core);
		let variable = piece.contains('@')
			|| piece.contains("://")
			|| core.contains(|c: char| {
				c.is_ascii_digit() || (!c.is_alphabetic() && !matches!(c, '-' | '\''))
			});
		// Inside a sentence, a capital on a word the apps write in lower case is the mark of a
		// title: "the grabbed release: The Example" must not keep its "The".
		let fixed = !variable
			&& vocabulary::contains(core)
			&& (opens_sentence || !vocabulary::is_sentence_case(core));
		if fixed {
			self.push(Piece::Fixed(core.to_ascii_lowercase()));
		} else {
			self.push(Piece::Slot);
		}
	}
}

/// The skeleton of a message no template reads.
pub(super) fn skeleton(text: &str) -> String {
	let mut pieces = Reader {
		pieces: Vec::new(),
		current: String::new(),
		opens_sentence: true,
		read: 0,
		path: None,
	};
	let mut chars = text.chars().peekable();
	while let Some(c) = chars.next() {
		step(1);
		if pieces.read >= LONGEST_SKELETON {
			break;
		}
		if c.is_whitespace() {
			pieces.flush();
			continue;
		}
		let closes = QUOTES
			.iter()
			.find(|(open, _)| *open == c)
			.map(|(_, closes)| *closes);
		// After a letter or a digit, a quote is an apostrophe or part of a word. After
		// punctuation, as in `Error:"…"`, it opens a segment, and what came before is a piece.
		let opens = !pieces
			.current
			.ends_with(|before: char| before.is_alphanumeric());
		let Some(closes) = closes.filter(|_| opens) else {
			pieces.current.push(c);
			continue;
		};
		pieces.flush();
		// A quoted segment is one slot whatever it holds. One that never closes takes the
		// rest of the message.
		let mut depth = 0_usize;
		while let Some(inside) = chars.next() {
			step(1);
			if nests(c) && inside == c {
				depth += 1;
			} else if closes.contains(&inside) {
				let apostrophe = doubles_as_apostrophe(inside)
					&& chars.peek().is_some_and(|next| next.is_alphanumeric());
				if apostrophe {
					continue;
				}
				if depth == 0 {
					break;
				}
				depth -= 1;
			}
		}
		pieces.push(Piece::Slot);
		pieces.opens_sentence = false;
	}
	pieces.flush();
	write(&pieces.pieces)
}

/// The pieces as text: fixed words in lower case and slots, with single spaces between them.
fn write(pieces: &[Piece]) -> String {
	// Pieces alternate between runs of fixed words and slots. Where there is a slot at all,
	// every short run of fixed words has one beside it and joins it.
	let has_slot = pieces.contains(&Piece::Slot);
	let mut kept: Vec<&str> = Vec::new();
	let mut run: Vec<&str> = Vec::new();
	for piece in pieces {
		match piece {
			Piece::Fixed(word) => run.push(word),
			Piece::Slot => {
				close_run(&mut run, &mut kept, has_slot);
				push_slot(&mut kept);
			}
		}
	}
	close_run(&mut run, &mut kept, has_slot);
	kept.join(" ")
}

/// Adds a run of fixed words, or a slot in its place when it is too short to stand alone.
fn close_run<'a>(run: &mut Vec<&'a str>, kept: &mut Vec<&'a str>, has_slot: bool) {
	if run.is_empty() {
		return;
	}
	if has_slot && run.len() < SHORTEST_KEPT_RUN {
		push_slot(kept);
		run.clear();
	} else {
		kept.append(run);
	}
}

/// Adds a slot, unless one ends the skeleton already.
fn push_slot(kept: &mut Vec<&str>) {
	if kept.last() != Some(&SLOT) {
		kept.push(SLOT);
	}
}

/// A short, stable name for an unknown message, taken from its skeleton.
///
/// Two messages have the same fingerprint when their skeletons are equal, so it is the same
/// for messages that differ only in what stands in their slots. The value depends on the
/// skeleton alone: not on the process, the platform or the version of the compiler, so it can
/// be stored and compared across restarts. It prints as sixteen hexadecimal digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Fingerprint(u64);

impl Fingerprint {
	/// The fingerprint of a skeleton: 64-bit FNV-1a over its bytes. The standard library's
	/// hashers are free to change between releases, which a stored value must not.
	pub(super) fn of(skeleton: &str) -> Self {
		const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
		const PRIME: u64 = 0x0000_0100_0000_01b3;
		let hash = skeleton.bytes().fold(OFFSET, |hash, byte| {
			(hash ^ u64::from(byte)).wrapping_mul(PRIME)
		});
		Self(hash)
	}

	/// The fingerprint as a number.
	#[must_use]
	pub const fn as_u64(self) -> u64 {
		self.0
	}
}

impl fmt::Display for Fingerprint {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "{:016x}", self.0)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_skeleton_keeps_the_words_of_the_apps_and_slots_the_rest() {
		let cases = [
			("", ""),
			(" \t ", ""),
			(
				"Unexpected error processing file",
				"unexpected error processing file",
			),
			(
				"Example Show matches an alias for series with TVDB ID: 123456",
				"{} matches an alias for series with tvdb id {}",
			),
			(
				"Example.Show.S01E01.1080p.WEB.h264-GROUP.mkv is still being unpacked",
				"{} is still being unpacked",
			),
			(
				"/srv/finished/Example Show (2024)/file.mkv is still being unpacked",
				"{} is still being unpacked",
			),
			(
				"1.4 GB is too big, maximum size is 900.5 MB",
				"{} is too big maximum size is {}",
			),
			(
				"Has same torrent hash as 0123456789ABCDEF0123456789abcdef01234567",
				"has same torrent hash as {}",
			),
			// A lone title is one slot.
			("Example Show", "{}"),
			// The words of the apps inside a title do not split it.
			(
				"The Example of the Show is still being unpacked",
				"{} is still being unpacked",
			),
			// A capital inside a sentence marks a title, even on a word the apps use.
			(
				"Unexpected error processing file The Example of the Show",
				"unexpected error processing file {}",
			),
			// A capital that belongs to the word stays.
			(
				"Example Show has a TBA title and no TVDB ID yet",
				"{} has a tba title and no tvdb id yet",
			),
			// A new sentence may open with a capital.
			(
				"Unexpected error processing file. Download is still being unpacked",
				"unexpected error processing file download is still being unpacked",
			),
			// A word in a spelling the apps do not use is not one of theirs.
			("RELEASE IS BLOCKLISTED", "{}"),
			// Fewer than three fixed words with no slot beside them stay.
			("Wrong series", "wrong series"),
			// Whatever is quoted is a slot, even words of the apps.
			(
				"Unexpected error processing file '/release'",
				"unexpected error processing file {}",
			),
			(
				"Unexpected error processing file \"Not Found Release\"",
				"unexpected error processing file {}",
			),
			(
				"Unexpected error processing file \u{ab}Пример\u{bb} is still being unpacked",
				"unexpected error processing file {} is still being unpacked",
			),
			// An apostrophe inside a quoted title does not close it.
			(
				"Unexpected error processing file 'Example's Show' is still being unpacked",
				"unexpected error processing file {} is still being unpacked",
			),
			// Brackets nest.
			(
				"Unexpected error processing file (Example (2024)) is still being unpacked",
				"unexpected error processing file {} is still being unpacked",
			),
			// A quote that never closes takes the rest.
			(
				"Unexpected error processing file 'Example Show is still being unpacked",
				"unexpected error processing file {}",
			),
			// A path is a slot even when its words are words of the apps.
			(
				"Unexpected error processing file /release/file",
				"unexpected error processing file {}",
			),
			(
				r"Unexpected error processing file C:\Release\File is still being unpacked",
				"unexpected error processing file {} is still being unpacked",
			),
		];
		for (text, expected) in cases {
			assert_eq!(skeleton(text), expected, "{text}");
		}
	}

	#[test]
	fn a_skeleton_reads_a_bounded_number_of_pieces() {
		let words = "is ".repeat(10_000);
		let quotes = "'a' ".repeat(10_000);

		assert_eq!(skeleton(&words).split(' ').count(), LONGEST_SKELETON);
		assert_eq!(skeleton(&quotes), SLOT);
	}

	#[test]
	fn a_fingerprint_depends_on_the_text_alone_and_prints_as_sixteen_digits() {
		// The published test vectors of 64-bit FNV-1a.
		let cases = [
			("", "cbf29ce484222325"),
			("a", "af63dc4c8601ec8c"),
			("foobar", "85944171f73967e8"),
		];
		for (text, expected) in cases {
			let fingerprint = Fingerprint::of(text);

			assert_eq!(fingerprint.to_string(), expected, "{text}");
			assert_eq!(format!("{:016x}", fingerprint.as_u64()), expected);
		}
	}
}
