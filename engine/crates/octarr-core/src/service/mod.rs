//! The service contract: what a service declares, what the head gives it, and the registry that
//! holds the services.
//!
//! A service is a feature built on the tentacles: the healer, the downloads list. It lives in a
//! crate of its own, depends on this crate and on the tentacles, and never on another service. It
//! implements [`Service`], and the engine registers it in one place. Everything else follows from
//! what it declared.
//!
//! # Writing a service
//!
//! ```no_run
//! use std::time::Duration;
//!
//! use axum::Router;
//! use axum::routing::get;
//! use octarr_core::apps::Kind;
//! use octarr_core::db::{DbError, MigrationSet};
//! use octarr_core::jobs::Job;
//! use octarr_core::service::{
//!     BoxFuture, Context, MountError, NavEntry, Needs, Service, Summary, SummaryError,
//!     SummaryStatus,
//! };
//! use tokio::time::Instant;
//!
//! pub struct Subtitles;
//!
//! impl Service for Subtitles {
//!     fn id(&self) -> &'static str {
//!         "subtitles"
//!     }
//!
//!     fn title(&self) -> &'static str {
//!         "Subtitles"
//!     }
//!
//!     // Off until a Bazarr is configured. Whatever Sonarr there is, it gets too.
//!     fn needs(&self) -> Needs {
//!         Needs::new().app(Kind::Bazarr).uses([Kind::Sonarr])
//!     }
//!
//!     // Tables named `subtitles_…`, which the migrator holds it to
//!     fn migrations(&self) -> MigrationSet {
//!         MigrationSet::new("subtitles", &[])
//!     }
//!
//!     fn navigation(&self) -> Vec<NavEntry> {
//!         vec![NavEntry::new("Subtitles", "/subtitles/", 30)]
//!     }
//!
//!     // Mounted under `/api/v1/subtitles`, behind the gate
//!     fn routes(&self, context: &Context) -> Result<Router, MountError> {
//!         let wanted = context.metrics().counter("wanted_reads_total", "Reads of the list", [])?;
//!
//!         Ok(Router::new().route(
//!             "/wanted",
//!             get(move || {
//!                 wanted.inc([]);
//!                 async { "[]" }
//!             }),
//!         ))
//!     }
//!
//!     fn jobs(&self, context: &Context) -> Result<Vec<Job>, MountError> {
//!         let db = context.db().clone();
//!
//!         Ok(vec![context.job("scan", Duration::from_secs(600), move |job| {
//!             let db = db.clone();
//!             async move {
//!                 let now = job.now_ms();
//!                 db.write(move |tx| {
//!                     tx.execute("UPDATE subtitles_state SET scanned_at = ?1", [now])?;
//!                     Ok::<_, DbError>(())
//!                 })
//!                 .await?;
//!                 Ok(())
//!             }
//!         })])
//!     }
//!
//!     fn summary<'a>(
//!         &'a self,
//!         context: &'a Context,
//!         _deadline: Instant,
//!     ) -> BoxFuture<'a, Result<Summary, SummaryError>> {
//!         Box::pin(async move {
//!             let bazarrs = context.apps().names().len();
//!
//!             Ok(Summary::new(SummaryStatus::Ok, "Nothing is missing").fact("Apps", bazarrs))
//!         })
//!     }
//! }
//! ```
//!
//! # What the head does with it
//!
//! - **Registration** ([`Registrar::register`]) checks the declarations: the id is a lower-case
//!   word no other service has, the migrations are its own, every navigation entry is under
//!   `/<id>/`.
//! - **Off when unconfigured.** A service whose needed apps are not all configured, or that the
//!   configuration disables, is off ([`State`]). Its migrations still run, so its data survives a
//!   configuration that is wrong for a while. Its jobs are held back, it has no navigation entry,
//!   its API answers 404 with a [`ServiceError`] that says why, and its pages answer 303 to
//!   `/apps` with a query that names what is missing. The configuration is reloaded while the
//!   engine runs ([`Services::apply`]), and a service turns on or off with it.
//! - **Isolation.** A panic in a route is a 500 for that request, a line in the log with the
//!   service's id and a count in `octarr_service_panics_total`. A panic in a job is one failed
//!   run. A summary that fails, panics or passes its deadline is "unavailable" for that service
//!   alone ([`Services::summaries`]): the collector stops waiting at the deadline, and a summary
//!   still running then is not started again until it ends. The log never holds what a panic
//!   said, nor a summary error's text: only its class ([`SummaryError::new`]).
//! - **No reach-around.** A service gets a [`Context`] and nothing else. It holds the clients of
//!   the kinds the service declared, a database handle confined to its own tables, its own jobs
//!   and a metrics handle that names every series `octarr_<id>_…`. There is no way from it to
//!   another service's routes, rows or clients, nor to the head's.

