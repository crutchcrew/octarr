//! The reconcile job: read the apps, run a pass, keep what it found.
//!
//! Every minute it reads the queues and the download clients, as often as their request budget
//! allows. The libraries change slowly and cost a request per series, so they are read again
//! only every few minutes, or, for the app a webhook names, sooner. A source that does not
//! answer in full keeps its last complete read, marked stale.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use octarr_core::apps::Apps;
use octarr_core::jobs::{JobContext, JobError};
use octarr_core::log;
use octarr_core::service::Context;
use octarr_tentacles::download::TransferState;
use octarr_tentacles::radarr::Radarr;
use octarr_tentacles::sonarr::Sonarr;

use super::{Observed, Shared};
use crate::metrics::{Metrics, RunResult};
use crate::observe::carry;
use crate::observe::inspect::{self, DownloadFacts};
use crate::observe::model::{Library, LibraryApp, QueueRead, Reads};
use crate::observe::pass::{self, Surroundings};
use crate::observe::read;
use crate::settings::Settings;
use crate::store::{self, Written};
use crate::traffic;
use octarr_tentacles::http::pace::Pace;

/// How often a pass runs.
pub const RECONCILE_EVERY: Duration = Duration::from_mins(1);

/// How old the libraries' read may grow before a pass reads them again.
pub const FULL_EVERY: Duration = Duration::from_mins(5);

/// How soon after one webhook-led read of an app's library another may follow: hints that come
/// faster wait, and are read together.
pub const HINT_COOLDOWN: Duration = Duration::from_secs(30);

/// The most requests the queue and client reads may send to one source in any minute. Each
/// request waits for its place as it is sent ([`octarr_tentacles::http::pace`]).
pub const QUEUE_REQUESTS_PER_MINUTE: u64 = 6;

/// How long a queue or client read may wait for its places, beyond its own budget: two more
/// minutes, so a read of up to three minutes' requests still completes within a pass.
pub const PACE_ALLOWANCE: Duration = Duration::from_mins(2);

/// How long a pass may take before the runner gives up on it.
pub const TIMEOUT: Duration = Duration::from_secs(150);

/// How many finished downloads one pass looks into; the rest wait for the next.
const INSPECTIONS_PER_PASS: usize = 16;

