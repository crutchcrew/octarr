//! Radarr's records, as far as octarr reads them.
//!
//! Checked against the OpenAPI file of API v3 at Radarr's tag `v7.0.3.10918`, and compared
//! with the files of 5.6, 5.28, 6.4 and 7.1. Of the fields read here, only a movie's
//! `releaseDate` and `lastSearchTime` are newer than 5.6, and they read as `None` there. A model
//! holds the fields a state tracker needs and ignores the rest. Only an id is required: any other
//! field that is missing or null reads as empty, so one odd record does not fail a whole list.
//!
//! The records Radarr writes in the same shape as Sonarr live in the crate's `arr` module.

use serde::{Deserialize, Serialize};

use crate::arr::{
	DownloadProtocol, MediaInfo, QualityModel, QueueStatus, StatusMessage, TrackedDownloadState,
	TrackedDownloadStatus,
};
use crate::http::{or_default, tolerant_enum};
use crate::time::{Timestamp, lenient};

tolerant_enum! {
	/// Where a movie stands on its way to a release. `MovieStatusType` in the API. Radarr uses
	/// the same values for the earliest state it should look for a movie in.
	pub enum MovieStatus {
		/// To be announced.
		Tba => "tba",
		/// Announced, and not in cinemas yet.
		Announced => "announced",
		/// In cinemas.
		InCinemas => "inCinemas",
		/// Released on disc or for streaming.
		Released => "released",
		/// Removed from its metadata source.
		Deleted => "deleted",
	}
}

/// Counts of a movie's files. `MovieStatisticsResource` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MovieStatistics {
	/// How many files the movie has.
	#[serde(default)]
	pub movie_file_count: i64,
	/// Bytes on disk.
	#[serde(default)]
	pub size_on_disk: i64,
}

/// The collection a movie belongs to, as a movie names it. `MovieCollectionResource` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MovieCollection {
	/// The collection's title.
	#[serde(default)]
	pub title: Option<String>,
	/// The collection's id at TMDB, which [`Collection::tmdb_id`] matches.
	#[serde(default)]
	pub tmdb_id: i64,
}

/// One movie. `MovieResource` in the API.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Movie {
	/// Radarr's id of the movie.
	pub id: i64,
	/// The title.
	#[serde(default, deserialize_with = "or_default")]
	pub title: String,
	/// The year it came out.
	#[serde(default)]
	pub year: i64,
	/// Its id at TMDB.
	#[serde(default)]
	pub tmdb_id: i64,
	/// Its id at IMDb, such as `tt0000000`.
	#[serde(default)]
	pub imdb_id: Option<String>,
	/// Whether Radarr looks for it.
	#[serde(default)]
	pub monitored: bool,
	/// Whether it has a file. Radarr leaves this out of a movie it lists inside another record,
	/// which reads as `false`.
	#[serde(default, deserialize_with = "or_default")]
	pub has_file: bool,
	/// The id of its file, or 0 when it has none.
	#[serde(default)]
	pub movie_file_id: i64,
	/// Where it stands on its way to a release.
	#[serde(default)]
	pub status: MovieStatus,
	/// The earliest state Radarr looks for it in.
	#[serde(default)]
	pub minimum_availability: MovieStatus,
	/// Whether it has reached that state, so a search can find it.
	#[serde(default)]
	pub is_available: bool,
	/// When it came to cinemas.
	#[serde(default, deserialize_with = "lenient")]
	pub in_cinemas: Option<Timestamp>,
	/// When it came out on disc.
	#[serde(default, deserialize_with = "lenient")]
	pub physical_release: Option<Timestamp>,
	/// When it came out for streaming.
	#[serde(default, deserialize_with = "lenient")]
	pub digital_release: Option<Timestamp>,
	/// The date Radarr counts the movie as out from. It works this out from the three dates above
	/// and the minimum availability.
	#[serde(default, deserialize_with = "lenient")]
	pub release_date: Option<Timestamp>,
	/// The language it was made in, as the app names it.
	#[serde(default)]
	pub original_language: Option<crate::sonarr::OriginalLanguage>,
	/// The quality profile it uses.
	#[serde(default)]
	pub quality_profile_id: i64,
	/// Its folder on disk.
	#[serde(default)]
	pub path: Option<String>,
	/// The root folder its folder is in.
	#[serde(default)]
	pub root_folder_path: Option<String>,
	/// Bytes on disk.
	#[serde(default, deserialize_with = "or_default")]
	pub size_on_disk: i64,
	/// When it was added to Radarr.
	#[serde(default, deserialize_with = "lenient")]
	pub added: Option<Timestamp>,
	/// When Radarr last searched for it.
	#[serde(default, deserialize_with = "lenient")]
	pub last_search_time: Option<Timestamp>,
	/// Its file, when it has one.
	#[serde(default)]
	pub movie_file: Option<MovieFile>,
	/// The collection it belongs to, when it belongs to one.
	#[serde(default)]
	pub collection: Option<MovieCollection>,
	/// Counts of its files, when Radarr sends them.
	#[serde(default)]
	pub statistics: Option<MovieStatistics>,
}

