//! The outbox through the notifier to a mock ntfy: what arrives, what it hides, where its links
//! lead, and what waits for the digest, for an ntfy app or for a topic.

use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};

use octarr_core::actions::{
	self, Actor, CORE_SERVICE, DecisionDraft, Limits, Mode, Playbook, Proposal, Target,
};
use octarr_core::config::files::AppsConfig;
use octarr_core::db::{Database, DbOptions};
use octarr_core::events::Events;
use octarr_core::metrics::Registry;
use octarr_core::service::BoxFuture as CoreFuture;
use octarr_mocks::ntfy::{self as mock, MockNtfy, NtfyState};
use serde_json::Value;

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The ntfy app's access token, which no message may show.
const TOKEN: &str = "tk_outboxtokenforthenotifytests";

const TOPIC: &str = "octarr-outbox-tests";

const ORIGIN: &str = "https://octarr.example";

/// 02:00 UTC on the first day of 2030, in Unix seconds.
const NOW: i64 = 1_893_463_200;

const DAY: i64 = 24 * 60 * 60;

/// A directory of its own, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
	fn new() -> Result<Self, std::io::Error> {
		static NEXT: AtomicU32 = AtomicU32::new(0);

		let dir = std::env::temp_dir().join(format!(
			"octarr-notify-{}-{}",
			std::process::id(),
			NEXT.fetch_add(1, Ordering::Relaxed)
		));
		std::fs::create_dir_all(dir.join("config"))?;
		Ok(Self(dir))
	}
}

impl Drop for Scratch {
	fn drop(&mut self) {
		let _ = std::fs::remove_dir_all(&self.0);
	}
}

/// A playbook's handler that is never asked to run: every decision here waits for the owner.
struct Waits;

impl actions::Handler for Waits {
	fn pre_check<'a>(
		&'a self,
		_: &'a actions::Planned,
	) -> CoreFuture<'a, Result<actions::PreCheck, actions::HandlerError>> {
		Box::pin(async { Ok(actions::PreCheck::Proceed) })
	}

	fn execute<'a>(
		&'a self,
		_: &'a actions::Planned,
		_: &'a actions::WritePermit,
	) -> CoreFuture<'a, Result<(), actions::HandlerError>> {
		Box::pin(async { Err(actions::HandlerError::not_sent("never asked to run")) })
	}

	fn verify<'a>(
		&'a self,
		_: &'a actions::Planned,
	) -> CoreFuture<'a, Result<actions::Verified, actions::HandlerError>> {
		Box::pin(async { Ok(actions::Verified::Landed("read back".to_owned())) })
	}
}

/// A kernel whose clock the test moves, with a playbook of every class that asks, and the
/// registry of the apps it reads.
struct Rig {
	_scratch: Scratch,
	kernel: Kernel,
	apps: Arc<AppRegistry>,
	clock: Arc<AtomicI64>,
}

impl Rig {
	/// A kernel in assist mode: an A2 playbook's proposal waits for the owner, with one-tap
	/// links, and an A3 one without.
	async fn new(ntfy: Option<&MockNtfy>) -> Result<Self, Box<dyn std::error::Error>> {
		let scratch = Scratch::new()?;
		let db = Database::open(scratch.0.join("octarr.db"), DbOptions::default()).await?;
		db.migrate(&[]).await?;
		let clock = Arc::new(AtomicI64::new(NOW * 1000));
		let read = Arc::clone(&clock);
		let kernel = Kernel::with(
			db,
			Events::new(0),
			Limits::default(),
			Arc::new(move || read.load(Ordering::Acquire)),
		);
		kernel.register(
			CORE_SERVICE,
			"tidy",
			Playbook::new("Tidy", Class::A2, Waits),
		)?;
		kernel.register(CORE_SERVICE, "ask", Playbook::new("Ask", Class::A3, Waits))?;
		kernel.set_mode(Mode::Assist, &Actor::user("owner")).await?;
		let apps = Arc::new(AppRegistry::new(&Registry::new())?);

		if let Some(ntfy) = ntfy {
			let dir = scratch.0.join("config");
			std::fs::write(
				dir.join("apps.toml"),
				format!(
					"[[apps]]\nkind = \"ntfy\"\nname = \"phone\"\nurl = \"{}\"\nkey_env = \
					 \"NTFY_TOKEN\"\n",
					ntfy.url()
				),
			)?;
			let env = [("NTFY_TOKEN".to_owned(), TOKEN.to_owned())]
				.into_iter()
				.collect();
			let config = AppsConfig::load(Some(&dir), &env, &[])?;
			apps.apply(config, |_| {})
				.map_err(|problems| problems.join("; "))?;
		}

		Ok(Self {
			_scratch: scratch,
			kernel,
			apps,
			clock,
		})
	}

