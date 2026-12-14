//! The Sonarr tentacle: reads of the library, the queue and the commands, over API v3.
//!
//! Sonarr 3 and Sonarr 4 both serve API v3, and every path and field here was checked against
//! the `OpenAPI` file in Sonarr's source. The tentacle only reads: it has no method that takes a
//! `WritePermit`, so it cannot change anything in Sonarr.
//!
//! This is the tentacle to copy for a new app:
//!
//! - `models.rs` holds the app's records, with tolerant enums and optional fields.
//! - [`Sonarr`] holds a [`Base`] and one [`Cache`] per list that more than one service reads.
//! - [`Contract`] says how to read the app's version and what versions fit.
//! - [`Tentacle`] hands its three methods to the [`Base`].

mod models;
#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use serde::de::DeserializeOwned;

use crate::cache::{Cache, Subscription};
use crate::contract::{Contract, Drift, VersionRange};
use crate::health::{Base, Health, Kind, Tentacle, TentacleId};
use crate::http::{Client, Connector, Credential, Error, Request, Secret, Settings};
use crate::paging::{self, Page, Paged, Walk};
use crate::{BoxFuture, Instant};

pub use models::{
	Command, CommandResult, CommandStatus, CommandTrigger, DownloadProtocol, Episode, EpisodeFile,
	MediaInfo, Quality, QualityModel, QualityProfile, QualityProfileItem, QueueItem, QueueStatus,
	Season, SeasonStatistics, Series, SeriesStatistics, SeriesStatus, SeriesType, StatusMessage,
	SystemStatus, TrackedDownloadState, TrackedDownloadStatus,
};

use models::PageEnvelope;

/// The versions of Sonarr that serve the API this tentacle was written for.
const VERSIONS: VersionRange = VersionRange {
	min: &[3],
	below: &[5],
};

/// The name Sonarr gives itself in `system/status`.
const APP_NAME: &str = "Sonarr";

/// The header Sonarr reads its API key from.
const API_KEY_HEADER: &str = "X-Api-Key";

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
}

impl Sonarr {
	/// The connection settings of a Sonarr at `base_url` that takes `api_key`.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] when `base_url` is not a plain HTTP or HTTPS address.
	pub fn settings(base_url: &str, api_key: Secret) -> Result<Settings, Error> {
		Settings::new(
			base_url,
			Credential::Header {
				name: API_KEY_HEADER,
				value: api_key,
			},
		)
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
			series: list(client, library, "/api/v3/series"),
			episodes: of_series(client, library, "/api/v3/episode"),
			episode_files: of_series(client, library, "/api/v3/episodefile"),
			queue: paged(
				client,
				options.queue_ttl,
				options.walk,
				"/api/v3/queue",
				QUEUE_QUERY,
				|item: &QueueItem| item.id,
			),
			missing: paged(
				client,
				library,
				options.walk,
				"/api/v3/wanted/missing",
				MISSING_QUERY,
				|episode: &Episode| episode.id,
			),
			quality_profiles: list(client, library, "/api/v3/qualityprofile"),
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
}

impl Tentacle for Sonarr {
	fn id(&self) -> &TentacleId {
		self.base.id()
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
			let mut drifts: Vec<Drift> = VERSIONS.drift("version", version).into_iter().collect();

			// Radarr and Prowlarr answer the same path, so a wrong address would otherwise pass
			if let Some(name) = status.app_name.filter(|name| name != APP_NAME) {
				drifts.push(Drift {
					what: "app name".to_owned(),
					expected: APP_NAME.to_owned(),
					found: name,
				});
			}

			Ok(drifts)
		})
	}
}

/// A cache of a list Sonarr returns whole.
fn list<T>(client: &Client, ttl: Duration, path: &'static str) -> Cache<(), Arc<Vec<T>>>
where
	T: DeserializeOwned + PartialEq + Send + Sync + 'static,
{
	let client = client.clone();

	Cache::new(ttl, move |&(), deadline| {
		let client = client.clone();

		Box::pin(async move {
			client
				.json(Request::get(path), deadline)
				.await
				.map(Arc::new)
		})
	})
}

/// A cache of a list Sonarr returns per series, keyed by the series' id.
fn of_series<T>(client: &Client, ttl: Duration, path: &'static str) -> Cache<i64, Arc<Vec<T>>>
where
	T: DeserializeOwned + PartialEq + Send + Sync + 'static,
{
	let client = client.clone();

	Cache::new(ttl, move |&series_id, deadline| {
		let client = client.clone();

		Box::pin(async move {
			let request = Request::get(path).query("seriesId", series_id);

			client.json(request, deadline).await.map(Arc::new)
		})
	})
}

/// A cache of a list Sonarr returns in pages. `query` is sent with every page and `id` names a
/// record.
fn paged<T>(
	client: &Client,
	ttl: Duration,
	walk: Walk,
	path: &'static str,
	query: &'static [(&'static str, &'static str)],
	id: fn(&T) -> i64,
) -> Cache<(), Arc<Paged<T>>>
where
	T: DeserializeOwned + PartialEq + Send + Sync + 'static,
{
	let client = client.clone();

	Cache::new(ttl, move |&(), deadline| {
		let client = client.clone();

		Box::pin(async move {
			let fetch = |page: u32, page_size: u32| {
				let mut request = Request::get(path)
					.query("page", page)
					.query("pageSize", page_size);

				for (name, value) in query {
					request = request.query(name, value);
				}

				let client = &client;

				async move {
					let envelope: PageEnvelope<T> = client.json(request, deadline).await?;

					Ok(Page {
						total: envelope.total_records,
						records: envelope.records,
					})
				}
			};

			paging::collect(walk, id, fetch).await.map(Arc::new)
		})
	})
}
