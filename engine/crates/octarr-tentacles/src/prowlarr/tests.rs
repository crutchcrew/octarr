//! The Prowlarr tentacle against the mock Prowlarr.
//!
//! Like the HTTP layer's tests, only the tests about time run on the paused clock.

use std::time::Duration;

use octarr_mocks::Fault;
use octarr_mocks::prowlarr::{self as mock, MockProwlarr, ProwlarrState};
use octarr_mocks::radarr as radarr_mock;
use serde_json::json;

use super::*;
use crate::breaker::BreakerState;
use crate::contract::ContractStatus;
use crate::http::{Class, ErrorClass};
use crate::time::Timestamp;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The API key of every mock. The redaction test searches for it.
const KEY: &str = "pr0wlarr-key-c84d1f06e7a3";

/// Every read the tentacle has, by name.
const READS: [&str; 4] = [
	"system_status",
	"indexers",
	"indexer_statuses",
	"health_checks",
];

fn far() -> Instant {
	Instant::now() + Duration::from_secs(30)
}

/// Options that keep nothing, so a test sees each change of the mock at once.
fn no_cache() -> Options {
	Options {
		indexers_ttl: Duration::ZERO,
		status_ttl: Duration::ZERO,
	}
}

struct Rig {
	mock: MockProwlarr,
	connector: Connector,
}

impl Rig {
	async fn start() -> Result<Self, Box<dyn std::error::Error>> {
		Ok(Self {
			mock: mock::start(ProwlarrState::example(KEY)).await?,
			connector: Connector::new()?,
		})
	}

	fn prowlarr(&self, options: Options) -> Result<Prowlarr, Error> {
		self.prowlarr_with_key(KEY, options)
	}

	fn prowlarr_with_key(&self, key: &str, options: Options) -> Result<Prowlarr, Error> {
		let settings = Prowlarr::settings(&self.mock.url(), Secret::new(key))?;

		Ok(Prowlarr::new(&self.connector, "main", settings, options))
	}

	/// Runs the read called `name` on a tentacle of its own, so one read's failure cannot open
	/// the breaker for the next.
	async fn read(&self, name: &str, deadline: Instant) -> Result<(), Error> {
		let prowlarr = self.prowlarr(no_cache())?;

		match name {
			"system_status" => prowlarr.system_status(deadline).await.map(drop),
			"indexers" => prowlarr.indexers(deadline).await.map(drop),
			"indexer_statuses" => prowlarr.indexer_statuses(deadline).await.map(drop),
			"health_checks" => prowlarr.health_checks(deadline).await.map(drop),
			_ => Err(Error::Invalid("no such read")),
		}
	}

	/// The class of error each read ends in, or `None` for a read that succeeds.
	async fn classes(&self, deadline: Duration) -> Result<Vec<Option<ErrorClass>>, Error> {
		let mut classes = Vec::new();

		for name in READS {
			let result = self.read(name, Instant::now() + deadline).await;

			classes.push(result.err().map(|error| error.class()));
		}

		Ok(classes)
	}
}

#[tokio::test]
async fn reads_the_indexers() -> TestResult {
	let rig = Rig::start().await?;
	let prowlarr = rig.prowlarr(Options::default())?;

	let status = prowlarr.system_status(far()).await?;
	let indexers = prowlarr.indexers(far()).await?;

	assert_eq!(status.version, "3.1.0.5799");
	assert_eq!(status.app_name.as_deref(), Some("Prowlarr"));
	assert!(status.start_time.is_some());
	assert_eq!(
		indexers
			.iter()
			.map(|indexer| (indexer.id, indexer.name.as_deref(), indexer.enabled))
			.collect::<Vec<_>>(),
		[
			(1, Some("Example Indexer"), true),
			(2, Some("Another Example Indexer"), true),
			(3, Some("Disabled Example Indexer"), false),
		]
	);
	assert_eq!(indexers[0].protocol, DownloadProtocol::Torrent);
	assert_eq!(indexers[0].privacy, IndexerPrivacy::Private);
	assert_eq!(indexers[0].priority, 25);
	assert_eq!(indexers[0].tags, Vec::<i64>::new());
	assert_eq!(
		indexers[0].definition_name.as_deref(),
		Some("example-indexer")
	);
	assert!(indexers[0].supports_search);
	assert!(indexers[0].added.is_some());
	assert_eq!(indexers[1].protocol, DownloadProtocol::Usenet);
	assert_eq!(indexers[1].privacy, IndexerPrivacy::Public);
	assert_eq!(indexers[1].priority, 10);
	assert_eq!(indexers[1].tags, [1]);
	Ok(())
}

