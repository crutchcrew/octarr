//! The Transmission tentacle: the RPC of Transmission 4.1, behind the download-client trait.
//!
//! Every method, parameter and field here was checked against `docs/rpc-spec.md` and the source
//! of Transmission 4.1.5 (RPC 6.0.1):
//!
//! - The RPC is spoken in its JSON-RPC 2.0 form with `snake_case` names, which 4.1 brought. The
//!   form of before is deprecated in 4.1 and is to be removed, so nothing here is built on it. A
//!   daemon from before 4.1 answers none of these calls: the contract probe names its version and
//!   reports the drift.
//! - The credential is a user and a password, sent as HTTP Basic, or nothing for a daemon that
//!   asks for none.
//! - Every call is a `POST`. Which one reads and which one writes is decided by its method, in
//!   `rpc`.
//! - A transfer is addressed by its info hash, in a list of one. Transmission also takes its own
//!   number for a torrent, which changes when the daemon restarts, the word `recently_active`,
//!   and no `ids` at all, which means every torrent. The adapter sends an id only when it is a
//!   hash, and always sends one, so no action can reach more than its one transfer.
//! - What the daemon can do is read from the RPC version it reports. A method cannot be asked for
//!   without running it, and running one without `ids` would run it on every torrent.
//!
//! Where Transmission differs from the trait's words:
//!
//! - It has labels, not categories. A transfer's category is its first label, written as it
//!   is: that is the one label Sonarr and Radarr give a torrent for their category, so what they
//!   wrote reads as a category here and what octarr writes is one to them. A label is not
//!   registered anywhere and brings no save path.
//! - Setting a category replaces the first label and keeps the others. Clearing it takes the
//!   first label away when it is the only one. With others left, the first of them would then
//!   read as the category, and no label could say "none": any name is one another program or
//!   the user can give a torrent too. So clearing the category of a transfer with other labels
//!   is refused, and nothing is written. A torrent that only another program labelled is read
//!   by the same rule: its first label is its category, and the trait does not show the others.
//! - It starts a transfer past the queue once (`torrent_start_now`), and keeps no flag that could
//!   be read back or cleared. So force start is a capability it does not have.
//! - It does not say that a torrent is being moved, and it has no interface it is bound to.

mod rpc;
#[cfg(test)]
mod tests;
mod wire;

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use octarr_core::actions::{Target, WritePermit};
use serde_json::{Map, Value, json};

use crate::cache::Cache;
use crate::contract::{Contract, Drift, VersionRange};
use crate::download::{
	AddOptions, Added, Capabilities, ClientStatus, Connectability, DownloadClient, QueueMove,
	Transfer, TransferDetail, TransferId, may_spend, operation, parse_magnet, spend,
	torrent_file_target,
};
use crate::health::{Base, Health, Kind, Tentacle, TentacleId};
use crate::http::{Connector, Credential, Error, Secret, Settings};
use crate::{BoxFuture, Instant};

use rpc::{NOT_JSON_RPC, Rpc};
use wire::{
	AddResult, DETAIL_FIELDS, FreeSpace, LIST_FIELDS, PortTest, Session, Stats, TorrentList,
};

/// The versions of Transmission this adapter was written for.
const VERSIONS: VersionRange = VersionRange {
	min: &[4, 1],
	below: &[5],
};

/// The versions of the RPC that are spoken as JSON-RPC 2.0 with these names.
const RPC_VERSIONS: VersionRange = VersionRange {
	min: &[6],
	below: &[7],
};

/// The first RPC version, as the number that counted them, with `sequential_download`.
const RPC_WITH_SEQUENTIAL: i64 = 18;

/// How long a port test may take. The daemon asks a service on the internet and gives up after
/// two minutes.
const PORT_TEST_PATIENCE: Duration = Duration::from_secs(150);

/// How long the adapter keeps what it read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
	/// How long the transfers, the speeds and the limits stay fresh.
	pub transfers_ttl: Duration,
	/// How long the daemon's version and what it can do stay fresh. They change when the daemon
	/// is upgraded.
	pub client_ttl: Duration,
	/// How long the answer to whether peers can connect stays fresh, or `None` to never ask. For
	/// each answer the daemon asks a port checker on the internet, so this is asked rarely.
	pub port_test_ttl: Option<Duration>,
}

