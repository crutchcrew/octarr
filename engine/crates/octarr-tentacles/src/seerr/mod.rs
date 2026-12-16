//! The Seerr tentacle: reads of the requests, the issues, what Seerr tracks of a title and the
//! Sonarr and Radarr servers it sends requests to, over API v1.
//!
//! Seerr is the successor of Overseerr and Jellyseerr. Every path, parameter and field here was
//! checked against the routes in its source (`seerr-team/seerr`) at the tag `v3.5.2`, and against
//! the OpenAPI file at that tag, which Seerr validates every request with: a parameter the file
//! does not list is refused, and a default the file gives is filled in. So each read sends every
//! parameter it depends on.
//!
//! Each request is a `GET`, and each was read in the route that serves it. None changes anything
//! in Seerr. Three of them make Seerr ask someone else, and that is the cost of the read:
//!
//! - `/status` asks GitHub for a newer release unless it is told not to. The tentacle tells it
//!   not to.
//! - `/request` asks every Sonarr and Radarr server for its quality profiles, once per page.
//!   Seerr keeps their answers for an hour.
//! - `/movie/{id}` and `/tv/{id}` ask TMDB for the title, and Seerr keeps that too.
//!
//! One write changes a server's defaults. It takes a `WritePermit` aimed at that one server, reads
//! the server's settings first and sends them back with only the named fields changed.
//!
//! `/status` is the one route here that Seerr answers without a key, so a probe does not show a
//! key Seerr refuses. The first other read does, and the breaker opens on it.

mod models;
#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use octarr_core::actions::WritePermit;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::cache::Cache;
use crate::contract::{Contract, Drift, VersionRange};
use crate::health::{Base, Health, Kind, Tentacle, TentacleId};
use crate::http::{
	Client, Connector, Credential, Error, Method, Request as HttpRequest, Secret, Settings,
};
use crate::paging::{self, Page, Paged, Walk};
use crate::settings_write::{may_spend, operation, spend, target};
use crate::{BoxFuture, Instant};

pub use models::{
	Issue, IssueStatus, IssueType, Media, MediaStatus, MediaType, MonitorNewItems, RadarrServer,
	Request, RequestStatus, Season, SeasonRequest, SeriesType, SonarrServer, Status, User,
};

use models::{Details, PageEnvelope};

/// The kind of server Seerr sends requests to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ServerKind {
	/// A Sonarr.
	Sonarr,
	/// A Radarr.
	Radarr,
}

impl ServerKind {
	/// The name Seerr's settings routes use for it.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Sonarr => "sonarr",
			Self::Radarr => "radarr",
		}
	}
}

/// The versions of Seerr that serve the API this tentacle was written for. Seerr began at 3.0:
/// the versions before it are Overseerr's and Jellyseerr's.
const VERSIONS: VersionRange = VersionRange {
	min: &[3],
	below: &[4],
};

/// The header Seerr reads its API key from.
const API_KEY_HEADER: &str = "X-Api-Key";

/// Every request, whatever its status, oldest first. A new request then lands on the last page,
/// so the pages before it hold still. Each parameter is sent because Seerr fills in the default
/// its OpenAPI file gives, and the default direction is newest first.
const REQUESTS_QUERY: &[(&str, &str)] = &[
	("filter", "all"),
	("sort", "added"),
	("sortDirection", "asc"),
	("mediaType", "all"),
];

/// Every issue, open or resolved. Left out, `filter` is filled in as `open`. Seerr lists issues
/// newest first and takes no direction.
const ISSUES_QUERY: &[(&str, &str)] = &[("filter", "all"), ("sort", "added")];

/// How long the tentacle keeps what it read, and how it walks the paged lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
	/// How long the Sonarr and Radarr servers stay fresh. They change when a user edits Seerr's
	/// settings.
	pub servers_ttl: Duration,
	/// How long the requests stay fresh. They change when a user asks for something, and when
	/// what was asked for arrives.
	pub requests_ttl: Duration,
	/// How long the issues stay fresh.
	pub issues_ttl: Duration,
	/// How the requests and the issues are walked.
	pub walk: Walk,
}

impl Default for Options {
	fn default() -> Self {
		Self {
			servers_ttl: Duration::from_secs(60),
			requests_ttl: Duration::from_secs(30),
			issues_ttl: Duration::from_secs(60),
			walk: Walk::default(),
		}
	}
}

/// One Seerr.
///
/// The lists come back behind an [`Arc`]: every caller inside the freshness window shares one
/// copy, read with one request per page.
#[derive(Debug)]
pub struct Seerr {
	base: Base,
	sonarr_servers: Cache<(), Arc<Vec<SonarrServer>>>,
	radarr_servers: Cache<(), Arc<Vec<RadarrServer>>>,
	requests: Cache<(), Arc<Paged<Request>>>,
	issues: Cache<(), Arc<Paged<Issue>>>,
}

