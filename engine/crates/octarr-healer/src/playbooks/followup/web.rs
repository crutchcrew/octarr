//! What the pages of the checks after import read: `/api/v1/healer/timeline`, `/merges`,
//! `/space` and `/outcomes`. Each answers from the healer's own tables and asks no app; the
//! merges and the space report first bring each open proposal up to where the kernel has it, so
//! an answered decision shows as answered.

use axum::Router;
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::get;
use octarr_core::db::DbError;
use octarr_core::log;
use octarr_core::service::verdicts::VerdictLink;
use octarr_core::service::{Context, json};
use serde::{Deserialize, Serialize};

use super::store;

/// A link to a page of octarr.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-outcomes.ts"))]
pub struct Link {
	pub label: String,
	/// A path of octarr's own.
	pub href: String,
}

impl Link {
	/// A link to `href`, a path of octarr's own; `None` for anything else.
	#[must_use]
	pub fn new(label: impl Into<String>, href: impl Into<String>) -> Option<Self> {
		VerdictLink::new(label, href).map(|link| Self {
			label: link.label,
			href: link.href,
		})
	}

	/// The link as the shared verdicts carry it.
	#[must_use]
	pub fn shared(&self) -> Option<VerdictLink> {
		VerdictLink::new(self.label.clone(), self.href.clone())
	}
}

/// When a request reached one stage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-outcomes.ts"))]
pub struct StageStamp {
	/// `requested`, `approved`, `monitored`, `grabbed`, `downloading`, `imported`,
	/// `in_library` or `complete`.
	pub stage: String,
	/// Unix milliseconds.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub at: i64,
}

/// One request's way from the request app to something playable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-outcomes.ts"))]
pub struct RequestTimeline {
	/// The request app's id of the request.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub request: u64,
	pub title: String,
	/// `movie` or `tv`.
	pub media_type: String,
	/// The matched library entry. Its current availability can change after a request completes.
	pub app: Option<String>,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub media_id: Option<i64>,
	pub progress: Option<crate::web::answers::SeriesProgress>,
	/// Every stage reached, in order, with the first time it was seen.
	pub stages: Vec<StageStamp>,
	/// The furthest stage reached.
	pub stage: Option<String>,
	/// `declined` or `failed`, unless it recovered since.
	pub ending: Option<String>,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub ending_at: Option<i64>,
	/// One sentence on what happens next.
	pub next_step: String,
	/// What is stuck about it, as words.
	pub findings: Vec<String>,
	/// Retries and checks wait while the media server cannot be read.
	pub held: bool,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub updated_at: i64,
}

/// What `GET /api/v1/healer/timeline` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-outcomes.ts"))]
pub struct TimelineAnswer {
	/// The newest first.
	pub requests: Vec<RequestTimeline>,
}

/// A series of an arr, by id and title.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-outcomes.ts"))]
pub struct SeriesRef {
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub id: u64,
	pub title: String,
}

/// A series folded into another upstream, and the migration prepared for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-outcomes.ts"))]
pub struct MergeView {
	pub key: String,
	pub app: String,
	/// The series that stays.
	pub survivor: SeriesRef,
	/// The series removed upstream whose files fill the survivor's gaps.
	pub source: SeriesRef,
	/// The survivor's episodes the source fills: taken out of the search.
	#[cfg_attr(feature = "ts", ts(type = "Array<number>"))]
	pub suppressed: Vec<u64>,
	/// Gaps the source does not explain: still searched for.
	#[cfg_attr(feature = "ts", ts(type = "Array<number>"))]
	pub unexplained: Vec<u64>,
	/// The migration's steps, each in a sentence.
	pub steps: Vec<String>,
	/// Whether the survivor is complete once the migration has run.
	pub completes_survivor: bool,
	/// Whether any step deletes a file. Never true for a migration the healer prepares.
	pub deletes_files: bool,
	/// `prepared`, `importing`, `retiring`, `done` or `blocked`.
	pub status: String,
	/// What became of the latest proposal of its steps: `shadow`, `needs_decision`, ...
	pub proposal: Option<String>,
	/// The decision about it, or its row in the ledger.
	pub decision: Option<Link>,
}

