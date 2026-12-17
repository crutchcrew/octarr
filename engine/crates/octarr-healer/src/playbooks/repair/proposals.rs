//! What an agent or a script may ask the healer for in words a person would use: to fill a
//! season, to swap a download for another, to clean up some queue rows. Each request becomes a list of
//! actions on single things, shown first when asked for a preview, then proposed one by one to
//! the kernel as the caller's: under its scopes, its token recorded on every row, and what its
//! scopes don't cover waiting for the owner. No request names a pattern or "everything": a
//! clean-up is expanded here, row by row, and a row that still brings an episode the library wants is left
//! out with the reason.

use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{Response, StatusCode};
use axum::routing::post;
use octarr_core::actions::{
	ActionError, Actor, Authority, Class, DecisionDraft, Outcome, ServiceActions, Target,
};
use octarr_core::auth::{Principal, Scope};
use octarr_core::service::json;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::catalogue::{self, Spec};
use super::detect::Step;
use super::handlers::RemoveParams;
use super::pipeline::Pipeline;
use super::search;
use super::world::{HOUR_MS, RowView, World};
use crate::cause::Cause;
use octarr_tentacles::sonarr::queue_row_target;

/// The newest world a pass saw, shared with the routes.
pub type Latest = Arc<Mutex<Option<World>>>;

/// What the routes need.
#[derive(Clone)]
pub struct Desk {
	pub actions: ServiceActions,
	pub pipeline: Arc<dyn Pipeline>,
	pub latest: Latest,
}

/// One action a request became.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
	pub playbook: String,
	pub class: Class,
	pub target: Target,
	pub description: String,
	pub params: Value,
}

/// One row a request named and that was left out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Left {
	pub target: Target,
	pub reason: String,
}

/// What a request became: the actions, the rows left out, and, unless it was a preview, what the
/// kernel made of each action.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Expansion {
	pub preview: bool,
	pub items: Vec<Item>,
	pub left: Vec<Left>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub outcomes: Option<Vec<Outcome>>,
}

/// A search from a library item always asks for review before a grab.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FillItem {
	app: String,
	key: String,
}

/// "Fill this season".
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FillSeason {
	pub app: String,
	pub series_id: i64,
	pub season: i64,
	#[serde(default)]
	pub preview: bool,
	/// Ask the owner rather than act: what the caller's scopes would not cover anyway.
	#[serde(default)]
	pub ask: bool,
}

/// "Replace this download": one row of an arr's queue.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Replace {
	pub app: String,
	pub row: i64,
	#[serde(default)]
	pub preview: bool,
	#[serde(default)]
	pub ask: bool,
}

/// Which rows a clean-up is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
	/// Finished downloads the library has already.
	Redundant,
	/// Rows for nothing in the library.
	NotInLibrary,
	/// Rows whose download is gone from its client.
	Ghost,
	/// Torrents dead for their whole budget.
	Stalled,
	/// Torrents stuck on their metadata.
	NoMetadata,
	/// Fake or dangerous payloads.
	Fake,
}

impl Kind {
	const fn spec(self) -> (Cause, Spec) {
		match self {
			Self::Redundant => (Cause::RedundantDownload, catalogue::REDUNDANT),
			Self::NotInLibrary => (Cause::NotInLibrary, catalogue::NOT_IN_LIBRARY),
			Self::Ghost => (Cause::GhostQueueRow, catalogue::GHOST_ROW),
			Self::Stalled => (Cause::StalledTransfer, catalogue::DEAD_TORRENT),
			Self::NoMetadata => (Cause::NoMetadata, catalogue::NO_METADATA),
			Self::Fake => (Cause::FakePayload, catalogue::FAKE_PAYLOAD),
		}
	}
}

/// "Clean up these rows": a filter over one arr's queue, never the whole of every queue.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CleanUp {
	pub app: String,
	pub kind: Kind,
	/// Only rows whose download is in this client.
	#[serde(default)]
	pub client: Option<String>,
	/// Only rows in the queue at least this long.
	#[serde(default)]
	pub older_than_hours: Option<u32>,
	#[serde(default)]
	pub preview: bool,
	#[serde(default)]
	pub ask: bool,
}

fn item_of(step: &Step) -> Item {
	Item {
		playbook: step.spec.name.to_owned(),
		class: step.spec.class,
		target: step.proposal.target.clone(),
		description: step.proposal.description.clone(),
		params: step.proposal.params.clone(),
	}
}

