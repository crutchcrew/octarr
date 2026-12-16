//! What the queue, coverage and disk playbooks would do about one pass, as pure logic: each cause
//! found becomes one proposal for one concrete thing, with its exemptions and strikes applied.
//! Nothing here reads a clock, a database or an app.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use octarr_core::actions::{DecisionDraft, Proposal, Target};
use octarr_tentacles::download::{QueueMove, TransferState};
use octarr_tentacles::sonarr::{Removal, queue_row_target, season_target};
use serde_json::json;

use super::catalogue::{self, Act, Spec};
use super::handlers::{ClientParams, MonitorParams, RemoveParams, move_params, transfer_target};
use super::world::{RowView, Rules, TransferView, World};
use crate::cause::Cause;
use crate::diagnose::CoveragePolicy;

/// One proposal of one playbook.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
	pub spec: Spec,
	pub proposal: Proposal,
}

impl Step {
	fn new(spec: Spec, target: Target, description: String, params: serde_json::Value) -> Self {
		Self {
			spec,
			proposal: Proposal::new(spec.name, target, description).params(params),
		}
	}
}

/// What the ledger says the playbooks did already.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Done {
	/// The transfers rechecked once already.
	pub rechecked: BTreeSet<String>,
	/// The series whose uncovered seasons were reported, as `<app>/<series>`.
	pub reported: BTreeSet<String>,
	/// How often each release was grabbed lately, by its title.
	pub grabs: BTreeMap<String, usize>,
	/// The releases whose loop the owner was told about, by title.
	pub loops_escalated: BTreeSet<String>,
}

/// One strike count: bad observations in a row of one transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Strike {
	pub count: u32,
	/// When the first bad observation of the run was.
	pub since: i64,
	/// What the transfer had downloaded then: any more is progress.
	pub downloaded: u64,
}

/// The strikes of every transfer, by client and id.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Strikes(HashMap<(String, String), Strike>);

impl Strikes {
	/// Counts one observation of `transfer`. A bad one adds a strike; any progress or a good one
	/// starts the count again; while `suspended`, nothing counts either way.
	pub fn observe(
		&mut self,
		transfer: &TransferView,
		bad: bool,
		now: i64,
		suspended: bool,
	) -> Option<Strike> {
		let key = (transfer.client.clone(), transfer.id.to_ascii_lowercase());

		if suspended {
			return self.0.get(&key).copied();
		}

		if !bad {
			self.0.remove(&key);
			return None;
		}

		let strike = self.0.entry(key).or_insert(Strike {
			count: 0,
			since: now,
			downloaded: transfer.downloaded,
		});

		if transfer.downloaded > strike.downloaded {
			*strike = Strike {
				count: 0,
				since: now,
				downloaded: transfer.downloaded,
			};
		}

		strike.count += 1;
		Some(*strike)
	}

	/// Forgets every transfer `world` no longer lists.
	pub fn prune(&mut self, world: &World) {
		self.0.retain(|(client, id), _| {
			world
				.transfers
				.iter()
				.any(|transfer| transfer.client == *client && transfer.id.eq_ignore_ascii_case(id))
		});
	}

	/// The strike count of `transfer`.
	#[must_use]
	pub fn of(&self, transfer: &TransferView) -> Option<Strike> {
		self.0
			.get(&(transfer.client.clone(), transfer.id.to_ascii_lowercase()))
			.copied()
	}
}

fn remove_step(spec: Spec, row: &RowView, transfer: Option<&TransferView>, why: &str) -> Step {
	// The handler sends the playbook's own flags; the params record them for the ledger
	let removal = match spec.act {
		Act::Remove(removal) => removal,
		_ => Removal::default(),
	};
	let params = RemoveParams {
		app: row.app.clone(),
		row: row.id,
		download_id: row.download_id.clone(),
		client: row.transfer.as_ref().map(|(client, _)| client.clone()),
		series_id: row.series_id,
		movie_id: row.movie_id,
		episode_id: row.episode_id,
		downloaded: transfer.map(|transfer| transfer.downloaded),
		indexer: row.indexer.clone(),
		removal,
	};
	let title = row.title.as_deref().unwrap_or("a download");

	Step::new(
		spec,
		queue_row_target(row.id),
		format!("{why}: {title}"),
		json!(params),
	)
}

