//! One-tap answers: a link a notification's button opens, which answers one decision with one
//! choice that destroys nothing.
//!
//! A link carries `v1.<decision>.<choice>.<nonce>.<mac>`. The MAC is HMAC-SHA256 under the key in
//! `action_settings`, over the decision, the choice and the nonce, so a link answers only what it
//! was made for. The decision keeps the SHA-256 of the nonce and forgets it once answered, so a
//! link works once.

use std::fmt::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;

const VERSION: &str = "v1";

/// SHA-256's block size.
const BLOCK: usize = 64;

/// HMAC-SHA256 of `message` under `key`.
fn hmac(key: &[u8], message: &[u8]) -> [u8; 32] {
	let mut block = [0_u8; BLOCK];

	if key.len() > BLOCK {
		block[..32].copy_from_slice(&Sha256::digest(key));
	} else {
		block[..key.len()].copy_from_slice(key);
	}

	let inner_pad: Vec<u8> = block.iter().map(|byte| byte ^ 0x36).collect();
	let outer_pad: Vec<u8> = block.iter().map(|byte| byte ^ 0x5c).collect();
	let inner = Sha256::new()
		.chain_update(&inner_pad)
		.chain_update(message)
		.finalize();

	Sha256::new()
		.chain_update(&outer_pad)
		.chain_update(inner)
		.finalize()
		.into()
}

/// The SHA-256 of a nonce, in hex, as the decision keeps it.
#[must_use]
pub(super) fn nonce_hash(nonce: &[u8]) -> String {
	Sha256::digest(nonce)
		.iter()
		.fold(String::with_capacity(64), |mut hex, byte| {
			// Writing to a String cannot fail
			let _ = write!(hex, "{byte:02x}");
			hex
		})
}

fn signed(decision: &str, choice: &str, nonce: &[u8]) -> Vec<u8> {
	let mut message = Vec::with_capacity(decision.len() + choice.len() + nonce.len() + 16);
	message.extend_from_slice(b"octarr-one-tap\0");
	message.extend_from_slice(decision.as_bytes());
	message.push(0);
	message.extend_from_slice(choice.as_bytes());
	message.push(0);
	message.extend_from_slice(nonce);
	message
}

/// The token that answers `decision` with `choice`.
#[must_use]
pub(super) fn token(key: &str, decision: &str, choice: &str, nonce: &[u8]) -> String {
	let mac = hmac(key.as_bytes(), &signed(decision, choice, nonce));

	format!(
		"{VERSION}.{decision}.{choice}.{}.{}",
		URL_SAFE_NO_PAD.encode(nonce),
		URL_SAFE_NO_PAD.encode(mac)
	)
}

/// What a token that checks out answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Opened {
	pub(super) decision: String,
	pub(super) choice: String,
	/// The SHA-256 of its nonce, to compare with what the decision kept.
	pub(super) nonce_hash: String,
}

/// The decision and choice `token` answers, when its MAC is right under `key`.
#[must_use]
pub(super) fn open(key: &str, token: &str) -> Option<Opened> {
	let mut parts = token.trim().split('.');
	let (Some(VERSION), Some(decision), Some(choice), Some(nonce), Some(mac), None) = (
		parts.next(),
		parts.next(),
		parts.next(),
		parts.next(),
		parts.next(),
		parts.next(),
	) else {
		return None;
	};
	let nonce = URL_SAFE_NO_PAD.decode(nonce).ok()?;
	let mac = URL_SAFE_NO_PAD.decode(mac).ok()?;
	let expected = hmac(key.as_bytes(), &signed(decision, choice, &nonce));

	bool::from(expected.ct_eq(mac.as_slice())).then(|| Opened {
		decision: decision.to_owned(),
		choice: choice.to_owned(),
		nonce_hash: nonce_hash(&nonce),
	})
}

/// Whether two hashes are the same, in constant time.
#[must_use]
pub(super) fn same(left: &str, right: &str) -> bool {
	bool::from(left.as_bytes().ct_eq(right.as_bytes()))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn hmac_matches_the_rfc_4231_vector() {
		// Test case 2 of RFC 4231
		let mac = hmac(b"Jefe", b"what do ya want for nothing?");
		let hex = mac.iter().fold(String::new(), |mut hex, byte| {
			let _ = write!(hex, "{byte:02x}");
			hex
		});

		assert_eq!(
			hex,
			"5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
		);
	}

	#[test]
	fn a_token_opens_under_its_key_only_and_names_what_it_was_made_for() {
		let made = token("key", "decision-1", "approve", b"nonce");
		let opened = open("key", &made);

		assert_eq!(
			opened,
			Some(Opened {
				decision: "decision-1".to_owned(),
				choice: "approve".to_owned(),
				nonce_hash: nonce_hash(b"nonce"),
			})
		);
		assert_eq!(open("another key", &made), None);
		// Another choice under the same MAC is refused
		assert_eq!(open("key", &made.replace(".approve.", ".deny.")), None);
		assert_eq!(open("key", "v1.a.b"), None);
		assert_eq!(open("key", &format!("{made}.more")), None);
	}
}
