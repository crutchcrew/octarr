//! Stored passkeys (WebAuthn credentials).

use rusqlite::{Connection, OptionalExtension as _, Row, params};
use uuid::Uuid;

use super::sessions;
use super::users::id_from;

/// Passkeys one user may have. Far more than anyone needs, and it keeps the list and the table
/// small.
pub const MAX_PASSKEYS: i64 = 20;

/// The longest name a passkey is listed under, as `PASSKEY_NAME_MAX_LENGTH` in
/// `packages/core/src/lib/limits.ts`. A test below reads that file and fails when the two drift
/// apart.
pub const PASSKEY_NAME_MAX_LENGTH: usize = 64;

/// The ways a browser can reach an authenticator that octarr keeps. A browser may name one that
/// isn't known yet; it is dropped, not refused: a transport is only a hint for where to look.
const TRANSPORTS: [&str; 7] = [
	"ble",
	"cable",
	"hybrid",
	"internal",
	"nfc",
	"smart-card",
	"usb",
];

/// The transports of a browser's list that octarr keeps.
#[must_use]
pub(crate) fn known_transports(sent: &[String]) -> Vec<String> {
	sent.iter()
		.filter(|name| TRANSPORTS.contains(&name.as_str()))
		.cloned()
		.collect()
}

/// A passkey as the account page lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Passkey {
	/// The credential id the authenticator made up, in base64url.
	pub id: String,
	pub name: String,
	/// How a browser can reach the authenticator, as the browser reported it when the passkey was
	/// added.
	pub transports: Vec<String>,
	/// True when the passkey is synced to the user's other devices.
	pub backed_up: bool,
	pub created_at: i64,
	pub last_used_at: Option<i64>,
}

/// What checking a sign-in needs on top of that.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stored {
	pub passkey: Passkey,
	pub user_id: Uuid,
	/// The public key and what the WebAuthn library keeps beside it, as that library writes it.
	pub credential: String,
	pub counter: u32,
}

const COLUMNS: &str =
	"id, user_id, credential, counter, transports, backed_up, name, created_at, last_used_at";

fn from_row(row: &Row<'_>) -> rusqlite::Result<Stored> {
	Ok(Stored {
		passkey: Passkey {
			id: row.get(0)?,
			name: row.get(6)?,
			transports: row
				.get::<_, String>(4)?
				.split(',')
				.filter(|name| !name.is_empty())
				.map(str::to_owned)
				.collect(),
			backed_up: row.get(5)?,
			created_at: row.get(7)?,
			last_used_at: row.get(8)?,
		},
		user_id: id_from(1, &row.get::<_, String>(1)?)?,
		credential: row.get(2)?,
		counter: row.get(3)?,
	})
}

/// The name a passkey is listed under: what was typed, tidied up, or a plain one when nothing was.
#[must_use]
pub fn passkey_name(typed: &str) -> String {
	let tidy = typed.split_whitespace().collect::<Vec<_>>().join(" ");
	let mut name = String::new();
	let mut units = 0;

	// Counted as the form's `maxlength` counts: UTF-16 code units
	for character in tidy.chars() {
		units += character.len_utf16();

		if units > PASSKEY_NAME_MAX_LENGTH {
			break;
		}

		name.push(character);
	}

	match name.trim_end() {
		"" => "Passkey".to_owned(),
		name => name.to_owned(),
	}
}

/// The user's passkeys, oldest first.
pub(crate) fn list(connection: &Connection, user_id: Uuid) -> rusqlite::Result<Vec<Stored>> {
	connection
		.prepare(&format!(
			"SELECT {COLUMNS} FROM passkeys WHERE user_id = ?1 ORDER BY created_at, rowid"
		))?
		.query_map([user_id.to_string()], from_row)?
		.collect()
}

pub(crate) fn find(connection: &Connection, id: &str) -> rusqlite::Result<Option<Stored>> {
	connection
		.query_row(
			&format!("SELECT {COLUMNS} FROM passkeys WHERE id = ?1"),
			[id],
			from_row,
		)
		.optional()
}

pub(crate) fn count(connection: &Connection, user_id: Uuid) -> rusqlite::Result<i64> {
	connection.query_row(
		"SELECT count(*) FROM passkeys WHERE user_id = ?1",
		[user_id.to_string()],
		|row| row.get(0),
	)
}

/// A passkey to store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NewPasskey<'a> {
	pub id: &'a str,
	pub user_id: Uuid,
	pub credential: &'a str,
	pub counter: u32,
	pub transports: &'a [String],
	pub backup_eligible: bool,
	pub backed_up: bool,
	pub name: &'a str,
	/// The session that is adding it. When given, the passkey is stored only while it is still
	/// open.
	pub session_id: Option<&'a str>,
}

