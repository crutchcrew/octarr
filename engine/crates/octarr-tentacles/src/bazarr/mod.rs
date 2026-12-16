//! The Bazarr tentacle: reads of which subtitles a file has, which it lacks and what Bazarr did
//! about it, and a search for one missing subtitle.
//!
//! Every path, parameter and field here was checked against the handlers under `bazarr/api` in
//! Bazarr's source at the tag `v1.6.3`, and the paths and parameters against `v1.4.0` and
//! `v1.5.2` too. Each read is a `GET`, and each was read in the handler that serves it: all of
//! them only query Bazarr's database. Some of the same paths take a `POST` that changes a
//! languages profile, which this tentacle never sends.
//!
//! It writes one thing: the `PATCH` of `/api/episodes/subtitles` or `/api/movies/subtitles`,
//! which has Bazarr search its providers for one language of one episode or movie and save what
//! it finds beside the file. Each takes a `WritePermit` the action kernel lent for that one
//! request, spent for [`operation::SEARCH_SUBTITLES`], this instance and the one episode
//! ([`EPISODE_TARGET`]) or movie ([`MOVIE_TARGET`]). Bazarr answers once the search is over,
//! with 204 whether or not it found a subtitle: a read afterwards says which.
//!
//! The healer reads the subtitles of a series or a movie after an import, to check that the
//! file got the subtitles its languages profile asks for.
//!
//! # The history
//!
//! Bazarr's history only grows, so it is read a window at a time and never kept. An event has
//! no id and no time a program can compare, and the total Bazarr counts beside a window is the
//! total of all events, whatever the window or the filter. A caller that follows one import
//! asks for the events of that one episode or movie.

mod models;
#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use serde::de::DeserializeOwned;

use crate::cache::Cache;
use crate::contract::{Contract, Drift, VersionRange};
use crate::health::{Base, Health, Kind, Tentacle, TentacleId};
use octarr_core::actions::{WritePermit, WriteSpend};

use crate::http::{Client, Connector, Credential, Error, Method, Request, Secret, Settings};
use crate::paging::{self, Page, Paged, Walk};
use crate::{BoxFuture, Instant};

pub use models::{
	AudioLanguage, Episode, EpisodeHistoryEvent, HistoryAction, Language, Movie, MovieHistoryEvent,
	SeriesType, Subtitle, SystemStatus, WantedEpisode, WantedMovie,
};

use models::{Listed, Wrapped};

/// The operations of a Bazarr, by what its write methods do: what a playbook declares with
/// `Playbook::writes`, and what a permit allows.
pub mod operation {
	pub const SEARCH_SUBTITLES: &str = "search_subtitles";
}

/// The kind of target a write permit names an episode by: Sonarr's id of the episode.
pub const EPISODE_TARGET: &str = "bazarr_episode";

/// The kind of target a write permit names a movie by: Radarr's id of the movie.
pub const MOVIE_TARGET: &str = "bazarr_movie";

/// The versions of Bazarr that serve the API this tentacle was written for.
const VERSIONS: VersionRange = VersionRange {
	min: &[1, 4],
	below: &[2],
};

/// The header Bazarr reads its API key from.
const API_KEY_HEADER: &str = "x-api-key";

/// How long the tentacle keeps what it read, and how it walks the paged lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
	/// How long the lists of wanted episodes and movies stay fresh. They change when Bazarr
	/// finds a subtitle or a file is imported.
	pub wanted_ttl: Duration,
	/// How long the subtitles of a series or a movie stay fresh. The healer reads them right
	/// after an import, while Bazarr is still at work on the file.
	pub subtitles_ttl: Duration,
	/// How the wanted lists are walked.
	pub walk: Walk,
}

impl Default for Options {
	fn default() -> Self {
		Self {
			wanted_ttl: Duration::from_secs(60),
			subtitles_ttl: Duration::from_secs(10),
			walk: Walk::default(),
		}
	}
}

/// Which events of a history to read. The newest event is at 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryWindow {
	/// How many events to skip from the newest.
	pub start: u32,
	/// How many events to read. Never 0: Bazarr would answer with the whole history.
	pub length: u32,
}

impl HistoryWindow {
	/// The `length` newest events.
	#[must_use]
	pub const fn newest(length: u32) -> Self {
		Self { start: 0, length }
	}
}

