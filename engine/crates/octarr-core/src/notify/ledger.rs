//! What the notifier remembers between passes: which incidents the owner has heard of, and how
//! many messages went out in the last hour.
//!
//! A detector reports an open incident on every pass, and an incident can close and open again
//! as an app flaps. The owner hears of an incident once. After that only news reaches the phone
//! again: a step up to a higher level, a change of category, a decision the incident did not ask
//! before, and each reminder of each decision. An incident that opens again within the cooldown
//! of its end is the same incident.
//!
//! What the owner was told is kept apart from what is on its way. A message being sent holds a
//! claim, and the claim is folded into the incident's record only once the message is
//! delivered. Until then the claim counts when the next event is judged, so a second pass does
//! not send the same thing twice, but a failure only drops its own claim: whatever order sends
//! fail in, the record keeps exactly what was delivered.
//!
//! Every event the ledger takes in gets the next number of one sequence, as it is judged. What
//! an event adds, such as a level or a reminder, is kept whenever its message is delivered.
//! What it sets, whether the incident is open or over and under which category, is set only
//! by the latest event to set it, so a message that is delivered late never undoes what a
//! newer one told. An event from before the incident last opened anew tells nothing of it.
//!
//! An open incident and an open decision are kept until they end, however many there are:
//! forgetting one would tell the owner of it again. The bounds make room only from those that
//! ended.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;

use super::event::{Category, Event, IncidentKey, Route, Signal};

/// One hour, in seconds.
const HOUR: i64 = 60 * 60;

/// How many decisions of one incident are kept before a closed one makes room. Open ones are
/// kept past this.
const DECISIONS_KEPT: usize = 8;

/// What the notifier knows of one decision.
#[derive(Clone, PartialEq, Eq)]
struct DecisionState {
	id: String,
	/// The reminders sent, as [`super::event::Reminder::bit`]s.
	reminders: u8,
	/// Whether its incident ended, which ends the decision too.
	closed: bool,
}

/// What the notifier knows of one incident.
#[derive(Clone, PartialEq, Eq, Default)]
pub(super) struct Record {
	/// The highest level the owner was told of. 0 for the opening.
	level: u8,
	/// Whether the owner had a message of its own about it, not only a digest line.
	told_now: bool,
	/// The category it was last told under.
	category: Option<Category>,
	/// The decisions asked, oldest first. Reminders with no decision go under the empty id.
	decisions: Vec<DecisionState>,
	/// When it ended, if it has.
	resolved_at: Option<i64>,
	/// When the notifier last heard of it.
	touched: i64,
	/// The number of the latest event that set whether it is open, and its category.
	set_by: u64,
	/// The number of the event that opened it anew: anything older is of an earlier occurrence.
	since: u64,
}

/// Prints the shape of the record: no decision id.
impl fmt::Debug for Record {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Record")
			.field("level", &self.level)
			.field("told_now", &self.told_now)
			.field("category", &self.category)
			.field("decisions", &self.decisions.len())
			.field("resolved", &self.resolved_at.is_some())
			.finish_non_exhaustive()
	}
}

impl Record {
	fn decision(&self, id: &str) -> Option<&DecisionState> {
		self.decisions.iter().find(|decision| decision.id == id)
	}

	/// The state of decision `id`, added if it is new. Past [`DECISIONS_KEPT`], the oldest
	/// closed decision makes room; an open one is never forgotten.
	fn decision_mut(&mut self, id: &str) -> &mut DecisionState {
		if let Some(at) = self.decisions.iter().position(|decision| decision.id == id) {
			return &mut self.decisions[at];
		}

		if self.decisions.len() >= DECISIONS_KEPT
			&& let Some(at) = self.decisions.iter().position(|decision| decision.closed)
		{
			self.decisions.remove(at);
		}

		self.decisions.push(DecisionState {
			id: id.to_owned(),
			reminders: 0,
			closed: false,
		});
		let last = self.decisions.len() - 1;
		&mut self.decisions[last]
	}

	/// Whether event `number` is the latest to set whether the incident is open, and takes
	/// that place if it is.
	fn sets(&mut self, number: u64) -> bool {
		let latest = number >= self.set_by;

		if latest {
			self.set_by = number;
		}

		latest
	}

