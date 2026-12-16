//! What a notification is about: the event a service reports, and the decision it may carry.

use std::fmt;

use super::NotifyError;
use super::link::{is_id, is_page_token};

/// The longest key an incident can have, in bytes.
const KEY_MAX: usize = 128;

/// How much an action may change, and so who has to agree to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ActionClass {
	/// Reads and reports.
	A0,
	/// Changes nothing that cannot be put back through the same API.
	A1,
	/// Removes download data or bends a rule, within the limits the policy and its budget set.
	A2,
	/// Needs the owner, always.
	A3,
}

/// What happened, which decides how soon the owner hears of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Category {
	/// Something waits for the owner's answer.
	Decision,
	/// octarr tried and could not fix it.
	Escalation,
	/// An app, the VPN or the outside network cannot be reached.
	Outage,
	/// octarr stopped writing because the storage seems broken.
	SafeMode,
	/// Fixed with no one asked.
	Fixed,
	/// Known, and waiting on something outside octarr, such as a release.
	Waiting,
	/// An app said something no classifier knows.
	UnknownMessage,
	/// A lesser release placed until a better one exists.
	Stopgap,
	/// A roll-up a service writes itself.
	Summary,
	/// Anything else worth a line.
	Info,
}

/// How a notification goes out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Route {
	/// Now, as a message of its own.
	Immediate,
	/// As a line in the next digest.
	Digest,
}

impl Category {
	/// Where an event of this category goes when it opens.
	#[must_use]
	pub const fn route(self) -> Route {
		match self {
			Self::Decision | Self::Escalation | Self::Outage | Self::SafeMode => Route::Immediate,
			Self::Fixed
			| Self::Waiting
			| Self::UnknownMessage
			| Self::Stopgap
			| Self::Summary
			| Self::Info => Route::Digest,
		}
	}

	/// The emoji tag ntfy shows beside the title.
	#[must_use]
	pub const fn tag(self) -> &'static str {
		match self {
			Self::Decision => "question",
			Self::Escalation => "rotating_light",
			Self::Outage => "warning",
			Self::SafeMode => "lock",
			Self::Fixed => "white_check_mark",
			Self::Waiting => "hourglass",
			Self::UnknownMessage => "grey_question",
			Self::Stopgap => "construction",
			Self::Summary | Self::Info => "memo",
		}
	}

	/// The heading of this category's lines in the digest, and the order they come in.
	pub(super) const fn heading(self) -> (u8, &'static str) {
		match self {
			Self::Decision => (0, "Waiting for your answer"),
			Self::Escalation => (1, "Escalated"),
			Self::SafeMode => (2, "Safe mode"),
			Self::Outage => (3, "Unreachable"),
			Self::Fixed => (4, "Fixed automatically"),
			Self::Stopgap => (5, "Stopgaps placed"),
			Self::Waiting => (6, "Waiting"),
			Self::UnknownMessage => (7, "Unknown messages seen"),
			Self::Summary | Self::Info => (8, "Other"),
		}
	}
}

/// The reminders an open decision gets before the weekly digest takes over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Reminder {
	/// A day after it was asked.
	Day,
	/// Three days after it was asked.
	ThreeDays,
}

impl Reminder {
	pub(super) const fn bit(self) -> u8 {
		match self {
			Self::Day => 1,
			Self::ThreeDays => 2,
		}
	}

	/// How long after the question this reminder is due, in seconds.
	#[must_use]
	pub const fn after_seconds(self) -> i64 {
		match self {
			Self::Day => 24 * 60 * 60,
			Self::ThreeDays => 72 * 60 * 60,
		}
	}
}

/// What changed about an incident. A detector may say the same thing on every pass; the
/// notifier tells the owner once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Signal {
	/// The incident is open. Repeated on every pass that still sees it.
	Opened,
	/// It moved up a level. Each higher level is told once.
	Escalated {
		/// The level, from 1.
		level: u8,
	},
	/// A decision is still open.
	Reminder(Reminder),
	/// It is over.
	Resolved,
}

/// What names an incident across passes: the same thing seen again carries the same key.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct IncidentKey(String);

impl IncidentKey {
	/// The key `key`.
	///
	/// # Errors
	///
	/// [`NotifyError::Invalid`] for an empty key or one over 128 bytes.
	pub fn new(key: &str) -> Result<Self, NotifyError> {
		if key.is_empty() || key.len() > KEY_MAX {
			return Err(NotifyError::Invalid("an incident key is 1 to 128 bytes"));
		}

		Ok(Self(key.to_owned()))
	}

	/// The key as text.
	#[must_use]
	pub fn as_str(&self) -> &str {
		&self.0
	}
}

/// Prints no key: a service may build one out of what it watches.
impl fmt::Debug for IncidentKey {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("IncidentKey(..)")
	}
}

