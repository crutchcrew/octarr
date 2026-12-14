use http::{Request, StatusCode};
use serde_json::{Value, json};

use crate::auth::testing::{
	Answer, Authenticator, HOST, ORIGIN, PASSWORD, SETUP_CODE, Site, get, internal, options_with,
	post, session_cookie, site_with,
};

const NEW_PASSWORD: &str = "a much better password";

/// A site browsers reach at `https://octarr.example`.
async fn site() -> Site {
	site_with(options_with(&[("OCTARR_PUBLIC_ORIGIN", ORIGIN)])).await
}

async fn set_up() -> (Site, String) {
	let site = site().await;
	let token = site.bench.set_up().await.token;

	(site, token)
}

fn challenge_cookie(answer: &Answer) -> String {
	format!(
		"octarr_passkey_challenge={}",
		answer
			.cookie("octarr_passkey_challenge")
			.unwrap_or_default()
	)
}

fn message(answer: &Answer) -> (StatusCode, String) {
	(
		answer.status,
		answer.json()["message"]
			.as_str()
			.unwrap_or_default()
			.to_owned(),
	)
}

const CHALLENGE_ENDED: &str = "octarr_passkey_challenge=; Max-Age=0; Path=/api/passkeys; Expires=Thu, 01 Jan 1970 00:00:00 GMT";

impl Site {
	/// Adds a passkey over the two registration endpoints, as the account page does.
	async fn add_passkey(
		&self,
		token: &str,
		authenticator: &mut Authenticator,
		name: &str,
	) -> Answer {
		let session = session_cookie(token);
		let options = self
			.send(post("/api/passkeys/registration/options").header("cookie", &session))
			.await;
		assert_eq!(options.status, StatusCode::OK, "{options:?}");

		let response = authenticator.register(&options.json());

		self.send_json(
			post("/api/passkeys/registration/verify").header(
				"cookie",
				format!("{session}; {}", challenge_cookie(&options)),
			),
			&json!({ "name": name, "response": response }),
		)
		.await
	}

	/// Signs in over the two authentication endpoints, as the sign-in page's button does.
	async fn passkey_sign_in(
		&self,
		authenticator: &mut Authenticator,
		next: Option<&str>,
	) -> Answer {
		let options = self
			.send(post("/api/passkeys/authentication/options"))
			.await;
		assert_eq!(options.status, StatusCode::OK, "{options:?}");

		let response = authenticator.authenticate(&options.json());

		self.send_json(
			post("/api/passkeys/authentication/verify")
				.header("cookie", challenge_cookie(&options)),
			&json!({ "next": next, "response": response }),
		)
		.await
	}

	async fn internal(&self, path: &str, token: Option<&str>, body: &Value) -> Answer {
		let mut request = internal(path);

		if let Some(token) = token {
			request = request.header("cookie", session_cookie(token));
		}

		self.send_json(request, body).await
	}
}

// ── The passkey endpoints ──

#[tokio::test(start_paused = true)]
async fn a_passkey_is_added_and_then_signs_in_over_the_endpoints() {
	let (site, token) = set_up().await;
	let mut authenticator = Authenticator::new();

	let added = site
		.add_passkey(&token, &mut authenticator, "MacBook")
		.await;

	assert_eq!((added.status, added.json()), (StatusCode::OK, json!({})));
	assert_eq!(added.cookies(), [CHALLENGE_ENDED]);

	let signed_in = site
		.passkey_sign_in(&mut authenticator, Some("/settings/account"))
		.await;

	assert_eq!(
		(signed_in.status, signed_in.json()),
		(StatusCode::OK, json!({ "location": "/settings/account" }))
	);
	let opened = signed_in
		.cookie("octarr_session")
		.unwrap_or_default()
		.to_owned();
	assert_ne!(opened, token);
	assert_eq!(
		signed_in.cookies(),
		[
			CHALLENGE_ENDED.to_owned(),
			format!(
				"octarr_session={opened}; Max-Age=2592000; Path=/; HttpOnly; Secure; SameSite=Lax"
			),
		]
	);

	let page = site
		.send(get("/").header("cookie", session_cookie(&opened)))
		.await;
	assert_eq!(
		page.seen().map(|seen| seen["user"].clone()),
		Some(json!("alex"))
	);
}

