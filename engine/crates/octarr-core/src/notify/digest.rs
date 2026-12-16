//! When the digest goes out, and what waits for it.
//!
//! A digest goes out at a local hour, once every window. The local time comes from a
//! [`LocalOffset`]: a fixed offset from UTC, or one the engine supplies that follows a time
//! zone's daylight-saving changes. Each digest is named by its slot, the moment it was due, and
//! the last slot sent is kept, so a clock set back cannot send the same digest twice: every
//! later digest is due after it. An unknown message waits no more than a day whatever the
//! window, so a weekly digest still shows it within one. That day is also measured on the
//! monotonic clock, which no one sets back, so a wall clock set back cannot stretch it. Only one
//! digest is out at a time.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;

use super::NotifyError;
use super::event::{Category, IncidentKey};
use super::message::Line;

/// One day, in seconds.
pub(super) const DAY: i64 = 24 * 60 * 60;

/// The furthest from UTC a local time is taken to be, in seconds.
const OFFSET_MAX: i64 = 18 * 60 * 60;

/// The most lines held for one digest. Past this a line is counted, not kept.
pub const LINES_MAX: usize = 500;

/// How far a time zone is from UTC at a moment: what the engine plugs in to follow daylight
/// saving without the head knowing any zone.
pub trait LocalOffset: Send + Sync {
	/// Minutes east of UTC at `utc` (Unix seconds).
	fn offset_minutes(&self, utc: i64) -> i32;
}

/// A zone that is always the same distance from UTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FixedOffset(pub i16);

impl LocalOffset for FixedOffset {
	fn offset_minutes(&self, _utc: i64) -> i32 {
		i32::from(self.0)
	}
}

/// When digests go out: at a local hour, once every window.
#[derive(Clone)]
pub struct DigestSchedule {
	hour: u8,
	zone: Arc<dyn LocalOffset>,
	window: i64,
}

impl fmt::Debug for DigestSchedule {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("DigestSchedule")
			.field("hour", &self.hour)
			.field("window", &self.window)
			.finish_non_exhaustive()
	}
}

impl Default for DigestSchedule {
	/// Daily at 09:00 UTC.
	fn default() -> Self {
		Self {
			hour: 9,
			zone: Arc::new(FixedOffset(0)),
			window: DAY,
		}
	}
}

impl DigestSchedule {
	/// A digest at `hour` o'clock in the time zone `utc_offset_minutes` east of UTC, then every
	/// `window` after it.
	///
	/// # Errors
	///
	/// [`NotifyError::Invalid`] for an hour past 23, an offset beyond ±14 hours, or a window
	/// that is not a whole number of hours from 1 hour to 7 days.
	pub fn new(hour: u8, utc_offset_minutes: i16, window: Duration) -> Result<Self, NotifyError> {
		if utc_offset_minutes.unsigned_abs() > 14 * 60 {
			return Err(NotifyError::Invalid(
				"the digest's UTC offset is at most 14 hours",
			));
		}

		Self::in_zone(hour, Arc::new(FixedOffset(utc_offset_minutes)), window)
	}

	/// A digest at `hour` o'clock local time in `zone`, then every `window` after it.
	///
	/// # Errors
	///
	/// [`NotifyError::Invalid`] for an hour past 23 or a window that is not a whole number of
	/// hours from 1 hour to 7 days.
	pub fn in_zone(
		hour: u8,
		zone: Arc<dyn LocalOffset>,
		window: Duration,
	) -> Result<Self, NotifyError> {
		if hour > 23 {
			return Err(NotifyError::Invalid("the digest hour is 0 to 23"));
		}

		let window = i64::try_from(window.as_secs()).unwrap_or(i64::MAX);

		if window % 3600 != 0 || !(3600..=7 * DAY).contains(&window) {
			return Err(NotifyError::Invalid(
				"the digest window is whole hours, from 1 hour to 7 days",
			));
		}

		Ok(Self { hour, zone, window })
	}

