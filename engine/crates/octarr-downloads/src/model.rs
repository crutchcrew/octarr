//! What the service's API sends: every client's transfers as one list, the clients as panels, one
//! transfer in detail. Built from the download trait's models, never from one client's.

#[cfg(test)]
mod tests;

use std::cmp::Ordering;

use octarr_core::apps::Kind;
use octarr_core::service::verdicts::TransferVerdict;
use octarr_tentacles::download::{
	Capabilities, ClientStatus, Connectability, FilePriority, Peer, Tracker, TrackerStatus,
	Transfer, TransferDetail, TransferFile, TransferState,
};
use octarr_tentacles::http::{Error, ErrorClass};
use octarr_tentacles::time::Timestamp;
use serde::{Deserialize, Serialize};

use crate::redact;

/// The most transfers one page of the list holds.
pub const MAX_PER_PAGE: usize = 200;

/// How many transfers a page holds when the query does not say.
pub const PER_PAGE: usize = 50;

/// What a transfer is doing, in octarr's words: the same for every client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "downloads-transfers.ts"))]
pub enum DownloadState {
	Downloading,
	Metadata,
	Queued,
	Stalled,
	Checking,
	Moving,
	Paused,
	Seeding,
	Completed,
	Error,
	MissingFiles,
	Unknown,
}

impl DownloadState {
	/// Every state, in the order the page lists them.
	pub const ALL: [Self; 12] = [
		Self::Downloading,
		Self::Metadata,
		Self::Queued,
		Self::Stalled,
		Self::Checking,
		Self::Moving,
		Self::Paused,
		Self::Seeding,
		Self::Completed,
		Self::Error,
		Self::MissingFiles,
		Self::Unknown,
	];

	/// The state as the API writes it.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Downloading => "downloading",
			Self::Metadata => "metadata",
			Self::Queued => "queued",
			Self::Stalled => "stalled",
			Self::Checking => "checking",
			Self::Moving => "moving",
			Self::Paused => "paused",
			Self::Seeding => "seeding",
			Self::Completed => "completed",
			Self::Error => "error",
			Self::MissingFiles => "missing_files",
			Self::Unknown => "unknown",
		}
	}

	/// The state the API writes as `text`.
	#[must_use]
	pub fn parse(text: &str) -> Option<Self> {
		Self::ALL.into_iter().find(|state| state.as_str() == text)
	}

	/// Whether a transfer in this state still has work to do before it is done.
	#[must_use]
	pub const fn is_active(self) -> bool {
		matches!(
			self,
			Self::Downloading | Self::Metadata | Self::Queued | Self::Checking | Self::Moving
		)
	}

	/// Whether a transfer in this state wants a look from someone.
	#[must_use]
	pub const fn is_troubled(self) -> bool {
		matches!(self, Self::Stalled | Self::Error | Self::MissingFiles)
	}
}

impl From<TransferState> for DownloadState {
	fn from(state: TransferState) -> Self {
		match state {
			TransferState::Queued => Self::Queued,
			TransferState::Metadata => Self::Metadata,
			TransferState::Downloading => Self::Downloading,
			TransferState::Stalled => Self::Stalled,
			TransferState::Checking => Self::Checking,
			TransferState::Moving => Self::Moving,
			TransferState::Paused => Self::Paused,
			TransferState::Seeding => Self::Seeding,
			TransferState::Completed => Self::Completed,
			TransferState::Error => Self::Error,
			TransferState::MissingFiles => Self::MissingFiles,
			TransferState::Unknown => Self::Unknown,
		}
	}
}

/// How many transfers are in one state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "downloads-transfers.ts"))]
pub struct StateCount {
	pub state: DownloadState,
	pub count: usize,
}

