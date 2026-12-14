use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::time::{Instant, sleep};

use super::runner::{JobTask, first_delay};
use super::*;
use crate::db::backup::backup_name;
use crate::db::testing::{TempDir, err, execute, number, ok};
use crate::db::{Database, DbError};

/// The wall clock at the start of every test: 2027-01-15T08:00:00Z.
const BASE: i64 = 1_800_000_000_000;
const SECOND: Duration = Duration::from_secs(1);

/// A test's database, and a wall clock that follows tokio's paused clock from [`BASE`].
struct Bench {
	_dir: TempDir,
	db: Database,
	start: Instant,
}

impl Bench {
	async fn new() -> Self {
		let dir = TempDir::new();
		let db = dir.db().await;

		Self {
			_dir: dir,
			db,
			start: Instant::now(),
		}
	}

	/// A runner on the bench's database and clock: one engine.
	fn runner(&self) -> Runner {
		let start = self.start;
		let mut runner = Runner::new(self.db.clone());
		runner.set_clock(move || BASE + millis(start.elapsed()));
		runner
	}

	/// A runner holding only `job`, started.
	async fn start(&self, job: Job) -> JobsHandle {
		let mut runner = self.runner();
		ok(runner.register(job));
		ok(runner.start().await)
	}

	/// Milliseconds since the test started.
	fn elapsed(&self) -> i64 {
		millis(self.start.elapsed())
	}

	/// The recorded runs of a job, oldest first: start and end since [`BASE`], duration, outcome.
	async fn runs(&self, job: &'static str) -> Vec<(i64, i64, i64, String)> {
		ok(self
			.db
			.read(move |connection| {
				let rows = connection
					.prepare(
						"SELECT started_at - ?1, ended_at - ?1, duration_ms, outcome FROM job_runs
						WHERE job = ?2 ORDER BY id",
					)?
					.query_map(rusqlite::params![BASE, job], |row| {
						Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
					})?
					.collect::<Result<Vec<_>, _>>()?;
				Ok::<_, DbError>(rows)
			})
			.await)
	}

	/// The holder and the expiry (since [`BASE`]) of a job's lease, if there is one.
	async fn lease(&self, job: &'static str) -> Option<(String, i64)> {
		lease(&self.db, job).await
	}
}

async fn lease(db: &Database, job: &'static str) -> Option<(String, i64)> {
	ok(db
		.read(move |connection| {
			let mut statement = connection
				.prepare("SELECT holder, expires_at - ?1 FROM job_leases WHERE job = ?2")?;
			let mut rows = statement.query(rusqlite::params![BASE, job])?;
			let row = rows.next()?;
			Ok::<_, DbError>(match row {
				Some(row) => Some((row.get(0)?, row.get(1)?)),
				None => None,
			})
		})
		.await)
}

/// Milliseconds since the test started at which a job's runs began.
type Starts = Arc<Mutex<Vec<i64>>>;

fn starts(log: &Starts) -> Vec<i64> {
	log.lock().unwrap_or_else(|error| panic!("{error}")).clone()
}

/// A job of owner `svc` that notes when each run starts, then works for `work`.
fn working(name: &'static str, interval: Duration, work: Duration, log: &Starts) -> Job {
	let (log, start) = (Arc::clone(log), Instant::now());

	Job::new("svc", name, interval, move |_| {
		let log = Arc::clone(&log);
		async move {
			log.lock()
				.unwrap_or_else(|error| panic!("{error}"))
				.push(millis(start.elapsed()));
			sleep(work).await;
			Ok(())
		}
	})
	.jitter(Duration::ZERO)
}

/// Raises its flag when dropped: a job's future that holds one tells when it is gone.
struct Gone(Arc<AtomicBool>);

impl Drop for Gone {
	fn drop(&mut self) {
		self.0.store(true, Ordering::SeqCst);
	}
}

/// A job of owner `svc`, due every 10 s, that never ends on its own, and the flag raised when a
/// run of it is cut.
fn endless(name: &'static str, timeout: Duration) -> (Job, Arc<AtomicBool>) {
	let gone = Arc::new(AtomicBool::new(false));
	let job = {
		let gone = Arc::clone(&gone);
		Job::new("svc", name, 10 * SECOND, move |_| {
			let gone = Gone(Arc::clone(&gone));
			async move {
				let _gone = gone;
				std::future::pending::<()>().await;
				Ok(())
			}
		})
		.jitter(Duration::ZERO)
		.timeout(timeout)
	};

	(job, gone)
}

/// Occupies the writer until the returned sender is used: every other write waits its turn.
/// Tokio's clock stands still meanwhile, as it does for any blocking work: [`step`] moves it.
async fn hold_writer(db: &Database) -> std::sync::mpsc::Sender<()> {
	let (release, held) = std::sync::mpsc::channel::<()>();
	let (taken, has_writer) = tokio::sync::oneshot::channel();
	let db = db.clone();

	tokio::spawn(async move {
		ok(db
			.write(move |_| {
				let _ = taken.send(());
				let _ = held.recv();
				Ok::<_, DbError>(())
			})
			.await);
	});
	ok(has_writer.await);
	release
}

/// Lets every task that can run go as far as it can.
async fn settle() {
	for _ in 0..20 {
		tokio::task::yield_now().await;
	}
}

/// Moves tokio's clock on by hand, and lets what woke run.
async fn step(by: Duration) {
	tokio::time::advance(by).await;
	settle().await;
}

fn snapshot(handle: &JobsHandle, name: &str) -> JobSnapshot {
	handle
		.job("svc", name)
		.unwrap_or_else(|| panic!("no job {name}"))
}

#[tokio::test(start_paused = true)]
async fn the_next_run_starts_an_interval_after_the_last_one_ended() {
	let bench = Bench::new().await;
	let log = Starts::default();
	let handle = bench
		.start(working("slow", 10 * SECOND, 3 * SECOND, &log))
		.await;

	sleep(Duration::from_secs(40)).await;

	// Not every 10 s: 10 s after each 3 s run ended
	assert_eq!(starts(&log), [10_000, 23_000, 36_000]);
	assert_eq!(
		bench.runs("slow").await,
		[
			(10_000, 13_000, 3000, "succeeded".to_owned()),
			(23_000, 26_000, 3000, "succeeded".to_owned()),
			(36_000, 39_000, 3000, "succeeded".to_owned()),
		]
	);
	let job = snapshot(&handle, "slow");
	assert_eq!((job.runs, job.failures, job.running_since), (3, 0, None));
	assert_eq!(job.next_run_at, Some(BASE + 49_000));
	assert!(handle.stop(SECOND).await.is_clean());
}

