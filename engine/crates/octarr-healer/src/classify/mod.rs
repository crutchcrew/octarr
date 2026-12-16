//! What the messages of Sonarr and Radarr mean, as pure logic.
//!
//! The apps explain themselves in text: a queue row carries status messages, a search result
//! carries the reasons each release was rejected, an import preview carries the reasons a file
//! was not imported, and the log says a few things nothing else does. [`classify`] reads such
//! messages and names what they are about. It reads no network, no disk and no clock, so the
//! same input always gives the same answer.
//!
//! - [`Message`] is the input: where the text was read, the text, and the typed reason when the
//!   app sent one. [`Origin`] says which app spoke and at which version, and [`Facts`] carries
//!   what is known about the item, for the messages that mean one thing with a file and another
//!   without.
//! - A [`Finding`] is a message the dictionary knows: its [`Family`], the candidate
//!   [`Cause`]s in order, how it was recognised, and whether it can stand
//!   by itself ([`Signal`]). For a rejected release it also gives the [`RejectionClass`] and the
//!   [`Outlook`] the search planner acts on.
//! - An [`Unknown`] is a message the dictionary does not know, or the part of a log line's list
//!   that could not be read. It is a result like any other: a [`Fingerprint`] to group and
//!   count it by, and a skeleton of it to show the owner. Both stay on the owner's machine.
//!
//! Each family has templates of the app's own wording: the message as the app's source writes
//! it, with a slot wherever a value goes. A message belongs to a family when one of its
//! templates reads the whole message from its start. What stands in a slot is never searched,
//! so a title cannot make a message read as something it is not. Case and punctuation do not
//! count. A log line that lists the rejections of a release or a file is read part by part, so
//! one message can belong to several families. The wording is kept per app and per major
//! version, because a new version may reword a message: [`Wording`] says which set was used,
//! and whether it was read from the version the app is running.
//!
//! A message is read up to [`MESSAGE_BYTES`] bytes, and the work grows with its length, never
//! with its square. A message that was cut is never read as complete: a template that would
//! end where the cut is does not read it.
//!
//! Text is the weaker signal. Whoever calls this has read the structured fields first, and uses
//! a finding to choose among the causes those fields leave open.
//!
//! ```
//! use octarr_healer::cause::Cause;
//! use octarr_healer::classify::{
//!     App, Facts, Family, Fit, Matched, Message, Origin, Outlook, RejectionClass, Signal, Source,
//!     classify,
//! };
//! use octarr_healer::state::Fact;
//!
//! // Sonarr 4 rejected two releases of an episode that has no file.
//! let origin = Origin { app: App::Sonarr, version: "4.0.20.3012".parse().ok() };
//! let facts = Facts { has_file: Fact::Known(false) };
//! let messages = [
//!     Message::new(Source::ReleaseRejection, "HDTV-720p is not wanted in profile"),
//!     Message::new(
//!         Source::ReleaseRejection,
//!         "Existing file on disk is of equal or higher preference: WEBDL-1080p v1",
//!     ),
//!     Message::new(Source::ReleaseRejection, "Example Show is on the naughty list"),
//! ];
//!
//! let classification = classify(origin, facts, &messages);
//!
//! assert_eq!(classification.wording.fit, Fit::Exact);
//!
//! // The profile does not take the first release, and never will as it stands.
//! let [profile, existing] = classification.findings.as_slice() else {
//!     panic!("two of the three messages are known");
//! };
//! assert_eq!(profile.family, Family::QualityNotWanted);
//! assert_eq!(profile.causes, [Cause::RejectedByProfile]);
//! assert_eq!(profile.matched, Matched::Template("{quality} is not wanted in profile"));
//! assert_eq!(profile.signal, Signal::Sufficient);
//! assert_eq!(profile.rejection, Some(RejectionClass::QualityNotWanted));
//! assert_eq!(profile.outlook, Some(Outlook::ProfileRule));
//!
//! // The second is turned down for a file on disk, yet this episode has none: the file
//! // belongs to another episode of the same pack.
//! assert_eq!(existing.family, Family::ExistingFile);
//! assert_eq!(existing.causes, [Cause::PackForPartialSeason]);
//! assert_eq!(existing.outlook, Some(Outlook::NeedsMapping));
//!
//! // The third is new to the dictionary. It is counted by its fingerprint, which is the same
//! // for any title in its place.
//! let [unknown] = classification.unknown.as_slice() else {
//!     panic!("one message is unknown");
//! };
//! assert_eq!(unknown.skeleton, "{} is on the {}");
//! assert_eq!(unknown.fingerprint.to_string().len(), 16);
//! let other = classify(
//!     origin,
//!     facts,
//!     &[Message::new(Source::ReleaseRejection, "Another Example is on the naughty list")],
//! );
//! assert_eq!(
//!     other.unknown.first().map(|unknown| unknown.fingerprint),
//!     Some(unknown.fingerprint),
//! );
//! ```

