//! Sonarr's records, as far as octarr reads them.
//!
//! Checked against the `OpenAPI` file of API v3 in Sonarr's `main` branch (Sonarr 4.0). A model
//! holds the fields a state tracker needs and ignores the rest. Only an id is required: any other
//! field that is missing or null reads as empty, so one odd record does not fail a whole list.

use serde::{Deserialize, Serialize};

use crate::http::{or_default, tolerant_enum};
use crate::time::{Timestamp, lenient};

tolerant_enum! {
	/// Where a series stands. `SeriesStatusType` in the API.
	pub enum SeriesStatus {
		/// More episodes are expected.
		Continuing => "continuing",
		/// The series is over.
		Ended => "ended",
		/// Nothing has aired yet.
		Upcoming => "upcoming",
		/// The series was removed from its metadata source.
		Deleted => "deleted",
	}
}

tolerant_enum! {
	/// How a series numbers its episodes. `SeriesTypes` in the API.
	pub enum SeriesType {
		/// By season and episode.
		Standard => "standard",
		/// By air date.
		Daily => "daily",
		/// By absolute episode number.
		Anime => "anime",
	}
}

tolerant_enum! {
	/// What the download client says about a queue item. `QueueStatus` in the API, whose own
	/// `unknown` value reads as `Unknown("unknown")`.
	pub enum QueueStatus {
		/// Waiting in the download client.
		Queued => "queued",
		/// Paused in the download client.
		Paused => "paused",
		/// Downloading.
		Downloading => "downloading",
		/// Downloaded, waiting for Sonarr to import it.
		Completed => "completed",
		/// The download failed.
		Failed => "failed",
		/// The download client reports a problem.
		Warning => "warning",
		/// Held back by a delay profile.
		Delay => "delay",
		/// The download client cannot be reached.
		DownloadClientUnavailable => "downloadClientUnavailable",
		/// Waiting for a retry with another indexer.
		Fallback => "fallback",
	}
}

tolerant_enum! {
	/// How Sonarr judges a tracked download. `TrackedDownloadStatus` in the API.
	pub enum TrackedDownloadStatus {
		/// Nothing wrong.
		Ok => "ok",
		/// Needs attention: `statusMessages` say why.
		Warning => "warning",
		/// Failed.
		Error => "error",
	}
}

tolerant_enum! {
	/// Where a tracked download is on its way into the library. `TrackedDownloadState` in the API.
	pub enum TrackedDownloadState {
		/// Still downloading.
		Downloading => "downloading",
		/// Downloaded, and something stops the import.
		ImportBlocked => "importBlocked",
		/// Downloaded, waiting to be imported.
		ImportPending => "importPending",
		/// Being imported.
		Importing => "importing",
		/// Imported.
		Imported => "imported",
		/// Failed, waiting to be handled.
		FailedPending => "failedPending",
		/// Failed.
		Failed => "failed",
		/// Ignored by the user.
		Ignored => "ignored",
	}
}

tolerant_enum! {
	/// How a release is downloaded. `DownloadProtocol` in the API.
	pub enum DownloadProtocol {
		/// From usenet.
		Usenet => "usenet",
		/// As a torrent.
		Torrent => "torrent",
	}
}

tolerant_enum! {
	/// Where a command stands. `CommandStatus` in the API.
	pub enum CommandStatus {
		/// Waiting for a worker.
		Queued => "queued",
		/// Running.
		Started => "started",
		/// Finished.
		Completed => "completed",
		/// Stopped by an error.
		Failed => "failed",
		/// Stopped before it finished.
		Aborted => "aborted",
		/// Cancelled before it started.
		Cancelled => "cancelled",
		/// Left behind by a restart.
		Orphaned => "orphaned",
	}
}

tolerant_enum! {
	/// How a finished command went. `CommandResult` in the API.
	pub enum CommandResult {
		/// It did what it was for.
		Successful => "successful",
		/// It ran and did not do what it was for.
		Unsuccessful => "unsuccessful",
	}
}

tolerant_enum! {
	/// What started a command. `CommandTrigger` in the API.
	pub enum CommandTrigger {
		/// Not said.
		Unspecified => "unspecified",
		/// A user.
		Manual => "manual",
		/// The schedule.
		Scheduled => "scheduled",
	}
}