#[tokio::test]
async fn reads_the_back_off_of_an_indexer_that_failed() -> TestResult {
	let rig = Rig::start().await?;
	let prowlarr = rig.prowlarr(Options::default())?;
	let failed: Timestamp = "2030-01-01T00:00:00Z".parse()?;
	let until: Timestamp = "2030-01-01T00:15:00Z".parse()?;

	let statuses = prowlarr.indexer_statuses(far()).await?;

	assert_eq!(statuses.len(), 1);
	assert_eq!(statuses[0].indexer_id, 2);
	assert_eq!(statuses[0].most_recent_failure, Some(failed));
	assert_eq!(statuses[0].disabled_till, Some(until));
	assert!(statuses[0].initial_failure < statuses[0].most_recent_failure);
	assert_eq!(statuses[0].escalation_level(), Some(3));
	assert!(statuses[0].disabled_at(failed));
	assert!(!statuses[0].disabled_at(until));
	Ok(())
}

#[test]
fn the_escalation_level_reads_back_from_the_length_of_the_back_off() -> TestResult {
	let status = |record| serde_json::from_value::<IndexerStatus>(record);
	let mut levels = Vec::new();

	for level in 1..=9 {
		levels.push(status(mock::indexer_status(1, level))?.escalation_level());
	}

	// Prowlarr writes times to a ten-millionth of a second
	let fractions = status(json!({
		"indexerId": 1,
		"disabledTill": "2030-01-01T06:00:00.1234567Z",
		"mostRecentFailure": "2030-01-01T00:00:00.1234567Z",
	}))?;
	// In its first 15 minutes Prowlarr holds any indexer back for 5 minutes at most
	let capped = status(json!({
		"indexerId": 1,
		"disabledTill": "2030-01-01T00:05:00Z",
		"mostRecentFailure": "2030-01-01T00:00:00Z",
	}))?;
	let between = status(json!({
		"indexerId": 1,
		"disabledTill": "2030-01-01T00:20:00Z",
		"mostRecentFailure": "2030-01-01T00:00:00Z",
	}))?;
	let backwards = status(json!({
		"indexerId": 1,
		"disabledTill": "2030-01-01T00:00:00Z",
		"mostRecentFailure": "2030-01-01T00:05:00Z",
	}))?;
	let too_short = status(json!({
		"indexerId": 1,
		"disabledTill": "2030-01-01T00:00:30Z",
		"mostRecentFailure": "2030-01-01T00:00:00Z",
	}))?;
	let no_failure = status(json!({ "indexerId": 1, "disabledTill": "2030-01-01T00:05:00Z" }))?;
	let bare = status(json!({ "indexerId": 1 }))?;

	assert_eq!(levels, (1..=9).map(Some).collect::<Vec<_>>());
	assert_eq!(fractions.escalation_level(), Some(7));
	assert_eq!(capped.escalation_level(), Some(2));
	assert_eq!(between.escalation_level(), Some(3));
	assert_eq!(backwards.escalation_level(), None);
	assert_eq!(too_short.escalation_level(), None);
	assert_eq!(no_failure.escalation_level(), None);
	assert_eq!(bare.escalation_level(), None);
	assert!(!bare.disabled_at(Timestamp::UNIX_EPOCH));
	Ok(())
}

#[tokio::test]
async fn reads_what_the_health_checks_found() -> TestResult {
	let rig = Rig::start().await?;
	let prowlarr = rig.prowlarr(no_cache())?;

	let found = prowlarr.health_checks(far()).await?;
	rig.mock.state().health.clear();
	let nothing = prowlarr.health_checks(far()).await?;

	assert_eq!(found.len(), 1);
	assert_eq!(found[0].source.as_deref(), Some("IndexerStatusCheck"));
	assert_eq!(found[0].result, HealthCheckResult::Warning);
	assert_eq!(
		found[0].message.as_deref(),
		Some("Indexers unavailable due to failures: Another Example Indexer")
	);
	assert!(found[0].wiki_url.is_some());
	assert_eq!(*nothing, []);
	Ok(())
}

