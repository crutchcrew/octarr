//! The Radarr tentacle: reads of the library, the queue, the collections and the commands, over
//! API v3.
//!
//! Every path and field here was checked against the OpenAPI file and the controllers in
//! Radarr's source at the tag `v7.0.3.10918`. Each read is a `GET`, and each was read in the
//! controller that serves it: none changes anything in Radarr. Every write takes a `WritePermit`
//! aimed at the one thing it changes: grabbing one release, taking one row out of the queue, and
//! the settings writes (a config section, an indexer, a movie's quality profile, the webhook),
//! which send back what was read with only that change in it.
//!
//! It follows the Sonarr tentacle, and takes from the crate's `arr` module what the two apps
//! truly share. A movie is not a series: the records of the library are Radarr's own.

mod models;
#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use octarr_core::actions::WritePermit;
use serde_json::Value;

use crate::arr;
use crate::cache::{Cache, Subscription};
use crate::contract::{Contract, Drift, VersionRange};
use crate::health::{Base, Health, Kind, Tentacle, TentacleId};
use crate::http::{Connector, Error, Request, Secret, Settings};
use crate::paging::{Paged, Walk};
use crate::settings_write::target;
use crate::{BoxFuture, Instant};

pub use crate::settings_write::ConfigSection;

pub use crate::arr::{
	Command, CommandResult, CommandStatus, CommandTrigger, DownloadProtocol, MediaInfo, Quality,
	QualityModel, QualityProfile, QualityProfileItem, QueueStatus, RootFolder, StatusMessage,
	SystemStatus, Tag, TrackedDownloadState, TrackedDownloadStatus,
};
pub use crate::arr::{
	QUEUE_ROW, RELEASE, Release, Removal, operation, queue_row_target, release_target,
};
pub use models::{
	Collection, CollectionMovie, MediaManagementConfig, Movie, MovieCollection, MovieFile,
	MovieStatistics, MovieStatus, QueueItem,
};

/// The versions of Radarr that serve the API this tentacle was written for. API v3 is older, and
/// `wanted/missing` came with Radarr 5.6.
const VERSIONS: VersionRange = VersionRange {
	min: &[5, 6],
	below: &[8],
};

/// The name Radarr gives itself in `system/status`.
const APP_NAME: &str = "Radarr";

/// The queue, with the downloads Radarr could not match to a movie: a stuck download is often
/// one of those. Sorted by a key that does not change while a download runs, so pages hold still.
const QUEUE_QUERY: &[(&str, &str)] = &[
	("sortKey", "added"),
	("sortDirection", "ascending"),
	("includeUnknownMovieItems", "true"),
];

/// The monitored movies that have no file, by title: a key that does not change while the list
/// is read.
const MISSING_QUERY: &[(&str, &str)] = &[
	("sortKey", "movieMetadata.sortTitle"),
	("sortDirection", "ascending"),
	("monitored", "true"),
];

/// How long the tentacle keeps what it read, and how it walks the paged lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
	/// How long the queue stays fresh. It changes while downloads run.
	pub queue_ttl: Duration,
	/// How long movies, movie files, missing movies, quality profiles and collections stay
	/// fresh. They change when something is imported or edited.
	pub library_ttl: Duration,
	/// How the queue and the missing movies are walked.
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

/// One Radarr.
///
/// The lists come back behind an [`Arc`]: every caller inside the freshness window shares one
/// copy, read with one request.
#[derive(Debug)]
pub struct Radarr {
	base: Base,
	movies: Cache<(), Arc<Vec<Movie>>>,
	movie_files: Cache<i64, Arc<Vec<MovieFile>>>,
	queue: Cache<(), Arc<Paged<QueueItem>>>,
	missing: Cache<(), Arc<Paged<Movie>>>,
	quality_profiles: Cache<(), Arc<Vec<QualityProfile>>>,
	root_folders: Cache<(), Arc<Vec<RootFolder>>>,
	tags: Cache<(), Arc<Vec<Tag>>>,
	collections: Cache<(), Arc<Vec<Collection>>>,
}

impl Radarr {
	/// The connection settings of a Radarr at `base_url` that takes `api_key`.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] when `base_url` is not a plain HTTP or HTTPS address.
	pub fn settings(base_url: &str, api_key: Secret) -> Result<Settings, Error> {
		arr::settings(base_url, api_key)
	}

