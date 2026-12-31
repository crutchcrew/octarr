//! Reads the apps through their tentacles into the records of [`super::model`]. Only reads: no
//! call here takes a `WritePermit`, and none could.
//!
//! An app that fails a read is noted with how it failed ([`Reach`]) and the pass goes on with
//! what the others gave. A list that could not be read is `None`, never empty: an empty list
//! would read as "everything is gone".

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use octarr_core::apps::{Apps, Kind, Named};
use octarr_tentacles::Instant;
use octarr_tentacles::download::DownloadClient;
use octarr_tentacles::http::Error;
use octarr_tentacles::http::pace::{self, Pace};
use octarr_tentacles::jellyfin::{ItemKind, Jellyfin};
use octarr_tentacles::prowlarr::Prowlarr;
use octarr_tentacles::qbittorrent::QBittorrent;
use octarr_tentacles::radarr::{self, Radarr};
use octarr_tentacles::seerr::{self, Seerr};
use octarr_tentacles::sonarr::{self, Sonarr};
use octarr_tentacles::time::Timestamp as AppTime;
use octarr_tentacles::transmission::Transmission;
use serde::Serialize;
use serde_json::Value;
use tokio::task::JoinSet;

use super::model::{
	ClientRead, EpisodeRecord, FileKind, FileRecord, IndexerRecord, Library, LibraryApp,
	MediaListing, MediaSummary, MovieRecord, QueueApp, QueueRead, QueueRecord, Reach, Reads,
	RequestRecord, RequestsRead, RootRecord, SeasonRecord, SeriesRecord, SettingsSnapshot,
	TransferRecord,
};
use crate::state::MinimumAvailability;

/// How long one app's reads may take, so an app that hangs leaves the others their time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadBudgets {
	/// The library reads of one app.
	pub library: Duration,
	/// One queue or transfer list.
	pub queue: Duration,
}

impl Default for ReadBudgets {
	fn default() -> Self {
		Self {
			library: Duration::from_secs(45),
			queue: Duration::from_secs(15),
		}
	}
}

/// How a failed read is told on the page and in the tables.
#[must_use]
pub fn reach_of(error: &Error) -> Reach {
	match error {
		Error::Timeout => Reach::Timeout,
		Error::Auth { .. } => Reach::Unauthorized,
		Error::Status { .. } => Reach::ServerError,
		Error::Decode(_) => Reach::Unreadable,
		Error::Reset(_)
		| Error::Connect(_)
		| Error::BreakerOpen { .. }
		| Error::Throttled { .. }
		| Error::Unsupported(_)
		| Error::Invalid(_) => Reach::Unreachable,
	}
}

fn ms(at: Option<AppTime>) -> Option<i64> {
	at.map(octarr_tentacles::time::Timestamp::as_millisecond)
}

/// The keys whose values are never kept in a settings snapshot, whatever object they are in.
const SECRET_KEYS: [&str; 8] = [
	"apikey",
	"api_key",
	"password",
	"passkey",
	"secret",
	"token",
	"cookie",
	"authorization",
];

/// Whether a key's name says its value is a secret.
fn names_a_secret(key: &str) -> bool {
	let lower = key.to_ascii_lowercase();
	SECRET_KEYS.iter().any(|secret| lower.contains(secret))
}

/// `value` with every field whose name says it holds a secret replaced. The apps also list
/// settings as `{ "name": "apiKey", "value": "…" }`: such a value is replaced as well.
#[must_use]
pub fn redact_secrets(value: Value) -> Value {
	match value {
		Value::Object(mut map)
			if map
				.get("name")
				.and_then(Value::as_str)
				.is_some_and(names_a_secret)
				&& map.contains_key("value") =>
		{
			map.insert(
				"value".to_owned(),
				Value::String(crate::diagnose::REDACTED.to_owned()),
			);
			redact_secrets_in(map)
		}
		Value::Object(map) => redact_secrets_in(map),
		Value::Array(items) => Value::Array(items.into_iter().map(redact_secrets).collect()),
		other => other,
	}
}

fn redact_secrets_in(map: serde_json::Map<String, Value>) -> Value {
	Value::Object(
		map.into_iter()
			.map(|(key, value)| {
				if key != "name" && names_a_secret(&key) {
					(key, Value::String(crate::diagnose::REDACTED.to_owned()))
				} else {
					(key, redact_secrets(value))
				}
			})
			.collect(),
	)
}

