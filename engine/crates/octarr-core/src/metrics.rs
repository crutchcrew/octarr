//! A small Prometheus registry: counters, gauges and histograms with labels, rendered in the text
//! exposition format.
//!
//! Any crate registers its series in the engine's one [`Registry`] and keeps the handle it gets
//! back. A handle knows how many labels its family has, so a sample with too few or too many
//! values doesn't compile:
//!
//! ```
//! use octarr_core::metrics::Registry;
//!
//! let registry = Registry::new();
//! let repairs =
//!     registry.counter("octarr_healer_repairs_total", "Repairs by outcome", ["outcome"])?;
//!
//! repairs.inc(["fixed"]);
//! assert!(registry.render().contains("octarr_healer_repairs_total{outcome=\"fixed\"} 1\n"));
//! # Ok::<(), octarr_core::metrics::RegisterError>(())
//! ```
//!
//! Label values must come from a small fixed set (a route class, a status class, a job name),
//! never from a request: every new value is a new series that lives until the process ends.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Buckets for a request's duration in seconds, from 5 ms to 10 s.
pub const DURATION_BUCKETS: [f64; 11] = [
	0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

/// The media type of [`Registry::render`]'s text.
pub const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
	Counter,
	Gauge,
	Histogram,
}

impl Kind {
	fn name(self) -> &'static str {
		match self {
			Self::Counter => "counter",
			Self::Gauge => "gauge",
			Self::Histogram => "histogram",
		}
	}
}

#[derive(Debug, Default)]
struct Series {
	/// A counter's or a gauge's value, a histogram's sum.
	value: f64,
	count: u64,
	/// Observations at or under each bound, cumulative as the format wants them.
	buckets: Vec<u64>,
}

#[derive(Debug)]
struct Family {
	name: &'static str,
	help: &'static str,
	kind: Kind,
	labels: Vec<&'static str>,
	bounds: Vec<f64>,
	/// By label values, so the rendered order never depends on which sample came first.
	series: Mutex<BTreeMap<Vec<String>, Series>>,
}

/// A poisoned lock only means another thread panicked mid-update; the numbers are still usable.
fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
	mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Family {
	fn update(&self, values: &[&str], change: impl FnOnce(&mut Series)) {
		let key: Vec<String> = values.iter().map(|value| (*value).to_owned()).collect();
		let mut series = locked(&self.series);

		change(series.entry(key).or_insert_with(|| Series {
			buckets: vec![0; self.bounds.len()],
			..Series::default()
		}));
	}
}

/// Why a family could not be registered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegisterError {
	/// A family or label name Prometheus would refuse.
	InvalidName(&'static str),
	/// The name is taken by a family of another kind, or with other labels or buckets.
	Conflict(&'static str),
}

impl fmt::Display for RegisterError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::InvalidName(name) => write!(f, "\"{name}\" is not a valid metric or label name"),
			Self::Conflict(name) => {
				write!(
					f,
					"the metric {name} is already registered with another shape"
				)
			}
		}
	}
}

impl std::error::Error for RegisterError {}

fn valid_name(name: &str, colons: bool) -> bool {
	let mut characters = name.chars();

	characters.next().is_some_and(|first| {
		first.is_ascii_alphabetic() || first == '_' || (colons && first == ':')
	}) && characters.all(|character| {
		character.is_ascii_alphanumeric() || character == '_' || (colons && character == ':')
	})
}

/// Every family of the process. Cloning it gives another handle on the same registry.
#[derive(Debug, Clone, Default)]
pub struct Registry {
	families: Arc<Mutex<BTreeMap<&'static str, Arc<Family>>>>,
	collectors: Arc<Collectors>,
}

/// What runs before each render, to bring a few series up to date from where they are kept.
type Collector = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct Collectors(Mutex<Vec<Collector>>);

impl fmt::Debug for Collectors {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Collectors")
			.field("count", &locked(&self.0).len())
			.finish()
	}
}

impl Registry {
	#[must_use]
	pub fn new() -> Self {
		Self::default()
	}

