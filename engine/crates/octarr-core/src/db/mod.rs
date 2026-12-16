//! The engine's SQLite database: one file, one writer, a small pool of read-only connections, the
//! migrator ([`migrate`]) and the online backup ([`backup`]).
//!
//! # Using it
//!
//! Everything goes through one cheap, cloneable handle, [`Database`]. The engine opens it once at
//! boot, migrates it, hands clones to every part that needs state, and closes it as the last step of
//! its shutdown:
//!
//! ```no_run
//! # async fn example() -> Result<(), octarr_core::db::DbError> {
//! use octarr_core::db::{Database, DbError, DbOptions, unix_ms};
//!
//! let db = Database::open("octarr.db", DbOptions::default()).await?;
//! db.migrate(&[]).await?;
//!
//! // A write: one `BEGIN IMMEDIATE` transaction on the writer, committed when the closure is `Ok`
//! db.write(|tx| {
//!     tx.execute(
//!         "INSERT INTO settings (key, value, updated_at) VALUES ('theme', 'dark', ?1)",
//!         [unix_ms()],
//!     )?;
//!     Ok::<_, DbError>(())
//! })
//! .await?;
//!
//! // A read, on one of the read-only connections
//! let theme: String = db
//!     .read(|connection| {
//!         Ok::<_, DbError>(connection.query_row(
//!             "SELECT value FROM settings WHERE key = 'theme'",
//!             [],
//!             |row| row.get(0),
//!         )?)
//!     })
//!     .await?;
//! # let _ = theme;
//!
//! db.close().await?;
//! # Ok(())
//! # }
//! ```
//!
//! - **The closure's error type is yours**, as long as it converts from [`DbError`] (which converts
//!   from `rusqlite::Error`, so `?` works on rusqlite calls in a closure returning
//!   `Result<_, DbError>`).
//! - **Times are integers**: Unix milliseconds, UTC ([`unix_ms`]).
//!
//! # Connections
//!
//! The file is in WAL mode, so readers never wait for the writer and the writer never waits for
//! readers. Every connection sets `busy_timeout = 5000`; the writer also sets `synchronous = FULL`,
//! so a committed transaction survives a power cut (the action kernel writes a row before it calls
//! an app, and must find it after), and `foreign_keys = ON`.
//!
//! - **One writer.** [`Database::write`] calls run one at a time, in the order they were made, each
//!   in its own `BEGIN IMMEDIATE` transaction: committed when the closure returns `Ok`, rolled back
//!   when it returns `Err` or panics. The transaction is the wrapper's alone: a `COMMIT`,
//!   `ROLLBACK`, `BEGIN` or savepoint statement in the closure fails as not authorized.
//! - **Readers.** [`Database::read`] runs on one of [`DbOptions::readers`] connections opened
//!   `SQLITE_OPEN_READ_ONLY` with `PRAGMA query_only`: a statement that writes fails on them. When
//!   they are all busy, the next read waits its turn.
//! - **Blocking threads.** A closure runs on tokio's blocking pool, never on an async worker, so a
//!   slow disk stalls nothing else. The writer connection is on one blocking thread at a time rather
//!   than pinned to one thread for its whole life: tokio's paused test clock holds still only for
//!   `spawn_blocking` work, and the job runner's tests depend on that.
//! - **A dropped call still finishes.** Once a closure started, dropping the future that waits for
//!   it doesn't stop it: a write commits or rolls back as a whole either way.
//!
//! # Closing
//!
//! [`Database::close`] is explicit and ordered: it stops taking work (calls that had not started
//! fail with [`DbError::Closed`]), waits for the reads and the write in progress, runs
//! `PRAGMA wal_checkpoint(TRUNCATE)`, closes the readers, then closes the writer, which removes the
//! WAL file.

pub mod backup;
mod guard;
pub mod migrate;
#[cfg(test)]
pub(crate) mod testing;
#[cfg(test)]
mod tests;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};
use tokio::sync::Semaphore;

/// The SQLite binding the closures of [`Database::read`] and [`Database::write`] are written
/// against, re-exported so every crate uses the one version the database was built with.
pub use rusqlite;

