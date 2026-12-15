//! Background jobs: work the engine repeats on a schedule, one run at a time, with every run on
//! record.
//!
//! # Declaring a job
//!
//! A job is a name, an owner (`core` for the head, a service's id otherwise), an interval and one
//! async function. A service builds its jobs from whatever it needs (a
//! [`Database`](crate::db::Database) clone, a client) and hands them to the engine, which registers
//! them with the [`Runner`]:
//!
//! ```no_run
//! # use std::time::Duration;
//! # use octarr_core::db::{Database, DbError};
//! use octarr_core::jobs::{Job, JobContext, JobError};
//!
//! fn scan(db: Database) -> Job {
//!     Job::new("healer", "scan", Duration::from_secs(600), move |context: JobContext| {
//!         let db = db.clone();
//!         async move {
//!             if context.stopping().is_stopping() {
//!                 return Err(JobError::Stopped);
//!             }
//!
//!             let now = context.now_ms();
//!             db.write(move |tx| {
//!                 tx.execute("UPDATE healer_state SET scanned_at = ?1", [now])?;
//!                 Ok::<_, DbError>(())
//!             })
//!             .await?;
//!             Ok(())
//!         }
//!     })
//!     .jitter(Duration::from_secs(30))
//!     .timeout(Duration::from_secs(120))
//! }
//! ```
//!
//! - **Return the error.** A run that returns `Err` is recorded as failed with its message. Never
//!   log and swallow a failure inside a job: the record is what the status page and the alerts read.
//! - **Stay async.** Do database work through the database handle and file work through
//!   `spawn_blocking`, so a timeout or a shutdown can cut the run at its next `await`.
//! - **Watch for the shutdown** in long work ([`JobContext::stopping`]) and stop between steps with
//!   [`JobError::Stopped`], leaving nothing half done.
//! - **Read the clock from the context** ([`JobContext::now_ms`]), so a test can drive it.
//!
//! # Running them
//!
//! ```no_run
//! # use std::time::Duration;
//! # async fn example(db: octarr_core::db::Database, jobs: Vec<octarr_core::jobs::Job>) -> Result<(), Box<dyn std::error::Error>> {
//! use octarr_core::jobs::{self, RunRetention, Runner};
//!
//! let mut runner = Runner::new(db.clone());
//! runner.register(jobs::db_maintenance(db.clone(), "backups".into(), 7))?;
//! runner.register(jobs::job_runs_prune(db.clone(), RunRetention::default()))?;
//!
//! for job in jobs {
//!     runner.register(job)?;
//! }
//!
//! let handle = runner.start().await?;
//!
//! // From a status page: every job's state and last run, and a run on request
//! let snapshot = handle.snapshot();
//! let run = handle.trigger("core", "db-maintenance")?.finished().await?;
//! # let _ = (snapshot, run);
//!
//! // At shutdown, before the database closes
//! let report = handle.stop(Duration::from_secs(10)).await;
//! # let _ = report;
//! db.close().await?;
//! # Ok(())
//! # }
//! ```
//!
//! The runner's rules are in [`Runner`]'s documentation.

mod builtin;
mod runner;
mod store;
#[cfg(test)]
mod tests;

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;

use crate::db::{BackupError, DbError};

pub use self::builtin::{
	DB_MAINTENANCE, JOB_RUNS_PRUNE, RunRetention, SESSIONS_SWEEP, db_maintenance, job_runs_prune,
	sessions_sweep,
};
pub use self::runner::{
	JobEvent, JobEventKind, JobSnapshot, JobsHandle, LEASE_TTL, RegisterError, Runner,
	STARTUP_FLOOR, STOP_GRACE, StopReport, TriggerError, Triggered,
};
pub use self::store::{JobRun, MAX_ERROR_BYTES, Outcome, prune_runs};
pub use crate::db::migrate::CORE_OWNER;

/// The timeout of a job that doesn't set one ([`Job::timeout`]).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_mins(5);

/// The wall clock a runner and its jobs read: Unix milliseconds, UTC.
pub(crate) type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// What a job's function returns.
pub type JobFuture = Pin<Box<dyn Future<Output = Result<(), JobError>> + Send>>;

type RunFn = Arc<dyn Fn(JobContext) -> JobFuture + Send + Sync>;

type WhenFn = Arc<dyn Fn() -> bool + Send + Sync>;

/// Why a run failed. The message is what the run's record keeps.
#[derive(Debug)]
pub enum JobError {
	/// A database call failed.
	Db(DbError),
	/// A file operation failed; `context` says which (`create backups/`).
	Io {
		/// What was being done.
		context: String,
		/// What the system said.
		source: std::io::Error,
	},
	/// Any other failure, already described.
	Failed(String),
	/// The engine is shutting down and the run stopped part way, leaving nothing half done.
	Stopped,
}

