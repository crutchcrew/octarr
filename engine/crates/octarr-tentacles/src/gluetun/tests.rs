//! The gluetun tentacle against the mock gluetun.
//!
//! Like the HTTP layer's tests, only the tests about time run on the paused clock.

use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use octarr_mocks::Fault;
use octarr_mocks::gluetun::{self as mock, GluetunState, MockGluetun};
use serde_json::json;

use super::*;
use crate::breaker::BreakerState;
use crate::contract::ContractStatus;
use crate::http::{Class, ErrorClass};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The API key of every mock. The redaction test searches for it.
const KEY: &str = "glu3tun-key-7e19c0a4b6d2";

/// Every read the tentacle has, by name.
const READS: [&str; 4] = ["build", "vpn_status", "forwarded_ports", "public_ip"];

fn far() -> Instant {
	Instant::now() + Duration::from_secs(30)
}

/// Options that keep nothing, so a test sees each change of the mock at once.
fn no_cache() -> Options {
	Options {
		status_ttl: Duration::ZERO,
		public_ip_ttl: Duration::ZERO,
	}
}

fn route_drift() -> Drift {
	Drift {
		what: "port forward route".to_owned(),
		expected: "/v1/portforward".to_owned(),
		found: "/v1/openvpn/portforwarded".to_owned(),
	}
}

struct Rig {
	mock: MockGluetun,
	connector: Connector,
}

impl Rig {
	async fn start() -> Result<Self, Box<dyn std::error::Error>> {
		Self::serving(GluetunState::example(KEY)).await
	}

	async fn serving(state: GluetunState) -> Result<Self, Box<dyn std::error::Error>> {
		Ok(Self {
			mock: mock::start(state).await?,
			connector: Connector::new()?,
		})
	}

	fn gluetun(&self, options: Options) -> Result<Gluetun, Error> {
		self.gluetun_with(Auth::ApiKey(Secret::new(KEY)), options)
	}

	fn gluetun_with(&self, auth: Auth, options: Options) -> Result<Gluetun, Error> {
		let settings = Gluetun::settings(&self.mock.url(), auth)?;

		Ok(Gluetun::new(&self.connector, "main", settings, options))
	}

