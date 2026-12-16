//! The qBittorrent tentacle: the WebUI API v2 of qBittorrent 5.2, behind the download-client
//! trait.
//!
//! Every endpoint, parameter and state name here was checked against the source of qBittorrent
//! 5.2.4 (WebUI API 2.15.1):
//!
//! - The credential is an API key, sent as `Authorization: Bearer <key>`. There is no login and
//!   no cookie.
//! - The transfers come from `sync/maindata`: everything once, then only what changed since the
//!   `rid` of the last answer.
//! - A stopped torrent is `stoppedDL` or `stoppedUP`, and the actions are `torrents/stop` and
//!   `torrents/start`. There is no `paused*` state and no `pause` action.
//! - `hashes=all` means every torrent in the API. The adapter sends an id only when it is a
//!   hash, so no action can reach more than its one transfer.
//! - What the client can do is probed from the client: an endpoint that is missing in a build
//!   shows as a capability the client does not have.

mod prefs;
#[cfg(test)]
mod tests;
mod wire;

pub use prefs::{PreferenceChange, PreferencesRead, TUNNEL_INTERFACE, tunnel_only};

use std::sync::Arc;
use std::time::Duration;

use octarr_core::actions::WritePermit;
use tokio::sync::Mutex;

use crate::cache::Cache;
use crate::contract::{Contract, Drift, VersionRange};
use crate::download::{
	AddOptions, Added, CLIENT, Capabilities, ClientStatus, DownloadClient, QueueMove, Tracker,
	Transfer, TransferDetail, TransferId, operation, parse_magnet, spend, torrent_file_target,
};
use crate::health::{Base, Health, Kind, Tentacle, TentacleId};
use crate::http::{
	Client, Connector, Credential, Error, Method, Request, Secret, Settings, StatusCode,
};
use crate::{BoxFuture, Instant};

use wire::{
	AddResult, FileEntry, ListedTorrent, Maindata, Mirror, PeerList, Preferences, ServerState,
	TrackerEntry,
};

/// The versions of qBittorrent this adapter was written for.
const VERSIONS: VersionRange = VersionRange {
	min: &[5, 2],
	below: &[6],
};

/// The versions of the WebUI API that take an API key as a bearer token and speak API v2.
const API_VERSIONS: VersionRange = VersionRange {
	min: &[2, 14, 1],
	below: &[3],
};

/// How long the adapter keeps what it read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
	/// How long the transfers and the speeds stay fresh.
	pub transfers_ttl: Duration,
	/// How long the client's version, its preferences and its probed endpoints stay fresh. They
	/// change when the client is upgraded or reconfigured.
	pub client_ttl: Duration,
}

impl Default for Options {
	fn default() -> Self {
		Self {
			transfers_ttl: Duration::from_secs(2),
			client_ttl: Duration::from_secs(300),
		}
	}
}

/// What one look at `sync/maindata` gave.
#[derive(Debug, Clone, PartialEq)]
struct Snapshot {
	transfers: Vec<Transfer>,
	server: ServerState,
}

/// One qBittorrent.
#[derive(Debug)]
pub struct QBittorrent {
	base: Base,
	snapshot: Cache<(), Arc<Snapshot>>,
	preferences: Cache<(), Preferences>,
	version: Cache<(), String>,
	endpoints: Cache<(), Capabilities>,
}

impl QBittorrent {
	/// The connection settings of a qBittorrent at `base_url` that takes `api_key`.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] when `base_url` is not a plain HTTP or HTTPS address.
	pub fn settings(base_url: &str, api_key: Secret) -> Result<Settings, Error> {
		Settings::new(base_url, Credential::Bearer(api_key))
	}

	/// The tentacle for the qBittorrent the configuration calls `instance`.
	#[must_use]
	pub fn new(
		connector: &Connector,
		instance: &str,
		settings: Settings,
		options: Options,
	) -> Self {
		let base = Base::new(
			connector,
			TentacleId::new(Kind::QBittorrent, instance),
			settings,
		);
		let client = base.client();

		Self {
			snapshot: snapshots(client, options.transfers_ttl),
			preferences: cached(client, options.client_ttl, |client, deadline| async move {
				client
					.json(Request::get("/api/v2/app/preferences"), deadline)
					.await
			}),
			version: cached(client, options.client_ttl, |client, deadline| async move {
				version(&client, deadline).await
			}),
			endpoints: cached(client, options.client_ttl, |client, deadline| async move {
				probe(&client, deadline).await
			}),
			base,
		}
	}

