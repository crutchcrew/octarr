//! One spelling per path. The gate decides by the path as the client wrote it, and the web process
//! routes by the path as it reads it, after tidying it up: Astro's adapter builds a URL from the
//! request target, which resolves dot segments (written plainly or percent-encoded) and turns a
//! backslash into a slash, and its router then collapses repeated slashes and decodes the path
//! until it stops changing. A path the two would read differently is one the gate can be told a
//! story with: `/_astro/../` looks like a built asset here and is the home page there.
//!
//! So a path that is not already what the web process would make of it is refused, before the
//! gate classes it and before anything is forwarded.

/// Whether a request path is written the one way the gate and the web process both read alike.
///
/// Refused:
///
/// - anything that doesn't start with `/` (`*`, an empty path);
/// - an empty segment (`//`), which the router collapses. One slash at the very end is no
///   segment: [`page_of`] reads it the way the router does;
/// - a `.` or `..` segment;
/// - a backslash, which a URL reads as a slash;
/// - a control character or a space, which no request target holds;
/// - a `%` that doesn't start an escape;
/// - an escape of a character that reads the same written plainly (a letter, a digit, one of
///   `-._~!'()*`), which the router decodes: `%2e%2e` is a dot segment and `/%6cogin` the sign-in
///   page;
/// - an escaped slash or backslash, an escaped `%` (decoded once here, it would be decoded again
///   there) and an escaped control character;
/// - escapes that don't spell UTF-8 (an overlong form, a lone continuation byte, a surrogate, a
///   sequence cut short): the web process can't decode those, and refuses the request itself only
///   after the gate has classed it.
///
/// What is left to escape is what a path can't hold as it is: a space, the characters outside
/// ASCII and the few that would end the path (`?`, `#`).
#[must_use]
pub fn is_canonical(path: &str) -> bool {
	let Some(rest) = path.strip_prefix('/') else {
		return false;
	};

	if rest.is_empty() {
		return true;
	}

	rest.strip_suffix('/')
		.unwrap_or(rest)
		.split('/')
		.all(is_canonical_segment)
}

/// The path the gate's rules for pages go by: without the one slash the router ignores at the
/// end, so `/setup/` is the setup page here as it is there.
#[must_use]
pub fn page_of(path: &str) -> &str {
	match path.strip_suffix('/') {
		Some(page) if !page.is_empty() => page,
		_ => path,
	}
}

fn is_canonical_segment(segment: &str) -> bool {
	!matches!(segment, "" | "." | "..")
		&& !segment
			.bytes()
			.any(|byte| byte == b'\\' || byte == b' ' || byte.is_ascii_control())
		&& decode(segment, reads_the_same_plain).is_some()
}

/// What `text` says with its escapes read. `None` when a `%` starts no escape, when an escape
/// spells a byte that `refused` names, and when what the escapes spell is not UTF-8: the bytes
/// are checked as a whole, the way the web process decodes them.
pub(super) fn decode(text: &str, refused: impl Fn(u8) -> bool) -> Option<String> {
	let mut bytes = text.bytes();
	let mut decoded = Vec::with_capacity(text.len());

	while let Some(byte) = bytes.next() {
		if byte == b'%' {
			let high = bytes.next().and_then(hex_digit)?;
			let low = bytes.next().and_then(hex_digit)?;
			let escaped = high << 4 | low;

			if refused(escaped) {
				return None;
			}

			decoded.push(escaped);
		} else {
			decoded.push(byte);
		}
	}

	String::from_utf8(decoded).ok()
}

fn hex_digit(byte: u8) -> Option<u8> {
	char::from(byte)
		.to_digit(16)
		.and_then(|digit| u8::try_from(digit).ok())
}