	/// Folds in news that `event`, number `number`, told at `now`.
	fn tell(&mut self, event: &Event, now: i64, cooldown: i64, number: u64) {
		if number < self.since {
			return;
		}

		// Open again after the cooldown: a new occurrence, told from the start
		if event.signal == Signal::Opened
			&& number >= self.set_by
			&& self
				.resolved_at
				.is_some_and(|resolved_at| now - resolved_at >= cooldown)
		{
			*self = Self {
				since: number,
				..Self::default()
			};
		}

		self.touched = self.touched.max(now);

		match event.signal {
			Signal::Opened => {
				let latest = self.sets(number);
				self.told_now |= event.route() == Route::Immediate;

				if latest {
					self.resolved_at = None;
					self.category = Some(event.category);
				}

				if let Some(decision) = &event.decision {
					let decision = self.decision_mut(decision.id());
					decision.closed &= !latest;
				}
			}
			Signal::Escalated { level } => {
				self.level = self.level.max(level);
				self.told_now = true;

				if self.sets(number) {
					self.resolved_at = None;
				}
			}
			Signal::Reminder(reminder) => {
				self.decision_mut(decision_of(event)).reminders |= reminder.bit();
			}
			Signal::Resolved => {
				if self.sets(number) {
					self.resolved_at.get_or_insert(now);

					for decision in &mut self.decisions {
						decision.closed = true;
					}
				}
			}
		}
	}

	/// Folds in that `event`, number `number`, was seen again at `now` and told nothing new.
	///
	/// `expected_over` says whether the incident is over once the messages on their way are
	/// delivered: one of them may already open it again, and then this is no flap.
	fn see(&mut self, event: &Event, now: i64, number: u64, expected_over: bool) {
		self.touched = self.touched.max(now);

		// A flap: open once more, as the same incident. Only a flap sets anything: a repeat of
		// an open incident leaves the place of the latest event that set its state to that
		// event, which may still be on its way
		if event.signal == Signal::Opened
			&& expected_over
			&& self.resolved_at.is_some()
			&& number >= self.since
			&& self.sets(number)
		{
			self.resolved_at = None;
		}
	}
}

/// Whether an event is news.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Verdict {
	/// The owner has not heard this: send it.
	News,
	/// The owner has: send nothing.
	Repeat,
}

/// The id of the decision `event` is about, or the empty id.
fn decision_of(event: &Event) -> &str {
	event.decision.as_ref().map_or("", |decision| decision.id())
}

/// A message on its way: what it will tell once delivered.
#[derive(Debug)]
struct Claim {
	event: Event,
	at: i64,
}

/// The incidents the owner has heard of, the messages on their way, and the messages of the
/// last hour.
#[derive(Debug)]
pub(super) struct Ledger {
	/// What was delivered, or queued for the digest. Only a delivery changes it for a message.
	told: HashMap<IncidentKey, Record>,
	/// The messages on their way, by reservation.
	claims: BTreeMap<u64, Claim>,
	/// When each message of the last hour went out, and its reservation.
	sent: VecDeque<(i64, u64)>,
	cooldown: i64,
	flood_cap: usize,
	incidents_max: usize,
	/// The number of the last event taken in. A reservation is its event's number.
	numbered: u64,
}

impl Ledger {
	pub(super) fn new(cooldown: i64, flood_cap: usize, incidents_max: usize) -> Self {
		Self {
			told: HashMap::new(),
			claims: BTreeMap::new(),
			sent: VecDeque::new(),
			cooldown,
			flood_cap,
			incidents_max: incidents_max.max(1),
			numbered: 0,
		}
	}

	/// The next number of the sequence.
	fn number(&mut self) -> u64 {
		self.numbered += 1;
		self.numbered
	}

	/// The record of `incident` as it will be once every message on its way is delivered.
	fn expected(&self, incident: &IncidentKey) -> Option<Record> {
		let mut record = self.told.get(incident).cloned();

		for (number, claim) in &self.claims {
			if claim.event.incident == *incident {
				record.get_or_insert_with(Record::default).tell(
					&claim.event,
					claim.at,
					self.cooldown,
					*number,
				);
			}
		}

		record
	}