#[test]
fn the_interval_is_jittered_within_its_bounds() {
	let job = Job::new("svc", "jittered", Duration::from_secs(100), |_| async {
		Ok(())
	});
	let default: Vec<Duration> = (0..1000).map(|_| job.next_delay()).collect();
	let wide = job.clone().jitter(Duration::from_secs(40));
	let widened: Vec<Duration> = (0..1000).map(|_| wide.next_delay()).collect();
	// More jitter than interval is cut down to the interval: the delay is never negative
	let huge = job.jitter(Duration::from_secs(500));

	// A tenth of the interval by default, either way
	assert!(
		default
			.iter()
			.all(|delay| (90..=110).contains(&delay.as_secs()))
	);
	assert!(
		widened
			.iter()
			.all(|delay| (60..=140).contains(&delay.as_secs()))
	);
	// And it is a spread, not a constant
	assert!(default.iter().any(|delay| delay.as_secs() < 98));
	assert!(default.iter().any(|delay| delay.as_secs() > 102));
	assert!(widened.iter().any(|delay| delay.as_secs() < 85));
	assert!((0..1000).all(|_| huge.next_delay() <= Duration::from_secs(200)));
}

#[tokio::test(start_paused = true)]
async fn a_job_never_overlaps_itself() {
	let bench = Bench::new().await;
	let log = Starts::default();
	let inside = Arc::new(AtomicUsize::new(0));
	let most = Arc::new(AtomicUsize::new(0));
	let job = {
		let (log, start) = (Arc::clone(&log), bench.start);
		let (inside, most) = (Arc::clone(&inside), Arc::clone(&most));
		Job::new("svc", "exclusive", 10 * SECOND, move |_| {
			let (log, inside, most) = (Arc::clone(&log), Arc::clone(&inside), Arc::clone(&most));
			async move {
				most.fetch_max(inside.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
				log.lock()
					.unwrap_or_else(|error| panic!("{error}"))
					.push(millis(start.elapsed()));
				sleep(5 * SECOND).await;
				inside.fetch_sub(1, Ordering::SeqCst);
				Ok(())
			}
		})
		.jitter(Duration::ZERO)
	};
	let handle = bench.start(job).await;

	// A run on request at 8 s is still going when the schedule's own time comes (10 s), and three
	// more requests arrive while it runs
	sleep(8 * SECOND).await;
	let first = ok(handle.trigger("svc", "exclusive"));
	let mut during = Vec::new();
	for _ in 0..3 {
		sleep(SECOND).await;
		during.push(ok(handle.trigger("svc", "exclusive")));
	}
	let first = ok(first.finished().await);
	let mut shared = Vec::new();
	for triggered in during {
		shared.push(ok(triggered.finished().await));
	}
	sleep(Duration::from_secs(22)).await;

	// 8 s on request; then once for all three requests made meanwhile; then 10 s after that ended
	assert_eq!(starts(&log), [8000, 13_000, 28_000]);
	assert_eq!(most.load(Ordering::SeqCst), 1);
	assert_eq!(first.started_at, BASE + 8000);
	assert!(shared.iter().all(|run| run.started_at == BASE + 13_000));
}

#[tokio::test(start_paused = true)]
async fn a_lease_held_by_another_engine_skips_the_run() {
	let bench = Bench::new().await;
	let log = Starts::default();
	execute(
		&bench.db,
		"INSERT INTO job_leases (owner, job, holder, acquired_at, expires_at)
		VALUES ('svc', 'leased', 'engine-other', 1800000000000, 1800000000000 + 3600000)",
	)
	.await;
	let events = Arc::new(Mutex::new(Vec::new()));
	let mut runner = bench.runner();
	{
		let events = Arc::clone(&events);
		runner.on_event(move |event| {
			events
				.lock()
				.unwrap_or_else(|error| panic!("{error}"))
				.push(event.clone());
		});
	}
	ok(runner.register(working("leased", 10 * SECOND, SECOND, &log)));
	let handle = ok(runner.start().await);

	sleep(Duration::from_secs(25)).await;
	let on_request = ok(handle.trigger("svc", "leased")).finished().await;

	// Two scheduled runs and one on request: none happened, and none is a failure
	assert_eq!(starts(&log), Vec::<i64>::new());
	assert_eq!(on_request, Err(TriggerError::LeaseHeld));
	let job = snapshot(&handle, "leased");
	assert_eq!((job.runs, job.failures, job.lease_skips), (0, 0, 3));
	assert_eq!(bench.runs("leased").await, vec![]);
	assert_eq!(
		bench.lease("leased").await,
		Some(("engine-other".to_owned(), 3_600_000))
	);
	let events = events.lock().unwrap_or_else(|error| panic!("{error}"));
	assert_eq!(events.len(), 3);
	assert!(events.iter().all(|event| event.owner == "svc"
		&& event.job == "leased"
		&& event.kind == JobEventKind::LeaseHeld));
}

#[tokio::test(start_paused = true)]
async fn an_expired_lease_is_taken_over() {
	let bench = Bench::new().await;
	let log = Starts::default();
	// The other engine died holding the lease: nobody renews it, and it runs out at 15 s
	execute(
		&bench.db,
		"INSERT INTO job_leases (owner, job, holder, acquired_at, expires_at)
		VALUES ('svc', 'orphaned', 'engine-dead', 1800000000000, 1800000000000 + 15000)",
	)
	.await;
	let handle = bench
		.start(working("orphaned", 10 * SECOND, 2 * SECOND, &log))
		.await;

	sleep(Duration::from_secs(21)).await;
	let during = bench.lease("orphaned").await;
	sleep(Duration::from_secs(5)).await;

	// Skipped at 10 s, while the lease still held; taken over at 20 s
	assert_eq!(starts(&log), [20_000]);
	let (holder, expires) = during.unwrap_or_else(|| panic!("no lease during the run"));
	assert!(
		holder.starts_with("engine-") && holder != "engine-dead",
		"{holder}"
	);
	assert_eq!(expires, 20_000 + millis(LEASE_TTL));
	// And given up once the run was recorded
	assert_eq!(bench.lease("orphaned").await, None);
	let job = snapshot(&handle, "orphaned");
	assert_eq!((job.runs, job.lease_skips), (1, 1));
}

#[tokio::test(start_paused = true)]
async fn a_long_run_renews_its_lease() {
	let bench = Bench::new().await;
	let log = Starts::default();
	let mut first = bench.runner();
	first.set_lease_ttl(Duration::from_secs(30));
	ok(first.register(
		working("long", 10 * SECOND, Duration::from_secs(100), &log)
			.timeout(Duration::from_secs(200)),
	));
	// A second engine on the same file, with the same job
	let second_log = Starts::default();
	let mut second = bench.runner();
	second.set_lease_ttl(Duration::from_secs(30));
	ok(second.register(working(
		"long",
		Duration::from_secs(3600),
		SECOND,
		&second_log,
	)));
	let first = ok(first.start().await);
	let second = ok(second.start().await);

	// The run starts at 10 s with a lease until 40 s
	sleep(Duration::from_secs(11)).await;
	let at_start = bench.lease("long").await;
	// At 75 s that first lease is long past: only renewals keep the second engine out
	sleep(Duration::from_secs(64)).await;
	let refused = ok(second.trigger("svc", "long")).finished().await;
	let late = bench.lease("long").await;
	sleep(Duration::from_secs(40)).await;

	assert_eq!(at_start.map(|(_, expires)| expires), Some(40_000));
	assert_eq!(refused, Err(TriggerError::LeaseHeld));
	// Renewed every 10 s: last at 70 s, until 100 s
	assert_eq!(late.map(|(_, expires)| expires), Some(100_000));
	assert_eq!(starts(&log), [10_000]);
	assert_eq!(starts(&second_log), Vec::<i64>::new());
	assert_eq!(
		bench.runs("long").await,
		[(10_000, 110_000, 100_000, "succeeded".to_owned())]
	);
	assert_eq!(bench.lease("long").await, None);
	assert_eq!(snapshot(&first, "long").failures, 0);
}

#[tokio::test(start_paused = true)]
async fn a_run_that_loses_its_lease_is_cut_and_recorded_as_failed() {
	let bench = Bench::new().await;
	let finished = Arc::new(AtomicBool::new(false));
	let job = {
		let (db, finished) = (bench.db.clone(), Arc::clone(&finished));
		Job::new("svc", "robbed", 10 * SECOND, move |_| {
			let (db, finished) = (db.clone(), Arc::clone(&finished));
			async move {
				// As if this engine had stalled past its lease and another had taken it
				execute(
					&db,
					"UPDATE job_leases SET holder = 'engine-other', expires_at = 9000000000000 WHERE job = 'robbed'",
				)
				.await;
				sleep(Duration::from_secs(60)).await;
				finished.store(true, Ordering::SeqCst);
				Ok(())
			}
		})
		.jitter(Duration::ZERO)
	};
	let mut runner = bench.runner();
	runner.set_lease_ttl(Duration::from_secs(30));
	ok(runner.register(job));
	let handle = ok(runner.start().await);

	sleep(Duration::from_secs(120)).await;

	// Found out at the first renewal, 10 s into the run, and cut there
	let runs = bench.runs("robbed").await;
	assert_eq!(runs[0], (10_000, 20_000, 10_000, "failed".to_owned()));
	assert!(!finished.load(Ordering::SeqCst));
	let job = snapshot(&handle, "robbed");
	let error = job.last_run.and_then(|run| run.error).unwrap_or_default();
	assert!(error.contains("lost the job's lease"), "{error}");
	assert!(job.failures >= 1);
	// The other engine's lease is not ours to give up
	assert_eq!(
		bench.lease("robbed").await.map(|(holder, _)| holder),
		Some("engine-other".to_owned())
	);
}

#[tokio::test(start_paused = true)]
async fn a_claim_that_waited_for_the_writer_gets_a_whole_lease() {
	let bench = Bench::new().await;
	let log = Starts::default();
	let mut runner = bench.runner();
	runner.set_lease_ttl(Duration::from_secs(30));
	ok(runner.register(working("patient", 10 * SECOND, 5 * SECOND, &log)));
	let handle = ok(runner.start().await);
	sleep(9 * SECOND).await;

	// The run comes due at 10 s, and waits for the writer twice as long as a lease lasts
	let release = hold_writer(&bench.db).await;
	step(SECOND).await;
	step(Duration::from_secs(60)).await;
	ok(release.send(()));
	sleep(SECOND).await;

	// The lease counts from when it was written, at 70 s, not from when it was asked for: a lease
	// from 10 s would have run out at 40 s, before the job even started
	assert_eq!(starts(&log), [70_000]);
	assert_eq!(
		bench.lease("patient").await.map(|(_, expires)| expires),
		Some(100_000)
	);
	assert_eq!(
		snapshot(&handle, "patient").running_since,
		Some(BASE + 70_000)
	);
	sleep(10 * SECOND).await;
	assert_eq!(
		bench.runs("patient").await,
		[(70_000, 75_000, 5000, "succeeded".to_owned())]
	);
}

#[tokio::test(start_paused = true)]
async fn a_run_is_cut_when_its_lease_runs_out_unrenewed() {
	let bench = Bench::new().await;
	let (job, gone) = endless("starved", Duration::from_secs(600));
	let mut runner = bench.runner();
	runner.set_lease_ttl(Duration::from_secs(30));
	ok(runner.register(job));
	let handle = ok(runner.start().await);
	// The run starts at 10 s with a lease until 40 s
	sleep(15 * SECOND).await;

	// From here on no renewal gets through: the one made at 20 s waits for the writer
	let release = hold_writer(&bench.db).await;
	step(5 * SECOND).await;
	step(Duration::from_secs(19)).await;
	let at_39 = gone.load(Ordering::SeqCst);
	step(SECOND).await;
	let at_40 = gone.load(Ordering::SeqCst);

	// Cut at the last expiry the database confirmed, with the renewal still waiting: from then on
	// another engine may take the job
	assert!(!at_39);
	assert!(at_40);
	ok(release.send(()));
	sleep(SECOND).await;
	assert_eq!(
		bench.runs("starved").await,
		[(10_000, 40_000, 30_000, "failed".to_owned())]
	);
	let error = snapshot(&handle, "starved")
		.last_run
		.and_then(|run| run.error)
		.unwrap_or_default();
	assert!(
		error.contains("lease ran out before it could be renewed"),
		"{error}"
	);
	assert_eq!(bench.lease("starved").await, None);
}

#[tokio::test]
async fn a_lease_that_ran_out_is_not_renewed() {
	let bench = Bench::new().await;
	let key = ("svc".to_owned(), "late".to_owned());
	let at = |ms: i64| -> Clock { Arc::new(move || BASE + ms) };

	let claimed = ok(store::claim(&bench.db, &key, "engine-a", &at(0), 30_000, None).await);
	let in_time = ok(store::renew(&bench.db, &key, "engine-a", &at(29_999), 30_000).await);
	let late = ok(store::renew(&bench.db, &key, "engine-a", &at(59_999), 30_000).await);

	assert_eq!(
		claimed,
		store::Claim::Acquired {
			at: BASE,
			expires_at: BASE + 30_000
		}
	);
	assert_eq!(in_time, Some(BASE + 59_999));
	// From its expiry on the lease is anyone's: its holder can no longer tell that nobody ran the
	// job meanwhile, and must not make it its own again
	assert_eq!(late, None);
	assert_eq!(
		bench.lease("late").await,
		Some(("engine-a".to_owned(), 59_999))
	);
}

#[tokio::test(start_paused = true)]
async fn a_renewal_that_waits_holds_back_neither_the_timeout_nor_the_shutdown() {
	let bench = Bench::new().await;
	let (slow, slow_gone) = endless("slow", Duration::from_secs(25));
	let (deaf, deaf_gone) = endless("deaf", Duration::from_secs(600));
	let mut runner = bench.runner();
	runner.set_lease_ttl(Duration::from_secs(30));
	ok(runner.register(slow));
	ok(runner.register(deaf));
	let handle = ok(runner.start().await);
	// Both runs start at 10 s, with leases until 40 s
	sleep(15 * SECOND).await;

	// Their renewals, made at 20 s, wait for the writer from here on
	let release = hold_writer(&bench.db).await;
	step(5 * SECOND).await;
	step(15 * SECOND).await;
	let timed_out = (
		slow_gone.load(Ordering::SeqCst),
		deaf_gone.load(Ordering::SeqCst),
	);
	let stopping = tokio::spawn({
		let handle = handle.clone();
		async move { handle.stop(SECOND).await }
	});
	settle().await;
	step(SECOND).await;
	let killed = deaf_gone.load(Ordering::SeqCst);

	// The timeout at 35 s and the shutdown's cut at 36 s both came on time
	assert_eq!(timed_out, (true, false));
	assert!(killed);
	ok(release.send(()));
	assert!(!ok(stopping.await).is_clean());
	assert_eq!(
		bench.runs("slow").await,
		[(10_000, 35_000, 25_000, "timed_out".to_owned())]
	);
	assert_eq!(
		bench.runs("deaf").await,
		[(10_000, 36_000, 26_000, "stopped".to_owned())]
	);
}

#[tokio::test]
async fn a_job_task_that_is_dropped_takes_its_job_with_it() {
	let (job, gone) = endless("orphan", SECOND);

	let task = JobTask::spawn(&job, JobContext::detached());
	settle().await;
	let while_held = gone.load(Ordering::SeqCst);
	drop(task);
	settle().await;

	// The run had started, and went with its handle instead of running on with nobody to cut it
	assert!(!while_held);
	assert!(gone.load(Ordering::SeqCst));
}

#[tokio::test(start_paused = true)]
async fn a_panic_is_recorded_and_the_runner_keeps_going() {
	const SECRET: &str = "sonarr-key-in-a-panic";

	let bench = Bench::new().await;
	let calls = Arc::new(AtomicUsize::new(0));
	let log = Starts::default();
	let job = {
		let calls = Arc::clone(&calls);
		Job::new("svc", "shaky", 10 * SECOND, move |_| {
			let call = calls.fetch_add(1, Ordering::SeqCst);
			// Before the job's future even exists
			assert!(call != 2, "the third run blew up early on key {SECRET}");
			async move {
				assert!(call != 0, "the first run blew up on key {SECRET}");
				Ok(())
			}
		})
		.jitter(Duration::ZERO)
	};
	let events = Arc::new(Mutex::new(Vec::new()));
	let mut runner = bench.runner();
	{
		let events = Arc::clone(&events);
		runner.on_event(move |event| {
			events
				.lock()
				.unwrap_or_else(|error| panic!("{error}"))
				.push(format!("{:?}", event.kind));
		});
	}
	ok(runner.register(job));
	ok(runner.register(working("steady", 4 * SECOND, SECOND, &log)));
	let handle = ok(runner.start().await);

	sleep(Duration::from_secs(45)).await;

	// The same job ran again an interval later, each time, and its neighbour never noticed
	let runs = bench.runs("shaky").await;
	assert_eq!(
		runs,
		[
			(10_000, 10_000, 0, "panicked".to_owned()),
			(20_000, 20_000, 0, "succeeded".to_owned()),
			(30_000, 30_000, 0, "panicked".to_owned()),
			(40_000, 40_000, 0, "succeeded".to_owned()),
		]
	);
	let error: String = ok(bench
		.db
		.read(|connection| {
			Ok::<_, DbError>(connection.query_row(
				"SELECT group_concat(error, ' / ') FROM job_runs WHERE outcome = 'panicked'",
				[],
				|row| row.get(0),
			)?)
		})
		.await);
	// That it panicked, and not what the panic said, which may quote what the job held
	assert_eq!(error, "the job panicked / the job panicked");
	let events = events
		.lock()
		.unwrap_or_else(|error| panic!("{error}"))
		.join("\n");
	assert!(events.contains("Panicked"), "{events}");
	assert!(!events.contains(SECRET), "{events}");
	assert!(!events.contains("blew up"), "{events}");
	let job = snapshot(&handle, "shaky");
	assert_eq!(
		(job.runs, job.failures, job.consecutive_failures),
		(4, 2, 0)
	);
	assert_eq!(
		starts(&log),
		[
			4000, 9000, 14_000, 19_000, 24_000, 29_000, 34_000, 39_000, 44_000
		]
	);
}

#[tokio::test(start_paused = true)]
async fn a_run_past_its_timeout_is_cut_and_recorded() {
	let bench = Bench::new().await;
	let finished = Arc::new(AtomicBool::new(false));
	let log = Starts::default();
	let job = {
		let (finished, log, start) = (Arc::clone(&finished), Arc::clone(&log), bench.start);
		Job::new("svc", "stuck", 10 * SECOND, move |_| {
			let (finished, log) = (Arc::clone(&finished), Arc::clone(&log));
			async move {
				log.lock()
					.unwrap_or_else(|error| panic!("{error}"))
					.push(millis(start.elapsed()));
				sleep(Duration::from_secs(60)).await;
				finished.store(true, Ordering::SeqCst);
				Ok(())
			}
		})
		.jitter(Duration::ZERO)
		.timeout(5 * SECOND)
	};
	let handle = bench.start(job).await;

	sleep(Duration::from_secs(98)).await;

	// Cut after 5 s each time, and the next run an interval after the cut
	assert_eq!(starts(&log)[..3], [10_000, 25_000, 40_000]);
	assert_eq!(
		bench.runs("stuck").await[0],
		(10_000, 15_000, 5000, "timed_out".to_owned())
	);
	// The job's own future never got past its sleep
	assert!(!finished.load(Ordering::SeqCst));
	let job = snapshot(&handle, "stuck");
	assert_eq!(job.runs, job.consecutive_failures);
	assert_eq!(
		job.last_run.and_then(|run| run.error).as_deref(),
		Some("the job ran past its timeout of 5s")
	);
	assert_eq!(bench.lease("stuck").await, None);
}

#[tokio::test(start_paused = true)]
async fn an_error_is_recorded_in_bounded_text() {
	let bench = Bench::new().await;
	let calls = Arc::new(AtomicUsize::new(0));
	let job = {
		let calls = Arc::clone(&calls);
		Job::new("svc", "failing", 10 * SECOND, move |_| {
			let call = calls.fetch_add(1, Ordering::SeqCst);
			async move {
				match call {
					0 => Err(JobError::Failed("the upstream answered 503".to_owned())),
					// Two bytes a letter: the cut must not land inside one
					1 => Err(JobError::Failed("é".repeat(5000))),
					_ => Ok(()),
				}
			}
		})
		.jitter(Duration::ZERO)
	};
	let handle = bench.start(job).await;

	sleep(Duration::from_secs(25)).await;
	let after_two = snapshot(&handle, "failing");
	sleep(Duration::from_secs(10)).await;
	let after_three = snapshot(&handle, "failing");

	let errors: Vec<Option<String>> = ok(bench
		.db
		.read(|connection| {
			let rows = connection
				.prepare("SELECT error FROM job_runs ORDER BY id")?
				.query_map([], |row| row.get(0))?
				.collect::<Result<Vec<_>, _>>()?;
			Ok::<_, DbError>(rows)
		})
		.await);
	assert_eq!(errors[0].as_deref(), Some("the upstream answered 503"));
	let long = errors[1].clone().unwrap_or_default();
	assert!(long.len() <= MAX_ERROR_BYTES && long.len() > MAX_ERROR_BYTES - 4);
	assert!(
		long.starts_with("éééé") && long.ends_with("é…"),
		"{}",
		long.len()
	);
	assert_eq!(errors[2], None);
	// A failure is counted, not swallowed; a success ends the streak
	assert_eq!(
		(
			after_two.runs,
			after_two.failures,
			after_two.consecutive_failures
		),
		(2, 2, 2)
	);
	assert_eq!(
		(
			after_three.runs,
			after_three.failures,
			after_three.consecutive_failures
		),
		(3, 2, 0)
	);
	assert_eq!(
		after_three.last_run.map(|run| run.outcome),
		Some(Outcome::Succeeded)
	);
}

#[tokio::test(start_paused = true)]
async fn a_job_runs_now_on_request() {
	let bench = Bench::new().await;
	let log = Starts::default();
	let events = Arc::new(Mutex::new(Vec::new()));
	let mut runner = bench.runner();
	{
		let events = Arc::clone(&events);
		runner.on_event(move |event| {
			events
				.lock()
				.unwrap_or_else(|error| panic!("{error}"))
				.push(event.kind.clone());
		});
	}
	ok(runner.register(working(
		"hourly",
		Duration::from_secs(3600),
		2 * SECOND,
		&log,
	)));
	let handle = ok(runner.start().await);
	let before = snapshot(&handle, "hourly");

	sleep(SECOND).await;
	let triggered = ok(handle.trigger("svc", "hourly"));
	sleep(SECOND).await;
	let during = snapshot(&handle, "hourly");
	let run = ok(triggered.finished().await);
	let after = snapshot(&handle, "hourly");

	assert_eq!(
		(before.next_run_at, before.last_run),
		(Some(BASE + millis(STARTUP_FLOOR)), None)
	);
	// It ran at once, ahead of its schedule
	assert_eq!(starts(&log), [1000]);
	assert_eq!(
		(during.running_since, during.next_run_at),
		(Some(BASE + 1000), None)
	);
	assert!(during.is_running());
	assert_eq!(
		run,
		JobRun {
			started_at: BASE + 1000,
			ended_at: BASE + 3000,
			duration_ms: 2000,
			outcome: Outcome::Succeeded,
			error: None,
		}
	);
	assert_eq!(after.last_run, Some(run.clone()));
	// And the schedule moved: the next run is an hour after this one ended
	assert_eq!(after.next_run_at, Some(BASE + 3000 + 3_600_000));
	assert_eq!(
		*events.lock().unwrap_or_else(|error| panic!("{error}")),
		[JobEventKind::Started, JobEventKind::Finished(run)]
	);
	assert_eq!(
		err(handle.trigger("svc", "no-such-job")),
		TriggerError::UnknownJob
	);
	assert_eq!(
		err(handle.trigger("core", "hourly")),
		TriggerError::UnknownJob
	);
}

#[tokio::test(start_paused = true)]
async fn stop_waits_for_a_running_job() {
	let bench = Bench::new().await;
	let log = Starts::default();
	let idle_log = Starts::default();
	let job = {
		let (log, start) = (Arc::clone(&log), bench.start);
		Job::new("svc", "careful", 10 * SECOND, move |context: JobContext| {
			let log = Arc::clone(&log);
			async move {
				log.lock()
					.unwrap_or_else(|error| panic!("{error}"))
					.push(millis(start.elapsed()));
				// Long work that notices the shutdown, then takes 2 s to leave things tidy
				context.stopping().stopped().await;
				sleep(2 * SECOND).await;
				Err(JobError::Stopped)
			}
		})
		.jitter(Duration::ZERO)
		.timeout(Duration::from_secs(600))
	};
	let mut runner = bench.runner();
	ok(runner.register(job));
	ok(runner.register(working("idle", 15 * SECOND, SECOND, &idle_log)));
	let handle = ok(runner.start().await);
	sleep(Duration::from_secs(12)).await;

	let report = handle.stop(Duration::from_secs(10)).await;
	let stopped_at = bench.elapsed();
	let refused = err(handle.trigger("svc", "idle"));
	sleep(Duration::from_secs(60)).await;

	// It waited the 2 s the job needed, not the 10 s it was allowed
	assert_eq!(stopped_at, 14_000);
	assert!(report.is_clean(), "{report:?}");
	// It stopped because it was told to: that is no failure of the job
	assert_eq!(
		bench.runs("careful").await,
		[(10_000, 14_000, 4000, "stopped".to_owned())]
	);
	assert_eq!(
		snapshot(&handle, "careful")
			.last_run
			.and_then(|run| run.error)
			.as_deref(),
		Some("stopped by the shutdown")
	);
	// Nothing is scheduled any more
	assert_eq!(refused, TriggerError::Stopping);
	assert_eq!(starts(&log), [10_000]);
	assert_eq!(starts(&idle_log), Vec::<i64>::new());
	assert_eq!(snapshot(&handle, "idle").next_run_at, None);
	// And the database can close
	ok(bench.db.close().await);
}

#[tokio::test(start_paused = true)]
async fn stop_gives_up_at_its_deadline() {
	let bench = Bench::new().await;
	let finished = Arc::new(AtomicBool::new(false));
	let job = {
		let finished = Arc::clone(&finished);
		Job::new("svc", "deaf", 10 * SECOND, move |_| {
			let finished = Arc::clone(&finished);
			async move {
				// Never looks at the shutdown signal
				sleep(Duration::from_secs(3600)).await;
				finished.store(true, Ordering::SeqCst);
				Ok(())
			}
		})
		.jitter(Duration::ZERO)
		.timeout(Duration::from_secs(7200))
	};
	let handle = bench.start(job).await;
	sleep(Duration::from_secs(12)).await;

	let report = handle.stop(Duration::from_secs(10)).await;
	let stopped_at = bench.elapsed();
	let again = handle.stop(Duration::from_secs(10)).await;

	// Exactly the deadline, and the job is named
	assert_eq!(stopped_at, 22_000);
	assert_eq!(report.abandoned, [("svc".to_owned(), "deaf".to_owned())]);
	assert!(!report.is_clean());
	assert!(again.is_clean());
	assert_eq!(bench.elapsed(), 22_000);
	// The run was cut and is on record, and its lease is free
	assert_eq!(
		bench.runs("deaf").await,
		[(10_000, 22_000, 12_000, "stopped".to_owned())]
	);
	assert_eq!(bench.lease("deaf").await, None);
	assert!(!snapshot(&handle, "deaf").is_running());
	ok(bench.db.close().await);
	sleep(Duration::from_secs(7200)).await;
	assert!(!finished.load(Ordering::SeqCst));
}

#[tokio::test(start_paused = true)]
async fn the_schedule_resumes_from_the_runs_on_record() {
	let bench = Bench::new().await;
	// Before the restart: one job ran 40 s ago, one 500 s ago, one never
	execute(
		&bench.db,
		"INSERT INTO job_runs (owner, job, started_at, ended_at, duration_ms, outcome, error) VALUES
		('svc', 'recent', 1800000000000 - 90000, 1800000000000 - 80000, 10000, 'succeeded', NULL),
		('svc', 'recent', 1800000000000 - 41000, 1800000000000 - 40000, 1000, 'failed', 'why'),
		('svc', 'overdue', 1800000000000 - 501000, 1800000000000 - 500000, 1000, 'succeeded', NULL)",
	)
	.await;
	let (recent, overdue, new) = (Starts::default(), Starts::default(), Starts::default());
	let interval = Duration::from_secs(100);
	let mut runner = bench.runner();
	ok(runner.register(working("recent", interval, SECOND, &recent)));
	ok(runner.register(working("overdue", interval, SECOND, &overdue)));
	ok(runner.register(working("new", interval, SECOND, &new)));
	let handle = ok(runner.start().await);
	let before = snapshot(&handle, "recent");

	sleep(Duration::from_secs(105)).await;

	// The last run is known before any run of this process
	assert_eq!(
		before.last_run,
		Some(JobRun {
			started_at: BASE - 41_000,
			ended_at: BASE - 40_000,
			duration_ms: 1000,
			outcome: Outcome::Failed,
			error: Some("why".to_owned()),
		})
	);
	assert_eq!((before.runs, before.failures), (0, 0));
	// 100 s after its last run ended, not 100 s after the boot
	assert_eq!(starts(&recent), [60_000]);
	// Overdue, but not in the first moments of a boot
	assert_eq!(starts(&overdue), [millis(STARTUP_FLOOR)]);
	// Never ran: as soon as an overdue one, or a boot a day would never run a daily job
	assert_eq!(starts(&new), [millis(STARTUP_FLOOR)]);
}

#[tokio::test(start_paused = true)]
async fn a_job_that_never_ran_first_runs_at_the_floor_whatever_its_jitter() {
	let bench = Bench::new().await;
	let (tenth, wide, short) = (Starts::default(), Starts::default(), Starts::default());
	let seconds = Duration::from_secs;
	let mut runner = bench.runner();
	// A tenth of 31 s either way: a jittered first wait could be 27.9 s
	ok(runner.register(working("tenth", seconds(31), SECOND, &tenth).jitter(seconds(31) / 10)));
	// As much jitter as there can be: anything from at once to twice the interval
	ok(runner.register(working("wide", seconds(31), SECOND, &wide).jitter(seconds(31))));
	// Shorter than the floor: its own interval, exactly
	ok(runner.register(working("short", seconds(20), SECOND, &short).jitter(seconds(20))));
	let handle = ok(runner.start().await);
	let expected: Vec<_> = ["tenth", "wide", "short"]
		.into_iter()
		.map(|name| snapshot(&handle, name).next_run_at)
		.collect();

	sleep(seconds(90)).await;

	assert_eq!(
		expected,
		[
			Some(BASE + 30_000),
			Some(BASE + 30_000),
			Some(BASE + 20_000)
		]
	);
	assert_eq!(starts(&tenth)[0], millis(STARTUP_FLOOR));
	assert_eq!(starts(&wide)[0], millis(STARTUP_FLOOR));
	assert_eq!(starts(&short)[0], 20_000);

	// The runs after the first are jittered as ever: within the span around the interval, from
	// the end of the run before
	let second = starts(&short)[1] - 21_000;
	assert!((0..=40_000).contains(&second), "{second}");
}

#[test]
fn the_first_delay_stays_between_the_floor_and_the_interval() {
	let delay = Duration::from_secs(100);
	let short = Duration::from_secs(5);

	assert_eq!(
		first_delay(BASE - 40_000, delay, BASE),
		Duration::from_secs(60)
	);
	assert_eq!(first_delay(BASE - 500_000, delay, BASE), STARTUP_FLOOR);
	assert_eq!(first_delay(BASE - 99_000, delay, BASE), STARTUP_FLOOR);
	// A last run in the future is a clock that stepped back: no more than one interval
	assert_eq!(first_delay(BASE + 900_000, delay, BASE), delay);
	// A job that runs more often than the floor waits its own interval
	assert_eq!(first_delay(BASE - 500_000, short, BASE), short);
	assert_eq!(first_delay(i64::MIN, delay, i64::MAX), STARTUP_FLOOR);
}

#[tokio::test(start_paused = true)]
async fn a_scheduled_run_gives_way_to_one_another_engine_recorded() {
	let bench = Bench::new().await;
	let log = Starts::default();
	let handle = bench
		.start(working("shared", 10 * SECOND, SECOND, &log))
		.await;

	// Another engine on the same file ran the job, and recorded it, 5 s into our wait
	sleep(5 * SECOND).await;
	execute(
		&bench.db,
		"INSERT INTO job_runs (owner, job, started_at, ended_at, duration_ms, outcome)
		VALUES ('svc', 'shared', 1800000000000 + 4000, 1800000000000 + 5000, 1000, 'succeeded')",
	)
	.await;
	sleep(Duration::from_secs(23)).await;

	// Not at 10 s: 10 s after that run ended, then on as usual
	assert_eq!(starts(&log), [15_000, 26_000]);
	let job = snapshot(&handle, "shared");
	assert_eq!((job.runs, job.failures, job.lease_skips), (2, 0, 0));
}

#[tokio::test(start_paused = true)]
async fn a_lease_that_cannot_be_taken_is_a_failed_run() {
	let bench = Bench::new().await;
	let log = Starts::default();
	let warnings = Arc::new(Mutex::new(Vec::new()));
	let mut runner = bench.runner();
	{
		let warnings = Arc::clone(&warnings);
		runner.on_event(move |event| {
			if let JobEventKind::Warning(warning) = &event.kind {
				warnings
					.lock()
					.unwrap_or_else(|error| panic!("{error}"))
					.push(warning.clone());
			}
		});
	}
	ok(runner.register(working("blocked", 10 * SECOND, SECOND, &log)));
	let handle = ok(runner.start().await);
	// The database fails the runner for a while
	execute(
		&bench.db,
		"ALTER TABLE job_leases RENAME TO job_leases_gone",
	)
	.await;

	sleep(Duration::from_secs(11)).await;
	let failed = snapshot(&handle, "blocked");
	execute(
		&bench.db,
		"ALTER TABLE job_leases_gone RENAME TO job_leases",
	)
	.await;
	sleep(Duration::from_secs(10)).await;
	let recovered = snapshot(&handle, "blocked");

	// The job never started, and that counts as a failure rather than being passed over
	assert_eq!(
		(failed.runs, failed.failures, failed.consecutive_failures),
		(1, 1, 1)
	);
	let error = failed
		.last_run
		.and_then(|run| run.error)
		.unwrap_or_default();
	assert!(
		error.starts_with("cannot take the job's lease:") && error.contains("job_leases"),
		"{error}"
	);
	// What the runner could not write down, it tells whoever listens
	assert_eq!(
		warnings
			.lock()
			.unwrap_or_else(|error| panic!("{error}"))
			.iter()
			.filter(|warning| warning.starts_with("cannot record the run (failed):"))
			.count(),
		1
	);
	// And an interval later it is back to work
	assert_eq!(starts(&log), [20_000]);
	assert_eq!((recovered.runs, recovered.failures), (1, 1));
	assert!(recovered.is_running());
}

#[tokio::test(start_paused = true)]
async fn old_runs_are_pruned() {
	let bench = Bench::new().await;
	let day = 86_400_000_i64;
	// `daily` ran once a day for 40 days; `rare` last ran 300 days ago; `busy` ran 50 times today
	ok(bench
		.db
		.write(move |tx| {
			let mut insert = tx.prepare(
				"INSERT INTO job_runs (owner, job, started_at, ended_at, duration_ms, outcome)
				VALUES ('svc', ?1, ?2, ?2, 0, 'succeeded')",
			)?;
			for days_ago in 1..=40 {
				insert.execute(rusqlite::params!["daily", BASE - days_ago * day])?;
			}
			insert.execute(rusqlite::params!["rare", BASE - 300 * day])?;
			for minutes_ago in 1..=50 {
				insert.execute(rusqlite::params!["busy", BASE - minutes_ago * 60_000])?;
			}
			Ok::<_, DbError>(())
		})
		.await);
	let count = |job: &'static str| {
		let db = bench.db.clone();
		async move {
			ok(db
				.read(move |connection| {
					Ok::<_, DbError>(connection.query_row(
						"SELECT count(*), coalesce(min(ended_at), 0) FROM job_runs WHERE job = ?1",
						[job],
						|row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
					)?)
				})
				.await)
		}
	};
	let retention = RunRetention {
		max_age: Duration::from_hours(30 * 24),
		per_job: 20,
	};
	let mut runner = bench.runner();
	ok(runner.register(job_runs_prune(bench.db.clone(), retention)));
	let handle = ok(runner.start().await);

	let run = ok(ok(handle.trigger(CORE_OWNER, JOB_RUNS_PRUNE))
		.finished()
		.await);

	assert_eq!(run.outcome, Outcome::Succeeded);
	// Older than 30 days: gone, and more than 20 of one job: gone, oldest first
	assert_eq!(count("daily").await, (20, BASE - 20 * day));
	assert_eq!(count("busy").await, (20, BASE - 20 * 60_000));
	// But a job's newest run stays however old it is
	assert_eq!(count("rare").await, (1, BASE - 300 * day));
	assert_eq!(count(JOB_RUNS_PRUNE).await.0, 1);

	// By age alone
	let deleted = ok(prune_runs(&bench.db, BASE - 5 * day, 1000).await);
	assert_eq!(deleted, 15);
	assert_eq!(count("daily").await, (5, BASE - 5 * day));
	assert_eq!(
		number(&bench.db, "SELECT count(*) FROM job_runs").await,
		5 + 20 + 1 + 1
	);
}

