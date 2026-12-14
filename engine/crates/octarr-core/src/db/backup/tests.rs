use std::collections::BTreeMap;
use std::io::{Seek as _, SeekFrom, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::sync::mpsc;

use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::*;
use crate::db::testing::{TempDir, err, execute, number, ok};
use crate::db::{Migration, MigrationSet};

/// 2026-09-26T14:30:00Z.
const NOW: i64 = 1_790_433_000_000;
const HOUR: i64 = 3_600_000;

const SHELF: MigrationSet = MigrationSet::new(
	"shelf",
	&[Migration::new(
		"0001_init.sql",
		"CREATE TABLE shelf_authors (id INTEGER PRIMARY KEY, name TEXT NOT NULL);
		CREATE TABLE shelf_books (
			id INTEGER PRIMARY KEY,
			author_id INTEGER NOT NULL REFERENCES shelf_authors (id),
			title TEXT NOT NULL
		);
		INSERT INTO shelf_authors (id, name) VALUES (1, 'someone');
		INSERT INTO shelf_books (author_id, title) VALUES (1, 'first'), (1, 'second');",
	)],
);

/// A migrated database with a few rows, and the directory its backups go to.
async fn source(dir: &TempDir) -> (Database, PathBuf) {
	let db = dir.db().await;
	ok(db.migrate(&[SHELF]).await);
	(db, dir.path().join("backups"))
}

/// Every file in `dir`, hidden ones included, with its bytes.
fn snapshot(dir: &Path) -> BTreeMap<String, Vec<u8>> {
	ok(names(dir))
		.into_iter()
		.map(|name| {
			let bytes = ok(fs::read(dir.join(&name)));
			(name, bytes)
		})
		.collect()
}

fn listing(dir: &Path) -> Vec<String> {
	snapshot(dir).into_keys().collect()
}

fn mode(path: &Path) -> u32 {
	ok(fs::metadata(path)).permissions().mode() & 0o777
}

/// A place for a run's blocking work to stop at: what it calls there (it waits the first time
/// only), the notice that it arrived, and the sender that lets it go on.
fn hold() -> (
	impl Fn() + Send + 'static,
	UnboundedReceiver<()>,
	mpsc::Sender<()>,
) {
	let (arrive, arrived) = unbounded_channel();
	let (go_on, held) = mpsc::channel::<()>();
	let wait = move || {
		let _ = arrive.send(());
		// An error once the sender is gone: nothing waits a second time
		let _ = held.recv();
	};

	(wait, arrived, go_on)
}

/// A backup at `now_ms` whose copy `damage` gets its hands on before it is verified.
async fn damaged(
	db: &Database,
	backups: &Path,
	now_ms: i64,
	damage: impl Fn(&Path) -> Result<(), BackupError> + Send + 'static,
) -> BackupError {
	err(run_checked(db, backups, 7, now_ms, || false, damage, || ()).await)
}

#[test]
fn names_are_dated_in_utc_and_sort_by_time() {
	assert_eq!(backup_name(NOW + 123), "octarr-2026-09-26T14-30-00Z.db");
	assert_eq!(backup_name(0), "octarr-1970-01-01T00-00-00Z.db");
	// A leap day, and the last second of a year
	assert_eq!(
		backup_name(951_782_400_000),
		"octarr-2000-02-29T00-00-00Z.db"
	);
	assert_eq!(
		backup_name(4_102_444_799_000),
		"octarr-2099-12-31T23-59-59Z.db"
	);

	let mut later = [NOW + 26 * HOUR, NOW, NOW + 1000, NOW - 400 * 24 * HOUR].map(backup_name);
	later.sort();
	assert_eq!(
		later,
		[
			"octarr-2025-08-22T14-30-00Z.db",
			"octarr-2026-09-26T14-30-00Z.db",
			"octarr-2026-09-26T14-30-01Z.db",
			"octarr-2026-09-27T16-30-00Z.db"
		]
	);
}

#[test]
fn only_generated_names_count_as_backups() {
	assert!(is_backup_name(&backup_name(NOW)));
	assert!(is_backup_name("octarr-2024-02-29T23-59-59Z.db"));

	for other in [
		"octarr.db",
		"notes.txt",
		// An operator's copies
		"before-upgrade.db",
		"manual-octarr-2026-09-26T14-30-00Z.db",
		"octarr-2026-09-26T14-30-00Z.db.bak",
		"octarr-2026-09-26T14-30-00Z-keep.db",
		// A run's temporary file
		".octarr-2026-09-26T14-30-00Z.db.tmp",
		"octarr-2026-09-26T14:30:00Z.db",
		"octarr-2026-09-26T14-30-00.db",
		"octarr-2026-09-26T14-30-0Z.db",
		"octarr-+026-09-26T14-30-00Z.db",
	] {
		assert!(!is_backup_name(other), "{other}");
	}
}

#[tokio::test]
async fn a_backup_is_private_verified_and_restorable() {
	let dir = TempDir::new();
	let (db, backups) = source(&dir).await;

	let report = ok(run(&db, &backups, 7, NOW, || false).await);

	assert_eq!(report.path, backups.join("octarr-2026-09-26T14-30-00Z.db"));
	assert_eq!(report.pruned, 0);
	assert_eq!(report.bytes, ok(fs::metadata(&report.path)).len());
	assert_eq!(mode(&backups), 0o700);
	assert_eq!(mode(&report.path), 0o600);
	// One self-contained file, and nothing else: no temporary file, nothing SQLite left
	assert_eq!(listing(&backups), ["octarr-2026-09-26T14-30-00Z.db"]);

	// Restoring is opening the file: the rows and the migration record are there
	let restored_dir = TempDir::new();
	let restored_path = restored_dir.path().join("octarr.db");
	ok(fs::copy(&report.path, &restored_path));
	let restored = ok(Database::open(&restored_path, crate::db::DbOptions::default()).await);
	let migrated = ok(restored.migrate(&[SHELF]).await);
	assert_eq!(migrated.applied, vec![]);
	assert_eq!(migrated.already, 2);
	assert_eq!(
		number(&restored, "SELECT count(*) FROM shelf_books").await,
		2
	);
	assert_eq!(listing(&backups), ["octarr-2026-09-26T14-30-00Z.db"]);
}

#[tokio::test]
async fn the_copy_is_the_database_as_it_was_when_the_backup_began() {
	let dir = TempDir::new();
	let (db, backups) = source(&dir).await;
	// Enough pages for several steps of the copy
	execute(
		&db,
		"CREATE TABLE filler (id INTEGER PRIMARY KEY, body BLOB);
		WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 3000)
		INSERT INTO filler (body) SELECT randomblob(4000) FROM n;",
	)
	.await;
	let live = db.path().to_path_buf();
	let wrote = AtomicBool::new(false);

	// A write lands in the live database after the copy took its snapshot and before its first step
	let report = ok(run(&db, &backups, 7, NOW, move || {
		if !wrote.swap(true, Ordering::SeqCst) {
			let other = ok(Connection::open(&live));
			ok(other.execute("DELETE FROM filler WHERE id > 10", []));
		}

		false
	})
	.await);

	// Without the snapshot, the write would have restarted the copy, and the copy would have it
	let copy = ok(Connection::open(&report.path));
	let rows: i64 = ok(copy.query_row("SELECT count(*) FROM filler", [], |row| row.get(0)));
	assert_eq!(rows, 3000);
	assert_eq!(number(&db, "SELECT count(*) FROM filler").await, 10);
}

