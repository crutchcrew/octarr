//! The small types every outcome check shares.

use std::fmt;
use std::time::Duration;

/// A season and episode number, as the arr or the media server numbers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EpisodeNumber {
	pub season: u32,
	pub episode: u32,
}

impl EpisodeNumber {
	#[must_use]
	pub const fn new(season: u32, episode: u32) -> Self {
		Self { season, episode }
	}
}

impl fmt::Display for EpisodeNumber {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "S{:02}E{:02}", self.season, self.episode)
	}
}

/// A metadata provider whose id a title can carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Provider {
	Tvdb,
	Tmdb,
	Imdb,
}

/// The ids a title carries at the metadata providers. For an episode these are the ids of its
/// series, for a movie the movie's own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct ProviderIds {
	pub tvdb: Option<u64>,
	pub tmdb: Option<u64>,
	pub imdb: Option<String>,
}

impl ProviderIds {
	/// The providers both sides name, each with a different id. A provider only one side knows
	/// is no conflict: the media server often fills in fewer ids than the arr.
	#[must_use]
	pub fn conflicts(&self, other: &Self) -> Vec<Provider> {
		let mut conflicts = Vec::new();
		if matches!((self.tvdb, other.tvdb), (Some(a), Some(b)) if a != b) {
			conflicts.push(Provider::Tvdb);
		}
		if matches!((self.tmdb, other.tmdb), (Some(a), Some(b)) if a != b) {
			conflicts.push(Provider::Tmdb);
		}
		if let (Some(a), Some(b)) = (&self.imdb, &other.imdb)
			&& !a.trim().eq_ignore_ascii_case(b.trim())
		{
			conflicts.push(Provider::Imdb);
		}
		conflicts
	}

	/// Whether the two name at least one provider with the same id.
	#[must_use]
	pub fn shares_any(&self, other: &Self) -> bool {
		matches!((self.tvdb, other.tvdb), (Some(a), Some(b)) if a == b)
			|| matches!((self.tmdb, other.tmdb), (Some(a), Some(b)) if a == b)
			|| matches!(
				(&self.imdb, &other.imdb),
				(Some(a), Some(b)) if a.trim().eq_ignore_ascii_case(b.trim())
			)
	}
}

/// The info hash of a transfer, as lowercase hex.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TransferHash(String);

impl TransferHash {
	/// A hash written as hex digits in either case: 40 for a v1 hash, 64 for a v2 hash.
	#[must_use]
	pub fn parse(raw: &str) -> Option<Self> {
		let raw = raw.trim();
		(matches!(raw.len(), 40 | 64) && raw.bytes().all(|byte| byte.is_ascii_hexdigit()))
			.then(|| Self(raw.to_ascii_lowercase()))
	}

	#[must_use]
	pub fn as_str(&self) -> &str {
		&self.0
	}
}

impl fmt::Display for TransferHash {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(&self.0)
	}
}

/// Where one app's paths sit in another's view of the same disk.
///
/// The arr and the media server usually mount the library at different places, so a path from
/// one has to be moved under the other's prefix before the two can be compared.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PathMap {
	prefixes: Vec<(String, String)>,
}

impl PathMap {
	#[must_use]
	pub fn new() -> Self {
		Self::default()
	}

	/// The map with one more prefix: a path under `from` is read as the same path under `to`.
	#[must_use]
	pub fn with(mut self, from: &str, to: &str) -> Self {
		self.prefixes
			.push((normalize_path(from), normalize_path(to)));
		self
	}

	/// The path as the other side sees it. The longest prefix that ends at a path boundary
	/// wins; a path under no prefix only has its separators tidied.
	#[must_use]
	pub fn translate(&self, path: &str) -> String {
		let path = normalize_path(path);
		let best = self
			.prefixes
			.iter()
			.filter_map(|(from, to)| {
				let rest = path.strip_prefix(from.as_str())?;
				(rest.is_empty() || rest.starts_with('/') || from.ends_with('/')).then_some((
					from.len(),
					to,
					rest,
				))
			})
			.max_by_key(|(length, _, _)| *length);

		match best {
			Some((_, to, rest)) => normalize_path(&format!("{to}/{rest}")),
			None => path,
		}
	}
}

