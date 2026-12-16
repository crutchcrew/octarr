//! Every playbook and every guard through a real kernel, over a fake of the apps that keeps what
//! each write did and holds every write to its permit.

mod guards;
mod live;
mod playbooks;
mod proposals;
mod search;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use axum::Router;
use octarr_core::actions::{
	ActionView, Actor, Filter, Kernel, Mode, Outcome, OutcomeKind, PlaybookMode, ServiceActions,
	Status, WritePermit,
};
use octarr_core::apps::Kind;
use octarr_core::db::{Database, DbOptions, MigrationSet, ServiceDatabase};
use octarr_core::events::Events;
use octarr_core::jobs::Job;
use octarr_core::metrics::Registry;
use octarr_core::service::{
	BoxFuture, Context, Head, MountError, NavEntry, Needs, Registrar, Service, Summary,
	SummaryError, SummaryStatus, SummaryThreads,
};
use octarr_tentacles::Instant;
use octarr_tentacles::download::{Capabilities, QueueMove, TRANSFER, TransferState, operation};
use octarr_tentacles::sonarr::{
	Release, Removal, operation as arr, queue_row_target, release_target, season_target,
};
use tokio::sync::{Notify, oneshot};

use super::catalogue;
use super::detect::Step;
use super::heal;
use super::pipeline::{ClientAct, Pipeline, PortError, Queue, RowFacts, Scope, TransferFacts};
use super::world::{ClientView, HOUR_MS, RowView, SeasonView, TransferView, World};
use crate::cause::Cause;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const SONARR: &str = "shows";
const CLIENT: &str = "torrents";
const NOW: i64 = 1_800_000_000_000;

/// What the fake apps hold, and what was done to them.
#[derive(Debug, Default)]
#[expect(
	clippy::struct_excessive_bools,
	reason = "Each flag is one way a test makes the fake apps misbehave, set on its own"
)]
struct Apps {
	rows: BTreeMap<String, Vec<RowFacts>>,
	transfers: BTreeMap<String, TransferFacts>,
	capabilities: Capabilities,
	free: Option<u64>,
	tracked: u64,
	releases: Vec<Release>,
	monitored: BTreeMap<(i64, i64), bool>,
	/// Every write, in order, as `<operation> <target>`.
	writes: Vec<String>,
	removals: Vec<(i64, Removal)>,
	searches: Vec<Scope>,
	/// The next write fails before it is sent.
	refuse_next: bool,
	/// A client does not answer.
	client_down: bool,
	/// An arr's queue moves while its pages are walked, as the live pipeline reports it.
	queue_moved: bool,
	/// Copies held by clients other than [`CLIENT`], by client name.
	elsewhere: Vec<(String, TransferFacts)>,
	/// The client answers a move and moves nothing.
	stuck_queue: bool,
	/// After the next move, the first read of the client is followed at once by the last
	/// transfer in its queue leaving it: the queue shrinks between two reads.
	shrink_after_move: bool,
	shrink_armed: bool,
}

impl Apps {
	/// The shrink [`Apps::shrink_after_move`] sets up, once: the transfer in the last place
	/// leaves the queue.
	fn shrink_if_armed(&mut self) {
		if !std::mem::take(&mut self.shrink_armed) {
			return;
		}

		let last = self
			.transfers
			.iter()
			.filter_map(|(key, transfer)| Some((transfer.queue_position?, key.clone())))
			.max()
			.map(|(_, key)| key);

		if let Some(last) = last {
			self.transfers.remove(&last);
		}
	}