	/// Runs the read called `name` on a tentacle of its own, so one read's failure cannot open
	/// the breaker for the next.
	async fn read(&self, name: &str, deadline: Instant) -> Result<(), Error> {
		let gluetun = self.gluetun(no_cache())?;

		match name {
			"build" => gluetun.build(deadline).await.map(drop),
			"vpn_status" => gluetun.vpn_status(deadline).await.map(drop),
			"forwarded_ports" => gluetun.forwarded_ports(deadline).await.map(drop),
			"public_ip" => gluetun.public_ip(deadline).await.map(drop),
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
async fn reads_the_status_the_port_and_the_address() -> TestResult {
	let rig = Rig::start().await?;
	let gluetun = rig.gluetun(Options::default())?;

	let build = gluetun.build(far()).await?;
	let status = gluetun.vpn_status(far()).await?;
	let ports = gluetun.forwarded_ports(far()).await?;
	let address = gluetun.public_ip(far()).await?;

	assert_eq!(build.version, "v3.41.3");
	assert_eq!(build.commit.as_deref(), Some("0a1b2c3"));
	assert!(build.created.is_some());
	assert_eq!(status, VpnStatus::Running);
	assert_eq!(ports.ports, [45_678]);
	assert_eq!(ports.port(), Some(45_678));
	assert_eq!(address.ip, Some(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7))));
	assert_eq!(address.country.as_deref(), Some("Exampleland"));
	assert_eq!(address.city.as_deref(), Some("Example City"));
	assert_eq!(address.organization.as_deref(), Some("AS64496 Example VPN"));
	assert_eq!(address.timezone.as_deref(), Some("Etc/UTC"));
	Ok(())
}

#[tokio::test]
async fn no_forwarded_port_is_an_answer_and_a_failure_is_an_error() -> TestResult {
	let rig = Rig::start().await?;
	let gluetun = rig.gluetun(no_cache())?;

	rig.mock.state().forwarded_ports = None;
	let off = gluetun.forwarded_ports(far()).await;
	rig.mock.state().forwarded_ports = Some(Vec::new());
	let waiting = gluetun.forwarded_ports(far()).await;
	rig.mock.state().forwarded_ports = Some(vec![51_820, 51_821]);
	let two = gluetun.forwarded_ports(far()).await;
	rig.mock.inject("/v1/portforward", Fault::ServerError(500));
	let failed = gluetun.forwarded_ports(far()).await;

	assert_eq!(off.as_ref().map(ForwardedPorts::port), Ok(None));
	assert_eq!(waiting.as_ref().map(ForwardedPorts::port), Ok(None));
	assert_eq!(two.as_ref().map(ForwardedPorts::port), Ok(Some(51_820)));
	assert_eq!(two.map(|ports| ports.ports), Ok(vec![51_820, 51_821]));
	assert!(matches!(failed, Err(Error::Status { code: 500, .. })));
	Ok(())
}

#[test]
fn reads_the_forwarded_port_in_every_form_gluetun_writes_it() -> TestResult {
	let read = |answer| serde_json::from_value::<ForwardedPorts>(answer);

	let off = read(json!({ "port": 0, "ports": null }))?;
	let waiting = read(json!({ "port": 0, "ports": [] }))?;
	let one = read(json!({ "port": 5914, "ports": [5914] }))?;
	// Before `ports` existed, and after `port` is gone
	let only_port = read(json!({ "port": 5914 }))?;
	let only_ports = read(json!({ "ports": [5914, 5915] }))?;
	let only_null = read(json!({ "ports": null }))?;
	let untidy = read(json!({ "port": 5914, "ports": [5914, 0, 5914, 6000], "more": true }))?;
	let nothing = read(json!({}));
	let too_large = read(json!({ "port": 70_000 }));
	let text = read(json!({ "port": "5914" }));

	assert_eq!(off.port(), None);
	assert_eq!(waiting.port(), None);
	assert_eq!(one.port(), Some(5914));
	assert_eq!(only_port.ports, [5914]);
	assert_eq!(only_ports.ports, [5914, 5915]);
	assert_eq!(only_null.port(), None);
	assert_eq!(untidy.ports, [5914, 6000]);
	// An answer that names no port is not "no port forwarded"
	assert!(nothing.is_err_and(|error| error.to_string() == "the answer names no forwarded port"));
	assert!(too_large.is_err());
	assert!(text.is_err());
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
			"/v1/version",
			"/v1/vpn/status",
			"/v1/portforward",
			"/v1/publicip/ip"
		]
	);
	assert!(
		requests
			.iter()
			.all(|request| request.authorized && request.method == "GET")
	);
	assert_eq!(rig.mock.writes(), []);
	assert_eq!(rig.mock.state().vpn_status, "running");
	assert_eq!(audit.writes_sent(), 0);
	assert_eq!(audit.notifications_sent(), 0);
	assert!(audit.rows.iter().all(|row| row.class == Class::Read));
	assert_eq!(audit.requests_sent(), u64::try_from(requests.len())?);
	Ok(())
}

#[tokio::test]
async fn a_role_without_authentication_takes_no_key() -> TestResult {
	let rig = Rig::serving(GluetunState::example("")).await?;
	let gluetun = rig.gluetun_with(Auth::None, no_cache())?;

	let status = gluetun.vpn_status(far()).await?;
	let ports = gluetun.forwarded_ports(far()).await?;
	let health = gluetun.probe(far()).await;

	assert_eq!(status, VpnStatus::Running);
	assert_eq!(ports.port(), Some(45_678));
	assert_eq!(health.contract, ContractStatus::Ok);
	assert_eq!(rig.mock.writes(), []);
	Ok(())
}

