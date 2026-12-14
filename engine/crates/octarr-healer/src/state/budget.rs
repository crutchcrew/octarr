//! How long an item may stay where it is.
//!
//! Each row of the budget table is a [`BudgetRule`]: a state, the time an item may spend in it,
//! and what the budget points at when it runs out. [`BudgetPolicy`] holds the values, which are
//! all configurable; [`Budgets`] is a policy that has been checked. Every budget counts from a
//! time healer observed something itself, never from a time another app reports.

use std::fmt;
use std::time::Duration;

use super::item::{Clock, Derived};
use super::time::Timestamp;

const MINUTE: Duration = Duration::from_mins(1);
const HOUR: Duration = Duration::from_hours(1);
const DAY: Duration = Duration::from_hours(24);

/// The shortest budget that is accepted. The queue is read about this often, so a
/// shorter budget could run out between two looks.
pub const SHORTEST_BUDGET: Duration = MINUTE;

/// The longest budget that is accepted. Anything longer is a typing mistake, or a way to switch
/// a budget off that hides the fact.
pub const LONGEST_BUDGET: Duration = Duration::from_hours(365 * 24);

/// The budget values, before they are checked.
///
/// [`BudgetPolicy::default`] gives the defaults. Change what should differ and hand the policy
/// to [`Budgets::new`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetPolicy {
	/// An item gets its first search within this long of becoming due. Default 6 hours.
	pub first_search: Duration,
	/// An item that has been searched is searched again within this long. Default 7 days.
	pub backlog_search: Duration,
	/// The longest interval between backlog searches, reached at the third search in a row
	/// that ends without a grab. Default 30 days.
	pub backlog_search_max: Duration,
	/// An active transfer gets its metadata within this long. Default 2 hours.
	pub metadata: Duration,
	/// A transfer with no seeds makes progress within this long. Default 12 hours.
	pub stalled: Duration,
	/// A finished transfer is imported within this long. Default 30 minutes.
	pub import: Duration,
	/// An imported file shows up in the media server within this long. Default 30 minutes.
	pub media_server: Duration,
	/// A listed file passes its file check within this long. Default 30 minutes.
	pub file_check: Duration,
	/// A listed file has subtitles within this long. Default 24 hours.
	pub subtitles: Duration,
	/// For this long after an item becomes due, finding only releases the profile rejects
	/// counts as release night rather than as a lasting rejection. Default 48 hours.
	pub release_night_window: Duration,
	/// The release-night ladder: how long to wait before searching again after the first,
	/// second, third and later search that found only releases the profile rejects. The last
	/// step repeats. Default 1, 3, 6, 12 and 24 hours.
	pub release_night_ladder: Vec<Duration>,
	/// An item whose every release the profile rejects waits this long before the stopgap
	/// policy may act. Default 14 days.
	pub rejected_by_profile: Duration,
}

impl Default for BudgetPolicy {
	fn default() -> Self {
		Self {
			first_search: 6 * HOUR,
			backlog_search: 7 * DAY,
			backlog_search_max: 30 * DAY,
			metadata: 2 * HOUR,
			stalled: 12 * HOUR,
			import: 30 * MINUTE,
			media_server: 30 * MINUTE,
			file_check: 30 * MINUTE,
			subtitles: 24 * HOUR,
			release_night_window: 48 * HOUR,
			release_night_ladder: vec![HOUR, 3 * HOUR, 6 * HOUR, 12 * HOUR, 24 * HOUR],
			rejected_by_profile: 14 * DAY,
		}
	}
}

