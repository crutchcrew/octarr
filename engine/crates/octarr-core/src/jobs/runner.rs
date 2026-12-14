//! The scheduler.

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;
use std::fmt::Write as _;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::{Notify, oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{Instant, MissedTickBehavior};

use super::store::{self, Claim, JobKey, JobRun, Outcome, bounded};
use super::{Clock, Job, JobContext, JobError, Stopping, millis};
use crate::db::migrate::is_owner_id;
use crate::db::{Database, DbError};

/// How long a job's lease holds without being renewed, unless
/// [`Runner::set_lease_ttl`] says otherwise. A run renews its lease every third of this.
pub const LEASE_TTL: Duration = Duration::from_mins(5);

/// The shortest wait before a job's first run after the runner starts, however overdue the job
/// is, so a boot isn't the moment every job runs at once. It is also the wait of a job with no run
/// on record. A job whose interval is shorter waits its interval.
pub const STARTUP_FLOOR: Duration = Duration::from_secs(30);

/// How long [`JobsHandle::stop`] waits, after its deadline, for the runs it cut to be recorded.
pub const STOP_GRACE: Duration = Duration::from_secs(2);

/// Why a job could not be registered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegisterError {
	/// The owner isn't `core` or a service's id.
	BadOwner {
		/// The owner as declared.
		owner: String,
	},
	/// The name isn't lowercase letters, digits and dashes, starting with a letter.
	BadName {
		/// The job's owner.
		owner: String,
		/// The name as declared.
		name: String,
	},
	/// The interval or the timeout is zero.
	BadTiming {
		/// The job's owner.
		owner: String,
		/// The job's name.
		name: String,
	},
	/// The owner already has a job of that name.
	Duplicate {
		/// The job's owner.
		owner: String,
		/// The job's name.
		name: String,
	},
}

impl fmt::Display for RegisterError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::BadOwner { owner } => write!(
				f,
				"job owner {owner:?}: an owner is a lowercase letter, then lowercase letters and digits"
			),
			Self::BadName { owner, name } => write!(
				f,
				"job {name:?} of {owner}: a name is a lowercase letter, then lowercase letters, digits and dashes"
			),
			Self::BadTiming { owner, name } => write!(
				f,
				"job {name} of {owner}: the interval and the timeout must be above zero"
			),
			Self::Duplicate { owner, name } => {
				write!(f, "job {name} of {owner} is registered twice")
			}
		}
	}
}

impl std::error::Error for RegisterError {}

/// Why a run on request didn't happen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerError {
	/// No job of that owner and name is registered.
	UnknownJob,
	/// The runner is stopping, or stopped.
	Stopping,
	/// Another engine on the same database holds the job's lease: it is running the job.
	LeaseHeld,
	/// The job does not run right now ([`Job::when`](super::Job::when)): its service is off.
	Paused,
}

impl fmt::Display for TriggerError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(match self {
			Self::UnknownJob => "no such job",
			Self::Stopping => "the job runner is stopping",
			Self::LeaseHeld => "another engine on this database is running the job",
			Self::Paused => "the job is paused: its service is off",
		})
	}
}

impl std::error::Error for TriggerError {}

/// Something the runner did, for whoever logs and counts ([`Runner::on_event`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobEvent {
	/// The job's owner.
	pub owner: String,
	/// The job's name.
	pub job: String,
	/// What happened.
	pub kind: JobEventKind,
}

/// What a [`JobEvent`] reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobEventKind {
	/// A run started.
	Started,
	/// A run ended, with its record.
	Finished(JobRun),
	/// A run was skipped: another engine on the same database holds the job's lease.
	LeaseHeld,
	/// The runner itself had a problem that no run's record shows: it could not renew a lease, or
	/// could not write a run's record.
	Warning(String),
}

