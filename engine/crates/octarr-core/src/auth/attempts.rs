//! Slows guessing. Attempts are counted per key (a username and the client's address, or the
//! address alone for passkeys) and kept in memory: the count resets on restart, which is fine for a
//! limit whose job is to make guessing slow, not to keep a record.
//!
//! The memory is bounded: at most [`MAX_KEYS`] keys. To make room the oldest key is forgotten,
//! but never one that has to wait or has a check under way, so a flood of new keys can't wash a
//! penalty out. When every key is one of those, a new key is refused for a while
//! ([`FULL_WAIT_MS`]): the limiter as a whole has spent its budget.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, MutexGuard, PoisonError};

use sha2::{Digest as _, Sha256};

/// Attempts allowed for one key before it has to wait. A success starts the count again.
pub const MAX_FAILURES: usize = 5;

/// The failures are counted over this long, and the wait lasts until the oldest one leaves it.
pub const WINDOW_MS: i64 = 15 * 60 * 1000;

/// A cap on what is remembered, so a flood of made-up usernames can't grow the map without bound.
const MAX_KEYS: usize = 10_000;

/// How long a new key waits when every remembered key has to wait or has a check under way.
pub const FULL_WAIT_MS: i64 = 60 * 1000;

/// How long a key waits whose failures and checks under way together reach the limit: one of the
/// checks will be over by then.
pub const BUSY_WAIT_MS: i64 = 1000;

/// A hash, so a key costs the same memory however long the username someone typed.
type Key = [u8; 32];

fn key_of(username: &str, address: &str) -> Key {
	let mut hasher = Sha256::new();
	hasher.update(username.to_lowercase().as_bytes());
	hasher.update(b"\n");
	hasher.update(address.as_bytes());
	hasher.finalize().into()
}

#[derive(Debug)]
struct Entry {
	/// When the key was first remembered, as a place in line.
	order: u64,
	/// The attempts inside the window, oldest first. Never more than [`MAX_FAILURES`].
	times: Vec<i64>,
	/// Checks under way ([`Reservation`]), each counted as a failure until it is over.
	pending: usize,
}

impl Entry {
	/// Whether forgetting the key would let it off: it has to wait, or a check is under way.
	fn is_held(&self, now: i64) -> bool {
		self.pending > 0
			|| self
				.times
				.iter()
				.filter(|time| **time > now - WINDOW_MS)
				.count()
				>= MAX_FAILURES
	}
}

#[derive(Debug, Default)]
struct State {
	entries: HashMap<Key, Entry>,
	/// The keys in the order they were first remembered: the first is the one to forget.
	line: BTreeMap<u64, Key>,
	next: u64,
	/// Every key was held when room was last looked for: new keys are refused until then,
	/// without looking again.
	full_until: i64,
}

impl State {
	/// Drops what left the window, and the key with it when nothing is left.
	fn prune(&mut self, key: &Key, now: i64) {
		let Some(entry) = self.entries.get_mut(key) else {
			return;
		};

		entry.times.retain(|time| *time > now - WINDOW_MS);

		if entry.times.is_empty() && entry.pending == 0 {
			self.forget(key);
		}
	}

	fn forget(&mut self, key: &Key) {
		if let Some(entry) = self.entries.remove(key) {
			self.line.remove(&entry.order);
		}
	}

	/// How long until the key may try again; 0 when it may now.
	fn wait(&mut self, key: &Key, now: i64) -> i64 {
		self.prune(key, now);

		match self.entries.get(key) {
			// The oldest attempt in the window is the one whose leaving frees the next
			Some(entry) if entry.times.len() >= MAX_FAILURES => entry
				.times
				.first()
				.map_or(0, |oldest| (oldest + WINDOW_MS - now).max(0)),
			Some(entry) if entry.times.len() + entry.pending >= MAX_FAILURES => BUSY_WAIT_MS,
			_ => 0,
		}
	}

	/// The key's entry, made if it has none. `Err` with the wait when there is no room for one.
	fn entry(&mut self, key: Key, now: i64) -> Result<&mut Entry, i64> {
		if !self.entries.contains_key(&key) {
			self.make_room(now)?;

			let order = self.next;
			self.next += 1;
			self.line.insert(order, key);
			self.entries.insert(
				key,
				Entry {
					order,
					times: Vec::new(),
					pending: 0,
				},
			);
		}

		self.entries.get_mut(&key).ok_or(FULL_WAIT_MS)
	}

