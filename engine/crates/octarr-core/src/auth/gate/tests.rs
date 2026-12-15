use std::time::Duration;

use axum::Router;
use axum::routing::get as on_get;
use http::Request;
use serde_json::{Value, json};
use tower::ServiceExt as _;

use super::*;
use crate::auth::Options;
use crate::auth::sessions::{SESSION_TTL_MS, TOUCH_AFTER_MS};
use crate::auth::testing::{
	Answer, Checkout, ENGINE_SECRET, HOST, Site, WEB_CACHE, get, internal, ok, options,
	options_with, post, session_cookie, site_with,
};

const NO_STORE: &str = "private, no-store";

async fn site() -> Site {
	site_with(options()).await
}

/// A site with its first account, and the token of the session that opened.
async fn set_up() -> (Site, String) {
	let site = site().await;
	let token = site.bench.set_up().await.token;

	(site, token)
}

fn user(answer: &Answer) -> Option<String> {
	answer
		.seen()
		.and_then(|seen| seen["user"].as_str().map(str::to_owned))
}

fn signed_out(answer: &Answer) {
	assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "{answer:?}");
	assert_eq!(
		answer.header("content-type"),
		Some("application/json; charset=utf-8")
	);
	assert_eq!(answer.location(), None);
	assert_eq!(
		answer.json(),
		json!({ "message": "You are signed out. Sign in and try again." })
	);
}

fn sent_to(answer: &Answer, location: &str) {
	assert_eq!(
		(answer.status, answer.location()),
		(StatusCode::SEE_OTHER, Some(location)),
		"{answer:?}"
	);
	assert_eq!(answer.seen(), None);
}

// ── How the path is written ──

/// Paths the web process would read as something else than they say.
const NOT_CANONICAL: [&str; 14] = [
	"/_astro/../",
	"/_astro/..",
	"/_astro/%2e%2e/",
	"/_astro/.%2E/settings/account",
	"/_astro/x/../../settings/account",
	"/_astro/./x.js",
	"/_astro/..%2fsettings/account",
	"/_astro/..%5csettings/account",
	"/_astro//x.js",
	"//setup",
	"/%73etup",
	"/%2573etup",
	"/login%00",
	"/api/passkeys/authentication/%6fptions",
];

fn bad_request(answer: &Answer) {
	assert_eq!(
		(answer.status, answer.body.as_str()),
		(StatusCode::BAD_REQUEST, "Bad request\n"),
		"{answer:?}"
	);
	assert_eq!(answer.header("cache-control"), Some(NO_STORE));
	assert_eq!(answer.location(), None);
	assert_eq!(answer.cookies(), Vec::<&str>::new());
}

#[tokio::test(start_paused = true)]
async fn a_path_the_web_process_would_read_differently_is_refused_whoever_asks() {
	let fresh = site().await;
	let (site, token) = set_up().await;

	for path in NOT_CANONICAL {
		// Signed out, signed in, and while there is no account: never a page, never a redirect,
		// and nothing behind the gate hears of it
		bad_request(&site.send(get(path)).await);
		bad_request(
			&site
				.send(get(path).header("cookie", session_cookie(&token)))
				.await,
		);
		bad_request(&fresh.send(get(path)).await);
		bad_request(&site.send(post(path)).await);
	}
}

#[tokio::test(start_paused = true)]
async fn a_path_is_checked_before_anything_is_made_of_it() {
	let (site, token) = set_up().await;
	let too_large = (MAX_BODY_BYTES + 1).to_string();

	// Before the body's size, the origin and the secret are looked at, and with a query on it
	for request in [
		post("/_astro/../login").header("content-length", &too_large),
		Request::post("/_astro/../login")
			.header("host", HOST)
			.header("origin", "https://evil.example"),
		internal("/internal/../internal/auth/sign-in"),
		internal("/internal/auth/%73ign-in"),
		get("/_astro/../?next=/settings/account").header("cookie", session_cookie(&token)),
	] {
		bad_request(&site.send(request).await);
	}
}

#[tokio::test(start_paused = true)]
async fn a_path_written_plainly_passes_with_what_it_has_to_escape() {
	let (site, token) = set_up().await;

	for path in [
		"/_astro/caf%C3%A9.js",
		"/_astro/two%20words.css",
		"/_astro/name(1).js",
		"/_astro/a.b-c_d~e.js",
	] {
		let answer = site.send(get(path)).await;

		assert_eq!(answer.status, StatusCode::OK, "{path}");
		assert_eq!(
			answer.seen().map(|seen| seen["path"].clone()),
			Some(json!(path))
		);
	}

	let page = site
		.send(get("/what%3Fnow").header("cookie", session_cookie(&token)))
		.await;
	assert_eq!(user(&page).as_deref(), Some("alex"));
}

