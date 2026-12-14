//! The ntfy tentacle: publishes a notification to a topic.
//!
//! Checked against `server/server.go`, `server/server_auth.go` and `server/types.go` in ntfy's
//! source at the tag `v2.38.4`. A message goes out in ntfy's JSON publishing form, a `POST` to
//! the server's root.
//!
//! # Neither a read nor a write
//!
//! ntfy is a notification channel, not an app octarr manages. Publishing changes nothing in the
//! media stack, and octarr has to tell its user things long before anything may act for them.
//! So a published message is neither a read nor a write: it is a
//! [`Class::Notify`](crate::http::Class::Notify) request, which needs no `WritePermit` and
//! which the audit counts apart from the writes. This tentacle is the only one that builds such
//! a request, and the HTTP client sends one for no other kind of tentacle.
//!
//! # What a message holds stays in it
//!
//! A message names what a user watches. Its text is in the request and nowhere else:
//!
//! - The audit counts a request by tentacle, class, method and outcome, and holds no text.
//! - No error holds text an ntfy server sent. ntfy sends the stored message back, and a server
//!   or a proxy can repeat a request in a refusal, so every error of this tentacle is cut down
//!   to the status and ntfy's own error number, such as 40009 for a topic it does not take.
//! - The `Debug` output of a [`Message`], an [`Action`] or a [`Topic`] holds none of their text.
//!
//! # The contract
//!
//! ntfy tells its version only to an admin, and octarr's access is one that publishes. So the
//! contract stays unknown, and the probe only asks ntfy whether it is healthy: that is what the
//! Apps page shows, and how a refused token is found before a message is due.

mod models;
#[cfg(test)]
mod tests;

use crate::contract::{Contract, Drift};
use crate::health::{Base, Health, Kind, Tentacle, TentacleId};
use crate::http::{Client, Connector, Credential, Error, Method, Request, Secret, Settings};
use crate::{BoxFuture, Instant};

pub use models::{Action, Message, Priority, Published, SequenceId, Topic};

/// How octarr proves to ntfy who it is.
#[derive(Debug, Clone)]
pub enum Auth {
	/// The server lets anyone publish to the topic.
	None,
	/// An access token, such as `tk_...`, sent as a bearer token.
	Token(Secret),
	/// A user and a password, sent as HTTP basic authentication.
	Basic {
		/// The user's name. It cannot hold a colon.
		user: String,
		/// The user's password.
		password: Secret,
	},
}

/// What can be tuned in the tentacle. Nothing yet: it keeps nothing. The type is here so that
/// every tentacle is built the same way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Options {}

/// One ntfy server.
#[derive(Debug)]
pub struct Ntfy {
	base: Base,
}

impl Ntfy {
	/// The connection settings of an ntfy server at `base_url` that takes `auth`.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] when `base_url` is not a plain HTTP or HTTPS address, or the user's
	/// name holds a colon.
	pub fn settings(base_url: &str, auth: Auth) -> Result<Settings, Error> {
		let credential = match auth {
			Auth::None => Credential::None,
			Auth::Token(token) => Credential::Bearer(token),
			Auth::Basic { user, password } => {
				// The name ends at the first colon of the pair, so one inside it would move
				// the start of the password
				if user.contains(':') {
					return Err(Error::Invalid("the user's name cannot hold a colon"));
				}

				// The password is read here to become another secret, the header's value,
				// and is never formatted anywhere else
				let pair = format!("{user}:{}", password.expose());

				Credential::Header {
					name: "authorization",
					value: Secret::new(format!("Basic {}", base64(pair.as_bytes()))),
				}
			}
		};

		Settings::new(base_url, credential)
	}

	/// The tentacle for the ntfy server the configuration calls `instance`.
	#[must_use]
	pub fn new(
		connector: &Connector,
		instance: &str,
		settings: Settings,
		_options: Options,
	) -> Self {
		Self {
			base: Base::new(connector, TentacleId::new(Kind::Ntfy, instance), settings),
		}
	}

