//! The head's own API, under `/api/v1/core/`, behind the gate: the apps and their health, the
//! services and the navigation, what Home shows, and the configuration that runs.
//!
//! The answers are typed: `bun run types` turns these structs into the TypeScript the pages
//! read them with. Nothing here holds a credential, the name of a user an app signs in as, or a
//! value from the environment: only the names of the variables credentials come from would be
//! secret-free, and even those stay on the engine's side.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::get;
use octarr_core::apps::Kind;
use octarr_core::config::files::{self, Credential};
use octarr_core::db::unix_ms;
use octarr_core::service::{
	APPS_PAGE, NavEntry, Off, ServiceInfo, Services, State as ServiceState, SummaryOutcome, json,
};
use octarr_tentacles::Instant;
use octarr_tentacles::contract::ContractStatus;
use octarr_tentacles::health::Health;
use octarr_tentacles::http::ErrorClass;
use serde::Serialize;

use crate::apps::{AppRegistry, Entry, Snapshot};

/// How long Home waits for the services' summaries.
const SUMMARY_DEADLINE: Duration = Duration::from_secs(3);

/// What the routes read.
pub struct Core {
	pub registry: Arc<AppRegistry>,
	pub services: Services,
}

/// `GET /api/v1/core/apps`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-apps.ts"))]
pub struct AppsAnswer {
	/// Every configured app, by name.
	pub apps: Vec<AppView>,
	/// What a service needs that no app is configured for, with the lines that would add one.
	pub missing: Vec<MissingNeed>,
}

/// One configured app.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-apps.ts"))]
pub struct AppView {
	pub name: String,
	pub kind: Kind,
	/// The kind as a page writes it (`qBittorrent`).
	pub title: String,
	/// Where the app is: its scheme, host and port, and nothing else.
	pub url: String,
	/// The file of the config directory that declares it. None for an app saved on the Apps
	/// page, which that page can change.
	pub file: Option<String>,
	/// The services that need it or use it, by title.
	pub used_by: Vec<String>,
	pub health: HealthView,
}

/// What the last look at an app found.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-apps.ts"))]
pub struct HealthView {
	/// Whether the app answered the last request that was sent to it.
	pub reachable: bool,
	/// The version it reports, once read.
	pub version: Option<String>,
	pub contract: ContractView,
	/// How the app differs from what its client was written for.
	pub drift: Vec<DriftView>,
	/// The class of the last failure (`timeout`, `auth`, …).
	#[cfg_attr(feature = "ts", ts(type = "string | null"))]
	pub last_error: Option<ErrorClass>,
	/// When it happened, in Unix milliseconds.
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub last_error_at: Option<i64>,
	/// When the app was last probed, in Unix milliseconds, or for an app asked on demand when it
	/// last answered or failed. `null` until then.
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub checked_at: Option<i64>,
	/// Whether octarr asks the app anything only while a page needs it.
	pub on_demand: bool,
	/// Whether nothing asked it anything yet, because nothing needed it: an app asked on demand,
	/// before its first answer or failure.
	pub idle: bool,
}

/// Whether the app is the one its client was written for.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-apps.ts"))]
pub enum ContractView {
	Unknown,
	Ok,
	Drift,
}

/// One difference between the app and its client.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-apps.ts"))]
pub struct DriftView {
	pub what: String,
	pub expected: String,
	pub found: String,
}

/// A service's need that no configured app meets.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-apps.ts"))]
pub struct MissingNeed {
	/// The service's id.
	pub service: String,
	/// Its title.
	pub title: String,
	/// The kinds, any one of which would do.
	pub kinds: Vec<Kind>,
	/// For each kind, what a file of the config directory needs to add it.
	pub snippets: Vec<String>,
}

/// `GET /api/v1/core/services`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-services.ts"))]
pub struct ServicesAnswer {
	pub services: Vec<ServiceView>,
	/// The entries of the services that are on, in order.
	pub navigation: Vec<NavEntry>,
}

/// One service.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-services.ts"))]
pub struct ServiceView {
	pub id: String,
	pub title: String,
	pub on: bool,
	/// Why it is off.
	pub off: Option<Off>,
	/// Why it is off, in a sentence.
	pub message: Option<String>,
	/// Where its page is.
	pub path: String,
	/// What it needs: each entry is kinds of which one is enough.
	pub needs: Vec<Vec<Kind>>,
	/// What it uses when it is there.
	pub uses: Vec<Kind>,
}