	async fn capabilities_now(&self, deadline: Instant) -> Result<Capabilities, Error> {
		let mut capabilities = self.endpoints.get(&(), deadline).await?;

		// The queue endpoints answer 409 while queueing is switched off in the client
		if capabilities.reorder {
			capabilities.reorder = self.preferences.get(&(), deadline).await?.queueing_enabled;
		}

		Ok(capabilities)
	}

	/// Fails with [`Error::Unsupported`], before anything is sent, unless the client `can`.
	async fn require(
		&self,
		can: fn(&Capabilities) -> bool,
		what: &'static str,
		deadline: Instant,
	) -> Result<(), Error> {
		if can(&self.capabilities_now(deadline).await?) {
			Ok(())
		} else {
			Err(Error::Unsupported(what))
		}
	}

	/// Sends one action for the one transfer `id`.
	async fn act(
		&self,
		permit: &WritePermit,
		operation: &'static str,
		action: &'static str,
		id: &TransferId,
		fields: &[(&str, &str)],
		deadline: Instant,
	) -> Result<(), Error> {
		let spend = spend(permit, operation, self.base.client().id(), &id.target())?;
		let mut request = Request::write(spend, Method::POST, format!("/api/v2/torrents/{action}"))
			.form("hashes", hash_of(id)?);

		for (name, value) in fields {
			request = request.form(name, value);
		}

		let _expire = Expire(&self.snapshot);

		self.base.client().send(request, deadline).await.map(drop)
	}

	/// Sends one `torrents/add` and reads the new transfer's id from the answer.
	async fn add(
		&self,
		mut request: Request,
		options: &AddOptions,
		deadline: Instant,
	) -> Result<Option<TransferId>, Error> {
		if let Some(category) = &options.category {
			request = request.form("category", category);
		}

		if let Some(save_path) = &options.save_path {
			request = request.form("savepath", save_path);
		}

		if let Some(paused) = options.paused {
			request = request.form("stopped", paused);
		}

		let _expire = Expire(&self.snapshot);
		let response = self.base.client().send(request, deadline).await?;
		let added: AddResult = serde_json::from_slice(&response.body).unwrap_or_default();

		Ok(added
			.added_torrent_ids
			.into_iter()
			.next()
			.map(TransferId::new))
	}
}

/// The client's own settings: read fresh, and changed only with a permit for this client.
impl QBittorrent {
	/// The preferences as the client holds them now, never from the cache: a reconciler that
	/// compares them with what is declared must not judge an old copy.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn preferences_now(&self, deadline: Instant) -> Result<PreferencesRead, Error> {
		self.preferences.invalidate(&());
		let raw: serde_json::Map<String, serde_json::Value> = self
			.base
			.client()
			.json(Request::get("/api/v2/app/preferences"), deadline)
			.await?;

