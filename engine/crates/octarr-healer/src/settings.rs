//! The healer's own settings, from `OCTARR_HEALER_*` variables. Each one is optional, and one
//! that is set wrong is left out with a log line: the healer runs on without what it gives.
//!
//! - `OCTARR_HEALER_WEBHOOK_SECRET`: the secret an app's webhook carries in
//!   `X-Octarr-Webhook-Secret`. Without it the webhook route answers 404.
//! - `OCTARR_HEALER_VPN_APPS`: the names of the apps that live in the VPN's network namespace,
//!   comma-separated. When all of them stop answering, that is one incident.
//! - `OCTARR_HEALER_DOWNLOAD_PATHS`: where the download clients' folders are seen from here, as
//!   `client=local` pairs separated by `;`. Without one, finished downloads are not looked into.
//! - `OCTARR_HEALER_SENTINEL`: a file that is there whenever the media storage is mounted.
//! - `OCTARR_HEALER_COVERAGE`: `all_aired` to monitor aired seasons nobody monitors, or
//!   `as_requested` to only report them. Unset is `as_requested`: nothing is monitored until the
//!   owner says so.
//! - `OCTARR_HEALER_COVERAGE_AS_REQUESTED`: shows reported only, whatever the default, as
//!   `<app>/<series id>` separated by commas.
//! - `OCTARR_HEALER_COVERAGE_KEEP`: shows whose seasons the owner chose, left as they are and not
//!   reported, in the same form.
//! - `OCTARR_HEALER_EARLY_IMPORT`: `on` lets the import playbooks bring in the finished files of
//!   a pack while the rest of it downloads. Off unless set.
//! - `OCTARR_HEALER_IMPORT_METADATA`: `on` lets the import mapper ask a metadata provider about
//!   files it cannot place. Off unless set; while off nothing is asked.
//! - `OCTARR_HEALER_DESIRED`: the desired-state document the reconcilers hold the apps to.
//! - `OCTARR_HEALER_WEBHOOK_URL`: where the apps reach octarr, for the webhook it registers in
//!   them.

use std::collections::BTreeSet;
use std::fmt;
use std::path::PathBuf;

use octarr_core::actions::PlaybookMode;
use octarr_core::config::{Env, Secret};
use octarr_core::log;

pub const WEBHOOK_SECRET: &str = "OCTARR_HEALER_WEBHOOK_SECRET";
pub const VPN_APPS: &str = "OCTARR_HEALER_VPN_APPS";
pub const DOWNLOAD_PATHS: &str = "OCTARR_HEALER_DOWNLOAD_PATHS";
pub const SENTINEL: &str = "OCTARR_HEALER_SENTINEL";
pub const COVERAGE: &str = "OCTARR_HEALER_COVERAGE";
pub const COVERAGE_AS_REQUESTED: &str = "OCTARR_HEALER_COVERAGE_AS_REQUESTED";
pub const COVERAGE_KEEP: &str = "OCTARR_HEALER_COVERAGE_KEEP";

/// What the owner wants done with aired seasons nobody monitors.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Coverage {
	/// Monitor them, rather than only report them. Off unless the owner turns it on.
	pub all_aired: bool,
	/// The shows only reported, whatever the default, as `(app, series id)`.
	pub as_requested: BTreeSet<(String, i64)>,
	/// The shows whose seasons the owner chose: neither monitored nor reported.
	pub keep: BTreeSet<(String, i64)>,
}

/// The shows of a `<app>/<series id>,...` list; a part that is not one is a problem.
fn shows(value: &str, name: &str, problems: &mut Vec<String>) -> BTreeSet<(String, i64)> {
	value
		.split(',')
		.map(str::trim)
		.filter(|part| !part.is_empty())
		.filter_map(|part| {
			let show = part
				.rsplit_once('/')
				.and_then(|(app, id)| Some((app.trim().to_owned(), id.trim().parse().ok()?)))
				.filter(|(app, _): &(String, i64)| !app.is_empty());
			if show.is_none() {
				problems.push(format!(
					"{name} has a part that is not <app>/<series id>; it is left out"
				));
			}
			show
		})
		.collect()
}
pub const EARLY_IMPORT: &str = "OCTARR_HEALER_EARLY_IMPORT";
pub const IMPORT_METADATA: &str = "OCTARR_HEALER_IMPORT_METADATA";
pub const DESIRED: &str = "OCTARR_HEALER_DESIRED";
pub const WEBHOOK_URL: &str = "OCTARR_HEALER_WEBHOOK_URL";

