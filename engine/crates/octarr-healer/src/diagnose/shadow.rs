//! Shadow proposals: what healer would do about each incident, kept for review and never
//! carried out.
//!
//! A [`ShadowProposal`] names the playbook, its [`ActionClass`], what it would touch, whether
//! it destroys anything, and whether the owner may approve it with one tap from a notification.
//! A proposal that removes data or overwrites a file in the library is never one tap: the
//! owner confirms it on the page.

use std::fmt;

use crate::cause::Cause;

use super::incident::IncidentKey;

/// How much say the owner has over an action.
#[derive(
	Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum ActionClass {
	/// Read and report.
	A0,
	/// Safe and automatic: idempotent, destroys nothing, undone through the same API.
	A1,
	/// Automatic within the limits the owner set down: may remove downloaded data or set a
	/// profile rule aside.
	A2,
	/// Needs the owner's approval.
	A3,
	/// Only a person, or a change on the host, can deal with it.
	Escalate,
}

impl ActionClass {
	/// The name the class is stored and shown under.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::A0 => "A0",
			Self::A1 => "A1",
			Self::A2 => "A2",
			Self::A3 => "A3",
			Self::Escalate => "ESC",
		}
	}
}

impl fmt::Display for ActionClass {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.as_str())
	}
}

/// What the previews of the action for an incident's items say it writes into the library.
///
/// Completeness and what is known are kept apart: a replacement one item's preview shows
/// counts even while another item has no preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Previews {
	/// Whether every item the action is for has a preview of exactly that action.
	pub complete: bool,
	/// Files the previews show it adding where the library has none.
	pub adds: u32,
	/// Files in the library the previews show it replacing.
	pub replaces: u32,
}

impl Previews {
	/// The previews of a single item.
	#[must_use]
	pub fn of(preview: Option<super::model::Preview>) -> Self {
		preview.map_or_else(Self::default, |preview| Self {
			complete: true,
			adds: preview.adds,
			replaces: preview.replaces,
		})
	}

	/// The previews of two sets of items together.
	#[must_use]
	pub const fn and(self, other: Self) -> Self {
		Self {
			complete: self.complete && other.complete,
			adds: self.adds.saturating_add(other.adds),
			replaces: self.replaces.saturating_add(other.replaces),
		}
	}
}

/// What a proposal would do to the files in the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Destination {
	/// Its playbook writes no file into the library.
	NoLibraryFiles,
	/// It would write into the library, and not every item has a preview. `replaces` is what
	/// the previews there are show it replacing, at least.
	Unpreviewed {
		/// Library files known to be replaced.
		replaces: u32,
	},
	/// Previews of every item show what it writes.
	Previewed {
		/// Files it adds where the library has none.
		adds: u32,
		/// Files in the library it replaces.
		replaces: u32,
	},
	/// It replaces the item's library file by design.
	ReplacesByDesign,
}

/// How far the stopgap policy has come for an item every release of which is rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Stopgap {
	/// The wait before a stopgap may be taken is still running.
	#[default]
	Waiting,
	/// The wait is over and no candidate is prepared.
	NoCandidate,
	/// The prepared candidate breaks only allow-listed rules.
	AllowListed,
	/// The prepared candidate breaks a rule outside the allow-list.
	NeedsApproval,
}

impl Stopgap {
	/// Where the stopgap stands for two sets of items acted on together. The group is no
	/// further on than its least advanced item, and a candidate that needs approval makes the
	/// whole action need it.
	#[must_use]
	pub const fn and(self, other: Self) -> Self {
		match (self, other) {
			(Self::Waiting, _) | (_, Self::Waiting) => Self::Waiting,
			(Self::NoCandidate, _) | (_, Self::NoCandidate) => Self::NoCandidate,
			(Self::NeedsApproval, _) | (_, Self::NeedsApproval) => Self::NeedsApproval,
			(Self::AllowListed, Self::AllowListed) => Self::AllowListed,
		}
	}
}

/// What is known around an incident that shapes what would be done about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Context {
	/// A change to the playbook's class that the situation calls for.
	pub adjust: Adjust,
	/// What the previews say the playbook would write into the library.
	pub previews: Previews,
	/// Whether the media manager has a recycle bin set, so a replaced file stays recoverable.
	pub recycle_bin: crate::state::Fact<bool>,
	/// Where the stopgap policy stands, for a lasting profile rejection.
	pub stopgap: Stopgap,
}

