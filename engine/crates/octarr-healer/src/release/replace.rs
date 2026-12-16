//! [`preview`] and [`check_mapping`].
//!
//! [`preview`] compares an [`Incoming`] offer with each [`LibraryFile`] through
//! [`UpgradeRules::replaces`]: quality rank first, then revision, then custom-format score, each
//! gated by the upgrade and cutoff settings. Rank decides before score, so a low-scoring offer
//! of a higher rank still replaces lower-rank files. [`Preview::replaces_good_files`] flags a
//! replacement of a file that passed its file check.
//!
//! [`check_mapping`] compares the ids a grab requested with the ids the app mapped and returns
//! a [`MappingVerdict`]; extra mapped ids give [`MappingVerdict::OverMapped`].

use std::collections::BTreeSet;

use super::model::Offer;
use crate::diagnose::ActionClass;
use crate::import::EpisodeKey;

/// The file one episode has in the library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryFile {
	/// The episode.
	pub episode: EpisodeKey,
	/// The rank of the file's quality in the profile.
	pub quality_rank: i32,
	/// Its revision: 1 for a first release, higher for a proper or a repack.
	pub revision: u32,
	/// Its custom-format score.
	pub custom_format_score: i32,
	/// Its quality, as the app names it, to show the owner.
	pub quality: String,
	/// Its path relative to the series folder, to show the owner.
	pub path: String,
	/// Whether it failed octarr's check of its audio. The app does not know this; it only
	/// marks a replacement as wanted.
	pub failed_file_check: bool,
}

/// What the app weighs of a release when it decides whether it replaces a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Incoming {
	/// The rank of its quality in the profile.
	pub quality_rank: i32,
	/// Its revision.
	pub revision: u32,
	/// Its custom-format score.
	pub custom_format_score: i32,
}

impl Incoming {
	/// What the app weighs of an offer.
	#[must_use]
	pub const fn of(offer: &Offer) -> Self {
		Self {
			quality_rank: offer.quality_rank,
			revision: offer.revision,
			custom_format_score: offer.custom_format_score,
		}
	}
}

/// The profile's upgrade settings, as the app applies them on import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct UpgradeRules {
	/// Whether the profile upgrades at all.
	pub upgrades_allowed: bool,
	/// The quality rank at which a file stops being upgraded.
	pub cutoff_rank: i32,
	/// The custom-format score at which a file stops being upgraded within its tier.
	pub cutoff_format_score: i32,
	/// The least gain in score that counts as an upgrade within a tier; never below one.
	pub min_format_score_increment: i32,
	/// Whether a proper or a repack of the same quality replaces the first release.
	pub propers: bool,
}

impl Default for UpgradeRules {
	fn default() -> Self {
		Self {
			upgrades_allowed: true,
			cutoff_rank: i32::MAX,
			cutoff_format_score: i32::MAX,
			min_format_score_increment: 1,
			propers: true,
		}
	}
}

impl UpgradeRules {
	/// Whether the app would replace `file` with `incoming`.
	#[must_use]
	pub fn replaces(&self, file: &LibraryFile, incoming: Incoming) -> bool {
		use std::cmp::Ordering;
		match incoming.quality_rank.cmp(&file.quality_rank) {
			Ordering::Less => false,
			Ordering::Greater => self.upgrades_allowed && file.quality_rank < self.cutoff_rank,
			Ordering::Equal => match incoming.revision.cmp(&file.revision) {
				Ordering::Greater => self.propers,
				Ordering::Less => false,
				Ordering::Equal => {
					let gain = i64::from(incoming.custom_format_score)
						- i64::from(file.custom_format_score);
					self.upgrades_allowed
						&& file.custom_format_score < self.cutoff_format_score
						&& gain >= i64::from(self.min_format_score_increment.max(1))
				}
			},
		}
	}
}

