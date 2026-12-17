//! What the healer's API answers, as the pages read it. Every time is Unix milliseconds.

use serde::Serialize;

/// One reconcile pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-overview.ts"))]
pub struct PassSummary {
	/// `full` when the libraries were read too, `queue` when only the queues and clients were.
	pub kind: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub started_at: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub finished_at: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub duration_ms: i64,
	/// Whether every app answered every read.
	pub complete: bool,
	/// Requests the pass sent, every one a read.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub requests: i64,
}

/// The numbers of the last pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-overview.ts"))]
pub struct HealerCounts {
	/// Tracked items: monitored episodes and movies.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub items: i64,
	/// Items the apps list as wanted and missing.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub missing: i64,
	/// Items past their time budget.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub overdue: i64,
	/// Overdue items no known cause explains.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub unexplained: i64,
	/// Aired episodes in seasons nobody monitors.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub not_covered: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub queue_rows: i64,
	/// Queue rows no download client lists any more.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub ghosts: i64,
	/// Queue rows the app could not match to its library.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub unknown_series: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub transfers: i64,
	/// Messages the dictionary does not know, in the last pass.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub unknown_messages: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub incidents_open: i64,
	/// Sources whose last complete read stands in for one that failed.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub stale_sources: i64,
	/// Approved requests of a request manager.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub requests_approved: i64,
	/// Approved requests no library holds.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub requests_unmatched: i64,
}

/// How many items are in one state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-overview.ts"))]
pub struct StateCount {
	pub state: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub count: i64,
}

/// An incident on record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-overview.ts"))]
pub struct IncidentRow {
	/// What `incidents/{id}` reads: a link names an incident by it, not by its key.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub id: i64,
	pub key: String,
	/// The catalogue id: `F-Q9`.
	pub cause: String,
	/// What the cause is, in a few words.
	pub cause_title: String,
	pub state: String,
	pub priority: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub items: i64,
	/// What the incident is about: a service, a season, a download.
	pub scope: String,
	/// What healer would do, were it allowed to act.
	pub proposal: String,
	/// The fields the diagnosis rests on, as `field = value`.
	pub evidence: Vec<String>,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub since: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub last_seen_at: i64,
}

/// One app as the healer last read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-overview.ts"))]
pub struct AppRow {
	pub name: String,
	pub kind: String,
	/// `up`, `timeout`, `unauthorized`, `server_error`, `unreachable` or `unreadable`.
	pub reach: String,
	/// Whether it lives in the VPN's network namespace.
	pub vpn: bool,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub last_ok_at: Option<i64>,
	/// Since when its library could not be read in full; the last complete read stands in.
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub library_stale_since: Option<i64>,
	/// Since when its queue or transfer list could not be read in full.
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub queue_stale_since: Option<i64>,
	/// Since when its wanted list could not be read; the last one read stands in.
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub wanted_stale_since: Option<i64>,
}

/// An item past its time budget.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-overview.ts"))]
pub struct OverdueItem {
	pub key: String,
	pub app: String,
	/// The series and episode, or the movie, as the app names them.
	pub title: String,
	pub state: String,
	pub cause: Option<String>,
	/// "Why is it missing?", in one sentence.
	pub explanation: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub state_since: i64,
}

/// What `GET /api/v1/healer/overview` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-overview.ts"))]
pub struct OverviewAnswer {
	/// The last pass; `null` before the first.
	pub last_pass: Option<PassSummary>,
	/// The last full pass, when the libraries were read.
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub last_full_at: Option<i64>,
	/// Passes on record.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub passes: i64,
	pub counts: HealerCounts,
	pub states: Vec<StateCount>,
	pub incidents: Vec<IncidentRow>,
	pub apps: Vec<AppRow>,
	/// The longest overdue items, at most fifty.
	pub overdue: Vec<OverdueItem>,
}

/// A season in the coverage grid.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-library.ts"))]
pub struct SeasonCell {
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub number: i64,
	pub monitored: bool,
	/// `complete`, `missing`, `not_covered`, `unmonitored`, `not_due` or `partial`.
	pub status: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub episodes: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub aired: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub present: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub missing: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub queued: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub not_covered: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub not_due: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub overdue: i64,
}