/// One transfer of one client, in the list.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "downloads-transfers.ts"))]
pub struct TransferRow {
	/// The name of the client that holds it, as the configuration calls it.
	pub client: String,
	pub client_kind: Kind,
	/// The client's own id for it: only meaningful together with `client`.
	pub id: String,
	pub name: String,
	pub state: DownloadState,
	/// The client's own name for the state.
	pub raw_state: String,
	/// From 0 to 1.
	pub progress: f64,
	/// Bytes chosen for download.
	pub size: u64,
	pub downloaded: u64,
	pub uploaded: u64,
	/// Bytes per second.
	pub download_speed: u64,
	/// Bytes per second.
	pub upload_speed: u64,
	/// Seconds left, when the client can tell.
	pub eta_seconds: Option<u64>,
	pub seeds: Option<u32>,
	pub peers: Option<u32>,
	pub ratio: Option<f64>,
	pub category: Option<String>,
	pub save_path: Option<String>,
	/// Unix milliseconds.
	pub added_at: Option<i64>,
	/// Unix milliseconds.
	pub completed_at: Option<i64>,
	pub private: Option<bool>,
	pub queue_position: Option<u32>,
	pub forced: Option<bool>,
}

fn millis(at: Option<Timestamp>) -> Option<i64> {
	at.map(Timestamp::as_millisecond)
}

impl TransferRow {
	/// `transfer` of the client `client` of `kind`.
	#[must_use]
	pub fn new(client: &str, kind: Kind, transfer: &Transfer) -> Self {
		Self {
			client: client.to_owned(),
			client_kind: kind,
			id: transfer.id.as_str().to_owned(),
			name: transfer.name.clone(),
			state: transfer.state.into(),
			raw_state: transfer.raw_state.clone(),
			progress: transfer.progress.clamp(0.0, 1.0),
			size: transfer.size,
			downloaded: transfer.downloaded,
			uploaded: transfer.uploaded,
			download_speed: transfer.download_speed,
			upload_speed: transfer.upload_speed,
			eta_seconds: transfer.eta.map(|eta| eta.as_secs()),
			seeds: transfer.seeds,
			peers: transfer.peers,
			ratio: transfer.ratio.filter(|ratio| ratio.is_finite()),
			category: transfer
				.category
				.clone()
				.filter(|category| !category.is_empty()),
			save_path: transfer.save_path.clone(),
			added_at: millis(transfer.added),
			completed_at: millis(transfer.completed),
			private: transfer.private,
			queue_position: transfer.queue_position,
			forced: transfer.forced,
		}
	}
}

/// What a client can do, as the page offers it. Nothing is offered yet: the list is read-only,
/// and these say what a later version may offer for each client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "downloads-transfers.ts"))]
#[expect(
	clippy::struct_excessive_bools,
	reason = "each flag is one independent thing a client can or cannot do"
)]
pub struct ClientCapabilities {
	pub reorder: bool,
	pub force_start: bool,
	pub sequential: bool,
	pub file_priority: bool,
	pub categories: bool,
	pub speed_limits: bool,
	pub add_magnet: bool,
	pub add_torrent_file: bool,
	pub add_nzb: bool,
}

impl From<Capabilities> for ClientCapabilities {
	fn from(can: Capabilities) -> Self {
		Self {
			reorder: can.reorder,
			force_start: can.force_start,
			sequential: can.sequential,
			file_priority: can.file_priority,
			categories: can.categories,
			speed_limits: can.speed_limits,
			add_magnet: can.add_magnet,
			add_torrent_file: can.add_torrent_file,
			add_nzb: can.add_nzb,
		}
	}
}

/// How a client is doing, in one word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "downloads-transfers.ts"))]
pub enum ClientHealth {
	/// It answered every question.
	Ok,
	/// It answered, and refused or failed: a credential it took for wrong, an error of its own,
	/// an answer octarr cannot read.
	Degraded,
	/// It could not be reached in time.
	Unreachable,
	/// It was not asked yet: no page needed it since octarr started.
	Unknown,
}

/// Whether peers reach the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "downloads-transfers.ts"))]
pub enum Reachability {
	Connectable,
	Firewalled,
	Disconnected,
}

impl From<Connectability> for Reachability {
	fn from(connectability: Connectability) -> Self {
		match connectability {
			Connectability::Connectable => Self::Connectable,
			Connectability::Firewalled => Self::Firewalled,
			Connectability::Disconnected => Self::Disconnected,
		}
	}
}

