//! Transmission's own records, and how they turn into the download-client models.
//!
//! Checked against `docs/rpc-spec.md`, `libtransmission/transmission.h` and `rpcimpl.cc` of
//! Transmission 4.1.5. Every field has a default, so a build that leaves one out still reads.

use std::time::Duration;

use serde::{Deserialize, Deserializer};
use serde_json::{Number, Value};

use crate::download::{
	Connectability, FilePriority, Peer, Tracker, TrackerStatus, Transfer, TransferFile, TransferId,
	TransferState,
};
use crate::health::TentacleId;
use crate::http::{Error, or_default};
use crate::time::from_unix_seconds;

use super::NO_CATEGORY;

/// The fields of a torrent the list asks for. `torrent_get` answers only what it is asked.
pub(super) const LIST_FIELDS: [&str; 25] = [
	"added_date",
	"done_date",
	"download_dir",
	"downloaded_ever",
	"error",
	"error_string",
	"eta",
	"hash_string",
	"is_finished",
	"is_private",
	"is_stalled",
	"labels",
	"left_until_done",
	"metadata_percent_complete",
	"name",
	"peers_sending_to_us",
	"percent_done",
	"queue_position",
	"rate_download",
	"rate_upload",
	"size_when_done",
	"status",
	"upload_ratio",
	"uploaded_ever",
	"webseeds_sending_to_us",
];

/// The fields only one torrent is asked for: each is a list as long as the torrent's files,
/// trackers or peers.
pub(super) const DETAIL_FIELDS: [&str; 4] = ["file_stats", "files", "peers", "tracker_stats"];

/// The start of the message of a torrent whose files are gone, from `torrent.cc`. The daemon
/// writes it in its own language, so a daemon that is not set to English reads as
/// [`TransferState::Error`] here.
const NO_DATA_FOUND: &str = "No data found!";

/// What the announcer writes when it could not connect to a tracker, from `announcer.cc`. In
/// English only, as above: in another language the tracker reads as [`TrackerStatus::Error`].
const COULD_NOT_CONNECT: &str = "Could not connect to tracker";

/// `tr_torrent_activity`, as `status` numbers it.
mod activity {
	pub(super) const STOPPED: i64 = 0;
	pub(super) const CHECK_WAIT: i64 = 1;
	pub(super) const CHECK: i64 = 2;
	pub(super) const DOWNLOAD_WAIT: i64 = 3;
	pub(super) const DOWNLOAD: i64 = 4;
	pub(super) const SEED_WAIT: i64 = 5;
	pub(super) const SEED: i64 = 6;
}

/// `tr_stat::Error`, as `error` numbers it.
mod fault {
	pub(super) const TRACKER_WARNING: i64 = 1;
	pub(super) const TRACKER_ERROR: i64 = 2;
	pub(super) const LOCAL_ERROR: i64 = 3;
}

/// Whether `text` is a torrent's info hash as Transmission writes it: forty hex digits. It has
/// no torrents of the second version of the protocol, whose hashes are longer.
pub(super) fn is_hash(text: &str) -> bool {
	text.len() == 40 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// A count or a size. Transmission writes -1 for "not known", which is 0 here.
fn amount(value: i64) -> u64 {
	u64::try_from(value).unwrap_or(0)
}

/// A count of seeds or peers, where a negative number is "not known".
fn count(value: i64) -> Option<u32> {
	u64::try_from(value)
		.ok()
		.map(|value| u32::try_from(value).unwrap_or(u32::MAX))
}

/// A share from 0 to 1.
fn share(value: f64) -> f64 {
	if value.is_nan() {
		0.0
	} else {
		value.clamp(0.0, 1.0)
	}
}

fn filled(text: String) -> Option<String> {
	(!text.is_empty()).then_some(text)
}

/// Reads a whole number that a daemon may write with a fraction: 4.1.0 wrote its speed limits
/// that way. The fraction is dropped.
fn whole<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
	let number = Option::<Number>::deserialize(deserializer)?;

	Ok(number
		.and_then(|number| {
			number.as_i64().or_else(|| {
				number
					.to_string()
					.split(['.', 'e', 'E'])
					.next()?
					.parse()
					.ok()
			})
		})
		.unwrap_or(0))
}

