//! The Sonarr tentacle: reads of the library, the queue and the commands, over API v3.
//!
//! Sonarr 3 and Sonarr 4 both serve API v3, and every path and field here was checked against
//! the OpenAPI file in Sonarr's source. The tentacle only reads: it has no method that takes a
//! `WritePermit`, so it cannot change anything in Sonarr.
//!
//! This is the tentacle to copy for a new app:
//!
//! - `models.rs` holds the app's records, with tolerant enums and optional fields.
//! - [`Sonarr`] holds a [`Base`] and one [`Cache`] per list that more than one service reads.
//! - [`Contract`] says how to read the app's version and what versions fit.
//! - [`Tentacle`] hands its three methods to the [`Base`].
//!
//! What Sonarr has in common with Radarr and Prowlarr (the credential, the paging envelope, the
//! records they write in one shape) is in the crate's `arr` module. A tentacle for an app outside
//! that family builds its own caches from [`Cache::new`].

mod models;
#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use crate::arr;
use crate::cache::{Cache, Subscription};
use crate::contract::{Contract, Drift, VersionRange};
use crate::health::{Base, Health, Kind, Tentacle, TentacleId};
use crate::http::{Connector, Error, Request, Secret, Settings};
use crate::paging::{Paged, Walk};
use crate::{BoxFuture, Instant};

pub use crate::arr::{
	Command, CommandResult, CommandStatus, CommandTrigger, DownloadProtocol, MediaInfo, Quality,
	QualityModel, QualityProfile, QualityProfileItem, QueueStatus, RootFolder, StatusMessage,
	SystemStatus, Tag, TrackedDownloadState, TrackedDownloadStatus,
};
pub use models::{
	Episode, EpisodeFile, MediaManagementConfig, QueueItem, Season, SeasonStatistics, Series,
	SeriesStatistics, SeriesStatus, SeriesType,
};

/// The versions of Sonarr that serve the API this tentacle was written for.
const VERSIONS: VersionRange = VersionRange {
	min: &[3],
	below: &[5],
};

/// The name Sonarr gives itself in `system/status`.
const APP_NAME: &str = "Sonarr";

/// The queue, with the downloads Sonarr could not match to a series: a stuck download is often
/// one of those. Sorted by a key that does not change while a download runs, so pages hold still.
const QUEUE_QUERY: &[(&str, &str)] = &[
	("sortKey", "added"),
	("sortDirection", "ascending"),
	("includeUnknownSeriesItems", "true"),
];

/// The monitored episodes that have aired and have no file, oldest first.
const MISSING_QUERY: &[(&str, &str)] = &[
	("sortKey", "episodes.airDateUtc"),
	("sortDirection", "ascending"),
	("monitored", "true"),
];

/// How long the tentacle keeps what it read, and how it walks the paged lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
	/// How long the queue stays fresh. It changes while downloads run.
	pub queue_ttl: Duration,
	/// How long series, episodes, episode files, missing episodes and quality profiles stay
	/// fresh. They change when something is imported or edited.
	pub library_ttl: Duration,
	/// How the queue and the missing episodes are walked.
	pub walk: Walk,
}

impl Default for Options {
	fn default() -> Self {
		Self {
			queue_ttl: Duration::from_secs(5),
			library_ttl: Duration::from_secs(60),
			walk: Walk::default(),
		}
	}
}

/// One Sonarr.
///
/// The lists come back behind an [`Arc`]: every caller inside the freshness window shares one
/// copy, read with one request.
#[derive(Debug)]
pub struct Sonarr {
	base: Base,
	series: Cache<(), Arc<Vec<Series>>>,
	episodes: Cache<i64, Arc<Vec<Episode>>>,
	episode_files: Cache<i64, Arc<Vec<EpisodeFile>>>,
	queue: Cache<(), Arc<Paged<QueueItem>>>,
	missing: Cache<(), Arc<Paged<Episode>>>,
	quality_profiles: Cache<(), Arc<Vec<QualityProfile>>>,
	root_folders: Cache<(), Arc<Vec<RootFolder>>>,
	tags: Cache<(), Arc<Vec<Tag>>>,
}

impl Sonarr {
	/// The connection settings of a Sonarr at `base_url` that takes `api_key`.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] when `base_url` is not a plain HTTP or HTTPS address.
	pub fn settings(base_url: &str, api_key: Secret) -> Result<Settings, Error> {
		arr::settings(base_url, api_key)
	}

	/// The tentacle for the Sonarr the configuration calls `instance`.
	#[must_use]
	pub fn new(
		connector: &Connector,
		instance: &str,
		settings: Settings,
		options: Options,
	) -> Self {
		let base = Base::new(connector, TentacleId::new(Kind::Sonarr, instance), settings);
		let client = base.client();
		let library = options.library_ttl;

		Self {
			series: arr::list(client, library, "/api/v3/series"),
			episodes: arr::list_of(client, library, "/api/v3/episode", "seriesId"),
			episode_files: arr::list_of(client, library, "/api/v3/episodefile", "seriesId"),
			queue: arr::paged(
				client,
				options.queue_ttl,
				options.walk,
				"/api/v3/queue",
				QUEUE_QUERY,
				|item: &QueueItem| item.id,
			),
			missing: arr::paged(
				client,
				library,
				options.walk,
				"/api/v3/wanted/missing",
				MISSING_QUERY,
				|episode: &Episode| episode.id,
			),
			quality_profiles: arr::list(client, library, "/api/v3/qualityprofile"),
			root_folders: arr::list(client, library, "/api/v3/rootfolder"),
			tags: arr::list(client, library, "/api/v3/tag"),
			base,
		}
	}

