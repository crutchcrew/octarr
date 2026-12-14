//! The authorizer: what the SQL of a write closure, of a migration or of a service may not do.
//!
//! SQLite asks the authorizer about every statement while it is compiled, so a refusal comes
//! before the statement changes anything. One authorizer stays on the writer for its whole life;
//! the [`Gate`] says which rule it applies right now. Every reader has one too, for the reads of
//! a service ([`Scope::Confined`]): the rest of the time it lets everything through.
//!
//! The authorizer is not asked when SQLite ends a transaction on its own: a conflict under
//! `OR ROLLBACK`, a trigger's `RAISE(ROLLBACK)`. The statements after that would each commit by
//! themselves. So a commit hook stays on the writer beside the authorizer, and while the gate is
//! not the engine's it turns every commit into a rollback: whatever happened to the transaction,
//! nothing a closure or a migration wrote is kept unless the engine's own `COMMIT` keeps it.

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
			let mut state = lock(&state);

			match denial(&state.scope, &context) {
				Some(denial) => {
					state.denied.get_or_insert(denial);
					Authorization::Deny
				}
				None => Authorization::Allow,
			}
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
			let mut state = lock(&state);

			match denial(&state.scope, &context) {
				Some(denial) => {
					state.denied.get_or_insert(denial);
					Authorization::Deny
				}
				None => Authorization::Allow,
			}
		}))?;
		Ok(gate)
	}

	/// Runs `work` under `scope`, and gives its value with the first statement the authorizer
	/// refused meanwhile. The scope is the engine's again afterwards, also when `work` panics, so
	/// the rollback that follows is allowed.
	pub(crate) fn within<T>(&self, scope: Scope, work: impl FnOnce() -> T) -> (T, Option<Denial>) {
		struct Leave<'a>(&'a Gate);

		impl Drop for Leave<'_> {
			fn drop(&mut self) {
				lock(&self.0.0).scope = Scope::Engine;
			}
		}

		*lock(&self.0) = State {
			scope,
			denied: None,
		};
		let leave = Leave(self);
		let value = work();
		drop(leave);

		(value, lock(&self.0).denied.take())
	}
}

/// Why `scope` refuses what `context` asks for, if it does.
fn denial(scope: &Scope, context: &AuthContext<'_>) -> Option<Denial> {
	let prefix = match scope {
		Scope::Engine => return None,
		Scope::Callback => None,
		Scope::Service(prefix) | Scope::Confined(prefix) => Some(prefix.as_str()),
	};

	if matches!(
		context.action,
		AuthAction::Transaction { .. } | AuthAction::Savepoint { .. }
	) {
		return Some(Denial::TransactionControl);
	}

	let prefix = prefix?;

	if let (Scope::Confined(_), AuthAction::Read { table_name, .. }) = (scope, &context.action) {
		// SQLite's own tables hold no owner's rows: the schema, the sequences, the statistics
		let own = table_name.starts_with(prefix) || table_name.starts_with("sqlite_");

		return (!own).then(|| Denial::Outside(format!("table {table_name}")));
	}

	outside(prefix, context).map(Denial::Outside)
}

/// The object a service's migration may not touch, as `<type> <name>`; `None` when the action
/// stays inside `prefix`.
///
/// Tables named `sqlite_*` are exempt, so a migration that names one itself may write it: it can
/// change another owner's row in `sqlite_sequence` or the statistics. The rule is there to catch a
/// mistake in a migration written in this repository, and that is not one a mistake makes.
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
		_ => return None,
	};

	if table.starts_with("sqlite_") {
		// SQLite's own bookkeeping, made and written as part of a statement that is checked by its
		// own action: the schema table, `sqlite_sequence`, the statistics
		return None;
	}

	// An automatic index carries SQLite's name and follows its table
	let named = name.starts_with(prefix) || name.starts_with("sqlite_");

	match database {
		Some("main") if named && table.starts_with(prefix) => None,
		Some(other) if other != "main" => Some(format!("{other} {kind} {name}")),
		_ => Some(format!("{kind} {name}")),
	}
}
