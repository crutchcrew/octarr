use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use tokio::task::JoinSet;

use super::*;
use crate::auth::attempts::{MAX_FAILURES, WINDOW_MS};
use crate::auth::challenges::CHALLENGE_TTL_MS;
use crate::auth::testing::{
	Authenticator, Bench, authentication, bench, client, ok, registration, site, write,
};

const ADDRESS: &str = "10.0.0.1";

fn reason_of<T: std::fmt::Debug>(result: Result<T, String>) -> String {
	match result {
		Ok(value) => panic!("not refused: {value:?}"),
		Err(reason) => reason,
	}
}

fn refused(registered: Registered) -> String {
	match registered {
		Registered::Refused(reason) => reason,
		other => panic!("not refused: {other:?}"),
	}
}

fn has(reason: &str, word: &str) {
	assert!(reason.contains(word), "{reason:?} does not say {word:?}");
}

impl Bench {
	async fn begin(&self, session: &Session) -> Ceremony {
		match ok(self
			.auth
			.passkey_registration_options(&site(), session)
			.await)
		{
			Ok(ceremony) => ceremony,
			Err(failure) => panic!("no options: {failure:?}"),
		}
	}

	async fn finish(
		&self,
		session: &Session,
		challenge_id: Option<&str>,
		answer: &Value,
	) -> Registered {
		ok(self
			.auth
			.finish_registration(&site(), session, challenge_id, &registration(answer, ""))
			.await)
	}

	/// The whole of adding a passkey: the options, the authenticator's answer, the check.
	async fn register(
		&self,
		session: &Session,
		authenticator: &mut Authenticator,
		name: &str,
	) -> Registered {
		let ceremony = self.begin(session).await;
		let answer = authenticator.register(&ceremony.options);

		ok(self
			.auth
			.finish_registration(
				&site(),
				session,
				Some(&ceremony.challenge_id),
				&registration(&answer, name),
			)
			.await)
	}

	async fn begin_sign_in(&self) -> Ceremony {
		ok(self.auth.passkey_sign_in_options(&site()).await)
	}

	async fn finish_sign_in(
		&self,
		challenge_id: Option<&str>,
		answer: &Value,
	) -> Result<Opened, String> {
		ok(self
			.auth
			.finish_authentication(
				&site(),
				&client(ADDRESS),
				challenge_id,
				&authentication(answer),
			)
			.await)
	}

	/// The whole of a sign-in: the options, the authenticator's answer, the check.
	async fn authenticate(&self, authenticator: &mut Authenticator) -> Result<Opened, String> {
		let ceremony = self.begin_sign_in().await;
		let answer = authenticator.authenticate(&ceremony.options);

		self.finish_sign_in(Some(&ceremony.challenge_id), &answer)
			.await
	}

	async fn passkeys_of(&self, session: &Session) -> Vec<Passkey> {
		ok(self.auth.passkeys(session).await)
	}

	async fn stored_counter(&self) -> i64 {
		self.number("SELECT counter FROM passkeys").await
	}
}

/// A bench with one account and one passkey of it.
async fn with_passkey(counts: bool) -> (Bench, Session, Authenticator) {
	let bench = bench().await;
	let session = bench.set_up().await.session;
	let mut authenticator = Authenticator::new();
	authenticator.counts = counts;

	assert_eq!(
		bench.register(&session, &mut authenticator, "").await,
		Registered::Added
	);

	(bench, session, authenticator)
}

// ── Adding a passkey ──

#[tokio::test(start_paused = true)]
async fn stores_the_passkey_the_authenticator_made_under_the_name_that_was_typed() {
	let bench = bench().await;
	let session = bench.set_up().await.session;
	let mut authenticator = Authenticator::new();

	let registered = bench
		.register(&session, &mut authenticator, "  MacBook ")
		.await;

	assert_eq!(registered, Registered::Added);
	assert_eq!(
		bench.passkeys_of(&session).await,
		[Passkey {
			id: authenticator.id.clone(),
			name: "MacBook".to_owned(),
			transports: vec!["internal".to_owned()],
			backed_up: false,
			created_at: crate::auth::testing::NOW,
			last_used_at: None,
		}]
	);
	assert_eq!(bench.stored_counter().await, 0);
}

