//! [`guard`] compares [`Claims`] with a target [`SeriesIdentity`] and with every other series
//! whose normalized title is the same. It returns [`Verdict::Hold`] when an external id
//! disagrees, or when there is a same-title sibling and any [`Clue`] fires; otherwise
//! [`Verdict::Clear`]. [`propose_type`] suggests a [`SeriesType`] from release numbering.

use std::collections::BTreeSet;

use crate::diagnose::ActionClass;
use crate::titles::{Numbering, ParsedRelease, ShowYears, YearSpan, normalize_title};

/// A series, as the guard compares them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SeriesIdentity {
	/// The app's id.
	pub id: u64,
	/// Its title.
	pub title: String,
	/// The years it aired in.
	pub years: Option<ShowYears>,
	/// Its TVDB id.
	pub tvdb_id: Option<u32>,
	/// Its TMDB id.
	pub tmdb_id: Option<u32>,
	/// Its IMDb id.
	pub imdb_id: Option<String>,
	/// How many seasons it has, specials aside.
	pub seasons: Option<u32>,
	/// The runtime of one episode, in minutes.
	pub runtime_minutes: Option<u32>,
}

/// What the release and its files say about which series they are.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Claims {
	/// The release title, parsed.
	pub release: Option<ParsedRelease>,
	/// The TVDB id the indexer or the grab gave.
	pub tvdb_id: Option<u32>,
	/// The TMDB id the indexer or the grab gave.
	pub tmdb_id: Option<u32>,
	/// The IMDb id the indexer or the grab gave.
	pub imdb_id: Option<String>,
	/// The runtime of the files, in minutes.
	pub runtime_minutes: Option<u32>,
	/// When the files were made, and how far that date can be trusted.
	pub file_date: Option<FileDate>,
	/// The year the target episode aired.
	pub aired_year: Option<u16>,
}

/// Where a file's date comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DateSource {
	/// Written into the file by whoever encoded it: a container's creation date. It says when
	/// the episode was made available, so it can rule an episode out.
	Embedded,
	/// The file system's time: when the copy was ripped, downloaded or moved. It says nothing
	/// about which show the file is.
	FileSystem,
}

/// The year a file was made, by a source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FileDate {
	/// The year.
	pub year: u16,
	/// Where it comes from.
	pub source: DateSource,
}

/// One sign that the release is another series than the target.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Clue {
	/// An external id of the release differs from the target's.
	IdDiffers(IdKind),
	/// An external id of the release is a same-title sibling's.
	IdIsSibling {
		/// Which id.
		kind: IdKind,
		/// The sibling.
		sibling: u64,
	},
	/// No year of the release's range falls inside the target's run.
	YearOutsideRun {
		/// The first year of the release's range.
		first: u16,
		/// The last year of the release's range.
		last: u16,
	},
	/// The release's years fall inside a same-title sibling's run and outside the target's.
	YearInSiblingRun {
		/// The first year of the release's range.
		first: u16,
		/// The last year of the release's range.
		last: u16,
		/// The sibling.
		sibling: u64,
	},
	/// The release names a season the target does not have.
	SeasonBeyondTarget(u32),
	/// The files run far longer or shorter than the target's episodes.
	RuntimeDiffers {
		/// The files' runtime, in minutes.
		files: u32,
		/// The target's, in minutes.
		target: u32,
	},
	/// An embedded date says the files were made in a year before the episode aired.
	FileYearOff {
		/// The files' year.
		files: u16,
		/// The air year.
		aired: u16,
	},
}

/// An external id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IdKind {
	/// TVDB.
	Tvdb,
	/// TMDB.
	Tmdb,
	/// `IMDb`.
	Imdb,
}

/// What the owner is offered for a held import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HoldOption {
	/// Create the sibling series in the app and import into it.
	AddOtherSeries,
	/// Blocklist the release.
	Blocklist,
	/// Add a release-profile exclusion for the other show's releases.
	Exclusion,
	/// Import into the target as planned: the guard was wrong.
	ImportAnyway,
}

