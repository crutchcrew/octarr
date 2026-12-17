//! One reconcile pass, as pure logic: what was read goes in with the clocks of the last pass,
//! and out come every item's state and whether it is overdue, the queue joined to its transfers,
//! the coverage of every season, the incidents, and the clocks for the next pass.
//!
//! The steps, in order: [`correlate`] the queue with the transfers, build one
//! [`ItemObservation`] per episode and movie from the library, the queue row and the transfer,
//! [`derive`](crate::state::derive) its state and assess its budget, [`classify`] the messages on
//! its queue row, then hand everything to [`diagnose`] and [`reconcile`] the incidents.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Duration;

use octarr_core::apps::Kind;
use octarr_tentacles::download::TransferState as ClientState;

use super::correlate::{Correlation, Link, Row, correlate};
use super::inspect::DownloadFacts;
use super::model::{
	EpisodeRecord, FileRecord, Library, LibraryApp, MediaListing, MovieRecord, QueueRead, Reach,
	Reads, TransferRecord,
};
use crate::cause::Cause;
use crate::classify::{self, App, Facts, Message, Origin, Source};
use crate::diagnose::{
	self, Download, Incident, IncidentState, IndexerStatus, ItemInput, Observation, Policy,
	SeasonCoverage, SeriesCoverage, Service, ServiceHealth, Storage, SystemSnapshot,
	UnknownSighting,
};
use crate::state::{
	Budgets, Fact, FileObservation, ItemKey, ItemObservation, ItemState, Listing, Progress,
	QueueObservation, QueueStatus, Schedule, SearchObservation, SearchOutcome, Timestamp,
	TrackedState, TrackedStatus, TransferObservation, TransferState, is_missing,
};

/// What healer remembers of an item from one pass to the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ItemMemory {
	pub first_seen_at: i64,
	pub state: Option<ItemState>,
	/// When healer first saw the item in its current state.
	pub state_since: i64,
	/// When healer first saw the item with a file.
	pub file_since: Option<i64>,
	/// When healer first saw the item listed by a media server.
	pub listed_since: Option<i64>,
}

/// What healer remembers of a transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferMemory {
	pub first_seen_at: i64,
	pub state: ClientState,
	pub state_since: i64,
	pub downloaded: u64,
	pub last_progress_at: Option<i64>,
	pub starved_since: Option<i64>,
}

/// What healer remembers of a queue row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowMemory {
	pub first_seen_at: i64,
	pub absent_reads: u32,
}

/// Everything a pass hands to the next.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Memory {
	pub items: HashMap<ItemKey, ItemMemory>,
	pub transfers: HashMap<(String, String), TransferMemory>,
	pub rows: HashMap<(String, i64), RowMemory>,
	/// The incidents on record, active ones and those resolved by the last pass.
	pub incidents: Vec<Incident>,
	/// How each app last answered, for the apps this pass did not ask.
	pub health: BTreeMap<String, super::model::AppHealth>,
	/// How many items had a file at the last pass.
	pub with_file: Option<u64>,
}

/// What a pass reads besides the library and the queue.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Surroundings {
	/// What each finished download holds, by client and transfer id.
	pub downloads: HashMap<(String, String), DownloadFacts>,
	/// Whether the storage's sentinel file is there.
	pub sentinel: Fact<bool>,
	/// The names of the configured apps.
	pub configured: BTreeSet<String>,
}

/// One item as the pass left it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemOutcome {
	pub key: ItemKey,
	pub app: String,
	/// The app's own ids.
	pub series_id: Option<i64>,
	pub season: Option<i64>,
	pub episode_id: Option<i64>,
	pub movie_id: Option<i64>,
	/// `None` for an item nobody monitors.
	pub state: Option<ItemState>,
	/// Whether the app lists it as wanted and missing.
	pub missing: bool,
	pub overdue: bool,
	pub cause: Option<Cause>,
	pub incident: Option<String>,
	pub explanation: String,
	pub due_at: Option<i64>,
	pub deadline_at: Option<i64>,
	pub first_seen_at: i64,
	pub state_since: i64,
	pub last_progress_at: Option<i64>,
	/// Whether this pass read the item's app in full; `false` while its last read stands in.
	pub observed: bool,
	/// Whether the app's own wanted list holds the item.
	pub wanted: Option<bool>,
}

/// A season with what its episodes add up to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SeasonOutcome {
	pub series_id: i64,
	pub number: i64,
	pub monitored: bool,
	pub episodes: u32,
	pub aired: u32,
	pub present: u32,
	pub missing: u32,
	pub queued: u32,
	/// Aired episodes with no file in a season nobody monitors.
	pub not_covered: u32,
	pub not_due: u32,
	pub overdue: u32,
}

/// A queue row with its join and its cause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowOutcome {
	pub row: Row,
	pub first_seen_at: i64,
	/// The cause of the item it carries, or the ghost cause for a ghost.
	pub cause: Option<Cause>,
}

/// A transfer with its clocks.
#[derive(Debug, Clone, PartialEq)]
pub struct TransferOutcome {
	pub client: String,
	pub record: TransferRecord,
	pub memory: TransferMemory,
	pub joined: bool,
}

/// The numbers of a pass.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Counts {
	/// Tracked items, by state.
	pub by_state: BTreeMap<&'static str, u64>,
	pub items: u64,
	pub missing: u64,
	pub overdue: u64,
	/// Overdue items no detector explains.
	pub unexplained: u64,
	pub not_covered: u64,
	pub seasons_unmonitored: u64,
	/// Open incidents, by cause id.
	pub incidents: BTreeMap<&'static str, u64>,
	pub incidents_open: u64,
	pub unknown_messages: u64,
	pub queue_rows: u64,
	pub ghosts: u64,
	pub unknown_series: u64,
	pub transfers: u64,
	/// Items healer counts as missing that the app does not, and the other way round.
	pub missing_mismatch: u64,
	/// Approved requests of a request manager.
	pub requests: u64,
	/// Approved requests no library holds.
	pub requests_unmatched: u64,
	/// Sources whose last complete read stands in for one that failed.
	pub stale_sources: u64,
}

