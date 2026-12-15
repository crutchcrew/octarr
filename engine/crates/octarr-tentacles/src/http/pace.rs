//! Pacing: at most so many requests to one tentacle in any window, held at the moment each is
//! sent.
//!
//! A caller that must keep to a request budget runs its reads inside [`paced`]. Every request
//! sent in it, each page of a paged read and each retry included, first takes a place in its
//! tentacle's window; when the window is full it waits until the oldest place frees, and when
//! that would be past the scope's horizon it is not sent at all and fails as a timeout. A load
//! the cache starts for a paced caller is paced too: the cache carries the scope into the task it
//! loads in.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

use crate::health::TentacleId;

/// The clock a [`Pacer`] keeps its windows by, in milliseconds.
pub trait PaceClock: Send + Sync + 'static {
	/// Now.
	fn now_ms(&self) -> i64;

	/// Resolves once [`PaceClock::now_ms`] has reached `at_ms`.
	fn sleep_until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send>>;
}

/// tokio's monotonic clock, in milliseconds since the pacer was made. A wall clock that is set
/// forward or back moves neither a window nor a wait.
#[derive(Debug, Clone, Copy)]
pub struct MonotonicClock {
	start: Instant,
}

impl MonotonicClock {
	/// A clock that reads zero now.
	#[must_use]
	pub fn new() -> Self {
		Self {
			start: Instant::now(),
		}
	}
}

impl Default for MonotonicClock {
	fn default() -> Self {
		Self::new()
	}
}

impl PaceClock for MonotonicClock {
	fn now_ms(&self) -> i64 {
		i64::try_from(self.start.elapsed().as_millis()).unwrap_or(i64::MAX)
	}

	fn sleep_until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send>> {
		let after = Duration::from_millis(u64::try_from(at_ms).unwrap_or(0));
		Box::pin(tokio::time::sleep_until(self.start + after))
	}
}

/// What one tentacle has sent in its window, and, when the pacer keeps one, every send.
#[derive(Debug, Default)]
struct Sent {
	window: VecDeque<i64>,
	log: Vec<i64>,
	total: u64,
}

struct Inner {
	per_window: usize,
	window_ms: i64,
	clock: Arc<dyn PaceClock>,
	keeps_log: bool,
	sent: Mutex<HashMap<TentacleId, Sent>>,
}

/// Windows of requests per tentacle. Clone it freely: the clones share the windows.
#[derive(Clone)]
pub struct Pacer {
	inner: Arc<Inner>,
}

impl std::fmt::Debug for Pacer {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		formatter
			.debug_struct("Pacer")
			.field("per_window", &self.inner.per_window)
			.field("window_ms", &self.inner.window_ms)
			.finish_non_exhaustive()
	}
}

impl Pacer {
	/// At most `per_window` requests to each tentacle in any `window`, by tokio's monotonic
	/// clock.
	#[must_use]
	pub fn new(per_window: usize, window: Duration) -> Self {
		Self::with_clock(per_window, window, Arc::new(MonotonicClock::new()), false)
	}

	/// [`Pacer::new`] by `clock`; with `keeps_log` it remembers when every request was sent, for
	/// [`Pacer::sent`].
	#[must_use]
	pub fn with_clock(
		per_window: usize,
		window: Duration,
		clock: Arc<dyn PaceClock>,
		keeps_log: bool,
	) -> Self {
		Self {
			inner: Arc::new(Inner {
				per_window: per_window.max(1),
				window_ms: i64::try_from(window.as_millis()).unwrap_or(i64::MAX),
				clock,
				keeps_log,
				sent: Mutex::new(HashMap::new()),
			}),
		}
	}

	/// When each request to `id` was sent, oldest first. Empty unless the pacer keeps a log.
	#[must_use]
	pub fn sent(&self, id: &TentacleId) -> Vec<i64> {
		self.lock()
			.get(id)
			.map_or_else(Vec::new, |sent| sent.log.clone())
	}

	/// How many requests the pacer let through, to every tentacle, since it was made.
	#[must_use]
	pub fn total(&self) -> u64 {
		self.lock().values().map(|sent| sent.total).sum()
	}

	/// The pacer's clock, now.
	#[must_use]
	pub fn now_ms(&self) -> i64 {
		self.inner.clock.now_ms()
	}

	fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<TentacleId, Sent>> {
		self.inner
			.sent
			.lock()
			.unwrap_or_else(PoisonError::into_inner)
	}

	/// Takes a place in `id`'s window, waiting for one to free if it must. `false` when the
	/// place would only free after `horizon_ms`: the request is then not to be sent.
	async fn admit(&self, id: &TentacleId, horizon_ms: i64) -> bool {
		loop {
			let now = self.inner.clock.now_ms();
			let free_at = {
				let mut all = self.lock();
				let sent = all.entry(id.clone()).or_default();
				while sent
					.window
					.front()
					.is_some_and(|at| now - *at >= self.inner.window_ms)
				{
					sent.window.pop_front();
				}
				if sent.window.len() < self.inner.per_window {
					sent.window.push_back(now);
					sent.total += 1;
					if self.inner.keeps_log {
						sent.log.push(now);
					}
					return true;
				}
				sent.window
					.front()
					.map_or(now, |oldest| oldest.saturating_add(self.inner.window_ms))
			};
			if free_at > horizon_ms {
				return false;
			}
			self.inner.clock.sleep_until(free_at).await;
		}
	}
}

