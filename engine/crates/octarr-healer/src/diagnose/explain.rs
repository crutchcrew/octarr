//! "Why is it missing?": one sentence and the evidence behind it, for any item at any time.

use crate::cause::Cause;
use crate::state::{ItemKey, ItemState};

use super::evidence::{Evidence, format_time};
use super::model::ItemInput;

/// The answer to "why is it missing?" for one item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Explanation {
	/// The item.
	pub item: ItemKey,
	/// Its state, or `None` when nobody monitors it.
	pub state: Option<ItemState>,
	/// The cause the sentence names, if it names one.
	pub cause: Option<Cause>,
	/// One sentence, ending in a full stop.
	pub sentence: String,
	/// The fields the answer rests on.
	pub evidence: Vec<Evidence>,
}

/// The description of a cause as the middle of a sentence.
fn lowered(cause: Cause) -> String {
	let description = cause.description();
	let mut chars = description.chars();
	chars.next().map_or_else(String::new, |first| {
		first.to_lowercase().chain(chars).collect()
	})
}

/// Explains an item whose cause, if any, has been worked out.
pub(super) fn explain(
	input: &ItemInput,
	cause: Option<Cause>,
	evidence: Vec<Evidence>,
) -> Explanation {
	let item = input.key();
	let Some(derived) = input.derived else {
		return Explanation {
			item,
			state: None,
			cause: Some(Cause::NotCounted),
			sentence: format!(
				"Not tracked: {} ({}).",
				lowered(Cause::NotCounted),
				Cause::NotCounted
			),
			evidence,
		};
	};
	let state = derived.state;
	let (cause, sentence) = if derived.flags.excluded() {
		(
			None,
			"Left alone: the owner took it out of healer's hands.".to_owned(),
		)
	} else if state == ItemState::NotDue {
		let when = derived.due_at.map_or_else(
			|| "no date is announced yet".to_owned(),
			|due| format!("expected {}", format_time(due)),
		);
		(
			Some(Cause::RequestNotDue),
			format!("Not due yet: {when} ({}).", Cause::RequestNotDue),
		)
	} else if let Some(cause) = cause {
		let lead = if state.has_file() {
			"Not complete"
		} else {
			"Missing"
		};
		(
			Some(cause),
			format!("{lead}: {} ({cause}).", lowered(cause)),
		)
	} else if state == ItemState::Complete {
		(
			None,
			"Nothing is missing: it is in the library and has passed its checks.".to_owned(),
		)
	} else {
		let lead = if state.has_file() {
			"In the library"
		} else {
			"On its way"
		};
		let budget = input.budget.map_or_else(String::new, |check| {
			format!(
				", within its {} budget until {}",
				check.rule,
				format_time(check.deadline)
			)
		});
		(None, format!("{lead}: {state}{budget}."))
	};
	Explanation {
		item,
		state: Some(state),
		cause,
		sentence,
		evidence,
	}
}