	/// The outbox of the rig's kernel, sent to `topic` with links under the test origin, the
	/// digest at 09:00 in a zone an hour east of UTC.
	fn outbox(&self, topic: Option<&str>) -> Result<Outbox, String> {
		let mut notify = Notify::default();
		notify.topic = topic.map(str::to_owned);
		notify.timezone = Some("CET-1".to_owned());

		Outbox::open(
			self.kernel.clone(),
			Arc::clone(&self.apps),
			&notify,
			Some(ORIGIN),
		)
	}

	async fn propose(&self, playbook: &str, description: &str) -> Result<String, ActionError> {
		let outcome = self
			.kernel
			.propose(
				CORE_SERVICE,
				Proposal::new(playbook, Target::new("download", "abc"), description),
				Actor::playbook(),
			)
			.await?;

		Ok(outcome.decision_id.unwrap_or_default())
	}

	fn advance(&self, seconds: i64) {
		self.clock.fetch_add(seconds * 1000, Ordering::AcqRel);
	}
}

async fn ntfy() -> std::io::Result<MockNtfy> {
	mock::start(NtfyState::example(TOKEN)).await
}

/// The messages the mock took, as ntfy stores them.
fn messages(ntfy: &MockNtfy) -> Vec<Value> {
	ntfy.state().messages.clone()
}

/// A message's buttons, as `(action, label, url)`.
fn buttons(message: &Value) -> Vec<(String, String, String)> {
	message["actions"]
		.as_array()
		.map_or_else(Vec::new, |actions| {
			actions
				.iter()
				.map(|action| {
					let text = |name: &str| action[name].as_str().unwrap_or_default().to_owned();

					(text("action"), text("label"), text("url"))
				})
				.collect()
		})
}

#[tokio::test]
async fn a_decision_in_the_outbox_reaches_ntfy_scrubbed_with_pages_that_answer_it() -> TestResult {
	let ntfy = ntfy().await?;
	let rig = Rig::new(Some(&ntfy)).await?;
	let outbox = rig.outbox(Some(TOPIC))?;
	let id = rig
		.propose("tidy", &format!("Tidy what {TOKEN} left in {TOPIC}"))
		.await?;

	let first = outbox.pass(NOW).await?;
	let again = outbox.pass(NOW + 60).await?;
	let sent = messages(&ntfy);
	let message = sent.first().cloned().unwrap_or_default();
	let buttons = buttons(&message);
	let pages: Vec<&str> = buttons
		.iter()
		.filter_map(|(_, _, url)| url.strip_prefix(&format!("{ORIGIN}/decisions/one-tap?token=")))
		.collect();
	let mut answers = Vec::new();
	for token in &pages {
		answers.push(rig.kernel.one_tap(token).await?);
	}

	assert_eq!(first.handed, 1);
	assert_eq!(first.waiting, 0);
	assert_eq!(again, Pass::default());
	assert_eq!(sent.len(), 1);
	assert_eq!(rig.kernel.unsent_notifications(10).await?.len(), 0);
	// Nothing the apps or the topic hold shows, wherever a phone could read it
	for text in [&message["title"], &message["message"]] {
		let text = text.as_str().unwrap_or_default();
		assert!(!text.contains(TOKEN) && !text.contains(TOPIC), "{text}");
	}
	assert!(
		buttons
			.iter()
			.all(|(_, label, url)| !label.contains(TOKEN) && !url.contains(TOKEN))
	);
	assert_eq!(
		message["click"].as_str(),
		Some("https://octarr.example/decisions")
	);
	// Each answer that destroys nothing opens the kernel's page for it, and nothing acts
	assert_eq!(
		buttons
			.iter()
			.map(|(action, label, _)| (action.as_str(), label.as_str()))
			.collect::<Vec<_>>(),
		[("view", "Open"), ("view", "Approve"), ("view", "Deny")]
	);
	assert_eq!(
		answers
			.iter()
			.map(|answer| (answer.decision.id.as_str(), answer.choice.id.as_str()))
			.collect::<Vec<_>>(),
		[(id.as_str(), "approve"), (id.as_str(), "deny")]
	);
	// A notification is not a write to anything
	assert_eq!(ntfy.writes().len(), 0);
	assert_eq!(ntfy.notifications().len(), 1);
	Ok(())
}

#[tokio::test]
async fn a_decision_that_needs_the_owner_gets_its_page_and_no_answer() -> TestResult {
	let ntfy = ntfy().await?;
	let rig = Rig::new(Some(&ntfy)).await?;
	let outbox = rig.outbox(Some(TOPIC))?;
	rig.propose("ask", "Replace a file").await?;

	outbox.pass(NOW).await?;
	let sent = messages(&ntfy);

	assert_eq!(
		sent.iter().map(buttons).collect::<Vec<_>>(),
		[vec![(
			"view".to_owned(),
			"Open".to_owned(),
			"https://octarr.example/decisions".to_owned()
		)]]
	);
	Ok(())
}

