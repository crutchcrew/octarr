//! From observations to a state.

use super::budget::Budgets;
use super::item::{Clock, Derived, Flags, ItemState};
use super::observation::{
	Check, CheckResult, Fact, FileObservation, FileQuality, ItemObservation, Progress,
	QueueObservation, QueueStatus, Scheduled, SearchOutcome, TrackedState, TrackedStatus,
	TransferObservation, TransferState,
};
use super::time::{Timestamp, earliest};

/// Derives the state of one item from what has been observed about it.
///
/// The result is `None` when the observation is not an item at all: it is known not to be
/// monitored, itself or, for an episode, its series. Everything else yields a state. The
/// function never panics, reads no clock and allocates nothing, and the same arguments always
/// give the same result.
///
/// # How the state is chosen
///
/// The furthest evidence wins, in this order:
///
/// 1. **A file.** Listed by the media server with the file check and the subtitle check both
///    passed, the item is `complete`. Listed otherwise, it is `visible`. Not listed, or not
///    looked up yet, it is `imported`. A queue row or a transfer that is still there does not
///    pull the item back: an episode whose file came out of an unfinished pack is `imported`.
///    An upgrade that is wanted shows as a flag, not as an earlier state.
/// 2. **A queue row or a transfer.** A finished transfer, or a row the app has taken to its
///    import step, makes the item `downloaded`, or `import_blocked` when the row says the import
///    cannot go ahead. Before that the transfer decides: fetching metadata is `no_metadata`;
///    stalled with a known count of zero connected seeds is `stalled`, dated from the first
///    sight of that spell and never from before the last progress; otherwise moving, or
///    stopped part-way, is `downloading`; waiting with nothing downloaded is `grabbed`. A row
///    with no transfer known is `no_metadata` when the row says the metadata is missing,
///    `downloading` when its status says so, and `grabbed` otherwise.
/// 3. **Nothing on its way, and not due.** `not_due`, whatever searches have run.
/// 4. **Nothing on its way, and due.** A running search makes the item `searching`. Otherwise
///    the last finished search decides: nothing found is `no_release`; only releases the profile
///    rejects is `rejected_by_profile`, except inside the release-night window after the due
///    time, where the item stays `wanted`; a grab that has left no trace, or no search at all,
///    is `wanted`.
///
/// # When an item is due
///
/// Whichever comes first: its scheduled date, or the first sighting of a release. A queue row, a
/// transfer and a file each prove a release existed when they were first seen, so their times
/// count as sightings too. See [`Schedule::scheduled`](super::Schedule::scheduled) for the
/// scheduled date. `budgets` is needed for one value only, the length of the release-night
/// window.
///
/// # What is not known
///
/// A fact that is not known never counts as false. An unknown count of seeds does not make a
/// transfer `stalled`. The state is whatever the evidence at hand supports, and where that is
/// not enough for a budget, the clock stops instead. Each clock waits for what it presupposes:
///
/// - an `imported` item runs none until the media server has been asked;
/// - an item with a queue row or a transfer runs none until its file has been read and found
///   absent, because a download for an item that already has a file is not a stuck item;
/// - a row that reports missing metadata runs none without a transfer seen fetching it, since
///   the budget only counts while the transfer is active;
/// - a search budget runs only once the file, the queue, the transfer and the running search
///   have all been read and found absent, and the first-search budget needs the search history
///   read and empty as well.
#[must_use]
pub fn derive(observation: &ItemObservation, now: Timestamp, budgets: &Budgets) -> Option<Derived> {
	if observation.monitoring().is(false) {
		return None;
	}
	let file = observation.file.present();
	let queue = observation.queue.present();
	let transfer = observation.transfer.present();

	let scheduled = observation.schedule.scheduled();
	let sightings = [
		scheduled.at(),
		observation.first_release_seen_at,
		file.and_then(|file| file.first_seen_at),
		queue.and_then(|queue| queue.first_seen_at),
		transfer.and_then(|transfer| transfer.first_seen_at),
	];
	let due_at = sightings.into_iter().flatten().min();
	let due = matches!(scheduled, Scheduled::Always) || due_at.is_some_and(|at| at <= now);

	let stage = if let Some(file) = file {
		on_disk(observation, file)
	} else if queue.is_some() || transfer.is_some() {
		let stage = in_flight(queue, transfer);
		// A download only means a stuck item when the item has no file. Until that has been
		// read, the state stands and its clock does not run.
		if observation.file.is_absent() {
			stage
		} else {
			Stage {
				clock: Clock::None,
				..stage
			}
		}
	} else if due {
		seeking(observation, due_at, now, budgets)
	} else {
		Stage::of(ItemState::NotDue)
	};

	Some(Derived {
		state: stage.state,
		flags: flags(observation, file),
		entered_at: stage.entered_at,
		due_at,
		not_before: stage.not_before,
		clock: stage.clock,
	})
}