#[tokio::test(start_paused = true)]
async fn a_synced_passkey_is_stored_as_backed_up() {
	let bench = bench().await;
	let session = bench.set_up().await.session;
	let mut authenticator = Authenticator::new();
	authenticator.synced = true;

	assert_eq!(
		bench.register(&session, &mut authenticator, "").await,
		Registered::Added
	);

	assert!(bench.passkeys_of(&session).await[0].backed_up);
	assert_eq!(
		bench
			.number("SELECT count(*) FROM passkeys WHERE backup_eligible AND backed_up")
			.await,
		1
	);
	ok(bench.authenticate(&mut authenticator).await);
}

#[tokio::test(start_paused = true)]
async fn asks_for_a_passkey_that_needs_no_username_and_checks_who_is_using_it() {
	let bench = bench().await;
	let session = bench.set_up().await.session;

	let options = bench.begin(&session).await.options;

	assert_eq!(
		options["rp"],
		json!({ "id": "octarr.example", "name": "octarr" })
	);
	assert_eq!(
		options["user"],
		json!({
			"id": URL_SAFE_NO_PAD.encode(session.user.id.as_bytes()),
			"name": "alex",
			"displayName": "alex",
		})
	);
	assert_eq!(
		options["authenticatorSelection"],
		json!({ "residentKey": "required", "requireResidentKey": true, "userVerification": "required" })
	);
	assert_eq!(options["attestation"], "none");
	assert_eq!(
		options["pubKeyCredParams"][0],
		json!({ "alg": -7, "type": "public-key" })
	);
	assert_eq!(options["excludeCredentials"], json!([]));
}

#[tokio::test(start_paused = true)]
async fn names_the_passkeys_the_user_already_has_so_an_authenticator_makes_no_second_one() {
	let (bench, session, authenticator) = with_passkey(false).await;

	let options = bench.begin(&session).await.options;

	assert_eq!(
		options["excludeCredentials"],
		json!([{ "id": authenticator.id, "type": "public-key", "transports": ["internal"] }])
	);
}

#[tokio::test(start_paused = true)]
async fn takes_one_answer_per_challenge_for_adding() {
	let bench = bench().await;
	let session = bench.set_up().await.session;
	let mut authenticator = Authenticator::new();
	let ceremony = bench.begin(&session).await;
	let answer = authenticator.register(&ceremony.options);

	let first = bench
		.finish(&session, Some(&ceremony.challenge_id), &answer)
		.await;
	assert!(ok(bench
		.auth
		.forget_passkey(&session, &authenticator.id)
		.await));
	let second = bench
		.finish(&session, Some(&ceremony.challenge_id), &answer)
		.await;

	assert_eq!(first, Registered::Added);
	has(&refused(second), "challenge");
	assert_eq!(bench.passkeys_of(&session).await, []);
}

#[tokio::test(start_paused = true)]
async fn spends_the_challenge_for_adding_on_an_answer_it_refuses() {
	let bench = bench().await;
	let session = bench.set_up().await.session;
	let mut authenticator = Authenticator::new();
	let ceremony = bench.begin(&session).await;

	authenticator.origin = "https://evil.example".to_owned();
	let elsewhere = authenticator.register(&ceremony.options);
	let refused_first = bench
		.finish(&session, Some(&ceremony.challenge_id), &elsewhere)
		.await;

	authenticator.origin = "https://octarr.example".to_owned();
	let here = authenticator.register(&ceremony.options);
	let retried = bench
		.finish(&session, Some(&ceremony.challenge_id), &here)
		.await;

	has(&refused(refused_first), "origin");
	has(&refused(retried), "challenge");
}

