//! The `FlareSolverr` tentacle against the mock `FlareSolverr`.
//!
//! Like the HTTP layer's tests, only the tests about time run on the paused clock. `FlareSolverr`
//! takes no credential, so there is no refused key and no key to redact: the last test holds
//! that no error and no snapshot carries the address the tentacle talks to.

use std::time::Duration;

use octarr_mocks::Fault;
use octarr_mocks::flaresolverr::{self as mock, FlareSolverrState, MockFlareSolverr};
use octarr_mocks::prowlarr as prowlarr_mock;

use super::*;
use crate::contract::ContractStatus;
use crate::http::{Class, ErrorClass};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn far() -> Instant {
	Instant::now() + Duration::from_secs(30)
}

struct Rig {
	mock: MockFlareSolverr,
	connector: Connector,
}

impl Rig {
	async fn start() -> Result<Self, Box<dyn std::error::Error>> {
		Ok(Self {
			mock: mock::start(FlareSolverrState::example()).await?,
			connector: Connector::new()?,
		})
	}

	fn flaresolverr(&self) -> Result<FlareSolverr, Error> {
		let settings = FlareSolverr::settings(&self.mock.url())?;

		Ok(FlareSolverr::new(
			&self.connector,
			"main",
			settings,
			Options::default(),
		))
	}

	/// The class of error the one read ends in on a tentacle of its own, or `None` when it
	/// succeeds.
	async fn class(&self, deadline: Duration) -> Result<Option<ErrorClass>, Error> {
		let result = self.flaresolverr()?.index(Instant::now() + deadline).await;

		Ok(result.err().map(|error| error.class()))
	}
}

#[tokio::test]
async fn reads_the_index() -> TestResult {
	let rig = Rig::start().await?;
	let flaresolverr = rig.flaresolverr()?;

	let index = flaresolverr.index(far()).await?;

	assert_eq!(index.message.as_deref(), Some("FlareSolverr is ready!"));
	assert!(index.is_ready());
	assert_eq!(index.version, "3.5.2");
	assert!(
		index
			.user_agent
			.as_deref()
			.is_some_and(|agent| agent.starts_with("Mozilla/5.0"))
	);
	Ok(())
}

#[tokio::test]
async fn the_read_sends_no_credential_and_does_not_write() -> TestResult {
	let rig = Rig::start().await?;
	let flaresolverr = rig.flaresolverr()?;

	flaresolverr.index(far()).await?;

	let requests = rig.mock.requests();
	let audit = rig.connector.audit().snapshot();
	assert_eq!(
		requests
			.iter()
			.map(|request| (request.method.as_str(), request.path.as_str()))
			.collect::<Vec<_>>(),
		[("GET", "/")]
	);
	assert_eq!(rig.mock.writes(), []);
	assert_eq!(audit.writes_sent(), 0);
	assert_eq!(audit.notifications_sent(), 0);
	assert!(audit.rows.iter().all(|row| row.class == Class::Read));
	assert_eq!(audit.requests_sent(), 1);
	Ok(())
}

#[tokio::test]
async fn an_injected_401_is_auth() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::Unauthorized);

	assert_eq!(
		rig.class(Duration::from_secs(30)).await?,
		Some(ErrorClass::Auth)
	);
	Ok(())
}

#[tokio::test]
async fn an_injected_5xx_is_status() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::ServerError(500));
	let flaresolverr = rig.flaresolverr()?;

	let result = flaresolverr.index(far()).await;

	assert!(matches!(result, Err(Error::Status { code: 500, .. })));
	Ok(())
}

#[tokio::test]
async fn an_injected_reset_is_reset() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::Reset);

	assert_eq!(
		rig.class(Duration::from_secs(30)).await?,
		Some(ErrorClass::Reset)
	);
	Ok(())
}

#[tokio::test]
async fn injected_malformed_json_is_decode() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::MalformedJson);

	assert_eq!(
		rig.class(Duration::from_secs(30)).await?,
		Some(ErrorClass::Decode)
	);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_injected_timeout_is_timeout_at_the_deadline() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::Timeout);
	let started = Instant::now();

	let class = rig.class(Duration::from_secs(5)).await?;

	assert_eq!(class, Some(ErrorClass::Timeout));
	assert_eq!(started.elapsed(), Duration::from_secs(5));
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_injected_slow_body_is_cut_off_at_the_deadline() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock
		.inject("*", Fault::SlowBody(Duration::from_secs(60)));

	assert_eq!(
		rig.class(Duration::from_secs(5)).await?,
		Some(ErrorClass::Timeout)
	);
	Ok(())
}

#[tokio::test]
async fn an_injected_slow_body_that_arrives_in_time_is_read_whole() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::SlowBody(Duration::ZERO));
	let flaresolverr = rig.flaresolverr()?;

	let index = flaresolverr.index(far()).await?;

	assert_eq!(index.version, "3.5.2");
	Ok(())
}

/// The index holds no enum, so the fault that rewrites enum values changes nothing here.
#[tokio::test]
async fn an_injected_unknown_enum_value_changes_nothing() -> TestResult {
	let rig = Rig::start().await?;
	let flaresolverr = rig.flaresolverr()?;
	let plain = flaresolverr.index(far()).await?;
	rig.mock.inject("*", Fault::UnknownEnum);

	let rewritten = flaresolverr.index(far()).await?;

	assert_eq!(rewritten, plain);
	Ok(())
}

