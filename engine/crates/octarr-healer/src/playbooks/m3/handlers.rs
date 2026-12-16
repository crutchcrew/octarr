//! The kernel's handlers for the catalogue: each reads the app again right before its one call,
//! sends it with the permit the kernel lent, and reads back whether the change landed.

use std::sync::Arc;

use octarr_core::actions::{
	ActorKind, Handler, HandlerError, Planned, Playbook, PlaybookMode, PreCheck, Target, Verified,
	WritePermit,
};
use octarr_core::service::BoxFuture;
use octarr_tentacles::download::{QueueMove, TRANSFER, TransferState, operation as client_op};
use octarr_tentacles::sonarr::{Removal, operation};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::catalogue::{Act, Spec, move_name, move_of};
use super::pipeline::{ClientAct, Pipeline, RowFacts, TransferFacts};
use super::world::PROTECTED;
use crate::cause::Cause;

/// What a grab names.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GrabParams {
	pub app: String,
	pub indexer_id: i64,
	pub guid: String,
	pub title: Option<String>,
	pub info_hash: Option<String>,
	pub series_id: Option<i64>,
	pub season: Option<i64>,
	/// The episodes it brings, by id.
	pub episodes: Vec<i64>,
	pub movie_id: Option<i64>,
	pub size: u64,
	/// Whether it replaces a file in place, as an upgrade does: a queued download then does not
	/// make it done already.
	pub upgrade: bool,
}

/// What a removal from the queue names.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RemoveParams {
	pub app: String,
	pub row: i64,
	pub download_id: Option<String>,
	/// The client that holds the transfer, when it is known.
	pub client: Option<String>,
	pub series_id: Option<i64>,
	pub movie_id: Option<i64>,
	pub episode_id: Option<i64>,
	/// The bytes downloaded when it was judged: any more since means it moved again.
	pub downloaded: Option<u64>,
	/// The indexer it came from, recorded for a fake payload.
	pub indexer: Option<String>,
	/// The flags it is sent with, as the playbook's cause calls for them.
	pub removal: Removal,
}

/// What monitoring a season names.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MonitorParams {
	pub app: String,
	pub series_id: i64,
	pub season: i64,
}

/// What a client's action on one transfer names.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ClientParams {
	pub client: String,
	pub id: String,
	/// For a move: where to.
	pub to: Option<String>,
	/// For a move: its place before.
	pub from: Option<u32>,
}

/// One playbook of the catalogue over a pipeline.
pub struct Book {
	spec: Spec,
	pipeline: Arc<dyn Pipeline>,
}

impl Book {
	#[must_use]
	pub fn new(spec: Spec, pipeline: Arc<dyn Pipeline>) -> Self {
		Self { spec, pipeline }
	}

	/// The playbook as the kernel registers it: its class and operation, observing until an
	/// owner enables it.
	#[must_use]
	pub fn playbook(spec: Spec, pipeline: Arc<dyn Pipeline>) -> Playbook {
		let book = Playbook::new(spec.title, spec.class, Self::new(spec, pipeline));
		let book = match spec.act {
			Act::Grab => book.writes(operation::GRAB),
			Act::Remove(_) => book.writes(operation::REMOVE_FROM_QUEUE).removes(),
			Act::Monitor => book.writes(operation::MONITOR_SEASON),
			Act::Pause => book
				.writes(client_op::PAUSE)
				.undone_by(client_op::RESUME, false),
			Act::Recheck => book.writes(client_op::RECHECK),
			Act::Reorder => book.writes(client_op::REORDER),
			Act::Report => book,
		};

		book.starts_in(PlaybookMode::Observe)
	}
}

fn params<T: serde::de::DeserializeOwned>(action: &Planned) -> Result<T, HandlerError> {
	serde_json::from_value(action.params.clone())
		.map_err(|_| HandlerError::not_sent("the action's params don't fit its playbook"))
}

/// Whether a transfer still downloads something: a wanted episode is never redundant while it
/// does, whatever a title or a message says.
#[must_use]
pub fn still_downloading(transfer: &TransferFacts) -> bool {
	transfer.progress < 1.0
		&& matches!(
			transfer.state,
			TransferState::Downloading
				| TransferState::Queued
				| TransferState::Metadata
				| TransferState::Checking
				| TransferState::Moving
		)
}

impl Book {
	async fn row(&self, app: &str, id: i64) -> Result<Option<RowFacts>, HandlerError> {
		Ok(self.pipeline.row(app, id).await?)
	}

