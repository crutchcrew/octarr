//! Incidents, the keys that group diagnoses into them, and the lifecycle from open to resolved.
//!
//! Diagnoses with a common cause and a common scope become a single incident. The
//! [`IncidentKey`] is that scope: the
//! VPN namespace, name resolution, a service, an indexer, a download, a season. [`reconcile`]
//! compares the incidents on record with a new [`DiagnosisBatch`] and says what changes, and
//! which of the changes the owner hears about at once.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::cause::Cause;
use crate::state::{ItemKey, Timestamp};

use super::DiagnosisBatch;
use super::evidence::{Evidence, format_time};
use super::model::Service;
use super::shadow::{ActionClass, Adjust, Context, ShadowProposal, propose};

/// What makes two diagnoses one incident.
///
/// Every key but the first five is tied to one cause, so two causes on the same scope are two
/// incidents.
#[derive(
	Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum IncidentKey {
	/// The storage behind the library looks wrong: safe mode (`F-L1`).
	SafeMode,
	/// Every service in the VPN namespace is unreachable at once (`F-Q7`).
	Vpn,
	/// Names do not resolve (`F-C6`), whichever services they belong to.
	Dns,
	/// Every enabled indexer is unavailable (`F-S9`).
	AllIndexers,
	/// One indexer is unavailable (`F-S9`).
	Indexer {
		/// The indexer manager's id for it.
		id: u64,
	},
	/// A cause about one service: unreachable, a rejected credential, no recycle bin.
	Service {
		/// The service.
		service: Service,
		/// The cause.
		cause: Cause,
	},
	/// A cause about the platform as a whole, such as disk pressure.
	Platform {
		/// The cause.
		cause: Cause,
	},
	/// A cause about a whole series, such as its coverage.
	Series {
		/// The series id.
		series: u64,
		/// The cause.
		cause: Cause,
	},
	/// A cause of one download, shared by every item it carries.
	Download {
		/// The download id.
		id: String,
		/// The cause.
		cause: Cause,
	},
	/// A cause shared by the episodes of one season.
	Season {
		/// The series id.
		series: u64,
		/// The season number.
		season: u32,
		/// The cause.
		cause: Cause,
	},
	/// A cause of one movie.
	Movie {
		/// The movie id.
		movie: u64,
		/// The cause.
		cause: Cause,
	},
	/// A cause of one item that nothing else groups.
	Item {
		/// The item.
		item: ItemKey,
		/// The cause.
		cause: Cause,
	},
}

impl IncidentKey {
	/// Whether the incident is about the platform rather than about items: it is seen in the
	/// system snapshot, and only a complete one can resolve it.
	#[must_use]
	pub const fn is_platform(&self) -> bool {
		matches!(
			self,
			Self::SafeMode
				| Self::Vpn
				| Self::Dns
				| Self::AllIndexers
				| Self::Indexer { .. }
				| Self::Service { .. }
				| Self::Platform { .. }
				| Self::Series { .. }
		)
	}

	/// What the key is about, in a few words.
	#[must_use]
	pub fn describe(&self) -> String {
		match self {
			Self::SafeMode => "every write, in safe mode".to_owned(),
			Self::Vpn => "the VPN namespace".to_owned(),
			Self::Dns => "name resolution".to_owned(),
			Self::AllIndexers => "every indexer".to_owned(),
			Self::Indexer { id } => format!("indexer {id}"),
			Self::Service { service, .. } => format!("service {service}"),
			Self::Platform { .. } => "the platform".to_owned(),
			Self::Series { series, .. } => format!("series {series}"),
			Self::Download { id, .. } => format!("download {id}"),
			Self::Season { series, season, .. } => format!("series {series} season {season}"),
			Self::Item {
				item: ItemKey::Episode { series, episode },
				..
			} => format!("series {series} episode {episode}"),
			Self::Movie { movie, .. }
			| Self::Item {
				item: ItemKey::Movie { movie },
				..
			} => format!("movie {movie}"),
		}
	}
}

impl fmt::Display for IncidentKey {
	/// A stable text form, to store the key by.
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::SafeMode => f.write_str("safe_mode"),
			Self::Vpn => f.write_str("vpn"),
			Self::Dns => f.write_str("dns"),
			Self::AllIndexers => f.write_str("all_indexers"),
			Self::Indexer { id } => write!(f, "indexer:{id}"),
			Self::Service { service, cause } => write!(f, "service:{service}:{cause}"),
			Self::Platform { cause } => write!(f, "platform:{cause}"),
			Self::Series { series, cause } => write!(f, "series:{series}:{cause}"),
			Self::Download { id, cause } => write!(f, "download:{id}:{cause}"),
			Self::Season {
				series,
				season,
				cause,
			} => write!(f, "season:{series}:{season}:{cause}"),
			Self::Movie { movie, cause } => write!(f, "movie:{movie}:{cause}"),
			Self::Item {
				item: ItemKey::Episode { series, episode },
				cause,
			} => write!(f, "episode:{series}:{episode}:{cause}"),
			Self::Item {
				item: ItemKey::Movie { movie },
				cause,
			} => write!(f, "movie_item:{movie}:{cause}"),
		}
	}
}

