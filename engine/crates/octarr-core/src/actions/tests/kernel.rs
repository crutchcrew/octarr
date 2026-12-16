//! The path of one action and every guard on it.

use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};

use super::super::{
	ActionError, Actor, Authority, Class, HandlerError, Limits, Mode, OutcomeKind, PermitRefusal,
	PlaybookMode, PreCheck, Status, Target, Verified,
};
use super::{App, Rig, SERVICE, START, proposal, replacement, session};
use crate::actions::model::Guard;
use crate::actions::{Budget, UndoRequest};
use crate::auth::Role;
use crate::db::DbError;
use crate::db::testing::{err, ok};

#[tokio::test]
async fn a_fresh_install_observes_and_sends_nothing() {
	let rig = Rig::with(Limits::default(), None).await;

	let outcome = rig.propose("fix", "abc").await;
	let removal = rig.propose("remove", "def").await;

	assert_eq!(outcome.result, OutcomeKind::Shadow);
	assert_eq!(removal.result, OutcomeKind::Shadow);
	assert_eq!(
		rig.status(outcome.action_id.as_deref().unwrap_or_default())
			.await,
		Status::Shadow
	);
	assert_eq!(rig.app.executed(), 0);
	assert_eq!(rig.app.pre_checked.load(Ordering::Acquire), 0);
	assert_eq!(rig.kernel.permits_minted(), 0);
	assert_eq!(ok(rig.kernel.settings().await).mode, Mode::Observe);
}

#[tokio::test]
async fn a_playbook_in_observe_shadows_while_the_rest_acts() {
	let rig = Rig::new().await;
	ok(rig
		.kernel
		.set_playbook_mode(
			SERVICE,
			Some("remove"),
			Some(PlaybookMode::Observe),
			&Actor::user("owner"),
		)
		.await);

	let removal = rig.propose("remove", "abc").await;
	let fix = rig.propose("fix", "abc").await;

	assert_eq!(removal.result, OutcomeKind::Shadow);
	assert_eq!(fix.result, OutcomeKind::Succeeded);
	assert_eq!(rig.app.executed(), 1);
	assert_eq!(rig.kernel.permits_minted(), 1);
	assert!(!rig.app.holds("remove", "abc"));
}

#[tokio::test]
async fn a_playbook_that_starts_in_observe_shadows_until_the_owner_sets_its_mode() {
	let rig = Rig::new().await;

	let first = rig.propose("cautious", "abc").await;
	let listed = ok(rig.kernel.settings().await)
		.playbooks
		.into_iter()
		.find(|view| view.playbook == "cautious")
		.map(|view| (view.mode, view.own));
	ok(rig
		.kernel
		.set_playbook_mode(
			SERVICE,
			Some("cautious"),
			Some(PlaybookMode::Auto),
			&Actor::user("owner"),
		)
		.await);
	let second = rig.propose("cautious", "def").await;

	assert_eq!(first.result, OutcomeKind::Shadow);
	assert_eq!(listed, Some((PlaybookMode::Observe, None)));
	assert_eq!(second.result, OutcomeKind::Succeeded);
	assert_eq!(rig.app.executed(), 1);
}

#[tokio::test]
async fn a_service_mode_does_not_enable_a_playbook_that_starts_in_observe() {
	let rig = Rig::new().await;
	ok(rig
		.kernel
		.set_playbook_mode(
			SERVICE,
			None,
			Some(PlaybookMode::Auto),
			&Actor::user("owner"),
		)
		.await);

	let outcome = rig.propose("cautious", "abc").await;

	assert_eq!(outcome.result, OutcomeKind::Shadow);
	assert_eq!(rig.app.executed(), 0);
}

#[tokio::test]
async fn a_playbook_switched_off_is_blocked() {
	let rig = Rig::new().await;
	ok(rig
		.kernel
		.set_playbook_mode(
			SERVICE,
			Some("fix"),
			Some(PlaybookMode::Off),
			&Actor::user("owner"),
		)
		.await);

	let outcome = rig.propose("fix", "abc").await;

	assert_eq!(outcome.result, OutcomeKind::Blocked);
	assert_eq!(outcome.guard.as_deref(), Some("off"));
	assert_eq!(rig.app.executed(), 0);
}

#[tokio::test]
async fn an_unknown_playbook_is_refused_and_records_nothing() {
	let rig = Rig::new().await;

	let refused = err(rig
		.kernel
		.propose(
			SERVICE,
			proposal("delete-everything", "x"),
			Actor::playbook(),
		)
		.await);
	let unknown = err(rig
		.kernel
		.set_playbook_mode(
			"nobody",
			None,
			Some(PlaybookMode::Auto),
			&Actor::user("owner"),
		)
		.await);

	assert!(matches!(refused, ActionError::UnknownPlaybook(_)));
	assert!(matches!(unknown, ActionError::UnknownPlaybook(_)));
	assert_eq!(rig.count("SELECT count(*) FROM action_ledger").await, 0);
}

#[tokio::test]
async fn the_row_is_written_before_the_call_and_done_means_read_back() {
	let rig = Rig::new().await;

	let outcome = rig.propose("fix", "abc").await;
	let id = outcome.action_id.clone().unwrap_or_default();
	let row = ok(rig.kernel.action(&id).await);

	assert_eq!(outcome.result, OutcomeKind::Succeeded);
	// The call found its own row in the ledger, moved on to executing before the app was called
	assert_eq!(
		*rig.app
			.row_during_call
			.lock()
			.unwrap_or_else(PoisonError::into_inner),
		vec!["executing".to_owned()]
	);
	assert_eq!(rig.app.pre_checked.load(Ordering::Acquire), 1);
	assert_eq!(rig.app.verified.load(Ordering::Acquire), 1);
	assert_eq!(row.status, Status::Succeeded);
	assert_eq!(row.result.as_deref(), Some("read back"));
	assert_eq!(row.completed_at, Some(START));
	assert!(row.undoable);
	assert_eq!(rig.kernel.permits_minted(), 1);
}

#[tokio::test]
async fn a_change_the_read_back_does_not_find_fails() {
	let rig = Rig::new().await;
	rig.app
		.set_verdict(Some(Ok(Verified::Missing("still queued".to_owned()))));

	let outcome = rig.propose("fix", "abc").await;
	let row = ok(rig
		.kernel
		.action(outcome.action_id.as_deref().unwrap_or_default())
		.await);

	assert_eq!(outcome.result, OutcomeKind::Failed);
	assert_eq!(row.status, Status::Failed);
	assert_eq!(row.guard_reason.as_deref(), Some("post_check"));
}

#[tokio::test]
async fn the_pre_check_stops_an_action_whose_state_is_gone() {
	let rig = Rig::new().await;
	rig.app
		.set_pre_check(Some(PreCheck::Refuse("the download finished".to_owned())));

	let refused = rig.propose("fix", "a").await;

	rig.app
		.set_pre_check(Some(PreCheck::AlreadyDone("already searched".to_owned())));
	let done = rig.propose("fix", "b").await;

	assert_eq!(refused.result, OutcomeKind::Blocked);
	assert_eq!(refused.guard.as_deref(), Some("pre_check"));
	assert_eq!(done.result, OutcomeKind::AlreadyDone);
	assert_eq!(
		rig.status(done.action_id.as_deref().unwrap_or_default())
			.await,
		Status::Succeeded
	);
	assert_eq!(rig.app.executed(), 0);
	assert_eq!(rig.kernel.permits_minted(), 0);
}

