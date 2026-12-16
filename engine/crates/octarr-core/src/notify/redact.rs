//! Keeps credentials out of every text that leaves the engine in a notification.
//!
//! Text in a notification comes from the apps: an error an arr repeats, a tracker's URL in a
//! release's comment, a header in a failed request. Any of those can carry a key. So every text
//! is scrubbed before it is sent or logged, in two ways.
//!
//! The values the configuration holds (app API keys, passwords, tokens) are found however they
//! are written: in any case, and percent-encoded up to three times over, in upper or lower case
//! hex. The text is read through each of those views with a map back to its own bytes, every
//! place any value matches is collected, the places that overlap or touch are joined, and only
//! then is each joined stretch replaced. So a value inside another, or two that overlap, leave no
//! piece behind. A last check reads the result through the same views, with every mask taken
//! out, and withholds the whole text if any value still shows.
//!
//! What looks like a credential is replaced whether it was configured or not:
//!
//! - the value of an `Authorization`, `Cookie` or API-key header, with the folded lines that
//!   continue it, written as a header or as a JSON key;
//! - a bearer or digest credential that does not read as a word, and every basic credential;
//! - the value of a pair whose name, percent-decoded, is a credential's: `passkey=`,
//!   `"api_key":`, `pass%6Bey=`, `sonarr_api_key=`;
//! - the user and password in a URL;
//! - the path and query of a tracker's announce or scrape URL, which is where a passkey lives;
//!   the scheme, host and port stay;
//! - octarr's and ntfy's own tokens, by their prefixes;
//! - any run of 32 or more letters and digits with a digit in it or made of hex digits only,
//!   which is how API keys and passkeys look.
//!
//! The second way will hide some harmless text, such as a long hash. A notification can lose a
//! hash; it cannot lose a key.

use base64::Engine as _;
use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};

/// What a credential is replaced with.
pub const MASK: &str = "[redacted]";

/// The longest text scrubbed, in bytes. Nothing longer is ever sent, and the cap keeps the
/// search bounded.
pub const INPUT_MAX: usize = 64 * 1024;

/// How many times over a value may be percent-encoded and still be found.
const DECODE_ROUNDS: usize = 3;

/// The shortest run of letters and digits taken for a key or a passkey.
const RUN_MIN: usize = 32;

/// Headers whose value is a credential, lowercase.
const HEADERS: &[&str] = &[
	"authorization",
	"proxy-authorization",
	"x-api-key",
	"x-auth-token",
	"cookie",
	"set-cookie",
];

/// Authorization schemes, lowercase, each followed by its credential.
const SCHEMES: &[&str] = &["bearer", "basic", "digest"];

/// Names whose value is a credential, in a query, a JSON object or a `key=value` pair,
/// lowercase and decoded.
const NAMES: &[&str] = &[
	"access_key",
	"access_token",
	"api-key",
	"api_key",
	"apikey",
	"auth",
	"authkey",
	"authorization",
	"client_secret",
	"cookie",
	"id_token",
	"jwt",
	"key",
	"pass",
	"passkey",
	"passwd",
	"password",
	"private_key",
	"privatekey",
	"pwd",
	"refresh_token",
	"secret",
	"session",
	"sessionid",
	"sid",
	"sig",
	"signature",
	"token",
	"torrent_pass",
	"x-api-key",
];

/// Names that are a credential's at the end of a longer one: `sonarr_api_key`, `vpn.password`.
const SUFFIXES: &[&str] = &[
	"api_key", "api-key", "apikey", "passkey", "password", "secret", "token",
];

/// Prefixes of tokens that are credentials however short: octarr's API tokens and ntfy's
/// access tokens.
const PREFIXES: &[&str] = &["oct_", "tk_"];

/// Words in the path of a tracker's URL.
const TRACKER_WORDS: &[&str] = &["announce", "scrape"];

/// Scrubs credentials out of text. Built once from the configured secrets.
#[derive(Clone, Default)]
pub struct Redactor {
	/// Every configured value, case-folded, as written and decoded, longest first.
	secrets: Vec<Vec<u8>>,
}

impl std::fmt::Debug for Redactor {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Redactor")
			.field("secrets", &self.secrets.len())
			.finish()
	}
}

/// Text read one way, with where each of its bytes came from in the original.
struct View {
	bytes: Vec<u8>,
	from: Vec<(usize, usize)>,
}

