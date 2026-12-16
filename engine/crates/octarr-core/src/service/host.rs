//! The head's side of the contract: the registrar that checks what services declare, and the
//! registry that holds them once mounted.

use std::collections::BTreeSet;
use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, PoisonError};

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State as AxumState};
use axum::middleware::Next;
use http::header::{self, HeaderValue};
use http::{Response, StatusCode};
use serde::Serialize;
use tokio::runtime::Handle;
use tokio::time::Instant;

use super::context::{Context, Live, Runtime, pinned};
use super::isolate::{Failure, isolated};
use super::open::OpenPattern;
use super::verdicts::Verdicts;
use super::{
	API_PREFIX, APPS_PAGE, INTERNAL_PREFIX, MountError, NavEntry, Needs, Off, Service,
	ServiceError, ServiceErrorCode, State, Summary, SummaryError,
};
use crate::actions::{Kernel, ServiceActions};
use crate::apps::Apps;
use crate::db::{Database, MigrationSet};
use crate::events::Events;
use crate::jobs::{CORE_OWNER, Job, JobsHandle};
use crate::log;
use crate::metrics::{Counter, Gauge, Registry};
use crate::server::RouteClass;

/// Ids a service may not take: the head's own owner, the first segments of the head's and the web
/// process's own paths, and the prefixes of the head's tables (a service's tables are named
/// `<id>_…`, so a service called `action` would reach the ledger).
const RESERVED: [&str; 17] = [
	CORE_OWNER,
	"api",
	"apps",
	"internal",
	"login",
	"logout",
	"setup",
	"settings",
	"healthz",
	"readyz",
	"metrics",
	"src",
	"assets",
	"action",
	"actions",
	"decisions",
	"ledger",
];

/// The longest id: it is a prefix of table and metric names.
const MAX_ID: usize = 24;

/// Why a service was refused at registration. Each is a mistake in the service's code, so the
/// engine does not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegisterError {
	/// The id is not a lower-case letter, then lower-case letters and digits, or is too long.
	BadId(String),
	/// The id is one of the head's own words.
	Reserved(String),
	/// Another service has the id.
	Duplicate(String),
	/// The service's migrations are owned by someone else.
	ForeignMigrations {
		/// The service.
		id: String,
		/// The owner its set names.
		owner: String,
	},
	/// A navigation entry leads outside `/<id>/`.
	NavigationOutside {
		/// The service.
		id: String,
		/// The entry's path.
		path: String,
	},
}

impl fmt::Display for RegisterError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::BadId(id) => write!(
				f,
				"service id {id:?}: an id is a lower-case letter, then up to {} lower-case letters and digits",
				MAX_ID - 1
			),
			Self::Reserved(id) => write!(f, "service id {id:?} is one of the head's own words"),
			Self::Duplicate(id) => write!(f, "two services have the id {id:?}"),
			Self::ForeignMigrations { id, owner } => write!(
				f,
				"the {id} service's migrations are owned by {owner:?}: a service owns its own"
			),
			Self::NavigationOutside { id, path } => write!(
				f,
				"the {id} service's navigation entry {path:?} is not under /{id}/"
			),
		}
	}
}

impl std::error::Error for RegisterError {}

fn is_id(id: &str) -> bool {
	let mut bytes = id.bytes();

	id.len() <= MAX_ID
		&& bytes.next().is_some_and(|first| first.is_ascii_lowercase())
		&& bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

/// Collects the services before the boot mounts them. The engine registers every service in one
/// place, one line each.
#[derive(Default)]
pub struct Registrar {
	services: Vec<Arc<dyn Service>>,
	/// The bus the services publish on and read their watchers from. A bus of their own, which
	/// no stream carries, until [`Registrar::telling`] names the engine's.
	events: Option<Events>,
	/// The kernel the services' playbooks register with; a kernel of its own over the head's
	/// database when none is given.
	actions: Option<Kernel>,
}

impl fmt::Debug for Registrar {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_list()
			.entries(self.services.iter().map(|service| service.id()))
			.finish()
	}
}

impl Registrar {
	#[must_use]
	pub fn new() -> Self {
		Self::default()
	}

	/// The same registrar, its services publishing on `events` and reading who watches their pages
	/// from it ([`Context::publish`], [`Context::watchers`]).
	#[must_use]
	pub fn telling(mut self, events: Events) -> Self {
		self.events = Some(events);
		self
	}

