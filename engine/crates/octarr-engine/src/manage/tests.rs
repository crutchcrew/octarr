use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use axum::body::to_bytes;
use octarr_core::auth::User;
use octarr_core::config::vault::Keys;
use octarr_core::db::{Database, DbError, DbOptions};
use octarr_core::metrics::Registry;
use octarr_core::service::{Head, Registrar, SummaryThreads};
use octarr_mocks::sonarr::{self as mock, SonarrState};
use serde_json::{Value, json};
use tower::ServiceExt as _;
use uuid::Uuid;

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// A data directory of its own, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
	fn new() -> Result<Self, std::io::Error> {
		static NEXT: AtomicU32 = AtomicU32::new(0);

		let dir = std::env::temp_dir().join(format!(
			"octarr-manage-{}-{}",
			std::process::id(),
			NEXT.fetch_add(1, Ordering::Relaxed)
		));
		std::fs::create_dir_all(dir.join("config"))?;
		Ok(Self(dir))
	}
}

impl Drop for Scratch {
	fn drop(&mut self) {
		let _ = std::fs::remove_dir_all(&self.0);
	}
}

/// The Apps page's routes over a database of their own, and who asks.
struct Page {
	routes: Router,
	manage: Arc<Manage>,
	db: Database,
	admin: User,
}

async fn page(scratch: &Scratch) -> Result<Page, Box<dyn std::error::Error>> {
	let metrics = Registry::new();
	let db = Database::open(scratch.0.join("octarr.db"), DbOptions::default()).await?;
	db.migrate(&[]).await?;
	// The same admin every time: a test opens one database twice, as a restart does
	let admin = User {
		id: Uuid::from_u128(1),
		username: "owner".to_owned(),
		role: Role::Admin,
	};
	let id = admin.id.to_string();
	db.write(move |tx| {
		tx.execute(
			"INSERT OR IGNORE INTO users (id, username, role, created_at) VALUES (?1, 'owner', 'admin', 0)",
			[id],
		)?;
		Ok::<_, DbError>(())
	})
	.await?;
	let (services, _) = Registrar::new().mount(&Head {
		db: db.clone(),
		registry: metrics.clone(),
		summaries: SummaryThreads::Caller,
	})?;
	let registry = Arc::new(AppRegistry::new(&metrics)?);
	let saved = Arc::new(Saved::new(db.clone(), Keys::new(None, &scratch.0)));
	let reloader = Arc::new(
		Reloader::new(
			Some(scratch.0.join("config")),
			services,
			Arc::clone(&registry),
			&metrics,
		)?
		.with_saved(Arc::clone(&saved)),
	);
	reloader.reload(Reason::Boot).await;
	let manage = Arc::new(Manage {
		saved,
		registry,
		reloader,
		discoverer: Discoverer::new()?,
	});

	Ok(Page {
		routes: routes(Arc::clone(&manage)),
		manage,
		db,
		admin,
	})
}

impl Page {
	/// Posts `body` to `path` as `user`, and gives the status and the answer.
	async fn post_as(
		&self,
		user: &User,
		path: &str,
		body: &Value,
	) -> Result<(StatusCode, Value), Box<dyn std::error::Error>> {
		let mut request = http::Request::post(path).body(Body::from(body.to_string()))?;

		request.extensions_mut().insert(Session {
			user: user.clone(),
			id: "session".to_owned(),
		});

		let response = self.routes.clone().oneshot(request).await?;
		let status = response.status();
		let bytes = to_bytes(response.into_body(), 1 << 20).await?;

		Ok((status, serde_json::from_slice(&bytes)?))
	}

	async fn post(
		&self,
		path: &str,
		body: &Value,
	) -> Result<(StatusCode, Value), Box<dyn std::error::Error>> {
		self.post_as(&self.admin, path, body).await
	}