impl Redactor {
	/// A redactor for `secrets`. Every value that is not empty once trimmed is kept, however
	/// short: hiding too much is the safe way to be wrong.
	pub fn new<'a>(secrets: impl IntoIterator<Item = &'a str>) -> Self {
		let mut forms: Vec<Vec<u8>> = Vec::new();

		for secret in secrets {
			let secret = secret.trim();

			if secret.is_empty() || secret.contains('\0') {
				continue;
			}

			let mut form = fold_bytes(secret.as_bytes());
			forms.push(form.clone());

			for _ in 0..DECODE_ROUNDS {
				match percent_decode(&form) {
					Some(decoded) if !decoded.is_empty() => {
						form = fold_bytes(&decoded);
						forms.push(form.clone());
					}
					_ => break,
				}
			}
		}

		forms.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
		forms.dedup();

		Self { secrets: forms }
	}

	/// How many forms of configured values it looks for.
	#[must_use]
	pub fn len(&self) -> usize {
		self.secrets.len()
	}

	/// Whether it knows no configured value.
	#[must_use]
	pub fn is_empty(&self) -> bool {
		self.secrets.is_empty()
	}

	/// `text` with every credential replaced by [`MASK`]. Text past [`INPUT_MAX`] bytes is cut
	/// first. Scrubbing what it gave back changes nothing.
	#[must_use]
	pub fn scrub(&self, text: &str) -> String {
		let text = truncate(text, INPUT_MAX);
		// Every span is found on the text as it came, then all are replaced at once: a
		// configured value at the start of a header, a query value or a tracker's path cannot
		// hide the rest of it from the passes that look for those
		let mut spans = self.secret_spans(text);

		for pass in [
			spans_headers as fn(&str) -> Vec<(usize, usize)>,
			spans_schemes,
			spans_pairs,
			spans_userinfo,
			spans_trackers,
			spans_prefixed,
			spans_runs,
		] {
			spans.extend(pass(text));
		}

		let text = apply(text, &merge(spans));

		if self.leaks(&text) {
			return MASK.to_owned();
		}

		text
	}

	/// Whether `text` shows any configured value, in any case or encoding, outside the masks.
	#[must_use]
	pub fn leaks(&self, text: &str) -> bool {
		!self.secret_spans(text).is_empty()
	}

	/// Whether scrubbing `text` would change nothing.
	#[must_use]
	pub fn is_clean(&self, text: &str) -> bool {
		self.scrub(text) == text
	}

	/// Where configured values show in `text`, as byte ranges of it.
	fn secret_spans(&self, text: &str) -> Vec<(usize, usize)> {
		if self.secrets.is_empty() {
			return Vec::new();
		}

		let mut spans = Vec::new();

		for view in views(text) {
			for secret in &self.secrets {
				for start in find_all_bytes(&view.bytes, secret) {
					let end = start + secret.len() - 1;
					spans.push((view.from[start].0, view.from[end].1));
				}
			}
		}

		spans
	}
}

/// `text` cut to at most `max` bytes on a character boundary.
fn truncate(text: &str, max: usize) -> &str {
	if text.len() <= max {
		return text;
	}

	let mut end = max;

	while !text.is_char_boundary(end) {
		end -= 1;
	}

	&text[..end]
}

/// Every place `needle` starts in `haystack`, overlaps included.
fn find_all_bytes(haystack: &[u8], needle: &[u8]) -> Vec<usize> {
	if needle.is_empty() || needle.len() > haystack.len() {
		return Vec::new();
	}

	(0..=haystack.len() - needle.len())
		.filter(|&at| haystack[at..at + needle.len()] == *needle)
		.collect()
}

fn hex_value(byte: u8) -> Option<u8> {
	match byte {
		b'0'..=b'9' => Some(byte - b'0'),
		b'a'..=b'f' => Some(byte - b'a' + 10),
		b'A'..=b'F' => Some(byte - b'A' + 10),
		_ => None,
	}
}

/// `bytes` with each valid `%XX` decoded, or `None` when there is none.
fn percent_decode(bytes: &[u8]) -> Option<Vec<u8>> {
	let mut decoded = Vec::with_capacity(bytes.len());
	let mut changed = false;
	let mut at = 0;

	while at < bytes.len() {
		if bytes[at] == b'%'
			&& let (Some(high), Some(low)) = (
				bytes.get(at + 1).copied().and_then(hex_value),
				bytes.get(at + 2).copied().and_then(hex_value),
			) {
			decoded.push(high << 4 | low);
			changed = true;
			at += 3;
		} else {
			decoded.push(bytes[at]);
			at += 1;
		}
	}

	changed.then_some(decoded)
}

/// The length of the UTF-8 character `lead` starts, or `None` for a byte that starts none.
const fn char_len(lead: u8) -> Option<usize> {
	match lead {
		0x00..=0x7f => Some(1),
		0xc2..=0xdf => Some(2),
		0xe0..=0xef => Some(3),
		0xf0..=0xf4 => Some(4),
		_ => None,
	}
}

/// Writes `character` case-folded, as one or more characters, through `push`.
///
/// Lowering, raising and lowering again joins every pair Unicode's full case folding joins:
/// `ß`, `ẞ` and `SS` all become `ss`, `ς` and `Σ` become `σ`, `İ` becomes `i` and a combining
/// dot, and a ligature becomes its letters. It joins a few pairs folding keeps apart, such as
/// `ı` and `i`, which only hides more. The standard library holds every table this needs.
fn fold_char(character: char, mut push: impl FnMut(char)) {
	for lower in character.to_lowercase() {
		for upper in lower.to_uppercase() {
			upper.to_lowercase().for_each(&mut push);
		}
	}
}

