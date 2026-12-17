//! The config directory (`OCTARR_CONFIG_DIR`): the apps of the stack and which services are
//! disabled, in TOML files, read and checked in one place.
//!
//! ```toml
//! [[apps]]
//! kind = "sonarr"
//! name = "sonarr"
//! url = "http://sonarr.example:8989"
//! key_env = "SONARR_API_KEY"
//!
//! [[apps]]
//! kind = "transmission"
//! name = "transmission"
//! url = "http://transmission.example:9091"
//! username = "octarr"
//! password_env = "TRANSMISSION_PASSWORD"
//!
//! [services]
//! disabled = ["downloads"]
//! ```
//!
//! # The rules
//!
//! - **Files.** Every `*.toml` directly in the directory, by name, except those whose name starts
//!   with a dot. A directory, because a mount of a single file goes stale when an editor replaces
//!   the file. A file may be a link that stays inside the directory, as an orchestrator's mount
//!   is; one that leads outside it or nowhere, and a `*.toml` that is not a regular file (a
//!   directory, a pipe), is a problem.
//! - **Merged.** The `[[apps]]` of every file make one list. Any other key may be set in one file
//!   only: `services.disabled` in two files is a problem, whatever the two say.
//! - **No secret in a file.** An app names the environment variable its key is in (`key_env`), or
//!   gives a user name and the variable of the password (`password_env`). A secret written in the
//!   file is refused, and so is a variable that is not set. A problem never repeats a value that
//!   could be a secret: not a key, not a URL, not the text around a syntax error.
//! - **Every problem at once**, each with the file it is in.
//! - **Saved apps.** An app added on the Apps page is in no file: it is kept in the database,
//!   its credential sealed ([`super::vault`]), and joins the apps of the files
//!   ([`AppsConfig::with_saved`]). A name is unique across both, and a file's app stands.
//! - **No directory** is no apps: octarr runs, and its pages say how to add one.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::fs;
use std::io::Read as _;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use nix::fcntl::OFlag;
use nix::sys::stat::Mode;
use sha2::{Digest as _, Sha256};
use url::Url;

use super::{Env, Secret};
use crate::apps::Kind;

/// The setting that names the directory.
pub const CONFIG_DIR: &str = "OCTARR_CONFIG_DIR";

/// The largest file read: far beyond a stack of apps.
const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// The longest name of an app.
const MAX_NAME: usize = 32;

/// What an app may hold. Anything else in an `[[apps]]` table is a problem.
const APP_KEYS: [&str; 6] = ["kind", "name", "url", "key_env", "username", "password_env"];

/// Keys that say a secret was written into the file.
const SECRET_KEYS: [&str; 9] = [
	"api_key",
	"apikey",
	"key",
	"token",
	"password",
	"pass",
	"secret",
	"api_token",
	"access_token",
];

/// How an app proves who it is, as its kind allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Takes {
	/// No credential: `key_env` and a login are refused.
	Nothing,
	/// `key_env`, required.
	Key,
	/// `key_env`, when the app has authentication turned on.
	MaybeKey,
	/// `username` and `password_env`, when the app has authentication turned on.
	MaybeLogin,
	/// A token in `key_env`, a login, or nothing.
	KeyOrLogin,
}

const fn takes(kind: Kind) -> Takes {
	match kind {
		Kind::Bazarr
		| Kind::Jellyfin
		| Kind::Prowlarr
		| Kind::QBittorrent
		| Kind::Radarr
		| Kind::Seerr
		| Kind::Sonarr => Takes::Key,
		Kind::FlareSolverr => Takes::Nothing,
		Kind::Gluetun => Takes::MaybeKey,
		Kind::Transmission => Takes::MaybeLogin,
		Kind::Ntfy => Takes::KeyOrLogin,
	}
}

/// The snippet that adds an app of `kind` to the configuration, with its credential from an
/// environment variable: what the Apps page shows for a kind a service needs.
#[must_use]
pub fn snippet(kind: Kind) -> String {
	let name = kind.as_str();
	let upper = name.to_ascii_uppercase();
	let head = format!(
		"[[apps]]\nkind = \"{name}\"\nname = \"{name}\"\nurl = \"http://{name}.example\"\n"
	);

	match takes(kind) {
		Takes::Nothing => head,
		Takes::Key | Takes::MaybeKey => format!("{head}key_env = \"{upper}_API_KEY\"\n"),
		Takes::KeyOrLogin => format!("{head}key_env = \"{upper}_TOKEN\"\n"),
		Takes::MaybeLogin => {
			format!("{head}username = \"octarr\"\npassword_env = \"{upper}_PASSWORD\"\n")
		}
	}
}

