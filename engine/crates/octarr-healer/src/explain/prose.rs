//! The plain words of the read routes: what a class means, what a proposal would do to the
//! library, how long something has been late, and why an item is where it is.

use crate::cause::Cause;
use crate::diagnose::{ActionClass, Destination, Incident, ShadowProposal, format_time};
use crate::state::Timestamp;

use super::answers::{EvidenceRow, ShadowRecord};

/// What a class of action means for the owner.
#[must_use]
pub const fn class_meaning(class: ActionClass) -> &'static str {
	match class {
		ActionClass::A0 => "Read and report only",
		ActionClass::A1 => "Safe and automatic, undone through the same app",
		ActionClass::A2 => "Automatic within the limits the owner set",
		ActionClass::A3 => "Waits for the owner's approval",
		ActionClass::Escalate => "Only a person can deal with it",
	}
}

/// What a proposal would do to the files in the library.
#[must_use]
pub fn library_files(destination: Destination) -> String {
	match destination {
		Destination::NoLibraryFiles => "Writes no file into the library.".to_owned(),
		Destination::Unpreviewed { replaces: 0 } => {
			"Would write into the library; not every item has a preview yet.".to_owned()
		}
		Destination::Unpreviewed { replaces } => format!(
			"Would write into the library and replace at least {replaces} file(s); not every item \
			 has a preview yet."
		),
		Destination::Previewed { adds, replaces } => {
			format!("Would add {adds} file(s) and replace {replaces} in the library.")
		}
		Destination::ReplacesByDesign => "Replaces the item's file in the library.".to_owned(),
	}
}

/// The record of what healer would do about an incident.
#[must_use]
pub fn shadow(proposal: &ShadowProposal) -> ShadowRecord {
	ShadowRecord {
		playbook: proposal.playbook.to_owned(),
		class: proposal.class.as_str().to_owned(),
		class_meaning: class_meaning(proposal.class).to_owned(),
		summary: proposal.summary.clone(),
		target: proposal.target.describe(),
		items: i64::try_from(proposal.items).unwrap_or(i64::MAX),
		destructive: proposal.destructive,
		library_files: library_files(proposal.destination),
		replaces_library_file: proposal.replaces_library_file,
		one_tap: proposal.one_tap,
		observe_only: true,
	}
}

/// The evidence of an incident, as rows.
#[must_use]
pub fn evidence(incident: &Incident) -> Vec<EvidenceRow> {
	incident
		.evidence
		.iter()
		.map(|one| EvidenceRow {
			field: one.field().to_owned(),
			value: one.value().to_owned(),
		})
		.collect()
}

/// A length of time in the largest unit that fits: `3 days`, `5 hours`, `12 minutes`.
#[must_use]
pub fn span(ms: i64) -> String {
	const MINUTE: i64 = 60_000;
	const HOUR: i64 = 60 * MINUTE;
	const DAY: i64 = 24 * HOUR;

	let (count, unit) = match ms.max(0) {
		ms if ms >= DAY => (ms / DAY, "day"),
		ms if ms >= HOUR => (ms / HOUR, "hour"),
		ms => ((ms / MINUTE).max(1), "minute"),
	};
	if count == 1 {
		format!("1 {unit}")
	} else {
		format!("{count} {unit}s")
	}
}

/// A Unix millisecond time as the evidence writes times.
#[must_use]
pub fn when(ms: i64) -> String {
	format_time(Timestamp::from_unix_seconds(ms.div_euclid(1000)))
}

/// When an incident started, was last seen and resolved, in Unix milliseconds, as its row holds
/// them: a pass that resolves an incident writes the row and leaves its body as it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Times {
	pub since: i64,
	pub last_seen_at: i64,
	pub resolved_at: Option<i64>,
}

