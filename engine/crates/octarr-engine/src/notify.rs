//! What the owner hears of on the phone: the action kernel's outbox of decision notifications,
//! through the notifier (`octarr_core::notify`), to the configured ntfy app.
//!
//! The kernel keeps every notification it owes in its outbox until a channel takes it. Each pass
//! of [`NOTIFY_JOB`] hands the due ones to the notifier, which decides whether one goes out now,
//! waits for the digest or was told already, scrubs it and checks it once more; the ntfy tentacle
//! publishes what goes out. A notification is marked sent once the notifier has it. One it could
//! not deliver, or held back under the flood cap, stays in the outbox for a later pass.
//!
//! A decision's answers keep the kernel's own links: each opens the page where the owner, signed
//! in, confirms the answer, and only the answers that destroy nothing get one.
//!
//! Nothing here writes to an app. A published message is ntfy's notify class, which takes no write
//! permit. With no topic, no public origin or no ntfy app, nothing is sent and the outbox keeps
//! what it holds until they are there.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use octarr_core::actions::{
	ActionError, Choice as KernelChoice, Class, DecisionStatus, Kernel, ONE_TAP_PAGE, Unsent,
};
use octarr_core::config::{Config, Notify, PublicOrigin};
use octarr_core::db::unix_ms;
use octarr_core::jobs::{CORE_OWNER, Job, JobError};
use octarr_core::log;
use octarr_core::notify::{
	ANSWER_PAGE, ActionClass, AnswerPage, BaseUrl, ButtonKind, Category, Choice, Decision,
	DigestSchedule, Effect, Event, IncidentKey, LocalOffset, Notification, Notifier,
	NotifyTransport, Outcome, Priority, Redactor, Reminder, Settings, Signal, TapKey,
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

/// Publishes through the ntfy app the registry has now.
pub struct NtfyTransport {
	apps: Arc<AppRegistry>,
	topic: ntfy::Topic,
}

impl NotifyTransport for NtfyTransport {
	fn send<'a>(
		&'a self,
		notification: &'a Notification,
	) -> BoxFuture<'a, Result<(), TransportError>> {
		Box::pin(async move {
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
	/// Handed to the notifier: sent, told before, or a line for the digest.
	pub handed: usize,
	/// About a decision no longer open: marked sent, and nothing sent.
	pub settled: usize,
	/// Not delivered, or held back by the flood cap: left for a later pass.
	pub waiting: usize,
	/// What became of the digest, when it was due.
	pub digest: Option<Outcome>,
}

/// The notifier, and the secrets its redactor was built with.
struct Built {
	secrets: Vec<String>,
	notifier: Arc<Notifier<NtfyTransport>>,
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
		})
	}

	/// The job that drains the outbox every half minute.
	pub fn job(outbox: &Arc<Self>) -> Job {
		let outbox = Arc::clone(outbox);

		Job::new(CORE_OWNER, NOTIFY_JOB, NOTIFY_EVERY, move |_| {
			let outbox = Arc::clone(&outbox);

			async move {
				outbox
					.pass(unix_ms() / 1000)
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

		let mut built = self.built.lock().unwrap_or_else(PoisonError::into_inner);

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
				},
				channel.settings.clone(),
				key,
				Redactor::new(secrets.iter().map(String::as_str)),
			)
			.map_err(|problem| problem.to_string())?,
		);
		*built = Some(Built {
			secrets,
			notifier: Arc::clone(&notifier),
		});

		Ok(notifier)
	}

	/// Hands every due notification of the outbox to the notifier at `now` (Unix seconds), then
	/// sends the digest if it is due. Does nothing while notifications are off or no ntfy app is
	/// configured.
	///
	/// # Errors
	///
	/// When the outbox can't be read or written.
	pub async fn pass(&self, now: i64) -> Result<Pass, ActionError> {
		let mut pass = Pass::default();

		let Some(channel) = &self.channel else {
			return Ok(pass);
		};

		if self.apps.ntfy().is_none() {
			return Ok(pass);
		}

		let notifier = self.notifier(channel).map_err(ActionError::Invalid)?;
		let mut failures = 0;

		for unsent in self.kernel.unsent_notifications(PASS_MAX).await? {
			let Some(event) = event(&unsent) else {
				self.kernel.mark_notification_sent(&unsent.id).await?;
				pass.settled += 1;
				continue;
			};

			match notifier.notify(&event, now).await {
				Outcome::Sent | Outcome::Deduplicated | Outcome::QueuedForDigest => {
					self.kernel.mark_notification_sent(&unsent.id).await?;
					pass.handed += 1;
					failures = 0;
				}
				Outcome::RateLimited => pass.waiting += 1,
				Outcome::Failed => {
					pass.waiting += 1;
					failures += 1;

					if failures >= FAILURES_MAX {
						break;
					}
				}
			}
		}

		pass.digest = notifier.flush_digest(now).await;
		Ok(pass)
	}
}

#[cfg(test)]
mod tests;