	/// Moves `id` in [`CLIENT`]'s queue as a client does: the others it passes shift by one.
	fn reorder(&mut self, id: &str, to: QueueMove) {
		let mut order: Vec<(u32, String)> = self
			.transfers
			.iter()
			.filter_map(|(key, transfer)| Some((transfer.queue_position?, key.clone())))
			.collect();
		order.sort();
		let Some(first) = order.first().map(|(place, _)| *place) else {
			return;
		};
		let Some(at) = order.iter().position(|(_, key)| key == id) else {
			return;
		};
		let moving = order.remove(at);
		let to = match to {
			QueueMove::Top => 0,
			QueueMove::Up => at.saturating_sub(1),
			QueueMove::Down => (at + 1).min(order.len()),
			QueueMove::Bottom => order.len(),
		};
		order.insert(to, moving);

		for (offset, (_, key)) in order.iter().enumerate() {
			if let Some(transfer) = self.transfers.get_mut(key) {
				transfer.queue_position = Some(first + u32::try_from(offset).unwrap_or(u32::MAX));
			}
		}
	}
}

/// The apps, faked.
#[derive(Debug, Default)]
struct Fake {
	apps: Mutex<Apps>,
	/// While set, a write applies its change and then waits, as one a crash cuts off would.
	hold: AtomicBool,
	entered: Mutex<Option<oneshot::Sender<()>>>,
	release: Notify,
}

impl Fake {
	fn with(change: impl FnOnce(&mut Apps)) -> Arc<Self> {
		let fake = Arc::new(Self::default());
		fake.change(change);
		fake
	}

	fn change(&self, change: impl FnOnce(&mut Apps)) {
		change(&mut self.apps.lock().unwrap_or_else(PoisonError::into_inner));
	}

	fn read<T>(&self, read: impl FnOnce(&Apps) -> T) -> T {
		read(&self.apps.lock().unwrap_or_else(PoisonError::into_inner))
	}

	fn writes(&self) -> Vec<String> {
		self.read(|apps| apps.writes.clone())
	}

	/// Takes one request off `permit` for `operation` on `target`, as a tentacle does.
	fn spend(
		&self,
		permit: &WritePermit,
		operation: &str,
		app: &str,
		target: &octarr_core::actions::Target,
	) -> Result<(), PortError> {
		if std::mem::take(
			&mut self
				.apps
				.lock()
				.unwrap_or_else(PoisonError::into_inner)
				.refuse_next,
		) {
			return Err(PortError::not_sent("the app refused the connection"));
		}

		permit
			.take(operation, app, (&target.kind, &target.id))
			.map(|_| ())
			.map_err(|refusal| PortError::not_sent(format!("permit: {}", refusal.as_str())))
	}

	async fn after_write(&self) {
		if self.hold.load(Ordering::Acquire) {
			if let Some(entered) = self
				.entered
				.lock()
				.unwrap_or_else(PoisonError::into_inner)
				.take()
			{
				let _ = entered.send(());
			}
			self.release.notified().await;
		}
	}
}

type Answer<'a, T> = BoxFuture<'a, Result<T, PortError>>;

impl Pipeline for Fake {
	fn rows<'a>(&'a self, app: &'a str) -> Answer<'a, Vec<RowFacts>> {
		Box::pin(
			async move { Ok(self.read(|apps| apps.rows.get(app).cloned().unwrap_or_default())) },
		)
	}

	fn row<'a>(&'a self, app: &'a str, id: i64) -> Answer<'a, Option<RowFacts>> {
		Box::pin(async move {
			Ok(self.read(|apps| {
				apps.rows
					.get(app)
					.and_then(|rows| rows.iter().find(|row| row.id == id).cloned())
			}))
		})
	}

	fn served<'a>(&'a self, id: &'a str) -> Answer<'a, Vec<(String, RowFacts)>> {
		Box::pin(async move {
			if self.read(|apps| apps.queue_moved) {
				return Err(PortError::new("a queue moved while it was read"));
			}

			Ok(self.read(|apps| {
				apps.rows
					.iter()
					.flat_map(|(app, rows)| rows.iter().map(move |row| (app.clone(), row.clone())))
					.filter(|(_, row)| {
						row.download_id
							.as_deref()
							.is_some_and(|download| download.eq_ignore_ascii_case(id))
					})
					.collect()
			}))
		})
	}