	/// The action kernel the services reach through their [`Context`].
	#[must_use]
	pub fn with_actions(mut self, kernel: Kernel) -> Self {
		self.actions = Some(kernel);
		self
	}

	/// Adds `service`, once its declarations are checked.
	///
	/// # Errors
	///
	/// [`RegisterError`] for a bad or taken id, migrations of another owner, or a navigation
	/// entry outside the service's pages.
	pub fn register(&mut self, service: impl Service) -> Result<(), RegisterError> {
		let id = service.id();

		if !is_id(id) {
			return Err(RegisterError::BadId(id.to_owned()));
		}

		if RESERVED.contains(&id) {
			return Err(RegisterError::Reserved(id.to_owned()));
		}

		if self.services.iter().any(|known| known.id() == id) {
			return Err(RegisterError::Duplicate(id.to_owned()));
		}

		let owner = service.migrations().owner();

		if owner != id {
			return Err(RegisterError::ForeignMigrations {
				id: id.to_owned(),
				owner: owner.to_owned(),
			});
		}

		let pages = format!("/{id}/");

		if let Some(entry) = service
			.navigation()
			.into_iter()
			.find(|entry| !entry.path.starts_with(&pages))
		{
			return Err(RegisterError::NavigationOutside {
				id: id.to_owned(),
				path: entry.path,
			});
		}

		self.services.push(Arc::new(service));
		Ok(())
	}

	/// The registered services' ids, in the order they were registered.
	#[must_use]
	pub fn ids(&self) -> Vec<&'static str> {
		self.services.iter().map(|service| service.id()).collect()
	}

	/// Every service's migrations, in the order they were registered, for the boot to apply
	/// whether the services turn out on or off.
	#[must_use]
	pub fn migrations(&self) -> Vec<MigrationSet> {
		self.services
			.iter()
			.map(|service| service.migrations())
			.collect()
	}

	/// Gives each service its [`Context`], takes its routes and jobs, and returns the registry
	/// and the jobs for the runner. Every service starts off, as with no apps configured, until
	/// [`Services::apply`] says otherwise.
	///
	/// # Errors
	///
	/// When a service cannot be set up, or the head's own metrics cannot be registered.
	pub fn mount(self, head: &Head) -> Result<(Services, Vec<Job>), MountError> {
		let live = Live::default();
		let events = self.events.unwrap_or_else(|| Events::new(0));
		let pool = Pool::new(head.summaries)?;
		let mut states = Vec::with_capacity(self.services.len());
		let jobs_handle = Arc::new(OnceLock::new());
		let enabled = head.registry.gauge(
			"octarr_service_enabled",
			"Whether a service is on (1) or off (0)",
			["service"],
		)?;
		let panics = head.registry.counter(
			"octarr_service_panics_total",
			"Panics in a service's code, by where they happened",
			["service", "where"],
		)?;
		let mut slots = Vec::with_capacity(self.services.len());
		let mut jobs = Vec::new();
		let kernel = self
			.actions
			.unwrap_or_else(|| Kernel::new(head.db.clone(), Events::new(0)));
		let verdicts = Verdicts::default();

		for (index, service) in self.services.into_iter().enumerate() {
			let id = service.id();
			let needs = service.needs();
			let context = Context::new(
				id,
				needs.kinds(),
				live.clone(),
				index,
				head.db.confined_to(id),
				head.registry.clone(),
				Arc::clone(&jobs_handle),
				events.clone(),
				ServiceActions::new(id, kernel.clone()),
				verdicts.clone(),
			);
			let routes = service
				.routes(&context)
				.map_err(|error| MountError(format!("the {id} service: {error}")))?;

			for job in service
				.jobs(&context)
				.map_err(|error| MountError(format!("the {id} service: {error}")))?
			{
				if job.owner() != id {
					return Err(MountError(format!(
						"the {id} service declared the job {}/{}: a service's jobs are its own",
						job.owner(),
						job.name()
					)));
				}

				jobs.push(job);
			}

			let unmet = needs.unmet(&BTreeSet::new());
			let state = if unmet.is_empty() {
				State::On
			} else {
				State::Off(Off::MissingApps { missing: unmet })
			};
			enabled.set([id], f64::from(u8::from(state.is_on())));
			states.push(state);
			slots.push(Arc::new(Slot {
				index,
				live: live.clone(),
				announced: AtomicBool::new(false),
				summarizing: Arc::new(AtomicBool::new(false)),
				service,
				context,
				needs,
				routes: std::sync::Mutex::new(Some(routes)),
			}));
		}

		live.replace(Runtime {
			apps: Apps::new(),
			states,
		});
		let services = Services {
			shared: Arc::new(Shared {
				slots,
				live,
				pool,
				jobs: jobs_handle,
				enabled,
				panics,
			}),
		};

		Ok((services, jobs))
	}
}

