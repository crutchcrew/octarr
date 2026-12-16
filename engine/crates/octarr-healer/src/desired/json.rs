//! Credentials in JSON kept as text: a notification's settings or a request body an app stores
//! as one string.
//!
//! The text is parsed in full and masked with the same rules as an object the app returned, so a
//! member is judged by its name after JSON escapes are decoded (a name spelled with `\u` escapes
//! is the name they spell), a name and value pair by its name, and a webhook URL by its key.
//! Everything but what is masked is written back as it was read: numbers keep their text and
//! members keep their order.
//!
//! One depth budget covers objects, lists and JSON inside text together; what nests past it, an
//! object whose member names repeat, and text shaped as JSON that is not strict JSON are masked
//! whole rather than read.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::diagnose::REDACTED;

use super::redact::{MAX_DEPTH, Node};

/// JSON as read, with each number's text kept.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Json {
	Null,
	Bool(bool),
	Number(String),
	String(String),
	Array(Vec<Json>),
	Object(Vec<(String, Json)>),
}

/// Why text was not masked as JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum JsonError {
	/// It is not shaped as a JSON object or array: prose, a header, a URL. It is scanned as text.
	NotStructured,
	/// It is shaped as a JSON object or array, `{…}` or `[…]`, and is not strict JSON. What an
	/// app makes of it cannot be known, so it is masked whole rather than scanned.
	MalformedStructured,
	/// It nests past the depth budget, and is masked whole rather than scanned.
	TooDeep,
}

/// `text` masked as JSON, when the whole of it is a JSON object or array.
/// `mask` masks the tree the JSON reads as. An object whose member names repeat is masked whole,
/// since which of them an app reads cannot be known.
///
/// `depth` is how deep the text already sits, in the object it came from and in any JSON it is
/// itself a string of: one budget covers both.
pub(super) fn mask(
	text: &str,
	depth: usize,
	mask: impl FnOnce(Node) -> Node,
) -> Result<String, JsonError> {
	let trimmed = text.trim();
	if !(trimmed.starts_with('{') || trimmed.starts_with('[')) {
		return Err(JsonError::NotStructured);
	}
	// The parser runs on anything that opens like JSON, so its depth guard holds whether or not
	// the text is ever closed
	let mut parser = Parser {
		text: trimmed,
		at: 0,
		too_deep: false,
	};
	let json = parser.value(depth);
	if parser.too_deep {
		return Err(JsonError::TooDeep);
	}
	let closed = (trimmed.starts_with('{') && trimmed.ends_with('}'))
		|| (trimmed.starts_with('[') && trimmed.ends_with(']'));
	let Some(json) = json else {
		// Closed like JSON and not JSON is malformed; opened and never closed reads as prose
		return Err(if closed {
			JsonError::MalformedStructured
		} else {
			JsonError::NotStructured
		});
	};
	parser.blank();
	if parser.at != trimmed.len() {
		// A whole JSON value with text after it: the value is JSON a scan could misread
		return Err(JsonError::MalformedStructured);
	}
	let masked = mask(to_node(&json));
	if masked == Node::Redacted {
		return Ok(REDACTED.to_owned());
	}
	let mut out = String::with_capacity(text.len());
	render(&json, &masked, &mut out);
	Ok(out)
}

struct Parser<'a> {
	text: &'a str,
	at: usize,
	/// Whether the JSON nested past the budget.
	too_deep: bool,
}

