//! A credential that cannot be printed by accident.

use std::fmt;
use std::sync::Arc;

/// What a redacted value prints as.
const REDACTED: &str = "[redacted]";

/// An API key, token or password. `Debug` and `Display` print `[redacted]`, so a secret inside a
/// config struct, an error or a log line never shows its value. [`Secret::expose`] is the only way
/// to the text, and only the HTTP layer calls it.
#[derive(Clone)]
pub struct Secret(Arc<str>);

impl Secret {
	/// Wraps `value`.
	#[must_use]
	pub fn new(value: impl Into<String>) -> Self {
		Self(Arc::from(value.into()))
	}

	/// The secret itself. Never format or log what this returns.
	#[must_use]
	pub fn expose(&self) -> &str {
		&self.0
	}

	/// `text` with every occurrence of the secret replaced. An app can echo a credential back in an
	/// error body, so the HTTP layer passes every message it keeps through this.
	#[must_use]
	pub fn scrub(&self, text: &str) -> String {
		if self.0.is_empty() {
			return text.to_owned();
		}

		text.replace(&*self.0, REDACTED)
	}
}

impl fmt::Debug for Secret {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(REDACTED)
	}
}

impl fmt::Display for Secret {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(REDACTED)
	}
}

impl From<String> for Secret {
	fn from(value: String) -> Self {
		Self::new(value)
	}
}

impl From<&str> for Secret {
	fn from(value: &str) -> Self {
		Self::new(value)
	}
}
