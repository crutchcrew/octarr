//! The message dictionary: which words of Sonarr and Radarr mean which family.
//!
//! The dictionary is a list of [`Entry`] values. An entry belongs to one family, applies to the
//! messages of one [`Scope`], and says which causes it points at and under which condition. It
//! is recognised either by a typed reason the app sends, or by a [`Text`]: a template of the
//! app's own wording, valid for the versions named beside it (see [`template`](super::template)
//! for how a template reads a message).
//!
//! Log lines that join several messages in a list are read through an [`Enclosure`]: the line
//! is recognised by the words it opens with and the header of its list, and each part of the
//! list is read against the entries for the messages it holds.
//!
//! # Where the wording comes from
//!
//! Every template was read from the app's public source, at these versions:
//!
//! | Set | Read from | Taken to hold for |
//! |---|---|---|
//! | Sonarr 4 | 4.0.20.3012 | every 4.x |
//! | Sonarr 5 | 5.0.0.3119 | every 5.x |
//! | Radarr 7 | 7.0.3.10912 | every 7.x |
//!
//! Radarr's development branch after 7.1.1 words every message as 7.0.3 does. No other version
//! has been read: a message from one is matched against the nearest set, and the result says
//! so with [`Fit::Fallback`].
//!
//! Two templates could not be checked against a source and are marked where they stand: the
//! bare `Not an upgrade` on a release, which no version read here produces, and the stalled
//! message, which is a translated string and so only matches an app set to English.

use std::sync::LazyLock;

use crate::cause::Cause;
use crate::state::Fact;

use super::app::{App, AppVersion, Source};
use super::family::{Family, RejectionClass, Signal};
use super::template::{Envelope, Part, Reach, Reading, Template};
use super::text::{Separator, Word};

/// Which set of wording a classification used, and how well it fits the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Wording {
	/// The app the set is for.
	pub app: App,
	/// The version of the app the set was read from.
	pub read_from: AppVersion,
	/// Whether the set is the one for the app's version.
	pub fit: Fit,
}

/// How well a set of wording fits the version of the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Fit {
	/// The set was read from the same major version of the app.
	Exact,
	/// The version of the app is unknown to the dictionary: it was not given, or no set was
	/// read from that major version. The nearest set was used, so a message the app has since
	/// reworded may come back as unknown.
	Fallback,
}

/// The kinds of message an entry applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
	/// What the app says about a download it is importing: queue status messages, import
	/// rejections, and the log lines that repeat them.
	Import,
	/// What the app says about a release in a search result.
	Release,
	/// What only the log says.
	Log,
}

impl Scope {
	const fn covers(self, source: Source) -> bool {
		match self {
			Self::Import => !matches!(source, Source::ReleaseRejection),
			Self::Release => matches!(source, Source::ReleaseRejection),
			Self::Log => matches!(source, Source::LogLine),
		}
	}
}

