//! The Prowlarr tentacle: reads of the indexers, their back-off and the health checks, over API
//! v1.
//!
//! Every path and field here was checked against the OpenAPI file and the controllers in
//! Prowlarr's source at the tag `v3.1.0.5799`. Each request is a `GET`, and each was read in the
//! controller that serves it: none changes anything in Prowlarr, and none asks an indexer
//! anything. The tentacle only reads: it has no method that takes a `WritePermit`.
//!
//! The healer reads the back-off before it starts a search: while Prowlarr holds an indexer
//! back, a search through it finds nothing and tells nothing.

mod models;
#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use crate::arr;
use crate::cache::Cache;
use crate::contract::{Contract, Drift, VersionRange};
use crate::health::{Base, Health, Kind, Tentacle, TentacleId};
use crate::http::{Connector, Error, Request, Secret, Settings};
use crate::{BoxFuture, Instant};

pub use crate::arr::{DownloadProtocol, SystemStatus};
pub use models::{HealthCheck, HealthCheckResult, Indexer, IndexerPrivacy, IndexerStatus};

/// The versions of Prowlarr that serve the API this tentacle was written for.
const VERSIONS: VersionRange = VersionRange {
	min: &[1],
	below: &[4],
};

/// The name Prowlarr gives itself in `system/status`.
const APP_NAME: &str = "Prowlarr";

/// How long the tentacle keeps what it read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
	/// How long the indexers stay fresh. They change when a user edits one.
	pub indexers_ttl: Duration,
	/// How long the indexers' back-off and the health checks stay fresh. They change when an
	/// indexer fails or answers again, and the shortest back-off is a minute.
	pub status_ttl: Duration,
}

impl Default for Options {
	fn default() -> Self {
		Self {
			indexers_ttl: Duration::from_secs(60),
			status_ttl: Duration::from_secs(10),
		}
	}
}

/// One Prowlarr.
///
/// The lists come back behind an [`Arc`]: every caller inside the freshness window shares one
/// copy, read with one request.
#[derive(Debug)]
pub struct Prowlarr {
	base: Base,
	indexers: Cache<(), Arc<Vec<Indexer>>>,
	indexer_statuses: Cache<(), Arc<Vec<IndexerStatus>>>,
	health_checks: Cache<(), Arc<Vec<HealthCheck>>>,
}

impl Prowlarr {
	/// The connection settings of a Prowlarr at `base_url` that takes `api_key`.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] when `base_url` is not a plain HTTP or HTTPS address.
	pub fn settings(base_url: &str, api_key: Secret) -> Result<Settings, Error> {
		arr::settings(base_url, api_key)
	}

	/// The tentacle for the Prowlarr the configuration calls `instance`.
	#[must_use]
	pub fn new(
		connector: &Connector,
		instance: &str,
		settings: Settings,
		options: Options,
	) -> Self {
		let base = Base::new(
			connector,
			TentacleId::new(Kind::Prowlarr, instance),
			settings,
		);
		let client = base.client();

		Self {
			indexers: arr::list(client, options.indexers_ttl, "/api/v1/indexer"),
			indexer_statuses: arr::list(client, options.status_ttl, "/api/v1/indexerstatus"),
			health_checks: arr::list(client, options.status_ttl, "/api/v1/health"),
			base,
		}
	}

	/// What Prowlarr says about itself. Never cached: the probe reads the version from it.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn system_status(&self, deadline: Instant) -> Result<SystemStatus, Error> {
		self.base
			.client()
			.json(Request::get("/api/v1/system/status"), deadline)
			.await
	}

	/// Every indexer, enabled or not.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn indexers(&self, deadline: Instant) -> Result<Arc<Vec<Indexer>>, Error> {
		self.indexers.get(&(), deadline).await
	}

	/// The back-off of every indexer Prowlarr holds back right now, after it failed.
	///
	/// Prowlarr lists only those: an indexer that is not here is not backed off. One that is
	/// here can have come back since the list was read, which
	/// [`IndexerStatus::disabled_at`] tells.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn indexer_statuses(
		&self,
		deadline: Instant,
	) -> Result<Arc<Vec<IndexerStatus>>, Error> {
		self.indexer_statuses.get(&(), deadline).await
	}

	/// What Prowlarr's own health checks found the last time they ran. Empty when they found
	/// nothing. This is the app's view of itself, not the tentacle's [`Tentacle::health`].
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn health_checks(&self, deadline: Instant) -> Result<Arc<Vec<HealthCheck>>, Error> {
		self.health_checks.get(&(), deadline).await
	}
}

impl Tentacle for Prowlarr {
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

impl Contract for Prowlarr {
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
