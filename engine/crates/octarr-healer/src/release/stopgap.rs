//! [`StopgapPolicy::decide`] picks at most one profile-rejected offer to grab anyway.
//!
//! It returns [`Decision::Wait`] until [`StopgapPolicy::wait`] has passed since the later of
//! [`Situation::dead_end_since`] and [`Situation::released_at`], and until
//! [`StopgapPolicy::min_searches`] rejected searches since the dead end span at least
//! [`StopgapPolicy::search_spread`]. [`Situation::fill_now`] skips that wait only; screening
//! still applies.
//!
//! A [`Stopgap`] is `A2` when its [`Stopgap::approvals`] set is empty and `A3` otherwise. Each
//! [`Approval`] names one missing condition: a rule outside [`StopgapPolicy::allow`], a size
//! over [`StopgapPolicy::max_automatic_size`], no language evidence, an unknown scope, a good
//! file replaced, or a replacement with no recycle bin. A [`LedgerEntry`] keeps the broken
//! rules of each grab; [`recheck_due`] and [`overdue`] list entries by age.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::time::Duration;

use super::hygiene::{OriginalAudio, Screened, Toxic};
use super::model::{GIB, MIB, MapperEvidence, Offer, Rule};
use super::replace::{Incoming, LibraryFile, Preview, UpgradeRules, preview};
use crate::diagnose::{ActionClass, StopgapCandidate};
use crate::import::EpisodeKey;
use crate::state::Timestamp;
use crate::titles::Language;

const DAY: Duration = Duration::from_hours(24);

/// The values the stopgap policy follows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopgapPolicy {
	/// How long an item waits at a dead end, and after its release, before a stopgap. Default
	/// 14 days.
	pub wait: Duration,
	/// How many searches that saw only rejected releases the wait needs. Default 2.
	pub min_searches: usize,
	/// How far apart the first and the last of those searches have to be. Default 48 hours.
	pub search_spread: Duration,
	/// The rules a stopgap may break without asking. Default: HDTV, 720p, SD and the size floor.
	pub allow: BTreeSet<Rule>,
	/// The smallest size per minute the size floor may be relaxed to, in MiB. Default 5.
	pub min_mib_per_minute: u64,
	/// The largest stopgap taken without asking, in bytes. Default 30 GiB.
	pub max_automatic_size: u64,
	/// Whether a language penalty is set aside for a release that carries the original-audio
	/// marker. Default on: the file check confirms the track after the import.
	pub original_audio_overrides_language: bool,
}

impl Default for StopgapPolicy {
	fn default() -> Self {
		Self {
			wait: DAY * 14,
			min_searches: 2,
			search_spread: DAY * 2,
			allow: BTreeSet::from([
				Rule::Hdtv,
				Rule::Hd720,
				Rule::StandardDefinition,
				Rule::SizeFloor,
			]),
			min_mib_per_minute: 5,
			max_automatic_size: 30 * GIB,
			original_audio_overrides_language: true,
		}
	}
}

/// Where one item stands, as the stopgap policy needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Situation {
	/// Now.
	pub now: Timestamp,
	/// When the current dead end began.
	pub dead_end_since: Timestamp,
	/// When the item aired or was released, when known.
	pub released_at: Option<Timestamp>,
	/// When each search that saw only rejected releases ran. Searches before the current dead
	/// end began do not count.
	pub rejected_searches: Vec<Timestamp>,
	/// The owner asked to fill this title now: the wait is skipped, the candidate rules are not.
	pub fill_now: bool,
	/// The runtime of one episode, in minutes, when the metadata has one.
	pub runtime_minutes: Option<u32>,
	/// The episodes the stopgap is for. A release that lists none is taken to hold these.
	pub episodes: BTreeSet<EpisodeKey>,
	/// The files the library has.
	pub library: Vec<LibraryFile>,
	/// The profile's upgrade settings.
	pub upgrade_rules: UpgradeRules,
	/// Whether the app has a recycle bin, so a replaced file can be brought back.
	pub recycle_bin: bool,
	/// The languages that count as the right audio: the original language and any the profile
	/// accepts.
	pub accepted_languages: Vec<Language>,
	/// Whether the grab's import is held to the episodes the stopgap is for, so a pack's other
	/// episodes are never imported over the library.
	pub import_scoped: bool,
}