/// What the head hands the registrar to mount the services with.
#[derive(Debug, Clone)]
pub struct Head {
	/// The engine's database: each service gets it confined to its own tables.
	pub db: Database,
	/// The engine's metrics registry: each service gets it under its own prefix.
	pub registry: Registry,
	/// Where the summaries run.
	pub summaries: SummaryThreads,
}

/// Where the services' summaries run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SummaryThreads {
	/// On a runtime of their own with this many worker threads (at least one), apart from the
	/// threads that serve requests: a summary that keeps its thread busy holds up other
	/// summaries at most, never a page. The engine's.
	Own(usize),
	/// On the runtime of whoever asks. For tests on tokio's paused clock, which a runtime of their
	/// own would not follow.
	Caller,
}

/// The runtime the summaries run on, when they have one of their own.
struct Pool(Option<tokio::runtime::Runtime>);

impl Pool {
	fn new(threads: SummaryThreads) -> Result<Self, MountError> {
		let SummaryThreads::Own(threads) = threads else {
			return Ok(Self(None));
		};

		tokio::runtime::Builder::new_multi_thread()
			.worker_threads(threads.max(1))
			.max_blocking_threads(threads.max(1))
			.thread_name("octarr-summary")
			.enable_all()
			.build()
			.map(|runtime| Self(Some(runtime)))
			.map_err(|error| MountError(format!("cannot start the summaries' threads: {error}")))
	}

	/// Where a summary is started.
	fn handle(&self) -> Handle {
		self.0
			.as_ref()
			.map_or_else(Handle::current, |runtime| runtime.handle().clone())
	}
}

impl Drop for Pool {
	fn drop(&mut self) {
		// Dropped where blocking is not allowed, in the engine's own runtime: a summary still
		// running is left to end with the process
		if let Some(runtime) = self.0.take() {
			runtime.shutdown_background();
		}
	}
}

struct Slot {
	service: Arc<dyn Service>,
	context: Context,
	needs: Needs,
	/// Where the service is in the runtime's states.
	index: usize,
	live: Live,
	/// Whether the state was logged once, so the boot says how every service starts.
	announced: AtomicBool,
	/// Whether a summary of the service is still running: one that is stuck is not started
	/// again for every page that asks.
	summarizing: Arc<AtomicBool>,
	/// Taken once by [`Services::router`].
	routes: std::sync::Mutex<Option<Router>>,
}

/// Clears [`Slot::summarizing`] when the summary's task ends, however it ends.
struct Summarized(Arc<AtomicBool>);

impl Drop for Summarized {
	fn drop(&mut self) {
		self.0.store(false, Ordering::Release);
	}
}

impl Slot {
	fn id(&self) -> &'static str {
		self.service.id()
	}

	fn state(&self) -> State {
		self.live.latest().state(self.index)
	}

	/// Starts the service's summary on a task of its own on `on`, with the apps of `runtime`, or
	/// `None` while the last one has not ended yet.
	fn summarize(
		&self,
		on: &Handle,
		runtime: Arc<Runtime>,
		deadline: Instant,
	) -> Option<impl Future<Output = Result<Result<Summary, SummaryError>, Failure>> + use<>> {
		if self.summarizing.swap(true, Ordering::AcqRel) {
			return None;
		}

		let running = Summarized(Arc::clone(&self.summarizing));
		let service = Arc::clone(&self.service);
		let context = self.context.clone();

		Some(isolated(
			on,
			pinned(&self.live, runtime, async move {
				let _running = running;

				service.summary(&context, deadline).await
			}),
		))
	}
}

