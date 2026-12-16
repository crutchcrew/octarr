//! A mock qBittorrent: WebUI API v2 as qBittorrent 5.2 serves it.
//!
//! It follows the real app where a client can tell the difference:
//!
//! - The API key travels as `Authorization: Bearer <key>`, and a wrong one is answered 403.
//! - An endpoint the build does not have answers 404 "Endpoint does not exist", and a `GET` to an
//!   endpoint that only takes `POST` answers 405, before the action runs.
//! - `hashes=all` means every torrent, as in the real app. An adapter that let "all" through
//!   would change every torrent here too, and a test would see it.
//! - `sync/maindata` sends everything for an `rid` it does not know and only what changed for the
//!   `rid` it sent last.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::net::SocketAddr;
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard};

use axum::extract::{Form, FromRequest, Multipart, Path, Query, Request, State};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::server::{self, App, Mock, lock};

/// The actions that change something. The real app takes them over `POST` only.
const POST_ONLY: [&str; 17] = [
	"torrents/add",
	"torrents/bottomPrio",
	"torrents/createCategory",
	"torrents/decreasePrio",
	"torrents/delete",
	"torrents/filePrio",
	"torrents/increasePrio",
	"torrents/recheck",
	"torrents/setCategory",
	"torrents/setForceStart",
	"torrents/start",
	"torrents/stop",
	"torrents/toggleSequentialDownload",
	"torrents/topPrio",
	"transfer/setSpeedLimitsMode",
	"transfer/toggleSpeedLimitsMode",
	"app/setPreferences",
];

/// The actions that only read.
const READS: [&str; 11] = [
	"app/version",
	"app/webapiVersion",
	"app/preferences",
	"transfer/info",
	"transfer/speedLimitsMode",
	"torrents/info",
	"torrents/properties",
	"torrents/files",
	"torrents/trackers",
	"sync/maindata",
	"sync/torrentPeers",
];

/// One file of a torrent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct File {
	/// The path inside the torrent.
	pub name: String,
	/// The size, in bytes.
	pub size: i64,
	/// How much is done, from 0 to 1.
	pub progress: f64,
	/// qBittorrent's priority number: 0 skip, 1 normal, 6 high, 7 maximum.
	pub priority: i64,
}

/// One tracker of a torrent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tracker {
	/// The announce URL.
	pub url: String,
	/// qBittorrent's status number: 0 disabled, 1 not contacted, 2 working, 3 updating,
	/// 4 not working, 5 tracker error, 6 unreachable.
	pub status: i64,
	/// The tier.
	pub tier: i64,
	/// The tracker's last message.
	pub msg: String,
	/// Seeds the tracker reported.
	pub num_seeds: i64,
	/// Leeches the tracker reported.
	pub num_leeches: i64,
}

/// One peer of a torrent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Peer {
	/// The address.
	pub ip: String,
	/// The port.
	pub port: u16,
	/// The program the peer runs.
	pub client: String,
	/// How much the peer has, from 0 to 1.
	pub progress: f64,
	/// Download speed from the peer.
	pub dl_speed: i64,
	/// Upload speed to the peer.
	pub up_speed: i64,
	/// The connection flags.
	pub flags: String,
}

/// One torrent, with the fields `torrents/info` reports under qBittorrent's own names.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Torrent {
	/// The torrent's id: forty hex digits.
	pub hash: String,
	/// The name.
	pub name: String,
	/// qBittorrent's state name, such as `stalledUP`.
	pub state: String,
	/// How much is done, from 0 to 1.
	pub progress: f64,
	/// The size of the wanted files, in bytes.
	pub size: i64,
	/// Bytes downloaded.
	pub downloaded: i64,
	/// Bytes uploaded.
	pub uploaded: i64,
	/// Download speed.
	pub dlspeed: i64,
	/// Upload speed.
	pub upspeed: i64,
	/// Seconds left. 8640000 means unknown.
	pub eta: i64,
	/// Seeds connected.
	pub num_seeds: i64,
	/// Leeches connected.
	pub num_leechs: i64,
	/// The share ratio.
	pub ratio: f64,
	/// The category, or an empty string.
	pub category: String,
	/// Where it is saved.
	pub save_path: String,
	/// When it was added, in Unix seconds.
	pub added_on: i64,
	/// When it finished, in Unix seconds, or -1.
	pub completion_on: i64,
	/// Whether it is private. `None` while the metadata is not there.
	pub private: Option<bool>,
	/// The place in the queue, from 1, or 0 when it has none.
	pub priority: i64,
	/// Its tags, which it keeps beside its category.
	pub tags: Vec<String>,
	/// Whether it was force started.
	pub force_start: bool,
	/// Whether it downloads in order.
	pub seq_dl: bool,
	/// Its files, served by `torrents/files`.
	pub files: Vec<File>,
	/// Its trackers, served by `torrents/trackers`.
	pub trackers: Vec<Tracker>,
	/// Its peers, served by `sync/torrentPeers`.
	pub peers: Vec<Peer>,
	/// Fields laid over what `torrents/info` and `sync/maindata` write, under qBittorrent's own
	/// names: for a test of a build that writes a field another way.
	pub overrides: Map<String, Value>,
}