pub use self::backup::{BackupError, BackupReport};
use self::guard::{Denial, Gate, Scope};
pub use self::migrate::{
	AppliedMigration, Migration, MigrationError, MigrationReport, MigrationSet,
};

/// `PRAGMA busy_timeout`: how long a statement waits for a lock another connection holds.
pub const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// The read-only connections a [`Database`] keeps unless [`DbOptions::readers`] says otherwise.
pub const DEFAULT_READERS: usize = 4;

/// `PRAGMA optimize` checking every table, not only those this connection queried: what SQLite's
/// documentation advises for a long-lived connection.
const OPTIMIZE: &str = "PRAGMA optimize=0x10002";

/// The wall clock as the database stores every time: Unix milliseconds, UTC.
#[must_use]
pub fn unix_ms() -> i64 {
	SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.map_or(0, |since| {
			i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
		})
}

/// Why a database call failed.
#[derive(Debug)]
pub enum DbError {
	/// The file couldn't be opened or set up: its directory is missing, it isn't a database, or it
	/// refused WAL mode.
	Open {
		/// The database file.
		path: PathBuf,
		/// What SQLite said.
		source: rusqlite::Error,
	},
	/// A statement failed.
	Sqlite(rusqlite::Error),
	/// Migrating failed ([`Database::migrate`]).
	Migration(MigrationError),
	/// A WAL checkpoint could not finish because another connection was still reading.
	CheckpointIncomplete {
		/// Frames written back to the database file.
		checkpointed: i64,
		/// Frames in the WAL.
		frames: i64,
	},
	/// [`Database::close`] ran: the handle takes no more work.
	Closed,
	/// The blocking task didn't finish: the closure panicked, or the runtime is shutting down.
	Task(String),
	/// A service's statement reached outside its own tables ([`ServiceDatabase`]).
	Outside {
		/// The service.
		owner: String,
		/// What it reached for, as `<type> <name>`.
		object: String,
	},
}

impl DbError {
	/// SQLite's error code, when there is one.
	#[must_use]
	pub fn code(&self) -> Option<rusqlite::ErrorCode> {
		match self {
			Self::Open { source, .. } | Self::Sqlite(source) => source.sqlite_error_code(),
			Self::Migration(error) => error
				.sqlite_error()
				.and_then(rusqlite::Error::sqlite_error_code),
			_ => None,
		}
	}

	/// `SQLITE_BUSY` or `SQLITE_LOCKED`: another connection held a lock past the busy timeout.
	#[must_use]
	pub fn is_busy(&self) -> bool {
		matches!(
			self.code(),
			Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
		)
	}

	/// A `UNIQUE`, `NOT NULL`, `CHECK` or foreign-key constraint failed.
	#[must_use]
	pub fn is_constraint(&self) -> bool {
		self.code() == Some(rusqlite::ErrorCode::ConstraintViolation)
	}

	/// `SQLITE_READONLY`: a statement tried to write on a read-only connection.
	#[must_use]
	pub fn is_read_only(&self) -> bool {
		self.code() == Some(rusqlite::ErrorCode::ReadOnly)
	}
}

impl fmt::Display for DbError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Open { path, source } => write!(f, "cannot open {}: {source}", path.display()),
			Self::Sqlite(error) => write!(f, "{error}"),
			Self::Migration(error) => write!(f, "{error}"),
			Self::CheckpointIncomplete {
				checkpointed,
				frames,
			} => write!(
				f,
				"the WAL checkpoint could not finish ({checkpointed} of {frames} frames): another connection is still reading"
			),
			Self::Closed => f.write_str("the database is closed"),
			Self::Task(error) => write!(f, "the database task did not finish: {error}"),
			Self::Outside { owner, object } => write!(
				f,
				"the {owner} service reached for {object}: a service reads and writes only tables named {owner}_…"
			),
		}
	}
}

impl std::error::Error for DbError {
	fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
		match self {
			Self::Open { source, .. } | Self::Sqlite(source) => Some(source),
			Self::Migration(error) => Some(error),
			_ => None,
		}
	}
}

