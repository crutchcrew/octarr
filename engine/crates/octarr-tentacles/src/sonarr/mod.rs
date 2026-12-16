//! The Sonarr tentacle: reads of the library, the queue and the commands, over API v3, and the
//! few writes the import playbooks make.
//!
//! Sonarr 3 and Sonarr 4 both serve API v3, and every path and field here was checked against
//! the OpenAPI file in Sonarr's source. The reads change nothing in Sonarr. Every write takes a
//! `WritePermit` the action kernel lent for it, aimed at the one thing it changes:
//!
//! - grabbing one release, taking one row out of the queue and monitoring one season;
//! - the import's writes, in `writes.rs`;
//! - [`Sonarr::remove_series_keep_files`], which takes a series out of Sonarr and leaves its files
//!   on disk. No call here deletes files: the parameter that would is always sent as `false`;
//! - the settings writes (a config section, an indexer, a series' quality profile, the webhook),
//!   which send back what was read with only that change in it.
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
mod writes;

use std::sync::Arc;
use std::time::Duration;

use octarr_core::actions::WritePermit;
use serde_json::Value;

use crate::arr;
use crate::cache::{Cache, Subscription};
use crate::contract::{Contract, Drift, VersionRange};
use crate::health::{Base, Health, Kind, Tentacle, TentacleId};
use crate::http::{Connector, Error, Method, Request, Secret, Settings};
use crate::paging::{Paged, Walk};
use crate::{BoxFuture, Instant};

pub use crate::settings_write::ConfigSection;