/// A settings object as a snapshot: JSON in a stable order, secrets taken out.
fn snapshot(app: &str, name: &'static str, object: &impl Serialize) -> Option<SettingsSnapshot> {
	let value = serde_json::to_value(object).ok()?;
	let body = serde_json::to_string(&redact_secrets(value)).ok()?;

	Some(SettingsSnapshot {
		app: app.to_owned(),
		name,
		body,
	})
}

fn media(info: Option<&octarr_tentacles::sonarr::MediaInfo>) -> Option<MediaSummary> {
	info.map(|info| MediaSummary {
		video_codec: info.video_codec.clone(),
		audio_codec: info.audio_codec.clone(),
		audio_languages: info.audio_languages.clone(),
		subtitles: info.subtitles.clone(),
		resolution: info.resolution.clone(),
		run_time: info.run_time.clone(),
	})
}

fn quality(model: Option<&octarr_tentacles::sonarr::QualityModel>) -> Option<String> {
	model
		.and_then(|model| model.quality.as_ref())
		.and_then(|quality| quality.name.clone())
}

/// A failed read of `name`, noted.
fn failed(reads: &mut Reads, name: &str, kind: Kind, vpn: bool, error: &Error) {
	reads.note(name, kind, reach_of(error), vpn);
}

/// What one source's read hands back to be put together with the others.
enum Part {
	App(LibraryApp, Vec<SettingsSnapshot>),
	/// One Prowlarr's indexers, and whether its indexer list and its statuses came.
	Indexers {
		name: String,
		listed: bool,
		statuses: bool,
		indexers: Vec<IndexerRecord>,
		settings: Vec<SettingsSnapshot>,
	},
	Media(Option<MediaListing>),
	Requests(Option<RequestsRead>),
}

/// Every Sonarr's and Radarr's library, every Prowlarr's indexers, what the media servers list,
/// what was requested, and the settings objects that a later comparison reads.
///
/// Every source is read at once, each within its own budget from when the read starts, so one
/// that hangs costs the others nothing. An app named in `skip` is not read: its entry comes back
/// incomplete and empty, for [`super::carry::library`] to put its last read in place.
#[expect(
	clippy::too_many_lines,
	reason = "One task per source, each with its budget, then the answers put in order"
)]
pub async fn library(
	apps: &Apps,
	vpn: &BTreeSet<String>,
	budgets: ReadBudgets,
	skip: &BTreeSet<String>,
	now: i64,
) -> (Library, Reads) {
	let deadline = Instant::now() + budgets.library;
	let mut tasks: JoinSet<(Part, Reads)> = JoinSet::new();
	let mut order = Vec::new();

	for (instance, sonarr) in (0_u32..).zip(apps.all::<Sonarr>()) {
		let name = sonarr.name.to_string();
		order.push(name.clone());
		if skip.contains(&name) {
			continue;
		}
		let vpn = vpn.contains(&name);
		tasks.spawn(async move {
			let mut reads = Reads::default();
			let mut settings = Vec::new();
			let app = read_sonarr(
				&name,
				&sonarr.client,
				instance,
				vpn,
				deadline,
				&mut reads,
				&mut settings,
			)
			.await;
			(Part::App(app, settings), reads)
		});
	}

	for (instance, radarr) in (0_u32..).zip(apps.all::<Radarr>()) {
		let name = radarr.name.to_string();
		order.push(name.clone());
		if skip.contains(&name) {
			continue;
		}
		let vpn = vpn.contains(&name);
		tasks.spawn(async move {
			let mut reads = Reads::default();
			let mut settings = Vec::new();
			let app = read_radarr(
				&name,
				&radarr.client,
				instance,
				vpn,
				deadline,
				&mut reads,
				&mut settings,
			)
			.await;
			(Part::App(app, settings), reads)
		});
	}

	let mut prowlarrs = BTreeSet::new();
	for prowlarr in apps.all::<Prowlarr>() {
		let name = prowlarr.name.to_string();
		prowlarrs.insert(name.clone());
		let vpn = vpn.contains(&name);
		tasks.spawn(async move {
			let mut reads = Reads::default();
			let part = read_prowlarr(&name, &prowlarr.client, vpn, deadline, &mut reads).await;
			(part, reads)
		});
	}

	let jellyfins = apps.all::<Jellyfin>();
	if !jellyfins.is_empty() {
		let vpn = vpn.clone();
		tasks.spawn(async move {
			let mut reads = Reads::default();
			let listing = read_media(&jellyfins, &vpn, deadline, &mut reads).await;
			(Part::Media(Some(listing)), reads)
		});
	}

	let seerrs = apps.all::<Seerr>();
	if !seerrs.is_empty() {
		let vpn = vpn.clone();
		tasks.spawn(async move {
			let mut reads = Reads::default();
			let requests = read_requests(&seerrs, &vpn, deadline, &mut reads).await;
			(Part::Requests(Some(requests)), reads)
		});
	}

	let mut library = Library {
		read_at: now,
		prowlarrs,
		..Library::default()
	};
	let mut reads = Reads::default();
	let mut found = Vec::new();

	while let Some(done) = tasks.join_next().await {
		let Ok((part, answered)) = done else {
			continue;
		};
		reads.merge(answered);
		match part {
			Part::App(app, settings) => {
				library.settings.extend(settings);
				found.push(app);
			}
			Part::Indexers {
				name,
				listed,
				statuses,
				indexers,
				settings,
			} => {
				if listed {
					library.indexers_read.insert(name.clone());
				}
				if statuses {
					library.statuses_read.insert(name);
				}
				library.indexers.extend(indexers);
				library.settings.extend(settings);
			}
			Part::Media(media) => library.media = media,
			Part::Requests(requests) => library.requests = requests,
		}
	}

	// The apps in the order the configuration lists them, a skipped one as an empty stand-in
	let mut instances = BTreeMap::new();
	for (instance, one) in (0_u32..).zip(apps.all::<Sonarr>()) {
		instances.insert(one.name.to_string(), (Kind::Sonarr, instance));
	}
	for (instance, one) in (0_u32..).zip(apps.all::<Radarr>()) {
		instances.insert(one.name.to_string(), (Kind::Radarr, instance));
	}
	for name in order {
		let app = if let Some(at) = found.iter().position(|app| app.name == name) {
			found.swap_remove(at)
		} else {
			let (kind, instance) = instances.get(&name).copied().unwrap_or((Kind::Sonarr, 0));
			LibraryApp {
				name,
				kind: Some(kind),
				instance,
				..LibraryApp::default()
			}
		};
		library.apps.push(app);
	}
	library
		.indexers
		.sort_by(|a, b| (&a.app, a.id).cmp(&(&b.app, b.id)));
	library
		.settings
		.sort_by(|a, b| (&a.app, a.name).cmp(&(&b.app, b.name)));

	(library, reads)
}

