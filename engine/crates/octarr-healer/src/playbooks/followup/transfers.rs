//! The download clients as the space report and the swap read them, one client at a time: the
//! same hash on two clients is two transfers, each judged on its own and removed, if ever, from
//! its own client only. The pass and the handlers share this, so a removal is judged at approval
//! time on the same terms it was offered on.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use octarr_core::service::Context;
use octarr_tentacles::Instant;
use octarr_tentacles::download::{DownloadClient, Transfer, TransferState};
use octarr_tentacles::qbittorrent::QBittorrent;
use octarr_tentacles::radarr::Radarr;
use octarr_tentacles::sonarr::Sonarr;
use octarr_tentacles::transmission::Transmission;

use super::Outcomes;
use super::job::{episodes_named, stat, timestamp, words};
use super::store::{
	ArrFile, ItemOf, SeenFile, StoredSeries, StoredTransfer, TransferLinks, Watched,
};
use crate::outcomes::{
	ActiveDownload, Alternative, EpisodeNumber, FileId, LibraryEntry, LibraryIndex, ReclaimReport,
	SpacePolicy, StorageSentinel, SwapProposal, SwarmPolicy, TransferFile, TransferHash,
	TransferRecord, reclaimable_space, slow_swarm,
};
use crate::service::Shared;

/// How long one read of a client or an arr may take.
const READ: Duration = Duration::from_secs(60);

/// What the queue links to each transfer, by client and lowercase hash.
pub type Links = HashMap<(String, String), TransferLinks>;

/// The links of the stored transfers, by client and lowercase hash.
#[must_use]
pub fn links_of(stored: &[(StoredTransfer, TransferLinks)]) -> Links {
	stored
		.iter()
		.map(|(transfer, links)| {
			(
				(transfer.client.clone(), transfer.id.to_ascii_lowercase()),
				links.clone(),
			)
		})
		.collect()
}

/// The download clients, by name.
#[must_use]
pub fn download_clients(context: &Context) -> Vec<(String, Arc<dyn DownloadClient>)> {
	let apps = context.latest_apps();
	let mut clients: Vec<(String, Arc<dyn DownloadClient>)> = Vec::new();
	for one in apps.all::<QBittorrent>() {
		clients.push((one.name.to_string(), one.client));
	}
	for one in apps.all::<Transmission>() {
		clients.push((one.name.to_string(), one.client));
	}
	clients
}

/// A share ratio in thousandths, 0 for one that is not a ratio.
#[expect(
	clippy::cast_possible_truncation,
	clippy::cast_sign_loss,
	reason = "Clamped to the range of a u32 and rounded first"
)]
fn permille(ratio: f64) -> u32 {
	if ratio.is_finite() && ratio > 0.0 {
		(ratio * 1000.0).round().min(f64::from(u32::MAX)) as u32
	} else {
		0
	}
}

/// One client's transfers as one read listed them, and the finished ones as the space checks
/// read them.
#[derive(Debug, Clone)]
pub struct Listing {
	pub client: String,
	pub transfers: Vec<Transfer>,
	pub records: Vec<TransferRecord>,
	/// The lowercase hashes of the finished transfers whose files were not read: past the
	/// budget, or the client did not give them.
	pub unread: BTreeSet<String>,
}

/// What one read of every client gave.
#[derive(Debug, Clone, Default)]
pub struct Listed {
	pub listings: Vec<Listing>,
	/// The clients that did not answer.
	pub unanswered: BTreeSet<String>,
	/// Whether every client and every file list read answered.
	pub whole: bool,
}

impl Listed {
	/// Whether `hash`, named on `client` or on any client when `None`, may be a finished
	/// download this read could not look into.
	fn hides(&self, client: Option<&str>, hash: &str) -> bool {
		let on = |name: &str| client.is_none_or(|client| client == name);
		self.unanswered.iter().any(|name| on(name))
			|| self.listings.iter().any(|listing| {
				on(&listing.client) && listing.unread.contains(&hash.to_ascii_lowercase())
			})
	}
}

/// How a listing reads the clients.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Read {
	/// As the clients' tentacles keep them, for a pass that only reports.
	Kept,
	/// From the clients themselves, past anything kept, for a check that a write rests on.
	Live,
}