	fn transfer<'a>(&'a self, client: &'a str, id: &'a str) -> Answer<'a, Option<TransferFacts>> {
		Box::pin(async move {
			let mut apps = self.apps.lock().unwrap_or_else(PoisonError::into_inner);
			let found = apps.transfers.get(&id.to_ascii_lowercase()).cloned();
			apps.shrink_if_armed();
			drop(apps);

			Ok(self.read(|apps| {
				if client == CLIENT {
					return found;
				}

				apps.elsewhere
					.iter()
					.find(|(name, transfer)| name == client && transfer.id.eq_ignore_ascii_case(id))
					.map(|(_, transfer)| transfer.clone())
			}))
		})
	}

	fn knows_client(&self, name: &str) -> bool {
		name == CLIENT || self.read(|apps| apps.elsewhere.iter().any(|(other, _)| other == name))
	}

	fn holders<'a>(&'a self, id: &'a str) -> Answer<'a, Vec<(String, TransferFacts)>> {
		Box::pin(async move {
			if self.read(|apps| apps.client_down) {
				return Err(PortError::not_sent("a client does not answer"));
			}

			Ok(self.read(|apps| {
				apps.transfers
					.get(&id.to_ascii_lowercase())
					.map(|transfer| (CLIENT.to_owned(), transfer.clone()))
					.into_iter()
					.chain(
						apps.elsewhere
							.iter()
							.filter(|(_, transfer)| transfer.id.eq_ignore_ascii_case(id))
							.cloned(),
					)
					.collect()
			}))
		})
	}

	fn queue_of<'a>(&'a self, _: &'a str, id: &'a str) -> Answer<'a, Queue> {
		Box::pin(async move {
			let mut apps = self.apps.lock().unwrap_or_else(PoisonError::into_inner);
			let queue = Queue::of(id, apps.transfers.values());
			apps.shrink_if_armed();

			Ok(queue)
		})
	}

	fn capabilities<'a>(&'a self, _: &'a str) -> Answer<'a, Capabilities> {
		Box::pin(async move { Ok(self.read(|apps| apps.capabilities)) })
	}

	fn tracked(&self) -> Answer<'_, u64> {
		Box::pin(async move { Ok(self.read(|apps| apps.tracked)) })
	}

	fn free_space<'a>(&'a self, _: &'a str) -> Answer<'a, Option<u64>> {
		Box::pin(async move { Ok(self.read(|apps| apps.free)) })
	}

	fn releases<'a>(&'a self, _: &'a str, scope: Scope) -> Answer<'a, Vec<Release>> {
		Box::pin(async move {
			Ok(self.read(|apps| apps.releases.clone()))
				.inspect(|_| self.change(|apps| apps.searches.push(scope)))
		})
	}

	fn season_monitored<'a>(
		&'a self,
		_: &'a str,
		series: i64,
		season: i64,
	) -> Answer<'a, Option<bool>> {
		Box::pin(
			async move { Ok(self.read(|apps| apps.monitored.get(&(series, season)).copied())) },
		)
	}

	fn grab<'a>(
		&'a self,
		permit: &'a WritePermit,
		app: &'a str,
		indexer_id: i64,
		guid: &'a str,
	) -> Answer<'a, ()> {
		Box::pin(async move {
			let target = release_target(indexer_id, guid);
			self.spend(permit, arr::GRAB, app, &target)?;
			self.change(|apps| {
				let release = apps
					.releases
					.iter()
					.find(|release| release.guid == guid)
					.cloned();
				let id = 900 + i64::try_from(apps.writes.len()).unwrap_or_default();
				apps.writes.push(format!("{} {}", arr::GRAB, target.id));
				apps.rows.entry(app.to_owned()).or_default().push(RowFacts {
					id,
					download_id: release
						.as_ref()
						.and_then(|release| release.info_hash.clone()),
					title: release.and_then(|release| release.title),
					..RowFacts::default()
				});
			});
			self.after_write().await;
			Ok(())
		})
	}

	fn remove_row<'a>(
		&'a self,
		permit: &'a WritePermit,
		app: &'a str,
		id: i64,
		removal: Removal,
	) -> Answer<'a, ()> {
		Box::pin(async move {
			self.spend(permit, arr::REMOVE_FROM_QUEUE, app, &queue_row_target(id))?;
			self.change(|apps| {
				let rows = apps.rows.entry(app.to_owned()).or_default();
				let download = rows
					.iter()
					.find(|row| row.id == id)
					.and_then(|row| row.download_id.clone());
				rows.retain(|row| row.id != id);
				if removal.remove_from_client
					&& let Some(download) = download
				{
					apps.transfers.remove(&download.to_ascii_lowercase());
				}
				apps.writes.push(format!("{} {id}", arr::REMOVE_FROM_QUEUE));
				apps.removals.push((id, removal));
			});
			self.after_write().await;
			Ok(())
		})
	}

	fn monitor_season<'a>(
		&'a self,
		permit: &'a WritePermit,
		app: &'a str,
		series: i64,
		season: i64,
	) -> Answer<'a, ()> {
		Box::pin(async move {
			let target = season_target(series, season);
			self.spend(permit, arr::MONITOR_SEASON, app, &target)?;
			self.change(|apps| {
				apps.monitored.insert((series, season), true);
				apps.writes
					.push(format!("{} {}", arr::MONITOR_SEASON, target.id));
			});
			Ok(())
		})
	}

	fn client_act<'a>(
		&'a self,
		permit: &'a WritePermit,
		client: &'a str,
		id: &'a str,
		act: ClientAct,
	) -> Answer<'a, ()> {
		Box::pin(async move {
			let (op, state) = match act {
				ClientAct::Pause => (operation::PAUSE, Some(TransferState::Paused)),
				ClientAct::Resume => (operation::RESUME, Some(TransferState::Downloading)),
				ClientAct::Recheck => (operation::RECHECK, Some(TransferState::Checking)),
				ClientAct::Reorder(_) => (operation::REORDER, None),
			};
			self.spend(
				permit,
				op,
				client,
				&octarr_core::actions::Target::new(TRANSFER, id),
			)?;
			self.change(|apps| {
				if let Some(transfer) = apps.transfers.get_mut(&id.to_ascii_lowercase())
					&& let Some(state) = state
				{
					transfer.state = state;
				}
				if let ClientAct::Reorder(to) = act {
					if !apps.stuck_queue {
						apps.reorder(&id.to_ascii_lowercase(), to);
					}
					apps.shrink_armed = apps.shrink_after_move;
				}
				apps.writes.push(format!("{op} {id}"));
			});
			Ok(())
		})
	}
}

