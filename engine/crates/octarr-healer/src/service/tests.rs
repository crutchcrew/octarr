//! The healer against the head it plugs into, and a mock Sonarr.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::{Body, to_bytes};
use axum::http::Request;
use octarr_core::apps::Apps;
use octarr_core::db::{Database, DbOptions};
use octarr_core::jobs::JobContext;
use octarr_core::metrics::Registry;
use octarr_core::service::{Head, Registrar, Services, SummaryOutcome, SummaryThreads};
use octarr_mocks::sonarr::{self as mock, MockSonarr, SonarrState};
use octarr_tentacles::http::{Connector, Secret};
use octarr_tentacles::sonarr::{Options, Sonarr};
use serde_json::{Value, json};
use tower::ServiceExt as _;

use super::*;

mod content;
mod migrations;
mod outcomes;
mod replay;
mod transfers;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const KEY: &str = "healer-test-key";

/// A directory of the test's own, removed at the end.
struct Scratch(PathBuf);

impl Scratch {
	fn new(name: &str) -> std::io::Result<Self> {
		let stamp = SystemTime::now()
			.duration_since(SystemTime::UNIX_EPOCH)
			.unwrap_or_default()
			.as_nanos();
		let path = std::env::temp_dir().join(format!(
			"octarr-healer-{}-{name}-{stamp}",
			std::process::id()
		));
		std::fs::create_dir_all(&path)?;
		Ok(Self(path))
	}
}

impl Drop for Scratch {
	fn drop(&mut self) {
		let _ = std::fs::remove_dir_all(&self.0);
	}
}

/// The healer, mounted on a database of its own, and a mock Sonarr.
struct Rig {
	_dir: Scratch,
	db: Database,
	registry: Registry,
	services: Services,
	jobs: Vec<Job>,
	router: Router,
	sonarr: MockSonarr,
}

impl Rig {
	async fn start(name: &str) -> Result<Self, Box<dyn std::error::Error>> {
		let dir = Scratch::new(name)?;
		let db = Database::open(dir.0.join("octarr.db"), DbOptions::default()).await?;
		let mut registrar = Registrar::new();
		registrar.register(Healer::default())?;
		db.migrate(&registrar.migrations()).await?;
		let registry = Registry::new();
		let (services, jobs) = registrar.mount(&Head {
			db: db.clone(),
			registry: registry.clone(),
			summaries: SummaryThreads::Caller,
		})?;
		let router = services.router();

		Ok(Self {
			_dir: dir,
			db,
			registry,
			services,
			jobs,
			router,
			sonarr: mock::start(SonarrState::example(KEY)).await?,
		})
	}

	fn with_sonarr(&self) -> Result<(), Box<dyn std::error::Error>> {
		let connector = Connector::new()?;
		let settings = Sonarr::settings(&self.sonarr.url(), Secret::new(KEY))?;
		let sonarr = Sonarr::new(&connector, "sonarr", settings, Options::default());

		self.services.apply(
			&Apps::new().with("sonarr", Arc::new(sonarr)),
			&BTreeSet::new(),
		);
		Ok(())
	}

	async fn get(&self, path: &str) -> Result<(u16, Value), Box<dyn std::error::Error>> {
		let response = self
			.router
			.clone()
			.oneshot(Request::get(path).body(Body::empty())?)
			.await?;
		let status = response.status().as_u16();
		let body = to_bytes(response.into_body(), 1 << 20).await?;

		Ok((status, serde_json::from_slice(&body)?))
	}
}

