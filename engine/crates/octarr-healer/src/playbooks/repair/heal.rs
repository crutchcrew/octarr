//! One pass of the playbooks: the world the observe pass left, what the ledger says was done, and
//! each step found proposed to the kernel on its own, which judges, asks or sends it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use octarr_core::actions::{
	ActionError, ActionView, DecisionDraft, Outcome, Proposal, ServiceActions, Status, Target,
};
use octarr_tentacles::download::TRANSFER;
use serde_json::{Value, json};

use super::catalogue;
use super::detect::{self, Done, Step, Strikes};
use super::handlers::Book;
use super::pipeline::Pipeline;
use super::search;
use super::world::{HOUR_MS, Rules, World};
use crate::state::ItemKey;

/// How many ledger rows one pass reads back, per service.
const LEDGER_ROWS: u32 = 1_000;

/// How far back the grabs of a release count towards a loop.
const LOOP_WINDOW_MS: i64 = 7 * 24 * HOUR_MS;

/// How long a step recorded and not sent is not proposed again: an observe-only playbook writes
/// one row per thing it would do, not one per pass.
const QUIET_MS: i64 = 6 * HOUR_MS;

/// What the playbooks keep between passes.
#[derive(Debug, Default)]
pub struct State {
	strikes: Strikes,
	search: search::Memory,
	holds: Holds,
}

/// What each transfer the queues carried was for, by client and transfer id in lower case, and
/// which of them the Downloads service removed. The healer keeps it in its database: a restart
/// must not let the items of a transfer removed by hand be grabbed again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Holds(pub BTreeMap<(String, String), Carried>);

/// One transfer the queues carried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Carried {
	pub title: Option<String>,
	/// The items it was for, each with the arr it belongs to.
	pub items: Vec<(String, ItemKey)>,
	/// The Downloads service removed it: its items are not searched on the healer's own.
	pub removed: bool,
}

impl Carried {
	/// The arrs whose items it was for, each once.
	#[must_use]
	pub fn apps(&self) -> BTreeSet<&str> {
		self.items.iter().map(|(app, _)| app.as_str()).collect()
	}
}

impl Holds {
	/// Whether `key` of `app` waits for the owner: its transfer was removed by hand.
	#[must_use]
	pub fn holds(&self, app: &str, key: ItemKey) -> bool {
		self.0.values().any(|carried| {
			carried.removed
				&& carried
					.items
					.iter()
					.any(|(owner, held)| owner == app && *held == key)
		})
	}
}

/// Registers every playbook of the catalogue with the kernel, each observing until the owner
/// enables it. A name taken already (a second mount) is left as it is.
///
/// # Errors
///
/// [`ActionError`] other than a name taken.
pub fn register(actions: &ServiceActions, pipeline: &Arc<dyn Pipeline>) -> Result<(), ActionError> {
	for spec in catalogue::ALL {
		match actions.register(spec.name, Book::playbook(spec, Arc::clone(pipeline))) {
			Ok(()) => {}
			Err(ActionError::Invalid(why)) if why.contains("twice") => {}
			Err(error) => return Err(error),
		}
	}

	Ok(())
}

fn param<'a>(view: &'a ActionView, key: &str) -> Option<&'a str> {
	view.params.get(key).and_then(Value::as_str)
}

/// What the healer's own ledger says was done already.
#[must_use]
pub fn done_of(ledger: &[ActionView], now: i64) -> Done {
	let mut done = Done::default();

	for view in ledger {
		let Some(spec) = catalogue::find(&view.playbook) else {
			continue;
		};
		let sent = matches!(
			view.status,
			Status::Succeeded | Status::Executing | Status::NeedsReverify | Status::Pending
		);

		match spec.name {
			"f-q4-recheck" if sent || view.status == Status::Shadow => {
				done.rechecked.insert(view.target.id.to_ascii_lowercase());
			}
			"f-r7-report" => {
				if let (Some(app), Some(series)) = (
					param(view, "app"),
					view.params.get("seriesId").and_then(Value::as_i64),
				) {
					done.reported.insert(format!("{app}/{series}"));
				}
			}
			"f-d6-escalate" => {
				if let Some(title) = param(view, "title") {
					done.loops_escalated.insert(title.to_owned());
				}
			}
			_ if matches!(spec.act, catalogue::Act::Grab)
				&& sent
				&& now - view.created_at <= LOOP_WINDOW_MS =>
			{
				if let Some(title) = param(view, "title") {
					*done.grabs.entry(title.to_owned()).or_default() += 1;
				}
			}
			_ => {}
		}
	}

	done
}