#[tokio::test]
async fn a_pattern_or_everything_is_refused_before_anything_is_recorded() {
	let rig = Rig::new().await;

	for id in [
		"*", "all", "ALL", "every", "S01*", "show.*", "a?c", "%", "", "  ", "[ab]",
	] {
		let refused = err(rig
			.kernel
			.propose(SERVICE, proposal("remove", id), Actor::playbook())
			.await);

		assert!(matches!(refused, ActionError::NotConcrete(_)), "{id:?}");
	}

	// What a rule would cover comes from the handler, and must be one thing too
	let scoped = proposal("fix", "abc").params(serde_json::json!({ "series": "*" }));
	let refused_scope = err(rig.kernel.propose(SERVICE, scoped, Actor::playbook()).await);
	let mut bad_kind = proposal("fix", "abc");
	bad_kind.target.kind = "Download; DROP".to_owned();
	let refused_kind = err(rig
		.kernel
		.propose(SERVICE, bad_kind, Actor::playbook())
		.await);

	assert!(matches!(refused_scope, ActionError::NotConcrete(_)));
	assert!(matches!(refused_kind, ActionError::NotConcrete(_)));
	assert_eq!(rig.count("SELECT count(*) FROM action_ledger").await, 0);
	assert_eq!(rig.app.executed(), 0);
}

#[tokio::test]
async fn a_list_with_one_pattern_in_it_is_refused_whole() {
	let rig = Rig::new().await;
	let items = vec![
		proposal("remove", "a"),
		proposal("remove", "b*"),
		proposal("remove", "c"),
	];

	let refused = err(rig
		.kernel
		.propose_each(
			SERVICE,
			items,
			&Actor::token("tok1", "owner"),
			Authority::FULL,
		)
		.await);

	assert!(matches!(refused, ActionError::NotConcrete(_)));
	assert_eq!(rig.count("SELECT count(*) FROM action_ledger").await, 0);
}

#[tokio::test]
async fn a_list_is_proposed_item_by_item_and_the_eleventh_a2_in_an_hour_is_blocked() {
	let rig = Rig::new().await;
	let items = (1..=12)
		.map(|n| proposal("tidy", &format!("hash{n}")))
		.collect();

	let outcomes = ok(rig
		.kernel
		.propose_each(
			SERVICE,
			items,
			&Actor::token("tok1", "owner"),
			Authority::FULL,
		)
		.await);
	let results: Vec<OutcomeKind> = outcomes.iter().map(|outcome| outcome.result).collect();

	assert_eq!(results[..10], [OutcomeKind::Succeeded; 10]);
	assert_eq!(results[10..], [OutcomeKind::Blocked; 2]);
	assert_eq!(outcomes[10].guard.as_deref(), Some("blast_radius"));
	assert_eq!(rig.app.executed(), 10);
	assert_eq!(rig.kernel.permits_minted(), 10);
	// Each item has a row of its own, and every row carries the token's id
	assert_eq!(
		rig.count(
			"SELECT count(*) FROM action_ledger WHERE actor_kind = 'token' AND actor_id = 'tok1'"
		)
		.await,
		12
	);
	assert_eq!(
		rig.count("SELECT count(*) FROM action_ledger WHERE guard_reason = 'blast_radius'")
			.await,
		2
	);
	// A1 has a budget of its own
	assert_eq!(rig.propose("fix", "x").await.result, OutcomeKind::Succeeded);
}

#[tokio::test]
async fn the_hourly_budget_rolls_and_the_daily_one_holds() {
	let limits = Limits {
		a2: Budget {
			per_hour: 2,
			per_day: 3,
		},
		..Limits::default()
	};
	let rig = Rig::with(limits, Some(Mode::Auto)).await;

	assert_eq!(
		rig.propose("tidy", "a").await.result,
		OutcomeKind::Succeeded
	);
	assert_eq!(
		rig.propose("tidy", "b").await.result,
		OutcomeKind::Succeeded
	);
	assert_eq!(rig.propose("tidy", "c").await.result, OutcomeKind::Blocked);
	rig.advance(61 * 60_000);
	assert_eq!(
		rig.propose("tidy", "d").await.result,
		OutcomeKind::Succeeded
	);
	rig.advance(61 * 60_000);
	let daily = rig.propose("tidy", "e").await;
	rig.advance(24 * 60 * 60_000);

	assert_eq!(daily.result, OutcomeKind::Blocked);
	assert_eq!(daily.guard.as_deref(), Some("blast_radius"));
	assert_eq!(
		rig.propose("tidy", "f").await.result,
		OutcomeKind::Succeeded
	);
}

#[tokio::test]
async fn a_missing_storage_sentinel_engages_safe_mode_until_an_admin_clears_it() {
	let rig = Rig::new().await;
	ok(rig.kernel.sentinel(true, "/media/.octarr-sentinel").await);
	let before = rig.propose("fix", "a").await;

	ok(rig.kernel.sentinel(false, "/media/.octarr-sentinel").await);
	let outcomes = [
		rig.propose("fix", "b").await,
		rig.propose("tidy", "b").await,
	];
	let engaged = ok(rig.kernel.settings().await).safe_mode;
	let viewer = err(rig.kernel.clear_safe_mode(&session(Role::Viewer)).await);
	let still = rig.propose("fix", "c").await;
	let cleared = ok(rig.kernel.clear_safe_mode(&session(Role::Admin)).await);
	let after = rig.propose("fix", "d").await;

	assert_eq!(before.result, OutcomeKind::Succeeded);
	assert!(
		outcomes
			.iter()
			.all(|outcome| outcome.guard.as_deref() == Some("safe_mode"))
	);
	assert!(engaged.engaged);
	assert_eq!(engaged.engaged_by.as_deref(), Some("kernel"));
	assert!(
		engaged
			.reason
			.unwrap_or_default()
			.contains("/media/.octarr-sentinel")
	);
	assert!(matches!(viewer, ActionError::Forbidden("owner_only", _)));
	assert_eq!(still.guard.as_deref(), Some("safe_mode"));
	assert!(cleared);
	assert_eq!(after.result, OutcomeKind::Succeeded);
	assert_eq!(rig.app.executed(), 2);
}

#[tokio::test]
async fn a_violation_found_by_the_read_back_trips_safe_mode() {
	let rig = Rig::new().await;
	rig.app.set_verdict(Some(Ok(Verified::Violated(
		"a library file disappeared".to_owned(),
	))));

	let outcome = rig.propose("tidy", "a").await;
	rig.app.set_verdict(None);
	let next = rig.propose("fix", "b").await;
	let settings = ok(rig.kernel.settings().await);

	assert_eq!(outcome.result, OutcomeKind::Failed);
	assert!(settings.safe_mode.engaged);
	assert_eq!(next.guard.as_deref(), Some("safe_mode"));
}

#[tokio::test]
async fn an_owner_can_engage_safe_mode_and_shadows_still_record() {
	let rig = Rig::new().await;
	let owner = Actor::user("owner");
	ok(rig
		.kernel
		.engage_safe_mode("checking the disks", &owner)
		.await);
	ok(rig
		.kernel
		.set_playbook_mode(SERVICE, Some("fix"), Some(PlaybookMode::Observe), &owner)
		.await);

	let shadow = rig.propose("fix", "a").await;
	let blocked = rig.propose("retry", "a").await;

	assert_eq!(shadow.result, OutcomeKind::Shadow);
	assert_eq!(blocked.guard.as_deref(), Some("safe_mode"));
	assert_eq!(rig.kernel.permits_minted(), 0);
}