#[tokio::test(start_paused = true)]
async fn refuses_an_answer_without_the_cookie_or_to_a_challenge_another_session_asked_for() {
	let bench = bench().await;
	let session = bench.set_up().await.session;
	let other = bench.signed_in("sam").await;
	let mut authenticator = Authenticator::new();

	let first = bench.begin(&session).await;
	let answer = authenticator.register(&first.options);
	let without_cookie = bench.finish(&session, None, &answer).await;

	let second = bench.begin(&session).await;
	let answer = authenticator.register(&second.options);
	let from_other_session = bench
		.finish(&other, Some(&second.challenge_id), &answer)
		.await;

	has(&refused(without_cookie), "challenge");
	has(&refused(from_other_session), "challenge");
	assert_eq!(bench.passkeys_of(&other).await, []);
	// Looked at is spent, whoever asked: the session it belongs to starts over
	has(
		&refused(
			bench
				.finish(&session, Some(&second.challenge_id), &answer)
				.await,
		),
		"challenge",
	);
}

#[tokio::test(start_paused = true)]
async fn a_session_has_one_challenge_for_adding_at_a_time() {
	let bench = bench().await;
	let session = bench.set_up().await.session;
	let mut authenticator = Authenticator::new();

	let first = bench.begin(&session).await;
	let second = bench.begin(&session).await;
	let answer = authenticator.register(&first.options);

	assert_eq!(
		bench
			.number("SELECT count(*) FROM passkey_challenges")
			.await,
		1
	);
	has(
		&refused(
			bench
				.finish(&session, Some(&first.challenge_id), &answer)
				.await,
		),
		"challenge",
	);

	let answer = authenticator.register(&second.options);
	assert_eq!(
		bench
			.finish(&session, Some(&second.challenge_id), &answer)
			.await,
		Registered::Added
	);
}

#[tokio::test(start_paused = true)]
async fn a_challenge_for_adding_lasts_five_minutes() {
	let bench = bench().await;
	let session = bench.set_up().await.session;
	let mut authenticator = Authenticator::new();
	let ceremony = bench.begin(&session).await;
	let answer = authenticator.register(&ceremony.options);

	tokio::time::advance(Duration::from_millis(CHALLENGE_TTL_MS.unsigned_abs())).await;

	has(
		&refused(
			bench
				.finish(&session, Some(&ceremony.challenge_id), &answer)
				.await,
		),
		"challenge",
	);
}

#[tokio::test(start_paused = true)]
async fn refuses_a_sign_in_challenge_as_the_challenge_for_adding_a_passkey() {
	let bench = bench().await;
	let session = bench.set_up().await.session;
	let mut authenticator = Authenticator::new();
	let mut options = bench.begin(&session).await.options;
	let sign_in = bench.begin_sign_in().await;
	options["challenge"] = sign_in.options["challenge"].clone();

	let answer = authenticator.register(&options);
	let result = bench
		.finish(&session, Some(&sign_in.challenge_id), &answer)
		.await;

	has(&refused(result), "challenge");
	// Spent by the attempt all the same
	assert_eq!(
		bench
			.number("SELECT count(*) FROM passkey_challenges WHERE purpose = 'authentication'")
			.await,
		0
	);
}

#[tokio::test(start_paused = true)]
async fn refuses_a_passkey_made_on_another_site_or_for_another_site() {
	let bench = bench().await;
	let session = bench.set_up().await.session;
	let mut for_other = Authenticator::new();
	for_other.rp_id = "evil.example".to_owned();
	let mut on_other = Authenticator::new();
	on_other.origin = "https://evil.example".to_owned();

	has(
		&refused(bench.register(&session, &mut for_other, "").await),
		"RP ID",
	);
	has(
		&refused(bench.register(&session, &mut on_other, "").await),
		"origin",
	);
	assert_eq!(bench.passkeys_of(&session).await, []);
}

#[tokio::test(start_paused = true)]
async fn refuses_an_authenticator_that_did_not_check_who_was_using_it_when_adding() {
	let bench = bench().await;
	let session = bench.set_up().await.session;
	let mut authenticator = Authenticator::new();
	authenticator.verifies_user = false;

	has(
		&refused(bench.register(&session, &mut authenticator, "").await),
		"verification",
	);
}

#[tokio::test(start_paused = true)]
async fn refuses_an_answer_to_another_challenge_than_the_cookies() {
	let bench = bench().await;
	let session = bench.set_up().await.session;
	let mut authenticator = Authenticator::new();
	let ceremony = bench.begin(&session).await;
	let mut options = ceremony.options.clone();
	options["challenge"] = json!(URL_SAFE_NO_PAD.encode([7_u8; 32]));

	let answer = authenticator.register(&options);

	has(
		&refused(
			bench
				.finish(&session, Some(&ceremony.challenge_id), &answer)
				.await,
		),
		"challenge",
	);
}