fn remove_step(spec: Spec, row: &RowView, world: &World, why: &str) -> Step {
	let removal = match spec.act {
		catalogue::Act::Remove(removal) => removal,
		_ => octarr_tentacles::sonarr::Removal::default(),
	};
	let params = RemoveParams {
		app: row.app.clone(),
		row: row.id,
		download_id: row.download_id.clone(),
		client: row.transfer.as_ref().map(|(client, _)| client.clone()),
		series_id: row.series_id,
		movie_id: row.movie_id,
		episode_id: row.episode_id,
		downloaded: world.transfer_of(row).map(|transfer| transfer.downloaded),
		indexer: row.indexer.clone(),
		removal,
	};
	let title = row.title.as_deref().unwrap_or("a download");

	Step {
		spec,
		proposal: octarr_core::actions::Proposal::new(
			spec.name,
			queue_row_target(row.id),
			format!("{why}: {title}"),
		)
		.params(serde_json::json!(params)),
	}
}

/// Why `row` is left out of every removal an agent asks for, if it is.
fn left_out(row: &RowView, world: &World, cause: Cause) -> Option<String> {
	let transfer = world.transfer_of(row);

	// Whatever the cause: a list an agent asks for never takes a download the library still
	// waits on, and the healer's own playbooks see to a dangerous payload on their own
	if !row.has_file && transfer.is_some_and(super::world::TransferView::still_downloading) {
		return Some("It still brings an episode the library wants.".to_owned());
	}

	if transfer.is_some_and(|transfer| transfer.protected) {
		return Some("It carries the protected tag.".to_owned());
	}

	if row.cause != Some(cause) {
		return Some("The last pass did not find that about it.".to_owned());
	}

	None
}

/// The removals a clean-up names, row by row, and the rows it leaves out.
#[must_use]
pub fn clean_up(world: &World, request: &CleanUp) -> (Vec<Step>, Vec<Left>) {
	let (cause, spec) = request.kind.spec();
	let mut steps = Vec::new();
	let mut left = Vec::new();

	for row in world.rows.iter().filter(|row| row.app == request.app) {
		if request
			.client
			.as_ref()
			.is_some_and(|client| row.transfer.as_ref().is_none_or(|(name, _)| name != client))
		{
			continue;
		}

		if request
			.older_than_hours
			.is_some_and(|hours| world.now - row.first_seen_at < i64::from(hours) * HOUR_MS)
		{
			continue;
		}

		// Only the rows the filter is about are listed, kept or left
		if row.cause != Some(cause) {
			continue;
		}

		match left_out(row, world, cause) {
			Some(reason) => left.push(Left {
				target: queue_row_target(row.id),
				reason,
			}),
			None => steps.push(remove_step(spec, row, world, "Cleaned up on request")),
		}
	}

	(steps, left)
}

/// The removal "replace this download" names: the row out with its data, its release blocked,
/// and the item searched again through the planner, in its turn and budget.
///
/// # Errors
///
/// Why the row is left out.
pub fn replace(world: &World, request: &Replace) -> Result<Step, Left> {
	let target = queue_row_target(request.row);
	let Some(row) = world
		.rows
		.iter()
		.find(|row| row.app == request.app && row.id == request.row)
	else {
		return Err(Left {
			target,
			reason: "No such row was in the queue at the last pass.".to_owned(),
		});
	};

	if !row.has_file
		&& world
			.transfer_of(row)
			.is_some_and(super::world::TransferView::still_downloading)
	{
		return Err(Left {
			target,
			reason: "It still brings an episode the library wants.".to_owned(),
		});
	}

	if world
		.transfer_of(row)
		.is_some_and(|transfer| transfer.protected)
	{
		return Err(Left {
			target,
			reason: "It carries the protected tag.".to_owned(),
		});
	}

	Ok(remove_step(
		catalogue::REPLACE_DOWNLOAD,
		row,
		world,
		"Replaced on request",
	))
}

/// The scope proposing `steps` takes: `act:a2` for anything that removes, even only asked
/// about, and for any other action of class A2 that is not only asked about; `act:a1` for the
/// rest.
fn scope_of(steps: &[Step], ask: bool) -> Scope {
	let removes = |step: &Step| matches!(step.spec.act, catalogue::Act::Remove(_));
	let needs_a2 = |step: &Step| removes(step) || (!ask && step.spec.class >= Class::A2);

	if steps.iter().any(needs_a2) {
		Scope::ActA2
	} else {
		Scope::ActA1
	}
}

