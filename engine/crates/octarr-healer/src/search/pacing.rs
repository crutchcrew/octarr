//! How often healer may search, and whether it may search right now.
//!
//! Every search costs each indexer behind the app a request, and indexers ban clients that
//! search too often (`F-S11`). [`Pacing::check`] answers one question, "may a search start at
//! this moment?", from the searches already made, the indexers' availability as Prowlarr
//! reports it (`F-S9`) and the download client's load. It answers with a [`Clearance`] that
//! names the indexers the search will be charged to, or with the [`Pause`] that holds it back.
//!
//! The limits, in the order they are checked:
//!
//! 1. never two searches in flight together;
//! 2. no search while the download client is busier than its active-download cap;
//! 3. no search while every indexer is disabled, escalating once that has lasted 30 minutes;
//! 4. a daily cap and an hourly cap on all searches, over rolling windows;
//! 5. each indexer's own token bucket. A disabled indexer is left out of the search and is not
//!    charged;
//! 6. a jittered gap after the last search, so searches never come at a fixed beat.
//!
//! The searches made are kept in a [`SearchLedger`], which holds only what the limits still
//! need: the start times of the last day, and one checkpoint per indexer bucket. A check then
//! costs the same however long healer has been running.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::time::Duration;

use crate::state::Timestamp;

const MINUTE: Duration = Duration::from_mins(1);
const HOUR: Duration = Duration::from_hours(1);
const DAY: Duration = Duration::from_hours(24);

/// Seconds in an hour: a bucket counts tokens in units of 1/3600, so an hourly refill rate adds
/// a whole number of units each second and nothing is lost to rounding.
const UNITS_PER_TOKEN: u128 = 3600;

/// An indexer, by the id Prowlarr and the apps give it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IndexerId(pub u32);

/// A per-indexer token bucket: a search takes one token, tokens come back at a steady rate,
/// and no more than `burst` are ever saved up.
///
/// Over any stretch of time `t` an indexer is charged at most `burst + per_hour * t / 1 h`
/// searches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Bucket {
	/// The most tokens the bucket holds, and how many it starts with. Default 5.
	pub burst: u32,
	/// Tokens added per hour. Default 20.
	pub per_hour: u32,
}

impl Default for Bucket {
	fn default() -> Self {
		Self {
			burst: 5,
			per_hour: 20,
		}
	}
}

/// The pacing values, before they are checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PacingPolicy {
	/// The most searches in any rolling hour. Default 20.
	pub hourly_cap: u32,
	/// The most searches in any rolling 24 hours. Default 200.
	pub daily_cap: u32,
	/// The bucket every indexer gets unless it has its own. Default 5 saved, 20 an hour.
	pub indexer_bucket: Bucket,
	/// Buckets for particular indexers, for one with a stricter limit of its own.
	pub indexer_buckets: BTreeMap<IndexerId, Bucket>,
	/// Searching pauses while the download client has more active downloads than this.
	/// Default 10.
	pub active_downloads_cap: u32,
	/// The shortest gap between the start of one search and the next. Default 2 minutes.
	pub spacing: Duration,
	/// The most random time added to the gap; the jitter lies in `[0, jitter)`. With the
	/// defaults the gap is between 2 and 4 minutes, 3 on average, which is the hourly cap's
	/// own pace. Default 2 minutes.
	pub jitter: Duration,
	/// How long every indexer may be disabled before the outage is escalated. Default 30
	/// minutes.
	pub outage_escalation: Duration,
}

impl Default for PacingPolicy {
	fn default() -> Self {
		Self {
			hourly_cap: 20,
			daily_cap: 200,
			indexer_bucket: Bucket::default(),
			indexer_buckets: BTreeMap::new(),
			active_downloads_cap: 10,
			spacing: 2 * MINUTE,
			jitter: 2 * MINUTE,
			outage_escalation: 30 * MINUTE,
		}
	}
}

/// Why a [`PacingPolicy`] was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PacingError {
	/// A cap or a bucket value is zero, which would stop every search without saying so.
	Zero {
		/// The name of the field.
		field: &'static str,
	},
	/// The hourly cap is above the daily cap.
	HourlyAboveDaily {
		/// The hourly cap.
		hourly: u32,
		/// The daily cap.
		daily: u32,
	},
	/// The outage escalation is zero.
	NoEscalationDelay,
}

