//! What a service gets from the head: [`Context`], and the handles in it.

use std::collections::BTreeSet;
use std::fmt;
use std::future::Future;
use std::sync::{Arc, OnceLock, PoisonError, RwLock};
use std::time::Duration;

use tokio::sync::watch;

use crate::actions::ServiceActions;
use crate::apps::{Apps, Kind};
use crate::db::ServiceDatabase;
use crate::events::Events;
use crate::jobs::{Job, JobContext, JobError, JobSnapshot, JobsHandle, TriggerError, Triggered};
use crate::metrics::{Counter, Gauge, Histogram, RegisterError, Registry};

use super::State;
use super::verdicts::Verdicts;

/// What the services run with now: the configured apps and every service's state, by the order
/// the services were registered in. A reload builds a new one and swaps it in whole, so nothing
/// reads the apps of one configuration with the states of another.
#[derive(Debug, Default)]
pub(super) struct Runtime {
	pub(super) apps: Apps,
	pub(super) states: Vec<State>,
}

impl Runtime {
	/// The state of the service at `index`; off, as with no apps, for one it doesn't know.
	pub(super) fn state(&self, index: usize) -> State {
		self.states
			.get(index)
			.cloned()
			.unwrap_or(State::Off(super::Off::MissingApps {
				missing: Vec::new(),
			}))
	}
}

tokio::task_local! {
	/// The runtime a request or a summary was let in with, for the service's code that serves it:
	/// it reads the same apps the decision to let it in was made with, whatever a reload does
	/// meanwhile. With the [`Live`] it came from: only that one gives it.
	static PINNED: (Live, Arc<Runtime>);
}

/// Runs `work` with `runtime`, which came from `live`, as what [`Live::now`] of that same `live`
/// gives inside it.
pub(super) fn pinned<F: Future>(
	live: &Live,
	runtime: Arc<Runtime>,
	work: F,
) -> impl Future<Output = F::Output> + use<F> {
	PINNED.scope((live.clone(), runtime), work)
}

/// The running [`Runtime`], shared by the registry and every [`Context`]. Cheap to clone.
#[derive(Debug, Clone, Default)]
pub(super) struct Live(Arc<RwLock<Arc<Runtime>>>);

impl Live {
	/// The runtime as it is now, whole; inside a request or a summary let in through this one,
	/// the one it was let in with.
	pub(super) fn now(&self) -> Arc<Runtime> {
		PINNED
			.try_with(|(live, runtime)| self.is(live).then(|| Arc::clone(runtime)))
			.ok()
			.flatten()
			.unwrap_or_else(|| self.latest())
	}

	/// Whether `other` is this one, or a clone of it.
	fn is(&self, other: &Self) -> bool {
		Arc::ptr_eq(&self.0, &other.0)
	}

	/// The runtime as the last reload left it.
	pub(super) fn latest(&self) -> Arc<Runtime> {
		Arc::clone(&self.0.read().unwrap_or_else(PoisonError::into_inner))
	}

	/// Swaps in `runtime` and gives the one it replaced.
	pub(super) fn replace(&self, runtime: Runtime) -> Arc<Runtime> {
		std::mem::replace(
			&mut *self.0.write().unwrap_or_else(PoisonError::into_inner),
			Arc::new(runtime),
		)
	}
}

/// Everything a service may reach, and nothing else: the clients of the apps it declared, its
/// own tables, its own jobs and its own metrics. Cheap to clone.
///
/// There is deliberately no way from here to the head's [`Database`](crate::db::Database), to
/// the action kernel's switches or a [`WritePermit`](crate::actions::WritePermit), to
/// the metrics registry as a whole, to another service, or to a client of a kind the service did
/// not declare.
#[derive(Clone)]
pub struct Context {
	inner: Arc<Inner>,
}

