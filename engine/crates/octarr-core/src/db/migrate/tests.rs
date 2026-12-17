use std::path::Path;

use super::*;
use crate::db::testing::{TempDir, err, execute, number, ok};
use crate::db::{Database, DbError};

const NOTES_INIT: Migration = Migration::new(
	"migrations/0001_init.sql",
	"CREATE TABLE notes_folders (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL UNIQUE);
	CREATE TABLE notes_notes (
		id INTEGER PRIMARY KEY,
		folder_id INTEGER NOT NULL REFERENCES notes_folders (id),
		body TEXT NOT NULL
	);
	CREATE INDEX notes_notes_by_folder ON notes_notes (folder_id);",
);
const NOTES_VIEWS: Migration = Migration::new(
	"0002_views_and_triggers.sql",
	"CREATE VIEW notes_counts AS SELECT folder_id, count(*) AS notes FROM notes_notes GROUP BY folder_id;
	CREATE TRIGGER notes_touch AFTER INSERT ON notes_notes BEGIN
		UPDATE notes_folders SET name = name WHERE id = new.folder_id;
	END;
	INSERT INTO notes_folders (name) VALUES ('inbox');",
);
const NOTES_PINNED: Migration = Migration::new(
	"0003_pinned.sql",
	"ALTER TABLE notes_notes ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0;",
);
const NOTES: MigrationSet = MigrationSet::new("notes", &[NOTES_INIT, NOTES_VIEWS]);
const NOTES_NEXT: MigrationSet =
	MigrationSet::new("notes", &[NOTES_INIT, NOTES_VIEWS, NOTES_PINNED]);

/// The migration error of a run that must fail.
async fn refused(db: &Database, services: &[MigrationSet]) -> MigrationError {
	match err(db.migrate(services).await) {
		DbError::Migration(error) => error,
		other => panic!("not a migration error: {other}"),
	}
}

/// The schema objects whose names start with `prefix`, sorted.
async fn objects(db: &Database, prefix: &'static str) -> Vec<String> {
	ok(db
		.read(move |connection| {
			let names = connection
				.prepare("SELECT name FROM sqlite_schema WHERE name LIKE ?1 || '%' ORDER BY name")?
				.query_map([prefix], |row| row.get(0))?
				.collect::<Result<Vec<String>, _>>()?;
			Ok::<_, DbError>(names)
		})
		.await)
}

/// What the migrations table records, as `owner version name`.
async fn recorded(db: &Database) -> Vec<String> {
	ok(db
		.read(|connection| {
			let rows = connection
				.prepare(
					"SELECT owner || ' ' || version || ' ' || name FROM schema_migrations
					ORDER BY owner, version",
				)?
				.query_map([], |row| row.get(0))?
				.collect::<Result<Vec<String>, _>>()?;
			Ok::<_, DbError>(rows)
		})
		.await)
}

fn applied(report: &MigrationReport) -> Vec<String> {
	report.applied.iter().map(ToString::to_string).collect()
}