#[tokio::test]
async fn a_corrupted_copy_is_rejected_and_deleted() {
	let dir = TempDir::new();
	let (db, backups) = source(&dir).await;
	// Enough rows that the table's b-tree has many leaf pages
	execute(
		&db,
		"CREATE TABLE filler (id INTEGER PRIMARY KEY, n INTEGER NOT NULL);
		WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 50000)
		INSERT INTO filler (n) SELECT i FROM n;",
	)
	.await;
	let good = ok(run(&db, &backups, 7, NOW, || false).await);
	let before = snapshot(&backups);

	// Garbage over one page in the middle of the file
	let rejected = damaged(&db, &backups, NOW + HOUR, |copy| {
		let (page_size, pages) = {
			let connection = Connection::open(copy)?;
			(
				connection.query_row("PRAGMA page_size", [], |row| row.get::<_, u32>(0))?,
				connection.query_row("PRAGMA page_count", [], |row| row.get::<_, u32>(0))?,
			)
		};
		let mut file = ok(fs::OpenOptions::new().write(true).open(copy));
		ok(file.seek(SeekFrom::Start(u64::from(page_size) * u64::from(pages / 2))));
		ok(file.write_all(&vec![0xff; ok(usize::try_from(page_size))]));
		Ok(())
	})
	.await;

	// A row its table's CHECK forbids: every page is sound, the content is not
	let invalid = damaged(&db, &backups, NOW + 2 * HOUR, |copy| {
		let connection = Connection::open(copy)?;
		connection.pragma_update(None, "ignore_check_constraints", true)?;
		connection.execute(
			"INSERT INTO job_runs (owner, job, started_at, ended_at, duration_ms, outcome)
			VALUES ('core', 'j', 1, 2, 1, 'no such outcome')",
			[],
		)?;
		Ok(())
	})
	.await;

	assert!(
		matches!(&rejected, BackupError::Rejected(problem) if problem.contains("malformed")),
		"{rejected}"
	);
	assert!(
		matches!(&invalid, BackupError::Rejected(problem) if problem.contains("quick_check failed: CHECK constraint failed in job_runs")),
		"{invalid}"
	);
	// Nothing under a final name, no temporary file, and the good backup untouched
	assert_eq!(snapshot(&backups), before);
	assert!(good.path.exists());
}