/// Where an incident stands.
#[derive(
	Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum IncidentState {
	/// Seen, and nothing is under way about it.
	Open,
	/// A playbook is acting on it.
	Acting,
	/// The owner has a decision to make.
	NeedsDecision,
	/// A human has to act.
	Escalated,
	/// The cause no longer fires.
	Resolved,
}

impl IncidentState {
	/// The name the state is stored and shown under.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Open => "open",
			Self::Acting => "acting",
			Self::NeedsDecision => "needs_decision",
			Self::Escalated => "escalated",
			Self::Resolved => "resolved",
		}
	}

	/// The state an incident opens in, by the class of what would be done about it.
	#[must_use]
	pub const fn opening(class: ActionClass) -> Self {
		match class {
			ActionClass::A3 => Self::NeedsDecision,
			ActionClass::Escalate => Self::Escalated,
			ActionClass::A0 | ActionClass::A1 | ActionClass::A2 => Self::Open,
		}
	}
}

impl fmt::Display for IncidentState {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.as_str())
	}
}

/// When the owner hears about an incident.
#[derive(
	Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum Priority {
	/// At once: a decision, anything a human must do, safe mode, an unexplained item.
	Immediate,
	/// In the daily digest.
	Digest,
}

impl Priority {
	/// The priority of an incident with this cause and this class of action.
	#[must_use]
	pub const fn of(cause: Cause, class: ActionClass) -> Self {
		match (cause, class) {
			(Cause::StorageMissing | Cause::Unclassified, _)
			| (_, ActionClass::A3 | ActionClass::Escalate) => Self::Immediate,
			_ => Self::Digest,
		}
	}
}

/// An incident as one pass sees it, before it is compared with the record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncidentDraft {
	/// What groups it.
	pub key: IncidentKey,
	/// Its cause.
	pub cause: Cause,
	/// When the owner hears about it.
	pub priority: Priority,
	/// The items it affects. Empty for an incident about the platform alone.
	pub items: BTreeSet<ItemKey>,
	/// The fields it rests on.
	pub evidence: Vec<Evidence>,
	/// What healer would do about it.
	pub proposal: ShadowProposal,
	/// When its condition began, where the platform can say.
	pub since: Option<Timestamp>,
}

impl IncidentDraft {
	/// A draft with its proposal and its priority worked out.
	#[must_use]
	pub fn new(
		key: IncidentKey,
		cause: Cause,
		items: BTreeSet<ItemKey>,
		evidence: Vec<Evidence>,
		context: &Context,
	) -> Self {
		let proposal = propose(cause, &key, items.len(), context);
		Self {
			priority: Priority::of(cause, proposal.class),
			key,
			cause,
			items,
			evidence,
			proposal,
			since: None,
		}
	}
}

/// An incident on record.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Incident {
	/// What groups it.
	pub key: IncidentKey,
	/// Its cause.
	pub cause: Cause,
	/// Where it stands.
	pub state: IncidentState,
	/// When the owner hears about it.
	pub priority: Priority,
	/// The items it affects.
	pub items: BTreeSet<ItemKey>,
	/// The fields it rests on, as last seen.
	pub evidence: Vec<Evidence>,
	/// What healer would do about it, as last worked out.
	pub proposal: ShadowProposal,
	/// When it opened, or last reopened.
	pub opened_at: Timestamp,
	/// When its condition began: what the platform said when it opened, or the time it
	/// opened. Set once, so what the owner reads and what escalates it never drift.
	pub since: Timestamp,
	/// When its cause was last seen.
	pub last_seen_at: Timestamp,
	/// When it was resolved, if it is.
	pub resolved_at: Option<Timestamp>,
	/// How many times an action of healer's failed its verification since it opened.
	pub failed_verifications: u32,
}

impl Incident {
	/// The incident a draft opens at `now`.
	#[must_use]
	pub fn open(draft: &IncidentDraft, now: Timestamp) -> Self {
		let since = draft.since.map_or(now, |since| since.min(now));
		Self {
			key: draft.key.clone(),
			cause: draft.cause,
			state: IncidentState::opening(draft.proposal.class),
			priority: draft.priority,
			items: draft.items.clone(),
			evidence: canonical(&draft.key, &draft.evidence, since),
			proposal: draft.proposal.clone(),
			opened_at: now,
			since,
			last_seen_at: now,
			resolved_at: None,
			failed_verifications: 0,
		}
	}

