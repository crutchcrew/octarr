//! The detectors of an item: its one cause, and how it groups.
//!
//! Structure comes first: the states the apps and the client report, the counts, the file
//! inspection. Message families come second, and only choose among what the structure leaves
//! open. An overdue item that nothing explains is filed under `F-X0`.
//!
//! The [`Platform`] is read before the items. Safe mode and a dependency outage supersede what
//! an item would otherwise show, because while they last what the item shows is noise.

use std::collections::BTreeSet;

use crate::cause::Cause;
use crate::classify::{Classification, Outlook, Signal};
use crate::state::{
	BudgetRule, Fact, ItemKey, ItemState, QueueStatus, Timestamp, TrackedState, TrackedStatus,
	TransferState,
};

use super::evidence::{Evidence, format_time};
use super::incident::IncidentKey;
use super::model::{ItemInput, Policy, Service, StopgapCandidate};
use super::platform::{Platform, lasted};
use super::shadow::{Previews, Stopgap};

/// Whether the client reports the item's transfer in error or with its files gone.
pub(super) fn transfer_error(input: &ItemInput) -> bool {
	input
		.observation
		.transfer
		.present()
		.is_some_and(|transfer| {
			transfer.state.is(TransferState::Error)
				|| transfer.state.is(TransferState::MissingFiles)
		})
}

/// Where an item is in the pipeline, for its detectors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
	Search,
	Queue,
	Import,
	Library,
}

fn stage(input: &ItemInput, state: ItemState) -> Stage {
	// What the client says of a live transfer comes before what the media manager's row says:
	// a row waiting to import a download whose files are gone is a transfer fault.
	if !state.has_file() && transfer_error(input) {
		return Stage::Queue;
	}
	let tracked = input
		.observation
		.queue
		.present()
		.and_then(|queue| queue.tracked_state.known().copied());
	let importing = matches!(
		tracked,
		Some(TrackedState::ImportPending | TrackedState::ImportBlocked | TrackedState::Importing)
	);
	match state {
		ItemState::Downloaded | ItemState::ImportBlocked => Stage::Import,
		_ if importing => Stage::Import,
		ItemState::Grabbed
		| ItemState::NoMetadata
		| ItemState::Downloading
		| ItemState::Stalled => Stage::Queue,
		ItemState::Imported | ItemState::Visible | ItemState::Complete => Stage::Library,
		ItemState::NotDue
		| ItemState::Wanted
		| ItemState::Searching
		| ItemState::NoRelease
		| ItemState::RejectedByProfile => Stage::Search,
	}
}

/// The media manager that holds the item.
const fn manager(item: ItemKey) -> Service {
	match item {
		ItemKey::Episode { .. } => Service::Sonarr,
		ItemKey::Movie { .. } => Service::Radarr,
	}
}

/// Whether the item, where it stands, depends on a service.
fn depends_on(input: &ItemInput, state: ItemState, service: Service) -> bool {
	match service {
		_ if service == manager(input.key()) => true,
		Service::DownloadClient => {
			input.download.is_some() || matches!(stage(input, state), Stage::Queue | Stage::Import)
		}
		Service::Prowlarr | Service::ChallengeProxy => stage(input, state) == Stage::Search,
		Service::MediaServer => matches!(state, ItemState::Imported | ItemState::Visible),
		Service::Subtitles => state == ItemState::Visible,
		Service::Sonarr | Service::Radarr | Service::Requests => false,
	}
}

/// The cause of one item, how it groups, and what the platform adds to its evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ItemCause {
	pub cause: Cause,
	pub key: IncidentKey,
	/// The evidence of the platform finding the item's cause comes from, if it does.
	pub platform: Vec<Evidence>,
}

/// What the item's messages name. A finding counts when it stands by itself, or when the
/// structure has already confirmed it: `confirmed`.
fn named(messages: Option<&Classification>, cause: Cause, confirmed: bool) -> bool {
	messages.is_some_and(|classification| {
		classification.findings.iter().any(|finding| {
			finding.causes.first() == Some(&cause)
				&& (confirmed || finding.signal == Signal::Sufficient)
		})
	})
}