		Ok(PreferencesRead::from_raw(raw))
	}

	/// Changes the preferences `change` names, with a permit for `set_preferences` at this
	/// client. The only interface it can bind the session to is [`TUNNEL_INTERFACE`].
	///
	/// # Errors
	///
	/// [`Error::Invalid`] for a permit that does not cover it, an empty change, or a body that
	/// would bind anything but the tunnel, before anything is sent; any [`Error`] of the request.
	pub async fn set_preferences(
		&self,
		permit: &WritePermit,
		change: &PreferenceChange,
		deadline: Instant,
	) -> Result<(), Error> {
		self.send_preferences(permit, operation::SET_PREFERENCES, change.body(), deadline)
			.await
	}

	/// Sets the global download and upload limits, in bytes per second; `None` lifts one.
	///
	/// # Errors
	///
	/// As [`set_preferences`](Self::set_preferences), for a permit of `set_speed_limits`.
	pub async fn set_speed_limits(
		&self,
		permit: &WritePermit,
		download: Option<u64>,
		upload: Option<u64>,
		deadline: Instant,
	) -> Result<(), Error> {
		let mut body = serde_json::Map::new();
		body.insert("dl_limit".to_owned(), download.unwrap_or(0).into());
		body.insert("up_limit".to_owned(), upload.unwrap_or(0).into());

		self.send_preferences(permit, operation::SET_SPEED_LIMITS, body, deadline)
			.await
	}

	/// Switches the alternative speed limits on or off.
	///
	/// # Errors
	///
	/// [`Error::Unsupported`] for a build without them, [`Error::Invalid`] for a permit that does
	/// not cover it, before anything is sent; any [`Error`] of the request.
	pub async fn set_alternative_speeds(
		&self,
		permit: &WritePermit,
		on: bool,
		deadline: Instant,
	) -> Result<(), Error> {
		let target = self.client_target();
		crate::download::may_spend(
			permit,
			operation::SET_ALT_SPEEDS,
			self.base.client().id(),
			&target,
		)?;
		self.require(
			|can| can.speed_limits,
			"this qBittorrent has no alternative speed limits",
			deadline,
		)
		.await?;
		let spend = spend(
			permit,
			operation::SET_ALT_SPEEDS,
			self.base.client().id(),
			&target,
		)?;
		let request = Request::write(spend, Method::POST, "/api/v2/transfer/setSpeedLimitsMode")
			.form("mode", if on { "1" } else { "0" });
		let _expire = Expire(&self.snapshot);

		self.base.client().send(request, deadline).await.map(drop)
	}

	/// The target a permit names this client's own settings by.
	fn client_target(&self) -> octarr_core::actions::Target {
		octarr_core::actions::Target::new(CLIENT, self.base.client().id().instance.to_string())
	}

	async fn send_preferences(
		&self,
		permit: &WritePermit,
		operation: &'static str,
		body: serde_json::Map<String, serde_json::Value>,
		deadline: Instant,
	) -> Result<(), Error> {
		if body.is_empty() {
			return Err(Error::Invalid("a preference change that changes nothing"));
		}
		// The last word before anything leaves: no body binds the session anywhere but the tunnel
		if !tunnel_only(&body) {
			return Err(Error::Invalid(
				"a qBittorrent session is only ever bound to the VPN tunnel",
			));
		}
		let spend = spend(
			permit,
			operation,
			self.base.client().id(),
			&self.client_target(),
		)?;
		let request = Request::write(spend, Method::POST, "/api/v2/app/setPreferences")
			.form("json", serde_json::Value::Object(body));
		self.preferences.invalidate(&());
		let _expire = Expire(&self.snapshot);
		let sent = self.base.client().send(request, deadline).await.map(drop);
		self.preferences.invalidate(&());

		sent
	}
}

impl Tentacle for QBittorrent {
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

impl Contract for QBittorrent {
	fn version(&self, deadline: Instant) -> BoxFuture<'_, Result<String, Error>> {
		Box::pin(version(self.base.client(), deadline))
	}

	fn check<'a>(
		&'a self,
		version: &'a str,
		deadline: Instant,
	) -> BoxFuture<'a, Result<Vec<Drift>, Error>> {
		Box::pin(async move {
			// Another build can have other endpoints and other settings
			self.endpoints.invalidate(&());
			self.preferences.invalidate(&());
			self.version.invalidate(&());

			let api = self
				.base
				.client()
				.text(Request::get("/api/v2/app/webapiVersion"), deadline)
				.await?;

			Ok([
				VERSIONS.drift("version", version),
				API_VERSIONS.drift("web API version", api.trim()),
			]
			.into_iter()
			.flatten()
			.collect())
		})
	}
}

