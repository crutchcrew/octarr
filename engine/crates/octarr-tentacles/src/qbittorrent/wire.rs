//! qBittorrent's own records, and how they turn into the download-client models.
//!
//! Checked against the source of qBittorrent 5.2.4 (`WebUI` API 2.15.1). Every field has a
//! default, so a build that leaves one out still reads.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::download::{
	Connectability, FilePriority, Peer, Tracker, TrackerStatus, Transfer, TransferFile, TransferId,
	TransferState,
};
use crate::health::TentacleId;
use crate::http::{Error, or_default, tolerant_enum};
use crate::time::from_unix_seconds;

/// The `eta` qBittorrent writes when it cannot tell: a hundred days, in seconds.
const ETA_UNKNOWN: i64 = 8_640_000;

/// The state name used when qBittorrent sends none.
const NO_STATE: &str = "unknown";

/// What a qBittorrent state name means in octarr's words. The names are those of 5.2: a stopped
/// torrent is `stoppedDL` or `stoppedUP`, and there is no `paused*`.
pub(super) fn state_of(raw: &str) -> TransferState {
	match raw {
		"error" => TransferState::Error,
		"missingFiles" => TransferState::MissingFiles,
		"uploading" | "forcedUP" | "stalledUP" => TransferState::Seeding,
		"stoppedUP" => TransferState::Completed,
		"stoppedDL" => TransferState::Paused,
		"queuedUP" | "queuedDL" => TransferState::Queued,
		"checkingUP" | "checkingDL" | "checkingResumeData" => TransferState::Checking,
		"downloading" | "forcedDL" => TransferState::Downloading,
		"metaDL" | "forcedMetaDL" => TransferState::Metadata,
		"stalledDL" => TransferState::Stalled,
		"moving" => TransferState::Moving,
		_ => TransferState::Unknown,
	}
}

/// A count or a size. qBittorrent writes -1 for "not known", which is 0 here.
fn amount(value: i64) -> u64 {
	u64::try_from(value).unwrap_or(0)
}

/// A count of seeds or peers.
fn count(value: i64) -> u32 {
	u32::try_from(value.max(0)).unwrap_or(u32::MAX)
}

/// A share from 0 to 1.
fn share(value: f64) -> f64 {
	if value.is_nan() {
		0.0
	} else {
		value.clamp(0.0, 1.0)
	}
}

/// A speed limit, where 0 or less is no limit.
fn limit(value: i64) -> Option<u64> {
	u64::try_from(value).ok().filter(|limit| *limit > 0)
}

fn filled(text: String) -> Option<String> {
	(!text.is_empty()).then_some(text)
}

/// One torrent as `torrents/info` and `sync/maindata` write it.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(default)]
pub(super) struct TorrentInfo {
	name: String,
	state: String,
	progress: f64,
	size: i64,
	downloaded: i64,
	uploaded: i64,
	dlspeed: i64,
	upspeed: i64,
	eta: i64,
	num_seeds: i64,
	num_leechs: i64,
	ratio: f64,
	category: String,
	save_path: String,
	added_on: i64,
	completion_on: i64,
	private: Option<bool>,
	priority: i64,
	force_start: bool,
}

impl TorrentInfo {
	/// The torrent as a transfer of `client` with the id `id`.
	pub(super) fn into_transfer(self, client: &TentacleId, id: TransferId) -> Transfer {
		let raw_state = if self.state.is_empty() {
			NO_STATE.to_owned()
		} else {
			self.state
		};

		Transfer {
			client: client.clone(),
			id,
			name: self.name,
			state: state_of(&raw_state),
			raw_state,
			progress: share(self.progress),
			size: amount(self.size),
			downloaded: amount(self.downloaded),
			uploaded: amount(self.uploaded),
			download_speed: amount(self.dlspeed),
			upload_speed: amount(self.upspeed),
			eta: u64::try_from(self.eta)
				.ok()
				.filter(|_| self.eta < ETA_UNKNOWN)
				.map(Duration::from_secs),
			seeds: Some(count(self.num_seeds)),
			peers: Some(count(self.num_leechs)),
			// qBittorrent writes -1 for a ratio without end: uploaded, with nothing downloaded
			ratio: (self.ratio.is_finite() && self.ratio >= 0.0).then_some(self.ratio),
			category: filled(self.category),
			save_path: filled(self.save_path),
			added: from_unix_seconds(self.added_on),
			completed: from_unix_seconds(self.completion_on),
			private: self.private,
			// A torrent outside the queue, finished or with queueing off, has priority 0 or less
			queue_position: u32::try_from(self.priority)
				.ok()
				.filter(|position| *position > 0),
			forced: Some(self.force_start),
		}
	}
}

