//! Pure badge, issue and aggregate classification shared by both library reads.

use super::answers::{ContentFilter, ContentStatus};
use ContentStatus::{
	Available, Downloading, Failed, ImportBlocked, Importing, Missing, Partial, Queued, Stalled,
	Unmonitored, Upcoming,
};

pub(super) const STATUSES: [ContentStatus; 11] = [
	Available,
	Partial,
	Downloading,
	Queued,
	Importing,
	Stalled,
	ImportBlocked,
	Failed,
	Missing,
	Upcoming,
	Unmonitored,
];

pub(super) fn filter(status: ContentStatus) -> ContentFilter {
	match status {
		Available => ContentFilter::Available,
		Partial => ContentFilter::Partial,
		Downloading => ContentFilter::Downloading,
		Queued => ContentFilter::Queued,
		Importing => ContentFilter::Importing,
		Stalled => ContentFilter::Stalled,
		ImportBlocked => ContentFilter::ImportBlocked,
		Failed => ContentFilter::Failed,
		Missing => ContentFilter::Missing,
		Upcoming => ContentFilter::Upcoming,
		Unmonitored => ContentFilter::Unmonitored,
	}
}

pub(super) fn normalized(state: &str) -> String {
	state
		.chars()
		.filter(char::is_ascii_alphanumeric)
		.flat_map(char::to_lowercase)
		.collect()
}

#[derive(Debug, Default)]
pub(super) struct QueueState {
	pub tracked: String,
	/// The app reports a warning or an error with the row.
	pub troubled: bool,
	pub transfer: Option<String>,
	pub ghost: bool,
	pub cause: bool,
}
impl QueueState {
	pub fn failed(&self) -> bool {
		matches!(
			normalized(&self.tracked).as_str(),
			"failed" | "failedpending"
		) || matches!(self.transfer.as_deref(), Some("error" | "missing_files"))
			|| self.ghost
	}
	/// Older apps have no state of their own for a blocked import: they report a pending one
	/// with a warning or an error.
	pub fn blocked(&self) -> bool {
		match normalized(&self.tracked).as_str() {
			"importblocked" => true,
			"importpending" => self.troubled,
			_ => false,
		}
	}
}

pub(super) fn item(
	file: bool,
	monitored: bool,
	aired: bool,
	state: Option<&str>,
	queue: &[&QueueState],
) -> ContentStatus {
	if file {
		return Available;
	}
	if queue.iter().any(|q| q.failed()) {
		return Failed;
	}
	if state == Some("import_blocked") || queue.iter().any(|q| q.blocked()) {
		return ImportBlocked;
	}
	let status = match state {
		Some("not_due") => Some(Upcoming),
		Some("wanted" | "searching" | "no_release" | "rejected_by_profile") => Some(Missing),
		Some("grabbed") => Some(Queued),
		Some("no_metadata" | "downloading") => Some(
			if queue.iter().any(|q| q.transfer.is_some())
				&& queue
					.iter()
					.filter_map(|q| q.transfer.as_deref())
					.all(|state| matches!(state, "queued" | "paused"))
			{
				Queued
			} else {
				Downloading
			},
		),
		Some("stalled") => Some(Stalled),
		Some("downloaded") => Some(Importing),
		_ => None,
	};
	if let Some(status) = status
		&& (queue.is_empty() || !matches!(status, Upcoming | Missing))
	{
		return status;
	}

	if !queue.is_empty() {
		for badge in [Stalled, Downloading, Importing, Queued] {
			if queue.iter().any(|q| queue_badge(q) == badge) {
				return badge;
			}
		}
	}

	if !monitored {
		Unmonitored
	} else if aired {
		Missing
	} else {
		Upcoming
	}
}

fn queue_badge(queue: &QueueState) -> ContentStatus {
	match queue.transfer.as_deref() {
		Some("queued" | "paused") => Queued,
		Some("stalled") => Stalled,
		Some("seeding" | "completed") => Importing,
		None if matches!(
			normalized(&queue.tracked).as_str(),
			"importpending" | "importing"
		) =>
		{
			Importing
		}
		_ => Downloading,
	}
}

pub(super) fn issue(
	status: ContentStatus,
	overdue: bool,
	incident: bool,
	queue: &[&QueueState],
) -> bool {
	matches!(status, Failed | ImportBlocked | Stalled)
		|| overdue
		|| incident
		|| queue.iter().any(|q| q.cause || q.failed() || q.blocked())
}

