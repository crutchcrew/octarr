//! Cross-site writes are refused: a request that changes something must come from octarr's own
//! pages.

use http::header::{HOST, HeaderMap, ORIGIN};
use http::{Method, Uri};
use url::Url;

/// The host a request was sent to, as the client named it: the `Host` header, or the target's
/// authority for an HTTP/2 client that sent only `:authority`.
#[must_use]
pub fn host_of<'a>(headers: &'a HeaderMap, uri: &'a Uri) -> Option<&'a str> {
	headers
		.get(HOST)
		.and_then(|value| value.to_str().ok())
		.or_else(|| uri.authority().map(http::uri::Authority::as_str))
}

/// A URL's host with its port, when that isn't the scheme's own: what a browser sends as `Host`.
fn host_with_port(url: &Url) -> Option<String> {
	let host = url.host_str()?;

	Some(match url.port() {
		Some(port) => format!("{host}:{port}"),
		None => host.to_owned(),
	})
}

/// True when a request that changes something came from our own pages. Browsers send `Origin` on
/// every form post and fetch that isn't a plain GET, so a request without one that can't otherwise
/// prove where it came from is refused.
#[must_use]
pub fn is_same_origin(
	method: &Method,
	headers: &HeaderMap,
	host: Option<&str>,
	public_origin: Option<&str>,
) -> bool {
	if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
		return true;
	}

	let Some(sent) = headers.get(ORIGIN) else {
		return headers
			.get("sec-fetch-site")
			.is_some_and(|site| site.as_bytes() == b"same-origin");
	};

	// Two `Origin` lines are no browser's doing
	if headers.get_all(ORIGIN).iter().count() > 1 {
		return false;
	}

	let Ok(sent) = sent.to_str() else {
		return false;
	};

	if let Some(public_origin) = public_origin {
		return sent == public_origin;
	}

	// With no configured origin, the host the browser asked for is what a page of ours would name.
	// The scheme is left out of the comparison: a proxy that ends TLS in front changes it, and the
	// request alone can't tell. Another site still fails here, because its origin names its own host.
	let named = Url::parse(sent).ok().and_then(|url| host_with_port(&url));

	host.is_some() && named.as_deref() == host
}

#[cfg(test)]
mod tests {
	use http::HeaderValue;
	use http::header::HeaderName;

	use super::*;
	use crate::auth::testing::ok;

	const PUBLIC: &str = "https://octarr.example";

	fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
		let mut headers = HeaderMap::new();

		for (name, value) in pairs {
			// A name given twice keeps its last value
			headers.insert(
				ok(HeaderName::from_bytes(name.as_bytes())),
				ok(HeaderValue::from_str(value)),
			);
		}

		headers
	}

	/// A post to `octarr.example` with these headers besides.
	fn post(pairs: &[(&str, &str)], public_origin: Option<&str>) -> bool {
		let mut all = vec![("host", "octarr.example")];
		all.extend_from_slice(pairs);
		let headers = headers(&all);
		let uri = Uri::from_static("/login");
		let host = host_of(&headers, &uri);

		is_same_origin(&Method::POST, &headers, host, public_origin)
	}

	#[test]
	fn lets_safe_methods_through_without_any_header() {
		for method in [Method::GET, Method::HEAD, Method::OPTIONS] {
			assert!(is_same_origin(&method, &HeaderMap::new(), None, None));
			assert!(is_same_origin(
				&method,
				&HeaderMap::new(),
				None,
				Some(PUBLIC)
			));
		}
	}

	#[test]
	fn checks_every_method_that_can_change_something() {
		for method in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
			assert!(!is_same_origin(
				&method,
				&headers(&[("origin", "https://evil.example")]),
				Some("octarr.example"),
				None
			));
		}
	}

	#[test]
	fn accepts_a_post_whose_origin_names_the_host_it_was_sent_to_over_either_scheme() {
		assert!(post(&[("origin", "https://octarr.example")], None));
		assert!(post(&[("origin", "http://octarr.example")], None));
		assert!(post(
			&[
				("origin", "http://localhost:7575"),
				("host", "localhost:7575")
			],
			None
		));
	}

	#[test]
	fn refuses_a_post_from_another_host_another_port_a_null_origin_or_a_lookalike() {
		let hostile = [
			"https://evil.example",
			"https://octarr.example:8443",
			"null",
			"https://octarr.example.evil.example",
			"",
			"octarr.example",
		];

		for origin in hostile {
			assert!(!post(&[("origin", origin)], None), "{origin}");
		}
	}

	#[test]
	fn compares_the_whole_origin_when_one_is_configured() {
		assert!(post(&[("origin", PUBLIC)], Some(PUBLIC)));
		assert!(!post(&[("origin", "http://octarr.example")], Some(PUBLIC)));
		assert!(post(
			&[("origin", PUBLIC), ("host", "internal:7575")],
			Some(PUBLIC)
		));
	}

	#[test]
	fn refuses_a_post_that_says_nothing_about_where_it_came_from() {
		assert!(!post(&[], None));
		assert!(!post(&[], Some(PUBLIC)));
	}

	#[test]
	fn falls_back_to_sec_fetch_site_only_when_there_is_no_origin() {
		assert!(post(&[("sec-fetch-site", "same-origin")], None));
		assert!(!post(&[("sec-fetch-site", "cross-site")], None));
		assert!(!post(
			&[
				("origin", "https://evil.example"),
				("sec-fetch-site", "same-origin")
			],
			None
		));
	}

	#[test]
	fn refuses_a_post_that_names_two_origins() {
		let mut twice = headers(&[("origin", "https://octarr.example")]);
		twice.append(ORIGIN, HeaderValue::from_static("https://evil.example"));

		assert!(!is_same_origin(
			&Method::POST,
			&twice,
			Some("octarr.example"),
			None
		));
	}

	#[test]
	fn takes_the_host_from_the_target_when_an_http2_client_sent_no_host_header() {
		let uri = Uri::from_static("https://octarr.example/login");
		let none = HeaderMap::new();

		assert_eq!(host_of(&none, &uri), Some("octarr.example"));
		assert_eq!(host_of(&none, &Uri::from_static("/login")), None);
		assert_eq!(
			host_of(&headers(&[("host", "other.example")]), &uri),
			Some("other.example")
		);
	}
}