/// The file of a movie. `MovieFileResource` in the API.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MovieFile {
	/// Radarr's id of the file.
	pub id: i64,
	/// The movie it belongs to.
	#[serde(default)]
	pub movie_id: i64,
	/// Its path inside the movie's folder.
	#[serde(default)]
	pub relative_path: Option<String>,
	/// Its full path.
	#[serde(default)]
	pub path: Option<String>,
	/// Its size, in bytes.
	#[serde(default)]
	pub size: i64,
	/// When Radarr imported it.
	#[serde(default, deserialize_with = "lenient")]
	pub date_added: Option<Timestamp>,
	/// The name of the release it came from.
	#[serde(default)]
	pub scene_name: Option<String>,
	/// The group that released it.
	#[serde(default)]
	pub release_group: Option<String>,
	/// The cut, such as a director's cut.
	#[serde(default)]
	pub edition: Option<String>,
	/// The path it had in the download, before the import renamed it.
	#[serde(default)]
	pub original_file_path: Option<String>,
	/// Its quality.
	#[serde(default)]
	pub quality: Option<QualityModel>,
	/// What Radarr read from the file itself.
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
	/// Radarr's id of the item.
	pub id: i64,
	/// The movie it is for. `None` for a download Radarr could not match.
	#[serde(default)]
	pub movie_id: Option<i64>,
	/// The release's title.
	#[serde(default)]
	pub title: Option<String>,
	/// What the download client says about it.
	#[serde(default)]
	pub status: QueueStatus,
	/// How Radarr judges it.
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
	/// The time left, as Radarr formats it.
	#[serde(default)]
	pub timeleft: Option<String>,
	/// When it is expected to finish.
	#[serde(default, deserialize_with = "lenient")]
	pub estimated_completion_time: Option<Timestamp>,
	/// When it was grabbed.
	#[serde(default, deserialize_with = "lenient")]
	pub added: Option<Timestamp>,
	/// Its quality.
	#[serde(default)]
	pub quality: Option<QualityModel>,
}

/// One movie of a collection, whether Radarr has it or not. `CollectionMovieResource` in the API.
/// It has no id of Radarr's: its id at TMDB names it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectionMovie {
	/// Its id at TMDB.
	#[serde(default)]
	pub tmdb_id: i64,
	/// Its id at IMDb.
	#[serde(default)]
	pub imdb_id: Option<String>,
	/// The title.
	#[serde(default)]
	pub title: Option<String>,
	/// The year it came out.
	#[serde(default)]
	pub year: i64,
	/// Where it stands on its way to a release.
	#[serde(default)]
	pub status: MovieStatus,
	/// Whether Radarr has it as a movie.
	#[serde(default)]
	pub is_existing: bool,
	/// Whether it is on the list of movies never to add.
	#[serde(default)]
	pub is_excluded: bool,
}

/// One collection: a set of movies that belong together, with the settings Radarr gives to each
/// one it adds from the set. `CollectionResource` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Collection {
	/// Radarr's id of the collection.
	pub id: i64,
	/// The title.
	#[serde(default)]
	pub title: Option<String>,
	/// Its id at TMDB.
	#[serde(default)]
	pub tmdb_id: i64,
	/// Whether Radarr adds its movies as they are announced.
	#[serde(default)]
	pub monitored: bool,
	/// The root folder a movie added from it goes to.
	#[serde(default)]
	pub root_folder_path: Option<String>,
	/// The quality profile a movie added from it gets.
	#[serde(default)]
	pub quality_profile_id: i64,
	/// Whether Radarr searches for a movie when it adds it from the collection.
	#[serde(default)]
	pub search_on_add: bool,
	/// The earliest state a movie added from it is looked for in.
	#[serde(default)]
	pub minimum_availability: MovieStatus,
	/// Its movies.
	#[serde(default, deserialize_with = "or_default")]
	pub movies: Vec<CollectionMovie>,
	/// How many of its movies Radarr does not have.
	#[serde(default)]
	pub missing_movies: i64,
	/// The ids of its tags.
	#[serde(default, deserialize_with = "or_default")]
	pub tags: Vec<i64>,
}

/// How Radarr handles files. `MediaManagementConfigResource` in the API, as far as it says what
/// happens to a file that is deleted or imported.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
	clippy::struct_excessive_bools,
	reason = "each is one of Radarr's own on/off settings, read as Radarr writes it"
)]
pub struct MediaManagementConfig {
	/// The folder a deleted file is moved to. `None` or empty when there is none: a file Radarr
	/// deletes is then gone.
	#[serde(default)]
	pub recycle_bin: Option<String>,
	/// After how many days a file in the recycle bin is removed. 0 keeps it until a user empties
	/// the bin.
	#[serde(default)]
	pub recycle_bin_cleanup_days: i64,
	/// Whether a movie stops being monitored when its file is deleted from disk.
	#[serde(default)]
	pub auto_unmonitor_previously_downloaded_movies: bool,
	/// Whether a movie gets its folder before it has a file.
	#[serde(default)]
	pub create_empty_movie_folders: bool,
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
	/// Whether Radarr reads the media info of a file.
	#[serde(default)]
	pub enable_media_info: bool,
}
