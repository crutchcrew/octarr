//! API tokens: what a script outside the browser signs in with, under `/api/v1/` and nowhere
//! else.
//!
//! A token reads `oct_<id>_<secret>`: 16 hex digits that name it, and 32 random bytes in
//! base64url. Only the id and the SHA-256 of the secret are stored, so the token is shown once,
//! when it is made, and a copy of the database opens nothing. A token carries [`Scopes`], acts for
//! the admin who made it, and ends when it expires or is revoked.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Mutex, PoisonError};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rusqlite::{Connection, OptionalExtension as _, params};
use subtle::ConstantTimeEq as _;

use super::sessions::{Session, hash_token};
use super::users::{User, id_from, role_from};
use super::{Auth, AuthError, Failure, Outcome};
use crate::config::Secret;
use crate::events;
use crate::log;

/// What every token starts with, so a scanner can tell one when it leaks.
pub const PREFIX: &str = "oct_";

/// Random bytes in a token's id: 16 hex digits.
const ID_BYTES: usize = 8;

/// Random bytes in a token's secret: 256 bits.
const SECRET_BYTES: usize = 32;

/// The secret's length in base64url, without padding.
const SECRET_CHARS: usize = 43;

/// The longest name a token may have, in characters.
pub const NAME_MAX: usize = 64;

/// The longest a token may live, in days.
pub const LIFETIME_MAX_DAYS: i64 = 3650;

/// Tokens that have not been revoked, at most. Plenty for scripts, and a bound on the list.
pub const LIVE_MAX: i64 = 100;

/// How long a revoked token stays on the list before the sweep deletes it.
pub const REVOKED_KEPT_MS: i64 = 30 * DAY_MS;

/// A token in use has its `last_used_at` written at most this often.
pub const TOUCH_EVERY_MS: i64 = 60 * 1000;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// What an unknown id's secret is compared with, so it costs what a known one does.
const NO_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// What a token may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scope {
	/// `read`: `GET` and `HEAD` under `/api/v1/`.
	Read,
	/// `act:a1`: actions of the first tier, which undo themselves or are harmless to repeat. Any
	/// other method under `/api/v1/` needs at least this.
	ActA1,
	/// `act:a2`: actions of the second tier, which change what an app keeps.
	ActA2,
	/// `approve`: approve an action that waits for a person.
	Approve,
}

impl Scope {
	/// Every scope, in the order the list shows them.
	pub const ALL: [Self; 4] = [Self::Read, Self::ActA1, Self::ActA2, Self::Approve];

	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Read => "read",
			Self::ActA1 => "act:a1",
			Self::ActA2 => "act:a2",
			Self::Approve => "approve",
		}
	}

	/// The scope of that exact name. Nothing else is one: no other letter case, no spaces.
	#[must_use]
	pub fn parse(name: &str) -> Option<Self> {
		Self::ALL.into_iter().find(|scope| scope.as_str() == name)
	}

	const fn bit(self) -> u8 {
		match self {
			Self::Read => 1,
			Self::ActA1 => 2,
			Self::ActA2 => 4,
			Self::Approve => 8,
		}
	}
}

impl fmt::Display for Scope {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.as_str())
	}
}

/// A set of [`Scope`]s.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Scopes(u8);

impl Scopes {
	/// What a new token gets when it is not told: `read` and `act:a1`.
	pub const DEFAULT: Self = Self(Scope::Read.bit() | Scope::ActA1.bit());

	#[must_use]
	pub const fn empty() -> Self {
		Self(0)
	}

	#[must_use]
	pub const fn with(self, scope: Scope) -> Self {
		Self(self.0 | scope.bit())
	}

	#[must_use]
	pub const fn contains(self, scope: Scope) -> bool {
		self.0 & scope.bit() != 0
	}

	#[must_use]
	pub const fn is_empty(self) -> bool {
		self.0 == 0
	}

	/// The scopes in the set, in [`Scope::ALL`]'s order.
	pub fn iter(self) -> impl Iterator<Item = Scope> {
		Scope::ALL
			.into_iter()
			.filter(move |scope| self.contains(*scope))
	}