/// A job as it is now: for a status page, and for metrics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobSnapshot {
	/// The job's owner.
	pub owner: String,
	/// The job's name.
	pub name: String,
	/// The time between the end of one run and the start of the next, before jitter.
	pub interval: Duration,
	/// How long one run may take.
	pub timeout: Duration,
	/// When the run in progress started, in Unix milliseconds; `None` when the job is idle.
	pub running_since: Option<i64>,
	/// When the next scheduled run is due, in Unix milliseconds; `None` while a run is in progress
	/// and once the runner stopped.
	pub next_run_at: Option<i64>,
	/// The last finished run. After a restart it comes from the database.
	pub last_run: Option<JobRun>,
	/// Runs finished since the runner started.
	pub runs: u64,
	/// Runs since the runner started that didn't succeed.
	pub failures: u64,
	/// Runs that didn't succeed since the last one that did (since the runner started).
	pub consecutive_failures: u64,
	/// Runs skipped since the runner started because another engine held the job's lease.
	pub lease_skips: u64,
}

impl JobSnapshot {
	/// Whether a run is in progress.
	#[must_use]
	pub fn is_running(&self) -> bool {
		self.running_since.is_some()
	}
}

/// What [`JobsHandle::stop`] left behind.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[must_use]
pub struct StopReport {
	/// The jobs, as `(owner, name)`, that were still running when the deadline passed and were
	/// cut.
	pub abandoned: Vec<(String, String)>,
}

impl StopReport {
	/// Whether every job had finished by the deadline.
	#[must_use]
	pub fn is_clean(&self) -> bool {
		self.abandoned.is_empty()
	}
}

/// The run a [`JobsHandle::trigger`] asked for.
#[derive(Debug)]
pub struct Triggered {
	receiver: oneshot::Receiver<Result<JobRun, TriggerError>>,
}

impl Triggered {
	/// Waits for the run to end and gives its record. Dropping this instead leaves the run going.
	///
	/// # Errors
	///
	/// When the run didn't happen: the runner stopped first, or another engine holds the job's
	/// lease.
	pub async fn finished(self) -> Result<JobRun, TriggerError> {
		self.receiver.await.unwrap_or(Err(TriggerError::Stopping))
	}
}

type EventFn = Arc<dyn Fn(&JobEvent) + Send + Sync>;
type Waiter = oneshot::Sender<Result<JobRun, TriggerError>>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
	// A poisoned lock only means a holder panicked; the counters are still consistent
	mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Waits until a flag is raised (or its sender is gone).
async fn raised(flag: &mut watch::Receiver<bool>) {
	let _ = flag.wait_for(|raised| *raised).await;
}

/// A job's task. Dropping it aborts the task: a schedule that is itself dropped in the middle of
/// a run (the end of [`JobsHandle::stop`]'s patience) takes its job with it instead of leaving it
/// to run on its own.
pub(super) struct JobTask(JoinHandle<Result<(), JobError>>);

impl JobTask {
	/// Starts a run of `job` on a task of its own, so a panic is a failed run rather than a dead
	/// schedule. The job's function is called inside the task, so that holds for a panic before
	/// its first `await` too.
	pub(super) fn spawn(job: &Job, context: JobContext) -> Self {
		let starting = job.clone();
		Self(tokio::spawn(async move { starting.start(context).await }))
	}
}

impl Drop for JobTask {
	fn drop(&mut self) {
		self.0.abort();
	}
}

/// Stops a job's task at its next `await` and waits until it is gone.
async fn cut(task: &mut JobTask) {
	task.0.abort();
	let _ = (&mut task.0).await;
}

/// A lease renewal in flight: the new expiry, or `None` when the lease is lost.
type Renewal<'a> = Pin<Box<dyn Future<Output = Result<Option<i64>, DbError>> + Send + 'a>>;

/// Waits for the renewal in flight; forever when there is none.
async fn settled(renewal: &mut Option<Renewal<'_>>) -> Result<Option<i64>, DbError> {
	match renewal {
		Some(renewal) => renewal.await,
		None => std::future::pending().await,
	}
}