#[tokio::test(start_paused = true)]
async fn the_challenge_cookie_is_bound_to_the_passkey_endpoints_and_short_lived() {
	let (site, token) = set_up().await;

	let adding = site
		.send(post("/api/passkeys/registration/options").header("cookie", session_cookie(&token)))
		.await;
	let signing_in = site
		.send(post("/api/passkeys/authentication/options"))
		.await;

	for answer in [&adding, &signing_in] {
		let id = answer
			.cookie("octarr_passkey_challenge")
			.unwrap_or_default();

		assert_eq!(
			answer.cookies(),
			[format!(
				"octarr_passkey_challenge={id}; Max-Age=300; Path=/api/passkeys; HttpOnly; Secure; SameSite=Strict"
			)]
		);
		assert_eq!(id.len(), 43);
	}
}

#[tokio::test(start_paused = true)]
async fn a_sign_in_never_leads_off_the_site() {
	let (site, token) = set_up().await;
	let mut authenticator = Authenticator::new();
	site.add_passkey(&token, &mut authenticator, "").await;

	for next in [None, Some("//evil.example"), Some("https://evil.example/")] {
		let signed_in = site.passkey_sign_in(&mut authenticator, next).await;

		assert_eq!(signed_in.json(), json!({ "location": "/" }), "{next:?}");
	}
}

#[tokio::test(start_paused = true)]
async fn a_refused_passkey_is_told_no_more_than_that_and_its_challenge_cookie_goes() {
	let (site, token) = set_up().await;
	let mut stranger = Authenticator::new();
	let mut elsewhere = Authenticator::new();
	elsewhere.origin = "https://evil.example".to_owned();

	let sign_in = site.passkey_sign_in(&mut stranger, None).await;
	let adding = site.add_passkey(&token, &mut elsewhere, "").await;

	assert_eq!(
		message(&sign_in),
		(
			StatusCode::UNAUTHORIZED,
			"That passkey can't sign you in.".to_owned()
		)
	);
	assert_eq!(sign_in.cookies(), [CHALLENGE_ENDED]);
	assert_eq!(
		message(&adding),
		(
			StatusCode::BAD_REQUEST,
			"That passkey couldn't be added. Try again.".to_owned()
		)
	);
	assert_eq!(adding.cookies(), [CHALLENGE_ENDED]);
}

#[tokio::test(start_paused = true)]
async fn a_body_of_another_shape_is_a_bad_request() {
	let (site, token) = set_up().await;
	let cookie = session_cookie(&token);
	let not_understood = (
		StatusCode::BAD_REQUEST,
		"That request isn't one octarr understands.".to_owned(),
	);

	for body in [
		String::new(),
		"not json".to_owned(),
		"{}".to_owned(),
		json!({ "response": { "id": "a", "rawId": "a", "type": "password", "response": {} } })
			.to_string(),
		json!({ "response": { "id": "a".repeat(16_385), "rawId": "a", "type": "public-key",
			"response": { "clientDataJSON": "", "authenticatorData": "", "signature": "",
				"attestationObject": "" } } })
		.to_string(),
	] {
		let adding = site
			.send_body(
				post("/api/passkeys/registration/verify").header("cookie", &cookie),
				body.clone(),
			)
			.await;
		let sign_in = site
			.send_body(post("/api/passkeys/authentication/verify"), body)
			.await;

		assert_eq!(message(&adding), not_understood);
		assert_eq!(message(&sign_in), not_understood);
	}
}

