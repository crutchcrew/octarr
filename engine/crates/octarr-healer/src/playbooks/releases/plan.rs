//! What the release playbooks do for one wanted item, as pure logic over what the pass read.
//!
//! - A dead end waits out the stopgap policy, then grabs the stopgap that breaks the fewest
//!   rules: `A2` when it breaks only allow-listed rules, `A3` through the override playbook
//!   when it asks the owner.
//! - A pack the app turns down is planned for the missing episodes alone, and the import is
//!   handed exactly those; what it may replace is read over every episode it holds, since the
//!   app fetches all of it. One reaching past the season searched, or holding episodes whose
//!   place is not known, is held.
//! - Before any grab, a release whose episodes reach past the ones asked for is held, and so is
//!   one whose title fits another series of the same name.

use std::collections::BTreeSet;
use std::time::Duration;

use crate::diagnose::ActionClass;
use crate::import::EpisodeKey;
use crate::release::{
	Capabilities, Confidence, Decision, HygienePolicy, MappingVerdict, Offer, PackContext,
	PackPolicy, Rejection, Situation, Standing, StopgapPolicy, UpgradeRules, check_mapping, guard,
	plan_pack, screen,
};
use crate::release::{Claims, SeriesIdentity, Verdict};
use crate::state::Timestamp;
use crate::titles::{AliasTable, PackShape, YearSanity, normalize_title};

use crate::reconcile::fleet::{ReleaseItem, ShowRead};
use crate::reconcile::write::{
	Arr, FILL_NOW, FleetWrite, OVERRIDE_GRAB, PACK_GRAB, PlaybookSpec, STOPGAP_GRAB,
};

use super::offers::OfferMeta;

/// How long a dead end has lasted, and the searches that saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeadEndState {
	/// Unix seconds.
	pub since: i64,
	/// Unix seconds of each search that saw only rejected releases.
	pub searches: Vec<i64>,
	pub fill_now: bool,
}

/// A grab the pass proposes.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Grab {
	pub spec: PlaybookSpec,
	pub write: FleetWrite,
	pub description: String,
	/// The rules it breaks, by name: what an upgrade has to satisfy to retire it.
	pub broken: Vec<String>,
	pub class: ActionClass,
	/// Whether the files it imports are held to the original audio before it closes.
	pub forced: bool,
}

/// What the pass does for one item.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Next {
	/// A release that passes the profile exists, or none at all: the app's own search handles it.
	Nothing,
	/// The stopgap policy waits, for the reason given.
	Wait(String),
	/// A candidate exists and is held for the owner, for the reason given.
	Hold(String),
	Grab(Box<Grab>),
}

impl Next {
	/// The words the page shows.
	pub(crate) fn words(&self) -> String {
		match self {
			Self::Nothing => "nothing to do".to_owned(),
			Self::Wait(why) => format!("waiting: {why}"),
			Self::Hold(why) => format!("held: {why}"),
			Self::Grab(grab) => grab.description.clone(),
		}
	}
}

/// The upgrade settings the plan reads when the profile's are not known: every upgrade counts.
const fn upgrade_rules() -> UpgradeRules {
	UpgradeRules {
		upgrades_allowed: true,
		cutoff_rank: i32::MAX,
		cutoff_format_score: i32::MAX,
		min_format_score_increment: 1,
		propers: true,
	}
}

fn key(id: i64) -> u64 {
	u64::try_from(id).unwrap_or(0)
}

/// The series of the same app that share the item's title, as the identity guard reads them.
fn identity(item: &ReleaseItem, shows: &[ShowRead]) -> (SeriesIdentity, Vec<SeriesIdentity>) {
	let of = |show: &ShowRead| SeriesIdentity {
		id: key(show.id),
		title: show.title.clone(),
		tvdb_id: show.tvdb_id,
		runtime_minutes: show.runtime_minutes,
		..SeriesIdentity::default()
	};
	let target = shows
		.iter()
		.find(|show| show.app == item.app && show.id == item.id)
		.map_or_else(
			|| SeriesIdentity {
				id: key(item.id),
				title: item.title.clone(),
				runtime_minutes: item.runtime_minutes,
				..SeriesIdentity::default()
			},
			of,
		);
	let others = shows
		.iter()
		.filter(|show| show.app == item.app && show.id != item.id)
		.map(of)
		.collect();
	(target, others)
}

/// Whether the identity guard holds `offer` for `item`, and why.
fn held(item: &ReleaseItem, offer: &Offer, shows: &[ShowRead]) -> Option<String> {
	if item.arr != Arr::Sonarr {
		return None;
	}
	let (target, others) = identity(item, shows);
	let claims = Claims {
		release: Some(offer.parsed.clone()),
		runtime_minutes: item.runtime_minutes,
		..Claims::default()
	};
	match guard(&target, &others, &claims) {
		Verdict::Clear => None,
		Verdict::Hold(collision) => Some(format!(
			"the release title also fits {} other series of the same name; the owner picks the \
			 series before anything is imported",
			collision.siblings.len()
		)),
	}
}

