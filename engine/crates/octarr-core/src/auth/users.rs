//! Accounts: who may sign in, and with what role.

use std::fmt;

use rusqlite::{Connection, OptionalExtension as _, params};
use uuid::Uuid;

/// What an account may do. An admin may do everything a viewer may.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
	Admin,
	Viewer,
}

impl Role {
	/// The role as the database and the web process spell it.
	#[must_use]
	pub fn as_str(self) -> &'static str {
		match self {
			Self::Admin => "admin",
			Self::Viewer => "viewer",
		}
	}

	fn parse(text: &str) -> Option<Self> {
		match text {
			"admin" => Some(Self::Admin),
			"viewer" => Some(Self::Viewer),
			_ => None,
		}
	}

	/// Whether an account with this role may do what `needed` is asked for.
	#[must_use]
	pub fn allows(self, needed: Self) -> bool {
		self == Self::Admin || self == needed
	}
}

impl fmt::Display for Role {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.as_str())
	}
}

/// An account, as much of it as a request needs to know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
	/// Random, so it says nothing about the account. It is also what a passkey answers with.
	pub id: Uuid,
	pub username: String,
	pub role: Role,
}

/// A column that holds something only a newer octarr could have written.
fn unreadable(column: usize, what: &str) -> rusqlite::Error {
	rusqlite::Error::FromSqlConversionFailure(
		column,
		rusqlite::types::Type::Text,
		format!("not {what}").into(),
	)
}

/// A user id as the database stores it.
pub(crate) fn id_from(column: usize, text: &str) -> rusqlite::Result<Uuid> {
	Uuid::parse_str(text).map_err(|_| unreadable(column, "a user id"))
}

pub(crate) fn role_from(column: usize, text: &str) -> rusqlite::Result<Role> {
	Role::parse(text).ok_or_else(|| unreadable(column, "a role"))
}

const USERNAME_MIN: usize = 2;
const USERNAME_MAX: usize = 32;

/// What is wrong with a new username, or `None` when it is acceptable: letters, digits, dots,
/// dashes and underscores, which are safe to show anywhere and easy to type.
#[must_use]
pub fn username_problem(value: &str) -> Option<&'static str> {
	let plain = value
		.bytes()
		.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'));

	if plain && (USERNAME_MIN..=USERNAME_MAX).contains(&value.len()) {
		None
	} else {
		Some("Use 2 to 32 letters, numbers, dots, dashes or underscores.")
	}
}

pub(crate) fn count(connection: &Connection) -> rusqlite::Result<i64> {
	connection.query_row("SELECT count(*) FROM users", [], |row| row.get(0))
}

pub(crate) fn create(
	connection: &Connection,
	username: &str,
	password_hash: Option<&str>,
	role: Role,
	now: i64,
) -> rusqlite::Result<User> {
	let user = User {
		id: Uuid::new_v4(),
		username: username.to_owned(),
		role,
	};

	connection.execute(
		"INSERT INTO users (id, username, password_hash, role, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
		params![
			user.id.to_string(),
			user.username,
			password_hash,
			role.as_str(),
			now
		],
	)?;

	Ok(user)
}

/// A user and the hash their password is checked against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Found {
	pub user: User,
	pub password_hash: Option<String>,
}

/// The user and their password hash by username, whatever its letter case.
pub(crate) fn find_for_sign_in(
	connection: &Connection,
	username: &str,
) -> rusqlite::Result<Option<Found>> {
	connection
		.query_row(
			"SELECT id, username, role, password_hash FROM users WHERE username = ?1",
			[username],
			|row| {
				Ok(Found {
					user: User {
						id: id_from(0, &row.get::<_, String>(0)?)?,
						username: row.get(1)?,
						role: role_from(2, &row.get::<_, String>(2)?)?,
					},
					password_hash: row.get(3)?,
				})
			},
		)
		.optional()
}

/// The user by id.
pub(crate) fn find(connection: &Connection, user_id: Uuid) -> rusqlite::Result<Option<User>> {
	connection
		.query_row(
			"SELECT id, username, role FROM users WHERE id = ?1",
			[user_id.to_string()],
			|row| {
				Ok(User {
					id: id_from(0, &row.get::<_, String>(0)?)?,
					username: row.get(1)?,
					role: role_from(2, &row.get::<_, String>(2)?)?,
				})
			},
		)
		.optional()
}

pub(crate) fn password_hash_of(
	connection: &Connection,
	user_id: Uuid,
) -> rusqlite::Result<Option<String>> {
	Ok(connection
		.query_row(
			"SELECT password_hash FROM users WHERE id = ?1",
			[user_id.to_string()],
			|row| row.get::<_, Option<String>>(0),
		)
		.optional()?
		.flatten())
}

