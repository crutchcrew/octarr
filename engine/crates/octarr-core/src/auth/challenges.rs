//! Challenges waiting for an authenticator's answer. A row is deleted the moment it is looked up:
//! one answer per challenge, whether or not the answer turns out to be good.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rusqlite::{Connection, OptionalExtension as _, params};

/// An authenticator has this long to answer a challenge.
pub const CHALLENGE_TTL_MS: i64 = 5 * 60 * 1000;

/// A cap on the sign-in challenges that are remembered. Asking for one needs no account, so a
/// flood of requests must not grow the table without bound: past the cap, the oldest of them go.
/// The challenges for adding a passkey are left alone, so a flood from outside can't push out the
/// one a signed-in user is answering; there is at most one of those per session.
pub const MAX_CHALLENGES: i64 = 10_000;

/// What a challenge was made for, and so the only thing it can be answered for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Purpose {
	Registration,
	Authentication,
}

impl Purpose {
	fn as_str(self) -> &'static str {
		match self {
			Self::Registration => "registration",
			Self::Authentication => "authentication",
		}
	}
}

/// What a challenge is tied to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Binding<'a> {
	pub purpose: Purpose,
	/// The session that is adding a passkey. `None` for a sign-in, which has no session yet.
	pub session_id: Option<&'a str>,
}

/// A new id for the cookie: 32 random bytes in base64url.
pub(crate) fn new_id() -> Result<String, getrandom::Error> {
	let mut random = [0_u8; 32];
	getrandom::fill(&mut random)?;

	Ok(URL_SAFE_NO_PAD.encode(random))
}

pub(crate) fn delete_expired(connection: &Connection, now: i64) -> rusqlite::Result<usize> {
	connection.execute(
		"DELETE FROM passkey_challenges WHERE expires_at <= ?1",
		[now],
	)
}

fn drop_oldest_sign_in_challenges(connection: &Connection, most: i64) -> rusqlite::Result<()> {
	let count: i64 = connection.query_row(
		"SELECT count(*) FROM passkey_challenges WHERE purpose = 'authentication'",
		[],
		|row| row.get(0),
	)?;

	if count > most {
		// Oldest first along the expiry index, so only the rows that go are read
		connection.execute(
			"DELETE FROM passkey_challenges WHERE id IN (
				SELECT id FROM passkey_challenges WHERE purpose = 'authentication'
				ORDER BY expires_at, rowid LIMIT ?1
			)",
			[count - most],
		)?;
	}

	Ok(())
}

/// Remembers the state a challenge's answer is checked against, under `id`: the value of the
/// cookie that ties the answer to the browser that asked.
pub(crate) fn create(
	connection: &Connection,
	id: &str,
	binding: Binding<'_>,
	state: &str,
	now: i64,
) -> rusqlite::Result<()> {
	create_within(connection, id, binding, state, now, MAX_CHALLENGES)
}

fn create_within(
	connection: &Connection,
	id: &str,
	binding: Binding<'_>,
	state: &str,
	now: i64,
	most: i64,
) -> rusqlite::Result<()> {
	// Swept here, where rows are made: the table then never holds more than five minutes of them
	delete_expired(connection, now)?;

	// A session answers one prompt at a time: a new one takes the place of the one before it, so
	// the challenges for adding a passkey never outnumber the sessions
	if let Some(session_id) = binding.session_id {
		connection.execute(
			"DELETE FROM passkey_challenges WHERE session_id = ?1 AND purpose = ?2",
			params![session_id, binding.purpose.as_str()],
		)?;
	}

	connection.execute(
		"INSERT INTO passkey_challenges (id, purpose, state, session_id, expires_at)
		 VALUES (?1, ?2, ?3, ?4, ?5)",
		params![
			id,
			binding.purpose.as_str(),
			state,
			binding.session_id,
			now + CHALLENGE_TTL_MS
		],
	)?;

	if binding.purpose == Purpose::Authentication {
		drop_oldest_sign_in_challenges(connection, most)?;
	}

	Ok(())
}