#[tokio::test]
async fn a_crash_after_the_ledger_write_is_read_back_not_sent_again() {
	let rig = Rig::new().await;
	let row = super::super::store::NewRow {
		snapshot: None,
		id: "interrupted-before-the-call".to_owned(),
		service: SERVICE.to_owned(),
		playbook: "fix".to_owned(),
		class: Class::A1,
		actor: Actor::playbook(),
		target: Target::new("download", "abc"),
		description: "fix abc".to_owned(),
		params: serde_json::Value::Null,
		preview: None,
		destructive: false,
		attempt_key: "fake/fix/download/abc".to_owned(),
		undo_of: None,
		decision_id: None,
		approved_by: None,
	};
	// What the admitting transaction leaves when the process dies before the call
	ok(rig
		.db
		.write(move |tx| super::super::store::dispatch(tx, &row, START).map(|_| ()))
		.await);

	// The engine starts again: a new kernel over the same database
	let app = Arc::new(App::default());
	let kernel = Rig::kernel(&rig.db, &rig.clock, &app, Limits::default());
	let recovered = ok(kernel.recover().await);
	let row = ok(kernel.action("interrupted-before-the-call").await);

	assert_eq!(recovered.interrupted, 1);
	assert_eq!(recovered.missing, 1);
	assert_eq!(row.status, Status::Failed);
	assert_eq!(app.executed(), 0);
	assert_eq!(app.verified.load(Ordering::Acquire), 1);
	assert_eq!(kernel.permits_minted(), 0);
}

#[tokio::test]
async fn a_crash_during_the_call_is_read_back_and_found_applied() {
	let rig = Rig::new().await;
	let (entered, started) = tokio::sync::oneshot::channel();
	*rig.app
		.entered
		.lock()
		.unwrap_or_else(PoisonError::into_inner) = Some(entered);
	rig.app.holding.store(true, Ordering::Release);
	let kernel = rig.kernel.clone();

	let call = tokio::spawn(async move {
		kernel
			.propose(SERVICE, proposal("fix", "abc"), Actor::playbook())
			.await
	});
	ok(started.await);
	// The process dies while the app is being called
	call.abort();
	let _ = call.await;
	let status = rig
		.count("SELECT count(*) FROM action_ledger WHERE status = 'executing'")
		.await;

	// The app did apply it; the restarted engine only reads that back
	let app = Arc::new(App::default());
	app.applied
		.lock()
		.unwrap_or_else(PoisonError::into_inner)
		.insert("fix/abc".to_owned());
	let restarted = Rig::kernel(&rig.db, &rig.clock, &app, Limits::default());
	let recovered = ok(restarted.recover().await);

	assert_eq!(status, 1);
	assert_eq!(recovered.interrupted, 1);
	assert_eq!(recovered.landed, 1);
	assert_eq!(app.executed(), 0);
	assert_eq!(
		rig.count("SELECT count(*) FROM action_ledger WHERE status = 'succeeded'")
			.await,
		1
	);
}

#[tokio::test]
async fn an_undo_goes_through_the_same_guards_and_marks_the_original_undone() {
	let rig = Rig::new().await;
	let done = rig.propose("fix", "abc").await;
	let id = done.action_id.clone().unwrap_or_default();
	let owner = Actor::user("owner");

	// In observe mode an undo is a shadow too
	ok(rig.kernel.set_mode(Mode::Observe, &owner).await);
	let shadow = ok(rig
		.kernel
		.undo(&id, owner.clone(), UndoRequest::default())
		.await);
	ok(rig.kernel.set_mode(Mode::Auto, &owner).await);
	let undone = ok(rig
		.kernel
		.undo(&id, owner.clone(), UndoRequest::default())
		.await);
	let again = err(rig
		.kernel
		.undo(&id, owner.clone(), UndoRequest::default())
		.await);
	let undo_row = ok(rig
		.kernel
		.action(undone.action_id.as_deref().unwrap_or_default())
		.await);

	assert_eq!(shadow.result, OutcomeKind::Shadow);
	assert_eq!(undone.result, OutcomeKind::Succeeded);
	assert_eq!(rig.status(&id).await, Status::Undone);
	assert_eq!(undo_row.undo_of.as_deref(), Some(id.as_str()));
	assert_eq!(undo_row.actor, owner);
	assert!(!rig.app.holds("fix", "abc"));
	assert_eq!(rig.app.undone.load(Ordering::Acquire), 1);
	assert!(matches!(again, ActionError::Conflict("not_undoable", _)));
}

#[tokio::test]
async fn an_undo_waits_while_safe_mode_is_engaged() {
	let rig = Rig::new().await;
	let done = rig.propose("fix", "abc").await;
	let id = done.action_id.clone().unwrap_or_default();
	let owner = Actor::user("owner");
	ok(rig.kernel.engage_safe_mode("disk check", &owner).await);

	let blocked = ok(rig.kernel.undo(&id, owner, UndoRequest::default()).await);

	assert_eq!(blocked.guard.as_deref(), Some("safe_mode"));
	assert_eq!(rig.status(&id).await, Status::Succeeded);
	assert_eq!(rig.app.undone.load(Ordering::Acquire), 0);
}

#[tokio::test]
async fn an_a0_report_is_recorded_without_a_permit() {
	let rig = Rig::new().await;
	ok(rig.kernel.register(
		SERVICE,
		"report",
		crate::actions::Playbook::new("Report", Class::A0, super::Fake(Arc::clone(&rig.app))),
	));

	let outcome = rig.propose("report", "a").await;

	assert_eq!(outcome.result, OutcomeKind::Succeeded);
	assert_eq!(rig.kernel.permits_minted(), 0);
	assert_eq!(rig.app.executed(), 0);
}

#[tokio::test]
async fn a_playbook_is_registered_once_under_a_proper_name() {
	let rig = Rig::new().await;
	let playbook =
		|| crate::actions::Playbook::new("Fix", Class::A1, super::Fake(Arc::clone(&rig.app)));

	let twice = err(rig.kernel.register(SERVICE, "fix", playbook()));
	let bad = err(rig.kernel.register(SERVICE, "Fix Everything", playbook()));

	assert!(matches!(twice, ActionError::Invalid(_)));
	assert!(matches!(bad, ActionError::Invalid(_)));
}

#[tokio::test]
async fn the_ledger_is_never_deleted_from_and_moves_only_forward() {
	let rig = Rig::new().await;
	let done = rig.propose("fix", "abc").await;
	let id = done.action_id.clone().unwrap_or_default();

	let attempts = [
		"DELETE FROM action_ledger",
		"UPDATE action_ledger SET status = 'pending'",
		"UPDATE action_ledger SET description = 'something else'",
		"UPDATE action_ledger SET actor_id = 'someone'",
		"UPDATE action_ledger SET params_json = '{}'",
	];

	for sql in attempts {
		let refused = rig
			.db
			.write(move |tx| Ok::<_, DbError>(tx.execute_batch(sql)?))
			.await;

		assert!(refused.is_err(), "{sql}");
	}

	assert_eq!(rig.status(&id).await, Status::Succeeded);
}

#[tokio::test]
async fn a_user_or_token_write_without_an_id_is_refused_by_the_ledger() {
	let rig = Rig::new().await;

	let refused = rig
		.db
		.write(|tx| {
			Ok::<_, DbError>(tx.execute_batch(
				"INSERT INTO action_ledger (id, service, playbook, class, actor_kind, actor_id,
					target_kind, target_id, description, params_json, destructive, status,
					attempt_key, created_at, updated_at)
				VALUES ('x', 'fake', 'fix', 'a1', 'token', NULL, 'download', 'a', 'd', '{}', 0,
					'shadow', 'k', 0, 0)",
			)?)
		})
		.await;

	assert!(refused.is_err());
}