/// `view` with every character that is whole UTF-8 in it case-folded ([`fold_char`]), each
/// byte of a folded character mapped to where the whole character came from. A byte that is no
/// character's is kept as it is.
fn fold(view: &View) -> View {
	let source = &view.bytes;
	let mut bytes = Vec::with_capacity(source.len());
	let mut from = Vec::with_capacity(source.len());
	let mut at = 0;

	while at < source.len() {
		let character = char_len(source[at])
			.and_then(|len| source.get(at..at + len))
			.and_then(|slice| std::str::from_utf8(slice).ok())
			.and_then(|text| text.chars().next());

		match character {
			Some(character) if !character.is_ascii() => {
				let len = character.len_utf8();
				let span = (view.from[at].0, view.from[at + len - 1].1);
				let mut buffer = [0_u8; 4];

				fold_char(character, |folded| {
					for byte in folded.encode_utf8(&mut buffer).bytes() {
						bytes.push(byte);
						from.push(span);
					}
				});

				at += len;
			}
			_ => {
				bytes.push(source[at].to_ascii_lowercase());
				from.push(view.from[at]);
				at += 1;
			}
		}
	}

	View { bytes, from }
}

/// `bytes` case-folded, as [`fold`] reads them.
pub(super) fn fold_bytes(bytes: &[u8]) -> Vec<u8> {
	fold(&View {
		bytes: bytes.to_vec(),
		from: (0..bytes.len()).map(|at| (at, at + 1)).collect(),
	})
	.bytes
}

/// `text` case-folded with each mask taken out, then each decoding of it, folded again, as long
/// as one changes something.
fn views(text: &str) -> Vec<View> {
	let source = text.as_bytes();
	let mut bytes = Vec::with_capacity(source.len());
	let mut from = Vec::with_capacity(source.len());
	let mut at = 0;

	while at < source.len() {
		if source[at..].starts_with(MASK.as_bytes()) {
			// A mask is a wall no value is read across
			bytes.push(0);
			from.push((at, at + MASK.len()));
			at += MASK.len();
		} else {
			bytes.push(source[at]);
			from.push((at, at + 1));
			at += 1;
		}
	}

	let mut views = vec![fold(&View { bytes, from })];

	for _ in 0..DECODE_ROUNDS {
		match views.last().and_then(decode_view) {
			Some(view) => views.push(view),
			None => break,
		}
	}

	views
}

/// `view` with each valid `%XX` decoded, keeping where each byte came from.
fn decode_view(view: &View) -> Option<View> {
	let source = &view.bytes;
	let mut bytes = Vec::with_capacity(source.len());
	let mut from = Vec::with_capacity(source.len());
	let mut changed = false;
	let mut at = 0;

	while at < source.len() {
		if source[at] == b'%'
			&& let (Some(high), Some(low)) = (
				source.get(at + 1).copied().and_then(hex_value),
				source.get(at + 2).copied().and_then(hex_value),
			) {
			bytes.push(high << 4 | low);
			from.push((view.from[at].0, view.from[at + 2].1));
			changed = true;
			at += 3;
		} else {
			bytes.push(source[at]);
			from.push(view.from[at]);
			at += 1;
		}
	}

	changed.then_some(fold(&View { bytes, from }))
}

/// `text` with the byte ranges in `masked` replaced by [`MASK`], each widened to whole
/// characters. The ranges are sorted and do not overlap.
fn apply(text: &str, masked: &[(usize, usize)]) -> String {
	if masked.is_empty() {
		return text.to_owned();
	}

	let mut out = String::with_capacity(text.len());
	let mut at = 0;

	for &(start, end) in masked {
		let mut start = start.max(at);
		let mut end = end.min(text.len());

		while start > at && !text.is_char_boundary(start) {
			start -= 1;
		}

		while end < text.len() && !text.is_char_boundary(end) {
			end += 1;
		}

		if end <= start {
			continue;
		}

		out.push_str(&text[at..start]);
		out.push_str(MASK);
		at = end;
	}

	out.push_str(&text[at..]);
	out
}

/// `ranges` sorted, with any that overlap or touch joined.
fn merge(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
	ranges.sort_unstable();

	let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());

	for (start, end) in ranges {
		match merged.last_mut() {
			Some(last) if start <= last.1 => last.1 = last.1.max(end),
			_ => merged.push((start, end)),
		}
	}

	merged
}

/// Whether the byte before `at` ends a word, so a name found at `at` is a name of its own.
fn starts_word(bytes: &[u8], at: usize) -> bool {
	at == 0 || !(bytes[at - 1].is_ascii_alphanumeric() || bytes[at - 1] == b'_')
}