impl Seerr {
	/// The connection settings of a Seerr at `base_url` that takes `api_key`.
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

	/// The tentacle for the Seerr the configuration calls `instance`.
	#[must_use]
	pub fn new(
		connector: &Connector,
		instance: &str,
		settings: Settings,
		options: Options,
	) -> Self {
		let base = Base::new(connector, TentacleId::new(Kind::Seerr, instance), settings);
		let client = base.client();

		Self {
			sonarr_servers: list(client, options.servers_ttl, "/api/v1/settings/sonarr"),
			radarr_servers: list(client, options.servers_ttl, "/api/v1/settings/radarr"),
			requests: paged(
				client,
				options.requests_ttl,
				options.walk,
				"/api/v1/request",
				REQUESTS_QUERY,
				|request: &Request| request.id,
			),
			issues: paged(
				client,
				options.issues_ttl,
				options.walk,
				"/api/v1/issue",
				ISSUES_QUERY,
				|issue: &Issue| issue.id,
			),
			base,
		}
	}

	/// What Seerr says about itself. Never cached: the probe reads the version from it.
	///
	/// Seerr answers this without a key, and would ask GitHub for a newer release on the way:
	/// `checkUpdateAvailable=false` keeps it from that.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn status(&self, deadline: Instant) -> Result<Status, Error> {
		let request = HttpRequest::get("/api/v1/status").query("checkUpdateAvailable", false);

		self.base.client().json(request, deadline).await
	}

	/// Every Sonarr server Seerr sends requests to, with what a request gets by default: the
	/// quality profile, the root folder, the tags and the season folders.
	///
	/// The profile's name is the one Seerr saved when the user picked the profile. It does not
	/// follow a rename in Sonarr, and the id can outlive the profile.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn sonarr_servers(&self, deadline: Instant) -> Result<Arc<Vec<SonarrServer>>, Error> {
		self.sonarr_servers.get(&(), deadline).await
	}

	/// Every Radarr server Seerr sends requests to, with what a request gets by default.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn radarr_servers(&self, deadline: Instant) -> Result<Arc<Vec<RadarrServer>>, Error> {
		self.radarr_servers.get(&(), deadline).await
	}

	/// Every request, oldest first, with what it is for, the seasons it asks for and who asked.
	///
	/// Seerr leaves out a request whose title was put on the blocklist after it was made. It
	/// serves the list in numbered pages only, so this is a best-effort read. When
	/// [`Paged::shift_seen`] is `true` the list kept changing while it was read, and a request
	/// may be missing from it. When it is `false` one can still have been missed: a caller that
	/// would act on a request being gone reads again first.
	///
	/// For each page Seerr asks every Sonarr and Radarr server for its quality profiles, out of
	/// a cache it keeps for an hour.
	///
	/// # Errors
	///
	/// Any [`Error`] of a page's request.
	pub async fn requests(&self, deadline: Instant) -> Result<Arc<Paged<Request>>, Error> {
		self.requests.get(&(), deadline).await
	}

	/// Every issue users reported, open or resolved, newest first. One read of Seerr's own
	/// database per page. Paged like the requests, and a best effort in the same way.
	///
	/// # Errors
	///
	/// Any [`Error`] of a page's request.
	pub async fn issues(&self, deadline: Instant) -> Result<Arc<Paged<Issue>>, Error> {
		self.issues.get(&(), deadline).await
	}

	/// What Seerr tracks of the movie TMDB calls `tmdb_id`, or `None` when it has no row for it.
	///
	/// Seerr has no route that reads the row alone. This one asks TMDB for the movie first, out
	/// of Seerr's own cache when it can, and answers 500 when TMDB does not give it: for an id
	/// TMDB has dropped, and while TMDB cannot be reached. That is an [`Error::Status`], and it
	/// counts against the breaker like any other 500. A caller that already holds the requests
	/// finds the status of a requested movie in [`Request::media`] at no cost. Never cached.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn movie(&self, tmdb_id: i64, deadline: Instant) -> Result<Option<Media>, Error> {
		self.media(format!("/api/v1/movie/{tmdb_id}"), deadline)
			.await
	}

	/// What Seerr tracks of the show TMDB calls `tmdb_id`, with the status of each season, or
	/// `None` when it has no row for it. The same cost and the same 500 as [`Seerr::movie`].
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn tv(&self, tmdb_id: i64, deadline: Instant) -> Result<Option<Media>, Error> {
		self.media(format!("/api/v1/tv/{tmdb_id}"), deadline).await
	}

	/// Every server of `arr` as Seerr writes it, with every field it keeps. Never cached: a write
	/// sends one of them back.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn server_settings_raw(
		&self,
		arr: ServerKind,
		deadline: Instant,
	) -> Result<Vec<Value>, Error> {
		let path = format!("/api/v1/settings/{}", arr.as_str());

		self.base
			.client()
			.json(HttpRequest::get(path), deadline)
			.await
	}

	/// Sets the fields `changes` names, such as `activeProfileId` or `activeDirectory`, on the
	/// server `server_id` of `arr`. The server's settings are read and sent back whole with only
	/// those fields changed; a permit that does not cover the server sends neither.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] for a permit for another server, an empty change or one that names the
	/// server's id, before anything is sent; [`Error::Status`] with 404 when Seerr has no such
	/// server; any [`Error`] of the requests.
	pub async fn set_server_defaults(
		&self,
		permit: &WritePermit,
		arr: ServerKind,
		server_id: i64,
		changes: &Map<String, Value>,
		deadline: Instant,
	) -> Result<(), Error> {
		let client = self.base.client();
		let named = format!("{}:{server_id}", arr.as_str());
		let aimed = (target::SERVER, named.as_str());

		if changes.is_empty() || changes.contains_key("id") {
			return Err(Error::Invalid(
				"a change of a server's defaults names fields other than its id",
			));
		}
		may_spend(permit, operation::SET_SERVER_DEFAULTS, client, aimed)?;

		let servers = self.server_settings_raw(arr, deadline).await?;
		let Some(mut server) = servers
			.into_iter()
			.find(|server| server.get("id").and_then(Value::as_i64) == Some(server_id))
		else {
			return Err(Error::Status {
				code: 404,
				body: "no such server".to_owned(),
			});
		};
		let Some(fields) = server.as_object_mut() else {
			return Err(Error::Invalid("a server's settings are not an object"));
		};
		for (key, value) in changes {
			fields.insert(key.clone(), value.clone());
		}

		let spend = spend(permit, operation::SET_SERVER_DEFAULTS, client, aimed)?;
		let request = HttpRequest::write(
			spend,
			Method::PUT,
			format!("/api/v1/settings/{}/{server_id}", arr.as_str()),
		)
		.json(&server);
		let sent = client.send(request, deadline).await.map(drop);

		// Whatever the answer, the server may have changed: the cached lists are read again
		self.sonarr_servers.invalidate(&());
		self.radarr_servers.invalidate(&());

		sent
	}

	async fn media(&self, path: String, deadline: Instant) -> Result<Option<Media>, Error> {
		let details: Details = self
			.base
			.client()
			.json(HttpRequest::get(path), deadline)
			.await?;

		Ok(details.media_info)
	}
}

