//! The online backup: a verified copy of the live database, published under a dated name.
//!
//! # What a run does
//!
//! 1. **The directory.** A missing one is created `0700`, its missing parents too; an existing one
//!    keeps the permissions its operator gave it.
//! 2. **Leftovers.** The temporary files of a run that never finished (a crash, a kill) are
//!    removed once they are [`STALE_AFTER`] old. A younger one may be the copy of a run that is
//!    still going, here or in another process, and is left alone.
//! 3. **The copy**, with SQLite's online backup API, into a temporary file of this run alone,
//!    `.octarr-<time>.db.<random>.tmp`, created `0600` before SQLite writes a byte. The source is
//!    one of the database's read-only connections, holding one read transaction for the whole
//!    copy: WAL lets writes go on meanwhile, and the copy is the snapshot at its start (without
//!    the transaction, a write would restart the copy). The pages go over in steps of
//!    [`PAGES_PER_STEP`]; between steps the copy asks whether it was cancelled, and stops cleanly.
//!    The copy is switched out of WAL mode, so it is one self-contained file.
//! 4. **Verification, on the temporary file.** `PRAGMA quick_check` must answer exactly `ok` and
//!    `PRAGMA foreign_key_check` must find nothing. A copy SQLite cannot read at all fails the same
//!    way.
//! 5. **Publish.** Only a verified copy is synced to disk, renamed to its final name
//!    `octarr-<YYYY-MM-DD>T<HH-MM-SS>Z.db` (UTC), and made durable by syncing the directory. A copy
//!    that fails is deleted and the error returned: no half-written file ever has a final name.
//! 6. **Retention**, after a publish only: the newest `keep` backups stay, the older ones go. Only
//!    names that are *exactly* what a run generates count: a file named anything else
//!    (`before-upgrade.db`, `octarr-….db.bak`) is the operator's and is never deleted.
//!
//! Runs into one directory may overlap: each has its own temporary file, and they publish and
//! prune one at a time (within this process).
//!
//! # A run nobody waits for
//!
//! The work is on blocking threads, which go on when the future of [`run`] is dropped (a job's
//! timeout does that). The run notices: it stops between steps of the copy, never publishes after
//! that, and removes its temporary file itself.

use std::collections::BTreeMap;
use std::ffi::c_int;
use std::fmt;
use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use rusqlite::backup::{Backup, StepResult};
use rusqlite::{Connection, OpenFlags};

use super::{Database, DbError, lock};

/// Pages copied per backup step (4 MiB with the default 4 KiB pages). Between steps the copy asks
/// whether it was cancelled.
pub const PAGES_PER_STEP: c_int = 1024;

/// How old a temporary file must be before a later run removes it as the leftover of a run that
/// died. No copy takes this long, so a file this old has no run behind it.
pub const STALE_AFTER: Duration = Duration::from_hours(24);

const NAME_PREFIX: &str = "octarr-";
const NAME_SUFFIX: &str = ".db";
const TEMP_SUFFIX: &str = ".tmp";

/// What SQLite may leave beside a database file.
const SIDECARS: [&str; 4] = ["", "-journal", "-wal", "-shm"];

const DAY_MS: i64 = 86_400_000;

/// What a backup produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupReport {
	/// The new backup file.
	pub path: PathBuf,
	/// Its size in bytes.
	pub bytes: u64,
	/// How many older backups retention removed.
	pub pruned: usize,
}

/// Why a backup failed.
#[derive(Debug)]
pub enum BackupError {
	/// A file operation failed; `context` says which (`create backups/`).
	Io {
		/// What was being done.
		context: String,
		/// What the system said.
		source: io::Error,
	},
	/// Reading the live database, or opening the copy, failed.
	Db(DbError),
	/// The copy failed verification and was deleted.
	Rejected(String),
	/// The run was cancelled before it published (a shutdown, or nobody waits for it any more),
	/// and its copy was deleted.
	Cancelled,
	/// The backup was published, but older backups could not be removed.
	Retention {
		/// The new backup file.
		path: PathBuf,
		/// One line per file that is still there.
		failures: Vec<String>,
	},
}