/// Whether the download landed outside the downloads root or on another filesystem.
fn saved_elsewhere(input: &ItemInput) -> bool {
	input.download.as_ref().is_some_and(|download| {
		download.outside_root.is(true) || download.same_filesystem.is(false)
	})
}

/// The one cause of an item, or `None` when nothing is wrong with it yet.
///
/// `None` also for an item that is not tracked, not due, or excluded by the owner. An overdue
/// item always gets a cause.
pub(super) fn item(
	input: &ItemInput,
	platform: &Platform,
	policy: &Policy,
	now: Timestamp,
) -> Option<ItemCause> {
	let derived = input.derived?;
	if derived.flags.excluded() || derived.state == ItemState::NotDue {
		return None;
	}
	let own = match stage(input, derived.state) {
		Stage::Import => import(input, now, policy),
		Stage::Queue => queue(input, platform, now, policy),
		Stage::Search => search(input, now, policy),
		Stage::Library => library(input, policy),
	};
	let cause = own.or_else(|| input.overdue().then_some(Cause::Unclassified))?;

	if let Some(finding) = platform.superseding(|service| depends_on(input, derived.state, service))
	{
		return Some(ItemCause {
			cause: finding.cause,
			key: finding.key.clone(),
			platform: finding.evidence.clone(),
		});
	}
	let key = group(input, cause);
	// Only a key about the platform can be a platform finding's.
	let platform = if key.is_platform() {
		platform
			.finding(&key)
			.map_or_else(Vec::new, |finding| finding.evidence.clone())
	} else {
		Vec::new()
	};
	Some(ItemCause {
		cause,
		key,
		platform,
	})
}

/// The incident key an item's own cause groups under.
fn group(input: &ItemInput, cause: Cause) -> IncidentKey {
	use crate::cause::Area;
	// A condition of the whole client is one incident, whichever items it holds back.
	if matches!(cause, Cause::DiskPressure | Cause::QueueStarvation) {
		return IncidentKey::Platform { cause };
	}
	let download = input
		.download
		.as_ref()
		.filter(|download| !download.id.is_empty());
	let per_title = matches!(cause.area(), Area::Search | Area::ReleaseDecision);
	match (input.key(), download, input.season) {
		(_, Some(download), _) if matches!(cause.area(), Area::DownloadClient | Area::Import) => {
			IncidentKey::Download {
				id: download.id.clone(),
				cause,
			}
		}
		(ItemKey::Episode { series, .. }, _, Some(season)) if per_title => IncidentKey::Season {
			series,
			season,
			cause,
		},
		(ItemKey::Movie { movie }, _, _) if per_title => IncidentKey::Movie { movie, cause },
		(item, _, _) => IncidentKey::Item { item, cause },
	}
}

/// What is known around an item that shapes what would be done about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ItemContext {
	pub previews: Previews,
	pub recycle_bin: Fact<bool>,
	pub stopgap: Stopgap,
}

pub(super) fn context(input: &ItemInput, platform: &Platform) -> ItemContext {
	// The stopgap policy may act only once the rejection has lasted its whole budget.
	let waited = input
		.budget
		.is_some_and(|check| check.overdue && check.rule == BudgetRule::RejectedByProfile);
	let stopgap = match (waited, input.stopgap) {
		(false, _) => Stopgap::Waiting,
		(true, None) => Stopgap::NoCandidate,
		(true, Some(StopgapCandidate::AllowListed)) => Stopgap::AllowListed,
		(true, Some(StopgapCandidate::OutsideAllowList)) => Stopgap::NeedsApproval,
	};
	ItemContext {
		previews: Previews::of(input.preview),
		recycle_bin: platform.recycle_bin(manager(input.key())),
		stopgap,
	}
}