fn panic_message(panic: &(dyn Any + Send)) -> &str {
	panic
		.downcast_ref::<&str>()
		.copied()
		.or_else(|| panic.downcast_ref::<String>().map(String::as_str))
		.unwrap_or("(no message)")
}

/// A holder id no other runner has: `engine-` and 16 random bytes.
fn new_holder() -> String {
	let mut bytes = [0_u8; 16];
	// Without randomness, the process id and the clock still tell two engines apart
	if getrandom::fill(&mut bytes).is_err() {
		bytes[..4].copy_from_slice(&std::process::id().to_le_bytes());
		bytes[4..12].copy_from_slice(&crate::db::unix_ms().to_le_bytes());
	}

	bytes
		.iter()
		.fold(String::from("engine-"), |mut text, byte| {
			let _ = write!(text, "{byte:02x}");
			text
		})
}

/// The wait before a job's first run, from when its last recorded run ended.
pub(super) fn first_delay(last_ended_at: i64, delay: Duration, now: i64) -> Duration {
	let due_in = last_ended_at
		.saturating_add(millis(delay))
		.saturating_sub(now);

	Duration::from_millis(u64::try_from(due_in).unwrap_or(0)).clamp(STARTUP_FLOOR.min(delay), delay)
}

#[derive(Default)]
struct State {
	running_since: Option<i64>,
	next_run_at: Option<i64>,
	last_run: Option<JobRun>,
	runs: u64,
	failures: u64,
	consecutive_failures: u64,
	lease_skips: u64,
}

struct Entry {
	key: JobKey,
	job: Job,
	state: Mutex<State>,
	/// Wakes the job's schedule for a run on request.
	trigger: Notify,
	/// Who asked for a run and waits for its record.
	waiters: Mutex<Vec<Waiter>>,
}

impl Entry {
	fn snapshot(&self) -> JobSnapshot {
		let state = lock(&self.state);

		JobSnapshot {
			owner: self.key.0.clone(),
			name: self.key.1.clone(),
			interval: self.job.interval,
			timeout: self.job.timeout,
			running_since: state.running_since,
			next_run_at: state.next_run_at,
			last_run: state.last_run.clone(),
			runs: state.runs,
			failures: state.failures,
			consecutive_failures: state.consecutive_failures,
			lease_skips: state.lease_skips,
		}
	}

	fn take_waiters(&self) -> Vec<Waiter> {
		std::mem::take(&mut *lock(&self.waiters))
	}
}

/// Answers everyone who waits for a run on request.
fn answer(waiters: Vec<Waiter>, answer: &Result<JobRun, TriggerError>) {
	for waiter in waiters {
		// A caller that stopped waiting is not an error
		let _ = waiter.send(answer.clone());
	}
}

/// What one pass of a job's schedule did.
enum Pass {
	/// A run happened (or failed before it could start) and is on record.
	Ran(JobRun),
	/// Another engine holds the job's lease.
	Held,
	/// The job ran too recently; look again after this long.
	NotDue(Duration),
	/// The shutdown began before the run could start.
	Stopping,
}

