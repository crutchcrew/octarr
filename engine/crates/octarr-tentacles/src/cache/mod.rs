//! A tentacle's cache.
//!
//! A [`Cache`] is built around one loader, the function that reads a value from the app, and
//! gives the rest:
//!
//! - **Keyed, with a time to live.** [`Cache::get`] returns the kept value while it is fresh and
//!   loads it again after that.
//! - **Single-flight.** Callers that ask for one key at the same time share one request. So do
//!   two services that ask for the same data. The request belongs to the cache, not to the caller
//!   that happened to start it: it runs in a task of its own until the deadline that caller gave,
//!   and its result is kept and announced even when every caller has stopped waiting. A key never
//!   has two requests on their way: a caller that asks after an invalidation waits for the one
//!   that is, and then shares a new one.
//! - **Change notifications.** Every key has a version counter that goes up when its value, or the
//!   error in place of it, changes. [`Cache::changes`] gives a receiver to await it on.
//! - **A poller that runs only while someone subscribes.** [`Cache::subscribe`] keeps a key fresh
//!   on a timer, and the timer stops when the last [`Subscription`] is dropped: the downloads page
//!   polls a client only while it is open. The poller goes through [`Cache::get`], so it makes no
//!   request while something else keeps the value fresh. It keeps the shortest interval a living
//!   subscription asked for, counted from its last poll, also when that changes while it sleeps.
//!
//! A tentacle holds one cache per kind of data, with `()` as the key when there is only one value.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout_at};

use crate::http::Error;
use crate::sync::lock;
use crate::{BoxFuture, Instant};

/// How long a poll may take when the cache was not told otherwise.
const DEFAULT_POLL_TIMEOUT: Duration = Duration::from_secs(15);

/// Past this many keys, a new key first drops the ones nobody uses any more.
const PRUNE_ABOVE: usize = 64;

type Loader<K, V> = dyn Fn(&K, Instant) -> BoxFuture<'static, Result<V, Error>> + Send + Sync;

/// What the cache holds for one key.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry<V> {
	/// The last value that was loaded, fresh or not.
	pub value: Option<V>,
	/// The error of the last load, if it failed. The value before it is kept beside it.
	pub error: Option<Error>,
	/// When the value was loaded.
	pub loaded_at: Option<Instant>,
}

impl<V> Default for Entry<V> {
	fn default() -> Self {
		Self {
			value: None,
			error: None,
			loaded_at: None,
		}
	}
}

/// Counters of one cache, for the head to turn into metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheStats {
	/// Keys the cache holds.
	pub keys: usize,
	/// Times the loader ran: the requests the cache made.
	pub loads: u64,
	/// Pollers running now.
	pub pollers: usize,
}

struct Poller {
	/// The interval each live subscription asked for, in milliseconds, by the subscription's
	/// number.
	intervals: Vec<(u64, u64)>,
	/// Subscriptions so far, to number the next one.
	joined: u64,
	/// The shortest of `intervals`, in milliseconds. The task waits that long between two polls,
	/// and watches it: a change reaches the task in the middle of a wait.
	every: watch::Sender<u64>,
	task: JoinHandle<()>,
}

impl Poller {
	/// Adds a subscription that asks for `millis` and returns its number.
	fn join(&mut self, millis: u64) -> u64 {
		self.joined += 1;
		self.intervals.push((self.joined, millis));
		self.pace();

		self.joined
	}

	/// Takes the subscription `number` out. `true` when it was the last one.
	fn leave(&mut self, number: u64) -> bool {
		self.intervals.retain(|(joined, _)| *joined != number);
		self.pace();

		self.intervals.is_empty()
	}

	/// Sets the task's interval to the shortest one a live subscription asked for.
	fn pace(&self) {
		if let Some(shortest) = self.intervals.iter().map(|(_, millis)| *millis).min() {
			self.every.send_replace(shortest);
		}
	}
}

/// What a load ended with, once it has ended.
type Landed<V> = Option<Result<V, Error>>;

/// A load on its way.
struct Flight<V> {
	/// The epoch the load began under.
	epoch: u64,
	result: watch::Receiver<Landed<V>>,
}