/// The steps of the ledger that are not to be proposed again yet: recorded and not sent, or
/// waiting, lately.
fn quiet(ledger: &[ActionView], now: i64) -> BTreeSet<(String, String, String)> {
	ledger
		.iter()
		.filter(|view| {
			let recent = now - view.created_at < QUIET_MS;
			let open = matches!(
				view.status,
				Status::Pending | Status::Executing | Status::NeedsReverify
			);

			open || (recent
				&& matches!(
					view.status,
					Status::Shadow | Status::Blocked | Status::Succeeded
				))
		})
		.map(|view| {
			(
				view.playbook.clone(),
				view.target.kind.clone(),
				view.target.id.clone(),
			)
		})
		.collect()
}

/// The transfers the Downloads service removed, by client and id in lower case: the healer
/// neither reports them as changed from outside nor grabs their items again on its own.
#[must_use]
pub fn removed_by_downloads(ledger: &[ActionView]) -> BTreeSet<(String, String)> {
	ledger
		.iter()
		.filter(|view| {
			view.target.kind == TRANSFER
				&& view.playbook.starts_with("remove")
				&& matches!(
					view.status,
					Status::Succeeded | Status::Executing | Status::NeedsReverify
				)
		})
		.filter_map(|view| {
			Some((
				param(view, "client")?.to_owned(),
				view.target.id.to_ascii_lowercase(),
			))
		})
		.collect()
}

impl State {
	/// The state after a restart: no strikes and no search memory, but every hold kept.
	#[must_use]
	pub fn restored(holds: Holds) -> Self {
		Self {
			holds,
			..Self::default()
		}
	}

	/// What the healer keeps in its database.
	#[must_use]
	pub const fn holds(&self) -> &Holds {
		&self.holds
	}

	/// Learns what each transfer of `world` is for, and holds the items of the ones the Downloads
	/// service removed. Returns the asks to send: one per removed transfer, once.
	fn coordinate(&mut self, world: &World, removed: &BTreeSet<(String, String)>) -> Vec<Step> {
		let mut steps = Vec::new();
		let present: BTreeSet<(String, String)> = world
			.transfers
			.iter()
			.map(|transfer| (transfer.client.clone(), transfer.id.to_ascii_lowercase()))
			.collect();

		for (key, carried) in &mut self.holds.0 {
			if carried.removed || present.contains(key) || !removed.contains(key) {
				continue;
			}

			carried.removed = true;
			let (client, id) = key;
			let title = carried.title.as_deref().unwrap_or("a download");
			steps.push(Step {
				spec: catalogue::REMOVED_ELSEWHERE,
				proposal: Proposal::new(
					catalogue::REMOVED_ELSEWHERE.name,
					Target::new(TRANSFER, id.clone()),
					format!("Removed on the Downloads page: {title}"),
				)
				.params(json!({ "client": client, "apps": carried.apps(), "title": carried.title }))
				.ask(DecisionDraft {
					title: Some("A download was removed by hand".to_owned()),
					summary: Some(format!(
						"{title} was removed on the Downloads page. octarr does not grab it again \
						 on its own: fill or replace it from the agent or the arr if it is still \
						 wanted."
					)),
					incident_key: Some(format!("removed_elsewhere:{client}/{id}")),
					deadline_seconds: None,
				}),
			});
		}

		// A transfer still there holds nothing, even one added again after a removal; a removed
		// one holds its items while any of them is still wanted
		self.holds.0.retain(|key, carried| {
			if present.contains(key) {
				carried.removed = false;
				return true;
			}

			carried.removed
				&& carried.items.iter().any(|(app, key)| {
					world
						.items
						.iter()
						.any(|item| item.app == *app && item.key == *key)
				})
		});

		for row in &world.rows {
			let Some((client, id)) = &row.transfer else {
				continue;
			};
			let key = match (row.series_id, row.episode_id, row.movie_id) {
				(Some(series), Some(episode), _) => Some(ItemKey::Episode {
					series: u64::try_from(series).unwrap_or_default(),
					episode: u64::try_from(episode).unwrap_or_default(),
				}),
				(_, _, Some(movie)) => Some(ItemKey::Movie {
					movie: u64::try_from(movie).unwrap_or_default(),
				}),
				_ => None,
			};
			let carried = self
				.holds
				.0
				.entry((client.clone(), id.to_ascii_lowercase()))
				.or_insert_with(|| Carried {
					title: row.title.clone(),
					items: Vec::new(),
					removed: false,
				});

			if let Some(key) = key.map(|key| (row.app.clone(), key))
				&& !carried.items.contains(&key)
			{
				carried.items.push(key);
			}
		}

		steps
	}
}

