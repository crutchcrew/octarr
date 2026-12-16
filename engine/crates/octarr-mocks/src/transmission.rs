//! A mock Transmission: the RPC of Transmission 4.1 at `/transmission/rpc`, in its JSON-RPC 2.0
//! form.
//!
//! It follows the real daemon where a client can tell the difference:
//!
//! - Every call is a `POST`, a read too. The request log classes each one by its method, as the
//!   daemon's own table of methods with side effects does.
//! - A request without the right `X-Transmission-Session-Id` is answered 409 with the right one in
//!   that header, and is not carried out. [`TransmissionState::session_id`] can be changed while
//!   the mock runs, as the daemon does every hour.
//! - A wrong user or password is answered 401, before the session id is looked at.
//! - A request without `ids` means every torrent, and `recently_active` in the place of an id
//!   means the ones that changed lately, which here is every torrent. An adapter that let either
//!   through would change them all, and a test would see it.
//! - An error is answered 200 with an `error` object.
//! - With [`TransmissionState::json_rpc`] off it is a daemon from before 4.1: a JSON-RPC request
//!   is answered in the old form, "method name not recognized". Of the old protocol itself only
//!   `session-get` is served, which is how a client finds out what it is talking to.
//!
//! `torrent_get` is served in its `objects` format only.

use std::io;
use std::net::SocketAddr;
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard};

use axum::extract::{Extension, State};
use axum::http::header::{AUTHORIZATION, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// Invented torrent ids, the same ones as the other mock download client uses.
pub use crate::qbittorrent::{hash, hash_of_file};
use crate::server::{self, App, Asked, Fault, Mock, lock};

/// The path of the RPC.
pub const RPC_PATH: &str = "/transmission/rpc";

/// The header a request proves its session with.
const SESSION_HEADER: &str = "x-transmission-session-id";

/// The header the 409 answer names the RPC version in, since 4.1.
const RPC_VERSION_HEADER: &str = "x-transmission-rpc-version";

/// The methods without side effects, by their names in both protocols. Everything else is a
/// write.
const READS: [&str; 12] = [
	"free_space",
	"group_get",
	"port_test",
	"session_get",
	"session_stats",
	"torrent_get",
	"free-space",
	"group-get",
	"port-test",
	"session-get",
	"session-stats",
	"torrent-get",
];

/// What the daemon writes for a torrent whose files are gone.
pub const NO_DATA_FOUND: &str = "No data found! Ensure your drives are connected or use \"Set Location\". To re-download, use \"Verify Local Data\" and start the torrent afterwards.";

/// The number a mock writes in place of an enum value under [`Fault::UnknownEnum`].
const UNKNOWN_ENUM_NUMBER: i64 = 99;

/// The status numbers of `torrent_get`.
pub mod status {
	/// Stopped.
	pub const STOPPED: i64 = 0;
	/// Queued to check its files.
	pub const CHECK_WAIT: i64 = 1;
	/// Checking its files.
	pub const CHECK: i64 = 2;
	/// Queued to download.
	pub const DOWNLOAD_WAIT: i64 = 3;
	/// Downloading.
	pub const DOWNLOAD: i64 = 4;
	/// Queued to seed.
	pub const SEED_WAIT: i64 = 5;
	/// Seeding.
	pub const SEED: i64 = 6;
}

/// The error numbers of `torrent_get`.
pub mod error {
	/// No error.
	pub const OK: i64 = 0;
	/// A tracker answered with a warning.
	pub const TRACKER_WARNING: i64 = 1;
	/// A tracker answered with an error.
	pub const TRACKER_ERROR: i64 = 2;
	/// Something went wrong on this machine, and the torrent was stopped.
	pub const LOCAL_ERROR: i64 = 3;
}

/// The error codes of the RPC, beside the ones JSON-RPC defines.
mod code {
	pub const PARSE_ERROR: i64 = -32700;
	pub const INVALID_REQUEST: i64 = -32600;
	pub const METHOD_NOT_FOUND: i64 = -32601;
	pub const INVALID_PARAMS: i64 = -32602;
	pub const PATH_NOT_ABSOLUTE: i64 = 3;
	pub const UNRECOGNIZED_INFO: i64 = 4;
	pub const HTTP_ERROR: i64 = 8;
	pub const CORRUPT_TORRENT: i64 = 9;
}

/// One file of a torrent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct File {
	/// The path inside the torrent.
	pub name: String,
	/// The size, in bytes.
	pub length: i64,
	/// The bytes of it that are there.
	pub bytes_completed: i64,
	/// Whether it is to be downloaded.
	pub wanted: bool,
	/// Transmission's priority number: -1 low, 0 normal, 1 high.
	pub priority: i64,
}

/// One tracker of a torrent, as `tracker_stats` describes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tracker {
	/// The announce URL.
	pub announce: String,
	/// The tier.
	pub tier: i64,
	/// Transmission's state number: 0 inactive, 1 waiting, 2 queued, 3 active.
	pub announce_state: i64,
	/// Whether it was ever asked.
	pub has_announced: bool,
	/// Whether the last announce worked.
	pub last_announce_succeeded: bool,
	/// Whether the last announce timed out.
	pub last_announce_timed_out: bool,
	/// What the last announce ended with.
	pub last_announce_result: String,
	/// Seeds the tracker reported, or -1.
	pub seeder_count: i64,
	/// Leechers the tracker reported, or -1.
	pub leecher_count: i64,
}

/// One peer of a torrent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Peer {
	/// The address.
	pub address: String,
	/// The port.
	pub port: u16,
	/// The program the peer runs.
	pub client_name: String,
	/// How much the peer has, from 0 to 1.
	pub progress: f64,
	/// Download speed from the peer, in bytes per second.
	pub rate_to_client: i64,
	/// Upload speed to the peer, in bytes per second.
	pub rate_to_peer: i64,
	/// The connection flags.
	pub flag_str: String,
}