#[tokio::test(start_paused = true)]
async fn a_page_with_a_slash_after_it_is_the_same_page_to_the_gate() {
	let fresh = site().await;
	let (site, token) = set_up().await;
	let cookie = session_cookie(&token);

	// The web process answers `/setup/` with the setup page, so the rules for it are the same
	assert_eq!(fresh.send(get("/setup/")).await.status, StatusCode::OK);
	sent_to(&fresh.send(get("/login/")).await, "/setup");
	sent_to(&site.send(get("/setup/")).await, "/login");
	sent_to(
		&site.send(get("/setup/").header("cookie", &cookie)).await,
		"/",
	);
	assert_eq!(site.send(get("/login/")).await.status, StatusCode::OK);
	sent_to(
		&site
			.send(get("/login/?next=/settings/account").header("cookie", &cookie))
			.await,
		"/settings/account",
	);
	sent_to(
		&site.send(get("/settings/account/")).await,
		"/login?next=%2Fsettings%2Faccount%2F",
	);
}

// ── While there is no account ──

#[tokio::test(start_paused = true)]
async fn without_an_account_every_page_leads_to_setup() {
	let site = site().await;

	for path in ["/", "/login", "/settings/account?tab=security", "/anything"] {
		sent_to(&site.send(get(path)).await, "/setup");
	}

	sent_to(&site.send(post("/login")).await, "/setup");
	sent_to(&site.send(post("/logout")).await, "/setup");
}

#[tokio::test(start_paused = true)]
async fn without_an_account_setup_itself_is_open() {
	let site = site().await;

	let page = site.send(get("/setup")).await;
	let form = site.send(post("/setup")).await;

	assert_eq!(page.status, StatusCode::OK);
	assert_eq!(
		page.seen().map(|seen| seen["path"].clone()),
		Some(json!("/setup"))
	);
	assert_eq!(form.status, StatusCode::OK);
	assert_eq!(user(&page), None);
}

#[tokio::test(start_paused = true)]
async fn without_an_account_an_api_request_gets_401_and_no_redirect() {
	let site = site().await;

	signed_out(&site.send(get("/api/anything")).await);
	signed_out(&site.send(post("/api/passkeys/registration/options")).await);
	// The sign-in endpoints too: there is nobody to sign in
	signed_out(
		&site
			.send(post("/api/passkeys/authentication/options"))
			.await,
	);
}

// ── Once there is one ──

#[tokio::test(start_paused = true)]
async fn setup_leads_away_once_an_account_exists() {
	let (site, token) = set_up().await;

	sent_to(&site.send(get("/setup")).await, "/login");
	sent_to(&site.send(post("/setup")).await, "/login");
	sent_to(
		&site
			.send(get("/setup").header("cookie", session_cookie(&token)))
			.await,
		"/",
	);
}

#[tokio::test(start_paused = true)]
async fn a_signed_out_visitor_is_sent_to_sign_in_and_back_to_where_they_were_headed() {
	let (site, _) = set_up().await;

	sent_to(&site.send(get("/")).await, "/login");
	sent_to(
		&site.send(get("/settings/account")).await,
		"/login?next=%2Fsettings%2Faccount",
	);
	sent_to(
		&site
			.send(get("/settings/account?tab=security&x=a%20b"))
			.await,
		"/login?next=%2Fsettings%2Faccount%3Ftab%3Dsecurity%26x%3Da%2520b",
	);
	sent_to(&site.send(post("/logout")).await, "/login?next=%2Flogout");
}

#[tokio::test(start_paused = true)]
async fn a_signed_out_fragment_gets_an_empty_401_never_a_redirect() {
	let (site, token) = set_up().await;

	let fragment = site
		.send(get("/account/events").header("oc-fragment", "1"))
		.await;
	// Any other value is no fragment's: the page's own answer
	let other = site
		.send(get("/account/events").header("oc-fragment", "yes"))
		.await;
	let signed_in = site
		.send(
			get("/account/events")
				.header("oc-fragment", "1")
				.header("cookie", session_cookie(&token)),
		)
		.await;

	assert_eq!(fragment.status, StatusCode::UNAUTHORIZED, "{fragment:?}");
	assert_eq!((fragment.location(), fragment.body.as_str()), (None, ""));
	assert_eq!(fragment.header("cache-control"), Some(NO_STORE));
	sent_to(&other, "/login?next=%2Faccount%2Fevents");
	assert_eq!(user(&signed_in).as_deref(), Some("alex"));
}

#[tokio::test(start_paused = true)]
async fn without_an_account_a_fragment_gets_401_too() {
	let site = site().await;

	let answer = site.send(get("/").header("oc-fragment", "1")).await;

	assert_eq!(
		(answer.status, answer.location()),
		(StatusCode::UNAUTHORIZED, None)
	);
}

#[tokio::test(start_paused = true)]
async fn a_signed_out_api_request_gets_401_as_json_and_never_a_redirect() {
	let (site, _) = set_up().await;

	for request in [
		get("/api/anything"),
		get("/api/passkeys/authentication/options/more"),
		post("/api/passkeys/registration/options"),
		post("/api/passkeys/registration/verify"),
		post("/api/passkeys/remove"),
	] {
		signed_out(&site.send(request).await);
	}
}