/// Getting a finished download into the library.
fn import(input: &ItemInput, now: Timestamp, policy: &Policy) -> Option<Cause> {
	let inspection = input.inspection.unwrap_or_default();
	let messages = input.messages.as_ref();
	// The structure already says the import is stuck, so a message that needs a second
	// signal has it.
	let says = |cause| named(messages, cause, true);
	let unknown_title = input
		.download
		.as_ref()
		.is_some_and(|download| download.unknown_title);

	let detectors: [(Cause, bool); 16] = [
		(
			Cause::FakePayload,
			inspection.dangerous || says(Cause::FakePayload),
		),
		(
			Cause::EnvironmentBlocksImport,
			says(Cause::EnvironmentBlocksImport),
		),
		// A truncated full-size file is what the media manager calls a sample: the inspection
		// is read before its verdict.
		(Cause::DamagedFile, inspection.damaged),
		(Cause::DiscStructure, inspection.disc_structure),
		(
			Cause::ArchiveNeedsExtraction,
			(inspection.archives > 0 && inspection.video_files == 0)
				|| says(Cause::ArchiveNeedsExtraction),
		),
		(Cause::RedundantDownload, says(Cause::RedundantDownload)),
		(
			Cause::NotInLibrary,
			unknown_title || says(Cause::NotInLibrary),
		),
		(Cause::UnparseableFiles, says(Cause::UnparseableFiles)),
		(
			Cause::IncompletePack,
			inspection
				.expected_files
				.is_some_and(|expected| inspection.video_files < expected)
				|| says(Cause::IncompletePack),
		),
		(Cause::ManualImportNeeded, says(Cause::ManualImportNeeded)),
		(Cause::PartlyRedundantPack, inspection.partly_redundant),
		(Cause::MultiSeasonImport, inspection.multi_season),
		(Cause::MultiEpisodeFile, inspection.multi_episode_file),
		(
			Cause::PackStillDownloading,
			lasted(inspection.finished_waiting_since, now, policy.pack_waiting),
		),
		(Cause::TitlePending, says(Cause::TitlePending)),
		(Cause::SavedElsewhere, saved_elsewhere(input)),
	];
	detectors
		.into_iter()
		.find_map(|(cause, fires)| fires.then_some(cause))
		.or_else(|| input.overdue().then_some(Cause::NotImported))
}

/// The download client and its queue.
fn queue(input: &ItemInput, platform: &Platform, now: Timestamp, policy: &Policy) -> Option<Cause> {
	let transfer = input.observation.transfer.present().copied();
	let state = |wanted| transfer.is_some_and(|transfer| transfer.state.is(wanted));
	let row = input.observation.queue.present().copied();

	// A ghost is a row whose transfer the client, answering, no longer lists: now, and in
	// enough reads before.
	let ghost = row.is_some()
		&& input.observation.transfer.is_absent()
		&& platform.client_reachable
		&& input
			.download
			.as_ref()
			.is_some_and(|download| download.absent_reads >= policy.ghost_reads);

	let fetching = state(TransferState::FetchingMetadata);
	let metadata_since = transfer
		.and_then(|transfer| transfer.state_since)
		.or_else(|| input.derived.and_then(|derived| derived.entered_at));
	let metadata_overdue = input
		.budget
		.is_some_and(|check| check.overdue && check.rule == BudgetRule::Metadata);
	let no_metadata =
		fetching && (lasted(metadata_since, now, policy.metadata) || metadata_overdue);

	// Dead takes all three: the client says stalled, no seed is connected, and no progress has
	// been made for the whole budget, by the spell healer saw or by the budget that counts it.
	// Progress ends a spell, so one that claims to be older than the last progress starts
	// there, as the state machine counts it. A thin swarm alone is never enough.
	let stalled_overdue = input
		.budget
		.is_some_and(|check| check.overdue && check.rule == BudgetRule::Stalled);
	let dead = transfer.is_some_and(|transfer| {
		let spell = transfer.starved_since.map(|since| {
			transfer
				.last_progress_at
				.map_or(since, |progress| since.max(progress))
		});
		transfer.state.is(TransferState::Stalled)
			&& transfer.connected_seeds.is(0)
			&& (lasted(spell, now, policy.stalled) || stalled_overdue)
	});

	let waiting = state(TransferState::Queued) || state(TransferState::Paused);
	let inspection = input.inspection.unwrap_or_default();

	let detectors: [(Cause, bool); 9] = [
		(Cause::TransferError, transfer_error(input)),
		(Cause::GhostQueueRow, ghost),
		(Cause::NoMetadata, no_metadata),
		(Cause::StalledTransfer, dead),
		(
			Cause::QueueStarvation,
			platform.starvation && state(TransferState::Queued),
		),
		(Cause::DiskPressure, platform.disk_pressure && waiting),
		(
			Cause::FakePayload,
			inspection.dangerous || named(input.messages.as_ref(), Cause::FakePayload, false),
		),
		(
			Cause::PackStillDownloading,
			lasted(inspection.finished_waiting_since, now, policy.pack_waiting),
		),
		(Cause::SavedElsewhere, saved_elsewhere(input)),
	];
	detectors
		.into_iter()
		.find_map(|(cause, fires)| fires.then_some(cause))
}