/// The job runner, before it starts: register every job, then [`start`](Self::start) it.
///
/// # The rules
///
/// - **Schedule.** A job's next run starts a jittered interval after the end of its last run, so a
///   slow run pushes the next one back instead of piling up. After a restart the schedule resumes
///   from the last run on record, so a daily job doesn't start over at every boot; a job that is
///   overdue waits [`STARTUP_FLOOR`], and so does a job with no run on record: were that one
///   interval, an engine restarted more often than the interval would never run the job at all.
/// - **No overlap.** A job has one schedule, which runs it one run at a time. A run on request
///   ([`JobsHandle::trigger`]) made while the job runs happens right after, once, however many
///   asked.
/// - **Errors are on record.** A job returns `Result`. An error, a panic, a timeout: each ends the
///   run with that [`Outcome`] and its message in `job_runs`, and the schedule goes on. There is no
///   retry before the next interval.
/// - **Timeout.** A run that passes its job's timeout is cut at its next `await`.
/// - **Lease.** Before each run the runner takes the job's row in `job_leases`, with an expiry, and
///   renews it while the job runs; the row is deleted when the run is recorded. A second engine
///   pointed at the same file finds the lease taken and skips its run; it takes over once the lease
///   expires, which only happens when the first engine died or stalled. A run never outlives its
///   lease: it is cut and recorded as failed at the last expiry the database confirmed, also while
///   a renewal is still waiting, and when a renewal finds the lease run out or taken. The two
///   engines also share the schedule: a scheduled run is skipped when `job_runs` shows the job
///   ended less than its shortest interval ago.
/// - **History.** Every finished run is a row in `job_runs`; [`job_runs_prune`](super::job_runs_prune)
///   keeps the table bounded.
/// - **Paused.** A job declared with [`Job::when`](super::Job::when) keeps its schedule while its
///   condition says no, and each turn passes without a run, a lease or a record.
/// - **Shutdown.** [`JobsHandle::stop`] stops scheduling, tells running jobs
///   ([`JobContext::stopping`]), and waits for them up to a deadline. Then it cuts what still
///   runs, and returns, so the database can close. A run the shutdown ended, by the job's own
///   [`JobError::Stopped`] or by the cut, is recorded as [`Outcome::Stopped`].
pub struct Runner {
	db: Database,
	jobs: BTreeMap<JobKey, Job>,
	lease_ttl: Duration,
	clock: Clock,
	on_event: Option<EventFn>,
}

impl fmt::Debug for Runner {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Runner")
			.field("jobs", &self.jobs.keys().collect::<Vec<_>>())
			.field("lease_ttl", &self.lease_ttl)
			.finish_non_exhaustive()
	}
}

impl Runner {
	/// A runner that keeps its leases and its history in `db`, which must be migrated.
	#[must_use]
	pub fn new(db: Database) -> Self {
		Self {
			db,
			jobs: BTreeMap::new(),
			lease_ttl: LEASE_TTL,
			clock: Arc::new(crate::db::unix_ms),
			on_event: None,
		}
	}

	/// Adds a job.
	///
	/// # Errors
	///
	/// When the job's owner, name or timing is invalid, or its owner already has a job of that
	/// name.
	pub fn register(&mut self, job: Job) -> Result<(), RegisterError> {
		let (owner, name) = (job.owner.clone(), job.name.clone());
		let mut letters = name.bytes();

		if !is_owner_id(&owner) {
			return Err(RegisterError::BadOwner { owner });
		}

		if !letters
			.next()
			.is_some_and(|first| first.is_ascii_lowercase())
			|| !letters
				.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
		{
			return Err(RegisterError::BadName { owner, name });
		}

		if job.interval.is_zero() || job.timeout.is_zero() {
			return Err(RegisterError::BadTiming { owner, name });
		}

		let key = (owner, name);

		if self.jobs.contains_key(&key) {
			return Err(RegisterError::Duplicate {
				owner: key.0,
				name: key.1,
			});
		}

		self.jobs.insert(key, job);
		Ok(())
	}

	/// How long a lease holds without being renewed (default [`LEASE_TTL`]). A run renews its lease
	/// every third of this, so two renewals may fail before the lease is at risk.
	pub fn set_lease_ttl(&mut self, ttl: Duration) {
		self.lease_ttl = ttl.max(Duration::from_millis(3));
	}

	/// The wall clock the runner reads, in Unix milliseconds (default: the system's). For tests on
	/// tokio's paused clock, which the system clock doesn't follow.
	pub fn set_clock(&mut self, clock: impl Fn() -> i64 + Send + Sync + 'static) {
		self.clock = Arc::new(clock);
	}

	/// Calls `listener` for every [`JobEvent`], on the runner's own tasks: for the log and the
	/// metrics. It must return quickly and never panic.
	pub fn on_event(&mut self, listener: impl Fn(&JobEvent) + Send + Sync + 'static) {
		self.on_event = Some(Arc::new(listener));
	}

