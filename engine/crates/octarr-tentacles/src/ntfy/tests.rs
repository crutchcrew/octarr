//! The ntfy tentacle against the mock ntfy.
//!
//! Like the HTTP layer's tests, only the tests about time run on the paused clock.

use std::collections::BTreeMap;
use std::future::Future;
use std::time::Duration;

use octarr_mocks::Fault;
use octarr_mocks::flaresolverr as flaresolverr_mock;
use octarr_mocks::ntfy::{self as mock, Echo, MockNtfy, NtfyState};
use serde_json::{Value, json};

use super::*;
use crate::breaker::BreakerState;
use crate::contract::ContractStatus;
use crate::http::{Class, ErrorClass};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The access token of every mock. The redaction test searches for it.
const TOKEN: &str = "tk_zq7tokenmarker4d81c0e6";

/// What the marked message holds, one text per part. The privacy tests search for each.
const MARKERS: [&str; 9] = [
	"zq7-topic-marker",
	"Zq7 Title Marker",
	"Zq7 body marker",
	"zq7tagmarker",
	"https://zq7-click-marker.example/",
	"Zq7 label marker",
	"https://zq7-action-marker.example/",
	"zq7-header-marker",
	"zq7 action body marker",
];

fn far() -> Instant {
	Instant::now() + Duration::from_secs(30)
}

/// Runs `call` to its end on the paused clock, and lets no time pass before `arrived` says that
/// its request reached the mock. The paused clock jumps to the next timer whenever the runtime
/// is idle, which can be before a socket event arrives: the deadline would then fire on a
/// message that never left. Yielding keeps the runtime busy until the message is there.
async fn once_arrived<T>(call: impl Future<Output = T>, arrived: impl Fn() -> bool) -> T {
	tokio::pin!(call);

	while !arrived() {
		tokio::select! {
			biased;
			ended = &mut call => return ended,
			() = tokio::task::yield_now() => {}
		}
	}

	call.await
}

fn topic() -> Result<Topic, Error> {
	Topic::new("octarr-example")
}

/// A topic and a message with one of [`MARKERS`] in every part that holds text.
fn marked() -> Result<(Topic, Message), Error> {
	let message = Message {
		title: Some(MARKERS[1].to_owned()),
		body: MARKERS[2].to_owned(),
		priority: Priority::High,
		tags: vec![MARKERS[3].to_owned()],
		click: Some(MARKERS[4].to_owned()),
		actions: vec![
			Action::view(MARKERS[5], MARKERS[6]),
			Action::Http {
				label: MARKERS[5].to_owned(),
				url: MARKERS[6].to_owned(),
				method: Method::POST,
				headers: BTreeMap::from([("authorization".to_owned(), MARKERS[7].to_owned())]),
				body: Some(MARKERS[8].to_owned()),
				clear: false,
			},
		],
		sequence_id: None,
	};

	Ok((Topic::new(MARKERS[0])?, message))
}

/// Whether `output` holds none of [`MARKERS`] and not the token.
fn holds_nothing_private(output: &str) -> bool {
	!output.contains(TOKEN) && MARKERS.iter().all(|marker| !output.contains(marker))
}

struct Rig {
	mock: MockNtfy,
	connector: Connector,
}

impl Rig {
	async fn start() -> Result<Self, Box<dyn std::error::Error>> {
		Self::serving(NtfyState::example(TOKEN)).await
	}

	async fn serving(state: NtfyState) -> Result<Self, Box<dyn std::error::Error>> {
		Ok(Self {
			mock: mock::start(state).await?,
			connector: Connector::new()?,
		})
	}

	fn ntfy(&self) -> Result<Ntfy, Error> {
		self.ntfy_with(Auth::Token(Secret::new(TOKEN)))
	}

	fn ntfy_with(&self, auth: Auth) -> Result<Ntfy, Error> {
		let settings = Ntfy::settings(&self.mock.url(), auth)?;

		Ok(Ntfy::new(
			&self.connector,
			"main",
			settings,
			Options::default(),
		))
	}

	/// Publishes a plain message on a tentacle of its own, so one failure cannot open the
	/// breaker for the next.
	async fn publish(&self, deadline: Instant) -> Result<Published, Error> {
		self.ntfy()?
			.publish(&topic()?, &Message::new("Example Pilot is ready"), deadline)
			.await
	}

