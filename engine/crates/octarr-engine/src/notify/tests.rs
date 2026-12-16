//! The outbox through the notifier to a mock ntfy: what arrives, what it hides, where its links
//! lead, and what waits for the digest, for an ntfy app or for a topic.

use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicU32};

use octarr_core::actions::{
	self, Actor, CORE_SERVICE, DecisionDraft, Limits, Mode, Playbook, Proposal, Target, UNSENT_MAX,
};
use octarr_core::config::files::AppsConfig;
use octarr_core::db::{Database, DbOptions};
use octarr_core::events::Events;
use octarr_core::metrics::Registry;
use octarr_core::service::BoxFuture as CoreFuture;
use octarr_mocks::Fault;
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
	scratch: Scratch,
	db: Database,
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
			db.clone(),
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
		let rig = Self {
			scratch,
			db,
			kernel,
			apps,
			clock,
		};

		if let Some(ntfy) = ntfy {
			rig.configure(ntfy, None)?;
		}

		Ok(rig)
	}

	/// Configures `ntfy` as the phone, and with it a Transmission that signs in as `login` when
	/// there is one: what a reload does.
	fn configure(
		&self,
		ntfy: &MockNtfy,
		login: Option<&str>,
	) -> Result<(), Box<dyn std::error::Error>> {
		let dir = self.scratch.0.join("config");
		let phone = format!(
			"[[apps]]\nkind = \"ntfy\"\nname = \"phone\"\nurl = \"{}\"\nkey_env = \"NTFY_TOKEN\"\n",
			ntfy.url()
		);
		let daemon = login.map_or_default(|login| {
			format!(
				"[[apps]]\nkind = \"transmission\"\nname = \"daemon\"\nurl = \
				 \"http://127.0.0.1:9\"\nusername = \"{login}\"\npassword_env = \"DAEMON_PASSWORD\"\n"
			)
		});
		std::fs::write(dir.join("apps.toml"), phone + &daemon)?;
		let env = [
			("NTFY_TOKEN".to_owned(), TOKEN.to_owned()),
			(
				"DAEMON_PASSWORD".to_owned(),
				"daemon-password-for-the-notify-tests".to_owned(),
			),
		]
		.into_iter()
		.collect();
		let config = AppsConfig::load(Some(&dir), &env, &[])?;
		self.apps
			.apply(config, |_| {})
			.map_err(|problems| problems.join("; "))?;
		Ok(())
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
		self.propose_at(playbook, "abc", description).await
	}

	/// Proposes `playbook` at the download `target`, which no other proposal shares.
	async fn propose_at(
		&self,
		playbook: &str,
		target: &str,
		description: &str,
	) -> Result<String, ActionError> {
		let outcome = self
			.kernel
			.propose(
				CORE_SERVICE,
				Proposal::new(playbook, Target::new("download", target), description),
				Actor::playbook(),
			)
			.await?;

		Ok(outcome.decision_id.unwrap_or_default())
	}

	/// A decision with a day to answer, told at `NOW`, whose default applies two days later: the
	/// line it leaves waits for the digest. Unix seconds two days after `NOW`.
	async fn default_one(&self, outbox: &Outbox) -> Result<i64, Box<dyn std::error::Error>> {
		let draft = DecisionDraft {
			deadline_seconds: Some(u64::try_from(DAY)?),
			..DecisionDraft::default()
		};
		self.kernel
			.propose(
				CORE_SERVICE,
				Proposal::new("ask", Target::new("download", "abc"), "Replace a file").ask(draft),
				Actor::playbook(),
			)
			.await?;
		outbox.pass(NOW, &Stopping::never()).await?;
		self.advance(2 * DAY);
		self.kernel.settle().await?;

		Ok(NOW + 2 * DAY)
	}

	/// `count` more weekly reminders of decision `id`, each a line already waiting in the digest
	/// since a minute before `NOW`.
	async fn queue_weekly(&self, id: &str, count: usize) -> Result<(), Box<dyn std::error::Error>> {
		let id = id.to_owned();
		let count = i64::try_from(count)?;

		self.db
			.write(move |tx| {
				for week in 1..=count {
					tx.execute(
						"INSERT INTO decision_notifications
							(id, decision_id, kind, due_at, links_json, created_at, queued_at)
						VALUES (?1, ?2, 'reminder_weekly', ?3, '[]', ?3, ?3)",
						octarr_core::db::rusqlite::params![
							format!("week-{week:04}"),
							id,
							(NOW - 60) * 1000 - week
						],
					)?;
				}
				Ok::<_, octarr_core::db::DbError>(())
			})
			.await?;
		Ok(())
	}

	/// Makes every write that marks a notification sent fail, as a full disk would, until
	/// [`Rig::mend`].
	async fn break_marking(&self) -> Result<(), octarr_core::db::DbError> {
		self.db
			.write(|tx| {
				tx.execute_batch(
					"CREATE TRIGGER refuse_marking BEFORE UPDATE OF sent_at ON decision_notifications
					BEGIN SELECT RAISE(ABORT, 'the disk is full'); END;",
				)?;
				Ok(())
			})
			.await
	}

	async fn mend(&self) -> Result<(), octarr_core::db::DbError> {
		self.db
			.write(|tx| {
				tx.execute_batch("DROP TRIGGER refuse_marking;")?;
				Ok(())
			})
			.await
	}

	fn advance(&self, seconds: i64) {
		self.clock.fetch_add(seconds * 1000, Ordering::AcqRel);
	}
}

