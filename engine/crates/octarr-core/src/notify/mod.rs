//! Notifications: what the owner hears of, when, and what they can answer from the phone.
//!
//! A service reports an [`Event`] about an incident on every pass that sees it. The [`Notifier`]
//! decides what reaches the phone:
//!
//! - **Now or in the digest.** Anything that waits for an answer, escalates, or says octarr or an
//!   app is down goes out at once. What was fixed, what waits on the world, unknown messages and
//!   stopgaps wait for the digest, which goes out at a set local hour ([`DigestSchedule`]).
//! - **Once per incident.** The same incident seen again is not news, and neither is one that
//!   closes and opens again within the cooldown. A step up to a higher level, a decision the
//!   incident did not ask before, and each reminder of an open decision are. Every message about
//!   one incident carries the same sequence id, so a later one replaces the earlier on the phone.
//! - **A flood cap.** At most so many messages an hour. When many things break at once, what
//!   does not fit goes in the digest instead of the pocket.
//! - **Nothing that leaks.** Every text is scrubbed of the configured secrets and of anything
//!   shaped like a credential ([`Redactor`]), and the finished message is checked again
//!   just ahead of the transport ([`Notification::discloses`]). The notifier logs outcomes, never
//!   text.
//! - **One tap only for what destroys nothing.** A decision whose answers all leave data and
//!   library files in place, and whose class does not need the owner, gets a button per answer
//!   that posts a signed, single-use link. Anything else gets one button, which opens its page.
//!   Nothing but a [`OneTap`] builds a button that acts or signs a link, and nothing but
//!   [`Decision::one_tap`] builds a `OneTap`; the notifier checks again before it sends.
//! - **Nothing lost to a cancelled send.** A message about to go out holds a reservation in the
//!   ledger, and a digest holds its lines. Dropped before it is delivered, either puts back what
//!   it took, and only what it took: a later message is never undone by an earlier failure.
//!
//! The notifier does not speak to ntfy itself: it takes a [`NotifyTransport`].

mod digest;
mod event;
mod ledger;
mod link;
mod message;
mod redact;
#[cfg(test)]
mod tests;
mod transport;

use std::fmt;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

pub use digest::{DigestSchedule, FixedOffset, LINES_MAX, LastDigest, LocalOffset};
pub use event::{
	ActionClass, AnswerPage, Category, Choice, Decision, Effect, Event, IncidentKey, OneTap,
	Reminder, Route, Signal,
};
pub use link::{
	ANSWER_PAGE, BaseUrl, CLOCK_SLACK, DECISIONS_PAGE, DERIVE_SECRET_MIN, NONCE_BYTES,
	TAP_LIFETIME_MAX, TAP_LIFETIME_MIN, Tap, TapError, TapKey, verify,
};
pub use message::{
	BODY_MAX, BUTTONS_MAX, Button, ButtonKind, DIGEST_BODY_MAX, LABEL_MAX, Notification, Priority,
	TITLE_MAX, cap, sequence_id, settle,
};
pub use redact::{INPUT_MAX, MASK, Redactor};
pub use transport::{NotifyTransport, TransportError};

use digest::{Pending, Queued, Taken};
use ledger::{Ledger, Verdict};
use message::Context;

use crate::log;

/// The longest cooldown, in seconds: thirty days.
const COOLDOWN_MAX: i64 = 30 * 24 * 60 * 60;

/// The most retries of one send.
const RETRIES_MAX: u32 = 10;

/// The longest wait between two tries.
const BACKOFF_MAX: Duration = Duration::from_hours(1);

/// Why a notification setting or part was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotifyError {
	/// A value octarr would not send or could not point at.
	Invalid(&'static str),
	/// The system had no randomness for a key or a one-tap link.
	Random,
}

impl fmt::Display for NotifyError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Invalid(why) => f.write_str(why),
			Self::Random => f.write_str("no randomness for a one-tap key or link"),
		}
	}
}

impl std::error::Error for NotifyError {}

/// What became of one event, or of one digest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Outcome {
	/// Delivered.
	Sent,
	/// The owner has heard of this already: nothing was sent.
	Deduplicated,
	/// A line in the next digest.
	QueuedForDigest,
	/// The flood cap held it back. It waits in the digest, and a later pass may send it.
	RateLimited,
	/// Not delivered after every try, or refused as unsafe. A later pass sends it again.
	Failed,
}