/// Search and the profile.
fn search(input: &ItemInput, now: Timestamp, policy: &Policy) -> Option<Cause> {
	let derived = input.derived?;
	let has_file = Fact::Known(false);
	let candidates = input
		.search
		.as_ref()
		.map_or(&[][..], |search| search.candidates.as_slice());
	let rejected: Vec<_> = candidates
		.iter()
		.filter(|candidate| !candidate.rejections.is_empty())
		.collect();
	let approved = candidates.len() - rejected.len();

	let queue_blocked = rejected
		.iter()
		.filter(|candidate| {
			candidate
				.rejections
				.iter()
				.any(|class| class.outlook(has_file) == Some(Outlook::QueueBlocked))
		})
		.count();
	let blocked = input
		.search
		.as_ref()
		.is_some_and(|search| search.queue_blocker_overdue)
		&& queue_blocked * 2 > rejected.len();

	let profile_only = approved == 0
		&& !rejected.is_empty()
		&& rejected.iter().all(|candidate| {
			candidate
				.rejections
				.iter()
				.all(|class| class.outlook(has_file) == Some(Outlook::ProfileRule))
		});
	// With no due time there is no release night to be in.
	let in_window = derived.due_at.is_some_and(|due| {
		now.duration_since(due)
			.is_none_or(|since| since < policy.release_night_window)
	});
	let rule = input
		.budget
		.filter(|check| check.overdue)
		.map(|check| check.rule);

	let detectors: [(Cause, bool); 5] = [
		(Cause::QueueBlocksGrabs, blocked),
		(
			Cause::GrabLoop,
			input.history.same_release_grabs >= policy.grab_loop,
		),
		// Release night is what the current search shows, never what a budget implies.
		(Cause::ReleaseNight, profile_only && in_window),
		(
			Cause::RejectedByProfile,
			(profile_only && !in_window) || derived.state == ItemState::RejectedByProfile,
		),
		// A search the budget calls for and that has not run, release-night step included.
		(
			Cause::SearchOverdue,
			matches!(
				rule,
				Some(
					BudgetRule::FirstSearch | BudgetRule::BacklogSearch | BudgetRule::ReleaseNight
				)
			),
		),
	];
	detectors
		.into_iter()
		.find_map(|(cause, fires)| fires.then_some(cause))
}

/// An item with a file: the media server, the checks, copies and upgrades.
fn library(input: &ItemInput, policy: &Policy) -> Option<Cause> {
	if let Some(check) = input.budget.filter(|check| check.overdue)
		&& matches!(
			check.rule,
			BudgetRule::MediaServer | BudgetRule::FileCheck | BudgetRule::Subtitles
		) {
		return Some(check.rule.cause());
	}
	// A copy: the library file has one link while the transfer it came from is still there.
	let copied = !policy.copies_expected
		&& input.observation.transfer.present().is_some()
		&& input
			.download
			.as_ref()
			.is_some_and(|download| download.link_count == Some(1));
	if copied {
		return Some(Cause::ImportCopied);
	}
	let file = input.observation.file.present()?;
	// Never searched since the file came: no search on record at all, or the last one
	// finished before the file was first seen. Without the times it cannot be told.
	let unsearched = match (input.observation.last_search, file.first_seen_at) {
		(Fact::Known(None), _) => true,
		(Fact::Known(Some(search)), Some(since)) => search.finished_at < since,
		_ => false,
	};
	(input.cutoff_unmet.is(true) && unsearched).then_some(Cause::UpgradeNeverSearched)
}

