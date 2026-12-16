//! The words of the kernel: classes, modes, statuses, who acts, what an action is aimed at and
//! what it would replace.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::auth::Principal;

/// How much an action can change, and so who may let it run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-actions.ts"))]
pub enum Class {
	/// Reads and reports. Never calls an app with a write.
	A0,
	/// Changes nothing that can't be changed back through the same app.
	A1,
	/// Changes what an app keeps, within the playbook's bounds and the class's budget.
	A2,
	/// Needs the owner: it waits for a decision.
	A3,
	/// Nothing octarr may fix itself: the owner is told.
	Esc,
}

impl Class {
	pub const ALL: [Self; 5] = [Self::A0, Self::A1, Self::A2, Self::A3, Self::Esc];

	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::A0 => "a0",
			Self::A1 => "a1",
			Self::A2 => "a2",
			Self::A3 => "a3",
			Self::Esc => "esc",
		}
	}

	#[must_use]
	pub fn parse(text: &str) -> Option<Self> {
		Self::ALL.into_iter().find(|class| class.as_str() == text)
	}

	/// Whether an action of this class only runs once the owner said so.
	#[must_use]
	pub const fn needs_owner(self) -> bool {
		matches!(self, Self::A3 | Self::Esc)
	}
}

impl fmt::Display for Class {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.as_str())
	}
}

/// The global mode: how far the kernel goes on its own. It is a ceiling: no service's or
/// playbook's own mode goes past it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-actions.ts"))]
pub enum Mode {
	/// Decide and record, write nothing: every proposal becomes a shadow row.
	Observe,
	/// A1 runs; A2 and A3 wait for the owner.
	Assist,
	/// A1 and A2 run; A3 waits for the owner.
	Auto,
}

impl Mode {
	pub const ALL: [Self; 3] = [Self::Observe, Self::Assist, Self::Auto];

	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Observe => "observe",
			Self::Assist => "assist",
			Self::Auto => "auto",
		}
	}

	#[must_use]
	pub fn parse(text: &str) -> Option<Self> {
		Self::ALL.into_iter().find(|mode| mode.as_str() == text)
	}
}

/// A service's or a playbook's own mode. Ordered from the narrowest: the mode a playbook follows
/// is the narrowest of its own, its service's and the global one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-actions.ts"))]
pub enum PlaybookMode {
	/// Proposals are refused and recorded as blocked.
	Off,
	Observe,
	Assist,
	Auto,
}

impl PlaybookMode {
	pub const ALL: [Self; 4] = [Self::Off, Self::Observe, Self::Assist, Self::Auto];

	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Off => "off",
			Self::Observe => "observe",
			Self::Assist => "assist",
			Self::Auto => "auto",
		}
	}

	#[must_use]
	pub fn parse(text: &str) -> Option<Self> {
		Self::ALL.into_iter().find(|mode| mode.as_str() == text)
	}

	/// The highest class that runs without the owner's answer in this mode; `None` when nothing
	/// runs at all.
	#[must_use]
	pub const fn runs_up_to(self) -> Option<Class> {
		match self {
			Self::Off | Self::Observe => None,
			Self::Assist => Some(Class::A1),
			Self::Auto => Some(Class::A2),
		}
	}
}

impl From<Mode> for PlaybookMode {
	fn from(mode: Mode) -> Self {
		match mode {
			Mode::Observe => Self::Observe,
			Mode::Assist => Self::Assist,
			Mode::Auto => Self::Auto,
		}
	}
}

/// Where a row of the ledger stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-actions.ts"))]
pub enum Status {
	/// Proposed in observe mode: recorded, never sent.
	Shadow,
	/// Admitted and written down; the app has not been called yet.
	Pending,
	/// The app is being called: it may have applied the change.
	Executing,
	/// Called, and the read-back found the change.
	Succeeded,
	/// Called and not applied, or refused before the call.
	Failed,
	/// A guard stopped it before the call.
	Blocked,
	/// Succeeded, then changed back through the kernel.
	Undone,
	/// Interrupted by a restart: it may have been applied, and is read back before anything else.
	NeedsReverify,
}

impl Status {
	pub const ALL: [Self; 8] = [
		Self::Shadow,
		Self::Pending,
		Self::Executing,
		Self::Succeeded,
		Self::Failed,
		Self::Blocked,
		Self::Undone,
		Self::NeedsReverify,
	];

	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Shadow => "shadow",
			Self::Pending => "pending",
			Self::Executing => "executing",
			Self::Succeeded => "succeeded",
			Self::Failed => "failed",
			Self::Blocked => "blocked",
			Self::Undone => "undone",
			Self::NeedsReverify => "needs_reverify",
		}
	}

	#[must_use]
	pub fn parse(text: &str) -> Option<Self> {
		Self::ALL.into_iter().find(|status| status.as_str() == text)
	}
}

/// Who proposed an action, or answered a decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-actions.ts"))]
pub enum ActorKind {
	/// A service's own playbook.
	Playbook,
	/// A person, signed in.
	User,
	/// A script with an API token.
	Token,
}

