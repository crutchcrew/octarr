//! The alias table and title matching, with the noise guard of `F-S12`.
//!
//! A release matches a show only when one of its titles, whole, equals the show's title or one
//! of its aliases after normalising, and the year and season the release gives do not rule the
//! show out. A title that merely contains a show's words is reported as a near miss, never as a
//! match. Two shows that both qualify are reported as ambiguous: the table never picks one.

use std::collections::BTreeMap;

use super::model::{Family, ParsedRelease, YearSpan};
use super::normalize::{NormalizedTitle, normalize_title};

/// Where a title of a show comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AliasSource {
	/// The show's own title in the library.
	Canonical,
	/// The alternate titles the library app lists. Read-only there, so they are copied here.
	App,
	/// Added by the owner.
	Owner,
	/// Learned from a grab the owner approved.
	Learned,
}

/// One title of a show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alias {
	/// The title as given.
	pub title: String,
	/// The title as compared.
	pub normalized: NormalizedTitle,
	/// Where it comes from.
	pub source: AliasSource,
}

/// The years a show has aired in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShowYears {
	/// The year it began.
	pub first: u16,
	/// The year it ended; `None` while it is still running.
	pub last: Option<u16>,
}

impl ShowYears {
	fn contains(self, year: u16) -> bool {
		self.first <= year && self.last.is_none_or(|last| year <= last)
	}

	fn overlaps(self, years: YearSpan) -> bool {
		self.first <= years.last && self.last.is_none_or(|last| years.first <= last)
	}
}

/// A show as the matcher needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Show<K> {
	/// The caller's key for the show.
	pub id: K,
	/// The title in the library.
	pub title: String,
	/// The years it has aired in, when known.
	pub years: Option<ShowYears>,
	/// The highest season number it has, when known.
	pub last_season: Option<u32>,
}

/// What the release's years say about a show whose title matched, weakest first. Among several
/// shows with the title, only the strongest are kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum YearSanity {
	/// The alias carries a year the release does not give.
	Missing,
	/// Nothing to compare: no year on one side.
	Unknown,
	/// The release's year falls in the years the show aired.
	Aired,
	/// The alias itself carries the release's year, as in "Example Show (2019)".
	Named,
}

/// What the release's seasons say about a show whose title matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SeasonSanity {
	/// Nothing to compare: no seasons on one side.
	Unknown,
	/// The show has every season the release names.
	Confirmed,
}

/// A show a release title equals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate<K> {
	/// The show.
	pub show: K,
	/// The alias that matched, as given.
	pub alias: String,
	/// Where that alias comes from.
	pub source: AliasSource,
	/// Which title of the release matched: an index into [`ParsedRelease::titles`].
	pub title_index: usize,
	/// The year check.
	pub year: YearSanity,
	/// The season check.
	pub season: SeasonSanity,
}

/// Why a show whose words appear in a release is not a match.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NearMissReason {
	/// The release title contains the alias and more: another show, a spin-off, a "making of".
	TitleContainsAlias,
	/// The alias contains the release title and more.
	AliasContainsTitle,
	/// The titles are equal but the release's year rules the show out.
	YearMismatch,
	/// The titles are equal but the release names a season the show does not have, and the
	/// years its episodes aired in do not vouch for it.
	SeasonOutOfRange,
}

/// A show that came close and was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NearMiss<K> {
	/// The show.
	pub show: K,
	/// The alias that came close, as given.
	pub alias: String,
	/// Why it was refused.
	pub reason: NearMissReason,
}

/// The answer to "which show is this release".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TitleMatch<K> {
	/// Exactly one show qualifies.
	Match(Candidate<K>),
	/// Several shows qualify equally. The caller has to ask.
	Ambiguous(Vec<Candidate<K>>),
	/// No show qualifies. The near misses say what was refused, and why.
	NoMatch(Vec<NearMiss<K>>),
}

impl<K> TitleMatch<K> {
	/// The show, when exactly one qualifies.
	#[must_use]
	pub const fn matched(&self) -> Option<&Candidate<K>> {
		match self {
			Self::Match(candidate) => Some(candidate),
			Self::Ambiguous(_) | Self::NoMatch(_) => None,
		}
	}
}