#[tokio::test]
async fn callers_inside_the_freshness_window_share_one_request() -> TestResult {
	let rig = Rig::start().await?;
	let gluetun = rig.gluetun(Options::default())?;

	let (first, second) = tokio::join!(
		gluetun.forwarded_ports(far()),
		gluetun.forwarded_ports(far())
	);
	let third = gluetun.forwarded_ports(far()).await?;
	let (status, address) = tokio::join!(gluetun.vpn_status(far()), gluetun.public_ip(far()));
	let status_again = gluetun.vpn_status(far()).await?;
	let address_again = gluetun.public_ip(far()).await?;

	assert_eq!(first?, second?);
	assert_eq!(third.port(), Some(45_678));
	assert_eq!(status?, status_again);
	assert!(Arc::ptr_eq(&address?, &address_again));
	assert_eq!(rig.mock.requests_to("/v1/portforward").len(), 1);
	assert_eq!(rig.mock.requests_to("/v1/vpn/status").len(), 1);
	assert_eq!(rig.mock.requests_to("/v1/publicip/ip").len(), 1);
	Ok(())
}

#[tokio::test]
async fn a_refused_key_is_auth_and_is_not_sent_again() -> TestResult {
	let rig = Rig::start().await?;
	let gluetun = rig.gluetun_with(Auth::ApiKey(Secret::new("not-the-key")), no_cache())?;

	let first = gluetun.vpn_status(far()).await;
	let second = gluetun.vpn_status(far()).await;

	assert_eq!(first, Err(Error::Auth { code: 401 }));
	assert!(matches!(second, Err(Error::BreakerOpen { .. })));
	assert_eq!(rig.mock.requests().len(), 1);
	assert_eq!(gluetun.health().breaker.state, BreakerState::Open);
	assert!(gluetun.health().breaker.refused_credential);
	Ok(())
}

/// gluetun answers a route its role does not open as it answers a wrong key, so the tentacle
/// cannot tell them apart: the module's documentation says which routes the role must open.
#[tokio::test]
async fn a_route_the_role_does_not_open_reads_as_a_refused_key() -> TestResult {
	let rig = Rig::start().await?;
	let gluetun = rig.gluetun(no_cache())?;
	rig.mock
		.state()
		.closed_routes
		.push("/v1/publicip/ip".to_owned());

	let open = gluetun.vpn_status(far()).await;
	let closed = gluetun.public_ip(far()).await;
	let after = gluetun.vpn_status(far()).await;

	assert_eq!(open, Ok(VpnStatus::Running));
	assert_eq!(closed, Err(Error::Auth { code: 401 }));
	assert!(matches!(after, Err(Error::BreakerOpen { .. })));
	assert!(gluetun.health().breaker.refused_credential);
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
	let one = rig.read("forwarded_ports", far()).await;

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
	let gluetun = rig.gluetun(no_cache())?;

	let classes = rig.classes(Duration::from_secs(30)).await?;
	let ports = gluetun.forwarded_ports(far()).await?;

	assert_eq!(classes, [None; 4]);
	assert_eq!(ports.port(), Some(45_678));
	Ok(())
}

#[tokio::test]
async fn an_injected_unknown_enum_value_reads_as_unknown() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::UnknownEnum);
	let gluetun = rig.gluetun(no_cache())?;

	let classes = rig.classes(Duration::from_secs(30)).await?;
	let status = gluetun.vpn_status(far()).await?;

	assert_eq!(classes, [None; 4]);
	assert_eq!(status, VpnStatus::Unknown("valueFromTheFuture".to_owned()));
	assert_ne!(status, VpnStatus::Running);
	Ok(())
}

#[tokio::test]
async fn odd_answers_still_read() -> TestResult {
	let rig = Rig::start().await?;
	let gluetun = rig.gluetun(no_cache())?;

	// gluetun writes an empty address until it has asked for it
	rig.mock.state().public_ip = json!({ "public_ip": "" });
	let unknown = gluetun.public_ip(far()).await?;
	rig.mock.state().public_ip = json!({
		"public_ip": "2001:db8::7",
		"country": null,
		"aFieldFromTheFuture": [1, 2, 3],
	});
	let sixth = gluetun.public_ip(far()).await?;
	rig.mock.state().public_ip = json!({ "public_ip": "not an address" });
	let nonsense = gluetun.public_ip(far()).await?;
	rig.mock.state().vpn_status = "crashed".to_owned();
	let crashed = gluetun.vpn_status(far()).await?;
	let no_status: StatusAnswer = serde_json::from_value(json!({}))?;
	let bare_build: Build = serde_json::from_value(json!({ "created": "an unknown date" }))?;

	assert_eq!(unknown.ip, None);
	assert_eq!(unknown.country, None);
	assert_eq!(sixth.ip, Some("2001:db8::7".parse()?));
	assert_eq!(sixth.country, None);
	assert_eq!(nonsense.ip, None);
	assert_eq!(crashed, VpnStatus::Crashed);
	assert_eq!(no_status.status, VpnStatus::default());
	assert_eq!(bare_build.version, "");
	assert_eq!(bare_build.created, None);
	Ok(())
}