/// What one pass found.
#[derive(Debug, Clone, PartialEq)]
pub struct PassOutcome {
	pub now: i64,
	pub items: Vec<ItemOutcome>,
	/// By app name.
	pub seasons: BTreeMap<String, Vec<SeasonOutcome>>,
	pub rows: Vec<RowOutcome>,
	pub transfers: Vec<TransferOutcome>,
	/// Every incident on record after the pass, the ones it resolved included.
	pub incidents: Vec<Incident>,
	pub unknown: Vec<UnknownSighting>,
	pub health: Vec<super::model::AppHealth>,
	pub counts: Counts,
	/// Whether every app answered every read, and no source is stale.
	pub complete: bool,
	/// The clocks for the next pass.
	pub memory: Memory,
}

fn at(ms: i64) -> Timestamp {
	Timestamp::from_unix_seconds(ms.div_euclid(1000))
}

fn ms(at: Timestamp) -> i64 {
	at.as_unix_seconds().saturating_mul(1000)
}

fn queue_status(status: &str) -> Fact<QueueStatus> {
	Fact::Known(match status {
		"queued" | "fallback" => QueueStatus::Queued,
		"paused" => QueueStatus::Paused,
		"downloading" => QueueStatus::Downloading,
		"completed" => QueueStatus::Completed,
		"delay" => QueueStatus::Delayed,
		"downloadClientUnavailable" => QueueStatus::ClientUnavailable,
		"warning" => QueueStatus::Warning,
		"failed" => QueueStatus::Failed,
		_ => return Fact::Unknown,
	})
}

fn tracked_status(status: &str) -> Fact<TrackedStatus> {
	Fact::Known(match status {
		"ok" => TrackedStatus::Ok,
		"warning" => TrackedStatus::Warning,
		"error" => TrackedStatus::Error,
		_ => return Fact::Unknown,
	})
}

fn tracked_state(state: &str) -> Fact<TrackedState> {
	Fact::Known(match state {
		"downloading" => TrackedState::Downloading,
		"importPending" => TrackedState::ImportPending,
		"importBlocked" => TrackedState::ImportBlocked,
		"importing" => TrackedState::Importing,
		"imported" => TrackedState::Imported,
		"failedPending" => TrackedState::FailedPending,
		"failed" => TrackedState::Failed,
		"ignored" => TrackedState::Ignored,
		_ => return Fact::Unknown,
	})
}

const fn transfer_state(state: ClientState) -> Fact<TransferState> {
	Fact::Known(match state {
		ClientState::Queued => TransferState::Queued,
		ClientState::Metadata => TransferState::FetchingMetadata,
		ClientState::Downloading | ClientState::Moving => TransferState::Downloading,
		ClientState::Stalled => TransferState::Stalled,
		ClientState::Checking => TransferState::Checking,
		ClientState::Paused => TransferState::Paused,
		ClientState::Seeding | ClientState::Completed => TransferState::Completed,
		ClientState::Error => TransferState::Error,
		ClientState::MissingFiles => TransferState::MissingFiles,
		ClientState::Unknown => return Fact::Unknown,
	})
}

/// The service a kind of app is to the cause engine.
const fn service(kind: Kind) -> Option<Service> {
	match kind {
		Kind::Sonarr => Some(Service::Sonarr),
		Kind::Radarr => Some(Service::Radarr),
		Kind::Prowlarr => Some(Service::Prowlarr),
		Kind::QBittorrent | Kind::Transmission => Some(Service::DownloadClient),
		Kind::Jellyfin => Some(Service::MediaServer),
		Kind::Seerr => Some(Service::Requests),
		Kind::FlareSolverr => Some(Service::ChallengeProxy),
		Kind::Bazarr => Some(Service::Subtitles),
		Kind::Gluetun | Kind::Ntfy => None,
	}
}

fn service_reach(name: &str, reach: Reach) -> diagnose::Reach {
	match reach {
		Reach::Up | Reach::Unreadable => diagnose::Reach::Up,
		Reach::Unauthorized => diagnose::Reach::Rejected {
			status: 401,
			credential: format!("{name}.key"),
		},
		Reach::Timeout | Reach::ServerError | Reach::Unreachable => diagnose::Reach::Unreachable,
	}
}

/// The transfers this pass read, each with its clocks moved on from `before`.
fn transfer_clocks(
	read: &QueueRead,
	before: &HashMap<(String, String), TransferMemory>,
	joined: &BTreeSet<(String, String)>,
	now: i64,
) -> Vec<TransferOutcome> {
	let mut outcomes = Vec::new();

	for client in &read.clients {
		for record in client.transfers.iter().flatten() {
			let key = (client.name.clone(), record.id.clone());
			let progressed = |last: &TransferMemory| record.downloaded > last.downloaded;
			let memory = match before.get(&key) {
				// An older list moves no clock: what it says was said before
				Some(last) if client.carried => *last,
				Some(last) => {
					let moved = progressed(last);
					let starving = !moved
						&& record.seeds == Some(0)
						&& record.progress_permille < Progress::COMPLETE.permille();
					TransferMemory {
						first_seen_at: last.first_seen_at,
						state: record.state,
						state_since: if last.state == record.state {
							last.state_since
						} else {
							now
						},
						downloaded: record.downloaded,
						last_progress_at: if moved {
							Some(now)
						} else {
							last.last_progress_at
						},
						starved_since: if starving {
							Some(last.starved_since.unwrap_or(now))
						} else {
							None
						},
					}
				}
				None => TransferMemory {
					first_seen_at: now,
					state: record.state,
					state_since: now,
					downloaded: record.downloaded,
					last_progress_at: None,
					starved_since: None,
				},
			};
			outcomes.push(TransferOutcome {
				joined: joined.contains(&key),
				client: client.name.clone(),
				record: record.clone(),
				memory,
			});
		}
	}

	outcomes
}

