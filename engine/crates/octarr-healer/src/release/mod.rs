//! Release intelligence: what to do when no release the profile accepts exists, as pure logic.
//!
//! Nothing here reads a clock, a database or the network. The caller passes the releases a
//! search offered, the library's files, the series and the time, and gets the same answer for
//! the same input.
//!
//! - [`standing`] sorts what a search found for an item; a [`DeadEnd`] is every release with
//!   enough seeders turned down by the profile's own rules alone. [`advise`] groups dead ends by
//!   the rules that block them, and [`lint`] finds profiles that cannot heal themselves.
//! - [`screen`] tags offers with [`Toxic`] reasons (upscale, resolution mismatch, title noise,
//!   dub signals, peer comparisons, seeders below [`MIN_SEEDERS`]). Tagged offers are never
//!   used by the stopgap or pack code.
//! - [`StopgapPolicy::decide`] waits out the waiting period, then picks the stopgap that breaks
//!   the fewest rules outside the allow-list, with the preview of what it would replace; a
//!   [`LedgerEntry`] records the rules it broke until a verified upgrade retires it.
//! - [`preview`] sorts the episodes an offer holds into fills, replacements and keeps under
//!   [`UpgradeRules`], and [`check_mapping`] compares requested episode ids with mapped ones.
//! - [`plan_pack`] grabs a pack the app turns down for the missing episodes alone, and hands the
//!   import mapper exactly those.
//! - [`check`] holds a forced grab's imported files to the original audio before its incident
//!   closes.
//! - [`guard`] holds an import that may belong to a same-title series, and [`propose_type`]
//!   points out a series of the wrong type.
//! - [`Capabilities`] says when the Sonarr 5 path applies: typed rejection reasons, and native
//!   import of multi-season packs.
//!
//! ```
//! use std::collections::BTreeSet;
//!
//! use octarr_healer::diagnose::ActionClass;
//! use octarr_healer::release::{
//!     Decision, HygienePolicy, MIN_SEEDERS, Offer, Rejection, Rule, Situation, Standing,
//!     StopgapPolicy, UpgradeRules, screen, standing,
//! };
//! use octarr_healer::state::Timestamp;
//! use octarr_healer::titles::{AliasTable, Language, Show};
//!
//! let mut aliases = AliasTable::new();
//! aliases.upsert_show(Show { id: 1, title: "Example Show".to_owned(), years: None, last_season: None });
//!
//! // Only a broadcast copy and an x265 encode exist, and the profile wants neither.
//! let gib = 1 << 30;
//! let offers = [
//!     Offer::new("a", "Example.Show.S03E01.1080p.HDTV.x264-GROUP", 2 * gib)
//!         .seeded(20)
//!         .speaking([Language::English])
//!         .rejected([Rejection::QualityNotWanted]),
//!     Offer::new("b", "Example.Show.S03E01.1080p.WEB-DL.x265-GROUP", 2 * gib)
//!         .seeded(40)
//!         .speaking([Language::English])
//!         .rejected([Rejection::ScoreBelowMinimum]),
//! ];
//! let Standing::DeadEnd(dead_end) = standing(&offers, MIN_SEEDERS) else { panic!("a dead end") };
//! assert_eq!(dead_end.releases, 2);
//!
//! // Fifteen days and two searches three days apart later, the broadcast copy is grabbed
//! // as A2: HDTV is in `StopgapPolicy::allow`, x265 is not, and its preview replaces nothing.
//! let day = 24 * 60 * 60;
//! let at = |days_ago: i64| Timestamp::from_unix_seconds(1_800_000_000 - days_ago * day);
//! let situation = Situation {
//!     now: at(0),
//!     dead_end_since: at(15),
//!     released_at: None,
//!     rejected_searches: vec![at(4), at(1)],
//!     fill_now: false,
//!     runtime_minutes: Some(45),
//!     episodes: BTreeSet::from([301]),
//!     library: Vec::new(),
//!     upgrade_rules: UpgradeRules::default(),
//!     recycle_bin: true,
//!     accepted_languages: vec![Language::English],
//!     import_scoped: false,
//! };
//! let screened = screen(&offers, &1, &aliases, &HygienePolicy::default());
//! let Decision::Grab(stopgap) = StopgapPolicy::default().decide(&situation, &screened) else {
//!     panic!("a stopgap")
//! };
//! assert_eq!(stopgap.guid, "a");
//! assert_eq!(stopgap.broken, BTreeSet::from([Rule::Hdtv]));
//! assert_eq!(stopgap.class, ActionClass::A2);
//! ```

mod capability;
mod deadend;
mod filecheck;
mod hygiene;
mod identity;
mod model;
mod pack;
mod replace;
mod stopgap;

#[cfg(test)]
mod tests;

pub use capability::{Capabilities, TypedReason, UnknownReason, typed_rejection};
pub use deadend::{Advice, DeadEnd, Lint, ProfileShape, Standing, advise, lint, standing};
pub use filecheck::{
	ArrMediaInfo, AudioFact, Expectation, FileCheck, FileFacts, FileVerdict, Playbook, Problem,
	Reopening, SHORT_BELOW_PERCENT, check, language_code, title_language_code,
};
pub use hygiene::{HygienePolicy, OriginalAudio, Screened, Toxic, screen};
pub use identity::{
	Claims, Clue, Collision, DateSource, FileDate, HoldOption, IdKind, SeriesIdentity, SeriesType,
	TYPE_EVIDENCE_MIN, TypeProposal, Verdict, guard, propose_type,
};
pub use model::{
	FormatScore, GIB, MIB, MIN_SEEDERS, MapperEvidence, Offer, Penalty, Rejection, Rule, Seeders,
};
pub use pack::{
	Confidence, ForcedGrabRequest, Handoff, PackApproval, PackContext, PackGrab, PackKind,
	PackPolicy, Refusal, Route, plan_pack,
};
pub use replace::{
	Incoming, LibraryFile, MappingCheck, MappingVerdict, Preview, Replaced, UpgradeRules,
	check_mapping, preview,
};
pub use stopgap::{
	Approval, Decision, InstalledUpgrade, LedgerEntry, STOPGAP_RECHECK_EVERY, STOPGAP_REPORT_AFTER,
	Situation, Stopgap, StopgapPolicy, overdue, recheck_due,
};
