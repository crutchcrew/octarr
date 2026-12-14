//! A credential that cannot be printed by accident.

use std::fmt;
use std::ops::Range;
use std::sync::Arc;

/// What a redacted value prints as.
const REDACTED: &str = "[redacted]";

/// An API key, token or password. `Debug` and `Display` print `[redacted]`, so a secret inside a
/// config struct, an error or a log line never shows its value. [`Secret::expose`] is the only way
/// to the text, and only the HTTP layer calls it.
#[derive(Clone)]
pub struct Secret(Arc<str>);

impl Secret {
	/// Wraps `value`.
	#[must_use]
	pub fn new(value: impl Into<String>) -> Self {
		Self(Arc::from(value.into()))
	}

	/// The secret itself. Never format or log what this returns.
	#[must_use]
	pub fn expose(&self) -> &str {
		&self.0
	}

	/// `text` with every occurrence of the secret replaced. It reads the whole text: for a text
	/// of the caller's own. What an app sent goes through the HTTP layer's errors, which read no
	/// further than they keep.
	///
	/// The app that repeats a URL, a form or a JSON body repeats the secret as that one spells
	/// it, so each character is found in each of its spellings, in any mix of them: as it is,
	/// percent-encoded, a space as a plus, escaped as a JSON string holds it, and escaped as a
	/// decoder that quotes a value prints it. A list of whole spellings could not hold them
	/// all: a JSON writer may escape any character or leave it.
	#[must_use]
	pub fn scrub(&self, text: &str) -> String {
		without(text, &[Pattern::of(self)], text.len())
	}
}

/// The first `kept` characters of `body` as text, with every one of `secrets` replaced as
/// [`Secret::scrub`] replaces one. Bytes that are not UTF-8 are replaced too.
///
/// Only the start of the body is read, so the work is bounded by `kept` and by the secrets,
/// whatever the size of the body.
pub(super) fn scrub_start(body: &[u8], secrets: &[Secret], kept: usize) -> String {
	let secrets: Vec<Pattern> = secrets.iter().map(Pattern::of).collect();
	// A secret that begins in the kept text can end after it. It begins at the last kept
	// character at the latest, and is no longer than its longest spelling, so this many
	// characters hold every one that has to come out whole
	let longest = secrets.iter().map(Pattern::longest).max().unwrap_or(0);
	let window = window(body, kept.saturating_add(longest.saturating_sub(1)));
	let end = window
		.char_indices()
		.nth(kept)
		.map_or(window.len(), |(offset, _)| offset);

	without(&window, &secrets, end)
}

/// The first `chars` characters of `body` as text.
fn window(body: &[u8], chars: usize) -> String {
	// A character is at most four bytes, so these hold that many characters or the whole body.
	// One that the cut went through comes after them
	let bytes = body.get(..chars.saturating_mul(4)).unwrap_or(body);

	String::from_utf8_lossy(bytes).chars().take(chars).collect()
}

/// `text` up to the byte `end`, with every span that spells one of `secrets` replaced. A span
/// that begins before `end` is replaced whole, wherever it ends.
fn without(text: &str, secrets: &[Pattern], end: usize) -> String {
	let mut clean = String::new();
	let mut at = 0;

	for span in spans(text, secrets) {
		if span.start >= end {
			break;
		}

		clean.push_str(text.get(at..span.start).unwrap_or_default());
		clean.push_str(REDACTED);
		at = span.end;
	}

	// Nothing when the last span ended after `end`
	clean.push_str(text.get(at..end).unwrap_or_default());

	clean
}

/// Every span of `text` that spells one of `secrets`, in order, with those that overlap or touch
/// made one.
///
/// A secret is looked for at every character, inside another occurrence too: the end of one can
/// be the start of the next, and what is left of that one would otherwise stay.
fn spans(text: &str, secrets: &[Pattern]) -> Vec<Range<usize>> {
	let mut spans: Vec<Range<usize>> = Vec::new();

	for (start, _) in text.char_indices() {
		let rest = text.as_bytes().get(start..).unwrap_or_default();
		let Some(length) = secrets.iter().filter_map(|secret| secret.at(rest)).max() else {
			continue;
		};
		let end = start + length;

		match spans.last_mut() {
			Some(last) if start <= last.end => last.end = last.end.max(end),
			_ => spans.push(start..end),
		}
	}

	spans
}

/// One way an app writes one character of a secret.
struct Spelling {
	text: String,
	/// Whether it is an escape with hex digits, which an app writes in either case.
	hex: bool,
}