/// Why a [`BudgetPolicy`] was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BudgetError {
	/// A budget is zero, shorter than [`SHORTEST_BUDGET`] or longer than [`LONGEST_BUDGET`].
	OutOfRange {
		/// The name of the field.
		budget: &'static str,
		/// The value it was given.
		value: Duration,
	},
	/// The longest backlog interval is shorter than the first one.
	BackoffBelowBase {
		/// The first interval.
		base: Duration,
		/// The longest interval.
		max: Duration,
	},
	/// The release-night ladder has no steps.
	EmptyLadder,
	/// A step of the release-night ladder is out of range.
	LadderStepOutOfRange {
		/// The position of the step, counted from one.
		step: usize,
		/// The value it was given.
		value: Duration,
	},
	/// A step of the release-night ladder is not longer than the one before it.
	LadderNotAscending {
		/// The position of the step, counted from one.
		step: usize,
		/// The value it was given.
		value: Duration,
		/// The value of the step before it.
		previous: Duration,
	},
}

impl fmt::Display for BudgetError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match *self {
			Self::OutOfRange { budget, value } => {
				write!(f, "budget `{budget}` is {}", OutOfRange(value))
			}
			Self::BackoffBelowBase { base, max } => write!(
				f,
				"`backlog_search_max` ({}) is shorter than `backlog_search` ({}); the back-off can \
				 only lengthen the interval between searches",
				Human(max),
				Human(base),
			),
			Self::EmptyLadder => {
				f.write_str("`release_night_ladder` is empty; it needs at least one step")
			}
			Self::LadderStepOutOfRange { step, value } => {
				write!(
					f,
					"step {step} of `release_night_ladder` is {}",
					OutOfRange(value)
				)
			}
			Self::LadderNotAscending {
				step,
				value,
				previous,
			} => write!(
				f,
				"step {step} of `release_night_ladder` ({}) is not longer than the step before it \
				 ({}); each wait must be longer than the last",
				Human(value),
				Human(previous),
			),
		}
	}
}

impl std::error::Error for BudgetError {}

/// The part of a message that says what is wrong with a value outside the accepted range.
struct OutOfRange(Duration);

impl fmt::Display for OutOfRange {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		let problem = if self.0.is_zero() {
			"zero".to_owned()
		} else if self.0 < SHORTEST_BUDGET {
			format!("{}, which is too short", Human(self.0))
		} else {
			format!("{}, which is too long", Human(self.0))
		};
		write!(
			f,
			"{problem}; a budget must be between {} and {}",
			Human(SHORTEST_BUDGET),
			Human(LONGEST_BUDGET),
		)
	}
}

/// A duration in the largest unit that divides it, for messages.
struct Human(Duration);

impl fmt::Display for Human {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		let seconds = self.0.as_secs();
		let units = [
			(DAY.as_secs(), "d"),
			(HOUR.as_secs(), "h"),
			(MINUTE.as_secs(), "min"),
		];
		for (size, unit) in units {
			if seconds >= size && seconds.is_multiple_of(size) {
				return write!(f, "{} {unit}", seconds / size);
			}
		}
		write!(f, "{seconds} s")
	}
}

/// A row of the budget table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BudgetRule {
	/// `wanted`, with no search on record: a first search within [`BudgetPolicy::first_search`].
	FirstSearch,
	/// `wanted` or `no_release`, searched before: the last search no older than the backlog
	/// interval.
	BacklogSearch,
	/// `wanted`, newly due, with only releases the profile rejects: another search after the
	/// next step of the ladder.
	ReleaseNight,
	/// `no_metadata`: metadata within [`BudgetPolicy::metadata`] of the transfer being active.
	Metadata,
	/// `stalled`: progress within [`BudgetPolicy::stalled`].
	Stalled,
	/// `downloaded` or `import_blocked`: imported within [`BudgetPolicy::import`] of the
	/// transfer finishing.
	Import,
	/// `imported`: listed by the media server within [`BudgetPolicy::media_server`].
	MediaServer,
	/// `visible`: the file check passed within [`BudgetPolicy::file_check`].
	FileCheck,
	/// `visible`: subtitles within [`BudgetPolicy::subtitles`].
	Subtitles,
	/// `rejected_by_profile`: [`BudgetPolicy::rejected_by_profile`] before the stopgap policy.
	RejectedByProfile,
}