impl DownloadClient for QBittorrent {
	fn capabilities(&self, deadline: Instant) -> BoxFuture<'_, Result<Capabilities, Error>> {
		Box::pin(self.capabilities_now(deadline))
	}

	fn list(&self, deadline: Instant) -> BoxFuture<'_, Result<Vec<Transfer>, Error>> {
		Box::pin(async move { Ok(self.snapshot.get(&(), deadline).await?.transfers.clone()) })
	}

	fn list_now(&self, deadline: Instant) -> BoxFuture<'_, Result<Vec<Transfer>, Error>> {
		Box::pin(async move { Ok(self.snapshot.now(&(), deadline).await?.transfers.clone()) })
	}

	fn detail<'a>(
		&'a self,
		id: &'a TransferId,
		deadline: Instant,
	) -> BoxFuture<'a, Result<TransferDetail, Error>> {
		Box::pin(async move {
			let hash = hash_of(id)?;
			let client = self.base.client();
			let one = |path: &str| Request::get(path).query("hash", &hash);
			let listed: Vec<ListedTorrent> = client
				.json(
					Request::get("/api/v2/torrents/info").query("hashes", &hash),
					deadline,
				)
				.await?;

			// Found by its id, not taken as the first: a filter the client ignored lists them all
			let Some(torrent) = listed
				.into_iter()
				.find(|torrent| torrent.hash.eq_ignore_ascii_case(&hash))
			else {
				return Err(Error::Status {
					code: 404,
					body: "no such transfer".to_owned(),
				});
			};

			let (files, trackers, peers) = tokio::join!(
				client.json::<Vec<FileEntry>>(one("/api/v2/torrents/files"), deadline),
				client.json::<Vec<TrackerEntry>>(one("/api/v2/torrents/trackers"), deadline),
				// `rid=0` asks for every peer, not for the changes since an earlier answer
				client.json::<PeerList>(one("/api/v2/sync/torrentPeers").query("rid", 0), deadline),
			);

			Ok(TransferDetail {
				transfer: torrent
					.info
					.into_transfer(self.id(), TransferId::new(hash.clone())),
				files: files?
					.into_iter()
					.enumerate()
					.map(|(position, file)| file.into_file(position))
					.collect(),
				trackers: Some(trackers?.into_iter().map(Tracker::from).collect()),
				peers: Some(peers?.into_peers()),
			})
		})
	}

	fn status(&self, deadline: Instant) -> BoxFuture<'_, ClientStatus> {
		Box::pin(async move {
			let client = self.id().clone();
			let snapshot = match self.snapshot.get(&(), deadline).await {
				Ok(snapshot) => snapshot,
				Err(error) => return ClientStatus::unreachable(client, &error),
			};
			let server = &snapshot.server;
			// The client answered, so a part that fails is left out instead of failing the whole
			let preferences = self.preferences.get(&(), deadline).await.ok();
			let version = self.version.get(&(), deadline).await.ok();

			ClientStatus {
				client,
				reachable: true,
				error: None,
				version,
				download_speed: Some(server.download_speed()),
				upload_speed: Some(server.upload_speed()),
				download_limit: server.download_limit(),
				upload_limit: server.upload_limit(),
				alternative_speeds: server.alternative_speeds(),
				free_space: server.free_space(),
				listen_port: preferences.as_ref().and_then(Preferences::listen_port),
				bound_interface: preferences.as_ref().and_then(Preferences::bound_interface),
				connectability: server.connectability(),
			}
		})
	}

	fn pause<'a>(
		&'a self,
		permit: &'a WritePermit,
		id: &'a TransferId,
		deadline: Instant,
	) -> BoxFuture<'a, Result<(), Error>> {
		Box::pin(self.act(permit, operation::PAUSE, "stop", id, &[], deadline))
	}

	fn resume<'a>(
		&'a self,
		permit: &'a WritePermit,
		id: &'a TransferId,
		deadline: Instant,
	) -> BoxFuture<'a, Result<(), Error>> {
		Box::pin(self.act(permit, operation::RESUME, "start", id, &[], deadline))
	}

	fn remove_keeping_data<'a>(
		&'a self,
		permit: &'a WritePermit,
		id: &'a TransferId,
		deadline: Instant,
	) -> BoxFuture<'a, Result<(), Error>> {
		Box::pin(self.act(
			permit,
			operation::REMOVE_KEEPING_DATA,
			"delete",
			id,
			&[("deleteFiles", "false")],
			deadline,
		))
	}

	fn remove_with_data<'a>(
		&'a self,
		permit: &'a WritePermit,
		id: &'a TransferId,
		deadline: Instant,
	) -> BoxFuture<'a, Result<(), Error>> {
		Box::pin(self.act(
			permit,
			operation::REMOVE_WITH_DATA,
			"delete",
			id,
			&[("deleteFiles", "true")],
			deadline,
		))
	}

	fn recheck<'a>(
		&'a self,
		permit: &'a WritePermit,
		id: &'a TransferId,
		deadline: Instant,
	) -> BoxFuture<'a, Result<(), Error>> {
		Box::pin(self.act(permit, operation::RECHECK, "recheck", id, &[], deadline))
	}

	fn reorder<'a>(
		&'a self,
		permit: &'a WritePermit,
		id: &'a TransferId,
		to: QueueMove,
		deadline: Instant,
	) -> BoxFuture<'a, Result<(), Error>> {
		Box::pin(async move {
			let action = match to {
				QueueMove::Top => "topPrio",
				QueueMove::Up => "increasePrio",
				QueueMove::Down => "decreasePrio",
				QueueMove::Bottom => "bottomPrio",
			};

			self.require(
				|can| can.reorder,
				"this qBittorrent has no queue to reorder",
				deadline,
			)
			.await?;
			self.act(permit, operation::REORDER, action, id, &[], deadline)
				.await
		})
	}

	fn force_start<'a>(
		&'a self,
		permit: &'a WritePermit,
		id: &'a TransferId,
		forced: bool,
		deadline: Instant,
	) -> BoxFuture<'a, Result<(), Error>> {
		Box::pin(async move {
			let value = if forced { "true" } else { "false" };

			self.require(
				|can| can.force_start,
				"this qBittorrent cannot force start",
				deadline,
			)
			.await?;
			self.act(
				permit,
				operation::FORCE_START,
				"setForceStart",
				id,
				&[("value", value)],
				deadline,
			)
			.await
		})
	}

	fn set_category<'a>(
		&'a self,
		permit: &'a WritePermit,
		id: &'a TransferId,
		category: &'a str,
		deadline: Instant,
	) -> BoxFuture<'a, Result<(), Error>> {
		Box::pin(async move {
			self.require(
				|can| can.categories,
				"this qBittorrent has no categories",
				deadline,
			)
			.await?;
			self.act(
				permit,
				operation::SET_CATEGORY,
				"setCategory",
				id,
				&[("category", category)],
				deadline,
			)
			.await
		})
	}

	fn add_magnet<'a>(
		&'a self,
		permit: &'a WritePermit,
		magnet: &'a str,
		options: &'a AddOptions,
		deadline: Instant,
	) -> BoxFuture<'a, Result<Added, Error>> {
		Box::pin(async move {
			self.require(
				|can| can.add_magnet,
				"this qBittorrent cannot add torrents",
				deadline,
			)
			.await?;

			// `urls` takes one link per line, so a link with a line break would be two.
			// What is sent is the link as read, with the one hash the permit names
			let magnet = parse_magnet(magnet).map_err(Error::Invalid)?;

			// The hash the link names is what the permit must name, and the id it is listed by
			let target = &magnet.target;
			let named = TransferId::new(target.id.clone());
			let spend = spend(
				permit,
				operation::ADD_MAGNET,
				self.base.client().id(),
				target,
			)?;
			let request = Request::write(spend, Method::POST, "/api/v2/torrents/add")
				.form("urls", &magnet.link);
			let id = self.add(request, options, deadline).await?;

			// A client that only queued the link does not name the torrent: the link does
			Ok(Added {
				id: id.or(Some(named)),
			})
		})
	}

	fn add_torrent_file<'a>(
		&'a self,
		permit: &'a WritePermit,
		file: &'a [u8],
		options: &'a AddOptions,
		deadline: Instant,
	) -> BoxFuture<'a, Result<Added, Error>> {
		Box::pin(async move {
			self.require(
				|can| can.add_torrent_file,
				"this qBittorrent cannot add torrents",
				deadline,
			)
			.await?;

			let target =
				torrent_file_target(file).ok_or(Error::Invalid("an empty torrent file"))?;
			let spend = spend(
				permit,
				operation::ADD_TORRENT_FILE,
				self.base.client().id(),
				&target,
			)?;
			let request = Request::write(spend, Method::POST, "/api/v2/torrents/add").file(
				"torrents",
				"transfer.torrent",
				file.to_vec(),
			);

			Ok(Added {
				id: self.add(request, options, deadline).await?,
			})
		})
	}

	fn add_nzb<'a>(
		&'a self,
		_permit: &'a WritePermit,
		_file: &'a [u8],
		_options: &'a AddOptions,
		_deadline: Instant,
	) -> BoxFuture<'a, Result<Added, Error>> {
		Box::pin(async {
			Err(Error::Unsupported(
				"qBittorrent does not download from usenet",
			))
		})
	}
}