impl Spelling {
	/// Whether `text` starts with this spelling. Each hex digit of an escape is taken in either
	/// case on its own: `%C3%a9` is as good as `%c3%a9`.
	fn starts(&self, text: &[u8]) -> bool {
		text.get(..self.text.len()).is_some_and(|start| {
			start.iter().zip(self.text.bytes()).all(|(found, wanted)| {
				*found == wanted
					|| (self.hex
						&& wanted.is_ascii_hexdigit()
						&& found.eq_ignore_ascii_case(&wanted))
			})
		})
	}
}

/// A secret as the spellings of each of its characters.
struct Pattern(Vec<Vec<Spelling>>);

impl Pattern {
	fn of(secret: &Secret) -> Self {
		Self(secret.0.chars().map(spellings).collect())
	}

	/// How many characters the longest spelling of the whole secret has.
	///
	/// That is the longest spelling of each character, added up. The escapes are the long ones:
	/// three characters for each UTF-8 byte when percent-encoded and six for each UTF-16 unit in
	/// a JSON string, so six for most characters and twelve at most. The escape of a decoder is
	/// never longer than those. The escapes are ASCII, so their bytes are their characters.
	fn longest(&self) -> usize {
		self.0
			.iter()
			.filter_map(|spellings| spellings.iter().map(|spelling| spelling.text.len()).max())
			.sum()
	}

	/// How many bytes at the start of `text` spell the whole secret, a character of it after the
	/// other, each in any of its spellings. `None` when they do not, or the secret is empty.
	fn at(&self, text: &[u8]) -> Option<usize> {
		// Every place the secret can end at so far. More than one where a character as it is
		// starts its own escaped spelling, as `%` starts `%25`
		let ends = self
			.0
			.iter()
			.try_fold(None::<Vec<usize>>, |ends, spellings| {
				let mut next: Vec<usize> = ends
					.as_deref()
					.unwrap_or(&[0])
					.iter()
					.flat_map(|end| {
						let rest = text.get(*end..).unwrap_or_default();

						spellings
							.iter()
							.filter(move |spelling| spelling.starts(rest))
							.map(move |spelling| end + spelling.text.len())
					})
					.collect();

				next.sort_unstable();
				next.dedup();

				(!next.is_empty()).then_some(Some(next))
			})?;

		// The longest, so that nothing of an escaped spelling stays behind
		ends?.into_iter().max()
	}
}

/// Every way an app writes `character` when it repeats a text: as it is, percent-encoded as a
/// URL or a form holds it, and escaped as a JSON string holds it. And the way a decoder writes
/// it in an error that quotes a value: serde prints a string as Rust's `Debug` does, with
/// `\u{1f}` for a character that does not print.
fn spellings(character: char) -> Vec<Spelling> {
	let (mut bytes, mut units) = ([0; 4], [0; 2]);
	let bytes = character.encode_utf8(&mut bytes).as_bytes();
	let units = character.encode_utf16(&mut units);
	// A form writes a space as a plus, and JSON has a short escape for some characters
	let short = match character {
		' ' => Some("+"),
		'"' => Some("\\\""),
		'\\' => Some("\\\\"),
		'/' => Some("\\/"),
		'\u{8}' => Some("\\b"),
		'\u{c}' => Some("\\f"),
		'\n' => Some("\\n"),
		'\r' => Some("\\r"),
		'\t' => Some("\\t"),
		'\0' => Some("\\0"),
		_ => None,
	};
	let escapes: [Vec<String>; 3] = [
		bytes.iter().map(|byte| format!("%{byte:02x}")).collect(),
		units.iter().map(|unit| format!("\\u{unit:04x}")).collect(),
		vec![format!("\\u{{{:x}}}", u32::from(character))],
	];
	let hex = escapes.into_iter().map(|parts| Spelling {
		text: parts.concat(),
		hex: true,
	});

	[Some(character.to_string()), short.map(str::to_owned)]
		.into_iter()
		.flatten()
		.map(|text| Spelling { text, hex: false })
		.chain(hex)
		.collect()
}

impl fmt::Debug for Secret {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(REDACTED)
	}
}

impl fmt::Display for Secret {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(REDACTED)
	}
}

impl From<String> for Secret {
	fn from(value: String) -> Self {
		Self::new(value)
	}
}

