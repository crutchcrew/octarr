//! The `OCTARR_*` settings, read and checked in one place.
//!
//! An empty value counts as unset, so `OCTARR_X=` in an env file means "use the default"; only a
//! setting that is refused outright (`OCTARR_WEB_DEV`) is refused empty too. Every
//! problem is collected and reported together under `Invalid configuration:`; there is no lenient
//! mode, in development or anywhere else.
//!
//! [`Config`] is made of sections, one per area. A later part adds its settings as a new section
//! (or a field of one) and its checks to [`Config::from_env`], without reshaping what is here.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use url::Url;

use crate::net::TrustedProxies;

pub mod files;
pub mod vault;

pub const DEFAULT_HOST: &str = "127.0.0.1";
pub const DEFAULT_PORT: u16 = 7575;
pub const DEFAULT_WEB_PORT: u16 = 7576;
/// Far beyond a slow disk or a cold cache: the app answers within a second of starting.
pub const DEFAULT_STARTUP_TIMEOUT: Duration = Duration::from_mins(1);
/// A week of the daily backups: enough to go back past a bad day or two, on little disk.
pub const DEFAULT_BACKUPS_KEPT: usize = 7;

/// The web process as the repository and the image lay it out, relative to the working directory:
/// the image's working directory, the repository root and `engine/`.
const WEB_DIR_CANDIDATES: [&str; 3] = [".", "apps/host", "../apps/host"];
const WEB_ENTRY: &str = "src/start.ts";

/// The fewest characters a metrics token may have: it is the only thing between a scraper anyone
/// can reach and the numbers.
const MIN_TOKEN_CHARACTERS: usize = 32;

/// A value that must never reach a log line. Its debug print is masked; code that needs the value
/// asks for it by name with [`Secret::expose`].
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
	#[must_use]
	pub fn new(value: String) -> Self {
		Self(value)
	}

	#[must_use]
	pub fn expose(&self) -> &str {
		&self.0
	}
}

impl fmt::Debug for Secret {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("Secret(***)")
	}
}

/// The environment as the validator sees it: name to value, empty values already dropped, and
/// the names that were set at all, empty or not.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Env {
	values: BTreeMap<String, String>,
	set: BTreeSet<String>,
}

impl Env {
	/// The process's own environment ([`Env::from_os`]).
	#[must_use]
	pub fn from_process() -> Self {
		Self::from_os(std::env::vars_os())
	}

	/// An environment as the system hands it over. A name that isn't UTF-8 is none of octarr's
	/// settings. A value that isn't has no value octarr can read, but its name was set: a setting
	/// refused for being set at all is refused with such a value too.
	pub fn from_os(vars: impl IntoIterator<Item = (OsString, OsString)>) -> Self {
		let mut env = Self::default();

		for (name, value) in vars {
			let Ok(name) = name.into_string() else {
				continue;
			};

			env.set.insert(name.clone());

			if let Ok(value) = value.into_string()
				&& !value.is_empty()
			{
				env.values.insert(name, value);
			}
		}

		env
	}

	#[must_use]
	pub fn get(&self, name: &str) -> Option<&str> {
		self.values.get(name).map(String::as_str)
	}

	/// Whether `name` was set at all, to an empty value too. Only for a setting whose mere
	/// presence says something, as one that is refused does.
	#[must_use]
	pub fn is_set(&self, name: &str) -> bool {
		self.set.contains(name)
	}
}

impl<N: Into<String>, V: Into<String>> FromIterator<(N, V)> for Env {
	fn from_iter<I: IntoIterator<Item = (N, V)>>(pairs: I) -> Self {
		let mut env = Self::default();

		for (name, value) in pairs {
			let (name, value): (String, String) = (name.into(), value.into());

			env.set.insert(name.clone());

			if !value.is_empty() {
				env.values.insert(name, value);
			}
		}

		env
	}
}

/// One rejected setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
	/// The variable, such as `OCTARR_PORT`.
	pub name: &'static str,
	pub problem: String,
}