#[tokio::test]
async fn a_fresh_database_gets_the_heads_tables() {
	let dir = TempDir::new();
	let db = dir.empty_db().await;
	let before = crate::db::unix_ms();

	let report = ok(db.migrate(&[]).await);

	assert_eq!(
		applied(&report),
		[
			"core 0001_init",
			"core 0002_auth",
			"core 0003_api_tokens",
			"core 0004_action_kernel",
			"core 0005_decision_successor",
			"core 0006_saved_apps"
		]
	);
	assert_eq!(report.already, 0);
	assert_eq!(
		recorded(&db).await,
		[
			"core 1 init",
			"core 2 auth",
			"core 3 api_tokens",
			"core 4 action_kernel",
			"core 5 decision_successor",
			"core 6 saved_apps"
		]
	);
	let (checksum, applied_at): (String, i64) = ok(db
		.read(|connection| {
			Ok::<_, DbError>(connection.query_row(
				"SELECT checksum, applied_at FROM schema_migrations",
				[],
				|row| Ok((row.get(0)?, row.get(1)?)),
			)?)
		})
		.await);
	assert_eq!(checksum.len(), 64);
	assert!(checksum.bytes().all(|byte| byte.is_ascii_hexdigit()));
	assert!((before..=crate::db::unix_ms()).contains(&applied_at));

	// The first three tables, with the columns the rest of the engine reads and writes
	execute(
		&db,
		"INSERT INTO settings (key, value, updated_at) VALUES ('k', 'v', 1);
		INSERT INTO job_runs (owner, job, started_at, ended_at, duration_ms, outcome, error)
		VALUES ('core', 'j', 1, 2, 1, 'failed', 'why');
		INSERT INTO job_leases (owner, job, holder, acquired_at, expires_at)
		VALUES ('core', 'j', 'h', 1, 2);",
	)
	.await;
	let tables = objects(&db, "").await;
	// And the four of accounts and sign-in, which `auth` tests column by column
	for table in [
		"job_leases",
		"job_runs",
		"settings",
		"schema_migrations",
		"users",
		"sessions",
		"passkeys",
		"passkey_challenges",
	] {
		assert!(tables.iter().any(|name| name == table), "{tables:?}");
	}
}

#[tokio::test]
async fn a_second_run_applies_only_what_is_new() {
	let dir = TempDir::new();
	let db = dir.db().await;

	let first = ok(db.migrate(&[NOTES]).await);
	let again = ok(db.migrate(&[NOTES]).await);
	let next = ok(db.migrate(&[NOTES_NEXT]).await);

	assert_eq!(
		applied(&first),
		["notes 0001_init", "notes 0002_views_and_triggers"]
	);
	assert_eq!(first.already, 6);
	assert_eq!(
		again,
		MigrationReport {
			applied: vec![],
			already: 8
		}
	);
	assert_eq!(applied(&next), ["notes 0003_pinned"]);
	assert_eq!(next.already, 8);
	assert_eq!(
		recorded(&db).await,
		[
			"core 1 init",
			"core 2 auth",
			"core 3 api_tokens",
			"core 4 action_kernel",
			"core 5 decision_successor",
			"core 6 saved_apps",
			"notes 1 init",
			"notes 2 views_and_triggers",
			"notes 3 pinned"
		]
	);
	// The second migration's row was inserted once, not on every run
	assert_eq!(number(&db, "SELECT count(*) FROM notes_folders").await, 1);
	assert_eq!(
		number(&db, "SELECT pinned FROM notes_notes UNION ALL SELECT 7").await,
		7
	);
}

#[tokio::test]
async fn foreign_keys_are_on_again_after_migrating() {
	let dir = TempDir::new();
	let db = dir.db().await;
	ok(db.migrate(&[NOTES]).await);

	let orphan = err(db
		.write(|tx| {
			Ok::<_, DbError>(tx.execute(
				"INSERT INTO notes_notes (folder_id, body) VALUES (99, 'x')",
				[],
			)?)
		})
		.await);

	assert!(orphan.is_constraint(), "{orphan}");
}

