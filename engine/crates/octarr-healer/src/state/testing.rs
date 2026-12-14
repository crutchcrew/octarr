//! Invented items for the tests of this module tree.

use std::time::Duration;

use super::observation::{
	Fact, FileObservation, ItemKey, ItemObservation, Listing, QueueObservation, Schedule,
	SearchObservation, SearchOutcome, TransferObservation, TransferState,
};
use super::time::Timestamp;

/// The moment every test calls "now" unless it says otherwise.
pub(crate) const T0: Timestamp = Timestamp::from_unix_seconds(1_750_000_000);

/// How long an episode of "Example Show" runs.
pub(crate) const RUNTIME: Duration = Duration::from_mins(45);

pub(crate) const fn seconds(count: u64) -> Duration {
	Duration::from_secs(count)
}

pub(crate) const fn minutes(count: u64) -> Duration {
	Duration::from_mins(count)
}

pub(crate) const fn hours(count: u64) -> Duration {
	Duration::from_hours(count)
}

pub(crate) const fn days(count: u64) -> Duration {
	Duration::from_hours(count * 24)
}

/// A time that long before [`T0`].
pub(crate) fn ago(duration: Duration) -> Timestamp {
	T0.saturating_sub(duration)
}

/// The schedule of an episode whose broadcast starts then and runs for [`RUNTIME`].
pub(crate) fn airing(air_date: Timestamp) -> Schedule {
	Schedule::Episode {
		air_date: Some(air_date),
		runtime: Fact::Known(RUNTIME),
	}
}

/// The schedule of an episode with no air date announced.
pub(crate) fn undated() -> Schedule {
	Schedule::Episode {
		air_date: None,
		runtime: Fact::Known(RUNTIME),
	}
}

/// S01E01 of "Example Show": monitored, in a monitored series, aired ten days before [`T0`],
/// and everything about it has been read and found empty.
pub(crate) fn episode() -> ItemObservation {
	ItemObservation {
		monitored: Fact::Known(true),
		series_monitored: Fact::Known(true),
		file: Fact::Known(None),
		queue: Fact::Known(None),
		transfer: Fact::Known(None),
		running_search: Fact::Known(None),
		last_search: Fact::Known(None),
		media_server: Fact::Known(None),
		..ItemObservation::new(
			ItemKey::Episode {
				series: 1,
				episode: 101,
			},
			airing(ago(days(10))),
		)
	}
}

/// The same episode before it has aired, with no date in sight.
pub(crate) fn unaired() -> ItemObservation {
	ItemObservation {
		schedule: undated(),
		..episode()
	}
}

/// A file first seen that long ago.
pub(crate) fn file_seen(since: Duration) -> Fact<Option<FileObservation>> {
	Fact::Known(Some(FileObservation {
		first_seen_at: Some(ago(since)),
		..FileObservation::default()
	}))
}

/// A queue row that says nothing but that it exists.
pub(crate) fn queued() -> Fact<Option<QueueObservation>> {
	Fact::Known(Some(QueueObservation::default()))
}

/// A transfer in that state, with nothing else known about it.
pub(crate) fn transfer_in(state: TransferState) -> TransferObservation {
	TransferObservation {
		state: Fact::Known(state),
		..TransferObservation::default()
	}
}

/// A listing first seen that long ago.
pub(crate) fn listed(since: Duration) -> Fact<Option<Listing>> {
	Fact::Known(Some(Listing {
		first_seen_at: Some(ago(since)),
	}))
}

/// A search that finished that long ago, the first with its outcome.
pub(crate) fn searched(outcome: SearchOutcome, since: Duration) -> Fact<Option<SearchObservation>> {
	let fruitless = u32::from(outcome != SearchOutcome::Grabbed);
	Fact::Known(Some(SearchObservation {
		finished_at: ago(since),
		outcome,
		fruitless,
		outcome_run: 1,
		outcome_since: Some(ago(since)),
	}))
}