/// Reads a flag that older daemons wrote as 0 or 1. Anything else reads as `None`.
fn flag<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<bool>, D::Error> {
	Ok(match Value::deserialize(deserializer)? {
		Value::Bool(flag) => Some(flag),
		Value::Number(number) => number.as_i64().map(|number| number != 0),
		_ => None,
	})
}

/// One torrent as `torrent_get` writes it.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(default)]
pub(super) struct Torrent {
	#[serde(deserialize_with = "or_default")]
	pub(super) hash_string: String,
	#[serde(deserialize_with = "or_default")]
	name: String,
	status: Option<i64>,
	error: i64,
	#[serde(deserialize_with = "or_default")]
	error_string: String,
	is_stalled: bool,
	is_finished: bool,
	percent_done: f64,
	metadata_percent_complete: Option<f64>,
	size_when_done: i64,
	left_until_done: Option<i64>,
	downloaded_ever: i64,
	uploaded_ever: i64,
	rate_download: i64,
	rate_upload: i64,
	eta: Option<i64>,
	peers_sending_to_us: i64,
	webseeds_sending_to_us: i64,
	upload_ratio: Option<f64>,
	#[serde(deserialize_with = "or_default")]
	pub(super) labels: Vec<String>,
	#[serde(deserialize_with = "or_default")]
	download_dir: String,
	added_date: i64,
	done_date: i64,
	is_private: Option<bool>,
	queue_position: Option<i64>,
	#[serde(deserialize_with = "or_default")]
	files: Vec<File>,
	#[serde(deserialize_with = "or_default")]
	file_stats: Vec<FileStat>,
	#[serde(deserialize_with = "or_default")]
	tracker_stats: Vec<TrackerStat>,
	peers: Option<Vec<PeerEntry>>,
}

impl Torrent {
	/// Whether the metadata is there: a magnet link starts without it.
	fn has_metadata(&self) -> bool {
		self.metadata_percent_complete
			.is_none_or(|share| share >= 1.0)
	}

	/// What the torrent is doing, in octarr's words and in Transmission's.
	///
	/// Transmission has no single state name. Its `status` says what the torrent is set to do and
	/// `error` what went wrong, and the rest is read from the numbers:
	///
	/// - Stopped with a local error is [`TransferState::Error`], or
	///   [`TransferState::MissingFiles`] when the message is the one for files that are gone. A
	///   tracker's warning or error does not stop a torrent and does not change its state.
	/// - Stopped with nothing left to download is [`TransferState::Completed`], when the daemon
	///   says so itself: it sent `left_until_done` as zero and the metadata as whole, or it calls
	///   the torrent finished. A torrent that leaves those out is not taken for complete.
	/// - Downloading without metadata is [`TransferState::Metadata`].
	/// - Downloading with nobody sending is [`TransferState::Stalled`]. `is_stalled` alone would
	///   be late: it turns true only after the session's idle limit, thirty minutes by default,
	///   and never when that limit is switched off.
	/// - Waiting to be checked reads as [`TransferState::Checking`], with the check itself.
	/// - Nothing reads as [`TransferState::Moving`]: the RPC does not say that a move is under
	///   way.
	///
	/// The raw state is the activity by its name in `transmission.h`, then `+stalled` when the
	/// daemon says so, then the kind of error.
	fn state(&self) -> (TransferState, String) {
		let Some(status) = self.status else {
			return (TransferState::Unknown, "unknown".to_owned());
		};
		let local_error = self.error == fault::LOCAL_ERROR;
		// Both have to be said. A field that is left out reads as nothing left and as metadata
		// that is there, and a magnet link without its metadata has nothing left either
		let done = self.left_until_done == Some(0)
			&& self
				.metadata_percent_complete
				.is_some_and(|share| share >= 1.0);
		let senders = self.peers_sending_to_us + self.webseeds_sending_to_us;
		let (state, name) = match status {
			activity::STOPPED if local_error && self.error_string.starts_with(NO_DATA_FOUND) => {
				(TransferState::MissingFiles, "stopped")
			}
			activity::STOPPED if local_error => (TransferState::Error, "stopped"),
			activity::STOPPED if done || self.is_finished => (TransferState::Completed, "stopped"),
			activity::STOPPED => (TransferState::Paused, "stopped"),
			activity::CHECK_WAIT => (TransferState::Checking, "check_wait"),
			activity::CHECK => (TransferState::Checking, "check"),
			activity::DOWNLOAD_WAIT => (TransferState::Queued, "download_wait"),
			activity::DOWNLOAD if !self.has_metadata() => (TransferState::Metadata, "download"),
			activity::DOWNLOAD if self.is_stalled || senders <= 0 => {
				(TransferState::Stalled, "download")
			}
			activity::DOWNLOAD => (TransferState::Downloading, "download"),
			activity::SEED_WAIT => (TransferState::Queued, "seed_wait"),
			activity::SEED => (TransferState::Seeding, "seed"),
			_ => (TransferState::Unknown, ""),
		};
		let mut raw = if name.is_empty() {
			status.to_string()
		} else {
			name.to_owned()
		};

		if self.is_stalled {
			raw.push_str("+stalled");
		}

		match self.error {
			0 => {}
			fault::TRACKER_WARNING => raw.push_str("+tracker_warning"),
			fault::TRACKER_ERROR => raw.push_str("+tracker_error"),
			fault::LOCAL_ERROR => raw.push_str("+local_error"),
			other => {
				raw.push_str("+error_");
				raw.push_str(&other.to_string());
			}
		}

		(state, raw)
	}