struct State<V> {
	entry: Entry<V>,
	fresh_until: Option<Instant>,
	/// Goes up when the value is invalidated. A load that began under an earlier epoch may hold
	/// what the app had before the write that invalidated it.
	epoch: u64,
	/// The epoch of the load that gave `entry`.
	loaded_under: u64,
	/// The load on its way, if there is one. A key has one at a time.
	flight: Option<Flight<V>>,
}

struct Slot<V> {
	state: Mutex<State<V>>,
	version: watch::Sender<u64>,
	poller: Mutex<Option<Poller>>,
}

impl<V: Clone + PartialEq> Slot<V> {
	fn new() -> Self {
		Self {
			state: Mutex::new(State {
				entry: Entry::default(),
				fresh_until: None,
				epoch: 0,
				loaded_under: 0,
				flight: None,
			}),
			version: watch::Sender::new(0),
			poller: Mutex::new(None),
		}
	}

	/// Keeps the result of the load that began under `epoch`, and tells the watchers when it
	/// differs from what was kept.
	fn store(&self, ttl: Duration, epoch: u64, result: &Result<V, Error>) {
		let mut state = lock(&self.state);
		let now = Instant::now();

		if state
			.flight
			.as_ref()
			.is_some_and(|flight| flight.epoch == epoch)
		{
			state.flight = None;
		}

		// A load that began later has already landed: this result is older than what is kept
		if epoch < state.loaded_under {
			return;
		}

		state.loaded_under = epoch;

		let changed = match result {
			Ok(value) => {
				let changed =
					state.entry.error.is_some() || state.entry.value.as_ref() != Some(value);

				state.entry = Entry {
					value: Some(value.clone()),
					error: None,
					loaded_at: Some(now),
				};
				// Invalidated while this load was on its way: the value may predate the write
				// that invalidated it, so it is kept but not trusted
				state.fresh_until = (state.epoch == epoch).then(|| now + ttl);
				changed
			}
			Err(error) => {
				let changed = state.entry.error.as_ref() != Some(error);

				state.entry.error = Some(error.clone());
				state.fresh_until = None;
				changed
			}
		};

		drop(state);

		if changed {
			self.version.send_modify(|version| *version += 1);
		}
	}

	fn fresh(state: &State<V>) -> Option<V> {
		let until = state.fresh_until?;

		if Instant::now() < until {
			state.entry.value.clone()
		} else {
			None
		}
	}
}

/// The end of one load. It keeps and announces the result, and when the load's task ends any
/// other way it does that with an error, so nobody waits for a load that is gone.
struct Landing<V: Clone + PartialEq> {
	slot: Arc<Slot<V>>,
	ttl: Duration,
	epoch: u64,
	publish: watch::Sender<Landed<V>>,
	landed: bool,
}

impl<V: Clone + PartialEq> Landing<V> {
	fn land(&mut self, result: Result<V, Error>) {
		self.landed = true;
		self.slot.store(self.ttl, self.epoch, &result);
		self.publish.send_replace(Some(result));
	}
}

impl<V: Clone + PartialEq> Drop for Landing<V> {
	fn drop(&mut self) {
		if !self.landed {
			self.land(Err(cut_short()));
		}
	}
}

/// The error of a load that ended without a result: its task was cut short.
fn cut_short() -> Error {
	Error::Reset("the load stopped before it gave a result".to_owned())
}

struct Inner<K, V> {
	ttl: Duration,
	poll_timeout: Duration,
	loader: Box<Loader<K, V>>,
	slots: Mutex<HashMap<K, Arc<Slot<V>>>>,
	loads: AtomicU64,
}

/// A keyed cache over one loader. Cheap to clone, and clones share everything.
pub struct Cache<K, V> {
	inner: Arc<Inner<K, V>>,
}

impl<K, V> Clone for Cache<K, V> {
	fn clone(&self) -> Self {
		Self {
			inner: Arc::clone(&self.inner),
		}
	}
}