/// The world as the detectors see it: the clients' free space and what they can do filled in.
async fn surveyed(mut world: World, pipeline: &dyn Pipeline) -> World {
	for client in &mut world.clients {
		if !client.reachable {
			continue;
		}

		client.capabilities = pipeline.capabilities(&client.name).await.ok();
		client.free_space = pipeline.free_space(&client.name).await.ok().flatten();
	}

	world
}

/// Every step one pass finds, in the order they are proposed: the queue's repairs first, then
/// coverage, disk and order, then at most one search.
///
/// # Errors
///
/// When the ledger can't be read: nothing is proposed.
pub async fn steps(
	world: World,
	rules: &Rules,
	state: &mut State,
	pipeline: &dyn Pipeline,
	actions: &ServiceActions,
) -> Result<Vec<Step>, ActionError> {
	let own = actions.ledger(actions.service(), None, LEDGER_ROWS).await?;
	let downloads = actions.ledger("downloads", None, LEDGER_ROWS).await?;
	let done = done_of(&own, world.now);
	let quiet = quiet(&own, world.now);
	let mut world = surveyed(world, pipeline).await;
	let mut steps = state.coordinate(&world, &removed_by_downloads(&downloads));

	state.strikes.prune(&world);
	steps.extend(detect::queue(&world, rules, &mut state.strikes, &done));
	steps.extend(detect::blockers(&world));
	steps.extend(detect::loops(&world, rules, &done));
	steps.extend(detect::coverage(&world, rules, &done));
	steps.extend(detect::disk(&world, rules));
	steps.extend(detect::order(&world, rules));

	world
		.items
		.retain(|item| !state.holds.holds(&item.app, item.key));

	// A failed search proposes nothing: its item is searched again on its turn
	if let Ok(found) = search::search(&world, rules, &mut state.search, pipeline, &done).await {
		steps.extend(found);
	}

	Ok(steps
		.into_iter()
		.filter(|step| {
			!quiet.contains(&(
				step.spec.name.to_owned(),
				step.proposal.target.kind.clone(),
				step.proposal.target.id.clone(),
			))
		})
		.collect())
}

/// Proposes each of `steps` on its own, as the healer's playbook. A step the kernel refuses is
/// skipped; the others still go.
pub async fn propose(actions: &ServiceActions, steps: Vec<Step>) -> BTreeMap<String, Outcome> {
	let mut outcomes = BTreeMap::new();

	for step in steps {
		let key = format!(
			"{}:{}/{}",
			step.spec.name, step.proposal.target.kind, step.proposal.target.id
		);

		if let Ok(outcome) = actions.propose(step.proposal).await {
			outcomes.insert(key, outcome);
		}
	}

	outcomes
}

/// One pass: the steps found in `world`, each proposed.
///
/// # Errors
///
/// When the ledger can't be read.
pub async fn pass(
	world: World,
	rules: &Rules,
	state: &mut State,
	pipeline: &dyn Pipeline,
	actions: &ServiceActions,
) -> Result<BTreeMap<String, Outcome>, ActionError> {
	let steps = steps(world, rules, state, pipeline, actions).await?;

	Ok(propose(actions, steps).await)
}
