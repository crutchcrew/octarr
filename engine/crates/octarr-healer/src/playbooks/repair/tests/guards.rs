//! The kernel's guards over the healer's playbooks: safe mode, outages, budgets, a crash in the
//! middle of a call, and coordination with what the Downloads page did.

use super::*;
use crate::playbooks::repair::detect::{self, Done, Strikes};
use crate::playbooks::repair::handlers::RemoveParams;
use crate::playbooks::repair::world::Rules;
use crate::service::{self, Shared};
use crate::settings::Settings;

/// A removal with data of row `id`, as the fake payload playbook proposes it: class A2.
fn purge(id: i64) -> Step {
	let params = RemoveParams {
		app: SONARR.to_owned(),
		row: id,
		download_id: Some(format!("AH{id}")),
		client: Some(CLIENT.to_owned()),
		series_id: Some(id),
		removal: catalogue::PURGE,
		..RemoveParams::default()
	};

	Step {
		spec: catalogue::FAKE_PAYLOAD,
		proposal: octarr_core::actions::Proposal::new(
			catalogue::FAKE_PAYLOAD.name,
			queue_row_target(id),
			format!("A fake payload {id}"),
		)
		.params(serde_json::json!(params)),
	}
}

fn rows_of(ids: std::ops::Range<i64>) -> Arc<Fake> {
	Fake::with(|apps| {
		apps.tracked = 10_000;
		apps.rows.insert(
			SONARR.to_owned(),
			ids.map(|id| RowFacts {
				id,
				download_id: Some(format!("AH{id}")),
				series_id: Some(id),
				..RowFacts::default()
			})
			.collect(),
		);
	})
}

