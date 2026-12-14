//! The authorizer: what the SQL of a write closure, of a migration or of a service may not do.
//!
//! SQLite asks the authorizer about every statement while it is compiled, so a refusal comes
//! before the statement changes anything. One authorizer stays on the writer for its whole life;
//! the [`Gate`] says which rule it applies right now. Every reader has one too, for the reads of
//! a service ([`Scope::Confined`]): the rest of the time it lets everything through.
//!
//! Because the authorizer only sees a statement while it is compiled, a statement compiled under
//! one scope must never run under another: rusqlite keeps the statements of `prepare_cached` on
//! the connection, so [`Gate::within`] empties that cache when it enters a scope and when it
//! leaves it.
//!
//! The authorizer is not asked when SQLite ends a transaction on its own: a conflict under
//! `OR ROLLBACK`, a trigger's `RAISE(ROLLBACK)`. The statements after that would each commit by
//! themselves. So a commit hook stays on the writer beside the authorizer, and while the gate is
//! not the engine's it turns every commit into a rollback: whatever happened to the transaction,
//! nothing a closure or a migration wrote is kept unless the engine's own `COMMIT` keeps it.
//!
//! # SQLite's own tables
//!
//! A schema change compiles statements of its own on SQLite's tables, and the authorizer is
//! asked about those as if they were written out: `CREATE TABLE` inserts into `sqlite_schema`, an
//! `AUTOINCREMENT` table makes `sqlite_sequence`, `DROP TABLE` deletes its rows from
//! `sqlite_sequence` and the statistics, a rename rewrites both. They are told apart from the
//! same SQL written by a service by when they come: a service's migration may touch
//! `sqlite_sequence` and the statistics only within a statement that already made a schema change
//! of its own ([`Gate::next_statement`] marks where a statement starts), only the columns that
//! bookkeeping touches, and read them only in the `WHERE` of SQLite's own delete or update, which
//! is asked about right before. A query of the service's own inside a schema change
//! (`CREATE TABLE … AS SELECT`) would be compiled while that window is open, so a migration may not
//! make a table from a query: it creates the table, then fills it. The schema tables may be written in a migration because SQLite itself
//! refuses a write of them that is not its own while `writable_schema` is off, and no service may
//! run a `PRAGMA`. A service's code at run time gets none of it: no schema change, no table of
//! SQLite's.

use std::sync::{Arc, Mutex};

use rusqlite::Connection;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

use super::lock;

/// Whose SQL the writer is running.
#[derive(Debug, Default)]
pub(crate) enum Scope {
	/// The database's own code: it begins, commits and rolls back.
	#[default]
	Engine,
	/// A write closure, or a migration of the head: anything but transaction control.
	Callback,
	/// A service's migration: no transaction control, and schema changes and data writes only on
	/// objects of `main` whose names start with this prefix (`<owner>_`).
	Service(String),
	/// A service's read or write while the engine runs: what its migrations may do, and reads
	/// only of tables whose names start with this prefix too. No other owner's rows are in reach,
	/// the head's among them.
	Confined(String),
}

/// Why the authorizer refused a statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Denial {
	/// A `BEGIN`, `COMMIT`, `ROLLBACK`, `SAVEPOINT` or `RELEASE`.
	TransactionControl,
	/// A service's migration, read or write reached outside its prefix: the object, as
	/// `<type> <name>`.
	Outside(String),
}

#[derive(Debug, Default)]
struct State {
	scope: Scope,
	/// The first refusal since the scope was entered.
	denied: Option<Denial>,
	/// What the statement being compiled did so far that SQLite's bookkeeping may follow. Only a
	/// service's migration opens it.
	window: Window,
}

/// What a statement of a service's migration did so far, for telling SQLite's bookkeeping apart
/// from SQL the service wrote.
#[derive(Debug, Default)]
struct Window {
	/// It made a schema change of the service's own.
	open: bool,
	/// The table its `CREATE TABLE` makes: a query in it is the service's, not SQLite's.
	made: Option<String>,
	/// SQLite's table that its bookkeeping deleted from or updated last: the reads of that
	/// statement's `WHERE` come next.
	written: Option<String>,
}

/// The rule the writer's authorizer applies. Clones share it.
#[derive(Debug, Clone, Default)]
pub(crate) struct Gate(Arc<Mutex<State>>);