/// One client as a whole: whether it answers, and what it says about itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "downloads-transfers.ts"))]
pub struct ClientPanel {
	pub name: String,
	pub kind: Kind,
	pub health: ClientHealth,
	/// Why it is not `ok`, in a sentence a page can show.
	pub problem: Option<String>,
	pub version: Option<String>,
	/// Bytes per second.
	pub download_speed: Option<u64>,
	/// Bytes per second.
	pub upload_speed: Option<u64>,
	/// Bytes per second; `None` is no limit.
	pub download_limit: Option<u64>,
	/// Bytes per second; `None` is no limit.
	pub upload_limit: Option<u64>,
	pub alternative_speeds: Option<bool>,
	/// Bytes free where the client saves by default.
	pub free_space: Option<u64>,
	pub listen_port: Option<u16>,
	/// `None` is any interface, or a client that does not say.
	pub bound_interface: Option<String>,
	pub connectability: Option<Reachability>,
	/// Its transfers, when it listed them.
	pub transfers: Option<usize>,
	/// Its transfers by state, every state with at least one.
	pub counts: Vec<StateCount>,
	/// What it can do, when it said.
	pub capabilities: Option<ClientCapabilities>,
}

/// What a client asked as much as it may be in a minute was not asked.
const THROTTLED: &str = "It was asked as much as it may be in a minute; octarr asks again soon.";

/// A sentence for what went wrong asking a client.
#[must_use]
pub fn problem_of(error: &Error) -> String {
	match error {
		Error::Timeout => "It did not answer in time.".to_owned(),
		Error::Reset(_) => "The connection broke before it answered.".to_owned(),
		Error::Connect(_) => "It cannot be reached.".to_owned(),
		Error::Auth { code } => format!("It refused octarr's credential ({code})."),
		Error::Status { code, .. } => format!("It answered with an error ({code})."),
		Error::Decode(_) => "It answered with something octarr cannot read.".to_owned(),
		Error::BreakerOpen { .. } => {
			"It failed too often lately, so octarr waits before asking again.".to_owned()
		}
		Error::Throttled { .. } => THROTTLED.to_owned(),
		Error::Unsupported(_) | Error::Invalid(_) => "octarr could not ask it.".to_owned(),
	}
}

/// A sentence for an error of which only the class is left.
fn problem_of_class(class: ErrorClass) -> String {
	match class {
		ErrorClass::Timeout => "It did not answer in time.",
		ErrorClass::Reset => "The connection broke before it answered.",
		ErrorClass::Connect => "It cannot be reached.",
		ErrorClass::Auth => "It refused octarr's credential.",
		ErrorClass::Status => "It answered with an error.",
		ErrorClass::Decode => "It answered with something octarr cannot read.",
		ErrorClass::BreakerOpen => {
			"It failed too often lately, so octarr waits before asking again."
		}
		ErrorClass::Throttled => THROTTLED,
		ErrorClass::Unsupported | ErrorClass::Invalid => "octarr could not ask it.",
	}
	.to_owned()
}

/// Whether an error means the client was not reached at all, rather than reached and refusing.
const fn unreached(class: ErrorClass) -> bool {
	matches!(
		class,
		ErrorClass::Timeout | ErrorClass::Connect | ErrorClass::Reset | ErrorClass::BreakerOpen
	)
}

/// Every state with at least one of `rows`, in [`DownloadState::ALL`]'s order.
#[must_use]
pub fn counts<'a>(rows: impl IntoIterator<Item = &'a TransferRow>) -> Vec<StateCount> {
	let mut by = [0_usize; DownloadState::ALL.len()];

	for row in rows {
		if let Some(slot) = DownloadState::ALL
			.iter()
			.position(|state| *state == row.state)
			.and_then(|index| by.get_mut(index))
		{
			*slot += 1;
		}
	}

	DownloadState::ALL
		.into_iter()
		.zip(by)
		.filter(|(_, count)| *count > 0)
		.map(|(state, count)| StateCount { state, count })
		.collect()
}

