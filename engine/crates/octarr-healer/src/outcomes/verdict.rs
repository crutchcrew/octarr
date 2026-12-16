//! Healer's verdict on each transfer, for the Downloads page.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use super::model::TransferHash;
use super::space::{ReclaimReason, ReclaimReport, Superseder};
use super::swarm::SwapProposal;
use crate::state::{ItemKey, Timestamp};

/// The strikes a dead transfer has collected. More strikes order higher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Strikes {
	pub count: u8,
	/// When it is removed and replaced unless it recovers.
	pub deadline_at: Timestamp,
}

/// Where the Downloads page links a transfer to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reference {
	Incident(u64),
	Decision(u64),
}

/// What healer knows about one transfer from its own records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferFacts {
	pub hash: TransferHash,
	/// The tracked items the transfer is for.
	pub items: Vec<ItemKey>,
	pub strikes: Option<Strikes>,
	/// Its content was found to be fake.
	pub fake: bool,
	/// Finished, but the arr refuses to import it.
	pub import_blocked: bool,
	/// Finished and being imported.
	pub importing: bool,
	pub incident: Option<u64>,
	/// The open decision about it, such as a swap or a removal.
	pub decision: Option<u64>,
}

/// Healer's verdict on a transfer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferVerdict {
	Healthy,
	Importing,
	/// Its episodes came from elsewhere since.
	Superseded(Superseder),
	/// Nothing in the library comes from it.
	Orphan,
	/// Imported as a copy, so its data is on disk twice.
	Copied,
	SlowSwarm {
		eta: Option<Duration>,
	},
	Dead {
		strikes: u8,
		deadline_at: Timestamp,
	},
	Fake,
	BlockedImport,
	/// Healer tracks no item for it and has nothing to say.
	Untracked,
}

impl TransferVerdict {
	/// The name the verdict is stored and shown under.
	#[must_use]
	pub const fn as_str(&self) -> &'static str {
		match self {
			Self::Healthy => "healthy",
			Self::Importing => "importing",
			Self::Superseded(_) => "superseded",
			Self::Orphan => "orphan",
			Self::Copied => "copied",
			Self::SlowSwarm { .. } => "slow_swarm",
			Self::Dead { .. } => "dead",
			Self::Fake => "fake",
			Self::BlockedImport => "blocked_import",
			Self::Untracked => "untracked",
		}
	}

	/// Whether the owner is asked about it rather than told.
	const fn is_decision(&self) -> bool {
		matches!(
			self,
			Self::Superseded(_) | Self::Orphan | Self::SlowSwarm { .. }
		)
	}
}

/// One row of the Downloads page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferSummary {
	pub hash: TransferHash,
	pub items: Vec<ItemKey>,
	pub verdict: TransferVerdict,
	pub reference: Option<Reference>,
}

/// One verdict per transfer, by hash.
///
/// What is wrong with the transfer itself (fake, dead, blocked) comes before what could be done
/// with its space or its speed. A verdict the owner decides links to the decision first; the
/// rest link to the incident first.
///
/// Several records for one hash are merged by fixed rules, so the order of the input never
/// changes the result: flags are joined, items are united, the most strikes win, the lowest
/// incident and decision ids win, a pack wins over library files and those over an orphan, and
/// the swap with the earliest finish wins.
#[must_use]
pub fn transfer_verdicts(
	facts: &[TransferFacts],
	reclaim: &ReclaimReport,
	swaps: &[SwapProposal],
) -> Vec<TransferSummary> {
	let mut merged: BTreeMap<&TransferHash, TransferFacts> = BTreeMap::new();
	for fact in facts {
		merged
			.entry(&fact.hash)
			.and_modify(|known| join(known, fact))
			.or_insert_with(|| fact.clone());
	}
	for fact in merged.values_mut() {
		fact.items.sort_unstable();
		fact.items.dedup();
	}
	let mut reasons: BTreeMap<&TransferHash, &ReclaimReason> = BTreeMap::new();
	for candidate in &reclaim.candidates {
		reasons
			.entry(&candidate.hash)
			.and_modify(|known| {
				if rank(&candidate.reason) < rank(known) {
					*known = &candidate.reason;
				}
			})
			.or_insert(&candidate.reason);
	}
	let copies: BTreeSet<&TransferHash> = reclaim.copies.iter().map(|copy| &copy.hash).collect();
	let mut fastest: BTreeMap<&TransferHash, &SwapProposal> = BTreeMap::new();
	for swap in swaps {
		fastest
			.entry(&swap.hash)
			.and_modify(|known| {
				if swap_key(swap) < swap_key(known) {
					*known = swap;
				}
			})
			.or_insert(swap);
	}

	let hashes: BTreeSet<&TransferHash> = merged
		.keys()
		.chain(reasons.keys())
		.chain(copies.iter())
		.chain(fastest.keys())
		.copied()
		.collect();

	hashes
		.into_iter()
		.map(|hash| {
			let fact = merged.get(hash);
			let verdict = if fact.is_some_and(|fact| fact.fake) {
				TransferVerdict::Fake
			} else if let Some(strikes) = fact.and_then(|fact| fact.strikes) {
				TransferVerdict::Dead {
					strikes: strikes.count,
					deadline_at: strikes.deadline_at,
				}
			} else if fact.is_some_and(|fact| fact.import_blocked) {
				TransferVerdict::BlockedImport
			} else if let Some(swap) = fastest.get(hash) {
				TransferVerdict::SlowSwarm {
					eta: swap.current_eta,
				}
			} else if let Some(reason) = reasons.get(hash) {
				match reason {
					ReclaimReason::Superseded(by) => TransferVerdict::Superseded(by.clone()),
					ReclaimReason::Orphan => TransferVerdict::Orphan,
				}
			} else if copies.contains(hash) {
				TransferVerdict::Copied
			} else if fact.is_some_and(|fact| fact.importing) {
				TransferVerdict::Importing
			} else if fact.is_some_and(|fact| !fact.items.is_empty()) {
				TransferVerdict::Healthy
			} else {
				TransferVerdict::Untracked
			};
			let incident = fact.and_then(|fact| fact.incident).map(Reference::Incident);
			let decision = fact.and_then(|fact| fact.decision).map(Reference::Decision);
			let reference = if verdict.is_decision() {
				decision.or(incident)
			} else {
				incident.or(decision)
			};
			TransferSummary {
				hash: hash.clone(),
				items: fact.map_or_else(Vec::new, |fact| fact.items.clone()),
				verdict,
				reference,
			}
		})
		.collect()
}