impl BudgetRule {
	/// Every rule, in the order of the table.
	pub const ALL: [Self; 10] = [
		Self::FirstSearch,
		Self::BacklogSearch,
		Self::ReleaseNight,
		Self::Metadata,
		Self::Stalled,
		Self::Import,
		Self::MediaServer,
		Self::FileCheck,
		Self::Subtitles,
		Self::RejectedByProfile,
	];

	/// The name the rule is stored and shown under.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::FirstSearch => "first_search",
			Self::BacklogSearch => "backlog_search",
			Self::ReleaseNight => "release_night",
			Self::Metadata => "metadata",
			Self::Stalled => "stalled",
			Self::Import => "import",
			Self::MediaServer => "media_server",
			Self::FileCheck => "file_check",
			Self::Subtitles => "subtitles",
			Self::RejectedByProfile => "rejected_by_profile",
		}
	}

	/// What follows when the budget runs out.
	#[must_use]
	pub const fn then(self) -> Then {
		match self {
			Self::FirstSearch | Self::BacklogSearch => Then::Search,
			Self::ReleaseNight => Then::Cause(BudgetCause::ReleaseNight),
			Self::Metadata => Then::Cause(BudgetCause::NoMetadata),
			Self::Stalled => Then::Cause(BudgetCause::StalledTransfer),
			Self::Import => Then::Cause(BudgetCause::NotImported),
			Self::MediaServer => Then::Cause(BudgetCause::NotInMediaServer),
			Self::FileCheck => Then::Cause(BudgetCause::UnverifiedFile),
			Self::Subtitles => Then::Cause(BudgetCause::NoSubtitles),
			Self::RejectedByProfile => Then::StopgapPolicy,
		}
	}

	/// The catalogue cause the budget points at when it runs out.
	#[must_use]
	pub const fn cause(self) -> BudgetCause {
		self.then().cause()
	}
}

impl fmt::Display for BudgetRule {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.as_str())
	}
}

/// What a budget asks for when it runs out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Then {
	/// Search for the item. The catalogue files a search that is late under `F-S1`.
	Search,
	/// Open an incident with this cause.
	Cause(BudgetCause),
	/// Let the stopgap policy decide. The catalogue files the lasting rejection under `F-D1`.
	StopgapPolicy,
}

impl Then {
	/// The catalogue cause behind this outcome.
	#[must_use]
	pub const fn cause(self) -> BudgetCause {
		match self {
			Self::Search => BudgetCause::SearchOverdue,
			Self::Cause(cause) => cause,
			Self::StopgapPolicy => BudgetCause::RejectedByProfile,
		}
	}
}

/// The causes of the failure catalogue that a budget can point at.
///
/// The catalogue is far longer than this. These are only the ids the budget table names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BudgetCause {
	/// `F-S1`: a wanted item whose search is late.
	SearchOverdue,
	/// `F-S15`: the item has just become due and the profile accepts none of the releases yet.
	ReleaseNight,
	/// `F-Q1`: a transfer that receives nothing and has no seed to receive from.
	StalledTransfer,
	/// `F-Q2`: a transfer that never got its metadata.
	NoMetadata,
	/// `F-I0`: a finished download that was not imported.
	NotImported,
	/// `F-L3`: an imported file the media server does not list.
	NotInMediaServer,
	/// `F-L7`: no subtitles the owner can read.
	NoSubtitles,
	/// `F-L10`: the file has not passed its file check.
	UnverifiedFile,
	/// `F-D1`: releases exist and the profile accepts none of them.
	RejectedByProfile,
}

impl BudgetCause {
	/// The id of the cause in the failure catalogue.
	#[must_use]
	pub const fn id(self) -> &'static str {
		match self {
			Self::SearchOverdue => "F-S1",
			Self::ReleaseNight => "F-S15",
			Self::StalledTransfer => "F-Q1",
			Self::NoMetadata => "F-Q2",
			Self::NotImported => "F-I0",
			Self::NotInMediaServer => "F-L3",
			Self::NoSubtitles => "F-L7",
			Self::UnverifiedFile => "F-L10",
			Self::RejectedByProfile => "F-D1",
		}
	}
}

