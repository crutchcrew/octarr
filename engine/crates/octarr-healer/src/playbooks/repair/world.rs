//! What the playbooks decide by: the queue rows with their causes, the transfers with their
//! clocks, the seasons and the clients, as one pass read them, and the owner's rules. Built from
//! the observe pass by [`World::of_pass`]; a test builds one by hand.

use std::collections::BTreeMap;

use octarr_tentacles::download::{Capabilities, TransferState};

use crate::cause::Cause;
use crate::diagnose::CoveragePolicy;
use crate::observe::model::{Library, QueueRead};
use crate::observe::pass::PassOutcome;
use crate::settings::Coverage;
use crate::state::ItemKey;

/// One hour, in milliseconds.
pub const HOUR_MS: i64 = 3_600_000;

/// The category that keeps a transfer out of every removal.
pub const PROTECTED: &str = "octarr-protected";

/// One queue row of an arr.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RowView {
	pub app: String,
	pub id: i64,
	pub series_id: Option<i64>,
	pub season: Option<i64>,
	pub episode_id: Option<i64>,
	pub movie_id: Option<i64>,
	pub title: Option<String>,
	pub download_id: Option<String>,
	/// The client and the transfer it is joined to.
	pub transfer: Option<(String, String)>,
	/// The cause the pass found for it.
	pub cause: Option<Cause>,
	/// Whether its item has a file already.
	pub has_file: bool,
	/// The indexer it came from.
	pub indexer: Option<String>,
	/// Its messages, as the arr gave them.
	pub messages: Vec<String>,
	pub first_seen_at: i64,
}

/// One transfer of a client, with the clocks the passes kept.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TransferView {
	pub client: String,
	pub id: String,
	pub name: String,
	pub state: Option<TransferState>,
	/// In thousandths.
	pub progress_permille: u16,
	pub size: u64,
	pub downloaded: u64,
	pub seeds: Option<u32>,
	pub private: Option<bool>,
	/// Whether it carries the owner's protected tag or category.
	pub protected: bool,
	pub added_at: Option<i64>,
	/// When it last downloaded anything.
	pub last_progress_at: Option<i64>,
	/// Since when it has been in its state.
	pub state_since: i64,
	pub queue_position: Option<u32>,
	/// Whether an arr's queue row carries it.
	pub joined: bool,
}

impl TransferView {
	/// A transfer as a pass read it, its place in the client's queue included: what a move is
	/// checked against and read back with.
	#[must_use]
	pub fn of_pass(transfer: &crate::observe::pass::TransferOutcome) -> Self {
		let record = &transfer.record;

		Self {
			client: transfer.client.clone(),
			id: record.id.clone(),
			name: record.name.clone(),
			state: Some(record.state),
			progress_permille: record.progress_permille,
			size: record.size,
			downloaded: record.downloaded,
			seeds: record.seeds,
			private: None,
			protected: record.category.as_deref() == Some(PROTECTED),
			added_at: record.added_at,
			last_progress_at: transfer.memory.last_progress_at,
			state_since: transfer.memory.state_since,
			queue_position: record.queue_position,
			joined: transfer.joined,
		}
	}

	/// Whether it is in a state that holds or wants an active slot.
	#[must_use]
	pub fn active(&self) -> bool {
		matches!(
			self.state,
			Some(TransferState::Downloading | TransferState::Stalled | TransferState::Metadata)
		)
	}

	/// Whether it still downloads: never redundant, whatever the library holds.
	#[must_use]
	pub fn still_downloading(&self) -> bool {
		self.progress_permille < 1000
			&& matches!(
				self.state,
				Some(
					TransferState::Downloading
						| TransferState::Queued
						| TransferState::Metadata
						| TransferState::Checking
						| TransferState::Moving
				)
			)
	}
}

/// One season of a series.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SeasonView {
	pub app: String,
	pub series_id: i64,
	pub number: i64,
	pub monitored: bool,
	pub aired: u32,
	/// Aired episodes with no file in it while nobody monitors it.
	pub not_covered: u32,
	/// What its missing episodes would take on disk, estimated.
	pub estimated_bytes: u64,
	/// Whether the owner made a choice about this series' seasons.
	pub owner_choice: bool,
	/// Whether the series is set to "as requested".
	pub as_requested: bool,
}