/// One torrent, with the fields `torrent_get` reports under Transmission's own names.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[expect(
	clippy::struct_excessive_bools,
	reason = "the fields are the daemon's own, and it has this many flags"
)]
pub struct Torrent {
	/// The info hash: forty hex digits.
	pub hash_string: String,
	/// The name.
	pub name: String,
	/// One of the [`status`] numbers.
	pub status: i64,
	/// One of the [`error`] numbers.
	pub error: i64,
	/// The message of the error.
	pub error_string: String,
	/// Whether it has been idle for longer than the session's stalled time.
	pub is_stalled: bool,
	/// Whether it was stopped because it met its seed ratio.
	pub is_finished: bool,
	/// How much of the wanted files is done, from 0 to 1.
	pub percent_done: f64,
	/// How much of a magnet link's metadata is there, from 0 to 1.
	pub metadata_percent_complete: f64,
	/// How far a check has come, from 0 to 1.
	pub recheck_progress: f64,
	/// The size of every file, in bytes.
	pub total_size: i64,
	/// The size of the wanted files, in bytes.
	pub size_when_done: i64,
	/// The bytes still to download.
	pub left_until_done: i64,
	/// Bytes downloaded, ever.
	pub downloaded_ever: i64,
	/// Bytes uploaded, ever.
	pub uploaded_ever: i64,
	/// Download speed, in bytes per second.
	pub rate_download: i64,
	/// Upload speed, in bytes per second.
	pub rate_upload: i64,
	/// Seconds left: -1 is not available, -2 is unknown.
	pub eta: i64,
	/// Peers connected.
	pub peers_connected: i64,
	/// Peers that send data.
	pub peers_sending_to_us: i64,
	/// Peers that take data.
	pub peers_getting_from_us: i64,
	/// Web seeds that send data.
	pub webseeds_sending_to_us: i64,
	/// Uploaded over downloaded: -1 is not available, -2 is without end.
	pub upload_ratio: f64,
	/// The labels, in the order they were set.
	pub labels: Vec<String>,
	/// Where it is saved.
	pub download_dir: String,
	/// When it was added, in Unix seconds.
	pub added_date: i64,
	/// When it finished, in Unix seconds, or 0.
	pub done_date: i64,
	/// Whether it comes from a private tracker.
	pub is_private: bool,
	/// The place in the queue, from 0.
	pub queue_position: i64,
	/// Whether it downloads in order.
	pub sequential_download: bool,
	/// Its files, served as `files` and `file_stats`.
	pub files: Vec<File>,
	/// Its trackers, served as `tracker_stats`.
	pub trackers: Vec<Tracker>,
	/// Its peers.
	pub peers: Vec<Peer>,
	/// Fields laid over what `torrent_get` writes, under Transmission's own names: for a test of
	/// a build that writes a field another way.
	pub overrides: Map<String, Value>,
	/// The number the daemon gave it. It changes when the daemon restarts, so nothing should
	/// address a torrent by it.
	#[serde(skip)]
	id: i64,
}

impl Default for Torrent {
	fn default() -> Self {
		Self::new(
			"0000000000000000000000000000000000000000",
			"Example Torrent",
			status::STOPPED,
		)
	}
}

impl Torrent {
	/// A torrent with `status`, with numbers that fit it: one that seeds or waits to seed is
	/// finished, one that downloads has peers, any other is half done and idle.
	#[must_use]
	pub fn new(hash: &str, name: &str, status: i64) -> Self {
		let done = matches!(status, status::SEED | status::SEED_WAIT);
		let size = 2_000_000_000;
		let have = if done { size } else { size / 2 };
		let downloading = status == status::DOWNLOAD;
		let seeding = status == status::SEED;
		let running = downloading || seeding;

		Self {
			hash_string: hash.to_owned(),
			name: name.to_owned(),
			status,
			error: error::OK,
			error_string: String::new(),
			is_stalled: false,
			is_finished: false,
			percent_done: if done { 1.0 } else { 0.5 },
			metadata_percent_complete: 1.0,
			recheck_progress: if status == status::CHECK { 0.25 } else { 0.0 },
			total_size: size,
			size_when_done: size,
			left_until_done: size - have,
			downloaded_ever: have,
			uploaded_ever: have / 4,
			rate_download: if downloading { 1_000_000 } else { 0 },
			rate_upload: if seeding { 250_000 } else { 0 },
			eta: if downloading { 1000 } else { -1 },
			peers_connected: if running { 7 } else { 0 },
			peers_sending_to_us: if downloading { 5 } else { 0 },
			peers_getting_from_us: if running { 2 } else { 0 },
			webseeds_sending_to_us: 0,
			upload_ratio: 0.25,
			labels: Vec::new(),
			download_dir: "/example/downloads".to_owned(),
			added_date: 1_893_456_000,
			done_date: if done { 1_893_459_600 } else { 0 },
			is_private: false,
			queue_position: 0,
			sequential_download: false,
			files: vec![
				File {
					name: format!("{name}/example-part-1.bin"),
					length: size / 2,
					bytes_completed: size / 2,
					wanted: true,
					priority: 0,
				},
				File {
					name: format!("{name}/example-part-2.bin"),
					length: size / 2,
					bytes_completed: if done { size / 2 } else { 0 },
					wanted: true,
					priority: 1,
				},
			],
			trackers: vec![Tracker {
				announce: "http://tracker.example/announce".to_owned(),
				tier: 0,
				announce_state: i64::from(running),
				has_announced: true,
				last_announce_succeeded: true,
				last_announce_timed_out: false,
				last_announce_result: "Success".to_owned(),
				seeder_count: 5,
				leecher_count: 2,
			}],
			peers: if running {
				vec![
					Peer {
						address: "192.0.2.10".to_owned(),
						port: 51413,
						client_name: "Example Client 1.0".to_owned(),
						progress: 1.0,
						rate_to_client: 500_000,
						rate_to_peer: 0,
						flag_str: "D".to_owned(),
					},
					Peer {
						address: "2001:db8::10".to_owned(),
						port: 51413,
						client_name: "Example Client 2.0".to_owned(),
						progress: 0.25,
						rate_to_client: 0,
						rate_to_peer: 100_000,
						flag_str: "U".to_owned(),
					},
				]
			} else {
				Vec::new()
			},
			overrides: Map::new(),
			id: 0,
		}
	}

	/// The same torrent with all of its data there.
	#[must_use]
	pub fn finished(mut self) -> Self {
		self.finish();
		self
	}

	/// The same torrent with nobody to download from, as a download without peers reads until
	/// the session's stalled time has passed.
	#[must_use]
	pub fn without_peers(mut self) -> Self {
		self.idle();
		self
	}

	/// The same torrent as a magnet link whose metadata is not there yet.
	#[must_use]
	pub fn without_metadata(mut self) -> Self {
		self.idle();
		self.metadata_percent_complete = 0.0;
		self.percent_done = 0.0;
		self.total_size = 0;
		self.size_when_done = 0;
		self.left_until_done = 0;
		self.downloaded_ever = 0;
		self.uploaded_ever = 0;
		self.files.clear();
		self
	}

	/// The same torrent with an error of `kind`, one of the [`error`] numbers.
	#[must_use]
	pub fn with_error(mut self, kind: i64, message: &str) -> Self {
		self.error = kind;
		message.clone_into(&mut self.error_string);
		self
	}