/// What a release says about itself, as far as matching needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Evidence {
	/// The years the release says its episodes aired in: a tracker's bracket block.
	pub years: Option<YearSpan>,
	/// A year the release carries to say which show it is: the year in a scene name. It is held
	/// against the show as a year in the title is, and it is no word on when a season aired.
	pub show_year: Option<u16>,
	/// The highest season the release names.
	pub last_season: Option<u32>,
}

impl Evidence {
	/// The evidence a parsed release carries.
	#[must_use]
	pub fn of(release: &ParsedRelease) -> Self {
		let years = release.years.as_ref().map(|years| years.value);
		let dated = release.family == Family::Tracker;
		Self {
			years: years.filter(|_| dated),
			show_year: years.filter(|_| !dated).map(|years| years.first),
			last_season: release
				.seasons
				.as_ref()
				.and_then(|seasons| seasons.value.numbers().last().copied()),
		}
	}
}

#[derive(Debug, Clone)]
struct Entry<K> {
	show: Show<K>,
	aliases: Vec<Alias>,
}

/// The titles of every show, in memory.
#[derive(Debug, Clone)]
pub struct AliasTable<K> {
	shows: BTreeMap<K, Entry<K>>,
}

impl<K> Default for AliasTable<K> {
	fn default() -> Self {
		Self {
			shows: BTreeMap::new(),
		}
	}
}

impl<K: Ord + Clone> AliasTable<K> {
	/// An empty table.
	#[must_use]
	pub fn new() -> Self {
		Self::default()
	}

	/// Adds a show, or replaces its library data. Aliases already recorded for it are kept.
	pub fn upsert_show(&mut self, show: Show<K>) {
		let canonical = Alias {
			title: show.title.clone(),
			normalized: normalize_title(&show.title),
			source: AliasSource::Canonical,
		};
		let kept: Vec<Alias> = self
			.shows
			.remove(&show.id)
			.map_or_default(|previous| previous.aliases)
			.into_iter()
			.filter(|alias| {
				alias.source != AliasSource::Canonical && alias.normalized != canonical.normalized
			})
			.collect();
		let mut aliases = vec![canonical];
		aliases.extend(kept);
		self.shows.insert(show.id.clone(), Entry { show, aliases });
	}

	/// Records another title for a show. Returns `false` when the show is unknown, the title
	/// normalises to nothing, or the show already has it.
	///
	/// A title the show learned and the library or the owner then gives becomes theirs: the
	/// entry takes the given source, and that counts as recorded.
	///
	/// A learned title is also refused when another show holds its words under a title the
	/// library or the owner gave, with or without a year: a grab is no ground to take them.
	pub fn add_alias(&mut self, show: &K, title: &str, source: AliasSource) -> bool {
		let normalized = normalize_title(title);
		if source == AliasSource::Learned && self.given_elsewhere(show, &normalized.key) {
			return false;
		}
		let Some(entry) = self.shows.get_mut(show) else {
			return false;
		};
		if normalized.is_empty() {
			return false;
		}
		if let Some(known) = entry
			.aliases
			.iter_mut()
			.find(|alias| alias.normalized == normalized)
		{
			let promoted = known.source == AliasSource::Learned && source != AliasSource::Learned;
			if promoted {
				title.clone_into(&mut known.title);
				known.source = source;
			}
			return promoted;
		}
		entry.aliases.push(Alias {
			title: title.to_owned(),
			normalized,
			source,
		});
		true
	}

	/// Records every title of an approved grab the show does not have yet, as learned aliases.
	/// Returns how many were new. A title another show owns is not learned: see
	/// [`AliasTable::add_alias`].
	pub fn learn(&mut self, show: &K, release: &ParsedRelease) -> usize {
		release
			.titles
			.iter()
			.filter(|title| self.add_alias(show, &title.raw, AliasSource::Learned))
			.count()
	}

	/// Whether a show other than `show` has these words under a title that was given rather
	/// than learned. The year is left out on purpose: "Example Show (2019)" learned for one show
	/// would outrank the "Example Show" another show owns.
	fn given_elsewhere(&self, show: &K, key: &str) -> bool {
		self.shows.iter().any(|(id, entry)| {
			id != show
				&& entry.aliases.iter().any(|alias| {
					alias.source != AliasSource::Learned && alias.normalized.key == key
				})
		})
	}

