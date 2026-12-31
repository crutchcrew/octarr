//! Asking the clients: what each said last, kept per client, and a loop that asks again while a
//! page watches and never otherwise.
//!
//! A client is asked when:
//!
//! - a page watches: its event stream names `downloads` ([`Context::watchers`]). The loop wakes
//!   every [`Poller::tick`] while any page watches, asks each client what is due, and tells the
//!   pages what changed. A transfer's page also names its own topic ([`transfer_topic`]), and the
//!   loop keeps that transfer's files, trackers and peers fresh while it is open.
//! - a page is drawn and what it shows is due again. A client that already answered once is
//!   shown as it answered while the new answer comes; only one that never answered is waited
//!   for, until the page's deadline.
//!
//! The Home summary sums cached answers ([`Poller::cached`]); its open library asks through
//! the active route with a short deadline. With no page open
//! the clients hear nothing from this service.
//!
//! Each client has a budget ([`Budget`]): at most [`BUDGET`] requests in any span of
//! [`SPAN_TICKS`] ticks, a minute at the engine's [`TICK`]. Every request this service sends a
//! client is charged to it as it goes out: the list, the client's state, every transfer's
//! details, what the client can do, the probe of its version and health that keeps the Apps page
//! honest while a page watches, and every retry and second request any of them makes. The budget
//! is the client's [`Gate`]: the tentacles ask it at each send, and a send it refuses is not
//! made. A read is planned only if what it can send at most ([`charge`]) fits in what is left; one
//! that does not waits for the next turn and the page shows the last answer meanwhile. A read
//! that costs more than the whole budget is never planned. Nothing sent is ever given back.
//!
//! The budget is the client's by name, so a reload that gives a client new settings, and with them
//! a new tentacle, keeps what was sent to it in the span. Each ask lets its sends through only
//! while it lasts: a load it started and left behind, when the last page closed, sends nothing
//! more. The engine's health job leaves the download clients to this service.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use octarr_core::apps::{Apps, Kind};
use octarr_core::metrics::Counter;
use octarr_core::service::Context;
use octarr_tentacles::Instant;
use octarr_tentacles::download::{
	Capabilities, ClientStatus, DownloadClient, TransferDetail, TransferId,
};
use octarr_tentacles::http::gate::{Gate, gated};
use octarr_tentacles::http::{Error, ErrorClass};
use octarr_tentacles::qbittorrent::QBittorrent;
use octarr_tentacles::transmission::Transmission;
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinSet;

use crate::model::{ClientPanel, TransferRow};

#[cfg(test)]
mod tests;

/// How often the loop wakes while a page watches, and how old the list may grow before a page
/// asks for it again. Every other span here is a number of ticks.
pub const TICK: Duration = Duration::from_secs(10);

/// How many ticks a client's state (speeds, limits, free space) may age before it is asked again.
pub const STATUS_TICKS: u32 = 3;

/// How many ticks a transfer's details may age before they are asked again.
pub const DETAIL_TICKS: u32 = 2;

/// The span the budget counts over, in ticks: a minute at [`TICK`].
pub const SPAN_TICKS: u32 = 6;

/// The most requests one client gets from this service in any span of [`SPAN_TICKS`].
pub const BUDGET: usize = 6;

/// How long one ask of a client may take.
pub const POLL_DEADLINE: Duration = Duration::from_secs(5);

/// How many clients are asked at once.
pub const FAN_OUT: usize = 4;

/// How long a page waits past its deadline for an ask that ends at that deadline, so it shows
/// how the ask ended rather than that it did not end yet.
const GRACE: Duration = Duration::from_millis(250);

/// How often an ask in flight looks whether a reload replaced its client.
const RECHECK: Duration = Duration::from_millis(250);

/// How often a watched client's version and health are probed again.
pub const PROBE_EVERY: Duration = Duration::from_mins(10);

/// How long a failed read of what a client can do waits before it is tried again.
const CAPABILITIES_RETRY: Duration = Duration::from_mins(5);

/// How old an answer that was never sent, and had none before it, counts as: older than any
/// interval, so it is due at once.
const STALE: Duration = Duration::from_mins(10);

/// The most transfers whose details are kept per client.
const DETAILS_KEPT: usize = 32;

/// The most transfer topics the service remembers the transfer of.
const TOPICS_KEPT: usize = 256;

/// The topic of a change to the transfers.
pub const TRANSFERS: &str = "downloads.transfers";

/// The topic of a change to the clients as a whole.
pub const CLIENTS: &str = "downloads.clients";

/// The topic of a change to one transfer's details: `downloads.transfer.t<hash>`. A hash, so the
/// topic is one word the bus takes whatever the client's name and the transfer's id are.
#[must_use]
pub fn transfer_topic(client: &str, id: &str) -> String {
	format!(
		"downloads.transfer.{}",
		octarr_tentacles::download::transfer_reference(client, id)
	)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
	// A poisoned lock only means a holder panicked between two plain updates
	mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn unix_ms() -> i64 {
	SystemTime::now()
		.duration_since(SystemTime::UNIX_EPOCH)
		.map_or(0, |since| {
			i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
		})
}

/// One configured download client, whatever its kind.
#[derive(Clone)]
pub struct Client {
	pub name: Arc<str>,
	pub kind: Kind,
	pub client: Arc<dyn DownloadClient>,
}

impl Client {
	/// Whether this is the same client as `other`: the same name and the same tentacle, which a
	/// reload keeps while the app's settings stay the same.
	fn same(&self, other: &Self) -> bool {
		self.name == other.name && Arc::ptr_eq(&self.client, &other.client)
	}
}

/// Every download client configured, whatever its kind, in name order.
#[must_use]
pub fn clients(apps: &Apps) -> Vec<Client> {
	let mut clients: Vec<Client> = Vec::new();

	for one in apps.all::<QBittorrent>() {
		clients.push(Client {
			name: one.name,
			kind: Kind::QBittorrent,
			client: one.client,
		});
	}

	for one in apps.all::<Transmission>() {
		clients.push(Client {
			name: one.name,
			kind: Kind::Transmission,
			client: one.client,
		});
	}

	clients.sort_by(|a, b| a.name.cmp(&b.name));
	clients
}

/// What one read asks of a client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Read {
	/// Every transfer.
	List,
	/// The client's state: speeds, limits, free space, version.
	Status,
	/// One transfer with its files, trackers and peers.
	Detail,
	/// What the client can do.
	Capabilities,
	/// The client's version, checked against what its tentacle was written for: its health on
	/// the Apps page.
	Probe,
}

