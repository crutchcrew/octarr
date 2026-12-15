//! What the cause engine reads: one [`ItemInput`] per tracked item and one [`SystemSnapshot`]
//! for everything around the items, with the thresholds of a [`Policy`].
//!
//! Whoever reads the apps fills these in. Nothing here knows the shape of an API response, and
//! nothing here holds a secret: a rejected credential is named by the variable it is read from.

use std::fmt;
use std::time::Duration;

use crate::classify::{Classification, RejectionClass, Unknown};
use crate::state::{
	BudgetCheck, Budgets, Derived, Fact, ItemKey, ItemObservation, Progress, Timestamp,
};

/// An app or a part of the platform an item depends on.
#[derive(
	Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum Service {
	/// The media manager for series.
	Sonarr,
	/// The media manager for movies.
	Radarr,
	/// The indexer manager.
	Prowlarr,
	/// The download client.
	DownloadClient,
	/// The media server.
	MediaServer,
	/// The request app.
	Requests,
	/// The proxy that solves indexer challenges.
	ChallengeProxy,
	/// The subtitle manager.
	Subtitles,
}

impl Service {
	/// The name the service is stored and shown under.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Sonarr => "sonarr",
			Self::Radarr => "radarr",
			Self::Prowlarr => "prowlarr",
			Self::DownloadClient => "download_client",
			Self::MediaServer => "media_server",
			Self::Requests => "requests",
			Self::ChallengeProxy => "challenge_proxy",
			Self::Subtitles => "subtitles",
		}
	}
}

impl fmt::Display for Service {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.as_str())
	}
}

/// Whether healer could talk to a service on its last try.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Reach {
	/// It answered.
	Up,
	/// It did not answer: a timeout, a refused connection or a server error.
	Unreachable,
	/// Its name did not resolve.
	NameNotResolved,
	/// It answered and refused healer's credentials.
	Rejected {
		/// The status code it answered with: 401, 403, or a ban.
		status: u16,
		/// The name of the variable the credential is read from. Never the credential.
		credential: String,
	},
}

/// One service and how it answered.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ServiceHealth {
	/// Which service.
	pub service: Service,
	/// Whether the service lives inside the network namespace of the VPN.
	pub vpn_namespaced: bool,
	/// How it answered.
	pub reach: Reach,
}

/// What healer knows about the storage behind the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Storage {
	/// Whether healer's own sentinel file under the data root is there.
	pub sentinel_present: Fact<bool>,
	/// Whether every root folder of the media managers reports itself accessible.
	pub roots_accessible: Fact<bool>,
	/// How many items have a file in this read.
	pub with_file: Fact<u64>,
	/// How many items had a file in the read before, if there was one.
	pub with_file_before: Option<u64>,
}

/// Free space where downloads land.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DiskSpace {
	/// Bytes free.
	pub free_bytes: u64,
	/// The floor below which nothing new is grabbed.
	pub floor_bytes: u64,
}

/// How the download client's active slots are used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Slots {
	/// Transfers that hold an active slot.
	pub active: u32,
	/// The most transfers that may be active at once.
	pub limit: u32,
	/// Transfers waiting for a slot.
	pub queued: u32,
	/// Since when the active transfer that has gone longest without progress has made none.
	/// `None` when every active transfer is moving.
	pub oldest_idle_since: Option<Timestamp>,
}

/// One indexer as the indexer manager reports it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IndexerStatus {
	/// The indexer manager's id for it.
	pub id: u64,
	/// Whether it is enabled at all. A disabled indexer is the owner's choice, not a fault.
	pub enabled: bool,
	/// Until when the indexer manager has backed it off, if it has.
	pub disabled_until: Option<Timestamp>,
	/// Since when healer has seen it fail or throttle, in the spell that still lasts.
	pub failing_since: Option<Timestamp>,
	/// Since when healer has seen it backed off by the indexer manager, in the spell that still
	/// lasts.
	pub backed_off_since: Option<Timestamp>,
	/// Whether its status stands in from an older read because its own indexer manager's read
	/// failed. Such a row says nothing of a recovery, whoever else answered.
	pub stale: bool,
}

/// A season of a tracked series, for coverage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SeasonCoverage {
	/// The season number. Season 0 holds the specials.
	pub number: u32,
	/// How many of its episodes have aired.
	pub aired_episodes: u32,
	/// Whether the season is monitored.
	pub monitored: bool,
}

/// The seasons of one tracked series.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SeriesCoverage {
	/// The series id.
	pub series: u64,
	/// Whether the owner has made a choice about this series' seasons that healer keeps to.
	pub owner_choice: bool,
	/// Its seasons.
	pub seasons: Vec<SeasonCoverage>,
}

