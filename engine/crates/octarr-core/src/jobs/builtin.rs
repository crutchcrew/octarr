//! The head's own jobs.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{CORE_OWNER, Job, JobContext, JobError, millis, prune_runs};
use crate::auth::Auth;
use crate::db::{BackupError, Database, backup};

/// The name of the head's [`db_maintenance`] job.
pub const DB_MAINTENANCE: &str = "db-maintenance";

/// The name of the head's [`job_runs_prune`] job.
pub const JOB_RUNS_PRUNE: &str = "job-runs-prune";

/// The name of the head's [`sessions_sweep`] job.
pub const SESSIONS_SWEEP: &str = "sessions-sweep";

/// How much of `job_runs` the [`job_runs_prune`] job keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunRetention {
	/// Runs that ended longer ago than this are deleted.
	pub max_age: Duration,
	/// Each job keeps at most this many runs, the newest.
	pub per_job: usize,
}

impl Default for RunRetention {
	/// Thirty days, and a thousand runs per job.
	fn default() -> Self {
		Self {
			max_age: Duration::from_hours(30 * 24),
			per_job: 1000,
		}
	}
}

/// One run of `db-maintenance`. The steps are independent: a failed backup doesn't skip the
/// pragmas. Once all ran, any failure fails the run.
async fn maintain(
	db: &Database,
	backup_dir: &Path,
	backups_kept: usize,
	context: &JobContext,
) -> Result<(), JobError> {
	let mut failures = Vec::new();
	let stopping = context.stopping().clone();
	let backed_up = backup::run(db, backup_dir, backups_kept, context.now_ms(), move || {
		stopping.is_stopping()
	})
	.await;

	match backed_up {
		Ok(_) => {}
		// The shutdown is waiting: the rest can run tomorrow
		Err(BackupError::Cancelled) => return Err(JobError::Stopped),
		Err(error) => failures.push(format!("backup: {error}")),
	}

	if let Err(error) = db.optimize().await {
		failures.push(format!("optimize: {error}"));
	}

	// A checkpoint a reader kept from finishing is not a failure: the next one goes on from there
	if let Err(error) = db.checkpoint().await {
		failures.push(format!("checkpoint: {error}"));
	}

	if failures.is_empty() {
		Ok(())
	} else {
		Err(JobError::Failed(failures.join("; ")))
	}
}

/// The head's daily `db-maintenance` job: a verified backup of `db` into `backup_dir` keeping the
/// newest `backups_kept` ([`crate::db::backup`]), then `PRAGMA optimize`, then a WAL checkpoint.
#[must_use]
pub fn db_maintenance(db: Database, backup_dir: PathBuf, backups_kept: usize) -> Job {
	Job::new(
		CORE_OWNER,
		DB_MAINTENANCE,
		Duration::from_hours(24),
		move |context: JobContext| {
			let (db, backup_dir) = (db.clone(), backup_dir.clone());
			async move { maintain(&db, &backup_dir, backups_kept, &context).await }
		},
	)
	.jitter(Duration::from_mins(30))
	.timeout(Duration::from_mins(30))
}

/// The head's `job-runs-prune` job: every six hours, deletes from `job_runs` what `retention` no
/// longer keeps ([`prune_runs`]).
#[must_use]
pub fn job_runs_prune(db: Database, retention: RunRetention) -> Job {
	Job::new(
		CORE_OWNER,
		JOB_RUNS_PRUNE,
		Duration::from_hours(6),
		move |context: JobContext| {
			let db = db.clone();
			async move {
				let older_than = context.now_ms().saturating_sub(millis(retention.max_age));
				prune_runs(&db, older_than, retention.per_job).await?;
				Ok(())
			}
		},
	)
	.timeout(Duration::from_mins(1))
}

/// The head's `sessions-sweep` job: every hour, deletes the sessions and the passkey challenges
/// that have expired ([`Auth::sweep_at`]). Neither opens anything once it has expired; the sweep
/// only keeps the tables from growing with them.
#[must_use]
pub fn sessions_sweep(auth: Auth) -> Job {
	Job::new(
		CORE_OWNER,
		SESSIONS_SWEEP,
		Duration::from_hours(1),
		move |context: JobContext| {
			let auth = auth.clone();

			async move {
				auth.sweep_at(context.now_ms())
					.await
					.map(|_| ())
					.map_err(|error| JobError::Failed(error.to_string()))
			}
		},
	)
	.timeout(Duration::from_mins(1))
}