async fn read_sonarr(
	name: &str,
	client: &Sonarr,
	instance: u32,
	vpn: bool,
	deadline: Instant,
	reads: &mut Reads,
	settings: &mut Vec<SettingsSnapshot>,
) -> LibraryApp {
	let mut app = LibraryApp {
		name: name.to_owned(),
		kind: Some(Kind::Sonarr),
		instance,
		complete: true,
		..LibraryApp::default()
	};

	let series = match client.series(deadline).await {
		Ok(series) => series,
		Err(error) => {
			failed(reads, name, Kind::Sonarr, vpn, &error);
			app.complete = false;
			return app;
		}
	};

	for one in series.iter() {
		app.series.push(SeriesRecord {
			series_type: series_type(&one.series_type),
			id: one.id,
			airing: match one.status {
				sonarr::SeriesStatus::Ended => "ended",
				sonarr::SeriesStatus::Deleted => "deleted",
				_ if one.ended => "ended",
				sonarr::SeriesStatus::Continuing => "continuing",
				sonarr::SeriesStatus::Upcoming => "upcoming",
				sonarr::SeriesStatus::Unknown(_) => "unknown",
			},
			title: one.title.clone(),
			monitored: one.monitored,
			tvdb_id: one.tvdb_id,
			path: one.path.clone(),
			runtime_minutes: one.runtime,
			quality_profile_id: one.quality_profile_id,
			seasons: one
				.seasons
				.iter()
				.map(|season| SeasonRecord {
					number: season.season_number,
					monitored: season.monitored,
				})
				.collect(),
		});

		match client.episodes(one.id, deadline).await {
			Ok(episodes) => app.episodes.extend(episodes.iter().map(episode)),
			Err(error) => {
				failed(reads, name, Kind::Sonarr, vpn, &error);
				app.complete = false;
			}
		}

		match client.episode_files(one.id, deadline).await {
			Ok(files) => app.files.extend(files.iter().map(|file| FileRecord {
				kind: FileKind::Episode,
				id: file.id,
				owner_id: file.series_id,
				path: file.path.clone(),
				size: file.size,
				quality: quality(file.quality.as_ref()),
				cutoff_unmet: file.quality_cutoff_not_met,
				media: media(file.media_info.as_ref()),
				added_at: ms(file.date_added),
			})),
			Err(error) => {
				failed(reads, name, Kind::Sonarr, vpn, &error);
				app.complete = false;
			}
		}
	}

	match client.wanted_missing(deadline).await {
		Ok(missing) if !missing.shift_seen => {
			app.wanted_missing = Some(missing.records.iter().map(|episode| episode.id).collect());
		}
		// A list that moved while it was read may lack an id: the last complete one stands
		Ok(_) => {}
		Err(error) => failed(reads, name, Kind::Sonarr, vpn, &error),
	}

	match client.root_folders(deadline).await {
		Ok(folders) => {
			app.roots = Some(folders.iter().map(root).collect());
			settings.extend(snapshot(name, "root_folders", &*folders));
		}
		Err(error) => failed(reads, name, Kind::Sonarr, vpn, &error),
	}

	match client.tags(deadline).await {
		Ok(tags) => settings.extend(snapshot(name, "tags", &*tags)),
		Err(error) => failed(reads, name, Kind::Sonarr, vpn, &error),
	}

	match client.quality_profiles(deadline).await {
		Ok(profiles) => settings.extend(snapshot(name, "quality_profiles", &*profiles)),
		Err(error) => failed(reads, name, Kind::Sonarr, vpn, &error),
	}

	match client.media_management(deadline).await {
		Ok(config) => settings.extend(snapshot(name, "media_management", &config)),
		Err(error) => failed(reads, name, Kind::Sonarr, vpn, &error),
	}

	reads.note(name, Kind::Sonarr, Reach::Up, vpn);
	app
}

