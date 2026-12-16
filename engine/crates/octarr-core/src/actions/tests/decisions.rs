//! The decision inbox: who may answer, what an answer runs, one-tap links, reminders, the
//! default at the deadline, and the rules an answer leaves.

use std::sync::Arc;

use serde_json::json;

use super::super::{
	ACKNOWLEDGE, APPROVE, ActionError, Actor, ActorKind, Answer, Authority, Class, DENY,
	DecisionDraft, DecisionStatus, Mode, OutcomeKind, Policy, Proposal, Status, Via,
};
use super::{App, Rig, SERVICE, proposal, replacement};
use crate::actions::{DAY_MS, HOUR_MS, Limits, UNSENT_MAX, Unsent};
use crate::db::DbError;
use crate::db::testing::{err, ok};

/// Who approved a row, as the ledger keeps it.
fn approver(actor: Option<&Actor>) -> Option<(ActorKind, Option<String>)> {
	actor.map(|actor| (actor.kind, actor.id.clone()))
}

/// The one-tap tokens the outbox holds for `decision`, by choice.
async fn links(rig: &Rig, decision: &str) -> Vec<(String, String)> {
	ok(rig.kernel.notifications().await)
		.notifications
		.into_iter()
		.filter(|notification| {
			notification.decision_id == decision && notification.kind == "created"
		})
		.flat_map(|notification| notification.links)
		.map(|link| {
			(
				link.choice,
				link.path
					.trim_start_matches("/decisions/one-tap?token=")
					.to_owned(),
			)
		})
		.collect()
}

/// The kinds of the notifications about `decision`, oldest due first.
async fn told(rig: &Rig, decision: &str) -> Vec<(String, i64)> {
	let mut told: Vec<(String, i64)> = ok(rig.kernel.notifications().await)
		.notifications
		.into_iter()
		.filter(|notification| notification.decision_id == decision)
		.map(|notification| (notification.kind, notification.due_at))
		.collect();
	told.sort_by_key(|(_, due)| *due);
	told
}

fn remembering(choice: &str, policy: Policy) -> Answer {
	Answer {
		choice: choice.to_owned(),
		remember: Some(policy),
		confirmed: false,
		via: Via::Page,
	}
}

/// A proposal of `playbook` for an episode of `series`, as the fake app knows it.
fn in_series(playbook: &str, id: &str, series: &str) -> Proposal {
	proposal(playbook, id).params(json!({ "series": series }))
}

fn approve(confirmed: bool, via: Via) -> Answer {
	Answer {
		choice: APPROVE.to_owned(),
		remember: None,
		confirmed,
		via,
	}
}

/// A proposal that asks the owner, prepared by `actor`.
async fn asked(rig: &Rig, playbook: &str, id: &str, actor: Actor) -> super::super::Outcome {
	ok(rig
		.kernel
		.propose(
			SERVICE,
			proposal(playbook, id).ask(DecisionDraft::default()),
			actor,
		)
		.await)
}

#[tokio::test]
async fn an_a3_action_waits_for_the_owner_and_runs_once_approved() {
	let rig = Rig::new().await;

	let outcome = rig.propose("ask", "abc").await;
	let id = outcome.decision_id.clone().unwrap_or_default();
	let waiting = ok(rig.kernel.decisions().await);
	let rows_before = rig.count("SELECT count(*) FROM action_ledger").await;
	let answered = ok(rig
		.kernel
		.answer(&id, approve(false, Via::Page), Actor::user("owner"))
		.await);
	let run = answered
		.outcome
		.clone()
		.unwrap_or_else(|| panic!("no outcome"));
	let row = ok(rig
		.kernel
		.action(run.action_id.as_deref().unwrap_or_default())
		.await);

	assert_eq!(outcome.result, OutcomeKind::NeedsDecision);
	assert_eq!(waiting.open.len(), 1);
	assert_eq!(waiting.open[0].choices[0].id, APPROVE);
	assert_eq!(waiting.open[0].default_choice, DENY);
	assert_eq!(rows_before, 0);
	assert_eq!(run.result, OutcomeKind::Succeeded);
	assert_eq!(answered.decision.status, DecisionStatus::Answered);
	assert_eq!(answered.decision.action_id, run.action_id);
	assert_eq!(answered.decision.answered_via.as_deref(), Some("page"));
	assert_eq!(row.decision_id.as_deref(), Some(id.as_str()));
	assert_eq!(row.actor, Actor::playbook());
	assert_eq!(
		approver(row.approved_by.as_ref()),
		Some((ActorKind::User, Some("owner".to_owned())))
	);
	assert_eq!(rig.app.executed(), 1);
}

#[tokio::test]
async fn a_person_confirms_what_they_asked_for_on_the_page_and_nowhere_else() {
	let rig = Rig::new().await;
	let person = Actor::user("alice");

	let outcome = asked(&rig, "remove", "abc", person.clone()).await;
	let id = outcome.decision_id.clone().unwrap_or_default();
	// Over the API it is still whoever prepared it answering
	let over_the_api = err(rig
		.kernel
		.answer(&id, approve(true, Via::Api), person.clone())
		.await);
	let confirmed = ok(rig
		.kernel
		.answer(&id, approve(true, Via::Page), person)
		.await);

	assert!(matches!(
		over_the_api,
		ActionError::Forbidden("proposer_cannot_answer", _)
	));
	assert_eq!(
		confirmed.outcome.map(|outcome| outcome.result),
		Some(OutcomeKind::Succeeded)
	);
	assert_eq!(rig.app.executed(), 1);
}

#[tokio::test]
async fn whoever_prepared_a_decision_cannot_answer_it_with_any_token_of_theirs() {
	let rig = Rig::new().await;
	let agent = Actor::token("agent", "alice");

	let outcome = asked(&rig, "fix", "abc", agent.clone()).await;
	let id = outcome.decision_id.clone().unwrap_or_default();
	let refused = err(rig
		.kernel
		.answer(&id, approve(false, Via::Api), agent.clone())
		.await);
	// The same agent's other token, one that may approve, is still the proposer
	let second_token = err(rig
		.kernel
		.answer(
			&id,
			approve(false, Via::Api),
			Actor::token("approver", "alice"),
		)
		.await);
	let playbook = err(rig
		.kernel
		.answer(&id, approve(false, Via::Api), Actor::playbook())
		.await);
	// The admin who made the tokens, signed in, is a person and may answer
	let approved = ok(rig
		.kernel
		.answer(&id, approve(false, Via::Page), Actor::user("alice"))
		.await);
	let row = ok(rig
		.kernel
		.action(
			approved
				.outcome
				.and_then(|outcome| outcome.action_id)
				.as_deref()
				.unwrap_or_default(),
		)
		.await);

	assert!(matches!(
		refused,
		ActionError::Forbidden("proposer_cannot_answer", _)
	));
	assert!(matches!(
		second_token,
		ActionError::Forbidden("proposer_cannot_answer", _)
	));
	assert!(matches!(
		playbook,
		ActionError::Forbidden("not_an_owner", _)
	));
	assert_eq!(approved.decision.proposed_by, agent);
	// The ledger keeps the exact token, and who stands behind it
	assert_eq!(row.actor, agent);
	assert_eq!(row.actor.principal.as_deref(), Some("agent:alice"));
	assert_eq!(
		approver(row.approved_by.as_ref()),
		Some((ActorKind::User, Some("alice".to_owned())))
	);
}

