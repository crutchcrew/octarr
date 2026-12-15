//! A healthy download on a thin swarm, and the better-seeded release that could replace it.

use std::time::Duration;

use super::model::{TransferHash, human_duration};
use crate::cause::Cause;
use crate::diagnose::ActionClass;

/// A download in progress, with what the last window of observation showed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveDownload {
	pub hash: TransferHash,
	pub name: String,
	pub size: u64,
	pub downloaded: u64,
	/// Seeds actually connected, not the count the indexer lists.
	pub connected_seeds: u32,
	/// The mean speed over the observation window, in bytes per second.
	pub average_speed: u64,
	/// How long the window covers.
	pub observed_for: Duration,
	/// The release's rank in the quality profile: higher is better.
	pub quality_rank: i32,
}

/// A release from the release cache that could take the download's place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alternative {
	pub title: String,
	pub size: u64,
	pub seeders: u32,
	pub quality_rank: i32,
	/// The quality profile and the release rules accept it.
	pub approved: bool,
}

/// The limits of the slow-swarm check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwarmPolicy {
	/// How long the download has to be watched before its speed counts.
	pub window: Duration,
	/// An estimated time left above this is too slow.
	pub eta_limit: Duration,
	/// How many times the connected seeds an alternative needs.
	pub seeder_factor: u32,
	/// Below this share downloaded, in thousandths, the swap may happen on its own.
	pub automatic_below_permille: u32,
}

impl Default for SwarmPolicy {
	fn default() -> Self {
		Self {
			window: Duration::from_hours(2),
			eta_limit: Duration::from_hours(24),
			seeder_factor: 5,
			automatic_below_permille: 50,
		}
	}
}

/// The swap offered to the owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwapProposal {
	pub hash: TransferHash,
	pub name: String,
	/// `None` when nothing is arriving at all.
	pub current_eta: Option<Duration>,
	pub alternative: Alternative,
	/// The alternative's time, estimated from the speed each seed gives now.
	pub alternative_eta: Option<Duration>,
	/// What the swap throws away.
	pub discarded_bytes: u64,
	pub class: ActionClass,
}

impl SwapProposal {
	#[must_use]
	pub const fn cause(&self) -> Cause {
		Cause::SlowSwarm
	}

	/// The offer as the owner reads it.
	#[must_use]
	pub fn explain(&self) -> String {
		let eta = |eta: Option<Duration>| eta.map_or_else(|| "never".to_owned(), human_duration);
		format!(
			"{} would finish in {}; {} with {} seeders in about {}. Swapping discards {} bytes.",
			self.name,
			eta(self.current_eta),
			self.alternative.title,
			self.alternative.seeders,
			eta(self.alternative_eta),
			self.discarded_bytes
		)
	}
}

/// The swap to offer for a download on a thin swarm, or `None` when it is fast enough, has not
/// been watched long enough, or nothing approved is clearly better seeded and faster.
///
/// Each alternative's time is estimated before they are ranked, from the speed each connected
/// seed gives now: a release that is larger than its extra seeders make up for never wins, and
/// the fastest estimate is offered.
#[must_use]
pub fn slow_swarm(
	download: &ActiveDownload,
	alternatives: &[Alternative],
	policy: &SwarmPolicy,
) -> Option<SwapProposal> {
	if download.observed_for < policy.window || download.downloaded >= download.size {
		return None;
	}
	let current_eta = eta(
		download.size.saturating_sub(download.downloaded),
		u128::from(download.average_speed),
	);
	if current_eta.is_some_and(|eta| eta <= policy.eta_limit) {
		return None;
	}
	let needed = u128::from(download.connected_seeds.max(1)) * u128::from(policy.seeder_factor);
	let per_seed = u128::from(download.average_speed) / u128::from(download.connected_seeds.max(1));

	let (alternative, alternative_eta) = alternatives
		.iter()
		.filter(|alternative| {
			alternative.approved
				&& alternative.quality_rank >= download.quality_rank
				&& u128::from(alternative.seeders) >= needed
		})
		.map(|alternative| {
			let estimate = eta(alternative.size, per_seed * u128::from(alternative.seeders));
			(alternative, estimate)
		})
		// A swap is only offered for an alternative with an estimate that beats the current
		// download: with no estimate, faster is a guess.
		.filter(|(_, estimate)| match (*estimate, current_eta) {
			(Some(estimate), Some(current)) => estimate < current,
			(Some(_), None) => true,
			(None, _) => false,
		})
		.min_by(|(a, a_eta), (b, b_eta)| {
			match (a_eta, b_eta) {
				(Some(a), Some(b)) => a.cmp(b),
				(Some(_), None) => std::cmp::Ordering::Less,
				(None, Some(_)) => std::cmp::Ordering::Greater,
				(None, None) => std::cmp::Ordering::Equal,
			}
			.then(b.seeders.cmp(&a.seeders))
			.then(b.quality_rank.cmp(&a.quality_rank))
			.then_with(|| a.title.cmp(&b.title))
		})?;

	let early = u128::from(download.downloaded) * 1000
		< u128::from(download.size) * u128::from(policy.automatic_below_permille);
	Some(SwapProposal {
		hash: download.hash.clone(),
		name: download.name.clone(),
		current_eta,
		alternative: alternative.clone(),
		alternative_eta,
		discarded_bytes: download.downloaded,
		class: if early {
			ActionClass::A2
		} else {
			ActionClass::A3
		},
	})
}