impl Gate {
	/// Puts the authorizer on `connection` and returns the gate that steers it.
	pub(crate) fn install(connection: &mut Connection) -> rusqlite::Result<Self> {
		let gate = Self::default();
		let state = Arc::clone(&gate.0);

		connection.authorizer(Some(move |context: AuthContext<'_>| {
			authorize(&state, &context)
		}))?;

		// Not asked about a read: only a transaction that wrote something commits
		let state = Arc::clone(&gate.0);
		connection.commit_hook(Some(move || !matches!(lock(&state).scope, Scope::Engine)))?;
		Ok(gate)
	}

	/// Puts the authorizer on a read-only `connection`, which commits nothing: there is no
	/// commit to guard.
	pub(crate) fn install_on_reader(connection: &mut Connection) -> rusqlite::Result<Self> {
		let gate = Self::default();
		let state = Arc::clone(&gate.0);

		connection.authorizer(Some(move |context: AuthContext<'_>| {
			authorize(&state, &context)
		}))?;
		Ok(gate)
	}

	/// Runs `work` under `scope` on `connection`, the connection this gate is on, and gives its
	/// value with the first statement the authorizer refused meanwhile. The scope is the engine's
	/// again afterwards, also when `work` panics, so the rollback that follows is allowed.
	///
	/// The connection's cache of prepared statements is emptied on the way in and on the way out:
	/// a statement compiled under one scope would otherwise run under the next without the
	/// authorizer being asked again.
	pub(crate) fn within<T>(
		&self,
		connection: &Connection,
		scope: Scope,
		work: impl FnOnce() -> T,
	) -> (T, Option<Denial>) {
		struct Leave<'a>(&'a Gate, &'a Connection);

		impl Drop for Leave<'_> {
			fn drop(&mut self) {
				self.1.flush_prepared_statement_cache();
				let mut state = lock(&self.0.0);
				state.scope = Scope::Engine;
				state.window = Window::default();
			}
		}

		connection.flush_prepared_statement_cache();
		*lock(&self.0) = State {
			scope,
			denied: None,
			window: Window::default(),
		};
		let leave = Leave(self, connection);
		let value = work();
		drop(leave);

		(value, lock(&self.0).denied.take())
	}

	/// Marks the start of the next statement of a migration: SQLite's bookkeeping that the last
	/// one's schema change allowed is not allowed any more.
	pub(crate) fn next_statement(&self) {
		lock(&self.0).window = Window::default();
	}
}

/// The authorizer's answer to `context`, with a refusal kept in `state`.
fn authorize(state: &Mutex<State>, context: &AuthContext<'_>) -> Authorization {
	let mut state = lock(state);
	let State { scope, window, .. } = &mut *state;
	let refused = match scope {
		Scope::Engine => None,
		Scope::Callback => transaction_control(context),
		Scope::Service(prefix) => migration(prefix, window, context),
		Scope::Confined(prefix) => run_time(prefix, context),
	};

	match refused {
		Some(denial) => {
			state.denied.get_or_insert(denial);
			Authorization::Deny
		}
		None => Authorization::Allow,
	}
}

/// A `BEGIN`, `COMMIT`, `ROLLBACK`, `SAVEPOINT` or `RELEASE` is refused to everyone but the
/// engine.
fn transaction_control(context: &AuthContext<'_>) -> Option<Denial> {
	matches!(
		context.action,
		AuthAction::Transaction { .. } | AuthAction::Savepoint { .. }
	)
	.then_some(Denial::TransactionControl)
}

/// The tables SQLite keeps its schema in. Only SQLite itself writes them while `writable_schema`
/// is off, and a migration's schema changes read them.
fn is_schema_table(table: &str) -> bool {
	matches!(
		table,
		"sqlite_schema" | "sqlite_master" | "sqlite_temp_schema" | "sqlite_temp_master"
	)
}

