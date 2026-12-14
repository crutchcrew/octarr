//! Where a visitor goes after signing in, and the sign-in address that remembers it.

use std::fmt::Write as _;

use url::Url;

use super::canonical::is_canonical;

// Any origin works: it only lets the URL parser resolve a path
const ORIGIN: &str = "http://octarr.invalid";

/// The path to return to after signing in, from the `next` query parameter. Anything that could
/// leave the site (another origin, a scheme-relative path, control characters) becomes the home
/// page, and so does a path the gate would refuse: a sign-in must not end on its 400.
#[must_use]
pub fn safe_next_path(value: Option<&str>) -> String {
	resolved(value).unwrap_or_else(|| "/".to_owned())
}

fn resolved(value: Option<&str>) -> Option<String> {
	let value = value.filter(|value| value.starts_with('/'))?;

	if value
		.chars()
		.any(|character| character == '\\' || character.is_ascii_control())
	{
		return None;
	}

	let base = Url::parse(ORIGIN).ok()?;
	let url = base.join(value).ok()?;

	// Dot segments can leave a scheme-relative path behind: `/.//evil.example` becomes
	// `//evil.example`
	if url.origin() != base.origin() || url.path().starts_with("//") {
		return None;
	}

	// Resolving tidies the dot segments away and nothing else: what is left can still hold an
	// escaped slash, an empty segment or an escape the gate takes for another spelling
	if !is_canonical(url.path()) {
		return None;
	}

	Some(match url.query() {
		Some(query) if !query.is_empty() => format!("{}?{query}", url.path()),
		_ => url.path().to_owned(),
	})
}

/// `encodeURIComponent`: everything but letters, digits and `-_.!~*'()` percent-encoded.
fn encode_component(value: &str) -> String {
	let mut encoded = String::with_capacity(value.len() * 3);

	for byte in value.bytes() {
		if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
			encoded.push(char::from(byte));
		} else {
			let _ = write!(encoded, "%{byte:02X}");
		}
	}

	encoded
}

/// The sign-in page address that returns to `path_and_query` afterwards.
#[must_use]
pub fn sign_in_path(path_and_query: &str) -> String {
	if path_and_query == "/" {
		"/login".to_owned()
	} else {
		format!("/login?next={}", encode_component(path_and_query))
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn keeps_a_path_on_this_site_with_its_query() {
		assert_eq!(
			safe_next_path(Some("/settings/account?tab=security")),
			"/settings/account?tab=security"
		);
		assert_eq!(safe_next_path(Some("/")), "/");
		assert_eq!(safe_next_path(Some("/a?")), "/a");
		assert_eq!(safe_next_path(Some("/a#part")), "/a");
	}

	#[test]
	fn sends_anything_that_could_leave_the_site_to_the_home_page() {
		let hostile = [
			None,
			Some(""),
			Some("settings"),
			Some("https://evil.example/"),
			Some("//evil.example/"),
			Some(r"/\evil.example"),
			Some("/.//evil.example"),
			Some("/path\nwith-newline"),
			Some("/path\twith-tab"),
			Some("/path\u{7f}"),
			Some("javascript:alert(1)"),
		];

		for value in hostile {
			assert_eq!(safe_next_path(value), "/", "{value:?}");
		}
	}

	#[test]
	fn sends_a_path_the_gate_would_refuse_to_the_home_page() {
		let refused = [
			// What resolving leaves behind: an escaped slash, an empty segment
			"/%2e/%2fevil.example",
			"/a/%2e%2e/%2fb",
			"/settings//account",
			"/a/./b//",
			// Another spelling of a page, and escapes that spell no text
			"/%73etup",
			"/settings/%2561ccount",
			"/settings/%C0%AE",
			"/settings/%FF?tab=1",
			"/a%5Cb",
		];

		for value in refused {
			assert_eq!(safe_next_path(Some(value)), "/", "{value}");
		}
	}

	#[test]
	fn keeps_a_path_whose_dot_segments_resolve_to_one_the_gate_takes() {
		assert_eq!(
			safe_next_path(Some("/settings/./account/../account?tab=1")),
			"/settings/account?tab=1"
		);
		assert_eq!(safe_next_path(Some("/a b/é")), "/a%20b/%C3%A9");
		assert_eq!(safe_next_path(Some("/settings/")), "/settings/");
	}

	#[test]
	fn builds_the_sign_in_address_that_returns_to_a_page() {
		assert_eq!(
			sign_in_path("/settings/account?a=1"),
			"/login?next=%2Fsettings%2Faccount%3Fa%3D1"
		);
		assert_eq!(sign_in_path("/"), "/login");
		assert_eq!(sign_in_path("/a b/é"), "/login?next=%2Fa%20b%2F%C3%A9");
	}

	#[test]
	fn the_sign_in_address_carries_a_path_that_comes_back_whole() {
		let there = sign_in_path("/settings/account?a=1&b=%2F");
		let next = there.strip_prefix("/login?next=").unwrap_or_default();
		let decoded: String = url::form_urlencoded::parse(format!("next={next}").as_bytes())
			.map(|(_, value)| value.into_owned())
			.collect();

		assert_eq!(
			safe_next_path(Some(&decoded)),
			"/settings/account?a=1&b=%2F"
		);
	}
}