/// Why a stopgap needs the owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Approval {
	/// It breaks a rule outside the allow-list.
	Rule(Rule),
	/// It is below the smallest size per minute the size floor may be relaxed to, or the
	/// runtime is unknown so its size per minute cannot be judged.
	BelowSizeFloor,
	/// It is larger than the automatic limit.
	Oversized,
	/// Nothing vouches for its audio language: no original-audio marker, and no accepted
	/// language the app read.
	LanguageUnverified,
	/// It would replace library files that passed the file check.
	ReplacesFiles,
	/// It would replace a file and the app has no recycle bin to bring it back from.
	NoRecycleBin,
	/// What it would replace is not known: it names no episodes and the item names none either,
	/// or it is a pack whose mapping nobody vouched for and whose import is not held to the
	/// item's episodes.
	UnknownScope,
}

/// The stopgap chosen for an item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stopgap {
	/// The offer's position in the list screened.
	pub index: usize,
	/// The release's handle.
	pub guid: String,
	/// Every profile rule it breaks.
	pub broken: BTreeSet<Rule>,
	/// What the grab would do to the library.
	pub preview: Preview,
	/// Why the owner has to approve it. Empty for an automatic stopgap.
	pub approvals: BTreeSet<Approval>,
	/// `A2` when automatic, `A3` when it asks.
	pub class: ActionClass,
	/// Whether the wait was skipped on the owner's word.
	pub filled_now: bool,
}

impl Stopgap {
	/// What the cause engine reads of it.
	#[must_use]
	pub fn candidate(&self) -> StopgapCandidate {
		if self.approvals.is_empty() {
			StopgapCandidate::AllowListed
		} else {
			StopgapCandidate::OutsideAllowList
		}
	}
}

/// What the stopgap policy says for one item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
	/// Not yet. `until` is the earliest the wait can end, `None` while it waits on searches.
	Wait {
		/// The earliest the wait ends by the clock.
		until: Option<Timestamp>,
		/// How many more searches the wait needs.
		searches_needed: usize,
	},
	/// The wait is over, and no offer passes the candidate rules. Each refused offer is listed
	/// with its reasons.
	NoCandidate {
		/// The offers refused, by position, with every reason.
		refused: Vec<(usize, BTreeSet<Toxic>)>,
	},
	/// Grab this one.
	Grab(Stopgap),
}

