//! The cause engine on invented series, movies and downloads.

use std::collections::BTreeSet;
use std::time::Duration;

use proptest::prelude::*;

use super::*;
use crate::classify::{
	App, Classification, Facts, Family, Finding, Matched, Message, Origin, RejectionClass, Signal,
	classify,
};
use crate::state::{
	BudgetCheck, BudgetRule, Budgets, Check, Fact, FileObservation, FileQuality, ItemObservation,
	Listing, MinimumAvailability, Progress, QueueObservation, QueueStatus, Schedule,
	SearchObservation, SearchOutcome, TrackedState, TrackedStatus, TransferObservation,
	TransferState, missing_set,
};

use Fact::Known;

const T0: Timestamp = Timestamp::from_unix_seconds(1_750_000_000);
const SERIES: u64 = 7;
const MOVIE: u64 = 40;

const fn minutes(count: u64) -> Duration {
	Duration::from_mins(count)
}

const fn hours(count: u64) -> Duration {
	Duration::from_hours(count)
}

const fn days(count: u64) -> Duration {
	Duration::from_hours(count * 24)
}

fn ago(duration: Duration) -> Timestamp {
	T0.saturating_sub(duration)
}

fn later(duration: Duration) -> Timestamp {
	T0.saturating_add(duration)
}

const fn episode_key(episode: u64) -> ItemKey {
	ItemKey::Episode {
		series: SERIES,
		episode,
	}
}

/// Everything about an item read and found empty.
fn emptied(mut observation: ItemObservation) -> ItemObservation {
	observation.monitored = Known(true);
	observation.series_monitored = Known(true);
	observation.file = Known(None);
	observation.queue = Known(None);
	observation.transfer = Known(None);
	observation.running_search = Known(None);
	observation.last_search = Known(None);
	observation.media_server = Known(None);
	observation
}

/// An episode of season 1 of an invented series, aired that long ago.
fn aired(number: u64, since: Duration) -> ItemObservation {
	emptied(ItemObservation::new(
		episode_key(number),
		Schedule::Episode {
			air_date: Some(ago(since)),
			runtime: Known(minutes(45)),
		},
	))
}

fn episode(number: u64) -> ItemObservation {
	aired(number, days(10))
}

fn movie() -> ItemObservation {
	emptied(ItemObservation::new(
		ItemKey::Movie { movie: MOVIE },
		Schedule::Movie {
			year: Known(2020),
			minimum_availability: MinimumAvailability::Released,
			in_cinemas: None,
			digital_release: Some(ago(days(30))),
			physical_release: None,
		},
	))
}

/// The input for an item first seen in its state that long ago.
fn input(observation: &ItemObservation, first_observed: Duration) -> ItemInput {
	let mut input = ItemInput::derive(*observation, ago(first_observed), T0, &Budgets::default());
	if input.key().kind() == crate::state::ItemKind::Episode {
		input.season = Some(1);
	}
	input
}

fn wanted(number: u64) -> ItemInput {
	input(&episode(number), hours(1))
}

/// An episode whose download is with the client in this transfer.
fn in_client(number: u64, transfer: TransferObservation, id: &str) -> ItemInput {
	let mut observation = episode(number);
	observation.queue = Known(Some(QueueObservation {
		first_seen_at: Some(ago(days(2))),
		status: Known(QueueStatus::Downloading),
		..QueueObservation::default()
	}));
	observation.transfer = Known(Some(transfer));
	let mut input = input(&observation, hours(1));
	input.download = Some(Download {
		id: id.to_owned(),
		..Download::default()
	});
	input
}

/// An episode whose queue row stays while the client, answering, lists no transfer for it.
fn gone(number: u64, id: &str) -> ItemInput {
	let mut observation = episode(number);
	observation.queue = Known(Some(QueueObservation {
		first_seen_at: Some(ago(days(2))),
		status: Known(QueueStatus::Downloading),
		..QueueObservation::default()
	}));
	let mut input = input(&observation, hours(1));
	input.download = Some(Download {
		id: id.to_owned(),
		..Download::default()
	});
	input
}

/// A transfer the client reports stalled with no seed and no progress for that long.
fn starved(since: Duration) -> TransferObservation {
	TransferObservation {
		first_seen_at: Some(ago(days(2))),
		state: Known(TransferState::Stalled),
		state_since: Some(ago(since)),
		progress: Known(Progress::from_permille(300)),
		connected_seeds: Known(0),
		last_progress_at: Some(ago(since)),
		starved_since: Some(ago(since)),
	}
}

fn transfer_in(state: TransferState, since: Duration) -> TransferObservation {
	TransferObservation {
		first_seen_at: Some(ago(days(2))),
		state: Known(state),
		state_since: Some(ago(since)),
		progress: Known(Progress::NONE),
		connected_seeds: Known(0),
		..TransferObservation::default()
	}
}

fn dead(number: u64, id: &str) -> ItemInput {
	in_client(number, starved(hours(13)), id)
}

/// An episode whose download finished that long ago and is blocked at import.
fn finished(number: u64, since: Duration) -> ItemInput {
	let mut observation = episode(number);
	observation.queue = Known(Some(QueueObservation {
		first_seen_at: Some(ago(days(1))),
		status: Known(QueueStatus::Completed),
		tracked_status: Known(TrackedStatus::Warning),
		tracked_state: Known(TrackedState::ImportBlocked),
		has_metadata: Known(true),
	}));
	observation.transfer = Known(Some(TransferObservation {
		first_seen_at: Some(ago(days(1))),
		state: Known(TransferState::Completed),
		state_since: Some(ago(since)),
		progress: Known(Progress::COMPLETE),
		connected_seeds: Known(3),
		last_progress_at: Some(ago(since)),
		starved_since: None,
	}));
	let mut input = input(&observation, since);
	input.download = Some(Download {
		id: format!("FINISHED{number}"),
		..Download::default()
	});
	input
}

fn blocked(number: u64) -> ItemInput {
	finished(number, hours(1))
}

/// An episode with a file that is listed and has passed both checks.
fn complete(number: u64) -> ItemObservation {
	let mut observation = episode(number);
	observation.file = Known(Some(FileObservation {
		first_seen_at: Some(ago(days(5))),
		quality: Known(FileQuality::MeetsProfile),
		upgrade_wanted: Known(false),
	}));
	observation.media_server = Known(Some(Listing {
		first_seen_at: Some(ago(days(5))),
	}));
	observation.file_check = Known(Check::passed(Some(ago(days(5)))));
	observation.subtitle_check = Known(Check::passed(Some(ago(days(5)))));
	observation
}

/// An episode imported that long ago that the media server does not list.
fn unlisted(number: u64, since: Duration) -> ItemInput {
	let mut observation = episode(number);
	observation.file = Known(Some(FileObservation {
		first_seen_at: Some(ago(since)),
		..FileObservation::default()
	}));
	input(&observation, since)
}

fn health(service: Service, vpn_namespaced: bool, reach: Reach) -> ServiceHealth {
	ServiceHealth {
		service,
		vpn_namespaced,
		reach,
	}
}

/// A platform with nothing wrong.
fn system() -> SystemSnapshot {
	SystemSnapshot {
		complete: true,
		storage: Storage {
			sentinel_present: Known(true),
			roots_accessible: Known(true),
			with_file: Known(1000),
			with_file_before: Some(1000),
		},
		services: vec![
			health(Service::Sonarr, false, Reach::Up),
			health(Service::Radarr, false, Reach::Up),
			health(Service::MediaServer, false, Reach::Up),
			health(Service::DownloadClient, true, Reach::Up),
			health(Service::Prowlarr, true, Reach::Up),
			health(Service::ChallengeProxy, true, Reach::Up),
			health(Service::Subtitles, true, Reach::Up),
		],
		disk: Some(DiskSpace {
			free_bytes: 500,
			floor_bytes: 50,
		}),
		slots: Some(Slots {
			active: 2,
			limit: 3,
			queued: 0,
			oldest_idle_since: None,
		}),
		indexers: vec![
			IndexerStatus {
				id: 1,
				enabled: true,
				disabled_until: None,
				failing_since: None,
				backed_off_since: None,
				stale: false,
			},
			IndexerStatus {
				id: 2,
				enabled: true,
				disabled_until: None,
				failing_since: None,
				backed_off_since: None,
				stale: false,
			},
		],
		indexers_unread: false,
		challenge_proxy_healthy: Known(true),
		recycle_bins: vec![
			(Service::Sonarr, Known(true)),
			(Service::Radarr, Known(true)),
		],
		coverage: Vec::new(),
		unknown: Vec::new(),
		safe_mode: SafeModeLatch::default(),
	}
}

fn reach(system: &mut SystemSnapshot, service: Service, reach: &Reach) {
	for health in &mut system.services {
		if health.service == service {
			health.reach = reach.clone();
		}
	}
}

fn run_with(items: Vec<ItemInput>, system: SystemSnapshot) -> DiagnosisBatch {
	let observation = Observation {
		items,
		items_complete: true,
		system,
	};
	diagnose(&observation, &Policy::default(), T0)
}

fn run(items: Vec<ItemInput>) -> DiagnosisBatch {
	run_with(items, system())
}

fn cause_of(batch: &DiagnosisBatch, item: ItemKey) -> Option<Cause> {
	batch
		.items
		.iter()
		.find(|diagnosis| diagnosis.item == item)
		.and_then(|diagnosis| diagnosis.cause)
}

fn single(item: ItemInput) -> Option<Cause> {
	let key = item.key();
	cause_of(&run(vec![item]), key)
}

fn draft<'a>(batch: &'a DiagnosisBatch, key: &IncidentKey) -> Option<&'a IncidentDraft> {
	batch.incidents.iter().find(|draft| &draft.key == key)
}

fn keys(batch: &DiagnosisBatch) -> Vec<IncidentKey> {
	batch
		.incidents
		.iter()
		.map(|draft| draft.key.clone())
		.collect()
}

fn origin() -> Origin {
	Origin {
		app: App::Sonarr,
		version: "4.0.20.3012".parse().ok(),
	}
}

/// What the queue row of an item without a file says.
fn messages(texts: &[&str]) -> Classification {
	let messages: Vec<Message<'_>> = texts
		.iter()
		.map(|text| Message::new(Source::QueueStatus, text))
		.collect();
	classify(
		origin(),
		Facts {
			has_file: Known(false),
		},
		&messages,
	)
}

fn finding(family: Family, causes: &'static [Cause]) -> Finding {
	Finding {
		family,
		causes,
		matched: Matched::Template("{template}"),
		signal: Signal::Sufficient,
		rejection: None,
		outlook: None,
		message: 0,
	}
}

fn say(input: &mut ItemInput, family: Family, causes: &'static [Cause]) {
	input
		.messages
		.get_or_insert_with(|| messages(&[]))
		.findings
		.push(finding(family, causes));
}

fn inspect(input: &mut ItemInput) -> &mut Inspection {
	input.inspection.get_or_insert_with(Inspection::default)
}

fn rejected(classes: &[RejectionClass]) -> Candidate {
	Candidate {
		rejections: classes.to_vec(),
	}
}

fn searched(input: &mut ItemInput, candidates: Vec<Candidate>, queue_blocker_overdue: bool) {
	input.search = Some(SearchEvidence {
		candidates,
		queue_blocker_overdue,
	});
}

fn profile_only(input: &mut ItemInput) {
	searched(
		input,
		vec![
			rejected(&[RejectionClass::QualityNotWanted]),
			rejected(&[RejectionClass::AboveMaximumSize, RejectionClass::Language]),
		],
		false,
	);
}

// The import stage.

/// Each import signal with the cause it names, in the order of precedence.
/// What puts a signal on an item.
type Raise = fn(&mut ItemInput);