	/// The same torrent with `labels`.
	#[must_use]
	pub fn labelled(mut self, labels: &[&str]) -> Self {
		self.labels = labels.iter().map(|&label| label.to_owned()).collect();
		self
	}

	fn finish(&mut self) {
		self.percent_done = 1.0;
		self.left_until_done = 0;
		self.downloaded_ever = self.size_when_done;
		self.done_date = 1_893_459_600;

		for file in &mut self.files {
			file.bytes_completed = file.length;
		}
	}

	fn idle(&mut self) {
		self.rate_download = 0;
		self.rate_upload = 0;
		self.eta = -1;
		self.peers_connected = 0;
		self.peers_sending_to_us = 0;
		self.peers_getting_from_us = 0;
		self.peers.clear();
	}

	fn done(&self) -> bool {
		self.metadata_percent_complete >= 1.0 && self.left_until_done == 0
	}

	/// Every field `torrent_get` can be asked for, as far as the mock has them. `unknown` writes
	/// each enum value as a number no client knows.
	fn fields(&self, unknown: bool) -> Map<String, Value> {
		let number = |value: i64| if unknown { UNKNOWN_ENUM_NUMBER } else { value };
		let files: Vec<Value> = self
			.files
			.iter()
			.map(|file| {
				json!({
					"begin_piece": 0, "bytes_completed": file.bytes_completed, "end_piece": 1,
					"length": file.length, "name": file.name,
				})
			})
			.collect();
		let file_stats: Vec<Value> = self
			.files
			.iter()
			.map(|file| {
				json!({
					"bytes_completed": file.bytes_completed, "priority": number(file.priority),
					"wanted": file.wanted,
				})
			})
			.collect();
		let tracker_stats = self.tracker_stats(unknown);
		let peers = self.peers();
		let value = json!({
			"activity_date": 1_893_459_000,
			"added_date": self.added_date,
			"bandwidth_priority": 0,
			"comment": "",
			"corrupt_ever": 0,
			"desired_available": self.left_until_done,
			"done_date": self.done_date,
			"download_dir": self.download_dir,
			"downloaded_ever": self.downloaded_ever,
			"error": number(self.error),
			"error_string": self.error_string,
			"eta": self.eta,
			"eta_idle": -1,
			"file_count": self.files.len(),
			"file_stats": file_stats,
			"files": files,
			"group": "",
			"hash_string": self.hash_string,
			"have_unchecked": 0,
			"have_valid": self.size_when_done - self.left_until_done,
			"id": self.id,
			"is_finished": self.is_finished,
			"is_private": self.is_private,
			"is_stalled": self.is_stalled,
			"labels": self.labels,
			"left_until_done": self.left_until_done,
			"magnet_link": format!("magnet:?xt=urn:btih:{}", self.hash_string),
			"metadata_percent_complete": self.metadata_percent_complete,
			"name": self.name,
			"peers": peers,
			"peers_connected": self.peers_connected,
			"peers_getting_from_us": self.peers_getting_from_us,
			"peers_sending_to_us": self.peers_sending_to_us,
			"percent_complete": self.percent_done,
			"percent_done": self.percent_done,
			"queue_position": self.queue_position,
			"rate_download": self.rate_download,
			"rate_upload": self.rate_upload,
			"recheck_progress": self.recheck_progress,
			"seconds_downloading": 3600,
			"seconds_seeding": 0,
			"sequential_download": self.sequential_download,
			"size_when_done": self.size_when_done,
			"start_date": self.added_date,
			"status": number(self.status),
			"total_size": self.total_size,
			"tracker_stats": tracker_stats,
			"upload_ratio": self.upload_ratio,
			"uploaded_ever": self.uploaded_ever,
			"webseeds_sending_to_us": self.webseeds_sending_to_us,
		});
		let mut fields = match value {
			Value::Object(fields) => fields,
			_ => Map::new(),
		};

		fields.extend(self.overrides.clone());

		fields
	}

	/// The trackers as `tracker_stats` writes them.
	fn tracker_stats(&self, unknown: bool) -> Vec<Value> {
		let number = |value: i64| if unknown { UNKNOWN_ENUM_NUMBER } else { value };

		(0_i64..)
			.zip(&self.trackers)
			.map(|(id, tracker)| {
				json!({
					"announce": tracker.announce, "announce_state": number(tracker.announce_state),
					"download_count": 10, "downloader_count": 1,
					"has_announced": tracker.has_announced, "has_scraped": true,
					"host": "tracker.example:80", "id": id, "is_backup": false,
					"last_announce_peer_count": 7,
					"last_announce_result": tracker.last_announce_result,
					"last_announce_start_time": 1_893_459_000,
					"last_announce_succeeded": tracker.last_announce_succeeded,
					"last_announce_time": 1_893_459_000,
					"last_announce_timed_out": tracker.last_announce_timed_out,
					"last_scrape_result": "", "last_scrape_start_time": 1_893_459_000,
					"last_scrape_succeeded": true, "last_scrape_time": 1_893_459_000,
					"last_scrape_timed_out": false, "leecher_count": tracker.leecher_count,
					"next_announce_time": 1_893_460_000, "next_scrape_time": 1_893_460_000,
					"scrape": "http://tracker.example/scrape", "scrape_state": 1,
					"seeder_count": tracker.seeder_count, "sitename": "tracker",
					"tier": tracker.tier,
				})
			})
			.collect()
	}

	/// The peers as `peers` writes them.
	fn peers(&self) -> Vec<Value> {
		self.peers
			.iter()
			.map(|peer| {
				json!({
					"address": peer.address, "bytes_to_client": 1000, "bytes_to_peer": 0,
					"client_is_choked": false, "client_is_interested": true,
					"client_name": peer.client_name, "flag_str": peer.flag_str,
					"is_downloading_from": peer.rate_to_client > 0, "is_encrypted": true,
					"is_incoming": false, "is_uploading_to": peer.rate_to_peer > 0,
					"is_utp": false, "peer_id": "LUVYMDEwMC0=", "peer_is_choked": true,
					"peer_is_interested": false, "port": peer.port, "progress": peer.progress,
					"rate_to_client": peer.rate_to_client, "rate_to_peer": peer.rate_to_peer,
				})
			})
			.collect()
	}

	/// What `torrent_add` says about the torrent.
	fn named(&self) -> Value {
		json!({ "hash_string": self.hash_string, "id": self.id, "name": self.name })
	}
}

