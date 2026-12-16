//! What octarr sends to ntfy and what ntfy answers.
//!
//! Checked against `publishMessage` in `server/types.go`, `transformBodyJSON` in
//! `server/server.go`, `action/action.go` and `model/model.go` in ntfy's source at the tag
//! `v2.38.4`.
//!
//! A message carries the titles of what a user watches. Nothing here prints one: the `Debug`
//! output of a [`Message`], an [`Action`] or a [`Topic`] says what kind of thing it is and not
//! what it holds.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};

use crate::http::{Error, Method};
use crate::time::{Timestamp, from_unix_seconds};

/// The most action buttons ntfy takes on one message. `actionsMax` in ntfy's source.
const MAX_ACTIONS: usize = 3;

/// The longest topic name or sequence id ntfy takes.
const MAX_NAME: usize = 64;

/// What a private value prints as.
const REDACTED: &str = "[redacted]";

/// Whether `name` is one ntfy takes for a topic or a sequence id: 1 to 64 letters, digits,
/// dashes and underscores. `topicRegex` in ntfy's source, which the sequence id shares.
fn is_name(name: &str) -> bool {
	(1..=MAX_NAME).contains(&name.len())
		&& name
			.bytes()
			.all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// The topic a message is published to.
///
/// On a server that lets anyone publish and subscribe, the name of a topic is all that keeps
/// its messages from a stranger. So it prints as `[redacted]`.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Topic(String);

impl Topic {
	/// The topic called `name`.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] when ntfy would not take the name: it is 1 to 64 letters, digits,
	/// dashes and underscores.
	pub fn new(name: &str) -> Result<Self, Error> {
		if is_name(name) {
			Ok(Self(name.to_owned()))
		} else {
			Err(Error::Invalid("the topic is not a name ntfy takes"))
		}
	}
}

impl fmt::Debug for Topic {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "Topic({REDACTED})")
	}
}

/// What ties the messages about one thing together. A message published with the sequence id
/// of an earlier one replaces it on the devices that show it, since ntfy 2.16. Older servers
/// and apps show it as a message of its own.
///
/// It is either a name octarr picks, such as one per download, or the id ntfy gave the first
/// message: [`Published::sequence_id`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SequenceId(String);

impl SequenceId {
	/// The sequence id `id`.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] when ntfy would not take the id: it is 1 to 64 letters, digits,
	/// dashes and underscores.
	pub fn new(id: &str) -> Result<Self, Error> {
		if is_name(id) {
			Ok(Self(id.to_owned()))
		} else {
			Err(Error::Invalid("the sequence id is not one ntfy takes"))
		}
	}

	/// The id as text.
	#[must_use]
	pub fn as_str(&self) -> &str {
		&self.0
	}
}

/// How urgent a message is. ntfy numbers the levels 1 to 5, and the apps make more noise the
/// higher it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub enum Priority {
	/// No sound, and hidden until the user looks.
	Min,
	/// No sound.
	Low,
	/// The usual sound.
	#[default]
	Default,
	/// A long sound.
	High,
	/// A long sound that can break through "do not disturb".
	Max,
}

impl Priority {
	/// The number ntfy gives the level, from 1 to 5.
	#[must_use]
	pub const fn level(self) -> u8 {
		match self {
			Self::Min => 1,
			Self::Low => 2,
			Self::Default => 3,
			Self::High => 4,
			Self::Max => 5,
		}
	}
}

/// A button under a message. ntfy takes up to three.
///
/// ntfy has two more kinds, one that sends an Android broadcast and one that copies a text,
/// which octarr has no use for.
#[derive(Clone, PartialEq, Eq)]
pub enum Action {
	/// Opens a page or an app. `view` in the API.
	View {
		/// What the button says.
		label: String,
		/// What it opens.
		url: String,
		/// Whether the message goes away once the button is tapped.
		clear: bool,
	},
	/// Makes the device that shows the message send a request. `http` in the API.
	Http {
		/// What the button says.
		label: String,
		/// Where the request goes.
		url: String,
		/// The request's method. ntfy sends a `POST` unless told otherwise.
		method: Method,
		/// The request's headers. A header that carries a credential is stored by the ntfy
		/// server and by every device that gets the message.
		headers: BTreeMap<String, String>,
		/// The request's body. Not with `GET` or `HEAD`.
		body: Option<String>,
		/// Whether the message goes away once the request succeeded.
		clear: bool,
	},
}

impl Action {
	/// A button that says `label` and opens `url`.
	#[must_use]
	pub fn view(label: &str, url: &str) -> Self {
		Self::View {
			label: label.to_owned(),
			url: url.to_owned(),
			clear: false,
		}
	}

	/// A button that says `label` and makes the device send a `POST` to `url`.
	#[must_use]
	pub fn post(label: &str, url: &str) -> Self {
		Self::Http {
			label: label.to_owned(),
			url: url.to_owned(),
			method: Method::POST,
			headers: BTreeMap::new(),
			body: None,
			clear: false,
		}
	}