	async fn list(&self) -> Result<Value, Box<dyn std::error::Error>> {
		let mut request = http::Request::get("/api/v1/core/apps/saved").body(Body::empty())?;

		request.extensions_mut().insert(Session {
			user: self.admin.clone(),
			id: "session".to_owned(),
		});

		let response = self.routes.clone().oneshot(request).await?;
		let bytes = to_bytes(response.into_body(), 1 << 20).await?;

		Ok(serde_json::from_slice(&bytes)?)
	}

	/// Every sealed credential, as the database has it.
	async fn sealed(&self) -> Result<Vec<Option<String>>, DbError> {
		self.db
			.read(|connection| {
				let mut statement =
					connection.prepare("SELECT credential FROM saved_apps ORDER BY name")?;
				let rows = statement
					.query_map([], |row| row.get(0))?
					.collect::<Result<Vec<_>, _>>()?;

				Ok::<_, DbError>(rows)
			})
			.await
	}

	fn running(&self) -> Vec<String> {
		self.manage
			.registry
			.snapshot()
			.entries
			.keys()
			.cloned()
			.collect()
	}
}

const SAVED: &str = "/api/v1/core/apps/saved";

/// Where the page saves an app: the web process's side of the engine.
const SAVE: &str = "/internal/core/apps/saved";

#[tokio::test]
async fn a_saved_app_runs_at_once_and_its_key_is_nowhere_to_read() -> TestResult {
	let scratch = Scratch::new()?;
	let page = page(&scratch).await?;
	let app = json!({
		"kind": "sonarr",
		"name": "sonarr",
		"url": "http://sonarr.example:8989/",
		"secret": "the-sonarr-api-key",
	});

	let (status, answer) = page.post(SAVE, &app).await?;
	let listed = page.list().await?;
	let sealed = page.sealed().await?;
	let database = std::fs::read(scratch.0.join("octarr.db"))?;

	assert_eq!(status, StatusCode::OK);
	assert_eq!(
		answer,
		json!({ "name": "sonarr", "applied": true, "problems": [] })
	);
	assert_eq!(page.running(), ["sonarr"]);
	assert_eq!(listed["apps"][0]["url"], "http://sonarr.example:8989");
	assert_eq!(listed["apps"][0]["credential"], "saved");
	assert_eq!(listed["key"], "file");
	assert!(!listed.to_string().contains("the-sonarr-api-key"));
	assert!(sealed.iter().all(|sealed| {
		sealed
			.as_deref()
			.is_some_and(|text| text.starts_with("v1."))
	}));
	assert!(
		!database
			.windows(b"the-sonarr-api-key".len())
			.any(|window| window == b"the-sonarr-api-key")
	);
	assert!(scratch.0.join("apps.key").is_file());
	Ok(())
}

#[tokio::test]
async fn only_an_admin_signed_in_sees_or_changes_the_saved_apps() -> TestResult {
	let scratch = Scratch::new()?;
	let page = page(&scratch).await?;
	let viewer = User {
		id: Uuid::new_v4(),
		username: "guest".to_owned(),
		role: Role::Viewer,
	};
	let app = json!({ "kind": "flaresolverr", "name": "solver", "url": "http://solver.example" });

	let mut refused = Vec::new();

	for path in [
		SAVE,
		"/internal/core/apps/saved/remove",
		"/internal/core/apps/saved/try",
		"/internal/core/apps/discover",
	] {
		refused.push(page.post_as(&viewer, path, &app).await?.0);
	}

	let stranger = page
		.routes
		.clone()
		.oneshot(http::Request::get(SAVED).body(Body::empty())?)
		.await?;

	assert_eq!(refused, [StatusCode::FORBIDDEN; 4]);
	assert_eq!(stranger.status(), StatusCode::UNAUTHORIZED);
	assert_eq!(page.running(), [] as [String; 0]);
	Ok(())
}

