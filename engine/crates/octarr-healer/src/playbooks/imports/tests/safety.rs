//! What keeps an import from writing what nobody planned or approved: proposals from outside,
//! files changed since the plan, the switches and the modes the owner set.

use std::path::Path;

use octarr_core::actions::{ActionError, Answer, Class, Handler as _, Planned, Via};

use super::super::arr::{CommandState, hardlink_verdict};
use super::super::dispatch::{self, Step};
use super::super::enrich::{self, Disabled, Enricher};
use super::super::handlers::{Import, ImportKind, ImportParams, plan_digest};
use super::super::live::{file_device, folder_device, link_check};
use super::*;
use crate::settings::PathMap;

/// A finished pack of four, none of whose episodes has a file.
fn pack() -> ImportInput {
	let files = (1..=4)
		.map(|number| {
			file(
				&format!("Copperline.S02.1080p.WEB-DL/Copperline.S02E{number:02}.1080p.WEB-DL.mkv"),
				true,
				Some(1_380),
			)
		})
		.collect();

	input(
		files,
		(1..=4).map(|number| episode(2, number, "")).collect(),
		"Copperline.S02.1080p.WEB-DL.x264-NOGRP",
		&[1, 4],
		true,
	)
}

/// The proposal of the import step the healer plans for `input`.
fn import_step(input: &ImportInput, download: &Download, policy: ImportPolicy) -> Option<Proposal> {
	let plan = crate::import::plan(input);

	dispatch::steps(&plan, input, download, &policy)
		.into_iter()
		.find_map(|step| match step {
			Step::Propose(proposal)
				if proposal.playbook == super::super::IMPORT
					|| proposal.playbook == super::super::IMPORT_EARLY =>
			{
				Some(proposal)
			}
			_ => None,
		})
}

#[tokio::test]
async fn an_import_the_healer_did_not_plan_is_refused() -> TestResult {
	let input = pack();
	let download = download(&input, &[]);
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;
	let Some(planned) = import_step(&input, &download, ImportPolicy::default()) else {
		return Err("no import was planned".into());
	};
	// The same import with two files' episodes swapped, as a caller might write it
	let mut swapped = planned.clone();
	let mut params: ImportParams = serde_json::from_value(swapped.params.clone())?;
	params.files.swap(0, 1);
	let (first, second) = (
		params.files[0].episodes.clone(),
		params.files[1].episodes.clone(),
	);
	params.files[0].episodes = second;
	params.files[1].episodes = first;
	swapped.params = serde_json::to_value(&params)?;
	// A reviewed import naming a review that does not exist
	let mut reviewed = planned.clone();
	reviewed.playbook = super::super::IMPORT_REVIEWED.to_owned();
	reviewed.params = serde_json::to_value(ImportParams {
		files: Vec::new(),
		review: Some("no-such-review".to_owned()),
		..params.clone()
	})?;

	let by_token = rig
		.kernel
		.0
		.propose(SERVICE, planned.clone(), Actor::token("agent", "owner"))
		.await;
	let unbacked = rig.kernel.propose(swapped).await?;
	let unreviewed = rig.kernel.propose(reviewed).await?;
	let imports_before = rig.arr.state().imports.len();
	let planned = rig.act(&input, &download).await?;

	assert!(matches!(by_token, Err(ActionError::Forbidden(..))));
	assert_ne!(unbacked.result, OutcomeKind::Succeeded);
	assert_ne!(unreviewed.result, OutcomeKind::Succeeded);
	assert_eq!(imports_before, 0);
	// The plan the healer made itself is imported, as planned
	assert_eq!(results(&planned), [OutcomeKind::Succeeded]);
	assert_eq!(rig.arr.state().imports.len(), 1);
	Ok(())
}

/// The pack, its second episode holding a file that failed its check.
fn with_a_failed_file() -> ImportInput {
	let mut input = pack();
	input.episodes[1].existing = ExistingFile::Present {
		quality: WEB_1080,
		failed_file_check: true,
	};
	input
}