async fn ntfy() -> std::io::Result<MockNtfy> {
	mock::start(NtfyState::example(TOKEN)).await
}

/// One try a send, so a pass waits on no backoff.
fn once(outbox: &mut Outbox) {
	if let Some(channel) = outbox.channel.as_mut() {
		channel.settings.retries = 0;
	}
}

/// The text of a message as a phone shows it.
fn text(message: &Value) -> String {
	format!(
		"{} {}",
		message["title"].as_str().unwrap_or_default(),
		message["message"].as_str().unwrap_or_default()
	)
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

	let first = outbox.pass(NOW, &Stopping::never()).await?;
	let again = outbox.pass(NOW + 60, &Stopping::never()).await?;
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

	outbox.pass(NOW, &Stopping::never()).await?;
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

	let no_app = unconfigured
		.outbox(Some(TOPIC))?
		.pass(NOW, &Stopping::never())
		.await?;
	let no_topic = untitled.outbox(None)?.pass(NOW, &Stopping::never()).await?;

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

	let down = outbox.pass(NOW, &Stopping::never()).await?;
	ntfy.state().healthy = true;
	// It waits out a minute before it is tried again
	let waits = outbox.pass(NOW + 30, &Stopping::never()).await?;
	rig.advance(60);
	let back = outbox.pass(NOW + 60, &Stopping::never()).await?;

	assert_eq!((down.handed, down.waiting), (0, 1));
	assert_eq!(waits, Pass::default());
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
	outbox.pass(NOW, &Stopping::never()).await?;

	// Past the deadline, the default applies and the owner hears of it in the digest
	rig.advance(2 * DAY);
	rig.kernel.settle().await?;
	let later = NOW + 2 * DAY;
	let queued = outbox.pass(later, &Stopping::never()).await?;
	// 07:59 UTC is 08:59 an hour east of UTC: not the digest's hour yet
	let early = outbox
		.pass(later + 6 * 3600 - 60, &Stopping::never())
		.await?;
	let due = outbox.pass(later + 6 * 3600, &Stopping::never()).await?;
	let sent = messages(&ntfy);
	let digest = sent.last().cloned().unwrap_or_default();

	assert_eq!(queued.queued, 1);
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

#[tokio::test]
async fn a_line_for_the_digest_outlives_a_restart_and_is_sent_once_ntfy_takes_it() -> TestResult {
	let ntfy = ntfy().await?;
	let rig = Rig::new(Some(&ntfy)).await?;
	let before = rig.outbox(Some(TOPIC))?;
	let later = rig.default_one(&before).await?;
	let queued = before.pass(later, &Stopping::never()).await?;
	let waiting = rig
		.kernel
		.queued_notifications("")
		.await?
		.notifications
		.len();
	drop(before);

	// The engine starts again before the digest's hour, and ntfy is down when the hour comes
	let mut after = rig.outbox(Some(TOPIC))?;
	once(&mut after);
	let hour = later + 6 * 3600;
	ntfy.state().healthy = false;
	let down = after.pass(hour, &Stopping::never()).await?;
	let still = rig
		.kernel
		.queued_notifications("")
		.await?
		.notifications
		.len();
	ntfy.state().healthy = true;
	let up = after.pass(hour + 30, &Stopping::never()).await?;
	let sent = messages(&ntfy);

	assert_eq!(queued.queued, 1);
	assert_eq!(waiting, 1);
	assert_eq!(rig.kernel.unsent_notifications(10).await?.len(), 0);
	assert_eq!((down.queued, down.digest), (1, Some(Outcome::Failed)));
	assert_eq!(still, 1);
	assert_eq!((up.digest, up.digested), (Some(Outcome::Sent), 1));
	assert_eq!(
		rig.kernel
			.queued_notifications("")
			.await?
			.notifications
			.len(),
		0
	);
	assert_eq!(sent.len(), 2);
	assert!(
		text(sent.last().unwrap_or(&Value::Null))
			.contains("No answer by the deadline, so nothing ran: Replace a file")
	);
	Ok(())
}

#[tokio::test]
async fn a_line_for_the_digest_outlives_a_reload_that_changes_a_secret() -> TestResult {
	let ntfy = ntfy().await?;
	let rig = Rig::new(Some(&ntfy)).await?;
	let outbox = rig.outbox(Some(TOPIC))?;
	let later = rig.default_one(&outbox).await?;
	outbox.pass(later, &Stopping::never()).await?;

	// A new app's secret makes a new notifier, whose digest starts empty
	rig.configure(&ntfy, Some("daemon-user"))?;
	let due = outbox.pass(later + 6 * 3600, &Stopping::never()).await?;
	let sent = messages(&ntfy);

	assert_eq!(
		(due.queued, due.digest, due.digested),
		(1, Some(Outcome::Sent), 1)
	);
	assert_eq!(
		rig.kernel
			.queued_notifications("")
			.await?
			.notifications
			.len(),
		0
	);
	assert!(
		text(sent.last().unwrap_or(&Value::Null))
			.contains("No answer by the deadline, so nothing ran: Replace a file")
	);
	Ok(())
}

#[tokio::test]
async fn messages_ntfy_refuses_step_aside_for_the_ones_after_them() -> TestResult {
	let ntfy = ntfy().await?;
	let rig = Rig::new(Some(&ntfy)).await?;
	let mut outbox = rig.outbox(Some(TOPIC))?;
	once(&mut outbox);
	for (target, what) in [
		("a1", "First"),
		("a2", "Second"),
		("a3", "Third"),
		("a4", "Fourth"),
	] {
		rig.propose_at("ask", target, &format!("{what} file"))
			.await?;
		rig.advance(1);
	}
	ntfy.inject_times("/", Fault::ServerError(400), 3);

	let refused = outbox.pass(NOW, &Stopping::never()).await?;
	let next = outbox.pass(NOW + 30, &Stopping::never()).await?;
	let fourth = messages(&ntfy);
	rig.advance(60);
	let rest = outbox.pass(NOW + 90, &Stopping::never()).await?;

	assert_eq!((refused.handed, refused.waiting), (0, 3));
	assert_eq!((next.handed, next.waiting), (1, 0));
	assert_eq!(fourth.len(), 1);
	assert!(text(&fourth[0]).contains("Fourth file"), "{}", fourth[0]);
	assert_eq!((rest.handed, rest.waiting), (3, 0));
	assert_eq!(messages(&ntfy).len(), 4);
	Ok(())
}

#[tokio::test]
async fn a_login_s_user_name_never_reaches_the_phone() -> TestResult {
	const LOGIN: &str = "zq-daemon-login-name";
	let ntfy = ntfy().await?;
	let rig = Rig::new(Some(&ntfy)).await?;
	rig.configure(&ntfy, Some(LOGIN))?;
	let outbox = rig.outbox(Some(TOPIC))?;
	rig.propose("ask", &format!("Sign {LOGIN} in again"))
		.await?;

	let pass = outbox.pass(NOW, &Stopping::never()).await?;
	let sent = messages(&ntfy);

	assert_eq!(pass.handed, 1);
	assert_eq!(sent.len(), 1);
	assert!(!sent[0].to_string().contains(LOGIN), "{}", sent[0]);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn once_the_engine_stops_no_further_notification_is_started() -> TestResult {
	let ntfy = ntfy().await?;
	let rig = Rig::new(Some(&ntfy)).await?;
	let outbox = rig.outbox(Some(TOPIC))?;
	for target in ["s1", "s2", "s3"] {
		rig.propose_at("ask", target, "Replace a file").await?;
		rig.advance(1);
	}
	// The first message is never answered
	ntfy.inject_times("/", Fault::Timeout, 1);
	let (stop, stopped) = tokio::sync::watch::channel(false);
	let stopping = Stopping::watching(stopped);

	// The stop comes while the first message is on its way
	let cue = async {
		while ntfy.notifications().is_empty() {
			tokio::task::yield_now().await;
		}
		let _ = stop.send(true);
	};
	let (pass, ()) = tokio::join!(outbox.pass(NOW, &stopping), cue);
	let after = outbox.pass(NOW + 30, &stopping).await?;

	assert_eq!(pass?, Pass::default());
	assert_eq!(after, Pass::default());
	assert_eq!(ntfy.notifications().len(), 1);
	assert_eq!(messages(&ntfy), Vec::<Value>::new());
	// Nothing was refused: each is tried as it was once the engine runs again
	assert_eq!(rig.kernel.unsent_notifications(10).await?.len(), 3);
	Ok(())
}

#[tokio::test]
async fn every_line_waiting_in_the_digest_is_put_back_after_a_restart() -> TestResult {
	let ntfy = ntfy().await?;
	let rig = Rig::new(Some(&ntfy)).await?;
	let id = rig.propose("ask", "Replace a file").await?;
	// More than one page of lines, which the engine queued before it stopped
	let total = UNSENT_MAX + 5;
	rig.queue_weekly(&id, total).await?;
	let outbox = rig.outbox(Some(TOPIC))?;

	// 08:00 UTC is 09:00 an hour east of UTC: the digest the lines were queued for
	let due = outbox.pass(NOW + 6 * 3600, &Stopping::never()).await?;

	assert_eq!(due.queued, total);
	assert_eq!((due.digest, due.digested), (Some(Outcome::Sent), total));
	assert_eq!(
		rig.kernel
			.queued_notifications("")
			.await?
			.notifications
			.len(),
		0
	);
	assert_eq!(
		rig.kernel
			.notifications()
			.await?
			.notifications
			.iter()
			.filter(|notification| notification.sent_at.is_none())
			.count(),
		0
	);
	Ok(())
}

#[tokio::test]
async fn a_digest_ntfy_may_have_taken_is_sent_again_as_the_same_message() -> TestResult {
	let ntfy = ntfy().await?;
	let rig = Rig::new(Some(&ntfy)).await?;
	let mut outbox = rig.outbox(Some(TOPIC))?;
	once(&mut outbox);
	let later = rig.default_one(&outbox).await?;
	outbox.pass(later, &Stopping::never()).await?;
	let hour = later + 6 * 3600;
	// The answer is lost on the way: ntfy may have taken it
	ntfy.inject_times("/", Fault::ServerError(400), 1);

	let lost = outbox.pass(hour, &Stopping::never()).await?;
	let again = outbox.pass(hour + 30, &Stopping::never()).await?;
	let sequences: Vec<String> = ntfy
		.notifications()
		.iter()
		.filter_map(|request| serde_json::from_slice::<Value>(&request.body).ok())
		.map(|body| body["sequence_id"].as_str().unwrap_or_default().to_owned())
		.collect();

	assert_eq!(lost.digest, Some(Outcome::Failed));
	assert_eq!((again.digest, again.digested), (Some(Outcome::Sent), 1));
	// The decision's own message, then the digest twice under one id
	assert_eq!(sequences.len(), 3);
	assert_eq!(sequences[1], sequences[2]);
	Ok(())
}

#[tokio::test]
async fn once_the_stop_fired_a_try_does_not_reach_ntfy() -> TestResult {
	let ntfy = ntfy().await?;
	let rig = Rig::new(Some(&ntfy)).await?;
	let outbox = rig.outbox(Some(TOPIC))?;
	rig.propose("ask", "Replace a file").await?;
	let unsent = rig.kernel.unsent_notifications(1).await?;
	let event = unsent.first().and_then(event).ok_or("an event to send")?;
	let channel = outbox.channel.as_ref().ok_or("a channel")?;
	let notifier = outbox.notifier(channel)?;
	let (stop, stopped) = tokio::sync::watch::channel(false);
	outbox.halt.watch(&Stopping::watching(stopped));

	// Fired between two tries, before the pass under way looked at it
	stop.send(true)?;
	let outcome = notifier.notify(&event, NOW).await;

	assert_eq!(outcome, Outcome::Failed);
	assert_eq!(ntfy.requests().len(), 0);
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

/// The `sequence_id` of each message ntfy took, in order.
fn sequences(ntfy: &MockNtfy) -> Vec<String> {
	ntfy.notifications()
		.iter()
		.filter_map(|request| serde_json::from_slice::<Value>(&request.body).ok())
		.map(|body| body["sequence_id"].as_str().unwrap_or_default().to_owned())
		.collect()
}

#[tokio::test]
async fn a_message_ntfy_took_whose_marking_failed_is_marked_on_the_next_pass_not_sent_again()
-> TestResult {
	let ntfy = ntfy().await?;
	let rig = Rig::new(Some(&ntfy)).await?;
	let outbox = rig.outbox(Some(TOPIC))?;
	rig.propose("ask", "Replace a file").await?;
	rig.break_marking().await?;

	let failed = outbox.pass(NOW, &Stopping::never()).await;
	rig.mend().await?;
	let next = outbox.pass(NOW + 30, &Stopping::never()).await?;

	assert!(failed.is_err());
	assert_eq!((next.acked, next.handed), (1, 0));
	assert_eq!(messages(&ntfy).len(), 1);
	assert_eq!(rig.kernel.unsent_notifications(10).await?.len(), 0);
	Ok(())
}

#[tokio::test]
async fn a_digest_whose_lines_could_not_be_marked_is_marked_on_the_next_pass_not_sent_again()
-> TestResult {
	let ntfy = ntfy().await?;
	let rig = Rig::new(Some(&ntfy)).await?;
	let mut outbox = rig.outbox(Some(TOPIC))?;
	once(&mut outbox);
	let later = rig.default_one(&outbox).await?;
	outbox.pass(later, &Stopping::never()).await?;
	let slot = later + 6 * 3600;
	rig.break_marking().await?;

	let failed = outbox.pass(slot, &Stopping::never()).await;
	rig.mend().await?;
	let next = outbox.pass(slot + 30, &Stopping::never()).await?;
	let restarted = rig.outbox(Some(TOPIC))?;
	let after = restarted.pass(slot + 60, &Stopping::never()).await?;

	assert!(failed.is_err());
	assert_eq!((next.acked, next.digest), (1, None));
	assert_eq!((after.queued, after.digest), (0, None));
	assert_eq!(messages(&ntfy).len(), 2);
	assert_eq!(
		rig.kernel
			.queued_notifications("")
			.await?
			.notifications
			.len(),
		0
	);
	Ok(())
}

#[tokio::test]
async fn a_digest_sent_before_a_restart_is_neither_sent_again_nor_named_again_after_it()
-> TestResult {
	let ntfy = ntfy().await?;
	let rig = Rig::new(Some(&ntfy)).await?;
	let mut before = rig.outbox(Some(TOPIC))?;
	once(&mut before);
	let later = rig.default_one(&before).await?;
	before.pass(later, &Stopping::never()).await?;
	// 08:00 UTC is 09:00 an hour east of UTC
	let slot = later + 6 * 3600;
	let first = before.pass(slot, &Stopping::never()).await?;
	drop(before);
	// A line queued before the restart, as of a moment before that digest's slot
	let id = rig.propose_at("ask", "b1", "Replace another file").await?;
	rig.queue_weekly(&id, 1).await?;

	let mut after = rig.outbox(Some(TOPIC))?;
	once(&mut after);
	let restarted = after.pass(slot + 60, &Stopping::never()).await?;
	let next = after.pass(slot + DAY, &Stopping::never()).await?;
	let sent = sequences(&ntfy);

	assert_eq!(first.digest, Some(Outcome::Sent));
	assert_eq!((restarted.queued, restarted.digest), (1, None));
	assert_eq!((next.digest, next.digested), (Some(Outcome::Sent), 1));
	assert_eq!(sent.len(), 4);
	// The two digests are two messages to ntfy, not one sent again
	assert_ne!(sent[1], sent[3]);
	assert_eq!(
		rig.kernel.last_digest().await?,
		Some(LastDigest {
			slot: slot + DAY,
			number: 2,
		})
	);
	Ok(())
}

#[tokio::test]
async fn a_digest_whose_marking_failed_before_a_restart_is_sent_again_as_the_same_message()
-> TestResult {
	let ntfy = ntfy().await?;
	let rig = Rig::new(Some(&ntfy)).await?;
	let mut before = rig.outbox(Some(TOPIC))?;
	once(&mut before);
	let later = rig.default_one(&before).await?;
	before.pass(later, &Stopping::never()).await?;
	let slot = later + 6 * 3600;
	rig.break_marking().await?;

	// ntfy takes the digest, the transaction that records it fails, and the engine stops
	let failed = before.pass(slot, &Stopping::never()).await;
	drop(before);
	let kept = rig.kernel.last_digest().await?;
	let queued = rig
		.kernel
		.queued_notifications("")
		.await?
		.notifications
		.len();
	rig.mend().await?;

	let mut after = rig.outbox(Some(TOPIC))?;
	once(&mut after);
	let again = after.pass(slot + 60, &Stopping::never()).await?;
	let quiet = after.pass(slot + 120, &Stopping::never()).await?;
	let sent = sequences(&ntfy);

	assert!(failed.is_err());
	// Neither the digest nor its line was recorded: no half of it survives the restart
	assert_eq!((kept, queued), (None, 1));
	assert_eq!(
		(again.queued, again.digest, again.digested),
		(1, Some(Outcome::Sent), 1)
	);
	assert_eq!((quiet.queued, quiet.digest), (0, None));
	// The decision's own message, then the one digest twice under one id, which ntfy keeps once
	assert_eq!(sent.len(), 3);
	assert_eq!(sent[1], sent[2]);
	assert_eq!(
		rig.kernel.last_digest().await?.map(|last| last.slot),
		Some(slot)
	);
	assert_eq!(
		rig.kernel
			.queued_notifications("")
			.await?
			.notifications
			.len(),
		0
	);
	Ok(())
}
