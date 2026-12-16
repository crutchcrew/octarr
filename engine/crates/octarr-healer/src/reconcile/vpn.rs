//! The VPN reconciler: the download clients follow gluetun.
//!
//! - The client listens on the port the provider forwards. When gluetun forwards none, the
//!   incident says so and nothing is proposed: there is no port to set, and setting another
//!   would only retry into nothing. A reconnect that brings a new port moves the client to it.
//! - The client's session is bound to `tun0`. Any other interface, or none, is set back.
//! - When gluetun does not answer, or answers with a status octarr does not know, that is one
//!   incident for all of it. The kernel is told of the outage, so no playbook counts strikes
//!   against downloads meanwhile, and nothing is proposed until gluetun answers again.

use crate::cause::Cause;
use crate::desired::VpnInterface;

use super::Pass;
use super::fleet::{ClientVpn, Tunnel, VpnRead};
use super::store;
use super::write::{CLIENT_PORT, CLIENT_TUNNEL, FleetWrite};

/// The outage the kernel is told of while the tunnel can't be relied on.
pub(crate) const OUTAGE: &str = "vpn";

/// The one incident for a gluetun that does not answer or does not run.
pub(crate) const TUNNEL_INCIDENT: &str = "vpn:tunnel";

/// The incident for a tunnel that forwards no port.
pub(crate) const PORT_INCIDENT: &str = "vpn:forwarded-port";

/// What the reconciler did in one pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct VpnOutcome {
	/// Whether the tunnel could not be relied on, so nothing was proposed.
	pub paused: bool,
	/// The actions proposed.
	pub proposed: Vec<String>,
	/// What the pass read, for the client panel.
	pub read: Option<VpnRead>,
}

#[expect(
	clippy::too_many_lines,
	reason = "The tunnel, the interface and the port in their order; each step is short"
)]
pub(crate) async fn reconcile(pass: &Pass<'_>) -> Result<VpnOutcome, String> {
	let read = pass.fleet.vpn(pass.deadline).await;
	let mut outcome = VpnOutcome {
		read: Some(read.clone()),
		..VpnOutcome::default()
	};

	let trouble = match &read.tunnel {
		Tunnel::Unreachable(why) => Some(format!("gluetun does not answer: {why}")),
		Tunnel::Up {
			unknown_status: Some(status),
			..
		} => Some(format!(
			"gluetun reports a status octarr does not know ({status}); nothing is done on it"
		)),
		Tunnel::Up { running: false, .. } => Some("the VPN tunnel is not running".to_owned()),
		Tunnel::Absent | Tunnel::Up { .. } => None,
	};

	if let Some(trouble) = trouble {
		let clients: Vec<&str> = read
			.clients
			.iter()
			.map(|client| client.name.as_str())
			.collect();
		let detail = if clients.is_empty() {
			trouble.clone()
		} else {
			format!(
				"{trouble}. Affected: {}. No strikes are counted and nothing is changed until it \
				 answers again.",
				clients.join(", ")
			)
		};
		store::open_incident(
			pass.db,
			TUNNEL_INCIDENT,
			Cause::VpnDown.id(),
			"The VPN can't be relied on",
			&detail,
			pass.now,
		)
		.await
		.map_err(|error| error.to_string())?;
		pass.actions
			.outage(OUTAGE, Some(&trouble))
			.await
			.map_err(|error| error.to_string())?;
		outcome.paused = true;
		return Ok(outcome);
	}

	store::resolve_incident(pass.db, TUNNEL_INCIDENT, pass.now)
		.await
		.map_err(|error| error.to_string())?;
	pass.actions
		.outage(OUTAGE, None)
		.await
		.map_err(|error| error.to_string())?;

	for client in read.clients.iter().filter(|client| client.reachable) {
		if !bound_to_tunnel(client) && !pass.gate.is_paused(&client.name) {
			let write = FleetWrite::ClientPreferences {
				client: client.name.clone(),
				bind_tunnel: true,
				listen_port: None,
				max_active_downloads: None,
				dont_count_slow_torrents: None,
				excluded_file_names: None,
			};
			let description = format!(
				"Bind {} to {} (it is bound to {})",
				client.name,
				VpnInterface::TUN0,
				client.interface.as_deref().unwrap_or("any interface")
			);
			if let Some(id) = pass.propose(CLIENT_TUNNEL, &write, description).await? {
				outcome.proposed.push(id);
			}
		}
	}

	let Tunnel::Up {
		forwarded_port: port,
		..
	} = read.tunnel
	else {
		return Ok(outcome);
	};

	match port {
		None => {
			store::open_incident(
				pass.db,
				PORT_INCIDENT,
				Cause::ClientNotConnectable.id(),
				"The VPN forwards no port",
				"gluetun reports no forwarded port, so peers can't connect in. The client's \
				 listen port is left as it is until the provider forwards one.",
				pass.now,
			)
			.await
			.map_err(|error| error.to_string())?;
		}
		Some(port) => {
			store::resolve_incident(pass.db, PORT_INCIDENT, pass.now)
				.await
				.map_err(|error| error.to_string())?;
			for client in read.clients.iter().filter(|client| client.reachable) {
				if client.listen_port == Some(port) || pass.gate.is_paused(&client.name) {
					continue;
				}
				let write = FleetWrite::ClientPreferences {
					client: client.name.clone(),
					bind_tunnel: false,
					listen_port: Some(port),
					max_active_downloads: None,
					dont_count_slow_torrents: None,
					excluded_file_names: None,
				};
				let description = format!(
					"Set {}'s listen port to the forwarded port {port} (it listens on {})",
					client.name,
					client
						.listen_port
						.map_or_else(|| "no port".to_owned(), |port| port.to_string())
				);
				if let Some(id) = pass.propose(CLIENT_PORT, &write, description).await? {
					outcome.proposed.push(id);
				}
			}
		}
	}

	Ok(outcome)
}

fn bound_to_tunnel(client: &ClientVpn) -> bool {
	client
		.interface
		.as_deref()
		.is_some_and(VpnInterface::is_vpn_name)
}