impl ClientPanel {
	/// The panel of the client `name` of `kind`, from what it said when it was asked last.
	#[must_use]
	pub fn new(
		name: &str,
		kind: Kind,
		status: Option<&ClientStatus>,
		transfers: Option<Result<&[TransferRow], &Error>>,
		capabilities: Option<Capabilities>,
	) -> Self {
		let Some(transfers) = transfers else {
			return Self::unasked(name, kind, status, capabilities);
		};
		let (health, problem) = match (&transfers, status.and_then(|status| status.error)) {
			(Err(error), _) if unreached(error.class()) => {
				(ClientHealth::Unreachable, Some(problem_of(error)))
			}
			(Err(error), _) => (ClientHealth::Degraded, Some(problem_of(error))),
			(Ok(_), Some(class)) if unreached(class) => {
				(ClientHealth::Unreachable, Some(problem_of_class(class)))
			}
			(Ok(_), Some(class)) => (ClientHealth::Degraded, Some(problem_of_class(class))),
			(Ok(_), None) => (ClientHealth::Ok, None),
		};
		let rows = transfers.ok();

		Self {
			health,
			problem,
			transfers: rows.map(<[TransferRow]>::len),
			counts: rows.map_or_default(counts),
			..Self::unasked(name, kind, status, capabilities)
		}
	}

	/// The panel of a client whose transfers were not asked for yet: what its state says, if
	/// that was.
	fn unasked(
		name: &str,
		kind: Kind,
		status: Option<&ClientStatus>,
		capabilities: Option<Capabilities>,
	) -> Self {
		Self {
			name: name.to_owned(),
			kind,
			health: ClientHealth::Unknown,
			problem: None,
			version: status.and_then(|status| status.version.clone()),
			download_speed: status.and_then(|status| status.download_speed),
			upload_speed: status.and_then(|status| status.upload_speed),
			download_limit: status.and_then(|status| status.download_limit),
			upload_limit: status.and_then(|status| status.upload_limit),
			alternative_speeds: status.and_then(|status| status.alternative_speeds),
			free_space: status.and_then(|status| status.free_space),
			listen_port: status.and_then(|status| status.listen_port),
			bound_interface: status.and_then(|status| status.bound_interface.clone()),
			connectability: status
				.and_then(|status| status.connectability)
				.map(Reachability::from),
			transfers: None,
			counts: Vec::new(),
			capabilities: capabilities.map(ClientCapabilities::from),
		}
	}
}

/// What the list is sorted by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "downloads-transfers.ts"))]
pub enum SortKey {
	#[default]
	Name,
	Client,
	State,
	Progress,
	Size,
	Down,
	Up,
	Eta,
	Ratio,
	Added,
}

/// Which way the list is sorted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "downloads-transfers.ts"))]
pub enum SortDirection {
	#[default]
	Asc,
	Desc,
}

/// What the list asks for, as the query of `GET /api/v1/downloads/transfers` has it. Anything it
/// cannot read is left at its default rather than refused: the query comes from a page's
/// address, which a person may have typed.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
pub struct RawQuery {
	pub reference: Option<String>,
	pub state: Option<String>,
	pub client: Option<String>,
	pub q: Option<String>,
	pub sort: Option<String>,
	pub dir: Option<String>,
	pub page: Option<String>,
	pub per: Option<String>,
}

/// The list's query, read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "downloads-transfers.ts"))]
pub struct ListQuery {
	pub reference: Option<String>,
	pub state: Option<DownloadState>,
	pub client: Option<String>,
	/// Words every transfer shown has in its name, category, save path or client.
	pub search: Option<String>,
	pub sort: SortKey,
	pub dir: SortDirection,
	/// From 1.
	pub page: usize,
	pub per_page: usize,
}

fn word<T: for<'de> Deserialize<'de>>(text: Option<&str>) -> Option<T> {
	let text = text?.trim();

	serde_json::from_value(serde_json::Value::String(text.to_owned())).ok()
}

fn some_text(text: Option<String>) -> Option<String> {
	text.map(|text| text.trim().to_owned())
		.filter(|text| !text.is_empty())
}