impl Parser<'_> {
	fn peek(&self) -> Option<u8> {
		self.text.as_bytes().get(self.at).copied()
	}

	fn blank(&mut self) {
		while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
			self.at += 1;
		}
	}

	fn eat(&mut self, byte: u8) -> Option<()> {
		self.blank();
		(self.peek() == Some(byte)).then(|| self.at += 1)
	}

	fn literal(&mut self, word: &str, value: Json) -> Option<Json> {
		let rest = self.text.get(self.at..)?;
		rest.starts_with(word).then(|| {
			self.at += word.len();
			value
		})
	}

	fn value(&mut self, depth: usize) -> Option<Json> {
		self.blank();
		let opens = matches!(self.peek(), Some(b'{' | b'['));
		if opens && depth >= MAX_DEPTH {
			self.too_deep = true;
			return None;
		}
		match self.peek()? {
			b'{' => self.object(depth),
			b'[' => self.array(depth),
			b'"' => self.string().map(Json::String),
			b'n' => self.literal("null", Json::Null),
			b't' => self.literal("true", Json::Bool(true)),
			b'f' => self.literal("false", Json::Bool(false)),
			b'-' | b'0'..=b'9' => self.number(),
			_ => None,
		}
	}

	fn object(&mut self, depth: usize) -> Option<Json> {
		self.at += 1;
		let mut members = Vec::new();
		if self.eat(b'}').is_some() {
			return Some(Json::Object(members));
		}
		loop {
			self.blank();
			let name = self.string()?;
			self.eat(b':')?;
			let value = self.value(depth + 1)?;
			members.push((name, value));
			if self.eat(b',').is_some() {
				continue;
			}
			self.eat(b'}')?;
			return Some(Json::Object(members));
		}
	}

	fn array(&mut self, depth: usize) -> Option<Json> {
		self.at += 1;
		let mut items = Vec::new();
		if self.eat(b']').is_some() {
			return Some(Json::Array(items));
		}
		loop {
			items.push(self.value(depth + 1)?);
			if self.eat(b',').is_some() {
				continue;
			}
			self.eat(b']')?;
			return Some(Json::Array(items));
		}
	}

	fn digits(&mut self) -> usize {
		let start = self.at;
		while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
			self.at += 1;
		}
		self.at - start
	}

	fn number(&mut self) -> Option<Json> {
		let start = self.at;
		if self.peek() == Some(b'-') {
			self.at += 1;
		}
		let whole = self.at;
		let digits = self.digits();
		// A whole part has no leading zero: `0` alone, or digits that start with another
		if digits == 0 || (digits > 1 && self.text.as_bytes().get(whole) == Some(&b'0')) {
			return None;
		}
		if self.peek() == Some(b'.') {
			self.at += 1;
			if self.digits() == 0 {
				return None;
			}
		}
		if matches!(self.peek(), Some(b'e' | b'E')) {
			self.at += 1;
			if matches!(self.peek(), Some(b'+' | b'-')) {
				self.at += 1;
			}
			if self.digits() == 0 {
				return None;
			}
		}
		Some(Json::Number(self.text.get(start..self.at)?.to_owned()))
	}

	fn hex(&mut self) -> Option<u32> {
		let digits = self.text.get(self.at..self.at + 4)?;
		// Four hex digits and nothing else: the radix parse would take a sign
		if !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
			return None;
		}
		let code = u32::from_str_radix(digits, 16).ok()?;
		self.at += 4;
		Some(code)
	}

	fn string(&mut self) -> Option<String> {
		if self.peek() != Some(b'"') {
			return None;
		}
		self.at += 1;
		let mut out = String::new();
		loop {
			let start = self.at;
			while self
				.peek()
				.is_some_and(|byte| byte != b'"' && byte != b'\\' && byte >= 0x20)
			{
				self.at += 1;
			}
			out.push_str(self.text.get(start..self.at)?);
			match self.peek()? {
				b'"' => {
					self.at += 1;
					return Some(out);
				}
				b'\\' => {
					self.at += 1;
					let escape = self.peek()?;
					self.at += 1;
					out.push(match escape {
						b'"' => '"',
						b'\\' => '\\',
						b'/' => '/',
						b'b' => '\u{8}',
						b'f' => '\u{c}',
						b'n' => '\n',
						b'r' => '\r',
						b't' => '\t',
						b'u' => self.unicode()?,
						_ => return None,
					});
				}
				// A raw control character is not JSON
				_ => return None,
			}
		}
	}

	/// The character of a `\u` escape, joining a surrogate pair.
	fn unicode(&mut self) -> Option<char> {
		let high = self.hex()?;
		if !(0xD800..0xDC00).contains(&high) {
			return char::from_u32(high);
		}
		if self.text.get(self.at..self.at + 2)? != "\\u" {
			return None;
		}
		self.at += 2;
		let low = self.hex()?;
		if !(0xDC00..0xE000).contains(&low) {
			return None;
		}
		char::from_u32(0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00))
	}
}

/// The tree the JSON reads as. A number that is not a whole number in range reads as its text.
fn to_node(json: &Json) -> Node {
	match json {
		Json::Null => Node::Null,
		Json::Bool(flag) => Node::Bool(*flag),
		Json::Number(text) => text
			.parse()
			.map_or_else(|_| Node::Text(text.clone()), Node::Int),
		Json::String(text) => Node::Text(text.clone()),
		Json::Array(items) => Node::List(items.iter().map(to_node).collect()),
		Json::Object(members) => {
			let fields: BTreeMap<String, Node> = members
				.iter()
				.map(|(name, value)| (name.clone(), to_node(value)))
				.collect();
			// A repeated name could hide a credential behind the value that wins
			if fields.len() == members.len() {
				Node::Map(fields)
			} else {
				Node::Redacted
			}
		}
	}
}

/// The JSON written back, with the masked tree's values in place of the read ones. Anything the
/// two do not agree on is written as a mask: what cannot be matched is never written as read.
fn render(json: &Json, masked: &Node, out: &mut String) {
	match (json, masked) {
		(Json::Null, Node::Null) => out.push_str("null"),
		(Json::Bool(flag), Node::Bool(_)) => out.push_str(if *flag { "true" } else { "false" }),
		(Json::Number(text), Node::Int(_)) => out.push_str(text),
		(Json::Number(text), Node::Text(shown)) if shown == text => out.push_str(text),
		(Json::String(_), Node::Text(shown)) => quote(shown, out),
		(Json::Array(items), Node::List(shown)) => {
			out.push('[');
			for (at, item) in items.iter().enumerate() {
				if at > 0 {
					out.push(',');
				}
				render(item, shown.get(at).unwrap_or(&Node::Redacted), out);
			}
			out.push(']');
		}
		(Json::Object(members), Node::Map(shown)) => {
			out.push('{');
			for (at, (name, value)) in members.iter().enumerate() {
				if at > 0 {
					out.push(',');
				}
				quote(name, out);
				out.push(':');
				render(value, shown.get(name).unwrap_or(&Node::Redacted), out);
			}
			out.push('}');
		}
		// A masked value, or one the masked tree no longer agrees with
		_ => quote(REDACTED, out),
	}
}

fn quote(text: &str, out: &mut String) {
	out.push('"');
	for character in text.chars() {
		match character {
			'"' => out.push_str("\\\""),
			'\\' => out.push_str("\\\\"),
			'\n' => out.push_str("\\n"),
			'\r' => out.push_str("\\r"),
			'\t' => out.push_str("\\t"),
			character if u32::from(character) < 0x20 => {
				// Writing to a string does not fail
				let _ = write!(out, "\\u{:04x}", u32::from(character));
			}
			character => out.push(character),
		}
	}
	out.push('"');
}