/// Every client's transfers, and the files of up to `details` finished ones. A client that does
/// not answer is left out and named.
pub async fn list(
	context: &Context,
	shared: &Shared,
	(links, series): (&Links, &[StoredSeries]),
	details: usize,
	read_as: Read,
	now: i64,
) -> Listed {
	let series_named: Vec<(String, u64)> = series
		.iter()
		.map(|one| (words(&one.title), one.id))
		.collect();
	let mut listings = Vec::new();
	let mut read = 0;
	let mut whole = true;
	let mut unanswered = BTreeSet::new();

	for (client, download) in download_clients(context) {
		let listed = match read_as {
			Read::Kept => download.list(Instant::now() + READ).await,
			Read::Live => download.list_now(Instant::now() + READ).await,
		};
		let Ok(list) = listed else {
			whole = false;
			unanswered.insert(client);
			continue;
		};
		let mut records = Vec::new();
		let mut unread = BTreeSet::new();
		for transfer in &*list {
			let Some(hash) = TransferHash::parse(transfer.id.as_str()) else {
				continue;
			};
			let completed = transfer
				.completed
				.map(octarr_tentacles::time::Timestamp::as_millisecond);
			if completed.is_none() {
				continue;
			}
			if read >= details {
				unread.insert(hash.as_str().to_ascii_lowercase());
				continue;
			}
			read += 1;
			let Ok(detail) = download.detail(&transfer.id, Instant::now() + READ).await else {
				whole = false;
				unread.insert(hash.as_str().to_ascii_lowercase());
				continue;
			};
			let link = links
				.get(&(client.clone(), hash.as_str().to_owned()))
				.cloned()
				.unwrap_or_default();
			let save = transfer.save_path.clone().unwrap_or_default();
			let name_words = words(&transfer.name);
			let series_id = link.series.or_else(|| {
				series_named
					.iter()
					.filter(|(title, _)| {
						!title.is_empty() && name_words.starts_with(title.as_str())
					})
					.max_by_key(|(title, _)| title.len())
					.map(|(_, id)| *id)
			});
			records.push(TransferRecord {
				hash,
				name: transfer.name.clone(),
				category: transfer.category.clone().unwrap_or_default(),
				completed_at: completed.map(timestamp),
				seeding_for: completed
					.and_then(|at| u64::try_from(now - at).ok())
					.map_or(Duration::ZERO, Duration::from_millis),
				ratio_permille: transfer.ratio.map_or(0, permille),
				queue_referenced: !link.items.is_empty(),
				series: series_id,
				files: detail
					.files
					.iter()
					.map(|file| {
						let path = format!("{}/{}", save.trim_end_matches('/'), file.name);
						let local = shared.settings().local_path(&path);
						let seen = stat(local.as_deref());
						TransferFile {
							episodes: episodes_named(&file.name),
							size: seen.map_or(file.size, |(size, _, _)| size),
							link_count: seen.map_or(0, |(_, links, _)| links),
							file_id: seen.map(|(_, _, id)| id),
							path,
						}
					})
					.collect(),
			});
		}
		listings.push(Listing {
			client,
			transfers: Vec::clone(&list),
			records,
			unread,
		});
	}

	Listed {
		listings,
		unanswered,
		whole,
	}
}

/// One file of an item: `(app, kind, episode or movie id, file id)`.
type FileOf<'a> = (&'a str, &'a str, u64, u64);

/// The one download of `candidates`, on whichever client holds it, that a library file of
/// `size`, `found` on disk as `file_id`, with `episodes`, came from: the one holding the same file
/// on disk, or else a file of the same size and episodes. Every client is weighed at once, so two
/// clients that each hold one that fits make the file's source unknown rather than both of them,
/// and a size alone proves nothing while another of `candidates` could not be looked into.
/// `None` when no download, or more than one, fits; the order the queue named them in plays no
/// part.
fn source_of<'a>(
	candidates: &[(Option<String>, String)],
	listed: &'a Listed,
	(size, file_id, episodes): (u64, Option<FileId>, &[EpisodeNumber]),
) -> Option<(&'a str, &'a TransferHash)> {
	let named: Vec<(&str, &TransferRecord)> = listed
		.listings
		.iter()
		.flat_map(|listing| {
			candidates
				.iter()
				.filter(|(from, _)| from.as_deref().is_none_or(|from| from == listing.client))
				.filter_map(|(_, hash)| {
					listing
						.records
						.iter()
						.find(|record| record.hash.as_str().eq_ignore_ascii_case(hash))
						.map(|record| (listing.client.as_str(), record))
				})
		})
		.collect();
	let same_file: BTreeSet<(&str, &TransferHash)> = named
		.iter()
		.filter(|(_, record)| {
			file_id.is_some()
				&& record
					.files
					.iter()
					.any(|one| one.file_id.is_some() && one.file_id == file_id)
		})
		.map(|(client, record)| (*client, &record.hash))
		.collect();
	let unseen = candidates
		.iter()
		.any(|(from, hash)| listed.hides(from.as_deref(), hash));
	let fits: BTreeSet<(&str, &TransferHash)> = if !same_file.is_empty() {
		same_file
	} else if unseen {
		BTreeSet::new()
	} else {
		named
			.iter()
			.filter(|(_, record)| {
				record
					.files
					.iter()
					.any(|one| one.size == size && one.episodes == episodes)
			})
			.map(|(client, record)| (*client, &record.hash))
			.collect()
	};

	let mut fits = fits.into_iter();
	match (fits.next(), fits.next()) {
		(Some(one), None) => Some(one),
		_ => None,
	}
}