mod app;
mod dictionary;
mod family;
mod skeleton;
mod template;
mod text;
mod vocabulary;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fmt;

use crate::cause::Cause;
use crate::state::Fact;

pub use app::{App, AppVersion, InvalidVersion, Source};
pub use dictionary::{Fit, Wording};
pub use family::{Family, Outlook, RejectionClass, Signal};
pub use skeleton::Fingerprint;
pub use text::MESSAGE_BYTES;

/// The app that spoke, and its version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Origin {
	/// Which app the messages come from.
	pub app: App,
	/// The version the app reports, or `None` when it has not been read. The dictionary then
	/// uses its newest wording for the app and says so.
	pub version: Option<AppVersion>,
}

/// One message of an app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Message<'a> {
	/// Where the message was read.
	pub source: Source,
	/// The text, as the app gave it.
	pub text: &'a str,
	/// The typed reason the app sent with the text, by the name the app gives it, such as
	/// `qualityNotWanted`. Sonarr 5 sends one with every rejection; older versions send none.
	/// A reason the dictionary knows is trusted before the text.
	pub reason: Option<&'a str>,
}

impl<'a> Message<'a> {
	/// A message with no typed reason.
	#[must_use]
	pub const fn new(source: Source, text: &'a str) -> Self {
		Self {
			source,
			text,
			reason: None,
		}
	}

	/// The same message with the typed reason the app sent.
	#[must_use]
	pub const fn with_reason(self, reason: &'a str) -> Self {
		Self {
			reason: Some(reason),
			..self
		}
	}
}

/// What is known about the item the messages are about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Facts {
	/// Whether the item has a file. Some messages are a fault only with one and some only
	/// without; while this is unknown they are a second signal at most.
	pub has_file: Fact<bool>,
}

/// How a message was recognised.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Matched {
	/// By the typed reason the app sent, under the name the app's source gives it.
	Reason(&'static str),
	/// By a template of the app's wording that reads the text, as the dictionary writes it:
	/// the app's message with `{name}` where a value goes.
	Template(&'static str),
}

/// What matched inside a dictionary entry, by position. Findings of one entry are told apart
/// and ordered by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Via {
	Reason(usize),
	Template(usize),
}

/// A message the dictionary knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Finding {
	/// The family the message belongs to.
	pub family: Family,
	/// The candidate causes, the likeliest first. Empty when the message names none under the
	/// facts given: a rejection for a file the item does have, or for too few seeders.
	pub causes: &'static [Cause],
	/// How the message was recognised.
	pub matched: Matched,
	/// Whether the match can stand by itself.
	pub signal: Signal,
	/// The class of the rejection, for a rejected release.
	pub rejection: Option<RejectionClass>,
	/// What the rejection leaves the search planner to do. `None` for anything that is not a
	/// rejected release, and while the class depends on a fact that was not given.
	pub outlook: Option<Outlook>,
	/// The position, in the messages given, of the first one that led to this finding.
	pub message: usize,
}

/// A message the dictionary does not know, or the rest of a log line's list after the parts
/// that were read.
///
/// Its skeleton and its fingerprint are diagnostic data for the owner's own machine. Neither
/// is a metric label, a log field or anything sent away: label metrics by app and source only.
/// Its [`Debug`] output leaves the skeleton and the fingerprint out, so that a log of a
/// classification carries neither.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Unknown {
	/// Where the message was read.
	pub source: Source,
	/// The message with `{}` for every quoted segment, every path, number, size and hash, and
	/// every word the apps do not write themselves; the words that are left are in lower
	/// case. It is for the signed-in owner to read beside the raw message.
	///
	/// It may still hold words of the message: a title made of words the apps use reads like
	/// their own, and so do the last words of a path that ends in a folder with spaces in its
	/// name, which cannot be told from the words after it.
	pub skeleton: String,
	/// A short, stable hash of the skeleton, to group and count unknown messages by on the
	/// owner's machine. It is the same for messages that differ only in what stands in their
	/// slots. It is an unkeyed hash of a short text, so a guess at the skeleton can be checked
	/// against it: it hides nothing the skeleton holds.
	pub fingerprint: Fingerprint,
	/// The position, in the messages given, of the first one that reads like this.
	pub message: usize,
}