/// The fields an item's diagnosis rests on, in a fixed order.
pub(super) fn item_evidence(input: &ItemInput) -> Vec<Evidence> {
	let mut evidence = Vec::new();
	if let Some(derived) = input.derived {
		evidence.push(Evidence::new("item.state", derived.state));
		let flags: Vec<&str> = derived.flags.names().collect();
		if !flags.is_empty() {
			evidence.push(Evidence::new("item.flags", flags.join(",")));
		}
		if let Some(due) = derived.due_at {
			evidence.push(Evidence::new("item.due_at", format_time(due)));
		}
	}
	if let Some(check) = input.budget {
		evidence.push(Evidence::new("budget.rule", check.rule));
		evidence.push(Evidence::new(
			"budget.deadline",
			format_time(check.deadline),
		));
		evidence.push(Evidence::new("budget.overdue", check.overdue));
	}
	if let Some(cutoff_unmet) = input.cutoff_unmet.known() {
		evidence.push(Evidence::new("file.cutoff_unmet", cutoff_unmet));
	}
	if let Some(preview) = input.preview {
		evidence.push(Evidence::new("preview.adds", preview.adds));
		evidence.push(Evidence::new("preview.replaces", preview.replaces));
	}
	if let Some(candidate) = input.stopgap {
		let eligibility = match candidate {
			StopgapCandidate::AllowListed => "allow_listed",
			StopgapCandidate::OutsideAllowList => "outside_allow_list",
		};
		evidence.push(Evidence::new("stopgap.candidate", eligibility));
	}
	in_flight_evidence(input, &mut evidence);
	found_evidence(input, &mut evidence);
	evidence
}

/// What the queue row, the transfer and the download show.
fn in_flight_evidence(input: &ItemInput, evidence: &mut Vec<Evidence>) {
	if let Some(row) = input.observation.queue.present() {
		if let Some(status) = row.status.known() {
			evidence.push(Evidence::new("queue.status", queue_status(*status)));
		}
		if let Some(status) = row.tracked_status.known() {
			evidence.push(Evidence::new(
				"queue.trackedDownloadStatus",
				tracked_status(*status),
			));
		}
		if let Some(state) = row.tracked_state.known() {
			evidence.push(Evidence::new(
				"queue.trackedDownloadState",
				tracked_state(*state),
			));
		}
		if let Some(has_metadata) = row.has_metadata.known() {
			evidence.push(Evidence::new("queue.has_metadata", has_metadata));
		}
	}
	if let Some(transfer) = input.observation.transfer.present() {
		if let Some(state) = transfer.state.known() {
			evidence.push(Evidence::new("transfer.state", transfer_state(*state)));
		}
		if let Some(since) = transfer.state_since {
			evidence.push(Evidence::new("transfer.state_since", format_time(since)));
		}
		if let Some(progress) = transfer.progress.known() {
			evidence.push(Evidence::new(
				"transfer.progress_permille",
				progress.permille(),
			));
		}
		if let Some(seeds) = transfer.connected_seeds.known() {
			evidence.push(Evidence::new("transfer.connected_seeds", seeds));
		}
		if let Some(since) = transfer.starved_since {
			evidence.push(Evidence::new("transfer.starved_since", format_time(since)));
		}
		if let Some(at) = transfer.last_progress_at {
			evidence.push(Evidence::new("transfer.last_progress_at", format_time(at)));
		}
	}
	if let Some(download) = &input.download {
		evidence.push(Evidence::token("download.id", &download.id));
		if download.absent_reads > 0 {
			evidence.push(Evidence::new(
				"download.absent_reads",
				download.absent_reads,
			));
		}
		if download.unknown_title {
			evidence.push(Evidence::new("download.unknown_title", true));
		}
		if let Some(availability) = download.availability {
			evidence.push(Evidence::new(
				"download.availability_permille",
				availability.permille(),
			));
		}
		if let Some(links) = download.link_count {
			evidence.push(Evidence::new("download.link_count", links));
		}
		if let Some(same) = download.same_filesystem.known() {
			evidence.push(Evidence::new("download.same_filesystem", same));
		}
		if let Some(outside) = download.outside_root.known() {
			evidence.push(Evidence::new("download.outside_root", outside));
		}
	}
}