#[tokio::test]
async fn a_replacement_is_asked_for_and_never_overwrites_another_file() -> TestResult {
	let input = with_a_failed_file();
	let download = download(&input, &[]);
	let asked_rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;
	let changed_rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;

	// The file the plan replaces is there still: the owner is asked, and approves
	let asked = asked_rig.act(&input, &download).await?;
	let approved = asked_rig
		.kernel
		.0
		.answer(
			asked[0].decision_id.as_deref().unwrap_or_default(),
			Answer {
				choice: octarr_core::actions::APPROVE.to_owned(),
				remember: None,
				confirmed: true,
				via: Via::Page,
			},
			Actor::user("owner"),
		)
		.await?;
	// Another import put a file of its own in its place between the plan and the call
	changed_rig.arr.state().episodes.insert(202, Some(9_999));
	let changed = changed_rig.act(&input, &download).await?;

	assert_eq!(results(&asked), [OutcomeKind::NeedsDecision]);
	assert_eq!(
		approved.outcome.map(|outcome| outcome.result),
		Some(OutcomeKind::Succeeded)
	);
	assert_eq!(asked_rig.arr.state().imports.len(), 1);
	assert!(
		changed
			.iter()
			.all(|outcome| outcome.result != OutcomeKind::Succeeded
				&& outcome.result != OutcomeKind::NeedsDecision)
	);
	assert_eq!(changed_rig.arr.state().imports.len(), 0);
	assert_eq!(
		changed_rig.arr.state().episodes.get(&202),
		Some(&Some(9_999))
	);
	Ok(())
}

#[tokio::test]
async fn a_plan_observed_is_carried_out_once_the_owner_lets_it_act() -> TestResult {
	let input = pack();
	let download = download(&input, &[]);
	let rig = Rig::new(state(&input, &download), ImportPolicy::default()).await?;

	let observed = rig.act(&input, &download).await?;
	let observed_again = rig.act(&input, &download).await?;
	rig.kernel
		.0
		.set_playbook_mode(
			SERVICE,
			Some(super::super::IMPORT),
			Some(PlaybookMode::Auto),
			&Actor::user("owner"),
		)
		.await?;
	let acted = rig.act(&input, &download).await?;
	let acted_again = rig.act(&input, &download).await?;

	assert_eq!(results(&observed), [OutcomeKind::Shadow]);
	assert_eq!(observed_again, []);
	assert_eq!(results(&acted), [OutcomeKind::Succeeded]);
	assert_eq!(acted_again, []);
	assert_eq!(rig.arr.state().imports.len(), 1);
	Ok(())
}

#[tokio::test]
async fn a_failed_step_is_tried_again_only_after_a_while() -> TestResult {
	let input = pack();
	let download = download(&input, &[]);
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;
	rig.arr.state().imports_land_nothing = true;

	let failed = rig.act_at(&input, &download, 1_000).await?;
	rig.arr.state().imports_land_nothing = false;
	let soon = rig.act_at(&input, &download, 60_000).await?;
	let later = rig
		.act_at(&input, &download, 1_000 + dispatch::RETRY_AFTER_MS)
		.await?;

	assert_eq!(results(&failed), [OutcomeKind::Failed]);
	assert_eq!(soon, []);
	assert_eq!(results(&later), [OutcomeKind::Succeeded]);
	Ok(())
}

/// A pack of four still downloading, its first two files finished.
fn downloading() -> ImportInput {
	let mut input = pack();
	input.release.finished = false;
	for file in &mut input.files[2..] {
		file.complete = false;
	}
	input
}

#[tokio::test]
async fn early_import_is_refused_while_its_switch_is_off_whatever_the_mode() -> TestResult {
	let input = downloading();
	let download = download(&input, &[]);
	// The switch is off, and the owner set every import playbook to act on its own
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;
	let on = ImportPolicy {
		early_import: true,
		..ImportPolicy::default()
	};
	let Some(early) = import_step(&input, &download, on) else {
		return Err("no early import was planned".into());
	};

	// A plan made while the switch was on, carried out after it was turned off
	let outcomes = rig.run(vec![Step::Propose(early)], 1_000).await?;

	assert_eq!(results(&outcomes), [OutcomeKind::Blocked]);
	assert_eq!(rig.arr.state().imports.len(), 0);
	Ok(())
}

#[tokio::test]
async fn early_import_is_refused_when_the_arr_would_copy() -> TestResult {
	let input = downloading();
	let download = download(&input, &[]);
	let policy = ImportPolicy {
		early_import: true,
		..ImportPolicy::default()
	};
	let rig = Rig::in_mode(state(&input, &download), policy, PlaybookMode::Auto).await?;
	rig.arr.state().copies = Some("The arr copies imported files.".to_owned());

	let outcomes = rig.act(&input, &download).await?;

	assert_eq!(results(&outcomes), [OutcomeKind::Blocked]);
	assert_eq!(rig.arr.state().imports.len(), 0);
	Ok(())
}