fn root(folder: &sonarr::RootFolder) -> RootRecord {
	RootRecord {
		path: folder.path.clone(),
		accessible: folder.accessible,
	}
}

fn episode(episode: &sonarr::Episode) -> EpisodeRecord {
	EpisodeRecord {
		id: episode.id,
		series_id: episode.series_id,
		season: episode.season_number,
		number: episode.episode_number,
		title: episode.title.clone(),
		air_date: ms(episode.air_date_utc),
		monitored: episode.monitored,
		has_file: episode.has_file,
		file_id: episode.episode_file_id,
		last_search_at: ms(episode.last_search_time),
		tvdb_id: episode.tvdb_id.filter(|id| *id > 0),
	}
}

const fn availability(status: &radarr::MovieStatus) -> MinimumAvailability {
	match status {
		radarr::MovieStatus::Announced | radarr::MovieStatus::Tba => MinimumAvailability::Announced,
		radarr::MovieStatus::InCinemas => MinimumAvailability::InCinemas,
		_ => MinimumAvailability::Released,
	}
}

fn movie_file(owner: i64, file: &radarr::MovieFile) -> FileRecord {
	FileRecord {
		kind: FileKind::Movie,
		id: file.id,
		owner_id: owner,
		path: file.path.clone(),
		size: file.size,
		quality: quality(file.quality.as_ref()),
		cutoff_unmet: file.quality_cutoff_not_met,
		media: media(file.media_info.as_ref()),
		added_at: ms(file.date_added),
	}
}