impl Default for Options {
	fn default() -> Self {
		Self {
			transfers_ttl: Duration::from_secs(2),
			client_ttl: Duration::from_secs(300),
			port_test_ttl: Some(Duration::from_secs(600)),
		}
	}
}

/// What one look at the daemon as a whole gave. The parts beside the session are left out when
/// they fail: the daemon answered, so the status is still one of a client that is there.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Overview {
	session: Session,
	stats: Option<Stats>,
	free_space: Option<u64>,
}

/// One Transmission.
#[derive(Debug)]
pub struct Transmission {
	base: Base,
	rpc: Rpc,
	transfers: Cache<(), Arc<Vec<Transfer>>>,
	overview: Cache<(), Arc<Overview>>,
	abilities: Cache<(), Capabilities>,
	port: Option<Cache<(), Option<Connectability>>>,
}

impl Transmission {
	/// The connection settings of a Transmission at `base_url`, the address before
	/// `/transmission/rpc`, that takes the user and password `login`, or no credential.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] when `base_url` is not a plain HTTP or HTTPS address.
	pub fn settings(base_url: &str, login: Option<(&str, Secret)>) -> Result<Settings, Error> {
		let credential = match login {
			Some((user, password)) => Credential::Basic {
				user: user.to_owned(),
				password,
			},
			None => Credential::None,
		};

		Settings::new(base_url, credential)
	}

	/// The tentacle for the Transmission the configuration calls `instance`.
	#[must_use]
	pub fn new(
		connector: &Connector,
		instance: &str,
		settings: Settings,
		options: Options,
	) -> Self {
		let base = Base::new(
			connector,
			TentacleId::new(Kind::Transmission, instance),
			settings,
		);
		let rpc = Rpc::new(base.client());
		let overview = cached(&rpc, options.transfers_ttl, |rpc, deadline| async move {
			overview(&rpc, deadline).await
		});
		let session = Recent {
			overview: overview.clone(),
		};

		Self {
			transfers: cached(&rpc, options.transfers_ttl, |rpc, deadline| async move {
				transfers(&rpc, deadline).await
			}),
			overview,
			abilities: cached(&rpc, options.client_ttl, move |rpc, deadline| {
				let session = session.clone();

				async move { abilities(&rpc, &session, deadline).await }
			}),
			port: options.port_test_ttl.map(|ttl| {
				cached(&rpc, ttl, |rpc, deadline| async move {
					// Kept either way: a test that failed is not asked again before its time
					Ok(port_test(&rpc, deadline).await)
				})
			}),
			rpc,
			base,
		}
	}

	/// Fails with [`Error::Unsupported`], before anything is sent, unless the daemon `can`.
	async fn require(
		&self,
		can: fn(&Capabilities) -> bool,
		what: &'static str,
		deadline: Instant,
	) -> Result<(), Error> {
		if can(&self.abilities.get(&(), deadline).await?) {
			Ok(())
		} else {
			Err(Error::Unsupported(what))
		}
	}

	/// What a write arms before its request leaves.
	fn expire(&self) -> Expire<'_> {
		Expire {
			transfers: &self.transfers,
			overview: &self.overview,
		}
	}

	/// Sends one method for the one transfer `id`, with `more` beside its id.
	async fn act(
		&self,
		permit: &WritePermit,
		operation: &'static str,
		method: &'static str,
		id: &TransferId,
		more: Value,
		deadline: Instant,
	) -> Result<(), Error> {
		let client = self.base.id();
		let target = id.target();

		// Before anything is built: a permit for another operation, app or transfer sends nothing
		may_spend(permit, operation, client, &target)?;

		let mut params = match more {
			Value::Object(params) => params,
			_ => Map::new(),
		};

		// Set last, so nothing in `more` can stand in the place of the one transfer
		params.insert("ids".to_owned(), json!([hash_of(id)?]));

		let _expire = self.expire();

		self.rpc
			.write(
				|| spend(permit, operation, client, &target),
				method,
				Value::Object(params),
				deadline,
			)
			.await
			.map(drop)
	}

	/// Sends one `torrent_add` for `target`, what the permit must name, and reads the transfer's
	/// id from the answer. A torrent the daemon has already is answered with that torrent, and is
	/// not an error.
	async fn add(
		&self,
		permit: &WritePermit,
		operation: &'static str,
		target: &Target,
		mut params: Map<String, Value>,
		options: &AddOptions,
		deadline: Instant,
	) -> Result<Added, Error> {
		let client = self.base.id();

		may_spend(permit, operation, client, target)?;

		if let Some(category) = options.category.as_deref().filter(|name| !name.is_empty()) {
			params.insert("labels".to_owned(), json!([label_of(category)?]));
		}

		if let Some(save_path) = &options.save_path {
			params.insert("download_dir".to_owned(), json!(save_path));
		}

		if let Some(paused) = options.paused {
			params.insert("paused".to_owned(), json!(paused));
		}

		let _expire = self.expire();
		let answer = self
			.rpc
			.write(
				|| spend(permit, operation, client, target),
				"torrent_add",
				Value::Object(params),
				deadline,
			)
			.await?;
		let added: AddResult = serde_json::from_value(answer).unwrap_or_default();

		Ok(Added { id: added.id() })
	}

	/// Whether peers can connect, as far as it is known now. It never waits: the test takes the
	/// daemon as long as the port checker takes to answer, so it runs on its own and its answer
	/// shows in a later status.
	async fn connectability(&self) -> Option<Connectability> {
		let port = self.port.as_ref()?;
		let patience = Instant::now() + PORT_TEST_PATIENCE;

		tokio::select! {
			biased;
			// A fresh answer is there at once. Otherwise this starts a test, which goes on in the
			// cache's own task after this future is dropped
			tested = port.get(&(), patience) => tested.ok().flatten(),
			() = std::future::ready(()) => port.peek(&()).value.flatten(),
		}
	}
}