struct Shared {
	slots: Vec<Arc<Slot>>,
	live: Live,
	pool: Pool,
	jobs: Arc<OnceLock<JobsHandle>>,
	enabled: Gauge<1>,
	panics: Counter<2>,
}

/// A service as the head sees it now.
#[derive(Debug, Clone)]
pub struct ServiceInfo {
	pub id: &'static str,
	pub title: &'static str,
	pub state: State,
	pub navigation: Vec<NavEntry>,
	pub needs: Needs,
}

/// Why a summary could not be shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "unavailable.ts"))]
pub enum Unavailable {
	/// The service said it could not work it out.
	Failed,
	/// It was not ready by the deadline.
	TimedOut,
	/// Its code panicked.
	Panicked,
}

/// What Home shows for one service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "summary-outcome.ts"))]
pub enum SummaryOutcome {
	/// The service is on and said this.
	On {
		/// What it said.
		summary: Summary,
	},
	/// The service is off.
	Off {
		/// Why.
		off: Off,
		/// Why, in a sentence.
		message: String,
	},
	/// The service is on, and its summary could not be had.
	Unavailable {
		/// Why.
		reason: Unavailable,
	},
}

/// One service's line on Home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceSummary {
	pub id: &'static str,
	pub title: &'static str,
	pub outcome: SummaryOutcome,
}

/// The mounted services. Cheap to clone: clones share everything.
#[derive(Clone)]
pub struct Services {
	shared: Arc<Shared>,
}

impl fmt::Debug for Services {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_list()
			.entries(
				self.shared
					.slots
					.iter()
					.map(|slot| (slot.id(), slot.state().is_on())),
			)
			.finish()
	}
}

impl Services {
	/// Turns each service on or off for the apps configured now and the services the
	/// configuration disables, and hands the services the new set of clients. Says in the log
	/// how each service starts, then each change.
	///
	/// The clients and every state change at once: a service's request, job or summary sees
	/// either the configuration before or the one after, never half of each.
	pub fn apply(&self, apps: &Apps, disabled: &BTreeSet<String>) {
		let configured = apps.kinds();
		let states: Vec<State> = self
			.shared
			.slots
			.iter()
			.map(|slot| {
				let unmet = slot.needs.unmet(&configured);

				if disabled.contains(slot.id()) {
					State::Off(Off::Disabled)
				} else if unmet.is_empty() {
					State::On
				} else {
					State::Off(Off::MissingApps { missing: unmet })
				}
			})
			.collect();
		let before = self.shared.live.replace(Runtime {
			apps: apps.clone(),
			states: states.clone(),
		});

		for (slot, state) in self.shared.slots.iter().zip(states) {
			let id = slot.id();
			let before = before.state(slot.index);

			self.shared
				.enabled
				.set([id], f64::from(u8::from(state.is_on())));

			if before != state || !slot.announced.swap(true, Ordering::AcqRel) {
				match &state {
					State::On => log::info(format_args!("service {id} is on")),
					State::Off(off) => log::info(format_args!(
						"service {id}: {}",
						off.message(slot.service.title())
					)),
				}
			}
		}
	}

	/// Hands the services the running job runner, for [`Context::jobs`].
	pub fn attach_jobs(&self, jobs: JobsHandle) {
		let _ = self.shared.jobs.set(jobs);
	}