/// Everything wrong with the configuration, printed as `Invalid configuration:` and one
/// `NAME: problem` line per issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
	pub issues: Vec<Issue>,
}

impl fmt::Display for ConfigError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("Invalid configuration:")?;

		for issue in &self.issues {
			write!(f, "\n{}: {}", issue.name, issue.problem)?;
		}

		Ok(())
	}
}

impl std::error::Error for ConfigError {}

/// Where the engine listens and how browsers reach it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Http {
	/// `OCTARR_HOST`: an address or a host name to bind.
	pub host: String,
	/// `OCTARR_PORT`.
	pub port: u16,
	/// `OCTARR_PUBLIC_ORIGIN`, for when a proxy in front changes the scheme or the host.
	pub public_origin: Option<PublicOrigin>,
	/// `OCTARR_TRUST_PROXY`: the proxies whose `X-Forwarded-*` headers are believed.
	pub trust_proxy: TrustedProxies,
}

impl Http {
	/// Where a process on this machine reaches the listener, as `host:port`: loopback when the
	/// engine listens on every address, otherwise the one address it listens on.
	#[must_use]
	pub fn local_authority(&self) -> String {
		let port = self.port;

		match self.host.parse::<IpAddr>() {
			Ok(IpAddr::V4(address)) if address.is_unspecified() => format!("127.0.0.1:{port}"),
			Ok(IpAddr::V6(address)) if address.is_unspecified() => format!("[::1]:{port}"),
			Ok(IpAddr::V6(address)) => format!("[{address}]:{port}"),
			Ok(IpAddr::V4(_)) | Err(_) => format!("{}:{port}", self.host),
		}
	}
}

/// The origin browsers use, as a browser would write it (`https://octarr.example`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicOrigin {
	origin: String,
	https: bool,
}

impl PublicOrigin {
	#[must_use]
	pub fn as_str(&self) -> &str {
		&self.origin
	}

	#[must_use]
	pub fn is_https(&self) -> bool {
		self.https
	}
}

/// Where octarr keeps what it writes. Every path is absolute.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Storage {
	/// `OCTARR_DATA_DIR`.
	pub data_dir: PathBuf,
	/// `OCTARR_DATABASE_PATH`, by default `octarr.db` in the data directory.
	pub database_path: PathBuf,
	/// `OCTARR_BACKUP_DIR`, by default `backups` in the data directory.
	pub backup_dir: PathBuf,
	/// `OCTARR_BACKUP_KEEP`: how many of the newest backups stay in the backup directory.
	pub backups_kept: usize,
}

/// Who may read `/metrics` and the details of `/readyz`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct Metrics {
	/// `OCTARR_METRICS_TOKEN`.
	pub token: Option<Secret>,
}

/// How octarr was started. The command line says, never a setting: a setting can ride along
/// into a release unseen, wrapped around the built app, and development loosens what a release
/// must keep strict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Launch {
	/// `octarr`: the web process is the app as a release builds it.
	#[default]
	Serve,
	/// `octarr dev`: the web process is a development server (`astro dev`), as `bun run dev`
	/// starts it. Its modules pass the gate without a session, and the page policy allows what
	/// the server needs ([`crate::server::policy`]).
	Dev,
}

/// What to run as the web process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebCommand {
	/// `bun src/start.ts`, started without a shell.
	Bun,
	/// `OCTARR_WEB_COMMAND`, run through `/bin/sh -c 'exec …'`.
	Shell(String),
}

/// The command a release runs: the built app.
const RELEASE_COMMAND: &str = "bun src/start.ts";

impl WebCommand {
	/// Whether this runs the built app: the default, or the same command spelled out.
	#[must_use]
	pub fn is_release(&self) -> bool {
		match self {
			Self::Bun => true,
			Self::Shell(line) => {
				line.split_whitespace().collect::<Vec<_>>().join(" ") == RELEASE_COMMAND
			}
		}
	}
}

