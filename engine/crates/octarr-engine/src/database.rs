//! The engine's database at boot and at shutdown: the data directory, the file, its migrations,
//! and the watch that tells `/readyz` and the metrics how it is doing.

use std::fs;
use std::os::unix::fs::DirBuilderExt as _;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use octarr_core::config::Storage;
use octarr_core::db::{Database, DbError, DbOptions, MigrationSet};
use octarr_core::log;
use octarr_core::metrics::{Gauge, Registry};
use octarr_core::server::ReadyCheck;
use octarr_core::supervisor::WEB_DATABASE;
use tokio::time::{Instant, MissedTickBehavior};

use crate::shutdown::Unclean;

/// How often the watch asks the database for a trivial read and measures its files.
const WATCH_EVERY: Duration = Duration::from_secs(5);
/// A read that takes longer than this has its answer: the database is not answering.
const WATCH_DEADLINE: Duration = Duration::from_secs(2);

/// Creates `dir` and its missing parents, owner-only. One that exists keeps the permissions its
/// operator gave it.
fn create(dir: &Path, what: &str) -> Result<(), String> {
	fs::DirBuilder::new()
		.recursive(true)
		.mode(0o700)
		.create(dir)
		.map_err(|error| format!("cannot create {what} {}: {error}", dir.display()))
}

/// Whether the file is the app's own database from before the engine: its migrations table has
/// the same name as the engine's and another shape.
async fn is_the_apps(db: &Database) -> Result<bool, DbError> {
	db.read(|connection| {
		Ok(connection.query_row(
			"SELECT EXISTS (SELECT 1 FROM pragma_table_info('schema_migrations'))
				AND NOT EXISTS (
					SELECT 1 FROM pragma_table_info('schema_migrations') WHERE name = 'owner'
				)",
			[],
			|row| row.get(0),
		)?)
	})
	.await
}

/// Applies what the database lacks, and says in one line what that was.
async fn migrate(
	db: &Database,
	storage: &Storage,
	services: &[MigrationSet],
) -> Result<(), String> {
	let path = db.path().display();
	let failed = |error: DbError| format!("cannot migrate {path}: {error}");

	if is_the_apps(db).await.map_err(failed)? {
		return Err(format!(
			"{path} holds the tables of the app from when it ran without the engine, not the engine's: to keep its accounts, move the file to {}, then start octarr again",
			storage.data_dir.join(WEB_DATABASE).display()
		));
	}

	let report = db.migrate(services).await.map_err(failed)?;
	let applied: Vec<String> = report.applied.iter().map(ToString::to_string).collect();

	if applied.is_empty() {
		log::info(format_args!("database {path} open, schema up to date"));
	} else {
		log::info(format_args!(
			"database {path} open, migrations applied: {}",
			applied.join(", ")
		));
	}

	Ok(())
}

/// The database file and its write-ahead log on disk, in bytes.
#[expect(
	clippy::cast_precision_loss,
	reason = "a size in bytes is exact in an f64 up to 8 PiB"
)]
fn bytes_on_disk(path: &Path) -> f64 {
	let mut wal = path.as_os_str().to_owned();
	wal.push("-wal");

	[path, Path::new(&wal)]
		.into_iter()
		.filter_map(|file| fs::metadata(file).ok())
		.map(|metadata| metadata.len())
		.sum::<u64>() as f64
}

/// What one look at the database found.
enum Look {
	Answers,
	/// It doesn't, and why.
	Silent(String),
	/// It was closed: the shutdown got here first.
	Closed,
}