#[tokio::test]
async fn the_probe_reads_the_version_and_checks_it_again_when_it_changes() -> TestResult {
	let rig = Rig::start().await?;
	let gluetun = rig.gluetun(no_cache())?;
	let before = gluetun.health();

	let first = gluetun.probe(far()).await;
	let after_first = rig.mock.requests().len();
	let same = gluetun.probe(far()).await;
	let after_same = rig.mock.requests().len();
	rig.mock.state().version = "v4.0.0".to_owned();
	let newer = gluetun.probe(far()).await;
	// An image built from the main branch: no range can place it, so its routes speak for it
	rig.mock.state().version = "latest".to_owned();
	let rolling = gluetun.probe(far()).await;

	assert_eq!(before.version, None);
	assert_eq!(before.contract, ContractStatus::Unknown);
	assert!(!before.reachable);
	assert_eq!(first.id.to_string(), "gluetun/main");
	assert_eq!(first.version.as_deref(), Some("v3.41.3"));
	assert_eq!(first.contract, ContractStatus::Ok);
	assert!(first.reachable);
	// The version, then the route of the forwarded port
	assert_eq!(after_first, 2);
	assert_eq!(same.contract, ContractStatus::Ok);
	assert_eq!(after_same, 3);
	assert_eq!(
		newer.contract,
		ContractStatus::Drift(vec![Drift {
			what: "version".to_owned(),
			expected: "3.41 or later, below 4".to_owned(),
			found: "v4.0.0".to_owned(),
		}])
	);
	assert_eq!(rolling.version.as_deref(), Some("latest"));
	assert_eq!(rolling.contract, ContractStatus::Ok);
	// A current gluetun is never asked for the old route, which its role need not open
	assert_eq!(rig.mock.requests_to("/v1/openvpn/portforwarded"), []);
	assert_eq!(rig.mock.writes(), []);
	Ok(())
}

/// gluetun 3.39 and 3.40 answer 401 for the route they do not have. The check knows from the
/// version not to ask for it, so the breaker stays closed and the drift is found.
#[tokio::test]
async fn the_probe_of_a_gluetun_with_only_the_old_route_is_drift() -> TestResult {
	let mut state = GluetunState::example(KEY);
	state.version = "v3.40.0".to_owned();
	state.no_port_forward_route = Some(401);
	let rig = Rig::serving(state).await?;
	let gluetun = rig.gluetun(no_cache())?;

	let health = gluetun.probe(far()).await;

	assert_eq!(
		health.contract,
		ContractStatus::Drift(vec![Drift {
			what: "version".to_owned(),
			expected: "3.41 or later, below 4".to_owned(),
			found: "v3.40.0".to_owned(),
		}])
	);
	// The version said it all: neither route is asked for
	assert_eq!(rig.mock.requests_to("/v1/portforward"), []);
	assert_eq!(rig.mock.requests_to("/v1/openvpn/portforwarded"), []);
	assert_eq!(health.breaker.state, BreakerState::Closed);
	assert_eq!(rig.mock.writes(), []);
	Ok(())
}

