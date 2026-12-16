//! Following a decision to what it led to.
//!
//! An answered decision has no action until its run is in the ledger, and an approval that no
//! longer holds when it runs asks again in a new decision. Neither is the end of it: only an
//! answer that ran nothing, and was not asked again, is.

use std::collections::BTreeSet;

use octarr_core::actions::{ActionError, DecisionStatus, ServiceActions};

/// Where a decision led.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Followed {
	/// Still waiting: on the owner, or on an approved run to reach the ledger. Names the decision
	/// it waits on, the successor when the first one asked again.
	Waiting(String),
	/// The action it led to.
	Action(String),
	/// It ran nothing and nothing asks again: turned down, lapsed or cancelled.
	Ended,
}

/// Follows the decision `id` through any decision that replaced it.
pub(crate) async fn follow(actions: &ServiceActions, id: &str) -> Result<Followed, ActionError> {
	let mut id = id.to_owned();
	let mut seen = BTreeSet::new();
	loop {
		let view = actions.decision(&id).await?;
		if view.status == DecisionStatus::Open {
			return Ok(Followed::Waiting(id));
		}
		if let Some(action) = view.action_id {
			return Ok(Followed::Action(action));
		}
		if view.running {
			return Ok(Followed::Waiting(id));
		}
		seen.insert(id);
		match view.replaced_by {
			// A chain that came back on itself never reaches an action
			Some(next) if seen.contains(&next) => return Ok(Followed::Ended),
			Some(next) => id = next,
			None => return Ok(Followed::Ended),
		}
	}
}
