//! Version gates for Sonarr 5 behaviour.
//!
//! [`Capabilities::typed_rejections`] and [`Capabilities::native_multi_season`] are true only
//! for Sonarr with a known major version of 5 or more. [`typed_rejection`] maps a
//! [`TypedReason`] name to a [`Rejection`] through the classifier, and returns `None` when the
//! gate is closed.

use std::str::FromStr;

use super::model::Rejection;
use crate::classify::{App, AppVersion, Facts, Message, Origin, Source, classify};

/// What the probed app can do, as far as release intelligence uses it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Capabilities {
	/// The app.
	pub app: App,
	/// The version the contract probe read, `None` before it has.
	pub version: Option<AppVersion>,
}

impl Capabilities {
	/// Whether the app sends a typed reason with every rejection.
	#[must_use]
	pub fn typed_rejections(self) -> bool {
		self.sonarr_5()
	}

	/// Whether the app imports every season of a multi-season pack it grabbed from a release
	/// search without a manual import step.
	#[must_use]
	pub fn native_multi_season(self) -> bool {
		self.sonarr_5()
	}

	/// An unprobed version has neither: the older path works on every version.
	fn sonarr_5(self) -> bool {
		self.app == App::Sonarr && self.version.is_some_and(|version| version.major >= 5)
	}
}

/// The typed rejection reasons of Sonarr 5 that release intelligence reads, by the names the
/// app sends. What each means comes from the classifier's dictionary, so the two never differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TypedReason {
	QualityNotWanted,
	BelowMinimumSize,
	AboveMaximumSize,
	CustomFormatMinimumScore,
	WantedLanguage,
	FullSeason,
	MultiSeason,
	WrongSeason,
	UnknownSeries,
	UnableToParse,
	QueueHigherPreference,
	QueueCustomFormatScore,
	QueueHigherRevision,
	QueueCutoffMet,
	QueueCustomFormatCutoffMet,
	QueueCustomFormatScoreIncrement,
	QueueUpgradesNotAllowed,
	DiskHigherPreference,
	DiskCustomFormatScore,
	DiskHigherRevision,
	DiskCutoffMet,
	DiskCustomFormatCutoffMet,
	DiskCustomFormatScoreIncrement,
	DiskUpgradesNotAllowed,
	DiskNotUpgrade,
	QualityUpgradesDisabled,
	MinimumSeeders,
	UnknownRuntime,
}

impl TypedReason {
	/// Every reason, in the order above.
	pub const ALL: [Self; 28] = [
		Self::QualityNotWanted,
		Self::BelowMinimumSize,
		Self::AboveMaximumSize,
		Self::CustomFormatMinimumScore,
		Self::WantedLanguage,
		Self::FullSeason,
		Self::MultiSeason,
		Self::WrongSeason,
		Self::UnknownSeries,
		Self::UnableToParse,
		Self::QueueHigherPreference,
		Self::QueueCustomFormatScore,
		Self::QueueHigherRevision,
		Self::QueueCutoffMet,
		Self::QueueCustomFormatCutoffMet,
		Self::QueueCustomFormatScoreIncrement,
		Self::QueueUpgradesNotAllowed,
		Self::DiskHigherPreference,
		Self::DiskCustomFormatScore,
		Self::DiskHigherRevision,
		Self::DiskCutoffMet,
		Self::DiskCustomFormatCutoffMet,
		Self::DiskCustomFormatScoreIncrement,
		Self::DiskUpgradesNotAllowed,
		Self::DiskNotUpgrade,
		Self::QualityUpgradesDisabled,
		Self::MinimumSeeders,
		Self::UnknownRuntime,
	];

	/// The name the app sends.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::QualityNotWanted => "QualityNotWanted",
			Self::BelowMinimumSize => "BelowMinimumSize",
			Self::AboveMaximumSize => "AboveMaximumSize",
			Self::CustomFormatMinimumScore => "CustomFormatMinimumScore",
			Self::WantedLanguage => "WantedLanguage",
			Self::FullSeason => "FullSeason",
			Self::MultiSeason => "MultiSeason",
			Self::WrongSeason => "WrongSeason",
			Self::UnknownSeries => "UnknownSeries",
			Self::UnableToParse => "UnableToParse",
			Self::QueueHigherPreference => "QueueHigherPreference",
			Self::QueueCustomFormatScore => "QueueCustomFormatScore",
			Self::QueueHigherRevision => "QueueHigherRevision",
			Self::QueueCutoffMet => "QueueCutoffMet",
			Self::QueueCustomFormatCutoffMet => "QueueCustomFormatCutoffMet",
			Self::QueueCustomFormatScoreIncrement => "QueueCustomFormatScoreIncrement",
			Self::QueueUpgradesNotAllowed => "QueueUpgradesNotAllowed",
			Self::DiskHigherPreference => "DiskHigherPreference",
			Self::DiskCustomFormatScore => "DiskCustomFormatScore",
			Self::DiskHigherRevision => "DiskHigherRevision",
			Self::DiskCutoffMet => "DiskCutoffMet",
			Self::DiskCustomFormatCutoffMet => "DiskCustomFormatCutoffMet",
			Self::DiskCustomFormatScoreIncrement => "DiskCustomFormatScoreIncrement",
			Self::DiskUpgradesNotAllowed => "DiskUpgradesNotAllowed",
			Self::DiskNotUpgrade => "DiskNotUpgrade",
			Self::QualityUpgradesDisabled => "QualityUpgradesDisabled",
			Self::MinimumSeeders => "MinimumSeeders",
			Self::UnknownRuntime => "UnknownRuntime",
		}
	}

	/// The rejection the reason means, by the classifier's dictionary.
	#[must_use]
	pub fn rejection(self) -> Option<Rejection> {
		classified(self.as_str())
	}
}

/// The name of a reason release intelligence does not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnknownReason;

impl FromStr for TypedReason {
	type Err = UnknownReason;

	fn from_str(name: &str) -> Result<Self, Self::Err> {
		let name = name.trim();
		Self::ALL
			.into_iter()
			.find(|reason| reason.as_str() == name)
			.ok_or(UnknownReason)
	}
}

/// The rejection the classifier reads from a typed reason alone, as Sonarr 5 sends it.
fn classified(reason: &str) -> Option<Rejection> {
	let origin = Origin {
		app: App::Sonarr,
		version: Some(AppVersion::new(5, 0, 0, 0)),
	};
	classify(
		origin,
		Facts::default(),
		&[Message::new(Source::ReleaseRejection, "").with_reason(reason)],
	)
	.findings
	.iter()
	.find_map(Rejection::from_finding)
}

/// The rejection of one typed reason, on an app that sends them. `None` on an app that does
/// not, or for a reason not read here: the caller then reads the text.
#[must_use]
pub fn typed_rejection(capabilities: Capabilities, reason: &str) -> Option<Rejection> {
	if !capabilities.typed_rejections() {
		return None;
	}
	reason.parse::<TypedReason>().ok()?.rejection()
}