impl From<rusqlite::Error> for DbError {
	fn from(error: rusqlite::Error) -> Self {
		Self::Sqlite(error)
	}
}

impl From<MigrationError> for DbError {
	fn from(error: MigrationError) -> Self {
		Self::Migration(error)
	}
}

/// How to open a [`Database`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DbOptions {
	/// Read-only connections to keep: how many reads run at once. At least one is kept.
	pub readers: usize,
}

impl Default for DbOptions {
	fn default() -> Self {
		Self {
			readers: DEFAULT_READERS,
		}
	}
}

/// What a WAL checkpoint did ([`Database::checkpoint`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Checkpoint {
	/// Whether the whole WAL went back into the database file. A read in progress keeps the
	/// checkpoint from finishing; the next one picks up where this one stopped.
	pub complete: bool,
	/// Frames in the WAL when the checkpoint ran.
	pub frames: i64,
	/// Frames written back to the database file.
	pub checkpointed: i64,
}

struct Inner {
	path: PathBuf,
	readers: usize,
	/// The writer connection; `None` once closed. The lock is fair: writes run in call order.
	writer: Arc<tokio::sync::Mutex<Option<Connection>>>,
	/// What the writer's authorizer allows right now.
	gate: Gate,
	/// One permit per read-only connection.
	permits: Arc<Semaphore>,
	/// The read-only connections not in use.
	idle: Mutex<Vec<Reader>>,
	closed: AtomicBool,
	/// Held for the whole of [`Database::close`]; `true` once it finished.
	closing: tokio::sync::Mutex<bool>,
}

/// The engine's database. Clone it freely: clones share the connections.
#[derive(Clone)]
pub struct Database {
	inner: Arc<Inner>,
}

impl fmt::Debug for Database {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Database")
			.field("path", &self.inner.path)
			.field("readers", &self.inner.readers)
			.field("closed", &self.inner.closed.load(Ordering::Acquire))
			.finish_non_exhaustive()
	}
}

/// Runs `work` with the authorizer behind `gate` confined to the tables of `owner`. A statement
/// that reached outside them fails the call whatever `work` made of it, so a write is rolled
/// back.
fn confined<T, E: From<DbError>>(
	gate: &Gate,
	connection: &Connection,
	owner: &'static str,
	work: impl FnOnce() -> Result<T, E>,
) -> Result<T, E> {
	let (result, denial) = gate.within(connection, Scope::Confined(format!("{owner}_")), work);

	match denial {
		Some(Denial::Outside(object)) => Err(DbError::Outside {
			owner: owner.to_owned(),
			object,
		}
		.into()),
		// The statement failed as not authorized: the closure's error says so
		Some(Denial::TransactionControl) | None => result,
	}
}

/// A service's handle on the engine's database: [`Database::read`] and [`Database::write`] over
/// the same connections, confined to the tables whose names start with the service's id and an
/// underscore, the prefix its migrations are held to. A statement that reads or writes any other
/// table fails with [`DbError::Outside`], and a write that did is rolled back: another service's
/// rows and the head's (the accounts, the sessions) are out of reach. Clone it freely.
///
/// A service gets one from its [`Context`](crate::service::Context). There is no other way to
/// one, and none from it to the [`Database`] it wraps.
#[derive(Clone)]
pub struct ServiceDatabase {
	db: Database,
	owner: &'static str,
}

impl fmt::Debug for ServiceDatabase {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("ServiceDatabase")
			.field("owner", &self.owner)
			.finish_non_exhaustive()
	}
}