	/// The titles recorded for a show, the library's own first.
	#[must_use]
	pub fn aliases(&self, show: &K) -> &[Alias] {
		self.shows
			.get(show)
			.map_or(&[], |entry| entry.aliases.as_slice())
	}

	/// Which show a parsed release belongs to.
	#[must_use]
	pub fn match_release(&self, release: &ParsedRelease) -> TitleMatch<K> {
		let titles: Vec<&NormalizedTitle> = release
			.titles
			.iter()
			.map(|title| &title.normalized)
			.collect();
		self.match_normalized(&titles, Evidence::of(release))
	}

	/// Which show a bare title belongs to.
	#[must_use]
	pub fn match_title(&self, title: &str, evidence: Evidence) -> TitleMatch<K> {
		self.match_normalized(&[&normalize_title(title)], evidence)
	}

	fn match_normalized(&self, titles: &[&NormalizedTitle], evidence: Evidence) -> TitleMatch<K> {
		let mut candidates: Vec<Candidate<K>> = Vec::new();
		let mut near_misses: Vec<NearMiss<K>> = Vec::new();

		for entry in self.shows.values() {
			// One verdict per show: its best candidate, or else its first near miss.
			let mut best: Option<Candidate<K>> = None;
			let mut miss: Option<NearMiss<K>> = None;
			for alias in &entry.aliases {
				for (title_index, title) in titles.iter().enumerate() {
					// A title given to another show after this one was learned wins it back.
					if alias.source == AliasSource::Learned
						&& title.key == alias.normalized.key
						&& self.given_elsewhere(&entry.show.id, &title.key)
					{
						continue;
					}
					match judge(&entry.show, alias, title, evidence) {
						Verdict::Candidate(year, season) => {
							if best.as_ref().is_none_or(|current| year > current.year) {
								best = Some(Candidate {
									show: entry.show.id.clone(),
									alias: alias.title.clone(),
									source: alias.source,
									title_index,
									year,
									season,
								});
							}
						}
						Verdict::NearMiss(reason) => {
							miss.get_or_insert_with(|| NearMiss {
								show: entry.show.id.clone(),
								alias: alias.title.clone(),
								reason,
							});
						}
						Verdict::Unrelated => {}
					}
				}
			}
			match (best, miss) {
				(Some(candidate), _) => candidates.push(candidate),
				(None, Some(miss)) => near_misses.push(miss),
				(None, None) => {}
			}
		}

		// A stronger year check outranks a weaker one: that is how a remake, whose alias names
		// its year, is told from the original. Shows that tie on the best rank are ambiguous.
		let Some(best) = candidates.iter().map(|candidate| candidate.year).max() else {
			return TitleMatch::NoMatch(near_misses);
		};
		candidates.retain(|candidate| candidate.year == best);
		if candidates.len() > 1 {
			return TitleMatch::Ambiguous(candidates);
		}
		match candidates.pop() {
			Some(candidate) => TitleMatch::Match(candidate),
			None => TitleMatch::NoMatch(near_misses),
		}
	}
}

enum Verdict {
	Candidate(YearSanity, SeasonSanity),
	NearMiss(NearMissReason),
	Unrelated,
}

fn judge<K>(show: &Show<K>, alias: &Alias, title: &NormalizedTitle, evidence: Evidence) -> Verdict {
	if title.is_empty() || alias.normalized.is_empty() {
		return Verdict::Unrelated;
	}
	if title.key != alias.normalized.key {
		return if contains_words(title, &alias.normalized) {
			Verdict::NearMiss(NearMissReason::TitleContainsAlias)
		} else if contains_words(&alias.normalized, title) {
			Verdict::NearMiss(NearMissReason::AliasContainsTitle)
		} else {
			Verdict::Unrelated
		};
	}

	let Some((year, still_airing)) =
		year_sanity(show.years, alias.normalized.year, title.year, evidence)
	else {
		return Verdict::NearMiss(NearMissReason::YearMismatch);
	};
	let season = match (evidence.last_season, show.last_season) {
		(Some(release), Some(show)) if release > show => {
			// Only the years the episodes aired in can speak for a season the library does
			// not list yet, and only while the show is still running: a show that ended
			// never had the season, whatever year the release gives.
			if !still_airing {
				return Verdict::NearMiss(NearMissReason::SeasonOutOfRange);
			}
			SeasonSanity::Unknown
		}
		(Some(_), Some(_)) => SeasonSanity::Confirmed,
		_ => SeasonSanity::Unknown,
	};
	Verdict::Candidate(year, season)
}

