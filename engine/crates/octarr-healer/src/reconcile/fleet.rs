//! The apps as the reconcilers see them: what they read, and the writes they hand a permit to.
//!
//! [`Fleet`] is the one seam between the reconcilers and the tentacles. The engine's is
//! [`super::tentacles::TentacleFleet`]; a test hands in its own. Every write goes through
//! [`Fleet::apply`], which takes the [`WritePermit`] the kernel minted for the one action, so
//! nothing here can write without the kernel.

use octarr_core::actions::{Replacement, WritePermit};
use octarr_core::service::BoxFuture;
use octarr_tentacles::Instant;

use crate::cause::Cause;
use crate::desired::{Completeness, LiveState, ObjectKey, ObjectKind, Snapshot};
use crate::release::ArrMediaInfo;

use super::write::{AppNames, FleetWrite, LiveIds};

/// Why the fleet could not answer. Its words go to the ledger and the log: they name what
/// failed, never an app's answer or a credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FleetError {
	pub message: String,
	/// The request certainly never left.
	pub not_sent: bool,
}

impl FleetError {
	pub(crate) fn new(message: impl Into<String>) -> Self {
		Self {
			message: message.into(),
			not_sent: false,
		}
	}

	pub(crate) fn not_sent(message: impl Into<String>) -> Self {
		Self {
			message: message.into(),
			not_sent: true,
		}
	}
}

impl std::fmt::Display for FleetError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(&self.message)
	}
}

/// What one read of the apps gave the desired-state evaluation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LiveRead {
	pub state: LiveState,
	pub ids: LiveIds,
	/// What could not be read, in words.
	pub problems: Vec<String>,
}

/// gluetun as one read found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Tunnel {
	/// No gluetun is configured: the VPN reconciler has nothing to go by.
	Absent,
	/// It did not answer.
	Unreachable(String),
	/// It answered.
	Up {
		/// Whether the tunnel runs.
		running: bool,
		/// The status as gluetun wrote it, when it is one octarr does not know.
		unknown_status: Option<String>,
		/// The port the provider forwards, when there is one.
		forwarded_port: Option<u16>,
	},
}

/// One download client as the VPN reconciler reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClientVpn {
	pub name: String,
	pub reachable: bool,
	pub listen_port: Option<u16>,
	pub interface: Option<String>,
}

/// What the VPN reconciler reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VpnRead {
	pub tunnel: Tunnel,
	pub clients: Vec<ClientVpn>,
}

/// One app as the contract probe read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ContractRead {
	pub app: String,
	pub kind: String,
	/// The version it reports; `None` when it did not answer.
	pub version: Option<String>,
	/// What differs from what the tentacle was written for, in words.
	pub drift: Vec<String>,
	/// Enum values the app sent that octarr does not know, such as a renamed state.
	pub unknown: Vec<String>,
}

/// One app's health as it reports it, or as its answers show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HealthRead {
	pub app: String,
	pub problems: Vec<(Cause, String)>,
}

/// The files an item holds now, with what the media manager's media info says of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Imported {
	/// The episode or movie id each file is for.
	pub owner: i64,
	/// The media info, when the media manager read the file.
	pub info: Option<ArrMediaInfo>,
}

/// One wanted item of a media manager, with what a search offers for it now.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ReleaseItem {
	pub arr: super::write::Arr,
	/// The instance, as the configuration names it.
	pub app: String,
	/// `series:<id>` or `movie:<id>`: what a grab names upstream.
	pub item: String,
	/// What one search covered, and what its dead end and stopgaps are kept under:
	/// `series:<id>/season:<n>` for a season of a series, the item itself for a movie.
	pub scope: String,
	/// The season the search covered, for a series.
	pub season: Option<i64>,
	/// The series or movie id.
	pub id: i64,
	pub title: String,
	/// The episode ids wanted; empty for a movie.
	pub episodes: Vec<i64>,
	/// The language it was made in, as the app names it.
	pub original_language: Option<String>,
	pub runtime_minutes: Option<u32>,
	/// When it aired or was released, in Unix seconds.
	pub released_at: Option<i64>,
	/// Whether the app keeps replaced files in a recycle bin.
	pub recycle_bin: bool,
	/// The app's version, as its status reports it.
	pub version: Option<String>,
	/// The releases an interactive search offered, as the app wrote them.
	pub releases: Vec<serde_json::Value>,
}