	/// The torrent as a transfer of `client`.
	///
	/// - The category is the first label, unless that label is [`NO_CATEGORY`]. Transmission has
	///   labels, not categories.
	/// - The seeds and peers connected are not in what the list asks for. They are counted from
	///   the peers when the torrent was asked for with them.
	/// - Whether it was started past the queue is not something the RPC tells.
	///
	/// # Errors
	///
	/// [`Error::Decode`] when the torrent has no hash: nothing could address it.
	pub(super) fn into_transfer(self, client: &TentacleId) -> Result<Transfer, Error> {
		if !is_hash(&self.hash_string) {
			return Err(Error::Decode(
				"a torrent without an info hash of 40 hex digits".to_owned(),
			));
		}

		let (state, raw_state) = self.state();
		let has_metadata = self.has_metadata();
		let seeds = self.peers.as_ref().map(|peers| {
			let seeds = peers.iter().filter(|peer| peer.progress >= 1.0).count();

			u32::try_from(seeds).unwrap_or(u32::MAX)
		});
		let leechers = self.peers.as_ref().map(|peers| {
			let leechers = peers.iter().filter(|peer| peer.progress < 1.0).count();

			u32::try_from(leechers).unwrap_or(u32::MAX)
		});

		Ok(Transfer {
			client: client.clone(),
			id: TransferId::new(self.hash_string.to_ascii_lowercase()),
			name: self.name,
			state,
			raw_state,
			progress: share(self.percent_done),
			size: amount(self.size_when_done),
			downloaded: amount(self.downloaded_ever),
			uploaded: amount(self.uploaded_ever),
			download_speed: amount(self.rate_download),
			upload_speed: amount(self.rate_upload),
			// -1 is "not available" and -2 is "unknown"
			eta: self
				.eta
				.and_then(|eta| u64::try_from(eta).ok())
				.map(Duration::from_secs),
			seeds,
			peers: leechers,
			// -1 is "not available" and -2 is "without end"
			ratio: self
				.upload_ratio
				.filter(|ratio| ratio.is_finite() && *ratio >= 0.0),
			category: self
				.labels
				.into_iter()
				.next()
				.filter(|label| label != NO_CATEGORY)
				.and_then(filled),
			save_path: filled(self.download_dir),
			added: from_unix_seconds(self.added_date),
			completed: from_unix_seconds(self.done_date),
			// Before the metadata is there the flag is not known, and reads as false
			private: self.is_private.filter(|_| has_metadata),
			queue_position: self
				.queue_position
				.and_then(|position| u32::try_from(position).ok())
				.map(|position| position.saturating_add(1)),
			forced: None,
		})
	}

	/// The torrent's files: `files` has the names and sizes, `file_stats` what is wanted.
	pub(super) fn files(&self) -> Vec<TransferFile> {
		self.files
			.iter()
			.enumerate()
			.map(|(position, file)| {
				let stat = self.file_stats.get(position);
				let wanted = stat.and_then(|stat| stat.wanted).unwrap_or(true);
				let priority = match stat.map_or(0, |stat| stat.priority) {
					_ if !wanted => FilePriority::Skip,
					0 => FilePriority::Normal,
					1 => FilePriority::High,
					// -1 is low, which the model has no word for
					other => FilePriority::Unknown(other),
				};
				let (size, have) = (amount(file.length), amount(file.bytes_completed));

				TransferFile {
					index: u32::try_from(position).unwrap_or(u32::MAX),
					name: file.name.clone(),
					size,
					progress: if size == 0 {
						1.0
					} else {
						share(ratio_of(have, size))
					},
					priority,
				}
			})
			.collect()
	}

