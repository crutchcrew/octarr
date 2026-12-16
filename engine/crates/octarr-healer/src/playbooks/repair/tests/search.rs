//! The search playbooks: one paced interactive search, pack-aware grabs, release night, and the
//! stuck row that blocks every grab.

use super::*;
use crate::playbooks::repair::detect::Done;
use crate::playbooks::repair::search::{self as find, Memory};
use crate::playbooks::repair::world::{ItemView, Rules};
use crate::state::ItemKey;

fn episode(number: i64, due_hours_ago: i64) -> ItemView {
	ItemView {
		app: SONARR.to_owned(),
		key: ItemKey::Episode {
			series: 5,
			episode: u64::try_from(100 + number).unwrap_or_default(),
		},
		series_id: Some(5),
		season: Some(1),
		number: Some(number),
		episode_id: Some(100 + number),
		movie_id: None,
		missing: true,
		upgrade: false,
		due_at: Some(NOW - due_hours_ago * HOUR_MS),
		cause: None,
	}
}

fn release(
	guid: &str,
	title: &str,
	episodes: &[i64],
	resolution: i64,
) -> Result<Release, serde_json::Error> {
	let mut value = octarr_mocks::sonarr::release(guid, 1, title, Some(1), episodes);
	value["quality"]["quality"]["resolution"] = resolution.into();
	value["infoHash"] = guid.to_ascii_uppercase().into();
	serde_json::from_value(value)
}

fn world_of(items: Vec<ItemView>) -> World {
	World {
		now: NOW,
		items,
		clients: vec![client()],
		seasons: vec![{
			let mut whole = season(5, 1, 2);
			whole.monitored = true;
			whole
		}],
		..World::default()
	}
}

async fn grabs(rig: &Rig) -> Result<Vec<String>, Box<dyn std::error::Error>> {
	Ok(rig
		.ledger()
		.await?
		.into_iter()
		.filter(|view| view.status == Status::Succeeded)
		.map(|view| view.playbook)
		.collect())
}

#[tokio::test]
async fn a_season_pack_better_than_its_singles_is_grabbed_in_one_season_search() -> TestResult {
	let pack = release("pack", "Example Show S01 1080p", &[], 1080)?;
	let singles = [
		release("one", "Example Show S01E01 720p", &[1], 720)?,
		release("two", "Example Show S01E02 720p", &[2], 720)?,
	];
	let fake = Fake::with(move |apps| {
		apps.releases = vec![pack];
		apps.releases.extend(singles);
	});
	let rig = Rig::enabled("pack", Mode::Auto, Arc::clone(&fake)).await?;

	heal::pass(
		world_of(vec![episode(1, 200), episode(2, 200)]),
		&Rules::default(),
		&mut heal::State::default(),
		&*fake,
		&rig.actions,
	)
	.await?;

	assert_eq!(
		fake.read(|apps| apps.searches.clone()),
		[Scope::Season {
			series: 5,
			season: 1
		}]
	);
	assert_eq!(grabs(&rig).await?, ["f-s3"]);
	assert_eq!(fake.writes().len(), 1);
	Ok(())
}

#[tokio::test]
async fn only_one_search_runs_however_much_is_missing() -> TestResult {
	let fake = Fake::with(|_| {});
	let rig = Rig::enabled("paced", Mode::Auto, Arc::clone(&fake)).await?;
	let mut state = heal::State::default();
	let items: Vec<ItemView> = (1..=40).map(|number| episode(number, 200)).collect();

	heal::pass(
		world_of(items.clone()),
		&Rules::default(),
		&mut state,
		&*fake,
		&rig.actions,
	)
	.await?;
	heal::pass(
		world_of(items),
		&Rules::default(),
		&mut state,
		&*fake,
		&rig.actions,
	)
	.await?;

	// Forty missing episodes are one season search, and the next pass waits out the spacing
	assert_eq!(fake.read(|apps| apps.searches.len()), 1);
	Ok(())
}

