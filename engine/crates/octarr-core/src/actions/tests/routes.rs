//! The routes' scopes: what a token, a viewer and an admin may each ask the kernel for. The gate
//! is not in front here: each request carries the principal the gate would have found.

use axum::body::Body;
use http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tower::ServiceExt as _;

use super::{Rig, SERVICE, session, token};
use crate::actions::{ActionError, Actor, Authority, OutcomeKind, ServiceActions, routes};
use crate::auth::{Role, Scope, Session, TokenGrant};
use crate::db::testing::ok;

/// Who a request is from.
enum Who {
	Nobody,
	Session(Session),
	Token(TokenGrant),
}

async fn call(
	rig: &Rig,
	method: &str,
	path: &str,
	who: &Who,
	body: Option<Value>,
) -> (StatusCode, Value) {
	let mut request = Request::builder().method(method).uri(path);

	match who {
		Who::Nobody => {}
		Who::Session(session) => request = request.extension(session.clone()),
		Who::Token(grant) => request = request.extension(grant.clone()),
	}

	let request =
		ok(request.body(body.map_or_else(Body::empty, |body| Body::from(body.to_string()))));
	let response = ok(routes(rig.kernel.clone()).oneshot(request).await);
	let status = response.status();
	let bytes = ok(response.into_body().collect().await).to_bytes();

	(
		status,
		serde_json::from_slice(&bytes).unwrap_or(Value::Null),
	)
}

fn items(playbook: &str, ids: &[&str]) -> Value {
	json!({
		"service": SERVICE,
		"items": ids.iter().map(|id| json!({
			"playbook": playbook,
			"target": { "kind": "download", "id": id },
			"description": format!("{playbook} {id}"),
		})).collect::<Vec<_>>(),
	})
}

#[tokio::test]
async fn an_a1_token_proposes_a1_and_is_refused_a2() {
	let rig = Rig::new().await;
	let agent = Who::Token(token(&[Scope::Read, Scope::ActA1]));

	let (a1, a1_body) = call(
		&rig,
		"POST",
		"/api/v1/core/actions",
		&agent,
		Some(items("fix", &["a"])),
	)
	.await;
	let (a2, a2_body) = call(
		&rig,
		"POST",
		"/api/v1/core/actions",
		&agent,
		Some(items("remove", &["a"])),
	)
	.await;
	// One A2 item in the list refuses the whole list, before anything is proposed
	let (mixed, _) = call(
		&rig,
		"POST",
		"/api/v1/core/actions",
		&agent,
		Some(json!({
			"service": SERVICE,
			"items": [
				{ "playbook": "fix", "target": { "kind": "download", "id": "b" }, "description": "fix" },
				{ "playbook": "remove", "target": { "kind": "download", "id": "b" }, "description": "remove" },
			],
		})),
	)
	.await;

	assert_eq!(a1, StatusCode::OK);
	assert_eq!(a1_body["outcomes"][0]["result"], "succeeded");
	assert_eq!(a2, StatusCode::FORBIDDEN);
	assert_eq!(a2_body["code"], "missing_scope");
	assert_eq!(a2_body["scope"], "act:a2");
	assert_eq!(mixed, StatusCode::FORBIDDEN);
	assert_eq!(rig.app.executed(), 1);
}

#[tokio::test]
async fn an_a2_token_runs_a2_and_its_id_is_in_the_ledger() {
	let rig = Rig::new().await;
	let grant = token(&[Scope::Read, Scope::ActA1, Scope::ActA2]);
	let id = grant.id.clone();

	let (status, body) = call(
		&rig,
		"POST",
		"/api/v1/core/actions",
		&Who::Token(grant),
		Some(items("tidy", &["a"])),
	)
	.await;
	let action = body["outcomes"][0]["actionId"]
		.as_str()
		.unwrap_or_default()
		.to_owned();
	let (_, row) = call(
		&rig,
		"GET",
		&format!("/api/v1/core/actions/{action}"),
		&Who::Token(token(&[Scope::Read])),
		None,
	)
	.await;

	assert_eq!(status, StatusCode::OK);
	assert_eq!(body["outcomes"][0]["result"], "succeeded");
	assert_eq!(row["actor"]["kind"], "token");
	assert_eq!(row["actor"]["id"], json!(id));
	assert!(
		row["actor"]["principal"]
			.as_str()
			.is_some_and(|principal| principal.starts_with("agent:"))
	);
}