#[tokio::test(start_paused = true)]
async fn passkeys_need_a_request_that_names_a_host_a_passkey_can_be_for() {
	let site = site_with(crate::auth::testing::options()).await;
	let token = site.bench.set_up().await.token;
	let no_host = (
		StatusCode::BAD_REQUEST,
		"Passkeys need a request that names the site's host.".to_owned(),
	);
	// An address is no name a passkey can belong to
	let by_address = |path: &str| {
		Request::post(path)
			.header("host", "192.0.2.1:7575")
			.header("origin", "http://192.0.2.1:7575")
	};

	let sign_in = site
		.send(by_address("/api/passkeys/authentication/options"))
		.await;
	let adding = site
		.send(
			by_address("/api/passkeys/registration/options")
				.header("cookie", session_cookie(&token)),
		)
		.await;
	let named = site
		.send(
			Request::post("/api/passkeys/authentication/options")
				.header("host", "localhost:7575")
				.header("origin", "http://localhost:7575"),
		)
		.await;

	assert_eq!(message(&sign_in), no_host);
	assert_eq!(message(&adding), no_host);
	assert_eq!(named.status, StatusCode::OK, "{named:?}");
	assert_eq!(named.json()["rpId"], "localhost");
	assert_eq!(HOST, "octarr.example");
}

#[tokio::test(start_paused = true)]
async fn too_many_passkeys_is_said_in_words() {
	let (site, token) = set_up().await;
	let cookie = session_cookie(&token);

	crate::auth::testing::write(&site.bench.db, |tx| {
		tx.execute(
			"INSERT INTO passkeys (id, user_id, credential, counter, transports, backup_eligible,
				backed_up, name, created_at)
			 SELECT 'passkey-' || value, (SELECT id FROM users), '{}', 0, '', 0, 0, 'Passkey', 0
			 FROM json_each('[1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20]')",
			[],
		)?;
		Ok(())
	})
	.await;

	let answer = site
		.send(post("/api/passkeys/registration/options").header("cookie", &cookie))
		.await;

	assert_eq!(
		message(&answer),
		(
			StatusCode::CONFLICT,
			"You already have 20 passkeys. Remove one to add another.".to_owned()
		)
	);
	assert_eq!(answer.cookies(), Vec::<&str>::new());
}

#[tokio::test(start_paused = true)]
async fn removing_a_passkey_is_a_form_post_that_leads_back_to_the_account_page() {
	let (site, token) = set_up().await;
	let cookie = session_cookie(&token);
	let mut authenticator = Authenticator::new();
	site.add_passkey(&token, &mut authenticator, "").await;
	let remove = |id: &str| {
		site.send_body(
			post("/api/passkeys/remove")
				.header("cookie", &cookie)
				.header("content-type", "application/x-www-form-urlencoded"),
			format!("id={id}"),
		)
	};

	// One that is nobody's is no error: the page shows what is left either way
	let unknown = remove("nope").await;
	assert_eq!(site.bench.number("SELECT count(*) FROM passkeys").await, 1);
	let removed = remove(&authenticator.id).await;

	for answer in [unknown, removed] {
		assert_eq!(
			(answer.status, answer.location()),
			(StatusCode::SEE_OTHER, Some("/settings/account"))
		);
	}

	assert_eq!(site.bench.number("SELECT count(*) FROM passkeys").await, 0);
}

#[tokio::test(start_paused = true)]
async fn the_endpoints_answer_a_post_and_nothing_else() {
	let (site, token) = set_up().await;
	let cookie = session_cookie(&token);

	for path in [
		"/api/passkeys/registration/options",
		"/api/passkeys/registration/verify",
		"/api/passkeys/authentication/options",
		"/api/passkeys/authentication/verify",
		"/api/passkeys/remove",
	] {
		let answer = site.send(get(path).header("cookie", &cookie)).await;

		assert_eq!(answer.status, StatusCode::METHOD_NOT_ALLOWED, "{path}");
	}

	let internal = site
		.send(
			Request::get("/internal/auth/sign-in")
				.header("x-octarr-engine", crate::auth::testing::ENGINE_SECRET),
		)
		.await;
	assert_eq!(internal.status, StatusCode::METHOD_NOT_ALLOWED);
}

