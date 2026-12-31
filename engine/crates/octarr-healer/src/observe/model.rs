//! The inventory as one pass read it: plain records with no client in them, so a pass can be
//! replayed from records alone. Every time is Unix milliseconds.

use std::collections::BTreeSet;

use octarr_core::apps::Kind;
use octarr_tentacles::download::TransferState;

use crate::state::{ItemKey, MinimumAvailability};

/// How far apart the ids of two apps of one kind are kept in an [`ItemKey`]: the app's position
/// among the apps of its kind, shifted this far. The first app's ids are its own.
pub(crate) const INSTANCE_SHIFT: u32 = 40;

/// The id an item of the app at `instance` takes in an [`ItemKey`]. Two Sonarrs both have a
/// series 1; the healer keeps them apart.
#[must_use]
pub fn item_id(instance: u32, id: i64) -> u64 {
	u64::from(instance) << INSTANCE_SHIFT | u64::try_from(id).unwrap_or(0)
}

/// How an app answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Reach {
	/// It answered.
	Up,
	/// It took longer than the pass would wait.
	Timeout,
	/// It refused the credential.
	Unauthorized,
	/// It answered with a server error.
	ServerError,
	/// It could not be reached at all.
	Unreachable,
	/// It answered with something the tentacle could not read.
	Unreadable,
}

impl Reach {
	/// The word the tables and the API use.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Up => "up",
			Self::Timeout => "timeout",
			Self::Unauthorized => "unauthorized",
			Self::ServerError => "server_error",
			Self::Unreachable => "unreachable",
			Self::Unreadable => "unreadable",
		}
	}

	/// The reach a stored word names.
	#[must_use]
	pub fn parse(word: &str) -> Option<Self> {
		[
			Self::Up,
			Self::Timeout,
			Self::Unauthorized,
			Self::ServerError,
			Self::Unreachable,
			Self::Unreadable,
		]
		.into_iter()
		.find(|reach| reach.as_str() == word)
	}

	/// Whether the app answered at all, whatever it said.
	#[must_use]
	pub const fn answered(self) -> bool {
		matches!(
			self,
			Self::Up | Self::Unauthorized | Self::ServerError | Self::Unreadable
		)
	}
}

/// One app and how it answered the pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppHealth {
	/// The app's name in the configuration.
	pub name: String,
	pub kind: Kind,
	/// The worst answer of the pass's reads of it.
	pub reach: Reach,
	/// Whether it lives in the VPN's network namespace.
	pub vpn: bool,
}

/// A season of a series, with its monitored flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SeasonRecord {
	pub number: i64,
	pub monitored: bool,
}

/// A series of a Sonarr.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SeriesRecord {
	pub id: i64,
	/// The series lifecycle reported by Sonarr, independent of which episodes have files.
	pub airing: &'static str,
	/// How Sonarr numbers this series, including its anime designation.
	pub series_type: &'static str,
	pub title: String,
	pub monitored: bool,
	pub tvdb_id: i64,
	pub path: Option<String>,
	/// The length of an episode, zero when Sonarr has none.
	pub runtime_minutes: i64,
	pub quality_profile_id: i64,
	pub seasons: Vec<SeasonRecord>,
}

/// An episode of a Sonarr.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EpisodeRecord {
	pub id: i64,
	pub series_id: i64,
	pub season: i64,
	pub number: i64,
	pub title: Option<String>,
	pub air_date: Option<i64>,
	pub monitored: bool,
	pub has_file: bool,
	pub file_id: i64,
	pub last_search_at: Option<i64>,
	/// The episode's id at the TV database, which a media server lists it under.
	pub tvdb_id: Option<i64>,
}

/// A movie of a Radarr.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MovieRecord {
	pub id: i64,
	pub title: String,
	pub year: i64,
	pub tmdb_id: i64,
	pub monitored: bool,
	pub has_file: bool,
	pub file_id: i64,
	pub minimum_availability: MinimumAvailability,
	pub in_cinemas: Option<i64>,
	pub digital_release: Option<i64>,
	pub physical_release: Option<i64>,
	pub path: Option<String>,
	pub last_search_at: Option<i64>,
}

/// Whether a file record belongs to an episode or a movie.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileKind {
	Episode,
	Movie,
}

impl FileKind {
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Episode => "episode",
			Self::Movie => "movie",
		}
	}
}

/// What a file record's media info says, as the app read it from the file.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct MediaSummary {
	pub video_codec: Option<String>,
	pub audio_codec: Option<String>,
	pub audio_languages: Option<String>,
	pub subtitles: Option<String>,
	pub resolution: Option<String>,
	pub run_time: Option<String>,
}