#[test]
fn files_go_in_early_only_as_links_on_one_filesystem() {
	assert!(hardlink_verdict(false, &[Some(1)], Some(1)).is_some());
	assert!(hardlink_verdict(true, &[Some(1)], Some(2)).is_some());
	assert!(hardlink_verdict(true, &[None], Some(1)).is_some());
	assert!(hardlink_verdict(true, &[Some(1)], None).is_some());
	assert!(hardlink_verdict(true, &[], Some(1)).is_some());
	// One file the healer can't read is enough to refuse, whatever the others are on
	assert!(hardlink_verdict(true, &[Some(1), None], Some(1)).is_some());
	assert!(hardlink_verdict(true, &[Some(1), Some(2)], Some(1)).is_some());
	assert_eq!(hardlink_verdict(true, &[Some(1), Some(1)], Some(1)), None);
}

#[tokio::test]
async fn an_episode_without_a_title_is_refreshed_first_then_reviewed() -> TestResult {
	let input = pack();
	let mut download = download(&input, &[]);
	download.messages = vec!["Its title is still TBA: not imported yet".to_owned()];
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;

	let id = dispatch::draft(&crate::import::plan(&input), &input, &download).id();

	let first = rig.act(&input, &download).await?;
	let refreshed = rig.arr.state().refreshed.clone();
	let no_review = rig.reviews.review(&id).await?;
	// The refresh did not give the episode its title: the next pass asks the owner
	let second = rig.act(&input, &download).await?;
	let review = rig.reviews.review(&id).await?;

	assert_eq!(results(&first), [OutcomeKind::Succeeded]);
	assert_eq!(refreshed, [SERIES]);
	assert!(no_review.is_none());
	assert_eq!(results(&second), [OutcomeKind::NeedsDecision]);
	assert_eq!(
		review.and_then(|review| review.decision),
		second[0].decision_id
	);
	assert_eq!(rig.arr.state().imports.len(), 0);
	Ok(())
}

#[tokio::test]
async fn an_import_is_verified_from_the_files_when_its_command_cannot_be_read() -> TestResult {
	let input = pack();
	let download = download(&input, &[]);
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;
	rig.arr.state().commands_unreadable = true;

	let outcomes = rig.act(&input, &download).await?;

	assert_eq!(results(&outcomes), [OutcomeKind::Succeeded]);
	Ok(())
}

#[tokio::test]
async fn the_arr_parser_is_asked_only_when_the_metadata_switch_is_on() -> TestResult {
	let input = pack();
	let download = download(&input, &[]);
	let rig = Rig::new(state(&input, &download), ImportPolicy::default()).await?;
	rig.arr
		.state()
		.parsed
		.insert("reel.mkv".to_owned(), (SERIES, vec![203]));
	let arrs: Arc<dyn super::super::arr::Arrs> = Arc::new(MemoryArrs(Arc::clone(&rig.arr)));
	let on = ImportPolicy {
		metadata: true,
		..ImportPolicy::default()
	};

	let off = enrich::live(&ImportPolicy::default(), Arc::clone(&arrs));
	let on = enrich::live(&on, arrs);

	assert_eq!(
		off.lookup(APP, SERIES, "/downloads/pack/reel.mkv").await,
		None
	);
	assert_eq!(
		on.lookup(APP, SERIES, "/downloads/pack/reel.mkv").await,
		Some(vec![203])
	);
	// A file the parser places in another series is not proposed
	assert_eq!(
		on.lookup(APP, SERIES + 1, "/downloads/pack/reel.mkv").await,
		None
	);
	assert_eq!(Disabled.lookup(APP, SERIES, "reel.mkv").await, None);
	Ok(())
}

#[test]
fn the_metadata_switch_is_read_from_the_environment() {
	let read = |value: &str| {
		let env: octarr_core::config::Env = [(crate::settings::IMPORT_METADATA, value)]
			.into_iter()
			.collect();
		Settings::read(&env).0.import.metadata
	};

	assert!(read("on"));
	assert!(!read("off"));
	assert!(
		!Settings::read(&octarr_core::config::Env::default())
			.0
			.import
			.metadata
	);
}

