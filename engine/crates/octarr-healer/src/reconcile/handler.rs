//! The kernel's side of the healer's playbooks: one [`FleetHandler`] per playbook, reading the
//! app before and after the one write the kernel lets it make.

use std::collections::BTreeSet;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use octarr_core::actions::{
	ActionError, Handler, HandlerError, Planned, Playbook, PreCheck, Replacement, ServiceActions,
	Verified, WritePermit,
};
use octarr_core::service::BoxFuture;
use octarr_tentacles::Instant;

use super::fleet::{Fleet, FleetError};
use super::write::{FleetWrite, PLAYBOOKS, PlaybookSpec};

/// How long one read or write of a handler may take.
const CALL_BUDGET: Duration = Duration::from_secs(30);

/// The apps whose contract drifted: nothing is written to them until a check finds them as
/// expected again.
#[derive(Debug, Default)]
pub(crate) struct Gate {
	paused: RwLock<BTreeSet<String>>,
}

impl Gate {
	pub(crate) fn set(&self, apps: BTreeSet<String>) {
		*self.paused.write().unwrap_or_else(PoisonError::into_inner) = apps;
	}

	pub(crate) fn is_paused(&self, app: &str) -> bool {
		self.paused
			.read()
			.unwrap_or_else(PoisonError::into_inner)
			.contains(app)
	}

	pub(crate) fn paused(&self) -> BTreeSet<String> {
		self.paused
			.read()
			.unwrap_or_else(PoisonError::into_inner)
			.clone()
	}
}

/// The fleet the handlers reach, set once the service has its apps. A handler asked before then
/// refuses: nothing has been sent.
#[derive(Default)]
pub(crate) struct FleetSlot {
	fleet: RwLock<Option<Arc<dyn Fleet>>>,
}

impl std::fmt::Debug for FleetSlot {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("FleetSlot").finish_non_exhaustive()
	}
}

impl FleetSlot {
	pub(crate) fn set(&self, fleet: Arc<dyn Fleet>) {
		*self.fleet.write().unwrap_or_else(PoisonError::into_inner) = Some(fleet);
	}

	pub(crate) fn get(&self) -> Option<Arc<dyn Fleet>> {
		self.fleet
			.read()
			.unwrap_or_else(PoisonError::into_inner)
			.clone()
	}

	fn fleet(&self) -> Result<Arc<dyn Fleet>, HandlerError> {
		self.get()
			.ok_or_else(|| HandlerError::not_sent("the healer has not read its apps yet"))
	}
}

/// The handler of one of the healer's playbooks.
pub(crate) struct FleetHandler {
	spec: PlaybookSpec,
	slot: Arc<FleetSlot>,
	gate: Arc<Gate>,
}

fn deadline() -> Instant {
	Instant::now() + CALL_BUDGET
}

fn handler_error(error: FleetError) -> HandlerError {
	if error.not_sent {
		HandlerError::not_sent(error.message)
	} else {
		HandlerError::new(error.message)
	}
}

impl FleetHandler {
	/// The write `action` carries, if it is one this playbook makes.
	fn write(&self, action: &Planned) -> Result<FleetWrite, String> {
		let write = FleetWrite::from_params(&action.params)?;
		if write.operation() != self.spec.operation || !self.spec.makes(&write) {
			return Err(format!(
				"the playbook {} does not make this write",
				self.spec.name
			));
		}
		if write.target() != action.target {
			return Err("the write is aimed elsewhere than the action".to_owned());
		}
		Ok(write)
	}
}

impl Handler for FleetHandler {
	fn replacement<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<Replacement, HandlerError>> {
		Box::pin(async move {
			let write = self.write(action).map_err(HandlerError::not_sent)?;
			self.slot
				.fleet()?
				.replacement(&write, deadline())
				.await
				.map_err(handler_error)
		})
	}

	fn app(&self, action: &Planned) -> Option<String> {
		let write = self.write(action).ok()?;
		write.app(&self.slot.get()?.names())
	}

	fn pre_check<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<PreCheck, HandlerError>> {
		Box::pin(async move {
			let write = match self.write(action) {
				Ok(write) => write,
				Err(reason) => return Ok(PreCheck::Refuse(reason)),
			};
			let fleet = self.slot.fleet()?;
			let Some(app) = write.app(&fleet.names()) else {
				return Ok(PreCheck::Refuse(
					"no app of that kind is configured".to_owned(),
				));
			};
			if self.gate.is_paused(&app) {
				return Ok(PreCheck::Refuse(format!(
					"{app} answers otherwise than octarr expects; nothing is written to it until \
					 that is resolved"
				)));
			}
			if action.undoing.is_some() {
				return Ok(PreCheck::Refuse("this action can't be undone".to_owned()));
			}
			match fleet.landed(&write, deadline()).await {
				Ok(true) => Ok(PreCheck::AlreadyDone(
					"the app already holds this".to_owned(),
				)),
				Ok(false) => Ok(PreCheck::Proceed),
				Err(error) => Err(handler_error(error)),
			}
		})
	}

	fn execute<'a>(
		&'a self,
		action: &'a Planned,
		permit: &'a WritePermit,
	) -> BoxFuture<'a, Result<(), HandlerError>> {
		Box::pin(async move {
			let write = self.write(action).map_err(HandlerError::not_sent)?;
			self.slot
				.fleet()?
				.apply(&write, permit, deadline())
				.await
				.map_err(handler_error)
		})
	}

	fn verify<'a>(&'a self, action: &'a Planned) -> BoxFuture<'a, Result<Verified, HandlerError>> {
		Box::pin(async move {
			let write = self.write(action).map_err(HandlerError::new)?;
			let landed = self
				.slot
				.fleet()?
				.landed(&write, deadline())
				.await
				.map_err(handler_error)?;
			Ok(if landed {
				Verified::Landed("read back from the app".to_owned())
			} else {
				Verified::Missing("the app does not hold it".to_owned())
			})
		})
	}
}

/// Registers every playbook of the healer with the kernel.
pub(crate) fn register(
	actions: &ServiceActions,
	slot: &Arc<FleetSlot>,
	gate: &Arc<Gate>,
) -> Result<(), ActionError> {
	for spec in PLAYBOOKS {
		let handler = FleetHandler {
			spec: *spec,
			slot: Arc::clone(slot),
			gate: Arc::clone(gate),
		};
		// What a person may ask of a playbook goes through the healer's own routes, which check
		// that an admin asks; no one proposes these through the kernel's routes
		let mut playbook = Playbook::new(spec.title, spec.class, handler)
			.writes(spec.operation)
			.service_only();
		if spec.replaces {
			playbook = playbook.replaces();
		}
		actions.register(spec.name, playbook)?;
	}
	Ok(())
}

/// Puts every playbook of the healer in observe until the owner switches it on.
pub(crate) async fn observe_until_enabled(actions: &ServiceActions) -> Result<(), ActionError> {
	for spec in PLAYBOOKS {
		actions.observe_until_enabled(spec.name).await?;
	}
	Ok(())
}
