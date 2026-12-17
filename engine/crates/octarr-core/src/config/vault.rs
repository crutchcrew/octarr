//! The key that seals the credentials of the apps saved on the Apps page, and the sealing.
//!
//! An app declared in a file keeps its credential in an environment variable. One added on the
//! Apps page has nowhere like that, so octarr keeps its credential itself, in the database, and
//! seals it there: AES-256-GCM under a key that is never in the database, so a copy of the
//! database, or of a backup of it, still opens no app.
//!
//! # The key
//!
//! - `OCTARR_APPS_KEY`, when it is set: the key is derived from it, and nothing is written.
//! - Otherwise `apps.key` in the data directory: 32 random bytes in hex, made the first time an
//!   app is saved, readable by octarr's user alone. It sits beside the database, not in it and not
//!   in the backup directory: whoever copies the whole data directory has both.
//!
//! Lose the key and the saved credentials are lost with it: the Apps page says so, and each app
//! takes its credential again.
//!
//! # What is sealed
//!
//! Each credential is sealed with what it belongs to (the app's name, kind and address) as
//! associated data. A row whose address was changed by hand no longer opens, so a sealed key is
//! only ever sent to the address it was saved for.

use std::fmt;
use std::fs;
use std::io::{ErrorKind, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use aes_gcm::Aes256Gcm;
use aes_gcm::aead::{Aead as _, KeyInit as _, Nonce, Payload};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest as _, Sha256};

use super::Secret;

/// The setting the key may come from.
pub const APPS_KEY: &str = "OCTARR_APPS_KEY";

/// The fewest characters `OCTARR_APPS_KEY` may have: every saved credential is only as safe as
/// it is hard to guess.
pub const MIN_KEY_CHARACTERS: usize = 32;

/// The key's file in the data directory.
const KEY_FILE: &str = "apps.key";

/// What a sealed value starts with, so a later format can be told from this one.
const PREFIX: &str = "v1.";

const KEY_BYTES: usize = 32;
const NONCE_BYTES: usize = 12;

/// What sets the derived key apart from any other use of the same setting.
const DERIVE_LABEL: &[u8] = b"octarr apps key v1\0";

/// Why a credential could not be sealed or opened. None of them holds a key or a credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultError {
	/// The system gave no random bytes.
	Random,
	/// The key's file could not be read or made.
	File(String),
	/// The key's file does not hold a key.
	NotAKey,
	/// The value is not one this key sealed for this app.
	Sealed,
}

impl fmt::Display for VaultError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Random => f.write_str("the system gave no random bytes"),
			Self::File(problem) => write!(f, "the key file: {problem}"),
			Self::NotAKey => {
				f.write_str("the key file does not hold a key: it is 64 hexadecimal digits")
			}
			Self::Sealed => f.write_str("it was not sealed with this key, for this app"),
		}
	}
}

impl std::error::Error for VaultError {}

/// The key, ready to seal and open.
#[derive(Clone)]
pub struct Vault {
	cipher: Aes256Gcm,
}

impl fmt::Debug for Vault {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("Vault(***)")
	}
}

impl Vault {
	fn new(key: &[u8; KEY_BYTES]) -> Result<Self, VaultError> {
		Aes256Gcm::new_from_slice(key)
			.map(|cipher| Self { cipher })
			.map_err(|_| VaultError::NotAKey)
	}

	/// The key derived from `OCTARR_APPS_KEY`.
	fn derived(secret: &Secret) -> Result<Self, VaultError> {
		let mut hash = Sha256::new();

		hash.update(DERIVE_LABEL);
		hash.update(secret.expose().as_bytes());

		Self::new(&hash.finalize().into())
	}