	/// The ids of the services, in the order they were registered.
	#[must_use]
	pub fn ids(&self) -> Vec<&'static str> {
		self.shared.slots.iter().map(|slot| slot.id()).collect()
	}

	/// Whether a service of this id is registered and on now: what a page may watch.
	#[must_use]
	pub fn is_on(&self, id: &str) -> bool {
		let runtime = self.shared.live.latest();

		self.shared
			.slots
			.iter()
			.any(|slot| slot.id() == id && runtime.state(slot.index).is_on())
	}

	/// What says whether a page may watch the service of an id: [`Self::is_on`], holding the
	/// services only weakly. The events bus keeps it for as long as the engine runs, and the
	/// services hold the bus, so a strong hold would keep both alive for ever.
	pub fn admission(&self) -> impl Fn(&str) -> bool + Send + Sync + 'static {
		let shared = Arc::downgrade(&self.shared);

		move |id| {
			shared
				.upgrade()
				.is_some_and(|shared| Self { shared }.is_on(id))
		}
	}

	/// Every service as it is now, in the order they were registered.
	#[must_use]
	pub fn info(&self) -> Vec<ServiceInfo> {
		let runtime = self.shared.live.latest();

		self.shared
			.slots
			.iter()
			.map(|slot| ServiceInfo {
				id: slot.id(),
				title: slot.service.title(),
				state: runtime.state(slot.index),
				navigation: slot.service.navigation(),
				needs: slot.needs.clone(),
			})
			.collect()
	}

	/// The navigation entries of the services that are on, in their order.
	#[must_use]
	pub fn navigation(&self) -> Vec<NavEntry> {
		let mut entries: Vec<NavEntry> = self
			.info()
			.into_iter()
			.filter(|service| service.state.is_on())
			.flat_map(|service| service.navigation)
			.collect();

		entries.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.label.cmp(&b.label)));
		entries
	}

	/// Where a request for the page `path` goes instead, when the page is one of a service that
	/// is off: the Apps page, with a query that says what is missing. `None` for every other
	/// path.
	#[must_use]
	pub fn page_redirect(&self, path: &str) -> Option<String> {
		let first = path.strip_prefix('/')?.split('/').next()?;
		let slot = self.shared.slots.iter().find(|slot| slot.id() == first)?;

		slot.state()
			.off()
			.map(|off| format!("{APPS_PAGE}?{}", off.query(first)))
	}

	/// The routes the services open to callers without a session or a token
	/// ([`Service::open_routes`]), whole: `POST /api/v1/<id>/webhooks/{app}`. One whose path is
	/// not a pattern ([`OpenPattern::new`]) is left out.
	#[must_use]
	pub fn open_routes(&self) -> Vec<OpenPattern> {
		self.shared
			.slots
			.iter()
			.flat_map(|slot| {
				slot.service.open_routes().iter().filter_map(|route| {
					OpenPattern::new(
						route.method.clone(),
						&format!("{API_PREFIX}/{}{}", slot.id(), route.path),
					)
				})
			})
			.collect()
	}

	/// Every service's API, each under `/api/v1/<id>` and, for the pages, `/internal/<id>`: its own routes behind a guard that
	/// answers for it while it is off, keeps a panic to the request that caused it, and answers
	/// what no route of it takes with a 404 of its own. The routes are taken once: a second call
	/// has none.
	pub fn router(&self) -> Router {
		let mut router = Router::new();

		for slot in &self.shared.slots {
			let Some(own) = slot
				.routes
				.lock()
				.unwrap_or_else(PoisonError::into_inner)
				.take()
			else {
				continue;
			};
			let guard = Guard {
				slot: Arc::clone(slot),
				panics: self.shared.panics.clone(),
			};
			let not_found = {
				let id = slot.id();
				move || async move {
					error(
						StatusCode::NOT_FOUND,
						&ServiceError {
							error: ServiceErrorCode::NotFound,
							service: id.to_owned(),
							message: "No such route.".to_owned(),
							off: None,
						},
					)
				}
			};
			let api = own
				.fallback(not_found)
				.layer(axum::middleware::from_fn_with_state(
					Arc::new(guard),
					guard_service,
				));

			// The pages write through `/internal/<id>`, which only the web process reaches, as
			// the reader whose session it relays; each route still checks who that is
			router = router
				.nest(&format!("{INTERNAL_PREFIX}/{}", slot.id()), api.clone())
				.nest(&format!("{API_PREFIX}/{}", slot.id()), api);
		}

		router
	}

	/// Every service's summary, worked out together, each on a task of its own on the
	/// summaries' threads ([`SummaryThreads`]). The deadline is kept here, around the wait for
	/// each task, and a task still running then is aborted: one that fails, panics, is late or
	/// keeps its thread busy is unavailable, and the others are not held up. A service whose last
	/// summary has not ended yet is not asked again. Each summary works with the apps its
	/// service was found on with.
	pub async fn summaries(&self, deadline: Instant) -> Vec<ServiceSummary> {
		let runtime = self.shared.live.latest();
		let on = self.shared.pool.handle();
		let started: Vec<_> = self
			.shared
			.slots
			.iter()
			.map(|slot| {
				let state = runtime.state(slot.index);
				let pending = state
					.is_on()
					.then(|| slot.summarize(&on, Arc::clone(&runtime), deadline));

				(slot, state, pending)
			})
			.collect();
		let mut summaries = Vec::with_capacity(started.len());

		for (slot, state, pending) in started {
			let (id, title) = (slot.id(), slot.service.title());
			let unavailable = |reason| SummaryOutcome::Unavailable { reason };
			let outcome = match (state, pending) {
				(State::Off(off), _) => SummaryOutcome::Off {
					message: off.message(title),
					off,
				},
				(State::On, None | Some(None)) => {
					log::warn(format_args!(
						"service {id}: its last summary is still running"
					));
					unavailable(Unavailable::TimedOut)
				}
				(State::On, Some(Some(pending))) => {
					match tokio::time::timeout_at(deadline, pending).await {
						Ok(Ok(Ok(summary))) => SummaryOutcome::On { summary },
						Ok(Ok(Err(error))) => {
							log::warn(format_args!(
								"service {id}: its summary failed ({})",
								error.class()
							));
							unavailable(Unavailable::Failed)
						}
						Ok(Err(Failure::Panicked)) => {
							self.shared.panics.inc([id, "summary"]);
							log::error(format_args!("service {id}: its summary panicked"));
							unavailable(Unavailable::Panicked)
						}
						Ok(Err(Failure::Cancelled)) | Err(_) => {
							log::warn(format_args!(
								"service {id}: its summary was not ready by the deadline"
							));
							unavailable(Unavailable::TimedOut)
						}
					}
				}
			};

			summaries.push(ServiceSummary { id, title, outcome });
		}

		summaries
	}
}