	/// The set the names make. Strict: one name that is no scope, or none at all, is refused,
	/// with words for the person who typed them.
	pub fn parse<'a>(names: impl IntoIterator<Item = &'a str>) -> Result<Self, String> {
		let mut scopes = Self::empty();

		for name in names {
			let Some(scope) = Scope::parse(name) else {
				let shown: String = name.chars().take(32).collect();

				return Err(format!("“{shown}” isn't a scope."));
			};

			scopes = scopes.with(scope);
		}

		if scopes.is_empty() {
			return Err("A token needs at least one scope.".to_owned());
		}

		Ok(scopes)
	}

	/// The names, space-separated in [`Scope::ALL`]'s order: how the database keeps them.
	#[must_use]
	pub fn to_stored(self) -> String {
		self.iter().map(Scope::as_str).collect::<Vec<_>>().join(" ")
	}

	fn from_stored(text: &str) -> Option<Self> {
		Self::parse(text.split(' ')).ok()
	}
}

/// A token that checked out: what a request made with it may do, and for whom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenGrant {
	/// The token's id, the part before its secret. Fine to log.
	pub id: String,
	pub name: String,
	pub scopes: Scopes,
	/// The admin who made it.
	pub created_by: User,
	/// The agent it was made for, as the admin named it: one agent's tokens, by whoever made
	/// them, are one proposer. A token made for no agent is an agent of its own, `token:<id>`.
	pub agent: String,
}

/// What a bearer token came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checked {
	Granted(TokenGrant),
	/// No token of that id, a secret that isn't its, or no token at all.
	Unknown,
	Revoked,
	Expired,
}

impl Checked {
	/// The value of `octarr_api_token_requests_total`'s `result` label for a refusal.
	#[must_use]
	pub const fn result(&self) -> &'static str {
		match self {
			Self::Granted(_) => "ok",
			Self::Unknown => "unknown",
			Self::Revoked => "revoked",
			Self::Expired => "expired",
		}
	}
}

/// A token that was just made. The token itself is shown once and never kept.
#[derive(Debug)]
pub struct Minted {
	pub id: String,
	/// `oct_<id>_<secret>`.
	pub token: Secret,
}

/// A token as the list shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
	pub id: String,
	pub name: String,
	pub scopes: Scopes,
	/// The username of the admin who made it.
	pub created_by: String,
	/// The agent it was made for; `None` for a token that is an agent of its own.
	pub agent: Option<String>,
	pub created_at: i64,
	pub last_used_at: Option<i64>,
	pub expires_at: Option<i64>,
	pub revoked_at: Option<i64>,
}

/// The parts of a token, when it has the shape of one: the id, then the secret.
#[must_use]
pub fn parse(token: &str) -> Option<(&str, &str)> {
	let (id, secret) = token.strip_prefix(PREFIX)?.split_once('_')?;

	let id_ok = id.len() == ID_BYTES * 2
		&& id
			.bytes()
			.all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
	let secret_ok = secret.len() == SECRET_CHARS
		&& secret
			.bytes()
			.all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');

	(id_ok && secret_ok).then_some((id, secret))
}

/// A new token's id and secret.
fn mint() -> Result<(String, String), getrandom::Error> {
	use std::fmt::Write as _;

	let mut id = [0_u8; ID_BYTES];
	let mut secret = [0_u8; SECRET_BYTES];
	getrandom::fill(&mut id)?;
	getrandom::fill(&mut secret)?;

	let id = id
		.iter()
		.fold(String::with_capacity(ID_BYTES * 2), |mut hex, byte| {
			let _ = write!(hex, "{byte:02x}");
			hex
		});

	Ok((id, URL_SAFE_NO_PAD.encode(secret)))
}

/// What is known of a token once its secret was found to be its own.
#[derive(Debug)]
pub(crate) struct Stored {
	grant: TokenGrant,
	last_used_at: Option<i64>,
	expires_at: Option<i64>,
	revoked_at: Option<i64>,
}

/// The hash stored under `id`, and nothing else: all a guess is compared with.
fn stored_hash(connection: &Connection, id: &str) -> rusqlite::Result<Option<String>> {
	connection
		.query_row(
			"SELECT secret_hash FROM api_tokens WHERE id = ?1",
			[id],
			|row| row.get(0),
		)
		.optional()
}

/// The rest of the token stored under `id`, and who made it.
fn lookup(connection: &Connection, id: &str) -> rusqlite::Result<Option<Stored>> {
	connection
		.query_row(
			"SELECT api_tokens.name, api_tokens.scopes, users.id, users.username, users.role,
			        api_tokens.last_used_at, api_tokens.expires_at, api_tokens.revoked_at,
			        coalesce(api_tokens.agent, 'token:' || api_tokens.id)
			 FROM api_tokens JOIN users ON users.id = api_tokens.created_by
			 WHERE api_tokens.id = ?1",
			[id],
			|row| {
				let scopes: String = row.get(1)?;

				Ok(Stored {
					grant: TokenGrant {
						id: id.to_owned(),
						name: row.get(0)?,
						scopes: Scopes::from_stored(&scopes).ok_or_else(|| {
							rusqlite::Error::FromSqlConversionFailure(
								1,
								rusqlite::types::Type::Text,
								format!("no scopes in {scopes:?}").into(),
							)
						})?,
						created_by: User {
							id: id_from(2, &row.get::<_, String>(2)?)?,
							username: row.get(3)?,
							role: role_from(4, &row.get::<_, String>(4)?)?,
						},
						agent: row.get(8)?,
					},
					last_used_at: row.get(5)?,
					expires_at: row.get(6)?,
					revoked_at: row.get(7)?,
				})
			},
		)
		.optional()
}