/// The fewest characters a webhook secret may have: it is all that stands between anyone who
/// holds an API token and a refresh of every library.
pub const MIN_SECRET_CHARACTERS: usize = 24;

/// A folder of a download client and where it is seen from here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathMap {
	/// The folder as the client names it.
	pub client: String,
	/// The same folder in this process's file system.
	pub local: PathBuf,
}

/// What the import playbooks may do on their own. Every one of them records what it would do and
/// sends nothing until the owner sets its mode, and the switches keep what they turn on off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImportPolicy {
	/// The mode each import playbook follows until the owner sets one.
	pub starts_in: PlaybookMode,
	/// Whether the finished files of a pack still downloading are imported before it completes.
	pub early_import: bool,
	/// Whether a metadata provider is asked about files the mapper cannot place.
	pub metadata: bool,
}

impl Default for ImportPolicy {
	fn default() -> Self {
		Self {
			starts_in: PlaybookMode::Observe,
			early_import: false,
			metadata: false,
		}
	}
}

/// The healer's settings.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Settings {
	pub webhook_secret: Option<Secret>,
	pub vpn_apps: BTreeSet<String>,
	pub download_paths: Vec<PathMap>,
	pub sentinel: Option<PathBuf>,
	pub coverage: Coverage,
	/// What the import playbooks may do on their own.
	pub import: ImportPolicy,
	pub desired: Option<PathBuf>,
	pub webhook_url: Option<String>,
}

impl fmt::Debug for Settings {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Settings")
			.field(
				"webhook_secret",
				&self.webhook_secret.as_ref().map(|_| "***"),
			)
			.field("vpn_apps", &self.vpn_apps)
			.field("download_paths", &self.download_paths)
			.field("sentinel", &self.sentinel)
			.field("coverage", &self.coverage)
			.field("import", &self.import)
			.field("desired", &self.desired)
			.field("webhook_url", &self.webhook_url)
			.finish()
	}
}

/// The absolute path `name` gives; any other value is a problem and is left out.
fn absolute_path(env: &Env, name: &str, problems: &mut Vec<String>) -> Option<PathBuf> {
	env.get(name).and_then(|path| {
		if path.starts_with('/') {
			Some(PathBuf::from(path))
		} else {
			problems.push(format!("{name} is not an absolute path; it is left out"));
			None
		}
	})
}

/// What the owner wants done with aired seasons nobody monitors.
fn coverage(env: &Env, problems: &mut Vec<String>) -> Coverage {
	let all_aired = match env.get(COVERAGE).map(str::trim) {
		None | Some("as_requested") => false,
		Some("all_aired") => true,
		Some(_) => {
			problems.push(format!(
				"{COVERAGE} is neither all_aired nor as_requested; seasons are only reported"
			));
			false
		}
	};

	Coverage {
		all_aired,
		as_requested: env
			.get(COVERAGE_AS_REQUESTED)
			.map_or_default(|value| shows(value, COVERAGE_AS_REQUESTED, problems)),
		keep: env
			.get(COVERAGE_KEEP)
			.map_or_default(|value| shows(value, COVERAGE_KEEP, problems)),
	}
}

/// What the import playbooks may do on their own: each switch is off unless set on.
fn import_policy(env: &Env, problems: &mut Vec<String>) -> ImportPolicy {
	let mut switch = |name: &str| match env.get(name).map(str::trim) {
		None | Some("" | "off" | "0" | "false") => false,
		Some("on" | "1" | "true") => true,
		Some(_) => {
			problems.push(format!("{name} is neither on nor off; it stays off"));
			false
		}
	};

	ImportPolicy {
		early_import: switch(EARLY_IMPORT),
		metadata: switch(IMPORT_METADATA),
		..ImportPolicy::default()
	}
}