/// `GET /api/v1/core/home`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-home.ts"))]
pub struct HomeAnswer {
	pub services: Vec<HomeService>,
	pub apps: AppsRollup,
}

/// One service's card on Home.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-home.ts"))]
pub struct HomeService {
	pub id: String,
	pub title: String,
	/// Its page while it is on; the Apps page, with what is missing, while it is off.
	pub link: String,
	pub outcome: SummaryOutcome,
}

/// The apps' health in a few numbers.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-home.ts"))]
pub struct AppsRollup {
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub total: usize,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub reachable: usize,
	/// The names of the apps that did not answer.
	pub unreachable: Vec<String>,
	/// The names of the apps asked only while a page needs them, and not asked yet: neither
	/// answering nor failing.
	pub idle: Vec<String>,
	/// The names of the apps that differ from what their clients were written for.
	pub drifting: Vec<String>,
}

/// `GET /api/v1/core/config`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-config.ts"))]
pub struct ConfigAnswer {
	/// `OCTARR_CONFIG_DIR`, when it is set.
	pub dir: Option<String>,
	/// Whether the directory exists.
	pub found: bool,
	/// The SHA-256 of the running configuration without its secrets.
	pub hash: String,
	/// Its first twelve digits.
	pub short_hash: String,
	/// The files read, in order.
	pub files: Vec<String>,
	/// When the running configuration was loaded, in Unix milliseconds.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub loaded_at: i64,
	/// The last version that was turned down since, if any.
	pub rejected: Option<RejectedView>,
	/// What a file needs to declare one app: an example to start from.
	pub example: String,
}

/// A version of the configuration that was turned down.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-config.ts"))]
pub struct RejectedView {
	/// When, in Unix milliseconds.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub at: i64,
	/// Every problem, each with its file.
	pub problems: Vec<String>,
}

/// The longest text of an app's a page shows, in characters.
const SHOWN: usize = 120;

/// Where an app is, as the API shows it: the scheme, the host and the port. A path under which
/// the app is served is part of its settings, not something to show beside its name.
fn origin(address: &str) -> String {
	url::Url::parse(address)
		.ok()
		.and_then(|url| {
			let host = url.host_str()?.to_owned();

			Some(match url.port() {
				Some(port) => format!("{}://{host}:{port}", url.scheme()),
				None => format!("{}://{host}", url.scheme()),
			})
		})
		.unwrap_or_default()
}

/// A version as an app reported it, when it reads like one: letters, digits and `.-+_`, up to
/// 64 of them. Anything else an app sends there is not shown.
fn version(reported: &str) -> Option<String> {
	let plausible = !reported.is_empty()
		&& reported.len() <= 64
		&& reported
			.bytes()
			.all(|byte| byte.is_ascii_alphanumeric() || b".-+_".contains(&byte));

	plausible.then(|| reported.to_owned())
}

/// Whether `text`, which an app sent, may hold what octarr signs in to that app with: its key, or
/// the user name or the password of its login. What an app says of itself goes to everyone who
/// may read the apps, and an address that leads to something which sends a request back, as a
/// proxy's error page does, would send the credential there with it: such a text is not passed on.
///
/// Unicode can write what reads the same on a page in more ways than can be listed: characters
/// of no width, letters that show nothing, marks that stand for others. So nothing outside ASCII
/// is passed on from an app octarr signs in to. What is ASCII is compared with the credential as
/// a reader would see the two, see [`bare`], both whole and as [`shown`] cuts it, whose mark
/// could otherwise end a credential that ends so. This stops what reads as the credential on a
/// page. It cannot stop an app that sets out to send its own key in another form, which no
/// filter can.
fn tells(credential: &Credential, text: &str) -> bool {
	let parts = match credential {
		Credential::None => return false,
		Credential::Key(key) => [key.expose(), ""],
		Credential::Login { username, password } => [username.as_str(), password.expose()],
	};
	let seen = [bare(text), bare(&shown(text))];

	!text.is_ascii()
		|| parts
			.into_iter()
			.map(bare)
			.any(|part| !part.is_empty() && seen.iter().any(|seen| seen.contains(&part)))
}