	/// Publishes `message` to `topic` and returns what names it on the server.
	///
	/// A message is not sent twice: when this fails, ntfy may or may not have taken it, and the
	/// caller decides whether a notification that may show twice is better than one that may
	/// not show at all. A message with a sequence id is safe to send again, where the server
	/// and the apps know sequence ids: it replaces itself.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] for a message ntfy would refuse, before anything is sent, and any
	/// [`Error`] of the request. No error holds any of the message.
	pub async fn publish(
		&self,
		topic: &Topic,
		message: &Message,
		deadline: Instant,
	) -> Result<Published, Error> {
		let client = self.base.client();
		let request = Request::notify(Method::POST, "/").json(&message.wire(topic)?);

		client
			.json(request, deadline)
			.await
			.map_err(|error| quiet(client, error))
	}

	/// Asks ntfy whether it is healthy. Any success status is a yes: the answer's fields have
	/// changed between versions.
	async fn healthy(&self, deadline: Instant) -> Result<(), Error> {
		let client = self.base.client();

		client
			.send(Request::get("/v1/health"), deadline)
			.await
			.map(drop)
			.map_err(|error| quiet(client, error))
	}
}

/// `error` without any text an ntfy server sent.
///
/// ntfy answers a published message with the message, and a refusal can repeat what was sent.
/// The HTTP layer keeps the start of such an answer in the error, cut at a fixed length, so the
/// text of a message cannot be taken out of it afterwards with any certainty. Nothing of it is
/// kept instead, but ntfy's own error number, which is digits.
fn quiet(client: &Client, error: Error) -> Error {
	let quiet = match error {
		Error::Status { code, body } => Error::Status {
			code,
			body: error_number(&body).map_or_default(|number| format!("ntfy error {number}")),
		},
		Error::Decode(_) => Error::Decode("the answer was not the one ntfy gives".to_owned()),
		other => other,
	};

	client.redact(quiet)
}

/// ntfy's number for an error, from the start of the body it answered with:
/// `{"code":40009,"http":400,"error":"invalid request: topic invalid"}`.
fn error_number(body: &str) -> Option<u32> {
	let rest = body.trim_start().strip_prefix("{\"code\":")?;
	let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();

	digits.parse().ok()
}

/// `bytes` in base64, with the standard alphabet and padding (RFC 4648), as basic
/// authentication writes a user and a password.
fn base64(bytes: &[u8]) -> String {
	const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
	let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);

	for chunk in bytes.chunks(3) {
		let byte = |at: usize| chunk.get(at).copied().unwrap_or(0);
		let sextets = [
			byte(0) >> 2,
			(byte(0) & 0x03) << 4 | byte(1) >> 4,
			(byte(1) & 0x0f) << 2 | byte(2) >> 6,
			byte(2) & 0x3f,
		];

		// Three bytes make four characters, and each missing byte makes one of them padding
		for (at, sextet) in sextets.into_iter().enumerate() {
			if at <= chunk.len() {
				text.push(char::from(ALPHABET[usize::from(sextet)]));
			} else {
				text.push('=');
			}
		}
	}

	text
}

impl Tentacle for Ntfy {
	fn id(&self) -> &TentacleId {
		self.base.id()
	}

	fn health(&self) -> Health {
		self.base.health()
	}

	fn probe(&self, deadline: Instant) -> BoxFuture<'_, Health> {
		Box::pin(self.base.probe(self, deadline))
	}
}

impl Contract for Ntfy {
	fn version(&self, deadline: Instant) -> BoxFuture<'_, Result<String, Error>> {
		Box::pin(async move {
			// The request is what the probe is for here: its result shows in the health
			self.healthy(deadline).await?;

			Err(Error::Unsupported(
				"ntfy tells its version only to an admin",
			))
		})
	}

	fn check<'a>(
		&'a self,
		_version: &'a str,
		_deadline: Instant,
	) -> BoxFuture<'a, Result<Vec<Drift>, Error>> {
		// Never reached: there is no version to check a contract for
		Box::pin(async { Ok(Vec::new()) })
	}
}
