//! The read routes over a small invented library written straight into the healer's tables: one
//! show with a missing season, an unmonitored one and one not out yet, one complete show, and a
//! movie. Every count asserted below is the count by hand of the rows written here.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use octarr_core::apps::Apps;
use octarr_core::db::rusqlite::params;
use octarr_core::db::{Database, DbError, DbOptions};
use octarr_core::metrics::Registry;
use octarr_core::service::{Head, Registrar, Services, SummaryThreads};
use octarr_tentacles::http::{Connector, Secret};
use octarr_tentacles::sonarr::{Options, Sonarr};
use serde_json::{Value, json};
use tower::ServiceExt as _;

use crate::Healer;
use crate::cause::Cause;
use crate::diagnose::{Context, Evidence, Incident, IncidentKey, IncidentState, Priority, propose};
use crate::state::{ItemKey, Timestamp};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// A key the fixture's Sonarr is configured with; no answer may carry it.
const KEY: &str = "explain-test-key-4c1d";

/// The credential of an app of another kind, which the healer never reaches: an app's text that
/// holds it is scrubbed all the same.
const ELSEWHERE: &str = "Other+App+Secret/7e1f";

/// [`ELSEWHERE`] as a query writes it.
const ELSEWHERE_QUERY: &str = "Other%2BApp%2BSecret%2F7e1f";

/// A path the library rows carry; no answer may carry it either.
const PRIVATE_PATH: &str = "/srv/hidden-library-root";

/// Long ago, and long ahead, in Unix milliseconds.
const AIRED: i64 = 1_580_000_000_000;
const AHEAD: i64 = 4_000_000_000_000;

struct Scratch(PathBuf);

impl Drop for Scratch {
	fn drop(&mut self) {
		let _ = std::fs::remove_dir_all(&self.0);
	}
}

struct Rig {
	_dir: Scratch,
	db: Database,
	_services: Services,
	router: Router,
}

impl Rig {
	async fn start(name: &str) -> Result<Self, Box<dyn std::error::Error>> {
		Self::hiding(name, &[]).await
	}

	/// A rig whose apps' credentials include `more`, besides the fixture's.
	async fn hiding(name: &str, more: &[&str]) -> Result<Self, Box<dyn std::error::Error>> {
		let stamp = SystemTime::now()
			.duration_since(SystemTime::UNIX_EPOCH)
			.unwrap_or_default()
			.as_nanos();
		let dir = Scratch(std::env::temp_dir().join(format!(
			"octarr-explain-{}-{name}-{stamp}",
			std::process::id()
		)));
		std::fs::create_dir_all(&dir.0)?;
		let db = Database::open(dir.0.join("octarr.db"), DbOptions::default()).await?;
		let mut registrar = Registrar::new();
		registrar.register(Healer::default())?;
		db.migrate(&registrar.migrations()).await?;
		let (services, _jobs) = registrar.mount(&Head {
			db: db.clone(),
			registry: Registry::new(),
			summaries: SummaryThreads::Caller,
		})?;
		// The routes read the tables only; the Sonarr is there to turn the service on
		let connector = Connector::new()?;
		let settings = Sonarr::settings("http://127.0.0.1:9", Secret::new(KEY))?;
		let sonarr = Sonarr::new(&connector, "sonarr", settings, Options::default());
		services.apply(
			&Apps::new()
				.with("sonarr", Arc::new(sonarr))
				.with_secrets([KEY, ELSEWHERE].into_iter().chain(more.iter().copied())),
			&BTreeSet::new(),
		);
		let router = services.router();
		seed(&db).await?;

		Ok(Self {
			_dir: dir,
			db,
			_services: services,
			router,
		})
	}

	async fn get(&self, path: &str) -> Result<(u16, Value), Box<dyn std::error::Error>> {
		let response = self
			.router
			.clone()
			.oneshot(Request::get(path).body(Body::empty())?)
			.await?;
		let status = response.status().as_u16();
		let body = to_bytes(response.into_body(), 1 << 22).await?;
		let text = String::from_utf8_lossy(&body);
		assert!(!text.contains(KEY), "{path} holds the key: {text}");
		assert!(
			!text.contains(ELSEWHERE),
			"{path} holds another app's key: {text}"
		);
		assert!(!text.contains(PRIVATE_PATH), "{path} holds a path: {text}");

		Ok((status, serde_json::from_slice(&body)?))
	}
}

/// The incident of the first show's first season: two episodes no search has found.
fn incident() -> Incident {
	let key = IncidentKey::Season {
		series: 1,
		season: 1,
		cause: Cause::SearchOverdue,
	};
	let now = Timestamp::from_unix_seconds(AIRED / 1000 + 86_400);

	Incident {
		cause: Cause::SearchOverdue,
		state: IncidentState::Open,
		priority: Priority::Digest,
		items: [102, 103]
			.into_iter()
			.map(|episode| ItemKey::Episode { series: 1, episode })
			.collect(),
		evidence: vec![
			Evidence::new("search.last_at", "2020-01-02 00:00 UTC"),
			// A credential that slipped into a message is masked when it is recorded
			Evidence::new("indexer.message", format!("refused apikey={KEY}")),
		],
		proposal: propose(Cause::SearchOverdue, &key, 2, &Context::default()),
		opened_at: now,
		since: now,
		last_seen_at: now,
		resolved_at: None,
		failed_verifications: 0,
		key,
	}
}