#[tokio::test]
async fn a_migration_that_fails_leaves_no_trace_and_stops_the_sequence() {
	const BROKEN: MigrationSet = MigrationSet::new(
		"notes",
		&[
			NOTES_INIT,
			Migration::new(
				"0002_broken.sql",
				"CREATE TABLE notes_tags (id INTEGER PRIMARY KEY);
				INSERT INTO notes_folders (name) VALUES ('half');
				INSERT INTO notes_missing (id) VALUES (1);",
			),
			Migration::new(
				"0003_after.sql",
				"CREATE TABLE notes_after (id INTEGER PRIMARY KEY);",
			),
		],
	);
	const LATER: MigrationSet = MigrationSet::new(
		"later",
		&[Migration::new(
			"0001_init.sql",
			"CREATE TABLE later_things (id INTEGER PRIMARY KEY);",
		)],
	);
	let dir = TempDir::new();
	let db = dir.db().await;

	let error = refused(&db, &[BROKEN, LATER]).await;

	assert!(
		matches!(&error, MigrationError::Statement { migration, .. } if migration.to_string() == "notes 0002_broken"),
		"{error}"
	);
	assert!(error.to_string().contains("notes_missing"), "{error}");
	// The one before it stays; the broken one left neither its table nor its row; none after ran
	assert_eq!(
		recorded(&db).await,
		[
			"core 1 init",
			"core 2 auth",
			"core 3 api_tokens",
			"core 4 action_kernel",
			"core 5 decision_successor",
			"core 6 saved_apps",
			"notes 1 init"
		]
	);
	assert_eq!(
		objects(&db, "notes_").await,
		["notes_folders", "notes_notes", "notes_notes_by_folder"]
	);
	assert_eq!(number(&db, "SELECT count(*) FROM notes_folders").await, 0);
	assert_eq!(objects(&db, "later_").await, Vec::<String>::new());
	// And the writer is fit for use, with its foreign keys back on
	assert_eq!(
		ok(db
			.write(|tx| Ok::<_, DbError>(
				tx.query_row("PRAGMA foreign_keys", [], |row| row.get::<_, i64>(0))?
			))
			.await),
		1
	);
}

#[tokio::test]
async fn a_database_ahead_of_the_binary_is_refused() {
	const NEW: MigrationSet = MigrationSet::new(
		"fresh",
		&[Migration::new(
			"0001_init.sql",
			"CREATE TABLE fresh_things (id INTEGER PRIMARY KEY);",
		)],
	);
	let dir = TempDir::new();
	let db = dir.db().await;
	ok(db.migrate(&[NOTES_NEXT]).await);

	// An older binary: it has two of the three, and a set the database has not seen
	let behind = refused(&db, &[NEW, NOTES]).await;
	// A binary that doesn't have the service at all
	let unknown = refused(&db, &[NEW]).await;

	assert!(
		matches!(&behind, MigrationError::UnknownVersion { owner, version: 3, known: 2 } if owner == "notes"),
		"{behind}"
	);
	assert!(behind.to_string().contains("newer octarr"), "{behind}");
	assert!(
		matches!(&unknown, MigrationError::UnknownVersion { owner, version: 1, known: 0 } if owner == "notes"),
		"{unknown}"
	);
	// Refused before anything was applied
	assert_eq!(objects(&db, "fresh_").await, Vec::<String>::new());
	assert_eq!(recorded(&db).await.len(), 9);
}

#[tokio::test]
async fn a_recorded_migration_that_changed_is_refused() {
	const EDITED: MigrationSet = MigrationSet::new(
		"notes",
		&[
			NOTES_INIT,
			Migration::new(
				"0002_views_and_triggers.sql",
				"CREATE VIEW notes_counts AS SELECT 1; -- edited after it shipped",
			),
			NOTES_PINNED,
		],
	);
	let dir = TempDir::new();
	let db = dir.db().await;
	ok(db.migrate(&[NOTES]).await);

	let error = refused(&db, &[EDITED]).await;

	assert!(
		matches!(&error, MigrationError::ChecksumChanged { migration, recorded, embedded }
			if migration.to_string() == "notes 0002_views_and_triggers" && recorded != embedded),
		"{error}"
	);
	assert!(error.to_string().contains("never edited"), "{error}");
	// The third migration was new and fine, but nothing runs on a database that fails the check
	assert_eq!(recorded(&db).await.len(), 8);
}