#[test]
fn an_odd_index_still_reads() -> TestResult {
	let empty: Index = serde_json::from_str("{}")?;
	let nulls: Index =
		serde_json::from_str(r#"{"msg":null,"version":null,"userAgent":null,"extra":[1]}"#)?;

	assert_eq!(empty, nulls);
	assert_eq!(empty.message, None);
	assert_eq!(empty.version, "");
	assert_eq!(empty.user_agent, None);
	assert!(!empty.is_ready());
	Ok(())
}

#[tokio::test]
async fn the_probe_reads_the_version_and_checks_it_again_when_it_changes() -> TestResult {
	let rig = Rig::start().await?;
	let flaresolverr = rig.flaresolverr()?;
	let before = flaresolverr.health();

	let first = flaresolverr.probe(far()).await;
	let after_first = rig.mock.requests_to("/").len();
	let same = flaresolverr.probe(far()).await;
	let after_same = rig.mock.requests_to("/").len();
	rig.mock.state().version = "4.0.0".to_owned();
	let newer = flaresolverr.probe(far()).await;
	rig.mock.state().version = "3.0.0".to_owned();
	let back = flaresolverr.probe(far()).await;

	assert_eq!(before.version, None);
	assert_eq!(before.contract, ContractStatus::Unknown);
	assert!(!before.reachable);
	assert_eq!(first.id.to_string(), "flaresolverr/main");
	assert_eq!(first.version.as_deref(), Some("3.5.2"));
	assert_eq!(first.contract, ContractStatus::Ok);
	assert!(first.reachable);
	assert_eq!(after_first, 2);
	assert_eq!(same.contract, ContractStatus::Ok);
	assert_eq!(after_same, 3);
	assert_eq!(newer.version.as_deref(), Some("4.0.0"));
	assert_eq!(
		newer.contract,
		ContractStatus::Drift(vec![Drift {
			what: "version".to_owned(),
			expected: "3 or later, below 4".to_owned(),
			found: "4.0.0".to_owned(),
		}])
	);
	assert_eq!(back.contract, ContractStatus::Ok);
	assert_eq!(rig.mock.writes(), []);
	Ok(())
}

#[tokio::test]
async fn the_probe_of_an_app_that_greets_otherwise_is_drift() -> TestResult {
	let rig = Rig::start().await?;
	let flaresolverr = rig.flaresolverr()?;
	rig.mock.state().message = "Some other solver".to_owned();
	rig.mock.state().version = String::new();

	let health = flaresolverr.probe(far()).await;

	assert_eq!(
		health.contract,
		ContractStatus::Drift(vec![
			Drift {
				what: "version".to_owned(),
				expected: "3 or later, below 4".to_owned(),
				found: String::new(),
			},
			Drift {
				what: "message".to_owned(),
				expected: "FlareSolverr is ready!".to_owned(),
				found: "Some other solver".to_owned(),
			},
		])
	);
	Ok(())
}

/// A Prowlarr refuses a request that carries no key, so a `FlareSolverr` tentacle pointed at one
/// gets no version at all: the contract stays unknown and the health shows the refusal.
#[tokio::test]
async fn the_probe_of_a_prowlarr_at_the_address_finds_no_flaresolverr() -> TestResult {
	let prowlarr = prowlarr_mock::start(prowlarr_mock::ProwlarrState::example("key")).await?;
	let connector = Connector::new()?;
	let settings = FlareSolverr::settings(&prowlarr.url())?;
	let flaresolverr = FlareSolverr::new(&connector, "main", settings, Options::default());

	let health = flaresolverr.probe(far()).await;

	assert_eq!(health.contract, ContractStatus::Unknown);
	assert_eq!(health.version, None);
	assert!(health.reachable);
	assert_eq!(
		health.last_error.map(|error| error.class),
		Some(ErrorClass::Auth)
	);
	assert_eq!(prowlarr.writes(), []);
	Ok(())
}

#[tokio::test]
async fn the_probe_of_an_app_that_fails_shows_in_the_health() -> TestResult {
	let rig = Rig::start().await?;
	let flaresolverr = rig.flaresolverr()?;
	rig.mock.inject("*", Fault::ServerError(500));

	let failing = flaresolverr.probe(far()).await;
	rig.mock.clear_faults();
	let working = flaresolverr.probe(far()).await;

	assert_eq!(failing.contract, ContractStatus::Unknown);
	assert_eq!(failing.version, None);
	assert!(failing.reachable);
	assert_eq!(
		failing.last_error.map(|error| error.class),
		Some(ErrorClass::Status)
	);
	assert_eq!(failing.breaker.consecutive_failures, 1);
	assert_eq!(working.contract, ContractStatus::Ok);
	assert_eq!(working.breaker.consecutive_failures, 0);
	Ok(())
}

#[tokio::test]
async fn no_error_or_debug_output_holds_the_address() -> TestResult {
	let rig = Rig::start().await?;
	let flaresolverr = rig.flaresolverr()?;
	let address = rig.mock.address().to_string();
	let mut outputs = Vec::new();

	for fault in [
		Fault::Unauthorized,
		Fault::ServerError(502),
		Fault::Reset,
		Fault::MalformedJson,
	] {
		rig.mock.clear_faults();
		rig.mock.inject("*", fault);

		if let Err(error) = rig.flaresolverr()?.index(far()).await {
			outputs.push(format!("{error} {error:?}"));
		}
	}

	outputs.push(format!("{:?}", flaresolverr.health()));
	outputs.push(format!("{:?}", rig.connector.audit().snapshot()));
	assert_eq!(outputs.len(), 6);
	assert!(
		outputs.iter().all(|output| !output.contains(&address)),
		"{outputs:?}"
	);
	Ok(())
}
