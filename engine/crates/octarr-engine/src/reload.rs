//! The configuration directory while the engine runs: read at boot, and again on SIGHUP and
//! whenever its files change.
//!
//! A version with a problem is turned down whole: it is logged once with every problem, counted,
//! and shown on the Apps page, and the running one stays. A good version rebuilds only the apps
//! that changed and turns each service on or off to match, without a restart.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use octarr_core::config::Env;
use octarr_core::config::files::{self, AppsConfig, FilesError};
use octarr_core::jobs::JobsHandle;
use octarr_core::log;
use octarr_core::metrics::{Counter, Gauge, RegisterError, Registry};
use octarr_core::service::Services;
use octarr_core::supervisor::Withheld;
use tokio::signal::unix::Signal;
use tokio::sync::OnceCell;
use tokio::time::MissedTickBehavior;

use crate::apps::{AppRegistry, Changes, HEALTH_JOB};

/// How often the directory's names, sizes and modification times are compared.
pub const POLL_EVERY: Duration = Duration::from_secs(3);

/// Where a reload came from, for the log.
#[derive(Debug, Clone, Copy)]
pub enum Reason {
	Boot,
	Hangup,
	Changed,
}

impl Reason {
	const fn says(self) -> &'static str {
		match self {
			Self::Boot => "at boot",
			Self::Hangup => "on SIGHUP",
			Self::Changed => "after a change in the config directory",
		}
	}
}

/// The series of the reloads.
struct ReloadMetrics {
	reloads: Counter<1>,
	info: Gauge<1>,
}

pub struct Reloader {
	dir: Option<PathBuf>,
	ids: Vec<&'static str>,
	services: Services,
	registry: Arc<AppRegistry>,
	withheld: Withheld,
	jobs: OnceCell<JobsHandle>,
	metrics: ReloadMetrics,
	/// The hash on the info series now, to take its series down when it changes.
	hash: Mutex<Option<String>>,
}

impl Reloader {
	/// # Errors
	///
	/// When the series cannot be registered.
	pub fn new(
		dir: Option<PathBuf>,
		services: Services,
		registry: Arc<AppRegistry>,
		withheld: Withheld,
		metrics: &Registry,
	) -> Result<Self, RegisterError> {
		Ok(Self {
			dir,
			ids: services.ids(),
			services,
			registry,
			withheld,
			jobs: OnceCell::new(),
			metrics: ReloadMetrics {
				reloads: metrics.counter(
					"octarr_config_reloads_total",
					"Reads of the config directory, by whether the version was applied or rejected",
					["outcome"],
				)?,
				info: metrics.gauge(
					"octarr_config_info",
					"The running app configuration, by its hash; the value is always 1",
					["hash"],
				)?,
			},
			hash: Mutex::new(None),
		})
	}

	/// Hands over the job runner, so a reload probes the apps it brought at once.
	pub fn attach_jobs(&self, jobs: JobsHandle) {
		let _ = self.jobs.set(jobs);
	}

	/// Reads the directory now, on a blocking thread: a slow disk holds up no request.
	async fn load(&self) -> Result<AppsConfig, FilesError> {
		let dir = self.dir.clone();
		let ids = self.ids.clone();

		tokio::task::spawn_blocking(move || {
			AppsConfig::load(dir.as_deref(), &Env::from_process(), &ids)
		})
		.await
		.unwrap_or_else(|error| {
			Err(FilesError {
				files: Vec::new(),
				problems: vec![files::Problem {
					file: None,
					message: format!("the read of the directory failed: {error}"),
				}],
			})
		})
	}