#[tokio::test(start_paused = true)]
async fn the_public_set_is_the_sign_in_page_and_the_two_passkey_sign_in_endpoints() {
	let (site, _) = set_up().await;

	let page = site.send(get("/login")).await;
	let form = site.send(post("/login")).await;
	let options = site
		.send(post("/api/passkeys/authentication/options"))
		.await;
	let verify = site
		.send_json(post("/api/passkeys/authentication/verify"), &json!({}))
		.await;

	assert_eq!(
		page.seen().map(|seen| seen["path"].clone()),
		Some(json!("/login"))
	);
	assert_eq!(
		form.seen().map(|seen| seen["path"].clone()),
		Some(json!("/login"))
	);
	assert_eq!(options.status, StatusCode::OK, "{options:?}");
	// Reached the route, which has no use for an empty body
	assert_eq!(verify.status, StatusCode::BAD_REQUEST, "{verify:?}");
	assert_eq!(PUBLIC.len(), 4);

	// Nothing near them is public by likeness. `/login/` is the page itself, to the web process
	// and so to the gate
	for path in ["/login/x", "/loginx", "/setup/x", "/LOGIN", "/login.html"] {
		let answer = site.send(get(path)).await;

		assert_eq!(answer.status, StatusCode::SEE_OTHER, "{path}");
	}
}

#[tokio::test(start_paused = true)]
async fn a_signed_in_visitor_passes_and_the_routes_behind_are_told_who_it_is() {
	let (site, token) = set_up().await;

	for path in ["/", "/settings/account", "/api/anything"] {
		let answer = site
			.send(get(path).header("cookie", session_cookie(&token)))
			.await;

		assert_eq!(answer.status, StatusCode::OK, "{path}");
		assert_eq!(user(&answer).as_deref(), Some("alex"), "{path}");
	}
}

#[tokio::test(start_paused = true)]
async fn a_signed_in_visitor_has_no_business_on_the_sign_in_page() {
	let (site, token) = set_up().await;
	let cookie = session_cookie(&token);

	for (path, to) in [
		("/login", "/"),
		(
			"/login?next=%2Fsettings%2Faccount%3Ftab%3D1",
			"/settings/account?tab=1",
		),
		("/login?next=%2F%2Fevil.example", "/"),
		("/login?next=https%3A%2F%2Fevil.example", "/"),
	] {
		sent_to(&site.send(get(path).header("cookie", &cookie)).await, to);
	}
}

#[tokio::test(start_paused = true)]
async fn where_the_sign_in_page_sends_a_visitor_is_a_path_the_gate_takes() {
	let (site, token) = set_up().await;
	let cookie = session_cookie(&token);

	for next in [
		// Each is a path of this site, and one the gate refuses when it is asked for
		"%2F%252e%2F%252fevil.example",
		"%2Fsettings%2F%2Faccount",
		"%2F%2573etup",
		"%2Fsettings%2F%25C0%25AE",
		"%2Fa%2F.%2Fb%2F%2F",
	] {
		let path = format!("/login?next={next}");
		let answer = site.send(get(&path).header("cookie", &cookie)).await;
		let to = answer.location().unwrap_or_default().to_owned();
		let there = site.send(get(&to).header("cookie", &cookie)).await;

		assert_eq!(answer.status, StatusCode::SEE_OTHER, "{path}");
		assert_ne!(
			there.status,
			StatusCode::BAD_REQUEST,
			"{path} leads to {to}"
		);
		assert_eq!(to, "/", "{path}");
	}
}

#[tokio::test(start_paused = true)]
async fn a_cookie_that_opens_no_session_is_a_signed_out_visitor() {
	let (site, token) = set_up().await;
	let other_cookie = format!("other=1; {}", session_cookie(&token));

	for cookie in ["octarr_session=nope", "octarr_session=", "session=x"] {
		sent_to(
			&site.send(get("/").header("cookie", cookie)).await,
			"/login",
		);
	}

	// Among other cookies it is still found
	let answer = site.send(get("/").header("cookie", other_cookie)).await;
	assert_eq!(user(&answer).as_deref(), Some("alex"));

	ok(site
		.bench
		.auth
		.sign_out(
			&ok(site.bench.auth.session(&token).await)
				.map_or_else(String::new, |found| found.session.id),
		)
		.await);
	sent_to(
		&site
			.send(get("/").header("cookie", session_cookie(&token)))
			.await,
		"/login",
	);
}

#[tokio::test(start_paused = true)]
async fn a_session_ends_for_the_gate_when_its_lifetime_passed() {
	let (site, token) = set_up().await;

	tokio::time::advance(Duration::from_millis(SESSION_TTL_MS.unsigned_abs())).await;

	sent_to(
		&site
			.send(get("/").header("cookie", session_cookie(&token)))
			.await,
		"/login",
	);
}

