//! Sonarr's records, as far as octarr reads them.
//!
//! Checked against the OpenAPI file of API v3 in Sonarr's `main` branch (Sonarr 4.0). A model
//! holds the fields a state tracker needs and ignores the rest. Only an id is required: any other
//! field that is missing or null reads as empty, so one odd record does not fail a whole list.
//!
//! The records Sonarr writes in the same shape as Radarr live in the crate's `arr` module.

use serde::{Deserialize, Serialize};

use crate::arr::{
	DownloadProtocol, MediaInfo, QualityModel, QueueStatus, StatusMessage, TrackedDownloadState,
	TrackedDownloadStatus,
};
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
	/// The length of an episode in minutes, zero when Sonarr has none. Sonarr counts an episode
	/// as missing only once this long has passed since its air date.
	#[serde(default)]
	pub runtime: i64,
	/// The quality profile it uses.
	#[serde(default)]
	pub quality_profile_id: i64,
	/// How it numbers its episodes.
	#[serde(default)]
	pub series_type: SeriesType,
	/// Its id at the TVDB.
	#[serde(default)]
	pub tvdb_id: i64,
	/// The language it was made in, as the app names it.
	#[serde(default)]
	pub original_language: Option<OriginalLanguage>,
	/// Its id at TMDB, zero when Sonarr has none.
	#[serde(default)]
	pub tmdb_id: i64,
	/// Its id at IMDb, when Sonarr has one.
	#[serde(default, deserialize_with = "or_default")]
	pub imdb_id: Option<String>,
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
	/// Its id at the TV database the apps share.
	#[serde(default)]
	pub tvdb_id: Option<i64>,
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

/// How Sonarr handles files. `MediaManagementConfigResource` in the API, as far as it says what
/// happens to a file that is deleted or imported.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
	clippy::struct_excessive_bools,
	reason = "each is one of Sonarr's own on/off settings, read as Sonarr writes it"
)]
pub struct MediaManagementConfig {
	/// The folder a deleted file is moved to. `None` or empty when there is none: a file Sonarr
	/// deletes is then gone.
	#[serde(default)]
	pub recycle_bin: Option<String>,
	/// After how many days a file in the recycle bin is removed. 0 keeps it until a user empties
	/// the bin.
	#[serde(default)]
	pub recycle_bin_cleanup_days: i64,
	/// Whether an episode stops being monitored when its file is deleted from disk.
	#[serde(default)]
	pub auto_unmonitor_previously_downloaded_episodes: bool,
	/// Whether a series gets its folder before it has a file.
	#[serde(default)]
	pub create_empty_series_folders: bool,
	/// Whether a folder left empty by a deleted or moved file is removed.
	#[serde(default)]
	pub delete_empty_folders: bool,
	/// Whether an import links the download's file instead of copying it.
	#[serde(default)]
	pub copy_using_hardlinks: bool,
	/// Whether an import goes ahead without a look at the free space.
	#[serde(default)]
	pub skip_free_space_check_when_importing: bool,
	/// The free space, in megabytes, an import must leave.
	#[serde(default)]
	pub minimum_free_space_when_importing: i64,
	/// Whether an import brings the files beside the video, such as subtitles.
	#[serde(default)]
	pub import_extra_files: bool,
	/// Whether Sonarr reads the media info of a file.
	#[serde(default)]
	pub enable_media_info: bool,
}

/// The language a series or movie was made in.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct OriginalLanguage {
	/// Its English name, such as `English`.
	#[serde(default)]
	pub name: Option<String>,
}