/// Expires the transfers when it is dropped. An action arms one before its request leaves, so the
/// transfers are read again whether the action ended, failed, or was dropped by a caller that
/// stopped waiting: in each case the client may have done what it was asked.
struct Expire<'a>(&'a Cache<(), Arc<Snapshot>>);

impl Drop for Expire<'_> {
	fn drop(&mut self) {
		self.0.invalidate(&());
	}
}

/// The transfer's id as qBittorrent takes it: a torrent hash, in lower case.
///
/// The API reads `all` as every torrent and `|` as a separator. Only a hash gets past this, so
/// neither can be sent in the place of one transfer's id.
fn hash_of(id: &TransferId) -> Result<String, Error> {
	let hash = id.as_str();

	if matches!(hash.len(), 40 | 64) && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
		Ok(hash.to_ascii_lowercase())
	} else {
		Err(Error::Invalid(
			"a qBittorrent transfer id is a torrent hash of 40 or 64 hex digits",
		))
	}
}

/// The client's version, such as `v5.2.4`.
async fn version(client: &Client, deadline: Instant) -> Result<String, Error> {
	let version = client
		.text(Request::get("/api/v2/app/version"), deadline)
		.await?;

	Ok(version.trim().to_owned())
}

/// Whether this build has the action `endpoint`, asked without running it.
///
/// qBittorrent checks the method before it runs anything. The actions that change something are
/// on its list of `POST`-only endpoints, so a `GET` to one is answered 405 and the action does not
/// run. An endpoint this build does not have is not on that list: the `GET` gets as far as the
/// lookup and is answered 404. So a `GET` with no parameters cannot change anything, and its
/// status tells whether the endpoint is there. Every endpoint probed here was checked to be on
/// that list in 5.2.4.
async fn exists(client: &Client, endpoint: &str, deadline: Instant) -> Result<bool, Error> {
	let request = Request::get(format!("/api/v2/{endpoint}"))
		.accept(StatusCode::NOT_FOUND)
		.accept(StatusCode::METHOD_NOT_ALLOWED)
		.accept(StatusCode::BAD_REQUEST);

	Ok(client.send(request, deadline).await?.status != StatusCode::NOT_FOUND)
}