/// The most requests `read` sends to a client of `kind`, with the tentacle's caches cold.
#[must_use]
pub const fn cost(kind: Kind, read: Read) -> usize {
	match (kind, read) {
		// One session read
		(_, Read::List) | (Kind::Transmission, Read::Detail | Read::Capabilities) => 1,
		// The version, and the API's version when the version is new
		(_, Read::Probe) => 2,
		// The transfers, the preferences and the version
		(Kind::QBittorrent, Read::Status) => 3,
		// qBittorrent asks after each endpoint it may write to, and its preferences: more than a
		// client may be asked in a minute, so it is never read here
		(Kind::QBittorrent, Read::Capabilities) => 10,
		// qBittorrent's transfer with its files, trackers and peers; Transmission's session, its
		// numbers, the free space and the port test; and for a client this does not know, as
		// much as any known one sends
		(_, Read::Status | Read::Detail | Read::Capabilities) => 4,
	}
}

/// What `read` is charged on a client of `kind`: its [`cost`], and for a Transmission never asked
/// before (`fresh`) one more. Such a daemon answers each first request 409 with the session id to
/// send, and the tentacle sends it again with it: the first reads, sent together, each go twice.
#[must_use]
pub const fn charge(kind: Kind, read: Read, fresh: bool) -> usize {
	let handshake = fresh && matches!(kind, Kind::Transmission);

	cost(kind, read) + if handshake { 1 } else { 0 }
}

/// Whether `id` is written as a transfer id of a client of `kind` can be: the torrent hash its
/// tentacle takes. A client of another kind takes any id.
#[must_use]
pub fn is_transfer_id(kind: Kind, id: &str) -> bool {
	let hex = id.bytes().all(|byte| byte.is_ascii_hexdigit());

	match kind {
		Kind::QBittorrent => matches!(id.len(), 40 | 64) && hex,
		Kind::Transmission => id.len() == 40 && hex,
		_ => !id.is_empty(),
	}
}

/// How long each client asked in one turn may take, when `clients` share the [`FAN_OUT`] places:
/// the turn's deadline split between the waves, so the clients that hang in one wave leave the
/// next its share.
#[must_use]
pub fn window(clients: usize) -> Duration {
	let waves = clients.div_ceil(FAN_OUT).max(1);

	POLL_DEADLINE / u32::try_from(waves).unwrap_or(u32::MAX)
}

/// How long past its span a charge is forgotten: a charge stays for the whole span, its last
/// instant too, so no span holds two charges a span apart.
const LEFT: Duration = Duration::from_millis(1);

/// What a client was sent in the last span.
#[derive(Debug)]
pub struct Budget {
	span: Duration,
	spent: VecDeque<(Instant, usize)>,
}

impl Budget {
	/// A budget of [`BUDGET`] requests in any `span`.
	#[must_use]
	pub const fn new(span: Duration) -> Self {
		Self {
			span,
			spent: VecDeque::new(),
		}
	}

	fn forget(&mut self, now: Instant) {
		while self
			.spent
			.front()
			.is_some_and(|(at, _)| now.saturating_duration_since(*at) > self.span)
		{
			self.spent.pop_front();
		}
	}

	/// The requests charged in the span up to `now`.
	pub fn used(&mut self, now: Instant) -> usize {
		self.forget(now);
		self.spent.iter().map(|(_, cost)| cost).sum()
	}

	/// Charges `cost` at `now` if it fits, and says whether it did.
	pub fn spend(&mut self, now: Instant, cost: usize) -> bool {
		if self.used(now) + cost > BUDGET {
			return false;
		}

		self.spent.push_back((now, cost));
		true
	}

	/// How long from `now` until `cost` fits.
	pub fn wait(&mut self, now: Instant, cost: usize) -> Duration {
		let mut used = self.used(now);

		if used + cost <= BUDGET {
			return Duration::ZERO;
		}

		for (at, spent) in &self.spent {
			used = used.saturating_sub(*spent);

			if used + cost <= BUDGET {
				return (*at + self.span + LEFT).saturating_duration_since(now);
			}
		}

		self.span
	}
}

/// One answer, and when it came.
#[derive(Clone)]
struct Answer<T> {
	taken: Instant,
	at: i64,
	value: T,
}

impl<T> Answer<T> {
	fn new(value: T) -> Self {
		Self {
			taken: Instant::now(),
			at: unix_ms(),
			value,
		}
	}

	/// What a read answered: [`Self::unsent`] when `skipped`, else [`Self::new`].
	fn of(value: T, skipped: bool, before: Option<Instant>) -> Self {
		if skipped {
			Self::unsent(value, before)
		} else {
			Self::new(value)
		}
	}