/// What healer would do about one incident.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ShadowProposal {
	/// The cause the incident is about.
	pub cause: Cause,
	/// The playbook that would run, by its stored name.
	#[serde(deserialize_with = "super::interned::name")]
	pub playbook: super::interned::Name,
	/// The class of its most powerful action.
	pub class: ActionClass,
	/// What it would do, in one sentence.
	pub summary: String,
	/// What it would act on.
	pub target: IncidentKey,
	/// How many items it would act for.
	pub items: usize,
	/// Whether it deletes data or does something that cannot be undone.
	pub destructive: bool,
	/// What it would do to the files in the library.
	pub destination: Destination,
	/// Whether it would replace a file that is in the library.
	pub replaces_library_file: bool,
	/// Whether the owner may approve it with one tap from a notification.
	pub one_tap: bool,
}

/// A change to the playbook's usual class that the situation calls for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Adjust {
	/// The class the playbook has.
	#[default]
	Standard,
	/// A human is needed, whatever the playbook's class.
	Escalate,
	/// The owner has to approve it, whatever the playbook's class.
	Approval,
	/// Report only.
	ReportOnly,
}

/// A playbook as a proposal names it.
struct Playbook {
	name: &'static str,
	class: ActionClass,
	/// What it does, as the end of "Would …".
	action: &'static str,
	destructive: bool,
	library: Library,
}

/// Whether a playbook writes files into the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Library {
	/// Never.
	Untouched,
	/// It imports or grabs, which lands files in the library: whether it replaces any is for a
	/// preview to say.
	May,
	/// It replaces the item's file by design.
	Always,
}

const fn safe(name: &'static str, class: ActionClass, action: &'static str) -> Playbook {
	Playbook {
		name,
		class,
		action,
		destructive: false,
		library: Library::Untouched,
	}
}

const fn landing(name: &'static str, class: ActionClass, action: &'static str) -> Playbook {
	Playbook {
		library: Library::May,
		..safe(name, class, action)
	}
}

const fn deleting(name: &'static str, class: ActionClass, action: &'static str) -> Playbook {
	Playbook {
		destructive: true,
		..safe(name, class, action)
	}
}

const fn replacing(name: &'static str, class: ActionClass, action: &'static str) -> Playbook {
	Playbook {
		library: Library::Always,
		..safe(name, class, action)
	}
}

/// What a proposal's summary says about the library.
fn library_text(destination: Destination) -> String {
	let files = |count: u32| {
		if count == 1 {
			"1 library file".to_owned()
		} else {
			format!("{count} library files")
		}
	};
	match destination {
		Destination::NoLibraryFiles
		| Destination::Previewed {
			replaces: 0,
			adds: 1..,
		} => String::new(),
		Destination::ReplacesByDesign => ", replacing the library file".to_owned(),
		Destination::Previewed { replaces: 0, .. } => {
			", with a preview that writes nothing".to_owned()
		}
		Destination::Previewed { replaces, .. } => format!(", replacing {}", files(replaces)),
		Destination::Unpreviewed { replaces: 0 } => {
			", with no preview of what it writes".to_owned()
		}
		Destination::Unpreviewed { replaces } => format!(
			", replacing at least {} and with no preview of the rest",
			files(replaces)
		),
	}
}