// ── Cross-site writes ──

#[tokio::test(start_paused = true)]
async fn a_write_from_another_site_is_refused_before_anything_else() {
	let (site, token) = set_up().await;
	let cookie = session_cookie(&token);
	let cross_site = |path: &str| {
		Request::post(path)
			.header("host", HOST)
			.header("origin", "https://evil.example")
			.header("cookie", &cookie)
	};

	for path in [
		"/",
		"/logout",
		"/login",
		"/setup",
		"/api/passkeys/remove",
		"/api/passkeys/authentication/options",
	] {
		let answer = site.send(cross_site(path)).await;

		assert_eq!(
			(answer.status, answer.body.as_str()),
			(StatusCode::FORBIDDEN, "Cross-site request refused\n"),
			"{path}"
		);
		assert_eq!(answer.header("cache-control"), Some(NO_STORE));
	}

	// With no word on where it came from, a write is refused too
	let unsaid = site
		.send(
			Request::post("/logout")
				.header("host", HOST)
				.header("cookie", &cookie),
		)
		.await;
	assert_eq!(unsaid.status, StatusCode::FORBIDDEN);

	// Reading is no write
	let read = site
		.send(
			get("/")
				.header("origin", "https://evil.example")
				.header("cookie", &cookie),
		)
		.await;
	assert_eq!(read.status, StatusCode::OK);
}

#[tokio::test(start_paused = true)]
async fn a_cross_site_write_is_refused_before_the_account_rules_are_asked() {
	let site = site().await;

	let answer = site
		.send(
			Request::post("/setup")
				.header("host", HOST)
				.header("origin", "https://evil.example"),
		)
		.await;

	// Not the redirect or the page the rules would give
	assert_eq!(answer.status, StatusCode::FORBIDDEN);
}

#[tokio::test(start_paused = true)]
async fn the_configured_origin_is_the_one_a_write_must_name() {
	let site = site_with(options_with(&[(
		"OCTARR_PUBLIC_ORIGIN",
		"https://octarr.example",
	)]))
	.await;
	site.bench.set_up().await;

	let ours = site
		.send(
			Request::post("/login")
				.header("host", "internal:7575")
				.header("origin", "https://octarr.example"),
		)
		.await;
	let by_host = site
		.send(
			Request::post("/login")
				.header("host", "internal:7575")
				.header("origin", "http://internal:7575"),
		)
		.await;

	assert_eq!(ours.status, StatusCode::OK);
	assert_eq!(by_host.status, StatusCode::FORBIDDEN);
}

// ── The size of a body ──

#[tokio::test(start_paused = true)]
async fn a_body_that_says_it_is_too_large_is_refused_first() {
	let (site, token) = set_up().await;
	let too_large = (MAX_BODY_BYTES + 1).to_string();

	for request in [
		post("/login"),
		post("/").header("cookie", session_cookie(&token)),
		// Before the origin check, and before `/internal` is looked for
		Request::post("/login")
			.header("host", HOST)
			.header("origin", "https://evil.example"),
		Request::post("/internal/auth/sign-in"),
		internal("/internal/auth/sign-in"),
	] {
		let answer = site
			.send(
				request
					.header("content-length", &too_large)
					.header("expect", "100-continue"),
			)
			.await;

		assert_eq!(
			(answer.status, answer.body.as_str()),
			(StatusCode::PAYLOAD_TOO_LARGE, "Request too large\n")
		);
	}

	let fits = site
		.send_body(
			post("/login").header("content-length", MAX_BODY_BYTES.to_string()),
			vec![b'a'; usize::try_from(MAX_BODY_BYTES).unwrap_or(0)],
		)
		.await;
	assert_eq!(fits.status, StatusCode::OK);
}

// ── Routes a service opened ──

#[tokio::test(start_paused = true)]
async fn an_open_route_passes_its_one_method_to_its_exact_path_and_nothing_else() {
	let (site, token) = set_up().await;
	let pattern =
		crate::service::OpenPattern::new(http::Method::POST, "/api/v1/healer/webhooks/{app}");
	assert!(site.bench.auth.open_routes(pattern.into_iter().collect()));

	// No session, no token and a foreign origin: the route checks its own credential, and is
	// told of no user even when a session cookie came along
	for request in [
		Request::post("/api/v1/healer/webhooks/sonarr").header("host", HOST),
		Request::post("/api/v1/healer/webhooks/sonarr")
			.header("host", HOST)
			.header("origin", "https://evil.example")
			.header("cookie", session_cookie(&token)),
	] {
		let answer = site.send(request).await;
		assert_eq!(answer.status, StatusCode::OK, "{answer:?}");
		assert_eq!(user(&answer), None);
	}

	// Any other method, a path below it, an empty or escaped segment: the gate's usual rules
	for request in [
		get("/api/v1/healer/webhooks/sonarr"),
		Request::put("/api/v1/healer/webhooks/sonarr").header("host", HOST),
		Request::post("/api/v1/healer/webhooks/sonarr/extra").header("host", HOST),
		Request::post("/api/v1/healer/webhooks/sonarr/").header("host", HOST),
		Request::post("/api/v1/healer/webhooks/").header("host", HOST),
		Request::post("/api/v1/healer/webhooks/a%2Fb").header("host", HOST),
		Request::post("/api/v1/healer/overview").header("host", HOST),
	] {
		let answer = site.send(request).await;
		assert_ne!(answer.status, StatusCode::OK, "{answer:?}");
		assert_eq!(answer.seen(), None, "{answer:?}");
	}
}

