//! What the owner hears of on the phone: the action kernel's outbox of decision notifications,
//! through the notifier (`octarr_core::notify`), to the configured ntfy app.
//!
//! The kernel keeps every notification it owes in its outbox until a channel takes it. Each pass
//! of [`NOTIFY_JOB`] hands the due ones to the notifier, which decides whether one goes out now,
//! waits for the digest or was told already, scrubs it and checks it once more; the ntfy tentacle
//! publishes what goes out. A notification is marked sent once ntfy took it, or once it was told
//! already. A line for the digest is marked as queued, and sent only once ntfy took the digest:
//! the digest lives in the notifier's memory, so a notifier that starts afresh, after a restart or
//! when the apps' secrets change, is handed the queued lines again first, and takes up after the
//! last digest sent, which the database keeps. What ntfy took and the outbox could not mark is
//! marked first on the next pass, never sent again. One ntfy refused waits
//! longer after each try and leaves room for the rest; one held back under the flood cap stays for
//! a later pass. Once the engine begins to stop, a pass starts nothing more: a send already on its
//! way may finish and be recorded.
//!
//! A decision's answers keep the kernel's own links: each opens the page where the owner, signed
//! in, confirms the answer, and only the answers that destroy nothing get one.
//!
//! Nothing here writes to an app. A published message is ntfy's notify class, which takes no write
//! permit. With no topic, no public origin or no ntfy app, nothing is sent and the outbox keeps
//! what it holds until they are there.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use octarr_core::actions::{
	ActionError, Choice as KernelChoice, Class, DecisionStatus, Kernel, ONE_TAP_PAGE, Unsent,
};
use octarr_core::config::{Config, Notify, PublicOrigin};
use octarr_core::db::unix_ms;
use octarr_core::jobs::{CORE_OWNER, Job, JobError, Stopping};
use octarr_core::log;
use octarr_core::notify::{
	ANSWER_PAGE, ActionClass, AnswerPage, BaseUrl, ButtonKind, Category, Choice, Decision,
	DigestSchedule, Effect, Event, IncidentKey, LastDigest, LocalOffset, Notification, Notifier,
	NotifyTransport, Outcome, Priority, Redactor, Reminder, Route, Settings, Signal, TapKey,
	TransportError,
};
use octarr_core::service::BoxFuture;
use octarr_tentacles::Instant;
use octarr_tentacles::http::Error;
use octarr_tentacles::ntfy;

use crate::apps::AppRegistry;

/// The name of the job that drains the outbox. Its owner is the head.
pub const NOTIFY_JOB: &str = "notify";

/// How often the outbox is looked at.
const NOTIFY_EVERY: Duration = Duration::from_secs(30);

/// How long one message may take to reach ntfy, its health check included.
const SEND_DEADLINE: Duration = Duration::from_secs(10);

/// How long a send already on its way gets to end once the engine begins to stop: within the time
/// the runner gives a job to stop, with room left to record what ntfy took.
const STOP_DRAIN: Duration = Duration::from_millis(1500);

const _: () = assert!(
	STOP_DRAIN.as_millis() + 500 <= crate::shutdown::STOP_JOBS.as_millis(),
	"a send cut short by the stop must end, and be recorded, before the runner stops the job"
);

/// The most notifications one pass hands over.
const PASS_MAX: usize = 50;

/// How many failed sends in a row end a pass: ntfy is down, or refuses everything.
const FAILURES_MAX: usize = 3;

/// The zone the digest hour is read in.
pub struct Zone(TimeZone);

impl Zone {
	/// The zone `name` names: an IANA name the system's zoneinfo has, or a POSIX rule such as
	/// `CET-1CEST,M3.5.0,M10.5.0/3`. UTC when there is none.
	///
	/// # Errors
	///
	/// A line for the log, when `name` names no zone.
	pub fn read(name: Option<&str>) -> Result<Self, String> {
		let Some(name) = name else {
			return Ok(Self(TimeZone::UTC));
		};

		TimeZone::get(name)
			.or_else(|_| TimeZone::posix(name))
			.map(Self)
			.map_err(|_| {
				"OCTARR_NOTIFY_TIMEZONE names no zone this system knows: use an IANA name its \
				 zoneinfo has, or a POSIX rule"
					.to_owned()
			})
	}
}

