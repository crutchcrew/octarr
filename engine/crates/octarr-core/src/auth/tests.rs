use std::sync::atomic::Ordering;
use std::time::Duration;

use tokio::task::JoinSet;

use super::attempts::{MAX_FAILURES, WINDOW_MS};
use super::sessions::{SESSION_TTL_MS, TOUCH_AFTER_MS};
use super::testing::{Bench, PASSWORD, SETUP_CODE, bench, client, ok};
use super::*;

const ADDRESS: &str = "10.0.0.1";
const WRONG: &str = "correct horse batterz";
const NEW_PASSWORD: &str = "a much better password";

fn ms(duration: i64) -> Duration {
	Duration::from_millis(u64::try_from(duration).unwrap_or(0))
}

fn refusal<T: std::fmt::Debug>(outcome: Outcome<T>) -> (u16, String) {
	match outcome {
		Ok(value) => panic!("not refused: {value:?}"),
		Err(failure) => (failure.status, failure.message),
	}
}

fn opened(outcome: Outcome<Opened>) -> Opened {
	outcome.unwrap_or_else(|failure| panic!("refused: {failure:?}"))
}

impl Bench {
	async fn sign_in(&self, username: &str, password: &str) -> Outcome<Opened> {
		ok(self
			.auth
			.sign_in(&client(ADDRESS), username, password)
			.await)
	}

	async fn resolves(&self, token: &str) -> bool {
		ok(self.auth.session(token).await).is_some()
	}
}

const NO_MATCH: (u16, &str) = (401, "That username and password don't match.");

fn no_match() -> (u16, String) {
	(NO_MATCH.0, NO_MATCH.1.to_owned())
}

// ── Setup ──

#[tokio::test(start_paused = true)]
async fn setup_creates_the_first_account_an_admin_and_signs_it_in() {
	let bench = bench().await;
	assert!(!ok(bench.auth.has_account().await));

	let opened = bench.set_up().await;

	assert!(ok(bench.auth.has_account().await));
	assert_eq!(opened.session.user.username, "alex");
	assert_eq!(opened.session.user.role, Role::Admin);
	assert_eq!(
		ok(bench.auth.session(&opened.token).await).map(|found| found.session),
		Some(opened.session)
	);
	assert_eq!(bench.number("SELECT count(*) FROM users").await, 1);
}

#[tokio::test(start_paused = true)]
async fn setup_takes_the_code_with_spaces_around_it_and_no_other() {
	let bench = bench().await;
	let visitor = client(ADDRESS);

	for code in ["", "the-setup-cod", "the-setup-code-", "THE-SETUP-CODE"] {
		let refused = ok(bench.auth.set_up(&visitor, code, "alex", PASSWORD).await);

		assert_eq!(
			refusal(refused),
			(403, "That setup code isn't right.".to_owned()),
			"{code:?}"
		);
	}

	assert!(!ok(bench.auth.has_account().await));

	let typed = format!("  {SETUP_CODE}\n");
	opened(ok(bench
		.auth
		.set_up(&visitor, &typed, "alex", PASSWORD)
		.await));
}

#[tokio::test(start_paused = true)]
async fn setup_never_says_the_code_back() {
	let bench = bench().await;
	let visitor = client(ADDRESS);

	let refusals = [
		ok(bench.auth.set_up(&visitor, "wrong", "alex", PASSWORD).await),
		ok(bench.auth.set_up(&visitor, SETUP_CODE, "a", PASSWORD).await),
		ok(bench
			.auth
			.set_up(&visitor, SETUP_CODE, "alex", "short")
			.await),
	];

	for refused in refusals {
		let (_, message) = refusal(refused);

		assert!(!message.contains(SETUP_CODE), "{message}");
	}

	assert!(!format!("{:?}", bench.auth.setup_code()).contains(SETUP_CODE));
}

