//! What the downloads service may change in a download client. Each change is an action the
//! kernel admits, with one playbook per kind of change, each aimed at one transfer of one client.
//!
//! A page, a script with a token and a playbook of another service all propose these the same
//! way, as `{"service": "downloads", "items": [...]}`, one item per transfer. The kernel writes
//! each one down before the call, mints the one permit it is sent with, and calls the handler
//! here to read the client before and after. Nothing here takes a list, a pattern or "all".
//!
//! Every proposal names the client in its params: `{"client": "<name>"}`, as the configuration
//! names it. The permit is bound to that client, so a call can't reach another one.

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use octarr_core::actions::{
	ActionError, Class, Handler, HandlerError, Planned, Playbook, PreCheck, Replaced, Replacement,
	Target, Verified, WritePermit,
};
use octarr_core::service::{BoxFuture, Context};
use octarr_tentacles::Instant;
use octarr_tentacles::download::{
	AddOptions, Capabilities, QueueMove, TORRENT_FILE, TRANSFER, Transfer, TransferId,
	TransferState, operation, parse_magnet, torrent_file_target,
};
use octarr_tentacles::http::Error;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::model::problem_of;
use crate::poll::{self, Client, TRANSFERS, transfer_topic};
use crate::torrent;

/// The playbooks, by the names a proposal gives them.
pub mod playbook {
	pub const PAUSE: &str = "pause";
	pub const RESUME: &str = "resume";
	pub const REMOVE_KEEPING_DATA: &str = "remove-keeping-data";
	pub const REMOVE_WITH_DATA: &str = "remove-with-data";
	pub const RECHECK: &str = "recheck";
	pub const REORDER: &str = "reorder";
	pub const FORCE_START: &str = "force-start";
	pub const SET_CATEGORY: &str = "set-category";
	pub const ADD_MAGNET: &str = "add-magnet";
	pub const ADD_TORRENT_FILE: &str = "add-torrent-file";
}

/// How long one read or call of a client may take.
const CALL_DEADLINE: Duration = Duration::from_secs(20);

/// How often a read-back looks again for a change a client has not shown yet, and how long it
/// waits between two looks: a client applies some changes a moment after it answered.
const READ_BACK_TRIES: u32 = 3;
const READ_BACK_GAP: Duration = Duration::from_millis(500);

/// The most torrent files kept waiting for their action at once, and the largest one taken: as
/// much as the front door lets a request body hold, so no file the route takes is one it drops.
pub const STAGED_MAX: usize = 16;
pub const STAGED_FILE_MAX: usize = 256 * 1024;

/// How long a torrent file waits for its action. One nobody added by then is dropped, so files
/// sent and never added don't fill the room for the next ones.
pub const STAGED_TTL: Duration = Duration::from_mins(15);

/// What one kind of change does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
	Pause,
	Resume,
	RemoveKeepingData,
	RemoveWithData,
	Recheck,
	Reorder,
	ForceStart,
	SetCategory,
	AddMagnet,
	AddTorrentFile,
}

/// Torrent files sent ahead of the action that adds them, by the digest that action names. A
/// file is taken once its action read back the transfer it added, or dropped once it waited
/// [`STAGED_TTL`].
#[derive(Debug, Clone, Default)]
pub struct Staged(Arc<Mutex<BTreeMap<String, Waiting>>>);

/// One torrent file waiting for its action.
#[derive(Debug, Clone)]
struct Waiting {
	file: Vec<u8>,
	info_hash: String,
	until: tokio::time::Instant,
}

/// What a kept torrent file's action names: the file's digest as its target, and the info-hash
/// as its `infoHash`, which the read-back finds the added transfer by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedFile {
	pub target: Target,
	pub info_hash: String,
}

/// Why a torrent file was not kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageRefusal {
	Empty,
	TooLarge,
	NotATorrent,
	Full,
}

impl StageRefusal {
	/// Words for the answer.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Empty => "The torrent file is empty.",
			Self::TooLarge => "The torrent file is larger than octarr takes.",
			Self::NotATorrent => {
				"That is not a torrent file: it holds no metainfo with an info dictionary."
			}
			Self::Full => "Too many torrent files wait for their action: add those first.",
		}
	}
}

