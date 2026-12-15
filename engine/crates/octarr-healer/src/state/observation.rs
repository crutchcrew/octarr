//! What healer has observed about one item.
//!
//! These types are healer's own. Whoever reads Sonarr, Radarr, the download client and the media
//! server translates what they return into an [`ItemObservation`]; nothing here knows the shape
//! of an API response.
//!
//! Two kinds of "nothing" are kept apart throughout. [`Fact::Unknown`] means healer has not
//! looked, or could not; `Fact::Known(None)` and `Fact::Known(false)` mean it looked and the
//! answer was no. Only the second may start a budget clock or put an item in the missing set.

use std::time::Duration;

use super::time::{Timestamp, earliest};

/// How long after its cinema date a movie counts as released for the home when it has neither a
/// digital nor a physical release date.
pub const CINEMA_TO_HOME: Duration = Duration::from_hours(90 * 24);

/// Something healer either knows or has not learned yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Fact<T> {
	/// Not observed yet, or the source could not be read.
	#[default]
	Unknown,
	/// Observed.
	Known(T),
}

impl<T> Fact<T> {
	/// The value, when it is known.
	#[must_use]
	pub const fn known(&self) -> Option<&T> {
		match self {
			Self::Known(value) => Some(value),
			Self::Unknown => None,
		}
	}

	/// Whether the value has been observed at all.
	#[must_use]
	pub const fn is_known(&self) -> bool {
		matches!(self, Self::Known(_))
	}
}

impl<T: Copy + PartialEq> Fact<T> {
	/// Whether the value is known and equal to `value`. An unknown value is equal to nothing.
	#[must_use]
	pub fn is(self, value: T) -> bool {
		self == Self::Known(value)
	}
}

impl<T> Fact<Option<T>> {
	/// The thing itself, when it is known to be there.
	#[must_use]
	pub const fn present(&self) -> Option<&T> {
		match self {
			Self::Known(Some(value)) => Some(value),
			Self::Known(None) | Self::Unknown => None,
		}
	}

	/// Whether healer looked and found nothing. `false` when it has not looked.
	#[must_use]
	pub const fn is_absent(&self) -> bool {
		matches!(self, Self::Known(None))
	}
}

/// The two kinds of item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemKind {
	/// One episode of a series.
	Episode,
	/// One movie.
	Movie,
}

/// Which item an observation is about, by the ids its own app gives it.
///
/// The order groups the episodes of a series together, which a per-series report can lean on.
#[derive(
	Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum ItemKey {
	/// An episode, by the series id and the episode id.
	Episode {
		/// The id of the series the episode belongs to.
		series: u64,
		/// The id of the episode itself.
		episode: u64,
	},
	/// A movie, by its id.
	Movie {
		/// The id of the movie.
		movie: u64,
	},
}

impl ItemKey {
	/// Whether this is an episode or a movie.
	#[must_use]
	pub const fn kind(self) -> ItemKind {
		match self {
			Self::Episode { .. } => ItemKind::Episode,
			Self::Movie { .. } => ItemKind::Movie,
		}
	}
}

/// How far along its release a movie must be before it is wanted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MinimumAvailability {
	/// Wanted as soon as it is known about.
	Announced,
	/// Wanted from its cinema date.
	InCinemas,
	/// Wanted from its digital or physical release.
	Released,
}

/// The dates that say when an item is expected, with what else its app reads from them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Schedule {
	/// An episode and its air date.
	Episode {
		/// When the broadcast starts; `None` while no date is announced.
		air_date: Option<Timestamp>,
		/// The runtime Sonarr holds for the series. Sonarr lists an episode as missing only
		/// once the broadcast is over, which it takes to be this long after the air date.
		/// Healer's own due time does not wait for it.
		runtime: Fact<Duration>,
	},
	/// A movie and its release dates.
	Movie {
		/// The year in the movie's metadata, zero when it has none. Radarr lists a movie as
		/// missing only when this is above zero. Healer's own due time does not read it.
		year: Fact<i32>,
		/// The availability the owner asked for.
		minimum_availability: MinimumAvailability,
		/// The cinema date, when one is known.
		in_cinemas: Option<Timestamp>,
		/// The digital release date, when one is known.
		digital_release: Option<Timestamp>,
		/// The physical release date, when one is known.
		physical_release: Option<Timestamp>,
	},
}

