//! The remote commands against a live HTTP server: one that answers as octarr does, and the
//! engine itself with a minted token.

use std::collections::BTreeMap;
use std::error::Error;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::middleware::Next;
use axum::response::Response;
use axum::routing::get;
use http::{StatusCode, Uri};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use super::*;
use crate::cli::{Command, parse};

const TOKEN: &str = "oct_0123456789abcdef_ExampleSecretExampleSecretExampleSecret12";
const APP_KEY: &str = "invented-app-key-0000";
const NOW: i64 = 1_800_000_000_000;

type TestResult = Result<(), Box<dyn Error>>;

/// What one run printed.
struct Ran {
	code: u8,
	out: String,
	err: String,
}

impl Ran {
	/// Whether the token shows anywhere in what was printed.
	fn leaks(&self) -> bool {
		self.out.contains(TOKEN) || self.err.contains(TOKEN)
	}
}

/// Runs `octarr <words>` with `env` as the environment, as `main` does but into buffers.
async fn octarr(words: &[&str], env: &[(&str, &str)]) -> Result<Ran, Box<dyn Error>> {
	let env: BTreeMap<String, String> = env
		.iter()
		.map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
		.collect();
	let lookup = move |name: &str| env.get(name).cloned();
	let surroundings = Surroundings {
		env: &lookup,
		now: NOW,
	};
	let Command::Remote(remote) = parse(words.iter().map(|word| (*word).to_owned())) else {
		return Err(format!("{words:?} is no remote command").into());
	};
	let (mut out, mut err) = (Vec::new(), Vec::new());

	let code = run(remote, &surroundings, &mut out, &mut err).await;

	Ok(Ran {
		code,
		out: String::from_utf8(out)?,
		err: String::from_utf8(err)?,
	})
}

/// A server that answers as octarr's API does, to a request with [`TOKEN`] only.
struct Fake {
	url: String,
	/// The query of each request to the ledger.
	ledger_queries: Arc<Mutex<Vec<String>>>,
}

fn json_response(status: StatusCode, body: &Value) -> Response {
	let mut response = Response::new(Body::from(body.to_string()));
	*response.status_mut() = status;
	response.headers_mut().insert(
		http::header::CONTENT_TYPE,
		http::HeaderValue::from_static("application/json"),
	);
	response
}

async fn bearer_only(request: Request, next: Next) -> Response {
	let expected = format!("Bearer {TOKEN}");
	let authorized = request
		.headers()
		.get(http::header::AUTHORIZATION)
		.is_some_and(|value| value.as_bytes() == expected.as_bytes());

	if authorized {
		next.run(request).await
	} else {
		json_response(
			StatusCode::UNAUTHORIZED,
			&json!({"code": "unauthorized", "message": "That token opens nothing."}),
		)
	}
}

fn home() -> Value {
	json!({
		"services": [
			{"id": "healer", "title": "Healer", "link": "/healer/", "outcome": {"state": "on",
				"summary": {"status": "attention", "headline": "1 incident",
					"facts": [{"label": "Items", "count": 12}]}}},
			{"id": "downloads", "title": "Downloads", "link": "/downloads/", "outcome": {
				"state": "on", "summary": {"status": "ok", "headline": "All quiet", "facts": []}}}
		],
		"apps": {"total": 2, "reachable": 2, "unreachable": [], "idle": [], "drifting": []}
	})
}

fn overview() -> Value {
	json!({
		"lastPass": {"kind": "queue", "startedAt": NOW - 61_000, "finishedAt": NOW - 60_000,
			"durationMs": 1000, "complete": true, "requests": 3},
		"lastFullAt": null,
		"passes": 4,
		"counts": {"items": 12, "missing": 1, "overdue": 1, "unexplained": 0,
			"incidentsOpen": 1},
		"states": [],
		"incidents": [{"key": "queue:tv:3:F-Q9", "cause": "F-Q9",
			"causeTitle": "Stalled download", "state": "open", "priority": "digest", "items": 1,
			"scope": "Example Show S02E03", "proposal": "Search for another release",
			"evidence": ["seeds = 0"], "since": NOW - 3_600_000, "lastSeenAt": NOW}],
		// An invented field the CLI must print unchanged with --json and never add itself
		"apps": [{"name": "tv", "kind": "sonarr", "reach": "up", "apiKey": APP_KEY}],
		"overdue": []
	})
}