#[tokio::test]
async fn a_token_prepares_an_a3_decision_and_cannot_approve_it() {
	let rig = Rig::new().await;
	let grant = token(&[Scope::Read, Scope::ActA1, Scope::Approve]);
	let agent = Who::Token(grant);

	let (_, proposed) = call(
		&rig,
		"POST",
		"/api/v1/core/actions",
		&agent,
		Some(items("ask", &["a"])),
	)
	.await;
	let decision = proposed["outcomes"][0]["decisionId"]
		.as_str()
		.unwrap_or_default()
		.to_owned();
	let path = format!("/api/v1/core/decisions/{decision}/answer");
	let (own, own_body) = call(
		&rig,
		"POST",
		&path,
		&agent,
		Some(json!({ "choice": "approve" })),
	)
	.await;
	let (unscoped, unscoped_body) = call(
		&rig,
		"POST",
		&path,
		&Who::Token(token(&[Scope::Read, Scope::ActA1])),
		Some(json!({ "choice": "approve" })),
	)
	.await;
	let (viewer, _) = call(
		&rig,
		"POST",
		&path,
		&Who::Session(session(Role::Viewer)),
		Some(json!({ "choice": "approve" })),
	)
	.await;
	let (answered, approved) = call(
		&rig,
		"POST",
		&path,
		&Who::Token(token(&[Scope::Read, Scope::ActA1, Scope::Approve])),
		Some(json!({ "choice": "approve" })),
	)
	.await;

	assert_eq!(proposed["outcomes"][0]["result"], "needs_decision");
	assert_eq!(own, StatusCode::FORBIDDEN);
	assert_eq!(own_body["code"], "proposer_cannot_answer");
	assert_eq!(unscoped, StatusCode::FORBIDDEN);
	assert_eq!(unscoped_body["scope"], "approve");
	assert_eq!(viewer, StatusCode::FORBIDDEN);
	assert_eq!(answered, StatusCode::OK);
	assert_eq!(approved["decision"]["answeredVia"], "api");
	assert_eq!(approved["outcome"]["result"], "succeeded");
}

#[tokio::test]
async fn a_pattern_is_422_and_an_unknown_playbook_404() {
	let rig = Rig::new().await;
	let agent = Who::Token(token(&[Scope::Read, Scope::ActA1, Scope::ActA2]));

	let (pattern, body) = call(
		&rig,
		"POST",
		"/api/v1/core/actions",
		&agent,
		Some(items("remove", &["*"])),
	)
	.await;
	let (all, _) = call(
		&rig,
		"POST",
		"/api/v1/core/actions",
		&agent,
		Some(items("remove", &["all"])),
	)
	.await;
	let (unknown, _) = call(
		&rig,
		"POST",
		"/api/v1/core/actions",
		&agent,
		Some(items("nuke", &["a"])),
	)
	.await;
	let (malformed, _) = call(
		&rig,
		"POST",
		"/api/v1/core/actions",
		&agent,
		Some(json!({ "service": SERVICE, "pattern": "S01*" })),
	)
	.await;

	assert_eq!(pattern, StatusCode::UNPROCESSABLE_ENTITY);
	assert_eq!(body["code"], "not_concrete");
	assert_eq!(all, StatusCode::UNPROCESSABLE_ENTITY);
	assert_eq!(unknown, StatusCode::NOT_FOUND);
	assert_eq!(malformed, StatusCode::BAD_REQUEST);
	assert_eq!(rig.count("SELECT count(*) FROM action_ledger").await, 0);
}

#[tokio::test]
async fn only_an_admin_session_switches_modes_and_safe_mode() {
	let rig = Rig::new().await;
	let engage = json!({ "op": "engage_safe_mode", "reason": "disk check" });

	let (by_token, _) = call(
		&rig,
		"POST",
		"/api/v1/core/actions/mode",
		&Who::Token(token(&[
			Scope::Read,
			Scope::ActA1,
			Scope::ActA2,
			Scope::Approve,
		])),
		Some(engage.clone()),
	)
	.await;
	let (by_viewer, _) = call(
		&rig,
		"POST",
		"/api/v1/core/actions/mode",
		&Who::Session(session(Role::Viewer)),
		Some(engage.clone()),
	)
	.await;
	let (by_nobody, _) = call(
		&rig,
		"POST",
		"/api/v1/core/actions/mode",
		&Who::Nobody,
		Some(engage.clone()),
	)
	.await;
	let admin = Who::Session(session(Role::Admin));
	let (engaged, settings) = call(
		&rig,
		"POST",
		"/internal/core/actions/mode",
		&admin,
		Some(engage),
	)
	.await;
	let (observed, observing) = call(
		&rig,
		"POST",
		"/api/v1/core/actions/mode",
		&admin,
		Some(json!({ "op": "set_mode", "mode": "observe" })),
	)
	.await;
	let (playbook, per_playbook) = call(
		&rig,
		"POST",
		"/api/v1/core/actions/mode",
		&admin,
		Some(
			json!({ "op": "set_playbook_mode", "service": SERVICE, "playbook": "remove", "mode": "off" }),
		),
	)
	.await;
	let (cleared, clear) = call(
		&rig,
		"POST",
		"/api/v1/core/actions/mode",
		&admin,
		Some(json!({ "op": "clear_safe_mode" })),
	)
	.await;

	assert_eq!(by_token, StatusCode::FORBIDDEN);
	assert_eq!(by_viewer, StatusCode::FORBIDDEN);
	assert_eq!(by_nobody, StatusCode::UNAUTHORIZED);
	assert_eq!(engaged, StatusCode::OK);
	assert_eq!(settings["safeMode"]["engaged"], true);
	assert_eq!(observed, StatusCode::OK);
	assert_eq!(observing["mode"], "observe");
	assert_eq!(playbook, StatusCode::OK);
	assert!(
		per_playbook["playbooks"]
			.as_array()
			.is_some_and(|playbooks| playbooks
				.iter()
				.any(|entry| entry["playbook"] == "remove" && entry["mode"] == "off"))
	);
	assert_eq!(cleared, StatusCode::OK);
	assert_eq!(clear["safeMode"]["engaged"], false);
}