/// What became of a passkey to store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Addition {
	Stored,
	/// The user already has as many as allowed.
	Full,
	/// The credential is already someone's.
	Taken,
	/// The session adding it ended while the authenticator's answer was being checked.
	SignedOut,
}

/// Stores a passkey. Call it in a write transaction, so all of it is looked up under the write
/// lock: two additions sent together can't both squeeze past the limit, and a sign-out can't slip
/// in between the check and the write.
pub(crate) fn add(
	connection: &Connection,
	passkey: &NewPasskey<'_>,
	now: i64,
) -> rusqlite::Result<Addition> {
	if let Some(session_id) = passkey.session_id
		&& !sessions::is_open(connection, session_id, passkey.user_id, now)?
	{
		return Ok(Addition::SignedOut);
	}

	if count(connection, passkey.user_id)? >= MAX_PASSKEYS {
		return Ok(Addition::Full);
	}

	let changed = connection.execute(
		"INSERT INTO passkeys
			(id, user_id, credential, counter, transports, backup_eligible, backed_up, name, created_at)
		 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) ON CONFLICT (id) DO NOTHING",
		params![
			passkey.id,
			passkey.user_id.to_string(),
			passkey.credential,
			passkey.counter,
			passkey.transports.join(","),
			passkey.backup_eligible,
			passkey.backed_up,
			passkey.name,
			now
		],
	)?;

	Ok(if changed > 0 {
		Addition::Stored
	} else {
		Addition::Taken
	})
}

/// What a sign-in changes on the passkey it used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Use<'a> {
	pub user_id: Uuid,
	/// The counter the sign-in was checked against.
	pub from: u32,
	/// The counter the authenticator reported.
	pub to: u32,
	pub backed_up: bool,
	/// The credential with the new counter and backup state in it.
	pub credential: &'a str,
}

/// Records a sign-in: the counter the authenticator reported, whether the passkey is backed up
/// now, and the time. Written only while the passkey is still that user's and its counter is still
/// `from`, the one the sign-in was checked against. `false` means it was removed or used in
/// between, and nothing was written.
pub(crate) fn record_use(
	connection: &Connection,
	id: &str,
	used: &Use<'_>,
	now: i64,
) -> rusqlite::Result<bool> {
	let changed = connection.execute(
		"UPDATE passkeys SET counter = ?1, backed_up = ?2, credential = ?3, last_used_at = ?4
		 WHERE id = ?5 AND user_id = ?6 AND counter = ?7",
		params![
			used.to,
			used.backed_up,
			used.credential,
			now,
			id,
			used.user_id.to_string(),
			used.from
		],
	)?;

	Ok(changed > 0)
}

