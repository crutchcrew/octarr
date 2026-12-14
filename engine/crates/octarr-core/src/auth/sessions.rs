//! Browser sessions. The cookie holds a random token; only its SHA-256 is stored, so a copy of the
//! database opens no session.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rusqlite::{Connection, OptionalExtension as _, params};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

use super::users::{User, id_from, role_from};

/// A session ends this long after its last use.
pub const SESSION_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// A session in use is extended at most this often, so most requests only read.
pub const TOUCH_AFTER_MS: i64 = 60 * 60 * 1000;

/// As much of a browser's `User-Agent` as a session keeps.
const USER_AGENT_MAX: usize = 256;

/// Who a request is from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
	pub user: User,
	/// The stored hash of the cookie's token: names the session without being able to open it.
	pub id: String,
}

/// A session as a lookup found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Resolved {
	pub session: Session,
	/// Whether it was last extended long enough ago to be extended again ([`extend`]).
	pub due: bool,
}

/// A new token for a cookie: 32 random bytes in base64url.
pub(crate) fn new_token() -> Result<String, getrandom::Error> {
	let mut random = [0_u8; 32];
	getrandom::fill(&mut random)?;

	Ok(URL_SAFE_NO_PAD.encode(random))
}

/// What is stored in a token's place, and what names its session.
#[must_use]
pub(crate) fn hash_token(token: &str) -> String {
	use std::fmt::Write as _;

	Sha256::digest(token.as_bytes())
		.iter()
		.fold(String::with_capacity(64), |mut hex, byte| {
			let _ = write!(hex, "{byte:02x}");
			hex
		})
}

/// Opens a session for `token`. Only the token's hash is stored.
pub(crate) fn create(
	connection: &Connection,
	token: &str,
	user_id: Uuid,
	user_agent: Option<&str>,
	now: i64,
) -> rusqlite::Result<String> {
	let id = hash_token(token);
	let user_agent = user_agent.map(|agent| agent.chars().take(USER_AGENT_MAX).collect::<String>());

	connection.execute(
		"INSERT INTO sessions (token_hash, user_id, created_at, last_seen_at, expires_at, user_agent)
		 VALUES (?1, ?2, ?3, ?3, ?4, ?5)",
		params![id, user_id.to_string(), now, now + SESSION_TTL_MS, user_agent],
	)?;

	Ok(id)
}

/// The session a cookie's token opens, or `None` when it is unknown or has expired.
pub(crate) fn resolve(
	connection: &Connection,
	token: &str,
	now: i64,
) -> rusqlite::Result<Option<Resolved>> {
	let id = hash_token(token);

	let row = connection
		.query_row(
			"SELECT users.id, users.username, users.role, sessions.last_seen_at, sessions.expires_at
			 FROM sessions JOIN users ON users.id = sessions.user_id
			 WHERE sessions.token_hash = ?1",
			[&id],
			|row| {
				Ok((
					User {
						id: id_from(0, &row.get::<_, String>(0)?)?,
						username: row.get(1)?,
						role: role_from(2, &row.get::<_, String>(2)?)?,
					},
					row.get::<_, i64>(3)?,
					row.get::<_, i64>(4)?,
				))
			},
		)
		.optional()?;

	Ok(row.and_then(|(user, last_seen_at, expires_at)| {
		(expires_at > now).then(|| Resolved {
			session: Session { user, id },
			due: now - last_seen_at >= TOUCH_AFTER_MS,
		})
	}))
}

/// Pushes a session's end out to a whole lifetime from now. `false` when it ended meanwhile, or
/// another request extended it first: nothing is written then.
pub(crate) fn extend(connection: &Connection, id: &str, now: i64) -> rusqlite::Result<bool> {
	let changed = connection.execute(
		"UPDATE sessions SET last_seen_at = ?1, expires_at = ?2
		 WHERE token_hash = ?3 AND expires_at > ?1 AND last_seen_at <= ?4",
		params![now, now + SESSION_TTL_MS, id, now - TOUCH_AFTER_MS],
	)?;

	Ok(changed > 0)
}

/// Whether the session is still the user's and has not ended: for a write that must not outlive it.
pub(crate) fn is_open(
	connection: &Connection,
	id: &str,
	user_id: Uuid,
	now: i64,
) -> rusqlite::Result<bool> {
	let expires_at: Option<i64> = connection
		.query_row(
			"SELECT expires_at FROM sessions WHERE token_hash = ?1 AND user_id = ?2",
			params![id, user_id.to_string()],
			|row| row.get(0),
		)
		.optional()?;

	Ok(expires_at.is_some_and(|expires_at| expires_at > now))
}