/// Holds the release's years against the show. `None` is a mismatch. The flag says whether the
/// years the episodes aired in were found in the run of a show that has not ended.
///
/// Each year is held against what it describes, and one that fails refuses the show whatever
/// the others say. A year that names the show, in the title itself ("Example Show (2019)") or
/// in a scene name, has to equal the year in the alias, or fall in the show's run when the
/// alias has none. The years beside the title (a tracker's bracket block) are when those
/// episodes aired: they have to fall in the show's run, or contain the alias's year when the
/// run is not known.
fn year_sanity(
	show: Option<ShowYears>,
	alias_year: Option<u16>,
	title_year: Option<u16>,
	evidence: Evidence,
) -> Option<(YearSanity, bool)> {
	let in_title = match title_year {
		Some(year) => Some(naming(show, alias_year, year)?),
		None => None,
	};
	let in_name = match evidence.show_year {
		Some(year) => Some(naming(show, alias_year, year)?),
		None => None,
	};
	let dated = match evidence.years {
		Some(years) => Some(beside(show, alias_year, years)?),
		None => None,
	};
	let still_airing = evidence.years.is_some() && show.is_some_and(|run| run.last.is_none());
	let sanity = match in_title.max(in_name).max(dated) {
		Some(sanity) => sanity,
		None if alias_year.is_some() => YearSanity::Missing,
		None => YearSanity::Unknown,
	};
	Some((sanity, still_airing))
}

/// Holds a year that names the show against it. `None` is a mismatch. An alias that carries a
/// year settles it alone: being inside the show's run does not make another year the same show.
fn naming(show: Option<ShowYears>, alias_year: Option<u16>, year: u16) -> Option<YearSanity> {
	match (alias_year, show) {
		(Some(alias), _) => (year == alias).then_some(YearSanity::Named),
		(None, Some(run)) => run.contains(year).then_some(YearSanity::Aired),
		(None, None) => Some(YearSanity::Unknown),
	}
}

/// Holds years given beside the title against the show. `None` is a mismatch.
fn beside(show: Option<ShowYears>, alias_year: Option<u16>, years: YearSpan) -> Option<YearSanity> {
	let names_alias = alias_year.is_some_and(|alias| years.contains(alias));
	match show {
		Some(run) => {
			let aired = if years.first == years.last {
				run.contains(years.first)
			} else {
				run.overlaps(years)
			};
			aired.then_some(if names_alias {
				YearSanity::Named
			} else {
				YearSanity::Aired
			})
		}
		// The alias names another year, and nothing says the show aired in this one.
		None if alias_year.is_some() => names_alias.then_some(YearSanity::Named),
		None => Some(YearSanity::Unknown),
	}
}

/// Whether the words of `inner` appear in `outer`, in order and side by side, with more around.
fn contains_words(outer: &NormalizedTitle, inner: &NormalizedTitle) -> bool {
	let outer: Vec<&str> = outer.words().collect();
	let inner: Vec<&str> = inner.words().collect();
	!inner.is_empty()
		&& inner.len() < outer.len()
		&& outer
			.windows(inner.len())
			.any(|window| window == inner.as_slice())
}

#[cfg(test)]
mod tests {
	use super::*;

	fn show(id: u32, title: &str, first: u16, last: Option<u16>, seasons: u32) -> Show<u32> {
		Show {
			id,
			title: title.to_owned(),
			years: Some(ShowYears { first, last }),
			last_season: Some(seasons),
		}
	}

	fn evidence(years: Option<YearSpan>, last_season: Option<u32>) -> Evidence {
		Evidence {
			years,
			show_year: None,
			last_season,
		}
	}

