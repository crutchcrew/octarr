//! gluetun's records, as far as octarr reads them.
//!
//! Checked against `internal/server` and `internal/models` in gluetun's source at the tag
//! `v3.41.3`. No record has an id. Every field that is missing or null reads as empty, with one
//! exception: an answer about the forwarded port that names no port at all is refused, so that
//! "no port is forwarded" is only ever something gluetun said.

use std::net::IpAddr;

use serde::{Deserialize, Deserializer, Serialize};

use crate::http::{or_default, tolerant_enum};
use crate::time::{Timestamp, lenient};

tolerant_enum! {
	/// Where the VPN stands. `LoopStatus` in gluetun's source.
	pub enum VpnStatus {
		/// The tunnel is coming up.
		Starting => "starting",
		/// The tunnel is up.
		Running => "running",
		/// The tunnel is going down.
		Stopping => "stopping",
		/// The tunnel is down because it was told to be.
		Stopped => "stopped",
		/// The tunnel went down by itself. gluetun brings it up again.
		Crashed => "crashed",
		/// The tunnel's program ended without an error.
		Completed => "completed",
	}
}

/// The answer of `GET /v1/vpn/status`.
#[derive(Debug, Deserialize)]
pub(super) struct StatusAnswer {
	#[serde(default)]
	pub status: VpnStatus,
}

/// The build gluetun runs. `BuildInformation` in gluetun's source.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Build {
	/// The version: a tag such as `v3.41.3`, or `latest` for an image built from the main
	/// branch. Empty when gluetun sends none.
	#[serde(default, deserialize_with = "or_default")]
	pub version: String,
	/// The commit it was built from.
	#[serde(default)]
	pub commit: Option<String>,
	/// When it was built.
	#[serde(default, deserialize_with = "lenient")]
	pub created: Option<Timestamp>,
}

/// The ports the VPN provider forwards to gluetun.
///
/// `GET /v1/portforward` answers `{"port": 5914, "ports": [5914]}`, and `{"port": 0, "ports":
/// null}` or `{"port": 0, "ports": []}` while none is forwarded. `port` is the first of `ports`
/// and goes away with gluetun 4, so `ports` is read first and `port` only without it.
///
/// A download client is reachable from outside on [`ForwardedPorts::port`], when it listens on
/// that port.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "PortsAnswer")]
pub struct ForwardedPorts {
	/// Every forwarded port, in gluetun's order, each once. Empty when none is forwarded. Never
	/// holds 0, which is how gluetun writes "none".
	pub ports: Vec<u16>,
}

impl ForwardedPorts {
	/// The forwarded port, or `None` when gluetun forwards none: the provider has no port
	/// forwarding, it is turned off, or the tunnel is not up yet. With several ports, the first.
	///
	/// `None` is an answer, not a failure. A gluetun that could not be asked is an error of the
	/// read instead.
	#[must_use]
	pub fn port(&self) -> Option<u16> {
		self.ports.first().copied()
	}
}

/// The answer of `GET /v1/portforward`. `portsWrapper` in gluetun's source.
#[derive(Deserialize)]
struct PortsAnswer {
	#[serde(default)]
	port: Field<u16>,
	#[serde(default)]
	ports: Field<Vec<u16>>,
}

/// One key of an answer, with a null told from a key that is not there: gluetun writes a null
/// list of ports while its port forwarding is off, and an answer without the key is not
/// gluetun's.
#[derive(Default)]
enum Field<T> {
	#[default]
	Missing,
	Null,
	Value(T),
}

impl<T> Field<T> {
	fn value(self) -> Option<T> {
		match self {
			Self::Missing | Self::Null => None,
			Self::Value(value) => Some(value),
		}
	}
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Field<T> {
	fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		// Serde calls this only for a key that is there
		Option::<T>::deserialize(deserializer).map(|value| value.map_or(Self::Null, Self::Value))
	}
}

impl TryFrom<PortsAnswer> for ForwardedPorts {
	type Error = &'static str;

	fn try_from(answer: PortsAnswer) -> Result<Self, Self::Error> {
		// An answer with neither key is not gluetun's, and must not read as "none forwarded"
		if matches!(
			(&answer.port, &answer.ports),
			(Field::Missing, Field::Missing)
		) {
			return Err("the answer names no forwarded port");
		}

		let mut ports = Vec::new();

		for port in answer.ports.value().unwrap_or_default() {
			if port != 0 && !ports.contains(&port) {
				ports.push(port);
			}
		}

		if ports.is_empty() {
			ports.extend(answer.port.value().filter(|port| *port != 0));
		}

		Ok(Self { ports })
	}
}

/// The address the tunnel reaches the internet from, and where it is. `PublicIP` in gluetun's
/// source. gluetun asks a public service for it when the tunnel comes up, so all of it is empty
/// until then.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct PublicIp {
	/// The address. `None` while gluetun does not know it: it then writes an empty string.
	#[serde(default, rename = "public_ip", deserialize_with = "address")]
	pub ip: Option<IpAddr>,
	/// The country the address is in.
	#[serde(default)]
	pub country: Option<String>,
	/// The region.
	#[serde(default)]
	pub region: Option<String>,
	/// The city.
	#[serde(default)]
	pub city: Option<String>,
	/// The host name of the address.
	#[serde(default)]
	pub hostname: Option<String>,
	/// The coordinates, as `latitude,longitude`.
	#[serde(default)]
	pub location: Option<String>,
	/// Who the address belongs to: with a VPN, the provider's host.
	#[serde(default)]
	pub organization: Option<String>,
	/// The postal code.
	#[serde(default)]
	pub postal_code: Option<String>,
	/// The time zone there.
	#[serde(default)]
	pub timezone: Option<String>,
}

/// Reads an IP address, or `None` when the field is absent, null, empty or not an address.
fn address<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<IpAddr>, D::Error> {
	let raw = Option::<String>::deserialize(deserializer)?;

	Ok(raw.and_then(|text| text.trim().parse().ok()))
}