/// What a reader makes out of a text: its characters without control characters and spaces, the
/// ASCII letters in lower case, so that nothing put between the characters of a credential keeps
/// it from being found. The three characters Unicode holds to be the same as an ASCII one stand
/// as that one: a credential saved with one of them reads on a page as the text without it does.
/// Every other character outside ASCII stays as it is, and a credential that has one is not to
/// be found in an ASCII text.
fn bare(text: &str) -> String {
	text.chars()
		.filter(|character| !character.is_control() && !character.is_whitespace())
		.map(|character| match character {
			// The Greek question mark, the Greek varia and the Kelvin sign
			'\u{37e}' => ';',
			'\u{1fef}' => '`',
			'\u{212a}' => 'k',
			other => other.to_ascii_lowercase(),
		})
		.collect()
}

/// Text an app sent, as a page may show it: without control characters, and at most [`SHOWN`]
/// characters, the last of them `…` when it was cut.
fn shown(text: &str) -> String {
	// One more than is shown says whether it was cut, without reading the rest of a long text
	let mut kept: Vec<char> = text
		.chars()
		.filter(|character| !character.is_control())
		.take(SHOWN + 1)
		.collect();

	if kept.len() > SHOWN {
		kept.truncate(SHOWN - 1);
		kept.push('…');
	}

	kept.into_iter().collect()
}

/// A time on the tentacles' clock as a wall-clock time.
fn wall(at: Instant, now: Instant, now_ms: i64) -> i64 {
	let ago = i64::try_from(now.saturating_duration_since(at).as_millis()).unwrap_or(i64::MAX);

	now_ms.saturating_sub(ago)
}

/// Whether an app asked on demand has not been asked anything yet.
fn idle(on_demand: bool, health: &Health) -> bool {
	on_demand && !health.reachable && health.last_error.is_none()
}

fn health(entry: &Entry, on_demand: bool, now: Instant, now_ms: i64) -> HealthView {
	let (health, checked_at) = entry.health();
	// The job never probes an app asked on demand: it was checked when it last answered or failed
	let checked_at = if on_demand {
		health
			.last_success
			.into_iter()
			.chain(health.last_error.map(|error| error.at))
			.max()
			.map(|at| wall(at, now, now_ms))
	} else {
		checked_at
	};
	let idle = idle(on_demand, &health);
	let credential = &entry.app.credential;
	let said = |text: &str| {
		if tells(credential, text) {
			"(not shown)".to_owned()
		} else {
			shown(text)
		}
	};
	let (contract, drift) = match health.contract {
		ContractStatus::Unknown => (ContractView::Unknown, Vec::new()),
		ContractStatus::Ok => (ContractView::Ok, Vec::new()),
		ContractStatus::Drift(drift) => (
			ContractView::Drift,
			drift
				.into_iter()
				.map(|drift| DriftView {
					what: said(&drift.what),
					expected: said(&drift.expected),
					found: said(&drift.found),
				})
				.collect(),
		),
	};

	HealthView {
		reachable: health.reachable,
		version: health
			.version
			.as_deref()
			.filter(|reported| !tells(credential, reported))
			.and_then(version),
		contract,
		drift,
		last_error: health.last_error.map(|error| error.class),
		last_error_at: health.last_error.map(|error| wall(error.at, now, now_ms)),
		checked_at,
		on_demand,
		idle,
	}
}

fn page(info: &ServiceInfo) -> String {
	info.navigation
		.first()
		.map_or_else(|| format!("/{}/", info.id), |entry| entry.path.clone())
}

fn apps(core: &Core) -> AppsAnswer {
	core.registry
		.view(|snapshot| apps_of(&core.registry, snapshot, &core.services.info()))
}

fn apps_of(registry: &AppRegistry, snapshot: &Snapshot, services: &[ServiceInfo]) -> AppsAnswer {
	let (now, now_ms) = (Instant::now(), unix_ms());
	let configured = snapshot
		.entries
		.values()
		.map(|entry| entry.app.kind)
		.collect();

	AppsAnswer {
		apps: snapshot
			.entries
			.values()
			.map(|entry| AppView {
				name: entry.app.name.clone(),
				kind: entry.app.kind,
				title: entry.app.kind.title().to_owned(),
				url: origin(&entry.app.url),
				file: entry.app.file.clone(),
				used_by: services
					.iter()
					.filter(|info| info.needs.kinds().contains(&entry.app.kind))
					.map(|info| info.title.to_owned())
					.collect(),
				health: health(entry, registry.is_on_demand(entry.app.kind), now, now_ms),
			})
			.collect(),
		missing: services
			.iter()
			.flat_map(|info| {
				info.needs
					.unmet(&configured)
					.into_iter()
					.map(|kinds| MissingNeed {
						service: info.id.to_owned(),
						title: info.title.to_owned(),
						snippets: kinds.iter().map(|kind| files::snippet(*kind)).collect(),
						kinds,
					})
			})
			.collect(),
	}
}