/// A directory of the test's own, removed at the end.
struct Scratch(PathBuf);

impl Scratch {
	fn new(name: &str) -> std::io::Result<Self> {
		let stamp = SystemTime::now()
			.duration_since(SystemTime::UNIX_EPOCH)
			.unwrap_or_default()
			.as_nanos();
		let path = std::env::temp_dir().join(format!(
			"octarr-healer-repair-{}-{name}-{stamp}",
			std::process::id()
		));
		std::fs::create_dir_all(&path)?;
		Ok(Self(path))
	}
}

impl Drop for Scratch {
	fn drop(&mut self) {
		let _ = std::fs::remove_dir_all(&self.0);
	}
}

/// A service called `healer` that does nothing but hand its way to the kernel over, so the
/// playbooks register and propose exactly as the healer's do.
#[derive(Clone, Default)]
struct Stand(Arc<Mutex<Option<(ServiceActions, ServiceDatabase, Context)>>>);

impl Service for Stand {
	fn id(&self) -> &'static str {
		"healer"
	}

	fn title(&self) -> &'static str {
		"Healer"
	}

	fn needs(&self) -> Needs {
		Needs::new().uses([
			Kind::Sonarr,
			Kind::Radarr,
			Kind::QBittorrent,
			Kind::Transmission,
		])
	}

	fn migrations(&self) -> MigrationSet {
		crate::service::MIGRATIONS
	}

	fn navigation(&self) -> Vec<NavEntry> {
		Vec::new()
	}

	fn routes(&self, context: &Context) -> Result<Router, MountError> {
		*self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some((
			context.actions().clone(),
			context.db().clone(),
			context.clone(),
		));
		Ok(Router::new())
	}

	fn jobs(&self, _: &Context) -> Result<Vec<Job>, MountError> {
		Ok(Vec::new())
	}

	fn summary<'a>(
		&'a self,
		_: &'a Context,
		_: Instant,
	) -> BoxFuture<'a, Result<Summary, SummaryError>> {
		Box::pin(async { Ok(Summary::new(SummaryStatus::Ok, "Standing in")) })
	}
}