#[tokio::test]
async fn without_an_ntfy_app_or_a_topic_the_outbox_keeps_what_it_holds() -> TestResult {
	let ntfy = ntfy().await?;
	let unconfigured = Rig::new(None).await?;
	let untitled = Rig::new(Some(&ntfy)).await?;
	unconfigured.propose("tidy", "Tidy").await?;
	untitled.propose("tidy", "Tidy").await?;

	let no_app = unconfigured.outbox(Some(TOPIC))?.pass(NOW).await?;
	let no_topic = untitled.outbox(None)?.pass(NOW).await?;

	assert_eq!(no_app, Pass::default());
	assert_eq!(no_topic, Pass::default());
	assert_eq!(unconfigured.kernel.unsent_notifications(10).await?.len(), 1);
	assert_eq!(untitled.kernel.unsent_notifications(10).await?.len(), 1);
	assert_eq!(messages(&ntfy), Vec::<Value>::new());
	Ok(())
}

#[tokio::test]
async fn an_unreachable_ntfy_leaves_the_notification_for_a_later_pass() -> TestResult {
	let ntfy = ntfy().await?;
	let rig = Rig::new(Some(&ntfy)).await?;
	let mut outbox = rig.outbox(Some(TOPIC))?;
	// One try a pass, so the pass waits on no backoff
	if let Some(channel) = outbox.channel.as_mut() {
		channel.settings.retries = 0;
	}
	rig.propose("ask", "Replace a file").await?;
	ntfy.state().healthy = false;

	let down = outbox.pass(NOW).await?;
	ntfy.state().healthy = true;
	let back = outbox.pass(NOW + 60).await?;

	assert_eq!((down.handed, down.waiting), (0, 1));
	assert_eq!((back.handed, back.waiting), (1, 0));
	assert_eq!(messages(&ntfy).len(), 1);
	Ok(())
}

#[tokio::test]
async fn a_default_that_applied_waits_for_the_digest_at_the_local_hour() -> TestResult {
	let ntfy = ntfy().await?;
	let rig = Rig::new(Some(&ntfy)).await?;
	let outbox = rig.outbox(Some(TOPIC))?;
	let draft = DecisionDraft {
		deadline_seconds: Some(u64::try_from(DAY)?),
		..DecisionDraft::default()
	};
	rig.kernel
		.propose(
			CORE_SERVICE,
			Proposal::new("ask", Target::new("download", "abc"), "Replace a file").ask(draft),
			Actor::playbook(),
		)
		.await?;
	outbox.pass(NOW).await?;

	// Past the deadline, the default applies and the owner hears of it in the digest
	rig.advance(2 * DAY);
	rig.kernel.settle().await?;
	let later = NOW + 2 * DAY;
	let queued = outbox.pass(later).await?;
	// 07:59 UTC is 08:59 an hour east of UTC: not the digest's hour yet
	let early = outbox.pass(later + 6 * 3600 - 60).await?;
	let due = outbox.pass(later + 6 * 3600).await?;
	let sent = messages(&ntfy);
	let digest = sent.last().cloned().unwrap_or_default();

	assert_eq!(queued.handed, 1);
	assert_eq!(queued.digest, None);
	assert_eq!(early.digest, None);
	assert_eq!(due.digest, Some(Outcome::Sent));
	assert_eq!(sent.len(), 2);
	assert!(
		digest["message"]
			.as_str()
			.unwrap_or_default()
			.contains("No answer by the deadline, so nothing ran: Replace a file"),
		"{digest}"
	);
	assert_eq!(rig.kernel.unsent_notifications(10).await?.len(), 0);
	Ok(())
}

#[test]
fn the_zone_follows_a_posix_rule_and_refuses_what_names_none() -> TestResult {
	let berlin = Zone::read(Some("CET-1CEST,M3.5.0,M10.5.0/3"))?;
	let utc = Zone::read(None)?;

	// Mid-January and mid-July 2030
	assert_eq!(berlin.offset_minutes(NOW + 14 * DAY), 60);
	assert_eq!(berlin.offset_minutes(NOW + 195 * DAY), 120);
	assert_eq!(utc.offset_minutes(NOW), 0);
	assert!(Zone::read(Some("Not/A Zone ,")).is_err());
	Ok(())
}

#[test]
fn the_notifier_opens_the_page_the_kernel_signs_its_links_for() {
	assert_eq!(ONE_TAP_PAGE, ANSWER_PAGE);
}

#[test]
fn only_a_refusal_that_would_repeat_is_final() {
	assert_eq!(
		refusal(&Error::Auth { code: 401 }),
		TransportError::Permanent
	);
	assert_eq!(
		refusal(&Error::Status {
			code: 400,
			body: String::new()
		}),
		TransportError::Permanent
	);
	assert_eq!(
		refusal(&Error::Status {
			code: 429,
			body: String::new()
		}),
		TransportError::Retryable
	);
	assert_eq!(
		refusal(&Error::Status {
			code: 503,
			body: String::new()
		}),
		TransportError::Retryable
	);
	assert_eq!(refusal(&Error::Timeout), TransportError::Retryable);
	assert_eq!(
		refusal(&Error::Connect(String::new())),
		TransportError::Retryable
	);
}