/// What `system/status` reports. `SystemResource` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemStatus {
	/// The app's version, such as `4.0.15.2941`.
	#[serde(default, deserialize_with = "or_default")]
	pub version: String,
	/// The app's name.
	#[serde(default)]
	pub app_name: Option<String>,
	/// The name the user gave this instance.
	#[serde(default)]
	pub instance_name: Option<String>,
	/// The release branch it runs.
	#[serde(default)]
	pub branch: Option<String>,
	/// The path it is served under.
	#[serde(default)]
	pub url_base: Option<String>,
	/// When it started.
	#[serde(default, deserialize_with = "lenient")]
	pub start_time: Option<Timestamp>,
}

/// Counts of a season's episodes. `SeasonStatisticsResource` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SeasonStatistics {
	/// Episodes that have a file.
	#[serde(default)]
	pub episode_file_count: i64,
	/// Monitored episodes that have aired.
	#[serde(default)]
	pub episode_count: i64,
	/// Every episode of the season.
	#[serde(default)]
	pub total_episode_count: i64,
	/// Bytes on disk.
	#[serde(default)]
	pub size_on_disk: i64,
	/// When the next episode airs.
	#[serde(default, deserialize_with = "lenient")]
	pub next_airing: Option<Timestamp>,
	/// When the last episode aired.
	#[serde(default, deserialize_with = "lenient")]
	pub previous_airing: Option<Timestamp>,
}

/// One season of a series. `SeasonResource` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Season {
	/// The season's number. Season 0 holds the specials.
	#[serde(default)]
	pub season_number: i64,
	/// Whether Sonarr looks for its episodes.
	#[serde(default)]
	pub monitored: bool,
	/// Counts of its episodes, when Sonarr sends them.
	#[serde(default)]
	pub statistics: Option<SeasonStatistics>,
}

/// Counts of a series' episodes. `SeriesStatisticsResource` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SeriesStatistics {
	/// Seasons.
	#[serde(default)]
	pub season_count: i64,
	/// Episodes that have a file.
	#[serde(default)]
	pub episode_file_count: i64,
	/// Monitored episodes that have aired.
	#[serde(default)]
	pub episode_count: i64,
	/// Every episode of the series.
	#[serde(default)]
	pub total_episode_count: i64,
	/// Bytes on disk.
	#[serde(default)]
	pub size_on_disk: i64,
}

/// One series. `SeriesResource` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Series {
	/// Sonarr's id of the series.
	pub id: i64,
	/// The title.
	#[serde(default, deserialize_with = "or_default")]
	pub title: String,
	/// Where the series stands.
	#[serde(default)]
	pub status: SeriesStatus,
	/// Whether the series is over.
	#[serde(default)]
	pub ended: bool,
	/// Whether Sonarr looks for its episodes.
	#[serde(default)]
	pub monitored: bool,
	/// Its seasons, with their monitored flags.
	#[serde(default, deserialize_with = "or_default")]
	pub seasons: Vec<Season>,
	/// The quality profile it uses.
	#[serde(default)]
	pub quality_profile_id: i64,
	/// How it numbers its episodes.
	#[serde(default)]
	pub series_type: SeriesType,
	/// Its id at the TVDB.
	#[serde(default)]
	pub tvdb_id: i64,
	/// Its folder on disk.
	#[serde(default)]
	pub path: Option<String>,
	/// When its first episode aired.
	#[serde(default, deserialize_with = "lenient")]
	pub first_aired: Option<Timestamp>,
	/// When its last episode aired.
	#[serde(default, deserialize_with = "lenient")]
	pub last_aired: Option<Timestamp>,
	/// When its next episode airs.
	#[serde(default, deserialize_with = "lenient")]
	pub next_airing: Option<Timestamp>,
	/// When its previous episode aired.
	#[serde(default, deserialize_with = "lenient")]
	pub previous_airing: Option<Timestamp>,
	/// When it was added to Sonarr.
	#[serde(default, deserialize_with = "lenient")]
	pub added: Option<Timestamp>,
	/// Counts of its episodes, when Sonarr sends them.
	#[serde(default)]
	pub statistics: Option<SeriesStatistics>,
}

/// One episode. `EpisodeResource` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Episode {
	/// Sonarr's id of the episode.
	pub id: i64,
	/// The series it belongs to.
	pub series_id: i64,
	/// The id of its file, or 0 when it has none.
	#[serde(default)]
	pub episode_file_id: i64,
	/// Its season.
	#[serde(default)]
	pub season_number: i64,
	/// Its number in the season.
	#[serde(default)]
	pub episode_number: i64,
	/// Its number counted across seasons, where the series has one.
	#[serde(default)]
	pub absolute_episode_number: Option<i64>,
	/// The title.
	#[serde(default)]
	pub title: Option<String>,
	/// The day it airs where it is made, as `YYYY-MM-DD`.
	#[serde(default)]
	pub air_date: Option<String>,
	/// The moment it airs.
	#[serde(default, deserialize_with = "lenient")]
	pub air_date_utc: Option<Timestamp>,
	/// When Sonarr last searched for it.
	#[serde(default, deserialize_with = "lenient")]
	pub last_search_time: Option<Timestamp>,
	/// Whether it has a file.
	#[serde(default)]
	pub has_file: bool,
	/// Whether Sonarr looks for it.
	#[serde(default)]
	pub monitored: bool,
}

