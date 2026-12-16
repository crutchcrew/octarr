use std::time::Duration;

use axum::Router;
use axum::routing::{get as on_get, post as on_post};
use http::StatusCode;
use serde_json::{Value, json};

use super::*;
use crate::auth::testing::{
	Answer, Bench, NOW, Site, bench, get, internal, ok, options, post, session_cookie,
	site_with_routes,
};
use crate::auth::{Opened, Options, Principal, RequireScope, Role, TokenMetrics, scope};
use crate::db::DbError;
use crate::metrics::Registry;

const DAY: i64 = 24 * 60 * 60 * 1000;

fn scopes(names: &[&str]) -> Scopes {
	ok(Scopes::parse(names.iter().copied()))
}

/// A token made by the first account, and the session that made it.
async fn token(bench: &Bench, names: &[&str]) -> (Opened, Minted) {
	let opened = bench.set_up().await;
	let minted = ok(bench
		.auth
		.create_token(&opened.session, "ci", scopes(names), None)
		.await);

	match minted {
		Ok(minted) => (opened, minted),
		Err(failure) => panic!("token refused: {failure:?}"),
	}
}

/// What a route that only reads, and one that needs `act:a2`, say about who asked.
fn routes() -> Router {
	async fn read(principal: Principal) -> String {
		principal.ledger_id()
	}

	async fn apply(RequireScope(principal, ..): RequireScope<scope::ActA2>) -> String {
		principal.ledger_id()
	}

	Router::new()
		.route("/api/v1/things", on_get(read).post(read))
		.route("/api/v1/things/apply", on_post(apply))
}

async fn site_and_registry() -> (Site, Registry) {
	let registry = Registry::new();
	let options = Options {
		token_metrics: ok(TokenMetrics::register(&registry)),
		..options()
	};

	(site_with_routes(options, routes()).await, registry)
}

async fn site() -> Site {
	site_and_registry().await.0
}

fn bearer(token: &str) -> String {
	format!("Bearer {token}")
}

fn code(answer: &Answer) -> Value {
	answer.json()["code"].clone()
}

#[test]
fn a_token_has_one_shape() {
	let id = "0123456789abcdef";
	let secret = "A".repeat(43);
	let token = format!("oct_{id}_{secret}");

	assert_eq!(parse(&token), Some((id, secret.as_str())));
	// A secret may have underscores of its own: the id ends at the first
	let underscored = format!("oct_{id}_{}", "_".repeat(43));
	assert_eq!(parse(&underscored).map(|(id, _)| id), Some(id));

	for wrong in [
		format!("OCT_{id}_{secret}"),
		format!("oct_{}_{secret}", id.to_uppercase()),
		format!("oct_{}_{secret}", &id[1..]),
		format!("oct_{id}_{}", &secret[1..]),
		format!("oct_{id}_{secret}A"),
		format!("oct_{id}_{}=", &secret[1..]),
		format!("oct_{id}{secret}"),
		format!(" oct_{id}_{secret}"),
		String::new(),
	] {
		assert_eq!(parse(&wrong), None, "{wrong}");
	}
}

#[test]
fn a_minted_token_parses_and_carries_256_bits() {
	let (id, secret) = ok(mint());
	let token = format!("{PREFIX}{id}_{secret}");

	assert_eq!(parse(&token), Some((id.as_str(), secret.as_str())));
	assert_eq!(
		URL_SAFE_NO_PAD
			.decode(&secret)
			.map(|bytes| bytes.len())
			.ok(),
		Some(32)
	);
	assert_ne!(ok(mint()).1, secret);
}

#[test]
fn scopes_are_parsed_strictly() {
	assert_eq!(scopes(&["read", "act:a1"]), Scopes::DEFAULT);
	assert_eq!(
		scopes(&["approve", "read", "read"]).to_stored(),
		"read approve"
	);
	assert_eq!(
		Scopes::from_stored("read act:a1 act:a2 approve").map(Scopes::to_stored),
		Some("read act:a1 act:a2 approve".to_owned())
	);

	for wrong in [
		&["Read"][..],
		&["act:a3"],
		&["read "],
		&["act"],
		&["read", ""],
		&[],
	] {
		assert!(Scopes::parse(wrong.iter().copied()).is_err(), "{wrong:?}");
	}

	assert_eq!(
		Scopes::parse(["admin"]),
		Err("“admin” isn't a scope.".to_owned())
	);
	assert_eq!(Scopes::from_stored(""), None);
}

