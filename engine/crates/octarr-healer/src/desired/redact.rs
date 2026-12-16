//! Masking credentials out of app objects before they are stored or shown.
//!
//! [`Sanitized`] is the only form an object takes in a snapshot, a diff or a restore offer, and
//! its only constructor masks. A credential is recognized four ways:
//!
//! - by its key, without regard to case or separators: `apiKey`, `API_KEY`, `x-api-key`,
//!   `password`, `passkey`, `token`, `secret`, `cookie`, `authorization`, a login's
//!   `username`, …, at any depth;
//! - by a name and value pair, the way the arrs list an indexer's or a notification's fields:
//!   `{ "name": "apiKey", "value": "…" }`, `{ "name": "webhookUrl", "value": "…" }`, and headers
//!   as `{ "key": "Cookie", "value": "…" }`;
//! - by an opaque field that carries credentials it cannot be read for, such as a block of
//!   headers kept as text: the whole value is masked;
//! - inside text: a URL's whole user info, a credential in its query (with the
//!   parameter name percent-decoded first), the path of a webhook URL, embedded JSON masked by
//!   these same rules, a credential member of JSON-like or `name=value` text, an `Authorization` header with its folded lines, and
//!   `Bearer …` and its kin anywhere.

use std::collections::BTreeMap;
use std::fmt;

use crate::diagnose::{REDACTED, redact};

use super::json::{self, JsonError};

/// A JSON-like tree: an app object as read, normalized by the adapter.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Node {
	/// No value.
	Null,
	/// A switch.
	Bool(bool),
	/// A whole number. Adapters render other numbers as text.
	Int(i64),
	/// Text.
	Text(String),
	/// A list.
	List(Vec<Node>),
	/// An object.
	Map(BTreeMap<String, Node>),
	/// A credential, masked by octarr or already masked by the app.
	Redacted,
}

impl fmt::Display for Node {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Null => f.write_str("null"),
			Self::Bool(flag) => write!(f, "{flag}"),
			Self::Int(number) => write!(f, "{number}"),
			Self::Text(text) => write!(f, "{text:?}"),
			Self::List(items) => {
				f.write_str("[")?;
				for (at, item) in items.iter().enumerate() {
					if at > 0 {
						f.write_str(", ")?;
					}
					item.fmt(f)?;
				}
				f.write_str("]")
			}
			Self::Map(fields) => {
				f.write_str("{")?;
				for (at, (key, value)) in fields.iter().enumerate() {
					if at > 0 {
						f.write_str(", ")?;
					}
					write!(f, "{key:?}: {value}")?;
				}
				f.write_str("}")
			}
			Self::Redacted => f.write_str(REDACTED),
		}
	}
}

/// An object with every credential masked. There is no way to build one without masking.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Sanitized(Node);

impl Sanitized {
	/// The object, masked.
	#[must_use]
	pub fn new(node: Node) -> Self {
		Self(sanitize(node, Field::Plain, 0))
	}

	/// The masked object.
	#[must_use]
	pub const fn node(&self) -> &Node {
		&self.0
	}

	/// The paths of every masked value, such as `fields[name=apiKey].value`: what a person has to
	/// enter again to recreate the object.
	#[must_use]
	pub fn masked_paths(&self) -> Vec<String> {
		let mut paths = Vec::new();
		masked(&self.0, &mut String::new(), &mut paths);
		paths
	}
}

impl fmt::Display for Sanitized {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		self.0.fmt(f)
	}
}

/// Fragments of a normalized key that make it a credential.
const SECRET_FRAGMENTS: [&str; 15] = [
	"apikey",
	// A login's name is half of it, and says who holds the account
	"username",
	"login",
	"password",
	"passwd",
	"passphrase",
	"passkey",
	"secret",
	"token",
	"cookie",
	"authorization",
	"credential",
	"privatekey",
	"sessionid",
	"signature",
];