/// What a migration's own schema change may make SQLite do to its shared tables: the sequence of
/// an `AUTOINCREMENT` table follows the table's name, and a dropped table's statistics go with
/// it. Never their values.
fn is_bookkeeping(action: &AuthAction<'_>) -> bool {
	match action {
		AuthAction::CreateTable { table_name } => *table_name == "sqlite_sequence",
		AuthAction::Read {
			table_name: "sqlite_sequence",
			column_name,
		}
		| AuthAction::Update {
			table_name: "sqlite_sequence",
			column_name,
		} => *column_name == "name",
		AuthAction::Read {
			table_name,
			column_name,
		} => table_name.starts_with("sqlite_stat") && matches!(*column_name, "tbl" | "idx"),
		AuthAction::Delete { table_name } => {
			*table_name == "sqlite_sequence" || table_name.starts_with("sqlite_stat")
		}
		_ => false,
	}
}

/// Whether `action` is a schema change: after one of its own, a migration's statement may do
/// SQLite's bookkeeping.
fn is_schema_change(action: &AuthAction<'_>) -> bool {
	matches!(
		action,
		AuthAction::CreateTable { .. }
			| AuthAction::DropTable { .. }
			| AuthAction::AlterTable { .. }
			| AuthAction::CreateIndex { .. }
			| AuthAction::DropIndex { .. }
			| AuthAction::CreateTrigger { .. }
			| AuthAction::DropTrigger { .. }
			| AuthAction::CreateView { .. }
			| AuthAction::DropView { .. }
	)
}

/// Whether `table`, in the database `database`, is one of the service's. SQLite names no
/// database for some reads; a service has nothing in `temp` or an attached one to read.
fn is_own(prefix: &str, database: Option<&str>, table: &str) -> bool {
	matches!(database, None | Some("main")) && table.starts_with(prefix)
}

/// Whether `context` is SQLite's bookkeeping of the schema change `window` saw: a write of its
/// table's name or a delete of its rows, the read of that write's `WHERE` right after it, or the
/// making of `sqlite_sequence`.
fn bookkeeping(window: &mut Window, context: &AuthContext<'_>) -> bool {
	// Kept only from one action to the next
	let written = window.written.take();

	if !window.open || !is_bookkeeping(&context.action) {
		return false;
	}

	match context.action {
		AuthAction::Delete { table_name } | AuthAction::Update { table_name, .. } => {
			window.written = Some(table_name.to_owned());
			true
		}
		AuthAction::Read { table_name, .. } => {
			let follows = written.as_deref() == Some(table_name);
			window.written = written;
			follows
		}
		_ => true,
	}
}

/// What a service's migration may not do: end the transaction, read or write any table but its
/// own, change any schema object but its own, make a table from a query, gather statistics, or
/// touch SQLite's tables beyond the bookkeeping of a schema change of its own.
fn migration(prefix: &str, window: &mut Window, context: &AuthContext<'_>) -> Option<Denial> {
	if let Some(denial) = transaction_control(context) {
		return Some(denial);
	}

	if bookkeeping(window, context) {
		return None;
	}

	let database = context.database_name;
	let refused = |table: &str| Some(Denial::Outside(format!("table {table}")));

	match context.action {
		AuthAction::Select => window
			.made
			.as_ref()
			.map(|table| Denial::Outside(format!("table {table} made from a query"))),
		AuthAction::Function { .. } | AuthAction::Recursive => None,
		AuthAction::Read { table_name, .. } => {
			let schema = window.open && is_schema_table(table_name);

			(!schema && !is_own(prefix, database, table_name))
				.then(|| Denial::Outside(format!("table {table_name}")))
		}
		AuthAction::Insert { table_name }
		| AuthAction::Delete { table_name }
		| AuthAction::Update { table_name, .. } => {
			if is_own(prefix, database, table_name) || is_schema_table(table_name) {
				None
			} else {
				refused(table_name)
			}
		}
		AuthAction::Analyze { table_name } => {
			Some(Denial::Outside(format!("statistics of {table_name}")))
		}
		AuthAction::Reindex { index_name } => (!index_name.starts_with(prefix))
			.then(|| Denial::Outside(format!("index {index_name}"))),
		ref action => {
			let denial = outside(prefix, context).map(Denial::Outside);

			if denial.is_none() && is_schema_change(action) {
				window.open = true;

				if let AuthAction::CreateTable { table_name } = action {
					window.made = Some((*table_name).to_owned());
				}
			}

			denial
		}
	}
}

