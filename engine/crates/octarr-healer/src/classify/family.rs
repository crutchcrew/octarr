//! The names a classification is given in: the family of a message, the class of a rejected
//! release and what follows from it, and how far a match stands by itself.

use std::fmt;

use crate::state::Fact;

/// A family of messages: the different wordings of one thing an app says.
///
/// The first twenty are the families of the dictionary the classifier was seeded with, in its
/// order. The last two were added from the failure catalogue: a release rejected for its
/// language, and one rejected because the runtime is unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Family {
	/// The download holds an executable or another dangerous file.
	ExecutableOrDangerous,
	/// A file, a download or a release name cannot be parsed.
	Unparseable,
	/// A file is not part of the release that was grabbed, or the release came short.
	NotInRelease,
	/// The download brings nothing new: already imported, or not an upgrade.
	Redundant,
	/// The series or the movie is not one the app knows.
	UnknownSeries,
	/// The app found the title through its grab history and will not trust that match.
	MatchedById,
	/// The app took a file for a sample, or could not tell.
	Sample,
	/// The download is an archive, or holds nothing that can be imported.
	Archive,
	/// The episode has no final title yet.
	TitlePending,
	/// The environment is in the way: a path, the free space.
	Environment,
	/// A release in the queue is at least as good.
	InQueue,
	/// The download client says the transfer is stalled.
	Stalled,
	/// The release is no upgrade over what is there.
	NotAnUpgrade,
	/// The app deleted a file for good because no recycle bin is set.
	PermanentDelete,
	/// The profile does not want the quality of the release.
	QualityNotWanted,
	/// The release is smaller or larger than the profile allows.
	Size,
	/// The custom-format score of the release is below the profile's minimum.
	Score,
	/// The release is a pack, or covers other episodes than the search asked for.
	PackShape,
	/// The file on disk is at least as good.
	ExistingFile,
	/// The release has too few seeders.
	NoSeeders,
	/// The release is not in a language the profile wants.
	Language,
	/// The runtime is zero, so the size of the release cannot be judged.
	RuntimeUnknown,
}

impl Family {
	/// Every family, in the order findings are given in.
	pub const ALL: [Self; 22] = [
		Self::ExecutableOrDangerous,
		Self::Unparseable,
		Self::NotInRelease,
		Self::Redundant,
		Self::UnknownSeries,
		Self::MatchedById,
		Self::Sample,
		Self::Archive,
		Self::TitlePending,
		Self::Environment,
		Self::InQueue,
		Self::Stalled,
		Self::NotAnUpgrade,
		Self::PermanentDelete,
		Self::QualityNotWanted,
		Self::Size,
		Self::Score,
		Self::PackShape,
		Self::ExistingFile,
		Self::NoSeeders,
		Self::Language,
		Self::RuntimeUnknown,
	];

	/// The name the family is stored and shown under.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::ExecutableOrDangerous => "executable_or_dangerous",
			Self::Unparseable => "unparseable",
			Self::NotInRelease => "not_in_release",
			Self::Redundant => "redundant",
			Self::UnknownSeries => "unknown_series",
			Self::MatchedById => "matched_by_id",
			Self::Sample => "sample",
			Self::Archive => "archive",
			Self::TitlePending => "title_pending",
			Self::Environment => "environment",
			Self::InQueue => "in_queue",
			Self::Stalled => "stalled",
			Self::NotAnUpgrade => "not_an_upgrade",
			Self::PermanentDelete => "permanent_delete",
			Self::QualityNotWanted => "quality_not_wanted",
			Self::Size => "size",
			Self::Score => "score",
			Self::PackShape => "pack_shape",
			Self::ExistingFile => "existing_file",
			Self::NoSeeders => "no_seeders",
			Self::Language => "language",
			Self::RuntimeUnknown => "runtime_unknown",
		}
	}
}

impl fmt::Display for Family {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.as_str())
	}
}

/// Why an app rejected a release, as the search planner sorts it.
///
/// The first ten are the classes dead-end detection works with. The last two stand apart from
/// them: too few seeders makes a release no source at all, and an unknown runtime is a fault of
/// the metadata that says nothing about the release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RejectionClass {
	/// The profile does not want this quality.
	QualityNotWanted,
	/// Smaller than the profile's minimum size.
	BelowMinimumSize,
	/// Larger than the profile's maximum size.
	AboveMaximumSize,
	/// The custom-format score is below the profile's minimum.
	ScoreBelowMinimum,
	/// Not in a language the profile wants.
	Language,
	/// A pack, or a release for other episodes than the search asked for.
	PackShape,
	/// The app does not know which series or movie the release is.
	UnknownSeries,
	/// The app cannot parse the name of the release.
	Unparseable,
	/// A release in the queue is at least as good.
	InQueue,
	/// The file on disk is at least as good.
	ExistingFile,
	/// Too few seeders.
	NoSeeders,
	/// The runtime is zero, so the size cannot be judged.
	RuntimeUnknown,
}

impl RejectionClass {
	/// Every class.
	pub const ALL: [Self; 12] = [
		Self::QualityNotWanted,
		Self::BelowMinimumSize,
		Self::AboveMaximumSize,
		Self::ScoreBelowMinimum,
		Self::Language,
		Self::PackShape,
		Self::UnknownSeries,
		Self::Unparseable,
		Self::InQueue,
		Self::ExistingFile,
		Self::NoSeeders,
		Self::RuntimeUnknown,
	];