/// One Bazarr.
///
/// The lists come back behind an [`Arc`]: every caller inside the freshness window shares one
/// copy, read with one request.
#[derive(Debug)]
pub struct Bazarr {
	base: Base,
	wanted_episodes: Cache<(), Arc<Paged<WantedEpisode>>>,
	wanted_movies: Cache<(), Arc<Paged<WantedMovie>>>,
	episodes: Cache<i64, Arc<Vec<Episode>>>,
	movies: Cache<i64, Option<Arc<Movie>>>,
}

impl Bazarr {
	/// The connection settings of a Bazarr at `base_url` that takes `api_key`.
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

	/// The tentacle for the Bazarr the configuration calls `instance`.
	#[must_use]
	pub fn new(
		connector: &Connector,
		instance: &str,
		settings: Settings,
		options: Options,
	) -> Self {
		let base = Base::new(connector, TentacleId::new(Kind::Bazarr, instance), settings);
		let client = base.client();
		let episodes = client.clone();
		let movies = client.clone();

		Self {
			wanted_episodes: wanted(
				client,
				options.wanted_ttl,
				options.walk,
				"/api/episodes/wanted",
				|episode: &WantedEpisode| episode.sonarr_episode_id,
			),
			wanted_movies: wanted(
				client,
				options.wanted_ttl,
				options.walk,
				"/api/movies/wanted",
				|movie: &WantedMovie| movie.radarr_id,
			),
			episodes: Cache::new(options.subtitles_ttl, move |&series_id, deadline| {
				let client = episodes.clone();

				Box::pin(async move {
					let request = Request::get("/api/episodes").query("seriesid[]", series_id);
					let listed: Listed<Episode> = client.json(request, deadline).await?;

					Ok(Arc::new(listed.data))
				})
			}),
			movies: Cache::new(options.subtitles_ttl, move |&radarr_id, deadline| {
				let client = movies.clone();

				Box::pin(async move {
					let request = Request::get("/api/movies").query("radarrid[]", radarr_id);
					let listed: Listed<Movie> = client.json(request, deadline).await?;

					Ok(listed
						.data
						.into_iter()
						.find(|movie| movie.radarr_id == radarr_id)
						.map(Arc::new))
				})
			}),
			base,
		}
	}

	/// What Bazarr says about itself. Never cached: the probe reads the version from it.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn system_status(&self, deadline: Instant) -> Result<SystemStatus, Error> {
		let wrapped: Wrapped<SystemStatus> = self
			.base
			.client()
			.json(Request::get("/api/system/status"), deadline)
			.await?;