impl ServiceDatabase {
	/// The service the handle is confined to.
	#[must_use]
	pub fn owner(&self) -> &'static str {
		self.owner
	}

	/// [`Database::read`], confined to the service's tables.
	///
	/// # Errors
	///
	/// What [`Database::read`] returns, and [`DbError::Outside`] when a statement read another
	/// table.
	pub async fn read<T, E>(
		&self,
		read: impl FnOnce(&Connection) -> Result<T, E> + Send + 'static,
	) -> Result<T, E>
	where
		T: Send + 'static,
		E: From<DbError> + Send + 'static,
	{
		self.db.read_as(Some(self.owner), read).await
	}

	/// [`Database::write`], confined to the service's tables.
	///
	/// # Errors
	///
	/// What [`Database::write`] returns, and [`DbError::Outside`] when a statement read or wrote
	/// another table: nothing of the transaction is kept then.
	pub async fn write<T, E>(
		&self,
		work: impl FnOnce(&Transaction<'_>) -> Result<T, E> + Send + 'static,
	) -> Result<T, E>
	where
		T: Send + 'static,
		E: From<DbError> + Send + 'static,
	{
		self.db.write_as(Some(self.owner), work).await
	}
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
	// A poisoned lock only means a closure panicked; the pool itself is still consistent
	mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs `work` on tokio's blocking pool.
async fn blocking<T, E>(work: impl FnOnce() -> Result<T, E> + Send + 'static) -> Result<T, E>
where
	T: Send + 'static,
	E: From<DbError> + Send + 'static,
{
	tokio::task::spawn_blocking(work)
		.await
		.map_err(|error| E::from(DbError::Task(error.to_string())))?
}

fn open_error(path: &Path) -> impl Fn(rusqlite::Error) -> DbError {
	move |source| DbError::Open {
		path: path.to_path_buf(),
		source,
	}
}

fn open_writer(path: &Path) -> Result<(Connection, Gate), DbError> {
	let failed = open_error(path);
	let mut connection = Connection::open_with_flags(
		path,
		OpenFlags::SQLITE_OPEN_READ_WRITE
			| OpenFlags::SQLITE_OPEN_CREATE
			| OpenFlags::SQLITE_OPEN_NO_MUTEX,
	)
	.map_err(&failed)?;
	connection.busy_timeout(BUSY_TIMEOUT).map_err(&failed)?;

	let mode: String = connection
		.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))
		.map_err(&failed)?;

	if !mode.eq_ignore_ascii_case("wal") {
		// A file system without shared memory (some network mounts) keeps the old mode
		return Err(failed(rusqlite::Error::SqliteFailure(
			rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
			Some(format!(
				"the file stays in journal mode {mode}: it cannot be put in WAL mode"
			)),
		)));
	}

	connection
		.pragma_update(None, "synchronous", "FULL")
		.map_err(&failed)?;
	connection
		.pragma_update(None, "foreign_keys", true)
		.map_err(&failed)?;
	let gate = Gate::install(&mut connection).map_err(&failed)?;
	Ok((connection, gate))
}

/// A read-only connection and the gate of its authorizer.
struct Reader {
	connection: Connection,
	gate: Gate,
}

fn open_reader(path: &Path) -> Result<Reader, DbError> {
	let failed = open_error(path);
	let mut connection = Connection::open_with_flags(
		path,
		OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
	)
	.map_err(&failed)?;
	connection.busy_timeout(BUSY_TIMEOUT).map_err(&failed)?;
	// A second lock on the same door: the open flag already refuses writes
	connection
		.pragma_update(None, "query_only", true)
		.map_err(&failed)?;
	let gate = Gate::install_on_reader(&mut connection).map_err(&failed)?;
	Ok(Reader { connection, gate })
}

/// `PRAGMA wal_checkpoint(<mode>)`: busy, frames in the WAL, frames checkpointed.
fn wal_checkpoint(connection: &Connection, mode: &str) -> rusqlite::Result<Checkpoint> {
	connection.query_row(&format!("PRAGMA wal_checkpoint({mode})"), [], |row| {
		Ok(Checkpoint {
			complete: row.get::<_, i64>(0)? == 0,
			frames: row.get(1)?,
			checkpointed: row.get(2)?,
		})
	})
}