	/// An answer that came back without anything being sent, the client's breaker open or its
	/// budget spent: as old as the one before it, so the client is asked again on the next turn
	/// rather than a whole interval after it may be.
	fn unsent(value: T, before: Option<Instant>) -> Self {
		let taken = before.unwrap_or_else(|| {
			let now = Instant::now();

			now.checked_sub(STALE).unwrap_or(now)
		});

		Self {
			taken,
			at: unix_ms(),
			value,
		}
	}
}

/// What a client said of one transfer last.
#[derive(Debug, Clone, PartialEq)]
pub enum Seen {
	Found(Arc<TransferDetail>),
	/// The client has no such transfer, or the id is not one of its ids.
	Gone,
	/// The client did not tell, and never told before.
	Failed(Error),
}

/// Everything a client said last.
#[derive(Default)]
struct Known {
	transfers: Option<Answer<Result<Vec<TransferRow>, Error>>>,
	status: Option<Answer<ClientStatus>>,
	capabilities: Option<Capabilities>,
	capabilities_asked: Option<Instant>,
	/// When the client's version and health were last probed.
	probed: Option<Instant>,
	details: HashMap<String, Answer<Seen>>,
}

/// How overdue an answer of `age` is for `every`: 1 when it is just due, more the longer it
/// waited, and endless for one that never came.
fn overdue(age: Option<Duration>, every: Duration) -> f64 {
	age.map_or(f64::INFINITY, |age| {
		age.as_secs_f64() / every.as_secs_f64().max(f64::EPSILON)
	})
}

/// One read a plan holds: what, of which transfer, and how overdue it is.
#[derive(Debug, Clone)]
struct Planned {
	read: Read,
	id: Option<String>,
	overdue: f64,
	/// What the page is about, so it goes first.
	first: bool,
}

/// What one ask of a client reads.
#[derive(Debug, Default)]
struct Plan {
	/// The transfers whose details it reads.
	details: Vec<String>,
	/// Each read it makes.
	reads: Vec<Read>,
}

impl Plan {
	const fn is_empty(&self) -> bool {
		self.reads.is_empty()
	}

	/// Whether it reads `read`.
	fn has(&self, read: Read) -> bool {
		self.reads.contains(&read)
	}
}

/// What an ask wants of a client: the list and the state if they are due, and the details of
/// these transfers.
#[derive(Debug, Clone, Default)]
struct Wants {
	details: Vec<String>,
	/// The details go before the list and the state: they are what the page is about.
	details_first: bool,
	/// Whether the client's version and health may be probed, if that is due: only while a page
	/// watches.
	probe: bool,
}

/// One client, what it said last, and what it was sent.
pub struct Slot {
	client: Client,
	/// What the client called this name was sent, shared with the slots a reload put in place of
	/// this one and those it puts in its place.
	budget: Arc<Mutex<Budget>>,
	known: Mutex<Known>,
	/// Held while the client is asked: one ask of a client at a time, which the others share.
	asking: tokio::sync::Mutex<()>,
	/// Set when a reload replaced or removed the client.
	retired: watch::Sender<bool>,
	/// When the client was first known as it is.
	created: Instant,
}

impl Slot {
	fn new(client: Client, budget: Arc<Mutex<Budget>>) -> Arc<Self> {
		Arc::new(Self {
			client,
			budget,
			known: Mutex::new(Known::default()),
			asking: tokio::sync::Mutex::new(()),
			retired: watch::Sender::new(false),
			created: Instant::now(),
		})
	}

	/// Ends when a reload replaced or removed the client.
	async fn retired(&self) {
		let mut retired = self.retired.subscribe();
		let _ = retired.wait_for(|retired| *retired).await;
	}

	/// What to read now for `wants`, charged to the budget: the most overdue first, and nothing
	/// after a read that does not fit, so a large one is not passed over for ever by small ones.
	fn plan(&self, wants: &Wants, tick: Duration) -> Plan {
		let now = Instant::now();
		let known = lock(&self.known);
		let age = |taken: Instant| now.saturating_duration_since(taken);
		let mut due: Vec<Planned> = Vec::new();
		let list = overdue(
			known.transfers.as_ref().map(|answer| age(answer.taken)),
			tick,
		);
		let status = overdue(
			known.status.as_ref().map(|answer| age(answer.taken)),
			tick * STATUS_TICKS,
		);

		if list >= 1.0 {
			due.push(Planned {
				read: Read::List,
				id: None,
				overdue: list,
				first: false,
			});
		}

		if status >= 1.0 {
			due.push(Planned {
				read: Read::Status,
				id: None,
				overdue: status,
				first: false,
			});
		}

		// What a client can do is read once. Due since the client was first known, or since a
		// failed read of it may be tried again: it waits its turn as a list would, and gets it
		let capabilities_since = match known.capabilities_asked {
			_ if known.capabilities.is_some() => None,
			None => Some(age(self.created)),
			Some(asked) => age(asked).checked_sub(CAPABILITIES_RETRY),
		};

		if let Some(since) = capabilities_since {
			due.push(Planned {
				read: Read::Capabilities,
				id: None,
				overdue: 1.0 + overdue(Some(since), tick),
				first: false,
			});
		}

		if wants.probe {
			// Due since the client was first known, or since its last probe grew old: as overdue
			// as a list that waited as long, so it waits its turn and then gets it
			let since = match known.probed {
				None => Some(age(self.created)),
				Some(probed) => age(probed).checked_sub(PROBE_EVERY),
			};
			let probe = since.map_or(0.0, |since| 1.0 + overdue(Some(since), tick));

			if probe >= 1.0 {
				due.push(Planned {
					read: Read::Probe,
					id: None,
					overdue: probe,
					first: false,
				});
			}
		}

		for id in &wants.details {
			let detail = overdue(
				known.details.get(id).map(|answer| age(answer.taken)),
				tick * DETAIL_TICKS,
			);

			if detail >= 1.0 {
				due.push(Planned {
					read: Read::Detail,
					id: Some(id.clone()),
					overdue: detail,
					first: wants.details_first,
				});
			}
		}

		due.sort_by(|a, b| {
			b.first
				.cmp(&a.first)
				.then_with(|| b.overdue.total_cmp(&a.overdue))
		});

		let mut plan = Plan::default();
		// Only looked at: each send is charged as it goes out
		let mut room = BUDGET.saturating_sub(lock(&self.budget).used(now));
		let fresh = known.transfers.is_none()
			&& known.status.is_none()
			&& known.details.is_empty()
			&& known.capabilities_asked.is_none()
			&& known.probed.is_none();

		for planned in due {
			let cost = charge(self.client.kind, planned.read, fresh);

			// More than the whole budget: never sent, so it holds back nothing after it
			if cost > BUDGET {
				continue;
			}

			if cost > room {
				break;
			}

			room -= cost;
			plan.reads.push(planned.read);

			if let (Read::Detail, Some(id)) = (planned.read, planned.id) {
				plan.details.push(id);
			}
		}

		plan
	}
}

