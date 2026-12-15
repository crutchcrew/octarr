//! The failure catalogue: every cause healer can name.
//!
//! A [`Cause`] is the reason an item is not playable yet, or the reason something around it is
//! wrong. Each has an id (`F-S1`, `F-I2`, …) that is stored, shown and used in metric labels, an
//! [`Area`] of the pipeline it belongs to, and a one-line description. The ids are stable: a
//! cause keeps its id for good, and a new cause takes the next free number of its area.
//!
//! This is the one cause type of the crate. Detectors, the budget table and the message
//! classifier all point at it.
//!
//! ```
//! use octarr_healer::cause::{Area, Cause, Detection};
//!
//! let cause: Cause = "F-I5".parse()?;
//! assert_eq!(cause, Cause::RedundantDownload);
//! assert_eq!(cause.area(), Area::Import);
//! assert_eq!(cause.detection(), Some(Detection::Read));
//! assert_eq!(cause.to_string(), "F-I5");
//!
//! assert!("F-I99".parse::<Cause>().is_err());
//! # Ok::<(), octarr_healer::cause::UnknownCause>(())
//! ```

use std::fmt;
use std::str::FromStr;

/// The part of the pipeline a cause belongs to.
///
/// The letter of a cause id names its area: `F-S…` is search, `F-I…` is import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Area {
	/// `F-R…`: the request app, and what is monitored because of it.
	Requests,
	/// `F-M…`: what the metadata source says about a series, an episode or a movie.
	Metadata,
	/// `F-S…`: searching, and the indexers a search goes through.
	Search,
	/// `F-D…`: whether the quality profile takes a release.
	ReleaseDecision,
	/// `F-Q…`: the download client, its queue and its network.
	DownloadClient,
	/// `F-I…`: getting a finished download into the library.
	Import,
	/// `F-L…`: the library on disk and in the media server.
	Library,
	/// `F-C…` and `F-X…`: configuration, the apps as a platform, and healer itself.
	Platform,
}

impl Area {
	/// Every area, in the order of the catalogue.
	pub const ALL: [Self; 8] = [
		Self::Requests,
		Self::Metadata,
		Self::Search,
		Self::ReleaseDecision,
		Self::DownloadClient,
		Self::Import,
		Self::Library,
		Self::Platform,
	];

	/// The name the area is stored and shown under.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Requests => "requests",
			Self::Metadata => "metadata",
			Self::Search => "search",
			Self::ReleaseDecision => "release_decision",
			Self::DownloadClient => "download_client",
			Self::Import => "import",
			Self::Library => "library",
			Self::Platform => "platform",
		}
	}
}

impl fmt::Display for Area {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.as_str())
	}
}

/// What healer has to do before it can see a cause.
///
/// No detector writes to an app. The difference that matters is whether a cause shows in what
/// the apps report anyway, or only after healer has done something first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Detection {
	/// Seen in what the apps and the disk report on their own. Reading is all it takes, so
	/// the cause can be detected in a mode that writes nothing.
	Read,
	/// Seen in the rejections of a search. No app is written to, but a search makes the
	/// indexers work and spends the search budget, so it is planned like an action and never
	/// run just to look.
	Search,
	/// Seen in healer's own record of what it did. There is nothing to find until healer has
	/// acted, so the cause cannot come up in a mode that writes nothing.
	OwnRecords,
}

/// A string that is not the id of a cause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownCause(String);

impl UnknownCause {
	/// The string that was offered as an id.
	#[must_use]
	pub fn id(&self) -> &str {
		&self.0
	}
}

impl fmt::Display for UnknownCause {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "`{}` is not a cause id of the failure catalogue", self.0)
	}
}

impl std::error::Error for UnknownCause {}

const READ: Option<Detection> = Some(Detection::Read);
const SEARCH: Option<Detection> = Some(Detection::Search);
const OWN_RECORDS: Option<Detection> = Some(Detection::OwnRecords);
/// The catalogue names no detector for the cause, or names sources of more than one kind.
const UNSTATED: Option<Detection> = None;