#[tokio::test(start_paused = true)]
async fn db_maintenance_backs_up_optimizes_and_checkpoints() {
	let bench = Bench::new().await;
	let backups = bench.db.path().with_file_name("backups");
	let mut runner = bench.runner();
	ok(runner.register(db_maintenance(bench.db.clone(), backups.clone(), 2)));
	let handle = ok(runner.start().await);
	let scheduled = handle.job(CORE_OWNER, DB_MAINTENANCE);

	sleep(Duration::from_secs(90)).await;
	let first = ok(ok(handle.trigger(CORE_OWNER, DB_MAINTENANCE))
		.finished()
		.await);
	for _ in 0..2 {
		sleep(Duration::from_secs(90)).await;
		ok(ok(handle.trigger(CORE_OWNER, DB_MAINTENANCE))
			.finished()
			.await);
	}

	assert_eq!(
		scheduled.map(|job| job.interval),
		Some(Duration::from_hours(24))
	);
	assert_eq!((first.outcome, first.error), (Outcome::Succeeded, None));
	// Named for the runner's clock, and the newest two kept
	let mut names: Vec<String> = ok(std::fs::read_dir(&backups))
		.map(|entry| ok(entry).file_name().to_string_lossy().into_owned())
		.collect();
	names.sort();
	assert_eq!(
		names,
		[backup_name(BASE + 180_000), backup_name(BASE + 270_000)]
	);
}

