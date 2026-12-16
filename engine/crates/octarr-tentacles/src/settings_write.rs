//! The words the settings writes of Sonarr, Radarr, Seerr and Jellyfin share with the action
//! kernel: the operation a playbook declares, and the kind of thing its permit is aimed at.
//!
//! A permit names an operation and a target. These names are what a playbook registers with and
//! what the tentacles spend under, so a permit to change a setting never moves a series, and one
//! for one indexer never reaches another.

use std::fmt;

/// The operations of the settings writes.
pub mod operation {
	/// Replace one config section of Sonarr or Radarr.
	pub const SET_CONFIG: &str = "set_config";
	/// Replace one indexer of Sonarr or Radarr.
	pub const UPDATE_INDEXER: &str = "update_indexer";
	/// Add an indexer to Sonarr or Radarr.
	pub const CREATE_INDEXER: &str = "create_indexer";
	/// Put a series or a movie on another quality profile.
	pub const MOVE_TO_PROFILE: &str = "move_to_profile";
	/// Add octarr's webhook to Sonarr or Radarr.
	pub const REGISTER_WEBHOOK: &str = "register_webhook";
	/// Change the defaults of one of Seerr's servers.
	pub const SET_SERVER_DEFAULTS: &str = "set_server_defaults";
	/// Replace the options of one Jellyfin library.
	pub const SET_LIBRARY_OPTIONS: &str = "set_library_options";
	/// Replace one Jellyfin user's configuration.
	pub const SET_USER_CONFIGURATION: &str = "set_user_configuration";
	/// Grab one release a search of Sonarr or Radarr offered.
	pub const GRAB_RELEASE: &str = "grab_release";
}

/// The kinds of thing a settings write is aimed at.
pub mod target {
	/// A config section; its id is the section's name.
	pub const CONFIG: &str = "config";
	/// An indexer; its id is the app's id for it, or its name when it is to be created.
	pub const INDEXER: &str = "indexer";
	/// A series of Sonarr.
	pub const SERIES: &str = "series";
	/// A movie of Radarr.
	pub const MOVIE: &str = "movie";
	/// A webhook; its id is the name it is registered under.
	pub const WEBHOOK: &str = "webhook";
	/// One of Seerr's servers, as `<app>:<id>`.
	pub const SERVER: &str = "server";
	/// A Jellyfin library, by its item id.
	pub const LIBRARY: &str = "library";
	/// A Jellyfin user, by id.
	pub const USER: &str = "user";
	/// A release a search offered, by its guid.
	pub const RELEASE: &str = "release";
}

/// A config section of Sonarr and Radarr, as their API names it under `/api/v3/config/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ConfigSection {
	/// How files are handled: the recycle bin, propers and repacks.
	MediaManagement,
	/// How finished downloads are handled.
	DownloadClient,
	/// What applies to every indexer.
	Indexer,
}

impl ConfigSection {
	/// Every section.
	pub const ALL: [Self; 3] = [Self::MediaManagement, Self::DownloadClient, Self::Indexer];

	/// The section's name in the path.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::MediaManagement => "mediamanagement",
			Self::DownloadClient => "downloadclient",
			Self::Indexer => "indexer",
		}
	}
}

impl fmt::Display for ConfigSection {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.as_str())
	}
}

/// One request's spend from `permit`: `operation`, at the app `client` belongs to, aimed at the
/// thing of `kind` called `id`. Refused before anything is built.
pub(crate) fn spend(
	permit: &octarr_core::actions::WritePermit,
	operation: &str,
	client: &crate::http::Client,
	(kind, id): (&str, &str),
) -> Result<octarr_core::actions::WriteSpend, crate::http::Error> {
	permit
		.take(operation, &client.id().instance, (kind, id))
		.map_err(|refusal| crate::http::Error::Invalid(refusal.as_str()))
}

/// The same check as [`spend`], spending nothing: for a write that reads the record first, so a
/// permit that would be refused sends nothing at all.
pub(crate) fn may_spend(
	permit: &octarr_core::actions::WritePermit,
	operation: &str,
	client: &crate::http::Client,
	(kind, id): (&str, &str),
) -> Result<(), crate::http::Error> {
	permit
		.check(operation, &client.id().instance, (kind, id))
		.map_err(|refusal| crate::http::Error::Invalid(refusal.as_str()))
}