		Ok(wrapped.data)
	}

	/// Every episode that lacks a subtitle its languages profile asks for, with the languages
	/// it lacks. Bazarr leaves out what its settings exclude, such as unmonitored episodes.
	///
	/// # Errors
	///
	/// Any [`Error`] of the requests.
	pub async fn wanted_episodes(
		&self,
		deadline: Instant,
	) -> Result<Arc<Paged<WantedEpisode>>, Error> {
		self.wanted_episodes.get(&(), deadline).await
	}

	/// Every movie that lacks a subtitle its languages profile asks for, with the languages it
	/// lacks.
	///
	/// # Errors
	///
	/// Any [`Error`] of the requests.
	pub async fn wanted_movies(&self, deadline: Instant) -> Result<Arc<Paged<WantedMovie>>, Error> {
		self.wanted_movies.get(&(), deadline).await
	}

	/// The episodes of the series with Sonarr's id `series_id`, each with the subtitles its
	/// file has and lacks. Empty for a series Bazarr does not know.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] for an id that is not positive, and any [`Error`] of the request.
	pub async fn episodes(
		&self,
		series_id: i64,
		deadline: Instant,
	) -> Result<Arc<Vec<Episode>>, Error> {
		self.episodes.get(&positive(series_id)?, deadline).await
	}

	/// The movie with Radarr's id `radarr_id`, with the subtitles its file has and lacks. `None`
	/// for a movie Bazarr does not know.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] for an id that is not positive, and any [`Error`] of the request.
	pub async fn movie(
		&self,
		radarr_id: i64,
		deadline: Instant,
	) -> Result<Option<Arc<Movie>>, Error> {
		self.movies.get(&positive(radarr_id)?, deadline).await
	}

	/// One window of what Bazarr did to the subtitles of episodes, newest first. The page's
	/// total counts every event Bazarr has.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] for a window of no length, and any [`Error`] of the request.
	pub async fn episode_history(
		&self,
		window: HistoryWindow,
		deadline: Instant,
	) -> Result<Page<EpisodeHistoryEvent>, Error> {
		self.history("/api/episodes/history", Some(window), None, deadline)
			.await
	}

	/// Everything Bazarr did to the subtitles of the episode with Sonarr's id
	/// `sonarr_episode_id`, newest first.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] for an id that is not positive, and any [`Error`] of the request.
	pub async fn episode_history_of(
		&self,
		sonarr_episode_id: i64,
		deadline: Instant,
	) -> Result<Vec<EpisodeHistoryEvent>, Error> {
		let only = Some(("episodeid", positive(sonarr_episode_id)?));
		let page = self
			.history("/api/episodes/history", None, only, deadline)
			.await?;

		Ok(page.records)
	}

	/// One window of what Bazarr did to the subtitles of movies, newest first. The page's total
	/// counts every event Bazarr has.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] for a window of no length, and any [`Error`] of the request.
	pub async fn movie_history(
		&self,
		window: HistoryWindow,
		deadline: Instant,
	) -> Result<Page<MovieHistoryEvent>, Error> {
		self.history("/api/movies/history", Some(window), None, deadline)
			.await
	}

	/// Everything Bazarr did to the subtitles of the movie with Radarr's id `radarr_id`, newest
	/// first.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] for an id that is not positive, and any [`Error`] of the request.
	pub async fn movie_history_of(
		&self,
		radarr_id: i64,
		deadline: Instant,
	) -> Result<Vec<MovieHistoryEvent>, Error> {
		let only = Some(("radarrid", positive(radarr_id)?));
		let page = self
			.history("/api/movies/history", None, only, deadline)
			.await?;

		Ok(page.records)
	}

	/// Has Bazarr search its providers for a subtitle in `language` for the episode with Sonarr's
	/// id `episode_id` of the series `series_id`, and save the best it finds: one `PATCH
	/// /api/episodes/subtitles`. Neither forced nor for the hearing impaired. Bazarr answers when
	/// the search is over, found or not; [`Bazarr::episodes`] then says which.
	///
	/// The kept subtitles of the series and the kept list of wanted episodes are dropped.
	///
	/// # Errors
	///
	/// [`Error::Invalid`], and nothing sent, for an id that is not positive, a `language` that
	/// is not a code of two or three lower-case letters, such as `en`, or a permit that is not
	/// for [`operation::SEARCH_SUBTITLES`] at this instance on `(`[`EPISODE_TARGET`]`,
	/// episode_id)`. Any [`Error`] of the request: Bazarr answers 404 for an episode it does not
	/// know.
	pub async fn search_episode_subtitles(
		&self,
		permit: &WritePermit,
		series_id: i64,
		episode_id: i64,
		language: &str,
		deadline: Instant,
	) -> Result<(), Error> {
		let series_id = positive(series_id)?;
		let episode_id = positive(episode_id)?;
		let language = language_code(language)?;
		let spend = self.spend(permit, (EPISODE_TARGET, &episode_id.to_string()))?;
		let request = searched(
			Request::write(spend, Method::PATCH, "/api/episodes/subtitles")
				.query("seriesid", series_id)
				.query("episodeid", episode_id),
			language,
		);
		let sent = self.base.client().send(request, deadline).await.map(drop);

		self.episodes.invalidate(&series_id);
		self.wanted_episodes.invalidate(&());
		sent
	}

	/// Has Bazarr search its providers for a subtitle in `language` for the movie with Radarr's
	/// id `radarr_id`, and save the best it finds: one `PATCH /api/movies/subtitles`. Neither
	/// forced nor for the hearing impaired. Bazarr answers when the search is over, found or
	/// not; [`Bazarr::movie`] then says which.
	///
	/// The kept subtitles of the movie and the kept list of wanted movies are dropped.
	///
	/// # Errors
	///
	/// [`Error::Invalid`], and nothing sent, for an id that is not positive, a `language` that
	/// is not a code of two or three lower-case letters, or a permit that is not for
	/// [`operation::SEARCH_SUBTITLES`] at this instance on `(`[`MOVIE_TARGET`]`, radarr_id)`.
	/// Any [`Error`] of the request: Bazarr answers 404 for a movie it does not know.
	pub async fn search_movie_subtitles(
		&self,
		permit: &WritePermit,
		radarr_id: i64,
		language: &str,
		deadline: Instant,
	) -> Result<(), Error> {
		let radarr_id = positive(radarr_id)?;
		let language = language_code(language)?;
		let spend = self.spend(permit, (MOVIE_TARGET, &radarr_id.to_string()))?;
		let request = searched(
			Request::write(spend, Method::PATCH, "/api/movies/subtitles")
				.query("radarrid", radarr_id),
			language,
		);
		let sent = self.base.client().send(request, deadline).await.map(drop);

		self.movies.invalidate(&radarr_id);
		self.wanted_movies.invalidate(&());
		sent
	}

	/// One search's spend from `permit`, refused before anything is built.
	fn spend(&self, permit: &WritePermit, target: (&str, &str)) -> Result<WriteSpend, Error> {
		permit
			.take(
				operation::SEARCH_SUBTITLES,
				&self.base.id().instance,
				target,
			)
			.map_err(|refusal| Error::Invalid(refusal.as_str()))
	}

	/// Reads a history: one window of it, or all of it for the one record `only` names.
	async fn history<T: DeserializeOwned>(
		&self,
		path: &'static str,
		window: Option<HistoryWindow>,
		only: Option<(&'static str, i64)>,
		deadline: Instant,
	) -> Result<Page<T>, Error> {
		let mut request = Request::get(path);

		if let Some(window) = window {
			// Bazarr pages only for a length above 0, and answers anything else with all it has
			if window.length == 0 {
				return Err(Error::Invalid("a window of the history needs a length"));
			}

			request = request
				.query("start", window.start)
				.query("length", window.length);
		}

		if let Some((name, id)) = only {
			request = request.query(name, id);
		}

		let listed: Listed<T> = self.base.client().json(request, deadline).await?;

		Ok(Page {
			total: Some(listed.total),
			records: listed.data,
		})
	}
}