impl BackupError {
	fn io(context: impl Into<String>, source: io::Error) -> Self {
		Self::Io {
			context: context.into(),
			source,
		}
	}
}

impl fmt::Display for BackupError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Io { context, source } => write!(f, "cannot {context}: {source}"),
			Self::Db(error) => write!(f, "{error}"),
			Self::Rejected(problem) => write!(f, "the backup was rejected: {problem}"),
			Self::Cancelled => f.write_str("the backup was cancelled"),
			Self::Retention { path, failures } => write!(
				f,
				"the backup {} is published, but older ones could not be removed: {}",
				path.display(),
				failures.join("; ")
			),
		}
	}
}

impl std::error::Error for BackupError {
	fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
		match self {
			Self::Io { source, .. } => Some(source),
			Self::Db(error) => Some(error),
			_ => None,
		}
	}
}

impl From<DbError> for BackupError {
	fn from(error: DbError) -> Self {
		Self::Db(error)
	}
}

impl From<rusqlite::Error> for BackupError {
	fn from(error: rusqlite::Error) -> Self {
		Self::Db(DbError::from(error))
	}
}

/// The civil date of a day count since 1970-01-01 (Howard Hinnant's `civil_from_days`).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
	let days = days + 719_468;
	let era = days.div_euclid(146_097);
	let day_of_era = days - era * 146_097;
	let year_of_era =
		(day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
	let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
	let shifted_month = (5 * day_of_year + 2) / 153;
	let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
	let month = if shifted_month < 10 {
		shifted_month + 3
	} else {
		shifted_month - 9
	};
	let year = year_of_era + era * 400 + i64::from(month <= 2);

	(year, month, day)
}

/// The name of a backup taken at `now_ms`: `octarr-<YYYY-MM-DD>T<HH-MM-SS>Z.db`, in UTC. Names sort
/// by time.
#[must_use]
pub fn backup_name(now_ms: i64) -> String {
	let (days, in_day) = (now_ms.div_euclid(DAY_MS), now_ms.rem_euclid(DAY_MS) / 1000);
	let (year, month, day) = civil_from_days(days);

	format!(
		"{NAME_PREFIX}{year:04}-{month:02}-{day:02}T{:02}-{:02}-{:02}Z{NAME_SUFFIX}",
		in_day / 3600,
		in_day / 60 % 60,
		in_day % 60
	)
}

/// Whether `name` is exactly what [`backup_name`] generates. Retention deletes nothing else.
#[must_use]
pub fn is_backup_name(name: &str) -> bool {
	// YYYY-MM-DDTHH-MM-SSZ
	const SHAPE: &[u8; 20] = b"dddd-dd-ddTdd-dd-ddZ";

	name.strip_prefix(NAME_PREFIX)
		.and_then(|rest| rest.strip_suffix(NAME_SUFFIX))
		.is_some_and(|stamp| {
			stamp.len() == SHAPE.len()
				&& stamp.bytes().zip(SHAPE).all(|(byte, shape)| match shape {
					b'd' => byte.is_ascii_digit(),
					other => byte == *other,
				})
		})
}

/// Whether `name` is a run's temporary file, or a file SQLite left beside one.
fn is_temporary(name: &str) -> bool {
	SIDECARS.iter().any(|sidecar| {
		name.strip_suffix(sidecar)
			.is_some_and(|base| base.starts_with(".octarr-") && base.ends_with(TEMP_SUFFIX))
	})
}

/// The names in `dir`.
fn names(dir: &Path) -> Result<Vec<String>, BackupError> {
	let failed = |error| BackupError::io(format!("read {}", dir.display()), error);

	Ok(fs::read_dir(dir)
		.map_err(failed)?
		.filter_map(|entry| entry.ok()?.file_name().into_string().ok())
		.collect())
}

