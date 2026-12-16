//! The notifier against the mock ntfy, over HTTP, as the engine runs it.

use std::time::Duration;

use bytes::Bytes;
use http::header::{AUTHORIZATION, CONTENT_TYPE};
use http_body_util::Full;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use octarr_mocks::Fault;
use octarr_mocks::ntfy::{self, MockNtfy, NtfyState};
use serde_json::{Value, json};

use super::*;

const TOKEN: &str = "tk_mocktokenforthenotifiertests";

const TOPIC: &str = "octarr";

/// A transport that publishes to the mock in ntfy's JSON form, as the ntfy tentacle does.
#[derive(Debug)]
struct Http {
	client: Client<HttpConnector, Full<Bytes>>,
	url: String,
}

impl Http {
	fn to(mock: &MockNtfy) -> Self {
		Self {
			client: Client::builder(TokioExecutor::new()).build_http(),
			url: format!("{}/", mock.url()),
		}
	}
}

/// `notification` in ntfy's JSON publishing form.
fn wire(notification: &Notification) -> Value {
	let actions: Vec<Value> = notification
		.buttons()
		.iter()
		.map(|button| match button.kind() {
			ButtonKind::View => json!({
				"action": "view",
				"label": button.label(),
				"url": button.url(),
				"clear": false,
			}),
			ButtonKind::Tap => json!({
				"action": "http",
				"label": button.label(),
				"url": button.url(),
				"method": "POST",
				"clear": true,
			}),
		})
		.collect();

	json!({
		"topic": TOPIC,
		"title": notification.title(),
		"message": notification.body(),
		"priority": notification.priority().level(),
		"tags": notification.tags(),
		"click": notification.click(),
		"sequence_id": notification.sequence_id(),
		"actions": actions,
	})
}

impl NotifyTransport for Http {
	fn send<'a>(
		&'a self,
		notification: &'a Notification,
	) -> BoxFuture<'a, Result<(), TransportError>> {
		Box::pin(async move {
			let body =
				serde_json::to_vec(&wire(notification)).map_err(|_| TransportError::Permanent)?;
			let request = http::Request::post(&self.url)
				.header(AUTHORIZATION, format!("Bearer {TOKEN}"))
				.header(CONTENT_TYPE, "application/json")
				.body(Full::new(Bytes::from(body)))
				.map_err(|_| TransportError::Permanent)?;
			let response = self
				.client
				.request(request)
				.await
				.map_err(|_| TransportError::Retryable)?;
			let status = response.status();

			if status.is_success() {
				Ok(())
			} else if status.is_server_error() || status.as_u16() == 429 {
				Err(TransportError::Retryable)
			} else {
				Err(TransportError::Permanent)
			}
		})
	}
}

async fn mock() -> std::io::Result<MockNtfy> {
	ntfy::start(NtfyState::example(TOKEN)).await
}

fn over_mock(
	mock: &MockNtfy,
	settings: Settings,
	secrets: &[&str],
) -> Result<Notifier<Http>, NotifyError> {
	Notifier::new(
		Http::to(mock),
		settings,
		key()?,
		Redactor::new(secrets.iter().copied()),
	)
}

fn messages(mock: &MockNtfy) -> Vec<Value> {
	mock.state().messages.clone()
}

#[tokio::test]
async fn delivers_an_outage_at_once() -> TestResult {
	let mock = mock().await?;
	let notifier = over_mock(&mock, settings()?, &[])?;
	let mut outage = event("vpn-down", Category::Outage, Signal::Opened)?;
	outage.body = "The VPN has not answered for 15 minutes.".to_owned();
	outage.page = Some("/healer/incidents/12".to_owned());

	let outcome = notifier.notify(&outage, NOW).await;
	let stored = messages(&mock);

	assert_eq!(outcome, Outcome::Sent);
	assert_eq!(stored.len(), 1);
	assert_eq!(stored[0]["title"], "Something about vpn-down");
	assert_eq!(
		stored[0]["message"],
		"The VPN has not answered for 15 minutes."
	);
	assert_eq!(stored[0]["priority"], 4);
	assert_eq!(stored[0]["tags"], json!(["warning"]));
	assert_eq!(
		stored[0]["click"],
		"https://octarr.example/healer/incidents/12"
	);
	assert_eq!(mock.notifications().len(), 1);
	assert!(
		mock.notifications()
			.iter()
			.all(|request| request.authorized)
	);
	assert_eq!(mock.writes().len(), 0);
	Ok(())
}

