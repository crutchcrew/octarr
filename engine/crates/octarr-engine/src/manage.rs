//! The Apps page's questions: the apps saved there, a try of one before it is saved, and a look
//! for apps where they usually are.
//!
//! The list is read under `/api/v1/core/apps/saved`. Everything that carries a credential or
//! makes octarr ask another machine is under `/internal/core/apps/` alone, which only the web
//! process reaches with the per-boot secret: no browser and no token posts a key to the engine.
//!
//! Every route is an admin's, signed in: a token is refused like a viewer. A credential comes in
//! with a save or a try and never goes out: no answer here holds a key, a password or a user
//! name, and none says more of a saved credential than whether there is one that opens. A saved
//! credential is used again only for the address it was saved with, so a change of address asks
//! for it anew.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::{get, post};
use octarr_core::apps::Kind;
use octarr_core::auth::{Principal, Role, Session};
use octarr_core::config::Secret;
use octarr_core::config::files::{self, App, Asks, Credential};
use octarr_core::config::vault::KeySource;
use octarr_core::log;
use octarr_core::service::json;
use octarr_tentacles::contract::ContractStatus;
use octarr_tentacles::http::ErrorClass;
use serde::{Deserialize, Serialize};

use crate::apps::AppRegistry;
use crate::discover::{self, Discoverer};
use crate::reload::{Reason, Reloader};
use crate::saved::{SaveError, Saved};

/// How long a try of an app may take.
const TRY_WITHIN: Duration = Duration::from_secs(8);

/// What the routes work with.
pub struct Manage {
	pub saved: Arc<Saved>,
	pub registry: Arc<AppRegistry>,
	pub reloader: Arc<Reloader>,
	pub discoverer: Discoverer,
}

/// `GET /api/v1/core/apps/saved`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-saved-apps.ts"))]
pub struct SavedAnswer {
	/// The apps saved on the Apps page, by name.
	pub apps: Vec<SavedView>,
	/// Every kind an app can be, with what its form asks for.
	pub kinds: Vec<KindView>,
	/// Where the key that seals the credentials comes from.
	pub key: KeyView,
}

/// One saved app. Its credential is never here: only whether it has one that opens.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-saved-apps.ts"))]
pub struct SavedView {
	pub name: String,
	/// The kind as it was saved: one this octarr knows, unless a newer one wrote the row.
	pub kind: String,
	/// The address as it was saved, with its path.
	pub url: String,
	pub credential: CredentialView,
	/// Why the app cannot run as it is saved, when it cannot.
	pub problem: Option<String>,
	/// When it was last saved, in Unix milliseconds.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub updated_at: i64,
}

/// What is known of a saved credential without showing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-saved-apps.ts"))]
pub enum CredentialView {
	/// The app is saved without one.
	None,
	/// It has one, sealed.
	Saved,
}

/// One kind of app, for the form that adds one.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-saved-apps.ts"))]
pub struct KindView {
	pub kind: Kind,
	/// The kind as a page writes it (`qBittorrent`).
	pub title: String,
	pub asks: AsksView,
	/// Where it listens unless it was moved.
	pub port: u16,
}

/// What a kind signs in with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-saved-apps.ts"))]
pub enum AsksView {
	Nothing,
	Key,
	OptionalKey,
	OptionalLogin,
	KeyOrLogin,
}

impl From<Asks> for AsksView {
	fn from(asks: Asks) -> Self {
		match asks {
			Asks::Nothing => Self::Nothing,
			Asks::Key => Self::Key,
			Asks::OptionalKey => Self::OptionalKey,
			Asks::OptionalLogin => Self::OptionalLogin,
			Asks::KeyOrLogin => Self::KeyOrLogin,
		}
	}
}

/// Where the sealing key comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-saved-apps.ts"))]
pub enum KeyView {
	/// `OCTARR_APPS_KEY`.
	Setting,
	/// A file octarr keeps in its data directory.
	File,
}

/// What a save and a removal answer.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-saved-apps.ts"))]
pub struct SaveAnswer {
	pub name: String,
	/// Whether the configuration with the change runs now. When not, `problems` say why, and
	/// the one that ran before still runs.
	pub applied: bool,
	pub problems: Vec<String>,
}