#[tokio::test(start_paused = true)]
async fn refuses_a_passkey_that_is_already_someone_elses() {
	let (bench, _, mut authenticator) = with_passkey(false).await;
	let other = bench.signed_in("sam").await;

	has(
		&refused(bench.register(&other, &mut authenticator, "").await),
		"already",
	);
	assert_eq!(bench.passkeys_of(&other).await, []);
}

#[tokio::test(start_paused = true)]
async fn stops_at_the_most_passkeys_one_user_may_have() {
	let bench = bench().await;
	let session = bench.set_up().await.session;
	let mut authenticator = Authenticator::new();
	// Handed out while there was still room
	let ceremony = bench.begin(&session).await;
	let user_id = session.user.id;

	write(&bench.db, move |tx| {
		for count in 0..MAX_PASSKEYS {
			passkeys::add(
				tx,
				&NewPasskey {
					id: &format!("passkey-{count}"),
					user_id,
					credential: "{}",
					counter: 0,
					transports: &[],
					backup_eligible: false,
					backed_up: false,
					name: "Passkey",
					session_id: None,
				},
				0,
			)?;
		}

		Ok(())
	})
	.await;

	let answer = authenticator.register(&ceremony.options);
	let late = bench
		.finish(&session, Some(&ceremony.challenge_id), &answer)
		.await;
	let more = ok(bench
		.auth
		.passkey_registration_options(&site(), &session)
		.await);

	assert_eq!(late, Registered::Full);
	assert_eq!(
		more.map(|ceremony| ceremony.options),
		Err(Failure::new(
			409,
			"You already have 20 passkeys. Remove one to add another."
		))
	);
}

#[tokio::test(start_paused = true)]
async fn a_session_that_ended_meanwhile_adds_no_passkey() {
	let bench = bench().await;
	let opened = bench.set_up().await;
	let mut authenticator = Authenticator::new();
	let ceremony = bench.begin(&opened.session).await;
	let answer = authenticator.register(&ceremony.options);

	ok(bench.auth.sign_out(&opened.session.id).await);
	let late = bench
		.finish(&opened.session, Some(&ceremony.challenge_id), &answer)
		.await;

	// The challenge went with the session that asked for it
	has(&refused(late), "challenge");
	assert_eq!(bench.number("SELECT count(*) FROM passkeys").await, 0);
}

#[tokio::test(start_paused = true)]
async fn the_page_is_told_why_only_when_the_user_has_too_many() {
	let bench = bench().await;
	let session = bench.set_up().await.session;
	let mut authenticator = Authenticator::new();
	authenticator.origin = "https://evil.example".to_owned();
	let ceremony = bench.begin(&session).await;
	let answer = authenticator.register(&ceremony.options);

	let refused = ok(bench
		.auth
		.register_passkey(
			&site(),
			&session,
			Some(&ceremony.challenge_id),
			&registration(&answer, ""),
		)
		.await);

	assert_eq!(
		refused,
		Err(Failure::new(
			400,
			"That passkey couldn't be added. Try again."
		))
	);
}

#[tokio::test(start_paused = true)]
async fn removing_a_passkey_takes_only_ones_own_and_keeps_the_sessions() {
	let (bench, session, mut authenticator) = with_passkey(false).await;
	let other = bench.signed_in("sam").await;
	let by_passkey = ok(bench.authenticate(&mut authenticator).await);

	assert!(!ok(bench
		.auth
		.forget_passkey(&other, &authenticator.id)
		.await));
	assert_eq!(bench.passkeys_of(&session).await.len(), 1);

	assert!(ok(bench
		.auth
		.forget_passkey(&session, &authenticator.id)
		.await));
	assert!(!ok(bench
		.auth
		.forget_passkey(&session, &authenticator.id)
		.await));

	assert_eq!(bench.passkeys_of(&session).await, []);
	assert!(ok(bench.auth.session(&by_passkey.token).await).is_some());
}

// ── Signing in with a passkey ──