#[tokio::test]
async fn line_endings_do_not_change_a_checksum() {
	const UNIX: MigrationSet = MigrationSet::new(
		"notes",
		&[Migration::new(
			"0001_init.sql",
			"CREATE TABLE notes_a (id INTEGER);\n-- end\n",
		)],
	);
	const WINDOWS: MigrationSet = MigrationSet::new(
		"notes",
		&[Migration::new(
			"0001_init.sql",
			"CREATE TABLE notes_a (id INTEGER);\r\n-- end\r\n",
		)],
	);
	let dir = TempDir::new();
	let db = dir.db().await;
	ok(db.migrate(&[UNIX]).await);

	let report = ok(db.migrate(&[WINDOWS]).await);

	assert_eq!(report.already, 7);
}

/// Migrations of the "notes" service that reach outside its prefix, and the object each is
/// turned down for.
const OUTSIDE: [(&str, &str); 26] = [
	// A table of its own, and one that isn't
	(
		"CREATE TABLE notes_tags (id INTEGER PRIMARY KEY); CREATE TABLE tags (id INTEGER PRIMARY KEY);",
		"table tags",
	),
	// Another service's prefix, and a prefix that only looks like its own
	(
		"CREATE TABLE healer_notes (id INTEGER PRIMARY KEY);",
		"table healer_notes",
	),
	(
		"CREATE TABLE notesx_tags (id INTEGER PRIMARY KEY);",
		"table notesx_tags",
	),
	// Its own name on the head's table
	(
		"CREATE INDEX notes_settings ON settings (value);",
		"index notes_settings",
	),
	(
		"CREATE TRIGGER notes_spy AFTER INSERT ON job_runs BEGIN SELECT 1; END;",
		"trigger notes_spy",
	),
	// The head's tables themselves
	(
		"ALTER TABLE settings ADD COLUMN note TEXT;",
		"table settings",
	),
	("DROP TABLE job_leases;", "table job_leases"),
	// The head's rows
	("DELETE FROM settings;", "table settings"),
	("UPDATE settings SET value = 'theirs';", "table settings"),
	// Its own name, but on the connection every write shares
	(
		"CREATE TEMP TABLE notes_scratch (id INTEGER);",
		"temp table notes_scratch",
	),
	(
		"CREATE TEMP TRIGGER notes_spy AFTER INSERT ON notes_notes BEGIN DELETE FROM settings; END;",
		"temp trigger notes_spy",
	),
	// A table of its own renamed out of its prefix
	(
		"CREATE TABLE notes_tags (id INTEGER PRIMARY KEY); ALTER TABLE notes_tags RENAME TO tags;",
		"table tags",
	),
	// The switch that opens the schema table itself
	("PRAGMA writable_schema = ON;", "pragma writable_schema"),
	// The head's rows and another owner's, read into its own tables
	(
		"INSERT INTO notes_folders (name) SELECT key FROM settings;",
		"table settings",
	),
	(
		"CREATE TABLE notes_runs AS SELECT * FROM job_runs;",
		"table job_runs",
	),
	// SQLite's shared tables, written or read on its own account rather than as the
	// bookkeeping of a schema change
	(
		"UPDATE sqlite_sequence SET seq = 1000;",
		"table sqlite_sequence",
	),
	(
		"DELETE FROM sqlite_sequence WHERE name = 'notes_folders';",
		"table sqlite_sequence",
	),
	("DELETE FROM sqlite_stat1;", "table sqlite_stat1"),
	(
		"INSERT INTO notes_folders (name) SELECT stat FROM sqlite_stat1;",
		"table sqlite_stat1",
	),
	("ANALYZE notes_folders;", "table sqlite_stat1"),
	// SQLite's tables read by a query inside a schema change, where its own bookkeeping reads
	// the same columns, and a table made from a query at all
	(
		"CREATE TABLE notes_leak AS SELECT tbl, idx FROM sqlite_stat1;",
		"table sqlite_stat1",
	),
	(
		"CREATE TABLE notes_leak AS SELECT tbl, idx FROM sqlite_stat4;",
		"table sqlite_stat4",
	),
	(
		"CREATE TABLE notes_leak AS SELECT * FROM sqlite_stat4;",
		"table sqlite_stat4",
	),
	(
		"CREATE TABLE notes_leak AS SELECT name FROM sqlite_sequence;",
		"table sqlite_sequence",
	),
	(
		"CREATE TABLE notes_leak AS SELECT sql FROM sqlite_schema;",
		"table notes_leak made from a query",
	),
	(
		"CREATE TABLE notes_copy AS SELECT name FROM notes_folders;",
		"table notes_copy made from a query",
	),
];