pub(super) fn aggregate(
	counts: &[super::answers::ContentStatusCount],
	monitored: bool,
) -> ContentStatus {
	let has = |s| counts.iter().any(|c| c.status == filter(s) && c.count > 0);
	for s in [
		Failed,
		ImportBlocked,
		Stalled,
		Downloading,
		Importing,
		Queued,
	] {
		if has(s) {
			return s;
		}
	}
	if has(Missing) {
		return if has(Available) { Partial } else { Missing };
	}
	for s in [Available, Upcoming] {
		if has(s) {
			return s;
		}
	}
	if counts.is_empty() && monitored {
		Upcoming
	} else {
		Unmonitored
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	#[test]
	fn content_item_precedence() {
		for (file, monitored, aired, state, expected) in [
			(true, false, true, Some("stalled"), Available),
			(false, true, true, Some("grabbed"), Queued),
			(false, true, true, Some("no_metadata"), Downloading),
			(false, true, true, Some("downloaded"), Importing),
			(false, true, false, None, Upcoming),
			(false, true, true, None, Missing),
			(false, false, true, None, Unmonitored),
		] {
			assert_eq!(item(file, monitored, aired, state, &[]), expected);
		}
		let q = QueueState {
			tracked: "FAILED_pending".into(),
			..QueueState::default()
		};
		assert_eq!(item(false, true, false, Some("not_due"), &[&q]), Failed);
		assert!(issue(Available, false, false, &[&q]));
	}
	#[test]
	fn content_queue_and_item_states_follow_the_precedence_table() {
		for (state, expected) in [
			("not_due", Upcoming),
			("wanted", Missing),
			("searching", Missing),
			("no_release", Missing),
			("rejected_by_profile", Missing),
			("grabbed", Queued),
			("no_metadata", Downloading),
			("downloading", Downloading),
			("stalled", Stalled),
			("downloaded", Importing),
			("import_blocked", ImportBlocked),
		] {
			assert_eq!(
				item(false, true, true, Some(state), &[]),
				expected,
				"{state}"
			);
		}
		for (tracked, transfer, ghost, expected) in [
			("FailedPending", None, false, Failed),
			("failed_pending", None, false, Failed),
			("ok", Some("error"), false, Failed),
			("ok", Some("missing_files"), false, Failed),
			("ok", None, true, Failed),
			("import-blocked", None, false, ImportBlocked),
			("ok", Some("queued"), false, Queued),
			("ok", Some("paused"), false, Queued),
			("ok", Some("stalled"), false, Stalled),
			("ok", Some("seeding"), false, Importing),
			("ok", Some("completed"), false, Importing),
			("importPending", None, false, Importing),
			("importing", None, false, Importing),
			("ok", None, false, Downloading),
			("importing", Some("unknown"), false, Downloading),
		] {
			let q = QueueState {
				tracked: tracked.into(),
				troubled: false,
				transfer: transfer.map(str::to_owned),
				ghost,
				cause: false,
			};
			assert_eq!(item(false, true, false, None, &[&q]), expected, "{q:?}");
			assert_eq!(
				item(false, true, false, Some("not_due"), &[&q]),
				expected,
				"live queue: {q:?}"
			);
			assert_eq!(
				item(true, true, false, Some("import_blocked"), &[&q]),
				Available
			);
		}
		let queued = QueueState {
			transfer: Some("paused".into()),
			..QueueState::default()
		};
		assert_eq!(
			item(false, true, true, Some("downloading"), &[&queued]),
			Queued
		);
		let unjoined = QueueState::default();
		assert_eq!(
			item(
				false,
				true,
				true,
				Some("downloading"),
				&[&queued, &unjoined]
			),
			Queued
		);
		assert!(issue(Available, true, false, &[]));
		assert!(issue(Available, false, true, &[]));
		let old_block = QueueState {
			tracked: "importPending".into(),
			troubled: true,
			..QueueState::default()
		};
		assert_eq!(
			item(false, true, true, Some("downloaded"), &[&old_block]),
			ImportBlocked
		);
		assert!(issue(Available, false, false, &[&old_block]));
		let caused = QueueState {
			cause: true,
			..QueueState::default()
		};
		assert!(issue(Available, false, false, &[&caused]));
	}
	#[test]
	fn content_aggregate_preserves_priority_and_available_gaps() {
		let counts = |statuses: &[ContentStatus]| {
			statuses
				.iter()
				.map(|s| super::super::answers::ContentStatusCount {
					status: filter(*s),
					count: 1,
				})
				.collect::<Vec<_>>()
		};
		let priority = [
			Failed,
			ImportBlocked,
			Stalled,
			Downloading,
			Importing,
			Queued,
		];
		for (index, expected) in priority.iter().enumerate() {
			assert_eq!(aggregate(&counts(&priority[index..]), true), *expected);
		}
		for (items, monitored, expected) in [
			(vec![Missing, Available], true, Partial),
			(vec![Missing, Unmonitored], true, Missing),
			(vec![Available, Unmonitored], true, Available),
			(vec![Upcoming, Unmonitored], true, Upcoming),
			(vec![], true, Upcoming),
			(vec![], false, Unmonitored),
			(vec![Unmonitored], true, Unmonitored),
		] {
			assert_eq!(aggregate(&counts(&items), monitored), expected);
		}
	}
}
