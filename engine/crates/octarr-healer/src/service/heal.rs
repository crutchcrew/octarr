//! The heal job: the playbooks' pass over the newest world a reconcile pass saw.

use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use octarr_core::actions::{Outcome, ServiceActions};
use octarr_core::db::ServiceDatabase;
use octarr_core::jobs::{JobContext, JobError};
use octarr_core::log;
use octarr_core::service::Context;

use super::Shared;
use crate::playbooks::repair::heal::{self, State};
use crate::playbooks::repair::pipeline::Pipeline;
use crate::playbooks::repair::world::{Rules, World};
use crate::store;

/// The job that proposes what the playbooks found.
pub const HEAL_JOB: &str = "heal";

/// How often it looks for a new world: as often as a pass may leave one.
pub const HEAL_EVERY: Duration = Duration::from_mins(1);

/// How long one run may take: at most one search and each step's calls.
pub const TIMEOUT: Duration = Duration::from_mins(5);

/// What the outage the playbooks report is called.
const OUTAGE: &str = "downloads";

/// The world waiting for the playbooks and what they keep between runs. The state is taken out
/// for a run and put back after; a run that never puts it back (it timed out) leaves the next to
/// start from the holds in the
/// database, with no strikes.
#[derive(Debug, Default)]
pub(super) struct Slot {
	pub world: Option<World>,
	state: Option<State>,
}

/// The newest world, if a pass left one the playbooks have not taken, with what they kept, if
/// anything, and the rules the owner's settings make.
pub(crate) fn next(shared: &Shared) -> Option<(World, Option<State>, Rules)> {
	let mut slot = shared.heal.lock().unwrap_or_else(PoisonError::into_inner);
	let world = slot.world.take()?;

	Some((
		world,
		slot.state.take(),
		Rules::covered_as(&shared.settings().coverage),
	))
}

/// Keeps what the playbooks found for the next run.
pub(crate) fn put_back(shared: &Shared, state: State) {
	shared
		.heal
		.lock()
		.unwrap_or_else(PoisonError::into_inner)
		.state = Some(state);
}

/// One run of the playbooks over the newest world, if there is one. A run with nothing kept in
/// memory, the first after a restart or after one that timed out, starts from the holds in the
/// database; every run writes them back.
///
/// # Errors
///
/// When the holds or the ledger can't be read, or the holds can't be written.
pub(crate) async fn once(
	shared: &Shared,
	db: &ServiceDatabase,
	pipeline: &dyn Pipeline,
	actions: &ServiceActions,
) -> Result<BTreeMap<String, Outcome>, JobError> {
	let failed = |what: &str, error: &dyn std::fmt::Display| {
		JobError::Failed(format!("the playbooks: {what}: {error}"))
	};
	let Some((world, state, rules)) = next(shared) else {
		return Ok(BTreeMap::new());
	};
	let mut state = match state {
		Some(state) => state,
		None => State::restored(
			store::load_holds(db)
				.await
				.map_err(|error| failed("the holds", &error))?,
		),
	};

	// A client or the VPN down stops every removal with data and every retry until it is back,
	// and the strikes wait with it
	let reason = world
		.outage
		.then_some("a download client or the VPN does not answer");
	actions
		.outage(OUTAGE, reason)
		.await
		.map_err(|error| failed("the outage", &error))?;

	let result = heal::pass(world, &rules, &mut state, pipeline, actions).await;
	let saved = store::save_holds(db, state.holds().clone()).await;
	put_back(shared, state);
	saved.map_err(|error| failed("the holds", &error))?;

	result.map_err(|error| failed("the ledger", &error))
}

pub async fn run(
	context: Context,
	shared: Arc<Shared>,
	pipeline: Arc<dyn Pipeline>,
	_job: JobContext,
) -> Result<(), JobError> {
	let outcomes = once(&shared, context.db(), &*pipeline, context.actions()).await?;

	if !outcomes.is_empty() {
		log::info(format_args!(
			"healer: the playbooks proposed {} actions",
			outcomes.len()
		));
	}

	Ok(())
}