impl<K, V> std::fmt::Debug for Cache<K, V> {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Cache")
			.field("ttl", &self.inner.ttl)
			.finish_non_exhaustive()
	}
}

impl<K, V> Cache<K, V>
where
	K: Clone + Eq + Hash + Send + Sync + 'static,
	V: Clone + PartialEq + Send + Sync + 'static,
{
	/// A cache whose values stay fresh for `ttl`. `loader` reads the value of a key from the app
	/// and must finish by the deadline it is given.
	pub fn new(
		ttl: Duration,
		loader: impl Fn(&K, Instant) -> BoxFuture<'static, Result<V, Error>> + Send + Sync + 'static,
	) -> Self {
		Self {
			inner: Arc::new(Inner {
				ttl,
				poll_timeout: DEFAULT_POLL_TIMEOUT,
				loader: Box::new(loader),
				slots: Mutex::new(HashMap::new()),
				loads: AtomicU64::new(0),
			}),
		}
	}

	/// The same cache with `timeout` as the deadline of each poll. Only for a cache that was just
	/// built: a clone keeps the old one.
	#[must_use]
	pub fn with_poll_timeout(mut self, timeout: Duration) -> Self {
		if let Some(inner) = Arc::get_mut(&mut self.inner) {
			inner.poll_timeout = timeout;
		}

		self
	}

	/// The value of `key`: the kept one while it is fresh, otherwise a newly loaded one. Callers
	/// that ask while a load is on its way wait for it and share its result, an error included.
	///
	/// `deadline` is how long this caller waits. A caller that starts a load also gives the load
	/// its deadline, and the load runs until then whether or not the caller keeps waiting. A
	/// deadline that has already passed starts nothing.
	///
	/// A caller that asks after an [`Cache::invalidate`], while a load from before it is still on
	/// its way, waits for that load to end, does not take its result, and shares the next one.
	///
	/// Must be called inside a tokio runtime.
	pub async fn get(&self, key: &K, deadline: Instant) -> Result<V, Error> {
		let slot = self.slot(key);

		loop {
			let (mut result, mine) = {
				let mut state = lock(&slot.state);

				if let Some(value) = Slot::fresh(&state) {
					return Ok(value);
				}

				if deadline <= Instant::now() {
					return Err(Error::Timeout);
				}

				match &state.flight {
					// A load that began before an invalidation may hold what the app had before
					// it. It answers the callers that asked before, not this one, and it stays
					// the key's one load until it ends
					Some(flight) => (flight.result.clone(), flight.epoch == state.epoch),
					None => (self.start(&slot, &mut state, key, deadline), true),
				}
			};

			let landed = timeout_at(deadline, result.wait_for(Option::is_some)).await;

			if mine || landed.is_err() {
				return match landed {
					Ok(Ok(landed)) => landed.clone().unwrap_or_else(|| Err(cut_short())),
					Ok(Err(_)) => Err(cut_short()),
					Err(_) => Err(Error::Timeout),
				};
			}
		}
	}

	/// What the cache holds for `key` now, without a request.
	#[must_use]
	pub fn peek(&self, key: &K) -> Entry<V> {
		let slot = lock(&self.inner.slots).get(key).cloned();

		slot.map_or_else(Entry::default, |slot| lock(&slot.state).entry.clone())
	}

	/// The value of `key` while it is fresh: loaded within its time to live and not invalidated
	/// since. `None` otherwise. Sends nothing.
	#[must_use]
	pub fn fresh(&self, key: &K) -> Option<V> {
		let slot = lock(&self.inner.slots).get(key).cloned()?;
		let state = lock(&slot.state);

		Slot::fresh(&state)
	}

	/// The value of `key` as the app has it now: marks it stale, then [`Cache::get`]s it. For a
	/// read a write is checked against, where a kept copy could be out of date. The load is kept
	/// for the next [`Cache::get`], and callers that ask at once share it.
	///
	/// # Errors
	///
	/// Any [`Error`] of the load.
	pub async fn now(&self, key: &K, deadline: Instant) -> Result<V, Error> {
		self.invalidate(key);
		self.get(key, deadline).await
	}

	/// Marks the value of `key` stale, so the next [`Cache::get`] loads it. A tentacle calls this
	/// after a write that changes the value. A load that began before this call does not make the
	/// value fresh again, and does not answer a caller that asks after it: that caller waits for
	/// it to end and gets a load of its own time.
	pub fn invalidate(&self, key: &K) {
		let slot = lock(&self.inner.slots).get(key).cloned();

		if let Some(slot) = slot {
			Self::stale(&slot);
		}
	}

	/// Marks every key's value stale, as [`Cache::invalidate`] does one: for a write that can
	/// change any of them and doesn't say which.
	pub fn invalidate_all(&self) {
		// Collected first, so no slot's lock is taken while the map's is held
		let slots: Vec<_> = lock(&self.inner.slots).values().cloned().collect();

		for slot in &slots {
			Self::stale(slot);
		}
	}

	fn stale(slot: &Slot<V>) {
		let mut state = lock(&slot.state);

		state.fresh_until = None;
		state.epoch += 1;
	}

	/// A receiver of the version counter of `key`. The counter goes up each time a load finds a
	/// different value, or a different error. Await `changed()` on it.
	#[must_use]
	pub fn changes(&self, key: &K) -> watch::Receiver<u64> {
		self.slot(key).version.subscribe()
	}

	/// Keeps `key` fresh for as long as the returned [`Subscription`] lives, by asking for it
	/// every `every`. Subscriptions to one key share one poller, which runs at the shortest
	/// interval a living one asked for and stops when the last one is dropped.
	///
	/// Must be called inside a tokio runtime.
	#[must_use]
	pub fn subscribe(&self, key: &K, every: Duration) -> Subscription<K, V> {
		let slot = self.slot(key);
		let millis = u64::try_from(every.as_millis()).unwrap_or(u64::MAX).max(1);
		// Before the poller can run: its first result must find this receiver waiting
		let changes = slot.version.subscribe();
		let mut poller = lock(&slot.poller);

		let number = if let Some(running) = poller.as_mut() {
			// A poller whose task ended would leave every subscription without polls
			if running.task.is_finished() {
				running.task = self.poller(key, running.every.subscribe());
			}

			running.join(millis)
		} else {
			let every = watch::Sender::new(millis);

			*poller = Some(Poller {
				intervals: vec![(0, millis)],
				joined: 0,
				task: self.poller(key, every.subscribe()),
				every,
			});

			0
		};

		drop(poller);

		Subscription {
			changes,
			cache: self.clone(),
			key: key.clone(),
			slot,
			number,
		}
	}

	fn poller(&self, key: &K, every: watch::Receiver<u64>) -> JoinHandle<()> {
		tokio::spawn(poll(Arc::downgrade(&self.inner), key.clone(), every))
	}

	/// The cache's counters.
	#[must_use]
	pub fn stats(&self) -> CacheStats {
		let slots = lock(&self.inner.slots);

		CacheStats {
			keys: slots.len(),
			loads: self.inner.loads.load(Ordering::Relaxed),
			pollers: slots
				.values()
				.filter(|slot| lock(&slot.poller).is_some())
				.count(),
		}
	}

	/// Starts a load of `key` in a task of its own and returns where its result will show.
	fn start(
		&self,
		slot: &Arc<Slot<V>>,
		state: &mut State<V>,
		key: &K,
		deadline: Instant,
	) -> watch::Receiver<Landed<V>> {
		let (publish, result) = watch::channel(None);
		let inner = Arc::clone(&self.inner);
		let key = key.clone();
		let mut landing = Landing {
			slot: Arc::clone(slot),
			ttl: self.inner.ttl,
			epoch: state.epoch,
			publish,
			landed: false,
		};

		state.flight = Some(Flight {
			epoch: state.epoch,
			result: result.clone(),
		});
		self.inner.loads.fetch_add(1, Ordering::Relaxed);

		// The load runs on its own task, under the gate of the caller that started it: what it
		// sends counts against that caller's limit as a send of its own would
		let gate = crate::http::gate::current();
		// A load started for a paced caller sends its requests paced too
		let pace = crate::http::pace::current();

		tokio::spawn(crate::http::gate::within(gate, async move {
			// The loader is called here, with `landing` in place and the slot unlocked: if it
			// breaks, in the call or in its future, the load still ends with an error
			let load = (inner.loader)(&key, deadline);
			// The loader is asked to keep the deadline, and is held to it here
			let result = crate::http::pace::carried(pace, timeout_at(deadline, load))
				.await
				.unwrap_or(Err(Error::Timeout));

			landing.land(result);
		}));

		result
	}

	fn slot(&self, key: &K) -> Arc<Slot<V>> {
		let mut slots = lock(&self.inner.slots);

		if let Some(slot) = slots.get(key) {
			return Arc::clone(slot);
		}

		if slots.len() >= PRUNE_ABOVE {
			// Keys nobody holds, watches or polls, with nothing fresh to give
			slots.retain(|_, slot| {
				Arc::strong_count(slot) > 1
					|| slot.version.receiver_count() > 0
					|| lock(&slot.poller).is_some()
					|| Slot::fresh(&lock(&slot.state)).is_some()
			});
		}

		let slot = Arc::new(Slot::new());
		slots.insert(key.clone(), Arc::clone(&slot));

		slot
	}
}

