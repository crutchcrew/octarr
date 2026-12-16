//! The healer and Downloads side by side, as the engine mounts them: a single episode that a
//! season pack later replaced in the library is reported as reclaimable space, naming the pack,
//! and the Downloads list carries the healer's verdict on it without reading the healer's tables.
//! Files on disk are real and hardlinked as an arr imports them; every name is invented.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::Router;
use axum::body::{Body, to_bytes};
use http::Request;
use octarr_core::apps::Apps;
use octarr_core::db::{Database, DbOptions};
use octarr_core::jobs::{Job, JobContext};
use octarr_core::metrics::Registry;
use octarr_core::service::{Head, Registrar, SummaryThreads};
use octarr_healer::playbooks::followup::settings::{LocalFolder, OutcomeSettings};
use octarr_healer::settings::{PathMap, Settings};
use octarr_mocks::qbittorrent::{self as mock_qbittorrent, File, QBittorrentState, Torrent};
use octarr_mocks::sonarr::{self as mock_sonarr, SonarrState};
use octarr_tentacles::http::{Connector, Secret};
use octarr_tentacles::qbittorrent::{self, QBittorrent};
use octarr_tentacles::sonarr::{self, Sonarr};
use serde_json::{Value, json};
use tower::ServiceExt as _;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const KEY: &str = "outcomes-test-key";
const PACK: &str = "Lantern.Bay.S01.1080p.WEB";
const SINGLE: &str = "Lantern.Bay.S01E02.720p.WEB";

/// A directory of the test's own, removed at the end.
struct Scratch(PathBuf);