impl StopgapPolicy {
	/// Returns the [`Decision`] for one item, from what [`screen`](super::screen) said of its
	/// offers. Only offers every rejection of which is a rule of the profile are considered.
	#[must_use]
	pub fn decide(&self, situation: &Situation, screened: &[Screened<'_>]) -> Decision {
		if !situation.fill_now
			&& let Some(wait) = self.waiting(situation)
		{
			return wait;
		}
		let mut chosen: Option<(Key, Stopgap)> = None;
		let mut refused = Vec::new();
		for screen in screened {
			let offer = screen.offer();
			// An offer the profile takes is a normal grab, and one with any rejection outside
			// the profile's rules is not the stopgap policy's to set aside
			let Some(broken) = offer.stopgap_rules() else {
				continue;
			};
			if !screen.is_clean() {
				refused.push((screen.index(), screen.toxic().clone()));
				continue;
			}
			let stopgap = self.judge(screen, broken, situation);
			let key = Key {
				approvals: stopgap.approvals.len(),
				outside: stopgap
					.broken
					.iter()
					.filter(|rule| !self.allows(**rule, screen))
					.count(),
				original_audio: screen.original_audio(),
				single_stereo: screen.single_stereo(),
				quality_rank: offer.quality_rank,
				custom_format_score: offer.custom_format_score,
				seeders: offer.seeders,
				guid: offer.guid.clone(),
			};
			if chosen
				.as_ref()
				.is_none_or(|(best, _)| key.cmp(best) == Ordering::Less)
			{
				chosen = Some((key, stopgap));
			}
		}
		match chosen {
			Some((_, stopgap)) => Decision::Grab(stopgap),
			None => Decision::NoCandidate { refused },
		}
	}

	/// The wait still running, if one is.
	fn waiting(&self, situation: &Situation) -> Option<Decision> {
		let from = situation
			.released_at
			.map_or(situation.dead_end_since, |released| {
				released.max(situation.dead_end_since)
			});
		let until = from.saturating_add(self.wait);
		let mut searches: Vec<Timestamp> = situation
			.rejected_searches
			.iter()
			.copied()
			.filter(|at| situation.dead_end_since <= *at && *at <= situation.now)
			.collect();
		searches.sort_unstable();
		let spread = match (searches.first(), searches.last()) {
			(Some(first), Some(last)) => last.duration_since(*first).unwrap_or_default(),
			_ => Duration::ZERO,
		};
		let searches_needed = self
			.min_searches
			.saturating_sub(searches.len())
			.max(usize::from(
				spread < self.search_spread && self.min_searches > 1,
			));
		(situation.now < until || searches_needed > 0).then_some(Decision::Wait {
			until: (situation.now < until).then_some(until),
			searches_needed,
		})
	}

	/// Whether a stopgap may break `rule` without asking. A language penalty is set aside for a
	/// release that carries the original-audio marker; it stays in the ledger.
	fn allows(&self, rule: Rule, screen: &Screened<'_>) -> bool {
		self.allow.contains(&rule)
			|| (rule == Rule::Language
				&& self.original_audio_overrides_language
				&& screen.original_audio() == OriginalAudio::Marked)
	}

	/// What it takes to grab one clean offer.
	fn judge(
		&self,
		screen: &Screened<'_>,
		broken: BTreeSet<Rule>,
		situation: &Situation,
	) -> Stopgap {
		let offer = screen.offer();
		let mut approvals: BTreeSet<Approval> = broken
			.iter()
			.filter(|rule| !self.allows(**rule, screen))
			.map(|rule| Approval::Rule(*rule))
			.collect();
		if broken.contains(&Rule::SizeFloor) && self.allow.contains(&Rule::SizeFloor) {
			let per_minute = situation.runtime_minutes.and_then(|minutes| {
				let minutes = u64::from(minutes).checked_mul(offer.episode_count())?;
				offer.size.checked_div(minutes)
			});
			if per_minute.is_none_or(|bytes| bytes < self.min_mib_per_minute.saturating_mul(MIB)) {
				approvals.insert(Approval::BelowSizeFloor);
			}
		}
		if offer.size > self.max_automatic_size {
			approvals.insert(Approval::Oversized);
		}
		if !language_vouched(screen, situation) {
			approvals.insert(Approval::LanguageUnverified);
		}
		// A pack's preview is only as good as its mapping: without one the app made or the range
		// mapper vouched for, it may hold episodes the library has, which a preview of the wanted
		// ones alone would hide. A scoped import imports only the wanted ones whatever it holds.
		let mapped =
			!offer.episodes.is_empty() && offer.mapper.is_none_or(MapperEvidence::is_validated);
		let scoped = !offer.is_pack() || situation.import_scoped || mapped;
		let holds = if offer.episodes.is_empty() {
			situation.episodes.clone()
		} else if situation.import_scoped {
			offer
				.holds()
				.intersection(&situation.episodes)
				.copied()
				.collect()
		} else {
			offer.holds()
		};
		if holds.is_empty() || !scoped {
			approvals.insert(Approval::UnknownScope);
		}
		let preview = preview(
			&holds,
			Incoming::of(offer),
			&situation.library,
			&situation.upgrade_rules,
		);
		if preview.replaces_good_files() {
			approvals.insert(Approval::ReplacesFiles);
		}
		if !preview.replaces.is_empty() && !situation.recycle_bin {
			approvals.insert(Approval::NoRecycleBin);
		}
		Stopgap {
			index: screen.index(),
			guid: offer.guid.clone(),
			broken,
			preview,
			class: if approvals.is_empty() {
				ActionClass::A2
			} else {
				ActionClass::A3
			},
			approvals,
			filled_now: situation.fill_now,
		}
	}
}

/// Whether something vouches for the offer's audio language: the original-audio marker, or a
/// language the app read that counts as right, with no language penalty against it.
fn language_vouched(screen: &Screened<'_>, situation: &Situation) -> bool {
	let offer = screen.offer();
	let penalised = offer
		.override_rules()
		.is_some_and(|rules| rules.contains(&Rule::Language));
	screen.original_audio() == OriginalAudio::Marked
		|| (!penalised
			&& offer
				.languages
				.iter()
				.any(|language| situation.accepted_languages.contains(language)))
}

/// The order stopgaps are preferred in: fewest approvals, fewest rules outside the
/// allow-list, the original audio marked, not a lone stereo track, then the profile's own
/// order, then the handle so the choice never depends on the order of the offers.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Key {
	approvals: usize,
	outside: usize,
	original_audio: OriginalAudio,
	single_stereo: bool,
	quality_rank: i32,
	custom_format_score: i32,
	seeders: super::model::Seeders,
	guid: String,
}

impl Ord for Key {
	fn cmp(&self, other: &Self) -> Ordering {
		self.approvals
			.cmp(&other.approvals)
			.then_with(|| self.outside.cmp(&other.outside))
			.then_with(|| other.original_audio.cmp(&self.original_audio))
			.then_with(|| self.single_stereo.cmp(&other.single_stereo))
			.then_with(|| other.quality_rank.cmp(&self.quality_rank))
			.then_with(|| other.custom_format_score.cmp(&self.custom_format_score))
			.then_with(|| other.seeders.cmp(&self.seeders))
			.then_with(|| self.guid.cmp(&other.guid))
	}
}

impl PartialOrd for Key {
	fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
		Some(self.cmp(other))
	}
}

