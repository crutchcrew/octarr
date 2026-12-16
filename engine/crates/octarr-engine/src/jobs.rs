//! The head's jobs at boot and at shutdown, and where what the runner reports goes: the log and
//! the metrics. `octarr_core::jobs` knows neither, so this is where they meet.

use std::time::Duration;

use octarr_core::auth::Auth;
use octarr_core::config::Storage;
use octarr_core::db::Database;
use octarr_core::events;
use octarr_core::jobs::{
	Job, JobEvent, JobEventKind, JobSnapshot, JobsHandle, Outcome, RunRetention, Runner,
	db_maintenance, job_runs_prune, sessions_sweep,
};
use octarr_core::log;
use octarr_core::metrics::{Counter, Gauge, RegisterError, Registry};

use crate::shutdown::STOP_JOBS;

/// Milliseconds, as the runner counts time, in the seconds Prometheus wants.
fn seconds(ms: i64) -> f64 {
	Duration::from_millis(u64::try_from(ms).unwrap_or(0)).as_secs_f64()
}

/// The jobs' series. The label values are the registered jobs and the five outcomes: a small,
/// fixed set.
#[derive(Clone)]
struct JobMetrics {
	runs: Counter<3>,
	last_run: Gauge<2>,
	last_duration: Gauge<2>,
	running: Gauge<2>,
}

impl JobMetrics {
	fn register(registry: &Registry) -> Result<Self, RegisterError> {
		Ok(Self {
			runs: registry.counter(
				"octarr_job_runs_total",
				"Finished runs of a job, by how they ended",
				["owner", "job", "outcome"],
			)?,
			last_run: registry.gauge(
				"octarr_job_last_run_timestamp_seconds",
				"When the last run of a job ended, in Unix time",
				["owner", "job"],
			)?,
			last_duration: registry.gauge(
				"octarr_job_last_duration_seconds",
				"How long the last run of a job took",
				["owner", "job"],
			)?,
			running: registry.gauge(
				"octarr_job_running",
				"Whether a run of the job is in progress (1) or not (0)",
				["owner", "job"],
			)?,
		})
	}

	/// A job as the runner found it at boot: idle, with its last run from the database when it
	/// has one, so the series are there before the first run of this boot.
	fn seed(&self, job: &JobSnapshot) {
		let labels = [job.owner.as_str(), job.name.as_str()];

		self.running.set(labels, 0.0);

		if let Some(run) = &job.last_run {
			self.last_run.set(labels, seconds(run.ended_at));
			self.last_duration.set(labels, seconds(run.duration_ms));
		}
	}

	fn observe(&self, event: &JobEvent) {
		let labels = [event.owner.as_str(), event.job.as_str()];

		match &event.kind {
			JobEventKind::Started => self.running.set(labels, 1.0),
			JobEventKind::Finished(run) => {
				self.running.set(labels, 0.0);
				self.runs.inc([labels[0], labels[1], run.outcome.as_str()]);
				self.last_run.set(labels, seconds(run.ended_at));
				self.last_duration.set(labels, seconds(run.duration_ms));
			}
			JobEventKind::LeaseHeld | JobEventKind::Warning(_) => {}
		}
	}
}

/// One line per finished run, and one per thing that went wrong around a run.
fn log_event(event: &JobEvent) {
	let (owner, job) = (&event.owner, &event.job);

	match &event.kind {
		JobEventKind::Started => {}
		JobEventKind::Finished(run) if run.outcome.is_success() => log::info(format_args!(
			"job {owner}/{job} succeeded in {} ms",
			run.duration_ms
		)),
		JobEventKind::Finished(run) => {
			// A log line is one line, whatever the error's text looks like
			let error = run.error.as_deref().unwrap_or("no reason given");
			let line = format!(
				"job {owner}/{job} {} after {} ms: {}",
				run.outcome,
				run.duration_ms,
				error.replace('\n', " ")
			);

			// A run the shutdown ended is no failure of the job
			if run.outcome == Outcome::Stopped {
				log::info(format_args!("{line}"));
			} else {
				log::warn(format_args!("{line}"));
			}
		}
		JobEventKind::LeaseHeld => log::warn(format_args!(
			"job {owner}/{job} skipped: another engine on this database holds its lease"
		)),
		JobEventKind::Warning(problem) => {
			log::warn(format_args!("job {owner}/{job}: {problem}"));
		}
	}
}

