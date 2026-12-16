//! Reading a message: how much of it is read, and its words.

/// The most of a message that is read, in bytes. The apps' own messages are a few hundred bytes,
/// and a log line that lists every rejection of a release stays under two thousand; the cap
/// bounds the work on anything longer. A longer message is cut on a character boundary, and
/// [`Classification::cut`](super::Classification::cut) names it.
pub const MESSAGE_BYTES: usize = 4096;

/// The part of `text` that is read, and whether anything was left out.
pub(super) fn bounded(text: &str) -> (&str, bool) {
	if text.len() <= MESSAGE_BYTES {
		return (text, false);
	}
	let mut cut = MESSAGE_BYTES;
	while cut > 0 && !text.is_char_boundary(cut) {
		cut -= 1;
	}
	(text.get(..cut).unwrap_or_default(), true)
}

/// What stood between a word and the one before it, as far as the separators of a list go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Gap {
	/// A comma.
	pub comma: bool,
	/// A line break.
	pub line: bool,
}

/// The separator between the parts of a list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Separator {
	Comma,
	Line,
}

impl Gap {
	/// Notes a character that stands in the gap.
	const fn note(&mut self, c: char) {
		match c {
			',' => self.comma = true,
			'\n' | '\r' => self.line = true,
			_ => {}
		}
	}

	/// Whether the gap holds the separator.
	pub(super) const fn holds(self, separator: Separator) -> bool {
		match separator {
			Separator::Comma => self.comma,
			Separator::Line => self.line,
		}
	}
}

/// One word of a message, as templates see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Word {
	/// The word in lower case, without apostrophes.
	pub text: String,
	/// What stood between this word and the one before it.
	pub gap: Gap,
	/// Where the word starts in the text, in bytes.
	pub start: usize,
	/// Where the word ends in the text, in bytes.
	pub end: usize,
}

/// The words of a message: runs of letters and digits in lower case. Everything else only
/// separates them, except an apostrophe inside a word, which is dropped ("wasn't" reads as
/// "wasnt") so that either kind of apostrophe gives the same word. Case and punctuation do not
/// count, apart from the commas and line breaks a list is joined with.
pub(super) fn words(text: &str) -> Vec<Word> {
	let mut words: Vec<Word> = Vec::new();
	let mut current = String::new();
	let mut start = 0;
	let mut gap = Gap::default();
	let mut chars = text.char_indices().peekable();
	while let Some((at, c)) = chars.next() {
		step(1);
		if c.is_alphanumeric() {
			if current.is_empty() {
				start = at;
			}
			current.extend(c.to_lowercase());
			continue;
		}
		let joins = matches!(c, '\'' | '\u{2019}')
			&& !current.is_empty()
			&& chars.peek().is_some_and(|(_, next)| next.is_alphanumeric());
		if joins {
			continue;
		}
		if !current.is_empty() {
			words.push(Word {
				text: std::mem::take(&mut current),
				gap,
				start,
				end: at,
			});
			gap = Gap::default();
		}
		gap.note(c);
	}
	if !current.is_empty() {
		words.push(Word {
			text: current,
			gap,
			start,
			end: text.len(),
		});
	}
	words
}

/// The separators in the punctuation that ends `text`, after its last letter or digit: what a
/// template puts between its fixed text and the slot after it.
pub(super) fn trailing_gap(text: &str) -> Gap {
	let mut gap = Gap::default();
	for c in text.chars().rev().take_while(|c| !c.is_alphanumeric()) {
		gap.note(c);
	}
	gap
}

/// Counts `n` steps of work, so that a test can tell work that grows with the length of a
/// message from work that grows with its square. Outside tests it does nothing.
#[inline]
pub(super) fn step(n: usize) {
	#[cfg(test)]
	steps::add(n);
	#[cfg(not(test))]
	let _ = n;
}

#[cfg(test)]
pub(super) mod steps {
	use std::cell::Cell;

	thread_local! {
		static STEPS: Cell<usize> = const { Cell::new(0) };
	}

	pub(super) fn add(n: usize) {
		STEPS.with(|steps| steps.set(steps.get().saturating_add(n)));
	}

	/// The steps counted on this thread since the last call.
	pub(in crate::classify) fn take() -> usize {
		STEPS.with(|steps| steps.replace(0))
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn texts(text: &str) -> Vec<String> {
		words(text).into_iter().map(|word| word.text).collect()
	}

	#[test]
	fn words_are_lower_case_runs_of_letters_and_digits() {
		let cases = [
			("", vec![]),
			("  ...  ", vec![]),
			("Sample", vec!["sample"]),
			(
				"WEBDL-1080p is NOT wanted in profile.",
				vec!["webdl", "1080p", "is", "not", "wanted", "in", "profile"],
			),
			(
				"Episode wasn't requested: 1x04",
				vec!["episode", "wasnt", "requested", "1x04"],
			),
			(
				"below Movie\u{2019}s profile minimum",
				vec!["below", "movies", "profile", "minimum"],
			),
			("'.exe'", vec!["exe"]),
			(
				"episode file(s). Existing",
				vec!["episode", "file", "s", "existing"],
			),
			("Пример Шоу", vec!["пример", "шоу"]),
		];
		for (text, expected) in cases {
			assert_eq!(texts(text), expected, "{text}");
		}
	}

	#[test]
	fn a_word_remembers_a_comma_or_a_line_break_before_it() {
		let gaps: Vec<(bool, bool)> = words("one two, three\nfour,\nfive. six")
			.into_iter()
			.map(|word| (word.gap.comma, word.gap.line))
			.collect();

		assert_eq!(
			gaps,
			[
				(false, false),
				(false, false),
				(true, false),
				(false, true),
				(true, true),
				(false, false),
			]
		);
	}

	#[test]
	fn a_long_message_is_cut_on_a_character_boundary() {
		let short = "Sample";
		let long = "ж".repeat(MESSAGE_BYTES);
		let ascii = "a".repeat(MESSAGE_BYTES + 1);

		assert_eq!(bounded(short), (short, false));
		let (read, cut) = bounded(&long);
		assert!(cut);
		assert_eq!(read.len(), MESSAGE_BYTES);
		let (read, cut) = bounded(&ascii);
		assert!(cut);
		assert_eq!(read.len(), MESSAGE_BYTES);
		let odd = format!("a{long}");
		let (read, cut) = bounded(&odd);
		assert!(cut);
		assert_eq!(read.len(), MESSAGE_BYTES - 1);
	}
}