/// What a service's code may not do while the engine runs: anything but reading and writing the
/// rows of its own tables. Its schema belongs to its migrations, and SQLite's tables, the
/// statistics among them, are shared by every owner.
fn run_time(prefix: &str, context: &AuthContext<'_>) -> Option<Denial> {
	if let Some(denial) = transaction_control(context) {
		return Some(denial);
	}

	match context.action {
		AuthAction::Select | AuthAction::Function { .. } | AuthAction::Recursive => None,
		// Asked before the schema change it belongs to, which is refused next and named in the
		// error. SQLite refuses such a write that is not its own.
		AuthAction::Insert { table_name }
		| AuthAction::Delete { table_name }
		| AuthAction::Update { table_name, .. }
			if is_schema_table(table_name) =>
		{
			None
		}
		AuthAction::Read { table_name, .. }
		| AuthAction::Insert { table_name }
		| AuthAction::Delete { table_name }
		| AuthAction::Update { table_name, .. } => (!is_own(prefix, context.database_name, table_name))
			.then(|| Denial::Outside(format!("table {table_name}"))),
		AuthAction::Analyze { table_name } => {
			Some(Denial::Outside(format!("statistics of {table_name}")))
		}
		AuthAction::Reindex { index_name } => Some(Denial::Outside(format!("index {index_name}"))),
		_ => Some(Denial::Outside(
			outside("", context).unwrap_or_else(|| "a schema change".to_owned()),
		)),
	}
}

/// The object a service's migration may not touch, as `<type> <name>`; `None` when the action
/// stays inside `prefix`. With an empty `prefix`, the object an action names.
fn outside(prefix: &str, context: &AuthContext<'_>) -> Option<String> {
	let mut database = context.database_name;
	let (kind, name, table) = match context.action {
		AuthAction::CreateTable { table_name }
		| AuthAction::DropTable { table_name }
		| AuthAction::Insert { table_name }
		| AuthAction::Delete { table_name }
		| AuthAction::Update { table_name, .. }
		| AuthAction::CreateVtable { table_name, .. }
		| AuthAction::DropVtable { table_name, .. } => ("table", table_name, table_name),
		AuthAction::AlterTable {
			database_name,
			table_name,
		} => {
			database = Some(database_name);
			("table", table_name, table_name)
		}
		AuthAction::CreateIndex {
			index_name,
			table_name,
		}
		| AuthAction::DropIndex {
			index_name,
			table_name,
		} => ("index", index_name, table_name),
		AuthAction::CreateTrigger {
			trigger_name,
			table_name,
		}
		| AuthAction::DropTrigger {
			trigger_name,
			table_name,
		} => ("trigger", trigger_name, table_name),
		AuthAction::CreateView { view_name } | AuthAction::DropView { view_name } => {
			("view", view_name, view_name)
		}
		// Nothing of a migration may stay behind on the connection every write shares
		AuthAction::CreateTempTable { table_name } | AuthAction::DropTempTable { table_name } => {
			return Some(format!("temp table {table_name}"));
		}
		AuthAction::CreateTempIndex { index_name, .. }
		| AuthAction::DropTempIndex { index_name, .. } => {
			return Some(format!("temp index {index_name}"));
		}
		AuthAction::CreateTempTrigger { trigger_name, .. }
		| AuthAction::DropTempTrigger { trigger_name, .. } => {
			return Some(format!("temp trigger {trigger_name}"));
		}
		AuthAction::CreateTempView { view_name } | AuthAction::DropTempView { view_name } => {
			return Some(format!("temp view {view_name}"));
		}
		// `writable_schema` would open the schema table itself, and none of them belongs in a
		// migration: the migrator sets what it needs
		AuthAction::Pragma { pragma_name, .. } => return Some(format!("pragma {pragma_name}")),
		AuthAction::Attach { filename } => return Some(format!("database {filename}")),
		AuthAction::Detach { database_name } => return Some(format!("database {database_name}")),
		AuthAction::Unknown { code, .. } => return Some(format!("action {code}")),
		_ => return None,
	};

	if prefix.is_empty() {
		return Some(format!("{kind} {name}"));
	}

	// An automatic index carries SQLite's name and follows its table
	let named = name.starts_with(prefix) || name.starts_with("sqlite_");

	match database {
		Some("main") if named && table.starts_with(prefix) => None,
		Some(other) if other != "main" => Some(format!("{other} {kind} {name}")),
		_ => Some(format!("{kind} {name}")),
	}
}