impl Settings {
	/// The settings `env` gives, and what is wrong with them, one line per problem. A problem
	/// never repeats the value it is about.
	#[must_use]
	pub fn read(env: &Env) -> (Self, Vec<String>) {
		let mut problems = Vec::new();
		let webhook_secret = env.get(WEBHOOK_SECRET).and_then(|secret| {
			if secret.chars().count() < MIN_SECRET_CHARACTERS {
				problems.push(format!(
					"{WEBHOOK_SECRET} is shorter than {MIN_SECRET_CHARACTERS} characters; the \
					 webhook route stays off"
				));
				None
			} else {
				Some(Secret::new(secret.to_owned()))
			}
		});
		let vpn_apps = env.get(VPN_APPS).map_or_default(|names| {
			names
				.split(',')
				.map(str::trim)
				.filter(|name| !name.is_empty())
				.map(str::to_owned)
				.collect()
		});
		let download_paths = env.get(DOWNLOAD_PATHS).map_or_default(|pairs| {
			pairs
				.split(';')
				.filter(|pair| !pair.trim().is_empty())
				.filter_map(|pair| match pair.split_once('=') {
					Some((client, local))
						if client.trim().starts_with('/') && local.trim().starts_with('/') =>
					{
						Some(PathMap {
							client: client.trim().trim_end_matches('/').to_owned(),
							local: PathBuf::from(local.trim()),
						})
					}
					_ => {
						problems.push(format!(
							"{DOWNLOAD_PATHS} has a pair that is not two absolute paths \
								 joined by '='; it is left out"
						));
						None
					}
				})
				.collect()
		});
		let sentinel = absolute_path(env, SENTINEL, &mut problems);
		let coverage = coverage(env, &mut problems);
		let import = import_policy(env, &mut problems);
		let desired = absolute_path(env, DESIRED, &mut problems);
		let webhook_url = env.get(WEBHOOK_URL).and_then(|url| {
			let url = url.trim();
			if (url.starts_with("http://") || url.starts_with("https://"))
				&& !url.contains(char::is_whitespace)
			{
				Some(url.trim_end_matches('/').to_owned())
			} else {
				problems.push(format!(
					"{WEBHOOK_URL} is not an http or https address; no webhook is registered"
				));
				None
			}
		});

		(
			Self {
				webhook_secret,
				vpn_apps,
				download_paths,
				sentinel,
				coverage,
				import,
				desired,
				webhook_url,
			},
			problems,
		)
	}

	/// The settings of the process's environment. Each problem goes to the log.
	#[must_use]
	pub fn from_process() -> Self {
		let (settings, problems) = Self::read(&Env::from_process());

		for problem in problems {
			log::warn(format_args!("healer: {problem}"));
		}

		settings
	}

	/// Where `path`, as a download client names it, is seen from here: the longest client
	/// folder it is in, with the rest of it under that folder's local side. `None` for a path
	/// outside every folder, or one that climbs out of it.
	#[must_use]
	pub fn local_path(&self, path: &str) -> Option<PathBuf> {
		let found = self
			.download_paths
			.iter()
			.filter(|map| {
				path == map.client
					|| path
						.strip_prefix(&map.client)
						.is_some_and(|rest| rest.starts_with('/'))
			})
			.max_by_key(|map| map.client.len())?;
		let rest = path.strip_prefix(&found.client)?.trim_start_matches('/');

		if rest.split('/').any(|part| part == "..") {
			return None;
		}

		Some(if rest.is_empty() {
			found.local.clone()
		} else {
			found.local.join(rest)
		})
	}
}