#[tokio::test]
async fn another_agent_may_approve() {
	let rig = Rig::new().await;
	let outcome = asked(&rig, "fix", "abc", Actor::token("agent", "alice")).await;

	let approved = ok(rig
		.kernel
		.answer(
			outcome.decision_id.as_deref().unwrap_or_default(),
			approve(false, Via::Api),
			Actor::token("other", "bob"),
		)
		.await);

	assert_eq!(
		approved.outcome.map(|outcome| outcome.result),
		Some(OutcomeKind::Succeeded)
	);
}

#[tokio::test]
async fn a_destructive_answer_is_never_one_tap_and_is_confirmed_on_the_page() {
	let rig = Rig::new().await;

	let outcome = asked(&rig, "remove", "abc", Actor::token("agent", "alice")).await;
	let id = outcome.decision_id.clone().unwrap_or_default();
	let decision = ok(rig.kernel.decision(&id).await);
	let tapped = links(&rig, &id).await;
	let by_tap = err(rig
		.kernel
		.answer(&id, approve(true, Via::OneTap), Actor::user("owner"))
		.await);
	let unconfirmed = err(rig
		.kernel
		.answer(&id, approve(false, Via::Page), Actor::user("owner"))
		.await);
	let confirmed = ok(rig
		.kernel
		.answer(&id, approve(true, Via::Page), Actor::user("owner"))
		.await);

	assert_eq!(tapped, []);
	assert!(!decision.one_tap_allowed);
	assert!(decision.choices[0].destructive);
	assert!(matches!(
		by_tap,
		ActionError::Forbidden("one_tap_refused", _)
	));
	assert!(matches!(
		unconfirmed,
		ActionError::Conflict("confirmation_required", _)
	));
	assert_eq!(
		confirmed.outcome.map(|outcome| outcome.result),
		Some(OutcomeKind::Succeeded)
	);
}

#[tokio::test]
async fn an_a3_decision_is_never_one_tap() {
	let rig = Rig::new().await;

	let outcome = rig.propose("ask", "abc").await;
	let decision = ok(rig
		.kernel
		.decision(outcome.decision_id.as_deref().unwrap_or_default())
		.await);

	assert_eq!(decision.class, Class::A3);
	assert!(!decision.one_tap_allowed);
	assert_eq!(links(&rig, &decision.id).await, []);
}

#[tokio::test]
async fn a_one_tap_link_answers_what_it_was_made_for_once() {
	let rig = Rig::new().await;

	let outcome = asked(&rig, "fix", "abc", Actor::token("agent", "alice")).await;
	let id = outcome.decision_id.clone().unwrap_or_default();
	let links = links(&rig, &id).await;
	let approve_link = links
		.iter()
		.find(|(choice, _)| choice == APPROVE)
		.map_or_else(String::new, |(_, token)| token.clone());
	// What the proposer got back names the decision, and holds no link to answer it with
	let proposer_saw = serde_json::to_value(&outcome).unwrap_or_default();
	let peeked = ok(rig.kernel.one_tap(&approve_link).await);
	let forged = err(rig
		.kernel
		.one_tap(&approve_link.replace(".approve.", ".deny."))
		.await);
	let answered = ok(rig
		.kernel
		.answer_one_tap(&approve_link, Actor::user("owner"))
		.await);
	let reused = err(rig
		.kernel
		.answer_one_tap(&approve_link, Actor::user("owner"))
		.await);

	assert_eq!(links.len(), 2);
	assert!(!proposer_saw.to_string().contains("one-tap"));
	assert!(proposer_saw.get("oneTap").is_none());
	assert_eq!(peeked.choice.id, APPROVE);
	assert!(matches!(
		forged,
		ActionError::Forbidden("one_tap_refused", _)
	));
	assert_eq!(answered.decision.answered_via.as_deref(), Some("one_tap"));
	assert_eq!(
		answered.outcome.map(|outcome| outcome.result),
		Some(OutcomeKind::Succeeded)
	);
	assert!(matches!(
		reused,
		ActionError::Forbidden("one_tap_refused", _)
	));
}

#[tokio::test]
async fn reminders_go_to_the_outbox_at_a_day_three_days_and_weekly_then_the_default_applies() {
	let rig = Rig::new().await;
	let outcome = rig.propose("ask", "abc").await;
	let id = outcome.decision_id.clone().unwrap_or_default();
	let created = ok(rig.kernel.decision(&id).await).created_at;

	let early = ok(rig.kernel.settle().await);
	rig.advance(DAY_MS + 1);
	let first = ok(rig.kernel.settle().await);
	let again = ok(rig.kernel.settle().await);
	let after_first = ok(rig.kernel.decision(&id).await);
	rig.advance(2 * DAY_MS);
	let second = ok(rig.kernel.settle().await);
	let after_second = ok(rig.kernel.decision(&id).await);
	rig.advance(4 * DAY_MS);
	let weekly = ok(rig.kernel.settle().await);
	let inbox = ok(rig.kernel.decisions().await);
	let late = err(rig
		.kernel
		.answer(&id, approve(false, Via::Page), Actor::user("owner"))
		.await);

	assert_eq!((early.reminded, early.defaulted), (0, 0));
	assert_eq!(first.reminded, 1);
	assert_eq!(again.reminded, 0);
	assert!(after_first.reminded_24h_at.is_some());
	assert!(after_first.reminded_72h_at.is_none());
	assert_eq!(second.reminded, 1);
	assert!(after_second.reminded_72h_at.is_some());
	// The deadline is seven days: the weekly reminder would fall on it, so the default says so
	assert_eq!((weekly.reminded, weekly.defaulted), (0, 1));
	assert_eq!(
		told(&rig, &id).await,
		[
			("created".to_owned(), created),
			("reminder_24h".to_owned(), created + DAY_MS),
			("reminder_72h".to_owned(), created + 72 * HOUR_MS),
			("defaulted".to_owned(), created + 7 * DAY_MS),
		]
	);
	assert_eq!(inbox.open.len(), 0);
	assert_eq!(inbox.history.len(), 1);
	assert_eq!(inbox.history[0].status, DecisionStatus::DefaultApplied);
	assert_eq!(inbox.history[0].chosen.as_deref(), Some(DENY));
	assert_eq!(inbox.history[0].answered_via.as_deref(), Some("deadline"));
	assert!(matches!(late, ActionError::Conflict("already_answered", _)));
	// The default changes nothing
	assert_eq!(rig.app.executed(), 0);
	assert_eq!(rig.count("SELECT count(*) FROM action_ledger").await, 0);
}