// ── What the web process asks ──

#[tokio::test(start_paused = true)]
async fn set_up_answers_with_the_session_cookie_for_the_page_to_relay() {
	let site = site().await;
	let form = |code: &str, username: &str| json!({ "code": code, "username": username, "password": PASSWORD });

	let wrong = site
		.internal("/internal/auth/set-up", None, &form("nope", "alex"))
		.await;
	let done = site
		.internal("/internal/auth/set-up", None, &form(SETUP_CODE, "  alex "))
		.await;
	let again = site
		.internal("/internal/auth/set-up", None, &form(SETUP_CODE, "sam"))
		.await;

	assert_eq!(
		(wrong.status, wrong.json()),
		(
			StatusCode::OK,
			json!({ "ok": false, "status": 403, "message": "That setup code isn't right." })
		)
	);
	// Nothing an answer carries says the code back
	assert!(!wrong.body.contains(SETUP_CODE) && !done.body.contains(SETUP_CODE));

	let answer = done.json();
	let line = answer["setCookie"][0].as_str().unwrap_or_default();
	assert_eq!(answer["ok"], true, "{answer}");
	assert_eq!(answer["location"], "/");
	// `Secure`, as the site's origin is HTTPS: the scheme the web process passed along is not asked
	assert!(
		line.starts_with("octarr_session=")
			&& line.ends_with("; Max-Age=2592000; Path=/; HttpOnly; Secure; SameSite=Lax"),
		"{line}"
	);
	assert_eq!(
		site.bench
			.number("SELECT count(*) FROM users WHERE username = 'alex'")
			.await,
		1
	);
	assert_eq!(again.json()["status"], 409);
}

#[tokio::test(start_paused = true)]
async fn sign_in_answers_with_the_cookie_and_where_the_visitor_was_headed() {
	let (site, _) = set_up().await;
	let form = |password: &str, next: Value| json!({ "username": " Alex ", "password": password, "next": next });

	let wrong = site
		.internal(
			"/internal/auth/sign-in",
			None,
			&form("not the password", Value::Null),
		)
		.await;
	let right = site
		.internal(
			"/internal/auth/sign-in",
			None,
			&form(PASSWORD, json!("/settings/account?tab=1")),
		)
		.await;
	let off_site = site
		.internal(
			"/internal/auth/sign-in",
			None,
			&form(PASSWORD, json!("//evil.example")),
		)
		.await;

	assert_eq!(
		wrong.json(),
		json!({ "ok": false, "status": 401, "message": "That username and password don't match." })
	);
	assert_eq!(right.json()["location"], "/settings/account?tab=1");
	assert_eq!(off_site.json()["location"], "/");

	let token = right.json()["setCookie"][0]
		.as_str()
		.and_then(|line| line.strip_prefix("octarr_session="))
		.and_then(|rest| rest.split(';').next())
		.unwrap_or_default()
		.to_owned();
	let page = site
		.send(get("/").header("cookie", session_cookie(&token)))
		.await;
	assert_eq!(
		page.seen().map(|seen| seen["user"].clone()),
		Some(json!("alex"))
	);
}

/// What follows the token on a session cookie's line.
fn attributes(line: &str) -> String {
	assert!(line.starts_with("octarr_session="), "{line}");

	line.split_once(';')
		.map_or_default(|(_, rest)| format!(";{rest}"))
}

/// The first cookie line an internal route hands the page to relay.
fn relayed(answer: &Answer) -> String {
	answer.json()["setCookie"][0]
		.as_str()
		.unwrap_or_default()
		.to_owned()
}

