//! The app that sent a message, and where the message was read.

use std::fmt;
use std::str::FromStr;

/// The app a message comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum App {
	/// Sonarr, which speaks of series and episodes.
	Sonarr,
	/// Radarr, which speaks of movies.
	Radarr,
}

impl App {
	/// The name the app is stored and shown under.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Sonarr => "sonarr",
			Self::Radarr => "radarr",
		}
	}
}

impl fmt::Display for App {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.as_str())
	}
}

/// The version of an app, as the app reports it: `4.0.20.3012`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AppVersion {
	/// The major version. The wording of messages is taken to change only with it.
	pub major: u32,
	/// The minor version.
	pub minor: u32,
	/// The patch version.
	pub patch: u32,
	/// The build number.
	pub build: u32,
}

impl AppVersion {
	/// The version with these four parts.
	#[must_use]
	pub const fn new(major: u32, minor: u32, patch: u32, build: u32) -> Self {
		Self {
			major,
			minor,
			patch,
			build,
		}
	}
}

impl fmt::Display for AppVersion {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		let Self {
			major,
			minor,
			patch,
			build,
		} = self;
		write!(f, "{major}.{minor}.{patch}.{build}")
	}
}

/// A string that is not the version of an app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidVersion;

impl fmt::Display for InvalidVersion {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("an app version is one to four numbers separated by dots, such as 4.0.20.3012")
	}
}

impl std::error::Error for InvalidVersion {}

impl FromStr for AppVersion {
	type Err = InvalidVersion;

	/// Reads `4`, `4.0`, `4.0.20` or `4.0.20.3012`. Parts left out count as zero.
	fn from_str(version: &str) -> Result<Self, Self::Err> {
		let mut parts = [0_u32; 4];
		let mut given = version.trim().split('.');
		for part in &mut parts {
			match given.next() {
				Some(digits) => *part = number(digits)?,
				None => break,
			}
		}
		let [major, minor, patch, build] = parts;
		if given.next().is_some() || version.trim().is_empty() {
			return Err(InvalidVersion);
		}
		Ok(Self::new(major, minor, patch, build))
	}
}

/// One part of a version: digits and nothing else, so no sign and no space.
fn number(digits: &str) -> Result<u32, InvalidVersion> {
	if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
		return Err(InvalidVersion);
	}
	digits.parse().map_err(|_| InvalidVersion)
}

/// Where a message was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Source {
	/// A status message on a row of the app's queue.
	QueueStatus,
	/// A reason the app gave for rejecting a release in a search result.
	ReleaseRejection,
	/// A reason the app gave for not importing a file, in an import preview.
	ImportRejection,
	/// The message of a line in the app's log.
	LogLine,
}

impl Source {
	/// The name the source is stored and shown under.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::QueueStatus => "queue_status",
			Self::ReleaseRejection => "release_rejection",
			Self::ImportRejection => "import_rejection",
			Self::LogLine => "log_line",
		}
	}
}

impl fmt::Display for Source {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.as_str())
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_version_reads_from_one_to_four_numbers() {
		let cases = [
			("4", Ok(AppVersion::new(4, 0, 0, 0))),
			("4.0", Ok(AppVersion::new(4, 0, 0, 0))),
			("4.0.20", Ok(AppVersion::new(4, 0, 20, 0))),
			("4.0.20.3012", Ok(AppVersion::new(4, 0, 20, 3012))),
			(" 7.0.3.10912\n", Ok(AppVersion::new(7, 0, 3, 10912))),
			("", Err(InvalidVersion)),
			("   ", Err(InvalidVersion)),
			("v4.0", Err(InvalidVersion)),
			("4..0", Err(InvalidVersion)),
			("4.0.20.3012.1", Err(InvalidVersion)),
			("4.0.-1", Err(InvalidVersion)),
			("+4.0", Err(InvalidVersion)),
			("4. 0", Err(InvalidVersion)),
			("4.0.99999999999", Err(InvalidVersion)),
			("four", Err(InvalidVersion)),
		];
		for (text, expected) in cases {
			assert_eq!(text.parse::<AppVersion>(), expected, "{text:?}");
		}
	}

	#[test]
	fn a_version_prints_the_way_the_app_reports_it() {
		let version = AppVersion::new(4, 0, 20, 3012);

		let printed = version.to_string();

		assert_eq!(printed, "4.0.20.3012");
		assert_eq!(printed.parse(), Ok(version));
	}

	#[test]
	fn versions_order_by_their_parts() {
		let mut versions = [
			AppVersion::new(5, 0, 0, 0),
			AppVersion::new(4, 0, 20, 3012),
			AppVersion::new(4, 1, 0, 0),
			AppVersion::new(4, 0, 20, 12),
		];

		versions.sort();

		assert_eq!(
			versions.map(|version| version.to_string()),
			["4.0.20.12", "4.0.20.3012", "4.1.0.0", "5.0.0.0"]
		);
	}
}