impl LocalOffset for Zone {
	fn offset_minutes(&self, utc: i64) -> i32 {
		Timestamp::from_second(utc).map_or(0, |at| self.0.to_offset(at).seconds() / 60)
	}
}

/// Whether the engine began to stop, as each try reads it.
#[derive(Default)]
struct Halt {
	/// Set when a pass saw the stop.
	set: AtomicBool,
	/// The runner's signal of the pass under way.
	stopping: Mutex<Option<Stopping>>,
}

impl Halt {
	fn is_set(&self) -> bool {
		self.set.load(Ordering::Acquire)
			|| self
				.stopping
				.lock()
				.unwrap_or_else(PoisonError::into_inner)
				.as_ref()
				.is_some_and(Stopping::is_stopping)
	}

	fn set(&self) {
		self.set.store(true, Ordering::Release);
	}

	/// Reads `stopping` from now on.
	fn watch(&self, stopping: &Stopping) {
		*self.stopping.lock().unwrap_or_else(PoisonError::into_inner) = Some(stopping.clone());
	}
}

/// Publishes through the ntfy app the registry has now.
pub struct NtfyTransport {
	apps: Arc<AppRegistry>,
	topic: ntfy::Topic,
	/// Once the engine begins to stop, no try starts.
	halt: Arc<Halt>,
}

impl NotifyTransport for NtfyTransport {
	fn send<'a>(
		&'a self,
		notification: &'a Notification,
	) -> BoxFuture<'a, Result<(), TransportError>> {
		Box::pin(async move {
			// Stopping: not tried, and not tried again. The outbox keeps the notification
			if self.halt.is_set() {
				return Err(TransportError::Permanent);
			}

			// The app went away since the pass began: the outbox keeps the notification
			let client = self.apps.ntfy().ok_or(TransportError::Retryable)?;

			client
				.publish(
					&self.topic,
					&message(notification),
					Instant::now() + SEND_DEADLINE,
				)
				.await
				.map(|_| ())
				.map_err(|error| refusal(&error))
		})
	}
}

/// `notification` as the ntfy tentacle sends it.
fn message(notification: &Notification) -> ntfy::Message {
	ntfy::Message {
		title: Some(notification.title().to_owned()),
		body: notification.body().to_owned(),
		priority: match notification.priority() {
			Priority::Min => ntfy::Priority::Min,
			Priority::Low => ntfy::Priority::Low,
			Priority::Default => ntfy::Priority::Default,
			Priority::High => ntfy::Priority::High,
			Priority::Max => ntfy::Priority::Max,
		},
		tags: notification.tags().to_vec(),
		click: Some(notification.click().to_owned()),
		actions: notification
			.buttons()
			.iter()
			.map(|button| match button.kind() {
				ButtonKind::View => ntfy::Action::view(button.label(), button.url()),
				ButtonKind::Tap => ntfy::Action::post(button.label(), button.url()),
			})
			.collect(),
		// The notifier makes one ntfy takes; one it would not is left out rather than the message
		sequence_id: ntfy::SequenceId::new(notification.sequence_id()).ok(),
	}
}

/// Whether a failed publish may work on a later try.
fn refusal(error: &Error) -> TransportError {
	match error {
		Error::Auth { .. } | Error::Invalid(_) | Error::Unsupported(_) => TransportError::Permanent,
		Error::Status { code, .. } if *code != 429 && *code < 500 => TransportError::Permanent,
		Error::Timeout
		| Error::Reset(_)
		| Error::Connect(_)
		| Error::Status { .. }
		| Error::Decode(_)
		| Error::BreakerOpen { .. }
		| Error::Throttled { .. } => TransportError::Retryable,
	}
}