	async fn grab_check(&self, grab: &GrabParams) -> Result<PreCheck, HandlerError> {
		let rows = self.pipeline.rows(&grab.app).await?;

		if rows.iter().any(|row| same_release(row, grab)) {
			return Ok(PreCheck::AlreadyDone(
				"The release is in the queue already.".to_owned(),
			));
		}

		let queued = |row: &RowFacts| {
			row.episode_id.is_some_and(|id| grab.episodes.contains(&id))
				|| (grab.movie_id.is_some() && row.movie_id == grab.movie_id)
		};

		if !grab.upgrade && rows.iter().any(queued) {
			return Ok(PreCheck::Refuse(
				"A download for it is queued already: grabbing another would duplicate it."
					.to_owned(),
			));
		}

		Ok(PreCheck::Proceed)
	}

	async fn remove_check(
		&self,
		action: &Planned,
		remove: &RemoveParams,
	) -> Result<PreCheck, HandlerError> {
		let Some(row) = self.row(&remove.app, remove.row).await? else {
			return Ok(PreCheck::AlreadyDone(
				"The row is out of the queue already.".to_owned(),
			));
		};

		// The transfer is the one the live row points at, found in the configured clients by
		// octarr: a proposal that names another download, or none, removes nothing
		let same = match (&remove.download_id, &row.download_id) {
			(Some(was), Some(now)) => was.eq_ignore_ascii_case(now),
			(None, None) => true,
			_ => false,
		};

		if !same {
			return Ok(PreCheck::Refuse(
				"The proposal does not name the download the row carries.".to_owned(),
			));
		}

		let mut holding = Vec::new();
		let held = match &row.download_id {
			Some(id) => match self.pipeline.holders(id).await {
				Ok(holders) => {
					holding = holders.iter().map(|(name, _)| name.clone()).collect();
					match own_copy(holders, row.client.as_deref()) {
						Ok(held) => held,
						Err(why) => return Ok(PreCheck::Refuse(why)),
					}
				}
				Err(error) => {
					return Ok(PreCheck::Refuse(format!(
						"What its download is doing can't be read, so it stays: {error}"
					)));
				}
			},
			// A row with no download can only be a ghost, which is what that removal is for
			None if self.spec.cause == Cause::GhostQueueRow => None,
			None => {
				return Ok(PreCheck::Refuse(
					"The row names no download to check, so it stays.".to_owned(),
				));
			}
		};

		// The read-back looks the client up by the name the proposal gives, exactly as the
		// configuration writes it: so the pre-check takes that name and no other spelling
		let named = |client: &str| remove.client.as_deref() == Some(client);

		if held.as_ref().is_some_and(|(client, _)| !named(client)) {
			return Ok(PreCheck::Refuse(
				"The proposal does not name the client that holds the download.".to_owned(),
			));
		}

		// Even with no copy left to check, the read-back after a deleting removal looks the
		// client up by that name: one the configuration no longer has could never be read back
		let deletes = matches!(self.spec.act, Act::Remove(flags) if flags.remove_from_client);

		if deletes
			&& let Some(client) = &remove.client
			&& !self.pipeline.knows_client(client)
		{
			return Ok(PreCheck::Refuse(format!(
				"No download client is configured as {client}, so nothing is removed."
			)));
		}

		if let (Some((client, _)), Some(id)) = (&held, &row.download_id)
			&& let Some(why) = self
				.serves_another(action, remove, id, client, &holding)
				.await
		{
			return Ok(PreCheck::Refuse(why));
		}

		Ok(self.exempt(
			action,
			remove,
			&row,
			held.as_ref().map(|(_, transfer)| transfer),
		))
	}