fn eta(remaining: u64, speed: u128) -> Option<Duration> {
	(speed > 0).then(|| {
		let seconds = u128::from(remaining).div_ceil(speed);
		Duration::from_secs(u64::try_from(seconds).unwrap_or(u64::MAX))
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	const GIB: u64 = 1 << 30;

	fn download(downloaded: u64) -> ActiveDownload {
		ActiveDownload {
			hash: TransferHash::parse(&"e".repeat(40)).unwrap_or_else(|| unreachable!()),
			name: "Ember.Coast.S01.1080p".to_owned(),
			size: 40 * GIB,
			downloaded,
			connected_seeds: 1,
			average_speed: 100_000,
			observed_for: Duration::from_hours(3),
			quality_rank: 5,
		}
	}

	fn alternative(title: &str, seeders: u32, rank: i32) -> Alternative {
		Alternative {
			title: title.to_owned(),
			size: 38 * GIB,
			seeders,
			quality_rank: rank,
			approved: true,
		}
	}

	#[test]
	fn a_thin_swarm_with_a_better_seeded_release_is_offered_a_swap() {
		let alternatives = [
			alternative("Ember.Coast.S01.720p", 90, 3),
			alternative("Ember.Coast.S01.1080p.B", 12, 5),
			alternative("Ember.Coast.S01.1080p.C", 4, 5),
		];

		let proposal = slow_swarm(&download(GIB), &alternatives, &SwarmPolicy::default());

		let Some(proposal) = proposal else {
			panic!("a swap is offered");
		};
		assert_eq!(proposal.alternative.title, "Ember.Coast.S01.1080p.B");
		assert_eq!(proposal.class, ActionClass::A2);
		assert_eq!(proposal.discarded_bytes, GIB);
		assert!(proposal.current_eta > proposal.alternative_eta);
		assert_eq!(proposal.cause().id(), "F-Q13");
		assert!(
			proposal
				.explain()
				.starts_with("Ember.Coast.S01.1080p would finish in ")
		);
	}

	#[test]
	fn past_the_automatic_share_the_owner_decides() {
		let alternatives = [alternative("Ember.Coast.S01.1080p.B", 12, 5)];

		let proposal = slow_swarm(&download(10 * GIB), &alternatives, &SwarmPolicy::default());

		assert_eq!(
			proposal.map(|proposal| proposal.class),
			Some(ActionClass::A3)
		);
	}

	#[test]
	fn fast_enough_short_watched_or_unmatched_is_left_alone() {
		let alternatives = [alternative("Ember.Coast.S01.1080p.B", 12, 5)];
		let mut fast = download(GIB);
		fast.average_speed = 10_000_000;
		let mut new = download(GIB);
		new.observed_for = Duration::from_mins(30);
		let mut unapproved = alternatives.clone();
		unapproved[0].approved = false;

		assert_eq!(
			slow_swarm(&fast, &alternatives, &SwarmPolicy::default()),
			None
		);
		assert_eq!(
			slow_swarm(&new, &alternatives, &SwarmPolicy::default()),
			None
		);
		assert_eq!(
			slow_swarm(&download(GIB), &unapproved, &SwarmPolicy::default()),
			None
		);
	}

	#[test]
	fn no_swap_is_offered_without_an_estimate() {
		let mut stalled = download(GIB);
		stalled.average_speed = 0;
		stalled.connected_seeds = 0;
		let mut silent = download(GIB);
		silent.average_speed = 0;
		let alternatives = [alternative("Ember.Coast.S01.1080p.B", 6, 6)];

		assert_eq!(
			slow_swarm(&stalled, &alternatives, &SwarmPolicy::default()),
			None
		);
		assert_eq!(
			slow_swarm(&silent, &alternatives, &SwarmPolicy::default()),
			None
		);
	}

	#[test]
	fn a_larger_slower_release_does_not_beat_the_current_one() {
		let huge = Alternative {
			size: 4_000 * GIB,
			..alternative("Ember.Coast.S01.Remux", 6, 9)
		};

		assert_eq!(
			slow_swarm(&download(GIB), &[huge], &SwarmPolicy::default()),
			None
		);
	}

	#[test]
	fn the_fastest_estimate_wins_over_the_most_seeders() {
		let crowded = Alternative {
			size: 300 * GIB,
			..alternative("Ember.Coast.S01.Remux", 60, 5)
		};
		let lean = alternative("Ember.Coast.S01.1080p.B", 12, 5);

		let proposal = slow_swarm(&download(GIB), &[crowded, lean], &SwarmPolicy::default());

		assert_eq!(
			proposal.map(|proposal| proposal.alternative.title),
			Some("Ember.Coast.S01.1080p.B".to_owned())
		);
	}

	#[test]
	fn a_huge_seed_factor_does_not_wrap_the_threshold() {
		let mut thin = download(GIB);
		thin.connected_seeds = 2;
		let policy = SwarmPolicy {
			seeder_factor: u32::MAX,
			..SwarmPolicy::default()
		};
		let swarm = alternative("Ember.Coast.S01.1080p.B", u32::MAX, 5);

		assert_eq!(slow_swarm(&thin, &[swarm], &policy), None);
	}
}
