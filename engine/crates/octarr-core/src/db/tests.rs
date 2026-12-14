use std::sync::atomic::AtomicUsize;
use std::sync::{Barrier, mpsc};

use super::testing::{TempDir, err, execute, number, ok};
use super::*;

async fn with_accounts(dir: &TempDir) -> Database {
	let db = dir.empty_db().await;
	execute(
		&db,
		"CREATE TABLE accounts (id INTEGER PRIMARY KEY, balance INTEGER NOT NULL CHECK (balance >= 0));
		INSERT INTO accounts (id, balance) VALUES (1, 1000), (2, 1000);",
	)
	.await;
	db
}

#[tokio::test]
async fn the_connections_have_their_pragmas() {
	let dir = TempDir::new();
	let db = dir.empty_db().await;
	let pragmas = |connection: &Connection| {
		Ok::<_, DbError>((
			connection.query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0))?,
			connection.query_row("PRAGMA busy_timeout", [], |row| row.get::<_, i64>(0))?,
			connection.query_row("PRAGMA synchronous", [], |row| row.get::<_, i64>(0))?,
			connection.query_row("PRAGMA foreign_keys", [], |row| row.get::<_, i64>(0))?,
			connection.query_row("PRAGMA query_only", [], |row| row.get::<_, i64>(0))?,
		))
	};

	let writer = ok(db.write(move |tx| pragmas(tx)).await);
	let reader = ok(db.read(pragmas).await);

	// WAL, 5 s, NORMAL, foreign keys on, writable
	assert_eq!(writer, ("wal".to_owned(), 5000, 1, 1, 0));
	assert_eq!((reader.0.as_str(), reader.1, reader.4), ("wal", 5000, 1));
}