/// The incident in plain words, at the `times` its row holds.
#[must_use]
pub fn incident(incident: &Incident, scope: &str, times: Times) -> String {
	let cause = incident.cause;
	let items = incident.items.len();
	let mut parts = vec![format!(
		"{} ({}) affects {scope}",
		cause.description(),
		cause.id()
	)];
	if items > 0 {
		parts.push(format!(
			", {items} item{}",
			if items == 1 { "" } else { "s" }
		));
	}
	parts.push(format!(", since {}. ", when(times.since)));
	parts.push(match times.resolved_at {
		Some(at) => format!("It resolved at {}. ", when(at)),
		None => format!("It was last seen at {}. ", when(times.last_seen_at)),
	});
	parts.push(format!(
		"octarr would: {} ({}: {}). It only observes, so nothing was done.",
		incident.proposal.summary.trim_end_matches('.'),
		incident.proposal.class.as_str(),
		class_meaning(incident.proposal.class).to_lowercase(),
	));
	parts.concat()
}

/// What is known of an item, for [`why`].
#[expect(
	clippy::struct_excessive_bools,
	reason = "Each flag is a fact about the item that the sentence rests on"
)]
#[derive(Debug, Clone, Default)]
pub struct Facts<'a> {
	pub state: &'a str,
	pub monitored: bool,
	pub has_file: bool,
	pub released_at: Option<i64>,
	pub missing: bool,
	pub overdue: bool,
	pub deadline_at: Option<i64>,
	pub cause: Option<Cause>,
	/// The sentence the last pass wrote.
	pub explanation: &'a str,
	/// Whether the item is an episode of a season nobody monitors, in a series that is.
	pub season_unmonitored: bool,
	pub proposal: Option<&'a ShadowProposal>,
	pub incident: Option<&'a str>,
}

/// "Why is it missing?" in plain words, at `now`.
#[must_use]
pub fn why(facts: &Facts<'_>, now: i64) -> String {
	let released = facts.released_at.is_some_and(|at| at <= now);
	let opening = if facts.has_file {
		"It has a file, so nothing is missing.".to_owned()
	} else if !facts.monitored && facts.season_unmonitored && released {
		"It has aired and has no file, but nobody monitors its season, so the app neither lists it \
		 as missing nor searches for it (F-R7: whole aired seasons fall outside what is \
		 monitored)."
			.to_owned()
	} else if !facts.monitored {
		"Nobody monitors it, so the app does not look for it.".to_owned()
	} else if !released && facts.state == "not_due" {
		match facts.released_at {
			Some(at) => format!(
				"It is not due yet: it comes out at {}. Nothing has gone wrong.",
				when(at)
			),
			None => {
				"It is not due yet: the app has no date for it. Nothing has gone wrong.".to_owned()
			}
		}
	} else if facts.overdue {
		let late = facts.deadline_at.map_or_else(String::new, |deadline| {
			format!(", {} past its time budget", span(now - deadline))
		});
		format!("It has no file and is overdue{late}.")
	} else if facts.missing {
		let budget = facts
			.deadline_at
			.filter(|deadline| *deadline > now)
			.map_or_else(String::new, |deadline| {
				format!(" Its time budget runs out in {}.", span(deadline - now))
			});
		format!("It has no file yet and is still within its time budget.{budget}")
	} else {
		"It has no file.".to_owned()
	};

	let mut parts = vec![opening];
	if !facts.has_file {
		parts.push(format!(" It is {}.", facts.state.replace('_', " ")));
	}
	if let Some(cause) = facts.cause {
		parts.push(format!(
			" The named cause is {}: {}.",
			cause.id(),
			cause.description().to_lowercase().trim_end_matches('.')
		));
	}
	let said = facts.explanation.trim();
	if !said.is_empty() && !facts.has_file {
		parts.push(format!(
			" {said}{}",
			if said.ends_with('.') { "" } else { "." }
		));
	}
	if let (Some(proposal), Some(incident)) = (facts.proposal, facts.incident) {
		parts.push(format!(
			" It belongs to incident {incident}, where octarr would: {} ({}). It only observes, \
			 so nothing was done.",
			proposal.summary.trim_end_matches('.'),
			proposal.class.as_str()
		));
	}
	parts.concat()
}