/// Where an app's credential comes from, as the file says it: the names of variables, never
/// their values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialSource {
	/// The app takes none.
	None,
	/// A key or token, in the variable named.
	Key {
		/// The variable.
		env: String,
	},
	/// A user name and the variable the password is in.
	Login {
		/// The user name. It is not shown on a page all the same.
		username: String,
		/// The variable.
		password_env: String,
	},
	/// Typed on the Apps page and kept sealed in the database.
	Saved,
}

/// An app's credential, read from the environment.
#[derive(Clone, PartialEq, Eq)]
pub enum Credential {
	/// The app takes none.
	None,
	/// A key or token.
	Key(Secret),
	/// A user name and a password.
	Login {
		/// The user name.
		username: String,
		/// The password.
		password: Secret,
	},
}

impl fmt::Debug for Credential {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::None => f.write_str("None"),
			Self::Key(_) => f.write_str("Key(***)"),
			Self::Login { .. } => f.write_str("Login(***)"),
		}
	}
}

/// One app of the stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
	/// Which app.
	pub kind: Kind,
	/// Its name: unique, a short word.
	pub name: String,
	/// Where it is: `http` or `https`, with no user, password, query or fragment.
	pub url: String,
	/// Where its credential comes from.
	pub source: CredentialSource,
	/// The credential itself.
	pub credential: Credential,
	/// The file that declares it. None for an app saved on the Apps page.
	pub file: Option<String>,
}

impl App {
	/// Where the app is declared, for a problem: its file, or the Apps page.
	#[must_use]
	pub fn declared_in(&self) -> &str {
		self.file.as_deref().unwrap_or(SAVED_ON)
	}
}

/// Where a problem says an app saved on the Apps page is.
const SAVED_ON: &str = "the Apps page";

/// One problem with the configuration, and the file it is in when it is in one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
	/// The file's name.
	pub file: Option<String>,
	/// What is wrong. Never a value that could be a secret.
	pub message: String,
}

impl fmt::Display for Problem {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match &self.file {
			Some(file) => write!(f, "{file}: {}", self.message),
			None => f.write_str(&self.message),
		}
	}
}

/// Everything wrong with the config directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilesError {
	/// The files that were read.
	pub files: Vec<String>,
	/// Every problem, in the order of the files.
	pub problems: Vec<Problem>,
}

impl fmt::Display for FilesError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("Invalid app configuration:")?;

		for problem in &self.problems {
			write!(f, "\n{problem}")?;
		}

		Ok(())
	}
}

impl std::error::Error for FilesError {}

/// The configuration the directory holds, checked, with every credential read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppsConfig {
	/// The directory, when one is set.
	pub dir: Option<PathBuf>,
	/// Whether the directory exists.
	pub found: bool,
	/// The files read, by name, in the order they were read.
	pub files: Vec<String>,
	/// The apps, sorted by name.
	pub apps: Vec<App>,
	/// The services the configuration turns off.
	pub disabled: BTreeSet<String>,
	hash: String,
}

impl AppsConfig {
	/// No directory: no apps, nothing disabled.
	#[must_use]
	pub fn empty() -> Self {
		Self::assemble(None, false, Vec::new(), Vec::new(), BTreeSet::new())
	}

