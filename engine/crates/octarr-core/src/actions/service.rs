//! What a service reaches the kernel through: [`ServiceActions`], bound to its own id.

use std::fmt;

use super::decisions::{Answer, DENY};
use super::handler::Playbook;
use super::kernel::{ActionError, Authority, Kernel};
use super::model::{Actor, DecisionStatus, PlaybookMode, Proposal, Status};
use super::store::Filter;
use super::views::{ActionView, AnswerOutcome, Outcome};

/// A service's way to the kernel, from its [`Context`](crate::service::Context): it registers
/// its own playbooks and proposes their actions, always under its own id and as its playbook.
/// There is no way from here to the kernel's switches, to another service's playbooks, or to a
/// [`WritePermit`](super::WritePermit).
#[derive(Clone)]
pub struct ServiceActions {
	id: &'static str,
	kernel: Kernel,
}

impl fmt::Debug for ServiceActions {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("ServiceActions")
			.field("id", &self.id)
			.finish_non_exhaustive()
	}
}

impl ServiceActions {
	pub(crate) fn new(id: &'static str, kernel: Kernel) -> Self {
		Self { id, kernel }
	}

	/// Registers one of the service's playbooks under `name`. Call it while the service mounts.
	///
	/// # Errors
	///
	/// [`ActionError::Invalid`] for a name that can't name a playbook, or one taken.
	pub fn register(&self, name: &str, playbook: Playbook) -> Result<(), ActionError> {
		self.kernel.register(self.id, name, playbook)
	}

	/// Gives the service's playbook `name` its own mode, observe, unless the owner set one. See
	/// [`Kernel::observe_until_enabled`].
	///
	/// # Errors
	///
	/// As [`Kernel::observe_until_enabled`].
	pub async fn observe_until_enabled(&self, name: &str) -> Result<bool, ActionError> {
		self.kernel.observe_until_enabled(self.id, name).await
	}

	/// The kernel's ledger row `id`, for a service that reads back how its own action went.
	///
	/// # Errors
	///
	/// [`ActionError::NotFound`] for no such row, or one of another service.
	pub async fn action(&self, id: &str) -> Result<super::ActionView, ActionError> {
		let view = self.kernel.action(id).await?;
		if view.service != self.id {
			return Err(ActionError::NotFound);
		}
		Ok(view)
	}

	/// The decision `id`, for a service that follows one of its own proposals to the action an
	/// answer led to.
	///
	/// # Errors
	///
	/// [`ActionError::NotFound`] for no such decision, or one of another service.
	pub async fn decision(&self, id: &str) -> Result<super::DecisionView, ActionError> {
		let view = self.kernel.decision(id).await?;
		if view.service != self.id {
			return Err(ActionError::NotFound);
		}
		Ok(view)
	}

	/// The service's own actions that landed, newest first, at most `limit`: what a service that
	/// compares two reads of an app sets aside as its own doing.
	///
	/// # Errors
	///
	/// When the database can't be read.
	pub async fn succeeded(&self, limit: u32) -> Result<Vec<super::ActionView>, ActionError> {
		self.kernel
			.list(super::Filter {
				service: Some(self.id.to_owned()),
				class: None,
				status: Some(super::Status::Succeeded),
				limit: Some(limit),
			})
			.await
	}

	/// Proposes an action of one of the service's playbooks. See [`Kernel::propose`].
	///
	/// # Errors
	///
	/// As [`Kernel::propose`].
	pub async fn propose(&self, proposal: Proposal) -> Result<Outcome, ActionError> {
		self.kernel
			.propose(self.id, proposal, Actor::playbook())
			.await
	}

	/// Proposes an action of one of the service's playbooks for someone else: a person or a
	/// script whose request the service turned into this one item. It is recorded as theirs, and
	/// what `authority` does not cover waits for the owner. See [`Kernel::propose_as`].
	///
	/// # Errors
	///
	/// As [`Kernel::propose`].
	pub async fn propose_as(
		&self,
		proposal: Proposal,
		actor: Actor,
		authority: Authority,
	) -> Result<Outcome, ActionError> {
		self.kernel
			.propose_as(self.id, proposal, actor, authority)
			.await
	}

	/// Proposes each of `items` for someone else, one by one, under the limits of a list. See
	/// [`Kernel::propose_each`].
	///
	/// # Errors
	///
	/// As [`Kernel::propose_each`].
	pub async fn propose_each_as(
		&self,
		items: Vec<Proposal>,
		actor: &Actor,
		authority: Authority,
	) -> Result<Vec<Outcome>, ActionError> {
		self.kernel
			.propose_each(self.id, items, actor, authority)
			.await
	}

	/// Checks `items` as [`propose_each_as`](Self::propose_each_as) would, writing nothing. See
	/// [`Kernel::check_each`].
	///
	/// # Errors
	///
	/// As [`Kernel::check_each`].
	pub async fn check_each(&self, items: &[Proposal], actor: &Actor) -> Result<(), ActionError> {
		self.kernel.check_each(self.id, items, actor).await
	}