// ── What a cache may keep ──

#[tokio::test(start_paused = true)]
async fn everything_that_passed_the_gate_is_marked_private_and_never_stored() {
	let (site, token) = set_up().await;
	let cookie = session_cookie(&token);

	for request in [
		// A page, whatever the web process said itself
		get("/").header("cookie", &cookie),
		get("/login"),
		// The redirects and refusals of the gate
		get("/"),
		get("/setup"),
		get("/api/anything"),
		get("/login").header("cookie", &cookie),
		// The engine's own routes
		post("/api/passkeys/authentication/options"),
		post("/api/passkeys/remove").header("cookie", &cookie),
		internal("/internal/auth/sign-out"),
		Request::post("/internal/auth/sign-out"),
	] {
		let answer = site.send(request).await;
		let values: Vec<_> = answer.headers.get_all("cache-control").iter().collect();

		assert_eq!(values, [NO_STORE], "{answer:?}");
	}
}

#[tokio::test(start_paused = true)]
async fn the_built_assets_are_open_to_anyone_and_keep_what_the_web_process_said() {
	let fresh = site().await;
	let (site, _) = set_up().await;

	for site in [&fresh, &site] {
		for request in [
			get("/_astro/page.abc123.js"),
			Request::head("/_astro/x.css").header("host", HOST),
		] {
			let answer = site.send(request).await;

			assert_eq!(answer.status, StatusCode::OK);
			assert_eq!(answer.header("cache-control"), Some(WEB_CACHE));
		}
	}

	// Only to read, and only under that one directory
	assert_eq!(
		site.send(post("/_astro/page.js")).await.status,
		StatusCode::SEE_OTHER
	);
	assert_eq!(
		site.send(get("/_astro")).await.status,
		StatusCode::SEE_OTHER
	);
	assert_eq!(
		site.send(get("/x/_astro/page.js")).await.status,
		StatusCode::SEE_OTHER
	);
	// A cross-site write is refused there as anywhere
	let cross = Request::post("/_astro/page.js")
		.header("host", HOST)
		.header("origin", "https://evil.example");
	assert_eq!(site.send(cross).await.status, StatusCode::FORBIDDEN);
}

#[tokio::test(start_paused = true)]
async fn an_asset_request_does_not_touch_the_session() {
	let (site, token) = set_up().await;
	tokio::time::advance(Duration::from_millis(TOUCH_AFTER_MS.unsigned_abs())).await;

	let asset = site
		.send(get("/_astro/page.js").header("cookie", session_cookie(&token)))
		.await;

	assert_eq!(asset.cookies(), Vec::<&str>::new());
	assert_eq!(user(&asset), None);
}

/// A site whose web process is the development server of `checkout`.
async fn dev_site(checkout: &Checkout) -> Site {
	site_with(Options {
		web_dev: Some(checkout.dev()),
		..options()
	})
	.await
}

#[tokio::test(start_paused = true)]
async fn a_development_servers_modules_are_open_only_when_it_is_one() {
	let checkout = Checkout::new();
	let built = site().await;
	let dev = dev_site(&checkout).await;

	for path in [
		"/@vite/client".to_owned(),
		"/@id/__x00__astro:toolbar:internal".to_owned(),
		"/@id/astro/runtime/client/dev-toolbar/entrypoint.js".to_owned(),
		"/src/main.css".to_owned(),
		"/src/lib/passkey-json.ts?astro&type=script&index=0&lang.ts".to_owned(),
		"/node_modules/.vite/deps/valibot.js?v=ea17c6d2".to_owned(),
		checkout.placed("packages/ui/src/components/field/field.astro"),
		checkout
			.placed("node_modules/.bun/astro@7.5.1/node_modules/astro/dist/runtime/client/idle.js"),
	] {
		let answer = dev.send(get(&path)).await;

		assert_eq!(answer.status, StatusCode::OK, "{path}");
		assert_eq!(answer.header("cache-control"), Some(WEB_CACHE), "{path}");
		sent_to(&built.send(get(&path)).await, "/setup");
	}

	sent_to(&dev.send(get("/settings/account")).await, "/setup");
}