#[tokio::test]
async fn it_is_off_without_a_sonarr_or_a_radarr() -> TestResult {
	let rig = Rig::start("off").await?;
	rig.services.apply(&Apps::new(), &BTreeSet::new());

	let (status, body) = rig.get("/api/v1/healer/status").await?;

	assert_eq!(status, 404);
	assert_eq!(body["error"], "service_off");
	assert_eq!(body["off"]["missing"], json!([["radarr", "sonarr"]]));
	assert_eq!(rig.services.navigation().len(), 0);
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn the_heartbeat_shows_in_the_status_and_the_metric() -> TestResult {
	let rig = Rig::start("beat").await?;
	rig.with_sonarr()?;

	let before = rig.get("/api/v1/healer/status").await?;
	for job in &rig.jobs {
		job.run_now(JobContext::detached()).await?;
	}
	let (status, body) = rig.get("/api/v1/healer/status").await?;

	assert_eq!(before.1["beats"], 0);
	assert_eq!(before.1["lastBeatAt"], Value::Null);
	assert_eq!(status, 200);
	assert_eq!(body["beats"], 1);
	assert!(body["lastBeatAt"].as_i64().is_some_and(|at| at > 0));
	assert_eq!(
		body["apps"],
		json!([{ "kind": "sonarr", "name": "sonarr" }])
	);
	assert!(
		rig.registry
			.render()
			.contains("octarr_healer_heartbeats_total 1\n")
	);
	assert_eq!(
		rig.services
			.navigation()
			.iter()
			.map(|entry| entry.path.as_str())
			.collect::<Vec<_>>(),
		["/healer/"]
	);
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn the_summary_counts_what_sonarr_holds_and_sends_no_write() -> TestResult {
	let rig = Rig::start("summary").await?;
	rig.with_sonarr()?;

	let summaries = rig
		.services
		.summaries(tokio::time::Instant::now() + Duration::from_secs(10))
		.await;

	let [summary] = summaries.as_slice() else {
		return Err("one summary".into());
	};
	let SummaryOutcome::On { summary } = &summary.outcome else {
		return Err(format!("{:?}", summary.outcome).into());
	};
	assert_eq!(summary.headline, "Watching 2 series and 0 movies");
	assert_eq!(rig.sonarr.writes().len(), 0);
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn a_sonarr_that_does_not_answer_asks_for_attention() -> TestResult {
	let rig = Rig::start("silent").await?;
	rig.with_sonarr()?;
	rig.sonarr
		.inject("/api/v3/series", octarr_mocks::Fault::ServerError(500));

	let summaries = rig
		.services
		.summaries(tokio::time::Instant::now() + Duration::from_secs(10))
		.await;

	let Some(SummaryOutcome::On { summary }) = summaries.first().map(|one| &one.outcome) else {
		return Err("an answer".into());
	};
	assert_eq!(summary.status, SummaryStatus::Attention);
	assert_eq!(summary.headline, "No answer from sonarr");
	rig.db.close().await?;
	Ok(())
}

#[cfg(debug_assertions)]
#[tokio::test]
async fn the_test_route_panics_for_this_request_alone() -> TestResult {
	let rig = Rig::start("panic").await?;
	rig.with_sonarr()?;

	let (panicked, body) = rig.get("/api/v1/healer/panic").await?;
	let (after, _) = rig.get("/api/v1/healer/status").await?;

	assert_eq!(panicked, 500);
	assert_eq!(body["error"], "service_failed");
	assert_eq!(after, 200);
	rig.db.close().await?;
	Ok(())
}

#[test]
fn homes_headline_names_whatever_asks_for_attention() {
	let watching = "Watching 2 series and 1 movies";

	let said = [
		headline(0, 0, true, watching),
		headline(0, 0, false, watching),
		headline(0, 1, true, watching),
		headline(0, 3, false, watching),
		headline(2, 3, true, watching),
	];

	assert_eq!(
		said,
		[
			"Watching 2 series and 1 movies. Nothing needs attention.",
			"Watching 2 series and 1 movies. An app did not answer the last check.",
			"1 item has waited too long. Watching 2 series and 1 movies.",
			"3 items have waited too long. Watching 2 series and 1 movies.",
			"2 problems need attention. Watching 2 series and 1 movies.",
		]
	);
}