	/// Reads every job's last run from the database and starts the schedules.
	///
	/// # Errors
	///
	/// When the history can't be read: the database isn't migrated, or is closed.
	pub async fn start(self) -> Result<JobsHandle, DbError> {
		let mut history: BTreeMap<JobKey, JobRun> =
			store::last_runs(&self.db).await?.into_iter().collect();
		let now = (self.clock)();
		let entries: BTreeMap<JobKey, Arc<Entry>> = self
			.jobs
			.into_iter()
			.map(|(key, job)| {
				let state = State {
					last_run: history.remove(&key),
					..State::default()
				};
				let entry = Entry {
					key: key.clone(),
					job,
					state: Mutex::new(state),
					trigger: Notify::new(),
					waiters: Mutex::new(Vec::new()),
				};
				(key, Arc::new(entry))
			})
			.collect();
		let inner = Arc::new(Inner {
			db: self.db,
			holder: new_holder(),
			lease_ttl: self.lease_ttl,
			clock: self.clock,
			on_event: self.on_event,
			entries,
			stop: watch::channel(false).0,
			kill: watch::channel(false).0,
			tasks: tokio::sync::Mutex::new(JoinSet::new()),
		});

		{
			let mut tasks = inner.tasks.lock().await;

			for entry in inner.entries.values() {
				let last_ended_at = lock(&entry.state).last_run.as_ref().map(|run| run.ended_at);
				let first = match last_ended_at {
					Some(ended) => first_delay(ended, entry.job.next_delay(), now),
					// Never ran: as overdue as a job can be. The plain interval, not a jittered
					// one, which could come out under both the floor and the interval
					None => STARTUP_FLOOR.min(entry.job.interval()),
				};

				// Here rather than in the task, so the first snapshot already shows it
				inner.expect_next(entry, first);
				tasks.spawn(Arc::clone(&inner).schedule(Arc::clone(entry), first));
			}
		}

		Ok(JobsHandle { inner })
	}
}

struct Inner {
	db: Database,
	/// This runner's name in `job_leases`.
	holder: String,
	lease_ttl: Duration,
	clock: Clock,
	on_event: Option<EventFn>,
	entries: BTreeMap<JobKey, Arc<Entry>>,
	/// Raised when the shutdown starts: no more runs start.
	stop: watch::Sender<bool>,
	/// Raised when the shutdown's deadline passes: the runs in progress are cut.
	kill: watch::Sender<bool>,
	/// One task per job: its schedule.
	tasks: tokio::sync::Mutex<JoinSet<()>>,
}

impl Inner {
	fn emit(&self, entry: &Entry, kind: JobEventKind) {
		if let Some(listener) = &self.on_event {
			listener(&JobEvent {
				owner: entry.key.0.clone(),
				job: entry.key.1.clone(),
				kind,
			});
		}
	}

	fn is_stopping(&self) -> bool {
		*self.stop.borrow()
	}

	/// The moment on tokio's clock at which the wall clock reads `at`.
	fn instant_of(&self, at: i64) -> Instant {
		let ahead = at.saturating_sub((self.clock)());
		Instant::now() + Duration::from_millis(u64::try_from(ahead).unwrap_or(0))
	}

	/// Notes when a job's next scheduled run is due.
	fn expect_next(&self, entry: &Entry, wait: Duration) {
		lock(&entry.state).next_run_at = Some((self.clock)().saturating_add(millis(wait)));
	}