#[tokio::test(start_paused = true)]
async fn a_development_server_hands_a_signed_out_visitor_no_file_that_is_not_source() {
	let checkout = Checkout::new();
	let dev = dev_site(&checkout).await;
	let token = dev.bench.set_up().await.token;
	let not_source = [
		// The database, its write-ahead log and a backup, where `bun run dev` keeps them, by
		// their place on the disk and asked for the way a module asks for a file's text
		checkout.placed("packages/app/data/octarr.db"),
		checkout.placed("packages/app/data/octarr.db-wal"),
		checkout.placed("packages/app/data/octarr.db-shm"),
		checkout.placed("packages/app/data/backups/octarr-2026-01-01T00-00-00Z.db"),
		checkout.placed("packages/app/data/octarr.db?raw"),
		checkout.placed("packages/app/data/octarr.db?import&raw"),
		// By a module's name, tried as a path under the directory the server runs in, and
		// through the link a workspace makes to its own package where modules are
		"/@id/data/octarr.db?import&raw".to_owned(),
		"/@id/data/backups/octarr-2026-01-01T00-00-00Z.db?import&raw".to_owned(),
		"/node_modules/app/data/octarr.db".to_owned(),
		checkout.placed("node_modules/@octarr/app/data/octarr.db-wal"),
		// A file of the package that is neither its source nor a dependency
		"/@id/package.json?import&raw".to_owned(),
		"/@id/astro.config.ts?import&raw".to_owned(),
		"/@id/data/notes.txt?import&raw".to_owned(),
		"/node_modules/app/package.json".to_owned(),
		"/node_modules/@octarr/ui/package.json?import&raw".to_owned(),
		checkout.placed("packages/app/package.json"),
		checkout.placed(".env"),
		// A name like one of the server's own
		"/@id/__x00__package.json?import&raw".to_owned(),
		"/@vite/package.json?import&raw".to_owned(),
		"/@vite-plugin-checker-runtime".to_owned(),
		// Elsewhere on the machine
		checkout.placed_beside("other/notes.txt"),
		"/@fs/etc/passwd".to_owned(),
		"/@fs/".to_owned(),
	];

	for path in &not_source {
		let answer = dev.send(get(path)).await;

		assert_eq!(answer.status, StatusCode::SEE_OTHER, "{path}: {answer:?}");
		assert!(
			answer
				.location()
				.is_some_and(|to| to.starts_with("/login?next=")),
			"{path}: {answer:?}"
		);
		assert_eq!(answer.seen(), None, "{path}");
	}

	// Signed in, the request goes on like any page's: the development server's own rules decide
	let own = dev
		.send(
			get(&checkout.placed("packages/app/data/octarr.db"))
				.header("cookie", session_cookie(&token)),
		)
		.await;
	assert_eq!(user(&own).as_deref(), Some("alex"));
	assert_eq!(own.header("cache-control"), Some(NO_STORE));
}

// ── The session cookie's expiry ──

#[tokio::test(start_paused = true)]
async fn extending_a_session_pushes_the_cookies_expiry_out_too() {
	let (site, token) = set_up().await;
	let cookie = session_cookie(&token);

	let soon = site.send(get("/").header("cookie", &cookie)).await;
	tokio::time::advance(Duration::from_millis(TOUCH_AFTER_MS.unsigned_abs())).await;
	let later = site.send(get("/").header("cookie", &cookie)).await;
	let after = site.send(get("/").header("cookie", &cookie)).await;

	assert_eq!(soon.cookies(), Vec::<&str>::new());
	assert_eq!(
		later.cookies(),
		[format!(
			"octarr_session={token}; Max-Age=2592000; Path=/; HttpOnly; SameSite=Lax"
		)]
	);
	assert_eq!(after.cookies(), Vec::<&str>::new());
}

#[tokio::test(start_paused = true)]
async fn the_refreshed_cookie_goes_with_a_redirect_of_the_gate_too() {
	let (site, token) = set_up().await;
	tokio::time::advance(Duration::from_millis(TOUCH_AFTER_MS.unsigned_abs())).await;

	let answer = site
		.send(get("/login").header("cookie", session_cookie(&token)))
		.await;

	sent_to(&answer, "/");
	assert_eq!(answer.cookie("octarr_session"), Some(token.as_str()));
}

#[tokio::test(start_paused = true)]
async fn an_answer_that_ends_the_session_is_not_followed_by_a_refreshed_cookie() {
	let (site, token) = set_up().await;
	tokio::time::advance(Duration::from_millis(TOUCH_AFTER_MS.unsigned_abs())).await;

	let answer = site
		.send(post("/logout").header("cookie", session_cookie(&token)))
		.await;

	assert_eq!(answer.cookies().len(), 1, "{answer:?}");
	assert_eq!(answer.cookie("octarr_session"), Some(""));
}