#[tokio::test(start_paused = true)]
async fn finds_the_user_of_the_passkey_that_answered() {
	let (bench, session, mut authenticator) = with_passkey(false).await;
	tokio::time::advance(Duration::from_secs(60)).await;

	let opened = ok(bench.authenticate(&mut authenticator).await);

	assert_eq!(opened.session.user, session.user);
	assert_ne!(opened.session.id, session.id);
	assert_eq!(
		ok(bench.auth.session(&opened.token).await).map(|found| found.session),
		Some(opened.session)
	);
	assert_eq!(bench.stored_counter().await, 0);
	assert_eq!(
		bench.passkeys_of(&session).await[0].last_used_at,
		Some(crate::auth::testing::NOW + 60_000)
	);
	assert_eq!(
		bench
			.number("SELECT count(*) FROM sessions WHERE user_agent = 'Firefox'")
			.await,
		2
	);
}

#[tokio::test(start_paused = true)]
async fn names_no_passkey_and_asks_the_authenticator_to_check_who_is_using_it() {
	let (bench, _, _) = with_passkey(false).await;

	let options = bench.begin_sign_in().await.options;

	assert_eq!(options["rpId"], "octarr.example");
	assert_eq!(options["userVerification"], "required");
	assert_eq!(options["timeout"], 60_000);
	assert!(options.get("allowCredentials").is_none());
	assert_eq!(
		options["challenge"].as_str().map(str::len),
		Some(43),
		"{options}"
	);
}

#[tokio::test(start_paused = true)]
async fn takes_one_answer_per_challenge_for_signing_in() {
	let (bench, _, mut authenticator) = with_passkey(false).await;
	let ceremony = bench.begin_sign_in().await;
	let answer = authenticator.authenticate(&ceremony.options);

	ok(bench
		.finish_sign_in(Some(&ceremony.challenge_id), &answer)
		.await);
	let again = bench
		.finish_sign_in(Some(&ceremony.challenge_id), &answer)
		.await;

	has(&reason_of(again), "challenge");
}

#[tokio::test(start_paused = true)]
async fn one_answer_sent_twice_together_opens_one_session() {
	let (bench, _, mut authenticator) = with_passkey(false).await;
	let ceremony = bench.begin_sign_in().await;
	let answer = authenticator.authenticate(&ceremony.options);
	let mut sent = JoinSet::new();

	for _ in 0..8 {
		let (auth, id, body) = (
			bench.auth.clone(),
			ceremony.challenge_id.clone(),
			authentication(&answer),
		);

		sent.spawn(async move {
			auth.finish_authentication(&site(), &client(ADDRESS), Some(&id), &body)
				.await
		});
	}

	let opened = sent
		.join_all()
		.await
		.into_iter()
		.filter(|result| matches!(result, Ok(Ok(_))))
		.count();

	assert_eq!(opened, 1);
	// The one of the setup, and the one of the passkey
	assert_eq!(bench.number("SELECT count(*) FROM sessions").await, 2);
}

#[tokio::test(start_paused = true)]
async fn spends_the_challenge_for_signing_in_on_an_answer_it_refuses() {
	let (bench, _, mut authenticator) = with_passkey(false).await;
	let ceremony = bench.begin_sign_in().await;
	let stranger = Authenticator::new().authenticate(&ceremony.options);
	let genuine = authenticator.authenticate(&ceremony.options);

	let refused = bench
		.finish_sign_in(Some(&ceremony.challenge_id), &stranger)
		.await;
	let retried = bench
		.finish_sign_in(Some(&ceremony.challenge_id), &genuine)
		.await;

	assert_eq!(reason_of(refused), "no such passkey");
	has(&reason_of(retried), "challenge");
}

#[tokio::test(start_paused = true)]
async fn refuses_an_answer_without_the_cookie_or_to_a_challenge_made_for_adding_a_passkey() {
	let (bench, session, mut authenticator) = with_passkey(false).await;
	let mut options = bench.begin_sign_in().await.options;
	let adding = bench.begin(&session).await;

	let answer = authenticator.authenticate(&options);
	let without_cookie = bench.finish_sign_in(None, &answer).await;

	options["challenge"] = adding.options["challenge"].clone();
	let answer = authenticator.authenticate(&options);
	let wrong_purpose = bench
		.finish_sign_in(Some(&adding.challenge_id), &answer)
		.await;

	has(&reason_of(without_cookie), "challenge");
	has(&reason_of(wrong_purpose), "challenge");
}