#[test]
fn a_secret_is_judged_against_its_own_token_only() {
	let grant = TokenGrant {
		id: "0123456789abcdef".to_owned(),
		name: "ci".to_owned(),
		scopes: Scopes::DEFAULT,
		created_by: User {
			id: uuid::Uuid::nil(),
			username: "alex".to_owned(),
			role: Role::Admin,
		},
		agent: "token:0123456789abcdef".to_owned(),
	};
	let stored = |expires_at: Option<i64>, revoked_at: Option<i64>| Stored {
		grant: grant.clone(),
		last_used_at: None,
		expires_at,
		revoked_at,
	};
	let hash = hash_token("the-secret");

	assert!(hash_matches(Some(&hash), &hash_token("the-secret")));
	assert!(!hash_matches(Some(&hash), &hash_token("another")));
	assert!(!hash_matches(None, &hash_token("the-secret")));
	assert!(!hash_matches(None, &hash_token("")));
	assert_eq!(
		judge(stored(None, None), NOW),
		Checked::Granted(grant.clone())
	);
	assert_eq!(
		judge(stored(Some(NOW + 1), None), NOW),
		Checked::Granted(grant.clone())
	);
	assert_eq!(judge(stored(Some(NOW), None), NOW), Checked::Expired);
	assert_eq!(judge(stored(None, Some(NOW - 1)), NOW), Checked::Revoked);
}

#[tokio::test]
async fn nothing_but_the_hash_is_read_until_the_secret_matches() {
	let bench = bench().await;
	let (_, minted) = token(&bench, &["read"]).await;
	let id = minted.id.clone();
	// A row whose other columns can't be read: reading them is an error a guess would see
	ok(bench
		.db
		.write(move |tx| {
			tx.execute("UPDATE api_tokens SET scopes = '' WHERE id = ?1", [id])?;

			Ok::<_, DbError>(())
		})
		.await);
	let (id, secret) = parse(minted.token.expose()).unwrap_or(("", ""));
	let wrong = format!("{PREFIX}{id}_{}", "A".repeat(secret.len()));

	let guessed = bench.auth.check_token(&wrong).await;
	let held = bench.auth.check_token(minted.token.expose()).await;

	assert!(matches!(guessed, Ok(Checked::Unknown)), "{guessed:?}");
	assert!(held.is_err(), "{held:?}");
}

#[tokio::test]
async fn a_token_is_shown_once_and_only_its_hash_is_kept() {
	let bench = bench().await;
	let (_, minted) = token(&bench, &["read"]).await;
	let shown = minted.token.expose().to_owned();
	let (id, secret) = parse(&shown).unwrap_or_else(|| panic!("not a token: {minted:?}"));

	assert_eq!(id, minted.id);
	assert!(!format!("{minted:?}").contains(secret));
	let rows: Vec<String> = ok(bench
		.db
		.read(|connection| {
			let mut statement = connection.prepare("SELECT * FROM api_tokens")?;
			let width = statement.column_count();
			let rows = statement.query_map([], |row| {
				(0..width)
					.map(|column| {
						row.get::<_, rusqlite::types::Value>(column)
							.map(|value| format!("{value:?}"))
					})
					.collect::<Result<Vec<_>, _>>()
			})?;

			Ok::<_, DbError>(rows.collect::<Result<Vec<_>, _>>()?.concat())
		})
		.await);
	assert!(rows.iter().any(|value| value.contains(&hash_token(secret))));
	assert!(rows.iter().all(|value| !value.contains(secret)));

	let listed = ok(bench.auth.tokens().await);
	assert_eq!(listed.len(), 1);
	assert_eq!(listed[0].id, minted.id);
	assert_eq!(listed[0].name, "ci");
	assert_eq!(listed[0].scopes, scopes(&["read"]));
	assert_eq!(listed[0].created_by, "alex");
	assert_eq!(listed[0].expires_at, None);
}