struct Inner {
	id: &'static str,
	kinds: BTreeSet<Kind>,
	/// Every configured app and every service's state, as of the last good configuration. The
	/// apps are narrowed to `kinds` on the way out.
	live: Live,
	/// Where this service is in the runtime's states.
	index: usize,
	db: ServiceDatabase,
	metrics: ServiceMetrics,
	jobs: ServiceJobs,
	events: Events,
	actions: ServiceActions,
	verdicts: Verdicts,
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
	#[expect(
		clippy::too_many_arguments,
		reason = "each is one handle the registrar made for the service, handed over once"
	)]
	pub(super) fn new(
		id: &'static str,
		kinds: BTreeSet<Kind>,
		live: Live,
		index: usize,
		db: ServiceDatabase,
		registry: Registry,
		jobs: Arc<OnceLock<JobsHandle>>,
		events: Events,
		actions: ServiceActions,
		verdicts: Verdicts,
	) -> Self {
		Self {
			inner: Arc::new(Inner {
				id,
				kinds,
				live,
				index,
				db,
				metrics: ServiceMetrics { id, registry },
				jobs: ServiceJobs { id, jobs },
				events,
				actions,
				verdicts,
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
	/// app whose settings stayed the same keeps its client. Within a request or a summary, the
	/// set it was let in with, also after a reload meanwhile; a task the service spawns itself
	/// sees the latest.
	#[must_use]
	pub fn apps(&self) -> Apps {
		self.inner.live.now().apps.only(&self.inner.kinds)
	}

	/// The clients of the apps the service declared as the last reload left them, also inside a
	/// request let in with an older set: for what the service keeps across requests, which must
	/// never reach an app through a client a reload replaced.
	#[must_use]
	pub fn latest_apps(&self) -> Apps {
		self.inner.live.latest().apps.only(&self.inner.kinds)
	}

	/// Whether the service is on now.
	#[must_use]
	pub fn is_on(&self) -> bool {
		self.inner.live.now().state(self.inner.index).is_on()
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

	/// The action kernel, as the service reaches it: its own playbooks, and proposals of their
	/// actions. Every write the service makes to an app goes through here.
	#[must_use]
	pub fn actions(&self) -> &ServiceActions {
		&self.inner.actions
	}

	/// The verdicts the services share on transfers: one that keeps them provides its own, one
	/// that lists transfers reads them. Never another service's tables.
	#[must_use]
	pub fn verdicts(&self) -> &Verdicts {
		&self.inner.verdicts
	}

	/// The service's own jobs, once the runner started.
	#[must_use]
	pub fn jobs(&self) -> &ServiceJobs {
		&self.inner.jobs
	}

	/// Tells the pages that these topics of the service changed. A topic is the service's id or
	/// under it (`downloads`, `downloads.transfers`): one that is not is dropped with a log line,
	/// as one that breaks the bus's rule is.
	pub fn publish<'a>(&self, topics: impl IntoIterator<Item = &'a str>) {
		let id = self.inner.id;
		let own: Vec<&str> = topics
			.into_iter()
			.filter(|topic| {
				let ours = topic
					.strip_prefix(id)
					.is_some_and(|rest| rest.is_empty() || rest.starts_with('.'));

				if !ours {
					crate::log::warn(format_args!(
						"service {id}: dropped a topic that is not its own: {topic:?}"
					));
				}

				ours
			})
			.collect();

		if !own.is_empty() {
			self.inner.events.publish(own);
		}
	}

	/// How many event streams watch the service's pages now, and every change of it: a page
	/// that opens its stream as `/api/v1/events?watch=<id>` counts while the stream is open.
	#[must_use]
	pub fn watchers(&self) -> watch::Receiver<usize> {
		self.inner.events.watches().watching(self.inner.id)
	}

	/// The service's topics the open streams name, each once: what its pages show now, as finely
	/// as they said (`downloads.transfer.<one>`).
	#[must_use]
	pub fn watched(&self) -> Vec<String> {
		self.inner.events.watches().topics(self.inner.id)
	}

	/// Ends when the engine starts to stop: a task the service runs for the life of the engine
	/// stops then, and with it whatever it was asking.
	pub async fn closing(&self) {
		self.inner.events.closed().await;
	}

	/// A job of this service named `name`, run every `interval` while the service is on. The
	/// rest of [`Job`]'s builder (a jitter, a timeout) applies to what this returns.
	pub fn job<F, Fut>(&self, name: &str, interval: Duration, run: F) -> Job
	where
		F: Fn(JobContext) -> Fut + Send + Sync + 'static,
		Fut: Future<Output = Result<(), JobError>> + Send + 'static,
	{
		let (live, index) = (self.inner.live.clone(), self.inner.index);

		Job::new(self.inner.id, name, interval, run).when(move || live.now().state(index).is_on())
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

	/// [`Registry::collect_with`]: `collector` runs before every render.
	pub fn collect_with(&self, collector: impl Fn() + Send + Sync + 'static) {
		self.registry.collect_with(collector);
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