/// What `GET /api/v1/healer/merges` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-outcomes.ts"))]
pub struct MergesAnswer {
	pub merges: Vec<MergeView>,
}

/// A transfer whose space could be given back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-outcomes.ts"))]
pub struct SpaceCandidate {
	pub client: String,
	pub hash: String,
	pub name: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub bytes: u64,
	/// `orphan` or `superseded`.
	pub reason: String,
	/// The pack that replaced it, for a superseded transfer.
	pub pack: Option<String>,
	/// The reason in a sentence.
	pub explanation: String,
	/// What became of the proposal to remove it.
	pub proposal: Option<String>,
	/// The decision about removing it, or its row in the ledger.
	pub decision: Option<Link>,
}

/// What `GET /api/v1/healer/space` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-outcomes.ts"))]
pub struct SpaceAnswer {
	/// Every candidate's bytes together.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub reclaimable_bytes: u64,
	/// Transfers kept back: too recent, seeding to a goal, the last copy of something.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub held: u64,
	/// Imports that were copies rather than hardlinks.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub copies: u64,
	pub candidates: Vec<SpaceCandidate>,
}

/// A file the checks after import have seen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-outcomes.ts"))]
pub struct FileView {
	pub app: String,
	pub kind: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub owner: u64,
	pub path: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub imported_at: i64,
	/// The file it took the place of.
	pub replaced: Option<String>,
	/// What the audit of the file found.
	pub flags: Vec<String>,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub in_library_at: Option<i64>,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub complete_at: Option<i64>,
	/// What became of the import hook's post.
	pub hook: Option<String>,
}

/// Something the checks after import found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-outcomes.ts"))]
pub struct FindingView {
	pub key: String,
	pub kind: String,
	pub item: String,
	pub path: Option<String>,
	pub message: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub since: i64,
}

/// What `GET /api/v1/healer/outcomes` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-outcomes.ts"))]
pub struct OutcomesAnswer {
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub last_run_at: Option<i64>,
	/// Why the media server's listing is not trusted, when it is not.
	pub media_outage: Option<String>,
	pub files: Vec<FileView>,
	pub findings: Vec<FindingView>,
}

#[derive(Serialize)]
struct Unanswered {
	error: &'static str,
	message: &'static str,
}

fn answered<T: Serialize>(result: Result<T, DbError>) -> Response {
	match result {
		Ok(answer) => json(StatusCode::OK, &answer),
		Err(error) => {
			log::warn(format_args!("healer: a page's read failed: {error}"));
			json(
				StatusCode::SERVICE_UNAVAILABLE,
				&Unanswered {
					error: "unavailable",
					message: "The healer's database did not answer.",
				},
			)
		}
	}
}

/// Brings the open proposals up to date; a page still answers with what is stored if that fails.
async fn settled(context: &Context) {
	if let Err(error) = super::job::settle(context).await {
		log::warn(format_args!(
			"healer: the proposals were not brought up to date: {error}"
		));
	}
}

/// The routes, under `/api/v1/healer`.
pub fn routes(context: &Context) -> Router {
	let timeline = context.clone();
	let merges = context.clone();
	let space = context.clone();
	let outcomes = context.clone();

	Router::new()
		.route(
			"/timeline",
			get(move || async move { answered(store::timeline_answer(timeline.db()).await) }),
		)
		.route(
			"/merges",
			get(move || async move {
				settled(&merges).await;
				answered(store::merges_answer(merges.db()).await)
			}),
		)
		.route(
			"/space",
			get(move || async move {
				settled(&space).await;
				answered(store::space_answer(space.db()).await)
			}),
		)
		.route(
			"/outcomes",
			get(move || async move { answered(store::outcomes_answer(outcomes.db()).await) }),
		)
}