/// What the mock serves.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
#[expect(
	clippy::struct_excessive_bools,
	reason = "the fields are the daemon's own settings, and it has this many switches"
)]
pub struct TransmissionState {
	/// The user a request must name. Ignored while `password` is empty.
	pub username: String,
	/// The password a request must carry. Empty switches authentication off, as in a daemon
	/// without `rpc-authentication-required`.
	pub password: String,
	/// What `session_get` reports as `version`.
	pub version: String,
	/// What `session_get` reports as `rpc_version`.
	pub rpc_version: i64,
	/// What `session_get` reports as `rpc_version_semver`.
	pub rpc_version_semver: String,
	/// Whether the daemon speaks JSON-RPC 2.0. Off is a daemon from before 4.1.
	pub json_rpc: bool,
	/// The session id a request must carry.
	pub session_id: String,
	/// The torrents.
	pub torrents: Vec<Torrent>,
	/// Where torrents are saved by default.
	pub download_dir: String,
	/// Free space in any directory, in bytes.
	pub free_space: i64,
	/// The port for incoming connections.
	pub peer_port: u16,
	/// What the port test finds, or `None` when the checker cannot be reached.
	pub port_is_open: Option<bool>,
	/// The download limit, in kB per second.
	pub speed_limit_down: i64,
	/// Whether the download limit is switched on.
	pub speed_limit_down_enabled: bool,
	/// The upload limit, in kB per second.
	pub speed_limit_up: i64,
	/// Whether the upload limit is switched on.
	pub speed_limit_up_enabled: bool,
	/// The alternative download limit, in kB per second.
	pub alt_speed_down: i64,
	/// The alternative upload limit, in kB per second.
	pub alt_speed_up: i64,
	/// Whether the alternative limits are switched on.
	pub alt_speed_enabled: bool,
	/// Whether a torrent that is added starts when the request does not say.
	pub start_added_torrents: bool,
	/// The torrents that were removed: the hash, and whether the data went too.
	#[serde(skip)]
	pub removed: Vec<(String, bool)>,
	/// Answers every request 409, the one with the right session id too: a daemon no client
	/// should keep asking. With an empty `session_id` the 409 names no id at all.
	#[serde(skip)]
	pub refuses_sessions: bool,
	/// Answers every call that changes something with an error that says this, and carries
	/// none of them out: a daemon, or something in its place, that writes what it likes into
	/// an error.
	#[serde(skip)]
	pub refusal: Option<String>,
	#[serde(skip)]
	next_id: i64,
}

impl Default for TransmissionState {
	fn default() -> Self {
		Self::new("", "")
	}
}

impl TransmissionState {
	/// An empty Transmission 4.1 that takes `username` and `password`.
	#[must_use]
	pub fn new(username: &str, password: &str) -> Self {
		Self {
			username: username.to_owned(),
			password: password.to_owned(),
			version: "4.1.5 (004527f8d1)".to_owned(),
			rpc_version: 19,
			rpc_version_semver: "6.0.1".to_owned(),
			json_rpc: true,
			session_id: "ExampleSessionId0000000000000000000000000000001".to_owned(),
			torrents: Vec::new(),
			download_dir: "/example/downloads".to_owned(),
			free_space: 50_000_000_000,
			peer_port: 51413,
			port_is_open: Some(true),
			speed_limit_down: 100,
			speed_limit_down_enabled: false,
			speed_limit_up: 1000,
			speed_limit_up_enabled: true,
			alt_speed_down: 500,
			alt_speed_up: 100,
			alt_speed_enabled: false,
			start_added_torrents: true,
			removed: Vec::new(),
			refuses_sessions: false,
			refusal: None,
			next_id: 1,
		}
	}

	/// The same daemon as a Transmission 4.0, which does not speak JSON-RPC 2.0.
	#[must_use]
	pub fn before_json_rpc(mut self) -> Self {
		"4.0.6 (38c164933e)".clone_into(&mut self.version);
		self.rpc_version = 17;
		"5.3.0".clone_into(&mut self.rpc_version_semver);
		self.json_rpc = false;
		self
	}

	/// A daemon with one torrent in each state a Transmission torrent can be in, numbered from 1
	/// in this order: downloading, downloading without peers, downloading and stalled, fetching
	/// metadata, queued to download, stopped, queued to check, checking, seeding, queued to
	/// seed, stopped when done, stopped at its seed ratio, stopped by an error, stopped without
	/// its files, downloading with a tracker warning, seeding with a tracker error.
	#[must_use]
	pub fn example(username: &str, password: &str) -> Self {
		let mut state = Self::new(username, password);
		let torrent = |number: u32, status: i64| {
			Torrent::new(&hash(number), &format!("Example Torrent {number}"), status)
		};
		let mut stalled = torrent(3, status::DOWNLOAD).without_peers();
		stalled.is_stalled = true;
		let mut at_ratio = torrent(12, status::STOPPED).finished();
		at_ratio.is_finished = true;

		for torrent in [
			torrent(1, status::DOWNLOAD),
			torrent(2, status::DOWNLOAD).without_peers(),
			stalled,
			torrent(4, status::DOWNLOAD).without_metadata(),
			torrent(5, status::DOWNLOAD_WAIT),
			torrent(6, status::STOPPED),
			torrent(7, status::CHECK_WAIT),
			torrent(8, status::CHECK),
			torrent(9, status::SEED),
			torrent(10, status::SEED_WAIT),
			torrent(11, status::STOPPED).finished(),
			at_ratio,
			torrent(13, status::STOPPED).with_error(error::LOCAL_ERROR, "Permission denied"),
			torrent(14, status::STOPPED).with_error(error::LOCAL_ERROR, NO_DATA_FOUND),
			torrent(15, status::DOWNLOAD)
				.with_error(error::TRACKER_WARNING, "Example tracker warning"),
			torrent(16, status::SEED).with_error(error::TRACKER_ERROR, "Unregistered torrent"),
		] {
			state.add(torrent);
		}

		state
	}

	/// Adds `torrent` at the end of the queue.
	pub fn add(&mut self, mut torrent: Torrent) {
		torrent.id = self.next_id;
		self.next_id += 1;
		torrent.queue_position = i64::try_from(self.torrents.len()).unwrap_or(i64::MAX);
		self.torrents.push(torrent);
	}

	/// The torrent with `hash`.
	pub fn torrent(&mut self, hash: &str) -> Option<&mut Torrent> {
		self.torrents
			.iter_mut()
			.find(|torrent| torrent.hash_string.eq_ignore_ascii_case(hash))
	}