const IMPORT_SIGNALS: [(Cause, Raise); 14] = [
	(Cause::FakePayload, |input| inspect(input).dangerous = true),
	(Cause::EnvironmentBlocksImport, |input| {
		say(
			input,
			Family::Environment,
			&[Cause::EnvironmentBlocksImport],
		);
	}),
	(Cause::DamagedFile, |input| inspect(input).damaged = true),
	(Cause::DiscStructure, |input| {
		inspect(input).disc_structure = true;
	}),
	(Cause::ArchiveNeedsExtraction, |input| {
		let inspection = inspect(input);
		inspection.archives = 1;
		inspection.video_files = 0;
	}),
	(Cause::RedundantDownload, |input| {
		say(input, Family::Redundant, &[Cause::RedundantDownload]);
	}),
	(Cause::NotInLibrary, |input| {
		if let Some(download) = &mut input.download {
			download.unknown_title = true;
		}
	}),
	(Cause::UnparseableFiles, |input| {
		say(
			input,
			Family::Unparseable,
			&[Cause::UnparseableFiles, Cause::DiscStructure],
		);
	}),
	(Cause::IncompletePack, |input| {
		let inspection = inspect(input);
		inspection.expected_files = Some(3);
		inspection.video_files = 2;
	}),
	(Cause::ManualImportNeeded, |input| {
		say(input, Family::MatchedById, &[Cause::ManualImportNeeded]);
	}),
	(Cause::PartlyRedundantPack, |input| {
		inspect(input).partly_redundant = true;
	}),
	(Cause::MultiSeasonImport, |input| {
		inspect(input).multi_season = true;
	}),
	(Cause::MultiEpisodeFile, |input| {
		inspect(input).multi_episode_file = true;
	}),
	(Cause::PackStillDownloading, |input| {
		inspect(input).finished_waiting_since = Some(ago(hours(3)));
	}),
];

#[test]
fn each_import_signal_alone_names_its_cause() {
	for (cause, signal) in IMPORT_SIGNALS {
		let mut item = blocked(1);
		signal(&mut item);

		assert_eq!(single(item), Some(cause), "{cause}");
	}
}

#[test]
fn every_import_signal_wins_over_each_one_after_it() {
	for (at, (higher, raise)) in IMPORT_SIGNALS.iter().enumerate() {
		for (lower, lower_signal) in IMPORT_SIGNALS.iter().skip(at + 1) {
			let mut item = blocked(1);
			lower_signal(&mut item);
			raise(&mut item);

			assert_eq!(single(item), Some(*higher), "{higher} over {lower}");
		}
	}
}

#[test]
fn a_damaged_full_size_file_is_read_before_the_sample_verdict() {
	let mut sample = blocked(1);
	sample.messages = Some(messages(&["Unable to determine if file is a sample"]));
	let mut damaged = sample.clone();
	inspect(&mut damaged).damaged = true;

	let families: Vec<Family> = sample
		.messages
		.iter()
		.flat_map(|classification| classification.findings.iter().map(|found| found.family))
		.collect();

	assert_eq!(families, [Family::Sample]);
	assert_eq!(single(sample), Some(Cause::ManualImportNeeded));
	assert_eq!(single(damaged), Some(Cause::DamagedFile));
}

#[test]
fn the_apps_own_words_name_import_causes() {
	let cases = [
		("Caution: Found executable file", Cause::FakePayload),
		("Not enough free space", Cause::EnvironmentBlocksImport),
		(
			"Found archive file, might need to be extracted",
			Cause::ArchiveNeedsExtraction,
		),
	];
	for (text, cause) in cases {
		let mut item = blocked(1);
		item.messages = Some(messages(&[text]));

		assert_eq!(single(item), Some(cause), "{text}");
	}
}

#[test]
fn a_finished_download_with_no_cause_is_not_imported_once_overdue() {
	let overdue = blocked(1);
	let fresh = finished(2, minutes(10));

	let batch = run(vec![overdue, fresh]);

	assert_eq!(cause_of(&batch, episode_key(1)), Some(Cause::NotImported));
	assert_eq!(cause_of(&batch, episode_key(2)), None);
	assert_eq!(
		keys(&batch),
		[IncidentKey::Download {
			id: "FINISHED1".to_owned(),
			cause: Cause::NotImported,
		}]
	);
}

// The queue and the client.

#[test]
fn a_dead_transfer_is_one_with_no_seed_and_no_progress_for_twelve_hours() {
	let batch = run(vec![
		dead(1, "AAA"),
		in_client(2, starved(hours(11)), "BBB"),
	]);

	assert_eq!(
		cause_of(&batch, episode_key(1)),
		Some(Cause::StalledTransfer)
	);
	assert_eq!(cause_of(&batch, episode_key(2)), None);
}

#[test]
fn low_availability_alone_never_makes_a_transfer_dead() {
	// A slow pack: a thin swarm, one seed connected, still moving.
	let mut slow = in_client(
		1,
		TransferObservation {
			first_seen_at: Some(ago(days(3))),
			state: Known(TransferState::Downloading),
			state_since: Some(ago(days(3))),
			progress: Known(Progress::from_permille(200)),
			connected_seeds: Known(1),
			last_progress_at: Some(ago(minutes(10))),
			starved_since: None,
		},
		"SLOW",
	);
	if let Some(download) = &mut slow.download {
		download.availability = Some(Progress::from_permille(30));
	}
	// The client calls it stalled, but a seed is connected.
	let seeded = in_client(
		2,
		TransferObservation {
			connected_seeds: Known(2),
			..starved(days(1))
		},
		"SEEDED",
	);
	// No seed and no availability, but the client says it is downloading, and the caller's
	// budget says time is up: that is not enough either.
	let mut idle = in_client(
		3,
		TransferObservation {
			state: Known(TransferState::Downloading),
			..starved(days(1))
		},
		"IDLE",
	);
	if let Some(download) = &mut idle.download {
		download.availability = Some(Progress::NONE);
	}
	idle.budget = Some(BudgetCheck {
		rule: BudgetRule::Stalled,
		deadline: ago(hours(1)),
		overdue: true,
	});

	let batch = run(vec![slow, seeded, idle]);

	assert_eq!(cause_of(&batch, episode_key(1)), None);
	assert_eq!(cause_of(&batch, episode_key(2)), None);
	assert_eq!(cause_of(&batch, episode_key(3)), Some(Cause::Unclassified));
}

#[test]
fn a_transfer_without_metadata_for_two_hours_is_dead() {
	let long = in_client(
		1,
		transfer_in(TransferState::FetchingMetadata, hours(3)),
		"A",
	);
	let short = in_client(
		2,
		transfer_in(TransferState::FetchingMetadata, hours(1)),
		"B",
	);

	let batch = run(vec![long, short]);

	assert_eq!(cause_of(&batch, episode_key(1)), Some(Cause::NoMetadata));
	assert_eq!(cause_of(&batch, episode_key(2)), None);
}

#[test]
fn a_transfer_in_error_comes_before_a_ghost_row_which_comes_before_metadata() {
	let ghostly = |mut input: ItemInput, reads| {
		if let Some(download) = &mut input.download {
			download.absent_reads = reads;
		}
		input
	};
	let error = ghostly(
		in_client(1, transfer_in(TransferState::Error, hours(1)), "A"),
		3,
	);
	let missing = in_client(2, transfer_in(TransferState::MissingFiles, hours(1)), "B");
	let ghost = ghostly(gone(3, "C"), 2);
	// A row whose transfer the client still lists is no ghost, whatever earlier reads said.
	let listed = ghostly(
		in_client(
			5,
			transfer_in(TransferState::FetchingMetadata, hours(3)),
			"E",
		),
		2,
	);
	let once = ghostly(
		in_client(4, transfer_in(TransferState::Queued, hours(1)), "D"),
		1,
	);

	let batch = run(vec![error, missing, ghost, once, listed]);

	assert_eq!(cause_of(&batch, episode_key(1)), Some(Cause::TransferError));
	assert_eq!(cause_of(&batch, episode_key(2)), Some(Cause::TransferError));
	assert_eq!(cause_of(&batch, episode_key(3)), Some(Cause::GhostQueueRow));
	assert_eq!(cause_of(&batch, episode_key(4)), None);
	assert_eq!(cause_of(&batch, episode_key(5)), Some(Cause::NoMetadata));
}

#[test]
fn a_row_is_no_ghost_while_the_client_cannot_be_reached() {
	let mut ghost = in_client(1, transfer_in(TransferState::Queued, hours(1)), "A");
	if let Some(download) = &mut ghost.download {
		download.absent_reads = 5;
	}
	let mut down = system();
	reach(&mut down, Service::DownloadClient, &Reach::Unreachable);

	let batch = run_with(vec![ghost], down);

	// The item is not overdue and its own detectors are silenced, so only the outage shows.
	assert_eq!(cause_of(&batch, episode_key(1)), None);
	assert_eq!(
		keys(&batch),
		[IncidentKey::Service {
			service: Service::DownloadClient,
			cause: Cause::DependencyUnreachable,
		}]
	);
}

#[test]
fn slots_held_by_idle_transfers_starve_the_queued_ones() {
	let starving = |idle: Duration| {
		let mut system = system();
		system.slots = Some(Slots {
			active: 3,
			limit: 3,
			queued: 2,
			oldest_idle_since: Some(ago(idle)),
		});
		system
	};
	let waiting = || in_client(1, transfer_in(TransferState::Queued, hours(3)), "A");

	let batch = run_with(vec![waiting()], starving(hours(2)));
	let early = run_with(vec![waiting()], starving(minutes(30)));

	assert_eq!(
		cause_of(&batch, episode_key(1)),
		Some(Cause::QueueStarvation)
	);
	assert!(
		draft(
			&batch,
			&IncidentKey::Platform {
				cause: Cause::QueueStarvation
			}
		)
		.is_some()
	);
	assert_eq!(cause_of(&early, episode_key(1)), None);
}

#[test]
fn disk_pressure_holds_waiting_transfers_after_starvation() {
	let mut pressed = system();
	pressed.disk = Some(DiskSpace {
		free_bytes: 10,
		floor_bytes: 50,
	});
	let mut both = pressed.clone();
	both.slots = Some(Slots {
		active: 3,
		limit: 3,
		queued: 2,
		oldest_idle_since: Some(ago(hours(2))),
	});
	let paused = in_client(1, transfer_in(TransferState::Paused, hours(3)), "A");
	let queued = in_client(2, transfer_in(TransferState::Queued, hours(3)), "B");

	let pressure = run_with(vec![paused.clone(), queued.clone()], pressed);
	let starved = run_with(vec![paused, queued], both);

	assert_eq!(
		cause_of(&pressure, episode_key(1)),
		Some(Cause::DiskPressure)
	);
	assert_eq!(
		cause_of(&pressure, episode_key(2)),
		Some(Cause::DiskPressure)
	);
	assert_eq!(
		cause_of(&starved, episode_key(1)),
		Some(Cause::DiskPressure)
	);
	assert_eq!(
		cause_of(&starved, episode_key(2)),
		Some(Cause::QueueStarvation)
	);
}

#[test]
fn one_download_shared_by_episodes_is_one_incident() {
	let batch = run(vec![dead(1, "PACK"), dead(2, "PACK"), dead(3, "PACK")]);

	let key = IncidentKey::Download {
		id: "PACK".to_owned(),
		cause: Cause::StalledTransfer,
	};
	assert_eq!(keys(&batch), std::slice::from_ref(&key));
	assert_eq!(draft(&batch, &key).map(|draft| draft.items.len()), Some(3));
}

// Storage and safe mode.

