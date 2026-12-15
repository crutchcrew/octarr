//! Evidence: the fields a diagnosis rests on, kept verbatim and free of secrets.
//!
//! Evidence is made only inside this crate, from fields named here and values that are either
//! typed (a state, a count, a time) or passed through [`redact`]. A free text that is meant to
//! be an identifier, such as a download id or the name of a variable, is kept only when it
//! looks like one: anything else is masked whole.

use std::fmt;

use crate::state::Timestamp;

/// One field a diagnosis rests on, as it was read.
#[derive(
	Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct Evidence {
	#[serde(deserialize_with = "super::interned::name")]
	field: super::interned::Name,
	value: String,
}

impl Evidence {
	/// A field and its value. The value is passed through [`redact`] whatever it is, so a
	/// credential that slipped into a free text never reaches the evidence.
	#[must_use]
	pub(crate) fn new(field: &'static str, value: impl fmt::Display) -> Self {
		Self {
			field,
			value: redact(&value.to_string()),
		}
	}

	/// A field whose value is an identifier: kept when it is one, masked whole otherwise.
	#[must_use]
	pub(crate) fn token(field: &'static str, value: &str) -> Self {
		let is_token = !value.is_empty()
			&& value.len() <= TOKEN_BYTES
			&& value
				.bytes()
				.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'));
		Self {
			field,
			value: if is_token {
				value.to_owned()
			} else {
				REDACTED.to_owned()
			},
		}
	}

	/// Where the value was read, such as `transfer.state`.
	#[must_use]
	pub const fn field(&self) -> &'static str {
		self.field
	}

	/// The value as it was read, with any credential in it masked.
	#[must_use]
	pub fn value(&self) -> &str {
		&self.value
	}
}

/// The longest identifier kept as it is.
const TOKEN_BYTES: usize = 128;

impl fmt::Display for Evidence {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "{} = {}", self.field, self.value)
	}
}

/// What stands in for a masked value.
pub const REDACTED: &str = "[redacted]";

/// Names whose value is a credential, in lower case.
const SECRET_NAMES: [&str; 12] = [
	"proxy-authorization",
	"authorization",
	"x-api-key",
	"apikey",
	"api_key",
	"api-key",
	"access_token",
	"token",
	"password",
	"passwd",
	"secret",
	"cookie",
];

/// The text with every credential masked whole.
///
/// - The value after a credential name and `=` or `:`, such as `apikey=…`, `token: …` or
///   `"password": "…"`. A quoted value is masked to its closing quote, spaces and all; an
///   unquoted one to the next space, `&`, `,` or `;`.
/// - After `authorization`, the scheme is kept and everything after it masked:
///   `Authorization: Basic …`, `Authorization: Bearer …`.
/// - The token after a bare `bearer` or `basic` scheme.
///
/// Names are matched without regard to case.
#[must_use]
pub fn redact(text: &str) -> String {
	let lower = text.to_ascii_lowercase();
	let bytes = lower.as_bytes();
	let mut out = String::with_capacity(text.len());
	let mut copied = 0;
	let mut at = 0;
	while at < bytes.len() {
		let Some((start, end)) = secret_value(bytes, at) else {
			at += 1;
			continue;
		};
		if end > start && start >= copied {
			out.push_str(text.get(copied..start).unwrap_or_default());
			out.push_str(REDACTED);
			copied = end;
		}
		at = end.max(at + 1);
	}
	out.push_str(text.get(copied..).unwrap_or_default());
	out
}

