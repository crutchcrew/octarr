//! What `/api/v1/core/actions` and `/api/v1/core/decisions` answer with. `bun run types` turns
//! these into the TypeScript the pages read them with.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::model::{
	Actor, Class, DecisionStatus, Mode, PlaybookMode, Policy, Preview, Status, Target,
};

/// One row of the ledger.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-actions.ts"))]
pub struct ActionView {
	pub id: String,
	pub service: String,
	pub playbook: String,
	pub class: Class,
	/// Who proposed it.
	pub actor: Actor,
	pub target: Target,
	pub description: String,
	/// What its handler was given.
	#[cfg_attr(feature = "ts", ts(type = "unknown"))]
	pub params: Value,
	/// What it would replace or remove, listed before it ran.
	pub preview: Option<Preview>,
	/// Whether it deletes data.
	pub destructive: bool,
	pub status: Status,
	/// The guard that stopped it, or what went wrong.
	pub guard_reason: Option<String>,
	/// What the read-back found, in words.
	pub result: Option<String>,
	/// Whether it can be changed back through the kernel now.
	pub undoable: bool,
	/// Whether changing it back destroys something: such an undo is taken only from an admin
	/// on the Ledger page, who confirms it.
	pub undo_destroys: bool,
	/// The row this one undid.
	pub undo_of: Option<String>,
	/// The decision that approved it.
	pub decision_id: Option<String>,
	/// Who answered that decision.
	pub approved_by: Option<Actor>,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub created_at: i64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub updated_at: i64,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub completed_at: Option<i64>,
}

/// The safe-mode latch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-action-settings.ts"))]
pub struct SafeModeView {
	/// While engaged, nothing of class A1 to A3 is sent, until an owner clears it.
	pub engaged: bool,
	pub reason: Option<String>,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub engaged_at: Option<i64>,
	/// `user:<id>`, `token:<id>` or `kernel`.
	pub engaged_by: Option<String>,
	pub cleared_by: Option<String>,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub cleared_at: Option<i64>,
}

/// One registered playbook and the mode it follows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-action-settings.ts"))]
pub struct PlaybookView {
	pub service: String,
	pub playbook: String,
	pub title: String,
	pub class: Class,
	pub destructive: bool,
	/// Only its own service proposes its actions.
	pub service_only: bool,
	/// An approval of its actions is given in person, on the page.
	pub in_person: bool,
	/// The mode it follows now.
	pub mode: PlaybookMode,
	/// Its own mode, when it has one.
	pub own: Option<PlaybookMode>,
	/// Its service's mode, when the service has one.
	pub service_mode: Option<PlaybookMode>,
}

/// One class's budget and how much of it is spent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-action-settings.ts"))]
pub struct BudgetView {
	pub class: Class,
	pub per_hour: u32,
	pub per_day: u32,
	pub last_hour: u32,
	pub last_day: u32,
}

/// Something that is down, said by whoever noticed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-action-settings.ts"))]
pub struct OutageView {
	/// What is down: `app:<name>` for an app the engine's probe can't reach, `<service>/<what>`
	/// for what a service said.
	pub source: String,
	pub reason: String,
}

/// An owner's standing answer, which an admin can take away again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-action-settings.ts"))]
pub struct RuleView {
	pub id: String,
	pub service: String,
	pub playbook: String,
	/// What it covers, as the playbook's handler names it.
	pub scope: Target,
	pub policy: Policy,
	/// The decision whose answer kept it.
	pub decision_id: Option<String>,
	pub created_at: i64,
	pub created_by: String,
}

/// `GET /api/v1/core/actions/mode`: every switch of the kernel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-action-settings.ts"))]
pub struct ActionSettings {
	/// What every playbook without a mode of its own follows.
	pub mode: Mode,
	pub safe_mode: SafeModeView,
	pub playbooks: Vec<PlaybookView>,
	pub budgets: Vec<BudgetView>,
	/// How many times a playbook may try one target before it recovers or the owner resets it.
	pub attempts: u32,
	pub outages: Vec<OutageView>,
	/// The standing answers, newest first.
	pub rules: Vec<RuleView>,
}

/// `GET /api/v1/core/actions`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-actions.ts"))]
pub struct LedgerAnswer {
	/// Newest first.
	pub actions: Vec<ActionView>,
	pub settings: ActionSettings,
}

/// What became of one proposal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-actions.ts"))]
pub enum OutcomeKind {
	/// Recorded in observe mode; nothing was sent.
	Shadow,
	/// A guard stopped it.
	Blocked,
	/// It waits for the owner.
	NeedsDecision,
	/// The world already was as it would have made it.
	AlreadyDone,
	Succeeded,
	Failed,
	/// The read-back could not tell, or the call may have reached the app: it is read again
	/// before anything else.
	Unverified,
	/// Nothing octarr may do itself: the owner was told, and nothing was sent.
	Escalated,
	/// Not taken at all: it named no single item, or the request was too long.
	Refused,
}