/// Whether a grab the owner asks for must wait for the owner to say which series `offer` is.
/// Beside what the identity guard holds, a title another series of the app shares is enough,
/// unless an alias with the year the release names places it on `item`'s series: the owner is
/// asked to settle it, never left to find out after the import.
pub(crate) fn collision(
	item: &ReleaseItem,
	offer: &Offer,
	shows: &[ShowRead],
	aliases: &AliasTable<u64>,
) -> Option<String> {
	if let Some(why) = held(item, offer, shows) {
		return Some(why);
	}
	if item.arr != Arr::Sonarr {
		return None;
	}
	let title = normalize_title(&item.title).key;
	let shared = shows
		.iter()
		.filter(|show| show.app == item.app && show.id != item.id)
		.filter(|show| !title.is_empty() && normalize_title(&show.title).key == title)
		.count();
	let placed = aliases
		.match_release(&offer.parsed)
		.matched()
		// Only an alias carrying the year the release names tells two shows of one name apart:
		// any other title they share fits the other one as well
		.is_some_and(|candidate| {
			candidate.show == key(item.id) && candidate.year == YearSanity::Named
		});
	(shared > 0 && !placed).then(|| {
		format!(
			"the release title also fits {shared} other series of the same name; the owner picks \
			 the series before anything is grabbed"
		)
	})
}

fn ids(episodes: impl IntoIterator<Item = EpisodeKey>) -> Vec<i64> {
	episodes
		.into_iter()
		.filter_map(|episode| i64::try_from(episode).ok())
		.collect()
}

fn grab_write(
	item: &ReleaseItem,
	offer: &Offer,
	meta: &OfferMeta,
	episodes: impl IntoIterator<Item = EpisodeKey>,
) -> FleetWrite {
	FleetWrite::GrabRelease {
		arr: item.arr,
		guid: offer.guid.clone(),
		indexer_id: meta.indexer_id,
		item: item.item.clone(),
		episodes: ids(episodes),
		covers: ids(offer.holds()),
		title: offer.title.clone(),
	}
}

/// Why `offer` can't be grabbed for what `item`'s search covered, if it can't. A grab names the
/// release upstream and the app fetches all of it: nothing narrows it back to the episodes asked
/// for. So a release is grabbed only where every episode it holds is known to sit in the season
/// searched; those it holds beyond the ones asked for show in what it replaces.
pub(crate) fn out_of_scope(item: &ReleaseItem, offer: &Offer, meta: &OfferMeta) -> Option<String> {
	if item.arr != Arr::Sonarr {
		return None;
	}
	// A release that names several seasons, or that the app turned down as spanning them, is
	// fetched whole whatever few episodes it was mapped to
	if matches!(
		offer.parsed.shape,
		PackShape::MultiSeasonPack | PackShape::CompleteSeries
	) || offer.rejections.contains(&Rejection::MultiSeason)
	{
		return Some("it spans several seasons, beyond the one searched".to_owned());
	}
	let holds = offer.holds();
	if holds.is_empty() {
		return offer
			.is_pack()
			.then(|| "which episodes it holds is not known".to_owned());
	}
	// A season the app mapped any episode to, or named for the release, beyond the one searched
	// is out of reach whatever else it holds: it is checked before anything is taken as asked for
	if let Some(season) = item.season {
		let beyond: Vec<String> = meta
			.seasons
			.iter()
			.filter(|other| **other != season)
			.map(ToString::to_string)
			.collect();
		if !beyond.is_empty() {
			return Some(format!(
				"it reaches into season(s) {} beyond the one searched",
				beyond.join(", ")
			));
		}
	}
	let requested: BTreeSet<EpisodeKey> = item.episodes.iter().map(|id| key(*id)).collect();
	if holds.is_subset(&requested) {
		return None;
	}
	if item.season.is_none() {
		return Some("the season searched is not known".to_owned());
	}
	(meta.unplaced || meta.seasons.is_empty())
		.then(|| "the season of some episode it holds is not known".to_owned())
}

