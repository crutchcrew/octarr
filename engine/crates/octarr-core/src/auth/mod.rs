//! Accounts, sessions and passkeys. The engine owns all of it and is the only place a request is
//! authenticated: the web process renders the forms and asks the engine what to make of them.
//!
//! # Who is asking
//!
//! Every request but the health and metrics routes passes the gate ([`gate`]) before any
//! route sees it. The gate refuses cross-site writes, looks the session up and applies the rules
//! of who may open what; a request it lets through carries what it found in its extensions. A
//! route of the engine or of a service asks for it as an argument:
//!
//! ```no_run
//! use axum::Router;
//! use axum::routing::{get, post};
//! use octarr_core::auth::{Admin, Client, Session};
//!
//! /// Any signed-in user. A request without a session never gets here: the gate turned it away.
//! async fn list(session: Session) -> String {
//!     format!("{} is a {}", session.user.username, session.user.role)
//! }
//!
//! /// Admins only: a viewer gets 403.
//! async fn restart(Admin(session): Admin, client: Client) -> String {
//!     format!("{} asked from {}", session.user.username, client.address)
//! }
//!
//! let routes: Router = Router::new()
//!     .route("/api/things", get(list))
//!     .route("/api/things/restart", post(restart));
//! ```
//!
//! The web process gets the same answer on every request the engine forwards to it: the
//! `X-Octarr-User` header ([`USER_HEADER`]), next to the secret that proves the engine sent it.
//!
//! # What the web process asks
//!
//! The pages post their forms to themselves and pass what was typed on to `/internal/auth/…`
//! ([`routes`]), with the per-boot secret. The engine decides and answers with a typed result and
//! the `Set-Cookie` lines for the page to relay. Without the secret those routes don't exist.

pub mod attempts;
mod bearer;
pub mod canonical;
mod challenges;
pub mod cookies;
pub mod dev;
mod gate;
pub mod next_path;
pub mod origin;
mod passkey_requests;
pub mod passkeys;
pub mod password;
pub mod principal;
pub mod routes;
pub mod sessions;
pub mod setup;
#[cfg(test)]
pub(crate) mod testing;
mod token_routes;
pub mod tokens;
pub mod users;
pub mod webauthn;

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use self::attempts::Attempts;
pub use self::bearer::{API_V1, TokenMetrics, is_api_v1};
pub use self::dev::DevServer;
pub use self::gate::{Admin, Client, FRAGMENT_HEADER, USER_HEADER, gate, user_header};
pub(crate) use self::gate::{SIGNED_OUT, json_response};
pub use self::passkeys::Passkey;
pub use self::password::Cost;
use self::password::{Hasher, password_problem};
pub use self::principal::{Principal, RequireScope, ScopeName, api_not_found, scope};
pub use self::sessions::Session;
pub use self::setup::SetupCode;
pub use self::tokens::{Scope, Scopes, TokenGrant};
use self::users::username_problem;
pub use self::users::{Role, User};
use crate::config::{PublicOrigin, Secret};
use crate::db::{Database, DbError, unix_ms};
use crate::events::{self, Events};
use crate::net::TrustedProxies;

/// The wall clock, in Unix milliseconds. A test hands in its own.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// Why the engine could not answer at all: nothing the visitor did.
#[derive(Debug)]
pub enum AuthError {
	Db(DbError),
	/// The system gave no random bytes.
	Random(getrandom::Error),
	/// A password could not be hashed.
	Hash(String),
	/// A blocking task did not finish.
	Task(String),
	/// The WebAuthn library could not start a ceremony.
	Passkey(String),
}

impl fmt::Display for AuthError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Db(error) => write!(f, "{error}"),
			Self::Random(error) => write!(f, "no random bytes: {error}"),
			Self::Hash(error) => write!(f, "cannot hash a password: {error}"),
			Self::Task(error) => write!(f, "a task did not finish: {error}"),
			Self::Passkey(error) => write!(f, "cannot start a passkey prompt: {error}"),
		}
	}
}

impl std::error::Error for AuthError {
	fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
		match self {
			Self::Db(error) => Some(error),
			_ => None,
		}
	}
}

impl From<DbError> for AuthError {
	fn from(error: DbError) -> Self {
		Self::Db(error)
	}
}

impl From<rusqlite::Error> for AuthError {
	fn from(error: rusqlite::Error) -> Self {
		Self::Db(error.into())
	}
}

impl From<getrandom::Error> for AuthError {
	fn from(error: getrandom::Error) -> Self {
		Self::Random(error)
	}
}

/// A refusal: the status to answer with, and a message to show as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
	pub status: u16,
	pub message: String,
}

impl Failure {
	pub(crate) fn new(status: u16, message: impl Into<String>) -> Self {
		Self {
			status,
			message: message.into(),
		}
	}
}