/// The watchdog of the web process: once it has answered, the engine asks it for `/healthz` every
/// `interval` on a connection of its own. `failures` checks in a row without an answer within
/// `timeout` stop the process (SIGTERM, then SIGKILL after `timeout` again) and it is started anew.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Liveness {
	/// `None` turns the watchdog off (`OCTARR_WEB_LIVENESS_INTERVAL_MS=0`).
	pub interval: Option<Duration>,
	pub timeout: Duration,
	pub failures: u32,
}

impl Default for Liveness {
	/// Every 10 s, 5 s to answer, 3 misses: a process is restarted after 30 to 45 s without
	/// answers, far beyond a slow page or a burst of requests.
	fn default() -> Self {
		Self {
			interval: Some(Duration::from_secs(10)),
			timeout: Duration::from_secs(5),
			failures: 3,
		}
	}
}

/// How accounts come to be.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct Accounts {
	/// `OCTARR_SETUP_TOKEN`: the code `/setup` asks for before it creates the first account. Unset,
	/// the engine makes one up at boot and prints it to its log.
	pub setup_token: Option<Secret>,
}

/// The web process the engine runs and proxies to.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Web {
	/// `OCTARR_WEB_PORT`: its loopback port.
	pub port: u16,
	/// `OCTARR_WEB_DIR`: the directory it runs in, absolute.
	pub dir: PathBuf,
	/// `OCTARR_WEB_COMMAND`.
	pub command: WebCommand,
	/// `OCTARR_WEB_STARTUP_TIMEOUT_MS`: how long it has to answer for the first time after a
	/// start. One that has not by then is stopped, and at boot the engine exits.
	pub startup_timeout: Duration,
	/// `OCTARR_WEB_LIVENESS_*`.
	pub liveness: Liveness,
	/// Launched as [`Launch::Dev`]: the command is a development server (`astro dev`), which
	/// serves its modules straight from the source tree. Their paths are then open to a
	/// signed-out visitor the way the built assets are, so the sign-in page can load. Only with a
	/// command of one's own, a loopback `OCTARR_HOST` and no `OCTARR_TRUST_PROXY`: where
	/// strangers can reach octarr, they would reach the source too.
	pub dev: bool,
}

/// The event stream (`/api/v1/events`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Events {
	/// `OCTARR_EVENT_STREAMS_MAX`: how many streams may be open at once, all clients together.
	pub max_streams: usize,
}

/// The action kernel (`crate::actions`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct Actions {
	/// `OCTARR_ACTIONS_REHEARSAL=1`: the head registers playbooks of its own that act on nothing
	/// outside the process, one per class, so every guard and page can be exercised end to end
	/// without an app. Off unless set, and refused by a build without the `e2e-rehearsal`
	/// feature, which no release has.
	pub rehearsal: bool,
	/// `OCTARR_STORAGE_SENTINELS`: files, separated by `:`, that are always there while the
	/// storage they sit on is mounted as it should be. One found missing engages safe mode.
	pub sentinels: Vec<PathBuf>,
}

/// What the owner hears of on the phone (`crate::notify`), through the configured ntfy app.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Notify {
	/// `OCTARR_NOTIFY_TOPIC`: the ntfy topic the messages go to. Unset: nothing is sent, and the
	/// outbox keeps what it holds until a topic and an ntfy app are there.
	pub topic: Option<String>,
	/// `OCTARR_NOTIFY_TIMEZONE`: the zone the digest hour is read in, an IANA name such as
	/// `Europe/Berlin` or a POSIX rule. Unset: UTC. The engine reads the zone at boot.
	pub timezone: Option<String>,
	/// `OCTARR_NOTIFY_DIGEST_HOUR`: the local hour, 0 to 23, the digest goes out at. 9 unless set.
	pub digest_hour: u8,
}

impl Default for Notify {
	fn default() -> Self {
		Self {
			topic: None,
			timezone: None,
			digest_hour: 9,
		}
	}
}

/// Whether this build has the rehearsal playbooks.
const REHEARSAL_BUILT: bool = cfg!(feature = "e2e-rehearsal");

