//! The playbooks of search and the queue, as the healer registers them with the action kernel:
//! one per cause it acts on, each with its class, the one operation its permit allows, and, for a
//! removal, the exact flags the cause calls for.

use octarr_core::actions::Class;
use octarr_tentacles::download::QueueMove;
use octarr_tentacles::sonarr::Removal;

use crate::cause::Cause;

/// What one playbook's action does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
	/// Grabs one release an interactive search found.
	Grab,
	/// Takes one row out of an arr's queue with these flags.
	Remove(Removal),
	/// Monitors one season.
	Monitor,
	/// Stops one transfer in its client.
	Pause,
	/// Checks one transfer's data again.
	Recheck,
	/// Moves one transfer in its client's queue.
	Reorder,
	/// Reports and sends nothing: class A0, or the owner told (ESC).
	Report,
}

/// One playbook of the catalogue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spec {
	/// The kernel's name for it.
	pub name: &'static str,
	/// The cause it acts on.
	pub cause: Cause,
	/// What the ledger and the settings call it.
	pub title: &'static str,
	/// Its class.
	pub class: Class,
	/// What its action does.
	pub act: Act,
}

/// Removal flags, each sent explicitly.
const fn removal(remove_from_client: bool, blocklist: bool) -> Removal {
	Removal {
		remove_from_client,
		blocklist,
		// the healer's planner looks again, inside its budget, never the arr on its
		// own the moment a release is blocked
		skip_redownload: true,
		change_category: false,
	}
}

/// A fake or dangerous payload, and a dead or metadata-less torrent: out of the client with its
/// data, the release blocked.
pub const PURGE: Removal = removal(true, true);
/// A stuck row that blocks other grabs, or a grab loop: the release blocked, the data kept.
pub const BLOCK: Removal = removal(false, true);
/// A redundant finished download, a row for nothing in the library, a ghost row: the row goes,
/// the data and the release stay as they are.
pub const RELEASE_ROW: Removal = removal(false, false);

/// The search playbooks.
pub const SEARCH_OVERDUE: Spec = Spec {
	name: "f-s1",
	cause: Cause::SearchOverdue,
	title: "F-S1 Grab what a backlog search found",
	class: Class::A1,
	act: Act::Grab,
};
pub const PACK_ONLY: Spec = Spec {
	name: "f-s2",
	cause: Cause::PackOnly,
	title: "F-S2 Grab the season pack that is the only release",
	class: Class::A1,
	act: Act::Grab,
};
pub const PACK_BEATS_SINGLES: Spec = Spec {
	name: "f-s3",
	cause: Cause::PackBeatsSingles,
	title: "F-S3 Prefer the season pack over worse singles",
	class: Class::A1,
	act: Act::Grab,
};
pub const SINGLES_ONLY: Spec = Spec {
	name: "f-s4",
	cause: Cause::SinglesOnly,
	title: "F-S4 Fall back to single episodes",
	class: Class::A1,
	act: Act::Grab,
};
pub const STARVATION: Spec = Spec {
	name: "f-s5",
	cause: Cause::SearchStarvation,
	title: "F-S5 Search missing items ahead of upgrades",
	class: Class::A0,
	act: Act::Report,
};
pub const UPGRADE: Spec = Spec {
	name: "f-s13",
	cause: Cause::UpgradeNeverSearched,
	title: "F-S13 Grab an upgrade nobody searched for",
	class: Class::A1,
	act: Act::Grab,
};
pub const RELEASE_NIGHT: Spec = Spec {
	name: "f-s15",
	cause: Cause::ReleaseNight,
	title: "F-S15 Grab on release night once the profile accepts a release",
	class: Class::A1,
	act: Act::Grab,
};
pub const RELEASE_NIGHT_WAIT: Spec = Spec {
	name: "f-s15-wait",
	cause: Cause::ReleaseNight,
	title: "F-S15 Hold until the profile takes a release",
	class: Class::A0,
	act: Act::Report,
};
pub const QUEUE_BLOCKS_GRABS: Spec = Spec {
	name: "f-d4",
	cause: Cause::QueueBlocksGrabs,
	title: "F-D4 Release the stuck row that blocks grabs, then search",
	class: Class::A1,
	act: Act::Remove(BLOCK),
};
pub const GRAB_LOOP: Spec = Spec {
	name: "f-d6",
	cause: Cause::GrabLoop,
	title: "F-D6 Stop a grab loop and block the release",
	class: Class::A1,
	act: Act::Remove(BLOCK),
};
pub const GRAB_LOOP_ESCALATE: Spec = Spec {
	name: "f-d6-escalate",
	cause: Cause::GrabLoop,
	title: "F-D6 Tell the owner about a grab loop",
	class: Class::Esc,
	act: Act::Report,
};
pub const UNCOVERED_SEASON: Spec = Spec {
	name: "f-r7",
	cause: Cause::UncoveredSeasons,
	title: "F-R7 Monitor an aired season nobody monitors",
	class: Class::A1,
	act: Act::Monitor,
};
pub const UNCOVERED_REPORT: Spec = Spec {
	name: "f-r7-report",
	cause: Cause::UncoveredSeasons,
	title: "F-R7 Report the uncovered seasons of an as-requested show",
	class: Class::A0,
	act: Act::Report,
};

