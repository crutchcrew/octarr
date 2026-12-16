//! What a service reaches the kernel through: [`ServiceActions`], bound to its own id.

use std::fmt;

use super::handler::Playbook;
use super::kernel::{ActionError, Authority, Kernel};
use super::model::{Actor, Proposal};
use super::store::Filter;
use super::views::{ActionView, Outcome};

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
	pub async fn check_each(&self, items: &[Proposal]) -> Result<(), ActionError> {
		self.kernel.check_each(self.id, items).await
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
}
