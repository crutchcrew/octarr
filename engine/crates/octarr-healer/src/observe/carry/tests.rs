use std::collections::BTreeSet;

use octarr_core::apps::Kind;

use super::*;
use crate::observe::model::{
	EpisodeRecord, IndexerRecord, MediaListing, QueueRecord, SeriesRecord, TransferRecord,
};

fn complete_sonarr(episodes: i64) -> LibraryApp {
	LibraryApp {
		name: "sonarr".to_owned(),
		kind: Some(Kind::Sonarr),
		series: vec![SeriesRecord {
			series_type: "standard",
			airing: "continuing",
			id: 1,
			title: "Invented Series".to_owned(),
			monitored: true,
			tvdb_id: 7,
			path: None,
			runtime_minutes: 30,
			quality_profile_id: 1,
			seasons: Vec::new(),
		}],
		episodes: (1..=episodes)
			.map(|id| EpisodeRecord {
				id,
				series_id: 1,
				season: 1,
				number: id,
				title: None,
				air_date: None,
				monitored: true,
				has_file: false,
				file_id: 0,
				last_search_at: None,
				tvdb_id: None,
			})
			.collect(),
		wanted_missing: Some(BTreeSet::from([1, 2])),
		complete: true,
		..LibraryApp::default()
	}
}

fn library(app: LibraryApp) -> Library {
	Library {
		apps: vec![app],
		..Library::default()
	}
}

#[test]
fn a_failed_library_read_keeps_the_last_complete_one_marked_stale() {
	let before = library(complete_sonarr(5));
	let failed = library(LibraryApp {
		name: "sonarr".to_owned(),
		kind: Some(Kind::Sonarr),
		..LibraryApp::default()
	});

	let first = library_after(failed.clone(), &before, 1_000);
	let second = library_after(failed, &first, 2_000);

	assert_eq!(first.apps[0].episodes.len(), 5);
	assert_eq!(first.apps[0].stale_since, Some(1_000));
	assert!(first.apps[0].carried);
	assert_eq!(first.apps[0].wanted_missing, Some(BTreeSet::from([1, 2])));
	assert_eq!(first.apps[0].wanted_stale_since, Some(1_000));
	// Stale since the first failure, not the latest
	assert_eq!(second.apps[0].stale_since, Some(1_000));
	assert_eq!(second.apps[0].episodes.len(), 5);
}

fn library_after(read: Library, before: &Library, now: i64) -> Library {
	super::library(read, Some(before), &BTreeSet::new(), now)
}

#[test]
fn a_partial_library_read_does_not_shrink_the_last_complete_one() {
	let before = library(complete_sonarr(5));
	let mut partial = complete_sonarr(2);
	partial.complete = false;

	let carried = library_after(library(partial), &before, 1_000);

	assert_eq!(carried.apps[0].episodes.len(), 5);
	assert_eq!(carried.apps[0].stale_since, Some(1_000));
}

#[test]
fn a_complete_read_clears_the_stale_mark_and_may_shrink() {
	let mut stale = complete_sonarr(5);
	stale.stale_since = Some(1_000);
	let before = library(stale);

	let fresh = library_after(library(complete_sonarr(3)), &before, 2_000);

	assert_eq!(fresh.apps[0].episodes.len(), 3);
	assert_eq!(fresh.apps[0].stale_since, None);
	assert!(!fresh.apps[0].carried);
}

#[test]
fn a_wanted_list_that_failed_keeps_the_last_one() {
	let before = library(complete_sonarr(5));
	let mut read = complete_sonarr(5);
	read.wanted_missing = None;

	let carried = library_after(library(read), &before, 1_000);

	assert_eq!(carried.apps[0].wanted_missing, Some(BTreeSet::from([1, 2])));
	assert_eq!(carried.apps[0].wanted_stale_since, Some(1_000));
	assert_eq!(carried.apps[0].stale_since, None);
}

