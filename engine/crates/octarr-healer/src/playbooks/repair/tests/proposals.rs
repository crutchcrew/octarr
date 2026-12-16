//! An agent's requests in words: expanded into one action per thing, shown first, proposed as
//! the agent's own, and held to its scopes and to the limits of a list.

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use octarr_core::actions::{APPROVE, ActorKind, Answer, Via};
use octarr_core::auth::{Role, Scope, Scopes, TokenGrant, User};
use serde_json::{Value, json};
use tower::ServiceExt as _;

use super::*;
use crate::playbooks::repair::proposals::{self, Desk, Latest};

fn token(id: &str, scopes: &[Scope]) -> TokenGrant {
	TokenGrant {
		id: id.to_owned(),
		name: "agent".to_owned(),
		scopes: scopes
			.iter()
			.fold(Scopes::empty(), |scopes, scope| scopes.with(*scope)),
		created_by: User {
			id: uuid::Uuid::new_v4(),
			username: "owner".to_owned(),
			role: Role::Admin,
		},
		agent: "helper".to_owned(),
	}
}

fn desk(rig: &Rig, world: World) -> Router {
	let latest: Latest = Arc::new(Mutex::new(Some(world)));
	let pipeline: Arc<dyn Pipeline> = rig.fake.clone();

	proposals::routes(&Desk {
		actions: rig.actions.clone(),
		pipeline,
		latest,
	})
}

async fn post(
	router: &Router,
	path: &str,
	grant: &TokenGrant,
	body: &Value,
) -> Result<(StatusCode, Value), Box<dyn std::error::Error>> {
	let response = router
		.clone()
		.oneshot(
			Request::post(path)
				.extension(grant.clone())
				.body(Body::from(serde_json::to_vec(body)?))?,
		)
		.await?;
	let status = response.status();
	let bytes = to_bytes(response.into_body(), 1 << 20).await?;

	Ok((status, serde_json::from_slice(&bytes)?))
}

/// A queue of `redundant` finished rows the library has, and one row still downloading its
/// wanted episode, all marked redundant by the last pass.
fn cluttered(redundant: i64) -> (World, Arc<Fake>) {
	let mut rows: Vec<RowView> = (1..=redundant)
		.map(|id| {
			let mut row = row(id, &format!("da{id:02}"), Some(Cause::RedundantDownload));
			row.has_file = true;
			row
		})
		.collect();
	let mut transfers: Vec<TransferView> = (1..=redundant)
		.map(|id| transfer(&format!("da{id:02}"), TransferState::Seeding, 1000))
		.collect();
	rows.push(row(99, "db99", Some(Cause::RedundantDownload)));
	transfers.push(transfer("db99", TransferState::Downloading, 300));
	let (world, fake) = world_and_apps(rows, transfers);
	fake.change(|apps| {
		for row in apps.rows.values_mut().flatten() {
			row.has_file = row.id != 99;
		}
	});

	(world, fake)
}