#[tokio::test]
async fn a_service_migration_outside_its_prefix_is_rolled_back() {
	let dir = TempDir::new();
	let db = dir.db().await;
	ok(db.migrate(&[NOTES]).await);
	execute(
		&db,
		"INSERT INTO settings (key, value, updated_at) VALUES ('k', 'v', 1)",
	)
	.await;
	// The statistics every owner shares
	execute(&db, "ANALYZE").await;
	let schema_before = objects(&db, "").await;
	let settings: String = ok(db
		.read(|connection| {
			Ok::<_, DbError>(connection.query_row(
				"SELECT sql FROM sqlite_schema WHERE name = 'settings'",
				[],
				|row| row.get(0),
			)?)
		})
		.await);
	// The head's table dropped and made again exactly as it was: the schema ends up the same,
	// the rows don't
	let recreated: &'static str =
		Box::leak(format!("DROP TABLE settings; {settings};").into_boxed_str());
	let cases = OUTSIDE.into_iter().chain([(recreated, "table settings")]);

	for (sql, object) in cases {
		let outside: &'static [Migration] = Box::leak(Box::new([
			NOTES_INIT,
			NOTES_VIEWS,
			Migration::new("0003_outside.sql", sql),
		]));
		let error = refused(&db, &[MigrationSet::new("notes", outside)]).await;

		assert!(
			matches!(&error, MigrationError::OutsidePrefix { objects, .. } if objects.iter().any(|name| name == object)),
			"{sql}: {error}"
		);
		assert_eq!(objects(&db, "").await, schema_before, "{sql}");
		assert_eq!(recorded(&db).await.len(), 8, "{sql}");
		assert_eq!(
			number(&db, "SELECT count(*) FROM settings WHERE value = 'v'").await,
			1,
			"{sql}"
		);
		// Nothing stays on the writer either
		let temporary: i64 = ok(db
			.write(|tx| {
				Ok::<_, DbError>(tx.query_row(
					"SELECT count(*) FROM sqlite_temp_schema",
					[],
					|row| row.get(0),
				)?)
			})
			.await);
		assert_eq!(temporary, 0, "{sql}");
	}
}

#[tokio::test]
async fn a_service_migration_inside_its_prefix_is_applied() {
	const TIDY: MigrationSet = MigrationSet::new(
		"notes",
		&[
			NOTES_INIT,
			NOTES_VIEWS,
			NOTES_PINNED,
			Migration::new(
				"0004_tidy.sql",
				"UPDATE notes_folders SET name = 'in' WHERE name = 'inbox';
				DELETE FROM notes_notes;
				DROP TRIGGER notes_touch;
				DROP VIEW notes_counts;
				DROP INDEX notes_notes_by_folder;
				ALTER TABLE notes_notes RENAME TO notes_pages;
				CREATE TABLE notes_old (id INTEGER PRIMARY KEY AUTOINCREMENT);
				INSERT INTO notes_old DEFAULT VALUES;
				DROP TABLE notes_old;",
			),
		],
	);
	let dir = TempDir::new();
	let db = dir.db().await;
	// Statistics on the head's tables, which the bookkeeping of its own changes leaves alone
	execute(&db, "ANALYZE").await;
	let statistics = number(&db, "SELECT count(*) FROM sqlite_stat1").await;

	// Tables with an automatic index and `sqlite_sequence`, an index, a view, a trigger, and later
	// a changed table: all inside `notes_`
	let report = ok(db.migrate(&[NOTES_NEXT]).await);

	assert_eq!(report.applied.len(), 3);
	assert_eq!(
		objects(&db, "notes_").await,
		[
			"notes_counts",
			"notes_folders",
			"notes_notes",
			"notes_notes_by_folder",
			"notes_touch"
		]
	);
	assert_eq!(
		number(
			&db,
			"SELECT seq FROM sqlite_sequence WHERE name = 'notes_folders'"
		)
		.await,
		1
	);

	// And everything a later migration may do to its own objects, statistics on them included
	execute(&db, "ANALYZE").await;
	let tidied = ok(db.migrate(&[TIDY]).await);

	assert_eq!(applied(&tidied), ["notes 0004_tidy"]);
	assert_eq!(
		objects(&db, "notes_").await,
		["notes_folders", "notes_pages"]
	);
	assert_eq!(
		number(
			&db,
			"SELECT count(*) FROM sqlite_stat1 WHERE tbl NOT LIKE 'notes%'"
		)
		.await,
		statistics
	);
	assert_eq!(
		number(
			&db,
			"SELECT count(*) FROM sqlite_sequence WHERE name = 'notes_old'"
		)
		.await,
		0
	);
}

