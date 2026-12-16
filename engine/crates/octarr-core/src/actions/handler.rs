//! What a service hands the kernel for each of its playbooks: the [`Handler`] that reads the
//! world before and after, and makes the one call in between.

use std::fmt;
use std::sync::Arc;

use serde_json::Value;

use super::WritePermit;
use super::model::{ActorKind, Class, PlaybookMode, Replacement, Target};
use crate::service::BoxFuture;

/// One admitted action, as its handler sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct Planned {
	/// The ledger row's id.
	pub id: String,
	pub service: String,
	pub playbook: String,
	pub class: Class,
	pub target: Target,
	pub params: Value,
	/// When this is an undo: what the action's own call recorded to change it back.
	pub undoing: Option<Value>,
	/// Who proposed it: a playbook of the service itself, a person or a token. `None` where
	/// that is not known, such as when only the reach of a rule is asked; a handler that grants
	/// its own playbooks more than anyone else grants nothing then.
	pub proposed_by: Option<ActorKind>,
	/// The decision whose approving answer runs it, when it waited for one.
	pub decision: Option<String>,
}

/// What the world looked like just before the call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreCheck {
	/// The state the action was meant for is still there.
	Proceed,
	/// The world already is as the action would make it: nothing is sent.
	AlreadyDone(String),
	/// The state the action was meant for is gone: nothing is sent.
	Refuse(String),
}

/// What the read-back after the call found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verified {
	/// The change is there.
	Landed(String),
	/// The change is not there.
	Missing(String),
	/// Something the action must never cause happened: the kernel engages safe mode.
	Violated(String),
}

/// Why a handler could not answer. The text goes to the ledger and the log, so it names what
/// failed and never quotes an app's answer or a credential.
///
/// A failed call is taken to have maybe reached the app (a timeout, a connection cut after the
/// request went out): the row waits for a read-back before anything tries again. Only an error
/// made with [`not_sent`](Self::not_sent), for a request that certainly never left, fails the row
/// outright.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandlerError {
	message: String,
	not_sent: bool,
}

impl HandlerError {
	/// An error after which the app may or may not have the change.
	pub fn new(message: impl Into<String>) -> Self {
		Self {
			message: message.into(),
			not_sent: false,
		}
	}

	/// An error before anything left: refused by the client, no connection, the breaker open.
	pub fn not_sent(message: impl Into<String>) -> Self {
		Self {
			message: message.into(),
			not_sent: true,
		}
	}

	/// Whether the request certainly never reached the app.
	#[must_use]
	pub const fn was_not_sent(&self) -> bool {
		self.not_sent
	}
}

impl fmt::Display for HandlerError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(&self.message)
	}
}

impl std::error::Error for HandlerError {}

