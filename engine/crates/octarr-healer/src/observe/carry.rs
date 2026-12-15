//! Keeps the last complete read of a source in place of one that failed or came back partial.
//!
//! A source that does not answer in full says nothing about what it holds. Its last complete
//! read stands in for it, marked stale since the first read that failed, and nothing derived
//! from it is dropped until a complete read shows it gone.

use std::collections::BTreeSet;

use octarr_core::apps::Kind;

use super::model::{ClientRead, IndexerRecord, Library, LibraryApp, QueueApp, QueueRead};
use crate::state::ItemKey;

/// The app kind and instance an item belongs to.
#[must_use]
pub fn owner(key: ItemKey) -> (Kind, u32) {
	match key {
		ItemKey::Episode { series, .. } => (Kind::Sonarr, instance_of(series)),
		ItemKey::Movie { movie } => (Kind::Radarr, instance_of(movie)),
	}
}

/// The instance a key was made for: a u32 shifted up, so what is above it is zero.
fn instance_of(id: u64) -> u32 {
	u32::try_from(id >> super::model::INSTANCE_SHIFT).unwrap_or(u32::MAX)
}

/// `read` with each app that was not read in full replaced by its last complete read in
/// `before`. An app named in `skipped` was not asked this time and keeps its last read as it
/// was.
#[must_use]
pub fn library(
	mut read: Library,
	before: Option<&Library>,
	skipped: &BTreeSet<String>,
	now: i64,
) -> Library {
	let last =
		|name: &str| before.and_then(|library| library.apps.iter().find(|app| app.name == name));

	for app in &mut read.apps {
		let previous = last(&app.name);
		if skipped.contains(&app.name)
			&& let Some(previous) = previous
		{
			*app = LibraryApp {
				carried: true,
				wanted_read: false,
				..previous.clone()
			};
			continue;
		}

		let wanted = app.wanted_missing.take();
		let roots = app.roots.take();
		if !app.complete {
			let usable = previous.filter(|previous| previous.complete);
			*app = match usable {
				Some(previous) => LibraryApp {
					stale_since: previous.stale_since.or(Some(now)),
					carried: true,
					..previous.clone()
				},
				None => LibraryApp {
					stale_since: Some(now),
					carried: false,
					..std::mem::take(app)
				},
			};
		}

		app.wanted_read = wanted.is_some();
		if let Some(set) = wanted {
			app.wanted_missing = Some(set);
			app.wanted_stale_since = None;
		} else {
			app.wanted_missing = previous.and_then(|previous| previous.wanted_missing.clone());
			app.wanted_stale_since = previous
				.and_then(|previous| previous.wanted_stale_since)
				.or(Some(now));
		}
		app.roots = roots.or_else(|| previous.and_then(|previous| previous.roots.clone()));
	}

	carry_indexers(&mut read, before, now);

	read.media = match (
		read.media.take(),
		before.and_then(|library| library.media.as_ref()),
	) {
		(Some(listing), _) if listing.stale_since.is_none() => Some(listing),
		(Some(_), Some(previous)) if previous.read => Some(super::model::MediaListing {
			stale_since: previous.stale_since.or(Some(now)),
			..previous.clone()
		}),
		(listing, _) => listing.map(|listing| super::model::MediaListing {
			stale_since: listing.stale_since.map(|_| now),
			..listing
		}),
	};
	read.requests = match (
		read.requests.take(),
		before.and_then(|library| library.requests.as_ref()),
	) {
		(Some(requests), _) if requests.stale_since.is_none() => Some(requests),
		(Some(_), Some(previous)) if previous.read => Some(super::model::RequestsRead {
			stale_since: previous.stale_since.or(Some(now)),
			..previous.clone()
		}),
		(requests, _) => requests.map(|requests| super::model::RequestsRead {
			stale_since: requests.stale_since.map(|_| now),
			..requests
		}),
	};

	read
}

/// The indexers of `read`, each Prowlarr that did not answer keeping the ones it listed last,
/// and each indexer whose status did not come keeping the last status read, marked stale.
fn carry_indexers(read: &mut Library, before: Option<&Library>, now: i64) {
	// A Prowlarr whose indexer list did not come keeps the indexers it listed last. One whose
	// list came keeps only what it listed, none when it listed none
	let carried: Vec<_> = before.map_or_else(Vec::new, |library| {
		library
			.indexers
			.iter()
			.filter(|indexer| {
				!read.indexers_read.contains(&indexer.app) && read.prowlarrs.contains(&indexer.app)
			})
			.map(|indexer| IndexerRecord {
				status_read: false,
				status_stale_since: indexer.status_stale_since.or(Some(now)),
				..indexer.clone()
			})
			.collect()
	});
	// An indexer whose status did not come keeps the last status read, marked stale; one never
	// read has no status, and is stale all the same
	for indexer in read
		.indexers
		.iter_mut()
		.filter(|indexer| !indexer.status_read)
	{
		let previous = before.and_then(|library| {
			library
				.indexers
				.iter()
				.find(|last| last.app == indexer.app && last.id == indexer.id)
		});
		indexer.disabled_until = previous.and_then(|last| last.disabled_until);
		indexer.failing_since = previous.and_then(|last| last.failing_since);
		indexer.status_stale_since = previous
			.and_then(|last| last.status_stale_since)
			.or(Some(now));
	}
	read.indexers.extend(carried);
}

/// `read` with each queue and transfer list that did not come back in full replaced by its last
/// complete read in `before`.
#[must_use]
pub fn queue(mut read: QueueRead, before: Option<&QueueRead>, now: i64) -> QueueRead {
	for app in &mut read.apps {
		if app.rows.is_some() && !app.shift_seen {
			continue;
		}
		let previous = before
			.and_then(|queue| queue.apps.iter().find(|last| last.name == app.name))
			.filter(|last| last.rows.is_some());
		*app = match previous {
			Some(previous) => QueueApp {
				stale_since: previous.stale_since.or(Some(now)),
				carried: true,
				shift_seen: false,
				..previous.clone()
			},
			None => QueueApp {
				stale_since: Some(now),
				..std::mem::take(app)
			},
		};
	}

	for client in &mut read.clients {
		if client.transfers.is_some() {
			continue;
		}
		let previous = before
			.and_then(|queue| queue.clients.iter().find(|last| last.name == client.name))
			.filter(|last| last.transfers.is_some());
		*client = match previous {
			Some(previous) => ClientRead {
				stale_since: previous.stale_since.or(Some(now)),
				carried: true,
				..previous.clone()
			},
			None => ClientRead {
				stale_since: Some(now),
				..std::mem::take(client)
			},
		};
	}

	read
}

/// The last queue read as this pass reuses it. A list that holds a complete read is carried;
/// one whose read failed with nothing complete in its place stays as it was, stale and not
/// carried, so its stored rows are kept rather than taken for an empty read.
#[must_use]
pub fn reused(before: &QueueRead) -> QueueRead {
	let mut read = before.clone();
	for app in &mut read.apps {
		app.carried = app.rows.is_some();
	}
	for client in &mut read.clients {
		client.carried = client.transfers.is_some();
	}
	read
}

#[cfg(test)]
mod tests;