#[tokio::test]
async fn a_token_needs_a_name_scopes_and_a_lifetime_in_bounds() {
	let bench = bench().await;
	let session = bench.set_up().await.session;
	let create = async |name: &str, scopes: Scopes, days: Option<i64>| {
		ok(bench.auth.create_token(&session, name, scopes, days).await)
			.map(|minted| minted.id)
			.map_err(|failure| (failure.status, failure.message))
	};

	assert_eq!(
		create("  ", Scopes::DEFAULT, None).await,
		Err((422, "Give the token a name.".to_owned()))
	);
	assert!(
		create(&"n".repeat(65), Scopes::DEFAULT, None)
			.await
			.is_err()
	);
	assert!(create("a\u{7}b", Scopes::DEFAULT, None).await.is_err());
	assert!(create("ci", Scopes::empty(), None).await.is_err());
	assert!(create("ci", Scopes::DEFAULT, Some(0)).await.is_err());
	assert!(create("ci", Scopes::DEFAULT, Some(3651)).await.is_err());
	assert!(
		create(&"n".repeat(64), Scopes::DEFAULT, Some(3650))
			.await
			.is_ok()
	);
	assert!(create(" ci ", Scopes::DEFAULT, Some(1)).await.is_ok());

	let names: Vec<String> = ok(bench.auth.tokens().await)
		.into_iter()
		.map(|token| token.name)
		.collect();
	assert!(names.contains(&"ci".to_owned()), "{names:?}");
}

#[tokio::test]
async fn there_are_at_most_a_hundred_live_tokens() {
	let bench = bench().await;
	let session = bench.set_up().await.session;
	let user = session.user.id.to_string();
	ok(bench
		.db
		.write(move |tx| {
			for n in 0..LIVE_MAX {
				tx.execute(
					"INSERT INTO api_tokens (id, secret_hash, name, scopes, created_by, created_at)
					 VALUES (?1, '', 'old', 'read', ?2, 1)",
					rusqlite::params![format!("{n:016x}"), user],
				)?;
			}

			Ok::<_, DbError>(())
		})
		.await);

	let refused = ok(bench
		.auth
		.create_token(&session, "one more", Scopes::DEFAULT, None)
		.await);
	assert_eq!(
		refused.map(|_| ()).map_err(|failure| failure.status),
		Err(409)
	);

	assert_eq!(
		ok(bench
			.auth
			.revoke_token(&session, &format!("{:016x}", 0))
			.await),
		Ok(())
	);
	let made = ok(bench
		.auth
		.create_token(&session, "one more", Scopes::DEFAULT, None)
		.await);
	assert!(made.is_ok());
}

#[tokio::test(start_paused = true)]
async fn a_tokens_use_is_written_at_most_once_a_minute() {
	let bench = bench().await;
	let (_, minted) = token(&bench, &["read"]).await;
	let last_used = async || {
		let id = minted.id.clone();

		ok(bench
			.db
			.read(move |connection| {
				Ok::<_, DbError>(connection.query_row(
					"SELECT last_used_at FROM api_tokens WHERE id = ?1",
					[id],
					|row| row.get::<_, Option<i64>>(0),
				)?)
			})
			.await)
	};
	let check = async || {
		let checked = ok(bench.auth.check_token(minted.token.expose()).await);
		assert!(matches!(checked, Checked::Granted(_)), "{checked:?}");
		// The write happens off the request's path
		tokio::time::sleep(Duration::from_millis(10)).await;
	};

	assert_eq!(last_used().await, None);
	check().await;
	assert_eq!(last_used().await, Some(NOW));

	tokio::time::advance(Duration::from_secs(30)).await;
	check().await;
	assert_eq!(last_used().await, Some(NOW));

	tokio::time::advance(Duration::from_secs(31)).await;
	check().await;
	assert!(last_used().await.is_some_and(|used| used >= NOW + 61_000));
}