/// What a try of an app answers.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-saved-apps.ts"))]
pub struct TrialAnswer {
	/// Whether the app answered and took the credential.
	pub works: bool,
	/// How the request failed, when it did.
	#[cfg_attr(feature = "ts", ts(type = "string | null"))]
	pub error: Option<ErrorClass>,
	/// Whether the app differs from the one its client was written for.
	pub drift: bool,
}

/// What a look for apps answers.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-saved-apps.ts"))]
pub struct DiscoverAnswer {
	/// The apps that answered as themselves and are not configured yet.
	pub found: Vec<FoundView>,
	/// How many hosts were asked.
	pub hosts: usize,
}

/// An app found where its kind usually is.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-saved-apps.ts"))]
pub struct FoundView {
	pub kind: Kind,
	pub title: String,
	pub url: String,
}

/// An app as its form sends it. It has no debug print: `secret` is one.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AppForm {
	kind: String,
	name: String,
	url: String,
	#[serde(default)]
	username: String,
	#[serde(default)]
	secret: String,
	/// Keep the credential the app is saved with, when none is typed.
	#[serde(default)]
	keep: bool,
	/// The form changes the saved app of this name. Without it the save only adds, and a name
	/// that is taken is refused.
	#[serde(default)]
	replace: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Named {
	name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Look {
	#[serde(default)]
	host: Option<String>,
}

#[derive(Serialize)]
struct Refusal<'a> {
	code: &'a str,
	message: &'a str,
}

fn refuse(status: StatusCode, code: &str, message: &str) -> Response<Body> {
	json(status, &Refusal { code, message })
}

fn invalid(message: &str) -> Response<Body> {
	refuse(StatusCode::BAD_REQUEST, "invalid", message)
}

fn unreadable() -> Response<Body> {
	refuse(
		StatusCode::INTERNAL_SERVER_ERROR,
		"unavailable",
		"octarr could not read or write its saved apps. Its log says why.",
	)
}

/// The admin who asks, or the refusal for anyone else.
fn admin(principal: Principal) -> Result<Session, Response<Body>> {
	match principal {
		Principal::Session(session) if session.user.role.allows(Role::Admin) => Ok(session),
		_ => Err(refuse(
			StatusCode::FORBIDDEN,
			"admin_only",
			"Only an admin, signed in, can see or change the saved apps.",
		)),
	}
}

fn body<T: for<'de> Deserialize<'de>>(bytes: &Bytes) -> Result<T, Response<Body>> {
	serde_json::from_slice(bytes).map_err(|_| invalid("The request is not one this route takes."))
}

/// The app a form describes, checked. A form that types no credential and asks to keep the saved
/// one gets it, but only for the address it was saved with.
async fn described(manage: &Manage, form: AppForm) -> Result<App, Response<Body>> {
	let Some(kind) = Kind::parse(&form.kind) else {
		return Err(invalid("That is not a kind of app octarr knows."));
	};
	let url = form.url.trim();
	let credential = match (form.username.is_empty(), form.secret.is_empty()) {
		(true, false) => Credential::Key(Secret::new(form.secret)),
		(false, false) => Credential::Login {
			username: form.username,
			password: Secret::new(form.secret),
		},
		(false, true) => return Err(invalid("Enter the password that goes with the user name.")),
		(true, true) if !form.keep => Credential::None,
		(true, true) => {
			let row = manage
				.saved
				.row(&form.name)
				.await
				.map_err(|error| {
					log::warn(format_args!("[apps] cannot read a saved app: {error}"));
					unreadable()
				})?
				.filter(|row| row.kind == kind.as_str());

			match row {
				None => Credential::None,
				Some(row) if row.url != url.trim_end_matches('/') => {
					return Err(invalid(
						"Enter the credential again: a saved one is only ever sent to the address it was saved with.",
					));
				}
				Some(row) => manage.saved.credential(&row).await.map_err(|_| {
					invalid("The saved credential no longer opens. Enter it again.")
				})?,
			}
		}
	};

	files::saved(kind, &form.name, url, credential).map_err(|message| invalid(&message))
}

