//! Release intelligence: reading release names without help from the library apps.
//!
//! The library apps parse scene-style names well, but they cannot place tracker-style names and
//! multi-season packs. This module is the pure logic for that, with no I/O:
//!
//! - [`parse`] reads a release title, a file name or a folder name into a [`ParsedRelease`]. It
//!   never fails; every field keeps the [`Span`] of the input it came from.
//! - [`AliasTable`] decides which show a parsed release belongs to, by whole-title equality after
//!   [`normalize_title`], and reports near misses instead of guessing (`F-S12`).
//! - [`map_range`] places a tracker's continuous episode count on seasons by count arithmetic and
//!   checks it against the years.
//! - [`coverage`] answers the search planner: which missing episodes a release carries.
//!
//! ```
//! use octarr_healer::titles::{PackShape, Seasons, parse};
//!
//! let release = parse("Example.Show.S02.1080p.WEB-DL.x264-GROUP");
//!
//! assert_eq!(release.titles[0].normalized.key, "example show");
//! assert_eq!(release.seasons.map(|seasons| seasons.value), Some(Seasons::List(vec![2])));
//! assert_eq!(release.shape, PackShape::SeasonPack);
//! ```

mod alias;
mod coverage;
mod lex;
mod model;
mod normalize;
mod parse;
mod range;
mod scene;
mod span;
mod tag;
mod tracker;
mod vocab;

#[cfg(test)]
mod tests;

pub use alias::{
	Alias, AliasSource, AliasTable, Candidate, Evidence, NearMiss, NearMissReason, SeasonSanity,
	Show, ShowYears, TitleMatch, YearSanity,
};
pub use coverage::{Basis, Carried, Coverage, CoverageFit, Unresolved, carried, coverage};
pub use model::{
	AirDate, AudioCodec, AudioKind, AudioTrack, Channels, DubSignal, Episodes, Family, Language,
	Marker, Numbering, PackShape, ParsedRelease, ParsedTitle, Resolution, Revision, Seasons,
	Source, SubtitleTrack, UpscaleSignal, VideoCodec, YearSpan,
};
pub use normalize::{NormalizedTitle, normalize_title, same_title};
pub use parse::parse;
pub use range::{
	EpisodeId, RangeFit, RangeMapping, RangeProblem, RangeRequest, SeasonInfo, SeasonLayout,
	SeasonSlice, YearCheck, map_range,
};
pub use span::{Span, Spanned};