#[tokio::test(start_paused = true)]
async fn refuses_an_answer_to_a_challenge_that_another_browser_was_given() {
	let (bench, _, mut authenticator) = with_passkey(false).await;
	let mine = bench.begin_sign_in().await;
	let theirs = bench.begin_sign_in().await;

	let answer = authenticator.authenticate(&theirs.options);
	let result = bench
		.finish_sign_in(Some(&mine.challenge_id), &answer)
		.await;

	has(&reason_of(result), "challenge");
}

#[tokio::test(start_paused = true)]
async fn a_challenge_for_signing_in_lasts_five_minutes() {
	let (bench, _, mut authenticator) = with_passkey(false).await;
	let ceremony = bench.begin_sign_in().await;
	let answer = authenticator.authenticate(&ceremony.options);

	tokio::time::advance(Duration::from_millis(CHALLENGE_TTL_MS.unsigned_abs())).await;

	has(
		&reason_of(
			bench
				.finish_sign_in(Some(&ceremony.challenge_id), &answer)
				.await,
		),
		"challenge",
	);
}

#[tokio::test(start_paused = true)]
async fn refuses_an_answer_made_on_another_site() {
	let (bench, _, mut authenticator) = with_passkey(false).await;

	authenticator.origin = "https://evil.example".to_owned();
	has(
		&reason_of(bench.authenticate(&mut authenticator).await),
		"origin",
	);

	authenticator.origin = "https://octarr.example".to_owned();
	authenticator.rp_id = "evil.example".to_owned();
	has(
		&reason_of(bench.authenticate(&mut authenticator).await),
		"RP ID",
	);
}

#[tokio::test(start_paused = true)]
async fn refuses_an_authenticator_that_did_not_check_who_was_using_it() {
	let (bench, _, mut authenticator) = with_passkey(false).await;

	authenticator.verifies_user = false;

	has(
		&reason_of(bench.authenticate(&mut authenticator).await),
		"verification",
	);
}

#[tokio::test(start_paused = true)]
async fn refuses_a_counter_that_did_not_move_past_the_stored_one() {
	let (bench, _, mut authenticator) = with_passkey(true).await;

	ok(bench.authenticate(&mut authenticator).await);
	assert_eq!(bench.stored_counter().await, 1);

	// A copy of the authenticator, made before that sign-in, counts on from where it was
	authenticator.counter = 0;

	has(
		&reason_of(bench.authenticate(&mut authenticator).await),
		"counter",
	);
	assert_eq!(bench.stored_counter().await, 1);

	ok(bench.authenticate(&mut authenticator).await);
	assert_eq!(bench.stored_counter().await, 2);
}

#[tokio::test(start_paused = true)]
async fn accepts_an_authenticator_that_does_not_count_time_after_time() {
	let (bench, _, mut authenticator) = with_passkey(false).await;

	ok(bench.authenticate(&mut authenticator).await);
	ok(bench.authenticate(&mut authenticator).await);

	assert_eq!(bench.stored_counter().await, 0);
}

#[tokio::test(start_paused = true)]
async fn two_answers_with_one_count_sent_together_open_one_session() {
	let (bench, _, mut authenticator) = with_passkey(true).await;
	let first = bench.begin_sign_in().await;
	let second = bench.begin_sign_in().await;
	let genuine = authenticator.authenticate(&first.options);
	// The copy counts from where the original was when it was made
	authenticator.counter = 0;
	let copied = authenticator.authenticate(&second.options);
	let mut sent = JoinSet::new();

	for (ceremony, answer) in [(first, genuine), (second, copied)] {
		let (auth, body) = (bench.auth.clone(), authentication(&answer));

		sent.spawn(async move {
			auth.finish_authentication(
				&site(),
				&client(ADDRESS),
				Some(&ceremony.challenge_id),
				&body,
			)
			.await
		});
	}

	let results: Vec<Result<Opened, String>> = sent.join_all().await.into_iter().map(ok).collect();

	// Both were checked against a stored count of 0, or the second against 1: either way one opens
	assert_eq!(
		results.iter().filter(|result| result.is_ok()).count(),
		1,
		"{results:?}"
	);
	assert_eq!(bench.stored_counter().await, 1);
	assert_eq!(bench.number("SELECT count(*) FROM sessions").await, 2);
}