	/// Reads and checks every file of `dir`, with credentials from `env`. `services` are the ids
	/// of the registered services, which `services.disabled` may name.
	pub fn load(dir: Option<&Path>, env: &Env, services: &[&str]) -> Result<Self, FilesError> {
		let Some(dir) = dir else {
			return Ok(Self::empty());
		};

		let mut problems = Vec::new();
		let files = match read_dir(dir) {
			Ok(Some(files)) => files,
			Ok(None) => {
				return Ok(Self::assemble(
					Some(dir.to_path_buf()),
					false,
					Vec::new(),
					Vec::new(),
					BTreeSet::new(),
				));
			}
			Err(message) => {
				return Err(FilesError {
					files: Vec::new(),
					problems: vec![Problem {
						file: None,
						message,
					}],
				});
			}
		};
		let names: Vec<String> = files.iter().map(|(name, _)| name.clone()).collect();
		let beneath = Beneath::open(dir).map_err(|message| FilesError {
			files: names.clone(),
			problems: vec![Problem {
				file: None,
				message,
			}],
		})?;
		let mut apps = Vec::new();
		let mut disabled: Option<(String, BTreeSet<String>)> = None;

		for (name, _) in &files {
			let table = match beneath.open_file(name).and_then(parse) {
				Ok(table) => table,
				Err(message) => {
					problems.push(Problem {
						file: Some(name.clone()),
						message,
					});
					continue;
				}
			};
			let mut file = FileReader {
				file: name,
				env,
				problems: &mut problems,
			};

			file.read(table, &mut apps, &mut disabled, services);
		}

		let mut seen = BTreeMap::new();

		for app in &apps {
			if let Some(first) = seen.insert(app.name.clone(), app.declared_in().to_owned()) {
				problems.push(Problem {
					file: app.file.clone(),
					message: format!(
						"two apps are named \"{}\" (the other is in {first}): a name is unique",
						app.name
					),
				});
			}
		}

		if problems.is_empty() {
			apps.sort_by(|a, b| a.name.cmp(&b.name));

			Ok(Self::assemble(
				Some(dir.to_path_buf()),
				true,
				names,
				apps,
				disabled.map_or_else(BTreeSet::new, |(_, set)| set),
			))
		} else {
			Err(FilesError {
				files: names,
				problems,
			})
		}
	}

	fn assemble(
		dir: Option<PathBuf>,
		found: bool,
		files: Vec<String>,
		apps: Vec<App>,
		disabled: BTreeSet<String>,
	) -> Self {
		let mut canonical = String::new();

		for app in &apps {
			let source = match &app.source {
				CredentialSource::None => "none".to_owned(),
				CredentialSource::Saved => "saved".to_owned(),
				CredentialSource::Key { env } => format!("key:{env}"),
				CredentialSource::Login {
					username,
					password_env,
				} => format!("login:{username}:{password_env}"),
			};

			// Writing to a string does not fail
			let _ = writeln!(
				canonical,
				"app\t{}\t{}\t{}\t{source}",
				app.kind, app.name, app.url
			);
		}

		for id in &disabled {
			let _ = writeln!(canonical, "disabled\t{id}");
		}

		let hash = Sha256::digest(canonical.as_bytes()).iter().fold(
			String::with_capacity(64),
			|mut hex, byte| {
				let _ = write!(hex, "{byte:02x}");
				hex
			},
		);

		Self {
			dir,
			found,
			files,
			apps,
			disabled,
			hash,
		}
	}

	/// The SHA-256 of the configuration without its secrets: the apps, the names of the
	/// variables their credentials come from and the disabled services. A new value of a key
	/// leaves it as it was; a new variable name for it changes it.
	#[must_use]
	pub fn hash(&self) -> &str {
		&self.hash
	}

	/// The first twelve digits of the hash, as a page shows it.
	#[must_use]
	pub fn short_hash(&self) -> &str {
		self.hash.get(..12).unwrap_or(&self.hash)
	}

	/// What `octarr config check` prints: each app and where its credential comes from, never
	/// what it is.
	#[must_use]
	pub fn describe(&self) -> String {
		let mut text = match &self.dir {
			None => format!("{CONFIG_DIR} is not set: no apps are configured.\n"),
			Some(dir) if !self.found => format!(
				"{} does not exist: no apps are configured.\n",
				dir.display()
			),
			Some(dir) => format!(
				"{}: {} file(s), {} app(s), configuration {}\n",
				dir.display(),
				self.files.len(),
				self.apps.len(),
				self.short_hash()
			),
		};

		for app in &self.apps {
			let credential = match &app.source {
				CredentialSource::None => "no credential".to_owned(),
				CredentialSource::Saved => "credential saved on the Apps page (***)".to_owned(),
				CredentialSource::Key { env } => format!("key from {env} (***)"),
				CredentialSource::Login { password_env, .. } => {
					format!("user and password from {password_env} (***)")
				}
			};

			let _ = writeln!(
				text,
				"  {} ({}) at {}: {credential}, in {}",
				app.name,
				app.kind,
				app.url,
				app.declared_in()
			);
		}

		if !self.disabled.is_empty() {
			let ids: Vec<&str> = self.disabled.iter().map(String::as_str).collect();
			let _ = writeln!(text, "  disabled: {}", ids.join(", "));
		}

		text
	}
}