/// How the notifier behaves.
#[derive(Debug, Clone)]
pub struct Settings {
	/// octarr's public address, which every link points under.
	pub base_url: BaseUrl,
	/// How long after its end an incident that opens again is still the same one.
	pub cooldown: Duration,
	/// The most messages of their own in any hour.
	pub flood_cap: u32,
	/// How many times a failed send is tried again.
	pub retries: u32,
	/// The wait before the first retry, doubled for each one after.
	pub backoff: Duration,
	/// The longest wait between two tries.
	pub backoff_max: Duration,
	/// When the digest goes out.
	pub digest: DigestSchedule,
	/// How long a one-tap link works: 5 minutes to 30 days.
	pub tap_lifetime: Duration,
	/// The most incidents remembered for deduplication once they are over. An incident still
	/// open is remembered past this, until it ends.
	pub incidents_max: usize,
}

impl Settings {
	/// The defaults, pointing at `base_url`: a six-hour cooldown, twenty messages an hour,
	/// three retries from two seconds up to a minute, a daily digest at 09:00 UTC, and one-tap
	/// links that work for three days.
	#[must_use]
	pub fn new(base_url: BaseUrl) -> Self {
		Self {
			base_url,
			cooldown: Duration::from_hours(6),
			flood_cap: 20,
			retries: 3,
			backoff: Duration::from_secs(2),
			backoff_max: Duration::from_secs(60),
			digest: DigestSchedule::default(),
			tap_lifetime: Duration::from_hours(72),
			incidents_max: 10_000,
		}
	}

	/// Checks every bound.
	///
	/// # Errors
	///
	/// [`NotifyError::Invalid`] for a link lifetime outside 5 minutes to 30 days, a cooldown
	/// over 30 days, a flood cap or an incident bound of zero, more than 10 retries, or a
	/// backoff that is zero, longer than its cap, or capped above an hour.
	pub fn validate(&self) -> Result<(), NotifyError> {
		if !(TAP_LIFETIME_MIN..=TAP_LIFETIME_MAX).contains(&seconds(self.tap_lifetime)) {
			return Err(NotifyError::Invalid(
				"a one-tap link lives 5 minutes to 30 days",
			));
		}

		if seconds(self.cooldown) > COOLDOWN_MAX {
			return Err(NotifyError::Invalid("the cooldown is at most 30 days"));
		}

		if self.flood_cap == 0 || self.incidents_max == 0 {
			return Err(NotifyError::Invalid(
				"the flood cap and the incident bound are at least 1",
			));
		}

		if self.retries > RETRIES_MAX {
			return Err(NotifyError::Invalid("a send is retried at most 10 times"));
		}

		if self.backoff.is_zero()
			|| self.backoff > self.backoff_max
			|| self.backoff_max > BACKOFF_MAX
		{
			return Err(NotifyError::Invalid(
				"the backoff is above zero, within its cap, and the cap within an hour",
			));
		}

		Ok(())
	}
}

/// Seconds in `duration`, as the ledger counts them.
fn seconds(duration: Duration) -> i64 {
	i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}

/// What the notifier keeps between calls.
#[derive(Debug)]
struct State {
	ledger: Ledger,
	pending: Pending,
}

/// Decides what reaches the owner, and sends it through a [`NotifyTransport`].
pub struct Notifier<T> {
	transport: T,
	settings: Settings,
	key: TapKey,
	redactor: Redactor,
	state: Mutex<State>,
}

/// Prints the shape of the settings: the base URL and the secrets stay out.
impl<T> fmt::Debug for Notifier<T> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Notifier")
			.field("settings", &self.settings)
			.field("redactor", &self.redactor)
			.finish_non_exhaustive()
	}
}

/// A message's claim in the ledger while it is out. Committed, what it claimed is told.
/// Dropped before that, by a failure or by the send being cancelled, it takes back its claim
/// and its count under the flood cap, and nothing told changes.
struct Reservation<'a, T> {
	notifier: &'a Notifier<T>,
	incident: IncidentKey,
	id: u64,
	armed: bool,
}

impl<T> Reservation<'_, T> {
	/// The message went out: what it claimed is told.
	fn commit(mut self) {
		self.armed = false;
		let mut state = self.notifier.lock();
		state.ledger.commit(self.id);
		state.pending.forget_held(&self.incident);
	}
}

