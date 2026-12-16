//! The audit: a count of every request the tentacles make.
//!
//! The head turns a snapshot into metrics. A later release gate is "zero writes sent in seven
//! days", and [`AuditSnapshot::writes_sent`] is how that is counted.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use reqwest::Method;
use serde::Serialize;

use super::{Error, ErrorClass};
use crate::health::TentacleId;
use crate::sync::lock;

/// What a request does to the app it is sent to. The tentacle that makes the request says which
/// it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Class {
	/// The request only reads.
	Read,
	/// The request can change the app's state. It needs a `WritePermit`.
	Write,
	/// The request hands a notification to a notification channel. It changes nothing in the
	/// media stack, so it needs no permit and is not a write. Only a tentacle of a channel can
	/// send one.
	Notify,
}

/// How a request ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
	/// A success status and a body the tentacle could use.
	Ok,
	/// [`Error::Timeout`]
	Timeout,
	/// [`Error::Reset`]
	Reset,
	/// [`Error::Connect`]
	Connect,
	/// [`Error::Auth`]
	Auth,
	/// [`Error::Status`]
	Status,
	/// [`Error::Decode`]
	Decode,
	/// The breaker was open, or the input was refused: nothing was sent.
	Blocked,
	/// The caller's deadline had already passed: nothing was sent.
	Expired,
	/// The caller stopped waiting before the request ended. It may have reached the app.
	Abandoned,
}

impl Outcome {
	/// The outcome of a request that ended with `result`.
	pub(super) fn of<T>(result: &Result<T, Error>) -> Self {
		match result.as_ref().map_err(Error::class) {
			Ok(_) => Self::Ok,
			Err(ErrorClass::Timeout) => Self::Timeout,
			Err(ErrorClass::Reset) => Self::Reset,
			Err(ErrorClass::Connect) => Self::Connect,
			Err(ErrorClass::Auth) => Self::Auth,
			Err(ErrorClass::Status) => Self::Status,
			Err(ErrorClass::Decode) => Self::Decode,
			Err(
				ErrorClass::BreakerOpen
				| ErrorClass::Throttled
				| ErrorClass::Unsupported
				| ErrorClass::Invalid,
			) => Self::Blocked,
		}
	}

	/// Whether the request left octarr. [`Outcome::Blocked`] and [`Outcome::Expired`] requests did
	/// not.
	#[must_use]
	pub const fn sent(self) -> bool {
		!matches!(self, Self::Blocked | Self::Expired)
	}
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
	tentacle: TentacleId,
	class: Class,
	method: Method,
	outcome: Outcome,
}

#[derive(Debug, Clone, Copy, Default)]
struct Count {
	requests: u64,
	total: Duration,
	slowest: Duration,
}

/// The counters. One [`Audit`] is shared by every tentacle through the
/// [`Connector`](super::Connector).
#[derive(Debug, Default)]
pub struct Audit {
	counts: Mutex<HashMap<Key, Count>>,
}

impl Audit {
	pub(super) fn record(
		&self,
		tentacle: &TentacleId,
		class: Class,
		method: &Method,
		outcome: Outcome,
		took: Duration,
	) {
		let key = Key {
			tentacle: tentacle.clone(),
			class,
			method: method.clone(),
			outcome,
		};
		let mut counts = lock(&self.counts);
		let count = counts.entry(key).or_default();

		count.requests += 1;
		count.total += took;
		count.slowest = count.slowest.max(took);
	}

	/// Every counter as it stands now, in a stable order.
	#[must_use]
	pub fn snapshot(&self) -> AuditSnapshot {
		let mut rows: Vec<AuditRow> = lock(&self.counts)
			.iter()
			.map(|(key, count)| AuditRow {
				tentacle: key.tentacle.clone(),
				class: key.class,
				method: key.method.as_str().to_owned(),
				outcome: key.outcome,
				requests: count.requests,
				total: count.total,
				slowest: count.slowest,
			})
			.collect();

		rows.sort_by(|a, b| {
			(&a.tentacle, a.class, &a.method, a.outcome).cmp(&(
				&b.tentacle,
				b.class,
				&b.method,
				b.outcome,
			))
		});

		AuditSnapshot { rows }
	}
}

/// One counter: the requests of one tentacle with one class, method and outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuditRow {
	/// The tentacle that made the requests.
	pub tentacle: TentacleId,
	/// Read, write or notification.
	pub class: Class,
	/// The HTTP method.
	pub method: String,
	/// How the requests ended.
	pub outcome: Outcome,
	/// How many requests.
	pub requests: u64,
	/// The time they took together.
	pub total: Duration,
	/// The time the slowest one took.
	pub slowest: Duration,
}

/// The requests one tentacle sent: its reads and its writes, whatever came back. A page of a
/// list is a request, and so is a list read again because it moved while it was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct Traffic {
	pub reads: u64,
	pub writes: u64,
}

/// The counters at one moment.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct AuditSnapshot {
	/// One row per tentacle, class, method and outcome that has been seen.
	pub rows: Vec<AuditRow>,
}

impl AuditSnapshot {
	/// What the tentacle `id` sent.
	#[must_use]
	pub fn traffic_of(&self, id: &TentacleId) -> Traffic {
		let sent = |class: Class| {
			self.count(|row| row.tentacle == *id && row.class == class && row.outcome.sent())
		};

		Traffic {
			reads: sent(Class::Read),
			writes: sent(Class::Write),
		}
	}

	/// How many writes left octarr, whatever came back. A write the breaker blocked is not one.
	#[must_use]
	pub fn writes_sent(&self) -> u64 {
		self.count(|row| row.class == Class::Write && row.outcome.sent())
	}

	/// How many notifications left octarr, whatever came back. They are counted apart from the
	/// writes: a notification changes nothing in the media stack.
	#[must_use]
	pub fn notifications_sent(&self) -> u64 {
		self.count(|row| row.class == Class::Notify && row.outcome.sent())
	}

	/// How many requests left octarr, of every class.
	#[must_use]
	pub fn requests_sent(&self) -> u64 {
		self.count(|row| row.outcome.sent())
	}

	/// How many requests the rows that match `filter` hold.
	#[must_use]
	pub fn count(&self, filter: impl Fn(&AuditRow) -> bool) -> u64 {
		self.rows
			.iter()
			.filter(|row| filter(row))
			.map(|row| row.requests)
			.sum()
	}
}