#[tokio::test]
async fn a_saved_key_is_kept_for_its_address_and_asked_again_for_another() -> TestResult {
	let scratch = Scratch::new()?;
	let page = page(&scratch).await?;
	let first = json!({
		"kind": "sonarr", "name": "sonarr", "url": "http://sonarr.example:8989", "secret": "key-1",
	});
	let same = json!({
		"kind": "sonarr", "name": "sonarr", "url": "http://sonarr.example:8989/", "keep": true,
		"replace": true,
	});
	let moved = json!({
		"kind": "sonarr", "name": "sonarr", "url": "http://elsewhere.example:8989", "keep": true,
		"replace": true,
	});
	let dropped = json!({
		"kind": "sonarr", "name": "sonarr", "url": "http://sonarr.example:8989", "replace": true,
	});

	page.post(SAVE, &first).await?;
	let (kept, _) = page.post(SAVE, &same).await?;
	let (asked, why) = page.post(SAVE, &moved).await?;
	let (needed, _) = page.post(SAVE, &dropped).await?;
	let rows = page.manage.saved.rows().await?;

	assert_eq!(kept, StatusCode::OK);
	assert_eq!(asked, StatusCode::BAD_REQUEST);
	assert!(
		why["message"]
			.as_str()
			.is_some_and(|message| message.starts_with("Enter the credential again"))
	);
	assert_eq!(needed, StatusCode::BAD_REQUEST);
	assert_eq!(
		rows.iter().map(|row| row.url.as_str()).collect::<Vec<_>>(),
		["http://sonarr.example:8989"]
	);
	Ok(())
}

#[tokio::test]
async fn a_form_that_is_no_app_is_turned_down_in_words_and_nothing_is_saved() -> TestResult {
	let scratch = Scratch::new()?;
	let page = page(&scratch).await?;
	let forms = [
		json!({ "kind": "plex", "name": "plex", "url": "http://plex.example" }),
		json!({ "kind": "sonarr", "name": "sonarr", "url": "http://sonarr.example" }),
		json!({ "kind": "sonarr", "name": "sonarr", "url": "http://sonarr.example", "username": "me" }),
		json!({ "kind": "sonarr", "name": "sonarr", "url": "nowhere", "secret": "the-key" }),
		json!({ "kind": "sonarr", "name": "sonarr", "url": "http://a.example", "extra": true }),
	];
	let mut answers = Vec::new();

	for form in &forms {
		let (status, answer) = page.post(SAVE, form).await?;

		answers.push((
			status,
			answer["message"].as_str().unwrap_or_default().to_owned(),
		));
	}

	assert!(
		answers
			.iter()
			.all(|(status, message)| *status == StatusCode::BAD_REQUEST
				&& !message.is_empty()
				&& !message.contains("the-key"))
	);
	assert_eq!(answers[1].1, "Sonarr needs its API key.");
	assert_eq!(page.manage.saved.rows().await?, []);
	Ok(())
}

#[tokio::test]
async fn a_name_a_file_has_is_refused_and_the_file_named() -> TestResult {
	let scratch = Scratch::new()?;
	std::fs::write(
		scratch.0.join("config/apps.toml"),
		"[[apps]]\nkind = \"flaresolverr\"\nname = \"solver\"\nurl = \"http://solver.example:8191\"\n",
	)?;
	let page = page(&scratch).await?;
	let twin = json!({ "kind": "flaresolverr", "name": "solver", "url": "http://other.example" });
	let other =
		json!({ "kind": "flaresolverr", "name": "solver-2", "url": "http://other.example" });

	let (status, answer) = page.post(SAVE, &twin).await?;
	let (added, _) = page.post(SAVE, &other).await?;

	assert_eq!(status, StatusCode::CONFLICT);
	assert_eq!(answer["code"], "in_file");
	assert!(
		answer["message"]
			.as_str()
			.is_some_and(|message| message.contains("apps.toml"))
	);
	assert_eq!(added, StatusCode::OK);
	assert_eq!(page.running(), ["solver", "solver-2"]);
	Ok(())
}