impl JobError {
	/// A [`JobError::Io`] for `source`, while doing `context`.
	pub fn io(context: impl Into<String>, source: std::io::Error) -> Self {
		Self::Io {
			context: context.into(),
			source,
		}
	}

	/// A [`JobError::Failed`] with the message of any error.
	pub fn failed(error: impl fmt::Display) -> Self {
		Self::Failed(error.to_string())
	}
}

impl fmt::Display for JobError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Db(error) => write!(f, "{error}"),
			Self::Io { context, source } => write!(f, "cannot {context}: {source}"),
			Self::Failed(message) => f.write_str(message),
			Self::Stopped => f.write_str("stopped by the shutdown"),
		}
	}
}

impl std::error::Error for JobError {
	fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
		match self {
			Self::Db(error) => Some(error),
			Self::Io { source, .. } => Some(source),
			Self::Failed(_) | Self::Stopped => None,
		}
	}
}

impl From<DbError> for JobError {
	fn from(error: DbError) -> Self {
		Self::Db(error)
	}
}

impl From<rusqlite::Error> for JobError {
	fn from(error: rusqlite::Error) -> Self {
		Self::Db(DbError::from(error))
	}
}

impl From<BackupError> for JobError {
	fn from(error: BackupError) -> Self {
		match error {
			BackupError::Cancelled => Self::Stopped,
			BackupError::Db(error) => Self::Db(error),
			BackupError::Io { context, source } => Self::Io { context, source },
			other => Self::Failed(other.to_string()),
		}
	}
}

/// Tells running jobs the engine is shutting down. Cheap to clone; check it between steps of long
/// work and stop with [`JobError::Stopped`].
#[derive(Debug, Clone)]
pub struct Stopping {
	receiver: watch::Receiver<bool>,
	/// For [`never`](Self::never): keeps the channel open, so `stopped()` waits forever.
	_sender: Option<Arc<watch::Sender<bool>>>,
}

impl Stopping {
	/// A signal that never fires, for running a job's function outside a runner (tests, tools).
	#[must_use]
	pub fn never() -> Self {
		let (sender, receiver) = watch::channel(false);

		Self {
			receiver,
			_sender: Some(Arc::new(sender)),
		}
	}

	/// A signal that fires once `receiver` reads `true`: the runner's, or a test's that shuts down
	/// on cue.
	#[must_use]
	pub fn watching(receiver: watch::Receiver<bool>) -> Self {
		Self {
			receiver,
			_sender: None,
		}
	}

	/// Whether the shutdown started. Fine to call from blocking code.
	#[must_use]
	pub fn is_stopping(&self) -> bool {
		*self.receiver.borrow()
	}

	/// Waits until the shutdown starts.
	pub async fn stopped(&self) {
		let mut receiver = self.receiver.clone();
		let _ = receiver.wait_for(|stopping| *stopping).await;
	}
}

/// What the runner hands a job's function for one run.
#[derive(Clone)]
pub struct JobContext {
	stopping: Stopping,
	clock: Clock,
}

impl fmt::Debug for JobContext {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("JobContext")
			.field("stopping", &self.stopping.is_stopping())
			.finish_non_exhaustive()
	}
}

impl JobContext {
	pub(crate) fn new(stopping: Stopping, clock: Clock) -> Self {
		Self { stopping, clock }
	}

	/// A context outside any runner: it never stops and reads the system clock. For calling a job's
	/// function directly, in tests and tools.
	#[must_use]
	pub fn detached() -> Self {
		Self {
			stopping: Stopping::never(),
			clock: Arc::new(crate::db::unix_ms),
		}
	}

	/// A context outside any runner that reads `clock`, in Unix milliseconds: for a test that
	/// steps a job through time without waiting it out.
	#[must_use]
	pub fn detached_at(clock: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
		Self {
			stopping: Stopping::never(),
			clock: Arc::new(clock),
		}
	}

	/// The runner's shutdown signal.
	#[must_use]
	pub fn stopping(&self) -> &Stopping {
		&self.stopping
	}

	/// The wall clock, in Unix milliseconds: the runner's, which a test can drive.
	#[must_use]
	pub fn now_ms(&self) -> i64 {
		(self.clock)()
	}
}