	/// Room for one more key: the oldest that isn't held is forgotten when there is none.
	fn make_room(&mut self, now: i64) -> Result<(), i64> {
		if self.entries.len() < MAX_KEYS {
			return Ok(());
		}

		if now < self.full_until {
			return Err(self.full_until - now);
		}

		let entries = &self.entries;
		let free = self.line.iter().find_map(|(order, key)| {
			let held = entries.get(key).is_some_and(|entry| entry.is_held(now));

			(!held).then_some((*order, *key))
		});

		let Some((order, key)) = free else {
			self.full_until = now + FULL_WAIT_MS;
			return Err(FULL_WAIT_MS);
		};

		self.line.remove(&order);
		self.entries.remove(&key);
		Ok(())
	}

	fn record(&mut self, key: Key, now: i64) -> Result<(), i64> {
		self.prune(&key, now);
		self.entry(key, now)?.times.push(now);

		Ok(())
	}

	/// A check under way is over; `failed_at` says when, if it failed.
	fn settle(&mut self, key: &Key, failed_at: Option<i64>) {
		if let Some(entry) = self.entries.get_mut(key) {
			entry.pending = entry.pending.saturating_sub(1);

			if let Some(now) = failed_at {
				entry.times.push(now);
			}

			if entry.times.is_empty() && entry.pending == 0 {
				self.forget(key);
			}
		}
	}
}

/// A check under way, counted as a failure from the moment it starts ([`Attempts::reserve`]).
/// Dropped without a word (the request was cancelled), it is over and counts for nothing.
#[derive(Debug)]
pub struct Reservation<'a> {
	attempts: &'a Attempts,
	key: Key,
	settled: bool,
}

impl Reservation<'_> {
	/// The check passed: it counts for nothing.
	pub fn passed(mut self) {
		self.settled = true;
		self.attempts.state().settle(&self.key, None);
	}

	/// The check failed, at `now`: it counts as a failure.
	pub fn failed(mut self, now: i64) {
		self.settled = true;
		self.attempts.state().settle(&self.key, Some(now));
	}
}

impl Drop for Reservation<'_> {
	fn drop(&mut self) {
		if !self.settled {
			self.attempts.state().settle(&self.key, None);
		}
	}
}

/// One limiter: the password form has one, passkey sign-ins another, so what is typed into one
/// can't use up the other's attempts.
#[derive(Debug, Default)]
pub struct Attempts {
	state: Mutex<State>,
}

