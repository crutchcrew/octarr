//! qBittorrent's own preferences: what is read of them, and the few that octarr may change.
//!
//! A change is a [`PreferenceChange`], which has no field that takes an interface name: the only
//! interface it can bind the session to is [`TUNNEL_INTERFACE`]. The body is checked once more
//! before it is sent, so not even a key added here later can carry another one.

use serde_json::{Map, Value};

/// The one network interface octarr binds a qBittorrent session to: the VPN tunnel.
pub const TUNNEL_INTERFACE: &str = "tun0";

/// The preferences octarr reads, as the client holds them now.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PreferencesRead {
	/// The port the client listens on for peers.
	pub listen_port: Option<u16>,
	/// The interface the session is bound to; `None` is any.
	pub interface: Option<String>,
	/// How many downloads run at once; `None` when queueing does not limit them.
	pub max_active_downloads: Option<i64>,
	/// Whether slow torrents count against the active limit.
	pub dont_count_slow_torrents: Option<bool>,
	/// File-name patterns the client never downloads, one per line.
	pub excluded_file_names: Option<String>,
	/// The global download limit, in bytes per second; `None` is no limit.
	pub download_limit: Option<u64>,
	/// The global upload limit, in bytes per second; `None` is no limit.
	pub upload_limit: Option<u64>,
	/// Every preference as the client wrote it, for the outside-changes log. It holds the web
	/// UI's credentials too, so it is only ever kept masked.
	pub raw: Map<String, Value>,
}

impl PreferencesRead {
	pub(super) fn from_raw(raw: Map<String, Value>) -> Self {
		let int = |key: &str| raw.get(key).and_then(Value::as_i64);
		let text = |key: &str| raw.get(key).and_then(Value::as_str).map(str::to_owned);
		let limit = |key: &str| {
			int(key)
				.and_then(|value| u64::try_from(value).ok())
				.filter(|v| *v > 0)
		};

		Self {
			listen_port: int("listen_port")
				.and_then(|port| u16::try_from(port).ok())
				.filter(|port| *port > 0),
			interface: text("current_network_interface").filter(|name| !name.is_empty()),
			max_active_downloads: int("max_active_downloads"),
			dont_count_slow_torrents: raw.get("dont_count_slow_torrents").and_then(Value::as_bool),
			excluded_file_names: text("excluded_file_names"),
			download_limit: limit("dl_limit"),
			upload_limit: limit("up_limit"),
			raw,
		}
	}
}

/// Preferences to change. Each field left unset is not sent.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PreferenceChange {
	bind_tunnel: bool,
	listen_port: Option<u16>,
	max_active_downloads: Option<u32>,
	dont_count_slow_torrents: Option<bool>,
	excluded_file_names: Option<String>,
}

impl PreferenceChange {
	/// No change yet.
	#[must_use]
	pub fn new() -> Self {
		Self::default()
	}

	/// Binds the session to [`TUNNEL_INTERFACE`]. There is no way to name another interface.
	#[must_use]
	pub const fn bind_tunnel(mut self) -> Self {
		self.bind_tunnel = true;
		self
	}

	/// Listens for peers on `port`.
	#[must_use]
	pub const fn listen_port(mut self, port: u16) -> Self {
		self.listen_port = Some(port);
		self
	}

	/// Runs at most `limit` downloads at once.
	#[must_use]
	pub const fn max_active_downloads(mut self, limit: u32) -> Self {
		self.max_active_downloads = Some(limit);
		self
	}

	/// Whether slow torrents count against the active limit.
	#[must_use]
	pub const fn dont_count_slow_torrents(mut self, dont: bool) -> Self {
		self.dont_count_slow_torrents = Some(dont);
		self
	}

	/// The file-name patterns never downloaded, one per line.
	#[must_use]
	pub fn excluded_file_names(mut self, patterns: impl Into<String>) -> Self {
		self.excluded_file_names = Some(patterns.into());
		self
	}

	/// Whether it changes nothing.
	#[must_use]
	pub fn is_empty(&self) -> bool {
		self.body().is_empty()
	}

	/// What `app/setPreferences` is sent, as its `json` field holds it.
	#[must_use]
	pub fn body(&self) -> Map<String, Value> {
		let mut body = Map::new();
		if self.bind_tunnel {
			body.insert(
				"current_network_interface".to_owned(),
				Value::from(TUNNEL_INTERFACE),
			);
		}
		if let Some(port) = self.listen_port.filter(|port| *port > 0) {
			body.insert("listen_port".to_owned(), Value::from(port));
		}
		if let Some(limit) = self.max_active_downloads {
			body.insert("max_active_downloads".to_owned(), Value::from(limit));
		}
		if let Some(dont) = self.dont_count_slow_torrents {
			body.insert("dont_count_slow_torrents".to_owned(), Value::from(dont));
		}
		if let Some(patterns) = &self.excluded_file_names {
			body.insert(
				"excluded_file_names_enabled".to_owned(),
				Value::from(!patterns.is_empty()),
			);
			body.insert(
				"excluded_file_names".to_owned(),
				Value::from(patterns.as_str()),
			);
		}
		body
	}
}

/// Whether `key` binds the session to an interface or an address, under any spelling.
fn binds_interface(key: &str) -> bool {
	let normal: String = key
		.chars()
		.filter(char::is_ascii_alphanumeric)
		.map(|character| character.to_ascii_lowercase())
		.collect();
	normal.contains("interface") || normal.contains("bindaddress")
}

/// Whether `body` may be sent: every key that binds an interface names [`TUNNEL_INTERFACE`]. A
/// body that names any other interface, or the empty one that means any, is refused.
#[must_use]
pub fn tunnel_only(body: &Map<String, Value>) -> bool {
	body.iter()
		.filter(|(key, _)| binds_interface(key))
		.all(|(_, value)| value.as_str() == Some(TUNNEL_INTERFACE))
}