	/// The torrent's trackers.
	pub(super) fn trackers(&self) -> Vec<Tracker> {
		self.tracker_stats.iter().map(Tracker::from).collect()
	}

	/// The torrent's peers, when it was asked for with them.
	pub(super) fn peers(&self) -> Option<Vec<Peer>> {
		let peers = self.peers.as_ref()?;

		Some(peers.iter().map(Peer::from).collect())
	}
}

/// `have` over `size`, both in bytes.
fn ratio_of(have: u64, size: u64) -> f64 {
	// Parts in a million, which fit a float exactly
	let millionths = u128::from(have.min(size)) * 1_000_000 / u128::from(size.max(1));

	f64::from(u32::try_from(millionths).unwrap_or(1_000_000)) / 1_000_000.0
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
struct File {
	#[serde(deserialize_with = "or_default")]
	name: String,
	length: i64,
	bytes_completed: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
struct FileStat {
	#[serde(deserialize_with = "flag")]
	wanted: Option<bool>,
	priority: i64,
}

/// One tracker as `tracker_stats` writes it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
#[expect(
	clippy::struct_excessive_bools,
	reason = "the record is the daemon's, which writes each of these as a flag of its own"
)]
struct TrackerStat {
	#[serde(deserialize_with = "or_default")]
	announce: String,
	announce_state: i64,
	has_announced: bool,
	is_backup: bool,
	last_announce_succeeded: bool,
	last_announce_timed_out: bool,
	#[serde(deserialize_with = "or_default")]
	last_announce_result: String,
	seeder_count: i64,
	leecher_count: i64,
	tier: i64,
}

impl From<&TrackerStat> for Tracker {
	/// `announce_state` is `tr_tracker_state`: 0 inactive, 1 waiting, 2 queued, 3 active. It says
	/// what the announcer does next, so what the tracker last said is read from the last
	/// announce.
	fn from(stat: &TrackerStat) -> Self {
		let status = match stat.announce_state {
			2 | 3 => TrackerStatus::Updating,
			// Another tracker of its tier is the one in use
			0 | 1 if !stat.has_announced && stat.is_backup => TrackerStatus::Disabled,
			0 | 1 if !stat.has_announced => TrackerStatus::NotContacted,
			0 | 1 if stat.last_announce_succeeded => TrackerStatus::Working,
			0 | 1 if stat.last_announce_timed_out => TrackerStatus::NotWorking,
			0 | 1 if stat.last_announce_result == COULD_NOT_CONNECT => TrackerStatus::Unreachable,
			0 | 1 => TrackerStatus::Error,
			other => TrackerStatus::Unknown(other),
		};

		Self {
			url: stat.announce.clone(),
			status,
			tier: u32::try_from(stat.tier).ok(),
			message: stat.last_announce_result.clone(),
			seeds: count(stat.seeder_count),
			peers: count(stat.leecher_count),
		}
	}
}

/// One peer as `peers` writes it.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(default)]
struct PeerEntry {
	#[serde(deserialize_with = "or_default")]
	address: String,
	port: i64,
	#[serde(deserialize_with = "or_default")]
	client_name: String,
	progress: f64,
	rate_to_client: i64,
	rate_to_peer: i64,
	#[serde(deserialize_with = "or_default")]
	flag_str: String,
}

impl From<&PeerEntry> for Peer {
	fn from(peer: &PeerEntry) -> Self {
		// An IPv6 address has colons of its own
		let address = if peer.address.contains(':') {
			format!("[{}]:{}", peer.address, peer.port)
		} else {
			format!("{}:{}", peer.address, peer.port)
		};

		Self {
			address,
			client: peer.client_name.clone(),
			progress: share(peer.progress),
			download_speed: amount(peer.rate_to_client),
			upload_speed: amount(peer.rate_to_peer),
			flags: peer.flag_str.clone(),
		}
	}
}

/// What `torrent_get` answers.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(default)]
pub(super) struct TorrentList {
	#[serde(deserialize_with = "or_default")]
	pub(super) torrents: Vec<Torrent>,
}