#[tokio::test]
async fn a_decision_still_open_after_a_week_is_reminded_weekly() {
	let rig = Rig::new().await;
	let draft = DecisionDraft {
		deadline_seconds: Some(20 * 24 * 3600),
		..DecisionDraft::default()
	};
	let outcome = ok(rig
		.kernel
		.propose(
			SERVICE,
			proposal("ask", "abc").ask(draft),
			Actor::playbook(),
		)
		.await);
	let id = outcome.decision_id.clone().unwrap_or_default();
	let created = ok(rig.kernel.decision(&id).await).created_at;

	// The sweep was down for a while: what fell due is sent late, at the time it was meant for
	rig.advance(15 * DAY_MS);
	ok(rig.kernel.settle().await);

	assert_eq!(
		told(&rig, &id).await,
		[
			("created".to_owned(), created),
			("reminder_24h".to_owned(), created + DAY_MS),
			("reminder_72h".to_owned(), created + 72 * HOUR_MS),
			("reminder_weekly".to_owned(), created + 14 * DAY_MS),
		]
	);
}

#[tokio::test]
async fn a_deadline_on_the_three_day_mark_defaults_without_a_reminder_then() {
	let rig = Rig::new().await;
	let draft = DecisionDraft {
		deadline_seconds: Some(72 * 3600),
		..DecisionDraft::default()
	};
	let outcome = ok(rig
		.kernel
		.propose(
			SERVICE,
			proposal("ask", "abc").ask(draft),
			Actor::playbook(),
		)
		.await);
	let id = outcome.decision_id.clone().unwrap_or_default();
	let created = ok(rig.kernel.decision(&id).await).created_at;

	rig.advance(DAY_MS);
	ok(rig.kernel.settle().await);
	rig.advance(48 * HOUR_MS);
	let settled = ok(rig.kernel.settle().await);
	let decision = ok(rig.kernel.decision(&id).await);

	assert_eq!(settled.defaulted, 1);
	assert_eq!(decision.status, DecisionStatus::DefaultApplied);
	assert_eq!(decision.reminded_72h_at, None);
	assert_eq!(
		told(&rig, &id).await,
		[
			("created".to_owned(), created),
			("reminder_24h".to_owned(), created + DAY_MS),
			("defaulted".to_owned(), created + 72 * HOUR_MS),
		]
	);
}

#[tokio::test]
async fn an_answer_at_the_deadline_finds_the_default_even_before_the_sweep() {
	let rig = Rig::new().await;
	let draft = DecisionDraft {
		deadline_seconds: Some(60),
		..DecisionDraft::default()
	};
	let outcome = ok(rig
		.kernel
		.propose(
			SERVICE,
			proposal("fix", "abc").ask(draft),
			Actor::playbook(),
		)
		.await);
	let id = outcome.decision_id.clone().unwrap_or_default();
	let links = links(&rig, &id).await;
	let token = links
		.iter()
		.find(|(choice, _)| choice == APPROVE)
		.map_or_else(String::new, |(_, token)| token.clone());

	rig.advance(60_000);
	let by_page = err(rig
		.kernel
		.answer(&id, approve(false, Via::Page), Actor::user("owner"))
		.await);
	let by_tap = err(rig
		.kernel
		.answer_one_tap(&token, Actor::user("owner"))
		.await);

	assert!(matches!(
		by_page,
		ActionError::Conflict("already_answered", _)
	));
	assert!(matches!(
		by_tap,
		ActionError::Forbidden("one_tap_refused", _)
	));
	assert_eq!(
		ok(rig.kernel.decision(&id).await).status,
		DecisionStatus::DefaultApplied
	);
	assert_eq!(rig.app.executed(), 0);
}

#[tokio::test]
async fn a_proposer_may_shorten_the_deadline_but_not_below_the_floor() {
	let rig = Rig::new().await;
	let draft = DecisionDraft {
		deadline_seconds: Some(1),
		..DecisionDraft::default()
	};

	let outcome = ok(rig
		.kernel
		.propose(
			SERVICE,
			proposal("fix", "abc").ask(draft),
			Actor::token("agent", "alice"),
		)
		.await);
	let decision = ok(rig
		.kernel
		.decision(outcome.decision_id.as_deref().unwrap_or_default())
		.await);

	assert_eq!(decision.deadline_at - decision.created_at, 5_000);
	assert!(decision.deadline_at - decision.created_at < HOUR_MS);
}

#[tokio::test]
async fn always_and_never_answers_become_rules_for_what_the_app_says_it_is_about() {
	let rig = Rig::new().await;
	ok(rig
		.kernel
		.set_mode(Mode::Assist, &Actor::user("owner"))
		.await);

	// In assist an A2 asks; Always for the series lets the next one in it run
	let first = ok(rig
		.kernel
		.propose(
			SERVICE,
			in_series("tidy", "e1", "show-1"),
			Actor::playbook(),
		)
		.await);
	ok(rig
		.kernel
		.answer(
			first.decision_id.as_deref().unwrap_or_default(),
			remembering(APPROVE, Policy::Always),
			Actor::user("owner"),
		)
		.await);
	let second = ok(rig
		.kernel
		.propose(
			SERVICE,
			in_series("tidy", "e2", "show-1"),
			Actor::playbook(),
		)
		.await);
	let elsewhere = ok(rig
		.kernel
		.propose(
			SERVICE,
			in_series("tidy", "e3", "show-3"),
			Actor::playbook(),
		)
		.await);

	let other = ok(rig
		.kernel
		.propose(SERVICE, in_series("ask", "x", "show-2"), Actor::playbook())
		.await);
	ok(rig
		.kernel
		.answer(
			other.decision_id.as_deref().unwrap_or_default(),
			remembering(DENY, Policy::Never),
			Actor::user("owner"),
		)
		.await);
	let never = ok(rig
		.kernel
		.propose(SERVICE, in_series("ask", "y", "show-2"), Actor::playbook())
		.await);
	let scopes = rig
		.count("SELECT count(*) FROM action_rules WHERE scope = 'series'")
		.await;

	assert_eq!(first.result, OutcomeKind::NeedsDecision);
	assert_eq!(second.result, OutcomeKind::Succeeded);
	assert_eq!(elsewhere.result, OutcomeKind::NeedsDecision);
	assert_eq!(never.result, OutcomeKind::Blocked);
	assert_eq!(never.guard.as_deref(), Some("never_rule"));
	assert_eq!(scopes, 2);
}

#[tokio::test]
async fn no_always_rule_stands_in_for_the_owner_on_a3_or_for_a_confirmation() {
	let rig = Rig::new().await;
	let a3 = rig.propose("ask", "a").await;
	let removal = asked(&rig, "remove", "b", Actor::playbook()).await;

	let for_a3 = err(rig
		.kernel
		.answer(
			a3.decision_id.as_deref().unwrap_or_default(),
			remembering(APPROVE, Policy::Always),
			Actor::user("owner"),
		)
		.await);
	let for_removal = err(rig
		.kernel
		.answer(
			removal.decision_id.as_deref().unwrap_or_default(),
			Answer {
				confirmed: true,
				..remembering(APPROVE, Policy::Always)
			},
			Actor::user("owner"),
		)
		.await);

	assert!(matches!(for_a3, ActionError::Forbidden("rule_refused", _)));
	assert!(matches!(
		for_removal,
		ActionError::Forbidden("rule_refused", _)
	));
	assert_eq!(rig.count("SELECT count(*) FROM action_rules").await, 0);
	// Both still wait
	assert_eq!(ok(rig.kernel.decisions().await).open.len(), 2);
}

