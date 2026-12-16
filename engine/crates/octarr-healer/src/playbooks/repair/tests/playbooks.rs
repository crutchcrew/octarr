//! Each queue, coverage and disk playbook: what it finds, what it sends, with exactly which
//! flags, and what it leaves alone.

use super::*;
use crate::playbooks::repair::detect::{self, Done, Strikes};
use octarr_core::config::Env;

use crate::playbooks::repair::world::{PROTECTED, Rules};
use crate::service::{self, Shared};
use crate::settings::{self, Settings};

/// The flags each removal was sent with, by row.
fn removals(fake: &Fake) -> Vec<(i64, (bool, bool, bool, bool))> {
	fake.read(|apps| {
		apps.removals
			.iter()
			.map(|(id, removal)| {
				(
					*id,
					(
						removal.remove_from_client,
						removal.blocklist,
						removal.skip_redownload,
						removal.change_category,
					),
				)
			})
			.collect()
	})
}

#[tokio::test]
async fn every_playbook_only_records_until_the_owner_enables_it() -> TestResult {
	let mut finished = row(1, "aa01", Some(Cause::RedundantDownload));
	finished.has_file = true;
	let (world, fake) = world_and_apps(
		vec![finished],
		vec![transfer("aa01", TransferState::Seeding, 1000)],
	);
	let rig = Rig::fresh("observe", Arc::clone(&fake)).await?;
	rig.kernel
		.set_mode(Mode::Auto, &Actor::user("owner"))
		.await?;

	let steps = detect::queue(
		&world,
		&Rules::default(),
		&mut Strikes::default(),
		&Done::default(),
	);
	let outcome = rig
		.propose(steps.into_iter().next().ok_or("no step")?)
		.await?;
	let settings = rig.kernel.settings().await?;

	// Even with the kernel on auto, a new playbook writes a shadow row and sends nothing
	assert_eq!(outcome.result, OutcomeKind::Shadow);
	assert_eq!(fake.writes().len(), 0);
	assert!(
		settings
			.playbooks
			.iter()
			.filter(|playbook| playbook.service == "healer")
			.all(|playbook| playbook.mode == PlaybookMode::Observe)
	);
	Ok(())
}

#[tokio::test]
async fn a_finished_redundant_download_leaves_the_queue_with_its_data_kept() -> TestResult {
	let mut finished = row(1, "aa01", Some(Cause::RedundantDownload));
	finished.has_file = true;
	let (world, fake) = world_and_apps(
		vec![finished],
		vec![transfer("aa01", TransferState::Seeding, 1000)],
	);
	fake.change(|apps| {
		if let Some(rows) = apps.rows.get_mut(SONARR) {
			for row in rows.iter_mut() {
				row.has_file = true;
			}
		}
	});
	let rig = Rig::enabled("redundant", Mode::Auto, Arc::clone(&fake)).await?;

	let outcomes = heal::pass(
		world,
		&Rules::default(),
		&mut heal::State::default(),
		&*fake,
		&rig.actions,
	)
	.await?;

	assert_eq!(
		outcomes
			.values()
			.map(|outcome| outcome.result)
			.collect::<Vec<_>>(),
		[OutcomeKind::Succeeded]
	);
	// Every flag sent, and the client keeps the file the library imported
	assert_eq!(removals(&fake), [(1, (false, false, true, false))]);
	assert!(fake.read(|apps| apps.transfers.contains_key("aa01")));
	Ok(())
}