#[test]
fn many_transfers_in_error_at_once_are_a_storage_incident() {
	let errors = |count: u64| {
		(1..=count)
			.map(|number| {
				in_client(
					number,
					transfer_in(TransferState::Error, hours(1)),
					&format!("E{number}"),
				)
			})
			.collect::<Vec<_>>()
	};

	let few = run(errors(4));
	let many = run(errors(5));

	assert!(!few.verdict.freeze_writes);
	assert!(
		few.items
			.iter()
			.all(|item| item.cause == Some(Cause::TransferError))
	);
	assert!(many.verdict.freeze_writes);
	assert!(many.verdict.pause_strikes);
	assert_eq!(keys(&many), [IncidentKey::SafeMode]);
	assert_eq!(
		draft(&many, &IncidentKey::SafeMode).map(|draft| draft.items.len()),
		Some(5)
	);
	assert!(
		many.items
			.iter()
			.all(|item| item.cause == Some(Cause::StorageMissing))
	);
}

/// A change to what is read about storage.
type Tamper = fn(&mut Storage);

#[test]
fn storage_that_looks_wrong_puts_healer_in_safe_mode() {
	let with = |change: fn(&mut Storage)| {
		let mut system = system();
		change(&mut system.storage);
		run_with(Vec::new(), system)
	};
	let cases: [(Tamper, bool); 6] = [
		(|_| {}, false),
		(|storage| storage.sentinel_present = Known(false), true),
		(|storage| storage.sentinel_present = Fact::Unknown, false),
		(|storage| storage.roots_accessible = Known(false), true),
		// A drop of more than five percent, and of exactly five.
		(|storage| storage.with_file = Known(940), true),
		(|storage| storage.with_file = Known(950), false),
	];
	for (at, (change, safe)) in cases.into_iter().enumerate() {
		let batch = with(change);

		assert_eq!(batch.verdict.freeze_writes, safe, "case {at}");
		assert_eq!(
			draft(&batch, &IncidentKey::SafeMode).is_some(),
			safe,
			"case {at}"
		);
	}
}

#[test]
fn safe_mode_supersedes_what_an_item_shows() {
	let mut fake = blocked(1);
	inspect(&mut fake).dangerous = true;
	let mut system = system();
	system.storage.sentinel_present = Known(false);

	let batch = run_with(vec![fake], system);

	assert_eq!(
		cause_of(&batch, episode_key(1)),
		Some(Cause::StorageMissing)
	);
	let safe = draft(&batch, &IncidentKey::SafeMode);
	assert_eq!(safe.map(|draft| draft.priority), Some(Priority::Immediate));
	assert_eq!(
		safe.map(|draft| draft.evidence.first().cloned()),
		Some(Some(Evidence::new("storage.sentinel_present", false)))
	);
}

// Dependencies.

#[test]
fn every_vpn_namespaced_app_down_at_once_is_one_incident() {
	let mut down = system();
	for service in [
		Service::DownloadClient,
		Service::Prowlarr,
		Service::ChallengeProxy,
		Service::Subtitles,
	] {
		reach(&mut down, service, &Reach::Unreachable);
	}
	let items = vec![dead(1, "A"), wanted(2), unlisted(3, hours(2))];

	let batch = run_with(items, down);

	assert_eq!(
		keys(&batch),
		[
			IncidentKey::Vpn,
			IncidentKey::Item {
				item: episode_key(3),
				cause: Cause::NotInMediaServer,
			},
		]
	);
	assert_eq!(cause_of(&batch, episode_key(1)), Some(Cause::VpnDown));
	assert_eq!(cause_of(&batch, episode_key(2)), Some(Cause::VpnDown));
	// The media server is outside the namespace: its own cause stands.
	assert_eq!(
		cause_of(&batch, episode_key(3)),
		Some(Cause::NotInMediaServer)
	);
	let vpn = draft(&batch, &IncidentKey::Vpn);
	assert_eq!(vpn.map(|draft| draft.items.len()), Some(2));
	assert_eq!(
		vpn.map(|draft| draft.proposal.class),
		Some(ActionClass::Escalate)
	);
	assert!(batch.verdict.pause_strikes);
	assert!(!batch.verdict.freeze_writes);
}

#[test]
fn one_namespaced_app_down_is_that_app_unreachable() {
	let mut down = system();
	reach(&mut down, Service::Prowlarr, &Reach::Unreachable);

	let batch = run_with(vec![wanted(1)], down);

	assert_eq!(
		keys(&batch),
		[IncidentKey::Service {
			service: Service::Prowlarr,
			cause: Cause::DependencyUnreachable,
		}]
	);
}

#[test]
fn names_that_do_not_resolve_are_one_incident() {
	let mut down = system();
	reach(&mut down, Service::Sonarr, &Reach::NameNotResolved);
	reach(&mut down, Service::MediaServer, &Reach::NameNotResolved);

	let batch = run_with(vec![wanted(1)], down);

	assert_eq!(keys(&batch), [IncidentKey::Dns]);
	assert_eq!(
		draft(&batch, &IncidentKey::Dns).map(|draft| draft.evidence.len()),
		Some(2 + detect::item_evidence(&wanted(1)).len())
	);
	assert_eq!(
		cause_of(&batch, episode_key(1)),
		Some(Cause::DependencyUnreachable)
	);
}

#[test]
fn a_refused_credential_is_named_by_its_variable_per_app() {
	let mut refused = system();
	let rejected = |credential: &str| Reach::Rejected {
		status: 401,
		credential: credential.to_owned(),
	};
	reach(
		&mut refused,
		Service::DownloadClient,
		&rejected("EXAMPLE_CLIENT_KEY"),
	);
	reach(
		&mut refused,
		Service::Radarr,
		&rejected("EXAMPLE_MOVIES_KEY"),
	);

	let batch = run_with(Vec::new(), refused);

	let client = IncidentKey::Service {
		service: Service::DownloadClient,
		cause: Cause::ClientRejectsAccess,
	};
	let movies = IncidentKey::Service {
		service: Service::Radarr,
		cause: Cause::CredentialRotated,
	};
	assert_eq!(keys(&batch), [movies, client.clone()]);
	let evidence = draft(&batch, &client).map(|draft| draft.evidence.clone());
	assert_eq!(
		evidence,
		Some(vec![
			Evidence::new("service.name", Service::DownloadClient),
			Evidence::new("service.status", 401),
			Evidence::new("service.credential_variable", "EXAMPLE_CLIENT_KEY"),
		])
	);
	assert!(batch.verdict.outage);
	// What a download shows while its client refuses healer is not its own doing.
	assert!(batch.verdict.pause_strikes);
	assert!(!batch.verdict.freeze_writes);
}

#[test]
fn indexers_are_one_incident_each_until_none_is_left() {
	let with = |first: Option<Duration>, second: Option<Duration>| {
		let mut system = system();
		system.indexers[0].failing_since = first.map(ago);
		system.indexers[1].failing_since = second.map(ago);
		system.indexers.push(IndexerStatus {
			id: 3,
			enabled: false,
			disabled_until: None,
			failing_since: Some(ago(days(1))),
			backed_off_since: None,
			stale: false,
		});
		run_with(Vec::new(), system)
	};

	let one = with(Some(hours(1)), None);
	let all_new = with(Some(hours(1)), Some(minutes(10)));
	let all_old = with(Some(hours(1)), Some(minutes(45)));

	assert_eq!(keys(&one), [IncidentKey::Indexer { id: 1 }]);
	assert_eq!(keys(&all_new), [IncidentKey::AllIndexers]);
	let class = |batch: &DiagnosisBatch| {
		draft(batch, &IncidentKey::AllIndexers).map(|draft| draft.proposal.class)
	};
	assert_eq!(class(&all_new), Some(ActionClass::A1));
	assert_eq!(class(&all_old), Some(ActionClass::Escalate));
}

#[test]
fn a_backed_off_indexer_is_unavailable_until_its_time() {
	let mut system = system();
	system.indexers[0].disabled_until = Some(later(hours(1)));
	system.indexers[1].disabled_until = Some(ago(hours(1)));

	let batch = run_with(Vec::new(), system);

	assert_eq!(keys(&batch), [IncidentKey::Indexer { id: 1 }]);
}

#[test]
fn the_challenge_proxy_and_the_recycle_bin_are_platform_incidents() {
	let mut system = system();
	system.challenge_proxy_healthy = Known(false);
	system.recycle_bins = vec![
		(Service::Sonarr, Known(true)),
		(Service::Radarr, Known(false)),
	];

	let batch = run_with(Vec::new(), system);

	let proxy = IncidentKey::Platform {
		cause: Cause::ChallengeProxyFailing,
	};
	let bin = IncidentKey::Service {
		service: Service::Radarr,
		cause: Cause::PermanentDelete,
	};
	assert_eq!(keys(&batch), [bin.clone(), proxy.clone()]);
	assert_eq!(
		draft(&batch, &proxy).map(|draft| draft.proposal.class),
		Some(ActionClass::Escalate)
	);
	assert_eq!(
		draft(&batch, &bin).map(|draft| draft.proposal.class),
		Some(ActionClass::A0)
	);
}

// Search and the profile.

#[test]
fn a_late_search_is_search_overdue() {
	assert_eq!(single(wanted(1)), Some(Cause::SearchOverdue));
	assert_eq!(single(input(&aired(1, hours(2)), hours(1))), None);
}

#[test]
fn rejected_releases_are_release_night_for_two_days_then_a_dead_end() {
	let mut night = input(&aired(1, hours(10)), hours(1));
	profile_only(&mut night);
	let mut dead_end = wanted(2);
	profile_only(&mut dead_end);
	let mut approved = wanted(3);
	searched(
		&mut approved,
		vec![rejected(&[RejectionClass::QualityNotWanted]), rejected(&[])],
		false,
	);
	let mut no_seeders = wanted(4);
	searched(
		&mut no_seeders,
		vec![rejected(&[RejectionClass::NoSeeders])],
		false,
	);

	let batch = run(vec![night, dead_end, approved, no_seeders]);

	assert_eq!(cause_of(&batch, episode_key(1)), Some(Cause::ReleaseNight));
	assert_eq!(
		cause_of(&batch, episode_key(2)),
		Some(Cause::RejectedByProfile)
	);
	assert_eq!(cause_of(&batch, episode_key(3)), Some(Cause::SearchOverdue));
	assert_eq!(cause_of(&batch, episode_key(4)), Some(Cause::SearchOverdue));
}

#[test]
fn search_causes_follow_their_precedence() {
	let blocker = || {
		vec![
			rejected(&[RejectionClass::InQueue]),
			rejected(&[RejectionClass::InQueue, RejectionClass::QualityNotWanted]),
			rejected(&[RejectionClass::QualityNotWanted]),
		]
	};
	// A queued blocker over a loop.
	let mut blocked_loop = input(&aired(1, hours(10)), hours(1));
	searched(&mut blocked_loop, blocker(), true);
	blocked_loop.history.same_release_grabs = 2;
	// A blocker that is not itself overdue blocks nothing.
	let mut patient = input(&aired(2, hours(10)), hours(1));
	searched(&mut patient, blocker(), false);
	patient.history.same_release_grabs = 2;
	// A loop over release night.
	let mut looping = input(&aired(3, hours(10)), hours(1));
	profile_only(&mut looping);
	looping.history.same_release_grabs = 2;
	// A queued row that does not dominate.
	let mut minority = wanted(4);
	searched(
		&mut minority,
		vec![
			rejected(&[RejectionClass::InQueue]),
			rejected(&[RejectionClass::QualityNotWanted]),
			rejected(&[RejectionClass::Language]),
		],
		true,
	);

	let batch = run(vec![blocked_loop, patient, looping, minority]);

	assert_eq!(
		cause_of(&batch, episode_key(1)),
		Some(Cause::QueueBlocksGrabs)
	);
	assert_eq!(cause_of(&batch, episode_key(2)), Some(Cause::GrabLoop));
	assert_eq!(cause_of(&batch, episode_key(3)), Some(Cause::GrabLoop));
	assert_eq!(cause_of(&batch, episode_key(4)), Some(Cause::SearchOverdue));
}