impl Default for Torrent {
	fn default() -> Self {
		Self::new(
			"0000000000000000000000000000000000000000",
			"Example Torrent",
			"stoppedDL",
		)
	}
}

impl Torrent {
	/// A torrent in `state`, with numbers that fit the state: a state that ends in `UP` is
	/// finished, any other is half done.
	#[must_use]
	pub fn new(hash: &str, name: &str, state: &str) -> Self {
		let done = state.ends_with("UP") || state == "uploading";
		let size = 2_000_000_000;
		let have = if done { size } else { size / 2 };
		let downloading = matches!(state, "downloading" | "forcedDL");
		let fetching = matches!(state, "metaDL" | "forcedMetaDL");

		Self {
			hash: hash.to_owned(),
			name: name.to_owned(),
			state: state.to_owned(),
			progress: if done { 1.0 } else { 0.5 },
			size,
			downloaded: have,
			uploaded: have / 4,
			dlspeed: if downloading { 1_000_000 } else { 0 },
			upspeed: if state == "uploading" { 250_000 } else { 0 },
			eta: if downloading { 1000 } else { 8_640_000 },
			num_seeds: if downloading { 5 } else { 0 },
			num_leechs: if downloading { 2 } else { 0 },
			ratio: 0.25,
			category: String::new(),
			save_path: "/example/downloads".to_owned(),
			added_on: 1_893_456_000,
			completion_on: if done { 1_893_459_600 } else { -1 },
			private: (!fetching).then_some(false),
			priority: 0,
			tags: Vec::new(),
			force_start: state.starts_with("forced"),
			seq_dl: false,
			files: if fetching {
				Vec::new()
			} else {
				vec![
					File {
						name: format!("{name}/example-part-1.bin"),
						size: size / 2,
						progress: 1.0,
						priority: 1,
					},
					File {
						name: format!("{name}/example-part-2.bin"),
						size: size / 2,
						progress: if done { 1.0 } else { 0.0 },
						priority: 6,
					},
				]
			},
			trackers: vec![Tracker {
				url: "http://tracker.example/announce".to_owned(),
				status: 2,
				tier: 0,
				msg: String::new(),
				num_seeds: 5,
				num_leeches: 2,
			}],
			peers: vec![Peer {
				ip: "192.0.2.10".to_owned(),
				port: 51413,
				client: "Example Client 1.0".to_owned(),
				progress: 1.0,
				dl_speed: 500_000,
				up_speed: 0,
				flags: "D".to_owned(),
			}],
			overrides: Map::new(),
		}
	}

	/// The same torrent in `category`.
	#[must_use]
	pub fn in_category(mut self, category: &str) -> Self {
		category.clone_into(&mut self.category);
		self
	}

	/// The torrent as `torrents/info` writes it.
	fn info(&self) -> Map<String, Value> {
		let value = json!({
			"hash": self.hash,
			"infohash_v1": self.hash,
			"infohash_v2": "",
			"name": self.name,
			"magnet_uri": format!("magnet:?xt=urn:btih:{}", self.hash),
			"has_metadata": self.private.is_some(),
			"private": self.private,
			"size": self.size,
			"total_size": self.size,
			"progress": self.progress,
			"dlspeed": self.dlspeed,
			"upspeed": self.upspeed,
			"priority": self.priority,
			"num_seeds": self.num_seeds,
			"num_complete": self.num_seeds * 3,
			"num_leechs": self.num_leechs,
			"num_incomplete": self.num_leechs * 3,
			"state": self.state,
			"eta": self.eta,
			"seq_dl": self.seq_dl,
			"f_l_piece_prio": false,
			"category": self.category,
			"tags": self.tags.join(", "),
			"super_seeding": false,
			"force_start": self.force_start,
			"save_path": self.save_path,
			"download_path": "",
			"content_path": format!("{}/{}", self.save_path, self.name),
			"root_path": format!("{}/{}", self.save_path, self.name),
			"added_on": self.added_on,
			"completion_on": self.completion_on,
			"tracker": self.trackers.first().map_or("", |tracker| tracker.url.as_str()),
			"trackers_count": self.trackers.len(),
			"dl_limit": 0,
			"up_limit": 0,
			"downloaded": self.downloaded,
			"uploaded": self.uploaded,
			"downloaded_session": 0,
			"uploaded_session": 0,
			"amount_left": self.size - self.downloaded,
			"completed": self.downloaded,
			"max_ratio": -1,
			"max_seeding_time": -1,
			"max_inactive_seeding_time": -1,
			"ratio": self.ratio,
			"ratio_limit": -2,
			"popularity": 0.0,
			"seeding_time_limit": -2,
			"inactive_seeding_time_limit": -2,
			"share_limit_action": "Default",
			"seen_complete": 1_893_456_100,
			"auto_tmm": false,
			"time_active": 3600,
			"seeding_time": 0,
			"last_activity": 1_893_459_000,
			"availability": 1.0,
			"reannounce": 900,
			"comment": "",
		});

		let mut fields = match value {
			Value::Object(fields) => fields,
			_ => Map::new(),
		};

		fields.extend(self.overrides.clone());

		fields
	}