	/// Why a removal that deletes the copy `client` holds must wait for another row it still
	/// serves, if one does: a row of any arr, on that copy, for an episode or a movie that has
	/// no file yet. A row on another client's copy of the hash keeps that copy, not this one;
	/// a row whose copy can't be told is taken to be on this one. Only the healer's own
	/// playbooks take a dangerous payload, or a torrent stuck on its metadata, whatever else it
	/// is for.
	async fn serves_another(
		&self,
		action: &Planned,
		remove: &RemoveParams,
		id: &str,
		client: &str,
		holders: &[String],
	) -> Option<String> {
		let deletes = matches!(self.spec.act, Act::Remove(flags) if flags.remove_from_client);
		let own = action.proposed_by == Some(ActorKind::Playbook);

		if !deletes || (own && matches!(self.spec.cause, Cause::FakePayload | Cause::NoMetadata)) {
			return None;
		}

		match self.pipeline.served(id).await {
			Ok(served) => served
				.iter()
				.filter(|(app, row)| !row.has_file && (*app != remove.app || row.id != remove.row))
				.find_map(|(app, row)| match owner(holders, row.client.as_deref()) {
					Some(owner) if owner != client => None,
					Some(_) => Some(format!(
						"Row {} of {app} still waits on the download for an item with no file, so \
						 it stays.",
						row.id
					)),
					None => Some(format!(
						"Row {} of {app} waits on the download, and whose copy it waits on can't \
						 be told, so it stays.",
						row.id
					)),
				}),
			Err(error) => Some(format!(
				"What else the download is for can't be read, so it stays: {error}"
			)),
		}
	}

	/// Whether something about the row or its transfer exempts it from this removal now.
	fn exempt(
		&self,
		action: &Planned,
		remove: &RemoveParams,
		row: &RowFacts,
		transfer: Option<&TransferFacts>,
	) -> PreCheck {
		let wanted = !row.has_file;

		if let Some(transfer) = transfer {
			if transfer.category.as_deref() == Some(PROTECTED) {
				return PreCheck::Refuse("It carries the protected category.".to_owned());
			}

			// A torrent that still brings a wanted episode is left alone by every removal. The
			// healer's own playbooks alone may take one for a dangerous payload, or one stuck on
			// its metadata, which is what those are for; anyone else's request never does
			let own = action.proposed_by == Some(ActorKind::Playbook);
			let downloading = match self.spec.cause {
				Cause::FakePayload if own => false,
				Cause::NoMetadata if own => {
					still_downloading(transfer) && transfer.state != TransferState::Metadata
				}
				_ => still_downloading(transfer),
			};

			if wanted && downloading {
				return PreCheck::Refuse(
					"It still brings an episode the library wants, so it stays.".to_owned(),
				);
			}

			if matches!(self.spec.cause, Cause::StalledTransfer | Cause::NoMetadata) {
				if transfer.private == Some(true) && self.spec.name != "replace-download" {
					return PreCheck::Refuse(
						"It comes from a private tracker: it is exempt.".to_owned(),
					);
				}

				if remove
					.downloaded
					.is_some_and(|before| transfer.downloaded > before)
				{
					return PreCheck::Refuse("It moved again since it was judged dead.".to_owned());
				}
			}
		}

		if self.spec.cause == Cause::RedundantDownload && wanted {
			return PreCheck::Refuse(
				"Its episode has no file: the download is wanted, not redundant.".to_owned(),
			);
		}

		PreCheck::Proceed
	}

	async fn client_check(
		&self,
		action: &Planned,
		client: &ClientParams,
	) -> Result<PreCheck, HandlerError> {
		let Some(transfer) = self.pipeline.transfer(&client.client, &client.id).await? else {
			return Ok(PreCheck::Refuse(
				"The client no longer holds the transfer.".to_owned(),
			));
		};

		Ok(match (self.spec.act, action.undoing.is_some()) {
			(Act::Pause, false) if transfer.state == TransferState::Paused => {
				PreCheck::AlreadyDone("The transfer is paused already.".to_owned())
			}
			(Act::Pause, true) if transfer.state != TransferState::Paused => {
				PreCheck::AlreadyDone("The transfer runs again already.".to_owned())
			}
			(Act::Recheck, _) if transfer.state == TransferState::Checking => {
				PreCheck::AlreadyDone("The transfer is being checked already.".to_owned())
			}
			(Act::Reorder, _) => {
				let can = self.pipeline.capabilities(&client.client).await?;

				if !can.reorder {
					return Ok(PreCheck::Refuse(
						"The client can't reorder its queue.".to_owned(),
					));
				}

				self.reorder_check(client).await?
			}
			_ => PreCheck::Proceed,
		})
	}