impl fmt::Display for PacingError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match *self {
			Self::Zero { field } => {
				write!(f, "`{field}` is zero, which would stop every search")
			}
			Self::HourlyAboveDaily { hourly, daily } => write!(
				f,
				"`hourly_cap` ({hourly}) is above `daily_cap` ({daily}); a day holds every hour"
			),
			Self::NoEscalationDelay => f.write_str(
				"`outage_escalation` is zero; an indexer outage needs time to pass before it is \
				 escalated",
			),
		}
	}
}

impl std::error::Error for PacingError {}

/// A search that has been started, as the pacing remembers it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SearchRecord {
	/// When the search started.
	pub started_at: Timestamp,
	/// The indexers it was charged to: the [`Clearance::charge`] it was started with.
	pub indexers: Vec<IndexerId>,
}

/// An indexer's availability, as Prowlarr reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IndexerStatus {
	/// The indexer.
	pub id: IndexerId,
	/// Prowlarr has backed the indexer off until this time.
	pub disabled_until: Option<Timestamp>,
	/// Prowlarr's health check passes for the indexer.
	pub healthy: bool,
	/// When healer first saw the indexer unavailable in the outage that is still going on.
	/// The caller keeps it, since only it sees one look after another; `None` when the
	/// indexer is available or the start was not seen.
	pub down_since: Option<Timestamp>,
}

impl IndexerStatus {
	/// An indexer that is available, with no back-off on record.
	#[must_use]
	pub const fn available(id: IndexerId) -> Self {
		Self {
			id,
			disabled_until: None,
			healthy: true,
			down_since: None,
		}
	}

	/// Whether a search at `now` may use the indexer. A back-off ends at its own time.
	#[must_use]
	pub fn is_available(&self, now: Timestamp) -> bool {
		self.healthy && self.disabled_until.is_none_or(|until| until <= now)
	}
}

/// Everything [`Pacing::check`] looks at.
#[derive(Debug, Clone, Copy)]
pub struct Situation<'a> {
	/// The current time.
	pub now: Timestamp,
	/// The searches made so far.
	pub history: &'a SearchLedger,
	/// Every indexer the app searches.
	pub indexers: &'a [IndexerStatus],
	/// Downloads the client is working on now.
	pub active_downloads: u32,
	/// A search is running and has not finished.
	pub in_flight: bool,
	/// The seed the jitter is drawn from. Keep it fixed for a process: the jitter after a
	/// given search is then the same however often the question is asked.
	pub seed: u64,
}

/// A search may start now.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Clearance {
	/// The indexers the search uses, which are the ones to charge for it: every available
	/// indexer, and none that is disabled.
	pub charge: Vec<IndexerId>,
}

/// Why a search may not start now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Pause {
	/// A search is running already.
	InFlight,
	/// The download client has more active downloads than the cap.
	ActiveDownloadsAtCap {
		/// Active downloads now.
		active: u32,
		/// The cap.
		cap: u32,
	},
	/// The app has no indexer at all.
	NoIndexers,
	/// Every indexer is disabled or unhealthy.
	AllIndexersDisabled {
		/// When the last of them went down, as far as healer saw.
		since: Timestamp,
		/// How long the outage has lasted.
		outage: Duration,
		/// The outage has lasted long enough to escalate (`F-S9`).
		escalate: bool,
		/// When the first back-off ends, if any indexer is only backed off and not unhealthy.
		resume_at: Option<Timestamp>,
	},
	/// The rolling 24 hours hold the daily cap.
	DailyCap {
		/// When a search leaves the window.
		resume_at: Resume,
	},
	/// The rolling hour holds the hourly cap.
	HourlyCap {
		/// When a search leaves the window.
		resume_at: Resume,
	},
	/// An available indexer has no token left.
	IndexerBudgetExhausted {
		/// The indexer whose token comes back last.
		indexer: IndexerId,
		/// When every available indexer has a token again.
		resume_at: Resume,
	},
	/// The clock reads earlier than a moment the ledger has already let go of what came
	/// before; counting from it could let more searches through than the limits allow, so
	/// nothing starts until the clock is past it again.
	ClockBehind {
		/// When the clock is past that moment.
		resume_at: Resume,
	},
	/// The jittered gap after the last search has not passed.
	Spacing {
		/// When it passes.
		resume_at: Resume,
	},
}