	/// One job's schedule: wait for the time or a request, run, repeat, until the shutdown.
	async fn schedule(self: Arc<Self>, entry: Arc<Entry>, first: Duration) {
		let mut stop = self.stop.subscribe();
		let mut kill = self.kill.subscribe();
		let mut wait = first;

		loop {
			let due = Instant::now() + wait;

			let waiters = loop {
				tokio::select! {
					biased;
					() = raised(&mut stop) => break None,
					() = entry.trigger.notified() => {}
					() = tokio::time::sleep_until(due) => {}
				}

				let waiters = entry.take_waiters();

				// A wake-up for a request an earlier pass already served is not a reason to run
				if !waiters.is_empty() || Instant::now() >= due {
					break Some(waiters);
				}
			};

			let Some(waiters) = waiters else { break };
			lock(&entry.state).next_run_at = None;

			let on_request = !waiters.is_empty();

			// A job that is held back takes no lease and leaves no record: its turn just passes
			if !entry.job.is_active() {
				wait = entry.job.next_delay();
				self.expect_next(&entry, wait);
				answer(waiters, &Err(TriggerError::Paused));
				continue;
			}

			let (run, next) = match self.pass(&entry, on_request, &mut kill).await {
				Pass::Ran(run) => (Ok(run), entry.job.next_delay()),
				Pass::Held => (Err(TriggerError::LeaseHeld), entry.job.next_delay()),
				// Only a scheduled pass is ever not due: nobody waits for an answer
				Pass::NotDue(wait) => (Err(TriggerError::Stopping), wait),
				// The loop ends at its next turn
				Pass::Stopping => (Err(TriggerError::Stopping), entry.job.next_delay()),
			};

			wait = next;
			// Before anyone hears the run ended, so what they read next is already current
			self.expect_next(&entry, wait);
			answer(waiters, &run);
		}

		lock(&entry.state).next_run_at = None;
		answer(entry.take_waiters(), &Err(TriggerError::Stopping));
	}

	/// Takes the lease, runs the job once and records the run.
	async fn pass(
		&self,
		entry: &Entry,
		on_request: bool,
		kill: &mut watch::Receiver<bool>,
	) -> Pass {
		let job = &entry.job;
		// A run on request doesn't ask whether the job is due
		let earliest_gap =
			(!on_request).then(|| millis(job.interval.saturating_sub(job.jitter_span())));
		let claim = store::claim(
			&self.db,
			&entry.key,
			&self.holder,
			&self.clock,
			millis(self.lease_ttl),
			earliest_gap,
		)
		.await;

		let (now, expires_at) = match claim {
			// The shutdown began while the lease was being taken: this run doesn't start
			Ok(Claim::Acquired { .. }) if self.is_stopping() => {
				if let Err(error) = store::release(&self.db, &entry.key, &self.holder).await {
					self.emit(
						entry,
						JobEventKind::Warning(format!("cannot give up the job's lease: {error}")),
					);
				}

				return Pass::Stopping;
			}
			Ok(Claim::Acquired { at, expires_at }) => (at, expires_at),
			Ok(Claim::Held) => {
				lock(&entry.state).lease_skips += 1;
				self.emit(entry, JobEventKind::LeaseHeld);
				return Pass::Held;
			}
			Ok(Claim::NotDue { last_ended_at, now }) => {
				let delay = job.next_delay();
				let due_in = last_ended_at
					.saturating_add(millis(delay))
					.saturating_sub(now);
				// At least a millisecond: a wait of nothing would ask again at once
				let wait = Duration::from_millis(u64::try_from(due_in).unwrap_or(0).max(1));
				return Pass::NotDue(wait.min(delay.max(Duration::from_millis(1))));
			}
			Err(error) => {
				// The run never started, but it was due and didn't happen: that is a failure
				let now = (self.clock)();
				let run = JobRun {
					started_at: now,
					ended_at: now,
					duration_ms: 0,
					outcome: Outcome::Failed,
					error: Some(bounded(format!("cannot take the job's lease: {error}"))),
				};
				return Pass::Ran(self.record(entry, run).await);
			}
		};

		let run = self.run(entry, now, expires_at, kill).await;
		Pass::Ran(self.record(entry, run).await)
	}