impl From<&str> for Secret {
	fn from(value: &str) -> Self {
		Self::new(value)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// How much of an error body the HTTP layer keeps, in characters.
	const KEPT: usize = 200;

	/// An app writes the hex digits of an escape as it likes, and not all of one character's in
	/// the same case.
	#[test]
	fn a_hex_digit_of_an_escape_is_read_in_either_case_on_its_own() {
		let secret = Secret::new("zq7é«/");

		let mixed = secret.scrub("a zq7%C3%a9\\u00aB%2f b");
		let other = secret.scrub("a zq7%c3%A9\\u00Ab\\u002F b");
		// The secret's own letters keep their case, and the `u` of an escape is not a digit
		let apart = secret.scrub("a ZQ7é«/ zq7é\\U00AB/ b");
		// As a decoder quotes a value that holds a character that does not print
		let quoted = Secret::new("zq7\u{1f}\"x").scrub(&format!("a {:?} b", "zq7\u{1f}\"x"));

		assert_eq!(mixed, "a [redacted] b");
		assert_eq!(other, "a [redacted] b");
		assert_eq!(quoted, "a \"[redacted]\" b");
		assert_eq!(apart, "a ZQ7é«/ zq7é\\U00AB/ b");
	}

	/// The end of one occurrence can be the start of the next. Taken one after the other, the
	/// rest of the second would stay.
	#[test]
	fn occurrences_that_overlap_or_touch_come_out_as_one() {
		let secret = Secret::new("aba");

		let escaped = secret.scrub("ab%61ba");
		let overlapping = secret.scrub("x ababa y");
		let touching = secret.scrub("abaaba");
		let apart = secret.scrub("aba aba");

		assert_eq!(escaped, "[redacted]");
		assert_eq!(overlapping, "x [redacted] y");
		assert_eq!(touching, "[redacted]");
		assert_eq!(apart, "[redacted] [redacted]");
	}

	/// Only the excerpt is kept, so what is read of a body is its start: the kept characters and
	/// as many more as the longest spelling of the secret can reach. A body of sixteen megabytes
	/// is read no further than one of a few hundred bytes.
	#[test]
	fn the_work_on_a_body_does_not_grow_with_the_body() {
		let secrets = [Secret::new("zq7-s3cret-of-twenty")];
		let start = format!(
			"{} zq7-s3cret-of-twenty {}",
			"a".repeat(50),
			"b".repeat(400)
		);
		let small = start.clone().into_bytes();
		let large = [start.as_bytes(), "c".repeat(16 * 1024 * 1024).as_bytes()].concat();
		let longest = Pattern::of(&secrets[0]).longest();

		let read = [&small, &large].map(|body| window(body, KEPT + longest - 1));
		let kept = [&small, &large].map(|body| scrub_start(body, &secrets, KEPT));

		// Twenty ASCII characters, six each as JSON escapes
		assert_eq!(longest, 120);
		assert_eq!(read[0].len(), KEPT + longest - 1);
		assert_eq!(read[0], read[1]);
		// What the first 200 characters come to, and nothing from after them
		let expected = format!("{} [redacted] {}", "a".repeat(50), "b".repeat(KEPT - 72));
		assert_eq!(kept, [expected.clone(), expected]);
	}

	/// The secret begins at the last kept character, in its longest spelling, after characters
	/// of more than one byte. It comes out whole. One that begins after the kept text is not in
	/// what is kept at all, and neither is the start of one that what is read of the body ends
	/// inside: nothing from after the kept text fills the place a secret left.
	#[test]
	fn a_secret_that_begins_in_the_kept_text_comes_out_whole_however_far_it_runs() {
		let secrets = [Secret::new("zq7é😀")];
		// Every character as JSON escapes, and the last one as two of them
		let escaped = "\\u007a\\u0071\\u0037\\u00e9\\ud83d\\ude00";
		let filler = |length: usize| "é".repeat(length);
		let last = format!("{}{escaped} and more", filler(KEPT - 1));
		let after = format!("{}{escaped} and more", filler(KEPT));
		let repeated = format!("x{}", "zq7é😀".repeat(100));

		let straddling = scrub_start(last.as_bytes(), &secrets, KEPT);
		let outside = scrub_start(after.as_bytes(), &secrets, KEPT);
		let cut_inside = scrub_start(repeated.as_bytes(), &secrets, KEPT);

		assert_eq!(Pattern::of(&secrets[0]).longest(), escaped.len());
		assert_eq!(straddling, format!("{}[redacted]", filler(KEPT - 1)));
		assert_eq!(outside, filler(KEPT));
		assert_eq!(cut_inside, "x[redacted]");
	}
}
