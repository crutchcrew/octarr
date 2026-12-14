//! What the crate's tests share.

use std::fmt;
use std::path::{Path, PathBuf};

use super::{Database, DbError, DbOptions};

/// The value of a result that must be `Ok`.
pub(crate) fn ok<T, E: fmt::Display>(result: Result<T, E>) -> T {
	result.unwrap_or_else(|error| panic!("{error}"))
}

/// The error of a result that must be `Err`.
pub(crate) fn err<T, E>(result: Result<T, E>) -> E {
	match result {
		Ok(_) => panic!("expected an error"),
		Err(error) => error,
	}
}

/// A directory of its own under the system's temporary directory, removed when dropped.
pub(crate) struct TempDir(PathBuf);

impl TempDir {
	pub(crate) fn new() -> Self {
		let mut random = [0_u8; 8];
		ok(getrandom::fill(&mut random));
		let path =
			std::env::temp_dir().join(format!("octarr-test-{:016x}", u64::from_le_bytes(random)));
		ok(std::fs::create_dir_all(&path));
		Self(path)
	}

	pub(crate) fn path(&self) -> &Path {
		&self.0
	}

	/// An opened database in the directory, not migrated.
	pub(crate) async fn empty_db(&self) -> Database {
		ok(Database::open(self.0.join("octarr.db"), DbOptions::default()).await)
	}

	/// An opened database in the directory with the head's migrations applied.
	pub(crate) async fn db(&self) -> Database {
		let db = self.empty_db().await;
		ok(db.migrate(&[]).await);
		db
	}
}

impl Drop for TempDir {
	fn drop(&mut self) {
		let _ = std::fs::remove_dir_all(&self.0);
	}
}

/// One integer from a read.
pub(crate) async fn number(db: &Database, sql: &'static str) -> i64 {
	ok(db
		.read(move |connection| Ok::<_, DbError>(connection.query_row(sql, [], |row| row.get(0))?))
		.await)
}

/// Runs statements on the writer, in one transaction.
pub(crate) async fn execute(db: &Database, sql: &'static str) {
	ok(db
		.write(move |tx| Ok::<_, DbError>(tx.execute_batch(sql)?))
		.await);
}
