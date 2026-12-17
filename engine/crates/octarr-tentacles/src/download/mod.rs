//! The download-client trait.
//!
//! The healer and the downloads service are written against [`DownloadClient`] and the models
//! here, never against one client. An adapter turns its client's own words into these: the
//! client's state name becomes a [`TransferState`] (and stays readable in
//! [`Transfer::raw_state`]), and what a client cannot do shows in its [`Capabilities`], so callers
//! offer only what works.
//!
//! Every action changes one transfer and takes a `&WritePermit`. There is no call that takes a
//! list, a pattern or "all". Each request takes a spend from the permit for its [`operation`], the
//! client's instance and the transfer, so a permit for one of them sends nothing else.
//!
//! [`conformance::run`] checks an adapter against this contract. Every adapter runs it against its
//! mock, and later against a real client.

pub mod conformance;
#[cfg(test)]
mod tests;

use std::fmt;
use std::time::Duration;

use octarr_core::actions::{Target, WritePermit, WriteSpend};
use serde::Serialize;
use sha2::{Digest as _, Sha256};

use crate::health::{Tentacle, TentacleId};
use crate::http::{Error, ErrorClass};
use crate::time::Timestamp;
use crate::{BoxFuture, Instant};

/// The kind of target a write permit names a transfer by: the kernel's `download`, with the
/// transfer's id as the client writes it.
pub const TRANSFER: &str = "download";

/// The operations of a download client, by the names of [`DownloadClient`]'s methods: what a
/// playbook declares with `Playbook::writes`, and what a permit allows.
pub mod operation {
	pub const PAUSE: &str = "pause";
	pub const RESUME: &str = "resume";
	pub const REMOVE_KEEPING_DATA: &str = "remove_keeping_data";
	pub const REMOVE_WITH_DATA: &str = "remove_with_data";
	pub const RECHECK: &str = "recheck";
	pub const REORDER: &str = "reorder";
	pub const FORCE_START: &str = "force_start";
	pub const SET_CATEGORY: &str = "set_category";
	pub const ADD_MAGNET: &str = "add_magnet";
	pub const ADD_TORRENT_FILE: &str = "add_torrent_file";
	pub const ADD_NZB: &str = "add_nzb";
	/// The client's own preferences: the bound interface, the listen port, the active limit.
	pub const SET_PREFERENCES: &str = "set_preferences";
	/// The client's global download and upload limits.
	pub const SET_SPEED_LIMITS: &str = "set_speed_limits";
	/// Whether the client's alternative speed limits are on.
	pub const SET_ALT_SPEEDS: &str = "set_alt_speeds";
}

/// The kind of target a write permit names a client's own settings by, with the client's
/// instance name as its id: the preferences, the speed limits, the alternative speeds.
pub const CLIENT: &str = "client";

/// The kind of target a write permit names a torrent file to add by: the SHA-256 of its bytes,
/// in lower-case hex. A file names its torrent only once it is parsed, and two files of one
/// torrent are two things to approve.
pub const TORRENT_FILE: &str = "torrent_file";

/// The kind of target a write permit names an NZB file to add by: the SHA-256 of its bytes.
pub const NZB_FILE: &str = "nzb_file";

/// A magnet link read and checked: what adding it is aimed at, and the link to send for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Magnet {
	/// The transfer it names, by the torrent hash in lower-case hex that a client lists it under.
	pub target: Target,
	/// The link as an adapter sends it: its one exact topic per kind, in the hash just read, then
	/// every other parameter as it came. A client reads no hash but the one the permit names.
	pub link: String,
}

/// Why a magnet link is refused, in words for the error an adapter answers with.
pub mod magnet_refusal {
	pub const NOT_ONE_LINK: &str = "not one magnet link";
	pub const UNDECODABLE: &str = "a magnet link that can't be decoded";
	pub const NO_ONE_HASH: &str = "a magnet link that names no one torrent hash";
}

