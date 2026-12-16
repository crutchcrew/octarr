//! The action kernel: the one way anything in octarr changes something in an app.
//!
//! octarr reads freely and writes only through here. A tentacle marks every request it makes as
//! a read or a write, and a write cannot be built without a [`WriteSpend`] taken from a
//! [`WritePermit`]. Only the kernel mints one, for one admitted action at a time, and only from
//! proof that the action's row is already in the ledger as executing. Every service's playbooks, every button of the pages and every call
//! of a script with an API token come through the same path of [`Kernel`].
//!
//! # The path of one action
//!
//! 1. **The per-item rule.** A proposal names one concrete thing. A pattern, a wildcard or a word
//!    for everything is refused before anything is recorded; a list is proposed item by item.
//! 2. **The class.** At least the playbook's. An action that replaces files or transfers lists
//!    them, read back from the app, or it waits for the owner (class A3).
//! 3. **Rules and modes.** A Never rule blocks it; a playbook switched off blocks it; in observe
//!    mode (the global switch, or the service's or playbook's own) it becomes a shadow row and
//!    nothing is sent.
//! 4. **The owner.** A3 and ESC, and anything a proposer asked about, become a decision in the
//!    inbox, unless the owner approved it or said Always for it.
//! 5. **Safe mode, outages, budgets and attempts.** Safe mode stops every write; an outage stops
//!    destructive actions, retries and A2 and up; each class has an hourly and a daily budget; a
//!    playbook tries one target a few times a day at most.
//! 6. **Pre-check, ledger, call, post-check.** The handler reads the world again; the guards run
//!    once more in the transaction that writes the row as pending; the row moves to executing; the
//!    kernel mints the permit and lends it to the call; the handler reads back whether the change
//!    landed. "Done" means read back.
//!
//! After a restart every row left pending or executing is moved to `needs_reverify` and read
//! back ([`Kernel::recover`]). Nothing is sent a second time.

mod decisions;
mod guards;
mod handler;
mod kernel;
mod metrics;
mod model;
mod one_tap;
#[cfg(feature = "e2e-rehearsal")]
mod rehearsal;
mod routes;
mod service;
mod store;
#[cfg(test)]
mod tests;
mod views;

use std::sync::atomic::{AtomicU32, Ordering};

pub use self::decisions::{
	ACKNOWLEDGE, APPROVE, Answer, DENY, ONE_TAP_PAGE, QueuedPage, RESET_ATTEMPTS, Settled,
	UNSENT_MAX, Unsent, Via,
};
pub use self::guards::{
	Budget, Classified, DAY_MS, HOUR_MS, Limits, NotConcrete, classify, concrete,
};
pub use self::handler::{Handler, HandlerError, Planned, Playbook, PreCheck, Verified};
pub use self::kernel::{
	ACTIONS_TOPIC, ActionError, Authority, CORE_SERVICE, DECISIONS_TOPIC, Kernel, Reverified,
	UndoRequest,
};
pub use self::model::{
	Actor, ActorKind, Class, DecisionDraft, DecisionStatus, Mode, PlaybookMode, Policy, Preview,
	Proposal, Replaced, Replacement, Status, Target,
};
#[cfg(feature = "e2e-rehearsal")]
pub use self::rehearsal::register_rehearsal;
pub use self::routes::{SWEEP_JOB, routes, sweep_job};
pub use self::service::ServiceActions;
pub use self::store::{Filter, MAX_LISTED};
pub use self::views::{
	ActionSettings, ActionView, AnswerOutcome, Answerer, BudgetView, Choice, DecisionView,
	DecisionsAnswer, LedgerAnswer, NotificationView, NotificationsAnswer, OneTapAnswer, OneTapLink,
	OutageView, Outcome, OutcomeKind, PlaybookView, ProposeAnswer, RuleView, SafeModeView,
};

/// Proof that the action kernel allowed one write.
///
/// A permit has no public constructor, cannot be copied or cloned, and is lent by reference for
/// the one call it was minted for, so a function that takes `&WritePermit` can only be reached
/// from the kernel:
///
/// ```compile_fail,E0451
/// let permit = octarr_core::actions::WritePermit { grant: todo!() };
/// ```
///
/// Nor can one be copied out of the call it was lent to:
///
/// ```compile_fail,E0599
/// fn keep(permit: &octarr_core::actions::WritePermit) -> octarr_core::actions::WritePermit {
///     permit.clone()
/// }
/// ```
///
/// And the kernel's mint, which takes the row the ledger wrote as executing, is its own:
///
/// ```compile_fail,E0624
/// let mint = octarr_core::actions::WritePermit::mint;
/// ```
///
/// It is bound to what was admitted: the service, the playbook, the one operation the playbook
/// declared, the instance of the app its handler named, the one target, and as many write
/// requests as the playbook said its action makes. A tentacle [takes](Self::take) a
/// [`WriteSpend`] from it for each request, naming what that request does, to which app and to
/// what; the permit refuses anything else, so a pause permit never sends a removal, nor to
/// another app, nor at another transfer.
#[derive(Debug)]
pub struct WritePermit {
	grant: Grant,
}

/// What one side of a permit is bound to.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Bound {
	/// The tests' permit: anything.
	#[cfg(feature = "test-support")]
	Any,
	/// This and nothing else.
	Only(String),
	/// Nothing: the playbook or its handler named none.
	Nothing,
}

impl Bound {
	fn of(value: Option<&str>) -> Self {
		value.map_or(Self::Nothing, |value| Self::Only(value.to_owned()))
	}

	fn allows(&self, value: &str) -> bool {
		match self {
			#[cfg(feature = "test-support")]
			Self::Any => true,
			Self::Only(bound) => bound == value,
			Self::Nothing => false,
		}
	}
}