impl Schedule {
	/// When the dates alone say the item is expected.
	///
	/// An episode is expected at its air date. A movie is expected according to its minimum
	/// availability:
	///
	/// - `Announced`: from the start, whatever its dates;
	/// - `InCinemas`: at the cinema date, or by the `Released` rule when it has none;
	/// - `Released`: at the earlier of the digital and the physical release; with neither,
	///   [`CINEMA_TO_HOME`] after the cinema date.
	///
	/// With no usable date the answer is [`Scheduled::Unknown`], and the item waits for a release
	/// to be seen.
	#[must_use]
	pub fn scheduled(&self) -> Scheduled {
		let date = match *self {
			Self::Episode { air_date, .. } => air_date,
			Self::Movie {
				year: _,
				minimum_availability,
				in_cinemas,
				digital_release,
				physical_release,
			} => {
				let home = earliest(digital_release, physical_release)
					.or_else(|| in_cinemas.map(|at| at.saturating_add(CINEMA_TO_HOME)));
				match minimum_availability {
					MinimumAvailability::Announced => return Scheduled::Always,
					MinimumAvailability::InCinemas => in_cinemas.or(home),
					MinimumAvailability::Released => home,
				}
			}
		};
		date.map_or(Scheduled::Unknown, Scheduled::At)
	}
}

/// When an item is expected, going by its dates alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scheduled {
	/// No date says.
	Unknown,
	/// It has been expected all along and no date applies.
	Always,
	/// It is expected from this time on.
	At(Timestamp),
}

impl Scheduled {
	/// Whether the expected time has come. The instant itself counts.
	#[must_use]
	pub fn reached(self, now: Timestamp) -> bool {
		match self {
			Self::Unknown => false,
			Self::Always => true,
			Self::At(at) => at <= now,
		}
	}

	/// The expected time, when there is one.
	#[must_use]
	pub const fn at(self) -> Option<Timestamp> {
		match self {
			Self::At(at) => Some(at),
			Self::Unknown | Self::Always => None,
		}
	}
}

/// Whether a file is what the quality profile asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileQuality {
	/// The profile accepts it.
	MeetsProfile,
	/// It is below anything the profile accepts.
	BelowProfile,
}

/// The file an item has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct FileObservation {
	/// When healer first saw the item with this file.
	pub first_seen_at: Option<Timestamp>,
	/// How the file stands against the quality profile.
	pub quality: Fact<FileQuality>,
	/// Whether a better file is wanted: the profile's cutoff is not met, or healer has marked
	/// the file for replacement.
	pub upgrade_wanted: Fact<bool>,
}

/// The status of a queue row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QueueStatus {
	/// Waiting in the download client.
	Queued,
	/// Paused in the download client.
	Paused,
	/// Being downloaded.
	Downloading,
	/// The download client reports it complete.
	Completed,
	/// Held back by a delay before it is sent to the client.
	Delayed,
	/// The download client cannot be reached.
	ClientUnavailable,
	/// The row carries a warning.
	Warning,
	/// The download failed.
	Failed,
}

/// The health the app assigns to a download it tracks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrackedStatus {
	/// Nothing wrong.
	Ok,
	/// Something needs attention.
	Warning,
	/// Something failed.
	Error,
}

/// How far the app has taken a download it tracks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrackedState {
	/// Still downloading.
	Downloading,
	/// Finished and waiting to be imported.
	ImportPending,
	/// Finished, and the import cannot go ahead.
	ImportBlocked,
	/// Being imported.
	Importing,
	/// Imported.
	Imported,
	/// Failed, and about to be handled as failed.
	FailedPending,
	/// Failed.
	Failed,
	/// Left alone at the owner's request.
	Ignored,
}

/// The queue row for an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct QueueObservation {
	/// When healer first saw the row.
	pub first_seen_at: Option<Timestamp>,
	/// The row's status.
	pub status: Fact<QueueStatus>,
	/// The health of the tracked download.
	pub tracked_status: Fact<TrackedStatus>,
	/// How far the tracked download has come.
	pub tracked_state: Fact<TrackedState>,
	/// Whether the download's metadata has arrived.
	pub has_metadata: Fact<bool>,
}

/// The state of a transfer, the same for every download client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransferState {
	/// Active and still fetching its metadata.
	FetchingMetadata,
	/// Waiting for a slot.
	Queued,
	/// Receiving data.
	Downloading,
	/// Active and receiving nothing.
	Stalled,
	/// Paused.
	Paused,
	/// Checking data it already has.
	Checking,
	/// Everything is downloaded.
	Completed,
	/// The client reports an error.
	Error,
	/// Files the client expects are gone.
	MissingFiles,
}

/// How much of a transfer is downloaded, in thousandths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Progress(u16);

