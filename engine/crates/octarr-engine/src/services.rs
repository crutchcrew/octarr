//! The services this binary runs. Adding one is a line here and its crate in `Cargo.toml`;
//! everything else follows from what it declares (`octarr_core::service`).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use octarr_core::actions::{self, Kernel};
use octarr_core::config::Config;
use octarr_core::config::vault::Keys;
use octarr_core::db::Database;
use octarr_core::events::Events;
use octarr_core::jobs::{CORE_OWNER, Job, JobError, JobsHandle};
use octarr_core::log;
use octarr_core::metrics::Registry;
use octarr_core::server::PageRedirect;
use octarr_core::service::{Head, RegisterError, Registrar, Services, SummaryThreads};
use tokio::signal::unix::Signal;
use tokio::task::JoinHandle;

use crate::api;
use crate::apps::{AppRegistry, HEALTH_JOB};
use crate::discover::Discoverer;
use crate::manage::{self, Manage};
use crate::notify::Outbox;
use crate::reload::{Reason, Reloader};
use crate::saved::Saved;

/// The threads the services' summaries run on, apart from those that serve requests: two, so one
/// summary that keeps its thread busy leaves the others room.
const SUMMARY_THREADS: usize = 2;

/// Every service, in the order Home and the navigation show them when nothing else orders them.
pub fn registrar() -> Result<Registrar, RegisterError> {
	let mut registrar = Registrar::new();

	registrar.register(octarr_healer::Healer::from_process())?;
	registrar.register(octarr_downloads::Downloads::default())?;

	Ok(registrar)
}

/// The job that tells the action kernel what is down and whether the storage looks right.
pub const WATCH_JOB: &str = "actions-watch";

/// How often it looks: the probe of the apps runs every minute, and a sentinel can go any time.
const WATCH_EVERY: Duration = Duration::from_secs(15);

/// What an outage of an app is recorded under.
const APP_OUTAGE: &str = "app:";

/// Tells `kernel` which apps the last probe could not reach, and which are back or gone, then
/// looks for every storage sentinel: a missing one engages safe mode. An app not probed yet says
/// nothing either way.
pub async fn watch(
	kernel: &Kernel,
	apps: &AppRegistry,
	sentinels: &[PathBuf],
) -> Result<(), actions::ActionError> {
	let probed: Vec<(String, Option<bool>)> = apps.view(|snapshot| {
		snapshot
			.entries
			.iter()
			.map(|(name, entry)| {
				(
					name.clone(),
					entry.checked.as_ref().map(|(health, _)| health.reachable),
				)
			})
			.collect()
	});

	for (name, reachable) in &probed {
		let source = format!("{APP_OUTAGE}{name}");

		match reachable {
			Some(false) => {
				kernel
					.outage(&source, Some("the last probe could not reach it"))
					.await?;
			}
			Some(true) => kernel.outage(&source, None).await?,
			None => {}
		}
	}

	// An app taken out of the configuration is no longer down
	for outage in kernel.outages().await? {
		if let Some(name) = outage.source.strip_prefix(APP_OUTAGE)
			&& !probed.iter().any(|(probed, _)| probed == name)
		{
			kernel.outage(&outage.source, None).await?;
		}
	}

	look_for_sentinels(kernel, sentinels).await
}

/// Looks for every storage sentinel: a missing one engages safe mode.
async fn look_for_sentinels(
	kernel: &Kernel,
	sentinels: &[PathBuf],
) -> Result<(), actions::ActionError> {
	for sentinel in sentinels {
		// A stat of storage that went away can block: off the runtime's threads. A sentinel that
		// can't be looked at counts as missing
		let path = sentinel.clone();
		let present = tokio::task::spawn_blocking(move || path.try_exists().unwrap_or(false))
			.await
			.unwrap_or(false);

		kernel
			.sentinel(present, &sentinel.display().to_string())
			.await?;
	}

	Ok(())
}

/// What a boot does before anything new is proposed: looks for every storage sentinel first, so
/// storage that went away while octarr was stopped engages safe mode before anything runs, then
/// reads back what the last stop interrupted and runs the answers it left approved, under that
/// safe mode.
pub async fn recover(
	kernel: &Kernel,
	sentinels: &[PathBuf],
) -> Result<actions::Reverified, actions::ActionError> {
	look_for_sentinels(kernel, sentinels).await?;
	kernel.recover().await
}

/// The services mounted, and the apps that turn them on or off.
pub struct Mounted {
	services: Services,
	/// The services' jobs, until the runner takes them.
	jobs: Vec<Job>,
	apps: Arc<AppRegistry>,
	reloader: Arc<Reloader>,
	/// What the Apps page saves, and looks for apps with.
	manage: Arc<Manage>,
	/// The one path every write to an app takes, whoever asks for it.
	actions: Kernel,
	/// The storage sentinels the kernel's watch looks for.
	sentinels: Vec<PathBuf>,
	/// The kernel's notifications, on their way to the phone.
	outbox: Arc<Outbox>,
}