	/// Registers a family, or hands back the one already registered under the name when it has
	/// the same shape, so two parts of the engine may share a series.
	fn register(
		&self,
		name: &'static str,
		help: &'static str,
		kind: Kind,
		labels: &[&'static str],
		bounds: &[f64],
	) -> Result<Arc<Family>, RegisterError> {
		if !valid_name(name, true) {
			return Err(RegisterError::InvalidName(name));
		}

		// The histogram writes `le` itself, and names that start with `__` are Prometheus's
		if let Some(label) = labels
			.iter()
			.find(|label| !valid_name(label, false) || label.starts_with("__") || **label == "le")
		{
			return Err(RegisterError::InvalidName(label));
		}

		let sorted =
			bounds.is_sorted_by(|a, b| a < b) && bounds.iter().all(|bound| bound.is_finite());

		if !sorted {
			return Err(RegisterError::InvalidName(name));
		}

		let mut families = locked(&self.families);

		if let Some(existing) = families.get(name) {
			let same =
				existing.kind == kind && existing.labels == labels && existing.bounds == bounds;

			return if same {
				Ok(Arc::clone(existing))
			} else {
				Err(RegisterError::Conflict(name))
			};
		}

		let family = Arc::new(Family {
			name,
			help,
			kind,
			labels: labels.to_vec(),
			bounds: bounds.to_vec(),
			series: Mutex::new(BTreeMap::new()),
		});
		families.insert(name, Arc::clone(&family));

		Ok(family)
	}

	/// A value that only goes up: requests served, restarts, bytes sent.
	pub fn counter<const N: usize>(
		&self,
		name: &'static str,
		help: &'static str,
		labels: [&'static str; N],
	) -> Result<Counter<N>, RegisterError> {
		self.register(name, help, Kind::Counter, &labels, &[])
			.map(Counter)
	}

	/// A value that goes both ways: whether something is up, how many are waiting.
	pub fn gauge<const N: usize>(
		&self,
		name: &'static str,
		help: &'static str,
		labels: [&'static str; N],
	) -> Result<Gauge<N>, RegisterError> {
		self.register(name, help, Kind::Gauge, &labels, &[])
			.map(Gauge)
	}

	/// Observations counted into `buckets`, which are upper bounds in rising order
	/// ([`DURATION_BUCKETS`] for a duration in seconds).
	pub fn histogram<const N: usize>(
		&self,
		name: &'static str,
		help: &'static str,
		labels: [&'static str; N],
		buckets: &[f64],
	) -> Result<Histogram<N>, RegisterError> {
		self.register(name, help, Kind::Histogram, &labels, buckets)
			.map(Histogram)
	}

	/// Runs `collector` before every [`Registry::render`], for series that copy a count kept
	/// elsewhere: they are then as current as the scrape. A collector only updates series.
	pub fn collect_with(&self, collector: impl Fn() + Send + Sync + 'static) {
		locked(&self.collectors.0).push(Arc::new(collector));
	}

	/// Every family in the Prometheus text exposition format 0.0.4, sorted by name.
	#[must_use]
	pub fn render(&self) -> String {
		// Out of the lock: a collector takes the families' locks itself
		let collectors: Vec<Collector> = locked(&self.collectors.0).clone();
		for collect in collectors {
			collect();
		}
		let families: Vec<Arc<Family>> = locked(&self.families).values().cloned().collect();
		let mut text = String::new();

		for family in families {
			// Writing to a String cannot fail
			let _ = writeln!(
				text,
				"# HELP {} {}",
				family.name,
				escape(family.help, false)
			);
			let _ = writeln!(text, "# TYPE {} {}", family.name, family.kind.name());

			for (values, series) in locked(&family.series).iter() {
				render_series(&mut text, &family, values, series);
			}
		}

		text
	}
}

fn render_series(text: &mut String, family: &Family, values: &[String], series: &Series) {
	let name = family.name;
	let labels: Vec<(&str, &str)> = family
		.labels
		.iter()
		.copied()
		.zip(values.iter().map(String::as_str))
		.collect();
	let plain = label_text(&labels);

	if family.kind != Kind::Histogram {
		let _ = writeln!(text, "{name}{plain} {}", series.value);
		return;
	}

	let up_to = |bound: &str| {
		let mut labels = labels.clone();
		labels.push(("le", bound));
		label_text(&labels)
	};

	for (bound, count) in family.bounds.iter().zip(&series.buckets) {
		let _ = writeln!(text, "{name}_bucket{} {count}", up_to(&bound.to_string()));
	}

	let _ = writeln!(text, "{name}_bucket{} {}", up_to("+Inf"), series.count);
	let _ = writeln!(text, "{name}_sum{plain} {}", series.value);
	let _ = writeln!(text, "{name}_count{plain} {}", series.count);
}

fn escape(value: &str, quotes: bool) -> String {
	let escaped = value.replace('\\', r"\\").replace('\n', r"\n");

	if quotes {
		escaped.replace('"', "\\\"")
	} else {
		escaped
	}
}

fn label_text(labels: &[(&str, &str)]) -> String {
	if labels.is_empty() {
		return String::new();
	}

	let pairs: Vec<String> = labels
		.iter()
		.map(|(name, value)| format!("{name}=\"{}\"", escape(value, true)))
		.collect();

	format!("{{{}}}", pairs.join(","))
}

/// A counter family with `N` labels.
#[derive(Debug, Clone)]
pub struct Counter<const N: usize>(Arc<Family>);

impl<const N: usize> Counter<N> {
	/// Adds one.
	pub fn inc(&self, labels: [&str; N]) {
		self.add(labels, 1.0);
	}

	/// Adds `amount`. A counter never goes down: a negative or non-finite amount is dropped.
	pub fn add(&self, labels: [&str; N], amount: f64) {
		if amount.is_finite() && amount >= 0.0 {
			self.0.update(&labels, |series| series.value += amount);
		}
	}

	/// Drops the series of `labels`, for a thing that is gone, as [`Gauge::remove`] does. A
	/// scraper reads a series that comes back as one that started again from zero.
	pub fn remove(&self, labels: [&str; N]) {
		let key: Vec<String> = labels.iter().map(|value| (*value).to_owned()).collect();

		locked(&self.0.series).remove(&key);
	}
}

/// A gauge family with `N` labels.
#[derive(Debug, Clone)]
pub struct Gauge<const N: usize>(Arc<Family>);

impl<const N: usize> Gauge<N> {
	pub fn set(&self, labels: [&str; N], value: f64) {
		if value.is_finite() {
			self.0.update(&labels, |series| series.value = value);
		}
	}

	/// Moves the gauge by `amount`, under the family's lock, so two changes at once both count.
	pub fn add(&self, labels: [&str; N], amount: f64) {
		if amount.is_finite() {
			self.0.update(&labels, |series| series.value += amount);
		}
	}

	/// Drops the series of `labels`, for a thing that is gone: an app taken out of the
	/// configuration is no longer down, it is not there.
	pub fn remove(&self, labels: [&str; N]) {
		let key: Vec<String> = labels.iter().map(|value| (*value).to_owned()).collect();

		locked(&self.0.series).remove(&key);
	}
}

/// A histogram family with `N` labels.
#[derive(Debug, Clone)]
pub struct Histogram<const N: usize>(Arc<Family>);

impl<const N: usize> Histogram<N> {
	/// Records one observation. A negative or non-finite one is dropped.
	pub fn observe(&self, labels: [&str; N], value: f64) {
		if !value.is_finite() || value < 0.0 {
			return;
		}

		let bounds = &self.0.bounds;

		self.0.update(&labels, |series| {
			series.value += value;
			series.count += 1;

			for (bound, bucket) in bounds.iter().zip(&mut series.buckets) {
				if value <= *bound {
					*bucket += 1;
				}
			}
		});
	}
}

#[cfg(test)]
mod tests {
	#[test]
	fn a_gauge_series_that_is_removed_is_gone() -> Result<(), super::RegisterError> {
		let registry = super::Registry::new();
		let up = registry.gauge("octarr_app_up", "Whether an app answers", ["app"])?;
		up.set(["tv"], 1.0);
		up.set(["movies"], 0.0);

		up.remove(["tv"]);
		up.remove(["nothing"]);
		let rendered = registry.render();

		assert!(!rendered.contains("app=\"tv\""), "{rendered}");
		assert!(
			rendered.contains("octarr_app_up{app=\"movies\"} 0\n"),
			"{rendered}"
		);
		Ok(())
	}

	#[test]
	fn a_counter_series_that_is_removed_is_gone() -> Result<(), super::RegisterError> {
		let registry = super::Registry::new();
		let sent = registry.counter("octarr_sent_total", "Requests sent", ["app"])?;
		sent.add(["tv"], 3.0);
		sent.add(["movies"], 2.0);

		sent.remove(["tv"]);
		let rendered = registry.render();

		assert!(!rendered.contains("app=\"tv\""), "{rendered}");
		assert!(
			rendered.contains("octarr_sent_total{app=\"movies\"} 2\n"),
			"{rendered}"
		);
		Ok(())
	}

	#[test]
	fn a_collector_brings_its_series_up_to_date_at_every_render() -> Result<(), super::RegisterError>
	{
		let registry = super::Registry::new();
		let kept = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
		let gauge = registry.gauge("octarr_kept", "A count kept elsewhere", [])?;
		let source = std::sync::Arc::clone(&kept);
		registry.collect_with(move || {
			gauge.set(
				[],
				f64::from(source.load(std::sync::atomic::Ordering::Relaxed)),
			);
		});

		kept.store(4, std::sync::atomic::Ordering::Relaxed);
		let first = registry.render();
		kept.store(9, std::sync::atomic::Ordering::Relaxed);
		let second = registry.render();

		assert!(first.contains("octarr_kept 4\n"), "{first}");
		assert!(second.contains("octarr_kept 9\n"), "{second}");
		Ok(())
	}

	use super::*;

	fn registered<T>(result: Result<T, RegisterError>) -> T {
		result.unwrap_or_else(|error| panic!("{error}"))
	}

	#[test]
	fn renders_counters_and_gauges_sorted_by_name_and_labels() {
		let registry = Registry::new();
		let up = registered(registry.gauge("octarr_web_up", "Whether the web process answers", []));
		let requests = registered(registry.counter(
			"octarr_http_requests_total",
			"Requests by route and status",
			["route", "status"],
		));

		up.set([], 1.0);
		requests.inc(["web", "2xx"]);
		requests.inc(["web", "2xx"]);
		requests.add(["health", "2xx"], 3.0);
		requests.add(["health", "2xx"], -1.0);
		requests.add(["health", "2xx"], f64::NAN);

		assert_eq!(
			registry.render(),
			"# HELP octarr_http_requests_total Requests by route and status\n\
			 # TYPE octarr_http_requests_total counter\n\
			 octarr_http_requests_total{route=\"health\",status=\"2xx\"} 3\n\
			 octarr_http_requests_total{route=\"web\",status=\"2xx\"} 2\n\
			 # HELP octarr_web_up Whether the web process answers\n\
			 # TYPE octarr_web_up gauge\n\
			 octarr_web_up 1\n"
		);
	}

	#[test]
	fn renders_a_histogram_with_cumulative_buckets() {
		let registry = Registry::new();
		let duration = registered(registry.histogram(
			"octarr_job_seconds",
			"Job duration",
			["job"],
			&[0.1, 1.0],
		));

		duration.observe(["sweep"], 0.05);
		duration.observe(["sweep"], 0.5);
		duration.observe(["sweep"], 4.0);
		duration.observe(["sweep"], -1.0);

		assert_eq!(
			registry.render(),
			"# HELP octarr_job_seconds Job duration\n\
			 # TYPE octarr_job_seconds histogram\n\
			 octarr_job_seconds_bucket{job=\"sweep\",le=\"0.1\"} 1\n\
			 octarr_job_seconds_bucket{job=\"sweep\",le=\"1\"} 2\n\
			 octarr_job_seconds_bucket{job=\"sweep\",le=\"+Inf\"} 3\n\
			 octarr_job_seconds_sum{job=\"sweep\"} 4.55\n\
			 octarr_job_seconds_count{job=\"sweep\"} 3\n"
		);
	}

	#[test]
	fn a_gauge_moves_both_ways() {
		let registry = Registry::new();
		let waiting = registered(registry.gauge("octarr_waiting", "Waiting", []));

		waiting.add([], 2.0);
		waiting.add([], -1.0);
		assert!(registry.render().ends_with("octarr_waiting 1\n"));

		waiting.set([], 0.0);
		assert!(registry.render().ends_with("octarr_waiting 0\n"));
	}

	#[test]
	fn a_family_without_samples_still_has_its_header() {
		let registry = Registry::new();
		registered(registry.counter("octarr_web_restarts_total", "Restarts", []));

		assert_eq!(
			registry.render(),
			"# HELP octarr_web_restarts_total Restarts\n# TYPE octarr_web_restarts_total counter\n"
		);
	}

	#[test]
	fn escapes_help_and_label_values() {
		let registry = Registry::new();
		let odd = registered(registry.counter("octarr_odd_total", "A \\ and\na break", ["what"]));

		odd.inc(["a \"quote\", a \\ and\na break"]);

		assert_eq!(
			registry.render(),
			"# HELP octarr_odd_total A \\\\ and\\na break\n\
			 # TYPE octarr_odd_total counter\n\
			 octarr_odd_total{what=\"a \\\"quote\\\", a \\\\ and\\na break\"} 1\n"
		);
	}

	#[test]
	fn the_same_family_registered_twice_is_one_family() {
		let registry = Registry::new();
		let first = registered(registry.counter("octarr_shared_total", "Shared", ["by"]));
		let second = registered(
			registry
				.clone()
				.counter("octarr_shared_total", "Shared", ["by"]),
		);

		first.inc(["a"]);
		second.inc(["a"]);

		assert!(
			registry
				.render()
				.ends_with("octarr_shared_total{by=\"a\"} 2\n")
		);
	}

	#[test]
	fn refuses_a_name_taken_with_another_shape_and_names_prometheus_would_refuse() {
		let registry = Registry::new();
		registered(registry.counter("octarr_taken_total", "Taken", ["by"]));

		assert_eq!(
			registry.gauge("octarr_taken_total", "Taken", ["by"]).err(),
			Some(RegisterError::Conflict("octarr_taken_total"))
		);
		assert_eq!(
			registry.counter("octarr_taken_total", "Taken", []).err(),
			Some(RegisterError::Conflict("octarr_taken_total"))
		);
		assert_eq!(
			registry.counter("0_starts_with_a_digit", "", []).err(),
			Some(RegisterError::InvalidName("0_starts_with_a_digit"))
		);
		assert_eq!(
			registry.counter("octarr_ok_total", "", ["a-dash"]).err(),
			Some(RegisterError::InvalidName("a-dash"))
		);
		assert_eq!(
			registry
				.histogram("octarr_ok_seconds", "", ["le"], &DURATION_BUCKETS)
				.err(),
			Some(RegisterError::InvalidName("le"))
		);
		assert_eq!(
			registry
				.histogram("octarr_ok_seconds", "", [], &[1.0, 0.5])
				.err(),
			Some(RegisterError::InvalidName("octarr_ok_seconds"))
		);
	}

	#[test]
	fn counts_every_sample_from_many_threads() {
		let registry = Registry::new();
		let hits = registered(registry.counter("octarr_hits_total", "Hits", []));
		let threads: Vec<_> = (0..8)
			.map(|_| {
				let hits = hits.clone();
				std::thread::spawn(move || {
					for _ in 0..5_000 {
						hits.inc([]);
					}
				})
			})
			.collect();

		for thread in threads {
			thread
				.join()
				.unwrap_or_else(|_| panic!("a thread panicked"));
		}

		assert!(registry.render().ends_with("octarr_hits_total 40000\n"));
	}
}