mod context;
mod host;
mod isolate;
mod open;
#[cfg(test)]
mod tests;
pub mod verdicts;

use std::collections::BTreeSet;
use std::fmt;
use std::future::Future;
use std::pin::Pin;

use axum::Router;
use serde::Serialize;
use tokio::time::Instant;

use crate::apps::Kind;
use crate::db::MigrationSet;
use crate::jobs::Job;
use crate::metrics;

pub use self::context::{Context, ServiceJobs, ServiceMetrics};
pub use self::host::{
	Head, RegisterError, Registrar, ServiceInfo, ServiceSummary, Services, SummaryOutcome,
	SummaryThreads, Unavailable, json,
};
pub use self::open::{OpenPattern, OpenRoute};

/// A boxed future, so [`Service`] can be used as a `dyn` object.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Where every service's API is mounted: `/api/v1/<id>`.
pub const API_PREFIX: &str = "/api/v1";

/// Where the web process sends a page's writes to a service, behind the engine's secret.
pub const INTERNAL_PREFIX: &str = "/internal";

/// The page that lists the apps: where the pages of a service that is off lead.
pub const APPS_PAGE: &str = "/apps";

/// What a service is and what it brings. See the [module](self) for an example and for what the
/// head makes of each declaration.
pub trait Service: Send + Sync + 'static {
	/// The service's id: a lower-case letter, then lower-case letters and digits (`healer`). It
	/// is the owner of the service's migrations and jobs, the prefix of its tables and metrics,
	/// and the first segment of its API (`/api/v1/<id>`) and of its pages (`/<id>/`).
	fn id(&self) -> &'static str;

	/// The service's name for a page (`Healer`).
	fn title(&self) -> &'static str;

	/// The kinds of app the service cannot work without, and the ones it uses when they are
	/// there. The service is on only while every need is met.
	fn needs(&self) -> Needs;

	/// The service's migrations, with its id as their owner. They run at every boot, whether the
	/// service is on or off.
	fn migrations(&self) -> MigrationSet;

	/// The service's entries in the main navigation, each under `/<id>/`. Shown while the service
	/// is on.
	fn navigation(&self) -> Vec<NavEntry>;

	/// The service's routes, which the head mounts under `/api/v1/<id>` behind the gate: a route
	/// asks who is there with the extractors of [`auth`](crate::auth). Called once, at boot. The
	/// router must not set a fallback: the head answers what no route takes with 404.
	///
	/// # Errors
	///
	/// When the service cannot be set up, such as a metric that cannot be registered. The engine
	/// does not start then.
	fn routes(&self, context: &Context) -> Result<Router, MountError>;

	/// Routes under `/api/v1/<id>` that the gate lets through without a session or an API
	/// token, each one method and one exact path: `POST /webhooks/{app}` opens
	/// `POST /api/v1/<id>/webhooks/<app>` and nothing else, no other method and no path below
	/// it. The gate still holds them to its path and body rules, and to nothing else: a route
	/// there must check its own credential, such as a shared secret. None by default.
	fn open_routes(&self) -> &'static [OpenRoute] {
		&[]
	}

	/// The service's jobs, each with the service's id as its owner ([`Context::job`]). Called
	/// once, at boot. The runner runs them only while the service is on.
	///
	/// # Errors
	///
	/// As for [`routes`](Self::routes).
	fn jobs(&self, context: &Context) -> Result<Vec<Job>, MountError>;

	/// What the service has to say on the Home page, worked out now. It should end by
	/// `deadline`, which it hands to the calls it makes: the head stops waiting then, and shows
	/// the service as unavailable.
	fn summary<'a>(
		&'a self,
		context: &'a Context,
		deadline: Instant,
	) -> BoxFuture<'a, Result<Summary, SummaryError>>;
}