/// The library as the space checks of `client` see it, with what every client gave at hand.
/// A file that should be visible from here and is not on disk is no longer in the library. Each
/// file names the download it came from when that is one of `client`'s, told apart by what is on
/// disk from every other the arr's queue named for its item before the import.
#[must_use]
pub fn library(
	client: &str,
	files: &[ArrFile],
	seen: &[SeenFile],
	outcomes: &Outcomes,
	listed: &Listed,
) -> Vec<LibraryEntry> {
	let sources: BTreeMap<FileOf<'_>, &[(Option<String>, String)]> = seen
		.iter()
		.filter(|row| !row.sources.is_empty())
		.map(|row| {
			(
				(
					row.app.as_str(),
					row.kind.as_str(),
					row.owner_id,
					row.file_id,
				),
				row.sources.as_slice(),
			)
		})
		.collect();

	files
		.iter()
		.filter_map(|file| {
			let local = outcomes.settings.local_path(&file.path);
			let found = stat(local.as_deref());
			if local.is_some() && found.is_none() {
				return None;
			}
			let episodes = file.number.map_or_else(Vec::new, |(season, episode)| {
				vec![EpisodeNumber::new(season, episode)]
			});
			let size = found.map_or(file.size, |(size, _, _)| size);
			let file_id = found.map(|(_, _, id)| id);
			let source = sources
				.get(&(
					file.app.as_str(),
					file.kind.as_str(),
					file.owner_id,
					file.file_id,
				))
				.and_then(|candidates| source_of(candidates, listed, (size, file_id, &episodes)))
				.filter(|(from, _)| *from == client)
				.map(|(_, hash)| hash.clone());
			Some(LibraryEntry {
				path: file.path.clone(),
				size: file.size,
				link_count: found.map_or(1, |(_, links, _)| links),
				file_id,
				source,
				series: file.series_id,
				episodes,
			})
		})
		.collect()
}

/// Whether the storage the clients write to is there, by the sentinel when one is set.
#[must_use]
pub fn storage(shared: &Shared) -> StorageSentinel {
	match shared.settings().sentinel.as_deref() {
		Some(sentinel) if !sentinel.exists() => StorageSentinel::Missing,
		_ => StorageSentinel::Present,
	}
}

/// Each client's space report, on its own transfers only. Another client's finished transfers
/// count as packs that may have replaced one of its own, never as one of its own.
#[must_use]
pub fn reports(
	listed: &Listed,
	files: &[ArrFile],
	seen: &[SeenFile],
	outcomes: &Outcomes,
	storage: StorageSentinel,
	now: i64,
) -> Vec<(String, ReclaimReport)> {
	let listings = &listed.listings;
	listings
		.iter()
		.map(|listing| {
			let own: BTreeSet<&TransferHash> =
				listing.records.iter().map(|record| &record.hash).collect();
			let records: Vec<TransferRecord> = listing
				.records
				.iter()
				.cloned()
				.chain(
					listings
						.iter()
						.filter(|other| other.client != listing.client)
						.flat_map(|other| other.records.iter())
						.filter(|record| !own.contains(&record.hash))
						.cloned(),
				)
				.collect();
			let library = library(&listing.client, files, seen, outcomes, listed);
			let mut report = reclaimable_space(
				&records,
				&LibraryIndex::new(&library),
				&SpacePolicy::default(),
				storage,
				timestamp(now),
			);
			report
				.candidates
				.retain(|candidate| own.contains(&candidate.hash));
			report.held.retain(|(hash, _)| own.contains(hash));
			report.copies.retain(|copy| own.contains(&copy.hash));
			(listing.client.clone(), report)
		})
		.collect()
}