/// The whole configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Config {
	pub http: Http,
	pub storage: Storage,
	pub metrics: Metrics,
	pub accounts: Accounts,
	pub web: Web,
	pub events: Events,
	pub apps: AppsDir,
	pub actions: Actions,
	pub notify: Notify,
}

/// Where the apps of the stack are described. What the directory holds is read by
/// [`files::AppsConfig::load`], at start and at every reload, apart from the settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppsDir {
	/// `OCTARR_CONFIG_DIR`, absolute. Unset: no apps. The image sets it to `/config`.
	pub config_dir: Option<PathBuf>,
	/// `OCTARR_APPS_KEY`: what seals the credentials of the apps saved on the Apps page. Unset:
	/// a key octarr makes for itself in the data directory.
	pub key: Option<Secret>,
}

impl Config {
	/// Reads the process's environment, with relative paths taken from its working directory, for
	/// octarr launched as `launch`.
	pub fn load(launch: Launch) -> Result<Self, ConfigError> {
		let env = Env::from_process();

		match std::env::current_dir() {
			Ok(base) => Self::from_env_for(&env, &base, launch),
			Err(error) => Err(ConfigError {
				issues: vec![Issue {
					name: "OCTARR_DATA_DIR",
					problem: format!("cannot tell the working directory: {error}"),
				}],
			}),
		}
	}

	/// Checks every setting and derives the configuration of octarr serving ([`Launch::Serve`]).
	/// `base` is the directory relative paths are taken from.
	pub fn from_env(env: &Env, base: &Path) -> Result<Self, ConfigError> {
		Self::from_env_for(env, base, Launch::Serve)
	}

	/// The same for octarr launched as `launch`.
	pub fn from_env_for(env: &Env, base: &Path, launch: Launch) -> Result<Self, ConfigError> {
		let mut issues = Vec::new();
		let http = http(env, &mut issues);
		let storage = storage(env, base, &mut issues);
		let metrics = metrics(env, &mut issues);
		let accounts = accounts(env, &mut issues);
		let mut web = web(env, base, http.port, &mut issues);
		web.dev = launch == Launch::Dev;
		let events = Events {
			max_streams: whole_number(env, "OCTARR_EVENT_STREAMS_MAX", 1, &mut issues)
				.map_or(crate::events::DEFAULT_MAX_STREAMS, |count| {
					usize::try_from(count).unwrap_or(usize::MAX)
				}),
		};
		let apps = AppsDir {
			config_dir: env.get(files::CONFIG_DIR).map(|dir| absolute(base, dir)),
			key: apps_key(env, &mut issues),
		};
		let actions = Actions {
			rehearsal: switch(env, "OCTARR_ACTIONS_REHEARSAL", &mut issues),
			sentinels: env
				.get("OCTARR_STORAGE_SENTINELS")
				.unwrap_or_default()
				.split(':')
				.filter(|path| !path.trim().is_empty())
				.map(|path| absolute(base, path.trim()))
				.collect(),
		};

		let notify = notify(env, &mut issues);

		if actions.rehearsal && !REHEARSAL_BUILT {
			issue(
				&mut issues,
				"OCTARR_ACTIONS_REHEARSAL",
				"this build has no rehearsal playbooks: they are only in the end-to-end suite's",
			);
		}

		if web.dev {
			development(&http, &web, &mut issues);
		} else if env.is_set(STALE_DEV_SWITCH) && env.get(STALE_DEV_SWITCH) != Some("0") {
			issue(
				&mut issues,
				STALE_DEV_SWITCH,
				"is read by nothing: a development server runs under `octarr dev`, as `bun run dev` \
				 starts it, and `octarr` never loosens anything for one",
			);
		}

		if issues.is_empty() {
			Ok(Self {
				http,
				storage,
				metrics,
				accounts,
				web,
				events,
				apps,
				actions,
				notify,
			})
		} else {
			Err(ConfigError { issues })
		}
	}
}

