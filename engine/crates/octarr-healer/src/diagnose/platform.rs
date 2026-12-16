//! The platform: what is wrong around the items, read once per pass.
//!
//! Safe mode and the outage guard come from here, and so does every finding that supersedes
//! what an item shows. A [`Platform`] is worked out once per pass and shared by every item's
//! diagnosis and explanation, so the two never disagree.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use crate::cause::Cause;
use crate::state::{Fact, Timestamp};

use super::Observation;
use super::evidence::{Evidence, format_time};
use super::incident::IncidentKey;
use super::model::{
	CoveragePolicy, IndexerStatus, Policy, Reach, SeriesCoverage, Service, ServiceHealth,
	SystemSnapshot,
};
use super::shadow::Adjust;

/// Whether `since` lies at least `budget` before `now`.
pub(super) fn lasted(since: Option<Timestamp>, now: Timestamp, budget: Duration) -> bool {
	since
		.and_then(|since| now.duration_since(since))
		.is_some_and(|elapsed| elapsed >= budget)
}

/// Which items a finding about the platform supersedes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Affects {
	/// None: the finding stands beside the items.
	Nothing,
	/// Every item.
	Everything,
	/// The items that depend on one of these services.
	Services(BTreeSet<Service>),
}

/// A finding about the platform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SystemFinding {
	pub key: IncidentKey,
	pub cause: Cause,
	pub evidence: Vec<Evidence>,
	pub adjust: Adjust,
	pub affects: Affects,
	/// When the condition began, where the platform says.
	pub since: Option<Timestamp>,
}

/// What safe mode and the outage guard say about the pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SystemVerdict {
	/// Safe mode: storage looks wrong, or looked wrong and the owner has not cleared it.
	/// Nothing is written. The caller keeps this as [`SafeModeLatch::latched`] for the next
	/// pass.
	///
	/// [`SafeModeLatch::latched`]: super::SafeModeLatch::latched
	pub freeze_writes: bool,
	/// Storage, the VPN, a dependency or a credential is down: no strikes accrue against
	/// downloads, since what they show is not their own doing.
	pub pause_strikes: bool,
	/// Some platform finding supersedes items: their absence from a pass proves nothing.
	pub outage: bool,
}

/// The order in which findings that supersede items win.
const SUPERSEDING: [Cause; 5] = [
	Cause::StorageMissing,
	Cause::VpnDown,
	Cause::DependencyUnreachable,
	Cause::CredentialRotated,
	Cause::ClientRejectsAccess,
];

/// The platform as one pass sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
	clippy::struct_excessive_bools,
	reason = "Each flag is a separate condition of the client or of safe mode, read on its own"
)]
pub struct Platform {
	/// The findings, superseding ones in order of precedence first.
	pub(super) findings: Vec<SystemFinding>,
	pub(super) verdict: SystemVerdict,
	pub(super) disk_pressure: bool,
	pub(super) starvation: bool,
	pub(super) client_reachable: bool,
	/// The first finding that supersedes every item.
	everything: Option<usize>,
	/// For each service, the first finding that supersedes the items depending on it.
	by_service: BTreeMap<Service, usize>,
	/// Each finding by its key.
	by_key: BTreeMap<IncidentKey, usize>,
	/// Storage shows nothing wrong and the owner has cleared safe mode.
	safe_mode_cleared: bool,
	/// The snapshot, to tell recovery from absence.
	snapshot: SystemSnapshot,
	now: Timestamp,
}