/// Normalized keys that are credentials only as a whole word.
const SECRET_WORDS: [&str; 6] = ["auth", "authheader", "pass", "pwd", "sid", "rsskey"];

/// Whether `key` names a credential, compared in lower case with everything but letters and
/// digits dropped, so `apiKey`, `API_KEY` and `X-Api-Key` are one.
#[must_use]
pub fn is_secret_key(key: &str) -> bool {
	let normal: String = key
		.chars()
		.filter(char::is_ascii_alphanumeric)
		.map(|character| character.to_ascii_lowercase())
		.collect();
	SECRET_FRAGMENTS
		.iter()
		.any(|fragment| normal.contains(fragment))
		|| SECRET_WORDS.contains(&normal.as_str())
}

/// Whether text is a mask an app already put in place of a credential, such as `********`.
fn is_mask(text: &str) -> bool {
	(text.len() >= 4 && text.bytes().all(|byte| byte == b'*')) || text == REDACTED
}

/// Lower case, with everything but letters and digits dropped.
fn normal(key: &str) -> String {
	key.chars()
		.filter(char::is_ascii_alphanumeric)
		.map(|character| character.to_ascii_lowercase())
		.collect()
}

/// Whether a field carries credentials it cannot be read for, so its whole text is masked: a
/// block of headers kept as one string.
fn is_opaque_key(key: &str) -> bool {
	normal(key).contains("header")
}

/// Whether a field holds a webhook URL, whose path carries its secret.
fn is_webhook_key(key: &str) -> bool {
	normal(key).contains("webhook")
}

/// How a field's value is treated, from its key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
	/// A credential: masked whole.
	Secret,
	/// Opaque text that carries credentials: masked whole when it is text.
	Opaque,
	/// A webhook URL: masked after its host.
	Webhook,
	/// Anything else: credentials inside it are masked.
	Plain,
}

fn field(key: &str) -> Field {
	if is_secret_key(key) {
		Field::Secret
	} else if is_opaque_key(key) {
		Field::Opaque
	} else if is_webhook_key(key) {
		Field::Webhook
	} else {
		Field::Plain
	}
}

/// How deep objects, lists and JSON inside text may nest, together, before what is deeper is
/// masked whole.
pub(super) const MAX_DEPTH: usize = 64;

fn sanitize(node: Node, field: Field, depth: usize) -> Node {
	match (field, node) {
		// An empty credential says "none is set", which is worth keeping
		(_, Node::Null) => Node::Null,
		(Field::Secret | Field::Opaque, Node::Text(text)) if text.is_empty() => Node::Text(text),
		(_, Node::Redacted) | (Field::Secret, _) | (Field::Opaque, Node::Text(_)) => Node::Redacted,
		(_, node @ (Node::Bool(_) | Node::Int(_))) => node,
		(_, Node::Text(text)) if is_mask(&text) => Node::Redacted,
		(field, Node::Text(text)) => {
			let masked = sanitize_text_at(&text, field == Field::Webhook, depth);
			if is_mask(&masked) {
				Node::Redacted
			} else {
				Node::Text(masked)
			}
		}
		// Past the budget nothing is read, so nothing is shown
		(_, Node::List(_) | Node::Map(_)) if depth >= MAX_DEPTH => Node::Redacted,
		(_, Node::List(items)) => Node::List(
			items
				.into_iter()
				.map(|item| sanitize(item, Field::Plain, depth + 1))
				.collect(),
		),
		(_, Node::Map(fields)) => Node::Map(sanitize_map(fields, depth + 1)),
	}
}

fn sanitize_map(fields: BTreeMap<String, Node>, depth: usize) -> BTreeMap<String, Node> {
	// A name and value pair: the name says how the value is treated
	let pair = ["name", "key", "header"]
		.iter()
		.find_map(|label| {
			fields.iter().find_map(|(key, value)| match value {
				Node::Text(name) if key.eq_ignore_ascii_case(label) => Some(field(name)),
				_ => None,
			})
		})
		.unwrap_or(Field::Plain);

	fields
		.into_iter()
		.map(|(key, value)| {
			let own = field(&key);
			let treat = if own == Field::Plain && key.eq_ignore_ascii_case("value") {
				pair
			} else {
				own
			};
			let value = sanitize(value, treat, depth);
			(key, value)
		})
		.collect()
}