/// A state with what is known about its start and its budget.
struct Stage {
	state: ItemState,
	entered_at: Option<Timestamp>,
	/// A time the state cannot have been entered before, where `entered_at` does not tell.
	not_before: Option<Timestamp>,
	clock: Clock,
}

impl Stage {
	/// A state with no known start and no budget.
	const fn of(state: ItemState) -> Self {
		Self {
			state,
			entered_at: None,
			not_before: None,
			clock: Clock::None,
		}
	}
}

fn flags(observation: &ItemObservation, file: Option<&FileObservation>) -> Flags {
	let stopgap = file.is_some_and(|file| file.quality.is(FileQuality::BelowProfile));
	let upgrade_wanted = file.is_some_and(|file| file.upgrade_wanted.is(true));
	Flags::NONE
		.with_if(Flags::STOPGAP, stopgap)
		.with_if(Flags::UPGRADE_WANTED, upgrade_wanted)
		.with_if(Flags::HELD, observation.owner.held)
		.with_if(Flags::EXCLUDED, observation.owner.excluded)
}

/// The item has a file.
fn on_disk(observation: &ItemObservation, file: &FileObservation) -> Stage {
	let Some(listing) = observation.media_server.present() else {
		// Only a lookup that came back empty starts the clock. While the media server has not
		// answered, its silence says nothing about the file.
		let clock = if observation.media_server.is_absent() {
			Clock::MediaServer
		} else {
			Clock::None
		};
		return Stage {
			state: ItemState::Imported,
			entered_at: file.first_seen_at,
			not_before: None,
			clock,
		};
	};
	let file_check = passed(observation.file_check);
	let subtitles = passed(observation.subtitle_check);
	if let (Some(file_check), Some(subtitles)) = (file_check, subtitles) {
		// Complete from the moment the last of the three came true, if all three are dated.
		let times = [listing.first_seen_at, file_check.at, subtitles.at];
		let all_dated = times.iter().all(Option::is_some);
		let entered_at = if all_dated {
			times.into_iter().flatten().max()
		} else {
			None
		};
		return Stage {
			state: ItemState::Complete,
			entered_at,
			not_before: None,
			clock: Clock::None,
		};
	}
	Stage {
		state: ItemState::Visible,
		entered_at: listing.first_seen_at,
		not_before: None,
		clock: Clock::Checks {
			// A listing alone says nothing about audio, subtitles or the file audit.
			// Only a check that actually ran and failed can need attention.
			file_check: observation.file_check.is_known() && file_check.is_none(),
			subtitles: observation.subtitle_check.is_known() && subtitles.is_none(),
		},
	}
}

/// The check, if it is known to have passed.
fn passed(check: Fact<Check>) -> Option<Check> {
	match check {
		Fact::Known(check) if check.result == CheckResult::Passed => Some(check),
		Fact::Known(_) | Fact::Unknown => None,
	}
}

/// How far a transfer has come.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
	/// With the client and not started.
	Waiting,
	/// Active and without metadata.
	FetchingMetadata,
	/// Started and not finished.
	Underway,
	/// Receiving nothing, with no seed to receive from.
	Starved,
	/// Everything is downloaded.
	Finished,
}

