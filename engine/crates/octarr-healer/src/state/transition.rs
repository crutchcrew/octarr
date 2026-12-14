//! What changed for an item between two passes.

use super::budget::{BudgetCheck, BudgetRule};
use super::item::{Derived, ItemState};

/// Where an item stood at the end of a pass: the part of a pass's result that the next pass
/// compares itself with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Standing {
	/// The item's state.
	pub state: ItemState,
	/// The budget rule the item is overdue under, if it is overdue.
	pub overdue: Option<BudgetRule>,
}

impl Standing {
	/// The standing that a derived state and its budget check amount to.
	#[must_use]
	pub fn new(derived: &Derived, check: Option<&BudgetCheck>) -> Self {
		Self {
			state: derived.state,
			overdue: check.and_then(BudgetCheck::overdue_rule),
		}
	}
}

/// Something that happened to an item between two passes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Event {
	/// The item is in a different state, or was seen for the first time.
	StateChanged {
		/// The state it was in, or `None` when the item is new.
		from: Option<ItemState>,
		/// The state it is in now.
		to: ItemState,
	},
	/// The item left `not_due`.
	BecameDue,
	/// The item is inside its budget again, or left the state the budget belonged to.
	Recovered {
		/// The rule it had been overdue under.
		rule: BudgetRule,
	},
	/// The item ran out of a budget.
	BecameOverdue {
		/// The rule it is overdue under.
		rule: BudgetRule,
	},
}

/// The events of one item in one pass. At most four, and none is allocated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Events {
	events: [Option<Event>; 4],
	next: usize,
}

impl Iterator for Events {
	type Item = Event;

	fn next(&mut self) -> Option<Event> {
		while let Some(slot) = self.events.get(self.next) {
			self.next += 1;
			if slot.is_some() {
				return *slot;
			}
		}
		None
	}
}

/// The events that take an item from its `previous` standing to its `current` one.
///
/// `previous` is `None` the first time the item is seen. The events come in a fixed order:
///
/// 1. [`Event::StateChanged`], when the state differs or the item is new. Whoever stores the
///    first and the last observation of each state closes one record and opens the next on it.
/// 2. [`Event::BecameDue`], when the previous state was `not_due` and the current one is not.
///    An item that is already due when it is first seen gets none: its due time is in
///    [`Derived::due_at`].
/// 3. [`Event::Recovered`], when the item was overdue under a rule and no longer is under that
///    rule.
/// 4. [`Event::BecameOverdue`], when the item is overdue under a rule it was not overdue under
///    before. Passing from one overdue rule straight to another gives both a recovery and a new
///    overdue event, so every cause gets its own beginning and end.
///
/// Two equal standings give no events. An observation that stops being an item, because it is
/// no longer monitored, has no standing and gets no events; its record is the caller's to close.
#[must_use]
pub fn transitions(previous: Option<Standing>, current: Standing) -> Events {
	let was = previous.map(|previous| previous.state);
	let was_overdue = previous.and_then(|previous| previous.overdue);

	let state_changed = (was != Some(current.state)).then_some(Event::StateChanged {
		from: was,
		to: current.state,
	});
	let became_due = (was == Some(ItemState::NotDue) && current.state != ItemState::NotDue)
		.then_some(Event::BecameDue);
	let (recovered, became_overdue) = if was_overdue == current.overdue {
		(None, None)
	} else {
		(
			was_overdue.map(|rule| Event::Recovered { rule }),
			current.overdue.map(|rule| Event::BecameOverdue { rule }),
		)
	};

	Events {
		events: [state_changed, became_due, recovered, became_overdue],
		next: 0,
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn standing(state: ItemState, overdue: Option<BudgetRule>) -> Standing {
		Standing { state, overdue }
	}

	#[test]
	fn a_new_item_only_reports_its_state() {
		let current = standing(ItemState::Wanted, None);

		let events: Vec<Event> = transitions(None, current).collect();

		assert_eq!(
			events,
			[Event::StateChanged {
				from: None,
				to: ItemState::Wanted
			}]
		);
	}

	#[test]
	fn nothing_changed_means_no_events() {
		let cases = [
			standing(ItemState::NotDue, None),
			standing(ItemState::Downloading, None),
			standing(ItemState::Stalled, Some(BudgetRule::Stalled)),
		];

		for same in cases {
			assert_eq!(transitions(Some(same), same).count(), 0, "{same:?}");
		}
	}

	#[test]
	fn leaving_not_due_is_a_state_change_and_a_due_event() {
		let previous = standing(ItemState::NotDue, None);
		let cases = [ItemState::Wanted, ItemState::Grabbed, ItemState::Imported];

		for to in cases {
			let events: Vec<Event> = transitions(Some(previous), standing(to, None)).collect();

			let changed = Event::StateChanged {
				from: Some(ItemState::NotDue),
				to,
			};
			assert_eq!(events, [changed, Event::BecameDue], "{to}");
		}
	}

	#[test]
	fn running_out_of_a_budget_is_reported_once() {
		let inside = standing(ItemState::Stalled, None);
		let overdue = standing(ItemState::Stalled, Some(BudgetRule::Stalled));

		let first: Vec<Event> = transitions(Some(inside), overdue).collect();
		let second: Vec<Event> = transitions(Some(overdue), overdue).collect();

		assert_eq!(
			first,
			[Event::BecameOverdue {
				rule: BudgetRule::Stalled
			}]
		);
		assert_eq!(second, []);
	}

	#[test]
	fn moving_on_recovers_an_overdue_item() {
		let previous = standing(ItemState::Stalled, Some(BudgetRule::Stalled));
		let current = standing(ItemState::Downloading, None);

		let events: Vec<Event> = transitions(Some(previous), current).collect();

		assert_eq!(
			events,
			[
				Event::StateChanged {
					from: Some(ItemState::Stalled),
					to: ItemState::Downloading
				},
				Event::Recovered {
					rule: BudgetRule::Stalled
				},
			]
		);
	}

	#[test]
	fn recovering_inside_the_same_state_is_only_a_recovery() {
		let previous = standing(ItemState::NoRelease, Some(BudgetRule::BacklogSearch));
		let current = standing(ItemState::NoRelease, None);

		let events: Vec<Event> = transitions(Some(previous), current).collect();

		assert_eq!(
			events,
			[Event::Recovered {
				rule: BudgetRule::BacklogSearch
			}]
		);
	}

	#[test]
	fn one_overdue_rule_giving_way_to_another_closes_the_first() {
		let previous = standing(ItemState::Visible, Some(BudgetRule::FileCheck));
		let current = standing(ItemState::Visible, Some(BudgetRule::Subtitles));

		let events: Vec<Event> = transitions(Some(previous), current).collect();

		assert_eq!(
			events,
			[
				Event::Recovered {
					rule: BudgetRule::FileCheck
				},
				Event::BecameOverdue {
					rule: BudgetRule::Subtitles
				},
			]
		);
	}

	#[test]
	fn all_four_events_come_in_order() {
		let previous = standing(ItemState::NotDue, Some(BudgetRule::FirstSearch));
		let current = standing(ItemState::Downloaded, Some(BudgetRule::Import));

		let events: Vec<Event> = transitions(Some(previous), current).collect();

		assert_eq!(
			events,
			[
				Event::StateChanged {
					from: Some(ItemState::NotDue),
					to: ItemState::Downloaded
				},
				Event::BecameDue,
				Event::Recovered {
					rule: BudgetRule::FirstSearch
				},
				Event::BecameOverdue {
					rule: BudgetRule::Import
				},
			]
		);
	}
}