/// What to do with aired seasons nobody monitors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CoveragePolicy {
	/// Every aired season is wanted: monitor it and search for it.
	#[default]
	AllAired,
	/// Only what was asked for is wanted: report the seasons once per series.
	AsRequested,
}

/// Safe mode as the owner and the last pass left it.
///
/// Safe mode latches: once storage has looked wrong, writes stay frozen until the owner says
/// storage is back, even when the next pass finds nothing wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SafeModeLatch {
	/// Whether the last pass left healer in safe mode.
	pub latched: bool,
	/// Whether the owner has since cleared it.
	pub owner_cleared: bool,
}

/// Everything around the items, read in the same pass.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SystemSnapshot {
	/// Whether every source of this snapshot was read. A snapshot that is not complete never
	/// resolves an incident about the platform.
	pub complete: bool,
	/// The storage behind the library.
	pub storage: Storage,
	/// Safe mode as the last pass and the owner left it.
	pub safe_mode: SafeModeLatch,
	/// Every service healer tried, and how it answered.
	pub services: Vec<ServiceHealth>,
	/// Free space where downloads land, when it was read.
	pub disk: Option<DiskSpace>,
	/// The download client's slots, when they were read.
	pub slots: Option<Slots>,
	/// The indexers.
	pub indexers: Vec<IndexerStatus>,
	/// Whether some indexer manager's indexers or statuses did not come in full with this pass,
	/// so the rows are not the whole set and nothing can be said of all of them.
	pub indexers_unread: bool,
	/// Whether the challenge proxy reports itself healthy.
	pub challenge_proxy_healthy: Fact<bool>,
	/// Whether each media manager has a recycle bin set.
	pub recycle_bins: Vec<(Service, Fact<bool>)>,
	/// The seasons of every tracked series.
	pub coverage: Vec<SeriesCoverage>,
	/// Unknown messages read outside any item, such as log lines.
	pub unknown: Vec<Unknown>,
}

impl SystemSnapshot {
	/// How a service answered, or `None` when healer did not try it.
	#[must_use]
	pub fn reach(&self, service: Service) -> Option<&Reach> {
		self.services
			.iter()
			.find(|health| health.service == service)
			.map(|health| &health.reach)
	}
}

/// The download that carries an item, beyond what [`ItemObservation`] holds.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct Download {
	/// The download id the queue row and the client share: the info hash, upper-cased.
	pub id: String,
	/// In how many reads in a row, each with the client reachable, the client did not list it.
	pub absent_reads: u32,
	/// Whether the queue row names no series or movie the media manager knows.
	pub unknown_title: bool,
	/// How much of the download the swarm as a whole holds, in thousandths. Recorded as
	/// evidence only: a thin swarm alone never makes a transfer dead.
	pub availability: Option<Progress>,
	/// The lowest link count of the download's video files.
	pub link_count: Option<u32>,
	/// Whether the download sits on the same filesystem as the library.
	pub same_filesystem: Fact<bool>,
	/// Whether the download was saved outside the root downloads are meant to land in.
	pub outside_root: Fact<bool>,
}

/// What a look inside the download's files found.
#[expect(
	clippy::struct_excessive_bools,
	reason = "Each flag is a separate finding of the inspection, any number of which can hold"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Inspection {
	/// An executable or another dangerous file, by extension or by its first bytes.
	pub dangerous: bool,
	/// How many video files it holds.
	pub video_files: u32,
	/// How many episodes the grab was mapped to, for a pack.
	pub expected_files: Option<u32>,
	/// How many archives it holds.
	pub archives: u32,
	/// Whether it is a disc folder structure.
	pub disc_structure: bool,
	/// A video that maps to this item, is not sample-sized, and runs well short of the runtime.
	pub damaged: bool,
	/// Whether its files span more than one season.
	pub multi_season: bool,
	/// Whether one file holds several episodes, or one episode is split over several files.
	pub multi_episode_file: bool,
	/// Whether some of its files are for episodes whose current file is at least as good.
	pub partly_redundant: bool,
	/// Since when a complete file inside an unfinished pack has been waiting to be imported.
	pub finished_waiting_since: Option<Timestamp>,
}

/// One release a search found.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct Candidate {
	/// Why the media manager rejected it. Empty when it was approved.
	pub rejections: Vec<RejectionClass>,
}

/// The last evidence search for an item.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct SearchEvidence {
	/// What it found.
	pub candidates: Vec<Candidate>,
	/// Whether the queued download the rejections point at is itself overdue.
	pub queue_blocker_overdue: bool,
}

/// Healer's own record of the grabs for an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct History {
	/// How many times the same release has been grabbed for the item.
	pub same_release_grabs: u32,
}

