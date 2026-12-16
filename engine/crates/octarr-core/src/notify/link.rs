//! Where a notification points: pages under octarr's public address, and the signed links a
//! one-tap button calls.
//!
//! A one-tap link is the only thing in a notification that acts. It holds no session, no API key
//! and nothing configured: a random nonce, when it was made, when it expires, the choice it
//! answers and an HMAC-SHA256 of those and of the decision, under a key only the engine holds.
//! ntfy and every phone that shows the message see the link, so the link alone must be worth no
//! more than the one answer it gives, for one decision, for a bounded time. Using it once is the
//! page's to enforce, by the nonce [`verify`] hands back.
//!
//! # A clock set back
//!
//! A link is checked against the engine's clock. A clock set back would keep a link alive past
//! its time, so a link is also refused while the clock reads earlier than its making, less a
//! few minutes of slack. Set back by `r`, a link made at `t` with lifetime `l` works no later
//! than `t + l + r` and only while `r` is under `l` plus the slack: twice its lifetime at most.
//! The single use the page records is what holds whatever the clock does.

use std::collections::BTreeSet;
use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;
use url::Url;

use super::NotifyError;
use super::event::OneTap;
use crate::auth::canonical::is_canonical;
use crate::config::Secret;

/// The page that lists the open decisions. One decision is `/decisions/<id>`.
pub const DECISIONS_PAGE: &str = "/decisions";

/// The page under the decisions where the owner, signed in, confirms an answer a link names.
pub const ANSWER_PAGE: &str = "/decisions/one-tap";

/// Random bytes in a link, so no two links are alike and each can be spent once.
pub const NONCE_BYTES: usize = 16;

/// The shortest a link may live, in seconds.
pub const TAP_LIFETIME_MIN: i64 = 5 * 60;

/// The longest a link may live, in seconds: thirty days.
pub const TAP_LIFETIME_MAX: i64 = 30 * 24 * 60 * 60;

/// How far the clock may read before a link's making and still take it, in seconds.
pub const CLOCK_SLACK: i64 = 5 * 60;

/// The fewest different byte values a key may have. Random keys have about 30 of 32.
const KEY_DISTINCT_MIN: usize = 8;

/// The shortest secret a key is derived from, in bytes.
pub const DERIVE_SECRET_MIN: usize = 32;

/// Bytes of the HMAC kept in a link: all of SHA-256.
const MAC_BYTES: usize = 32;

/// SHA-256 works on 64-byte blocks, which is what HMAC pads its key to.
const BLOCK: usize = 64;

/// Separates what a link signs from anything else the same key might ever sign.
const PURPOSE: &[u8] = b"octarr one-tap v2\0";

/// The longest id a decision or a choice can have.
const ID_MAX: usize = 64;

/// The bytes before the choice in a token: nonce, made at, expires at, choice length.
const HEAD: usize = NONCE_BYTES + 8 + 8 + 1;

/// octarr's address as people open it, such as `https://octarr.example` or
/// `https://example.net/octarr`, without a trailing slash. It prints as `BaseUrl(..)`.
#[derive(Clone, PartialEq, Eq)]
pub struct BaseUrl {
	text: String,
	url: Url,
}

impl BaseUrl {
	/// The base under which notification links point.
	///
	/// # Errors
	///
	/// [`NotifyError::Invalid`] unless `value` is an absolute `http://` or `https://` address
	/// with a host and no credentials, query or fragment, and with a path written the one way
	/// the router reads it: a link would otherwise send a phone somewhere else, or carry a
	/// password in every message.
	pub fn parse(value: &str) -> Result<Self, NotifyError> {
		let url =
			Url::parse(value).map_err(|_| NotifyError::Invalid("the base URL is not a URL"))?;

		if !matches!(url.scheme(), "http" | "https") {
			return Err(NotifyError::Invalid(
				"the base URL must be http:// or https://",
			));
		}

		if url.host_str().is_none_or(str::is_empty) {
			return Err(NotifyError::Invalid("the base URL needs a host"));
		}

		if !url.username().is_empty() || url.password().is_some() {
			return Err(NotifyError::Invalid(
				"the base URL cannot carry credentials",
			));
		}

		if url.query().is_some() || url.fragment().is_some() {
			return Err(NotifyError::Invalid(
				"the base URL cannot carry a query or a fragment",
			));
		}

		if !is_canonical(url.path()) {
			return Err(NotifyError::Invalid("the base URL's path is not canonical"));
		}

		Ok(Self {
			text: url.as_str().trim_end_matches('/').to_owned(),
			url,
		})
	}

