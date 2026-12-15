//! Keeping a private tracker's secrets out of what octarr shows.
//!
//! A private tracker puts the member's key in its announce address, in the path or the query,
//! and some echo that address back in their messages. Neither goes past this module: an address
//! keeps its scheme, its host and its port, and a message loses every address, every `key=value`
//! value and every word long and mixed enough to be a key. A tracker's message also loses every
//! part of that tracker's own address that may be a secret, written as it is there or decoded,
//! however short or plain it is ([`tracker_message`]). What leaves here is what the API sends and
//! the pages show.

#[cfg(test)]
mod tests;

/// What stands where something was taken out.
pub const HIDDEN: &str = "[hidden]";

/// The most characters of a tracker's message that are shown.
const MESSAGE_MAX: usize = 300;

/// The shortest word taken for a key when it mixes letters and digits.
const KEY_MIN: usize = 16;

/// A tracker's announce address as it may be shown: its scheme, host and port, without the user,
/// the path, the query or the fragment. A name a client gives a source that is not a tracker
/// (DHT, PeX) is kept, cleaned like a message.
#[must_use]
pub fn tracker_url(url: &str) -> String {
	let url = url.trim();

	if !url.contains("://") {
		return message(url);
	}

	match url::Url::parse(url) {
		Ok(parsed) => match parsed.host_str() {
			Some(host) => match parsed.port() {
				Some(port) => format!("{}://{host}:{port}", parsed.scheme()),
				None => format!("{}://{host}", parsed.scheme()),
			},
			None => HIDDEN.to_owned(),
		},
		Err(_) => HIDDEN.to_owned(),
	}
}

/// The parts of a tracker's address that are no secret: what the announce and scrape paths are
/// called. Any other part of the path may be the member's key.
const PLAIN_PATHS: [&str; 4] = ["announce", "announce.php", "scrape", "scrape.php"];

/// The message of the tracker at `url` as it may be shown: whatever of `url` may be a secret
/// taken out first, however short and however it is written in the message, and then the rest
/// cleaned as [`message`] cleans it. A secret of one or two characters is taken out only where it
/// stands on its own, so it leaves the words it is part of; a longer one goes wherever it is.
#[must_use]
pub fn tracker_message(text: &str, url: &str) -> String {
	// A mark no secret holds stands in for each one taken out, so a shorter secret is never found
	// inside what stands for a longer one
	let mut scrubbed = text.replace(TAKEN, "");

	for secret in secrets(url) {
		scrubbed = scrub(&scrubbed, &secret);
	}

	message(&scrubbed).replace(TAKEN, HIDDEN)
}

/// What stands for a secret taken out of a message until the message is cleaned.
const TAKEN: &str = "\u{1}";

/// What of the address `url` may be a secret: the user and the password, every part of the path
/// but the plain ones, and every value of the query, each as written and decoded, longest first
/// so a secret inside another goes with it.
fn secrets(url: &str) -> Vec<String> {
	let Ok(parsed) = url::Url::parse(url.trim()) else {
		return Vec::new();
	};
	let mut raw: Vec<String> = vec![parsed.username().to_owned()];

	raw.extend(parsed.password().map(str::to_owned));
	raw.extend(
		parsed
			.path_segments()
			.into_iter()
			.flatten()
			.filter(|segment| {
				!PLAIN_PATHS
					.iter()
					.any(|plain| segment.eq_ignore_ascii_case(plain))
			})
			.map(str::to_owned),
	);
	raw.extend(
		parsed
			.query()
			.into_iter()
			.flat_map(|query| query.split(['&', ';']))
			.filter_map(|pair| pair.split_once('=').map(|(_, value)| value.to_owned())),
	);

	let mut found: Vec<String> = raw
		.iter()
		.flat_map(|secret| [secret.clone(), decoded(secret)])
		.filter(|secret| !secret.trim().is_empty())
		.collect();

	found.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
	found.dedup();
	found
}

/// The most characters of a secret that is taken out only where it stands on its own: one that
/// short is too likely a part of other words.
const SHORT_MAX: usize = 2;

/// `text` with each place `secret` is written replaced by the mark of a secret taken out: a short
/// secret only where it stands on its own, between characters that are not letters or digits, and
/// a longer one wherever it is, inside a longer word too.
fn scrub(text: &str, secret: &str) -> String {
	let short = secret.chars().count() <= SHORT_MAX;
	let mut out = String::with_capacity(text.len());
	let mut from = 0;
	let mut at = 0;

	while at < text.len() {
		let end = at + secret.len();
		let alone = || {
			let before = text.get(..at).and_then(|before| before.chars().next_back());
			let after = text.get(end..).and_then(|after| after.chars().next());

			!before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
		};

		if written(text.as_bytes().get(at..end), secret.as_bytes()) && (!short || alone()) {
			out.push_str(text.get(from..at).unwrap_or_default());
			out.push_str(TAKEN);
			from = end;
			at = end;
		} else {
			at += 1;
		}
	}

	out.push_str(text.get(from..).unwrap_or_default());
	out
}