impl fmt::Display for BudgetCause {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.id())
	}
}

/// How an item stands against the budget that applies to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BudgetCheck {
	/// The row of the budget table that applies.
	pub rule: BudgetRule,
	/// The last moment at which the item is still inside its budget.
	pub deadline: Timestamp,
	/// Whether the deadline has passed. At the deadline itself the item is not overdue yet.
	pub overdue: bool,
}

impl BudgetCheck {
	/// The overdue rule, for [`Standing`](super::Standing): `Some` only when the deadline has
	/// passed.
	#[must_use]
	pub fn overdue_rule(&self) -> Option<BudgetRule> {
		self.overdue.then_some(self.rule)
	}
}

/// A budget policy that has been checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Budgets(BudgetPolicy);

impl Default for Budgets {
	/// The default policy, which is valid.
	fn default() -> Self {
		Self(BudgetPolicy::default())
	}
}

impl Budgets {
	/// Checks a policy.
	///
	/// Every budget, the release-night window and every step of the ladder must lie between
	/// [`SHORTEST_BUDGET`] and [`LONGEST_BUDGET`]. The longest backlog interval must not be
	/// shorter than the first, and the ladder needs at least one step, each longer than the one
	/// before.
	pub fn new(policy: BudgetPolicy) -> Result<Self, BudgetError> {
		let budgets = [
			("first_search", policy.first_search),
			("backlog_search", policy.backlog_search),
			("backlog_search_max", policy.backlog_search_max),
			("metadata", policy.metadata),
			("stalled", policy.stalled),
			("import", policy.import),
			("media_server", policy.media_server),
			("file_check", policy.file_check),
			("subtitles", policy.subtitles),
			("release_night_window", policy.release_night_window),
			("rejected_by_profile", policy.rejected_by_profile),
		];
		for (budget, value) in budgets {
			if !in_range(value) {
				return Err(BudgetError::OutOfRange { budget, value });
			}
		}
		if policy.backlog_search_max < policy.backlog_search {
			return Err(BudgetError::BackoffBelowBase {
				base: policy.backlog_search,
				max: policy.backlog_search_max,
			});
		}
		if policy.release_night_ladder.is_empty() {
			return Err(BudgetError::EmptyLadder);
		}
		let mut previous = None;
		for (index, &value) in policy.release_night_ladder.iter().enumerate() {
			let step = index + 1;
			if !in_range(value) {
				return Err(BudgetError::LadderStepOutOfRange { step, value });
			}
			if let Some(previous) = previous
				&& value <= previous
			{
				return Err(BudgetError::LadderNotAscending {
					step,
					value,
					previous,
				});
			}
			previous = Some(value);
		}
		Ok(Self(policy))
	}

	/// The values of the policy.
	#[must_use]
	pub const fn policy(&self) -> &BudgetPolicy {
		&self.0
	}

	/// How long after a search the next backlog search is due.
	///
	/// `fruitless` is the number of searches in a row that ended without a grab. The interval
	/// is [`BudgetPolicy::backlog_search`] after the first, twice that after the second, and
	/// [`BudgetPolicy::backlog_search_max`] from the third on: with the defaults 7, 14, 30 days.
	/// The second step never exceeds the longest interval.
	#[must_use]
	pub fn backlog_interval(&self, fruitless: u32) -> Duration {
		let first = self.0.backlog_search;
		let longest = self.0.backlog_search_max;
		match fruitless {
			0 | 1 => first,
			2 => first.saturating_mul(2).min(longest),
			_ => longest,
		}
	}