	/// The tentacle for the Radarr the configuration calls `instance`.
	#[must_use]
	pub fn new(
		connector: &Connector,
		instance: &str,
		settings: Settings,
		options: Options,
	) -> Self {
		let base = Base::new(connector, TentacleId::new(Kind::Radarr, instance), settings);
		let client = base.client();
		let library = options.library_ttl;

		Self {
			movies: arr::list(client, library, "/api/v3/movie"),
			movie_files: arr::list_of(client, library, "/api/v3/moviefile", "movieId"),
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
				|movie: &Movie| movie.id,
			),
			quality_profiles: arr::list(client, library, "/api/v3/qualityprofile"),
			root_folders: arr::list(client, library, "/api/v3/rootfolder"),
			tags: arr::list(client, library, "/api/v3/tag"),
			collections: arr::list(client, library, "/api/v3/collection"),
			base,
		}
	}

	/// What Radarr says about itself. Never cached: the probe reads the version from it.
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

	/// Every movie. A movie that has a file carries it in [`Movie::movie_file`], media info
	/// included, so the files of the whole library come with this one read.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn movies(&self, deadline: Instant) -> Result<Arc<Vec<Movie>>, Error> {
		self.movies.get(&(), deadline).await
	}

	/// One movie as Radarr has it now, never from a copy kept: whether it has a file decides
	/// whether a write may take its download.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request; a movie Radarr does not have is [`Error::Status`] 404.
	pub async fn movie_now(&self, movie_id: i64, deadline: Instant) -> Result<Movie, Error> {
		self.base
			.client()
			.json(Request::get(format!("/api/v3/movie/{movie_id}")), deadline)
			.await
	}

	/// The files of one movie. Radarr keeps one file per movie, so the list holds one file or
	/// none.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn movie_files(
		&self,
		movie_id: i64,
		deadline: Instant,
	) -> Result<Arc<Vec<MovieFile>>, Error> {
		self.movie_files.get(&movie_id, deadline).await
	}

	/// The whole queue, with the downloads Radarr could not match to a movie.
	///
	/// Radarr serves the queue in numbered pages only, so this is a best-effort read. When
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

	/// The whole queue as Radarr has it now, read past any copy kept: what a write is checked
	/// against before it is sent and read back with after. The read is kept for the next
	/// [`Self::queue`].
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

	/// Every monitored movie that has no file, whether it is out yet or not: see
	/// [`Movie::is_available`]. Paged like the queue, and a best effort in the same way.
	///
	/// # Errors
	///
	/// Any [`Error`] of a page's request.
	pub async fn wanted_missing(&self, deadline: Instant) -> Result<Arc<Paged<Movie>>, Error> {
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

	/// Every collection. A movie Radarr adds from a collection gets the collection's quality
	/// profile, which need not be the one its other movies have.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn collections(&self, deadline: Instant) -> Result<Arc<Vec<Collection>>, Error> {
		self.collections.get(&(), deadline).await
	}

	/// The releases an interactive search finds for one movie. A read that sends the indexers a
	/// search: the planner paces it like one.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn releases_for_movie(
		&self,
		movie_id: i64,
		deadline: Instant,
	) -> Result<Vec<Release>, Error> {
		arr::write::releases(self.base.client(), &[("movieId", movie_id)], deadline).await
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

	/// The commands Radarr is running or ran lately. Never cached: a caller asks to see progress.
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

	/// One command. [`Error::Status`] with 404 when Radarr no longer knows it.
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

	/// How Radarr handles files: where a deleted file goes, and what an import does. Never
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

	/// Every indexer, as Radarr writes it. Never cached: a snapshot of what changed reads it as
	/// it is now.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn indexers_raw(&self, deadline: Instant) -> Result<Vec<Value>, Error> {
		arr::raw::list(self.base.client(), "/api/v3/indexer", deadline).await
	}

	/// Every notification, webhooks among them, as Radarr writes them. Never cached.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn notifications_raw(&self, deadline: Instant) -> Result<Vec<Value>, Error> {
		arr::raw::list(self.base.client(), "/api/v3/notification", deadline).await
	}

	/// The config `section`, as Radarr writes it. Never cached.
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

	/// Every quality profile, as Radarr writes it. Never cached.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn quality_profiles_raw(&self, deadline: Instant) -> Result<Vec<Value>, Error> {
		arr::raw::list(self.base.client(), "/api/v3/qualityprofile", deadline).await
	}

	/// Every tag, as Radarr writes it. Never cached.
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
	/// Radarr gave it. The permit is aimed at the indexer's name.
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

	/// The releases a search of Radarr offers for what `query` names, such as `episodeId`,
	/// `seriesId` with `seasonNumber`, or `movieId`. Never cached: Radarr searches the indexers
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

	/// Puts the movie `movie_id` on the quality profile `profile_id`. The movie is read and sent
	/// back with that one field changed; a permit that does not cover the movie sends neither.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] for a permit for another movie, before anything is sent; any [`Error`]
	/// of the requests.
	pub async fn set_movie_profile(
		&self,
		permit: &WritePermit,
		movie_id: i64,
		profile_id: i64,
		deadline: Instant,
	) -> Result<(), Error> {
		arr::raw::set_profile(
			self.base.client(),
			permit,
			(target::MOVIE, movie_id),
			&format!("/api/v3/movie/{movie_id}"),
			profile_id,
			deadline,
		)
		.await
	}
}

impl Tentacle for Radarr {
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

impl Contract for Radarr {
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