/// The event a notification of the outbox comes to, or `None` for one about a decision that is
/// no longer open, which nothing is left to answer.
fn event(unsent: &Unsent) -> Option<Event> {
	let decision = &unsent.decision;
	let open = decision.status == DecisionStatus::Open;
	let asks = if decision.class == Class::Esc {
		Category::Escalation
	} else {
		Category::Decision
	};
	// The question and its reminders are one incident: a reminder is news, a repeat is not
	let (key, category, signal, title) = match unsent.kind.as_str() {
		"created" if open => (
			decision.id.clone(),
			asks,
			Signal::Opened,
			decision.title.clone(),
		),
		"reminder_24h" if open => (
			decision.id.clone(),
			asks,
			Signal::Reminder(Reminder::Day),
			decision.title.clone(),
		),
		"reminder_72h" if open => (
			decision.id.clone(),
			asks,
			Signal::Reminder(Reminder::ThreeDays),
			decision.title.clone(),
		),
		// After three days a decision is a line in the digest, each week one of its own
		"reminder_weekly" if open => (
			format!("{}-week-{}", decision.id, unsent.due_at),
			Category::Info,
			Signal::Opened,
			format!("Still waiting for your answer: {}", decision.title),
		),
		"defaulted" => (
			format!("{}-default", decision.id),
			Category::Info,
			Signal::Opened,
			format!(
				"No answer by the deadline, so nothing ran: {}",
				decision.title
			),
		),
		_ => return None,
	};

	let mut event = Event::new(
		IncidentKey::new(&format!("decision-{key}")).ok()?,
		category,
		signal,
		&title,
	);
	event.body.clone_from(&decision.summary);
	event.page = Some(octarr_core::notify::DECISIONS_PAGE.to_owned());
	event.decision = (category == asks).then(|| asked(unsent)).flatten();

	Some(event)
}

/// The decision a notification asks, answered on the kernel's pages. `None` for one that only
/// tells, which has nothing to answer from a phone.
fn asked(unsent: &Unsent) -> Option<Decision> {
	let decision = &unsent.decision;
	let class = match decision.class {
		Class::A0 => ActionClass::A0,
		Class::A1 => ActionClass::A1,
		Class::A2 => ActionClass::A2,
		Class::A3 => ActionClass::A3,
		Class::Esc => return None,
	};
	let choices = decision
		.choices
		.iter()
		.map(|choice| Choice::new(&choice.id, &choice.label, effect(choice)))
		.collect::<Result<Vec<_>, _>>()
		.ok()?;
	// A link the kernel made for another page than the one the notifier opens is left out
	let pages = unsent
		.links
		.iter()
		.filter_map(|link| {
			let token = link
				.path
				.strip_prefix(ONE_TAP_PAGE)?
				.strip_prefix("?token=")?;

			(ONE_TAP_PAGE == ANSWER_PAGE)
				.then(|| AnswerPage::new(&link.choice, token).ok())
				.flatten()
		})
		.collect();

	Decision::new(&decision.id, class, choices)
		.ok()
		.map(|asked| asked.answered_on(pages))
}

/// What answering with `choice` does, as the notifier's one-tap rule reads it.
const fn effect(choice: &KernelChoice) -> Effect {
	match (choice.executes, choice.destructive) {
		(_, true) => Effect::Deletes,
		(true, false) => Effect::Changes,
		(false, false) => Effect::Keeps,
	}
}

/// What one pass did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Pass {
	/// Taken by ntfy, or told before: marked sent.
	pub handed: usize,
	/// Lines put in the digest, again or for the first time: marked sent with the digest.
	pub queued: usize,
	/// About a decision no longer open: marked sent, and nothing sent.
	pub settled: usize,
	/// Not delivered, or held back by the flood cap: left for a later pass.
	pub waiting: usize,
	/// What became of the digest, when it was due.
	pub digest: Option<Outcome>,
	/// Marked sent because the digest that held them went out.
	pub digested: usize,
	/// Marked sent now, after ntfy took them on an earlier pass whose marking failed.
	pub acked: usize,
}

/// What ntfy took that the outbox has not yet marked: its marking failed, and the next pass marks
/// it before it hands over anything, so nothing ntfy took is sent again.
#[derive(Default)]
struct Unacked {
	/// Notifications ntfy took on their own.
	ids: Vec<String>,
	/// Digests ntfy took, each with the notifications it held, kept and marked together.
	digests: Vec<(LastDigest, Vec<String>)>,
}

/// The notifier, the secrets its redactor was built with, and what waits in its digest.
struct Built {
	secrets: Vec<String>,
	notifier: Arc<Notifier<NtfyTransport>>,
	/// Whether the lines the outbox holds as queued were put in this notifier's digest.
	replayed: bool,
	/// The notifications whose lines wait in this notifier's digest, with their incidents.
	queued: Vec<(String, String)>,
}

