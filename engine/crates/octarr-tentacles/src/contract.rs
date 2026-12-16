//! The contract probe: is the app the one this tentacle was written for?
//!
//! A tentacle models an app's API as it was at some version. The probe reads the app's version at
//! start and on every later call, and checks the contract again only when the version changed. The
//! result is [`ContractStatus::Ok`], [`ContractStatus::Drift`] with what differed, or
//! [`ContractStatus::Unknown`] while the app has not answered.
//!
//! For now a check compares versions. Dictionaries of the enum values and messages an app is
//! known to send come later, and they will report through the same [`Drift`] list.

use std::sync::Mutex;

use serde::Serialize;

use crate::http::Error;
use crate::sync::lock;
use crate::{BoxFuture, Instant};

/// One thing about the app that is not what the tentacle expects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Drift {
	/// What was compared, such as "version".
	pub what: String,
	/// What the tentacle was written for.
	pub expected: String,
	/// What the app has.
	pub found: String,
}

/// Whether the app matches the tentacle.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContractStatus {
	/// Not checked yet: the app has not answered, or the check did not finish.
	#[default]
	Unknown,
	/// The app is what the tentacle was written for.
	Ok,
	/// The app differs. The tentacle keeps working as far as it can: its decoding is tolerant.
	Drift(Vec<Drift>),
}

/// What a tentacle tells the probe about its app. Each tentacle implements this once.
pub trait Contract: Send + Sync {
	/// Reads the app's version, as the app writes it.
	fn version(&self, deadline: Instant) -> BoxFuture<'_, Result<String, Error>>;

	/// Compares the app at `version` with what the tentacle was written for and returns every
	/// difference. Called only when the version is new. A tentacle that keeps anything derived
	/// from the app's version, such as probed capabilities, drops it here.
	fn check<'a>(
		&'a self,
		version: &'a str,
		deadline: Instant,
	) -> BoxFuture<'a, Result<Vec<Drift>, Error>>;
}

#[derive(Debug, Default)]
struct State {
	version: Option<String>,
	status: ContractStatus,
}

/// One tentacle's probe: the version it last read and the status it last found.
#[derive(Debug, Default)]
pub struct ContractProbe {
	state: Mutex<State>,
}

impl ContractProbe {
	/// The app's version as last read.
	#[must_use]
	pub fn version(&self) -> Option<String> {
		lock(&self.state).version.clone()
	}

	/// The status as last found.
	#[must_use]
	pub fn status(&self) -> ContractStatus {
		lock(&self.state).status.clone()
	}

	/// Reads the version and checks the contract if the version is new or the last check did not
	/// finish. A failure to read the version leaves the last version and status in place.
	pub async fn run(
		&self,
		contract: &dyn Contract,
		deadline: Instant,
	) -> Result<ContractStatus, Error> {
		let version = contract.version(deadline).await?;

		{
			let state = lock(&self.state);

			if state.version.as_deref() == Some(&version) && state.status != ContractStatus::Unknown
			{
				return Ok(state.status.clone());
			}
		}

		let checked = contract.check(&version, deadline).await;
		let status = match &checked {
			Ok(drift) if drift.is_empty() => ContractStatus::Ok,
			Ok(drift) => ContractStatus::Drift(drift.clone()),
			Err(_) => ContractStatus::Unknown,
		};

		*lock(&self.state) = State {
			version: Some(version),
			status: status.clone(),
		};

		checked.map(|_| status)
	}
}

/// The numbers of a version, most significant first. `"v5.2.4"` is `[5, 2, 4]`, and
/// `"4.0.15.2941"` is `[4, 0, 15, 2941]`. Text after the numbers, such as `"beta1"`, is dropped.
#[must_use]
pub fn version_numbers(version: &str) -> Vec<u64> {
	version
		.trim()
		.trim_start_matches(['v', 'V'])
		.split('.')
		.map_while(|part| {
			let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
			digits.parse().ok()
		})
		.collect()
}

/// The versions of an app a tentacle was written for: from `min` up to, not including, `below`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VersionRange {
	/// The first version that fits.
	pub min: &'static [u64],
	/// The first version that no longer fits.
	pub below: &'static [u64],
}

impl VersionRange {
	/// The [`Drift`] of `found` from this range, named `what`, or `None` when it fits.
	#[must_use]
	pub fn drift(&self, what: &str, found: &str) -> Option<Drift> {
		let numbers = version_numbers(found);

		if !numbers.is_empty() && numbers.as_slice() >= self.min && numbers.as_slice() < self.below
		{
			return None;
		}

		let dotted = |numbers: &[u64]| {
			numbers
				.iter()
				.map(u64::to_string)
				.collect::<Vec<_>>()
				.join(".")
		};

		Some(Drift {
			what: what.to_owned(),
			expected: format!(
				"{} or later, below {}",
				dotted(self.min),
				dotted(self.below)
			),
			found: found.to_owned(),
		})
	}
}

#[cfg(test)]
mod tests {
	use std::sync::atomic::{AtomicUsize, Ordering};
	use std::time::Duration;

	use super::*;