/// A row of `healer_items` as the fixture writes it: key, app, series, season, episode, movie,
/// state, missing, overdue, cause, incident, explanation, deadline.
type ItemRow<'a> = (
	&'a str,
	&'a str,
	Option<i64>,
	Option<i64>,
	Option<i64>,
	Option<i64>,
	&'a str,
	i64,
	i64,
	Option<&'a str>,
	Option<&'a str>,
	&'a str,
	Option<i64>,
);

#[expect(
	clippy::too_many_lines,
	reason = "The whole invented library, row by row, so a count by hand can follow it"
)]
async fn seed(db: &Database) -> Result<(), DbError> {
	let incident = incident();
	let body =
		serde_json::to_string(&incident).map_err(|error| DbError::Task(error.to_string()))?;
	let incident_key = incident.key.to_string();
	let proposal = json!({ "summary": incident.proposal.summary }).to_string();
	let since = incident.since.as_unix_seconds() * 1000;

	db.write(move |tx| {
		tx.execute(
			"INSERT INTO healer_passes (kind, started_at, finished_at, duration_ms, complete,
				changed, items, missing, overdue, unexplained, not_covered, incidents_open,
				unknown_messages, queue_rows, ghosts, unknown_series, transfers, requests,
				with_file, stale_sources, requests_approved, requests_unmatched)
			VALUES ('full', ?1, ?1, 10, 1, 1, 6, 3, 3, 0, 2, 1, 0, 0, 0, 0, 0, 12, 3, 0, 0, 0)",
			[AIRED + 1000],
		)?;
		for (id, title, monitored) in [(1, "Example Show", 1), (2, "Complete Show", 1)] {
			tx.execute(
				"INSERT INTO healer_series (app, id, item_series, title, monitored, tvdb_id, path,
					runtime_minutes, quality_profile_id)
				VALUES ('sonarr', ?1, ?1, ?2, ?3, 0, ?4, 40, 1)",
				params![id, title, monitored, format!("{PRIVATE_PATH}/{title}")],
			)?;
		}
		// Seasons as a pass counts them: number, monitored, episodes, aired, present, missing,
		// not covered, not due, overdue
		for (series, number, monitored, counts) in [
			(1, 0, 0, [1, 1, 0, 0, 0, 0, 0]),
			(1, 1, 1, [3, 3, 1, 2, 0, 0, 2]),
			(1, 2, 0, [2, 2, 0, 0, 2, 0, 0]),
			(1, 3, 1, [1, 0, 0, 0, 0, 1, 0]),
			(2, 1, 1, [2, 2, 2, 0, 0, 0, 0]),
		] {
			let [
				episodes,
				aired,
				present,
				missing,
				not_covered,
				not_due,
				overdue,
			] = counts;
			tx.execute(
				"INSERT INTO healer_seasons (app, series_id, number, monitored, episodes, aired,
					present, missing, queued, not_covered, not_due, overdue)
				VALUES ('sonarr', ?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, ?9, ?10)",
				params![
					series,
					number,
					monitored,
					episodes,
					aired,
					present,
					missing,
					not_covered,
					not_due,
					overdue
				],
			)?;
		}
		// Episodes: id, series, season, number, aired at, monitored, has a file
		for (id, series, season, number, air, monitored, file) in [
			(100, 1, 0, 1, AIRED, 0, 0),
			(101, 1, 1, 1, AIRED, 1, 1),
			(102, 1, 1, 2, AIRED, 1, 0),
			(103, 1, 1, 3, AIRED, 1, 0),
			(201, 1, 2, 1, AIRED, 0, 0),
			(202, 1, 2, 2, AIRED, 0, 0),
			(301, 1, 3, 1, AHEAD, 1, 0),
			(401, 2, 1, 1, AIRED, 1, 1),
			(402, 2, 1, 2, AIRED, 1, 1),
		] {
			tx.execute(
				"INSERT INTO healer_episodes (app, id, series_id, season, number, title, air_date,
					monitored, has_file, file_id, last_search_at)
				VALUES ('sonarr', ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL)",
				params![
					id,
					series,
					season,
					number,
					format!("Episode {number}"),
					air,
					monitored,
					file,
					file * id
				],
			)?;
		}
		tx.execute(
			"INSERT INTO healer_movies (app, id, item_movie, title, year, tmdb_id, monitored,
				has_file, file_id, minimum_availability, in_cinemas, digital_release,
				physical_release, path, last_search_at)
			VALUES ('radarr', 1, 1, 'Example Movie', 2020, 0, 1, 0, 0, 'released', ?1, ?1, NULL,
				?2, NULL)",
			params![AIRED, format!("{PRIVATE_PATH}/Example Movie")],
		)?;
		// Tracked items: key, app, series, season, episode, movie, state, missing, overdue,
		// cause, incident, explanation, deadline
		let items: [ItemRow<'_>; 5] = [
			(
				"episode:1:101",
				"sonarr",
				Some(1),
				Some(1),
				Some(101),
				None,
				"imported",
				0,
				0,
				None,
				None,
				"It has its file.",
				None,
			),
			(
				"episode:1:102",
				"sonarr",
				Some(1),
				Some(1),
				Some(102),
				None,
				"no_release",
				1,
				1,
				Some("F-S1"),
				Some(incident_key.as_str()),
				"No search has found a release since it aired.",
				Some(AIRED + 86_400_000),
			),
			(
				"episode:1:103",
				"sonarr",
				Some(1),
				Some(1),
				Some(103),
				None,
				"no_release",
				1,
				1,
				Some("F-S1"),
				Some(incident_key.as_str()),
				"No search has found a release since it aired.",
				Some(AIRED + 86_400_000),
			),
			(
				"episode:1:301",
				"sonarr",
				Some(1),
				Some(3),
				Some(301),
				None,
				"not_due",
				0,
				0,
				None,
				None,
				"It is not out yet.",
				None,
			),
			(
				"movie:1",
				"radarr",
				None,
				None,
				None,
				Some(1),
				"wanted",
				1,
				1,
				Some("F-X0"),
				None,
				"Nothing explains it yet.",
				Some(AIRED + 86_400_000),
			),
		];
		for (
			key,
			app,
			series,
			season,
			episode,
			movie,
			state,
			missing,
			overdue,
			cause,
			incident,
			explanation,
			deadline,
		) in items
		{
			tx.execute(
				"INSERT INTO healer_items (key, kind, app, series_id, season, episode_id,
					movie_id, state, missing, wanted, overdue, cause, incident, explanation,
					due_at, deadline_at, first_seen_at, state_since, last_observed_at,
					last_progress_at, file_since, listed_since)
				VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
					?14, ?14, ?14, NULL, NULL, NULL)",
				params![
					key,
					if movie.is_some() { "movie" } else { "episode" },
					app,
					series,
					season,
					episode,
					movie,
					state,
					missing,
					overdue,
					cause,
					incident,
					explanation,
					AIRED,
					deadline
				],
			)?;
		}
		store_incident(tx, &incident_key, &proposal, since, &body)?;
		Ok::<_, DbError>(())
	})
	.await
}

