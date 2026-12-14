//! The import mapper: which file of a finished download is which episode (FR-6).
//!
//! The arr imports a download only when it can read every file name and every file is wanted.
//! When it cannot, this module works out a plan from what is known: the download's files, the
//! arr's manual-import candidates, the series' episodes and the release that was grabbed. It is
//! pure logic, with no I/O.
//!
//! - [`ImportInput`] gathers what the mapper reads.
//! - [`plan`] sorts out samples, extras, disc structures and archives, then places each video
//!   file with the [`Tier`]s in order, and returns an [`ImportPlan`]: the rows to import, what is
//!   left out and why, and a [`Verdict`].
//!
//! Two rules hold for every plan. No two rows of an automatic plan map to one episode, and no
//! row maps onto an episode whose file is as good or better, unless that file did not pass
//! the file check (`F-L10`).
//!
//! ```
//! use octarr_healer::import::{
//!     DownloadFile, ExistingFile, GrabbedRelease, ImportInput, QualityProfile, TargetEpisode,
//!     Tier, Verdict, plan,
//! };
//! use octarr_healer::titles::{EpisodeId, SeasonLayout};
//!
//! let file = |path: &str| DownloadFile {
//!     path: path.to_owned(),
//!     size: 900_000_000,
//!     complete: true,
//!     hint: None,
//!     media: None,
//! };
//! let episode = |id, number, title: &str| TargetEpisode {
//!     id,
//!     number: EpisodeId::new(1, number),
//!     title: title.to_owned(),
//!     runtime_minutes: Some(22),
//!     existing: ExistingFile::None,
//! };
//! let input = ImportInput {
//!     files: vec![file("Pack/1QRS01-Lantern Night.mkv"), file("Pack/1QRS02-Copper Tide.mkv")],
//!     candidates: Vec::new(),
//!     // The production codes count in another order than the library.
//!     episodes: vec![episode(11, 1, "Copper Tide"), episode(12, 2, "Lantern Night")],
//!     requested_episodes: None,
//!     release: GrabbedRelease {
//!         title: "Example.Show.S01.1080p.WEB-DL.x264-GROUP".to_owned(),
//!         layout: SeasonLayout::from_counts(&[2]),
//!         series_titles: vec!["Example Show".to_owned()],
//!         finished: true,
//!     },
//!     profile: QualityProfile::default(),
//! };
//!
//! let plan = plan(&input);
//!
//! assert_eq!(plan.verdict, Verdict::Automatic);
//! assert_eq!(plan.rows[0].episode_ids, [12]);
//! assert_eq!(plan.rows[0].tier, Tier::EpisodeTitle);
//! ```

mod files;
mod model;
mod plan;
mod quality;
mod text;
mod tiers;

#[cfg(test)]
mod tests;

pub use files::SAMPLE_SHARE_PERCENT;
pub use model::{
	ArrCandidate, ContentHint, DownloadFile, EpisodeKey, ExistingFile, GrabbedRelease, ImportInput,
	MediaFacts, Quality, QualityProfile, Rejection, TargetEpisode,
};
pub use plan::{
	ActionClass, ApprovalReason, Cause, EscalateReason, Excluded, Exclusion, ImportPlan,
	OutOfScope, Redundant, Row, SampleSign, TRUNCATED_BELOW_PERCENT, Truncated, TruncationSign,
	Unmapped, UnmappedReason, Verdict, plan,
};
pub use quality::{Provenance, Satisfied};
pub use text::FUZZY_MIN_PERMILLE;
pub use tiers::{ArrMatch, Confidence, MatchReason, NameSource, RUNTIME_TOLERANCE_PERCENT, Tier};