/// The playbook for each cause.
#[expect(
	clippy::too_many_lines,
	reason = "One arm per cause of the catalogue reads best as one table"
)]
const fn playbook(cause: Cause) -> Playbook {
	use ActionClass::{A0, A1, A2, A3, Escalate};
	match cause {
		Cause::RequestDefaults => safe(
			"fix_request_defaults",
			A1,
			"set the declared request defaults",
		),
		Cause::RequestNotCreated => safe("retry_request", A1, "retry the request"),
		Cause::AvailabilityDrift => safe("sync_availability", A1, "run the availability sync"),
		Cause::RequestNotDue => safe("explain_not_due", A0, "explain the expected date"),
		Cause::MediaServerUnreachable => safe(
			"hold_verdicts",
			A0,
			"hold its verdicts until the media server answers",
		),
		Cause::WrongSeriesType => safe("propose_series_type", A3, "propose a series type change"),
		Cause::UncoveredSeasons => safe(
			"monitor_aired_seasons",
			A1,
			"monitor the aired seasons, earliest first",
		),
		Cause::SeriesRemovedUpstream => landing(
			"propose_series_migration",
			A3,
			"propose moving the files to the surviving series",
		),
		Cause::SameTitleDifferentShow => safe("hold_import", A3, "hold the import and ask"),
		Cause::TitlePending => landing(
			"refresh_series",
			A1,
			"refresh the series and retry the import",
		),
		Cause::NumberingDiffers => safe("map_numbering", A0, "leave it to the import mapper"),
		Cause::AirDateWrong => safe("treat_as_due", A1, "count the item as due from now"),
		Cause::RuntimeUnknown => safe("refresh_metadata", A1, "refresh the metadata"),
		Cause::MetadataRefreshFailing => safe("report", A0, "report the failing refresh"),
		Cause::NotCounted => safe("report", A0, "leave it out of the budgets"),
		Cause::SearchOverdue => landing(
			"evidence_search",
			A1,
			"run an evidence search and grab an approved result",
		),
		Cause::PackOnly => landing("grab_pack", A1, "grab the season pack"),
		Cause::PackBeatsSingles => {
			landing("prefer_pack", A1, "grab the season pack instead of singles")
		}
		Cause::SinglesOnly => landing("search_episodes", A1, "search episode by episode"),
		Cause::SearchStarvation => safe(
			"reprioritise_searches",
			A1,
			"put missing items before upgrades",
		),
		Cause::UnmappedRelease => landing("forced_grab", A3, "grab the release with explicit ids"),
		Cause::MultiSeasonPack => landing(
			"forced_grab_pack",
			A3,
			"grab the multi-season pack for just the episodes without a file",
		),
		Cause::PackForPartialSeason => landing(
			"grab_partial_pack",
			A2,
			"grab the pack for just the episodes without a file, listing what it would overwrite",
		),
		Cause::IndexerUnavailable => safe("rest_indexer", A1, "stop spending the indexer's budget"),
		Cause::ChallengeProxyFailing => safe(
			"escalate",
			Escalate,
			"ask for the challenge proxy to be fixed",
		),
		Cause::SearchStorm | Cause::WordMatchOnly => {
			safe("none", A0, "rely on the guard that prevents it")
		}
		Cause::UpgradeNeverSearched => replacing(
			"upgrade_search",
			A1,
			"search for a better file with the budget kept for upgrades",
		),
		Cause::MissedReleases => landing("evidence_search", A1, "search again"),
		Cause::ReleaseNight => landing(
			"release_night_ladder",
			A1,
			"search again on the release-night ladder",
		),
		Cause::RejectedByProfile => landing(
			"stopgap_grab",
			A2,
			"grab the highest-ranked rejected release to fill the gap for now",
		),
		Cause::UnmanagedProfile => {
			safe("move_profile", A1, "move the item to the declared profile")
		}
		Cause::ProfileCannotHeal => safe("profile_advice", A0, "give profile advice"),
		Cause::QueueBlocksGrabs => landing(
			"clear_blocker",
			A1,
			"resolve the queued blocker, then search again",
		),
		Cause::ForcedGrabUntracked | Cause::StopgapNotUpgraded => {
			safe("report", A0, "report the stopgap")
		}
		Cause::GrabLoop => safe("break_grab_loop", A1, "stop, blocklist the release and ask"),
		Cause::OriginalLanguagePenalty => landing(
			"override_language_rule",
			A2,
			"override the rule and check the audio after",
		),
		Cause::MislabelledQuality | Cause::ProbableDub => {
			safe("exclude_candidate", A0, "keep the release out of stopgaps")
		}
		Cause::RepackBypass => safe("assert_setting", A1, "assert the declared setting"),
		Cause::StalledTransfer | Cause::NoMetadata | Cause::FakePayload => deleting(
			"remove_and_research",
			A2,
			"remove the download with its data, blocklist it and search again",
		),
		Cause::QueueStarvation => safe(
			"reorder_queue",
			A1,
			"move idle transfers to the bottom of the queue",
		),
		Cause::TransferError => deleting(
			"recheck_then_regrab",
			A2,
			"recheck the transfer once, then remove it with its data and grab again",
		),
		Cause::ClientNotConnectable => safe(
			"set_listen_port",
			A1,
			"set the listening port to the forwarded one",
		),
		Cause::WrongInterface => safe(
			"bind_interface",
			A1,
			"bind the client to the tunnel interface",
		),
		Cause::VpnDown => safe(
			"escalate",
			Escalate,
			"pause client and indexer playbooks and ask for the VPN",
		),
		Cause::OrphanTransfer => deleting(
			"delete_orphan",
			A3,
			"delete the orphaned download on approval",
		),
		Cause::GhostQueueRow => landing(
			"remove_ghost_row",
			A1,
			"remove the queue row and search again",
		),
		Cause::DiskPressure => safe("hold_grabs", A1, "pause new grabs, biggest downloads first"),
		Cause::SavedElsewhere => safe("report", A0, "report where the download was saved"),
		Cause::ClientRejectsAccess => safe(
			"escalate",
			Escalate,
			"stop calling the client and ask for the key",
		),
		Cause::SlowSwarm => deleting(
			"swap_download",
			A3,
			"swap the download for a faster equal release",
		),
		Cause::NotImported => safe("report", A0, "report the download that is not imported"),
		Cause::UnparseableFiles => landing("map_and_import", A3, "map the files and import them"),
		Cause::DiscStructure => landing(
			"import_disc",
			A3,
			"import the main stream of the disc structure",
		),
		Cause::IncompletePack => landing(
			"import_partial",
			A2,
			"import what is there and search for the rest",
		),
		Cause::RedundantDownload => safe(
			"remove_row_keep_data",
			A1,
			"remove the queue row and keep the data",
		),
		Cause::NotInLibrary => landing(
			"map_or_release",
			A1,
			"map the download by alias, or release the row and keep the data",
		),
		Cause::ManualImportNeeded => landing(
			"manual_import",
			A2,
			"import with the media manager's own mapping",
		),
		Cause::PartlyRedundantPack => landing(
			"import_wanted_files",
			A2,
			"import just the files that fill a gap",
		),
		Cause::ArchiveNeedsExtraction => landing(
			"blocklist_and_research",
			A2,
			"blocklist the release and search again",
		),
		Cause::MultiSeasonImport => landing(
			"map_and_import",
			A3,
			"map the pack file by file and import it",
		),
		Cause::GrabMappedTooWide => landing(
			"import_intended",
			A1,
			"import just the episodes the grab was for",
		),
		Cause::EnvironmentBlocksImport => safe(
			"escalate",
			Escalate,
			"ask for the host or setting to be fixed",
		),
		Cause::MultiEpisodeFile => landing(
			"map_and_import",
			A3,
			"map the file to every episode it covers",
		),
		Cause::PackStillDownloading => landing(
			"early_import",
			A2,
			"import the finished files while the pack continues",
		),
		Cause::DamagedFile => landing(
			"release_damaged",
			A2,
			"import the rest, release the damaged episode and search for it alone",
		),
		Cause::StorageMissing => safe(
			"safe_mode",
			A0,
			"stop every write until the storage is back",
		),
		Cause::FileMissingOnDisk => landing("rescan", A1, "rescan and search again if confirmed"),
		Cause::NotInMediaServer => safe(
			"media_server_path_update",
			A1,
			"tell the media server about the path",
		),
		Cause::Misidentified => safe("propose_reidentify", A3, "propose a re-identification"),
		Cause::LibraryOptionsDrift => safe(
			"assert_library_options",
			A1,
			"fix the allow-listed library options",
		),
		Cause::UpgradeRemovedSidecars => safe(
			"refresh_item_images",
			A1,
			"refresh the item's images and subtitles",
		),
		Cause::NoSubtitles => safe("subtitle_hook", A1, "ask for subtitles for the path"),
		Cause::WrongDefaultAudio => safe(
			"assert_audio_preference",
			A1,
			"assert the audio language preference",
		),
		Cause::UnverifiedFile => replacing(
			"replace_unverified",
			A3,
			"blocklist the release and import one that passes the file check over it",
		),
		Cause::SettingDrift => safe("assert_setting", A1, "fix the allow-listed setting"),
		Cause::ProfileNotApplied => {
			safe("escalate", Escalate, "ask for the profile sync to be run")
		}
		Cause::ImportCopied
		| Cause::SamplesAndExtras
		| Cause::AppHealthIssue
		| Cause::AppVersionChanged
		| Cause::OutsideChange => safe("report", A0, "report it"),
		Cause::UnknownMessage => safe("report", A0, "count it and show it in the digest"),
		Cause::DependencyUnreachable => safe(
			"escalate",
			Escalate,
			"pause strikes and ask for the dependency",
		),
		Cause::WebhooksSilent => safe("register_webhook", A1, "register the webhook again"),
		Cause::HealerDown => safe("none", A0, "leave it to the external alert"),
		Cause::CredentialRotated => safe(
			"escalate",
			Escalate,
			"stop calling the app and ask for the key",
		),
		Cause::PermanentDelete => safe(
			"report",
			A0,
			"report the missing recycle bin until it is set",
		),
		Cause::Unclassified => safe("report", A0, "tell the owner, with every field it read"),
	}
}