/// The pacing a scope of [`paced`] runs under.
#[derive(Debug, Clone)]
pub struct Pace {
	pub pacer: Pacer,
	/// The latest moment, on the pacer's clock, a request may wait for.
	pub horizon_ms: i64,
	/// How long one exchange may take once its turn came, within the caller's deadline: the
	/// caller's deadline leaves room for the waits, and this keeps an app that hangs to the
	/// budget of one request.
	pub per_request: Duration,
}

tokio::task_local! {
	static PACE: Pace;
}

/// Runs `future` with every request it sends paced by `pace`.
pub async fn paced<F: Future>(pace: Pace, future: F) -> F::Output {
	PACE.scope(pace, future).await
}

/// The pacing of the running task, for a task it starts to carry on.
pub(crate) fn current() -> Option<Pace> {
	PACE.try_with(Clone::clone).ok()
}

/// Runs `future` under `pace` when there is one.
pub(crate) async fn carried<F: Future>(pace: Option<Pace>, future: F) -> F::Output {
	match pace {
		Some(pace) => PACE.scope(pace, future).await,
		None => future.await,
	}
}

/// Takes a place for a request to `id` under the running task's pacing, if any, and gives the
/// longest its exchange may then take. `None` when the request must not be sent.
pub(crate) async fn admit(id: &TentacleId) -> Option<Option<Duration>> {
	match current() {
		Some(pace) => pace
			.pacer
			.admit(id, pace.horizon_ms)
			.await
			.then_some(Some(pace.per_request)),
		None => Some(None),
	}
}

#[cfg(test)]
mod tests {
	use std::sync::atomic::{AtomicI64, Ordering};

	use super::*;
	use crate::health::Kind;

	/// A clock that moves only when it is slept on, or told to.
	#[derive(Default)]
	struct Stepped(AtomicI64);

	impl PaceClock for Stepped {
		fn now_ms(&self) -> i64 {
			self.0.load(Ordering::Relaxed)
		}

		fn sleep_until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send>> {
			self.0.fetch_max(at_ms, Ordering::Relaxed);
			Box::pin(std::future::ready(()))
		}
	}

	#[tokio::test]
	async fn no_window_holds_more_than_its_requests_and_a_wait_past_the_horizon_sends_nothing() {
		let clock = Arc::new(Stepped::default());
		let pacer = Pacer::with_clock(6, Duration::from_mins(1), clock.clone(), true);
		let id = TentacleId::new(Kind::Sonarr, "sonarr");
		let other = TentacleId::new(Kind::Radarr, "radarr");

		let mut admitted = 0;
		for _ in 0..18 {
			if pacer.admit(&id, 150_000).await {
				admitted += 1;
			}
		}
		// Each tentacle has a window of its own
		assert!(pacer.admit(&other, 0).await);

		let sent = pacer.sent(&id);
		assert_eq!(admitted, 18);
		assert_eq!(sent.len(), 18);
		for (at, first) in sent.iter().enumerate() {
			let within = sent
				.iter()
				.skip(at)
				.take_while(|later| **later - first < 60_000)
				.count();
			assert!(within <= 6, "{sent:?}");
		}
		assert_eq!(sent.last(), Some(&120_000));

		// The window is full until 180 s; a horizon before that sends nothing and waits for
		// nothing
		assert!(!pacer.admit(&id, 179_999).await);
		assert_eq!(clock.now_ms(), 120_000);
		assert_eq!(pacer.sent(&id).len(), 18);
	}

	/// The windows run on tokio's clock: a seventh request waits exactly the minute the first
	/// one's place takes to free, and a paused clock moved on by hand is all it waits for.
	#[tokio::test(start_paused = true)]
	async fn the_windows_are_kept_by_the_monotonic_clock() {
		let pacer = Pacer::new(6, Duration::from_mins(1));
		let id = TentacleId::new(Kind::Sonarr, "sonarr");
		let started = Instant::now();
		let horizon = pacer.now_ms() + 120_000;

		for _ in 0..6 {
			assert!(pacer.admit(&id, horizon).await);
		}
		assert_eq!(started.elapsed(), Duration::ZERO);
		// A clock read off the wall would never see the minute pass, and wait on and on
		let seventh =
			tokio::time::timeout(Duration::from_mins(10), pacer.admit(&id, horizon)).await;
		assert_eq!(seventh, Ok(true));
		assert_eq!(started.elapsed(), Duration::from_mins(1));
		assert_eq!(pacer.now_ms(), 60_000);
		// The window is full again until two minutes in, past a horizon of 90 s
		for _ in 0..5 {
			assert!(pacer.admit(&id, horizon).await);
		}
		assert!(!pacer.admit(&id, pacer.now_ms() + 30_000).await);
		assert_eq!(started.elapsed(), Duration::from_mins(1));
	}
}