#[tokio::test(start_paused = true)]
async fn setup_refuses_a_username_or_a_password_that_breaks_the_rules() {
	let bench = bench().await;
	let visitor = client(ADDRESS);

	let username = ok(bench
		.auth
		.set_up(&visitor, SETUP_CODE, "has space", PASSWORD)
		.await);
	let password = ok(bench
		.auth
		.set_up(&visitor, SETUP_CODE, "alex", "too short")
		.await);

	assert_eq!(
		refusal(username),
		(
			422,
			"Use 2 to 32 letters, numbers, dots, dashes or underscores.".to_owned()
		)
	);
	assert_eq!(
		refusal(password),
		(422, "Use at least 10 characters.".to_owned())
	);
	assert!(!ok(bench.auth.has_account().await));
}

#[tokio::test(start_paused = true)]
async fn setup_is_refused_once_an_account_exists_even_with_the_code() {
	let bench = bench().await;
	bench.set_up().await;

	let again = ok(bench
		.auth
		.set_up(&client(ADDRESS), SETUP_CODE, "sam", PASSWORD)
		.await);
	// Told the same without the code: whether setup is done is no secret, the code is
	let without = ok(bench
		.auth
		.set_up(&client(ADDRESS), "wrong", "sam", PASSWORD)
		.await);

	let done = (409, "Setup is already done. Sign in instead.".to_owned());
	assert_eq!(refusal(again), done);
	assert_eq!(refusal(without), done);
	assert_eq!(bench.number("SELECT count(*) FROM users").await, 1);
}

#[tokio::test(start_paused = true)]
async fn only_the_first_of_setups_sent_together_wins() {
	let bench = bench().await;
	let mut setups = JoinSet::new();

	for number in 0..8 {
		let auth = bench.auth.clone();

		setups.spawn(async move {
			auth.set_up(
				&client(ADDRESS),
				SETUP_CODE,
				&format!("user-{number}"),
				PASSWORD,
			)
			.await
		});
	}

	let outcomes: Vec<Outcome<Opened>> = setups.join_all().await.into_iter().map(ok).collect();
	let won: Vec<&Opened> = outcomes
		.iter()
		.filter_map(|outcome| outcome.as_ref().ok())
		.collect();

	assert_eq!(won.len(), 1, "{outcomes:?}");
	assert!(
		outcomes
			.iter()
			.filter_map(|outcome| outcome.as_ref().err())
			.all(|failure| failure.status == 409),
		"{outcomes:?}"
	);
	assert_eq!(bench.number("SELECT count(*) FROM users").await, 1);
	// The winner's session, and nobody else's
	assert_eq!(bench.number("SELECT count(*) FROM sessions").await, 1);
	assert!(bench.resolves(&won[0].token).await);
}

// ── Sign-in ──

#[tokio::test(start_paused = true)]
async fn the_right_password_opens_a_session_whatever_the_case_of_the_username() {
	let bench = bench().await;
	let first = bench.set_up().await;

	let signed_in = opened(bench.sign_in("ALEX", PASSWORD).await);

	assert_eq!(signed_in.session.user, first.session.user);
	assert_ne!(signed_in.token, first.token);
	assert!(bench.resolves(&signed_in.token).await);
	assert_eq!(
		bench
			.number("SELECT count(*) FROM sessions WHERE user_agent = 'Firefox'")
			.await,
		2
	);
}

#[tokio::test(start_paused = true)]
async fn a_wrong_password_and_an_unknown_user_get_the_same_answer() {
	let bench = bench().await;
	bench.set_up().await;

	assert_eq!(refusal(bench.sign_in("alex", WRONG).await), no_match());
	assert_eq!(refusal(bench.sign_in("nobody", PASSWORD).await), no_match());
	assert_eq!(refusal(bench.sign_in("alex", "").await), no_match());
	assert_eq!(bench.number("SELECT count(*) FROM sessions").await, 1);
}

#[tokio::test(start_paused = true)]
async fn an_unknown_user_costs_a_password_check_like_a_wrong_password_does() {
	let bench = bench().await;
	bench.set_up().await;
	let checks = || bench.auth.inner.hasher.checks.load(Ordering::Relaxed);
	let before = checks();

	let _ = bench.sign_in("alex", WRONG).await;
	let wrong = checks() - before;
	let _ = bench.sign_in("nobody", WRONG).await;
	let unknown = checks() - before - wrong;

	assert_eq!((wrong, unknown), (1, 1));
}