/// A slow transfer, the faster transfer of the same items that would take its place, and the
/// offer.
#[derive(Debug, Clone)]
pub struct Swap {
	pub client: String,
	pub replacement_client: String,
	pub replacement: TransferHash,
	pub proposal: SwapProposal,
}

const fn unfinished(transfer: &Transfer) -> bool {
	transfer.completed.is_none()
		&& matches!(
			transfer.state,
			TransferState::Downloading | TransferState::Stalled
		)
}

/// The items the queue links to a transfer, each with the arr that has it.
fn items(link: Option<&TransferLinks>) -> BTreeSet<&ItemOf> {
	link.map_or_else(BTreeSet::new, |link| link.arr_items.iter().collect())
}

/// The swaps on offer: each unfinished transfer watched long enough, too slow to finish in time,
/// next to a transfer the arr grabbed for the same items that would finish well before it. Gives
/// the transfers to keep watching too, with when each was first seen and how much it had then.
#[must_use]
pub fn swaps(
	listings: &[Listing],
	links: &Links,
	watched: &Watched,
	now: i64,
) -> (Vec<Swap>, Watched) {
	let mut next = Watched::new();
	let mut found = Vec::new();

	for listing in listings {
		for transfer in listing.transfers.iter().filter(|one| unfinished(one)) {
			let Some(hash) = TransferHash::parse(transfer.id.as_str()) else {
				continue;
			};
			let key = (listing.client.clone(), hash.as_str().to_owned());
			let (since, downloaded) = watched
				.get(&key)
				.copied()
				.unwrap_or((now, transfer.downloaded));
			next.insert(key.clone(), (since, downloaded));
			let wanted = items(links.get(&key));
			if wanted.is_empty() {
				continue;
			}

			// The others an arr grabbed for every one of the same items, that are getting data: one
			// that would leave an item without a download is no replacement
			let mut others: Vec<(String, TransferHash, Alternative)> = Vec::new();
			for other_listing in listings {
				for other in &other_listing.transfers {
					let Some(other_hash) = TransferHash::parse(other.id.as_str()) else {
						continue;
					};
					let other_key = (other_listing.client.clone(), other_hash.as_str().to_owned());
					if other_key == key
						|| !matches!(
							other.state,
							TransferState::Downloading
								| TransferState::Seeding
								| TransferState::Completed
						)
						|| !wanted.is_subset(&items(links.get(&other_key)))
					{
						continue;
					}
					others.push((
						other_listing.client.clone(),
						other_hash,
						Alternative {
							title: other.name.clone(),
							size: other.size,
							seeders: other.seeds.unwrap_or(0),
							quality_rank: 0,
							// The arr grabbed it: its profile and rules took it
							approved: true,
						},
					));
				}
			}
			if others.is_empty() {
				continue;
			}

			let observed = u64::try_from(now - since).unwrap_or(0);
			let gained = transfer.downloaded.saturating_sub(downloaded);
			let download = ActiveDownload {
				hash: hash.clone(),
				name: transfer.name.clone(),
				size: transfer.size,
				downloaded: transfer.downloaded,
				connected_seeds: transfer.seeds.unwrap_or(0),
				average_speed: gained.checked_div(observed / 1000).unwrap_or(0),
				observed_for: Duration::from_millis(observed),
				quality_rank: 0,
			};
			let alternatives: Vec<Alternative> =
				others.iter().map(|(_, _, one)| one.clone()).collect();
			let Some(proposal) = slow_swarm(&download, &alternatives, &SwarmPolicy::default())
			else {
				continue;
			};
			if let Some((client, replacement, _)) = others
				.into_iter()
				.find(|(_, _, one)| *one == proposal.alternative)
			{
				found.push(Swap {
					client: listing.client.clone(),
					replacement_client: client,
					replacement,
					proposal,
				});
			}
		}
	}

	(found, next)
}

/// One row of an arr's queue as read now.
struct QueueRow {
	app: String,
	kind: &'static str,
	/// The lowercase download id.
	download: String,
	/// The download client the arr names for it, in the arr's own words.
	client: Option<String>,
	owner: Option<u64>,
}