/// A quality, such as `WEBDL-1080p`. `Quality` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Quality {
	/// Sonarr's id of the quality.
	#[serde(default)]
	pub id: i64,
	/// Its name.
	#[serde(default)]
	pub name: Option<String>,
	/// Its vertical resolution, or 0 when it has none.
	#[serde(default)]
	pub resolution: i64,
}

/// The quality of a release or a file. `QualityModel` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QualityModel {
	/// The quality.
	#[serde(default)]
	pub quality: Option<Quality>,
}

/// What Sonarr read from a media file. `MediaInfoResource` in the API.
#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaInfo {
	/// Audio bits per second.
	#[serde(default)]
	pub audio_bitrate: i64,
	/// Audio channels, such as 5.1.
	#[serde(default)]
	pub audio_channels: f64,
	/// The audio codec.
	#[serde(default)]
	pub audio_codec: Option<String>,
	/// The audio languages, joined with `/`.
	#[serde(default)]
	pub audio_languages: Option<String>,
	/// How many audio streams.
	#[serde(default)]
	pub audio_stream_count: i64,
	/// Video bits per sample.
	#[serde(default)]
	pub video_bit_depth: i64,
	/// Video bits per second.
	#[serde(default)]
	pub video_bitrate: i64,
	/// The video codec.
	#[serde(default)]
	pub video_codec: Option<String>,
	/// Frames per second.
	#[serde(default)]
	pub video_fps: f64,
	/// The dynamic range, such as `HDR`, or empty for standard.
	#[serde(default)]
	pub video_dynamic_range: Option<String>,
	/// The kind of dynamic range, such as `HDR10`.
	#[serde(default)]
	pub video_dynamic_range_type: Option<String>,
	/// Width and height, such as `1920x1080`.
	#[serde(default)]
	pub resolution: Option<String>,
	/// The running time, as Sonarr formats it.
	#[serde(default)]
	pub run_time: Option<String>,
	/// Progressive or interlaced.
	#[serde(default)]
	pub scan_type: Option<String>,
	/// The subtitle languages, joined with `/`.
	#[serde(default)]
	pub subtitles: Option<String>,
}

/// The file of one or more episodes. `EpisodeFileResource` in the API.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EpisodeFile {
	/// Sonarr's id of the file.
	pub id: i64,
	/// The series it belongs to.
	pub series_id: i64,
	/// Its season.
	#[serde(default)]
	pub season_number: i64,
	/// Its path inside the series' folder.
	#[serde(default)]
	pub relative_path: Option<String>,
	/// Its full path.
	#[serde(default)]
	pub path: Option<String>,
	/// Its size, in bytes.
	#[serde(default)]
	pub size: i64,
	/// When Sonarr imported it.
	#[serde(default, deserialize_with = "lenient")]
	pub date_added: Option<Timestamp>,
	/// The name of the release it came from.
	#[serde(default)]
	pub scene_name: Option<String>,
	/// The group that released it.
	#[serde(default)]
	pub release_group: Option<String>,
	/// Its quality.
	#[serde(default)]
	pub quality: Option<QualityModel>,
	/// What Sonarr read from the file itself.
	#[serde(default)]
	pub media_info: Option<MediaInfo>,
	/// Whether a better quality is still wanted.
	#[serde(default)]
	pub quality_cutoff_not_met: bool,
}

/// Why a tracked download needs attention. `TrackedDownloadStatusMessage` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusMessage {
	/// What the messages are about, usually a file or the release.
	#[serde(default)]
	pub title: Option<String>,
	/// The messages.
	#[serde(default, deserialize_with = "or_default")]
	pub messages: Vec<String>,
}

