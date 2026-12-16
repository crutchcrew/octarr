//! Passwords: the rules for a new one, and argon2id hashes checked off the async threads.

use std::sync::Arc;

use argon2::{Algorithm, Argon2, Params, PasswordHasher as _, PasswordVerifier as _, Version};
use tokio::sync::Semaphore;
use uuid::Uuid;

use super::AuthError;

/// Long enough to resist guessing without composition rules, which push people to worse passwords.
/// `PASSWORD_MIN_LENGTH` in `packages/core/src/lib/limits.ts` is the same number for the forms; a
/// test below reads that file and fails when the two drift apart.
pub const PASSWORD_MIN_LENGTH: usize = 10;

/// Hashing cost grows with length, so an absurd password must not reach the hasher.
pub const PASSWORD_MAX_LENGTH: usize = 256;

/// A password's length as a browser's `minlength` counts it: UTF-16 code units.
fn length(value: &str) -> usize {
	value.encode_utf16().count()
}

/// What is wrong with a new password, or `None` when it is acceptable.
#[must_use]
pub fn password_problem(value: &str) -> Option<String> {
	let length = length(value);

	if length < PASSWORD_MIN_LENGTH {
		Some(format!("Use at least {PASSWORD_MIN_LENGTH} characters."))
	} else if length > PASSWORD_MAX_LENGTH {
		Some(format!("Use at most {PASSWORD_MAX_LENGTH} characters."))
	} else {
		None
	}
}

/// What one argon2id hash costs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cost {
	/// Memory, in KiB.
	pub memory: u32,
	pub passes: u32,
	pub lanes: u32,
}

impl Default for Cost {
	/// 64 MiB and two passes on one lane: OWASP's advice with room to spare, and about a tenth
	/// of a second on a small machine.
	fn default() -> Self {
		Self {
			memory: 64 * 1024,
			passes: 2,
			lanes: 1,
		}
	}
}

/// Hashes and checks passwords on tokio's blocking pool, a few at a time: each hash holds its
/// memory for as long as it runs, so a burst of sign-ins must queue rather than all run at once.
#[derive(Debug)]
pub struct Hasher {
	argon: Argon2<'static>,
	permits: Arc<Semaphore>,
	/// A hash of a password nobody has, so a sign-in for an unknown user costs the same as a wrong
	/// password.
	decoy: String,
	/// How many checks ran, for the tests that prove one did.
	#[cfg(test)]
	pub(crate) checks: std::sync::atomic::AtomicUsize,
}

fn hash_with(argon: &Argon2<'_>, password: &str) -> Result<String, AuthError> {
	argon
		.hash_password(password.as_bytes())
		.map(|hash| hash.to_string())
		.map_err(|error| AuthError::Hash(error.to_string()))
}

impl Hasher {
	/// A hasher of the given cost. Makes the decoy hash, which takes as long as any other.
	pub async fn new(cost: Cost) -> Result<Self, AuthError> {
		let params = Params::new(cost.memory, cost.passes, cost.lanes, None)
			.map_err(|error| AuthError::Hash(error.to_string()))?;
		let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
		let hashes_at_once =
			std::thread::available_parallelism().map_or(1, |cores| cores.get().min(4));

		let decoy = {
			let argon = argon.clone();

			tokio::task::spawn_blocking(move || hash_with(&argon, &Uuid::new_v4().to_string()))
				.await
				.map_err(|error| AuthError::Task(error.to_string()))??
		};

		Ok(Self {
			argon,
			permits: Arc::new(Semaphore::new(hashes_at_once)),
			decoy,
			#[cfg(test)]
			checks: std::sync::atomic::AtomicUsize::new(0),
		})
	}

	async fn blocking<T: Send + 'static>(
		&self,
		work: impl FnOnce(&Argon2<'static>) -> T + Send + 'static,
	) -> Result<T, AuthError> {
		let permit = Arc::clone(&self.permits)
			.acquire_owned()
			.await
			.map_err(|error| AuthError::Task(error.to_string()))?;
		let argon = self.argon.clone();

		tokio::task::spawn_blocking(move || {
			// Held until the hash is done, even when the caller stopped waiting for it
			let _permit = permit;
			work(&argon)
		})
		.await
		.map_err(|error| AuthError::Task(error.to_string()))
	}

	/// The argon2id hash of a password, as a PHC string.
	pub async fn hash(&self, password: &str) -> Result<String, AuthError> {
		let password = password.to_owned();

		self.blocking(move |argon| hash_with(argon, &password))
			.await?
	}