/// One file a grab would replace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replaced {
	/// The episode.
	pub episode: EpisodeKey,
	/// The quality of the file that would go.
	pub quality: String,
	/// The path of the file that would go.
	pub path: String,
	/// Whether the file that would go failed octarr's check, so replacing it is wanted.
	pub failed_file_check: bool,
}

/// What a grab would do to the library.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Preview {
	/// Episodes with no file that it would fill.
	pub fills: BTreeSet<EpisodeKey>,
	/// Files it would replace, by episode.
	pub replaces: Vec<Replaced>,
	/// Episodes whose file the app would keep.
	pub keeps: BTreeSet<EpisodeKey>,
}

impl Preview {
	/// Whether it would replace a file that passed octarr's check: what makes a grab the
	/// owner's decision.
	#[must_use]
	pub fn replaces_good_files(&self) -> bool {
		self.replaces
			.iter()
			.any(|replaced| !replaced.failed_file_check)
	}

	/// The class the preview calls for: `A3` when a good file would go, else `None`.
	#[must_use]
	pub fn class(&self) -> Option<ActionClass> {
		self.replaces_good_files().then_some(ActionClass::A3)
	}
}

/// Lists what grabbing `incoming`, which holds `holds`, would do to `library` under `rules`.
/// It says what the app will do, not what it should.
#[must_use]
pub fn preview(
	holds: &BTreeSet<EpisodeKey>,
	incoming: Incoming,
	library: &[LibraryFile],
	rules: &UpgradeRules,
) -> Preview {
	let mut preview = Preview::default();
	for episode in holds {
		match library.iter().find(|file| file.episode == *episode) {
			None => {
				preview.fills.insert(*episode);
			}
			Some(file) if rules.replaces(file, incoming) => {
				preview.replaces.push(Replaced {
					episode: *episode,
					quality: file.quality.clone(),
					path: file.path.clone(),
					failed_file_check: file.failed_file_check,
				});
			}
			Some(_) => {
				preview.keeps.insert(*episode);
			}
		}
	}
	preview
}

/// How the app mapped a forced grab against what was asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappingCheck {
	/// Episodes the app mapped the grab to that were not asked for.
	pub extra: BTreeSet<EpisodeKey>,
	/// Episodes asked for that the app did not map it to.
	pub missing: BTreeSet<EpisodeKey>,
}

/// What to do after the mapping check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MappingVerdict {
	/// The mapping is exactly what was asked: import as the app mapped it.
	Exact,
	/// The app mapped fewer episodes than asked: import those, search the rest again.
	Short {
		/// The episodes to search again.
		search_again: BTreeSet<EpisodeKey>,
	},
	/// The app mapped more episodes than asked. The grab is blocked from importing as mapped:
	/// only the requested episodes may be imported, through the mapper, never over a better
	/// file.
	OverMapped {
		/// The episodes that must not be imported.
		extra: BTreeSet<EpisodeKey>,
		/// The only episodes that may be.
		import_only: BTreeSet<EpisodeKey>,
	},
}

impl MappingVerdict {
	/// Whether the import may go ahead as the app mapped it.
	#[must_use]
	pub const fn may_import_as_mapped(&self) -> bool {
		matches!(self, Self::Exact | Self::Short { .. })
	}
}

/// Holds the episodes the app mapped a forced grab to against the ones asked for.
#[must_use]
pub fn check_mapping(
	requested: &BTreeSet<EpisodeKey>,
	mapped: &BTreeSet<EpisodeKey>,
) -> (MappingCheck, MappingVerdict) {
	let check = MappingCheck {
		extra: mapped.difference(requested).copied().collect(),
		missing: requested.difference(mapped).copied().collect(),
	};
	let verdict = if !check.extra.is_empty() {
		MappingVerdict::OverMapped {
			extra: check.extra.clone(),
			import_only: requested.intersection(mapped).copied().collect(),
		}
	} else if check.missing.is_empty() {
		MappingVerdict::Exact
	} else {
		MappingVerdict::Short {
			search_again: check.missing.clone(),
		}
	};
	(check, verdict)
}
