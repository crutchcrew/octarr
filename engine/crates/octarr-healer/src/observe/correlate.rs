//! Joins every queue row to the transfer that carries it, as pure logic.
//!
//! A row is joined on its `downloadId`, which the apps write as the upper-cased info-hash and
//! the clients as they please, so the two are compared without case. A row with no id, or one
//! whose id no client lists, is joined on its output path: the transfer's folder and name. A row
//! that finds no transfer while every client answered is absent once more; after enough absent
//! reads in a row it is a ghost. While a client did not answer, an absence proves nothing and
//! the count stands.

use std::collections::HashMap;

use super::model::{QueueRead, QueueRecord, TransferRecord};

/// How a queue row stands against the transfers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Link {
	/// A transfer carries it.
	Joined,
	/// No client lists it, read after read: the row is all that is left of the download.
	Ghost,
	/// No client lists it yet, fewer times than make a ghost.
	Pending,
	/// It could not be checked: no client answered, or the row has nothing to join on.
	Unchecked,
}

impl Link {
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Joined => "joined",
			Self::Ghost => "ghost",
			Self::Pending => "pending",
			Self::Unchecked => "unchecked",
		}
	}
}

/// A queue row and what it was joined to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
	/// The app the row is in.
	pub app: String,
	/// The app's place among the apps of its kind.
	pub instance: u32,
	pub record: QueueRecord,
	pub link: Link,
	/// The client and the transfer's id, when joined.
	pub transfer: Option<(String, String)>,
	/// Reads in a row in which every client answered and none listed the row's download.
	pub absent_reads: u32,
}

/// The rows of every queue that was read, each joined or explained, and which transfers some
/// row carries.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Correlation {
	pub rows: Vec<Row>,
	/// The client and id of every transfer a row is joined to.
	pub joined: Vec<(String, String)>,
}

/// The id a transfer is known by on both sides.
fn normalize(id: &str) -> String {
	id.trim().to_ascii_lowercase()
}

/// The folder a transfer's files are in: its save path and its name.
fn folder_of(transfer: &TransferRecord) -> Option<String> {
	let save = transfer.save_path.as_deref()?.trim_end_matches('/');

	Some(format!("{save}/{}", transfer.name))
}

/// The place a row is joined to among those its id or folder is at: the one in the client the
/// row names, when it names one there, and otherwise the first, in the order the clients are
/// configured.
fn pick<'a>(places: &'a [(String, String)], client: Option<&str>) -> Option<&'a (String, String)> {
	let same = |a: &str, b: &str| {
		let plain = |text: &str| {
			text.chars()
				.filter(char::is_ascii_alphanumeric)
				.map(|c| c.to_ascii_lowercase())
				.collect::<String>()
		};
		plain(a) == plain(b)
	};

	client
		.and_then(|client| places.iter().find(|(name, _)| same(name, client)))
		.or_else(|| places.first())
}

/// How a row stands on an absence count that this pass does not move.
const fn standing(absent_reads: u32, ghost_reads: u32) -> Link {
	if absent_reads >= ghost_reads {
		Link::Ghost
	} else if absent_reads > 0 {
		Link::Pending
	} else {
		Link::Unchecked
	}
}