#[tokio::test]
async fn only_a_person_signed_in_makes_a_standing_rule() {
	let rig = Rig::new().await;
	let outcome = asked(&rig, "fix", "a", Actor::playbook()).await;

	let by_token = err(rig
		.kernel
		.answer(
			outcome.decision_id.as_deref().unwrap_or_default(),
			Answer {
				via: Via::Api,
				..remembering(APPROVE, Policy::Always)
			},
			Actor::token("approver", "alice"),
		)
		.await);

	assert!(matches!(by_token, ActionError::Forbidden("owner_only", _)));
	assert_eq!(rig.count("SELECT count(*) FROM action_rules").await, 0);
}

#[tokio::test]
async fn an_always_rule_never_lets_a_token_run_past_its_scopes() {
	let rig = Rig::new().await;
	ok(rig
		.kernel
		.set_mode(Mode::Assist, &Actor::user("owner"))
		.await);
	let first = ok(rig
		.kernel
		.propose(
			SERVICE,
			in_series("tidy", "e1", "show-1"),
			Actor::playbook(),
		)
		.await);
	ok(rig
		.kernel
		.answer(
			first.decision_id.as_deref().unwrap_or_default(),
			remembering(APPROVE, Policy::Always),
			Actor::user("owner"),
		)
		.await);
	let principal = crate::auth::Principal::Token(super::token(&[crate::auth::Scope::ActA1]));

	// A token with act:a1 proposes an A2 under the rule: it waits for the owner
	let a1_token = ok(rig
		.kernel
		.propose_as(
			SERVICE,
			in_series("tidy", "e2", "show-1").ask(DecisionDraft::default()),
			Actor::of(&principal),
			Authority::of(&principal),
		)
		.await);
	let full = ok(rig
		.kernel
		.propose_as(
			SERVICE,
			in_series("tidy", "e3", "show-1"),
			Actor::playbook(),
			Authority::FULL,
		)
		.await);

	assert_eq!(a1_token.result, OutcomeKind::NeedsDecision);
	assert_eq!(full.result, OutcomeKind::Succeeded);
	assert_eq!(rig.app.executed(), 2);
}

#[tokio::test]
async fn an_approval_holds_only_for_the_replacement_the_owner_saw() {
	let rig = Rig::new().await;
	rig.app
		.set_replacements(vec![Ok(replacement("file", true))]);
	let outcome = rig.propose("replace", "a").await;
	let id = outcome.decision_id.clone().unwrap_or_default();

	// Before the owner answers, the app lists another file to replace
	let mut changed = replacement("file", true);
	changed.replaces[0].name = "/media/show/another.mkv".to_owned();
	rig.app.set_replacements(vec![Ok(changed.clone())]);
	let answered = ok(rig
		.kernel
		.answer(&id, approve(true, Via::Page), Actor::user("owner"))
		.await);
	let asked_again = answered
		.outcome
		.clone()
		.unwrap_or_else(|| panic!("no outcome"));
	let fresh = ok(rig
		.kernel
		.decision(asked_again.decision_id.as_deref().unwrap_or_default())
		.await);
	let first = ok(rig.kernel.decision(&id).await);
	let approved = ok(rig
		.kernel
		.answer(&fresh.id, approve(true, Via::Page), Actor::user("owner"))
		.await);

	assert_eq!(asked_again.result, OutcomeKind::NeedsDecision);
	assert_ne!(fresh.id, id);
	// The first one ran nothing and says which decision asked again in its stead
	assert_eq!(first.replaced_by.as_deref(), Some(fresh.id.as_str()));
	assert_eq!((first.action_id, first.running), (None, false));
	assert_eq!(fresh.preview, Some(changed.preview()));
	assert!(fresh.summary.contains("changed since it was approved"));
	assert_eq!(
		approved.outcome.map(|outcome| outcome.result),
		Some(OutcomeKind::Succeeded)
	);
	assert_eq!(rig.app.executed(), 1);
}

#[tokio::test]
async fn an_escalation_is_acknowledged_and_runs_nothing() {
	let rig = Rig::new().await;
	let outcome = rig.propose("escalate", "disk").await;

	let approve_it = err(rig
		.kernel
		.answer(
			outcome.decision_id.as_deref().unwrap_or_default(),
			approve(true, Via::Page),
			Actor::user("owner"),
		)
		.await);
	let acknowledged = ok(rig
		.kernel
		.answer(
			outcome.decision_id.as_deref().unwrap_or_default(),
			Answer {
				choice: ACKNOWLEDGE.to_owned(),
				remember: None,
				confirmed: false,
				via: Via::Page,
			},
			Actor::user("owner"),
		)
		.await);

	assert!(matches!(approve_it, ActionError::Invalid(_)));
	assert_eq!(acknowledged.outcome, None);
	assert_eq!(acknowledged.decision.status, DecisionStatus::Answered);
	assert_eq!(rig.app.executed(), 0);
	assert_eq!(rig.kernel.permits_minted(), 0);
}

#[tokio::test]
async fn an_answer_recorded_before_a_restart_runs_once_after_it() {
	let rig = Rig::new().await;
	let waiting = rig.propose("ask", "a").await;
	let ran = rig.propose("ask", "b").await;
	let (waiting_id, ran_id) = (
		waiting.decision_id.clone().unwrap_or_default(),
		ran.decision_id.clone().unwrap_or_default(),
	);
	// One answer was recorded and the process died before its run; the other ran, and the
	// process died before the answer was marked as run
	ok(rig
		.kernel
		.answer(&ran_id, approve(false, Via::Page), Actor::user("owner"))
		.await);
	let (first, second) = (waiting_id.clone(), ran_id.clone());
	ok(rig
		.db
		.write(move |tx| {
			tx.execute(
				"UPDATE decisions SET status = 'answered', chosen = 'approve',
					answered_by_kind = 'user', answered_by_id = 'owner', answered_via = 'page',
					answered_at = 1, execution = 'pending'
				WHERE id = ?1",
				[&first],
			)?;
			tx.execute(
				"UPDATE decisions SET execution = 'pending', action_id = NULL WHERE id = ?1",
				[&second],
			)?;
			Ok::<_, DbError>(())
		})
		.await);

	let app = Arc::new(App::default());
	let kernel = Rig::kernel(&rig.db, &rig.clock, &app, Limits::default());
	let recovered = ok(kernel.recover().await);
	let again = ok(kernel.recover().await);
	let waiting = ok(kernel.decision(&waiting_id).await);
	let ran = ok(kernel.decision(&ran_id).await);

	assert_eq!(recovered.resumed, 1);
	assert_eq!(again.resumed, 0);
	assert_eq!(app.executed(), 1);
	assert!(waiting.action_id.is_some());
	assert!(ran.action_id.is_some());
	assert_eq!(
		rig.count("SELECT count(*) FROM decisions WHERE execution = 'pending'")
			.await,
		0
	);
	assert_eq!(
		rig.count("SELECT count(*) FROM action_ledger WHERE dispatched = 1")
			.await,
		2
	);
}