/// The approving answer the inbox gives.
fn approval() -> Answer {
	Answer {
		choice: octarr_core::actions::APPROVE.to_owned(),
		remember: None,
		confirmed: true,
		via: Via::Page,
	}
}

#[tokio::test]
async fn a_replacement_never_runs_on_the_healers_word_alone() -> TestResult {
	let input = with_a_failed_file();
	let download = download(&input, &[]);
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;
	// The file the plan replaces went away since: nothing is left to show the owner, and the
	// import would run on its own
	rig.arr.state().episodes.insert(202, None);

	let outcomes = rig.act(&input, &download).await?;

	assert_eq!(results(&outcomes), [OutcomeKind::Blocked]);
	assert_eq!(rig.arr.state().imports.len(), 0);
	Ok(())
}

#[tokio::test]
async fn a_file_that_lands_right_before_the_call_is_never_overwritten() -> TestResult {
	let input = with_a_failed_file();
	let download = download(&input, &[]);
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;
	let asked = rig.act(&input, &download).await?;
	// The approved run reads the episodes three times as it checks: what it would replace, the
	// files, and what it would replace once more. Another import lands right after the last
	{
		let mut arr = rig.arr.state();
		arr.install_after = Some((arr.episode_reads + 3, 202, 9_999));
	}

	let approved = rig
		.kernel
		.0
		.answer(
			asked[0].decision_id.as_deref().unwrap_or_default(),
			approval(),
			Actor::user("owner"),
		)
		.await?;
	let arr = rig.arr.state();

	assert_eq!(results(&asked), [OutcomeKind::NeedsDecision]);
	assert!(arr.install_after.is_none(), "the other file never landed");
	assert_eq!(
		approved.outcome.map(|outcome| outcome.result),
		Some(OutcomeKind::Failed)
	);
	assert_eq!(arr.imports.len(), 0);
	assert_eq!(arr.episodes.get(&202), Some(&Some(9_999)));
	Ok(())
}

#[tokio::test]
async fn an_episode_gone_right_before_the_call_is_never_imported_to() -> TestResult {
	let input = pack();
	let download = download(&input, &[]);
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;
	// The run reads the episodes three times as it checks: what it would replace, the files, and
	// what it would replace once more. An episode without a file leaves the series right after
	{
		let mut arr = rig.arr.state();
		arr.remove_after = Some((arr.episode_reads + 3, 201));
	}

	let outcomes = rig.act(&input, &download).await?;
	let arr = rig.arr.state();

	assert!(arr.remove_after.is_none(), "the episode never left");
	assert_eq!(results(&outcomes), [OutcomeKind::Failed]);
	assert_eq!(arr.imports.len(), 0);
	assert!(!arr.episodes.contains_key(&201));
	Ok(())
}

#[test]
fn each_file_to_link_is_checked_where_the_healer_sees_it() {
	let settings = Settings {
		download_paths: vec![PathMap {
			client: "/downloads".to_owned(),
			local: PathBuf::from("/srv/pool/downloads"),
		}],
		..Settings::default()
	};
	let device = |path: &Path| match path.to_str() {
		Some("/srv/pool/downloads/pack/one.mkv") => Some(7),
		Some("/srv/pool/downloads/pack/two.mkv") => Some(8),
		_ => None,
	};
	let one = "/downloads/pack/one.mkv".to_owned();
	let two = "/downloads/pack/two.mkv".to_owned();
	let outside = "/elsewhere/pack/three.mkv".to_owned();

	// The first file is on the library's filesystem, the one imported is not, or can't be placed
	let other = link_check(&settings, true, std::slice::from_ref(&two), Some(7), device);
	let unplaced = link_check(&settings, true, &[one.clone(), outside], Some(7), device);
	let linked = link_check(&settings, true, &[one], Some(7), device);

	assert!(other.is_some());
	assert!(unplaced.is_some());
	assert_eq!(linked, None);
}

/// Gives a file its permissions back, so its folder can be removed.
#[cfg(unix)]
struct Locked(std::path::PathBuf);

#[cfg(unix)]
impl Drop for Locked {
	fn drop(&mut self) {
		use std::os::unix::fs::PermissionsExt as _;

		let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o644));
	}
}