/// What a choice does to the library or to the downloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Effect {
	/// Nothing changes: wait, skip, ask again later.
	Keeps,
	/// Something changes that can be put back: grab, import, monitor.
	Changes,
	/// Data is deleted.
	Deletes,
	/// A file in the library is replaced.
	Replaces,
}

impl Effect {
	/// Whether the choice destroys something.
	#[must_use]
	pub const fn is_destructive(self) -> bool {
		matches!(self, Self::Deletes | Self::Replaces)
	}
}

/// One fixed answer to a decision.
#[derive(Clone, PartialEq, Eq)]
pub struct Choice {
	id: String,
	label: String,
	effect: Effect,
}

impl Choice {
	/// The answer `id`, shown as `label`, that has `effect`.
	///
	/// # Errors
	///
	/// [`NotifyError::Invalid`] when `id` is not 1 to 64 letters, digits, dashes and
	/// underscores, or `label` is empty.
	pub fn new(id: &str, label: &str, effect: Effect) -> Result<Self, NotifyError> {
		if !is_id(id) {
			return Err(NotifyError::Invalid(
				"a choice id is 1 to 64 letters, digits, - and _",
			));
		}

		if label.trim().is_empty() {
			return Err(NotifyError::Invalid("a choice needs a label"));
		}

		Ok(Self {
			id: id.to_owned(),
			label: label.to_owned(),
			effect,
		})
	}

	#[must_use]
	pub fn id(&self) -> &str {
		&self.id
	}

	#[must_use]
	pub fn label(&self) -> &str {
		&self.label
	}

	#[must_use]
	pub const fn effect(&self) -> Effect {
		self.effect
	}

	/// Whether the choice removes data or overwrites a file in the library.
	#[must_use]
	pub const fn is_destructive(&self) -> bool {
		self.effect.is_destructive()
	}
}

/// Prints the effect only: an id or a label can name what the owner watches.
impl fmt::Debug for Choice {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Choice")
			.field("effect", &self.effect)
			.finish_non_exhaustive()
	}
}

/// A question for the owner, with its fixed answers, the recommended one first.
///
/// Its id goes into the links of the notification, so it is opaque: a number or a random
/// name, never a title. The notifier leaves out every link of a decision whose id holds
/// anything the redactor would hide.
#[derive(Clone, PartialEq, Eq)]
pub struct Decision {
	id: String,
	class: ActionClass,
	choices: Vec<Choice>,
	/// The pages that answer it, when whoever asked it signs its own links.
	pages: Option<Vec<AnswerPage>>,
}

/// The page that answers a decision with one choice, as whoever asked the decision signed it:
/// the action kernel keeps its decisions and signs the links that answer them.
///
/// It opens a page where the owner, signed in, sees the answer and confirms it, so a button to it
/// opens and never acts. The notifier offers one only for a choice [`Decision::one_tap`] allows.
#[derive(Clone, PartialEq, Eq)]
pub struct AnswerPage {
	choice: String,
	token: String,
}

impl AnswerPage {
	/// The page that answers with `choice`, which `token` signs.
	///
	/// # Errors
	///
	/// [`NotifyError::Invalid`] when `choice` is not an id, or `token` is not 1 to 512 letters,
	/// digits, dots, dashes and underscores.
	pub fn new(choice: &str, token: &str) -> Result<Self, NotifyError> {
		if !is_id(choice) {
			return Err(NotifyError::Invalid(
				"a choice id is 1 to 64 letters, digits, - and _",
			));
		}

		if !is_page_token(token) {
			return Err(NotifyError::Invalid(
				"an answer page's token is 1 to 512 letters, digits, ., - and _",
			));
		}

		Ok(Self {
			choice: choice.to_owned(),
			token: token.to_owned(),
		})
	}

	/// The choice it answers with.
	#[must_use]
	pub fn choice(&self) -> &str {
		&self.choice
	}

	pub(super) fn token(&self) -> &str {
		&self.token
	}
}

/// Prints neither the choice nor the token: the token answers.
impl fmt::Debug for AnswerPage {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("AnswerPage(..)")
	}
}

/// A choice that may be answered from the notification itself.
///
/// Only [`Decision::one_tap`] makes one, and it makes none for a decision of class
/// [`ActionClass::A3`] or one with any destructive choice. It is bound to its decision, and a
/// signed link or a button that acts can only be built from one, so no code path puts either
/// under such a decision:
///
/// ```compile_fail,E0451
/// # use octarr_core::notify::{ActionClass, Choice, Decision, Effect, OneTap};
/// let delete = Choice::new("delete", "Delete", Effect::Deletes).ok().unwrap();
/// let keep = Choice::new("keep", "Keep", Effect::Keeps).ok().unwrap();
/// let decision = Decision::new("d-1", ActionClass::A3, vec![delete, keep]).ok().unwrap();
/// let tap = OneTap { decision: &decision, choice: &decision.choices()[0], _sealed: () };
/// ```
#[derive(Clone, Copy)]
pub struct OneTap<'a> {
	decision: &'a Decision,
	choice: &'a Choice,
	_sealed: (),
}