/// What the guard says of an import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
	/// Nothing points away from the target.
	Clear,
	/// The import is held for the owner (`A3`).
	Hold(Collision),
}

/// An import held because the release may be another series.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Collision {
	/// The series the import was going into.
	pub target: u64,
	/// Every other series with the same title.
	pub siblings: Vec<u64>,
	/// Every sign against the target.
	pub clues: BTreeSet<Clue>,
	/// What the owner is offered.
	pub options: Vec<HoldOption>,
	/// Always `A3`.
	pub class: ActionClass,
}

/// How far a runtime may be from the series' before it counts, in percent.
const RUNTIME_TOLERANCE_PERCENT: u32 = 35;

/// Holds an import into `target` against what the release claims and the other series known:
/// the library's, and any a metadata lookup found. Siblings come back ordered by id.
#[must_use]
pub fn guard(target: &SeriesIdentity, others: &[SeriesIdentity], claims: &Claims) -> Verdict {
	let key = normalize_title(&target.title).key;
	let mut siblings: Vec<&SeriesIdentity> = others
		.iter()
		.filter(|other| other.id != target.id && !key.is_empty())
		.filter(|other| normalize_title(&other.title).key == key)
		.collect();
	siblings.sort_by_key(|sibling| sibling.id);
	siblings.dedup_by_key(|sibling| sibling.id);
	let mut clues = BTreeSet::new();
	let mut strong = false;
	for (kind, claimed, own) in ids(claims, target) {
		let Some(claimed) = claimed else { continue };
		if let Some(sibling) = siblings
			.iter()
			.find(|sibling| id_of(sibling, kind).as_deref() == Some(claimed.as_str()))
		{
			clues.insert(Clue::IdIsSibling {
				kind,
				sibling: sibling.id,
			});
			strong = true;
		} else if own.is_some_and(|own| own != claimed) {
			clues.insert(Clue::IdDiffers(kind));
			strong = true;
		}
	}
	let release_years = claims
		.release
		.as_ref()
		.and_then(|release| release.years.as_ref().map(|years| years.value));
	if let (Some(years), Some(run)) = (release_years, target.years)
		&& !overlaps(run, years)
	{
		clues.insert(Clue::YearOutsideRun {
			first: years.first,
			last: years.last,
		});
	}
	if let Some(years) = release_years {
		for sibling in &siblings {
			if sibling.years.is_some_and(|run| overlaps(run, years))
				&& !target.years.is_some_and(|run| overlaps(run, years))
			{
				clues.insert(Clue::YearInSiblingRun {
					first: years.first,
					last: years.last,
					sibling: sibling.id,
				});
			}
		}
	}
	let last_season = claims.release.as_ref().and_then(|release| {
		release
			.seasons
			.as_ref()
			.and_then(|seasons| seasons.value.numbers().last().copied())
	});
	if let (Some(season), Some(seasons)) = (last_season, target.seasons)
		&& season > seasons
	{
		clues.insert(Clue::SeasonBeyondTarget(season));
	}
	if let (Some(files), Some(own)) = (claims.runtime_minutes, target.runtime_minutes)
		&& files.abs_diff(own).saturating_mul(100) > own.saturating_mul(RUNTIME_TOLERANCE_PERCENT)
	{
		clues.insert(Clue::RuntimeDiffers { files, target: own });
	}
	// Only an embedded date counts, and only one before the air date: a later year is what any
	// rip made after airing shows
	if let (Some(date), Some(aired)) = (claims.file_date, claims.aired_year)
		&& date.source == DateSource::Embedded
		&& date.year < aired
	{
		clues.insert(Clue::FileYearOff {
			files: date.year,
			aired,
		});
	}
	let hold = strong || (!siblings.is_empty() && !clues.is_empty());
	if !hold {
		return Verdict::Clear;
	}
	let mut options = Vec::new();
	if !siblings.is_empty() || strong {
		options.push(HoldOption::AddOtherSeries);
	}
	options.extend([
		HoldOption::Blocklist,
		HoldOption::Exclusion,
		HoldOption::ImportAnyway,
	]);
	Verdict::Hold(Collision {
		target: target.id,
		siblings: siblings.iter().map(|sibling| sibling.id).collect(),
		clues,
		options,
		class: ActionClass::A3,
	})
}