#[tokio::test]
async fn the_settings_show_the_budgets_and_the_playbooks() {
	let rig = Rig::new().await;
	rig.propose("tidy", "a").await;

	let settings = ok(rig.kernel.settings().await);
	let a2 = settings
		.budgets
		.iter()
		.find(|budget| budget.class == Class::A2);

	assert_eq!(settings.mode, Mode::Auto);
	assert_eq!(
		a2.map(|budget| (budget.per_hour, budget.last_hour)),
		Some((10, 1))
	);
	assert_eq!(settings.attempts, 3);
	assert_eq!(settings.playbooks.len(), 15);
	assert!(
		settings
			.playbooks
			.iter()
			.any(|playbook| playbook.playbook == "remove" && playbook.destructive)
	);
	assert!(settings.playbooks.iter().any(|playbook| {
		playbook.playbook == "own" && playbook.service_only && !playbook.in_person
	}));
	assert!(settings.playbooks.iter().any(|playbook| {
		playbook.playbook == "personal" && playbook.in_person && !playbook.service_only
	}));
	// A playbook that starts in observe shows the mode it follows, not the global one
	assert!(settings.playbooks.iter().any(|playbook| {
		playbook.playbook == "fresh"
			&& playbook.mode == PlaybookMode::Observe
			&& playbook.own.is_none()
	}));
}

#[tokio::test]
async fn a_switch_of_a_service_or_a_playbook_only_narrows() {
	let rig = Rig::new().await;
	let owner = Actor::user("owner");
	ok(rig
		.kernel
		.set_playbook_mode(SERVICE, None, Some(PlaybookMode::Observe), &owner)
		.await);
	ok(rig
		.kernel
		.set_playbook_mode(SERVICE, Some("fix"), Some(PlaybookMode::Auto), &owner)
		.await);

	// The playbook's own auto does not go past its service's observe
	assert_eq!(rig.propose("retry", "a").await.result, OutcomeKind::Shadow);
	assert_eq!(rig.propose("fix", "a").await.result, OutcomeKind::Shadow);

	let settings = ok(rig.kernel.settings().await);
	let fix = settings
		.playbooks
		.iter()
		.find(|playbook| playbook.playbook == "fix");

	assert_eq!(fix.map(|fix| fix.mode), Some(PlaybookMode::Observe));
	assert_eq!(fix.and_then(|fix| fix.own), Some(PlaybookMode::Auto));
	assert_eq!(
		fix.and_then(|fix| fix.service_mode),
		Some(PlaybookMode::Observe)
	);
	assert_eq!(rig.app.executed(), 0);
}

#[tokio::test]
async fn observe_writes_nothing_whatever_a_playbook_switch_says() {
	let rig = Rig::new().await;
	let owner = Actor::user("owner");
	ok(rig.kernel.set_mode(Mode::Observe, &owner).await);
	ok(rig
		.kernel
		.set_playbook_mode(SERVICE, None, Some(PlaybookMode::Auto), &owner)
		.await);
	ok(rig
		.kernel
		.set_playbook_mode(SERVICE, Some("remove"), Some(PlaybookMode::Auto), &owner)
		.await);

	let outcomes = [
		rig.propose("fix", "a").await,
		rig.propose("remove", "a").await,
		rig.propose("tidy", "a").await,
	];

	assert!(
		outcomes
			.iter()
			.all(|outcome| outcome.result == OutcomeKind::Shadow)
	);
	assert_eq!(rig.app.executed(), 0);
	assert_eq!(rig.kernel.permits_minted(), 0);
}

#[tokio::test]
async fn assist_runs_a1_and_asks_for_a2_and_auto_runs_both() {
	let rig = Rig::new().await;
	let owner = Actor::user("owner");
	ok(rig.kernel.set_mode(Mode::Assist, &owner).await);

	let a1 = rig.propose("fix", "a").await;
	let a2 = rig.propose("tidy", "a").await;
	let a3 = rig.propose("ask", "a").await;
	ok(rig.kernel.set_mode(Mode::Auto, &owner).await);
	let auto_a2 = rig.propose("tidy", "b").await;
	let auto_a3 = rig.propose("ask", "b").await;
	// A playbook switched to assist under the global auto asks for its A2 again
	ok(rig
		.kernel
		.set_playbook_mode(SERVICE, Some("tidy"), Some(PlaybookMode::Assist), &owner)
		.await);
	let narrowed = rig.propose("tidy", "c").await;

	assert_eq!(a1.result, OutcomeKind::Succeeded);
	assert_eq!(a2.result, OutcomeKind::NeedsDecision);
	assert_eq!(a3.result, OutcomeKind::NeedsDecision);
	assert_eq!(auto_a2.result, OutcomeKind::Succeeded);
	assert_eq!(auto_a3.result, OutcomeKind::NeedsDecision);
	assert_eq!(narrowed.result, OutcomeKind::NeedsDecision);
	assert_eq!(rig.app.executed(), 2);
}

#[tokio::test]
async fn a_new_playbook_observes_until_the_owner_gives_it_a_mode_of_its_own() {
	let rig = Rig::new().await;
	let owner = Actor::user("owner");

	let before = rig.propose("fresh", "a").await;
	ok(rig
		.kernel
		.set_playbook_mode(SERVICE, Some("fresh"), Some(PlaybookMode::Auto), &owner)
		.await);
	let after = rig.propose("fresh", "b").await;

	assert_eq!(before.result, OutcomeKind::Shadow);
	assert_eq!(after.result, OutcomeKind::Succeeded);
	assert_eq!(rig.app.executed(), 1);
}

#[tokio::test]
async fn a_call_that_never_left_fails_and_a_read_back_that_cannot_tell_is_read_again() {
	let rig = Rig::new().await;
	rig.app.refuse.store(true, Ordering::Release);

	let failed = rig.propose("fix", "a").await;

	rig.app.refuse.store(false, Ordering::Release);
	rig.app.set_verdict(Some(Err(HandlerError::new("timeout"))));
	let unverified = rig.propose("fix", "b").await;
	let id = unverified.action_id.clone().unwrap_or_default();
	let before = rig.status(&id).await;
	rig.app.set_verdict(None);
	let reverified = ok(rig.kernel.reverify().await);

	assert_eq!(failed.result, OutcomeKind::Failed);
	assert_eq!(
		rig.status(failed.action_id.as_deref().unwrap_or_default())
			.await,
		Status::Failed
	);
	assert_eq!(unverified.result, OutcomeKind::Unverified);
	assert_eq!(before, Status::NeedsReverify);
	assert_eq!(reverified.landed, 1);
	assert_eq!(rig.status(&id).await, Status::Succeeded);
	// Read again, never sent again
	assert_eq!(rig.app.executed(), 2);
}

#[tokio::test]
async fn a_call_that_may_have_reached_the_app_is_read_back_not_failed() {
	let rig = Rig::new().await;
	rig.app.uncertain.store(true, Ordering::Release);

	let outcome = rig.propose("fix", "a").await;
	let id = outcome.action_id.clone().unwrap_or_default();
	let row = ok(rig.kernel.action(&id).await);
	// The app did apply it, whatever the connection said
	rig.app
		.applied
		.lock()
		.unwrap_or_else(PoisonError::into_inner)
		.insert("fix/a".to_owned());
	let reverified = ok(rig.kernel.reverify().await);

	assert_eq!(outcome.result, OutcomeKind::Unverified);
	assert_eq!(row.status, Status::NeedsReverify);
	assert_eq!(row.guard_reason.as_deref(), Some("call"));
	assert_eq!(reverified.landed, 1);
	assert_eq!(rig.status(&id).await, Status::Succeeded);
	// What changes it back was kept before the call went out
	assert!(ok(rig.kernel.action(&id).await).undoable);
	assert_eq!(rig.app.executed(), 1);
}