impl Tentacle for Transmission {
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

impl Contract for Transmission {
	fn version(&self, deadline: Instant) -> BoxFuture<'_, Result<String, Error>> {
		Box::pin(async move {
			let fields = json!({ "fields": ["version"] });

			match self
				.rpc
				.read::<Session>("session_get", fields, deadline)
				.await
			{
				Ok(session) => Ok(session.version),
				// A daemon from before 4.1: it still says what it is in the form of its time
				Err(Error::Decode(why)) if why == NOT_JSON_RPC => {
					Ok(self.rpc.old_session(deadline).await?.version)
				}
				Err(error) => Err(error),
			}
		})
	}

	fn check<'a>(
		&'a self,
		version: &'a str,
		deadline: Instant,
	) -> BoxFuture<'a, Result<Vec<Drift>, Error>> {
		Box::pin(async move {
			// Another build can have another RPC, which the overview's session says as well
			self.abilities.invalidate(&());
			self.overview.invalidate(&());

			let fields = json!({ "fields": ["rpc_version", "rpc_version_semver"] });
			let (semver, number) = match self
				.rpc
				.read::<Session>("session_get", fields, deadline)
				.await
			{
				Ok(session) => (session.rpc_version_semver, session.rpc_version),
				Err(Error::Decode(why)) if why == NOT_JSON_RPC => {
					let session = self.rpc.old_session(deadline).await?;

					(session.rpc_version_semver, session.rpc_version)
				}
				Err(error) => return Err(error),
			};
			// Before 4.0 the RPC version was one number
			let rpc_version = if semver.is_empty() {
				number.to_string()
			} else {
				semver
			};

			Ok([
				VERSIONS.drift("version", version),
				RPC_VERSIONS.drift("RPC version", &rpc_version),
			]
			.into_iter()
			.flatten()
			.collect())
		})
	}
}