impl From<RawQuery> for ListQuery {
	fn from(raw: RawQuery) -> Self {
		let number = |text: Option<&str>| text.and_then(|text| text.trim().parse::<usize>().ok());

		Self {
			reference: some_text(raw.reference),
			state: raw
				.state
				.as_deref()
				.and_then(|state| DownloadState::parse(state.trim())),
			client: some_text(raw.client),
			search: some_text(raw.q).map(|search| search.chars().take(200).collect()),
			sort: word(raw.sort.as_deref()).unwrap_or_default(),
			dir: word(raw.dir.as_deref()).unwrap_or_default(),
			page: number(raw.page.as_deref()).unwrap_or(1).max(1),
			per_page: number(raw.per.as_deref())
				.unwrap_or(PER_PAGE)
				.clamp(1, MAX_PER_PAGE),
		}
	}
}

impl ListQuery {
	/// Whether `row` is one the query asks for, the state aside.
	fn matches_but_state(&self, row: &TransferRow) -> bool {
		if self.reference.as_ref().is_some_and(|reference| {
			*reference != octarr_tentacles::download::transfer_reference(&row.client, &row.id)
		}) {
			return false;
		}

		if self
			.client
			.as_ref()
			.is_some_and(|client| *client != row.client)
		{
			return false;
		}

		let Some(search) = &self.search else {
			return true;
		};
		let haystack = [
			Some(row.name.as_str()),
			row.category.as_deref(),
			row.save_path.as_deref(),
			Some(row.client.as_str()),
		]
		.into_iter()
		.flatten()
		.collect::<Vec<_>>()
		.join("\n")
		.to_lowercase();

		search
			.to_lowercase()
			.split_whitespace()
			.all(|word| haystack.contains(word))
	}

	/// How `a` and `b` compare by the query's sort. Ties go by name, then client and id, so the
	/// order never changes between two looks at the same transfers.
	fn compare(&self, a: &TransferRow, b: &TransferRow) -> Ordering {
		fn none_last<T: PartialOrd>(a: Option<T>, b: Option<T>) -> Ordering {
			match (a, b) {
				(Some(a), Some(b)) => a.partial_cmp(&b).unwrap_or(Ordering::Equal),
				(Some(_), None) => Ordering::Less,
				(None, Some(_)) => Ordering::Greater,
				(None, None) => Ordering::Equal,
			}
		}

		let by = match self.sort {
			SortKey::Name => Ordering::Equal,
			SortKey::Client => a.client.cmp(&b.client),
			SortKey::State => a.state.cmp(&b.state),
			SortKey::Progress => a.progress.total_cmp(&b.progress),
			SortKey::Size => a.size.cmp(&b.size),
			SortKey::Down => a.download_speed.cmp(&b.download_speed),
			SortKey::Up => a.upload_speed.cmp(&b.upload_speed),
			SortKey::Eta => none_last(a.eta_seconds, b.eta_seconds),
			SortKey::Ratio => none_last(a.ratio, b.ratio),
			SortKey::Added => none_last(a.added_at, b.added_at),
		};
		let by = match self.dir {
			SortDirection::Asc => by,
			SortDirection::Desc => by.reverse(),
		};
		let name = natural(&a.name, &b.name);
		let name = if self.sort == SortKey::Name && self.dir == SortDirection::Desc {
			name.reverse()
		} else {
			name
		};

		by.then(name)
			.then_with(|| a.client.cmp(&b.client))
			.then_with(|| a.id.cmp(&b.id))
	}
}

/// How two names compare as a person reads them: case aside, and a run of digits as the number
/// it writes, so "Part 2" comes before "Part 10".
#[must_use]
pub fn natural(a: &str, b: &str) -> Ordering {
	let (a, b) = (a.to_lowercase(), b.to_lowercase());
	let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());

	loop {
		match (a.peek().copied(), b.peek().copied()) {
			(None, None) => return Ordering::Equal,
			(None, Some(_)) => return Ordering::Less,
			(Some(_), None) => return Ordering::Greater,
			(Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
				let take = |chars: &mut std::iter::Peekable<std::str::Chars<'_>>| {
					let mut digits = String::new();

					while let Some(digit) = chars.next_if(char::is_ascii_digit) {
						digits.push(digit);
					}

					digits
				};
				let (x, y) = (take(&mut a), take(&mut b));
				let (x, y) = (x.trim_start_matches('0'), y.trim_start_matches('0'));
				let by = x.len().cmp(&y.len()).then_with(|| x.cmp(y));

				if by != Ordering::Equal {
					return by;
				}
			}
			(Some(x), Some(y)) => {
				if x != y {
					return x.cmp(&y);
				}

				a.next();
				b.next();
			}
		}
	}
}