#[test]
fn a_media_listing_that_failed_keeps_the_last_full_one() {
	let mut before = library(complete_sonarr(1));
	before.media = Some(MediaListing {
		movies: BTreeSet::from([11]),
		read: true,
		..MediaListing::default()
	});
	let mut read = library(complete_sonarr(1));
	read.media = Some(MediaListing {
		stale_since: Some(0),
		..MediaListing::default()
	});

	let carried = library_after(read, &before, 5_000);

	let media = carried.media.unwrap_or_default();
	assert_eq!(media.movies, BTreeSet::from([11]));
	assert_eq!(media.stale_since, Some(5_000));
}

fn row(id: i64) -> QueueRecord {
	QueueRecord {
		id,
		series_id: Some(1),
		episode_id: Some(id),
		movie_id: None,
		season: Some(1),
		title: None,
		status: "downloading".to_owned(),
		tracked_status: "ok".to_owned(),
		tracked_state: "downloading".to_owned(),
		download_id: None,
		protocol: "torrent".to_owned(),
		client_name: None,
		size: 1,
		sizeleft: 1,
		messages: Vec::new(),
		added_at: None,
		output_path: None,
	}
}

fn transfer(id: &str) -> TransferRecord {
	TransferRecord {
		id: id.to_owned(),
		name: id.to_owned(),
		state: octarr_tentacles::download::TransferState::Downloading,
		progress_permille: 0,
		size: 1,
		downloaded: 0,
		seeds: None,
		save_path: None,
		category: None,
		added_at: None,
		completed_at: None,
		queue_position: None,
	}
}

#[test]
fn a_failed_or_shifted_queue_keeps_its_last_complete_rows() {
	let before = QueueRead {
		apps: vec![QueueApp {
			name: "sonarr".to_owned(),
			rows: Some(vec![row(1), row(2)]),
			..QueueApp::default()
		}],
		clients: vec![ClientRead {
			name: "client".to_owned(),
			transfers: Some(vec![transfer("aa")]),
			..ClientRead::default()
		}],
		read_at: 0,
	};
	let failed = QueueRead {
		apps: vec![QueueApp {
			name: "sonarr".to_owned(),
			rows: None,
			..QueueApp::default()
		}],
		clients: vec![ClientRead {
			name: "client".to_owned(),
			transfers: None,
			..ClientRead::default()
		}],
		read_at: 60_000,
	};
	let shifted = QueueRead {
		apps: vec![QueueApp {
			name: "sonarr".to_owned(),
			rows: Some(vec![row(1)]),
			shift_seen: true,
			..QueueApp::default()
		}],
		..failed.clone()
	};

	let after_failure = queue(failed, Some(&before), 60_000);
	let after_shift = queue(shifted, Some(&before), 60_000);

	assert_eq!(after_failure.apps[0].rows.as_ref().map(Vec::len), Some(2));
	assert_eq!(after_failure.apps[0].stale_since, Some(60_000));
	assert!(after_failure.apps[0].carried);
	assert_eq!(
		after_failure.clients[0].transfers.as_ref().map(Vec::len),
		Some(1)
	);
	assert_eq!(after_failure.clients[0].stale_since, Some(60_000));
	assert_eq!(after_shift.apps[0].rows.as_ref().map(Vec::len), Some(2));
	assert_eq!(after_shift.apps[0].stale_since, Some(60_000));
}

#[test]
fn an_item_key_names_the_app_it_came_from() {
	let sonarr = ItemKey::Episode {
		series: crate::observe::model::item_id(2, 5),
		episode: crate::observe::model::item_id(2, 9),
	};
	let radarr = ItemKey::Movie {
		movie: crate::observe::model::item_id(1, 4),
	};

	assert_eq!(owner(sonarr), (Kind::Sonarr, 2));
	assert_eq!(owner(radarr), (Kind::Radarr, 1));
}