fn phase(transfer: &TransferObservation) -> Phase {
	let progress = transfer.progress.known().copied();
	let full = progress.is_some_and(Progress::is_complete);
	match transfer.state {
		Fact::Known(TransferState::Completed) => Phase::Finished,
		// A transfer the client is still checking, or has given up on, is not finished however
		// much of it is there.
		Fact::Known(
			TransferState::Checking | TransferState::Error | TransferState::MissingFiles,
		) => Phase::Underway,
		// The state can lag behind the data: a transfer that has everything is finished even
		// when it is paused or queued.
		_ if full => Phase::Finished,
		Fact::Known(TransferState::FetchingMetadata) => Phase::FetchingMetadata,
		Fact::Known(TransferState::Stalled) if transfer.connected_seeds.is(0) => Phase::Starved,
		Fact::Known(TransferState::Downloading | TransferState::Stalled) => Phase::Underway,
		Fact::Known(TransferState::Queued | TransferState::Paused) | Fact::Unknown => {
			if progress.is_some_and(Progress::has_started) {
				Phase::Underway
			} else {
				Phase::Waiting
			}
		}
	}
}

/// When a finished transfer finished, as far as healer saw it.
fn finished_at(transfer: &TransferObservation) -> Option<Timestamp> {
	if transfer.state.is(TransferState::Completed) {
		transfer.state_since.or(transfer.last_progress_at)
	} else {
		transfer.last_progress_at
	}
}

/// Whether the app has taken the download to its import step.
fn at_import(queue: &QueueObservation) -> bool {
	queue.status.is(QueueStatus::Completed)
		|| matches!(
			queue.tracked_state,
			Fact::Known(
				TrackedState::ImportPending
					| TrackedState::ImportBlocked
					| TrackedState::Importing
					| TrackedState::Imported
			)
		)
}

/// Whether the app says the import cannot go ahead. Older versions have no state of their own
/// for it and report a pending import with a warning or an error instead.
fn import_blocked(queue: &QueueObservation) -> bool {
	let troubled = matches!(
		queue.tracked_status,
		Fact::Known(TrackedStatus::Warning | TrackedStatus::Error)
	);
	queue.tracked_state.is(TrackedState::ImportBlocked)
		|| (queue.tracked_state.is(TrackedState::ImportPending) && troubled)
}

/// The item has no file, and a queue row, a transfer or both.
fn in_flight(queue: Option<&QueueObservation>, transfer: Option<&TransferObservation>) -> Stage {
	let first_seen_at = earliest(
		queue.and_then(|queue| queue.first_seen_at),
		transfer.and_then(|transfer| transfer.first_seen_at),
	);
	let grabbed = Stage {
		state: ItemState::Grabbed,
		entered_at: first_seen_at,
		not_before: None,
		clock: Clock::None,
	};
	match transfer.map(|transfer| (transfer, phase(transfer))) {
		Some((transfer, Phase::Finished)) => at_import_step(queue, finished_at(transfer)),
		_ if queue.is_some_and(at_import) => at_import_step(queue, None),
		Some((transfer, Phase::FetchingMetadata)) => Stage {
			state: ItemState::NoMetadata,
			// Fetching metadata is something only an active transfer does, so the first sight
			// of that state is the moment the budget asks for.
			entered_at: transfer.state_since,
			// The row can have reported missing metadata, and so this same state, long before
			// any transfer was seen fetching it. The fetch was not seen before the transfer was.
			not_before: transfer.first_seen_at,
			clock: Clock::Metadata,
		},
		Some((transfer, Phase::Starved)) => Stage {
			state: ItemState::Stalled,
			// The budget is for an unbroken spell of no progress and no seeds, so it counts
			// from the first sight of that spell: a transfer that sat idle with seeds for half
			// a day and has just lost the last one is not overdue yet. Progress ends a spell,
			// so one that claims to be older than the last progress starts there instead.
			entered_at: transfer.starved_since.map(|since| {
				transfer
					.last_progress_at
					.map_or(since, |progress| since.max(progress))
			}),
			// The same holds where the start of the spell was not seen: progress made between
			// two passes that both found the transfer stalled starts the count again.
			not_before: transfer.last_progress_at,
			clock: Clock::Stalled,
		},
		Some((_, Phase::Underway)) => Stage::of(ItemState::Downloading),
		Some((_, Phase::Waiting)) => grabbed,
		None => match queue {
			// The metadata budget counts while the transfer is active, and with no transfer
			// seen fetching, nothing says that it is.
			Some(queue) if queue.has_metadata.is(false) => Stage::of(ItemState::NoMetadata),
			Some(queue) if queue.status.is(QueueStatus::Downloading) => {
				Stage::of(ItemState::Downloading)
			}
			_ => grabbed,
		},
	}
}

