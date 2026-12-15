//! Outcome checks: what happens to a title after the import, as pure logic.
//!
//! "Imported" is not the end of the road. The file has to show up in the media server under the
//! right title, keep its artwork and subtitles through an upgrade, be heard in the language it was made in,
//! and the request that asked for it has to say so. The download client, meanwhile, should not
//! hold space for transfers the library no longer needs. Like the rest of healer's pure modules,
//! this one reads no clock, disk or network: the caller hands it what it observed and the time.
//!
//! - Media server: [`check_library`] finds files missing on disk, absent from the media server
//!   or matched to the wrong title, and turns a server outage into one [`Outage`] instead of a
//!   finding per file. [`verify_presence`] reads back a path refresh. [`upgrade_follow_up`]
//!   plans the item-scoped follow-up after an upgrade, [`upgrade_loss`] and
//!   [`follow_up_outcome`] check it, and [`exposed_folders`] lists folders still holding local
//!   artwork.
//! - Subtitles and the post-import file audit: [`subtitle_coverage`], [`check_file`], and the
//!   [`import_hook_event`] posted to the import hooks, checked on disk by
//!   [`verify_hook_path_under_root`] before it is sent.
//! - Requests: a [`Timeline`] per request, and [`assess_request`] for what is stuck about it.
//! - Merges: [`explain_gaps`], [`prepare_migration`] and [`simulate_migration`].
//! - Space: [`reclaimable_space`] for orphans, superseded transfers and copies, [`slow_swarm`]
//!   for a swap on a thin swarm, and [`transfer_verdicts`] for the Downloads page.
//!
//! ```
//! use std::time::Duration;
//!
//! use octarr_healer::outcomes::{
//!     EpisodeNumber, LibraryEntry, LibraryIndex, SpacePolicy, StorageSentinel, Superseder,
//!     TransferFacts, TransferFile, TransferHash, TransferRecord, TransferVerdict,
//!     reclaimable_space, transfer_verdicts,
//! };
//! use octarr_healer::state::Timestamp;
//!
//! # fn example() -> Option<()> {
//! let finished = Timestamp::from_unix_seconds(1_900_000_000);
//! let transfer = |hash: TransferHash, name: &str, episodes: &[u32], links: u32| TransferRecord {
//!     hash,
//!     name: name.to_owned(),
//!     category: "tv".to_owned(),
//!     completed_at: Some(finished),
//!     seeding_for: Duration::from_hours(240),
//!     ratio_permille: 1_200,
//!     queue_referenced: false,
//!     series: Some(3),
//!     files: episodes
//!         .iter()
//!         .map(|episode| TransferFile {
//!             path: format!("/downloads/{name}/E{episode}.mkv"),
//!             size: 1_000,
//!             link_count: links,
//!             file_id: None,
//!             episodes: vec![EpisodeNumber::new(1, *episode)],
//!         })
//!         .collect(),
//! };
//! // A single episode, and the season pack the library's files were later imported from.
//! let single = transfer(TransferHash::parse(&"a".repeat(40))?, "Lantern.Bay.S01E02", &[2], 1);
//! let pack = transfer(TransferHash::parse(&"b".repeat(40))?, "Lantern.Bay.S01", &[1, 2, 3], 2);
//! let library: Vec<LibraryEntry> = (1..=3)
//!     .map(|episode| LibraryEntry {
//!         path: format!("/library/Lantern Bay/S01E{episode}.mkv"),
//!         size: 1_000,
//!         link_count: 2,
//!         file_id: None,
//!         source: Some(pack.hash.clone()),
//!         series: Some(3),
//!         episodes: vec![EpisodeNumber::new(1, episode)],
//!     })
//!     .collect();
//!
//! let report = reclaimable_space(
//!     &[single.clone(), pack],
//!     &LibraryIndex::new(&library),
//!     &SpacePolicy::default(),
//!     StorageSentinel::Present,
//!     finished.saturating_add(Duration::from_hours(8 * 24)),
//! );
//! let candidate = report.candidates.first()?;
//! assert_eq!(candidate.explain(), "Replaced by pack Lantern.Bay.S01.");
//! assert_eq!(report.reclaimable_bytes(), 1_000);
//!
//! // On the Downloads page it carries the verdict and links to the decision.
//! let facts = TransferFacts {
//!     hash: single.hash,
//!     items: Vec::new(),
//!     strikes: None,
//!     fake: false,
//!     import_blocked: false,
//!     importing: false,
//!     incident: None,
//!     decision: Some(12),
//! };
//! let rows = transfer_verdicts(&[facts], &report, &[]);
//! assert!(matches!(
//!     &rows[0].verdict,
//!     TransferVerdict::Superseded(Superseder::Pack { name, .. }) if name == "Lantern.Bay.S01"
//! ));
//! # Some(())
//! # }
//! # assert!(example().is_some());
//! ```

mod jellyfin;
mod merge;
mod model;
mod space;
mod subtitles;
mod swarm;
mod timeline;
mod verdict;

#[cfg(test)]
mod proptests;

pub use jellyfin::{
	CompletedImport, DiskCondition, DiskStat, EmbeddedTitles, EpisodeSpan, ExposedFolder,
	FolderListing, FollowUpOutcome, FollowUpStep, ItemMetadata, LibraryFile, LibraryFinding,
	LibrarySnapshot, MediaItem, Outage, OutageReason, PresenceCondition, PresencePolicy,
	PresenceReport, RefreshMode, RefreshOptions, RefreshPlan, RefreshPrecondition, RefreshTarget,
	ReplacedFile, UpgradeFollowUp, UpgradeLoss, Verification, check_library, exposed_folders,
	follow_up_outcome, upgrade_follow_up, upgrade_loss, verify_presence,
};
pub use merge::{
	Blocker, EpisodeMatch, EpisodeRecord, FileRecord, ImportMode, MergeExplanation, MergePolicy,
	MigrationError, MigrationOutcome, MigrationPlan, MigrationStep, Precondition, SeriesRecord,
	explain_gaps, prepare_migration, simulate_migration,
};
pub use model::{EpisodeNumber, PathMap, Provider, ProviderIds, TransferHash};
pub use space::{
	CopiedImport, CopyPair, FileId, Hold, LibraryEntry, LibraryIndex, ReclaimCandidate,
	ReclaimReason, ReclaimReport, SpacePolicy, StorageSentinel, Superseder, TransferFile,
	TransferRecord, reclaimable_space,
};
pub use subtitles::{
	AudioTrack, Coverage, Extraction, FileCheck, FileFlag, HookError, HookItem, HookKind,
	HookPathError, ImportHookEvent, ImportedFile, LanguageWork, MAX_HOOK_PATH_BYTES,
	SubtitleAction, SubtitleManager, SubtitlePolicy, SubtitleRequirement, SubtitleTrack,
	SubtitleVerdict, check_file, extractable, import_hook_event, subtitle_coverage,
	verify_hook_path_under_root,
};
pub use swarm::{ActiveDownload, Alternative, SwapProposal, SwarmPolicy, slow_swarm};
pub use timeline::{
	ArrRecord, Ending, EventKind, ItemProgress, MediaStatus, MediaVisibility, RequestAssessment,
	RequestEvent, RequestFinding, RequestPolicy, RequestScope, RequestSnapshot, RequestStatus,
	Stage, Timeline, assess_request,
};
pub use verdict::{
	Reference, Strikes, TransferFacts, TransferSummary, TransferVerdict, transfer_verdicts,
};