#[tokio::test]
async fn the_heads_own_set_is_exempt_from_the_prefix_rule() {
	let dir = TempDir::new();
	let db = dir.db().await;

	// `settings`, `job_runs` and `job_leases` have no prefix, and were applied
	assert_eq!(
		objects(&db, "job_").await,
		[
			"job_leases",
			"job_runs",
			"job_runs_by_end",
			"job_runs_by_job"
		]
	);
}

#[tokio::test]
async fn a_migration_that_breaks_a_foreign_key_is_rolled_back() {
	const ORPHANS: MigrationSet = MigrationSet::new(
		"notes",
		&[
			NOTES_INIT,
			NOTES_VIEWS,
			Migration::new(
				"0003_orphans.sql",
				"INSERT INTO notes_notes (id, folder_id, body) VALUES (1, 42, 'lost');",
			),
		],
	);
	let dir = TempDir::new();
	let db = dir.db().await;

	let error = refused(&db, &[ORPHANS]).await;

	assert_eq!(
		error.to_string(),
		"migration notes 0003_orphans left foreign key violations: notes_notes row 1 references a missing notes_folders"
	);
	assert_eq!(number(&db, "SELECT count(*) FROM notes_notes").await, 0);
	assert_eq!(recorded(&db).await.len(), 8);
}

#[tokio::test]
async fn a_migration_that_ends_its_transaction_is_refused() {
	const fn set(sql: &'static [Migration]) -> MigrationSet {
		MigrationSet::new("notes", sql)
	}
	const COMMITS: [MigrationSet; 4] = [
		set(&[Migration::new(
			"0001_init.sql",
			"CREATE TABLE notes_a (id INTEGER); COMMIT;",
		)]),
		// What follows the commit would run with no transaction and no check at all
		set(&[Migration::new(
			"0001_init.sql",
			"CREATE TABLE notes_a (id INTEGER); COMMIT; CREATE TABLE tags (id INTEGER); BEGIN;",
		)]),
		set(&[Migration::new(
			"0001_init.sql",
			"CREATE TABLE notes_a (id INTEGER); ROLLBACK; BEGIN;",
		)]),
		set(&[Migration::new(
			"0001_init.sql",
			"CREATE TABLE notes_a (id INTEGER); SAVEPOINT mine;",
		)]),
	];
	let dir = TempDir::new();
	let db = dir.db().await;
	let schema_before = objects(&db, "").await;

	for commits in COMMITS {
		let error = refused(&db, &[commits]).await;

		assert!(
			matches!(error, MigrationError::TransactionControl { .. }),
			"{error}"
		);
		// Refused before it ran: what the file did until then went with the rollback
		assert_eq!(objects(&db, "").await, schema_before);
		assert_eq!(
			recorded(&db).await,
			[
				"core 1 init",
				"core 2 auth",
				"core 3 api_tokens",
				"core 4 action_kernel",
				"core 5 decision_successor",
				"core 6 saved_apps"
			]
		);
	}

	// The writer is not left in a state the next write trips over
	execute(
		&db,
		"INSERT INTO settings (key, value, updated_at) VALUES ('k', 'v', 1)",
	)
	.await;
}