/// Whether `error` is the client's budget refusing a send.
fn throttled(error: Option<&Error>) -> bool {
	error.is_some_and(|error| error.class() == ErrorClass::Throttled)
}

/// Whether `error` came before anything was sent.
const fn unsent(error: &Error) -> bool {
	matches!(
		error.class(),
		ErrorClass::BreakerOpen
			| ErrorClass::Throttled
			| ErrorClass::Unsupported
			| ErrorClass::Invalid
	)
}

impl Gate for Slot {
	fn admit(&self) -> Result<(), Instant> {
		let now = Instant::now();
		let mut budget = lock(&self.budget);

		if budget.spend(now, 1) {
			Ok(())
		} else {
			Err(now + budget.wait(now, 1))
		}
	}
}

/// The client's [`Gate`] for one ask: it lets the ask's sends through, within the client's budget,
/// only while the ask lasts and, for a watched ask, while a page still watches. A load the ask
/// started and left behind sends nothing more.
struct Turn {
	slot: Arc<Slot>,
	open: AtomicBool,
	/// How many pages watch, for a watched ask. The last page's close counts down at once, before
	/// the ask's task wakes to close the turn, so a send in between is refused all the same.
	watchers: Option<watch::Receiver<usize>>,
}

impl Turn {
	fn new(slot: &Arc<Slot>, watchers: Option<watch::Receiver<usize>>) -> Arc<Self> {
		Arc::new(Self {
			slot: Arc::clone(slot),
			open: AtomicBool::new(true),
			watchers,
		})
	}
}

impl Gate for Turn {
	fn admit(&self) -> Result<(), Instant> {
		let unwatched = self
			.watchers
			.as_ref()
			.is_some_and(|watchers| *watchers.borrow() == 0);

		if self.open.load(Ordering::SeqCst) && !unwatched {
			self.slot.admit()
		} else {
			Err(Instant::now())
		}
	}
}

/// Closes a [`Turn`] however the ask ends, cut short included.
struct Closing(Arc<Turn>);

impl Drop for Closing {
	fn drop(&mut self) {
		self.0.open.store(false, Ordering::SeqCst);
	}
}

/// What one ask read.
#[derive(Default)]
struct Said {
	transfers: Option<Result<Vec<TransferRow>, Error>>,
	status: Option<ClientStatus>,
	capabilities: Option<Result<Capabilities, Error>>,
	/// Whether the client's version and health were probed.
	probed: bool,
	details: Vec<(String, Result<TransferDetail, Error>)>,
}

/// Reads what `plan` holds from `client`, all at once, each by `deadline`.
async fn read(client: &Client, plan: &Plan, deadline: Instant) -> Said {
	let one = &client.client;
	let list = async {
		if plan.has(Read::List) {
			Some(one.list(deadline).await.map(|transfers| {
				transfers
					.iter()
					.map(|transfer| TransferRow::new(&client.name, client.kind, transfer))
					.collect()
			}))
		} else {
			None
		}
	};
	let status = async {
		if plan.has(Read::Status) {
			Some(one.status(deadline).await)
		} else {
			None
		}
	};
	let capabilities = async {
		if plan.has(Read::Capabilities) {
			Some(one.capabilities(deadline).await)
		} else {
			None
		}
	};
	let probed = async {
		// What it found shows on the Apps page, from the tentacle's own health
		let probe = plan.has(Read::Probe);

		if probe {
			one.probe(deadline).await;
		}

		probe
	};
	let details = async {
		let mut details = Vec::new();

		for id in &plan.details {
			let detail = one.detail(&TransferId::new(id.clone()), deadline).await;
			details.push((id.clone(), detail));
		}

		details
	};
	let (transfers, status, capabilities, probed, details) =
		tokio::join!(list, status, capabilities, probed, details);

	Said {
		transfers,
		status,
		capabilities,
		probed,
		details,
	}
}

/// What one client said last, as the pages show it.
#[derive(Clone)]
pub struct ClientLook {
	pub client: Client,
	/// `None` until the client was first asked.
	pub status: Option<ClientStatus>,
	/// `None` until the client was first asked.
	pub transfers: Option<Result<Vec<TransferRow>, Error>>,
	pub capabilities: Option<Capabilities>,
	/// When its list last came, in Unix milliseconds.
	pub at: Option<i64>,
}