	/// The name the class is stored and shown under.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::QualityNotWanted => "quality_not_wanted",
			Self::BelowMinimumSize => "below_minimum_size",
			Self::AboveMaximumSize => "above_maximum_size",
			Self::ScoreBelowMinimum => "score_below_minimum",
			Self::Language => "language",
			Self::PackShape => "pack_shape",
			Self::UnknownSeries => "unknown_series",
			Self::Unparseable => "unparseable",
			Self::InQueue => "in_queue",
			Self::ExistingFile => "existing_file",
			Self::NoSeeders => "no_seeders",
			Self::RuntimeUnknown => "runtime_unknown",
		}
	}

	/// What a rejection of this class means for the item the search was for.
	///
	/// `has_file` is whether that item has a file. Only [`RejectionClass::ExistingFile`] reads
	/// it: a release the app turns down for the file on disk is no gap when the item has one,
	/// and is a gap when it has none, because then the file in the way belongs to another
	/// episode of the same pack. While the fact is unknown that class has no outlook.
	#[must_use]
	pub const fn outlook(self, has_file: Fact<bool>) -> Option<Outlook> {
		match self {
			Self::QualityNotWanted
			| Self::BelowMinimumSize
			| Self::AboveMaximumSize
			| Self::ScoreBelowMinimum
			| Self::Language => Some(Outlook::ProfileRule),
			Self::PackShape | Self::UnknownSeries | Self::Unparseable => {
				Some(Outlook::NeedsMapping)
			}
			Self::InQueue => Some(Outlook::QueueBlocked),
			Self::ExistingFile => match has_file {
				Fact::Known(true) => Some(Outlook::NotAGap),
				Fact::Known(false) => Some(Outlook::NeedsMapping),
				Fact::Unknown => None,
			},
			Self::NoSeeders => Some(Outlook::NoRelease),
			Self::RuntimeUnknown => Some(Outlook::NeedsMetadata),
		}
	}
}

impl fmt::Display for RejectionClass {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.as_str())
	}
}

/// What a rejected release leaves the search planner to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Outlook {
	/// A rule of the profile turned the release down, and will again. When every release of
	/// an item ends here the item is rejected by its profile: release night at first, a dead
	/// end later, and whether a stopgap may break the rule is for the stopgap policy.
	ProfileRule,
	/// The release may be the right one, but the app cannot take it as offered: it does not
	/// recognise it, or it comes in a shape the search did not ask for. A grab that names the
	/// episodes itself can still use it.
	NeedsMapping,
	/// Something in the queue stands in the way. Once that is dealt with, a new search may
	/// take the release.
	QueueBlocked,
	/// The item already has a file at least as good. Nothing is missing.
	NotAGap,
	/// Not a source: with this alone the search found nothing.
	NoRelease,
	/// The metadata of the item has to be put right before the release can be judged.
	NeedsMetadata,
}

/// Whether a match can stand by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Signal {
	/// The message and the facts given with it are enough to put the candidate causes forward.
	/// An empty list of causes is then an answer too: under these facts the message names none.
	Sufficient,
	/// The message supports its candidate causes and cannot establish one. Something
	/// structured has to point the same way first: the state the download client reports, or
	/// the fact about the item that was not given.
	SecondSignal,
}

#[cfg(test)]
mod tests {
	use std::collections::BTreeSet;

	use super::*;

	#[test]
	fn names_are_distinct() {
		let families: BTreeSet<&str> = Family::ALL.iter().map(|family| family.as_str()).collect();
		let classes: BTreeSet<&str> = RejectionClass::ALL
			.iter()
			.map(|class| class.as_str())
			.collect();

		assert_eq!(families.len(), Family::ALL.len());
		assert_eq!(classes.len(), RejectionClass::ALL.len());
	}

	#[test]
	fn each_class_has_the_outlook_the_planner_acts_on() {
		let known = Fact::Known;
		let cases = [
			(
				RejectionClass::QualityNotWanted,
				known(false),
				Some(Outlook::ProfileRule),
			),
			(
				RejectionClass::BelowMinimumSize,
				known(false),
				Some(Outlook::ProfileRule),
			),
			(
				RejectionClass::AboveMaximumSize,
				known(false),
				Some(Outlook::ProfileRule),
			),
			(
				RejectionClass::ScoreBelowMinimum,
				known(false),
				Some(Outlook::ProfileRule),
			),
			(
				RejectionClass::Language,
				known(false),
				Some(Outlook::ProfileRule),
			),
			(
				RejectionClass::PackShape,
				known(false),
				Some(Outlook::NeedsMapping),
			),
			(
				RejectionClass::UnknownSeries,
				known(false),
				Some(Outlook::NeedsMapping),
			),
			(
				RejectionClass::Unparseable,
				known(false),
				Some(Outlook::NeedsMapping),
			),
			(
				RejectionClass::InQueue,
				known(false),
				Some(Outlook::QueueBlocked),
			),
			(
				RejectionClass::NoSeeders,
				known(false),
				Some(Outlook::NoRelease),
			),
			(
				RejectionClass::RuntimeUnknown,
				known(false),
				Some(Outlook::NeedsMetadata),
			),
			(
				RejectionClass::ExistingFile,
				known(true),
				Some(Outlook::NotAGap),
			),
			(
				RejectionClass::ExistingFile,
				known(false),
				Some(Outlook::NeedsMapping),
			),
			(RejectionClass::ExistingFile, Fact::Unknown, None),
			// No other class reads the fact.
			(
				RejectionClass::QualityNotWanted,
				Fact::Unknown,
				Some(Outlook::ProfileRule),
			),
			(
				RejectionClass::InQueue,
				known(true),
				Some(Outlook::QueueBlocked),
			),
		];
		for (class, has_file, expected) in cases {
			assert_eq!(class.outlook(has_file), expected, "{class} {has_file:?}");
		}
	}
}