/// One page of the list.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "downloads-transfers.ts"))]
pub struct TransfersAnswer {
	/// The query as it was read.
	pub query: ListQuery,
	/// The transfers of this page.
	pub transfers: Vec<TransferRow>,
	/// Every transfer of every client that listed them.
	pub total: usize,
	/// The transfers the query asks for, over every page.
	pub matched: usize,
	pub pages: usize,
	/// Every transfer the query's client and search ask for, by state, whatever the state asked
	/// for: what each state filter would show.
	pub counts: Vec<StateCount>,
	/// Every client, in name order.
	pub clients: Vec<ClientPanel>,
	/// Bytes per second, every client together.
	pub download_speed: u64,
	/// Bytes per second, every client together.
	pub upload_speed: u64,
	/// When the newest list came, in Unix milliseconds; `null` before any client was asked.
	pub polled_at: Option<i64>,
	/// What other services say about the transfers of this page, such as healer's verdict, by
	/// the transfer's id in lower case. Empty when no service keeps verdicts.
	pub verdicts: Vec<TransferVerdict>,
}

/// The page of `rows` that `query` asks for. `rows` is every transfer of every client.
#[must_use]
pub fn page(
	query: ListQuery,
	rows: &[TransferRow],
	clients: Vec<ClientPanel>,
	polled_at: Option<i64>,
) -> TransfersAnswer {
	let candidates: Vec<&TransferRow> = rows
		.iter()
		.filter(|row| query.matches_but_state(row))
		.collect();
	let state_counts = counts(candidates.iter().copied());
	let mut matched: Vec<&TransferRow> = candidates
		.into_iter()
		.filter(|row| query.state.is_none_or(|state| row.state == state))
		.collect();
	matched.sort_by(|a, b| query.compare(a, b));

	let pages = matched.len().div_ceil(query.per_page).max(1);
	let query = ListQuery {
		page: query.page.min(pages),
		..query
	};
	let transfers = matched
		.iter()
		.skip((query.page - 1) * query.per_page)
		.take(query.per_page)
		.map(|row| (*row).clone())
		.collect();

	TransfersAnswer {
		total: rows.len(),
		matched: matched.len(),
		pages,
		counts: state_counts,
		download_speed: clients
			.iter()
			.filter_map(|client| client.download_speed)
			.sum(),
		upload_speed: clients
			.iter()
			.filter_map(|client| client.upload_speed)
			.sum(),
		clients,
		transfers,
		query,
		polled_at,
		verdicts: Vec::new(),
	}
}

/// How much the client wants one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "downloads-transfer.ts"))]
pub enum FileWant {
	Skip,
	Normal,
	High,
	Maximum,
	Unknown,
}

impl From<FilePriority> for FileWant {
	fn from(priority: FilePriority) -> Self {
		match priority {
			FilePriority::Skip => Self::Skip,
			FilePriority::Normal => Self::Normal,
			FilePriority::High => Self::High,
			FilePriority::Maximum => Self::Maximum,
			FilePriority::Unknown(_) => Self::Unknown,
		}
	}
}

/// One file of a transfer.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "downloads-transfer.ts"))]
pub struct FileRow {
	pub index: u32,
	pub name: String,
	pub size: u64,
	pub progress: f64,
	pub priority: FileWant,
}

impl From<&TransferFile> for FileRow {
	fn from(file: &TransferFile) -> Self {
		Self {
			index: file.index,
			name: file.name.clone(),
			size: file.size,
			progress: file.progress.clamp(0.0, 1.0),
			priority: file.priority.into(),
		}
	}
}

