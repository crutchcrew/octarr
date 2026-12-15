//! The path of a request from the request app to something playable, one stage at a time.
//!
//! A [`Timeline`] keeps the first time each stage was seen. It only ever moves a time earlier,
//! so a timeline merged with what was stored before a restart keeps its history, and the stages
//! it holds are always in order. Endings and recoveries are kept as timestamped events, and the
//! latest one wins, so a stale look at the request can never bring back a failure it recovered
//! from.

use std::time::Duration;

use super::jellyfin::PresenceReport;
use super::model::human_duration;
use crate::cause::Cause;
use crate::diagnose::ActionClass;
use crate::state::Timestamp;

/// A stage on the way from a request to a playable title, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Stage {
	Requested,
	Approved,
	/// The arr has the title and monitors it.
	Monitored,
	Grabbed,
	Downloading,
	Imported,
	/// The media server lists it.
	InLibrary,
	/// It passed the audit of its file and has its subtitles.
	Complete,
}

impl Stage {
	pub const ALL: [Self; 8] = [
		Self::Requested,
		Self::Approved,
		Self::Monitored,
		Self::Grabbed,
		Self::Downloading,
		Self::Imported,
		Self::InLibrary,
		Self::Complete,
	];

	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Requested => "requested",
			Self::Approved => "approved",
			Self::Monitored => "monitored",
			Self::Grabbed => "grabbed",
			Self::Downloading => "downloading",
			Self::Imported => "imported",
			Self::InLibrary => "in_library",
			Self::Complete => "complete",
		}
	}

	const fn index(self) -> usize {
		self as usize
	}
}

/// How a request ended without reaching the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Ending {
	Declined,
	Failed,
}

/// Something that happened to a request besides reaching a stage.
///
/// The order breaks a tie between two events at the same second: a recovery wins over the
/// ending it recovers from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EventKind {
	Ended(Ending),
	Recovered,
}

/// An event and when it was seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RequestEvent {
	pub at: Timestamp,
	pub kind: EventKind,
}

/// The first time each stage was seen for one request, and its latest event.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Timeline {
	stamps: [Option<Timestamp>; 8],
	latest: Option<RequestEvent>,
}

impl Timeline {
	#[must_use]
	pub fn new() -> Self {
		Self::default()
	}

	/// When the stage was first seen.
	#[must_use]
	pub fn reached(&self, stage: Stage) -> Option<Timestamp> {
		self.stamps[stage.index()]
	}

	/// The furthest stage reached.
	#[must_use]
	pub fn current(&self) -> Option<Stage> {
		Stage::ALL
			.into_iter()
			.rev()
			.find(|stage| self.reached(*stage).is_some())
	}

	/// The latest event, an ending or a recovery.
	#[must_use]
	pub const fn latest_event(&self) -> Option<RequestEvent> {
		self.latest
	}

	/// The ending the request is in, unless it has recovered since.
	#[must_use]
	pub fn ending(&self) -> Option<(Ending, Timestamp)> {
		match self.latest? {
			RequestEvent {
				at,
				kind: EventKind::Ended(ending),
			} => Some((ending, at)),
			RequestEvent {
				kind: EventKind::Recovered,
				..
			} => None,
		}
	}

