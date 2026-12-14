//! What a service gets from the head: [`Context`], and the handles in it.

use std::collections::BTreeSet;
use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, PoisonError, RwLock};
use std::time::Duration;

use crate::apps::{Apps, Kind};
use crate::db::ServiceDatabase;
use crate::jobs::{Job, JobContext, JobError, JobSnapshot, JobsHandle, TriggerError, Triggered};
use crate::metrics::{Counter, Gauge, Histogram, RegisterError, Registry};

/// Everything a service may reach, and nothing else: the clients of the apps it declared, its
/// own tables, its own jobs and its own metrics. Cheap to clone.
///
/// There is deliberately no way from here to the head's [`Database`](crate::db::Database), to
/// the metrics registry as a whole, to another service, or to a client of a kind the service did
/// not declare.
#[derive(Clone)]
pub struct Context {
	inner: Arc<Inner>,
}

struct Inner {
	id: &'static str,
	kinds: BTreeSet<Kind>,
	/// Every configured app, as of the last good configuration. Narrowed to `kinds` on the way
	/// out.
	apps: Arc<RwLock<Apps>>,
	on: Arc<AtomicBool>,
	db: ServiceDatabase,
	metrics: ServiceMetrics,
	jobs: ServiceJobs,
}

impl fmt::Debug for Context {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Context")
			.field("id", &self.inner.id)
			.field("kinds", &self.inner.kinds)
			.finish_non_exhaustive()
	}
}

impl Context {
	pub(super) fn new(
		id: &'static str,
		kinds: BTreeSet<Kind>,
		apps: Arc<RwLock<Apps>>,
		on: Arc<AtomicBool>,
		db: ServiceDatabase,
		registry: Registry,
		jobs: Arc<OnceLock<JobsHandle>>,
	) -> Self {
		Self {
			inner: Arc::new(Inner {
				id,
				kinds,
				apps,
				on,
				db,
				metrics: ServiceMetrics { id, registry },
				jobs: ServiceJobs { id, jobs },
			}),
		}
	}

	/// The service's id.
	#[must_use]
	pub fn id(&self) -> &'static str {
		self.inner.id
	}

	/// The clients of the apps the service declared ([`Needs`](super::Needs)), as configured now.
	/// Ask again for each piece of work: a reload of the configuration changes the set, and an
	/// app whose settings stayed the same keeps its client.
	#[must_use]
	pub fn apps(&self) -> Apps {
		self.inner
			.apps
			.read()
			.unwrap_or_else(PoisonError::into_inner)
			.only(&self.inner.kinds)
	}

	/// Whether the service is on now.
	#[must_use]
	pub fn is_on(&self) -> bool {
		self.inner.on.load(Ordering::Acquire)
	}

	/// The engine's database, confined to the service's own tables.
	#[must_use]
	pub fn db(&self) -> &ServiceDatabase {
		&self.inner.db
	}

	/// Where the service registers its metrics, every name under `octarr_<id>_`.
	#[must_use]
	pub fn metrics(&self) -> &ServiceMetrics {
		&self.inner.metrics
	}

	/// The service's own jobs, once the runner started.
	#[must_use]
	pub fn jobs(&self) -> &ServiceJobs {
		&self.inner.jobs
	}

	/// A job of this service named `name`, run every `interval` while the service is on. The
	/// rest of [`Job`]'s builder (a jitter, a timeout) applies to what this returns.
	pub fn job<F, Fut>(&self, name: &str, interval: Duration, run: F) -> Job
	where
		F: Fn(JobContext) -> Fut + Send + Sync + 'static,
		Fut: Future<Output = Result<(), JobError>> + Send + 'static,
	{
		let on = Arc::clone(&self.inner.on);

		Job::new(self.inner.id, name, interval, run).when(move || on.load(Ordering::Acquire))
	}
}

/// A service's metrics: every family it registers is named `octarr_<id>_<name>`.
#[derive(Clone)]
pub struct ServiceMetrics {
	id: &'static str,
	registry: Registry,
}

impl fmt::Debug for ServiceMetrics {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("ServiceMetrics")
			.field("id", &self.id)
			.finish_non_exhaustive()
	}
}

impl ServiceMetrics {
	/// `octarr_<id>_<name>`. The registry keeps a family's name for the life of the process, and
	/// a service registers its few families once, at boot: what is leaked here is bounded.
	fn name(&self, name: &str) -> &'static str {
		format!("octarr_{}_{name}", self.id).leak()
	}

	/// [`Registry::counter`], as `octarr_<id>_<name>`.
	pub fn counter<const N: usize>(
		&self,
		name: &str,
		help: &'static str,
		labels: [&'static str; N],
	) -> Result<Counter<N>, RegisterError> {
		self.registry.counter(self.name(name), help, labels)
	}

	/// [`Registry::gauge`], as `octarr_<id>_<name>`.
	pub fn gauge<const N: usize>(
		&self,
		name: &str,
		help: &'static str,
		labels: [&'static str; N],
	) -> Result<Gauge<N>, RegisterError> {
		self.registry.gauge(self.name(name), help, labels)
	}

	/// [`Registry::histogram`], as `octarr_<id>_<name>`.
	pub fn histogram<const N: usize>(
		&self,
		name: &str,
		help: &'static str,
		labels: [&'static str; N],
		buckets: &[f64],
	) -> Result<Histogram<N>, RegisterError> {
		self.registry
			.histogram(self.name(name), help, labels, buckets)
	}
}

/// A service's view of the job runner: its own jobs, by name.
#[derive(Clone)]
pub struct ServiceJobs {
	id: &'static str,
	jobs: Arc<OnceLock<JobsHandle>>,
}

impl fmt::Debug for ServiceJobs {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("ServiceJobs")
			.field("id", &self.id)
			.finish_non_exhaustive()
	}
}

impl ServiceJobs {
	/// The service's jobs as they are now; empty until the runner started.
	#[must_use]
	pub fn snapshot(&self) -> Vec<JobSnapshot> {
		self.jobs.get().map_or_else(Vec::new, |jobs| {
			jobs.snapshot()
				.into_iter()
				.filter(|job| job.owner == self.id)
				.collect()
		})
	}

	/// One of the service's jobs as it is now.
	#[must_use]
	pub fn job(&self, name: &str) -> Option<JobSnapshot> {
		self.jobs.get().and_then(|jobs| jobs.job(self.id, name))
	}

	/// Asks for a run of one of the service's jobs now ([`JobsHandle::trigger`]).
	///
	/// # Errors
	///
	/// [`TriggerError::Stopping`] before the runner started, and what
	/// [`JobsHandle::trigger`] returns.
	pub fn trigger(&self, name: &str) -> Result<Triggered, TriggerError> {
		self.jobs
			.get()
			.ok_or(TriggerError::Stopping)?
			.trigger(self.id, name)
	}
}