/// Whether `found` is `secret` as written: the same characters, but for the hex digits of a `%XX`
/// escape, which stand for the same byte in either case.
fn written(found: Option<&[u8]>, secret: &[u8]) -> bool {
	let Some(found) = found else {
		return false;
	};
	let mut at = 0;

	while let Some(&byte) = secret.get(at) {
		let escape = secret
			.get(at..at + 3)
			.filter(|escape| byte == b'%' && escape[1..].iter().all(u8::is_ascii_hexdigit));
		let width = escape.map_or(1, <[u8]>::len);
		let same = match (escape, found.get(at..at + width)) {
			(Some(escape), Some(there)) => escape.eq_ignore_ascii_case(there),
			(None, Some(there)) => there == [byte],
			(_, None) => false,
		};

		if !same {
			return false;
		}

		at += width;
	}

	true
}

/// `text` with its `%XX` escapes and its `+` decoded, as a tracker may echo an address it was
/// sent.
fn decoded(text: &str) -> String {
	let bytes = text.as_bytes();
	let mut out = Vec::with_capacity(bytes.len());
	let mut at = 0;

	while let Some(&byte) = bytes.get(at) {
		let escaped = (byte == b'%')
			.then(|| bytes.get(at + 1..at + 3))
			.flatten()
			.and_then(|hex| std::str::from_utf8(hex).ok())
			.and_then(|hex| u8::from_str_radix(hex, 16).ok());

		if let Some(value) = escaped {
			out.push(value);
			at += 3;
		} else {
			out.push(if byte == b'+' { b' ' } else { byte });
			at += 1;
		}
	}

	String::from_utf8_lossy(&out).into_owned()
}

/// A tracker's message as it may be shown: every address in it cut down as
/// [`tracker_url`] cuts one, and every value or word that may be a key hidden.
#[must_use]
pub fn message(text: &str) -> String {
	let mut cleaned = String::new();

	for piece in text.split_inclusive(char::is_whitespace) {
		let word = piece.trim_end_matches(char::is_whitespace);

		cleaned.push_str(&word_shown(word));
		cleaned.push_str(&piece[word.len()..]);
	}

	if cleaned.chars().count() > MESSAGE_MAX {
		let mut cut: String = cleaned.chars().take(MESSAGE_MAX).collect();
		cut.push('…');
		cut
	} else {
		cleaned
	}
}

/// One word of a message as it may be shown, with the punctuation around it kept.
fn word_shown(word: &str) -> String {
	let start = word
		.find(|character: char| !is_wrapping(character))
		.unwrap_or(word.len());
	let end = word
		.rfind(|character: char| !is_wrapping(character))
		.map_or(start, |end| {
			end + word[end..].chars().next().map_or(1, char::len_utf8)
		});
	let (before, core, after) = (&word[..start], &word[start..end], &word[end..]);

	format!("{before}{}{after}", core_shown(core))
}

/// What may stand around a word without being part of it.
fn is_wrapping(character: char) -> bool {
	matches!(
		character,
		'(' | ')' | '[' | ']' | '<' | '>' | '"' | '\'' | ',' | '.' | ';' | ':' | '!' | '?'
	)
}

fn core_shown(core: &str) -> String {
	if core.is_empty() {
		return String::new();
	}

	if core.contains("://") {
		return tracker_url(core);
	}

	// A user and a password before a host
	if let Some((_, host)) = core.rsplit_once('@') {
		return format!("{HIDDEN}@{}", core_shown(host));
	}

	if core.contains(['=', '&', '?']) {
		return core
			.split_inclusive(['?', '&', ';'])
			.map(|part| {
				let mark = part
					.chars()
					.last()
					.filter(|last| matches!(last, '?' | '&' | ';'));
				let part = mark.map_or(part, |mark| part.trim_end_matches(mark));
				let shown = match part.split_once('=') {
					Some((key, _)) => format!("{}={HIDDEN}", core_shown(key)),
					None => core_shown(part),
				};

				mark.map_or(shown.clone(), |mark| format!("{shown}{mark}"))
			})
			.collect();
	}

	if core.contains('/') {
		return core
			.split('/')
			.map(core_shown)
			.collect::<Vec<_>>()
			.join("/");
	}

	if is_key(core) {
		HIDDEN.to_owned()
	} else {
		core.to_owned()
	}
}

/// Whether `word` may be a key: long, of the characters keys are made of, and with letters and
/// digits both, or only hex digits.
fn is_key(word: &str) -> bool {
	let keyish = word
		.chars()
		.all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'));
	let digits = word.chars().any(|character| character.is_ascii_digit());
	let letters = word
		.chars()
		.any(|character| character.is_ascii_alphabetic());
	let hex = word.chars().all(|character| character.is_ascii_hexdigit());

	word.len() >= KEY_MIN && keyish && (digits && letters || hex)
}