/// The playbooks registered with a kernel of their own over the fake apps.
struct Rig {
	dir: Scratch,
	db: Database,
	kernel: Kernel,
	actions: ServiceActions,
	/// The healer's own tables.
	healer_db: ServiceDatabase,
	/// The stand's context, whose apps the live pipeline reads.
	context: Context,
	/// The mounted services, to hand them apps.
	services: octarr_core::service::Services,
	fake: Arc<Fake>,
}

impl Rig {
	/// The playbooks as a fresh install has them: each one observing.
	async fn fresh(name: &str, fake: Arc<Fake>) -> Result<Self, Box<dyn std::error::Error>> {
		let dir = Scratch::new(name)?;
		let db = Database::open(dir.0.join("octarr.db"), DbOptions::default()).await?;
		let kernel = Kernel::new(db.clone(), Events::new(0));
		let stand = Stand::default();
		let mut registrar = Registrar::new().with_actions(kernel.clone());
		registrar.register(stand.clone())?;
		db.migrate(&registrar.migrations()).await?;
		let (services, _) = registrar.mount(&Head {
			db: db.clone(),
			registry: Registry::new(),
			summaries: SummaryThreads::Caller,
		})?;
		let (actions, healer_db, context) = stand
			.0
			.lock()
			.unwrap_or_else(PoisonError::into_inner)
			.clone()
			.ok_or("the stand was not mounted")?;
		let pipeline: Arc<dyn Pipeline> = fake.clone();
		heal::register(&actions, &pipeline)?;

		Ok(Self {
			dir,
			db,
			kernel,
			actions,
			healer_db,
			context,
			services,
			fake,
		})
	}

	/// The playbooks with the owner's go-ahead: the kernel in `mode`, every playbook enabled.
	async fn enabled(
		name: &str,
		mode: Mode,
		fake: Arc<Fake>,
	) -> Result<Self, Box<dyn std::error::Error>> {
		let rig = Self::fresh(name, fake).await?;
		let owner = Actor::user("owner");
		rig.kernel.set_mode(mode, &owner).await?;

		for spec in catalogue::ALL {
			rig.kernel
				.set_playbook_mode("healer", Some(spec.name), Some(PlaybookMode::Auto), &owner)
				.await?;
		}

		Ok(rig)
	}

	async fn propose(&self, step: Step) -> Result<Outcome, Box<dyn std::error::Error>> {
		Ok(self.actions.propose(step.proposal).await?)
	}

	async fn ledger(&self) -> Result<Vec<ActionView>, Box<dyn std::error::Error>> {
		Ok(self
			.kernel
			.list(Filter {
				service: Some("healer".to_owned()),
				..Filter::default()
			})
			.await?)
	}
}