#[tokio::test]
async fn the_snapshot_is_in_the_ledger_before_the_call_goes_out() {
	let rig = Rig::new().await;
	rig.app.holding.store(true, Ordering::Release);
	let (entered, started) = tokio::sync::oneshot::channel();
	*rig.app
		.entered
		.lock()
		.unwrap_or_else(PoisonError::into_inner) = Some(entered);
	let kernel = rig.kernel.clone();

	let call = tokio::spawn(async move {
		kernel
			.propose(SERVICE, proposal("fix", "abc"), Actor::playbook())
			.await
	});
	ok(started.await);
	let during = rig
		.count(
			"SELECT count(*) FROM action_ledger WHERE status = 'executing' AND dispatched = 1
				AND undo_payload_json = '{\"before\":\"fix/abc\"}'",
		)
		.await;
	rig.app.hold.notify_one();
	let outcome = ok(ok(call.await));

	assert_eq!(during, 1);
	assert_eq!(outcome.result, OutcomeKind::Succeeded);
}

#[tokio::test]
async fn the_attempt_cap_stops_a_loop_on_one_target_until_the_owner_resets_it() {
	let rig = Rig::new().await;
	rig.app.set_verdict(Some(Ok(Verified::Missing(
		"the search found nothing".to_owned(),
	))));

	for _ in 0..3 {
		assert_eq!(
			rig.propose("retry", "episode-1").await.result,
			OutcomeKind::Failed
		);
	}

	let capped = rig.propose("retry", "episode-1").await;
	let other = rig.propose("retry", "episode-2").await;
	// The cap does not lapse with time: a day later it still holds, and the owner is told once
	rig.advance(24 * 60 * 60_000 + 1);
	let next_day = rig.propose("retry", "episode-1").await;
	let told = rig
		.count("SELECT count(*) FROM decisions WHERE class = 'esc' AND status = 'open'")
		.await;
	let decision = ok(rig
		.kernel
		.decision(capped.decision_id.as_deref().unwrap_or_default())
		.await);

	assert_eq!(capped.result, OutcomeKind::Blocked);
	assert_eq!(capped.guard.as_deref(), Some("attempt_cap"));
	assert_eq!(other.result, OutcomeKind::Failed);
	assert_eq!(next_day.guard.as_deref(), Some("attempt_cap"));
	assert_eq!(next_day.decision_id, capped.decision_id);
	assert_eq!(told, 1);
	assert_eq!(decision.class, Class::Esc);
	assert!(decision.choices.iter().all(|choice| !choice.executes));
	assert_eq!(rig.app.executed(), 4);

	// Only an admin on the decisions page lets it try again: never a token, never the API
	let by_token = err(rig
		.kernel
		.answer(
			&decision.id,
			crate::actions::Answer {
				choice: crate::actions::RESET_ATTEMPTS.to_owned(),
				remember: None,
				confirmed: false,
				via: crate::actions::Via::Api,
			},
			Actor::token("approver", "ops-bot"),
		)
		.await);
	let by_api = err(rig
		.kernel
		.answer(
			&decision.id,
			crate::actions::Answer {
				choice: crate::actions::RESET_ATTEMPTS.to_owned(),
				remember: None,
				confirmed: false,
				via: crate::actions::Via::Api,
			},
			Actor::user("owner"),
		)
		.await);
	assert!(matches!(by_token, ActionError::Forbidden("page_only", _)));
	assert!(matches!(by_api, ActionError::Forbidden("page_only", _)));

	// The owner starts the count again
	ok(rig
		.kernel
		.answer(
			&decision.id,
			crate::actions::Answer {
				choice: crate::actions::RESET_ATTEMPTS.to_owned(),
				remember: None,
				confirmed: false,
				via: crate::actions::Via::Page,
			},
			Actor::user("owner"),
		)
		.await);
	rig.app.set_verdict(None);
	let reset = rig.propose("retry", "episode-1").await;

	assert_eq!(reset.result, OutcomeKind::Succeeded);
	assert_eq!(rig.app.executed(), 5);
}

#[tokio::test]
async fn a_target_that_recovered_starts_its_count_again() {
	let rig = Rig::new().await;
	rig.app
		.set_verdict(Some(Ok(Verified::Missing("not yet".to_owned()))));
	rig.propose("retry", "e").await;
	rig.propose("retry", "e").await;
	rig.app.set_verdict(None);
	let landed = rig.propose("retry", "e").await;
	rig.app
		.set_verdict(Some(Ok(Verified::Missing("again".to_owned()))));
	rig.advance(1);

	let mut later = Vec::new();
	for _ in 0..4 {
		later.push(rig.propose("retry", "e").await.result);
		rig.advance(1);
	}

	assert_eq!(landed.result, OutcomeKind::Succeeded);
	assert_eq!(
		later,
		[
			OutcomeKind::Failed,
			OutcomeKind::Failed,
			OutcomeKind::Failed,
			OutcomeKind::Blocked
		]
	);
}

#[tokio::test]
async fn what_was_found_done_or_blocked_spends_no_budget_and_no_attempt() {
	let limits = Limits {
		a1: Budget {
			per_hour: 2,
			per_day: 2,
		},
		..Limits::default()
	};
	let rig = Rig::with(limits, Some(Mode::Auto)).await;
	rig.app
		.set_pre_check(Some(PreCheck::AlreadyDone("it is so".to_owned())));

	for n in 0..5 {
		assert_eq!(
			rig.propose("retry", &format!("e{n}")).await.result,
			OutcomeKind::AlreadyDone
		);
	}

	rig.app.set_pre_check(None);
	let owner = Actor::user("owner");
	ok(rig.kernel.engage_safe_mode("check", &owner).await);
	for _ in 0..5 {
		assert_eq!(
			rig.propose("retry", "e9").await.guard.as_deref(),
			Some("safe_mode")
		);
	}
	ok(rig.kernel.clear_safe_mode(&session(Role::Admin)).await);

	assert_eq!(
		rig.propose("retry", "e9").await.result,
		OutcomeKind::Succeeded
	);
	assert_eq!(rig.propose("fix", "x").await.result, OutcomeKind::Succeeded);
	assert_eq!(
		rig.propose("fix", "y").await.guard.as_deref(),
		Some("blast_radius")
	);
}

#[tokio::test]
async fn an_outage_stops_removals_and_retries_and_accrues_no_strikes() {
	let rig = Rig::new().await;
	ok(rig
		.kernel
		.outage("downloads/vpn", Some("the tunnel is down"))
		.await);

	let removal = rig.propose("tidy", "a").await;
	let mut retries = Vec::new();
	for _ in 0..4 {
		retries.push(rig.propose("retry", "e1").await.guard);
	}
	let fix = rig.propose("fix", "a").await;
	let paused = ok(rig.kernel.outage_active().await);
	let listed = ok(rig.kernel.settings().await).outages;
	ok(rig.kernel.outage("downloads/vpn", None).await);
	let after = rig.propose("retry", "e1").await;

	assert_eq!(removal.result, OutcomeKind::Blocked);
	assert_eq!(removal.guard.as_deref(), Some("outage"));
	assert!(
		retries
			.iter()
			.all(|guard| guard.as_deref() == Some("outage"))
	);
	// A non-destructive A1 action that is no retry is not held
	assert_eq!(fix.result, OutcomeKind::Succeeded);
	assert!(paused);
	assert_eq!(listed.len(), 1);
	assert_eq!(listed[0].source, "downloads/vpn");
	// Four blocked tries were no strikes: the cap of three still has room
	assert_eq!(after.result, OutcomeKind::Succeeded);
	assert!(!ok(rig.kernel.outage_active().await));
}