/// One entry of `torrents/info`, which carries its own id.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(super) struct ListedTorrent {
	#[serde(default)]
	pub hash: String,
	#[serde(flatten)]
	pub info: TorrentInfo,
}

tolerant_enum! {
	/// Whether peers can connect. `connection_status` in `server_state`.
	pub enum ConnectionStatus {
		/// Incoming connections arrive.
		Connected => "connected",
		/// The client listens and nothing arrives.
		Firewalled => "firewalled",
		/// The client does not listen.
		Disconnected => "disconnected",
	}
}

/// The `server_state` of `sync/maindata`, as far as the client's status needs it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
pub(super) struct ServerState {
	dl_info_speed: i64,
	up_info_speed: i64,
	dl_rate_limit: i64,
	up_rate_limit: i64,
	use_alt_speed_limits: Option<bool>,
	free_space_on_disk: Option<i64>,
	connection_status: ConnectionStatus,
}

impl ServerState {
	pub(super) fn download_speed(&self) -> u64 {
		amount(self.dl_info_speed)
	}

	pub(super) fn upload_speed(&self) -> u64 {
		amount(self.up_info_speed)
	}

	/// The download limit in force: the alternative one while those are switched on.
	pub(super) fn download_limit(&self) -> Option<u64> {
		limit(self.dl_rate_limit)
	}

	pub(super) fn upload_limit(&self) -> Option<u64> {
		limit(self.up_rate_limit)
	}

	pub(super) const fn alternative_speeds(&self) -> Option<bool> {
		self.use_alt_speed_limits
	}

	pub(super) fn free_space(&self) -> Option<u64> {
		self.free_space_on_disk
			.and_then(|bytes| u64::try_from(bytes).ok())
	}

	pub(super) fn connectability(&self) -> Option<Connectability> {
		match self.connection_status {
			ConnectionStatus::Connected => Some(Connectability::Connectable),
			ConnectionStatus::Firewalled => Some(Connectability::Firewalled),
			ConnectionStatus::Disconnected => Some(Connectability::Disconnected),
			ConnectionStatus::Unknown(_) => None,
		}
	}
}

/// The part of `app/preferences` the adapter reads.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
pub(super) struct Preferences {
	listen_port: i64,
	current_network_interface: String,
	pub queueing_enabled: bool,
}

impl Preferences {
	pub(super) fn listen_port(&self) -> Option<u16> {
		u16::try_from(self.listen_port)
			.ok()
			.filter(|port| *port > 0)
	}

	/// The interface the client is bound to. An empty name is any interface.
	pub(super) fn bound_interface(&self) -> Option<String> {
		filled(self.current_network_interface.clone())
	}
}

/// One answer of `sync/maindata`: everything, or what changed since the `rid` that was sent. An
/// answer without a `rid` cannot be followed, so it does not decode.
#[derive(Debug, Clone, Default, Deserialize)]
pub(super) struct Maindata {
	rid: i64,
	#[serde(default)]
	full_update: bool,
	#[serde(default, deserialize_with = "or_default")]
	torrents: BTreeMap<String, Map<String, Value>>,
	#[serde(default, deserialize_with = "or_default")]
	torrents_removed: Vec<String>,
	#[serde(default, deserialize_with = "or_default")]
	server_state: Map<String, Value>,
}

/// What the adapter knows of the client's torrents, kept in step by `sync/maindata`.
///
/// The fields stay as qBittorrent sent them, because an update names only the fields that changed
/// and is laid over what is here.
#[derive(Debug, Default)]
pub(super) struct Mirror {
	/// The `rid` of the last answer, while the mirror is in step with the client: nothing was
	/// asked since that answer was laid over it.
	rid: Option<i64>,
	torrents: BTreeMap<String, Map<String, Value>>,
	server_state: Map<String, Value>,
}

impl Mirror {
	/// The `rid` to send with the next request, where 0 asks for everything.
	///
	/// Taking it marks the mirror as out of step until [`Mirror::follow`] has laid the answer
	/// over it. A request that is cut short, or whose answer cannot be used, may still have moved
	/// the client's own count on, so the request after it asks for everything.
	pub(super) const fn begin(&mut self) -> i64 {
		match self.rid.take() {
			Some(rid) => rid,
			None => 0,
		}
	}

	/// Lays the answer to a request that sent `sent` over the mirror, and reads every torrent as
	/// a transfer of `client` and the server's state from it. Only when all of that worked is the
	/// mirror in step again.
	///
	/// The error holds what the client sent, so the caller passes it through the client's
	/// redaction.
	pub(super) fn follow(
		&mut self,
		client: &TentacleId,
		sent: i64,
		update: Maindata,
	) -> Result<(Vec<Transfer>, ServerState), Error> {
		// Changes can only be laid over the state they are changes to
		if sent == 0 && !update.full_update {
			return Err(Error::Decode(
				"sync/maindata answered a request for everything with changes only".to_owned(),
			));
		}

		let rid = update.rid;

		self.apply(update);

		let read = self.read(client)?;

		self.rid = Some(rid);

		Ok(read)
	}