#[tokio::test]
async fn a_revoked_token_opens_nothing_and_the_bus_hears_of_it() {
	let bench = bench().await;
	let (opened, minted) = token(&bench, &["read"]).await;
	let session = opened.session;
	let before = bench.auth.events().version();

	assert_eq!(
		ok(bench.auth.revoke_token(&session, &minted.id).await),
		Ok(())
	);

	assert_eq!(
		ok(bench.auth.check_token(minted.token.expose()).await),
		Checked::Revoked
	);
	assert!(!ok(bench.auth.token_is_valid(&minted.id).await));
	assert!(bench.auth.events().version() > before);
	// Again is fine; a token that never was is not
	assert_eq!(
		ok(bench.auth.revoke_token(&session, &minted.id).await),
		Ok(())
	);
	assert_eq!(
		ok(bench.auth.revoke_token(&session, "0000000000000000").await)
			.map_err(|failure| failure.status),
		Err(404)
	);
	assert!(ok(bench.auth.tokens().await)[0].revoked_at.is_some());
}

#[tokio::test]
async fn the_sweep_deletes_expired_and_long_revoked_tokens() {
	let bench = bench().await;
	let session = bench.set_up().await.session;
	let user = session.user.id.to_string();
	let now = crate::db::unix_ms();
	ok(bench
		.db
		.write(move |tx| {
			tx.execute_batch(&format!(
				"INSERT INTO api_tokens
				 (id, secret_hash, name, scopes, created_by, created_at, expires_at, revoked_at)
				 VALUES
				 ('expired', '', 'x', 'read', '{user}', 1, {expired}, NULL),
				 ('expiring', '', 'x', 'read', '{user}', 1, {later}, NULL),
				 ('revoked-long-ago', '', 'x', 'read', '{user}', 1, NULL, {long_ago}),
				 ('revoked-lately', '', 'x', 'read', '{user}', 1, NULL, {lately}),
				 ('forever', '', 'x', 'read', '{user}', 1, NULL, NULL);",
				expired = now - 1,
				later = now + DAY,
				long_ago = now - REVOKED_KEPT_MS - 1,
				lately = now - DAY,
			))?;

			Ok::<_, DbError>(())
		})
		.await);

	let swept = ok(bench.auth.sweep_at(now).await);

	assert_eq!(swept.tokens, 2);
	let mut left: Vec<String> = ok(bench.auth.tokens().await)
		.into_iter()
		.map(|token| token.id)
		.collect();
	left.sort();
	assert_eq!(left, ["expiring", "forever", "revoked-lately"]);
}

#[tokio::test]
async fn under_api_v1_a_token_with_read_may_read_and_the_cookie_is_ignored() {
	let site = site().await;
	let (opened, minted) = token(&site.bench, &["read"]).await;
	let cookie = opened.token;

	let answer = site
		.send(get("/api/v1/things").header("authorization", bearer(minted.token.expose())))
		.await;

	assert_eq!(answer.status, StatusCode::OK, "{answer:?}");
	assert_eq!(answer.body, format!("token:{}", minted.id));
	assert_eq!(answer.header("cache-control"), Some("private, no-store"));

	// A bad token next to a good session is still a bad token
	let answer = site
		.send(
			get("/api/v1/things")
				.header("authorization", bearer("oct_nope"))
				.header("cookie", session_cookie(&cookie)),
		)
		.await;
	assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
	assert_eq!(code(&answer), json!("invalid_token"));
	assert_eq!(
		answer.header("www-authenticate"),
		Some("Bearer error=\"invalid_token\"")
	);

	// The session alone still works, as a session
	let answer = site
		.send(get("/api/v1/things").header("cookie", session_cookie(&cookie)))
		.await;
	assert_eq!(answer.status, StatusCode::OK);
	assert!(answer.body.starts_with("user:"), "{answer:?}");
}