	/// What Sonarr says about itself. Never cached: the probe reads the version from it.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn system_status(&self, deadline: Instant) -> Result<SystemStatus, Error> {
		self.base
			.client()
			.json(Request::get("/api/v3/system/status"), deadline)
			.await
	}

	/// Every series.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn series(&self, deadline: Instant) -> Result<Arc<Vec<Series>>, Error> {
		self.series.get(&(), deadline).await
	}

	/// The episodes of one series.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn episodes(
		&self,
		series_id: i64,
		deadline: Instant,
	) -> Result<Arc<Vec<Episode>>, Error> {
		self.episodes.get(&series_id, deadline).await
	}

	/// The episode files of one series.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn episode_files(
		&self,
		series_id: i64,
		deadline: Instant,
	) -> Result<Arc<Vec<EpisodeFile>>, Error> {
		self.episode_files.get(&series_id, deadline).await
	}

	/// The whole queue, with the downloads Sonarr could not match to a series.
	///
	/// Sonarr serves the queue in numbered pages only, so this is a best-effort read. When
	/// [`Paged::shift_seen`] is `true` the queue kept changing while it was read, and an item may
	/// be missing from it. When it is `false` an item can still have been missed: a caller that
	/// would act on an item being gone reads again first.
	///
	/// # Errors
	///
	/// Any [`Error`] of a page's request.
	pub async fn queue(&self, deadline: Instant) -> Result<Arc<Paged<QueueItem>>, Error> {
		self.queue.get(&(), deadline).await
	}

	/// Keeps the queue fresh, by reading it every `every`, for as long as the returned
	/// subscription lives. Await `changed()` on it to hear when the queue differs.
	#[must_use]
	pub fn watch_queue(&self, every: Duration) -> Subscription<(), Arc<Paged<QueueItem>>> {
		self.queue.subscribe(&(), every)
	}

	/// Every monitored episode that has aired and has no file. Paged like the queue, and a best
	/// effort in the same way.
	///
	/// # Errors
	///
	/// Any [`Error`] of a page's request.
	pub async fn wanted_missing(&self, deadline: Instant) -> Result<Arc<Paged<Episode>>, Error> {
		self.missing.get(&(), deadline).await
	}

	/// Every quality profile.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn quality_profiles(
		&self,
		deadline: Instant,
	) -> Result<Arc<Vec<QualityProfile>>, Error> {
		self.quality_profiles.get(&(), deadline).await
	}

	/// The folders the library is filed under.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn root_folders(&self, deadline: Instant) -> Result<Arc<Vec<RootFolder>>, Error> {
		self.root_folders.get(&(), deadline).await
	}

	/// The tags records can carry.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn tags(&self, deadline: Instant) -> Result<Arc<Vec<Tag>>, Error> {
		self.tags.get(&(), deadline).await
	}

	/// The commands Sonarr is running or ran lately. Never cached: a caller asks to see progress.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn commands(&self, deadline: Instant) -> Result<Vec<Command>, Error> {
		self.base
			.client()
			.json(Request::get("/api/v3/command"), deadline)
			.await
	}

	/// One command. [`Error::Status`] with 404 when Sonarr no longer knows it.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn command(&self, id: i64, deadline: Instant) -> Result<Command, Error> {
		self.base
			.client()
			.json(Request::get(format!("/api/v3/command/{id}")), deadline)
			.await
	}

	/// How Sonarr handles files: where a deleted file goes, and what an import does. Never
	/// cached: a caller that asks whether a deleted file can be brought back wants the setting as
	/// it is now.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn media_management(
		&self,
		deadline: Instant,
	) -> Result<MediaManagementConfig, Error> {
		self.base
			.client()
			.json(Request::get("/api/v3/config/mediamanagement"), deadline)
			.await
	}
}

impl Tentacle for Sonarr {
	fn id(&self) -> &TentacleId {
		self.base.id()
	}

	fn traffic(&self) -> crate::http::Traffic {
		self.base.traffic()
	}

	fn health(&self) -> Health {
		self.base.health()
	}

	fn probe(&self, deadline: Instant) -> BoxFuture<'_, Health> {
		Box::pin(self.base.probe(self, deadline))
	}
}

impl Contract for Sonarr {
	fn version(&self, deadline: Instant) -> BoxFuture<'_, Result<String, Error>> {
		Box::pin(async move { Ok(self.system_status(deadline).await?.version) })
	}

	fn check<'a>(
		&'a self,
		version: &'a str,
		deadline: Instant,
	) -> BoxFuture<'a, Result<Vec<Drift>, Error>> {
		Box::pin(async move {
			let status = self.system_status(deadline).await?;

			Ok(arr::drift(VERSIONS, APP_NAME, version, status))
		})
	}
}