impl ClientLook {
	fn of(slot: &Slot) -> Self {
		let known = lock(&slot.known);

		Self {
			client: slot.client.clone(),
			status: known.status.as_ref().map(|answer| answer.value.clone()),
			transfers: known.transfers.as_ref().map(|answer| answer.value.clone()),
			capabilities: known.capabilities,
			at: known.transfers.as_ref().map(|answer| answer.at),
		}
	}

	/// The client as a panel.
	#[must_use]
	pub fn panel(&self) -> ClientPanel {
		ClientPanel::new(
			&self.client.name,
			self.client.kind,
			self.status.as_ref(),
			self.transfers
				.as_ref()
				.map(|transfers| transfers.as_deref()),
			self.capabilities,
		)
	}
}

/// What every client said last.
#[derive(Clone)]
pub struct Look {
	pub clients: Vec<ClientLook>,
}

impl Look {
	/// Every transfer of every client that listed them.
	#[must_use]
	pub fn rows(&self) -> Vec<TransferRow> {
		self.clients
			.iter()
			.filter_map(|look| look.transfers.as_ref()?.as_ref().ok())
			.flatten()
			.cloned()
			.collect()
	}

	/// Every client as a panel.
	#[must_use]
	pub fn panels(&self) -> Vec<ClientPanel> {
		self.clients.iter().map(ClientLook::panel).collect()
	}

	/// When the newest list came, in Unix milliseconds; `None` before any.
	#[must_use]
	pub fn at(&self) -> Option<i64> {
		self.clients.iter().filter_map(|look| look.at).max()
	}

	/// Whether no client was asked yet.
	#[must_use]
	pub fn is_unasked(&self) -> bool {
		self.clients.iter().all(|look| look.transfers.is_none())
	}
}

/// One transfer as its page shows it.
pub struct TransferLook {
	pub client: Client,
	pub detail: Arc<TransferDetail>,
	pub panel: ClientPanel,
	pub at: i64,
}

/// Why a transfer's page has no transfer to show.
#[derive(Debug)]
pub enum Missing {
	/// No download client has that name.
	NoClient,
	/// The client has no such transfer.
	Gone,
	/// The client was asked as much as it may be just now, and never told of this transfer:
	/// try again after this long.
	Busy(Duration),
	/// The client did not tell.
	Failed(Error),
}

/// Why the clients were asked, as `octarr_downloads_polls_total` counts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
	/// A page watches.
	Watched,
	/// A page was drawn.
	Viewed,
}

impl Why {
	const fn as_str(self) -> &'static str {
		match self {
			Self::Watched => "watched",
			Self::Viewed => "viewed",
		}
	}
}

/// What the loop is doing, for whoever waits on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Progress {
	/// Asks of a client that read something, for any reason.
	pub looks: u64,
	/// Probes of a client's version and health.
	pub probes: u64,
	/// Asks in flight now.
	pub asking: usize,
	/// Whether the loop waits for a page to watch.
	pub idle: bool,
	/// Whether the loop ended: the engine is stopping.
	pub stopped: bool,
}

/// One ask in flight, counted in [`Progress::asking`] until it ends, however it ends: a turn of
/// the loop that is dropped drops its asks with it.
struct Asking<'a>(&'a watch::Sender<Progress>);

impl<'a> Asking<'a> {
	fn new(progress: &'a watch::Sender<Progress>) -> Self {
		progress.send_modify(|progress| progress.asking += 1);
		Self(progress)
	}
}

impl Drop for Asking<'_> {
	fn drop(&mut self) {
		self.0.send_modify(|progress| {
			progress.asking = progress.asking.saturating_sub(1);
		});
	}
}

/// The clients as the configuration has them now.
#[derive(Default)]
struct Slots {
	list: Vec<Arc<Slot>>,
	/// What each client was sent, by name: kept across reloads while the span holds any of it.
	budgets: HashMap<Arc<str>, Arc<Mutex<Budget>>>,
}

/// What every client said last, and the loop that keeps it fresh while a page watches.
pub struct Poller {
	tick: Duration,
	slots: Mutex<Slots>,
	/// The transfer each transfer topic a page was drawn with is of.
	topics: Mutex<HashMap<String, (Arc<str>, String)>>,
	/// Bounds the clients asked at once.
	fan_out: Arc<Semaphore>,
	/// Where the next turn of the loop starts among the clients: one further each turn, so the
	/// clients that hang take the first places in no more than their share of turns.
	start: AtomicUsize,
	polls: Counter<1>,
	progress: watch::Sender<Progress>,
}

impl Poller {
	/// A poller whose loop wakes every `tick` while watched.
	#[must_use]
	pub fn new(tick: Duration, polls: Counter<1>) -> Self {
		Self {
			tick,
			slots: Mutex::new(Slots::default()),
			topics: Mutex::new(HashMap::new()),
			fan_out: Arc::new(Semaphore::new(FAN_OUT)),
			start: AtomicUsize::new(0),
			polls,
			progress: watch::Sender::new(Progress {
				idle: true,
				..Progress::default()
			}),
		}
	}

	/// A verified removal supersedes the cached list and detail. Let an earlier poll finish
	/// first so it cannot put the old row back after the owner is redirected to Downloads.
	pub(crate) async fn removed(&self, client: &Client, id: &str) {
		let slot = lock(&self.slots)
			.list
			.iter()
			.find(|slot| slot.client.same(client))
			.cloned();
		if let Some(slot) = slot {
			let _asking = slot.asking.lock().await;
			let mut known = lock(&slot.known);
			if let Some(Answer {
				value: Ok(rows), ..
			}) = &mut known.transfers
			{
				rows.retain(|row| !row.id.eq_ignore_ascii_case(id));
			}
			for (key, detail) in &mut known.details {
				if key.eq_ignore_ascii_case(id) {
					*detail = Answer::new(Seen::Gone);
				}
			}
		}
	}