/// Whether `sent`, the hash of the secret a client sent, is the one stored. Compared in constant
/// time, and against a hash no secret has when nothing is stored, so a miss costs a hit's work.
pub(crate) fn hash_matches(stored: Option<&str>, sent: &str) -> bool {
	bool::from(sent.as_bytes().ct_eq(stored.unwrap_or(NO_HASH).as_bytes()))
}

/// What a token whose secret matched may do: whether it ended is told only to its holder.
pub(crate) fn judge(stored: Stored, now: i64) -> Checked {
	if stored.revoked_at.is_some() {
		Checked::Revoked
	} else if stored
		.expires_at
		.is_some_and(|expires_at| expires_at <= now)
	{
		Checked::Expired
	} else {
		Checked::Granted(stored.grant)
	}
}

/// Judges a secret, by its hash `sent`, against the token stored under `id`. The same lookup of
/// the hash alone whether the id is known or not, and the token's own row and its maker are read
/// only once the hash matched: a guess learns nothing from how long it took.
fn verify(
	connection: &Connection,
	id: &str,
	sent: &str,
	now: i64,
) -> rusqlite::Result<(Checked, Option<i64>)> {
	let stored = stored_hash(connection, id)?;

	if !hash_matches(stored.as_deref(), sent) {
		return Ok((Checked::Unknown, None));
	}

	Ok(
		lookup(connection, id)?.map_or((Checked::Unknown, None), |stored| {
			let written = stored.last_used_at;

			(judge(stored, now), written)
		}),
	)
}

/// A token's row, as it is first written.
struct NewRow {
	id: String,
	secret: String,
	name: String,
	scopes: Scopes,
	created_by: uuid::Uuid,
	agent: Option<String>,
	created_at: i64,
	expires_at: Option<i64>,
}

fn insert(connection: &Connection, row: &NewRow) -> rusqlite::Result<()> {
	connection.execute(
		"INSERT INTO api_tokens
		 (id, secret_hash, name, scopes, created_by, created_at, expires_at, agent)
		 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
		params![
			row.id,
			hash_token(&row.secret),
			row.name,
			row.scopes.to_stored(),
			row.created_by.to_string(),
			row.created_at,
			row.expires_at,
			row.agent
		],
	)?;

	Ok(())
}

fn live_count(connection: &Connection, now: i64) -> rusqlite::Result<i64> {
	connection.query_row(
		"SELECT count(*) FROM api_tokens
		 WHERE revoked_at IS NULL AND (expires_at IS NULL OR expires_at > ?1)",
		[now],
		|row| row.get(0),
	)
}

fn list(connection: &Connection) -> rusqlite::Result<Vec<Listed>> {
	let mut statement = connection.prepare(
		"SELECT api_tokens.id, api_tokens.name, api_tokens.scopes, users.username,
		        api_tokens.created_at, api_tokens.last_used_at, api_tokens.expires_at,
		        api_tokens.revoked_at, api_tokens.agent
		 FROM api_tokens JOIN users ON users.id = api_tokens.created_by
		 ORDER BY api_tokens.created_at DESC, api_tokens.id",
	)?;

	statement
		.query_map([], |row| {
			let scopes: String = row.get(2)?;

			Ok(Listed {
				id: row.get(0)?,
				name: row.get(1)?,
				scopes: Scopes::from_stored(&scopes).unwrap_or_default(),
				created_by: row.get(3)?,
				created_at: row.get(4)?,
				last_used_at: row.get(5)?,
				expires_at: row.get(6)?,
				revoked_at: row.get(7)?,
				agent: row.get(8)?,
			})
		})?
		.collect()
}

/// How a revocation went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Revoked {
	Now,
	Before,
	Missing,
}

