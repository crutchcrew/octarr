//! The migrator: numbered `.sql` files, embedded in the binary at compile time, applied in order.
//!
//! # Declaring a set
//!
//! Migrations come in sets, one per owner: the head (`core`) and each service under its id. A
//! service keeps its files beside the code and lists them, in order, in one constant:
//!
//! ```ignore
//! use octarr_core::db::MigrationSet;
//! use octarr_core::migration;
//!
//! /// `src/migrations/0001_init.sql`, `src/migrations/0002_attempts.sql`, beside this file.
//! pub const MIGRATIONS: MigrationSet = MigrationSet::new(
//!     "healer",
//!     &[
//!         migration!("migrations/0001_init.sql"),
//!         migration!("migrations/0002_attempts.sql"),
//!     ],
//! );
//! ```
//!
//! The engine passes every service's set to [`Database::migrate`](super::Database::migrate), which
//! runs the head's own set first.
//!
//! # The rules
//!
//! - **Files.** A file is named `<number>_<name>.sql` (`0001_init.sql`): the number is the version,
//!   the name is lowercase letters, digits and underscores. A set's versions are `1, 2, 3, …` in
//!   the order listed, with no gaps. A file holds any number of statements, but no `BEGIN`,
//!   `COMMIT`, `ROLLBACK` or savepoint of its own: SQLite's authorizer refuses them before they
//!   run ([`MigrationError::TransactionControl`]).
//! - **The record.** [`MIGRATIONS_TABLE`] has one row per applied migration: owner, version, name,
//!   the SHA-256 of the file's text, and the time it was applied.
//! - **One transaction each.** A migration runs in its own `BEGIN IMMEDIATE` transaction, and the
//!   check that it isn't applied yet runs inside it. A migration that fails is rolled back whole
//!   and stops the sequence: nothing after it runs.
//! - **Never edit an applied migration.** A recorded migration whose checksum no longer matches the
//!   embedded file is refused ([`MigrationError::ChecksumChanged`]): write a new migration instead.
//! - **Never run an old binary on a new database.** A database that records a version, or an
//!   owner, this binary doesn't know is refused ([`MigrationError::UnknownVersion`]). Both checks run
//!   before anything is applied.
//! - **A service stays in its prefix.** A service's migration may create, change or drop only
//!   tables, indexes, triggers and views whose names start with `<owner>_`, on tables that do too,
//!   and may insert, update and delete rows only in such tables. Nothing of it may be in `temp` or
//!   in an attached database, and it runs no `PRAGMA` and no `ANALYZE`. It reads no table but its
//!   own either, and SQLite's shared tables (`sqlite_sequence`, the statistics) only as the
//!   bookkeeping of a schema change of its own. It makes no table from a query (`CREATE TABLE …
//!   AS SELECT`): it creates the table, then fills it. SQLite's authorizer refuses a statement that
//!   breaks the rule before it runs. The schema is also compared before and after, inside the
//!   transaction, which catches what the authorizer isn't told: the new name of a renamed table.
//!   Either way the migration is rolled back ([`MigrationError::OutsidePrefix`]). The head's own
//!   set is exempt. Names are compared as written: use lowercase.
//! - **Foreign keys.** They are off while a migration runs (rebuilding a table needs that, and the
//!   pragma can't change inside a transaction). Each migration must leave `PRAGMA
//!   foreign_key_check` clean, or it is rolled back ([`MigrationError::ForeignKeys`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use rusqlite::fallible_iterator::FallibleIterator as _;
use rusqlite::{Batch, Connection, OptionalExtension as _, TransactionBehavior};
use sha2::{Digest as _, Sha256};

use super::guard::{Denial, Gate, Scope};

/// The owner of the head's own migrations and jobs.
pub const CORE_OWNER: &str = "core";

/// The table that records every applied migration.
pub const MIGRATIONS_TABLE: &str = "schema_migrations";