/// What an attempt came to: done, or refused with words for the visitor.
pub type Outcome<T = ()> = Result<T, Failure>;

fn too_many_attempts(wait_ms: i64) -> Failure {
	Failure::new(
		429,
		format!(
			"Too many attempts. Try again in {} min.",
			(wait_ms + 59_999) / 60_000
		),
	)
}

fn setup_is_done() -> Failure {
	Failure::new(409, "Setup is already done. Sign in instead.")
}

/// A session that was just opened, and the token for its cookie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opened {
	pub token: String,
	pub session: Session,
}

/// The session a cookie's token opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
	pub session: Session,
	/// True when this lookup extended the session, so the cookie needs its new expiry too.
	pub extended: bool,
}

/// What a sweep deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Swept {
	pub sessions: usize,
	pub challenges: usize,
	/// API tokens that expired, or were revoked long enough ago.
	pub tokens: usize,
}

/// What [`Auth`] is built from.
#[derive(Debug, Clone)]
pub struct Options {
	/// `OCTARR_PUBLIC_ORIGIN`.
	pub public_origin: Option<PublicOrigin>,
	/// `OCTARR_TRUST_PROXY`.
	pub trust_proxy: TrustedProxies,
	/// The per-boot secret the web process proves itself with.
	pub secret: Secret,
	pub setup_code: SetupCode,
	/// What a password hash costs.
	pub cost: Cost,
	/// `octarr dev`: the web process is a development server, whose modules are open to
	/// anyone like the built assets are, and nothing else it would serve.
	pub web_dev: Option<DevServer>,
	/// Where a session that opens or ends is told (`core.sessions`), and a token that is made
	/// or revoked (`core.tokens`).
	pub events: Events,
	/// How the requests that brought an API token went.
	pub token_metrics: TokenMetrics,
}

struct Inner {
	db: Database,
	options: Options,
	clock: Clock,
	hasher: Hasher,
	/// Password sign-ins, per username and client address.
	attempts: Attempts,
	/// Passkey sign-ins name no username, so they are counted per address alone, and apart from
	/// the password attempts: whatever is typed into the password form can't use up an address's
	/// passkey attempts.
	passkey_attempts: Attempts,
	/// Requests with an API token that opened nothing, per address.
	token_attempts: Attempts,
	/// When each token in use last had its use written.
	token_touches: tokens::Touches,
	/// Once an account exists it stays that way, so the answer is only looked up until then.
	account_exists: AtomicBool,
	/// The paths services open to callers without a session or a token, set once at boot.
	open: std::sync::OnceLock<Vec<crate::service::OpenPattern>>,
}

/// Accounts, sessions and passkeys over the engine's database. Clone it freely.
#[derive(Clone)]
pub struct Auth {
	inner: Arc<Inner>,
}

impl fmt::Debug for Auth {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Auth").finish_non_exhaustive()
	}
}

impl Auth {
	/// Auth over a migrated database, on the wall clock.
	pub async fn new(db: Database, options: Options) -> Result<Self, AuthError> {
		Self::with_clock(db, options, Arc::new(unix_ms)).await
	}

	/// Auth that reads the time from `clock`.
	pub async fn with_clock(
		db: Database,
		options: Options,
		clock: Clock,
	) -> Result<Self, AuthError> {
		let hasher = Hasher::new(options.cost).await?;

		Ok(Self {
			inner: Arc::new(Inner {
				db,
				options,
				clock,
				hasher,
				attempts: Attempts::default(),
				passkey_attempts: Attempts::default(),
				token_attempts: Attempts::default(),
				token_touches: tokens::Touches::default(),
				account_exists: AtomicBool::new(false),
				open: std::sync::OnceLock::new(),
			}),
		})
	}

	fn now(&self) -> i64 {
		(self.inner.clock)()
	}

	/// Opens `routes` to callers without a session or a token ([`gate`]), as
	/// [`crate::service::Services::open_routes`] gives them. Set once, at boot; a second call
	/// changes nothing and says so.
	#[must_use]
	pub fn open_routes(&self, routes: Vec<crate::service::OpenPattern>) -> bool {
		self.inner.open.set(routes).is_ok()
	}

	/// Whether a request of `method` to `path` is exactly one of the open routes.
	pub(crate) fn is_open(&self, method: &http::Method, path: &str) -> bool {
		self.inner
			.open
			.get()
			.is_some_and(|open| open.iter().any(|route| route.matches(method, path)))
	}

	fn db(&self) -> &Database {
		&self.inner.db
	}

	/// The event bus this tells when a session opens or ends.
	#[must_use]
	pub fn events(&self) -> &Events {
		&self.inner.options.events
	}

