//! A credential that cannot be printed by accident.

use std::fmt;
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

	/// `text` with every occurrence of the secret replaced. An app can echo a credential back in an
	/// error body, so the HTTP layer passes every message it keeps through this.
	///
	/// The app that repeats a URL, a form or a JSON body repeats the secret as that one spells
	/// it, so each character is found in each of its spellings, in any mix of them: as it is,
	/// percent-encoded, a space as a plus, and escaped as a JSON string holds it. A list of
	/// whole spellings could not hold them all: a JSON writer may escape any character or
	/// leave it.
	#[must_use]
	pub fn scrub(&self, text: &str) -> String {
		let secret: Vec<Vec<String>> = self.0.chars().map(spellings).collect();
		let mut clean = String::with_capacity(text.len());
		let mut rest = text;

		while let Some(first) = rest.chars().next() {
			let taken = if let Some(length) = spelled(rest.as_bytes(), &secret) {
				clean.push_str(REDACTED);
				length
			} else {
				clean.push(first);
				first.len_utf8()
			};

			rest = rest.get(taken..).unwrap_or_default();
		}

		clean
	}
}

/// Every way an app writes `character` when it repeats a text: as it is, percent-encoded as a
/// URL or a form holds it, and escaped as a JSON string holds it, with the hex digits in either
/// case.
fn spellings(character: char) -> Vec<String> {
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
		_ => None,
	};

	let escaped = [
		bytes.iter().map(|byte| format!("%{byte:02X}")).collect(),
		bytes.iter().map(|byte| format!("%{byte:02x}")).collect(),
		units.iter().map(|unit| format!("\\u{unit:04X}")).collect(),
		units.iter().map(|unit| format!("\\u{unit:04x}")).collect(),
	]
	.map(|parts: Vec<String>| parts.concat());

	[character.to_string()]
		.into_iter()
		.chain(escaped)
		.chain(short.map(str::to_owned))
		.collect()
}

/// How many bytes at the start of `text` spell the whole `secret`, a character of it after the
/// other, each in any of its spellings. `None` when they do not, or the secret is empty.
fn spelled(text: &[u8], secret: &[Vec<String>]) -> Option<usize> {
	// Every place the secret can end at so far. More than one where a character as it is starts
	// its own escaped spelling, as `%` starts `%25`
	let ends = secret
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
						.filter(move |spelling| rest.starts_with(spelling.as_bytes()))
						.map(move |spelling| end + spelling.len())
				})
				.collect();

			next.sort_unstable();
			next.dedup();

			(!next.is_empty()).then_some(Some(next))
		})?;

	// The longest, so that nothing of an escaped spelling stays behind
	ends?.into_iter().max()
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