impl Attempts {
	fn state(&self) -> MutexGuard<'_, State> {
		// A poisoned lock only means a holder panicked; the counts are still consistent
		self.state.lock().unwrap_or_else(PoisonError::into_inner)
	}

	/// Milliseconds until another attempt is allowed, or 0 when one is allowed now.
	pub fn retry_after(&self, username: &str, address: &str, now: i64) -> i64 {
		self.state().wait(&key_of(username, address), now)
	}

	/// Counts an attempt unless the key has to wait, in which case `Err` says how long, in
	/// milliseconds. One step under one lock, and before the slow check it guards, so attempts sent
	/// together all count and none slips past the limit.
	pub fn attempt(&self, username: &str, address: &str, now: i64) -> Result<(), i64> {
		let key = key_of(username, address);
		let mut state = self.state();

		match state.wait(&key, now) {
			0 => state.record(key, now),
			wait => Err(wait),
		}
	}

	/// Reserves a check, counted as a failure while it is under way, unless the key has to wait,
	/// in which case `Err` says how long, in milliseconds. One step under one lock, before the slow
	/// check: checks sent together can't all slip past the limit, however long they take. The
	/// reservation is given back when the check passes.
	pub fn reserve(&self, username: &str, address: &str, now: i64) -> Result<Reservation<'_>, i64> {
		let key = key_of(username, address);
		let mut state = self.state();

		match state.wait(&key, now) {
			0 => {
				state.entry(key, now)?.pending += 1;

				Ok(Reservation {
					attempts: self,
					key,
					settled: false,
				})
			}
			wait => Err(wait),
		}
	}

	/// Counts a failure after the fact, for a check cheap enough to ask
	/// [`retry_after`](Self::retry_after) first and count only what failed, so requests that
	/// succeed together never wait for each other.
	pub fn failed(&self, username: &str, address: &str, now: i64) {
		// A key that has to wait already has its fill; the wait it has is the one it keeps
		let _ = self.attempt(username, address, now);
	}

	/// Forgets the attempts, the successful one included.
	pub fn succeeded(&self, username: &str, address: &str) {
		self.state().forget(&key_of(username, address));
	}

	#[cfg(test)]
	fn remembered(&self) -> usize {
		let state = self.state();
		assert_eq!(state.entries.len(), state.line.len());
		state.entries.len()
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	const NOW: i64 = 1_800_000_000_000;
	const ADDRESS: &str = "10.0.0.1";

	#[test]
	fn allows_attempts_until_the_failures_reach_the_limit() {
		let limiter = Attempts::default();

		for _ in 1..MAX_FAILURES {
			assert_eq!(limiter.attempt("alex", ADDRESS, NOW), Ok(()));
			assert_eq!(limiter.retry_after("alex", ADDRESS, NOW), 0);
		}

		assert_eq!(limiter.attempt("alex", ADDRESS, NOW), Ok(()));

		assert_eq!(limiter.retry_after("alex", ADDRESS, NOW), WINDOW_MS);
		assert_eq!(limiter.attempt("alex", ADDRESS, NOW), Err(WINDOW_MS));
	}

	#[test]
	fn an_attempt_that_has_to_wait_is_not_counted() {
		let limiter = Attempts::default();

		for _ in 0..MAX_FAILURES {
			assert_eq!(limiter.attempt("alex", ADDRESS, NOW), Ok(()));
		}

		// Knocking while locked out must not push the end of the wait further away
		for knock in 1..=10 {
			assert!(
				limiter
					.attempt("alex", ADDRESS, NOW + knock * 60_000)
					.is_err()
			);
		}

		assert_eq!(limiter.retry_after("alex", ADDRESS, NOW + WINDOW_MS), 0);
	}

	#[test]
	fn counts_a_username_the_same_whatever_its_letter_case() {
		let limiter = Attempts::default();

		for count in 0..MAX_FAILURES {
			let name = if count % 2 == 0 { "Alex" } else { "ALEX" };
			assert_eq!(limiter.attempt(name, ADDRESS, NOW), Ok(()));
		}

		assert!(limiter.retry_after("alex", ADDRESS, NOW) > 0);
	}

	#[test]
	fn keeps_other_usernames_and_other_addresses_apart() {
		let limiter = Attempts::default();

		for _ in 0..MAX_FAILURES {
			assert_eq!(limiter.attempt("alex", ADDRESS, NOW), Ok(()));
		}

		assert_eq!(limiter.retry_after("sam", ADDRESS, NOW), 0);
		assert_eq!(limiter.retry_after("alex", "10.0.0.2", NOW), 0);
	}

	#[test]
	fn allows_attempts_again_once_the_oldest_failure_leaves_the_window() {
		let limiter = Attempts::default();
		let mut now = NOW;

		for _ in 0..MAX_FAILURES {
			assert_eq!(limiter.attempt("alex", ADDRESS, now), Ok(()));
			now += 10_000;
		}

		now += WINDOW_MS - 60_000;

		assert_eq!(limiter.retry_after("alex", ADDRESS, now), 10_000);

		now += 10_000;

		assert_eq!(limiter.retry_after("alex", ADDRESS, now), 0);
		assert_eq!(limiter.attempt("alex", ADDRESS, now), Ok(()));
	}

	#[test]
	fn forgets_the_failures_after_a_successful_sign_in() {
		let limiter = Attempts::default();

		for _ in 0..MAX_FAILURES {
			assert_eq!(limiter.attempt("alex", ADDRESS, NOW), Ok(()));
		}

		limiter.succeeded("alex", ADDRESS);

		assert_eq!(limiter.retry_after("alex", ADDRESS, NOW), 0);
		assert_eq!(limiter.remembered(), 0);
	}

	#[test]
	fn forgets_the_oldest_key_that_has_no_wait_once_it_holds_as_many_as_it_may() {
		let limiter = Attempts::default();

		for _ in 0..MAX_FAILURES {
			assert_eq!(limiter.attempt("first", ADDRESS, NOW), Ok(()));
		}

		for count in 1..MAX_KEYS {
			assert_eq!(
				limiter.attempt(&format!("user-{count}"), ADDRESS, NOW),
				Ok(())
			);
		}

		assert_eq!(limiter.remembered(), MAX_KEYS);

		assert_eq!(limiter.attempt("one-more", ADDRESS, NOW), Ok(()));

		// The oldest key had to wait, and still does: the next oldest made the room
		assert_eq!(limiter.remembered(), MAX_KEYS);
		assert_eq!(limiter.retry_after("first", ADDRESS, NOW), WINDOW_MS);
		assert_eq!(limiter.retry_after("user-2", ADDRESS, NOW), 0);
		assert_eq!(limiter.attempt("user-2", ADDRESS, NOW), Ok(()));
	}

	#[test]
	fn a_table_full_of_waits_refuses_new_keys_and_keeps_every_wait() {
		let limiter = Attempts::default();

		for count in 0..MAX_KEYS {
			for _ in 0..MAX_FAILURES {
				assert!(
					limiter
						.attempt(&format!("user-{count}"), ADDRESS, NOW)
						.is_ok()
				);
			}
		}

		let refused = limiter.attempt("one-more", ADDRESS, NOW);
		let reserved = limiter.reserve("another", ADDRESS, NOW).map(|_| ());

		assert_eq!(refused, Err(FULL_WAIT_MS));
		assert_eq!(reserved, Err(FULL_WAIT_MS));
		assert_eq!(limiter.retry_after("user-0", ADDRESS, NOW), WINDOW_MS);
		// Once the waits are over, there is room again
		assert_eq!(
			limiter.attempt("one-more", ADDRESS, NOW + WINDOW_MS),
			Ok(())
		);
	}

	#[test]
	fn checks_under_way_count_until_they_are_over() {
		let limiter = Attempts::default();
		let reservations: Vec<_> = (0..MAX_FAILURES)
			.filter_map(|_| limiter.reserve("alex", ADDRESS, NOW).ok())
			.collect();

		let sixth = limiter.reserve("alex", ADDRESS, NOW).map(|_| ());
		let mut reservations = reservations.into_iter();
		if let Some(passed) = reservations.next() {
			passed.passed();
		}
		if let Some(failed) = reservations.next() {
			failed.failed(NOW);
		}
		// Given up, as a request that was cancelled
		drop(reservations);
		let after = limiter.retry_after("alex", ADDRESS, NOW);
		let left = limiter
			.state()
			.entries
			.get(&key_of("alex", ADDRESS))
			.map(|entry| (entry.times.len(), entry.pending));

		assert_eq!(sixth, Err(BUSY_WAIT_MS));
		assert_eq!(after, 0);
		assert_eq!(left, Some((1, 0)));
	}

	#[test]
	fn a_key_with_a_check_under_way_is_never_forgotten_to_make_room() {
		let limiter = Attempts::default();
		let held = limiter.reserve("first", ADDRESS, NOW);

		for count in 1..=MAX_KEYS {
			assert!(
				limiter
					.attempt(&format!("user-{count}"), ADDRESS, NOW)
					.is_ok()
			);
		}

		let pending = limiter
			.state()
			.entries
			.get(&key_of("first", ADDRESS))
			.map(|entry| entry.pending);
		drop(held);

		assert_eq!(pending, Some(1));
		assert_eq!(limiter.remembered(), MAX_KEYS - 1);
	}

	#[test]
	fn a_key_whose_attempts_all_left_the_window_takes_no_room() {
		let limiter = Attempts::default();

		assert_eq!(limiter.attempt("alex", ADDRESS, NOW), Ok(()));
		assert_eq!(limiter.remembered(), 1);

		assert_eq!(limiter.retry_after("alex", ADDRESS, NOW + WINDOW_MS), 0);
		assert_eq!(limiter.remembered(), 0);
	}
}