	fn finished(&self) -> bool {
		self.progress >= 1.0
	}

	/// Puts the torrent in the state `up` when it is finished, and in `down` when it is not.
	fn enter(&mut self, up: &str, down: &str) {
		let name = if self.finished() { up } else { down };

		name.clone_into(&mut self.state);
	}

	/// The torrent as `torrents/properties` writes it.
	fn properties(&self) -> Response {
		Json(json!({
			"hash": self.hash,
			"name": self.name,
			"save_path": self.save_path,
			"total_size": self.size,
			"is_private": self.private.unwrap_or(false),
			"private": self.private,
			"addition_date": self.added_on,
			"completion_date": self.completion_on,
		}))
		.into_response()
	}

	/// The torrent's files as `torrents/files` writes them.
	fn file_list(&self) -> Response {
		let files: Vec<Value> = (0_u32..)
			.zip(&self.files)
			.map(|(index, file)| {
				json!({
					"index": index,
					"name": file.name,
					"size": file.size,
					"progress": file.progress,
					"priority": file.priority,
					"availability": 1.0,
					"piece_range": [0, 100],
					"is_seed": self.finished(),
				})
			})
			.collect();

		Json(files).into_response()
	}

	/// The torrent's trackers as `torrents/trackers` writes them: DHT, PeX and LSD first, as
	/// trackers of tier -1, then its own.
	fn tracker_list(&self) -> Response {
		let sticky = ["** [DHT] **", "** [PeX] **", "** [LSD] **"].map(|name| {
			json!({
				"url": name, "tier": -1, "status": if self.private == Some(true) { 0 } else { 2 },
				"msg": "", "num_peers": 0, "num_seeds": 0, "num_leeches": 0, "num_downloaded": 0,
				"updating": false, "next_announce": 0, "min_announce": 0, "endpoints": [],
			})
		});
		let own = self.trackers.iter().map(|tracker| {
			json!({
				"url": tracker.url, "tier": tracker.tier, "status": tracker.status,
				"msg": tracker.msg, "num_peers": tracker.num_seeds + tracker.num_leeches,
				"num_seeds": tracker.num_seeds, "num_leeches": tracker.num_leeches,
				"num_downloaded": 10, "updating": false, "next_announce": 1_893_460_000,
				"min_announce": 1_893_459_500, "endpoints": [],
			})
		});

		Json(sticky.into_iter().chain(own).collect::<Vec<Value>>()).into_response()
	}

	/// The torrent's peers as `sync/torrentPeers` writes them, by `address:port`.
	fn peer_list(&self) -> Response {
		let peers: Map<String, Value> = self
			.peers
			.iter()
			.map(|peer| {
				let entry = json!({
					"ip": peer.ip, "port": peer.port, "client": peer.client,
					"peer_id_client": "-EX0100-", "progress": peer.progress,
					"dl_speed": peer.dl_speed, "up_speed": peer.up_speed, "downloaded": 1000,
					"uploaded": 0, "connection": "BT", "flags": peer.flags, "flags_desc": "",
					"relevance": 1.0, "files": "", "host_name": "", "country_code": "",
					"country": "",
				});

				(format!("{}:{}", peer.ip, peer.port), entry)
			})
			.collect();

		Json(json!({ "rid": 1, "full_update": true, "show_flags": false, "peers": peers }))
			.into_response()
	}
}

/// What `sync/maindata` sent last, to tell what changed since.
#[derive(Debug, Clone, Default)]
struct Sync {
	rid: i64,
	torrents: BTreeMap<String, Map<String, Value>>,
	server_state: Map<String, Value>,
}

/// What the mock serves.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct QBittorrentState {
	/// The API key a request must carry as a bearer token.
	pub api_key: String,
	/// What `app/version` reports.
	pub version: String,
	/// What `app/webapiVersion` reports.
	pub webapi_version: String,
	/// The torrents.
	pub torrents: Vec<Torrent>,
	/// The categories that exist.
	pub categories: Vec<String>,
	/// Whether torrent queueing is switched on.
	pub queueing: bool,
	/// Whether the alternative speed limits are switched on.
	pub alt_speeds: bool,
	/// The global download limit, in bytes per second. 0 is none.
	pub dl_limit: i64,
	/// The global upload limit, in bytes per second. 0 is none.
	pub up_limit: i64,
	/// The alternative download limit.
	pub alt_dl_limit: i64,
	/// The alternative upload limit.
	pub alt_up_limit: i64,
	/// Free space on the default save path, in bytes.
	pub free_space: i64,
	/// The port for incoming connections.
	pub listen_port: u16,
	/// The network interface the client is bound to, or an empty string for any.
	pub interface: String,
	/// `connected`, `firewalled` or `disconnected`.
	pub connection_status: String,
	/// How many downloads run at once.
	pub max_active_downloads: i64,
	/// Whether slow torrents count against the active limit.
	pub dont_count_slow_torrents: bool,
	/// File-name patterns never downloaded, one per line.
	pub excluded_file_names: String,
	/// Every interface value `app/setPreferences` was sent, in order, whatever it was: what a
	/// test reads to show that nothing but the tunnel was ever asked for.
	#[serde(skip)]
	pub interface_writes: Vec<String>,
	/// Endpoints this build does not have, such as `torrents/topPrio`.
	pub missing_endpoints: Vec<String>,
	/// The torrents that were deleted: the hash, and whether the files went too.
	#[serde(skip)]
	pub removed: Vec<(String, bool)>,
	#[serde(skip)]
	sync: Sync,
}

