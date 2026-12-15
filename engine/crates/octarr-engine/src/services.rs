//! The services this binary runs. Adding one is a line here and its crate in `Cargo.toml`;
//! everything else follows from what it declares (`octarr_core::service`).

use std::sync::Arc;

use axum::Router;
use octarr_core::config::Config;
use octarr_core::db::Database;
use octarr_core::events::Events;
use octarr_core::jobs::{Job, JobsHandle};
use octarr_core::metrics::Registry;
use octarr_core::server::PageRedirect;
use octarr_core::service::{Head, RegisterError, Registrar, Services, SummaryThreads};
use tokio::signal::unix::Signal;
use tokio::task::JoinHandle;

use crate::api;
use crate::apps::{AppRegistry, HEALTH_JOB};
use crate::reload::{Reason, Reloader};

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

/// The services mounted, and the apps that turn them on or off.
pub struct Mounted {
	services: Services,
	/// The services' jobs, until the runner takes them.
	jobs: Vec<Job>,
	apps: Arc<AppRegistry>,
	reloader: Arc<Reloader>,
}

impl Mounted {
	/// The jobs to register: the services' and the probe of the apps. Taken once.
	pub fn jobs(&mut self) -> Vec<Job> {
		let mut jobs = std::mem::take(&mut self.jobs);

		jobs.push(AppRegistry::job(&self.apps));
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
	// The services publish on the bus the pages listen to, and read from it who watches them
	let (services, jobs) = registrar
		.telling(events.clone())
		.mount(&Head {
			db: db.clone(),
			registry: registry.clone(),
			summaries: SummaryThreads::Own(SUMMARY_THREADS),
		})
		.map_err(|problem| format!("cannot mount the services: {problem}"))?;
	// A page may watch only a service that is there and on; any other name is dropped
	events.watches().admit(services.admission());
	// The download clients hear from octarr only while a Downloads page is open, and only as much
	// as they may be asked: the downloads service probes them then, and the health job never
	let apps = Arc::new(
		AppRegistry::new(registry)?
			.telling(events)
			.probed_on_demand(octarr_downloads::KINDS),
	);
	let reloader = Arc::new(
		Reloader::new(
			config.apps.config_dir.clone(),
			services.clone(),
			Arc::clone(&apps),
			registry,
		)
		.map_err(|problem| problem.to_string())?,
	);

	reloader.reload(Reason::Boot).await;

	Ok(Mounted {
		services,
		jobs,
		apps,
		reloader,
	})
}

#[cfg(test)]
mod tests;