/// A cache of a list Seerr returns whole.
fn list<T>(client: &Client, ttl: Duration, path: &'static str) -> Cache<(), Arc<Vec<T>>>
where
	T: DeserializeOwned + PartialEq + Send + Sync + 'static,
{
	let client = client.clone();

	Cache::new(ttl, move |&(), deadline| {
		let client = client.clone();

		Box::pin(async move {
			client
				.json(HttpRequest::get(path), deadline)
				.await
				.map(Arc::new)
		})
	})
}

/// A cache of a list Seerr returns in pages of `take` records after the first `skip`. `query` is
/// sent with every page and `id` names a record.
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
				let skip = u64::from(page.saturating_sub(1)) * u64::from(page_size);
				let mut request = HttpRequest::get(path)
					.query("take", page_size)
					.query("skip", skip);

				for (name, value) in query {
					request = request.query(name, value);
				}

				let client = &client;

				async move {
					let envelope: PageEnvelope<T> = client.json(request, deadline).await?;

					Ok(Page {
						total: Some(envelope.page_info.results),
						records: envelope.results,
					})
				}
			};

			paging::collect(walk, id, fetch).await.map(Arc::new)
		})
	})
}

impl Tentacle for Seerr {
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

impl Contract for Seerr {
	fn version(&self, deadline: Instant) -> BoxFuture<'_, Result<String, Error>> {
		Box::pin(async move { Ok(self.status(deadline).await?.version) })
	}

	/// Compares the version alone, so it asks Seerr nothing more. A build from the development
	/// branch has no version number and shows as drift.
	fn check<'a>(
		&'a self,
		version: &'a str,
		_deadline: Instant,
	) -> BoxFuture<'a, Result<Vec<Drift>, Error>> {
		Box::pin(async move { Ok(VERSIONS.drift("version", version).into_iter().collect()) })
	}
}