#[tokio::test]
async fn db_maintenance_folds_the_wal_back_and_keeps_its_own_backup() {
	let dir = TempDir::new();
	let db = dir.db().await;
	let backups = dir.path().join("backups");
	// Backups from a clock that ran ahead: by name, they are all newer than the one about to be made
	ok(std::fs::create_dir(&backups));
	for year in ["2990", "2991", "2992"] {
		ok(std::fs::write(
			backups.join(format!("octarr-{year}-01-01T00-00-00Z.db")),
			"",
		));
	}
	let job = db_maintenance(db.clone(), backups.clone(), 2);

	ok(job.start(JobContext::detached()).await);

	let mut names: Vec<String> = ok(std::fs::read_dir(&backups))
		.map(|entry| ok(entry).file_name().to_string_lossy().into_owned())
		.collect();
	names.sort();
	// The one just made stays, with the newest other
	assert_eq!(names.len(), 2, "{names:?}");
	assert!(
		names[0] < backup_name(crate::db::unix_ms() + 1000),
		"{names:?}"
	);
	assert_eq!(names[1], "octarr-2992-01-01T00-00-00Z.db");
	assert_eq!(
		ok(std::fs::metadata(dir.path().join("octarr.db-wal"))).len(),
		0
	);
}

#[tokio::test(start_paused = true)]
async fn db_maintenance_reports_a_backup_that_failed() {
	let bench = Bench::new().await;
	// A file where the backup directory should be
	let blocked = bench.db.path().with_file_name("backups");
	ok(std::fs::write(&blocked, "not a directory"));
	let mut runner = bench.runner();
	ok(runner.register(db_maintenance(bench.db.clone(), blocked, 2)));
	let handle = ok(runner.start().await);

	let run = ok(ok(handle.trigger(CORE_OWNER, DB_MAINTENANCE))
		.finished()
		.await);

	assert_eq!(run.outcome, Outcome::Failed);
	let error = run.error.unwrap_or_default();
	assert!(error.starts_with("backup: cannot create "), "{error}");
}