fn notify(env: &Env, issues: &mut Vec<Issue>) -> Notify {
	const TOPIC: &str = "OCTARR_NOTIFY_TOPIC";
	const ZONE: &str = "OCTARR_NOTIFY_TIMEZONE";
	const HOUR: &str = "OCTARR_NOTIFY_DIGEST_HOUR";

	// The names ntfy takes for a topic: one that fits nowhere else is refused before a send
	let topic = env.get(TOPIC).filter(|topic| {
		let fits = (1..=64).contains(&topic.len())
			&& topic
				.bytes()
				.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));

		if !fits {
			issue(
				issues,
				TOPIC,
				"is not 1 to 64 letters, digits, dashes and underscores",
			);
		}

		fits
	});
	let timezone = env.get(ZONE).filter(|zone| {
		let named = !zone.trim().is_empty() && zone.len() <= 256;

		if !named {
			issue(issues, ZONE, "names no time zone");
		}

		named
	});
	let digest_hour = match env.get(HOUR) {
		None => Notify::default().digest_hour,
		Some(value) => match digits(value).and_then(|hour| u8::try_from(hour).ok()) {
			Some(hour) if hour <= 23 => hour,
			_ => {
				issue(
					issues,
					HOUR,
					format!("\"{value}\" is not an hour from 0 to 23"),
				);
				Notify::default().digest_hour
			}
		},
	};

	Notify {
		topic: topic.map(str::to_owned),
		timezone: timezone.map(str::to_owned),
		digest_hour,
	}
}

fn issue(issues: &mut Vec<Issue>, name: &'static str, problem: impl Into<String>) {
	issues.push(Issue {
		name,
		problem: problem.into(),
	});
}

fn absolute(base: &Path, path: &str) -> PathBuf {
	base.join(path).components().collect()
}

fn http(env: &Env, issues: &mut Vec<Issue>) -> Http {
	const HOST: &str = "OCTARR_HOST";
	const ORIGIN: &str = "OCTARR_PUBLIC_ORIGIN";
	const TRUST: &str = "OCTARR_TRUST_PROXY";

	let host = env.get(HOST).unwrap_or(DEFAULT_HOST);

	if host.chars().any(|character| {
		character.is_whitespace() || character.is_control() || matches!(character, '/' | '[' | ']')
	}) {
		issue(
			issues,
			HOST,
			format!("\"{host}\" is not an address or a host name to listen on"),
		);
	}

	let public_origin = env.get(ORIGIN).and_then(|value| match Url::parse(value) {
		Ok(url) if matches!(url.scheme(), "http" | "https") => Some(PublicOrigin {
			origin: url.origin().ascii_serialization(),
			https: url.scheme() == "https",
		}),
		Ok(_) => {
			issue(
				issues,
				ORIGIN,
				format!("\"{value}\" must start with http:// or https://"),
			);
			None
		}
		Err(_) => {
			issue(issues, ORIGIN, format!("\"{value}\" is not a URL"));
			None
		}
	});

	let trust_proxy =
		TrustedProxies::parse(env.get(TRUST).unwrap_or_default()).unwrap_or_else(|problems| {
			for problem in problems {
				issue(issues, TRUST, problem);
			}

			TrustedProxies::default()
		});

	Http {
		host: host.to_owned(),
		port: port(env, "OCTARR_PORT", issues).unwrap_or(DEFAULT_PORT),
		public_origin,
		trust_proxy,
	}
}

fn storage(env: &Env, base: &Path, issues: &mut Vec<Issue>) -> Storage {
	let data_dir = absolute(base, env.get("OCTARR_DATA_DIR").unwrap_or("data"));
	let within = |name: &str, default: &str| {
		env.get(name)
			.map_or_else(|| data_dir.join(default), |path| absolute(base, path))
	};
	// At least one: a backup job that keeps nothing would delete what it just made
	let backups_kept = whole_number(env, "OCTARR_BACKUP_KEEP", 1, issues);

	Storage {
		database_path: within("OCTARR_DATABASE_PATH", "octarr.db"),
		backup_dir: within("OCTARR_BACKUP_DIR", "backups"),
		backups_kept: backups_kept.map_or(DEFAULT_BACKUPS_KEPT, |count| {
			usize::try_from(count).unwrap_or(usize::MAX)
		}),
		data_dir,
	}
}