/// What an import or a grab for the item would do to the files in the library, as a preview
/// of its destination worked out before it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Preview {
	/// Files it would add where the library has none.
	pub adds: u32,
	/// Files in the library it would replace.
	pub replaces: u32,
}

/// The release prepared as a stopgap for an item every release of which the profile rejects,
/// by what the stopgap policy says of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StopgapCandidate {
	/// The rules it breaks are all on the allow-list.
	AllowListed,
	/// It breaks a rule outside the allow-list: the owner has to approve it.
	OutsideAllowList,
}

/// Everything the cause engine reads about one item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemInput {
	/// What was observed.
	pub observation: ItemObservation,
	/// The season number of an episode.
	pub season: Option<u32>,
	/// What [`derive`](crate::state::derive()) said. `None` for an item nobody monitors.
	pub derived: Option<Derived>,
	/// How the item stands against its budget, when one runs.
	pub budget: Option<BudgetCheck>,
	/// The download that carries it.
	pub download: Option<Download>,
	/// What a look inside the download found.
	pub inspection: Option<Inspection>,
	/// What the messages of its queue row or its import preview mean.
	pub messages: Option<Classification>,
	/// Its last evidence search.
	pub search: Option<SearchEvidence>,
	/// Healer's record of its grabs.
	pub history: History,
	/// Whether the item's file is below the cutoff of its profile.
	pub cutoff_unmet: Fact<bool>,
	/// What the import or grab that would fix it does to the library, when previewed.
	pub preview: Option<Preview>,
	/// The stopgap prepared for it, if any.
	pub stopgap: Option<StopgapCandidate>,
}

impl ItemInput {
	/// An input with its state derived and its budget assessed, and nothing else known.
	///
	/// `first_observed_at` is when the caller first saw the item in the state it is in.
	#[must_use]
	pub fn derive(
		observation: ItemObservation,
		first_observed_at: Timestamp,
		now: Timestamp,
		budgets: &Budgets,
	) -> Self {
		let derived = crate::state::derive(&observation, now, budgets);
		let budget = derived.and_then(|derived| budgets.assess(&derived, first_observed_at, now));
		Self {
			observation,
			season: None,
			derived,
			budget,
			download: None,
			inspection: None,
			messages: None,
			search: None,
			history: History::default(),
			cutoff_unmet: Fact::Unknown,
			preview: None,
			stopgap: None,
		}
	}

	/// The item.
	#[must_use]
	pub const fn key(&self) -> ItemKey {
		self.observation.key
	}

	/// Whether its budget has run out.
	#[must_use]
	pub fn overdue(&self) -> bool {
		self.budget.is_some_and(|check| check.overdue)
	}
}

/// The thresholds the detectors use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Policy {
	/// An active transfer without metadata this long is dead.
	pub metadata: Duration,
	/// A stalled transfer with no seed and no progress this long is dead.
	pub stalled: Duration,
	/// An active transfer without progress this long holds a slot it should not.
	pub idle_slot: Duration,
	/// The client must miss a download in this many reads in a row before its row is a ghost.
	pub ghost_reads: u32,
	/// For this long after an item is due, releases the profile rejects are release night.
	pub release_night_window: Duration,
	/// A drop in the number of items with a file above this, in thousandths, means storage.
	pub storage_drop_permille: u64,
	/// This many transfers in error at once means storage, not the transfers.
	pub mass_transfer_errors: usize,
	/// All indexers down this long needs a human.
	pub indexers_escalate: Duration,
	/// A complete file inside an unfinished pack waits this long before it is a cause.
	pub pack_waiting: Duration,
	/// The same release grabbed this many times is a loop.
	pub grab_loop: u32,
	/// What to do with aired seasons nobody monitors.
	pub coverage: CoveragePolicy,
	/// Imports are expected to be copies, so a copy is not a cause.
	pub copies_expected: bool,
}

impl Policy {
	/// The defaults, with the durations the budgets share taken from `budgets`.
	#[must_use]
	pub fn from_budgets(budgets: &Budgets) -> Self {
		let policy = budgets.policy();
		Self {
			metadata: policy.metadata,
			stalled: policy.stalled,
			release_night_window: policy.release_night_window,
			..Self::default()
		}
	}
}

impl Default for Policy {
	fn default() -> Self {
		Self {
			metadata: Duration::from_hours(2),
			stalled: Duration::from_hours(12),
			idle_slot: Duration::from_hours(1),
			ghost_reads: 2,
			release_night_window: Duration::from_hours(48),
			storage_drop_permille: 50,
			mass_transfer_errors: 5,
			indexers_escalate: Duration::from_mins(30),
			pack_waiting: Duration::from_hours(2),
			grab_loop: 2,
			coverage: CoveragePolicy::AllAired,
			copies_expected: false,
		}
	}
}