impl Staged {
	/// The files still waiting: one that waited its time is dropped first.
	fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Waiting>> {
		let mut staged = self.0.lock().unwrap_or_else(PoisonError::into_inner);
		let now = tokio::time::Instant::now();

		staged.retain(|_, waiting| waiting.until > now);
		staged
	}

	/// Keeps `file` for the action that adds it, and says what that action names. Sending the
	/// same file again gives it its full time again.
	///
	/// # Errors
	///
	/// [`StageRefusal`] for an empty or oversized file, one that is no torrent, or when too many
	/// wait.
	pub fn stage(&self, file: Vec<u8>) -> Result<StagedFile, StageRefusal> {
		if file.len() > STAGED_FILE_MAX {
			return Err(StageRefusal::TooLarge);
		}

		let target = torrent_file_target(&file).ok_or(StageRefusal::Empty)?;
		let info_hash = torrent::read(&file)
			.map_err(|_| StageRefusal::NotATorrent)?
			.info_hash;
		let mut staged = self.lock();

		if !staged.contains_key(&target.id) && staged.len() >= STAGED_MAX {
			return Err(StageRefusal::Full);
		}

		staged.insert(
			target.id.clone(),
			Waiting {
				file,
				info_hash: info_hash.clone(),
				until: tokio::time::Instant::now() + STAGED_TTL,
			},
		);
		Ok(StagedFile { target, info_hash })
	}

	/// The file of `digest` and its info-hash.
	fn get(&self, digest: &str) -> Option<(Vec<u8>, String)> {
		self.lock()
			.get(digest)
			.map(|waiting| (waiting.file.clone(), waiting.info_hash.clone()))
	}

	fn take(&self, digest: &str) {
		self.lock().remove(digest);
	}
}

/// What a proposal of these playbooks says beside its target.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Params {
	/// The client, as the configuration names it.
	client: String,
	/// Where a reorder moves the transfer: `top`, `up`, `down` or `bottom`.
	#[serde(default)]
	to: Option<String>,
	/// The place in the queue the proposer saw the transfer at. A move up or down names it: the
	/// read-back compares with it, also after a restart, and a transfer that moved since is not
	/// moved again.
	#[serde(default)]
	from: Option<u32>,
	/// Whether a force start starts the transfer past the queue, or puts it back under it.
	#[serde(default)]
	forced: Option<bool>,
	/// The category to set, or to add into. Empty for none.
	#[serde(default)]
	category: Option<String>,
	/// The magnet link to add.
	#[serde(default)]
	link: Option<String>,
	/// Whether an addition is added stopped.
	#[serde(default)]
	paused: Option<bool>,
	/// The info-hash of the torrent file an addition adds, as `POST /files` answered it: the
	/// read-back finds the added transfer by it, also after a restart.
	#[serde(default)]
	info_hash: Option<String>,
}

impl Params {
	fn of(action: &Planned) -> Result<Self, HandlerError> {
		serde_json::from_value(action.params.clone())
			.map_err(|_| HandlerError::not_sent("the action's params don't fit this playbook"))
	}
}

/// A transfer and the ends of its client's queue, read together.
struct Snapshot {
	transfer: Option<Transfer>,
	ends: Option<(u32, u32)>,
}

fn queue_move(to: Option<&str>) -> Option<QueueMove> {
	match to? {
		"top" => Some(QueueMove::Top),
		"up" => Some(QueueMove::Up),
		"down" => Some(QueueMove::Down),
		"bottom" => Some(QueueMove::Bottom),
		_ => None,
	}
}

/// What went wrong with a client, in words that never quote it. A request that certainly never
/// left is said to be so, so the kernel fails the row instead of reading it back.
fn failed(error: &Error) -> HandlerError {
	let words = match error {
		Error::Unsupported(what) | Error::Invalid(what) => {
			format!("The client was not asked: {what}.")
		}
		other => problem_of(other),
	};

	match error {
		Error::Unsupported(_)
		| Error::Invalid(_)
		| Error::BreakerOpen { .. }
		| Error::Throttled { .. }
		| Error::Connect(_) => HandlerError::not_sent(words),
		_ => HandlerError::new(words),
	}
}