/// The work behind one playbook. The kernel calls it in this order:
///
/// 1. [`replacement`](Self::replacement), for a playbook that replaces things, reading what an
///    action would replace from the app; the kernel judges by that and nothing a proposer says;
/// 2. [`pre_check`](Self::pre_check), reading the app again once the guards let it through, an
///    undo included;
/// 3. [`snapshot`](Self::snapshot), what it takes to change it back, written to the ledger with
///    the row before anything is sent. It is the only undo an action has: nothing the call
///    answers can make one up after the write;
/// 4. [`execute`](Self::execute), with the one [`WritePermit`] the kernel minted for this row,
///    bound to the playbook's [operation](Playbook::writes), the [app](Self::app) and the target;
/// 5. [`verify`](Self::verify), reading back whether the change landed.
///
/// After a restart a row that may have been sent is only ever verified, never executed again.
pub trait Handler: Send + Sync + 'static {
	/// What an action would replace, as the app lists it now. Only asked of a playbook that
	/// [replaces](Playbook::replaces); an error makes the action wait for the owner.
	fn replacement<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<Replacement, HandlerError>> {
		let _ = action;
		Box::pin(async {
			Err(HandlerError::not_sent(
				"this playbook can't say what it replaces",
			))
		})
	}

	/// What an Always or Never rule about `action` covers, from what the handler knows of the
	/// app: the series an episode is in. The target itself unless a handler says.
	fn rule_scope(&self, action: &Planned) -> Target {
		action.target.clone()
	}

	/// The instance of the app the call of `action` goes to, as the configuration names it. The
	/// permit is bound to it, so a client of another instance refuses it. `None`, the default,
	/// binds the permit to no app: no tentacle sends a write with it.
	fn app(&self, action: &Planned) -> Option<String> {
		let _ = action;
		None
	}

	/// How many things the playbook keeps track of, for the batch detector: a batch naming more
	/// than a tenth of them pauses. `None` when it can't tell.
	fn library_size(&self) -> BoxFuture<'_, Result<Option<u64>, HandlerError>> {
		Box::pin(async { Ok(None) })
	}

	/// What it takes to change `action` back, read before the call and kept with the row.
	fn snapshot<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<Option<Value>, HandlerError>> {
		let _ = action;
		Box::pin(async { Ok(None) })
	}

	/// Reads what the action is about, right before the call.
	fn pre_check<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<PreCheck, HandlerError>>;

	/// Makes the call. The permit is lent for this call alone.
	fn execute<'a>(
		&'a self,
		action: &'a Planned,
		permit: &'a WritePermit,
	) -> BoxFuture<'a, Result<(), HandlerError>>;

	/// Reads back whether the change of `action` (or, with [`Planned::undoing`], its undo) is in
	/// the app.
	fn verify<'a>(&'a self, action: &'a Planned) -> BoxFuture<'a, Result<Verified, HandlerError>>;

	/// Changes `action` back, with what its snapshot or its call recorded. Unsupported unless a
	/// handler says. Before it, [`pre_check`](Self::pre_check) sees the undo and refuses when the
	/// app no longer holds what the action left, so a change made since is not overwritten.
	fn undo<'a>(
		&'a self,
		action: &'a Planned,
		permit: &'a WritePermit,
	) -> BoxFuture<'a, Result<(), HandlerError>> {
		let _ = (action, permit);
		Box::pin(async { Err(HandlerError::not_sent("this action can't be undone")) })
	}
}

/// A playbook as a service registers it: its class and what its actions may do, and its handler.
#[derive(Clone)]
#[expect(
	clippy::struct_excessive_bools,
	reason = "each is one thing a service declares about its playbook, read by one guard"
)]
pub struct Playbook {
	pub(super) title: String,
	pub(super) class: Class,
	pub(super) destructive: bool,
	pub(super) replaces: bool,
	pub(super) retries: bool,
	/// Only its own service proposes its actions: a person or a script asks through the routes
	/// the service opens for them, which check who is asking.
	pub(super) service_only: bool,
	/// An approval of one of its actions is given in person, by an admin signed in on a page.
	pub(super) in_person: bool,
	/// How many write requests one action's permit allows.
	pub(super) calls: u32,
	/// The one operation its permit allows a tentacle to send.
	pub(super) operation: Option<&'static str>,
	/// What changes one of its actions back, when the playbook says: the inverse operation and
	/// whether it destroys something.
	pub(super) inverse: Option<Inverse>,
	/// Whether its actions take something out of an app: a queue row, a transfer.
	pub(super) removes: bool,
	/// The mode it follows until the owner sets one for it.
	pub(super) starts_in: Option<PlaybookMode>,
	pub(super) handler: Arc<dyn Handler>,
}

/// The undo of a playbook's actions, as the playbook declares it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Inverse {
	pub(super) operation: &'static str,
	pub(super) destructive: bool,
}

impl fmt::Debug for Playbook {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Playbook")
			.field("title", &self.title)
			.field("class", &self.class)
			.field("destructive", &self.destructive)
			.field("replaces", &self.replaces)
			.field("retries", &self.retries)
			.field("service_only", &self.service_only)
			.field("in_person", &self.in_person)
			.field("calls", &self.calls)
			.field("operation", &self.operation)
			.field("inverse", &self.inverse)
			.field("removes", &self.removes)
			.field("starts_in", &self.starts_in)
			.finish_non_exhaustive()
	}
}