impl DownloadClient for Transmission {
	fn capabilities(&self, deadline: Instant) -> BoxFuture<'_, Result<Capabilities, Error>> {
		Box::pin(async move { self.abilities.get(&(), deadline).await })
	}

	fn list(&self, deadline: Instant) -> BoxFuture<'_, Result<Vec<Transfer>, Error>> {
		Box::pin(async move { Ok(self.transfers.get(&(), deadline).await?.to_vec()) })
	}

	fn list_now(&self, deadline: Instant) -> BoxFuture<'_, Result<Vec<Transfer>, Error>> {
		Box::pin(async move { Ok(self.transfers.now(&(), deadline).await?.to_vec()) })
	}

	fn detail<'a>(
		&'a self,
		id: &'a TransferId,
		deadline: Instant,
	) -> BoxFuture<'a, Result<TransferDetail, Error>> {
		Box::pin(async move {
			let hash = hash_of(id)?;
			let fields: Vec<&str> = LIST_FIELDS.into_iter().chain(DETAIL_FIELDS).collect();
			let params = json!({ "ids": [hash], "fields": fields });
			let listed: TorrentList = self.rpc.read("torrent_get", params, deadline).await?;

			// Found by its id, not taken as the first: a daemon that read the ids another way
			// would list other torrents
			let Some(torrent) = listed
				.torrents
				.into_iter()
				.find(|torrent| torrent.hash_string.eq_ignore_ascii_case(&hash))
			else {
				return Err(Error::Status {
					code: 404,
					body: "no such transfer".to_owned(),
				});
			};

			Ok(TransferDetail {
				files: torrent.files(),
				trackers: Some(torrent.trackers()),
				peers: torrent.peers(),
				transfer: torrent
					.into_transfer(self.id())
					.map_err(|error| self.base.client().redact(error))?,
			})
		})
	}

	fn status(&self, deadline: Instant) -> BoxFuture<'_, ClientStatus> {
		Box::pin(async move {
			let client = self.id().clone();
			let overview = match self.overview.get(&(), deadline).await {
				Ok(overview) => overview,
				Err(error) => return ClientStatus::unreachable(client, &error),
			};
			let session = &overview.session;

			ClientStatus {
				client,
				reachable: true,
				error: None,
				version: Some(session.version.clone()).filter(|version| !version.is_empty()),
				download_speed: overview.stats.map(Stats::download_speed),
				upload_speed: overview.stats.map(Stats::upload_speed),
				download_limit: session.download_limit(),
				upload_limit: session.upload_limit(),
				alternative_speeds: session.alternative_speeds(),
				free_space: overview.free_space,
				listen_port: session.listen_port(),
				// The daemon binds an address, which the RPC does not tell, never an interface
				bound_interface: None,
				connectability: self.connectability().await,
			}
		})
	}

	fn pause<'a>(
		&'a self,
		permit: &'a WritePermit,
		id: &'a TransferId,
		deadline: Instant,
	) -> BoxFuture<'a, Result<(), Error>> {
		Box::pin(self.act(
			permit,
			operation::PAUSE,
			"torrent_stop",
			id,
			Value::Null,
			deadline,
		))
	}

	fn resume<'a>(
		&'a self,
		permit: &'a WritePermit,
		id: &'a TransferId,
		deadline: Instant,
	) -> BoxFuture<'a, Result<(), Error>> {
		Box::pin(self.act(
			permit,
			operation::RESUME,
			"torrent_start",
			id,
			Value::Null,
			deadline,
		))
	}

	fn remove_keeping_data<'a>(
		&'a self,
		permit: &'a WritePermit,
		id: &'a TransferId,
		deadline: Instant,
	) -> BoxFuture<'a, Result<(), Error>> {
		let keep = json!({ "delete_local_data": false });

		Box::pin(self.act(
			permit,
			operation::REMOVE_KEEPING_DATA,
			"torrent_remove",
			id,
			keep,
			deadline,
		))
	}

	fn remove_with_data<'a>(
		&'a self,
		permit: &'a WritePermit,
		id: &'a TransferId,
		deadline: Instant,
	) -> BoxFuture<'a, Result<(), Error>> {
		let delete = json!({ "delete_local_data": true });

		Box::pin(self.act(
			permit,
			operation::REMOVE_WITH_DATA,
			"torrent_remove",
			id,
			delete,
			deadline,
		))
	}

	fn recheck<'a>(
		&'a self,
		permit: &'a WritePermit,
		id: &'a TransferId,
		deadline: Instant,
	) -> BoxFuture<'a, Result<(), Error>> {
		Box::pin(self.act(
			permit,
			operation::RECHECK,
			"torrent_verify",
			id,
			Value::Null,
			deadline,
		))
	}

	fn reorder<'a>(
		&'a self,
		permit: &'a WritePermit,
		id: &'a TransferId,
		to: QueueMove,
		deadline: Instant,
	) -> BoxFuture<'a, Result<(), Error>> {
		Box::pin(async move {
			let method = match to {
				QueueMove::Top => "queue_move_top",
				QueueMove::Up => "queue_move_up",
				QueueMove::Down => "queue_move_down",
				QueueMove::Bottom => "queue_move_bottom",
			};

			// Before the capability is read, so an id that is no hash sends nothing at all
			hash_of(id)?;
			self.require(
				|can| can.reorder,
				"this Transmission has no queue to reorder",
				deadline,
			)
			.await?;
			self.act(
				permit,
				operation::REORDER,
				method,
				id,
				Value::Null,
				deadline,
			)
			.await
		})
	}

	fn force_start<'a>(
		&'a self,
		_permit: &'a WritePermit,
		_id: &'a TransferId,
		_forced: bool,
		_deadline: Instant,
	) -> BoxFuture<'a, Result<(), Error>> {
		// `torrent_start_now` starts a transfer past the queue once. Nothing reads back that it
		// did, and nothing puts the transfer back under the queue's limits but stopping it
		Box::pin(async {
			Err(Error::Unsupported(
				"Transmission keeps no force start to set or clear",
			))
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
			let hash = hash_of(id)?;
			let category = if category.is_empty() {
				None
			} else {
				Some(label_of(category)?)
			};

			self.require(
				|can| can.categories,
				"this Transmission has no labels",
				deadline,
			)
			.await?;

			// `torrent_set` replaces every label, so the ones that stay have to be sent back. The
			// two steps are not one: a label another program adds between them is lost
			let params = json!({ "ids": [hash], "fields": ["hash_string", "labels"] });
			let listed: TorrentList = self.rpc.read("torrent_get", params, deadline).await?;
			let Some(torrent) = listed
				.torrents
				.into_iter()
				.find(|torrent| torrent.hash_string.eq_ignore_ascii_case(&hash))
			else {
				return Err(Error::Status {
					code: 404,
					body: "no such transfer".to_owned(),
				});
			};
			let mut others = torrent
				.labels
				.into_iter()
				.skip(1)
				.filter(|label| Some(label.as_str()) != category)
				.peekable();

			// Without its first label the transfer would read as being in the next one
			if category.is_none() && others.peek().is_some() {
				return Err(Error::Unsupported(
					"Transmission cannot clear the category of a transfer with other labels",
				));
			}

			let labels: Vec<String> = category
				.map(str::to_owned)
				.into_iter()
				.chain(others)
				.collect();

			self.act(
				permit,
				operation::SET_CATEGORY,
				"torrent_set",
				id,
				json!({ "labels": labels }),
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
				"this Transmission cannot add torrents",
				deadline,
			)
			.await?;

			// `filename` is also an address the daemon fetches, or a file on the daemon's own
			// disk. Only a magnet link gets past this, so neither can be sent in its place.
			// What is sent is the link as read, with the one hash the permit names
			let magnet = parse_magnet(magnet).map_err(Error::Invalid)?;

			let mut params = Map::new();
			params.insert("filename".to_owned(), json!(magnet.link));

			self.add(
				permit,
				operation::ADD_MAGNET,
				&magnet.target,
				params,
				options,
				deadline,
			)
			.await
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
				"this Transmission cannot add torrents",
				deadline,
			)
			.await?;

			let target =
				torrent_file_target(file).ok_or(Error::Invalid("an empty torrent file"))?;
			let mut params = Map::new();
			params.insert("metainfo".to_owned(), json!(BASE64.encode(file)));

			self.add(
				permit,
				operation::ADD_TORRENT_FILE,
				&target,
				params,
				options,
				deadline,
			)
			.await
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
				"Transmission does not download from usenet",
			))
		})
	}
}