/// Whether a removal of `transfer` waits: protected, or too young.
fn exempt(transfer: Option<&TransferView>, row: &RowView, rules: &Rules, now: i64) -> bool {
	let added = transfer
		.and_then(|transfer| transfer.added_at)
		.unwrap_or(row.first_seen_at);

	transfer.is_some_and(|transfer| transfer.protected) || now - added < rules.young_ms
}

/// The removals and rechecks of the queue: fake payloads, redundant and unknown rows, ghosts,
/// dead and metadata-less torrents with their strikes, and transfers in error.
#[expect(
	clippy::too_many_lines,
	reason = "one match over the causes of a row, each arm a short rule, read best in one place"
)]
pub fn queue(world: &World, rules: &Rules, strikes: &mut Strikes, done: &Done) -> Vec<Step> {
	let mut steps = Vec::new();
	let now = world.now;
	let errors: Vec<&RowView> = world
		.rows
		.iter()
		.filter(|row| {
			row.cause == Some(Cause::TransferError)
				|| world.transfer_of(row).is_some_and(|transfer| {
					matches!(
						transfer.state,
						Some(TransferState::Error | TransferState::MissingFiles)
					)
				})
		})
		.collect();
	let storage_incident = errors.len() >= rules.storage_incident;

	for row in &world.rows {
		let transfer = world.transfer_of(row);

		match row.cause {
			Some(Cause::FakePayload) if !transfer.is_some_and(|transfer| transfer.protected) => {
				steps.push(remove_step(
					catalogue::FAKE_PAYLOAD,
					row,
					transfer,
					"A fake or dangerous payload",
				));
				continue;
			}
			Some(Cause::RedundantDownload)
				if row.has_file && !transfer.is_some_and(TransferView::still_downloading) =>
			{
				steps.push(remove_step(
					catalogue::REDUNDANT,
					row,
					transfer,
					"A finished download the library has already",
				));
				continue;
			}
			Some(Cause::NotInLibrary) if !transfer.is_some_and(TransferView::still_downloading) => {
				steps.push(remove_step(
					catalogue::NOT_IN_LIBRARY,
					row,
					transfer,
					"A row for nothing in the library",
				));
				continue;
			}
			Some(Cause::GhostQueueRow) if !world.outage => {
				steps.push(remove_step(
					catalogue::GHOST_ROW,
					row,
					None,
					"A row whose transfer the client no longer lists",
				));
				continue;
			}
			_ => {}
		}

		let Some(transfer) = transfer else {
			continue;
		};

		if errors
			.iter()
			.any(|error| error.id == row.id && error.app == row.app)
		{
			if storage_incident {
				continue;
			}

			if exempt(Some(transfer), row, rules, now) {
				continue;
			}

			if done.rechecked.contains(&transfer.id.to_ascii_lowercase()) {
				steps.push(remove_step(
					catalogue::TRANSFER_ERROR,
					row,
					Some(transfer),
					"A transfer still in error after its recheck",
				));
			} else {
				steps.push(Step::new(
					catalogue::TRANSFER_RECHECK,
					transfer_target(&transfer.id),
					format!("Recheck a transfer in error: {}", transfer.name),
					json!(ClientParams {
						client: transfer.client.clone(),
						id: transfer.id.clone(),
						to: None,
						from: None,
					}),
				));
			}
			continue;
		}

		if let Some(step) = dead_or_stuck(world, rules, strikes, row, transfer) {
			steps.push(step);
		}
	}

	if storage_incident && let Some(first) = errors.first() {
		steps.push(Step::new(
			catalogue::STORAGE_ESCALATE,
			Target::new("storage", first.app.clone()),
			format!(
				"{} transfers are in error at once: storage looks wrong, nothing is removed",
				errors.len()
			),
			json!({ "transfers": errors.len() }),
		));
	}

	strikes.prune(world);
	steps
}