impl Default for QBittorrentState {
	fn default() -> Self {
		Self::new("")
	}
}

impl QBittorrentState {
	/// An empty qBittorrent 5.2 that takes `api_key`, with queueing on.
	#[must_use]
	pub fn new(api_key: &str) -> Self {
		Self {
			api_key: api_key.to_owned(),
			version: "v5.2.4".to_owned(),
			webapi_version: "2.15.1".to_owned(),
			torrents: Vec::new(),
			categories: vec!["example".to_owned()],
			queueing: true,
			alt_speeds: false,
			dl_limit: 0,
			up_limit: 1_000_000,
			alt_dl_limit: 500_000,
			alt_up_limit: 100_000,
			free_space: 50_000_000_000,
			listen_port: 51413,
			interface: "tun0".to_owned(),
			connection_status: "connected".to_owned(),
			max_active_downloads: 3,
			dont_count_slow_torrents: false,
			excluded_file_names: String::new(),
			interface_writes: Vec::new(),
			missing_endpoints: Vec::new(),
			removed: Vec::new(),
			sync: Sync::default(),
		}
	}

	/// A client with one torrent in each state qBittorrent 5.2 reports.
	#[must_use]
	pub fn example(api_key: &str) -> Self {
		let mut state = Self::new(api_key);
		let states = [
			"downloading",
			"stalledDL",
			"metaDL",
			"forcedMetaDL",
			"forcedDL",
			"queuedDL",
			"stoppedDL",
			"checkingDL",
			"uploading",
			"stalledUP",
			"forcedUP",
			"queuedUP",
			"stoppedUP",
			"checkingUP",
			"checkingResumeData",
			"moving",
			"error",
			"missingFiles",
		];

		for (number, name) in (1_u32..).zip(states) {
			state.add(Torrent::new(
				&hash(number),
				&format!("Example Torrent {number}"),
				name,
			));
		}

		state
	}

	/// Adds `torrent` at the end of the queue.
	pub fn add(&mut self, mut torrent: Torrent) {
		if self.queueing && !torrent.finished() {
			let last = self
				.torrents
				.iter()
				.map(|other| other.priority)
				.max()
				.unwrap_or(0);
			torrent.priority = last + 1;
		}

		self.torrents.push(torrent);
	}

	/// The torrent with `hash`.
	pub fn torrent(&mut self, hash: &str) -> Option<&mut Torrent> {
		self.torrents
			.iter_mut()
			.find(|torrent| torrent.hash.eq_ignore_ascii_case(hash))
	}

	fn has(&self, endpoint: &str) -> bool {
		(POST_ONLY.contains(&endpoint) || READS.contains(&endpoint))
			&& !self
				.missing_endpoints
				.iter()
				.any(|missing| missing == endpoint)
	}

	fn server_state(&self) -> Map<String, Value> {
		let (dl_limit, up_limit) = if self.alt_speeds {
			(self.alt_dl_limit, self.alt_up_limit)
		} else {
			(self.dl_limit, self.up_limit)
		};
		let value = json!({
			"connection_status": self.connection_status,
			"dht_nodes": 100,
			"dl_info_data": 1_000_000_000_i64,
			"dl_info_speed": self.torrents.iter().map(|torrent| torrent.dlspeed).sum::<i64>(),
			"dl_rate_limit": dl_limit,
			"up_info_data": 250_000_000,
			"up_info_speed": self.torrents.iter().map(|torrent| torrent.upspeed).sum::<i64>(),
			"up_rate_limit": up_limit,
			"last_external_address_v4": "192.0.2.1",
			"last_external_address_v6": "",
			"free_space_on_disk": self.free_space,
			"queueing": self.queueing,
			"use_alt_speed_limits": self.alt_speeds,
			"refresh_interval": 1500,
		});

		match value {
			Value::Object(map) => map,
			_ => Map::new(),
		}
	}

	/// Gives every unfinished torrent a place in the queue from 1, in the order they have now.
	fn renumber(&mut self, order: &[String]) {
		for torrent in &mut self.torrents {
			torrent.priority = order
				.iter()
				.position(|hash| hash == &torrent.hash)
				.and_then(|at| i64::try_from(at + 1).ok())
				.unwrap_or(0);
		}
	}