#[tokio::test]
async fn an_undo_takes_the_scope_of_its_class() {
	let rig = Rig::new().await;
	let removal = rig.propose("tidy", "a").await;
	let fix = rig.propose("fix", "a").await;
	let a1 = Who::Token(token(&[Scope::Read, Scope::ActA1]));

	let (refused, body) = call(
		&rig,
		"POST",
		&format!(
			"/api/v1/core/actions/{}/undo",
			removal.action_id.unwrap_or_default()
		),
		&a1,
		None,
	)
	.await;
	let (undone, outcome) = call(
		&rig,
		"POST",
		&format!(
			"/api/v1/core/actions/{}/undo",
			fix.action_id.unwrap_or_default()
		),
		&a1,
		None,
	)
	.await;
	let (missing, _) = call(&rig, "POST", "/api/v1/core/actions/nope/undo", &a1, None).await;

	assert_eq!(refused, StatusCode::FORBIDDEN);
	assert_eq!(body["scope"], "act:a2");
	assert_eq!(undone, StatusCode::OK);
	assert_eq!(outcome["result"], "succeeded");
	assert_eq!(missing, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_ledger_lists_by_service_class_and_status() {
	let rig = Rig::new().await;
	rig.propose("fix", "a").await;
	rig.propose("tidy", "a").await;
	ok(rig
		.kernel
		.set_playbook_mode(
			SERVICE,
			Some("fix"),
			Some(crate::actions::PlaybookMode::Off),
			&crate::actions::Actor::user("owner"),
		)
		.await);
	rig.propose("fix", "b").await;
	let reader = Who::Token(token(&[Scope::Read]));

	let (_, all) = call(&rig, "GET", "/api/v1/core/actions", &reader, None).await;
	let (_, a2) = call(&rig, "GET", "/api/v1/core/actions?class=a2", &reader, None).await;
	let (_, blocked) = call(
		&rig,
		"GET",
		"/api/v1/core/actions?status=blocked&service=fake",
		&reader,
		None,
	)
	.await;
	let (bad, _) = call(&rig, "GET", "/api/v1/core/actions?class=a9", &reader, None).await;
	let (signed_out, _) = call(&rig, "GET", "/api/v1/core/actions", &Who::Nobody, None).await;

	assert_eq!(all["actions"].as_array().map(Vec::len), Some(3));
	assert_eq!(all["settings"]["mode"], "auto");
	assert_eq!(a2["actions"].as_array().map(Vec::len), Some(1));
	assert_eq!(blocked["actions"][0]["guardReason"], "off");
	assert_eq!(bad, StatusCode::BAD_REQUEST);
	assert_eq!(signed_out, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_one_tap_answer_is_a_signed_in_persons() {
	let rig = Rig::new().await;
	let (_, proposed) = call(
		&rig,
		"POST",
		"/api/v1/core/actions",
		&Who::Token(token(&[Scope::Read, Scope::ActA1])),
		Some(json!({
			"service": SERVICE,
			"items": [{
				"playbook": "fix",
				"target": { "kind": "download", "id": "a" },
				"description": "fix a",
				"ask": true,
			}],
		})),
	)
	.await;
	let decision = proposed["outcomes"][0]["decisionId"]
		.as_str()
		.unwrap_or_default()
		.to_owned();
	// The proposer is handed no link: only the outbox, an admin's, holds them
	let (_, outbox) = call(
		&rig,
		"GET",
		"/api/v1/core/decisions/notifications",
		&Who::Session(session(Role::Admin)),
		None,
	)
	.await;
	let path = outbox["notifications"]
		.as_array()
		.into_iter()
		.flatten()
		.find(|notification| notification["decisionId"] == json!(decision))
		.and_then(|notification| notification["links"][0]["path"].as_str())
		.unwrap_or_default()
		.to_owned();
	let token_text = path
		.trim_start_matches("/decisions/one-tap?token=")
		.to_owned();
	let api = format!("/api/v1/core/decisions/one-tap?token={token_text}");

	let (by_token, _) = call(
		&rig,
		"GET",
		&api,
		&Who::Token(token(&[Scope::Read, Scope::ActA1, Scope::Approve])),
		None,
	)
	.await;
	let person = Who::Session(session(Role::Admin));
	let (peeked, peek) = call(&rig, "GET", &api, &person, None).await;
	let (by_viewer, _) = call(
		&rig,
		"POST",
		"/internal/core/decisions/one-tap",
		&Who::Session(session(Role::Viewer)),
		Some(json!({ "token": token_text })),
	)
	.await;
	let (answered, answer) = call(
		&rig,
		"POST",
		"/internal/core/decisions/one-tap",
		&person,
		Some(json!({ "token": token_text })),
	)
	.await;
	let (again, _) = call(
		&rig,
		"POST",
		"/api/v1/core/decisions/one-tap",
		&person,
		Some(json!({ "token": token_text })),
	)
	.await;

	assert!(proposed["outcomes"][0].get("oneTap").is_none());
	assert!(path.starts_with("/decisions/one-tap?token=v1."));
	assert_eq!(by_token, StatusCode::UNAUTHORIZED);
	assert_eq!(peeked, StatusCode::OK);
	assert_eq!(peek["choice"]["id"], "approve");
	assert_eq!(by_viewer, StatusCode::FORBIDDEN);
	assert_eq!(answered, StatusCode::OK);
	assert_eq!(answer["decision"]["answeredVia"], "one_tap");
	assert_eq!(again, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_proposal_that_names_its_own_preview_or_rule_scope_is_refused() {
	let rig = Rig::new().await;
	let admin = Who::Session(session(Role::Admin));

	let (previewed, _) = call(
		&rig,
		"POST",
		"/api/v1/core/actions",
		&admin,
		Some(json!({
			"service": SERVICE,
			"items": [{
				"playbook": "replace",
				"target": { "kind": "download", "id": "a" },
				"description": "replace a",
				"preview": { "replaces": [], "verified": true },
			}],
		})),
	)
	.await;
	let (scoped, _) = call(
		&rig,
		"POST",
		"/api/v1/core/actions",
		&admin,
		Some(json!({
			"service": SERVICE,
			"items": [{
				"playbook": "fix",
				"target": { "kind": "download", "id": "a" },
				"description": "fix a",
				"scope": { "kind": "series", "id": "everything" },
			}],
		})),
	)
	.await;

	assert_eq!(previewed, StatusCode::BAD_REQUEST);
	assert_eq!(scoped, StatusCode::BAD_REQUEST);
	assert_eq!(rig.count("SELECT count(*) FROM action_ledger").await, 0);
}

#[tokio::test]
async fn an_a1_token_asking_about_an_a2_prepares_a_decision_even_under_an_always_rule() {
	let rig = Rig::new().await;
	let owner = crate::actions::Actor::user("owner");
	ok(rig
		.kernel
		.set_mode(crate::actions::Mode::Assist, &owner)
		.await);
	let first = rig.propose("tidy", "a").await;
	ok(rig
		.kernel
		.answer(
			first.decision_id.as_deref().unwrap_or_default(),
			crate::actions::Answer {
				choice: crate::actions::APPROVE.to_owned(),
				remember: Some(crate::actions::Policy::Always),
				confirmed: false,
				via: crate::actions::Via::Page,
			},
			owner,
		)
		.await);
	ok(rig
		.kernel
		.set_mode(
			crate::actions::Mode::Auto,
			&crate::actions::Actor::user("owner"),
		)
		.await);

	let (status, body) = call(
		&rig,
		"POST",
		"/api/v1/core/actions",
		&Who::Token(token(&[Scope::Read, Scope::ActA1])),
		Some(json!({
			"service": SERVICE,
			"items": [{
				"playbook": "tidy",
				"target": { "kind": "download", "id": "a" },
				"description": "tidy a",
				"ask": true,
			}],
		})),
	)
	.await;

	assert_eq!(status, StatusCode::OK);
	assert_eq!(body["outcomes"][0]["result"], "needs_decision");
	assert_eq!(rig.app.executed(), 1);
}

#[tokio::test]
async fn a_rule_is_made_only_from_a_session_and_never_by_token() {
	let rig = Rig::new().await;
	let outcome = rig.propose("ask", "a").await;
	let id = outcome.decision_id.clone().unwrap_or_default();

	let (by_token, body) = call(
		&rig,
		"POST",
		&format!("/api/v1/core/decisions/{id}/answer"),
		&Who::Token(token(&[Scope::Read, Scope::Approve])),
		Some(json!({ "choice": "deny", "remember": "never" })),
	)
	.await;
	let (by_admin, _) = call(
		&rig,
		"POST",
		&format!("/internal/core/decisions/{id}/answer"),
		&Who::Session(session(Role::Admin)),
		Some(json!({ "choice": "deny", "remember": "never" })),
	)
	.await;

	assert_eq!(by_token, StatusCode::FORBIDDEN);
	assert_eq!(body["code"], "owner_only");
	assert_eq!(by_admin, StatusCode::OK);
	assert_eq!(rig.count("SELECT count(*) FROM action_rules").await, 1);
}

#[tokio::test]
async fn the_outbox_with_its_links_is_an_admins_signed_in() {
	let rig = Rig::new().await;
	rig.propose("ask", "a").await;

	let (by_token, _) = call(
		&rig,
		"GET",
		"/api/v1/core/decisions/notifications",
		&Who::Token(token(&[Scope::Read, Scope::ActA1, Scope::Approve])),
		None,
	)
	.await;
	let (by_viewer, _) = call(
		&rig,
		"GET",
		"/api/v1/core/decisions/notifications",
		&Who::Session(session(Role::Viewer)),
		None,
	)
	.await;
	let (by_admin, outbox) = call(
		&rig,
		"GET",
		"/api/v1/core/decisions/notifications",
		&Who::Session(session(Role::Admin)),
		None,
	)
	.await;

	assert_eq!(by_token, StatusCode::FORBIDDEN);
	assert_eq!(by_viewer, StatusCode::FORBIDDEN);
	assert_eq!(by_admin, StatusCode::OK);
	assert_eq!(outbox["notifications"][0]["kind"], "created");
}

#[tokio::test]
async fn an_approve_token_confirming_a_destructive_answer_is_refused() {
	let rig = Rig::new().await;
	let outcome = ok(rig
		.kernel
		.propose(
			SERVICE,
			super::proposal("remove", "a").ask(crate::actions::DecisionDraft::default()),
			crate::actions::Actor::playbook(),
		)
		.await);
	let id = outcome.decision_id.clone().unwrap_or_default();
	let confirmed = || Some(json!({ "choice": "approve", "confirmed": true }));

	let (by_token, body) = call(
		&rig,
		"POST",
		&format!("/api/v1/core/decisions/{id}/answer"),
		&Who::Token(token(&[Scope::Read, Scope::Approve])),
		confirmed(),
	)
	.await;
	let (by_admin_over_the_api, api_body) = call(
		&rig,
		"POST",
		&format!("/api/v1/core/decisions/{id}/answer"),
		&Who::Session(session(Role::Admin)),
		confirmed(),
	)
	.await;
	let (token_on_the_page, _) = call(
		&rig,
		"POST",
		&format!("/internal/core/decisions/{id}/answer"),
		&Who::Token(token(&[Scope::Read, Scope::Approve])),
		confirmed(),
	)
	.await;
	let (on_the_page, page_body) = call(
		&rig,
		"POST",
		&format!("/internal/core/decisions/{id}/answer"),
		&Who::Session(session(Role::Admin)),
		confirmed(),
	)
	.await;

	assert_eq!(by_token, StatusCode::FORBIDDEN);
	assert_eq!(body["code"], "page_only");
	assert_eq!(by_admin_over_the_api, StatusCode::FORBIDDEN);
	assert_eq!(api_body["code"], "page_only");
	assert_eq!(token_on_the_page, StatusCode::FORBIDDEN);
	assert_eq!(on_the_page, StatusCode::OK);
	assert_eq!(page_body["outcome"]["result"], "succeeded");
	assert_eq!(rig.app.executed(), 1);
}

#[tokio::test]
async fn only_an_admin_session_takes_a_rule_away_and_the_target_follows_policy_again() {
	let rig = Rig::new().await;
	let first = rig.propose("ask", "a").await;
	let decision = first.decision_id.clone().unwrap_or_default();
	call(
		&rig,
		"POST",
		&format!("/internal/core/decisions/{decision}/answer"),
		&Who::Session(session(Role::Admin)),
		Some(json!({ "choice": "deny", "remember": "never" })),
	)
	.await;
	let (_, settings) = call(
		&rig,
		"GET",
		"/api/v1/core/actions/mode",
		&Who::Token(token(&[Scope::Read])),
		None,
	)
	.await;
	let rule = settings["rules"][0]["id"]
		.as_str()
		.unwrap_or_default()
		.to_owned();
	let never = rig.propose("ask", "a").await;
	let remove = || Some(json!({ "op": "remove_rule", "id": rule }));

	let (by_token, _) = call(
		&rig,
		"POST",
		"/api/v1/core/actions/mode",
		&Who::Token(token(&[Scope::Read, Scope::ActA2, Scope::Approve])),
		remove(),
	)
	.await;
	let (by_viewer, _) = call(
		&rig,
		"POST",
		"/internal/core/actions/mode",
		&Who::Session(session(Role::Viewer)),
		remove(),
	)
	.await;
	let (by_admin, after) = call(
		&rig,
		"POST",
		"/internal/core/actions/mode",
		&Who::Session(session(Role::Admin)),
		remove(),
	)
	.await;
	let (again, _) = call(
		&rig,
		"POST",
		"/internal/core/actions/mode",
		&Who::Session(session(Role::Admin)),
		remove(),
	)
	.await;
	let asked = rig.propose("ask", "a").await;

	assert_eq!(settings["rules"][0]["policy"], "never");
	assert_eq!(never.guard.as_deref(), Some("never_rule"));
	assert_eq!(by_token, StatusCode::FORBIDDEN);
	assert_eq!(by_viewer, StatusCode::FORBIDDEN);
	assert_eq!(by_admin, StatusCode::OK);
	assert_eq!(after["rules"], json!([]));
	assert_eq!(again, StatusCode::NOT_FOUND);
	// With the rule gone, the target is asked about again like any other
	assert_eq!(asked.result, crate::actions::OutcomeKind::NeedsDecision);
}

#[tokio::test]
async fn an_undo_that_destroys_something_is_taken_only_on_the_page_and_confirmed() {
	let rig = Rig::new().await;
	let outcome = ok(rig
		.kernel
		.propose(
			SERVICE,
			super::proposal("remove", "a").ask(crate::actions::DecisionDraft::default()),
			crate::actions::Actor::playbook(),
		)
		.await);
	let decision = outcome.decision_id.clone().unwrap_or_default();
	let admin = || Who::Session(session(Role::Admin));
	let (_, ran) = call(
		&rig,
		"POST",
		&format!("/internal/core/decisions/{decision}/answer"),
		&admin(),
		Some(json!({ "choice": "approve", "confirmed": true })),
	)
	.await;
	let id = ran["outcome"]["actionId"]
		.as_str()
		.unwrap_or_default()
		.to_owned();
	let undo = |at: &str| format!("/{at}/core/actions/{id}/undo");

	let (_, listed) = call(
		&rig,
		"GET",
		&format!("/api/v1/core/actions/{id}"),
		&admin(),
		None,
	)
	.await;
	let (by_token, token_body) = call(
		&rig,
		"POST",
		&undo("api/v1"),
		&Who::Token(token(&[Scope::Read, Scope::ActA1, Scope::ActA2])),
		Some(json!({ "confirmed": true })),
	)
	.await;
	let (by_admin_over_the_api, api_body) = call(
		&rig,
		"POST",
		&undo("api/v1"),
		&admin(),
		Some(json!({ "confirmed": true })),
	)
	.await;
	let (unconfirmed, unconfirmed_body) =
		call(&rig, "POST", &undo("internal"), &admin(), Some(json!({}))).await;
	let undone_before = rig.app.undone.load(std::sync::atomic::Ordering::Acquire);
	let (confirmed, confirmed_body) = call(
		&rig,
		"POST",
		&undo("internal"),
		&admin(),
		Some(json!({ "confirmed": true })),
	)
	.await;

	assert_eq!(ran["outcome"]["result"], "succeeded");
	assert_eq!(listed["undoDestroys"], true);
	assert_eq!(by_token, StatusCode::FORBIDDEN);
	assert_eq!(token_body["code"], "page_only");
	assert_eq!(by_admin_over_the_api, StatusCode::FORBIDDEN);
	assert_eq!(api_body["code"], "page_only");
	assert_eq!(unconfirmed, StatusCode::CONFLICT);
	assert_eq!(unconfirmed_body["code"], "confirmation_required");
	assert_eq!(undone_before, 0);
	assert_eq!(confirmed, StatusCode::OK, "{confirmed_body}");
	assert_eq!(confirmed_body["result"], "succeeded");
	assert_eq!(rig.app.undone.load(std::sync::atomic::Ordering::Acquire), 1);
}

#[tokio::test]
async fn a_token_asking_for_an_undo_that_destroys_something_is_told_it_is_page_only() {
	let rig = Rig::new().await;
	let admin = || Who::Session(session(Role::Admin));
	// One destructive A2 and one A3 that replaces a file of the library, each approved and run
	rig.app
		.set_replacements(vec![Ok(super::replacement("file", true))]);
	let mut ran = Vec::new();
	for (playbook, id) in [("remove", "a"), ("replace", "b")] {
		let outcome = ok(rig
			.kernel
			.propose(
				SERVICE,
				super::proposal(playbook, id).ask(crate::actions::DecisionDraft::default()),
				crate::actions::Actor::playbook(),
			)
			.await);
		let decision = outcome.decision_id.clone().unwrap_or_default();
		let (_, answered) = call(
			&rig,
			"POST",
			&format!("/internal/core/decisions/{decision}/answer"),
			&admin(),
			Some(json!({ "choice": "approve", "confirmed": true })),
		)
		.await;
		ran.push(
			answered["outcome"]["actionId"]
				.as_str()
				.unwrap_or_default()
				.to_owned(),
		);
	}
	let undo = |id: &str| format!("/api/v1/core/actions/{id}/undo");

	// Without the scope its class needs, and for an A3 a token never undoes
	let (missing_scope, missing_body) = call(
		&rig,
		"POST",
		&undo(&ran[0]),
		&Who::Token(token(&[Scope::Read, Scope::ActA1])),
		None,
	)
	.await;
	let (a3, a3_body) = call(
		&rig,
		"POST",
		&undo(&ran[1]),
		&Who::Token(token(&[
			Scope::Read,
			Scope::ActA1,
			Scope::ActA2,
			Scope::Approve,
		])),
		None,
	)
	.await;

	assert_eq!(rig.app.executed(), 2);
	assert_eq!(missing_scope, StatusCode::FORBIDDEN);
	assert_eq!(missing_body["code"], "page_only");
	assert_eq!(a3, StatusCode::FORBIDDEN);
	assert_eq!(a3_body["code"], "page_only");
	assert_eq!(rig.app.undone.load(std::sync::atomic::Ordering::Acquire), 0);
}

#[tokio::test]
async fn a_removal_of_class_a1_still_takes_act_a2_from_a_token() {
	let rig = Rig::new().await;
	let a1 = Who::Token(token(&[Scope::Read, Scope::ActA1]));
	let a2 = Who::Token(token(&[Scope::Read, Scope::ActA1, Scope::ActA2]));

	let (refused, refused_body) = call(
		&rig,
		"POST",
		"/api/v1/core/actions",
		&a1,
		Some(items("drop", &["a"])),
	)
	.await;
	let (taken, taken_body) = call(
		&rig,
		"POST",
		"/api/v1/core/actions",
		&a2,
		Some(items("drop", &["a"])),
	)
	.await;

	assert_eq!(refused, StatusCode::FORBIDDEN);
	assert_eq!(refused_body["scope"], "act:a2");
	assert_eq!(taken, StatusCode::OK);
	assert_eq!(taken_body["outcomes"][0]["result"], "succeeded");
	assert_eq!(rig.app.executed(), 1);
}

#[tokio::test]
async fn a_removal_asked_about_still_takes_act_a2_from_a_token() {
	let rig = Rig::new().await;
	let a1 = Who::Token(token(&[Scope::Read, Scope::ActA1]));
	let mut asked = items("drop", &["a"]);
	asked["items"][0]["ask"] = true.into();

	let (refused, body) = call(&rig, "POST", "/api/v1/core/actions", &a1, Some(asked)).await;
	let decisions = ok(rig.kernel.decisions().await);

	assert_eq!(refused, StatusCode::FORBIDDEN);
	assert_eq!(body["scope"], "act:a2");
	assert_eq!(decisions.open.len(), 0);
	assert_eq!(rig.app.executed(), 0);
}

#[tokio::test]
async fn a_service_only_playbook_is_proposed_by_its_service_and_no_one_else() {
	let rig = Rig::new().await;
	// A list this large of what the playbook keeps track of would tell the owner, so a refusal
	// that came after that check would leave a decision behind
	rig.app.set_library(Some(1));

	let (by_token, body) = call(
		&rig,
		"POST",
		"/api/v1/core/actions",
		&Who::Token(token(&[Scope::Read, Scope::ActA1, Scope::ActA2])),
		Some(items("own", &["a"])),
	)
	.await;
	let by_user = rig
		.kernel
		.propose_as(
			SERVICE,
			super::proposal("own", "a"),
			Actor::user("owner"),
			Authority::FULL,
		)
		.await;
	let by_agent = rig
		.kernel
		.propose_as(
			SERVICE,
			super::proposal("own", "a"),
			Actor::token("tok1", "helper"),
			Authority::FULL,
		)
		.await;
	let recorded = (
		rig.count("SELECT count(*) FROM action_ledger").await,
		rig.count("SELECT count(*) FROM decisions").await,
	);
	let by_service = ok(ServiceActions::new(SERVICE, rig.kernel.clone())
		.propose(super::proposal("own", "a"))
		.await);

	assert_eq!(by_token, StatusCode::FORBIDDEN);
	assert_eq!(body["code"], "service_only");
	assert!(matches!(
		by_user,
		Err(ActionError::Forbidden("service_only", _))
	));
	assert!(matches!(
		by_agent,
		Err(ActionError::Forbidden("service_only", _))
	));
	assert_eq!(recorded, (0, 0));
	assert_eq!(by_service.result, OutcomeKind::Succeeded);
	assert_eq!(rig.app.executed(), 1);
}

#[tokio::test]
async fn an_approval_given_in_person_is_never_a_tokens_nor_over_the_api() {
	let rig = Rig::new().await;
	let approving = Who::Token(token(&[Scope::Read, Scope::Approve]));
	let approve = || Some(json!({ "choice": "approve" }));
	let approved = rig.propose("personal", "a").await;
	let denied = rig.propose("personal", "b").await;
	let id = approved.decision_id.clone().unwrap_or_default();
	let other = denied.decision_id.clone().unwrap_or_default();

	let (_, view) = call(
		&rig,
		"GET",
		&format!("/api/v1/core/decisions/{id}"),
		&Who::Session(session(Role::Admin)),
		None,
	)
	.await;
	let (by_token, token_body) = call(
		&rig,
		"POST",
		&format!("/api/v1/core/decisions/{id}/answer"),
		&approving,
		approve(),
	)
	.await;
	let (by_admin_over_the_api, api_body) = call(
		&rig,
		"POST",
		&format!("/api/v1/core/decisions/{id}/answer"),
		&Who::Session(session(Role::Admin)),
		approve(),
	)
	.await;
	let (token_on_the_page, _) = call(
		&rig,
		"POST",
		&format!("/internal/core/decisions/{id}/answer"),
		&approving,
		approve(),
	)
	.await;
	let untouched = rig.app.executed();
	let (on_the_page, page_body) = call(
		&rig,
		"POST",
		&format!("/internal/core/decisions/{id}/answer"),
		&Who::Session(session(Role::Admin)),
		approve(),
	)
	.await;
	let (deny_by_token, _) = call(
		&rig,
		"POST",
		&format!("/api/v1/core/decisions/{other}/answer"),
		&approving,
		Some(json!({ "choice": "deny" })),
	)
	.await;

	assert_eq!(view["choices"][0]["id"], "approve");
	assert_eq!(view["choices"][0]["inPerson"], true);
	assert_eq!(view["choices"][0]["destructive"], false);
	assert_eq!(view["choices"][1]["inPerson"], false);
	assert_eq!(by_token, StatusCode::FORBIDDEN);
	assert_eq!(token_body["code"], "page_only");
	assert_eq!(by_admin_over_the_api, StatusCode::FORBIDDEN);
	assert_eq!(api_body["code"], "page_only");
	assert_eq!(token_on_the_page, StatusCode::FORBIDDEN);
	assert_eq!(untouched, 0);
	// Nothing is destroyed, so no confirmation is asked: an answer given in person suffices
	assert_eq!(on_the_page, StatusCode::OK);
	assert_eq!(page_body["outcome"]["result"], "succeeded");
	assert_eq!(deny_by_token, StatusCode::OK);
	assert_eq!(rig.app.executed(), 1);
}

#[tokio::test]
async fn an_approval_given_in_person_has_no_one_tap_link_and_no_standing_rule() {
	let rig = Rig::new().await;
	let outcome = ok(rig
		.kernel
		.propose(
			SERVICE,
			super::proposal("heed", "a").ask(crate::actions::DecisionDraft::default()),
			Actor::playbook(),
		)
		.await);
	let id = outcome.decision_id.clone().unwrap_or_default();

	let (_, outbox) = call(
		&rig,
		"GET",
		"/api/v1/core/decisions/notifications",
		&Who::Session(session(Role::Admin)),
		None,
	)
	.await;
	let links = outbox["notifications"]
		.as_array()
		.into_iter()
		.flatten()
		.find(|notification| notification["decisionId"] == json!(id))
		.map(|notification| notification["links"].clone());
	let (_, view) = call(
		&rig,
		"GET",
		&format!("/api/v1/core/decisions/{id}"),
		&Who::Session(session(Role::Admin)),
		None,
	)
	.await;
	let (by_token, token_body) = call(
		&rig,
		"POST",
		&format!("/api/v1/core/decisions/{id}/answer"),
		&Who::Token(token(&[Scope::Read, Scope::Approve])),
		Some(json!({ "choice": "approve" })),
	)
	.await;
	let (always, always_body) = call(
		&rig,
		"POST",
		&format!("/internal/core/decisions/{id}/answer"),
		&Who::Session(session(Role::Admin)),
		Some(json!({ "choice": "approve", "remember": "always" })),
	)
	.await;

	assert_eq!(outcome.result, OutcomeKind::NeedsDecision);
	assert_eq!(links, Some(json!([])));
	assert_eq!(view["oneTapAllowed"], false);
	assert_eq!(by_token, StatusCode::FORBIDDEN);
	assert_eq!(token_body["code"], "page_only");
	assert_eq!(always, StatusCode::FORBIDDEN);
	assert_eq!(always_body["code"], "rule_refused");
	assert_eq!(rig.app.executed(), 0);
}