	/// The hashes of the torrents `ids` names, read as the daemon reads it: nothing is every
	/// torrent, a number is the daemon's own id, a string is a hash or `recently_active`, and a
	/// list is each of its entries.
	fn select(&self, ids: Option<&Value>) -> Vec<String> {
		let all = || {
			self.torrents
				.iter()
				.map(|torrent| torrent.hash_string.clone())
				.collect::<Vec<_>>()
		};
		let one = |id: &Value| -> Vec<String> {
			if let Some(number) = id.as_i64() {
				return self
					.torrents
					.iter()
					.filter(|torrent| torrent.id == number)
					.map(|torrent| torrent.hash_string.clone())
					.collect();
			}

			match id.as_str() {
				// The ones that changed in the last minute, which here is all of them
				Some("recently_active") => all(),
				Some(hash) => self
					.torrents
					.iter()
					.filter(|torrent| torrent.hash_string.eq_ignore_ascii_case(hash.trim()))
					.map(|torrent| torrent.hash_string.clone())
					.collect(),
				None => Vec::new(),
			}
		};

		match ids {
			None => all(),
			Some(Value::Array(list)) => list.iter().flat_map(one).collect(),
			Some(id) => one(id),
		}
	}

	/// Changes each torrent `ids` names.
	fn each(&mut self, ids: Option<&Value>, change: impl Fn(&mut Torrent)) {
		for hash in self.select(ids) {
			if let Some(torrent) = self.torrent(&hash) {
				change(torrent);
			}
		}
	}

	/// The hashes in queue order.
	fn queue(&self) -> Vec<String> {
		let mut queued: Vec<&Torrent> = self.torrents.iter().collect();
		queued.sort_by_key(|torrent| torrent.queue_position);

		queued
			.into_iter()
			.map(|torrent| torrent.hash_string.clone())
			.collect()
	}

	/// Gives every torrent its place in `order`.
	fn renumber(&mut self, order: &[String]) {
		for torrent in &mut self.torrents {
			torrent.queue_position = order
				.iter()
				.position(|hash| hash == &torrent.hash_string)
				.and_then(|at| i64::try_from(at).ok())
				.unwrap_or(i64::MAX);
		}
	}

	/// The session as `session_get` writes it.
	fn session(&self) -> Map<String, Value> {
		let value = json!({
			"alt_speed_down": self.alt_speed_down,
			"alt_speed_enabled": self.alt_speed_enabled,
			"alt_speed_time_enabled": false,
			"alt_speed_up": self.alt_speed_up,
			"config_dir": "/example/config",
			"dht_enabled": true,
			"download_dir": self.download_dir,
			"download_queue_enabled": true,
			"download_queue_size": 5,
			"encryption": "preferred",
			"incomplete_dir": "/example/incomplete",
			"incomplete_dir_enabled": false,
			"peer_port": self.peer_port,
			"peer_port_random_on_start": false,
			"port_forwarding_enabled": false,
			"queue_stalled_enabled": true,
			"queue_stalled_minutes": 30,
			"rpc_version": self.rpc_version,
			"rpc_version_minimum": 14,
			"rpc_version_semver": self.rpc_version_semver,
			"seed_queue_enabled": false,
			"seed_queue_size": 10,
			"session_id": self.session_id,
			"speed_limit_down": self.speed_limit_down,
			"speed_limit_down_enabled": self.speed_limit_down_enabled,
			"speed_limit_up": self.speed_limit_up,
			"speed_limit_up_enabled": self.speed_limit_up_enabled,
			"start_added_torrents": self.start_added_torrents,
			"units": {
				"memory_bytes": 1024, "memory_units": ["KiB", "MiB", "GiB", "TiB"],
				"size_bytes": 1000, "size_units": ["kB", "MB", "GB", "TB"],
				"speed_bytes": 1000, "speed_units": ["kB/s", "MB/s", "GB/s", "TB/s"],
			},
			"version": self.version,
		});

		match value {
			Value::Object(map) => map,
			_ => Map::new(),
		}
	}
}

/// A running mock Transmission. It is a [`Mock`], plus a way to change what it serves.
#[derive(Debug)]
pub struct MockTransmission {
	mock: Mock,
	state: Arc<Mutex<TransmissionState>>,
}

impl MockTransmission {
	/// The state the mock serves, to read or change while it runs.
	pub fn state(&self) -> MutexGuard<'_, TransmissionState> {
		lock(&self.state)
	}

	/// The method and the parameters of every RPC request the mock got, oldest first. A request
	/// whose body was not JSON is left out.
	#[must_use]
	pub fn calls(&self) -> Vec<(String, Value)> {
		self.mock
			.requests()
			.iter()
			.filter_map(|request| serde_json::from_slice::<Value>(&request.body).ok())
			.map(|body| {
				let method = body.get("method").and_then(Value::as_str).unwrap_or("");
				let params = body.get("params").or_else(|| body.get("arguments"));

				(method.to_owned(), params.cloned().unwrap_or(Value::Null))
			})
			.collect()
	}
}

impl Deref for MockTransmission {
	type Target = Mock;

	fn deref(&self) -> &Mock {
		&self.mock
	}
}

/// Starts a mock Transmission on a free loopback port.
pub async fn start(state: TransmissionState) -> io::Result<MockTransmission> {
	start_on(SocketAddr::from(([127, 0, 0, 1], 0)), state).await
}

/// Starts a mock Transmission on `listen`.
pub async fn start_on(
	listen: SocketAddr,
	state: TransmissionState,
) -> io::Result<MockTransmission> {
	let basic = format!(
		"Basic {}",
		BASE64.encode(format!("{}:{}", state.username, state.password))
	);
	let open = state.password.is_empty();
	let state = Arc::new(Mutex::new(state));
	let routes = Router::new()
		.route(RPC_PATH, any(rpc))
		.fallback(|| async { page(StatusCode::NOT_FOUND, "") })
		.with_state(Arc::clone(&state));
	let app = App {
		authorized: Box::new(move |headers| {
			open || headers
				.get(AUTHORIZATION)
				.is_some_and(|value| value.as_bytes() == basic.as_bytes())
		}),
		refusal: || {
			let mut response = page(StatusCode::UNAUTHORIZED, "");
			response.headers_mut().insert(
				WWW_AUTHENTICATE,
				axum::http::HeaderValue::from_static("Basic realm=\"Transmission\""),
			);
			response
		},
		// Transmission's enum values are numbers, which the handler replaces itself
		enum_keys: &[],
	};

	Ok(MockTransmission {
		mock: server::start_classed(listen, routes, app, asked).await?,
		state,
	})
}

/// What a request asks for: a write for every method but the ones without side effects. A body
/// that names no method counts as a write, because the mock cannot tell.
fn asked(_method: &Method, _path: &str, body: &[u8]) -> Asked {
	let reads = serde_json::from_slice::<Value>(body)
		.ok()
		.and_then(|body| Some(READS.contains(&body.get("method")?.as_str()?)))
		.unwrap_or(false);

	if reads { Asked::Read } else { Asked::Write }
}

