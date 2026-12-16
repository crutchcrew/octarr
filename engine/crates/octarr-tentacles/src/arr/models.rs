//! The records Sonarr, Radarr and Prowlarr write in one shape.
//!
//! The three apps grew from one code base, and a few of their records are still the same. A type
//! lives here only when every field it reads has the same name, type and values in each app that
//! uses it, checked against the OpenAPI files of Sonarr 4.0.20 and Radarr 7.0.3 (API v3) and of
//! Prowlarr 3.1.0 (API v1). A record that differs between the apps, such as a queue item, stays
//! with its app.
//!
//! As in every tentacle, only an id is required: any other field that is missing or null reads as
//! empty, so one odd record does not fail a whole list.

use serde::{Deserialize, Serialize};

use crate::http::{or_default, tolerant_enum};
use crate::time::{Timestamp, lenient};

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
		/// Downloaded, waiting for the app to import it.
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
	/// How the app judges a tracked download. `TrackedDownloadStatus` in the API.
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

/// A quality, such as `WEBDL-1080p`. `Quality` in the API.
///
/// Radarr also writes a `modifier` here, and the two apps name a quality's source differently.
/// Neither is read: the id, the name and the resolution are the same in both.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Quality {
	/// The app's id of the quality.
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

/// What the app read from a media file. `MediaInfoResource` in the API.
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
	/// The running time, as the app formats it.
	#[serde(default)]
	pub run_time: Option<String>,
	/// Progressive or interlaced.
	#[serde(default)]
	pub scan_type: Option<String>,
	/// The subtitle languages, joined with `/`.
	#[serde(default)]
	pub subtitles: Option<String>,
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
	/// The app's id of the profile.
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

/// One command: a task the app runs. `CommandResource` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Command {
	/// The app's id of the command.
	pub id: i64,
	/// Its name, such as `RssSync`.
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

/// One page of a paged list, as the apps wrap it. `PagingResource` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", bound(deserialize = "T: Deserialize<'de>"))]
pub(super) struct PageEnvelope<T> {
	#[serde(default)]
	pub total_records: u64,
	#[serde(default = "Vec::new", deserialize_with = "or_default")]
	pub records: Vec<T>,
}

/// A folder the app files its library under. `RootFolderResource` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RootFolder {
	/// The app's id of the folder.
	pub id: i64,
	/// Its path, as the app sees it.
	#[serde(default)]
	pub path: Option<String>,
	/// Whether the app can reach it.
	#[serde(default)]
	pub accessible: bool,
	/// The free space on it, in bytes.
	#[serde(default)]
	pub free_space: Option<i64>,
}

/// A label the app attaches to records. `TagResource` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Tag {
	/// The app's id of the tag.
	pub id: i64,
	/// Its label.
	#[serde(default)]
	pub label: Option<String>,
}