impl Mounted {
	/// The jobs to register: the services', the probe of the apps, the action kernel's sweep, its
	/// watch of the apps and the storage, and the drain of its notification outbox. Taken once.
	pub fn jobs(&mut self) -> Vec<Job> {
		let mut jobs = std::mem::take(&mut self.jobs);
		let (kernel, apps, sentinels) = (
			self.actions.clone(),
			Arc::clone(&self.apps),
			Arc::new(self.sentinels.clone()),
		);

		jobs.push(AppRegistry::job(&self.apps));
		jobs.push(actions::sweep_job(self.actions.clone()));
		jobs.push(Outbox::job(&self.outbox));
		jobs.push(Job::new(CORE_OWNER, WATCH_JOB, WATCH_EVERY, move |_| {
			let (kernel, apps, sentinels) =
				(kernel.clone(), Arc::clone(&apps), Arc::clone(&sentinels));

			async move {
				watch(&kernel, &apps, &sentinels)
					.await
					.map_err(JobError::failed)
			}
		}));
		jobs
	}

	/// Hands the runner to whatever triggers or reads a job, and probes the apps now rather
	/// than in a minute.
	pub fn started(&self, jobs: &JobsHandle) {
		let (owner, name) = HEALTH_JOB;

		self.services.attach_jobs(jobs.clone());
		self.reloader.attach_jobs(jobs.clone());
		let _ = jobs.trigger(owner, name);
	}

	/// Reloads on every one of `hangups` and every change of the config directory.
	pub fn watch(&self, hangups: Option<Signal>) -> JoinHandle<()> {
		tokio::spawn(Arc::clone(&self.reloader).watch(hangups))
	}

	/// The services' APIs and the head's own.
	pub fn routes(&self) -> Router {
		self.services
			.router()
			.merge(api::routes(Arc::new(api::Core {
				registry: Arc::clone(&self.apps),
				services: self.services.clone(),
			})))
			.merge(manage::routes(Arc::clone(&self.manage)))
			.merge(actions::routes(self.actions.clone()))
	}

	/// The routes the services open to callers without a session or a token, for the gate.
	pub fn open_routes(&self) -> Vec<octarr_core::service::OpenPattern> {
		self.services.open_routes()
	}

	/// Where a page of a service that is off leads.
	pub fn pages(&self) -> PageRedirect {
		let services = self.services.clone();

		Arc::new(move |path: &str| services.page_redirect(path))
	}
}

/// Mounts the services on the database and the metrics, and reads the config directory for the
/// first time. A configuration with a problem leaves every app out until it is fixed: the log and
/// the Apps page say what the problem is.
///
/// The error is one line for the log.
pub async fn mount(
	registrar: Registrar,
	config: &Config,
	db: &Database,
	registry: &Registry,
	events: Events,
) -> Result<Mounted, String> {
	let kernel = Kernel::new(db.clone(), events.clone());

	kernel
		.register_metrics(registry)
		.map_err(|problem| format!("cannot register the action metrics: {problem}"))?;
	// The configuration refuses the switch in a build without the playbooks
	#[cfg(feature = "e2e-rehearsal")]
	if config.actions.rehearsal {
		actions::register_rehearsal(&kernel)
			.map_err(|problem| format!("cannot register the rehearsal playbooks: {problem}"))?;
		log::info(format_args!(
			"[actions] the rehearsal playbooks are registered (OCTARR_ACTIONS_REHEARSAL)"
		));
	}
	// The services publish on the bus the pages listen to, and read from it who watches them
	let (services, jobs) = registrar
		.telling(events.clone())
		.with_actions(kernel.clone())
		.mount(&Head {
			db: db.clone(),
			registry: registry.clone(),
			summaries: SummaryThreads::Own(SUMMARY_THREADS),
		})
		.map_err(|problem| format!("cannot mount the services: {problem}"))?;
	// A page may watch only a service that is there and on; any other name is dropped
	events.watches().admit(services.admission());
	// The download clients hear from octarr only while Home or a Downloads page is open, and only
	// as much as they may be asked: the downloads service probes them then, and the health job
	// never
	let apps = Arc::new(
		AppRegistry::new(registry)?
			.telling(events)
			.probed_on_demand(octarr_downloads::KINDS),
	);
	// The apps saved on the Apps page, their credentials sealed under a key that is not in the
	// database
	let saved = Arc::new(Saved::new(
		db.clone(),
		Keys::new(config.apps.key.clone(), &config.storage.data_dir),
	));
	let reloader = Arc::new(
		Reloader::new(
			config.apps.config_dir.clone(),
			services.clone(),
			Arc::clone(&apps),
			registry,
		)
		.map_err(|problem| problem.to_string())?
		.with_saved(Arc::clone(&saved)),
	);
	let manage = Arc::new(Manage {
		saved,
		registry: Arc::clone(&apps),
		reloader: Arc::clone(&reloader),
		discoverer: Discoverer::new()?,
	});

	reloader.reload(Reason::Boot).await;
	// A call the last boot never saw the end of is read back before anything new is proposed,
	// and only once the storage was looked at
	let recovered = recover(&kernel, &config.actions.sentinels)
		.await
		.map_err(|problem| format!("cannot read back the unsettled actions: {problem}"))?;
	if recovered.interrupted > 0 {
		log::warn(format_args!(
			"[actions] {} action(s) were interrupted by the last stop: {} landed, {} did not, {} \
			 still unsettled",
			recovered.interrupted, recovered.landed, recovered.missing, recovered.unsettled
		));
	}

	let outbox = Arc::new(Outbox::new(kernel.clone(), Arc::clone(&apps), config)?);

	Ok(Mounted {
		services,
		jobs,
		apps,
		reloader,
		manage,
		actions: kernel,
		sentinels: config.actions.sentinels.clone(),
		outbox,
	})
}

#[cfg(test)]
mod tests;
