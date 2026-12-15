//! The gluetun tentacle: reads of the VPN's status, the forwarded port and the public address,
//! over the HTTP control server.
//!
//! Every path and field here was checked against `internal/server` in gluetun's source at the
//! tag `v3.41.3`. Each request is a `GET`, and each was read in the handler that serves it: all
//! four answer from what gluetun holds in memory and change nothing. The same paths take a
//! `PUT` that stops the VPN or sets the ports, which this tentacle never sends: it only reads
//! and has no method that takes a `WritePermit`.
//!
//! # The control server's roles
//!
//! gluetun guards its control server per route. Its configuration lists roles, and each role
//! names an authentication and the routes it opens. The tentacle supports two of the three
//! authentications: none, and an API key in `X-API-Key`. The role octarr uses must list all four
//! routes it reads:
//!
//! ```text
//! GET /v1/version
//! GET /v1/vpn/status
//! GET /v1/portforward
//! GET /v1/publicip/ip
//! ```
//!
//! gluetun answers 401 both to a wrong key and to a route that no role opens, and nothing in the
//! answer tells the two apart. So a route left out of the role reads as a refused credential,
//! and opens the breaker for the whole tentacle.
//!
//! # The forwarded port
//!
//! Until 3.41 gluetun served the forwarded port at `/v1/openvpn/portforwarded`. That route now
//! only redirects and goes away with gluetun 4. The tentacle reads `/v1/portforward`, and its
//! contract check reports a gluetun where only the old route answers as drift.
//!
//! The check asks the old route only of a gluetun that says it has no `/v1/portforward`. A
//! current gluetun is never asked for it: its role need not open the old route, and the 401 for
//! a route that is not open would open the breaker. A gluetun whose version is outside the
//! range is reported by its version alone, and neither route is asked for: 3.39 and 3.40 answer
//! 401 for the current route, which they do not know, and a route that fails would take the
//! drift that is already known with it.

mod models;
#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use serde::de::DeserializeOwned;

use crate::cache::Cache;
use crate::contract::{Contract, Drift, VersionRange, version_numbers};
use crate::health::{Base, Health, Kind, Tentacle, TentacleId};
use crate::http::{Client, Connector, Credential, Error, Request, Secret, Settings};
use crate::{BoxFuture, Instant};

pub use models::{Build, ForwardedPorts, PublicIp, VpnStatus};

use models::StatusAnswer;

/// The versions of gluetun that serve the routes this tentacle was written for: `/v1/portforward`
/// came with 3.41.
const VERSIONS: VersionRange = VersionRange {
	min: &[3, 41],
	below: &[4],
};

/// The header gluetun reads an API key from.
const API_KEY_HEADER: &str = "x-api-key";

/// Where gluetun serves the forwarded port.
const PORT_FORWARD: &str = "/v1/portforward";

/// Where gluetun served the forwarded port before 3.41.
const OLD_PORT_FORWARD: &str = "/v1/openvpn/portforwarded";

/// How the control server's role for octarr authenticates a request.
#[derive(Debug, Clone)]
pub enum Auth {
	/// The role's authentication is `none`.
	None,
	/// The role's authentication is `apikey`: the key goes in `X-API-Key`.
	ApiKey(Secret),
}

/// How long the tentacle keeps what it read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
	/// How long the VPN's status and the forwarded port stay fresh. Both change when the tunnel
	/// drops or comes back.
	pub status_ttl: Duration,
	/// How long the public address stays fresh. It changes only when the tunnel reconnects.
	pub public_ip_ttl: Duration,
}

impl Default for Options {
	fn default() -> Self {
		Self {
			status_ttl: Duration::from_secs(5),
			public_ip_ttl: Duration::from_secs(60),
		}
	}
}

/// One gluetun.
#[derive(Debug)]
pub struct Gluetun {
	base: Base,
	vpn_status: Cache<(), VpnStatus>,
	forwarded_ports: Cache<(), ForwardedPorts>,
	public_ip: Cache<(), Arc<PublicIp>>,
}

impl Gluetun {
	/// The connection settings of a gluetun whose control server is at `base_url` and takes
	/// `auth`.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] when `base_url` is not a plain HTTP or HTTPS address.
	pub fn settings(base_url: &str, auth: Auth) -> Result<Settings, Error> {
		let credential = match auth {
			Auth::None => Credential::None,
			Auth::ApiKey(key) => Credential::Header {
				name: API_KEY_HEADER,
				value: key,
			},
		};

		Settings::new(base_url, credential)
	}