async fn read_radarr(
	name: &str,
	client: &Radarr,
	instance: u32,
	vpn: bool,
	deadline: Instant,
	reads: &mut Reads,
	settings: &mut Vec<SettingsSnapshot>,
) -> LibraryApp {
	let mut app = LibraryApp {
		name: name.to_owned(),
		kind: Some(Kind::Radarr),
		instance,
		complete: true,
		..LibraryApp::default()
	};

	let movies = match client.movies(deadline).await {
		Ok(movies) => movies,
		Err(error) => {
			failed(reads, name, Kind::Radarr, vpn, &error);
			app.complete = false;
			return app;
		}
	};

	for movie in movies.iter() {
		app.movies.push(MovieRecord {
			id: movie.id,
			title: movie.title.clone(),
			year: movie.year,
			tmdb_id: movie.tmdb_id,
			monitored: movie.monitored,
			has_file: movie.has_file,
			file_id: movie.movie_file_id,
			minimum_availability: availability(&movie.minimum_availability),
			in_cinemas: ms(movie.in_cinemas),
			digital_release: ms(movie.digital_release),
			physical_release: ms(movie.physical_release),
			path: movie.path.clone(),
			last_search_at: ms(movie.last_search_time),
		});

		let embedded = movie
			.movie_file
			.as_ref()
			.filter(|file| file.media_info.is_some());
		if let Some(file) = embedded {
			app.files.push(movie_file(movie.id, file));
			continue;
		}
		if !movie.has_file {
			continue;
		}

		// The movie list leaves out the file, or its media info: the file list of the movie has
		// it
		match client.movie_files(movie.id, deadline).await {
			Ok(files) => {
				let wanted = files
					.iter()
					.find(|file| file.id == movie.movie_file_id)
					.or_else(|| files.first());
				if let Some(file) = wanted.or(movie.movie_file.as_ref()) {
					app.files.push(movie_file(movie.id, file));
				}
			}
			Err(error) => {
				failed(reads, name, Kind::Radarr, vpn, &error);
				app.complete = false;
			}
		}
	}

	match client.wanted_missing(deadline).await {
		Ok(missing) if !missing.shift_seen => {
			app.wanted_missing = Some(missing.records.iter().map(|movie| movie.id).collect());
		}
		// A list that moved while it was read may lack an id: the last complete one stands
		Ok(_) => {}
		Err(error) => failed(reads, name, Kind::Radarr, vpn, &error),
	}

	match client.root_folders(deadline).await {
		Ok(folders) => {
			app.roots = Some(folders.iter().map(root).collect());
			settings.extend(snapshot(name, "root_folders", &*folders));
		}
		Err(error) => failed(reads, name, Kind::Radarr, vpn, &error),
	}

	match client.tags(deadline).await {
		Ok(tags) => settings.extend(snapshot(name, "tags", &*tags)),
		Err(error) => failed(reads, name, Kind::Radarr, vpn, &error),
	}

	match client.quality_profiles(deadline).await {
		Ok(profiles) => settings.extend(snapshot(name, "quality_profiles", &*profiles)),
		Err(error) => failed(reads, name, Kind::Radarr, vpn, &error),
	}

	match client.media_management(deadline).await {
		Ok(config) => settings.extend(snapshot(name, "media_management", &config)),
		Err(error) => failed(reads, name, Kind::Radarr, vpn, &error),
	}

	reads.note(name, Kind::Radarr, Reach::Up, vpn);
	app
}

async fn read_prowlarr(
	name: &str,
	client: &Prowlarr,
	vpn: bool,
	deadline: Instant,
	reads: &mut Reads,
) -> Part {
	let indexers = match client.indexers(deadline).await {
		Ok(indexers) => indexers,
		Err(error) => {
			failed(reads, name, Kind::Prowlarr, vpn, &error);
			return Part::Indexers {
				name: name.to_owned(),
				listed: false,
				statuses: false,
				indexers: Vec::new(),
				settings: Vec::new(),
			};
		}
	};

	// A status list that did not come is not one with every indexer well: the statuses are
	// left unread, for the last ones read to stand in, marked stale
	let statuses = match client.indexer_statuses(deadline).await {
		Ok(statuses) => Some(statuses),
		Err(error) => {
			failed(reads, name, Kind::Prowlarr, vpn, &error);
			None
		}
	};
	let by_indexer: HashMap<i64, _> = statuses
		.iter()
		.flat_map(|statuses| statuses.iter())
		.map(|status| (status.indexer_id, status))
		.collect();

	let records = indexers
		.iter()
		.map(|indexer| {
			let status = by_indexer.get(&indexer.id);
			IndexerRecord {
				app: name.to_owned(),
				id: indexer.id,
				enabled: indexer.enabled,
				disabled_until: status.and_then(|status| ms(status.disabled_till)),
				failing_since: status.and_then(|status| ms(status.initial_failure)),
				status_read: statuses.is_some(),
				status_stale_since: None,
			}
		})
		.collect();
	if statuses.is_some() {
		reads.note(name, Kind::Prowlarr, Reach::Up, vpn);
	}

	Part::Indexers {
		name: name.to_owned(),
		listed: true,
		statuses: statuses.is_some(),
		indexers: records,
		settings: snapshot(name, "indexers", &*indexers).into_iter().collect(),
	}
}