	/// A tentacle that takes its address for ntfy's without asking, for a test on the paused
	/// clock. That clock can jump to a deadline before a socket event arrives, and the health
	/// check before the message would be one more exchange that can lose that race. The proof
	/// has tests of its own.
	fn proved(&self) -> Result<Ntfy, Error> {
		let ntfy = self.ntfy()?;
		ntfy.base.client().set_channel_proved(true);

		Ok(ntfy)
	}

	/// Probes on a tentacle of its own and returns the class of the failure the health shows.
	async fn probe(&self, deadline: Instant) -> Result<Option<ErrorClass>, Error> {
		let health = self.ntfy()?.probe(deadline).await;

		Ok(health.last_error.map(|error| error.class))
	}

	/// The JSON of every published message the mock got, oldest first.
	fn forms(&self) -> Result<Vec<Value>, serde_json::Error> {
		self.mock
			.requests_to("/")
			.iter()
			.map(|request| serde_json::from_slice(&request.body))
			.collect()
	}
}

#[tokio::test]
async fn publishes_a_message_with_all_it_can_hold() -> TestResult {
	let rig = Rig::start().await?;
	let ntfy = rig.ntfy()?;
	let message = Message {
		title: Some("Example Show".to_owned()),
		body: "Example Pilot is ready to watch".to_owned(),
		priority: Priority::High,
		tags: vec!["tv".to_owned(), "white_check_mark".to_owned()],
		click: Some("https://octarr.example/shows/1".to_owned()),
		actions: vec![
			Action::view("Open", "https://octarr.example/shows/1"),
			Action::Http {
				label: "Search again".to_owned(),
				url: "https://octarr.example/api/search/1".to_owned(),
				method: Method::PUT,
				headers: BTreeMap::from([("x-example".to_owned(), "value".to_owned())]),
				body: Some("{\"episode\":101}".to_owned()),
				clear: true,
			},
			Action::post("Dismiss", "https://octarr.example/api/dismiss/1"),
		],
		sequence_id: Some(SequenceId::new("download-1")?),
	};

	let published = ntfy.publish(&topic()?, &message, far()).await?;

	// The health check that went first is not among them
	let requests = rig.mock.requests_to("/");
	let stored = rig.mock.state().messages.clone();
	assert_eq!(requests.len(), 1);
	assert_eq!(
		(requests[0].method.as_str(), requests[0].path.as_str()),
		("POST", "/")
	);
	assert_eq!(requests[0].query, "");
	assert!(requests[0].authorized);
	assert_eq!(
		rig.forms()?,
		[json!({
			"topic": "octarr-example",
			"title": "Example Show",
			"message": "Example Pilot is ready to watch",
			"priority": 4,
			"tags": ["tv", "white_check_mark"],
			"click": "https://octarr.example/shows/1",
			"actions": [
				{
					"action": "view",
					"label": "Open",
					"url": "https://octarr.example/shows/1",
					"clear": false,
				},
				{
					"action": "http",
					"label": "Search again",
					"url": "https://octarr.example/api/search/1",
					"method": "PUT",
					"headers": { "x-example": "value" },
					"body": "{\"episode\":101}",
					"clear": true,
				},
				{
					"action": "http",
					"label": "Dismiss",
					"url": "https://octarr.example/api/dismiss/1",
					"method": "POST",
					"clear": false,
				},
			],
			"sequence_id": "download-1",
		})]
	);
	assert_eq!(stored.len(), 1);
	assert_eq!(stored[0]["topic"], "octarr-example");
	assert_eq!(stored[0]["title"], "Example Show");
	assert_eq!(stored[0]["priority"], 4);
	assert_eq!(published.id, "msg000000001");
	assert_eq!(published.sequence.as_deref(), Some("download-1"));
	assert_eq!(
		published.time.map(crate::time::Timestamp::as_second),
		Some(1_893_456_000)
	);
	assert_eq!(
		published.expires.map(crate::time::Timestamp::as_second),
		Some(1_893_456_000 + 12 * 60 * 60)
	);
	Ok(())
}

