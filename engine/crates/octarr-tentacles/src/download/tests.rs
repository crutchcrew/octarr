//! Clients of different kinds behind the one trait.
//!
//! A caller holds `dyn DownloadClient` and never learns which client is behind it. These tests
//! are written that way: nothing below the setup names a client.

mod real;
mod torrent;

use std::collections::BTreeSet;
use std::time::Duration;

use octarr_mocks::{qbittorrent as qbittorrent_mock, transmission as transmission_mock};

use super::*;
use crate::http::{Connector, Secret};
use crate::qbittorrent::{self, QBittorrent};
use crate::transmission::{self, Transmission};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn far() -> Instant {
	Instant::now() + Duration::from_secs(30)
}

/// Every transfer of every client, in the one order a page would show them in.
async fn merged(clients: &[Box<dyn DownloadClient>]) -> Result<Vec<Transfer>, Error> {
	let mut all = Vec::new();

	for client in clients {
		all.extend(client.list(far()).await?);
	}

	all.sort_by(|a, b| (&a.client, &a.id).cmp(&(&b.client, &b.id)));

	Ok(all)
}

/// A mock qBittorrent and a mock Transmission, and a tentacle for each. Both hold the torrent
/// with hash 1, as two clients that seed the same release do. Both tentacles are called `main`
/// on purpose: the kind is part of a tentacle's id.
async fn two_kinds() -> Result<
	(
		qbittorrent_mock::MockQBittorrent,
		transmission_mock::MockTransmission,
		Vec<Box<dyn DownloadClient>>,
	),
	Box<dyn std::error::Error>,
> {
	let mut state = qbittorrent_mock::QBittorrentState::new("example-key");
	for (number, name, raw) in [
		(1, "Shared Example", "downloading"),
		(2, "Example B", "stoppedDL"),
	] {
		state.add(qbittorrent_mock::Torrent::new(
			&qbittorrent_mock::hash(number),
			name,
			raw,
		));
	}
	let qbittorrent = qbittorrent_mock::start(state).await?;
	let mut state = transmission_mock::TransmissionState::new("octarr", "example-password");
	for (number, name, status) in [
		(1, "Shared Example", transmission_mock::status::DOWNLOAD),
		(3, "Example A", transmission_mock::status::SEED),
	] {
		state.add(transmission_mock::Torrent::new(
			&transmission_mock::hash(number),
			name,
			status,
		));
	}
	let transmission = transmission_mock::start(state).await?;
	let connector = Connector::new()?;
	let clients: Vec<Box<dyn DownloadClient>> = vec![
		Box::new(QBittorrent::new(
			&connector,
			"main",
			QBittorrent::settings(&qbittorrent.url(), Secret::new("example-key"))?,
			qbittorrent::Options::default(),
		)),
		Box::new(Transmission::new(
			&connector,
			"main",
			Transmission::settings(
				&transmission.url(),
				Some(("octarr", Secret::new("example-password"))),
			)?,
			transmission::Options::default(),
		)),
	];

	Ok((qbittorrent, transmission, clients))
}

#[tokio::test]
async fn two_kinds_of_client_give_one_sortable_list_with_stable_ids() -> TestResult {
	let (qbittorrent, transmission, mut clients) = two_kinds().await?;

	let first = merged(&clients).await?;
	clients.reverse();
	let second = merged(&clients).await?;
	let mut by_name = first.clone();
	by_name.sort_by(|a, b| a.name.cmp(&b.name).then(a.client.cmp(&b.client)));
	let mut by_progress = first.clone();
	by_progress.sort_by(|a, b| b.progress.total_cmp(&a.progress));
	let mut names_back = Vec::new();
	for transfer in &first {
		let owner = clients
			.iter()
			.find(|client| client.id() == &transfer.client)
			.ok_or("a transfer names a client that is not there")?;

		names_back.push(owner.detail(&transfer.id, far()).await?.transfer.name);
	}

	let keys = |list: &[Transfer]| -> Vec<String> {
		list.iter()
			.map(|transfer| format!("{} {}", transfer.client, transfer.id))
			.collect()
	};
	let hash = qbittorrent_mock::hash;
	// One list, in one order, whichever client is read first
	assert_eq!(
		keys(&first),
		[
			format!("qbittorrent/main {}", hash(1)),
			format!("qbittorrent/main {}", hash(2)),
			format!("transmission/main {}", hash(1)),
			format!("transmission/main {}", hash(3)),
		]
	);
	assert_eq!(keys(&first), keys(&second));
	// The same hash in two clients is two transfers: the id is the client and the hash together
	assert_eq!(keys(&first).into_iter().collect::<BTreeSet<_>>().len(), 4);
	assert_eq!(first[0].id, first[2].id);
	assert_ne!(first[0].client, first[2].client);
	// The words are the same whichever client they come from, and the client's own stay beside
	assert_eq!(
		(first[0].state, first[0].raw_state.as_str()),
		(TransferState::Downloading, "downloading")
	);
	assert_eq!(
		(first[2].state, first[2].raw_state.as_str()),
		(TransferState::Downloading, "download")
	);
	// Any field sorts the whole list, not one client's part of it
	assert_eq!(
		by_name
			.iter()
			.map(|transfer| transfer.name.as_str())
			.collect::<Vec<_>>(),
		["Example A", "Example B", "Shared Example", "Shared Example"]
	);
	assert_eq!(by_progress[0].name, "Example A");
	// Each id leads back to its transfer in its client
	assert_eq!(
		names_back,
		first
			.iter()
			.map(|transfer| transfer.name.clone())
			.collect::<Vec<_>>()
	);
	// And the list is one shape for a page to render
	let shapes: BTreeSet<Vec<String>> = serde_json::to_value(&first)?
		.as_array()
		.ok_or("not a list")?
		.iter()
		.filter_map(|transfer| Some(transfer.as_object()?.keys().cloned().collect()))
		.collect();
	assert_eq!(shapes.len(), 1);
	assert_eq!(qbittorrent.writes(), []);
	assert_eq!(transmission.writes(), []);
	Ok(())
}