fn services(core: &Core) -> ServicesAnswer {
	// Under the registry's lock, which a reload holds while it changes the services
	let (info, navigation) = core
		.registry
		.view(|_| (core.services.info(), core.services.navigation()));

	ServicesAnswer {
		services: info
			.into_iter()
			.map(|info| {
				let (on, off) = match &info.state {
					ServiceState::On => (true, None),
					ServiceState::Off(off) => (false, Some(off.clone())),
				};

				ServiceView {
					id: info.id.to_owned(),
					title: info.title.to_owned(),
					on,
					message: off.as_ref().map(|off| off.message(info.title)),
					off,
					path: page(&info),
					needs: info.needs.required().to_vec(),
					uses: info.needs.optional(),
				}
			})
			.collect(),
		navigation,
	}
}

async fn home(core: &Core) -> HomeAnswer {
	let summaries = core
		.services
		.summaries(Instant::now() + SUMMARY_DEADLINE)
		.await;
	let (info, snapshot) = core
		.registry
		.view(|snapshot| (core.services.info(), snapshot.clone()));
	let mut rollup = AppsRollup {
		total: snapshot.entries.len(),
		reachable: 0,
		unreachable: Vec::new(),
		idle: Vec::new(),
		drifting: Vec::new(),
	};

	for (name, entry) in &snapshot.entries {
		let (health, _) = entry.health();

		if health.reachable {
			rollup.reachable += 1;
		} else if idle(core.registry.is_on_demand(entry.app.kind), &health) {
			rollup.idle.push(name.clone());
		} else {
			rollup.unreachable.push(name.clone());
		}

		if matches!(health.contract, ContractStatus::Drift(_)) {
			rollup.drifting.push(name.clone());
		}
	}

	HomeAnswer {
		services: summaries
			.into_iter()
			.map(|summary| {
				let link = match &summary.outcome {
					SummaryOutcome::Off { off, .. } => {
						format!("{APPS_PAGE}?{}", off.query(summary.id))
					}
					SummaryOutcome::On { .. } | SummaryOutcome::Unavailable { .. } => info
						.iter()
						.find(|info| info.id == summary.id)
						.map_or_else(|| format!("/{}/", summary.id), page),
				};

				HomeService {
					id: summary.id.to_owned(),
					title: summary.title.to_owned(),
					link,
					outcome: summary.outcome,
				}
			})
			.collect(),
		apps: rollup,
	}
}

fn config(core: &Core) -> ConfigAnswer {
	let snapshot = core.registry.snapshot();
	let config = &snapshot.config;

	ConfigAnswer {
		dir: config.dir.as_ref().map(|dir| dir.display().to_string()),
		found: config.found,
		hash: config.hash().to_owned(),
		short_hash: config.short_hash().to_owned(),
		files: config.files.clone(),
		loaded_at: snapshot.loaded_at,
		rejected: snapshot.rejected.map(|rejected| RejectedView {
			at: rejected.at,
			problems: rejected.problems,
		}),
		example: files::snippet(Kind::Sonarr),
	}
}

/// The routes, to merge into what the engine answers itself.
pub fn routes(core: Arc<Core>) -> Router {
	Router::new()
		.route(
			"/api/v1/core/apps",
			get(|State(core): State<Arc<Core>>| async move { json(StatusCode::OK, &apps(&core)) }),
		)
		.route(
			"/api/v1/core/services",
			get(
				|State(core): State<Arc<Core>>| async move { json(StatusCode::OK, &services(&core)) },
			),
		)
		.route(
			"/api/v1/core/home",
			get(|State(core): State<Arc<Core>>| async move {
				let answer: Response = json(StatusCode::OK, &home(&core).await);
				answer
			}),
		)
		.route(
			"/api/v1/core/config",
			get(
				|State(core): State<Arc<Core>>| async move { json(StatusCode::OK, &config(&core)) },
			),
		)
		.with_state(core)
}

#[cfg(test)]
mod tests;
