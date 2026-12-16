//! What the runner keeps in the database: the leases (`job_leases`) and the history (`job_runs`).

use std::fmt;

use rusqlite::OptionalExtension as _;

use super::Clock;
use crate::db::{Database, DbError};

/// The longest error text a run's record keeps, in bytes. A longer one is cut, with `…` at its
/// end.
pub const MAX_ERROR_BYTES: usize = 2048;

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
	/// The job returned `Ok`.
	Succeeded,
	/// The job returned an error, or lost its lease, or could not take it because the database
	/// failed.
	Failed,
	/// The job ran past its timeout and was cut.
	TimedOut,
	/// The job panicked.
	Panicked,
	/// The shutdown ended the run: the job stopped itself when it was told
	/// ([`JobError::Stopped`](super::JobError::Stopped)), or was still running when the shutdown's
	/// deadline passed and was cut.
	Stopped,
}

impl Outcome {
	/// The text `job_runs.outcome` holds.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Succeeded => "succeeded",
			Self::Failed => "failed",
			Self::TimedOut => "timed_out",
			Self::Panicked => "panicked",
			Self::Stopped => "stopped",
		}
	}

	/// Whether the run did its work. Everything else counts as a failure.
	#[must_use]
	pub const fn is_success(self) -> bool {
		matches!(self, Self::Succeeded)
	}

	fn parse(text: &str) -> Self {
		match text {
			"succeeded" => Self::Succeeded,
			"timed_out" => Self::TimedOut,
			"panicked" => Self::Panicked,
			"stopped" => Self::Stopped,
			// The table's CHECK allows nothing else
			_ => Self::Failed,
		}
	}
}

impl fmt::Display for Outcome {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.as_str())
	}
}

/// One finished run of a job, as `job_runs` records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRun {
	/// When the run started, in Unix milliseconds.
	pub started_at: i64,
	/// When it ended, in Unix milliseconds.
	pub ended_at: i64,
	/// How long it took, in milliseconds.
	pub duration_ms: i64,
	/// How it ended.
	pub outcome: Outcome,
	/// Why it didn't succeed, in at most [`MAX_ERROR_BYTES`] bytes; `None` for a success.
	pub error: Option<String>,
}

/// `text` in at most [`MAX_ERROR_BYTES`] bytes, cut on a character boundary.
pub(super) fn bounded(mut text: String) -> String {
	const MARK: &str = "…";

	if text.len() <= MAX_ERROR_BYTES {
		return text;
	}

	let mut end = MAX_ERROR_BYTES - MARK.len();

	while !text.is_char_boundary(end) {
		end -= 1;
	}

	text.truncate(end);
	text.push_str(MARK);
	text
}

/// A job's identity: its owner and its name.
pub(super) type JobKey = (String, String);

/// What asking for a job's lease answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Claim {
	/// The lease is ours from `at` until `expires_at`: run.
	Acquired { at: i64, expires_at: i64 },
	/// Another holder has it, and it has not expired.
	Held,
	/// A run of this job ended too recently, at `last_ended_at`, as of `now`: another engine on the
	/// same file ran it, or the clock stepped back.
	NotDue { last_ended_at: i64, now: i64 },
}

/// Takes the lease of a job for `holder` for `ttl_ms`, when it is free, expired or already ours.
/// With `earliest_gap_ms`, first refuses when the job's last run ended less than that long ago:
/// the check and the lease are one transaction, so two engines can't both pass it.
///
/// The time is read from `clock` inside the transaction: however long the call waited for the
/// writer, the lease it gets is a whole one.
pub(super) async fn claim(
	db: &Database,
	key: &JobKey,
	holder: &str,
	clock: &Clock,
	ttl_ms: i64,
	earliest_gap_ms: Option<i64>,
) -> Result<Claim, DbError> {
	let (key, holder, clock) = (key.clone(), holder.to_owned(), Clock::clone(clock));

	db.write(move |tx| {
		let now = clock();
		let expires_at = now.saturating_add(ttl_ms);

		if let Some(gap) = earliest_gap_ms {
			let last: Option<i64> = tx
				.prepare_cached("SELECT max(ended_at) FROM job_runs WHERE owner = ?1 AND job = ?2")?
				.query_row([&key.0, &key.1], |row| row.get(0))?;

			// A last run in the future is a clock that stepped back a long way: no reason to wait
			if let Some(last) = last
				&& last <= now
				&& now < last.saturating_add(gap)
			{
				return Ok(Claim::NotDue {
					last_ended_at: last,
					now,
				});
			}
		}

		let taken = tx
			.prepare_cached(
				"INSERT INTO job_leases (owner, job, holder, acquired_at, expires_at)
				VALUES (?1, ?2, ?3, ?4, ?5)
				ON CONFLICT (owner, job) DO UPDATE
				SET holder = excluded.holder, acquired_at = excluded.acquired_at, expires_at = excluded.expires_at
				WHERE job_leases.expires_at <= ?4 OR job_leases.holder = excluded.holder
				RETURNING holder",
			)?
			.query_row(
				rusqlite::params![key.0, key.1, holder, now, expires_at],
				|_| Ok(()),
			)
			.optional()?
			.is_some();

		Ok(if taken {
			Claim::Acquired {
				at: now,
				expires_at,
			}
		} else {
			Claim::Held
		})
	})
	.await
}