/// An error page as the daemon writes them.
fn page(status: StatusCode, text: &str) -> Response {
	let reason = status.canonical_reason().unwrap_or_default();

	(
		status,
		format!("<h1>{}: {reason}</h1>{text}", status.as_u16()),
	)
		.into_response()
}

/// How one RPC method ended: its result, or an error with its code, its message and what goes
/// into the error's data.
type Outcome = Result<Map<String, Value>, (i64, String, Map<String, Value>)>;

fn fail(code: i64, error_string: &str) -> Outcome {
	Err((code, error_string.to_owned(), Map::new()))
}

/// The message the daemon writes for an error code.
fn message_of(code: i64) -> &'static str {
	match code {
		code::PARSE_ERROR => "Parse error",
		code::INVALID_REQUEST => "Invalid Request",
		code::METHOD_NOT_FOUND => "Method not found",
		code::INVALID_PARAMS => "Invalid params",
		code::PATH_NOT_ABSOLUTE => "path is not absolute",
		code::UNRECOGNIZED_INFO => "unrecognized info",
		code::HTTP_ERROR => "HTTP error from backend service",
		code::CORRUPT_TORRENT => "invalid or corrupt torrent file",
		_ => "",
	}
}

/// The JSON-RPC answer to the request `id`.
fn answer(id: &Value, outcome: Outcome) -> Response {
	let body = match outcome {
		Ok(result) => json!({ "jsonrpc": "2.0", "result": result, "id": id }),
		Err((code, error_string, result)) => {
			let mut data = Map::new();

			if !error_string.is_empty() {
				data.insert("error_string".to_owned(), json!(error_string));
			}

			if !result.is_empty() {
				data.insert("result".to_owned(), Value::Object(result));
			}

			let mut error = json!({ "code": code, "message": message_of(code) });

			if !data.is_empty() {
				error["data"] = Value::Object(data);
			}

			json!({ "jsonrpc": "2.0", "error": error, "id": id })
		}
	};

	Json(body).into_response()
}

type Shared = State<Arc<Mutex<TransmissionState>>>;

/// The RPC, in the order the real daemon decides: the method, the session id, then the request.
/// The credential was checked before this.
async fn rpc(
	State(state): Shared,
	fault: Option<Extension<Fault>>,
	method: Method,
	headers: HeaderMap,
	body: axum::body::Bytes,
) -> Response {
	let mut state = lock(&state);
	let sent = headers
		.get(SESSION_HEADER)
		.and_then(|value| value.to_str().ok());

	if state.refuses_sessions || sent != Some(state.session_id.as_str()) {
		let mut response = page(
			StatusCode::CONFLICT,
			"<p>Your request had an invalid session_id header.</p>",
		);
		let headers = response.headers_mut();

		if !state.session_id.is_empty()
			&& let Ok(id) = state.session_id.parse()
		{
			headers.insert(SESSION_HEADER, id);
		}

		if state.json_rpc
			&& let Ok(version) = state.rpc_version_semver.parse()
		{
			headers.insert(RPC_VERSION_HEADER, version);
		}

		return response;
	}

	if method != Method::POST {
		return page(StatusCode::METHOD_NOT_ALLOWED, "");
	}

	let Ok(request) = serde_json::from_slice::<Value>(&body) else {
		return answer(
			&Value::Null,
			fail(code::PARSE_ERROR, "the request is not JSON"),
		);
	};
	let Some(fields) = request.as_object() else {
		// The real daemon takes a list of requests too, which no tentacle sends
		return answer(
			&Value::Null,
			fail(code::INVALID_REQUEST, "request must be an Object"),
		);
	};
	let method = fields.get("method").and_then(Value::as_str).unwrap_or("");

	match fields.get("jsonrpc").and_then(Value::as_str) {
		Some("2.0") if state.json_rpc => {}
		Some(_) if state.json_rpc => {
			return answer(
				&Value::Null,
				fail(code::INVALID_REQUEST, "JSON-RPC version is not 2.0"),
			);
		}
		// The old protocol, and all a daemon from before 4.1 has
		_ => return old_protocol(&state, method, fields),
	}

	let empty = Map::new();
	let params = fields
		.get("params")
		.and_then(Value::as_object)
		.unwrap_or(&empty);
	let unknown = matches!(fault, Some(Extension(Fault::UnknownEnum)));

	if !READS.contains(&method)
		&& let Some(refusal) = &state.refusal
	{
		return answer(
			fields.get("id").unwrap_or(&Value::Null),
			fail(code::HTTP_ERROR, refusal),
		);
	}

	let Some(id) = fields.get("id") else {
		// A request without an id is a notification: it is carried out only when that changes
		// something, and nothing is answered
		if !READS.contains(&method) {
			let _ = run(&mut state, method, params, unknown);
		}

		return StatusCode::NO_CONTENT.into_response();
	};

	answer(id, run(&mut state, method, params, unknown))
}

/// The answer of the old protocol. A daemon from before 4.1 does not know a method by its new
/// name, and says so with a 200.
fn old_protocol(state: &TransmissionState, method: &str, request: &Map<String, Value>) -> Response {
	let mut body = Map::new();

	if method == "session-get" {
		let session: Map<String, Value> = state
			.session()
			.into_iter()
			.filter(|(key, _)| {
				matches!(
					key.as_str(),
					"version" | "rpc_version" | "rpc_version_semver"
				)
			})
			.map(|(key, value)| (key.replace('_', "-"), value))
			.collect();

		body.insert("arguments".to_owned(), Value::Object(session));
		body.insert("result".to_owned(), json!("success"));
	} else {
		body.insert("arguments".to_owned(), json!({}));
		body.insert("result".to_owned(), json!("method name not recognized"));
	}

	if let Some(tag) = request.get("tag") {
		body.insert("tag".to_owned(), tag.clone());
	}

	Json(body).into_response()
}