#[test]
fn a_season_blocked_by_its_profile_is_one_incident() {
	let mut items: Vec<ItemInput> = (1..=20)
		.map(|number| {
			let mut item = wanted(number);
			profile_only(&mut item);
			item
		})
		.collect();
	let mut film = input(&movie(), hours(1));
	profile_only(&mut film);
	items.push(film);

	let batch = run(items);

	let season = IncidentKey::Season {
		series: SERIES,
		season: 1,
		cause: Cause::RejectedByProfile,
	};
	let movie = IncidentKey::Movie {
		movie: MOVIE,
		cause: Cause::RejectedByProfile,
	};
	assert_eq!(keys(&batch), [season.clone(), movie]);
	assert_eq!(
		draft(&batch, &season).map(|draft| draft.items.len()),
		Some(20)
	);
}

#[test]
fn a_file_below_the_cutoff_that_was_never_searched_for_is_an_upgrade_never_searched() {
	let with_search = |since: Duration, cutoff_unmet: Fact<bool>| {
		let mut observation = complete(1);
		observation.file = Known(Some(FileObservation {
			first_seen_at: Some(ago(days(5))),
			quality: Known(FileQuality::MeetsProfile),
			upgrade_wanted: Known(true),
		}));
		observation.last_search = Known(Some(SearchObservation {
			finished_at: ago(since),
			outcome: SearchOutcome::Grabbed,
			fruitless: 0,
			outcome_run: 1,
			outcome_since: Some(ago(since)),
		}));
		let mut input = input(&observation, days(5));
		input.cutoff_unmet = cutoff_unmet;
		input
	};

	assert_eq!(
		single(with_search(days(6), Known(true))),
		Some(Cause::UpgradeNeverSearched)
	);
	assert_eq!(single(with_search(days(1), Known(true))), None);
	// An upgrade the profile would take is not a cutoff it misses: that needs its own fact.
	assert_eq!(single(with_search(days(6), Fact::Unknown)), None);
	assert_eq!(single(with_search(days(6), Known(false))), None);
	let mut never = input(&complete(2), days(5));
	never.cutoff_unmet = Known(true);
	assert_eq!(single(never), Some(Cause::UpgradeNeverSearched));
	assert_eq!(single(input(&complete(3), days(5))), None);
}

#[test]
fn an_imported_file_the_media_server_does_not_list_is_named_once_overdue() {
	let batch = run(vec![unlisted(1, hours(2)), unlisted(2, minutes(10))]);

	assert_eq!(
		cause_of(&batch, episode_key(1)),
		Some(Cause::NotInMediaServer)
	);
	assert_eq!(cause_of(&batch, episode_key(2)), None);
}

// Coverage, unknown messages, the fallback.

fn covered(policy: CoveragePolicy, disk_pressure: bool, owner_choice: bool) -> DiagnosisBatch {
	let mut system = system();
	system.coverage = vec![SeriesCoverage {
		series: SERIES,
		owner_choice,
		seasons: vec![
			SeasonCoverage {
				number: 0,
				aired_episodes: 3,
				monitored: false,
			},
			SeasonCoverage {
				number: 1,
				aired_episodes: 10,
				monitored: true,
			},
			SeasonCoverage {
				number: 2,
				aired_episodes: 8,
				monitored: false,
			},
			SeasonCoverage {
				number: 3,
				aired_episodes: 0,
				monitored: false,
			},
		],
	}];
	if disk_pressure {
		system.disk = Some(DiskSpace {
			free_bytes: 1,
			floor_bytes: 2,
		});
	}
	// An episode of the unmonitored season is not an item.
	let mut uncovered = episode(201);
	uncovered.monitored = Known(false);
	let observation = Observation {
		items: vec![input(&uncovered, hours(1))],
		items_complete: true,
		system,
	};
	let policy = Policy {
		coverage: policy,
		..Policy::default()
	};
	diagnose(&observation, &policy, T0)
}

#[test]
fn aired_seasons_nobody_monitors_are_one_finding_per_series_and_not_missing() {
	let key = IncidentKey::Series {
		series: SERIES,
		cause: Cause::UncoveredSeasons,
	};

	let batch = covered(CoveragePolicy::AllAired, false, false);

	let found = draft(&batch, &key);
	assert_eq!(
		found.map(|draft| draft.evidence.clone()),
		Some(vec![
			Evidence::new("series.id", SERIES),
			Evidence::new("season.unmonitored", "2 (8 aired)"),
		])
	);
	assert_eq!(
		found.map(|draft| draft.proposal.class),
		Some(ActionClass::A1)
	);
	assert!(found.is_some_and(|draft| draft.items.is_empty()));
	let [item] = batch.items.as_slice() else {
		panic!("one item");
	};
	assert_eq!(item.cause, None);
	assert_eq!(item.explanation.cause, Some(Cause::NotCounted));
	let mut uncovered = episode(201);
	uncovered.monitored = Known(false);
	assert!(missing_set([&uncovered], T0).is_empty());
}

#[test]
fn the_coverage_policy_decides_what_would_be_done() {
	let key = IncidentKey::Series {
		series: SERIES,
		cause: Cause::UncoveredSeasons,
	};
	let class = |batch: &DiagnosisBatch| draft(batch, &key).map(|draft| draft.proposal.class);

	assert_eq!(
		class(&covered(CoveragePolicy::AsRequested, false, false)),
		Some(ActionClass::A0)
	);
	assert_eq!(
		class(&covered(CoveragePolicy::AllAired, true, false)),
		Some(ActionClass::A3)
	);
	assert_eq!(class(&covered(CoveragePolicy::AllAired, false, true)), None);
}

#[test]
fn unknown_messages_are_counted_once_per_skeleton_for_the_digest() {
	let text = "Frobnicator refused the payload";
	let mut first = blocked(1);
	first.messages = Some(messages(&[text]));
	let mut second = blocked(2);
	second.messages = Some(messages(&[text, "Not enough free space"]));
	let mut system = system();
	system.unknown = messages(&[text]).unknown;

	let batch = run_with(vec![first, second], system);

	let [sighting] = batch.unknown.as_slice() else {
		panic!("one unknown message");
	};
	assert_eq!(sighting.count, 3);
	assert_eq!(sighting.source, Source::QueueStatus);
	assert_eq!(sighting.first_item, Some(episode_key(1)));
	assert_eq!(UnknownSighting::CAUSE.id(), "F-C5");
	assert_eq!(cause_of(&batch, episode_key(1)), Some(Cause::NotImported));
	assert_eq!(
		cause_of(&batch, episode_key(2)),
		Some(Cause::EnvironmentBlocksImport)
	);
}

#[test]
fn an_overdue_item_nothing_explains_is_unclassified_and_notifies() {
	let mut odd = in_client(1, transfer_in(TransferState::Checking, hours(1)), "ODD");
	odd.messages = Some(messages(&["Frobnicator refused the payload"]));
	odd.budget = Some(BudgetCheck {
		rule: BudgetRule::Metadata,
		deadline: ago(hours(1)),
		overdue: true,
	});

	let batch = run(vec![odd]);

	let key = IncidentKey::Item {
		item: episode_key(1),
		cause: Cause::Unclassified,
	};
	assert_eq!(keys(&batch), std::slice::from_ref(&key));
	let found = draft(&batch, &key);
	assert_eq!(found.map(|draft| draft.priority), Some(Priority::Immediate));
	assert!(found.is_some_and(|draft| {
		draft
			.evidence
			.iter()
			.any(|evidence| evidence.field() == "message.unknown")
	}));
}

#[test]
fn an_item_the_owner_excluded_opens_nothing() {
	let mut observation = episode(1);
	observation.owner.excluded = true;
	let item = input(&observation, hours(1));

	let batch = run(vec![item]);

	assert_eq!(batch.incidents, []);
	assert_eq!(
		batch
			.items
			.first()
			.map(|item| item.explanation.sentence.as_str()),
		Some("Left alone: the owner took it out of healer's hands.")
	);
}

// "Why is it missing?"

#[test]
fn an_item_not_due_is_explained_with_its_date_and_opens_nothing() {
	let mut dated = episode(1);
	dated.schedule = Schedule::Episode {
		air_date: Some(later(days(3))),
		runtime: Known(minutes(45)),
	};
	let mut undated = dated;
	undated.key = episode_key(2);
	undated.schedule = Schedule::Episode {
		air_date: None,
		runtime: Known(minutes(45)),
	};

	let batch = run(vec![input(&dated, hours(1)), input(&undated, hours(1))]);

	assert_eq!(batch.incidents, []);
	let sentences: Vec<(Option<Cause>, Option<Cause>, &str)> = batch
		.items
		.iter()
		.map(|item| {
			(
				item.cause,
				item.explanation.cause,
				item.explanation.sentence.as_str(),
			)
		})
		.collect();
	assert_eq!(
		sentences,
		[
			(
				None,
				Some(Cause::RequestNotDue),
				"Not due yet: expected 2025-06-18 15:06 UTC (F-R4)."
			),
			(
				None,
				Some(Cause::RequestNotDue),
				"Not due yet: no date is announced yet (F-R4)."
			),
		]
	);
}

#[test]
fn every_item_is_explained_in_one_sentence() {
	let items = vec![
		input(&complete(1), days(5)),
		in_client(2, starved(hours(2)), "A"),
		dead(3, "B"),
		unlisted(4, minutes(10)),
		wanted(5),
	];

	let batch = run(items.clone());

	let sentences: Vec<&str> = batch
		.items
		.iter()
		.map(|item| item.explanation.sentence.as_str())
		.collect();
	assert_eq!(
		sentences,
		[
			"Nothing is missing: it is in the library and has passed its checks.",
			"On its way: stalled, within its stalled budget until 2025-06-16 01:06 UTC.",
			"Missing: a transfer that receives nothing and has no seed to receive from (F-Q1).",
			"In the library: imported, within its media_server budget until 2025-06-15 15:26 UTC.",
			"Missing: a wanted item whose search is late (F-S1).",
		]
	);
	for (item, diagnosis) in items.iter().zip(&batch.items) {
		let alone = explain_item(item, &batch.platform, &Policy::default(), T0);

		assert_eq!(alone, diagnosis.explanation);
		assert!(alone.sentence.ends_with('.'));
		assert!(!alone.sentence.trim_end_matches('.').contains(". "));
		assert_ne!(alone.evidence, []);
	}
}

#[test]
fn evidence_is_the_fields_as_they_were_read() {
	let mut item = dead(1, "ABCDEF");
	if let Some(download) = &mut item.download {
		download.availability = Some(Progress::from_permille(0));
	}

	let evidence = detect::item_evidence(&item);

	let fields: Vec<String> = evidence.iter().map(ToString::to_string).collect();
	for expected in [
		"item.state = stalled",
		"budget.rule = stalled",
		"budget.overdue = true",
		"queue.status = downloading",
		"transfer.state = stalled",
		"transfer.connected_seeds = 0",
		"transfer.progress_permille = 300",
		"download.id = ABCDEF",
		"download.availability_permille = 0",
	] {
		assert!(fields.iter().any(|field| field == expected), "{expected}");
	}
}

// The lifecycle.

fn quiet() -> DiagnosisBatch {
	run(Vec::new())
}

fn partial(mut batch: DiagnosisBatch) -> DiagnosisBatch {
	batch.items_complete = false;
	batch
}