#[tokio::test]
async fn every_read_sends_the_key_and_none_writes() -> TestResult {
	let rig = Rig::start().await?;

	for name in READS {
		rig.read(name, far()).await?;
	}

	let requests = rig.mock.requests();
	let audit = rig.connector.audit().snapshot();
	assert_eq!(
		requests
			.iter()
			.map(|request| request.path.as_str())
			.collect::<Vec<_>>(),
		[
			"/api/v1/system/status",
			"/api/v1/indexer",
			"/api/v1/indexerstatus",
			"/api/v1/health"
		]
	);
	assert!(
		requests
			.iter()
			.all(|request| request.authorized && request.method == "GET")
	);
	assert_eq!(rig.mock.writes(), []);
	assert_eq!(audit.writes_sent(), 0);
	assert!(audit.rows.iter().all(|row| row.class == Class::Read));
	assert_eq!(audit.requests_sent(), u64::try_from(requests.len())?);
	Ok(())
}

#[tokio::test]
async fn callers_inside_the_freshness_window_share_one_request() -> TestResult {
	let rig = Rig::start().await?;
	let prowlarr = rig.prowlarr(Options::default())?;

	let (first, second) = tokio::join!(
		prowlarr.indexer_statuses(far()),
		prowlarr.indexer_statuses(far())
	);
	let third = prowlarr.indexer_statuses(far()).await?;
	let (indexers, health) = tokio::join!(prowlarr.indexers(far()), prowlarr.health_checks(far()));
	let indexers_again = prowlarr.indexers(far()).await?;
	let health_again = prowlarr.health_checks(far()).await?;

	assert!(Arc::ptr_eq(&first?, &second?));
	assert_eq!(third.len(), 1);
	assert!(Arc::ptr_eq(&indexers?, &indexers_again));
	assert!(Arc::ptr_eq(&health?, &health_again));
	assert_eq!(rig.mock.requests_to("/api/v1/indexerstatus").len(), 1);
	assert_eq!(rig.mock.requests_to("/api/v1/indexer").len(), 1);
	assert_eq!(rig.mock.requests_to("/api/v1/health").len(), 1);
	Ok(())
}

#[tokio::test]
async fn a_refused_key_is_auth_and_is_not_sent_again() -> TestResult {
	let rig = Rig::start().await?;
	let prowlarr = rig.prowlarr_with_key("not-the-key", no_cache())?;

	let first = prowlarr.indexers(far()).await;
	let second = prowlarr.indexers(far()).await;

	assert_eq!(first, Err(Error::Auth { code: 401 }));
	assert!(matches!(second, Err(Error::BreakerOpen { .. })));
	assert_eq!(rig.mock.requests().len(), 1);
	assert_eq!(prowlarr.health().breaker.state, BreakerState::Open);
	assert!(prowlarr.health().breaker.refused_credential);
	Ok(())
}

#[tokio::test]
async fn an_injected_401_is_auth_on_every_read() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::Unauthorized);

	let classes = rig.classes(Duration::from_secs(30)).await?;

	assert_eq!(classes, [Some(ErrorClass::Auth); 4]);
	Ok(())
}

#[tokio::test]
async fn an_injected_5xx_is_status_on_every_read() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::ServerError(503));

	let classes = rig.classes(Duration::from_secs(30)).await?;
	let one = rig.read("indexer_statuses", far()).await;

	assert_eq!(classes, [Some(ErrorClass::Status); 4]);
	assert!(matches!(one, Err(Error::Status { code: 503, .. })));
	Ok(())
}

#[tokio::test]
async fn an_injected_reset_is_reset_on_every_read() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::Reset);

	let classes = rig.classes(Duration::from_secs(30)).await?;

	assert_eq!(classes, [Some(ErrorClass::Reset); 4]);
	Ok(())
}