/// Removes a file, ignoring one that is already gone.
fn remove(path: &Path) -> io::Result<()> {
	match fs::remove_file(path) {
		Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
		_ => Ok(()),
	}
}

/// Removes the temporary file and anything SQLite left beside it.
fn discard(temporary: &Path) {
	for sidecar in SIDECARS {
		let mut path = temporary.as_os_str().to_owned();
		path.push(sidecar);
		let _ = remove(Path::new(&path));
	}
}

/// A run's temporary copy. Dropping it removes the file, wherever the run ends: published (the
/// file has its final name by then, and nothing is left to remove), failed, or given up on.
struct Staging {
	temporary: PathBuf,
}

impl Drop for Staging {
	fn drop(&mut self) {
		discard(&self.temporary);
	}
}

/// A suffix no other run's temporary file has.
fn unique() -> String {
	static RUNS: AtomicU64 = AtomicU64::new(0);
	let mut bytes = [0_u8; 8];

	// Without randomness, the process id and a count still tell this process's runs apart
	if getrandom::fill(&mut bytes).is_err() {
		let run = RUNS.fetch_add(1, Ordering::Relaxed);
		bytes = ((u64::from(std::process::id()) << 32) | (run & 0xffff_ffff)).to_le_bytes();
	}

	format!("{:016x}", u64::from_le_bytes(bytes))
}

/// Removes the temporary files in `dir` that are old enough to be a dead run's.
fn remove_stale(dir: &Path) -> Result<(), BackupError> {
	let now = SystemTime::now();

	for name in names(dir)? {
		let path = dir.join(&name);
		// A file whose age cannot be told stays: it may be a live run's
		let stale = is_temporary(&name)
			&& fs::metadata(&path)
				.and_then(|metadata| metadata.modified())
				.is_ok_and(|modified| {
					now.duration_since(modified)
						.is_ok_and(|age| age >= STALE_AFTER)
				});

		if stale {
			let _ = remove(&path);
		}
	}

	Ok(())
}

/// The lock of a backup directory: the runs of this process publish into it and prune it one at a
/// time.
fn directory_lock(dir: &Path) -> Arc<Mutex<()>> {
	// One entry per directory ever backed up into: an engine has one
	static DIRECTORIES: Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>> = Mutex::new(BTreeMap::new());
	// Two spellings of one directory share a lock
	let key = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());

	Arc::clone(lock(&DIRECTORIES).entry(key).or_default())
}

/// Creates the backup directory `0700` (and its missing parents), unless it exists.
fn ensure_dir(dir: &Path) -> Result<(), BackupError> {
	if dir.is_dir() {
		return Ok(());
	}

	fs::DirBuilder::new()
		.recursive(true)
		.mode(0o700)
		.create(dir)
		.map_err(|error| BackupError::io(format!("create {}", dir.display()), error))
}

/// Creates `path` empty and owner-only, before SQLite writes a page into it.
fn create_private(path: &Path) -> Result<(), BackupError> {
	fs::OpenOptions::new()
		.write(true)
		.create_new(true)
		.mode(0o600)
		.open(path)
		.map(drop)
		.map_err(|error| BackupError::io(format!("create {}", path.display()), error))
}

/// Copies the live database into `temporary` through the online backup API, inside one read
/// transaction of `source`.
fn copy(
	source: &Connection,
	temporary: &Path,
	cancelled: &dyn Fn() -> bool,
) -> Result<(), BackupError> {
	let mut destination = Connection::open_with_flags(
		temporary,
		OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
	)?;

	{
		// The snapshot the copy reads: a write committed after this never restarts it. Dropping the
		// transaction ends it, whatever happened.
		let snapshot = source.unchecked_transaction()?;
		snapshot.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))?;

		let backup = Backup::new(&snapshot, &mut destination)?;

		loop {
			if cancelled() {
				return Err(BackupError::Cancelled);
			}

			match backup.step(PAGES_PER_STEP)? {
				StepResult::Done => break,
				StepResult::Busy | StepResult::Locked => {
					std::thread::sleep(Duration::from_millis(10));
				}
				_ => {}
			}
		}
	}

	// The source's header says WAL; a backup should stand alone, with no files beside it
	destination.pragma_update(None, "journal_mode", "DELETE")?;
	destination
		.close()
		.map_err(|(_, error)| BackupError::from(error))
}