impl Platform {
	/// Reads the platform of one pass. The items are read only to count transfers in error,
	/// which, many at once, point at storage.
	#[must_use]
	pub fn assess(observation: &Observation, policy: &Policy, now: Timestamp) -> Self {
		let snapshot = &observation.system;
		let mut findings = Vec::new();

		let safe_mode_cleared = safe_mode(observation, policy, &mut findings);
		let vpn_down = vpn(snapshot, &mut findings);
		dependencies(snapshot, vpn_down, &mut findings);

		let (disk_pressure, starvation) = client(snapshot, policy, now, &mut findings);
		indexers(snapshot, policy, now, &mut findings);

		if snapshot.challenge_proxy_healthy.is(false) {
			findings.push(finding(
				IncidentKey::Platform {
					cause: Cause::ChallengeProxyFailing,
				},
				Cause::ChallengeProxyFailing,
				vec![Evidence::new("challenge_proxy.healthy", false)],
				Affects::Nothing,
			));
		}

		for (service, set) in &snapshot.recycle_bins {
			if set.is(false) {
				findings.push(finding(
					IncidentKey::Service {
						service: *service,
						cause: Cause::PermanentDelete,
					},
					Cause::PermanentDelete,
					vec![
						Evidence::new("service.name", service),
						Evidence::new("media_management.recycle_bin", "empty"),
					],
					Affects::Nothing,
				));
			}
		}

		findings.extend(coverage(snapshot, policy, disk_pressure));

		findings.sort_by_key(|finding| {
			SUPERSEDING
				.iter()
				.position(|cause| *cause == finding.cause)
				.unwrap_or(SUPERSEDING.len())
		});
		let mut everything = None;
		let mut by_service = BTreeMap::new();
		let mut by_key = BTreeMap::new();
		for (at, finding) in findings.iter().enumerate() {
			by_key.entry(finding.key.clone()).or_insert(at);
			match &finding.affects {
				Affects::Nothing => {}
				Affects::Everything => {
					everything.get_or_insert(at);
				}
				Affects::Services(services) => {
					for service in services {
						by_service.entry(*service).or_insert(at);
					}
				}
			}
		}
		let has = |causes: &[Cause]| {
			findings
				.iter()
				.any(|finding| causes.contains(&finding.cause))
		};
		let verdict = SystemVerdict {
			freeze_writes: has(&[Cause::StorageMissing]),
			pause_strikes: has(&SUPERSEDING),
			outage: has(&SUPERSEDING),
		};
		Self {
			verdict,
			disk_pressure,
			starvation,
			client_reachable: snapshot.reach(Service::DownloadClient) == Some(&Reach::Up),
			everything,
			by_service,
			by_key,
			safe_mode_cleared,
			findings,
			snapshot: snapshot.clone(),
			now,
		}
	}

	/// Safe mode and the outage guard.
	#[must_use]
	pub const fn verdict(&self) -> SystemVerdict {
		self.verdict
	}

	/// The finding that supersedes an item depending on the services `depends_on` names, if
	/// any. The work is one lookup per service, whatever the number of findings.
	pub(super) fn superseding(
		&self,
		depends_on: impl Fn(Service) -> bool,
	) -> Option<&SystemFinding> {
		self.by_service
			.iter()
			.filter(|(service, _)| depends_on(**service))
			.map(|(_, at)| *at)
			.chain(self.everything)
			.min()
			.and_then(|at| self.findings.get(at))
	}

	/// The finding with this key, if the pass has one.
	pub(super) fn finding(&self, key: &IncidentKey) -> Option<&SystemFinding> {
		self.by_key.get(key).and_then(|at| self.findings.get(*at))
	}

	/// Whether a media manager has a recycle bin set.
	pub(super) fn recycle_bin(&self, service: Service) -> Fact<bool> {
		self.snapshot
			.recycle_bins
			.iter()
			.find(|(of, _)| *of == service)
			.map_or(Fact::Unknown, |(_, set)| *set)
	}