	/// The ledger's rows of `service`, newest first, at most `limit`: a service reads what
	/// another did to the apps they share, so it doesn't take that for a change from outside.
	///
	/// # Errors
	///
	/// When the database can't be read.
	pub async fn ledger(&self, service: &str, limit: u32) -> Result<Vec<ActionView>, ActionError> {
		self.kernel
			.list(Filter {
				service: Some(service.to_owned()),
				limit: Some(limit),
				..Filter::default()
			})
			.await
	}

	/// The service's id, as the ledger records its rows.
	#[must_use]
	pub const fn service(&self) -> &'static str {
		self.id
	}

	/// Answers one of the service's decisions as `answerer`, the person a page of the service
	/// acts for: the one way to approve a decision of a playbook the service keeps to itself. See
	/// [`Kernel::answer`].
	///
	/// # Errors
	///
	/// As [`Kernel::answer`], and [`ActionError::NotFound`] for another service's decision.
	pub async fn answer(
		&self,
		decision: &str,
		answer: Answer,
		answerer: Actor,
	) -> Result<AnswerOutcome, ActionError> {
		self.kernel
			.answer_for(self.id, decision, answer, answerer)
			.await
	}

	/// Where one of the service's actions stands now: a read-back the sweep settled later shows
	/// here.
	///
	/// # Errors
	///
	/// [`ActionError::NotFound`], for another service's action too.
	pub async fn status(&self, action: &str) -> Result<Status, ActionError> {
		let view = self.kernel.action(action).await?;

		if view.service == self.id {
			Ok(view.status)
		} else {
			Err(ActionError::NotFound)
		}
	}

	/// The mode one of the service's playbooks follows now. See [`Kernel::effective_mode`].
	///
	/// # Errors
	///
	/// As [`Kernel::effective_mode`].
	pub async fn mode(&self, playbook: &str) -> Result<PlaybookMode, ActionError> {
		self.kernel.effective_mode(self.id, playbook).await
	}

	/// Says that `what` is down (`Some` with why) or back (`None`), as `<service>/<what>`. See
	/// [`Kernel::outage`].
	///
	/// # Errors
	///
	/// When the database can't be written.
	pub async fn outage(&self, what: &str, reason: Option<&str>) -> Result<(), ActionError> {
		self.kernel
			.outage(&format!("{}/{what}", self.id), reason)
			.await
	}

	/// Whether anything is down: a playbook counts no strikes meanwhile.
	///
	/// # Errors
	///
	/// When the database can't be read.
	pub async fn paused(&self) -> Result<bool, ActionError> {
		self.kernel.outage_active().await
	}

	/// Says whether the storage sentinel `what` is there. A missing one engages safe mode.
	///
	/// # Errors
	///
	/// When the database can't be written.
	pub async fn sentinel(&self, present: bool, what: &str) -> Result<(), ActionError> {
		self.kernel.sentinel(present, what).await
	}

	/// Where one of the service's own proposals stands now: the action's status once there is
	/// one (`succeeded`, `failed`, ...), else the decision's (`needs_decision` while it is open,
	/// `denied`, `expired`, `cancelled`). `None` for an id that is not the service's own.
	///
	/// # Errors
	///
	/// When the database can't be read.
	pub async fn state_of(
		&self,
		decision: Option<&str>,
		action: Option<&str>,
	) -> Result<Option<String>, ActionError> {
		let mut action = action.map(str::to_owned);
		let mut settled = None;
		if let Some(id) = decision {
			match self.kernel.decision(id).await {
				Ok(view) if view.service == self.id => {
					if view.action_id.is_some() {
						action.clone_from(&view.action_id);
					}
					settled = Some(match view.status {
						DecisionStatus::Open => "needs_decision",
						DecisionStatus::Answered | DecisionStatus::DefaultApplied
							if view.chosen.as_deref() == Some(DENY) =>
						{
							"denied"
						}
						DecisionStatus::Answered | DecisionStatus::DefaultApplied => "approved",
						DecisionStatus::Expired => "expired",
						DecisionStatus::Cancelled => "cancelled",
					});
				}
				Ok(_) | Err(ActionError::NotFound) => {}
				Err(error) => return Err(error),
			}
		}
		if let Some(id) = action.as_deref() {
			match self.kernel.action(id).await {
				Ok(view) if view.service == self.id => {
					let word = serde_json::to_value(view.status)
						.ok()
						.and_then(|value| value.as_str().map(str::to_owned));
					if word.is_some() {
						return Ok(word);
					}
				}
				Ok(_) | Err(ActionError::NotFound) => {}
				Err(error) => return Err(error),
			}
		}

		Ok(settled.map(str::to_owned))
	}
}