/// What the inspection, the messages, the search and the history show.
fn found_evidence(input: &ItemInput, evidence: &mut Vec<Evidence>) {
	if let Some(inspection) = input.inspection {
		let flags = [
			("inspection.dangerous", inspection.dangerous),
			("inspection.damaged", inspection.damaged),
			("inspection.disc_structure", inspection.disc_structure),
			("inspection.multi_season", inspection.multi_season),
			(
				"inspection.multi_episode_file",
				inspection.multi_episode_file,
			),
			("inspection.partly_redundant", inspection.partly_redundant),
		];
		evidence.extend(
			flags
				.into_iter()
				.filter(|(_, set)| *set)
				.map(|(field, _)| Evidence::new(field, true)),
		);
		evidence.push(Evidence::new(
			"inspection.video_files",
			inspection.video_files,
		));
		if inspection.archives > 0 {
			evidence.push(Evidence::new("inspection.archives", inspection.archives));
		}
		if let Some(expected) = inspection.expected_files {
			evidence.push(Evidence::new("inspection.expected_files", expected));
		}
		if let Some(since) = inspection.finished_waiting_since {
			evidence.push(Evidence::new(
				"inspection.finished_waiting_since",
				format_time(since),
			));
		}
	}
	if let Some(classification) = &input.messages {
		for finding in &classification.findings {
			evidence.push(Evidence::new("message.family", finding.family));
		}
		for unknown in &classification.unknown {
			// The fingerprint, never the text: the skeleton stays on the owner's machine.
			evidence.push(Evidence::new("message.unknown", unknown.fingerprint));
		}
	}
	if let Some(search) = &input.search {
		let approved = search
			.candidates
			.iter()
			.filter(|candidate| candidate.rejections.is_empty())
			.count();
		evidence.push(Evidence::new("search.candidates", search.candidates.len()));
		evidence.push(Evidence::new("search.approved", approved));
		evidence.push(Evidence::new(
			"search.queue_blocker_overdue",
			search.queue_blocker_overdue,
		));
		let classes: BTreeSet<&str> = search
			.candidates
			.iter()
			.flat_map(|candidate| candidate.rejections.iter().map(|class| class.as_str()))
			.collect();
		if !classes.is_empty() {
			evidence.push(Evidence::new(
				"search.rejections",
				classes.into_iter().collect::<Vec<_>>().join(","),
			));
		}
	}
	if input.history.same_release_grabs > 0 {
		evidence.push(Evidence::new(
			"history.same_release_grabs",
			input.history.same_release_grabs,
		));
	}
}

/// The status of a queue row by the name the media managers give it.
const fn queue_status(status: QueueStatus) -> &'static str {
	match status {
		QueueStatus::Queued => "queued",
		QueueStatus::Paused => "paused",
		QueueStatus::Downloading => "downloading",
		QueueStatus::Completed => "completed",
		QueueStatus::Delayed => "delay",
		QueueStatus::ClientUnavailable => "downloadClientUnavailable",
		QueueStatus::Warning => "warning",
		QueueStatus::Failed => "failed",
	}
}

const fn tracked_status(status: TrackedStatus) -> &'static str {
	match status {
		TrackedStatus::Ok => "ok",
		TrackedStatus::Warning => "warning",
		TrackedStatus::Error => "error",
	}
}

const fn tracked_state(state: TrackedState) -> &'static str {
	match state {
		TrackedState::Downloading => "downloading",
		TrackedState::ImportPending => "importPending",
		TrackedState::ImportBlocked => "importBlocked",
		TrackedState::Importing => "importing",
		TrackedState::Imported => "imported",
		TrackedState::FailedPending => "failedPending",
		TrackedState::Failed => "failed",
		TrackedState::Ignored => "ignored",
	}
}

const fn transfer_state(state: TransferState) -> &'static str {
	match state {
		TransferState::FetchingMetadata => "fetching_metadata",
		TransferState::Queued => "queued",
		TransferState::Downloading => "downloading",
		TransferState::Stalled => "stalled",
		TransferState::Paused => "paused",
		TransferState::Checking => "checking",
		TransferState::Completed => "completed",
		TransferState::Error => "error",
		TransferState::MissingFiles => "missing_files",
	}
}