impl Database {
	/// Opens the database at `path`, creating the file when there is none, puts it in WAL mode and
	/// opens its connections. Run [`migrate`](Self::migrate) next.
	///
	/// # Errors
	///
	/// [`DbError::Open`] when the file can't be opened as a WAL database.
	pub async fn open(path: impl Into<PathBuf>, options: DbOptions) -> Result<Self, DbError> {
		let path = path.into();
		let readers = options.readers.max(1);
		let file = path.clone();
		let (writer, gate, idle) = blocking(move || {
			let (writer, gate) = open_writer(&file)?;
			// The readers open now, so a file they cannot read fails the boot, not the first page
			let idle = (0..readers)
				.map(|_| open_reader(&file))
				.collect::<Result<Vec<_>, _>>()?;
			Ok::<_, DbError>((writer, gate, idle))
		})
		.await?;

		Ok(Self {
			inner: Arc::new(Inner {
				path,
				readers,
				writer: Arc::new(tokio::sync::Mutex::new(Some(writer))),
				gate,
				permits: Arc::new(Semaphore::new(readers)),
				idle: Mutex::new(idle),
				closed: AtomicBool::new(false),
				closing: tokio::sync::Mutex::new(false),
			}),
		})
	}

	/// The database file.
	#[must_use]
	pub fn path(&self) -> &Path {
		&self.inner.path
	}

	fn is_closed(&self) -> bool {
		self.inner.closed.load(Ordering::Acquire)
	}

	/// Runs `read` on a read-only connection, on a blocking thread. Waits while every reader is
	/// busy.
	///
	/// # Errors
	///
	/// The closure's own error, [`DbError::Closed`] after [`close`](Self::close), or
	/// [`DbError::Task`] when the closure panicked.
	pub async fn read<T, E>(
		&self,
		read: impl FnOnce(&Connection) -> Result<T, E> + Send + 'static,
	) -> Result<T, E>
	where
		T: Send + 'static,
		E: From<DbError> + Send + 'static,
	{
		self.read_as(None, read).await
	}

	/// [`read`](Self::read), confined to the tables of `owner` when one is given.
	async fn read_as<T, E>(
		&self,
		owner: Option<&'static str>,
		read: impl FnOnce(&Connection) -> Result<T, E> + Send + 'static,
	) -> Result<T, E>
	where
		T: Send + 'static,
		E: From<DbError> + Send + 'static,
	{
		if self.is_closed() {
			return Err(DbError::Closed.into());
		}

		// Owned, and moved into the blocking task: a caller that stops waiting doesn't free the
		// connection while the closure still uses it
		let permit = Arc::clone(&self.inner.permits)
			.acquire_owned()
			.await
			.map_err(|_| DbError::Closed)?;
		let inner = Arc::clone(&self.inner);

		blocking(move || {
			let _permit = permit;

			// A read that waited for its turn while the database closed doesn't start any more
			if inner.closed.load(Ordering::Acquire) {
				return Err(DbError::Closed.into());
			}

			let pooled = lock(&inner.idle).pop();
			let reader = match pooled {
				Some(reader) => reader,
				// The one that was here was dropped below
				None => open_reader(&inner.path)?,
			};
			let result = match owner {
				None => read(&reader.connection),
				Some(owner) => confined(&reader.gate, &reader.connection, owner, || {
					read(&reader.connection)
				}),
			};

			// A connection a closure left inside a transaction would pin an old snapshot for the
			// next caller: it is dropped, and the next read opens a fresh one
			if reader.connection.is_autocommit() {
				lock(&inner.idle).push(reader);
			}

			result
		})
		.await
	}

	/// Runs `work` on the writer connection, outside any transaction: for what can't run in one
	/// (the migrator's own transactions, checkpoints). Calls run one at a time, in call order.
	async fn with_writer<T, E>(
		&self,
		work: impl FnOnce(&mut Connection) -> Result<T, E> + Send + 'static,
	) -> Result<T, E>
	where
		T: Send + 'static,
		E: From<DbError> + Send + 'static,
	{
		if self.is_closed() {
			return Err(DbError::Closed.into());
		}

		// Owned, and moved into the blocking task, as the readers' permit is
		let mut slot = Arc::clone(&self.inner.writer).lock_owned().await;
		let inner = Arc::clone(&self.inner);

		blocking(move || {
			// A write that waited for its turn while the database closed doesn't start any more
			if inner.closed.load(Ordering::Acquire) {
				return Err(DbError::Closed.into());
			}

			let connection = slot.as_mut().ok_or(DbError::Closed)?;
			let result = work(connection);

			if !connection.is_autocommit() {
				// Never let a transaction a closure left open reach the next caller
				let _ = connection.execute_batch("ROLLBACK");
			}

			result
		})
		.await
	}