/// The kinds of item a media server lists that a library also holds.
const LISTED: [ItemKind; 2] = [ItemKind::Movie, ItemKind::Episode];

/// What every Jellyfin lists, by the ids a library shares with it. One that does not answer in
/// full leaves the listing stale.
async fn read_media(
	jellyfins: &[Named<Jellyfin>],
	vpn: &BTreeSet<String>,
	deadline: Instant,
	reads: &mut Reads,
) -> MediaListing {
	let mut listing = MediaListing {
		read: true,
		..MediaListing::default()
	};

	for jellyfin in jellyfins {
		let vpn = vpn.contains(&*jellyfin.name);
		let folders = match jellyfin.client.virtual_folders(deadline).await {
			Ok(folders) => folders,
			Err(error) => {
				failed(reads, &jellyfin.name, Kind::Jellyfin, vpn, &error);
				listing.stale_since = Some(0);
				continue;
			}
		};
		let mut whole = true;
		for folder in folders.iter() {
			let Some(id) = folder.item_id.as_deref() else {
				continue;
			};
			match jellyfin.client.items(id, &LISTED, deadline).await {
				Ok(items) => {
					whole &= !items.shift_seen();
					for item in items.items() {
						let provider = |name: &str| {
							item.provider_ids
								.iter()
								.find(|(key, _)| key.eq_ignore_ascii_case(name))
								.and_then(|(_, id)| id.trim().parse::<i64>().ok())
						};
						match item.kind {
							ItemKind::Movie => listing.movies.extend(provider("tmdb")),
							ItemKind::Episode => listing.episodes.extend(provider("tvdb")),
							_ => {}
						}
					}
				}
				Err(error) => {
					failed(reads, &jellyfin.name, Kind::Jellyfin, vpn, &error);
					whole = false;
				}
			}
		}
		if whole {
			reads.note(&jellyfin.name, Kind::Jellyfin, Reach::Up, vpn);
		} else {
			listing.stale_since = Some(0);
		}
	}
	listing.read = listing.stale_since.is_none();

	listing
}

/// The requests of every Seerr. One that does not answer in full leaves them stale.
async fn read_requests(
	seerrs: &[Named<Seerr>],
	vpn: &BTreeSet<String>,
	deadline: Instant,
	reads: &mut Reads,
) -> RequestsRead {
	let mut read = RequestsRead {
		read: true,
		..RequestsRead::default()
	};

	for seerr in seerrs {
		let vpn = vpn.contains(&*seerr.name);
		match seerr.client.requests(deadline).await {
			Ok(paged) => {
				if paged.shift_seen {
					read.stale_since = Some(0);
				}
				read.records
					.extend(paged.records.iter().filter_map(|request| {
						let media = request.media.as_ref()?;
						Some(RequestRecord {
							id: request.id,
							movie: request.media_type == seerr::MediaType::Movie,
							tmdb_id: media.tmdb_id,
							tvdb_id: media.tvdb_id.filter(|id| *id > 0),
							approved: matches!(
								request.status,
								seerr::RequestStatus::Approved | seerr::RequestStatus::Completed
							),
						})
					}));
				reads.note(&seerr.name, Kind::Seerr, Reach::Up, vpn);
			}
			Err(error) => {
				failed(reads, &seerr.name, Kind::Seerr, vpn, &error);
				read.stale_since = Some(0);
			}
		}
	}
	read.read = read.stale_since.is_none();

	read
}