/// When a pause that ends by itself ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Resume {
	/// At this time.
	At(Timestamp),
	/// Past the last time a [`Timestamp`] can hold. Waiting cannot end the pause, so a caller
	/// must not retry at the end of the range in the hope that it does.
	OutOfRange,
}

impl Resume {
	/// `duration` after `from`, a part of a second rounded up to the whole second, or
	/// [`Resume::OutOfRange`] when that is past the end of the range. The sum is worked out in
	/// full before the range is checked, so unlike [`Timestamp::saturating_add`] it never lands
	/// on the last representable second for a moment that is really later.
	#[must_use]
	pub fn after(from: Timestamp, duration: Duration) -> Self {
		let seconds = i128::from(from.as_unix_seconds())
			+ i128::from(duration.as_secs())
			+ i128::from(duration.subsec_nanos() > 0);
		i64::try_from(seconds).map_or(Self::OutOfRange, |seconds| {
			Self::At(Timestamp::from_unix_seconds(seconds))
		})
	}

	/// The time, unless it is out of range.
	#[must_use]
	pub const fn at(self) -> Option<Timestamp> {
		match self {
			Self::At(at) => Some(at),
			Self::OutOfRange => None,
		}
	}

	/// Whether `now` is still before this moment. Nothing is after an out-of-range moment.
	#[must_use]
	pub fn is_after(self, now: Timestamp) -> bool {
		self.at().is_none_or(|at| now < at)
	}
}

impl Pause {
	/// The name the pause is stored and shown under.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::InFlight => "in_flight",
			Self::ActiveDownloadsAtCap { .. } => "active_downloads_at_cap",
			Self::NoIndexers => "no_indexers",
			Self::AllIndexersDisabled { .. } => "all_indexers_disabled",
			Self::DailyCap { .. } => "daily_cap",
			Self::HourlyCap { .. } => "hourly_cap",
			Self::IndexerBudgetExhausted { .. } => "indexer_budget_exhausted",
			Self::ClockBehind { .. } => "clock_behind",
			Self::Spacing { .. } => "spacing",
		}
	}

	/// The earliest time this pause can end by itself, where the pause knows it. A search in
	/// flight, a busy client and an unhealthy indexer end when something else changes, and a
	/// pause whose end lies past the last representable time ([`Resume::OutOfRange`]) never
	/// ends by itself.
	#[must_use]
	pub const fn resume_at(self) -> Option<Timestamp> {
		match self {
			Self::InFlight | Self::ActiveDownloadsAtCap { .. } | Self::NoIndexers => None,
			Self::AllIndexersDisabled { resume_at, .. } => resume_at,
			Self::DailyCap { resume_at }
			| Self::HourlyCap { resume_at }
			| Self::IndexerBudgetExhausted { resume_at, .. }
			| Self::ClockBehind { resume_at }
			| Self::Spacing { resume_at } => resume_at.at(),
		}
	}
}

impl fmt::Display for Pause {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.as_str())
	}
}

/// A pacing policy that has been checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pacing(PacingPolicy);

impl Default for Pacing {
	/// The default policy, which is valid.
	fn default() -> Self {
		Self(PacingPolicy::default())
	}
}

impl Pacing {
	/// Checks a policy: every cap and bucket value above zero, the hourly cap no higher than
	/// the daily one, and an escalation delay above zero. The spacing and the jitter may be
	/// zero.
	pub fn new(policy: PacingPolicy) -> Result<Self, PacingError> {
		let mut counts = vec![
			("hourly_cap", policy.hourly_cap),
			("daily_cap", policy.daily_cap),
			("active_downloads_cap", policy.active_downloads_cap),
			("indexer_bucket.burst", policy.indexer_bucket.burst),
			("indexer_bucket.per_hour", policy.indexer_bucket.per_hour),
		];
		for bucket in policy.indexer_buckets.values() {
			counts.push(("indexer_buckets.burst", bucket.burst));
			counts.push(("indexer_buckets.per_hour", bucket.per_hour));
		}
		if let Some((field, _)) = counts.into_iter().find(|(_, value)| *value == 0) {
			return Err(PacingError::Zero { field });
		}
		if policy.hourly_cap > policy.daily_cap {
			return Err(PacingError::HourlyAboveDaily {
				hourly: policy.hourly_cap,
				daily: policy.daily_cap,
			});
		}
		if policy.outage_escalation.is_zero() {
			return Err(PacingError::NoEscalationDelay);
		}
		Ok(Self(policy))
	}