fn revoke(connection: &Connection, id: &str, now: i64) -> rusqlite::Result<Revoked> {
	let changed = connection.execute(
		"UPDATE api_tokens SET revoked_at = ?1 WHERE id = ?2 AND revoked_at IS NULL",
		params![now, id],
	)?;

	if changed > 0 {
		return Ok(Revoked::Now);
	}

	let exists = connection
		.query_row("SELECT 1 FROM api_tokens WHERE id = ?1", [id], |_| Ok(()))
		.optional()?
		.is_some();

	Ok(if exists {
		Revoked::Before
	} else {
		Revoked::Missing
	})
}

fn touch(connection: &Connection, id: &str, now: i64) -> rusqlite::Result<()> {
	connection.execute(
		"UPDATE api_tokens SET last_used_at = ?1
		 WHERE id = ?2 AND (last_used_at IS NULL OR last_used_at < ?1)",
		params![now, id],
	)?;

	Ok(())
}

fn is_valid(connection: &Connection, id: &str, now: i64) -> rusqlite::Result<bool> {
	Ok(connection
		.query_row(
			"SELECT 1 FROM api_tokens
			 WHERE id = ?1 AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at > ?2)",
			params![id, now],
			|_| Ok(()),
		)
		.optional()?
		.is_some())
}

/// Deletes the tokens that expired, and those revoked longer ago than [`REVOKED_KEPT_MS`].
pub(crate) fn delete_ended(connection: &Connection, now: i64) -> rusqlite::Result<usize> {
	connection.execute(
		"DELETE FROM api_tokens
		 WHERE (expires_at IS NOT NULL AND expires_at <= ?1) OR revoked_at <= ?2",
		params![now, now - REVOKED_KEPT_MS],
	)
}

/// The words for a name that can't be a token's, if it can't.
/// What is wrong with `agent` as the name of an agent, if anything: lower-case letters, digits,
/// dashes, dots and underscores, at most 64, so no name reads as another kind of principal.
fn agent_problem(agent: &str) -> Option<&'static str> {
	if agent.is_empty() || agent.len() > NAME_MAX {
		Some("An agent's name is 1 to 64 characters.")
	} else if !agent.bytes().all(|byte| {
		byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'.' | b'_')
	}) {
		Some("An agent's name is lower-case letters, digits, dashes, dots and underscores.")
	} else {
		None
	}
}

fn name_problem(name: &str) -> Option<&'static str> {
	if name.is_empty() {
		Some("Give the token a name.")
	} else if name.chars().count() > NAME_MAX {
		Some("A token's name can be 64 characters at most.")
	} else if name.chars().any(char::is_control) {
		Some("A token's name can't have control characters.")
	} else {
		None
	}
}

/// When each token in use last had its use written, so most requests only read.
#[derive(Debug, Default)]
pub(crate) struct Touches(Mutex<HashMap<String, i64>>);

impl Touches {
	/// Whether the use at `now` is due to be written, and if so, that it is about to be.
	fn due(&self, id: &str, written: Option<i64>, now: i64) -> bool {
		let mut touched = self.0.lock().unwrap_or_else(PoisonError::into_inner);
		let last = touched.get(id).copied().max(written);

		if last.is_some_and(|last| now - last < TOUCH_EVERY_MS) {
			return false;
		}

		// One entry per token in use, and there are at most a few hundred of those
		if touched.len() >= 400 {
			touched.clear();
		}

		touched.insert(id.to_owned(), now);
		true
	}

	fn forget(&self, id: &str) {
		self.0
			.lock()
			.unwrap_or_else(PoisonError::into_inner)
			.remove(id);
	}
}

impl Auth {
	/// Judges a bearer token. A token that checks out has its use written, at most once a
	/// minute and after the answer: the request doesn't wait for the write.
	pub async fn check_token(&self, token: &str) -> Result<Checked, AuthError> {
		let now = self.now();
		let (id, secret) = parse(token).unwrap_or(("", ""));
		// Hashed whether or not the token has the shape of one, so a malformed one costs the same
		let sent = hash_token(secret);
		let (checked, written) = if id.is_empty() {
			(Checked::Unknown, None)
		} else {
			let id = id.to_owned();

			self.db()
				.read(move |connection| Ok::<_, AuthError>(verify(connection, &id, &sent, now)?))
				.await?
		};

		if let Checked::Granted(grant) = &checked
			&& self.inner.token_touches.due(&grant.id, written, now)
		{
			self.touch_later(grant.id.clone(), now);
		}

		Ok(checked)
	}