/// Whether an escaped byte must not be escaped: the web process would decode it into something
/// the gate has rules about, or into another escape.
fn reads_the_same_plain(byte: u8) -> bool {
	byte.is_ascii_alphanumeric()
		|| byte.is_ascii_control()
		|| matches!(
			byte,
			b'-' | b'.' | b'_' | b'~' | b'!' | b'\'' | b'(' | b')' | b'*' | b'/' | b'\\' | b'%'
		)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn the_paths_octarr_has_are_canonical() {
		for path in [
			"/",
			"/login",
			"/setup",
			"/settings/account",
			"/api/passkeys/authentication/options",
			"/internal/auth/sign-in",
			"/_astro/main.DkQ1x_9a.css",
			"/_astro/passkey-add.astro_astro_type_script_index_0_lang.B3d-0.js",
			"/favicon.svg",
			"/.well-known/passkey-endpoints",
			// A development server's modules
			"/@vite/client",
			"/@id/__x00__astro:toolbar:internal",
			"/@fs/srv/octarr/packages/ui/src/components/field/field.astro",
			"/node_modules/.vite/deps/@simplewebauthn_browser.js",
			"/src/main.css",
			// What sub-delimiters a path may hold as they are
			"/a;b=c,d&e+f$g@h:i",
			"/name(1)*!'~",
			"/...",
			"/..a",
			"/a..",
		] {
			assert!(is_canonical(path), "{path}");
		}
	}

	#[test]
	fn one_slash_at_the_end_is_the_same_page() {
		for path in ["/setup/", "/settings/account/", "/_astro/"] {
			assert!(is_canonical(path), "{path}");
		}

		assert_eq!(page_of("/setup/"), "/setup");
		assert_eq!(page_of("/setup"), "/setup");
		assert_eq!(page_of("/settings/account/"), "/settings/account");
		assert_eq!(page_of("/"), "/");
		// Not canonical, and never classed: only one slash is taken off
		assert_eq!(page_of("/setup//"), "/setup/");
	}

	#[test]
	fn what_cannot_be_written_plainly_may_be_escaped() {
		for path in [
			"/My%20Projects/octarr",
			"/caf%C3%A9",
			"/caf%c3%a9",
			"/what%3Fnow",
			"/a%23b",
			"/a%22b%3Cc%3E",
			"/a%5Bb%5D%7Bc%7D%7C%5E%60",
			// The reserved characters keep their meaning apart when escaped, and the router
			// leaves them escaped
			"/a%3Bb%3Dc%26d%2Be%24f%2Cg%40h%3Ai",
			// Two, three and four bytes of one character, and the last of each length
			"/%C2%A9",
			"/%E2%82%AC",
			"/%F0%9F%98%80",
			"/%DF%BF/%EF%BF%BF/%F4%8F%BF%BF",
		] {
			assert!(is_canonical(path), "{path}");
		}
	}

	#[test]
	fn escapes_that_spell_no_text_are_refused() {
		for path in [
			// More bytes than the character needs: a dot, a slash and a NUL in disguise
			"/_astro/%C0%AE%C0%AE/settings/account",
			"/%C0%AF",
			"/%E0%80%AF",
			"/%F0%80%80%AF",
			"/%C0%80",
			"/%C1%BF",
			// A continuation byte with nothing before it, and a first byte with nothing after
			"/%80",
			"/%BF",
			"/settings/%C3",
			"/%E2%82",
			"/%F0%9F%98",
			"/%C3/%A9",
			"/caf%C3%A9%A9",
			// A first byte followed by something else
			"/%C3%28",
			"/%E2%28%A1",
			// Half of a pair that only UTF-16 has
			"/%ED%A0%80",
			"/%ED%BF%BF",
			"/%ED%A0%BD%ED%B8%80",
			// Bytes no character starts with, and past the last one there is
			"/%FF",
			"/%FE",
			"/%F8%88%80%80%80",
			"/%F4%90%80%80",
			"/%F5%80%80%80",
		] {
			assert!(!is_canonical(path), "{path}");
		}
	}

	#[test]
	fn a_dot_segment_is_refused_however_it_is_written() {
		for path in [
			"/.",
			"/..",
			"/./",
			"/../",
			"/_astro/..",
			"/_astro/../",
			"/_astro/../settings/account",
			"/_astro/./../",
			"/_astro/x/../../settings/account",
			"/a/./b",
			"/_astro/%2e",
			"/_astro/%2E",
			"/_astro/%2e%2e",
			"/_astro/%2e%2e/",
			"/_astro/%2E%2E/",
			"/_astro/.%2e/",
			"/_astro/.%2E/",
			"/_astro/%2e./",
			"/_astro/%2E./settings/account",
			"/_astro/%2e%2E/settings/account",
		] {
			assert!(!is_canonical(path), "{path}");
		}
	}

	#[test]
	fn a_slash_or_a_backslash_in_disguise_is_refused() {
		for path in [
			"/_astro/..%2fsettings/account",
			"/_astro/..%2Fsettings/account",
			"/_astro%2f..%2f",
			"/_astro/..%5csettings",
			"/_astro/..%5Csettings",
			"/_astro\\..\\",
			"/_astro/..\\settings\\account",
			"\\",
			"/\\evil.example",
		] {
			assert!(!is_canonical(path), "{path}");
		}
	}

	#[test]
	fn an_empty_segment_is_refused() {
		for path in [
			"//",
			"///",
			"//setup",
			"/settings//account",
			"/setup//",
			"/_astro//../",
			"//evil.example/",
		] {
			assert!(!is_canonical(path), "{path}");
		}
	}

	#[test]
	fn a_path_that_does_not_start_at_the_root_is_refused() {
		for path in ["", "*", "login", "evil.example:443", "http://evil.example/"] {
			assert!(!is_canonical(path), "{path}");
		}
	}

	#[test]
	fn a_control_character_is_refused_plain_or_escaped() {
		for path in [
			"/login%00",
			"/login%09",
			"/login%0a",
			"/login%0D",
			"/login%1f",
			"/login%7F",
			"/login\0",
			"/login\t",
			"/log\nin",
			"/login\u{7f}",
			"/log in",
		] {
			assert!(!is_canonical(path), "{path:?}");
		}
	}

	#[test]
	fn an_escape_of_what_reads_the_same_plain_is_refused() {
		for path in [
			"/%6cogin",
			"/%6Cogin",
			"/%73etup",
			"/setu%70",
			"/_astr%6f/x.js",
			"/%5fastro/x.js",
			"/a%2Db",
			"/a%7eb",
			"/v%31",
			"/name%281%29",
			"/a%21",
			"/a%27",
			"/a%2a",
		] {
			assert!(!is_canonical(path), "{path}");
		}
	}

	#[test]
	fn an_escape_of_an_escape_is_refused() {
		// The router decodes until nothing changes: `%2573etup` is `%73etup` and then `setup`
		for path in [
			"/%2573etup",
			"/_astro/%252e%252e/",
			"/_astro/%25252e%25252e/",
			"/100%25",
		] {
			assert!(!is_canonical(path), "{path}");
		}
	}

	#[test]
	fn a_percent_sign_that_starts_no_escape_is_refused() {
		for path in ["/%", "/a%", "/a%2", "/a%2g", "/a%zz", "/%%20", "/a%+1"] {
			assert!(!is_canonical(path), "{path}");
		}
	}
}