#[tokio::test]
async fn injected_malformed_json_is_decode_on_every_read() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::MalformedJson);

	let classes = rig.classes(Duration::from_secs(30)).await?;

	assert_eq!(classes, [Some(ErrorClass::Decode); 4]);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_injected_timeout_is_timeout_on_every_read_at_the_deadline() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::Timeout);
	let started = Instant::now();

	let classes = rig.classes(Duration::from_secs(5)).await?;

	assert_eq!(classes, [Some(ErrorClass::Timeout); 4]);
	assert_eq!(started.elapsed(), Duration::from_secs(20));
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_injected_slow_body_is_cut_off_at_the_deadline() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock
		.inject("*", Fault::SlowBody(Duration::from_secs(60)));

	let classes = rig.classes(Duration::from_secs(5)).await?;

	assert_eq!(classes, [Some(ErrorClass::Timeout); 4]);
	Ok(())
}

#[tokio::test]
async fn an_injected_slow_body_that_arrives_in_time_is_read_whole() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::SlowBody(Duration::ZERO));
	let prowlarr = rig.prowlarr(no_cache())?;

	let classes = rig.classes(Duration::from_secs(30)).await?;
	let indexers = prowlarr.indexers(far()).await?;

	assert_eq!(classes, [None; 4]);
	assert_eq!(indexers.len(), 3);
	Ok(())
}

#[tokio::test]
async fn an_injected_unknown_enum_value_reads_as_unknown() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::UnknownEnum);
	let prowlarr = rig.prowlarr(no_cache())?;
	let future = "valueFromTheFuture".to_owned();

	let classes = rig.classes(Duration::from_secs(30)).await?;
	let indexers = prowlarr.indexers(far()).await?;
	let health = prowlarr.health_checks(far()).await?;

	assert_eq!(classes, [None; 4]);
	assert_eq!(indexers.len(), 3);
	assert_eq!(
		indexers[0].protocol,
		DownloadProtocol::Unknown(future.clone())
	);
	assert_eq!(indexers[0].privacy, IndexerPrivacy::Unknown(future.clone()));
	assert!(indexers[0].enabled);
	assert_eq!(health[0].result, HealthCheckResult::Unknown(future));
	Ok(())
}

#[tokio::test]
async fn odd_records_do_not_fail_a_list() -> TestResult {
	let rig = Rig::start().await?;
	let prowlarr = rig.prowlarr(no_cache())?;
	rig.mock.state().indexers.push(json!({
		"id": 9,
		"name": null,
		"tags": null,
		"added": "0001-01-01T00:00:00",
		"privacy": 2,
		"aFieldFromTheFuture": { "nested": [1, 2, 3] },
	}));
	rig.mock.state().indexer_statuses.push(json!({
		"indexerId": 9,
		"disabledTill": null,
		"mostRecentFailure": "",
	}));
	rig.mock.state().health.push(json!({}));

	let indexers = prowlarr.indexers(far()).await?;
	let statuses = prowlarr.indexer_statuses(far()).await?;
	let health = prowlarr.health_checks(far()).await?;

	let odd = indexers
		.iter()
		.find(|indexer| indexer.id == 9)
		.ok_or("no indexer 9")?;
	let bare = statuses
		.iter()
		.find(|status| status.indexer_id == 9)
		.ok_or("no status of indexer 9")?;
	assert_eq!(odd.name, None);
	assert!(!odd.enabled);
	assert_eq!(odd.tags, Vec::<i64>::new());
	assert_eq!(odd.added, None);
	assert_eq!(odd.protocol, DownloadProtocol::default());
	assert_eq!(odd.privacy, IndexerPrivacy::Unknown("2".to_owned()));
	assert_eq!(bare.disabled_till, None);
	assert_eq!(bare.most_recent_failure, None);
	assert_eq!(bare.escalation_level(), None);
	assert_eq!(health.len(), 2);
	assert_eq!(health[1].source, None);
	assert_eq!(health[1].result, HealthCheckResult::default());
	Ok(())
}