/// What to do for `item`, given what its search offered.
#[expect(
	clippy::too_many_arguments,
	clippy::too_many_lines,
	reason = "The plan reads each part of the pass's read; a struct for them would only rename them"
)]
pub(crate) fn decide(
	item: &ReleaseItem,
	offers: &[Offer],
	meta: &[OfferMeta],
	standing: &Standing,
	state: Option<&DeadEndState>,
	aliases: &AliasTable<u64>,
	shows: &[ShowRead],
	capabilities: Capabilities,
	now: i64,
) -> Next {
	let show = key(item.id);
	let requested: BTreeSet<EpisodeKey> = item.episodes.iter().map(|id| key(*id)).collect();
	let screened = screen(offers, &show, aliases, &HygienePolicy::default());
	let accepted_languages = item
		.original_language
		.as_deref()
		.and_then(super::offers::language_of)
		.into_iter()
		.collect();

	if let (Standing::DeadEnd(_), Some(state)) = (standing, state) {
		let situation = Situation {
			now: Timestamp::from_unix_seconds(now),
			dead_end_since: Timestamp::from_unix_seconds(state.since),
			released_at: item.released_at.map(Timestamp::from_unix_seconds),
			rejected_searches: state
				.searches
				.iter()
				.map(|at| Timestamp::from_unix_seconds(*at))
				.collect(),
			fill_now: state.fill_now,
			runtime_minutes: item.runtime_minutes,
			episodes: requested.clone(),
			library: Vec::new(),
			upgrade_rules: upgrade_rules(),
			recycle_bin: item.recycle_bin,
			accepted_languages,
			import_scoped: false,
		};
		match StopgapPolicy::default().decide(&situation, &screened) {
			Decision::Wait {
				until,
				searches_needed,
			} => {
				let until = until.and_then(|until| {
					until
						.duration_since(situation.now)
						.map(|left| left.as_secs().div_ceil(3600))
				});
				return Next::Wait(match (until, searches_needed) {
					(Some(hours), _) => format!("the waiting period ends in about {hours} h"),
					(None, searches) => format!("{searches} more search(es) must find no release"),
				});
			}
			Decision::NoCandidate { refused } if refused.is_empty() => {}
			Decision::NoCandidate { refused } => {
				return Next::Hold(format!(
					"{} candidate(s) refused by the release checks",
					refused.len()
				));
			}
			Decision::Grab(stopgap) => {
				let (Some(offer), Some(meta)) =
					(offers.get(stopgap.index), meta.get(stopgap.index))
				else {
					return Next::Nothing;
				};
				if let Some(why) = out_of_scope(item, offer, meta) {
					return Next::Hold(why);
				}
				if item.arr == Arr::Sonarr && !offer.holds().is_empty() {
					let (_, verdict) = check_mapping(&requested, &offer.holds());
					if let MappingVerdict::OverMapped { extra, .. } = verdict {
						return Next::Hold(format!(
							"it maps to {} episode(s) that were not asked for",
							extra.len()
						));
					}
				}
				if let Some(why) = held(item, offer, shows) {
					return Next::Hold(why);
				}
				let spec = match (stopgap.class, stopgap.filled_now) {
					(ActionClass::A2, true) => FILL_NOW,
					(ActionClass::A2, false) => STOPGAP_GRAB,
					_ => OVERRIDE_GRAB,
				};
				let broken: Vec<String> = stopgap
					.broken
					.iter()
					.map(|rule| rule.as_str().to_owned())
					.collect();
				let replaces = stopgap.preview.replaces.len();
				return Next::Grab(Box::new(Grab {
					spec,
					write: grab_write(item, offer, meta, requested.iter().copied()),
					description: format!(
						"Stopgap for {}: {} (breaks {}; replaces {replaces} file(s))",
						item.title,
						offer.title,
						if broken.is_empty() {
							"no rule".to_owned()
						} else {
							broken.join(", ")
						}
					),
					broken,
					class: stopgap.class,
					forced: true,
				}));
			}
		}
	}

	if item.arr != Arr::Sonarr || matches!(standing, Standing::Viable | Standing::NoRelease) {
		return Next::Nothing;
	}
	// A pack the app turns down, planned for the missing episodes alone
	let none = BTreeSet::new();
	for screen in &screened {
		let offer = screen.offer();
		if !offer.is_pack() {
			continue;
		}
		let context = PackContext {
			missing: &requested,
			covered_by_singles: &none,
			library: &[],
			upgrade_rules: upgrade_rules(),
			confidence: Confidence::of(&aliases.match_release(&offer.parsed), &show, offer),
			capabilities,
		};
		let Ok(pack) = plan_pack(screen, &context, PackPolicy::default()) else {
			continue;
		};
		let Some(meta) = meta.get(screen.index()) else {
			continue;
		};
		if let Some(why) = out_of_scope(item, offer, meta) {
			return Next::Hold(why);
		}
		if let Some(why) = held(item, offer, shows) {
			return Next::Hold(why);
		}
		return Next::Grab(Box::new(Grab {
			spec: PACK_GRAB,
			write: grab_write(item, offer, meta, pack.handoff.requested.iter().copied()),
			description: format!(
				"Pack for {}: {} for {} missing episode(s) only",
				item.title,
				offer.title,
				pack.handoff.requested.len()
			),
			broken: Vec::new(),
			class: pack.class,
			forced: true,
		}));
	}
	Next::Nothing
}

/// How long the dead-end history keeps a search.
pub(crate) const SEARCH_MEMORY: Duration = Duration::from_hours(24 * 30);
