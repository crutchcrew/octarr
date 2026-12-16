//! Whether an import landed, read from the episodes and never from what the command said.
//!
//! The arr can end a manual import with a failure after it imported every file, and it can end
//! one with success while it skipped them. So the command only says when to look: an import
//! landed when every episode it was for has a file, and a new one where it replaced a file.

use std::collections::BTreeMap;

use super::arr::{CommandState, FileId};

/// What a read-back makes of an import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reading {
	/// Every episode has its new file.
	Landed(String),
	/// The command ended and some episode has no new file.
	Missing(String),
	/// The command still runs and some episode has no new file yet.
	Waiting,
}

/// The episodes of `wanted` that have no new file: none now, or the same one as `before`.
#[must_use]
pub fn without_new_file(
	before: &BTreeMap<i64, Option<FileId>>,
	after: &BTreeMap<i64, Option<FileId>>,
	wanted: &[i64],
) -> Vec<i64> {
	wanted
		.iter()
		.copied()
		.filter(|episode| {
			let now = after.get(episode).copied().flatten();
			let then = before.get(episode).copied().flatten();

			now.is_none() || now == then
		})
		.collect()
}

/// What the command's state and the episodes' files say about an import.
#[must_use]
pub fn judge(command: CommandState, missing: &[i64], wanted: usize) -> Reading {
	if missing.is_empty() {
		let note = if command == CommandState::Failed {
			" The command reported a failure, but the files are there: the import landed."
		} else {
			""
		};

		return Reading::Landed(format!(
			"Each of the {wanted} episode(s) has its new file.{note}"
		));
	}

	match command {
		CommandState::Waiting => Reading::Waiting,
		CommandState::Completed => Reading::Missing(format!(
			"The command reported success, yet {} of the {wanted} episode(s) have no new file.",
			missing.len()
		)),
		CommandState::Failed => Reading::Missing(format!(
			"The command failed, and {} of the {wanted} episode(s) have no new file.",
			missing.len()
		)),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn the_episodes_decide_whatever_the_command_said() {
		let before = BTreeMap::from([(1, None), (2, Some(7))]);
		let landed = BTreeMap::from([(1, Some(8)), (2, Some(9))]);
		let half = BTreeMap::from([(1, Some(8)), (2, Some(7))]);

		let failed_but_there = judge(
			CommandState::Failed,
			&without_new_file(&before, &landed, &[1, 2]),
			2,
		);
		let succeeded_but_not_there = judge(
			CommandState::Completed,
			&without_new_file(&before, &half, &[1, 2]),
			2,
		);
		let still_running = judge(
			CommandState::Waiting,
			&without_new_file(&before, &half, &[1, 2]),
			2,
		);

		assert!(matches!(failed_but_there, Reading::Landed(_)));
		assert!(matches!(succeeded_but_not_there, Reading::Missing(_)));
		assert_eq!(still_running, Reading::Waiting);
	}
}