#[tokio::test]
async fn an_approved_answer_still_waits_out_safe_mode() {
	let rig = Rig::new().await;
	let outcome = rig.propose("ask", "abc").await;
	let owner = Actor::user("owner");
	ok(rig.kernel.engage_safe_mode("disk check", &owner).await);

	let answered = ok(rig
		.kernel
		.answer(
			outcome.decision_id.as_deref().unwrap_or_default(),
			approve(false, Via::Page),
			Actor::user("owner"),
		)
		.await);
	let run = answered.outcome.unwrap_or_else(|| panic!("no outcome"));

	assert_eq!(answered.decision.status, DecisionStatus::Answered);
	assert_eq!(run.guard.as_deref(), Some("safe_mode"));
	assert_eq!(
		rig.status(run.action_id.as_deref().unwrap_or_default())
			.await,
		Status::Blocked
	);
	assert_eq!(rig.app.executed(), 0);
}

#[tokio::test]
async fn a_decision_is_answered_once_with_one_of_its_choices() {
	let rig = Rig::new().await;
	let outcome = rig.propose("ask", "abc").await;
	let id = outcome.decision_id.clone().unwrap_or_default();

	let unknown = err(rig
		.kernel
		.answer(
			&id,
			Answer {
				choice: "delete-everything".to_owned(),
				remember: None,
				confirmed: true,
				via: Via::Page,
			},
			Actor::user("owner"),
		)
		.await);
	ok(rig
		.kernel
		.answer(
			&id,
			Answer {
				choice: DENY.to_owned(),
				remember: None,
				confirmed: false,
				via: Via::Page,
			},
			Actor::user("owner"),
		)
		.await);
	let twice = err(rig
		.kernel
		.answer(&id, approve(false, Via::Page), Actor::user("someone"))
		.await);
	let missing = err(rig
		.kernel
		.answer("nope", approve(false, Via::Page), Actor::user("owner"))
		.await);

	assert!(matches!(unknown, ActionError::Invalid(_)));
	assert!(matches!(
		twice,
		ActionError::Conflict("already_answered", _)
	));
	assert!(matches!(missing, ActionError::NotFound));
	assert_eq!(rig.app.executed(), 0);
}

#[tokio::test]
async fn a_destructive_answer_is_never_taken_over_the_api_whatever_it_confirms() {
	let rig = Rig::new().await;
	let outcome = asked(&rig, "remove", "abc", Actor::playbook()).await;
	let id = outcome.decision_id.clone().unwrap_or_default();

	let by_token = err(rig
		.kernel
		.answer(
			&id,
			approve(true, Via::Api),
			Actor::token("approver", "ops-bot"),
		)
		.await);
	let by_api = err(rig
		.kernel
		.answer(&id, approve(true, Via::Api), Actor::user("owner"))
		.await);
	let by_token_on_the_page = err(rig
		.kernel
		.answer(
			&id,
			approve(true, Via::Page),
			Actor::token("approver", "ops-bot"),
		)
		.await);
	let decision = ok(rig.kernel.decision(&id).await);

	for refused in [by_token, by_api, by_token_on_the_page] {
		assert!(matches!(refused, ActionError::Forbidden("page_only", _)));
	}
	assert_eq!(decision.status, DecisionStatus::Open);
	assert_eq!(rig.app.executed(), 0);
}

#[tokio::test]
async fn a_replacement_that_changes_after_approval_is_asked_about_as_the_app_lists_it_now() {
	let rig = Rig::new().await;
	rig.app
		.set_replacements(vec![Ok(replacement("file", true))]);
	let outcome = rig.propose("replace", "a").await;
	let id = outcome.decision_id.clone().unwrap_or_default();
	// The approved run reads what the owner saw, then something else while it is checked
	let mut changed = replacement("file", true);
	changed.replaces[0].name = "/media/show/another.mkv".to_owned();
	rig.app
		.set_replacements(vec![Ok(replacement("file", true)), Ok(changed.clone())]);

	let answered = ok(rig
		.kernel
		.answer(&id, approve(true, Via::Page), Actor::user("owner"))
		.await);
	let again = answered.outcome.unwrap_or_else(|| panic!("no outcome"));
	let fresh = ok(rig
		.kernel
		.decision(again.decision_id.as_deref().unwrap_or_default())
		.await);

	assert_eq!(again.result, OutcomeKind::NeedsDecision);
	assert_eq!(fresh.preview, Some(changed.preview()));
	assert_eq!(rig.app.executed(), 0);
}

#[tokio::test]
async fn an_approved_replacement_whose_list_cannot_be_read_is_blocked_not_matched() {
	let rig = Rig::new().await;
	rig.app
		.set_replacements(vec![Ok(replacement("file", true))]);
	let outcome = rig.propose("replace", "a").await;
	let id = outcome.decision_id.clone().unwrap_or_default();
	rig.app.set_replacements(vec![
		Ok(replacement("file", true)),
		Err(crate::actions::HandlerError::new("the app timed out")),
	]);
	let first = ok(rig
		.kernel
		.answer(&id, approve(true, Via::Page), Actor::user("owner"))
		.await)
	.outcome;
	let later = rig.propose("replace", "b").await;

	// The second read failed: nothing is sent, and no decision stands in for it
	assert_eq!(
		first.as_ref().map(|outcome| outcome.result),
		Some(OutcomeKind::Blocked)
	);
	assert_eq!(
		first.and_then(|outcome| outcome.guard),
		Some("pre_check".to_owned())
	);
	assert_eq!(later.result, OutcomeKind::Blocked);
	assert_eq!(later.decision_id, None);
	assert_eq!(rig.app.executed(), 0);
}

#[tokio::test]
async fn one_agent_with_tokens_from_two_admins_cannot_approve_itself_and_two_agents_can() {
	use crate::auth::{Principal, Role, Scope};

	let rig = Rig::new().await;
	let actor = |grant| Actor::of(&Principal::Token(grant));
	let alice = super::user(Role::Admin);
	let bob = super::user(Role::Admin);
	let proposer = actor(super::agent_token(
		"ops-bot",
		"t1",
		alice.clone(),
		&[Scope::ActA1],
	));
	let same_agent = actor(super::agent_token("ops-bot", "t2", bob, &[Scope::Approve]));
	let other_agent = actor(super::agent_token(
		"audit-bot",
		"t3",
		alice,
		&[Scope::Approve],
	));

	let outcome = asked(&rig, "fix", "abc", proposer).await;
	let id = outcome.decision_id.clone().unwrap_or_default();
	let refused = err(rig
		.kernel
		.answer(&id, approve(false, Via::Api), same_agent)
		.await);
	let approved = ok(rig
		.kernel
		.answer(&id, approve(false, Via::Api), other_agent)
		.await);

	assert!(matches!(
		refused,
		ActionError::Forbidden("proposer_cannot_answer", _)
	));
	assert_eq!(
		approved.outcome.map(|outcome| outcome.result),
		Some(OutcomeKind::Succeeded)
	);
}