#[tokio::test]
async fn a_copy_that_is_no_database_at_all_is_rejected() {
	let dir = TempDir::new();
	let (db, backups) = source(&dir).await;
	ok(run(&db, &backups, 7, NOW, || false).await);
	let before = snapshot(&backups);

	let unreadable = damaged(&db, &backups, NOW + HOUR, |copy| {
		ok(fs::write(copy, [0x5a; 8192]));
		Ok(())
	})
	.await;
	let truncated = damaged(&db, &backups, NOW + 2 * HOUR, |copy| {
		ok(ok(fs::OpenOptions::new().write(true).open(copy)).set_len(5000));
		Ok(())
	})
	.await;

	assert!(
		matches!(&unreadable, BackupError::Rejected(problem) if problem.contains("not a database")),
		"{unreadable}"
	);
	assert!(matches!(truncated, BackupError::Rejected(_)), "{truncated}");
	assert_eq!(snapshot(&backups), before);
}

#[tokio::test]
async fn a_copy_with_foreign_key_violations_is_rejected() {
	let dir = TempDir::new();
	let (db, backups) = source(&dir).await;

	let rejected = damaged(&db, &backups, NOW, |copy| {
		let connection = Connection::open(copy)?;
		connection.pragma_update(None, "foreign_keys", false)?;
		connection.execute("DELETE FROM shelf_authors", [])?;
		Ok(())
	})
	.await;

	assert_eq!(
		rejected.to_string(),
		"the backup was rejected: foreign_key_check found 2 violation(s): shelf_books row 1 references a missing shelf_authors; shelf_books row 2 references a missing shelf_authors"
	);
	assert_eq!(listing(&backups), Vec::<String>::new());
}

#[tokio::test]
async fn a_database_with_no_migrations_backs_up_too() {
	let dir = TempDir::new();
	let db = dir.empty_db().await;
	let backups = dir.path().join("backups");

	// Sound is enough: what the tables are is not the backup's business
	let report = ok(run(&db, &backups, 7, NOW, || false).await);

	assert_eq!(listing(&backups), ["octarr-2026-09-26T14-30-00Z.db"]);
	ok(Connection::open(&report.path));
}

#[tokio::test]
async fn a_copy_that_fails_part_way_leaves_nothing() {
	let dir = TempDir::new();
	let (db, backups) = source(&dir).await;
	ok(run(&db, &backups, 7, NOW, || false).await);
	let before = snapshot(&backups);

	let failed = damaged(&db, &backups, NOW + HOUR, |copy| {
		ok(ok(fs::OpenOptions::new().write(true).open(copy)).set_len(1024));
		Err(BackupError::io(
			"write the copy",
			io::Error::other("disk I/O error"),
		))
	})
	.await;
	let cancelled = err(run(&db, &backups, 7, NOW + 2 * HOUR, || true).await);

	assert_eq!(failed.to_string(), "cannot write the copy: disk I/O error");
	assert!(matches!(cancelled, BackupError::Cancelled), "{cancelled}");
	assert_eq!(snapshot(&backups), before);
}