	/// Lays `update` over what is here. qBittorrent sends everything whenever it does not know
	/// the `rid` it was sent, which happens at any time: every user of one API key shares one
	/// `rid`.
	fn apply(&mut self, update: Maindata) {
		if update.full_update {
			self.torrents.clear();
			self.server_state.clear();
		}

		for (hash, fields) in update.torrents {
			self.torrents.entry(hash).or_default().extend(fields);
		}

		for hash in update.torrents_removed {
			self.torrents.remove(&hash);
		}

		self.server_state.extend(update.server_state);
	}

	/// Every torrent as a transfer of `client`, and the server's state.
	fn read(&self, client: &TentacleId) -> Result<(Vec<Transfer>, ServerState), Error> {
		let undecodable = |error: serde_json::Error| Error::Decode(error.to_string());
		let mut transfers = Vec::with_capacity(self.torrents.len());

		for (hash, fields) in &self.torrents {
			let info =
				TorrentInfo::deserialize(Value::Object(fields.clone())).map_err(undecodable)?;

			transfers.push(info.into_transfer(client, TransferId::new(hash.clone())));
		}

		let server_state = ServerState::deserialize(Value::Object(self.server_state.clone()))
			.map_err(undecodable)?;

		Ok((transfers, server_state))
	}
}

/// One entry of `torrents/files`.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(default)]
pub(super) struct FileEntry {
	index: Option<u32>,
	name: String,
	size: i64,
	progress: f64,
	priority: i64,
}

impl FileEntry {
	/// The file, at `position` in the list when qBittorrent sent no index.
	pub(super) fn into_file(self, position: usize) -> TransferFile {
		TransferFile {
			index: self
				.index
				.unwrap_or_else(|| u32::try_from(position).unwrap_or(u32::MAX)),
			name: self.name,
			size: amount(self.size),
			progress: share(self.progress),
			priority: match self.priority {
				0 => FilePriority::Skip,
				1 => FilePriority::Normal,
				6 => FilePriority::High,
				7 => FilePriority::Maximum,
				other => FilePriority::Unknown(other),
			},
		}
	}
}

/// One entry of `torrents/trackers`. DHT, `PeX` and LSD are listed as trackers with tier -1.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
pub(super) struct TrackerEntry {
	url: String,
	status: i64,
	tier: i64,
	msg: String,
	num_seeds: i64,
	num_leeches: i64,
}

impl From<TrackerEntry> for Tracker {
	fn from(entry: TrackerEntry) -> Self {
		// A tracker that was never asked reports -1 for both counts
		let reported = |value: i64| u32::try_from(value).ok();

		Self {
			url: entry.url,
			status: match entry.status {
				0 => TrackerStatus::Disabled,
				1 => TrackerStatus::NotContacted,
				2 => TrackerStatus::Working,
				3 => TrackerStatus::Updating,
				4 => TrackerStatus::NotWorking,
				5 => TrackerStatus::Error,
				6 => TrackerStatus::Unreachable,
				other => TrackerStatus::Unknown(other),
			},
			tier: u32::try_from(entry.tier).ok(),
			message: entry.msg,
			seeds: reported(entry.num_seeds),
			peers: reported(entry.num_leeches),
		}
	}
}

/// One peer of `sync/torrentPeers`.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(default)]
pub(super) struct PeerEntry {
	client: String,
	progress: f64,
	dl_speed: i64,
	up_speed: i64,
	flags: String,
}

/// The answer of `sync/torrentPeers`: the peers by `address:port`.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub(super) struct PeerList {
	#[serde(default, deserialize_with = "or_default")]
	peers: BTreeMap<String, PeerEntry>,
}

impl PeerList {
	pub(super) fn into_peers(self) -> Vec<Peer> {
		self.peers
			.into_iter()
			.map(|(address, entry)| Peer {
				address,
				client: entry.client,
				progress: share(entry.progress),
				download_speed: amount(entry.dl_speed),
				upload_speed: amount(entry.up_speed),
				flags: entry.flags,
			})
			.collect()
	}
}

/// What `torrents/add` answers in 5.2. Older builds answered with plain text, which reads as no
/// ids.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub(super) struct AddResult {
	#[serde(default, deserialize_with = "or_default")]
	pub added_torrent_ids: Vec<String>,
}