/// Replaces the password hash, but only while it is still `from`: the hash the caller checked the
/// current password against. `false` means it changed in between and nothing was written.
pub(crate) fn replace_password_hash(
	connection: &Connection,
	user_id: Uuid,
	from: Option<&str>,
	to: &str,
) -> rusqlite::Result<bool> {
	let changed = connection.execute(
		"UPDATE users SET password_hash = ?1 WHERE id = ?2 AND password_hash IS ?3",
		params![to, user_id.to_string(), from],
	)?;

	Ok(changed > 0)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::auth::testing::{in_db, ok};

	#[tokio::test]
	async fn counts_none_in_a_new_database() {
		let users = in_db(|tx| Ok(count(tx)?)).await;

		assert_eq!(users, 0);
	}

	#[tokio::test]
	async fn finds_a_user_by_username_whatever_the_letter_case() {
		let (user, found, missing) = in_db(|tx| {
			let user = create(tx, "Alex", Some("hash"), Role::Admin, 1)?;

			Ok((
				user,
				find_for_sign_in(tx, "alex")?,
				find_for_sign_in(tx, "someone")?,
			))
		})
		.await;

		assert_eq!(
			found,
			Some(Found {
				user,
				password_hash: Some("hash".to_owned())
			})
		);
		assert_eq!(missing, None);
	}

	#[tokio::test]
	async fn finds_a_user_by_id() {
		let (user, found, missing) = in_db(|tx| {
			let user = create(tx, "alex", None, Role::Viewer, 1)?;

			Ok((user.clone(), find(tx, user.id)?, find(tx, Uuid::new_v4())?))
		})
		.await;

		assert_eq!(found, Some(user));
		assert_eq!(missing, None);
	}

	#[tokio::test]
	async fn refuses_a_second_user_whose_name_differs_only_in_case() {
		let (second, users) = in_db(|tx| {
			create(tx, "alex", None, Role::Admin, 1)?;

			Ok((
				create(tx, "ALEX", None, Role::Viewer, 1).is_err(),
				count(tx)?,
			))
		})
		.await;

		assert!(second);
		assert_eq!(users, 1);
	}

	#[tokio::test]
	async fn replaces_the_password_hash_only_while_it_is_the_one_that_was_checked() {
		let (first, second, stored) = in_db(|tx| {
			let user = create(tx, "alex", Some("old"), Role::Admin, 1)?;

			Ok((
				replace_password_hash(tx, user.id, Some("old"), "new")?,
				replace_password_hash(tx, user.id, Some("old"), "other")?,
				password_hash_of(tx, user.id)?,
			))
		})
		.await;

		assert!(first);
		assert!(!second);
		assert_eq!(stored.as_deref(), Some("new"));
	}

	#[tokio::test]
	async fn gives_a_user_without_a_password_a_first_one() {
		let (wrong, set, stored) = in_db(|tx| {
			let user = create(tx, "alex", None, Role::Admin, 1)?;

			Ok((
				replace_password_hash(tx, user.id, Some("old"), "new")?,
				replace_password_hash(tx, user.id, None, "new")?,
				password_hash_of(tx, user.id)?,
			))
		})
		.await;

		assert!(!wrong);
		assert!(set);
		assert_eq!(stored.as_deref(), Some("new"));
	}

	#[test]
	fn accepts_plain_usernames_and_refuses_the_rest() {
		assert_eq!(username_problem("alex.may-1_"), None);
		assert_eq!(username_problem("ab"), None);
		assert_eq!(username_problem(&"a".repeat(32)), None);

		for name in ["a", "has space", "semi;colon", &"a".repeat(33), "", "naïve"] {
			assert!(username_problem(name).is_some(), "{name:?}");
		}
	}

	#[test]
	fn an_admin_may_do_what_a_viewer_may_and_not_the_other_way_round() {
		assert!(Role::Admin.allows(Role::Admin));
		assert!(Role::Admin.allows(Role::Viewer));
		assert!(Role::Viewer.allows(Role::Viewer));
		assert!(!Role::Viewer.allows(Role::Admin));
	}

	#[test]
	fn a_role_reads_back_as_it_was_written() {
		for role in [Role::Admin, Role::Viewer] {
			assert_eq!(ok(role_from(0, role.as_str())), role);
		}

		assert!(role_from(0, "owner").is_err());
		assert!(id_from(0, "not-a-uuid").is_err());
	}
}