impl Fake {
	async fn start() -> Result<Self, Box<dyn Error>> {
		let ledger_queries = Arc::new(Mutex::new(Vec::new()));
		let seen = Arc::clone(&ledger_queries);

		let router = Router::new()
			.route(
				"/api/v1/core/home",
				get(|| async { json_response(StatusCode::OK, &home()) }),
			)
			.route(
				"/api/v1/healer/overview",
				get(|| async { json_response(StatusCode::OK, &overview()) }),
			)
			.route(
				"/api/v1/core/decisions",
				get(|| async {
					json_response(
						StatusCode::OK,
						&json!({"open": [{"id": "dec-7", "service": "healer",
							"playbook": "replace-release", "class": "a3",
							"title": "Replace a file that does not play", "summary": "",
							"target": {"kind": "episode", "id": "tv:9"}, "preview": null,
							"choices": [{"id": "deny", "label": "Leave it", "executes": false,
								"destructive": false}],
							"defaultChoice": "deny", "deadlineAt": NOW + 86_400_000}],
							"history": []}),
					)
				}),
			)
			.route(
				"/api/v1/core/actions",
				get(move |uri: Uri| {
					let seen = Arc::clone(&seen);
					async move {
						seen.lock()
							.unwrap_or_else(PoisonError::into_inner)
							.push(uri.query().unwrap_or_default().to_owned());
						json_response(
							StatusCode::OK,
							&json!({"actions": [{"id": "act-3", "service": "healer",
								"playbook": "retry-import", "class": "a1", "status": "shadow",
								"target": {"kind": "download", "id": "torrents:ab12"},
								"description": "Retry the import", "createdAt": NOW - 120_000}],
								"settings": {"mode": "observe",
									"safeMode": {"engaged": false}}}),
						)
					}
				}),
			)
			.route(
				"/api/v1/healer/timeline",
				get(|| async {
					json_response(
						StatusCode::OK,
						&json!({"requests": [{"request": 5, "title": "Example Movie",
							"mediaType": "movie", "stage": "grabbed", "ending": null,
							"nextStep": "Wait for the download to start",
							"stages": [{"stage": "requested", "at": NOW - 7_200_000},
								{"stage": "grabbed", "at": NOW - 600_000}]}]}),
					)
				}),
			)
			.route(
				"/api/v1/healer/space",
				get(|| async {
					json_response(
						StatusCode::OK,
						&json!({"reclaimableBytes": 1_073_741_824_u64, "candidates": [
							{"client": "torrents", "hash": "ab12", "name": "Example.Release",
								"bytes": 1_073_741_824_u64, "reason": "orphan",
								"decision": null}]}),
					)
				}),
			)
			// A server that fails, and echoes what it should not, with a terminal's escape
			.route(
				"/api/v1/healer/completeness",
				get(|| async {
					json_response(
						StatusCode::INTERNAL_SERVER_ERROR,
						&json!({"code": "failed",
							"message": format!("broke \u{1b}[31mwhile reading {TOKEN}")}),
					)
				}),
			)
			.fallback(|| async {
				json_response(
					StatusCode::NOT_FOUND,
					&json!({"code": "not_found", "message": "There's nothing here."}),
				)
			})
			.layer(axum::middleware::from_fn(bearer_only));

		let listener = TcpListener::bind("127.0.0.1:0").await?;
		let url = format!("http://{}", listener.local_addr()?);
		tokio::spawn(async move { axum::serve(listener, router).await });

		Ok(Self {
			url,
			ledger_queries,
		})
	}

	fn env(&self) -> [(&str, &str); 2] {
		[("OCTARR_URL", self.url.as_str()), ("OCTARR_TOKEN", TOKEN)]
	}
}