/// `id`, when it can name a record. Bazarr takes an id of 0 as no id at all and answers with
/// every record it has, so such an id is refused here.
fn positive(id: i64) -> Result<i64, Error> {
	if id > 0 {
		Ok(id)
	} else {
		Err(Error::Invalid("an id is a positive number"))
	}
}

/// `language` when it is a code Bazarr knows a language by: two or three lower-case letters, as
/// it writes `code2` and `code3`. Anything else could name no language, or bend the query.
fn language_code(language: &str) -> Result<&str, Error> {
	if (2..=3).contains(&language.len())
		&& language.bytes().all(|letter| letter.is_ascii_lowercase())
	{
		Ok(language)
	} else {
		Err(Error::Invalid(
			"the language is not a code of two or three letters",
		))
	}
}

/// `request` with the language and the two flags of a search. Bazarr requires both flags and
/// reads them as the words Python writes a boolean as.
fn searched(request: Request, language: &str) -> Request {
	request
		.query("language", language)
		.query("forced", "False")
		.query("hi", "False")
}

/// A cache of one of the wanted lists, which Bazarr returns in windows of `start` and `length`.
/// `id` names a record.
fn wanted<T>(
	client: &Client,
	ttl: Duration,
	walk: Walk,
	path: &'static str,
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
				let start = u64::from(page.saturating_sub(1)) * u64::from(page_size);
				let request = Request::get(path)
					.query("start", start)
					.query("length", page_size);
				let client = &client;

				async move {
					let listed: Listed<T> = client.json(request, deadline).await?;

					Ok(Page {
						total: Some(listed.total),
						records: listed.data,
					})
				}
			};

			paging::collect(walk, id, fetch).await.map(Arc::new)
		})
	})
}

impl Tentacle for Bazarr {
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

impl Contract for Bazarr {
	fn version(&self, deadline: Instant) -> BoxFuture<'_, Result<String, Error>> {
		Box::pin(async move { Ok(self.system_status(deadline).await?.bazarr_version) })
	}

	fn check<'a>(
		&'a self,
		version: &'a str,
		_deadline: Instant,
	) -> BoxFuture<'a, Result<Vec<Drift>, Error>> {
		// Only Bazarr answers `/api/system/status` with a `bazarr_version`, so reading the
		// version already told it from another app
		Box::pin(async move { Ok(VERSIONS.drift("version", version).into_iter().collect()) })
	}
}
