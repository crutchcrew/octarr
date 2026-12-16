//! The two cookies: reading them from a request and writing the `Set-Cookie` lines.

use http::HeaderMap;
use http::header::COOKIE;

/// The session's token.
pub const SESSION_COOKIE: &str = "octarr_session";

/// Holds the id of the challenge a passkey prompt is answering, so only the browser that asked
/// can answer.
pub const CHALLENGE_COOKIE: &str = "octarr_passkey_challenge";

/// The passkey endpoints, the only place the challenge cookie is sent to.
pub const CHALLENGE_PATH: &str = "/api/passkeys";

/// The value of the cookie `name`, the first when a client sent it more than once. `None` when
/// there is none or it is empty.
#[must_use]
pub fn read<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
	headers
		.get_all(COOKIE)
		.iter()
		.filter_map(|value| value.to_str().ok())
		.flat_map(|line| line.split(';'))
		.filter_map(|pair| pair.trim().split_once('='))
		.find(|(key, _)| *key == name)
		.map(|(_, value)| value)
		.filter(|value| !value.is_empty())
}

/// What a cookie is sent with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attributes {
	pub path: &'static str,
	/// `Lax` or `Strict`.
	pub same_site: &'static str,
	/// Whether browsers reach the site over HTTPS.
	pub secure: bool,
	pub max_age_seconds: i64,
}

/// A `Set-Cookie` line. The values written here are base64url, which needs no encoding.
#[must_use]
pub fn set(name: &str, value: &str, attributes: Attributes) -> String {
	let Attributes {
		path,
		same_site,
		secure,
		max_age_seconds,
	} = attributes;
	let secure = if secure { "; Secure" } else { "" };

	format!(
		"{name}={value}; Max-Age={max_age_seconds}; Path={path}; HttpOnly{secure}; SameSite={same_site}"
	)
}

/// A `Set-Cookie` line that makes the browser forget the cookie.
#[must_use]
pub fn delete(name: &str, path: &str) -> String {
	format!("{name}=; Max-Age=0; Path={path}; Expires=Thu, 01 Jan 1970 00:00:00 GMT")
}

/// The session cookie. Lax, not strict: a link from a notification or another site must still
/// land signed in.
#[must_use]
pub fn session(token: &str, secure: bool) -> String {
	set(
		SESSION_COOKIE,
		token,
		Attributes {
			path: "/",
			same_site: "Lax",
			secure,
			max_age_seconds: super::sessions::SESSION_TTL_MS / 1000,
		},
	)
}

#[must_use]
pub fn end_session() -> String {
	delete(SESSION_COOKIE, "/")
}

/// The challenge cookie. Strict: only our own pages start a passkey prompt, so no other site ever
/// needs this sent.
#[must_use]
pub fn challenge(id: &str, secure: bool) -> String {
	set(
		CHALLENGE_COOKIE,
		id,
		Attributes {
			path: CHALLENGE_PATH,
			same_site: "Strict",
			secure,
			max_age_seconds: super::challenges::CHALLENGE_TTL_MS / 1000,
		},
	)
}

#[must_use]
pub fn end_challenge() -> String {
	delete(CHALLENGE_COOKIE, CHALLENGE_PATH)
}

#[cfg(test)]
mod tests {
	use http::HeaderValue;

	use super::*;

	fn sent(lines: &[&'static str]) -> HeaderMap {
		let mut headers = HeaderMap::new();

		for line in lines {
			headers.append(COOKIE, HeaderValue::from_static(line));
		}

		headers
	}

	#[test]
	fn reads_a_cookie_among_others() {
		let headers = sent(&["theme=dark; octarr_session=abc-123_x;  other=1"]);

		assert_eq!(read(&headers, SESSION_COOKIE), Some("abc-123_x"));
		assert_eq!(read(&headers, "theme"), Some("dark"));
		assert_eq!(read(&headers, "missing"), None);
	}

	#[test]
	fn reads_a_cookie_an_http2_client_sent_on_a_line_of_its_own() {
		let headers = sent(&["theme=dark", "octarr_session=abc"]);

		assert_eq!(read(&headers, SESSION_COOKIE), Some("abc"));
	}

	#[test]
	fn reads_nothing_from_an_empty_cookie_or_a_name_that_only_ends_the_same() {
		assert_eq!(read(&sent(&["octarr_session="]), SESSION_COOKIE), None);
		assert_eq!(
			read(&sent(&["not_octarr_session=abc"]), SESSION_COOKIE),
			None
		);
		assert_eq!(read(&sent(&["octarr_session"]), SESSION_COOKIE), None);
		assert_eq!(read(&HeaderMap::new(), SESSION_COOKIE), None);
	}

	#[test]
	fn takes_the_first_when_a_cookie_comes_twice() {
		let headers = sent(&["octarr_session=first; octarr_session=second"]);

		assert_eq!(read(&headers, SESSION_COOKIE), Some("first"));
	}

	#[test]
	fn writes_the_session_cookie_for_thirty_days_and_secure_only_over_https() {
		assert_eq!(
			session("token", false),
			"octarr_session=token; Max-Age=2592000; Path=/; HttpOnly; SameSite=Lax"
		);
		assert_eq!(
			session("token", true),
			"octarr_session=token; Max-Age=2592000; Path=/; HttpOnly; Secure; SameSite=Lax"
		);
	}

	#[test]
	fn writes_the_challenge_cookie_for_the_passkey_endpoints_alone() {
		assert_eq!(
			challenge("id", true),
			"octarr_passkey_challenge=id; Max-Age=300; Path=/api/passkeys; HttpOnly; Secure; SameSite=Strict"
		);
	}

	#[test]
	fn deletes_a_cookie_on_the_path_it_was_set_for() {
		assert_eq!(
			end_session(),
			"octarr_session=; Max-Age=0; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT"
		);
		assert_eq!(
			end_challenge(),
			"octarr_passkey_challenge=; Max-Age=0; Path=/api/passkeys; Expires=Thu, 01 Jan 1970 00:00:00 GMT"
		);
	}
}
