//! The breaker: stops calling an app that keeps failing.
//!
//! Closed, it lets every request through and counts failures in a row. At the threshold it opens
//! and refuses everything until its open time ends. Then it is half-open: one request goes through
//! as a trial. If the trial succeeds the breaker closes, and if it fails the breaker opens again
//! for twice as long, up to a cap.
//!
//! A refused credential opens it at once and for a long time. qBittorrent bans an address after
//! repeated bad logins, so octarr never retries a refused credential in a loop: at most one trial
//! per open time.
//!
//! Requests end in any order, long after they were let through. So the breaker counts its openings
//! and closings as generations and numbers its trials: a request that was let through in an
//! earlier generation says nothing about the app as it is now, and only the trial that is on its
//! way decides whether the breaker closes.

use std::sync::Mutex;
use std::time::Duration;

use serde::Serialize;

use crate::Instant;
use crate::sync::lock;

/// When a breaker opens and for how long.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BreakerConfig {
	/// Failures in a row that open the breaker.
	pub failures_to_open: u32,
	/// The first open time. Each trial that fails doubles it.
	pub open_for: Duration,
	/// The longest open time after failures.
	pub open_for_max: Duration,
	/// The open time after the app refused the credential.
	pub auth_open_for: Duration,
}

impl Default for BreakerConfig {
	fn default() -> Self {
		Self {
			failures_to_open: 5,
			open_for: Duration::from_secs(10),
			open_for_max: Duration::from_secs(300),
			auth_open_for: Duration::from_secs(3600),
		}
	}
}

/// The state of a breaker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BreakerState {
	/// Requests go through.
	Closed,
	/// Requests are refused until the open time ends.
	Open,
	/// The open time ended: one trial request goes through.
	HalfOpen,
}

/// A breaker at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BreakerSnapshot {
	/// The state.
	pub state: BreakerState,
	/// When the next request is let through, while the breaker is not closed.
	pub next_attempt: Option<Instant>,
	/// Failures in a row since the last success.
	pub consecutive_failures: u32,
	/// Whether a refused credential opened it.
	pub refused_credential: bool,
}

/// What a request told the breaker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
	/// The app answered. A client error such as 404 counts: the app is up.
	Success,
	/// The app could not be reached, did not answer in time, or answered with a server error.
	Failure,
	/// The app refused the credential.
	Refused,
}

#[derive(Debug, Default)]
struct State {
	failures: u32,
	/// Times in a row the breaker opened without a success in between.
	trips: u32,
	open_until: Option<Instant>,
	/// The number of the half-open trial that is on its way.
	trial: Option<u64>,
	/// Trials let through so far, to number the next one.
	trials: u64,
	/// Goes up each time the breaker opens or closes.
	generation: u64,
	refused: bool,
}

/// One tentacle's breaker.
#[derive(Debug)]
pub struct Breaker {
	config: BreakerConfig,
	state: Mutex<State>,
}

impl Breaker {
	/// A closed breaker.
	#[must_use]
	pub fn new(config: BreakerConfig) -> Self {
		Self {
			config,
			state: Mutex::new(State::default()),
		}
	}

	/// Asks to send one request. `Err` holds the time to try again at.
	///
	/// The [`Admission`] must be told how the request ended. Dropped without that (the caller
	/// stopped waiting), it gives a half-open trial back, so the breaker cannot get stuck.
	pub fn admit(&self) -> Result<Admission<'_>, Instant> {
		let mut state = lock(&self.state);
		let now = Instant::now();

		let Some(until) = state.open_until else {
			return Ok(Admission {
				breaker: self,
				generation: state.generation,
				trial: None,
				recorded: false,
			});
		};

		if now < until {
			return Err(until);
		}

		if state.trial.is_some() {
			// The trial has not come back yet. It decides, so everyone else waits a moment.
			return Err(now + Duration::from_secs(1));
		}

		state.trials += 1;
		state.trial = Some(state.trials);