/// Carries out one method.
fn run(
	state: &mut TransmissionState,
	method: &str,
	params: &Map<String, Value>,
	unknown: bool,
) -> Outcome {
	let text = |name: &str| params.get(name).and_then(Value::as_str);
	let flag = |name: &str| params.get(name).and_then(Value::as_bool);

	match method {
		"session_get" => {
			let mut session = state.session();

			if let Some(wanted) = params.get("fields").and_then(Value::as_array)
				&& !wanted.is_empty()
			{
				session.retain(|key, _| wanted.iter().any(|field| field.as_str() == Some(key)));
			}

			Ok(session)
		}
		"session_stats" => Ok(session_stats(state)),
		"free_space" => {
			let Some(path) = text("path") else {
				return fail(code::INVALID_PARAMS, "directory path argument is missing");
			};

			if !path.starts_with('/') {
				return fail(code::PATH_NOT_ABSOLUTE, "directory path is not absolute");
			}

			Ok(object(json!({
				"path": path, "size_bytes": state.free_space, "total_size": state.free_space * 4,
			})))
		}
		"port_test" => {
			let protocol = text("ip_protocol").unwrap_or("ipv4");

			match state.port_is_open {
				Some(open) => Ok(object(
					json!({ "port_is_open": open, "ip_protocol": protocol }),
				)),
				None => Err((
					code::HTTP_ERROR,
					"Couldn't test port: No Response (0)".to_owned(),
					object(json!({ "ip_protocol": protocol })),
				)),
			}
		}
		"torrent_get" => torrent_get(state, params, unknown),
		"torrent_add" => torrent_add(state, params),
		"torrent_set" => torrent_set(state, params),
		"session_set" => {
			if let Some(enabled) = flag("alt_speed_enabled") {
				state.alt_speed_enabled = enabled;
			}

			if let Some(enabled) = flag("start_added_torrents") {
				state.start_added_torrents = enabled;
			}

			// The rest is accepted and ignored: nothing the tentacle reads depends on it
			Ok(Map::new())
		}
		_ => torrent_action(state, method, params),
	}
}

/// Carries out a method that acts on the torrents `ids` names.
fn torrent_action(
	state: &mut TransmissionState,
	method: &str,
	params: &Map<String, Value>,
) -> Outcome {
	let ids = params.get("ids");
	let text = |name: &str| params.get(name).and_then(Value::as_str);
	let flag = |name: &str| params.get(name).and_then(Value::as_bool);

	match method {
		"torrent_start" | "torrent_start_now" => {
			state.each(ids, |torrent| {
				if torrent.status == status::STOPPED {
					torrent.status = if torrent.done() {
						status::SEED
					} else {
						status::DOWNLOAD
					};
					torrent.is_finished = false;

					if torrent.error == error::LOCAL_ERROR {
						torrent.error = error::OK;
						torrent.error_string.clear();
					}
				}
			});
			Ok(Map::new())
		}
		"torrent_stop" => {
			state.each(ids, |torrent| {
				torrent.status = status::STOPPED;
				torrent.is_stalled = false;
				torrent.idle();
			});
			Ok(Map::new())
		}
		"torrent_verify" => {
			state.each(ids, |torrent| {
				torrent.status = status::CHECK;
				torrent.recheck_progress = 0.25;
			});
			Ok(Map::new())
		}
		"torrent_reannounce" => Ok(Map::new()),
		"torrent_remove" => {
			let data = flag("delete_local_data").unwrap_or(false);
			let gone = state.select(ids);

			state
				.torrents
				.retain(|torrent| !gone.contains(&torrent.hash_string));
			state
				.removed
				.extend(gone.into_iter().map(|hash| (hash, data)));
			let order = state.queue();
			state.renumber(&order);
			Ok(Map::new())
		}
		"torrent_set_location" => {
			let Some(location) = text("location") else {
				return fail(code::INVALID_PARAMS, "no location");
			};

			if !location.starts_with('/') {
				return fail(code::PATH_NOT_ABSOLUTE, "new location path is not absolute");
			}

			state.each(ids, |torrent| {
				location.clone_into(&mut torrent.download_dir);
			});
			Ok(Map::new())
		}
		"queue_move_top" | "queue_move_up" | "queue_move_down" | "queue_move_bottom" => {
			queue_move(state, method, ids);
			Ok(Map::new())
		}
		_ => Err((code::METHOD_NOT_FOUND, String::new(), Map::new())),
	}
}

fn object(value: Value) -> Map<String, Value> {
	match value {
		Value::Object(map) => map,
		_ => Map::new(),
	}
}

fn session_stats(state: &TransmissionState) -> Map<String, Value> {
	let running = state
		.torrents
		.iter()
		.filter(|torrent| torrent.status != status::STOPPED)
		.count();
	let totals = json!({
		"downloaded_bytes": 1_000_000_000_i64, "files_added": 10, "seconds_active": 3600,
		"session_count": 1, "uploaded_bytes": 250_000_000,
	});

	object(json!({
		"active_torrent_count": running,
		"cumulative_stats": totals,
		"current_stats": totals,
		"download_speed": state.torrents.iter().map(|torrent| torrent.rate_download).sum::<i64>(),
		"paused_torrent_count": state.torrents.len() - running,
		"torrent_count": state.torrents.len(),
		"upload_speed": state.torrents.iter().map(|torrent| torrent.rate_upload).sum::<i64>(),
	}))
}

fn torrent_get(state: &TransmissionState, params: &Map<String, Value>, unknown: bool) -> Outcome {
	let wanted: Vec<&str> = params
		.get("fields")
		.and_then(Value::as_array)
		.map_or_default(|fields| fields.iter().filter_map(Value::as_str).collect());
	let selected = state.select(params.get("ids"));
	let torrents: Vec<Value> = state
		.torrents
		.iter()
		.filter(|torrent| selected.contains(&torrent.hash_string))
		.map(|torrent| {
			let mut fields = torrent.fields(unknown);

			fields.retain(|key, _| wanted.contains(&key.as_str()));
			Value::Object(fields)
		})
		.collect();

	// A field the daemon does not know is left out, and a request that names none it knows fails
	if torrents.first().map_or(wanted.is_empty(), |first| {
		first.as_object().is_none_or(Map::is_empty)
	}) {
		return fail(code::INVALID_PARAMS, "no fields specified");
	}

	Ok(object(json!({ "torrents": torrents })))
}

/// Reads `labels` as the daemon does: each one trimmed, none empty, none with a comma.
fn labels_of(list: &[Value]) -> Result<Vec<String>, (i64, String, Map<String, Value>)> {
	let mut labels: Vec<String> = Vec::new();

	for label in list.iter().filter_map(Value::as_str) {
		let label = label.trim();

		if label.is_empty() {
			return Err((
				code::INVALID_PARAMS,
				"labels cannot be empty".to_owned(),
				Map::new(),
			));
		}

		if label.contains(',') {
			return Err((
				code::INVALID_PARAMS,
				"labels cannot contain comma (,) character".to_owned(),
				Map::new(),
			));
		}

		// A label that is there already is not added again
		if !labels.iter().any(|known| known == label) {
			labels.push(label.to_owned());
		}
	}

	Ok(labels)
}

