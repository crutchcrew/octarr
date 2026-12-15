//! What the healer tells Prometheus after each pass, as `octarr_healer_*`.

use std::collections::BTreeSet;
use std::sync::Mutex;

use octarr_core::metrics::{Counter, DURATION_BUCKETS, Gauge, Histogram, RegisterError};
use octarr_core::service::ServiceMetrics;

use crate::observe::pass::PassOutcome;
use crate::state::ItemState;
use crate::traffic::{self, Sent};
use octarr_tentacles::http::Traffic;

/// Every family the healer writes.
#[derive(Debug)]
pub struct Metrics {
	last_reconcile: Gauge<0>,
	items: Gauge<1>,
	overdue: Gauge<0>,
	unexplained: Gauge<0>,
	missing: Gauge<0>,
	not_covered: Gauge<0>,
	seasons_unmonitored: Gauge<0>,
	missing_mismatch: Gauge<0>,
	incidents: Gauge<1>,
	queue_rows: Gauge<1>,
	unknown_messages: Counter<1>,
	runs: Counter<2>,
	duration: Histogram<1>,
	reads: Counter<1>,
	writes: Counter<1>,
	/// The causes given a series so far, so one that closes is set back to zero.
	causes: Mutex<BTreeSet<&'static str>>,
	/// The audit's counts as last exported, so each export adds what was sent since.
	exported: Mutex<Sent>,
}

/// How a pass ended, for `reconcile_runs_total`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunResult {
	/// Every app answered every read.
	Complete,
	/// Some app did not answer: the pass still ran on what the others said.
	Partial,
	/// The pass could not be saved.
	Failed,
}

impl RunResult {
	const fn as_str(self) -> &'static str {
		match self {
			Self::Complete => "complete",
			Self::Partial => "partial",
			Self::Failed => "failed",
		}
	}
}

impl Metrics {
	/// Registers the families. Registering again hands back the same ones.
	///
	/// # Errors
	///
	/// What the registry says of a name taken with another shape.
	pub fn register(metrics: &ServiceMetrics) -> Result<Self, RegisterError> {
		let this = Self {
			last_reconcile: metrics.gauge(
				"last_reconcile_timestamp_seconds",
				"When the last reconcile pass finished, in Unix seconds",
				[],
			)?,
			items: metrics.gauge("items_total", "Tracked items, by state", ["state"])?,
			overdue: metrics.gauge("items_overdue", "Items past their time budget", [])?,
			unexplained: metrics.gauge(
				"items_unexplained",
				"Overdue items no known cause explains",
				[],
			)?,
			missing: metrics.gauge(
				"items_missing",
				"Items the apps list as wanted and missing",
				[],
			)?,
			not_covered: metrics.gauge(
				"episodes_not_covered",
				"Aired episodes without a file in seasons nobody monitors",
				[],
			)?,
			seasons_unmonitored: metrics.gauge(
				"seasons_unmonitored",
				"Aired seasons nobody monitors, in monitored series",
				[],
			)?,
			missing_mismatch: metrics.gauge(
				"missing_mismatch",
				"Items healer and the app disagree on being missing",
				[],
			)?,
			incidents: metrics.gauge("incidents_open", "Open incidents, by cause", ["cause"])?,
			queue_rows: metrics.gauge("queue_rows", "Queue rows, by how they joined", ["link"])?,
			unknown_messages: metrics.counter(
				"unknown_messages_total",
				"Messages the dictionary did not know, by source",
				["source"],
			)?,
			runs: metrics.counter(
				"reconcile_runs_total",
				"Reconcile passes, by kind and result",
				["pass", "result"],
			)?,
			duration: metrics.histogram(
				"reconcile_duration_seconds",
				"How long a reconcile pass took",
				["pass"],
				&DURATION_BUCKETS,
			)?,
			reads: metrics.counter(
				"tentacle_reads_total",
				"Read requests the app's tentacle sent, pages and retries counted",
				["app"],
			)?,
			writes: metrics.counter(
				"tentacle_writes_total",
				"Write requests the app's tentacle sent, as its audit counted them",
				["app"],
			)?,
			causes: Mutex::new(BTreeSet::new()),
			exported: Mutex::new(Sent::new()),
		};

		Ok(this)
	}