#[tokio::test]
async fn the_probe_reads_the_version_and_checks_it_again_when_it_changes() -> TestResult {
	let rig = Rig::start().await?;
	let prowlarr = rig.prowlarr(no_cache())?;
	let before = prowlarr.health();

	let first = prowlarr.probe(far()).await;
	let after_first = rig.mock.requests_to("/api/v1/system/status").len();
	let same = prowlarr.probe(far()).await;
	let after_same = rig.mock.requests_to("/api/v1/system/status").len();
	rig.mock.state().version = "4.0.0.6000".to_owned();
	let newer = prowlarr.probe(far()).await;
	rig.mock.state().version = "1.37.0.5076".to_owned();
	let back = prowlarr.probe(far()).await;

	assert_eq!(before.version, None);
	assert_eq!(before.contract, ContractStatus::Unknown);
	assert!(!before.reachable);
	assert_eq!(first.id.to_string(), "prowlarr/main");
	assert_eq!(first.version.as_deref(), Some("3.1.0.5799"));
	assert_eq!(first.contract, ContractStatus::Ok);
	assert!(first.reachable);
	assert!(first.last_success.is_some());
	assert_eq!(after_first, 2);
	assert_eq!(same.contract, ContractStatus::Ok);
	assert_eq!(after_same, 3);
	assert_eq!(newer.version.as_deref(), Some("4.0.0.6000"));
	assert_eq!(
		newer.contract,
		ContractStatus::Drift(vec![Drift {
			what: "version".to_owned(),
			expected: "1 or later, below 4".to_owned(),
			found: "4.0.0.6000".to_owned(),
		}])
	);
	assert_eq!(back.version.as_deref(), Some("1.37.0.5076"));
	assert_eq!(back.contract, ContractStatus::Ok);
	Ok(())
}

/// Radarr answers API v3 only, so a Prowlarr tentacle pointed at one gets no version at all: the
/// contract stays unknown and the health shows the 404.
#[tokio::test]
async fn the_probe_of_a_radarr_at_the_address_finds_no_prowlarr() -> TestResult {
	let radarr = radarr_mock::start(radarr_mock::RadarrState::example(KEY)).await?;
	let connector = Connector::new()?;
	let settings = Prowlarr::settings(&radarr.url(), Secret::new(KEY))?;
	let prowlarr = Prowlarr::new(&connector, "main", settings, no_cache());

	let health = prowlarr.probe(far()).await;

	assert_eq!(health.contract, ContractStatus::Unknown);
	assert_eq!(health.version, None);
	assert!(health.reachable);
	assert_eq!(
		health.last_error.map(|error| error.class),
		Some(ErrorClass::Status)
	);
	assert_eq!(radarr.writes(), []);
	Ok(())
}

#[tokio::test]
async fn the_probe_of_an_app_that_fails_shows_in_the_health() -> TestResult {
	let rig = Rig::start().await?;
	let prowlarr = rig.prowlarr(no_cache())?;
	rig.mock.inject("*", Fault::ServerError(500));

	let failing = prowlarr.probe(far()).await;
	rig.mock.clear_faults();
	let working = prowlarr.probe(far()).await;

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
async fn no_error_or_debug_output_holds_the_key() -> TestResult {
	let rig = Rig::start().await?;
	let prowlarr = rig.prowlarr(no_cache())?;
	let settings = Prowlarr::settings(&rig.mock.url(), Secret::new(KEY))?;
	let mut outputs = vec![format!("{prowlarr:?}"), format!("{settings:?}")];
	let mut echoes = Vec::new();

	for fault in [
		Fault::Unauthorized,
		Fault::ServerError(502),
		Fault::Reset,
		Fault::MalformedJson,
	] {
		rig.mock.clear_faults();
		rig.mock.inject("*", fault);

		for name in READS {
			if let Err(error) = rig.read(name, far()).await {
				outputs.push(format!("{error} {error:?}"));
			}
		}
	}

	// A Prowlarr that sends the key where a number should be: the decoder quotes what it found
	rig.mock.clear_faults();
	rig.mock.state().indexers.push(json!({ "id": KEY }));
	rig.mock
		.state()
		.indexer_statuses
		.push(json!({ "indexerId": KEY }));

	for name in READS {
		if let Err(error) = rig.read(name, far()).await {
			echoes.push(format!("{error} {error:?}"));
		}
	}

	outputs.push(format!("{:?}", prowlarr.health()));
	outputs.push(format!("{:?}", rig.connector.audit().snapshot()));
	assert_eq!(outputs.len(), 4 + 4 * READS.len());
	// The indexers and their back-off: the other two reads hold no number the state can bend
	assert_eq!(echoes.len(), 2);
	assert!(
		echoes.iter().all(|echo| echo.contains("[redacted]")),
		"{echoes:?}"
	);
	assert!(
		outputs
			.iter()
			.chain(&echoes)
			.all(|output| !output.contains(KEY)),
		"{outputs:?} {echoes:?}"
	);
	Ok(())
}