/// What the pass knows about the queue rows and transfers of one item.
struct InFlight<'a> {
	row: Option<&'a RowOutcome>,
	transfer: Option<&'a TransferOutcome>,
}

/// The pieces every item is built from.
struct Context<'a> {
	now: i64,
	queue_read: &'a BTreeSet<String>,
	clients_read: bool,
	no_clients: bool,
	rows: HashMap<(String, i64, i64), Vec<&'a RowOutcome>>,
	transfers: HashMap<(String, String), &'a TransferOutcome>,
	downloads: &'a HashMap<(String, String), DownloadFacts>,
	budgets: &'a Budgets,
	memory: &'a Memory,
	media: Option<&'a MediaListing>,
}

impl Context<'_> {
	/// The row and transfer of the app's episode or movie `id`: a joined row before any other.
	fn in_flight(&self, app: &str, kind: i64, id: i64) -> InFlight<'_> {
		let rows = self.rows.get(&(app.to_owned(), kind, id));
		let row = rows.and_then(|rows| {
			rows.iter()
				.find(|row| row.row.link == Link::Joined)
				.or_else(|| rows.first())
				.copied()
		});
		let transfer = row
			.and_then(|row| row.row.transfer.as_ref())
			.and_then(|place| self.transfers.get(place))
			.copied();

		InFlight { row, transfer }
	}

	#[expect(
		clippy::too_many_arguments,
		reason = "What one item is seen with comes from as many places as it names"
	)]
	fn observe(
		&self,
		app: &LibraryApp,
		mut observation: ItemObservation,
		has_file: bool,
		file: Option<&FileRecord>,
		in_flight: &InFlight<'_>,
		last_search_at: Option<i64>,
		listed: Option<bool>,
	) -> ItemObservation {
		let remembered = self.memory.items.get(&observation.key);

		observation.media_server = match (self.media, listed) {
			(Some(_), Some(true)) => Fact::Known(Some(Listing {
				first_seen_at: Some(at(remembered
					.and_then(|memory| memory.listed_since)
					.unwrap_or(self.now))),
			})),
			// Only a listing read in full shows an item is not there
			(Some(media), Some(false)) if media.stale_since.is_none() => Fact::Known(None),
			_ => Fact::Unknown,
		};

		observation.file = if has_file {
			Fact::Known(Some(FileObservation {
				first_seen_at: Some(at(remembered
					.and_then(|memory| memory.file_since)
					.unwrap_or(self.now))),
				quality: Fact::Unknown,
				upgrade_wanted: file.map_or(Fact::Unknown, |file| Fact::Known(file.cutoff_unmet)),
			}))
		} else {
			Fact::Known(None)
		};

		observation.queue = match in_flight.row {
			Some(row) => Fact::Known(Some(QueueObservation {
				first_seen_at: Some(at(row.first_seen_at)),
				status: queue_status(&row.row.record.status),
				tracked_status: tracked_status(&row.row.record.tracked_status),
				tracked_state: tracked_state(&row.row.record.tracked_state),
				has_metadata: in_flight.transfer.map_or(Fact::Unknown, |transfer| {
					Fact::Known(transfer.record.state != ClientState::Metadata)
				}),
			})),
			None if self.queue_read.contains(&app.name) => Fact::Known(None),
			None => Fact::Unknown,
		};

		observation.transfer = match (in_flight.transfer, in_flight.row) {
			(Some(transfer), _) => Fact::Known(Some(TransferObservation {
				first_seen_at: Some(at(transfer.memory.first_seen_at)),
				state: transfer_state(transfer.record.state),
				state_since: Some(at(transfer.memory.state_since)),
				progress: Fact::Known(Progress::from_permille(transfer.record.progress_permille)),
				connected_seeds: transfer.record.seeds.map_or(Fact::Unknown, Fact::Known),
				last_progress_at: transfer.memory.last_progress_at.map(at),
				starved_since: transfer.memory.starved_since.map(at),
			})),
			(None, None) if self.clients_read || self.no_clients => Fact::Known(None),
			// A row whose transfer was not found, or a client that did not answer
			(None, _) => Fact::Unknown,
		};

		// No per-item search command is read before the planner exists. A search runs for
		// seconds, so its absence is the safe reading.
		observation.running_search = Fact::Known(None);
		observation.last_search = Fact::Known(last_search_at.map(|finished| {
			let finished = at(finished);
			SearchObservation {
				finished_at: finished,
				// An item that still has no file, no row and no transfer after its last search
				// found nothing it could take
				outcome: SearchOutcome::NothingFound,
				fruitless: 1,
				outcome_run: 1,
				outcome_since: Some(finished),
			}
		}));

		observation
	}

	/// The item's input to the cause engine, with what the queue row and the download add.
	fn input(
		&self,
		app: &LibraryApp,
		observation: &ItemObservation,
		in_flight: &InFlight<'_>,
	) -> ItemInput {
		let observation = *observation;
		let key = observation.key;
		let remembered = self.memory.items.get(&key);
		let now = at(self.now);
		// The budget counts from when healer first saw the item in the state it is in now
		let first = ItemInput::derive(observation, now, now, self.budgets);
		let state = first.derived.map(|derived| derived.state);
		let since = match remembered {
			Some(memory) if memory.state == state => memory.state_since,
			_ => self.now,
		};
		let mut input = ItemInput::derive(observation, at(since), now, self.budgets);

		if let Some(row) = in_flight.row {
			let record = &row.row.record;
			let facts = in_flight
				.row
				.and_then(|row| row.row.transfer.as_ref())
				.and_then(|place| self.downloads.get(place));
			input.download = Some(Download {
				id: record.download_id.clone().unwrap_or_default(),
				absent_reads: row.row.absent_reads,
				unknown_title: false,
				availability: None,
				link_count: facts.and_then(DownloadFacts::least_links),
				same_filesystem: Fact::Unknown,
				outside_root: Fact::Unknown,
			});
			input.inspection = facts.map(|facts| {
				facts.inspection(
					in_flight
						.transfer
						.and_then(|transfer| transfer.record.completed_at)
						.map(at),
				)
			});

			if !record.messages.is_empty() {
				let messages: Vec<Message<'_>> = record
					.messages
					.iter()
					.map(|text| Message::new(Source::QueueStatus, text))
					.collect();
				input.messages = Some(classify::classify(
					origin(app.kind),
					Facts {
						has_file: input
							.observation
							.file
							.known()
							.map_or(Fact::Unknown, |file| Fact::Known(file.is_some())),
					},
					&messages,
				));
			}
		}

		input
	}
}