/// A dead torrent or one without metadata, once its strikes are in.
fn dead_or_stuck(
	world: &World,
	rules: &Rules,
	strikes: &mut Strikes,
	row: &RowView,
	transfer: &TransferView,
) -> Option<Step> {
	let now = world.now;
	let quiet_since = transfer.last_progress_at.unwrap_or(transfer.state_since);
	let dead = transfer.state == Some(TransferState::Stalled)
		&& transfer.seeds.unwrap_or(0) == 0
		&& now - quiet_since >= rules.dead_after_ms;
	let no_metadata = transfer.state == Some(TransferState::Metadata)
		&& now - transfer.state_since >= rules.metadata_after_ms;
	let strike = strikes.observe(transfer, dead || no_metadata, now, world.outage)?;

	// Strikes count across the whole budget: enough bad reads in a row, the first of them a
	// budget ago. Few seeds by themselves never count, and a private or protected torrent,
	// or a young one, stays
	let ripe = strike.count >= rules.strikes;
	let exempt = exempt(Some(transfer), row, rules, now) || transfer.private == Some(true);

	if world.outage || !ripe || exempt {
		return None;
	}

	if dead {
		Some(remove_step(
			catalogue::DEAD_TORRENT,
			row,
			Some(transfer),
			"A dead torrent: nothing moved and nobody seeds it",
		))
	} else if no_metadata {
		Some(remove_step(
			catalogue::NO_METADATA,
			row,
			Some(transfer),
			"A torrent that never got its metadata",
		))
	} else {
		None
	}
}

/// The stuck rows that block every grab for their item: the item's search found releases and the
/// arr refused each because the row is queued. A row in the queue a day and no longer bringing
/// anything leaves with its release blocked, and the item is searched again in its turn.
#[must_use]
pub fn blockers(world: &World) -> Vec<Step> {
	let mut steps = Vec::new();
	let mut taken = BTreeSet::new();

	for item in world
		.items
		.iter()
		.filter(|item| item.cause == Some(Cause::QueueBlocksGrabs))
	{
		let Some(row) = world.rows.iter().find(|row| {
			row.app == item.app
				&& ((item.episode_id.is_some() && row.episode_id == item.episode_id)
					|| (item.movie_id.is_some() && row.movie_id == item.movie_id))
		}) else {
			continue;
		};
		let transfer = world.transfer_of(row);

		if world.now - row.first_seen_at < BLOCKER_AGE_MS
			|| transfer.is_some_and(|transfer| {
				transfer.protected
					|| (transfer.still_downloading()
						&& transfer.state != Some(TransferState::Queued))
			})
			|| !taken.insert((row.app.clone(), row.id))
		{
			continue;
		}

		steps.push(remove_step(
			catalogue::QUEUE_BLOCKS_GRABS,
			row,
			transfer,
			"A stuck row blocks every grab for it",
		));
	}

	steps
}

/// How long a row stays in the queue before it counts as stuck there.
const BLOCKER_AGE_MS: i64 = 24 * crate::playbooks::repair::world::HOUR_MS;