/// How long a stopgap may stay before it is reported as never upgraded. Default 90 days.
pub const STOPGAP_REPORT_AFTER: Duration = Duration::from_hours(90 * 24);

/// How often a stopgap in place is checked again for an upgrade. Default 30 days.
pub const STOPGAP_RECHECK_EVERY: Duration = Duration::from_hours(30 * 24);

/// An upgrade the library has installed: the files imported, and what octarr checked of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledUpgrade {
	/// The episodes whose files it installed.
	pub episodes: BTreeSet<EpisodeKey>,
	/// When it was installed.
	pub installed_at: Timestamp,
	/// The profile rules it breaks: none for an upgrade the profile accepts.
	pub broken: BTreeSet<Rule>,
	/// Whether its files passed the file check.
	pub passed_file_check: bool,
}

/// One stopgap taken, as the ledger keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerEntry {
	/// The release's handle.
	pub guid: String,
	/// The release title.
	pub title: String,
	/// The episodes it was grabbed for.
	pub episodes: BTreeSet<EpisodeKey>,
	/// The rules it broke: what an upgrade has to satisfy for the stopgap to end.
	pub broken: BTreeSet<Rule>,
	/// The class it was taken under.
	pub class: ActionClass,
	/// Whether the wait was skipped on the owner's word.
	pub filled_now: bool,
	/// When it was grabbed.
	pub grabbed_at: Timestamp,
	/// When it was last checked for an upgrade.
	pub checked_at: Option<Timestamp>,
	/// When a verified upgrade retired it.
	pub upgraded_at: Option<Timestamp>,
}

impl LedgerEntry {
	/// The entry for a stopgap grabbed at `grabbed_at` for `episodes`.
	#[must_use]
	pub fn record(
		stopgap: &Stopgap,
		offer: &Offer,
		episodes: impl IntoIterator<Item = EpisodeKey>,
		grabbed_at: Timestamp,
	) -> Self {
		Self {
			guid: stopgap.guid.clone(),
			title: offer.title.clone(),
			episodes: episodes.into_iter().collect(),
			broken: stopgap.broken.clone(),
			class: stopgap.class,
			filled_now: stopgap.filled_now,
			grabbed_at,
			checked_at: None,
			upgraded_at: None,
		}
	}

	/// Whether the stopgap is still in place and older than `after`.
	#[must_use]
	pub fn overdue(&self, now: Timestamp, after: Duration) -> bool {
		self.upgraded_at.is_none()
			&& now
				.duration_since(self.grabbed_at)
				.is_some_and(|age| age >= after)
	}

	/// Whether the stopgap is still in place and its last check, or its grab, is at least
	/// `every` ago.
	#[must_use]
	pub fn recheck_due(&self, now: Timestamp, every: Duration) -> bool {
		let last = self.checked_at.unwrap_or(self.grabbed_at);
		self.upgraded_at.is_none() && now.duration_since(last).is_some_and(|since| since >= every)
	}

	/// Notes a check made at `at`.
	pub fn checked(&mut self, at: Timestamp) {
		self.checked_at = Some(at);
	}

	/// Retires the stopgap when `upgrade` ends it: installed after the grab, for every episode
	/// the stopgap was for, breaking no rule of the profile, and through the file check.
	/// Returns whether it did.
	pub fn retire(&mut self, upgrade: &InstalledUpgrade) -> bool {
		let ends = self.upgraded_at.is_none()
			&& upgrade.installed_at >= self.grabbed_at
			&& self.episodes.is_subset(&upgrade.episodes)
			&& upgrade.broken.is_empty()
			&& upgrade.passed_file_check;
		if ends {
			self.upgraded_at = Some(upgrade.installed_at);
		}
		ends
	}
}

/// The entries of a ledger to report: every stopgap still in place and older than `after`,
/// oldest first.
#[must_use]
pub fn overdue(ledger: &[LedgerEntry], now: Timestamp, after: Duration) -> Vec<&LedgerEntry> {
	oldest_first(ledger.iter().filter(|entry| entry.overdue(now, after)))
}

/// The entries of a ledger to check again for an upgrade, oldest first.
#[must_use]
pub fn recheck_due(ledger: &[LedgerEntry], now: Timestamp, every: Duration) -> Vec<&LedgerEntry> {
	oldest_first(ledger.iter().filter(|entry| entry.recheck_due(now, every)))
}

fn oldest_first<'a>(entries: impl Iterator<Item = &'a LedgerEntry>) -> Vec<&'a LedgerEntry> {
	let mut entries: Vec<&LedgerEntry> = entries.collect();
	entries.sort_by(|a, b| {
		a.grabbed_at
			.cmp(&b.grabbed_at)
			.then_with(|| a.guid.cmp(&b.guid))
	});
	entries
}