	/// What the digest is called in its title.
	#[must_use]
	pub const fn name(&self) -> &'static str {
		if self.window == DAY {
			"Daily digest"
		} else {
			"Digest"
		}
	}

	/// The zone's offset at `utc`, in seconds, within ±18 hours whatever the zone says.
	fn offset(&self, utc: i64) -> i64 {
		(i64::from(self.zone.offset_minutes(utc)) * 60).clamp(-OFFSET_MAX, OFFSET_MAX)
	}

	/// The UTC moment of the local time `local`. Read twice, so a local time just past a
	/// daylight-saving change takes the offset that holds there.
	fn to_utc(&self, local: i64) -> i64 {
		let guess = local - self.offset(local);

		local - self.offset(guess)
	}

	/// The first digest strictly after `at` (Unix seconds). With a fixed offset it is never
	/// more than one window away; across a daylight-saving change, one window and the change.
	#[must_use]
	pub fn next_after(&self, at: i64) -> i64 {
		let local = at + self.offset(at);
		// The day before, so a slot late yesterday in local time is not skipped
		let anchor = local.div_euclid(DAY) * DAY + i64::from(self.hour) * 3600 - DAY;
		let steps = (local - anchor).div_euclid(self.window);

		for step in steps.saturating_sub(1)..steps.saturating_add(4) {
			let slot = self.to_utc(anchor + step * self.window);

			if slot > at {
				return slot;
			}
		}

		at + self.window
	}
}

/// The last digest that went out: the slot it was due at, and how many went out until it. Kept
/// across restarts, so a notifier that starts afresh neither sends that digest again nor names
/// the next one as it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LastDigest {
	/// The slot, in Unix seconds.
	pub slot: i64,
	/// How many digests went out, this one with them.
	pub number: u64,
}

/// The lines waiting for the next digest.
#[derive(Debug, Default)]
pub(super) struct Pending {
	pub lines: Vec<Line>,
	pub dropped: usize,
	pub due: Option<i64>,
	/// The slot of the last digest sent. No later digest is due at or before it.
	pub last_slot: Option<i64>,
	/// The monotonic moment by which an unknown message waiting here must go out.
	pub unknown_by: Option<Instant>,
	/// Whether a digest is out, so no second one starts.
	pub in_flight: bool,
	/// How many digests went out.
	pub number: u64,
}

/// A day on the monotonic clock.
const MONOTONIC_DAY: Duration = Duration::from_hours(24);

/// What queuing a line did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Queued {
	/// A new line.
	Added,
	/// The incident's line was there, in the same category, and now says the latest.
	Updated,
}

/// Lines taken out to be sent, to be put back if they are not.
#[derive(Debug)]
pub(super) struct Taken {
	pub lines: Vec<Line>,
	pub dropped: usize,
	pub due: i64,
	pub unknown_by: Option<Instant>,
}

impl Pending {
	/// The latest a line queued at `now` in `category` may go out.
	fn deadline(&self, category: Category, now: i64, schedule: &DigestSchedule) -> i64 {
		let after = self.last_slot.map_or(now, |slot| slot.max(now));
		let deadline = schedule.next_after(after);

		if category == Category::UnknownMessage {
			// Never more than a day, even when the clock reads before the last digest: the
			// digest it brings is a new one, named apart by its number ([`Pending::name`])
			return deadline.min(now + DAY);
		}

		// Never at or before a digest already sent, whatever the clock says
		self.last_slot
			.map_or(deadline, |slot| deadline.max(slot + 1))
	}

	/// Puts `text` in the next digest as the line of `incident`: one line per incident, which a
	/// later event rewrites. `text` is already scrubbed and cut.
	pub(super) fn queue(
		&mut self,
		incident: &IncidentKey,
		category: Category,
		text: String,
		held: bool,
		now: i64,
		schedule: &DigestSchedule,
	) -> Queued {
		let deadline = self.deadline(category, now, schedule);
		self.due = Some(self.due.map_or(deadline, |due| due.min(deadline)));

		if category == Category::UnknownMessage {
			let by = Instant::now() + MONOTONIC_DAY;
			self.unknown_by = Some(self.unknown_by.map_or(by, |earlier| earlier.min(by)));
		}

		if let Some(line) = self
			.lines
			.iter_mut()
			.find(|line| line.incident == incident.as_str())
		{
			// A line that changes category is news of its own, and takes the new deadline
			let moved = line.category != category;
			line.category = category;
			line.text = text;
			line.held = held;

			if moved {
				line.queued_at = now;
				return Queued::Added;
			}

			return Queued::Updated;
		}

		if self.lines.len() >= LINES_MAX {
			self.dropped += 1;
		} else {
			self.lines.push(Line {
				incident: incident.as_str().to_owned(),
				category,
				text,
				held,
				queued_at: now,
			});
		}

		Queued::Added
	}