	/// How long after a search that found only releases the profile rejects the next search is
	/// due, on release night.
	///
	/// `rejected` is the number of searches in a row that found only such releases; searches
	/// that found nothing at all do not count. The first waits the first step of
	/// [`BudgetPolicy::release_night_ladder`], the second the second, and so on; once the
	/// ladder is used up its last step repeats.
	#[must_use]
	pub fn release_night_step(&self, rejected: u32) -> Duration {
		let ladder = &self.0.release_night_ladder;
		let position = usize::try_from(rejected.saturating_sub(1)).unwrap_or(usize::MAX);
		ladder
			.get(position)
			.or(ladder.last())
			.copied()
			// A checked policy always has a step; this is only what keeps the function total.
			.unwrap_or(self.0.backlog_search)
	}

	/// Where an item stands against its budget at `now`.
	///
	/// `first_observed_at` is when the caller first observed the item in its current state. It
	/// is the entry time wherever [`Derived::entered_at`] is `None`, which is how a budget comes
	/// to count from healer's own observations, though never from before
	/// [`Derived::not_before`]. The first-search budget is the exception: it
	/// counts from [`Derived::due_at`] when there is one, and from the entry time only for an
	/// item with no due time.
	///
	/// The answer is `None` when no budget runs:
	///
	/// - the state has no row in the table (`not_due`, `searching`, `grabbed`, `downloading`,
	///   `complete`);
	/// - a fact the row depends on is not known yet, for instance whether the media server
	///   lists the file;
	/// - the item is `held` or `excluded`. Neither can become overdue.
	///
	/// A `visible` item can be waiting for both of its checks. The one whose deadline comes
	/// first is reported, the file check on a tie.
	#[must_use]
	pub fn assess(
		&self,
		derived: &Derived,
		first_observed_at: Timestamp,
		now: Timestamp,
	) -> Option<BudgetCheck> {
		if derived.flags.held() || derived.flags.excluded() {
			return None;
		}
		let policy = &self.0;
		let observed_at = derived
			.not_before
			.map_or(first_observed_at, |floor| floor.max(first_observed_at));
		let entered_at = derived.entered_at.unwrap_or(observed_at);
		let (rule, from, budget) = match derived.clock {
			Clock::None => return None,
			Clock::FirstSearch => (
				BudgetRule::FirstSearch,
				derived.due_at.unwrap_or(entered_at),
				policy.first_search,
			),
			Clock::BacklogSearch {
				last_search_at,
				fruitless,
			} => (
				BudgetRule::BacklogSearch,
				last_search_at,
				self.backlog_interval(fruitless),
			),
			Clock::ReleaseNight {
				last_search_at,
				rejected,
			} => (
				BudgetRule::ReleaseNight,
				last_search_at,
				self.release_night_step(rejected),
			),
			Clock::Metadata => (BudgetRule::Metadata, entered_at, policy.metadata),
			Clock::Stalled => (BudgetRule::Stalled, entered_at, policy.stalled),
			Clock::Import { finished_at } => (
				BudgetRule::Import,
				finished_at.unwrap_or(entered_at),
				policy.import,
			),
			Clock::MediaServer => (BudgetRule::MediaServer, entered_at, policy.media_server),
			Clock::Checks {
				file_check,
				subtitles,
			} => {
				let subtitles_first = !file_check || policy.subtitles < policy.file_check;
				match (file_check, subtitles) {
					(false, false) => return None,
					(_, true) if subtitles_first => {
						(BudgetRule::Subtitles, entered_at, policy.subtitles)
					}
					_ => (BudgetRule::FileCheck, entered_at, policy.file_check),
				}
			}
			Clock::RejectedByProfile => (
				BudgetRule::RejectedByProfile,
				entered_at,
				policy.rejected_by_profile,
			),
		};
		let deadline = from.saturating_add(budget);
		Some(BudgetCheck {
			rule,
			deadline,
			overdue: now > deadline,
		})
	}
}

fn in_range(value: Duration) -> bool {
	(SHORTEST_BUDGET..=LONGEST_BUDGET).contains(&value)
}

#[cfg(test)]
mod tests;