		Ok(Admission {
			breaker: self,
			generation: state.generation,
			trial: state.trial,
			recorded: false,
		})
	}

	/// The breaker as it stands.
	#[must_use]
	pub fn snapshot(&self) -> BreakerSnapshot {
		let state = lock(&self.state);
		let now = Instant::now();

		let (kind, next_attempt) = match state.open_until {
			None => (BreakerState::Closed, None),
			Some(until) if now < until => (BreakerState::Open, Some(until)),
			Some(until) => (BreakerState::HalfOpen, Some(until)),
		};

		BreakerSnapshot {
			state: kind,
			next_attempt,
			consecutive_failures: state.failures,
			refused_credential: state.refused,
		}
	}

	fn record(&self, admission: &Admission<'_>, signal: Signal) {
		let mut state = lock(&self.state);
		let now = Instant::now();
		let current = admission.generation == state.generation;
		let trial = Self::release(&mut state, admission);

		match signal {
			// A refusal is never out of date: the credential is the same one
			Signal::Refused => {
				state.failures = state.failures.saturating_add(1);
				state.refused = true;
				self.open(&mut state, now);
			}
			// Let through before the breaker last opened or closed. Whatever it found, the
			// breaker has decided since on newer answers
			_ if !current => {}
			Signal::Success => {
				if state.open_until.is_none() {
					state.failures = 0;
				} else if trial {
					*state = State {
						trials: state.trials,
						generation: state.generation + 1,
						..State::default()
					};
				}
			}
			Signal::Failure => {
				state.failures = state.failures.saturating_add(1);

				let opens = match state.open_until {
					None => state.failures >= self.config.failures_to_open,
					Some(_) => trial,
				};

				if opens {
					self.open(&mut state, now);
				}
			}
		}
	}

	/// Opens the breaker, or opens it again, from `now`. A trial that is still on its way no
	/// longer decides anything: the open time that starts here gets a trial of its own.
	fn open(&self, state: &mut State, now: Instant) {
		state.trips = state.trips.saturating_add(1);
		state.open_until = Some(now + self.open_time(state));
		state.trial = None;
		state.generation += 1;
	}

	/// Frees the trial's place if `admission` is the trial that is on its way, and says whether
	/// it was.
	fn release(state: &mut State, admission: &Admission<'_>) -> bool {
		let current = admission.trial.is_some() && admission.trial == state.trial;

		if current {
			state.trial = None;
		}

		current
	}

	/// The open time after `state.trips` trips: doubled each time, up to the cap. A breaker that
	/// a refused credential opened keeps the long time until a request succeeds.
	fn open_time(&self, state: &State) -> Duration {
		if state.refused {
			return self.config.auth_open_for;
		}

		let doublings = state.trips.saturating_sub(1).min(16);
		let factor = 1_u32 << doublings;

		self.config
			.open_for
			.saturating_mul(factor)
			.min(self.config.open_for_max)
	}
}

/// Leave to send one request, from [`Breaker::admit`].
#[derive(Debug)]
pub struct Admission<'a> {
	breaker: &'a Breaker,
	/// The breaker's generation when the request was let through.
	generation: u64,
	/// The trial's number, when the request is a half-open trial.
	trial: Option<u64>,
	recorded: bool,
}

impl Admission<'_> {
	/// Tells the breaker how the request ended.
	pub fn record(mut self, signal: Signal) {
		self.recorded = true;
		self.breaker.record(&self, signal);
	}
}