/// Reads the magnet link `link`, as both the caller that proposes an addition and the adapter
/// that sends it do, so a permit for one link sends no other.
///
/// A link is one `magnet:?` query: no fragment, no whitespace, no control character. Every
/// parameter is percent-decoded as a client decodes it, and one that can't be is refused, whatever
/// its name. A name is read in any case and with an index (`xt.1`). Every exact topic must be a
/// `btih` hash, in hex or base32, or a `btmh` one, and every hash of one kind the same however it
/// is written; a `btih` hash comes before a `btmh` one.
///
/// # Errors
///
/// A [`magnet_refusal`] for a link that isn't one, can't be decoded, or names no hash, two that
/// differ or another kind of topic: an addition whose target can't be read is never sent.
pub fn parse_magnet(link: &str) -> Result<Magnet, &'static str> {
	let query = link
		.strip_prefix("magnet:?")
		.filter(|query| {
			!query
				.chars()
				.any(|c| c == '#' || c.is_whitespace() || c.is_control())
		})
		.ok_or(magnet_refusal::NOT_ONE_LINK)?;
	let mut v1 = None;
	let mut v2 = None;
	let mut others = Vec::new();

	for parameter in query.split('&').filter(|parameter| !parameter.is_empty()) {
		let (name, value) = parameter.split_once('=').unwrap_or((parameter, ""));
		let name = percent_decoded(name).ok_or(magnet_refusal::UNDECODABLE)?;
		let topic = percent_decoded(value).ok_or(magnet_refusal::UNDECODABLE)?;
		let name = name.to_ascii_lowercase();

		if name != "xt" && !name.starts_with("xt.") {
			others.push(parameter);
			continue;
		}

		let lower = topic.to_ascii_lowercase();
		let hash = topic.get(9..).unwrap_or_default();
		let (slot, hash) = if lower.starts_with("urn:btih:") {
			(&mut v1, btih_of(hash))
		} else if lower.starts_with("urn:btmh:") {
			(&mut v2, btmh_of(hash))
		} else {
			return Err(magnet_refusal::NO_ONE_HASH);
		};
		let hash = hash.ok_or(magnet_refusal::NO_ONE_HASH)?;

		if slot.as_ref().is_some_and(|named| *named != hash) {
			return Err(magnet_refusal::NO_ONE_HASH);
		}

		*slot = Some(hash);
	}

	let mut topics = Vec::with_capacity(2);
	topics.extend(v1.as_ref().map(|hash| format!("xt=urn:btih:{hash}")));
	topics.extend(v2.as_ref().map(|hash| format!("xt=urn:btmh:1220{hash}")));
	let hash = v1.or(v2).ok_or(magnet_refusal::NO_ONE_HASH)?;
	let rest = topics
		.iter()
		.map(String::as_str)
		.chain(others)
		.collect::<Vec<_>>()
		.join("&");

	Ok(Magnet {
		target: Target::new(TRANSFER, hash),
		link: format!("magnet:?{rest}"),
	})
}

/// What adding the magnet link `magnet` is aimed at, as [`parse_magnet`] reads it. `None` for a
/// link it refuses.
#[must_use]
pub fn magnet_target(magnet: &str) -> Option<Target> {
	parse_magnet(magnet).ok().map(|magnet| magnet.target)
}

/// A part of a query with its `%XX` escapes and `+` decoded. `None` for an escape that isn't two
/// hex digits, or bytes that aren't UTF-8.
pub(crate) fn percent_decoded(part: &str) -> Option<String> {
	let mut bytes = Vec::with_capacity(part.len());
	let mut rest = part.bytes();

	while let Some(byte) = rest.next() {
		bytes.push(match byte {
			b'%' => {
				let high = char::from(rest.next()?).to_digit(16)?;
				let low = char::from(rest.next()?).to_digit(16)?;
				u8::try_from(high * 16 + low).ok()?
			}
			b'+' => b' ',
			byte => byte,
		});
	}

	String::from_utf8(bytes).ok()
}

/// What adding the torrent file `file` is aimed at: its digest. `None` for an empty file.
#[must_use]
pub fn torrent_file_target(file: &[u8]) -> Option<Target> {
	digest_of(file).map(|digest| Target::new(TORRENT_FILE, digest))
}

/// What adding the NZB file `file` is aimed at: its digest. `None` for an empty file.
#[must_use]
pub fn nzb_target(file: &[u8]) -> Option<Target> {
	digest_of(file).map(|digest| Target::new(NZB_FILE, digest))
}

fn digest_of(file: &[u8]) -> Option<String> {
	(!file.is_empty()).then(|| hex_of(&Sha256::digest(file)))
}