/// What a pass needs that the configuration gives: where to publish and how.
struct Channel {
	topic: ntfy::Topic,
	topic_name: String,
	settings: Settings,
}

/// The action kernel's outbox, drained through the notifier to ntfy.
pub struct Outbox {
	kernel: Kernel,
	apps: Arc<AppRegistry>,
	/// `None` while notifications are off: no topic or no public origin.
	channel: Option<Channel>,
	built: Mutex<Option<Built>>,
	unacked: Mutex<Unacked>,
	/// Once the engine begins to stop, no try starts.
	halt: Arc<Halt>,
}

impl Outbox {
	/// The outbox of `kernel`, sent through the ntfy app of `apps` as `config` says.
	///
	/// # Errors
	///
	/// A line for the log, when the zone of the digest hour names no zone.
	pub fn new(kernel: Kernel, apps: Arc<AppRegistry>, config: &Config) -> Result<Self, String> {
		Self::open(
			kernel,
			apps,
			&config.notify,
			config.http.public_origin.as_ref().map(PublicOrigin::as_str),
		)
	}

	/// The outbox of `kernel`, sent through the ntfy app of `apps` as `notify` says, with links
	/// under `origin`.
	fn open(
		kernel: Kernel,
		apps: Arc<AppRegistry>,
		notify: &Notify,
		origin: Option<&str>,
	) -> Result<Self, String> {
		let zone = Zone::read(notify.timezone.as_deref())?;
		let digest =
			DigestSchedule::in_zone(notify.digest_hour, Arc::new(zone), Duration::from_hours(24))
				.map_err(|problem| format!("cannot schedule the digest: {problem}"))?;
		let channel = match (&notify.topic, origin) {
			(None, _) => None,
			(Some(_), None) => {
				log::warn(format_args!(
					"[notify] notifications are off: OCTARR_PUBLIC_ORIGIN is not set, and their \
					 links would lead nowhere"
				));
				None
			}
			(Some(topic), Some(origin)) => {
				let base = BaseUrl::parse(origin)
					.map_err(|problem| format!("OCTARR_PUBLIC_ORIGIN: {problem}"))?;
				let mut settings = Settings::new(base);
				settings.digest = digest;

				Some(Channel {
					topic: ntfy::Topic::new(topic)
						.map_err(|problem| format!("OCTARR_NOTIFY_TOPIC: {problem}"))?,
					topic_name: topic.clone(),
					settings,
				})
			}
		};

		Ok(Self {
			kernel,
			apps,
			channel,
			built: Mutex::new(None),
			unacked: Mutex::new(Unacked::default()),
			halt: Arc::new(Halt::default()),
		})
	}

	/// The job that drains the outbox every half minute.
	pub fn job(outbox: &Arc<Self>) -> Job {
		let outbox = Arc::clone(outbox);

		Job::new(CORE_OWNER, NOTIFY_JOB, NOTIFY_EVERY, move |context| {
			let outbox = Arc::clone(&outbox);

			async move {
				outbox
					.pass(unix_ms() / 1000, context.stopping())
					.await
					.map(|_| ())
					.map_err(JobError::failed)
			}
		})
	}

	/// The notifier, built again when the apps' secrets changed: its redactor hides every one of
	/// them, and the topic too, which is all that keeps a public topic's messages from a stranger.
	/// What it remembered goes with it; the outbox keeps what was not handed over.
	fn notifier(&self, channel: &Channel) -> Result<Arc<Notifier<NtfyTransport>>, String> {
		let mut secrets = self.apps.secrets();
		secrets.push(channel.topic_name.clone());
		secrets.sort();
		secrets.dedup();

		let mut built = self.lock();

		if let Some(built) = built.as_ref().filter(|built| built.secrets == secrets) {
			return Ok(Arc::clone(&built.notifier));
		}

		// The kernel signs the links that answer; this key signs none of the outbox's
		let key = TapKey::generate().map_err(|problem| problem.to_string())?;
		let notifier = Arc::new(
			Notifier::new(
				NtfyTransport {
					apps: Arc::clone(&self.apps),
					topic: channel.topic.clone(),
					halt: Arc::clone(&self.halt),
				},
				channel.settings.clone(),
				key,
				Redactor::new(secrets.iter().map(String::as_str)),
			)
			.map_err(|problem| problem.to_string())?,
		);
		// Its digest starts empty: the lines the outbox holds as queued are put back in it first
		*built = Some(Built {
			secrets,
			notifier: Arc::clone(&notifier),
			replayed: false,
			queued: Vec::new(),
		});

		Ok(notifier)
	}

