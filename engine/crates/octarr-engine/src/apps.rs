//! The app registry: one tentacle per app the configuration describes, their health, and the
//! configuration they came from.
//!
//! A reload hands the registry a new configuration ([`AppRegistry::apply`]). An app whose kind,
//! address and credential are the same keeps its tentacle, with its caches, its breaker and its
//! health; any other is built anew, and one that is gone is dropped with its series.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use octarr_core::apps::{Apps, Kind};
use octarr_core::config::files::{App, AppsConfig, Credential};
use octarr_core::db::unix_ms;
use octarr_core::events::{self, Events};
use octarr_core::jobs::{Job, JobError};
use octarr_core::metrics::{Gauge, RegisterError, Registry};
use octarr_tentacles::contract::ContractStatus;
use octarr_tentacles::health::{Health, Tentacle};
use octarr_tentacles::http::{Connector, Error, Secret, Settings};
use octarr_tentacles::{
	Instant, bazarr, flaresolverr, gluetun, jellyfin, ntfy, prowlarr, qbittorrent, radarr, seerr,
	sonarr, transmission,
};
use tokio::task::JoinSet;

/// The owner and name of the job that probes every app.
pub const HEALTH_JOB: (&str, &str) = ("core", "apps-health");

/// How often every app is probed, beside right after a reload.
const PROBE_EVERY: Duration = Duration::from_mins(1);

/// How long one probe of all the apps may take.
const PROBE_DEADLINE: Duration = Duration::from_secs(10);

/// The secret the tentacles take, from the one the configuration read.
fn secret(value: &octarr_core::config::Secret) -> Secret {
	Secret::new(value.expose())
}

/// The key of an app that takes one. The configuration checked that it has one.
fn key(app: &App) -> Result<Secret, Error> {
	match &app.credential {
		Credential::Key(value) => Ok(secret(value)),
		Credential::None | Credential::Login { .. } => {
			Err(Error::Invalid("the app takes an API key"))
		}
	}
}

macro_rules! clients {
	($($kind:ident => $variant:ident($module:ident::$type:ident)),* $(,)?) => {
		/// One app's tentacle, of whichever kind it is.
		#[derive(Clone)]
		enum Client {
			$($variant(Arc<$module::$type>),)*
		}

		impl Client {
			fn new(connector: &Connector, app: &App, settings: Settings) -> Self {
				match app.kind {
					$(Kind::$kind => Self::$variant(Arc::new($module::$type::new(
						connector,
						&app.name,
						settings,
						$module::Options::default(),
					))),)*
				}
			}

			fn tentacle(&self) -> Arc<dyn Tentacle> {
				match self {
					$(Self::$variant(client) => Arc::clone(client) as Arc<dyn Tentacle>,)*
				}
			}

			fn add_to(&self, apps: Apps, name: &str) -> Apps {
				match self {
					$(Self::$variant(client) => apps.with(name, Arc::clone(client)),)*
				}
			}
		}
	};
}

clients! {
	Bazarr => Bazarr(bazarr::Bazarr),
	FlareSolverr => FlareSolverr(flaresolverr::FlareSolverr),
	Gluetun => Gluetun(gluetun::Gluetun),
	Jellyfin => Jellyfin(jellyfin::Jellyfin),
	Ntfy => Ntfy(ntfy::Ntfy),
	Prowlarr => Prowlarr(prowlarr::Prowlarr),
	QBittorrent => QBittorrent(qbittorrent::QBittorrent),
	Radarr => Radarr(radarr::Radarr),
	Seerr => Seerr(seerr::Seerr),
	Sonarr => Sonarr(sonarr::Sonarr),
	Transmission => Transmission(transmission::Transmission),
}

/// How the tentacle of `app` reaches it.
fn settings(app: &App) -> Result<Settings, Error> {
	let url = app.url.as_str();

	match app.kind {
		Kind::Bazarr => bazarr::Bazarr::settings(url, key(app)?),
		Kind::FlareSolverr => flaresolverr::FlareSolverr::settings(url),
		Kind::Gluetun => gluetun::Gluetun::settings(
			url,
			match &app.credential {
				Credential::Key(value) => gluetun::Auth::ApiKey(secret(value)),
				Credential::None | Credential::Login { .. } => gluetun::Auth::None,
			},
		),
		Kind::Jellyfin => jellyfin::Jellyfin::settings(url, key(app)?),
		Kind::Ntfy => ntfy::Ntfy::settings(
			url,
			match &app.credential {
				Credential::None => ntfy::Auth::None,
				Credential::Key(value) => ntfy::Auth::Token(secret(value)),
				Credential::Login { username, password } => ntfy::Auth::Basic {
					user: username.clone(),
					password: secret(password),
				},
			},
		),
		Kind::Prowlarr => prowlarr::Prowlarr::settings(url, key(app)?),
		Kind::QBittorrent => qbittorrent::QBittorrent::settings(url, key(app)?),
		Kind::Radarr => radarr::Radarr::settings(url, key(app)?),
		Kind::Seerr => seerr::Seerr::settings(url, key(app)?),
		Kind::Sonarr => sonarr::Sonarr::settings(url, key(app)?),
		Kind::Transmission => transmission::Transmission::settings(
			url,
			match &app.credential {
				Credential::Login { username, password } => {
					Some((username.as_str(), secret(password)))
				}
				Credential::None | Credential::Key(_) => None,
			},
		),
	}
}