#[tokio::test]
async fn each_command_prints_what_octarr_answered() -> TestResult {
	let fake = Fake::start().await?;
	let env = fake.env();

	let status = octarr(&["status"], &env).await?;
	assert_eq!(status.code, EXIT_OK, "{}", status.err);
	assert!(status.out.starts_with("Apps: 2 of 2 reachable\n"));
	assert!(
		status
			.out
			.contains("healer     attention  1 incident (Items 12)\n")
	);
	assert!(
		status
			.out
			.contains("Healer: last pass 1m ago (queue, complete); 12 items")
	);

	let incidents = octarr(&["incidents"], &env).await?;
	assert_eq!(incidents.code, EXIT_OK);
	assert!(
		incidents
			.out
			.starts_with("F-Q9 Stalled download  [open, digest]  1 items, since 1h ago\n")
	);

	let decisions = octarr(&["decisions"], &env).await?;
	assert_eq!(decisions.code, EXIT_OK);
	assert!(
		decisions
			.out
			.starts_with("dec-7  A3  Replace a file that does not play  (deadline in 1d)\n")
	);

	let actions = octarr(&["actions", "--limit", "5"], &env).await?;
	assert_eq!(actions.code, EXIT_OK);
	assert!(actions.out.starts_with("Mode: observe\n\n"));
	assert!(
		actions
			.out
			.contains("2m ago  act-3  A1     shadow  healer/retry-import")
	);
	assert_eq!(
		*fake
			.ledger_queries
			.lock()
			.unwrap_or_else(PoisonError::into_inner),
		vec!["limit=5".to_owned()]
	);

	let timeline = octarr(&["timeline"], &env).await?;
	assert_eq!(timeline.code, EXIT_OK);
	assert!(
		timeline
			.out
			.contains("5        movie  grabbed  10m ago  Example Movie")
	);

	let space = octarr(&["space"], &env).await?;
	assert_eq!(space.code, EXIT_OK);
	assert!(space.out.starts_with("Reclaimable: 1.0 GiB\n"));
	assert!(
		space
			.out
			.contains("torrents  1.0 GiB  orphan  -         Example.Release\n")
	);

	for ran in [&status, &incidents, &decisions, &actions, &timeline, &space] {
		assert_eq!(ran.err, "");
		assert!(!ran.leaks());
		assert!(!ran.out.contains(APP_KEY));
	}
	Ok(())
}

#[tokio::test]
async fn json_is_the_answer_unchanged_and_adds_no_secret() -> TestResult {
	let fake = Fake::start().await?;

	// The token as a flag, after the other flag
	let ran = octarr(
		&["incidents", "--json", "--token", TOKEN],
		&[("OCTARR_URL", fake.url.as_str())],
	)
	.await?;

	assert_eq!(ran.code, EXIT_OK, "{}", ran.err);
	assert_eq!(serde_json::from_str::<Value>(&ran.out)?, overview());
	assert_eq!(ran.out.matches(APP_KEY).count(), 1);
	assert!(!ran.leaks());

	let status = octarr(&["status", "--json"], &fake.env()).await?;
	assert_eq!(
		serde_json::from_str::<Value>(&status.out)?,
		json!({"home": home(), "healer": overview()})
	);
	assert!(!status.leaks());
	Ok(())
}

#[tokio::test]
async fn a_refused_token_a_missing_route_and_a_failure_have_their_own_exit_codes() -> TestResult {
	let fake = Fake::start().await?;
	let wrong = "oct_fedcba9876543210_WrongSecretWrongSecretWrongSecretWrongSecr";

	let refused = octarr(&["decisions", "--token", wrong], &fake.env()).await?;
	assert_eq!(refused.code, EXIT_UNAUTHORIZED);
	assert_eq!(refused.out, "");
	assert!(refused.err.contains("refused the token (401)"));
	assert!(refused.err.ends_with(": That token opens nothing.\n"));
	assert!(!refused.err.contains(wrong));

	let missing = octarr(&["explain", "tv:9"], &fake.env()).await?;
	assert_eq!(missing.code, EXIT_NOT_FOUND);
	assert_eq!(
		missing.err,
		"octarr explain: this octarr does not offer explanations yet (404)\n"
	);

	let failed = octarr(&["completeness", "--json"], &fake.env()).await?;
	assert_eq!(failed.code, EXIT_FAILED);
	assert_eq!(failed.out, "");
	assert!(
		failed
			.err
			.contains("answered 500: broke [31mwhile reading [redacted]")
	);
	assert!(!failed.err.contains('\u{1b}'));

	for ran in [&refused, &missing, &failed] {
		assert!(!ran.leaks());
	}
	Ok(())
}