#[tokio::test]
async fn a_removed_app_stops_running_and_a_file_app_is_not_removed_here() -> TestResult {
	let scratch = Scratch::new()?;
	let page = page(&scratch).await?;
	let app = json!({ "kind": "flaresolverr", "name": "solver", "url": "http://solver.example" });

	page.post(SAVE, &app).await?;
	let before = page.running();
	let (status, answer) = page
		.post(
			"/internal/core/apps/saved/remove",
			&json!({ "name": "solver" }),
		)
		.await?;
	let (again, _) = page
		.post(
			"/internal/core/apps/saved/remove",
			&json!({ "name": "solver" }),
		)
		.await?;

	assert_eq!(before, ["solver"]);
	assert_eq!(status, StatusCode::OK);
	assert_eq!(answer["applied"], true);
	assert_eq!(page.running(), [] as [String; 0]);
	assert_eq!(again, StatusCode::NOT_FOUND);
	Ok(())
}

#[tokio::test]
async fn a_try_asks_the_app_once_and_saves_nothing() -> TestResult {
	let scratch = Scratch::new()?;
	let page = page(&scratch).await?;
	let sonarr = mock::start(SonarrState::example("key-1")).await?;
	let form = |secret: &str| json!({ "kind": "sonarr", "name": "sonarr", "url": sonarr.url(), "secret": secret });

	let (status, right) = page
		.post("/internal/core/apps/saved/try", &form("key-1"))
		.await?;
	let (_, wrong) = page
		.post("/internal/core/apps/saved/try", &form("key-2"))
		.await?;

	assert_eq!(status, StatusCode::OK);
	assert_eq!(right["works"], true);
	// What the app says of itself stays in the engine: it could say anything, its key too
	assert_eq!(right.get("version"), None);
	assert_eq!(wrong["works"], false);
	assert_eq!(wrong["error"], "auth");
	assert_eq!(page.manage.saved.rows().await?, []);
	assert_eq!(page.running(), [] as [String; 0]);
	Ok(())
}

#[tokio::test]
async fn saved_apps_come_back_after_a_restart_and_a_lost_key_leaves_out_only_them() -> TestResult {
	let scratch = Scratch::new()?;
	std::fs::write(
		scratch.0.join("config/apps.toml"),
		"[[apps]]\nkind = \"flaresolverr\"\nname = \"solver\"\nurl = \"http://solver.example:8191\"\n",
	)?;
	let app = json!({
		"kind": "sonarr", "name": "sonarr", "url": "http://sonarr.example:8989", "secret": "key-1",
	});
	let again = json!({
		"kind": "sonarr", "name": "sonarr", "url": "http://sonarr.example:8989", "secret": "key-1",
		"replace": true,
	});

	{
		let page = page(&scratch).await?;
		page.post(SAVE, &app).await?;
		page.db.close().await?;
	}

	let back = page(&scratch).await?;
	let running = back.running();
	back.db.close().await?;
	std::fs::remove_file(scratch.0.join("apps.key"))?;

	let lost = page(&scratch).await?;
	let rejected = lost.manage.registry.snapshot().rejected;
	let without = lost.running();
	let listed = lost.list().await?;
	let (again, _) = lost.post(SAVE, &again).await?;

	assert_eq!(running, ["solver", "sonarr"]);
	// The app a file declares runs whatever became of the key
	assert_eq!(without, ["solver"]);
	assert!(rejected.is_none());
	assert!(listed["apps"][0]["problem"].is_string());
	assert_eq!(again, StatusCode::OK);
	assert_eq!(lost.running(), ["solver", "sonarr"]);
	Ok(())
}

#[tokio::test]
async fn a_file_that_takes_a_saved_apps_name_runs_and_the_saved_one_says_why_it_does_not()
-> TestResult {
	let scratch = Scratch::new()?;
	let page = page(&scratch).await?;
	let saved = json!({ "kind": "flaresolverr", "name": "solver", "url": "http://saved.example" });

	page.post(SAVE, &saved).await?;
	std::fs::write(
		scratch.0.join("config/apps.toml"),
		"[[apps]]\nkind = \"flaresolverr\"\nname = \"solver\"\nurl = \"http://declared.example\"\n",
	)?;
	page.manage.reloader.reload(Reason::Saved).await;
	let snapshot = page.manage.registry.snapshot();
	let running: Vec<(&str, &str)> = snapshot
		.config
		.apps
		.iter()
		.map(|app| (app.name.as_str(), app.url.as_str()))
		.collect();
	let listed = page.list().await?;

	assert_eq!(running, [("solver", "http://declared.example")]);
	assert!(snapshot.rejected.is_none());
	assert_eq!(
		listed["apps"][0]["problem"],
		"apps.toml declares an app of this name, and that one runs"
	);
	Ok(())
}