impl Playbook {
	/// A playbook named `title` whose actions are of `class` at least.
	pub fn new(title: impl Into<String>, class: Class, handler: impl Handler) -> Self {
		Self {
			title: title.into(),
			class,
			destructive: false,
			replaces: false,
			retries: false,
			service_only: false,
			in_person: false,
			calls: 1,
			operation: None,
			inverse: None,
			removes: false,
			starts_in: None,
			handler: Arc::new(handler),
		}
	}

	/// Its actions delete data. A decision about one is never answered with one tap.
	#[must_use]
	pub fn destructive(mut self) -> Self {
		self.destructive = true;
		self
	}

	/// Its actions replace or remove files or transfers. The kernel reads what from
	/// [`Handler::replacement`] before judging each: one that can't be read is refused, one that
	/// replaces a file of the library or removes what no recycle bin brings back is destructive and
	/// waits for the owner's confirmation, and one that downgrades is refused.
	#[must_use]
	pub fn replaces(mut self) -> Self {
		self.replaces = true;
		self
	}

	/// Only its own service proposes its actions. A proposal from anyone else, a person or a
	/// script through the kernel's own routes, is refused: the service opens routes of its own
	/// for what a person may ask, and those check who is asking.
	#[must_use]
	pub fn service_only(mut self) -> Self {
		self.service_only = true;
		self
	}

	/// The one operation of a tentacle its actions send, such as a download client's
	/// `pause`. A permit allows that operation and no other; a playbook that names none gets a
	/// permit no tentacle sends a write with.
	#[must_use]
	pub fn writes(mut self, operation: &'static str) -> Self {
		self.operation = Some(operation);
		self
	}

	/// An undo of its actions sends `operation`, such as a download client's `resume` for a
	/// `pause`, and `destroys` says whether that undo destroys something. Its permit allows that
	/// operation and no other. A playbook that declares none is undone with its own operation,
	/// and its undo destroys as much as the action did.
	#[must_use]
	pub fn undone_by(mut self, operation: &'static str, destroys: bool) -> Self {
		self.inverse = Some(Inverse {
			operation,
			destructive: destroys,
		});
		self
	}

	/// The operation an undo's permit allows.
	pub(super) fn undo_operation(&self) -> Option<&'static str> {
		self.inverse
			.map_or(self.operation, |inverse| Some(inverse.operation))
	}

	/// Whether the undo of an action that destroyed (`destroyed`) something destroys something.
	pub(super) fn undo_destroys(&self, destroyed: bool) -> bool {
		self.inverse
			.map_or(destroyed, |inverse| inverse.destructive)
	}

	/// Each action makes `calls` write requests, all at its own target: its permit allows that
	/// many and no more. One unless a playbook says.
	#[must_use]
	pub fn calls(mut self, calls: u32) -> Self {
		self.calls = calls.max(1);
		self
	}

	/// Its actions delete something from an app (a row from an arr's queue, say, or a download
	/// from its client), whatever their class: a person or a token proposes one only with the
	/// authority of A2, and below that it waits for the owner.
	#[must_use]
	pub fn removes(mut self) -> Self {
		self.removes = true;
		self
	}

	/// It follows `mode` until the owner sets a mode for it: a new playbook that should only
	/// record what it would do starts in [`PlaybookMode::Observe`], whatever the global mode. Like
	/// any playbook's own mode it only narrows: it never goes past the global or the service's.
	#[must_use]
	pub fn starts_in(mut self, mode: PlaybookMode) -> Self {
		self.starts_in = Some(mode);
		self
	}

	/// An approval of one of its actions is given in person: by an admin signed in, on the
	/// decisions page or on a page of its own service through
	/// [`ServiceActions::answer`](super::ServiceActions::answer), as a destructive choice is,
	/// though it destroys nothing. No token approves one, no one-tap link is offered for it, and no
	/// standing Always rule answers for the owner. Denying stays open to anyone who may answer.
	#[must_use]
	pub fn approved_in_person(mut self) -> Self {
		self.in_person = true;
		self
	}

	/// Its actions try something again. They stop during an outage, as destructive ones do.
	#[must_use]
	pub fn retries(mut self) -> Self {
		self.retries = true;
		self
	}

	#[must_use]
	pub fn title(&self) -> &str {
		&self.title
	}

	#[must_use]
	pub fn class(&self) -> Class {
		self.class
	}
}