/// The first position at or after `at` that is not a space or a tab.
fn skip_blanks(bytes: &[u8], mut at: usize) -> usize {
	while at < bytes.len() && matches!(bytes[at], b' ' | b'\t') {
		at += 1;
	}

	at
}

/// Every place `needle` (lowercase ASCII) starts in `lower`, a lowercase copy of the text.
fn find_all(lower: &str, needle: &str) -> Vec<usize> {
	lower.match_indices(needle).map(|(at, _)| at).collect()
}

/// Whether the value from `start` to `end` is the mask and nothing else, so it is masked
/// already. A mask with anything before or after it in the value hides none of the rest.
fn is_only_mask(bytes: &[u8], start: usize, end: usize) -> bool {
	bytes.get(start..end) == Some(MASK.as_bytes())
}

/// Whether a mask starts at `at`.
fn mask_at(bytes: &[u8], at: usize) -> bool {
	bytes
		.get(at..)
		.is_some_and(|rest| rest.starts_with(MASK.as_bytes()))
}

/// Where the quoted string whose opening quote is at `open` ends: at its closing quote, past
/// any escaped one, or at the end of the text.
fn closing_quote(bytes: &[u8], open: usize) -> usize {
	let quote = bytes[open];
	let mut at = open + 1;

	while at < bytes.len() {
		match bytes[at] {
			b'\\' => at += 2,
			byte if byte == quote => return at,
			_ => at += 1,
		}
	}

	bytes.len()
}

/// Where the line that `at` is on ends, before its line break.
fn line_end(bytes: &[u8], at: usize) -> usize {
	bytes[at..]
		.iter()
		.position(|byte| matches!(byte, b'\r' | b'\n'))
		.map_or(bytes.len(), |offset| at + offset)
}

/// Where a header value that starts at `at` ends: the end of its line, or of the last folded
/// line that continues it with a space or a tab.
fn folded_end(bytes: &[u8], at: usize) -> usize {
	let mut end = line_end(bytes, at);

	loop {
		let mut next = end;

		if bytes.get(next) == Some(&b'\r') {
			next += 1;
		}

		if bytes.get(next) == Some(&b'\n') {
			next += 1;
		}

		if next == end || !matches!(bytes.get(next), Some(b' ' | b'\t')) {
			return end;
		}

		end = line_end(bytes, next);
	}
}

/// Where to mask the value of a credential header, as a header with its folded lines or as a
/// JSON key.
fn spans_headers(text: &str) -> Vec<(usize, usize)> {
	let lower = text.to_ascii_lowercase();
	let bytes = text.as_bytes();
	let mut masked = Vec::new();

	for header in HEADERS {
		for start in find_all(&lower, header) {
			if !starts_word(bytes, start) {
				continue;
			}

			let mut after = start + header.len();

			// `Set-Cookie` is found again as `cookie`, which only `set-` comes before
			if bytes
				.get(after)
				.is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
			{
				continue;
			}

			// A quoted name is a serialized field, such as a JSON key, whose value ends at its
			// own closing quote. A bare name is a header, whose value runs through every folded
			// line, quotes and all
			let serialized = matches!(bytes.get(after), Some(b'"' | b'\''));

			if serialized {
				after += 1;
			}

			let colon = skip_blanks(bytes, after);

			if !matches!(bytes.get(colon), Some(b':' | b'=')) {
				continue;
			}

			let value = skip_blanks(bytes, colon + 1);

			if value >= bytes.len() {
				continue;
			}

			let (value, end) = if serialized && matches!(bytes[value], b'"' | b'\'') {
				(value + 1, closing_quote(bytes, value))
			} else {
				let mut end = folded_end(bytes, value);

				// Blanks that end the line are no part of the value
				while end > value && matches!(bytes[end - 1], b' ' | b'\t') {
					end -= 1;
				}

				(value, end)
			};

			if end > value && !is_only_mask(bytes, value, end) {
				masked.push((value, end));
			}
		}
	}

	masked
}