#[tokio::test]
async fn a_runner_needs_a_migrated_database() {
	let dir = TempDir::new();
	let db = dir.empty_db().await;

	let refused = err(Runner::new(db).start().await);

	assert!(refused.to_string().contains("job_runs"), "{refused}");
}

#[tokio::test]
async fn jobs_are_checked_when_they_are_registered() {
	let dir = TempDir::new();
	let mut runner = Runner::new(dir.db().await);
	let job = |owner: &str, name: &str| {
		Job::new(owner, name, Duration::from_secs(60), |_| async { Ok(()) })
	};

	ok(runner.register(job("core", "db-maintenance")));
	ok(runner.register(job("healer", "scan")));
	// The same name under another owner is another job
	ok(runner.register(job("downloads", "scan")));
	ok(runner.register(job("healer", "scan2-retry")));

	assert_eq!(
		err(runner.register(job("healer", "scan"))),
		RegisterError::Duplicate {
			owner: "healer".to_owned(),
			name: "scan".to_owned()
		}
	);
	for owner in ["", "Healer", "my_service", "heal er", "9lives"] {
		assert!(
			matches!(
				err(runner.register(job(owner, "scan"))),
				RegisterError::BadOwner { .. }
			),
			"{owner:?}"
		);
	}
	for name in ["", "Scan", "scan_now", "-scan", "2scan", "scan now"] {
		assert!(
			matches!(
				err(runner.register(job("healer", name))),
				RegisterError::BadName { .. }
			),
			"{name:?}"
		);
	}
	let never = Job::new("healer", "never", Duration::ZERO, |_| async { Ok(()) });
	let no_time = job("healer", "no-time").timeout(Duration::ZERO);
	assert!(matches!(
		err(runner.register(never)),
		RegisterError::BadTiming { .. }
	));
	assert!(matches!(
		err(runner.register(no_time)),
		RegisterError::BadTiming { .. }
	));

	let handle = ok(runner.start().await);
	let names: Vec<(String, String)> = handle
		.snapshot()
		.into_iter()
		.map(|job| (job.owner, job.name))
		.collect();
	assert_eq!(
		names,
		[
			("core", "db-maintenance"),
			("downloads", "scan"),
			("healer", "scan"),
			("healer", "scan2-retry")
		]
		.map(|(owner, name)| (owner.to_owned(), name.to_owned()))
	);
	assert!(handle.stop(Duration::ZERO).await.is_clean());
}