/// The queue playbooks that destroy nothing.
pub const REDUNDANT: Spec = Spec {
	name: "f-i5",
	cause: Cause::RedundantDownload,
	title: "F-I5 Release a redundant finished download from the queue",
	class: Class::A1,
	act: Act::Remove(RELEASE_ROW),
};
pub const NOT_IN_LIBRARY: Spec = Spec {
	name: "f-i6",
	cause: Cause::NotInLibrary,
	title: "F-I6 Release a row for nothing in the library",
	class: Class::A1,
	act: Act::Remove(RELEASE_ROW),
};
pub const GHOST_ROW: Spec = Spec {
	name: "f-q9",
	cause: Cause::GhostQueueRow,
	title: "F-Q9 Remove a row whose transfer is gone",
	class: Class::A1,
	act: Act::Remove(RELEASE_ROW),
};
pub const DISK_PRESSURE: Spec = Spec {
	name: "f-q10",
	cause: Cause::DiskPressure,
	title: "F-Q10 Hold new transfers while the disk is short, largest first",
	class: Class::A1,
	act: Act::Pause,
};
pub const QUEUE_ORDER: Spec = Spec {
	name: "f-q3",
	cause: Cause::QueueStarvation,
	title: "F-Q3 Order the client's queue",
	class: Class::A1,
	act: Act::Reorder,
};

/// The queue playbooks that remove downloaded data.
pub const FAKE_PAYLOAD: Spec = Spec {
	name: "f-i1",
	cause: Cause::FakePayload,
	title: "F-I1 Remove a fake or dangerous payload and block it",
	class: Class::A2,
	act: Act::Remove(PURGE),
};
pub const DEAD_TORRENT: Spec = Spec {
	name: "f-q1",
	cause: Cause::StalledTransfer,
	title: "F-Q1 Remove a dead torrent and block it",
	class: Class::A2,
	act: Act::Remove(PURGE),
};
pub const NO_METADATA: Spec = Spec {
	name: "f-q2",
	cause: Cause::NoMetadata,
	title: "F-Q2 Remove a torrent that never got its metadata and block it",
	class: Class::A2,
	act: Act::Remove(PURGE),
};
pub const TRANSFER_RECHECK: Spec = Spec {
	name: "f-q4-recheck",
	cause: Cause::TransferError,
	title: "F-Q4 Recheck a transfer in error once",
	class: Class::A1,
	act: Act::Recheck,
};
pub const TRANSFER_ERROR: Spec = Spec {
	name: "f-q4",
	cause: Cause::TransferError,
	title: "F-Q4 Remove a transfer still in error after its recheck and block it",
	class: Class::A2,
	act: Act::Remove(PURGE),
};
pub const STORAGE_ESCALATE: Spec = Spec {
	name: "f-q4-escalate",
	cause: Cause::TransferError,
	title: "F-Q4 Tell the owner many transfers failed at once",
	class: Class::Esc,
	act: Act::Report,
};

/// Every playbook of the catalogue.
pub const ALL: [Spec; 27] = [
	SEARCH_OVERDUE,
	PACK_ONLY,
	PACK_BEATS_SINGLES,
	SINGLES_ONLY,
	STARVATION,
	UPGRADE,
	RELEASE_NIGHT,
	RELEASE_NIGHT_WAIT,
	QUEUE_BLOCKS_GRABS,
	GRAB_LOOP,
	GRAB_LOOP_ESCALATE,
	UNCOVERED_SEASON,
	UNCOVERED_REPORT,
	REDUNDANT,
	NOT_IN_LIBRARY,
	GHOST_ROW,
	DISK_PRESSURE,
	QUEUE_ORDER,
	FAKE_PAYLOAD,
	DEAD_TORRENT,
	NO_METADATA,
	TRANSFER_RECHECK,
	TRANSFER_ERROR,
	STORAGE_ESCALATE,
	REPLACE_DOWNLOAD,
	FILL_SEASON,
	REMOVED_ELSEWHERE,
];

/// What an agent's "replace this download" becomes for the row it names: the row out of the
/// queue with its data, the release blocked, and a search through the planner.
pub const REPLACE_DOWNLOAD: Spec = Spec {
	name: "replace-download",
	cause: Cause::StalledTransfer,
	title: "Replace one download: remove it with its data, block it, search again",
	class: Class::A2,
	act: Act::Remove(PURGE),
};

/// What an agent's "fill this season" becomes for each release it would grab.
pub const FILL_SEASON: Spec = Spec {
	name: "fill-season",
	cause: Cause::SearchOverdue,
	title: "Fill a season: grab what a search for it found",
	class: Class::A1,
	act: Act::Grab,
};

/// A transfer the healer tracked was removed on the Downloads page: no new grab on its own, and
/// the owner asked once whether to search for a replacement.
pub const REMOVED_ELSEWHERE: Spec = Spec {
	name: "removed-elsewhere",
	cause: Cause::SearchOverdue,
	title: "Ask whether to replace a download removed by hand",
	class: Class::Esc,
	act: Act::Report,
};

/// The playbook called `name`.
#[must_use]
pub fn find(name: &str) -> Option<&'static Spec> {
	ALL.iter().find(|spec| spec.name == name)
}

/// Where a move of F-Q3 sends a transfer, as the params name it.
#[must_use]
pub const fn move_name(to: QueueMove) -> &'static str {
	match to {
		QueueMove::Top => "top",
		QueueMove::Up => "up",
		QueueMove::Down => "down",
		QueueMove::Bottom => "bottom",
	}
}

/// The move `name` names.
#[must_use]
pub fn move_of(name: &str) -> Option<QueueMove> {
	[
		QueueMove::Top,
		QueueMove::Up,
		QueueMove::Down,
		QueueMove::Bottom,
	]
	.into_iter()
	.find(|to| move_name(*to) == name)
}