/// One item an arr wants a search for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemView {
	pub app: String,
	pub key: ItemKey,
	pub series_id: Option<i64>,
	pub season: Option<i64>,
	/// Its number in its season.
	pub number: Option<i64>,
	pub episode_id: Option<i64>,
	pub movie_id: Option<i64>,
	/// It has no file.
	pub missing: bool,
	/// Its file is below the profile's cutoff, and nobody searched since it was imported.
	pub upgrade: bool,
	pub due_at: Option<i64>,
	/// The cause the pass found for it.
	pub cause: Option<Cause>,
}

/// One download client.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ClientView {
	pub name: String,
	/// Whether the last read of it was whole and fresh.
	pub reachable: bool,
	pub capabilities: Option<Capabilities>,
	pub free_space: Option<u64>,
}

/// The owner's rules the playbooks keep to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rules {
	/// How long a torrent goes without progress and seeds before it is dead.
	pub dead_after_ms: i64,
	/// How long a torrent may wait for its metadata while active.
	pub metadata_after_ms: i64,
	/// How many bad observations in a row a removal for a dead torrent needs.
	pub strikes: u32,
	/// Anything younger is exempt from every removal but a dangerous payload's.
	pub young_ms: i64,
	/// The tag or category that exempts a transfer from removal.
	pub protected: String,
	/// What to do with aired seasons nobody monitors.
	pub coverage: CoveragePolicy,
	/// The most one season monitored on its own may take on disk.
	pub season_size_cap: u64,
	/// The free space below which nothing new is grabbed.
	pub disk_floor: u64,
	/// How many transfers in error at once make it a storage incident.
	pub storage_incident: usize,
	/// How long an active transfer may go without progress before it gives its slot up.
	pub idle_slot_ms: i64,
	/// How often one release may be grabbed before it is a loop.
	pub loop_grabs: usize,
	/// How many seasons coverage monitors in one pass.
	pub seasons_per_pass: usize,
	/// How many transfers one pass moves in the queue.
	pub moves_per_pass: usize,
}

impl Rules {
	/// The rules with the owner's coverage default: unless they asked for every aired season,
	/// seasons nobody monitors are only reported.
	#[must_use]
	pub fn covered_as(coverage: &Coverage) -> Self {
		Self {
			coverage: if coverage.all_aired {
				CoveragePolicy::AllAired
			} else {
				CoveragePolicy::AsRequested
			},
			..Self::default()
		}
	}
}

impl Default for Rules {
	fn default() -> Self {
		Self {
			dead_after_ms: 12 * HOUR_MS,
			metadata_after_ms: 2 * HOUR_MS,
			strikes: 3,
			young_ms: 2 * HOUR_MS,
			protected: PROTECTED.to_owned(),
			coverage: CoveragePolicy::AllAired,
			season_size_cap: 60_000_000_000,
			disk_floor: 50_000_000_000,
			storage_incident: 3,
			idle_slot_ms: HOUR_MS,
			loop_grabs: 3,
			seasons_per_pass: 1,
			moves_per_pass: 3,
		}
	}
}

/// Everything one pass of the playbooks reads.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct World {
	pub now: i64,
	pub rows: Vec<RowView>,
	pub transfers: Vec<TransferView>,
	pub seasons: Vec<SeasonView>,
	pub clients: Vec<ClientView>,
	/// What the arrs want searched.
	pub items: Vec<ItemView>,
	/// Whether something the playbooks depend on is down: the VPN, a client, the network. No
	/// strike counts meanwhile.
	pub outage: bool,
	/// The arr each series and movie is in, and whether any of its episodes has a file.
	pub series_with_files: BTreeMap<(String, i64), bool>,
}

impl World {
	/// The transfer a row carries.
	#[must_use]
	pub fn transfer_of(&self, row: &RowView) -> Option<&TransferView> {
		let (client, id) = row.transfer.as_ref()?;

		self.transfers
			.iter()
			.find(|transfer| transfer.client == *client && transfer.id.eq_ignore_ascii_case(id))
	}