fn torrent_set(state: &mut TransmissionState, params: &Map<String, Value>) -> Outcome {
	let ids = params.get("ids");

	if let Some(list) = params.get("labels").and_then(Value::as_array) {
		let labels = labels_of(list)?;

		state.each(ids, |torrent| torrent.labels.clone_from(&labels));
	}

	if let Some(sequential) = params.get("sequential_download").and_then(Value::as_bool) {
		state.each(ids, |torrent| torrent.sequential_download = sequential);
	}

	if let Some(position) = params.get("queue_position").and_then(Value::as_u64) {
		let mut order = state.queue();

		for hash in state.select(ids) {
			order.retain(|queued| queued != &hash);
			let at = usize::try_from(position)
				.unwrap_or(usize::MAX)
				.min(order.len());
			order.insert(at, hash);
		}

		state.renumber(&order);
	}

	// The rest is accepted and ignored: nothing the tentacle reads depends on it
	Ok(Map::new())
}

fn queue_move(state: &mut TransmissionState, method: &str, ids: Option<&Value>) {
	let mut order = state.queue();

	for hash in state.select(ids) {
		let Some(at) = order.iter().position(|queued| queued == &hash) else {
			continue;
		};
		let moved = order.remove(at);
		let to = match method {
			"queue_move_top" => 0,
			"queue_move_bottom" => order.len(),
			"queue_move_up" => at.saturating_sub(1),
			_ => (at + 1).min(order.len()),
		};

		order.insert(to, moved);
	}

	state.renumber(&order);
}

fn torrent_add(state: &mut TransmissionState, params: &Map<String, Value>) -> Outcome {
	let text = |name: &str| params.get(name).and_then(Value::as_str).unwrap_or("");
	let (filename, metainfo) = (text("filename"), text("metainfo"));

	if filename.is_empty() && metainfo.is_empty() {
		return fail(code::INVALID_PARAMS, "no filename or metainfo specified");
	}

	let download_dir = text("download_dir");

	if !download_dir.is_empty() && !download_dir.starts_with('/') {
		return fail(
			code::PATH_NOT_ABSOLUTE,
			"download directory path is not absolute",
		);
	}

	let labels = match params.get("labels").and_then(Value::as_array) {
		Some(list) => labels_of(list)?,
		None => Vec::new(),
	};
	let started = !params
		.get("paused")
		.and_then(Value::as_bool)
		.unwrap_or(!state.start_added_torrents);
	let mut torrent = if filename.is_empty() {
		let Ok(file) = BASE64.decode(metainfo) else {
			return fail(code::UNRECOGNIZED_INFO, "");
		};

		if !(file.starts_with(b"d") && file.ends_with(b"e")) {
			return fail(code::CORRUPT_TORRENT, "");
		}

		let status = if started {
			status::DOWNLOAD
		} else {
			status::STOPPED
		};

		Torrent::new(&hash_of_file(&file), "Example Upload", status).without_peers()
	} else if filename.starts_with("http://") || filename.starts_with("https://") {
		// The real daemon would fetch the address. The mock reaches nothing
		return fail(code::HTTP_ERROR, "Couldn't fetch torrent: No Response (0)");
	} else {
		// A magnet link names its torrent in `xt=urn:btih:<hash>`. Anything else would be the
		// path of a file on the daemon's disk, and the mock has none
		let hash = filename
			.strip_prefix("magnet:?")
			.into_iter()
			.flat_map(|query| query.split('&'))
			.find_map(|pair| pair.strip_prefix("xt=urn:btih:"))
			.filter(|hash| hash.len() == 40 && hash.chars().all(|c| c.is_ascii_hexdigit()));
		let Some(hash) = hash else {
			return fail(code::UNRECOGNIZED_INFO, "");
		};
		let status = if started {
			status::DOWNLOAD
		} else {
			status::STOPPED
		};

		Torrent::new(&hash.to_lowercase(), "Example Magnet", status).without_metadata()
	};

	if let Some(known) = state.torrent(&torrent.hash_string) {
		return Ok(object(json!({ "torrent_duplicate": known.named() })));
	}

	torrent.labels = labels;

	if download_dir.is_empty() {
		torrent.download_dir.clone_from(&state.download_dir);
	} else {
		download_dir.clone_into(&mut torrent.download_dir);
	}

	let hash = torrent.hash_string.clone();

	state.add(torrent);

	let added = state.torrent(&hash).map(|torrent| torrent.named());

	Ok(object(json!({ "torrent_added": added })))
}

#[cfg(test)]
mod tests {
	use super::*;

	fn body(method: &str) -> Vec<u8> {
		json!({ "jsonrpc": "2.0", "method": method, "id": 1 })
			.to_string()
			.into_bytes()
	}

	#[test]
	fn classes_a_request_by_its_method() {
		let reads = [
			"torrent_get",
			"session_get",
			"session_stats",
			"free_space",
			"port_test",
			"session-get",
		];
		let writes = [
			"torrent_start",
			"torrent_start_now",
			"torrent_stop",
			"torrent_verify",
			"torrent_remove",
			"torrent_set",
			"torrent_set_location",
			"torrent_add",
			"queue_move_top",
			"session_set",
			"a_method_from_the_future",
		];

		let read: Vec<Asked> = reads
			.iter()
			.map(|method| asked(&Method::POST, RPC_PATH, &body(method)))
			.collect();
		let written: Vec<Asked> = writes
			.iter()
			.map(|method| asked(&Method::POST, RPC_PATH, &body(method)))
			.collect();
		let unreadable = asked(&Method::POST, RPC_PATH, b"");

		assert_eq!(read, [Asked::Read; 6]);
		assert_eq!(written, [Asked::Write; 11]);
		assert_eq!(unreadable, Asked::Write);
	}

	#[test]
	fn reads_ids_as_the_daemon_does() {
		let state = TransmissionState::example("", "");
		let first = hash(1);

		let none = state.select(None);
		let by_hash = state.select(Some(&json!([first])));
		let bare = state.select(Some(&json!(first.to_uppercase())));
		let by_number = state.select(Some(&json!(2)));
		let recent = state.select(Some(&json!(["recently_active"])));
		let absent = state.select(Some(&json!([hash(999)])));
		let empty = state.select(Some(&json!([])));

		assert_eq!(none.len(), 16);
		assert_eq!(by_hash, std::slice::from_ref(&first));
		assert_eq!(bare, std::slice::from_ref(&first));
		assert_eq!(by_number, [hash(2)]);
		assert_eq!(recent.len(), 16);
		assert_eq!(absent, Vec::<String>::new());
		assert_eq!(empty, Vec::<String>::new());
	}
}