impl AppsConfig {
	/// The same configuration with the apps saved on the Apps page beside those of the files,
	/// and a problem for each saved app left out because a file declares its name.
	///
	/// A name is unique and the file stands: what is saved on a page never takes an app a file
	/// declares out of the configuration, at a reload or at boot.
	#[must_use]
	pub fn with_saved(self, saved: Vec<App>) -> (Self, Vec<Problem>) {
		let mut apps = self.apps;
		let mut problems = Vec::new();

		for app in saved {
			if let Some(other) = apps.iter().find(|other| other.name == app.name) {
				problems.push(Problem {
					file: None,
					message: format!(
						"app \"{}\" is saved on the Apps page and declared in {} too: the declared \
						 one runs, the saved one is left out",
						app.name,
						other.declared_in()
					),
				});
			} else {
				apps.push(app);
			}
		}

		apps.sort_by(|a, b| a.name.cmp(&b.name));

		(
			Self::assemble(self.dir, self.found, self.files, apps, self.disabled),
			problems,
		)
	}
}

/// What a kind of app signs in with, for the form that adds one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asks {
	/// Nothing.
	Nothing,
	/// An API key, always.
	Key,
	/// An API key, when the app has authentication turned on.
	OptionalKey,
	/// A user name and a password, when the app has authentication turned on.
	OptionalLogin,
	/// A token, a user name and a password, or nothing.
	KeyOrLogin,
}

impl Asks {
	/// What `kind` asks for.
	#[must_use]
	pub const fn of(kind: Kind) -> Self {
		match takes(kind) {
			Takes::Nothing => Self::Nothing,
			Takes::Key => Self::Key,
			Takes::MaybeKey => Self::OptionalKey,
			Takes::MaybeLogin => Self::OptionalLogin,
			Takes::KeyOrLogin => Self::KeyOrLogin,
		}
	}
}

/// An app as the Apps page saves it, checked by the rules a file's app is checked by.
///
/// # Errors
///
/// What is wrong, in words for the form. It never repeats the address or the credential.
pub fn saved(kind: Kind, name: &str, url: &str, credential: Credential) -> Result<App, String> {
	if !is_name(name) {
		return Err(format!(
			"A name is a lower-case letter, then up to {} lower-case letters, digits and dashes.",
			MAX_NAME - 1
		));
	}

	let url = address(url).map_err(|problem| {
		match problem {
			BadUrl::NotUrl => "The address is not a URL, such as http://sonarr.example:8989.",
			BadUrl::Scheme => "The address must start with http:// or https://.",
			BadUrl::Login => {
				"The address holds a user or a password: they go in the fields for them."
			}
			BadUrl::Query => "The address must not hold a query or a fragment.",
			BadUrl::NoHost => "The address has no host.",
		}
		.to_owned()
	})?;
	let title = kind.title();

	match (takes(kind), &credential) {
		(_, Credential::Key(key)) if key.expose().is_empty() => {
			return Err("The key is empty.".to_owned());
		}
		(_, Credential::Login { username, password }) if !is_username(username) => {
			let _ = password;
			return Err("The user name must not be empty or hold a colon.".to_owned());
		}
		(Takes::Nothing, Credential::Key(_) | Credential::Login { .. }) => {
			return Err(format!("{title} takes no credential."));
		}
		(Takes::Key, Credential::None) => return Err(format!("{title} needs its API key.")),
		(Takes::Key | Takes::MaybeKey, Credential::Login { .. }) => {
			return Err(format!(
				"{title} takes an API key, not a user and a password."
			));
		}
		(Takes::MaybeLogin, Credential::Key(_)) => {
			return Err(format!("{title} takes a user and a password, not a key."));
		}
		_ => {}
	}

	Ok(App {
		kind,
		name: name.to_owned(),
		url,
		source: match credential {
			Credential::None => CredentialSource::None,
			Credential::Key(_) | Credential::Login { .. } => CredentialSource::Saved,
		},
		credential,
		file: None,
	})
}