#[tokio::test]
async fn sends_one_message_per_incident_across_passes() -> TestResult {
	let mock = mock().await?;
	let notifier = over_mock(&mock, settings()?, &[])?;
	let outage = event("client-down", Category::Outage, Signal::Opened)?;
	let decision = asking(
		"grab-1",
		decision("d-1", ActionClass::A1, &[Effect::Changes, Effect::Keeps])?,
	)?;

	for pass in 0..6 {
		notifier.notify(&outage, NOW + pass * 300).await;
		notifier.notify(&decision, NOW + pass * 300 + 1).await;
	}

	assert_eq!(messages(&mock).len(), 2);
	Ok(())
}

#[tokio::test]
async fn puts_an_unknown_message_in_a_digest_within_a_day() -> TestResult {
	let mock = mock().await?;
	let notifier = over_mock(&mock, settings()?, &[])?;
	let unknown = event("unknown-msg-7", Category::UnknownMessage, Signal::Opened)?;
	let fixed = event("fixed-3", Category::Fixed, Signal::Opened)?;
	// Just after the digest hour, the longest wait there is
	let seen = NOW + HOUR + 1;

	let outcomes = [
		notifier.notify(&unknown, seen).await,
		notifier.notify(&fixed, seen + 60).await,
	];
	let before = messages(&mock).len();
	let due = notifier.digest_due().ok_or("a digest is due")?;
	let flushed = notifier.flush_digest(due).await;
	let stored = messages(&mock);

	assert_eq!(outcomes, [Outcome::QueuedForDigest; 2]);
	assert_eq!(before, 0);
	assert!(due - seen <= 24 * HOUR);
	assert_eq!(flushed, Some(Outcome::Sent));
	assert_eq!(stored.len(), 1);
	assert_eq!(stored[0]["title"], "Daily digest: 2 updates");
	assert_eq!(
		stored[0]["message"],
		concat!(
			"Fixed automatically\n• Something about fixed-3\n\n",
			"Unknown messages seen\n• Something about unknown-msg-7",
		)
	);
	assert_eq!(stored[0]["priority"], 2);
	assert!(stored[0].get("actions").is_none());
	Ok(())
}

#[tokio::test]
async fn reminds_of_a_decision_at_a_day_and_at_three_days() -> TestResult {
	let mock = mock().await?;
	let notifier = over_mock(&mock, settings()?, &[])?;
	let decision = decision("d-2", ActionClass::A2, &[Effect::Changes, Effect::Keeps])?;
	let opened = asking("import-2", decision.clone())?;
	let mut day = asking("import-2", decision.clone())?;
	day.signal = Signal::Reminder(Reminder::Day);
	let mut three_days = asking("import-2", decision)?;
	three_days.signal = Signal::Reminder(Reminder::ThreeDays);

	notifier.notify(&opened, NOW).await;

	for hour in 1..=96 {
		let at = NOW + hour * HOUR;
		notifier.notify(&opened, at).await;

		if hour >= 24 {
			notifier.notify(&day, at).await;
		}

		if hour >= 72 {
			notifier.notify(&three_days, at).await;
		}
	}

	let stored = messages(&mock);

	assert_eq!(stored.len(), 3);
	assert_eq!(
		stored[1]["title"],
		"Still open after a day: Something about import-2"
	);
	assert_eq!(
		stored[2]["title"],
		"Still open after three days: Something about import-2"
	);
	assert!(
		stored
			.iter()
			.all(|message| message["sequence_id"] == stored[0]["sequence_id"])
	);
	Ok(())
}