impl Progress {
	/// Nothing downloaded.
	pub const NONE: Self = Self(0);
	/// Everything downloaded.
	pub const COMPLETE: Self = Self(1000);

	/// Progress from thousandths. Anything above a thousand is complete.
	#[must_use]
	pub const fn from_permille(permille: u16) -> Self {
		if permille > 1000 {
			Self::COMPLETE
		} else {
			Self(permille)
		}
	}

	/// Progress from a count done out of a total, bytes for instance.
	///
	/// A transfer one byte short is not complete: the result is rounded down and only reaches
	/// [`Progress::COMPLETE`] when `done` reaches `total`. A total of zero is no progress.
	#[must_use]
	pub fn from_parts(done: u64, total: u64) -> Self {
		if total == 0 {
			return Self::NONE;
		}
		if done >= total {
			return Self::COMPLETE;
		}
		let permille = u128::from(done) * 1000 / u128::from(total);
		Self(u16::try_from(permille).unwrap_or(999).min(999))
	}

	/// The progress in thousandths, from 0 to 1000.
	#[must_use]
	pub const fn permille(self) -> u16 {
		self.0
	}

	/// Whether everything is downloaded.
	#[must_use]
	pub const fn is_complete(self) -> bool {
		self.0 >= 1000
	}

	/// Whether anything is downloaded.
	#[must_use]
	pub const fn has_started(self) -> bool {
		self.0 > 0
	}
}

/// The transfer that carries an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct TransferObservation {
	/// When healer first saw the transfer.
	pub first_seen_at: Option<Timestamp>,
	/// The transfer's state.
	pub state: Fact<TransferState>,
	/// When healer first saw the transfer in its current state.
	pub state_since: Option<Timestamp>,
	/// How much is downloaded.
	pub progress: Fact<Progress>,
	/// How many seeds the client is connected to, which can be far fewer than are advertised.
	pub connected_seeds: Fact<u32>,
	/// When healer last saw the progress move.
	pub last_progress_at: Option<Timestamp>,
	/// When healer first saw the transfer both making no progress and connected to no seed, in
	/// the spell that still lasts. Whoever fills this in clears it as soon as progress is made
	/// or a seed connects, and sets it again when the two next hold together. `None` while they
	/// do not, or when the start of the spell was not seen.
	pub starved_since: Option<Timestamp>,
}

/// A search that has started and not finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct RunningSearch {
	/// When the search started.
	pub started_at: Option<Timestamp>,
}

/// How a finished search ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SearchOutcome {
	/// No release was found.
	NothingFound,
	/// Releases were found and the profile rejected every one.
	OnlyRejected,
	/// A release was grabbed.
	Grabbed,
}

/// The last search for an item that finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SearchObservation {
	/// When the search finished.
	pub finished_at: Timestamp,
	/// How it ended.
	pub outcome: SearchOutcome,
	/// How many searches in a row, this one included, ended without a grab. Zero after a grab.
	/// The backlog back-off steps on this count.
	pub fruitless: u32,
	/// How many searches in a row, this one included, ended with this same outcome. The
	/// release-night ladder steps on this count, so searches that found nothing before the
	/// first rejected release do not use up its short steps.
	pub outcome_run: u32,
	/// When the first search of the unbroken run with this same outcome finished. It is what
	/// lets a lasting rejection be dated from its start rather than from the latest search.
	pub outcome_since: Option<Timestamp>,
}

/// The media server lists the item under the same provider id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Listing {
	/// When healer first saw the item listed.
	pub first_seen_at: Option<Timestamp>,
}

/// Whether a check passed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CheckResult {
	/// The file is as it should be.
	Passed,
	/// It is not.
	Failed,
}

/// The result of a check on the item's file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Check {
	/// How the check ended.
	pub result: CheckResult,
	/// When it was made.
	pub at: Option<Timestamp>,
}

impl Check {
	/// A check that passed at `at`.
	#[must_use]
	pub const fn passed(at: Option<Timestamp>) -> Self {
		Self {
			result: CheckResult::Passed,
			at,
		}
	}

	/// A check that failed at `at`.
	#[must_use]
	pub const fn failed(at: Option<Timestamp>) -> Self {
		Self {
			result: CheckResult::Failed,
			at,
		}
	}
}

/// What the owner, or an approval that is still open, says about an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct OwnerFlags {
	/// An approval for the item is pending.
	pub held: bool,
	/// The owner has taken the item out of healer's hands.
	pub excluded: bool,
}