pub(crate) fn revoke(connection: &Connection, id: &str) -> rusqlite::Result<bool> {
	Ok(connection.execute("DELETE FROM sessions WHERE token_hash = ?1", [id])? > 0)
}

/// Ends every session of the user but one: what a password change does to the other devices.
pub(crate) fn revoke_others(
	connection: &Connection,
	user_id: Uuid,
	keep: &str,
) -> rusqlite::Result<usize> {
	connection.execute(
		"DELETE FROM sessions WHERE user_id = ?1 AND token_hash <> ?2",
		params![user_id.to_string(), keep],
	)
}

pub(crate) fn delete_expired(connection: &Connection, now: i64) -> rusqlite::Result<usize> {
	connection.execute("DELETE FROM sessions WHERE expires_at <= ?1", [now])
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::auth::testing::{NOW, in_db, ok};
	use crate::auth::users::{self, Role};

	fn token() -> String {
		ok(new_token())
	}

	#[tokio::test]
	async fn resolves_the_token_it_handed_out_to_the_user() {
		let (user, resolved) = in_db(|tx| {
			let user = users::create(tx, "alex", None, Role::Admin, NOW)?;
			let token = token();
			create(tx, &token, user.id, Some("Firefox"), NOW)?;

			Ok((user, resolve(tx, &token, NOW)?))
		})
		.await;

		let Some(resolved) = resolved else {
			panic!("the session did not resolve");
		};
		assert_eq!(resolved.session.user, user);
		assert!(!resolved.due);
	}

	#[tokio::test]
	async fn stores_a_hash_never_the_token_itself() {
		let (token, stored) = in_db(|tx| {
			let user = users::create(tx, "alex", None, Role::Admin, NOW)?;
			let token = token();
			create(tx, &token, user.id, None, NOW)?;

			let stored: String =
				tx.query_row("SELECT token_hash FROM sessions", [], |row| row.get(0))?;

			Ok((token, stored))
		})
		.await;

		assert_eq!(token.len(), 43);
		assert_ne!(stored, token);
		assert_eq!(stored, hash_token(&token));
		assert_eq!(stored.len(), 64);
	}

	#[test]
	fn hashes_a_token_with_sha_256() {
		assert_eq!(
			hash_token("abc"),
			"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
		);
	}

	#[tokio::test]
	async fn resolves_nothing_for_an_unknown_token() {
		let resolved = in_db(|tx| {
			let user = users::create(tx, "alex", None, Role::Admin, NOW)?;
			create(tx, &token(), user.id, None, NOW)?;

			Ok((resolve(tx, "not-a-token", NOW)?, resolve(tx, "", NOW)?))
		})
		.await;

		assert_eq!(resolved, (None, None));
	}

	#[tokio::test]
	async fn ends_a_session_that_was_not_used_for_the_whole_lifetime() {
		let (before, after) = in_db(|tx| {
			let user = users::create(tx, "alex", None, Role::Admin, NOW)?;
			let token = token();
			create(tx, &token, user.id, None, NOW)?;

			Ok((
				resolve(tx, &token, NOW + SESSION_TTL_MS - 1)?.is_some(),
				resolve(tx, &token, NOW + SESSION_TTL_MS)?.is_some(),
			))
		})
		.await;

		assert!(before);
		assert!(!after);
	}

	#[tokio::test]
	async fn extends_a_session_in_use_at_most_once_an_hour() {
		let (soon, due, extended, again, alive, gone) = in_db(|tx| {
			let user = users::create(tx, "alex", None, Role::Admin, NOW)?;
			let token = token();
			let id = create(tx, &token, user.id, None, NOW)?;
			let due_at =
				|now| Ok::<_, rusqlite::Error>(resolve(tx, &token, now)?.map(|found| found.due));
			let later = NOW + TOUCH_AFTER_MS;

			let soon = (due_at(later - 1)?, extend(tx, &id, later - 1)?);
			let due = due_at(later)?;
			let extended = extend(tx, &id, later)?;
			// Extended a moment ago: neither due nor extended a second time
			let again = (due_at(later + 1)?, extend(tx, &id, later + 1)?);

			Ok((
				soon,
				due,
				extended,
				again,
				// Past the first end, inside the one it was given when it was extended
				resolve(tx, &token, NOW + SESSION_TTL_MS)?.is_some(),
				resolve(tx, &token, later + SESSION_TTL_MS)?.is_some(),
			))
		})
		.await;

		assert_eq!(soon, (Some(false), false));
		assert_eq!(due, Some(true));
		assert!(extended);
		assert_eq!(again, (Some(false), false));
		assert!(alive);
		assert!(!gone);
	}

	#[tokio::test]
	async fn never_extends_a_session_that_ended() {
		let extended = in_db(|tx| {
			let user = users::create(tx, "alex", None, Role::Admin, NOW)?;
			let id = create(tx, &token(), user.id, None, NOW)?;

			Ok(extend(tx, &id, NOW + SESSION_TTL_MS)?)
		})
		.await;

		assert!(!extended);
	}

	#[tokio::test]
	async fn revokes_one_session_and_leaves_the_others() {
		let (first, second) = in_db(|tx| {
			let user = users::create(tx, "alex", None, Role::Admin, NOW)?;
			let (first, second) = (token(), token());
			let id = create(tx, &first, user.id, None, NOW)?;
			create(tx, &second, user.id, None, NOW)?;

			assert!(revoke(tx, &id)?);
			assert!(!revoke(tx, &id)?);

			Ok((
				resolve(tx, &first, NOW)?.is_some(),
				resolve(tx, &second, NOW)?.is_some(),
			))
		})
		.await;

		assert!(!first);
		assert!(second);
	}

	#[tokio::test]
	async fn revokes_every_session_of_the_user_but_the_one_kept() {
		let (revoked, kept, other, stranger) = in_db(|tx| {
			let alex = users::create(tx, "alex", None, Role::Admin, NOW)?;
			let sam = users::create(tx, "sam", None, Role::Viewer, NOW)?;
			let (kept, other, third, stranger) = (token(), token(), token(), token());
			let keep = create(tx, &kept, alex.id, None, NOW)?;
			create(tx, &other, alex.id, None, NOW)?;
			create(tx, &third, alex.id, None, NOW)?;
			create(tx, &stranger, sam.id, None, NOW)?;

			Ok((
				revoke_others(tx, alex.id, &keep)?,
				resolve(tx, &kept, NOW)?.is_some(),
				resolve(tx, &other, NOW)?.is_some(),
				resolve(tx, &stranger, NOW)?.is_some(),
			))
		})
		.await;

		assert_eq!(revoked, 2);
		assert!(kept);
		assert!(!other);
		assert!(stranger);
	}

	#[tokio::test]
	async fn ends_the_sessions_of_a_deleted_user() {
		let resolved = in_db(|tx| {
			let user = users::create(tx, "alex", None, Role::Admin, NOW)?;
			let token = token();
			create(tx, &token, user.id, None, NOW)?;

			tx.execute("DELETE FROM users WHERE id = ?1", [user.id.to_string()])?;

			Ok(resolve(tx, &token, NOW)?)
		})
		.await;

		assert_eq!(resolved, None);
	}

	#[tokio::test]
	async fn knows_a_session_as_open_only_for_its_user_and_until_it_ends() {
		let (open, others, ended) = in_db(|tx| {
			let alex = users::create(tx, "alex", None, Role::Admin, NOW)?;
			let sam = users::create(tx, "sam", None, Role::Viewer, NOW)?;
			let id = create(tx, &token(), alex.id, None, NOW)?;

			Ok((
				is_open(tx, &id, alex.id, NOW)?,
				is_open(tx, &id, sam.id, NOW)?,
				is_open(tx, &id, alex.id, NOW + SESSION_TTL_MS)?,
			))
		})
		.await;

		assert!(open);
		assert!(!others);
		assert!(!ended);
	}

	#[tokio::test]
	async fn deletes_the_sessions_that_ended_and_no_other() {
		let (deleted, left) = in_db(|tx| {
			let user = users::create(tx, "alex", None, Role::Admin, NOW)?;
			create(tx, &token(), user.id, None, NOW)?;
			create(tx, &token(), user.id, None, NOW + 1)?;

			Ok((
				delete_expired(tx, NOW + SESSION_TTL_MS)?,
				tx.query_row("SELECT count(*) FROM sessions", [], |row| {
					row.get::<_, i64>(0)
				})?,
			))
		})
		.await;

		assert_eq!(deleted, 1);
		assert_eq!(left, 1);
	}

	#[tokio::test]
	async fn keeps_only_the_start_of_a_long_user_agent() {
		let stored = in_db(|tx| {
			let user = users::create(tx, "alex", None, Role::Admin, NOW)?;
			create(tx, &token(), user.id, Some(&"é".repeat(300)), NOW)?;

			Ok(tx.query_row("SELECT user_agent FROM sessions", [], |row| {
				row.get::<_, String>(0)
			})?)
		})
		.await;

		assert_eq!(stored, "é".repeat(256));
	}
}