#[tokio::test(start_paused = true)]
async fn an_account_without_a_password_is_not_signed_in_by_any() {
	let bench = bench().await;
	bench.signed_in("sam").await;

	assert_eq!(refusal(bench.sign_in("sam", "").await), no_match());
	assert_eq!(refusal(bench.sign_in("sam", PASSWORD).await), no_match());
}

#[tokio::test(start_paused = true)]
async fn the_sixth_attempt_has_to_wait_even_with_the_right_password() {
	let bench = bench().await;
	bench.set_up().await;

	for _ in 0..MAX_FAILURES {
		assert_eq!(refusal(bench.sign_in("alex", WRONG).await), no_match());
	}

	let locked = (429, "Too many attempts. Try again in 15 min.".to_owned());
	assert_eq!(refusal(bench.sign_in("alex", WRONG).await), locked);
	assert_eq!(refusal(bench.sign_in("Alex", PASSWORD).await), locked);

	tokio::time::advance(Duration::from_secs(5 * 60 + 1)).await;

	assert_eq!(
		refusal(bench.sign_in("alex", PASSWORD).await),
		(429, "Too many attempts. Try again in 10 min.".to_owned())
	);
}

#[tokio::test(start_paused = true)]
async fn attempts_are_allowed_again_once_the_window_has_passed() {
	let bench = bench().await;
	bench.set_up().await;

	for _ in 0..MAX_FAILURES {
		let _ = bench.sign_in("alex", WRONG).await;
	}

	tokio::time::advance(ms(WINDOW_MS - 1)).await;
	assert_eq!(refusal(bench.sign_in("alex", PASSWORD).await).0, 429);

	tokio::time::advance(ms(1)).await;
	opened(bench.sign_in("alex", PASSWORD).await);
}

#[tokio::test(start_paused = true)]
async fn the_limit_counts_one_username_from_one_address() {
	let bench = bench().await;
	bench.set_up().await;

	for _ in 0..MAX_FAILURES {
		let _ = bench.sign_in("alex", WRONG).await;
	}

	// Another address may still try, and so may another username from this one
	let elsewhere = ok(bench
		.auth
		.sign_in(&client("10.0.0.2"), "alex", PASSWORD)
		.await);
	opened(elsewhere);
	assert_eq!(refusal(bench.sign_in("sam", WRONG).await), no_match());
	assert_eq!(refusal(bench.sign_in("alex", PASSWORD).await).0, 429);
}

#[tokio::test(start_paused = true)]
async fn a_successful_sign_in_starts_the_count_again() {
	let bench = bench().await;
	bench.set_up().await;

	for _ in 0..3 {
		for _ in 1..MAX_FAILURES {
			assert_eq!(refusal(bench.sign_in("alex", WRONG).await), no_match());
		}

		opened(bench.sign_in("alex", PASSWORD).await);
	}
}

#[tokio::test(start_paused = true)]
async fn a_burst_of_wrong_passwords_sent_together_is_stopped_at_the_limit() {
	let bench = bench().await;
	bench.set_up().await;
	let checks_before = bench.auth.inner.hasher.checks.load(Ordering::Relaxed);
	let mut burst = JoinSet::new();

	for _ in 0..40 {
		let auth = bench.auth.clone();

		burst.spawn(async move { auth.sign_in(&client(ADDRESS), "alex", WRONG).await });
	}

	let statuses: Vec<u16> = burst
		.join_all()
		.await
		.into_iter()
		.map(|outcome| refusal(ok(outcome)).0)
		.collect();
	let count = |status| statuses.iter().filter(|seen| **seen == status).count();

	assert_eq!((count(401), count(429)), (MAX_FAILURES, 40 - MAX_FAILURES));
	// Counted before the password check: no more passwords were checked than attempts allowed
	assert_eq!(
		bench.auth.inner.hasher.checks.load(Ordering::Relaxed) - checks_before,
		MAX_FAILURES
	);
}

// ── Sessions ──

