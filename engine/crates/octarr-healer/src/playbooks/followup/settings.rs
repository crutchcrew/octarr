//! The settings of the checks after import, from `OCTARR_HEALER_*` variables. Each is optional,
//! and one that is set wrong is left out with a log line.
//!
//! - `OCTARR_HEALER_IMPORT_HOOK_URL`: where each import is posted, so an outside tool such as a
//!   subtitle extractor hears of the file at once. An `http` or `https` address with no user,
//!   password or fragment in it, on a host that is not link-local or a cloud metadata service.
//!   A listener on this machine or the local network is fine. Without it nothing is posted.
//! - `OCTARR_HEALER_IMPORT_HOOK_TOKEN`: sent as `Authorization: Bearer <token>` to that address.
//! - `OCTARR_HEALER_LIBRARY_PATHS`: where the arrs' library folders are seen from here, as
//!   `arr=local` pairs separated by `;`. A file under none of them is not looked at on disk.
//! - `OCTARR_HEALER_MEDIA_PATHS`: where the media server sees the arrs' folders, as
//!   `arr=media` pairs separated by `;`. Without one, both see the same paths.
//! - `OCTARR_HEALER_HOME_LANGUAGE`: the language the household reads, as a two- or three-letter
//!   code; English when unset.

use std::fmt;
use std::net::IpAddr;
use std::path::PathBuf;

use octarr_core::config::{Env, Secret};
use octarr_core::log;
use url::Url;

use crate::media::{Language, LanguageCode, LanguageSource};
use crate::outcomes::PathMap;

pub const IMPORT_HOOK_URL: &str = "OCTARR_HEALER_IMPORT_HOOK_URL";
pub const IMPORT_HOOK_TOKEN: &str = "OCTARR_HEALER_IMPORT_HOOK_TOKEN";
pub const LIBRARY_PATHS: &str = "OCTARR_HEALER_LIBRARY_PATHS";
pub const MEDIA_PATHS: &str = "OCTARR_HEALER_MEDIA_PATHS";
pub const HOME_LANGUAGE: &str = "OCTARR_HEALER_HOME_LANGUAGE";

/// Where the import hook posts, and with what.
#[derive(Clone, PartialEq, Eq)]
pub struct HookTarget {
	pub url: Url,
	pub token: Option<Secret>,
}

impl fmt::Debug for HookTarget {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		// The address can name an inside host; the log only needs to know there is one
		f.debug_struct("HookTarget")
			.field("scheme", &self.url.scheme())
			.field("token", &self.token.as_ref().map(|_| "***"))
			.finish()
	}
}

/// A folder of an arr and where it is seen from here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFolder {
	pub arr: String,
	pub local: PathBuf,
}

/// The settings of the checks after import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutcomeSettings {
	pub hook: Option<HookTarget>,
	pub library_paths: Vec<LocalFolder>,
	/// From the arrs' paths to the media server's.
	pub media_paths: PathMap,
	pub home_language: LanguageCode,
}

impl Default for OutcomeSettings {
	fn default() -> Self {
		Self {
			hook: None,
			library_paths: Vec::new(),
			media_paths: PathMap::new(),
			home_language: english(),
		}
	}
}

fn english() -> LanguageCode {
	LanguageCode::new("eng").unwrap_or(LanguageCode::UNDETERMINED)
}

/// Why an import hook's address is refused, without repeating it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookUrlError {
	NotAnAddress,
	Scheme,
	Credentials,
	Fragment,
	NoHost,
	/// A link-local, unspecified, multicast or metadata address.
	Forbidden,
}

impl fmt::Display for HookUrlError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(match self {
			Self::NotAnAddress => "is not an address",
			Self::Scheme => "is not an http or https address",
			Self::Credentials => "carries a user or a password; use the token instead",
			Self::Fragment => "carries a fragment",
			Self::NoHost => "names no host",
			Self::Forbidden => "names a link-local, multicast or metadata address",
		})
	}
}

impl std::error::Error for HookUrlError {}