	/// Whether the pass saw an incident about the platform recover: its source answered and
	/// showed it healthy. An incident whose source is masked by another outage, or was not
	/// read, has not recovered.
	#[must_use]
	pub fn recovered(&self, key: &IncidentKey) -> bool {
		let snapshot = &self.snapshot;
		let up = |service| snapshot.reach(service) == Some(&Reach::Up);
		match key {
			IncidentKey::SafeMode => self.safe_mode_cleared,
			IncidentKey::Vpn => snapshot
				.services
				.iter()
				.any(|health| health.vpn_namespaced && health.reach == Reach::Up),
			// A name resolves when its service answers; a service that does not answer may not
			// have been resolved at all.
			IncidentKey::Dns => {
				snapshot.complete
					&& !snapshot.services.is_empty()
					&& snapshot
						.services
						.iter()
						.all(|health| matches!(health.reach, Reach::Up | Reach::Rejected { .. }))
			}
			IncidentKey::Service {
				service,
				cause: Cause::PermanentDelete,
			} => up(*service) && self.recycle_bin(*service).is(true),
			IncidentKey::Service { service, .. } => up(*service),
			// One indexer read fresh and usable again is a recovery; a row from an older read
			// is not, whichever indexer manager answered
			IncidentKey::AllIndexers => {
				up(Service::Prowlarr)
					&& snapshot.indexers.iter().any(|indexer| {
						!indexer.stale && indexer.enabled && !unavailable(indexer, self.now)
					})
			}
			// The indexer's own row must say so, read fresh from its own indexer manager: usable
			// again, or turned off by the owner. A row that is missing or stale says nothing.
			IncidentKey::Indexer { id } => {
				up(Service::Prowlarr)
					&& snapshot
						.indexers
						.iter()
						.find(|indexer| indexer.id == *id)
						.is_some_and(|indexer| {
							!indexer.stale && (!indexer.enabled || !unavailable(indexer, self.now))
						})
			}
			IncidentKey::Platform {
				cause: Cause::DiskPressure,
			} => snapshot.disk.is_some() && !self.disk_pressure,
			IncidentKey::Platform {
				cause: Cause::QueueStarvation,
			} => snapshot.slots.is_some() && !self.starvation,
			IncidentKey::Platform {
				cause: Cause::ChallengeProxyFailing,
			} => snapshot.challenge_proxy_healthy.is(true),
			// The series' own row must show every aired season covered, or the owner's decision.
			IncidentKey::Series { series, .. } => {
				up(Service::Sonarr)
					&& snapshot
						.coverage
						.iter()
						.find(|coverage| coverage.series == *series)
						.is_some_and(|coverage| uncovered(coverage).next().is_none())
			}
			IncidentKey::Platform { .. }
			| IncidentKey::Download { .. }
			| IncidentKey::Season { .. }
			| IncidentKey::Movie { .. }
			| IncidentKey::Item { .. } => false,
		}
	}
}

const fn finding(
	key: IncidentKey,
	cause: Cause,
	evidence: Vec<Evidence>,
	affects: Affects,
) -> SystemFinding {
	SystemFinding {
		key,
		cause,
		evidence,
		adjust: Adjust::Standard,
		affects,
		since: None,
	}
}

/// Safe mode: any sign that storage is wrong, or a latch the owner has not cleared. Returns
/// whether safe mode is cleared: no sign, and the owner's clearance.
fn safe_mode(
	observation: &Observation,
	policy: &Policy,
	findings: &mut Vec<SystemFinding>,
) -> bool {
	let signs = storage_signs(observation, policy);
	let latch = observation.system.safe_mode;
	let cleared = signs.is_empty() && latch.owner_cleared;
	let mut safe = signs;
	if safe.is_empty() && latch.latched && !latch.owner_cleared {
		safe.push(Evidence::new("safe_mode.latched", true));
	}
	if !safe.is_empty() {
		findings.push(finding(
			IncidentKey::SafeMode,
			Cause::StorageMissing,
			safe,
			Affects::Everything,
		));
	}
	cleared
}

/// The client's disk and its slots. Returns whether the disk is under its floor and whether
/// the queue starves.
fn client(
	snapshot: &SystemSnapshot,
	policy: &Policy,
	now: Timestamp,
	findings: &mut Vec<SystemFinding>,
) -> (bool, bool) {
	let disk_pressure = snapshot
		.disk
		.is_some_and(|disk| disk.free_bytes < disk.floor_bytes);
	if let Some(disk) = snapshot.disk.filter(|_| disk_pressure) {
		findings.push(finding(
			IncidentKey::Platform {
				cause: Cause::DiskPressure,
			},
			Cause::DiskPressure,
			vec![
				Evidence::new("disk.free_bytes", disk.free_bytes),
				Evidence::new("disk.floor_bytes", disk.floor_bytes),
			],
			Affects::Nothing,
		));
	}

	let starvation = snapshot.slots.is_some_and(|slots| {
		slots.limit > 0
			&& slots.active >= slots.limit
			&& slots.queued > 0
			&& lasted(slots.oldest_idle_since, now, policy.idle_slot)
	});
	if let Some(slots) = snapshot.slots.filter(|_| starvation) {
		let mut evidence = vec![
			Evidence::new("client.active", slots.active),
			Evidence::new("client.active_limit", slots.limit),
			Evidence::new("client.queued", slots.queued),
		];
		if let Some(since) = slots.oldest_idle_since {
			evidence.push(Evidence::new(
				"client.oldest_idle_since",
				format_time(since),
			));
		}
		findings.push(finding(
			IncidentKey::Platform {
				cause: Cause::QueueStarvation,
			},
			Cause::QueueStarvation,
			evidence,
			Affects::Nothing,
		));
	}

	(disk_pressure, starvation)
}