#[tokio::test]
async fn a_reader_refuses_to_write() {
	let dir = TempDir::new();
	let db = with_accounts(&dir).await;

	let insert = err(db
		.read(|connection| {
			Ok::<_, DbError>(connection.execute("INSERT INTO accounts VALUES (3, 1)", [])?)
		})
		.await);
	let create = err(db
		.read(|connection| Ok::<_, DbError>(connection.execute_batch("CREATE TABLE t (id)")?))
		.await);
	// Not even by turning its own guard off: the connection was opened read-only
	let unguarded = err(db
		.read(|connection| {
			connection.pragma_update(None, "query_only", false)?;
			let written = connection.execute("DELETE FROM accounts", []);
			connection.pragma_update(None, "query_only", true)?;
			Ok::<_, DbError>(written?)
		})
		.await);

	assert!(insert.is_read_only(), "{insert}");
	assert!(create.is_read_only(), "{create}");
	assert!(unguarded.is_read_only(), "{unguarded}");
	assert_eq!(number(&db, "SELECT count(*) FROM accounts").await, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_writer_and_the_readers_work_at_the_same_time() {
	let dir = TempDir::new();
	let db = with_accounts(&dir).await;
	let writers: Vec<_> = (0..8_i64)
		.map(|writer| {
			let db = db.clone();
			tokio::spawn(async move {
				for _ in 0..25 {
					// Read, then write what was read: only safe because writes never interleave
					ok(db
						.write(move |tx| {
							let (from, to) = if writer % 2 == 0 { (1, 2) } else { (2, 1) };
							let balance: i64 = tx.query_row(
								"SELECT balance FROM accounts WHERE id = ?1",
								[from],
								|row| row.get(0),
							)?;
							tx.execute(
								"UPDATE accounts SET balance = ?1 WHERE id = ?2",
								[balance - 1, from],
							)?;
							tx.execute(
								"UPDATE accounts SET balance = balance + 1 WHERE id = ?1",
								[to],
							)?;
							tx.execute(
								"INSERT INTO accounts (id, balance) VALUES (?1, 0)
								ON CONFLICT (id) DO UPDATE SET balance = balance + 1",
								[100 + writer],
							)?;
							Ok::<_, DbError>(())
						})
						.await);
				}
			})
		})
		.collect();
	let readers: Vec<_> = (0..8)
		.map(|_| {
			let db = db.clone();
			tokio::spawn(async move {
				for _ in 0..50 {
					// A reader sees whole transactions only: the money is always all there
					let total =
						number(&db, "SELECT sum(balance) FROM accounts WHERE id <= 2").await;
					assert_eq!(total, 2000);
				}
			})
		})
		.collect();

	for task in writers.into_iter().chain(readers) {
		ok(task.await);
	}

	// Every one of the 200 transactions landed, exactly once
	assert_eq!(
		number(&db, "SELECT sum(balance) FROM accounts WHERE id >= 100").await,
		8 * 24
	);
	assert_eq!(
		number(&db, "SELECT count(*) FROM accounts WHERE id >= 100").await,
		8
	);
	ok(db.close().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn as_many_reads_run_at_once_as_there_are_readers() {
	let dir = TempDir::new();
	let db = ok(Database::open(dir.path().join("octarr.db"), DbOptions { readers: 3 }).await);
	// Three reads must be inside at once for any of them to get past the barrier
	let barrier = Arc::new(Barrier::new(3));
	let inside = Arc::new(AtomicUsize::new(0));
	let most = Arc::new(AtomicUsize::new(0));
	let reads: Vec<_> = (0..9)
		.map(|_| {
			let (db, barrier) = (db.clone(), Arc::clone(&barrier));
			let (inside, most) = (Arc::clone(&inside), Arc::clone(&most));
			tokio::spawn(async move {
				db.read(move |connection| {
					most.fetch_max(inside.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
					barrier.wait();
					let one: i64 = connection.query_row("SELECT 1", [], |row| row.get(0))?;
					inside.fetch_sub(1, Ordering::SeqCst);
					Ok::<_, DbError>(one)
				})
				.await
			})
		})
		.collect();

	for read in reads {
		assert_eq!(ok(ok(read.await)), 1);
	}

	assert_eq!(most.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn a_failed_write_rolls_back_and_the_writer_goes_on() {
	let dir = TempDir::new();
	let db = with_accounts(&dir).await;

	let failed = err(db
		.write(|tx| {
			tx.execute(
				"UPDATE accounts SET balance = balance + 500 WHERE id = 2",
				[],
			)?;
			// The CHECK refuses this one: the first statement must go with it
			tx.execute(
				"UPDATE accounts SET balance = balance - 5000 WHERE id = 1",
				[],
			)?;
			Ok::<_, DbError>(())
		})
		.await);

	assert!(failed.is_constraint(), "{failed}");
	assert_eq!(number(&db, "SELECT sum(balance) FROM accounts").await, 2000);
	execute(&db, "UPDATE accounts SET balance = 1 WHERE id = 1").await;
	assert_eq!(number(&db, "SELECT sum(balance) FROM accounts").await, 1001);
}

#[tokio::test]
async fn a_write_that_panics_rolls_back_and_the_writer_goes_on() {
	let dir = TempDir::new();
	let db = with_accounts(&dir).await;

	let panicked = err(db
		.write(|tx| {
			tx.execute("DELETE FROM accounts", [])?;
			if tx.is_autocommit() {
				return Ok::<_, DbError>(());
			}
			panic!("a bug in the closure");
		})
		.await);

	assert!(matches!(panicked, DbError::Task(_)), "{panicked}");
	assert_eq!(number(&db, "SELECT count(*) FROM accounts").await, 2);
	execute(&db, "DELETE FROM accounts WHERE id = 1").await;
	assert_eq!(number(&db, "SELECT count(*) FROM accounts").await, 1);
}

#[tokio::test]
async fn a_write_cannot_end_its_own_transaction() {
	let dir = TempDir::new();
	let db = with_accounts(&dir).await;
	// The closure commits behind the wrapper's back, or tries the same through a savepoint, and
	// then fails or panics: the wrapper must still have something to roll back
	let attempt = |control: &'static str, panics: bool| {
		db.write(move |tx| {
			tx.execute("UPDATE accounts SET balance = 0", [])?;
			let refused = err(tx.execute_batch(control));
			assert_eq!(
				refused.sqlite_error_code(),
				Some(rusqlite::ErrorCode::AuthorizationForStatementDenied),
				"{control}: {refused}"
			);
			assert!(!panics, "a bug after the commit");
			Err::<(), DbError>(DbError::Closed)
		})
	};

	for control in [
		"COMMIT",
		"END; BEGIN",
		"ROLLBACK",
		"SAVEPOINT mine",
		"RELEASE mine",
	] {
		let failed = err(attempt(control, false).await);
		let panicked = err(attempt(control, true).await);

		assert!(matches!(failed, DbError::Closed), "{control}: {failed}");
		assert!(
			matches!(panicked, DbError::Task(_)),
			"{control}: {panicked}"
		);
		assert_eq!(
			number(&db, "SELECT sum(balance) FROM accounts").await,
			2000,
			"{control}"
		);
	}

	// The wrapper's own commit is not in the closure's way
	execute(&db, "UPDATE accounts SET balance = 1").await;
	assert_eq!(number(&db, "SELECT sum(balance) FROM accounts").await, 2);
}

#[tokio::test]
async fn nothing_written_after_sqlite_ended_the_transaction_is_kept() {
	let dir = TempDir::new();
	let db = with_accounts(&dir).await;
	// A conflict under `OR ROLLBACK` ends the transaction with no statement the authorizer could
	// refuse. The closure swallows the error and writes on, each statement now on its own
	let attempt = |succeeds: bool| {
		db.write(move |tx| {
			tx.execute("UPDATE accounts SET balance = 1", [])?;
			let conflict = err(tx.execute("INSERT OR ROLLBACK INTO accounts VALUES (1, 5)", []));
			assert_eq!(
				conflict.sqlite_error_code(),
				Some(rusqlite::ErrorCode::ConstraintViolation),
				"{conflict}"
			);
			assert!(tx.is_autocommit());

			let after = tx.execute("INSERT INTO accounts VALUES (3, 7)", []);
			let _ = tx.execute("UPDATE accounts SET balance = 2", []);
			// A transaction of the closure's own could not be opened either
			let _ = tx.execute_batch("BEGIN; DELETE FROM accounts; COMMIT");

			if succeeds {
				Ok(after.is_err())
			} else {
				Err(DbError::Closed)
			}
		})
	};

	let reported_success = err(attempt(true).await);
	let reported_failure = err(attempt(false).await);

	// The wrapper had nothing left to commit, and says so
	assert!(
		matches!(reported_success, DbError::Sqlite(_)),
		"{reported_success}"
	);
	assert!(
		matches!(reported_failure, DbError::Closed),
		"{reported_failure}"
	);
	assert_eq!(number(&db, "SELECT count(*) FROM accounts").await, 2);
	assert_eq!(number(&db, "SELECT sum(balance) FROM accounts").await, 2000);

	// The next write commits as ever
	execute(&db, "INSERT INTO accounts VALUES (3, 7)").await;
	assert_eq!(number(&db, "SELECT sum(balance) FROM accounts").await, 2007);
}

#[tokio::test]
async fn a_reader_left_in_a_transaction_is_replaced() {
	let dir = TempDir::new();
	let db = ok(Database::open(dir.path().join("octarr.db"), DbOptions { readers: 1 }).await);
	execute(&db, "CREATE TABLE t (id INTEGER PRIMARY KEY)").await;

	// The only reader pins a snapshot and never lets go
	ok(db
		.read(|connection| {
			connection.execute_batch("BEGIN")?;
			let rows: i64 = connection.query_row("SELECT count(*) FROM t", [], |row| row.get(0))?;
			Ok::<_, DbError>(rows)
		})
		.await);
	execute(&db, "INSERT INTO t (id) VALUES (1)").await;

	// The next read sees the write, which it wouldn't from inside the old snapshot
	assert_eq!(number(&db, "SELECT count(*) FROM t").await, 1);
}

#[tokio::test]
async fn callers_can_use_their_own_error_type() {
	#[derive(Debug)]
	enum ServiceError {
		Db(DbError),
		NotFound,
	}

	impl From<DbError> for ServiceError {
		fn from(error: DbError) -> Self {
			Self::Db(error)
		}
	}

	let dir = TempDir::new();
	let db = with_accounts(&dir).await;

	let missing = db
		.read(|connection| {
			let exists = connection
				.prepare("SELECT 1 FROM accounts WHERE id = 99")
				.and_then(|mut statement| statement.exists([]))
				.map_err(DbError::from)?;
			if exists {
				Ok(())
			} else {
				Err(ServiceError::NotFound)
			}
		})
		.await;
	ok(db.close().await);
	let closed = db.write(|_| Ok::<_, ServiceError>(())).await;

	assert!(
		matches!(missing, Err(ServiceError::NotFound)),
		"{missing:?}"
	);
	assert!(
		matches!(closed, Err(ServiceError::Db(DbError::Closed))),
		"{closed:?}"
	);
}

#[tokio::test]
async fn a_path_that_cannot_hold_a_database_is_an_open_error() {
	let dir = TempDir::new();
	let missing = dir.path().join("no-such-directory").join("octarr.db");

	let opened = err(Database::open(&missing, DbOptions::default()).await);

	assert!(
		matches!(&opened, DbError::Open { path, .. } if *path == missing),
		"{opened}"
	);
}

#[tokio::test]
async fn close_checkpoints_removes_the_wal_and_refuses_later_calls() {
	let dir = TempDir::new();
	let db = with_accounts(&dir).await;
	let wal = dir.path().join("octarr.db-wal");
	assert!(ok(std::fs::metadata(&wal)).len() > 0);

	ok(db.close().await);

	assert!(!wal.exists(), "the WAL is still there");
	assert!(!dir.path().join("octarr.db-shm").exists());
	let read = db.read(|_| Ok::<_, DbError>(())).await;
	let write = db.clone().write(|_| Ok::<_, DbError>(())).await;
	assert!(matches!(read, Err(DbError::Closed)), "{read:?}");
	assert!(matches!(write, Err(DbError::Closed)), "{write:?}");
	assert!(matches!(db.migrate(&[]).await, Err(DbError::Closed)));
	assert!(matches!(db.checkpoint().await, Err(DbError::Closed)));
	// Twice is harmless
	ok(db.close().await);

	// And everything written is in the file itself
	let reopened = ok(Database::open(dir.path().join("octarr.db"), DbOptions::default()).await);
	assert_eq!(
		number(&reopened, "SELECT sum(balance) FROM accounts").await,
		2000
	);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_waits_for_work_in_progress_and_refuses_what_had_not_started() {
	let dir = TempDir::new();
	let db = ok(Database::open(dir.path().join("octarr.db"), DbOptions { readers: 1 }).await);
	execute(&db, "CREATE TABLE t (id INTEGER PRIMARY KEY)").await;

	// A write and a read that are inside their closures until told to go on
	let (write_started, write_is_in) = mpsc::channel::<()>();
	let (release_write, write_may_go) = mpsc::channel::<()>();
	let (read_started, read_is_in) = mpsc::channel::<()>();
	let (release_read, read_may_go) = mpsc::channel::<()>();
	let writing = {
		let db = db.clone();
		tokio::spawn(async move {
			db.write(move |tx| {
				ok(write_started.send(()));
				ok(write_may_go.recv());
				Ok::<_, DbError>(tx.execute("INSERT INTO t (id) VALUES (1)", [])?)
			})
			.await
		})
	};
	let reading = {
		let db = db.clone();
		tokio::spawn(async move {
			db.read(move |connection| {
				ok(read_started.send(()));
				ok(read_may_go.recv());
				Ok::<_, DbError>(connection.query_row("SELECT 1", [], |row| row.get::<_, i64>(0))?)
			})
			.await
		})
	};
	ok(tokio::task::spawn_blocking(move || {
		ok(write_is_in.recv());
		ok(read_is_in.recv());
	})
	.await);

	// Work that waits behind them when the close begins
	let queued_write = {
		let db = db.clone();
		tokio::spawn(async move {
			db.write(|tx| Ok::<_, DbError>(tx.execute("INSERT INTO t (id) VALUES (2)", [])?))
				.await
		})
	};
	let queued_read = {
		let db = db.clone();
		tokio::spawn(async move { db.read(|_| Ok::<_, DbError>(())).await })
	};
	// Give both the time to line up behind the work in progress. One that is slower than that is
	// refused at the door instead, with the same answer.
	for _ in 0..100 {
		tokio::task::yield_now().await;
	}

	let closing = {
		let db = db.clone();
		tokio::spawn(async move { db.close().await })
	};
	while !db.is_closed() {
		tokio::task::yield_now().await;
	}
	// The close is waiting: the work in progress has not been let go yet
	assert!(!closing.is_finished());

	ok(release_read.send(()));
	ok(release_write.send(()));

	assert_eq!(ok(ok(reading.await)), 1);
	assert_eq!(ok(ok(writing.await)), 1);
	ok(ok(closing.await));
	assert!(matches!(ok(queued_write.await), Err(DbError::Closed)));
	assert!(matches!(ok(queued_read.await), Err(DbError::Closed)));

	// The write in progress is in the file; the one that had not started is not
	let reopened = ok(Database::open(dir.path().join("octarr.db"), DbOptions::default()).await);
	assert_eq!(number(&reopened, "SELECT count(*) FROM t").await, 1);
	assert_eq!(number(&reopened, "SELECT max(id) FROM t").await, 1);
}

#[tokio::test]
async fn checkpoint_and_optimize_run_on_the_writer() {
	let dir = TempDir::new();
	let db = with_accounts(&dir).await;

	ok(db.optimize().await);
	let checkpoint = ok(db.checkpoint().await);

	assert!(checkpoint.complete, "{checkpoint:?}");
	assert_eq!(
		ok(std::fs::metadata(dir.path().join("octarr.db-wal"))).len(),
		0
	);
	assert_eq!(number(&db, "SELECT sum(balance) FROM accounts").await, 2000);
}

#[test]
fn times_are_unix_milliseconds() {
	let now = unix_ms();

	// Between 2024 and 2100: milliseconds, not seconds or microseconds
	assert!(
		(1_700_000_000_000..4_102_444_800_000).contains(&now),
		"{now}"
	);
}

/// A database with a table of the `healer` service, one of the `downloads` service and the
/// head's own.
async fn with_two_services(dir: &TempDir) -> Database {
	let db = dir.db().await;
	execute(
		&db,
		"CREATE TABLE healer_notes (id INTEGER PRIMARY KEY, note TEXT NOT NULL);
		CREATE TABLE downloads_notes (id INTEGER PRIMARY KEY, note TEXT NOT NULL);
		INSERT INTO healer_notes (note) VALUES ('mine');
		INSERT INTO downloads_notes (note) VALUES ('theirs');",
	)
	.await;
	db
}

#[tokio::test]
async fn a_service_reads_and_writes_its_own_tables() {
	let dir = TempDir::new();
	let db = with_two_services(&dir).await;
	let healer = db.confined_to("healer");

	let written = ok(healer
		.write(|tx| {
			Ok::<_, DbError>(tx.execute("INSERT INTO healer_notes (note) VALUES ('more')", [])?)
		})
		.await);
	let read: i64 = ok(healer
		.read(|connection| {
			Ok::<_, DbError>(connection.query_row(
				"SELECT count(*) FROM healer_notes WHERE note <> ''",
				[],
				|row| row.get(0),
			)?)
		})
		.await);

	assert_eq!((written, read), (1, 2));
	assert_eq!(healer.owner(), "healer");
}

#[tokio::test]
async fn a_service_cannot_read_another_owners_table() {
	let dir = TempDir::new();
	let db = with_two_services(&dir).await;
	let healer = db.confined_to("healer");
	let read = |sql: &'static str| {
		let healer = healer.clone();

		async move {
			healer
				.read(move |connection| {
					Ok::<_, DbError>(connection.query_row(sql, [], |row| row.get::<_, i64>(0))?)
				})
				.await
		}
	};

	let other_service = err(read("SELECT count(*) FROM downloads_notes").await);
	let head = err(read("SELECT count(*) FROM sessions").await);
	// Through its own table too
	let joined = err(read(
		"SELECT count(*) FROM healer_notes JOIN users ON users.username = healer_notes.note",
	)
	.await);
	let in_a_subquery = err(read("SELECT (SELECT count(*) FROM job_runs) FROM healer_notes").await);
	// The reader is as it was for the next caller, the head among them
	let after = number(&db, "SELECT count(*) FROM downloads_notes").await;

	assert!(
		matches!(&other_service, DbError::Outside { owner, object }
			if owner == "healer" && object == "table downloads_notes"),
		"{other_service}"
	);
	assert!(
		matches!(&head, DbError::Outside { object, .. } if object == "table sessions"),
		"{head}"
	);
	assert!(
		matches!(&joined, DbError::Outside { object, .. } if object == "table users"),
		"{joined}"
	);
	assert!(
		matches!(&in_a_subquery, DbError::Outside { object, .. } if object == "table job_runs"),
		"{in_a_subquery}"
	);
	assert_eq!(after, 1);
}

#[tokio::test]
async fn a_service_cannot_write_another_owners_table_and_keeps_nothing_of_the_attempt() {
	let dir = TempDir::new();
	let db = with_two_services(&dir).await;
	let healer = db.confined_to("healer");

	let refused = err(healer
		.write(|tx| {
			tx.execute("INSERT INTO healer_notes (note) VALUES ('before')", [])?;
			// The error is dropped on purpose: the write must fail whatever the closure does
			let _ = tx.execute("DELETE FROM downloads_notes", []);
			let _ = tx.execute("UPDATE users SET role = 'admin'", []);
			Ok::<_, DbError>(())
		})
		.await);
	let made = err(healer
		.write(|tx| Ok::<_, DbError>(tx.execute_batch("CREATE TABLE downloads_more (id)")?))
		.await);
	let copied = err(healer
		.write(|tx| {
			Ok::<_, DbError>(tx.execute(
				"INSERT INTO healer_notes (note) SELECT token_hash FROM sessions",
				[],
			)?)
		})
		.await);

	assert!(
		matches!(&refused, DbError::Outside { object, .. } if object == "table downloads_notes"),
		"{refused}"
	);
	assert!(matches!(made, DbError::Outside { .. }), "{made}");
	assert!(
		matches!(&copied, DbError::Outside { object, .. } if object == "table sessions"),
		"{copied}"
	);
	assert_eq!(number(&db, "SELECT count(*) FROM healer_notes").await, 1);
	assert_eq!(number(&db, "SELECT count(*) FROM downloads_notes").await, 1);
	// The head's own writes go on as before
	execute(&db, "INSERT INTO downloads_notes (note) VALUES ('head')").await;
	assert_eq!(number(&db, "SELECT count(*) FROM downloads_notes").await, 2);
}

#[tokio::test]
async fn a_service_cannot_end_its_transaction_or_leave_the_file() {
	let dir = TempDir::new();
	let db = with_two_services(&dir).await;
	let healer = db.confined_to("healer");
	let other = dir.path().join("other.db").display().to_string();

	let committed = err(healer
		.write(|tx| Ok::<_, DbError>(tx.execute_batch("COMMIT")?))
		.await);
	let attached = err(healer
		.write(move |tx| {
			Ok::<_, DbError>(tx.execute_batch(&format!("ATTACH DATABASE '{other}' AS other"))?)
		})
		.await);
	let pragma = err(healer
		.read(|connection| {
			Ok::<_, DbError>(
				connection.query_row("PRAGMA table_list", [], |row| row.get::<_, String>(1))?,
			)
		})
		.await);

	assert!(matches!(committed, DbError::Sqlite(_)), "{committed}");
	assert!(matches!(attached, DbError::Outside { .. }), "{attached}");
	assert!(matches!(pragma, DbError::Outside { .. }), "{pragma}");
	assert!(format!("{healer:?}").contains("healer"));
}

/// A database with one reader, so every read runs on the same connection and its cache of
/// prepared statements.
async fn with_one_reader(dir: &TempDir) -> Database {
	let db = with_two_services(dir).await;
	ok(db.close().await);
	ok(Database::open(dir.path().join("octarr.db"), DbOptions { readers: 1 }).await)
}

/// A count through `prepare_cached`, which keeps the compiled statement on the connection.
fn cached_count(connection: &Connection, sql: &str) -> Result<i64, DbError> {
	Ok(connection
		.prepare_cached(sql)?
		.query_row([], |row| row.get(0))?)
}

#[tokio::test]
async fn a_statement_the_head_cached_is_compiled_again_for_a_service() {
	let dir = TempDir::new();
	let db = with_one_reader(&dir).await;
	let healer = db.confined_to("healer");
	let sql = "SELECT count(*) FROM sessions";

	let head = ok(db
		.read(move |connection| cached_count(connection, sql))
		.await);
	let read = err(healer
		.read(move |connection| cached_count(connection, sql))
		.await);
	ok(db
		.write(|tx| {
			Ok::<_, DbError>(
				tx.prepare_cached("UPDATE settings SET value = value")?
					.execute([])?,
			)
		})
		.await);
	let written = err(healer
		.write(|tx| {
			Ok::<_, DbError>(
				tx.prepare_cached("UPDATE settings SET value = value")?
					.execute([])?,
			)
		})
		.await);

	assert_eq!(head, 0);
	assert!(
		matches!(&read, DbError::Outside { object, .. } if object == "table sessions"),
		"{read}"
	);
	assert!(
		matches!(&written, DbError::Outside { object, .. } if object == "table settings"),
		"{written}"
	);
}

#[tokio::test]
async fn a_statement_one_service_cached_is_compiled_again_for_another() {
	let dir = TempDir::new();
	let db = with_one_reader(&dir).await;
	let healer = db.confined_to("healer");
	let downloads = db.confined_to("downloads");
	let sql = "SELECT count(*) FROM downloads_notes";

	let own = ok(downloads
		.read(move |connection| cached_count(connection, sql))
		.await);
	let theirs = err(healer
		.read(move |connection| cached_count(connection, sql))
		.await);
	ok(downloads
		.write(|tx| {
			Ok::<_, DbError>(
				tx.prepare_cached("DELETE FROM downloads_notes WHERE id < 0")?
					.execute([])?,
			)
		})
		.await);
	let deleted = err(healer
		.write(|tx| {
			Ok::<_, DbError>(
				tx.prepare_cached("DELETE FROM downloads_notes WHERE id < 0")?
					.execute([])?,
			)
		})
		.await);

	assert_eq!(own, 1);
	assert!(
		matches!(&theirs, DbError::Outside { object, .. } if object == "table downloads_notes"),
		"{theirs}"
	);
	assert!(
		matches!(&deleted, DbError::Outside { object, .. } if object == "table downloads_notes"),
		"{deleted}"
	);
}

#[tokio::test]
async fn a_service_cannot_reach_the_statistics_or_the_sequences() {
	let dir = TempDir::new();
	let db = with_two_services(&dir).await;
	execute(
		&db,
		"CREATE TABLE healer_counted (id INTEGER PRIMARY KEY AUTOINCREMENT, note TEXT);
		CREATE INDEX healer_notes_by_note ON healer_notes (note);
		INSERT INTO healer_counted (note) VALUES ('one');
		ANALYZE;",
	)
	.await;
	let healer = db.confined_to("healer");
	let read = |sql: &'static str| {
		let healer = healer.clone();

		async move {
			healer
				.read(move |connection| {
					Ok::<_, DbError>(connection.query_row(sql, [], |row| row.get::<_, i64>(0))?)
				})
				.await
		}
	};
	let write = |sql: &'static str| {
		let healer = healer.clone();

		async move {
			healer
				.write(move |tx| Ok::<_, DbError>(tx.execute_batch(sql)?))
				.await
		}
	};

	let statistics = err(read("SELECT count(*) FROM sqlite_stat1").await);
	let sequences = err(read("SELECT count(*) FROM sqlite_sequence").await);
	let schema = err(read("SELECT count(*) FROM sqlite_schema").await);
	let reset = err(write("UPDATE sqlite_sequence SET seq = 1000").await);
	let forgotten = err(write("DELETE FROM sqlite_stat1").await);
	let analyzed = err(write("ANALYZE healer_notes").await);
	// Its own inserts still count up its own sequence
	ok(write("INSERT INTO healer_counted (note) VALUES ('two')").await);

	assert!(
		matches!(&statistics, DbError::Outside { object, .. } if object == "table sqlite_stat1"),
		"{statistics}"
	);
	assert!(
		matches!(&sequences, DbError::Outside { object, .. } if object == "table sqlite_sequence"),
		"{sequences}"
	);
	assert!(matches!(schema, DbError::Outside { .. }), "{schema}");
	assert!(
		matches!(&reset, DbError::Outside { object, .. } if object == "table sqlite_sequence"),
		"{reset}"
	);
	assert!(
		matches!(&forgotten, DbError::Outside { object, .. } if object == "table sqlite_stat1"),
		"{forgotten}"
	);
	assert!(matches!(analyzed, DbError::Outside { .. }), "{analyzed}");
	assert_eq!(
		number(
			&db,
			"SELECT seq FROM sqlite_sequence WHERE name = 'healer_counted'"
		)
		.await,
		2
	);
}

#[tokio::test]
async fn a_service_cannot_change_a_schema_while_the_engine_runs() {
	let dir = TempDir::new();
	let db = with_two_services(&dir).await;
	let healer = db.confined_to("healer");
	let write = |sql: &'static str| {
		let healer = healer.clone();

		async move {
			healer
				.write(move |tx| Ok::<_, DbError>(tx.execute_batch(sql)?))
				.await
		}
	};

	// Its own table renamed into the head's names, where its migrations could never put it
	let renamed = err(write("ALTER TABLE healer_notes RENAME TO sessions_old").await);
	let made = err(write("CREATE TABLE healer_more (id INTEGER PRIMARY KEY)").await);
	let indexed = err(write("CREATE INDEX healer_notes_by_note ON healer_notes (note)").await);
	let dropped = err(write("DROP TABLE healer_notes").await);
	let viewed = err(write("CREATE VIEW healer_users AS SELECT * FROM users").await);

	for (refused, object) in [
		(&renamed, "table healer_notes"),
		(&made, "table healer_more"),
		(&indexed, "index healer_notes_by_note"),
		(&dropped, "table healer_notes"),
		(&viewed, "view healer_users"),
	] {
		assert!(
			matches!(refused, DbError::Outside { object: named, .. } if named == object),
			"{refused}"
		);
	}

	assert_eq!(number(&db, "SELECT count(*) FROM healer_notes").await, 1);
	assert_eq!(
		number(
			&db,
			"SELECT count(*) FROM sqlite_schema WHERE name LIKE 'healer%' OR name = 'sessions_old'"
		)
		.await,
		1
	);
}