/// A v1 torrent hash: 40 hex digits, or 32 base32 letters.
fn btih_of(hash: &str) -> Option<String> {
	match hash.len() {
		40 if hash.bytes().all(|byte| byte.is_ascii_hexdigit()) => Some(hash.to_ascii_lowercase()),
		32 => base32_of(hash).map(|bytes| hex_of(&bytes)),
		_ => None,
	}
}

/// A v2 torrent hash: the multihash of a SHA-256, `1220` and 64 hex digits.
fn btmh_of(hash: &str) -> Option<String> {
	let digest = hash.strip_prefix("1220")?;

	(digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()))
		.then(|| digest.to_ascii_lowercase())
}

/// 32 letters of RFC 4648 base32, without padding, as the 20 bytes they spell.
fn base32_of(letters: &str) -> Option<Vec<u8>> {
	let mut bytes = Vec::with_capacity(20);
	let mut buffer: u64 = 0;
	let mut bits = 0;

	for letter in letters.bytes() {
		let value = match letter.to_ascii_uppercase() {
			upper @ b'A'..=b'Z' => upper - b'A',
			digit @ b'2'..=b'7' => digit - b'2' + 26,
			_ => return None,
		};

		buffer = (buffer << 5) | u64::from(value);
		bits += 5;

		if bits >= 8 {
			bits -= 8;
			bytes.push(u8::try_from((buffer >> bits) & 0xff).ok()?);
		}
	}

	Some(bytes)
}

fn hex_of(bytes: &[u8]) -> String {
	use fmt::Write as _;

	bytes
		.iter()
		.fold(String::with_capacity(bytes.len() * 2), |mut hex, byte| {
			let _ = write!(hex, "{byte:02x}");
			hex
		})
}

/// One request's spend from `permit`: `operation`, at the client `client`, aimed at `target`:
/// the transfer, or for an addition what [`magnet_target`] or [`torrent_file_target`] names.
/// Refused before anything is built, so a refusal says nothing about the client.
pub(crate) fn spend(
	permit: &WritePermit,
	operation: &str,
	client: &TentacleId,
	target: &Target,
) -> Result<WriteSpend, Error> {
	permit
		.take(operation, &client.instance, (&target.kind, &target.id))
		.map_err(|refusal| Error::Invalid(refusal.as_str()))
}

/// The same check as [`spend`], spending nothing: before a read that comes ahead of the write.
pub(crate) fn may_spend(
	permit: &WritePermit,
	operation: &str,
	client: &TentacleId,
	target: &Target,
) -> Result<(), Error> {
	permit
		.check(operation, &client.instance, (&target.kind, &target.id))
		.map_err(|refusal| Error::Invalid(refusal.as_str()))
}

/// A short, stable reference for links and event topics. Never used to authorize a write.
#[must_use]
pub fn transfer_reference(client: &str, id: &str) -> String {
	// FNV-1a: stable across runs and builds, which the pages rely on between two requests
	let mut hash: u64 = 0xcbf2_9ce4_8422_2325;

	for byte in client.bytes().chain([0]).chain(id.bytes()) {
		hash ^= u64::from(byte);
		hash = hash.wrapping_mul(0x0100_0000_01b3);
	}

	format!("t{hash:016x}")
}

/// A transfer's id in its client: a torrent's hash, a usenet job's id. Only meaningful together
/// with the client it came from.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct TransferId(String);

impl TransferId {
	/// Wraps the id as the client writes it.
	#[must_use]
	pub fn new(id: impl Into<String>) -> Self {
		Self(id.into())
	}

	/// The id as the client writes it.
	#[must_use]
	pub fn as_str(&self) -> &str {
		&self.0
	}

	/// The transfer as a write permit names it.
	#[must_use]
	pub fn target(&self) -> Target {
		Target::new(TRANSFER, self.0.clone())
	}
}

impl fmt::Display for TransferId {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(&self.0)
	}
}