#[tokio::test]
async fn a_file_that_took_the_name_since_the_save_was_checked_is_said_in_the_answer() -> TestResult
{
	let scratch = Scratch::new()?;
	let page = page(&scratch).await?;
	// Written after the last read of the directory: the save is checked against what runs
	std::fs::write(
		scratch.0.join("config/apps.toml"),
		"[[apps]]\nkind = \"flaresolverr\"\nname = \"solver\"\nurl = \"http://declared.example\"\n",
	)?;
	let saved = json!({ "kind": "flaresolverr", "name": "solver", "url": "http://saved.example" });

	let (status, answer) = page.post(SAVE, &saved).await?;

	assert_eq!(status, StatusCode::OK);
	assert_eq!(answer["applied"], false);
	assert_eq!(
		answer["problems"],
		json!([
			"apps.toml declares an app named \"solver\", and that one runs: the saved one is left out"
		])
	);
	Ok(())
}

#[tokio::test]
async fn saved_apps_that_cannot_be_read_at_all_keep_what_runs() -> TestResult {
	let scratch = Scratch::new()?;
	let page = page(&scratch).await?;
	let app = json!({ "kind": "flaresolverr", "name": "solver", "url": "http://solver.example" });

	page.post(SAVE, &app).await?;
	page.db.close().await?;
	page.manage.reloader.reload(Reason::Saved).await;

	// Nothing is known of the saved apps, which is not the same as there being none
	assert_eq!(page.running(), ["solver"]);
	assert!(page.manage.registry.snapshot().rejected.is_some());
	Ok(())
}

#[tokio::test]
async fn a_change_to_an_app_that_was_removed_does_not_bring_it_back() -> TestResult {
	let scratch = Scratch::new()?;
	let page = page(&scratch).await?;
	let change = json!({
		"kind": "flaresolverr", "name": "solver", "url": "http://solver.example", "replace": true,
	});

	let (status, answer) = page.post(SAVE, &change).await?;

	assert_eq!(status, StatusCode::NOT_FOUND);
	assert_eq!(answer["code"], "not_saved");
	assert_eq!(page.manage.saved.rows().await?, []);
	Ok(())
}

#[tokio::test]
async fn adding_an_app_never_overwrites_a_saved_one_of_its_name() -> TestResult {
	let scratch = Scratch::new()?;
	let page = page(&scratch).await?;
	let first = json!({ "kind": "flaresolverr", "name": "solver", "url": "http://first.example" });
	let second =
		json!({ "kind": "flaresolverr", "name": "solver", "url": "http://second.example" });

	page.post(SAVE, &first).await?;
	let (status, answer) = page.post(SAVE, &second).await?;
	let rows = page.manage.saved.rows().await?;

	assert_eq!(status, StatusCode::CONFLICT);
	assert_eq!(answer["code"], "name_taken");
	assert_eq!(
		rows.iter().map(|row| row.url.as_str()).collect::<Vec<_>>(),
		["http://first.example"]
	);
	Ok(())
}

#[tokio::test]
async fn a_look_takes_a_host_name_and_nothing_a_url_could_be_bent_with() -> TestResult {
	let scratch = Scratch::new()?;
	let page = page(&scratch).await?;
	let mut refused = Vec::new();

	for host in [
		"http://nas.local",
		"nas.local/path",
		"nas local",
		"a@b",
		"[::1]",
	] {
		refused.push(
			page.post("/internal/core/apps/discover", &json!({ "host": host }))
				.await?
				.0,
		);
	}

	assert_eq!(refused, [StatusCode::BAD_REQUEST; 5]);
	Ok(())
}