impl Scratch {
	fn new(name: &str) -> std::io::Result<Self> {
		let stamp = SystemTime::now()
			.duration_since(SystemTime::UNIX_EPOCH)
			.unwrap_or_default()
			.as_nanos();
		let path = std::env::temp_dir().join(format!(
			"octarr-outcomes-{}-{name}-{stamp}",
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

fn write(path: &Path, bytes: usize) -> std::io::Result<()> {
	if let Some(parent) = path.parent() {
		std::fs::create_dir_all(parent)?;
	}
	std::fs::write(path, vec![7_u8; bytes])
}

fn episode_name(number: i64) -> String {
	format!("Lantern.Bay.S01E{number:02}.1080p.WEB.mkv")
}

/// A finished torrent of `files`, each `(name, size)`, saved under `/downloads`, finished ten
/// days ago.
fn finished(hash: &str, name: &str, files: &[(String, i64)]) -> Torrent {
	let mut torrent = Torrent::new(hash, name, "uploading");
	let ten_days_ago = SystemTime::now()
		.duration_since(SystemTime::UNIX_EPOCH)
		.unwrap_or_default()
		.as_secs()
		.saturating_sub(10 * 24 * 60 * 60);
	torrent.completion_on = i64::try_from(ten_days_ago).unwrap_or_default();
	torrent.added_on = torrent.completion_on - 3600;
	"/downloads".clone_into(&mut torrent.save_path);
	torrent.files = files
		.iter()
		.map(|(name, size)| File {
			name: name.clone(),
			size: *size,
			progress: 1.0,
			priority: 1,
		})
		.collect();
	torrent.size = files.iter().map(|(_, size)| size).sum();
	torrent
}

async fn get(router: &Router, path: &str) -> Result<Value, Box<dyn std::error::Error>> {
	let response = router
		.clone()
		.oneshot(Request::get(path).body(Body::empty())?)
		.await?;
	let status = response.status();
	let body = to_bytes(response.into_body(), 16 << 20).await?;
	if !status.is_success() {
		return Err(format!(
			"{path} answered {status}: {}",
			String::from_utf8_lossy(&body)
		)
		.into());
	}

	Ok(serde_json::from_slice(&body)?)
}

async fn run(jobs: &[Job], name: &str) -> TestResult {
	jobs.iter()
		.find(|job| job.name() == name)
		.ok_or("no such job")?
		.run_now(JobContext::detached())
		.await?;
	Ok(())
}

/// The pack's files in the library as hardlinks, as an arr imports them, and the single
/// episode alone in the downloads.
fn lay_out(downloads: &Path, library: &Path, size: usize) -> std::io::Result<()> {
	for number in 1..=3 {
		let source = downloads.join(PACK).join(episode_name(number));
		write(&source, size)?;
		let imported = library
			.join("Lantern Bay/Season 01")
			.join(format!("Lantern Bay - S01E{number:02}.mkv"));
		if let Some(parent) = imported.parent() {
			std::fs::create_dir_all(parent)?;
		}
		std::fs::hard_link(&source, &imported)?;
	}
	write(
		&downloads.join(SINGLE).join(format!("{SINGLE}.mkv")),
		size * 2,
	)?;
	Ok(())
}

/// The series of three episodes, each file in the library.
fn arr(size: usize) -> SonarrState {
	let mut arr = SonarrState::new(KEY);
	let mut show = mock_sonarr::series(1, "Lantern Bay");
	show["path"] = json!("/tv/Lantern Bay");
	arr.series = vec![show];
	for number in 1..=3 {
		arr.episodes.push(mock_sonarr::episode(
			100 + number,
			1,
			1,
			number,
			Some(500 + number),
		));
		let mut file = mock_sonarr::episode_file(500 + number, 1, 1);
		file["path"] = json!(format!(
			"/tv/Lantern Bay/Season 01/Lantern Bay - S01E{number:02}.mkv"
		));
		file["size"] = json!(size);
		arr.episode_files.push(file);
	}
	arr
}

/// The download client: the pack and the single episode, both finished ten days ago. Gives the
/// two hashes too.
fn client(size: i64) -> (QBittorrentState, String, String) {
	let pack_hash = mock_qbittorrent::hash(0xa1);
	let single_hash = mock_qbittorrent::hash(0xb2);
	let mut client = QBittorrentState::new(KEY);
	client.add(finished(
		&pack_hash,
		PACK,
		&(1..=3)
			.map(|number| (format!("{PACK}/{}", episode_name(number)), size))
			.collect::<Vec<_>>(),
	));
	client.add(finished(
		&single_hash,
		SINGLE,
		&[(format!("{SINGLE}/{SINGLE}.mkv"), size * 2)],
	));
	(client, pack_hash, single_hash)
}

#[tokio::test]
async fn a_lone_episode_a_season_pack_took_over_is_superseded_and_shown_beside_its_transfer()
-> TestResult {
	let dir = Scratch::new("superseded")?;
	let downloads = dir.0.join("downloads");
	let library = dir.0.join("tv");
	let size = 4096_usize;
	lay_out(&downloads, &library, size)?;
	let arr = arr(size);
	let (client, pack_hash, single_hash) = client(i64::try_from(size)?);
	let arr = mock_sonarr::start(arr).await?;
	let client = mock_qbittorrent::start(client).await?;

	let db = Database::open(dir.0.join("octarr.db"), DbOptions::default()).await?;
	let healer = octarr_healer::Healer::with_outcomes(
		Settings {
			download_paths: vec![PathMap {
				client: "/downloads".to_owned(),
				local: downloads.clone(),
			}],
			..Settings::default()
		},
		OutcomeSettings {
			library_paths: vec![LocalFolder {
				arr: "/tv".to_owned(),
				local: library.clone(),
			}],
			..OutcomeSettings::default()
		},
	);
	let mut registrar = Registrar::new();
	registrar.register(healer)?;
	registrar.register(octarr_downloads::Downloads::default())?;
	db.migrate(&registrar.migrations()).await?;
	let (services, jobs) = registrar.mount(&Head {
		db: db.clone(),
		registry: Registry::new(),
		summaries: SummaryThreads::Caller,
	})?;
	let connector = Connector::new()?;
	services.apply(
		&Apps::new()
			.with(
				"sonarr",
				Arc::new(Sonarr::new(
					&connector,
					"sonarr",
					Sonarr::settings(&arr.url(), Secret::new(KEY))?,
					sonarr::Options {
						queue_ttl: Duration::ZERO,
						library_ttl: Duration::ZERO,
						..sonarr::Options::default()
					},
				)),
			)
			.with(
				"torrents",
				Arc::new(QBittorrent::new(
					&connector,
					"torrents",
					QBittorrent::settings(&client.url(), Secret::new(KEY))?,
					qbittorrent::Options {
						transfers_ttl: Duration::ZERO,
						..qbittorrent::Options::default()
					},
				)),
			),
		&BTreeSet::new(),
	);
	let router = services.router();

	run(&jobs, "reconcile").await?;
	run(&jobs, "outcomes").await?;
	let space = get(&router, "/api/v1/healer/space").await?;
	let listed = get(&router, "/api/v1/downloads/transfers?client=torrents").await?;

	let candidates = space["candidates"].as_array().ok_or("candidates")?;
	assert_eq!(candidates.len(), 1, "{space}");
	assert_eq!(candidates[0]["hash"], single_hash);
	assert_eq!(candidates[0]["reason"], "superseded");
	assert_eq!(candidates[0]["pack"], PACK);
	assert_eq!(space["reclaimableBytes"], size * 2);
	let shown = listed["verdicts"]
		.as_array()
		.and_then(|verdicts| verdicts.iter().find(|one| one["id"] == single_hash))
		.ok_or_else(|| format!("no verdict in {listed}"))?;
	assert_eq!(shown["verdict"], "superseded");
	assert_eq!(shown["by"], "healer");
	assert_eq!(shown["summary"], format!("Replaced by pack {PACK}."));
	// The pack is still needed by the library: never a candidate
	assert!(
		candidates
			.iter()
			.all(|candidate| candidate["hash"] != pack_hash)
	);
	// Nothing was removed: the space-remove playbook observes until the owner gives it a mode
	assert_eq!(client.writes().len(), 0);
	db.close().await?;
	Ok(())
}