/// What `torrent_add` answers: the torrent it added, or the one it had already.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
pub(super) struct AddResult {
	torrent_added: Option<Named>,
	torrent_duplicate: Option<Named>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
struct Named {
	#[serde(deserialize_with = "or_default")]
	hash_string: String,
}

impl AddResult {
	/// The id of the torrent the answer names.
	pub(super) fn id(self) -> Option<TransferId> {
		self.torrent_added
			.or(self.torrent_duplicate)
			.map(|named| named.hash_string)
			.filter(|hash| is_hash(hash))
			.map(|hash| TransferId::new(hash.to_ascii_lowercase()))
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(default)]
struct Units {
	/// The bytes in the `kB` the speed limits are written in.
	speed_bytes: i64,
}

impl Default for Units {
	fn default() -> Self {
		Self { speed_bytes: 1000 }
	}
}

/// The part of `session_get` the adapter reads.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
pub(super) struct Session {
	/// Such as `4.1.5 (004527f8d1)`.
	#[serde(deserialize_with = "or_default")]
	pub(super) version: String,
	/// The number that counted RPC versions before they were written as three: 18 in 4.1.0.
	pub(super) rpc_version: i64,
	/// Such as `6.0.1`.
	#[serde(deserialize_with = "or_default")]
	pub(super) rpc_version_semver: String,
	#[serde(deserialize_with = "or_default")]
	pub(super) download_dir: String,
	peer_port: i64,
	#[serde(deserialize_with = "whole")]
	speed_limit_down: i64,
	speed_limit_down_enabled: bool,
	#[serde(deserialize_with = "whole")]
	speed_limit_up: i64,
	speed_limit_up_enabled: bool,
	#[serde(deserialize_with = "whole")]
	alt_speed_down: i64,
	#[serde(deserialize_with = "whole")]
	alt_speed_up: i64,
	alt_speed_enabled: Option<bool>,
	units: Units,
}

impl Session {
	/// The fields of `session_get` this record is read from.
	pub(super) const FIELDS: [&str; 13] = [
		"alt_speed_down",
		"alt_speed_enabled",
		"alt_speed_up",
		"download_dir",
		"peer_port",
		"rpc_version",
		"rpc_version_semver",
		"speed_limit_down",
		"speed_limit_down_enabled",
		"speed_limit_up",
		"speed_limit_up_enabled",
		"units",
		"version",
	];

	/// A limit the session writes in kB per second, in bytes per second.
	fn bytes(&self, kilobytes: i64) -> u64 {
		amount(kilobytes).saturating_mul(amount(self.units.speed_bytes))
	}

	/// The download limit in force: the alternative one while those are switched on. Unlike
	/// qBittorrent's, a limit of 0 that is switched on is a limit: nothing is downloaded.
	pub(super) fn download_limit(&self) -> Option<u64> {
		if self.alt_speed_enabled == Some(true) {
			Some(self.bytes(self.alt_speed_down))
		} else {
			self.speed_limit_down_enabled
				.then(|| self.bytes(self.speed_limit_down))
		}
	}

	/// The upload limit in force.
	pub(super) fn upload_limit(&self) -> Option<u64> {
		if self.alt_speed_enabled == Some(true) {
			Some(self.bytes(self.alt_speed_up))
		} else {
			self.speed_limit_up_enabled
				.then(|| self.bytes(self.speed_limit_up))
		}
	}

	pub(super) const fn alternative_speeds(&self) -> Option<bool> {
		self.alt_speed_enabled
	}

	pub(super) fn listen_port(&self) -> Option<u16> {
		u16::try_from(self.peer_port).ok().filter(|port| *port > 0)
	}
}

/// The part of `session_stats` the adapter reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
pub(super) struct Stats {
	download_speed: i64,
	upload_speed: i64,
}

impl Stats {
	pub(super) fn download_speed(self) -> u64 {
		amount(self.download_speed)
	}