impl<T> Drop for Reservation<'_, T> {
	fn drop(&mut self) {
		if self.armed {
			self.notifier.lock().ledger.release(self.id);
		}
	}
}

/// A digest's lines while it is out. Dropped before it is marked sent, it puts them back.
struct DigestOut<'a, T> {
	notifier: &'a Notifier<T>,
	taken: Option<Taken>,
}

impl<T> DigestOut<'_, T> {
	/// The digest went out: its lines are gone and its slot is spent.
	fn sent(mut self) {
		if let Some(taken) = self.taken.take() {
			let mut state = self.notifier.lock();
			state
				.pending
				.sent(taken.due, &self.notifier.settings.digest);
		}
	}
}

impl<T> Drop for DigestOut<'_, T> {
	fn drop(&mut self) {
		if let Some(taken) = self.taken.take() {
			self.notifier.lock().pending.restore(taken);
		}
	}
}

/// What [`Notifier::notify`] does once it has looked at the ledger.
enum Plan<'a, T> {
	Done(Outcome),
	Send {
		notification: Box<Notification>,
		reservation: Reservation<'a, T>,
	},
}

impl<T> Notifier<T> {
	fn lock(&self) -> MutexGuard<'_, State> {
		self.state.lock().unwrap_or_else(PoisonError::into_inner)
	}

	/// The transport, for a test to look at what it carried.
	pub const fn transport(&self) -> &T {
		&self.transport
	}

	/// The redactor, for log lines about notifications.
	pub const fn redactor(&self) -> &Redactor {
		&self.redactor
	}

	/// When the next digest is due, in Unix seconds, if anything waits for it.
	pub fn digest_due(&self) -> Option<i64> {
		let state = self.lock();

		if state.pending.is_empty() {
			None
		} else {
			state.pending.due
		}
	}

	/// The last digest that went out, for the caller to keep across a restart.
	pub fn last_digest(&self) -> Option<LastDigest> {
		self.lock().pending.last()
	}

	/// Takes up the digests where `last`, kept from an earlier notifier, left them: the digest
	/// of its slot is not sent again, and the next one is named after it. Called before the
	/// lines of that notifier are queued again, so they are due after it.
	pub fn resume_digest(&self, last: LastDigest) {
		let mut state = self.lock();
		state.pending.resume(last, &self.settings.digest);
	}

	/// How many lines wait for the next digest.
	pub fn digest_lines(&self) -> usize {
		self.lock().pending.lines.len()
	}

	/// How many incidents it remembers.
	pub fn remembered(&self) -> usize {
		self.lock().ledger.len()
	}

	/// How many messages are on their way.
	pub fn in_flight(&self) -> usize {
		self.lock().ledger.in_flight()
	}
}

impl<T: NotifyTransport> Notifier<T> {
	/// A notifier that sends through `transport`, signs one-tap links with `key` and scrubs
	/// every text with `redactor`.
	///
	/// # Errors
	///
	/// [`NotifyError::Invalid`] for settings out of bounds ([`Settings::validate`]).
	pub fn new(
		transport: T,
		settings: Settings,
		key: TapKey,
		redactor: Redactor,
	) -> Result<Self, NotifyError> {
		settings.validate()?;

		let ledger = Ledger::new(
			seconds(settings.cooldown),
			usize::try_from(settings.flood_cap).unwrap_or(usize::MAX),
			settings.incidents_max,
		);

		Ok(Self {
			transport,
			settings,
			key,
			redactor,
			state: Mutex::new(State {
				ledger,
				pending: Pending::default(),
			}),
		})
	}