#[tokio::test]
async fn a_jobs_function_runs_outside_a_runner_too() {
	let dir = TempDir::new();
	let db = dir.db().await;
	execute(
		&db,
		"INSERT INTO job_runs (owner, job, started_at, ended_at, duration_ms, outcome) VALUES
		('svc', 'old', 1, 1, 0, 'succeeded'), ('svc', 'old', 2, 2, 0, 'succeeded')",
	)
	.await;
	let job = job_runs_prune(db.clone(), RunRetention::default());
	let context = JobContext::detached();

	let before = crate::db::unix_ms();
	let now = context.now_ms();
	ok(job.start(context.clone()).await);

	assert!(!context.stopping().is_stopping());
	assert!((before..=crate::db::unix_ms()).contains(&now));
	assert_eq!((job.owner(), job.name()), (CORE_OWNER, JOB_RUNS_PRUNE));
	assert_eq!(job.interval(), Duration::from_hours(6));
	// The older run is far past thirty days; the newest stays
	assert_eq!(number(&db, "SELECT min(ended_at) FROM job_runs").await, 2);
}

#[tokio::test(start_paused = true)]
async fn sessions_sweep_deletes_what_expired_on_the_runners_clock() {
	use crate::auth::testing::{options, paused_clock};

	let bench = Bench::new().await;
	let auth = ok(crate::auth::Auth::with_clock(bench.db.clone(), options(), paused_clock()).await);
	let hour = 60 * 60 * 1000;
	let rows = format!(
		"INSERT INTO users (id, username, role, created_at) VALUES ('u', 'alex', 'admin', 1);
		INSERT INTO sessions (token_hash, user_id, created_at, last_seen_at, expires_at) VALUES
		('ended', 'u', 1, 1, {BASE}), ('ending', 'u', 1, 1, {later}), ('open', 'u', 1, 1, {far});
		INSERT INTO passkey_challenges (id, purpose, state, session_id, expires_at) VALUES
		('spent', 'authentication', '{{}}', NULL, {BASE}),
		('pending', 'registration', '{{}}', 'open', {later}),
		('fresh', 'authentication', '{{}}', NULL, {far});",
		later = BASE + hour,
		far = BASE + 30 * 24 * hour,
	);
	ok(bench
		.db
		.write(move |tx| Ok::<_, DbError>(tx.execute_batch(&rows)?))
		.await);
	let left = async || {
		(
			number(&bench.db, "SELECT count(*) FROM sessions").await,
			number(&bench.db, "SELECT count(*) FROM passkey_challenges").await,
		)
	};
	let mut runner = bench.runner();
	ok(runner.register(sessions_sweep(auth)));
	let handle = ok(runner.start().await);
	let scheduled = handle.job(CORE_OWNER, SESSIONS_SWEEP);

	let first = ok(ok(handle.trigger(CORE_OWNER, SESSIONS_SWEEP))
		.finished()
		.await);
	let after_first = left().await;
	sleep(Duration::from_hours(1)).await;
	ok(ok(handle.trigger(CORE_OWNER, SESSIONS_SWEEP))
		.finished()
		.await);

	assert_eq!(
		scheduled.map(|job| job.interval),
		Some(Duration::from_hours(1))
	);
	assert_eq!((first.outcome, first.error), (Outcome::Succeeded, None));
	// What had expired by then, and no more
	assert_eq!(after_first, (2, 2));
	assert_eq!(left().await, (1, 1));
	assert!(handle.stop(Duration::ZERO).await.is_clean());
}

