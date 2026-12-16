//! The query strings of the read routes: decoded by hand, checked, and kept short.

/// The longest value a query takes; a title search longer than this is no title.
pub const VALUE_LIMIT: usize = 200;

/// Why a query was turned down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadQuery(pub String);

/// The pairs of a query string, `+` and `%XX` decoded. A value that does not decode to UTF-8 is
/// read with the replacement character, so it matches nothing.
#[must_use]
pub fn pairs(query: Option<&str>) -> Vec<(String, String)> {
	query
		.unwrap_or_default()
		.split('&')
		.filter(|pair| !pair.is_empty())
		.map(|pair| {
			let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
			(decode(name), decode(value))
		})
		.collect()
}

fn decode(text: &str) -> String {
	let bytes = text.as_bytes();
	let mut out = Vec::with_capacity(bytes.len());
	let mut at = 0;

	while let Some(&byte) = bytes.get(at) {
		match byte {
			b'+' => out.push(b' '),
			b'%' => {
				let high = bytes.get(at + 1).copied().and_then(hex);
				let low = bytes.get(at + 2).copied().and_then(hex);
				if let (Some(high), Some(low)) = (high, low) {
					out.push(high << 4 | low);
					at += 2;
				} else {
					out.push(b'%');
				}
			}
			other => out.push(other),
		}
		at += 1;
	}

	String::from_utf8_lossy(&out).into_owned()
}

const fn hex(byte: u8) -> Option<u8> {
	match byte {
		b'0'..=b'9' => Some(byte - b'0'),
		b'a'..=b'f' => Some(byte - b'a' + 10),
		b'A'..=b'F' => Some(byte - b'A' + 10),
		_ => None,
	}
}

/// The named values of a query, the last of each name winning, with empty ones left out.
#[derive(Debug, Clone, Default)]
pub struct Values(Vec<(String, String)>);

impl Values {
	#[must_use]
	pub fn of(query: Option<&str>) -> Self {
		Self(pairs(query))
	}

	/// The value of `name`, trimmed; `None` when absent or blank.
	pub fn text(&self, name: &str) -> Result<Option<String>, BadQuery> {
		let Some(value) = self
			.0
			.iter()
			.rev()
			.find(|(key, _)| key == name)
			.map(|(_, value)| value.trim())
			.filter(|value| !value.is_empty())
		else {
			return Ok(None);
		};

		if value.chars().count() > VALUE_LIMIT {
			return Err(BadQuery(format!(
				"`{name}` is longer than {VALUE_LIMIT} characters."
			)));
		}
		Ok(Some(value.to_owned()))
	}

	/// The value of `name`, trimmed; `None` when absent. Given blank, it is turned down: for a
	/// value with no sensible default, such as a page's size or where it starts, an empty one is
	/// a mistake to say, not a value to ignore.
	pub fn given(&self, name: &str) -> Result<Option<String>, BadQuery> {
		let blank = self
			.0
			.iter()
			.rev()
			.find(|(key, _)| key == name)
			.is_some_and(|(_, value)| value.trim().is_empty());
		if blank {
			return Err(BadQuery(format!("`{name}` is empty.")));
		}
		self.text(name)
	}

	/// The value of `name` as a whole number of zero or more.
	pub fn number(&self, name: &str) -> Result<Option<i64>, BadQuery> {
		self.text(name)?
			.map(|value| {
				value
					.parse::<i64>()
					.ok()
					.filter(|number| *number >= 0)
					.ok_or_else(|| BadQuery(format!("`{name}` is not a whole number.")))
			})
			.transpose()
	}

	/// The value of `name` when it is one of `allowed`.
	pub fn one_of(&self, name: &str, allowed: &[&str]) -> Result<Option<String>, BadQuery> {
		match self.text(name)? {
			Some(value) if allowed.contains(&value.as_str()) => Ok(Some(value)),
			Some(_) => Err(BadQuery(format!(
				"`{name}` is one of {}.",
				allowed.join(", ")
			))),
			None => Ok(None),
		}
	}

	/// How many rows a page holds: `limit` from 1 to `most`, `default` when absent.
	pub fn limit(&self, default: i64, most: i64) -> Result<i64, BadQuery> {
		let given = self.given("limit")?;
		match given.map(|limit| limit.parse::<i64>()) {
			None => Ok(default),
			Some(Ok(limit)) if (1..=most).contains(&limit) => Ok(limit),
			Some(_) => Err(BadQuery(format!(
				"`limit` is a whole number from 1 to {most}."
			))),
		}
	}

	/// Whether `name` is set to `1`, `true`, `yes` or `on`.
	pub fn flag(&self, name: &str) -> Result<bool, BadQuery> {
		Ok(self
			.text(name)?
			.is_some_and(|value| matches!(value.as_str(), "1" | "true" | "yes" | "on")))
	}
}

/// A `LIKE` pattern that finds `text` anywhere, its own `%`, `_` and `\` taken literally.
#[must_use]
pub fn like(text: &str) -> String {
	let mut pattern = String::with_capacity(text.len() + 2);
	pattern.push('%');
	for character in text.chars() {
		if matches!(character, '%' | '_' | '\\') {
			pattern.push('\\');
		}
		pattern.push(character);
	}
	pattern.push('%');
	pattern
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_page_s_size_or_start_given_blank_is_turned_down() -> Result<(), BadQuery> {
		let blank = Values::of(Some("limit=&after=%20&q="));
		let absent = Values::of(Some("q=x"));

		assert!(blank.given("limit").is_err());
		assert!(blank.limit(100, 500).is_err());
		assert!(blank.given("after").is_err());
		assert_eq!(blank.text("q")?, None);
		assert_eq!(absent.given("after")?, None);
		assert_eq!(absent.limit(100, 500)?, 100);
		assert_eq!(Values::of(Some("limit=+7+")).limit(100, 500)?, 7);
		Ok(())
	}

	#[test]
	fn a_query_is_decoded_and_the_last_value_wins() -> Result<(), BadQuery> {
		let values = Values::of(Some("q=a+b%2Fc&series=4&series=5&empty=&bad=%zz"));

		assert_eq!(values.text("q")?.as_deref(), Some("a b/c"));
		assert_eq!(values.number("series")?, Some(5));
		assert_eq!(values.text("empty")?, None);
		assert_eq!(values.text("bad")?.as_deref(), Some("%zz"));
		assert_eq!(values.text("missing")?, None);
		Ok(())
	}

	#[test]
	fn a_value_that_is_not_what_the_route_takes_is_turned_down() {
		let values = Values::of(Some("series=-1&kind=show&q=".to_owned().as_str()));

		assert!(values.number("series").is_err());
		assert!(values.one_of("kind", &["episode", "movie"]).is_err());
		let long = format!("q={}", "x".repeat(VALUE_LIMIT + 1));
		assert!(Values::of(Some(&long)).text("q").is_err());
	}

	#[test]
	fn a_like_pattern_takes_wildcards_literally() {
		assert_eq!(like("50%_off\\"), "%50\\%\\_off\\\\%");
	}

	#[test]
	fn broken_utf8_decodes_to_something_that_matches_nothing() {
		assert_eq!(
			pairs(Some("q=%FF")),
			[("q".to_owned(), "\u{fffd}".to_owned())]
		);
	}
}