#[tokio::test(start_paused = true)]
async fn a_session_resolves_until_it_was_not_used_for_the_whole_lifetime() {
	let bench = bench().await;
	let opened = bench.set_up().await;

	assert_eq!(ok(bench.auth.session("not-a-token").await), None);
	assert_eq!(ok(bench.auth.session("").await), None);

	// Left alone for a lifetime less a moment. The look itself extends it, so look at a copy.
	let other = super::testing::write(&bench.db, {
		let user_id = opened.session.user.id;
		let now = super::testing::NOW;

		move |tx| {
			let token = ok(sessions::new_token());
			sessions::create(tx, &token, user_id, None, now)?;
			Ok(token)
		}
	})
	.await;

	tokio::time::advance(ms(SESSION_TTL_MS - 1)).await;
	assert!(bench.resolves(&opened.token).await);

	tokio::time::advance(ms(1)).await;
	// The first was extended a moment ago; the copy was never looked at and has ended
	assert!(bench.resolves(&opened.token).await);
	assert!(!bench.resolves(&other).await);
}

#[tokio::test(start_paused = true)]
async fn a_session_in_use_is_extended_at_most_once_an_hour() {
	let bench = bench().await;
	let opened = bench.set_up().await;
	let extended = async || ok(bench.auth.session(&opened.token).await).map(|found| found.extended);

	assert_eq!(extended().await, Some(false));

	tokio::time::advance(ms(TOUCH_AFTER_MS - 1)).await;
	assert_eq!(extended().await, Some(false));

	tokio::time::advance(ms(1)).await;
	assert_eq!(extended().await, Some(true));
	assert_eq!(extended().await, Some(false));

	// A lifetime from the extension, not from the sign-in
	tokio::time::advance(ms(SESSION_TTL_MS - TOUCH_AFTER_MS)).await;
	assert_eq!(extended().await, Some(true));

	tokio::time::advance(ms(SESSION_TTL_MS)).await;
	assert_eq!(extended().await, None);
}

#[tokio::test(start_paused = true)]
async fn requests_that_arrive_together_extend_a_session_once() {
	let bench = bench().await;
	let opened = bench.set_up().await;
	tokio::time::advance(ms(TOUCH_AFTER_MS)).await;
	let mut requests = JoinSet::new();

	for _ in 0..16 {
		let (auth, token) = (bench.auth.clone(), opened.token.clone());

		requests.spawn(async move { auth.session(&token).await });
	}

	let extended = requests
		.join_all()
		.await
		.into_iter()
		.filter(|found| matches!(found, Ok(Some(found)) if found.extended))
		.count();

	assert_eq!(extended, 1);
}

#[tokio::test(start_paused = true)]
async fn signing_out_ends_that_session_and_no_other() {
	let bench = bench().await;
	let first = bench.set_up().await;
	let second = opened(bench.sign_in("alex", PASSWORD).await);

	ok(bench.auth.sign_out(&first.session.id).await);
	// A second time is no error
	ok(bench.auth.sign_out(&first.session.id).await);

	assert!(!bench.resolves(&first.token).await);
	assert!(bench.resolves(&second.token).await);
}

#[tokio::test(start_paused = true)]
async fn the_sweep_deletes_what_expired_and_nothing_else() {
	let bench = bench().await;
	let old = bench.set_up().await;
	let rp = super::testing::site();
	ok(bench.auth.passkey_sign_in_options(&rp).await);

	tokio::time::advance(ms(SESSION_TTL_MS - 1000)).await;
	let recent = opened(bench.sign_in("alex", PASSWORD).await);
	ok(bench.auth.passkey_sign_in_options(&rp).await);
	// Created by hand: asking for options sweeps the challenges itself, the job must not need it
	super::testing::write(&bench.db, |tx| {
		tx.execute(
			"INSERT INTO passkey_challenges (id, purpose, state, session_id, expires_at)
			 VALUES ('stale', 'authentication', '{}', NULL, 1)",
			[],
		)?;
		Ok(())
	})
	.await;

	assert_eq!(
		ok(bench.auth.sweep().await),
		Swept {
			sessions: 0,
			challenges: 1,
			tokens: 0,
		}
	);

	tokio::time::advance(ms(1000)).await;

	assert_eq!(
		ok(bench.auth.sweep().await),
		Swept {
			sessions: 1,
			challenges: 0,
			tokens: 0,
		}
	);
	assert_eq!(bench.number("SELECT count(*) FROM sessions").await, 1);
	assert_eq!(
		bench
			.number("SELECT count(*) FROM passkey_challenges")
			.await,
		1
	);
	assert!(!bench.resolves(&old.token).await);
	assert!(bench.resolves(&recent.token).await);
}