/// Whether a transfer is stopped: paused before it finished, or finished and stopped.
const fn stopped(state: TransferState) -> bool {
	matches!(state, TransferState::Paused | TransferState::Completed)
}

/// The handler of one playbook.
struct Act {
	op: Op,
	context: Context,
	staged: Staged,
	poller: Option<Arc<poll::Poller>>,
}

impl Act {
	fn new(op: Op, context: &Context, staged: &Staged, poller: Option<&Arc<poll::Poller>>) -> Self {
		Self {
			op,
			context: context.clone(),
			staged: staged.clone(),
			poller: poller.cloned(),
		}
	}

	fn deadline() -> Instant {
		Instant::now() + CALL_DEADLINE
	}

	/// The client the action names, as configured now.
	fn client(&self, params: &Params) -> Result<Client, HandlerError> {
		poll::clients(&self.context.latest_apps())
			.into_iter()
			.find(|client| *client.name == *params.client)
			.ok_or_else(|| {
				HandlerError::not_sent(format!("No download client is called {}.", params.client))
			})
	}

	/// The transfer `id` of `client`, or `None` when the client does not have it.
	async fn transfer(client: &Client, id: &str) -> Result<Option<Transfer>, HandlerError> {
		Self::find(client, |found| found.eq_ignore_ascii_case(id)).await
	}

	/// The transfer `id` of `client`, and the first and the last place in its queue, all from
	/// one listing as it reads now: a place and the ends it is judged against must be of the
	/// same moment. One client counts places from 0, another from 1.
	async fn snapshot(client: &Client, id: &str) -> Result<Snapshot, HandlerError> {
		let transfers = Self::listing(client).await?;
		let places = transfers
			.iter()
			.filter_map(|transfer| transfer.queue_position);
		let ends = places.clone().min().zip(places.max());
		let transfer = transfers
			.into_iter()
			.find(|transfer| transfer.id.as_str().eq_ignore_ascii_case(id));

		Ok(Snapshot { transfer, ends })
	}

	/// The transfer of the torrent `info_hash`, as the client names it.
	async fn transfer_of_torrent(
		client: &Client,
		info_hash: &str,
	) -> Result<Option<Transfer>, HandlerError> {
		Self::find(client, |found| torrent::names(info_hash, found)).await
	}

	/// The transfer `is` names, from the client's list as it reads now: a pre-check and a
	/// read-back judge what is there, never a copy kept from before the call.
	async fn find(
		client: &Client,
		is: impl Fn(&str) -> bool,
	) -> Result<Option<Transfer>, HandlerError> {
		Ok(Self::listing(client)
			.await?
			.into_iter()
			.find(|transfer| is(transfer.id.as_str())))
	}

	/// The client's list as it reads now, never a copy kept.
	async fn listing(client: &Client) -> Result<Vec<Transfer>, HandlerError> {
		client
			.client
			.list_now(Self::deadline())
			.await
			.map_err(|error| failed(&error))
	}

	async fn capabilities(client: &Client) -> Result<Capabilities, HandlerError> {
		client
			.client
			.capabilities(Self::deadline())
			.await
			.map_err(|error| failed(&error))
	}

	/// Whether `client` can do what this playbook asks of it.
	fn can(&self, can: &Capabilities) -> Result<(), String> {
		let (able, what) = match self.op {
			Op::Reorder => (can.reorder, "has no queue to reorder"),
			Op::ForceStart => (can.force_start, "can't start a transfer past its queue"),
			Op::SetCategory => (can.categories, "has no categories"),
			Op::AddMagnet => (can.add_magnet, "can't add a magnet link"),
			Op::AddTorrentFile => (can.add_torrent_file, "can't add a torrent file"),
			_ => (true, ""),
		};

		if able {
			Ok(())
		} else {
			Err(format!("This client {what}."))
		}
	}

	fn needs_capabilities(&self) -> bool {
		matches!(
			self.op,
			Op::Reorder | Op::ForceStart | Op::SetCategory | Op::AddMagnet | Op::AddTorrentFile
		)
	}

	/// The magnet link the action adds, read as the tentacle reads it, when it names the target.
	fn magnet(action: &Planned, params: &Params) -> Result<String, String> {
		let link = params.link.as_deref().unwrap_or_default();
		let magnet = parse_magnet(link).map_err(|why| format!("It is {why}."))?;

		if magnet.target != action.target {
			return Err("The magnet link names another torrent than the action.".to_owned());
		}

		Ok(magnet.link)
	}