/// The grab loops: a release grabbed as often as one may be. Its row leaves the queue with the
/// release blocked, and the owner is told once.
#[must_use]
pub fn loops(world: &World, rules: &Rules, done: &Done) -> Vec<Step> {
	let mut steps = Vec::new();

	for row in &world.rows {
		let Some(title) = &row.title else {
			continue;
		};
		let grabbed = done.grabs.get(title).copied().unwrap_or(0);

		if grabbed < rules.loop_grabs {
			continue;
		}

		steps.push(remove_step(
			catalogue::GRAB_LOOP,
			row,
			world.transfer_of(row),
			"The same release grabbed again and again",
		));

		if !done.loops_escalated.contains(title) {
			steps.push(Step {
				spec: catalogue::GRAB_LOOP_ESCALATE,
				proposal: Proposal::new(
					catalogue::GRAB_LOOP_ESCALATE.name,
					queue_row_target(row.id),
					format!("A grab loop was stopped: {title}"),
				)
				.params(json!({ "app": row.app, "title": title, "grabs": grabbed }))
				.ask(DecisionDraft {
					title: Some("A release kept being grabbed again".to_owned()),
					summary: Some(format!(
						"It was grabbed {grabbed} times. octarr blocked it and stopped; it needs a look."
					)),
					incident_key: Some(format!("grab_loop:{}/{}", row.app, row.id)),
					deadline_seconds: None,
				}),
			});
		}
	}

	steps
}

/// The coverage of aired seasons nobody monitors: monitored earliest first, inside the size cap,
/// or reported once for an as-requested show.
#[must_use]
pub fn coverage(world: &World, rules: &Rules, done: &Done) -> Vec<Step> {
	let mut steps = Vec::new();
	let mut reported = BTreeSet::new();
	let mut uncovered: Vec<_> = world
		.seasons
		.iter()
		.filter(|season| {
			season.number > 0 && !season.monitored && season.not_covered > 0 && !season.owner_choice
		})
		.collect();
	uncovered.sort_by_key(|season| (season.app.clone(), season.series_id, season.number));

	let low_disk = world.clients.iter().any(|client| {
		client
			.free_space
			.is_some_and(|free| free < rules.disk_floor)
	});
	let mut taken = BTreeSet::new();

	for season in uncovered {
		let key = format!("{}/{}", season.app, season.series_id);

		if rules.coverage == CoveragePolicy::AsRequested || season.as_requested {
			if !done.reported.contains(&key) && reported.insert(key.clone()) {
				steps.push(Step::new(
					catalogue::UNCOVERED_REPORT,
					Target::new("series", season.series_id.to_string()),
					format!(
						"Aired seasons nobody monitors, left as requested: series {}",
						season.series_id
					),
					json!({ "app": season.app, "seriesId": season.series_id }),
				));
			}
			continue;
		}

		// Earliest season of a show first, one season of a show at a time, and only so many in
		// one pass: a newly covered show is searched inside the budget, not in one night
		if !taken.insert(key) || taken.len() > rules.seasons_per_pass {
			continue;
		}

		let mut step = Step::new(
			catalogue::UNCOVERED_SEASON,
			season_target(season.series_id, season.number),
			format!(
				"Monitor season {} of series {}: {} aired episodes nobody monitors",
				season.number, season.series_id, season.not_covered
			),
			json!(MonitorParams {
				app: season.app.clone(),
				series_id: season.series_id,
				season: season.number,
			}),
		);
		step.proposal.params["seriesId"] = json!(season.series_id);

		if season.estimated_bytes > rules.season_size_cap || low_disk {
			step.proposal = step.proposal.ask(DecisionDraft {
				title: Some(format!(
					"Monitor season {} of series {}?",
					season.number, season.series_id
				)),
				summary: Some(
					"It would take more room than one season may, or the disk is short.".to_owned(),
				),
				incident_key: Some(format!(
					"coverage:{}/{}/{}",
					season.app, season.series_id, season.number
				)),
				deadline_seconds: None,
			});
		}

		steps.push(step);
	}

	steps
}