/// A link that answers a decision in one tap, for a notification's button. Only the notification
/// outbox holds one: a proposer is never handed it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-actions.ts"))]
pub struct OneTapLink {
	pub choice: String,
	/// The page that answers it, with the signed token in its query.
	pub path: String,
}

/// What became of one proposal, and where it is recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-actions.ts"))]
pub struct Outcome {
	pub result: OutcomeKind,
	pub action_id: Option<String>,
	pub decision_id: Option<String>,
	/// The guard that stopped it.
	pub guard: Option<String>,
	pub message: Option<String>,
}

impl Outcome {
	pub(super) fn new(result: OutcomeKind) -> Self {
		Self {
			result,
			action_id: None,
			decision_id: None,
			guard: None,
			message: None,
		}
	}

	pub(super) fn action(mut self, id: &str) -> Self {
		self.action_id = Some(id.to_owned());
		self
	}

	pub(super) fn message(mut self, message: impl Into<String>) -> Self {
		self.message = Some(message.into());
		self
	}
}

/// `POST /api/v1/core/actions`: what became of each item, in the order asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-actions.ts"))]
pub struct ProposeAnswer {
	pub outcomes: Vec<Outcome>,
}

/// One fixed answer to a decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-decisions.ts"))]
pub struct Choice {
	pub id: String,
	pub label: String,
	/// Whether answering with it runs the prepared action.
	pub executes: bool,
	/// Whether that action deletes or replaces something: confirmed on the page, never one tap.
	pub destructive: bool,
	/// Whether it is given in person only, on the page, never one tap or over the API: its
	/// playbook's approvals are. A decision kept from before this was recorded has none.
	#[serde(default)]
	pub in_person: bool,
}

/// What the owner is told about the inbox, waiting in the outbox for a notification channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-decisions.ts"))]
pub struct NotificationView {
	pub id: String,
	pub decision_id: String,
	/// `created`, `reminder_24h`, `reminder_72h`, `reminder_weekly` or `defaulted`.
	pub kind: String,
	/// When it was due: a late one keeps the time it was meant for.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub due_at: i64,
	/// The answers that destroy nothing, one tap each.
	pub links: Vec<OneTapLink>,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub created_at: i64,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub sent_at: Option<i64>,
}

/// `GET /api/v1/core/decisions/notifications`: the outbox, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-decisions.ts"))]
pub struct NotificationsAnswer {
	pub notifications: Vec<NotificationView>,
}

/// Who answered a decision: a user, a token, or the kernel at the deadline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-decisions.ts"))]
pub struct Answerer {
	pub kind: String,
	pub id: Option<String>,
}

/// One decision of the inbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-decisions.ts"))]
pub struct DecisionView {
	pub id: String,
	pub service: String,
	pub playbook: String,
	pub class: Class,
	pub title: String,
	pub summary: String,
	pub target: Target,
	/// What the prepared action replaces or removes.
	pub preview: Option<Preview>,
	/// The fixed answers, the recommended one first.
	pub choices: Vec<Choice>,
	/// What applies at the deadline: always an answer that changes nothing.
	pub default_choice: String,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub deadline_at: i64,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub reminded_24h_at: Option<i64>,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub reminded_72h_at: Option<i64>,
	pub status: DecisionStatus,
	/// Who prepared it.
	pub proposed_by: Actor,
	pub answered_by: Option<Answerer>,
	pub chosen: Option<String>,
	pub remember: Option<Policy>,
	/// `page`, `api`, `one_tap` or `deadline`.
	pub answered_via: Option<String>,
	/// Whether a notification may answer it with one tap.
	pub one_tap_allowed: bool,
	/// The ledger row the answer led to.
	pub action_id: Option<String>,
	pub incident_key: Option<String>,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub created_at: i64,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub answered_at: Option<i64>,
	/// Whether an answer that runs the action has not put it in the ledger yet.
	pub running: bool,
	/// The decision that asked again because this one's approval no longer held when it ran.
	pub replaced_by: Option<String>,
}

/// `GET /api/v1/core/decisions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-decisions.ts"))]
pub struct DecisionsAnswer {
	/// Waiting for an answer, the nearest deadline first.
	pub open: Vec<DecisionView>,
	/// Answered or defaulted, newest first.
	pub history: Vec<DecisionView>,
}

/// `POST /api/v1/core/decisions/{id}/answer`, and a one-tap answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-decisions.ts"))]
pub struct AnswerOutcome {
	pub decision: DecisionView,
	/// What running the prepared action came to, when the answer ran it.
	pub outcome: Option<Outcome>,
}

/// `GET /api/v1/core/decisions/one-tap`: what a one-tap link would answer, before it does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-decisions.ts"))]
pub struct OneTapAnswer {
	pub decision: DecisionView,
	pub choice: Choice,
}