#[tokio::test]
async fn sends_no_button_that_acts_under_a_destructive_or_a3_decision() -> TestResult {
	let mock = mock().await?;
	let mut settings = settings()?;
	settings.flood_cap = 100;
	let notifier = over_mock(&mock, settings, &[])?;
	let cases = [
		(ActionClass::A3, [Effect::Changes, Effect::Keeps]),
		(ActionClass::A3, [Effect::Keeps, Effect::Keeps]),
		(ActionClass::A1, [Effect::Deletes, Effect::Keeps]),
		(ActionClass::A2, [Effect::Replaces, Effect::Keeps]),
		(ActionClass::A0, [Effect::Changes, Effect::Deletes]),
	];

	for (at, (class, effects)) in cases.iter().enumerate() {
		let decision = decision(&format!("d-{at}"), *class, effects)?;
		let outcome = notifier
			.notify(&asking(&format!("x-{at}"), decision)?, NOW)
			.await;

		assert_eq!(outcome, Outcome::Sent);
	}

	let safe = decision("d-safe", ActionClass::A1, &[Effect::Changes, Effect::Keeps])?;
	notifier.notify(&asking("x-safe", safe)?, NOW).await;
	let stored = messages(&mock);
	let (unsafe_ones, safe_one) = stored.split_at(cases.len());

	for message in unsafe_ones {
		let actions = message["actions"].as_array().ok_or("a page button")?;

		assert_eq!(actions.len(), 1);
		assert_eq!(actions[0]["action"], "view");
		assert!(
			actions[0]["url"]
				.as_str()
				.is_some_and(|url| url.starts_with("https://octarr.example/decisions/d-"))
		);
	}

	let actions = safe_one[0]["actions"].as_array().ok_or("buttons")?;
	let acting: Vec<&Value> = actions
		.iter()
		.filter(|action| action["action"] == "http")
		.collect();

	assert_eq!(acting.len(), 2);
	assert!(acting.iter().all(|action| {
		action["method"] == "POST"
			&& action.get("headers").is_none()
			&& action["url"]
				.as_str()
				.is_some_and(|url| url.starts_with("https://octarr.example/decisions/d-safe/tap/"))
	}));
	Ok(())
}

#[tokio::test]
async fn holds_a_storm_to_the_flood_cap() -> TestResult {
	let mock = mock().await?;
	let mut settings = settings()?;
	settings.flood_cap = 5;
	let notifier = over_mock(&mock, settings, &[])?;
	let mut outcomes = Vec::new();

	for at in 0..40 {
		let outage = event(&format!("indexer-{at}"), Category::Outage, Signal::Opened)?;
		outcomes.push(notifier.notify(&outage, NOW + at).await);
	}

	let digest = notifier.flush_digest(NOW + HOUR).await;
	let stored = messages(&mock);

	assert_eq!(
		outcomes
			.iter()
			.filter(|outcome| **outcome == Outcome::Sent)
			.count(),
		5
	);
	assert_eq!(
		outcomes
			.iter()
			.filter(|outcome| **outcome == Outcome::RateLimited)
			.count(),
		35
	);
	assert_eq!(digest, Some(Outcome::Sent));
	// Five messages of their own, and one digest that lists the rest
	assert_eq!(stored.len(), 6);
	assert_eq!(stored[5]["title"], "Daily digest: 35 updates");
	Ok(())
}

/// The sequence id of each publish the mock was sent, taken or not.
fn sequences(mock: &MockNtfy) -> Vec<String> {
	mock.notifications()
		.iter()
		.filter_map(|request| serde_json::from_slice::<Value>(&request.body).ok())
		.map(|body| body["sequence_id"].as_str().unwrap_or_default().to_owned())
		.collect()
}