/// What changes when a file of the directory does: its names, sizes and modification times.
/// `None` when the directory is not there.
#[must_use]
pub fn fingerprint(dir: &Path) -> Option<Vec<(String, u64, Option<SystemTime>)>> {
	let files = read_dir(dir).ok()??;

	Some(
		files
			.into_iter()
			.map(|(name, path)| {
				let metadata = fs::metadata(&path).ok();

				(
					name,
					metadata.as_ref().map_or(0, fs::Metadata::len),
					metadata.and_then(|metadata| metadata.modified().ok()),
				)
			})
			.collect(),
	)
}

/// The `*.toml` files of `dir`, by name. `Ok(None)` when it does not exist.
fn read_dir(dir: &Path) -> Result<Option<Vec<(String, PathBuf)>>, String> {
	let entries = match fs::read_dir(dir) {
		Ok(entries) => entries,
		Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
		Err(error) => return Err(format!("cannot read {}: {error}", dir.display())),
	};
	let mut files = Vec::new();

	for entry in entries {
		let entry = entry.map_err(|error| format!("cannot read {}: {error}", dir.display()))?;
		let Ok(name) = entry.file_name().into_string() else {
			continue;
		};
		let path = entry.path();
		let toml = path
			.extension()
			.is_some_and(|extension| extension == "toml");

		// Whatever it is: a link to nothing or a pipe named `*.toml` is a problem of the
		// configuration, not a file to leave out without a word
		if name.starts_with('.') || !toml {
			continue;
		}

		files.push((name, path));
	}

	files.sort();
	Ok(Some(files))
}

/// The config directory, opened once for a reading of its files, which are opened through it.
///
/// A file may be a link, as an orchestrator mounts each file of a volume as one, but where it
/// leads must be inside the directory: the link is resolved, the result checked to be beneath the
/// directory, and then opened from the directory's handle one component at a time without
/// following a link, so a link swapped in meanwhile fails the open instead of leading elsewhere.
/// The file is opened without waiting, and must be a regular file once open: a pipe would
/// otherwise stall the reading for as long as nobody writes to it.
struct Beneath {
	dir: PathBuf,
	handle: OwnedFd,
}

impl Beneath {
	fn open(dir: &Path) -> Result<Self, String> {
		let failed = |error: &dyn fmt::Display| format!("cannot read {}: {error}", dir.display());
		let dir = fs::canonicalize(dir).map_err(|error| failed(&error))?;
		let handle = nix::fcntl::open(
			&dir,
			OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC,
			Mode::empty(),
		)
		.map_err(|error| failed(&error))?;

		Ok(Self { dir, handle })
	}

	/// The entry `name` of the directory, open for reading.
	fn open_file(&self, name: &str) -> Result<fs::File, String> {
		let target = fs::canonicalize(self.dir.join(name)).map_err(|error| {
			if error.kind() == std::io::ErrorKind::NotFound {
				"it is a link that leads nowhere".to_owned()
			} else {
				format!("cannot read it: {error}")
			}
		})?;
		let inside = target
			.strip_prefix(&self.dir)
			.map_err(|_| "it is a link that leads outside the config directory".to_owned())?;
		let components: Vec<&std::ffi::OsStr> = inside
			.components()
			.map(std::path::Component::as_os_str)
			.collect();
		let mut opened: Option<OwnedFd> = None;

		for (index, component) in components.iter().enumerate() {
			let last = index + 1 == components.len();
			let flags = OFlag::O_RDONLY
				| OFlag::O_NOFOLLOW
				| OFlag::O_CLOEXEC
				| if last {
					OFlag::O_NONBLOCK
				} else {
					OFlag::O_DIRECTORY
				};
			let parent = opened.as_ref().unwrap_or(&self.handle);
			let next = nix::fcntl::openat(parent, *component, flags, Mode::empty())
				.map_err(|error| format!("cannot read it: {error}"))?;
			opened = Some(next);
		}

		let file =
			fs::File::from(opened.ok_or_else(|| "it is the config directory itself".to_owned())?);
		let metadata = file
			.metadata()
			.map_err(|error| format!("cannot read it: {error}"))?;

		if !metadata.is_file() {
			return Err("it is not a regular file".to_owned());
		}

		Ok(file)
	}
}