/// The import hook's address, checked: `http` or `https`, a host, and nothing that could carry a
/// credential where a log line could show it.
///
/// # Errors
///
/// [`HookUrlError`] for anything else.
pub fn hook_url(raw: &str) -> Result<Url, HookUrlError> {
	let url = Url::parse(raw.trim()).map_err(|_| HookUrlError::NotAnAddress)?;

	if !matches!(url.scheme(), "http" | "https") {
		return Err(HookUrlError::Scheme);
	}

	if !url.username().is_empty() || url.password().is_some() {
		return Err(HookUrlError::Credentials);
	}

	if url.fragment().is_some() {
		return Err(HookUrlError::Fragment);
	}

	match url.host() {
		None | Some(url::Host::Domain("")) => return Err(HookUrlError::NoHost),
		Some(url::Host::Domain(name)) if metadata_host(name) => {
			return Err(HookUrlError::Forbidden);
		}
		Some(url::Host::Ipv4(ip)) if !allowed_address(IpAddr::V4(ip)) => {
			return Err(HookUrlError::Forbidden);
		}
		Some(url::Host::Ipv6(ip)) if !allowed_address(IpAddr::V6(ip)) => {
			return Err(HookUrlError::Forbidden);
		}
		Some(_) => {}
	}

	Ok(url)
}

/// Whether `name` is a cloud metadata service's own name.
fn metadata_host(name: &str) -> bool {
	let name = name.trim_end_matches('.').to_ascii_lowercase();
	name == "metadata" || name == "metadata.google.internal" || name.ends_with(".metadata")
}

/// Whether the hook may post to `ip`: anything but an unspecified, link-local, multicast or
/// broadcast address, or a cloud metadata service's. Loopback and the local network are the
/// owner's own listeners and are allowed.
#[must_use]
pub fn allowed_address(ip: IpAddr) -> bool {
	let ip = match ip {
		IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
		IpAddr::V4(_) => ip,
	};
	match ip {
		IpAddr::V4(v4) => {
			!(v4.is_unspecified()
				|| v4.is_link_local()
				|| v4.is_multicast()
				|| v4.is_broadcast()
				// A cloud metadata service outside the link-local range
				|| v4.octets() == [100, 100, 100, 200])
		}
		IpAddr::V6(v6) => {
			let first = v6.segments()[0];
			!(v6.is_unspecified()
				|| v6.is_multicast()
				|| (first & 0xffc0) == 0xfe80
				// A cloud metadata service's IPv6 address
				|| v6.segments() == [0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254])
		}
	}
}

/// `pairs` of absolute paths joined by `=` and separated by `;`, each read by `pair`. A pair that
/// is not two absolute paths is a problem.
fn pairs<T>(
	name: &str,
	value: Option<&str>,
	problems: &mut Vec<String>,
	pair: impl Fn(&str, &str) -> T,
) -> Vec<T> {
	value.map_or_else(Vec::new, |value| {
		value
			.split(';')
			.filter(|item| !item.trim().is_empty())
			.filter_map(|item| match item.split_once('=') {
				Some((from, to)) if from.trim().starts_with('/') && to.trim().starts_with('/') => {
					Some(pair(from.trim().trim_end_matches('/'), to.trim()))
				}
				_ => {
					problems.push(format!(
						"{name} has a pair that is not two absolute paths joined by '='; it is \
						 left out"
					));
					None
				}
			})
			.collect()
	})
}