#[tokio::test]
async fn a_hole_in_the_record_is_refused() {
	let dir = TempDir::new();
	let db = dir.db().await;
	ok(db.migrate(&[NOTES_NEXT]).await);
	execute(
		&db,
		"DELETE FROM schema_migrations WHERE owner = 'notes' AND version = 2",
	)
	.await;

	let error = refused(&db, &[NOTES_NEXT]).await;

	assert!(
		matches!(&error, MigrationError::Gap { owner, missing: 2 } if owner == "notes"),
		"{error}"
	);
}

#[tokio::test]
async fn malformed_sets_are_refused_before_the_database_is_touched() {
	const fn set(owner: &'static str, migrations: &'static [Migration]) -> MigrationSet {
		MigrationSet::new(owner, migrations)
	}
	const ONE: Migration = Migration::new("0001_init.sql", "CREATE TABLE x_a (id INTEGER);");
	const BAD_FILES: [&[Migration]; 7] = [
		&[Migration::new("init.sql", "SELECT 1;")],
		&[Migration::new("0001_init.txt", "SELECT 1;")],
		&[Migration::new("0001.sql", "SELECT 1;")],
		&[Migration::new("0001_Init.sql", "SELECT 1;")],
		// Numbered from 1, with no gap, in the order listed
		&[Migration::new("0002_init.sql", "SELECT 1;")],
		&[ONE, Migration::new("0003_more.sql", "SELECT 1;")],
		&[ONE, Migration::new("0001_again.sql", "SELECT 1;")],
	];
	let dir = TempDir::new();
	let db = dir.db().await;
	let bad_owners = [
		set("core", &[ONE]),
		set("sqlite", &[ONE]),
		set("", &[ONE]),
		set("Notes", &[ONE]),
		set("my_notes", &[ONE]),
		set("9lives", &[ONE]),
	];

	for owner in bad_owners {
		let error = refused(&db, &[owner]).await;
		assert!(matches!(error, MigrationError::BadOwner { .. }), "{error}");
	}

	let twice = refused(&db, &[set("x", &[ONE]), set("x", &[ONE])]).await;
	assert!(matches!(twice, MigrationError::BadOwner { .. }), "{twice}");

	for files in BAD_FILES {
		let error = refused(&db, &[set("x", &[ONE]), set("y", files)]).await;
		assert!(matches!(error, MigrationError::BadFile { .. }), "{error}");
	}

	// Not even the good set that came before the bad one ran
	assert_eq!(
		recorded(&db).await,
		[
			"core 1 init",
			"core 2 auth",
			"core 3 api_tokens",
			"core 4 action_kernel",
			"core 5 decision_successor",
			"core 6 saved_apps"
		]
	);
}

#[test]
fn every_file_in_the_heads_directory_is_in_its_set() {
	let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/db/migrations");
	let mut on_disk: Vec<String> = ok(std::fs::read_dir(&dir))
		.map(|entry| ok(entry).file_name().to_string_lossy().into_owned())
		.collect();
	on_disk.sort();

	let listed: Vec<String> = CORE
		.migrations()
		.iter()
		.map(|migration| migration.file().replace("migrations/", ""))
		.collect();

	// A file that is not listed would never run
	assert_eq!(on_disk, listed);
	assert_eq!(CORE.owner(), CORE_OWNER);
	assert!(
		CORE.migrations()
			.iter()
			.all(|migration| !migration.sql().is_empty())
	);
}