	/// Reads the directory and runs what it says, or keeps the running version if it has a
	/// problem.
	pub async fn reload(&self, reason: Reason) {
		let config = match self.load().await {
			Ok(config) => config,
			Err(error) => {
				self.rejected(
					reason,
					error.problems.iter().map(ToString::to_string).collect(),
				);
				return;
			}
		};

		if matches!(reason, Reason::Boot) || *self.registry.snapshot().config != config {
			let (hash, disabled, variables) = (
				config.hash().to_owned(),
				config.disabled.clone(),
				config.credential_variables(),
			);
			let described = describe(&config);

			match self.registry.apply(config) {
				Ok(changes) => {
					self.services.apply(&self.registry.apps(), &disabled);
					self.withhold(variables);
					self.label(hash);
					self.metrics.reloads.inc(["applied"]);
					self.probe();
					log::info(format_args!(
						"app configuration {described} applied {}{}",
						reason.says(),
						said(&changes)
					));
				}
				Err(problems) => self.rejected(reason, problems),
			}
		} else {
			// The same as the running version: whatever was turned down before is fixed
			self.registry.settle();
			log::info(format_args!(
				"app configuration {} unchanged {}",
				self.registry.snapshot().config.short_hash(),
				reason.says()
			));
		}
	}

	fn rejected(&self, reason: Reason, problems: Vec<String>) {
		let running = self.registry.snapshot().config;

		self.metrics.reloads.inc(["rejected"]);
		log::warn(format_args!(
			"app configuration rejected {}, the running one ({}) stays: {}",
			reason.says(),
			running.short_hash(),
			problems.join("; ")
		));
		self.registry.reject(problems);
	}

	/// The variables the web process is not given: every one a configuration of this run named,
	/// as one named earlier may still hold a key.
	fn withhold(&self, variables: BTreeSet<String>) {
		self.withheld
			.write()
			.unwrap_or_else(PoisonError::into_inner)
			.extend(variables);
	}

	fn label(&self, hash: String) {
		let mut current = self.hash.lock().unwrap_or_else(PoisonError::into_inner);

		if let Some(old) = current.as_deref() {
			self.metrics.info.remove([old]);
		}

		self.metrics.info.set([hash.as_str()], 1.0);
		*current = Some(hash);
	}

	fn probe(&self) {
		if let Some(jobs) = self.jobs.get() {
			let (owner, name) = HEALTH_JOB;
			// A probe already running does it as well
			let _ = jobs.trigger(owner, name);
		}
	}

	/// Reloads on every SIGHUP and every change of the directory's files, until dropped.
	pub async fn watch(self: Arc<Self>, mut hangup: Option<Signal>) {
		let fingerprint = |dir: Option<PathBuf>| async move {
			let dir = dir?;
			tokio::task::spawn_blocking(move || files::fingerprint(&dir))
				.await
				.ok()
				.flatten()
		};
		let mut seen = fingerprint(self.dir.clone()).await;
		let mut tick = tokio::time::interval(POLL_EVERY);
		tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
		tick.tick().await;

		loop {
			let reason = tokio::select! {
				Some(()) = async {
					match hangup.as_mut() {
						Some(signal) => signal.recv().await,
						None => std::future::pending().await,
					}
				} => Reason::Hangup,
				_ = tick.tick() => Reason::Changed,
			};
			let now = fingerprint(self.dir.clone()).await;

			if matches!(reason, Reason::Changed) && now == seen {
				continue;
			}

			seen = now;
			self.reload(reason).await;
		}
	}
}

/// The configuration in a few words, for the log: never a value that could be a secret.
fn describe(config: &AppsConfig) -> String {
	format!(
		"{} ({} app{}{})",
		config.short_hash(),
		config.apps.len(),
		if config.apps.len() == 1 { "" } else { "s" },
		if config.disabled.is_empty() {
			String::new()
		} else {
			format!(
				", disabled: {}",
				config
					.disabled
					.iter()
					.map(String::as_str)
					.collect::<Vec<_>>()
					.join(", ")
			)
		}
	)
}

fn said(changes: &Changes) -> String {
	if changes.is_empty() {
		return String::new();
	}

	let mut parts = Vec::new();

	for (what, names) in [
		("added", &changes.added),
		("changed", &changes.changed),
		("removed", &changes.removed),
	] {
		if !names.is_empty() {
			parts.push(format!("{what} {}", names.join(", ")));
		}
	}

	format!(": {}", parts.join("; "))
}
