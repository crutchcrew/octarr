//! What the read routes for people and agents answer: the incidents, one incident, why an item
//! is missing, and how complete each show is. Every time is Unix milliseconds.
//!
//! Nothing here carries an app's key, a path on disk or a header: the rows come from the
//! healer's own tables, and the evidence was masked when it was recorded.

use serde::Serialize;

/// One field an incident rests on, as it was read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-incidents.ts"))]
pub struct EvidenceRow {
	/// Where the value was read, such as `transfer.state`.
	pub field: String,
	pub value: String,
}

/// What healer would do about an incident, recorded for review and never carried out while it
/// only observes.
#[expect(
	clippy::struct_excessive_bools,
	reason = "Each flag is a separate fact about the proposal, read on its own"
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-incidents.ts"))]
pub struct ShadowRecord {
	/// The playbook that would run, by its stored name.
	pub playbook: String,
	/// `A0`, `A1`, `A2`, `A3` or `ESC`.
	pub class: String,
	/// What the class means for the owner, in a few words.
	pub class_meaning: String,
	/// What it would do, in one sentence.
	pub summary: String,
	/// What it would act on.
	pub target: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub items: i64,
	/// Whether it deletes data or does something that cannot be undone.
	pub destructive: bool,
	/// What it would do to the files in the library, in plain words.
	pub library_files: String,
	pub replaces_library_file: bool,
	/// Whether the owner could approve it with one tap from a notification.
	pub one_tap: bool,
	/// Always `true` here: the record says what would be done, and nothing was.
	pub observe_only: bool,
}

/// An incident in the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-incidents.ts"))]
pub struct IncidentSummary {
	/// A library title to identify the affected release even when its download hash is private.
	pub example: Option<String>,
	/// What links and cursors name the incident by: a number the engine gave it, which holds
	/// nothing of what the incident is about. `incidents/{id}` reads it.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub id: i64,
	/// What the incident is about, as the diagnosis names it; scrubbed like any text, so not
	/// for links.
	pub key: String,
	/// The catalogue id: `F-Q9`.
	pub cause: String,
	pub cause_title: String,
	/// The stage of the pipeline the cause belongs to: `search`, `import`, …
	pub stage: String,
	/// `open`, `needs_decision`, `acting`, `escalated` or `resolved`.
	pub state: String,
	pub priority: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub items: i64,
	/// What the incident is about: a service, a season, a download.
	pub scope: String,
	/// The apps its items belong to.
	pub apps: Vec<String>,
	/// What healer would do, in one sentence.
	pub proposal: String,
	/// The class of what it would do.
	pub proposal_class: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub since: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub last_seen_at: i64,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub resolved_at: Option<i64>,
}

/// A choice a filter offers, with how many incidents it holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-incidents.ts"))]
pub struct FilterOption {
	pub value: String,
	pub label: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub count: i64,
}

/// The filters the list was asked with, as understood.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-incidents.ts"))]
pub struct IncidentFilters {
	/// Put urgent and high-impact incidents first, then recently resolved incidents.
	pub prioritize: bool,
	/// `active` (the default: every state but resolved), `all`, or one state.
	pub status: String,
	pub cause: Option<String>,
	pub app: Option<String>,
	pub stage: Option<String>,
	/// The most incidents one page lists.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub limit: i64,
}

/// What `GET /api/v1/healer/incidents` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-incidents.ts"))]
pub struct IncidentsAnswer {
	pub filters: IncidentFilters,
	/// A page of matching incidents in the requested order.
	pub incidents: Vec<IncidentSummary>,
	/// Incidents on record, matching or not.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub total: i64,
	/// Incidents that match, on every page.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub matched: i64,
	/// What `after` takes for the next page; `null` on the last one.
	pub next_cursor: Option<String>,
	/// The states, causes, stages and apps on record, to filter by.
	pub states: Vec<FilterOption>,
	pub causes: Vec<FilterOption>,
	pub stages: Vec<FilterOption>,
	pub apps: Vec<FilterOption>,
}

/// An item an incident affects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-incidents.ts"))]
pub struct AffectedItem {
	/// The item's key, which `explain` takes.
	pub key: String,
	/// Its app; `null` when the item is no longer tracked.
	pub app: Option<String>,
	/// `episode` or `movie`.
	pub kind: String,
	pub title: String,
	pub state: Option<String>,
	pub overdue: bool,
	pub explanation: Option<String>,
}

/// What `GET /api/v1/healer/incidents/{key}` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-incidents.ts"))]
pub struct IncidentDetail {
	pub summary: IncidentSummary,
	/// What the cause means, in one line.
	pub cause_description: String,
	/// The incident in plain words: what is wrong, since when, and what would be done.
	pub explanation: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub opened_at: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub failed_verifications: i64,
	pub evidence: Vec<EvidenceRow>,
	pub items: Vec<AffectedItem>,
	pub proposal: ShadowRecord,
}

/// The incident an item belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-explain.ts"))]
pub struct IncidentLink {
	/// What `incidents/{id}` reads.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub id: i64,
	pub key: String,
	pub state: String,
	pub cause: String,
}