#[tokio::test]
async fn a_bare_message_sends_the_topic_and_the_text_alone() -> TestResult {
	let rig = Rig::start().await?;
	let ntfy = rig.ntfy()?;
	let empty_parts = Message {
		title: Some(String::new()),
		click: Some(String::new()),
		..Message::new("Example Pilot is ready")
	};

	let bare = ntfy
		.publish(&topic()?, &Message::new("Example Pilot is ready"), far())
		.await?;
	let same = ntfy.publish(&topic()?, &empty_parts, far()).await?;

	let form = json!({ "topic": "octarr-example", "message": "Example Pilot is ready" });
	assert_eq!(rig.forms()?, [form.clone(), form]);
	assert_eq!(bare.id, "msg000000001");
	// ntfy leaves the sequence id out when it is the message's own id
	assert_eq!(bare.sequence, None);
	assert_eq!(bare.sequence_id()?.as_str(), "msg000000001");
	assert_eq!(same.id, "msg000000002");
	Ok(())
}

#[tokio::test]
async fn a_priority_is_sent_as_its_level_and_the_default_not_at_all() -> TestResult {
	let rig = Rig::start().await?;
	let ntfy = rig.ntfy()?;
	let priorities = [
		Priority::Min,
		Priority::Low,
		Priority::Default,
		Priority::High,
		Priority::Max,
	];

	for priority in priorities {
		let message = Message {
			priority,
			..Message::new("Example Pilot is ready")
		};

		ntfy.publish(&topic()?, &message, far()).await?;
	}

	assert_eq!(
		rig.forms()?
			.iter()
			.map(|form| form["priority"].as_u64())
			.collect::<Vec<_>>(),
		[Some(1), Some(2), None, Some(4), Some(5)]
	);
	assert_eq!(priorities.map(Priority::level), [1, 2, 3, 4, 5]);
	assert!(Priority::Min < Priority::Default && Priority::Default < Priority::Max);
	Ok(())
}

#[tokio::test]
async fn a_message_with_the_sequence_id_of_an_earlier_one_replaces_it() -> TestResult {
	let rig = Rig::start().await?;
	let ntfy = rig.ntfy()?;

	let first = ntfy
		.publish(
			&topic()?,
			&Message::new("Example Pilot: 40% downloaded"),
			far(),
		)
		.await?;
	let update = Message {
		sequence_id: Some(first.sequence_id()?),
		..Message::new("Example Pilot: 80% downloaded")
	};
	let second = ntfy.publish(&topic()?, &update, far()).await?;
	let last = Message {
		sequence_id: Some(second.sequence_id()?),
		..Message::new("Example Pilot is ready")
	};
	let third = ntfy.publish(&topic()?, &last, far()).await?;

	let stored = rig.mock.state().messages.clone();
	assert_eq!(first.sequence, None);
	assert_ne!(second.id, first.id);
	// The update is a message of its own that names the first one
	assert_eq!(second.sequence.as_deref(), Some(first.id.as_str()));
	assert_eq!(third.sequence.as_deref(), Some(first.id.as_str()));
	assert_eq!(third.sequence_id()?, first.sequence_id()?);
	assert_eq!(stored.len(), 3);
	assert_eq!(stored[1]["sequence_id"], first.id.as_str());
	assert_eq!(stored[2]["sequence_id"], first.id.as_str());
	Ok(())
}

#[tokio::test]
async fn refuses_what_ntfy_would_refuse_before_it_is_sent() -> TestResult {
	let rig = Rig::start().await?;
	let ntfy = rig.ntfy()?;
	let long = "a".repeat(65);
	let four = Message {
		actions: vec![Action::view("Open", "https://octarr.example/"); 4],
		..Message::new("Example Pilot is ready")
	};
	let no_label = Message {
		actions: vec![Action::view("", "https://octarr.example/")],
		..Message::new("Example Pilot is ready")
	};
	let no_url = Message {
		actions: vec![Action::post("Open", "")],
		..Message::new("Example Pilot is ready")
	};
	let body_with_get = Message {
		actions: vec![Action::Http {
			label: "Open".to_owned(),
			url: "https://octarr.example/".to_owned(),
			method: Method::GET,
			headers: BTreeMap::new(),
			body: Some("text".to_owned()),
			clear: false,
		}],
		..Message::new("Example Pilot is ready")
	};
	let mut refused = Vec::new();

	for message in [four, no_label, no_url, body_with_get] {
		refused.push(ntfy.publish(&topic()?, &message, far()).await.err());
	}

	assert!(
		refused
			.iter()
			.all(|error| matches!(error, Some(Error::Invalid(_)))),
		"{refused:?}"
	);
	for name in ["", "two words", "a/b", "émission", long.as_str()] {
		assert!(matches!(Topic::new(name), Err(Error::Invalid(_))), "{name}");
		assert!(
			matches!(SequenceId::new(name), Err(Error::Invalid(_))),
			"{name}"
		);
	}
	for name in ["a", "A-b_9", &long[..64]] {
		assert!(Topic::new(name).is_ok(), "{name}");
		assert_eq!(SequenceId::new(name)?.as_str(), name);
	}
	assert_eq!(rig.mock.requests(), []);
	assert_eq!(rig.connector.audit().snapshot().rows, []);
	Ok(())
}