	/// The action as ntfy reads it, or why ntfy would refuse it.
	fn wire(&self) -> Result<Value, Error> {
		let (label, url) = match self {
			Self::View { label, url, .. } | Self::Http { label, url, .. } => (label, url),
		};

		if label.is_empty() {
			return Err(Error::Invalid("an action button needs a label"));
		}

		if url.is_empty() {
			return Err(Error::Invalid("an action button needs a URL"));
		}

		match self {
			Self::View { clear, .. } => Ok(json!({
				"action": "view",
				"label": label,
				"url": url,
				"clear": clear,
			})),
			Self::Http {
				method,
				headers,
				body,
				clear,
				..
			} => {
				if body.is_some() && matches!(*method, Method::GET | Method::HEAD) {
					return Err(Error::Invalid(
						"an action button cannot send a body with GET or HEAD",
					));
				}

				let mut action = json!({
					"action": "http",
					"label": label,
					"url": url,
					"method": method.as_str(),
					"clear": clear,
				});

				if !headers.is_empty() {
					action["headers"] = json!(headers);
				}

				if let Some(body) = body {
					action["body"] = json!(body);
				}

				Ok(action)
			}
		}
	}
}

/// Prints the kind of button and nothing it holds: a label names what the message is about,
/// and a URL or a header can carry a credential.
impl fmt::Debug for Action {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::View { .. } => write!(f, "View({REDACTED})"),
			Self::Http { .. } => write!(f, "Http({REDACTED})"),
		}
	}
}

/// One notification.
///
/// ntfy keeps a body up to 4096 bytes as text, by default, and treats a longer one as a file to
/// attach. So a caller keeps a body short.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Message {
	/// The line in bold above the body.
	pub title: Option<String>,
	/// The text. ntfy writes `triggered` in place of an empty one.
	pub body: String,
	/// How urgent it is.
	pub priority: Priority,
	/// Short words under the title. One that names an emoji, such as `warning`, shows as it.
	/// ntfy splits a tag at a comma.
	pub tags: Vec<String>,
	/// What opens when the notification is tapped.
	pub click: Option<String>,
	/// The buttons under it, three at most.
	pub actions: Vec<Action>,
	/// The earlier message this one replaces, or the name later ones will replace this one by.
	pub sequence_id: Option<SequenceId>,
}

impl Message {
	/// A message that says `body`, with the default priority and nothing else.
	#[must_use]
	pub fn new(body: &str) -> Self {
		Self {
			body: body.to_owned(),
			..Self::default()
		}
	}

	/// The message as ntfy's JSON publishing form for `topic`, or why ntfy would refuse it.
	/// Empty parts are left out: ntfy reads a missing field as its default.
	pub(super) fn wire(&self, topic: &Topic) -> Result<Value, Error> {
		if self.actions.len() > MAX_ACTIONS {
			return Err(Error::Invalid("ntfy takes three action buttons at most"));
		}

		let mut form = Map::new();
		form.insert("topic".to_owned(), json!(topic.0));
		form.insert("message".to_owned(), json!(self.body));

		if let Some(title) = self.title.as_deref().filter(|title| !title.is_empty()) {
			form.insert("title".to_owned(), json!(title));
		}

		if self.priority != Priority::Default {
			form.insert("priority".to_owned(), json!(self.priority.level()));
		}

		if !self.tags.is_empty() {
			form.insert("tags".to_owned(), json!(self.tags));
		}

		if let Some(click) = self.click.as_deref().filter(|click| !click.is_empty()) {
			form.insert("click".to_owned(), json!(click));
		}

		if !self.actions.is_empty() {
			let actions: Result<Vec<Value>, Error> =
				self.actions.iter().map(Action::wire).collect();
			form.insert("actions".to_owned(), Value::Array(actions?));
		}

		if let Some(sequence_id) = &self.sequence_id {
			form.insert("sequence_id".to_owned(), json!(sequence_id.0));
		}

		Ok(Value::Object(form))
	}
}

/// Prints the shape of the message and none of its text.
impl fmt::Debug for Message {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Message")
			.field("title", &self.title.as_ref().map(|_| REDACTED))
			.field("body", &REDACTED)
			.field("priority", &self.priority)
			.field("tags", &self.tags.len())
			.field("click", &self.click.as_ref().map(|_| REDACTED))
			.field("actions", &self.actions)
			.field("sequence_id", &self.sequence_id)
			.finish()
	}
}

/// What ntfy answers to its health check. `apiHealthResponse` in ntfy's source: versions differ
/// in what else they send, and every one sends `healthy`.
#[derive(Debug, Deserialize)]
pub(super) struct Healthy {
	/// Read to be there and to be a yes or a no, which is what tells ntfy's answer from another
	/// app's. A node that is not healthy says so with a 503, so the value itself adds nothing.
	#[serde(rename = "healthy")]
	_healthy: bool,
}

/// What ntfy answers to a published message: the message as it stored it. `Message` in ntfy's
/// source. Only what names the message is kept. Its text, which ntfy sends back too, is not.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Published {
	/// ntfy's id of the message.
	pub id: String,
	/// The sequence id, when it is not the message's own id. ntfy leaves it out otherwise.
	#[serde(default, rename = "sequence_id")]
	pub sequence: Option<String>,
	/// When ntfy took the message.
	#[serde(default, deserialize_with = "unix")]
	pub time: Option<Timestamp>,
	/// Until when ntfy keeps it for devices that were away.
	#[serde(default, deserialize_with = "unix")]
	pub expires: Option<Timestamp>,
}

impl Published {
	/// The sequence id a later message names to replace this one: the one it was published
	/// with, or its own id.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] when ntfy answered with an id it would not take back.
	pub fn sequence_id(&self) -> Result<SequenceId, Error> {
		SequenceId::new(self.sequence.as_deref().unwrap_or(&self.id))
	}
}

/// Reads a time ntfy writes as Unix seconds, or `None` for anything else.
fn unix<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Timestamp>, D::Error> {
	let seconds = Option::<Value>::deserialize(deserializer)?
		.as_ref()
		.and_then(Value::as_i64);

	Ok(seconds.and_then(from_unix_seconds))
}