fn row(id: i64, download: &str, cause: Option<Cause>) -> RowView {
	RowView {
		app: SONARR.to_owned(),
		id,
		series_id: Some(5),
		season: Some(1),
		episode_id: Some(50 + id),
		title: Some(format!("Example Show S01E{id:02}")),
		download_id: Some(download.to_ascii_uppercase()),
		transfer: Some((CLIENT.to_owned(), download.to_owned())),
		cause,
		first_seen_at: NOW - 30 * HOUR_MS,
		..RowView::default()
	}
}

fn transfer(id: &str, state: TransferState, permille: u16) -> TransferView {
	TransferView {
		client: CLIENT.to_owned(),
		id: id.to_owned(),
		name: format!("transfer {id}"),
		state: Some(state),
		progress_permille: permille,
		size: 1_000,
		downloaded: u64::from(permille),
		added_at: Some(NOW - 30 * HOUR_MS),
		state_since: NOW - 30 * HOUR_MS,
		joined: true,
		..TransferView::default()
	}
}

fn client() -> ClientView {
	ClientView {
		name: CLIENT.to_owned(),
		reachable: true,
		capabilities: None,
		free_space: None,
	}
}

/// The fake's side of `row` and `transfer`: what a playbook reads back.
fn facts(row: &RowView, transfer: &TransferView) -> (RowFacts, TransferFacts) {
	(
		RowFacts {
			id: row.id,
			download_id: row.download_id.clone(),
			title: row.title.clone(),
			series_id: row.series_id,
			episode_id: row.episode_id,
			movie_id: row.movie_id,
			has_file: row.has_file,
			client: row.transfer.as_ref().map(|(client, _)| client.clone()),
		},
		TransferFacts {
			id: transfer.id.clone(),
			state: transfer.state.unwrap_or(TransferState::Queued),
			progress: f64::from(transfer.progress_permille) / 1000.0,
			downloaded: transfer.downloaded,
			size: transfer.size,
			seeds: transfer.seeds,
			private: transfer.private,
			category: None,
			queue_position: transfer.queue_position,
		},
	)
}

/// A world of `rows` and `transfers`, and the fake apps holding the same.
fn world_and_apps(rows: Vec<RowView>, transfers: Vec<TransferView>) -> (World, Arc<Fake>) {
	let fake = Fake::with(|apps| {
		apps.tracked = 1_000;

		for row in &rows {
			if let Some(transfer) = transfers.iter().find(|transfer| {
				row.transfer
					.as_ref()
					.is_some_and(|(_, id)| id.eq_ignore_ascii_case(&transfer.id))
			}) {
				let (row, transfer) = facts(row, transfer);
				apps.transfers
					.insert(transfer.id.to_ascii_lowercase(), transfer);
				apps.rows.entry(SONARR.to_owned()).or_default().push(row);
			} else {
				apps.rows
					.entry(SONARR.to_owned())
					.or_default()
					.push(RowFacts {
						id: row.id,
						download_id: row.download_id.clone(),
						title: row.title.clone(),
						series_id: row.series_id,
						episode_id: row.episode_id,
						movie_id: row.movie_id,
						has_file: row.has_file,
						client: None,
					});
			}
		}
	});

	(
		World {
			now: NOW,
			rows,
			transfers,
			clients: vec![client()],
			..World::default()
		},
		fake,
	)
}

fn season(series: i64, number: i64, not_covered: u32) -> SeasonView {
	SeasonView {
		app: SONARR.to_owned(),
		series_id: series,
		number,
		monitored: false,
		aired: not_covered,
		not_covered,
		estimated_bytes: u64::from(not_covered) * 1_000_000_000,
		owner_choice: false,
		as_requested: false,
	}
}

fn kinds(outcomes: &[Outcome]) -> Vec<OutcomeKind> {
	outcomes.iter().map(|outcome| outcome.result).collect()
}

fn statuses(ledger: &[ActionView]) -> Vec<(String, Status)> {
	ledger
		.iter()
		.map(|view| (view.playbook.clone(), view.status))
		.collect()
}