	/// Every reached stage with its time, in order.
	pub fn stages(&self) -> impl Iterator<Item = (Stage, Timestamp)> + '_ {
		Stage::ALL
			.into_iter()
			.filter_map(|stage| Some((stage, self.reached(stage)?)))
	}

	/// Records that the stage, and so every stage before it, has been reached by `at`.
	///
	/// A stage seen earlier keeps its earlier time.
	pub fn record(&mut self, stage: Stage, at: Timestamp) {
		for stamp in &mut self.stamps[..=stage.index()] {
			*stamp = Some(stamp.map_or(at, |known| known.min(at)));
		}
		self.settle();
	}

	/// Records an event. The later one of it and the event on record is kept.
	pub fn note(&mut self, event: RequestEvent) {
		self.latest = self.latest.max(Some(event));
	}

	/// Takes in a timeline kept elsewhere, such as the one stored before a restart: each stage
	/// keeps the earlier of the two times, and the later of the two events wins.
	pub fn merge(&mut self, other: &Self) {
		for (stamp, theirs) in self.stamps.iter_mut().zip(other.stamps) {
			*stamp = match (*stamp, theirs) {
				(Some(a), Some(b)) => Some(a.min(b)),
				(known, None) | (None, known) => known,
			};
		}
		if let Some(event) = other.latest {
			self.note(event);
		}
		self.settle();
	}

	/// Keeps the reached stages a run from the start, each no later than the next.
	fn settle(&mut self) {
		let mut later: Option<Timestamp> = None;
		for stamp in self.stamps.iter_mut().rev() {
			match (*stamp, later) {
				(Some(time), Some(next)) => *stamp = Some(time.min(next)),
				(None, Some(next)) => *stamp = Some(next),
				_ => {}
			}
			later = *stamp;
		}
	}

	/// Records what one look at the request app, the arr and healer's items showed at `now`.
	pub fn observe(&mut self, snapshot: &RequestSnapshot, now: Timestamp) {
		self.record(Stage::Requested, snapshot.requested_at);
		let ended = |ending, at| RequestEvent {
			at,
			kind: EventKind::Ended(ending),
		};
		let recovered = RequestEvent {
			at: now,
			kind: EventKind::Recovered,
		};
		match snapshot.status {
			RequestStatus::Pending => {}
			RequestStatus::Approved => {
				self.record(Stage::Approved, snapshot.decided_at.unwrap_or(now));
				if matches!(self.ending(), Some((Ending::Declined, _))) {
					self.note(recovered);
				}
			}
			RequestStatus::Declined => {
				self.note(ended(Ending::Declined, snapshot.decided_at.unwrap_or(now)));
			}
			RequestStatus::Failed => self.note(ended(Ending::Failed, now)),
		}
		if matches!(snapshot.arr, ArrRecord::Present { monitored: true }) {
			self.record(Stage::Monitored, now);
		}
		if let Some(slowest) = snapshot.in_scope().map(|item| item.stage).min() {
			self.record(slowest, now);
		}
		if snapshot.status != RequestStatus::Failed
			&& matches!(snapshot.arr, ArrRecord::Present { .. })
			&& matches!(self.ending(), Some((Ending::Failed, _)))
		{
			self.note(recovered);
		}
	}
}

/// The request's own status in the request app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestStatus {
	Pending,
	Approved,
	Declined,
	Failed,
}

/// The title's availability as the request app shows it, for the whole title.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaStatus {
	Unknown,
	Pending,
	Processing,
	PartiallyAvailable,
	Available,
}

/// What the arr has for the title.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrRecord {
	Absent,
	Present { monitored: bool },
}

/// What the request asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestScope {
	/// A movie, or every season of a series.
	Title,
	Seasons(Vec<u32>),
}

/// The furthest stage one due item of the title has reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ItemProgress {
	/// The item's season, for an episode.
	pub season: Option<u32>,
	/// A stage before `Monitored` is read as `Monitored`.
	pub stage: Stage,
}

/// One look at a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestSnapshot {
	pub request: u64,
	pub status: RequestStatus,
	pub media: MediaStatus,
	pub scope: RequestScope,
	pub requested_at: Timestamp,
	/// When it was approved or declined, as the request app records it.
	pub decided_at: Option<Timestamp>,
	pub arr: ArrRecord,
	/// Every due item of the title, requested or not.
	pub items: Vec<ItemProgress>,
	/// How often octarr has retried the request already.
	pub retries: u8,
	/// When this look was taken.
	pub observed_at: Timestamp,
}

impl RequestSnapshot {
	/// The items the request asked for.
	fn in_scope(&self) -> impl Iterator<Item = &ItemProgress> {
		self.items
			.iter()
			.filter(|item| match (&self.scope, item.season) {
				(RequestScope::Title, _) | (RequestScope::Seasons(_), None) => true,
				(RequestScope::Seasons(seasons), Some(season)) => seasons.contains(&season),
			})
	}
}

