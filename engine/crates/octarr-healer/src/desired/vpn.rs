//! The one network interface octarr may bind a download client to.

use std::fmt;
use std::str::FromStr;

/// The name of the only interface a plan may bind a client to.
const TUN0: &str = "tun0";

/// The VPN tunnel interface, `tun0`: the only interface octarr ever binds a download client to.
///
/// The type has no other value. [`VpnInterface::new`] (and parsing, which calls it) refuses every
/// other name: `eth0`, `ens18`, `lo`, an empty name, whitespace, wildcards, and other tunnels such
/// as `tun1` or `wg0` too, so a plan cannot carry anything but `tun0` whatever the document or
/// the client said. Binding a client anywhere else would send its traffic around the VPN.
///
/// ```
/// use octarr_healer::desired::VpnInterface;
///
/// assert_eq!(VpnInterface::new("tun0")?, VpnInterface::TUN0);
/// assert_eq!(VpnInterface::TUN0.as_str(), "tun0");
/// assert!(VpnInterface::new("eth0").is_err());
/// assert!(VpnInterface::new("wg0").is_err());
/// assert!(VpnInterface::new("tun*").is_err());
/// # Ok::<(), octarr_healer::desired::NotAVpnInterface>(())
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VpnInterface {
	// Private, so no value can be made but through `new` or `TUN0`
	_only: (),
}

impl VpnInterface {
	/// `tun0`.
	pub const TUN0: Self = Self { _only: () };

	/// The interface named `name`, if it is `tun0`.
	pub fn new(name: &str) -> Result<Self, NotAVpnInterface> {
		if Self::is_vpn_name(name) {
			Ok(Self::TUN0)
		} else {
			Err(NotAVpnInterface(name.to_owned()))
		}
	}

	/// Whether `name` is the interface a client may be bound to: exactly `tun0`.
	#[must_use]
	pub fn is_vpn_name(name: &str) -> bool {
		name == TUN0
	}

	/// The interface's name, `tun0`.
	#[must_use]
	pub const fn as_str(&self) -> &'static str {
		TUN0
	}
}

impl fmt::Display for VpnInterface {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(TUN0)
	}
}

impl FromStr for VpnInterface {
	type Err = NotAVpnInterface;

	fn from_str(name: &str) -> Result<Self, Self::Err> {
		Self::new(name)
	}
}

/// A name that is not the VPN tunnel interface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotAVpnInterface(pub String);

impl fmt::Display for NotAVpnInterface {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(
			f,
			"{:?} is not the VPN tunnel interface: a client can only be bound to `tun0`",
			self.0
		)
	}
}

impl std::error::Error for NotAVpnInterface {}