	pub(super) fn upload_speed(self) -> u64 {
		amount(self.upload_speed)
	}
}

/// What `free_space` answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub(super) struct FreeSpace {
	size_bytes: i64,
}

impl Default for FreeSpace {
	fn default() -> Self {
		Self { size_bytes: -1 }
	}
}

impl FreeSpace {
	/// The free bytes. The daemon writes -1 when it could not tell.
	pub(super) fn bytes(self) -> Option<u64> {
		u64::try_from(self.size_bytes).ok()
	}
}

/// What `port_test` answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
pub(super) struct PortTest {
	port_is_open: Option<bool>,
}

impl PortTest {
	/// Whether peers can connect: the daemon listens, so a port that is not open is a firewall
	/// or a port that is not forwarded.
	pub(super) fn connectability(self) -> Option<Connectability> {
		self.port_is_open.map(|open| {
			if open {
				Connectability::Connectable
			} else {
				Connectability::Firewalled
			}
		})
	}
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;

	fn torrent(fields: Value) -> Result<Torrent, serde_json::Error> {
		serde_json::from_value(fields)
	}

	#[test]
	fn a_stopped_torrent_is_complete_only_when_the_daemon_says_so() -> Result<(), serde_json::Error>
	{
		let said = json!({ "status": 0, "left_until_done": 0, "metadata_percent_complete": 1 });
		let unsaid = [
			json!({ "status": 0 }),
			json!({ "status": 0, "left_until_done": null, "metadata_percent_complete": null }),
			json!({ "status": 0, "left_until_done": 0 }),
			json!({ "status": 0, "metadata_percent_complete": 1 }),
			json!({ "status": 0, "percent_done": 1 }),
		];

		let complete = torrent(said)?.state().0;
		let states = unsaid
			.into_iter()
			.map(|fields| Ok(torrent(fields)?.state().0))
			.collect::<Result<Vec<_>, serde_json::Error>>()?;

		assert_eq!(complete, TransferState::Completed);
		assert_eq!(states, [TransferState::Paused; 5]);
		Ok(())
	}

	#[test]
	fn names_every_state() -> Result<(), serde_json::Error> {
		let no_data = "No data found! Ensure your drives are connected or use \"Set Location\".";
		let rows = [
			(
				json!({ "status": 0, "left_until_done": 5 }),
				TransferState::Paused,
				"stopped",
			),
			(
				json!({ "status": 0, "left_until_done": 0, "metadata_percent_complete": 1.0 }),
				TransferState::Completed,
				"stopped",
			),
			(
				json!({ "status": 0, "left_until_done": 5, "is_finished": true }),
				TransferState::Completed,
				"stopped",
			),
			(
				json!({ "status": 0, "left_until_done": 0, "metadata_percent_complete": 0.5 }),
				TransferState::Paused,
				"stopped",
			),
			(
				json!({ "status": 0, "error": 3, "error_string": "Permission denied" }),
				TransferState::Error,
				"stopped+local_error",
			),
			(
				json!({ "status": 0, "error": 3, "error_string": no_data }),
				TransferState::MissingFiles,
				"stopped+local_error",
			),
			(
				json!({ "status": 1 }),
				TransferState::Checking,
				"check_wait",
			),
			(json!({ "status": 2 }), TransferState::Checking, "check"),
			(
				json!({ "status": 2, "error": 3, "error_string": no_data }),
				TransferState::Checking,
				"check+local_error",
			),
			(
				json!({ "status": 3 }),
				TransferState::Queued,
				"download_wait",
			),
			(
				json!({ "status": 4, "peers_sending_to_us": 2 }),
				TransferState::Downloading,
				"download",
			),
			(
				json!({ "status": 4, "webseeds_sending_to_us": 1 }),
				TransferState::Downloading,
				"download",
			),
			(json!({ "status": 4 }), TransferState::Stalled, "download"),
			(
				json!({ "status": 4, "peers_sending_to_us": 2, "is_stalled": true }),
				TransferState::Stalled,
				"download+stalled",
			),
			(
				json!({ "status": 4, "metadata_percent_complete": 0.0 }),
				TransferState::Metadata,
				"download",
			),
			(
				json!({ "status": 4, "peers_sending_to_us": 1, "error": 1 }),
				TransferState::Downloading,
				"download+tracker_warning",
			),
			(json!({ "status": 5 }), TransferState::Queued, "seed_wait"),
			(json!({ "status": 6 }), TransferState::Seeding, "seed"),
			(
				json!({ "status": 6, "error": 2, "is_stalled": true }),
				TransferState::Seeding,
				"seed+stalled+tracker_error",
			),
			(json!({ "status": 99 }), TransferState::Unknown, "99"),
			(
				json!({ "status": 6, "error": 99 }),
				TransferState::Seeding,
				"seed+error_99",
			),
			(json!({}), TransferState::Unknown, "unknown"),
		];

		for (fields, state, raw) in rows {
			let read = torrent(fields.clone())?.state();

			assert_eq!(read, (state, raw.to_owned()), "{fields}");
		}

		Ok(())
	}