/// Registers the head's jobs and those of `services`, and starts their schedules: the daily
/// backup and upkeep of the database, the pruning of the runs on record, and the sweep of the
/// sessions and passkey challenges that have expired.
///
/// The error is one line for the log.
pub async fn start(
	db: &Database,
	auth: &Auth,
	storage: &Storage,
	registry: &Registry,
	services: Vec<Job>,
) -> Result<JobsHandle, String> {
	let metrics = JobMetrics::register(registry).map_err(|error| error.to_string())?;
	let mut runner = Runner::new(db.clone());
	let heads = [
		db_maintenance(db.clone(), storage.backup_dir.clone(), storage.backups_kept),
		job_runs_prune(db.clone(), RunRetention::default()),
		sessions_sweep(auth.clone()),
	];

	for job in heads.into_iter().chain(services) {
		runner
			.register(job)
			.map_err(|error| format!("cannot register a job: {error}"))?;
	}

	runner.on_event({
		let metrics = metrics.clone();
		let events = auth.events().clone();
		move |event| {
			metrics.observe(event);
			log_event(event);

			// A page that shows the jobs fetches them again
			if matches!(event.kind, JobEventKind::Finished(_)) {
				events.publish([events::JOBS]);
			}
		}
	});

	let jobs = runner
		.start()
		.await
		.map_err(|error| format!("cannot start the jobs: {error}"))?;
	let scheduled = jobs.snapshot();

	for job in &scheduled {
		metrics.seed(job);
	}

	log::info(format_args!(
		"jobs scheduled: {}",
		scheduled
			.iter()
			.map(|job| format!("{}/{}", job.owner, job.name))
			.collect::<Vec<_>>()
			.join(", ")
	));

	Ok(jobs)
}

/// Stops the runner: no more runs start, the ones in progress get [`STOP_JOBS`] to finish, and
/// what still runs then is cut. Once this is done the runner no longer touches the database.
///
/// A run that was cut is no failure of the shutdown: it stopped where it was told to, and is on
/// record as stopped.
pub async fn stop(jobs: JobsHandle) {
	let report = jobs.stop(STOP_JOBS).await;

	if report.is_clean() {
		log::info(format_args!("jobs stopped"));
	} else {
		log::warn(format_args!(
			"jobs stopped; still running after {} s and cut: {}",
			STOP_JOBS.as_secs(),
			report
				.abandoned
				.iter()
				.map(|(owner, job)| format!("{owner}/{job}"))
				.collect::<Vec<_>>()
				.join(", ")
		));
	}
}

#[cfg(test)]
mod tests {
	use octarr_core::jobs::JobRun;

	use super::*;

	fn event(kind: JobEventKind) -> JobEvent {
		JobEvent {
			owner: "core".to_owned(),
			job: "db-maintenance".to_owned(),
			kind,
		}
	}

	#[test]
	fn a_run_shows_in_the_metrics_from_its_start_to_its_end() {
		let registry = Registry::new();
		let metrics = JobMetrics::register(&registry).unwrap_or_else(|e| panic!("{e}"));
		let run = |outcome| JobRun {
			started_at: 1_800_000_000_000,
			ended_at: 1_800_000_002_500,
			duration_ms: 2500,
			outcome,
			error: None,
		};

		metrics.observe(&event(JobEventKind::Started));
		let running = registry.render();
		metrics.observe(&event(JobEventKind::Finished(run(Outcome::Succeeded))));
		metrics.observe(&event(JobEventKind::Started));
		metrics.observe(&event(JobEventKind::Finished(run(Outcome::TimedOut))));
		// Neither is a run
		metrics.observe(&event(JobEventKind::LeaseHeld));
		metrics.observe(&event(JobEventKind::Warning("slow disk".to_owned())));
		let rendered = registry.render();

		assert!(
			running.contains("octarr_job_running{owner=\"core\",job=\"db-maintenance\"} 1\n"),
			"{running}"
		);
		for line in [
			"octarr_job_running{owner=\"core\",job=\"db-maintenance\"} 0\n",
			"octarr_job_runs_total{owner=\"core\",job=\"db-maintenance\",outcome=\"succeeded\"} 1\n",
			"octarr_job_runs_total{owner=\"core\",job=\"db-maintenance\",outcome=\"timed_out\"} 1\n",
			"octarr_job_last_run_timestamp_seconds{owner=\"core\",job=\"db-maintenance\"} 1800000002.5\n",
			"octarr_job_last_duration_seconds{owner=\"core\",job=\"db-maintenance\"} 2.5\n",
		] {
			assert!(rendered.contains(line), "no {line:?} in:\n{rendered}");
		}
	}
}