	/// Whether it is still going.
	#[must_use]
	pub fn is_active(&self) -> bool {
		self.state != IncidentState::Resolved
	}
}

/// The evidence of an incident with the start of its condition as the incident keeps it, in
/// place of whatever a pass worked out.
fn canonical(key: &IncidentKey, evidence: &[Evidence], since: Timestamp) -> Vec<Evidence> {
	let field = match key {
		IncidentKey::AllIndexers => "indexers.all_down_since",
		IncidentKey::Indexer { .. } => "indexer.down_since",
		_ => return evidence.to_vec(),
	};
	let mut kept: Vec<Evidence> = evidence
		.iter()
		.filter(|evidence| evidence.field() != field)
		.cloned()
		.collect();
	kept.push(Evidence::new(field, format_time(since)));
	kept
}

/// After this many failed verifications an incident needs a human.
pub const ESCALATE_AFTER_FAILED_VERIFICATIONS: u32 = 2;

/// Why the owner hears about an incident.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Reason {
	/// It opened.
	Opened,
	/// It had been resolved, and its cause fires again.
	Reopened,
	/// It moved to a state that asks something of the owner.
	Changed,
	/// Its cause no longer fires.
	Resolved,
}

/// What a notification is about.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Notice {
	/// The incident.
	pub key: IncidentKey,
	/// Its cause.
	pub cause: Cause,
	/// The state it is in now.
	pub state: IncidentState,
	/// Why the owner hears about it.
	pub reason: Reason,
}

/// A notification to send.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NotifyEvent {
	/// Send it now.
	Immediate(Notice),
	/// Put it in the daily digest.
	Digest(Notice),
}

/// A change of state.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Change {
	/// The incident.
	pub key: IncidentKey,
	/// The state it was in, or `None` when it is new.
	pub from: Option<IncidentState>,
	/// The state it is in now.
	pub to: IncidentState,
}

/// What a pass changes about the incidents.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReconcilePlan {
	/// Every incident, as it stands after the pass, in the order of their keys.
	pub incidents: Vec<Incident>,
	/// The changes of state, in the order of their keys.
	pub changes: Vec<Change>,
	/// The incidents this pass resolved, in the order of their keys. Incidents resolved
	/// before are not carried along.
	pub resolved: Vec<Incident>,
	/// The notifications to send, in the order of their keys. An incident seen again with
	/// nothing new to say sends none.
	pub notifications: Vec<NotifyEvent>,
}

impl ReconcilePlan {
	fn record(&mut self, incident: &Incident, from: Option<IncidentState>, reason: Reason) {
		self.changes.push(Change {
			key: incident.key.clone(),
			from,
			to: incident.state,
		});
		let notice = Notice {
			key: incident.key.clone(),
			cause: incident.cause,
			state: incident.state,
			reason,
		};
		let immediate = match reason {
			Reason::Opened | Reason::Reopened => incident.priority == Priority::Immediate,
			Reason::Changed => matches!(
				incident.state,
				IncidentState::NeedsDecision | IncidentState::Escalated
			),
			Reason::Resolved => false,
		};
		self.notifications.push(if immediate {
			NotifyEvent::Immediate(notice)
		} else {
			NotifyEvent::Digest(notice)
		});
	}
}