impl OutcomeSettings {
	/// The settings `env` gives, and what is wrong with them, one line per problem. A problem
	/// never repeats the value it is about.
	#[must_use]
	pub fn read(env: &Env) -> (Self, Vec<String>) {
		let mut problems = Vec::new();
		let token = env
			.get(IMPORT_HOOK_TOKEN)
			.map(|token| Secret::new(token.trim().to_owned()));
		let hook = env
			.get(IMPORT_HOOK_URL)
			.and_then(|raw| match hook_url(raw) {
				Ok(url) => Some(HookTarget {
					url,
					token: token.clone(),
				}),
				Err(error) => {
					problems.push(format!(
						"{IMPORT_HOOK_URL} {error}; nothing is posted after an import"
					));
					None
				}
			});

		if hook.is_none() && token.is_some() && env.get(IMPORT_HOOK_URL).is_none() {
			problems.push(format!(
				"{IMPORT_HOOK_TOKEN} is set without {IMPORT_HOOK_URL}; it is not used"
			));
		}

		let library_paths = pairs(
			LIBRARY_PATHS,
			env.get(LIBRARY_PATHS),
			&mut problems,
			|arr, local| LocalFolder {
				arr: arr.to_owned(),
				local: PathBuf::from(local),
			},
		);
		let media_paths = pairs(
			MEDIA_PATHS,
			env.get(MEDIA_PATHS),
			&mut problems,
			|arr, media| (arr.to_owned(), media.to_owned()),
		)
		.into_iter()
		.fold(PathMap::new(), |map, (arr, media)| map.with(&arr, &media));
		let home_language = env.get(HOME_LANGUAGE).map_or_else(english, |raw| {
			Language::new(raw, LanguageSource::Iso639)
				.code
				.filter(|code| *code != LanguageCode::UNDETERMINED)
				.unwrap_or_else(|| {
					problems.push(format!(
						"{HOME_LANGUAGE} is not a language code; English is used"
					));
					english()
				})
		});

		(
			Self {
				hook,
				library_paths,
				media_paths,
				home_language,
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

	/// Where the arr's `path` is seen from here, once every link in it is followed, and only when
	/// it is a file that stays inside its library folder that way too.
	///
	/// # Errors
	///
	/// Says why not, without the path.
	pub fn contained_path(&self, path: &str) -> Result<PathBuf, &'static str> {
		let found = self
			.library_paths
			.iter()
			.filter(|folder| {
				path.strip_prefix(&folder.arr)
					.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
			})
			.max_by_key(|folder| folder.arr.len())
			.ok_or("the file is under no library folder")?;
		let local = self
			.local_path(path)
			.ok_or("the file is under no library folder")?;
		let root =
			std::fs::canonicalize(&found.local).map_err(|_| "the library folder can't be read")?;
		let real = std::fs::canonicalize(&local).map_err(|_| "the file can't be found")?;
		if !real.starts_with(&root) {
			return Err("the file leads out of its library folder");
		}
		if !std::fs::metadata(&real).is_ok_and(|metadata| metadata.is_file()) {
			return Err("the path is not a file");
		}

		Ok(real)
	}

	/// Where the arr's `path` is seen from here: under the longest library folder it is in.
	/// `None` for a path outside every folder, or one that climbs out of it.
	#[must_use]
	pub fn local_path(&self, path: &str) -> Option<PathBuf> {
		let found = self
			.library_paths
			.iter()
			.filter(|folder| {
				path.strip_prefix(&folder.arr)
					.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
			})
			.max_by_key(|folder| folder.arr.len())?;
		let rest = path.strip_prefix(&found.arr)?.trim_start_matches('/');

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

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn reads_every_setting_and_says_what_is_wrong_without_repeating_it() {
		let env: Env = [
			(IMPORT_HOOK_URL, "http://extractor.invalid:9000/imported"),
			(IMPORT_HOOK_TOKEN, "a-token-for-the-hook"),
			(LIBRARY_PATHS, "/tv=/mnt/tv;/movies=/mnt/movies;nonsense"),
			(MEDIA_PATHS, "/tv=/data/tv"),
			(HOME_LANGUAGE, "de"),
		]
		.into_iter()
		.collect();

		let (settings, problems) = OutcomeSettings::read(&env);

		assert_eq!(
			settings.hook.as_ref().map(|hook| hook.url.as_str()),
			Some("http://extractor.invalid:9000/imported")
		);
		assert_eq!(settings.library_paths.len(), 2);
		assert_eq!(
			settings.media_paths.translate("/tv/A/x.mkv"),
			"/data/tv/A/x.mkv"
		);
		assert_eq!(settings.home_language.as_str(), "deu");
		assert_eq!(problems.len(), 1);
		assert!(!problems[0].contains("nonsense"));
		assert!(!format!("{settings:?}").contains("a-token-for-the-hook"));
	}

	#[test]
	fn a_hook_address_with_credentials_or_another_scheme_is_refused() {
		assert_eq!(
			hook_url("http://user:pass@extractor.invalid/"),
			Err(HookUrlError::Credentials)
		);
		assert_eq!(hook_url("file:///etc/passwd"), Err(HookUrlError::Scheme));
		assert_eq!(
			hook_url("https://extractor.invalid/#x"),
			Err(HookUrlError::Fragment)
		);
		assert_eq!(hook_url("not an address"), Err(HookUrlError::NotAnAddress));
		assert!(hook_url("https://extractor.invalid/hook").is_ok());
		assert_eq!(
			hook_url("gopher://extractor.invalid/"),
			Err(HookUrlError::Scheme)
		);

		let env: Env = [(IMPORT_HOOK_URL, "ftp://secret-host.invalid/")]
			.into_iter()
			.collect();
		let (settings, problems) = OutcomeSettings::read(&env);

		assert_eq!(settings.hook, None);
		assert!(!problems.join(" ").contains("secret-host"));
	}

	#[test]
	fn a_library_path_is_seen_under_the_longest_folder_and_never_above_it() {
		let env: Env = [(LIBRARY_PATHS, "/media=/mnt/a;/media/tv=/mnt/b")]
			.into_iter()
			.collect();
		let (settings, _) = OutcomeSettings::read(&env);

		assert_eq!(
			settings.local_path("/media/tv/Show/x.mkv"),
			Some(PathBuf::from("/mnt/b/Show/x.mkv"))
		);
		assert_eq!(
			settings.local_path("/media/film.mkv"),
			Some(PathBuf::from("/mnt/a/film.mkv"))
		);
		assert_eq!(settings.local_path("/media/tv/../../etc"), None);
		assert_eq!(settings.local_path("/elsewhere/x.mkv"), None);
		assert_eq!(settings.local_path("/mediatv/x.mkv"), None);
	}

	#[test]
	fn a_hook_on_a_link_local_or_metadata_address_is_refused_and_a_local_listener_is_not() {
		for refused in [
			"http://169.254.169.254/latest/meta-data/",
			"http://[fe80::1]/hook",
			"http://[::ffff:169.254.169.254]/hook",
			"http://0.0.0.0:9000/hook",
			"http://224.0.0.1/hook",
			"http://100.100.100.200/hook",
			"http://[fd00:ec2::254]/hook",
			"http://metadata.google.internal/hook",
			"http://Metadata./hook",
		] {
			assert_eq!(hook_url(refused), Err(HookUrlError::Forbidden), "{refused}");
		}
		for allowed in [
			"http://127.0.0.1:9000/imported",
			"http://[::1]:9000/imported",
			"http://localhost:9000/imported",
			"http://10.1.2.3/imported",
			"https://192.168.1.20/imported",
			"http://extractor.lan:8080/imported",
		] {
			assert!(hook_url(allowed).is_ok(), "{allowed}");
		}
	}

	#[test]
	fn a_hook_path_has_to_stay_inside_its_library_folder() -> Result<(), Box<dyn std::error::Error>>
	{
		let stamp = std::time::SystemTime::now()
			.duration_since(std::time::UNIX_EPOCH)
			.unwrap_or_default()
			.as_nanos();
		let base = std::env::temp_dir().join(format!("octarr-hook-root-{stamp}"));
		let library = base.join("library");
		let outside = base.join("outside");
		std::fs::create_dir_all(library.join("Show"))?;
		std::fs::create_dir_all(&outside)?;
		std::fs::write(library.join("Show/one.mkv"), b"x")?;
		std::fs::write(outside.join("secret.mkv"), b"x")?;
		std::os::unix::fs::symlink(outside.join("secret.mkv"), library.join("Show/two.mkv"))?;
		std::os::unix::fs::symlink(&outside, library.join("Elsewhere"))?;
		let settings = OutcomeSettings {
			library_paths: vec![LocalFolder {
				arr: "/tv".to_owned(),
				local: library.clone(),
			}],
			..OutcomeSettings::default()
		};

		let inside = settings.contained_path("/tv/Show/one.mkv");
		let linked_out = settings.contained_path("/tv/Show/two.mkv");
		let folder_out = settings.contained_path("/tv/Elsewhere/secret.mkv");
		let climbing = settings.contained_path("/tv/Show/../../outside/secret.mkv");
		let unmapped = settings.contained_path("/movies/film.mkv");
		let folder = settings.contained_path("/tv/Show");
		let expected = std::fs::canonicalize(&library).map(|root| root.join("Show/one.mkv"));
		let _ = std::fs::remove_dir_all(&base);

		assert_eq!(inside?, expected?);
		assert_eq!(linked_out, Err("the file leads out of its library folder"));
		assert_eq!(folder_out, Err("the file leads out of its library folder"));
		assert!(climbing.is_err());
		assert_eq!(unmapped, Err("the file is under no library folder"));
		assert_eq!(folder, Err("the path is not a file"));
		Ok(())
	}
}