/// The base64 a basic credential is written in, padded or not.
const BASE64: GeneralPurpose = GeneralPurpose::new(
	&alphabet::STANDARD,
	GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// Whether `value` reads as a credential rather than a word: it has a digit or a symbol in it,
/// or capitals after its first letter.
fn looks_like_credential(value: &[u8]) -> bool {
	value
		.iter()
		.any(|byte| byte.is_ascii_digit() || !byte.is_ascii_alphanumeric())
		|| value.iter().skip(1).any(u8::is_ascii_uppercase)
}

/// Whether `value` is a basic credential: the base64 of a user and a password.
fn is_basic_credential(value: &[u8]) -> bool {
	BASE64
		.decode(value)
		.is_ok_and(|decoded| decoded.contains(&b':'))
}

/// Where to mask the credential after an authorization scheme: `Bearer <token>`,
/// `Basic <user:pass>`.
fn spans_schemes(text: &str) -> Vec<(usize, usize)> {
	let lower = text.to_ascii_lowercase();
	let bytes = text.as_bytes();
	let mut masked = Vec::new();

	for scheme in SCHEMES {
		for start in find_all(&lower, scheme) {
			let after = start + scheme.len();

			if !starts_word(bytes, start) || !matches!(bytes.get(after), Some(b' ' | b'\t')) {
				continue;
			}

			let value = skip_blanks(bytes, after);
			let end = token_end(bytes, value);

			if end <= value || is_only_mask(bytes, value, end) {
				continue;
			}

			let credential = &bytes[value..end];
			// A word is no credential: "basic settings" stays. A basic credential is told by
			// what it decodes to, however it looks
			let is_credential = (credential.len() >= 8 && looks_like_credential(credential))
				|| (*scheme == "basic" && is_basic_credential(credential));

			if is_credential {
				masked.push((value, end));
			}
		}
	}

	masked
}

/// Where a credential that starts at `at` ends: at a space, a quote, a separator of a query or
/// a list, or a closing bracket. A mask inside it is part of it, so what follows a mask is
/// still found.
fn token_end(bytes: &[u8], at: usize) -> usize {
	let mut end = at.min(bytes.len());

	while end < bytes.len() {
		if mask_at(bytes, end) {
			end += MASK.len();
			continue;
		}

		let byte = bytes[end];

		if byte.is_ascii_whitespace()
			|| matches!(
				byte,
				b'&' | b';' | b',' | b'"' | b'\'' | b'<' | b'>' | b')' | b']' | b'}' | b'#'
			) {
			break;
		}

		end += 1;
	}

	end
}

/// Whether `byte` can be part of a name in a pair, encoded or not.
const fn is_name_byte(byte: u8) -> bool {
	byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'%')
}

/// `name` percent-decoded until it stops changing, at most a few times, and lowercase.
fn decode_name(name: &[u8]) -> String {
	let mut name = name.to_vec();

	for _ in 0..DECODE_ROUNDS {
		match percent_decode(&name) {
			Some(decoded) => name = decoded,
			None => break,
		}
	}

	String::from_utf8_lossy(&name).to_ascii_lowercase()
}

/// Whether `name`, decoded, is a credential's.
fn is_credential_name(name: &str) -> bool {
	NAMES.contains(&name)
		|| SUFFIXES.iter().any(|suffix| {
			name.strip_suffix(suffix)
				.is_some_and(|rest| rest.ends_with(['_', '-', '.']))
		})
}

/// Where to mask the value of each pair whose name is a credential's: `apikey=...`,
/// `"password": "..."`, `?pass%6Bey=...`.
fn spans_pairs(text: &str) -> Vec<(usize, usize)> {
	let bytes = text.as_bytes();
	let mut masked = Vec::new();

	for (at, byte) in bytes.iter().enumerate() {
		if !matches!(byte, b'=' | b':') {
			continue;
		}

		// A scheme, as in `https://`, is no name
		if *byte == b':' && bytes.get(at + 1..at + 3) == Some(b"//") {
			continue;
		}

		let mut name_end = at;

		while name_end > 0 && matches!(bytes[name_end - 1], b' ' | b'\t') {
			name_end -= 1;
		}

		if name_end > 0 && matches!(bytes[name_end - 1], b'"' | b'\'') {
			name_end -= 1;
		}

		let mut name_start = name_end;

		while name_start > 0 && is_name_byte(bytes[name_start - 1]) {
			name_start -= 1;
		}

		if name_start == name_end || !is_credential_name(&decode_name(&bytes[name_start..name_end]))
		{
			continue;
		}

		let value = skip_blanks(bytes, at + 1);

		if value >= bytes.len() {
			continue;
		}

		let (value, end) = if matches!(bytes[value], b'"' | b'\'') {
			(value + 1, closing_quote(bytes, value))
		} else {
			(value, token_end(bytes, value))
		};

		if end > value && !is_only_mask(bytes, value, end) {
			masked.push((value, end));
		}
	}

	masked
}

/// The end of the authority of a URL whose authority starts at `at`.
fn authority_end(bytes: &[u8], at: usize) -> usize {
	bytes[at..]
		.iter()
		.position(|byte| {
			byte.is_ascii_whitespace()
				|| matches!(byte, b'/' | b'?' | b'#' | b'"' | b'\'' | b'<' | b'>')
		})
		.map_or(bytes.len(), |offset| at + offset)
}

/// Where to mask the user and password in a URL: `https://user:pass@host`.
fn spans_userinfo(text: &str) -> Vec<(usize, usize)> {
	let bytes = text.as_bytes();
	let mut masked = Vec::new();

	for (start, _) in text.match_indices("://") {
		let authority = start + 3;
		let end = authority_end(bytes, authority);

		if let Some(at) = bytes[authority..end].iter().rposition(|byte| *byte == b'@')
			&& at > 0
			&& !is_only_mask(bytes, authority, authority + at)
		{
			masked.push((authority, authority + at));
		}
	}

	masked
}