/// Reads the configuration again after a change, and says whether it runs. After a save
/// (`saved`) that means the saved app itself runs: a file may have taken its name since the save
/// was checked, and the saved one is then left out.
async fn applied(manage: &Manage, name: String, saved: bool) -> Response<Body> {
	manage.reloader.reload(Reason::Saved).await;

	let snapshot = manage.registry.snapshot();
	let mut problems = snapshot
		.rejected
		.map_or_else(Vec::new, |rejected| rejected.problems);
	let declared = snapshot
		.config
		.apps
		.iter()
		.find(|app| saved && app.name == name)
		.and_then(|app| app.file.as_deref());

	if let Some(file) = declared {
		problems.push(format!(
			"{file} declares an app named \"{name}\", and that one runs: the saved one is left out"
		));
	}

	json(
		StatusCode::OK,
		&SaveAnswer {
			name,
			applied: problems.is_empty(),
			problems,
		},
	)
}

async fn list(State(manage): State<Arc<Manage>>, principal: Principal) -> Response<Body> {
	if let Err(refusal) = admin(principal) {
		return refusal;
	}

	let opened = match manage.saved.opened().await {
		Ok(opened) => opened,
		Err(error) => {
			log::warn(format_args!("[apps] cannot read the saved apps: {error}"));
			return unreadable();
		}
	};

	// A saved app whose name a file declares is left out of the configuration: the page says so
	let declared: Vec<(String, String)> = manage.registry.view(|snapshot| {
		snapshot
			.config
			.apps
			.iter()
			.filter_map(|app| Some((app.name.clone(), app.file.clone()?)))
			.collect()
	});
	let clash = |name: &str| {
		declared
			.iter()
			.find(|(declared, _)| declared == name)
			.map(|(_, file)| format!("{file} declares an app of this name, and that one runs"))
	};

	json(
		StatusCode::OK,
		&SavedAnswer {
			apps: opened
				.into_iter()
				.map(|(row, app)| SavedView {
					credential: if row.credential.is_some() {
						CredentialView::Saved
					} else {
						CredentialView::None
					},
					problem: app.err().or_else(|| clash(&row.name)),
					name: row.name,
					kind: row.kind,
					url: row.url,
					updated_at: row.updated_at,
				})
				.collect(),
			kinds: Kind::ALL
				.into_iter()
				.map(|kind| KindView {
					kind,
					title: kind.title().to_owned(),
					asks: Asks::of(kind).into(),
					port: discover::usual_port(kind),
				})
				.collect(),
			key: match manage.saved.keys().source() {
				KeySource::Setting => KeyView::Setting,
				KeySource::File => KeyView::File,
			},
		},
	)
}

async fn save(
	State(manage): State<Arc<Manage>>,
	principal: Principal,
	bytes: Bytes,
) -> Response<Body> {
	let session = match admin(principal) {
		Ok(session) => session,
		Err(refusal) => return refusal,
	};
	let (app, replace) = match body::<AppForm>(&bytes) {
		Ok(form) => {
			let replace = form.replace;

			match described(&manage, form).await {
				Ok(app) => (app, replace),
				Err(refusal) => return refusal,
			}
		}
		Err(refusal) => return refusal,
	};
	// A file's app stands: the page cannot take its name, and a saved app of that name would be
	// left out of the configuration
	let in_file = manage.registry.view(|snapshot| {
		snapshot
			.config
			.apps
			.iter()
			.find(|other| other.name == app.name)
			.and_then(|other| other.file.clone())
	});

	if let Some(file) = in_file {
		return refuse(
			StatusCode::CONFLICT,
			"in_file",
			&format!(
				"An app named \"{}\" is declared in {file}. Pick another name, or change it there.",
				app.name
			),
		);
	}

	match manage
		.saved
		.put(&app, Some(session.user.id.to_string()), replace)
		.await
	{
		Ok(()) => {
			log::info(format_args!(
				"[apps] {} saved the app {} ({}) on the Apps page",
				session.user.username, app.name, app.kind
			));
			applied(&manage, app.name, true).await
		}
		Err(SaveError::Missing) => refuse(
			StatusCode::NOT_FOUND,
			"not_saved",
			&format!(
				"No app named \"{}\" is saved here any more. Add it again to keep it.",
				app.name
			),
		),
		Err(SaveError::Taken) => refuse(
			StatusCode::CONFLICT,
			"name_taken",
			&format!(
				"An app named \"{}\" is already saved here. Change that one from the list, or pick another name.",
				app.name
			),
		),
		Err(SaveError::Db(error)) => {
			log::warn(format_args!("[apps] cannot save an app: {error}"));
			unreadable()
		}
		Err(SaveError::Vault(error)) => {
			log::warn(format_args!("[apps] cannot seal a credential: {error}"));
			refuse(
				StatusCode::INTERNAL_SERVER_ERROR,
				"no_key",
				"octarr could not make or read the key it seals credentials with. Check that it can write to its data directory.",
			)
		}
	}
}

