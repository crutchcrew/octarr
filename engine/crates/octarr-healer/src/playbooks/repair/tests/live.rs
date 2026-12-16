//! The live pipeline over mocks of the apps: what a removal is checked against is read from the
//! apps now, never from a copy kept.

use octarr_core::apps::Apps;
use octarr_mocks::Fault;
use octarr_mocks::qbittorrent::{self as qmock, QBittorrentState};
use octarr_mocks::radarr::{self as rmock, RadarrState};
use octarr_tentacles::download::DownloadClient as _;
use octarr_tentacles::http::{Connector, Secret};
use octarr_tentacles::paging::Walk;
use octarr_tentacles::qbittorrent::{self, QBittorrent};
use octarr_tentacles::radarr::{self, Radarr};

use super::*;
use crate::playbooks::repair::pipeline::Live;
use crate::playbooks::repair::world::PROTECTED;

const KEY: &str = "healer-live-key";
const FILMS: &str = "films";

fn far() -> octarr_tentacles::Instant {
	octarr_tentacles::Instant::now() + std::time::Duration::from_secs(30)
}

/// A qBittorrent and a Radarr over their mocks, each keeping what it reads as configured by
/// default, handed to the rig's stand; and the qBittorrent tentacle itself.
fn live(
	rig: &Rig,
	qbittorrent: &qmock::MockQBittorrent,
	radarr: &rmock::MockRadarr,
) -> Result<(Live, Arc<QBittorrent>), Box<dyn std::error::Error>> {
	live_with(rig, qbittorrent, radarr, radarr::Options::default())
}

/// As [`live`], with the Radarr tentacle's own options.
fn live_with(
	rig: &Rig,
	qbittorrent: &qmock::MockQBittorrent,
	radarr: &rmock::MockRadarr,
	options: radarr::Options,
) -> Result<(Live, Arc<QBittorrent>), Box<dyn std::error::Error>> {
	let connector = Connector::new()?;
	let client = Arc::new(QBittorrent::new(
		&connector,
		CLIENT,
		QBittorrent::settings(&qbittorrent.url(), Secret::new(KEY))?,
		qbittorrent::Options::default(),
	));
	let films = Arc::new(Radarr::new(
		&connector,
		FILMS,
		Radarr::settings(&radarr.url(), Secret::new(KEY))?,
		options,
	));
	let apps = Apps::new()
		.with(CLIENT, Arc::clone(&client))
		.with(FILMS, films);
	rig.services
		.apply(&apps, &std::collections::BTreeSet::new());

	Ok((Live::new(rig.context.clone()), client))
}

#[tokio::test]
async fn a_category_set_just_after_a_kept_read_is_what_a_removal_sees() -> TestResult {
	let rig = Rig::fresh("live-category", Fake::with(|_| {})).await?;
	let qbittorrent = qmock::start(QBittorrentState::example(KEY)).await?;
	let radarr = rmock::start(RadarrState::example(KEY)).await?;
	let (live, client) = live(&rig, &qbittorrent, &radarr)?;
	let hash = qmock::hash(9);
	// A read the client keeps for a moment, then the owner protects the torrent
	client.list(far()).await?;
	if let Some(torrent) = qbittorrent.state().torrent(&hash) {
		torrent.category = PROTECTED.to_owned();
	}

	let holders = live.holders(&hash).await?;
	let one = live.transfer(CLIENT, &hash).await?;

	assert_eq!(holders.len(), 1);
	assert_eq!(
		holders
			.first()
			.and_then(|(_, transfer)| transfer.category.clone()),
		Some(PROTECTED.to_owned())
	);
	assert_eq!(
		one.and_then(|transfer| transfer.category),
		Some(PROTECTED.to_owned())
	);
	Ok(())
}

#[tokio::test]
async fn a_radarr_row_knows_whether_its_movie_has_a_file() -> TestResult {
	let rig = Rig::fresh("live-radarr", Fake::with(|_| {})).await?;
	let qbittorrent = qmock::start(QBittorrentState::example(KEY)).await?;
	let mut state = RadarrState::example(KEY);
	// Row 1 for the movie with its file, row 2 for the one still missing
	if let Some(first) = state.queue.first_mut() {
		first["movieId"] = 1.into();
	}
	let radarr = rmock::start(state).await?;
	let (live, _) = live(&rig, &qbittorrent, &radarr)?;

	let finished = live.row(FILMS, 1).await?.ok_or("no row 1")?;
	let missing = live.row(FILMS, 2).await?.ok_or("no row 2")?;

	assert!(finished.has_file);
	assert!(!missing.has_file);
	assert_eq!(finished.client.as_deref(), Some("Example Client"));
	Ok(())
}

#[tokio::test]
async fn what_a_download_serves_is_unknown_while_a_queue_moves_under_its_pages() -> TestResult {
	let rig = Rig::fresh("live-shifted", Fake::with(|_| {})).await?;
	let qbittorrent = qmock::start(QBittorrentState::example(KEY)).await?;
	let radarr = rmock::start(RadarrState::example(KEY)).await?;
	// Pages of two rows, and a queue that moves on every page read: a row could slip past
	let small = radarr::Options {
		walk: Walk {
			page_size: 2,
			max_walks: 2,
			max_pages: 10,
		},
		..radarr::Options::default()
	};
	radarr.inject("/api/v3/queue", Fault::ReorderPages);
	let (live, _) = live_with(&rig, &qbittorrent, &radarr, small)?;

	let served = live.served(&format!("{:040X}", 1)).await;

	assert!(served.is_err());
	Ok(())
}