#[tokio::test]
async fn a_digest_tried_again_is_the_same_message_to_ntfy() -> TestResult {
	let mock = mock().await?;
	let mut settings = settings()?;
	settings.retries = 0;
	let first = over_mock(&mock, settings.clone(), &[])?;
	let fixed = event("fixed-3", Category::Fixed, Signal::Opened)?;
	first.notify(&fixed, NOW).await;
	let due = first.digest_due().ok_or("a digest is due")?;
	// Refused, or taken with the answer lost on the way: either way it is sent again
	mock.inject_times("/", Fault::ServerError(400), 1);

	let refused = first.flush_digest(due).await;
	let again = first.flush_digest(due + 60).await;
	// The engine starts afresh and puts the same line in, queued when it was
	let restarted = over_mock(&mock, settings, &[])?;
	restarted.notify(&fixed, NOW).await;
	let after = restarted.flush_digest(due + 120).await;
	let next = event("fixed-4", Category::Fixed, Signal::Opened)?;
	first.notify(&next, due + 3600).await;
	let tomorrow = first.digest_due().ok_or("the next digest is due")?;
	first.flush_digest(tomorrow).await;
	let sent = sequences(&mock);

	assert_eq!(refused, Some(Outcome::Failed));
	assert_eq!((again, after), (Some(Outcome::Sent), Some(Outcome::Sent)));
	assert_eq!(sent.len(), 4);
	assert!(sent[..3].iter().all(|id| *id == sent[0]), "{sent:?}");
	assert_ne!(sent[3], sent[0]);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn tries_again_when_ntfy_fails_for_a_moment() -> TestResult {
	let mock = mock().await?;
	mock.inject_times("/", Fault::ServerError(503), 2);
	let mut settings = settings()?;
	settings.backoff = Duration::from_secs(1);
	let notifier = over_mock(&mock, settings, &[])?;

	let outcome = notifier
		.notify(&event("flaky", Category::SafeMode, Signal::Opened)?, NOW)
		.await;

	assert_eq!(outcome, Outcome::Sent);
	assert_eq!(mock.notifications().len(), 3);
	assert_eq!(messages(&mock).len(), 1);
	Ok(())
}

#[tokio::test]
async fn sends_no_configured_secret_passkey_or_credential_in_any_message() -> TestResult {
	let secrets = [
		"9f8e7d6c5b4a39281706f5e4d3c2b1a0",
		"hunter2-but-longer",
		"vpn+Private/Key=",
		TOKEN,
	];
	let passkey = "a1b2c3d4e5f60718293a4b5c6d7e8f90";
	let mock = mock().await?;
	let notifier = over_mock(&mock, settings()?, &secrets)?;
	let leaky = |key: &str, category: Category| -> Result<Event, NotifyError> {
		let mut event = event(key, category, Signal::Opened)?;
		event.title = format!("Sonarr refused key {} for {key}", secrets[0]);
		event.body = format!(
			"GET /api/v3/queue\nAuthorization: Bearer {}\nX-Api-Key: {}\npassword={}\n\
			 announce https://tracker.example/announce.php?passkey={passkey}&x=1 and \
			 https://tracker.example/{passkey}/announce\nwg key {}",
			secrets[3], secrets[0], secrets[1], secrets[2],
		);
		event.page = Some(format!("/healer/incidents/1?apikey={}", secrets[0]));
		Ok(event)
	};
	let mut decision_event = leaky("decide", Category::Decision)?;
	decision_event.decision = Some(Decision::new(
		"d-leak",
		ActionClass::A1,
		vec![
			Choice::new(
				"grab",
				&format!("Grab with {}", secrets[1]),
				Effect::Changes,
			)?,
			Choice::new("wait", "Wait", Effect::Keeps)?,
		],
	)?);

	let outcomes = [
		notifier
			.notify(&leaky("outage", Category::Outage)?, NOW)
			.await,
		notifier.notify(&decision_event, NOW).await,
		notifier
			.notify(&leaky("fixed", Category::Fixed)?, NOW)
			.await,
		notifier
			.notify(&leaky("unknown", Category::UnknownMessage)?, NOW)
			.await,
		notifier
			.notify(&leaky("escalate", Category::Escalation)?, NOW)
			.await,
	];
	let flushed = notifier.flush_digest(NOW + HOUR).await;
	let bodies: Vec<String> = mock
		.notifications()
		.iter()
		.map(|request| String::from_utf8_lossy(&request.body).into_owned())
		.collect();

	assert_eq!(
		outcomes,
		[
			Outcome::Sent,
			Outcome::Sent,
			Outcome::QueuedForDigest,
			Outcome::QueuedForDigest,
			Outcome::Sent,
		]
	);
	assert_eq!(flushed, Some(Outcome::Sent));
	assert_eq!(bodies.len(), 4);

	for body in &bodies {
		for secret in secrets.iter().chain([&passkey]) {
			assert!(!body.contains(secret), "a secret reached ntfy");
		}

		assert!(!body.contains("hunter2"));
		assert!(!body.contains("Bearer tk_"));
		assert!(body.contains(MASK));
	}

	Ok(())
}