	fn lock(&self) -> std::sync::MutexGuard<'_, Option<Built>> {
		self.built.lock().unwrap_or_else(PoisonError::into_inner)
	}

	fn unacked(&self) -> std::sync::MutexGuard<'_, Unacked> {
		self.unacked.lock().unwrap_or_else(PoisonError::into_inner)
	}

	/// Marks sent what ntfy took: notification `id` on its own, or with `digest` the digest that
	/// held `ids`. Noted first, so a marking that fails is tried again by the next pass.
	async fn ack(
		&self,
		ids: Vec<String>,
		digest: Option<LastDigest>,
	) -> Result<usize, ActionError> {
		{
			let mut unacked = self.unacked();
			match digest {
				Some(digest) => unacked.digests.push((digest, ids)),
				None => {
					for id in ids {
						if !unacked.ids.contains(&id) {
							unacked.ids.push(id);
						}
					}
				}
			}
		}

		self.settle().await
	}

	/// Marks sent every notification ntfy took that is not marked yet. A digest is kept as the
	/// last one sent in the same transaction that marks its lines, so a restart finds both or
	/// neither. How many it marked; an error leaves the rest for the next pass.
	async fn settle(&self) -> Result<usize, ActionError> {
		let (ids, digests) = {
			let unacked = self.unacked();
			(unacked.ids.clone(), unacked.digests.clone())
		};
		let mut marked = 0;

		for (digest, lines) in digests {
			self.kernel.mark_digest_sent(digest, lines.clone()).await?;
			marked += lines.len();
			self.unacked().digests.retain(|(kept, _)| *kept != digest);
		}

		if ids.is_empty() {
			return Ok(marked);
		}

		// All of them or none, and forgotten only then
		self.kernel.mark_notifications_sent(ids.clone()).await?;
		self.unacked().ids.retain(|id| !ids.contains(id));

		Ok(marked + ids.len())
	}

	/// Whether a line of `incident` waits in the digest now.
	fn holds(&self, incident: &str) -> bool {
		self.lock()
			.as_ref()
			.is_some_and(|built| built.queued.iter().any(|(_, queued)| queued == incident))
	}

	/// Notes that notification `id`'s line, of `incident`, waits in the digest.
	fn hold(&self, id: &str, incident: &str) {
		if let Some(built) = self.lock().as_mut()
			&& !built.queued.iter().any(|(held, _)| held == id)
		{
			built.queued.push((id.to_owned(), incident.to_owned()));
		}
	}

	/// Runs `work` until it ends or the engine begins to stop. The stop is looked at first, so
	/// once it fired no try starts, and a send already on its way has [`STOP_DRAIN`] to end; `None`
	/// when it did not.
	async fn unless_stopping<F: Future>(&self, work: F, stopping: &Stopping) -> Option<F::Output> {
		tokio::pin!(work);

		tokio::select! {
			biased;
			() = stopping.stopped() => {
				self.halt.set();
				tokio::time::timeout(STOP_DRAIN, work).await.ok()
			}
			done = &mut work => Some(done),
		}
	}

	/// Puts every line the outbox holds as queued in the digest of a notifier that starts
	/// afresh, page by page, once. A replay the stop cut short counts as not done.
	async fn replay(
		&self,
		notifier: &Notifier<NtfyTransport>,
		now: i64,
		stopping: &Stopping,
		pass: &mut Pass,
	) -> Result<bool, ActionError> {
		if self.lock().as_ref().is_none_or(|built| built.replayed) {
			return Ok(true);
		}

		// The digests it starts with come after the last one sent, before or since a restart
		if let Some(last) = self.kernel.last_digest().await? {
			notifier.resume_digest(last);
		}

		let mut after = String::new();

		loop {
			if stopping.is_stopping() {
				return Ok(false);
			}

			let page = self.kernel.queued_notifications(&after).await?;

			for unsent in page.notifications {
				if stopping.is_stopping() {
					return Ok(false);
				}

				let Some(event) = event(&unsent) else {
					self.kernel.mark_notification_sent(&unsent.id).await?;
					pass.settled += 1;
					continue;
				};

				// A line for the digest is never sent on its own. It keeps the digest it was
				// meant for
				let queued = unsent.queued_at.map_or(now, |at| (at / 1000).min(now));

				if matches!(
					notifier.notify(&event, queued).await,
					Outcome::QueuedForDigest | Outcome::Deduplicated
				) {
					self.hold(&unsent.id, event.incident.as_str());
					pass.queued += 1;
				}
			}

			match page.next {
				Some(next) => after = next,
				None => break,
			}
		}

		if let Some(built) = self.lock().as_mut() {
			built.replayed = true;
		}

		Ok(true)
	}

	/// Sends the digest if it is due, and marks sent what it held once ntfy took it.
	async fn digest(
		&self,
		notifier: &Notifier<NtfyTransport>,
		now: i64,
		stopping: &Stopping,
		pass: &mut Pass,
	) -> Result<(), ActionError> {
		let Some(digest) = self
			.unless_stopping(notifier.flush_digest(now), stopping)
			.await
		else {
			return Ok(());
		};
		pass.digest = digest;

		if digest == Some(Outcome::Sent) {
			// The digest's lines leave it now: ntfy took them, and a marking that fails is
			// tried again before anything else
			let sent: Vec<String> = self
				.lock()
				.as_mut()
				.map_or_default(|built| built.queued.drain(..).map(|(id, _)| id).collect());
			let count = sent.len();

			self.ack(sent, notifier.last_digest()).await?;
			pass.digested += count;
		}

		Ok(())
	}

	/// Hands every due notification of the outbox to the notifier at `now` (Unix seconds), then
	/// sends the digest if it is due. Does nothing while notifications are off or no ntfy app is
	/// configured, and starts nothing more once `stopping` fires.
	///
	/// # Errors
	///
	/// When the outbox can't be read or written.
	pub async fn pass(&self, now: i64, stopping: &Stopping) -> Result<Pass, ActionError> {
		let mut pass = Pass::default();

		let Some(channel) = &self.channel else {
			return Ok(pass);
		};

		if self.apps.ntfy().is_none() || stopping.is_stopping() {
			return Ok(pass);
		}

		// What ntfy took on an earlier pass is marked first, so none of it goes out again
		pass.acked = self.settle().await?;

		self.halt.watch(stopping);
		let notifier = self.notifier(channel).map_err(ActionError::Invalid)?;

		if !self.replay(&notifier, now, stopping, &mut pass).await? {
			return Ok(pass);
		}

		let mut failures = 0;

		for unsent in self.kernel.unsent_notifications(PASS_MAX).await? {
			if stopping.is_stopping() {
				return Ok(pass);
			}

			let Some(event) = event(&unsent) else {
				self.kernel.mark_notification_sent(&unsent.id).await?;
				pass.settled += 1;
				continue;
			};
			let incident = event.incident.as_str();
			let digested = event.route() == Route::Digest;
			let Some(outcome) = self
				.unless_stopping(notifier.notify(&event, now), stopping)
				.await
			else {
				return Ok(pass);
			};

			match outcome {
				// Its line waits in the digest, or joins one of the same incident that does
				Outcome::QueuedForDigest | Outcome::Deduplicated
					if digested
						&& (outcome == Outcome::QueuedForDigest || self.holds(incident)) =>
				{
					self.kernel.mark_notification_queued(&unsent.id).await?;
					self.hold(&unsent.id, incident);
					pass.queued += 1;
				}
				Outcome::Sent | Outcome::Deduplicated | Outcome::QueuedForDigest => {
					self.ack(vec![unsent.id.clone()], None).await?;
					pass.handed += 1;
					failures = 0;
				}
				Outcome::RateLimited => pass.waiting += 1,
				// Cut short by the stop, it was not refused: it is tried again as it was
				Outcome::Failed if stopping.is_stopping() => {
					pass.waiting += 1;
					return Ok(pass);
				}
				Outcome::Failed => {
					self.kernel.defer_notification(&unsent.id).await?;
					pass.waiting += 1;
					failures += 1;

					if failures >= FAILURES_MAX {
						break;
					}
				}
			}
		}

		if !stopping.is_stopping() {
			self.digest(&notifier, now, stopping, &mut pass).await?;
		}

		Ok(pass)
	}
}

#[cfg(test)]
mod tests;