fn metrics(env: &Env, issues: &mut Vec<Issue>) -> Metrics {
	const TOKEN: &str = "OCTARR_METRICS_TOKEN";

	// The problems name the rule, never the value
	let token = env.get(TOKEN).and_then(|token| {
		if !token.bytes().all(|byte| byte.is_ascii_graphic()) {
			issue(
				issues,
				TOKEN,
				"must be printable ASCII without spaces, so a scraper can send it in a header",
			);
			None
		} else if token.len() < MIN_TOKEN_CHARACTERS {
			issue(
				issues,
				TOKEN,
				format!("must have at least {MIN_TOKEN_CHARACTERS} characters"),
			);
			None
		} else {
			Some(Secret::new(token.to_owned()))
		}
	});

	Metrics { token }
}

fn apps_key(env: &Env, issues: &mut Vec<Issue>) -> Option<Secret> {
	let key = env.get(vault::APPS_KEY)?;

	// The problem names the rule, never the value
	if key.chars().count() < vault::MIN_KEY_CHARACTERS {
		issue(
			issues,
			vault::APPS_KEY,
			format!(
				"must have at least {} characters: it seals the credentials of the saved apps",
				vault::MIN_KEY_CHARACTERS
			),
		);
		return None;
	}

	Some(Secret::new(key.to_owned()))
}

fn accounts(env: &Env, issues: &mut Vec<Issue>) -> Accounts {
	const TOKEN: &str = "OCTARR_SETUP_TOKEN";

	// The problem names the rule, never the value. What is typed into the form is compared
	// without the spaces around it, so a code that has some could never be typed.
	let setup_token = env.get(TOKEN).and_then(|token| {
		if token.trim() != token || token.chars().any(char::is_control) {
			issue(
				issues,
				TOKEN,
				"must not start or end with a space, or hold a control character: it has to be typed into a form",
			);
			None
		} else {
			Some(Secret::new(token.to_owned()))
		}
	});

	Accounts { setup_token }
}

fn web(env: &Env, base: &Path, public_port: u16, issues: &mut Vec<Issue>) -> Web {
	const PORT: &str = "OCTARR_WEB_PORT";
	const DIR: &str = "OCTARR_WEB_DIR";

	let web_port = port(env, PORT, issues).unwrap_or(DEFAULT_WEB_PORT);

	if web_port == public_port {
		issue(
			issues,
			PORT,
			format!("must differ from OCTARR_PORT, {public_port} is where the engine listens"),
		);
	}

	let command = env
		.get("OCTARR_WEB_COMMAND")
		.map_or(WebCommand::Bun, |line| WebCommand::Shell(line.to_owned()));

	let dir = if let Some(dir) = env.get(DIR) {
		let dir = absolute(base, dir);

		if !dir.is_dir() {
			issue(
				issues,
				DIR,
				format!("\"{}\" is not a directory", dir.display()),
			);
		}

		dir
	} else {
		let found = WEB_DIR_CANDIDATES
			.into_iter()
			.map(|candidate| absolute(base, candidate))
			.find(|candidate| candidate.join(WEB_ENTRY).is_file())
			// A log line reads better with the directory itself than with `engine/../packages/app`
			.map(|found| found.canonicalize().unwrap_or(found));

		// A command of one's own may run anywhere; `bun src/start.ts` needs the app package
		if found.is_none() && command == WebCommand::Bun {
			issue(
				issues,
				DIR,
				format!(
					"no {WEB_ENTRY} in {}; set it to the app package",
					WEB_DIR_CANDIDATES.join(", ")
				),
			);
		}

		found.unwrap_or_else(|| base.to_path_buf())
	};

	let startup_timeout = whole_number(env, "OCTARR_WEB_STARTUP_TIMEOUT_MS", 1, issues);
	let defaults = Liveness::default();
	let interval = whole_number(env, "OCTARR_WEB_LIVENESS_INTERVAL_MS", 0, issues);
	let timeout = whole_number(env, "OCTARR_WEB_LIVENESS_TIMEOUT_MS", 1, issues);
	let failures = whole_number(env, "OCTARR_WEB_LIVENESS_FAILURES", 1, issues);

	Web {
		port: web_port,
		dir,
		command,
		startup_timeout: startup_timeout.map_or(DEFAULT_STARTUP_TIMEOUT, Duration::from_millis),
		liveness: Liveness {
			interval: interval.map_or(defaults.interval, |ms| {
				(ms > 0).then(|| Duration::from_millis(ms))
			}),
			timeout: timeout.map_or(defaults.timeout, Duration::from_millis),
			failures: failures.map_or(defaults.failures, |count| {
				u32::try_from(count).unwrap_or(u32::MAX)
			}),
		},
		dev: false,
	}
}