/// A file record of an episode or a movie.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FileRecord {
	pub kind: FileKind,
	pub id: i64,
	/// The series of an episode file, the movie of a movie file.
	pub owner_id: i64,
	pub path: Option<String>,
	pub size: i64,
	pub quality: Option<String>,
	pub cutoff_unmet: bool,
	pub media: Option<MediaSummary>,
	pub added_at: Option<i64>,
}

/// A settings object of an app as it was read, with every secret taken out.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SettingsSnapshot {
	pub app: String,
	/// Which object: `media_management`, `quality_profiles`, `indexers`.
	pub name: &'static str,
	/// The object as JSON, secrets redacted.
	pub body: String,
}

/// The library of one Sonarr or Radarr.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LibraryApp {
	pub name: String,
	/// [`Kind::Sonarr`] or [`Kind::Radarr`].
	pub kind: Option<Kind>,
	/// The app's place among the apps of its kind, for [`item_id`].
	pub instance: u32,
	pub series: Vec<SeriesRecord>,
	pub episodes: Vec<EpisodeRecord>,
	pub movies: Vec<MovieRecord>,
	pub files: Vec<FileRecord>,
	/// The ids the app itself lists as wanted and missing, as the last complete read of that
	/// list gave them.
	pub wanted_missing: Option<BTreeSet<i64>>,
	/// Since when the wanted list could not be read, while `wanted_missing` is an older one.
	pub wanted_stale_since: Option<i64>,
	/// Whether this pass read the wanted list in full, so `wanted_missing` is to be kept.
	pub wanted_read: bool,
	/// The app's root folders, as the last read of that list gave them.
	pub roots: Option<Vec<RootRecord>>,
	/// Whether every list of the app was read.
	pub complete: bool,
	/// Since when the library could not be read in full, while these records are the last
	/// complete read. `None` when they are this read's.
	pub stale_since: Option<i64>,
	/// Whether these records came from an earlier read rather than this pass's.
	pub carried: bool,
}

impl LibraryApp {
	/// The key of the app's episode or movie `id`, of the series `series` for an episode.
	#[must_use]
	pub fn episode_key(&self, series: i64, episode: i64) -> ItemKey {
		ItemKey::Episode {
			series: item_id(self.instance, series),
			episode: item_id(self.instance, episode),
		}
	}

	#[must_use]
	pub fn movie_key(&self, movie: i64) -> ItemKey {
		ItemKey::Movie {
			movie: item_id(self.instance, movie),
		}
	}
}

/// An indexer of a Prowlarr and how it stands.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IndexerRecord {
	/// The Prowlarr that lists it.
	pub app: String,
	pub id: i64,
	pub enabled: bool,
	pub disabled_until: Option<i64>,
	pub failing_since: Option<i64>,
	/// Whether this read brought the indexer's status. When it did not, the status above is the
	/// last one read, or none was ever read.
	pub status_read: bool,
	/// Since when the status could not be read, while the one above is the last read's. A status
	/// that is not fresh is no evidence that the indexer recovered.
	pub status_stale_since: Option<i64>,
}

/// A root folder of a Sonarr or Radarr.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RootRecord {
	pub path: Option<String>,
	pub accessible: bool,
}

/// What the media servers list, by the ids the libraries share with them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MediaListing {
	/// The TMDB ids of the movies listed.
	pub movies: BTreeSet<i64>,
	/// The TV database ids of the episodes listed.
	pub episodes: BTreeSet<i64>,
	/// Since when a media server could not be read in full, while this is the last complete
	/// listing.
	pub stale_since: Option<i64>,
	/// Whether every media server was read in full, now or before.
	pub read: bool,
}

/// A request of a request manager, by the ids the libraries share with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RequestRecord {
	pub id: i64,
	/// Whether it asks for a movie rather than a show.
	pub movie: bool,
	pub tmdb_id: i64,
	pub tvdb_id: Option<i64>,
	/// Whether it was approved, so a library should hold what it asks for.
	pub approved: bool,
}

/// The requests of every request manager.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RequestsRead {
	pub records: Vec<RequestRecord>,
	/// Since when a request manager could not be read, while these are the last complete read.
	pub stale_since: Option<i64>,
	/// Whether every request manager was read in full, now or before.
	pub read: bool,
}

/// Everything a full pass reads that changes slowly.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Library {
	pub apps: Vec<LibraryApp>,
	pub indexers: Vec<IndexerRecord>,
	pub settings: Vec<SettingsSnapshot>,
	/// The names of the Prowlarrs configured, answered or not.
	pub prowlarrs: BTreeSet<String>,
	/// The Prowlarrs whose indexer list came in full with this read, an empty one included.
	pub indexers_read: BTreeSet<String>,
	/// The Prowlarrs whose indexer statuses came in full with this read.
	pub statuses_read: BTreeSet<String>,
	/// What the media servers list, when one is configured.
	pub media: Option<MediaListing>,
	/// The requests, when a request manager is configured.
	pub requests: Option<RequestsRead>,
	/// When it was read.
	pub read_at: i64,
}