#[tokio::test(start_paused = true)]
async fn the_cookie_is_secure_when_browsers_reach_the_site_over_https() {
	for (settings, forwarded, secure) in [
		(
			vec![("OCTARR_PUBLIC_ORIGIN", "https://octarr.example")],
			None,
			true,
		),
		(
			vec![("OCTARR_PUBLIC_ORIGIN", "http://octarr.lan")],
			Some("https"),
			false,
		),
		(
			vec![("OCTARR_TRUST_PROXY", "203.0.113.9")],
			Some("https"),
			true,
		),
		(
			vec![("OCTARR_TRUST_PROXY", "203.0.113.9")],
			Some("http"),
			false,
		),
		// Said by someone who is no listed proxy
		(vec![], Some("https"), false),
		(vec![], None, false),
	] {
		let site = site_with(options_with(&settings)).await;
		let token = site.bench.set_up().await.token;
		tokio::time::advance(Duration::from_millis(TOUCH_AFTER_MS.unsigned_abs())).await;
		let mut request = get("/").header("cookie", session_cookie(&token));

		if let Some(proto) = forwarded {
			request = request.header("x-forwarded-proto", proto);
		}

		let answer = site.send(request).await;
		let line = answer
			.cookies()
			.first()
			.copied()
			.unwrap_or_default()
			.to_owned();

		assert_eq!(
			line.contains("; Secure"),
			secure,
			"{settings:?} {forwarded:?}: {line}"
		);
		assert!(
			line.contains("; HttpOnly") && line.contains("; SameSite=Lax"),
			"{line}"
		);
		assert_eq!(
			answer.seen().map(|seen| seen["secure"].clone()),
			Some(json!(secure))
		);
	}
}

// ── Who the request is from ──

#[tokio::test(start_paused = true)]
async fn the_client_is_the_one_the_engine_resolved() {
	let direct = site().await;
	let proxied = site_with(options_with(&[("OCTARR_TRUST_PROXY", "203.0.113.9")])).await;
	let request = || {
		get("/setup")
			.header("x-forwarded-for", "198.51.100.7")
			.header("x-forwarded-proto", "https")
			.header("user-agent", "Firefox")
	};

	let unbelieved = direct.send(request()).await.seen();
	let believed = proxied.send(request()).await.seen();

	assert_eq!(
		unbelieved,
		Some(json!({
			"path": "/setup", "user": null, "address": "203.0.113.9", "proto": "http",
			"secure": false, "userAgent": "Firefox",
		}))
	);
	assert_eq!(
		believed,
		Some(json!({
			"path": "/setup", "user": null, "address": "198.51.100.7", "proto": "https",
			"secure": true, "userAgent": "Firefox",
		}))
	);
}

// ── `/internal/…` ──

#[tokio::test(start_paused = true)]
async fn internal_routes_do_not_exist_without_the_secret() {
	let (site, token) = set_up().await;
	let cookie = session_cookie(&token);

	for request in [
		Request::post("/internal/auth/sign-out"),
		Request::post("/internal/auth/sign-out").header("x-octarr-engine", "the-engine-secreT"),
		Request::post("/internal/auth/sign-out").header("x-octarr-engine", ""),
		Request::post("/internal/auth/sign-out").header("x-octarr-engine", "the-engine-secret "),
		// Sent twice, even when both are right
		Request::post("/internal/auth/sign-out")
			.header("x-octarr-engine", ENGINE_SECRET)
			.header("x-octarr-engine", ENGINE_SECRET),
		// A signed-in browser on the site's own origin is still not the web process
		post("/internal/auth/sign-out").header("cookie", &cookie),
		get("/internal/auth/passkeys").header("cookie", &cookie),
		get("/internal"),
		get("/internal/"),
		get("/internal/anything/else"),
	] {
		let answer = site.send(request).await;

		assert_eq!(
			(answer.status, answer.body.as_str()),
			(StatusCode::NOT_FOUND, "Not found\n"),
		);
	}

	// Nothing was signed out by any of them
	assert_eq!(site.bench.number("SELECT count(*) FROM sessions").await, 1);
}

#[tokio::test(start_paused = true)]
async fn with_the_secret_an_internal_route_answers_whatever_the_account_rules_say() {
	// No account, no session, no `Origin`: the web process is asking, not a browser
	let site = site().await;

	let answer = site.send(internal("/internal/auth/sign-out")).await;

	assert_eq!(answer.status, StatusCode::OK, "{answer:?}");
	assert_eq!(answer.json()["ok"], true);
}

#[tokio::test(start_paused = true)]
async fn with_the_secret_what_the_web_process_passes_along_is_believed() {
	let (site, token) = set_up().await;
	let request = |proto: &str| {
		internal("/internal/auth/sign-in")
			.header("x-forwarded-for", "198.51.100.7")
			.header("x-forwarded-proto", proto)
			.header("user-agent", "Safari")
	};
	let form = json!({ "username": "alex", "password": crate::auth::testing::PASSWORD });

	let over_https = site.send_json(request("https"), &form).await.json();
	let over_http = site.send_json(request("http"), &form).await.json();

	let line = |answer: &Value| {
		answer["setCookie"][0]
			.as_str()
			.unwrap_or_default()
			.to_owned()
	};
	assert!(line(&over_https).contains("; Secure"), "{over_https}");
	assert!(!line(&over_http).contains("; Secure"), "{over_http}");
	assert_eq!(
		site.bench
			.number("SELECT count(*) FROM sessions WHERE user_agent = 'Safari'")
			.await,
		2
	);

	// The visitor's cookie, relayed, is the visitor's session
	let listed = site
		.send(internal("/internal/auth/passkeys").header("cookie", session_cookie(&token)))
		.await;
	assert_eq!(
		listed.json(),
		json!({ "ok": true, "passkeys": [], "setCookie": [] })
	);
}