/// Asks the database for a trivial read, and measures its files while there.
async fn look(db: &Database, size: &Gauge<0>) -> Look {
	let path = db.path().to_path_buf();
	let read = db.read(move |connection| {
		connection.query_row("SELECT 1", [], |_| Ok(()))?;
		// Here, on the blocking thread the read has anyway
		Ok::<_, DbError>(bytes_on_disk(&path))
	});

	match tokio::time::timeout(WATCH_DEADLINE, read).await {
		Ok(Ok(bytes)) => {
			size.set([], bytes);
			Look::Answers
		}
		Ok(Err(DbError::Closed)) => Look::Closed,
		Ok(Err(error)) => Look::Silent(error.to_string()),
		Err(_) => Look::Silent(format!("no answer in {} s", WATCH_DEADLINE.as_secs())),
	}
}

/// Looks at the database every [`WATCH_EVERY`] until it is closed, and keeps `answers` and the
/// size current. `/readyz` reads `answers` instead of asking the database itself, so a flood of
/// requests there never becomes a flood of reads.
async fn watch(db: Database, answers: Arc<AtomicBool>, size: Gauge<0>) {
	let mut tick = tokio::time::interval_at(Instant::now() + WATCH_EVERY, WATCH_EVERY);
	tick.set_missed_tick_behavior(MissedTickBehavior::Delay);

	loop {
		tick.tick().await;

		let silent = match look(&db, &size).await {
			Look::Answers => None,
			Look::Silent(why) => Some(why),
			Look::Closed => return,
		};
		let answered = answers.swap(silent.is_none(), Ordering::AcqRel);

		match (answered, silent) {
			(true, Some(why)) => {
				log::error(format_args!("the database stopped answering: {why}"));
			}
			(false, None) => log::info(format_args!("the database answers again")),
			_ => {}
		}
	}
}

/// Opens the engine's database, creating the data directory and the file when they are missing,
/// and migrates it: the head's own set, then `services` in the order given. What comes back is the
/// handle and what `/readyz` asks about it.
///
/// The error is one line for the log. The database is closed again when migrating fails.
pub async fn open(
	storage: &Storage,
	services: &[MigrationSet],
	registry: &Registry,
) -> Result<(Database, ReadyCheck), String> {
	let path = &storage.database_path;
	let dir = path.parent().unwrap_or(&storage.data_dir);

	create(&storage.data_dir, "the data directory")?;
	// The same directory unless `OCTARR_DATABASE_PATH` says otherwise
	create(dir, "the database's directory")?;

	let size = registry
		.gauge(
			"octarr_database_size_bytes",
			"The engine's database file and its write-ahead log on disk",
			[],
		)
		.map_err(|error| error.to_string())?;
	let db = Database::open(path, DbOptions::default())
		.await
		.map_err(|error| format!("{error}: octarr must be able to write to {}", dir.display()))?;

	let ready = match migrate(&db, storage, services).await {
		Ok(()) => match look(&db, &size).await {
			Look::Answers => Ok(()),
			Look::Silent(why) => Err(format!("{} does not answer a read: {why}", path.display())),
			Look::Closed => Err(format!("{} was closed during the boot", path.display())),
		},
		Err(problem) => Err(problem),
	};

	if let Err(problem) = ready {
		// Nothing was applied, or everything before the migration that failed: either way the
		// file is left as a clean close leaves it
		let _ = db.close().await;
		return Err(problem);
	}

	let answers = Arc::new(AtomicBool::new(true));
	tokio::spawn(watch(db.clone(), Arc::clone(&answers), size));

	let check = ReadyCheck {
		name: "database",
		ready: Box::new(move || answers.load(Ordering::Acquire)),
	};

	Ok((db, check))
}

/// Closes the database: the last of the last steps, once nothing else can ask for it.
///
/// # Errors
///
/// [`Unclean`] when the close reported an error, which it has logged: the file may have been left
/// with its write-ahead log beside it.
pub async fn close(db: Database) -> Result<(), Unclean> {
	match db.close().await {
		Ok(()) => {
			log::info(format_args!("database closed"));
			Ok(())
		}
		Err(error) => {
			log::error(format_args!("closing the database: {error}"));
			Err(Unclean)
		}
	}
}
