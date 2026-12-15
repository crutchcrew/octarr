//! The cause engine: why each item is late, which incidents that makes, and what healer would
//! do about them, as pure logic.
//!
//! It reads no network, no disk and no clock. The caller hands it what one pass observed and
//! the time of the pass, so the same input always gives the same answer.
//!
//! - [`diagnose`] reads an [`Observation`]: one [`ItemInput`] per tracked item and a
//!   [`SystemSnapshot`] of the platform. It gives a [`DiagnosisBatch`]: the
//!   [`SystemVerdict`] (safe mode, the outage guard), one [`ItemDiagnosis`] per item, the
//!   incidents the pass sees as [`IncidentDraft`]s, and the unknown messages for the digest.
//! - Each item past its budget is given a single cause from the failure catalogue, and `F-X0`
//!   when no detector matches. An item that is not due yet is explained with its expected date and
//!   opens no incident.
//! - [`explain_item`] answers "why is it missing?" for one item in one sentence with its
//!   evidence, whatever state it is in.
//! - [`reconcile`] compares the incidents on record with a batch and says what opens, what
//!   changes, what resolves, and what the owner hears about.
//! - Every incident carries a [`ShadowProposal`]: what healer would do, and whether one tap may
//!   approve it.
//!
//! ```
//! use octarr_healer::cause::Cause;
//! use octarr_healer::diagnose::{
//!     IncidentKey, ItemInput, Observation, Policy, Reach, Service, ServiceHealth,
//!     SystemSnapshot, diagnose,
//! };
//! use octarr_healer::state::{Budgets, Timestamp};
//!
//! // Four services live in the VPN's namespace, and none of them answers.
//! let services = [Service::DownloadClient, Service::Prowlarr, Service::Sonarr, Service::Radarr]
//!     .map(|service| ServiceHealth { service, vpn_namespaced: true, reach: Reach::Unreachable });
//! let observation = Observation {
//!     items: Vec::new(),
//!     items_complete: true,
//!     system: SystemSnapshot { complete: true, services: services.to_vec(), ..Default::default() },
//! };
//!
//! let now = Timestamp::from_unix_seconds(1_750_000_000);
//! let batch = diagnose(&observation, &Policy::from_budgets(&Budgets::default()), now);
//!
//! // A single incident covers all four, and downloads are not counted against while it lasts.
//! let [incident] = batch.incidents.as_slice() else { panic!("one incident") };
//! assert_eq!(incident.key, IncidentKey::Vpn);
//! assert_eq!(incident.cause, Cause::VpnDown);
//! assert!(batch.verdict.pause_strikes);
//! assert!(!batch.verdict.freeze_writes);
//! ```

mod detect;
mod evidence;
mod explain;
mod incident;
mod interned;
mod model;
mod platform;
mod shadow;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use crate::cause::Cause;
use crate::classify::{Fingerprint, Source};
use crate::state::{Fact, ItemKey, ItemState, Timestamp};

pub use evidence::{Evidence, REDACTED, format_time, redact};
pub use explain::Explanation;
pub use incident::{
	Change, ESCALATE_AFTER_FAILED_VERIFICATIONS, Incident, IncidentDraft, IncidentKey,
	IncidentState, Notice, NotifyEvent, Priority, Reason, ReconcilePlan, reconcile,
};
pub use model::{
	Candidate, CoveragePolicy, DiskSpace, Download, History, IndexerStatus, Inspection, ItemInput,
	Policy, Preview, Reach, SafeModeLatch, SearchEvidence, SeasonCoverage, SeriesCoverage, Service,
	ServiceHealth, Slots, StopgapCandidate, Storage, SystemSnapshot,
};
pub use platform::{Platform, SystemVerdict};
pub use shadow::{
	ActionClass, Adjust, Context, Destination, Previews, ShadowProposal, Stopgap, propose,
};

/// What one pass observed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Observation {
	/// Every tracked item.
	pub items: Vec<ItemInput>,
	/// Whether every item was read. A pass that is not complete never resolves an incident
	/// about items, since an item it missed may still be failing.
	pub items_complete: bool,
	/// The platform.
	pub system: SystemSnapshot,
}

/// What the cause engine says about one item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemDiagnosis {
	/// The item.
	pub item: ItemKey,
	/// Its state, or `None` when nobody monitors it.
	pub state: Option<ItemState>,
	/// Whether its budget has run out.
	pub overdue: bool,
	/// Its one current cause, if anything is wrong. Always `Some` for an overdue item.
	pub cause: Option<Cause>,
	/// The incident it belongs to, if any.
	pub incident: Option<IncidentKey>,
	/// "Why is it missing?"
	pub explanation: Explanation,
}

