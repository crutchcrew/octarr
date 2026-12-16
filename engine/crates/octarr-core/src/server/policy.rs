//! The Content-Security-Policy: the engine writes it on every HTML response, its own and the web
//! process's, replacing whatever the web process said. The web process can only make a page
//! stricter (a `<meta>` policy adds to the header's, it never loosens it).
//!
//! Scripts and styles come from octarr's own origin. Inline ones need the response's nonce: the
//! engine makes one for each page it forwards, hands it to the web process in `X-Octarr-Nonce`,
//! and names it in the policy of that response only. The page puts it on what it writes inline and
//! in `<meta property="csp-nonce">`, where the component SDK finds it. Pages are never cached:
//! every HTML response leaves with `Cache-Control: private, no-store`, whoever wrote it and
//! whatever path it answered, so a nonce is used once.
//!
//! Development (`octarr dev`, [`crate::config::Launch::Dev`]) relaxes what the development server needs, and nothing else:
//! - `style-src` allows inline styles, which Vite injects for every stylesheet a module imports;
//!   with that, the nonce is left out, as a nonce would turn `'unsafe-inline'` off.
//! - `connect-src` allows the server's reload socket, `ws://localhost:<web port>` and
//!   `ws://127.0.0.1:<web port>`.
//! - `worker-src 'self' blob:` lets Vite's client wait for a restarted server in a shared worker
//!   it builds from a blob; refused, it throws instead of reloading the page.
//!
//! The web process turns Astro's development toolbar off: it configures itself with an inline
//! script that has no nonce, and keeping it would take `'unsafe-inline'` for every script.
//!
//! There is no reporting endpoint: a violation shows in the browser's console, which is where the
//! end-to-end suite looks for it.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use sha2::{Digest as _, Sha256};

/// The header the engine hands the web process its page's nonce in.
pub const NONCE_HEADER: &str = "x-octarr-nonce";

/// The policy of one page: the nonce of its response, whether the web process is a development
/// server and on which port, and the hashes of inline styles the engine wrote itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PagePolicy {
	pub nonce: Option<String>,
	/// The web process's port, when it is a development server.
	pub dev_port: Option<u16>,
	/// `'sha256-…'` sources for `style-src`, for a page the engine writes itself.
	pub style_hashes: Vec<String>,
}

/// 16 random bytes in base64: a nonce no one can guess, or `None` when the system gives no random
/// bytes (the page then gets the policy without one, and its inline code doesn't run).
#[must_use]
pub fn new_nonce() -> Option<String> {
	let mut random = [0_u8; 16];

	getrandom::fill(&mut random)
		.ok()
		.map(|()| STANDARD.encode(random))
}

/// `'sha256-…'` for an inline style or script whose text is `text`.
#[must_use]
pub fn hash_source(text: &str) -> String {
	format!(
		"'sha256-{}'",
		STANDARD.encode(Sha256::digest(text.as_bytes()))
	)
}

impl PagePolicy {
	/// The header's value.
	#[must_use]
	pub fn header(&self) -> String {
		let nonce = self
			.nonce
			.as_ref()
			.map_or_else(String::new, |nonce| format!(" 'nonce-{nonce}'"));
		let hashes = self
			.style_hashes
			.iter()
			.fold(String::new(), |mut hashes, hash| {
				hashes.push(' ');
				hashes.push_str(hash);
				hashes
			});

		let (styles, connect) = match self.dev_port {
			Some(port) => (
				format!("'self' 'unsafe-inline'{hashes}"),
				format!("'self' ws://localhost:{port} ws://127.0.0.1:{port}"),
			),
			None => (format!("'self'{nonce}{hashes}"), "'self'".to_owned()),
		};

		let mut directives = vec![
			"default-src 'none'".to_owned(),
			format!("script-src 'self'{nonce}"),
			format!("style-src {styles}"),
			"img-src 'self' data:".to_owned(),
			"font-src 'self'".to_owned(),
			format!("connect-src {connect}"),
			"manifest-src 'self'".to_owned(),
			"form-action 'self'".to_owned(),
			"base-uri 'none'".to_owned(),
			"frame-ancestors 'none'".to_owned(),
			"frame-src 'none'".to_owned(),
			"object-src 'none'".to_owned(),
		];

		if self.dev_port.is_some() {
			directives.push("worker-src 'self' blob:".to_owned());
		}

		directives.join("; ")
	}
}

fn is_html(headers: &HeaderMap) -> bool {
	headers
		.get(header::CONTENT_TYPE)
		.and_then(|value| value.to_str().ok())
		.is_some_and(|value| {
			value
				.trim_start()
				.get(..9)
				.is_some_and(|start| start.eq_ignore_ascii_case("text/html"))
		})
}