/// A queue row of a Sonarr or Radarr.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct QueueRecord {
	pub id: i64,
	pub series_id: Option<i64>,
	pub episode_id: Option<i64>,
	pub movie_id: Option<i64>,
	pub season: Option<i64>,
	pub title: Option<String>,
	/// The app's own words, as its API writes them.
	pub status: String,
	pub tracked_status: String,
	pub tracked_state: String,
	pub download_id: Option<String>,
	pub protocol: String,
	pub client_name: Option<String>,
	pub size: u64,
	pub sizeleft: u64,
	/// Every status message and the error message, in the order the app gave them.
	pub messages: Vec<String>,
	pub added_at: Option<i64>,
	pub output_path: Option<String>,
}

impl QueueRecord {
	/// Whether the app could not match the download to anything in its library.
	#[must_use]
	pub const fn unknown_series(&self) -> bool {
		self.series_id.is_none() && self.movie_id.is_none()
	}
}

/// The queue of one Sonarr or Radarr.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct QueueApp {
	pub name: String,
	pub kind: Option<Kind>,
	pub instance: u32,
	/// `None` when the queue could not be read.
	pub rows: Option<Vec<QueueRecord>>,
	/// Whether the queue moved while its pages were read.
	pub shift_seen: bool,
	/// Since when the queue could not be read in full, while `rows` are the last complete read.
	pub stale_since: Option<i64>,
	/// Whether `rows` came from an earlier read rather than this pass's.
	pub carried: bool,
}

/// One transfer of a download client.
#[derive(Debug, Clone, PartialEq)]
pub struct TransferRecord {
	/// The client's id for it: the info-hash for a torrent.
	pub id: String,
	pub name: String,
	pub state: TransferState,
	pub progress_permille: u16,
	pub size: u64,
	pub downloaded: u64,
	/// Seeds the client is connected to.
	pub seeds: Option<u32>,
	pub save_path: Option<String>,
	pub category: Option<String>,
	pub added_at: Option<i64>,
	pub completed_at: Option<i64>,
	/// Its place in the client's queue, as the client counts. Not kept in the database: a list
	/// carried from an earlier read has none, and nothing is moved on it.
	pub queue_position: Option<u32>,
}

/// The transfers of one download client.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ClientRead {
	pub name: String,
	pub kind: Option<Kind>,
	/// `None` when the list could not be read and none was read before.
	pub transfers: Option<Vec<TransferRecord>>,
	/// Since when the list could not be read, while `transfers` are the last complete read.
	pub stale_since: Option<i64>,
	/// Whether `transfers` came from an earlier read rather than this pass's.
	pub carried: bool,
}

/// What the queue pass reads every minute.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct QueueRead {
	pub apps: Vec<QueueApp>,
	pub clients: Vec<ClientRead>,
	pub read_at: i64,
}

/// How every app answered, and how many requests the pass sent.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Reads {
	pub health: Vec<AppHealth>,
	/// Requests sent, by app name, every one of them a read.
	pub requests: Vec<(String, u64)>,
}

impl Reads {
	/// Notes `reach` for the app `name`, keeping the worst answer of the pass.
	pub fn note(&mut self, name: &str, kind: Kind, reach: Reach, vpn: bool) {
		if let Some(health) = self.health.iter_mut().find(|health| health.name == name) {
			if reach != Reach::Up && health.reach == Reach::Up {
				health.reach = reach;
			}
		} else {
			self.health.push(AppHealth {
				name: name.to_owned(),
				kind,
				reach,
				vpn,
			});
		}
	}

	/// Counts one request to `name`.
	pub fn count(&mut self, name: &str) {
		if let Some((_, count)) = self.requests.iter_mut().find(|(app, _)| app == name) {
			*count += 1;
		} else {
			self.requests.push((name.to_owned(), 1));
		}
	}

	/// Every request of the pass.
	#[must_use]
	pub fn total(&self) -> u64 {
		self.requests.iter().map(|(_, count)| count).sum()
	}

	/// Takes in the reads of another part of the pass.
	pub fn merge(&mut self, other: Self) {
		for health in other.health {
			self.note(&health.name, health.kind, health.reach, health.vpn);
		}
		for (name, count) in other.requests {
			if let Some((_, mine)) = self.requests.iter_mut().find(|(app, _)| *app == name) {
				*mine += count;
			} else {
				self.requests.push((name, count));
			}
		}
	}
}
