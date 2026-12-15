//! Rehearsal playbooks: the head's own, for walking the kernel from end to end where no app may
//! be written. Only a build with the `e2e-rehearsal` feature has them, as the end-to-end suite's
//! does, and only `OCTARR_ACTIONS_REHEARSAL=1` registers them. Their "app" is a set in memory: a
//! call adds the target to it, an undo takes it out, and the read-back looks there. Nothing leaves
//! the process.
//!
//! What `rehearse-replace` would replace is part of that pretend app, so a rehearsal names it in
//! the params: `{"replaces": [{"kind", "name", "size"}], "recycleBin": bool, "downgrade": bool}`.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};

use super::WritePermit;
use super::handler::{Handler, HandlerError, Planned, Playbook, PreCheck, Verified};
use super::kernel::{ActionError, CORE_SERVICE, Kernel};
use super::model::{Class, Replaced, Replacement};
use crate::service::BoxFuture;

/// What the rehearsal playbooks have "applied", shared by them all.
#[derive(Debug, Clone, Default)]
struct Applied(Arc<Mutex<BTreeSet<String>>>);

impl Applied {
	fn key(action: &Planned) -> String {
		format!(
			"{}/{}/{}",
			action.playbook, action.target.kind, action.target.id
		)
	}

	fn has(&self, action: &Planned) -> bool {
		self.0
			.lock()
			.unwrap_or_else(PoisonError::into_inner)
			.contains(&Self::key(action))
	}

	fn set(&self, action: &Planned, applied: bool) {
		let mut set = self.0.lock().unwrap_or_else(PoisonError::into_inner);

		if applied {
			set.insert(Self::key(action));
		} else {
			set.remove(&Self::key(action));
		}
	}
}

struct Rehearse(Applied);

impl Handler for Rehearse {
	fn replacement<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<Replacement, HandlerError>> {
		Box::pin(async move {
			let replaces: Vec<Replaced> = action
				.params
				.get("replaces")
				.cloned()
				.map(serde_json::from_value)
				.transpose()
				.map_err(|_| HandlerError::not_sent("the rehearsal can't read what it replaces"))?
				.unwrap_or_default();
			let flag = |name: &str| {
				action
					.params
					.get(name)
					.and_then(Value::as_bool)
					.unwrap_or(false)
			};

			Ok(Replacement {
				summary: Some(format!(
					"Replaces {} item(s) of the rehearsal",
					replaces.len()
				)),
				replaces,
				recycle_bin: flag("recycleBin"),
				downgrade: flag("downgrade"),
			})
		})
	}

	fn pre_check<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<PreCheck, HandlerError>> {
		Box::pin(async move {
			// An undo looks for the change it takes back, not for the change itself
			Ok(match (action.undoing.is_some(), self.0.has(action)) {
				(false, true) => {
					PreCheck::AlreadyDone("The rehearsal applied this already.".to_owned())
				}
				(true, false) => {
					PreCheck::AlreadyDone("The rehearsal no longer holds it.".to_owned())
				}
				_ => PreCheck::Proceed,
			})
		})
	}

	/// What changes it back, read before the call and kept with the row: an undo never depends on
	/// what the call answered.
	fn snapshot<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<Option<Value>, HandlerError>> {
		Box::pin(async move { Ok(Some(json!({ "remove": Applied::key(action) }))) })
	}

	fn execute<'a>(
		&'a self,
		action: &'a Planned,
		_permit: &'a WritePermit,
	) -> BoxFuture<'a, Result<(), HandlerError>> {
		Box::pin(async move {
			self.0.set(action, true);
			Ok(())
		})
	}

	fn verify<'a>(&'a self, action: &'a Planned) -> BoxFuture<'a, Result<Verified, HandlerError>> {
		Box::pin(async move {
			let applied = self.0.has(action);

			Ok(match (action.undoing.is_some(), applied) {
				(false, true) => Verified::Landed("The rehearsal holds the change.".to_owned()),
				(true, false) => Verified::Landed("The rehearsal no longer holds it.".to_owned()),
				(false, false) => Verified::Missing("The rehearsal does not hold it.".to_owned()),
				(true, true) => Verified::Missing("The rehearsal still holds it.".to_owned()),
			})
		})
	}

	fn undo<'a>(
		&'a self,
		action: &'a Planned,
		_permit: &'a WritePermit,
	) -> BoxFuture<'a, Result<(), HandlerError>> {
		Box::pin(async move {
			self.0.set(action, false);
			Ok(())
		})
	}
}

/// Registers the rehearsal playbooks under the head's own id: `rehearse-a1`, `rehearse-a2`,
/// `rehearse-a3`, `rehearse-replace` (A1, but it replaces things: a file of the library, or
/// anything without a recycle bin, makes it wait for the owner) and `rehearse-esc` (the owner is
/// told, and nothing runs).
///
/// # Errors
///
/// When they are registered already.
pub fn register_rehearsal(kernel: &Kernel) -> Result<(), ActionError> {
	let applied = Applied::default();
	let playbook = |title: &str, class| Playbook::new(title, class, Rehearse(applied.clone()));

	kernel.register(
		CORE_SERVICE,
		"rehearse-a1",
		playbook("Rehearse an A1 action", Class::A1),
	)?;
	kernel.register(
		CORE_SERVICE,
		"rehearse-a2",
		playbook("Rehearse an A2 action", Class::A2),
	)?;
	kernel.register(
		CORE_SERVICE,
		"rehearse-a3",
		playbook("Rehearse an A3 action", Class::A3),
	)?;
	kernel.register(
		CORE_SERVICE,
		"rehearse-replace",
		playbook("Rehearse a replacement", Class::A1).replaces(),
	)?;
	kernel.register(
		CORE_SERVICE,
		"rehearse-esc",
		playbook("Rehearse an escalation", Class::Esc),
	)
}