/// Expires the transfers and the overview when it is dropped. An action arms one before its
/// request leaves, so both are read again whether the action ended, failed, or was dropped by a
/// caller that stopped waiting: in each case the daemon may have done what it was asked.
///
/// The overview goes with the transfers: its speeds, its counts and its free space are from
/// before a transfer was stopped, started, added or removed.
struct Expire<'a> {
	transfers: &'a Cache<(), Arc<Vec<Transfer>>>,
	overview: &'a Cache<(), Arc<Overview>>,
}

impl Drop for Expire<'_> {
	fn drop(&mut self) {
		self.transfers.invalidate(&());
		self.overview.invalidate(&());
	}
}

/// The transfer's id as Transmission takes it: the torrent's info hash, in lower case.
///
/// The RPC reads a number as the daemon's own id for a torrent and `recently_active` as every
/// torrent that changed lately. Only a hash gets past this, so neither can be sent in the place
/// of one transfer's id.
fn hash_of(id: &TransferId) -> Result<String, Error> {
	let hash = id.as_str();

	if wire::is_hash(hash) {
		Ok(hash.to_ascii_lowercase())
	} else {
		Err(Error::Invalid(
			"a Transmission transfer id is a torrent hash of 40 hex digits",
		))
	}
}

/// A category as a label the daemon keeps as it is written. It strips a label's ends and refuses
/// one with a comma, so such a category would never read back.
fn label_of(category: &str) -> Result<&str, Error> {
	if category.is_empty() || category != category.trim() || category.contains(',') {
		return Err(Error::Invalid(
			"a Transmission label has no comma and no space at its ends",
		));
	}

	Ok(category)
}