#[test]
fn an_incident_opens_stays_quiet_escalates_and_resolves() {
	let failing = run(vec![dead(1, "A")]);

	let opened = reconcile(&[], &failing, T0);
	let again = reconcile(&opened.incidents, &failing, later(minutes(5)));
	let mut failed = again.incidents.clone();
	if let Some(incident) = failed.first_mut() {
		incident.failed_verifications = ESCALATE_AFTER_FAILED_VERIFICATIONS;
	}
	let escalated = reconcile(&failed, &failing, later(minutes(10)));
	let still = reconcile(&escalated.incidents, &failing, later(minutes(15)));
	let resolved = reconcile(&still.incidents, &quiet(), later(minutes(20)));

	let key = IncidentKey::Download {
		id: "A".to_owned(),
		cause: Cause::StalledTransfer,
	};
	let notice = |state, reason| Notice {
		key: key.clone(),
		cause: Cause::StalledTransfer,
		state,
		reason,
	};
	assert_eq!(
		opened.notifications,
		[NotifyEvent::Digest(notice(
			IncidentState::Open,
			Reason::Opened
		))]
	);
	assert_eq!(
		opened.changes,
		[Change {
			key: key.clone(),
			from: None,
			to: IncidentState::Open,
		}]
	);
	assert_eq!(again.notifications, []);
	assert_eq!(again.changes, []);
	assert_eq!(
		again
			.incidents
			.first()
			.map(|incident| incident.last_seen_at),
		Some(later(minutes(5)))
	);
	assert_eq!(
		escalated.notifications,
		[NotifyEvent::Immediate(notice(
			IncidentState::Escalated,
			Reason::Changed
		))]
	);
	assert_eq!(still.notifications, []);
	assert_eq!(
		resolved.notifications,
		[NotifyEvent::Digest(notice(
			IncidentState::Resolved,
			Reason::Resolved
		))]
	);
	assert_eq!(resolved.incidents, []);
	let [incident] = resolved.resolved.as_slice() else {
		panic!("one incident");
	};
	assert_eq!(incident.state, IncidentState::Resolved);
	assert_eq!(incident.resolved_at, Some(later(minutes(20))));
	assert_eq!(incident.opened_at, T0);
}

#[test]
fn a_resolved_incident_whose_cause_returns_reopens() {
	let failing = run(vec![dead(1, "A")]);
	let opened = reconcile(&[], &failing, T0);
	let resolved = reconcile(&opened.incidents, &quiet(), later(hours(1)));

	let reopened = reconcile(&resolved.resolved, &failing, later(hours(2)));
	let unchanged = reconcile(&resolved.resolved, &quiet(), later(hours(2)));

	let [incident] = reopened.incidents.as_slice() else {
		panic!("one incident");
	};
	assert_eq!(incident.state, IncidentState::Open);
	assert_eq!(incident.opened_at, later(hours(2)));
	assert!(matches!(
		reopened.notifications.as_slice(),
		[NotifyEvent::Digest(Notice {
			reason: Reason::Reopened,
			..
		})]
	));
	assert_eq!(unchanged.notifications, []);
	// A resolved incident whose cause stays away is not carried along.
	assert_eq!(unchanged.incidents, []);
	assert_eq!(unchanged.resolved, []);
}

#[test]
fn decisions_human_work_and_safe_mode_notify_at_once() {
	let mut wide = blocked(1);
	inspect(&mut wide).multi_season = true;
	let decision = reconcile(&[], &run(vec![wide]), T0);
	let safe = reconcile(&[], &run_with(Vec::new(), sentinel_missing()), T0);

	assert!(matches!(
		decision.notifications.as_slice(),
		[NotifyEvent::Immediate(Notice {
			state: IncidentState::NeedsDecision,
			reason: Reason::Opened,
			..
		})]
	));
	assert!(matches!(
		safe.notifications.as_slice(),
		[NotifyEvent::Immediate(Notice {
			key: IncidentKey::SafeMode,
			..
		})]
	));
}

fn sentinel_missing() -> SystemSnapshot {
	let mut system = system();
	system.storage.sentinel_present = Known(false);
	system
}

#[test]
fn an_incident_is_not_resolved_by_a_partial_read_or_during_an_outage() {
	let failing = run(vec![dead(1, "A"), dead(2, "A")]);
	let opened = reconcile(&[], &failing, T0);
	let mut down = system();
	reach(&mut down, Service::Sonarr, &Reach::Unreachable);
	let mut unread = system();
	unread.complete = false;

	let after_partial = reconcile(&opened.incidents, &partial(quiet()), later(minutes(5)));
	let after_outage = reconcile(
		&opened.incidents,
		&run_with(Vec::new(), down),
		later(minutes(5)),
	);
	let after_unread = reconcile(
		&opened.incidents,
		&run_with(Vec::new(), unread),
		later(minutes(5)),
	);

	for plan in [&after_partial, &after_outage, &after_unread] {
		let item = plan
			.incidents
			.iter()
			.find(|incident| matches!(incident.key, IncidentKey::Download { .. }));
		assert_eq!(
			item.map(|incident| incident.state),
			Some(IncidentState::Open)
		);
	}
	assert_eq!(after_partial.notifications, []);
}

#[test]
fn a_partial_read_adds_items_and_a_complete_one_sets_them() {
	let both = run(vec![dead(1, "A"), dead(2, "A")]);
	let one = run(vec![dead(1, "A")]);
	let opened = reconcile(&[], &both, T0);

	let after_partial = reconcile(&opened.incidents, &partial(one.clone()), later(minutes(5)));
	let after_complete = reconcile(&opened.incidents, &one, later(minutes(5)));

	let items = |plan: &ReconcilePlan| {
		plan.incidents
			.first()
			.map_or_else(BTreeSet::new, |incident| incident.items.clone())
	};
	assert_eq!(
		items(&after_partial),
		BTreeSet::from([episode_key(1), episode_key(2)])
	);
	assert_eq!(items(&after_complete), BTreeSet::from([episode_key(1)]));
}

#[test]
fn platform_incidents_resolve_on_a_complete_platform_read() {
	let mut dns = system();
	reach(&mut dns, Service::Sonarr, &Reach::NameNotResolved);
	let opened = reconcile(&[], &run_with(Vec::new(), dns), T0);
	let mut unread = system();
	unread.complete = false;

	let after_unread = reconcile(
		&opened.incidents,
		&run_with(Vec::new(), unread),
		later(minutes(5)),
	);
	let after_partial_items = reconcile(&opened.incidents, &partial(quiet()), later(minutes(5)));

	let state = |plan: &ReconcilePlan| {
		plan.incidents
			.first()
			.or(plan.resolved.first())
			.map(|incident| incident.state)
	};
	assert_eq!(state(&opened), Some(IncidentState::Escalated));
	assert_eq!(state(&after_unread), Some(IncidentState::Escalated));
	assert_eq!(state(&after_partial_items), Some(IncidentState::Resolved));
}

#[test]
fn safe_mode_resolves_only_when_items_and_platform_are_read_in_full() {
	let opened = reconcile(&[], &run_with(Vec::new(), sentinel_missing()), T0);

	let mut cleared = system();
	cleared.safe_mode = SafeModeLatch {
		latched: true,
		owner_cleared: true,
	};
	let cleared = run_with(Vec::new(), cleared);

	let after_partial = reconcile(
		&opened.incidents,
		&partial(cleared.clone()),
		later(minutes(5)),
	);
	let after_full = reconcile(&opened.incidents, &cleared, later(minutes(5)));

	let state = |plan: &ReconcilePlan| {
		plan.incidents
			.first()
			.or(plan.resolved.first())
			.map(|incident| incident.state)
	};
	assert_eq!(state(&after_partial), Some(IncidentState::Open));
	assert_eq!(state(&after_full), Some(IncidentState::Resolved));
}

#[test]
fn an_incident_that_failed_verification_twice_escalates_even_unseen() {
	let failing = run(vec![dead(1, "A")]);
	let mut opened = reconcile(&[], &failing, T0).incidents;
	for incident in &mut opened {
		incident.state = IncidentState::Acting;
		incident.failed_verifications = 2;
	}

	let plan = reconcile(&opened, &partial(quiet()), later(minutes(5)));

	assert_eq!(
		plan.changes,
		[Change {
			key: IncidentKey::Download {
				id: "A".to_owned(),
				cause: Cause::StalledTransfer,
			},
			from: Some(IncidentState::Acting),
			to: IncidentState::Escalated,
		}]
	);
}

// Shadow proposals.

/// Previews of every item, showing these files added and replaced.
const fn previewed(adds: u32, replaces: u32) -> Previews {
	Previews {
		complete: true,
		adds,
		replaces,
	}
}

#[test]
fn proposals_say_what_they_destroy_and_never_offer_one_tap_for_it() {
	let target = IncidentKey::Download {
		id: "A".to_owned(),
		cause: Cause::FakePayload,
	};
	for cause in [
		Cause::FakePayload,
		Cause::StalledTransfer,
		Cause::NoMetadata,
		Cause::TransferError,
	] {
		let proposal = propose(cause, &target, 2, &Context::default());

		assert!(proposal.destructive, "{cause}");
		assert!(!proposal.one_tap, "{cause}");
		assert_eq!(proposal.class, ActionClass::A2, "{cause}");
	}
	for cause in [Cause::RedundantDownload, Cause::SearchOverdue] {
		let proposal = propose(cause, &target, 2, &Context::default());

		assert!(!proposal.destructive, "{cause}");
		assert_eq!(proposal.class, ActionClass::A1, "{cause}");
		assert!(!proposal.one_tap, "{cause}");
	}
	let replaces = Context {
		previews: previewed(0, 1),
		..Context::default()
	};
	for cause in [Cause::UnverifiedFile, Cause::PackForPartialSeason] {
		let proposal = propose(cause, &target, 2, &replaces);

		assert!(proposal.replaces_library_file, "{cause}");
		assert!(!proposal.one_tap, "{cause}");
	}
	let adds_only = Context {
		previews: previewed(1, 0),
		..Context::default()
	};
	let import = propose(Cause::ManualImportNeeded, &target, 1, &adds_only);
	assert!(import.one_tap);
	assert_eq!(
		import.summary,
		"Would import with the media manager's own mapping: download A (1 item)."
	);
	let report = propose(
		Cause::FakePayload,
		&target,
		1,
		&Context {
			adjust: Adjust::ReportOnly,
			..Context::default()
		},
	);
	assert_eq!(report.class, ActionClass::A0);
	assert!(!report.destructive);
}

#[test]
fn every_cause_has_a_proposal_that_keeps_one_tap_to_what_destroys_nothing() {
	let target = IncidentKey::Platform {
		cause: Cause::Unclassified,
	};
	for cause in Cause::ALL {
		let contexts = [
			Adjust::Standard,
			Adjust::Escalate,
			Adjust::Approval,
			Adjust::ReportOnly,
		]
		.into_iter()
		.flat_map(|adjust| {
			[
				Previews::default(),
				Previews {
					complete: false,
					adds: 1,
					replaces: 1,
				},
				previewed(0, 0),
				previewed(1, 0),
				previewed(1, 2),
			]
			.into_iter()
			.flat_map(move |previews| {
				[Fact::Unknown, Known(false), Known(true)]
					.into_iter()
					.flat_map(move |recycle_bin| {
						[
							Stopgap::Waiting,
							Stopgap::NoCandidate,
							Stopgap::AllowListed,
							Stopgap::NeedsApproval,
						]
						.map(|stopgap| Context {
							adjust,
							previews,
							recycle_bin,
							stopgap,
						})
					})
			})
		});
		for context in contexts {
			let proposal = propose(cause, &target, 0, &context);

			assert!(!proposal.playbook.is_empty(), "{cause}");
			assert!(proposal.summary.starts_with("Would "), "{cause}");
			assert!(
				!proposal.one_tap || !(proposal.destructive || proposal.replaces_library_file),
				"{cause}"
			);
			assert!(
				!proposal.one_tap || matches!(proposal.class, ActionClass::A2 | ActionClass::A3),
				"{cause}"
			);
		}
	}
	let classes: Vec<&str> = [
		ActionClass::A0,
		ActionClass::A1,
		ActionClass::A2,
		ActionClass::A3,
		ActionClass::Escalate,
	]
	.iter()
	.map(|class| class.as_str())
	.collect();
	assert_eq!(classes, ["A0", "A1", "A2", "A3", "ESC"]);
}