#[tokio::test]
async fn a_row_that_still_brings_an_episode_the_library_wants_is_never_redundant() -> TestResult {
	let downloading = row(1, "aa01", Some(Cause::RedundantDownload));
	let (world, fake) = world_and_apps(
		vec![downloading.clone()],
		vec![transfer("aa01", TransferState::Downloading, 400)],
	);
	let rig = Rig::enabled("wanted", Mode::Auto, Arc::clone(&fake)).await?;

	let found = detect::queue(
		&world,
		&Rules::default(),
		&mut Strikes::default(),
		&Done::default(),
	);
	// Proposed anyway, as a stale pass might: the read-back before the call refuses it
	let mut forced = Step {
		spec: catalogue::REDUNDANT,
		proposal: octarr_core::actions::Proposal::new(
			catalogue::REDUNDANT.name,
			queue_row_target(1),
			"Forced",
		),
	};
	forced.proposal = forced.proposal.params(serde_json::json!({
		"app": SONARR, "row": 1, "downloadId": "AA01", "client": CLIENT, "seriesId": 5,
	}));
	let outcome = rig.propose(forced).await?;

	assert_eq!(found.len(), 0);
	assert_ne!(outcome.result, OutcomeKind::Succeeded);
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn a_fake_payload_leaves_with_its_data_and_its_release_blocked() -> TestResult {
	let fake_row = row(2, "bb02", Some(Cause::FakePayload));
	let (world, fake) = world_and_apps(
		vec![fake_row],
		vec![transfer("bb02", TransferState::Downloading, 900)],
	);
	let rig = Rig::enabled("fake-payload", Mode::Auto, Arc::clone(&fake)).await?;

	let outcomes = heal::pass(
		world,
		&Rules::default(),
		&mut heal::State::default(),
		&*fake,
		&rig.actions,
	)
	.await?;

	// A dangerous payload goes even while it downloads
	assert_eq!(
		outcomes
			.values()
			.map(|outcome| outcome.result)
			.collect::<Vec<_>>(),
		[OutcomeKind::Succeeded]
	);
	assert_eq!(removals(&fake), [(2, (true, true, true, false))]);
	assert!(!fake.read(|apps| apps.transfers.contains_key("bb02")));
	Ok(())
}

#[tokio::test]
async fn a_row_for_nothing_in_the_library_and_a_ghost_row_leave_with_nothing_blocked() -> TestResult
{
	let unknown = row(3, "cc03", Some(Cause::NotInLibrary));
	let mut ghost = row(4, "dd04", Some(Cause::GhostQueueRow));
	ghost.transfer = None;
	let (world, fake) = world_and_apps(
		vec![unknown, ghost],
		vec![transfer("cc03", TransferState::Seeding, 1000)],
	);
	let rig = Rig::enabled("unknown-ghost", Mode::Auto, Arc::clone(&fake)).await?;

	heal::pass(
		world,
		&Rules::default(),
		&mut heal::State::default(),
		&*fake,
		&rig.actions,
	)
	.await?;

	assert_eq!(
		removals(&fake),
		[
			(3, (false, false, true, false)),
			(4, (false, false, true, false))
		]
	);
	Ok(())
}

#[tokio::test]
async fn a_ghost_row_stays_while_the_client_is_out_of_reach() -> TestResult {
	let mut ghost = row(4, "dd04", Some(Cause::GhostQueueRow));
	ghost.transfer = None;
	let (mut world, _) = world_and_apps(vec![ghost], Vec::new());
	world.outage = true;

	let steps = detect::queue(
		&world,
		&Rules::default(),
		&mut Strikes::default(),
		&Done::default(),
	);

	assert_eq!(steps.len(), 0);
	Ok(())
}

/// A dead torrent: stalled with no seeds since long before the budget.
fn dead(id: &str) -> TransferView {
	let mut dead = transfer(id, TransferState::Stalled, 200);
	dead.seeds = Some(0);
	dead.last_progress_at = Some(NOW - 20 * HOUR_MS);
	dead
}

#[tokio::test]
async fn a_dead_torrent_is_removed_only_after_its_strikes_in_a_row() -> TestResult {
	let stuck = row(5, "ee05", Some(Cause::StalledTransfer));
	let (world, fake) = world_and_apps(vec![stuck], vec![dead("ee05")]);
	let rig = Rig::enabled("dead", Mode::Auto, Arc::clone(&fake)).await?;
	let rules = Rules::default();
	let mut strikes = Strikes::default();

	let first = detect::queue(&world, &rules, &mut strikes, &Done::default());
	let second = detect::queue(&world, &rules, &mut strikes, &Done::default());
	let third = detect::queue(&world, &rules, &mut strikes, &Done::default());
	let outcome = rig
		.propose(third.into_iter().next().ok_or("no third step")?)
		.await?;

	assert_eq!((first.len(), second.len()), (0, 0));
	assert_eq!(outcome.result, OutcomeKind::Succeeded);
	assert_eq!(removals(&fake), [(5, (true, true, true, false))]);
	Ok(())
}

#[tokio::test]
async fn any_progress_starts_the_strikes_again() -> TestResult {
	let stuck = row(5, "ee05", Some(Cause::StalledTransfer));
	let (mut world, _) = world_and_apps(vec![stuck], vec![dead("ee05")]);
	let rules = Rules::default();
	let mut strikes = Strikes::default();

	detect::queue(&world, &rules, &mut strikes, &Done::default());
	detect::queue(&world, &rules, &mut strikes, &Done::default());
	world.transfers[0].downloaded += 1;
	let after_progress = detect::queue(&world, &rules, &mut strikes, &Done::default());

	assert_eq!(after_progress.len(), 0);
	assert_eq!(
		strikes.of(&world.transfers[0]).map(|strike| strike.count),
		Some(1)
	);
	Ok(())
}

#[tokio::test]
async fn a_private_or_protected_or_young_torrent_is_never_struck_out() -> TestResult {
	let rules = Rules::default();
	let mut private = dead("ff06");
	private.private = Some(true);
	let mut protected = dead("ff07");
	protected.protected = true;
	let mut young = dead("ff08");
	young.added_at = Some(NOW - HOUR_MS);
	let rows = vec![
		row(6, "ff06", Some(Cause::StalledTransfer)),
		row(7, "ff07", Some(Cause::StalledTransfer)),
		{
			let mut young = row(8, "ff08", Some(Cause::StalledTransfer));
			young.first_seen_at = NOW - HOUR_MS;
			young
		},
	];
	let (world, _) = world_and_apps(rows, vec![private, protected, young]);
	let mut strikes = Strikes::default();

	let mut found = Vec::new();
	for _ in 0..5 {
		found.extend(detect::queue(
			&world,
			&rules,
			&mut strikes,
			&Done::default(),
		));
	}

	assert_eq!(found.len(), 0);
	Ok(())
}

#[tokio::test]
async fn a_private_torrent_read_back_at_the_call_is_left_alone() -> TestResult {
	let stuck = row(5, "ee05", Some(Cause::StalledTransfer));
	let (world, fake) = world_and_apps(vec![stuck], vec![dead("ee05")]);
	// The pass did not know; the client says so when the playbook reads it back
	fake.change(|apps| {
		if let Some(transfer) = apps.transfers.get_mut("ee05") {
			transfer.private = Some(true);
		}
	});
	let rig = Rig::enabled("private", Mode::Auto, Arc::clone(&fake)).await?;
	let mut strikes = Strikes::default();
	let mut steps = Vec::new();
	for _ in 0..3 {
		steps = detect::queue(&world, &Rules::default(), &mut strikes, &Done::default());
	}

	let outcome = rig
		.propose(steps.into_iter().next().ok_or("no step")?)
		.await?;

	assert_ne!(outcome.result, OutcomeKind::Succeeded);
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn a_protected_category_read_back_at_the_call_is_left_alone() -> TestResult {
	let mut finished = row(1, "aa01", Some(Cause::NotInLibrary));
	finished.has_file = true;
	let (world, fake) = world_and_apps(
		vec![finished],
		vec![transfer("aa01", TransferState::Seeding, 1000)],
	);
	fake.change(|apps| {
		if let Some(transfer) = apps.transfers.get_mut("aa01") {
			transfer.category = Some(PROTECTED.to_owned());
		}
	});
	let rig = Rig::enabled("protected", Mode::Auto, Arc::clone(&fake)).await?;

	let outcomes = heal::pass(
		world,
		&Rules::default(),
		&mut heal::State::default(),
		&*fake,
		&rig.actions,
	)
	.await?;

	assert!(
		outcomes
			.values()
			.all(|outcome| outcome.result != OutcomeKind::Succeeded)
	);
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn a_torrent_stuck_on_its_metadata_is_removed_after_its_budget_and_strikes() -> TestResult {
	let stuck = row(9, "ab09", Some(Cause::NoMetadata));
	let mut waiting = transfer("ab09", TransferState::Metadata, 0);
	waiting.state_since = NOW - 3 * HOUR_MS;
	let (world, fake) = world_and_apps(vec![stuck], vec![waiting]);
	let rig = Rig::enabled("metadata", Mode::Auto, Arc::clone(&fake)).await?;
	let mut strikes = Strikes::default();
	let mut steps = Vec::new();
	for _ in 0..3 {
		steps = detect::queue(&world, &Rules::default(), &mut strikes, &Done::default());
	}

	let outcome = rig
		.propose(steps.into_iter().next().ok_or("no step")?)
		.await?;

	assert_eq!(steps_name(&rig).await?, ["f-q2"]);
	assert_eq!(outcome.result, OutcomeKind::Succeeded);
	assert_eq!(removals(&fake), [(9, (true, true, true, false))]);
	Ok(())
}

async fn steps_name(rig: &Rig) -> Result<Vec<String>, Box<dyn std::error::Error>> {
	Ok(rig
		.ledger()
		.await?
		.into_iter()
		.map(|view| view.playbook)
		.collect())
}

#[tokio::test]
async fn a_transfer_in_error_is_rechecked_once_then_removed() -> TestResult {
	let broken = row(10, "ac10", Some(Cause::TransferError));
	let (world, fake) = world_and_apps(
		vec![broken],
		vec![transfer("ac10", TransferState::Error, 500)],
	);
	let rig = Rig::enabled("error", Mode::Auto, Arc::clone(&fake)).await?;
	let mut state = heal::State::default();

	heal::pass(
		world.clone(),
		&Rules::default(),
		&mut state,
		&*fake,
		&rig.actions,
	)
	.await?;
	// The recheck did not help
	fake.change(|apps| {
		if let Some(transfer) = apps.transfers.get_mut("ac10") {
			transfer.state = TransferState::Error;
		}
	});
	heal::pass(world, &Rules::default(), &mut state, &*fake, &rig.actions).await?;

	assert_eq!(
		fake.writes(),
		[
			format!("{} ac10", operation::RECHECK),
			format!("{} 10", arr::REMOVE_FROM_QUEUE)
		]
	);
	assert_eq!(removals(&fake), [(10, (true, true, true, false))]);
	Ok(())
}

#[tokio::test]
async fn many_transfers_in_error_at_once_are_a_storage_incident_and_nothing_is_removed()
-> TestResult {
	let rows = (11..14)
		.map(|id| row(id, &format!("ad{id}"), Some(Cause::TransferError)))
		.collect();
	let transfers = (11..14)
		.map(|id| transfer(&format!("ad{id}"), TransferState::Error, 500))
		.collect();
	let (world, fake) = world_and_apps(rows, transfers);
	let rig = Rig::enabled("storage", Mode::Auto, Arc::clone(&fake)).await?;

	let outcomes = heal::pass(
		world,
		&Rules::default(),
		&mut heal::State::default(),
		&*fake,
		&rig.actions,
	)
	.await?;

	assert_eq!(
		outcomes
			.values()
			.map(|outcome| outcome.result)
			.collect::<Vec<_>>(),
		[OutcomeKind::Escalated]
	);
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn a_grab_loop_is_stopped_with_its_release_blocked_and_the_owner_told_once() -> TestResult {
	let looping = row(15, "ae15", None);
	let (world, fake) = world_and_apps(
		vec![looping.clone()],
		vec![transfer("ae15", TransferState::Seeding, 1000)],
	);
	let rig = Rig::enabled("loop", Mode::Auto, Arc::clone(&fake)).await?;
	let title = looping.title.clone().unwrap_or_default();
	let done = Done {
		grabs: BTreeMap::from([(title, 3)]),
		..Done::default()
	};

	let steps = detect::loops(&world, &Rules::default(), &done);
	let mut outcomes = Vec::new();
	for step in steps {
		outcomes.push(rig.propose(step).await?);
	}
	let ledger = rig.ledger().await?;
	let mut later = heal::done_of(&ledger, NOW);
	later.grabs = done.grabs.clone();
	let again = detect::loops(&world, &Rules::default(), &later);

	assert_eq!(
		kinds(&outcomes),
		[OutcomeKind::Succeeded, OutcomeKind::Escalated]
	);
	assert_eq!(removals(&fake), [(15, (false, true, true, false))]);
	// The next pass would stop the loop again, and say nothing more
	assert_eq!(
		again.iter().map(|step| step.spec.name).collect::<Vec<_>>(),
		["f-d6"]
	);
	Ok(())
}

#[tokio::test]
async fn the_earliest_uncovered_season_is_monitored_first_one_at_a_time() -> TestResult {
	let fake = Fake::with(|apps| {
		apps.monitored.insert((7, 1), false);
		apps.monitored.insert((7, 2), false);
	});
	let rig = Rig::enabled("coverage", Mode::Auto, Arc::clone(&fake)).await?;
	let world = World {
		now: NOW,
		seasons: vec![season(7, 2, 8), season(7, 1, 10), season(7, 0, 3)],
		..World::default()
	};

	let outcomes = heal::pass(
		world,
		&Rules::default(),
		&mut heal::State::default(),
		&*fake,
		&rig.actions,
	)
	.await?;

	// The specials wait, and one season of the show is taken at a time
	assert_eq!(
		kinds(&outcomes.into_values().collect::<Vec<_>>()),
		[OutcomeKind::Succeeded]
	);
	assert_eq!(fake.writes(), [format!("{} 7-1", arr::MONITOR_SEASON)]);
	Ok(())
}

#[tokio::test]
async fn a_season_over_the_size_cap_waits_for_the_owner() -> TestResult {
	let fake = Fake::with(|apps| {
		apps.monitored.insert((7, 1), false);
	});
	let rig = Rig::enabled("coverage-cap", Mode::Auto, Arc::clone(&fake)).await?;
	let mut large = season(7, 1, 10);
	large.estimated_bytes = 200_000_000_000;
	let world = World {
		now: NOW,
		seasons: vec![large],
		..World::default()
	};

	let outcomes = heal::pass(
		world,
		&Rules::default(),
		&mut heal::State::default(),
		&*fake,
		&rig.actions,
	)
	.await?;

	assert_eq!(
		kinds(&outcomes.into_values().collect::<Vec<_>>()),
		[OutcomeKind::NeedsDecision]
	);
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn a_show_left_as_requested_is_reported_once_and_nothing_is_written() -> TestResult {
	let fake = Fake::with(|_| {});
	let rig = Rig::enabled("as-requested", Mode::Auto, Arc::clone(&fake)).await?;
	let mut requested = season(8, 1, 10);
	requested.as_requested = true;
	let world = World {
		now: NOW,
		seasons: vec![requested.clone(), {
			let mut second = requested;
			second.number = 2;
			second
		}],
		..World::default()
	};
	let mut state = heal::State::default();

	let first = heal::pass(
		world.clone(),
		&Rules::default(),
		&mut state,
		&*fake,
		&rig.actions,
	)
	.await?;
	let second = heal::pass(world, &Rules::default(), &mut state, &*fake, &rig.actions).await?;

	assert_eq!(first.len(), 1);
	assert_eq!(second.len(), 0);
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn the_live_path_monitors_nothing_the_owner_left_as_requested() -> TestResult {
	let fake = Fake::with(|apps| {
		apps.monitored.insert((8, 1), false);
		apps.monitored.insert((9, 1), false);
	});
	let rig = Rig::enabled("live-coverage", Mode::Auto, Arc::clone(&fake)).await?;
	let world = World {
		now: NOW,
		seasons: vec![season(8, 1, 10), season(9, 1, 10)],
		..World::default()
	};
	let env: Env = [
		(settings::COVERAGE, "all_aired"),
		(settings::COVERAGE_AS_REQUESTED, "shows/8"),
		(settings::COVERAGE_KEEP, "shows/9"),
	]
	.into_iter()
	.collect();
	let shared = Shared::with(Settings::read(&env).0);
	let mut proposed = Vec::new();

	// Every aired season is asked for, but one show is left as requested and the other is kept
	for _ in 0..2 {
		shared.offer(world.clone());
		proposed.push(
			service::heal::once(&shared, &rig.healer_db, &*fake, &rig.actions)
				.await?
				.len(),
		);
	}

	assert_eq!(proposed, [1, 0]);
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn unset_the_live_path_only_reports_aired_seasons_nobody_monitors() -> TestResult {
	let fake = Fake::with(|apps| {
		apps.monitored.insert((8, 1), false);
	});
	let rig = Rig::enabled("live-coverage-unset", Mode::Auto, Arc::clone(&fake)).await?;
	let shared = Shared::with(Settings::read(&Env::default()).0);
	shared.offer(World {
		now: NOW,
		seasons: vec![season(8, 1, 10)],
		..World::default()
	});

	let outcomes = service::heal::once(&shared, &rig.healer_db, &*fake, &rig.actions).await?;

	assert_eq!(outcomes.len(), 1);
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn under_the_disk_floor_the_largest_new_transfer_is_paused_and_can_be_resumed() -> TestResult
{
	let small = transfer("af01", TransferState::Downloading, 100);
	let mut large = transfer("af02", TransferState::Downloading, 100);
	large.size = 90_000;
	let (world, fake) = world_and_apps(Vec::new(), vec![small, large]);
	fake.change(|apps| {
		apps.free = Some(1_000);
		for transfer in apps.transfers.values_mut() {
			transfer.state = TransferState::Downloading;
		}
		apps.transfers.insert(
			"af01".to_owned(),
			facts(
				&row(1, "af01", None),
				&transfer("af01", TransferState::Downloading, 100),
			)
			.1,
		);
		apps.transfers.insert(
			"af02".to_owned(),
			facts(
				&row(2, "af02", None),
				&transfer("af02", TransferState::Downloading, 100),
			)
			.1,
		);
	});
	let rig = Rig::enabled("disk", Mode::Auto, Arc::clone(&fake)).await?;

	let outcomes = heal::pass(
		world,
		&Rules::default(),
		&mut heal::State::default(),
		&*fake,
		&rig.actions,
	)
	.await?;
	let paused = outcomes.into_values().next().ok_or("nothing paused")?;
	let undone = rig
		.kernel
		.undo(
			paused.action_id.as_deref().unwrap_or_default(),
			Actor::user("owner"),
			octarr_core::actions::UndoRequest::default(),
		)
		.await?;

	assert_eq!(paused.result, OutcomeKind::Succeeded);
	assert_eq!(undone.result, OutcomeKind::Succeeded);
	assert_eq!(
		fake.writes(),
		[
			format!("{} af02", operation::PAUSE),
			format!("{} af02", operation::RESUME)
		]
	);
	Ok(())
}

#[tokio::test]
async fn the_queue_is_ordered_only_where_the_client_can_reorder() -> TestResult {
	let mut later = row(20, "ag20", None);
	later.season = Some(3);
	let mut earlier = row(21, "ag21", None);
	earlier.season = Some(1);
	let mut queued_late = transfer("ag20", TransferState::Queued, 0);
	queued_late.queue_position = Some(1);
	let mut queued_early = transfer("ag21", TransferState::Queued, 0);
	queued_early.queue_position = Some(2);
	let (world, fake) = world_and_apps(vec![later, earlier], vec![queued_late, queued_early]);
	let rig = Rig::enabled("order", Mode::Auto, Arc::clone(&fake)).await?;

	let unable = heal::pass(
		world.clone(),
		&Rules::default(),
		&mut heal::State::default(),
		&*fake,
		&rig.actions,
	)
	.await?;
	fake.change(|apps| apps.capabilities.reorder = true);
	heal::pass(
		world,
		&Rules::default(),
		&mut heal::State::default(),
		&*fake,
		&rig.actions,
	)
	.await?;

	assert_eq!(unable.len(), 0);
	assert_eq!(fake.writes(), [format!("{} ag21", operation::REORDER)]);
	assert_eq!(
		fake.read(|apps| apps
			.transfers
			.get("ag21")
			.and_then(|transfer| transfer.queue_position)),
		Some(1)
	);
	Ok(())
}

#[tokio::test]
async fn a_move_down_that_leaves_the_transfer_in_place_is_not_taken_for_one() -> TestResult {
	let mut upper = transfer("ai02", TransferState::Queued, 0);
	upper.queue_position = Some(2);
	let mut lower = transfer("ai03", TransferState::Queued, 0);
	lower.queue_position = Some(3);
	let (_, fake) = world_and_apps(
		vec![row(2, "ai02", None), row(3, "ai03", None)],
		vec![upper, lower],
	);
	// The client answers the move and moves nothing
	fake.change(|apps| {
		apps.capabilities.reorder = true;
		apps.stuck_queue = true;
	});
	let rig = Rig::enabled("noop-down", Mode::Auto, Arc::clone(&fake)).await?;
	let step = Step {
		spec: catalogue::QUEUE_ORDER,
		proposal: octarr_core::actions::Proposal::new(
			catalogue::QUEUE_ORDER.name,
			crate::playbooks::repair::handlers::transfer_target("ai02"),
			"Move down",
		)
		.params(crate::playbooks::repair::handlers::move_params(
			CLIENT,
			"ai02",
			QueueMove::Down,
			Some(2),
		)),
	};

	let outcome = rig.propose(step).await?;

	assert_eq!(fake.writes(), [format!("{} ai02", operation::REORDER)]);
	assert_ne!(outcome.result, OutcomeKind::Succeeded);
	Ok(())
}

#[tokio::test]
async fn a_move_is_read_back_from_one_listing_even_as_the_queue_shrinks() -> TestResult {
	let mut top = transfer("ak01", TransferState::Queued, 0);
	top.queue_position = Some(1);
	let mut middle = transfer("ak02", TransferState::Queued, 0);
	middle.queue_position = Some(2);
	let mut bottom = transfer("ak03", TransferState::Queued, 0);
	bottom.queue_position = Some(3);
	let (_, fake) = world_and_apps(
		vec![
			row(1, "ak01", None),
			row(2, "ak02", None),
			row(3, "ak03", None),
		],
		vec![top, middle, bottom],
	);
	// The move does nothing, and the last transfer leaves just after the client is read: a
	// place from one read and the ends from another would take place 2 for the new bottom
	fake.change(|apps| {
		apps.capabilities.reorder = true;
		apps.stuck_queue = true;
		apps.shrink_after_move = true;
	});
	let rig = Rig::enabled("move-shrink", Mode::Auto, Arc::clone(&fake)).await?;
	let step = Step {
		spec: catalogue::QUEUE_ORDER,
		proposal: octarr_core::actions::Proposal::new(
			catalogue::QUEUE_ORDER.name,
			crate::playbooks::repair::handlers::transfer_target("ak02"),
			"Move down",
		)
		.params(crate::playbooks::repair::handlers::move_params(
			CLIENT,
			"ak02",
			QueueMove::Down,
			Some(2),
		)),
	};

	let outcome = rig.propose(step).await?;

	assert_eq!(fake.writes(), [format!("{} ak02", operation::REORDER)]);
	assert_ne!(outcome.result, OutcomeKind::Succeeded);
	Ok(())
}

#[tokio::test]
async fn an_idle_transfer_goes_to_the_bottom_read_back_from_the_places_a_pass_read() -> TestResult {
	let read = |id: &str, state: TransferState, place: u32| crate::observe::pass::TransferOutcome {
		client: CLIENT.to_owned(),
		record: crate::observe::model::TransferRecord {
			id: id.to_owned(),
			name: format!("transfer {id}"),
			state,
			progress_permille: 100,
			size: 1_000,
			downloaded: 100,
			seeds: Some(1),
			save_path: None,
			category: None,
			added_at: Some(NOW - 30 * HOUR_MS),
			completed_at: None,
			queue_position: Some(place),
		},
		memory: crate::observe::pass::TransferMemory {
			first_seen_at: NOW - 30 * HOUR_MS,
			state,
			state_since: NOW - 30 * HOUR_MS,
			downloaded: 100,
			last_progress_at: Some(NOW - 10 * HOUR_MS),
			starved_since: None,
		},
		joined: true,
	};
	// A client that counts its places from 0: the idle one holds the first slot
	let transfers: Vec<TransferView> = [
		read("aj00", TransferState::Downloading, 0),
		read("aj01", TransferState::Queued, 1),
		read("aj02", TransferState::Queued, 2),
	]
	.iter()
	.map(TransferView::of_pass)
	.collect();
	let (world, fake) = world_and_apps(
		vec![
			row(0, "aj00", None),
			row(1, "aj01", None),
			row(2, "aj02", None),
		],
		transfers,
	);
	fake.change(|apps| apps.capabilities.reorder = true);
	let rig = Rig::enabled("live-bottom", Mode::Auto, Arc::clone(&fake)).await?;

	let outcomes = heal::pass(
		world,
		&Rules::default(),
		&mut heal::State::default(),
		&*fake,
		&rig.actions,
	)
	.await?;

	assert_eq!(fake.writes(), [format!("{} aj00", operation::REORDER)]);
	assert!(kinds(&outcomes.into_values().collect::<Vec<_>>()).contains(&OutcomeKind::Succeeded));
	assert_eq!(
		fake.read(|apps| apps
			.transfers
			.get("aj00")
			.and_then(|transfer| transfer.queue_position)),
		Some(2)
	);
	Ok(())
}

#[tokio::test]
async fn a_stuck_row_that_blocks_every_grab_leaves_with_its_release_blocked() -> TestResult {
	let mut blocking = row(1, "ca01", Some(Cause::StalledTransfer));
	blocking.episode_id = Some(101);
	let (mut world, fake) = world_and_apps(
		vec![blocking],
		vec![transfer("ca01", TransferState::Stalled, 10)],
	);
	world.items = vec![crate::playbooks::repair::world::ItemView {
		app: SONARR.to_owned(),
		key: crate::state::ItemKey::Episode {
			series: 5,
			episode: 101,
		},
		series_id: Some(5),
		season: Some(1),
		number: Some(1),
		episode_id: Some(101),
		movie_id: None,
		missing: true,
		upgrade: false,
		due_at: Some(NOW - 200 * HOUR_MS),
		cause: Some(Cause::QueueBlocksGrabs),
	}];
	let rig = Rig::enabled("blocker", Mode::Auto, Arc::clone(&fake)).await?;

	let steps = detect::blockers(&world);
	let outcome = rig
		.propose(steps.into_iter().next().ok_or("no step")?)
		.await?;

	assert_eq!(outcome.result, OutcomeKind::Succeeded);
	assert_eq!(steps_name(&rig).await?, ["f-d4"]);
	assert_eq!(removals(&fake), [(1, (false, true, true, false))]);
	Ok(())
}