#[tokio::test]
async fn a_published_message_is_a_notification_and_not_a_write() -> TestResult {
	let rig = Rig::start().await?;
	let ntfy = rig.ntfy()?;

	ntfy.publish(&topic()?, &Message::new("Example Pilot is ready"), far())
		.await?;

	let audit = rig.connector.audit().snapshot();
	assert_eq!(audit.writes_sent(), 0);
	assert_eq!(audit.notifications_sent(), 1);
	// The health check that proves the address is ntfy's, then the message
	assert_eq!(audit.requests_sent(), 2);
	assert_eq!(
		audit
			.rows
			.iter()
			.map(|row| (row.class, row.method.as_str(), row.requests))
			.collect::<Vec<_>>(),
		[(Class::Read, "GET", 1), (Class::Notify, "POST", 1)]
	);
	// The mock classes a published message as the audit does
	assert_eq!(rig.mock.writes(), []);
	assert_eq!(rig.mock.notifications().len(), 1);
	Ok(())
}

#[tokio::test]
async fn sends_the_token_a_user_and_a_password_or_nothing() -> TestResult {
	// The base64 of `octarr:ex4mple-pass:w0rd`, from the `base64` command
	let basic = "Basic b2N0YXJyOmV4NG1wbGUtcGFzczp3MHJk";
	let with_token = Rig::start().await?;
	let with_password = Rig::serving(NtfyState::new(basic)).await?;
	let open = Rig::serving(NtfyState::new("")).await?;
	let password = |text: &str| Auth::Basic {
		user: "octarr".to_owned(),
		password: Secret::new(text),
	};
	let message = Message::new("Example Pilot is ready");

	let token = with_token.ntfy()?.publish(&topic()?, &message, far()).await;
	let no_token = with_token
		.ntfy_with(Auth::None)?
		.publish(&topic()?, &message, far())
		.await;
	let right = with_password
		.ntfy_with(password("ex4mple-pass:w0rd"))?
		.publish(&topic()?, &message, far())
		.await;
	let wrong = with_password
		.ntfy_with(password("not-the-password"))?
		.publish(&topic()?, &message, far())
		.await;
	let nothing = open
		.ntfy_with(Auth::None)?
		.publish(&topic()?, &message, far())
		.await;
	let colon = Ntfy::settings(
		&open.mock.url(),
		Auth::Basic {
			user: "oct:arr".to_owned(),
			password: Secret::new("ex4mple-pass:w0rd"),
		},
	);
	let settings = Ntfy::settings(&open.mock.url(), password("ex4mple-pass:w0rd"))?;

	assert!(token.is_ok(), "{token:?}");
	assert_eq!(no_token, Err(Error::Auth { code: 401 }));
	assert!(right.is_ok(), "{right:?}");
	assert_eq!(wrong, Err(Error::Auth { code: 401 }));
	assert!(nothing.is_ok(), "{nothing:?}");
	assert!(matches!(colon, Err(Error::Invalid(_))));
	assert_eq!(with_token.mock.state().messages.len(), 1);
	assert_eq!(with_password.mock.state().messages.len(), 1);
	assert_eq!(open.mock.state().messages.len(), 1);
	// Neither the password nor the header made of it shows
	let shown = format!("{settings:?}");
	assert!(!shown.contains("ex4mple-pass"), "{shown}");
	assert!(!shown.contains("b2N0YXJy"), "{shown}");
	Ok(())
}