// ── Password change ──

#[tokio::test(start_paused = true)]
async fn changing_the_password_needs_the_current_one_and_a_new_one_that_keeps_the_rules() {
	let bench = bench().await;
	let opened = bench.set_up().await;

	let wrong = ok(bench
		.auth
		.change_password(&opened.session, WRONG, NEW_PASSWORD)
		.await);
	let weak = ok(bench
		.auth
		.change_password(&opened.session, PASSWORD, "short")
		.await);

	assert_eq!(
		refusal(wrong),
		(403, "That isn't your current password.".to_owned())
	);
	assert_eq!(
		refusal(weak),
		(422, "Use at least 10 characters.".to_owned())
	);
	// Still the old one
	self::opened(bench.sign_in("alex", PASSWORD).await);
}

#[tokio::test(start_paused = true)]
async fn a_changed_password_signs_out_the_other_devices_and_replaces_the_old_one() {
	let bench = bench().await;
	let here = bench.set_up().await;
	let there = opened(bench.sign_in("alex", PASSWORD).await);
	let stranger = bench.signed_in("sam").await;

	let changed = ok(bench
		.auth
		.change_password(&here.session, PASSWORD, NEW_PASSWORD)
		.await);

	assert_eq!(changed, Ok(()));
	assert!(bench.resolves(&here.token).await);
	assert!(!bench.resolves(&there.token).await);
	assert_eq!(refusal(bench.sign_in("alex", PASSWORD).await), no_match());
	opened(bench.sign_in("alex", NEW_PASSWORD).await);
	// Someone else's session is none of this
	assert_eq!(
		bench
			.number(
				"SELECT count(*) FROM sessions JOIN users ON users.id = user_id WHERE username = 'sam'"
			)
			.await,
		1
	);
	drop(stranger);
}

#[tokio::test(start_paused = true)]
async fn a_user_without_a_password_cannot_set_one_by_claiming_any() {
	let bench = bench().await;
	let session = bench.signed_in("sam").await;

	let refused = ok(bench.auth.change_password(&session, "", NEW_PASSWORD).await);

	assert_eq!(refusal(refused).0, 403);
}

#[tokio::test(start_paused = true)]
async fn of_two_changes_sent_together_one_wins_and_the_other_is_told() {
	let bench = bench().await;
	let here = bench.set_up().await;
	let there = opened(bench.sign_in("alex", PASSWORD).await);
	let mut changes = JoinSet::new();

	for (session, next) in [
		(here.session, "the first new password"),
		(there.session, "the second new password"),
	] {
		let auth = bench.auth.clone();

		changes.spawn(async move { (auth.change_password(&session, PASSWORD, next).await, next) });
	}

	let outcomes: Vec<(Outcome, &str)> = changes
		.join_all()
		.await
		.into_iter()
		.map(|(outcome, next)| (ok(outcome), next))
		.collect();
	let won: Vec<&str> = outcomes
		.iter()
		.filter(|(outcome, _)| outcome.is_ok())
		.map(|(_, next)| *next)
		.collect();

	assert_eq!(won.len(), 1, "{outcomes:?}");

	for (outcome, _) in &outcomes {
		if let Err(failure) = outcome {
			// Checked against the old hash and beaten to the write, or checked after it
			assert!(matches!(failure.status, 409 | 403), "{failure:?}");
		}
	}

	// The password is the winner's, and the winner's session the only one left
	opened(bench.sign_in("alex", won[0]).await);
	assert_eq!(bench.number("SELECT count(*) FROM sessions").await, 2);
	assert_eq!(refusal(bench.sign_in("alex", PASSWORD).await), no_match());
}