	/// The values of the policy.
	#[must_use]
	pub const fn policy(&self) -> &PacingPolicy {
		&self.0
	}

	/// How many of the newest start times a ledger needs for the caps: the larger cap.
	#[must_use]
	pub fn retained_starts(&self) -> usize {
		let largest = self.0.daily_cap.max(self.0.hourly_cap).max(1);
		usize::try_from(largest).unwrap_or(usize::MAX)
	}

	/// The bucket that applies to `indexer`.
	#[must_use]
	pub fn bucket(&self, indexer: IndexerId) -> Bucket {
		self.0
			.indexer_buckets
			.get(&indexer)
			.copied()
			.unwrap_or(self.0.indexer_bucket)
	}

	/// Whether a search may start at `situation.now`, and which indexers it is charged to.
	///
	/// When several limits hold, the first in the order of the module's list is reported.
	pub fn check(&self, situation: &Situation<'_>) -> Result<Clearance, Pause> {
		let policy = &self.0;
		let now = situation.now;
		if situation.in_flight {
			return Err(Pause::InFlight);
		}
		if situation.active_downloads > policy.active_downloads_cap {
			return Err(Pause::ActiveDownloadsAtCap {
				active: situation.active_downloads,
				cap: policy.active_downloads_cap,
			});
		}
		let mut charge: Vec<IndexerId> = situation
			.indexers
			.iter()
			.filter(|indexer| indexer.is_available(now))
			.map(|indexer| indexer.id)
			.collect();
		charge.sort_unstable();
		charge.dedup();
		if charge.is_empty() {
			return Err(self.outage(situation.indexers, now));
		}
		let ledger = situation.history;
		if let Some(floor) = ledger.clock_floor
			&& now < floor
		{
			return Err(Pause::ClockBehind {
				resume_at: Resume::At(floor),
			});
		}
		if let Some(resume_at) = ledger.window_full(now, DAY, policy.daily_cap) {
			return Err(Pause::DailyCap { resume_at });
		}
		if let Some(resume_at) = ledger.window_full(now, HOUR, policy.hourly_cap) {
			return Err(Pause::HourlyCap { resume_at });
		}
		let exhausted = charge
			.iter()
			.filter_map(|&indexer| {
				ledger
					.token_back_at(indexer, self.bucket(indexer), now)
					.map(|resume| (resume, indexer))
			})
			// The pause lasts until the last of them has a token; out of range is last of all.
			.max_by_key(|(resume, indexer)| (resume.at().is_none(), resume.at(), *indexer));
		if let Some((resume_at, indexer)) = exhausted {
			return Err(Pause::IndexerBudgetExhausted { indexer, resume_at });
		}
		if let Some(last) = ledger.last_started {
			let resume_at = next_eligible(last, policy.spacing, policy.jitter, situation.seed);
			if resume_at.is_after(now) {
				return Err(Pause::Spacing { resume_at });
			}
		}
		Ok(Clearance { charge })
	}

	/// The pause for a moment with no available indexer.
	fn outage(&self, indexers: &[IndexerStatus], now: Timestamp) -> Pause {
		if indexers.is_empty() {
			return Pause::NoIndexers;
		}
		// The outage of all of them began when the last one went down. One whose start was not
		// seen counts from now, so a gap in what healer saw never escalates early.
		let since = indexers
			.iter()
			.map(|indexer| indexer.down_since.map_or(now, |since| since.min(now)))
			.max()
			.unwrap_or(now);
		let outage = now.duration_since(since).unwrap_or_default();
		// Only an indexer that is healthy and merely backed off comes back by itself.
		let resume_at = indexers
			.iter()
			.filter(|indexer| indexer.healthy)
			.filter_map(|indexer| indexer.disabled_until)
			.min();
		Pause::AllIndexersDisabled {
			since,
			outage,
			escalate: outage >= self.0.outage_escalation,
			resume_at,
		}
	}
}

/// A bucket's level, in units of 1/3600 token, right after its latest charge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Checkpoint {
	level: u128,
	at: Timestamp,
}