impl fmt::Debug for Unknown {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Unknown")
			.field("source", &self.source)
			.field("message", &self.message)
			.finish_non_exhaustive()
	}
}

impl Unknown {
	/// The cause an unknown message is filed under.
	pub const CAUSE: Cause = Cause::UnknownMessage;
}

/// What a set of messages means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Classification {
	/// The set of templates that was used, and whether it fits the version of the app.
	pub wording: Wording,
	/// The messages the dictionary knows, each finding once, in the order of [`Family::ALL`]
	/// and then of the dictionary. The order does not depend on the order of the messages.
	pub findings: Vec<Finding>,
	/// The messages the dictionary does not know, each distinct one once, in the order of
	/// their skeletons.
	pub unknown: Vec<Unknown>,
	/// The positions of the messages longer than [`MESSAGE_BYTES`], of which only the start
	/// was read.
	pub cut: Vec<usize>,
}

/// Says what the messages of one queue row, one release or one file mean.
///
/// All the messages are taken to be about the item `facts` describes. Each is looked up by its
/// typed reason first, where it has one the dictionary knows for its source, and read against
/// the templates of its source otherwise. A log line that lists several messages leads to a
/// finding for each part of the list a template reads, and an [`Unknown`] for what is left of
/// the list after a part no template reads or one whose end is not certain. A message no
/// template reads is returned as [`Unknown`], and one with no letter or digit in it is passed
/// over.
#[must_use]
pub fn classify(origin: Origin, facts: Facts, messages: &[Message<'_>]) -> Classification {
	let (sets, wording) = dictionary::select(origin.app, origin.version);
	let dictionary = &*dictionary::DICTIONARY;
	// A finding is told apart by the entry it came from and by what matched in it: a typed
	// reason or a template, each by its position in the entry. The entry's family leads the
	// key, so the map is in the order findings are returned in.
	let mut findings: BTreeMap<(Family, usize, Via), Finding> = BTreeMap::new();
	let mut unknown: BTreeMap<(String, Source), Unknown> = BTreeMap::new();
	let mut cut = Vec::new();

	for (position, message) in messages.iter().enumerate() {
		let mut found = |index: usize, via: Via, matched: Matched| {
			let Some(entry) = dictionary.entries.get(index).map(|compiled| compiled.entry) else {
				return;
			};
			let (causes, signal) = entry.rule.apply(facts.has_file);
			findings
				.entry((entry.family, index, via))
				.or_insert(Finding {
					family: entry.family,
					causes,
					matched,
					signal,
					rejection: entry.class,
					outlook: entry.class.and_then(|class| class.outlook(facts.has_file)),
					message: position,
				});
		};

		let by_reason = message
			.reason
			.and_then(|given| dictionary.by_reason(message.source, given));
		if let Some((index, at, reason)) = by_reason {
			found(index, Via::Reason(at), Matched::Reason(reason));
			continue;
		}

		let (text, was_cut) = text::bounded(message.text);
		if was_cut {
			cut.push(position);
		}
		let words = text::words(text);
		if words.is_empty() {
			continue;
		}
		let read = dictionary.read(message.source, sets, &words, was_cut);
		for &(index, at) in &read.matches {
			let template = dictionary::ENTRIES
				.get(index)
				.and_then(|entry| entry.texts.get(at))
				.map_or("", |text| text.template);
			found(index, Via::Template(at), Matched::Template(template));
		}
		let unread = match read.rest {
			_ if read.matches.is_empty() => Some(text),
			// The rest starts after the separator that follows the last word read, so that a
			// quote opening it is part of it and its first word opens a sentence.
			Some((from, to)) => {
				let start = from
					.checked_sub(1)
					.and_then(|last| words.get(last))
					.map_or(0, |word| word.end);
				let end = words.get(to).map_or(text.len(), |word| word.start);
				text.get(start..end)
					.map(|rest| rest.trim_start_matches(|c: char| c.is_whitespace() || c == ','))
			}
			None => None,
		};
		if let Some(unread) = unread {
			let skeleton = skeleton::skeleton(unread);
			unknown
				.entry((skeleton, message.source))
				.or_insert_with_key(|(skeleton, source)| Unknown {
					source: *source,
					skeleton: skeleton.clone(),
					fingerprint: Fingerprint::of(skeleton),
					message: position,
				});
		}
	}

	Classification {
		wording,
		findings: findings.into_values().collect(),
		unknown: unknown.into_values().collect(),
		cut,
	}
}