const CREATE_MIGRATIONS_TABLE: &str = "CREATE TABLE IF NOT EXISTS schema_migrations (
	owner TEXT NOT NULL,
	version INTEGER NOT NULL,
	name TEXT NOT NULL,
	checksum TEXT NOT NULL,
	applied_at INTEGER NOT NULL,
	PRIMARY KEY (owner, version)
) STRICT, WITHOUT ROWID";

/// The head's own set.
pub(crate) const CORE: MigrationSet = MigrationSet::new(
	CORE_OWNER,
	&[
		crate::migration!("migrations/0001_init.sql"),
		crate::migration!("migrations/0002_auth.sql"),
		crate::migration!("migrations/0003_api_tokens.sql"),
		crate::migration!("migrations/0004_action_kernel.sql"),
		crate::migration!("migrations/0005_decision_successor.sql"),
		crate::migration!("migrations/0006_saved_apps.sql"),
	],
);

/// Embeds one migration file, by its path relative to the file that calls the macro.
///
/// ```ignore
/// migration!("migrations/0001_init.sql")
/// ```
#[macro_export]
macro_rules! migration {
	($file:literal) => {
		$crate::db::Migration::new($file, ::core::include_str!($file))
	};
}

/// One embedded migration file. Build it with [`migration!`](crate::migration).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Migration {
	file: &'static str,
	sql: &'static str,
}

impl Migration {
	/// A migration from its file name (`0001_init.sql`, with or without directories in front) and
	/// its text. The name is checked when the set is applied.
	#[must_use]
	pub const fn new(file: &'static str, sql: &'static str) -> Self {
		Self { file, sql }
	}

	/// The file's path as it was given.
	#[must_use]
	pub const fn file(&self) -> &'static str {
		self.file
	}

	/// The file's text.
	#[must_use]
	pub const fn sql(&self) -> &'static str {
		self.sql
	}
}

/// The migrations of one owner, in order. A service declares one as a constant (module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MigrationSet {
	owner: &'static str,
	migrations: &'static [Migration],
}

impl MigrationSet {
	/// The set of `owner` (a service's id: a lowercase letter, then lowercase letters and digits).
	/// The owner and the files' names are checked when the set is applied.
	#[must_use]
	pub const fn new(owner: &'static str, migrations: &'static [Migration]) -> Self {
		Self { owner, migrations }
	}

	/// The owner's id.
	#[must_use]
	pub const fn owner(&self) -> &'static str {
		self.owner
	}

	/// The migrations, in order.
	#[must_use]
	pub const fn migrations(&self) -> &'static [Migration] {
		self.migrations
	}
}

/// One migration a run applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedMigration {
	/// The set's owner.
	pub owner: String,
	/// The file's number.
	pub version: u32,
	/// The file's name, without its number and extension.
	pub name: String,
}

impl fmt::Display for AppliedMigration {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "{} {:04}_{}", self.owner, self.version, self.name)
	}
}

/// What a run did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MigrationReport {
	/// The migrations applied now, in order.
	pub applied: Vec<AppliedMigration>,
	/// How many the database had already.
	pub already: usize,
}