	/// Tells the bus a session opened or ended. Event streams check theirs when they hear it.
	pub(crate) fn sessions_changed(&self) {
		self.inner.options.events.publish([events::SESSIONS]);
	}

	/// Writes, then does `after` once the write committed, both in a task of their own. A request
	/// whose client hung up stops waiting, and its future is dropped; the write commits all the
	/// same, and what must follow it (telling the event streams that a session or a token ended)
	/// still does.
	pub(crate) async fn write_then<T>(
		&self,
		write: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, AuthError> + Send + 'static,
		after: impl FnOnce(&Self, &T) + Send + 'static,
	) -> Result<T, AuthError>
	where
		T: Send + 'static,
	{
		let auth = self.clone();
		let task = tokio::spawn(async move {
			let written = auth.db().write(write).await?;
			after(&auth, &written);

			Ok(written)
		});

		task.await
			.map_err(|error| AuthError::Task(error.to_string()))?
	}

	pub(crate) fn options(&self) -> &Options {
		&self.inner.options
	}

	/// The origin browsers use, when one is configured.
	fn public_origin(&self) -> Option<&str> {
		self.inner
			.options
			.public_origin
			.as_ref()
			.map(PublicOrigin::as_str)
	}

	/// The code `/setup` asks for.
	#[must_use]
	pub fn setup_code(&self) -> &SetupCode {
		&self.inner.options.setup_code
	}

	/// Whether the first account exists yet.
	pub async fn has_account(&self) -> Result<bool, AuthError> {
		if self.inner.account_exists.load(Ordering::Relaxed) {
			return Ok(true);
		}

		let exists = self
			.db()
			.read(|connection| Ok::<_, AuthError>(users::count(connection)? > 0))
			.await?;

		if exists {
			self.inner.account_exists.store(true, Ordering::Relaxed);
		}

		Ok(exists)
	}

	/// The session a cookie's token opens, or `None` when it is unknown or has ended. A session in
	/// use is extended, at most once an hour.
	pub async fn session(&self, token: &str) -> Result<Option<Found>, AuthError> {
		let now = self.now();
		let sent = token.to_owned();
		let resolved = self
			.db()
			.read(move |connection| Ok::<_, AuthError>(sessions::resolve(connection, &sent, now)?))
			.await?;

		let Some(resolved) = resolved else {
			return Ok(None);
		};

		let extended = if resolved.due {
			let id = resolved.session.id.clone();

			self.db()
				.write(move |tx| Ok::<_, AuthError>(sessions::extend(tx, &id, now)?))
				.await?
		} else {
			false
		};

		Ok(Some(Found {
			session: resolved.session,
			extended,
		}))
	}

	/// Checks a username and password and, when they match, opens a session.
	pub async fn sign_in(
		&self,
		client: &Client,
		username: &str,
		password: &str,
	) -> Result<Outcome<Opened>, AuthError> {
		let attempts = &self.inner.attempts;

		// Counted before the slow password check, so attempts sent together can't all slip past the
		// limit
		if let Err(wait) = attempts.attempt(username, &client.address, self.now()) {
			return Ok(Err(too_many_attempts(wait)));
		}

		let name = username.to_owned();
		let found = self
			.db()
			.read(move |connection| Ok::<_, AuthError>(users::find_for_sign_in(connection, &name)?))
			.await?;
		let hash = found
			.as_ref()
			.and_then(|found| found.password_hash.as_deref());
		let matches = self.inner.hasher.verify(password, hash).await?;

		let opened = match found {
			Some(found) if matches => {
				let token = sessions::new_token()?;
				let user_agent = client.user_agent.clone();
				let now = self.now();

				// The password may have been changed while it was being checked, which also signed out
				// the other devices. The session only opens if the hash that matched is still the user's.
				self.db()
					.write(move |tx| {
						if users::password_hash_of(tx, found.user.id)? != found.password_hash {
							return Ok::<_, AuthError>(None);
						}

						let id = sessions::create(
							tx,
							&token,
							found.user.id,
							user_agent.as_deref(),
							now,
						)?;

						Ok(Some(Opened {
							token,
							session: Session {
								user: found.user,
								id,
							},
						}))
					})
					.await?
			}
			_ => None,
		};

		let Some(opened) = opened else {
			// One message for every case, so the form doesn't say which usernames exist
			return Ok(Err(Failure::new(
				401,
				"That username and password don't match.",
			)));
		};

		attempts.succeeded(username, &client.address);
		self.sessions_changed();

		Ok(Ok(opened))
	}