	/// The base as text.
	#[must_use]
	pub fn as_str(&self) -> &str {
		&self.text
	}

	/// The base's own path, without a trailing slash: empty at the root.
	fn path(&self) -> &str {
		self.url.path().trim_end_matches('/')
	}

	/// The address of `path` under the base. A path that is not canonical, holds what a URL
	/// would read as something else, or resolves anywhere but beneath the base points at the
	/// home page instead.
	#[must_use]
	pub fn page(&self, path: &str) -> String {
		self.beneath(path)
			.unwrap_or_else(|| format!("{}/", self.text))
	}

	/// `path` joined to the base, if it stays strictly beneath it.
	fn beneath(&self, path: &str) -> Option<String> {
		let (route, query) = match path.find(['?', '#']) {
			Some(at) => path.split_at(at),
			None => (path, ""),
		};

		if !is_canonical(route) || query.starts_with('#') || query.contains('#') {
			return None;
		}

		if query.bytes().any(|byte| {
			!byte.is_ascii_graphic() || matches!(byte, b'"' | b'<' | b'>' | b'\\' | b'`')
		}) {
			return None;
		}

		let joined = format!("{}{path}", self.text);
		let resolved = Url::parse(&joined).ok()?;
		let base = self.path();
		let inside = resolved.path() == base || resolved.path().starts_with(&format!("{base}/"));

		(resolved.scheme() == self.url.scheme()
			&& resolved.host_str() == self.url.host_str()
			&& resolved.port_or_known_default() == self.url.port_or_known_default()
			&& resolved.username().is_empty()
			&& resolved.password().is_none()
			&& inside)
			.then_some(joined)
	}

	/// The list of open decisions.
	#[must_use]
	pub fn decisions(&self) -> String {
		self.page(DECISIONS_PAGE)
	}

	/// The page of one decision, or the list when `decision` is no id.
	#[must_use]
	pub fn decision(&self, decision: &str) -> String {
		if is_id(decision) {
			self.page(&format!("{DECISIONS_PAGE}/{decision}"))
		} else {
			self.decisions()
		}
	}

	/// The page that confirms the answer `token` names ([`ANSWER_PAGE`]).
	pub(super) fn answer(&self, token: &str) -> Option<String> {
		is_page_token(token)
			.then(|| self.beneath(&format!("{ANSWER_PAGE}?token={token}")))
			.flatten()
	}

	/// The address a one-tap button calls for `token`.
	pub(super) fn tap(&self, decision: &str, token: &str) -> Option<String> {
		self.beneath(&format!("{DECISIONS_PAGE}/{decision}/tap/{token}"))
	}
}

/// Prints none of the address: it can name a private host.
impl fmt::Debug for BaseUrl {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("BaseUrl(..)")
	}
}