/// Everything healer has observed about one episode or movie.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ItemObservation {
	/// Which item this is.
	pub key: ItemKey,
	/// Whether the item itself is monitored: the episode, or the movie. The episodes of an
	/// unmonitored season arrive with `false` here, and so are not items.
	pub monitored: Fact<bool>,
	/// For an episode, whether its series is monitored. An episode counts as monitored only
	/// when its series is too. A movie has no series, and this is not read for one.
	pub series_monitored: Fact<bool>,
	/// The dates that say when the item is expected.
	pub schedule: Schedule,
	/// When any release for the item was first seen, in a search, a feed or anywhere else.
	/// `None` while none has been.
	pub first_release_seen_at: Option<Timestamp>,
	/// The item's file.
	pub file: Fact<Option<FileObservation>>,
	/// The item's queue row.
	pub queue: Fact<Option<QueueObservation>>,
	/// The transfer that carries the item.
	pub transfer: Fact<Option<TransferObservation>>,
	/// A search for the item that is running now.
	pub running_search: Fact<Option<RunningSearch>>,
	/// The last search for the item that finished.
	pub last_search: Fact<Option<SearchObservation>>,
	/// The item's listing in the media server.
	pub media_server: Fact<Option<Listing>>,
	/// The check of the file's own content.
	pub file_check: Fact<Check>,
	/// The check that the file has subtitles the owner can read.
	pub subtitle_check: Fact<Check>,
	/// The owner's flags.
	pub owner: OwnerFlags,
}

impl ItemObservation {
	/// An observation that knows nothing yet beyond which item it is and its dates.
	#[must_use]
	pub fn new(key: ItemKey, schedule: Schedule) -> Self {
		Self {
			key,
			monitored: Fact::Unknown,
			series_monitored: Fact::Unknown,
			schedule,
			first_release_seen_at: None,
			file: Fact::Unknown,
			queue: Fact::Unknown,
			transfer: Fact::Unknown,
			running_search: Fact::Unknown,
			last_search: Fact::Unknown,
			media_server: Fact::Unknown,
			file_check: Fact::Unknown,
			subtitle_check: Fact::Unknown,
			owner: OwnerFlags::default(),
		}
	}