/// One configured app, its tentacle, and what the last probe found.
#[derive(Clone)]
pub struct Entry {
	pub app: App,
	client: Client,
	/// The last probe's answer and when it came, in Unix milliseconds.
	pub checked: Option<(Health, i64)>,
}

impl Entry {
	/// Whether `app` is reached the way this entry's tentacle reaches it.
	fn reaches(&self, app: &App) -> bool {
		self.app.kind == app.kind
			&& self.app.url == app.url
			&& self.app.credential == app.credential
	}

	/// The health as the tentacle has it now, and when it was last probed.
	pub fn health(&self) -> (Health, Option<i64>) {
		let at = self.checked.as_ref().map(|(_, at)| *at);

		(self.client.tentacle().health(), at)
	}
}

/// The clients of `entries`, as the services get them.
fn clients(entries: &BTreeMap<String, Entry>) -> Apps {
	let secrets = credentials(entries);

	entries
		.iter()
		.fold(Apps::new(), |apps, (name, entry)| {
			entry.client.add_to(apps, name)
		})
		.with_secrets(secrets.iter().map(String::as_str))
}

/// Every credential `entries` hold, as written, a login's user name with its password.
fn credentials(entries: &BTreeMap<String, Entry>) -> Vec<String> {
	entries
		.values()
		.flat_map(|entry| match &entry.app.credential {
			Credential::None => Vec::new(),
			Credential::Key(secret) => vec![secret.expose().to_owned()],
			Credential::Login { username, password } => {
				vec![username.clone(), password.expose().to_owned()]
			}
		})
		.filter(|secret| !secret.is_empty())
		.collect()
}

/// A configuration the registry turned down, and why.
#[derive(Debug, Clone)]
pub struct Rejected {
	/// When, in Unix milliseconds.
	pub at: i64,
	/// Every problem, each with its file.
	pub problems: Vec<String>,
}

/// What the registry holds now.
#[derive(Clone)]
pub struct Snapshot {
	pub config: Arc<AppsConfig>,
	/// When the running configuration was loaded, in Unix milliseconds.
	pub loaded_at: i64,
	/// By name.
	pub entries: BTreeMap<String, Entry>,
	pub rejected: Option<Rejected>,
}

/// What [`AppRegistry::apply`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Changes {
	pub added: Vec<String>,
	pub changed: Vec<String>,
	pub removed: Vec<String>,
}

impl Changes {
	pub fn is_empty(&self) -> bool {
		self.added.is_empty() && self.changed.is_empty() && self.removed.is_empty()
	}
}

/// The series of the apps. The labels are the configured apps: a small set the operator chose.
#[derive(Clone)]
struct AppMetrics {
	up: Gauge<2>,
	drift: Gauge<2>,
}

pub struct AppRegistry {
	connector: Connector,
	state: RwLock<Snapshot>,
	metrics: AppMetrics,
	/// Where the pages hear that the apps changed ([`events::APPS`]), when anyone listens.
	events: Option<Events>,
	/// The kinds the health job never probes: the service that uses them probes them, only while
	/// a page needs them and within what they may be asked.
	on_demand: BTreeSet<Kind>,
}

impl AppRegistry {
	/// An empty registry.
	///
	/// # Errors
	///
	/// When the series cannot be registered, or the HTTP client cannot be built.
	pub fn new(registry: &Registry) -> Result<Self, String> {
		let register = |error: RegisterError| error.to_string();

		Ok(Self {
			connector: Connector::new()
				.map_err(|error| format!("cannot build the apps' HTTP client: {error}"))?,
			state: RwLock::new(Snapshot {
				config: Arc::new(AppsConfig::empty()),
				loaded_at: unix_ms(),
				entries: BTreeMap::new(),
				rejected: None,
			}),
			metrics: AppMetrics {
				up: registry
					.gauge(
						"octarr_app_up",
						"Whether the app answered the last request (1) or not (0)",
						["app", "kind"],
					)
					.map_err(register)?,
				drift: registry
					.gauge(
						"octarr_app_contract_drift",
						"Whether the app differs from what its tentacle was written for (1) or not (0)",
						["app", "kind"],
					)
					.map_err(register)?,
			},
			events: None,
			on_demand: BTreeSet::new(),
		})
	}