/// What `quick_check` and `foreign_key_check` say is wrong with a copy, if anything.
fn verify(path: &Path) -> Result<Option<String>, rusqlite::Error> {
	let copy = Connection::open_with_flags(
		path,
		OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
	)?;

	let quick: Vec<String> = copy
		.prepare("PRAGMA quick_check")?
		.query_map([], |row| row.get(0))?
		.collect::<Result<_, _>>()?;

	if quick != ["ok"] {
		return Ok(Some(format!("quick_check failed: {}", quick.join("; "))));
	}

	let violations: Vec<String> = copy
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
		.collect::<Result<_, _>>()?;

	if !violations.is_empty() {
		let listed: Vec<&str> = violations.iter().take(10).map(String::as_str).collect();

		return Ok(Some(format!(
			"foreign_key_check found {} violation(s): {}",
			violations.len(),
			listed.join("; ")
		)));
	}

	Ok(None)
}

/// Syncs the verified copy to disk; its size in bytes.
fn sync(temporary: &Path) -> io::Result<u64> {
	let file = fs::File::open(temporary)?;
	file.sync_all()?;
	Ok(file.metadata()?.len())
}

/// Gives the synced copy its final name and makes the rename durable.
fn publish(temporary: &Path, path: &Path, dir: &Path) -> io::Result<()> {
	fs::rename(temporary, path)?;
	// The rename itself survives a power cut once the directory is synced
	fs::File::open(dir)?.sync_all()
}

/// Removes every generated backup in `dir` but `published` and the newest others, `keep` in all.
/// The count removed, or one line per file that could not be.
fn prune(dir: &Path, keep: usize, published: &Path) -> Result<usize, Vec<String>> {
	let mut backups: Vec<String> = match names(dir) {
		Ok(names) => names,
		Err(error) => return Err(vec![error.to_string()]),
	}
	.into_iter()
	// The backup just published stays whatever its name says: after a clock stepped back, older
	// backups carry later names
	.filter(|name| is_backup_name(name) && dir.join(name) != published)
	.collect();
	// The names sort by time: newest first
	backups.sort_unstable_by(|a, b| b.cmp(a));

	let mut pruned = 0;
	let mut failures = Vec::new();

	for name in backups.into_iter().skip(keep.saturating_sub(1)) {
		match remove(&dir.join(&name)) {
			Ok(()) => pruned += 1,
			Err(error) => failures.push(format!("{name}: {error}")),
		}
	}

	if failures.is_empty() {
		Ok(pruned)
	} else {
		Err(failures)
	}
}

/// The part of a run that needs the live database: the directory, the leftovers and the copy,
/// into a temporary file beside where `path` will be.
fn stage(
	source: &Connection,
	dir: &Path,
	path: &Path,
	cancelled: &dyn Fn() -> bool,
) -> Result<Staging, BackupError> {
	ensure_dir(dir)?;
	remove_stale(dir)?;

	let name = path.file_name().unwrap_or_default().to_string_lossy();
	let temporary = dir.join(format!(".{name}.{}{TEMP_SUFFIX}", unique()));
	create_private(&temporary)?;
	// From here on the file is this run's to remove
	let staging = Staging { temporary };
	copy(source, &staging.temporary, cancelled)?;
	Ok(staging)
}

