//! The healer's hands: it holds the apps to the desired state, keeps the download clients on the
//! VPN, notices when an app's contract or health changes, and logs what changed outside octarr.
//!
//! Every write is an action of one of the playbooks in [`write::PLAYBOOKS`], proposed to the
//! kernel and made by [`handler::FleetHandler`] with the one permit the kernel lends it. Each
//! playbook starts in observe: it proposes, and the ledger shows what it would have done, until
//! the owner switches it on.

pub(crate) mod changes;
pub(crate) mod contract;
pub(crate) mod desired;
pub(crate) mod fleet;
pub(crate) mod follow;
pub(crate) mod handler;
pub(crate) mod nodes;
pub(crate) mod paths;
pub(crate) mod store;
pub(crate) mod tentacles;
pub(crate) mod vpn;
pub(crate) mod web;
pub(crate) mod write;

#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use octarr_core::actions::{Outcome, OutcomeKind, Proposal, ServiceActions};
use octarr_core::db::ServiceDatabase;
use octarr_core::jobs::{JobContext, JobError};
use octarr_core::log;
use octarr_core::service::Context;
use octarr_tentacles::Instant;

use self::fleet::Fleet;
use self::handler::{FleetSlot, Gate};
use self::write::{FleetWrite, PlaybookSpec};

/// The job that runs the reconcilers.
pub const RUNTIME_JOB: &str = "runtime";

/// The topic the pages of the reconcilers listen on.
pub(crate) const TOPIC: &str = "healer.runtime";

/// How often it runs.
pub(crate) const RUNTIME_EVERY: Duration = Duration::from_mins(2);

/// How long one run may take.
pub(crate) const RUNTIME_TIMEOUT: Duration = Duration::from_mins(5);

/// How long the reads of one reconciler may take.
const READ_BUDGET: Duration = Duration::from_secs(60);

/// How long the release pass may take: a release search waits on every indexer.
const RELEASE_BUDGET: Duration = Duration::from_mins(3);

/// What the reconcilers share across runs, and with the kernel's handlers.
#[derive(Default)]
pub(crate) struct Runtime {
	pub slot: Arc<FleetSlot>,
	pub gate: Arc<Gate>,
	/// Where the desired-state document is read from.
	pub desired_path: Option<PathBuf>,
	/// Where the apps reach octarr's webhook.
	pub webhook_url: Option<String>,
	/// A fleet a test hands in, in place of the tentacles.
	pub fixed: Mutex<Option<Arc<dyn Fleet>>>,
	/// What a restore created, for the outside-changes log to set aside.
	pub created: tentacles::Created,
	/// What the VPN reconciler read last, for the client panel.
	pub last_vpn: Mutex<Option<fleet::VpnRead>>,
	/// Whether the playbooks were put in observe since the process started.
	observed: AtomicBool,
}

impl std::fmt::Debug for Runtime {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Runtime")
			.field("desired_path", &self.desired_path)
			.finish_non_exhaustive()
	}
}

impl Runtime {
	pub(crate) fn new(desired_path: Option<PathBuf>, webhook_url: Option<String>) -> Self {
		Self {
			desired_path,
			webhook_url,
			..Self::default()
		}
	}

	/// The fleet of this moment: the one a test handed in, or the apps the context holds now.
	pub(crate) fn fleet(&self, context: &Context) -> Arc<dyn Fleet> {
		let fixed = self
			.fixed
			.lock()
			.unwrap_or_else(PoisonError::into_inner)
			.clone();
		let fleet = fixed.unwrap_or_else(|| {
			Arc::new(tentacles::TentacleFleet::new(
				context.apps(),
				self.webhook_url.clone(),
				Arc::clone(&self.created),
			))
		});
		self.slot.set(Arc::clone(&fleet));
		fleet
	}

	/// Registers the playbooks with the kernel.
	pub(crate) fn register(&self, actions: &ServiceActions) -> Result<(), String> {
		handler::register(actions, &self.slot, &self.gate).map_err(|error| error.to_string())
	}
}

/// One run's view: the database, the kernel, the apps and the clock.
pub(crate) struct Pass<'a> {
	pub db: &'a ServiceDatabase,
	pub actions: &'a ServiceActions,
	pub fleet: &'a dyn Fleet,
	pub gate: &'a Gate,
	pub now: i64,
	pub deadline: Instant,
}

impl Pass<'_> {
	/// Proposes `write` as an action of `spec`, and gives back the ledger row it made. A guard
	/// that refuses it is no error: the ledger keeps why.
	pub(crate) async fn propose(
		&self,
		spec: PlaybookSpec,
		write: &FleetWrite,
		description: String,
	) -> Result<Option<String>, String> {
		Ok(self.submit(spec, write, description).await?.action_id)
	}

	/// Proposes `write` as an action of `spec`, and gives back how the kernel took it.
	pub(crate) async fn submit(
		&self,
		spec: PlaybookSpec,
		write: &FleetWrite,
		description: String,
	) -> Result<Outcome, String> {
		let proposal = Proposal::new(spec.name, write.target(), description).params(write.params());
		let outcome = self
			.actions
			.propose(proposal)
			.await
			.map_err(|error| error.to_string())?;
		if matches!(outcome.result, OutcomeKind::Failed) {
			log::warn(format_args!(
				"healer: {} failed: {}",
				spec.name,
				outcome.message.as_deref().unwrap_or("no reason given")
			));
		}
		Ok(outcome)
	}
}

/// One run of the reconcilers, each in its order: what can't be relied on first, so the later
/// ones hold back from it.
pub(crate) async fn run(
	context: Context,
	runtime: Arc<Runtime>,
	job: JobContext,
) -> Result<(), JobError> {
	let actions = context.actions();
	if !runtime.observed.load(Ordering::Acquire) {
		handler::observe_until_enabled(actions)
			.await
			.map_err(JobError::failed)?;
		runtime.observed.store(true, Ordering::Release);
	}
	let fleet = runtime.fleet(&context);
	let mut problems = Vec::new();
	let pass = |budget: Duration| Pass {
		db: context.db(),
		actions,
		fleet: fleet.as_ref(),
		gate: runtime.gate.as_ref(),
		now: job.now_ms(),
		deadline: Instant::now() + budget,
	};

	if let Err(error) = contract::reconcile(&pass(READ_BUDGET)).await {
		problems.push(format!("contracts: {error}"));
	}
	if let Err(error) = contract::health(&pass(READ_BUDGET)).await {
		problems.push(format!("health: {error}"));
	}
	match vpn::reconcile(&pass(READ_BUDGET)).await {
		Ok(outcome) => {
			*runtime
				.last_vpn
				.lock()
				.unwrap_or_else(PoisonError::into_inner) = outcome.read;
		}
		Err(error) => problems.push(format!("vpn: {error}")),
	}
	let loaded = desired::Loaded::read(runtime.desired_path.as_deref());
	if let Err(error) = desired::reconcile(&pass(READ_BUDGET), &loaded).await {
		problems.push(format!("desired state: {error}"));
	}
	if let Err(error) = changes::reconcile(&pass(READ_BUDGET)).await {
		problems.push(format!("outside changes: {error}"));
	}
	if let Err(error) = crate::playbooks::m5::reconcile(&pass(RELEASE_BUDGET)).await {
		problems.push(format!("releases: {error}"));
	}
	context.publish([TOPIC]);

	if problems.is_empty() {
		Ok(())
	} else {
		Err(JobError::Failed(problems.join("; ")))
	}
}