#[cfg(unix)]
#[test]
fn a_file_the_healer_cannot_read_is_never_taken_to_link() -> TestResult {
	use std::os::unix::fs::PermissionsExt as _;

	let dir = Scratch::new()?;
	let pack = dir.0.join("pack");
	std::fs::create_dir_all(&pack)?;
	std::fs::write(pack.join("one.mkv"), b"one")?;
	std::fs::write(pack.join("two.mkv"), b"two")?;
	let locked = Locked(pack.join("two.mkv"));
	std::fs::set_permissions(&locked.0, std::fs::Permissions::from_mode(0o000))?;
	let settings = Settings {
		download_paths: vec![PathMap {
			client: "/downloads".to_owned(),
			local: dir.0.clone(),
		}],
		..Settings::default()
	};
	// The same filesystem as both files: only reading one can tell them apart
	let library = folder_device(&dir.0.join("library").join("Copperline"));

	// Root opens any file, and has nothing here to refuse
	if std::fs::File::open(&locked.0).is_ok() {
		return Ok(());
	}

	let readable = link_check(
		&settings,
		true,
		&["/downloads/pack/one.mkv".to_owned()],
		library,
		file_device,
	);
	let unreadable = link_check(
		&settings,
		true,
		&["/downloads/pack/two.mkv".to_owned()],
		library,
		file_device,
	);

	assert!(library.is_some());
	assert_eq!(readable, None);
	assert!(unreadable.is_some());
	Ok(())
}

#[tokio::test]
async fn early_import_checks_the_very_files_it_brings() -> TestResult {
	let input = downloading();
	let download = download(&input, &[]);
	let policy = ImportPolicy {
		early_import: true,
		..ImportPolicy::default()
	};
	let rig = Rig::in_mode(state(&input, &download), policy, PlaybookMode::Auto).await?;

	let outcomes = rig.act(&input, &download).await?;
	let arr = rig.arr.state();
	let imported: Vec<String> = arr.imports[0]
		.0
		.iter()
		.map(|file| file.path.clone())
		.collect();

	assert_eq!(results(&outcomes), [OutcomeKind::Succeeded]);
	assert_eq!(imported.len(), 2);
	assert_eq!(arr.link_checks, [imported]);
	Ok(())
}

/// A pack of eight whose fifth file stops far short of the episode.
fn cut_short() -> ImportInput {
	let files = (1..=8)
		.map(|number| {
			let seconds = if number == 5 { 400 } else { 1_380 };
			file(
				&format!("Copperline.S08.1080p.WEB-DL/Copperline.S08E{number:02}.1080p.WEB-DL.mkv"),
				true,
				Some(seconds),
			)
		})
		.collect();

	input(
		files,
		(1..=8).map(|number| episode(8, number, "")).collect(),
		"Copperline.S08.1080p.WEB-DL.x264-NOGRP",
		&[1, 1, 1, 1, 1, 1, 1, 8],
		true,
	)
}

#[tokio::test]
async fn a_search_owed_after_the_release_is_made_once_the_download_left_the_queue() -> TestResult {
	let input = cut_short();
	let download = download(&input, &[]);
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;
	rig.arr.state().searches_fail = true;

	let first = rig.act(&input, &download).await?;
	let queue_after = rig
		.arr
		.state()
		.queue
		.get(DOWNLOAD)
		.cloned()
		.unwrap_or_default();
	rig.arr.state().searches_fail = false;
	// The download left the queue with its release: no pass finds it there again
	rig.arr.state().queue.clear();
	let too_soon = rig.follow_ups(60_000).await?;
	let later = 1_000 + dispatch::RETRY_AFTER_MS;
	let retried = rig.follow_ups(later).await?;
	let after = rig.follow_ups(later * 2).await?;

	assert_eq!(
		results(&first),
		[
			OutcomeKind::Succeeded,
			OutcomeKind::Succeeded,
			OutcomeKind::Failed
		]
	);
	assert_eq!(queue_after, Vec::<i64>::new());
	assert_eq!(too_soon, []);
	assert_eq!(results(&retried), [OutcomeKind::Succeeded]);
	assert_eq!(after, []);
	assert_eq!(rig.arr.state().searched, [805, 805]);
	Ok(())
}