/// The part of a run that only touches the copy: verify, publish, prune.
fn finish(
	dir: &Path,
	staging: &Staging,
	path: &Path,
	keep: usize,
	cancelled: &dyn Fn() -> bool,
	before_verify: &dyn Fn(&Path) -> Result<(), BackupError>,
	synced: &dyn Fn(),
) -> Result<BackupReport, BackupError> {
	let temporary = staging.temporary.as_path();
	before_verify(temporary)?;

	// A copy SQLite cannot even read is as bad as one that fails a check
	let problem = verify(temporary)
		.unwrap_or_else(|error| Some(format!("the copy cannot be checked: {error}")));

	if let Some(problem) = problem {
		return Err(BackupError::Rejected(problem));
	}

	// One run at a time from here: two that publish and prune at once could each count the other's
	// backup in or out
	let directory = directory_lock(dir);
	let _publishing = lock(&directory);

	let failed = |error| BackupError::io(format!("publish {}", path.display()), error);
	let bytes = sync(temporary).map_err(failed)?;
	synced();

	// A run that was given up on must not turn up as a backup later. Asked here, after the sync,
	// which can take as long as the disk likes: the rename is the point of no return
	if cancelled() {
		return Err(BackupError::Cancelled);
	}

	publish(temporary, path, dir).map_err(failed)?;

	match prune(dir, keep, path) {
		Ok(pruned) => Ok(BackupReport {
			path: path.to_path_buf(),
			bytes,
			pruned,
		}),
		Err(failures) => Err(BackupError::Retention {
			path: path.to_path_buf(),
			failures,
		}),
	}
}

/// Runs one backup of `db` into `dir`, named for `now_ms`, keeping the newest `keep` (at least
/// one). `cancelled` is asked between steps of the copy and once more right before the synced copy
/// gets its name;
/// answering `true` stops the run with [`BackupError::Cancelled`] and removes the copy. Dropping
/// the future cancels the run the same way.
///
/// # Errors
///
/// See [`BackupError`]. Unless it is [`BackupError::Retention`], nothing was published or pruned,
/// and the temporary file is gone.
pub async fn run(
	db: &Database,
	dir: &Path,
	keep: usize,
	now_ms: i64,
	cancelled: impl Fn() -> bool + Send + 'static,
) -> Result<BackupReport, BackupError> {
	run_checked(db, dir, keep, now_ms, cancelled, |_| Ok(()), || ()).await
}

/// [`run`], with `before_verify` called on the temporary copy before it is verified, and `synced`
/// once the verified copy is on disk and not yet published: the tests damage the copy at the
/// first and give the run up at the second.
pub(crate) async fn run_checked(
	db: &Database,
	dir: &Path,
	keep: usize,
	now_ms: i64,
	cancelled: impl Fn() -> bool + Send + 'static,
	before_verify: impl Fn(&Path) -> Result<(), BackupError> + Send + 'static,
	synced: impl Fn() + Send + 'static,
) -> Result<BackupReport, BackupError> {
	/// Raises its flag when dropped: with the future, so the blocking work learns nobody waits.
	struct Abandon(Arc<AtomicBool>);

	impl Drop for Abandon {
		fn drop(&mut self) {
			self.0.store(true, Ordering::Release);
		}
	}

	let path = dir.join(backup_name(now_ms));
	let abandon = Abandon(Arc::new(AtomicBool::new(false)));
	let abandoned = Arc::clone(&abandon.0);
	let cancelled = move || cancelled() || abandoned.load(Ordering::Acquire);

	// The copy travels with the blocking work, which removes it wherever the run ends, also when
	// this future is dropped on the way
	let (staging, cancelled) = {
		let (dir, path) = (dir.to_path_buf(), path.clone());
		db.read(move |source| {
			let staging = stage(source, &dir, &path, &cancelled)?;
			Ok::<_, BackupError>((staging, cancelled))
		})
		.await?
	};

	// The reader is back in the pool: checking the copy holds nothing of the live database
	let dir = dir.to_path_buf();
	super::blocking(move || {
		finish(
			&dir,
			&staging,
			&path,
			keep,
			&cancelled,
			&before_verify,
			&synced,
		)
	})
	.await
}

#[cfg(test)]
mod tests;
