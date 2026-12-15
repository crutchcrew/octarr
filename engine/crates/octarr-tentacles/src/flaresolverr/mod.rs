//! The FlareSolverr tentacle: one read, of the index that says FlareSolverr is ready.
//!
//! Checked against `flaresolverr.py`, `flaresolverr_service.py` and `utils.py` in FlareSolverr's
//! source at the tag `v3.5.2`. `GET /` answers from two values FlareSolverr keeps since it
//! started, its version and the user agent of its browser: it starts no browser and changes
//! nothing. FlareSolverr takes no credential.
//!
//! The endpoint that solves a challenge is not modelled: octarr never asks FlareSolverr to fetch
//! a page. Prowlarr does that, and octarr only wants to know whether it can.

mod models;
#[cfg(test)]
mod tests;

use crate::contract::{Contract, Drift, VersionRange};
use crate::health::{Base, Health, Kind, Tentacle, TentacleId};
use crate::http::{Connector, Credential, Error, Request, Settings};
use crate::{BoxFuture, Instant};

pub use models::{Index, READY_MESSAGE};

/// The versions of FlareSolverr that serve the index this tentacle was written for. Version 3
/// is the rewrite in Python: the index has the same three fields at `v3.0.0` and at `v3.5.2`.
const VERSIONS: VersionRange = VersionRange {
	min: &[3],
	below: &[4],
};

/// What can be tuned in the tentacle. Nothing yet: it keeps nothing it read. The type is here
/// so that every tentacle is built the same way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Options {}

/// One FlareSolverr.
#[derive(Debug)]
pub struct FlareSolverr {
	base: Base,
}

impl FlareSolverr {
	/// The connection settings of a FlareSolverr at `base_url`.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] when `base_url` is not a plain HTTP or HTTPS address.
	pub fn settings(base_url: &str) -> Result<Settings, Error> {
		Settings::new(base_url, Credential::None)
	}

	/// The tentacle for the FlareSolverr the configuration calls `instance`.
	#[must_use]
	pub fn new(
		connector: &Connector,
		instance: &str,
		settings: Settings,
		_options: Options,
	) -> Self {
		Self {
			base: Base::new(
				connector,
				TentacleId::new(Kind::FlareSolverr, instance),
				settings,
			),
		}
	}

	/// What FlareSolverr says about itself: that it is ready, its version and the user agent of
	/// its browser. Never cached: the probe reads the version from it.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn index(&self, deadline: Instant) -> Result<Index, Error> {
		self.base.client().json(Request::get("/"), deadline).await
	}
}

impl Tentacle for FlareSolverr {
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

impl Contract for FlareSolverr {
	fn version(&self, deadline: Instant) -> BoxFuture<'_, Result<String, Error>> {
		Box::pin(async move { Ok(self.index(deadline).await?.version) })
	}

	fn check<'a>(
		&'a self,
		version: &'a str,
		deadline: Instant,
	) -> BoxFuture<'a, Result<Vec<Drift>, Error>> {
		Box::pin(async move {
			let index = self.index(deadline).await?;
			let mut drifts: Vec<Drift> = VERSIONS.drift("version", version).into_iter().collect();

			// Another app that answers JSON on `/` would otherwise pass on its version alone
			if !index.is_ready() {
				drifts.push(Drift {
					what: "message".to_owned(),
					expected: READY_MESSAGE.to_owned(),
					found: index.message.unwrap_or_default(),
				});
			}

			Ok(drifts)
		})
	}
}