/// Where the credential that follows a name starting at `at` lies, if one does.
fn secret_value(bytes: &[u8], at: usize) -> Option<(usize, usize)> {
	let rest = bytes.get(at..)?;
	// A name is a whole word: the byte before it is not part of one.
	if at > 0 && bytes.get(at - 1).is_some_and(|byte| is_word(*byte)) {
		return None;
	}
	if let Some(scheme) = scheme(rest) {
		let start = skip(bytes, at + scheme, is_blank);
		return Some((start, line_end(bytes, start)));
	}
	let name = SECRET_NAMES
		.iter()
		.find(|name| rest.starts_with(name.as_bytes()))?;
	let after = at + name.len();
	if bytes.get(after).is_some_and(|byte| is_word(*byte)) {
		return None;
	}
	let mut cursor = skip(bytes, after, |byte| byte == b'"' || byte == b'\'');
	cursor = skip(bytes, cursor, is_blank);
	if !matches!(bytes.get(cursor), Some(b'=' | b':')) {
		return None;
	}
	cursor = skip(bytes, cursor + 1, is_blank);
	if name.ends_with("authorization") {
		// Read before quoting: a header value ends with its line, not its first quote, since
		// schemes such as Digest quote parts of the credential. Only a scheme the HTTP
		// registry names, unquoted, stays readable; any other value, and any quoted one, is
		// masked from its first byte to the end of the line.
		if !matches!(bytes.get(cursor), Some(b'"' | b'\'')) {
			let scheme_end = skip(bytes, cursor, |byte| byte.is_ascii_alphabetic());
			let known = bytes
				.get(cursor..scheme_end)
				.is_some_and(|word| AUTH_SCHEMES.iter().any(|scheme| scheme.as_bytes() == word));
			if known && bytes.get(scheme_end).is_some_and(|byte| is_blank(*byte)) {
				let start = skip(bytes, scheme_end, is_blank);
				return Some((start, header_end(bytes, start)));
			}
			return Some((cursor, header_end(bytes, cursor)));
		}
		// The opening quote goes too: an empty quoted value is masked like any other.
		return Some((cursor, header_end(bytes, cursor)));
	}
	if let Some(&quote @ (b'"' | b'\'')) = bytes.get(cursor) {
		let start = cursor + 1;
		return Some((start, quoted_end(bytes, start, quote)));
	}
	Some((cursor, value_end(bytes, cursor)))
}

/// The HTTP authentication schemes whose name stays readable before a masked credential, in
/// lower case.
const AUTH_SCHEMES: [&str; 8] = [
	"basic",
	"bearer",
	"digest",
	"negotiate",
	"oauth",
	"hoba",
	"mutual",
	"vapid",
];

/// The length of an authentication scheme followed by a space or a tab at the start of
/// `rest`.
fn scheme(rest: &[u8]) -> Option<usize> {
	["bearer", "basic"]
		.into_iter()
		.find(|scheme| {
			rest.starts_with(scheme.as_bytes())
				&& rest.get(scheme.len()).is_some_and(|byte| is_blank(*byte))
		})
		.map(|scheme| scheme.len() + 1)
}

/// Horizontal whitespace, which separates a scheme from its credential.
const fn is_blank(byte: u8) -> bool {
	byte == b' ' || byte == b'\t'
}

