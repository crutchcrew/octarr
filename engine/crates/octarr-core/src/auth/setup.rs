//! The setup code: what proves that whoever creates the first account can read the server's log
//! (or set its environment). Without it, the first person to reach a fresh install would own it.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;

use crate::config::Secret;

/// The code `/setup` asks for.
#[derive(Debug, Clone)]
pub struct SetupCode {
	code: Secret,
	/// Whether it came from `OCTARR_SETUP_TOKEN`, so whoever set it already knows it.
	configured: bool,
}

impl SetupCode {
	/// The configured code, or a random one of 12 characters made up for this boot.
	pub fn new(configured: Option<&Secret>) -> Result<Self, getrandom::Error> {
		if let Some(code) = configured {
			return Ok(Self {
				code: code.clone(),
				configured: true,
			});
		}

		let mut random = [0_u8; 9];
		getrandom::fill(&mut random)?;

		Ok(Self {
			code: Secret::new(URL_SAFE_NO_PAD.encode(random)),
			configured: false,
		})
	}

	/// The code itself, for the one log line that tells the operator what to type.
	#[must_use]
	pub fn expose(&self) -> &str {
		self.code.expose()
	}

	#[must_use]
	pub fn is_configured(&self) -> bool {
		self.configured
	}

	/// Whether `typed` is the code, ignoring spaces around it. Compared in constant time, on
	/// hashes so the lengths are equal whatever was typed.
	#[must_use]
	pub fn matches(&self, typed: &str) -> bool {
		let expected = Sha256::digest(self.code.expose().as_bytes());
		let sent = Sha256::digest(typed.trim().as_bytes());

		bool::from(expected.as_slice().ct_eq(sent.as_slice()))
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::auth::testing::ok;

	fn code(value: &str) -> SetupCode {
		ok(SetupCode::new(Some(&Secret::new(value.to_owned()))))
	}

	#[test]
	fn uses_the_configured_code_when_there_is_one() {
		let code = code("from-the-environment");

		assert_eq!(code.expose(), "from-the-environment");
		assert!(code.is_configured());
	}

	#[test]
	fn makes_up_a_different_code_each_time_otherwise() {
		let first = ok(SetupCode::new(None));
		let second = ok(SetupCode::new(None));

		assert_eq!(first.expose().len(), 12);
		assert!(
			first
				.expose()
				.bytes()
				.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
		);
		assert_ne!(first.expose(), second.expose());
		assert!(!first.is_configured());
	}

	#[test]
	fn matches_only_the_same_code_ignoring_spaces_around_what_was_typed() {
		let code = code("abc-123");

		assert!(code.matches(" abc-123\n"));
		assert!(!code.matches("abc-124"));
		assert!(!code.matches(""));
	}

	#[test]
	fn never_prints_the_code_in_a_debug_line() {
		let printed = format!("{:?}", code("abc-123"));

		assert!(!printed.contains("abc-123"), "{printed}");
	}
}