impl Settings {
	/// The local folder a download client's `save_path` is under and the steps from it to the
	/// transfer `name`, for [`crate::observe::inspect::confined`] to walk. `None` for a save path
	/// outside every folder, or one with an empty step in it: only the one separator after the
	/// folder and one at the very end are taken off, so `//` never shrinks to a single step.
	#[must_use]
	pub fn download_place(&self, save_path: &str, name: &str) -> Option<(PathBuf, Vec<String>)> {
		let under = |client: &str| {
			let client = client.strip_suffix('/').unwrap_or(client);
			let rest = save_path.strip_prefix(client)?;
			if rest.is_empty() {
				Some("")
			} else {
				rest.strip_prefix('/')
			}
		};
		let found = self
			.download_paths
			.iter()
			.filter(|map| under(&map.client).is_some())
			.max_by_key(|map| map.client.len())?;
		let rest = under(&found.client)?;
		let mut parts = Vec::new();
		if !rest.is_empty() {
			// The one separator at the end is no step; what is left must be steps, none empty
			for part in rest.strip_suffix('/').unwrap_or(rest).split('/') {
				if part.is_empty() {
					return None;
				}
				parts.push(part.to_owned());
			}
		}
		parts.push(name.to_owned());

		Some((found.local.clone(), parts))
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_save_path_with_an_empty_step_has_no_place() {
		let settings = Settings {
			download_paths: vec![PathMap {
				client: "/client/done".to_owned(),
				local: PathBuf::from("/local/done"),
			}],
			..Settings::default()
		};
		let place = |save_path: &str| settings.download_place(save_path, "Invented.Release");
		let steps = |parts: &[&str]| {
			Some((
				PathBuf::from("/local/done"),
				parts
					.iter()
					.map(|part| (*part).to_owned())
					.collect::<Vec<_>>(),
			))
		};

		assert_eq!(place("/client/done"), steps(&["Invented.Release"]));
		assert_eq!(place("/client/done/"), steps(&["Invented.Release"]));
		assert_eq!(
			place("/client/done/show"),
			steps(&["show", "Invented.Release"])
		);
		assert_eq!(
			place("/client/done/a/b/"),
			steps(&["a", "b", "Invented.Release"])
		);
		for empty in [
			"/client/done//show",
			"/client/done/a//b",
			"/client/done//",
			"/client/done/a/b//",
		] {
			assert_eq!(place(empty), None, "{empty}");
		}
		assert_eq!(place("/client/doneshow"), None);
		assert_eq!(place("/elsewhere/show"), None);
	}

	#[test]
	fn reads_every_setting_and_turns_down_the_wrong_ones() {
		let env: Env = [
			(WEBHOOK_SECRET, "tiny-xyzzy"),
			(VPN_APPS, "qbittorrent, prowlarr,,"),
			(
				DOWNLOAD_PATHS,
				"/client/done=/srv/invented/downloads;relative=/x",
			),
			(SENTINEL, "/srv/invented/media/.octarr-sentinel"),
		]
		.into_iter()
		.collect();

		let (settings, problems) = Settings::read(&env);

		assert_eq!(settings.webhook_secret, None);
		assert_eq!(
			settings.vpn_apps,
			BTreeSet::from(["prowlarr".to_owned(), "qbittorrent".to_owned()])
		);
		assert_eq!(
			settings.download_paths,
			[PathMap {
				client: "/client/done".to_owned(),
				local: PathBuf::from("/srv/invented/downloads"),
			}]
		);
		assert_eq!(
			settings.sentinel,
			Some(PathBuf::from("/srv/invented/media/.octarr-sentinel"))
		);
		assert_eq!(problems.len(), 2);
		assert!(problems.iter().all(|problem| !problem.contains("xyzzy")));
	}

	#[test]
	fn maps_a_client_path_and_refuses_one_that_climbs_out() {
		let env: Env = [(
			DOWNLOAD_PATHS,
			"/client/done=/srv/invented/dl;/client/done/tv=/srv/invented/tv",
		)]
		.into_iter()
		.collect();

		let (settings, _) = Settings::read(&env);

		assert_eq!(
			settings.local_path("/client/done/complete/Show"),
			Some(PathBuf::from("/srv/invented/dl/complete/Show"))
		);
		assert_eq!(
			settings.local_path("/client/done/tv/Show"),
			Some(PathBuf::from("/srv/invented/tv/Show"))
		);
		assert_eq!(settings.local_path("/client/donex/Show"), None);
		assert_eq!(settings.local_path("/client/done/../etc"), None);
		assert_eq!(settings.local_path("/elsewhere"), None);
	}

	#[test]
	fn debug_masks_the_secret() {
		let settings = Settings {
			webhook_secret: Some(Secret::new("a-secret-long-enough-for-the-rule".to_owned())),
			..Settings::default()
		};

		assert!(!format!("{settings:?}").contains("a-secret"));
	}

	#[test]
	fn coverage_only_reports_until_the_owner_asks_for_every_aired_season() {
		let unset = Settings::read(&Env::default()).0;
		let env: Env = [
			(COVERAGE, "all_aired"),
			(COVERAGE_AS_REQUESTED, "shows/7, shows/x, /3"),
			(COVERAGE_KEEP, "shows/9"),
		]
		.into_iter()
		.collect();

		let (set, problems) = Settings::read(&env);

		assert!(!unset.coverage.all_aired);
		assert!(set.coverage.all_aired);
		assert_eq!(
			set.coverage.as_requested,
			BTreeSet::from([("shows".to_owned(), 7)])
		);
		assert_eq!(set.coverage.keep, BTreeSet::from([("shows".to_owned(), 9)]));
		assert_eq!(problems.len(), 2);
	}
}