const fn origin(kind: Option<Kind>) -> Origin {
	Origin {
		app: match kind {
			Some(Kind::Radarr) => App::Radarr,
			_ => App::Sonarr,
		},
		version: None,
	}
}

/// Where one item came from, to write it back.
struct Place {
	app: String,
	series_id: Option<i64>,
	season: Option<i64>,
	episode_id: Option<i64>,
	movie_id: Option<i64>,
	missing: bool,
	wanted: Option<bool>,
	observed: bool,
}

/// Row kinds, to find a row by the item it is for.
const EPISODE: i64 = 0;
const MOVIE: i64 = 1;

fn episode_observation(
	app: &LibraryApp,
	runtime: &HashMap<i64, (bool, i64, BTreeMap<i64, bool>)>,
	episode: &EpisodeRecord,
) -> ItemObservation {
	let key = app.episode_key(episode.series_id, episode.id);
	let (series_monitored, runtime, seasons) = runtime
		.get(&episode.series_id)
		.map_or((false, 0, None), |(monitored, runtime, seasons)| {
			(*monitored, *runtime, Some(seasons))
		});
	let season_monitored = seasons
		.and_then(|seasons| seasons.get(&episode.season))
		.copied()
		.unwrap_or(true);
	let mut observation = ItemObservation::new(
		key,
		Schedule::Episode {
			air_date: episode.air_date.map(at),
			runtime: Fact::Known(Duration::from_mins(u64::try_from(runtime).unwrap_or(0))),
		},
	);
	// An episode of a season nobody monitors is not an item, whatever its own flag says
	observation.monitored = Fact::Known(episode.monitored && season_monitored);
	observation.series_monitored = Fact::Known(series_monitored);
	observation
}

fn movie_observation(app: &LibraryApp, movie: &MovieRecord) -> ItemObservation {
	let mut observation = ItemObservation::new(
		app.movie_key(movie.id),
		Schedule::Movie {
			year: Fact::Known(i32::try_from(movie.year).unwrap_or(0)),
			minimum_availability: movie.minimum_availability,
			in_cinemas: movie.in_cinemas.map(at),
			digital_release: movie.digital_release.map(at),
			physical_release: movie.physical_release.map(at),
		},
	);
	observation.monitored = Fact::Known(movie.monitored);
	observation
}

/// The seasons of a Sonarr as the grid shows them.
fn seasons(
	app: &LibraryApp,
	items: &HashMap<ItemKey, (ItemOutcome, bool)>,
	now: i64,
) -> Vec<SeasonOutcome> {
	let mut outcomes: BTreeMap<(i64, i64), SeasonOutcome> = BTreeMap::new();

	for series in &app.series {
		for season in &series.seasons {
			outcomes.insert(
				(series.id, season.number),
				SeasonOutcome {
					series_id: series.id,
					number: season.number,
					monitored: series.monitored && season.monitored,
					..SeasonOutcome::default()
				},
			);
		}
	}

	let by_id: BTreeMap<_, _> = app
		.series
		.iter()
		.map(|series| (series.id, series))
		.collect();

	for episode in &app.episodes {
		let outcome = outcomes
			.entry((episode.series_id, episode.season))
			.or_insert(SeasonOutcome {
				series_id: episode.series_id,
				number: episode.season,
				monitored: true,
				..SeasonOutcome::default()
			});
		let series = by_id.get(&episode.series_id);
		let runtime = series.map_or(0, |s| s.runtime_minutes.max(0).saturating_mul(60_000));
		let aired = episode
			.air_date
			.is_some_and(|air| air.saturating_add(runtime) <= now);
		let key = app.episode_key(episode.series_id, episode.id);
		let item = items.get(&key);

		outcome.episodes += 1;
		outcome.aired += u32::from(aired);
		outcome.present += u32::from(episode.has_file);

		if let Some((item, queued)) = item {
			outcome.missing += u32::from(item.missing);
			outcome.queued += u32::from(*queued);
			outcome.overdue += u32::from(item.overdue);
			outcome.not_due += u32::from(item.state == Some(ItemState::NotDue));
		}

		let series_monitored = series.is_some_and(|s| s.monitored);
		if !outcome.monitored
			&& series_monitored
			&& episode.season > 0
			&& aired
			&& !episode.has_file
		{
			outcome.not_covered += 1;
		}
	}

	outcomes.into_values().collect()
}

/// The seasons of a Sonarr's monitored series with how many of their episodes have aired, for
/// the coverage finding.
fn coverage(app: &LibraryApp, now: i64) -> Vec<SeriesCoverage> {
	let mut aired: BTreeMap<(i64, i64), u32> = BTreeMap::new();

	for episode in &app.episodes {
		if episode.air_date.is_some_and(|air| air <= now) {
			*aired
				.entry((episode.series_id, episode.season))
				.or_default() += 1;
		}
	}

	app.series
		.iter()
		.filter(|series| series.monitored)
		.map(|series| SeriesCoverage {
			series: super::model::item_id(app.instance, series.id),
			owner_choice: false,
			seasons: series
				.seasons
				.iter()
				.map(|season| SeasonCoverage {
					number: u32::try_from(season.number).unwrap_or(0),
					aired_episodes: aired.get(&(series.id, season.number)).copied().unwrap_or(0),
					monitored: season.monitored,
				})
				.collect(),
		})
		.collect()
}