/// Every row of every arr's queue that names a download, read from the arrs themselves. `None`
/// when an arr's queue can't be read whole.
async fn queue_rows(context: &Context) -> Option<Vec<QueueRow>> {
	let apps = context.latest_apps();
	let mut rows = Vec::new();
	let owner = |id: Option<i64>| id.and_then(|one| u64::try_from(one).ok());
	for sonarr in apps.all::<Sonarr>() {
		let queue = sonarr.client.queue_now(Instant::now() + READ).await.ok()?;
		if queue.shift_seen {
			return None;
		}
		rows.extend(queue.records.iter().filter_map(|record| {
			Some(QueueRow {
				app: sonarr.name.to_string(),
				kind: "episode",
				download: record.download_id.as_deref()?.to_ascii_lowercase(),
				client: record.download_client.clone(),
				owner: owner(record.episode_id),
			})
		}));
	}
	for radarr in apps.all::<Radarr>() {
		let queue = radarr.client.queue_now(Instant::now() + READ).await.ok()?;
		if queue.shift_seen {
			return None;
		}
		rows.extend(queue.records.iter().filter_map(|record| {
			Some(QueueRow {
				app: radarr.name.to_string(),
				kind: "movie",
				download: record.download_id.as_deref()?.to_ascii_lowercase(),
				client: record.download_client.clone(),
				owner: owner(record.movie_id),
			})
		}));
	}
	Some(rows)
}

/// The lowercase download ids every arr's queue names now, read from the arrs themselves. `None`
/// when an arr's queue can't be read whole.
pub async fn queued(context: &Context) -> Option<BTreeSet<String>> {
	Some(
		queue_rows(context)
			.await?
			.into_iter()
			.map(|row| row.download)
			.collect(),
	)
}

/// What the arrs' queues link each download to now, by the client that holds it.
#[derive(Debug, Default)]
pub struct QueuedOn {
	/// By client and lowercase download id, each item with the arr that has it.
	pub items: BTreeMap<(String, String), BTreeSet<ItemOf>>,
	/// The lowercase download ids of the rows that could not be tied to one client.
	pub unplaced: BTreeSet<String>,
}

/// A client's name as an arr may write it: letters and digits only, in lowercase.
fn plain(name: &str) -> String {
	name.chars()
		.filter(char::is_ascii_alphanumeric)
		.map(|c| c.to_ascii_lowercase())
		.collect()
}

/// Which of the clients called `names` a queue row's `written` client is.
enum Named<'a> {
	/// This one: by its name as it is, or as the only one whose name it is written loosely.
	One(&'a str),
	/// More than one whose name it is written loosely: no telling which.
	Several,
	/// None of them.
	Unknown,
}

fn named<'a>(names: &[&'a str], written: &str) -> Named<'a> {
	if let Some(exact) = names.iter().find(|name| **name == written) {
		return Named::One(exact);
	}
	let key = plain(written);
	if key.is_empty() {
		return Named::Unknown;
	}
	let mut alike = names.iter().filter(|name| plain(name) == key);
	match (alike.next(), alike.next()) {
		(Some(one), None) => Named::One(one),
		(Some(_), Some(_)) => Named::Several,
		(None, _) => Named::Unknown,
	}
}

/// Every arr's queue and every client's list, read from the apps themselves, and each queue row
/// tied to the client holding its download. A row that names one of the clients here belongs to
/// that one only, by its exact name first; one whose name fits more than one belongs to none;
/// one that names none of them belongs to the one client that holds its download, if just one
/// does. `None` when an arr or a client can't be read.
pub async fn queued_on(context: &Context) -> Option<QueuedOn> {
	let rows = queue_rows(context).await?;
	let clients = download_clients(context);
	let mut holders: BTreeMap<String, Vec<&str>> = BTreeMap::new();
	let mut lists = Vec::new();
	for (name, client) in &clients {
		lists.push((
			name.as_str(),
			client.list_now(Instant::now() + READ).await.ok()?,
		));
	}
	for (name, list) in &lists {
		for transfer in list {
			holders
				.entry(transfer.id.as_str().to_ascii_lowercase())
				.or_default()
				.push(name);
		}
	}

	let configured: Vec<&str> = clients.iter().map(|(name, _)| name.as_str()).collect();
	let mut queued = QueuedOn::default();
	for row in rows {
		let held = holders.get(&row.download).map_or(&[][..], Vec::as_slice);
		let written = row
			.client
			.as_deref()
			.map_or(Named::Unknown, |written| named(&configured, written));
		let place = match (written, held) {
			(Named::One(client), _) => held.iter().find(|one| **one == client),
			(Named::Unknown, [one]) => Some(one),
			(Named::Several | Named::Unknown, _) => None,
		};
		match place {
			Some(client) => {
				let items = queued
					.items
					.entry(((*client).to_owned(), row.download))
					.or_default();
				if let Some(owner) = row.owner {
					items.insert((row.app, row.kind.to_owned(), owner));
				}
			}
			None => {
				queued.unplaced.insert(row.download);
			}
		}
	}
	Some(queued)
}