	/// How often the loop wakes while a page watches.
	#[must_use]
	pub const fn tick(&self) -> Duration {
		self.tick
	}

	/// What the loop is doing, and every change of it.
	#[must_use]
	pub fn progress(&self) -> watch::Receiver<Progress> {
		self.progress.subscribe()
	}

	/// The slots of the clients `context` has now. A client a reload replaced or removed is
	/// retired: what is in flight to it stops, and what it says after is dropped.
	fn sync(&self, context: &Context) -> Vec<Arc<Slot>> {
		self.sync_with(|| clients(&context.latest_apps()))
	}

	/// [`Self::sync`] with the clients `configured` reads. They are read under the lock, so two
	/// calls apply the configurations they read in the order they read them: one that read the
	/// configuration before a reload never lays it over one that read it after.
	fn sync_with(&self, configured: impl FnOnce() -> Vec<Client>) -> Vec<Arc<Slot>> {
		let mut slots = lock(&self.slots);
		let now = configured();
		let same = slots.list.len() == now.len()
			&& slots
				.list
				.iter()
				.zip(&now)
				.all(|(slot, client)| slot.client.same(client));

		if same {
			return slots.list.clone();
		}

		let Slots {
			list: before,
			budgets,
		} = &mut *slots;
		let list: Vec<Arc<Slot>> = now
			.into_iter()
			.map(|client| {
				before
					.iter()
					.find(|slot| slot.client.same(&client))
					.map_or_else(
						|| {
							let budget =
								budgets.entry(Arc::clone(&client.name)).or_insert_with(|| {
									Arc::new(Mutex::new(Budget::new(self.tick * SPAN_TICKS)))
								});

							Slot::new(client, Arc::clone(budget))
						},
						Arc::clone,
					)
			})
			.collect();
		let at = Instant::now();

		// A client no longer configured keeps its budget while the span holds what it was sent
		budgets.retain(|name, budget| {
			list.iter().any(|slot| slot.client.name == *name) || lock(budget).used(at) > 0
		});

		for old in &slots.list {
			if !list.iter().any(|slot| Arc::ptr_eq(slot, old)) {
				old.retired.send_replace(true);
			}
		}

		slots.list.clone_from(&list);
		list
	}

	/// Whether `slot`'s client is still configured as it was.
	fn current(&self, context: &Context, slot: &Arc<Slot>) -> bool {
		self.sync(context)
			.iter()
			.any(|current| Arc::ptr_eq(current, slot))
	}

	/// Ends once a reload replaced or removed `slot`'s client, looking every [`RECHECK`].
	async fn superseded(&self, context: &Context, slot: &Arc<Slot>) {
		loop {
			tokio::select! {
				() = slot.retired() => return,
				() = tokio::time::sleep(RECHECK) => {}
			}

			if !self.current(context, slot) {
				return;
			}
		}
	}

	/// The requests the client called `name` was sent in the span up to now.
	#[must_use]
	pub fn spent(&self, name: &str) -> usize {
		let slots = lock(&self.slots).list.clone();

		slots
			.iter()
			.find(|slot| *slot.client.name == *name)
			.map_or(0, |slot| lock(&slot.budget).used(Instant::now()))
	}

	/// What every client said last, asking none: what Home sums up.
	#[must_use]
	pub fn cached(&self, context: &Context) -> Look {
		Look {
			clients: self
				.sync(context)
				.iter()
				.map(|slot| ClientLook::of(slot))
				.collect(),
		}
	}

	/// Asks `slot`'s client what is due for `wants`, within its budget, by `deadline`, and tells
	/// the pages what changed. Gives up at once when `why` no longer holds: the client was
	/// replaced, the engine is stopping, or the last page stopped watching.
	///
	/// Once its turn comes, the ask takes no longer than `window`, so a client that hangs keeps
	/// its place among the [`FAN_OUT`] only that long.
	async fn ask(
		&self,
		context: &Context,
		slot: &Arc<Slot>,
		wants: &Wants,
		why: Why,
		deadline: Instant,
		window: Duration,
	) {
		// One ask of a client at a time: a page waits its turn no longer than its deadline
		let Ok(_asking) = tokio::time::timeout_at(deadline, slot.asking.lock()).await else {
			return;
		};
		// Only so many clients at once
		let Ok(Ok(_turn)) =
			tokio::time::timeout_at(deadline, Arc::clone(&self.fan_out).acquire_owned()).await
		else {
			return;
		};
		let deadline = deadline.min(Instant::now() + window);

		// Looked at again under the lock: a reload or the last page may have gone meanwhile
		if !self.current(context, slot)
			|| (why == Why::Watched && *context.watchers().borrow() == 0)
		{
			return;
		}

		let plan = slot.plan(wants, self.tick);

		if plan.is_empty() {
			return;
		}

		let asking = Asking::new(&self.progress);
		// Every send of the read, and of any load it starts, asks the client's budget first, and
		// none is let through once the ask is over
		let turn = Turn::new(slot, (why == Why::Watched).then(|| context.watchers()));
		let _closing = Closing(Arc::clone(&turn));
		let reading = gated(turn as Arc<dyn Gate>, read(&slot.client, &plan, deadline));
		let read = self.cancellable(context, slot, why, reading);
		let read = read.await;
		drop(asking);

		// What a client a reload replaced said is of a configuration that is gone
		if let Some(read) = read
			&& self.current(context, slot)
		{
			self.keep(context, slot, read, why);
		}
	}