/// A file as a TOML table. The error gives the line and what is wrong, and never the text: a
/// line that does not parse may hold a secret.
fn parse(file: fs::File) -> Result<toml::Table, String> {
	let mut text = String::new();

	file.take(MAX_FILE_BYTES + 1)
		.read_to_string(&mut text)
		.map_err(|error| format!("cannot read it as UTF-8 text: {error}"))?;

	if u64::try_from(text.len()).unwrap_or(u64::MAX) > MAX_FILE_BYTES {
		return Err(format!("it is larger than {} KiB", MAX_FILE_BYTES / 1024));
	}

	toml::from_str::<toml::Table>(&text).map_err(|error| {
		let line = error.span().map(|span| {
			text.get(..span.start)
				.map_or(1, |before| before.matches('\n').count() + 1)
		});

		match line {
			Some(line) => format!("not valid TOML at line {line}: {}", error.message()),
			None => format!("not valid TOML: {}", error.message()),
		}
	})
}

/// Whether `name` can be an environment variable: capitals, digits and underscores, not starting
/// with a digit.
fn is_variable(name: &str) -> bool {
	let mut bytes = name.bytes();

	bytes
		.next()
		.is_some_and(|first| first.is_ascii_uppercase() || first == b'_')
		&& bytes.all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

fn is_name(name: &str) -> bool {
	let mut bytes = name.bytes();

	name.len() <= MAX_NAME
		&& bytes.next().is_some_and(|first| first.is_ascii_lowercase())
		&& bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// Whether `username` can be the user of a login: something, with no colon (Basic credentials
/// are split at the first one) and nothing that breaks a header.
fn is_username(username: &str) -> bool {
	!(username.is_empty() || username.contains(':') || username.chars().any(char::is_control))
}

/// What is wrong with an app's address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BadUrl {
	NotUrl,
	Scheme,
	Login,
	Query,
	NoHost,
}

/// An app's address as the tentacles take it: `http` or `https`, a host, and no user, password,
/// query or fragment.
fn address(url: &str) -> Result<String, BadUrl> {
	let parsed = Url::parse(url).map_err(|_| BadUrl::NotUrl)?;

	if !matches!(parsed.scheme(), "http" | "https") {
		Err(BadUrl::Scheme)
	} else if !parsed.username().is_empty() || parsed.password().is_some() {
		Err(BadUrl::Login)
	} else if parsed.query().is_some() || parsed.fragment().is_some() {
		Err(BadUrl::Query)
	} else if parsed.host_str().is_none_or(str::is_empty) {
		Err(BadUrl::NoHost)
	} else {
		Ok(url.trim_end_matches('/').to_owned())
	}
}

/// One file being read, and where its problems go.
struct FileReader<'a> {
	file: &'a str,
	env: &'a Env,
	problems: &'a mut Vec<Problem>,
}