#[tokio::test(start_paused = true)]
async fn a_change_beaten_to_the_write_is_told_and_changes_nothing() {
	let bench = bench().await;
	let here = bench.set_up().await;
	let user_id = here.session.user.id;

	// The other change lands between this one's check of the current password and its write:
	// played by swapping the hash for another of the same password
	let other = ok(bench.auth.inner.hasher.hash(PASSWORD).await);
	let auth = bench.auth.clone();
	let session = here.session.clone();
	let beaten =
		tokio::spawn(async move { auth.change_password(&session, PASSWORD, NEW_PASSWORD).await });
	// Until the write is all that is left of the change
	while bench.auth.inner.hasher.checks.load(Ordering::Relaxed) == 0 {
		tokio::task::yield_now().await;
	}
	super::testing::write(&bench.db, move |tx| {
		tx.execute(
			"UPDATE users SET password_hash = ?1 WHERE id = ?2",
			[other, user_id.to_string()],
		)?;
		Ok(())
	})
	.await;

	match ok(ok(beaten.await)) {
		// The write came second, and found another hash than the one it checked
		Err(failure) => assert_eq!(
			(failure.status, failure.message.as_str()),
			(409, "Your password was just changed elsewhere. Try again.")
		),
		// The write came first: nothing was beaten
		Ok(()) => return,
	}

	opened(bench.sign_in("alex", PASSWORD).await);
	assert_eq!(
		refusal(bench.sign_in("alex", NEW_PASSWORD).await),
		no_match()
	);
}

#[tokio::test(start_paused = true)]
async fn no_sign_in_with_the_old_password_outlives_a_change() {
	let bench = bench().await;
	let here = bench.set_up().await;
	let mut racing = JoinSet::new();

	// Each from an address of its own, so the limiter stays out of it
	for number in 0..12 {
		let auth = bench.auth.clone();

		racing.spawn(async move {
			let _ = auth
				.sign_in(&client(&format!("10.0.1.{number}")), "alex", PASSWORD)
				.await;
		});

		if number == 4 {
			let (auth, session) = (bench.auth.clone(), here.session.clone());

			racing.spawn(async move {
				let changed = auth.change_password(&session, PASSWORD, NEW_PASSWORD).await;
				assert_eq!(ok(changed), Ok(()));
			});
		}
	}

	racing.join_all().await;

	// Whatever the old password opened before the change, the change ended; whatever it was
	// checking when the change landed never opened
	assert_eq!(bench.number("SELECT count(*) FROM sessions").await, 1);
	assert!(bench.resolves(&here.token).await);
}

#[test]
fn the_wait_is_said_in_whole_minutes_rounded_up() {
	for (wait, minutes) in [(1, 1), (60_000, 1), (60_001, 2), (WINDOW_MS, 15)] {
		assert_eq!(
			too_many_attempts(wait).message,
			format!("Too many attempts. Try again in {minutes} min.")
		);
	}
}

#[tokio::test]
async fn what_follows_a_commit_happens_when_the_caller_stops_waiting() {
	let bench = bench().await;
	let opened = bench.set_up().await;
	let mut subscription = bench.auth.events().subscribe();
	let (release, hold) = std::sync::mpsc::channel::<()>();
	let id = opened.session.id.clone();
	let write = bench.auth.write_then(
		move |tx| {
			// Under way when the caller gives up, and committed after
			let _ = hold.recv();
			Ok(sessions::revoke(tx, &id)?)
		},
		|auth, revoked| {
			if *revoked {
				auth.sessions_changed();
			}
		},
	);

	// A request whose client hung up: its future is dropped mid-write
	let gave_up = tokio::time::timeout(Duration::from_millis(50), write)
		.await
		.is_err();
	ok(release.send(()));
	let heard = tokio::time::timeout(Duration::from_secs(5), subscription.next()).await;

	assert!(gave_up);
	assert!(
		matches!(&heard, Ok(Ok(change)) if change.topics == [events::SESSIONS]),
		"{heard:?}"
	);
	assert!(!ok(bench.auth.session_is_open(&opened.session).await));
}