fn millis(duration: Duration) -> i64 {
	i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// How long after a queue read that sent `cost` requests the next may start: a minute for every
/// [`QUEUE_REQUESTS_PER_MINUTE`] it sent. The pacing holds each request to the ceiling anyway;
/// this keeps a pass from starting a read that could only wait.
#[must_use]
pub fn queue_interval(cost: u64) -> i64 {
	let minutes = cost.div_ceil(QUEUE_REQUESTS_PER_MINUTE).max(1);

	i64::try_from(minutes)
		.unwrap_or(i64::MAX)
		.saturating_mul(millis(RECONCILE_EVERY))
}

/// One pass.
#[expect(
	clippy::too_many_lines,
	reason = "One pass in its order: decide, read, carry, run, save; each step is short"
)]
pub async fn run(
	context: Context,
	shared: Arc<Shared>,
	metrics: Arc<Metrics>,
	job: JobContext,
) -> Result<(), JobError> {
	let started_at = job.now_ms();
	let budgets = crate::web::preferences::budgets(context.db()).await?;
	let mut observed = shared.take();
	let memory = if let Some(memory) = observed.memory.take() {
		memory
	} else {
		// After a restart the wanted lists the last passes read stand in until each app's is
		// read again
		if observed.library.is_none() {
			observed.library = Some(wanted_only(store::load_wanted(context.db()).await?));
		}
		store::load_memory(context.db()).await?
	};

	let apps = context.apps();
	let settings = shared.settings();
	let sent_at_start = traffic::of(&apps);

	// What to read: the libraries when their read is old, or the apps a webhook named once
	// their cooldown is over; the queue once its last read's requests are paid for
	let last_library = observed.library.take();
	let due = last_library
		.as_ref()
		.is_none_or(|library| started_at - library.read_at >= millis(FULL_EVERY));
	let hinted = shared.take_hints(started_at, millis(HINT_COOLDOWN), due);
	let read_library = due || !hinted.is_empty();
	let skip: BTreeSet<String> = if due {
		BTreeSet::new()
	} else {
		library_names(&apps)
			.into_iter()
			.filter(|name| !hinted.contains(name))
			.collect()
	};
	let last_queue = observed.queue.take();
	let queue_due = last_queue
		.as_ref()
		.is_none_or(|queue| started_at - queue.read_at >= queue_interval(observed.queue_cost));
	let kind = if read_library { "full" } else { "queue" };

	// The queue and the libraries side by side, each on its own budget: a library that hangs
	// never holds the queue up, and a queue read that waits for its places never holds up the
	// libraries
	let pacer = shared.pacer.0.clone();
	let pace = Pace {
		horizon_ms: pacer.now_ms() + millis(PACE_ALLOWANCE),
		per_request: shared.read_budgets.queue,
		pacer: pacer.clone(),
	};
	let queue_read = async {
		if !queue_due {
			return None;
		}
		let before = pacer.total();
		let read = read::queue(
			&apps,
			&settings.vpn_apps,
			shared.read_budgets,
			&pace,
			started_at,
		)
		.await;
		Some((read, pacer.total() - before))
	};
	let library_read = async {
		if !read_library {
			return None;
		}
		Some(
			read::library(
				&apps,
				&settings.vpn_apps,
				shared.read_budgets,
				&skip,
				started_at,
			)
			.await,
		)
	};
	let (queue_read, library_read) = tokio::join!(queue_read, library_read);

	let mut reads = Reads::default();
	let mut queue_cost = observed.queue_cost;
	let queue = if let Some(((read, answered), cost)) = queue_read {
		queue_cost = cost;
		reads.merge(answered);
		carry::queue(read, last_queue.as_ref(), started_at)
	} else {
		last_queue
			.as_ref()
			.map_or_else(QueueRead::default, carry::reused)
	};

	let library = if let Some((read, answered)) = library_read {
		reads.merge(answered);
		let mut library = carry::library(read, last_library.as_ref(), &skip, started_at);
		if !due {
			// Only the apps a webhook named were read: the full read's clock runs on
			library.read_at = last_library
				.as_ref()
				.map_or(started_at, |last| last.read_at);
		}
		library
	} else {
		let mut library = last_library.clone().unwrap_or_default();
		// Only a complete read is carried; a failed one with nothing in its place stays stale,
		// and its stored rows are kept
		for app in &mut library.apps {
			app.carried = app.complete;
			app.wanted_read = false;
		}
		library
	};

	let surroundings = surroundings(
		settings,
		&apps,
		&queue,
		std::mem::take(&mut observed.downloads),
	)
	.await;

	let outcome = pass::run(
		&library,
		&queue,
		&reads,
		&surroundings,
		&memory,
		&budgets,
		started_at,
	);
	let finished_at = job.now_ms();
	let duration_ms = finished_at - started_at;
	let sent = traffic::of(&apps);

	let saved = store::save(
		context.db(),
		Written {
			kind,
			started_at,
			finished_at,
			requests: traffic::reads(&traffic::since(&sent_at_start, &sent)),
			outcome: &outcome,
			library: &library,
			library_read: read_library,
			queue: &queue,
			downloads: &surroundings.downloads,
		},
	)
	.await;

	match saved {
		Ok(_) => {
			metrics.passed(kind, &outcome, duration_ms, finished_at);
			shared.offer(crate::playbooks::repair::world::World::of_pass(
				&outcome, &library, &queue,
			));
			shared.keep(Observed {
				library: Some(library),
				memory: Some(outcome.memory),
				downloads: surroundings.downloads,
				queue: Some(queue),
				queue_cost,
			});
			// What followed the imports is checked against the library just read; a pass
			// already running takes it in
			let _ = context
				.jobs()
				.trigger(crate::playbooks::followup::OUTCOMES_JOB);
			Ok(())
		}
		Err(error) => {
			metrics.ran(kind, RunResult::Failed, duration_ms);
			// The clocks on disk are the last saved: the next pass starts from them, and reads
			// the libraries again
			shared.keep(Observed {
				downloads: surroundings.downloads,
				..Observed::default()
			});
			log::warn(format_args!("healer: a pass was not saved: {error}"));
			Err(error.into())
		}
	}
}