/// The state an answer has to be checked against, or `None` when the id is unknown, expired, or
/// was made for something else. Deleted by the same statement that reads it, so a challenge is
/// answered once, and two answers sent together can't both get it.
pub(crate) fn take(
	connection: &Connection,
	id: &str,
	expected: Binding<'_>,
	now: i64,
) -> rusqlite::Result<Option<String>> {
	let row = connection
		.query_row(
			"DELETE FROM passkey_challenges WHERE id = ?1
			 RETURNING purpose, state, session_id, expires_at",
			[id],
			|row| {
				Ok((
					row.get::<_, String>(0)?,
					row.get::<_, String>(1)?,
					row.get::<_, Option<String>>(2)?,
					row.get::<_, i64>(3)?,
				))
			},
		)
		.optional()?;

	Ok(row.and_then(|(purpose, state, session_id, expires_at)| {
		(expires_at > now
			&& purpose == expected.purpose.as_str()
			&& session_id.as_deref() == expected.session_id)
			.then_some(state)
	}))
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::auth::sessions;
	use crate::auth::testing::{NOW, in_db, ok};
	use crate::auth::users::{self, Role};

	const SIGN_IN: Binding<'static> = Binding {
		purpose: Purpose::Authentication,
		session_id: None,
	};

	fn adding(session_id: &str) -> Binding<'_> {
		Binding {
			purpose: Purpose::Registration,
			session_id: Some(session_id),
		}
	}

	fn id() -> String {
		ok(new_id())
	}

	/// A session of a new user, by its id.
	fn session(connection: &Connection, username: &str) -> rusqlite::Result<String> {
		let user = users::create(connection, username, None, Role::Admin, NOW)?;

		sessions::create(connection, &ok(sessions::new_token()), user.id, None, NOW)
	}

	fn count(connection: &Connection) -> rusqlite::Result<i64> {
		connection.query_row("SELECT count(*) FROM passkey_challenges", [], |row| {
			row.get(0)
		})
	}

	#[tokio::test]
	async fn hands_the_challenge_back_to_the_id_it_gave_out_once() {
		let (first, second, unknown) = in_db(|tx| {
			let id = id();
			create(tx, &id, SIGN_IN, "state", NOW)?;

			Ok((
				take(tx, &id, SIGN_IN, NOW)?,
				take(tx, &id, SIGN_IN, NOW)?,
				take(tx, "unknown", SIGN_IN, NOW)?,
			))
		})
		.await;

		assert_eq!(first.as_deref(), Some("state"));
		assert_eq!(second, None);
		assert_eq!(unknown, None);
	}

	#[test]
	fn gives_every_challenge_an_id_of_its_own_that_nobody_could_guess() {
		let (first, second) = (id(), id());

		// 32 random bytes in base64url
		assert_eq!(first.len(), 43);
		assert_ne!(first, second);
	}

	#[tokio::test]
	async fn lets_a_challenge_go_unanswered_for_five_minutes_and_no_longer() {
		let (in_time, late) = in_db(|tx| {
			let (first, second) = (id(), id());
			create(tx, &first, SIGN_IN, "first", NOW)?;
			create(tx, &second, SIGN_IN, "second", NOW)?;

			Ok((
				take(tx, &first, SIGN_IN, NOW + CHALLENGE_TTL_MS - 1)?,
				take(tx, &second, SIGN_IN, NOW + CHALLENGE_TTL_MS)?,
			))
		})
		.await;

		assert_eq!(in_time.as_deref(), Some("first"));
		assert_eq!(late, None);
	}

	#[tokio::test]
	async fn spends_a_challenge_on_a_lookup_for_another_purpose() {
		let (wrong, retried) = in_db(|tx| {
			let session = session(tx, "alex")?;
			let id = id();
			create(tx, &id, SIGN_IN, "state", NOW)?;

			Ok((
				take(tx, &id, adding(&session), NOW)?,
				take(tx, &id, SIGN_IN, NOW)?,
			))
		})
		.await;

		assert_eq!(wrong, None);
		assert_eq!(retried, None);
	}

	#[tokio::test]
	async fn hands_a_challenge_for_adding_a_passkey_only_to_the_session_that_asked() {
		let (other, anonymous, own) = in_db(|tx| {
			let alex = session(tx, "alex")?;
			let sam = session(tx, "sam")?;
			let (first, second, third) = (id(), id(), id());
			create(tx, &first, adding(&alex), "first", NOW)?;
			let other = take(tx, &first, adding(&sam), NOW)?;

			create(tx, &second, adding(&alex), "second", NOW)?;
			let anonymous = take(
				tx,
				&second,
				Binding {
					purpose: Purpose::Registration,
					session_id: None,
				},
				NOW,
			)?;

			create(tx, &third, adding(&alex), "third", NOW)?;

			Ok((other, anonymous, take(tx, &third, adding(&alex), NOW)?))
		})
		.await;

		assert_eq!(other, None);
		assert_eq!(anonymous, None);
		assert_eq!(own.as_deref(), Some("third"));
	}

	#[tokio::test]
	async fn forgets_the_challenges_of_a_session_that_ended() {
		let (before, after) = in_db(|tx| {
			let session = session(tx, "alex")?;
			create(tx, &id(), adding(&session), "state", NOW)?;
			let before = count(tx)?;

			sessions::revoke(tx, &session)?;

			Ok((before, count(tx)?))
		})
		.await;

		assert_eq!(before, 1);
		assert_eq!(after, 0);
	}

	#[tokio::test]
	async fn keeps_one_challenge_for_adding_a_passkey_per_session_the_newest() {
		let (first, second, others, left) = in_db(|tx| {
			let alex = session(tx, "alex")?;
			let sam = session(tx, "sam")?;
			let (first, second, other) = (id(), id(), id());
			create(tx, &other, adding(&sam), "sam", NOW)?;
			create(tx, &first, adding(&alex), "first", NOW)?;
			create(tx, &second, adding(&alex), "second", NOW)?;
			let left = count(tx)?;

			Ok((
				take(tx, &first, adding(&alex), NOW)?,
				take(tx, &second, adding(&alex), NOW)?,
				take(tx, &other, adding(&sam), NOW)?,
				left,
			))
		})
		.await;

		assert_eq!(first, None);
		assert_eq!(second.as_deref(), Some("second"));
		assert_eq!(others.as_deref(), Some("sam"));
		assert_eq!(left, 2);
	}

	#[tokio::test]
	async fn sweeps_the_expired_challenges_out_when_a_new_one_comes_in() {
		let (before, after) = in_db(|tx| {
			let session = session(tx, "alex")?;
			create(tx, &id(), SIGN_IN, "old", NOW)?;
			create(tx, &id(), adding(&session), "old", NOW)?;
			let before = count(tx)?;

			create(tx, &id(), SIGN_IN, "new", NOW + CHALLENGE_TTL_MS)?;

			Ok((before, count(tx)?))
		})
		.await;

		assert_eq!(before, 2);
		assert_eq!(after, 1);
	}

	#[tokio::test]
	async fn drops_the_oldest_sign_in_challenges_once_it_holds_as_many_as_it_may_and_no_other_kind()
	{
		const MOST: i64 = 3;

		let (oldest, newest, adding_one, total) = in_db(|tx| {
			let session = session(tx, "alex")?;
			let registration = id();
			// The oldest row of all, and not a sign-in challenge
			create_within(tx, &registration, adding(&session), "adding", NOW, MOST)?;

			let ids: Vec<String> = (0..=MOST).map(|_| id()).collect();

			for (age, id) in (0_i64..).zip(&ids) {
				create_within(tx, id, SIGN_IN, "sign-in", NOW + 1 + age, MOST)?;
			}

			let total = count(tx)?;
			let (Some(oldest), Some(newest)) = (ids.first(), ids.last()) else {
				return Ok((None, None, None, total));
			};

			Ok((
				take(tx, oldest, SIGN_IN, NOW + 10)?,
				take(tx, newest, SIGN_IN, NOW + 10)?,
				take(tx, &registration, adding(&session), NOW + 10)?,
				total,
			))
		})
		.await;

		assert_eq!(oldest, None);
		assert_eq!(newest.as_deref(), Some("sign-in"));
		assert_eq!(adding_one.as_deref(), Some("adding"));
		// The cap's worth of sign-in challenges, and the one for adding a passkey
		assert_eq!(total, MOST + 1);
	}

	#[tokio::test]
	async fn deletes_the_challenges_that_expired_and_no_other() {
		let (deleted, left) = in_db(|tx| {
			create(tx, &id(), SIGN_IN, "old", NOW)?;
			create(tx, &id(), SIGN_IN, "new", NOW + 1)?;

			Ok((delete_expired(tx, NOW + CHALLENGE_TTL_MS)?, count(tx)?))
		})
		.await;

		assert_eq!(deleted, 1);
		assert_eq!(left, 1);
	}
}