	/// Seals `plain` for the thing `about` names. Every call gives another text.
	///
	/// # Errors
	///
	/// When the system gives no random bytes.
	pub fn seal(&self, about: &str, plain: &[u8]) -> Result<String, VaultError> {
		let mut nonce = [0_u8; NONCE_BYTES];

		getrandom::fill(&mut nonce).map_err(|_| VaultError::Random)?;

		let sealed = self
			.cipher
			.encrypt(
				&Nonce::<Aes256Gcm>::from(nonce),
				Payload {
					msg: plain,
					aad: about.as_bytes(),
				},
			)
			.map_err(|_| VaultError::Sealed)?;
		let mut raw = Vec::with_capacity(NONCE_BYTES + sealed.len());

		raw.extend_from_slice(&nonce);
		raw.extend_from_slice(&sealed);

		Ok(format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(raw)))
	}

	/// What [`Vault::seal`] sealed for `about`.
	///
	/// # Errors
	///
	/// When `sealed` was sealed with another key or for something else, or was changed since.
	pub fn open(&self, about: &str, sealed: &str) -> Result<Vec<u8>, VaultError> {
		let raw = sealed
			.strip_prefix(PREFIX)
			.and_then(|text| URL_SAFE_NO_PAD.decode(text).ok())
			.ok_or(VaultError::Sealed)?;
		let (nonce, sealed) = raw
			.split_at_checked(NONCE_BYTES)
			.ok_or(VaultError::Sealed)?;
		let nonce: [u8; NONCE_BYTES] = nonce.try_into().map_err(|_| VaultError::Sealed)?;

		self.cipher
			.decrypt(
				&Nonce::<Aes256Gcm>::from(nonce),
				Payload {
					msg: sealed,
					aad: about.as_bytes(),
				},
			)
			.map_err(|_| VaultError::Sealed)
	}
}

/// Where the key comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySource {
	/// `OCTARR_APPS_KEY`.
	Setting,
	/// The key's file in the data directory.
	File,
}

/// Where the key is, before anyone needs it.
#[derive(Debug, Clone)]
pub struct Keys {
	setting: Option<Secret>,
	file: PathBuf,
}

impl Keys {
	/// The key of `OCTARR_APPS_KEY` when it is set, otherwise the one kept in `data_dir`.
	#[must_use]
	pub fn new(setting: Option<Secret>, data_dir: &Path) -> Self {
		Self {
			setting,
			file: data_dir.join(KEY_FILE),
		}
	}

	/// Where the key comes from.
	#[must_use]
	pub const fn source(&self) -> KeySource {
		if self.setting.is_some() {
			KeySource::Setting
		} else {
			KeySource::File
		}
	}

	/// The key, if there is one already: nothing is written. Reads a file.
	///
	/// # Errors
	///
	/// When the key's file is there and cannot be read, or holds no key.
	pub fn existing(&self) -> Result<Option<Vault>, VaultError> {
		if let Some(secret) = &self.setting {
			return Vault::derived(secret).map(Some);
		}

		match fs::read_to_string(&self.file) {
			Ok(text) => parse(&text).map(Some),
			Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
			Err(error) => Err(VaultError::File(error.kind().to_string())),
		}
	}

	/// The key, made now if there is none yet. Reads and may write a file.
	///
	/// # Errors
	///
	/// When the key's file cannot be read or made, or the system gives no random bytes.
	pub fn ensure(&self) -> Result<Vault, VaultError> {
		if let Some(vault) = self.existing()? {
			return Ok(vault);
		}

		let mut key = [0_u8; KEY_BYTES];

		getrandom::fill(&mut key).map_err(|_| VaultError::Random)?;

		let made = fs::OpenOptions::new()
			.write(true)
			.create_new(true)
			.mode(0o600)
			.open(&self.file)
			.and_then(|mut file| {
				file.write_all(hex(&key).as_bytes())?;
				file.write_all(b"\n")?;
				file.sync_all()
			});

		match made {
			Ok(()) => Vault::new(&key),
			// Another save made it first: that key is the one
			Err(error) if error.kind() == ErrorKind::AlreadyExists => {
				self.existing()?.ok_or(VaultError::NotAKey)
			}
			Err(error) => Err(VaultError::File(error.kind().to_string())),
		}
	}
}

fn hex(bytes: &[u8]) -> String {
	use fmt::Write as _;

	bytes
		.iter()
		.fold(String::with_capacity(bytes.len() * 2), |mut text, byte| {
			// Writing to a string does not fail
			let _ = write!(text, "{byte:02x}");
			text
		})
}