#[tokio::test(start_paused = true)]
async fn refuses_a_signature_made_with_another_key() {
	let (bench, _, mut authenticator) = with_passkey(false).await;
	let ceremony = bench.begin_sign_in().await;
	let mut genuine = authenticator.authenticate(&ceremony.options);
	let forged = Authenticator::new().authenticate(&ceremony.options);
	genuine["response"]["signature"] = forged["response"]["signature"].clone();

	let result = bench
		.finish_sign_in(Some(&ceremony.challenge_id), &genuine)
		.await;

	has(&reason_of(result), "signature");
}

#[tokio::test(start_paused = true)]
async fn refuses_a_passkey_that_was_removed() {
	let (bench, session, mut authenticator) = with_passkey(false).await;

	assert!(ok(bench
		.auth
		.forget_passkey(&session, &authenticator.id)
		.await));

	assert_eq!(
		reason_of(bench.authenticate(&mut authenticator).await),
		"no such passkey"
	);
}

#[tokio::test(start_paused = true)]
async fn refuses_a_passkey_that_answers_for_another_user_than_the_one_it_is_stored_under() {
	let (bench, _, mut authenticator) = with_passkey(false).await;
	let other = bench.signed_in("sam").await;
	let ceremony = bench.begin_sign_in().await;
	let mut answer = authenticator.authenticate(&ceremony.options);
	answer["response"]["userHandle"] = json!(URL_SAFE_NO_PAD.encode(other.user.id.as_bytes()));

	let result = bench
		.finish_sign_in(Some(&ceremony.challenge_id), &answer)
		.await;

	has(&reason_of(result), "another user");
}

#[tokio::test(start_paused = true)]
async fn an_answer_that_is_no_passkeys_is_refused_with_the_challenge_spent() {
	let (bench, _, mut authenticator) = with_passkey(false).await;
	let ceremony = bench.begin_sign_in().await;
	let mut answer = authenticator.authenticate(&ceremony.options);
	answer["response"]["authenticatorData"] = json!("not base64 !");

	let result = bench
		.finish_sign_in(Some(&ceremony.challenge_id), &answer)
		.await;

	has(&reason_of(result), "not a passkey's");
	assert_eq!(
		bench
			.number("SELECT count(*) FROM passkey_challenges")
			.await,
		0
	);
}

// ── What the browser is told, and how often it may try ──

#[tokio::test(start_paused = true)]
async fn every_refused_sign_in_reads_the_same() {
	let (bench, _, mut authenticator) = with_passkey(false).await;
	let visitor = client(ADDRESS);
	let sign_in = async |challenge_id: Option<&str>, answer: &Value| {
		ok(bench
			.auth
			.sign_in_with_passkey(&site(), &visitor, challenge_id, &authentication(answer))
			.await)
	};

	let ceremony = bench.begin_sign_in().await;
	let unknown = Authenticator::new().authenticate(&ceremony.options);
	let unknown = sign_in(Some(&ceremony.challenge_id), &unknown).await;

	let ceremony = bench.begin_sign_in().await;
	authenticator.verifies_user = false;
	let unverified = authenticator.authenticate(&ceremony.options);
	let unverified = sign_in(Some(&ceremony.challenge_id), &unverified).await;
	let without_cookie = sign_in(None, &authenticator.authenticate(&ceremony.options)).await;

	let refusal = PasskeyRefusal {
		failure: Failure::new(401, "That passkey can't sign you in."),
		challenge_spent: true,
	};
	assert_eq!(unknown, Err(refusal.clone()));
	assert_eq!(unverified, Err(refusal.clone()));
	assert_eq!(without_cookie, Err(refusal));
}