/// The overview as the cache holds it, for a read that needs only what its session says.
#[derive(Clone)]
struct Recent {
	overview: Cache<(), Arc<Overview>>,
}

impl Recent {
	/// The RPC version of the session the overview read, while the cache holds that overview
	/// fresh: an overview a write or a version check invalidated is not taken. Nothing is sent.
	fn rpc_version(&self) -> Option<i64> {
		self.overview
			.fresh(&())
			.map(|overview| overview.session.rpc_version)
	}
}

/// A cache of one value read with `load`.
fn cached<V, F, Fut>(rpc: &Rpc, ttl: Duration, load: F) -> Cache<(), V>
where
	V: Clone + PartialEq + Send + Sync + 'static,
	F: Fn(Rpc, Instant) -> Fut + Send + Sync + 'static,
	Fut: Future<Output = Result<V, Error>> + Send + 'static,
{
	let rpc = rpc.clone();

	Cache::new(ttl, move |&(), deadline| {
		Box::pin(load(rpc.clone(), deadline))
	})
}

/// Every transfer. `torrent_get` without `ids` lists every torrent, which is what a read of the
/// list means.
async fn transfers(rpc: &Rpc, deadline: Instant) -> Result<Arc<Vec<Transfer>>, Error> {
	let params = json!({ "fields": LIST_FIELDS });
	let listed: TorrentList = rpc.read("torrent_get", params, deadline).await?;
	let transfers = listed
		.torrents
		.into_iter()
		.map(|torrent| torrent.into_transfer(rpc.client().id()))
		.collect::<Result<Vec<_>, _>>()
		// The error is made from what the daemon sent
		.map_err(|error| rpc.client().redact(error))?;

	Ok(Arc::new(transfers))
}

/// The daemon as a whole: its session, then its speeds and the free space where it saves.
async fn overview(rpc: &Rpc, deadline: Instant) -> Result<Arc<Overview>, Error> {
	let fields = json!({ "fields": Session::FIELDS });
	let session: Session = rpc.read("session_get", fields, deadline).await?;
	let stats = rpc.read("session_stats", json!({}), deadline).await.ok();
	let free_space = if session.download_dir.is_empty() {
		None
	} else {
		let path = json!({ "path": session.download_dir });

		rpc.read::<FreeSpace>("free_space", path, deadline)
			.await
			.ok()
			.and_then(FreeSpace::bytes)
	};

	Ok(Arc::new(Overview {
		session,
		stats,
		free_space,
	}))
}

/// What this daemon's RPC allows.
///
/// Every method the adapter uses is older than JSON-RPC 2.0 in Transmission, so a daemon that
/// answers this read has them, but for `sequential_download`, which came with RPC version 18.
/// The queue can always be reordered: a torrent has a place in it whether or not the queue limits
/// anything.
///
/// The RPC version is taken from an overview read a moment ago when there is one: its session
/// says the version too, and a daemon asked once a minute at most need not be asked it twice.
async fn abilities(rpc: &Rpc, recent: &Recent, deadline: Instant) -> Result<Capabilities, Error> {
	let rpc_version = if let Some(version) = recent.rpc_version() {
		version
	} else {
		let fields = json!({ "fields": ["rpc_version"] });
		let session: Session = rpc.read("session_get", fields, deadline).await?;

		session.rpc_version
	};

	Ok(Capabilities {
		reorder: true,
		force_start: false,
		sequential: rpc_version >= RPC_WITH_SEQUENTIAL,
		file_priority: true,
		// As labels, which are not the same thing: see the top of this file
		categories: true,
		speed_limits: true,
		add_magnet: true,
		add_torrent_file: true,
		add_nzb: false,
	})
}

/// Asks the daemon whether its peer port can be reached from outside. A test that fails, such as
/// on a daemon that cannot reach the port checker, is an answer of "not known".
async fn port_test(rpc: &Rpc, deadline: Instant) -> Option<Connectability> {
	rpc.read::<PortTest>("port_test", json!({}), deadline)
		.await
		.ok()
		.and_then(PortTest::connectability)
}