#[tokio::test]
async fn a_search_waits_while_any_row_of_the_download_is_queued() -> TestResult {
	let input = cut_short();
	let download = download(&input, &[]);
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;
	// Another row of the same download, which the plan does not release
	rig.arr
		.state()
		.queue
		.entry(DOWNLOAD.to_owned())
		.or_default()
		.push(QUEUE_ROW + 1);

	let first = rig.act(&input, &download).await?;
	let queue_after = rig
		.arr
		.state()
		.queue
		.get(DOWNLOAD)
		.cloned()
		.unwrap_or_default();
	let still_queued = rig.follow_ups(2_000).await?;
	// The other row leaves the queue too
	rig.arr.state().queue.clear();
	let left = rig.follow_ups(3_000).await?;
	let after = rig.follow_ups(4_000).await?;

	assert_eq!(
		results(&first),
		[OutcomeKind::Succeeded, OutcomeKind::Succeeded]
	);
	assert_eq!(queue_after, [QUEUE_ROW + 1]);
	assert_eq!(still_queued, []);
	assert_eq!(results(&left), [OutcomeKind::Succeeded]);
	assert_eq!(after, []);
	assert_eq!(rig.arr.state().searched, [805]);
	Ok(())
}

#[tokio::test]
async fn a_search_waits_on_the_queue_read_now_and_read_whole() -> TestResult {
	let input = cut_short();
	let download = download(&input, &[]);
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;
	// Another row of the same download, which the plan does not release
	rig.arr
		.state()
		.queue
		.entry(DOWNLOAD.to_owned())
		.or_default()
		.push(QUEUE_ROW + 1);

	let first = rig.act(&input, &download).await?;
	// A copy of the queue kept from before says the download left; the queue itself holds it
	rig.arr.state().queue_kept = Some(std::collections::BTreeMap::new());
	let kept_says_left = rig.follow_ups(2_000).await?;
	// The download left, but the read that says so saw the queue shift while paging
	{
		let mut arr = rig.arr.state();
		arr.queue.clear();
		arr.queue_shifts = true;
	}
	let shifted = rig.follow_ups(3_000).await?;
	rig.arr.state().queue_shifts = false;
	let read_whole = rig.follow_ups(4_000).await?;

	assert_eq!(
		results(&first),
		[OutcomeKind::Succeeded, OutcomeKind::Succeeded]
	);
	assert_eq!(kept_says_left, []);
	assert_eq!(shifted, []);
	assert_eq!(results(&read_whole), [OutcomeKind::Succeeded]);
	assert_eq!(rig.arr.state().searched, [805]);
	Ok(())
}

/// The kernel as a playbook proposes to it, whose release playbook is set to act right after its
/// mode was read: as an owner who changes it in between.
struct Flipping<'a>(&'a Rig);

impl dispatch::Proposer for Flipping<'_> {
	fn propose(
		&self,
		proposal: Proposal,
	) -> octarr_core::service::BoxFuture<'_, Result<Outcome, ActionError>> {
		dispatch::Proposer::propose(&self.0.kernel, proposal)
	}

	fn mode<'a>(
		&'a self,
		playbook: &'a str,
	) -> octarr_core::service::BoxFuture<'a, Result<PlaybookMode, ActionError>> {
		Box::pin(async move {
			let mode = dispatch::Proposer::mode(&self.0.kernel, playbook).await?;

			if playbook == super::super::RELEASE {
				self.0
					.kernel
					.0
					.set_playbook_mode(
						SERVICE,
						Some(playbook),
						Some(PlaybookMode::Auto),
						&Actor::user("owner"),
					)
					.await?;
			}

			Ok(mode)
		})
	}

	fn status<'a>(
		&'a self,
		action: &'a str,
	) -> octarr_core::service::BoxFuture<'a, Result<octarr_core::actions::Status, ActionError>>
	{
		dispatch::Proposer::status(&self.0.kernel, action)
	}
}

#[tokio::test]
async fn a_mode_changed_after_a_step_was_observed_never_lets_the_next_act() -> TestResult {
	let input = cut_short();
	let download = download(&input, &[]);
	let rig = Rig::new(state(&input, &download), ImportPolicy::default()).await?;
	let arrs = MemoryArrs(Arc::clone(&rig.arr));
	let ways = dispatch::Ways {
		proposer: &Flipping(&rig),
		reviews: rig.reviews.as_ref(),
		arrs: &arrs,
	};

	let outcomes =
		super::super::live::act(ways, &Disabled, &rig.settings, &input, &download, 1_000).await?;
	let arr = rig.arr.state();

	assert_eq!(
		results(&outcomes),
		[
			OutcomeKind::Shadow,
			OutcomeKind::Shadow,
			OutcomeKind::Shadow
		]
	);
	assert_eq!(arr.released, []);
	assert_eq!(arr.searched, Vec::<i64>::new());
	Ok(())
}