/// Puts the policy on an HTML response, replacing the web process's: `page`, or the strictest one
/// (no nonce, no hashes) for a page that came without its own. A policy that only reports is
/// dropped too, as it could only be the web process's. The page is marked never to be kept,
/// whatever the web process said: a kept page would reuse its nonce.
pub fn apply(headers: &mut HeaderMap, page: Option<&PagePolicy>) {
	headers.remove(header::CONTENT_SECURITY_POLICY);
	headers.remove(header::CONTENT_SECURITY_POLICY_REPORT_ONLY);

	if !is_html(headers) {
		return;
	}

	headers.insert(
		header::CACHE_CONTROL,
		HeaderValue::from_static("private, no-store"),
	);

	let policy = page.cloned().unwrap_or_default().header();

	// Every part of it is ASCII the engine wrote: the nonce is base64, the port a number
	if let Ok(value) = HeaderValue::try_from(policy) {
		headers.insert(HeaderName::from_static("content-security-policy"), value);
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn html() -> HeaderMap {
		let mut headers = HeaderMap::new();
		headers.insert(
			header::CONTENT_TYPE,
			HeaderValue::from_static("text/html; charset=utf-8"),
		);
		headers
	}

	fn policy(headers: &HeaderMap) -> Option<&str> {
		headers
			.get(header::CONTENT_SECURITY_POLICY)
			.and_then(|value| value.to_str().ok())
	}

	#[test]
	fn a_page_gets_the_strict_policy_with_its_nonce() {
		let page = PagePolicy {
			nonce: Some("bm9uY2U=".to_owned()),
			..PagePolicy::default()
		};

		assert_eq!(
			page.header(),
			"default-src 'none'; script-src 'self' 'nonce-bm9uY2U='; \
			 style-src 'self' 'nonce-bm9uY2U='; img-src 'self' data:; font-src 'self'; \
			 connect-src 'self'; manifest-src 'self'; form-action 'self'; base-uri 'none'; \
			 frame-ancestors 'none'; frame-src 'none'; object-src 'none'"
		);
	}

	#[test]
	fn nothing_is_loosened_beyond_what_development_needs() {
		let strict = PagePolicy::default().header();
		let dev = PagePolicy {
			nonce: Some("bm9uY2U=".to_owned()),
			dev_port: Some(7576),
			..PagePolicy::default()
		}
		.header();

		for policy in [&strict, &dev] {
			assert!(!policy.contains("unsafe-eval"), "{policy}");
			assert!(!policy.contains('*'), "{policy}");
			assert!(!policy.contains("http:"), "{policy}");
		}

		assert!(!strict.contains("unsafe-inline"));
		assert!(dev.contains("style-src 'self' 'unsafe-inline';"), "{dev}");
		assert!(
			dev.contains("connect-src 'self' ws://localhost:7576 ws://127.0.0.1:7576;"),
			"{dev}"
		);
		assert!(dev.ends_with("; worker-src 'self' blob:"), "{dev}");
		assert!(!strict.contains("worker-src"), "{strict}");
		// The scripts keep their nonce: only styles, sockets and workers needed loosening
		assert!(dev.contains("script-src 'self' 'nonce-bm9uY2U=';"), "{dev}");
	}

	#[test]
	fn the_web_processs_own_policy_is_replaced_on_a_page_and_dropped_elsewhere() {
		let mut page = html();
		page.insert(
			header::CONTENT_SECURITY_POLICY,
			HeaderValue::from_static("script-src *"),
		);
		page.insert(
			header::CONTENT_SECURITY_POLICY_REPORT_ONLY,
			HeaderValue::from_static("default-src 'none'"),
		);
		let mut json = HeaderMap::new();
		json.insert(
			header::CONTENT_TYPE,
			HeaderValue::from_static("application/json"),
		);
		json.insert(
			header::CONTENT_SECURITY_POLICY,
			HeaderValue::from_static("script-src *"),
		);

		apply(&mut page, None);
		apply(&mut json, None);

		assert_eq!(policy(&page), Some(PagePolicy::default().header().as_str()));
		assert_eq!(page.get(header::CONTENT_SECURITY_POLICY_REPORT_ONLY), None);
		assert_eq!(policy(&json), None);
	}

	#[test]
	fn a_page_is_never_kept_whatever_the_web_process_said() {
		let mut page = html();
		page.insert(
			header::CACHE_CONTROL,
			HeaderValue::from_static("public, max-age=31536000, immutable"),
		);
		let mut script = HeaderMap::new();
		script.insert(
			header::CONTENT_TYPE,
			HeaderValue::from_static("text/javascript"),
		);
		script.insert(
			header::CACHE_CONTROL,
			HeaderValue::from_static("public, max-age=31536000, immutable"),
		);

		apply(&mut page, None);
		apply(&mut script, None);

		assert_eq!(
			page.get(header::CACHE_CONTROL),
			Some(&HeaderValue::from_static("private, no-store"))
		);
		assert_eq!(
			script.get(header::CACHE_CONTROL),
			Some(&HeaderValue::from_static(
				"public, max-age=31536000, immutable"
			))
		);
	}

	#[test]
	fn html_is_told_by_its_type_whatever_the_letter_case() {
		for (value, expected) in [
			("text/html", true),
			("TEXT/HTML; charset=utf-8", true),
			("text/htmlx", true),
			("text/plain", false),
			("application/xhtml+xml", false),
		] {
			let mut headers = HeaderMap::new();
			headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(value));

			assert_eq!(is_html(&headers), expected, "{value}");
		}
	}

	#[test]
	fn nonces_are_new_each_time_and_hashes_are_what_a_browser_computes() {
		let (first, second) = (new_nonce(), new_nonce());

		assert!(first.as_ref().is_some_and(|nonce| nonce.len() == 24));
		assert_ne!(first, second);
		// The hash of an empty inline element, as browsers print it in a violation
		assert_eq!(
			hash_source(""),
			"'sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU='"
		);
	}
}