/// One item of the queue. `QueueResource` in the API.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueItem {
	/// Sonarr's id of the item.
	pub id: i64,
	/// The series it is for. `None` for a download Sonarr could not match.
	#[serde(default)]
	pub series_id: Option<i64>,
	/// The episode it is for.
	#[serde(default)]
	pub episode_id: Option<i64>,
	/// The season it is for.
	#[serde(default)]
	pub season_number: Option<i64>,
	/// The release's title.
	#[serde(default)]
	pub title: Option<String>,
	/// What the download client says about it.
	#[serde(default)]
	pub status: QueueStatus,
	/// How Sonarr judges it.
	#[serde(default)]
	pub tracked_download_status: TrackedDownloadStatus,
	/// Where it is on its way into the library.
	#[serde(default)]
	pub tracked_download_state: TrackedDownloadState,
	/// Why it needs attention.
	#[serde(default, deserialize_with = "or_default")]
	pub status_messages: Vec<StatusMessage>,
	/// The download client's error, if it has one.
	#[serde(default)]
	pub error_message: Option<String>,
	/// The download client's id for it: a torrent's hash in upper case, a usenet job's id.
	#[serde(default)]
	pub download_id: Option<String>,
	/// How it is downloaded.
	#[serde(default)]
	pub protocol: DownloadProtocol,
	/// The name of the download client that holds it.
	#[serde(default)]
	pub download_client: Option<String>,
	/// The name of the indexer it came from.
	#[serde(default)]
	pub indexer: Option<String>,
	/// Where the download client saves it.
	#[serde(default)]
	pub output_path: Option<String>,
	/// Its size, in bytes.
	#[serde(default)]
	pub size: f64,
	/// Bytes still to download.
	#[serde(default)]
	pub sizeleft: f64,
	/// The time left, as Sonarr formats it.
	#[serde(default)]
	pub timeleft: Option<String>,
	/// When it is expected to finish.
	#[serde(default, deserialize_with = "lenient")]
	pub estimated_completion_time: Option<Timestamp>,
	/// When it was grabbed.
	#[serde(default, deserialize_with = "lenient")]
	pub added: Option<Timestamp>,
	/// Whether its episode already has a file.
	#[serde(default)]
	pub episode_has_file: bool,
	/// Its quality.
	#[serde(default)]
	pub quality: Option<QualityModel>,
}

/// One entry of a quality profile: a quality, or a group of them.
/// `QualityProfileQualityItemResource` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QualityProfileItem {
	/// The id of a group.
	#[serde(default)]
	pub id: Option<i64>,
	/// The name of a group.
	#[serde(default)]
	pub name: Option<String>,
	/// The quality, for an entry that is not a group.
	#[serde(default)]
	pub quality: Option<Quality>,
	/// The entries of a group.
	#[serde(default, deserialize_with = "or_default")]
	pub items: Vec<Self>,
	/// Whether the profile accepts it.
	#[serde(default)]
	pub allowed: bool,
}

/// A quality profile. `QualityProfileResource` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QualityProfile {
	/// Sonarr's id of the profile.
	pub id: i64,
	/// Its name.
	#[serde(default)]
	pub name: Option<String>,
	/// Whether a file is replaced by a better one.
	#[serde(default)]
	pub upgrade_allowed: bool,
	/// The id of the quality, or group, at which upgrades stop.
	#[serde(default)]
	pub cutoff: i64,
	/// Its qualities, worst first.
	#[serde(default, deserialize_with = "or_default")]
	pub items: Vec<QualityProfileItem>,
}

/// One command: a task Sonarr runs. `CommandResource` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Command {
	/// Sonarr's id of the command.
	pub id: i64,
	/// Its name, such as `RefreshSeries`.
	#[serde(default)]
	pub name: Option<String>,
	/// Its last message.
	#[serde(default)]
	pub message: Option<String>,
	/// Where it stands.
	#[serde(default)]
	pub status: CommandStatus,
	/// How it went, once it finished. `unknown` until then.
	#[serde(default)]
	pub result: CommandResult,
	/// What started it.
	#[serde(default)]
	pub trigger: CommandTrigger,
	/// When it was queued.
	#[serde(default, deserialize_with = "lenient")]
	pub queued: Option<Timestamp>,
	/// When it started.
	#[serde(default, deserialize_with = "lenient")]
	pub started: Option<Timestamp>,
	/// When it ended.
	#[serde(default, deserialize_with = "lenient")]
	pub ended: Option<Timestamp>,
	/// The error that stopped it.
	#[serde(default)]
	pub exception: Option<String>,
}

/// One page of a paged list, as Sonarr wraps it. `PagingResource` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", bound(deserialize = "T: Deserialize<'de>"))]
pub(super) struct PageEnvelope<T> {
	#[serde(default)]
	pub total_records: u64,
	#[serde(default = "Vec::new", deserialize_with = "or_default")]
	pub records: Vec<T>,
}