	/// Runs `work` in one `BEGIN IMMEDIATE` transaction on the writer, on a blocking thread:
	/// committed when it returns `Ok`, rolled back when it returns `Err` or panics. Writes run one
	/// at a time, in call order, so keep each one short. The closure can't end or restart the
	/// transaction itself: a `COMMIT`, `ROLLBACK`, `BEGIN` or savepoint statement fails. When
	/// SQLite ends it for the closure (a conflict under `OR ROLLBACK`), nothing the closure writes
	/// after that is kept either, and the call fails.
	///
	/// # Errors
	///
	/// The closure's own error, the commit's, [`DbError::Closed`] after [`close`](Self::close), or
	/// [`DbError::Task`] when the closure panicked.
	pub async fn write<T, E>(
		&self,
		work: impl FnOnce(&Transaction<'_>) -> Result<T, E> + Send + 'static,
	) -> Result<T, E>
	where
		T: Send + 'static,
		E: From<DbError> + Send + 'static,
	{
		self.write_as(None, work).await
	}

	/// [`write`](Self::write), confined to the tables of `owner` when one is given.
	async fn write_as<T, E>(
		&self,
		owner: Option<&'static str>,
		work: impl FnOnce(&Transaction<'_>) -> Result<T, E> + Send + 'static,
	) -> Result<T, E>
	where
		T: Send + 'static,
		E: From<DbError> + Send + 'static,
	{
		let gate = self.inner.gate.clone();

		self.with_writer(move |connection| {
			let transaction = connection
				.transaction_with_behavior(TransactionBehavior::Immediate)
				.map_err(|error| E::from(DbError::from(error)))?;
			// The closure gets the transaction, never its end: only this wrapper commits, and what
			// rolls back when the closure fails is everything it did
			let value = match owner {
				None => {
					gate.within(&transaction, Scope::Callback, || work(&transaction))
						.0
				}
				Some(owner) => confined(&gate, &transaction, owner, || work(&transaction)),
			}?;
			transaction
				.commit()
				.map_err(|error| E::from(DbError::from(error)))?;
			Ok(value)
		})
		.await
	}

	/// This database as the service `owner` gets it: confined to the tables whose names start
	/// with `<owner>_`. Only the head's service registry hands one out, for an id it has checked.
	pub(crate) fn confined_to(&self, owner: &'static str) -> ServiceDatabase {
		ServiceDatabase {
			db: self.clone(),
			owner,
		}
	}

	/// This database as the service `owner` gets it, for a service's tests of its own tables.
	/// The `test-support` feature gates it, and only `[dev-dependencies]` turn that feature on, so
	/// no shipped binary holds this function.
	#[cfg(feature = "test-support")]
	#[must_use]
	pub fn confined_for_tests(&self, owner: &'static str) -> ServiceDatabase {
		self.confined_to(owner)
	}

	/// Applies every migration the database doesn't have yet: the head's own set first, then each
	/// of `services` in the order given. See [`migrate`] for the rules.
	///
	/// # Errors
	///
	/// [`DbError::Migration`] when a set is malformed, the database is ahead of this binary, a
	/// recorded migration changed, or a migration fails. The failing migration leaves no trace and
	/// none after it runs; those before it stay applied.
	pub async fn migrate(&self, services: &[MigrationSet]) -> Result<MigrationReport, DbError> {
		let mut sets = vec![migrate::CORE];
		sets.extend_from_slice(services);

		let gate = self.inner.gate.clone();

		self.with_writer(move |connection| Ok(migrate::run(connection, &gate, &sets, unix_ms)?))
			.await
	}

	/// Runs `PRAGMA optimize` on the writer, so the query planner's statistics follow the data.
	///
	/// # Errors
	///
	/// When the pragma fails, or the database is closed.
	pub async fn optimize(&self) -> Result<(), DbError> {
		self.with_writer(|connection| Ok(connection.execute_batch(OPTIMIZE)?))
			.await
	}

	/// Folds the WAL back into the database file and truncates it, without waiting for readers: a
	/// read in progress leaves the checkpoint incomplete ([`Checkpoint::complete`]), which is not an
	/// error here.
	///
	/// # Errors
	///
	/// When the pragma fails, or the database is closed.
	pub async fn checkpoint(&self) -> Result<Checkpoint, DbError> {
		self.with_writer(|connection| {
			// What it can do without stopping anyone
			wal_checkpoint(connection, "PASSIVE")?;

			// TRUNCATE holds the write lock while it waits for readers: with no timeout it gives up
			// at once instead of stalling every write behind it
			connection.busy_timeout(Duration::ZERO)?;
			let truncated = wal_checkpoint(connection, "TRUNCATE");
			connection.busy_timeout(BUSY_TIMEOUT)?;

			match truncated {
				Ok(checkpoint) => Ok(checkpoint),
				// With no timeout, a lock in the way is an answer rather than a failure
				Err(error)
					if matches!(
						error.sqlite_error_code(),
						Some(
							rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
						)
					) =>
				{
					Ok(Checkpoint {
						complete: false,
						frames: 0,
						checkpointed: 0,
					})
				}
				Err(error) => Err(error.into()),
			}
		})
		.await
	}

	/// Copies the database into `dir` as a verified, dated backup and keeps the newest `keep`
	/// ([`backup`]).
	///
	/// # Errors
	///
	/// See [`BackupError`]. A copy that fails is deleted; no earlier backup is touched then.
	pub async fn backup(&self, dir: &Path, keep: usize) -> Result<BackupReport, BackupError> {
		backup::run(self, dir, keep, unix_ms(), || false).await
	}

	/// Closes the database, in order: stops taking work, waits for the reads and the write in
	/// progress, checkpoints the WAL, closes the readers, closes the writer. Later calls on any
	/// clone fail with [`DbError::Closed`]. Closing twice is harmless: the second call waits for the
	/// first and returns `Ok`.
	///
	/// # Errors
	///
	/// When the checkpoint could not finish or a connection reported an error while closing. Every
	/// connection is closed all the same.
	pub async fn close(&self) -> Result<(), DbError> {
		let mut closing = self.inner.closing.lock().await;

		if *closing {
			return Ok(());
		}

		// 1. No new work: a call that hasn't started its closure fails with `Closed`
		self.inner.closed.store(true, Ordering::Release);

		// 2. The reads in progress finish: every permit is back
		let readers = u32::try_from(self.inner.readers).unwrap_or(u32::MAX);
		let permits = self.inner.permits.acquire_many(readers).await;
		self.inner.permits.close();
		drop(permits);

		// 3. The write in progress finishes
		let mut slot = Arc::clone(&self.inner.writer).lock_owned().await;
		let inner = Arc::clone(&self.inner);
		let outcome = blocking(move || {
			let writer = slot.take();
			let readers = std::mem::take(&mut *lock(&inner.idle));
			let mut outcome = Ok(());
			let mut keep_first = |result: Result<(), DbError>| {
				if outcome.is_ok() {
					outcome = result;
				}
			};

			// 4. The checkpoint, while the writer is still open
			if let Some(writer) = &writer {
				keep_first(
					wal_checkpoint(writer, "TRUNCATE")
						.map_err(DbError::from)
						.and_then(|checkpoint| {
							if checkpoint.complete {
								Ok(())
							} else {
								Err(DbError::CheckpointIncomplete {
									checkpointed: checkpoint.checkpointed,
									frames: checkpoint.frames,
								})
							}
						}),
				);
			}

			// 5. The readers
			for reader in readers {
				keep_first(reader.connection.close().map_err(|(_, error)| error.into()));
			}

			// 6. The writer, last: closing the last connection removes the WAL
			if let Some(writer) = writer {
				keep_first(writer.close().map_err(|(_, error)| error.into()));
			}

			outcome
		})
		.await;

		*closing = true;
		outcome
	}
}