	/// The same registry, leaving apps of `kinds` to the service that probes them on demand: the
	/// health job sends them nothing, and their health is what their tentacles last heard.
	#[must_use]
	pub fn probed_on_demand(self, kinds: impl IntoIterator<Item = Kind>) -> Self {
		Self {
			on_demand: kinds.into_iter().collect(),
			..self
		}
	}

	/// Whether apps of `kind` are probed only on demand, by the service that uses them.
	pub fn is_on_demand(&self, kind: Kind) -> bool {
		self.on_demand.contains(&kind)
	}

	/// The same registry, telling `events` whenever what it holds changes.
	#[must_use]
	pub fn telling(self, events: Events) -> Self {
		Self {
			events: Some(events),
			..self
		}
	}

	/// Says the apps changed, after the lock is let go.
	fn changed(&self) {
		if let Some(events) = &self.events {
			events.publish([events::APPS]);
		}
	}

	/// What the registry holds now.
	pub fn snapshot(&self) -> Snapshot {
		self.state
			.read()
			.unwrap_or_else(PoisonError::into_inner)
			.clone()
	}

	/// The clients, as the services were handed them last.
	#[cfg(test)]
	pub fn apps(&self) -> Apps {
		self.view(|snapshot| clients(&snapshot.entries))
	}

	/// The tentacle of the first ntfy app by name, if one is configured: where notifications go.
	pub fn ntfy(&self) -> Option<Arc<ntfy::Ntfy>> {
		self.view(|snapshot| {
			snapshot
				.entries
				.values()
				.find_map(|entry| match &entry.client {
					Client::Ntfy(client) => Some(Arc::clone(client)),
					_ => None,
				})
		})
	}

	/// Every credential the configured apps hold, as written, a login's user name with its
	/// password: what no notification may show.
	pub fn secrets(&self) -> Vec<String> {
		self.view(|snapshot| credentials(&snapshot.entries))
	}

	/// What the registry holds now, read while nothing can change it: `read` may look at the
	/// services too, which a reload changes under the same lock.
	pub fn view<T>(&self, read: impl FnOnce(&Snapshot) -> T) -> T {
		read(&self.state.read().unwrap_or_else(PoisonError::into_inner))
	}

	/// Runs `config` from now on: keeps the tentacle of every app that is reached as before,
	/// builds the others and drops the ones that are gone. `publish` hands the new clients on
	/// to the services.
	///
	/// All of it happens under the registry's lock, `publish` included: a reader never sees the
	/// apps of one version with the services of another, and a probe that ends meanwhile cannot
	/// put back the series of an app this removes.
	///
	/// # Errors
	///
	/// When a tentacle cannot be built from what the configuration says. Nothing changes then.
	pub fn apply(
		&self,
		config: AppsConfig,
		publish: impl FnOnce(&Apps),
	) -> Result<Changes, Vec<String>> {
		let mut state = self.state.write().unwrap_or_else(PoisonError::into_inner);
		let mut entries = BTreeMap::new();
		let mut changes = Changes::default();
		let mut problems = Vec::new();

		for app in &config.apps {
			let kept = state
				.entries
				.get(&app.name)
				.filter(|entry| entry.reaches(app));

			if let Some(entry) = kept {
				entries.insert(
					app.name.clone(),
					Entry {
						app: app.clone(),
						..entry.clone()
					},
				);
				continue;
			}

			match settings(app) {
				Ok(settings) => {
					if state.entries.contains_key(&app.name) {
						changes.changed.push(app.name.clone());
					} else {
						changes.added.push(app.name.clone());
					}

					entries.insert(
						app.name.clone(),
						Entry {
							app: app.clone(),
							client: Client::new(&self.connector, app, settings),
							checked: None,
						},
					);
				}
				// The problem names the app, never what the error holds about its address
				Err(_) => problems.push(format!(
					"{}: app \"{}\": its client cannot be set up with this url and credential",
					app.declared_in(),
					app.name
				)),
			}
		}

		if !problems.is_empty() {
			return Err(problems);
		}

		for (name, entry) in &state.entries {
			let kind = entry.app.kind.as_str();
			let gone = entries
				.get(name)
				.is_none_or(|now| now.app.kind != entry.app.kind);

			if gone {
				self.metrics.up.remove([name.as_str(), kind]);
				self.metrics.drift.remove([name.as_str(), kind]);
			}

			if !entries.contains_key(name) {
				changes.removed.push(name.clone());
			}
		}

		for (name, entry) in &entries {
			let labels = [name.as_str(), entry.app.kind.as_str()];
			let health = entry.client.tentacle().health();

			self.metrics
				.up
				.set(labels, f64::from(u8::from(health.reachable)));
			self.metrics.drift.set(
				labels,
				f64::from(u8::from(matches!(
					health.contract,
					ContractStatus::Drift(_)
				))),
			);
		}

		publish(&clients(&entries));
		state.config = Arc::new(config);
		state.loaded_at = unix_ms();
		state.entries = entries;
		state.rejected = None;
		drop(state);
		self.changed();

		Ok(changes)
	}

