//! The state of a tracked item, its flags, and what [`derive`](super::derive()) says about it.

use std::fmt;

use super::time::Timestamp;

/// Where an item stands on its way from wanted to playable.
///
/// The main line runs `not_due`, `wanted`, `searching`, `grabbed`, `downloading`, `downloaded`,
/// `imported`, `visible`, `complete`. The other five are side states: each names the way an item
/// is stuck at one step of the main line, and [`ItemState::main_line`] says which step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemState {
	/// Its dates say it is not expected yet, and no release for it has been seen.
	NotDue,
	/// Due, without a file, and nothing is on its way.
	Wanted,
	/// A search for it is running.
	Searching,
	/// Side state of `searching`: the last search found no release.
	NoRelease,
	/// Side state of `searching`: releases exist and the profile rejects every one.
	RejectedByProfile,
	/// A release is with the download client and has not started.
	Grabbed,
	/// Side state of `grabbed`: the transfer has no metadata yet.
	NoMetadata,
	/// The transfer is under way.
	Downloading,
	/// Side state of `downloading`: the transfer receives nothing and has no seed connected.
	Stalled,
	/// The transfer has finished and the file is not imported yet.
	Downloaded,
	/// Side state of `downloaded`: the import cannot go ahead.
	ImportBlocked,
	/// The item has a file.
	Imported,
	/// The media server lists the item under the same provider id.
	Visible,
	/// Visible, and the file has passed both its file check and its subtitle check.
	Complete,
}

impl ItemState {
	/// Every state, the main line in order with each side state after the step it belongs to.
	pub const ALL: [Self; 14] = [
		Self::NotDue,
		Self::Wanted,
		Self::Searching,
		Self::NoRelease,
		Self::RejectedByProfile,
		Self::Grabbed,
		Self::NoMetadata,
		Self::Downloading,
		Self::Stalled,
		Self::Downloaded,
		Self::ImportBlocked,
		Self::Imported,
		Self::Visible,
		Self::Complete,
	];

	/// The name the state is stored and shown under.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::NotDue => "not_due",
			Self::Wanted => "wanted",
			Self::Searching => "searching",
			Self::NoRelease => "no_release",
			Self::RejectedByProfile => "rejected_by_profile",
			Self::Grabbed => "grabbed",
			Self::NoMetadata => "no_metadata",
			Self::Downloading => "downloading",
			Self::Stalled => "stalled",
			Self::Downloaded => "downloaded",
			Self::ImportBlocked => "import_blocked",
			Self::Imported => "imported",
			Self::Visible => "visible",
			Self::Complete => "complete",
		}
	}

	/// The step of the main line this state is, or is a side state of.
	#[must_use]
	pub const fn main_line(self) -> Self {
		match self {
			Self::NoRelease | Self::RejectedByProfile => Self::Searching,
			Self::NoMetadata => Self::Grabbed,
			Self::Stalled => Self::Downloading,
			Self::ImportBlocked => Self::Downloaded,
			main => main,
		}
	}

	/// Whether this is one of the five side states.
	#[must_use]
	pub const fn is_side_state(self) -> bool {
		matches!(
			self,
			Self::NoRelease
				| Self::RejectedByProfile
				| Self::NoMetadata
				| Self::Stalled
				| Self::ImportBlocked
		)
	}

	/// Whether an item in this state has a file.
	#[must_use]
	pub const fn has_file(self) -> bool {
		matches!(self, Self::Imported | Self::Visible | Self::Complete)
	}
}

impl fmt::Display for ItemState {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.as_str())
	}
}

/// The flags an item carries beside its state.
///
/// A small set: combine flags with [`Flags::with`] and test them with [`Flags::contains`] or the
/// named accessors.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Flags(u8);

impl Flags {
	/// No flag.
	pub const NONE: Self = Self(0);
	/// The file the item has is below what the profile accepts.
	pub const STOPGAP: Self = Self(1);
	/// A better file than the one in place is wanted.
	pub const UPGRADE_WANTED: Self = Self(1 << 1);
	/// An approval for the item is pending.
	pub const HELD: Self = Self(1 << 2);
	/// The owner has taken the item out of healer's hands.
	pub const EXCLUDED: Self = Self(1 << 3);

	const NAMES: [(Self, &'static str); 4] = [
		(Self::STOPGAP, "stopgap"),
		(Self::UPGRADE_WANTED, "upgrade_wanted"),
		(Self::HELD, "held"),
		(Self::EXCLUDED, "excluded"),
	];

	/// These flags and those of `other`.
	#[must_use]
	pub const fn with(self, other: Self) -> Self {
		Self(self.0 | other.0)
	}

	/// These flags, and those of `other` when `on` is true.
	#[must_use]
	pub const fn with_if(self, other: Self, on: bool) -> Self {
		if on { self.with(other) } else { self }
	}

	/// Whether every flag of `other` is set.
	#[must_use]
	pub const fn contains(self, other: Self) -> bool {
		self.0 & other.0 == other.0
	}

	/// Whether no flag is set.
	#[must_use]
	pub const fn is_empty(self) -> bool {
		self.0 == 0
	}

	/// Whether the file the item has is below what the profile accepts.
	#[must_use]
	pub const fn stopgap(self) -> bool {
		self.contains(Self::STOPGAP)
	}

	/// Whether a better file than the one in place is wanted.
	#[must_use]
	pub const fn upgrade_wanted(self) -> bool {
		self.contains(Self::UPGRADE_WANTED)
	}

	/// Whether an approval for the item is pending.
	#[must_use]
	pub const fn held(self) -> bool {
		self.contains(Self::HELD)
	}

	/// Whether the owner has taken the item out of healer's hands.
	#[must_use]
	pub const fn excluded(self) -> bool {
		self.contains(Self::EXCLUDED)
	}

	/// The names of the flags that are set, in a fixed order.
	pub fn names(self) -> impl Iterator<Item = &'static str> {
		Self::NAMES
			.into_iter()
			.filter(move |(flag, _)| self.contains(*flag))
			.map(|(_, name)| name)
	}
}