	/// Whether the item is monitored in full: itself and, for an episode, its series.
	///
	/// Known to be false as soon as one of the flags is; known to be true only when every flag
	/// that applies is.
	#[must_use]
	pub fn monitoring(&self) -> Fact<bool> {
		let series = match self.schedule {
			Schedule::Episode { .. } => self.series_monitored,
			Schedule::Movie { .. } => Fact::Known(true),
		};
		match (self.monitored, series) {
			(Fact::Known(false), _) | (_, Fact::Known(false)) => Fact::Known(false),
			(Fact::Known(true), Fact::Known(true)) => Fact::Known(true),
			_ => Fact::Unknown,
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	const DAY: Duration = Duration::from_hours(24);

	fn at(days: u64) -> Timestamp {
		Timestamp::from_unix_seconds(1_750_000_000)
			.saturating_add(DAY * u32::try_from(days).unwrap_or(0))
	}

	fn movie(
		minimum_availability: MinimumAvailability,
		in_cinemas: Option<Timestamp>,
		digital_release: Option<Timestamp>,
		physical_release: Option<Timestamp>,
	) -> Schedule {
		Schedule::Movie {
			year: Fact::Known(2025),
			minimum_availability,
			in_cinemas,
			digital_release,
			physical_release,
		}
	}

	#[test]
	fn an_item_is_monitored_only_when_every_flag_that_applies_is() {
		let key = ItemKey::Episode {
			series: 1,
			episode: 101,
		};
		let episode = Schedule::Episode {
			air_date: None,
			runtime: Fact::Unknown,
		};
		let film = movie(MinimumAvailability::Announced, None, None, None);
		let yes = Fact::Known(true);
		let no = Fact::Known(false);
		let cases = [
			("both monitored", episode, yes, yes, yes),
			("the episode is not", episode, no, yes, no),
			("the series is not", episode, yes, no, no),
			(
				"the series is not, the episode unread",
				episode,
				Fact::Unknown,
				no,
				no,
			),
			(
				"the series unread",
				episode,
				yes,
				Fact::Unknown,
				Fact::Unknown,
			),
			(
				"the episode unread",
				episode,
				Fact::Unknown,
				yes,
				Fact::Unknown,
			),
			("a movie has no series", film, yes, no, yes),
			("a movie, series unread", film, yes, Fact::Unknown, yes),
			("an unmonitored movie", film, no, yes, no),
		];

		for (label, schedule, monitored, series_monitored, expected) in cases {
			let observation = ItemObservation {
				monitored,
				series_monitored,
				..ItemObservation::new(key, schedule)
			};

			assert_eq!(observation.monitoring(), expected, "{label}");
		}
	}

	#[test]
	fn an_unknown_fact_is_neither_true_nor_false() {
		let unknown: Fact<bool> = Fact::Unknown;

		assert!(!unknown.is(true));
		assert!(!unknown.is(false));
		assert!(Fact::Known(false).is(false));
		assert!(!unknown.is_known());
	}

	#[test]
	fn absent_is_not_the_same_as_not_looked() {
		let not_looked: Fact<Option<Listing>> = Fact::Unknown;
		let looked: Fact<Option<Listing>> = Fact::Known(None);
		let found = Fact::Known(Some(Listing::default()));

		assert!(!not_looked.is_absent());
		assert!(looked.is_absent());
		assert!(!found.is_absent());
		assert_eq!(not_looked.present(), None);
		assert_eq!(looked.present(), None);
		assert_eq!(found.present(), Some(&Listing::default()));
	}

	#[test]
	fn an_episode_is_scheduled_at_its_air_date() {
		let cases = [
			(Some(at(3)), Scheduled::At(at(3))),
			(None, Scheduled::Unknown),
		];

		for (air_date, expected) in cases {
			// The runtime is for Sonarr's list and does not move healer's own date.
			let runtime = Fact::Known(Duration::from_mins(45));
			assert_eq!(
				Schedule::Episode { air_date, runtime }.scheduled(),
				expected
			);
		}
	}

	#[test]
	fn a_movie_is_scheduled_by_its_minimum_availability() {
		use MinimumAvailability::{Announced, InCinemas, Released};
		let cases = [
			(
				"announced ignores dates",
				movie(Announced, Some(at(9)), None, None),
				Scheduled::Always,
			),
			(
				"announced needs no date",
				movie(Announced, None, None, None),
				Scheduled::Always,
			),
			(
				"cinema date",
				movie(InCinemas, Some(at(1)), Some(at(5)), None),
				Scheduled::At(at(1)),
			),
			(
				"no cinema date",
				movie(InCinemas, None, Some(at(5)), Some(at(7))),
				Scheduled::At(at(5)),
			),
			(
				"cinemas, no date at all",
				movie(InCinemas, None, None, None),
				Scheduled::Unknown,
			),
			(
				"earlier of two",
				movie(Released, Some(at(1)), Some(at(8)), Some(at(6))),
				Scheduled::At(at(6)),
			),
			(
				"digital only",
				movie(Released, None, Some(at(8)), None),
				Scheduled::At(at(8)),
			),
			(
				"physical only",
				movie(Released, None, None, Some(at(4))),
				Scheduled::At(at(4)),
			),
			(
				"cinema plus the window",
				movie(Released, Some(at(1)), None, None),
				Scheduled::At(at(91)),
			),
			(
				"released, no date at all",
				movie(Released, None, None, None),
				Scheduled::Unknown,
			),
		];

		for (label, schedule, expected) in cases {
			assert_eq!(schedule.scheduled(), expected, "{label}");
		}
	}

	#[test]
	fn a_scheduled_time_is_reached_at_the_instant_itself() {
		let now = at(2);

		assert!(Scheduled::At(now).reached(now));
		assert!(!Scheduled::At(now.saturating_add(Duration::from_secs(1))).reached(now));
		assert!(Scheduled::Always.reached(now));
		assert!(!Scheduled::Unknown.reached(now));
	}

	#[test]
	fn progress_is_complete_only_when_everything_is_there() {
		let cases = [
			(0, 0, 0),
			(0, 700, 0),
			(350, 700, 500),
			(699, 700, 998),
			(u64::MAX - 1, u64::MAX, 999),
			(700, 700, 1000),
			(900, 700, 1000),
		];

		for (done, total, permille) in cases {
			assert_eq!(
				Progress::from_parts(done, total).permille(),
				permille,
				"{done} of {total}"
			);
		}
		assert!(Progress::from_permille(5000).is_complete());
		assert!(!Progress::from_permille(999).is_complete());
		assert!(!Progress::NONE.has_started());
	}

	#[test]
	fn a_key_knows_its_kind() {
		assert_eq!(
			ItemKey::Episode {
				series: 1,
				episode: 2
			}
			.kind(),
			ItemKind::Episode
		);
		assert_eq!(ItemKey::Movie { movie: 3 }.kind(), ItemKind::Movie);
	}
}