/// Regular episodes that have finished airing. Specials and future releases never count as gaps.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-library.ts"))]
pub struct SeriesProgress {
	/// Sonarr's series status, independent of the download history.
	pub airing: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub aired: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub absent: i64,
	/// Whether the most recently aired episode has no file.
	pub latest_missing: bool,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub latest_season: Option<i64>,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub latest_episode: Option<i64>,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub next_air_at: Option<i64>,
}

/// A series and its seasons.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-library.ts"))]
pub struct SeriesRow {
	pub app: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub id: i64,
	pub title: String,
	pub monitored: bool,
	pub progress: SeriesProgress,
	pub seasons: Vec<SeasonCell>,
}

/// A movie.
#[expect(
	clippy::struct_excessive_bools,
	reason = "Each flag is a column of the page, read on its own"
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-library.ts"))]
pub struct MovieRow {
	pub app: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub id: i64,
	pub title: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub year: i64,
	pub monitored: bool,
	pub has_file: bool,
	/// Its state; `null` when nobody monitors it.
	pub state: Option<String>,
	pub missing: bool,
	pub overdue: bool,
	pub cause: Option<String>,
}

/// Totals of the grid.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-library.ts"))]
pub struct LibraryTotals {
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub series: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub movies: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub present: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub missing: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub not_covered: i64,
	/// Aired seasons nobody monitors.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub seasons_unmonitored: i64,
	/// Whether some app's wanted list could not be read, so `missing` is from an older list.
	pub wanted_stale: bool,
	/// Whether some app's library could not be read, so its rows are from an older read.
	pub library_stale: bool,
}

/// The ids one app lists as wanted and missing, as its last complete read of that list gave
/// them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-library.ts"))]
pub struct WantedList {
	pub app: String,
	/// `episode` or `movie`.
	pub kind: String,
	/// The app's own ids of the episodes or movies, in order.
	#[cfg_attr(feature = "ts", ts(type = "Array<number>"))]
	pub ids: Vec<i64>,
	/// Since when the list could not be read; these ids are then from the last read.
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub stale_since: Option<i64>,
}

/// What `GET /api/v1/healer/library` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-library.ts"))]
pub struct LibraryAnswer {
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub last_full_at: Option<i64>,
	pub totals: LibraryTotals,
	/// What each app lists as wanted and missing.
	pub wanted: Vec<WantedList>,
	pub series: Vec<SeriesRow>,
	pub movies: Vec<MovieRow>,
}

/// The transfer a queue row is joined to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-queue.ts"))]
pub struct TransferLink {
	/// A Downloads lookup that works even when a hash in the app's text is redacted.
	pub reference: String,
	pub client: String,
	pub id: String,
	pub name: String,
	pub state: String,
	/// Thousandths done.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub progress: i64,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub seeds: Option<i64>,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub last_progress_at: Option<i64>,
}

/// A queue row, joined or explained.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-queue.ts"))]
pub struct QueueRow {
	pub item_key: Option<String>,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub incident_id: Option<i64>,
	pub app: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub id: i64,
	/// `episode`, `movie` or `unknown`.
	pub kind: String,
	/// The release, as the app names it.
	pub title: Option<String>,
	/// The item, as the library names it.
	pub item: Option<String>,
	pub status: String,
	pub tracked_state: String,
	pub tracked_status: String,
	/// `joined`, `ghost`, `pending` or `unchecked`.
	pub link: String,
	pub unknown_series: bool,
	pub transfer: Option<TransferLink>,
	pub cause: Option<String>,
	pub cause_title: Option<String>,
	pub messages: Vec<String>,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub first_seen_at: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub absent_reads: i64,
}

/// A transfer no queue row is joined to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-queue.ts"))]
pub struct LooseTransfer {
	/// A Downloads lookup that works even when a hash in the app's text is redacted.
	pub reference: String,
	pub client: String,
	pub id: String,
	pub name: String,
	pub state: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub progress: i64,
	pub category: Option<String>,
}

/// What `GET /api/v1/healer/queue` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-queue.ts"))]
pub struct QueueAnswer {
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub observed_at: Option<i64>,
	/// Since when some queue or transfer list could not be read in full; its last complete
	/// read stands in.
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub stale_since: Option<i64>,
	pub rows: Vec<QueueRow>,
	pub transfers: Vec<LooseTransfer>,
}

/// What a webhook call is answered with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-webhook.ts"))]
pub struct WebhookAnswer {
	/// Whether a pass was asked for: a test event asks for none.
	pub refresh: bool,
}