#[test]
fn incident_keys_print_in_a_stable_form() {
	let cases = [
		(IncidentKey::SafeMode, "safe_mode"),
		(IncidentKey::Vpn, "vpn"),
		(IncidentKey::Dns, "dns"),
		(IncidentKey::AllIndexers, "all_indexers"),
		(IncidentKey::Indexer { id: 3 }, "indexer:3"),
		(
			IncidentKey::Service {
				service: Service::DownloadClient,
				cause: Cause::ClientRejectsAccess,
			},
			"service:download_client:F-Q12",
		),
		(
			IncidentKey::Season {
				series: 7,
				season: 2,
				cause: Cause::RejectedByProfile,
			},
			"season:7:2:F-D1",
		),
		(
			IncidentKey::Item {
				item: episode_key(9),
				cause: Cause::Unclassified,
			},
			"episode:7:9:F-X0",
		),
	];
	for (key, expected) in cases {
		assert_eq!(key.to_string(), expected);
	}
}

// Properties.

/// Builders for items of every kind the tests use.
const BUILDERS: [fn(u64) -> ItemInput; 9] = [
	wanted,
	|number| dead(number, "SHARED"),
	|number| dead(number, &format!("OWN{number}")),
	blocked,
	|number| finished(number, minutes(5)),
	|number| input(&complete(number), days(5)),
	|number| unlisted(number, hours(3)),
	|number| in_client(number, transfer_in(TransferState::Error, hours(1)), "ERR"),
	|number| {
		let mut item = wanted(number);
		profile_only(&mut item);
		item
	},
];

proptest! {
	#[test]
	fn every_overdue_item_has_one_cause_and_order_does_not_matter(
		kinds in proptest::collection::vec(0..BUILDERS.len(), 0..12),
	) {
		let items: Vec<ItemInput> = kinds
			.iter()
			.enumerate()
			.map(|(number, kind)| {
				let number = u64::try_from(number).unwrap_or_default() + 1;
				BUILDERS.get(*kind).map_or_else(|| wanted(number), |build| build(number))
			})
			.collect();
		let mut reversed = items.clone();
		reversed.reverse();

		let batch = run(items);
		let other = run(reversed);

		for item in &batch.items {
			if item.overdue {
				prop_assert!(item.cause.is_some());
			}
			prop_assert_eq!(item.cause.is_some(), item.incident.is_some());
		}
		prop_assert_eq!(&batch.incidents, &other.incidents);
		let keys = keys(&batch);
		prop_assert!(keys.windows(2).all(|pair| pair[0] < pair[1]));
		let in_incidents: usize = batch.incidents.iter().map(|draft| draft.items.len()).sum();
		let with_cause = batch.items.iter().filter(|item| item.cause.is_some()).count();
		prop_assert_eq!(in_incidents, with_cause);
	}
}

// What one tap may approve, by what a preview says the action writes.

#[test]
fn an_import_is_one_tap_only_when_a_preview_shows_it_only_adds_files() {
	let target = IncidentKey::Download {
		id: "A".to_owned(),
		cause: Cause::ManualImportNeeded,
	};
	let with = |previews, recycle_bin| {
		propose(
			Cause::ManualImportNeeded,
			&target,
			1,
			&Context {
				previews,
				recycle_bin,
				..Context::default()
			},
		)
	};

	let unknown = with(Previews::default(), Known(true));
	let adds = with(previewed(1, 0), Known(true));
	let with_bin = with(previewed(0, 2), Known(true));
	let without_bin = with(previewed(0, 1), Known(false));
	let unknown_bin = with(previewed(0, 1), Fact::Unknown);

	assert!(!unknown.one_tap);
	assert!(
		unknown
			.summary
			.ends_with(", with no preview of what it writes.")
	);
	assert!(adds.one_tap);
	assert!(!adds.replaces_library_file);
	assert_eq!(
		adds.destination,
		Destination::Previewed {
			adds: 1,
			replaces: 0
		}
	);
	assert!(with_bin.replaces_library_file);
	assert!(!with_bin.one_tap);
	assert_eq!(with_bin.class, ActionClass::A2);
	assert!(with_bin.summary.ends_with(", replacing 2 library files."));
	assert_eq!(without_bin.class, ActionClass::A3);
	assert!(without_bin.summary.ends_with(", replacing 1 library file."));
	assert_eq!(unknown_bin.class, ActionClass::A3);
	assert!(!without_bin.one_tap && !unknown_bin.one_tap);
}

#[test]
fn a_pass_proposes_from_the_preview_of_every_item_it_groups() {
	let redundant = |number, preview| {
		let mut item = finished(number, hours(1));
		if let Some(download) = &mut item.download {
			download.id = "PACK".to_owned();
		}
		inspect(&mut item).partly_redundant = true;
		item.preview = preview;
		item
	};
	let key = IncidentKey::Download {
		id: "PACK".to_owned(),
		cause: Cause::PartlyRedundantPack,
	};
	let proposal = |items| draft(&run(items), &key).map(|draft| draft.proposal.clone());

	let adds = proposal(vec![
		redundant(
			1,
			Some(Preview {
				adds: 1,
				replaces: 0,
			}),
		),
		redundant(
			2,
			Some(Preview {
				adds: 1,
				replaces: 0,
			}),
		),
	]);
	let replaces = proposal(vec![
		redundant(
			1,
			Some(Preview {
				adds: 1,
				replaces: 0,
			}),
		),
		redundant(
			2,
			Some(Preview {
				adds: 0,
				replaces: 1,
			}),
		),
	]);
	let unknown = proposal(vec![
		redundant(
			1,
			Some(Preview {
				adds: 1,
				replaces: 0,
			}),
		),
		redundant(2, None),
	]);

	assert_eq!(adds.as_ref().map(|proposal| proposal.one_tap), Some(true));
	let replaces = replaces.as_ref();
	assert_eq!(
		replaces.map(|proposal| proposal.destination),
		Some(Destination::Previewed {
			adds: 1,
			replaces: 1
		})
	);
	assert_eq!(replaces.map(|proposal| proposal.one_tap), Some(false));
	assert_eq!(
		replaces.map(|proposal| proposal.class),
		Some(ActionClass::A2)
	);
	assert_eq!(
		unknown.map(|proposal| (proposal.destination, proposal.one_tap)),
		Some((Destination::Unpreviewed { replaces: 0 }, false))
	);
}

// Nothing secret or private leaves through evidence or the digest.

#[test]
fn credentials_in_evidence_are_masked_whole() {
	for (text, expected) in [
		(
			"Authorization: Basic dXNlcjpwYXNz",
			"Authorization: Basic [redacted]",
		),
		(
			"Authorization: Digest username=\"u\", nonce=\"n\"\nnext line",
			"Authorization: Digest [redacted]\nnext line",
		),
		(
			"password=\"two words here\" then",
			"password=\"[redacted]\" then",
		),
		("password=\"never closed", "password=\"[redacted]"),
		("token=abc ok", "token=[redacted] ok"),
	] {
		assert_eq!(Evidence::new("message", text).value(), expected, "{text}");
	}
	// An identifier that does not look like one is never kept.
	assert_eq!(
		Evidence::token("download.id", "Basic dXNlcjpwYXNz").value(),
		REDACTED
	);
	assert_eq!(
		Evidence::token("download.id", "ABC-12_3.x").value(),
		"ABC-12_3.x"
	);
}

#[test]
fn unknown_messages_leave_by_their_fingerprint_and_never_their_words() {
	let text = "Frobnicator refused the payload";
	let mut item = blocked(1);
	item.messages = Some(messages(&[text]));

	let batch = run(vec![item.clone()]);

	let [sighting] = batch.unknown.as_slice() else {
		panic!("one unknown message");
	};
	assert_ne!(sighting.local_skeleton(), "");
	assert!(!format!("{sighting:?}").contains(sighting.local_skeleton()));
	let evidence = detect::item_evidence(&item);
	let unknown = evidence
		.iter()
		.find(|evidence| evidence.field() == "message.unknown");
	assert_eq!(
		unknown.map(Evidence::value),
		Some(sighting.fingerprint.to_string().as_str())
	);
	assert!(
		evidence
			.iter()
			.all(|evidence| !evidence.value().contains("Frobnicator"))
	);
}

// The outage guard and safe mode.

#[test]
fn a_client_that_refuses_healer_pauses_strikes() {
	let mut refused = system();
	reach(
		&mut refused,
		Service::DownloadClient,
		&Reach::Rejected {
			status: 403,
			credential: "EXAMPLE_CLIENT_KEY".to_owned(),
		},
	);

	let batch = run_with(Vec::new(), refused);

	assert!(batch.verdict.pause_strikes);
	assert_eq!(
		keys(&batch),
		[IncidentKey::Service {
			service: Service::DownloadClient,
			cause: Cause::ClientRejectsAccess,
		}]
	);
}

#[test]
fn safe_mode_holds_until_the_owner_clears_it() {
	let latched = |owner_cleared| {
		let mut system = system();
		system.safe_mode = SafeModeLatch {
			latched: true,
			owner_cleared,
		};
		run_with(vec![dead(1, "A")], system)
	};
	let opened = reconcile(&[], &run_with(Vec::new(), sentinel_missing()), T0);

	let held = latched(false);
	let cleared = latched(true);
	let after_held = reconcile(&opened.incidents, &held, later(minutes(5)));
	let after_quiet = reconcile(&opened.incidents, &quiet(), later(minutes(5)));

	assert!(held.verdict.freeze_writes);
	assert_eq!(cause_of(&held, episode_key(1)), Some(Cause::StorageMissing));
	assert_eq!(
		draft(&held, &IncidentKey::SafeMode).and_then(|draft| draft.evidence.first().cloned()),
		Some(Evidence::new("safe_mode.latched", true))
	);
	assert!(!cleared.verdict.freeze_writes);
	assert_eq!(
		cause_of(&cleared, episode_key(1)),
		Some(Cause::StalledTransfer)
	);
	for plan in [&after_held, &after_quiet] {
		assert_eq!(
			plan.incidents
				.iter()
				.find(|incident| incident.key == IncidentKey::SafeMode)
				.map(|incident| incident.state),
			Some(IncidentState::Open)
		);
		assert_eq!(plan.resolved, []);
	}
}

// Live facts before the row, and before what was read before.

#[test]
fn a_transfer_whose_files_are_gone_is_named_before_its_import_row() {
	let mut item = blocked(1);
	item.observation.transfer = Known(Some(transfer_in(TransferState::MissingFiles, hours(1))));

	assert_eq!(single(item), Some(Cause::TransferError));
}

#[test]
fn progress_ends_a_starved_spell() {
	let mut transfer = starved(hours(13));
	transfer.last_progress_at = Some(ago(hours(2)));

	assert_eq!(single(in_client(1, transfer, "A")), None);
}

// Search and the stopgap.

#[test]
fn release_night_needs_a_profile_only_rejection_now() {
	let mut item = input(&aired(1, hours(10)), hours(1));
	item.budget = Some(BudgetCheck {
		rule: BudgetRule::ReleaseNight,
		deadline: ago(hours(1)),
		overdue: true,
	});

	assert_eq!(single(item), Some(Cause::SearchOverdue));
}

#[test]
fn a_dead_end_is_explained_until_the_stopgap_may_act() {
	let dead_end = |waited, stopgap| {
		let mut item = wanted(1);
		profile_only(&mut item);
		item.budget = Some(BudgetCheck {
			rule: BudgetRule::RejectedByProfile,
			deadline: ago(hours(1)),
			overdue: waited,
		});
		item.stopgap = stopgap;
		let key = IncidentKey::Season {
			series: SERIES,
			season: 1,
			cause: Cause::RejectedByProfile,
		};
		draft(&run(vec![item]), &key).map(|draft| draft.proposal.class)
	};

	assert_eq!(
		dead_end(false, Some(StopgapCandidate::AllowListed)),
		Some(ActionClass::A0)
	);
	assert_eq!(dead_end(true, None), Some(ActionClass::A0));
	assert_eq!(
		dead_end(true, Some(StopgapCandidate::AllowListed)),
		Some(ActionClass::A2)
	);
	assert_eq!(
		dead_end(true, Some(StopgapCandidate::OutsideAllowList)),
		Some(ActionClass::A3)
	);
}