/// Where to mask the path and query of a tracker's URL, keeping its scheme, host and port: a
/// passkey can sit anywhere in them, and in any shape.
fn spans_trackers(text: &str) -> Vec<(usize, usize)> {
	let bytes = text.as_bytes();
	let mut masked = Vec::new();

	for (start, _) in text.match_indices("://") {
		let authority = start + 3;
		let path = authority_end(bytes, authority);
		let end = bytes[path..]
			.iter()
			.position(|byte| {
				byte.is_ascii_whitespace() || matches!(byte, b'"' | b'\'' | b'<' | b'>')
			})
			.map_or(bytes.len(), |offset| path + offset);

		if path >= end {
			continue;
		}

		let rest = decode_name(&bytes[path..end]);

		if !TRACKER_WORDS.iter().any(|word| rest.contains(word)) {
			continue;
		}

		// The slash stays, so the mask reads as the path it stands for
		let from = if bytes[path] == b'/' { path + 1 } else { path };

		if from < end && !is_only_mask(bytes, from, end) {
			masked.push((from, end));
		}
	}

	masked
}

/// Where to mask octarr's and ntfy's tokens by their prefix.
fn spans_prefixed(text: &str) -> Vec<(usize, usize)> {
	let bytes = text.as_bytes();
	let mut masked = Vec::new();

	for prefix in PREFIXES {
		for (start, _) in text.match_indices(prefix) {
			if !starts_word(bytes, start) {
				continue;
			}

			let end = bytes[start..]
				.iter()
				.position(|byte| !(byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')))
				.map_or(bytes.len(), |offset| start + offset);

			// The prefix alone, or a word such as `tk_a`, is no token
			if end - start >= prefix.len() + 8 {
				masked.push((start, end));
			}
		}
	}

	masked
}

/// Where to mask every run of 32 or more ASCII letters and digits that holds a digit or is all
/// hex.
fn spans_runs(text: &str) -> Vec<(usize, usize)> {
	let bytes = text.as_bytes();
	let mut masked = Vec::new();
	let mut at = 0;

	while at < bytes.len() {
		if !bytes[at].is_ascii_alphanumeric() {
			at += 1;
			continue;
		}

		let start = at;

		while at < bytes.len() && bytes[at].is_ascii_alphanumeric() {
			at += 1;
		}

		let run = &bytes[start..at];

		if run.len() >= RUN_MIN
			&& (run.iter().any(u8::is_ascii_digit) || run.iter().all(u8::is_ascii_hexdigit))
		{
			masked.push((start, at));
		}
	}

	masked
}

/// What a file's path, a file's name or a release's name in a message is replaced with.
pub const HIDDEN: &str = "[hidden]";

/// Extensions of the files a library or a download holds, lowercase.
const MEDIA_EXTENSIONS: &[&str] = &[
	"7z", "ass", "avi", "exe", "flac", "idx", "img", "iso", "m2ts", "m4v", "mkv", "mov", "mp3",
	"mp4", "nfo", "nzb", "par2", "rar", "srt", "sub", "torrent", "ts", "wmv", "zip",
];

/// Words that only a release's name holds, lowercase.
const RELEASE_MARKS: &[&str] = &[
	"1080i", "1080p", "2160p", "480p", "576p", "720p", "av1", "bdrip", "bluray", "brrip", "dvdrip",
	"h264", "h265", "hdtv", "hevc", "proper", "remux", "repack", "webdl", "webrip", "x264", "x265",
];

/// Where a word ends in running text.
const fn ends_word(byte: u8) -> bool {
	byte.is_ascii_whitespace()
		|| matches!(
			byte,
			b'"' | b'\''
				| b'('
				| b')'
				| b'['
				| b']'
				| b'{'
				| b'}'
				| b'<'
				| b'>'
				| b','
				| b';'
				| b'|'
				| b'`'
		)
}

/// Whether `part` reads `S01E02` or `s1e2`.
fn is_episode(part: &str) -> bool {
	let Some(rest) = part.strip_prefix('s') else {
		return false;
	};
	let Some((season, episode)) = rest.split_once('e') else {
		return false;
	};

	(1..=3).contains(&season.len())
		&& (1..=4).contains(&episode.len())
		&& season.bytes().all(|byte| byte.is_ascii_digit())
		&& episode.bytes().all(|byte| byte.is_ascii_digit())
}

/// Whether `segment` names a media file: a stem and one of [`MEDIA_EXTENSIONS`].
fn is_media_file(segment: &str) -> bool {
	segment.rsplit_once('.').is_some_and(|(stem, extension)| {
		!stem.is_empty() && MEDIA_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str())
	})
}

/// Whether `segment` is a release's name: three or more parts joined by dots or underscores, one
/// of which only a release name holds.
fn is_release(segment: &str) -> bool {
	let lower = segment.to_ascii_lowercase();
	let parts: Vec<&str> = lower
		.split(['.', '_', '-'])
		.filter(|part| !part.is_empty())
		.collect();
	let joined = lower
		.bytes()
		.filter(|byte| matches!(byte, b'.' | b'_'))
		.count();

	joined >= 2
		&& parts.len() >= 3
		&& (lower.contains("web-dl")
			|| parts.iter().any(|part| {
				is_episode(part)
					|| RELEASE_MARKS.contains(part)
					|| (part.len() == 4
						&& part
							.parse::<u16>()
							.is_ok_and(|year| (1900..2100).contains(&year)))
			}))
}

/// Whether `word` is a path in a file system: absolute, from home, or on a drive, with two
/// separators or more, and no URL.
fn is_path(word: &str) -> bool {
	let separators = word
		.bytes()
		.filter(|byte| matches!(byte, b'/' | b'\\'))
		.count();
	let rooted = word.starts_with('/')
		|| word.starts_with("~/")
		|| word.as_bytes().get(1..3) == Some(b":\\")
		|| word.starts_with("\\\\");

	rooted && separators >= 2 && !word.contains("://")
}

/// Where a rooted path that starts at `start` ends, if one does: a folder's name can hold
/// brackets, braces and parentheses, so only a space, a quote or a list's separator ends it,
/// and the stop or the colon that ends a sentence is left out.
fn rooted_path_end(text: &str, start: usize) -> Option<usize> {
	let bytes = text.as_bytes();
	let rest = &text[start..];
	let rooted = rest.starts_with('/')
		|| rest.starts_with("~/")
		|| rest.as_bytes().get(1..3) == Some(b":\\")
		|| rest.starts_with("\\\\");

	if !rooted {
		return None;
	}

	let mut end = bytes[start..]
		.iter()
		.position(|byte| {
			byte.is_ascii_whitespace()
				|| matches!(byte, b'"' | b'\'' | b'<' | b'>' | b',' | b';' | b'|' | b'`')
		})
		.map_or(bytes.len(), |offset| start + offset);

	while end > start && matches!(bytes[end - 1], b'.' | b':' | b'!' | b'?') {
		end -= 1;
	}

	is_path(&text[start..end]).then_some(end)
}

/// Words that tell a release's name however it is written, spaced out included, lowercase:
/// its resolution, its source, its codec. A word English uses as well, such as `proper`, is
/// not one.
const LOOSE_MARKS: &[&str] = &[
	"1080i", "1080p", "2160p", "480p", "576p", "720p", "bdrip", "bluray", "brrip", "dvdrip",
	"h264", "h265", "hdtv", "webdl", "webrip", "x264", "x265",
];

/// The length of the marker octarr writes, [`HIDDEN`] or [`MASK`], that starts at `at`.
fn marker_at(bytes: &[u8], at: usize) -> Option<usize> {
	[HIDDEN, MASK]
		.into_iter()
		.find(|marker| {
			bytes
				.get(at..)
				.is_some_and(|rest| rest.starts_with(marker.as_bytes()))
		})
		.map(str::len)
}

/// Whether a name found at `start` may go on before it. A file's name can hold spaces and
/// almost any mark, so `Sample! Film.mkv` or `Sample+Film.mkv` may be one name of which only
/// the end was found. Only a name that starts the text or a line, or follows a colon, has a
/// clear start.
fn runs_on_before(text: &str, start: usize) -> bool {
	let before = text[..start].trim_end_matches([' ', '\t']);

	!(before.is_empty() || before.ends_with([':', '\n', '\r']))
}

/// Whether a media file's extension shows anywhere in `text` outside `spans`, as when a name
/// such as `Sample (2019).mkv` or `Sample+.mkv` is cut at a mark into pieces none of which
/// reads as a name. Every `.` followed by an extension and then no letter or digit counts,
/// wherever it is.
fn uncovered_extension(text: &str, spans: &[(usize, usize)]) -> bool {
	let bytes = text.as_bytes();
	// Sorted and apart, so the one span that can hold a place is found by a binary search
	let spans = merge(spans.to_vec());

	bytes
		.iter()
		.enumerate()
		.filter(|(_, byte)| **byte == b'.')
		.any(|(dot, _)| {
			let after = dot + 1;
			let end = bytes[after..]
				.iter()
				.position(|byte| !byte.is_ascii_alphanumeric())
				.map_or(bytes.len(), |offset| after + offset);

			let before = spans.partition_point(|&(start, _)| start <= dot);
			let covered = before > 0 && end <= spans[before - 1].1;

			!covered && MEDIA_EXTENSIONS.contains(&text[after..end].to_ascii_lowercase().as_str())
		})
}

/// The paths, media files and release names [`find_media`] found, and whether one of the
/// names may start before the place found.
struct Media {
	spans: Vec<(usize, usize)>,
	unclear: bool,
}

/// Where the paths, media files and release names in `text` are, and whether a name found may
/// start before it ([`runs_on_before`]) or an extension shows outside every name found
/// ([`uncovered_extension`]). A marker octarr wrote is a word of its own, so a name written
/// against one is still found, and the place found takes in a [`HIDDEN`] it touches, so the
/// two read as one.
fn find_media(text: &str, paths: bool) -> Media {
	let mut unclear = false;
	let bytes = text.as_bytes();
	let mut spans = Vec::new();
	let mut at = 0;

	while at < bytes.len() {
		if let Some(len) = marker_at(bytes, at) {
			at += len;
			continue;
		}

		if ends_word(bytes[at]) {
			at += 1;
			continue;
		}

		let start = at;

		// A path is read as a path, brackets and all, before a bracket can cut it into words
		if paths && let Some(end) = rooted_path_end(text, start) {
			spans.push((start, end));
			at = end;
			continue;
		}

		while at < bytes.len() && !ends_word(bytes[at]) && marker_at(bytes, at).is_none() {
			at += 1;
		}

		let mut end = at;

		// The stop or the colon that ends a sentence is no part of a word
		while end > start && matches!(bytes[end - 1], b'.' | b':' | b'!' | b'?') {
			end -= 1;
		}

		let word = &text[start..end];

		if word.is_empty() {
			continue;
		}

		if paths && is_path(word) {
			spans.push((start, end));
			continue;
		}

		let mut segment_start = start;

		for (offset, byte) in word.bytes().enumerate().chain([(word.len(), b'/')]) {
			if matches!(byte, b'/' | b'\\' | b'?' | b'&' | b'=' | b'#' | b'+') {
				let segment = &text[segment_start..start + offset];

				if is_media_file(segment) || is_release(segment) {
					spans.push((segment_start, start + offset));
					unclear |= runs_on_before(text, segment_start);
				}

				segment_start = start + offset + 1;
			}
		}
	}

	for span in &mut spans {
		if text[..span.0].ends_with(HIDDEN) {
			span.0 -= HIDDEN.len();
		}

		if text[span.1..].starts_with(HIDDEN) {
			span.1 += HIDDEN.len();
		}
	}

	unclear |= uncovered_extension(text, &spans);

	Media { spans, unclear }
}

/// Whether `text` holds a word only a release's name holds, however the name is spaced: a
/// resolution, a source, a codec, an episode such as `S01E02`, or `WEB-DL`.
fn has_release_marks(text: &str) -> bool {
	let lower = text.to_ascii_lowercase();
	let words: Vec<&str> = lower
		.split(|c: char| !c.is_ascii_alphanumeric())
		.filter(|word| !word.is_empty())
		.collect();

	words
		.iter()
		.any(|word| LOOSE_MARKS.contains(word) || is_episode(word))
		|| words.windows(2).any(|pair| pair == ["web", "dl"])
}

/// Whether `text`, or a percent-decoding of it up to [`DECODE_ROUNDS`] deep, shows a path
/// (when `paths`), a media file's name or a release's name.
fn shows_media(text: &str, paths: bool) -> bool {
	let mut form = text.as_bytes().to_vec();

	for round in 0..=DECODE_ROUNDS {
		if round > 0 {
			match percent_decode(&form) {
				Some(decoded) => form = decoded,
				None => break,
			}
		}

		let shown = String::from_utf8_lossy(&form);

		let media = find_media(&shown, paths);

		if !media.spans.is_empty() || media.unclear || has_release_marks(&shown) {
			return true;
		}
	}

	false
}

/// `text` with every file system path, media file name and release name replaced by
/// [`HIDDEN`]: a release or file name is kept only where octarr itself can read it. A name
/// that cannot be told from the words around it, such as one written with spaces, or one only
/// percent-decoding shows, or one that may start words before where it was found, hides the
/// whole text: [`HIDDEN`] alone comes back.
#[must_use]
pub fn strip_media(text: &str) -> String {
	let media = find_media(text, true);
	let stripped = replace_spans(text, &merge(media.spans), HIDDEN);

	if media.unclear || shows_media(&stripped, true) {
		return HIDDEN.to_owned();
	}

	stripped
}

/// Whether the part of a link after octarr's base shows a media file's name or a release's
/// name anywhere: its path, query or fragment, as written or percent-decoded. A link's path is
/// a path of its own, so that alone is not held against it.
#[must_use]
pub fn link_shows_media(rest: &str) -> bool {
	shows_media(rest, false)
}

/// `text` with the sorted, separate byte ranges in `spans` replaced by `with`.
fn replace_spans(text: &str, spans: &[(usize, usize)], with: &str) -> String {
	let mut out = String::with_capacity(text.len());
	let mut at = 0;

	for &(start, end) in spans {
		if start < at
			|| end <= start
			|| !text.is_char_boundary(start)
			|| !text.is_char_boundary(end)
		{
			continue;
		}

		out.push_str(&text[at..start]);
		out.push_str(with);
		at = end;
	}

	out.push_str(&text[at..]);
	out
}