#[tokio::test]
async fn a_run_given_up_on_while_its_copy_was_synced_publishes_nothing() {
	let dir = TempDir::new();
	let (db, backups) = source(&dir).await;
	ok(run(&db, &backups, 7, NOW, || false).await);
	let before = snapshot(&backups);
	// The timeout or the shutdown comes while the sync is stuck on a slow disk
	let given_up = Arc::new(AtomicBool::new(false));
	let cancelled = {
		let given_up = Arc::clone(&given_up);
		move || given_up.load(Ordering::SeqCst)
	};
	let synced = move || given_up.store(true, Ordering::SeqCst);

	let late = err(run_checked(&db, &backups, 7, NOW + HOUR, cancelled, |_| Ok(()), synced).await);

	assert!(matches!(late, BackupError::Cancelled), "{late}");
	assert_eq!(snapshot(&backups), before);
}

#[tokio::test]
async fn retention_keeps_the_newest_and_only_touches_generated_names() {
	let dir = TempDir::new();
	let (db, backups) = source(&dir).await;
	ok(fs::create_dir_all(&backups));
	let operators = [
		"before-upgrade.db",
		"manual-octarr-2020-01-01T00-00-00Z.db",
		"octarr-2020-01-01T00-00-00Z.db.bak",
		".keep",
	];
	for name in operators {
		ok(fs::write(backups.join(name), "the operator's"));
	}

	let mut pruned = Vec::new();
	for day in 0..5 {
		pruned.push(ok(run(&db, &backups, 3, NOW + day * 24 * HOUR, || false).await).pruned);
	}

	assert_eq!(pruned, [0, 0, 0, 1, 1]);
	let mut expected: Vec<String> = operators.map(str::to_owned).to_vec();
	expected.extend((2..5).map(|day| backup_name(NOW + day * 24 * HOUR)));
	expected.sort();
	assert_eq!(listing(&backups), expected);

	// Keeping none still keeps the one just made
	let last = ok(run(&db, &backups, 0, NOW + 9 * 24 * HOUR, || false).await);
	assert_eq!(last.pruned, 3);
	assert!(last.path.exists());
	assert_eq!(listing(&backups).len(), operators.len() + 1);
}

#[tokio::test]
async fn a_rejected_copy_never_displaces_a_good_backup() {
	let dir = TempDir::new();
	let (db, backups) = source(&dir).await;
	for day in 0..3 {
		ok(run(&db, &backups, 3, NOW + day * 24 * HOUR, || false).await);
	}
	let before = snapshot(&backups);

	// Retention is full: a bad copy must not push the oldest good one out
	let rejected = err(run_checked(
		&db,
		&backups,
		3,
		NOW + 3 * 24 * HOUR,
		|| false,
		|copy| {
			let connection = Connection::open(copy)?;
			connection.pragma_update(None, "foreign_keys", false)?;
			connection.execute("DELETE FROM shelf_authors", [])?;
			Ok(())
		},
		|| (),
	)
	.await);

	assert!(matches!(rejected, BackupError::Rejected(_)), "{rejected}");
	assert_eq!(snapshot(&backups), before);
}

#[tokio::test]
async fn only_old_leftovers_of_an_unfinished_run_are_removed() {
	let dir = TempDir::new();
	let (db, backups) = source(&dir).await;
	ok(fs::create_dir_all(&backups));
	let long_ago = SystemTime::now() - STALE_AFTER - Duration::from_mins(1);
	for stale in [
		".octarr-2026-09-20T00-00-00Z.db.0123456789abcdef.tmp",
		".octarr-2026-09-20T00-00-00Z.db.0123456789abcdef.tmp-journal",
		".octarr-2026-09-20T00-00-00Z.db.tmp-wal",
	] {
		ok(fs::write(backups.join(stale), "half a copy"));
		let file = ok(fs::File::options().write(true).open(backups.join(stale)));
		ok(file.set_modified(long_ago));
	}
	// The copy of a run that is still going, in this process or another
	let live = ".octarr-2026-09-26T14-29-59Z.db.fedcba9876543210.tmp";
	ok(fs::write(backups.join(live), "a copy in progress"));
	ok(fs::write(backups.join(".keep"), ""));

	ok(run(&db, &backups, 7, NOW, || false).await);

	assert_eq!(
		listing(&backups),
		[".keep", live, "octarr-2026-09-26T14-30-00Z.db"]
	);
}