#[test]
fn reads_the_number_of_an_error_and_nothing_else() {
	let numbers = [
		error_number(r#"{"code":40009,"http":400,"error":"invalid request: topic invalid"}"#),
		error_number("  {\"code\":40101,\"http\":401}"),
		error_number(r#"{"code":"40009"}"#),
		error_number(r#"{"http":400,"code":40009}"#),
		error_number("<html><body>502 Bad Gateway</body></html>"),
		error_number(r#"{"code":99999999999999999999}"#),
		error_number(""),
	];

	assert_eq!(
		numbers,
		[Some(40009), Some(40101), None, None, None, None, None]
	);
}

#[tokio::test]
async fn a_refused_token_is_auth_and_is_not_sent_again() -> TestResult {
	let rig = Rig::start().await?;
	let ntfy = rig.ntfy_with(Auth::Token(Secret::new("tk_not_the_token")))?;
	let message = Message::new("Example Pilot is ready");

	let first = ntfy.publish(&topic()?, &message, far()).await;
	let second = ntfy.publish(&topic()?, &message, far()).await;

	assert_eq!(first, Err(Error::Auth { code: 401 }));
	assert!(matches!(second, Err(Error::BreakerOpen { .. })));
	assert_eq!(rig.mock.requests().len(), 1);
	assert_eq!(rig.mock.state().messages, Vec::<Value>::new());
	assert_eq!(ntfy.health().breaker.state, BreakerState::Open);
	assert!(ntfy.health().breaker.refused_credential);
	Ok(())
}

/// The probe finds a refused token before a message is due, and no message leaves after it.
#[tokio::test]
async fn the_probe_finds_a_refused_token_before_a_message_does() -> TestResult {
	let rig = Rig::start().await?;
	let ntfy = rig.ntfy_with(Auth::Token(Secret::new("tk_not_the_token")))?;

	let health = ntfy.probe(far()).await;
	let published = ntfy
		.publish(&topic()?, &Message::new("Example Pilot is ready"), far())
		.await;

	assert_eq!(
		health.last_error.map(|error| error.class),
		Some(ErrorClass::Auth)
	);
	assert_eq!(health.breaker.state, BreakerState::Open);
	assert!(health.breaker.refused_credential);
	assert!(matches!(published, Err(Error::BreakerOpen { .. })));
	assert_eq!(rig.mock.requests_to("/"), []);
	Ok(())
}

#[tokio::test]
async fn the_probe_asks_whether_ntfy_is_healthy_and_leaves_the_contract_unknown() -> TestResult {
	let rig = Rig::start().await?;
	let ntfy = rig.ntfy()?;
	let before = ntfy.health();

	let healthy = ntfy.probe(far()).await;
	rig.mock.state().healthy = false;
	let unhealthy = ntfy.probe(far()).await;
	rig.mock.state().healthy = true;
	let again = ntfy.probe(far()).await;

	let requests = rig.mock.requests();
	let audit = rig.connector.audit().snapshot();
	assert!(!before.reachable);
	assert_eq!(healthy.id.to_string(), "ntfy/main");
	assert!(healthy.reachable);
	assert!(healthy.last_success.is_some());
	assert_eq!(healthy.last_error, None);
	// ntfy tells its version only to an admin, so there is no contract to check
	assert_eq!(healthy.version, None);
	assert_eq!(healthy.contract, ContractStatus::Unknown);
	assert!(unhealthy.reachable);
	assert_eq!(
		unhealthy.last_error.map(|error| error.class),
		Some(ErrorClass::Status)
	);
	assert_eq!(unhealthy.breaker.consecutive_failures, 1);
	assert_eq!(again.breaker.consecutive_failures, 0);
	assert_eq!(again.contract, ContractStatus::Unknown);
	assert_eq!(requests.len(), 3);
	assert!(requests.iter().all(|request| {
		request.method == "GET" && request.path == "/v1/health" && request.authorized
	}));
	assert_eq!(rig.mock.writes(), []);
	assert_eq!(audit.writes_sent(), 0);
	assert_eq!(audit.notifications_sent(), 0);
	assert!(audit.rows.iter().all(|row| row.class == Class::Read));
	Ok(())
}

/// FlareSolverr has no `/v1/health`, so an ntfy tentacle pointed at one shows the 404.
#[tokio::test]
async fn the_probe_of_another_app_at_the_address_shows_in_the_health() -> TestResult {
	let other = flaresolverr_mock::start(flaresolverr_mock::FlareSolverrState::example()).await?;
	let connector = Connector::new()?;
	let settings = Ntfy::settings(&other.url(), Auth::None)?;
	let ntfy = Ntfy::new(&connector, "main", settings, Options::default());

	let health = ntfy.probe(far()).await;

	assert_eq!(health.contract, ContractStatus::Unknown);
	assert!(health.reachable);
	assert_eq!(
		health.last_error.map(|error| error.class),
		Some(ErrorClass::Status)
	);
	assert_eq!(other.writes(), []);
	Ok(())
}

/// A message needs no permit, so the kind of the tentacle cannot be all that lets one out: an
/// address that is another app's would get a `POST`. Nothing is sent to an address that has
/// not answered the health check as ntfy does.
#[tokio::test]
async fn an_address_that_is_not_ntfy_s_is_sent_no_message() -> TestResult {
	// Another app, and one that answers the health check with a success that is not ntfy's
	let other = flaresolverr_mock::start(flaresolverr_mock::FlareSolverrState::example()).await?;
	let odd = Rig::start().await?;
	odd.mock.inject("/v1/health", Fault::MalformedJson);
	let connector = Connector::new()?;
	let pointed_at = |url: &str| -> Result<Ntfy, Error> {
		let settings = Ntfy::settings(url, Auth::None)?;

		Ok(Ntfy::new(&connector, "main", settings, Options::default()))
	};
	let message = Message::new("Example Pilot is ready");

	let to_other = pointed_at(&other.url())?
		.publish(&topic()?, &message, far())
		.await;
	let to_odd = pointed_at(&odd.mock.url())?
		.publish(&topic()?, &message, far())
		.await;

	let methods = |requests: Vec<octarr_mocks::Recorded>| -> Vec<(String, String)> {
		requests
			.into_iter()
			.map(|request| (request.method, request.path))
			.collect()
	};
	let asked = [("GET".to_owned(), "/v1/health".to_owned())];
	let audit = connector.audit().snapshot();
	assert_eq!(
		to_other,
		Err(Error::Status {
			code: 404,
			body: String::new(),
		})
	);
	assert_eq!(
		to_odd,
		Err(Error::Decode(
			"the answer was not the one ntfy gives".to_owned()
		))
	);
	// The health check, and no `POST` after it
	assert_eq!(methods(other.requests()), asked);
	assert_eq!(methods(odd.mock.requests()), asked);
	assert_eq!(other.writes(), []);
	assert_eq!(odd.mock.notifications(), []);
	assert_eq!(odd.mock.state().messages, Vec::<Value>::new());
	assert_eq!(audit.notifications_sent(), 0);
	assert_eq!(audit.count(|row| row.class == Class::Notify), 0);
	Ok(())
}

/// The proof is kept while messages arrive, and thrown away by one that fails: another app may
/// answer at the address by then.
#[tokio::test]
async fn the_proof_is_kept_until_a_message_fails_and_is_asked_for_again() -> TestResult {
	let rig = Rig::start().await?;
	let ntfy = rig.ntfy()?;
	let message = Message::new("Example Pilot is ready");
	let proofs = || rig.mock.requests_to("/v1/health").len();

	ntfy.publish(&topic()?, &message, far()).await?;
	ntfy.publish(&topic()?, &message, far()).await?;
	let kept = proofs();
	rig.mock.inject_times("/", Fault::ServerError(502), 1);
	let failed = ntfy.publish(&topic()?, &message, far()).await;
	let after_failure = proofs();
	ntfy.publish(&topic()?, &message, far()).await?;
	let asked_again = proofs();
	ntfy.publish(&topic()?, &message, far()).await?;

	assert!(failed.is_err(), "{failed:?}");
	assert_eq!((kept, after_failure, asked_again, proofs()), (1, 1, 2, 2));
	assert_eq!(rig.mock.state().messages.len(), 4);
	Ok(())
}

#[tokio::test]
async fn an_injected_401_is_auth() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("/", Fault::Unauthorized);
	let published = rig.publish(far()).await;
	rig.mock.inject("/v1/health", Fault::Unauthorized);
	let probed = rig.probe(far()).await?;

	assert_eq!(published, Err(Error::Auth { code: 401 }));
	assert_eq!(probed, Some(ErrorClass::Auth));
	assert_eq!(rig.mock.state().messages, Vec::<Value>::new());
	Ok(())
}

#[tokio::test]
async fn an_injected_5xx_is_status_with_nothing_of_the_answer() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("/", Fault::ServerError(503));
	let published = rig.publish(far()).await;
	rig.mock.inject("/v1/health", Fault::ServerError(503));
	let probed = rig.probe(far()).await?;

	assert_eq!(
		published,
		Err(Error::Status {
			code: 503,
			body: String::new(),
		})
	);
	assert_eq!(probed, Some(ErrorClass::Status));
	Ok(())
}

#[tokio::test]
async fn an_injected_reset_is_reset() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("/", Fault::Reset);
	let published = rig.publish(far()).await;
	rig.mock.inject("/v1/health", Fault::Reset);
	let probed = rig.probe(far()).await?;

	assert_eq!(
		published.err().map(|error| error.class()),
		Some(ErrorClass::Reset)
	);
	assert_eq!(probed, Some(ErrorClass::Reset));
	// One request each: a message whose connection broke is not sent again
	assert_eq!(rig.mock.requests_to("/").len(), 1);
	assert_eq!(rig.mock.requests_to("/v1/health").len(), 2);
	Ok(())
}

#[tokio::test]
async fn injected_malformed_json_is_decode_with_nothing_of_the_answer() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("/", Fault::MalformedJson);
	let published = rig.publish(far()).await;
	rig.mock.inject("/v1/health", Fault::MalformedJson);
	let probed = rig.probe(far()).await?;

	assert_eq!(
		published,
		Err(Error::Decode(
			"the answer was not the one ntfy gives".to_owned()
		))
	);
	assert_eq!(rig.mock.requests_to("/").len(), 1);
	// A success that does not say `healthy` is not ntfy's answer
	assert_eq!(probed, Some(ErrorClass::Decode));
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_injected_timeout_is_timeout_at_the_deadline_and_the_message_is_sent_once() -> TestResult
{
	let rig = Rig::start().await?;
	let ntfy = rig.proved()?;
	rig.mock.inject("/", Fault::Timeout);
	let (topic, message) = marked()?;
	let started = Instant::now();

	let published = once_arrived(
		ntfy.publish(&topic, &message, Instant::now() + Duration::from_secs(5)),
		|| !rig.mock.requests_to("/").is_empty(),
	)
	.await;
	rig.mock.inject("/v1/health", Fault::Timeout);
	let probed = rig.probe(Instant::now() + Duration::from_secs(5)).await?;

	let error = published.err().ok_or("the message was published")?;
	assert_eq!(error.class(), ErrorClass::Timeout);
	assert!(holds_nothing_private(&format!("{error} {error:?}")));
	assert_eq!(probed, Some(ErrorClass::Timeout));
	assert_eq!(started.elapsed(), Duration::from_secs(10));
	assert_eq!(rig.mock.requests_to("/").len(), 1);
	Ok(())
}

/// The answer that comes too slowly is the answer to a message ntfy took. So a publish that
/// timed out may have arrived, which is why the tentacle leaves sending it again to its caller.
#[tokio::test(start_paused = true)]
async fn an_injected_slow_body_is_cut_off_at_the_deadline() -> TestResult {
	let rig = Rig::start().await?;
	let ntfy = rig.proved()?;
	rig.mock
		.inject("/", Fault::SlowBody(Duration::from_secs(60)));

	let message = Message::new("Example Pilot is ready");
	let published = once_arrived(
		ntfy.publish(&topic()?, &message, Instant::now() + Duration::from_secs(5)),
		|| !rig.mock.state().messages.is_empty(),
	)
	.await;

	assert_eq!(
		published.err().map(|error| error.class()),
		Some(ErrorClass::Timeout)
	);
	assert_eq!(rig.mock.state().messages.len(), 1);
	assert_eq!(rig.mock.requests_to("/").len(), 1);
	Ok(())
}

#[tokio::test]
async fn an_injected_slow_body_that_arrives_in_time_is_read_whole() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::SlowBody(Duration::ZERO));

	let published = rig.publish(far()).await?;
	let probed = rig.probe(far()).await?;

	assert_eq!(published.id, "msg000000001");
	assert_eq!(probed, None);
	Ok(())
}