	fn touch_later(&self, id: String, now: i64) {
		let Ok(runtime) = tokio::runtime::Handle::try_current() else {
			return;
		};
		let db = self.db().clone();

		runtime.spawn(async move {
			let written = db
				.write(move |tx| Ok::<_, AuthError>(touch(tx, &id, now)?))
				.await;

			if let Err(error) = written {
				log::warn(format_args!(
					"cannot write when an API token was used: {error}"
				));
			}
		});
	}

	/// Whether the token is still good: not revoked and not expired. For what outlives the
	/// request that checked it, such as an event stream.
	pub async fn token_is_valid(&self, id: &str) -> Result<bool, AuthError> {
		let (id, now) = (id.to_owned(), self.now());

		self.db()
			.read(move |connection| Ok::<_, AuthError>(is_valid(connection, &id, now)?))
			.await
	}

	/// Every token, newest first, the revoked ones until the sweep deletes them.
	pub async fn tokens(&self) -> Result<Vec<Listed>, AuthError> {
		self.db()
			.read(|connection| Ok::<_, AuthError>(list(connection)?))
			.await
	}

	/// Makes a token for `admin`, for no agent but itself. `lifetime_days` is how long it lives,
	/// or `None` for until it is revoked.
	pub async fn create_token(
		&self,
		admin: &Session,
		name: &str,
		scopes: Scopes,
		lifetime_days: Option<i64>,
	) -> Result<Outcome<Minted>, AuthError> {
		self.create_agent_token(admin, name, None, scopes, lifetime_days)
			.await
	}

	/// Makes a token for `admin`, for the agent called `agent`: every token of one agent is the
	/// same proposer, whichever admin made it, so none answers what another proposed. `None`
	/// makes the token an agent of its own.
	pub async fn create_agent_token(
		&self,
		admin: &Session,
		name: &str,
		agent: Option<&str>,
		scopes: Scopes,
		lifetime_days: Option<i64>,
	) -> Result<Outcome<Minted>, AuthError> {
		let name = name.trim().to_owned();
		let agent = agent.map(str::trim).filter(|agent| !agent.is_empty());

		if let Some(problem) = name_problem(&name) {
			return Ok(Err(Failure::new(422, problem)));
		}

		if let Some(problem) = agent.and_then(agent_problem) {
			return Ok(Err(Failure::new(422, problem)));
		}

		if scopes.is_empty() {
			return Ok(Err(Failure::new(422, "A token needs at least one scope.")));
		}

		if lifetime_days.is_some_and(|days| !(1..=LIFETIME_MAX_DAYS).contains(&days)) {
			return Ok(Err(Failure::new(
				422,
				"A token can live from 1 day to 10 years.",
			)));
		}

		let now = self.now();
		let expires_at = lifetime_days.map(|days| now.saturating_add(days.saturating_mul(DAY_MS)));
		let (id, secret) = mint()?;
		let row = NewRow {
			id: id.clone(),
			secret: secret.clone(),
			name,
			scopes,
			created_by: admin.user.id,
			agent: agent.map(str::to_owned),
			created_at: now,
			expires_at,
		};

		let made = self
			.db()
			.write(move |tx| {
				if live_count(tx, now)? >= LIVE_MAX {
					return Ok::<_, AuthError>(false);
				}

				insert(tx, &row)?;

				Ok(true)
			})
			.await?;

		if !made {
			return Ok(Err(Failure::new(
				409,
				"There are 100 tokens already. Revoke one first.",
			)));
		}

		log::info(format_args!(
			"api token {id} created by {} ({})",
			admin.user.username, admin.user.id
		));
		self.events().publish([events::TOKENS]);

		let token = Secret::new(format!("{PREFIX}{id}_{secret}"));

		Ok(Ok(Minted { id, token }))
	}

	/// Revokes a token at once. Requests and event streams that use it end with it.
	pub async fn revoke_token(&self, admin: &Session, id: &str) -> Result<Outcome, AuthError> {
		let (stored_id, now) = (id.to_owned(), self.now());
		let (logged_id, username, user_id) =
			(id.to_owned(), admin.user.username.clone(), admin.user.id);

		let revoked = self
			.write_then(
				move |tx| Ok(revoke(tx, &stored_id, now)?),
				move |auth, revoked| {
					if *revoked == Revoked::Now {
						auth.inner.token_touches.forget(&logged_id);
						log::info(format_args!(
							"api token {logged_id} revoked by {username} ({user_id})"
						));
						auth.events().publish([events::TOKENS]);
					}
				},
			)
			.await?;

		match revoked {
			Revoked::Now | Revoked::Before => Ok(Ok(())),
			Revoked::Missing => Ok(Err(Failure::new(404, "That token doesn't exist."))),
		}
	}
}

#[cfg(test)]
mod tests;