/// What a tracker last told the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "downloads-transfer.ts"))]
pub enum TrackerState {
	Disabled,
	NotContacted,
	Working,
	Updating,
	NotWorking,
	Error,
	Unreachable,
	Unknown,
}

impl From<TrackerStatus> for TrackerState {
	fn from(status: TrackerStatus) -> Self {
		match status {
			TrackerStatus::Disabled => Self::Disabled,
			TrackerStatus::NotContacted => Self::NotContacted,
			TrackerStatus::Working => Self::Working,
			TrackerStatus::Updating => Self::Updating,
			TrackerStatus::NotWorking => Self::NotWorking,
			TrackerStatus::Error => Self::Error,
			TrackerStatus::Unreachable => Self::Unreachable,
			TrackerStatus::Unknown(_) => Self::Unknown,
		}
	}
}

/// One tracker of a transfer. Its address and its message are cut down before they get here
/// ([`crate::redact`]): a private tracker's key never reaches the API or a page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "downloads-transfer.ts"))]
pub struct TrackerRow {
	pub url: String,
	pub status: TrackerState,
	pub tier: Option<u32>,
	pub message: String,
	pub seeds: Option<u32>,
	pub peers: Option<u32>,
}

impl From<&Tracker> for TrackerRow {
	fn from(tracker: &Tracker) -> Self {
		Self {
			url: redact::tracker_url(&tracker.url),
			status: tracker.status.into(),
			tier: tracker.tier,
			message: redact::tracker_message(&tracker.message, &tracker.url),
			seeds: tracker.seeds,
			peers: tracker.peers,
		}
	}
}

/// One peer of a transfer.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "downloads-transfer.ts"))]
pub struct PeerRow {
	pub address: String,
	pub client: String,
	pub progress: f64,
	pub download_speed: u64,
	pub upload_speed: u64,
	pub flags: String,
}

impl From<&Peer> for PeerRow {
	fn from(peer: &Peer) -> Self {
		Self {
			address: peer.address.clone(),
			client: peer.client.clone(),
			progress: peer.progress.clamp(0.0, 1.0),
			download_speed: peer.download_speed,
			upload_speed: peer.upload_speed,
			flags: peer.flags.clone(),
		}
	}
}

/// What `GET /api/v1/downloads/transfers/<client>/<id>` answers: one transfer with everything
/// its client knows about it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "downloads-transfer.ts"))]
pub struct TransferAnswer {
	pub transfer: TransferRow,
	/// Empty while a magnet link's metadata is not there yet.
	pub files: Vec<FileRow>,
	/// `None` where the client has no trackers to tell.
	pub trackers: Option<Vec<TrackerRow>>,
	/// `None` where the client has no peers to tell.
	pub peers: Option<Vec<PeerRow>>,
	/// The client's panel, as it said last.
	pub client: Option<ClientPanel>,
	/// When the client was asked, in Unix milliseconds.
	pub fetched_at: i64,
	/// The topic the service publishes when this transfer's details change, or it is gone: what
	/// its page watches.
	pub topic: String,
	/// What other services say about it, such as healer's verdict. Empty when none does.
	pub verdicts: Vec<TransferVerdict>,
}

impl TransferAnswer {
	/// The answer for `detail` of the client `client` of `kind`, whose page watches `topic`.
	#[must_use]
	pub fn new(
		client: &str,
		kind: Kind,
		detail: &TransferDetail,
		panel: Option<ClientPanel>,
		fetched_at: i64,
		topic: String,
	) -> Self {
		Self {
			transfer: TransferRow::new(client, kind, &detail.transfer),
			files: detail.files.iter().map(FileRow::from).collect(),
			trackers: detail
				.trackers
				.as_ref()
				.map(|trackers| trackers.iter().map(TrackerRow::from).collect()),
			peers: detail
				.peers
				.as_ref()
				.map(|peers| peers.iter().map(PeerRow::from).collect()),
			client: panel,
			fetched_at,
			topic,
			verdicts: Vec::new(),
		}
	}
}