impl ActorKind {
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Playbook => "playbook",
			Self::User => "user",
			Self::Token => "token",
		}
	}

	#[must_use]
	pub fn parse(text: &str) -> Option<Self> {
		[Self::Playbook, Self::User, Self::Token]
			.into_iter()
			.find(|kind| kind.as_str() == text)
	}
}

/// Who acts: a playbook, a user by id, or an API token by id. Every write a person or a script
/// asks for carries their id into the ledger.
///
/// Beside the id it carries the principal: who stands behind the actor. A person is their own;
/// a token is its agent's, `agent:<name>`, as the admin who made it named the agent, so one agent
/// holding two tokens, made by two admins or one, is still one proposer, and two agents are two.
/// A token made for no agent is one of its own. A person signed in is never the same principal as
/// a token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-actions.ts"))]
pub struct Actor {
	pub kind: ActorKind,
	/// The user's or the token's id; `null` for a playbook.
	pub id: Option<String>,
	/// `user:<id>` or `agent:<id>`; `null` for a playbook.
	pub principal: Option<String>,
}

impl Actor {
	/// A service's playbook.
	#[must_use]
	pub const fn playbook() -> Self {
		Self {
			kind: ActorKind::Playbook,
			id: None,
			principal: None,
		}
	}

	#[must_use]
	pub fn user(id: impl Into<String>) -> Self {
		let id = id.into();

		Self {
			kind: ActorKind::User,
			principal: Some(format!("user:{id}")),
			id: Some(id),
		}
	}

	/// An API token of the agent `agent`. Every token of one agent is the same principal,
	/// whichever admin made it.
	#[must_use]
	pub fn token(id: impl Into<String>, agent: impl fmt::Display) -> Self {
		Self {
			kind: ActorKind::Token,
			id: Some(id.into()),
			principal: Some(format!("agent:{agent}")),
		}
	}

	/// The actor a request under `/api/v1/` acts as.
	#[must_use]
	pub fn of(principal: &Principal) -> Self {
		match principal {
			Principal::Session(session) => Self::user(session.user.id),
			Principal::Token(grant) => Self::token(grant.id.clone(), &grant.agent),
		}
	}

	/// Whether `other` is this actor, or acts for the same principal.
	#[must_use]
	pub fn same_as(&self, other: &Self) -> bool {
		self == other
			|| (self.kind == other.kind && self.id.is_some() && self.id == other.id)
			|| (self.principal.is_some() && self.principal == other.principal)
	}

	/// `user:<id>`, `token:<id>` or `playbook`, for the settings' "by" columns.
	#[must_use]
	pub fn label(&self) -> String {
		match &self.id {
			Some(id) => format!("{}:{id}", self.kind.as_str()),
			None => self.kind.as_str().to_owned(),
		}
	}
}

/// One concrete thing an action is aimed at: a download by hash, an episode by id. Never a
/// pattern: the kernel refuses one.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-actions.ts"))]
pub struct Target {
	/// What kind of thing: `download`, `episode`, `series`.
	pub kind: String,
	/// Which one.
	pub id: String,
}

impl Target {
	#[must_use]
	pub fn new(kind: impl Into<String>, id: impl Into<String>) -> Self {
		Self {
			kind: kind.into(),
			id: id.into(),
		}
	}
}

/// One file or transfer an action would replace or remove.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-actions.ts"))]
pub struct Replaced {
	/// `file` for a file of the library, `transfer` for a download client's transfer.
	pub kind: String,
	/// Its path or name, as the app reports it.
	pub name: String,
	/// Its size in bytes, when known.
	#[serde(default)]
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub size: Option<u64>,
}

impl Replaced {
	/// The kind of a file of the library: replacing one is always the owner's call.
	pub const LIBRARY_FILE: &'static str = "file";
}

/// What an action would cost, listed before it runs: what it replaces or removes, and whether
/// that list was read from the app rather than guessed. The kernel fills it in from the
/// playbook's own read of the app; a proposer can't supply it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-actions.ts"))]
pub struct Preview {
	/// The cost in a sentence.
	#[serde(default)]
	pub summary: Option<String>,
	/// Every file or transfer it replaces or removes.
	#[serde(default)]
	pub replaces: Vec<Replaced>,
	/// Whether the list was read back from the app. An action whose list is unverified waits for
	/// the owner.
	#[serde(default)]
	pub verified: bool,
}

/// What a replacing playbook's handler read from the app about what an action would replace,
/// right before it is judged ([`Handler::replacement`](super::Handler::replacement)).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Replacement {
	/// The cost in a sentence.
	pub summary: Option<String>,
	/// Every file or transfer it would replace or remove, as the app lists them now.
	pub replaces: Vec<Replaced>,
	/// Whether what it removes goes to a recycle bin it can be brought back from.
	pub recycle_bin: bool,
	/// Whether what it brings is of a lower quality than what it replaces.
	pub downgrade: bool,
}

