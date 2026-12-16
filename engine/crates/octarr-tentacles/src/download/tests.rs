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

#[test]
fn an_addition_is_aimed_at_the_hash_its_link_names_or_the_digest_of_its_file() {
	let hex = "0123456789ABCDEF0123456789ABCDEF01234567";
	let lower = hex.to_ascii_lowercase();
	let v2 = "ab".repeat(32);
	let target = |kind: &str, id: &str| Some(Target::new(kind, id));

	let by_hex = magnet_target(&format!("magnet:?xt=urn:btih:{hex}&dn=Example"));
	let by_base32 =
		magnet_target("magnet:?dn=Example&xt=urn:btih:aeruKZ4JVPG66AJDIVTYTK6N54ASGRLH");
	let hybrid = magnet_target(&format!("magnet:?xt=urn:btmh:1220{v2}&xt=urn:btih:{lower}"));
	let only_v2 = magnet_target(&format!("magnet:?xt=urn:btmh:1220{v2}"));
	let refused = [
		"magnet:?dn=Example".to_owned(),
		"magnet:?xt=urn:btih:not-a-hash".to_owned(),
		format!("magnet:?xt=urn:btih:{lower}&xt=urn:btih:{}", "1".repeat(40)),
		format!("magnet:?xt=urn:btmh:1114{v2}"),
		format!("http://tracker.example/?xt=urn:btih:{lower}"),
	]
	.map(|link| magnet_target(&link));
	let other = "1".repeat(40);
	let encoded = magnet_target(&format!("magnet:?xt=urn%3Abtih%3A{hex}&dn=Example"));
	let encoded_name = magnet_target(&format!("magnet:?%58T=urn:btih:{lower}"));
	let indexed = magnet_target(&format!("magnet:?xt.1=URN:BTIH:{hex}"));
	let same_twice = magnet_target(&format!(
		"magnet:?xt=urn:btih:{lower}&xt=urn%3Abtih%3A{hex}"
	));
	let conflicting = [
		format!("magnet:?xt=urn:btih:{lower}&xt=urn%3Abtih%3A{other}"),
		format!("magnet:?xt=urn:btih:{lower}&%78t=urn:btih:{other}"),
		format!("magnet:?xt=urn:btih:{lower}&xt.2=urn:btih:{other}"),
		// Another kind of topic, or one that can't be decoded, is not passed over
		format!("magnet:?xt=urn:btih:{lower}&xt=urn:sha1:{other}"),
		format!("magnet:?xt=urn:btih:{lower}&xt=urn%3Gbtih"),
		format!("magnet:?xt=urn:btih:{lower}&%7xt=urn:btih:{other}"),
	]
	.map(|link| magnet_target(&link));
	let file = torrent_file_target(b"d4:infod4:name1:aee");
	let other_file = torrent_file_target(b"d4:infod4:name1:bee");

	assert_eq!(by_hex, target(TRANSFER, &lower));
	assert_eq!(by_base32, target(TRANSFER, &lower));
	assert_eq!(hybrid, target(TRANSFER, &lower));
	assert_eq!(only_v2, target(TRANSFER, &v2));
	assert_eq!(refused, [None, None, None, None, None]);
	assert_eq!(encoded, target(TRANSFER, &lower));
	assert_eq!(encoded_name, target(TRANSFER, &lower));
	assert_eq!(indexed, target(TRANSFER, &lower));
	assert_eq!(same_twice, target(TRANSFER, &lower));
	assert_eq!(conflicting, [None, None, None, None, None, None]);
	assert_eq!(
		file.as_ref().map(|file| file.kind.as_str()),
		Some(TORRENT_FILE)
	);
	assert_eq!(file.as_ref().map(|file| file.id.len()), Some(64));
	assert_ne!(file, other_file);
	assert_eq!(torrent_file_target(b""), None);
}

#[test]
fn a_magnet_link_is_one_link_every_parameter_of_which_decodes_and_is_sent_as_read() {
	let lower = "0123456789abcdef0123456789abcdef01234567";
	let upper = lower.to_ascii_uppercase();

	let refused = [
		format!("magnet:?xt=urn:btih:{lower}&dn=%ZZ"),
		format!("magnet:?xt=urn:btih:{lower}&tr=http%3A%2F%2Ftracker.example%2"),
		format!("magnet:?dn=example#&xt=urn:btih:{lower}"),
		format!("magnet:?xt=urn:btih:{lower}&dn=two words"),
		format!("magnet:?xt=urn:btih:{lower}&dn=line\nbreak"),
		format!("magnet:?xt=urn:btih:{lower}&dn=tab\tbed"),
	]
	.map(|link| parse_magnet(&link).err());
	let read = parse_magnet(&format!(
		"magnet:?dn=Two%20words&%58T=urn%3Abtih%3A{upper}&tr=udp%3A%2F%2Ftracker.example&xt=urn:btih:{lower}"
	));

	assert_eq!(
		refused,
		[
			Some(magnet_refusal::UNDECODABLE),
			Some(magnet_refusal::UNDECODABLE),
			Some(magnet_refusal::NOT_ONE_LINK),
			Some(magnet_refusal::NOT_ONE_LINK),
			Some(magnet_refusal::NOT_ONE_LINK),
			Some(magnet_refusal::NOT_ONE_LINK),
		]
	);
	assert_eq!(
		read,
		Ok(Magnet {
			target: Target::new(TRANSFER, lower),
			link: format!(
				"magnet:?xt=urn:btih:{lower}&dn=Two%20words&tr=udp%3A%2F%2Ftracker.example"
			),
		})
	);
}