	fn context(&self, now: i64) -> Context<'_> {
		Context {
			base: &self.settings.base_url,
			key: &self.key,
			redactor: &self.redactor,
			now,
			tap_lifetime: seconds(self.settings.tap_lifetime),
		}
	}

	/// Tells the owner of `event` at `now` (Unix seconds), now, in the digest or not at all.
	///
	/// Dropping the future before it finishes leaves the ledger as if the message had never
	/// been tried, so a later pass sends it.
	pub async fn notify(&self, event: &Event, now: i64) -> Outcome {
		let (notification, reservation) = match self.plan(event, now) {
			Plan::Done(outcome) => return outcome,
			Plan::Send {
				notification,
				reservation,
			} => (notification, reservation),
		};

		if self.deliver(&notification).await {
			reservation.commit();
			Outcome::Sent
		} else {
			drop(reservation);
			Outcome::Failed
		}
	}

	/// Looks at the ledger and the flood cap, and settles what `event` comes to short of a send.
	fn plan(&self, event: &Event, now: i64) -> Plan<'_, T> {
		let mut state = self.lock();
		let verdict = state.ledger.judge(event, now);

		if verdict == Verdict::Repeat {
			state.ledger.note(event, verdict, now);
			return Plan::Done(Outcome::Deduplicated);
		}

		if event.route() == Route::Digest {
			state.ledger.note(event, verdict, now);
			let queued = state.pending.queue(
				&event.incident,
				event.category,
				self.line(event),
				false,
				now,
				&self.settings.digest,
			);

			return Plan::Done(match queued {
				Queued::Added => Outcome::QueuedForDigest,
				Queued::Updated => Outcome::Deduplicated,
			});
		}

		if !state.ledger.flood_allows(now) {
			// The owner still hears of it, in the digest. It is not marked as heard, so the
			// next pass sends it once the hour has room
			state.pending.queue(
				&event.incident,
				event.category,
				self.line(event),
				true,
				now,
				&self.settings.digest,
			);
			log::warn(format_args!("notify: held back by the flood cap"));

			return Plan::Done(Outcome::RateLimited);
		}

		let id = state.ledger.reserve(event, now);
		drop(state);

		Plan::Send {
			notification: Box::new(message::immediate(event, &self.context(now))),
			reservation: Reservation {
				notifier: self,
				incident: event.incident.clone(),
				id,
				armed: true,
			},
		}
	}

	/// The digest line for `event`, scrubbed and cut before it is stored.
	fn line(&self, event: &Event) -> String {
		let title = message::title_of(&self.redactor, event);
		let text = match event.signal {
			Signal::Resolved => format!("Resolved: {title}"),
			Signal::Escalated { level } => format!("Escalated to level {level}: {title}"),
			Signal::Reminder(_) => format!("Still open: {title}"),
			Signal::Opened => title,
		};

		settle(&self.redactor, &text, TITLE_MAX)
	}

	/// Sends the digest if it is due at `now`. `None` when it is not due or nothing waits.
	///
	/// Dropping the future before it finishes puts every line back for the next call.
	pub async fn flush_digest(&self, now: i64) -> Option<Outcome> {
		let (out, notification) = {
			let mut state = self.lock();

			if state.pending.is_empty() {
				state.pending.due = None;
				state.pending.unknown_by = None;
				return None;
			}

			if !state.pending.is_due(now) {
				return None;
			}

			// Sent early for an unknown message, the digest takes the slot of now
			let slot = state.pending.due.map_or(now, |due| due.min(now));
			let sequence = state.pending.name(slot);
			let taken = state.pending.take(slot);
			let notification = message::digest(
				&taken.lines,
				taken.dropped,
				self.settings.digest.name(),
				&sequence,
				&self.context(now),
			);

			(
				DigestOut {
					notifier: self,
					taken: Some(taken),
				},
				notification,
			)
		};

		if self.deliver(&notification).await {
			out.sent();
			Some(Outcome::Sent)
		} else {
			drop(out);
			Some(Outcome::Failed)
		}
	}

	/// Sends `notification`, trying again with a growing wait while the failure may pass.
	async fn deliver(&self, notification: &Notification) -> bool {
		if notification.discloses(&self.redactor, &self.settings.base_url) {
			log::error(format_args!(
				"notify: refused a message that failed the last check"
			));
			return false;
		}

		let tries = self.settings.retries.saturating_add(1);
		let mut wait = self.settings.backoff;

		for attempt in 1..=tries {
			match self.transport.send(notification).await {
				Ok(()) => return true,
				Err(TransportError::Permanent) => {
					log::warn(format_args!("notify: refused by ntfy tries={attempt}"));
					return false;
				}
				Err(TransportError::Retryable) if attempt < tries => {
					tokio::time::sleep(wait).await;
					wait = wait.saturating_mul(2).min(self.settings.backoff_max);
				}
				Err(TransportError::Retryable) => {}
			}
		}

		log::warn(format_args!("notify: not delivered tries={tries}"));
		false
	}
}