	/// The torrent file the action adds and its info-hash, when it was sent ahead and names the
	/// target.
	fn torrent_file(&self, action: &Planned) -> Result<(Vec<u8>, String), String> {
		if action.target.kind != TORRENT_FILE {
			return Err("An addition of a torrent file names the file's digest.".to_owned());
		}

		let (file, info_hash) = self
			.staged
			.get(&action.target.id)
			.ok_or_else(|| "No torrent file with that digest waits to be added.".to_owned())?;

		if torrent_file_target(&file).as_ref() != Some(&action.target) {
			return Err("The torrent file is not the one the action names.".to_owned());
		}

		Ok((file, info_hash))
	}

	/// The pre-check of an addition of a torrent file: the action names the file's info-hash,
	/// which is what the read-back finds the transfer by.
	async fn pre_check_torrent_file(
		&self,
		action: &Planned,
		params: &Params,
		client: &Client,
	) -> Result<PreCheck, HandlerError> {
		let info_hash = match self.torrent_file(action) {
			Ok((_, info_hash)) => info_hash,
			Err(why) => return Ok(PreCheck::Refuse(why)),
		};

		match params.info_hash.as_deref() {
			None => {
				return Ok(PreCheck::Refuse(
					"An addition of a torrent file names the info-hash its upload was answered with."
						.to_owned(),
				));
			}
			Some(named) if !named.eq_ignore_ascii_case(&info_hash) => {
				return Ok(PreCheck::Refuse(
					"The info-hash the action names is not the torrent file's.".to_owned(),
				));
			}
			Some(_) => {}
		}

		Ok(match Self::transfer_of_torrent(client, &info_hash).await? {
			Some(_) => {
				self.staged.take(&action.target.id);
				PreCheck::AlreadyDone("The client has it already.".to_owned())
			}
			None => PreCheck::Proceed,
		})
	}

	fn options(params: &Params) -> AddOptions {
		AddOptions {
			category: params
				.category
				.clone()
				.filter(|category| !category.is_empty()),
			save_path: None,
			paused: params.paused,
		}
	}

	/// The pre-check of an action that changes a transfer the client holds.
	async fn pre_check_transfer(
		&self,
		action: &Planned,
		params: &Params,
		client: &Client,
	) -> Result<PreCheck, HandlerError> {
		let Snapshot { transfer, ends } = Self::snapshot(client, &action.target.id).await?;
		let Some(transfer) = transfer else {
			return Ok(match self.op {
				Op::RemoveKeepingData | Op::RemoveWithData => {
					if let Some(poller) = &self.poller {
						poller.removed(client, &action.target.id).await;
					}
					// The row left what the poller keeps just now, so its next read sees no
					// change to tell of: the pages that still show the transfer hear it here
					self.publish(action, params);
					PreCheck::AlreadyDone("The client no longer has this transfer.".to_owned())
				}
				_ => PreCheck::Refuse("The client no longer has this transfer.".to_owned()),
			});
		};
		let undoing = action.undoing.as_ref();

		Ok(match self.op {
			Op::Pause if undoing.is_some() => {
				if stopped(transfer.state) {
					PreCheck::Proceed
				} else {
					PreCheck::AlreadyDone("The transfer runs already.".to_owned())
				}
			}
			Op::Resume if undoing.is_some() => {
				if stopped(transfer.state) {
					PreCheck::AlreadyDone("The transfer is stopped already.".to_owned())
				} else {
					PreCheck::Proceed
				}
			}
			Op::Pause if stopped(transfer.state) => {
				PreCheck::AlreadyDone("The transfer is stopped already.".to_owned())
			}
			Op::Resume if !stopped(transfer.state) => {
				PreCheck::AlreadyDone("The transfer runs already.".to_owned())
			}
			Op::Recheck if transfer.state == TransferState::Checking => {
				PreCheck::AlreadyDone("The client is checking it already.".to_owned())
			}
			Op::Reorder => Self::pre_check_reorder(params, &transfer, ends),
			Op::ForceStart => {
				let forced = Self::wanted_forced(action, params);

				if transfer.forced == Some(forced) {
					PreCheck::AlreadyDone("The transfer is so already.".to_owned())
				} else {
					PreCheck::Proceed
				}
			}
			Op::SetCategory => {
				let wanted = Self::wanted_category(action, params);

				if transfer.category.clone().unwrap_or_default() == wanted {
					PreCheck::AlreadyDone("The transfer is in that category already.".to_owned())
				} else {
					PreCheck::Proceed
				}
			}
			_ => PreCheck::Proceed,
		})
	}