/// Nothing this tentacle reads is an enum, so the fault changes nothing.
#[tokio::test]
async fn an_injected_unknown_enum_value_changes_nothing() -> TestResult {
	let rig = Rig::start().await?;
	rig.mock.inject("*", Fault::UnknownEnum);

	let published = rig.publish(far()).await?;
	let probed = rig.probe(far()).await?;

	assert_eq!(published.id, "msg000000001");
	assert_eq!(published.sequence, None);
	assert_eq!(probed, None);
	Ok(())
}

/// A server, or a proxy in front of one, can repeat a request in what it answers. Whatever
/// comes back, the error says the status and ntfy's number, and no more.
#[tokio::test]
async fn an_answer_that_repeats_the_message_leaves_none_of_it_in_the_error() -> TestResult {
	let rig = Rig::start().await?;
	let (topic, message) = marked()?;

	rig.mock.state().echo = Echo::InRefusal;
	let refused = rig.ntfy()?.publish(&topic, &message, far()).await;
	rig.mock.state().echo = Echo::InAnswer;
	let answered = rig.ntfy()?.publish(&topic, &message, far()).await;

	// The mock had every marker to repeat: the request held them all
	let sent = rig.mock.requests_to("/")[0].body_text();
	assert!(MARKERS.iter().all(|marker| sent.contains(marker)), "{sent}");
	assert_eq!(
		refused,
		Err(Error::Status {
			code: 400,
			body: "ntfy error 40024".to_owned(),
		})
	);
	assert_eq!(
		answered,
		Err(Error::Decode(
			"the answer was not the one ntfy gives".to_owned()
		))
	);
	Ok(())
}