#[tokio::test]
async fn a_token_without_the_scope_is_told_which_one_it_lacks() {
	let site = site().await;
	let (_, reader) = token(&site.bench, &["read"]).await;
	let session = site.bench.signed_in("sam").await;
	let actor = ok(site
		.bench
		.auth
		.create_token(&session, "actor", Scopes::DEFAULT, None)
		.await)
	.unwrap_or_else(|failure| panic!("{failure:?}"));
	let applier = ok(site
		.bench
		.auth
		.create_token(&session, "applier", scopes(&["act:a1", "act:a2"]), None)
		.await)
	.unwrap_or_else(|failure| panic!("{failure:?}"));
	let send = async |method: &str, path: &str, token: &Minted| {
		site.send(
			http::Request::builder()
				.method(method)
				.uri(path)
				.header("host", crate::auth::testing::HOST)
				.header("authorization", bearer(token.token.expose())),
		)
		.await
	};

	for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
		let answer = send(method, "/api/v1/things", &reader).await;

		assert_eq!(answer.status, StatusCode::FORBIDDEN, "{method}");
		assert_eq!(
			answer.json(),
			json!({
				"code": "missing_scope",
				"message": "This needs the act:a1 scope.",
				"scope": "act:a1",
			})
		);
	}

	assert_eq!(
		send("HEAD", "/api/v1/things", &reader).await.status,
		StatusCode::OK
	);
	assert_eq!(
		send("POST", "/api/v1/things", &actor).await.status,
		StatusCode::OK
	);

	let answer = send("POST", "/api/v1/things/apply", &actor).await;
	assert_eq!(answer.status, StatusCode::FORBIDDEN);
	assert_eq!(answer.json()["scope"], json!("act:a2"));

	let answer = send("POST", "/api/v1/things/apply", &applier).await;
	assert_eq!(answer.status, StatusCode::OK);
	// Only act: no read, so no GET
	let answer = send("GET", "/api/v1/things", &applier).await;
	assert_eq!(answer.json()["scope"], json!("read"));
}