#[tokio::test]
async fn an_import_only_observed_never_lets_a_release_act() -> TestResult {
	let input = cut_short();
	let download = download(&input, &[]);
	let rig = Rig::new(state(&input, &download), ImportPolicy::default()).await?;
	rig.kernel
		.0
		.set_playbook_mode(
			SERVICE,
			Some(super::super::RELEASE),
			Some(PlaybookMode::Auto),
			&Actor::user("owner"),
		)
		.await?;

	let outcomes = rig.act(&input, &download).await?;
	let again = rig.act(&input, &download).await?;
	let arr = rig.arr.state();

	assert_eq!(results(&outcomes), [OutcomeKind::Shadow]);
	assert_eq!(again, []);
	assert_eq!(arr.released, []);
	assert_eq!(arr.searched, Vec::<i64>::new());
	Ok(())
}

#[tokio::test]
async fn a_review_waits_until_the_refresh_has_finished() -> TestResult {
	let input = pack();
	let mut download = download(&input, &[]);
	download.messages = vec!["Its title is still TBA: not imported yet".to_owned()];
	let id = dispatch::draft(&crate::import::plan(&input), &input, &download).id();
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;
	rig.arr.state().refreshes_wait = true;

	let running = rig.act(&input, &download).await?;
	let still_running = rig.act(&input, &download).await?;
	let reviewed_while_running = rig.reviews.review(&id).await?;
	// The arr finishes the refresh, and the kernel's sweep reads it back
	rig.arr.state().commands.fill(CommandState::Completed);
	rig.kernel.0.reverify().await?;
	let finished = rig.act(&input, &download).await?;
	let reviewed_on_finishing = rig.reviews.review(&id).await?;
	let asked = rig.act(&input, &download).await?;

	assert_eq!(results(&running), [OutcomeKind::Unverified]);
	assert_eq!(still_running, []);
	assert!(reviewed_while_running.is_none());
	// The pass that sees the refresh finished ends there: the next reads the queue again
	assert_eq!(finished, []);
	assert!(reviewed_on_finishing.is_none());
	assert_eq!(results(&asked), [OutcomeKind::NeedsDecision]);
	assert_eq!(rig.arr.state().refreshed, [SERIES]);
	Ok(())
}

#[tokio::test]
async fn a_read_back_after_a_restart_never_takes_the_old_file_for_the_new() -> TestResult {
	let input = with_a_failed_file();
	let download = download(&input, &[]);
	let rig = Rig::new(state(&input, &download), ImportPolicy::default()).await?;
	let Some(planned) = import_step(&input, &download, ImportPolicy::default()) else {
		return Err("no import was planned".into());
	};
	let params: ImportParams = serde_json::from_value(planned.params.clone())?;
	rig.reviews
		.authorize(&plan_digest(super::super::IMPORT, &params), DOWNLOAD, 1_000)
		.await?;
	// The other episodes have their new files; the one replaced still has its old file
	{
		let mut arr = rig.arr.state();
		arr.episodes.insert(201, Some(5_001));
		arr.episodes.insert(203, Some(5_003));
		arr.episodes.insert(204, Some(5_004));
	}
	// A handler of a process started again: it knows nothing of the call it made before
	let store: Arc<dyn super::super::reviews::Reviews> = Arc::clone(&rig.reviews) as _;
	let restarted = Import::new(
		Arc::new(MemoryArrs(Arc::clone(&rig.arr))),
		store,
		ImportKind::Mapped,
		Polling {
			looks: 1,
			every: Duration::ZERO,
		},
	);
	let action = Planned {
		id: "interrupted".to_owned(),
		service: SERVICE.to_owned(),
		playbook: super::super::IMPORT.to_owned(),
		class: Class::A3,
		target: planned.target.clone(),
		params: planned.params.clone(),
		undoing: None,
		proposed_by: None,
		decision: Some("approved".to_owned()),
	};

	let verified = restarted.verify(&action).await;

	assert!(
		!matches!(verified, Ok(octarr_core::actions::Verified::Landed(_))),
		"{verified:?}"
	);
	Ok(())
}