impl Drop for Admission<'_> {
	fn drop(&mut self) {
		if !self.recorded {
			Breaker::release(&mut lock(&self.breaker.state), self);
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn config() -> BreakerConfig {
		BreakerConfig {
			failures_to_open: 3,
			open_for: Duration::from_secs(10),
			open_for_max: Duration::from_secs(35),
			auth_open_for: Duration::from_secs(3600),
		}
	}

	/// Sends one request through `breaker` that ends with `signal`. `false` if it was refused.
	fn send(breaker: &Breaker, signal: Signal) -> bool {
		breaker
			.admit()
			.map(|admission| admission.record(signal))
			.is_ok()
	}

	#[tokio::test(start_paused = true)]
	async fn opens_after_failures_in_a_row() {
		let breaker = Breaker::new(config());

		send(&breaker, Signal::Failure);
		send(&breaker, Signal::Failure);
		let before = breaker.snapshot();
		send(&breaker, Signal::Failure);
		let after = breaker.snapshot();

		assert_eq!(before.state, BreakerState::Closed);
		assert_eq!(before.consecutive_failures, 2);
		assert_eq!(after.state, BreakerState::Open);
		assert_eq!(
			after.next_attempt,
			Some(Instant::now() + Duration::from_secs(10))
		);
		assert!(!send(&breaker, Signal::Success));
	}

	#[tokio::test(start_paused = true)]
	async fn a_success_resets_the_count() {
		let breaker = Breaker::new(config());

		send(&breaker, Signal::Failure);
		send(&breaker, Signal::Failure);
		send(&breaker, Signal::Success);
		send(&breaker, Signal::Failure);
		send(&breaker, Signal::Failure);

		assert_eq!(breaker.snapshot().state, BreakerState::Closed);
		assert_eq!(breaker.snapshot().consecutive_failures, 2);
	}

	#[tokio::test(start_paused = true)]
	async fn lets_one_trial_through_when_half_open() {
		let breaker = Breaker::new(config());
		for _ in 0..3 {
			send(&breaker, Signal::Failure);
		}

		tokio::time::advance(Duration::from_secs(10)).await;
		let half_open = breaker.snapshot().state;
		let trial = breaker.admit();
		let second = breaker.admit().is_ok();

		assert_eq!(half_open, BreakerState::HalfOpen);
		assert!(trial.is_ok());
		assert!(!second);
	}

	#[tokio::test(start_paused = true)]
	async fn closes_when_the_trial_succeeds() {
		let breaker = Breaker::new(config());
		for _ in 0..3 {
			send(&breaker, Signal::Failure);
		}

		tokio::time::advance(Duration::from_secs(10)).await;
		let sent = send(&breaker, Signal::Success);

		assert!(sent);
		assert_eq!(breaker.snapshot().state, BreakerState::Closed);
		assert_eq!(breaker.snapshot().next_attempt, None);
		assert_eq!(breaker.snapshot().consecutive_failures, 0);
	}

	#[tokio::test(start_paused = true)]
	async fn stays_open_longer_each_time_the_trial_fails() {
		let breaker = Breaker::new(config());
		for _ in 0..3 {
			send(&breaker, Signal::Failure);
		}
		let mut open_times = Vec::new();

		for _ in 0..4 {
			let until = breaker.snapshot().next_attempt.unwrap_or_else(Instant::now);
			tokio::time::advance(until - Instant::now()).await;
			send(&breaker, Signal::Failure);
			let next = breaker.snapshot().next_attempt.unwrap_or_else(Instant::now);
			open_times.push(next - Instant::now());
		}

		// 10 s doubled each time and capped at 35 s
		assert_eq!(
			open_times,
			[20, 35, 35, 35].map(Duration::from_secs),
			"the first open time was 10 s"
		);
	}

	#[tokio::test(start_paused = true)]
	async fn a_dropped_trial_does_not_block_the_next_one() {
		let breaker = Breaker::new(config());
		for _ in 0..3 {
			send(&breaker, Signal::Failure);
		}
		tokio::time::advance(Duration::from_secs(10)).await;

		drop(breaker.admit());
		let next = breaker.admit().is_ok();

		assert!(next);
	}

	#[tokio::test(start_paused = true)]
	async fn a_refused_credential_opens_it_at_once_and_for_long() {
		let breaker = Breaker::new(config());

		send(&breaker, Signal::Refused);
		let snapshot = breaker.snapshot();

		assert_eq!(snapshot.state, BreakerState::Open);
		assert!(snapshot.refused_credential);
		assert_eq!(
			snapshot.next_attempt,
			Some(Instant::now() + Duration::from_secs(3600))
		);
	}

	#[tokio::test(start_paused = true)]
	async fn never_retries_a_refused_credential_in_a_loop() {
		let breaker = Breaker::new(config());
		send(&breaker, Signal::Refused);
		let mut sent = 0;

		// A caller that asks every second for three hours
		for _ in 0..(3 * 3600) {
			tokio::time::advance(Duration::from_secs(1)).await;
			if send(&breaker, Signal::Refused) {
				sent += 1;
			}
		}

		assert_eq!(sent, 3, "one trial per hour");
		assert_eq!(breaker.snapshot().state, BreakerState::Open);
	}

	#[tokio::test(start_paused = true)]
	async fn a_late_success_does_not_clear_a_refused_credential() -> Result<(), Instant> {
		let breaker = Breaker::new(config());
		let slow = breaker.admit()?;

		send(&breaker, Signal::Refused);
		let refused = breaker.snapshot();
		tokio::time::advance(Duration::from_secs(5)).await;
		slow.record(Signal::Success);

		assert_eq!(breaker.snapshot(), refused);
		assert_eq!(refused.state, BreakerState::Open);
		assert!(refused.refused_credential);
		assert!(!send(&breaker, Signal::Success));
		Ok(())
	}

	#[tokio::test(start_paused = true)]
	async fn an_answer_from_before_the_breaker_opened_and_closed_counts_for_nothing()
	-> Result<(), Instant> {
		let breaker = Breaker::new(config());
		let slow_success = breaker.admit()?;
		let slow_failure = breaker.admit()?;
		for _ in 0..3 {
			send(&breaker, Signal::Failure);
		}
		tokio::time::advance(Duration::from_secs(10)).await;
		let closed_again = send(&breaker, Signal::Success);
		send(&breaker, Signal::Failure);
		send(&breaker, Signal::Failure);

		slow_success.record(Signal::Success);
		let after_success = breaker.snapshot();
		slow_failure.record(Signal::Failure);
		let after_failure = breaker.snapshot();

		assert!(closed_again);
		assert_eq!(after_success.consecutive_failures, 2);
		assert_eq!(after_failure.consecutive_failures, 2);
		assert_eq!(after_failure.state, BreakerState::Closed);
		Ok(())
	}

	#[tokio::test(start_paused = true)]
	async fn an_earlier_trial_that_ends_late_does_not_close_the_breaker() -> Result<(), Instant> {
		let breaker = Breaker::new(config());
		let slow = breaker.admit()?;
		for _ in 0..3 {
			send(&breaker, Signal::Failure);
		}
		tokio::time::advance(Duration::from_secs(10)).await;
		let earlier = breaker.admit()?;
		// A request from before the breaker opened is refused while the first trial is out
		slow.record(Signal::Refused);
		tokio::time::advance(Duration::from_secs(3600)).await;
		let newer = breaker.admit()?;

		earlier.record(Signal::Success);
		let after_earlier = breaker.snapshot();
		let third = breaker.admit().is_ok();
		newer.record(Signal::Success);

		assert_eq!(after_earlier.state, BreakerState::HalfOpen);
		assert!(after_earlier.refused_credential);
		assert!(!third, "the newer trial still holds the one place");
		assert_eq!(breaker.snapshot().state, BreakerState::Closed);
		Ok(())
	}

	#[tokio::test(start_paused = true)]
	async fn an_earlier_trial_that_is_dropped_late_does_not_free_the_newer_one()
	-> Result<(), Instant> {
		let breaker = Breaker::new(config());
		let slow = breaker.admit()?;
		for _ in 0..3 {
			send(&breaker, Signal::Failure);
		}
		tokio::time::advance(Duration::from_secs(10)).await;
		let earlier = breaker.admit()?;
		slow.record(Signal::Refused);
		tokio::time::advance(Duration::from_secs(3600)).await;
		let newer = breaker.admit()?;

		drop(earlier);
		let third = breaker.admit().is_ok();
		drop(newer);
		let fourth = breaker.admit().is_ok();

		assert!(!third, "the newer trial still holds the one place");
		assert!(
			fourth,
			"the place is free once the newer trial gave it back"
		);
		Ok(())
	}

	#[tokio::test(start_paused = true)]
	async fn a_late_failure_does_not_extend_an_open_breaker() {
		let breaker = Breaker::new(config());
		let late = breaker.admit();
		for _ in 0..3 {
			send(&breaker, Signal::Failure);
		}
		let opened = breaker.snapshot().next_attempt;

		tokio::time::advance(Duration::from_secs(5)).await;
		if let Ok(admission) = late {
			admission.record(Signal::Failure);
		}

		assert_eq!(breaker.snapshot().next_attempt, opened);
	}
}