/// Writes an open incident of the first show's first season as the store writes one.
fn store_incident(
	tx: &octarr_core::db::rusqlite::Transaction<'_>,
	key: &str,
	proposal: &str,
	since: i64,
	body: &str,
) -> Result<(), DbError> {
	tx.execute(
		"INSERT INTO healer_incidents (key, cause, state, priority, items, scope, evidence,
			proposal, opened_at, since, last_seen_at, resolved_at, body)
		VALUES (?1, 'F-S1', 'open', 'digest', 2, 'series 1 season 1', '[]', ?2, ?3, ?3, ?3,
			NULL, ?4)",
		params![key, proposal, since, body],
	)?;
	Ok(())
}

#[tokio::test]
async fn the_incidents_filter_by_status_cause_stage_and_app() -> TestResult {
	let rig = Rig::start("incidents").await?;

	let (status, all) = rig.get("/api/v1/healer/incidents").await?;
	let (_, by_cause) = rig
		.get("/api/v1/healer/incidents?cause=F-S1&stage=search")
		.await?;
	let (_, other_cause) = rig.get("/api/v1/healer/incidents?cause=F-Q9").await?;
	let (_, by_app) = rig.get("/api/v1/healer/incidents?app=sonarr").await?;
	let (_, other_app) = rig.get("/api/v1/healer/incidents?app=radarr").await?;
	let (_, resolved) = rig.get("/api/v1/healer/incidents?status=resolved").await?;
	let (bad_cause, refused) = rig.get("/api/v1/healer/incidents?cause=F-ZZ").await?;
	let (bad_status, _) = rig.get("/api/v1/healer/incidents?status=later").await?;

	assert_eq!(status, 200);
	assert_eq!(all["total"], 1);
	let [one] = all["incidents"].as_array().map_or(&[][..], Vec::as_slice) else {
		return Err(format!("one incident: {all}").into());
	};
	assert_eq!(one["key"], "season:1:1:F-S1");
	assert_eq!(one["cause"], "F-S1");
	assert_eq!(one["stage"], "search");
	assert_eq!(one["state"], "open");
	assert_eq!(one["items"], 2);
	assert_eq!(one["apps"], json!(["sonarr"]));
	assert!(
		one["proposal"]
			.as_str()
			.is_some_and(|text| !text.is_empty())
	);
	assert_eq!(all["causes"][0]["value"], "F-S1");
	assert_eq!(all["causes"][0]["count"], 1);
	assert_eq!(all["filters"]["status"], "active");
	for (answer, count) in [
		(&by_cause, 1),
		(&other_cause, 0),
		(&by_app, 1),
		(&other_app, 0),
		(&resolved, 0),
	] {
		assert_eq!(
			answer["incidents"].as_array().map(Vec::len),
			Some(count),
			"{answer}"
		);
	}
	assert_eq!((bad_cause, bad_status), (400, 400));
	assert_eq!(refused["error"], "bad_query");
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn an_incident_shows_its_evidence_items_and_what_octarr_would_do() -> TestResult {
	let rig = Rig::start("incident").await?;

	let (status, detail) = rig
		.get("/api/v1/healer/incidents/season%3A1%3A1%3AF-S1")
		.await?;
	let (missing, gone) = rig.get("/api/v1/healer/incidents/season:9:9:F-S1").await?;

	assert_eq!(status, 200, "{detail}");
	assert_eq!(detail["summary"]["key"], "season:1:1:F-S1");
	assert_eq!(
		detail["causeDescription"],
		Cause::SearchOverdue.description()
	);
	assert!(
		detail["explanation"]
			.as_str()
			.is_some_and(|text| text.contains("(F-S1)") && text.contains("nothing was done")),
		"{detail}"
	);
	assert_eq!(
		detail["evidence"][0],
		json!({ "field": "search.last_at", "value": "2020-01-02 00:00 UTC" })
	);
	assert_eq!(detail["evidence"][1]["value"], "refused apikey=[redacted]");
	assert_eq!(
		detail["items"]
			.as_array()
			.into_iter()
			.flatten()
			.map(|item| item["title"].as_str().unwrap_or_default())
			.collect::<Vec<_>>(),
		["Example Show S01E02", "Example Show S01E03"]
	);
	assert_eq!(detail["items"][0]["state"], "no_release");
	assert_eq!(detail["proposal"]["observeOnly"], true);
	assert!(
		["A0", "A1", "A2", "A3", "ESC"]
			.contains(&detail["proposal"]["class"].as_str().unwrap_or_default())
	);
	assert_eq!(missing, 404);
	assert_eq!(gone["error"], "not_found");
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn an_episode_named_by_title_says_why_it_is_missing() -> TestResult {
	let rig = Rig::start("episode").await?;

	let (status, answer) = rig
		.get("/api/v1/healer/explain?q=example+show&season=1&episode=2")
		.await?;

	assert_eq!(status, 200, "{answer}");
	assert_eq!(answer["matched"], 1);
	let item = &answer["items"][0];
	assert_eq!(item["key"], "episode:1:102");
	assert_eq!(item["title"], "Example Show S01E02");
	assert_eq!(item["state"], "no_release");
	assert_eq!(item["overdue"], true);
	assert!(item["overdueByMs"].as_i64().is_some_and(|ms| ms > 0));
	assert_eq!(item["cause"], "F-S1");
	assert_eq!(item["stage"], "search");
	assert_eq!(item["incident"]["key"], "season:1:1:F-S1");
	assert_eq!(item["proposal"]["observeOnly"], true);
	assert_eq!(item["evidence"][0]["field"], "search.last_at");
	let why = item["why"].as_str().unwrap_or_default();
	assert!(why.contains("overdue"), "{why}");
	assert!(why.contains("F-S1"), "{why}");
	assert!(why.contains("nothing was done"), "{why}");
	assert_eq!(answer["lastFullAt"], AIRED + 1000);
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn a_series_lists_every_aired_episode_without_a_file_and_why() -> TestResult {
	let rig = Rig::start("series").await?;

	let (status, answer) = rig.get("/api/v1/healer/explain?series=1").await?;
	let (_, a_file) = rig
		.get("/api/v1/healer/explain?series=1&season=1&episode=1")
		.await?;
	let (_, not_out) = rig
		.get("/api/v1/healer/explain?series=1&season=3&episode=1")
		.await?;

	assert_eq!(status, 200);
	// The two overdue first, then the specials and the unmonitored season
	let listed: Vec<(&str, &str)> = answer["items"]
		.as_array()
		.into_iter()
		.flatten()
		.map(|item| {
			(
				item["title"].as_str().unwrap_or_default(),
				item["cause"].as_str().unwrap_or("none"),
			)
		})
		.collect();
	assert_eq!(
		listed,
		[
			("Example Show S01E02", "F-S1"),
			("Example Show S01E03", "F-S1"),
			("Example Show S00E01", "none"),
			("Example Show S02E01", "F-R7"),
			("Example Show S02E02", "F-R7"),
		]
	);
	assert_eq!(answer["matched"], 5);
	let uncovered = &answer["items"][3];
	assert_eq!(uncovered["key"], Value::Null);
	assert_eq!(uncovered["state"], "unmonitored");
	assert!(
		uncovered["why"]
			.as_str()
			.is_some_and(|why| why.contains("nobody monitors its season")),
		"{uncovered}"
	);
	assert_eq!(a_file["items"][0]["hasFile"], true);
	assert!(
		a_file["items"][0]["why"]
			.as_str()
			.is_some_and(|why| why.starts_with("It has a file"))
	);
	assert_eq!(not_out["items"][0]["state"], "not_due");
	assert!(
		not_out["items"][0]["why"]
			.as_str()
			.is_some_and(|why| why.contains("not due yet")),
		"{not_out}"
	);
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn a_movie_is_explained_by_title_or_by_key() -> TestResult {
	let rig = Rig::start("movie").await?;

	let (_, by_title) = rig
		.get("/api/v1/healer/explain?type=movie&q=EXAMPLE")
		.await?;
	let (_, by_key) = rig.get("/api/v1/healer/explain?key=movie%3A1").await?;
	let (_, by_id) = rig.get("/api/v1/healer/explain?movie=1&app=radarr").await?;

	for answer in [&by_title, &by_key, &by_id] {
		assert_eq!(answer["matched"], 1, "{answer}");
		assert_eq!(answer["items"][0]["title"], "Example Movie (2020)");
		assert_eq!(answer["items"][0]["cause"], "F-X0");
		assert_eq!(answer["items"][0]["kind"], "movie");
	}
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn explain_turns_down_a_query_that_names_nothing() -> TestResult {
	let rig = Rig::start("refused").await?;

	for path in [
		"/api/v1/healer/explain",
		"/api/v1/healer/explain?season=1",
		"/api/v1/healer/explain?key=show:1",
		"/api/v1/healer/explain?series=abc",
		"/api/v1/healer/explain?q=x&type=show",
	] {
		let (status, answer) = rig.get(path).await?;
		assert_eq!(status, 400, "{path}: {answer}");
		assert_eq!(answer["error"], "bad_query");
	}
	let (_, season_alone) = rig.get("/api/v1/healer/explain?season=1").await?;
	assert!(
		season_alone["message"]
			.as_str()
			.is_some_and(|text| text.contains("need a `series`")),
		"{season_alone}"
	);
	let (status, nothing) = rig.get("/api/v1/healer/explain?q=no+such+show").await?;
	assert_eq!(status, 200);
	assert_eq!(nothing["matched"], 0);
	assert!(
		nothing["message"]
			.as_str()
			.is_some_and(|text| text.starts_with("Nothing matches"))
	);
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn completeness_counts_agree_with_a_hand_count() -> TestResult {
	let rig = Rig::start("completeness").await?;

	let (status, report) = rig.get("/api/v1/healer/completeness?q=example").await?;
	let (_, summary) = rig.get("/api/v1/healer/completeness").await?;
	let (_, incomplete) = rig.get("/api/v1/healer/completeness?incomplete=1").await?;

	assert_eq!(status, 200);
	assert_eq!(report["detailed"], true);
	let [show] = report["shows"].as_array().map_or(&[][..], Vec::as_slice) else {
		return Err(format!("one show: {report}").into());
	};
	assert_eq!(show["title"], "Example Show");
	assert_eq!(show["complete"], false);
	// Seasons 1 to 3; 0 is listed and not held against the show
	assert_eq!(
		show["totals"],
		json!({
			"seasons": 3,
			"seasonsUnmonitored": 1,
			"episodes": 7,
			"aired": 6,
			"files": 1,
			"missing": 2,
			"notCovered": 2,
			"absent": 4,
		})
	);
	assert_eq!(
		show["verdict"],
		"Not complete: 4 aired episodes have no file, 2 of them in 1 season nobody monitors."
	);
	let seasons: Vec<(i64, &str, i64, usize)> = show["seasons"]
		.as_array()
		.into_iter()
		.flatten()
		.map(|season| {
			(
				season["number"].as_i64().unwrap_or(-1),
				season["status"].as_str().unwrap_or_default(),
				season["absent"].as_i64().unwrap_or(-1),
				season["gaps"].as_array().map_or(0, Vec::len),
			)
		})
		.collect();
	assert_eq!(
		seasons,
		[
			(0, "unmonitored", 1, 1),
			(1, "missing", 2, 2),
			(2, "not_covered", 2, 2),
			(3, "not_due", 0, 0),
		]
	);
	assert_eq!(show["seasons"][2]["gaps"][0]["cause"], "F-R7");
	assert_eq!(show["seasons"][1]["gaps"][0]["cause"], "F-S1");
	assert_eq!(show["seasons"][1]["gaps"][0]["key"], "episode:1:102");

	assert_eq!(summary["detailed"], false);
	assert_eq!(summary["shows"].as_array().map(Vec::len), Some(2));
	assert_eq!(summary["showsComplete"], 1);
	assert_eq!(summary["shows"][0]["title"], "Complete Show");
	assert_eq!(summary["shows"][0]["complete"], true);
	assert_eq!(
		summary["shows"][0]["verdict"],
		"Complete: all 2 aired episodes in 1 season have a file."
	);
	assert_eq!(summary["shows"][1]["seasons"][1]["gaps"], json!([]));
	assert_eq!(summary["totals"]["absent"], 4);
	assert_eq!(incomplete["shows"].as_array().map(Vec::len), Some(1));
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn no_answer_echoes_a_credential_an_app_wrote_or_a_query_asked() -> TestResult {
	let rig = Rig::start("scrubbed").await?;
	let now = octarr_core::db::unix_ms();
	rig.db
		.write(move |tx| {
			tx.execute(
				"INSERT INTO healer_series (app, id, item_series, title, monitored, tvdb_id, path,
					runtime_minutes, quality_profile_id)
				VALUES ('sonarr', 3, 3, ?1, 1, 0, ?2, 40, 1)",
				params![
					format!("Leaky {ELSEWHERE} Show"),
					format!("{PRIVATE_PATH}/leaky")
				],
			)?;
			tx.execute(
				"INSERT INTO healer_episodes (app, id, series_id, season, number, title, air_date,
					monitored, has_file, file_id, last_search_at)
				VALUES ('sonarr', 3001, 3, 1, 1, ?1, ?2, 1, 0, 0, NULL)",
				params![format!("Pilot {KEY}"), now - 86_400_000],
			)?;
			Ok::<_, DbError>(())
		})
		.await?;

	// Each answer is checked by `get`: none may hold either credential
	let (_, report) = rig.get("/api/v1/healer/completeness?q=leaky").await?;
	let (_, summary) = rig.get("/api/v1/healer/completeness").await?;
	let (_, explained) = rig.get("/api/v1/healer/explain?series=3").await?;
	let (_, by_title) = rig.get("/api/v1/healer/explain?q=leaky").await?;
	let (asked, echoed) = rig
		.get(&format!("/api/v1/healer/explain?q={ELSEWHERE_QUERY}"))
		.await?;
	let (_, echoed_report) = rig
		.get(&format!("/api/v1/healer/completeness?q={ELSEWHERE_QUERY}"))
		.await?;

	assert_eq!(report["shows"][0]["title"], "Leaky [redacted] Show");
	assert_eq!(
		report["shows"][0]["seasons"][0]["gaps"][0]["title"],
		"Pilot [redacted]"
	);
	assert!(
		summary["shows"]
			.as_array()
			.into_iter()
			.flatten()
			.any(|show| show["title"] == "Leaky [redacted] Show"),
		"{summary}"
	);
	assert_eq!(
		explained["items"][0]["title"],
		"Leaky [redacted] Show S01E01"
	);
	assert_eq!(by_title["matched"], 1);
	assert_eq!(asked, 200);
	assert_eq!(echoed["query"]["q"], "[redacted]");
	// The title holds the credential, so a search for it finds the show, and shows it scrubbed
	assert_eq!(echoed_report["query"]["q"], "[redacted]");
	assert_eq!(echoed_report["shows"][0]["title"], "Leaky [redacted] Show");
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn the_incidents_and_the_shows_come_a_page_at_a_time() -> TestResult {
	let rig = Rig::start("pages").await?;
	let mut later = incident();
	later.key = IncidentKey::Season {
		series: 1,
		season: 2,
		cause: Cause::SearchOverdue,
	};
	let later_key = later.key.to_string();
	let body = serde_json::to_string(&later)?;
	let since = later.since.as_unix_seconds() * 1000 + 1000;
	rig.db
		.write(move |tx| store_incident(tx, &later_key, "{}", since, &body))
		.await?;

	let (_, first) = rig
		.get("/api/v1/healer/incidents?status=all&limit=1")
		.await?;
	let cursor = first["nextCursor"].as_str().unwrap_or_default().to_owned();
	let (_, second) = rig
		.get(&format!(
			"/api/v1/healer/incidents?status=all&limit=1&after={cursor}"
		))
		.await?;
	let (_, shows) = rig.get("/api/v1/healer/completeness?limit=1").await?;
	let show_cursor = shows["nextCursor"].as_str().unwrap_or_default().to_owned();
	let (_, more_shows) = rig
		.get(&format!(
			"/api/v1/healer/completeness?limit=1&after={show_cursor}"
		))
		.await?;
	let (_, every) = rig.get("/api/v1/healer/incidents?status=all").await?;
	let refusals = [
		rig.get("/api/v1/healer/incidents?limit=0").await?.0,
		rig.get("/api/v1/healer/incidents?limit=501").await?.0,
		rig.get("/api/v1/healer/incidents?after=nowhere").await?.0,
		rig.get("/api/v1/healer/completeness?limit=many").await?.0,
		rig.get("/api/v1/healer/completeness?after=99").await?.0,
		rig.get("/api/v1/healer/completeness?after=sonarr:2")
			.await?
			.0,
		rig.get("/api/v1/healer/incidents?limit=").await?.0,
		rig.get("/api/v1/healer/incidents?after=%20").await?.0,
		rig.get("/api/v1/healer/completeness?limit=").await?.0,
		rig.get("/api/v1/healer/completeness?after=%20").await?.0,
	];

	assert_eq!(first["incidents"].as_array().map(Vec::len), Some(1));
	assert_eq!(first["incidents"][0]["key"], "season:1:1:F-S1");
	assert_eq!((&first["matched"], &first["total"]), (&json!(2), &json!(2)));
	// A cursor is two numbers: where the page starts in time, and the id of its last incident
	assert_eq!(
		cursor,
		format!(
			"{}:{}",
			first["incidents"][0]["since"], first["incidents"][0]["id"]
		)
	);
	assert_eq!(first["filters"]["limit"], 1);
	assert_eq!(second["incidents"].as_array().map(Vec::len), Some(1));
	assert_eq!(second["incidents"][0]["key"], "season:1:2:F-S1");
	assert_eq!(second["nextCursor"], Value::Null);
	assert_eq!(every["nextCursor"], Value::Null);
	assert_eq!(every["filters"]["limit"], 100);
	assert_eq!(every["incidents"].as_array().map(Vec::len), Some(2));

	assert_eq!(shows["shows"].as_array().map(Vec::len), Some(1));
	assert_eq!(shows["shows"][0]["title"], "Complete Show");
	// A cursor is the number the items of the show are keyed by, and holds no name of an app
	assert_eq!(show_cursor, "2");
	assert_eq!(shows["matched"], 2);
	assert_eq!(more_shows["shows"].as_array().map(Vec::len), Some(1));
	assert_eq!(more_shows["shows"][0]["title"], "Example Show");
	assert_eq!(more_shows["nextCursor"], Value::Null);
	// The totals count every show that matches, on every page
	assert_eq!(shows["totals"], more_shows["totals"]);
	assert_eq!(shows["totals"]["absent"], 4);
	assert_eq!(refusals, [400; 10]);
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn an_episode_that_aired_since_the_last_pass_counts_as_not_covered_now() -> TestResult {
	let rig = Rig::start("aired-since").await?;
	let now = octarr_core::db::unix_ms();
	// The last pass ran before the episode of the unmonitored fourth season aired, so its season
	// row counts nothing aired and nothing not covered
	rig.db
		.write(move |tx| {
			tx.execute(
				"INSERT INTO healer_seasons (app, series_id, number, monitored, episodes, aired,
					present, missing, queued, not_covered, not_due, overdue)
				VALUES ('sonarr', 1, 4, 0, 1, 0, 0, 0, 0, 0, 0, 0)",
				[],
			)?;
			tx.execute(
				"INSERT INTO healer_episodes (app, id, series_id, season, number, title, air_date,
					monitored, has_file, file_id, last_search_at)
				VALUES ('sonarr', 4001, 1, 4, 1, 'Episode 1', ?1, 0, 0, 0, NULL)",
				[now - 2 * 60 * 60_000],
			)?;
			Ok::<_, DbError>(())
		})
		.await?;

	let (status, report) = rig.get("/api/v1/healer/completeness?series=1").await?;

	assert_eq!(status, 200);
	let show = &report["shows"][0];
	let fourth = show["seasons"]
		.as_array()
		.into_iter()
		.flatten()
		.find(|season| season["number"] == 4)
		.cloned()
		.unwrap_or_default();
	assert_eq!(fourth["aired"], 1, "{fourth}");
	assert_eq!(fourth["absent"], 1);
	assert_eq!(fourth["notCovered"], 1);
	assert_eq!(fourth["status"], "not_covered");
	assert_eq!(fourth["gaps"].as_array().map(Vec::len), Some(1));
	assert_eq!(fourth["gaps"][0]["cause"], "F-R7");
	// The second season's two and the fourth's one
	assert_eq!(show["totals"]["notCovered"], 3);
	assert_eq!(show["totals"]["absent"], 5);
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn an_incident_resolved_in_its_row_alone_says_it_resolved() -> TestResult {
	let rig = Rig::start("resolved").await?;
	let path = "/api/v1/healer/incidents/season:1:1:F-S1";
	let (_, seen) = rig.get(path).await?;
	let resolved_at = AIRED + 2 * 86_400_000;
	// As a full pass that no longer finds an incident resolves it: the row, and not the body
	rig.db
		.write(move |tx| {
			tx.execute(
				"UPDATE healer_incidents SET resolved_at = ?2, state = 'resolved' WHERE key = ?1",
				params!["season:1:1:F-S1", resolved_at],
			)?;
			Ok::<_, DbError>(())
		})
		.await?;

	let (status, resolved) = rig.get(path).await?;

	let text = |detail: &Value| {
		detail["explanation"]
			.as_str()
			.unwrap_or_default()
			.to_owned()
	};
	assert!(text(&seen).contains("It was last seen at"), "{seen}");
	assert_eq!(status, 200);
	assert_eq!(resolved["summary"]["state"], "resolved");
	assert_eq!(resolved["summary"]["resolvedAt"], resolved_at);
	assert!(
		text(&resolved).contains("It resolved at 2020-01-28 00:53 UTC"),
		"{resolved}"
	);
	assert!(!text(&resolved).contains("last seen"), "{resolved}");
	rig.db.close().await?;
	Ok(())
}

/// A torrent's hash is a long run of hex, which the scrubber takes for a key: an incident about a
/// download is named in links and cursors by its id, which holds nothing of it.
#[tokio::test]
async fn a_download_incident_is_linked_and_paged_by_its_id() -> TestResult {
	let rig = Rig::start("download").await?;
	let hash = "0123456789abcdef0123456789abcdef01234567";
	let mut download = incident();
	download.key = IncidentKey::Download {
		id: hash.to_owned(),
		cause: Cause::StalledTransfer,
	};
	download.cause = Cause::StalledTransfer;
	let key = download.key.to_string();
	let body = serde_json::to_string(&download)?;
	// First seen before the season's incident, so it is the first page
	let since = AIRED - 1000;
	rig.db
		.write(move |tx| store_incident(tx, &key, "{}", since, &body))
		.await?;

	let (_, first) = rig
		.get("/api/v1/healer/incidents?status=all&limit=1")
		.await?;
	let id = first["incidents"][0]["id"].as_i64().unwrap_or_default();
	let cursor = first["nextCursor"].as_str().unwrap_or_default().to_owned();
	let (status, detail) = rig.get(&format!("/api/v1/healer/incidents/{id}")).await?;
	let (_, second) = rig
		.get(&format!(
			"/api/v1/healer/incidents?status=all&limit=1&after={cursor}"
		))
		.await?;
	let second_id = second["incidents"][0]["id"].as_i64().unwrap_or_default();
	let (second_status, _) = rig
		.get(&format!("/api/v1/healer/incidents/{second_id}"))
		.await?;
	let (_, explained) = rig.get("/api/v1/healer/explain?key=episode:1:102").await?;
	let linked = explained["items"][0]["incident"]["id"]
		.as_i64()
		.unwrap_or_default();
	let (linked_status, linked_detail) = rig
		.get(&format!("/api/v1/healer/incidents/{linked}"))
		.await?;
	let (by_key, _) = rig.get("/api/v1/healer/incidents/season:1:1:F-S1").await?;

	assert_eq!(first["incidents"][0]["cause"], "F-Q1", "{first}");
	assert!(!first.to_string().contains(hash), "{first}");
	assert_eq!((status, &detail["summary"]["id"]), (200, &json!(id)));
	assert_eq!(detail["summary"]["cause"], "F-Q1");
	assert!(
		!cursor.contains("redacted") && !cursor.is_empty(),
		"{cursor}"
	);
	assert_eq!(second["incidents"][0]["key"], "season:1:1:F-S1");
	assert_eq!(second["nextCursor"], Value::Null);
	assert_ne!(second_id, id);
	assert_eq!(second_status, 200);
	assert_eq!(
		(linked_status, &linked_detail["summary"]["key"]),
		(200, &json!("season:1:1:F-S1"))
	);
	assert_eq!(linked, second_id);
	assert_eq!(by_key, 200);
	rig.db.close().await?;
	Ok(())
}

/// The episodes are counted and their gaps listed from one read: a pass that writes a file while
/// the report is read never leaves an episode counted as aired with no file and missing from the
/// gaps, or listed in them and not counted.
#[tokio::test]
async fn the_counts_and_the_gaps_come_from_one_read_while_a_pass_writes() -> TestResult {
	let rig = Rig::start("snapshot").await?;
	let pass_db = rig.db.clone();
	let pass = tokio::spawn(async move {
		for round in 0..200_i64 {
			pass_db
				.write(move |tx| {
					tx.execute(
						"UPDATE healer_episodes SET has_file = ?1 WHERE app = 'sonarr' AND series_id = 1
							AND season IN (1, 2)",
						[round % 2],
					)?;
					Ok::<_, DbError>(())
				})
				.await?;
			tokio::task::yield_now().await;
		}
		Ok::<_, DbError>(())
	});

	let mut reports = 0;
	while !pass.is_finished() || reports == 0 {
		let (status, report) = rig.get("/api/v1/healer/completeness?series=1").await?;
		assert_eq!(status, 200);
		for season in report["shows"][0]["seasons"]
			.as_array()
			.into_iter()
			.flatten()
		{
			let gaps = season["gaps"].as_array().map_or(0, Vec::len);
			assert_eq!(
				season["absent"].as_u64(),
				u64::try_from(gaps).ok(),
				"{season}"
			);
		}
		reports += 1;
	}
	pass.await??;
	assert!(reports > 0);
	rig.db.close().await?;
	Ok(())
}

/// An app's name is the owner's text, and may be another app's login: a cursor names a show by a
/// number alone, and the engine echoes the cursor it took as that number.
#[tokio::test]
async fn a_page_of_shows_is_named_by_a_number_and_never_by_its_app() -> TestResult {
	// The Sonarr is named `sonarr`, and here that is also another app's login
	let rig = Rig::hiding("named", &["sonarr"]).await?;

	let (_, first) = rig.get("/api/v1/healer/completeness?limit=1").await?;
	let cursor = first["nextCursor"].as_str().unwrap_or_default().to_owned();
	let (status, second) = rig
		.get(&format!(
			"/api/v1/healer/completeness?limit=1&after={cursor}"
		))
		.await?;

	assert!(cursor.parse::<i64>().is_ok(), "{cursor}");
	assert_eq!(status, 200);
	assert_eq!(second["query"]["after"], json!(cursor));
	assert_eq!(second["shows"][0]["title"], "Example Show");
	for answer in [&first, &second] {
		let text = answer.to_string();
		assert!(!text.contains("sonarr"), "{text}");
		assert_eq!(answer["shows"][0]["app"], "[redacted]");
	}
	rig.db.close().await?;
	Ok(())
}

/// A pruned incident's id is never given again: a link kept from it names no later incident.
#[tokio::test]
async fn an_incident_id_is_never_given_twice() -> TestResult {
	let rig = Rig::start("ids").await?;
	let ids = |db: Database| async move {
		db.read(|connection| {
			let mut statement =
				connection.prepare("SELECT id FROM healer_incidents ORDER BY id")?;
			let ids = statement
				.query_map([], |row| row.get::<_, i64>(0))?
				.collect::<Result<Vec<_>, _>>()?;
			Ok::<_, DbError>(ids)
		})
		.await
	};
	let mut later = incident();
	later.key = IncidentKey::Season {
		series: 1,
		season: 2,
		cause: Cause::SearchOverdue,
	};
	let body = serde_json::to_string(&later)?;
	let since = AIRED;
	let second_body = body.clone();
	rig.db
		.write(move |tx| store_incident(tx, "season:1:2:F-S1", "{}", since, &body))
		.await?;
	let before = ids(rig.db.clone()).await?;
	let highest = before.last().copied().unwrap_or_default();

	// Pruned as the store prunes a resolved incident past its time, then a new one opens
	rig.db
		.write(move |tx| {
			tx.execute("DELETE FROM healer_incidents WHERE id = ?1", [highest])?;
			store_incident(tx, "season:1:3:F-S1", "{}", since, &second_body)
		})
		.await?;
	let after = ids(rig.db.clone()).await?;
	let (status, _) = rig
		.get(&format!("/api/v1/healer/incidents/{highest}"))
		.await?;

	assert_eq!(before.len(), 2);
	assert_eq!(after.len(), 2);
	assert!(after.iter().all(|id| *id != highest), "{after:?}");
	assert!(after.last().is_some_and(|id| *id > highest), "{after:?}");
	assert_eq!(status, 404);
	rig.db.close().await?;
	Ok(())
}

/// A cursor is the engine's own number: a credential that is a number too leaves it as it is.
#[tokio::test]
async fn a_cursor_survives_a_credential_that_is_a_number() -> TestResult {
	let rig = Rig::hiding("numeric", &["2"]).await?;

	let (_, first) = rig.get("/api/v1/healer/completeness?limit=1").await?;
	let (status, second) = rig
		.get("/api/v1/healer/completeness?limit=1&after=2")
		.await?;
	let (_, incidents) = rig
		.get("/api/v1/healer/incidents?status=all&limit=1")
		.await?;

	assert_eq!(first["nextCursor"], "2", "{first}");
	assert_eq!(status, 200, "{second}");
	assert_eq!(second["query"]["after"], "2");
	assert_eq!(second["shows"][0]["title"], "Example Show");
	// Text that holds the number is scrubbed all the same
	assert_eq!(
		first["shows"][0]["verdict"],
		json!("Complete: all [redacted] aired episodes in 1 season have a file.")
	);
	assert_eq!(incidents["nextCursor"], Value::Null);
	rig.db.close().await?;
	Ok(())
}