impl Replacement {
	/// The preview the ledger and the decision show.
	#[must_use]
	pub fn preview(&self) -> Preview {
		Preview {
			summary: self.summary.clone(),
			replaces: self.replaces.clone(),
			verified: true,
		}
	}
}

/// An action a playbook, a page or a script asks the kernel for.
///
/// It says what to do and to what, and nothing the kernel decides by: what it would replace and
/// what a standing rule about it covers come from the playbook's own read of the app, so a field
/// a caller adds for them is refused rather than believed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Proposal {
	pub playbook: String,
	pub target: Target,
	/// What it does, in a sentence.
	pub description: String,
	/// What the playbook's handler needs to do it.
	#[serde(default)]
	pub params: serde_json::Value,
	/// Ask the owner even where the class would let it run: a script preparing a decision.
	#[serde(default)]
	pub ask: bool,
	/// How a decision about it reads, when one is made.
	#[serde(default)]
	pub decision: Option<DecisionDraft>,
	/// Only observe it, in whichever mode its playbook is by the time the kernel judges it: a
	/// proposer whose earlier step was only observed never lets a later one act. A playbook the
	/// owner switched off still blocks it, and a never rule too: those come first.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub observe: bool,
}

impl Proposal {
	/// A proposal of `playbook` for `target`, with nothing else said.
	#[must_use]
	pub fn new(
		playbook: impl Into<String>,
		target: Target,
		description: impl Into<String>,
	) -> Self {
		Self {
			playbook: playbook.into(),
			target,
			description: description.into(),
			params: serde_json::Value::Null,
			ask: false,
			decision: None,
			observe: false,
		}
	}

	#[must_use]
	pub fn params(mut self, params: serde_json::Value) -> Self {
		self.params = params;
		self
	}

	#[must_use]
	pub fn ask(mut self, draft: DecisionDraft) -> Self {
		self.ask = true;
		self.decision = Some(draft);
		self
	}

	/// The proposal only observed, whichever mode its playbook is in. One switched off, or under
	/// a never rule, still blocks it.
	#[must_use]
	pub const fn observe_only(mut self) -> Self {
		self.observe = true;
		self
	}
}

/// How a decision reads, when the proposer has more to say than the description.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DecisionDraft {
	#[serde(default)]
	pub title: Option<String>,
	#[serde(default)]
	pub summary: Option<String>,
	/// The incident the question belongs to, so a later one about it finds it.
	#[serde(default)]
	pub incident_key: Option<String>,
	/// How long the owner has before the default applies, in seconds.
	#[serde(default)]
	pub deadline_seconds: Option<u64>,
}

/// What a guard stopped, as the ledger's `guard_reason` names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Guard {
	/// The playbook or its service is switched off.
	Off,
	/// A Never rule covers the target.
	Never,
	/// Safe mode is engaged.
	SafeMode,
	/// An app the action needs, or the network, is down.
	Outage,
	/// The class's hourly or daily budget is spent.
	BlastRadius,
	/// The playbook tried this target as often as it may.
	AttemptCap,
	/// The state the action was meant for is gone, or what it would replace can't be read.
	PreCheck,
	/// What it would bring is worse than what it replaces.
	NoDowngrade,
	/// Nothing octarr may do itself: the owner is told, and nothing is sent.
	Escalation,
	/// A batch names more than a tenth of what the playbook keeps track of.
	LibraryBlastRadius,
}

impl Guard {
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Off => "off",
			Self::Never => "never_rule",
			Self::SafeMode => "safe_mode",
			Self::Outage => "outage",
			Self::BlastRadius => "blast_radius",
			Self::AttemptCap => "attempt_cap",
			Self::PreCheck => "pre_check",
			Self::NoDowngrade => "no_downgrade",
			Self::Escalation => "escalation",
			Self::LibraryBlastRadius => "library_blast_radius",
		}
	}
}

/// Whether an Always or Never rule lets a playbook act on something.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-actions.ts"))]
pub enum Policy {
	Always,
	Never,
}

impl Policy {
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Always => "always",
			Self::Never => "never",
		}
	}

	#[must_use]
	pub fn parse(text: &str) -> Option<Self> {
		[Self::Always, Self::Never]
			.into_iter()
			.find(|policy| policy.as_str() == text)
	}
}

/// Where a decision stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-decisions.ts"))]
pub enum DecisionStatus {
	Open,
	Answered,
	/// Nobody answered by the deadline, and the default applied.
	DefaultApplied,
	Expired,
	Cancelled,
}

impl DecisionStatus {
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Open => "open",
			Self::Answered => "answered",
			Self::DefaultApplied => "default_applied",
			Self::Expired => "expired",
			Self::Cancelled => "cancelled",
		}
	}

	#[must_use]
	pub fn parse(text: &str) -> Option<Self> {
		[
			Self::Open,
			Self::Answered,
			Self::DefaultApplied,
			Self::Expired,
			Self::Cancelled,
		]
		.into_iter()
		.find(|status| status.as_str() == text)
	}
}
