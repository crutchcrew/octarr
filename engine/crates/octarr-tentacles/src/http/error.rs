//! The one error every tentacle returns.

use std::error::Error as StdError;
use std::fmt;
use std::io;

use serde::Serialize;

use crate::Instant;

/// Why a call to an app failed.
///
/// The first six say what the app or the network did. The last three say that octarr did not send
/// the request at all. No variant holds a URL or a credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
	/// The caller's deadline passed before the whole response arrived.
	Timeout,
	/// The connection broke after it was made: reset, closed early, or cut inside the body.
	Reset(String),
	/// No connection could be made: refused, no route, DNS, or the TLS handshake.
	Connect(String),
	/// The app refused the credential (401 or 403). The breaker opens at once on this.
	Auth {
		/// The status the app answered with.
		code: u16,
	},
	/// The app answered with another status that is not a success.
	Status {
		/// The status the app answered with.
		code: u16,
		/// The start of the response body, with any credential scrubbed out.
		body: String,
	},
	/// The response could not be used: not valid HTTP, larger than the size cap, or not the JSON
	/// the tentacle expected.
	Decode(String),
	/// The breaker is open, so the request was not sent.
	BreakerOpen {
		/// When the breaker lets the next request through.
		retry_at: Instant,
	},
	/// The caller's [`gate`](super::gate) let no more requests go out just now, so this one was not
	/// sent.
	Throttled {
		/// When the gate lets the next request through.
		retry_at: Instant,
	},
	/// The app cannot do this, so the request was not sent. Callers ask for capabilities first and
	/// offer only what the app can do.
	Unsupported(&'static str),
	/// The input was refused before anything was sent, because sending it would be wrong or
	/// unsafe.
	Invalid(&'static str),
}

/// An [`Error`] without its details: what a counter or a health snapshot keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorClass {
	/// [`Error::Timeout`]
	Timeout,
	/// [`Error::Reset`]
	Reset,
	/// [`Error::Connect`]
	Connect,
	/// [`Error::Auth`]
	Auth,
	/// [`Error::Status`]
	Status,
	/// [`Error::Decode`]
	Decode,
	/// [`Error::BreakerOpen`]
	BreakerOpen,
	/// [`Error::Throttled`]
	Throttled,
	/// [`Error::Unsupported`]
	Unsupported,
	/// [`Error::Invalid`]
	Invalid,
}

impl Error {
	/// The class of this error.
	#[must_use]
	pub const fn class(&self) -> ErrorClass {
		match self {
			Self::Timeout => ErrorClass::Timeout,
			Self::Reset(_) => ErrorClass::Reset,
			Self::Connect(_) => ErrorClass::Connect,
			Self::Auth { .. } => ErrorClass::Auth,
			Self::Status { .. } => ErrorClass::Status,
			Self::Decode(_) => ErrorClass::Decode,
			Self::BreakerOpen { .. } => ErrorClass::BreakerOpen,
			Self::Throttled { .. } => ErrorClass::Throttled,
			Self::Unsupported(_) => ErrorClass::Unsupported,
			Self::Invalid(_) => ErrorClass::Invalid,
		}
	}

	/// Whether the app answered: the failure is in what it said, not in reaching it.
	#[must_use]
	pub const fn answered(&self) -> bool {
		matches!(
			self,
			Self::Auth { .. } | Self::Status { .. } | Self::Decode(_)
		)
	}

	/// Maps a failure of the HTTP client onto this enum.
	///
	/// reqwest reports one error type with flags and a chain of causes. The order below matters:
	/// a timeout or a failed connect is named by its flag, everything else by the first cause that
	/// tells what happened. What is left is a connection that stopped working, so it is a reset.
	pub(super) fn from_transport(error: reqwest::Error) -> Self {
		// The URL can hold a credential in its query, so it never reaches a message
		let error = error.without_url();
		let detail = chain(&error);

		if error.is_timeout() {
			return Self::Timeout;
		}

		if error.is_connect() {
			return Self::Connect(detail);
		}

		if error.is_builder() {
			return Self::Invalid("the request could not be built");
		}

		let mut source = error.source();

		while let Some(cause) = source {
			if let Some(io) = cause.downcast_ref::<io::Error>() {
				return match io.kind() {
					io::ErrorKind::TimedOut => Self::Timeout,
					io::ErrorKind::ConnectionRefused
					| io::ErrorKind::HostUnreachable
					| io::ErrorKind::NetworkUnreachable
					| io::ErrorKind::AddrNotAvailable => Self::Connect(detail),
					_ => Self::Reset(detail),
				};
			}

			if let Some(http) = cause.downcast_ref::<hyper::Error>() {
				if http.is_timeout() {
					return Self::Timeout;
				}

				// A reply that is not HTTP at all, or that breaks the protocol
				if http.is_parse() {
					return Self::Decode(detail);
				}

				if http.is_incomplete_message() || http.is_canceled() || http.is_closed() {
					return Self::Reset(detail);
				}
			}

			source = cause.source();
		}

		if error.is_decode() {
			return Self::Decode(detail);
		}

		Self::Reset(detail)
	}
}

/// The causes of `error`, innermost last, joined into one line.
fn chain(error: &dyn StdError) -> String {
	let mut parts = vec![error.to_string()];
	let mut source = error.source();

	while let Some(cause) = source {
		let text = cause.to_string();

		if parts.last() != Some(&text) {
			parts.push(text);
		}

		source = cause.source();
	}

	parts.join(": ")
}

impl fmt::Display for Error {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Timeout => f.write_str("the deadline passed"),
			Self::Reset(detail) => write!(f, "the connection broke: {detail}"),
			Self::Connect(detail) => write!(f, "could not connect: {detail}"),
			Self::Auth { code } => write!(f, "the app refused the credential (status {code})"),
			Self::Status { code, body } if body.is_empty() => {
				write!(f, "the app answered with status {code}")
			}
			Self::Status { code, body } => write!(f, "the app answered with status {code}: {body}"),
			Self::Decode(detail) => write!(f, "the response could not be used: {detail}"),
			Self::BreakerOpen { .. } => f.write_str("the breaker is open, nothing was sent"),
			Self::Throttled { .. } => {
				f.write_str("the caller's limit was reached, nothing was sent")
			}
			Self::Unsupported(what) => write!(f, "the app cannot do this: {what}"),
			Self::Invalid(why) => write!(f, "refused before sending: {why}"),
		}
	}
}

impl StdError for Error {}