#[tokio::test(start_paused = true)]
async fn the_limiter_counts_the_address_the_web_process_passed_along() {
	let (site, _) = set_up().await;
	let attempt = async |address: &str| {
		site.send_json(
			internal("/internal/auth/sign-in").header("x-forwarded-for", address),
			&json!({ "username": "alex", "password": "not the password" }),
		)
		.await
		.json()["status"]
			.clone()
	};

	for _ in 0..5 {
		assert_eq!(attempt("198.51.100.7").await, 401);
	}

	assert_eq!(attempt("198.51.100.7").await, 429);
	assert_eq!(attempt("198.51.100.8").await, 401);
}

// ── What a route asks for ──

fn extractors() -> Router {
	Router::new()
		.route(
			"/who",
			on_get(|session: Session| async move { session.user.username }),
		)
		.route(
			"/maybe",
			on_get(|session: Option<Session>| async move {
				session.map_or_else(|| "nobody".to_owned(), |session| session.user.username)
			}),
		)
		.route(
			"/admin",
			on_get(|Admin(session): Admin| async move { session.user.username }),
		)
		.route(
			"/client",
			on_get(|client: Client| async move { client.address }),
		)
}

async fn asked(path: &str, session: Option<Session>) -> (StatusCode, String) {
	use http_body_util::BodyExt as _;

	let mut request = ok(Request::get(path).body(Body::empty()));

	if let Some(session) = session {
		request.extensions_mut().insert(session);
	}

	let response = match extractors().oneshot(request).await {
		Ok(response) => response,
		Err(never) => match never {},
	};
	let status = response.status();
	let body = ok(response.into_body().collect().await).to_bytes();

	(status, String::from_utf8_lossy(&body).into_owned())
}

fn session_of(role: Role) -> Session {
	Session {
		user: User {
			id: uuid::Uuid::nil(),
			username: "alex".to_owned(),
			role,
		},
		id: "session".to_owned(),
	}
}

#[tokio::test]
async fn a_route_that_asks_who_it_is_answers_401_to_nobody() {
	let nobody = asked("/who", None).await;
	let somebody = asked("/who", Some(session_of(Role::Viewer))).await;

	assert_eq!(
		nobody,
		(
			StatusCode::UNAUTHORIZED,
			r#"{"message":"You are signed out. Sign in and try again."}"#.to_owned()
		)
	);
	assert_eq!(somebody, (StatusCode::OK, "alex".to_owned()));
}

#[tokio::test]
async fn a_route_may_ask_who_it_is_without_requiring_anyone() {
	assert_eq!(
		asked("/maybe", None).await,
		(StatusCode::OK, "nobody".to_owned())
	);
	assert_eq!(
		asked("/maybe", Some(session_of(Role::Viewer))).await,
		(StatusCode::OK, "alex".to_owned())
	);
}

#[tokio::test]
async fn a_route_for_admins_answers_403_to_anyone_else() {
	let nobody = asked("/admin", None).await;
	let viewer = asked("/admin", Some(session_of(Role::Viewer))).await;
	let admin = asked("/admin", Some(session_of(Role::Admin))).await;

	assert_eq!(nobody.0, StatusCode::UNAUTHORIZED);
	assert_eq!(
		viewer,
		(
			StatusCode::FORBIDDEN,
			r#"{"message":"Only an admin can do that."}"#.to_owned()
		)
	);
	assert_eq!(admin, (StatusCode::OK, "alex".to_owned()));
}

#[tokio::test]
async fn a_route_outside_the_gate_that_asks_for_the_client_fails_loudly() {
	assert_eq!(
		asked("/client", None).await.0,
		StatusCode::INTERNAL_SERVER_ERROR
	);
}

#[test]
fn the_user_header_is_compact_json_that_fits_a_header_whatever_the_name() {
	use base64::Engine as _;

	let user = User {
		id: uuid::Uuid::nil(),
		username: "al.ex-1_".to_owned(),
		role: Role::Admin,
	};

	let value = user_header(&user);

	assert!(
		value
			.bytes()
			.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
	);
	assert_eq!(
		String::from_utf8_lossy(&ok(URL_SAFE_NO_PAD.decode(&value))),
		r#"{"id":"00000000-0000-0000-0000-000000000000","role":"admin","username":"al.ex-1_"}"#
	);
}