#[test]
fn a_reused_read_carries_only_what_was_read_in_full() {
	// After a restart nothing is in memory, and the first read failed
	let failed = queue(
		QueueRead {
			apps: vec![
				QueueApp {
					name: "sonarr".to_owned(),
					rows: None,
					..QueueApp::default()
				},
				QueueApp {
					name: "radarr".to_owned(),
					rows: Some(vec![row(1)]),
					..QueueApp::default()
				},
			],
			clients: vec![ClientRead {
				name: "client".to_owned(),
				transfers: None,
				..ClientRead::default()
			}],
			read_at: 0,
		},
		None,
		0,
	);

	let reused = reused(&failed);

	// The failed lists stay stale and not carried: their stored rows are kept, not replaced
	assert!(!reused.apps[0].carried);
	assert_eq!(reused.apps[0].stale_since, Some(0));
	assert!(!reused.clients[0].carried);
	assert_eq!(reused.clients[0].stale_since, Some(0));
	// The complete one is an older read now
	assert!(reused.apps[1].carried);
	assert_eq!(reused.apps[1].stale_since, None);
}

fn indexer(status_read: bool, disabled_until: Option<i64>) -> IndexerRecord {
	IndexerRecord {
		app: "prowlarr".to_owned(),
		id: 2,
		enabled: true,
		disabled_until,
		failing_since: disabled_until.map(|_| 1_000),
		status_read,
		status_stale_since: None,
	}
}

#[test]
fn an_indexer_status_that_did_not_come_keeps_the_last_one_marked_stale() {
	let prowlarrs = BTreeSet::from(["prowlarr".to_owned()]);
	let before = Library {
		indexers: vec![indexer(true, Some(9_000_000))],
		prowlarrs: prowlarrs.clone(),
		..Library::default()
	};
	// The list came; the statuses did not
	let unread = Library {
		indexers: vec![indexer(false, None)],
		prowlarrs: prowlarrs.clone(),
		indexers_read: prowlarrs.clone(),
		..Library::default()
	};

	let after = library_after(unread.clone(), &before, 60_000);
	let never = super::library(unread, None, &BTreeSet::new(), 60_000);

	// The back-off stands, not an empty status that would read as recovered
	assert_eq!(after.indexers[0].disabled_until, Some(9_000_000));
	assert_eq!(after.indexers[0].failing_since, Some(1_000));
	assert_eq!(after.indexers[0].status_stale_since, Some(60_000));
	assert_eq!(after.indexers.len(), 1);
	// With nothing read before, there is no status, and it is stale all the same
	assert_eq!(never.indexers[0].disabled_until, None);
	assert_eq!(never.indexers[0].status_stale_since, Some(60_000));

	// A status read afresh clears the mark
	let fresh = library_after(
		Library {
			indexers: vec![indexer(true, None)],
			prowlarrs: prowlarrs.clone(),
			indexers_read: prowlarrs.clone(),
			statuses_read: prowlarrs,
			..Library::default()
		},
		&after,
		120_000,
	);
	assert_eq!(fresh.indexers[0].status_stale_since, None);
	assert_eq!(fresh.indexers[0].disabled_until, None);
}

#[test]
fn a_prowlarr_that_lists_no_indexer_has_none_and_one_that_did_not_answer_keeps_its_last() {
	let names = BTreeSet::from(["prowlarr".to_owned()]);
	let before = Library {
		indexers: vec![indexer(true, Some(9_000_000))],
		prowlarrs: names.clone(),
		indexers_read: names.clone(),
		statuses_read: names.clone(),
		..Library::default()
	};
	// The list came, and it is empty: the indexer was deleted
	let emptied = library_after(
		Library {
			prowlarrs: names.clone(),
			indexers_read: names.clone(),
			statuses_read: names.clone(),
			..Library::default()
		},
		&before,
		60_000,
	);
	// The list did not come: the last one stands, stale
	let failed = library_after(
		Library {
			prowlarrs: names.clone(),
			..Library::default()
		},
		&before,
		60_000,
	);

	assert_eq!(emptied.indexers, Vec::new());
	assert_eq!(failed.indexers.len(), 1);
	assert_eq!(failed.indexers[0].disabled_until, Some(9_000_000));
	assert_eq!(failed.indexers[0].status_stale_since, Some(60_000));
	assert!(failed.indexers_read.is_empty());
}
