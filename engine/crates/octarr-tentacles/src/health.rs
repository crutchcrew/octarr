//! What every tentacle is: an identity, a health snapshot and a probe.

use std::fmt;
use std::sync::Arc;

use serde::{Serialize, Serializer};

use crate::breaker::BreakerSnapshot;
use crate::contract::{Contract, ContractProbe, ContractStatus};
use crate::http::{Client, Connector, ErrorClass, Settings};
use crate::{BoxFuture, Instant};

/// The app a tentacle reaches into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
	/// Bazarr
	Bazarr,
	/// `FlareSolverr`
	FlareSolverr,
	/// gluetun
	Gluetun,
	/// Jellyfin
	Jellyfin,
	/// ntfy
	Ntfy,
	/// Prowlarr
	Prowlarr,
	/// qBittorrent
	QBittorrent,
	/// Radarr
	Radarr,
	/// Seerr
	Seerr,
	/// Sonarr
	Sonarr,
	/// Transmission
	Transmission,
}

impl Kind {
	/// The kind in lower case, as counters and logs name it.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Bazarr => "bazarr",
			Self::FlareSolverr => "flaresolverr",
			Self::Gluetun => "gluetun",
			Self::Jellyfin => "jellyfin",
			Self::Ntfy => "ntfy",
			Self::Prowlarr => "prowlarr",
			Self::QBittorrent => "qbittorrent",
			Self::Radarr => "radarr",
			Self::Seerr => "seerr",
			Self::Sonarr => "sonarr",
			Self::Transmission => "transmission",
		}
	}
}

/// Which tentacle: the app's kind and the name of this instance of it. A stack can run two of one
/// app, so the kind alone does not say which.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TentacleId {
	/// The app.
	pub kind: Kind,
	/// The instance, as the configuration names it.
	pub instance: Arc<str>,
}

impl TentacleId {
	/// The id of the `instance` of `kind`.
	#[must_use]
	pub fn new(kind: Kind, instance: &str) -> Self {
		Self {
			kind,
			instance: Arc::from(instance),
		}
	}
}

impl fmt::Display for TentacleId {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "{}/{}", self.kind.as_str(), self.instance)
	}
}

impl Serialize for TentacleId {
	fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
		serializer.collect_str(self)
	}
}

/// The last failure of a tentacle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LastError {
	/// When it happened.
	pub at: Instant,
	/// What kind of failure it was.
	pub class: ErrorClass,
}

/// One tentacle's health at one moment. The Apps page lists these.
///
/// The times are on the tentacles' clock ([`Instant`]). To show one as a wall-clock time, take
/// `now - at.elapsed()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Health {
	/// Which tentacle.
	pub id: TentacleId,
	/// Whether the app answered the last request that was sent, with any status. `false` until
	/// the first answer.
	pub reachable: bool,
	/// The app's version, once a probe has read it.
	pub version: Option<String>,
	/// Whether the app is the one the tentacle was written for.
	pub contract: ContractStatus,
	/// The breaker's state and when it lets the next request through.
	pub breaker: BreakerSnapshot,
	/// The last failure, if any.
	pub last_error: Option<LastError>,
	/// When a request last succeeded.
	pub last_success: Option<Instant>,
}

/// What every tentacle exposes, whatever app it reaches into.
pub trait Tentacle: Send + Sync {
	/// Which tentacle this is.
	fn id(&self) -> &TentacleId;

	/// The health as it stands, without a request.
	fn health(&self) -> Health;

	/// Reads the app's version, checks the contract again if the version changed, and returns the
	/// health after that. The head calls this at start and on a timer. It never fails: a probe
	/// that cannot reach the app shows in the snapshot.
	fn probe(&self, deadline: Instant) -> BoxFuture<'_, Health>;
}

/// The parts every tentacle is built from: its HTTP client and its contract probe. A tentacle
/// holds one and hands [`Tentacle`]'s three methods to it.
#[derive(Debug)]
pub struct Base {
	client: Client,
	contract: ContractProbe,
}

impl Base {
	/// The base of the tentacle `id`, reaching the app at `settings`.
	#[must_use]
	pub fn new(connector: &Connector, id: TentacleId, settings: Settings) -> Self {
		Self {
			client: connector.client(id, settings),
			contract: ContractProbe::default(),
		}
	}

	/// The tentacle's HTTP client.
	#[must_use]
	pub const fn client(&self) -> &Client {
		&self.client
	}

	/// Which tentacle this is.
	#[must_use]
	pub fn id(&self) -> &TentacleId {
		self.client.id()
	}

	/// The health as it stands.
	#[must_use]
	pub fn health(&self) -> Health {
		let vitals = self.client.vitals();

		Health {
			id: self.client.id().clone(),
			reachable: vitals.reachable,
			version: self.contract.version(),
			contract: self.contract.status(),
			breaker: self.client.breaker().snapshot(),
			last_error: vitals.last_error,
			last_success: vitals.last_success,
		}
	}

	/// Runs the contract probe with `contract` and returns the health after it.
	pub async fn probe(&self, contract: &dyn Contract, deadline: Instant) -> Health {
		// A failed probe is not lost: the client recorded it, and the snapshot shows it
		let _ = self.contract.run(contract, deadline).await;

		self.health()
	}
}