/// Builds [`Cause`] from one table, so the id, the area, the detection and the description of a
/// cause sit on one line and cannot drift apart.
macro_rules! catalogue {
	(
		count: $count:literal;
		$(
			$area:ident {
				$( $variant:ident = $id:literal, $detection:ident, $description:literal; )+
			}
		)+
	) => {
		/// A cause of the failure catalogue.
		///
		/// The order is the order of the catalogue: by area, then by number.
		#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
		pub enum Cause {
			$($(
				#[doc = concat!("`", $id, "`: ", $description, ".")]
				$variant,
			)+)+
		}

		impl Cause {
			/// Every cause, in the order of the catalogue.
			pub const ALL: [Self; $count] = [$($( Self::$variant, )+)+];

			/// The id of the cause in the failure catalogue, such as `F-S1`.
			#[must_use]
			pub const fn id(self) -> &'static str {
				match self {
					$($( Self::$variant => $id, )+)+
				}
			}

			/// The area of the pipeline the cause belongs to.
			#[must_use]
			pub const fn area(self) -> Area {
				match self {
					$($( Self::$variant => Area::$area, )+)+
				}
			}

			/// What the cause means, in one line without a full stop.
			#[must_use]
			pub const fn description(self) -> &'static str {
				match self {
					$($( Self::$variant => $description, )+)+
				}
			}

			/// What healer has to do before it can see the cause.
			///
			/// `None` where the catalogue names no detector (the cause is prevented by how
			/// healer works, covered by another cause, or watched from outside healer), and
			/// where it names sources of more than one kind.
			#[must_use]
			pub const fn detection(self) -> Option<Detection> {
				match self {
					$($( Self::$variant => $detection, )+)+
				}
			}

			/// The cause with this id.
			///
			/// The id has to be exact: `F-S1`, not `f-s1` and not `F-S01`.
			pub fn from_id(id: &str) -> Result<Self, UnknownCause> {
				match id {
					$($( $id => Ok(Self::$variant), )+)+
					other => Err(UnknownCause(other.to_owned())),
				}
			}
		}
	};
}

// A cause is kept by its catalogue id, which stays the same when the catalogue is reordered
impl serde::Serialize for Cause {
	fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
		serializer.serialize_str(self.id())
	}
}

impl<'de> serde::Deserialize<'de> for Cause {
	fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		let id = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;

		Self::from_id(&id).map_err(serde::de::Error::custom)
	}
}