/// A path with forward slashes, no doubled separators and no trailing one.
pub(crate) fn normalize_path(path: &str) -> String {
	let mut normalized = String::with_capacity(path.len());
	for character in path.trim().chars() {
		let character = if character == '\\' { '/' } else { character };
		if !(character == '/' && normalized.ends_with('/')) {
			normalized.push(character);
		}
	}
	if normalized.len() > 1 && normalized.ends_with('/') {
		normalized.pop();
	}
	normalized
}

/// The last component of a path.
pub(crate) fn file_name(path: &str) -> &str {
	path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// A file name without its last extension.
pub(crate) fn stem(name: &str) -> &str {
	name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

/// The last extension of a file name, lowercase, without the dot.
pub(crate) fn extension(name: &str) -> String {
	name.rsplit_once('.')
		.map_or_else(String::new, |(_, extension)| extension.to_ascii_lowercase())
}

/// Whether a file name is a video container.
pub(crate) fn is_video(name: &str) -> bool {
	matches!(
		extension(name).as_str(),
		"mkv" | "mp4" | "m4v" | "avi" | "ts" | "m2ts" | "webm" | "mov" | "wmv" | "mpg" | "mpeg"
	)
}

/// A duration as a person reads it: minutes under two hours, hours under two days, else days.
pub(crate) fn human_duration(duration: Duration) -> String {
	let minutes = duration.as_secs() / 60;
	match minutes {
		0..120 => format!("{minutes} min"),
		120..2880 => format!("{} h", minutes / 60),
		_ => format!("{} d", minutes / 1440),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn conflicts_need_both_sides() {
		let arr = ProviderIds {
			tvdb: Some(700_001),
			tmdb: None,
			imdb: Some("tt0900001".to_owned()),
		};
		let server = ProviderIds {
			tvdb: Some(700_002),
			tmdb: Some(5),
			imdb: Some("TT0900001".to_owned()),
		};

		assert_eq!(arr.conflicts(&server), [Provider::Tvdb]);
		assert!(arr.shares_any(&server));
		assert_eq!(arr.conflicts(&ProviderIds::default()), []);
	}

	#[test]
	fn hashes_are_hex_of_a_known_length() {
		let upper = "ABCDEF0123456789ABCDEF0123456789ABCDEF01";

		assert_eq!(
			TransferHash::parse(upper).map(|hash| hash.to_string()),
			Some(upper.to_ascii_lowercase())
		);
		assert!(TransferHash::parse(&"a".repeat(64)).is_some());
		assert!(TransferHash::parse(&"a".repeat(41)).is_none());
		assert!(TransferHash::parse(&"g".repeat(40)).is_none());
	}

	#[test]
	fn the_longest_prefix_at_a_boundary_wins() {
		let map = PathMap::new()
			.with("/vol/store", "/mnt/lib")
			.with("/vol/store/shows", "/tv/");

		assert_eq!(map.translate("/vol/store/shows/A/x.mkv"), "/tv/A/x.mkv");
		assert_eq!(
			map.translate("/vol/store/films/x.mkv"),
			"/mnt/lib/films/x.mkv"
		);
		assert_eq!(map.translate("/vol/storebox/x.mkv"), "/vol/storebox/x.mkv");
		assert_eq!(map.translate("C:\\lib\\\\x.mkv"), "C:/lib/x.mkv");
	}

	#[test]
	fn names_split_into_parts() {
		assert_eq!(file_name("/a/b/Some.File.en.srt"), "Some.File.en.srt");
		assert_eq!(stem("c.d.mkv"), "c.d");
		assert_eq!(extension("C.MKV"), "mkv");
		assert!(is_video("x.M2TS"));
		assert!(!is_video("x.nfo"));
		assert_eq!(human_duration(Duration::from_mins(40)), "40 min");
		assert_eq!(human_duration(Duration::from_hours(5)), "5 h");
		assert_eq!(human_duration(Duration::from_hours(72)), "3 d");
	}
}