/// The poller of one key. It holds the cache weakly, so a cache that is dropped ends it.
async fn poll<K, V>(cache: Weak<Inner<K, V>>, key: K, mut every: watch::Receiver<u64>)
where
	K: Clone + Eq + Hash + Send + Sync + 'static,
	V: Clone + PartialEq + Send + Sync + 'static,
{
	loop {
		let Some(inner) = cache.upgrade() else {
			return;
		};
		let cache = Cache { inner };
		let deadline = Instant::now() + cache.inner.poll_timeout;

		// A failed poll shows in the entry and moves the version: subscribers read it there
		let _ = cache.get(&key, deadline).await;
		drop(cache);

		let polled = Instant::now();

		// The interval is counted from the poll and read again each time it changes, so a
		// subscriber that joins with a shorter one does not sit out the rest of a longer wait
		loop {
			let interval = Duration::from_millis(*every.borrow_and_update());
			let left = interval.saturating_sub(polled.elapsed());

			tokio::select! {
				// A change that comes as the wait ends is read first: the wait was measured
				// with the interval from before it, and may not be over with the new one
				biased;
				changed = every.changed() => {
					// Only a poller that was taken away has no sender
					if changed.is_err() {
						return;
					}
				}
				() = sleep(left) => break,
			}
		}
	}
}