impl fmt::Debug for Flags {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_set().entries(self.names()).finish()
	}
}

/// The budget clock that runs for an item: which row of the budget table applies, and for the
/// rows that do not count from the moment the state was entered, the observation they count from.
///
/// [`derive`](super::derive()) picks the clock; [`Budgets::assess`](super::Budgets::assess) turns
/// it into a deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Clock {
	/// No budget runs: the state has none, or a fact the budget depends on is not known yet.
	None,
	/// Wanted, with no search on record. Counts from the due time, so an item that was already
	/// due when it was first seen gets no fresh budget. Only an item with no due time counts
	/// from the entry into the state.
	FirstSearch,
	/// Searched before and due for another search at the backlog pace.
	BacklogSearch {
		/// When the last search finished.
		last_search_at: Timestamp,
		/// How many searches in a row ended without a grab.
		fruitless: u32,
	},
	/// Newly due with only releases the profile rejects: due for another search on the
	/// release-night ladder.
	ReleaseNight {
		/// When the last search finished.
		last_search_at: Timestamp,
		/// How many searches in a row found only releases the profile rejects.
		rejected: u32,
	},
	/// An active transfer without metadata. Counts from the entry into the state.
	Metadata,
	/// A transfer that receives nothing and has no seed connected. Counts from the entry into
	/// the state, which is the first sight of the two holding together.
	Stalled,
	/// A finished transfer that is not imported.
	Import {
		/// When the transfer finished, if the observations tell. Otherwise the clock counts
		/// from the entry into the state.
		finished_at: Option<Timestamp>,
	},
	/// A file the media server does not list. Counts from the entry into the state.
	MediaServer,
	/// A listed file whose checks are not all passed. Counts from the entry into the state.
	Checks {
		/// The file check has not passed.
		file_check: bool,
		/// The subtitle check has not passed.
		subtitles: bool,
	},
	/// Every release is rejected by the profile. Counts from the entry into the state.
	RejectedByProfile,
}

/// What one pass derives for one item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Derived {
	/// The item's state.
	pub state: ItemState,
	/// The item's flags.
	pub flags: Flags,
	/// When the item entered the state, where the observation times tell. `None` leaves it to
	/// the caller, who knows when it first observed the item in this state.
	pub entered_at: Option<Timestamp>,
	/// A time the state cannot have been entered before, for where `entered_at` is `None`.
	/// What the caller first observed as this state can be older than the condition the budget
	/// is about: a stalled transfer that has made progress since, or a row that reported
	/// missing metadata before any transfer was seen fetching it. The budget then counts from
	/// the later of this time and the caller's first observation. `None` when nothing limits
	/// it.
	pub not_before: Option<Timestamp>,
	/// When the item became, or will become, due: the earliest of its scheduled date and the
	/// first sighting of a release, a queue row, a transfer or a file for it. `None` when no
	/// time says, which includes a movie that is wanted from its announcement.
	pub due_at: Option<Timestamp>,
	/// The budget clock that runs for the item.
	pub clock: Clock,
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn every_state_has_its_own_name() {
		let mut names: Vec<&str> = ItemState::ALL.iter().map(|state| state.as_str()).collect();
		names.sort_unstable();
		names.dedup();

		assert_eq!(names.len(), ItemState::ALL.len());
		assert_eq!(
			ItemState::RejectedByProfile.to_string(),
			"rejected_by_profile"
		);
	}

	#[test]
	fn side_states_hang_off_the_main_line() {
		let cases = [
			(ItemState::NoRelease, ItemState::Searching),
			(ItemState::RejectedByProfile, ItemState::Searching),
			(ItemState::NoMetadata, ItemState::Grabbed),
			(ItemState::Stalled, ItemState::Downloading),
			(ItemState::ImportBlocked, ItemState::Downloaded),
		];

		for (side, main) in cases {
			assert!(side.is_side_state(), "{side}");
			assert_eq!(side.main_line(), main, "{side}");
		}
		let main_line = ItemState::ALL.iter().filter(|state| !state.is_side_state());
		assert_eq!(main_line.clone().count(), 9);
		for state in main_line {
			assert_eq!(state.main_line(), *state);
		}
	}

	#[test]
	fn only_the_last_three_states_have_a_file() {
		let with_file: Vec<ItemState> = ItemState::ALL
			.into_iter()
			.filter(|state| state.has_file())
			.collect();

		assert_eq!(
			with_file,
			[ItemState::Imported, ItemState::Visible, ItemState::Complete]
		);
	}

	#[test]
	fn flags_combine_and_report_themselves() {
		let flags = Flags::NONE
			.with(Flags::STOPGAP)
			.with_if(Flags::HELD, true)
			.with_if(Flags::EXCLUDED, false);

		assert!(flags.stopgap());
		assert!(flags.held());
		assert!(!flags.excluded());
		assert!(!flags.upgrade_wanted());
		assert!(flags.contains(Flags::STOPGAP.with(Flags::HELD)));
		assert!(!flags.contains(Flags::STOPGAP.with(Flags::EXCLUDED)));
		assert!(Flags::default().is_empty());
		assert_eq!(format!("{flags:?}"), r#"{"stopgap", "held"}"#);
	}
}