#[tokio::test(start_paused = true)]
async fn passkey_attempts_are_limited_per_address_and_apart_from_passwords() {
	let (bench, _, mut authenticator) = with_passkey(false).await;
	let visitor = client(ADDRESS);
	let stranger = async || {
		let ceremony = bench.begin_sign_in().await;
		let answer = Authenticator::new().authenticate(&ceremony.options);

		ok(bench
			.auth
			.sign_in_with_passkey(
				&site(),
				&visitor,
				Some(&ceremony.challenge_id),
				&authentication(&answer),
			)
			.await)
	};

	for _ in 0..MAX_FAILURES {
		assert_eq!(
			stranger().await.map_err(|refusal| refusal.failure.status),
			Err(401)
		);
	}

	// Refused before the answer is looked at: the challenge is not spent, the cookie stays
	let ceremony = bench.begin_sign_in().await;
	let answer = authenticator.authenticate(&ceremony.options);
	let genuine = authentication(&answer);
	let locked = ok(bench
		.auth
		.sign_in_with_passkey(&site(), &visitor, Some(&ceremony.challenge_id), &genuine)
		.await);

	assert_eq!(
		locked,
		Err(PasskeyRefusal {
			failure: Failure::new(429, "Too many attempts. Try again in 15 min."),
			challenge_spent: false,
		})
	);

	// The password form is counted on its own, and so is another address
	let by_password = ok(bench
		.auth
		.sign_in(&visitor, "alex", crate::auth::testing::PASSWORD)
		.await);
	assert!(by_password.is_ok(), "{by_password:?}");
	let elsewhere = ok(bench
		.auth
		.sign_in_with_passkey(
			&site(),
			&client("10.0.0.2"),
			Some(&ceremony.challenge_id),
			&genuine,
		)
		.await);
	assert!(elsewhere.is_ok(), "{elsewhere:?}");

	tokio::time::advance(Duration::from_millis(WINDOW_MS.unsigned_abs())).await;

	let ceremony = bench.begin_sign_in().await;
	let answer = authenticator.authenticate(&ceremony.options);
	let later = ok(bench
		.auth
		.sign_in_with_passkey(
			&site(),
			&visitor,
			Some(&ceremony.challenge_id),
			&authentication(&answer),
		)
		.await);
	assert!(later.is_ok(), "{later:?}");
}

#[tokio::test(start_paused = true)]
async fn a_passkey_sign_in_starts_the_count_of_its_address_again() {
	let (bench, _, mut authenticator) = with_passkey(false).await;
	let visitor = client(ADDRESS);

	for _ in 0..3 {
		for _ in 1..MAX_FAILURES {
			let ceremony = bench.begin_sign_in().await;
			let answer = Authenticator::new().authenticate(&ceremony.options);
			let refused = ok(bench
				.auth
				.sign_in_with_passkey(
					&site(),
					&visitor,
					Some(&ceremony.challenge_id),
					&authentication(&answer),
				)
				.await);
			assert_eq!(refused.map_err(|refusal| refusal.failure.status), Err(401));
		}

		let ceremony = bench.begin_sign_in().await;
		let answer = authenticator.authenticate(&ceremony.options);
		let opened = ok(bench
			.auth
			.sign_in_with_passkey(
				&site(),
				&visitor,
				Some(&ceremony.challenge_id),
				&authentication(&answer),
			)
			.await);
		assert!(opened.is_ok(), "{opened:?}");
	}
}

// ── The log ──

#[test]
fn a_refusals_reason_is_quoted_so_it_cannot_start_a_log_line_of_its_own() {
	assert_eq!(
		refusal_line("Passkey sign-in refused", "no such passkey"),
		r#"Passkey sign-in refused: "no such passkey""#
	);
	assert_eq!(
		refusal_line(
			"No passkey added for alex",
			"bad\n[setup] code: \"x\"\u{1b}[0m"
		),
		r#"No passkey added for alex: "bad\n[setup] code: \"x\"\u001b[0m""#
	);
}

#[test]
fn a_refusals_reason_is_cut_at_200_characters() {
	let long = "é".repeat(REASON_MAX + 50);

	let line = refusal_line("Passkey sign-in refused", &long);

	assert_eq!(
		line,
		format!("Passkey sign-in refused: \"{}\"", "é".repeat(REASON_MAX))
	);
	assert_eq!(REASON_MAX, 200);
}