	/// Creates the first account, an admin, and signs it in. Refused once any account exists.
	pub async fn set_up(
		&self,
		client: &Client,
		code: &str,
		username: &str,
		password: &str,
	) -> Result<Outcome<Opened>, AuthError> {
		if self.has_account().await? {
			return Ok(Err(setup_is_done()));
		}

		if !self.setup_code().matches(code) {
			return Ok(Err(Failure::new(403, "That setup code isn't right.")));
		}

		let problem = username_problem(username)
			.map(str::to_owned)
			.or_else(|| password_problem(password));

		if let Some(problem) = problem {
			return Ok(Err(Failure::new(422, problem)));
		}

		let hash = self.inner.hasher.hash(password).await?;
		let token = sessions::new_token()?;
		let name = username.to_owned();
		let user_agent = client.user_agent.clone();
		let now = self.now();

		// Two setups can race past the checks above; the database decides, and the loser is told.
		// One write transaction, so the count is taken under the write lock and the account never
		// exists without the session of whoever made it.
		let opened = self
			.db()
			.write(move |tx| {
				if users::count(tx)? > 0 {
					return Ok::<_, AuthError>(None);
				}

				let user = users::create(tx, &name, Some(&hash), Role::Admin, now)?;
				let id = sessions::create(tx, &token, user.id, user_agent.as_deref(), now)?;

				Ok(Some(Opened {
					token,
					session: Session { user, id },
				}))
			})
			.await?;

		self.inner.account_exists.store(true, Ordering::Relaxed);

		if opened.is_some() {
			self.sessions_changed();
		}

		Ok(opened.ok_or_else(setup_is_done))
	}

	/// Changes the user's password and signs out their other devices.
	pub async fn change_password(
		&self,
		session: &Session,
		current: &str,
		next: &str,
	) -> Result<Outcome, AuthError> {
		let user_id = session.user.id;
		let stored = self
			.db()
			.read(move |connection| {
				Ok::<_, AuthError>(users::password_hash_of(connection, user_id)?)
			})
			.await?;

		if !self.inner.hasher.verify(current, stored.as_deref()).await? {
			return Ok(Err(Failure::new(403, "That isn't your current password.")));
		}

		if let Some(problem) = password_problem(next) {
			return Ok(Err(Failure::new(422, problem)));
		}

		let hash = self.inner.hasher.hash(next).await?;
		let keep = session.id.clone();

		// Written only if the password is still the one checked above, and together with the
		// sign-out of the other devices: a second change or a sign-in running at the same moment
		// can't get between.
		let changed = self
			.write_then(
				move |tx| {
					if !users::replace_password_hash(tx, user_id, stored.as_deref(), &hash)? {
						return Ok(false);
					}

					sessions::revoke_others(tx, user_id, &keep)?;

					Ok(true)
				},
				|auth, changed| {
					if *changed {
						auth.sessions_changed();
					}
				},
			)
			.await?;

		Ok(if changed {
			Ok(())
		} else {
			Err(Failure::new(
				409,
				"Your password was just changed elsewhere. Try again.",
			))
		})
	}

	/// Ends a session.
	pub async fn sign_out(&self, session_id: &str) -> Result<(), AuthError> {
		let id = session_id.to_owned();

		self.write_then(
			move |tx| Ok(sessions::revoke(tx, &id)?),
			|auth, revoked| {
				if *revoked {
					auth.sessions_changed();
				}
			},
		)
		.await?;

		Ok(())
	}

	/// Whether `session` is still open: not signed out, revoked or expired. For what outlives the
	/// request that checked it, such as an event stream.
	pub async fn session_is_open(&self, session: &Session) -> Result<bool, AuthError> {
		let (id, user_id, now) = (session.id.clone(), session.user.id, self.now());

		self.db()
			.read(move |connection| {
				Ok::<_, AuthError>(sessions::is_open(connection, &id, user_id, now)?)
			})
			.await
	}

	/// Deletes the sessions and the passkey challenges that have expired, and the API tokens that
	/// expired or were revoked long enough ago.
	pub async fn sweep(&self) -> Result<Swept, AuthError> {
		self.sweep_at(self.now()).await
	}

	/// [`sweep`](Self::sweep) for a caller with a clock of its own, such as a job.
	pub async fn sweep_at(&self, now: i64) -> Result<Swept, AuthError> {
		let swept = self
			.db()
			.write(move |tx| {
				Ok::<_, AuthError>(Swept {
					// Challenges first: those of a session that ended go with it anyway
					challenges: challenges::delete_expired(tx, now)?,
					sessions: sessions::delete_expired(tx, now)?,
					tokens: tokens::delete_ended(tx, now)?,
				})
			})
			.await?;

		if swept.sessions > 0 {
			self.sessions_changed();
		}

		if swept.tokens > 0 {
			self.events().publish([events::TOKENS]);
		}

		Ok(swept)
	}
}

#[cfg(test)]
mod tests;