pub use crate::arr::{
	Command, CommandResult, CommandStatus, CommandTrigger, DownloadProtocol, MediaInfo, Quality,
	QualityModel, QualityProfile, QualityProfileItem, QueueStatus, RootFolder, StatusMessage,
	SystemStatus, Tag, TrackedDownloadState, TrackedDownloadStatus,
};
pub use crate::arr::{
	QUEUE_ROW, RELEASE, Release, Removal, SEASON, queue_row_target, release_target, season_target,
};
pub use models::{
	Episode, EpisodeFile, MediaManagementConfig, OriginalLanguage, QueueItem, Season,
	SeasonStatistics, Series, SeriesStatistics, SeriesStatus, SeriesType,
};
pub use writes::{
	CandidateEpisode, CandidateRejection, CandidateSeries, ImportFile, ImportMode,
	ManualImportItem, ParsedName, operation, target,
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

	/// The whole queue as Sonarr has it now, read past any copy kept: what a write is checked
	/// against before it is sent and read back with after. The read is kept for the next
	/// [`Self::queue`]. [`Paged::shift_seen`] tells, as for [`Sonarr::queue`], a read that may have
	/// missed a row.
	///
	/// # Errors
	///
	/// Any [`Error`] of a page's request.
	pub async fn queue_now(&self, deadline: Instant) -> Result<Arc<Paged<QueueItem>>, Error> {
		self.queue.invalidate(&());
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

	/// The releases an interactive search finds for one episode. A read that sends the indexers
	/// a search: the planner paces it like one.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn releases_for_episode(
		&self,
		episode_id: i64,
		deadline: Instant,
	) -> Result<Vec<Release>, Error> {
		arr::write::releases(self.base.client(), &[("episodeId", episode_id)], deadline).await
	}

	/// The releases an interactive search finds for one season of a series, packs included.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn releases_for_season(
		&self,
		series_id: i64,
		season: i64,
		deadline: Instant,
	) -> Result<Vec<Release>, Error> {
		arr::write::releases(
			self.base.client(),
			&[("seriesId", series_id), ("seasonNumber", season)],
			deadline,
		)
		.await
	}

	/// Grabs one release a search found, within the app's cache window. Whether it was grabbed
	/// is read back from the queue, never from the answer.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] when the permit is not for this release, or any [`Error`] of the
	/// request.
	pub async fn grab(
		&self,
		permit: &WritePermit,
		indexer_id: i64,
		guid: &str,
		deadline: Instant,
	) -> Result<(), Error> {
		let sent = arr::write::grab(self.base.client(), permit, indexer_id, guid, deadline).await;
		self.queue.invalidate(&());
		sent
	}

	/// Takes the row `id` out of the queue, every flag of `removal` sent as it is.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] when the permit is not for this row, or any [`Error`] of the request.
	pub async fn remove_from_queue(
		&self,
		permit: &WritePermit,
		id: i64,
		removal: Removal,
		deadline: Instant,
	) -> Result<(), Error> {
		let sent =
			arr::write::remove_from_queue(self.base.client(), permit, id, removal, deadline).await;
		self.queue.invalidate(&());
		sent
	}

	/// Monitors the season `season` of the series `series_id`, and the series with it. Sonarr
	/// takes a series whole, so it is read first and sent back with that one season changed;
	/// Sonarr then monitors the season's episodes. A permit for another season sends nothing,
	/// not even the read.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] when the permit is not for this season or the series has no such
	/// season, or any [`Error`] of the requests.
	pub async fn monitor_season(
		&self,
		permit: &WritePermit,
		series_id: i64,
		season: i64,
		deadline: Instant,
	) -> Result<(), Error> {
		let client = self.base.client();
		let target = arr::season_target(series_id, season);
		arr::write::may_spend(permit, arr::operation::MONITOR_SEASON, client, &target)?;

		let mut series: serde_json::Value = client
			.json(
				Request::get(format!("/api/v3/series/{series_id}")),
				deadline,
			)
			.await?;
		let seasons = series
			.get_mut("seasons")
			.and_then(serde_json::Value::as_array_mut)
			.ok_or(Error::Invalid("the series lists no seasons"))?;
		let found = seasons
			.iter_mut()
			.find(|entry| {
				entry
					.get("seasonNumber")
					.and_then(serde_json::Value::as_i64)
					== Some(season)
			})
			.ok_or(Error::Invalid("the series has no such season"))?;
		found["monitored"] = serde_json::Value::Bool(true);
		series["monitored"] = serde_json::Value::Bool(true);

		let spend = arr::write::take(permit, arr::operation::MONITOR_SEASON, client, &target)?;
		let request =
			Request::write(spend, Method::PUT, format!("/api/v3/series/{series_id}")).json(&series);
		let sent = client.send(request, deadline).await.map(drop);

		self.series.invalidate(&());
		self.episodes.invalidate(&series_id);
		self.missing.invalidate(&());
		sent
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

	/// Every indexer, as Sonarr writes it. Never cached: a snapshot of what changed reads it as
	/// it is now.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn indexers_raw(&self, deadline: Instant) -> Result<Vec<Value>, Error> {
		arr::raw::list(self.base.client(), "/api/v3/indexer", deadline).await
	}

	/// Every notification, webhooks among them, as Sonarr writes them. Never cached.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn notifications_raw(&self, deadline: Instant) -> Result<Vec<Value>, Error> {
		arr::raw::list(self.base.client(), "/api/v3/notification", deadline).await
	}

	/// The config `section`, as Sonarr writes it. Never cached.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn config_raw(
		&self,
		section: ConfigSection,
		deadline: Instant,
	) -> Result<Value, Error> {
		let path = format!("/api/v3/config/{}", section.as_str());

		arr::raw::one(self.base.client(), &path, deadline).await
	}

	/// Every quality profile, as Sonarr writes it. Never cached.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn quality_profiles_raw(&self, deadline: Instant) -> Result<Vec<Value>, Error> {
		arr::raw::list(self.base.client(), "/api/v3/qualityprofile", deadline).await
	}

	/// Every tag, as Sonarr writes it. Never cached.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn tags_raw(&self, deadline: Instant) -> Result<Vec<Value>, Error> {
		arr::raw::list(self.base.client(), "/api/v3/tag", deadline).await
	}

	/// Replaces the config `section` with `body`, which carries the section's `id`.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] for a body without an integer id or a permit that does not cover the
	/// section, before anything is sent; any [`Error`] of the request.
	pub async fn set_config(
		&self,
		permit: &WritePermit,
		section: ConfigSection,
		body: &Value,
		deadline: Instant,
	) -> Result<(), Error> {
		arr::raw::set_config(self.base.client(), permit, section, body, deadline).await
	}

	/// Replaces the indexer `id` with `body`, which must carry the same id.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] for a body of another indexer or a permit that does not cover this one,
	/// before anything is sent; any [`Error`] of the request.
	pub async fn update_indexer(
		&self,
		permit: &WritePermit,
		id: i64,
		body: &Value,
		deadline: Instant,
	) -> Result<(), Error> {
		arr::raw::update_indexer(self.base.client(), permit, id, body, deadline).await
	}

	/// Adds the indexer `body` describes, without the id it may carry, and returns the id
	/// Sonarr gave it. The permit is aimed at the indexer's name.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] for a body without a name or a permit for another one, before anything
	/// is sent; any [`Error`] of the request.
	pub async fn create_indexer(
		&self,
		permit: &WritePermit,
		body: &Value,
		deadline: Instant,
	) -> Result<Option<i64>, Error> {
		arr::raw::create_indexer(self.base.client(), permit, body, deadline).await
	}

	/// The releases a search of Sonarr offers for what `query` names, such as `episodeId`,
	/// `seriesId` with `seasonNumber`, or `movieId`. Never cached: Sonarr searches the indexers
	/// for each call.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn releases_raw(
		&self,
		query: &[(&str, String)],
		deadline: Instant,
	) -> Result<Vec<Value>, Error> {
		arr::raw::releases(self.base.client(), query, deadline).await
	}

	/// Grabs the release `guid` that the indexer `indexer_id` offered. The permit is aimed at the
	/// guid.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] for an empty guid or a permit for another release, before anything is
	/// sent; any [`Error`] of the request.
	pub async fn grab_release(
		&self,
		permit: &WritePermit,
		guid: &str,
		indexer_id: i64,
		deadline: Instant,
	) -> Result<(), Error> {
		arr::raw::grab_release(self.base.client(), permit, guid, indexer_id, deadline).await
	}

	/// Adds a webhook called `name` that posts to `url`. The permit is aimed at the name.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] for an empty name or a permit for another one, before anything is sent;
	/// any [`Error`] of the request.
	pub async fn register_webhook(
		&self,
		permit: &WritePermit,
		name: &str,
		url: &str,
		deadline: Instant,
	) -> Result<(), Error> {
		arr::raw::register_webhook(self.base.client(), permit, name, url, deadline).await
	}

	/// Every release profile, as Sonarr writes it. Never cached.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn release_profiles_raw(&self, deadline: Instant) -> Result<Vec<Value>, Error> {
		arr::raw::list(self.base.client(), "/api/v3/releaseprofile", deadline).await
	}

	/// Puts the series `series_id` on the quality profile `profile_id`. The series is read and
	/// sent back with that one field changed; a permit that does not cover the series sends
	/// neither.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] for a permit for another series, before anything is sent; any [`Error`]
	/// of the requests.
	pub async fn set_series_profile(
		&self,
		permit: &WritePermit,
		series_id: i64,
		profile_id: i64,
		deadline: Instant,
	) -> Result<(), Error> {
		arr::raw::set_profile(
			self.base.client(),
			permit,
			(target::SERIES, series_id),
			&format!("/api/v3/series/{series_id}"),
			profile_id,
			deadline,
		)
		.await
	}

	/// Takes the series `series_id` out of Sonarr, with its episodes and their records, and
	/// leaves every file on disk: one `DELETE /api/v3/series/{id}` with `deleteFiles=false`. Nor
	/// does it put the series on the import list exclusions.
	///
	/// The kept series and the kept lists of the series are dropped.
	///
	/// # Errors
	///
	/// [`Error::Invalid`], and nothing sent, for an id that is not positive or a permit that is
	/// not for [`operation::REMOVE_SERIES_KEEP_FILES`] at this instance on
	/// `(`[`target::SERIES`]`, series_id)`. Any [`Error`] of the request: Sonarr answers 404 for
	/// a series it does not have.
	pub async fn remove_series_keep_files(
		&self,
		permit: &WritePermit,
		series_id: i64,
		deadline: Instant,
	) -> Result<(), Error> {
		let series_id = positive(series_id)?;
		let spend = self.spend(
			permit,
			operation::REMOVE_SERIES_KEEP_FILES,
			(target::SERIES, &series_id.to_string()),
		)?;
		let request = Request::write(spend, Method::DELETE, format!("/api/v3/series/{series_id}"))
			.query("deleteFiles", false)
			.query("addImportListExclusion", false);
		let sent = self.base.client().send(request, deadline).await.map(drop);

		self.series.invalidate(&());
		self.episodes.invalidate(&series_id);
		self.episode_files.invalidate(&series_id);
		self.missing.invalidate(&());
		self.queue.invalidate(&());
		sent
	}
}

/// `id`, when it can name a record.
pub(super) fn positive(id: i64) -> Result<i64, Error> {
	if id > 0 {
		Ok(id)
	} else {
		Err(Error::Invalid("an id is a positive number"))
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