/// Every Sonarr's and Radarr's queue, with the rows they could not match, and every download
/// client's transfers. Each list is read at once with the others, within its own budget.
#[expect(
	clippy::too_many_lines,
	reason = "One task per queue and client, each with its budget, then the answers put in order"
)]
pub async fn queue(
	apps: &Apps,
	vpn: &BTreeSet<String>,
	budgets: ReadBudgets,
	pacing: &Pace,
	now: i64,
) -> (QueueRead, Reads) {
	// Room for the waits the pacing asks for; each exchange is still held to the budget
	let waits = u64::try_from(pacing.horizon_ms.saturating_sub(pacing.pacer.now_ms())).unwrap_or(0);
	let deadline = Instant::now() + budgets.queue + Duration::from_millis(waits);
	let mut apps_read: JoinSet<(usize, QueueApp, Reads)> = JoinSet::new();
	let mut clients_read: JoinSet<(usize, ClientRead, Reads)> = JoinSet::new();
	let mut at = 0_usize;

	for (instance, sonarr) in (0_u32..).zip(apps.all::<Sonarr>()) {
		let vpn = vpn.contains(&*sonarr.name);
		let place = at;
		at += 1;
		apps_read.spawn(pace::paced(pacing.clone(), async move {
			let mut reads = Reads::default();
			let rows = match sonarr.client.queue(deadline).await {
				Ok(paged) => {
					reads.note(&sonarr.name, Kind::Sonarr, Reach::Up, vpn);
					Some((
						paged.records.iter().map(sonarr_row).collect(),
						paged.shift_seen,
					))
				}
				Err(error) => {
					failed(&mut reads, &sonarr.name, Kind::Sonarr, vpn, &error);
					None
				}
			};
			(
				place,
				queue_app(&sonarr.name, Kind::Sonarr, instance, rows),
				reads,
			)
		}));
	}

	for (instance, radarr) in (0_u32..).zip(apps.all::<Radarr>()) {
		let vpn = vpn.contains(&*radarr.name);
		let place = at;
		at += 1;
		apps_read.spawn(pace::paced(pacing.clone(), async move {
			let mut reads = Reads::default();
			let rows = match radarr.client.queue(deadline).await {
				Ok(paged) => {
					reads.note(&radarr.name, Kind::Radarr, Reach::Up, vpn);
					Some((
						paged.records.iter().map(radarr_row).collect(),
						paged.shift_seen,
					))
				}
				Err(error) => {
					failed(&mut reads, &radarr.name, Kind::Radarr, vpn, &error);
					None
				}
			};
			(
				place,
				queue_app(&radarr.name, Kind::Radarr, instance, rows),
				reads,
			)
		}));
	}

	let mut clients: Vec<(Arc<str>, Kind, Arc<dyn DownloadClient>)> = Vec::new();
	for one in apps.all::<QBittorrent>() {
		clients.push((one.name, Kind::QBittorrent, one.client));
	}
	for one in apps.all::<Transmission>() {
		clients.push((one.name, Kind::Transmission, one.client));
	}

	for (place, (name, kind, client)) in clients.into_iter().enumerate() {
		let vpn = vpn.contains(&*name);
		clients_read.spawn(pace::paced(pacing.clone(), async move {
			let mut reads = Reads::default();
			let transfers = match client.list(deadline).await {
				Ok(list) => {
					reads.note(&name, kind, Reach::Up, vpn);
					Some(list.iter().map(transfer).collect())
				}
				Err(error) => {
					failed(&mut reads, &name, kind, vpn, &error);
					None
				}
			};
			let read = ClientRead {
				name: name.to_string(),
				kind: Some(kind),
				transfers,
				..ClientRead::default()
			};
			(place, read, reads)
		}));
	}

	let mut reads = Reads::default();
	let mut found_apps = Vec::new();
	while let Some(done) = apps_read.join_next().await {
		if let Ok((place, app, answered)) = done {
			reads.merge(answered);
			found_apps.push((place, app));
		}
	}
	let mut found_clients = Vec::new();
	while let Some(done) = clients_read.join_next().await {
		if let Ok((place, client, answered)) = done {
			reads.merge(answered);
			found_clients.push((place, client));
		}
	}
	found_apps.sort_by_key(|(place, _)| *place);
	found_clients.sort_by_key(|(place, _)| *place);

	let read = QueueRead {
		apps: found_apps.into_iter().map(|(_, app)| app).collect(),
		clients: found_clients
			.into_iter()
			.map(|(_, client)| client)
			.collect(),
		read_at: now,
	};

	(read, reads)
}

fn queue_app(
	name: &str,
	kind: Kind,
	instance: u32,
	rows: Option<(Vec<QueueRecord>, bool)>,
) -> QueueApp {
	QueueApp {
		name: name.to_owned(),
		kind: Some(kind),
		instance,
		shift_seen: rows.as_ref().is_some_and(|(_, shift)| *shift),
		rows: rows.map(|(rows, _)| rows),
		..QueueApp::default()
	}
}

fn messages(
	status: &[octarr_tentacles::sonarr::StatusMessage],
	error: Option<&String>,
) -> Vec<String> {
	status
		.iter()
		.flat_map(|message| message.messages.iter().cloned())
		.chain(error.cloned())
		.filter(|message| !message.trim().is_empty())
		.collect()
}

