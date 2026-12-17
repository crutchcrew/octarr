//! The apps saved on the Apps page: their rows in the database, and what each holds, opened.
//!
//! A row keeps the app's name, kind and address as written, and its credential sealed
//! ([`octarr_core::config::vault`]) for exactly that name, kind and address. So a row opens only
//! as the app it was saved as: an address changed in the database by hand leaves a credential
//! that no longer opens, rather than one sent somewhere new.

use octarr_core::apps::Kind;
use octarr_core::config::Secret;
use octarr_core::config::files::{self, App, Credential, Problem};
use octarr_core::config::vault::{Keys, Vault, VaultError};
use octarr_core::db::rusqlite::OptionalExtension as _;
use octarr_core::db::{Database, DbError, unix_ms};
use serde::{Deserialize, Serialize};

/// One saved app, as the database has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
	pub name: String,
	pub kind: String,
	pub url: String,
	/// The credential, sealed. None: the app is saved with no credential.
	pub credential: Option<String>,
	/// When it was last saved, in Unix milliseconds.
	pub updated_at: i64,
}

/// What a sealed credential holds. It is never printed.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Held {
	Key(String),
	Login { username: String, password: String },
}

/// Why a saved app could not be written.
#[derive(Debug)]
pub enum SaveError {
	Db(DbError),
	Vault(VaultError),
	/// An app of this name is saved already, and the save was not a change to it.
	Taken,
	/// The save was a change to an app that is not saved any more.
	Missing,
}

impl From<DbError> for SaveError {
	fn from(error: DbError) -> Self {
		Self::Db(error)
	}
}

impl From<VaultError> for SaveError {
	fn from(error: VaultError) -> Self {
		Self::Vault(error)
	}
}

/// What a credential is sealed for: the app it belongs to and where that app is.
fn about(name: &str, kind: &str, url: &str) -> String {
	format!("saved app\n{name}\n{kind}\n{url}")
}

/// The saved apps, and the key their credentials are sealed with.
#[derive(Debug, Clone)]
pub struct Saved {
	db: Database,
	keys: Keys,
}

impl Saved {
	pub const fn new(db: Database, keys: Keys) -> Self {
		Self { db, keys }
	}

	/// Where the key comes from.
	pub const fn keys(&self) -> &Keys {
		&self.keys
	}

	/// Every saved app, by name.
	pub async fn rows(&self) -> Result<Vec<Row>, DbError> {
		self.db
			.read(|connection| {
				let mut statement = connection.prepare(
					"SELECT name, kind, url, credential, updated_at FROM saved_apps ORDER BY name",
				)?;
				let rows = statement
					.query_map([], |row| {
						Ok(Row {
							name: row.get(0)?,
							kind: row.get(1)?,
							url: row.get(2)?,
							credential: row.get(3)?,
							updated_at: row.get(4)?,
						})
					})?
					.collect::<Result<Vec<_>, _>>()?;

				Ok::<_, DbError>(rows)
			})
			.await
	}

	/// The saved app named `name`.
	pub async fn row(&self, name: &str) -> Result<Option<Row>, DbError> {
		let name = name.to_owned();

		self.db
			.read(move |connection| {
				Ok::<_, DbError>(
					connection
						.query_row(
							"SELECT name, kind, url, credential, updated_at FROM saved_apps \
							 WHERE name = ?1",
							[name],
							|row| {
								Ok(Row {
									name: row.get(0)?,
									kind: row.get(1)?,
									url: row.get(2)?,
									credential: row.get(3)?,
									updated_at: row.get(4)?,
								})
							},
						)
						.optional()?,
				)
			})
			.await
	}

	/// The key, when there is one, read off the async threads.
	async fn vault(&self, make: bool) -> Result<Option<Vault>, VaultError> {
		let keys = self.keys.clone();

		tokio::task::spawn_blocking(move || {
			if make {
				keys.ensure().map(Some)
			} else {
				keys.existing()
			}
		})
		.await
		.unwrap_or_else(|error| Err(VaultError::File(error.to_string())))
	}

	/// Every saved app with what its row opens as: the app, or why it cannot be one. The key is
	/// not read when nothing is saved.
	pub async fn opened(&self) -> Result<Vec<(Row, Result<App, String>)>, DbError> {
		let rows = self.rows().await?;

		if rows.is_empty() {
			return Ok(Vec::new());
		}

		let vault = self.vault(false).await;

		Ok(rows
			.into_iter()
			.map(|row| {
				let app = open(&row, &vault);
				(row, app)
			})
			.collect())
	}