/// Whether every root folder of every library is reachable, once each app's list was read.
fn roots_accessible(library: &Library) -> Fact<bool> {
	let mut all = true;
	for app in &library.apps {
		match &app.roots {
			Some(roots) => all &= roots.iter().all(|root| root.accessible),
			None => return Fact::Unknown,
		}
	}
	Fact::Known(all)
}

/// The approved requests, and how many of them no library holds.
fn requests(library: &Library) -> (u64, u64) {
	let Some(read) = &library.requests else {
		return (0, 0);
	};
	let movies: BTreeSet<i64> = library
		.apps
		.iter()
		.flat_map(|app| app.movies.iter().map(|movie| movie.tmdb_id))
		.collect();
	let shows: BTreeSet<i64> = library
		.apps
		.iter()
		.flat_map(|app| app.series.iter().map(|series| series.tvdb_id))
		.collect();
	let approved = read.records.iter().filter(|request| request.approved);
	let (mut total, mut unmatched) = (0, 0);
	for request in approved {
		total += 1;
		let held = if request.movie {
			movies.contains(&request.tmdb_id)
		} else {
			request.tvdb_id.is_some_and(|id| shows.contains(&id))
		};
		unmatched += u64::from(!held);
	}
	(total, unmatched)
}

/// Whether the platform was read in full: every configured app was heard of, and every
/// Prowlarr held to it had its indexer list and statuses come with this read, each status
/// fresh. An indexer whose status stands in from an older read, or was never read, gives no
/// evidence that it recovered, so nothing of the platform resolves. Only a Prowlarr that is
/// not up and whose list did not come either is let off: none of its indexers recovers or is
/// found down while it is not up, and a VPN that took it down with the rest must still be seen
/// whole. One whose list came but whose statuses did not is held to it.
fn platform_complete(
	configured: &BTreeSet<String>,
	health: &BTreeMap<String, super::model::AppHealth>,
	library: &Library,
) -> bool {
	let held = |name: &str| {
		library.indexers_read.contains(name)
			|| health
				.get(name)
				.is_none_or(|one| service_reach(name, one.reach) == diagnose::Reach::Up)
	};
	configured.iter().all(|name| health.contains_key(name))
		&& library
			.prowlarrs
			.iter()
			.filter(|name| held(name))
			.all(|name| {
				library.indexers_read.contains(name) && library.statuses_read.contains(name)
			})
		&& library
			.indexers
			.iter()
			.filter(|indexer| held(&indexer.app))
			.all(|indexer| indexer.status_stale_since.is_none())
}

/// Whether some Prowlarr's indexers or statuses did not come in full with this read, so the
/// indexers known are not the whole set.
fn indexers_unread(library: &Library) -> bool {
	library
		.prowlarrs
		.iter()
		.any(|name| !library.indexers_read.contains(name) || !library.statuses_read.contains(name))
		|| library.indexers.iter().any(|indexer| !fresh(indexer))
}

/// Whether an indexer's status came from its own Prowlarr with this read.
fn fresh(indexer: &super::model::IndexerRecord) -> bool {
	indexer.status_read && indexer.status_stale_since.is_none()
}

/// How many sources stand on an older read because their own failed.
fn stale_sources(library: &Library, queue: &QueueRead) -> u64 {
	let library_apps = library
		.apps
		.iter()
		.filter(|app| app.stale_since.is_some() || app.wanted_stale_since.is_some())
		.count();
	let queues = queue
		.apps
		.iter()
		.filter(|app| app.stale_since.is_some())
		.count();
	let clients = queue
		.clients
		.iter()
		.filter(|client| client.stale_since.is_some())
		.count();
	let media = library
		.media
		.as_ref()
		.is_some_and(|media| media.stale_since.is_some());
	let requests = library
		.requests
		.as_ref()
		.is_some_and(|requests| requests.stale_since.is_some());
	// Each Prowlarr whose indexer statuses stand on an older read
	let statuses = library
		.indexers
		.iter()
		.filter(|indexer| indexer.status_stale_since.is_some())
		.map(|indexer| indexer.app.as_str())
		.collect::<BTreeSet<_>>()
		.len();

	u64::try_from(library_apps + queues + clients + statuses).unwrap_or(u64::MAX)
		+ u64::from(media)
		+ u64::from(requests)
}

/// Keeps the clocks of what a stale source held when no earlier read of it stood in: what it
/// did not show this pass is not gone.
fn keep_unread(next: &mut Memory, before: &Memory, library: &Library, queue: &QueueRead) {
	let unread: BTreeSet<(Kind, u32)> = library
		.apps
		.iter()
		.filter(|app| app.stale_since.is_some() && !app.carried)
		.filter_map(|app| app.kind.map(|kind| (kind, app.instance)))
		.collect();
	for (key, memory) in &before.items {
		if unread.contains(&super::carry::owner(*key)) {
			next.items.entry(*key).or_insert(*memory);
		}
	}

	let queues: BTreeSet<&str> = queue
		.apps
		.iter()
		.filter(|app| app.stale_since.is_some() && !app.carried)
		.map(|app| app.name.as_str())
		.collect();
	for (key, memory) in &before.rows {
		if queues.contains(key.0.as_str()) {
			next.rows.entry(key.clone()).or_insert(*memory);
		}
	}

	let clients: BTreeSet<&str> = queue
		.clients
		.iter()
		.filter(|client| client.stale_since.is_some() && !client.carried)
		.map(|client| client.name.as_str())
		.collect();
	for (key, memory) in &before.transfers {
		if clients.contains(key.0.as_str()) {
			next.transfers.entry(key.clone()).or_insert(*memory);
		}
	}
}