/// Compares the incidents on record with what a pass found, at `now`.
///
/// `existing` is the active incidents, and any resolved ones the caller wants reopened should
/// their cause return. The plan carries the incidents that are active after the pass and,
/// apart, the ones this pass resolved; a resolved incident whose cause stays away is not
/// returned at all, so the work grows with what is going on and not with history.
///
/// - A draft with no active incident on record opens one, or reopens a resolved one. It opens
///   as `needs_decision` when what would be done needs approval, `escalated` when it needs a
///   human, and `open` otherwise.
/// - An active incident whose cause is seen again keeps its state and sends nothing, unless
///   its actions have failed verification twice, every indexer has been down for longer than
///   the policy allows since the incident opened, or what would be done now needs a decision
///   or a human: each of those escalates it.
/// - An active incident whose cause is not seen again resolves only when its recovery is seen:
///   for one about the platform, a complete platform read in which its source answers and is
///   healthy; for one about items, complete item and platform reads with nothing down; for
///   safe mode, both complete reads and the owner's clearance. Otherwise it stays as it is.
///
/// The keys of `existing` are expected to be distinct; of two with the same key the later
/// wins.
#[must_use]
pub fn reconcile(existing: &[Incident], batch: &DiagnosisBatch, now: Timestamp) -> ReconcilePlan {
	let mut drafts: BTreeMap<&IncidentKey, &IncidentDraft> = batch
		.incidents
		.iter()
		.map(|draft| (&draft.key, draft))
		.collect();
	let on_record: BTreeMap<&IncidentKey, &Incident> = existing
		.iter()
		.map(|incident| (&incident.key, incident))
		.collect();
	let mut plan = ReconcilePlan::default();

	for (key, incident) in on_record {
		match drafts.remove(key) {
			Some(draft) if incident.is_active() => {
				let next = seen_again(&mut plan, incident, draft, batch, now);
				plan.incidents.push(next);
			}
			Some(draft) => {
				let reopened = Incident::open(draft, now);
				plan.record(&reopened, Some(incident.state), Reason::Reopened);
				plan.incidents.push(reopened);
			}
			None if incident.is_active() => {
				let next = not_seen(&mut plan, incident, batch, now);
				if next.is_active() {
					plan.incidents.push(next);
				} else {
					plan.resolved.push(next);
				}
			}
			None => {}
		}
	}
	for draft in drafts.into_values() {
		let opened = Incident::open(draft, now);
		plan.record(&opened, None, Reason::Opened);
		plan.incidents.push(opened);
	}

	plan.incidents.sort_by(|a, b| a.key.cmp(&b.key));
	plan.changes.sort();
	plan.notifications
		.sort_by(|a, b| notice(a).key.cmp(&notice(b).key));
	plan
}

const fn notice(event: &NotifyEvent) -> &Notice {
	match event {
		NotifyEvent::Immediate(notice) | NotifyEvent::Digest(notice) => notice,
	}
}

fn seen_again(
	plan: &mut ReconcilePlan,
	incident: &Incident,
	draft: &IncidentDraft,
	batch: &DiagnosisBatch,
	now: Timestamp,
) -> Incident {
	let mut next = incident.clone();
	next.cause = draft.cause;
	next.priority = draft.priority;
	next.evidence = canonical(&incident.key, &draft.evidence, incident.since);
	next.proposal = draft.proposal.clone();
	next.last_seen_at = now;
	// A partial read may have missed some of the items, so it only adds to the set.
	if batch.items_complete {
		next.items.clone_from(&draft.items);
	} else {
		next.items.extend(draft.items.iter().copied());
	}

	// Every indexer down counts from the start the incident keeps, the same one its evidence
	// shows, and not from whatever start this pass worked out.
	let indexers_too_long = incident.key == IncidentKey::AllIndexers
		&& now
			.duration_since(incident.since)
			.is_some_and(|down| down >= batch.indexers_escalate);
	if incident.key == IncidentKey::AllIndexers {
		let adjust = if indexers_too_long {
			Adjust::Escalate
		} else {
			Adjust::Standard
		};
		let context = Context {
			adjust,
			..Context::default()
		};
		next.proposal = propose(draft.cause, &incident.key, draft.items.len(), &context);
		next.priority = Priority::of(draft.cause, next.proposal.class);
	}
	let wanted = if incident.failed_verifications >= ESCALATE_AFTER_FAILED_VERIFICATIONS
		|| indexers_too_long
	{
		IncidentState::Escalated
	} else {
		match (incident.state, IncidentState::opening(next.proposal.class)) {
			(
				IncidentState::Open,
				asks @ (IncidentState::NeedsDecision | IncidentState::Escalated),
			) => asks,
			(current, _) => current,
		}
	};
	if wanted != incident.state {
		next.state = wanted;
		plan.record(&next, Some(incident.state), Reason::Changed);
	}
	next
}

fn not_seen(
	plan: &mut ReconcilePlan,
	incident: &Incident,
	batch: &DiagnosisBatch,
	now: Timestamp,
) -> Incident {
	let mut next = incident.clone();
	if may_resolve(&incident.key, batch) {
		next.state = IncidentState::Resolved;
		next.resolved_at = Some(now);
		plan.record(&next, Some(incident.state), Reason::Resolved);
	} else if incident.failed_verifications >= ESCALATE_AFTER_FAILED_VERIFICATIONS
		&& incident.state != IncidentState::Escalated
	{
		next.state = IncidentState::Escalated;
		plan.record(&next, Some(incident.state), Reason::Changed);
	}
	next
}

/// Whether the absence of an incident's cause from this pass is a recovery: it was looked for
/// and found healthy, not merely missed.
fn may_resolve(key: &IncidentKey, batch: &DiagnosisBatch) -> bool {
	match key {
		IncidentKey::SafeMode => {
			batch.system_complete && batch.items_complete && batch.platform.recovered(key)
		}
		platform if platform.is_platform() => {
			batch.system_complete && batch.platform.recovered(platform)
		}
		_ => batch.system_complete && batch.items_complete && !batch.verdict.outage,
	}
}