/// Joins a second record for the same transfer into the first.
fn join(known: &mut TransferFacts, other: &TransferFacts) {
	known.items.extend(other.items.iter().copied());
	known.strikes = known.strikes.max(other.strikes);
	known.fake |= other.fake;
	known.import_blocked |= other.import_blocked;
	known.importing |= other.importing;
	known.incident = lowest(known.incident, other.incident);
	known.decision = lowest(known.decision, other.decision);
}

fn lowest(a: Option<u64>, b: Option<u64>) -> Option<u64> {
	match (a, b) {
		(Some(a), Some(b)) => Some(a.min(b)),
		(known, None) | (None, known) => known,
	}
}

/// The order reclaim reasons are preferred in: lower first. Two packs with one hash are told
/// apart by name.
fn rank(reason: &ReclaimReason) -> (u8, Option<&TransferHash>, Option<&str>) {
	match reason {
		ReclaimReason::Superseded(Superseder::Pack { hash, name }) => {
			(0, Some(hash), Some(name.as_str()))
		}
		ReclaimReason::Superseded(Superseder::LibraryFiles) => (1, None, None),
		ReclaimReason::Orphan => (2, None, None),
	}
}

/// A finish time that sorts every known time before an unknown one.
type EtaKey = (bool, Option<Duration>);

/// The order swaps are preferred in: the earliest known finish first, an unknown one last.
fn swap_key(swap: &SwapProposal) -> (EtaKey, EtaKey, &str) {
	let finite_first = |eta: Option<Duration>| (eta.is_none(), eta);
	(
		finite_first(swap.alternative_eta),
		finite_first(swap.current_eta),
		&swap.alternative.title,
	)
}

#[cfg(test)]
mod tests {
	use super::super::space::{ReclaimCandidate, StorageSentinel};
	use super::*;
	use crate::diagnose::ActionClass;
	use crate::outcomes::swarm::Alternative;

	const T0: Timestamp = Timestamp::from_unix_seconds(1_900_000_000);

	fn hash(digit: char) -> TransferHash {
		TransferHash::parse(&digit.to_string().repeat(40)).unwrap_or_else(|| unreachable!())
	}

	fn facts(digit: char, episode: u64) -> TransferFacts {
		TransferFacts {
			hash: hash(digit),
			items: vec![ItemKey::Episode { series: 7, episode }],
			strikes: None,
			fake: false,
			import_blocked: false,
			importing: false,
			incident: None,
			decision: None,
		}
	}

	fn report(candidates: Vec<ReclaimCandidate>) -> ReclaimReport {
		ReclaimReport {
			storage: StorageSentinel::Present,
			candidates,
			held: Vec::new(),
			copies: Vec::new(),
		}
	}

	#[test]
	fn a_superseded_transfer_links_to_its_decision_and_a_dead_one_shows_its_strikes() {
		let mut superseded = facts('a', 3);
		superseded.decision = Some(40);
		superseded.incident = Some(9);
		let mut dead = facts('b', 4);
		dead.strikes = Some(Strikes {
			count: 2,
			deadline_at: T0,
		});
		dead.incident = Some(11);
		let healthy = facts('c', 5);
		let by = Superseder::Pack {
			name: "Quiet.Valley.S02.1080p".to_owned(),
			hash: hash('f'),
		};
		let reclaim = report(vec![ReclaimCandidate {
			hash: hash('a'),
			name: "Quiet.Valley.S02E03.1080p".to_owned(),
			bytes: 1,
			reason: ReclaimReason::Superseded(by.clone()),
		}]);

		let rows = transfer_verdicts(&[healthy, dead, superseded], &reclaim, &[]);

		assert_eq!(
			rows.iter()
				.map(|row| (row.verdict.clone(), row.reference))
				.collect::<Vec<_>>(),
			[
				(
					TransferVerdict::Superseded(by),
					Some(Reference::Decision(40))
				),
				(
					TransferVerdict::Dead {
						strikes: 2,
						deadline_at: T0
					},
					Some(Reference::Incident(11))
				),
				(TransferVerdict::Healthy, None),
			]
		);
		assert_eq!(rows[0].verdict.as_str(), "superseded");
		assert_eq!(rows[0].items.len(), 1);
	}