/// Runs one pass over what was read. `library` is the last full read, `queue` this minute's.
#[must_use]
#[expect(
	clippy::too_many_lines,
	reason = "One pass in its order; each step is a few lines and named where it starts"
)]
pub fn run(
	library: &Library,
	queue: &QueueRead,
	reads: &Reads,
	surroundings: &Surroundings,
	memory: &Memory,
	budgets: &Budgets,
	now: i64,
) -> PassOutcome {
	let policy = Policy::from_budgets(budgets);

	// 1. The queue against the transfers
	let absent: HashMap<(String, i64), u32> = memory
		.rows
		.iter()
		.map(|(key, row)| (key.clone(), row.absent_reads))
		.collect();
	let Correlation { rows, joined } = correlate(queue, &absent, policy.ghost_reads);
	let joined: BTreeSet<(String, String)> = joined.into_iter().collect();
	let transfers = transfer_clocks(queue, &memory.transfers, &joined, now);
	let mut row_outcomes: Vec<RowOutcome> = rows
		.into_iter()
		.map(|row| RowOutcome {
			first_seen_at: memory
				.rows
				.get(&(row.app.clone(), row.record.id))
				.map_or(now, |last| last.first_seen_at),
			cause: (row.link == Link::Ghost).then_some(Cause::GhostQueueRow),
			row,
		})
		.collect();

	// 2. Every item, observed and derived
	// A queue that could not be read in full proves nothing by what it lacks
	let queue_read: BTreeSet<String> = queue
		.apps
		.iter()
		.filter(|app| app.rows.is_some() && app.stale_since.is_none())
		.map(|app| app.name.clone())
		.collect();
	let context = Context {
		now,
		queue_read: &queue_read,
		clients_read: !queue.clients.is_empty()
			&& queue
				.clients
				.iter()
				.all(|client| client.transfers.is_some() && client.stale_since.is_none()),
		no_clients: queue.clients.is_empty(),
		rows: {
			let mut by_item: HashMap<(String, i64, i64), Vec<&RowOutcome>> = HashMap::new();
			for row in &row_outcomes {
				let record = &row.row.record;
				let target = match (record.episode_id, record.movie_id) {
					(Some(episode), _) => Some((EPISODE, episode)),
					(None, Some(movie)) => Some((MOVIE, movie)),
					(None, None) => None,
				};
				if let Some((kind, id)) = target {
					by_item
						.entry((row.row.app.clone(), kind, id))
						.or_default()
						.push(row);
				}
			}
			by_item
		},
		transfers: transfers
			.iter()
			.map(|transfer| {
				(
					(transfer.client.clone(), transfer.record.id.clone()),
					transfer,
				)
			})
			.collect(),
		downloads: &surroundings.downloads,
		budgets,
		memory,
		media: library.media.as_ref(),
	};

	let mut inputs = Vec::new();
	let mut places = Vec::new();
	let mut queued = Vec::new();
	let mut mismatch = 0_u64;

	for app in &library.apps {
		let files: HashMap<(super::model::FileKind, i64), &FileRecord> = app
			.files
			.iter()
			.map(|file| ((file.kind, file.id), file))
			.collect();
		let series: HashMap<i64, (bool, i64, BTreeMap<i64, bool>)> = app
			.series
			.iter()
			.map(|series| {
				(
					series.id,
					(
						series.monitored,
						series.runtime_minutes,
						series
							.seasons
							.iter()
							.map(|season| (season.number, season.monitored))
							.collect(),
					),
				)
			})
			.collect();
		let mut missing_here = BTreeSet::new();

		for episode in &app.episodes {
			let in_flight = context.in_flight(&app.name, EPISODE, episode.id);
			let base = episode_observation(app, &series, episode);
			let observation = context.observe(
				app,
				base,
				episode.has_file,
				files
					.get(&(super::model::FileKind::Episode, episode.file_id))
					.copied(),
				&in_flight,
				episode.last_search_at,
				episode.tvdb_id.and_then(|id| {
					library
						.media
						.as_ref()
						.map(|media| media.episodes.contains(&id))
				}),
			);
			let derived = is_missing(&observation, at(now));
			if derived {
				missing_here.insert(episode.id);
			}
			let wanted = app
				.wanted_missing
				.as_ref()
				.map(|listed| listed.contains(&episode.id));
			let mut input = context.input(app, &observation, &in_flight);
			input.season = u32::try_from(episode.season).ok();
			queued.push(in_flight.row.is_some());
			places.push(Place {
				app: app.name.clone(),
				series_id: Some(episode.series_id),
				season: Some(episode.season),
				episode_id: Some(episode.id),
				movie_id: None,
				missing: wanted.unwrap_or(derived),
				wanted,
				observed: app.stale_since.is_none(),
			});
			inputs.push(input);
		}

		for movie in &app.movies {
			let in_flight = context.in_flight(&app.name, MOVIE, movie.id);
			let base = movie_observation(app, movie);
			let observation = context.observe(
				app,
				base,
				movie.has_file,
				files
					.get(&(super::model::FileKind::Movie, movie.file_id))
					.copied(),
				&in_flight,
				movie.last_search_at,
				library
					.media
					.as_ref()
					.map(|media| media.movies.contains(&movie.tmdb_id)),
			);
			let derived = is_missing(&observation, at(now));
			if derived {
				missing_here.insert(movie.id);
			}
			let wanted = app
				.wanted_missing
				.as_ref()
				.map(|listed| listed.contains(&movie.id));
			let input = context.input(app, &observation, &in_flight);
			queued.push(in_flight.row.is_some());
			places.push(Place {
				app: app.name.clone(),
				series_id: None,
				season: None,
				episode_id: None,
				movie_id: Some(movie.id),
				missing: wanted.unwrap_or(derived),
				wanted,
				observed: app.stale_since.is_none(),
			});
			inputs.push(input);
		}

		if let Some(listed) = &app.wanted_missing {
			mismatch += u64::try_from(listed.symmetric_difference(&missing_here).count())
				.unwrap_or(u64::MAX);
		}
	}

	// 3. The platform: how every app answered, the storage, the indexers, the coverage
	let mut health = memory.health.clone();
	for one in &reads.health {
		health.insert(one.name.clone(), one.clone());
	}
	health.retain(|name, _| surroundings.configured.contains(name));
	let complete = platform_complete(&surroundings.configured, &health, library);

	let with_file = inputs
		.iter()
		.filter(|input| input.observation.file.present().is_some())
		.count();

	// Messages of rows that belong to no item are read too: an unknown one is counted all the
	// same
	let mut stray_unknown = Vec::new();
	for row in row_outcomes
		.iter()
		.filter(|row| row.row.record.unknown_series())
	{
		let kind = library
			.apps
			.iter()
			.find(|app| app.name == row.row.app)
			.and_then(|app| app.kind);
		let messages: Vec<Message<'_>> = row
			.row
			.record
			.messages
			.iter()
			.map(|text| Message::new(Source::QueueStatus, text))
			.collect();
		if !messages.is_empty() {
			stray_unknown
				.extend(classify::classify(origin(kind), Facts::default(), &messages).unknown);
		}
	}

	let items_complete = library
		.apps
		.iter()
		.all(|app| app.complete && app.stale_since.is_none())
		&& queue
			.apps
			.iter()
			.all(|app| app.rows.is_some() && !app.shift_seen && app.stale_since.is_none())
		&& queue
			.clients
			.iter()
			.all(|client| client.stale_since.is_none());
	let observation = Observation {
		items: inputs,
		items_complete,
		system: SystemSnapshot {
			complete,
			storage: Storage {
				sentinel_present: surroundings.sentinel,
				roots_accessible: roots_accessible(library),
				// A count over items some source could not show says nothing about files gone
				with_file: if items_complete {
					Fact::Known(u64::try_from(with_file).unwrap_or(u64::MAX))
				} else {
					Fact::Unknown
				},
				with_file_before: memory.with_file,
			},
			services: health
				.values()
				.filter_map(|one| {
					service(one.kind).map(|service| ServiceHealth {
						service,
						vpn_namespaced: one.vpn,
						reach: service_reach(&one.name, one.reach),
					})
				})
				.collect(),
			indexers: library
				.indexers
				.iter()
				.map(|indexer| IndexerStatus {
					id: u64::try_from(indexer.id).unwrap_or(0),
					enabled: indexer.enabled,
					disabled_until: indexer.disabled_until.map(at),
					failing_since: indexer.failing_since.map(at),
					backed_off_since: None,
					stale: !fresh(indexer),
				})
				.collect(),
			indexers_unread: indexers_unread(library),
			coverage: library
				.apps
				.iter()
				.filter(|app| app.kind == Some(Kind::Sonarr))
				.flat_map(|app| coverage(app, now))
				.collect(),
			unknown: stray_unknown,
			..SystemSnapshot::default()
		},
	};

	// 4. Causes and incidents
	let batch = diagnose::diagnose(&observation, &policy, at(now));
	let plan = diagnose::reconcile(&memory.incidents, &batch, at(now));

	// 5. Items as they leave the pass
	let mut items: Vec<ItemOutcome> = Vec::with_capacity(batch.items.len());
	let mut next_items = HashMap::with_capacity(batch.items.len());
	let mut counts = Counts::default();

	for ((diagnosis, input), place) in batch.items.iter().zip(&observation.items).zip(&places) {
		let remembered = memory.items.get(&diagnosis.item);
		let state_since = match remembered {
			Some(last) if last.state == diagnosis.state => last.state_since,
			_ => now,
		};
		let first_seen_at = remembered.map_or(now, |last| last.first_seen_at);
		let file_since = if input.observation.file.present().is_some() {
			Some(remembered.and_then(|last| last.file_since).unwrap_or(now))
		} else {
			None
		};
		let listed_since = match input.observation.media_server {
			Fact::Known(Some(_)) => {
				Some(remembered.and_then(|last| last.listed_since).unwrap_or(now))
			}
			Fact::Known(None) => None,
			Fact::Unknown => remembered.and_then(|last| last.listed_since),
		};
		next_items.insert(
			diagnosis.item,
			ItemMemory {
				first_seen_at,
				state: diagnosis.state,
				state_since,
				file_since,
				listed_since,
			},
		);

		if let Some(state) = diagnosis.state {
			*counts.by_state.entry(state.as_str()).or_default() += 1;
			counts.items += 1;
		}
		counts.missing += u64::from(place.missing);
		counts.overdue += u64::from(diagnosis.overdue);
		counts.unexplained += u64::from(
			diagnosis.overdue && matches!(diagnosis.cause, None | Some(Cause::Unclassified)),
		);

		items.push(ItemOutcome {
			key: diagnosis.item,
			app: place.app.clone(),
			series_id: place.series_id,
			season: place.season,
			episode_id: place.episode_id,
			movie_id: place.movie_id,
			state: diagnosis.state,
			missing: place.missing,
			overdue: diagnosis.overdue,
			cause: diagnosis.cause,
			incident: diagnosis.incident.as_ref().map(ToString::to_string),
			explanation: diagnosis.explanation.sentence.clone(),
			due_at: input.derived.and_then(|derived| derived.due_at).map(ms),
			deadline_at: input.budget.map(|check| ms(check.deadline)),
			first_seen_at,
			state_since,
			last_progress_at: input
				.observation
				.transfer
				.present()
				.and_then(|transfer| transfer.last_progress_at)
				.map(ms),
			observed: place.observed,
			wanted: place.wanted,
		});
	}

	let by_key: HashMap<ItemKey, (ItemOutcome, bool)> = items
		.iter()
		.cloned()
		.zip(queued.iter().copied())
		.map(|(item, queued)| (item.key, (item, queued)))
		.collect();
	let mut season_outcomes = BTreeMap::new();
	for app in library
		.apps
		.iter()
		.filter(|app| app.kind == Some(Kind::Sonarr))
	{
		let outcomes = seasons(app, &by_key, now);
		counts.not_covered += outcomes
			.iter()
			.map(|season| u64::from(season.not_covered))
			.sum::<u64>();
		counts.seasons_unmonitored += u64::try_from(
			outcomes
				.iter()
				.filter(|season| !season.monitored && season.number > 0 && season.aired > 0)
				.count(),
		)
		.unwrap_or(0);
		season_outcomes.insert(app.name.clone(), outcomes);
	}

	for row in &mut row_outcomes {
		if row.cause.is_none() {
			let record = &row.row.record;
			let key = match (record.series_id, record.episode_id, record.movie_id) {
				(Some(series), Some(episode), _) => Some(ItemKey::Episode {
					series: super::model::item_id(row.row.instance, series),
					episode: super::model::item_id(row.row.instance, episode),
				}),
				(_, _, Some(movie)) => Some(ItemKey::Movie {
					movie: super::model::item_id(row.row.instance, movie),
				}),
				_ => None,
			};
			row.cause = key
				.and_then(|key| by_key.get(&key))
				.and_then(|(item, _)| item.cause);
		}
	}

	let active: Vec<&Incident> = plan
		.incidents
		.iter()
		.filter(|incident| incident.state != IncidentState::Resolved)
		.collect();
	for incident in &active {
		*counts.incidents.entry(incident.cause.id()).or_default() += 1;
	}
	counts.incidents_open = u64::try_from(active.len()).unwrap_or(u64::MAX);
	counts.unknown_messages = batch
		.unknown
		.iter()
		.map(|sighting| u64::try_from(sighting.count).unwrap_or(0))
		.sum();
	counts.queue_rows = u64::try_from(row_outcomes.len()).unwrap_or(0);
	counts.ghosts = u64::try_from(
		row_outcomes
			.iter()
			.filter(|row| row.row.link == Link::Ghost)
			.count(),
	)
	.unwrap_or(0);
	counts.unknown_series = u64::try_from(
		row_outcomes
			.iter()
			.filter(|row| row.row.record.unknown_series())
			.count(),
	)
	.unwrap_or(0);
	counts.transfers = u64::try_from(transfers.len()).unwrap_or(0);
	counts.missing_mismatch = mismatch;
	(counts.requests, counts.requests_unmatched) = requests(library);
	counts.stale_sources = stale_sources(library, queue);

	let mut incidents = plan.incidents.clone();
	incidents.extend(plan.resolved.iter().cloned());

	let mut next = Memory {
		items: next_items,
		transfers: transfers
			.iter()
			.map(|transfer| {
				(
					(transfer.client.clone(), transfer.record.id.clone()),
					transfer.memory,
				)
			})
			.collect(),
		rows: row_outcomes
			.iter()
			.map(|row| {
				(
					(row.row.app.clone(), row.row.record.id),
					RowMemory {
						first_seen_at: row.first_seen_at,
						absent_reads: row.row.absent_reads,
					},
				)
			})
			.collect(),
		incidents: plan.incidents,
		health: health.clone(),
		with_file: if items_complete {
			Some(u64::try_from(with_file).unwrap_or(u64::MAX))
		} else {
			memory.with_file
		},
	};
	keep_unread(&mut next, memory, library, queue);

	PassOutcome {
		now,
		items,
		seasons: season_outcomes,
		rows: row_outcomes,
		transfers,
		incidents,
		unknown: batch.unknown,
		health: health.into_values().collect(),
		complete: observation.items_complete
			&& counts.stale_sources == 0
			&& reads.health.iter().all(|one| one.reach == Reach::Up),
		counts,
		memory: next,
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::observe::model::IndexerRecord;

	#[test]
	fn an_indexer_status_from_an_older_read_leaves_the_platform_unread() {
		let indexer = |stale_since: Option<i64>| IndexerRecord {
			app: "prowlarr".to_owned(),
			id: 2,
			enabled: true,
			disabled_until: None,
			failing_since: None,
			status_read: stale_since.is_none(),
			status_stale_since: stale_since,
		};
		let read = |indexers: Vec<IndexerRecord>, listed: bool, statuses: bool| {
			let names = BTreeSet::from(["prowlarr".to_owned()]);
			Library {
				indexers,
				prowlarrs: names.clone(),
				indexers_read: if listed {
					names.clone()
				} else {
					BTreeSet::new()
				},
				statuses_read: if statuses { names } else { BTreeSet::new() },
				..Library::default()
			}
		};
		let configured = BTreeSet::new();
		let health = BTreeMap::new();
		let complete = |library: &Library| platform_complete(&configured, &health, library);

		assert!(complete(&read(vec![indexer(None)], true, true)));
		// A list read in full and empty is a complete read of no indexers
		assert!(complete(&read(Vec::new(), true, true)));
		// No status came, and none is known: that is not an indexer that recovered
		assert!(!complete(&read(vec![indexer(Some(60_000))], true, false)));
		// Nor is a list or a status list that did not come, with no indexer to show for it
		assert!(!complete(&read(Vec::new(), false, false)));
		assert!(!complete(&read(Vec::new(), true, false)));

		// A Prowlarr heard of but not up has no indexer to recover or to find down, and stands
		// in no way of the rest: a VPN that took it down with the others is seen whole
		let heard = |reach: Reach| {
			let one = super::super::model::AppHealth {
				name: "prowlarr".to_owned(),
				kind: Kind::Prowlarr,
				reach,
				vpn: true,
			};
			BTreeMap::from([("prowlarr".to_owned(), one)])
		};
		let down = heard(Reach::Unreachable);
		assert!(platform_complete(
			&configured,
			&down,
			&read(vec![indexer(Some(60_000))], false, false)
		));
		assert!(platform_complete(
			&configured,
			&down,
			&read(Vec::new(), false, false)
		));
		// One whose list came but whose statuses failed is held to them, whatever its reach
		let erring = heard(Reach::ServerError);
		assert!(!platform_complete(
			&configured,
			&erring,
			&read(vec![indexer(Some(60_000))], true, false)
		));
		assert!(!platform_complete(
			&configured,
			&erring,
			&read(Vec::new(), true, false)
		));
		let up = heard(Reach::Up);
		assert!(!platform_complete(
			&configured,
			&up,
			&read(Vec::new(), true, false)
		));
		assert!(!platform_complete(
			&configured,
			&up,
			&read(vec![indexer(Some(60_000))], true, true)
		));
	}
}