#[tokio::test]
async fn no_server_a_bad_url_or_no_token_are_said_without_the_secrets() -> TestResult {
	// A port that was open a moment ago and is closed now
	let listener = TcpListener::bind("127.0.0.1:0").await?;
	let closed = format!("http://{}", listener.local_addr()?);
	drop(listener);

	let refused = octarr(&["status", "--url", &closed], &[("OCTARR_TOKEN", TOKEN)]).await?;
	assert_eq!(refused.code, EXIT_UNREACHABLE);
	assert_eq!(
		refused.err,
		format!("octarr status: cannot connect to {closed}\n")
	);

	let userinfo = octarr(
		&["status"],
		&[
			("OCTARR_URL", "http://someone:hunter2@octarr.example.test"),
			("OCTARR_TOKEN", TOKEN),
		],
	)
	.await?;
	assert_eq!(userinfo.code, EXIT_UNREACHABLE);
	assert!(!userinfo.err.contains("hunter2"));
	assert!(!userinfo.err.contains("someone"));

	let garbage = octarr(
		&["status", "--url", "not a url"],
		&[("OCTARR_TOKEN", TOKEN)],
	)
	.await?;
	assert_eq!(garbage.code, EXIT_UNREACHABLE);

	let tokenless = octarr(&["status", "--url", &closed], &[]).await?;
	assert_eq!(tokenless.code, EXIT_USAGE);
	assert!(tokenless.err.contains("OCTARR_TOKEN"));

	let nowhere = octarr(&["status"], &[("OCTARR_TOKEN", TOKEN)]).await?;
	assert_eq!(nowhere.code, EXIT_USAGE);

	for ran in [&refused, &userinfo, &garbage, &tokenless, &nowhere] {
		assert_eq!(ran.out, "");
		assert!(!ran.leaks());
	}
	Ok(())
}

#[tokio::test]
async fn a_token_across_the_cut_leaves_no_piece_of_itself() -> TestResult {
	// The token starts a few characters before the 200th, so a cut made before it is taken out
	// would leave its first characters
	let padding = "x".repeat(190);
	let long = format!("{padding}{TOKEN} and after");
	let failing = long.clone();
	let answering = long.clone();
	let router = Router::new()
		.route(
			"/api/v1/healer/completeness",
			get(move || {
				let message = failing.clone();
				async move {
					json_response(
						StatusCode::INTERNAL_SERVER_ERROR,
						&json!({"code": "failed", "message": message}),
					)
				}
			}),
		)
		.route(
			"/api/v1/healer/explain",
			get(move || {
				let why = answering.clone();
				async move { json_response(StatusCode::OK, &json!({"why": why, "list": [why]})) }
			}),
		);
	let listener = TcpListener::bind("127.0.0.1:0").await?;
	let url = format!("http://{}", listener.local_addr()?);
	tokio::spawn(async move { axum::serve(listener, router).await });
	let env = [("OCTARR_URL", url.as_str()), ("OCTARR_TOKEN", TOKEN)];

	let failed = octarr(&["completeness"], &env).await?;
	let failed_json = octarr(&["completeness", "--json"], &env).await?;
	let explained = octarr(&["explain", "tv:9"], &env).await?;
	let explained_json = octarr(&["explain", "tv:9", "--json"], &env).await?;

	assert_eq!(failed.code, EXIT_FAILED);
	assert_eq!(failed_json.code, EXIT_FAILED);
	assert!(failed.err.contains(&format!("answered 500: {padding}")));
	assert_eq!(explained.code, EXIT_OK, "{}", explained.err);
	assert!(explained.out.contains(&format!("why: {padding}")));
	assert!(explained.out.contains(&format!("- {padding}")));
	assert_eq!(explained_json.code, EXIT_OK, "{}", explained_json.err);
	assert!(explained_json.out.contains("[redacted] and after"));
	for ran in [&failed, &failed_json, &explained, &explained_json] {
		for end in 4..=TOKEN.len() {
			let piece = &TOKEN[..end];
			assert!(
				!ran.out.contains(piece) && !ran.err.contains(piece),
				"{piece:?} shows in {:?} {:?}",
				ran.out,
				ran.err
			);
		}
	}
	Ok(())
}

#[test]
fn a_base_url_keeps_its_path_and_drops_its_query() -> TestResult {
	let url = base("https://octarr.example.test/under/here?token=x#y")
		.map_err(|failure| failure.message)?;

	assert_eq!(url.as_str(), "https://octarr.example.test/under/here/");
	assert_eq!(
		url.join(Endpoint::HOME.path)?.as_str(),
		"https://octarr.example.test/under/here/api/v1/core/home"
	);
	assert!(base("ftp://octarr.example.test").is_err());
	Ok(())
}

/// The engine as the binary mounts it, behind the gate, on a port of its own.
mod engine {
	use std::path::PathBuf;

	use octarr_core::auth::{self, Auth, Client, Cost, Scopes, SetupCode, TokenMetrics, gate};
	use octarr_core::config::{Config, Env, Secret};
	use octarr_core::db::{Database, DbOptions};
	use octarr_core::events::Events;
	use octarr_core::metrics::Registry;
	use octarr_core::net::TrustedProxies;

	use super::*;
	use crate::services::{mount, registrar};