#[tokio::test(start_paused = true)]
async fn a_job_that_is_held_back_keeps_its_schedule_and_leaves_no_record() {
	let bench = Bench::new().await;
	let log = Starts::default();
	let active = Arc::new(AtomicBool::new(false));
	let job = {
		let active = Arc::clone(&active);
		working("held", 10 * SECOND, SECOND, &log).when(move || active.load(Ordering::SeqCst))
	};
	let handle = bench.start(job).await;

	// Three turns pass while it is held back
	sleep(35 * SECOND).await;
	let held = starts(&log);
	let refused = ok(handle.trigger("svc", "held")).finished().await;
	let while_held = handle.job("svc", "held");
	let recorded = bench.runs("held").await;
	let leased = bench.lease("held").await;

	active.store(true, Ordering::SeqCst);
	sleep(11 * SECOND).await;
	let resumed = starts(&log);
	let on_request = ok(handle.trigger("svc", "held")).finished().await;

	assert_eq!(held, Vec::<i64>::new());
	assert_eq!(refused, Err(TriggerError::Paused));
	assert_eq!(while_held.as_ref().map(|job| job.runs), Some(0));
	// The schedule goes on: the next turn is known while the job is held back
	assert!(while_held.is_some_and(|job| job.next_run_at.is_some()));
	assert_eq!(recorded, []);
	assert_eq!(leased, None);
	assert_eq!(resumed.len(), 1, "{resumed:?}");
	assert_eq!(on_request.map(|run| run.outcome), Ok(Outcome::Succeeded));
	assert!(handle.stop(Duration::ZERO).await.is_clean());
}