	fn pre_check_reorder(
		params: &Params,
		transfer: &Transfer,
		ends: Option<(u32, u32)>,
	) -> PreCheck {
		let Some(to) = queue_move(params.to.as_deref()) else {
			return PreCheck::Refuse(
				"A reorder moves a transfer to the top, up, down or to the bottom.".to_owned(),
			);
		};
		// Without a place before the call, no read-back could tell the move from no move
		let Some(place) = transfer.queue_position else {
			return PreCheck::Refuse(
				"The client lists no place in the queue for this transfer.".to_owned(),
			);
		};

		match (to, params.from) {
			(QueueMove::Up | QueueMove::Down, None) => {
				return PreCheck::Refuse(
					"A move up or down names the place it moves the transfer from.".to_owned(),
				);
			}
			(_, Some(from)) if from != place => {
				return PreCheck::Refuse(format!(
					"The transfer moved since: the client lists it at place {place} now."
				));
			}
			_ => {}
		}

		let Some((first, last)) = ends else {
			return PreCheck::Refuse("The client lists no places in its queue.".to_owned());
		};
		let there = match to {
			QueueMove::Top | QueueMove::Up => place <= first,
			QueueMove::Down | QueueMove::Bottom => place >= last,
		};

		if there {
			PreCheck::AlreadyDone("The transfer is there in the queue already.".to_owned())
		} else {
			PreCheck::Proceed
		}
	}

	/// What a force start, or its undo, sets.
	fn wanted_forced(action: &Planned, params: &Params) -> bool {
		match &action.undoing {
			Some(undo) => undo.get("forced").and_then(Value::as_bool).unwrap_or(false),
			None => params.forced.unwrap_or(true),
		}
	}

	/// What a category change, or its undo, sets.
	fn wanted_category(action: &Planned, params: &Params) -> String {
		match &action.undoing {
			Some(undo) => undo
				.get("category")
				.and_then(Value::as_str)
				.unwrap_or_default()
				.to_owned(),
			None => params.category.clone().unwrap_or_default(),
		}
	}

	/// What the read-back finds, once.
	async fn look(&self, action: &Planned, params: &Params) -> Result<Verified, HandlerError> {
		let client = self.client(params)?;

		if matches!(self.op, Op::AddMagnet | Op::AddTorrentFile) {
			return self.look_added(action, params, &client).await;
		}

		let Snapshot { transfer, ends } = Self::snapshot(&client, &action.target.id).await?;
		let undoing = action.undoing.is_some();
		let Some(transfer) = transfer else {
			return Ok(match self.op {
				Op::RemoveKeepingData | Op::RemoveWithData => {
					if let Some(poller) = &self.poller {
						poller.removed(&client, &action.target.id).await;
					}
					Verified::Landed("The client no longer lists the transfer.".to_owned())
				}
				_ => Verified::Missing("The client no longer has the transfer.".to_owned()),
			});
		};

		Ok(match self.op {
			Op::RemoveKeepingData | Op::RemoveWithData => {
				Verified::Missing("The client still lists the transfer.".to_owned())
			}
			Op::Pause | Op::Resume => {
				// An undo of a pause resumes, and of a resume pauses
				let wants_stopped = (self.op == Op::Pause) != undoing;

				if stopped(transfer.state) == wants_stopped {
					Verified::Landed(format!(
						"The client says the transfer is {}.",
						if wants_stopped { "stopped" } else { "running" }
					))
				} else {
					Verified::Missing(format!(
						"The client still says the transfer is {}.",
						if wants_stopped { "running" } else { "stopped" }
					))
				}
			}
			Op::Recheck => Verified::Landed(
				"The client holds the transfer, checked or being checked.".to_owned(),
			),
			Op::Reorder => Self::look_reorder(params, &transfer, ends),
			Op::ForceStart => {
				let forced = Self::wanted_forced(action, params);

				if transfer.forced == Some(forced) {
					Verified::Landed(format!(
						"The client says the transfer is {}.",
						if forced { "forced" } else { "under the queue" }
					))
				} else {
					Verified::Missing("The client does not show the change.".to_owned())
				}
			}
			Op::SetCategory => {
				let wanted = Self::wanted_category(action, params);

				if transfer.category.clone().unwrap_or_default() == wanted {
					Verified::Landed("The client lists the transfer in that category.".to_owned())
				} else {
					Verified::Missing("The client lists it in another category.".to_owned())
				}
			}
			Op::AddMagnet | Op::AddTorrentFile => {
				Verified::Missing("An addition is read back by what it added.".to_owned())
			}
		})
	}