/// What healer would do about an incident with this cause, acting on `target` for `items`
/// items, in `context`.
///
/// A playbook that lands files in the library replaces none only where a preview says so.
/// One that would replace a file needs a recycle bin to stay automatic (`A2`), and the owner's
/// approval without one (`A3`). One tap from a notification is offered only for an `A2` or
/// `A3` proposal that deletes no data and is shown, by its preview, to replace no library
/// file: everything else is confirmed on the page.
#[must_use]
pub fn propose(
	cause: Cause,
	target: &IncidentKey,
	items: usize,
	context: &Context,
) -> ShadowProposal {
	let adjust = context.adjust;
	let playbook = match (cause, adjust, context.stopgap) {
		// Until a stopgap may be taken, or while none is prepared, a lasting rejection is
		// explained, not acted on.
		(Cause::RejectedByProfile, Adjust::Standard, Stopgap::Waiting | Stopgap::NoCandidate) => {
			safe(
				"explain_dead_end",
				ActionClass::A0,
				"explain which profile rules turn every release down",
			)
		}
		(Cause::RejectedByProfile, Adjust::Standard, Stopgap::NeedsApproval) => Playbook {
			class: ActionClass::A3,
			..playbook(cause)
		},
		_ => playbook(cause),
	};
	let (name, mut class, action) = match adjust {
		Adjust::Standard => (playbook.name, playbook.class, playbook.action),
		Adjust::Escalate => ("escalate", ActionClass::Escalate, playbook.action),
		Adjust::Approval => (playbook.name, ActionClass::A3, playbook.action),
		Adjust::ReportOnly => ("report", ActionClass::A0, "report it"),
	};
	let acts = adjust != Adjust::ReportOnly;
	let library = if acts {
		playbook.library
	} else {
		Library::Untouched
	};
	let previews = context.previews;
	let destination = match library {
		Library::Untouched => Destination::NoLibraryFiles,
		Library::Always => Destination::ReplacesByDesign,
		Library::May if previews.complete => Destination::Previewed {
			adds: previews.adds,
			replaces: previews.replaces,
		},
		Library::May => Destination::Unpreviewed {
			replaces: previews.replaces,
		},
	};
	// A replacement any preview shows counts, whether or not the others were previewed.
	let replaces_library_file = match library {
		Library::Untouched => false,
		Library::Always => true,
		Library::May => previews.replaces > 0,
	};
	if replaces_library_file && class <= ActionClass::A2 {
		class = if context.recycle_bin.is(true) {
			class.max(ActionClass::A2)
		} else {
			ActionClass::A3
		};
	}
	let destructive = acts && playbook.destructive;
	// One tap only for what a preview of exactly this action, for every item, shows adds
	// files and replaces none. Without a preview the owner decides on the page.
	let adds_only = matches!(
		destination,
		Destination::Previewed { adds, replaces: 0 } if adds > 0
	);
	let one_tap = matches!(class, ActionClass::A2 | ActionClass::A3) && !destructive && adds_only;
	let items_text = match items {
		0 => String::new(),
		1 => " (1 item)".to_owned(),
		count => format!(" ({count} items)"),
	};
	let library_text = library_text(destination);
	ShadowProposal {
		cause,
		playbook: name,
		class,
		summary: format!(
			"Would {action}: {}{items_text}{library_text}.",
			target.describe()
		),
		target: target.clone(),
		items,
		destructive,
		destination,
		replaces_library_file,
		one_tap,
	}
}