	/// Runs the job once, under the lease this runner just took at `now` until `expires_at`:
	/// until it ends, passes its timeout, is left without a lease, or the shutdown's deadline
	/// passes.
	async fn run(
		&self,
		entry: &Entry,
		now: i64,
		expires_at: i64,
		kill: &mut watch::Receiver<bool>,
	) -> JobRun {
		let job = &entry.job;

		lock(&entry.state).running_since = Some(now);
		self.emit(entry, JobEventKind::Started);

		let started = Instant::now();
		let context = JobContext::new(
			Stopping::watching(self.stop.subscribe()),
			Arc::clone(&self.clock),
		);
		let mut task = JobTask::spawn(job, context);
		let timeout = tokio::time::sleep(job.timeout);
		tokio::pin!(timeout);
		let renew_every = self.lease_ttl / 3;
		let mut renew = tokio::time::interval_at(started + renew_every, renew_every);
		renew.set_missed_tick_behavior(MissedTickBehavior::Delay);
		// The last expiry the database confirmed: past it, another engine may take the job
		let mut lease_until = self.instant_of(expires_at);
		// The renewal waits for the writer beside everything else, never in its way
		let mut renewing: Option<Renewal<'_>> = None;

		let (outcome, error) = loop {
			tokio::select! {
				biased;
				joined = &mut task.0 => break match joined {
					Ok(Ok(())) => (Outcome::Succeeded, None),
					Ok(Err(error @ JobError::Stopped)) => (Outcome::Stopped, Some(error.to_string())),
					Ok(Err(error)) => (Outcome::Failed, Some(error.to_string())),
					Err(error) => match error.try_into_panic() {
						Ok(panic) => (
							Outcome::Panicked,
							Some(format!("the job panicked: {}", panic_message(&*panic))),
						),
						Err(_) => (Outcome::Failed, Some("the job's task was cancelled".to_owned())),
					},
				},
				() = &mut timeout => {
					cut(&mut task).await;
					break (
						Outcome::TimedOut,
						Some(format!("the job ran past its timeout of {:?}", job.timeout)),
					);
				}
				() = raised(kill) => {
					cut(&mut task).await;
					break (
						Outcome::Stopped,
						Some("the engine shut down while the job was still running".to_owned()),
					);
				}
				renewed = settled(&mut renewing) => {
					renewing = None;

					match renewed {
						Ok(Some(expires_at)) => lease_until = self.instant_of(expires_at),
						Ok(None) => {
							// Another engine may be running the job by now
							cut(&mut task).await;
							break (
								Outcome::Failed,
								Some(
									"this run lost the job's lease (it ran out, or another engine took it): the run was cut short"
										.to_owned(),
								),
							);
						}
						// The next renewal tries again; the lease's life leaves room for two misses
						Err(error) => self.emit(
							entry,
							JobEventKind::Warning(format!("cannot renew the job's lease: {error}")),
						),
					}
				}
				() = tokio::time::sleep_until(lease_until) => {
					// No renewal was confirmed in time, whatever became of the one in flight
					cut(&mut task).await;
					break (
						Outcome::Failed,
						Some(
							"the job's lease ran out before it could be renewed: the run was cut short"
								.to_owned(),
						),
					);
				}
				_ = renew.tick(), if renewing.is_none() => {
					renewing = Some(Box::pin(store::renew(
						&self.db,
						&entry.key,
						&self.holder,
						&self.clock,
						millis(self.lease_ttl),
					)));
				}
			}
		};

		let duration_ms = millis(started.elapsed());

		JobRun {
			started_at: now,
			// From the same clock as the duration, so the three always agree
			ended_at: now.saturating_add(duration_ms),
			duration_ms,
			outcome,
			error: error.map(bounded),
		}
	}