	/// Checks a password against a stored hash. With no hash (unknown user, or an account without
	/// a password) it still does the work of a check, so the answer's timing doesn't say which it
	/// was. A hash this build can't read matches nothing.
	pub async fn verify(&self, password: &str, hash: Option<&str>) -> Result<bool, AuthError> {
		if length(password) > PASSWORD_MAX_LENGTH {
			return Ok(false);
		}

		#[cfg(test)]
		self.checks
			.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

		let known = hash.is_some();
		let hash = hash.unwrap_or(&self.decoy).to_owned();
		let password = password.to_owned();

		let matches = self
			.blocking(move |argon| {
				argon
					.verify_password(password.as_bytes(), hash.as_str())
					.is_ok()
			})
			.await?;

		Ok(known && matches)
	}
}

#[cfg(test)]
pub(crate) mod tests {
	use super::*;
	use crate::auth::testing::ok;

	/// As little work as argon2 allows, so tests that only need a hash don't wait for one.
	pub(crate) const CHEAP: Cost = Cost {
		memory: 8,
		passes: 1,
		lanes: 1,
	};

	#[test]
	fn accepts_a_password_of_the_minimum_length_and_refuses_a_shorter_one() {
		assert_eq!(password_problem(&"a".repeat(PASSWORD_MIN_LENGTH)), None);
		assert_eq!(
			password_problem(&"a".repeat(PASSWORD_MIN_LENGTH - 1)).as_deref(),
			Some("Use at least 10 characters.")
		);
	}

	#[test]
	fn refuses_a_password_too_long_to_hash_cheaply() {
		assert_eq!(password_problem(&"a".repeat(PASSWORD_MAX_LENGTH)), None);
		assert_eq!(
			password_problem(&"a".repeat(PASSWORD_MAX_LENGTH + 1)).as_deref(),
			Some("Use at most 256 characters.")
		);
	}

	#[test]
	fn counts_a_password_the_way_the_form_does() {
		// Five emoji are ten UTF-16 units, which is what a browser's `minlength` counts
		assert_eq!(password_problem(&"🐙".repeat(5)), None);
		assert!(password_problem(&"🐙".repeat(4)).is_some());
	}

	#[tokio::test]
	async fn hashes_with_argon2id_and_verifies_only_the_same_password() {
		let hasher = ok(Hasher::new(Cost::default()).await);

		let hash = ok(hasher.hash("correct horse battery").await);

		assert!(
			hash.starts_with("$argon2id$v=19$m=65536,t=2,p=1$"),
			"{hash}"
		);
		assert!(ok(hasher
			.verify("correct horse battery", Some(&hash))
			.await));
		assert!(!ok(hasher
			.verify("correct horse batterz", Some(&hash))
			.await));
	}

	#[tokio::test]
	async fn salts_every_hash() {
		let hasher = ok(Hasher::new(CHEAP).await);

		let first = ok(hasher.hash("correct horse battery").await);
		let second = ok(hasher.hash("correct horse battery").await);

		assert_ne!(first, second);
	}

	#[tokio::test]
	async fn never_matches_when_there_is_no_hash() {
		let hasher = ok(Hasher::new(CHEAP).await);

		assert!(!ok(hasher.verify("anything at all", None).await));
	}

	#[tokio::test]
	async fn refuses_an_oversized_password_without_hashing_it() {
		let hasher = ok(Hasher::new(CHEAP).await);
		let long = "a".repeat(PASSWORD_MAX_LENGTH + 1);
		// A hash of that very password, made behind the length rule's back
		let hash = ok(hash_with(&hasher.argon, &long));

		assert!(!ok(hasher.verify(&long, Some(&hash)).await));
	}

	#[tokio::test]
	async fn matches_nothing_against_a_hash_it_cannot_read() {
		let hasher = ok(Hasher::new(CHEAP).await);

		assert!(!ok(hasher
			.verify("correct horse battery", Some("not a hash"))
			.await));
	}

	#[tokio::test]
	async fn verifies_a_hash_bun_made() {
		let hasher = ok(Hasher::new(CHEAP).await);
		// `Bun.password.hash('correct horse battery', { algorithm: 'argon2id' })`
		let hash = "$argon2id$v=19$m=65536,t=2,p=1$MAmuP0MNnw/BdSLvnbBdApL+OVnvDErBXvJTNHqTL2E$IxoQScM7VYNLxJ8HA8oJ3dWrXea5MsbZL46iJb7xL8I";

		assert!(ok(hasher.verify("correct horse battery", Some(hash)).await));
		assert!(!ok(hasher
			.verify("correct horse batterz", Some(hash))
			.await));
	}

	#[test]
	fn the_forms_ask_for_the_same_minimum_length() {
		let limits = ok(std::fs::read_to_string(concat!(
			env!("CARGO_MANIFEST_DIR"),
			"/../../../packages/core/src/lib/limits.ts"
		)));

		assert!(
			limits.contains(&format!("PASSWORD_MIN_LENGTH = {PASSWORD_MIN_LENGTH}\n")),
			"{limits}"
		);
	}
}