	/// An app whose version and reachability the test sets.
	struct App {
		version: Mutex<Result<String, Error>>,
		checks: AtomicUsize,
		check_fails: Mutex<bool>,
	}

	impl App {
		fn at(version: &str) -> Self {
			Self {
				version: Mutex::new(Ok(version.to_owned())),
				checks: AtomicUsize::new(0),
				check_fails: Mutex::new(false),
			}
		}

		fn set(&self, version: Result<&str, Error>) {
			*lock(&self.version) = version.map(str::to_owned);
		}
	}

	const RANGE: VersionRange = VersionRange {
		min: &[4],
		below: &[5],
	};

	impl Contract for App {
		fn version(&self, _: Instant) -> BoxFuture<'_, Result<String, Error>> {
			Box::pin(async { lock(&self.version).clone() })
		}

		fn check<'a>(
			&'a self,
			version: &'a str,
			_: Instant,
		) -> BoxFuture<'a, Result<Vec<Drift>, Error>> {
			Box::pin(async move {
				self.checks.fetch_add(1, Ordering::Relaxed);

				if *lock(&self.check_fails) {
					return Err(Error::Timeout);
				}

				Ok(RANGE.drift("version", version).into_iter().collect())
			})
		}
	}

	fn soon() -> Instant {
		Instant::now() + Duration::from_secs(5)
	}

	#[tokio::test(start_paused = true)]
	async fn is_unknown_until_the_app_answers() {
		let app = App::at("4.0.1");
		let probe = ContractProbe::default();
		app.set(Err(Error::Timeout));

		let result = probe.run(&app, soon()).await;

		assert_eq!(result, Err(Error::Timeout));
		assert_eq!(probe.status(), ContractStatus::Unknown);
		assert_eq!(probe.version(), None);
	}

	#[tokio::test(start_paused = true)]
	async fn checks_once_per_version() -> Result<(), Error> {
		let app = App::at("4.0.1");
		let probe = ContractProbe::default();

		let first = probe.run(&app, soon()).await?;
		let second = probe.run(&app, soon()).await?;

		assert_eq!(first, ContractStatus::Ok);
		assert_eq!(second, ContractStatus::Ok);
		assert_eq!(probe.version().as_deref(), Some("4.0.1"));
		assert_eq!(app.checks.load(Ordering::Relaxed), 1);
		Ok(())
	}

	#[tokio::test(start_paused = true)]
	async fn checks_again_when_the_version_changes() -> Result<(), Error> {
		let app = App::at("4.0.1");
		let probe = ContractProbe::default();
		probe.run(&app, soon()).await?;

		app.set(Ok("5.0.0"));
		let status = probe.run(&app, soon()).await?;

		assert_eq!(
			status,
			ContractStatus::Drift(vec![Drift {
				what: "version".to_owned(),
				expected: "4 or later, below 5".to_owned(),
				found: "5.0.0".to_owned(),
			}])
		);
		assert_eq!(probe.version().as_deref(), Some("5.0.0"));
		assert_eq!(app.checks.load(Ordering::Relaxed), 2);
		Ok(())
	}

	#[tokio::test(start_paused = true)]
	async fn keeps_the_last_status_while_the_app_is_away() -> Result<(), Error> {
		let app = App::at("4.0.1");
		let probe = ContractProbe::default();
		probe.run(&app, soon()).await?;

		app.set(Err(Error::Connect("refused".to_owned())));
		let result = probe.run(&app, soon()).await;

		assert!(result.is_err());
		assert_eq!(probe.status(), ContractStatus::Ok);
		assert_eq!(probe.version().as_deref(), Some("4.0.1"));
		Ok(())
	}

	#[tokio::test(start_paused = true)]
	async fn checks_again_after_a_check_that_did_not_finish() -> Result<(), Error> {
		let app = App::at("4.0.1");
		let probe = ContractProbe::default();
		*lock(&app.check_fails) = true;

		let failed = probe.run(&app, soon()).await;
		let unknown = probe.status();
		*lock(&app.check_fails) = false;
		let status = probe.run(&app, soon()).await?;

		assert_eq!(failed, Err(Error::Timeout));
		assert_eq!(unknown, ContractStatus::Unknown);
		assert_eq!(status, ContractStatus::Ok);
		assert_eq!(app.checks.load(Ordering::Relaxed), 2);
		Ok(())
	}

	#[test]
	fn reads_the_numbers_of_a_version() {
		assert_eq!(version_numbers("v5.2.4"), [5, 2, 4]);
		assert_eq!(version_numbers("4.0.15.2941"), [4, 0, 15, 2941]);
		assert_eq!(version_numbers("v5.3.0beta1"), [5, 3, 0]);
		assert_eq!(version_numbers("nightly"), Vec::<u64>::new());
	}

	#[test]
	fn a_version_outside_the_range_is_drift() {
		let range = VersionRange {
			min: &[2, 14, 1],
			below: &[3],
		};

		assert_eq!(range.drift("api", "2.14.1"), None);
		assert_eq!(range.drift("api", "2.15.1"), None);
		assert!(range.drift("api", "2.14.0").is_some());
		assert!(range.drift("api", "3.0.0").is_some());
		assert!(range.drift("api", "nightly").is_some());
	}
}