const fn is_word(byte: u8) -> bool {
	byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

fn skip(bytes: &[u8], mut at: usize, skipped: impl Fn(u8) -> bool) -> usize {
	while bytes.get(at).is_some_and(|byte| skipped(*byte)) {
		at += 1;
	}
	at
}

fn value_end(bytes: &[u8], start: usize) -> usize {
	skip(bytes, start, |byte| {
		!matches!(
			byte,
			b' ' | b'"' | b'\'' | b'&' | b',' | b';' | b'\n' | b'\r' | b'\t'
		)
	})
}

/// The end of a header's value: its line. Schemes such as Digest carry quotes and commas inside
/// the credential, so nothing short of the line ends it.
fn header_end(bytes: &[u8], start: usize) -> usize {
	skip(bytes, start, |byte| !matches!(byte, b'\n' | b'\r'))
}

fn line_end(bytes: &[u8], start: usize) -> usize {
	skip(bytes, start, |byte| {
		!matches!(byte, b'"' | b'\'' | b',' | b';' | b'\n' | b'\r')
	})
}

/// The position of the quote that closes a value opened by `quote`, skipping escaped quotes.
/// With no closing quote, the end of the text: a value cut short is masked whole.
fn quoted_end(bytes: &[u8], start: usize, quote: u8) -> usize {
	let mut at = start;
	while let Some(&byte) = bytes.get(at) {
		if byte == b'\\' {
			at += 2;
			continue;
		}
		if byte == quote {
			return at;
		}
		at += 1;
	}
	bytes.len()
}

/// A timestamp as a date and time in UTC, to the minute: `2026-03-01 18:30 UTC`.
#[must_use]
pub fn format_time(at: Timestamp) -> String {
	let seconds = at.as_unix_seconds();
	let days = seconds.div_euclid(86_400);
	let of_day = seconds.rem_euclid(86_400);
	let (year, month, day) = civil(days);
	format!(
		"{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
		of_day / 3600,
		of_day % 3600 / 60
	)
}

/// The proleptic Gregorian date of a day counted from the Unix epoch.
fn civil(days: i64) -> (i64, i64, i64) {
	let shifted = days + 719_468;
	let era = shifted.div_euclid(146_097);
	let of_era = shifted.rem_euclid(146_097);
	let year_of_era = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
	let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
	let shifted_month = (5 * of_year + 2) / 153;
	let day = of_year - (153 * shifted_month + 2) / 5 + 1;
	let month = if shifted_month < 10 {
		shifted_month + 3
	} else {
		shifted_month - 9
	};
	let year = year_of_era + era * 400 + i64::from(month <= 2);
	(year, month, day)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn credentials_are_masked_whole_and_the_rest_is_kept() {
		let cases = [
			("plain text", "plain text"),
			(
				"GET /api/v3/queue?apikey=0123abcd&page=2",
				"GET /api/v3/queue?apikey=[redacted]&page=2",
			),
			("X-Api-Key: 0123abcd", "X-Api-Key: [redacted]"),
			(
				r#"{"password": "hunter2", "user": "owner"}"#,
				r#"{"password": "[redacted]", "user": "owner"}"#,
			),
			(
				r#"{"password": "correct horse battery", "user": "owner"}"#,
				r#"{"password": "[redacted]", "user": "owner"}"#,
			),
			(r"password='two words' next", r"password='[redacted]' next"),
			(r#"token="cut short"#, r#"token="[redacted]"#),
			(
				r#"secret="with \"escaped\" quote" tail"#,
				r#"secret="[redacted]" tail"#,
			),
			(
				"Authorization: Bearer abc.def",
				"Authorization: Bearer [redacted]",
			),
			(
				"Authorization: Basic dXNlcjpwYXNz",
				"Authorization: Basic [redacted]",
			),
			(
				"Authorization: Digest username=owner, realm=x",
				"Authorization: Digest [redacted]",
			),
			("authorization=opaquevalue", "authorization=[redacted]"),
			("sent basic dXNlcjpwYXNz to it", "sent basic [redacted]"),
			("token=; next", "token=; next"),
			("tokens are fine", "tokens are fine"),
			("mytoken=kept", "mytoken=kept"),
			("SECRET=x y", "SECRET=[redacted] y"),
		];
		for (text, expected) in cases {
			assert_eq!(redact(text), expected, "{text}");
		}
	}

	#[test]
	fn evidence_values_are_redacted() {
		let evidence = Evidence::new("service.detail", "api_key=deadbeef");

		assert_eq!(evidence.to_string(), "service.detail = api_key=[redacted]");
	}

	#[test]
	fn an_identifier_is_kept_only_when_it_looks_like_one() {
		let cases = [
			("0123456789ABCDEF", "0123456789ABCDEF"),
			("EXAMPLE_VARIABLE", "EXAMPLE_VARIABLE"),
			("pass word", REDACTED),
			("key=value", REDACTED),
			("", REDACTED),
		];
		for (value, expected) in cases {
			assert_eq!(Evidence::token("download.id", value).value(), expected);
		}
	}

	#[test]
	fn times_print_as_utc_dates() {
		let cases = [
			(0, "1970-01-01 00:00 UTC"),
			(951_782_400, "2000-02-29 00:00 UTC"),
			(1_750_000_000, "2025-06-15 15:06 UTC"),
			(-86_400, "1969-12-31 00:00 UTC"),
		];
		for (seconds, expected) in cases {
			assert_eq!(format_time(Timestamp::from_unix_seconds(seconds)), expected);
		}
	}
}
