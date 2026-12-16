//! The guards that need nothing but the proposal and a few counts: the per-item rule, the class an
//! action ends up with, and the budgets.

use std::fmt;

use super::handler::HandlerError;
use super::model::{Class, Guard, Preview, Replaced, Replacement, Target};

/// One hour and one day, in milliseconds.
pub const HOUR_MS: i64 = 3_600_000;
pub const DAY_MS: i64 = 24 * HOUR_MS;

/// How many actions of a class may be sent in a rolling hour and a rolling day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
	pub per_hour: u32,
	pub per_day: u32,
}

/// The kernel's numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
	pub a1: Budget,
	pub a2: Budget,
	pub a3: Budget,
	/// How many times a playbook may be sent at one target before it recovers. Past it the owner
	/// is told, and only the owner starts the count again.
	pub attempts: u32,
	/// The share of what a playbook keeps track of, in percent, that one batch may name.
	pub library_share_percent: u64,
	/// The most items one request may name.
	pub bulk_max: usize,
	/// The deadline of a decision whose proposer named none.
	pub decision_deadline_ms: i64,
	/// The shortest deadline a proposer may name.
	pub min_deadline_ms: i64,
}

impl Default for Limits {
	fn default() -> Self {
		Self {
			a1: Budget {
				per_hour: 60,
				per_day: 300,
			},
			a2: Budget {
				per_hour: 10,
				per_day: 30,
			},
			a3: Budget {
				per_hour: 10,
				per_day: 30,
			},
			attempts: 3,
			library_share_percent: 10,
			bulk_max: 50,
			decision_deadline_ms: 7 * DAY_MS,
			min_deadline_ms: 5_000,
		}
	}
}

impl Limits {
	/// The budget of `class`; none for a class that never reaches an app.
	#[must_use]
	pub const fn budget(&self, class: Class) -> Option<Budget> {
		match class {
			Class::A1 => Some(self.a1),
			Class::A2 => Some(self.a2),
			Class::A3 => Some(self.a3),
			Class::A0 | Class::Esc => None,
		}
	}
}

/// Why a request names no concrete thing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotConcrete(pub String);

impl fmt::Display for NotConcrete {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(&self.0)
	}
}

/// Words that name every item rather than one.
const EVERYTHING: [&str; 6] = ["all", "any", "every", "everything", "*", "%"];

/// Characters a pattern is made of. A concrete id (a hash, a number, a path) has none.
const PATTERN: [char; 6] = ['*', '?', '%', '[', ']', '|'];

/// The longest id the kernel takes.
const MAX_ID: usize = 512;

/// Whether `target` names one thing: an id with no wildcard, not a word for everything, not empty.
///
/// # Errors
///
/// [`NotConcrete`], saying why.
pub fn concrete(target: &Target) -> Result<(), NotConcrete> {
	let id = target.id.trim();
	let kind = target.kind.trim();

	if kind.is_empty()
		|| !kind
			.bytes()
			.all(|byte| byte.is_ascii_lowercase() || byte == b'_')
	{
		return Err(NotConcrete(format!(
			"\"{}\" is not a kind of thing: lower-case letters only",
			target.kind
		)));
	}

	if id.is_empty() {
		return Err(NotConcrete(
			"an action names the one thing it is for".to_owned(),
		));
	}

	if id.len() > MAX_ID || id.chars().any(char::is_control) {
		return Err(NotConcrete("that id is not one an app gives".to_owned()));
	}

	if EVERYTHING.iter().any(|word| id.eq_ignore_ascii_case(word)) {
		return Err(NotConcrete(format!(
			"\"{id}\" names everything: an action names one item, and a list names each"
		)));
	}

	if id.contains(PATTERN) || id.contains(".*") {
		return Err(NotConcrete(format!(
			"\"{id}\" is a pattern: an action names one item, and a list names each"
		)));
	}

	Ok(())
}