#[tokio::test]
async fn a_missing_storage_sentinel_stops_every_write() -> TestResult {
	let fake = rows_of(1..2);
	let rig = Rig::enabled("sentinel", Mode::Auto, Arc::clone(&fake)).await?;

	rig.actions.sentinel(false, "media").await?;
	let outcome = rig.propose(purge(1)).await?;

	assert_eq!(outcome.result, OutcomeKind::Blocked);
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn the_vpn_down_in_the_middle_of_the_strikes_holds_them_and_every_removal() -> TestResult {
	let stuck = row(5, "ee05", Some(Cause::StalledTransfer));
	let mut stalled = transfer("ee05", TransferState::Stalled, 200);
	stalled.seeds = Some(0);
	stalled.last_progress_at = Some(NOW - 20 * HOUR_MS);
	let (mut world, fake) = world_and_apps(vec![stuck], vec![stalled]);
	let rig = Rig::enabled("vpn", Mode::Auto, Arc::clone(&fake)).await?;
	let rules = Rules::default();
	let mut strikes = Strikes::default();

	detect::queue(&world, &rules, &mut strikes, &Done::default());
	detect::queue(&world, &rules, &mut strikes, &Done::default());
	world.outage = true;
	let while_down = (0..5)
		.flat_map(|_| detect::queue(&world, &rules, &mut strikes, &Done::default()))
		.count();
	let count_while_down = strikes.of(&world.transfers[0]).map(|strike| strike.count);
	// The kernel hears of it too, and holds a removal with data proposed meanwhile
	rig.actions
		.outage("downloads", Some("the VPN does not answer"))
		.await?;
	let held = rig.propose(purge(5)).await?;
	rig.actions.outage("downloads", None).await?;
	world.outage = false;
	let after = detect::queue(&world, &rules, &mut strikes, &Done::default());

	assert_eq!(while_down, 0);
	assert_eq!(count_while_down, Some(2));
	assert_eq!(held.result, OutcomeKind::Blocked);
	// Back up, the third bad look in a row is the last strike
	assert_eq!(
		after.iter().map(|step| step.spec.name).collect::<Vec<_>>(),
		["f-q1"]
	);
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn the_eleventh_removal_with_data_in_an_hour_is_held() -> TestResult {
	let fake = rows_of(1..12);
	let rig = Rig::enabled("budget", Mode::Auto, Arc::clone(&fake)).await?;
	let mut outcomes = Vec::new();

	for id in 1..12 {
		outcomes.push(rig.propose(purge(id)).await?);
	}

	assert_eq!(kinds(&outcomes[..10]), vec![OutcomeKind::Succeeded; 10]);
	assert_eq!(outcomes[10].result, OutcomeKind::Blocked);
	assert_eq!(outcomes[10].guard.as_deref(), Some("blast_radius"));
	assert_eq!(fake.read(|apps| apps.removals.len()), 10);
	Ok(())
}

#[tokio::test]
async fn a_crash_between_the_ledger_and_the_call_is_read_back_and_never_sent_twice() -> TestResult {
	let fake = rows_of(1..2);
	let rig = Rig::enabled("crash", Mode::Auto, Arc::clone(&fake)).await?;
	let (entered, started) = oneshot::channel();
	*fake.entered.lock().unwrap_or_else(PoisonError::into_inner) = Some(entered);
	fake.hold.store(true, Ordering::Release);

	let actions = rig.actions.clone();
	let call = tokio::spawn(async move { actions.propose(purge(1).proposal).await });
	started.await?;
	// The process dies with the call made and its answer never read
	call.abort();
	let _ = call.await;
	fake.hold.store(false, Ordering::Release);
	let booted = Kernel::new(rig.db.clone(), Events::new(0));
	for spec in catalogue::ALL {
		let pipeline: Arc<dyn Pipeline> = fake.clone();
		booted.register(
			"healer",
			spec.name,
			crate::playbooks::repair::handlers::Book::playbook(spec, pipeline),
		)?;
	}
	let recovered = booted.recover().await?;
	let ledger = booted
		.list(Filter {
			service: Some("healer".to_owned()),
			..Filter::default()
		})
		.await?;

	assert_eq!(recovered.interrupted, 1);
	assert_eq!(recovered.landed, 1);
	assert_eq!(
		statuses(&ledger),
		vec![("f-i1".to_owned(), Status::Succeeded)]
	);
	// One call, read back after the restart, not made again
	assert_eq!(fake.read(|apps| apps.removals.len()), 1);
	let _ = &rig.dir;
	Ok(())
}

#[tokio::test]
async fn a_write_the_app_refuses_is_recorded_as_failed_and_nothing_changes() -> TestResult {
	let fake = rows_of(1..2);
	let rig = Rig::enabled("refused", Mode::Auto, Arc::clone(&fake)).await?;
	fake.change(|apps| apps.refuse_next = true);

	let outcome = rig.propose(purge(1)).await?;

	assert_eq!(outcome.result, OutcomeKind::Failed);
	assert_eq!(
		fake.read(|apps| apps.rows.get(SONARR).map(Vec::len)),
		Some(1)
	);
	Ok(())
}

/// A transfer the healer saw in the queue, removed on the Downloads page through the kernel: the
/// rig, the world before and the world after, where its episode is still wanted.
async fn removed_on_the_page(
	name: &str,
) -> Result<(Rig, World, World), Box<dyn std::error::Error>> {
	let tracked = row(30, "ba30", None);
	let item = crate::playbooks::repair::world::ItemView {
		app: SONARR.to_owned(),
		key: crate::state::ItemKey::Episode {
			series: 5,
			episode: 80,
		},
		series_id: Some(5),
		season: Some(1),
		number: Some(30),
		episode_id: Some(80),
		movie_id: None,
		missing: true,
		upgrade: false,
		due_at: Some(NOW - 100 * HOUR_MS),
		cause: None,
	};
	let mut carried = tracked.clone();
	carried.episode_id = Some(80);
	let (before, fake) = world_and_apps(
		vec![carried],
		vec![transfer("ba30", TransferState::Downloading, 300)],
	);
	let release: Release = serde_json::from_value(octarr_mocks::sonarr::release(
		"guid-80",
		1,
		"Example Show S01E30",
		Some(1),
		&[30],
	))?;
	fake.change(move |apps| apps.releases = vec![release]);
	let rig = Rig::enabled(name, Mode::Auto, Arc::clone(&fake)).await?;
	// The Downloads service removes it through the kernel, under its own name
	rig.kernel.register(
		"downloads",
		"remove-keeping-data",
		octarr_core::actions::Playbook::new("Remove", octarr_core::actions::Class::A1, Removed),
	)?;
	rig.kernel
		.set_playbook_mode(
			"downloads",
			None,
			Some(PlaybookMode::Auto),
			&Actor::user("owner"),
		)
		.await?;
	let removed = rig
		.kernel
		.propose(
			"downloads",
			octarr_core::actions::Proposal::new(
				"remove-keeping-data",
				octarr_core::actions::Target::new(TRANSFER, "ba30"),
				"Remove from the page",
			)
			.params(serde_json::json!({ "client": CLIENT })),
			Actor::user("owner"),
		)
		.await?;
	let after = World {
		now: NOW + 60_000,
		items: vec![item],
		clients: vec![client()],
		..World::default()
	};

	assert_eq!(removed.result, OutcomeKind::Succeeded);
	Ok((rig, before, after))
}

#[tokio::test]
async fn a_transfer_removed_on_the_downloads_page_is_asked_about_once_and_not_grabbed_again()
-> TestResult {
	let (rig, before, after) = removed_on_the_page("coordination").await?;
	let fake = Arc::clone(&rig.fake);
	let mut state = heal::State::default();
	heal::pass(before, &Rules::default(), &mut state, &*fake, &rig.actions).await?;

	let first = heal::pass(
		after.clone(),
		&Rules::default(),
		&mut state,
		&*fake,
		&rig.actions,
	)
	.await?;
	let second = heal::pass(after, &Rules::default(), &mut state, &*fake, &rig.actions).await?;

	assert_eq!(
		kinds(&first.into_values().collect::<Vec<_>>()),
		[OutcomeKind::Escalated]
	);
	assert_eq!(second.len(), 0);
	// No search and no grab for the episode the owner removed
	assert!(fake.read(|apps| apps.searches.is_empty()));
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn a_restart_keeps_holding_what_was_removed_on_the_downloads_page() -> TestResult {
	let (rig, before, after) = removed_on_the_page("coordination-restart").await?;
	let fake = Arc::clone(&rig.fake);
	let run = async |world: World| {
		// Each run is the first of a healer just started: nothing kept in memory
		let shared = Shared::with(Settings::default());
		shared.offer(world);
		service::heal::once(&shared, &rig.healer_db, &*fake, &rig.actions).await
	};
	run(before).await?;

	let first = run(after.clone()).await?;
	let second = run(after).await?;

	assert_eq!(
		kinds(&first.into_values().collect::<Vec<_>>()),
		[OutcomeKind::Escalated]
	);
	assert_eq!(second.len(), 0);
	assert!(fake.read(|apps| apps.searches.is_empty()));
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn a_restart_keeps_holding_the_items_of_every_arr_that_pointed_at_a_removed_download()
-> TestResult {
	let (rig, mut before, mut after) = removed_on_the_page("coordination-two-arrs").await?;
	let fake = Arc::clone(&rig.fake);
	// A second arr's row points at the same transfer, for an episode of its own
	let mut second = before.rows.first().cloned().ok_or("no row")?;
	second.app = "uhd".to_owned();
	second.id = 31;
	second.episode_id = Some(81);
	before.rows.push(second);
	let mut other = after.items.first().cloned().ok_or("no item")?;
	other.app = "uhd".to_owned();
	other.key = crate::state::ItemKey::Episode {
		series: 5,
		episode: 81,
	};
	other.episode_id = Some(81);
	after.items.push(other);
	let run = async |world: World| {
		let shared = Shared::with(Settings::default());
		shared.offer(world);
		service::heal::once(&shared, &rig.healer_db, &*fake, &rig.actions).await
	};
	run(before).await?;

	run(after.clone()).await?;
	run(after).await?;

	// Neither arr's episode is searched on the healer's own, before or after a restart
	assert!(fake.read(|apps| apps.searches.is_empty()));
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

/// The Downloads service's removal, as far as the healer sees it: a row in the ledger.
struct Removed;

impl octarr_core::actions::Handler for Removed {
	fn pre_check<'a>(
		&'a self,
		_: &'a octarr_core::actions::Planned,
	) -> BoxFuture<'a, Result<octarr_core::actions::PreCheck, octarr_core::actions::HandlerError>>
	{
		Box::pin(async { Ok(octarr_core::actions::PreCheck::Proceed) })
	}

	fn execute<'a>(
		&'a self,
		_: &'a octarr_core::actions::Planned,
		_: &'a WritePermit,
	) -> BoxFuture<'a, Result<(), octarr_core::actions::HandlerError>> {
		Box::pin(async { Ok(()) })
	}

	fn verify<'a>(
		&'a self,
		_: &'a octarr_core::actions::Planned,
	) -> BoxFuture<'a, Result<octarr_core::actions::Verified, octarr_core::actions::HandlerError>>
	{
		Box::pin(async { Ok(octarr_core::actions::Verified::Landed("gone".to_owned())) })
	}
}

/// A removal of row 1 as a caller might send it through the generic action route: the right
/// row, and nothing about its download.
fn bare(spec: catalogue::Spec) -> Step {
	Step {
		spec,
		proposal: octarr_core::actions::Proposal::new(spec.name, queue_row_target(1), "Bare")
			.params(serde_json::json!({ "app": SONARR, "row": 1, "seriesId": 5 })),
	}
}

#[tokio::test]
async fn a_removal_that_leaves_out_the_download_is_checked_against_the_live_row_and_refused()
-> TestResult {
	let wanted = row(1, "ea01", Some(Cause::NotInLibrary));
	let (_, fake) = world_and_apps(
		vec![wanted],
		vec![transfer("ea01", TransferState::Downloading, 400)],
	);
	let rig = Rig::enabled("bare-wanted", Mode::Auto, Arc::clone(&fake)).await?;

	let outcome = rig.propose(bare(catalogue::NOT_IN_LIBRARY)).await?;

	assert_ne!(outcome.result, OutcomeKind::Succeeded);
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn a_removal_naming_its_download_still_reads_the_client_itself() -> TestResult {
	let finished = row(1, "eb01", Some(Cause::NotInLibrary));
	let (_, fake) = world_and_apps(
		vec![finished],
		vec![transfer("eb01", TransferState::Seeding, 1000)],
	);
	fake.change(|apps| {
		if let Some(transfer) = apps.transfers.get_mut("eb01") {
			transfer.category = Some(crate::playbooks::repair::world::PROTECTED.to_owned());
		}
	});
	let rig = Rig::enabled("bare-protected", Mode::Auto, Arc::clone(&fake)).await?;
	let mut step = bare(catalogue::NOT_IN_LIBRARY);
	// It names the download, and a client that does not hold it
	step.proposal.params["downloadId"] = "EB01".into();
	step.proposal.params["client"] = "elsewhere".into();

	let outcome = rig.propose(step).await?;

	assert_ne!(outcome.result, OutcomeKind::Succeeded);
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn a_removal_waits_while_a_client_does_not_answer() -> TestResult {
	let finished = row(1, "ec01", Some(Cause::NotInLibrary));
	let (_, fake) = world_and_apps(
		vec![finished],
		vec![transfer("ec01", TransferState::Seeding, 1000)],
	);
	fake.change(|apps| apps.client_down = true);
	let rig = Rig::enabled("bare-down", Mode::Auto, Arc::clone(&fake)).await?;
	let mut step = bare(catalogue::NOT_IN_LIBRARY);
	step.proposal.params["downloadId"] = "EC01".into();

	let outcome = rig.propose(step).await?;

	assert_ne!(outcome.result, OutcomeKind::Succeeded);
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

/// Row 1's download in two clients: unguarded in [`CLIENT`], protected in `daemon`. The arr
/// names `arr_client` as the one that holds it.
fn held_twice(arr_client: Option<&str>) -> Arc<Fake> {
	let mut finished = row(1, "ee01", Some(Cause::NotInLibrary));
	finished.transfer = Some(("daemon".to_owned(), "ee01".to_owned()));
	let (_, fake) = world_and_apps(
		vec![finished],
		vec![transfer("ee01", TransferState::Seeding, 1000)],
	);
	let arr_client = arr_client.map(str::to_owned);
	fake.change(move |apps| {
		let unguarded = apps.transfers.get("ee01").cloned();
		if let Some(mut copy) = unguarded {
			copy.category = Some(crate::playbooks::repair::world::PROTECTED.to_owned());
			apps.elsewhere.push(("daemon".to_owned(), copy));
		}
		for row in apps.rows.values_mut().flatten() {
			row.client.clone_from(&arr_client);
		}
	});
	fake
}

#[tokio::test]
async fn a_removal_checks_the_copy_in_the_client_the_arr_names_not_the_first_found() -> TestResult {
	let fake = held_twice(Some("Daemon"));
	let rig = Rig::enabled("two-copies", Mode::Auto, Arc::clone(&fake)).await?;
	let mut step = bare(catalogue::NOT_IN_LIBRARY);
	step.proposal.params["downloadId"] = "EE01".into();
	step.proposal.params["client"] = "daemon".into();

	let outcome = rig.propose(step).await?;

	assert_ne!(outcome.result, OutcomeKind::Succeeded);
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn a_removal_waits_when_two_clients_hold_its_download_and_the_arr_names_neither() -> TestResult
{
	let fake = held_twice(None);
	// Neither copy is protected: only which one is the row's own is in doubt
	fake.change(|apps| {
		for (_, copy) in &mut apps.elsewhere {
			copy.category = None;
		}
	});
	let rig = Rig::enabled("two-copies-unnamed", Mode::Auto, Arc::clone(&fake)).await?;
	let mut step = bare(catalogue::NOT_IN_LIBRARY);
	step.proposal.params["downloadId"] = "EE01".into();
	step.proposal.params["client"] = CLIENT.into();

	let outcome = rig.propose(step).await?;

	assert_ne!(outcome.result, OutcomeKind::Succeeded);
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn a_removal_names_its_client_as_the_configuration_writes_it() -> TestResult {
	let finished = row(1, "eg01", Some(Cause::NotInLibrary));
	let (_, fake) = world_and_apps(
		vec![finished],
		vec![transfer("eg01", TransferState::Seeding, 1000)],
	);
	let rig = Rig::enabled("client-case", Mode::Auto, Arc::clone(&fake)).await?;
	let mut step = bare(catalogue::NOT_IN_LIBRARY);
	step.proposal.params["downloadId"] = "EG01".into();
	// The read-back would look for a client by this name and find none
	step.proposal.params["client"] = CLIENT.to_ascii_uppercase().into();

	let outcome = rig.propose(step).await?;

	assert_ne!(outcome.result, OutcomeKind::Succeeded);
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn a_deleting_removal_names_a_configured_client_though_none_holds_the_download() -> TestResult
{
	let stalled = row(1, "eh01", Some(Cause::StalledTransfer));
	let (_, fake) = world_and_apps(vec![stalled], vec![]);
	let rig = Rig::enabled("client-gone", Mode::Auto, Arc::clone(&fake)).await?;
	let mut step = bare(catalogue::DEAD_TORRENT);
	step.proposal.params["downloadId"] = "EH01".into();
	// A client renamed since the proposal was made: the read-back could not find it
	step.proposal.params["client"] = "renamed".into();

	let outcome = rig.propose(step).await?;

	assert_ne!(outcome.result, OutcomeKind::Succeeded);
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

/// Row 1's download, with its file, in [`CLIENT`] and in `daemon`; and a row of another arr on
/// the same hash, for an item with no file, whose arr names `waiting_on` as its client.
fn served_twice(waiting_on: Option<&str>) -> Arc<Fake> {
	let mut finished = row(1, "ei01", Some(Cause::StalledTransfer));
	finished.has_file = true;
	let (_, fake) = world_and_apps(
		vec![finished],
		vec![transfer("ei01", TransferState::Seeding, 1000)],
	);
	let waiting_on = waiting_on.map(str::to_owned);
	fake.change(move |apps| {
		if let Some(copy) = apps.transfers.get("ei01").cloned() {
			apps.elsewhere.push(("daemon".to_owned(), copy));
		}
		for row in apps.rows.values_mut().flatten() {
			row.client = Some(CLIENT.to_owned());
		}
		apps.rows.insert(
			"uhd".to_owned(),
			vec![RowFacts {
				id: 7,
				download_id: Some("EI01".to_owned()),
				episode_id: Some(77),
				series_id: Some(5),
				has_file: false,
				client: waiting_on,
				..RowFacts::default()
			}],
		);
	});
	fake
}

#[tokio::test]
async fn a_purge_of_one_copy_passes_a_row_that_waits_on_another_client_s_copy() -> TestResult {
	let fake = served_twice(Some("Daemon"));
	let rig = Rig::enabled("served-elsewhere", Mode::Auto, Arc::clone(&fake)).await?;
	let mut step = bare(catalogue::DEAD_TORRENT);
	step.proposal.params["downloadId"] = "EI01".into();
	step.proposal.params["client"] = CLIENT.into();

	let outcome = rig.propose(step).await?;

	assert_eq!(outcome.result, OutcomeKind::Succeeded);
	assert_ne!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn a_purge_waits_on_a_row_whose_copy_can_t_be_told() -> TestResult {
	let fake = served_twice(None);
	let rig = Rig::enabled("served-unknown", Mode::Auto, Arc::clone(&fake)).await?;
	let mut step = bare(catalogue::DEAD_TORRENT);
	step.proposal.params["downloadId"] = "EI01".into();
	step.proposal.params["client"] = CLIENT.into();

	let outcome = rig.propose(step).await?;

	assert_ne!(outcome.result, OutcomeKind::Succeeded);
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn a_purge_waits_while_an_arr_s_queue_moves_under_its_read() -> TestResult {
	let mut finished = row(1, "ej01", Some(Cause::StalledTransfer));
	finished.has_file = true;
	let (_, fake) = world_and_apps(
		vec![finished],
		vec![transfer("ej01", TransferState::Seeding, 1000)],
	);
	fake.change(|apps| apps.queue_moved = true);
	let rig = Rig::enabled("queue-moved", Mode::Auto, Arc::clone(&fake)).await?;
	let mut step = bare(catalogue::DEAD_TORRENT);
	step.proposal.params["downloadId"] = "EJ01".into();
	step.proposal.params["client"] = CLIENT.into();

	let outcome = rig.propose(step).await?;

	assert_ne!(outcome.result, OutcomeKind::Succeeded);
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}