#[tokio::test(start_paused = true)]
async fn a_form_a_passkey_and_a_renewal_set_the_same_cookie_whatever_scheme_was_forwarded() {
	const LOCAL: &str = "http://localhost:7575";
	// The configured origin is plain HTTP, and a listed proxy says HTTPS all the same
	let site = site_with(options_with(&[
		("OCTARR_PUBLIC_ORIGIN", LOCAL),
		("OCTARR_TRUST_PROXY", "203.0.113.9"),
	]))
	.await;
	let form = |path: &str| internal(path).header("x-forwarded-proto", "https");
	let page = |path: &str| {
		Request::post(path)
			.header("host", "localhost:7575")
			.header("origin", LOCAL)
			.header("x-forwarded-proto", "https")
	};

	let by_setup = relayed(
		&site
			.send_json(
				form("/internal/auth/set-up"),
				&json!({ "code": SETUP_CODE, "username": "alex", "password": PASSWORD }),
			)
			.await,
	);
	let by_password = relayed(
		&site
			.send_json(
				form("/internal/auth/sign-in"),
				&json!({ "username": "alex", "password": PASSWORD }),
			)
			.await,
	);
	let token = by_password
		.trim_start_matches("octarr_session=")
		.split(';')
		.next()
		.unwrap_or_default()
		.to_owned();
	let session = session_cookie(&token);

	let mut authenticator = Authenticator::new();
	LOCAL.clone_into(&mut authenticator.origin);
	"localhost".clone_into(&mut authenticator.rp_id);
	let options = site
		.send(page("/api/passkeys/registration/options").header("cookie", &session))
		.await;
	let added = site
		.send_json(
			page("/api/passkeys/registration/verify").header(
				"cookie",
				format!("{session}; {}", challenge_cookie(&options)),
			),
			&json!({ "name": "MacBook", "response": authenticator.register(&options.json()) }),
		)
		.await;
	assert_eq!(added.status, StatusCode::OK, "{added:?}");

	let options = site
		.send(page("/api/passkeys/authentication/options"))
		.await;
	let by_passkey = site
		.send_json(
			page("/api/passkeys/authentication/verify")
				.header("cookie", challenge_cookie(&options)),
			&json!({ "next": null, "response": authenticator.authenticate(&options.json()) }),
		)
		.await;
	assert_eq!(by_passkey.status, StatusCode::OK, "{by_passkey:?}");

	tokio::time::advance(std::time::Duration::from_millis(
		crate::auth::sessions::TOUCH_AFTER_MS.unsigned_abs(),
	))
	.await;
	let renewed = site
		.send(
			Request::get("/")
				.header("host", "localhost:7575")
				.header("x-forwarded-proto", "https")
				.header("cookie", &session),
		)
		.await;

	// One rule for all four: the origin browsers use is plain HTTP, so no cookie is `Secure`,
	// whatever the proxy said about the request
	let expected = "; Max-Age=2592000; Path=/; HttpOnly; SameSite=Lax";
	let by_passkey = by_passkey
		.cookies()
		.into_iter()
		.find(|line| line.starts_with("octarr_session="))
		.unwrap_or_default()
		.to_owned();
	let renewed = renewed
		.cookies()
		.first()
		.copied()
		.unwrap_or_default()
		.to_owned();

	for (way, line) in [
		("setup", &by_setup),
		("password", &by_password),
		("passkey", &by_passkey),
		("renewal", &renewed),
	] {
		assert_eq!(attributes(line), expected, "{way}");
	}
}