/// An unknown message as the daily digest counts it.
///
/// What leaves the owner's machine is the source, the fingerprint and the count. The skeleton
/// keeps the message's words, which may still name what the owner has, so it is only for the
/// owner's own diagnostics: [`UnknownSighting::local_skeleton`]. `Debug`, which ends up in
/// logs, shows neither the skeleton nor the fingerprint, as for a classified unknown message.
#[derive(Clone, PartialEq, Eq)]
pub struct UnknownSighting {
	/// Where it was read.
	pub source: Source,
	/// What it is counted by.
	pub fingerprint: Fingerprint,
	/// How many items, and log lines outside any item, carried it in this pass.
	pub count: usize,
	/// The first item it was seen on, if any.
	pub first_item: Option<ItemKey>,
	skeleton: String,
}

impl UnknownSighting {
	/// The cause an unknown message is filed under.
	pub const CAUSE: Cause = Cause::UnknownMessage;

	/// The message with its values taken out, for the owner's own diagnostics only. Never put
	/// it in a digest, a notification or anything else that leaves the machine.
	#[must_use]
	pub fn local_skeleton(&self) -> &str {
		&self.skeleton
	}
}

impl std::fmt::Debug for UnknownSighting {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("UnknownSighting")
			.field("source", &self.source)
			.field("count", &self.count)
			.field("first_item", &self.first_item)
			.finish_non_exhaustive()
	}
}

/// What one pass found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosisBatch {
	/// When the pass observed.
	pub observed_at: Timestamp,
	/// Whether every item was read.
	pub items_complete: bool,
	/// Whether the platform was read in full.
	pub system_complete: bool,
	/// Safe mode and the outage guard.
	pub verdict: SystemVerdict,
	/// The platform as the pass read it, which says what has recovered.
	pub platform: Platform,
	/// How long every indexer may be down before the incident escalates.
	pub indexers_escalate: std::time::Duration,
	/// One per item, in the order of the items.
	pub items: Vec<ItemDiagnosis>,
	/// The incidents the pass sees, in the order of their keys, each key once.
	pub incidents: Vec<IncidentDraft>,
	/// The unknown messages, for the daily digest, in the order of their source and skeleton.
	pub unknown: Vec<UnknownSighting>,
}

/// How many downloads the client reports in error or with their files gone, each counted once.
pub(super) fn transfer_errors(items: &[ItemInput]) -> usize {
	let mut downloads = BTreeSet::new();
	let mut without_id = 0;
	for input in items.iter().filter(|input| detect::transfer_error(input)) {
		match input
			.download
			.as_ref()
			.filter(|download| !download.id.is_empty())
		{
			Some(download) => {
				downloads.insert(download.id.as_str());
			}
			None => without_id += 1,
		}
	}
	downloads.len() + without_id
}

/// The items and the evidence of one incident, while a pass collects them.
struct Group {
	cause: Cause,
	items: BTreeSet<ItemKey>,
	evidence: Vec<Evidence>,
	/// What the items say about acting on them together, once one has been added.
	context: Option<detect::ItemContext>,
	/// When the platform says the condition began.
	since: Option<Timestamp>,
}

impl Group {
	const fn new(cause: Cause) -> Self {
		Self {
			cause,
			items: BTreeSet::new(),
			evidence: Vec::new(),
			context: None,
			since: None,
		}
	}

	/// Adds what one item says about acting on the group. Previews add up and stay complete
	/// only while every item has one; a recycle bin is known set only when it is for every
	/// item; the stopgap is where the least advanced item stands.
	fn add(&mut self, item: detect::ItemContext) {
		self.context = Some(match self.context {
			None => item,
			Some(group) => detect::ItemContext {
				previews: group.previews.and(item.previews),
				recycle_bin: match (group.recycle_bin, item.recycle_bin) {
					(Fact::Known(false), _) | (_, Fact::Known(false)) => Fact::Known(false),
					(Fact::Known(true), Fact::Known(true)) => Fact::Known(true),
					_ => Fact::Unknown,
				},
				stopgap: group.stopgap.and(item.stopgap),
			},
		});
	}

	fn context(&self, adjust: Adjust) -> Context {
		self.context.map_or(
			Context {
				adjust,
				..Context::default()
			},
			|item| Context {
				adjust,
				previews: item.previews,
				recycle_bin: item.recycle_bin,
				stopgap: item.stopgap,
			},
		)
	}
}