async fn remove(
	State(manage): State<Arc<Manage>>,
	principal: Principal,
	bytes: Bytes,
) -> Response<Body> {
	let session = match admin(principal) {
		Ok(session) => session,
		Err(refusal) => return refusal,
	};
	let named = match body::<Named>(&bytes) {
		Ok(named) => named,
		Err(refusal) => return refusal,
	};

	match manage.saved.remove(&named.name).await {
		Ok(true) => {
			log::info(format_args!(
				"[apps] {} removed the app {} on the Apps page",
				session.user.username, named.name
			));
			applied(&manage, named.name, false).await
		}
		Ok(false) => refuse(
			StatusCode::NOT_FOUND,
			"not_saved",
			"No app of that name is saved here. One declared in a file is removed there.",
		),
		Err(error) => {
			log::warn(format_args!("[apps] cannot remove a saved app: {error}"));
			unreadable()
		}
	}
}

async fn try_out(
	State(manage): State<Arc<Manage>>,
	principal: Principal,
	bytes: Bytes,
) -> Response<Body> {
	if let Err(refusal) = admin(principal) {
		return refusal;
	}

	let app = match body::<AppForm>(&bytes) {
		Ok(form) => match described(&manage, form).await {
			Ok(app) => app,
			Err(refusal) => return refusal,
		},
		Err(refusal) => return refusal,
	};

	match manage.registry.try_out(&app, TRY_WITHIN).await {
		Ok(health) => json(
			StatusCode::OK,
			&TrialAnswer {
				works: health.reachable && health.last_error.is_none(),
				error: health.last_error.map(|error| error.class),
				drift: matches!(health.contract, ContractStatus::Drift(_)),
			},
		),
		Err(_) => invalid("octarr cannot reach an app with this address and credential."),
	}
}

async fn look(
	State(manage): State<Arc<Manage>>,
	principal: Principal,
	bytes: Bytes,
) -> Response<Body> {
	if let Err(refusal) = admin(principal) {
		return refusal;
	}

	let host = match body::<Look>(&bytes) {
		Ok(look) => look
			.host
			.map(|host| host.trim().to_owned())
			.filter(|host| !host.is_empty()),
		Err(refusal) => return refusal,
	};

	if host.as_deref().is_some_and(|host| !discover::is_host(host)) {
		return invalid("Enter a host name or an IPv4 address, such as nas.local or 192.168.1.20.");
	}

	let configured: Vec<App> = manage
		.registry
		.view(|snapshot| snapshot.config.apps.clone());
	let hosts = discover::hosts(
		host.as_deref(),
		configured.iter().map(|app| app.url.as_str()),
	);
	let found = manage.discoverer.look(&hosts).await;

	json(
		StatusCode::OK,
		&DiscoverAnswer {
			found: found
				.into_iter()
				// What is configured already is not news
				.filter(|found| {
					!configured
						.iter()
						.any(|app| app.kind == found.kind && app.url == found.url)
				})
				.map(|found| FoundView {
					kind: found.kind,
					title: found.kind.title().to_owned(),
					url: found.url,
				})
				.collect(),
			hosts: hosts.len(),
		},
	)
}

/// The routes, to merge into what the engine answers itself.
pub fn routes(manage: Arc<Manage>) -> Router {
	Router::new()
		.route("/api/v1/core/apps/saved", get(list))
		.route("/internal/core/apps/saved", post(save))
		.route("/internal/core/apps/saved/remove", post(remove))
		.route("/internal/core/apps/saved/try", post(try_out))
		.route("/internal/core/apps/discover", post(look))
		.with_state(manage)
}

#[cfg(test)]
mod tests;