/// What says storage is wrong this pass: any one sign is enough for safe mode.
fn storage_signs(observation: &Observation, policy: &Policy) -> Vec<Evidence> {
	let storage = observation.system.storage;
	let mut signs = Vec::new();
	if storage.sentinel_present.is(false) {
		signs.push(Evidence::new("storage.sentinel_present", false));
	}
	if storage.roots_accessible.is(false) {
		signs.push(Evidence::new("storage.roots_accessible", false));
	}
	if let (Some(&now_count), Some(before)) = (storage.with_file.known(), storage.with_file_before)
		&& before > 0
		&& now_count < before
	{
		let dropped = u128::from(before - now_count) * 1000;
		if dropped > u128::from(before) * u128::from(policy.storage_drop_permille) {
			signs.push(Evidence::new("storage.with_file_before", before));
			signs.push(Evidence::new("storage.with_file", now_count));
		}
	}
	let errors = super::transfer_errors(&observation.items);
	if errors >= policy.mass_transfer_errors {
		signs.push(Evidence::new("client.transfers_in_error", errors));
	}
	signs
}

/// Every service in the VPN's namespace unreachable at once is one incident. Only a complete
/// read can say every one is down. Returns whether it is.
fn vpn(snapshot: &SystemSnapshot, findings: &mut Vec<SystemFinding>) -> bool {
	let namespaced: Vec<&ServiceHealth> = snapshot
		.services
		.iter()
		.filter(|health| health.vpn_namespaced)
		.collect();
	let down = snapshot.complete
		&& !namespaced.is_empty()
		&& namespaced
			.iter()
			.all(|health| matches!(health.reach, Reach::Unreachable | Reach::NameNotResolved));
	if down {
		findings.push(finding(
			IncidentKey::Vpn,
			Cause::VpnDown,
			namespaced
				.iter()
				.map(|health| Evidence::new("service.unreachable", health.service))
				.collect(),
			Affects::Services(namespaced.iter().map(|health| health.service).collect()),
		));
	}
	down
}

/// Names that do not resolve, services that do not answer, and refused credentials.
fn dependencies(snapshot: &SystemSnapshot, vpn_down: bool, findings: &mut Vec<SystemFinding>) {
	let covered_by_vpn = |health: &ServiceHealth| vpn_down && health.vpn_namespaced;

	// Names that do not resolve are one incident, whichever services they belong to.
	let unresolved: BTreeSet<Service> = snapshot
		.services
		.iter()
		.filter(|health| health.reach == Reach::NameNotResolved && !covered_by_vpn(health))
		.map(|health| health.service)
		.collect();
	if !unresolved.is_empty() {
		findings.push(finding(
			IncidentKey::Dns,
			Cause::DependencyUnreachable,
			unresolved
				.iter()
				.map(|service| Evidence::new("service.name_not_resolved", service))
				.collect(),
			Affects::Services(unresolved),
		));
	}
	for health in &snapshot.services {
		if health.reach == Reach::Unreachable && !covered_by_vpn(health) {
			findings.push(finding(
				IncidentKey::Service {
					service: health.service,
					cause: Cause::DependencyUnreachable,
				},
				Cause::DependencyUnreachable,
				vec![Evidence::new("service.unreachable", health.service)],
				Affects::Services(BTreeSet::from([health.service])),
			));
		}
		// A refused credential, named by its variable and never by its value.
		if let Reach::Rejected { status, credential } = &health.reach {
			let cause = if health.service == Service::DownloadClient {
				Cause::ClientRejectsAccess
			} else {
				Cause::CredentialRotated
			};
			findings.push(finding(
				IncidentKey::Service {
					service: health.service,
					cause,
				},
				cause,
				vec![
					Evidence::new("service.name", health.service),
					Evidence::new("service.status", status),
					Evidence::token("service.credential_variable", credential),
				],
				Affects::Services(BTreeSet::from([health.service])),
			));
		}
	}
}

/// Whether an indexer cannot be used now.
fn unavailable(indexer: &IndexerStatus, now: Timestamp) -> bool {
	indexer.disabled_until.is_some_and(|until| until > now) || indexer.failing_since.is_some()
}