/// Why migrating failed.
#[derive(Debug)]
pub enum MigrationError {
	/// A set's owner isn't a valid id, is the head's own, or is declared twice.
	BadOwner {
		/// The owner as declared.
		owner: String,
		/// What is wrong with it.
		reason: &'static str,
	},
	/// A file isn't named `<number>_<name>.sql`, or its number is out of sequence.
	BadFile {
		/// The set's owner.
		owner: String,
		/// The file as declared.
		file: String,
		/// What is wrong with it.
		reason: String,
	},
	/// The database records a migration this binary doesn't have: a newer octarr wrote it.
	UnknownVersion {
		/// The recorded owner.
		owner: String,
		/// The recorded version.
		version: u32,
		/// The newest version of that owner this binary has; 0 when it has none.
		known: u32,
	},
	/// The database records versions of an owner with one missing in between.
	Gap {
		/// The recorded owner.
		owner: String,
		/// The version that should be recorded and isn't.
		missing: u32,
	},
	/// A recorded migration's text changed after it was applied.
	ChecksumChanged {
		/// The migration.
		migration: AppliedMigration,
		/// The checksum the database recorded.
		recorded: String,
		/// The checksum of the embedded file.
		embedded: String,
	},
	/// A statement of a migration failed.
	Statement {
		/// The migration.
		migration: AppliedMigration,
		/// What SQLite said.
		source: rusqlite::Error,
	},
	/// A migration tried to control its own transaction: a `BEGIN`, `COMMIT`, `ROLLBACK` or
	/// savepoint statement in the file.
	TransactionControl {
		/// The migration.
		migration: AppliedMigration,
	},
	/// A service's migration reached outside its `<owner>_` prefix: a schema change or a data write
	/// on another owner's object, something in `temp`, a `PRAGMA`.
	OutsidePrefix {
		/// The migration.
		migration: AppliedMigration,
		/// The objects, as `<type> <name>`.
		objects: Vec<String>,
	},
	/// A migration left rows that violate a foreign key.
	ForeignKeys {
		/// The migration.
		migration: AppliedMigration,
		/// The first violations, described.
		violations: Vec<String>,
	},
	/// Reading or recording the applied migrations failed.
	Sqlite(rusqlite::Error),
}

impl MigrationError {
	/// The SQLite error behind this one, if any.
	#[must_use]
	pub fn sqlite_error(&self) -> Option<&rusqlite::Error> {
		match self {
			Self::Statement { source, .. } | Self::Sqlite(source) => Some(source),
			_ => None,
		}
	}
}

impl fmt::Display for MigrationError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::BadOwner { owner, reason } => {
				write!(f, "migration set {owner:?}: {reason}")
			}
			Self::BadFile {
				owner,
				file,
				reason,
			} => write!(f, "migration {file:?} of {owner}: {reason}"),
			Self::UnknownVersion {
				owner,
				version,
				known: 0,
			} => write!(
				f,
				"the database has migration {version} of {owner}, which this binary doesn't know at all: it was written by a newer octarr. Run that version, or restore a backup taken before the upgrade"
			),
			Self::UnknownVersion {
				owner,
				version,
				known,
			} => write!(
				f,
				"the database has migration {version} of {owner}, but this binary only knows up to {known}: it was written by a newer octarr. Run that version, or restore a backup taken before the upgrade"
			),
			Self::Gap { owner, missing } => write!(
				f,
				"the database records later migrations of {owner} but not migration {missing}: {MIGRATIONS_TABLE} was edited by hand"
			),
			Self::ChecksumChanged {
				migration,
				recorded,
				embedded,
			} => write!(
				f,
				"migration {migration} changed after it was applied (recorded checksum {recorded}, this binary has {embedded}): an applied migration is never edited, add a new one instead"
			),
			Self::Statement { migration, source } => {
				write!(f, "migration {migration} failed: {source}")
			}
			Self::TransactionControl { migration } => write!(
				f,
				"migration {migration} tried to control its own transaction: a migration file holds no BEGIN, COMMIT, ROLLBACK or savepoint"
			),
			Self::OutsidePrefix { migration, objects } => write!(
				f,
				"migration {migration} touched {} outside its prefix: a service's tables, indexes, triggers and views are named {}_…, on tables named the same way, and it writes to no others",
				objects.join(", "),
				migration.owner
			),
			Self::ForeignKeys {
				migration,
				violations,
			} => write!(
				f,
				"migration {migration} left foreign key violations: {}",
				violations.join("; ")
			),
			Self::Sqlite(error) => write!(f, "{error}"),
		}
	}
}