#[expect(
	clippy::cast_possible_truncation,
	clippy::cast_sign_loss,
	reason = "Sizes come as JSON numbers; a negative or fractional one reads as its whole bytes"
)]
fn bytes(value: f64) -> u64 {
	if value.is_finite() && value > 0.0 {
		value as u64
	} else {
		0
	}
}

fn sonarr_row(item: &sonarr::QueueItem) -> QueueRecord {
	QueueRecord {
		id: item.id,
		series_id: item.series_id,
		episode_id: item.episode_id,
		movie_id: None,
		season: item.season_number,
		title: item.title.clone(),
		status: item.status.as_str().to_owned(),
		tracked_status: item.tracked_download_status.as_str().to_owned(),
		tracked_state: item.tracked_download_state.as_str().to_owned(),
		download_id: item.download_id.clone(),
		protocol: item.protocol.as_str().to_owned(),
		client_name: item.download_client.clone(),
		size: bytes(item.size),
		sizeleft: bytes(item.sizeleft),
		messages: messages(&item.status_messages, item.error_message.as_ref()),
		added_at: ms(item.added),
		output_path: item.output_path.clone(),
	}
}

fn radarr_row(item: &radarr::QueueItem) -> QueueRecord {
	QueueRecord {
		id: item.id,
		series_id: None,
		episode_id: None,
		movie_id: item.movie_id,
		season: None,
		title: item.title.clone(),
		status: item.status.as_str().to_owned(),
		tracked_status: item.tracked_download_status.as_str().to_owned(),
		tracked_state: item.tracked_download_state.as_str().to_owned(),
		download_id: item.download_id.clone(),
		protocol: item.protocol.as_str().to_owned(),
		client_name: item.download_client.clone(),
		size: bytes(item.size),
		sizeleft: bytes(item.sizeleft),
		messages: messages(&item.status_messages, item.error_message.as_ref()),
		added_at: ms(item.added),
		output_path: item.output_path.clone(),
	}
}

#[expect(
	clippy::cast_possible_truncation,
	clippy::cast_sign_loss,
	reason = "The progress is a fraction from 0 to 1, clamped first"
)]
fn transfer(transfer: &octarr_tentacles::download::Transfer) -> TransferRecord {
	let progress = if transfer.progress.is_finite() {
		(transfer.progress.clamp(0.0, 1.0) * 1000.0).floor() as u16
	} else {
		0
	};

	TransferRecord {
		id: transfer.id.as_str().to_owned(),
		name: transfer.name.clone(),
		state: transfer.state,
		progress_permille: progress,
		size: transfer.size,
		downloaded: transfer.downloaded,
		seeds: transfer.seeds,
		save_path: transfer.save_path.clone(),
		category: transfer.category.clone(),
		added_at: ms(transfer.added),
		completed_at: ms(transfer.completed),
		queue_position: transfer.queue_position,
	}
}

fn series_type(kind: &sonarr::SeriesType) -> &'static str {
	match kind {
		sonarr::SeriesType::Anime => "anime",
		sonarr::SeriesType::Daily => "daily",
		sonarr::SeriesType::Standard => "standard",
		sonarr::SeriesType::Unknown(_) => "unknown",
	}
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;

	#[test]
	fn a_snapshot_keeps_no_secret() {
		let redacted = redact_secrets(json!({
			"recycleBin": "/example/recycle",
			"apiKey": "abc",
			"fields": [
				{ "name": "password", "Password": "hunter2" },
				{ "name": "apiKey", "value": "sentinel-value-1" },
				{ "name": "baseUrl", "value": "/example/base" },
			],
		}));

		let text = redacted.to_string();

		assert!(!text.contains("abc"));
		assert!(!text.contains("hunter2"));
		assert!(!text.contains("sentinel-value-1"));
		assert!(text.contains("/example/recycle"));
		assert!(text.contains("/example/base"));
		assert!(text.contains("\"name\":\"apiKey\""));
	}

	#[test]
	fn each_failure_is_told_by_how_it_failed() {
		assert_eq!(reach_of(&Error::Timeout), Reach::Timeout);
		assert_eq!(reach_of(&Error::Auth { code: 401 }), Reach::Unauthorized);
		assert_eq!(
			reach_of(&Error::Status {
				code: 503,
				body: String::new()
			}),
			Reach::ServerError
		);
		assert_eq!(
			reach_of(&Error::Connect("refused".to_owned())),
			Reach::Unreachable
		);
	}
}