/// What the kernel makes of a replacing action's read of the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Classified {
	/// The class it runs as: the playbook's at least.
	pub class: Class,
	/// Why it waits for the owner where the playbook's class would not.
	pub escalated: Option<String>,
	/// What the ledger and the decision show.
	pub preview: Option<Preview>,
	/// Whether it replaces or removes something.
	pub replaces: bool,
	/// Whether what it replaces is gone for good: a file of the library, or what no recycle bin
	/// brings back. A destructive action waits for the owner's confirmation, whatever its class.
	pub destructive: bool,
	/// A guard that refuses it outright.
	pub refused: Option<(Guard, String)>,
}

/// The class an action of a playbook registered as `registered` runs as, given what its handler
/// read from the app about what it would replace (`None` for a playbook that replaces nothing).
///
/// Nothing a proposer says counts here. An action that would replace a file of the library, or
/// remove something that can't be brought back from a recycle bin, is destructive: it waits for
/// the owner as A3 and is confirmed on the page. One whose replacement can't be read, or that
/// would bring something worse than what it replaces, is refused. One whose transfer goes to a
/// recycle bin keeps its class and is not destructive: it can be brought back.
#[must_use]
pub fn classify(
	registered: Class,
	evidence: Option<&Result<Replacement, HandlerError>>,
) -> Classified {
	let mut classified = Classified {
		class: registered,
		escalated: None,
		preview: None,
		replaces: false,
		destructive: false,
		refused: None,
	};

	let Some(evidence) = evidence else {
		return classified;
	};

	let replacement = match evidence {
		Ok(replacement) => replacement,
		Err(error) => {
			// Nothing is approved or sent on a read that failed: there is nothing to approve
			classified.class = classified.class.max(Class::A3);
			classified.replaces = true;
			classified.destructive = true;
			classified.refused = Some((
				Guard::PreCheck,
				format!("What it would replace could not be read, so nothing was sent: {error}"),
			));
			return classified;
		}
	};

	classified.preview = Some(replacement.preview());
	classified.replaces = !replacement.replaces.is_empty();

	if replacement.downgrade {
		classified.refused = Some((
			Guard::NoDowngrade,
			"What it would bring is worse than what it replaces.".to_owned(),
		));
	}

	let why = if replacement
		.replaces
		.iter()
		.any(|replaced: &Replaced| replaced.kind == Replaced::LIBRARY_FILE)
	{
		Some("it replaces a file of the library")
	} else if classified.replaces && !replacement.recycle_bin {
		Some("what it removes can't be brought back from a recycle bin")
	} else {
		None
	};

	if let Some(why) = why {
		classified.class = classified.class.max(Class::A3);
		classified.destructive = true;
		classified.escalated = Some(why.to_owned());
	}

	classified
}

/// Whether `class` has budget left, given how many of it were sent in the last hour and day.
#[must_use]
pub fn budget(limits: &Limits, class: Class, last_hour: u32, last_day: u32) -> Option<Guard> {
	let budget = limits.budget(class)?;

	(last_hour >= budget.per_hour || last_day >= budget.per_day).then_some(Guard::BlastRadius)
}

/// Whether the playbook may try the target again, given how often it did since it recovered.
#[must_use]
pub fn attempts(limits: &Limits, tried: u32) -> Option<Guard> {
	(tried >= limits.attempts).then_some(Guard::AttemptCap)
}

/// What the attempt cap counts by.
#[must_use]
pub fn attempt_key(service: &str, playbook: &str, target: &Target) -> String {
	format!("{service}/{playbook}/{}/{}", target.kind, target.id)
}

/// Whether a batch naming `named` of a playbook's `size` things is more than the share one batch
/// may name: a sign of a playbook gone wrong, which pauses before any item is admitted. A batch
/// of one counts too: one item of a library of nine is more than a tenth of it.
#[must_use]
pub fn too_much_of_the_library(limits: &Limits, named: usize, size: u64) -> bool {
	let named = u64::try_from(named).unwrap_or(u64::MAX);

	named.saturating_mul(100) > size.saturating_mul(limits.library_share_percent)
}