	/// `work`, or `None` as soon as `slot`'s client is replaced, the engine stops or, for a
	/// watched ask, the last page stops watching. Dropping `work` stops what it sent.
	async fn cancellable<T>(
		&self,
		context: &Context,
		slot: &Arc<Slot>,
		why: Why,
		work: impl Future<Output = T>,
	) -> Option<T> {
		let mut watchers = context.watchers();
		let unwatched = async {
			if why == Why::Watched {
				let _ = watchers.wait_for(|count| *count == 0).await;
			} else {
				std::future::pending::<()>().await;
			}
		};

		tokio::select! {
			biased;
			() = context.closing() => None,
			() = self.superseded(context, slot) => None,
			() = unwatched => None,
			done = work => Some(done),
		}
	}

	/// Keeps what `read` said for `slot`, and tells the pages what changed. A read the client's
	/// budget stopped leaves what the client said before as it was, to be asked again.
	fn keep(&self, context: &Context, slot: &Slot, read: Said, why: Why) {
		let mut topics: Vec<String> = Vec::new();
		let read_probed = read.probed;

		{
			let mut known = lock(&slot.known);

			if let Some(transfers) = read.transfers
				&& !(throttled(transfers.as_ref().err()) && known.transfers.is_some())
			{
				let skipped = transfers.as_ref().is_err_and(unsent);
				let before = known.transfers.as_ref().map(|answer| &answer.value);

				if before != Some(&transfers) {
					topics.push(TRANSFERS.to_owned());
				}

				if before.map(Result::is_ok) != Some(transfers.is_ok()) {
					topics.push(CLIENTS.to_owned());
				}

				let taken = known.transfers.as_ref().map(|answer| answer.taken);
				known.transfers = Some(Answer::of(transfers, skipped, taken));
			}

			if let Some(status) = read.status
				&& !(status.error == Some(ErrorClass::Throttled) && known.status.is_some())
			{
				let skipped = status.error.is_some_and(|class| {
					matches!(
						class,
						ErrorClass::BreakerOpen
							| ErrorClass::Throttled
							| ErrorClass::Unsupported
							| ErrorClass::Invalid
					)
				});

				if known.status.as_ref().map(|answer| &answer.value) != Some(&status) {
					topics.push(CLIENTS.to_owned());
				}

				let taken = known.status.as_ref().map(|answer| answer.taken);
				known.status = Some(Answer::of(status, skipped, taken));
			}

			if read_probed {
				known.probed = Some(Instant::now());
			}

			// One the budget stopped is asked again as soon as there is room
			if let Some(capabilities) = read.capabilities
				&& !throttled(capabilities.as_ref().err())
			{
				known.capabilities_asked = Some(Instant::now());

				if let Ok(capabilities) = capabilities
					&& known.capabilities != Some(capabilities)
				{
					known.capabilities = Some(capabilities);
					topics.push(CLIENTS.to_owned());
				}
			}

			for (id, detail) in read.details {
				let skipped = detail.as_ref().is_err_and(unsent);
				let seen = match detail {
					Ok(detail) => Seen::Found(Arc::new(detail)),
					Err(Error::Status { code: 404, .. } | Error::Invalid(_)) => Seen::Gone,
					Err(error) => {
						// A failure keeps what the client told before
						match known.details.get(&id).map(|answer| &answer.value) {
							Some(Seen::Found(before)) => Seen::Found(Arc::clone(before)),
							_ => Seen::Failed(error),
						}
					}
				};

				if known.details.get(&id).map(|answer| &answer.value) != Some(&seen) {
					topics.push(transfer_topic(&slot.client.name, &id));
				}

				if known.details.len() >= DETAILS_KEPT
					&& !known.details.contains_key(&id)
					&& let Some(oldest) = known
						.details
						.iter()
						.min_by_key(|(_, answer)| answer.taken)
						.map(|(id, _)| id.clone())
				{
					known.details.remove(&oldest);
				}

				let taken = known.details.get(&id).map(|answer| answer.taken);
				known.details.insert(id, Answer::of(seen, skipped, taken));
			}
		}

		self.polls.inc([why.as_str()]);
		let probed = u64::from(read_probed);
		self.progress.send_modify(|progress| {
			progress.looks += 1;
			progress.probes += probed;
		});

		topics.sort();
		topics.dedup();

		if !topics.is_empty() {
			context.publish(topics.iter().map(String::as_str));
		}
	}

	/// Starts an ask of `slot`'s client that goes on after the page that started it is drawn,
	/// so its answer is there for the next page.
	fn spawn_ask(
		self: &Arc<Self>,
		context: &Context,
		slot: &Arc<Slot>,
		wants: Wants,
		why: Why,
		deadline: Instant,
		window: Duration,
	) -> tokio::task::JoinHandle<()> {
		let (poller, context, slot) = (Arc::clone(self), context.clone(), Arc::clone(slot));

		tokio::spawn(async move {
			poller
				.ask(&context, &slot, &wants, why, deadline, window)
				.await;
		})
	}

	/// What every client said, for a page drawn now: each client asked again if what it said is
	/// due. A client that answered before is shown as it did, without waiting; one that never
	/// answered is waited for until `deadline`.
	pub async fn view(self: &Arc<Self>, context: &Context, deadline: Instant) -> Look {
		let slots = self.sync(context);
		let window = window(slots.len());
		let mut first = Vec::new();

		for slot in &slots {
			let answered = lock(&slot.known).transfers.is_some();
			let asked = self.spawn_ask(
				context,
				slot,
				Wants::default(),
				Why::Viewed,
				deadline,
				window,
			);

			if !answered {
				first.push(asked);
			}
		}

		let _ = tokio::time::timeout_at(deadline + GRACE, async {
			for asked in first {
				let _ = asked.await;
			}
		})
		.await;

		Look {
			clients: slots.iter().map(|slot| ClientLook::of(slot)).collect(),
		}
	}