/// The text with every credential in it masked. With `webhook`, the path and query of a URL are
/// masked too: a webhook URL carries its secret there.
///
/// Text that is a JSON object or array is parsed and masked member by member, as an object the
/// app returned would be; any other text is scanned for URLs, assignments and headers.
#[must_use]
pub fn sanitize_text(text: &str, webhook: bool) -> String {
	sanitize_text_at(text, webhook, 0)
}

/// [`sanitize_text`] for text that sits `depth` deep in an object or in JSON.
fn sanitize_text_at(text: &str, webhook: bool, depth: usize) -> String {
	let treat = if webhook {
		Field::Webhook
	} else {
		Field::Plain
	};
	match json::mask(text, depth, |node| sanitize(node, treat, depth)) {
		Ok(masked) => return masked,
		// Shaped as JSON but not readable as it: a scan could miss a pair, so nothing is shown
		Err(JsonError::MalformedStructured | JsonError::TooDeep) => return REDACTED.to_owned(),
		Err(JsonError::NotStructured) => {}
	}
	let mut out = String::with_capacity(text.len());
	let mut rest = text;
	while let Some(at) = rest.find("://") {
		let (before, after) = rest.split_at(at + 3);
		out.push_str(before);
		let hard =
			|character: char| character.is_whitespace() || matches!(character, '"' | '<' | '>');
		// A quote may sit in the user info, so the authority is read through its last `@` before
		// a quote is taken for the prose around the URL
		let authority = after
			.find(|character: char| hard(character) || matches!(character, '/' | '?' | '#'))
			.unwrap_or(after.len());
		let host = after
			.get(..authority)
			.and_then(|authority| authority.rfind('@'))
			.map_or(0, |at| at + 1);
		let end = after
			.get(host..)
			.and_then(|tail| tail.find(|character: char| hard(character) || character == '\''))
			.map_or(after.len(), |at| host + at);
		let (url, tail) = after.split_at(end);
		out.push_str(&sanitize_url(url, webhook));
		rest = tail;
	}
	out.push_str(rest);
	redact(&mask_assignments(&out))
}

/// A URL after its scheme, masked: the password or token in its user info, credentials in its
/// query, and for a webhook everything after the host.
fn sanitize_url(url: &str, webhook: bool) -> String {
	let host_end = url.find(['/', '?', '#']).unwrap_or(url.len());
	let (authority, rest) = url.split_at(host_end);

	let authority = match authority.rsplit_once('@') {
		// The user is half of the login, and says whose account it is: all of it goes
		Some((_, host)) => format!("{REDACTED}@{host}"),
		None => authority.to_owned(),
	};

	if webhook && !rest.is_empty() {
		return format!("{authority}/{REDACTED}");
	}

	let Some((path, query)) = rest.split_once('?') else {
		return format!("{authority}{rest}");
	};
	let (query, fragment) = match query.split_once('#') {
		Some((query, fragment)) => (query, Some(fragment)),
		None => (query, None),
	};
	let query: Vec<String> = query
		.split('&')
		.map(|pair| match pair.split_once('=') {
			Some((name, _)) if is_secret_key(&percent_decode(name)) => {
				format!("{name}={REDACTED}")
			}
			_ => pair.to_owned(),
		})
		.collect();
	let mut out = format!("{authority}{path}?{}", query.join("&"));
	if let Some(fragment) = fragment {
		out.push('#');
		out.push_str(fragment);
	}
	out
}