/// Removes one of the user's own passkeys. `false` when it isn't theirs or is already gone.
pub(crate) fn remove(connection: &Connection, user_id: Uuid, id: &str) -> rusqlite::Result<bool> {
	let changed = connection.execute(
		"DELETE FROM passkeys WHERE id = ?1 AND user_id = ?2",
		params![id, user_id.to_string()],
	)?;

	Ok(changed > 0)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::auth::testing::{NOW, in_db, ok};
	use crate::auth::users::{self, Role, User};

	fn transports() -> Vec<String> {
		vec!["internal".to_owned(), "hybrid".to_owned()]
	}

	fn passkey<'a>(user: &User, id: &'a str, transports: &'a [String]) -> NewPasskey<'a> {
		NewPasskey {
			id,
			user_id: user.id,
			credential: "{}",
			counter: 0,
			transports,
			backup_eligible: true,
			backed_up: true,
			name: "MacBook",
			session_id: None,
		}
	}

	fn two_users(connection: &Connection) -> rusqlite::Result<(User, User)> {
		Ok((
			users::create(connection, "alex", None, Role::Admin, NOW)?,
			users::create(connection, "sam", None, Role::Viewer, NOW)?,
		))
	}

	fn ids(connection: &Connection, user: &User) -> rusqlite::Result<Vec<String>> {
		Ok(list(connection, user.id)?
			.into_iter()
			.map(|stored| stored.passkey.id)
			.collect())
	}

	fn used(user: &User, from: u32, to: u32, backed_up: bool) -> Use<'static> {
		Use {
			user_id: user.id,
			from,
			to,
			backed_up,
			credential: "{\"used\":true}",
		}
	}

	#[tokio::test]
	async fn stores_a_passkey_and_reads_it_back_as_it_was() {
		let (user, added, found, unknown) = in_db(|tx| {
			let (user, _) = two_users(tx)?;
			let transports = transports();
			let added = add(tx, &passkey(&user, "first", &transports), NOW)?;

			Ok((user, added, find(tx, "first")?, find(tx, "unknown")?))
		})
		.await;

		assert_eq!(added, Addition::Stored);
		assert_eq!(
			found,
			Some(Stored {
				passkey: Passkey {
					id: "first".to_owned(),
					name: "MacBook".to_owned(),
					transports: transports(),
					backed_up: true,
					created_at: NOW,
					last_used_at: None,
				},
				user_id: user.id,
				credential: "{}".to_owned(),
				counter: 0,
			})
		);
		assert_eq!(unknown, None);
	}

	#[tokio::test]
	async fn reads_no_transports_from_a_passkey_stored_without_any() {
		let found = in_db(|tx| {
			let (user, _) = two_users(tx)?;
			add(tx, &passkey(&user, "first", &[]), NOW)?;

			Ok(find(tx, "first")?)
		})
		.await;

		assert_eq!(
			found.map(|stored| stored.passkey.transports),
			Some(Vec::new())
		);
	}

	#[tokio::test]
	async fn lists_only_the_passkeys_of_the_user_oldest_first() {
		let listed = in_db(|tx| {
			let (user, other) = two_users(tx)?;
			// Stored out of order, so the list's order is the time's and not the table's
			add(tx, &passkey(&user, "newer", &[]), NOW + 1000)?;
			add(tx, &passkey(&other, "theirs", &[]), NOW)?;
			add(tx, &passkey(&user, "older", &[]), NOW)?;

			Ok(ids(tx, &user)?)
		})
		.await;

		assert_eq!(listed, ["older", "newer"]);
	}

	#[tokio::test]
	async fn refuses_a_credential_that_is_already_stored_whoever_has_it() {
		let (user, theirs, own, found) = in_db(|tx| {
			let (user, other) = two_users(tx)?;
			add(tx, &passkey(&user, "first", &[]), NOW)?;

			Ok((
				user.clone(),
				add(tx, &passkey(&other, "first", &[]), NOW)?,
				add(tx, &passkey(&user, "first", &[]), NOW)?,
				find(tx, "first")?,
			))
		})
		.await;

		assert_eq!(theirs, Addition::Taken);
		assert_eq!(own, Addition::Taken);
		assert_eq!(found.map(|stored| stored.user_id), Some(user.id));
	}

	#[tokio::test]
	async fn stops_at_the_most_passkeys_one_user_may_have_and_counts_each_user_apart() {
		let (one_too_many, theirs, kept) = in_db(|tx| {
			let (user, other) = two_users(tx)?;

			for number in 0..MAX_PASSKEYS {
				add(tx, &passkey(&user, &format!("passkey-{number}"), &[]), NOW)?;
			}

			Ok((
				add(tx, &passkey(&user, "one-too-many", &[]), NOW)?,
				add(tx, &passkey(&other, "theirs", &[]), NOW)?,
				count(tx, user.id)?,
			))
		})
		.await;

		assert_eq!(one_too_many, Addition::Full);
		assert_eq!(theirs, Addition::Stored);
		assert_eq!(kept, MAX_PASSKEYS);
	}

	#[tokio::test]
	async fn records_a_use_only_while_the_counter_is_the_one_the_sign_in_was_checked_against() {
		let (first, second, found) = in_db(|tx| {
			let (user, _) = two_users(tx)?;
			add(tx, &passkey(&user, "first", &[]), NOW)?;

			Ok((
				record_use(tx, "first", &used(&user, 0, 5, false), NOW + 60_000)?,
				record_use(tx, "first", &used(&user, 0, 3, true), NOW + 90_000)?,
				find(tx, "first")?,
			))
		})
		.await;

		assert!(first);
		assert!(!second);

		let Some(found) = found else {
			panic!("the passkey is gone");
		};
		assert_eq!(found.counter, 5);
		assert!(!found.passkey.backed_up);
		assert_eq!(found.passkey.last_used_at, Some(NOW + 60_000));
		assert_eq!(found.credential, "{\"used\":true}");
	}

	#[tokio::test]
	async fn records_nothing_under_another_owner_than_the_one_the_sign_in_was_checked_for() {
		let (recorded, found) = in_db(|tx| {
			let (user, other) = two_users(tx)?;
			add(tx, &passkey(&user, "first", &[]), NOW)?;

			Ok((
				record_use(tx, "first", &used(&other, 0, 5, false), NOW)?,
				find(tx, "first")?,
			))
		})
		.await;

		assert!(!recorded);
		assert_eq!(found.map(|stored| stored.counter), Some(0));
	}

	#[tokio::test]
	async fn stores_a_passkey_for_a_session_only_while_that_session_is_open() {
		let (theirs, first, second, expired, kept) = in_db(|tx| {
			let (user, other) = two_users(tx)?;
			let session = sessions::create(tx, &ok(sessions::new_token()), user.id, None, NOW)?;
			let with_session = |user: &User, id: &'static str| NewPasskey {
				session_id: Some(&session),
				..passkey(user, id, &[])
			};

			let theirs = add(tx, &with_session(&other, "theirs"), NOW)?;
			let first = add(tx, &with_session(&user, "first"), NOW)?;
			let expired = add(
				tx,
				&with_session(&user, "late"),
				NOW + sessions::SESSION_TTL_MS,
			)?;

			sessions::revoke(tx, &session)?;

			Ok((
				theirs,
				first,
				add(tx, &with_session(&user, "second"), NOW)?,
				expired,
				ids(tx, &user)?,
			))
		})
		.await;

		assert_eq!(theirs, Addition::SignedOut);
		assert_eq!(first, Addition::Stored);
		assert_eq!(second, Addition::SignedOut);
		assert_eq!(expired, Addition::SignedOut);
		assert_eq!(kept, ["first"]);
	}

	#[tokio::test]
	async fn records_nothing_for_a_passkey_that_was_removed_meanwhile() {
		let recorded = in_db(|tx| {
			let (user, _) = two_users(tx)?;
			add(tx, &passkey(&user, "first", &[]), NOW)?;
			remove(tx, user.id, "first")?;

			Ok(record_use(tx, "first", &used(&user, 0, 0, true), NOW)?)
		})
		.await;

		assert!(!recorded);
	}

	#[tokio::test]
	async fn removes_a_users_own_passkey_and_nobody_elses() {
		let (theirs, kept, own, again, left) = in_db(|tx| {
			let (user, other) = two_users(tx)?;
			add(tx, &passkey(&user, "first", &[]), NOW)?;

			let theirs = remove(tx, other.id, "first")?;
			let kept = ids(tx, &user)?;

			Ok((
				theirs,
				kept,
				remove(tx, user.id, "first")?,
				remove(tx, user.id, "first")?,
				ids(tx, &user)?,
			))
		})
		.await;

		assert!(!theirs);
		assert_eq!(kept, ["first"]);
		assert!(own);
		assert!(!again);
		assert_eq!(left, Vec::<String>::new());
	}

	#[tokio::test]
	async fn removes_the_passkeys_of_a_deleted_user() {
		let found = in_db(|tx| {
			let (user, _) = two_users(tx)?;
			add(tx, &passkey(&user, "first", &[]), NOW)?;

			tx.execute("DELETE FROM users WHERE id = ?1", [user.id.to_string()])?;

			Ok(find(tx, "first")?)
		})
		.await;

		assert_eq!(found, None);
	}

	#[test]
	fn tidies_the_name_that_was_typed_and_has_one_for_when_nothing_was() {
		assert_eq!(passkey_name("  Work\n  laptop "), "Work laptop");
		assert_eq!(passkey_name("   "), "Passkey");
		assert_eq!(passkey_name(""), "Passkey");
		assert_eq!(
			passkey_name(&"a".repeat(PASSKEY_NAME_MAX_LENGTH + 10)).len(),
			PASSKEY_NAME_MAX_LENGTH
		);
		// Cut at the limit, and not left with the space the cut ended on
		assert_eq!(
			passkey_name(&format!("{} b", "a".repeat(PASSKEY_NAME_MAX_LENGTH - 1))),
			"a".repeat(PASSKEY_NAME_MAX_LENGTH - 1)
		);
	}

	#[test]
	fn keeps_the_transports_it_knows_and_drops_the_rest() {
		let sent = ["usb", "teleport", "internal", "smart-card"].map(str::to_owned);

		assert_eq!(known_transports(&sent), ["usb", "internal", "smart-card"]);
	}

	#[test]
	fn the_form_allows_a_name_as_long_as_is_kept() {
		let limits = ok(std::fs::read_to_string(concat!(
			env!("CARGO_MANIFEST_DIR"),
			"/../../../packages/core/src/lib/limits.ts"
		)));

		assert!(
			limits.contains(&format!(
				"PASSKEY_NAME_MAX_LENGTH = {PASSKEY_NAME_MAX_LENGTH}\n"
			)),
			"{limits}"
		);
	}
}