/// Joins the rows of `read` to its transfers. `absent` is each row's count of absent reads from
/// the last pass, by app and row id; `ghost_reads` how many make a ghost.
#[must_use]
pub fn correlate<S: std::hash::BuildHasher>(
	read: &QueueRead,
	absent: &HashMap<(String, i64), u32, S>,
	ghost_reads: u32,
) -> Correlation {
	// Two clients can hold the same hash: every place an id or folder is at is kept
	let mut by_id: HashMap<String, Vec<(String, String)>> = HashMap::new();
	let mut by_folder: HashMap<String, Vec<(String, String)>> = HashMap::new();
	let every_client_read =
		!read.clients.is_empty() && read.clients.iter().all(|client| client.transfers.is_some());
	// Whether every client's list is this pass's own; an older one counts no absence
	let every_client_fresh = every_client_read
		&& read
			.clients
			.iter()
			.all(|client| !client.carried && client.stale_since.is_none());

	for client in &read.clients {
		for transfer in client.transfers.iter().flatten() {
			let place = (client.name.clone(), transfer.id.clone());
			by_id
				.entry(normalize(&transfer.id))
				.or_default()
				.push(place.clone());
			if let Some(folder) = folder_of(transfer) {
				by_folder.entry(folder).or_default().push(place);
			}
		}
	}

	let mut correlation = Correlation::default();

	for app in &read.apps {
		for record in app.rows.iter().flatten() {
			let found = record
				.download_id
				.as_deref()
				.and_then(|id| by_id.get(&normalize(id)))
				.or_else(|| {
					record
						.output_path
						.as_deref()
						.and_then(|path| by_folder.get(path.trim_end_matches('/')))
				})
				.and_then(|places| pick(places, record.client_name.as_deref()))
				.cloned();
			let before = absent
				.get(&(app.name.clone(), record.id))
				.copied()
				.unwrap_or(0);
			let checkable = record.protocol != "usenet"
				&& (record.download_id.is_some() || record.output_path.is_some());

			let fresh = every_client_fresh && !app.carried && app.stale_since.is_none();
			let (link, absent_reads) = match (&found, checkable, every_client_read) {
				(Some(_), _, _) => (Link::Joined, 0),
				// An older list says what it said then: the count stands where it was
				(None, true, true) if !fresh => (standing(before, ghost_reads), before),
				(None, true, true) => {
					let reads = before.saturating_add(1);
					if reads >= ghost_reads {
						(Link::Ghost, reads)
					} else {
						(Link::Pending, reads)
					}
				}
				(None, _, _) => (Link::Unchecked, before),
			};

			if let Some(place) = &found {
				correlation.joined.push(place.clone());
			}

			correlation.rows.push(Row {
				app: app.name.clone(),
				instance: app.instance,
				record: record.clone(),
				link,
				transfer: found,
				absent_reads,
			});
		}
	}

	correlation.joined.sort();
	correlation.joined.dedup();
	correlation
}

#[cfg(test)]
mod tests {
	use octarr_core::apps::Kind;
	use octarr_tentacles::download::TransferState;

	use super::*;
	use crate::observe::model::{ClientRead, QueueApp};

	fn row(id: i64, download: Option<&str>) -> QueueRecord {
		QueueRecord {
			id,
			series_id: Some(1),
			episode_id: Some(id),
			movie_id: None,
			season: Some(1),
			title: Some(format!("Synthetic Row {id}")),
			status: "downloading".to_owned(),
			tracked_status: "ok".to_owned(),
			tracked_state: "downloading".to_owned(),
			download_id: download.map(str::to_owned),
			protocol: "torrent".to_owned(),
			client_name: Some("client".to_owned()),
			size: 100,
			sizeleft: 50,
			messages: Vec::new(),
			added_at: None,
			output_path: None,
		}
	}

	fn transfer(id: &str) -> TransferRecord {
		TransferRecord {
			id: id.to_owned(),
			name: format!("Synthetic {id}"),
			state: TransferState::Downloading,
			progress_permille: 500,
			size: 100,
			downloaded: 50,
			seeds: Some(3),
			save_path: Some("/downloads".to_owned()),
			category: None,
			added_at: None,
			completed_at: None,
			queue_position: None,
		}
	}

	fn read(rows: Vec<QueueRecord>, transfers: Option<Vec<TransferRecord>>) -> QueueRead {
		QueueRead {
			apps: vec![QueueApp {
				name: "sonarr".to_owned(),
				kind: Some(Kind::Sonarr),
				instance: 0,
				rows: Some(rows),
				..QueueApp::default()
			}],
			clients: vec![ClientRead {
				name: "client".to_owned(),
				kind: Some(Kind::QBittorrent),
				transfers,
				..ClientRead::default()
			}],
			read_at: 0,
		}
	}