#[tokio::test]
async fn no_error_debug_output_or_audit_row_holds_a_message_or_the_token() -> TestResult {
	let rig = Rig::start().await?;
	let ntfy = rig.ntfy()?;
	let settings = Ntfy::settings(&rig.mock.url(), Auth::Token(Secret::new(TOKEN)))?;
	let (topic, message) = marked()?;
	let mut outputs = vec![
		format!("{ntfy:?}"),
		format!("{settings:?}"),
		format!("{topic:?}"),
		format!("{message:?}"),
		format!("{:?}", message.actions),
	];
	let mut failures = 0;

	for fault in [
		Fault::Unauthorized,
		Fault::ServerError(502),
		Fault::Reset,
		Fault::MalformedJson,
	] {
		rig.mock.clear_faults();
		// On the message's own route, so that the message leaves and meets the fault
		rig.mock.inject("/", fault);

		if let Err(error) = rig.ntfy()?.publish(&topic, &message, far()).await {
			outputs.push(format!("{error} {error:?}"));
			failures += 1;
		}
	}

	rig.mock.clear_faults();
	for echo in [Echo::InRefusal, Echo::InAnswer] {
		rig.mock.state().echo = echo;

		if let Err(error) = rig.ntfy()?.publish(&topic, &message, far()).await {
			outputs.push(format!("{error} {error:?}"));
			failures += 1;
		}
	}

	// One that arrives, so the health and the audit have seen a message go out too
	rig.mock.state().echo = Echo::Nothing;
	let published = ntfy.publish(&topic, &message, far()).await?;
	outputs.push(format!("{published:?}"));
	outputs.push(format!("{:?}", ntfy.probe(far()).await));
	outputs.push(format!("{:?}", rig.connector.audit().snapshot()));

	assert_eq!(failures, 6);
	assert_eq!(rig.mock.state().messages.len(), 1);
	assert!(
		outputs.iter().all(|output| holds_nothing_private(output)),
		"{outputs:?}"
	);
	// What the outputs do say: the shape of a message, without its text
	assert!(outputs[2].contains("[redacted]"));
	assert!(outputs[3].contains("priority: High") && outputs[3].contains("tags: 1"));
	assert_eq!(outputs[4], "[View([redacted]), Http([redacted])]");
	Ok(())
}