/// Pushes the expiry of a lease `holder` has to `ttl_ms` from now, and gives the new expiry.
/// `None` when the lease is no longer theirs to renew: it ran out, whether or not another holder
/// took it since. The time is read from `clock` inside the transaction, as [`claim`] does.
pub(super) async fn renew(
	db: &Database,
	key: &JobKey,
	holder: &str,
	clock: &Clock,
	ttl_ms: i64,
) -> Result<Option<i64>, DbError> {
	let (key, holder, clock) = (key.clone(), holder.to_owned(), Clock::clone(clock));

	db.write(move |tx| {
		let now = clock();
		let expires_at = now.saturating_add(ttl_ms);
		let renewed = tx
			.prepare_cached(
				"UPDATE job_leases SET expires_at = ?1
				WHERE owner = ?2 AND job = ?3 AND holder = ?4 AND expires_at > ?5",
			)?
			.execute(rusqlite::params![expires_at, key.0, key.1, holder, now])?;
		Ok((renewed == 1).then_some(expires_at))
	})
	.await
}

/// Records a finished run and gives up the lease, when `holder` still has it, in one transaction.
pub(super) async fn finish(
	db: &Database,
	key: &JobKey,
	holder: &str,
	run: JobRun,
) -> Result<(), DbError> {
	let (key, holder) = (key.clone(), holder.to_owned());

	db.write(move |tx| {
		tx.prepare_cached(
			"INSERT INTO job_runs (owner, job, started_at, ended_at, duration_ms, outcome, error)
			VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
		)?
		.execute(rusqlite::params![
			key.0,
			key.1,
			run.started_at,
			run.ended_at,
			run.duration_ms,
			run.outcome.as_str(),
			run.error
		])?;
		tx.prepare_cached("DELETE FROM job_leases WHERE owner = ?1 AND job = ?2 AND holder = ?3")?
			.execute([&key.0, &key.1, &holder])?;
		Ok(())
	})
	.await
}

/// Gives up a lease `holder` has, without recording a run.
pub(super) async fn release(db: &Database, key: &JobKey, holder: &str) -> Result<(), DbError> {
	let (key, holder) = (key.clone(), holder.to_owned());

	db.write(move |tx| {
		tx.prepare_cached("DELETE FROM job_leases WHERE owner = ?1 AND job = ?2 AND holder = ?3")?
			.execute([&key.0, &key.1, &holder])?;
		Ok(())
	})
	.await
}

/// The newest recorded run of every job.
pub(super) async fn last_runs(db: &Database) -> Result<Vec<(JobKey, JobRun)>, DbError> {
	db.read(|connection| {
		let runs = connection
			.prepare(
				"SELECT owner, job, started_at, ended_at, duration_ms, outcome, error FROM job_runs
				WHERE id IN (SELECT max(id) FROM job_runs GROUP BY owner, job)",
			)?
			.query_map([], |row| {
				Ok((
					(row.get(0)?, row.get(1)?),
					JobRun {
						started_at: row.get(2)?,
						ended_at: row.get(3)?,
						duration_ms: row.get(4)?,
						outcome: Outcome::parse(&row.get::<_, String>(5)?),
						error: row.get(6)?,
					},
				))
			})?
			.collect::<Result<Vec<_>, _>>()?;
		Ok(runs)
	})
	.await
}

/// Deletes the runs that ended before `older_than_ms`, and those beyond the newest `keep_per_job`
/// of their job. The newest run of every job always stays: the status page shows it, and the
/// schedule resumes from it after a restart. Returns the count deleted.
///
/// # Errors
///
/// When the statement fails, or the database is closed.
pub async fn prune_runs(
	db: &Database,
	older_than_ms: i64,
	keep_per_job: usize,
) -> Result<usize, DbError> {
	let keep = i64::try_from(keep_per_job.max(1)).unwrap_or(i64::MAX);

	db.write(move |tx| {
		let deleted = tx.execute(
			"DELETE FROM job_runs WHERE id IN (
				SELECT id FROM (
					SELECT id, ended_at,
						row_number() OVER (PARTITION BY owner, job ORDER BY ended_at DESC, id DESC) AS position
					FROM job_runs
				)
				WHERE position > 1 AND (ended_at < ?1 OR position > ?2)
			)",
			[older_than_ms, keep],
		)?;
		Ok(deleted)
	})
	.await
}