/// What this build's endpoints allow. Whether the queue is switched on is not an endpoint, and
/// is added by the caller.
async fn probe(client: &Client, deadline: Instant) -> Result<Capabilities, Error> {
	let mut reorder = true;

	for endpoint in ["topPrio", "bottomPrio", "increasePrio", "decreasePrio"] {
		reorder &= exists(client, &format!("torrents/{endpoint}"), deadline).await?;
	}

	let add = exists(client, "torrents/add", deadline).await?;

	Ok(Capabilities {
		reorder,
		force_start: exists(client, "torrents/setForceStart", deadline).await?,
		sequential: exists(client, "torrents/toggleSequentialDownload", deadline).await?,
		file_priority: exists(client, "torrents/filePrio", deadline).await?,
		categories: exists(client, "torrents/setCategory", deadline).await?,
		speed_limits: exists(client, "transfer/setSpeedLimitsMode", deadline).await?,
		add_magnet: add,
		add_torrent_file: add,
		add_nzb: false,
	})
}

/// A cache of one value read with `load`.
fn cached<V, F, Fut>(client: &Client, ttl: Duration, load: F) -> Cache<(), V>
where
	V: Clone + PartialEq + Send + Sync + 'static,
	F: Fn(Client, Instant) -> Fut + Send + Sync + 'static,
	Fut: Future<Output = Result<V, Error>> + Send + 'static,
{
	let client = client.clone();

	Cache::new(ttl, move |&(), deadline| {
		Box::pin(load(client.clone(), deadline))
	})
}

/// The cache of the transfers. Each load asks `sync/maindata` for what changed since the last
/// one and lays it over the mirror.
fn snapshots(client: &Client, ttl: Duration) -> Cache<(), Arc<Snapshot>> {
	let mirror = Arc::new(Mutex::new(Mirror::default()));

	cached(client, ttl, move |client, deadline| {
		let mirror = Arc::clone(&mirror);

		async move { sync(&client, &mirror, deadline).await }
	})
}

/// One look at `sync/maindata`: asks for what changed since the last look and lays it over
/// `mirror`.
async fn sync(
	client: &Client,
	mirror: &Mutex<Mirror>,
	deadline: Instant,
) -> Result<Arc<Snapshot>, Error> {
	// Held across the request: an answer only fits the mirror it was asked for
	let mut mirror = mirror.lock().await;
	let sent = mirror.begin();
	let request = Request::get("/api/v2/sync/maindata").query("rid", sent);
	let update: Maindata = client.json(request, deadline).await?;
	// A field of the wrong type is named in the error with its value, which the client sent
	let (transfers, server) = mirror
		.follow(client.id(), sent, update)
		.map_err(|error| client.redact(error))?;

	Ok(Arc::new(Snapshot { transfers, server }))
}
