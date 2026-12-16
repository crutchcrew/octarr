//! The shutdown sequence's budget, and the steps that run last.
//!
//! A container gets a fixed time to stop before it is killed, so every phase of the shutdown has
//! a bound of its own and their sum stays under [`BUDGET`].

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use octarr_core::jobs::STOP_GRACE;
use octarr_core::log;

/// How long requests in flight get to finish once the listener stopped accepting.
pub const DRAIN_REQUESTS: Duration = Duration::from_secs(10);
/// How long stopping the web process takes at most: after SIGTERM it has this minus the
/// supervisor's `KILL_RESERVE` to exit on its own, then it is killed and the rest is for reaping
/// it.
pub const STOP_WEB: Duration = Duration::from_secs(12);
/// How long the jobs still running get to finish once they were told of the shutdown. The ones
/// that don't are cut, and the runner takes up to `STOP_GRACE` more to put that on record.
pub const STOP_JOBS: Duration = Duration::from_secs(2);
/// How long the last steps get, all of them together: stopping the jobs, then what is left of it
/// for closing the database.
pub const LAST_STEPS: Duration = Duration::from_secs(6);
/// The whole shutdown, from the signal to the exit, takes less than this.
pub const BUDGET: Duration = Duration::from_secs(30);

const _: () = assert!(
	DRAIN_REQUESTS.as_secs() + STOP_WEB.as_secs() + LAST_STEPS.as_secs() < BUDGET.as_secs(),
	"the phases of a shutdown must fit its budget"
);

const _: () = assert!(
	STOP_JOBS.as_secs() + STOP_GRACE.as_secs() < LAST_STEPS.as_secs(),
	"stopping the jobs must leave time to close the database"
);

/// A last step could not do what it is for, or the time ran out on it. The log has the details.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unclean;

type Step = Pin<Box<dyn Future<Output = Result<(), Unclean>> + Send>>;

/// What runs last in a shutdown, once no request is open and the web process has exited: closing
/// what the boot opened. A boot step that opens something adds how to close it here, and the
/// steps run in the reverse of that order, so what was opened first is closed last.
#[derive(Default)]
pub struct LastSteps(Vec<(&'static str, Step)>);

impl LastSteps {
	pub fn new() -> Self {
		Self::default()
	}

	/// Adds a step. `name` says what it does, for the log when it doesn't get to finish. A step
	/// that fails says why itself and returns [`Unclean`].
	pub fn add(
		&mut self,
		name: &'static str,
		step: impl Future<Output = Result<(), Unclean>> + Send + 'static,
	) {
		self.0.push((name, Box::pin(step)));
	}

	/// Runs the steps, last added first, all within `within`. The ones the time runs out on are
	/// named and dropped: the process is about to be killed anyway. A step that fails doesn't
	/// keep the ones after it from running.
	///
	/// # Errors
	///
	/// [`Unclean`] when a step failed, ran out of time or never began: the process must not exit
	/// as if everything it opened had been closed.
	pub async fn run(self, within: Duration) -> Result<(), Unclean> {
		let deadline = tokio::time::Instant::now() + within;
		let mut steps = self.0.into_iter().rev();
		let mut outcome = Ok(());

		for (name, step) in steps.by_ref() {
			match tokio::time::timeout_at(deadline, step).await {
				Ok(Ok(())) => {}
				Ok(Err(Unclean)) => outcome = Err(Unclean),
				Err(_) => {
					log::error(format_args!(
						"shutdown: \"{name}\" did not finish within {} s",
						within.as_secs()
					));
					outcome = Err(Unclean);
					break;
				}
			}
		}

		for (name, _) in steps {
			log::error(format_args!(
				"shutdown: \"{name}\" was skipped, out of time"
			));
			outcome = Err(Unclean);
		}

		outcome
	}
}

#[cfg(test)]
mod tests {
	use std::sync::{Arc, Mutex, PoisonError};

	use super::*;

	type Record = Arc<Mutex<Vec<&'static str>>>;

	fn recorded(record: &Record) -> Vec<&'static str> {
		record
			.lock()
			.unwrap_or_else(PoisonError::into_inner)
			.clone()
	}

	/// A step that takes `seconds`, then writes its name down.
	fn step(
		record: &Record,
		name: &'static str,
		seconds: u64,
	) -> impl Future<Output = Result<(), Unclean>> + Send + use<> {
		let record = Arc::clone(record);

		async move {
			tokio::time::sleep(Duration::from_secs(seconds)).await;
			record
				.lock()
				.unwrap_or_else(PoisonError::into_inner)
				.push(name);
			Ok(())
		}
	}

	#[tokio::test(start_paused = true)]
	async fn what_was_opened_first_closes_last() {
		let record = Record::default();
		let mut last = LastSteps::new();
		last.add("database", step(&record, "database", 1));
		last.add("jobs", step(&record, "jobs", 1));
		last.add("services", step(&record, "services", 1));

		let outcome = last.run(LAST_STEPS).await;

		assert_eq!(recorded(&record), ["services", "jobs", "database"]);
		assert_eq!(outcome, Ok(()));
	}

	#[tokio::test(start_paused = true)]
	async fn a_step_that_fails_is_reported_and_the_rest_still_run() {
		let record = Record::default();
		let mut last = LastSteps::new();
		last.add("database", step(&record, "database", 1));
		last.add("jobs", async { Err(Unclean) });
		last.add("services", step(&record, "services", 1));

		let outcome = last.run(LAST_STEPS).await;

		assert_eq!(recorded(&record), ["services", "database"]);
		assert_eq!(outcome, Err(Unclean));
	}

	#[tokio::test(start_paused = true)]
	async fn the_steps_share_one_deadline() {
		let record = Record::default();
		let mut last = LastSteps::new();
		last.add("database", step(&record, "database", 1));
		last.add("jobs", step(&record, "jobs", 5));
		last.add("services", step(&record, "services", 2));
		let started = tokio::time::Instant::now();

		let outcome = last.run(LAST_STEPS).await;

		// The second step ran out of time after four of its five seconds; the third never began
		assert_eq!(recorded(&record), ["services"]);
		assert_eq!(started.elapsed(), LAST_STEPS);
		assert_eq!(outcome, Err(Unclean));
	}

	#[tokio::test(start_paused = true)]
	async fn nothing_to_do_takes_no_time() {
		let started = tokio::time::Instant::now();

		let outcome = LastSteps::new().run(LAST_STEPS).await;

		assert_eq!(started.elapsed(), Duration::ZERO);
		assert_eq!(outcome, Ok(()));
	}
}