/// The apps a service needs and the ones it uses if they are there.
///
/// A need is one kind, or any one of a few: the healer needs a Sonarr or a Radarr. Every need has
/// to be met for the service to be on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Needs {
	required: Vec<Vec<Kind>>,
	optional: Vec<Kind>,
}

impl Needs {
	/// No needs: the service is on whatever is configured.
	#[must_use]
	pub fn new() -> Self {
		Self::default()
	}

	/// Needs an app of `kind`.
	#[must_use]
	pub fn app(self, kind: Kind) -> Self {
		self.one_of([kind])
	}

	/// Needs an app of at least one of `kinds`. The service gets the apps of all of them.
	#[must_use]
	pub fn one_of(mut self, kinds: impl IntoIterator<Item = Kind>) -> Self {
		let kinds: BTreeSet<Kind> = kinds.into_iter().collect();

		self.required.push(kinds.into_iter().collect());
		self
	}

	/// Uses the apps of `kinds` when they are configured, and works without them.
	#[must_use]
	pub fn uses(mut self, kinds: impl IntoIterator<Item = Kind>) -> Self {
		let kinds: BTreeSet<Kind> = self.optional.iter().copied().chain(kinds).collect();

		self.optional = kinds.into_iter().collect();
		self
	}

	/// The needs, each as the kinds of which one is enough.
	#[must_use]
	pub fn required(&self) -> &[Vec<Kind>] {
		&self.required
	}

	/// The kinds the service uses when they are there, without the ones it needs.
	#[must_use]
	pub fn optional(&self) -> Vec<Kind> {
		let needed: BTreeSet<Kind> = self.required.iter().flatten().copied().collect();

		self.optional
			.iter()
			.copied()
			.filter(|kind| !needed.contains(kind))
			.collect()
	}

	/// Every kind the service named: the apps it gets.
	#[must_use]
	pub fn kinds(&self) -> BTreeSet<Kind> {
		self.required
			.iter()
			.flatten()
			.chain(&self.optional)
			.copied()
			.collect()
	}

	/// Whether the service cannot work without an app of `kind` being among its choices.
	#[must_use]
	pub fn needs(&self, kind: Kind) -> bool {
		self.required.iter().flatten().any(|needed| *needed == kind)
	}

	/// The needs `configured` does not meet.
	#[must_use]
	pub fn unmet(&self, configured: &BTreeSet<Kind>) -> Vec<Vec<Kind>> {
		self.required
			.iter()
			.filter(|choices| !choices.iter().any(|kind| configured.contains(kind)))
			.cloned()
			.collect()
	}
}

/// One entry of the main navigation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "nav-entry.ts"))]
pub struct NavEntry {
	/// What the entry says.
	pub label: String,
	/// The page it leads to, under `/<id>/`.
	pub path: String,
	/// Where it stands among every service's entries: lower comes first, and the label settles
	/// a tie.
	pub order: i32,
}

impl NavEntry {
	/// An entry named `label` that leads to `path`.
	#[must_use]
	pub fn new(label: &str, path: &str, order: i32) -> Self {
		Self {
			label: label.to_owned(),
			path: path.to_owned(),
			order,
		}
	}
}

/// How a service is doing, in one word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "summary-status.ts"))]
pub enum SummaryStatus {
	/// Nothing for the reader to do.
	Ok,
	/// Something wants a look.
	Attention,
	/// The service cannot do its work.
	Failing,
}

/// One number of a summary: how many of something.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "fact.ts"))]
pub struct Fact {
	/// What is counted.
	pub label: String,
	/// How many.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub count: u64,
}

/// What a service says on the Home page: a status, a headline and a few counted facts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "summary.ts"))]
pub struct Summary {
	/// How the service is doing.
	pub status: SummaryStatus,
	/// One line for the card.
	pub headline: String,
	/// A few numbers under it.
	pub facts: Vec<Fact>,
}

impl Summary {
	/// A summary with no facts yet.
	#[must_use]
	pub fn new(status: SummaryStatus, headline: impl Into<String>) -> Self {
		Self {
			status,
			headline: headline.into(),
			facts: Vec::new(),
		}
	}