	/// The hashes of the queued torrents, first in the queue first.
	fn queue(&self) -> Vec<String> {
		let mut queued: Vec<&Torrent> = self
			.torrents
			.iter()
			.filter(|torrent| torrent.priority > 0)
			.collect();
		queued.sort_by_key(|torrent| torrent.priority);

		queued
			.into_iter()
			.map(|torrent| torrent.hash.clone())
			.collect()
	}
}

/// An invented torrent id: `number` as forty hex digits.
#[must_use]
pub fn hash(number: u32) -> String {
	format!("{number:040x}")
}

/// The id the mock gives a torrent file it is sent: its v1 info-hash, as a client names it, when
/// the file holds an `info` dictionary, and otherwise forty hex digits from the file's bytes, only
/// the same for the same file.
#[must_use]
pub fn hash_of_file(bytes: &[u8]) -> String {
	if let Some(info_hash) = crate::metainfo::info_hash(bytes) {
		return info_hash;
	}

	// FNV-1a, repeated to fill forty digits
	let mut digest = 0xcbf2_9ce4_8422_2325_u64;

	for byte in bytes {
		digest ^= u64::from(*byte);
		digest = digest.wrapping_mul(0x0100_0000_01b3);
	}

	format!("{digest:016x}{digest:016x}{:08x}", digest & 0xffff_ffff)
}

/// A running mock qBittorrent. It is a [`Mock`], plus a way to change what it serves.
#[derive(Debug)]
pub struct MockQBittorrent {
	mock: Mock,
	state: Arc<Mutex<QBittorrentState>>,
}

impl MockQBittorrent {
	/// The state the mock serves, to read or change while it runs.
	pub fn state(&self) -> MutexGuard<'_, QBittorrentState> {
		lock(&self.state)
	}
}

impl Deref for MockQBittorrent {
	type Target = Mock;

	fn deref(&self) -> &Mock {
		&self.mock
	}
}

/// Starts a mock qBittorrent on a free loopback port.
pub async fn start(state: QBittorrentState) -> io::Result<MockQBittorrent> {
	start_on(SocketAddr::from(([127, 0, 0, 1], 0)), state).await
}

/// Starts a mock qBittorrent on `listen`.
pub async fn start_on(listen: SocketAddr, state: QBittorrentState) -> io::Result<MockQBittorrent> {
	let bearer = format!("Bearer {}", state.api_key);
	let state = Arc::new(Mutex::new(state));
	let routes = Router::new()
		.route("/api/v2/{scope}/{action}", any(dispatch))
		.fallback(|| async { text(StatusCode::NOT_FOUND, "Not Found") })
		.with_state(Arc::clone(&state));
	let app = App {
		authorized: Box::new(move |headers| {
			headers
				.get(AUTHORIZATION)
				.is_some_and(|value| value.as_bytes() == bearer.as_bytes())
		}),
		refusal: || text(StatusCode::FORBIDDEN, "Forbidden"),
		enum_keys: &["state", "connection_status"],
	};

	Ok(MockQBittorrent {
		mock: server::start(listen, routes, app).await?,
		state,
	})
}

fn text(status: StatusCode, body: &str) -> Response {
	(status, body.to_owned()).into_response()
}

/// The parameters of a request and the files it uploads.
#[derive(Default)]
struct Input {
	params: HashMap<String, String>,
	files: Vec<Vec<u8>>,
}

impl Input {
	fn get(&self, name: &str) -> &str {
		self.params.get(name).map_or("", String::as_str)
	}

	fn flag(&self, name: &str) -> bool {
		self.get(name) == "true"
	}

	/// The ids in `hashes`. `all` is every torrent, as the real app reads it.
	fn hashes(&self, state: &QBittorrentState) -> Vec<String> {
		match self.get("hashes") {
			"all" => state
				.torrents
				.iter()
				.map(|torrent| torrent.hash.clone())
				.collect(),
			hashes => hashes.split('|').map(str::to_lowercase).collect(),
		}
	}

	async fn read(method: &Method, request: Request) -> Result<Self, Response> {
		let bad = |_| text(StatusCode::BAD_REQUEST, "Bad Request");

		if method == Method::GET {
			let Query(params) =
				Query::<HashMap<String, String>>::try_from_uri(request.uri()).map_err(bad)?;
			return Ok(Self {
				params,
				files: Vec::new(),
			});
		}

		let multipart = request
			.headers()
			.get(CONTENT_TYPE)
			.and_then(|value| value.to_str().ok())
			.is_some_and(|value| value.starts_with("multipart/form-data"));

		if !multipart {
			let Form(params) = Form::<HashMap<String, String>>::from_request(request, &())
				.await
				.map_err(|_| text(StatusCode::BAD_REQUEST, "Bad Request"))?;
			return Ok(Self {
				params,
				files: Vec::new(),
			});
		}

		let mut input = Self::default();
		let mut parts = Multipart::from_request(request, &())
			.await
			.map_err(|_| text(StatusCode::BAD_REQUEST, "Bad Request"))?;

		while let Ok(Some(part)) = parts.next_field().await {
			let name = part.name().unwrap_or_default().to_owned();
			let is_file = part.file_name().is_some();
			let Ok(bytes) = part.bytes().await else {
				return Err(text(StatusCode::BAD_REQUEST, "Bad Request"));
			};

			if is_file {
				input.files.push(bytes.to_vec());
			} else {
				input
					.params
					.insert(name, String::from_utf8_lossy(&bytes).into_owned());
			}
		}

		Ok(input)
	}
}