/// Diagnoses one pass.
#[must_use]
pub fn diagnose(observation: &Observation, policy: &Policy, now: Timestamp) -> DiagnosisBatch {
	let platform = Platform::assess(observation, policy, now);

	let mut groups: BTreeMap<IncidentKey, Group> = BTreeMap::new();
	let mut items = Vec::with_capacity(observation.items.len());
	for input in &observation.items {
		let found = detect::item(input, &platform, policy, now);
		let evidence = detect::item_evidence(input);
		if let Some(found) = &found {
			let group = groups
				.entry(found.key.clone())
				.or_insert_with(|| Group::new(found.cause));
			// The lowest item's evidence speaks for the group, so the choice does not depend on
			// the order the items came in.
			if group.items.first().is_none_or(|first| input.key() < *first) {
				group.evidence.clone_from(&evidence);
			}
			group.items.insert(input.key());
			group.add(detect::context(input, &platform));
		}
		items.push(diagnosis(input, found, evidence));
	}

	let mut adjusts = BTreeMap::new();
	for finding in &platform.findings {
		adjusts.insert(finding.key.clone(), finding.adjust);
		let group = groups
			.entry(finding.key.clone())
			.or_insert_with(|| Group::new(finding.cause));
		// The platform's evidence leads; the first affected item's follows it.
		let mut evidence = finding.evidence.clone();
		evidence.append(&mut group.evidence);
		group.evidence = evidence;
		group.since = finding.since;
	}
	let incidents = groups
		.into_iter()
		.map(|(key, group)| {
			let adjust = adjusts.get(&key).copied().unwrap_or_default();
			let context = group.context(adjust);
			IncidentDraft {
				since: group.since,
				..IncidentDraft::new(key, group.cause, group.items, group.evidence, &context)
			}
		})
		.collect();

	DiagnosisBatch {
		observed_at: now,
		items_complete: observation.items_complete,
		system_complete: observation.system.complete,
		verdict: platform.verdict(),
		indexers_escalate: policy.indexers_escalate,
		platform,
		items,
		incidents,
		unknown: unknown(observation),
	}
}

/// One item's diagnosis, its explanation led by the platform evidence its cause rests on.
fn diagnosis(
	input: &ItemInput,
	found: Option<detect::ItemCause>,
	evidence: Vec<Evidence>,
) -> ItemDiagnosis {
	let cause = found.as_ref().map(|found| found.cause);
	let (incident, evidence) = match found {
		Some(found) => {
			let mut all = found.platform;
			all.extend(evidence);
			(Some(found.key), all)
		}
		None => (None, evidence),
	};
	ItemDiagnosis {
		item: input.key(),
		state: input.derived.map(|derived| derived.state),
		overdue: input.overdue(),
		cause,
		incident,
		explanation: explain::explain(input, cause, evidence),
	}
}

/// Every unknown message of the pass, each once per source and skeleton.
fn unknown(observation: &Observation) -> Vec<UnknownSighting> {
	let mut sightings: BTreeMap<(Source, String), UnknownSighting> = BTreeMap::new();
	let from_items = observation.items.iter().flat_map(|input| {
		input
			.messages
			.iter()
			.flat_map(|classification| classification.unknown.iter())
			.map(move |unknown| (Some(input.key()), unknown))
	});
	let from_logs = observation
		.system
		.unknown
		.iter()
		.map(|unknown| (None, unknown));
	for (item, unknown) in from_items.chain(from_logs) {
		sightings
			.entry((unknown.source, unknown.skeleton.clone()))
			.and_modify(|sighting| sighting.count += 1)
			.or_insert_with(|| UnknownSighting {
				source: unknown.source,
				fingerprint: unknown.fingerprint,
				skeleton: unknown.skeleton.clone(),
				count: 1,
				first_item: item,
			});
	}
	sightings.into_values().collect()
}

/// "Why is it missing?" for one item, in one sentence with its evidence.
///
/// It takes the [`Platform`] of the pass, the same one [`diagnose`] read, so an item is
/// explained with the same cause and the same platform evidence either way.
#[must_use]
pub fn explain_item(
	input: &ItemInput,
	platform: &Platform,
	policy: &Policy,
	now: Timestamp,
) -> Explanation {
	let found = detect::item(input, platform, policy, now);
	diagnosis(input, found, detect::item_evidence(input)).explanation
}