impl FileReader<'_> {
	fn problem(&mut self, message: impl Into<String>) {
		self.problems.push(Problem {
			file: Some(self.file.to_owned()),
			message: message.into(),
		});
	}

	fn read(
		&mut self,
		table: toml::Table,
		apps: &mut Vec<App>,
		disabled: &mut Option<(String, BTreeSet<String>)>,
		services: &[&str],
	) {
		for (key, value) in table {
			match (key.as_str(), value) {
				("apps", toml::Value::Array(entries)) => {
					for (index, entry) in entries.into_iter().enumerate() {
						match entry {
							toml::Value::Table(entry) => {
								if let Some(app) = self.app(index + 1, entry) {
									apps.push(app);
								}
							}
							_ => self.problem(format!(
								"apps entry {}: write each app as an [[apps]] table",
								index + 1
							)),
						}
					}
				}
				("apps", _) => self.problem("apps: write each app as an [[apps]] table"),
				("services", toml::Value::Table(section)) => {
					self.services(section, disabled, services);
				}
				("services", _) => self.problem("services: write it as a [services] table"),
				(other, _) => self.problem(format!(
					"unknown setting \"{other}\": a file holds [[apps]] and [services]"
				)),
			}
		}
	}

	fn services(
		&mut self,
		section: toml::Table,
		disabled: &mut Option<(String, BTreeSet<String>)>,
		services: &[&str],
	) {
		for (key, value) in section {
			if key != "disabled" {
				self.problem(format!(
					"unknown setting \"services.{key}\": [services] holds disabled"
				));
				continue;
			}

			if let Some((first, _)) = disabled.as_ref() {
				let first = first.clone();
				self.problem(format!(
					"services.disabled is set in {first} too: set it in one file"
				));
				continue;
			}

			let Some(ids) = value.as_array().and_then(|ids| {
				ids.iter()
					.map(|id| id.as_str().map(str::to_owned))
					.collect::<Option<BTreeSet<String>>>()
			}) else {
				self.problem(
					"services.disabled: write a list of service ids, such as [\"downloads\"]",
				);
				continue;
			};

			for id in &ids {
				if !services.contains(&id.as_str()) {
					self.problem(format!(
						"services.disabled names \"{id}\", and there is no such service; there are: {}",
						services.join(", ")
					));
				}
			}

			*disabled = Some((self.file.to_owned(), ids));
		}
	}

	/// One `[[apps]]` table, the `index`th of the file. `None` when it has a problem, which is
	/// noted.
	fn app(&mut self, index: usize, mut entry: toml::Table) -> Option<App> {
		let before = self.problems.len();
		let text = |entry: &mut toml::Table, key: &str, this: &mut Self| -> Option<String> {
			match entry.remove(key) {
				None => None,
				Some(toml::Value::String(value)) => Some(value),
				Some(_) => {
					this.problem(format!("apps entry {index}: {key} must be a string"));
					None
				}
			}
		};
		let name = text(&mut entry, "name", self);
		// What the problems call the app: its name when it has a good one
		let at = match &name {
			Some(name) if is_name(name) => format!("app \"{name}\""),
			_ => format!("apps entry {index}"),
		};
		let kind = text(&mut entry, "kind", self);
		let url = text(&mut entry, "url", self);
		let key_env = text(&mut entry, "key_env", self);
		let username = text(&mut entry, "username", self);
		let password_env = text(&mut entry, "password_env", self);

		for key in entry.keys() {
			if SECRET_KEYS.contains(&key.to_ascii_lowercase().as_str()) {
				let instead = if key.contains("pass") {
					"password_env"
				} else {
					"key_env"
				};
				self.problem(format!(
					"{at}: \"{key}\" holds a secret, and a secret never goes in a file: put it in an environment variable and name that variable with {instead}"
				));
			} else if !APP_KEYS.contains(&key.as_str()) {
				self.problem(format!(
					"{at}: unknown setting \"{key}\"; an app takes {}",
					APP_KEYS.join(", ")
				));
			}
		}

		let name = match name {
			Some(name) if is_name(&name) => Some(name),
			Some(_) => {
				self.problem(format!(
					"{at}: a name is a lower-case letter, then up to {} lower-case letters, digits and dashes",
					MAX_NAME - 1
				));
				None
			}
			None => {
				self.problem(format!("{at}: name is missing"));
				None
			}
		};
		let kind = match kind.as_deref().map(|word| (word, Kind::parse(word))) {
			Some((_, Some(kind))) => Some(kind),
			Some((word, None)) => {
				let kinds: Vec<&str> = Kind::ALL.iter().map(|kind| kind.as_str()).collect();
				self.problem(format!(
					"{at}: kind \"{word}\" is not one octarr knows: {}",
					kinds.join(", ")
				));
				None
			}
			None => {
				self.problem(format!("{at}: kind is missing"));
				None
			}
		};
		let url = if let Some(url) = url {
			self.url(&at, &url)
		} else {
			self.problem(format!("{at}: url is missing"));
			None
		};
		let credential =
			kind.and_then(|kind| self.credential(&at, kind, key_env, username, password_env));

		if self.problems.len() > before {
			return None;
		}

		let (source, credential) = credential?;

		Some(App {
			kind: kind?,
			name: name?,
			url: url?,
			source,
			credential,
			file: Some(self.file.to_owned()),
		})
	}

	/// The URL, as the tentacles take it. The problem never repeats it: it may hold a password.
	fn url(&mut self, at: &str, url: &str) -> Option<String> {
		let problem = match address(url) {
			Ok(url) => return Some(url),
			Err(BadUrl::NotUrl) => "url is not a URL, such as http://sonarr.example:8989",
			Err(BadUrl::Scheme) => "url must start with http:// or https://",
			Err(BadUrl::Login) => {
				"url holds a user or a password, and a secret never goes in a file: use username and password_env"
			}
			Err(BadUrl::Query) => {
				"url must not hold a query or a fragment; a key in a query belongs in key_env"
			}
			Err(BadUrl::NoHost) => "url has no host",
		};

		self.problem(format!("{at}: {problem}"));
		None
	}

	/// A variable the credential is read from: its value. The problem names the variable only.
	fn variable(&mut self, at: &str, key: &str, name: &str) -> Option<Secret> {
		if !is_variable(name) {
			// Not repeated: someone may have written the key itself here
			self.problem(format!(
				"{at}: {key} names an environment variable, in capitals, digits and underscores, such as SONARR_API_KEY"
			));
			return None;
		}

		if name.starts_with("OCTARR_") {
			self.problem(format!(
				"{at}: {key} names {name}, one of octarr's own settings: an app's credential has a variable of its own"
			));
			return None;
		}

		if crate::supervisor::passes_to_web(name) {
			self.problem(format!(
				"{at}: {key} names {name}, which octarr hands to its web process: an app's credential has a variable of its own"
			));
			return None;
		}

		let value = self
			.env
			.get(name)
			.map(|value| Secret::new(value.to_owned()));

		if value.is_none() {
			self.problem(format!(
				"{at}: {key} names {name}, which is not set (or is empty)"
			));
		}

		value
	}

	fn credential(
		&mut self,
		at: &str,
		kind: Kind,
		key_env: Option<String>,
		username: Option<String>,
		password_env: Option<String>,
	) -> Option<(CredentialSource, Credential)> {
		let takes = takes(kind);
		let title = kind.title();

		match (takes, key_env, username, password_env) {
			(
				Takes::Nothing | Takes::MaybeKey | Takes::MaybeLogin | Takes::KeyOrLogin,
				None,
				None,
				None,
			) => Some((CredentialSource::None, Credential::None)),
			(Takes::Nothing, ..) => {
				self.problem(format!("{at}: {title} takes no credential"));
				None
			}
			(_, Some(_), Some(_), _) | (_, Some(_), _, Some(_)) => {
				self.problem(format!(
					"{at}: give key_env, or username and password_env, not both"
				));
				None
			}
			(Takes::Key, None, None, None) => {
				self.problem(format!(
					"{at}: {title} needs its API key: name the environment variable it is in with key_env"
				));
				None
			}
			(Takes::Key | Takes::MaybeKey | Takes::KeyOrLogin, Some(env), None, None) => {
				let secret = self.variable(at, "key_env", &env)?;
				Some((CredentialSource::Key { env }, Credential::Key(secret)))
			}
			(Takes::Key | Takes::MaybeKey, ..) => {
				self.problem(format!(
					"{at}: {title} takes an API key in key_env, not a user and a password"
				));
				None
			}
			(Takes::MaybeLogin, Some(_), None, None) => {
				self.problem(format!(
					"{at}: {title} takes a user and a password (username and password_env), not a key"
				));
				None
			}
			(Takes::MaybeLogin | Takes::KeyOrLogin, None, Some(username), Some(env)) => {
				if !is_username(&username) {
					self.problem(format!("{at}: username must not be empty or hold a colon"));
					return None;
				}

				let password = self.variable(at, "password_env", &env)?;
				Some((
					CredentialSource::Login {
						username: username.clone(),
						password_env: env,
					},
					Credential::Login { username, password },
				))
			}
			(Takes::MaybeLogin | Takes::KeyOrLogin, None, ..) => {
				self.problem(format!(
					"{at}: give both username and password_env, or neither"
				));
				None
			}
		}
	}
}

#[cfg(test)]
mod tests;