/// The causes an entry points at, and what has to hold for it to do so.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Rule {
	/// The causes are candidates whenever the message matches.
	Always(&'static [Cause]),
	/// The message never establishes the causes by itself.
	SecondSignal(&'static [Cause]),
	/// The causes are candidates only for an item that has a file.
	WithFile(&'static [Cause]),
	/// The causes are candidates only for an item that has no file.
	WithoutFile(&'static [Cause]),
}

impl Rule {
	/// The candidate causes under what is known about the item, and how far they stand.
	pub(super) const fn apply(self, has_file: Fact<bool>) -> (&'static [Cause], Signal) {
		let (causes, wanted) = match self {
			Self::Always(causes) => return (causes, Signal::Sufficient),
			Self::SecondSignal(causes) => return (causes, Signal::SecondSignal),
			Self::WithFile(causes) => (causes, true),
			Self::WithoutFile(causes) => (causes, false),
		};
		match has_file {
			Fact::Known(has_file) if has_file == wanted => (causes, Signal::Sufficient),
			Fact::Known(_) => (&[], Signal::Sufficient),
			Fact::Unknown => (causes, Signal::SecondSignal),
		}
	}
}

/// The sets of wording a text belongs to, as a set of [`SETS`] positions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Sets(u8);

impl Sets {
	/// Whether the two have a set in common.
	pub(super) const fn overlaps(self, other: Self) -> bool {
		self.0 & other.0 != 0
	}
}

const SONARR_4: Sets = Sets(1);
const SONARR_5: Sets = Sets(1 << 1);
const RADARR_7: Sets = Sets(1 << 2);
const SONARR: Sets = Sets(SONARR_4.0 | SONARR_5.0);
/// The sets that still word a rejected folder the short way.
const BEFORE_SONARR_5: Sets = Sets(SONARR_4.0 | RADARR_7.0);
const EVERY: Sets = Sets(SONARR.0 | RADARR_7.0);

/// One set of wording: that of one major version of one app.
struct Set {
	app: App,
	sets: Sets,
	read_from: AppVersion,
}

/// The sets of wording, each app's in ascending order of version.
const SETS: [Set; 3] = [
	Set {
		app: App::Sonarr,
		sets: SONARR_4,
		read_from: AppVersion::new(4, 0, 20, 3012),
	},
	Set {
		app: App::Sonarr,
		sets: SONARR_5,
		read_from: AppVersion::new(5, 0, 0, 3119),
	},
	Set {
		app: App::Radarr,
		sets: RADARR_7,
		read_from: AppVersion::new(7, 0, 3, 10912),
	},
];

/// The set of wording for an app at a version, and how well it fits.
///
/// A set fits exactly when it was read from the same major version. Otherwise the nearest one
/// is used: the oldest for a version before every set, the newest for a version after every set
/// or for no version at all, since an app that does not say what it is has most likely been
/// updated.
pub(super) fn select(app: App, version: Option<AppVersion>) -> (Sets, Wording) {
	let mut nearest: Option<(&Set, u32)> = None;
	for set in SETS.iter().filter(|set| set.app == app) {
		// No version counts as later than any set, so the newest set is the nearest one.
		let distance = version.map_or(u32::MAX, |version| {
			version.major.abs_diff(set.read_from.major)
		});
		// On a tie the later set wins: wording moves forward.
		if nearest.is_none_or(|(_, best)| distance <= best) {
			nearest = Some((set, distance));
		}
	}
	// Every app has a set, so the fallback values are never used; they keep this total.
	let (sets, read_from, distance) = nearest.map_or(
		(EVERY, AppVersion::new(0, 0, 0, 0), 1),
		|(set, distance)| (set.sets, set.read_from, distance),
	);
	let fit = if distance == 0 {
		Fit::Exact
	} else {
		Fit::Fallback
	};
	(
		sets,
		Wording {
			app,
			read_from,
			fit,
		},
	)
}

/// One wording of an entry: a template, and the sets of wording that use it.
pub(super) struct Text {
	pub sets: Sets,
	/// The message as the app's source writes it, with `{name}` for each value the app fills in.
	pub template: &'static str,
}

const fn text(sets: Sets, template: &'static str) -> Text {
	Text { sets, template }
}

/// One line of the dictionary.
pub(super) struct Entry {
	pub family: Family,
	pub scope: Scope,
	pub rule: Rule,
	/// The class of the rejection. Every entry for release rejections has one.
	pub class: Option<RejectionClass>,
	/// The typed reasons that mean this entry, as the app's source names them. Sonarr 5 sends
	/// them with every rejection; where one is given it is trusted before the text.
	pub reasons: &'static [&'static str],
	pub texts: &'static [Text],
}

/// The dictionary. Findings come out in the order of [`Family::ALL`], and within a family in
/// the order of this list.
pub(super) const ENTRIES: &[Entry] = &[
	Entry {
		family: Family::ExecutableOrDangerous,
		scope: Scope::Import,
		rule: Rule::Always(&[Cause::FakePayload]),
		class: None,
		reasons: &["DangerousFile", "ExecutableFile"],
		texts: &[
			text(
				EVERY,
				"Caution: Found executable file with extension: '{extensions}'",
			),
			text(
				EVERY,
				"Caution: Found potentially dangerous file with extension: {extensions}",
			),
			text(BEFORE_SONARR_5, "Caution: Found executable file"),
			text(BEFORE_SONARR_5, "Caution: Found potentially dangerous file"),
			// Sonarr 5 also checks the file list of a torrent before it downloads anything, and
			// logs what it found as a list.
			text(SONARR_5, "Found executables with extensions: {extensions}"),
			text(
				SONARR_5,
				"Found potentially dangerous files with extensions: {extensions}",
			),
		],
	},
	Entry {
		family: Family::Unparseable,
		scope: Scope::Import,
		rule: Rule::Always(&[Cause::UnparseableFiles, Cause::DiscStructure]),
		class: None,
		reasons: &["UnableToParse", "InvalidSeasonOrEpisode"],
		texts: &[
			text(EVERY, "Unable to parse file"),
			text(SONARR, "Invalid season or episode"),
			text(
				EVERY,
				"Unable to parse download, automatic import is not possible.",
			),
		],
	},
	Entry {
		family: Family::Unparseable,
		scope: Scope::Release,
		rule: Rule::Always(&[Cause::UnmappedRelease]),
		class: Some(RejectionClass::Unparseable),
		reasons: &["UnableToParse"],
		texts: &[text(EVERY, "Unable to parse release")],
	},
	Entry {
		family: Family::NotInRelease,
		scope: Scope::Import,
		rule: Rule::Always(&[Cause::IncompletePack, Cause::UnparseableFiles]),
		class: None,
		reasons: &["EpisodeNotFoundInRelease", "MovieNotFoundInRelease"],
		texts: &[
			text(
				SONARR,
				"Episode {episodes} was not found in the grabbed release: {title}",
			),
			text(
				SONARR,
				"Episodes {episodes} were not found in the grabbed release: {title}",
			),
			text(
				RADARR_7,
				"Movie {movie} was not found in the grabbed release: {title}",
			),
			text(
				SONARR,
				"One or more episodes expected in this release were not imported or missing from \
				 the release",
			),
			text(
				RADARR_7,
				"One or more movies expected in this release were not imported or missing",
			),
		],
	},
	Entry {
		family: Family::Redundant,
		scope: Scope::Import,
		rule: Rule::WithFile(&[Cause::RedundantDownload]),
		class: None,
		reasons: &[
			"EpisodeAlreadyImported",
			"MovieAlreadyImported",
			"NotQualityUpgrade",
			"NotRevisionUpgrade",
			"NotCustomFormatUpgrade",
			"NotCustomFormatUpgradeAfterRename",
		],
		texts: &[
			text(SONARR, "Episode file already imported at {date}"),
			text(RADARR_7, "Movie file already imported at {date}"),
			text(
				SONARR,
				"Not an upgrade for existing episode file(s). Existing quality: {quality}. New \
				 Quality {quality}.",
			),
			text(
				RADARR_7,
				"Not an upgrade for existing movie file. Existing quality: {quality}. New Quality \
				 {quality}.",
			),
			text(
				SONARR,
				"Not a Custom Format upgrade for existing episode file(s). New: [{formats}] \
				 ({score}) do not improve on Existing: [{formats}] ({score})",
			),
			text(
				RADARR_7,
				"Not a Custom Format upgrade for existing movie file(s). New: [{formats}] \
				 ({score}) do not improve on Existing: [{formats}] ({score})",
			),
			text(
				SONARR_5,
				"Not a Custom Format upgrade for existing episode file(s). AfterRename: \
				 [{formats}] ({score}) do not improve on Existing: [{formats}] ({score}) even \
				 though BeforeRename: [{formats}] ({score}) did.",
			),
			text(
				RADARR_7,
				"Not a Custom Format upgrade for existing movie file(s). AfterRename: [{formats}] \
				 ({score}) do not improve on Existing: [{formats}] ({score}) even though \
				 BeforeRename: [{formats}] ({score}) did.",
			),
			text(
				SONARR,
				"Not a quality revision upgrade for existing episode file(s)",
			),
			text(
				RADARR_7,
				"Not a quality revision upgrade for existing movie file(s)",
			),
		],
	},
	Entry {
		family: Family::UnknownSeries,
		scope: Scope::Import,
		rule: Rule::Always(&[Cause::NotInLibrary, Cause::UnmappedRelease]),
		class: None,
		reasons: &["UnknownSeries", "UnknownMovie"],
		texts: &[
			text(
				SONARR,
				"Series title mismatch; automatic import is not possible. Check the download \
				 troubleshooting entry on the wiki for common causes.",
			),
			text(
				RADARR_7,
				"Movie title mismatch, automatic import is not possible. Manual Import required.",
			),
			text(SONARR, "Unknown Series"),
			text(RADARR_7, "Unknown Movie"),
			text(SONARR, "Unknown Series for file: {file}"),
			text(RADARR_7, "Unknown Movie for file: {file}"),
		],
	},
	Entry {
		family: Family::UnknownSeries,
		scope: Scope::Release,
		rule: Rule::Always(&[Cause::UnmappedRelease]),
		class: Some(RejectionClass::UnknownSeries),
		reasons: &["UnknownSeries", "UnknownMovie"],
		texts: &[
			text(SONARR, "Unknown Series"),
			text(
				RADARR_7,
				"Unknown Movie. Unable to match to correct movie using release title.",
			),
			text(
				RADARR_7,
				"Unknown Movie. Unable to match to existing movie in Library using release title.",
			),
		],
	},
	Entry {
		family: Family::MatchedById,
		scope: Scope::Import,
		rule: Rule::Always(&[Cause::ManualImportNeeded]),
		class: None,
		reasons: &[],
		texts: &[
			text(
				SONARR,
				"Found matching series via grab history, but release was matched to series by \
				 ID. Automatic import is not possible. See the FAQ for details.",
			),
			text(
				RADARR_7,
				"Found matching movie via grab history, but release was matched to movie by ID. \
				 Manual Import required.",
			),
		],
	},
	Entry {
		family: Family::Sample,
		scope: Scope::Import,
		rule: Rule::Always(&[Cause::ManualImportNeeded, Cause::SamplesAndExtras]),
		class: None,
		reasons: &["Sample", "SampleIndeterminate"],
		texts: &[
			text(EVERY, "Sample"),
			text(EVERY, "Unable to determine if file is a sample"),
		],
	},
	Entry {
		family: Family::Archive,
		scope: Scope::Import,
		rule: Rule::Always(&[Cause::ArchiveNeedsExtraction, Cause::FakePayload]),
		class: None,
		reasons: &["ArchiveFile"],
		texts: &[
			text(EVERY, "Found archive file, might need to be extracted"),
			text(EVERY, "No files found are eligible for import in {path}"),
		],
	},
	Entry {
		family: Family::TitlePending,
		scope: Scope::Import,
		rule: Rule::Always(&[Cause::TitlePending]),
		class: None,
		reasons: &["TitleTba", "TitleMissing"],
		// Radarr has no such message: a movie is not held back for its title.
		texts: &[
			text(SONARR, "Episode has a TBA title and recently aired"),
			text(SONARR, "Episode does not have a title and recently aired"),
		],
	},
	Entry {
		family: Family::Environment,
		scope: Scope::Import,
		rule: Rule::Always(&[Cause::EnvironmentBlocksImport]),
		class: None,
		reasons: &["MinimumFreeSpace"],
		texts: &[
			text(
				SONARR,
				"[{path}] is not a valid local path. You may need a Remote Path Mapping. Check \
				 the download troubleshooting entry on the wiki for details.",
			),
			text(
				RADARR_7,
				"[{path}] is not a valid local path. You may need a Remote Path Mapping.",
			),
			text(EVERY, "Not enough free space"),
			// The log goes on with one of four hints, which the free path slot takes in.
			text(
				SONARR,
				"Import failed, path does not exist or is not accessible by Sonarr: {path}. {hint}",
			),
			text(
				RADARR_7,
				"Import failed, path does not exist or is not accessible by Radarr: {path}. {hint}",
			),
		],
	},
	Entry {
		family: Family::InQueue,
		scope: Scope::Release,
		rule: Rule::Always(&[Cause::QueueBlocksGrabs]),
		class: Some(RejectionClass::InQueue),
		reasons: &[
			"QueueHigherPreference",
			"QueueCustomFormatScore",
			"QueueHigherRevision",
			"QueueCutoffMet",
			"QueueCustomFormatCutoffMet",
			"QueueCustomFormatScoreIncrement",
			"QueueUpgradesNotAllowed",
		],
		texts: &[
			text(
				EVERY,
				"Release in queue is of equal or higher preference: {quality}",
			),
			text(
				EVERY,
				"Release in queue has an equal or higher Custom Format score: {score}",
			),
			text(
				EVERY,
				"Release in queue is of equal or higher revision: {revision}",
			),
			text(EVERY, "Release in queue meets quality cutoff: {quality}"),
			text(SONARR, "Release in queue already meets cutoff: {quality}"),
			text(
				RADARR_7,
				"Quality for release in queue already meets cutoff: {quality}",
			),
			text(
				EVERY,
				"Release in queue meets Custom Format cutoff: {score}",
			),
			text(
				EVERY,
				"Release in queue has Custom Format score within Custom Format score increment: \
				 {score}",
			),
			text(
				EVERY,
				"Release in queue and Quality Profile '{profile}' does not allow upgrades",
			),
		],
	},
	Entry {
		family: Family::Stalled,
		scope: Scope::Import,
		rule: Rule::SecondSignal(&[Cause::StalledTransfer]),
		class: None,
		reasons: &[],
		// Unverified beyond English: this is a translated string of the apps' qBittorrent
		// client, so an app set to another language words it differently.
		texts: &[text(EVERY, "The download is stalled with no connections")],
	},
	Entry {
		family: Family::NotAnUpgrade,
		scope: Scope::Release,
		rule: Rule::WithoutFile(&[Cause::PackForPartialSeason]),
		class: Some(RejectionClass::ExistingFile),
		reasons: &["DiskNotUpgrade"],
		texts: &[
			// Unverified: none of the versions read here rejects a release with these words.
			// The template is kept from the seed dictionary for the versions that did.
			text(SONARR, "Not an upgrade"),
			text(
				SONARR_5,
				"Season pack does not meet the upgrade criteria. Upgradable: {upgradable}, Mode: \
				 {mode}, Threshold: {threshold}%",
			),
		],
	},
	Entry {
		family: Family::PermanentDelete,
		scope: Scope::Log,
		rule: Rule::Always(&[Cause::PermanentDelete]),
		class: None,
		reasons: &[],
		texts: &[text(
			EVERY,
			"Recycling Bin has not been configured, deleting permanently. {path}",
		)],
	},
	Entry {
		family: Family::QualityNotWanted,
		scope: Scope::Release,
		rule: Rule::Always(&[Cause::RejectedByProfile]),
		class: Some(RejectionClass::QualityNotWanted),
		reasons: &["QualityNotWanted"],
		texts: &[text(EVERY, "{quality} is not wanted in profile")],
	},
	Entry {
		family: Family::Size,
		scope: Scope::Release,
		rule: Rule::Always(&[Cause::RejectedByProfile]),
		class: Some(RejectionClass::BelowMinimumSize),
		reasons: &["BelowMinimumSize"],
		texts: &[
			text(
				SONARR,
				"{size} is smaller than minimum allowed {size} (for {runtime})",
			),
			// Radarr puts the movie's title where Sonarr puts the runtime.
			text(
				RADARR_7,
				"{size} is smaller than minimum allowed {size} (for {title})",
			),
		],
	},
	Entry {
		family: Family::Size,
		scope: Scope::Release,
		rule: Rule::Always(&[Cause::RejectedByProfile]),
		class: Some(RejectionClass::AboveMaximumSize),
		reasons: &["AboveMaximumSize"],
		texts: &[
			text(
				SONARR,
				"{size} is larger than maximum allowed {size} (for {runtime})",
			),
			text(
				RADARR_7,
				"{size} is larger than maximum allowed {size} (for {title})",
			),
		],
	},
	// A score below the minimum is the profile's rule. That the penalty behind it is the one
	// for a dub needs the parsed release to say so, which the message does not.
	Entry {
		family: Family::Score,
		scope: Scope::Release,
		rule: Rule::Always(&[Cause::RejectedByProfile]),
		class: Some(RejectionClass::ScoreBelowMinimum),
		reasons: &["CustomFormatMinimumScore"],
		texts: &[
			text(
				SONARR,
				"Custom Formats {formats} have score {score} below Series profile minimum {score}",
			),
			text(
				RADARR_7,
				"Custom Formats {formats} have score {score} below Movie's profile minimum {score}",
			),
		],
	},
	// A full season offered to a search for one episode is the pack that fills part of a
	// season, so that cause comes first here and second for the other shapes.
	Entry {
		family: Family::PackShape,
		scope: Scope::Release,
		rule: Rule::Always(&[Cause::PackForPartialSeason, Cause::MultiSeasonPack]),
		class: Some(RejectionClass::PackShape),
		reasons: &["FullSeason"],
		texts: &[text(SONARR, "Full season pack")],
	},
	Entry {
		family: Family::PackShape,
		scope: Scope::Release,
		rule: Rule::Always(&[Cause::MultiSeasonPack, Cause::PackForPartialSeason]),
		class: Some(RejectionClass::PackShape),
		reasons: &["MultiSeason", "WrongSeason"],
		texts: &[
			text(SONARR_4, "Multi-season releases are not supported"),
			text(
				SONARR_5,
				"Multi-season release, not grabbed automatically. Grab it from interactive search \
				 to import all seasons",
			),
			text(SONARR, "Wrong season"),
			text(SONARR, "Episode wasn't requested: {episodes}"),
			text(SONARR, "Episode wasn't requested"),
		],
	},
	Entry {
		family: Family::ExistingFile,
		scope: Scope::Release,
		rule: Rule::WithoutFile(&[Cause::PackForPartialSeason]),
		class: Some(RejectionClass::ExistingFile),
		reasons: &[
			"DiskHigherPreference",
			"DiskCustomFormatScore",
			"DiskHigherRevision",
			"DiskCutoffMet",
			"DiskCustomFormatCutoffMet",
			"DiskCustomFormatScoreIncrement",
			"DiskUpgradesNotAllowed",
			"QualityUpgradesDisabled",
		],
		texts: &[
			text(
				EVERY,
				"Existing file on disk is of equal or higher preference: {quality}",
			),
			// "a equal" is the apps' own wording.
			text(
				EVERY,
				"Existing file on disk has a equal or higher Custom Format score: {score}",
			),
			text(
				EVERY,
				"Existing file on disk is of equal or higher revision: {revision}",
			),
			text(
				EVERY,
				"Existing file on disk meets quality cutoff: {quality}",
			),
			text(SONARR, "Existing file meets cutoff: {quality}"),
			text(
				RADARR_7,
				"Existing file meets cutoff: {quality} [{formats}]",
			),
			text(
				EVERY,
				"Existing file on disk meets Custom Format cutoff: {score}",
			),
			text(
				EVERY,
				"Existing file on disk has Custom Format score within Custom Format score \
				 increment: {score}",
			),
			text(
				EVERY,
				"Existing file on disk and Quality Profile '{profile}' does not allow upgrades",
			),
			text(
				EVERY,
				"Existing file and the Quality profile does not allow upgrades",
			),
		],
	},
	// Too few seeders points at no cause: the item is in the state `no_release`.
	Entry {
		family: Family::NoSeeders,
		scope: Scope::Release,
		rule: Rule::Always(&[]),
		class: Some(RejectionClass::NoSeeders),
		reasons: &["MinimumSeeders"],
		texts: &[text(
			EVERY,
			"Not enough seeders: {seeders}. Minimum seeders: {seeders}",
		)],
	},
	// Sonarr has no such message: it scores language through custom formats. The rejection
	// names the language the profile asked for and the one the release has, and says nothing of
	// any other audio track, so it is the profile's rule alone; a dub penalty needs evidence from
	// the release itself.
	Entry {
		family: Family::Language,
		scope: Scope::Release,
		rule: Rule::Always(&[Cause::RejectedByProfile]),
		class: Some(RejectionClass::Language),
		reasons: &["WantedLanguage"],
		texts: &[
			text(
				RADARR_7,
				"Original Language ({language}) is wanted, but found {languages}",
			),
			text(RADARR_7, "{language} is wanted, but found {languages}"),
		],
	},
	Entry {
		family: Family::RuntimeUnknown,
		scope: Scope::Release,
		rule: Rule::Always(&[Cause::RuntimeUnknown]),
		class: Some(RejectionClass::RuntimeUnknown),
		reasons: &["UnknownRuntime"],
		texts: &[
			text(
				SONARR,
				"Runtime of all episodes is 0, unable to validate size until it is available",
			),
			text(
				RADARR_7,
				"Movie runtime is 0, unable to validate size until it is available",
			),
		],
	},
];

/// A log line that lists several messages, and the scope of the messages in its list.
pub(super) struct Enclosure {
	pub sets: Sets,
	/// The line as the app's source writes it, with `{reasons}` where the list stands.
	pub template: &'static str,
	pub separator: Separator,
	pub scope: Scope,
}

/// The log lines that list several messages. Each lists the rejections of one release or one
/// file, joined as the app joins them.
pub(super) const ENCLOSURES: [Enclosure; 3] = [
	Enclosure {
		sets: EVERY,
		template: "Release '{title}' from '{indexer}' rejected for the following reasons: \
		           {reasons}",
		separator: Separator::Comma,
		scope: Scope::Release,
	},
	Enclosure {
		sets: EVERY,
		template: "File rejected for the following reasons: {reasons}",
		separator: Separator::Comma,
		scope: Scope::Import,
	},
	Enclosure {
		sets: SONARR_5,
		template: "Torrent for '{title}' rejected: Caution:\n{reasons}. Blocklisting release.",
		separator: Separator::Line,
		scope: Scope::Import,
	},
];

/// An entry with its templates read into words.
pub(super) struct Compiled {
	pub entry: &'static Entry,
	pub templates: Vec<Template>,
}

impl Compiled {
	/// The entry's own spelling of a typed reason and its position, when it lists that reason.
	/// An app writes the same name with a small first letter in JSON, so case does not count.
	pub(super) fn reason(&self, given: &str) -> Option<(usize, &'static str)> {
		self.entry
			.reasons
			.iter()
			.copied()
			.enumerate()
			.find(|(_, reason)| reason.eq_ignore_ascii_case(given.trim()))
	}
}

/// The dictionary, read into words once.
pub(super) struct Dictionary {
	pub entries: Vec<Compiled>,
	envelopes: Vec<(&'static Enclosure, Option<Envelope>)>,
	/// How many fixed stretches the templates have, all told.
	anchors: usize,
}

/// The dictionary, ready to read messages with.
pub(super) static DICTIONARY: LazyLock<Dictionary> = LazyLock::new(|| {
	let mut anchors = 0;
	let entries = ENTRIES
		.iter()
		.map(|entry| Compiled {
			entry,
			templates: entry
				.texts
				.iter()
				.map(|text| Template::parse(text.template, &mut anchors))
				.collect(),
		})
		.collect();
	let envelopes = ENCLOSURES
		.iter()
		.map(|enclosure| (enclosure, Envelope::parse(enclosure.template)))
		.collect();
	Dictionary {
		entries,
		envelopes,
		anchors,
	}
});

/// A message read against the dictionary.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Read {
	/// The entry and the template of each match.
	pub matches: Vec<(usize, usize)>,
	/// The words of a list that were left unread, from the first up to the one after the last,
	/// when some part of it was read: after a part no template reads, or after one whose end
	/// is not certain.
	pub rest: Option<(usize, usize)>,
}

impl Dictionary {
	/// The entry, the reason's position in it and its spelling, for a typed reason the
	/// dictionary knows for the source.
	pub(super) fn by_reason(
		&self,
		source: Source,
		given: &str,
	) -> Option<(usize, usize, &'static str)> {
		self.entries
			.iter()
			.enumerate()
			.filter(|(_, compiled)| compiled.entry.scope.covers(source))
			.find_map(|(index, compiled)| {
				let (at, reason) = compiled.reason(given)?;
				Some((index, at, reason))
			})
	}

	/// What the templates of the sets make of a message read from `source`, given as its words.
	/// A log line that lists several messages is read part by part; any other message is read
	/// as one. `cut` says the message was cut, so that its last word is not its end.
	pub(super) fn read(&self, source: Source, sets: Sets, words: &[Word], cut: bool) -> Read {
		let mut reading = Reading::new(words, self.anchors, cut);
		let mut read = Read::default();
		if source == Source::LogLine {
			for (enclosure, envelope) in &self.envelopes {
				let Some(envelope) = envelope.as_ref().filter(|_| enclosure.sets.overlaps(sets))
				else {
					continue;
				};
				if let Some((start, limit)) = envelope.list(&reading) {
					let in_scope = |compiled: &Compiled| compiled.entry.scope == enclosure.scope;
					let mut start = start;
					while start < limit {
						let part = Part {
							start,
							limit,
							separator: Some(enclosure.separator),
						};
						let reach =
							self.read_part(&mut reading, sets, &in_scope, part, &mut read.matches);
						match reach {
							Some(reach) if reach.end > start => {
								start = reach.end;
								// What follows a separator the part may hold is not to be
								// trusted.
								if !reach.settled {
									break;
								}
							}
							// What follows a separator inside a part no template reads may
							// be part of a title.
							_ => break,
						}
					}
					if start < limit && !read.matches.is_empty() {
						read.rest = Some((start, limit));
					}
					return read;
				}
			}
		}
		let part = Part {
			start: 0,
			limit: words.len(),
			separator: None,
		};
		let in_scope = |compiled: &Compiled| compiled.entry.scope.covers(source);
		self.read_part(&mut reading, sets, &in_scope, part, &mut read.matches);
		read
	}

	/// Reads one part with the first template of each entry in scope that reads it, and says
	/// how far the part reaches, or `None` when no template reads it. Where templates of two
	/// entries end in different places, the part ends at the furthest, and it is certain only
	/// when every template that ends there is.
	fn read_part(
		&self,
		reading: &mut Reading<'_>,
		sets: Sets,
		in_scope: &dyn Fn(&Compiled) -> bool,
		part: Part,
		matches: &mut Vec<(usize, usize)>,
	) -> Option<Reach> {
		let mut furthest: Option<Reach> = None;
		for (index, compiled) in self.entries.iter().enumerate() {
			if !in_scope(compiled) {
				continue;
			}
			let read = compiled
				.entry
				.texts
				.iter()
				.zip(&compiled.templates)
				.enumerate()
				.filter(|(_, (text, _))| text.sets.overlaps(sets))
				.find_map(|(at, (_, template))| {
					let reach = template.read(reading, part)?;
					let crossed = reach.crossed.iter().any(|&(from, to)| {
						self.opens_after_a_separator(reading, sets, in_scope, part, from, to)
					});
					(!crossed).then_some((at, reach))
				});
			let Some((at, reach)) = read else {
				continue;
			};
			matches.push((index, at));
			furthest = Some(match furthest {
				Some(before) if before.end > reach.end => before,
				Some(before) if before.end == reach.end => Reach {
					settled: before.settled && reach.settled,
					..reach
				},
				_ => reach,
			});
		}
		furthest
	}

	/// Whether a template in scope reads a stretch that opens right after a separator of the
	/// part standing before a word from `from` up to `to`. A list slot that takes in such a
	/// separator may have taken in another part of the list, as a list of custom formats may
	/// seem to hold "Wrong season", so the template that holds the slot does not read the part.
	fn opens_after_a_separator(
		&self,
		reading: &mut Reading<'_>,
		sets: Sets,
		in_scope: &dyn Fn(&Compiled) -> bool,
		part: Part,
		from: usize,
		to: usize,
	) -> bool {
		let Some(separator) = part.separator else {
			return false;
		};
		let mut at = reading.following(from, separator);
		while at < to {
			let after = Part { start: at, ..part };
			let opens = self
				.entries
				.iter()
				.filter(|compiled| in_scope(compiled))
				.flat_map(|compiled| compiled.entry.texts.iter().zip(&compiled.templates))
				.filter(|(text, _)| text.sets.overlaps(sets))
				.any(|(_, template)| template.opens(reading, after));
			if opens {
				return true;
			}
			at = reading.following(at + 1, separator);
		}
		false
	}
}

#[cfg(test)]
pub(super) mod testing {
	use super::*;

	/// The three sets, as the app and the version each was read from.
	pub(in crate::classify) fn sets() -> Vec<(App, AppVersion)> {
		SETS.iter().map(|set| (set.app, set.read_from)).collect()
	}

	/// Every typed reason, with a source its entry applies to and the family it means.
	pub(in crate::classify) fn reasons() -> Vec<(Source, &'static str, Family)> {
		let mut reasons = Vec::new();
		for entry in ENTRIES {
			let source = match entry.scope {
				Scope::Import => Source::ImportRejection,
				Scope::Release => Source::ReleaseRejection,
				Scope::Log => Source::LogLine,
			};
			for reason in entry.reasons {
				reasons.push((source, *reason, entry.family));
			}
		}
		reasons
	}

	/// Every template of every set, with the app and the major version of the set.
	pub(in crate::classify) fn templates() -> Vec<(App, u32, &'static str)> {
		let mut templates = Vec::new();
		for set in &SETS {
			for entry in ENTRIES {
				for text in entry
					.texts
					.iter()
					.filter(|text| text.sets.overlaps(set.sets))
				{
					templates.push((set.app, set.read_from.major, text.template));
				}
			}
		}
		templates
	}
}

#[cfg(test)]
mod tests {
	use std::collections::BTreeSet;

	use super::super::template::{Kind, slot_names};
	use super::*;

	#[test]
	fn every_entry_for_releases_has_a_class_and_no_other_entry_does() {
		for entry in ENTRIES {
			let for_releases = entry.scope == Scope::Release;

			assert_eq!(entry.class.is_some(), for_releases, "{}", entry.family);
		}
	}

	#[test]
	fn every_family_and_every_class_is_in_the_dictionary() {
		let families: BTreeSet<Family> = ENTRIES.iter().map(|entry| entry.family).collect();
		let classes: BTreeSet<RejectionClass> =
			ENTRIES.iter().filter_map(|entry| entry.class).collect();

		assert_eq!(families, BTreeSet::from(Family::ALL));
		assert_eq!(classes, BTreeSet::from(RejectionClass::ALL));
	}

	#[test]
	fn entries_stand_in_the_order_of_their_families() {
		// The seed dictionary lists pack shape before existing file and no seeders; language
		// and runtime were added after them.
		let mut seen: Vec<Family> = Vec::new();
		for entry in ENTRIES {
			if seen.last() != Some(&entry.family) {
				assert!(!seen.contains(&entry.family), "{} is split", entry.family);
				seen.push(entry.family);
			}
		}

		assert_eq!(seen, Family::ALL);
	}

	#[test]
	fn every_template_has_fixed_words_a_set_and_only_slots_of_known_kinds() {
		for (compiled, entry) in DICTIONARY.entries.iter().zip(ENTRIES) {
			for (template, text) in compiled.templates.iter().zip(entry.texts) {
				assert!(template.has_fixed_words(), "{}", text.template);
				assert!(EVERY.overlaps(text.sets), "{}", text.template);
				for name in slot_names(text.template) {
					assert!(Kind::named(name).is_some(), "{name} in {}", text.template);
				}
			}
		}
	}

	#[test]
	fn every_enclosure_has_a_list_after_a_header() {
		for (enclosure, envelope) in &DICTIONARY.envelopes {
			assert!(envelope.is_some(), "{}", enclosure.template);
			assert!(
				matches!(enclosure.scope, Scope::Import | Scope::Release),
				"{}",
				enclosure.template
			);
		}
	}

	#[test]
	fn the_templates_of_one_entry_and_set_never_read_the_same_message_twice() {
		// Within an entry the first template that reads a message wins, so a later one that
		// reads a message an earlier one reads is never used.
		for entry in ENTRIES {
			let texts: Vec<&str> = entry.texts.iter().map(|text| text.template).collect();
			let distinct: BTreeSet<&str> = texts.iter().copied().collect();

			assert_eq!(distinct.len(), texts.len(), "{}", entry.family);
		}
	}

	#[test]
	fn a_reason_means_one_entry_per_scope() {
		for scope in [Scope::Import, Scope::Release, Scope::Log] {
			let reasons: Vec<&str> = ENTRIES
				.iter()
				.filter(|entry| entry.scope == scope)
				.flat_map(|entry| entry.reasons.iter().copied())
				.collect();
			let distinct: BTreeSet<String> = reasons
				.iter()
				.map(|reason| reason.to_ascii_lowercase())
				.collect();

			assert_eq!(distinct.len(), reasons.len(), "{scope:?}");
		}
	}

	#[test]
	fn a_rule_gives_its_causes_only_under_its_condition() {
		const CAUSES: &[Cause] = &[Cause::RedundantDownload];
		let none: &[Cause] = &[];
		let cases = [
			(
				Rule::Always(CAUSES),
				Fact::Unknown,
				CAUSES,
				Signal::Sufficient,
			),
			(
				Rule::SecondSignal(CAUSES),
				Fact::Known(true),
				CAUSES,
				Signal::SecondSignal,
			),
			(
				Rule::WithFile(CAUSES),
				Fact::Known(true),
				CAUSES,
				Signal::Sufficient,
			),
			(
				Rule::WithFile(CAUSES),
				Fact::Known(false),
				none,
				Signal::Sufficient,
			),
			(
				Rule::WithFile(CAUSES),
				Fact::Unknown,
				CAUSES,
				Signal::SecondSignal,
			),
			(
				Rule::WithoutFile(CAUSES),
				Fact::Known(false),
				CAUSES,
				Signal::Sufficient,
			),
			(
				Rule::WithoutFile(CAUSES),
				Fact::Known(true),
				none,
				Signal::Sufficient,
			),
			(
				Rule::WithoutFile(CAUSES),
				Fact::Unknown,
				CAUSES,
				Signal::SecondSignal,
			),
		];
		for (rule, has_file, causes, signal) in cases {
			assert_eq!(
				rule.apply(has_file),
				(causes, signal),
				"{rule:?} {has_file:?}"
			);
		}
	}

	#[test]
	fn the_set_for_a_version_is_the_one_of_its_major_or_the_nearest() {
		let version = |major| Some(AppVersion::new(major, 1, 2, 3));
		let cases = [
			(App::Sonarr, version(4), 4, Fit::Exact),
			(App::Sonarr, version(5), 5, Fit::Exact),
			(App::Sonarr, version(3), 4, Fit::Fallback),
			(App::Sonarr, version(0), 4, Fit::Fallback),
			(App::Sonarr, version(6), 5, Fit::Fallback),
			(App::Sonarr, version(u32::MAX), 5, Fit::Fallback),
			(App::Sonarr, None, 5, Fit::Fallback),
			(App::Radarr, version(7), 7, Fit::Exact),
			(App::Radarr, version(6), 7, Fit::Fallback),
			(App::Radarr, version(8), 7, Fit::Fallback),
			(App::Radarr, None, 7, Fit::Fallback),
		];
		for (app, version, major, fit) in cases {
			let (_, wording) = select(app, version);

			assert_eq!(wording.app, app);
			assert_eq!(
				(wording.read_from.major, wording.fit),
				(major, fit),
				"{app} {version:?}"
			);
		}
	}
}