	/// Whether `event` is news at `now`, counting the messages on their way.
	pub(super) fn judge(&self, event: &Event, now: i64) -> Verdict {
		let Some(record) = self.expected(&event.incident) else {
			return match event.signal {
				// The end of something never told is not worth a line of its own
				Signal::Resolved => Verdict::Repeat,
				_ => Verdict::News,
			};
		};

		let news = match event.signal {
			Signal::Opened => {
				let new_decision = event
					.decision
					.as_ref()
					.is_some_and(|decision| record.decision(decision.id()).is_none());
				let new_category = record.category.is_some_and(|told| told != event.category);

				match record.resolved_at {
					Some(resolved_at) if now - resolved_at >= self.cooldown => true,
					// A flap, unless it now asks something it never asked
					Some(_) => new_decision,
					None => {
						new_decision
							|| new_category
							|| (event.route() == Route::Immediate && !record.told_now)
					}
				}
			}
			Signal::Escalated { level } => level > record.level,
			Signal::Reminder(reminder) => record
				.decision(decision_of(event))
				.is_none_or(|decision| decision.reminders & reminder.bit() == 0),
			Signal::Resolved => record.resolved_at.is_none(),
		};

		if news { Verdict::News } else { Verdict::Repeat }
	}

	/// Remembers `event` at `now` without a message of its own: a repeat, or a line queued for
	/// the digest.
	pub(super) fn note(&mut self, event: &Event, verdict: Verdict, now: i64) {
		let cooldown = self.cooldown;
		let number = self.number();

		match verdict {
			Verdict::News => {
				self.told
					.entry(event.incident.clone())
					.or_default()
					.tell(event, now, cooldown, number);
				self.prune(now, &event.incident);
			}
			// A repeat of what is only on its way leaves nothing told behind
			Verdict::Repeat => {
				let over = self
					.expected(&event.incident)
					.is_some_and(|record| record.resolved_at.is_some());

				if let Some(record) = self.told.get_mut(&event.incident) {
					record.see(event, now, number, over);
				}
			}
		}
	}

	/// Claims what `event` tells for a message on its way, counts it against the flood cap,
	/// and returns its reservation.
	pub(super) fn reserve(&mut self, event: &Event, now: i64) -> u64 {
		let reservation = self.number();
		self.claims.insert(
			reservation,
			Claim {
				event: event.clone(),
				at: now,
			},
		);
		self.sent.push_back((now, reservation));
		reservation
	}

	/// The message of `reservation` was delivered: what it claimed is told.
	pub(super) fn commit(&mut self, reservation: u64) {
		let Some(claim) = self.claims.remove(&reservation) else {
			return;
		};
		let cooldown = self.cooldown;

		self.told
			.entry(claim.event.incident.clone())
			.or_default()
			.tell(&claim.event, claim.at, cooldown, reservation);
		self.prune(claim.at, &claim.event.incident);
	}

	/// The message of `reservation` was not delivered: its claim and its count go, and nothing
	/// told changes.
	pub(super) fn release(&mut self, reservation: u64) {
		self.claims.remove(&reservation);

		if let Some(position) = self.sent.iter().position(|(_, sent)| *sent == reservation) {
			self.sent.remove(position);
		}
	}

	/// Whether one more message may go out at `now` under the flood cap.
	pub(super) fn flood_allows(&mut self, now: i64) -> bool {
		while self.sent.front().is_some_and(|(at, _)| now - at >= HOUR) {
			self.sent.pop_front();
		}

		self.sent.len() < self.flood_cap
	}

	/// How many incidents it remembers as told.
	pub(super) fn len(&self) -> usize {
		self.told.len()
	}

	/// How many messages are on their way.
	pub(super) fn in_flight(&self) -> usize {
		self.claims.len()
	}

	/// Keeps at most `incidents_max` incidents where it can, by forgetting ones that ended,
	/// never `keep`: those over for longer than the cooldown go first, then the ones heard of
	/// longest ago, ties broken by key. An incident still open is never forgotten, and neither
	/// is one a message on its way is about: forgotten, its delivery would bring it back as if
	/// it had never ended.
	fn prune(&mut self, now: i64, keep: &IncidentKey) {
		let excess = self.told.len().saturating_sub(self.incidents_max);

		if excess == 0 {
			return;
		}

		let cooldown = self.cooldown;
		let mut ranked: Vec<(bool, i64, IncidentKey)> = self
			.told
			.iter()
			.filter(|(key, _)| {
				*key != keep
					&& !self
						.claims
						.values()
						.any(|claim| claim.event.incident == **key)
			})
			.filter_map(|(key, record)| {
				let resolved_at = record.resolved_at?;
				Some((now - resolved_at < cooldown, record.touched, key.clone()))
			})
			.collect();
		ranked.sort_unstable();

		for (_, _, key) in ranked.into_iter().take(excess) {
			self.told.remove(&key);
		}
	}
}