	/// Whether the transfer is where the move put it: at an end of the queue, or, for a move up
	/// or down, past the place the action names in that direction. An end counts as reached for
	/// those too, as no move goes past it.
	fn look_reorder(params: &Params, transfer: &Transfer, ends: Option<(u32, u32)>) -> Verified {
		let Some(place) = transfer.queue_position else {
			return Verified::Missing(
				"The client lists no place in the queue for the transfer.".to_owned(),
			);
		};
		let Some((first, last)) = ends else {
			return Verified::Missing("The client lists no places in its queue.".to_owned());
		};
		let landed = match (queue_move(params.to.as_deref()), params.from) {
			(Some(QueueMove::Top), _) => place <= first,
			(Some(QueueMove::Bottom), _) => place >= last,
			(Some(QueueMove::Up), Some(from)) => place < from || place <= first,
			(Some(QueueMove::Down), Some(from)) => place > from || place >= last,
			_ => false,
		};

		if landed {
			Verified::Landed(format!("The client lists the transfer at place {place}."))
		} else {
			Verified::Missing(format!(
				"The client still lists the transfer at place {place}."
			))
		}
	}

	/// Whether the client lists what the addition added, found by what the action names: the
	/// read-back needs nothing the call answered, so it reads the same after a restart.
	async fn look_added(
		&self,
		action: &Planned,
		params: &Params,
		client: &Client,
	) -> Result<Verified, HandlerError> {
		let found = if self.op == Op::AddMagnet {
			Self::transfer(client, &action.target.id).await?
		} else {
			let Some(info_hash) = params.info_hash.as_deref() else {
				return Ok(Verified::Missing(
					"The action names no info-hash to find the added transfer by.".to_owned(),
				));
			};

			Self::transfer_of_torrent(client, info_hash).await?
		};

		Ok(match found {
			Some(_) => {
				if self.op == Op::AddTorrentFile {
					self.staged.take(&action.target.id);
				}

				Verified::Landed("The client lists the added transfer.".to_owned())
			}
			None => Verified::Missing("The client does not list the transfer.".to_owned()),
		})
	}

	fn publish(&self, action: &Planned, params: &Params) {
		let topic = transfer_topic(&params.client, &action.target.id);

		self.context.publish([TRANSFERS, topic.as_str()]);
	}
}

impl Handler for Act {
	fn replacement<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<Replacement, HandlerError>> {
		Box::pin(async move {
			let params = Params::of(action)?;
			let client = self.client(&params)?;
			let transfer = Self::transfer(&client, &action.target.id)
				.await?
				.ok_or_else(|| HandlerError::not_sent("The client no longer has this transfer."))?;

			Ok(Replacement {
				summary: Some(format!(
					"Removes {} from {} and deletes its data from the disk.",
					transfer.name, params.client
				)),
				replaces: vec![Replaced {
					kind: "transfer".to_owned(),
					name: transfer.name,
					size: Some(transfer.size),
				}],
				// A client deletes the files for good
				recycle_bin: false,
				downgrade: false,
			})
		})
	}

	fn app(&self, action: &Planned) -> Option<String> {
		Params::of(action).ok().map(|params| params.client)
	}

