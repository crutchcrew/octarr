//! The downloads service against the head it plugs into, and a mock qBittorrent.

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
use octarr_mocks::qbittorrent::{self as mock, MockQBittorrent, QBittorrentState};
use octarr_tentacles::http::{Connector, Secret};
use octarr_tentacles::qbittorrent::{Options, QBittorrent};
use serde_json::{Value, json};
use tower::ServiceExt as _;

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const KEY: &str = "downloads-test-key";

/// A directory of the test's own, removed at the end.
struct Scratch(PathBuf);

impl Scratch {
	fn new(name: &str) -> std::io::Result<Self> {
		let stamp = SystemTime::now()
			.duration_since(SystemTime::UNIX_EPOCH)
			.unwrap_or_default()
			.as_nanos();
		let path = std::env::temp_dir().join(format!(
			"octarr-downloads-{}-{name}-{stamp}",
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

/// The service, mounted on a database of its own, and a mock qBittorrent.
struct Rig {
	_dir: Scratch,
	db: Database,
	registry: Registry,
	services: Services,
	jobs: Vec<Job>,
	router: Router,
	client: MockQBittorrent,
}

impl Rig {
	async fn start(name: &str) -> Result<Self, Box<dyn std::error::Error>> {
		let dir = Scratch::new(name)?;
		let db = Database::open(dir.0.join("octarr.db"), DbOptions::default()).await?;
		let mut registrar = Registrar::new();
		registrar.register(Downloads)?;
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
			client: mock::start(QBittorrentState::example(KEY)).await?,
		})
	}

	fn with_client(&self) -> Result<(), Box<dyn std::error::Error>> {
		let connector = Connector::new()?;
		let settings = QBittorrent::settings(&self.client.url(), Secret::new(KEY))?;
		let client = QBittorrent::new(&connector, "torrents", settings, Options::default());

		self.services.apply(
			&Apps::new().with("torrents", Arc::new(client)),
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
async fn it_is_off_without_a_download_client() -> TestResult {
	let rig = Rig::start("off").await?;
	rig.services.apply(&Apps::new(), &BTreeSet::new());

	let (status, body) = rig.get("/api/v1/downloads/status").await?;

	assert_eq!(status, 404);
	assert_eq!(body["error"], "service_off");
	assert_eq!(
		body["off"]["missing"],
		json!([["qbittorrent", "transmission"]])
	);
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn the_heartbeat_shows_in_the_status_and_the_metric() -> TestResult {
	let rig = Rig::start("beat").await?;
	rig.with_client()?;

	for job in &rig.jobs {
		job.run_now(JobContext::detached()).await?;
	}
	let (status, body) = rig.get("/api/v1/downloads/status").await?;

	assert_eq!(status, 200);
	assert_eq!(body["beats"], 1);
	assert_eq!(
		body["clients"],
		json!([{ "kind": "qbittorrent", "name": "torrents" }])
	);
	assert!(
		rig.registry
			.render()
			.contains("octarr_downloads_heartbeats_total 1\n")
	);
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn the_summary_counts_the_transfers_and_sends_no_write() -> TestResult {
	let rig = Rig::start("summary").await?;
	rig.with_client()?;

	let summaries = rig
		.services
		.summaries(tokio::time::Instant::now() + Duration::from_secs(10))
		.await;

	let Some(SummaryOutcome::On { summary }) = summaries.first().map(|one| &one.outcome) else {
		return Err(format!("{summaries:?}").into());
	};
	// The example has a transfer in every state, some of them in trouble
	assert_eq!(summary.status, SummaryStatus::Attention);
	assert!(
		summary.headline.ends_with(" of 18 transfers need a look"),
		"{}",
		summary.headline
	);
	assert_eq!(rig.client.writes().len(), 0);
	rig.db.close().await?;
	Ok(())
}