	const SETUP_CODE: &str = "example-setup-code";

	/// A directory of its own, removed when dropped.
	struct Scratch(PathBuf);

	impl Drop for Scratch {
		fn drop(&mut self) {
			let _ = std::fs::remove_dir_all(&self.0);
		}
	}

	fn scratch() -> Result<Scratch, std::io::Error> {
		static NEXT: AtomicU32 = AtomicU32::new(0);

		let dir = std::env::temp_dir().join(format!(
			"octarr-cli-{}-{}",
			std::process::id(),
			NEXT.fetch_add(1, Ordering::Relaxed)
		));
		std::fs::create_dir_all(&dir)?;
		Ok(Scratch(dir))
	}

	#[tokio::test]
	async fn the_engine_answers_status_decisions_and_actions_to_a_minted_token() -> TestResult {
		let scratch = scratch()?;
		// The app is not served here; the engine only needs to know where it would be
		let web = scratch.0.join("web");
		std::fs::create_dir_all(web.join("src"))?;
		std::fs::write(web.join("src/start.ts"), "")?;
		let env: Env = [("OCTARR_WEB_DIR", web.to_string_lossy().into_owned())]
			.into_iter()
			.collect();
		let config = Config::from_env(&env, &scratch.0)?;
		let db = Database::open(scratch.0.join("octarr.db"), DbOptions::default()).await?;
		let registrar = registrar()?;
		db.migrate(&registrar.migrations()).await?;
		let events = Events::new(0);
		let registry = Registry::new();
		let mounted = mount(registrar, &config, &db, &registry, events.clone()).await?;

		let auth = Auth::new(
			db.clone(),
			auth::Options {
				public_origin: None,
				trust_proxy: TrustedProxies::default(),
				secret: Secret::new("example-engine-secret".to_owned()),
				setup_code: SetupCode::new(Some(&Secret::new(SETUP_CODE.to_owned())))
					.map_err(|error| error.to_string())?,
				cost: Cost::default(),
				web_dev: None,
				events,
				token_metrics: TokenMetrics::register(&registry)?,
			},
		)
		.await?;
		assert!(auth.open_routes(mounted.open_routes()));
		let client = Client {
			address: "127.0.0.1".to_owned(),
			proto: "http",
			secure: false,
			user_agent: None,
		};
		let opened = auth
			.set_up(
				&client,
				SETUP_CODE,
				"example-admin",
				"an example passphrase",
			)
			.await?
			.map_err(|failure| failure.message)?;
		let minted = auth
			.create_token(&opened.session, "cli", Scopes::parse(["read"])?, None)
			.await?
			.map_err(|failure| failure.message)?;
		let token = minted.token.expose().to_owned();

		let router = mounted
			.routes()
			.layer(axum::middleware::from_fn_with_state(auth, gate));
		let listener = TcpListener::bind("127.0.0.1:0").await?;
		let url = format!("http://{}", listener.local_addr()?);
		tokio::spawn(async move { axum::serve(listener, router).await });
		let env = [
			("OCTARR_URL", url.as_str()),
			("OCTARR_TOKEN", token.as_str()),
		];

		// No app is configured: the healer is off, and the status says so
		let status = octarr(&["status"], &env).await?;
		assert_eq!(status.code, EXIT_OK, "{}", status.err);
		assert!(status.out.starts_with("Apps: 0 of 0 reachable\n"));
		assert!(status.out.contains("healer "));
		assert!(status.out.contains("\nHealer: "));

		let decisions = octarr(&["decisions"], &env).await?;
		assert_eq!(decisions.code, EXIT_OK, "{}", decisions.err);
		assert_eq!(
			decisions.out,
			"No decisions wait. 0 answered or defaulted recently.\n"
		);

		let actions = octarr(&["actions", "--limit", "10", "--json"], &env).await?;
		assert_eq!(actions.code, EXIT_OK, "{}", actions.err);
		let ledger: Value = serde_json::from_str(&actions.out)?;
		assert_eq!(ledger["actions"], json!([]));

		// The engine refuses a token it never minted
		let refused = octarr(
			&[
				"actions",
				"--token",
				"oct_0000000000000000_NotATokenNotATokenNotATokenNotATokenNot",
			],
			&env,
		)
		.await?;
		assert_eq!(refused.code, EXIT_UNAUTHORIZED);

		for ran in [&status, &decisions, &actions, &refused] {
			assert!(!ran.out.contains(&token) && !ran.err.contains(&token));
		}
		Ok(())
	}
}