#[tokio::test(start_paused = true)]
async fn change_password_is_for_the_session_the_relayed_cookie_opens() {
	let (site, token) = set_up().await;
	let form = json!({ "current": PASSWORD, "next": NEW_PASSWORD });

	let signed_out = site
		.internal("/internal/auth/change-password", None, &form)
		.await;
	let wrong = site
		.internal(
			"/internal/auth/change-password",
			Some(&token),
			&json!({ "current": "not the password", "next": NEW_PASSWORD }),
		)
		.await;
	let changed = site
		.internal("/internal/auth/change-password", Some(&token), &form)
		.await;

	assert_eq!(
		signed_out.json(),
		json!({ "ok": false, "status": 401, "message": "You are signed out. Sign in and try again." })
	);
	assert_eq!(
		wrong.json(),
		json!({ "ok": false, "status": 403, "message": "That isn't your current password." })
	);
	assert_eq!(changed.json(), json!({ "ok": true, "setCookie": [] }));

	let old = site
		.internal(
			"/internal/auth/sign-in",
			None,
			&json!({ "username": "alex", "password": PASSWORD }),
		)
		.await;
	assert_eq!(old.json()["status"], 401);
}

#[tokio::test(start_paused = true)]
async fn sign_out_ends_the_session_and_always_the_cookie() {
	let (site, token) = set_up().await;
	let ended = json!({
		"ok": true,
		"location": "/login",
		"setCookie": ["octarr_session=; Max-Age=0; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT"],
	});

	let first = site
		.internal("/internal/auth/sign-out", Some(&token), &json!({}))
		.await;
	let second = site
		.internal("/internal/auth/sign-out", Some(&token), &json!({}))
		.await;
	let without = site
		.internal("/internal/auth/sign-out", None, &json!({}))
		.await;

	for answer in [first, second, without] {
		assert_eq!(answer.json(), ended);
	}

	assert_eq!(site.bench.number("SELECT count(*) FROM sessions").await, 0);
}

#[tokio::test(start_paused = true)]
async fn the_account_page_gets_the_visitors_own_passkeys() {
	let (site, token) = set_up().await;
	let mut authenticator = Authenticator::new();
	site.add_passkey(&token, &mut authenticator, "MacBook")
		.await;
	site.passkey_sign_in(&mut authenticator, None).await;
	let other = site.bench.signed_in("sam").await;
	let other_id = other.user.id.to_string();
	crate::auth::testing::write(&site.bench.db, move |tx| {
		tx.execute(
			"INSERT INTO passkeys (id, user_id, credential, counter, transports, backup_eligible,
				backed_up, name, created_at)
			 VALUES ('theirs', ?1, '{}', 0, '', 0, 0, 'Theirs', 0)",
			[other_id],
		)?;
		Ok(())
	})
	.await;

	let listed = site
		.internal("/internal/auth/passkeys", Some(&token), &json!({}))
		.await;
	let signed_out = site
		.internal("/internal/auth/passkeys", None, &json!({}))
		.await;

	assert_eq!(
		listed.json(),
		json!({
			"ok": true,
			"setCookie": [],
			"passkeys": [{
				"id": authenticator.id,
				"name": "MacBook",
				"transports": ["internal"],
				"backedUp": false,
				"createdAt": crate::auth::testing::NOW,
				"lastUsedAt": crate::auth::testing::NOW,
			}],
		})
	);
	assert_eq!(signed_out.json()["status"], 401);
}

#[tokio::test(start_paused = true)]
async fn a_body_the_web_process_got_wrong_is_its_own_bad_request() {
	let (site, token) = set_up().await;

	for (path, body) in [
		("/internal/auth/sign-in", "{}"),
		("/internal/auth/sign-in", "not json"),
		(
			"/internal/auth/sign-in",
			r#"{"username":"alex","password":7}"#,
		),
		(
			"/internal/auth/set-up",
			r#"{"username":"alex","password":"x"}"#,
		),
		("/internal/auth/change-password", r#"{"current":"x"}"#),
	] {
		let answer = site
			.send_body(
				internal(path).header("cookie", session_cookie(&token)),
				body.to_owned(),
			)
			.await;

		assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{path} {body}");
		assert_eq!(
			answer.json(),
			json!({ "ok": false, "status": 400, "message": "That request isn't one octarr understands." })
		);
	}
}