/// Whether `id` can name a decision or a choice in a path: 1 to 64 ASCII letters, digits,
/// dashes and underscores.
#[must_use]
pub fn is_id(id: &str) -> bool {
	(1..=ID_MAX).contains(&id.len())
		&& id
			.bytes()
			.all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// The key one-tap links are signed with. It never leaves the engine and prints as `***`.
#[derive(Clone)]
pub struct TapKey([u8; 32]);

impl TapKey {
	/// A key from 32 bytes the caller drew at random.
	///
	/// # Errors
	///
	/// [`NotifyError::Invalid`] for bytes that cannot have been drawn at random: all zero, or
	/// fewer than 8 different values.
	pub fn new(bytes: [u8; 32]) -> Result<Self, NotifyError> {
		let distinct: BTreeSet<u8> = bytes.iter().copied().collect();

		if distinct.len() < KEY_DISTINCT_MIN {
			return Err(NotifyError::Invalid("a one-tap key must be random bytes"));
		}

		Ok(Self(bytes))
	}

	/// A key drawn from the system's random source.
	///
	/// # Errors
	///
	/// [`NotifyError::Random`] when the system has no randomness to give.
	pub fn generate() -> Result<Self, NotifyError> {
		let mut bytes = [0_u8; 32];
		getrandom::fill(&mut bytes).map_err(|_| NotifyError::Random)?;

		Self::new(bytes).map_err(|_| NotifyError::Random)
	}

	/// A key the engine derives out of a secret it already keeps, under a label of its own so
	/// the derived key is good for nothing else.
	///
	/// # Errors
	///
	/// [`NotifyError::Invalid`] for a secret under 32 bytes or with fewer than 8 different
	/// characters: a key is only as strong as what it comes from.
	pub fn derive(secret: &Secret) -> Result<Self, NotifyError> {
		let value = secret.expose().as_bytes();
		let distinct: BTreeSet<u8> = value.iter().copied().collect();

		if value.len() < DERIVE_SECRET_MIN || distinct.len() < KEY_DISTINCT_MIN {
			return Err(NotifyError::Invalid(
				"a one-tap key needs a secret of 32 bytes or more",
			));
		}

		let mut hash = Sha256::new();
		hash.update(b"octarr one-tap key\0");
		hash.update(value);

		Self::new(hash.finalize().into())
	}
}

impl fmt::Debug for TapKey {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("TapKey(***)")
	}
}

/// HMAC-SHA256 of the concatenation of `parts` under `key` (RFC 2104).
pub(super) fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
	let mut block = [0_u8; BLOCK];

	if key.len() > BLOCK {
		block[..32].copy_from_slice(&Sha256::digest(key));
	} else {
		block[..key.len()].copy_from_slice(key);
	}

	let mut inner = Sha256::new();
	inner.update(block.map(|byte| byte ^ 0x36));

	for part in parts {
		inner.update(part);
	}

	let mut outer = Sha256::new();
	outer.update(block.map(|byte| byte ^ 0x5c));
	outer.update(inner.finalize());

	outer.finalize().into()
}

/// Whether `token` has the shape of a token an answer page takes: 1 to 512 letters, digits,
/// dots, dashes and underscores, which no URL reads as anything but the query's value.
#[must_use]
pub(super) fn is_page_token(token: &str) -> bool {
	(1..=512).contains(&token.len())
		&& token
			.bytes()
			.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

/// The MAC of one link.
fn mac(key: &TapKey, decision: &str, head: &[u8], choice: &str) -> [u8; 32] {
	let decision_len = [u8::try_from(decision.len()).unwrap_or(u8::MAX)];

	hmac(
		&key.0,
		&[
			PURPOSE,
			&decision_len,
			decision.as_bytes(),
			head,
			choice.as_bytes(),
		],
	)
}

/// The token of a link that gives the answer `tap` from `issued_at` to `expires_at` (Unix
/// seconds), made with `nonce`. Only a [`OneTap`] opens the way here, so no token exists for an
/// answer a button may not give.
pub(super) fn sign(
	key: &TapKey,
	tap: OneTap<'_>,
	issued_at: i64,
	expires_at: i64,
	nonce: [u8; NONCE_BYTES],
) -> Result<String, NotifyError> {
	let decision = tap.decision().id();
	let choice = tap.choice().id();

	if !is_id(decision) || !is_id(choice) {
		return Err(NotifyError::Invalid(
			"a decision or a choice id is not one a link takes",
		));
	}

	if !(TAP_LIFETIME_MIN..=TAP_LIFETIME_MAX).contains(&(expires_at - issued_at)) {
		return Err(NotifyError::Invalid(
			"a one-tap link lives 5 minutes to 30 days",
		));
	}

	let mut raw = Vec::with_capacity(HEAD + choice.len() + MAC_BYTES);
	raw.extend_from_slice(&nonce);
	raw.extend_from_slice(&issued_at.to_be_bytes());
	raw.extend_from_slice(&expires_at.to_be_bytes());
	raw.push(u8::try_from(choice.len()).unwrap_or(u8::MAX));
	let mac = mac(key, decision, &raw, choice);
	raw.extend_from_slice(choice.as_bytes());
	raw.extend_from_slice(&mac);

	Ok(URL_SAFE_NO_PAD.encode(raw))
}

/// A fresh nonce.
pub(super) fn nonce() -> Result<[u8; NONCE_BYTES], NotifyError> {
	let mut nonce = [0_u8; NONCE_BYTES];
	getrandom::fill(&mut nonce).map_err(|_| NotifyError::Random)?;

	Ok(nonce)
}

/// What a valid link answers. It prints none of its fields.
#[derive(Clone, PartialEq, Eq)]
pub struct Tap {
	/// The choice it picks.
	pub choice: String,
	/// What makes the link single: the page records it and refuses it the second time.
	pub nonce: [u8; NONCE_BYTES],
	/// When the link was made, in Unix seconds.
	pub issued_at: i64,
	/// When the link stops working, in Unix seconds.
	pub expires_at: i64,
}

impl fmt::Debug for Tap {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("Tap(..)")
	}
}