/// What becomes of an action of `playbook` whose pre-check is still reading the app when
/// `change` happens.
async fn changed_during_the_pre_check(
	playbook: &str,
	change: impl AsyncFnOnce(&Rig),
) -> (Rig, crate::actions::Outcome) {
	let rig = Rig::new().await;
	let started = rig.app.hold_pre_check();
	let kernel = rig.kernel.clone();
	let proposed = proposal(playbook, "abc");
	let mut call =
		tokio::spawn(async move { kernel.propose(SERVICE, proposed, Actor::playbook()).await });

	// A run that never reaches its pre-check ends here, and the test says so, rather than hangs
	tokio::select! {
		entered = started => ok(entered),
		ended = &mut call => panic!("the run ended before its pre-check: {ended:?}"),
	}
	change(&rig).await;
	rig.app.pre_check_hold.notify_one();
	let outcome = ok(ok(call.await));

	(rig, outcome)
}

#[tokio::test]
async fn an_outage_said_during_the_pre_check_stops_the_call() {
	let (rig, outcome) = changed_during_the_pre_check("tidy", async |rig| {
		ok(rig.kernel.outage("app:client", Some("unreachable")).await);
	})
	.await;

	assert_eq!(outcome.guard.as_deref(), Some("outage"));
	assert_eq!(rig.app.executed(), 0);
	assert_eq!(rig.kernel.permits_minted(), 0);
	// The blocked row is no attempt and spends no budget
	assert_eq!(
		rig.count("SELECT count(*) FROM action_ledger WHERE dispatched = 1")
			.await,
		0
	);
}

#[tokio::test]
async fn observe_set_during_the_pre_check_stops_the_call() {
	let (rig, outcome) = changed_during_the_pre_check("fix", async |rig| {
		ok(rig
			.kernel
			.set_mode(Mode::Observe, &Actor::user("owner"))
			.await);
	})
	.await;

	assert_eq!(outcome.result, OutcomeKind::Shadow);
	assert_eq!(rig.app.executed(), 0);
	assert_eq!(rig.kernel.permits_minted(), 0);
}

#[tokio::test]
async fn safe_mode_engaged_during_the_pre_check_stops_the_call() {
	let (rig, outcome) = changed_during_the_pre_check("fix", async |rig| {
		ok(rig.kernel.sentinel(false, "/media/.sentinel").await);
	})
	.await;

	assert_eq!(outcome.guard.as_deref(), Some("safe_mode"));
	assert_eq!(rig.app.executed(), 0);
}

#[tokio::test]
async fn the_permit_covers_the_one_target_and_the_requests_its_playbook_said() {
	let rig = Rig::new().await;

	rig.propose("fix", "abc").await;
	let seen = rig
		.app
		.permits
		.lock()
		.unwrap_or_else(PoisonError::into_inner)
		.clone();

	// It allows its own operation at its own app and target, nothing else, and one request
	assert_eq!(
		seen,
		vec![super::PermitSeen {
			own: Ok(()),
			other_target: Err(PermitRefusal::Target),
			other_operation: Err(PermitRefusal::Operation),
			other_app: Err(PermitRefusal::App),
			remaining: 1,
		}]
	);
}

#[tokio::test]
async fn what_a_replacement_replaces_is_read_from_the_app_and_decides_its_class() {
	let rig = Rig::new().await;

	// A transfer with a recycle bin runs as its playbook's A1
	let transfer = rig.propose("replace", "a").await;
	// A file of the library waits for the owner, confirmed on the page
	rig.app
		.set_replacements(vec![Ok(replacement("file", true))]);
	let file = rig.propose("replace", "b").await;
	// So does what can't be brought back
	rig.app
		.set_replacements(vec![Ok(replacement("transfer", false))]);
	let gone = rig.propose("replace", "c").await;
	// And what can't be read
	rig.app
		.set_replacements(vec![Err(HandlerError::new("the app timed out"))]);
	let unread = rig.propose("replace", "d").await;
	// A downgrade is refused outright
	let mut worse = replacement("transfer", true);
	worse.downgrade = true;
	rig.app.set_replacements(vec![Ok(worse)]);
	let downgrade = rig.propose("replace", "e").await;

	let row = ok(rig
		.kernel
		.action(transfer.action_id.as_deref().unwrap_or_default())
		.await);
	let decision = ok(rig
		.kernel
		.decision(file.decision_id.as_deref().unwrap_or_default())
		.await);

	assert_eq!(transfer.result, OutcomeKind::Succeeded);
	assert_eq!(row.class, Class::A1);
	assert_eq!(row.preview, Some(replacement("transfer", true).preview()));
	// What a recycle bin brings back is not destroyed
	assert!(!row.destructive);
	assert_eq!(file.result, OutcomeKind::NeedsDecision);
	assert_eq!(decision.class, Class::A3);
	assert!(!decision.one_tap_allowed);
	assert!(decision.choices.iter().any(|choice| choice.destructive));
	assert!(decision.summary.contains("file of the library"));
	assert_eq!(decision.preview, Some(replacement("file", true).preview()));
	assert_eq!(gone.result, OutcomeKind::NeedsDecision);
	// Nothing is asked about a read that failed: there is nothing to approve
	assert_eq!(unread.result, OutcomeKind::Blocked);
	assert_eq!(unread.guard.as_deref(), Some("pre_check"));
	assert_eq!(downgrade.result, OutcomeKind::Blocked);
	assert_eq!(downgrade.guard.as_deref(), Some("no_downgrade"));
	assert_eq!(rig.app.executed(), 1);
}

#[tokio::test]
async fn a_replacement_list_that_changes_while_it_is_checked_is_not_sent() {
	let rig = Rig::new().await;
	let mut more = replacement("transfer", true);
	more.replaces.push(crate::actions::Replaced {
		kind: "transfer".to_owned(),
		name: "another".to_owned(),
		size: None,
	});
	rig.app
		.set_replacements(vec![Ok(replacement("transfer", true)), Ok(more)]);

	let outcome = rig.propose("replace", "a").await;

	assert_eq!(outcome.guard.as_deref(), Some("pre_check"));
	assert_eq!(rig.app.executed(), 0);
}

#[tokio::test]
async fn a_proposal_that_claims_its_own_preview_or_scope_is_refused() {
	let previewed = serde_json::json!({
		"playbook": "replace",
		"target": { "kind": "download", "id": "a" },
		"description": "replace a",
		"preview": { "replaces": [], "verified": true },
	});
	let scoped = serde_json::json!({
		"playbook": "fix",
		"target": { "kind": "download", "id": "a" },
		"description": "fix a",
		"scope": { "kind": "series", "id": "all-of-them" },
	});

	assert!(serde_json::from_value::<crate::actions::Proposal>(previewed).is_err());
	assert!(serde_json::from_value::<crate::actions::Proposal>(scoped).is_err());
}