/// A library that holds nothing but the wanted lists read back from the database: no app in it
/// is complete, so none stands in for a library read, and its clock asks for a full read.
fn wanted_only(
	wanted: std::collections::BTreeMap<String, (BTreeSet<i64>, Option<i64>)>,
) -> Library {
	Library {
		apps: wanted
			.into_iter()
			.map(|(name, (ids, stale_since))| LibraryApp {
				name,
				wanted_missing: Some(ids),
				wanted_stale_since: stale_since,
				..LibraryApp::default()
			})
			.collect(),
		read_at: i64::MIN / 2,
		..Library::default()
	}
}

/// The names of every Sonarr and Radarr.
fn library_names(apps: &Apps) -> BTreeSet<String> {
	apps.all::<Sonarr>()
		.into_iter()
		.map(|one| one.name.to_string())
		.chain(
			apps.all::<Radarr>()
				.into_iter()
				.map(|one| one.name.to_string()),
		)
		.collect()
}

/// What the pass reads besides the apps: the downloads, the sentinel, the apps configured.
async fn surroundings(
	settings: &Settings,
	apps: &Apps,
	queue: &QueueRead,
	downloads: HashMap<(String, String), DownloadFacts>,
) -> Surroundings {
	let downloads = inspected(settings, queue, downloads).await;
	let path = settings.sentinel.clone();
	let sentinel = tokio::task::spawn_blocking(move || inspect::sentinel(path.as_deref()))
		.await
		.unwrap_or_default();

	Surroundings {
		downloads,
		sentinel,
		configured: apps
			.names()
			.into_iter()
			.map(|(_, name)| name.to_string())
			.collect::<BTreeSet<_>>(),
	}
}

/// What each finished download holds: the ones looked at before, and a few more each pass.
async fn inspected(
	settings: &Settings,
	queue: &QueueRead,
	mut known: HashMap<(String, String), DownloadFacts>,
) -> HashMap<(String, String), DownloadFacts> {
	let mut listed = BTreeSet::new();
	let mut wanted = Vec::new();

	for client in &queue.clients {
		for transfer in client.transfers.iter().flatten() {
			let key = (client.name.clone(), transfer.id.clone());
			listed.insert(key.clone());
			let finished = matches!(
				transfer.state,
				TransferState::Seeding | TransferState::Completed
			);
			if !finished || known.contains_key(&key) || wanted.len() >= INSPECTIONS_PER_PASS {
				continue;
			}
			let place = transfer
				.save_path
				.as_deref()
				.and_then(|path| settings.download_place(path, &transfer.name));
			if let Some(place) = place {
				wanted.push((key, place));
			}
		}
	}

	// A client that did not answer keeps its downloads; one that did forgets those it no longer
	// lists
	let answered: BTreeSet<&str> = queue
		.clients
		.iter()
		.filter(|client| client.transfers.is_some() && client.stale_since.is_none())
		.map(|client| client.name.as_str())
		.collect();
	known.retain(|key, _| !answered.contains(key.0.as_str()) || listed.contains(key));

	if wanted.is_empty() {
		return known;
	}

	let found = tokio::task::spawn_blocking(move || {
		wanted
			.into_iter()
			.filter_map(|(key, (root, parts))| {
				// A transfer named to climb out of the folder, or a link on the way, is not
				// looked at
				let opened = inspect::confined(&root, &parts)?;
				inspect::inspect(opened).map(|facts| (key, facts))
			})
			.collect::<Vec<_>>()
	})
	.await;

	match found {
		Ok(found) => known.extend(found),
		Err(error) => log::warn(format_args!(
			"healer: a download's inspection failed: {error}"
		)),
	}

	known
}