	#[test]
	fn the_canonical_title_matches_whole() {
		let mut table = AliasTable::new();
		table.upsert_show(show(1, "The Example Show", 2001, Some(2004), 4));
		let found = table.match_title("example show", evidence(None, Some(2)));

		assert_eq!(
			found,
			TitleMatch::Match(Candidate {
				show: 1,
				alias: "The Example Show".to_owned(),
				source: AliasSource::Canonical,
				title_index: 0,
				year: YearSanity::Unknown,
				season: SeasonSanity::Confirmed,
			})
		);
	}

	#[test]
	fn a_year_that_rules_the_show_out_is_a_near_miss() {
		let mut table = AliasTable::new();
		table.upsert_show(show(1, "Example Show", 2001, Some(2004), 4));
		let found = table.match_title("Example Show", evidence(Some(YearSpan::single(2019)), None));

		assert_eq!(
			found,
			TitleMatch::NoMatch(vec![NearMiss {
				show: 1,
				alias: "Example Show".to_owned(),
				reason: NearMissReason::YearMismatch,
			}])
		);
	}

	#[test]
	fn a_season_the_show_lacks_needs_a_running_show_and_a_year_to_vouch_for_it() {
		let out_of_range = |found: TitleMatch<u32>| {
			matches!(
				found,
				TitleMatch::NoMatch(misses)
					if misses.iter().map(|miss| miss.reason).eq([NearMissReason::SeasonOutOfRange])
			)
		};
		let years = Some(YearSpan::new(2003, 2004));
		let mut running = AliasTable::new();
		running.upsert_show(show(1, "Example Show", 2001, None, 4));
		let mut ended = AliasTable::new();
		ended.upsert_show(show(1, "Example Show", 2001, Some(2004), 4));
		let unvouched = running.match_title("Example Show", evidence(None, Some(9)));
		let vouched = running.match_title("Example Show", evidence(years, Some(9)));
		let over = ended.match_title("Example Show", evidence(years, Some(9)));

		assert!(out_of_range(unvouched));
		assert!(out_of_range(over));
		assert_eq!(
			vouched.matched().map(|candidate| candidate.season),
			Some(SeasonSanity::Unknown)
		);
	}

	#[test]
	fn a_remake_is_told_from_the_original_by_its_year() {
		let mut table = AliasTable::new();
		table.upsert_show(show(1, "Example Show", 2001, None, 4));
		table.upsert_show(show(2, "Example Show (2019)", 2019, None, 2));
		let remake = table.match_title("Example Show 2019", evidence(None, Some(1)));
		let unclear = table.match_title("Example Show", evidence(None, Some(1)));

		assert_eq!(remake.matched().map(|candidate| candidate.show), Some(2));
		assert_eq!(unclear.matched().map(|candidate| candidate.show), Some(1));
	}

	#[test]
	fn two_shows_with_one_title_are_ambiguous() {
		let mut table = AliasTable::new();
		table.upsert_show(show(1, "Example Show", 2001, None, 4));
		table.upsert_show(show(2, "Sample Programme", 2010, None, 2));
		table.add_alias(&2, "Example Show", AliasSource::Owner);
		let found = table.match_title("Example Show", evidence(None, Some(1)));

		assert!(matches!(
			found,
			TitleMatch::Ambiguous(candidates)
				if candidates.iter().map(|candidate| candidate.show).eq([1, 2])
		));
	}

	#[test]
	fn aliases_are_kept_once_and_survive_an_update() {
		let mut table = AliasTable::new();
		table.upsert_show(show(1, "Example Show", 2001, None, 4));
		let added = table.add_alias(&1, "Sample Programme", AliasSource::App);
		let repeated = table.add_alias(&1, "sample  programme!", AliasSource::Owner);
		let unknown_show = table.add_alias(&7, "Sample Programme", AliasSource::Owner);
		let empty = table.add_alias(&1, "…", AliasSource::Owner);
		table.upsert_show(show(1, "Example Show Renamed", 2001, None, 5));
		let sources: Vec<AliasSource> =
			table.aliases(&1).iter().map(|alias| alias.source).collect();

		assert!(added);
		assert!(!repeated);
		assert!(!unknown_show);
		assert!(!empty);
		assert_eq!(sources, [AliasSource::Canonical, AliasSource::App]);
	}
}