	#[test]
	fn the_transfer_itself_comes_before_its_space_or_speed() {
		let mut fake = facts('a', 1);
		fake.fake = true;
		let mut blocked = facts('b', 2);
		blocked.import_blocked = true;
		let mut importing = facts('c', 3);
		importing.importing = true;
		let swap = SwapProposal {
			hash: hash('b'),
			name: "Slow".to_owned(),
			current_eta: None,
			alternative: Alternative {
				title: "Fast".to_owned(),
				size: 1,
				seeders: 50,
				quality_rank: 1,
				approved: true,
			},
			alternative_eta: None,
			discarded_bytes: 0,
			class: ActionClass::A3,
		};
		let orphan = ReclaimCandidate {
			hash: hash('d'),
			name: "Stray".to_owned(),
			bytes: 1,
			reason: ReclaimReason::Orphan,
		};
		let reclaim = report(vec![orphan]);

		let rows = transfer_verdicts(&[fake, blocked, importing], &reclaim, &[swap]);

		let verdicts: Vec<&str> = rows.iter().map(|row| row.verdict.as_str()).collect();
		assert_eq!(verdicts, ["fake", "blocked_import", "importing", "orphan"]);
		assert_eq!(rows[3].items, []);
	}

	fn swap(alternative_eta: Option<u64>, current_eta: Option<u64>, title: &str) -> SwapProposal {
		SwapProposal {
			hash: hash('c'),
			name: "Slow".to_owned(),
			current_eta: current_eta.map(Duration::from_hours),
			alternative: Alternative {
				title: title.to_owned(),
				size: 1,
				seeders: 50,
				quality_rank: 1,
				approved: true,
			},
			alternative_eta: alternative_eta.map(Duration::from_hours),
			discarded_bytes: 0,
			class: ActionClass::A3,
		}
	}

	#[test]
	fn the_order_of_the_input_does_not_change_the_rows() {
		let mut first = facts('a', 3);
		first.incident = Some(9);
		let mut second = facts('a', 4);
		second.strikes = Some(Strikes {
			count: 3,
			deadline_at: T0,
		});
		second.incident = Some(5);
		let mut third = facts('a', 3);
		third.strikes = Some(Strikes {
			count: 1,
			deadline_at: T0,
		});
		third.decision = Some(2);
		let pack = ReclaimCandidate {
			hash: hash('b'),
			name: "Single".to_owned(),
			bytes: 1,
			reason: ReclaimReason::Superseded(Superseder::Pack {
				name: "Pack".to_owned(),
				hash: hash('f'),
			}),
		};
		let orphan = ReclaimCandidate {
			reason: ReclaimReason::Orphan,
			..pack.clone()
		};
		let twin_pack = ReclaimCandidate {
			reason: ReclaimReason::Superseded(Superseder::Pack {
				name: "Another Pack".to_owned(),
				hash: hash('f'),
			}),
			..pack.clone()
		};
		let records = [first, second, third];
		let candidates = [pack, orphan, twin_pack];
		let swaps = [
			swap(None, Some(1), "Unknown"),
			swap(Some(9), Some(20), "Slower"),
			swap(Some(5), Some(30), "Faster"),
		];
		let orders = [
			[0, 1, 2],
			[0, 2, 1],
			[1, 0, 2],
			[1, 2, 0],
			[2, 0, 1],
			[2, 1, 0],
		];

		let rows: Vec<Vec<TransferSummary>> = orders
			.iter()
			.map(|order| {
				let facts: Vec<TransferFacts> =
					order.iter().map(|index| records[*index].clone()).collect();
				let reclaim = report(
					order
						.iter()
						.map(|index| candidates[*index].clone())
						.collect(),
				);
				let swaps: Vec<SwapProposal> =
					order.iter().map(|index| swaps[*index].clone()).collect();
				transfer_verdicts(&facts, &reclaim, &swaps)
			})
			.collect();

		assert!(rows.windows(2).all(|pair| pair[0] == pair[1]));
		assert_eq!(
			rows[0][0].verdict,
			TransferVerdict::Dead {
				strikes: 3,
				deadline_at: T0
			}
		);
		assert_eq!(rows[0][0].reference, Some(Reference::Incident(5)));
		assert_eq!(rows[0][0].items.len(), 2);
		assert_eq!(
			rows[0][1].verdict,
			TransferVerdict::Superseded(Superseder::Pack {
				name: "Another Pack".to_owned(),
				hash: hash('f'),
			})
		);
		assert_eq!(
			rows[0][2].verdict,
			TransferVerdict::SlowSwarm {
				eta: Some(Duration::from_hours(30))
			}
		);
	}
}