/// What turned development on before `octarr dev` did. Set to anything but `0` without it, empty
/// included, it is refused, so a release that still has it set says so instead of seeming to run a development
/// server.
const STALE_DEV_SWITCH: &str = "OCTARR_WEB_DEV";

/// What `octarr dev` asks of the rest. A development server hands its modules, which are the
/// source files, to a visitor who is not signed in: the sign-in page is made of them. That is
/// only right where the one visitor is the developer.
fn development(http: &Http, web: &Web, issues: &mut Vec<Issue>) {
	const DEV: &str = "octarr dev";

	let loopback = http.host.parse::<IpAddr>().map_or_else(
		|_| http.host.eq_ignore_ascii_case("localhost"),
		|address| address.is_loopback(),
	);

	if !loopback {
		issue(
			issues,
			DEV,
			format!(
				"needs OCTARR_HOST to be a loopback address, and it is \"{}\": a development \
				 server hands its source files to whoever reaches the port, signed in or not",
				http.host
			),
		);
	}

	if !http.trust_proxy.is_empty() {
		issue(
			issues,
			DEV,
			"can't be set together with OCTARR_TRUST_PROXY: a proxy in front opens the port, \
			 and a development server's source files with it, to whoever reaches the proxy",
		);
	}

	if web.command.is_release() {
		issue(
			issues,
			DEV,
			format!(
				"is for a development server, and the web process is the built app \
				 ({RELEASE_COMMAND}), which has no modules to open: set OCTARR_WEB_COMMAND to \
				 the development server's, as `bun run dev` does, or run `octarr`"
			),
		);
	}
}

/// Plain decimal digits, nothing else: no sign, no spaces, no exponent.
fn digits(value: &str) -> Option<u64> {
	(!value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
		.then(|| value.parse().ok())
		.flatten()
}

fn port(env: &Env, name: &'static str, issues: &mut Vec<Issue>) -> Option<u16> {
	let value = env.get(name)?;
	let port = digits(value)
		.and_then(|number| u16::try_from(number).ok())
		.filter(|port| *port > 0);

	if port.is_none() {
		issue(
			issues,
			name,
			format!("\"{value}\" is not a port number from 1 to 65535"),
		);
	}

	port
}

/// `1` or `0`; unset is `0`.
fn switch(env: &Env, name: &'static str, issues: &mut Vec<Issue>) -> bool {
	match env.get(name) {
		None | Some("0") => false,
		Some("1") => true,
		Some(value) => {
			issue(issues, name, format!("\"{value}\" is neither 1 nor 0"));
			false
		}
	}
}

fn whole_number(env: &Env, name: &'static str, min: u64, issues: &mut Vec<Issue>) -> Option<u64> {
	let value = env.get(name)?;
	let number = digits(value).filter(|number| *number >= min);

	if number.is_none() {
		issue(
			issues,
			name,
			format!("\"{value}\" is not a whole number of at least {min}"),
		);
	}

	number
}

#[cfg(test)]
mod tests;