impl std::error::Error for MigrationError {
	fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
		self.sqlite_error()
			.map(|error| error as &(dyn std::error::Error + 'static))
	}
}

impl From<rusqlite::Error> for MigrationError {
	fn from(error: rusqlite::Error) -> Self {
		Self::Sqlite(error)
	}
}

/// Whether `id` can own migrations and jobs: a lowercase letter, then lowercase letters and
/// digits. No underscore, so one owner's `<owner>_` prefix never covers another's.
pub(crate) fn is_owner_id(id: &str) -> bool {
	let mut bytes = id.bytes();

	bytes.next().is_some_and(|first| first.is_ascii_lowercase())
		&& bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

/// A migration ready to apply.
struct Planned {
	id: AppliedMigration,
	checksum: String,
	sql: &'static str,
}

/// A set ready to apply.
struct Plan {
	owner: &'static str,
	migrations: Vec<Planned>,
}

/// SHA-256 of the text, lowercase hex. Line endings are normalized first, so a checkout that
/// rewrites them doesn't look like an edit.
fn checksum(sql: &str) -> String {
	const HEX: &[u8; 16] = b"0123456789abcdef";
	let normalized = sql.replace("\r\n", "\n");

	Sha256::digest(normalized.as_bytes())
		.iter()
		.fold(String::with_capacity(64), |mut hex, byte| {
			hex.push(char::from(HEX[usize::from(byte >> 4)]));
			hex.push(char::from(HEX[usize::from(byte & 0x0f)]));
			hex
		})
}

/// The version and name in `<number>_<name>.sql`.
fn parse_file(file: &str) -> Result<(u32, &str), String> {
	let base = file.rsplit('/').next().unwrap_or(file);
	let stem = base
		.strip_suffix(".sql")
		.ok_or("the file name doesn't end in .sql")?;
	let (number, name) = stem
		.split_once('_')
		.ok_or("the file isn't named <number>_<name>.sql")?;

	if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
		return Err("the file name doesn't start with a number".to_owned());
	}

	if name.is_empty()
		|| !name
			.bytes()
			.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
	{
		return Err(
			"the name after the number must be lowercase letters, digits and underscores"
				.to_owned(),
		);
	}

	let version = number
		.parse::<u32>()
		.map_err(|_| "the number is too large".to_owned())?;
	Ok((version, name))
}

/// Checks the sets and their files before the database is touched.
fn plan(sets: &[MigrationSet]) -> Result<Vec<Plan>, MigrationError> {
	let mut seen = BTreeSet::new();
	let mut plans = Vec::with_capacity(sets.len());

	for (index, set) in sets.iter().enumerate() {
		let bad_owner = |reason| MigrationError::BadOwner {
			owner: set.owner.to_owned(),
			reason,
		};

		if !is_owner_id(set.owner) {
			return Err(bad_owner(
				"an owner is a lowercase letter, then lowercase letters and digits",
			));
		}

		// The head's set is the first one, added by `Database::migrate` itself
		if (set.owner == CORE_OWNER) != (index == 0) {
			return Err(bad_owner("the owner \"core\" is the head's own"));
		}

		if set.owner == "sqlite" {
			return Err(bad_owner("the prefix sqlite_ is SQLite's own"));
		}

		if !seen.insert(set.owner) {
			return Err(bad_owner("the owner is declared twice"));
		}

		let mut migrations = Vec::with_capacity(set.migrations.len());

		for (position, migration) in set.migrations.iter().enumerate() {
			let bad_file = |reason: String| MigrationError::BadFile {
				owner: set.owner.to_owned(),
				file: migration.file.to_owned(),
				reason,
			};
			let (version, name) = parse_file(migration.file).map_err(&bad_file)?;
			let expected = u32::try_from(position + 1).unwrap_or(u32::MAX);

			if version != expected {
				return Err(bad_file(format!(
					"it is number {version} where number {expected} is expected: a set's files are numbered 1, 2, 3, … in the order listed"
				)));
			}

			migrations.push(Planned {
				id: AppliedMigration {
					owner: set.owner.to_owned(),
					version,
					name: name.to_owned(),
				},
				checksum: checksum(migration.sql),
				sql: migration.sql,
			});
		}

		plans.push(Plan {
			owner: set.owner,
			migrations,
		});
	}

	Ok(plans)
}

/// Refuses a database that is ahead of this binary or whose recorded migrations changed, before
/// anything is applied.
fn preflight(connection: &Connection, plans: &[Plan]) -> Result<(), MigrationError> {
	let mut statement = connection.prepare(&format!(
		"SELECT owner, version, checksum FROM {MIGRATIONS_TABLE} ORDER BY owner, version"
	))?;
	let recorded = statement
		.query_map([], |row| {
			Ok((
				row.get::<_, String>(0)?,
				row.get::<_, u32>(1)?,
				row.get::<_, String>(2)?,
			))
		})?
		.collect::<Result<Vec<_>, _>>()?;
	let mut expected: BTreeMap<&str, u32> = BTreeMap::new();

	for (owner, version, recorded_checksum) in &recorded {
		let known = plans
			.iter()
			.find(|plan| plan.owner == owner)
			.map_or(&[][..], |plan| plan.migrations.as_slice());
		let position = usize::try_from(*version)
			.unwrap_or(usize::MAX)
			.wrapping_sub(1);

		let Some(planned) = known.get(position) else {
			return Err(MigrationError::UnknownVersion {
				owner: owner.clone(),
				version: *version,
				known: u32::try_from(known.len()).unwrap_or(u32::MAX),
			});
		};

		// Rows come in version order: each owner's must be 1, 2, 3, …
		let next = expected.entry(owner.as_str()).or_insert(1);

		if version != next {
			return Err(MigrationError::Gap {
				owner: owner.clone(),
				missing: *next,
			});
		}

		*next += 1;

		if *recorded_checksum != planned.checksum {
			return Err(MigrationError::ChecksumChanged {
				migration: planned.id.clone(),
				recorded: recorded_checksum.clone(),
				embedded: planned.checksum.clone(),
			});
		}
	}

	Ok(())
}

/// Every schema object: its type and name, then its table and its SQL.
type Schema = BTreeMap<(String, String), (String, String)>;

fn schema(connection: &Connection) -> rusqlite::Result<Schema> {
	connection
		.prepare("SELECT type, name, tbl_name, coalesce(sql, '') FROM sqlite_schema")?
		.query_map([], |row| {
			Ok(((row.get(0)?, row.get(1)?), (row.get(2)?, row.get(3)?)))
		})?
		.collect()
}

/// Whether an object named `name`, on table `table`, is inside `prefix`.
fn within_prefix(prefix: &str, name: &str, table: &str) -> bool {
	if name.starts_with("sqlite_") {
		// SQLite's own bookkeeping: an automatic index follows its table; `sqlite_sequence` and the
		// statistics tables belong to no one
		return name == table || table.starts_with(prefix);
	}

	name.starts_with(prefix) && table.starts_with(prefix)
}

/// The objects that differ between the two schemas and are outside `<owner>_`.
fn outside_prefix(owner: &str, before: &Schema, after: &Schema) -> Vec<String> {
	let prefix = format!("{owner}_");
	let keys: BTreeSet<_> = before.keys().chain(after.keys()).collect();

	keys.into_iter()
		.filter(|key| before.get(*key) != after.get(*key))
		.filter(|key| {
			[before.get(*key), after.get(*key)]
				.into_iter()
				.flatten()
				.any(|(table, _)| !within_prefix(&prefix, &key.1, table))
		})
		.map(|(kind, name)| format!("{kind} {name}"))
		.collect()
}

/// The first rows `PRAGMA foreign_key_check` reports, described.
fn foreign_key_violations(connection: &Connection) -> rusqlite::Result<Vec<String>> {
	connection
		.prepare("PRAGMA foreign_key_check")?
		.query_map([], |row| {
			let table: String = row.get(0)?;
			let rowid: Option<i64> = row.get(1)?;
			let parent: String = row.get(2)?;
			Ok(format!(
				"{table} row {} references a missing {parent}",
				rowid.map_or_else(|| "?".to_owned(), |rowid| rowid.to_string())
			))
		})?
		.take(10)
		.collect()
}

/// Runs the statements of `sql` one by one, as `execute_batch` does, telling `gate` where each
/// starts: SQLite's bookkeeping for a schema change is allowed within that statement only.
fn each_statement(connection: &Connection, gate: &Gate, sql: &str) -> rusqlite::Result<()> {
	let mut batch = Batch::new(connection, sql);

	loop {
		// Before the statement is compiled: the authorizer is asked about it then
		gate.next_statement();

		let Some(mut statement) = batch.next()? else {
			return Ok(());
		};

		statement.raw_query().next()?;
	}
}

/// Applies one migration in its own transaction. `false` when the database had it already.
fn apply(
	connection: &mut Connection,
	gate: &Gate,
	owner: &str,
	planned: &Planned,
	now_ms: i64,
) -> Result<bool, MigrationError> {
	let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
	// Inside the transaction: nothing can apply it between this check and the commit
	let recorded: Option<String> = transaction
		.query_row(
			&format!("SELECT checksum FROM {MIGRATIONS_TABLE} WHERE owner = ?1 AND version = ?2"),
			rusqlite::params![owner, planned.id.version],
			|row| row.get(0),
		)
		.optional()?;

	if let Some(recorded) = recorded {
		if recorded != planned.checksum {
			return Err(MigrationError::ChecksumChanged {
				migration: planned.id.clone(),
				recorded,
				embedded: planned.checksum.clone(),
			});
		}

		return Ok(false);
	}

	// The head's own set is exempt from the prefix rule
	let (scope, before) = if owner == CORE_OWNER {
		(Scope::Callback, None)
	} else {
		(
			Scope::Service(format!("{owner}_")),
			Some(schema(&transaction)?),
		)
	};

	match gate.within(&transaction, scope, || {
		each_statement(&transaction, gate, planned.sql)
	}) {
		(_, Some(Denial::TransactionControl)) => {
			return Err(MigrationError::TransactionControl {
				migration: planned.id.clone(),
			});
		}
		(_, Some(Denial::Outside(object))) => {
			return Err(MigrationError::OutsidePrefix {
				migration: planned.id.clone(),
				objects: vec![object],
			});
		}
		(Err(source), None) => {
			return Err(MigrationError::Statement {
				migration: planned.id.clone(),
				source,
			});
		}
		(Ok(()), None) => {}
	}

	if let Some(before) = before {
		let objects = outside_prefix(owner, &before, &schema(&transaction)?);

		if !objects.is_empty() {
			return Err(MigrationError::OutsidePrefix {
				migration: planned.id.clone(),
				objects,
			});
		}
	}

	let violations = foreign_key_violations(&transaction)?;

	if !violations.is_empty() {
		return Err(MigrationError::ForeignKeys {
			migration: planned.id.clone(),
			violations,
		});
	}

	transaction.execute(
		&format!(
			"INSERT INTO {MIGRATIONS_TABLE} (owner, version, name, checksum, applied_at) VALUES (?1, ?2, ?3, ?4, ?5)"
		),
		rusqlite::params![
			owner,
			planned.id.version,
			planned.id.name,
			planned.checksum,
			now_ms
		],
	)?;
	transaction.commit()?;
	Ok(true)
}

/// Applies what the database lacks of `sets`, the head's set first. `now_ms` is the clock
/// `applied_at` is read from.
pub(crate) fn run(
	connection: &mut Connection,
	gate: &Gate,
	sets: &[MigrationSet],
	now_ms: impl Fn() -> i64,
) -> Result<MigrationReport, MigrationError> {
	let plans = plan(sets)?;

	connection.execute_batch(CREATE_MIGRATIONS_TABLE)?;
	preflight(connection, &plans)?;

	// Off while migrating (module docs); each migration checks its own foreign keys
	connection.pragma_update(None, "foreign_keys", false)?;

	let outcome = (|| -> Result<MigrationReport, MigrationError> {
		let mut report = MigrationReport::default();

		for plan in &plans {
			for planned in &plan.migrations {
				if apply(connection, gate, plan.owner, planned, now_ms())? {
					report.applied.push(planned.id.clone());
				} else {
					report.already += 1;
				}
			}
		}

		Ok(report)
	})();

	// Back on whatever happened: the connection goes on serving writes
	let restored = connection.pragma_update(None, "foreign_keys", true);
	let report = outcome?;
	restored?;
	Ok(report)
}

#[cfg(test)]
mod tests;