#[tokio::test]
async fn runs_that_overlap_in_one_directory_leave_each_other_alone() {
	let dir = TempDir::new();
	let (db, backups) = source(&dir).await;
	let (wait, mut arrived, go_on) = hold();
	// The first run stops with its copy made and not yet verified
	let first = tokio::spawn({
		let (db, backups) = (db.clone(), backups.clone());
		async move {
			let verify = move |_: &Path| {
				wait();
				Ok(())
			};
			run_checked(&db, &backups, 7, NOW, || false, verify, || ()).await
		}
	});
	arrived.recv().await;

	// A second run, named for the same second, comes and goes meanwhile
	let second = ok(run(&db, &backups, 7, NOW, || false).await);
	ok(go_on.send(()));
	let first = ok(ok(first.await));

	// Neither took the other's copy for a leftover, nor its temporary file for its own
	assert_eq!(first.path, second.path);
	assert_eq!(listing(&backups), ["octarr-2026-09-26T14-30-00Z.db"]);
	let copy = ok(Connection::open(&first.path));
	let books: i64 = ok(copy.query_row("SELECT count(*) FROM shelf_books", [], |row| row.get(0)));
	assert_eq!(books, 2);
}

#[test]
fn a_run_nobody_waits_for_publishes_nothing_and_cleans_up() {
	let dir = TempDir::new();
	let backups = dir.path().join("backups");
	let runtime = ok(tokio::runtime::Builder::new_current_thread().build());

	runtime.block_on(async {
		let (db, _) = source(&dir).await;

		// Dropped between two steps of the copy, then with the copy made and not yet verified
		for during_copy in [true, false] {
			let (wait, mut arrived, go_on) = hold();
			let (db, backups) = (db.clone(), backups.clone());
			let task = tokio::spawn(async move {
				if during_copy {
					let cancelled = move || {
						wait();
						false
					};
					run(&db, &backups, 7, NOW, cancelled).await
				} else {
					let verify = move |_: &Path| {
						wait();
						Ok(())
					};
					run_checked(&db, &backups, 7, NOW, || false, verify, || ()).await
				}
			});
			arrived.recv().await;

			// What a job's timeout does to the run
			task.abort();
			assert!(err(task.await).is_cancelled());
			ok(go_on.send(()));
		}
	});
	// Returns once the blocking work both runs left behind has ended
	drop(runtime);

	assert_eq!(listing(&backups), Vec::<String>::new());
}

#[tokio::test]
async fn an_existing_directory_keeps_its_permissions_and_a_missing_parent_is_created() {
	let dir = TempDir::new();
	let (db, _) = source(&dir).await;
	let shared = dir.path().join("shared");
	ok(fs::create_dir(&shared));
	ok(fs::set_permissions(
		&shared,
		fs::Permissions::from_mode(0o750),
	));
	let nested = dir.path().join("a").join("b").join("backups");

	ok(run(&db, &shared, 7, NOW, || false).await);
	ok(run(&db, &nested, 7, NOW, || false).await);

	assert_eq!(mode(&shared), 0o750);
	assert_eq!(mode(&nested), 0o700);
	assert_eq!(mode(&shared.join(backup_name(NOW))), 0o600);
}

#[tokio::test]
async fn the_database_method_backs_up_now() {
	let dir = TempDir::new();
	let (db, backups) = source(&dir).await;
	let before = crate::db::unix_ms();

	let report = ok(db.backup(&backups, 2).await);

	let name = ok(report.path.strip_prefix(&backups))
		.to_string_lossy()
		.into_owned();
	assert!(is_backup_name(&name), "{name}");
	assert!(name >= backup_name(before - 1000) && name <= backup_name(before + 60_000));
}