/// `text` with `%XX` escapes and `+` decoded; an escape that is not one stays as it is.
fn percent_decode(text: &str) -> String {
	let bytes = text.as_bytes();
	let mut out = Vec::with_capacity(bytes.len());
	let mut at = 0;
	while let Some(&byte) = bytes.get(at) {
		let escaped = (byte == b'%')
			.then(|| bytes.get(at + 1..at + 3))
			.flatten()
			.and_then(|hex| std::str::from_utf8(hex).ok())
			.and_then(|hex| u8::from_str_radix(hex, 16).ok());
		if let Some(decoded) = escaped {
			out.push(decoded);
			at += 3;
		} else {
			out.push(if byte == b'+' { b' ' } else { byte });
			at += 1;
		}
	}
	String::from_utf8_lossy(&out).into_owned()
}

/// Header names whose whole value, folded lines included, is a credential.
const HEADER_NAMES: [&str; 4] = ["authorization", "proxyauthorization", "cookie", "setcookie"];

/// `text` with the value of every credential-named member masked: `"passkey": "…"` in embedded
/// JSON, `apikey=…` and `token: …` in text, and a header such as `Authorization: …` to the end of
/// its last folded line. Names are percent-decoded before they are judged.
fn mask_assignments(text: &str) -> String {
	let bytes = text.as_bytes();
	let mut out = String::with_capacity(text.len());
	let mut copied = 0;
	let mut at = 0;
	while at < bytes.len() {
		let Some((name, after_name)) = read_name(text, at) else {
			at += 1;
			continue;
		};
		let mut value = skip_blank(bytes, after_name);
		if !matches!(bytes.get(value), Some(b':' | b'=')) {
			at = after_name.max(at + 1);
			continue;
		}
		value = skip_blank(bytes, value + 1);
		let decoded = percent_decode(name);
		if !is_secret_key(&decoded) {
			at = after_name.max(at + 1);
			continue;
		}
		let header = HEADER_NAMES.contains(&normal(&decoded).as_str());
		let (start, end) = value_span(text, value, header);
		if start < end && start >= copied {
			out.push_str(text.get(copied..start).unwrap_or_default());
			out.push_str(REDACTED);
			copied = end;
		}
		// Resume past a closing quote, so it is not read as the opening of a name
		let resume = if matches!(bytes.get(value), Some(b'"' | b'\''))
			&& bytes.get(end) == bytes.get(value)
		{
			end + 1
		} else {
			end
		};
		at = resume.max(after_name).max(at + 1);
	}
	out.push_str(text.get(copied..).unwrap_or_default());
	out
}

fn is_name_byte(byte: u8) -> bool {
	byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'%' | b'.')
}

fn skip_blank(bytes: &[u8], mut at: usize) -> usize {
	while matches!(bytes.get(at), Some(b' ' | b'\t')) {
		at += 1;
	}
	at
}

/// A member name starting at `at`, bare or quoted, and where it ends.
fn read_name(text: &str, at: usize) -> Option<(&str, usize)> {
	let bytes = text.as_bytes();
	let first = *bytes.get(at)?;
	if first == b'"' || first == b'\'' {
		let close = bytes
			.get(at + 1..)?
			.iter()
			.take(64)
			.position(|byte| *byte == first)?;
		let name = text.get(at + 1..at + 1 + close)?;
		return Some((name, at + close + 2));
	}
	// A bare name is a whole word: the byte before it is not part of one
	if !is_name_byte(first) || (at > 0 && bytes.get(at - 1).copied().is_some_and(is_name_byte)) {
		return None;
	}
	let length = bytes
		.get(at..)?
		.iter()
		.take_while(|byte| is_name_byte(**byte))
		.count();
	Some((text.get(at..at + length)?, at + length))
}

