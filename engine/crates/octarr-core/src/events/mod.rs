//! What changed: a bus anything in the engine tells, and the stream that tells the pages.
//!
//! # Publishing
//!
//! A part of the engine that changed something says which topics it touched, and nothing else:
//!
//! ```
//! # async fn example() {
//! use octarr_core::events::Events;
//!
//! let events = Events::new(0);
//! events.publish(["downloads", "healer.incidents"]);
//! # }
//! ```
//!
//! A topic is dot-separated lower-case words (`healer.incidents`): each word a letter, then
//! letters, digits or dashes, the whole at most 64 characters. A page that listens to `healer`
//! hears `healer.incidents` too. A topic that breaks the rule is dropped with a log line: it is a
//! mistake in the code that published it, and the publisher is never the one to pay for it.
//!
//! Publishing never blocks and never fails. Every publish takes the next value of one growing
//! `version`. Publishes within [`COALESCE`] of the first leave as one [`Change`]: the union of
//! their topics and the version of the last.
//!
//! # The version
//!
//! It starts at boot from [`boot_version`]: the number of boots the database has seen, times
//! 2^32. So a page rendered before a restart never sees a smaller version from the engine after
//! it, whatever the clock did in between, and a boot has room for four billion publishes before
//! it would reach the next one's start. The largest version stays below 2^53, so JavaScript reads
//! it exactly, for two million boots.
//!
//! # The stream
//!
//! `GET /api/v1/events` ([`Streams`]) is server-sent events: a `hello` with the version when it
//! opens, a `change` per [`Change`], and a `: ping` comment as the heartbeat. Its rules are in
//! [`Streams`]'s documentation.
//!
//! # Watching
//!
//! A stream opened as `/api/v1/events?watch=<topic>` counts as a watcher of the service that owns
//! the topic for as long as it is open ([`Watches`]). A service that asks an app for news only
//! while someone looks reads that count, and the count drops the moment the stream ends.

mod stream;
#[cfg(test)]
mod tests;
mod watching;

use std::collections::BTreeSet;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use tokio::sync::{broadcast, watch};

use crate::db::{Database, DbError};
use crate::log;

pub use self::stream::{
	DEFAULT_MAX_STREAMS, HEARTBEAT, PER_PRINCIPAL, QUEUE, RETRY_AFTER_SECONDS, STREAM_PATH,
	StreamMetrics, Streams,
};
pub use self::watching::{WATCHES_PER_STREAM, Watch, Watches, watched_topics};

/// How long the bus gathers publishes into one change, from the first of them. Long enough that
/// a burst of writes (a sync that touches a hundred rows) reaches the pages as one fetch, short
/// enough that nobody waits for it.
pub const COALESCE: Duration = Duration::from_millis(150);

/// A session opened or ended.
pub const SESSIONS: &str = "core.sessions";
/// A job's run finished.
pub const JOBS: &str = "core.jobs";
/// An API token was made, revoked or removed.
pub const TOKENS: &str = "core.tokens";
/// The apps changed: a configuration ran or was turned down, or a probe of them ended.
pub const APPS: &str = "core.apps";
/// What the events page publishes on request, to see the stream at work.
pub const TEST: &str = "core.test";

/// The longest topic.
const TOPIC_MAX: usize = 64;

/// Changes a stream may fall behind the bus before it is closed. A stream's own queue
/// ([`QUEUE`]) is smaller, so this is only reached by a stream whose task did not run at all.
const BACKLOG: usize = 64;

/// The bits a boot's count is shifted by: the room each boot has for publishes.
const BOOT_SHIFT: u32 = 32;

/// The setting that counts the boots.
const BOOTS_KEY: &str = "core.events.boots";

/// Whether `text` is a topic: dot-separated words, each a lower-case letter, then lower-case
/// letters, digits or dashes.
#[must_use]
pub fn is_topic(text: &str) -> bool {
	!text.is_empty()
		&& text.len() <= TOPIC_MAX
		&& text.split('.').all(|word| {
			let mut characters = word.bytes();

			characters
				.next()
				.is_some_and(|first| first.is_ascii_lowercase())
				&& characters.all(|character| {
					character.is_ascii_lowercase()
						|| character.is_ascii_digit()
						|| character == b'-'
				})
		})
}

/// What leaves the bus: the topics that changed since the last change, and the version the last
/// of their publishes took.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
	/// Sorted, each once.
	pub topics: Vec<String>,
	pub version: u64,
}

impl Change {
	/// The change as the stream's `data:` line has it: `{"topics":[…],"version":n}`.
	#[must_use]
	pub fn to_json(&self) -> String {
		serde_json::json!({ "topics": self.topics, "version": self.version }).to_string()
	}
}

#[derive(Debug, Default)]
struct Pending {
	topics: BTreeSet<String>,
	/// A flush is on its way.
	scheduled: bool,
}

#[derive(Debug)]
struct Shared {
	version: AtomicU64,
	pending: Mutex<Pending>,
	changes: broadcast::Sender<Change>,
	closed: watch::Sender<bool>,
	watches: Watches,
}

impl Shared {
	fn pending(&self) -> MutexGuard<'_, Pending> {
		// A poisoned lock only means a publisher panicked mid-insert; the set is still a set
		self.pending.lock().unwrap_or_else(PoisonError::into_inner)
	}

	/// Sends what gathered, as one change.
	fn flush(&self) {
		let mut pending = self.pending();
		pending.scheduled = false;

		if pending.topics.is_empty() {
			return;
		}

		let change = Change {
			topics: std::mem::take(&mut pending.topics).into_iter().collect(),
			// Read under the lock the publishers bump it under: no publish of these topics is
			// newer than this
			version: self.version.load(Ordering::Acquire),
		};

		// Sent under the same lock, which a send never waits on: two flushes can't overtake each
		// other on the way out, so a listener never hears a version go back. Nobody listening is
		// no failure: the change is for whoever is
		let _ = self.changes.send(change);
	}
}