	/// Writes a run to `job_runs`, gives up the lease and updates the job's state.
	async fn record(&self, entry: &Entry, run: JobRun) -> JobRun {
		if let Err(error) = store::finish(&self.db, &entry.key, &self.holder, run.clone()).await {
			self.emit(
				entry,
				JobEventKind::Warning(format!("cannot record the run ({}): {error}", run.outcome)),
			);
		}

		{
			let mut state = lock(&entry.state);
			state.running_since = None;
			state.runs += 1;

			if run.outcome.is_success() {
				state.consecutive_failures = 0;
			} else {
				state.failures += 1;
				state.consecutive_failures += 1;
			}

			state.last_run = Some(run.clone());
		}

		self.emit(entry, JobEventKind::Finished(run.clone()));
		run
	}
}

/// The running job runner. Clone it freely: clones share the jobs.
#[derive(Clone)]
pub struct JobsHandle {
	inner: Arc<Inner>,
}

impl fmt::Debug for JobsHandle {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("JobsHandle")
			.field("jobs", &self.inner.entries.keys().collect::<Vec<_>>())
			.field("stopping", &self.inner.is_stopping())
			.finish_non_exhaustive()
	}
}

impl JobsHandle {
	/// Every job as it is now, sorted by owner, then name.
	#[must_use]
	pub fn snapshot(&self) -> Vec<JobSnapshot> {
		self.inner
			.entries
			.values()
			.map(|entry| entry.snapshot())
			.collect()
	}

	/// One job as it is now; `None` when no such job is registered.
	#[must_use]
	pub fn job(&self, owner: &str, name: &str) -> Option<JobSnapshot> {
		self.inner
			.entries
			.get(&(owner.to_owned(), name.to_owned()))
			.map(|entry| entry.snapshot())
	}

	/// Asks for a run of a job now, off its schedule, and returns at once. A job that is running
	/// runs again right after; several requests made meanwhile share that one run. The job's next
	/// scheduled run moves to an interval after this one.
	///
	/// # Errors
	///
	/// [`TriggerError::UnknownJob`], or [`TriggerError::Stopping`] once the shutdown started.
	pub fn trigger(&self, owner: &str, name: &str) -> Result<Triggered, TriggerError> {
		let entry = self
			.inner
			.entries
			.get(&(owner.to_owned(), name.to_owned()))
			.ok_or(TriggerError::UnknownJob)?;

		if self.inner.is_stopping() {
			return Err(TriggerError::Stopping);
		}

		let (sender, receiver) = oneshot::channel();
		lock(&entry.waiters).push(sender);
		entry.trigger.notify_one();

		// The shutdown may have started in between, and the schedule may be gone already: nobody
		// would answer
		if self.inner.is_stopping() {
			answer(entry.take_waiters(), &Err(TriggerError::Stopping));
		}

		Ok(Triggered { receiver })
	}

	/// Shuts the runner down: stops scheduling at once, tells running jobs, and waits up to
	/// `deadline` for them. Jobs still running then are cut at their next `await`, recorded as
	/// [`Outcome::Stopped`] (the runner allows [`STOP_GRACE`] for that), and listed in the report.
	/// A schedule that is still not done after that is dropped, and its job with it.
	/// When this returns, the runner no longer touches the database: close it next. Later calls
	/// wait for the first and report nothing.
	pub async fn stop(&self, deadline: Duration) -> StopReport {
		self.inner.stop.send_replace(true);

		let mut tasks = self.inner.tasks.lock().await;
		let mut report = StopReport::default();

		if tokio::time::timeout(deadline, drain(&mut tasks))
			.await
			.is_err()
		{
			report.abandoned = self
				.inner
				.entries
				.values()
				.filter(|entry| lock(&entry.state).running_since.is_some())
				.map(|entry| entry.key.clone())
				.collect();
			self.inner.kill.send_replace(true);

			if tokio::time::timeout(STOP_GRACE, drain(&mut tasks))
				.await
				.is_err()
			{
				// A schedule that is still not done (a job that never yields, a database call that
				// hangs) is dropped where it next waits
				tasks.abort_all();
			}
		}

		report
	}
}

/// Waits until every task of the set ended.
async fn drain(tasks: &mut JoinSet<()>) {
	while tasks.join_next().await.is_some() {}
}