catalogue! {
	count: 93;

	Requests {
		RequestDefaults = "F-R1", READ,
			"The request app hands new requests a profile or a folder that is not meant for them";
		RequestNotCreated = "F-R2", READ,
			"A request was accepted and the media manager never heard of it";
		AvailabilityDrift = "F-R3", READ,
			"The request app and the library disagree about what is available";
		RequestNotDue = "F-R4", READ,
			"Nothing has gone wrong: what was asked for has not come out yet";
		MediaServerUnreachable = "F-R5", READ,
			"The media server cannot be reached, so its silence says nothing about what is present";
		WrongSeriesType = "F-R6", SEARCH,
			"The series type does not match the way its releases are numbered";
		UncoveredSeasons = "F-R7", READ,
			"Whole seasons that have aired fall outside what is monitored";
	}

	Metadata {
		SeriesRemovedUpstream = "F-M1", READ,
			"The series no longer exists at the metadata source, so its entry leads nowhere";
		SameTitleDifferentShow = "F-M2", READ,
			"Two shows share a name and a release went, or would go, to the wrong one";
		TitlePending = "F-M3", READ,
			"The import is held back until the episode gets its real title";
		NumberingDiffers = "F-M4", READ,
			"The episode numbers in release names follow another order than the library's";
		AirDateWrong = "F-M5", SEARCH,
			"A release exists for an item its dates still call unaired";
		RuntimeUnknown = "F-M6", SEARCH,
			"No runtime is known, which leaves size limits with nothing to measure against";
		MetadataRefreshFailing = "F-M7", READ,
			"The media manager cannot refresh its metadata";
		NotCounted = "F-M8", READ,
			"An item nobody monitors, or a special, is absent without being wanted";
	}

	Search {
		SearchOverdue = "F-S1", READ,
			"A wanted item whose search is late";
		PackOnly = "F-S2", SEARCH,
			"No single episodes are on offer, only the whole season in one release";
		PackBeatsSingles = "F-S3", SEARCH,
			"Grabbing episode by episode would pass over a season release that is at least as good";
		SinglesOnly = "F-S4", SEARCH,
			"The season as a whole finds nothing acceptable, though its episodes do one by one";
		SearchStarvation = "F-S5", OWN_RECORDS,
			"Searches for upgrades use up the budget that missing items need";
		UnmappedRelease = "F-S6", SEARCH,
			"The media manager does not recognise a release as belonging to the title it is for";
		MultiSeasonPack = "F-S7", SEARCH,
			"What there is to grab covers more than one season in a single release";
		PackForPartialSeason = "F-S8", SEARCH,
			"A season release would fill the gap but is turned down over the episodes already held";
		IndexerUnavailable = "F-S9", READ,
			"An indexer cannot be used for now: it fails, throttles or has been suspended";
		ChallengeProxyFailing = "F-S10", READ,
			"The proxy that solves indexer challenges is failing";
		SearchStorm = "F-S11", UNSTATED,
			"A burst of searches that makes indexers shut the media manager out";
		WordMatchOnly = "F-S12", UNSTATED,
			"A release of something else that merely shares a word with the title";
		UpgradeNeverSearched = "F-S13", READ,
			"The file is below the cutoff and nothing has searched for a better one since";
		MissedReleases = "F-S14", UNSTATED,
			"Releases went by while the media manager was not watching";
		ReleaseNight = "F-S15", SEARCH,
			"The item has just become due and the profile accepts none of the releases yet";
	}

	ReleaseDecision {
		RejectedByProfile = "F-D1", SEARCH,
			"Releases exist and the profile accepts none of them";
		UnmanagedProfile = "F-D2", READ,
			"The item's quality profile is not one of those under management";
		ProfileCannotHeal = "F-D3", READ,
			"The profile has no room to move: a single quality, or no upgrade once grabbed";
		QueueBlocksGrabs = "F-D4", SEARCH,
			"Releases are turned down in favour of a queued download that is itself going nowhere";
		ForcedGrabUntracked = "F-D5", OWN_RECORDS,
			"The media manager keeps no memory that a file was taken against its profile";
		GrabLoop = "F-D6", READ,
			"One release keeps coming back: grabbed, dropped and grabbed once more";
		OriginalLanguagePenalty = "F-D7", SEARCH,
			"The release carries the original audio among other tracks and is scored as lacking it";
		MislabelledQuality = "F-D8", SEARCH,
			"The release claims a quality it does not have";
		RepackBypass = "F-D9", READ,
			"A repack or proper is taken ahead of releases that score higher";
		ProbableDub = "F-D10", SEARCH,
			"Signs in the name or the size suggest a dubbed release";
	}

	DownloadClient {
		StalledTransfer = "F-Q1", READ,
			"A transfer that receives nothing and has no seed to receive from";
		NoMetadata = "F-Q2", READ,
			"A transfer that never got its metadata";
		QueueStarvation = "F-Q3", READ,
			"The active slots of the client go to the wrong transfers";
		TransferError = "F-Q4", READ,
			"The client reports the transfer as failed or its files as gone";
		ClientNotConnectable = "F-Q5", READ,
			"Peers cannot connect in: the port the client listens on is not one that is open";
		WrongInterface = "F-Q6", READ,
			"The client's traffic leaves through a network interface it should not use";
		VpnDown = "F-Q7", READ,
			"The network the client lives in is down";
		OrphanTransfer = "F-Q8", READ,
			"A transfer that serves the library no longer and only takes up space";
		GhostQueueRow = "F-Q9", READ,
			"The media manager still lists a download the client no longer has";
		DiskPressure = "F-Q10", READ,
			"Free space is below the floor";
		SavedElsewhere = "F-Q11", READ,
			"A download lands where importing it means copying it";
		ClientRejectsAccess = "F-Q12", READ,
			"The client refuses healer's credentials";
		SlowSwarm = "F-Q13", UNSTATED,
			"The transfer works but crawls, and a release just as good would come much faster";
	}

	Import {
		NotImported = "F-I0", READ,
			"A completed transfer that the media manager has not taken into the library";
		FakePayload = "F-I1", READ,
			"The download holds an executable or other dangerous file in place of the video";
		UnparseableFiles = "F-I2", READ,
			"The media manager cannot read the file names, though a closer look can place them";
		DiscStructure = "F-I3", READ,
			"The download is a disc folder structure rather than video files";
		IncompletePack = "F-I4", READ,
			"A pack holds fewer episodes than it was grabbed for";
		RedundantDownload = "F-I5", READ,
			"A finished download that brings nothing the library lacks";
		NotInLibrary = "F-I6", READ,
			"The media manager cannot tell which of its titles a download is for";
		ManualImportNeeded = "F-I7", READ,
			"The media manager matched the download and still will not import it by itself";
		PartlyRedundantPack = "F-I8", READ,
			"Part of a pack is wanted and the rest would replace files that are as good";
		ArchiveNeedsExtraction = "F-I9", READ,
			"The video is packed inside an archive";
		MultiSeasonImport = "F-I10", READ,
			"A finished pack spans seasons and its files have to be mapped one by one";
		GrabMappedTooWide = "F-I11", OWN_RECORDS,
			"The media manager ties a forced grab to episodes it was never meant for";
		EnvironmentBlocksImport = "F-I12", READ,
			"The download is fine: the host or a setting keeps the media manager from importing it";
		ImportCopied = "F-I13", READ,
			"The imported file takes its space twice, in the library and in the downloads";
		SamplesAndExtras = "F-I14", READ,
			"Not every video in a download is the feature: some are samples or bonus material";
		MultiEpisodeFile = "F-I15", READ,
			"One file holds several episodes, or one episode is split over several files";
		PackStillDownloading = "F-I16", READ,
			"Episodes that are already complete sit unused inside a pack that is still coming in";
		DamagedFile = "F-I17", READ,
			"A pack is fine but for a single broken video in it";
	}

	Library {
		StorageMissing = "F-L1", READ,
			"The disks behind the library are not all there";
		FileMissingOnDisk = "F-L2", READ,
			"The library lists a file that the disk does not hold in full";
		NotInMediaServer = "F-L3", READ,
			"An imported file the media server does not list";
		Misidentified = "F-L4", READ,
			"The media server shows the file under the wrong title";
		LibraryOptionsDrift = "F-L5", READ,
			"The media server's library is set up differently from the declared options";
		UpgradeRemovedSidecars = "F-L6", READ,
			"Replacing a video also swept away the pictures and subtitles stored next to it";
		NoSubtitles = "F-L7", READ,
			"No subtitles the owner can read";
		WrongDefaultAudio = "F-L8", READ,
			"The file marks a dubbed track as the one to play first";
		StopgapNotUpgraded = "F-L9", OWN_RECORDS,
			"A below-profile file put in as a stopgap is still the one in place";
		UnverifiedFile = "F-L10", READ,
			"The file has not passed its file check: original audio, subtitles, full length";
	}

	Platform {
		SettingDrift = "F-C1", READ,
			"An app is configured otherwise than the declared state says";
		ProfileNotApplied = "F-C2", READ,
			"The profile in the app is not the one its definition describes";
		AppHealthIssue = "F-C3", READ,
			"A media manager or the indexer manager reports a health issue";
		AppVersionChanged = "F-C4", READ,
			"An app runs a version healer has not checked its assumptions against";
		UnknownMessage = "F-C5", READ,
			"An app said something the message dictionary has no entry for";
		DependencyUnreachable = "F-C6", READ,
			"Healer cannot talk to an app it needs";
		WebhooksSilent = "F-C7", READ,
			"The apps have gone quiet: no events arrive although things change";
		HealerDown = "F-C8", UNSTATED,
			"Healer is not doing its rounds";
		CredentialRotated = "F-C9", READ,
			"The key healer holds for an app is no longer the one the app accepts";
		PermanentDelete = "F-C10", READ,
			"Whatever the media manager deletes cannot be brought back";
		OutsideChange = "F-C11", READ,
			"An app's configuration moved and healer has no record of who moved it";
		Unclassified = "F-X0", UNSTATED,
			"An item is late and nothing in the catalogue says why";
	}
}

