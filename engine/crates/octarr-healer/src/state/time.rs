//! Time as the state machine sees it.
//!
//! Nothing in this module tree reads a clock. Every function that needs the current time takes
//! it as a [`Timestamp`], so a pass over the library is reproducible and a test never sleeps.

use std::time::Duration;

/// A point in time, in whole seconds since the Unix epoch (UTC).
///
/// Budgets are counted in minutes and longer, so a second is fine enough. Arithmetic saturates
/// instead of overflowing: a timestamp at either end of the range stays there.
#[derive(
	Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct Timestamp(i64);

impl Timestamp {
	/// The timestamp that many seconds after the Unix epoch, or before it when negative.
	#[must_use]
	pub const fn from_unix_seconds(seconds: i64) -> Self {
		Self(seconds)
	}

	/// Seconds since the Unix epoch.
	#[must_use]
	pub const fn as_unix_seconds(self) -> i64 {
		self.0
	}

	/// This time plus `duration`, stopping at the end of the range.
	#[must_use]
	pub fn saturating_add(self, duration: Duration) -> Self {
		Self(clamped(i128::from(self.0) + i128::from(duration.as_secs())))
	}

	/// This time minus `duration`, stopping at the start of the range.
	#[must_use]
	pub fn saturating_sub(self, duration: Duration) -> Self {
		Self(clamped(i128::from(self.0) - i128::from(duration.as_secs())))
	}

	/// How long after `earlier` this time is, or `None` when it is before it.
	#[must_use]
	pub fn duration_since(self, earlier: Self) -> Option<Duration> {
		(self.0 >= earlier.0).then(|| Duration::from_secs(self.0.abs_diff(earlier.0)))
	}
}

/// The nearest second a timestamp can hold. The sum is worked out in full first: a duration can
/// span more than half the range, and clamping it before the arithmetic would move the result.
fn clamped(seconds: i128) -> i64 {
	i64::try_from(seconds).unwrap_or(if seconds < 0 { i64::MIN } else { i64::MAX })
}

/// The earlier of two times that may each be unknown.
pub(crate) fn earliest(a: Option<Timestamp>, b: Option<Timestamp>) -> Option<Timestamp> {
	match (a, b) {
		(Some(a), Some(b)) => Some(a.min(b)),
		(known, None) | (None, known) => known,
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn arithmetic_saturates_at_both_ends() {
		let late = Timestamp::from_unix_seconds(i64::MAX - 1);
		let early = Timestamp::from_unix_seconds(i64::MIN + 1);

		assert_eq!(
			late.saturating_add(Duration::from_secs(5))
				.as_unix_seconds(),
			i64::MAX
		);
		assert_eq!(
			early
				.saturating_sub(Duration::from_secs(5))
				.as_unix_seconds(),
			i64::MIN
		);
		assert_eq!(
			late.saturating_add(Duration::MAX).as_unix_seconds(),
			i64::MAX
		);
	}

	#[test]
	fn a_duration_longer_than_half_the_range_is_added_in_full() {
		// 2^63 + 9 seconds does not fit a signed count, yet the sums below are well in range.
		let long = Duration::from_secs(i64::MAX.unsigned_abs() + 10);
		let first = Timestamp::from_unix_seconds(i64::MIN);
		let last = Timestamp::from_unix_seconds(i64::MAX);

		assert_eq!(first.saturating_add(long).as_unix_seconds(), 9);
		assert_eq!(last.saturating_sub(long).as_unix_seconds(), -10);
		assert_eq!(first.saturating_add(Duration::from_secs(u64::MAX)), last);
		assert_eq!(last.saturating_sub(Duration::from_secs(u64::MAX)), first);
	}

	#[test]
	fn duration_since_is_none_for_a_later_time() {
		let earlier = Timestamp::from_unix_seconds(100);
		let later = Timestamp::from_unix_seconds(160);

		assert_eq!(later.duration_since(earlier), Some(Duration::from_secs(60)));
		assert_eq!(earlier.duration_since(later), None);
		assert_eq!(earlier.duration_since(earlier), Some(Duration::ZERO));
	}

	#[test]
	fn duration_since_spans_the_whole_range() {
		let first = Timestamp::from_unix_seconds(i64::MIN);
		let last = Timestamp::from_unix_seconds(i64::MAX);

		assert_eq!(
			last.duration_since(first),
			Some(Duration::from_secs(u64::MAX))
		);
	}

	#[test]
	fn earliest_prefers_a_known_time() {
		let a = Timestamp::from_unix_seconds(10);
		let b = Timestamp::from_unix_seconds(20);

		assert_eq!(earliest(Some(a), Some(b)), Some(a));
		assert_eq!(earliest(None, Some(b)), Some(b));
		assert_eq!(earliest(Some(a), None), Some(a));
		assert_eq!(earliest(None, None), None);
	}
}