/// One item, and why it is where it is.
#[expect(
	clippy::struct_excessive_bools,
	reason = "Each flag is a fact about the item that the explanation rests on"
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-explain.ts"))]
pub struct ItemExplanation {
	/// The item's key; `null` for an episode healer does not track, such as one in a season
	/// nobody monitors.
	pub key: Option<String>,
	pub app: String,
	/// `episode` or `movie`.
	pub kind: String,
	/// The series and episode, or the movie, as the app names them.
	pub title: String,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub series_id: Option<i64>,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub season: Option<i64>,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub episode: Option<i64>,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub movie_id: Option<i64>,
	/// Its state, or `unmonitored` for one nobody monitors.
	pub state: String,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub state_since: Option<i64>,
	pub monitored: bool,
	pub has_file: bool,
	/// When it aired or comes out; `null` when the app does not know.
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub released_at: Option<i64>,
	/// Whether the app's wanted list holds it.
	pub missing: bool,
	/// Whether it is past its time budget.
	pub overdue: bool,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub due_at: Option<i64>,
	/// When its time budget runs out.
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub deadline_at: Option<i64>,
	/// How long it is past that, at the time of the answer.
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub overdue_by_ms: Option<i64>,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub last_search_at: Option<i64>,
	/// The named cause, `F-…`.
	pub cause: Option<String>,
	pub cause_title: Option<String>,
	pub stage: Option<String>,
	/// What the last pass said about it, in one sentence.
	pub explanation: String,
	/// "Why is it missing?", in plain words, from everything above.
	pub why: String,
	pub incident: Option<IncidentLink>,
	pub evidence: Vec<EvidenceRow>,
	/// What healer would do about it, recorded and not done.
	pub proposal: Option<ShadowRecord>,
}

/// What `explain` was asked about, as understood.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-explain.ts"))]
pub struct ExplainQuery {
	pub key: Option<String>,
	/// `episode` or `movie`.
	pub kind: Option<String>,
	pub app: Option<String>,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub series: Option<i64>,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub season: Option<i64>,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub episode: Option<i64>,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub movie: Option<i64>,
	/// A title, or part of one.
	pub q: Option<String>,
}

/// What `GET /api/v1/healer/explain` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-explain.ts"))]
pub struct ExplainAnswer {
	pub query: ExplainQuery,
	/// When the libraries were last read; `null` before the first full pass.
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub last_full_at: Option<i64>,
	/// The items, missing ones first. A named episode or movie is listed whatever its state;
	/// a series or a season lists the episodes that have aired and have no file.
	pub items: Vec<ItemExplanation>,
	/// How many items matched, listed or not.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub matched: i64,
	/// What the answer amounts to, in one sentence.
	pub message: String,
}

/// An aired episode with no file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-completeness.ts"))]
pub struct Gap {
	pub key: Option<String>,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub episode: i64,
	pub title: Option<String>,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub aired_at: Option<i64>,
	pub monitored: bool,
	pub state: String,
	pub overdue: bool,
	pub cause: Option<String>,
	pub cause_title: Option<String>,
	pub explanation: String,
}

/// One season of a show, every count from what the last read of its app gave.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-completeness.ts"))]
pub struct SeasonReport {
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub number: i64,
	pub monitored: bool,
	/// `complete`, `missing`, `not_covered`, `unmonitored`, `not_due` or `partial`.
	pub status: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub episodes: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub aired: i64,
	/// Episodes with a file.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub files: i64,
	/// Episodes the app lists as wanted and missing.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub missing: i64,
	/// Aired episodes with no file in a season nobody monitors.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub not_covered: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub not_due: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub queued: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub overdue: i64,
	/// Aired episodes with no file, whoever monitors them: what a hand count finds missing.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub absent: i64,
	/// Those episodes one by one, with the cause of each; only in a report of named shows.
	pub gaps: Vec<Gap>,
}

/// What a show adds up to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-completeness.ts"))]
pub struct CompletenessTotals {
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub seasons: i64,
	/// Aired seasons above 0 that nobody monitors.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub seasons_unmonitored: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub episodes: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub aired: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub files: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub missing: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub not_covered: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub absent: i64,
}

/// One show and its seasons.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-completeness.ts"))]
pub struct ShowReport {
	pub app: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub id: i64,
	pub title: String,
	pub monitored: bool,
	/// The number the healer keys the show's items by, which a cursor names it by.
	#[serde(skip)]
	#[cfg_attr(feature = "ts", ts(skip))]
	pub item: i64,
	/// Whether every aired episode of every season above 0, monitored or not, has a file.
	pub complete: bool,
	/// The show in one sentence.
	pub verdict: String,
	pub totals: CompletenessTotals,
	pub progress: crate::web::answers::SeriesProgress,
	pub seasons: Vec<SeasonReport>,
}

/// What `completeness` was asked about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-completeness.ts"))]
pub struct CompletenessQuery {
	pub app: Option<String>,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub series: Option<i64>,
	pub q: Option<String>,
	/// Whether only shows with a gap are listed.
	pub incomplete: bool,
	/// The most shows one page lists.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub limit: i64,
	/// Where the page starts, as the engine took the cursor: a number, and nothing else.
	pub after: Option<String>,
}

/// What `GET /api/v1/healer/completeness` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-completeness.ts"))]
pub struct CompletenessAnswer {
	pub query: CompletenessQuery,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub last_full_at: Option<i64>,
	/// Whether some app's library could not be read, so its rows are from an older read.
	pub library_stale: bool,
	/// Whether the gaps of each season are listed: only when shows are named.
	pub detailed: bool,
	pub totals: CompletenessTotals,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub shows_complete: i64,
	/// Shows that match, on every page; `totals` and `showsComplete` count them all.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub matched: i64,
	/// A page of the shows that match, by title.
	pub shows: Vec<ShowReport>,
	/// What `after` takes for the next page; `null` on the last one.
	pub next_cursor: Option<String>,
}

/// What a read route answers when it cannot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Refusal {
	pub error: &'static str,
	pub message: String,
}