/// Whether what the media server lists can be trusted this pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaVisibility {
	Known,
	/// The server is down, or its listing is cut short or empty: absence means nothing.
	Outage,
}

impl MediaVisibility {
	/// The visibility the presence check found.
	#[must_use]
	pub const fn of(report: &PresenceReport) -> Self {
		if report.outage.is_some() {
			Self::Outage
		} else {
			Self::Known
		}
	}
}

/// The limits the request checks work within.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestPolicy {
	/// How long an approved request may take to show up in the arr.
	pub arr_grace: Duration,
	pub max_retries: u8,
}

impl Default for RequestPolicy {
	fn default() -> Self {
		Self {
			arr_grace: Duration::from_mins(15),
			max_retries: 3,
		}
	}
}

/// Something stuck about a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestFinding {
	/// Approved, but the arr never got the title.
	NotCreated { retries: u8, escalate: bool },
	/// The arr has the title but does not monitor it.
	NotMonitored,
	/// The request app says it is still on its way while everything is playable.
	ShownPending { media: MediaStatus },
	/// The request app says it is available while requested items are not.
	ShownAvailable { playable: usize, total: usize },
}

impl RequestFinding {
	#[must_use]
	pub const fn cause(self) -> Cause {
		match self {
			Self::NotCreated { .. } | Self::NotMonitored => Cause::RequestNotCreated,
			Self::ShownPending { .. } | Self::ShownAvailable { .. } => Cause::AvailabilityDrift,
		}
	}

	#[must_use]
	pub const fn class(self) -> ActionClass {
		match self {
			Self::NotCreated { escalate: true, .. } => ActionClass::Escalate,
			_ => ActionClass::A1,
		}
	}
}

/// Where a request stands and what comes next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestAssessment {
	pub request: u64,
	pub stage: Option<Stage>,
	pub ending: Option<Ending>,
	/// Some requested items are playable and some are not.
	pub partial: bool,
	/// Retries and availability checks are held while the media server's listing cannot be
	/// trusted.
	pub held: bool,
	pub findings: Vec<RequestFinding>,
	/// One sentence for the owner.
	pub next_step: String,
}

/// Says where a request stands, what is stuck about it and what happens next.
///
/// The snapshot is applied to a copy of the timeline at the time it was taken, and retries
/// follow the ending that results: a fresh failure counts even against an empty timeline, and a
/// failure taken before a recovery the timeline has seen asks for nothing.
///
/// While the media server's listing cannot be trusted, nothing is retried and availability is
/// not compared: an item it cannot list is not taken as absent, so no request is re-created for
/// something already there.
#[must_use]
pub fn assess_request(
	snapshot: &RequestSnapshot,
	timeline: &Timeline,
	visibility: MediaVisibility,
	policy: &RequestPolicy,
	now: Timestamp,
) -> RequestAssessment {
	let mut effective = timeline.clone();
	effective.observe(snapshot, snapshot.observed_at);
	let timeline = &effective;
	let playable = |item: &&ItemProgress| item.stage >= Stage::InLibrary;
	let total = snapshot.in_scope().count();
	let ready = snapshot.in_scope().filter(playable).count();
	let all_ready = !snapshot.items.is_empty() && snapshot.items.iter().all(|item| playable(&item));
	let held = visibility == MediaVisibility::Outage;
	let mut findings = Vec::new();

	let approved_for = snapshot
		.decided_at
		.or_else(|| timeline.reached(Stage::Approved))
		.and_then(|at| now.duration_since(at));
	// The timeline decides, not the snapshot: a failure the timeline has seen recover from is
	// over, however stale a look at the request says otherwise, and a title the arr has been
	// seen to monitor was created.
	let overdue = match timeline.ending() {
		Some((Ending::Failed, _)) => true,
		Some((Ending::Declined, _)) => false,
		None => {
			snapshot.status == RequestStatus::Approved
				&& snapshot.arr == ArrRecord::Absent
				&& timeline.reached(Stage::Monitored).is_none()
				&& approved_for.is_some_and(|waited| waited >= policy.arr_grace)
		}
	};
	if overdue && !held {
		findings.push(RequestFinding::NotCreated {
			retries: snapshot.retries,
			escalate: snapshot.retries >= policy.max_retries,
		});
	}
	if snapshot.status == RequestStatus::Approved
		&& snapshot.arr == (ArrRecord::Present { monitored: false })
	{
		findings.push(RequestFinding::NotMonitored);
	}

	if !held && total > 0 {
		let drift = match snapshot.media {
			MediaStatus::Pending | MediaStatus::Processing if ready == total => {
				Some(RequestFinding::ShownPending {
					media: snapshot.media,
				})
			}
			// The request app's partial status is for the whole title.
			MediaStatus::PartiallyAvailable if all_ready => Some(RequestFinding::ShownPending {
				media: snapshot.media,
			}),
			MediaStatus::Available if ready < total => Some(RequestFinding::ShownAvailable {
				playable: ready,
				total,
			}),
			_ => None,
		};
		findings.extend(drift);
	}

	let ending = timeline.ending().map(|(ending, _)| ending);
	let stage = timeline.current();
	let next_step = if held && findings.is_empty() && overdue {
		"The media server's library cannot be read right now. Holding the retry until it can."
			.to_owned()
	} else {
		next_step(snapshot, stage, ending, &findings, approved_for, policy)
	};
	RequestAssessment {
		request: snapshot.request,
		stage,
		ending,
		partial: ready > 0 && ready < total,
		held,
		next_step,
		findings,
	}
}