/// What a transfer is doing, in octarr's words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferState {
	/// Waiting for its turn.
	Queued,
	/// Fetching the metadata of a magnet link.
	Metadata,
	/// Downloading.
	Downloading,
	/// Wants to download and has nobody to download from.
	Stalled,
	/// Checking the data on disk.
	Checking,
	/// Moving its files.
	Moving,
	/// Stopped by the user before it finished.
	Paused,
	/// Finished and uploading, or ready to.
	Seeding,
	/// Finished and stopped.
	Completed,
	/// Stopped by an error.
	Error,
	/// Its files are gone from the disk.
	MissingFiles,
	/// A state this adapter does not know. [`Transfer::raw_state`] holds the client's name for
	/// it.
	Unknown,
}

/// One transfer, the same shape for every client.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Transfer {
	/// The tentacle of the client that holds the transfer.
	pub client: TentacleId,
	/// The client's own id for it.
	pub id: TransferId,
	/// The name.
	pub name: String,
	/// What it is doing, in octarr's words.
	pub state: TransferState,
	/// What it is doing, in the client's words.
	pub raw_state: String,
	/// How much is done, from 0 to 1.
	pub progress: f64,
	/// The size of what was chosen for download, in bytes.
	pub size: u64,
	/// Bytes downloaded.
	pub downloaded: u64,
	/// Bytes uploaded.
	pub uploaded: u64,
	/// Download speed, in bytes per second.
	pub download_speed: u64,
	/// Upload speed, in bytes per second.
	pub upload_speed: u64,
	/// The time left, when the client can tell.
	pub eta: Option<Duration>,
	/// Seeds connected.
	pub seeds: Option<u32>,
	/// Peers connected that are not seeds.
	pub peers: Option<u32>,
	/// Uploaded over downloaded.
	pub ratio: Option<f64>,
	/// The category, if it has one.
	pub category: Option<String>,
	/// Where the client saves it.
	pub save_path: Option<String>,
	/// When it was added.
	pub added: Option<Timestamp>,
	/// When it finished.
	pub completed: Option<Timestamp>,
	/// Whether it comes from a private tracker, where the client knows.
	pub private: Option<bool>,
	/// Its place in the client's queue, from 1, where the client has a queue.
	pub queue_position: Option<u32>,
	/// Whether it was started past the queue's limits, where the client can do that.
	pub forced: Option<bool>,
}

/// What a client can do. Callers offer only these.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[expect(
	clippy::struct_excessive_bools,
	reason = "each flag is one independent thing a client can or cannot do"
)]
pub struct Capabilities {
	/// Move a transfer in the queue.
	pub reorder: bool,
	/// Start a transfer past the queue's limits.
	pub force_start: bool,
	/// Download a transfer's pieces in order.
	pub sequential: bool,
	/// Set a priority per file.
	pub file_priority: bool,
	/// Put a transfer in a category.
	pub categories: bool,
	/// Limit the client's speeds.
	pub speed_limits: bool,
	/// Add a transfer by magnet link.
	pub add_magnet: bool,
	/// Add a transfer by torrent file.
	pub add_torrent_file: bool,
	/// Add a transfer by NZB file.
	pub add_nzb: bool,
}

/// How much a client wants one file of a transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FilePriority {
	/// Not downloaded.
	Skip,
	/// Downloaded as usual.
	Normal,
	/// Downloaded before normal files.
	High,
	/// Downloaded first.
	Maximum,
	/// A priority this adapter does not know, as the client's number.
	Unknown(i64),
}

/// One file of a transfer.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TransferFile {
	/// The file's place in the transfer.
	pub index: u32,
	/// Its path inside the transfer.
	pub name: String,
	/// Its size, in bytes.
	pub size: u64,
	/// How much of it is done, from 0 to 1.
	pub progress: f64,
	/// How much the client wants it.
	pub priority: FilePriority,
}

/// What a tracker last told the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackerStatus {
	/// Not used for this transfer.
	Disabled,
	/// Not asked yet.
	NotContacted,
	/// Answered.
	Working,
	/// Being asked now.
	Updating,
	/// Did not answer.
	NotWorking,
	/// Answered with an error.
	Error,
	/// Could not be reached.
	Unreachable,
	/// A status this adapter does not know, as the client's number.
	Unknown(i64),
}

/// One tracker of a transfer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Tracker {
	/// The announce URL, or the client's name for a source such as DHT.
	pub url: String,
	/// What it last told the client.
	pub status: TrackerStatus,
	/// Its tier, where the transfer has tiers.
	pub tier: Option<u32>,
	/// Its last message.
	pub message: String,
	/// Seeds it reported.
	pub seeds: Option<u32>,
	/// Peers it reported that are not seeds.
	pub peers: Option<u32>,
}