fn refusal(status: StatusCode, code: &str, message: &str) -> Response<Body> {
	json(
		status,
		&serde_json::json!({ "code": code, "message": message }),
	)
}

fn missing(scope: Scope) -> Response<Body> {
	json(
		StatusCode::FORBIDDEN,
		&serde_json::json!({
			"code": "missing_scope",
			"message": format!("This needs the {scope} scope."),
			"scope": scope.as_str(),
		}),
	)
}

fn kernel_refusal(error: &ActionError) -> Response<Body> {
	let (status, code) = match error {
		ActionError::NotConcrete(_) => (StatusCode::UNPROCESSABLE_ENTITY, "not_concrete"),
		ActionError::UnknownPlaybook(_) | ActionError::NotFound => {
			(StatusCode::NOT_FOUND, "not_found")
		}
		ActionError::Invalid(_) => (StatusCode::BAD_REQUEST, "invalid"),
		ActionError::Conflict(code, _) => (StatusCode::CONFLICT, *code),
		ActionError::Forbidden(code, _) => (StatusCode::FORBIDDEN, *code),
		ActionError::Db(_) => (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
	};

	refusal(status, code, &error.to_string())
}

/// Shows or proposes `steps` for `principal`.
///
/// # Errors
///
/// The kernel's refusal of the whole list: a pattern, too long a list, too much of what a
/// playbook keeps track of. A preview is checked the same way, and writes nothing.
pub async fn settle(
	actions: &ServiceActions,
	principal: &Principal,
	steps: Vec<Step>,
	left: Vec<Left>,
	preview: bool,
	ask: bool,
) -> Result<Expansion, ActionError> {
	let items = steps.iter().map(item_of).collect();

	// Nothing left to propose: the kernel takes no empty list, and there is nothing to ask
	if steps.is_empty() {
		return Ok(Expansion {
			preview,
			items,
			left,
			outcomes: (!preview).then(Vec::new),
		});
	}

	// A preview shows only a list a submission would be let through with
	if preview {
		let proposals: Vec<_> = steps.into_iter().map(|step| step.proposal).collect();
		actions
			.check_each(&proposals, &Actor::of(principal))
			.await?;

		return Ok(Expansion {
			preview,
			items,
			left,
			outcomes: None,
		});
	}

	let proposals = steps
		.into_iter()
		.map(|step| {
			if ask {
				step.proposal.ask(DecisionDraft::default())
			} else {
				step.proposal
			}
		})
		.collect();
	let outcomes = actions
		.propose_each_as(proposals, &Actor::of(principal), Authority::of(principal))
		.await?;

	Ok(Expansion {
		preview,
		items,
		left,
		outcomes: Some(outcomes),
	})
}

fn parsed<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T, Response<Body>> {
	serde_json::from_slice(bytes).map_err(|error| {
		refusal(
			StatusCode::BAD_REQUEST,
			"invalid",
			&format!("The request is not one this takes: {error}"),
		)
	})
}

fn world_of(latest: &Latest) -> Result<World, Response<Body>> {
	latest
		.lock()
		.unwrap_or_else(PoisonError::into_inner)
		.clone()
		.ok_or_else(|| {
			refusal(
				StatusCode::SERVICE_UNAVAILABLE,
				"not_observed",
				"No pass has read the apps yet: try again in a minute.",
			)
		})
}

async fn answer(
	desk: &Desk,
	principal: &Principal,
	expanded: (Vec<Step>, Vec<Left>),
	preview: bool,
	ask: bool,
) -> Response<Body> {
	let (steps, left) = expanded;
	let scope = if preview {
		Scope::Read
	} else {
		scope_of(&steps, ask)
	};

	if !principal.allows(scope) {
		return missing(scope);
	}

	match settle(&desk.actions, principal, steps, left, preview, ask).await {
		Ok(expansion) => json(StatusCode::OK, &expansion),
		Err(error) => kernel_refusal(&error),
	}
}

async fn fill_item(desk: Desk, principal: Principal, bytes: Bytes) -> Response<Body> {
	if !principal.allows(Scope::ActA1) {
		return missing(Scope::ActA1);
	}
	let request: FillItem = match parsed(&bytes) {
		Ok(request) => request,
		Err(response) => return response,
	};
	let world = match world_of(&desk.latest) {
		Ok(world) => world,
		Err(response) => return response,
	};
	let key = crate::store::parse_item_key(&request.key);
	let Some(item) = world.items.iter().find(|item| {
		item.app == request.app
			&& Some(item.key) == key
			&& item.missing
			&& item.due_at.is_some_and(|due| due <= world.now)
	}) else {
		return refusal(
			StatusCode::CONFLICT,
			"not_missing",
			"This item is no longer marked as missing and due. Check the library again.",
		);
	};
	if world.rows.iter().any(|row| {
		row.app == item.app
			&& ((item.episode_id.is_some() && item.episode_id == row.episode_id)
				|| (item.movie_id.is_some() && item.movie_id == row.movie_id))
	}) {
		return refusal(
			StatusCode::CONFLICT,
			"queued",
			"This item already has a download. Review it in Queue before searching again.",
		);
	}
	let steps = match search::fill_item(&world, &*desk.pipeline, item).await {
		Ok(steps) => steps,
		Err(error) => return refusal(StatusCode::BAD_GATEWAY, "search_failed", &error.message),
	};
	answer(&desk, &principal, (steps, Vec::new()), false, true).await
}

async fn fill_season(desk: Desk, principal: Principal, bytes: Bytes) -> Response<Body> {
	let request: FillSeason = match parsed(&bytes) {
		Ok(request) => request,
		Err(response) => return response,
	};
	let world = match world_of(&desk.latest) {
		Ok(world) => world,
		Err(response) => return response,
	};

	// The search is a read, and still a cost: only a caller who may act runs one
	if !principal.allows(Scope::ActA1) {
		return missing(Scope::ActA1);
	}

	let steps = match search::fill_season(
		&world,
		&*desk.pipeline,
		&request.app,
		request.series_id,
		request.season,
		catalogue::FILL_SEASON,
	)
	.await
	{
		Ok(steps) => steps,
		Err(error) => {
			return refusal(StatusCode::BAD_GATEWAY, "search_failed", &error.message);
		}
	};

	answer(
		&desk,
		&principal,
		(steps, Vec::new()),
		request.preview,
		request.ask,
	)
	.await
}

async fn replace_download(desk: Desk, principal: Principal, bytes: Bytes) -> Response<Body> {
	let request: Replace = match parsed(&bytes) {
		Ok(request) => request,
		Err(response) => return response,
	};
	let world = match world_of(&desk.latest) {
		Ok(world) => world,
		Err(response) => return response,
	};
	let expanded = match replace(&world, &request) {
		Ok(step) => (vec![step], Vec::new()),
		Err(left) => (Vec::new(), vec![left]),
	};

	answer(&desk, &principal, expanded, request.preview, request.ask).await
}

async fn clean(desk: Desk, principal: Principal, bytes: Bytes) -> Response<Body> {
	let request: CleanUp = match parsed(&bytes) {
		Ok(request) => request,
		Err(response) => return response,
	};
	let world = match world_of(&desk.latest) {
		Ok(world) => world,
		Err(response) => return response,
	};

	answer(
		&desk,
		&principal,
		clean_up(&world, &request),
		request.preview,
		request.ask,
	)
	.await
}

/// The routes, under the service's own path: `POST /proposals/fill-season`,
/// `/proposals/replace-download` and `/proposals/clean-up`.
pub fn routes(desk: &Desk) -> Router {
	let (item, fill, swap, tidy) = (desk.clone(), desk.clone(), desk.clone(), desk.clone());

	Router::new()
		.route(
			"/proposals/fill-item",
			post(move |principal: Principal, bytes: Bytes| {
				fill_item(item.clone(), principal, bytes)
			}),
		)
		.route(
			"/proposals/fill-season",
			post(move |principal: Principal, bytes: Bytes| {
				fill_season(fill.clone(), principal, bytes)
			}),
		)
		.route(
			"/proposals/replace-download",
			post(move |principal: Principal, bytes: Bytes| {
				replace_download(swap.clone(), principal, bytes)
			}),
		)
		.route(
			"/proposals/clean-up",
			post(move |principal: Principal, bytes: Bytes| clean(tidy.clone(), principal, bytes)),
		)
}
