//! Routes a service opens to callers without a session or an API token, and how the gate
//! matches a request to one.

use http::Method;

/// A route under `/api/v1/<id>` that the gate lets through without a session or an API token
/// ([`super::Service::open_routes`]): one method, and a path of literal segments and `{name}`
/// placeholders, each standing for exactly one segment.
#[derive(Clone, Debug)]
pub struct OpenRoute {
	/// The one method the route takes.
	pub method: Method,
	/// The path under the service's prefix, such as `/webhooks/{app}`.
	pub path: &'static str,
}

/// One segment of an [`OpenPattern`].
#[derive(Clone, Debug, PartialEq, Eq)]
enum Segment {
	Literal(String),
	/// Exactly one segment of plain characters: no `.` or `..`, nothing escaped.
	Any,
}

/// An open route whole, as the gate matches it: `POST /api/v1/healer/webhooks/{app}`.
#[derive(Clone, Debug)]
pub struct OpenPattern {
	method: Method,
	segments: Vec<Segment>,
}

impl OpenPattern {
	/// The pattern of `method` and `path`, or `None` when `path` is not one: it must start with
	/// `/`, and no segment may be empty or a placeholder that is only partly one.
	#[must_use]
	pub fn new(method: Method, path: &str) -> Option<Self> {
		let rest = path.strip_prefix('/')?;
		let segments = rest
			.split('/')
			.map(|segment| {
				if segment.is_empty() || segment == "." || segment == ".." {
					None
				} else if segment.starts_with('{') && segment.ends_with('}') && segment.len() > 2 {
					Some(Segment::Any)
				} else if segment.contains(['{', '}']) {
					None
				} else {
					Some(Segment::Literal(segment.to_owned()))
				}
			})
			.collect::<Option<Vec<_>>>()?;

		Some(Self { method, segments })
	}

	/// Whether a request of `method` to `path` is this route: the same method, the same number
	/// of segments, each literal equal and each placeholder one plain, non-empty segment.
	#[must_use]
	pub fn matches(&self, method: &Method, path: &str) -> bool {
		if *method != self.method {
			return false;
		}
		let Some(rest) = path.strip_prefix('/') else {
			return false;
		};
		let mut parts = rest.split('/');
		for want in &self.segments {
			let Some(got) = parts.next() else {
				return false;
			};
			let fits = match want {
				Segment::Literal(literal) => got == literal,
				Segment::Any => is_plain(got),
			};
			if !fits {
				return false;
			}
		}

		parts.next().is_none()
	}
}

/// A segment a placeholder takes: letters, digits, `-`, `_`, `.` and `~`, and not `.` or `..`.
/// Nothing escaped, so no `%2F` can stand for a separator.
fn is_plain(segment: &str) -> bool {
	!segment.is_empty()
		&& segment != "."
		&& segment != ".."
		&& segment
			.bytes()
			.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~'))
}

#[cfg(test)]
mod tests {
	use http::Method;

	use super::OpenPattern;

	fn webhook() -> Option<OpenPattern> {
		OpenPattern::new(Method::POST, "/api/v1/healer/webhooks/{app}")
	}

	#[test]
	fn a_route_takes_its_one_method_and_one_segment_for_each_placeholder()
	-> Result<(), &'static str> {
		let pattern = webhook().ok_or("the pattern is one")?;

		assert!(pattern.matches(&Method::POST, "/api/v1/healer/webhooks/sonarr"));
		assert!(pattern.matches(&Method::POST, "/api/v1/healer/webhooks/sonarr-4k"));
		for (method, path) in [
			(Method::GET, "/api/v1/healer/webhooks/sonarr"),
			(Method::PUT, "/api/v1/healer/webhooks/sonarr"),
			(Method::POST, "/api/v1/healer/webhooks/sonarr/extra"),
			(Method::POST, "/api/v1/healer/webhooks/sonarr/"),
			(Method::POST, "/api/v1/healer/webhooks/"),
			(Method::POST, "/api/v1/healer/webhooks"),
			(Method::POST, "/api/v1/healer/webhooks/.."),
			(Method::POST, "/api/v1/healer/webhooks/."),
			(Method::POST, "/api/v1/healer/webhooks/a%2Fb"),
			(Method::POST, "/api/v1/healer/overview"),
			(Method::POST, "/api/v1/other/webhooks/sonarr"),
			(Method::POST, "api/v1/healer/webhooks/sonarr"),
		] {
			assert!(!pattern.matches(&method, path), "{method} {path}");
		}
		Ok(())
	}

	#[test]
	fn a_pattern_that_is_not_one_is_refused() {
		for path in [
			"",
			"webhooks/{app}",
			"/webhooks/",
			"/webhooks//{app}",
			"/webhooks/{}",
			"/webhooks/x{app}",
			"/webhooks/../{app}",
		] {
			assert!(OpenPattern::new(Method::POST, path).is_none(), "{path}");
		}
	}
}