impl fmt::Display for Cause {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.id())
	}
}

impl FromStr for Cause {
	type Err = UnknownCause;

	fn from_str(id: &str) -> Result<Self, Self::Err> {
		Self::from_id(id)
	}
}

#[cfg(test)]
mod tests {
	use std::collections::BTreeSet;

	use proptest::prelude::*;

	use super::*;

	/// The letter each area's ids carry, and how many causes the area has.
	const AREAS: [(Area, &str, usize); 8] = [
		(Area::Requests, "F-R", 7),
		(Area::Metadata, "F-M", 8),
		(Area::Search, "F-S", 15),
		(Area::ReleaseDecision, "F-D", 10),
		(Area::DownloadClient, "F-Q", 13),
		(Area::Import, "F-I", 18),
		(Area::Library, "F-L", 10),
		(Area::Platform, "F-C", 11),
	];

	#[test]
	fn every_id_parses_back_to_its_cause() {
		for cause in Cause::ALL {
			let parsed = Cause::from_id(cause.id());
			let from_str = cause.to_string().parse::<Cause>();

			assert_eq!(parsed, Ok(cause), "{cause}");
			assert_eq!(from_str, Ok(cause), "{cause}");
		}
	}

	#[test]
	fn ids_are_unique() {
		let ids: BTreeSet<&str> = Cause::ALL.iter().map(|cause| cause.id()).collect();

		assert_eq!(ids.len(), Cause::ALL.len());
	}

	#[test]
	fn the_letter_of_an_id_names_its_area_and_the_numbers_run_without_a_gap() {
		for (area, prefix, count) in AREAS {
			let numbers: Vec<u32> = Cause::ALL
				.iter()
				.filter(|cause| cause.area() == area)
				.filter_map(|cause| cause.id().strip_prefix(prefix))
				.filter_map(|number| number.parse().ok())
				.collect();

			// Import alone counts from zero: `F-I0` is the finished download with no cause yet.
			let first = u32::from(area != Area::Import);
			let expected: Vec<u32> = (first..).take(count).collect();
			assert_eq!(numbers, expected, "{area}");
		}
	}