	fn snapshot<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<Option<Value>, HandlerError>> {
		Box::pin(async move {
			let params = Params::of(action)?;

			Ok(match self.op {
				Op::Pause => Some(json!({ "resume": true })),
				Op::Resume => Some(json!({ "pause": true })),
				Op::ForceStart | Op::SetCategory => {
					let client = self.client(&params)?;
					let transfer = Self::transfer(&client, &action.target.id)
						.await?
						.ok_or_else(|| {
							HandlerError::not_sent("The client no longer has this transfer.")
						})?;

					Some(if self.op == Op::ForceStart {
						json!({ "forced": transfer.forced.unwrap_or(false) })
					} else {
						json!({ "category": transfer.category.unwrap_or_default() })
					})
				}
				_ => None,
			})
		})
	}

	fn pre_check<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<PreCheck, HandlerError>> {
		Box::pin(async move {
			let params = Params::of(action)?;
			let client = self.client(&params)?;

			if self.needs_capabilities()
				&& let Err(why) = self.can(&Self::capabilities(&client).await?)
			{
				return Ok(PreCheck::Refuse(why));
			}

			match self.op {
				Op::AddMagnet => {
					if let Err(why) = Self::magnet(action, &params) {
						return Ok(PreCheck::Refuse(why));
					}

					Ok(match Self::transfer(&client, &action.target.id).await? {
						Some(_) => PreCheck::AlreadyDone("The client has it already.".to_owned()),
						None => PreCheck::Proceed,
					})
				}
				Op::AddTorrentFile => self.pre_check_torrent_file(action, &params, &client).await,
				_ if action.target.kind != TRANSFER => Ok(PreCheck::Refuse(
					"An action on a transfer names the transfer.".to_owned(),
				)),
				_ => self.pre_check_transfer(action, &params, &client).await,
			}
		})
	}

	fn execute<'a>(
		&'a self,
		action: &'a Planned,
		permit: &'a WritePermit,
	) -> BoxFuture<'a, Result<(), HandlerError>> {
		Box::pin(async move {
			let params = Params::of(action)?;
			let client = self.client(&params)?;
			let downloads = &client.client;
			let id = TransferId::new(action.target.id.clone());
			let deadline = Self::deadline();
			let sent = match self.op {
				Op::Pause => downloads.pause(permit, &id, deadline).await,
				Op::Resume => downloads.resume(permit, &id, deadline).await,
				Op::RemoveKeepingData => downloads.remove_keeping_data(permit, &id, deadline).await,
				Op::RemoveWithData => downloads.remove_with_data(permit, &id, deadline).await,
				Op::Recheck => downloads.recheck(permit, &id, deadline).await,
				Op::Reorder => {
					let to = queue_move(params.to.as_deref()).ok_or_else(|| {
						HandlerError::not_sent("No place in the queue was named.")
					})?;

					downloads.reorder(permit, &id, to, deadline).await
				}
				Op::ForceStart => {
					let forced = Self::wanted_forced(action, &params);

					downloads.force_start(permit, &id, forced, deadline).await
				}
				Op::SetCategory => {
					let category = Self::wanted_category(action, &params);

					downloads
						.set_category(permit, &id, &category, deadline)
						.await
				}
				Op::AddMagnet => {
					let link = Self::magnet(action, &params).map_err(HandlerError::not_sent)?;

					downloads
						.add_magnet(permit, &link, &Self::options(&params), deadline)
						.await
						.map(drop)
				}
				Op::AddTorrentFile => {
					let (file, _) = self.torrent_file(action).map_err(HandlerError::not_sent)?;

					downloads
						.add_torrent_file(permit, &file, &Self::options(&params), deadline)
						.await
						.map(drop)
				}
			};

			sent.map_err(|error| failed(&error))
		})
	}

	fn verify<'a>(&'a self, action: &'a Planned) -> BoxFuture<'a, Result<Verified, HandlerError>> {
		Box::pin(async move {
			let params = Params::of(action)?;
			let mut verified = self.look(action, &params).await;

			for _ in 1..READ_BACK_TRIES {
				if !matches!(verified, Ok(Verified::Missing(_))) {
					break;
				}

				tokio::time::sleep(READ_BACK_GAP).await;
				verified = self.look(action, &params).await;
			}

			self.publish(action, &params);

			verified
		})
	}

	fn undo<'a>(
		&'a self,
		action: &'a Planned,
		permit: &'a WritePermit,
	) -> BoxFuture<'a, Result<(), HandlerError>> {
		Box::pin(async move {
			let params = Params::of(action)?;
			let client = self.client(&params)?;
			let downloads = &client.client;
			let id = TransferId::new(action.target.id.clone());
			let deadline = Self::deadline();
			let sent = match self.op {
				Op::Pause => downloads.resume(permit, &id, deadline).await,
				Op::Resume => downloads.pause(permit, &id, deadline).await,
				Op::ForceStart => {
					let forced = Self::wanted_forced(action, &params);

					downloads.force_start(permit, &id, forced, deadline).await
				}
				Op::SetCategory => {
					let category = Self::wanted_category(action, &params);

					downloads
						.set_category(permit, &id, &category, deadline)
						.await
				}
				_ => return Err(HandlerError::not_sent("This action can't be undone.")),
			};

			sent.map_err(|error| failed(&error))
		})
	}
}