/// The searches made, kept to what the limits still need.
///
/// For the caps it holds the newest start times, as many as the larger cap: a search is in a
/// window whenever any earlier one is, so once that many are inside, the window is full
/// whatever else is, and older starts can never change an answer, at any clock reading.
/// For the buckets it holds, per indexer, the level right after its latest charge, and lets go
/// of it once the bucket is full again. Letting go assumes the clock does not run back past
/// that moment; a check whose clock does is paused with [`Pause::ClockBehind`] rather than
/// counted short. What it holds stays bounded by the caps and the indexers that are busy,
/// however long it is kept.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SearchLedger {
	/// Start times, ascending.
	recent: VecDeque<Timestamp>,
	buckets: BTreeMap<IndexerId, Checkpoint>,
	last_started: Option<Timestamp>,
	/// The latest moment a bucket was let go of as full. Checks before it are paused.
	clock_floor: Option<Timestamp>,
}

impl SearchLedger {
	/// A ledger with no search in it.
	#[must_use]
	pub const fn new() -> Self {
		Self {
			recent: VecDeque::new(),
			buckets: BTreeMap::new(),
			last_started: None,
			clock_floor: None,
		}
	}

	/// A ledger of `history`, which may come in any order.
	#[must_use]
	pub fn from_history(pacing: &Pacing, history: &[SearchRecord]) -> Self {
		let mut sorted: Vec<&SearchRecord> = history.iter().collect();
		sorted.sort_by_key(|record| record.started_at);
		let mut ledger = Self::new();
		for record in sorted {
			ledger.record(pacing, record);
		}
		ledger
	}

	/// Notes a search that started, charged to the indexers it names.
	///
	/// Searches are expected in the order they started, as [`SearchLedger::from_history`]
	/// sorts them. One recorded out of order still counts for the caps; its bucket charge is
	/// taken at the bucket's latest checkpoint, without refill, so the order can only make the
	/// pacing stricter.
	pub fn record(&mut self, pacing: &Pacing, record: &SearchRecord) {
		let at = record.started_at;
		let position = self.recent.partition_point(|&earlier| earlier <= at);
		self.recent.insert(position, at);
		self.last_started = self.last_started.max(Some(at));
		let keep = pacing.retained_starts();
		while self.recent.len() > keep {
			self.recent.pop_front();
		}
		self.retire_full_buckets(pacing, at);
		let mut indexers = record.indexers.clone();
		indexers.sort_unstable();
		indexers.dedup();
		// A bucket's charge is taken no earlier than the clock floor. Before it the ledger may
		// have let go of the checkpoint this charge belongs after, and a charge dated back there
		// would start refilling from a bucket wrongly taken as full. The caps above keep the
		// start time as it was.
		let charged_at = self.clock_floor.map_or(at, |floor| floor.max(at));
		for indexer in indexers {
			let bucket = pacing.bucket(indexer);
			let level = match self.buckets.get(&indexer) {
				Some(checkpoint) => refill(checkpoint.level, checkpoint.at, charged_at, bucket),
				None => capacity(bucket),
			};
			let checkpoint_at = self
				.buckets
				.get(&indexer)
				.map_or(charged_at, |checkpoint| checkpoint.at.max(charged_at));
			self.buckets.insert(
				indexer,
				Checkpoint {
					level: level.saturating_sub(UNITS_PER_TOKEN),
					at: checkpoint_at,
				},
			);
		}
	}

	/// Lets go of every bucket that is full again by `now`, and notes the latest moment one
	/// became full, before which a check can no longer be answered.
	fn retire_full_buckets(&mut self, pacing: &Pacing, now: Timestamp) {
		let mut floor = self.clock_floor;
		self.buckets.retain(|&indexer, checkpoint| {
			let bucket = pacing.bucket(indexer);
			let missing = capacity(bucket).saturating_sub(checkpoint.level);
			let rate = u128::from(bucket.per_hour).max(1);
			let seconds = u64::try_from(missing.div_ceil(rate)).unwrap_or(u64::MAX);
			match Resume::after(checkpoint.at, Duration::from_secs(seconds)) {
				Resume::At(full_at) if full_at <= now => {
					floor = floor.max(Some(full_at));
					false
				}
				_ => true,
			}
		});
		self.clock_floor = floor;
	}

	/// How many start times the ledger keeps for the caps.
	#[must_use]
	pub fn retained(&self) -> usize {
		self.recent.len()
	}