// Recovery is seen, never assumed.

#[test]
fn an_incident_whose_source_is_down_or_unread_does_not_resolve() {
	let mut failing = system();
	failing.indexers[0].failing_since = Some(ago(hours(1)));
	failing.recycle_bins = vec![
		(Service::Sonarr, Known(true)),
		(Service::Radarr, Known(false)),
	];
	failing.coverage = vec![SeriesCoverage {
		series: SERIES,
		owner_choice: false,
		seasons: vec![SeasonCoverage {
			number: 2,
			aired_episodes: 8,
			monitored: false,
		}],
	}];
	let opened = reconcile(&[], &run_with(Vec::new(), failing), T0);
	let mut down = system();
	for service in [Service::Prowlarr, Service::Radarr, Service::Sonarr] {
		reach(&mut down, service, &Reach::Unreachable);
	}
	down.recycle_bins = Vec::new();

	let masked = reconcile(
		&opened.incidents,
		&run_with(Vec::new(), down),
		later(minutes(5)),
	);
	// Healthy is affirmative: the series' row is read, with the season now monitored.
	let mut covered = system();
	covered.coverage = vec![SeriesCoverage {
		series: SERIES,
		owner_choice: false,
		seasons: vec![SeasonCoverage {
			number: 2,
			aired_episodes: 8,
			monitored: true,
		}],
	}];
	let healthy = reconcile(
		&opened.incidents,
		&run_with(Vec::new(), covered),
		later(minutes(5)),
	);

	let watched = [
		IncidentKey::Indexer { id: 1 },
		IncidentKey::Service {
			service: Service::Radarr,
			cause: Cause::PermanentDelete,
		},
		IncidentKey::Series {
			series: SERIES,
			cause: Cause::UncoveredSeasons,
		},
	];
	for key in &watched {
		let state = |plan: &ReconcilePlan| {
			plan.incidents
				.iter()
				.chain(&plan.resolved)
				.find(|incident| &incident.key == key)
				.map(|incident| incident.state)
		};
		assert!(
			state(&masked).is_some_and(|state| state != IncidentState::Resolved),
			"{key}"
		);
		assert_eq!(state(&healthy), Some(IncidentState::Resolved), "{key}");
	}
}

#[test]
fn every_member_down_takes_a_complete_read() {
	let mut partial = system();
	partial.complete = false;
	for indexer in &mut partial.indexers {
		indexer.failing_since = Some(ago(hours(1)));
	}
	for service in [
		Service::DownloadClient,
		Service::Prowlarr,
		Service::ChallengeProxy,
		Service::Subtitles,
	] {
		reach(&mut partial, service, &Reach::Unreachable);
	}
	reach(&mut partial, Service::Prowlarr, &Reach::Up);

	let batch = run_with(Vec::new(), partial);

	assert!(!keys(&batch).contains(&IncidentKey::AllIndexers));
	assert!(keys(&batch).contains(&IncidentKey::Indexer { id: 1 }));
	assert!(!keys(&batch).contains(&IncidentKey::Vpn));
}

// Every indexer down escalates on time.

fn run_at(system: SystemSnapshot, now: Timestamp) -> DiagnosisBatch {
	let observation = Observation {
		items: Vec::new(),
		items_complete: true,
		system,
	};
	diagnose(&observation, &Policy::default(), now)
}

#[test]
fn indexers_only_backed_off_escalate_once_down_long_enough() {
	let mut backed_off = system();
	for indexer in &mut backed_off.indexers {
		indexer.disabled_until = Some(later(hours(2)));
		indexer.backed_off_since = Some(ago(minutes(45)));
	}

	let batch = run_with(Vec::new(), backed_off);

	let found = draft(&batch, &IncidentKey::AllIndexers);
	assert_eq!(
		found.map(|draft| draft.proposal.class),
		Some(ActionClass::Escalate)
	);
	assert!(found.is_some_and(|draft| {
		draft.evidence.contains(&Evidence::new(
			"indexers.all_down_since",
			format_time(ago(minutes(45))),
		))
	}));
}

#[test]
fn indexers_down_since_an_unknown_time_escalate_from_the_first_pass_that_saw_it() {
	let mut backed_off = system();
	for indexer in &mut backed_off.indexers {
		indexer.disabled_until = Some(later(hours(2)));
	}
	let first = run_at(backed_off.clone(), T0);
	let opened = reconcile(&[], &first, T0);

	let early = reconcile(
		&opened.incidents,
		&run_at(backed_off.clone(), later(minutes(20))),
		later(minutes(20)),
	);
	let late = reconcile(
		&early.incidents,
		&run_at(backed_off, later(minutes(31))),
		later(minutes(31)),
	);

	let state = |plan: &ReconcilePlan| plan.incidents.first().map(|incident| incident.state);
	assert_eq!(state(&early), Some(IncidentState::Open));
	assert_eq!(state(&late), Some(IncidentState::Escalated));
	assert!(late.incidents.first().is_some_and(|incident| {
		incident
			.evidence
			.contains(&Evidence::new("indexers.all_down_since", format_time(T0)))
	}));
}

// One explanation, whoever asks.

#[test]
fn an_item_is_explained_with_the_platform_its_cause_comes_from() {
	let mut down = system();
	reach(&mut down, Service::Sonarr, &Reach::Unreachable);
	let item = dead(1, "A");
	let observation = Observation {
		items: vec![item.clone()],
		items_complete: true,
		system: down,
	};
	let batch = diagnose(&observation, &Policy::default(), T0);

	let alone = explain_item(&item, &batch.platform, &Policy::default(), T0);

	let [diagnosis] = batch.items.as_slice() else {
		panic!("one item");
	};
	assert_eq!(diagnosis.cause, Some(Cause::DependencyUnreachable));
	assert_eq!(alone, diagnosis.explanation);
	assert_eq!(
		alone.evidence.first(),
		Some(&Evidence::new("service.unreachable", Service::Sonarr))
	);
}

#[test]
fn item_evidence_names_the_facts_its_cause_rests_on() {
	let mut waiting = blocked(1);
	inspect(&mut waiting).finished_waiting_since = Some(ago(hours(3)));
	let mut queued = wanted(2);
	searched(
		&mut queued,
		vec![rejected(&[RejectionClass::InQueue])],
		true,
	);

	let fields = |item: &ItemInput| -> Vec<String> {
		detect::item_evidence(item)
			.iter()
			.map(ToString::to_string)
			.collect()
	};

	assert!(fields(&waiting).contains(&format!(
		"inspection.finished_waiting_since = {}",
		format_time(ago(hours(3)))
	)));
	assert!(fields(&queued).contains(&"search.queue_blocker_overdue = true".to_owned()));
}

// Where files land.

#[test]
fn a_download_saved_outside_the_root_is_saved_elsewhere() {
	let mut outside = blocked(1);
	if let Some(download) = &mut outside.download {
		download.outside_root = Known(true);
	}
	let mut other_disk = blocked(2);
	if let Some(download) = &mut other_disk.download {
		download.same_filesystem = Known(false);
	}

	let batch = run(vec![outside, other_disk]);

	assert_eq!(
		cause_of(&batch, episode_key(1)),
		Some(Cause::SavedElsewhere)
	);
	assert_eq!(
		cause_of(&batch, episode_key(2)),
		Some(Cause::SavedElsewhere)
	);
}

#[test]
fn a_library_file_with_one_link_beside_its_torrent_is_a_copy() {
	let copied = || {
		let mut observation = complete(1);
		observation.transfer = Known(Some(transfer_in(TransferState::Completed, days(5))));
		let mut item = input(&observation, days(5));
		item.download = Some(Download {
			id: "SEED".to_owned(),
			link_count: Some(1),
			..Download::default()
		});
		item
	};
	let linked = {
		let mut item = copied();
		if let Some(download) = &mut item.download {
			download.link_count = Some(2);
		}
		item
	};
	let expected = Policy {
		copies_expected: true,
		..Policy::default()
	};
	let observation = Observation {
		items: vec![copied()],
		items_complete: true,
		system: system(),
	};

	assert_eq!(single(copied()), Some(Cause::ImportCopied));
	assert_eq!(single(linked), None);
	assert_eq!(
		diagnose(&observation, &expected, T0)
			.items
			.first()
			.and_then(|item| item.cause),
		None
	);
}

// One incident for a condition of the whole client.

#[test]
fn starved_and_pressed_items_join_the_platform_incident() {
	let mut both = system();
	both.disk = Some(DiskSpace {
		free_bytes: 10,
		floor_bytes: 50,
	});
	both.slots = Some(Slots {
		active: 3,
		limit: 3,
		queued: 2,
		oldest_idle_since: Some(ago(hours(2))),
	});
	let paused = in_client(1, transfer_in(TransferState::Paused, hours(3)), "A");
	let queued = in_client(2, transfer_in(TransferState::Queued, hours(3)), "B");

	let batch = run_with(vec![paused, queued], both);

	let pressure = IncidentKey::Platform {
		cause: Cause::DiskPressure,
	};
	let starvation = IncidentKey::Platform {
		cause: Cause::QueueStarvation,
	};
	assert_eq!(keys(&batch), [starvation.clone(), pressure.clone()]);
	let incident = |item| {
		batch
			.items
			.iter()
			.find(|diagnosis| diagnosis.item == item)
			.and_then(|diagnosis| diagnosis.incident.clone())
	};
	assert_eq!(incident(episode_key(1)), Some(pressure.clone()));
	assert_eq!(incident(episode_key(2)), Some(starvation));
	assert_eq!(
		draft(&batch, &pressure).map(|draft| draft.items.len()),
		Some(1)
	);
}

// Superseding findings are looked up by the services an item depends on.

#[test]
fn an_outage_supersedes_only_the_items_that_depend_on_it() {
	let mut down = system();
	reach(&mut down, Service::Radarr, &Reach::Unreachable);
	let mut film = input(&movie(), hours(1));
	film.season = None;

	let batch = run_with(vec![dead(1, "A"), film], down);

	assert_eq!(
		cause_of(&batch, episode_key(1)),
		Some(Cause::StalledTransfer)
	);
	assert_eq!(
		cause_of(&batch, ItemKey::Movie { movie: MOVIE }),
		Some(Cause::DependencyUnreachable)
	);
}

// One tap rests on a preview that adds files.

#[test]
fn nothing_is_one_tap_without_a_preview_of_it() {
	let target = IncidentKey::Platform {
		cause: Cause::Unclassified,
	};
	for cause in Cause::ALL {
		for adjust in [Adjust::Standard, Adjust::Approval] {
			let proposal = propose(
				cause,
				&target,
				1,
				&Context {
					adjust,
					..Context::default()
				},
			);

			assert!(!proposal.one_tap, "{cause} {adjust:?}");
		}
	}
}

fn redundant_pack(number: u64, preview: Option<Preview>) -> ItemInput {
	let mut item = finished(number, hours(1));
	if let Some(download) = &mut item.download {
		download.id = "PACK".to_owned();
	}
	inspect(&mut item).partly_redundant = true;
	item.preview = preview;
	item
}

fn pack_proposal(items: Vec<ItemInput>, system: SystemSnapshot) -> Option<ShadowProposal> {
	let key = IncidentKey::Download {
		id: "PACK".to_owned(),
		cause: Cause::PartlyRedundantPack,
	};
	draft(&run_with(items, system), &key).map(|draft| draft.proposal.clone())
}