/// Registers every playbook of the service with the kernel, each handled against the clients
/// `context` names at the time of the action, and torrent files read from `staged`.
///
/// # Errors
///
/// When a playbook is registered already.
pub fn register(context: &Context, staged: &Staged) -> Result<(), ActionError> {
	register_with_poller(context, staged, None)
}

pub(crate) fn register_with_poller(
	context: &Context,
	staged: &Staged,
	poller: Option<&Arc<poll::Poller>>,
) -> Result<(), ActionError> {
	let actions = context.actions();
	let act = |op| Act::new(op, context, staged, poller);

	actions.register(
		playbook::PAUSE,
		Playbook::new("Pause a transfer", Class::A1, act(Op::Pause))
			.writes(operation::PAUSE)
			.undone_by(operation::RESUME, false),
	)?;
	actions.register(
		playbook::RESUME,
		Playbook::new("Resume a transfer", Class::A1, act(Op::Resume))
			.writes(operation::RESUME)
			.undone_by(operation::PAUSE, false),
	)?;
	// The data stays on the disk: the transfer can be added again from it
	actions.register(
		playbook::REMOVE_KEEPING_DATA,
		Playbook::new(
			"Remove a transfer, keeping its data",
			Class::A2,
			act(Op::RemoveKeepingData),
		)
		.removes()
		.writes(operation::REMOVE_KEEPING_DATA),
	)?;
	// What it deletes is listed from the client before it is judged, and no recycle bin brings it
	// back: the kernel asks the owner, who confirms on the page
	actions.register(
		playbook::REMOVE_WITH_DATA,
		Playbook::new(
			"Remove a transfer and delete its data",
			Class::A2,
			act(Op::RemoveWithData),
		)
		.replaces()
		.destructive()
		.removes()
		.writes(operation::REMOVE_WITH_DATA),
	)?;
	actions.register(
		playbook::RECHECK,
		Playbook::new("Check a transfer's data again", Class::A1, act(Op::Recheck))
			.writes(operation::RECHECK),
	)?;
	actions.register(
		playbook::REORDER,
		Playbook::new("Move a transfer in the queue", Class::A1, act(Op::Reorder))
			.writes(operation::REORDER),
	)?;
	actions.register(
		playbook::FORCE_START,
		Playbook::new(
			"Start a transfer past the queue",
			Class::A1,
			act(Op::ForceStart),
		)
		.writes(operation::FORCE_START)
		.undone_by(operation::FORCE_START, false),
	)?;
	actions.register(
		playbook::SET_CATEGORY,
		Playbook::new(
			"Put a transfer in a category",
			Class::A1,
			act(Op::SetCategory),
		)
		.writes(operation::SET_CATEGORY)
		.undone_by(operation::SET_CATEGORY, false),
	)?;
	actions.register(
		playbook::ADD_MAGNET,
		Playbook::new("Add a magnet link", Class::A1, act(Op::AddMagnet))
			.writes(operation::ADD_MAGNET),
	)?;
	actions.register(
		playbook::ADD_TORRENT_FILE,
		Playbook::new("Add a torrent file", Class::A1, act(Op::AddTorrentFile))
			.writes(operation::ADD_TORRENT_FILE),
	)
}