/// Since when an unavailable indexer has been, as far as healer saw it start.
fn down_since(indexer: &IndexerStatus) -> Option<Timestamp> {
	match (indexer.failing_since, indexer.backed_off_since) {
		(Some(a), Some(b)) => Some(a.min(b)),
		(known, None) | (None, known) => known,
	}
}

/// One incident per unavailable indexer, or one for all of them when none is left. Only a
/// complete read with the indexer manager answering says anything about the indexers.
fn indexers(
	snapshot: &SystemSnapshot,
	policy: &Policy,
	now: Timestamp,
	findings: &mut Vec<SystemFinding>,
) {
	if snapshot.reach(Service::Prowlarr) != Some(&Reach::Up) {
		return;
	}
	let enabled: Vec<_> = snapshot
		.indexers
		.iter()
		.filter(|indexer| indexer.enabled)
		.collect();
	let down: Vec<_> = enabled
		.iter()
		.filter(|indexer| unavailable(indexer, now))
		.collect();
	// All of them down is said only of the whole set, every indexer manager's read in full
	if snapshot.complete
		&& !snapshot.indexers_unread
		&& !down.is_empty()
		&& down.len() == enabled.len()
	{
		// The whole set has been down since the last of them went.
		let all_down_since = down
			.iter()
			.map(|indexer| down_since(indexer))
			.collect::<Option<Vec<_>>>()
			.and_then(|since| since.into_iter().max());
		let mut evidence: Vec<Evidence> = down
			.iter()
			.map(|indexer| Evidence::new("indexer.unavailable", indexer.id))
			.collect();
		if let Some(since) = all_down_since {
			evidence.push(Evidence::new("indexers.all_down_since", format_time(since)));
		}
		findings.push(SystemFinding {
			since: all_down_since,
			adjust: if lasted(all_down_since, now, policy.indexers_escalate) {
				Adjust::Escalate
			} else {
				Adjust::Standard
			},
			..finding(
				IncidentKey::AllIndexers,
				Cause::IndexerUnavailable,
				evidence,
				Affects::Nothing,
			)
		});
		return;
	}
	for indexer in down {
		let mut evidence = vec![Evidence::new("indexer.id", indexer.id)];
		if let Some(until) = indexer.disabled_until {
			evidence.push(Evidence::new("indexer.disabled_until", format_time(until)));
		}
		if let Some(since) = down_since(indexer) {
			evidence.push(Evidence::new("indexer.down_since", format_time(since)));
		}
		findings.push(SystemFinding {
			since: down_since(indexer),
			..finding(
				IncidentKey::Indexer { id: indexer.id },
				Cause::IndexerUnavailable,
				evidence,
				Affects::Nothing,
			)
		});
	}
}

/// The aired seasons of a series nobody monitors. Season 0 holds specials, which are never
/// counted, and a series the owner decided about has none.
fn uncovered(series: &SeriesCoverage) -> impl Iterator<Item = &super::model::SeasonCoverage> {
	series.seasons.iter().filter(move |season| {
		!series.owner_choice && season.number > 0 && season.aired_episodes > 0 && !season.monitored
	})
}

/// Aired seasons nobody monitors, one finding per series.
fn coverage(
	snapshot: &SystemSnapshot,
	policy: &Policy,
	disk_pressure: bool,
) -> impl Iterator<Item = SystemFinding> {
	snapshot.coverage.iter().filter_map(move |series| {
		let seasons: Vec<_> = uncovered(series).collect();
		if seasons.is_empty() {
			return None;
		}
		let adjust = match policy.coverage {
			CoveragePolicy::AsRequested => Adjust::ReportOnly,
			CoveragePolicy::AllAired if disk_pressure => Adjust::Approval,
			CoveragePolicy::AllAired => Adjust::Standard,
		};
		let mut evidence = vec![Evidence::new("series.id", series.series)];
		evidence.extend(seasons.iter().map(|season| {
			Evidence::new(
				"season.unmonitored",
				format!("{} ({} aired)", season.number, season.aired_episodes),
			)
		}));
		Some(SystemFinding {
			adjust,
			..finding(
				IncidentKey::Series {
					series: series.series,
					cause: Cause::UncoveredSeasons,
				},
				Cause::UncoveredSeasons,
				evidence,
				Affects::Nothing,
			)
		})
	})
}