	/// How many indexer buckets the ledger keeps a checkpoint for: those not full again yet.
	#[must_use]
	pub fn tracked_buckets(&self) -> usize {
		self.buckets.len()
	}

	/// The moment before which the ledger can no longer answer a check, because it let go of a
	/// bucket that was full by then. `None` while it has let go of nothing.
	#[must_use]
	pub const fn clock_floor(&self) -> Option<Timestamp> {
		self.clock_floor
	}

	/// When the latest search started.
	#[must_use]
	pub const fn last_started(&self) -> Option<Timestamp> {
		self.last_started
	}

	/// When the window of length `window` ending at `now` stops holding `cap` searches, or
	/// `None` when it holds fewer. A search is in the window while less than `window` has
	/// passed since it started. One that starts after `now` counts too, so a skewed clock can
	/// only make the pacing stricter. Ages are compared directly, so a search at the very start
	/// of the range counts like any other.
	fn window_full(&self, now: Timestamp, window: Duration, cap: u32) -> Option<Resume> {
		let inside = |at: Timestamp| now.duration_since(at).is_none_or(|age| age < window);
		let count = self
			.recent
			.iter()
			.rev()
			.take_while(|&&at| inside(at))
			.count();
		let cap = usize::try_from(cap).unwrap_or(usize::MAX);
		if count < cap {
			return None;
		}
		// The window holds `count` searches, the oldest first. Once `count - cap + 1` of them
		// have left, one more fits: that is when the one at `count - cap` leaves.
		let leaving = self.recent.len() - count + (count - cap);
		self.recent
			.get(leaving)
			.map(|&at| Resume::after(at, window))
	}

	/// When `indexer` has a whole token again, or `None` when it has one now.
	fn token_back_at(&self, indexer: IndexerId, bucket: Bucket, now: Timestamp) -> Option<Resume> {
		let checkpoint = self.buckets.get(&indexer)?;
		let level = refill(checkpoint.level, checkpoint.at, now, bucket);
		if level >= UNITS_PER_TOKEN {
			return None;
		}
		let rate = u128::from(bucket.per_hour).max(1);
		let wait = (UNITS_PER_TOKEN - level).div_ceil(rate);
		let start = checkpoint.at.max(now);
		Some(Resume::after(
			start,
			Duration::from_secs(u64::try_from(wait).unwrap_or(u64::MAX)),
		))
	}
}

fn capacity(bucket: Bucket) -> u128 {
	u128::from(bucket.burst) * UNITS_PER_TOKEN
}

/// A bucket's level at `to`, refilled from `level` at `from`. Nothing refills backwards.
fn refill(level: u128, from: Timestamp, to: Timestamp, bucket: Bucket) -> u128 {
	let elapsed = u128::from(to.duration_since(from).unwrap_or_default().as_secs());
	level
		.saturating_add(elapsed.saturating_mul(u128::from(bucket.per_hour)))
		.min(capacity(bucket))
}

/// The jitter drawn for the gap after a search at `after`: a duration in `[0, spread)`, the
/// same every time for the same seed and search.
#[must_use]
pub fn jitter(spread: Duration, seed: u64, after: Timestamp) -> Duration {
	let salt = after.as_unix_seconds().cast_unsigned();
	let draw = u128::from(mix(seed ^ mix(salt)));
	let millis = u128::from(u64::try_from(spread.as_millis()).unwrap_or(u64::MAX));
	// `draw` is a uniform fraction of 2^64, so this scales it into the spread without bias
	// worth speaking of and never reaches the spread itself.
	let scaled = (draw * millis) >> 64;
	Duration::from_millis(u64::try_from(scaled).unwrap_or(u64::MAX))
}

/// The first moment a search may start after one that started at `last`: the spacing, then
/// the jitter, rounded up to a whole second. [`Resume::OutOfRange`] when that is past the end
/// of the range.
#[must_use]
pub fn next_eligible(last: Timestamp, spacing: Duration, spread: Duration, seed: u64) -> Resume {
	Resume::after(last, spacing.saturating_add(jitter(spread, seed, last)))
}

/// `SplitMix64`'s finaliser: spreads the bits of a seed so that close seeds give unrelated
/// draws.
const fn mix(mut z: u64) -> u64 {
	z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
	z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
	z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
	z ^ (z >> 31)
}

#[cfg(test)]
mod tests;