	/// A move is only sent where its read-back can tell it from no move: the transfer has a
	/// place, a move up or down names the place it starts from, and it is not there already.
	async fn reorder_check(&self, client: &ClientParams) -> Result<PreCheck, HandlerError> {
		let Some(to) = client.to.as_deref().and_then(move_of) else {
			return Ok(PreCheck::Refuse(
				"A move goes to the top, up, down or to the bottom.".to_owned(),
			));
		};
		// The place and the ends of the queue are read together
		let queue = self.pipeline.queue_of(&client.client, &client.id).await?;
		let Some(place) = queue.transfer.and_then(|transfer| transfer.queue_position) else {
			return Ok(PreCheck::Refuse(
				"The client lists no place in the queue for the transfer.".to_owned(),
			));
		};

		match (to, client.from) {
			(QueueMove::Up | QueueMove::Down, None) => {
				return Ok(PreCheck::Refuse(
					"A move up or down names the place it starts from.".to_owned(),
				));
			}
			(_, Some(from)) if from != place => {
				return Ok(PreCheck::Refuse(format!(
					"The transfer moved since: the client lists it at place {place} now."
				)));
			}
			_ => {}
		}

		let Some((first, last)) = queue.ends else {
			return Ok(PreCheck::Refuse(
				"The client lists no places in its queue.".to_owned(),
			));
		};
		let there = match to {
			QueueMove::Top | QueueMove::Up => place <= first,
			QueueMove::Down | QueueMove::Bottom => place >= last,
		};

		Ok(if there {
			PreCheck::AlreadyDone(format!("The transfer is at place {place} already."))
		} else {
			PreCheck::Proceed
		})
	}

	async fn verify_remove(&self, remove: &RemoveParams) -> Result<Verified, HandlerError> {
		if self.row(&remove.app, remove.row).await?.is_some() {
			return Ok(Verified::Missing(
				"The row is still in the queue.".to_owned(),
			));
		}

		// The flags are the playbook's own, as the call sent them; the download is the one the
		// pre-check proved the row carried
		let flags = match self.spec.act {
			Act::Remove(flags) => flags,
			_ => Removal::default(),
		};

		if flags.remove_from_client
			&& let (Some(id), Some(client)) = (&remove.download_id, &remove.client)
			&& self.pipeline.transfer(client, id).await?.is_some()
		{
			return Ok(Verified::Missing(
				"The queue no longer has the row, yet a client keeps the transfer.".to_owned(),
			));
		}

		Ok(Verified::Landed(format!(
			"The queue no longer has the row (removeFromClient={}, blocklist={}, skipRedownload={}).",
			flags.remove_from_client, flags.blocklist, flags.skip_redownload
		)))
	}

	async fn verify_client(
		&self,
		action: &Planned,
		client: &ClientParams,
	) -> Result<Verified, HandlerError> {
		if self.spec.act == Act::Reorder {
			return self.verify_move(client).await;
		}

		let Some(transfer) = self.pipeline.transfer(&client.client, &client.id).await? else {
			return Ok(Verified::Missing(
				"The client no longer holds the transfer.".to_owned(),
			));
		};
		let landed = match (self.spec.act, action.undoing.is_some()) {
			(Act::Pause, false) => transfer.state == TransferState::Paused,
			(Act::Pause, true) => transfer.state != TransferState::Paused,
			(Act::Recheck, _) => !matches!(
				transfer.state,
				TransferState::Error | TransferState::MissingFiles
			),
			_ => false,
		};

		Ok(if landed {
			Verified::Landed(format!("The client reads {:?} now.", transfer.state))
		} else {
			Verified::Missing(format!("The client still reads {:?}.", transfer.state))
		})
	}
}

impl Book {
	/// A move read back from one listing of the client: the transfer's place and the ends of
	/// the queue it is judged against are of the same moment.
	async fn verify_move(&self, client: &ClientParams) -> Result<Verified, HandlerError> {
		let queue = self.pipeline.queue_of(&client.client, &client.id).await?;
		let Some(transfer) = queue.transfer else {
			return Ok(Verified::Missing(
				"The client no longer holds the transfer.".to_owned(),
			));
		};
		let landed = match (transfer.queue_position, queue.ends) {
			(Some(place), Some(ends)) => moved(
				client.to.as_deref().and_then(move_of),
				client.from,
				place,
				ends,
			),
			_ => false,
		};

		Ok(if landed {
			Verified::Landed(format!(
				"The client lists the transfer at place {:?}.",
				transfer.queue_position
			))
		} else {
			Verified::Missing(format!(
				"The client still lists the transfer at place {:?}.",
				transfer.queue_position
			))
		})
	}
}

/// Whether a transfer at place `now` went where `to` sends it from `from`, in a queue whose
/// places run from `first` to `last`: up or down it has to have moved that way, or reached the
/// end it moved towards.
fn moved(to: Option<QueueMove>, from: Option<u32>, now: u32, (first, last): (u32, u32)) -> bool {
	match (to, from) {
		(Some(QueueMove::Top), _) => now <= first,
		(Some(QueueMove::Bottom), _) => now >= last,
		(Some(QueueMove::Up), Some(from)) => now < from || now <= first,
		(Some(QueueMove::Down), Some(from)) => now > from || now >= last,
		_ => false,
	}
}