	/// The client called `name`.
	#[must_use]
	pub fn client(&self, name: &str) -> Option<&ClientView> {
		self.clients.iter().find(|client| client.name == name)
	}

	/// Marks the seasons of the shows the owner set to "as requested" or chose themselves:
	/// nothing is monitored for either, and one the owner chose is not reported either.
	#[must_use]
	pub fn covered_as(mut self, coverage: &Coverage) -> Self {
		for season in &mut self.seasons {
			let show = (season.app.clone(), season.series_id);
			season.as_requested |= coverage.as_requested.contains(&show);
			season.owner_choice |= coverage.keep.contains(&show);
		}

		self
	}

	/// The world of one observe pass: its rows and causes, its transfers and their clocks, the
	/// seasons of the library, and the clients as the queue read found them.
	#[must_use]
	#[expect(
		clippy::too_many_lines,
		reason = "a field-by-field copy of what one pass found, with no branching worth a function"
	)]
	pub fn of_pass(outcome: &PassOutcome, library: &Library, queue: &QueueRead) -> Self {
		let mut world = Self {
			now: outcome.now,
			..Self::default()
		};

		for row in &outcome.rows {
			let record = &row.row.record;
			let has_file = library.apps.iter().any(|app| {
				app.name == row.row.app
					&& (record.episode_id.is_some_and(|id| {
						app.episodes
							.iter()
							.any(|episode| episode.id == id && episode.has_file)
					}) || record.movie_id.is_some_and(|id| {
						app.movies
							.iter()
							.any(|movie| movie.id == id && movie.has_file)
					}))
			});

			world.rows.push(RowView {
				app: row.row.app.clone(),
				id: record.id,
				series_id: record.series_id,
				season: record.season,
				episode_id: record.episode_id,
				movie_id: record.movie_id,
				title: record.title.clone(),
				download_id: record.download_id.clone(),
				transfer: row.row.transfer.clone(),
				cause: row.cause,
				has_file,
				indexer: None,
				messages: record.messages.clone(),
				first_seen_at: row.first_seen_at,
			});
		}

		world
			.transfers
			.extend(outcome.transfers.iter().map(TransferView::of_pass));

		for item in &outcome.items {
			let Some(app) = library.apps.iter().find(|app| app.name == item.app) else {
				continue;
			};
			let episode = item
				.episode_id
				.and_then(|id| app.episodes.iter().find(|episode| episode.id == id));
			let upgrade = item.cause == Some(Cause::UpgradeNeverSearched);

			if item.state.is_none() || !(item.missing || upgrade) {
				continue;
			}

			world.items.push(ItemView {
				app: item.app.clone(),
				key: item.key,
				series_id: item.series_id,
				season: item.season,
				number: episode.map(|episode| episode.number),
				episode_id: item.episode_id,
				movie_id: item.movie_id,
				missing: item.missing,
				upgrade,
				due_at: item.due_at,
				cause: item.cause,
			});
		}

		for app in &library.apps {
			for series in &app.series {
				let any_file = app
					.episodes
					.iter()
					.any(|episode| episode.series_id == series.id && episode.has_file);
				world
					.series_with_files
					.insert((app.name.clone(), series.id), any_file);
			}
		}

		for (app, seasons) in &outcome.seasons {
			for season in seasons {
				world.seasons.push(SeasonView {
					app: app.clone(),
					series_id: season.series_id,
					number: season.number,
					monitored: season.monitored,
					aired: season.aired,
					not_covered: season.not_covered,
					estimated_bytes: u64::from(season.not_covered).saturating_mul(1_500_000_000),
					owner_choice: false,
					as_requested: false,
				});
			}
		}

		for client in &queue.clients {
			world.clients.push(ClientView {
				name: client.name.clone(),
				reachable: client.transfers.is_some() && client.stale_since.is_none(),
				capabilities: None,
				free_space: None,
			});
		}

		world.outage = world.clients.iter().any(|client| !client.reachable)
			|| outcome
				.health
				.iter()
				.any(|health| health.vpn && health.reach != crate::observe::model::Reach::Up);
		world
	}
}