#[tokio::test]
async fn an_answer_that_waits_for_the_writer_past_the_deadline_is_too_late() {
	let rig = Rig::new().await;
	let draft = DecisionDraft {
		deadline_seconds: Some(60),
		..DecisionDraft::default()
	};
	let outcome = ok(rig
		.kernel
		.propose(SERVICE, proposal("ask", "a").ask(draft), Actor::playbook())
		.await);
	let id = outcome.decision_id.clone().unwrap_or_default();
	let (release, held) = std::sync::mpsc::channel::<()>();
	let (holding, writer_held) = tokio::sync::oneshot::channel();
	let db = rig.db.clone();
	let writer = tokio::spawn(async move {
		db.write(move |_| {
			let _ = holding.send(());
			let _ = held.recv();
			Ok::<_, DbError>(())
		})
		.await
	});
	ok(writer_held.await);

	// The answer is read while the deadline is ahead, then waits for the writer past it
	let kernel = rig.kernel.clone();
	let answering = tokio::spawn(async move {
		kernel
			.answer(&id, approve(false, Via::Page), Actor::user("owner"))
			.await
	});
	for _ in 0..50 {
		tokio::task::yield_now().await;
	}
	rig.advance(61_000);
	let _ = release.send(());
	ok(ok(writer.await));
	let answered = ok(answering.await);

	assert!(matches!(
		answered,
		Err(ActionError::Conflict("already_answered", _))
	));
	assert_eq!(rig.app.executed(), 0);
}

#[tokio::test]
async fn an_approved_run_that_was_blocked_is_settled_with_its_row_and_never_resumed() {
	let rig = Rig::new().await;
	let waiting = rig.propose("ask", "a").await;
	let id = waiting.decision_id.clone().unwrap_or_default();
	ok(rig
		.kernel
		.engage_safe_mode("checking the disks", &Actor::user("owner"))
		.await);
	let blocked = ok(rig
		.kernel
		.answer(&id, approve(false, Via::Page), Actor::user("owner"))
		.await)
	.outcome;
	let settled = rig
		.count("SELECT count(*) FROM decisions WHERE execution = 'done' AND action_id IS NOT NULL")
		.await;
	// A crash after the row but before the answer was settled: the row alone settles it
	let decision = id.clone();
	ok(rig
		.db
		.write(move |tx| {
			tx.execute(
				"UPDATE decisions SET execution = 'pending', action_id = NULL WHERE id = ?1",
				[&decision],
			)?;
			Ok::<_, DbError>(())
		})
		.await);
	let app = Arc::new(App::default());
	let kernel = Rig::kernel(&rig.db, &rig.clock, &app, Limits::default());
	let recovered = ok(kernel.recover().await);

	assert_eq!(
		blocked.map(|outcome| outcome.result),
		Some(OutcomeKind::Blocked)
	);
	assert_eq!(settled, 1);
	assert_eq!(recovered.resumed, 0);
	assert_eq!(app.executed(), 0);
	assert_eq!(
		rig.count("SELECT count(*) FROM action_ledger WHERE decision_id IS NOT NULL")
			.await,
		1
	);
}

#[tokio::test]
async fn a_late_sweep_past_the_deadline_sends_no_reminder_that_came_due_before_it() {
	let rig = Rig::new().await;
	let draft = DecisionDraft {
		deadline_seconds: Some(36 * 3600),
		..DecisionDraft::default()
	};
	let outcome = ok(rig
		.kernel
		.propose(SERVICE, proposal("ask", "a").ask(draft), Actor::playbook())
		.await);
	let id = outcome.decision_id.clone().unwrap_or_default();
	let created = ok(rig.kernel.decision(&id).await).created_at;

	// The 24-hour reminder came due while octarr was down; the sweep runs past the deadline
	rig.advance(40 * HOUR_MS);
	let settled = ok(rig.kernel.settle().await);

	assert_eq!(settled.reminded, 0);
	assert_eq!(settled.defaulted, 1);
	assert_eq!(
		told(&rig, &id).await,
		[
			("created".to_owned(), created),
			("defaulted".to_owned(), created + 36 * HOUR_MS),
		]
	);
}

#[tokio::test]
async fn a_sweep_that_waits_for_the_writer_past_the_deadline_sends_no_reminder() {
	let rig = Rig::new().await;
	let draft = DecisionDraft {
		deadline_seconds: Some(36 * 3600),
		..DecisionDraft::default()
	};
	let outcome = ok(rig
		.kernel
		.propose(SERVICE, proposal("ask", "a").ask(draft), Actor::playbook())
		.await);
	let id = outcome.decision_id.clone().unwrap_or_default();
	let created = ok(rig.kernel.decision(&id).await).created_at;
	// The 24-hour reminder is due, the deadline still ahead, when the sweep starts
	rig.advance(25 * HOUR_MS);
	let (release, held) = std::sync::mpsc::channel::<()>();
	let (holding, writer_held) = tokio::sync::oneshot::channel();
	let db = rig.db.clone();
	let writer = tokio::spawn(async move {
		db.write(move |_| {
			let _ = holding.send(());
			let _ = held.recv();
			Ok::<_, DbError>(())
		})
		.await
	});
	ok(writer_held.await);

	// It waits for the writer until past the deadline
	let kernel = rig.kernel.clone();
	let sweeping = tokio::spawn(async move { kernel.settle().await });
	for _ in 0..50 {
		tokio::task::yield_now().await;
	}
	rig.advance(12 * HOUR_MS);
	let _ = release.send(());
	ok(ok(writer.await));
	let settled = ok(ok(sweeping.await));

	assert_eq!(settled.reminded, 0);
	assert_eq!(settled.defaulted, 1);
	assert_eq!(
		ok(rig.kernel.decision(&id).await).status,
		DecisionStatus::DefaultApplied
	);
	assert_eq!(
		told(&rig, &id).await,
		[
			("created".to_owned(), created),
			("defaulted".to_owned(), created + 36 * HOUR_MS),
		]
	);
}