	#[test]
	fn reads_a_tracker_from_its_last_announce() -> Result<(), serde_json::Error> {
		let rows = [
			(json!({ "announce_state": 3 }), TrackerStatus::Updating),
			(
				json!({ "announce_state": 2, "has_announced": true }),
				TrackerStatus::Updating,
			),
			(json!({ "announce_state": 1 }), TrackerStatus::NotContacted),
			(
				json!({ "announce_state": 0, "is_backup": true }),
				TrackerStatus::Disabled,
			),
			(
				json!({ "announce_state": 1, "has_announced": true, "last_announce_succeeded": true }),
				TrackerStatus::Working,
			),
			(
				json!({ "announce_state": 0, "has_announced": true, "last_announce_succeeded": true }),
				TrackerStatus::Working,
			),
			(
				json!({ "announce_state": 1, "has_announced": true, "last_announce_timed_out": true }),
				TrackerStatus::NotWorking,
			),
			(
				json!({
					"announce_state": 1, "has_announced": true,
					"last_announce_result": "Could not connect to tracker",
				}),
				TrackerStatus::Unreachable,
			),
			(
				json!({
					"announce_state": 1, "has_announced": true,
					"last_announce_result": "Unregistered torrent",
				}),
				TrackerStatus::Error,
			),
			(json!({ "announce_state": 99 }), TrackerStatus::Unknown(99)),
		];

		for (fields, status) in rows {
			let stat: TrackerStat = serde_json::from_value(fields.clone())?;

			assert_eq!(Tracker::from(&stat).status, status, "{fields}");
		}

		Ok(())
	}

	#[test]
	fn reads_the_limits_in_force() -> Result<(), serde_json::Error> {
		let usual: Session = serde_json::from_value(json!({
			"speed_limit_down": 100, "speed_limit_down_enabled": false,
			"speed_limit_up": 50, "speed_limit_up_enabled": true,
			"alt_speed_down": 10, "alt_speed_up": 5, "alt_speed_enabled": false,
			"units": { "speed_bytes": 1000 },
		}))?;
		let alternative: Session = serde_json::from_value(json!({
			"speed_limit_down": 100, "speed_limit_down_enabled": false,
			"speed_limit_up": 50, "speed_limit_up_enabled": true,
			"alt_speed_down": 10, "alt_speed_up": 0, "alt_speed_enabled": true,
			"units": { "speed_bytes": 1024 },
		}))?;
		// 4.1.0 wrote the limits with a fraction, and a build may leave the units out
		let fractions: Session = serde_json::from_value(json!({
			"speed_limit_down": 100.0, "speed_limit_down_enabled": true,
			"speed_limit_up": 50.5, "speed_limit_up_enabled": true,
		}))?;

		assert_eq!(usual.download_limit(), None);
		assert_eq!(usual.upload_limit(), Some(50_000));
		assert_eq!(alternative.download_limit(), Some(10_240));
		assert_eq!(alternative.upload_limit(), Some(0));
		assert_eq!(fractions.download_limit(), Some(100_000));
		assert_eq!(fractions.upload_limit(), Some(50_000));
		assert_eq!(fractions.alternative_speeds(), None);
		Ok(())
	}

	#[test]
	fn only_forty_hex_digits_are_a_hash() {
		let hash = "0123456789abcdef0123456789ABCDEF01234567";

		assert!(is_hash(hash));
		assert!(!is_hash(&hash[1..]));
		assert!(!is_hash(&format!("{hash}0")));
		assert!(!is_hash("recently_active"));
		assert!(!is_hash("0123456789abcdef0123456789abcdef0123456g"));
		assert!(!is_hash("17"));
		assert!(!is_hash(""));
	}

	#[test]
	fn a_share_of_a_file_stays_between_nothing_and_all() {
		assert!((ratio_of(1, 2) - 0.5).abs() < f64::EPSILON);
		assert!((ratio_of(5, 2) - 1.0).abs() < f64::EPSILON);
		assert!(ratio_of(0, 0).abs() < f64::EPSILON);
		assert!((ratio_of(u64::MAX, u64::MAX) - 1.0).abs() < f64::EPSILON);
	}
}