/// The bus. Clone it freely: every clone is the same bus.
#[derive(Clone)]
pub struct Events {
	shared: Arc<Shared>,
}

impl fmt::Debug for Events {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Events")
			.field("version", &self.version())
			.finish_non_exhaustive()
	}
}

/// A listener of the bus: the changes from the moment it subscribed, and the version then.
#[derive(Debug)]
pub struct Subscription {
	pub changes: broadcast::Receiver<Change>,
	/// The version when it subscribed. The changes come with growing versions. One may carry this
	/// version or an older one, when its publishes were still gathering as it subscribed: what it
	/// says is already counted here, and [`Subscription::next`] passes it by.
	pub version: u64,
}

impl Subscription {
	/// The next change newer than the version it subscribed at.
	pub async fn next(&mut self) -> Result<Change, broadcast::error::RecvError> {
		loop {
			let change = self.changes.recv().await?;

			if change.version > self.version {
				return Ok(change);
			}
		}
	}
}

impl Events {
	/// A bus whose version starts at `start` ([`boot_version`] in the engine).
	#[must_use]
	pub fn new(start: u64) -> Self {
		let (changes, _) = broadcast::channel(BACKLOG);
		let (closed, _) = watch::channel(false);

		Self {
			shared: Arc::new(Shared {
				version: AtomicU64::new(start),
				pending: Mutex::new(Pending::default()),
				changes,
				closed,
				watches: Watches::default(),
			}),
		}
	}

	/// The version of the last publish.
	#[must_use]
	pub fn version(&self) -> u64 {
		self.shared.version.load(Ordering::Acquire)
	}

	/// Says these topics changed. Never blocks and never fails; a topic that breaks the rule of
	/// [`is_topic`] is dropped with a log line.
	pub fn publish<'a>(&self, topics: impl IntoIterator<Item = &'a str>) {
		let schedule = {
			let mut pending = self.shared.pending();
			let mut any = false;

			for topic in topics {
				if is_topic(topic) {
					pending.topics.insert(topic.to_owned());
					any = true;
				} else {
					log::warn(format_args!(
						"events: dropped a topic that is not one: {topic:?}"
					));
				}
			}

			if !any {
				return;
			}

			self.shared.version.fetch_add(1, Ordering::AcqRel);

			!std::mem::replace(&mut pending.scheduled, true)
		};

		if schedule {
			self.schedule();
		}
	}

	/// Sends what gathered once [`COALESCE`] has passed. Outside a runtime (a tool, a test without
	/// one) there is nothing to wait on, and it leaves at once.
	fn schedule(&self) {
		let Ok(runtime) = tokio::runtime::Handle::try_current() else {
			self.shared.flush();
			return;
		};
		let shared: Weak<Shared> = Arc::downgrade(&self.shared);

		runtime.spawn(async move {
			tokio::time::sleep(COALESCE).await;

			if let Some(shared) = shared.upgrade() {
				shared.flush();
			}
		});
	}

	/// Who watches what: the streams that named the topics their page shows
	/// ([`Watches`]).
	#[must_use]
	pub fn watches(&self) -> &Watches {
		&self.shared.watches
	}

	/// Listens from now on.
	#[must_use]
	pub fn subscribe(&self) -> Subscription {
		// Under the lock changes leave by: no change can leave between the two, so every change
		// after this one is heard, and its version is above the one read here unless it only
		// carries publishes this version counts already
		let _pending = self.shared.pending();
		let changes = self.shared.changes.subscribe();

		Subscription {
			changes,
			version: self.version(),
		}
	}

	/// Ends every stream and refuses new ones: the engine is shutting down. Publishing still works,
	/// for the parts that close after.
	pub fn close(&self) {
		self.shared.closed.send_replace(true);
	}

	/// Whether [`close`](Self::close) was called.
	#[must_use]
	pub fn is_closed(&self) -> bool {
		*self.shared.closed.borrow()
	}

	/// Ends when [`close`](Self::close) is called.
	pub async fn closed(&self) {
		let mut closed = self.shared.closed.subscribe();
		let _ = closed.wait_for(|closed| *closed).await;
	}
}

/// Counts this boot in the database and returns where its version starts: above every earlier
/// boot's, whatever the clock says.
pub async fn boot_version(db: &Database) -> Result<u64, DbError> {
	let boots = db
		.write(|tx| {
			let previous: Option<String> = tx
				.query_row(
					"SELECT value FROM settings WHERE key = ?1",
					[BOOTS_KEY],
					|row| row.get(0),
				)
				.map(Some)
				.or_else(|error| match error {
					rusqlite::Error::QueryReturnedNoRows => Ok(None),
					other => Err(other),
				})?;
			// A value no octarr wrote counts as none: the version only has to grow from here
			let boots = previous
				.and_then(|value| value.parse::<u64>().ok())
				.unwrap_or(0)
				.saturating_add(1);

			tx.execute(
				"INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3)
				 ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
				rusqlite::params![BOOTS_KEY, boots.to_string(), crate::db::unix_ms()],
			)?;

			Ok::<_, DbError>(boots)
		})
		.await?;

	Ok(boots.saturating_mul(1 << BOOT_SHIFT))
}