impl<'a> OneTap<'a> {
	/// The decision it answers.
	#[must_use]
	pub const fn decision(&self) -> &'a Decision {
		self.decision
	}

	/// The answer it gives.
	#[must_use]
	pub const fn choice(&self) -> &'a Choice {
		self.choice
	}
}

/// Prints neither id nor label.
impl fmt::Debug for OneTap<'_> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("OneTap(..)")
	}
}

/// Prints the class and how many answers it has.
impl fmt::Debug for Decision {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Decision")
			.field("class", &self.class)
			.field("choices", &self.choices)
			.finish_non_exhaustive()
	}
}

impl Decision {
	/// The decision `id`, of `class`, answered with one of `choices`.
	///
	/// # Errors
	///
	/// [`NotifyError::Invalid`] when the id is not one a path can carry, there are not two or
	/// three choices, or two choices share an id.
	pub fn new(id: &str, class: ActionClass, choices: Vec<Choice>) -> Result<Self, NotifyError> {
		if !is_id(id) {
			return Err(NotifyError::Invalid(
				"a decision id is 1 to 64 letters, digits, - and _",
			));
		}

		if !(2..=3).contains(&choices.len()) {
			return Err(NotifyError::Invalid("a decision has two or three choices"));
		}

		for (at, choice) in choices.iter().enumerate() {
			if choices[..at].iter().any(|earlier| earlier.id == choice.id) {
				return Err(NotifyError::Invalid("two choices share an id"));
			}
		}

		Ok(Self {
			id: id.to_owned(),
			class,
			choices,
			pages: None,
		})
	}

	/// The same decision, answered on `pages` rather than by links the notifier signs. Its
	/// message opens the decision inbox, and offers a page for each answer [`Decision::one_tap`]
	/// allows that `pages` has: every one of them opens a page, and none acts by itself.
	#[must_use]
	pub fn answered_on(mut self, pages: Vec<AnswerPage>) -> Self {
		self.pages = Some(pages);
		self
	}

	/// The pages that answer it, when whoever asked it signs its own links.
	#[must_use]
	pub fn pages(&self) -> Option<&[AnswerPage]> {
		self.pages.as_deref()
	}

	#[must_use]
	pub fn id(&self) -> &str {
		&self.id
	}

	#[must_use]
	pub const fn class(&self) -> ActionClass {
		self.class
	}

	#[must_use]
	pub fn choices(&self) -> &[Choice] {
		&self.choices
	}

	/// Whether any answer may come from a button under the notification. Never for a decision
	/// that needs the owner by class, and never when any of its answers destroys something:
	/// those are confirmed on the page, where the cost is shown in full.
	#[must_use]
	pub fn allows_one_tap(&self) -> bool {
		self.class != ActionClass::A3 && self.choices.iter().all(|choice| !choice.is_destructive())
	}

	/// The choices a button may answer, in order: all of them when [`Decision::allows_one_tap`],
	/// none otherwise.
	#[must_use]
	pub fn one_tap(&self) -> Vec<OneTap<'_>> {
		if !self.allows_one_tap() {
			return Vec::new();
		}

		self.choices
			.iter()
			.filter(|choice| !choice.is_destructive())
			.map(|choice| OneTap {
				decision: self,
				choice,
				_sealed: (),
			})
			.collect()
	}
}

/// What a service reports to the notifier.
#[derive(Clone, PartialEq, Eq)]
pub struct Event {
	/// What incident it is about.
	pub incident: IncidentKey,
	/// What kind of thing happened.
	pub category: Category,
	/// What changed.
	pub signal: Signal,
	/// One line that says what it is.
	pub title: String,
	/// A few lines more.
	pub body: String,
	/// The octarr page about it, as a path such as `/healer/incidents/42`.
	pub page: Option<String>,
	/// The question it asks, if any.
	pub decision: Option<Decision>,
}

/// Prints what kind of event it is and none of its text.
impl fmt::Debug for Event {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Event")
			.field("category", &self.category)
			.field("signal", &self.signal)
			.field("decision", &self.decision)
			.finish_non_exhaustive()
	}
}

impl Event {
	/// An event with no body, page or decision.
	#[must_use]
	pub fn new(incident: IncidentKey, category: Category, signal: Signal, title: &str) -> Self {
		Self {
			incident,
			category,
			signal,
			title: title.to_owned(),
			body: String::new(),
			page: None,
			decision: None,
		}
	}

	/// How this event goes out. A step up and a reminder are told now whatever the category,
	/// and an incident's end goes in the digest.
	#[must_use]
	pub const fn route(&self) -> Route {
		match self.signal {
			Signal::Escalated { .. } | Signal::Reminder(_) => Route::Immediate,
			Signal::Resolved => Route::Digest,
			Signal::Opened => self.category.route(),
		}
	}
}