	/// The tentacle for the gluetun the configuration calls `instance`.
	#[must_use]
	pub fn new(
		connector: &Connector,
		instance: &str,
		settings: Settings,
		options: Options,
	) -> Self {
		let base = Base::new(
			connector,
			TentacleId::new(Kind::Gluetun, instance),
			settings,
		);
		let client = base.client();

		Self {
			vpn_status: cached(
				client,
				options.status_ttl,
				"/v1/vpn/status",
				|answer: StatusAnswer| answer.status,
			),
			forwarded_ports: cached(client, options.status_ttl, PORT_FORWARD, |ports| ports),
			public_ip: cached(client, options.public_ip_ttl, "/v1/publicip/ip", Arc::new),
			base,
		}
	}

	/// The build gluetun runs. Never cached: the probe reads the version from it.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn build(&self, deadline: Instant) -> Result<Build, Error> {
		self.base
			.client()
			.json(Request::get("/v1/version"), deadline)
			.await
	}

	/// Where the VPN stands. Only [`VpnStatus::Running`] says the tunnel is up.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn vpn_status(&self, deadline: Instant) -> Result<VpnStatus, Error> {
		self.vpn_status.get(&(), deadline).await
	}

	/// The ports the VPN provider forwards. [`ForwardedPorts::port`] is `None` when it forwards
	/// none, which is an answer and not an error.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request. A gluetun older than 3.41 has no such route: 3.39 and 3.40
	/// answer 401, which reads as a refused credential, and older ones answer 400.
	pub async fn forwarded_ports(&self, deadline: Instant) -> Result<ForwardedPorts, Error> {
		self.forwarded_ports.get(&(), deadline).await
	}

	/// The address the tunnel reaches the internet from. [`PublicIp::ip`] is `None` while
	/// gluetun does not know it.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn public_ip(&self, deadline: Instant) -> Result<Arc<PublicIp>, Error> {
		self.public_ip.get(&(), deadline).await
	}
}

/// A cache of what `path` answers, as `keep` makes of it.
fn cached<A, T>(
	client: &Client,
	ttl: Duration,
	path: &'static str,
	keep: fn(A) -> T,
) -> Cache<(), T>
where
	A: DeserializeOwned + 'static,
	T: Clone + PartialEq + Send + Sync + 'static,
{
	let client = client.clone();

	Cache::new(ttl, move |&(), deadline| {
		let client = client.clone();

		Box::pin(async move {
			client
				.json::<A>(Request::get(path), deadline)
				.await
				.map(keep)
		})
	})
}

impl Tentacle for Gluetun {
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

impl Contract for Gluetun {
	fn version(&self, deadline: Instant) -> BoxFuture<'_, Result<String, Error>> {
		Box::pin(async move { Ok(self.build(deadline).await?.version) })
	}

	fn check<'a>(
		&'a self,
		version: &'a str,
		deadline: Instant,
	) -> BoxFuture<'a, Result<Vec<Drift>, Error>> {
		Box::pin(async move {
			let client = self.base.client();
			let numbers = version_numbers(version);
			let route_drift = || Drift {
				what: "port forward route".to_owned(),
				expected: PORT_FORWARD.to_owned(),
				found: OLD_PORT_FORWARD.to_owned(),
			};

			// An image built from the main branch calls itself `latest`, which no range can
			// place. Such a build is checked by its routes alone
			let mut drifts = if numbers.is_empty() {
				Vec::new()
			} else {
				VERSIONS.drift("version", version).into_iter().collect()
			};

			// A version outside the range is the answer, and the routes are not asked for. They
			// depend on the version: a route that fails, or answers in a shape this tentacle
			// does not know, would take the drift that is known with it. And 3.39 and 3.40
			// answer 401 for the current route, which they do not know, and that would open the
			// breaker as a refused credential does
			if !drifts.is_empty() {
				return Ok(drifts);
			}

			let current = client
				.json::<ForwardedPorts>(Request::get(PORT_FORWARD), deadline)
				.await;

			match current {
				Ok(_) => {}
				// No such route, said without a 401: a build without a version from before 3.39
				Err(Error::Status {
					code: 400 | 404, ..
				}) => {
					let old = client.send(Request::get(OLD_PORT_FORWARD), deadline).await;

					// Neither route answers: this is not a gluetun the check can say more about
					if old.is_err() {
						return current.map(|_| drifts);
					}

					drifts.push(route_drift());
				}
				Err(error) => return Err(error),
			}

			Ok(drifts)
		})
	}
}