#[tokio::test]
async fn a_token_write_skips_the_origin_rule_and_a_session_write_does_not() {
	let site = site().await;
	let (opened, minted) = token(&site.bench, &["read", "act:a1"]).await;
	let cookie = opened.token;
	let from_elsewhere = || {
		http::Request::post("/api/v1/things")
			.header("host", crate::auth::testing::HOST)
			.header("origin", "https://elsewhere.example")
	};

	let answer = site
		.send(from_elsewhere().header("authorization", bearer(minted.token.expose())))
		.await;
	assert_eq!(answer.status, StatusCode::OK, "{answer:?}");

	let answer = site
		.send(from_elsewhere().header("cookie", session_cookie(&cookie)))
		.await;
	assert_eq!(answer.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_token_opens_nothing_outside_api_v1() {
	let site = site().await;
	let (_, minted) = token(&site.bench, &["read", "act:a1", "act:a2", "approve"]).await;
	let auth = bearer(minted.token.expose());

	// Pages: the cookie decides, and there is none
	let answer = site.send(get("/").header("authorization", &auth)).await;
	assert_eq!(answer.status, StatusCode::SEE_OTHER);
	assert_eq!(answer.location(), Some("/login"));

	// Elsewhere under /api/, like the passkey routes
	let answer = site
		.send(post("/api/passkeys/remove").header("authorization", &auth))
		.await;
	assert_eq!(answer.status, StatusCode::UNAUTHORIZED);

	// The web process's routes, with the secret: no session, so no admin
	for path in [
		"/internal/auth/tokens",
		"/internal/auth/tokens/create",
		"/internal/auth/tokens/revoke",
		"/internal/auth/change-password",
	] {
		let answer = site
			.send_json(internal(path).header("authorization", &auth), &json!({}))
			.await;
		assert_eq!(answer.json()["ok"], json!(false), "{path}: {answer:?}");
		assert_eq!(answer.json()["status"], json!(401), "{path}");
	}

	// Without the secret they don't exist
	let answer = site
		.send(post("/internal/auth/tokens").header("authorization", &auth))
		.await;
	assert_eq!(answer.status, StatusCode::NOT_FOUND);

	// Paths that only look like it, `/api/v1` itself among them
	for path in ["/api/v1things", "/api/v1"] {
		let answer = site.send(get(path).header("authorization", &auth)).await;
		assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "{path}");
		assert_eq!(answer.json().get("code"), None, "{path}");
	}
}

#[tokio::test]
async fn a_token_beside_a_session_where_tokens_dont_work_is_refused() {
	let site = site().await;
	let (opened, minted) = token(&site.bench, &["read"]).await;
	let cookie = session_cookie(&opened.token);
	let send = async |path: &str, authorization: &str| {
		site.send(
			get(path)
				.header("cookie", &cookie)
				.header("authorization", authorization),
		)
		.await
	};

	let page = send("/account", &bearer(minted.token.expose())).await;
	let bare = send("/api/v1", &bearer(minted.token.expose())).await;
	let other = send("/account", "Basic YWxleDpwYXNz").await;
	let under = send("/api/v1/things", &bearer(minted.token.expose())).await;

	assert_eq!(page.status, StatusCode::BAD_REQUEST);
	assert_eq!(code(&page), json!("token_out_of_place"));
	assert_eq!(bare.status, StatusCode::BAD_REQUEST);
	// What isn't an API token is no business of the gate's
	assert_ne!(other.status, StatusCode::BAD_REQUEST);
	assert_eq!(under.status, StatusCode::OK);
}

#[tokio::test]
async fn failed_tokens_from_one_ipv6_network_share_their_count() {
	let site = site().await;
	let (_, minted) = token(&site.bench, &["read"]).await;
	let send = async |peer: &str, token: &str| {
		site.send_from(
			peer,
			ok(get("/api/v1/things")
				.header("authorization", bearer(token))
				.body(axum::body::Body::empty())),
		)
		.await
	};

	// Each failure from an address of its own, all in one /56
	for host in 0..crate::auth::attempts::MAX_FAILURES {
		assert_eq!(
			send(&format!("2001:db8:0:{host:x}::1"), "oct_wrong")
				.await
				.status,
			StatusCode::UNAUTHORIZED
		);
	}

	let inside = send("2001:db8:0:ff::2", minted.token.expose()).await;
	let outside = send("2001:db8:0:100::1", minted.token.expose()).await;

	assert_eq!(inside.status, StatusCode::TOO_MANY_REQUESTS);
	assert_eq!(outside.status, StatusCode::OK);
}

#[tokio::test]
async fn checks_sent_together_cant_all_slip_past_the_limit() {
	let site = site().await;
	let address = "203.0.113.9".to_owned();
	// Checks that have begun and not yet ended, as slow lookups leave them
	let held: Vec<_> = (0..crate::auth::attempts::MAX_FAILURES)
		.filter_map(|_| {
			site.bench
				.auth
				.inner
				.token_attempts
				.reserve(crate::auth::bearer::ATTEMPTS_KEY, &address, NOW)
				.ok()
		})
		.collect();
	let (_, minted) = token(&site.bench, &["read"]).await;

	let answer = site
		.send_from(
			&address,
			ok(get("/api/v1/things")
				.header("authorization", bearer(minted.token.expose()))
				.body(axum::body::Body::empty())),
		)
		.await;
	let reserved = held.len();
	drop(held);
	let after = site
		.send_from(
			&address,
			ok(get("/api/v1/things")
				.header("authorization", bearer(minted.token.expose()))
				.body(axum::body::Body::empty())),
		)
		.await;

	assert_eq!(reserved, crate::auth::attempts::MAX_FAILURES);
	assert_eq!(answer.status, StatusCode::TOO_MANY_REQUESTS);
	// Checks that end without a verdict, as cancelled requests do, count for nothing
	assert_eq!(after.status, StatusCode::OK);
}

#[tokio::test]
async fn an_ended_or_wrong_token_is_told_why_and_counted() {
	let (site, registry) = site_and_registry().await;
	let (opened, minted) = token(&site.bench, &["read"]).await;
	let session = opened.session;
	let user = session.user.id.to_string();
	let (expired_id, expired_secret) = ok(mint());
	let row_id = expired_id.clone();
	let row_secret = hash_token(&expired_secret);
	ok(site
		.bench
		.db
		.write(move |tx| {
			tx.execute(
				"INSERT INTO api_tokens
				 (id, secret_hash, name, scopes, created_by, created_at, expires_at)
				 VALUES (?1, ?2, 'old', 'read', ?3, 1, 2)",
				rusqlite::params![row_id, row_secret, user],
			)?;

			Ok::<_, DbError>(())
		})
		.await);
	let expired = format!("{PREFIX}{expired_id}_{expired_secret}");
	let send = async |authorization: &str| {
		site.send(get("/api/v1/things").header("authorization", authorization))
			.await
	};

	assert_eq!(
		send(&bearer(minted.token.expose())).await.status,
		StatusCode::OK
	);
	assert_eq!(code(&send(&bearer(&expired)).await), json!("token_expired"));
	// The scheme's letter case doesn't matter
	assert_eq!(
		send(&format!("bearer {}", minted.token.expose()))
			.await
			.status,
		StatusCode::OK
	);
	assert_eq!(
		ok(site.bench.auth.revoke_token(&session, &minted.id).await),
		Ok(())
	);
	assert_eq!(
		code(&send(&bearer(minted.token.expose())).await),
		json!("token_revoked")
	);
	assert_eq!(
		code(&send("Basic YWxleDpwYXNz").await),
		json!("invalid_token")
	);

	let metrics = registry.render();
	for (result, count) in [("ok", 2), ("expired", 1), ("revoked", 1), ("unknown", 1)] {
		assert!(
			metrics.contains(&format!(
				"octarr_api_token_requests_total{{result=\"{result}\"}} {count}"
			)),
			"{result}: {metrics}"
		);
	}
	assert!(!metrics.contains(minted.token.expose()));
}

#[tokio::test]
async fn failed_tokens_from_one_address_are_slowed_and_good_ones_are_not() {
	let site = site().await;
	let (_, minted) = token(&site.bench, &["read"]).await;
	let send = async |peer: &str, token: &str| {
		site.send_from(
			peer,
			ok(get("/api/v1/things")
				.header("authorization", bearer(token))
				.body(axum::body::Body::empty())),
		)
		.await
	};

	// Good tokens never count, however many arrive
	for _ in 0..10 {
		assert_eq!(
			send("203.0.113.1", minted.token.expose()).await.status,
			StatusCode::OK
		);
	}

	for _ in 0..crate::auth::attempts::MAX_FAILURES {
		assert_eq!(
			send("203.0.113.1", "oct_wrong").await.status,
			StatusCode::UNAUTHORIZED
		);
	}

	let answer = send("203.0.113.1", minted.token.expose()).await;
	assert_eq!(answer.status, StatusCode::TOO_MANY_REQUESTS);
	assert_eq!(code(&answer), json!("too_many_attempts"));
	assert_eq!(answer.header("retry-after"), Some("900"));

	// Another address is its own count
	assert_eq!(
		send("203.0.113.2", minted.token.expose()).await.status,
		StatusCode::OK
	);
}

#[tokio::test]
async fn the_internal_routes_make_list_and_revoke_tokens_for_an_admin() {
	let site = site().await;
	let cookie = site.bench.set_up().await.token;
	let ask = async |path: &str, body: Value| {
		site.send_json(
			internal(path).header("cookie", session_cookie(&cookie)),
			&body,
		)
		.await
		.json()
	};

	let made = ask(
		"/internal/auth/tokens/create",
		json!({ "name": "ci", "scopes": ["read"], "expiresInDays": 30 }),
	)
	.await;
	assert_eq!(made["ok"], json!(true), "{made}");
	let id = made["id"].as_str().unwrap_or_default().to_owned();
	let shown = made["token"].as_str().unwrap_or_default().to_owned();
	assert_eq!(parse(&shown).map(|(id, _)| id.to_owned()), Some(id.clone()));

	let defaulted = ask("/internal/auth/tokens/create", json!({ "name": "default" })).await;
	assert_eq!(defaulted["ok"], json!(true));

	let refused = ask(
		"/internal/auth/tokens/create",
		json!({ "name": "x", "scopes": ["read", "root"] }),
	)
	.await;
	assert_eq!(
		refused,
		json!({ "ok": false, "status": 422, "message": "“root” isn't a scope." })
	);

	let listed = ask("/internal/auth/tokens", json!({})).await;
	assert_eq!(
		listed["scopes"],
		json!(["read", "act:a1", "act:a2", "approve"])
	);
	assert_eq!(listed["defaultScopes"], json!(["read", "act:a1"]));
	let tokens = listed["tokens"].as_array().cloned().unwrap_or_default();
	assert_eq!(tokens.len(), 2);
	let ci = tokens
		.iter()
		.find(|token| token["id"] == json!(id))
		.cloned()
		.unwrap_or_default();
	assert_eq!(ci["name"], json!("ci"));
	assert_eq!(ci["scopes"], json!(["read"]));
	assert_eq!(ci["createdBy"], json!("alex"));
	assert!(ci["expiresAt"].is_i64());
	assert!(!listed.to_string().contains(&shown[20..]));

	let revoked = ask("/internal/auth/tokens/revoke", json!({ "id": id })).await;
	assert_eq!(revoked["ok"], json!(true));
	let answer = site
		.send(get("/api/v1/things").header("authorization", bearer(&shown)))
		.await;
	assert_eq!(code(&answer), json!("token_revoked"));
}

#[tokio::test]
async fn only_an_admin_manages_tokens() {
	let site = site().await;
	site.bench.set_up().await;
	let viewer = site.bench.signed_in_as("vic", Role::Viewer).await;
	let admin = site.bench.signed_in_as("ada", Role::Admin).await;

	for path in [
		"/internal/auth/tokens",
		"/internal/auth/tokens/create",
		"/internal/auth/tokens/revoke",
	] {
		let answer = site
			.send_json(
				internal(path).header("cookie", session_cookie(&viewer)),
				&json!({ "name": "x", "id": "0000000000000000" }),
			)
			.await;

		assert_eq!(answer.json()["status"], json!(403), "{path}: {answer:?}");
	}

	assert_eq!(ok(site.bench.auth.tokens().await), Vec::new());
	let answer = site
		.send_json(
			internal("/internal/auth/tokens").header("cookie", session_cookie(&admin)),
			&json!({}),
		)
		.await;
	assert_eq!(answer.json()["ok"], json!(true));
}

#[tokio::test]
async fn one_agents_tokens_share_its_principal_whoever_made_them_and_two_agents_do_not() {
	let bench = bench().await;
	let alex = bench.set_up().await.session;
	let sam = bench.signed_in("sam").await;
	let make = async |session: &crate::auth::Session, agent: Option<&str>| {
		let minted = ok(bench
			.auth
			.create_agent_token(session, "ci", agent, Scopes::DEFAULT, None)
			.await)
		.unwrap_or_else(|failure| panic!("{failure:?}"));

		match ok(bench.auth.check_token(minted.token.expose()).await) {
			Checked::Granted(grant) => grant,
			other => panic!("{other:?}"),
		}
	};

	let by_alex = make(&alex, Some("ops-bot")).await;
	let by_sam = make(&sam, Some("ops-bot")).await;
	let other = make(&alex, Some("audit-bot")).await;
	let alone = make(&alex, None).await;
	let refused = ok(bench
		.auth
		.create_agent_token(&alex, "ci", Some("Ops Bot"), Scopes::DEFAULT, None)
		.await);
	let listed = ok(bench.auth.tokens().await);

	assert_eq!([&by_alex.agent, &by_sam.agent], ["ops-bot", "ops-bot"]);
	assert_eq!(other.agent, "audit-bot");
	assert_eq!(alone.agent, format!("token:{}", alone.id));
	assert!(matches!(refused, Err(failure) if failure.status == 422));
	assert_eq!(
		listed
			.iter()
			.filter(|token| token.agent.as_deref() == Some("ops-bot"))
			.count(),
		2
	);
}