/// One peer of a transfer.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Peer {
	/// Its address and port.
	pub address: String,
	/// The program it runs.
	pub client: String,
	/// How much it has, from 0 to 1.
	pub progress: f64,
	/// Download speed from it, in bytes per second.
	pub download_speed: u64,
	/// Upload speed to it, in bytes per second.
	pub upload_speed: u64,
	/// The client's flags for the connection.
	pub flags: String,
}

/// One transfer with everything the client knows about it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TransferDetail {
	/// The transfer.
	pub transfer: Transfer,
	/// Its files. Empty while a magnet link's metadata is not there yet.
	pub files: Vec<TransferFile>,
	/// Its trackers, where the client has them.
	pub trackers: Option<Vec<Tracker>>,
	/// Its peers, where the client has them.
	pub peers: Option<Vec<Peer>>,
}

/// Whether other peers can connect to the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Connectability {
	/// Incoming connections arrive.
	Connectable,
	/// The client listens and nothing arrives: a closed port or a firewall.
	Firewalled,
	/// The client does not listen.
	Disconnected,
}

/// The state of a client as a whole. A field is `None` where the client does not have it, or
/// could not be asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClientStatus {
	/// The tentacle of the client.
	pub client: TentacleId,
	/// Whether the client answered.
	pub reachable: bool,
	/// Why not, when it did not answer or refused.
	pub error: Option<ErrorClass>,
	/// The client's version.
	pub version: Option<String>,
	/// Download speed, in bytes per second.
	pub download_speed: Option<u64>,
	/// Upload speed, in bytes per second.
	pub upload_speed: Option<u64>,
	/// The download limit in force, in bytes per second. `None` is no limit.
	pub download_limit: Option<u64>,
	/// The upload limit in force, in bytes per second. `None` is no limit.
	pub upload_limit: Option<u64>,
	/// Whether the client's alternative speed limits are switched on.
	pub alternative_speeds: Option<bool>,
	/// Free space where the client saves by default, in bytes.
	pub free_space: Option<u64>,
	/// The port the client listens on for peers.
	pub listen_port: Option<u16>,
	/// The network interface the client is bound to. `None` is any interface.
	pub bound_interface: Option<String>,
	/// Whether other peers can connect to the client.
	pub connectability: Option<Connectability>,
}

impl ClientStatus {
	/// The status of a client that could not be asked.
	#[must_use]
	pub fn unreachable(client: TentacleId, error: &Error) -> Self {
		Self {
			client,
			reachable: error.answered(),
			error: Some(error.class()),
			version: None,
			download_speed: None,
			upload_speed: None,
			download_limit: None,
			upload_limit: None,
			alternative_speeds: None,
			free_space: None,
			listen_port: None,
			bound_interface: None,
			connectability: None,
		}
	}
}

/// Where to move a transfer in the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueMove {
	/// To the front.
	Top,
	/// One place forward.
	Up,
	/// One place back.
	Down,
	/// To the end.
	Bottom,
}

/// Choices for a transfer that is added. `None` leaves a choice to the client's defaults.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AddOptions {
	/// The category to put it in.
	pub category: Option<String>,
	/// Where to save it.
	pub save_path: Option<String>,
	/// Whether to add it paused.
	pub paused: Option<bool>,
}

/// What a client said about a transfer it was asked to add.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Added {
	/// The new transfer's id, where the client tells. A client that fetches a link later does
	/// not know it yet.
	pub id: Option<TransferId>,
}

/// A client that downloads: a torrent client or a usenet client.
///
/// The reads never change anything. Each action changes one transfer, needs a `&WritePermit`, and
/// answers [`Error::Unsupported`] without sending anything when the client's [`Capabilities`] say
/// it cannot do it.
pub trait DownloadClient: Tentacle {
	/// What the client can do. Probed from the client, never assumed from its name.
	fn capabilities(&self, deadline: Instant) -> BoxFuture<'_, Result<Capabilities, Error>>;

	/// Every transfer.
	fn list(&self, deadline: Instant) -> BoxFuture<'_, Result<Vec<Transfer>, Error>>;