	/// This summary with one more fact.
	#[must_use]
	pub fn fact(mut self, label: &str, count: usize) -> Self {
		self.facts.push(Fact {
			label: label.to_owned(),
			count: u64::try_from(count).unwrap_or(u64::MAX),
		});
		self
	}
}

/// Why a summary could not be worked out, as a class the log can name: `"database"`, `"app"`.
/// The class goes to the log, never to the page; what the error said goes nowhere, as it can
/// quote an address or what an app answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SummaryError {
	class: &'static str,
}

impl SummaryError {
	/// A [`SummaryError`] of the class `class`: a word or two, the same for every error of its
	/// kind.
	#[must_use]
	pub const fn new(class: &'static str) -> Self {
		Self { class }
	}

	/// The class, for the log.
	#[must_use]
	pub const fn class(&self) -> &'static str {
		self.class
	}
}

impl fmt::Display for SummaryError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.class)
	}
}

impl std::error::Error for SummaryError {}

impl From<crate::db::DbError> for SummaryError {
	fn from(_: crate::db::DbError) -> Self {
		Self::new("database")
	}
}

/// Why a service could not be set up at boot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountError(pub String);

impl fmt::Display for MountError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(&self.0)
	}
}

impl std::error::Error for MountError {}

impl From<metrics::RegisterError> for MountError {
	fn from(error: metrics::RegisterError) -> Self {
		Self(error.to_string())
	}
}

/// Whether a service is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
	/// Every need is met and nothing disables it.
	On,
	/// It is off, and why.
	Off(Off),
}

impl State {
	/// Whether the service is on.
	#[must_use]
	pub const fn is_on(&self) -> bool {
		matches!(self, Self::On)
	}

	/// Why the service is off, when it is.
	#[must_use]
	pub const fn off(&self) -> Option<&Off> {
		match self {
			Self::On => None,
			Self::Off(off) => Some(off),
		}
	}
}

/// Why a service is off.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "off.ts"))]
pub enum Off {
	/// The configuration names it in `services.disabled`.
	Disabled,
	/// Apps it needs are not configured.
	MissingApps {
		/// The needs that are not met, each as the kinds of which one would do.
		missing: Vec<Vec<Kind>>,
	},
}

impl Off {
	/// Why, in a sentence that names the service by `title`.
	#[must_use]
	pub fn message(&self, title: &str) -> String {
		match self {
			Self::Disabled => {
				format!("{title} is off: the configuration disables it (services.disabled).")
			}
			Self::MissingApps { missing } => {
				let needs: Vec<String> = missing
					.iter()
					.map(|choices| {
						let names: Vec<&str> = choices.iter().map(|kind| kind.title()).collect();

						names.join(" or ")
					})
					.collect();

				format!(
					"{title} is off: no {} app is configured.",
					needs.join(", and no ")
				)
			}
		}
	}

	/// The query of the Apps page that says what is missing for `service`: `service=<id>`, then
	/// `disabled=1`, or one `missing=<kind>,<kind>` for each need that is not met.
	#[must_use]
	pub fn query(&self, service: &str) -> String {
		let mut query = url::form_urlencoded::Serializer::new(String::new());
		query.append_pair("service", service);

		match self {
			Self::Disabled => {
				query.append_pair("disabled", "1");
			}
			Self::MissingApps { missing } => {
				for choices in missing {
					let kinds: Vec<&str> = choices.iter().map(|kind| kind.as_str()).collect();

					query.append_pair("missing", &kinds.join(","));
				}
			}
		}

		query.finish()
	}
}

/// What went wrong with a request to a service's API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "service-error-code.ts"))]
pub enum ServiceErrorCode {
	/// The service is off (404).
	ServiceOff,
	/// The service's own code failed on this request (500).
	ServiceFailed,
	/// The service has no such route (404).
	NotFound,
}

/// The body of an error the head answers in a service's place, as JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "service-error.ts"))]
pub struct ServiceError {
	/// What went wrong.
	pub error: ServiceErrorCode,
	/// The service's id.
	pub service: String,
	/// A sentence a page can show as it is.
	pub message: String,
	/// Why the service is off, when that is what went wrong.
	pub off: Option<Off>,
}