fn at_import_step(queue: Option<&QueueObservation>, finished_at: Option<Timestamp>) -> Stage {
	// The import budget counts from the end of the transfer in both states, so a download that
	// turns out to be blocked does not get a fresh half hour.
	let clock = Clock::Import { finished_at };
	if queue.is_some_and(import_blocked) {
		Stage {
			state: ItemState::ImportBlocked,
			entered_at: None,
			not_before: None,
			clock,
		}
	} else {
		Stage {
			state: ItemState::Downloaded,
			entered_at: finished_at,
			not_before: None,
			clock,
		}
	}
}

/// The item is due and has no file, no queue row and no transfer.
fn seeking(
	observation: &ItemObservation,
	due_at: Option<Timestamp>,
	now: Timestamp,
	budgets: &Budgets,
) -> Stage {
	if let Some(search) = observation.running_search.present() {
		return Stage {
			state: ItemState::Searching,
			entered_at: search.started_at,
			not_before: None,
			clock: Clock::None,
		};
	}
	// A search is only called for once it is certain that nothing is there, nothing is coming
	// and nothing is looking: until the file, the queue, the transfer and the running search
	// have all been read and found absent, no search budget runs.
	let certain = observation.file.is_absent()
		&& observation.queue.is_absent()
		&& observation.transfer.is_absent()
		&& observation.running_search.is_absent();
	let clock = |clock| if certain { clock } else { Clock::None };

	let Some(search) = observation.last_search.present() else {
		// An empty history starts the first-search budget. A history that has not been read
		// starts nothing.
		let never_searched = observation.last_search.is_absent();
		let first = if never_searched {
			clock(Clock::FirstSearch)
		} else {
			Clock::None
		};
		return Stage {
			state: ItemState::Wanted,
			entered_at: None,
			not_before: None,
			clock: first,
		};
	};
	let last_search_at = search.finished_at;
	let fruitless = search.fruitless;
	match search.outcome {
		SearchOutcome::NothingFound => Stage {
			state: ItemState::NoRelease,
			entered_at: search.outcome_since,
			not_before: None,
			clock: clock(Clock::BacklogSearch {
				last_search_at,
				fruitless,
			}),
		},
		SearchOutcome::OnlyRejected => {
			let window = budgets.policy().release_night_window;
			let window_end = due_at.map(|due_at| due_at.saturating_add(window));
			if window_end.is_some_and(|end| now < end) {
				return Stage {
					state: ItemState::Wanted,
					entered_at: None,
					// The ladder steps on the run of rejections alone: searches that found
					// nothing before the first release appeared must not use up its short steps.
					not_before: None,
					clock: clock(Clock::ReleaseNight {
						last_search_at,
						rejected: search.outcome_run,
					}),
				};
			}
			// The rejection began with the first search that found only rejected releases, but
			// not before release night was over.
			let entered_at = search
				.outcome_since
				.map(|since| window_end.map_or(since, |end| since.max(end)));
			Stage {
				state: ItemState::RejectedByProfile,
				entered_at,
				not_before: None,
				clock: clock(Clock::RejectedByProfile),
			}
		}
		// The grab left neither a queue row nor a transfer, so the item is wanted again.
		SearchOutcome::Grabbed => Stage {
			state: ItemState::Wanted,
			entered_at: None,
			not_before: None,
			clock: clock(Clock::BacklogSearch {
				last_search_at,
				fruitless,
			}),
		},
	}
}

#[cfg(test)]
mod tests;