	#[test]
	fn joins_on_the_hash_whatever_its_case() {
		let queue = read(
			vec![row(1, Some("ABCDEF0123"))],
			Some(vec![transfer("abcdef0123")]),
		);

		let correlation = correlate(&queue, &HashMap::new(), 2);

		assert_eq!(correlation.rows[0].link, Link::Joined);
		assert_eq!(
			correlation.rows[0].transfer,
			Some(("client".to_owned(), "abcdef0123".to_owned()))
		);
		assert_eq!(correlation.joined.len(), 1);
	}

	#[test]
	fn joins_on_the_path_when_the_id_matches_nothing() {
		let mut one = row(1, None);
		one.output_path = Some("/downloads/Synthetic feed01/".to_owned());
		let queue = read(vec![one], Some(vec![transfer("feed01")]));

		let correlation = correlate(&queue, &HashMap::new(), 2);

		assert_eq!(correlation.rows[0].link, Link::Joined);
	}

	#[test]
	fn a_row_absent_twice_is_a_ghost() {
		let queue = read(vec![row(1, Some("0001"))], Some(Vec::new()));

		let first = correlate(&queue, &HashMap::new(), 2);
		let absent = HashMap::from([(("sonarr".to_owned(), 1), first.rows[0].absent_reads)]);
		let second = correlate(&queue, &absent, 2);

		assert_eq!(first.rows[0].link, Link::Pending);
		assert_eq!(second.rows[0].link, Link::Ghost);
		assert_eq!(second.rows[0].absent_reads, 2);
	}

	#[test]
	fn an_unread_client_proves_no_absence() {
		let queue = read(vec![row(1, Some("0001"))], None);
		let absent = HashMap::from([(("sonarr".to_owned(), 1), 1)]);

		let correlation = correlate(&queue, &absent, 2);

		assert_eq!(correlation.rows[0].link, Link::Unchecked);
		assert_eq!(correlation.rows[0].absent_reads, 1);
	}

	#[test]
	fn an_unknown_series_row_is_kept() {
		let mut unknown = row(9, Some("0009"));
		unknown.series_id = None;
		unknown.episode_id = None;
		let queue = read(vec![unknown], Some(vec![transfer("0009")]));

		let correlation = correlate(&queue, &HashMap::new(), 2);

		assert!(correlation.rows[0].record.unknown_series());
		assert_eq!(correlation.rows[0].link, Link::Joined);
	}

	#[test]
	fn a_hash_two_clients_hold_joins_the_client_the_row_names() {
		let mut queue = read(vec![row(1, Some("CAFE01"))], Some(vec![transfer("cafe01")]));
		queue.clients.push(ClientRead {
			name: "second-client".to_owned(),
			kind: Some(Kind::Transmission),
			transfers: Some(vec![transfer("cafe01")]),
			..ClientRead::default()
		});
		let mut named = queue.clone();
		if let Some(rows) = named.apps[0].rows.as_mut() {
			rows[0].client_name = Some("Second Client".to_owned());
		}
		let mut unnamed = queue.clone();
		if let Some(rows) = unnamed.apps[0].rows.as_mut() {
			rows[0].client_name = None;
		}

		let by_name = correlate(&named, &HashMap::new(), 2);
		let first = correlate(&unnamed, &HashMap::new(), 2);

		assert_eq!(
			by_name.rows[0].transfer,
			Some(("second-client".to_owned(), "cafe01".to_owned()))
		);
		assert_eq!(
			first.rows[0].transfer,
			Some(("client".to_owned(), "cafe01".to_owned()))
		);
	}

	#[test]
	fn an_older_list_moves_no_absence_count() {
		let mut queue = read(vec![row(1, Some("0001"))], Some(Vec::new()));
		queue.clients[0].carried = true;
		let pending = HashMap::from([(("sonarr".to_owned(), 1), 1)]);
		let ghost = HashMap::from([(("sonarr".to_owned(), 1), 2)]);

		let still_pending = correlate(&queue, &pending, 2);
		let still_ghost = correlate(&queue, &ghost, 2);

		assert_eq!(still_pending.rows[0].link, Link::Pending);
		assert_eq!(still_pending.rows[0].absent_reads, 1);
		assert_eq!(still_ghost.rows[0].link, Link::Ghost);
		assert_eq!(still_ghost.rows[0].absent_reads, 2);
	}
}
