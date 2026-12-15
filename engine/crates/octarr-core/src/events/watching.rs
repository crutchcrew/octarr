//! Who is watching: the streams that said which topics their page shows.
//!
//! A page names what it watches when it opens the stream (`/api/v1/events?watch=downloads`). Once
//! the stream is let in, it holds one [`Watch`] per owner its topics name (the topic's first word,
//! the id of a service), as long as it is open. The owner reads how many streams watch it with
//! [`Watches::watching`], and which of its topics they named with [`Watches::topics`]. That is how
//! a service asks an app for news only while someone looks, and stops the moment the last page
//! closes.
//!
//! Only an owner the head admits ([`Watches::admit`]: a service that is registered and on) is
//! counted. Any other name is dropped without a word: the stream answers the same either way, so
//! it tells nobody which services exist or are on.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};

use tokio::sync::watch;

use super::is_topic;

/// The most topics one stream may watch. More are ignored: a page shows a few things, and each
/// name a stranger can make up is an entry here.
pub const WATCHES_PER_STREAM: usize = 4;

/// Which owners may be watched.
type Admit = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// One owner's watchers: how many streams, and how many of them named each topic.
struct Owner {
	count: watch::Sender<usize>,
	topics: BTreeMap<String, usize>,
}

/// Owners whose count nobody holds or reads are forgotten, so this only stays as large as what is
/// watched and listened to now.
#[derive(Clone, Default)]
pub struct Watches {
	by: Arc<Mutex<HashMap<String, Owner>>>,
	/// `None` until the head says which owners there are: nothing is counted before.
	admit: Arc<RwLock<Option<Admit>>>,
}

impl fmt::Debug for Watches {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Watches")
			.field("owners", &self.lock().len())
			.finish_non_exhaustive()
	}
}

/// The owner of a topic: its first word, the id of the service it belongs to.
fn owner(topic: &str) -> &str {
	topic.split('.').next().unwrap_or(topic)
}

impl Watches {
	fn lock(&self) -> MutexGuard<'_, HashMap<String, Owner>> {
		// A poisoned lock only means a holder panicked between two plain updates
		self.by.lock().unwrap_or_else(PoisonError::into_inner)
	}

	/// Runs `work` on `owner`'s entry under the lock a [`Watch`] is dropped under, so it never
	/// meets an entry that was just forgotten.
	fn with<T>(&self, owner: &str, work: impl FnOnce(&mut Owner) -> T) -> T {
		let mut by = self.lock();
		let entry = by.entry(owner.to_owned()).or_insert_with(|| Owner {
			count: watch::channel(0).0,
			topics: BTreeMap::new(),
		});

		work(entry)
	}

	/// Counts only the owners `admit` says yes to from now on. The head asks whether a service of
	/// that id is registered and on.
	pub fn admit(&self, admit: impl Fn(&str) -> bool + Send + Sync + 'static) {
		*self.admit.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(admit));
	}

	fn admits(&self, owner: &str) -> bool {
		self.admit
			.read()
			.unwrap_or_else(PoisonError::into_inner)
			.as_ref()
			.is_some_and(|admit| admit(owner))
	}

	/// Counts one more watcher of each admitted owner `topics` name, once per owner however many
	/// of its topics are named, until the [`Watch`]es are dropped. What is not a topic, and an
	/// owner that is not admitted, is left out.
	#[must_use]
	pub fn hold(&self, topics: &[String]) -> Vec<Watch> {
		let mut by_owner: BTreeMap<&str, Vec<String>> = BTreeMap::new();

		for topic in topics.iter().filter(|topic| is_topic(topic)) {
			let named = by_owner.entry(owner(topic)).or_default();

			if !named.contains(topic) {
				named.push(topic.clone());
			}
		}

		by_owner
			.into_iter()
			.filter(|(owner, _)| self.admits(owner))
			.map(|(owner, topics)| {
				let sender = self.with(owner, |entry| {
					for topic in &topics {
						*entry.topics.entry(topic.clone()).or_default() += 1;
					}

					entry
						.count
						.send_modify(|count| *count = count.saturating_add(1));
					entry.count.clone()
				});

				Watch {
					watches: self.clone(),
					owner: owner.to_owned(),
					topics,
					sender,
				}
			})
			.collect()
	}

	/// How many watch `owner` now, and every change of it from here on.
	#[must_use]
	pub fn watching(&self, owner: &str) -> watch::Receiver<usize> {
		self.with(owner, |entry| entry.count.subscribe())
	}

	/// How many watch `owner` now.
	#[must_use]
	pub fn count(&self, owner: &str) -> usize {
		self.lock()
			.get(owner)
			.map_or(0, |entry| *entry.count.borrow())
	}

	/// The topics of `owner` that a stream open now named, each once, in order.
	#[must_use]
	pub fn topics(&self, owner: &str) -> Vec<String> {
		self.lock()
			.get(owner)
			.map_or_default(|entry| entry.topics.keys().cloned().collect())
	}
}

/// One stream's watch of one owner, counted until it is dropped.
pub struct Watch {
	watches: Watches,
	owner: String,
	topics: Vec<String>,
	sender: watch::Sender<usize>,
}

impl fmt::Debug for Watch {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Watch")
			.field("owner", &self.owner)
			.field("topics", &self.topics)
			.finish_non_exhaustive()
	}
}

impl Drop for Watch {
	fn drop(&mut self) {
		let mut by = self.watches.lock();

		if let Some(entry) = by.get_mut(&self.owner) {
			for topic in &self.topics {
				if let Some(held) = entry.topics.get_mut(topic) {
					*held = held.saturating_sub(1);

					if *held == 0 {
						entry.topics.remove(topic);
					}
				}
			}
		}

		self.sender
			.send_modify(|count| *count = count.saturating_sub(1));

		// Under the lock a new holder or listener would take it under: nobody gets a sender
		// that is no longer in the map
		if *self.sender.borrow() == 0 && self.sender.receiver_count() == 0 {
			by.remove(&self.owner);
		}
	}
}

/// The topics a stream's query names in `watch=` pairs, at most [`WATCHES_PER_STREAM`], each
/// once.
#[must_use]
pub fn watched_topics(query: Option<&str>) -> Vec<String> {
	let mut topics: Vec<String> = Vec::new();

	for (key, value) in url::form_urlencoded::parse(query.unwrap_or("").as_bytes()) {
		if key == "watch" && is_topic(&value) && !topics.iter().any(|topic| *topic == value) {
			topics.push(value.into_owned());

			if topics.len() == WATCHES_PER_STREAM {
				break;
			}
		}
	}

	topics
}