type IdTriple = (IdKind, Option<String>, Option<String>);

fn ids(claims: &Claims, target: &SeriesIdentity) -> [IdTriple; 3] {
	[
		(
			IdKind::Tvdb,
			claims.tvdb_id.map(|id| id.to_string()),
			target.tvdb_id.map(|id| id.to_string()),
		),
		(
			IdKind::Tmdb,
			claims.tmdb_id.map(|id| id.to_string()),
			target.tmdb_id.map(|id| id.to_string()),
		),
		(IdKind::Imdb, claims.imdb_id.clone(), target.imdb_id.clone()),
	]
}

fn id_of(series: &SeriesIdentity, kind: IdKind) -> Option<String> {
	match kind {
		IdKind::Tvdb => series.tvdb_id.map(|id| id.to_string()),
		IdKind::Tmdb => series.tmdb_id.map(|id| id.to_string()),
		IdKind::Imdb => series.imdb_id.clone(),
	}
}

/// Whether any year of `years` falls inside the run.
fn overlaps(run: ShowYears, years: YearSpan) -> bool {
	run.first <= years.last && run.last.is_none_or(|last| years.first <= last)
}

/// How a series numbers its episodes in the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SeriesType {
	/// Seasons and episodes.
	Standard,
	/// Air dates.
	Daily,
	/// A count through the whole show.
	Anime,
}

impl SeriesType {
	/// The type releases numbered this way belong to, if any.
	const fn of(numbering: Numbering) -> Option<Self> {
		match numbering {
			Numbering::Seasonal => Some(Self::Standard),
			Numbering::Daily => Some(Self::Daily),
			Numbering::Absolute => Some(Self::Anime),
			Numbering::None | Numbering::CrossSeason => None,
		}
	}
}

/// A proposal to change a series' type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TypeProposal {
	/// The type the releases point to.
	pub to: SeriesType,
	/// How many of the releases are numbered that way.
	pub releases: usize,
	/// Always `A3`.
	pub class: ActionClass,
}

/// The fewest releases of one form before the guard proposes a type change.
pub const TYPE_EVIDENCE_MIN: usize = 3;

/// Proposes a type change for a series whose searches the app found nothing in.
///
/// `releases` are the titles that matched the series by octarr's alias table; `app_found` is
/// how many releases the app itself placed for it. A proposal is made only when the app placed
/// none, at least [`TYPE_EVIDENCE_MIN`] of the releases share one form, that form is most of
/// them, and it is not the series' type.
#[must_use]
pub fn propose_type(
	current: SeriesType,
	releases: &[ParsedRelease],
	app_found: usize,
) -> Option<TypeProposal> {
	if app_found > 0 {
		return None;
	}
	let forms: Vec<SeriesType> = releases
		.iter()
		.filter_map(|release| SeriesType::of(release.numbering))
		.collect();
	let count = |kind: SeriesType| forms.iter().filter(|form| **form == kind).count();
	let (to, releases) = [SeriesType::Standard, SeriesType::Daily, SeriesType::Anime]
		.into_iter()
		.map(|kind| (kind, count(kind)))
		.max_by_key(|(_, count)| *count)?;
	(to != current && releases >= TYPE_EVIDENCE_MIN && releases * 2 > forms.len()).then_some(
		TypeProposal {
			to,
			releases,
			class: ActionClass::A3,
		},
	)
}