/// A version outside the range is drift whatever its routes do: a route that fails or answers
/// in another shape does not take the report with it.
#[tokio::test]
async fn a_version_out_of_range_is_drift_whatever_the_routes_answer() -> TestResult {
	let drift = |found: &str| {
		ContractStatus::Drift(vec![Drift {
			what: "version".to_owned(),
			expected: "3.41 or later, below 4".to_owned(),
			found: found.to_owned(),
		}])
	};
	let mut newer = GluetunState::example(KEY);
	newer.version = "v4.0.0".to_owned();
	let mut older = GluetunState::example(KEY);
	older.version = "v3.40.0".to_owned();
	let broken = Rig::serving(newer.clone()).await?;
	let reshaped = Rig::serving(newer).await?;
	let old = Rig::serving(older).await?;
	broken
		.mock
		.inject("/v1/portforward", Fault::ServerError(500));
	reshaped
		.mock
		.inject("/v1/portforward", Fault::MalformedJson);
	old.mock
		.inject("/v1/openvpn/portforwarded", Fault::ServerError(500));

	let broken = broken.gluetun(no_cache())?.probe(far()).await;
	let reshaped = reshaped.gluetun(no_cache())?.probe(far()).await;
	let old = old.gluetun(no_cache())?.probe(far()).await;

	assert_eq!(broken.contract, drift("v4.0.0"));
	assert_eq!(reshaped.contract, drift("v4.0.0"));
	assert_eq!(old.contract, drift("v3.40.0"));
	Ok(())
}

/// A build without a version from before 3.39 says outright that it has no such route, and the
/// old one answers.
#[tokio::test]
async fn the_probe_of_an_unversioned_gluetun_finds_the_old_route_by_asking() -> TestResult {
	let mut state = GluetunState::example(KEY);
	state.version = "latest".to_owned();
	state.no_port_forward_route = Some(400);
	let rig = Rig::serving(state).await?;
	let gluetun = rig.gluetun(no_cache())?;

	let health = gluetun.probe(far()).await;

	assert_eq!(health.contract, ContractStatus::Drift(vec![route_drift()]));
	assert_eq!(rig.mock.requests_to("/v1/portforward").len(), 1);
	assert_eq!(rig.mock.requests_to("/v1/openvpn/portforwarded").len(), 1);
	assert_eq!(health.breaker.state, BreakerState::Closed);
	Ok(())
}

/// The one case the check cannot place: a 3.39 or 3.40 that does not say its version. Its 401
/// for the missing route is all the tentacle sees, and that reads as a refused key.
#[tokio::test]
async fn the_probe_of_an_unversioned_gluetun_that_refuses_the_route_stays_unknown() -> TestResult {
	let mut state = GluetunState::example(KEY);
	state.version = "latest".to_owned();
	state.no_port_forward_route = Some(401);
	let rig = Rig::serving(state).await?;
	let gluetun = rig.gluetun(no_cache())?;

	let health = gluetun.probe(far()).await;

	assert_eq!(health.contract, ContractStatus::Unknown);
	assert_eq!(health.version.as_deref(), Some("latest"));
	assert_eq!(
		health.last_error.map(|error| error.class),
		Some(ErrorClass::Auth)
	);
	assert!(health.breaker.refused_credential);
	assert_eq!(rig.mock.requests_to("/v1/openvpn/portforwarded"), []);
	Ok(())
}

#[tokio::test]
async fn the_probe_of_an_app_that_fails_shows_in_the_health() -> TestResult {
	let rig = Rig::start().await?;
	let gluetun = rig.gluetun(no_cache())?;
	rig.mock.inject("*", Fault::ServerError(500));

	let failing = gluetun.probe(far()).await;
	rig.mock.clear_faults();
	let working = gluetun.probe(far()).await;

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
	let gluetun = rig.gluetun(no_cache())?;
	let auth = Auth::ApiKey(Secret::new(KEY));
	let settings = Gluetun::settings(&rig.mock.url(), auth.clone())?;
	let mut outputs = vec![
		format!("{gluetun:?}"),
		format!("{settings:?}"),
		format!("{auth:?}"),
	];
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

	// A gluetun that sends the key where a record should be: the decoder quotes what it found
	rig.mock.clear_faults();
	rig.mock.state().public_ip = json!(KEY);

	for name in READS {
		if let Err(error) = rig.read(name, far()).await {
			echoes.push(format!("{error} {error:?}"));
		}
	}

	outputs.push(format!("{:?}", gluetun.health()));
	outputs.push(format!("{:?}", rig.connector.audit().snapshot()));
	assert_eq!(outputs.len(), 5 + 4 * READS.len());
	// The public address: the other reads hold nothing the state can bend into the key
	assert_eq!(echoes.len(), 1);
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