	/// The saved apps as the configuration takes them, and a problem for each row that is not
	/// an app as it stands because its credential does not open. Such a row is left out, so the
	/// rest of the configuration runs without it. A problem names the app and never what its
	/// row holds.
	///
	/// # Errors
	///
	/// When the list itself cannot be read: nothing is known of the saved apps then, which is
	/// not the same as there being none.
	pub async fn apps(&self) -> Result<(Vec<App>, Vec<Problem>), Problem> {
		let problem = |message: String| Problem {
			file: None,
			message,
		};
		let opened = self.opened().await.map_err(|error| {
			problem(format!(
				"the apps saved on the Apps page cannot be read: {error}"
			))
		})?;
		let (mut apps, mut problems) = (Vec::new(), Vec::new());

		for (row, app) in opened {
			match app {
				Ok(app) => apps.push(app),
				Err(why) => problems.push(problem(format!(
					"app \"{}\", saved on the Apps page, is left out: {why}",
					row.name
				))),
			}
		}

		Ok((apps, problems))
	}

	/// The credential the saved app `row` holds, opened: what a change to it that leaves the
	/// credential fields empty keeps.
	pub async fn credential(&self, row: &Row) -> Result<Credential, String> {
		credential(row, &self.vault(false).await)
	}

	/// Saves `app`. With `replace` it takes the place of the saved app of its name, and is
	/// refused when that app is gone; without, a name that is taken is refused. So adding an app
	/// never overwrites another, and changing one never brings back an app that was removed. The
	/// key is made here if this is the first credential to seal.
	pub async fn put(&self, app: &App, by: Option<String>, replace: bool) -> Result<(), SaveError> {
		let held = match &app.credential {
			Credential::None => None,
			Credential::Key(key) => Some(Held::Key(key.expose().to_owned())),
			Credential::Login { username, password } => Some(Held::Login {
				username: username.clone(),
				password: password.expose().to_owned(),
			}),
		};
		let kind = app.kind.as_str();
		let sealed = match held {
			None => None,
			Some(held) => {
				let vault = self.vault(true).await?.ok_or(VaultError::NotAKey)?;
				let plain =
					serde_json::to_vec(&held).map_err(|error| DbError::Task(error.to_string()))?;

				Some(vault.seal(&about(&app.name, kind, &app.url), &plain)?)
			}
		};
		let (name, url) = (app.name.clone(), app.url.clone());

		let statement = if replace {
			"UPDATE saved_apps
			SET kind = ?2, url = ?3, credential = ?4, updated_by = ?5, updated_at = ?6
			WHERE name = ?1"
		} else {
			"INSERT INTO saved_apps (name, kind, url, credential, updated_by, updated_at)
			VALUES (?1, ?2, ?3, ?4, ?5, ?6)
			ON CONFLICT(name) DO NOTHING"
		};
		let written = self
			.db
			.write(move |tx| {
				Ok::<_, DbError>(tx.execute(statement, (name, kind, url, sealed, by, unix_ms()))?)
			})
			.await?;

		match (written, replace) {
			(0, true) => Err(SaveError::Missing),
			(0, false) => Err(SaveError::Taken),
			_ => Ok(()),
		}
	}

	/// Forgets the saved app named `name`. Whether there was one.
	pub async fn remove(&self, name: &str) -> Result<bool, DbError> {
		let name = name.to_owned();

		self.db
			.write(move |tx| {
				Ok::<_, DbError>(tx.execute("DELETE FROM saved_apps WHERE name = ?1", [name])? > 0)
			})
			.await
	}
}

/// What `row` holds, opened with `vault`.
fn credential(row: &Row, vault: &Result<Option<Vault>, VaultError>) -> Result<Credential, String> {
	let Some(sealed) = &row.credential else {
		return Ok(Credential::None);
	};
	let again = "enter its credential again";
	let vault = match vault {
		Ok(Some(vault)) => vault,
		Ok(None) => {
			return Err(format!(
				"the key its credential was sealed with is gone; {again}"
			));
		}
		Err(error) => return Err(format!("its credential cannot be opened: {error}")),
	};
	let plain = vault
		.open(&about(&row.name, &row.kind, &row.url), sealed)
		.map_err(|_| {
			format!("its credential does not open with the key octarr has now; {again}")
		})?;

	match serde_json::from_slice(&plain) {
		Ok(Held::Key(key)) => Ok(Credential::Key(Secret::new(key))),
		Ok(Held::Login { username, password }) => Ok(Credential::Login {
			username,
			password: Secret::new(password),
		}),
		Err(_) => Err(format!("its credential is not one octarr wrote; {again}")),
	}
}

/// `row` as an app, checked again by the rules it was saved under.
fn open(row: &Row, vault: &Result<Option<Vault>, VaultError>) -> Result<App, String> {
	let kind = Kind::parse(&row.kind)
		.ok_or_else(|| "it is of a kind this octarr does not know".to_owned())?;

	files::saved(kind, &row.name, &row.url, credential(row, vault)?)
}