#[tokio::test]
async fn an_escalation_tells_the_owner_and_never_mints_a_permit() {
	let rig = Rig::new().await;

	let first = rig.propose("escalate", "disk").await;
	let again = rig.propose("escalate", "disk").await;
	let decision = ok(rig
		.kernel
		.decision(first.decision_id.as_deref().unwrap_or_default())
		.await);

	assert_eq!(first.result, OutcomeKind::Escalated);
	assert_eq!(first.guard.as_deref(), Some("escalation"));
	assert_eq!(again.decision_id, first.decision_id);
	assert_eq!(decision.class, Class::Esc);
	assert_eq!(decision.default_choice, crate::actions::ACKNOWLEDGE);
	assert!(decision.choices.iter().all(|choice| !choice.executes));
	assert_eq!(rig.app.executed(), 0);
	assert_eq!(rig.app.pre_checked.load(Ordering::Acquire), 0);
	assert_eq!(rig.kernel.permits_minted(), 0);
}

#[tokio::test]
async fn a_batch_naming_more_than_a_tenth_of_the_library_pauses_before_any_item() {
	let rig = Rig::new().await;
	rig.app.set_library(Some(40));
	let items = (1..=5)
		.map(|n| proposal("fix", &format!("item{n}")))
		.collect();
	let fewer = (1..=4)
		.map(|n| proposal("fix", &format!("other{n}")))
		.collect();

	let refused = err(rig
		.kernel
		.propose_each(SERVICE, items, &Actor::playbook(), Authority::FULL)
		.await);
	let ledger = rig.count("SELECT count(*) FROM action_ledger").await;
	let told = rig
		.count("SELECT count(*) FROM decisions WHERE class = 'esc'")
		.await;
	let allowed = ok(rig
		.kernel
		.propose_each(SERVICE, fewer, &Actor::playbook(), Authority::FULL)
		.await);

	assert!(matches!(
		refused,
		ActionError::Conflict("library_blast_radius", _)
	));
	assert_eq!(ledger, 0);
	assert_eq!(told, 1);
	assert_eq!(allowed.len(), 4);
	assert_eq!(rig.app.executed(), 4);
}

#[tokio::test]
async fn a_list_is_checked_as_it_would_be_proposed_and_nothing_is_written() {
	let rig = Rig::new().await;
	rig.app.set_library(Some(40));
	let over: Vec<_> = (1..=5)
		.map(|n| proposal("fix", &format!("item{n}")))
		.collect();
	let long: Vec<_> = (1..=51)
		.map(|n| proposal("fix", &format!("long{n}")))
		.collect();
	let fewer: Vec<_> = (1..=4)
		.map(|n| proposal("fix", &format!("other{n}")))
		.collect();

	let too_much = err(rig
		.kernel
		.check_each(SERVICE, &over, &Actor::playbook())
		.await);
	let too_long = err(rig
		.kernel
		.check_each(SERVICE, &long, &Actor::playbook())
		.await);
	ok(rig
		.kernel
		.check_each(SERVICE, &fewer, &Actor::playbook())
		.await);
	let written = rig
		.count("SELECT (SELECT count(*) FROM action_ledger) + (SELECT count(*) FROM decisions)")
		.await;

	assert!(matches!(
		too_much,
		ActionError::Conflict("library_blast_radius", _)
	));
	assert!(matches!(too_long, ActionError::Invalid(_)));
	assert_eq!(written, 0);
	assert_eq!(rig.app.executed(), 0);
}

#[tokio::test]
async fn an_undo_reads_the_app_first_and_two_at_once_run_one() {
	let rig = Rig::new().await;
	let owner = Actor::user("owner");
	let done = rig.propose("fix", "abc").await;
	let id = done.action_id.clone().unwrap_or_default();
	let other = rig.propose("fix", "def").await;
	let other_id = other.action_id.clone().unwrap_or_default();

	// Two undos of one action at once: the first holds in its pre-check while the second asks
	let started = rig.app.hold_pre_check();
	let kernel = rig.kernel.clone();
	let (undo_id, by) = (id.clone(), owner.clone());
	let first =
		tokio::spawn(async move { kernel.undo(&undo_id, by, UndoRequest::default()).await });
	ok(started.await);
	let second = rig
		.kernel
		.undo(&id, owner.clone(), UndoRequest::default())
		.await;
	rig.app.pre_check_hold.notify_one();
	let first = ok(first.await);

	// The app no longer holds what the other action left: its undo refuses to overwrite that
	rig.app
		.applied
		.lock()
		.unwrap_or_else(PoisonError::into_inner)
		.remove("fix/def");
	let stale = ok(rig
		.kernel
		.undo(&other_id, owner, UndoRequest::default())
		.await);

	let succeeded = [&first, &second]
		.iter()
		.filter(|outcome| {
			outcome
				.as_ref()
				.is_ok_and(|outcome| outcome.result == OutcomeKind::Succeeded)
		})
		.count();

	assert_eq!(succeeded, 1);
	assert_eq!(rig.app.undone.load(Ordering::Acquire), 1);
	assert_eq!(
		rig.count(
			"SELECT count(*) FROM action_ledger WHERE undo_of IS NOT NULL AND dispatched = 1"
		)
		.await,
		1
	);
	assert_eq!(rig.status(&id).await, Status::Undone);
	assert_eq!(stale.guard.as_deref(), Some("pre_check"));
	assert_eq!(rig.status(&other_id).await, Status::Succeeded);
}

#[cfg(feature = "e2e-rehearsal")]
#[tokio::test]
async fn a_rehearsal_runs_and_is_undone_through_its_own_pre_check() {
	let rig = Rig::new().await;
	ok(super::super::register_rehearsal(&rig.kernel));

	let first = ok(rig
		.kernel
		.propose(
			super::super::CORE_SERVICE,
			proposal("rehearse-a1", "one"),
			Actor::user("owner"),
		)
		.await);
	let undone = ok(rig
		.kernel
		.undo(
			first.action_id.as_deref().unwrap_or_default(),
			Actor::user("owner"),
			UndoRequest::default(),
		)
		.await);
	let again = ok(rig
		.kernel
		.propose(
			super::super::CORE_SERVICE,
			proposal("rehearse-a1", "one"),
			Actor::user("owner"),
		)
		.await);

	assert_eq!(first.result, OutcomeKind::Succeeded);
	// The undo's pre-check looks for what it takes back, so it is sent rather than found done
	assert_eq!(undone.result, OutcomeKind::Succeeded);
	assert_eq!(again.result, OutcomeKind::Succeeded);
}

#[tokio::test]
async fn a_batch_of_one_pauses_when_one_is_more_than_a_tenth_of_the_library() {
	let rig = Rig::new().await;
	rig.app.set_library(Some(9));
	let one = || vec![proposal("fix", "a")];

	let nine = err(rig
		.kernel
		.propose_each(SERVICE, one(), &Actor::playbook(), Authority::FULL)
		.await);
	rig.app.set_library(Some(10));
	let ten = ok(rig
		.kernel
		.propose_each(SERVICE, one(), &Actor::playbook(), Authority::FULL)
		.await);

	// One of nine is more than a tenth; one of ten is not
	assert!(matches!(
		nine,
		ActionError::Conflict("library_blast_radius", _)
	));
	assert_eq!(ten[0].result, OutcomeKind::Succeeded);
	assert_eq!(rig.app.executed(), 1);
}