#[tokio::test]
async fn an_approval_of_a_replacement_that_now_destroys_something_asks_again_on_the_page() {
	let rig = Rig::new().await;
	// Asked while the client had a recycle bin: approving destroyed nothing then
	let by_api = asked(&rig, "replace", "a", Actor::playbook()).await;
	let by_link = asked(&rig, "replace", "b", Actor::playbook()).await;
	let after_restart = asked(&rig, "replace", "c", Actor::playbook()).await;
	let link = links(&rig, by_link.decision_id.as_deref().unwrap_or_default())
		.await
		.into_iter()
		.find(|(choice, _)| choice == APPROVE)
		.map_or_else(String::new, |(_, token)| token);
	// The recycle bin is switched off; the list and the summary read as before
	rig.app
		.set_replacements(vec![Ok(replacement("transfer", false))]);

	let api = ok(rig
		.kernel
		.answer(
			by_api.decision_id.as_deref().unwrap_or_default(),
			approve(false, Via::Api),
			Actor::user("owner"),
		)
		.await)
	.outcome;
	let tapped = ok(rig.kernel.answer_one_tap(&link, Actor::user("owner")).await).outcome;
	// An approval recorded before a restart, whose run never started
	let recorded = after_restart.decision_id.clone().unwrap_or_default();
	ok(rig
		.db
		.write(move |tx| {
			tx.execute(
				"UPDATE decisions SET status = 'answered', chosen = 'approve',
					answered_by_kind = 'user', answered_by_id = 'owner', answered_via = 'api',
					answered_at = 1, execution = 'pending'
				WHERE id = ?1",
				[&recorded],
			)?;
			Ok::<_, DbError>(())
		})
		.await);
	let app = Arc::new(App::default());
	app.set_replacements(vec![Ok(replacement("transfer", false))]);
	let restarted = Rig::kernel(&rig.db, &rig.clock, &app, Limits::default());
	let recovered = ok(restarted.recover().await);

	let asked_again = [api, tapped]
		.into_iter()
		.map(|outcome| outcome.unwrap_or_else(|| panic!("no outcome")))
		.collect::<Vec<_>>();
	for outcome in &asked_again {
		assert_eq!(outcome.result, OutcomeKind::NeedsDecision);
		let fresh = ok(rig
			.kernel
			.decision(outcome.decision_id.as_deref().unwrap_or_default())
			.await);
		assert!(!fresh.one_tap_allowed);
		assert!(
			fresh
				.choices
				.iter()
				.any(|choice| choice.id == APPROVE && choice.destructive)
		);
	}
	assert_eq!(recovered.resumed, 1);
	assert_eq!(rig.app.executed(), 0);
	assert_eq!(app.executed(), 0);
	assert_eq!(
		rig.count("SELECT count(*) FROM decisions WHERE status = 'open' AND playbook = 'replace'")
			.await,
		3
	);
}

#[tokio::test]
async fn a_channel_takes_each_due_notification_once_with_its_decision_and_links() {
	let rig = Rig::new().await;
	let outcome = rig.propose("ask", "abc").await;
	let id = outcome.decision_id.unwrap_or_default();

	let first = ok(rig.kernel.unsent_notifications(10).await);
	let created = first
		.first()
		.map_or_else(String::new, |unsent| unsent.id.clone());
	let marked = ok(rig.kernel.mark_notification_sent(&created).await);
	let again = ok(rig.kernel.mark_notification_sent(&created).await);
	let between = ok(rig.kernel.unsent_notifications(10).await);
	rig.advance(DAY_MS + 1);
	ok(rig.kernel.settle().await);
	let reminded = ok(rig.kernel.unsent_notifications(10).await);

	assert_eq!(
		first
			.iter()
			.map(|unsent| (unsent.kind.as_str(), unsent.decision.id.as_str()))
			.collect::<Vec<_>>(),
		[("created", id.as_str())]
	);
	assert_eq!(
		first
			.iter()
			.flat_map(|unsent| unsent.links.iter())
			.map(|link| link.choice.clone())
			.collect::<Vec<_>>(),
		links(&rig, &id)
			.await
			.into_iter()
			.map(|(choice, _)| choice)
			.collect::<Vec<_>>()
	);
	assert!(marked);
	assert!(!again);
	assert_eq!(between, Vec::<Unsent>::new());
	assert_eq!(
		reminded
			.iter()
			.map(|unsent| (unsent.kind.as_str(), unsent.decision.status))
			.collect::<Vec<_>>(),
		[("reminder_24h", DecisionStatus::Open)]
	);
	assert_eq!(
		ok(rig.kernel.unsent_notifications(0).await),
		Vec::<Unsent>::new()
	);
}

#[tokio::test]
async fn a_notification_in_the_digest_waits_there_until_the_digest_is_sent() {
	let rig = Rig::new().await;
	rig.propose("ask", "abc").await;
	let id = ok(rig.kernel.unsent_notifications(10).await)
		.first()
		.map_or_else(String::new, |unsent| unsent.id.clone());

	let queued = ok(rig.kernel.mark_notification_queued(&id).await);
	let twice = ok(rig.kernel.mark_notification_queued(&id).await);
	let unsent = ok(rig.kernel.unsent_notifications(10).await);
	let waiting = ok(rig.kernel.queued_notifications("").await).notifications;
	let sent = ok(rig.kernel.mark_notification_sent(&id).await);

	assert!(queued);
	assert!(!twice);
	assert_eq!(unsent, Vec::<Unsent>::new());
	assert_eq!(
		waiting
			.iter()
			.map(|unsent| unsent.id.as_str())
			.collect::<Vec<_>>(),
		[id.as_str()]
	);
	assert!(sent);
	assert_eq!(
		ok(rig.kernel.queued_notifications("").await).notifications,
		Vec::<Unsent>::new()
	);
}

#[tokio::test]
async fn the_digest_s_lines_are_read_page_by_page_and_marked_sent_together() {
	let rig = Rig::new().await;
	let decision = rig
		.propose("ask", "abc")
		.await
		.decision_id
		.unwrap_or_default();
	// One line a week for a long while, every one of them waiting in the digest
	let total = UNSENT_MAX + 5;
	ok(rig
		.db
		.write(move |tx| {
			for week in 1..=total {
				tx.execute(
					"INSERT INTO decision_notifications
						(id, decision_id, kind, due_at, links_json, created_at, queued_at)
					VALUES (?1, ?2, 'reminder_weekly', ?3, '[]', 0, 1)",
					rusqlite::params![
						format!("week-{week:04}"),
						decision,
						i64::try_from(week).unwrap_or(0)
					],
				)?;
			}
			Ok::<_, DbError>(())
		})
		.await);

	let first = ok(rig.kernel.queued_notifications("").await);
	let after = first.next.clone().unwrap_or_default();
	let second = ok(rig.kernel.queued_notifications(&after).await);
	let ids: Vec<String> = first
		.notifications
		.iter()
		.chain(&second.notifications)
		.map(|unsent| unsent.id.clone())
		.collect();
	let marked = ok(rig.kernel.mark_notifications_sent(ids.clone()).await);
	let again = ok(rig.kernel.mark_notifications_sent(ids.clone()).await);
	let mut unique = ids.clone();
	unique.dedup();

	assert_eq!(first.notifications.len(), UNSENT_MAX);
	assert!(first.next.is_some());
	assert_eq!(second.notifications.len(), 5);
	assert_eq!(second.next, None);
	assert_eq!(unique.len(), total);
	assert_eq!((marked, again), (total, 0));
	assert_eq!(
		ok(rig.kernel.queued_notifications("").await).notifications,
		Vec::<Unsent>::new()
	);
}