#[tokio::test]
async fn nothing_is_searched_or_grabbed_under_the_disk_floor() -> TestResult {
	let fake = Fake::with(|_| {});
	let mut world = world_of(vec![episode(1, 200)]);
	world.clients[0].free_space = Some(1);

	let steps = find::search(
		&world,
		&Rules::default(),
		&mut Memory::default(),
		&*fake,
		&Done::default(),
	)
	.await?;

	assert_eq!(steps.len(), 0);
	assert!(fake.read(|apps| apps.searches.is_empty()));
	Ok(())
}

#[tokio::test]
async fn singles_are_grabbed_one_release_each_when_no_pack_is_found() -> TestResult {
	let singles = [
		release("one", "Example Show S01E01", &[1], 1080)?,
		release("two", "Example Show S01E02", &[2], 1080)?,
	];
	let fake = Fake::with(move |apps| apps.releases = singles.to_vec());

	let steps = find::search(
		&world_of(vec![episode(1, 200), episode(2, 200)]),
		&Rules::default(),
		&mut Memory::default(),
		&*fake,
		&Done::default(),
	)
	.await?;

	assert_eq!(steps.len(), 2);
	assert!(
		steps
			.iter()
			.all(|step| step.spec.name == "f-s1" && step.proposal.target.kind == "release")
	);
	Ok(())
}

#[tokio::test]
async fn on_release_night_only_refused_releases_mean_waiting_and_no_stopgap() -> TestResult {
	let mut refused = release("cam", "Example Show S01E01 CAM", &[1], 480)?;
	refused.approved = false;
	refused.rejected = true;
	refused.rejections = vec!["Profile does not allow this quality".into()];
	let fake = Fake::with(move |apps| apps.releases = vec![refused]);

	let steps = find::search(
		&world_of(vec![episode(1, 1)]),
		&Rules::default(),
		&mut Memory::default(),
		&*fake,
		&Done::default(),
	)
	.await?;

	assert_eq!(
		steps.iter().map(|step| step.spec.name).collect::<Vec<_>>(),
		["f-s15-wait"]
	);
	assert_eq!(steps[0].spec.class, octarr_core::actions::Class::A0);
	Ok(())
}

#[tokio::test]
async fn a_release_grabbed_as_often_as_one_may_be_is_not_grabbed_again() -> TestResult {
	let single = release("again", "Example Show S01E01", &[1], 1080)?;
	let fake = Fake::with(move |apps| apps.releases = vec![single]);
	let done = Done {
		grabs: BTreeMap::from([("Example Show S01E01".to_owned(), 3)]),
		..Done::default()
	};
	let mut world = world_of(vec![episode(1, 200)]);
	world.seasons.clear();

	let steps = find::search(
		&world,
		&Rules::default(),
		&mut Memory::default(),
		&*fake,
		&done,
	)
	.await?;

	assert!(steps.iter().all(|step| step.spec.name != "f-s1"));
	Ok(())
}

#[tokio::test]
async fn a_grab_of_a_release_already_queued_is_done_already_and_sends_nothing() -> TestResult {
	let single = release("dup", "Example Show S01E01", &[1], 1080)?;
	let fake = Fake::with(move |apps| {
		apps.releases = vec![single];
		apps.rows.insert(
			SONARR.to_owned(),
			vec![RowFacts {
				id: 1,
				download_id: Some("DUP".to_owned()),
				title: Some("Example Show S01E01".to_owned()),
				episode_id: Some(101),
				..RowFacts::default()
			}],
		);
	});
	let rig = Rig::enabled("duplicate", Mode::Auto, Arc::clone(&fake)).await?;
	let steps = find::search(
		&world_of(vec![episode(1, 200)]),
		&Rules::default(),
		&mut Memory::default(),
		&*fake,
		&Done::default(),
	)
	.await?;

	let outcome = rig
		.propose(steps.into_iter().next().ok_or("no step")?)
		.await?;

	assert_eq!(outcome.result, OutcomeKind::AlreadyDone);
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}