/// A hold on a key's poller, from [`Cache::subscribe`]. The poller runs while at least one
/// subscription to the key lives.
pub struct Subscription<K, V> {
	changes: watch::Receiver<u64>,
	cache: Cache<K, V>,
	key: K,
	slot: Arc<Slot<V>>,
	/// This subscription's number in the poller.
	number: u64,
}

impl<K, V> Subscription<K, V>
where
	K: Clone + Eq + Hash + Send + Sync + 'static,
	V: Clone + PartialEq + Send + Sync + 'static,
{
	/// Waits until the value, or the error in place of it, changes.
	pub async fn changed(&mut self) {
		// The sender lives in the slot this subscription holds, so it cannot be gone
		let _ = self.changes.changed().await;
	}

	/// What the cache holds for the key now.
	#[must_use]
	pub fn latest(&self) -> Entry<V> {
		self.cache.peek(&self.key)
	}

	/// The version counter as last seen by [`Subscription::changed`].
	#[must_use]
	pub fn version(&self) -> u64 {
		*self.changes.borrow()
	}
}

impl<K, V> Drop for Subscription<K, V> {
	fn drop(&mut self) {
		let mut poller = lock(&self.slot.poller);

		let Some(running) = poller.as_mut() else {
			return;
		};

		if running.leave(self.number) {
			running.task.abort();
			*poller = None;
		}
	}
}

impl<K, V> std::fmt::Debug for Subscription<K, V> {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Subscription").finish_non_exhaustive()
	}
}

#[cfg(test)]
mod tests;