/// The copy of a transfer that the arr's row is about, among every client's `holders`: the one
/// copy there is, or among several the one in the client the arr names. `None` when no client
/// holds it.
///
/// # Errors
///
/// Why it can't be told: several copies, and none or more than one in the arr's client.
fn own_copy(
	holders: Vec<(String, TransferFacts)>,
	arr_client: Option<&str>,
) -> Result<Option<(String, TransferFacts)>, String> {
	if holders.len() <= 1 {
		return Ok(holders.into_iter().next());
	}

	let mut own: Vec<_> = holders
		.into_iter()
		.filter(|(name, _)| same_client(arr_client, name))
		.collect();

	match (own.pop(), own.is_empty()) {
		(Some(copy), true) => Ok(Some(copy)),
		_ => Err(
			"More than one client holds the download, and which copy is the row's own can't be \
			 told, so it stays."
				.to_owned(),
		),
	}
}

/// Which of the clients holding a hash an arr's row is on, by the client name the arr gives:
/// the only holder, or the one holder the name matches; `None` when that can't be told.
fn owner<'a>(holders: &'a [String], arr_client: Option<&str>) -> Option<&'a str> {
	if let [only] = holders {
		return Some(only);
	}

	let mut own = holders.iter().filter(|name| same_client(arr_client, name));

	match (own.next(), own.next()) {
		(Some(one), None) => Some(one),
		_ => None,
	}
}

/// Whether the arr's client name is the configured `name`.
fn same_client(arr_client: Option<&str>, name: &str) -> bool {
	// The arr and octarr may write one client's name apart: only letters and digits count
	let plain = |name: &str| {
		name.chars()
			.filter(char::is_ascii_alphanumeric)
			.map(|c| c.to_ascii_lowercase())
			.collect::<String>()
	};

	arr_client.is_some_and(|arr| plain(arr) == plain(name))
}

/// Whether `row` carries the release `grab` names.
fn same_release(row: &RowFacts, grab: &GrabParams) -> bool {
	let by_hash = match (&row.download_id, &grab.info_hash) {
		(Some(row), Some(hash)) => row.eq_ignore_ascii_case(hash),
		_ => false,
	};
	let by_title = match (&row.title, &grab.title) {
		(Some(row), Some(title)) => row == title,
		_ => false,
	};

	by_hash || by_title
}

impl Handler for Book {
	fn rule_scope(&self, action: &Planned) -> Target {
		let series = action.params.get("seriesId").and_then(Value::as_i64);
		let movie = action.params.get("movieId").and_then(Value::as_i64);

		match (series, movie) {
			(Some(series), _) => Target::new("series", series.to_string()),
			(None, Some(movie)) => Target::new("movie", movie.to_string()),
			(None, None) => action.target.clone(),
		}
	}