/// One background job: what a service (or the head) declares and the [`Runner`] schedules.
#[derive(Clone)]
pub struct Job {
	owner: String,
	name: String,
	interval: Duration,
	jitter: Option<Duration>,
	timeout: Duration,
	run: RunFn,
	/// Whether the job runs at all right now ([`Job::when`]).
	when: Option<WhenFn>,
}

impl fmt::Debug for Job {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Job")
			.field("owner", &self.owner)
			.field("name", &self.name)
			.field("interval", &self.interval)
			.field("jitter", &self.jitter_span())
			.field("timeout", &self.timeout)
			.finish_non_exhaustive()
	}
}

impl Job {
	/// A job of `owner` named `name` that runs `run` every `interval`, give or take a tenth of it,
	/// with a timeout of [`DEFAULT_TIMEOUT`].
	///
	/// The owner is [`CORE_OWNER`] or a service's id (a lowercase letter, then lowercase letters
	/// and digits). The name is lowercase letters, digits and dashes (`db-maintenance`), and unique
	/// for its owner. Both are checked when the job is registered.
	pub fn new<F, Fut>(
		owner: impl Into<String>,
		name: impl Into<String>,
		interval: Duration,
		run: F,
	) -> Self
	where
		F: Fn(JobContext) -> Fut + Send + Sync + 'static,
		Fut: Future<Output = Result<(), JobError>> + Send + 'static,
	{
		Self {
			owner: owner.into(),
			name: name.into(),
			interval,
			jitter: None,
			timeout: DEFAULT_TIMEOUT,
			run: Arc::new(move |context| Box::pin(run(context))),
			when: None,
		}
	}

	/// Runs the job only while `active` says so. While it says no, a turn of the schedule passes
	/// without a run and without a record, and a run on request is refused
	/// ([`TriggerError::Paused`]); the schedule itself goes on, so the job runs again within an
	/// interval of `active` saying yes. A service's jobs are held by whether the service is on.
	///
	/// `active` is asked on the runner's own tasks: it must return quickly and never panic.
	#[must_use]
	pub fn when(mut self, active: impl Fn() -> bool + Send + Sync + 'static) -> Self {
		self.when = Some(Arc::new(active));
		self
	}

	/// How far each interval may move either way (default: a tenth of the interval), so jobs with
	/// the same interval drift apart.
	#[must_use]
	pub fn jitter(mut self, jitter: Duration) -> Self {
		self.jitter = Some(jitter);
		self
	}

	/// How long one run may take before it is cut at its next `await` and recorded as timed out.
	#[must_use]
	pub fn timeout(mut self, timeout: Duration) -> Self {
		self.timeout = timeout;
		self
	}

	/// The owner: [`CORE_OWNER`] or a service's id.
	#[must_use]
	pub fn owner(&self) -> &str {
		&self.owner
	}

	/// The name, unique for its owner.
	#[must_use]
	pub fn name(&self) -> &str {
		&self.name
	}

	/// The time between the end of one run and the start of the next, before jitter.
	#[must_use]
	pub fn interval(&self) -> Duration {
		self.interval
	}

	/// How far each interval may move either way.
	fn jitter_span(&self) -> Duration {
		// Never more than the interval: the earliest next run is still after this one
		self.jitter.unwrap_or(self.interval / 10).min(self.interval)
	}

	/// The interval plus a uniform random offset within the jitter.
	fn next_delay(&self) -> Duration {
		let jitter = self.jitter_span().as_secs_f64();
		let offset = (random_unit() * 2.0 - 1.0) * jitter;

		Duration::from_secs_f64((self.interval.as_secs_f64() + offset).max(0.0))
	}

	fn start(&self, context: JobContext) -> JobFuture {
		(self.run)(context)
	}

	/// One run of the job's function, now and outside the runner: nothing is recorded and no
	/// lease is taken. For tests and tools, with [`JobContext::detached`].
	pub fn run_now(&self, context: JobContext) -> JobFuture {
		self.start(context)
	}

	/// Whether the job runs right now.
	fn is_active(&self) -> bool {
		self.when.as_ref().is_none_or(|active| active())
	}
}

/// A uniform random number in [0, 1).
fn random_unit() -> f64 {
	let mut bytes = [0_u8; 8];
	// Without randomness the offset is the low end of the jitter: still a valid delay
	let _ = getrandom::fill(&mut bytes);
	#[expect(
		clippy::cast_precision_loss,
		reason = "53 bits fit an f64's mantissa exactly"
	)]
	let unit = (u64::from_le_bytes(bytes) >> 11) as f64 / (1_u64 << 53) as f64;
	unit
}

/// A duration as the database stores it: whole milliseconds.
fn millis(duration: Duration) -> i64 {
	i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}