/// Disk pressure: while a client's free space is under the floor, the largest transfer still
/// downloading is held, one a pass. Nothing is deleted.
#[must_use]
pub fn disk(world: &World, rules: &Rules) -> Vec<Step> {
	let mut steps = Vec::new();

	for client in &world.clients {
		if client
			.free_space
			.is_none_or(|free| free >= rules.disk_floor)
		{
			continue;
		}

		let largest = world
			.transfers
			.iter()
			.filter(|transfer| {
				transfer.client == client.name
					&& matches!(
						transfer.state,
						Some(
							TransferState::Downloading
								| TransferState::Queued
								| TransferState::Metadata
						)
					)
					&& !transfer.protected
			})
			.max_by_key(|transfer| {
				(
					transfer.size.saturating_sub(transfer.downloaded),
					transfer.id.clone(),
				)
			});

		if let Some(transfer) = largest {
			steps.push(Step::new(
				catalogue::DISK_PRESSURE,
				transfer_target(&transfer.id),
				format!(
					"Hold the largest new transfer while the disk is short: {}",
					transfer.name
				),
				json!(ClientParams {
					client: transfer.client.clone(),
					id: transfer.id.clone(),
					to: None,
					from: None,
				}),
			));
		}
	}

	steps
}

/// The order of one client's queue, as the policy wants it: a show that has nothing on disk yet
/// first, from its earliest missing episode, then the earliest season, then whatever finishes a
/// season. Lower sorts first.
fn order_key(world: &World, transfer: &TransferView) -> (bool, i64, i64, String) {
	let row = world.rows.iter().find(|row| {
		row.transfer.as_ref().is_some_and(|(client, id)| {
			*client == transfer.client && id.eq_ignore_ascii_case(&transfer.id)
		})
	});
	let has_files = row
		.and_then(|row| Some(((row.app.clone()), row.series_id?)))
		.and_then(|key| world.series_with_files.get(&key).copied())
		.unwrap_or(true);
	let season = row.and_then(|row| row.season).unwrap_or(i64::MAX);
	let left = i64::try_from(transfer.size.saturating_sub(transfer.downloaded)).unwrap_or(i64::MAX);

	(has_files, season, left, transfer.id.clone())
}

/// The queue order of every client that can reorder: idle transfers that hold a slot go to the
/// bottom, and the one the policy wants first goes to the top. A few moves a pass at most; a client
/// whose probe found no ordering calls is left alone.
#[must_use]
pub fn order(world: &World, rules: &Rules) -> Vec<Step> {
	let mut steps = Vec::new();

	for client in &world.clients {
		if !client.capabilities.is_some_and(|can| can.reorder) || !client.reachable {
			continue;
		}

		let mine: Vec<&TransferView> = world
			.transfers
			.iter()
			.filter(|transfer| transfer.client == client.name)
			.collect();
		let waiting = mine
			.iter()
			.filter(|transfer| transfer.state == Some(TransferState::Queued))
			.count();

		if waiting == 0 {
			continue;
		}

		let mut moves = Vec::new();

		for transfer in &mine {
			let idle = transfer.active()
				&& world.now - transfer.last_progress_at.unwrap_or(transfer.state_since)
					>= rules.idle_slot_ms;

			if idle {
				moves.push((*transfer, QueueMove::Bottom));
			}
		}

		let first = mine
			.iter()
			.filter(|transfer| transfer.state == Some(TransferState::Queued))
			.min_by_key(|transfer| order_key(world, transfer));

		// A client counts its places from 0 or from 1: the top is the lowest place it lists. One
		// with no place can't be moved and read back, so it is not moved
		let top = mine
			.iter()
			.filter_map(|transfer| transfer.queue_position)
			.min();

		if let Some(first) = first
			&& first.queue_position.is_some_and(|place| Some(place) != top)
		{
			moves.push((*first, QueueMove::Top));
		}

		for (transfer, to) in moves.into_iter().take(rules.moves_per_pass) {
			steps.push(Step::new(
				catalogue::QUEUE_ORDER,
				transfer_target(&transfer.id),
				format!(
					"Move {} to the {} of the queue",
					transfer.name,
					catalogue::move_name(to)
				),
				move_params(&transfer.client, &transfer.id, to, transfer.queue_position),
			));
		}
	}

	steps
}