	/// Takes out the line a held-back message left, once the message itself went out.
	pub(super) fn forget_held(&mut self, incident: &IncidentKey) {
		self.lines
			.retain(|line| !(line.held && line.incident == incident.as_str()));
	}

	pub(super) fn is_empty(&self) -> bool {
		self.lines.is_empty() && self.dropped == 0
	}

	/// Whether the digest is due at `now`: by the wall clock, or because an unknown message has
	/// waited a day on the monotonic one. Never while one is out.
	pub(super) fn is_due(&self, now: i64) -> bool {
		!self.in_flight
			&& !self.is_empty()
			&& (self.due.is_some_and(|due| now >= due)
				|| self.unknown_by.is_some_and(|by| Instant::now() >= by))
	}

	/// What names the digest of `slot` to ntfy: the slot alone, so each try of one digest,
	/// after a failure or a restart, is the same message to ntfy, which keeps one of them. Only
	/// a slot a digest already went out at, which an unknown message's early digest can take when
	/// the clock reads behind, is named apart by how many went out.
	pub(super) fn name(&self, slot: i64) -> String {
		if self.last_slot.is_some_and(|last| slot <= last) {
			format!("{slot}-{}", self.number)
		} else {
			slot.to_string()
		}
	}

	/// Takes every line out to be sent as the digest due at `due`, and marks a digest out.
	pub(super) fn take(&mut self, due: i64) -> Taken {
		self.due = None;
		self.in_flight = true;

		Taken {
			lines: std::mem::take(&mut self.lines),
			dropped: std::mem::take(&mut self.dropped),
			due,
			unknown_by: self.unknown_by.take(),
		}
	}

	/// Puts back lines that were not sent, behind nothing that came in meanwhile: a newer line
	/// of the same incident wins, and the bound on lines holds.
	pub(super) fn restore(&mut self, taken: Taken) {
		let newer = std::mem::take(&mut self.lines);
		let mut lines = taken.lines;
		let mut dropped = taken.dropped + self.dropped;

		for line in newer {
			match lines.iter_mut().find(|old| old.incident == line.incident) {
				Some(old) => *old = line,
				None => lines.push(line),
			}
		}

		if lines.len() > LINES_MAX {
			dropped += lines.len() - LINES_MAX;
			lines.truncate(LINES_MAX);
		}

		self.lines = lines;
		self.dropped = dropped;
		self.due = Some(self.due.map_or(taken.due, |due| due.min(taken.due)));
		self.unknown_by = match (self.unknown_by, taken.unknown_by) {
			(Some(newer), Some(older)) => Some(newer.min(older)),
			(newer, older) => newer.or(older),
		};
		self.in_flight = false;
	}

	/// The last digest that went out, if one did.
	pub(super) fn last(&self) -> Option<LastDigest> {
		self.last_slot.map(|slot| LastDigest {
			slot,
			number: self.number,
		})
	}

	/// Takes up where an earlier notifier left off: no digest is due at or before the slot of
	/// `last`, and the count goes on from its number. A later slot kept here already stays.
	pub(super) fn resume(&mut self, last: LastDigest, schedule: &DigestSchedule) {
		self.last_slot = Some(self.last_slot.map_or(last.slot, |kept| kept.max(last.slot)));
		self.number = self.number.max(last.number);
		self.due = self
			.lines
			.iter()
			.map(|line| self.deadline(line.category, line.queued_at, schedule))
			.min();
	}

	/// Remembers that the digest of `slot` went out. What came in while it was out is due at
	/// the next slot after it, or within a day for an unknown message.
	pub(super) fn sent(&mut self, slot: i64, schedule: &DigestSchedule) {
		self.in_flight = false;
		self.number += 1;
		self.last_slot = Some(self.last_slot.map_or(slot, |last| last.max(slot)));
		self.due = self
			.lines
			.iter()
			.map(|line| self.deadline(line.category, line.queued_at, schedule))
			.min()
			.or_else(|| (self.dropped > 0).then(|| schedule.next_after(slot)));
	}
}