	#[test]
	fn the_unclassified_cause_is_the_only_one_outside_the_letter_of_its_area() {
		let outside: Vec<Cause> = Cause::ALL
			.into_iter()
			.filter(|cause| {
				AREAS.iter().all(|(area, prefix, _)| {
					*area != cause.area() || !cause.id().starts_with(prefix)
				})
			})
			.collect();

		assert_eq!(outside, [Cause::Unclassified]);
		assert_eq!(Cause::Unclassified.id(), "F-X0");
		assert_eq!(Cause::Unclassified.area(), Area::Platform);
	}

	#[test]
	fn all_is_in_the_order_of_the_catalogue() {
		let mut sorted = Cause::ALL;
		sorted.sort();
		let areas: Vec<Area> = Cause::ALL.iter().map(|cause| cause.area()).collect();
		let mut areas_sorted = areas.clone();
		areas_sorted.sort();

		assert_eq!(sorted, Cause::ALL);
		assert_eq!(areas, areas_sorted);
	}

	#[test]
	fn the_causes_the_budget_table_names_keep_their_ids() {
		let cases = [
			(Cause::SearchOverdue, "F-S1"),
			(Cause::ReleaseNight, "F-S15"),
			(Cause::StalledTransfer, "F-Q1"),
			(Cause::NoMetadata, "F-Q2"),
			(Cause::NotImported, "F-I0"),
			(Cause::NotInMediaServer, "F-L3"),
			(Cause::NoSubtitles, "F-L7"),
			(Cause::UnverifiedFile, "F-L10"),
			(Cause::RejectedByProfile, "F-D1"),
		];
		for (cause, id) in cases {
			assert_eq!(cause.id(), id);
		}
	}

	#[test]
	fn a_description_is_one_line_without_a_full_stop() {
		for cause in Cause::ALL {
			let description = cause.description();

			assert!(description.len() >= 20, "{cause}: {description}");
			assert!(!description.contains('\n'), "{cause}");
			assert!(!description.ends_with('.'), "{cause}");
			assert!(
				description.starts_with(char::is_uppercase),
				"{cause}: {description}"
			);
		}
	}

	#[test]
	fn detection_is_left_out_where_the_catalogue_names_no_single_kind() {
		let unstated: Vec<Cause> = Cause::ALL
			.into_iter()
			.filter(|cause| cause.detection().is_none())
			.collect();
		let own_records: Vec<Cause> = Cause::ALL
			.into_iter()
			.filter(|cause| cause.detection() == Some(Detection::OwnRecords))
			.collect();

		assert_eq!(
			unstated,
			[
				Cause::SearchStorm,
				Cause::WordMatchOnly,
				Cause::MissedReleases,
				Cause::SlowSwarm,
				Cause::HealerDown,
				Cause::Unclassified,
			]
		);
		assert_eq!(
			own_records,
			[
				Cause::SearchStarvation,
				Cause::ForcedGrabUntracked,
				Cause::GrabMappedTooWide,
				Cause::StopgapNotUpgraded,
			]
		);
		assert_eq!(
			Cause::RejectedByProfile.detection(),
			Some(Detection::Search)
		);
		assert_eq!(Cause::StalledTransfer.detection(), Some(Detection::Read));
	}

	#[test]
	fn an_unknown_id_is_an_error_that_names_it() {
		let cases = [
			"", "F-S0", "F-S16", "F-I18", "f-s1", "F-S01", " F-S1", "F-S1 ", "S1", "F-Z1",
		];
		for id in cases {
			let error = Cause::from_id(id);

			assert_eq!(error.as_ref().map_err(UnknownCause::id), Err(id));
			assert_eq!(
				error.map_err(|error| error.to_string()),
				Err(format!("`{id}` is not a cause id of the failure catalogue"))
			);
		}
	}

	#[test]
	fn area_names_are_distinct() {
		let names: BTreeSet<String> = Area::ALL.iter().map(ToString::to_string).collect();

		assert_eq!(names.len(), Area::ALL.len());
	}

	proptest! {
		#[test]
		fn parsing_any_string_gives_a_cause_with_that_id_or_an_error(id in ".{0,12}") {
			match Cause::from_id(&id) {
				Ok(cause) => prop_assert_eq!(cause.id(), id),
				Err(error) => prop_assert_eq!(error.id(), id),
			}
		}
	}
}