	/// One transfer, for its page drawn now: asked of its client if what it said is due, within
	/// the client's budget, and else as it said last.
	///
	/// # Errors
	///
	/// [`Missing`] when there is nothing to show.
	pub async fn transfer(
		self: &Arc<Self>,
		context: &Context,
		name: &str,
		id: &str,
		deadline: Instant,
	) -> Result<TransferLook, Missing> {
		let slots = self.sync(context);
		let Some(slot) = slots.iter().find(|slot| *slot.client.name == *name) else {
			return Err(Missing::NoClient);
		};

		// An id the client cannot have: not found, before anything is remembered, charged or
		// asked, however the client stands
		if !is_transfer_id(slot.client.kind, id) {
			return Err(Missing::Gone);
		}

		// A transfer the client's list did not have a moment ago is one it does not have: no
		// need to ask, and an id no client can have costs nothing
		if lock(&slot.known).transfers.as_ref().is_some_and(|answer| {
			answer.taken.elapsed() < self.tick
				&& answer
					.value
					.as_ref()
					.is_ok_and(|rows| !rows.iter().any(|row| row.id.eq_ignore_ascii_case(id)))
		}) {
			return Err(Missing::Gone);
		}

		self.remember(&slot.client.name, id);

		let wants = Wants {
			details: vec![id.to_owned()],
			details_first: true,
			probe: false,
		};
		let asked = self.spawn_ask(context, slot, wants, Why::Viewed, deadline, POLL_DEADLINE);
		let _ = tokio::time::timeout_at(deadline + GRACE, asked).await;

		let known = lock(&slot.known);
		let look = known
			.details
			.get(id)
			.map(|answer| (answer.value.clone(), answer.at));
		drop(known);

		match look {
			Some((Seen::Found(detail), at)) => Ok(TransferLook {
				client: slot.client.clone(),
				detail,
				panel: ClientLook::of(slot).panel(),
				at,
			}),
			Some((Seen::Gone, _)) => Err(Missing::Gone),
			Some((Seen::Failed(error), _)) if error.class() != ErrorClass::Throttled => {
				Err(Missing::Failed(error))
			}
			// Never told, or stopped by the budget partway
			Some((Seen::Failed(_), _)) | None => Err(Missing::Busy(
				lock(&slot.budget).wait(Instant::now(), cost(slot.client.kind, Read::Detail)),
			)),
		}
	}

	/// Remembers which transfer `client`'s `id` topic is of, for the loop to keep fresh while a
	/// page names it.
	fn remember(&self, client: &Arc<str>, id: &str) {
		let mut topics = lock(&self.topics);

		// A few hundred pages' worth: past that, the oldest are forgotten all at once, and a page
		// drawn again is remembered again
		if topics.len() >= TOPICS_KEPT {
			topics.clear();
		}

		topics.insert(
			transfer_topic(client, id),
			(Arc::clone(client), id.to_owned()),
		);
	}

	/// The transfers of `client` whose topics an open page names.
	fn watched_details(&self, watched: &[String], client: &str) -> Vec<String> {
		let topics = lock(&self.topics);

		watched
			.iter()
			.filter_map(|topic| topics.get(topic))
			.filter(|(of, _)| **of == *client)
			.map(|(_, id)| id.clone())
			.collect()
	}

	/// One turn of the loop: every client asked what is due, at most [`FAN_OUT`] at once.
	async fn round(self: &Arc<Self>, context: &Context) {
		let mut slots = self.sync(context);
		let watched = context.watched();
		let deadline = Instant::now() + POLL_DEADLINE;
		let window = window(slots.len());
		// Dropped with the turn, which stops every ask still in flight
		let mut asks = JoinSet::new();

		if !slots.is_empty() {
			let start = self.start.fetch_add(1, Ordering::Relaxed) % slots.len();
			slots.rotate_left(start);
		}

		for slot in slots {
			let wants = Wants {
				details: self.watched_details(&watched, &slot.client.name),
				details_first: false,
				probe: true,
			};
			let (poller, context) = (Arc::clone(self), context.clone());

			asks.spawn(async move {
				poller
					.ask(&context, &slot, &wants, Why::Watched, deadline, window)
					.await;
			});
			// Each ask takes its place in the queue for the [`FAN_OUT`] places in the order of
			// the turn
			tokio::task::yield_now().await;
		}

		while asks.join_next().await.is_some() {}
	}

	/// Asks the clients while a page watches, and waits without asking anything while none
	/// does. Runs until the engine stops.
	pub async fn watch(self: Arc<Self>, context: Context) {
		let mut watchers = context.watchers();

		loop {
			self.progress.send_modify(|progress| progress.idle = true);

			let watched = tokio::select! {
				biased;
				() = context.closing() => false,
				waited = watchers.wait_for(|count| *count > 0) => waited.is_ok(),
			};

			if !watched {
				break;
			}

			self.progress.send_modify(|progress| progress.idle = false);

			let turn = async {
				if context.is_on() {
					self.round(&context).await;
				}

				tokio::time::sleep(self.tick).await;
			};

			// The last page closing, or the engine stopping, ends the turn at once, with
			// whatever it was asking
			tokio::select! {
				biased;
				() = context.closing() => break,
				_ = watchers.wait_for(|count| *count == 0) => {}
				() = turn => {}
			}
		}

		self.progress.send_modify(|progress| {
			progress.idle = true;
			progress.stopped = true;
		});
	}
}