#[tokio::test]
async fn a_clean_up_preview_lists_each_row_and_leaves_out_one_still_downloading() -> TestResult {
	let (world, fake) = cluttered(3);
	let rig = Rig::enabled("preview", Mode::Auto, Arc::clone(&fake)).await?;
	let router = desk(&rig, world);

	let (status, body) = post(
		&router,
		"/proposals/clean-up",
		&token("tok1", &[Scope::Read]),
		&json!({ "app": SONARR, "kind": "redundant", "preview": true }),
	)
	.await?;

	assert_eq!(status, StatusCode::OK);
	assert_eq!(body["items"].as_array().map(Vec::len), Some(3));
	assert_eq!(body["left"][0]["target"]["id"], "99");
	assert!(body.get("outcomes").is_none());
	// A preview writes nothing, not even a ledger row
	assert_eq!(rig.ledger().await?.len(), 0);
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn a_clean_up_runs_row_by_row_as_the_agent_with_its_token_recorded() -> TestResult {
	let (world, fake) = cluttered(3);
	let rig = Rig::enabled("clean", Mode::Auto, Arc::clone(&fake)).await?;
	let router = desk(&rig, world);

	let (status, body) = post(
		&router,
		"/proposals/clean-up",
		&token("tok2", &[Scope::Read, Scope::ActA1, Scope::ActA2]),
		&json!({ "app": SONARR, "kind": "redundant" }),
	)
	.await?;
	let ledger = rig.ledger().await?;

	assert_eq!(status, StatusCode::OK);
	assert_eq!(body["outcomes"].as_array().map(Vec::len), Some(3));
	assert_eq!(ledger.len(), 3);
	assert!(ledger.iter().all(|view| view.actor.kind == ActorKind::Token
		&& view.actor.id.as_deref() == Some("tok2")
		&& view.status == Status::Succeeded));
	// Each removal took its one row, and the row still downloading is untouched
	assert_eq!(
		fake.read(|apps| apps.removals.iter().map(|(id, _)| *id).collect::<Vec<_>>()),
		[1, 2, 3]
	);
	Ok(())
}

#[tokio::test]
async fn a_removal_with_data_needs_act_a2_and_its_proposer_may_not_answer_it() -> TestResult {
	let mut stuck = row(7, "dc07", Some(Cause::StalledTransfer));
	stuck.has_file = false;
	let mut stalled = transfer("dc07", TransferState::Stalled, 100);
	stalled.seeds = Some(0);
	let (world, fake) = world_and_apps(vec![stuck], vec![stalled]);
	let rig = Rig::enabled("replace", Mode::Auto, Arc::clone(&fake)).await?;
	let router = desk(&rig, world);
	let agent = token("tok3", &[Scope::Read, Scope::ActA1]);

	let (refused, _) = post(
		&router,
		"/proposals/replace-download",
		&agent,
		&json!({ "app": SONARR, "row": 7 }),
	)
	.await?;
	let (asked, body) = post(
		&router,
		"/proposals/replace-download",
		&token("tok3", &[Scope::Read, Scope::ActA1, Scope::ActA2]),
		&json!({ "app": SONARR, "row": 7, "ask": true }),
	)
	.await?;
	let decision = body["outcomes"][0]["decisionId"]
		.as_str()
		.unwrap_or_default()
		.to_owned();
	// The agent that prepared the decision may not answer it
	let own_answer = rig
		.kernel
		.answer(
			&decision,
			Answer {
				choice: APPROVE.to_owned(),
				remember: None,
				confirmed: false,
				via: Via::Api,
			},
			Actor::token("tok3", "helper"),
		)
		.await;

	assert_eq!(refused, StatusCode::FORBIDDEN);
	assert_eq!(asked, StatusCode::OK);
	assert_eq!(body["outcomes"][0]["result"], "needs_decision");
	assert!(matches!(
		own_answer,
		Err(octarr_core::actions::ActionError::Forbidden(..))
	));
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn a_replacement_of_a_download_still_bringing_a_wanted_episode_is_refused() -> TestResult {
	let wanted = row(8, "dd08", Some(Cause::StalledTransfer));
	let (world, fake) = world_and_apps(
		vec![wanted],
		vec![transfer("dd08", TransferState::Downloading, 600)],
	);
	let rig = Rig::enabled("replace-wanted", Mode::Auto, Arc::clone(&fake)).await?;
	let router = desk(&rig, world);

	let (status, body) = post(
		&router,
		"/proposals/replace-download",
		&token("tok4", &[Scope::Read, Scope::ActA1, Scope::ActA2]),
		&json!({ "app": SONARR, "row": 8 }),
	)
	.await?;

	assert_eq!(status, StatusCode::OK);
	assert_eq!(body["items"].as_array().map(Vec::len), Some(0));
	assert_eq!(
		body["left"][0]["reason"],
		"It still brings an episode the library wants."
	);
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn a_clean_up_longer_than_a_list_may_be_is_refused_whole() -> TestResult {
	let (world, fake) = cluttered(51);
	let rig = Rig::enabled("too-long", Mode::Auto, Arc::clone(&fake)).await?;
	let router = desk(&rig, world);

	let (status, _) = post(
		&router,
		"/proposals/clean-up",
		&token("tok5", &[Scope::Read, Scope::ActA1, Scope::ActA2]),
		&json!({ "app": SONARR, "kind": "redundant" }),
	)
	.await?;

	assert_ne!(status, StatusCode::OK);
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn a_clean_up_naming_too_much_of_what_the_clients_hold_is_refused_by_the_share_guard()
-> TestResult {
	let (world, fake) = cluttered(5);
	// Five of twenty transfers is more than a list may name
	fake.change(|apps| apps.tracked = 20);
	let rig = Rig::enabled("blast", Mode::Auto, Arc::clone(&fake)).await?;
	let router = desk(&rig, world);

	let (status, body) = post(
		&router,
		"/proposals/clean-up",
		&token("tok6", &[Scope::Read, Scope::ActA1, Scope::ActA2]),
		&json!({ "app": SONARR, "kind": "redundant" }),
	)
	.await?;

	assert_eq!(status, StatusCode::CONFLICT);
	assert_eq!(body["code"], "library_blast_radius");
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn a_clean_up_preview_is_held_to_the_limits_of_a_list_too() -> TestResult {
	let (long, fake) = cluttered(51);
	let rig = Rig::enabled("preview-limits", Mode::Auto, Arc::clone(&fake)).await?;
	let reader = token("tok8", &[Scope::Read]);
	let request = json!({ "app": SONARR, "kind": "redundant", "preview": true });

	let (too_long, _) = post(&desk(&rig, long), "/proposals/clean-up", &reader, &request).await?;
	let (share, _) = cluttered(5);
	fake.change(|apps| apps.tracked = 20);
	let (too_much, body) =
		post(&desk(&rig, share), "/proposals/clean-up", &reader, &request).await?;

	assert_eq!(too_long, StatusCode::BAD_REQUEST);
	assert_eq!(too_much, StatusCode::CONFLICT);
	assert_eq!(body["code"], "library_blast_radius");
	// Checked, not told: a preview writes no row and asks the owner nothing
	assert_eq!(rig.ledger().await?.len(), 0);
	assert_eq!(rig.kernel.decisions().await?.open.len(), 0);
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[test]
fn a_clean_up_leaves_out_a_download_still_bringing_a_wanted_episode_whatever_its_cause()
-> TestResult {
	let mut fake_payload = row(1, "dc01", Some(Cause::FakePayload));
	fake_payload.has_file = false;
	let mut no_metadata = row(2, "dc02", Some(Cause::NoMetadata));
	no_metadata.has_file = false;
	let (world, _) = world_and_apps(
		vec![fake_payload, no_metadata],
		vec![
			transfer("dc01", TransferState::Downloading, 300),
			transfer("dc02", TransferState::Metadata, 0),
		],
	);
	let request = |kind: &str| -> Result<proposals::CleanUp, serde_json::Error> {
		serde_json::from_value(json!({ "app": SONARR, "kind": kind }))
	};

	let (fake_steps, fake_left) = proposals::clean_up(&world, &request("fake")?);
	let (metadata_steps, metadata_left) = proposals::clean_up(&world, &request("no_metadata")?);

	assert_eq!(fake_steps.len() + metadata_steps.len(), 0);
	assert_eq!(fake_left.len(), 1);
	assert_eq!(metadata_left.len(), 1);
	Ok(())
}

#[tokio::test]
async fn an_agent_clean_up_of_a_payload_wanted_again_since_the_last_pass_is_refused_at_dispatch()
-> TestResult {
	// At the last pass the episode had a file and the torrent sat paused
	let mut fake_payload = row(1, "df01", Some(Cause::FakePayload));
	fake_payload.has_file = true;
	let (world, fake) = world_and_apps(
		vec![fake_payload],
		vec![transfer("df01", TransferState::Paused, 300)],
	);
	// Since then the episode is wanted again and the torrent brings it
	fake.change(|apps| {
		for row in apps.rows.values_mut().flatten() {
			row.has_file = false;
		}
		for transfer in apps.transfers.values_mut() {
			transfer.state = TransferState::Downloading;
		}
	});
	let rig = Rig::enabled("payload-wanted", Mode::Auto, Arc::clone(&fake)).await?;
	let router = desk(&rig, world);

	let (status, body) = post(
		&router,
		"/proposals/clean-up",
		&token("tok11", &[Scope::Read, Scope::ActA1, Scope::ActA2]),
		&json!({ "app": SONARR, "kind": "fake" }),
	)
	.await?;

	assert_eq!(status, StatusCode::OK);
	assert_eq!(body["items"].as_array().map(Vec::len), Some(1));
	assert_ne!(body["outcomes"][0]["result"], "succeeded");
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn an_agent_purge_waits_while_another_arr_s_row_still_needs_the_download() -> TestResult {
	// The row named has its file; another arr's row on the same download has none yet
	let mut named = row(1, "dg01", Some(Cause::FakePayload));
	named.has_file = true;
	let (world, fake) = world_and_apps(
		vec![named],
		vec![transfer("dg01", TransferState::Downloading, 300)],
	);
	fake.change(|apps| {
		apps.rows.insert(
			"uhd".to_owned(),
			vec![RowFacts {
				id: 7,
				download_id: Some("DG01".to_owned()),
				episode_id: Some(77),
				series_id: Some(5),
				has_file: false,
				..RowFacts::default()
			}],
		);
	});
	let rig = Rig::enabled("served-twice", Mode::Auto, Arc::clone(&fake)).await?;
	let router = desk(&rig, world);

	let (status, body) = post(
		&router,
		"/proposals/clean-up",
		&token("tok12", &[Scope::Read, Scope::ActA1, Scope::ActA2]),
		&json!({ "app": SONARR, "kind": "fake" }),
	)
	.await?;

	assert_eq!(status, StatusCode::OK);
	assert_eq!(body["items"].as_array().map(Vec::len), Some(1));
	assert_ne!(body["outcomes"][0]["result"], "succeeded");
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn a_request_for_everything_is_not_one_this_takes() -> TestResult {
	let (world, fake) = cluttered(1);
	let rig = Rig::enabled("wildcard", Mode::Auto, Arc::clone(&fake)).await?;
	let router = desk(&rig, world);

	let (status, _) = post(
		&router,
		"/proposals/clean-up",
		&token("tok7", &[Scope::Read, Scope::ActA1, Scope::ActA2]),
		&json!({ "app": "*", "kind": "redundant", "all": true }),
	)
	.await?;

	assert_eq!(status, StatusCode::BAD_REQUEST);
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn fill_this_season_becomes_one_grab_per_release_the_search_found() -> TestResult {
	let mut items = Vec::new();
	for number in 1..=2 {
		items.push(crate::playbooks::repair::world::ItemView {
			app: SONARR.to_owned(),
			key: crate::state::ItemKey::Episode {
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
			due_at: Some(NOW - 300 * HOUR_MS),
			cause: None,
		});
	}
	let singles: Vec<Release> = vec![
		serde_json::from_value(octarr_mocks::sonarr::release(
			"one",
			1,
			"Example Show S01E01",
			Some(1),
			&[1],
		))?,
		serde_json::from_value(octarr_mocks::sonarr::release(
			"two",
			1,
			"Example Show S01E02",
			Some(1),
			&[2],
		))?,
	];
	let fake = Fake::with(move |apps| apps.releases = singles);
	let rig = Rig::enabled("fill", Mode::Auto, Arc::clone(&fake)).await?;
	let world = World {
		now: NOW,
		items,
		..World::default()
	};
	let router = desk(&rig, world);
	let agent = token("tok8", &[Scope::Read, Scope::ActA1]);
	let request = json!({ "app": SONARR, "seriesId": 5, "season": 1 });

	let (_, preview) = post(&router, "/proposals/fill-season", &agent, &{
		let mut preview = request.clone();
		preview["preview"] = true.into();
		preview
	})
	.await?;
	let written_by_preview = fake.writes().len();
	let (status, body) = post(&router, "/proposals/fill-season", &agent, &request).await?;

	assert_eq!(preview["items"].as_array().map(Vec::len), Some(2));
	assert_eq!(written_by_preview, 0);
	assert_eq!(status, StatusCode::OK);
	assert_eq!(body["outcomes"].as_array().map(Vec::len), Some(2));
	assert_eq!(fake.writes().len(), 2);
	assert!(
		fake.writes()
			.iter()
			.all(|write| write.starts_with(arr::GRAB))
	);
	Ok(())
}

#[tokio::test]
async fn an_a1_agent_removes_nothing_on_any_route() -> TestResult {
	let (world, fake) = cluttered(2);
	let rig = Rig::enabled("a1-removes", Mode::Auto, Arc::clone(&fake)).await?;
	let router = desk(&rig, world);
	let agent = token("tok9", &[Scope::Read, Scope::ActA1]);

	let (cleaned, cleaned_body) = post(
		&router,
		"/proposals/clean-up",
		&agent,
		&json!({ "app": SONARR, "kind": "redundant" }),
	)
	.await?;
	let (replaced, replaced_body) = post(
		&router,
		"/proposals/replace-download",
		&agent,
		&json!({ "app": SONARR, "row": 1 }),
	)
	.await?;
	// Past the route, through the kernel as the generic action route reaches it: it waits
	let direct = rig
		.actions
		.propose_as(
			octarr_core::actions::Proposal::new(
				catalogue::REDUNDANT.name,
				queue_row_target(1),
				"Direct",
			)
			.params(json!({ "app": SONARR, "row": 1, "downloadId": "DA01", "seriesId": 5 })),
			Actor::token("tok9", "helper"),
			octarr_core::actions::Authority::of(&octarr_core::auth::Principal::Token(
				agent.clone(),
			)),
		)
		.await?;

	assert_eq!(cleaned, StatusCode::FORBIDDEN);
	assert_eq!(cleaned_body["scope"], "act:a2");
	assert_eq!(replaced, StatusCode::FORBIDDEN);
	assert_eq!(replaced_body["scope"], "act:a2");
	assert_eq!(direct.result, OutcomeKind::NeedsDecision);
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn an_a1_agent_may_not_even_ask_the_owner_for_a_removal() -> TestResult {
	let (world, fake) = cluttered(2);
	let rig = Rig::enabled("a1-asks", Mode::Auto, Arc::clone(&fake)).await?;
	let router = desk(&rig, world);
	let agent = token("tok10", &[Scope::Read, Scope::ActA1]);

	let (cleaned, cleaned_body) = post(
		&router,
		"/proposals/clean-up",
		&agent,
		&json!({ "app": SONARR, "kind": "redundant", "ask": true }),
	)
	.await?;
	let (replaced, replaced_body) = post(
		&router,
		"/proposals/replace-download",
		&agent,
		&json!({ "app": SONARR, "row": 1, "ask": true }),
	)
	.await?;
	let (previewed, _) = post(
		&router,
		"/proposals/clean-up",
		&agent,
		&json!({ "app": SONARR, "kind": "redundant", "preview": true, "ask": true }),
	)
	.await?;

	assert_eq!(cleaned, StatusCode::FORBIDDEN);
	assert_eq!(cleaned_body["scope"], "act:a2");
	assert_eq!(replaced, StatusCode::FORBIDDEN);
	assert_eq!(replaced_body["scope"], "act:a2");
	// A preview stays a read
	assert_eq!(previewed, StatusCode::OK);
	assert_eq!(rig.ledger().await?.len(), 0);
	assert_eq!(rig.kernel.decisions().await?.open.len(), 0);
	assert_eq!(fake.writes().len(), 0);
	Ok(())
}