	/// Every transfer as the client has it now, read past any copy kept: what a write that
	/// could lose data is checked against, before it is sent and after. The read is kept for the
	/// next [`DownloadClient::list`].
	fn list_now(&self, deadline: Instant) -> BoxFuture<'_, Result<Vec<Transfer>, Error>>;

	/// One transfer with its files, trackers and peers. A transfer the client does not have is
	/// [`Error::Status`] with code 404.
	fn detail<'a>(
		&'a self,
		id: &'a TransferId,
		deadline: Instant,
	) -> BoxFuture<'a, Result<TransferDetail, Error>>;

	/// The client as a whole. It never fails: a client that cannot be reached is a status too.
	fn status(&self, deadline: Instant) -> BoxFuture<'_, ClientStatus>;

	/// Stops a transfer.
	fn pause<'a>(
		&'a self,
		permit: &'a WritePermit,
		id: &'a TransferId,
		deadline: Instant,
	) -> BoxFuture<'a, Result<(), Error>>;

	/// Starts a stopped transfer.
	fn resume<'a>(
		&'a self,
		permit: &'a WritePermit,
		id: &'a TransferId,
		deadline: Instant,
	) -> BoxFuture<'a, Result<(), Error>>;

	/// Removes a transfer from the client and keeps its data on disk.
	fn remove_keeping_data<'a>(
		&'a self,
		permit: &'a WritePermit,
		id: &'a TransferId,
		deadline: Instant,
	) -> BoxFuture<'a, Result<(), Error>>;

	/// Removes a transfer from the client and deletes its data from disk.
	fn remove_with_data<'a>(
		&'a self,
		permit: &'a WritePermit,
		id: &'a TransferId,
		deadline: Instant,
	) -> BoxFuture<'a, Result<(), Error>>;

	/// Checks a transfer's data on disk again.
	fn recheck<'a>(
		&'a self,
		permit: &'a WritePermit,
		id: &'a TransferId,
		deadline: Instant,
	) -> BoxFuture<'a, Result<(), Error>>;

	/// Moves a transfer in the queue. Needs [`Capabilities::reorder`].
	fn reorder<'a>(
		&'a self,
		permit: &'a WritePermit,
		id: &'a TransferId,
		to: QueueMove,
		deadline: Instant,
	) -> BoxFuture<'a, Result<(), Error>>;

	/// Starts a transfer past the queue's limits, or puts it back under them. Needs
	/// [`Capabilities::force_start`].
	fn force_start<'a>(
		&'a self,
		permit: &'a WritePermit,
		id: &'a TransferId,
		forced: bool,
		deadline: Instant,
	) -> BoxFuture<'a, Result<(), Error>>;

	/// Puts a transfer in a category, or in none when `category` is empty. Needs
	/// [`Capabilities::categories`].
	///
	/// Clearing has two answers and no third: the transfer is in no category afterwards, or
	/// the call is refused with [`Error::Unsupported`] and has changed nothing. A client whose
	/// categories are labels refuses for a transfer that carries more labels, because the next
	/// of them would read as its category.
	fn set_category<'a>(
		&'a self,
		permit: &'a WritePermit,
		id: &'a TransferId,
		category: &'a str,
		deadline: Instant,
	) -> BoxFuture<'a, Result<(), Error>>;

	/// Adds a transfer by magnet link. Needs [`Capabilities::add_magnet`].
	fn add_magnet<'a>(
		&'a self,
		permit: &'a WritePermit,
		magnet: &'a str,
		options: &'a AddOptions,
		deadline: Instant,
	) -> BoxFuture<'a, Result<Added, Error>>;

	/// Adds a transfer by torrent file. Needs [`Capabilities::add_torrent_file`].
	fn add_torrent_file<'a>(
		&'a self,
		permit: &'a WritePermit,
		file: &'a [u8],
		options: &'a AddOptions,
		deadline: Instant,
	) -> BoxFuture<'a, Result<Added, Error>>;

	/// Adds a transfer by NZB file. Needs [`Capabilities::add_nzb`].
	fn add_nzb<'a>(
		&'a self,
		permit: &'a WritePermit,
		file: &'a [u8],
		options: &'a AddOptions,
		deadline: Instant,
	) -> BoxFuture<'a, Result<Added, Error>>;
}
