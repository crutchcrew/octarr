//! The content library contract. Times are Unix milliseconds and sizes are bytes.

use serde::{Deserialize, Serialize};

/// The status shown or selected by a library page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-content.ts"))]
pub enum ContentStatus {
	Available,
	Partial,
	Downloading,
	Queued,
	Importing,
	Stalled,
	ImportBlocked,
	Failed,
	Missing,
	Upcoming,
	Unmonitored,
}

/// The filter shown or selected by a library page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-content.ts"))]
pub enum ContentFilter {
	Issues,
	Available,
	Partial,
	Downloading,
	Queued,
	Importing,
	Stalled,
	ImportBlocked,
	Failed,
	Missing,
	Upcoming,
	Unmonitored,
}

/// The tab shown or selected by a library page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-content.ts"))]
pub enum ContentTab {
	Movies,
	Shows,
	Anime,
}

/// The kind shown or selected by a library page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-content.ts"))]
pub enum ContentKind {
	Movie,
	Series,
}

/// The library query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-content.ts"))]
pub struct ContentQuery {
	/// The tab asked for, or the first one with a match when none was.
	pub tab: ContentTab,
	pub status: Option<ContentFilter>,
	/// Trimmed title words, all required, limited to 200 characters.
	pub q: Option<String>,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub page: i64,
	/// Maximum titles on one page.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub per_page: i64,
}

/// A status facet or counted-item total.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-content.ts"))]
pub struct ContentStatusCount {
	pub status: ContentFilter,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub count: i64,
}

/// A tab and its matching title count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-content.ts"))]
pub struct ContentTabCount {
	pub tab: ContentTab,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub count: i64,
	/// Titles with an issue that match the search, regardless of the selected status.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub issues: i64,
}

/// The library answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-content.ts"))]
pub struct ContentAnswer {
	pub query: ContentQuery,
	/// None until the first full library pass.
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub last_full_at: Option<i64>,
	/// Some library rows stand in for a failed read.
	pub library_stale: bool,
	/// Some queue rows stand in for a failed read.
	pub queue_stale: bool,
	/// Counts matching the status and search, for each tab that holds a title and the current one.
	pub tabs: Vec<ContentTabCount>,
	/// Titles matching this tab and search, regardless of the selected status.
	/// The selected filter is included even when its count is zero.
	pub statuses: Vec<ContentStatusCount>,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub matched: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub pages: i64,
	pub titles: Vec<ContentTitle>,
	/// Queue rows that name no title.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub unmatched_downloads: i64,
}

/// The library title.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-content.ts"))]
pub struct ContentTitle {
	pub app: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub id: i64,
	pub kind: ContentKind,
	pub title: String,
	/// Movie year, absent for series and unknown years.
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub year: Option<i64>,
	/// Whether Sonarr calls the series anime.
	pub anime: bool,
	/// The movie or series monitoring flag.
	pub monitored: bool,
	pub status: ContentStatus,
	/// Counted episodes by status, or the single movie item.
	pub statuses: Vec<ContentStatusCount>,
	/// Counted items asking for attention.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub issues: i64,
	/// Counted episodes finished airing, or a released movie.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub aired: i64,
	/// Aired items with files.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub present: i64,
	/// The next future episode air time.
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub next_air_at: Option<i64>,
	/// The movie item's explanation, or that of a series' first episode with an issue.
	pub note: Option<String>,
	/// The cause's id of the same item, such as `F-S1`.
	pub cause: Option<String>,
	/// Each transfer once, including shared season packs.
	pub downloads: Vec<ContentDownload>,
}

/// The library download.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-content.ts"))]
pub struct ContentDownload {
	/// Opaque reference shared with Downloads, absent without a joined transfer.
	pub reference: Option<String>,
	/// Joined transfer client, falling back to the queue client name.
	pub client: Option<String>,
	/// Release title from the queue row.
	pub release: Option<String>,
	/// Joined transfer state, absent when no transfer was joined.
	pub state: Option<String>,
	/// Thousandths complete, clamped to 0 through 1000.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub progress: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub size: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub size_left: i64,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub seeds: Option<i64>,
	/// The queue cause's id, such as `F-I9`.
	pub cause: Option<String>,
	/// The queue cause description.
	pub problem: Option<String>,
	/// Distinct app messages: at most five on a title, all of them on its items.
	pub messages: Vec<String>,
}

/// The library file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-content-detail.ts"))]
pub struct ContentFile {
	pub quality: Option<String>,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub size: i64,
	pub resolution: Option<String>,
	pub video_codec: Option<String>,
	pub audio_codec: Option<String>,
	pub audio_languages: Option<String>,
	pub subtitles: Option<String>,
	/// The file is below the app's configured quality cutoff.
	pub cutoff_unmet: bool,
}

/// The library item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-content-detail.ts"))]
pub struct ContentItem {
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub id: i64,
	/// The healer item key, absent before observation.
	pub key: Option<String>,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub season: Option<i64>,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub number: Option<i64>,
	pub title: Option<String>,
	/// Episode premiere or earliest movie release.
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub air_date: Option<i64>,
	/// For an episode, its series and season must also be monitored.
	pub monitored: bool,
	pub status: ContentStatus,
	/// Healer item state, absent when unmonitored.
	pub state: Option<String>,
	/// A failure, overdue wait, open incident or blocked upgrade.
	pub issue: bool,
	pub overdue: bool,
	/// The explanation when the item needs attention.
	pub note: Option<String>,
	pub cause: Option<String>,
	/// Human description of the item cause.
	pub cause_title: Option<String>,
	/// Only an incident that remains open.
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub incident_id: Option<i64>,
	/// When the healer item entered its state.
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub since: Option<i64>,
	pub file: Option<ContentFile>,
	/// Each transfer once, including shared season packs.
	pub downloads: Vec<ContentDownload>,
}

/// The library season.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-content-detail.ts"))]
pub struct ContentSeason {
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub number: i64,
	/// The season monitoring flag.
	pub monitored: bool,
	pub status: ContentStatus,
	/// Counted episodes by status.
	pub statuses: Vec<ContentStatusCount>,
	/// Counted items asking for attention.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub issues: i64,
	/// Counted episodes finished airing.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub aired: i64,
	/// Aired items with files.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub present: i64,
	pub episodes: Vec<ContentItem>,
}

/// The library detail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-content-detail.ts"))]
pub struct ContentDetail {
	/// None until the first full library pass.
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub last_full_at: Option<i64>,
	/// Whether the title's app did not answer the last read, so this is as it was before.
	pub library_stale: bool,
	/// Whether a queue or a download client did not answer the last read.
	pub queue_stale: bool,
	pub title: ContentTitle,
	/// Newest first, with specials last.
	pub seasons: Vec<ContentSeason>,
	/// The movie item; absent for series.
	pub movie: Option<ContentItem>,
}