#[tokio::test]
async fn what_destroys_something_waits_for_the_owner_whatever_its_class_and_the_mode() {
	let rig = Rig::new().await;
	ok(rig.kernel.register(
		SERVICE,
		"purge",
		crate::actions::Playbook::new("Purge", Class::A1, super::Fake(Arc::clone(&rig.app)))
			.destructive(),
	));

	let a1 = rig.propose("purge", "a").await;
	let a2 = rig.propose("remove", "a").await;
	// What a recycle bin brings back is not destroyed, and runs as its class
	let binned = rig.propose("replace", "a").await;
	let decision = ok(rig
		.kernel
		.decision(a1.decision_id.as_deref().unwrap_or_default())
		.await);

	assert_eq!(a1.result, OutcomeKind::NeedsDecision);
	assert_eq!(a2.result, OutcomeKind::NeedsDecision);
	assert_eq!(binned.result, OutcomeKind::Succeeded);
	assert_eq!(decision.class, Class::A1);
	assert!(decision.choices[0].destructive);
	assert!(!decision.one_tap_allowed);
	assert_eq!(rig.app.executed(), 1);
}

#[tokio::test]
async fn the_undo_is_the_snapshot_written_before_the_call_and_a_restart_keeps_it() {
	let rig = Rig::new().await;
	let (entered, started) = tokio::sync::oneshot::channel();
	*rig.app
		.entered
		.lock()
		.unwrap_or_else(PoisonError::into_inner) = Some(entered);
	rig.app.holding.store(true, Ordering::Release);
	let kernel = rig.kernel.clone();
	let _stuck = tokio::spawn(async move {
		kernel
			.propose(SERVICE, proposal("fix", "a"), Actor::playbook())
			.await
	});
	ok(started.await);
	let undo_payload = || {
		rig.db.read(|connection| {
			Ok::<Option<String>, DbError>(connection.query_row(
				"SELECT undo_payload_json FROM action_ledger WHERE playbook = 'fix'",
				[],
				|row| row.get(0),
			)?)
		})
	};

	// While the call is out, the row already holds what changes it back
	let during = ok(undo_payload().await);
	// The process dies with the call out; the next boot finds the change landed
	let app = Arc::new(App::default());
	app.applied
		.lock()
		.unwrap_or_else(PoisonError::into_inner)
		.insert("fix/a".to_owned());
	let kernel = Rig::kernel(&rig.db, &rig.clock, &app, Limits::default());
	let recovered = ok(kernel.recover().await);
	let after = ok(undo_payload().await);
	let id = ok(kernel.list(crate::actions::Filter::default()).await)
		.into_iter()
		.find(|row| row.playbook == "fix")
		.map_or_else(String::new, |row| row.id);
	let undone = ok(kernel
		.undo(&id, Actor::user("owner"), UndoRequest::default())
		.await);

	let snapshot = serde_json::json!({ "before": "fix/a" }).to_string();
	assert_eq!(during.as_deref(), Some(snapshot.as_str()));
	assert_eq!(recovered.landed, 1);
	assert_eq!(after, during);
	assert_eq!(undone.result, OutcomeKind::Succeeded);
	assert_eq!(app.undone.load(Ordering::Acquire), 1);
}

#[tokio::test]
async fn an_undo_gets_a_permit_for_the_inverse_its_playbook_declared() {
	let rig = Rig::new().await;
	let owner = Actor::user("owner");
	let held = rig.propose("hold", "a").await;
	let id = held.action_id.clone().unwrap_or_default();

	let undone = ok(rig.kernel.undo(&id, owner, UndoRequest::default()).await);

	assert_eq!(held.result, OutcomeKind::Succeeded);
	assert_eq!(undone.result, OutcomeKind::Succeeded);
	assert_eq!(
		*rig.app
			.undo_permits
			.lock()
			.unwrap_or_else(PoisonError::into_inner),
		[[Ok(()), Err(PermitRefusal::Operation)]]
	);
}

#[tokio::test]
async fn a_removal_of_class_a1_waits_for_the_owner_when_its_proposer_covers_only_a1() {
	let rig = Rig::new().await;
	ok(rig.kernel.set_mode(Mode::Auto, &Actor::user("owner")).await);
	let a1 = crate::auth::Principal::Token(super::token(&[
		crate::auth::Scope::Read,
		crate::auth::Scope::ActA1,
	]));

	let held = ok(rig
		.kernel
		.propose_as(
			SERVICE,
			proposal("drop", "a"),
			Actor::of(&a1),
			Authority::of(&a1),
		)
		.await);
	let run = ok(rig
		.kernel
		.propose_as(
			SERVICE,
			proposal("drop", "b"),
			Actor::playbook(),
			Authority::FULL,
		)
		.await);

	assert_eq!(held.result, OutcomeKind::NeedsDecision);
	assert_eq!(run.result, OutcomeKind::Succeeded);
	assert_eq!(rig.app.executed(), 1);
}

#[tokio::test]
async fn the_mode_a_playbook_follows_is_read_as_the_guards_judge_it() {
	let rig = Rig::new().await;

	let before = ok(rig.kernel.effective_mode(SERVICE, "cautious").await);
	ok(rig
		.kernel
		.set_playbook_mode(
			SERVICE,
			Some("cautious"),
			Some(PlaybookMode::Auto),
			&Actor::user("owner"),
		)
		.await);
	let after = ok(rig.kernel.effective_mode(SERVICE, "cautious").await);
	let unknown = err(rig.kernel.effective_mode(SERVICE, "nothing").await);

	assert_eq!(before, PlaybookMode::Observe);
	assert_eq!(after, PlaybookMode::Auto);
	assert!(matches!(
		unknown,
		super::super::ActionError::UnknownPlaybook(_)
	));
}

#[tokio::test]
async fn a_service_reads_where_its_own_actions_stand_and_no_other() {
	let rig = Rig::new().await;
	let outcome = rig.propose("fix", "abc").await;
	let id = outcome.action_id.clone().unwrap_or_default();
	let own = super::super::ServiceActions::new(SERVICE, rig.kernel.clone());
	let other = super::super::ServiceActions::new("other", rig.kernel.clone());

	let status = ok(own.status(&id).await);
	let elsewhere = err(other.status(&id).await);

	assert_eq!(status, super::super::Status::Succeeded);
	assert!(matches!(elsewhere, super::super::ActionError::NotFound));
}

#[tokio::test]
async fn a_proposal_only_observed_shadows_in_every_mode_but_off() {
	let rig = Rig::new().await;

	let observed = ok(rig
		.kernel
		.propose(
			SERVICE,
			proposal("fix", "abc").observe_only(),
			Actor::playbook(),
		)
		.await);
	let acted = rig.propose("fix", "def").await;

	assert_eq!(observed.result, OutcomeKind::Shadow);
	assert_eq!(acted.result, OutcomeKind::Succeeded);
	assert_eq!(rig.app.executed(), 1);
	assert!(!rig.app.holds("fix", "abc"));
}

#[tokio::test]
async fn a_playbook_switched_off_blocks_a_proposal_only_observed() {
	let rig = Rig::new().await;
	let mut results = Vec::new();

	for (mode, id) in [
		(PlaybookMode::Off, "off"),
		(PlaybookMode::Assist, "assist"),
		(PlaybookMode::Auto, "auto"),
	] {
		ok(rig
			.kernel
			.set_playbook_mode(SERVICE, Some("fix"), Some(mode), &Actor::user("owner"))
			.await);
		let outcome = ok(rig
			.kernel
			.propose(
				SERVICE,
				proposal("fix", id).observe_only(),
				Actor::playbook(),
			)
			.await);
		results.push((outcome.result, outcome.guard));
	}

	assert_eq!(
		results,
		[
			(OutcomeKind::Blocked, Some(Guard::Off.as_str().to_owned())),
			(OutcomeKind::Shadow, None),
			(OutcomeKind::Shadow, None),
		]
	);
	assert_eq!(rig.app.executed(), 0);
}