	/// Asks `app` for its version once, with a tentacle made for the question and dropped after
	/// it: what the Apps page tries before it saves an app. Nothing the registry holds changes.
	///
	/// # Errors
	///
	/// When no tentacle can be built from the address and the credential.
	pub async fn try_out(&self, app: &App, within: Duration) -> Result<Health, Error> {
		let client = Client::new(&self.connector, app, settings(app)?);

		Ok(client.tentacle().probe(Instant::now() + within).await)
	}

	/// Notes a configuration that was turned down; the running one stays.
	pub fn reject(&self, problems: Vec<String>) {
		self.state
			.write()
			.unwrap_or_else(PoisonError::into_inner)
			.rejected = Some(Rejected {
			at: unix_ms(),
			problems,
		});
		self.changed();
	}

	/// Forgets a configuration that was turned down: the files are back to the running one.
	pub fn settle(&self) {
		let was = self
			.state
			.write()
			.unwrap_or_else(PoisonError::into_inner)
			.rejected
			.take();

		if was.is_some() {
			self.changed();
		}
	}

	/// Probes every app at once, each by `deadline`, and keeps what they said. An app probed on
	/// demand is left out: it hears nothing from the job.
	pub async fn probe(&self, deadline: Instant) {
		let mut probes = JoinSet::new();
		let snapshot = self.snapshot();

		self.recall(&snapshot);

		for (name, entry) in snapshot.entries {
			if self.is_on_demand(entry.app.kind) {
				continue;
			}

			let tentacle = entry.client.tentacle();

			probes.spawn(async move {
				let health = tentacle.probe(deadline).await;

				(name, entry.app.kind, tentacle, health)
			});
		}

		while let Some(probed) = probes.join_next().await {
			let Ok((name, kind, tentacle, health)) = probed else {
				continue;
			};
			let mut state = self.state.write().unwrap_or_else(PoisonError::into_inner);

			// An app a reload replaced meanwhile keeps the health of its own tentacle
			let Some(entry) = state
				.entries
				.get_mut(&name)
				.filter(|entry| Arc::ptr_eq(&entry.client.tentacle(), &tentacle))
			else {
				continue;
			};

			self.gauge(&name, kind, &health);
			entry.checked = Some((health, unix_ms()));
		}

		// Once for the round: what each app said, and when, is on the pages
		self.changed();
	}

	/// Sets the gauges of each app in `snapshot` probed on demand from what its service's probes
	/// and reads last found, from memory: no request. Under the lock, and only for the tentacle
	/// the app still has: one a reload removed or replaced since `snapshot` neither comes back
	/// in the metrics nor lays its health over its successor's.
	fn recall(&self, snapshot: &Snapshot) {
		let state = self.state.read().unwrap_or_else(PoisonError::into_inner);

		for (name, entry) in &snapshot.entries {
			if !self.is_on_demand(entry.app.kind) {
				continue;
			}

			let tentacle = entry.client.tentacle();
			let current = state
				.entries
				.get(name)
				.is_some_and(|now| Arc::ptr_eq(&now.client.tentacle(), &tentacle));

			if current {
				self.gauge(name, entry.app.kind, &tentacle.health());
			}
		}
	}

	/// Sets `octarr_app_up` and `octarr_app_contract_drift` of the app `name` from `health`.
	fn gauge(&self, name: &str, kind: Kind, health: &Health) {
		let labels = [name, kind.as_str()];

		self.metrics
			.up
			.set(labels, f64::from(u8::from(health.reachable)));
		self.metrics.drift.set(
			labels,
			f64::from(u8::from(matches!(
				health.contract,
				ContractStatus::Drift(_)
			))),
		);
	}

	/// The job that probes every app each minute, and reads the health of an app probed on demand
	/// from memory.
	pub fn job(registry: &Arc<Self>) -> Job {
		let registry = Arc::clone(registry);
		let (owner, name) = HEALTH_JOB;

		Job::new(owner, name, PROBE_EVERY, move |_| {
			let registry = Arc::clone(&registry);

			async move {
				registry.probe(Instant::now() + PROBE_DEADLINE).await;
				Ok::<_, JobError>(())
			}
		})
	}
}

#[cfg(test)]
mod tests;