fn next_step(
	snapshot: &RequestSnapshot,
	stage: Option<Stage>,
	ending: Option<Ending>,
	findings: &[RequestFinding],
	approved_for: Option<Duration>,
	policy: &RequestPolicy,
) -> String {
	if let Some(finding) = findings.first() {
		return match *finding {
			RequestFinding::NotCreated {
				escalate: true,
				retries,
			} => format!(
				"The arr never got this title, after {retries} retries. It needs a look by hand."
			),
			RequestFinding::NotCreated { retries, .. } => {
				let waited = approved_for.map_or_else(String::new, |waited| {
					format!(" {} after approval", human_duration(waited))
				});
				format!(
					"The arr does not have this title{waited}. Retrying the request (try {} of \
					 {}).",
					retries.saturating_add(1),
					policy.max_retries
				)
			}
			RequestFinding::NotMonitored => {
				"The arr has this title but does not monitor it. Turning monitoring on.".to_owned()
			}
			RequestFinding::ShownPending { .. } => "Everything is playable, but the request still \
			                                        shows as on its way. Running the \
			                                        availability sync."
				.to_owned(),
			RequestFinding::ShownAvailable { playable, total } => format!(
				"The request shows as available, but only {playable} of {total} are playable. \
				 Running the availability sync and a scan."
			),
		};
	}
	match (ending, stage) {
		(Some(Ending::Declined), _) => "The request was declined.".to_owned(),
		(Some(Ending::Failed), _) => "The request failed. Retrying it.".to_owned(),
		(None, Some(Stage::Complete)) => "Playable, checked and subtitled.".to_owned(),
		(None, Some(Stage::InLibrary)) => {
			"Playable. Waiting for the audit of the file and for subtitles.".to_owned()
		}
		(None, Some(Stage::Requested)) if snapshot.status == RequestStatus::Pending => {
			"Waiting for approval.".to_owned()
		}
		(None, Some(stage)) => format!("On its way: {}.", stage.as_str().replace('_', " ")),
		(None, None) => "Not seen yet.".to_owned(),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	const T0: Timestamp = Timestamp::from_unix_seconds(1_900_000_000);

	fn at(minutes: u64) -> Timestamp {
		T0.saturating_add(Duration::from_mins(minutes))
	}

	fn items(stages: &[(u32, Stage)]) -> Vec<ItemProgress> {
		stages
			.iter()
			.map(|(season, stage)| ItemProgress {
				season: Some(*season),
				stage: *stage,
			})
			.collect()
	}

	fn snapshot() -> RequestSnapshot {
		RequestSnapshot {
			request: 501,
			status: RequestStatus::Approved,
			media: MediaStatus::Processing,
			scope: RequestScope::Title,
			requested_at: T0,
			decided_at: Some(at(2)),
			arr: ArrRecord::Present { monitored: true },
			items: items(&[(1, Stage::Monitored), (1, Stage::Monitored)]),
			retries: 0,
			observed_at: at(2),
		}
	}

	fn assess(look: &RequestSnapshot, timeline: &Timeline, now: Timestamp) -> RequestAssessment {
		assess_request(
			look,
			timeline,
			MediaVisibility::Known,
			&RequestPolicy::default(),
			now,
		)
	}

	#[test]
	fn every_stage_of_a_request_keeps_its_own_time() {
		let mut timeline = Timeline::new();
		let mut look = snapshot();
		let steps = [
			(5, Stage::Monitored),
			(10, Stage::Grabbed),
			(20, Stage::Downloading),
			(60, Stage::Imported),
			(70, Stage::InLibrary),
			(90, Stage::Complete),
		];

		for (minute, stage) in steps {
			look.items = items(&[(1, stage), (1, stage)]);
			timeline.observe(&look, at(minute));
		}

		let stages: Vec<(Stage, Timestamp)> = timeline.stages().collect();
		assert_eq!(
			stages,
			[
				(Stage::Requested, T0),
				(Stage::Approved, at(2)),
				(Stage::Monitored, at(5)),
				(Stage::Grabbed, at(10)),
				(Stage::Downloading, at(20)),
				(Stage::Imported, at(60)),
				(Stage::InLibrary, at(70)),
				(Stage::Complete, at(90)),
			]
		);
		assert_eq!(timeline.current(), Some(Stage::Complete));
	}

	#[test]
	fn a_restart_keeps_the_earlier_times() {
		let mut stored = Timeline::new();
		stored.record(Stage::Grabbed, at(10));
		let mut fresh = Timeline::new();
		fresh.record(Stage::Downloading, at(40));

		fresh.merge(&stored);

		assert_eq!(fresh.reached(Stage::Grabbed), Some(at(10)));
		assert_eq!(fresh.reached(Stage::Downloading), Some(at(40)));
		assert_eq!(fresh.reached(Stage::Requested), Some(at(10)));
	}

	#[test]
	fn a_stage_seen_before_its_predecessor_pulls_it_earlier() {
		let mut timeline = Timeline::new();
		timeline.record(Stage::Requested, at(30));

		timeline.record(Stage::Approved, at(20));

		assert_eq!(timeline.reached(Stage::Requested), Some(at(20)));
		assert_eq!(timeline.reached(Stage::Approved), Some(at(20)));
	}

	#[test]
	fn an_approved_request_missing_from_the_arr_is_retried_then_escalated() {
		let mut look = snapshot();
		look.arr = ArrRecord::Absent;
		look.items.clear();
		let mut timeline = Timeline::new();
		timeline.observe(&look, at(10));

		let early = assess(&look, &timeline, at(10));
		let late = assess(&look, &timeline, at(40));
		look.retries = 3;
		let given_up = assess(&look, &timeline, at(40));

		assert_eq!(early.findings, []);
		assert_eq!(
			late.findings,
			[RequestFinding::NotCreated {
				retries: 0,
				escalate: false
			}]
		);
		assert_eq!(late.findings[0].cause().id(), "F-R2");
		assert_eq!(late.findings[0].class(), ActionClass::A1);
		assert_eq!(
			late.next_step,
			"The arr does not have this title 38 min after approval. Retrying the request (try \
			 1 of 3)."
		);
		assert_eq!(given_up.findings[0].class(), ActionClass::Escalate);
	}

	#[test]
	fn a_failed_or_unmonitored_request_is_found() {
		let mut failed = snapshot();
		failed.status = RequestStatus::Failed;
		failed.arr = ArrRecord::Absent;
		let mut unmonitored = snapshot();
		unmonitored.arr = ArrRecord::Present { monitored: false };
		let mut timeline = Timeline::new();
		timeline.observe(&failed, T0);

		let failed = assess(&failed, &timeline, T0);
		let unmonitored = assess(&unmonitored, &Timeline::new(), T0);

		assert!(matches!(
			failed.findings[..],
			[RequestFinding::NotCreated { .. }]
		));
		assert_eq!(unmonitored.findings, [RequestFinding::NotMonitored]);
	}

	#[test]
	fn an_outage_holds_retries_and_drift() {
		let mut failed = snapshot();
		failed.status = RequestStatus::Failed;
		failed.arr = ArrRecord::Absent;
		failed.items.clear();
		let mut overdue = snapshot();
		overdue.arr = ArrRecord::Absent;
		overdue.items.clear();
		let mut drifting = snapshot();
		drifting.media = MediaStatus::Available;
		let held = |look: &RequestSnapshot| {
			let mut timeline = Timeline::new();
			timeline.observe(look, at(60));
			let known = assess_request(
				look,
				&timeline,
				MediaVisibility::Known,
				&RequestPolicy::default(),
				at(60),
			);
			assert_ne!(known.findings, [], "{look:?} is acted on without an outage");
			assess_request(
				look,
				&timeline,
				MediaVisibility::Outage,
				&RequestPolicy::default(),
				at(60),
			)
		};

		for look in [&failed, &overdue, &drifting] {
			let assessment = held(look);

			assert!(assessment.held);
			assert_eq!(assessment.findings, []);
		}
		assert!(
			held(&failed)
				.next_step
				.starts_with("The media server's library cannot be read")
		);
	}

	#[test]
	fn the_visibility_follows_the_presence_report() {
		let report = PresenceReport {
			outage: Some(super::super::jellyfin::Outage {
				reason: super::super::jellyfin::OutageReason::EmptyListing,
				held: 3,
			}),
			findings: Vec::new(),
		};

		assert_eq!(MediaVisibility::of(&report), MediaVisibility::Outage);
		assert_eq!(
			MediaVisibility::of(&PresenceReport {
				outage: None,
				findings: Vec::new()
			}),
			MediaVisibility::Known
		);
	}

	#[test]
	fn a_playable_title_shown_as_processing_drifts() {
		let mut look = snapshot();
		look.items = items(&[(1, Stage::InLibrary), (1, Stage::Complete)]);
		let mut timeline = Timeline::new();
		timeline.observe(&look, at(30));

		let assessment = assess(&look, &timeline, at(30));

		assert_eq!(
			assessment.findings,
			[RequestFinding::ShownPending {
				media: MediaStatus::Processing
			}]
		);
		assert_eq!(assessment.findings[0].cause().id(), "F-R3");
		assert!(assessment.next_step.contains("availability sync"));
		assert_eq!(assessment.stage, Some(Stage::InLibrary));
	}

	#[test]
	fn availability_is_compared_at_the_requested_scope() {
		let mut look = snapshot();
		look.scope = RequestScope::Seasons(vec![2]);
		look.media = MediaStatus::PartiallyAvailable;
		look.items = items(&[
			(1, Stage::Monitored),
			(2, Stage::InLibrary),
			(2, Stage::Complete),
		]);
		let mut processing = look.clone();
		processing.media = MediaStatus::Processing;
		let mut available = look.clone();
		available.media = MediaStatus::Available;
		let timeline = Timeline::new();

		assert_eq!(assess(&look, &timeline, T0).findings, []);
		assert!(!assess(&look, &timeline, T0).partial);
		assert_eq!(
			assess(&processing, &timeline, T0).findings,
			[RequestFinding::ShownPending {
				media: MediaStatus::Processing
			}]
		);
		assert_eq!(assess(&available, &timeline, T0).findings, []);
	}

	#[test]
	fn the_reverse_drift_counts_requested_items() {
		let mut look = snapshot();
		look.media = MediaStatus::Available;
		look.items = items(&[(1, Stage::InLibrary), (1, Stage::Downloading)]);
		let timeline = Timeline::new();

		let up = assess(&look, &timeline, T0);

		assert_eq!(
			up.findings,
			[RequestFinding::ShownAvailable {
				playable: 1,
				total: 2
			}]
		);
		assert!(up.partial);
	}

	#[test]
	fn a_declined_request_ends_and_a_retried_failure_recovers() {
		let mut declined = snapshot();
		declined.status = RequestStatus::Declined;
		declined.arr = ArrRecord::Absent;
		declined.items.clear();
		let mut timeline = Timeline::new();
		timeline.observe(&declined, at(5));
		let mut failed = snapshot();
		failed.status = RequestStatus::Failed;
		failed.arr = ArrRecord::Absent;
		let mut retried = Timeline::new();
		retried.observe(&failed, at(5));
		let after_failure = retried.ending();

		retried.observe(&snapshot(), at(9));

		assert_eq!(timeline.ending(), Some((Ending::Declined, at(2))));
		assert_eq!(
			assess(&declined, &timeline, at(5)).next_step,
			"The request was declined."
		);
		assert_eq!(after_failure, Some((Ending::Failed, at(5))));
		assert_eq!(retried.ending(), None);
		assert_eq!(
			retried.latest_event(),
			Some(RequestEvent {
				at: at(9),
				kind: EventKind::Recovered
			})
		);
	}

	#[test]
	fn replaying_a_stale_failure_never_brings_it_back() {
		let mut failed = snapshot();
		failed.status = RequestStatus::Failed;
		failed.arr = ArrRecord::Absent;
		let mut stored = Timeline::new();
		stored.observe(&failed, at(5));
		let mut live = stored.clone();
		live.observe(&snapshot(), at(9));

		let mut replayed = live.clone();
		replayed.observe(&failed, at(6));
		failed.observed_at = at(6);
		let mut merged = live.clone();
		merged.merge(&stored);
		let mut reversed = stored.clone();
		reversed.merge(&live);

		assert_eq!(replayed.ending(), None);
		assert_eq!(merged.ending(), None);
		assert_eq!(reversed, merged);
		for timeline in [&replayed, &merged] {
			let assessment = assess(&failed, timeline, at(60));

			assert_eq!(assessment.findings, []);
			assert_eq!(assessment.ending, None);
		}
		assert!(matches!(
			assess(&failed, &stored, at(60)).findings[..],
			[RequestFinding::NotCreated { .. }]
		));
	}

	#[test]
	fn a_first_failure_counts_against_an_empty_timeline() {
		let mut failed = snapshot();
		failed.status = RequestStatus::Failed;
		failed.arr = ArrRecord::Absent;
		failed.observed_at = at(6);
		let mut recovered = Timeline::new();
		recovered.observe(&failed, at(5));
		recovered.observe(&snapshot(), at(9));

		let first = assess(&failed, &Timeline::new(), at(60));
		let stale = assess(&failed, &recovered, at(60));

		assert!(matches!(
			first.findings[..],
			[RequestFinding::NotCreated { retries: 0, .. }]
		));
		assert_eq!(first.ending, Some(Ending::Failed));
		assert_eq!(stale.findings, []);
		assert_eq!(stale.ending, None);
	}

	#[test]
	fn an_arr_seen_monitoring_the_title_is_not_retried() {
		let mut gone = snapshot();
		gone.arr = ArrRecord::Absent;
		gone.items.clear();
		let mut timeline = Timeline::new();
		timeline.observe(&snapshot(), at(5));

		assert_eq!(assess(&gone, &timeline, at(60)).findings, []);
	}

	#[test]
	fn a_tie_goes_to_the_recovery() {
		let mut timeline = Timeline::new();
		timeline.note(RequestEvent {
			at: at(3),
			kind: EventKind::Recovered,
		});

		timeline.note(RequestEvent {
			at: at(3),
			kind: EventKind::Ended(Ending::Failed),
		});

		assert_eq!(timeline.ending(), None);
	}
}