/// Why a link is refused. None of them says which part was wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TapError {
	/// The token is not one octarr made for this decision with this key.
	Forged,
	/// The token was made, and its time is up.
	Expired,
	/// The clock reads earlier than the token's making: it was set back.
	NotYetValid,
}

impl fmt::Display for TapError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Forged => f.write_str("the one-tap link is not valid"),
			Self::Expired => f.write_str("the one-tap link has expired"),
			Self::NotYetValid => f.write_str("the one-tap link is not valid yet"),
		}
	}
}

impl std::error::Error for TapError {}

/// Checks `token` against `decision` at `now` (Unix seconds).
///
/// # Errors
///
/// [`TapError::Forged`] for a token that is malformed, signed for another decision or with
/// another key, changed in any byte, or that claims a lifetime no link has;
/// [`TapError::NotYetValid`] while the clock reads earlier than its making, less the slack;
/// [`TapError::Expired`] for a genuine one past its time.
pub fn verify(key: &TapKey, decision: &str, token: &str, now: i64) -> Result<Tap, TapError> {
	let raw = URL_SAFE_NO_PAD
		.decode(token)
		.map_err(|_| TapError::Forged)?;
	let choice_len = usize::from(*raw.get(HEAD - 1).ok_or(TapError::Forged)?);

	if raw.len() != HEAD + choice_len + MAC_BYTES || !is_id(decision) {
		return Err(TapError::Forged);
	}

	let (head, rest) = raw.split_at(HEAD);
	let (choice, given) = rest.split_at(choice_len);
	let choice = std::str::from_utf8(choice).map_err(|_| TapError::Forged)?;

	if !is_id(choice) {
		return Err(TapError::Forged);
	}

	let expected = mac(key, decision, head, choice);

	if !bool::from(expected.ct_eq(given)) {
		return Err(TapError::Forged);
	}

	let nonce: [u8; NONCE_BYTES] = head[..NONCE_BYTES]
		.try_into()
		.map_err(|_| TapError::Forged)?;
	let issued_at = i64::from_be_bytes(
		head[NONCE_BYTES..NONCE_BYTES + 8]
			.try_into()
			.map_err(|_| TapError::Forged)?,
	);
	let expires_at = i64::from_be_bytes(
		head[NONCE_BYTES + 8..NONCE_BYTES + 16]
			.try_into()
			.map_err(|_| TapError::Forged)?,
	);

	if !(TAP_LIFETIME_MIN..=TAP_LIFETIME_MAX).contains(&expires_at.saturating_sub(issued_at)) {
		return Err(TapError::Forged);
	}

	if now < issued_at.saturating_sub(CLOCK_SLACK) {
		return Err(TapError::NotYetValid);
	}

	if now >= expires_at {
		return Err(TapError::Expired);
	}

	Ok(Tap {
		choice: choice.to_owned(),
		nonce,
		issued_at,
		expires_at,
	})
}