/// A series or movie the library holds, for the identity guard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShowRead {
	pub app: String,
	pub id: i64,
	pub title: String,
	pub tvdb_id: Option<u32>,
	pub runtime_minutes: Option<u32>,
}

/// What the release pass reads.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct ReleaseRead {
	pub items: Vec<ReleaseItem>,
	pub shows: Vec<ShowRead>,
	pub problems: Vec<String>,
}

/// The watched objects as one read found them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Watched {
	/// The objects, masked.
	pub snapshot: Snapshot,
	/// The objects the app returned whole: only those can be recreated.
	pub whole: std::collections::BTreeSet<ObjectKey>,
	/// How the read of each kind in each app went.
	pub reads: Vec<(String, ObjectKind, Completeness)>,
}

impl Watched {
	/// An empty read at `revision`.
	pub(crate) fn new(revision: u64) -> Self {
		Self {
			snapshot: Snapshot::new(revision),
			whole: std::collections::BTreeSet::new(),
			reads: Vec::new(),
		}
	}

	/// Records how the read of `kind` in `app` went.
	pub(crate) fn read(&mut self, app: &str, kind: ObjectKind, read: Completeness) {
		self.snapshot.record_read(app, kind, read);
		self.reads.push((app.to_owned(), kind, read));
	}

	/// Adds an object the app returned in full; it is masked on the way in.
	pub(crate) fn whole(&mut self, key: ObjectKey, object: &serde_json::Value) {
		self.snapshot
			.insert(key.clone(), super::nodes::node_of(object));
		self.whole.insert(key);
	}
}

/// The apps, as the reconcilers read and write them.
pub(crate) trait Fleet: Send + Sync + 'static {
	/// The configured instances of each kind.
	fn names(&self) -> AppNames;

	/// The objects octarr created since the last call, for the outside-changes log to set aside.
	fn created(&self) -> Vec<ObjectKey> {
		Vec::new()
	}

	/// What the desired state is compared with.
	fn live(&self, deadline: Instant) -> BoxFuture<'_, LiveRead>;

	/// gluetun and the download clients.
	fn vpn(&self, deadline: Instant) -> BoxFuture<'_, VpnRead>;

	/// Each app's version and what differs from what its tentacle expects.
	fn contracts(&self, deadline: Instant) -> BoxFuture<'_, Vec<ContractRead>>;

	/// Each app's health.
	fn health(&self, deadline: Instant) -> BoxFuture<'_, Vec<HealthRead>>;

	/// The watched objects, masked, taken at `revision`.
	fn watched(&self, revision: u64, deadline: Instant) -> BoxFuture<'_, Watched>;

	/// Makes `write`, with the permit the kernel minted for it.
	fn apply<'a>(
		&'a self,
		write: &'a FleetWrite,
		permit: &'a WritePermit,
		deadline: Instant,
	) -> BoxFuture<'a, Result<(), FleetError>>;

	/// Whether the app holds what `write` sets, read now.
	fn landed<'a>(
		&'a self,
		write: &'a FleetWrite,
		deadline: Instant,
	) -> BoxFuture<'a, Result<bool, FleetError>>;

	/// What a grab would replace, read from the app.
	fn replacement<'a>(
		&'a self,
		write: &'a FleetWrite,
		deadline: Instant,
	) -> BoxFuture<'a, Result<Replacement, FleetError>>;

	/// The wanted items and what a search offers for each, at most `limit` items.
	fn releases(&self, limit: usize, deadline: Instant) -> BoxFuture<'_, ReleaseRead>;

	/// The files `item` holds now, for the episodes or the movie named.
	fn imported<'a>(
		&'a self,
		write: &'a FleetWrite,
		deadline: Instant,
	) -> BoxFuture<'a, Result<Vec<Imported>, FleetError>>;
}