/// A service's error as JSON, never cached.
pub(crate) fn error(status: StatusCode, body: &ServiceError) -> Response<Body> {
	json(status, body)
}

/// Any value as a JSON answer, never cached, counted as a service's: for the routes of the head's
/// API and of the services, which have no JSON extractor of their own.
pub fn json(status: StatusCode, body: &impl Serialize) -> Response<Body> {
	let (status, bytes) = match serde_json::to_vec(body) {
		Ok(bytes) => (status, bytes),
		// Only a map with keys that are not strings fails, and none of these has one
		Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, b"{}".to_vec()),
	};
	let mut response = Response::new(Body::from(bytes));
	*response.status_mut() = status;
	let headers = response.headers_mut();
	headers.insert(
		header::CONTENT_TYPE,
		HeaderValue::from_static("application/json; charset=utf-8"),
	);
	headers.insert(
		header::CACHE_CONTROL,
		HeaderValue::from_static("private, no-store"),
	);

	RouteClass::SERVICE.on(response)
}

struct Guard {
	slot: Arc<Slot>,
	panics: Counter<2>,
}

/// In front of every route of a service: 404 while it is off, and its route on a task of its
/// own while it is on, so a panic is a 500 for this request alone.
async fn guard_service(
	AxumState(guard): AxumState<Arc<Guard>>,
	request: Request,
	next: Next,
) -> Response<Body> {
	let id = guard.slot.id();
	let title = guard.slot.service.title();
	// One look at the runtime: the request is let in, and served, with the same apps
	let runtime = guard.slot.live.latest();

	if let State::Off(off) = runtime.state(guard.slot.index) {
		return error(
			StatusCode::NOT_FOUND,
			&ServiceError {
				error: ServiceErrorCode::ServiceOff,
				service: id.to_owned(),
				message: off.message(title),
				off: Some(off),
			},
		);
	}

	// The path as the service's router sees it is under its prefix
	let route = format!(
		"{} {API_PREFIX}/{id}{}",
		request.method(),
		request.uri().path()
	);

	if let Ok(response) = isolated(
		&Handle::current(),
		pinned(&guard.slot.live, runtime, next.run(request)),
	)
	.await
	{
		if response.extensions().get::<RouteClass>().is_none() {
			RouteClass::SERVICE.on(response)
		} else {
			response
		}
	} else {
		// What the panic said stays out of the log: it can quote anything the code held
		guard.panics.inc([id, "route"]);
		log::error(format_args!("service {id} panicked on {route}"));

		error(
			StatusCode::INTERNAL_SERVER_ERROR,
			&ServiceError {
				error: ServiceErrorCode::ServiceFailed,
				service: id.to_owned(),
				message: format!(
					"{title} failed on this request. The engine's log says why; the rest of octarr works as before."
				),
				off: None,
			},
		)
	}
}