	/// Writes a pass that finished at `finished_at` (Unix milliseconds).
	#[expect(
		clippy::cast_precision_loss,
		reason = "Counts and times far below 2^52 read the same as a float"
	)]
	pub fn passed(
		&self,
		pass: &'static str,
		outcome: &PassOutcome,
		duration_ms: i64,
		finished_at: i64,
	) {
		let counts = &outcome.counts;

		self.last_reconcile
			.set([], finished_at.div_euclid(1000) as f64);
		for state in ItemState::ALL {
			let name = state.as_str();
			let count = counts.by_state.get(name).copied().unwrap_or(0);
			self.items.set([name], count as f64);
		}
		self.overdue.set([], counts.overdue as f64);
		self.unexplained.set([], counts.unexplained as f64);
		self.missing.set([], counts.missing as f64);
		self.not_covered.set([], counts.not_covered as f64);
		self.seasons_unmonitored
			.set([], counts.seasons_unmonitored as f64);
		self.missing_mismatch
			.set([], counts.missing_mismatch as f64);

		{
			let mut causes = self
				.causes
				.lock()
				.unwrap_or_else(std::sync::PoisonError::into_inner);
			causes.extend(counts.incidents.keys().copied());
			for cause in causes.iter() {
				let open = counts.incidents.get(cause).copied().unwrap_or(0);
				self.incidents.set([cause], open as f64);
			}
		}

		let mut links = [
			("joined", 0_u64),
			("ghost", 0),
			("pending", 0),
			("unchecked", 0),
		];
		for row in &outcome.rows {
			if let Some((_, count)) = links
				.iter_mut()
				.find(|(name, _)| *name == row.row.link.as_str())
			{
				*count += 1;
			}
		}
		for (link, count) in links {
			self.queue_rows.set([link], count as f64);
		}

		for sighting in &outcome.unknown {
			self.unknown_messages
				.add([sighting.source.as_str()], sighting.count as f64);
		}

		let result = if outcome.complete {
			RunResult::Complete
		} else {
			RunResult::Partial
		};
		self.ran(pass, result, duration_ms);
	}

	/// Adds what the tentacles' audit counted since the last export, by app. `sample` takes the
	/// audit's running count; it is taken under the export's lock, so two scrapes at once can
	/// never apply an older count after a newer one, which would read as a counter that went
	/// back. Every app gets both series, so an alert on writes reads a zero rather than nothing.
	#[expect(
		clippy::cast_precision_loss,
		reason = "Request counts far below 2^52 read the same as a float"
	)]
	pub fn sent(&self, sample: impl FnOnce() -> Sent) {
		export(&self.exported, sample, |change| match change {
			Change::Gone(app) => {
				self.reads.remove([app]);
				self.writes.remove([app]);
			}
			Change::Step(app, step) => {
				self.reads.add([app], step.reads as f64);
				self.writes.add([app], step.writes as f64);
			}
		});
	}

	/// Counts a pass and how long it took.
	#[expect(
		clippy::cast_precision_loss,
		reason = "A duration in milliseconds is far below 2^52"
	)]
	pub fn ran(&self, pass: &'static str, result: RunResult, duration_ms: i64) {
		self.runs.inc([pass, result.as_str()]);
		self.duration.observe([pass], duration_ms as f64 / 1000.0);
	}
}

/// One change an export makes to the request series.
#[derive(Debug, PartialEq, Eq)]
pub enum Change<'a> {
	/// The app is not configured any more: its series go.
	Gone(&'a str),
	/// What the app was sent since the last export, zero included.
	Step(&'a str, Traffic),
}

/// Takes a sample of the running counts with `sample` and hands `apply` what changed since the
/// last export, all under `exported`'s lock: the sample and the counts it is compared with can
/// never pass each other.
pub fn export(
	exported: &Mutex<Sent>,
	sample: impl FnOnce() -> Sent,
	mut apply: impl FnMut(Change<'_>),
) {
	let mut exported = exported
		.lock()
		.unwrap_or_else(std::sync::PoisonError::into_inner);
	let sent = sample();
	let delta = traffic::since(&exported, &sent);
	// An app taken out of the configuration is not there any more, rather than idle
	for gone in exported.keys().filter(|app| !sent.contains_key(*app)) {
		apply(Change::Gone(gone));
	}
	for app in sent.keys() {
		apply(Change::Step(
			app,
			delta.get(app).copied().unwrap_or_default(),
		));
	}
	*exported = sent;
}

#[cfg(test)]
mod tests {
	use std::sync::atomic::{AtomicU64, Ordering};

	use super::*;

	/// Scrapes at once, each sampling a count that only grows: whatever their order, what they
	/// add up to is the last count, never more.
	#[test]
	fn scrapes_at_once_never_add_a_request_twice() {
		let exported = Mutex::new(Sent::new());
		let audit = AtomicU64::new(0);
		let added = Mutex::new(0_u64);
		let sample = || {
			// Each sample sees every request sent before it, and one more is sent after
			let reads = audit.fetch_add(1, Ordering::SeqCst) + 1;
			Sent::from([("sonarr".to_owned(), Traffic { reads, writes: 0 })])
		};

		std::thread::scope(|scope| {
			for _ in 0..8 {
				scope.spawn(|| {
					for _ in 0..500 {
						export(&exported, sample, |change| {
							if let Change::Step(_, step) = change {
								*added
									.lock()
									.unwrap_or_else(std::sync::PoisonError::into_inner) +=
									step.reads;
							}
						});
					}
				});
			}
		});

		let last = audit.load(Ordering::SeqCst);
		assert_eq!(last, 4_000);
		assert_eq!(
			*added
				.lock()
				.unwrap_or_else(std::sync::PoisonError::into_inner),
			last
		);
	}
}