#[tokio::test]
async fn the_last_digest_kept_only_moves_forward() {
	use crate::notify::LastDigest;
	let rig = Rig::new().await;
	let first = LastDigest {
		slot: 1_000,
		number: 3,
	};
	let older = LastDigest {
		slot: 900,
		number: 9,
	};

	let none = ok(rig.kernel.last_digest().await);
	ok(rig.kernel.keep_last_digest(first).await);
	ok(rig.kernel.keep_last_digest(older).await);
	let kept = ok(rig.kernel.last_digest().await);

	assert_eq!(none, None);
	assert_eq!(kept, Some(first));
}

#[tokio::test]
async fn a_last_digest_with_a_lower_number_is_not_kept_at_the_same_slot_or_a_later_one() {
	use crate::notify::LastDigest;
	let rig = Rig::new().await;
	let first = LastDigest {
		slot: 1_000,
		number: 3,
	};

	ok(rig.kernel.keep_last_digest(first).await);
	ok(rig
		.kernel
		.keep_last_digest(LastDigest {
			slot: 1_000,
			number: 2,
		})
		.await);
	let same_slot = ok(rig.kernel.last_digest().await);
	ok(rig
		.kernel
		.keep_last_digest(LastDigest {
			slot: 2_000,
			number: 1,
		})
		.await);
	let later_slot = ok(rig.kernel.last_digest().await);
	let next = LastDigest {
		slot: 2_000,
		number: 4,
	};
	ok(rig.kernel.keep_last_digest(next).await);
	let forward = ok(rig.kernel.last_digest().await);

	assert_eq!(same_slot, Some(first));
	assert_eq!(later_slot, Some(first));
	assert_eq!(forward, Some(next));
}

#[tokio::test]
async fn a_digest_behind_the_one_kept_marks_none_of_its_lines() {
	use crate::notify::LastDigest;
	let rig = Rig::new().await;
	let decision = rig
		.propose("ask", "abc")
		.await
		.decision_id
		.unwrap_or_default();
	ok(rig
		.db
		.write(move |tx| {
			tx.execute(
				"INSERT INTO decision_notifications
					(id, decision_id, kind, due_at, links_json, created_at, queued_at)
				VALUES ('week-0001', ?1, 'reminder_weekly', 1, '[]', 0, 1)",
				[decision],
			)?;
			Ok::<_, DbError>(())
		})
		.await);
	let kept = LastDigest {
		slot: 1_000,
		number: 3,
	};
	ok(rig.kernel.keep_last_digest(kept).await);

	let marked = ok(rig
		.kernel
		.mark_digest_sent(
			LastDigest {
				slot: 2_000,
				number: 2,
			},
			vec!["week-0001".to_owned()],
		)
		.await);
	let queued: Vec<String> = ok(rig.kernel.queued_notifications("").await)
		.notifications
		.into_iter()
		.map(|unsent| unsent.id)
		.collect();

	assert_eq!(marked, 0);
	assert_eq!(queued, ["week-0001"]);
	assert_eq!(ok(rig.kernel.last_digest().await), Some(kept));
}

#[tokio::test]
async fn a_refused_notification_waits_longer_each_time_and_leaves_room_for_the_rest() {
	let rig = Rig::new().await;
	rig.propose("ask", "abc").await;
	rig.propose("ask", "def").await;
	let unsent = ok(rig.kernel.unsent_notifications(10).await);
	let first = unsent
		.first()
		.map_or_else(String::new, |unsent| unsent.id.clone());

	let deferred = ok(rig.kernel.defer_notification(&first).await);
	let left = ok(rig.kernel.unsent_notifications(1).await);
	rig.advance(60 * 1000);
	let after_a_minute = ok(rig.kernel.unsent_notifications(10).await);
	ok(rig.kernel.defer_notification(&first).await);
	rig.advance(60 * 1000);
	let one_minute_into_two = ok(rig.kernel.unsent_notifications(10).await);
	rig.advance(60 * 1000);
	let after_two = ok(rig.kernel.unsent_notifications(10).await);

	assert_eq!(unsent.len(), 2);
	assert!(deferred);
	// The one refused steps aside, and the next is handed over in its place
	assert_eq!(left.len(), 1);
	assert!(left.iter().all(|unsent| unsent.id != first));
	assert_eq!(after_a_minute.len(), 2);
	assert_eq!(one_minute_into_two.len(), 1);
	assert_eq!(after_two.len(), 2);
}

#[tokio::test]
async fn a_playbook_its_service_keeps_takes_no_proposal_from_outside_and_no_token_approval() {
	let rig = Rig::new().await;
	let script = Actor::token("agent", "alice");

	let proposed = err(rig
		.kernel
		.propose(SERVICE, proposal("reviewed", "abc"), script.clone())
		.await);
	let outcome = rig.propose("reviewed", "abc").await;
	let id = outcome.decision_id.clone().unwrap_or_default();
	let by_token = err(rig
		.kernel
		.answer(&id, approve(true, Via::Api), script.clone())
		.await);
	let still = ok(rig.kernel.decision(&id).await);
	let in_person = ok(rig
		.kernel
		.answer(&id, approve(true, Via::Page), Actor::user("owner"))
		.await);

	assert!(matches!(
		proposed,
		ActionError::Forbidden("service_only", _)
	));
	assert_eq!(outcome.result, OutcomeKind::NeedsDecision);
	assert!(matches!(by_token, ActionError::Forbidden("page_only", _)));
	// The token's answer recorded and ran nothing: the decision waited for a person
	assert_eq!(still.status, DecisionStatus::Open);
	assert_eq!(still.chosen, None);
	assert_eq!(
		in_person.outcome.map(|outcome| outcome.result),
		Some(OutcomeKind::Succeeded)
	);
	assert_eq!(rig.app.executed(), 1);
}

#[tokio::test]
async fn the_service_approves_its_own_decision_and_anyone_may_decline_one() {
	let rig = Rig::new().await;

	let first = rig.propose("reviewed", "abc").await;
	let second = rig.propose("reviewed", "def").await;
	let (first, second) = (
		first.decision_id.unwrap_or_default(),
		second.decision_id.unwrap_or_default(),
	);
	let elsewhere = err(rig
		.kernel
		.answer_for(
			"other",
			&first,
			approve(true, Via::Page),
			Actor::user("owner"),
		)
		.await);
	let approved = ok(rig
		.kernel
		.answer_for(
			SERVICE,
			&first,
			approve(true, Via::Page),
			Actor::user("owner"),
		)
		.await);
	let declined = ok(rig
		.kernel
		.answer(
			&second,
			Answer {
				choice: DENY.to_owned(),
				remember: None,
				confirmed: false,
				via: Via::Api,
			},
			Actor::token("agent", "alice"),
		)
		.await);

	assert!(matches!(elsewhere, ActionError::NotFound));
	assert_eq!(
		approved.outcome.map(|outcome| outcome.result),
		Some(OutcomeKind::Succeeded)
	);
	assert_eq!(declined.decision.chosen.as_deref(), Some(DENY));
	assert_eq!(rig.app.executed(), 1);
}