#[test]
fn a_preview_that_adds_nothing_is_no_one_tap() {
	let empty = Some(Preview {
		adds: 0,
		replaces: 0,
	});

	let proposal = pack_proposal(vec![redundant_pack(1, empty)], system());

	assert_eq!(proposal.map(|proposal| proposal.one_tap), Some(false));
}

#[test]
fn a_known_replacement_counts_beside_an_item_with_no_preview() {
	let mut no_bin = system();
	no_bin.recycle_bins = vec![
		(Service::Sonarr, Known(false)),
		(Service::Radarr, Known(true)),
	];
	let replacing = Some(Preview {
		adds: 0,
		replaces: 1,
	});

	let proposal = pack_proposal(
		vec![redundant_pack(1, replacing), redundant_pack(2, None)],
		no_bin,
	);

	let proposal = proposal.as_ref();
	assert_eq!(
		proposal.map(|proposal| proposal.replaces_library_file),
		Some(true)
	);
	assert_eq!(
		proposal.map(|proposal| proposal.class),
		Some(ActionClass::A3)
	);
	assert_eq!(proposal.map(|proposal| proposal.one_tap), Some(false));
}

// Credentials behind tabs and quotes.

#[test]
fn credentials_behind_tabs_or_a_quoted_scheme_are_masked() {
	for text in [
		"Authorization:\tBearer\tc2VjcmV0dmFsdWU",
		"sent Basic\tc2VjcmV0dmFsdWU",
		"authorization: \"Basic\" c2VjcmV0dmFsdWU",
		"authorization: 'Bearer c2VjcmV0dmFsdWU' and c2VjcmV0dmFsdWU",
	] {
		let masked = Evidence::new("message", text);

		assert!(!masked.value().contains("c2VjcmV0dmFsdWU"), "{text}");
		assert!(masked.value().contains(REDACTED), "{text}");
	}
}

#[test]
fn an_unknown_sighting_prints_neither_its_words_nor_its_fingerprint() {
	let mut item = blocked(1);
	item.messages = Some(messages(&["Frobnicator refused the payload"]));

	let batch = run(vec![item]);

	let [sighting] = batch.unknown.as_slice() else {
		panic!("one unknown message");
	};
	let printed = format!("{sighting:?}");
	assert!(!printed.contains("fingerprint"));
	assert!(!printed.contains(&sighting.fingerprint.to_string()));
}

// Recovery is read off the source's own row.

fn state_of(plan: &ReconcilePlan, key: &IncidentKey) -> Option<IncidentState> {
	plan.incidents
		.iter()
		.chain(&plan.resolved)
		.find(|incident| &incident.key == key)
		.map(|incident| incident.state)
}

#[test]
fn names_resolve_only_when_their_services_answer() {
	let mut unresolved = system();
	reach(&mut unresolved, Service::Sonarr, &Reach::NameNotResolved);
	let opened = reconcile(&[], &run_with(Vec::new(), unresolved), T0);
	let mut silent = system();
	reach(&mut silent, Service::Sonarr, &Reach::Unreachable);

	let after_silent = reconcile(
		&opened.incidents,
		&run_with(Vec::new(), silent),
		later(minutes(5)),
	);
	let after_answer = reconcile(&opened.incidents, &quiet(), later(minutes(5)));

	assert_eq!(
		state_of(&after_silent, &IncidentKey::Dns),
		Some(IncidentState::Escalated)
	);
	assert_eq!(
		state_of(&after_answer, &IncidentKey::Dns),
		Some(IncidentState::Resolved)
	);
}

#[test]
fn an_indexer_or_series_whose_row_is_gone_has_not_recovered() {
	let mut failing = system();
	failing.indexers[0].failing_since = Some(ago(hours(1)));
	failing.coverage = vec![SeriesCoverage {
		series: SERIES,
		owner_choice: false,
		seasons: vec![SeasonCoverage {
			number: 2,
			aired_episodes: 8,
			monitored: false,
		}],
	}];
	let opened = reconcile(&[], &run_with(Vec::new(), failing), T0);
	let mut gone = system();
	gone.indexers.remove(0);

	let plan = reconcile(
		&opened.incidents,
		&run_with(Vec::new(), gone),
		later(minutes(5)),
	);

	for key in [
		IncidentKey::Indexer { id: 1 },
		IncidentKey::Series {
			series: SERIES,
			cause: Cause::UncoveredSeasons,
		},
	] {
		let state = state_of(&plan, &key);
		assert!(
			state.is_some_and(|state| state != IncidentState::Resolved),
			"{key}"
		);
	}
}

#[test]
fn an_indexer_whose_own_manager_did_not_answer_has_not_recovered() {
	// The first indexer manager answers and its indexer is well; the second backed its indexer
	// off, then went down, so that row stands in from its last read
	let mut backed_off = system();
	backed_off.indexers[1].disabled_until = Some(later(hours(1)));
	let opened = reconcile(&[], &run_with(Vec::new(), backed_off), T0);
	assert!(state_of(&opened, &IncidentKey::Indexer { id: 2 }).is_some());
	// The back-off the old row told of has run out by the next pass
	let after = |stale: bool| {
		let mut system = system();
		system.indexers[1].disabled_until = Some(ago(minutes(1)));
		system.indexers[1].stale = stale;
		system.indexers_unread = stale;
		reconcile(
			&opened.incidents,
			&run_with(Vec::new(), system),
			later(minutes(5)),
		)
	};

	let unread = after(true);
	let read = after(false);

	assert!(
		state_of(&unread, &IncidentKey::Indexer { id: 2 })
			.is_some_and(|state| state != IncidentState::Resolved)
	);
	assert_eq!(
		state_of(&read, &IncidentKey::Indexer { id: 2 }),
		Some(IncidentState::Resolved)
	);
}

#[test]
fn every_indexer_down_is_said_only_of_the_whole_set() {
	let with = |unread: bool| {
		let mut system = system();
		system.indexers[0].failing_since = Some(ago(hours(1)));
		system.indexers[1].failing_since = Some(ago(hours(1)));
		system.indexers[1].stale = unread;
		system.indexers_unread = unread;
		keys(&run_with(Vec::new(), system))
	};

	assert_eq!(with(false), [IncidentKey::AllIndexers]);
	assert!(!with(true).contains(&IncidentKey::AllIndexers));
}

// A stopgap acts for a group only once every item in it may.

#[test]
fn a_stopgap_waits_for_every_item_it_would_act_for() {
	let class = |candidates: [Option<StopgapCandidate>; 2]| {
		let items = candidates
			.into_iter()
			.zip(1..)
			.map(|(stopgap, number)| {
				let mut item = wanted(number);
				profile_only(&mut item);
				item.budget = Some(BudgetCheck {
					rule: BudgetRule::RejectedByProfile,
					deadline: ago(hours(1)),
					overdue: true,
				});
				item.stopgap = stopgap;
				item
			})
			.collect();
		let key = IncidentKey::Season {
			series: SERIES,
			season: 1,
			cause: Cause::RejectedByProfile,
		};
		draft(&run(items), &key).map(|draft| draft.proposal.class)
	};
	let allowed = Some(StopgapCandidate::AllowListed);
	let outside = Some(StopgapCandidate::OutsideAllowList);

	assert_eq!(class([allowed, None]), Some(ActionClass::A0));
	assert_eq!(class([allowed, outside]), Some(ActionClass::A3));
	assert_eq!(class([allowed, allowed]), Some(ActionClass::A2));
}

// One start for every indexer down.

#[test]
fn every_indexer_down_keeps_the_start_it_opened_with() {
	let backed_off = |since: Option<Timestamp>| {
		let mut system = system();
		for indexer in &mut system.indexers {
			indexer.disabled_until = Some(later(hours(2)));
			indexer.backed_off_since = since;
		}
		system
	};
	let all_down_since = |incidents: &[Incident]| -> Vec<String> {
		incidents
			.iter()
			.flat_map(|incident| &incident.evidence)
			.filter(|evidence| evidence.field() == "indexers.all_down_since")
			.map(|evidence| evidence.value().to_owned())
			.collect()
	};

	let opened = reconcile(&[], &run_at(backed_off(None), T0), T0);
	let told_earlier = reconcile(
		&opened.incidents,
		&run_at(backed_off(Some(ago(minutes(10)))), later(minutes(25))),
		later(minutes(25)),
	);
	let late = reconcile(
		&told_earlier.incidents,
		&run_at(backed_off(Some(ago(minutes(10)))), later(minutes(31))),
		later(minutes(31)),
	);

	assert_eq!(all_down_since(&opened.incidents), [format_time(T0)]);
	assert_eq!(all_down_since(&told_earlier.incidents), [format_time(T0)]);
	assert_eq!(
		state_of(&told_earlier, &IncidentKey::AllIndexers),
		Some(IncidentState::Open)
	);
	assert_eq!(
		state_of(&late, &IncidentKey::AllIndexers),
		Some(IncidentState::Escalated)
	);
}

// Platform evidence goes with platform keys only.

#[test]
fn only_an_item_grouped_under_a_platform_key_carries_its_evidence() {
	let mut pressed = system();
	pressed.disk = Some(DiskSpace {
		free_bytes: 10,
		floor_bytes: 50,
	});
	let paused = in_client(1, transfer_in(TransferState::Paused, hours(3)), "A");

	let batch = run_with(vec![paused, dead(2, "B")], pressed);

	let first = |item| {
		batch
			.items
			.iter()
			.find(|diagnosis| diagnosis.item == item)
			.and_then(|diagnosis| diagnosis.explanation.evidence.first().cloned())
	};
	assert_eq!(
		first(episode_key(1)),
		Some(Evidence::new("disk.free_bytes", 10))
	);
	assert_ne!(
		first(episode_key(2)),
		Some(Evidence::new("disk.free_bytes", 10))
	);
}

// Authorization values without a known scheme, and one start per indexer.

#[test]
fn an_authorization_value_without_a_known_scheme_is_masked_from_its_first_byte() {
	for text in [
		"\"Authorization\": \"secret suffix\"",
		"Authorization: secret suffix",
		"Authorization: Custom secret",
	] {
		let masked = Evidence::new("message", text);

		assert!(!masked.value().contains("secret"), "{text}");
		assert!(!masked.value().contains("Custom"), "{text}");
	}
	for (text, expected) in [
		(
			"\"Authorization\": \"secret suffix\"",
			"\"Authorization\": [redacted]",
		),
		("Authorization: \"\"", "Authorization: [redacted]"),
	] {
		assert_eq!(Evidence::new("message", text).value(), expected, "{text}");
	}
	assert_eq!(
		Evidence::new("message", "Authorization: Negotiate c2VjcmV0").value(),
		"Authorization: Negotiate [redacted]"
	);
}

#[test]
fn an_indexer_keeps_the_start_it_opened_with() {
	let failing = |since: Duration| {
		let mut system = system();
		system.indexers[0].failing_since = Some(ago(since));
		system
	};
	let down_since = |incidents: &[Incident]| -> Vec<(Timestamp, String)> {
		incidents
			.iter()
			.flat_map(|incident| {
				incident
					.evidence
					.iter()
					.filter(|evidence| evidence.field() == "indexer.down_since")
					.map(|evidence| (incident.since, evidence.value().to_owned()))
			})
			.collect()
	};

	let opened = reconcile(&[], &run_at(failing(hours(1)), T0), T0);
	// A later pass reports another start: the incident keeps the one it opened with.
	let again = reconcile(
		&opened.incidents,
		&run_at(failing(hours(3)), later(minutes(5))),
		later(minutes(5)),
	);

	let start = ago(hours(1));
	assert_eq!(down_since(&opened.incidents), [(start, format_time(start))]);
	assert_eq!(down_since(&again.incidents), [(start, format_time(start))]);
}