type Shared = State<Arc<Mutex<QBittorrentState>>>;

/// Every API route, in the order the real app decides: does the endpoint exist, is the method
/// allowed, then the action.
async fn dispatch(
	State(state): Shared,
	Path((scope, action)): Path<(String, String)>,
	method: Method,
	request: Request,
) -> Response {
	let endpoint = format!("{scope}/{action}");

	if !lock(&state).has(&endpoint) {
		return text(StatusCode::NOT_FOUND, "Endpoint does not exist");
	}

	let post_only = POST_ONLY.contains(&endpoint.as_str());

	if method != Method::POST && (post_only || method != Method::GET) {
		return text(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed");
	}

	let input = match Input::read(&method, request).await {
		Ok(input) => input,
		Err(response) => return response,
	};
	let mut state = lock(&state);

	if post_only {
		write(&mut state, &endpoint, &input)
	} else {
		read(&mut state, &endpoint, &input)
	}
}

fn missing(names: &[&str], input: &Input) -> Option<Response> {
	let absent: Vec<&str> = names
		.iter()
		.copied()
		.filter(|name| !input.params.contains_key(*name))
		.collect();

	(!absent.is_empty()).then(|| {
		text(
			StatusCode::BAD_REQUEST,
			&format!("Missing required parameters: {}", absent.join(", ")),
		)
	})
}

fn read(state: &mut QBittorrentState, endpoint: &str, input: &Input) -> Response {
	let one = |state: &mut QBittorrentState| state.torrent(input.get("hash")).cloned();
	let not_found = || text(StatusCode::NOT_FOUND, "Not Found");

	match endpoint {
		"app/version" => text(StatusCode::OK, &state.version),
		"app/webapiVersion" => text(StatusCode::OK, &state.webapi_version),
		"app/preferences" => Json(json!({
			"listen_port": state.listen_port,
			"current_network_interface": state.interface,
			"current_interface_name": state.interface,
			"current_interface_address": "",
			"queueing_enabled": state.queueing,
			"dl_limit": state.dl_limit,
			"up_limit": state.up_limit,
			"alt_dl_limit": state.alt_dl_limit,
			"alt_up_limit": state.alt_up_limit,
			"save_path": "/example/downloads",
			"max_active_downloads": state.max_active_downloads,
			"dont_count_slow_torrents": state.dont_count_slow_torrents,
			"excluded_file_names_enabled": !state.excluded_file_names.is_empty(),
			"excluded_file_names": state.excluded_file_names,
			"web_ui_port": 8080,
			"web_ui_username": "admin",
			"web_ui_password": "",
		}))
		.into_response(),
		"transfer/info" => {
			let mut info = state.server_state();
			info.retain(|key, _| {
				!matches!(
					key.as_str(),
					"free_space_on_disk" | "queueing" | "use_alt_speed_limits" | "refresh_interval"
				)
			});
			Json(info).into_response()
		}
		"transfer/speedLimitsMode" => {
			text(StatusCode::OK, if state.alt_speeds { "1" } else { "0" })
		}
		"torrents/info" => {
			let wanted: Vec<String> = input
				.get("hashes")
				.split('|')
				.filter(|hash| !hash.is_empty())
				.map(str::to_lowercase)
				.collect();
			let list: Vec<Value> = state
				.torrents
				.iter()
				.filter(|torrent| wanted.is_empty() || wanted.contains(&torrent.hash))
				.map(|torrent| Value::Object(torrent.info()))
				.collect();
			Json(list).into_response()
		}
		"torrents/properties" => one(state).map_or_else(not_found, |torrent| torrent.properties()),
		"torrents/files" => one(state).map_or_else(not_found, |torrent| torrent.file_list()),
		"torrents/trackers" => one(state).map_or_else(not_found, |torrent| torrent.tracker_list()),
		"sync/torrentPeers" => one(state).map_or_else(not_found, |torrent| torrent.peer_list()),
		"sync/maindata" => maindata(state, input.get("rid").parse().unwrap_or(0)),
		_ => text(StatusCode::NOT_FOUND, "Endpoint does not exist"),
	}
}

/// `sync/maindata`: everything for an `rid` that is not the one sent last, otherwise what changed.
fn maindata(state: &mut QBittorrentState, rid: i64) -> Response {
	let full = !(rid > 0 && rid == state.sync.rid);
	let next = (state.sync.rid % 1_000_000) + 1;
	let now: BTreeMap<String, Map<String, Value>> = state
		.torrents
		.iter()
		.map(|torrent| {
			let mut info = torrent.info();
			// The real app leaves the id out of each entry: it is the entry's key
			info.remove("hash");
			(torrent.hash.clone(), info)
		})
		.collect();
	let server_state = state.server_state();
	let mut body = Map::new();

	body.insert("rid".to_owned(), json!(next));

	if full {
		body.insert("full_update".to_owned(), json!(true));
		body.insert("torrents".to_owned(), json!(now));
		body.insert(
			"server_state".to_owned(),
			Value::Object(server_state.clone()),
		);
		let categories: Map<String, Value> = state
			.categories
			.iter()
			.map(|name| (name.clone(), json!({ "name": name, "savePath": "" })))
			.collect();
		body.insert("categories".to_owned(), Value::Object(categories));
		body.insert("tags".to_owned(), json!([]));
		body.insert("trackers".to_owned(), json!({}));
	} else {
		let changed = |old: Option<&Map<String, Value>>, new: &Map<String, Value>| {
			new.iter()
				.filter(|(key, value)| old.and_then(|old| old.get(*key)) != Some(value))
				.map(|(key, value)| (key.clone(), value.clone()))
				.collect::<Map<String, Value>>()
		};
		let torrents: Map<String, Value> = now
			.iter()
			.map(|(hash, info)| (hash.clone(), changed(state.sync.torrents.get(hash), info)))
			.filter(|(_, fields)| !fields.is_empty())
			.map(|(hash, fields)| (hash, Value::Object(fields)))
			.collect();
		let removed: Vec<&String> = state
			.sync
			.torrents
			.keys()
			.filter(|hash| !now.contains_key(*hash))
			.collect();
		let server = changed(Some(&state.sync.server_state), &server_state);

		if !torrents.is_empty() {
			body.insert("torrents".to_owned(), Value::Object(torrents));
		}

		if !removed.is_empty() {
			body.insert("torrents_removed".to_owned(), json!(removed));
		}

		if !server.is_empty() {
			body.insert("server_state".to_owned(), Value::Object(server));
		}
	}

	state.sync = Sync {
		rid: next,
		torrents: now,
		server_state,
	};

	Json(body).into_response()
}

fn write(state: &mut QBittorrentState, endpoint: &str, input: &Input) -> Response {
	let needs: &[&str] = match endpoint {
		"torrents/add" | "transfer/toggleSpeedLimitsMode" | "app/setPreferences" => &[],
		"torrents/delete" => &["hashes", "deleteFiles"],
		"torrents/setForceStart" => &["hashes", "value"],
		"torrents/setCategory" => &["hashes", "category"],
		"torrents/createCategory" => &["category"],
		"torrents/filePrio" => &["hash", "id", "priority"],
		"transfer/setSpeedLimitsMode" => &["mode"],
		_ => &["hashes"],
	};

	if let Some(response) = missing(needs, input) {
		return response;
	}

	let hashes = input.hashes(state);
	let ok = || text(StatusCode::OK, "");

	match endpoint {
		"torrents/stop" => each(state, &hashes, |torrent| {
			torrent.enter("stoppedUP", "stoppedDL");
			torrent.force_start = false;
			torrent.dlspeed = 0;
			torrent.upspeed = 0;
		}),
		"torrents/start" => each(state, &hashes, |torrent| {
			torrent.enter("stalledUP", "stalledDL");
			torrent.force_start = false;
		}),
		"torrents/setForceStart" => {
			let forced = input.flag("value");
			each(state, &hashes, |torrent| {
				torrent.force_start = forced;

				if forced {
					torrent.enter("forcedUP", "forcedDL");
				} else {
					torrent.enter("stalledUP", "stalledDL");
				}
			})
		}
		"torrents/recheck" => each(state, &hashes, |torrent| {
			torrent.enter("checkingUP", "checkingDL");
		}),
		"torrents/toggleSequentialDownload" => {
			each(state, &hashes, |torrent| torrent.seq_dl = !torrent.seq_dl)
		}
		"torrents/delete" => {
			let files = input.flag("deleteFiles");
			let known: Vec<String> = hashes
				.into_iter()
				.filter(|hash| state.torrent(hash).is_some())
				.collect();

			state
				.torrents
				.retain(|torrent| !known.contains(&torrent.hash));
			state
				.removed
				.extend(known.into_iter().map(|hash| (hash, files)));
			let order = state.queue();
			state.renumber(&order);
			ok()
		}
		"torrents/setCategory" => {
			let category = input.get("category");

			if !category.is_empty() && !state.categories.iter().any(|known| known == category) {
				return text(StatusCode::CONFLICT, "Incorrect category name");
			}

			each(state, &hashes, |torrent| {
				category.clone_into(&mut torrent.category);
			})
		}
		"torrents/createCategory" => {
			state.categories.push(input.get("category").to_owned());
			ok()
		}
		"torrents/topPrio"
		| "torrents/bottomPrio"
		| "torrents/increasePrio"
		| "torrents/decreasePrio" => reorder(state, endpoint, &hashes),
		"torrents/add" => add(state, input),
		"transfer/toggleSpeedLimitsMode" => {
			state.alt_speeds = !state.alt_speeds;
			ok()
		}
		"transfer/setSpeedLimitsMode" => {
			state.alt_speeds = input.get("mode") != "0";
			ok()
		}
		"app/setPreferences" => set_preferences(state, input.get("json")),
		// Accepted and ignored: nothing the tentacles read depends on them
		_ => ok(),
	}
}

/// Applies what `app/setPreferences` was sent, as the real app does: the keys it knows, each of
/// the type it expects, and nothing else. A body that is not a JSON object is refused.
fn set_preferences(state: &mut QBittorrentState, json: &str) -> Response {
	let Ok(Value::Object(changes)) = serde_json::from_str::<Value>(json) else {
		return text(StatusCode::BAD_REQUEST, "Bad Request");
	};

	for (key, value) in &changes {
		match (key.as_str(), value) {
			("current_network_interface", Value::String(name)) => {
				state.interface_writes.push(name.clone());
				state.interface.clone_from(name);
			}
			("listen_port", value) => {
				if let Some(port) = value.as_u64().and_then(|port| u16::try_from(port).ok()) {
					state.listen_port = port;
				}
			}
			("max_active_downloads", value) => {
				if let Some(limit) = value.as_i64() {
					state.max_active_downloads = limit;
				}
			}
			("dont_count_slow_torrents", Value::Bool(dont)) => {
				state.dont_count_slow_torrents = *dont;
			}
			("excluded_file_names", Value::String(patterns)) => {
				state.excluded_file_names.clone_from(patterns);
			}
			("dl_limit", value) => state.dl_limit = value.as_i64().unwrap_or(state.dl_limit),
			("up_limit", value) => state.up_limit = value.as_i64().unwrap_or(state.up_limit),
			_ => {}
		}
	}

	text(StatusCode::OK, "")
}

fn each(
	state: &mut QBittorrentState,
	hashes: &[String],
	change: impl Fn(&mut Torrent),
) -> Response {
	for hash in hashes {
		// An id the client does not have is skipped without an error, as in the real app
		if let Some(torrent) = state.torrent(hash) {
			change(torrent);
		}
	}

	text(StatusCode::OK, "")
}

fn reorder(state: &mut QBittorrentState, endpoint: &str, hashes: &[String]) -> Response {
	if !state.queueing {
		return text(StatusCode::CONFLICT, "Torrent queueing must be enabled");
	}

	let mut order = state.queue();

	for hash in hashes {
		let Some(at) = order.iter().position(|queued| queued == hash) else {
			continue;
		};
		let moved = order.remove(at);
		let to = match endpoint {
			"torrents/topPrio" => 0,
			"torrents/bottomPrio" => order.len(),
			"torrents/increasePrio" => at.saturating_sub(1),
			_ => (at + 1).min(order.len()),
		};

		order.insert(to, moved);
	}

	state.renumber(&order);

	text(StatusCode::OK, "")
}

fn add(state: &mut QBittorrentState, input: &Input) -> Response {
	let stopped = input.flag("stopped");
	let category = input.get("category").to_owned();
	let save_path = input.get("savepath").to_owned();
	let mut added = Vec::new();
	let mut failed = 0;
	let mut new: Vec<Torrent> = Vec::new();

	for url in input.get("urls").lines().filter(|line| !line.is_empty()) {
		// A magnet link names its torrent in `xt=urn:btih:<id>`
		let id = url
			.split(['?', '&'])
			.find_map(|pair| pair.strip_prefix("xt=urn:btih:"))
			.filter(|id| id.len() == 40 && id.chars().all(|c| c.is_ascii_hexdigit()));

		match id {
			Some(id) => {
				let state_name = if stopped { "stoppedDL" } else { "metaDL" };
				new.push(Torrent::new(
					&id.to_lowercase(),
					"Example Magnet",
					state_name,
				));
			}
			None => failed += 1,
		}
	}

	for file in &input.files {
		if !file.starts_with(b"d") {
			return text(
				StatusCode::UNSUPPORTED_MEDIA_TYPE,
				"Error: file is not a valid torrent file.",
			);
		}

		let state_name = if stopped { "stoppedDL" } else { "downloading" };
		new.push(Torrent::new(
			&hash_of_file(file),
			"Example Upload",
			state_name,
		));
	}

	for mut torrent in new {
		if state.torrent(&torrent.hash).is_some() {
			failed += 1;
			continue;
		}

		torrent.category.clone_from(&category);

		if !save_path.is_empty() {
			torrent.save_path.clone_from(&save_path);
		}

		added.push(torrent.hash.clone());
		state.add(torrent);
	}

	if added.is_empty() {
		return text(StatusCode::CONFLICT, "Conflict");
	}

	Json(json!({
		"success_count": added.len(),
		"failure_count": failed,
		"pending_count": 0,
		"added_torrent_ids": added,
	}))
	.into_response()
}