/// Where the value starting at `at` lies: inside its quotes, a whole bracketed value, a header
/// to the end of its folded lines, or a bare token.
fn value_span(text: &str, at: usize, header: bool) -> (usize, usize) {
	let bytes = text.as_bytes();
	if text
		.get(at..)
		.is_some_and(|rest| rest.starts_with(REDACTED))
	{
		return (at, at);
	}
	match bytes.get(at) {
		Some(&quote @ (b'"' | b'\'')) => {
			let mut end = at + 1;
			while let Some(&byte) = bytes.get(end) {
				if byte == b'\\' {
					end += 2;
					continue;
				}
				if byte == quote {
					break;
				}
				end += 1;
			}
			(at + 1, end.min(bytes.len()))
		}
		Some(b'{' | b'[') => (at, bracket_end(bytes, at)),
		Some(_) if header => (at, header_end(bytes, at)),
		Some(_) => {
			let end = bytes.get(at..).map_or(0, |rest| {
				rest.iter()
					.take_while(|byte| {
						!byte.is_ascii_whitespace()
							&& !matches!(byte, b'&' | b',' | b';' | b'}' | b']' | b'"' | b'\'')
					})
					.count()
			});
			(at, at + end)
		}
		None => (at, at),
	}
}

/// The end of the bracketed value opening at `at`, past its matching close, strings respected.
fn bracket_end(bytes: &[u8], at: usize) -> usize {
	let mut depth = 0_usize;
	let mut quote = None;
	let mut end = at;
	while let Some(&byte) = bytes.get(end) {
		end += 1;
		match quote {
			Some(open) if byte == b'\\' => {
				let _ = open;
				end += 1;
			}
			Some(open) if byte == open => quote = None,
			Some(_) => {}
			None => match byte {
				b'"' | b'\'' => quote = Some(byte),
				b'{' | b'[' => depth += 1,
				b'}' | b']' => {
					depth = depth.saturating_sub(1);
					if depth == 0 {
						return end;
					}
				}
				_ => {}
			},
		}
	}
	bytes.len()
}

/// The end of a header value starting at `at`: the end of its line, and of every folded line
/// after it (one that starts with a space or a tab).
fn header_end(bytes: &[u8], at: usize) -> usize {
	let mut end = at;
	loop {
		while bytes
			.get(end)
			.is_some_and(|byte| *byte != b'\r' && *byte != b'\n')
		{
			end += 1;
		}
		let mut next = end;
		if bytes.get(next) == Some(&b'\r') {
			next += 1;
		}
		if bytes.get(next) == Some(&b'\n') {
			next += 1;
		}
		if next > end && matches!(bytes.get(next), Some(b' ' | b'\t')) {
			end = next;
		} else {
			return end;
		}
	}
}

fn masked(node: &Node, path: &mut String, out: &mut Vec<String>) {
	match node {
		Node::Redacted => out.push(path.clone()),
		Node::List(items) => {
			for (at, item) in items.iter().enumerate() {
				let length = path.len();
				path.push_str(&list_segment(item, at));
				masked(item, path, out);
				path.truncate(length);
			}
		}
		Node::Map(fields) => {
			for (key, value) in fields {
				let length = path.len();
				if !path.is_empty() {
					path.push('.');
				}
				path.push_str(key);
				masked(value, path, out);
				path.truncate(length);
			}
		}
		Node::Text(text) if text.contains(REDACTED) => out.push(path.clone()),
		Node::Null | Node::Bool(_) | Node::Int(_) | Node::Text(_) => {}
	}
}

/// The path segment of a list item: by its name or id where it has one, else by position.
pub(super) fn list_segment(item: &Node, at: usize) -> String {
	match item_label(item) {
		Some((label, value)) => format!("[{label}={value}]"),
		None => format!("[{at}]"),
	}
}

/// What identifies a list item: its `name`, else its `id`.
pub(super) fn item_label(item: &Node) -> Option<(&'static str, String)> {
	let Node::Map(fields) = item else {
		return None;
	};
	for label in ["name", "id"] {
		match fields.get(label) {
			Some(Node::Text(text)) => return Some((label, text.clone())),
			Some(Node::Int(number)) => return Some((label, number.to_string())),
			_ => {}
		}
	}
	None
}