	fn library_size(&self) -> BoxFuture<'_, Result<Option<u64>, HandlerError>> {
		Box::pin(async move {
			match self.spec.act {
				Act::Remove(_) | Act::Pause | Act::Recheck | Act::Reorder => {
					Ok(Some(self.pipeline.tracked().await?))
				}
				Act::Grab | Act::Monitor | Act::Report => Ok(None),
			}
		})
	}

	fn app(&self, action: &Planned) -> Option<String> {
		let key = match self.spec.act {
			Act::Pause | Act::Recheck | Act::Reorder => "client",
			Act::Grab | Act::Remove(_) | Act::Monitor => "app",
			Act::Report => return None,
		};

		action
			.params
			.get(key)
			.and_then(Value::as_str)
			.map(str::to_owned)
	}

	fn snapshot<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<Option<Value>, HandlerError>> {
		Box::pin(async move {
			// A pause is changed back by a resume of the same transfer; nothing else here has an
			// undo the apps offer
			Ok(match self.spec.act {
				Act::Pause => Some(json!({ "resume": action.target.id })),
				_ => None,
			})
		})
	}

	fn pre_check<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<PreCheck, HandlerError>> {
		Box::pin(async move {
			match self.spec.act {
				Act::Grab => self.grab_check(&params(action)?).await,
				Act::Remove(_) => self.remove_check(action, &params(action)?).await,
				Act::Monitor => {
					let monitor: MonitorParams = params(action)?;

					Ok(
						match self
							.pipeline
							.season_monitored(&monitor.app, monitor.series_id, monitor.season)
							.await?
						{
							Some(true) => {
								PreCheck::AlreadyDone("The season is monitored already.".to_owned())
							}
							Some(false) => PreCheck::Proceed,
							None => PreCheck::Refuse("The series has no such season.".to_owned()),
						},
					)
				}
				Act::Pause | Act::Recheck | Act::Reorder => {
					self.client_check(action, &params(action)?).await
				}
				Act::Report => Ok(PreCheck::Proceed),
			}
		})
	}

	fn execute<'a>(
		&'a self,
		action: &'a Planned,
		permit: &'a WritePermit,
	) -> BoxFuture<'a, Result<(), HandlerError>> {
		Box::pin(async move {
			match self.spec.act {
				Act::Grab => {
					let grab: GrabParams = params(action)?;

					Ok(self
						.pipeline
						.grab(permit, &grab.app, grab.indexer_id, &grab.guid)
						.await?)
				}
				Act::Remove(flags) => {
					let remove: RemoveParams = params(action)?;

					// The flags are the playbook's own, whatever the params say
					Ok(self
						.pipeline
						.remove_row(permit, &remove.app, remove.row, flags)
						.await?)
				}
				Act::Monitor => {
					let monitor: MonitorParams = params(action)?;

					Ok(self
						.pipeline
						.monitor_season(permit, &monitor.app, monitor.series_id, monitor.season)
						.await?)
				}
				Act::Pause | Act::Recheck | Act::Reorder => {
					let client: ClientParams = params(action)?;
					let act =
						match self.spec.act {
							Act::Pause => ClientAct::Pause,
							Act::Recheck => ClientAct::Recheck,
							_ => ClientAct::Reorder(
								client.to.as_deref().and_then(move_of).ok_or_else(|| {
									HandlerError::not_sent("a move names no place")
								})?,
							),
						};

					Ok(self
						.pipeline
						.client_act(permit, &client.client, &client.id, act)
						.await?)
				}
				Act::Report => Err(HandlerError::not_sent("a report sends nothing")),
			}
		})
	}

	fn verify<'a>(&'a self, action: &'a Planned) -> BoxFuture<'a, Result<Verified, HandlerError>> {
		Box::pin(async move {
			match self.spec.act {
				Act::Grab => {
					let grab: GrabParams = params(action)?;
					let rows = self.pipeline.rows(&grab.app).await?;

					Ok(if rows.iter().any(|row| same_release(row, &grab)) {
						Verified::Landed("The queue holds the release.".to_owned())
					} else {
						Verified::Missing("The queue does not hold the release.".to_owned())
					})
				}
				Act::Remove(_) => self.verify_remove(&params(action)?).await,
				Act::Monitor => {
					let monitor: MonitorParams = params(action)?;

					Ok(
						match self
							.pipeline
							.season_monitored(&monitor.app, monitor.series_id, monitor.season)
							.await?
						{
							Some(true) => Verified::Landed("The season is monitored.".to_owned()),
							_ => Verified::Missing("The season is not monitored.".to_owned()),
						},
					)
				}
				Act::Pause | Act::Recheck | Act::Reorder => {
					self.verify_client(action, &params(action)?).await
				}
				Act::Report => Ok(Verified::Missing("A report sends nothing.".to_owned())),
			}
		})
	}

	fn undo<'a>(
		&'a self,
		action: &'a Planned,
		permit: &'a WritePermit,
	) -> BoxFuture<'a, Result<(), HandlerError>> {
		Box::pin(async move {
			if self.spec.act != Act::Pause {
				return Err(HandlerError::not_sent("this action can't be undone"));
			}

			let client: ClientParams = params(action)?;

			Ok(self
				.pipeline
				.client_act(permit, &client.client, &client.id, ClientAct::Resume)
				.await?)
		})
	}
}

/// The target of a client's action on the transfer `id`.
#[must_use]
pub fn transfer_target(id: &str) -> Target {
	Target::new(TRANSFER, id.to_owned())
}

/// The params of a move to `to` from `from`.
#[must_use]
pub fn move_params(client: &str, id: &str, to: QueueMove, from: Option<u32>) -> Value {
	json!(ClientParams {
		client: client.to_owned(),
		id: id.to_owned(),
		to: Some(move_name(to).to_owned()),
		from,
	})
}