/// The key a key file holds.
fn parse(text: &str) -> Result<Vault, VaultError> {
	let text = text.trim();
	let mut key = [0_u8; KEY_BYTES];

	if text.len() != KEY_BYTES * 2 || !text.is_ascii() {
		return Err(VaultError::NotAKey);
	}

	let (pairs, _) = text.as_bytes().as_chunks::<2>();

	for (byte, pair) in key.iter_mut().zip(pairs) {
		*byte = std::str::from_utf8(pair)
			.ok()
			.and_then(|pair| u8::from_str_radix(pair, 16).ok())
			.ok_or(VaultError::NotAKey)?;
	}

	Vault::new(&key)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::db::testing::{TempDir, err, ok};

	fn setting(text: &str) -> Keys {
		Keys::new(
			Some(Secret::new(text.to_owned())),
			Path::new("/nonexistent"),
		)
	}

	#[test]
	fn opens_what_it_sealed_and_seals_it_anew_every_time() {
		let vault = ok(setting("a-long-enough-key-for-the-test-0123").ensure());

		let first = ok(vault.seal("sonarr", b"api-key-1"));
		let second = ok(vault.seal("sonarr", b"api-key-1"));

		assert_ne!(first, second);
		assert!(!first.contains("api-key-1"));
		assert_eq!(ok(vault.open("sonarr", &first)), b"api-key-1");
		assert_eq!(ok(vault.open("sonarr", &second)), b"api-key-1");
	}

	#[test]
	fn refuses_another_key_another_app_and_a_changed_text() {
		let vault = ok(setting("a-long-enough-key-for-the-test-0123").ensure());
		let other = ok(setting("another-long-enough-key-for-it-4567").ensure());
		let sealed = ok(vault.seal("sonarr\nhttp://sonarr.example", b"api-key-1"));
		let mut changed = sealed.clone();
		changed.pop();
		changed.push(if sealed.ends_with('A') { 'B' } else { 'A' });

		assert_eq!(
			err(other.open("sonarr\nhttp://sonarr.example", &sealed)),
			VaultError::Sealed
		);
		assert_eq!(
			err(vault.open("sonarr\nhttp://elsewhere.example", &sealed)),
			VaultError::Sealed
		);
		assert_eq!(
			err(vault.open("sonarr\nhttp://sonarr.example", &changed)),
			VaultError::Sealed
		);
		assert_eq!(err(vault.open("sonarr", "api-key-1")), VaultError::Sealed);
		assert_eq!(err(vault.open("sonarr", "v1.")), VaultError::Sealed);
	}

	#[test]
	fn makes_the_key_file_once_for_its_user_alone_and_reads_it_back() {
		use std::os::unix::fs::PermissionsExt as _;

		let dir = TempDir::new();
		let keys = Keys::new(None, dir.path());

		assert_eq!(keys.source(), KeySource::File);
		assert!(ok(keys.existing()).is_none());

		let first = ok(keys.ensure());
		let sealed = ok(first.seal("radarr", b"key"));
		let again = ok(Keys::new(None, dir.path()).ensure());
		let mode = ok(fs::metadata(dir.path().join(KEY_FILE)))
			.permissions()
			.mode();

		assert_eq!(ok(again.open("radarr", &sealed)), b"key");
		assert_eq!(mode & 0o777, 0o600);
	}

	#[test]
	fn the_setting_stands_in_for_the_file_and_writes_none() {
		let dir = TempDir::new();
		let keys = Keys::new(
			Some(Secret::new(
				"a-long-enough-key-for-the-test-0123".to_owned(),
			)),
			dir.path(),
		);

		let sealed = ok(ok(keys.ensure()).seal("seerr", b"key"));

		assert_eq!(keys.source(), KeySource::Setting);
		assert!(!dir.path().join(KEY_FILE).exists());
		assert_eq!(
			ok(ok(keys.existing()).ok_or("no key")).open("seerr", &sealed),
			Ok(b"key".to_vec())
		);
	}

	#[test]
	fn a_file_that_holds_no_key_is_said_so_and_never_printed() {
		let dir = TempDir::new();

		ok(fs::write(dir.path().join(KEY_FILE), "not a key at all\n"));

		let problem = err(Keys::new(None, dir.path()).existing());

		assert_eq!(problem, VaultError::NotAKey);
		assert!(!problem.to_string().contains("not a key at all"));
	}
}