#[derive(Debug)]
struct Grant {
	service: String,
	playbook: String,
	operation: Bound,
	app: Bound,
	/// `None` only for the tests' permit, which covers any target.
	target: Option<Target>,
	/// Write requests left.
	remaining: AtomicU32,
}

/// Why a permit refused a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermitRefusal {
	/// The request does something the playbook did not declare.
	Operation,
	/// The request goes to another app instance than the one admitted.
	App,
	/// The request is aimed at something the action was not admitted for.
	Target,
	/// The permit has no request left.
	Spent,
}

impl PermitRefusal {
	/// Words for the log and the ledger.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Operation => "the write permit is for another operation",
			Self::App => "the write permit is for another app",
			Self::Target => "the write permit is for another target",
			Self::Spent => "the write permit allows no more requests",
		}
	}
}

impl std::fmt::Display for PermitRefusal {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(self.as_str())
	}
}

impl std::error::Error for PermitRefusal {}

/// One write request a [`WritePermit`] allowed. It has no public constructor and can't be cloned
/// or copied, so a request that carries one is sent once: sending consumes it.
///
/// ```compile_fail,E0599
/// fn twice(spend: &octarr_core::actions::WriteSpend) -> octarr_core::actions::WriteSpend {
///     spend.clone()
/// }
/// ```
#[derive(Debug)]
pub struct WriteSpend {
	_sealed: (),
}

impl WritePermit {
	/// The kernel's mint: only from a row the ledger holds as executing, which only the admitting
	/// transaction writes once every guard let the action through.
	fn mint(
		admitted: &store::Admitted,
		operation: Option<&str>,
		app: Option<&str>,
		calls: u32,
	) -> Self {
		Self {
			grant: Grant {
				service: admitted.service().to_owned(),
				playbook: admitted.playbook().to_owned(),
				operation: Bound::of(operation),
				app: Bound::of(app),
				target: Some(admitted.target().clone()),
				remaining: AtomicU32::new(calls),
			},
		}
	}

	/// The service the permit was minted for.
	#[must_use]
	pub fn service(&self) -> &str {
		&self.grant.service
	}

	/// The playbook the permit was minted for.
	#[must_use]
	pub fn playbook(&self) -> &str {
		&self.grant.playbook
	}

	/// Whether the permit is for the thing of `kind` called `id`.
	#[must_use]
	pub fn covers(&self, kind: &str, id: &str) -> bool {
		self.grant
			.target
			.as_ref()
			.is_none_or(|target| target.kind == kind && target.id == id)
	}

	/// One write request: `operation`, sent to the app instance `app`, aimed at the thing of
	/// `target`'s kind and id. An addition names what it adds as it derives it from what it
	/// sends, never nothing: a request that can't say what it is aimed at gets no spend. Takes
	/// one request off the permit.
	///
	/// # Errors
	///
	/// [`PermitRefusal`] for anything the permit was not minted for, or once it is spent. A
	/// refusal spends nothing.
	pub fn take(
		&self,
		operation: &str,
		app: &str,
		target: (&str, &str),
	) -> Result<WriteSpend, PermitRefusal> {
		self.check(operation, app, target)?;
		self.grant
			.remaining
			.try_update(Ordering::AcqRel, Ordering::Acquire, |left| {
				left.checked_sub(1)
			})
			.map(|_| WriteSpend { _sealed: () })
			.map_err(|_| PermitRefusal::Spent)
	}

	/// Whether the permit would allow [`take`](Self::take) with the same words, spending nothing:
	/// for a tentacle that reads before it writes, so a request the permit refuses sends nothing
	/// at all.
	///
	/// # Errors
	///
	/// As [`take`](Self::take).
	pub fn check(
		&self,
		operation: &str,
		app: &str,
		(kind, id): (&str, &str),
	) -> Result<(), PermitRefusal> {
		if !self.grant.operation.allows(operation) {
			return Err(PermitRefusal::Operation);
		}

		if !self.grant.app.allows(app) {
			return Err(PermitRefusal::App);
		}

		if kind.is_empty() || id.is_empty() || !self.covers(kind, id) {
			return Err(PermitRefusal::Target);
		}

		if self.remaining() == 0 {
			return Err(PermitRefusal::Spent);
		}

		Ok(())
	}

	/// How many write requests the permit has left.
	#[must_use]
	pub fn remaining(&self) -> u32 {
		self.grant.remaining.load(Ordering::Acquire)
	}
}

#[cfg(feature = "test-support")]
impl WritePermit {
	/// A permit for tests of write calls against a mock: any operation, any app, any target, any
	/// number of requests. The `test-support` feature gates it, and only `[dev-dependencies]` turn
	/// that feature on, so no shipped binary holds this function.
	#[must_use]
	pub fn for_tests() -> Self {
		Self {
			grant: Grant {
				service: "tests".to_owned(),
				playbook: "tests".to_owned(),
				operation: Bound::Any,
				app: Bound::Any,
				target: None,
				remaining: AtomicU32::new(u32::MAX),
			},
		}
	}

	/// A permit for tests bound as the kernel binds one: to `operation` at the app instance `app`,
	/// to `target`, and to `calls` requests.
	#[must_use]
	pub fn for_tests_of(operation: &str, app: &str, target: Target, calls: u32) -> Self {
		Self {
			grant: Grant {
				service: "tests".to_owned(),
				playbook: "tests".to_owned(),
				operation: Bound::Only(operation.to_owned()),
				app: Bound::Only(app.to_owned()),
				target: Some(target),
				remaining: AtomicU32::new(calls),
			},
		}
	}
}
