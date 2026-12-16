//! The dictionary against the messages the apps write, and properties that hold for any text.
//!
//! Every title, file name, path and profile name here is invented.

use std::collections::BTreeSet;

use proptest::prelude::*;
use proptest::sample::select;

use super::dictionary::testing::{reasons, sets, templates};
use super::text::steps;
use super::*;

const SONARR_4: Origin = origin(App::Sonarr, 4, 0, 20, 3012);
const SONARR_5: Origin = origin(App::Sonarr, 5, 0, 0, 3119);
const RADARR_7: Origin = origin(App::Radarr, 7, 0, 3, 10912);

const SONARR: &[Origin] = &[SONARR_4, SONARR_5];
const RADARR: &[Origin] = &[RADARR_7];
const EVERY: &[Origin] = &[SONARR_4, SONARR_5, RADARR_7];
const BEFORE_SONARR_5: &[Origin] = &[SONARR_4, RADARR_7];

const QUEUE: Source = Source::QueueStatus;
const RELEASE: Source = Source::ReleaseRejection;
const IMPORT: Source = Source::ImportRejection;
const LOG: Source = Source::LogLine;

const NO_FILE: Facts = Facts {
	has_file: Fact::Known(false),
};
const HAS_FILE: Facts = Facts {
	has_file: Fact::Known(true),
};
const UNKNOWN_FILE: Facts = Facts {
	has_file: Fact::Unknown,
};

const fn origin(app: App, major: u32, minor: u32, patch: u32, build: u32) -> Origin {
	Origin {
		app,
		version: Some(AppVersion::new(major, minor, patch, build)),
	}
}

/// What stands in a message where the app writes something of its own. Each kind has three
/// values, and a test fills a message once with each.
const VARIABLES: [(&str, [&str; 3]); 18] = [
	(
		"{title}",
		[
			"Example Show",
			"Another Example: The Sequel (2024)",
			"exemplar.show.2019",
		],
	),
	(
		"{release}",
		[
			"Example.Show.S01E04.1080p.WEB.h264-GRP",
			"Example Show S01 COMPLETE 720p BluRay x264",
			"[Grp] Example Show - 04 [1080p][0A1B2C3D]",
		],
	),
	(
		"{path}",
		[
			"/srv/finished/Example.Show.S01",
			r"C:\Downloads\Example Show",
			"/mnt/media/tv/Example Show (2024)/Season 01",
		],
	),
	(
		"{file}",
		[
			"example.show.s01e04.mkv",
			"Example Show - 1x04.mp4",
			"04.avi",
		],
	),
	("{episode}", ["1x04", "2x11", "10x01"]),
	("{n}", ["0", "12", "-9000"]),
	(
		"{quality}",
		["WEBDL-1080p", "HDTV-720p v2", "Bluray-2160p Remux"],
	),
	("{revision}", ["v2", "v1 Real:1", "v3"]),
	("{size}", ["1.4 GB", "700.0 MB", "45.2 GiB"]),
	("{runtime}", ["45min", "2x 45min", "120min"]),
	("{ext}", [".exe", ".scr", ".lnk"]),
	(
		"{date}",
		[
			"12/01/2025 18:30:00",
			"2025-01-12 06:30",
			"1/2/2025 6:30:00 AM",
		],
	),
	(
		"{format}",
		["x265", "Example Format, Other Format", "EXAMPLE-TIER 01"],
	),
	("{name}", ["Example Profile", "HD - 1080p", "Any"]),
	("{upgradable}", ["3/10 (30%)", "0/24 (0%)", "12/12 (100%)"]),
	("{mode}", ["Any", "All", "Threshold"]),
	("{language}", ["English", "Japanese", "Portuguese (Brazil)"]),
	("{languages}", ["French", "English, German", "Unknown"]),
];

/// The message with each variable replaced by its value number `round`.
fn fill(template: &str, round: usize) -> String {
	VARIABLES
		.iter()
		.fold(template.to_owned(), |message, (variable, values)| {
			message.replace(variable, values[round % values.len()])
		})
}

/// A message an app writes, and what the dictionary makes of it.
struct Case {
	origins: &'static [Origin],
	source: Source,
	message: &'static str,
	family: Family,
	template: &'static str,
}

const fn case(
	origins: &'static [Origin],
	source: Source,
	message: &'static str,
	family: Family,
	template: &'static str,
) -> Case {
	Case {
		origins,
		source,
		message,
		family,
		template,
	}
}

/// One message for every template of every set, written the way the app writes it.
const CASES: &[Case] = &[
	// Executable or dangerous.
	case(
		EVERY,
		IMPORT,
		"Caution: Found executable file with extension: '{ext}'",
		Family::ExecutableOrDangerous,
		"Caution: Found executable file with extension: '{extensions}'",
	),
	case(
		EVERY,
		QUEUE,
		"Caution: Found potentially dangerous file with extension: {ext}",
		Family::ExecutableOrDangerous,
		"Caution: Found potentially dangerous file with extension: {extensions}",
	),
	case(
		BEFORE_SONARR_5,
		IMPORT,
		"Caution: Found executable file",
		Family::ExecutableOrDangerous,
		"Caution: Found executable file",
	),
	case(
		BEFORE_SONARR_5,
		IMPORT,
		"Caution: Found potentially dangerous file",
		Family::ExecutableOrDangerous,
		"Caution: Found potentially dangerous file",
	),
	case(
		&[SONARR_5],
		LOG,
		"Found executables with extensions: {ext}",
		Family::ExecutableOrDangerous,
		"Found executables with extensions: {extensions}",
	),
	case(
		&[SONARR_5],
		LOG,
		"Found potentially dangerous files with extensions: {ext}",
		Family::ExecutableOrDangerous,
		"Found potentially dangerous files with extensions: {extensions}",
	),
	// Unparseable.
	case(
		EVERY,
		IMPORT,
		"Unable to parse file",
		Family::Unparseable,
		"Unable to parse file",
	),
	case(
		SONARR,
		IMPORT,
		"Invalid season or episode",
		Family::Unparseable,
		"Invalid season or episode",
	),
	case(
		EVERY,
		QUEUE,
		"Unable to parse download, automatic import is not possible.",
		Family::Unparseable,
		"Unable to parse download, automatic import is not possible.",
	),
	case(
		EVERY,
		RELEASE,
		"Unable to parse release",
		Family::Unparseable,
		"Unable to parse release",
	),
	// Not in release.
	case(
		SONARR,
		IMPORT,
		"Episode {episode} was not found in the grabbed release: {release}",
		Family::NotInRelease,
		"Episode {episodes} was not found in the grabbed release: {title}",
	),
	case(
		SONARR,
		IMPORT,
		"Episodes {episode}, {episode} were not found in the grabbed release: {release}",
		Family::NotInRelease,
		"Episodes {episodes} were not found in the grabbed release: {title}",
	),
	case(
		RADARR,
		IMPORT,
		"Movie {title} was not found in the grabbed release: {release}",
		Family::NotInRelease,
		"Movie {movie} was not found in the grabbed release: {title}",
	),
	case(
		SONARR,
		QUEUE,
		"One or more episodes expected in this release were not imported or missing from the \
		 release",
		Family::NotInRelease,
		"One or more episodes expected in this release were not imported or missing from the \
		 release",
	),
	case(
		RADARR,
		QUEUE,
		"One or more movies expected in this release were not imported or missing",
		Family::NotInRelease,
		"One or more movies expected in this release were not imported or missing",
	),
	// Redundant.
	case(
		SONARR,
		IMPORT,
		"Episode file already imported at {date}",
		Family::Redundant,
		"Episode file already imported at {date}",
	),
	case(
		RADARR,
		IMPORT,
		"Movie file already imported at {date}",
		Family::Redundant,
		"Movie file already imported at {date}",
	),
	case(
		SONARR,
		IMPORT,
		"Not an upgrade for existing episode file(s). Existing quality: {quality}. New Quality \
		 {quality}.",
		Family::Redundant,
		"Not an upgrade for existing episode file(s). Existing quality: {quality}. New Quality \
		 {quality}.",
	),
	case(
		RADARR,
		IMPORT,
		"Not an upgrade for existing movie file. Existing quality: {quality}. New Quality \
		 {quality}.",
		Family::Redundant,
		"Not an upgrade for existing movie file. Existing quality: {quality}. New Quality \
		 {quality}.",
	),
	case(
		SONARR,
		IMPORT,
		"Not a Custom Format upgrade for existing episode file(s). New: [{format}] ({n}) do not \
		 improve on Existing: [{format}] ({n})",
		Family::Redundant,
		"Not a Custom Format upgrade for existing episode file(s). New: [{formats}] ({score}) \
		 do not improve on Existing: [{formats}] ({score})",
	),
	case(
		RADARR,
		IMPORT,
		"Not a Custom Format upgrade for existing movie file(s). New: [{format}] ({n}) do not \
		 improve on Existing: [{format}] ({n})",
		Family::Redundant,
		"Not a Custom Format upgrade for existing movie file(s). New: [{formats}] ({score}) do \
		 not improve on Existing: [{formats}] ({score})",
	),
	case(
		&[SONARR_5],
		IMPORT,
		"Not a Custom Format upgrade for existing episode file(s). AfterRename: [{format}] \
		 ({n}) do not improve on Existing: [{format}] ({n}) even though BeforeRename: \
		 [{format}] ({n}) did.",
		Family::Redundant,
		"Not a Custom Format upgrade for existing episode file(s). AfterRename: [{formats}] \
		 ({score}) do not improve on Existing: [{formats}] ({score}) even though BeforeRename: \
		 [{formats}] ({score}) did.",
	),
	case(
		RADARR,
		IMPORT,
		"Not a Custom Format upgrade for existing movie file(s). AfterRename: [{format}] ({n}) \
		 do not improve on Existing: [{format}] ({n}) even though BeforeRename: [{format}] \
		 ({n}) did.",
		Family::Redundant,
		"Not a Custom Format upgrade for existing movie file(s). AfterRename: [{formats}] \
		 ({score}) do not improve on Existing: [{formats}] ({score}) even though BeforeRename: \
		 [{formats}] ({score}) did.",
	),
	case(
		SONARR,
		IMPORT,
		"Not a quality revision upgrade for existing episode file(s)",
		Family::Redundant,
		"Not a quality revision upgrade for existing episode file(s)",
	),
	case(
		RADARR,
		IMPORT,
		"Not a quality revision upgrade for existing movie file(s)",
		Family::Redundant,
		"Not a quality revision upgrade for existing movie file(s)",
	),
	// Unknown series.
	case(
		SONARR,
		QUEUE,
		"Series title mismatch; automatic import is not possible. Check the download \
		 troubleshooting entry on the wiki for common causes.",
		Family::UnknownSeries,
		"Series title mismatch; automatic import is not possible. Check the download \
		 troubleshooting entry on the wiki for common causes.",
	),
	case(
		RADARR,
		QUEUE,
		"Movie title mismatch, automatic import is not possible. Manual Import required.",
		Family::UnknownSeries,
		"Movie title mismatch, automatic import is not possible. Manual Import required.",
	),
	case(
		SONARR,
		IMPORT,
		"Unknown Series",
		Family::UnknownSeries,
		"Unknown Series",
	),
	case(
		RADARR,
		IMPORT,
		"Unknown Movie",
		Family::UnknownSeries,
		"Unknown Movie",
	),
	case(
		SONARR,
		IMPORT,
		"Unknown Series for file: {file}",
		Family::UnknownSeries,
		"Unknown Series for file: {file}",
	),
	case(
		RADARR,
		IMPORT,
		"Unknown Movie for file: {file}",
		Family::UnknownSeries,
		"Unknown Movie for file: {file}",
	),
	case(
		SONARR,
		RELEASE,
		"Unknown Series",
		Family::UnknownSeries,
		"Unknown Series",
	),
	case(
		RADARR,
		RELEASE,
		"Unknown Movie. Unable to match to correct movie using release title.",
		Family::UnknownSeries,
		"Unknown Movie. Unable to match to correct movie using release title.",
	),
	case(
		RADARR,
		RELEASE,
		"Unknown Movie. Unable to match to existing movie in Library using release title.",
		Family::UnknownSeries,
		"Unknown Movie. Unable to match to existing movie in Library using release title.",
	),
	// Matched by id.
	case(
		SONARR,
		QUEUE,
		"Found matching series via grab history, but release was matched to series by ID. \
		 Automatic import is not possible. See the FAQ for details.",
		Family::MatchedById,
		"Found matching series via grab history, but release was matched to series by ID. \
		 Automatic import is not possible. See the FAQ for details.",
	),
	case(
		RADARR,
		QUEUE,
		"Found matching movie via grab history, but release was matched to movie by ID. Manual \
		 Import required.",
		Family::MatchedById,
		"Found matching movie via grab history, but release was matched to movie by ID. Manual \
		 Import required.",
	),
	// Sample.
	case(EVERY, IMPORT, "Sample", Family::Sample, "Sample"),
	case(
		EVERY,
		IMPORT,
		"Unable to determine if file is a sample",
		Family::Sample,
		"Unable to determine if file is a sample",
	),
	// Archive.
	case(
		EVERY,
		IMPORT,
		"Found archive file, might need to be extracted",
		Family::Archive,
		"Found archive file, might need to be extracted",
	),
	case(
		EVERY,
		QUEUE,
		"No files found are eligible for import in {path}",
		Family::Archive,
		"No files found are eligible for import in {path}",
	),
	// Title pending.
	case(
		SONARR,
		IMPORT,
		"Episode has a TBA title and recently aired",
		Family::TitlePending,
		"Episode has a TBA title and recently aired",
	),
	case(
		SONARR,
		IMPORT,
		"Episode does not have a title and recently aired",
		Family::TitlePending,
		"Episode does not have a title and recently aired",
	),
	// Environment.
	case(
		SONARR,
		QUEUE,
		"[{path}] is not a valid local path. You may need a Remote Path Mapping. Check the \
		 download troubleshooting entry on the wiki for details.",
		Family::Environment,
		"[{path}] is not a valid local path. You may need a Remote Path Mapping. Check the \
		 download troubleshooting entry on the wiki for details.",
	),
	case(
		RADARR,
		QUEUE,
		"[{path}] is not a valid local path. You may need a Remote Path Mapping.",
		Family::Environment,
		"[{path}] is not a valid local path. You may need a Remote Path Mapping.",
	),
	case(
		EVERY,
		IMPORT,
		"Not enough free space",
		Family::Environment,
		"Not enough free space",
	),
	case(
		SONARR,
		LOG,
		"Import failed, path does not exist or is not accessible by Sonarr: {path}. Ensure the \
		 path exists and the user running Sonarr has the correct permissions to access this \
		 file/folder",
		Family::Environment,
		"Import failed, path does not exist or is not accessible by Sonarr: {path}. {hint}",
	),
	case(
		RADARR,
		LOG,
		"Import failed, path does not exist or is not accessible by Radarr: {path}. Ensure the \
		 user running Radarr has access to the network share",
		Family::Environment,
		"Import failed, path does not exist or is not accessible by Radarr: {path}. {hint}",
	),
	// In queue.
	case(
		EVERY,
		RELEASE,
		"Release in queue is of equal or higher preference: {quality}",
		Family::InQueue,
		"Release in queue is of equal or higher preference: {quality}",
	),
	case(
		EVERY,
		RELEASE,
		"Release in queue has an equal or higher Custom Format score: {n}",
		Family::InQueue,
		"Release in queue has an equal or higher Custom Format score: {score}",
	),
	case(
		EVERY,
		RELEASE,
		"Release in queue is of equal or higher revision: {revision}",
		Family::InQueue,
		"Release in queue is of equal or higher revision: {revision}",
	),
	case(
		EVERY,
		RELEASE,
		"Release in queue meets quality cutoff: {quality}",
		Family::InQueue,
		"Release in queue meets quality cutoff: {quality}",
	),
	case(
		SONARR,
		RELEASE,
		"Release in queue already meets cutoff: {quality}",
		Family::InQueue,
		"Release in queue already meets cutoff: {quality}",
	),
	case(
		RADARR,
		RELEASE,
		"Quality for release in queue already meets cutoff: {quality}",
		Family::InQueue,
		"Quality for release in queue already meets cutoff: {quality}",
	),
	case(
		EVERY,
		RELEASE,
		"Release in queue meets Custom Format cutoff: {n}",
		Family::InQueue,
		"Release in queue meets Custom Format cutoff: {score}",
	),
	case(
		EVERY,
		RELEASE,
		"Release in queue has Custom Format score within Custom Format score increment: {n}",
		Family::InQueue,
		"Release in queue has Custom Format score within Custom Format score increment: {score}",
	),
	case(
		EVERY,
		RELEASE,
		"Release in queue and Quality Profile '{name}' does not allow upgrades",
		Family::InQueue,
		"Release in queue and Quality Profile '{profile}' does not allow upgrades",
	),
	// Stalled.
	case(
		EVERY,
		QUEUE,
		"The download is stalled with no connections",
		Family::Stalled,
		"The download is stalled with no connections",
	),
	// Not an upgrade.
	case(
		SONARR,
		RELEASE,
		"Not an upgrade",
		Family::NotAnUpgrade,
		"Not an upgrade",
	),
	case(
		&[SONARR_5],
		RELEASE,
		"Season pack does not meet the upgrade criteria. Upgradable: {upgradable}, Mode: \
		 {mode}, Threshold: {n}%",
		Family::NotAnUpgrade,
		"Season pack does not meet the upgrade criteria. Upgradable: {upgradable}, Mode: \
		 {mode}, Threshold: {threshold}%",
	),
	// Permanent delete.
	case(
		EVERY,
		LOG,
		"Recycling Bin has not been configured, deleting permanently. {path}",
		Family::PermanentDelete,
		"Recycling Bin has not been configured, deleting permanently. {path}",
	),
	// Quality not wanted.
	case(
		EVERY,
		RELEASE,
		"{quality} is not wanted in profile",
		Family::QualityNotWanted,
		"{quality} is not wanted in profile",
	),
	// Size.
	case(
		SONARR,
		RELEASE,
		"{size} is smaller than minimum allowed {size} (for {runtime})",
		Family::Size,
		"{size} is smaller than minimum allowed {size} (for {runtime})",
	),
	case(
		RADARR,
		RELEASE,
		"{size} is smaller than minimum allowed {size} (for {title})",
		Family::Size,
		"{size} is smaller than minimum allowed {size} (for {title})",
	),
	case(
		SONARR,
		RELEASE,
		"{size} is larger than maximum allowed {size} (for {runtime})",
		Family::Size,
		"{size} is larger than maximum allowed {size} (for {runtime})",
	),
	case(
		RADARR,
		RELEASE,
		"{size} is larger than maximum allowed {size} (for {title})",
		Family::Size,
		"{size} is larger than maximum allowed {size} (for {title})",
	),
	// Score.
	case(
		SONARR,
		RELEASE,
		"Custom Formats {format} have score {n} below Series profile minimum {n}",
		Family::Score,
		"Custom Formats {formats} have score {score} below Series profile minimum {score}",
	),
	case(
		RADARR,
		RELEASE,
		"Custom Formats {format} have score {n} below Movie's profile minimum {n}",
		Family::Score,
		"Custom Formats {formats} have score {score} below Movie's profile minimum {score}",
	),
	// Pack shape.
	case(
		SONARR,
		RELEASE,
		"Full season pack",
		Family::PackShape,
		"Full season pack",
	),
	case(
		&[SONARR_4],
		RELEASE,
		"Multi-season releases are not supported",
		Family::PackShape,
		"Multi-season releases are not supported",
	),
	case(
		&[SONARR_5],
		RELEASE,
		"Multi-season release, not grabbed automatically. Grab it from interactive search to \
		 import all seasons",
		Family::PackShape,
		"Multi-season release, not grabbed automatically. Grab it from interactive search to \
		 import all seasons",
	),
	case(
		SONARR,
		RELEASE,
		"Wrong season",
		Family::PackShape,
		"Wrong season",
	),
	case(
		SONARR,
		RELEASE,
		"Episode wasn't requested: {episode}",
		Family::PackShape,
		"Episode wasn't requested: {episodes}",
	),
	case(
		SONARR,
		RELEASE,
		"Episode wasn't requested",
		Family::PackShape,
		"Episode wasn't requested",
	),
	// Existing file.
	case(
		EVERY,
		RELEASE,
		"Existing file on disk is of equal or higher preference: {quality}",
		Family::ExistingFile,
		"Existing file on disk is of equal or higher preference: {quality}",
	),
	case(
		EVERY,
		RELEASE,
		"Existing file on disk has a equal or higher Custom Format score: {n}",
		Family::ExistingFile,
		"Existing file on disk has a equal or higher Custom Format score: {score}",
	),
	case(
		EVERY,
		RELEASE,
		"Existing file on disk is of equal or higher revision: {revision}",
		Family::ExistingFile,
		"Existing file on disk is of equal or higher revision: {revision}",
	),
	case(
		EVERY,
		RELEASE,
		"Existing file on disk meets quality cutoff: {quality}",
		Family::ExistingFile,
		"Existing file on disk meets quality cutoff: {quality}",
	),
	case(
		SONARR,
		RELEASE,
		"Existing file meets cutoff: {quality}",
		Family::ExistingFile,
		"Existing file meets cutoff: {quality}",
	),
	case(
		RADARR,
		RELEASE,
		"Existing file meets cutoff: {quality} [{format}]",
		Family::ExistingFile,
		"Existing file meets cutoff: {quality} [{formats}]",
	),
	case(
		EVERY,
		RELEASE,
		"Existing file on disk meets Custom Format cutoff: {n}",
		Family::ExistingFile,
		"Existing file on disk meets Custom Format cutoff: {score}",
	),
	case(
		EVERY,
		RELEASE,
		"Existing file on disk has Custom Format score within Custom Format score increment: {n}",
		Family::ExistingFile,
		"Existing file on disk has Custom Format score within Custom Format score increment: \
		 {score}",
	),
	case(
		EVERY,
		RELEASE,
		"Existing file on disk and Quality Profile '{name}' does not allow upgrades",
		Family::ExistingFile,
		"Existing file on disk and Quality Profile '{profile}' does not allow upgrades",
	),
	case(
		EVERY,
		RELEASE,
		"Existing file and the Quality profile does not allow upgrades",
		Family::ExistingFile,
		"Existing file and the Quality profile does not allow upgrades",
	),
	// No seeders.
	case(
		EVERY,
		RELEASE,
		"Not enough seeders: {n}. Minimum seeders: {n}",
		Family::NoSeeders,
		"Not enough seeders: {seeders}. Minimum seeders: {seeders}",
	),
	// Language.
	case(
		RADARR,
		RELEASE,
		"Original Language ({language}) is wanted, but found {languages}",
		Family::Language,
		"Original Language ({language}) is wanted, but found {languages}",
	),
	case(
		RADARR,
		RELEASE,
		"{language} is wanted, but found {languages}",
		Family::Language,
		"{language} is wanted, but found {languages}",
	),
	// Runtime unknown.
	case(
		SONARR,
		RELEASE,
		"Runtime of all episodes is 0, unable to validate size until it is available",
		Family::RuntimeUnknown,
		"Runtime of all episodes is 0, unable to validate size until it is available",
	),
	case(
		RADARR,
		RELEASE,
		"Movie runtime is 0, unable to validate size until it is available",
		Family::RuntimeUnknown,
		"Movie runtime is 0, unable to validate size until it is available",
	),
];

/// The findings with the position of the message left out, for comparing two classifications
/// of the same messages in another order.
fn without_positions(classification: &Classification) -> Vec<Finding> {
	classification
		.findings
		.iter()
		.map(|finding| Finding {
			message: 0,
			..*finding
		})
		.collect()
}

fn families(classification: &Classification) -> Vec<Family> {
	classification
		.findings
		.iter()
		.map(|finding| finding.family)
		.collect()
}

fn skeletons(classification: &Classification) -> Vec<&str> {
	classification
		.unknown
		.iter()
		.map(|unknown| unknown.skeleton.as_str())
		.collect()
}

fn fingerprint_of(origin: Origin, source: Source, text: &str) -> Option<Fingerprint> {
	let classification = classify(origin, NO_FILE, &[Message::new(source, text)]);
	match classification.unknown.as_slice() {
		[unknown] if classification.findings.is_empty() => Some(unknown.fingerprint),
		_ => None,
	}
}

#[test]
fn every_message_of_every_family_is_recognised_whatever_its_variable_parts() {
	for case in CASES {
		for &origin in case.origins {
			for round in 0..3 {
				let text = fill(case.message, round);

				let classification = classify(origin, NO_FILE, &[Message::new(case.source, &text)]);

				let found: Vec<(Family, Matched)> = classification
					.findings
					.iter()
					.map(|finding| (finding.family, finding.matched))
					.collect();
				assert_eq!(
					found,
					[(case.family, Matched::Template(case.template))],
					"{origin:?} {text}"
				);
				assert_eq!(classification.unknown, [], "{origin:?} {text}");
				assert_eq!(classification.wording.fit, Fit::Exact, "{origin:?}");
			}
		}
	}
}

#[test]
fn case_and_surrounding_punctuation_do_not_matter() {
	for case in CASES {
		for &origin in case.origins {
			let text = fill(case.message, 0);
			let variants = [
				text.to_uppercase(),
				text.to_lowercase(),
				format!("  \"{text}\"  "),
				format!("[{text}]!"),
				format!("{text}."),
				text.replace(' ', "  "),
				text.replace(' ', " - "),
			];
			for variant in variants {
				let classification =
					classify(origin, NO_FILE, &[Message::new(case.source, &variant)]);

				assert_eq!(
					families(&classification),
					[case.family],
					"{origin:?} {variant}"
				);
				assert_eq!(classification.unknown, [], "{origin:?} {variant}");
			}
		}
	}
}

#[test]
fn the_table_has_a_message_for_every_template_of_every_set() {
	let mut covered: BTreeSet<(App, u32, &str)> = BTreeSet::new();
	for case in CASES {
		for origin in case.origins {
			let major = origin.version.map_or(0, |version| version.major);
			covered.insert((origin.app, major, case.template));
		}
	}

	let in_the_dictionary: BTreeSet<(App, u32, &str)> = templates().into_iter().collect();

	assert_eq!(covered, in_the_dictionary);
}

#[test]
fn the_origins_of_the_table_are_the_versions_the_sets_were_read_from() {
	let origins: Vec<(App, AppVersion)> = EVERY
		.iter()
		.filter_map(|origin| Some((origin.app, origin.version?)))
		.collect();

	assert_eq!(origins, sets());
}

/// A message of each family, and the causes it points at for an item with no file.
const CAUSES: &[(Origin, Source, &str, &[Cause])] = &[
	(
		SONARR_4,
		QUEUE,
		"Caution: Found executable file with extension: '.exe'",
		&[Cause::FakePayload],
	),
	(
		SONARR_4,
		IMPORT,
		"Unable to parse file",
		&[Cause::UnparseableFiles, Cause::DiscStructure],
	),
	(
		SONARR_4,
		RELEASE,
		"Unable to parse release",
		&[Cause::UnmappedRelease],
	),
	(
		SONARR_4,
		IMPORT,
		"Episode 1x04 was not found in the grabbed release: Example.Show.S01",
		&[Cause::IncompletePack, Cause::UnparseableFiles],
	),
	(
		SONARR_4,
		QUEUE,
		"Series title mismatch; automatic import is not possible. Check the download \
		 troubleshooting entry on the wiki for common causes.",
		&[Cause::NotInLibrary, Cause::UnmappedRelease],
	),
	(
		RADARR_7,
		IMPORT,
		"Unknown Movie",
		&[Cause::NotInLibrary, Cause::UnmappedRelease],
	),
	(
		RADARR_7,
		RELEASE,
		"Unknown Movie. Unable to match to correct movie using release title.",
		&[Cause::UnmappedRelease],
	),
	(
		RADARR_7,
		QUEUE,
		"Found matching movie via grab history, but release was matched to movie by ID. Manual \
		 Import required.",
		&[Cause::ManualImportNeeded],
	),
	(
		SONARR_5,
		IMPORT,
		"Sample",
		&[Cause::ManualImportNeeded, Cause::SamplesAndExtras],
	),
	(
		SONARR_5,
		QUEUE,
		"No files found are eligible for import in /srv/finished/Example.Show.S01",
		&[Cause::ArchiveNeedsExtraction, Cause::FakePayload],
	),
	(
		SONARR_5,
		IMPORT,
		"Episode has a TBA title and recently aired",
		&[Cause::TitlePending],
	),
	(
		RADARR_7,
		IMPORT,
		"Not enough free space",
		&[Cause::EnvironmentBlocksImport],
	),
	(
		SONARR_4,
		RELEASE,
		"Release in queue is of equal or higher preference: WEBDL-1080p",
		&[Cause::QueueBlocksGrabs],
	),
	(
		RADARR_7,
		LOG,
		"Recycling Bin has not been configured, deleting permanently. /movies/Example (2024)",
		&[Cause::PermanentDelete],
	),
	(
		SONARR_4,
		RELEASE,
		"HDTV-720p is not wanted in profile",
		&[Cause::RejectedByProfile],
	),
	(
		SONARR_4,
		RELEASE,
		"700.0 MB is smaller than minimum allowed 1.4 GB (for 45min)",
		&[Cause::RejectedByProfile],
	),
	(
		RADARR_7,
		RELEASE,
		"Custom Formats x265 have score -9000 below Movie's profile minimum 0",
		&[Cause::RejectedByProfile],
	),
	(
		RADARR_7,
		RELEASE,
		"Original Language (English) is wanted, but found French",
		&[Cause::RejectedByProfile],
	),
	(
		SONARR_4,
		RELEASE,
		"Full season pack",
		&[Cause::PackForPartialSeason, Cause::MultiSeasonPack],
	),
	(
		SONARR_4,
		RELEASE,
		"Multi-season releases are not supported",
		&[Cause::MultiSeasonPack, Cause::PackForPartialSeason],
	),
	(
		SONARR_4,
		RELEASE,
		"Not enough seeders: 0. Minimum seeders: 1",
		&[],
	),
	(
		SONARR_4,
		RELEASE,
		"Runtime of all episodes is 0, unable to validate size until it is available",
		&[Cause::RuntimeUnknown],
	),
];

#[test]
fn each_family_points_at_its_causes_in_order() {
	for &(origin, source, text, causes) in CAUSES {
		let classification = classify(origin, NO_FILE, &[Message::new(source, text)]);

		let [finding] = classification.findings.as_slice() else {
			panic!("{text}: {:?}", classification.findings);
		};
		assert_eq!(finding.causes, causes, "{text}");
		assert_eq!(finding.signal, Signal::Sufficient, "{text}");
	}
}

#[test]
fn a_language_rejection_is_the_profile_rule_and_says_nothing_of_other_audio_tracks() {
	let messages = [
		Message::new(
			RELEASE,
			"Original Language (Japanese) is wanted, but found English",
		),
		Message::new(RELEASE, "Japanese is wanted, but found English, German"),
		Message::new(RELEASE, "").with_reason("wantedLanguage"),
	];
	for message in messages {
		let classification = classify(RADARR_7, NO_FILE, &[message]);

		let causes: Vec<&[Cause]> = classification
			.findings
			.iter()
			.map(|finding| finding.causes)
			.collect();
		assert_eq!(causes, [[Cause::RejectedByProfile]], "{}", message.text);
	}
}

#[test]
fn a_score_below_the_minimum_is_the_profile_rule_alone() {
	let cases = [
		(
			SONARR_4,
			Message::new(
				RELEASE,
				"Custom Formats x265, Example Format have score -9000 below Series profile minimum \
				 0",
			),
		),
		(
			SONARR_5,
			Message::new(
				RELEASE,
				"Custom Formats Example Format have score -1 below Series profile minimum 10",
			),
		),
		(
			RADARR_7,
			Message::new(
				RELEASE,
				"Custom Formats x265 have score -9000 below Movie's profile minimum 0",
			),
		),
		(
			RADARR_7,
			Message::new(RELEASE, "").with_reason("customFormatMinimumScore"),
		),
	];
	for (origin, message) in cases {
		let classification = classify(origin, NO_FILE, &[message]);

		let found: Vec<(Family, &[Cause])> = classification
			.findings
			.iter()
			.map(|finding| (finding.family, finding.causes))
			.collect();
		assert_eq!(
			found,
			[(Family::Score, [Cause::RejectedByProfile].as_slice())],
			"{}",
			message.text
		);
	}
}

#[test]
fn a_rejected_release_has_a_class_and_an_outlook_and_nothing_else_has() {
	let cases = [
		(
			"HDTV-720p is not wanted in profile",
			RejectionClass::QualityNotWanted,
			Outlook::ProfileRule,
		),
		(
			"700.0 MB is smaller than minimum allowed 1.4 GB (for 45min)",
			RejectionClass::BelowMinimumSize,
			Outlook::ProfileRule,
		),
		(
			"45.2 GiB is larger than maximum allowed 9.0 GiB (for 2x 45min)",
			RejectionClass::AboveMaximumSize,
			Outlook::ProfileRule,
		),
		(
			"Custom Formats x265 have score -9000 below Series profile minimum 0",
			RejectionClass::ScoreBelowMinimum,
			Outlook::ProfileRule,
		),
		(
			"Full season pack",
			RejectionClass::PackShape,
			Outlook::NeedsMapping,
		),
		(
			"Wrong season",
			RejectionClass::PackShape,
			Outlook::NeedsMapping,
		),
		(
			"Unknown Series",
			RejectionClass::UnknownSeries,
			Outlook::NeedsMapping,
		),
		(
			"Unable to parse release",
			RejectionClass::Unparseable,
			Outlook::NeedsMapping,
		),
		(
			"Release in queue has an equal or higher Custom Format score: 120",
			RejectionClass::InQueue,
			Outlook::QueueBlocked,
		),
		(
			"Not enough seeders: 0. Minimum seeders: 1",
			RejectionClass::NoSeeders,
			Outlook::NoRelease,
		),
		(
			"Runtime of all episodes is 0, unable to validate size until it is available",
			RejectionClass::RuntimeUnknown,
			Outlook::NeedsMetadata,
		),
	];
	for (text, class, outlook) in cases {
		let classification = classify(SONARR_4, UNKNOWN_FILE, &[Message::new(RELEASE, text)]);

		let [finding] = classification.findings.as_slice() else {
			panic!("{text}: {:?}", classification.findings);
		};
		assert_eq!(
			(finding.rejection, finding.outlook),
			(Some(class), Some(outlook)),
			"{text}"
		);
	}

	let language = classify(
		RADARR_7,
		UNKNOWN_FILE,
		&[Message::new(
			RELEASE,
			"Japanese is wanted, but found English",
		)],
	);
	let import = classify(
		SONARR_4,
		HAS_FILE,
		&[Message::new(IMPORT, "Unknown Series")],
	);

	assert_eq!(
		language
			.findings
			.first()
			.map(|finding| (finding.rejection, finding.outlook)),
		Some((Some(RejectionClass::Language), Some(Outlook::ProfileRule)))
	);
	assert_eq!(
		import
			.findings
			.first()
			.map(|finding| (finding.rejection, finding.outlook)),
		Some((None, None))
	);
}

#[test]
fn a_redundant_download_is_one_only_when_the_item_has_a_file() {
	let none: &[Cause] = &[];
	let redundant: &[Cause] = &[Cause::RedundantDownload];
	let cases = [
		(HAS_FILE, redundant, Signal::Sufficient),
		(NO_FILE, none, Signal::Sufficient),
		(UNKNOWN_FILE, redundant, Signal::SecondSignal),
	];
	let texts = [
		(
			SONARR_4,
			"Episode file already imported at 12/01/2025 18:30:00",
		),
		(
			SONARR_5,
			"Not an upgrade for existing episode file(s). Existing quality: WEBDL-1080p v1. New \
			 Quality HDTV-720p v1.",
		),
		(
			RADARR_7,
			"Not a Custom Format upgrade for existing movie file(s). New: [x265] (0) do not \
			 improve on Existing: [x265, Example Format] (10)",
		),
	];
	for (origin, text) in texts {
		for (facts, causes, signal) in cases {
			let classification = classify(origin, facts, &[Message::new(QUEUE, text)]);

			let [finding] = classification.findings.as_slice() else {
				panic!("{text}: {:?}", classification.findings);
			};
			assert_eq!(finding.family, Family::Redundant, "{text}");
			assert_eq!(
				(finding.causes, finding.signal),
				(causes, signal),
				"{text} {facts:?}"
			);
			assert_eq!(finding.outlook, None, "{text}");
		}
	}
}

#[test]
fn an_existing_file_is_a_gap_only_when_the_item_has_none() {
	let none: &[Cause] = &[];
	let pack: &[Cause] = &[Cause::PackForPartialSeason];
	let cases = [
		(HAS_FILE, none, Signal::Sufficient, Some(Outlook::NotAGap)),
		(
			NO_FILE,
			pack,
			Signal::Sufficient,
			Some(Outlook::NeedsMapping),
		),
		(UNKNOWN_FILE, pack, Signal::SecondSignal, None),
	];
	let texts = [
		(
			Family::ExistingFile,
			"Existing file on disk is of equal or higher preference: WEBDL-1080p",
		),
		(
			Family::ExistingFile,
			"Existing file on disk has a equal or higher Custom Format score: 120",
		),
		(Family::NotAnUpgrade, "Not an upgrade"),
	];
	for (family, text) in texts {
		for (facts, causes, signal, outlook) in cases {
			let classification = classify(SONARR_4, facts, &[Message::new(RELEASE, text)]);

			let [finding] = classification.findings.as_slice() else {
				panic!("{text}: {:?}", classification.findings);
			};
			assert_eq!(finding.family, family, "{text}");
			assert_eq!(
				finding.rejection,
				Some(RejectionClass::ExistingFile),
				"{text}"
			);
			assert_eq!(
				(finding.causes, finding.signal, finding.outlook),
				(causes, signal, outlook),
				"{text} {facts:?}"
			);
		}
	}
}

#[test]
fn a_stalled_message_is_never_more_than_a_second_signal() {
	let text = "The download is stalled with no connections";
	for facts in [HAS_FILE, NO_FILE, UNKNOWN_FILE] {
		for origin in [SONARR_4, SONARR_5, RADARR_7] {
			let classification = classify(origin, facts, &[Message::new(QUEUE, text)]);

			let [finding] = classification.findings.as_slice() else {
				panic!("{:?}", classification.findings);
			};
			assert_eq!(finding.family, Family::Stalled);
			assert_eq!(finding.causes, [Cause::StalledTransfer]);
			assert_eq!(finding.signal, Signal::SecondSignal);
		}
	}
}

#[test]
fn a_typed_reason_is_trusted_before_the_text() {
	for (source, reason, family) in reasons() {
		let camel_case = {
			let mut name = reason.to_owned();
			if let Some(first) = name.get_mut(..1) {
				first.make_ascii_lowercase();
			}
			name
		};
		let messages = [
			Message::new(source, "").with_reason(reason),
			Message::new(source, "Words no version of the app has used").with_reason(&camel_case),
		];

		let classification = classify(SONARR_5, NO_FILE, &messages);

		let found: Vec<(Family, Matched)> = classification
			.findings
			.iter()
			.map(|finding| (finding.family, finding.matched))
			.collect();
		assert_eq!(
			found,
			[(family, Matched::Reason(reason))],
			"{source} {reason}"
		);
		assert_eq!(classification.unknown, [], "{source} {reason}");
	}
}

#[test]
fn a_typed_reason_is_taken_before_any_of_the_text_is_read() {
	let long = "Sample ".repeat(10_000);
	let warm_up = classify(SONARR_5, NO_FILE, &[Message::new(QUEUE, "Sample")]);
	steps::take();

	let classification = classify(
		SONARR_5,
		NO_FILE,
		&[Message::new(IMPORT, &long).with_reason("archiveFile")],
	);

	assert_eq!(families(&warm_up), [Family::Sample]);
	assert_eq!(steps::take(), 0);
	assert_eq!(families(&classification), [Family::Archive]);
	assert_eq!(classification.cut, Vec::<usize>::new());
}

#[test]
fn a_typed_reason_means_what_its_source_says() {
	let cases = [
		(RELEASE, "qualityNotWanted", Family::QualityNotWanted),
		(RELEASE, "belowMinimumSize", Family::Size),
		(RELEASE, "customFormatMinimumScore", Family::Score),
		(RELEASE, "fullSeason", Family::PackShape),
		(RELEASE, "multiSeason", Family::PackShape),
		(RELEASE, "queueHigherPreference", Family::InQueue),
		(RELEASE, "diskHigherPreference", Family::ExistingFile),
		(RELEASE, "diskNotUpgrade", Family::NotAnUpgrade),
		(RELEASE, "minimumSeeders", Family::NoSeeders),
		(RELEASE, "unknownRuntime", Family::RuntimeUnknown),
		(RELEASE, "wantedLanguage", Family::Language),
		// The same name means one thing on a release and another on a file.
		(RELEASE, "unknownSeries", Family::UnknownSeries),
		(IMPORT, "unknownSeries", Family::UnknownSeries),
		(RELEASE, "unableToParse", Family::Unparseable),
		(IMPORT, "unableToParse", Family::Unparseable),
		(IMPORT, "executableFile", Family::ExecutableOrDangerous),
		(IMPORT, "episodeNotFoundInRelease", Family::NotInRelease),
		(IMPORT, "notCustomFormatUpgrade", Family::Redundant),
		(IMPORT, "sampleIndeterminate", Family::Sample),
		(IMPORT, "archiveFile", Family::Archive),
		(IMPORT, "titleTba", Family::TitlePending),
		(QUEUE, "minimumFreeSpace", Family::Environment),
	];
	for (source, reason, family) in cases {
		let message = Message::new(source, "").with_reason(reason);

		let classification = classify(SONARR_5, NO_FILE, &[message]);

		assert_eq!(families(&classification), [family], "{source} {reason}");
	}

	let on_a_release = classify(
		SONARR_5,
		NO_FILE,
		&[Message::new(RELEASE, "").with_reason("unableToParse")],
	);
	let on_a_file = classify(
		SONARR_5,
		NO_FILE,
		&[Message::new(IMPORT, "").with_reason("unableToParse")],
	);

	assert_eq!(
		on_a_release.findings.first().map(|finding| finding.causes),
		Some([Cause::UnmappedRelease].as_slice())
	);
	assert_eq!(
		on_a_file.findings.first().map(|finding| finding.causes),
		Some([Cause::UnparseableFiles, Cause::DiscStructure].as_slice())
	);
}

#[test]
fn a_reason_the_dictionary_does_not_know_falls_back_to_the_text() {
	let known_text =
		Message::new(RELEASE, "HDTV-720p is not wanted in profile").with_reason("brandNewReason");
	let unknown_text = Message::new(RELEASE, "Release is blocklisted").with_reason("blocklisted");
	// A reason that belongs to files says nothing about a release.
	let wrong_source = Message::new(RELEASE, "Wrong season").with_reason("archiveFile");

	let classification = classify(SONARR_5, NO_FILE, &[known_text, unknown_text, wrong_source]);

	let found: Vec<Matched> = classification
		.findings
		.iter()
		.map(|finding| finding.matched)
		.collect();
	assert_eq!(
		found,
		[
			Matched::Template("{quality} is not wanted in profile"),
			Matched::Template("Wrong season")
		]
	);
	assert_eq!(skeletons(&classification), ["release is blocklisted"]);
}

#[test]
fn the_messages_of_one_row_give_each_finding_once_in_a_fixed_order() {
	let messages = [
		Message::new(QUEUE, "Unable to determine if file is a sample"),
		Message::new(
			QUEUE,
			"Not an upgrade for existing episode file(s). Existing quality: WEBDL-1080p v1. New \
			 Quality HDTV-720p v1.",
		),
		Message::new(
			QUEUE,
			"Caution: Found executable file with extension: '.exe'",
		),
		Message::new(
			QUEUE,
			"Not an upgrade for existing episode file(s). Existing quality: HDTV-720p v2. New \
			 Quality SDTV v1.",
		),
		Message::new(QUEUE, "Example Show is on the naughty list"),
		Message::new(
			QUEUE,
			"One or more episodes expected in this release were not imported or missing from the \
			 release",
		),
		Message::new(QUEUE, "Another Example is on the naughty list"),
		Message::new(QUEUE, "..."),
	];
	let mut reversed = messages;
	reversed.reverse();

	let forwards = classify(SONARR_4, HAS_FILE, &messages);
	let backwards = classify(SONARR_4, HAS_FILE, &reversed);

	assert_eq!(
		families(&forwards),
		[
			Family::ExecutableOrDangerous,
			Family::NotInRelease,
			Family::Redundant,
			Family::Sample,
		]
	);
	let positions: Vec<usize> = forwards
		.findings
		.iter()
		.map(|finding| finding.message)
		.collect();
	assert_eq!(positions, [2, 5, 1, 0]);
	assert_eq!(skeletons(&forwards), ["{} is on the {}"]);
	assert_eq!(
		forwards.unknown.first().map(|unknown| unknown.message),
		Some(4)
	);
	assert_eq!(without_positions(&forwards), without_positions(&backwards));
	assert_eq!(skeletons(&forwards), skeletons(&backwards));
}

#[test]
fn a_log_line_that_lists_rejections_belongs_to_each_family_it_lists() {
	let release = "Release 'Example.Show.S01E04.1080p.WEB-GRP' from 'Example Indexer' rejected for \
	               the following reasons: HDTV-720p is not wanted in profile, Not enough seeders: \
	               0. Minimum seeders: 1, Wrong season";
	let file = "File rejected for the following reasons: Sample, Not enough free space";
	let torrent = "Torrent for 'Example.Show.S01E04.1080p.WEB-GRP' rejected: Caution:\n\
	               Found potentially dangerous files with extensions: .lnk\n\
	               Found executables with extensions: .exe, .scr. Blocklisting release.";

	let rejected_release = classify(SONARR_4, NO_FILE, &[Message::new(LOG, release)]);
	let rejected_file = classify(SONARR_4, NO_FILE, &[Message::new(LOG, file)]);
	let rejected_torrent = classify(SONARR_5, NO_FILE, &[Message::new(LOG, torrent)]);

	assert_eq!(
		families(&rejected_release),
		[
			Family::QualityNotWanted,
			Family::PackShape,
			Family::NoSeeders
		]
	);
	assert_eq!(
		rejected_release
			.findings
			.iter()
			.map(|finding| finding.rejection)
			.collect::<Vec<_>>(),
		[
			Some(RejectionClass::QualityNotWanted),
			Some(RejectionClass::PackShape),
			Some(RejectionClass::NoSeeders),
		]
	);
	assert_eq!(
		families(&rejected_file),
		[Family::Sample, Family::Environment]
	);
	let found: Vec<Matched> = rejected_torrent
		.findings
		.iter()
		.map(|finding| finding.matched)
		.collect();
	assert_eq!(
		found,
		[
			Matched::Template("Found executables with extensions: {extensions}"),
			Matched::Template("Found potentially dangerous files with extensions: {extensions}"),
		]
	);
}

#[test]
fn a_title_in_a_log_line_is_never_read_as_a_rejection() {
	let cases = [
		// The title quotes a verdict, and even the header of the list.
		(
			SONARR_4,
			"Release 'Example. Sample.' from 'Example Indexer' rejected for the following \
			 reasons: Wrong season",
			vec![Family::PackShape],
		),
		// A title that holds the header leaves no way to tell where the list starts.
		(
			SONARR_4,
			"Release 'Example, Full season pack, rejected for the following reasons: Not enough \
			 seeders: 0. Minimum seeders: 1' from 'Example Indexer' rejected for the following \
			 reasons: Wrong season",
			vec![],
		),
		(
			SONARR_4,
			"File rejected for the following reasons: Episode 1x04 was not found in the grabbed \
			 release: Example, Sample, Show",
			vec![Family::NotInRelease],
		),
		(
			SONARR_5,
			"Torrent for 'Example\nFound executables with extensions: .exe' rejected: \
			 Caution:\nFound potentially dangerous files with extensions: .lnk. Blocklisting \
			 release.",
			vec![Family::ExecutableOrDangerous],
		),
		// The same title outside a list is a message no template reads.
		(SONARR_4, "Example. Sample.", vec![]),
	];
	for (origin, line, expected) in cases {
		let classification = classify(origin, NO_FILE, &[Message::new(LOG, line)]);

		assert_eq!(families(&classification), expected, "{line}");
	}

	let torrent = classify(
		SONARR_5,
		NO_FILE,
		&[Message::new(
			LOG,
			"Torrent for 'Example\nFound executables with extensions: .exe' rejected: \
			 Caution:\nFound potentially dangerous files with extensions: .lnk. Blocklisting \
			 release.",
		)],
	);
	assert_eq!(
		torrent
			.findings
			.iter()
			.map(|finding| finding.matched)
			.collect::<Vec<_>>(),
		[Matched::Template(
			"Found potentially dangerous files with extensions: {extensions}"
		)]
	);
}

#[test]
fn a_title_in_a_rejection_never_adds_another_class() {
	let larger = "45.2 GiB is larger than maximum allowed 9.0 GiB (for Example is smaller than \
	              minimum allowed 1.0 GB (for Show))";
	let title_first = "Example is smaller than minimum allowed 1.0 GB (for Example)";

	let classification = classify(RADARR_7, NO_FILE, &[Message::new(RELEASE, larger)]);
	let unread = classify(RADARR_7, NO_FILE, &[Message::new(RELEASE, title_first)]);

	let classes: Vec<Option<RejectionClass>> = classification
		.findings
		.iter()
		.map(|finding| finding.rejection)
		.collect();
	assert_eq!(classes, [Some(RejectionClass::AboveMaximumSize)]);
	assert_eq!(unread.findings, []);
	assert_eq!(unread.unknown.len(), 1);
}

#[test]
fn what_a_list_leaves_unread_comes_back_as_unknown() {
	let release = "Release 'Example' from 'Example Indexer' rejected for the following reasons: ";
	let file = "File rejected for the following reasons: ";
	let cases = [
		// Every part is read.
		(
			format!("{release}Wrong season, Not enough seeders: 0. Minimum seeders: 1"),
			vec![Family::PackShape, Family::NoSeeders],
			vec![],
		),
		// A part no template reads ends the list, and the rest is unknown.
		(
			format!(
				"{release}Wrong season, Release is blocklisted, Not enough seeders: 0. Minimum \
				 seeders: 1"
			),
			vec![Family::PackShape],
			vec!["release is blocklisted {}"],
		),
		// A title may hold a comma, so where it ends is not certain and the list is read no
		// further.
		(
			format!("{file}Unknown Series for file: Example, Sample"),
			vec![Family::UnknownSeries],
			vec!["sample"],
		),
		// A quote that opens the rest is part of it.
		(
			format!("{file}Sample, 'Not Found Release'"),
			vec![Family::Sample],
			vec!["{}"],
		),
	];
	for (line, expected, unread) in cases {
		let classification = classify(SONARR_4, NO_FILE, &[Message::new(LOG, &line)]);

		assert_eq!(families(&classification), expected, "{line}");
		assert_eq!(skeletons(&classification), unread, "{line}");
		assert!(
			classification
				.unknown
				.iter()
				.all(|unknown| unknown.source == LOG && unknown.message == 0),
			"{line}"
		);
	}
}

#[test]
fn a_separator_in_a_list_never_lets_one_part_take_in_another() {
	let release = "Release 'Example' from 'Example Indexer' rejected for the following reasons: ";
	let cases = [
		// The comma before "have" is not the app's, so the formats cannot run past it.
		(
			format!(
				"{release}Custom Formats x, Wrong season, have score -1 below Series profile \
				 minimum 0"
			),
			vec![],
			1,
		),
		// A name between quotes holds no comma either.
		(
			format!(
				"{release}Wrong season, Release in queue and Quality Profile 'Example, Sample' \
				 does not allow upgrades"
			),
			vec![Family::PackShape],
			1,
		),
		// The app joins the formats with commas, and fixed text closes them.
		(
			format!(
				"{release}Custom Formats x265, Example Format have score -1 below Series \
				 profile minimum 0, Wrong season"
			),
			vec![Family::Score, Family::PackShape],
			0,
		),
	];
	for (line, expected, unknown) in cases {
		let classification = classify(SONARR_4, NO_FILE, &[Message::new(LOG, &line)]);

		assert_eq!(families(&classification), expected, "{line}");
		assert_eq!(classification.unknown.len(), unknown, "{line}");
	}
}

#[test]
fn a_list_of_formats_never_takes_in_another_rejection_of_the_list() {
	let release = "Release 'Example' from 'Example Indexer' rejected for the following reasons: ";
	let cases = [
		// After the comma stands a whole rejection of a release, so the comma may be the
		// list's: the formats cannot take it in, and the line cannot be told apart.
		(
			format!(
				"{release}Custom Formats x, Wrong season have score -1 below Series profile \
				 minimum 0"
			),
			vec![],
		),
		(
			format!(
				"{release}Custom Formats x, HDTV-720p is not wanted in profile have score -1 \
				 below Series profile minimum 0"
			),
			vec![],
		),
		(
			format!(
				"{release}Custom Formats x265, Unknown Series have score -1 below Series \
				 profile minimum 0, Wrong season"
			),
			vec![],
		),
		// Names that open no rejection of a release are formats, even words that open the
		// rejection of a file.
		(
			format!(
				"{release}Custom Formats x265, Example Format have score -1 below Series \
				 profile minimum 0, Wrong season"
			),
			vec![Family::Score, Family::PackShape],
		),
		(
			format!(
				"{release}Custom Formats x265, Sample, Wrong Example have score -1 below Series \
				 profile minimum 0"
			),
			vec![Family::Score],
		),
	];
	for (line, expected) in cases {
		let classification = classify(SONARR_4, NO_FILE, &[Message::new(LOG, &line)]);

		assert_eq!(families(&classification), expected, "{line}");
		assert_eq!(
			classification.unknown.len(),
			usize::from(expected.is_empty()),
			"{line}"
		);
	}
}

#[test]
fn a_torrent_caution_is_a_list_only_when_its_trailer_closes_the_line() {
	let head = "Torrent for 'Example' rejected: Caution:\nFound executables with extensions: .exe";
	let cases = [
		(
			format!("{head}. Blocklisting release."),
			vec![Family::ExecutableOrDangerous],
		),
		(head.to_owned(), vec![]),
		(format!("{head}. Blocklisting release. Sample"), vec![]),
	];
	for (line, expected) in cases {
		let classification = classify(SONARR_5, NO_FILE, &[Message::new(LOG, &line)]);

		assert_eq!(families(&classification), expected, "{line}");
		assert_eq!(
			classification.unknown.len(),
			usize::from(expected.is_empty()),
			"{line}"
		);
	}
}

#[test]
fn a_reworded_message_belongs_to_the_version_that_words_it_so() {
	let old = "Multi-season releases are not supported";
	let new = "Multi-season release, not grabbed automatically. Grab it from interactive search \
	           to import all seasons";
	let cases = [
		(SONARR_4, old, true),
		(SONARR_4, new, false),
		(SONARR_5, old, false),
		(SONARR_5, new, true),
	];
	for (origin, text, known) in cases {
		let classification = classify(origin, NO_FILE, &[Message::new(RELEASE, text)]);

		let expected: &[Family] = if known { &[Family::PackShape] } else { &[] };
		assert_eq!(families(&classification), expected, "{origin:?} {text}");
		assert_eq!(
			classification.unknown.len(),
			usize::from(!known),
			"{origin:?} {text}"
		);
	}
}

#[test]
fn each_app_is_read_in_its_own_words() {
	let cases = [
		(SONARR_4, "Unknown Series", true),
		(SONARR_4, "Unknown Movie", false),
		(RADARR_7, "Unknown Movie", true),
		(RADARR_7, "Unknown Series", false),
		(
			SONARR_4,
			"Episode file already imported at 12/01/2025",
			true,
		),
		(
			RADARR_7,
			"Episode file already imported at 12/01/2025",
			false,
		),
		(RADARR_7, "Movie file already imported at 12/01/2025", true),
	];
	for (origin, text, known) in cases {
		let classification = classify(origin, HAS_FILE, &[Message::new(IMPORT, text)]);

		assert_eq!(
			classification.findings.len(),
			usize::from(known),
			"{origin:?} {text}"
		);
		assert_eq!(
			classification.unknown.len(),
			usize::from(!known),
			"{origin:?} {text}"
		);
	}
}

#[test]
fn an_unknown_version_falls_back_to_the_nearest_set_and_says_so() {
	let old = "Multi-season releases are not supported";
	let new = "Multi-season release, not grabbed automatically. Grab it from interactive search \
	           to import all seasons";
	let movie = "Unknown Movie. Unable to match to correct movie using release title.";
	let unversioned = |app| Origin { app, version: None };
	let cases = [
		// (who speaks, the set that is used, how it fits, a message that set knows)
		(SONARR_4, SONARR_4, Fit::Exact, old),
		(origin(App::Sonarr, 4, 9, 0, 1), SONARR_4, Fit::Exact, old),
		(
			origin(App::Sonarr, 3, 0, 10, 1567),
			SONARR_4,
			Fit::Fallback,
			old,
		),
		(origin(App::Sonarr, 5, 3, 1, 0), SONARR_5, Fit::Exact, new),
		(
			origin(App::Sonarr, 6, 0, 0, 0),
			SONARR_5,
			Fit::Fallback,
			new,
		),
		(unversioned(App::Sonarr), SONARR_5, Fit::Fallback, new),
		(
			origin(App::Radarr, 6, 4, 4, 10685),
			RADARR_7,
			Fit::Fallback,
			movie,
		),
		(
			origin(App::Radarr, 8, 0, 0, 0),
			RADARR_7,
			Fit::Fallback,
			movie,
		),
		(unversioned(App::Radarr), RADARR_7, Fit::Fallback, movie),
	];
	for (speaker, set, fit, text) in cases {
		let classification = classify(speaker, NO_FILE, &[Message::new(RELEASE, text)]);

		assert_eq!(
			classification.wording,
			Wording {
				app: speaker.app,
				read_from: set.version.unwrap_or(AppVersion::new(0, 0, 0, 0)),
				fit,
			},
			"{speaker:?}"
		);
		assert_eq!(classification.findings.len(), 1, "{speaker:?} {text}");
	}
}

#[test]
fn a_template_reads_a_message_only_whole_from_its_start_and_for_its_source() {
	let cases = [
		// A verdict is the whole message, not a word in passing.
		(IMPORT, "This is not a Sample", "this is not a {}"),
		(IMPORT, "Sample files found", "sample files found"),
		(
			RELEASE,
			"This is not a Full season pack",
			"this is not a full season pack",
		),
		(
			RELEASE,
			"Wrong season for Example Show",
			"wrong season for {}",
		),
		// A template is read from the start of the message.
		(RELEASE, "Example Show Unknown Series", "{}"),
		(
			RELEASE,
			"There are not enough seeders",
			"{} are not enough seeders",
		),
		// What is said of a file means nothing on a release, and the other way round.
		(RELEASE, "Unable to parse file", "unable to parse file"),
		(RELEASE, "Sample", "sample"),
		(IMPORT, "Full season pack", "full season pack"),
		(
			IMPORT,
			"HDTV-720p is not wanted in profile",
			"{} is not wanted in profile",
		),
		(
			QUEUE,
			"Recycling Bin has not been configured, deleting permanently.",
			"recycling bin has not been configured deleting permanently",
		),
	];
	for (source, text, expected) in cases {
		let classification = classify(SONARR_4, NO_FILE, &[Message::new(source, text)]);

		assert_eq!(classification.findings, [], "{text}");
		assert_eq!(skeletons(&classification), [expected], "{text}");
	}
}

#[test]
fn an_unknown_message_comes_back_as_a_skeleton() {
	let cases = [
		// A title.
		(
			"Example Show matches an alias for series with TVDB ID: 123456",
			"{} matches an alias for series with tvdb id {}",
		),
		(
			"Another Example: The Sequel (2024) matches an alias for series with TVDB ID: 7",
			"{} matches an alias for series with tvdb id {}",
		),
		// A file name and a path.
		(
			"Example.Show.S01E04.1080p.WEB.h264-GRP.mkv is still being unpacked",
			"{} is still being unpacked",
		),
		(
			r"C:\Downloads\Example Show\example.show.s01e04.mkv is still being unpacked",
			"{} is still being unpacked",
		),
		(
			"/srv/finished/Example Show (2024)/04.mkv is still being unpacked",
			"{} is still being unpacked",
		),
		// Numbers and sizes.
		(
			"1.4 GB is too big, maximum size is 900.5 MB",
			"{} is too big maximum size is {}",
		),
		(
			"Only 12 minutes old, minimum age is 30 minutes",
			"{} minutes old minimum age is {}",
		),
		// A hash.
		(
			"Has same torrent hash as 0123456789ABCDEF0123456789abcdef01234567",
			"has same torrent hash as {}",
		),
		(
			"Has same torrent hash as deadbeefdeadbeefdeadbeefdeadbeefdeadbeef",
			"has same torrent hash as {}",
		),
		// A name between quotes.
		(
			"Indexer 'Example Indexer' is blocked till 12/01/2025 18:30:00 due to failures, \
			 cannot grab release.",
			"{} is blocked till {} due to failures cannot grab release",
		),
	];
	for (text, expected) in cases {
		let classification = classify(SONARR_4, NO_FILE, &[Message::new(RELEASE, text)]);

		assert_eq!(classification.findings, [], "{text}");
		assert_eq!(skeletons(&classification), [expected], "{text}");
	}
}

#[test]
fn what_is_quoted_or_a_path_never_reaches_a_skeleton_or_moves_a_fingerprint() {
	let groups = [
		// A quoted word the apps use, and a path made of one.
		[
			"Unexpected error processing file '/release'",
			"Unexpected error processing file '/srv/finished/Example.Show.S01'",
			"Unexpected error processing file 'Пример Шоу'",
		],
		// A path in any script.
		[
			"Unexpected error processing file /release/sample/season.mkv",
			"Unexpected error processing file /загрузки/Пример.Шоу.S01/файл.mkv",
			r"Unexpected error processing file C:\Downloads\Example.Show",
		],
		// A quoted value of several words, all of them words of the apps.
		[
			"Unexpected error processing file \"Not Found Release\" is still being unpacked",
			"Unexpected error processing file \"Example\" is still being unpacked",
			"Unexpected error processing file \u{ab}Пример Шоу\u{bb} is still being unpacked",
		],
	];
	for group in groups {
		let fingerprints: BTreeSet<Option<Fingerprint>> = group
			.iter()
			.map(|text| fingerprint_of(SONARR_4, QUEUE, text))
			.collect();

		assert_eq!(fingerprints.len(), 1, "{group:?}");
		assert!(!fingerprints.contains(&None), "{group:?}");
		for text in group {
			let classification = classify(SONARR_4, NO_FILE, &[Message::new(QUEUE, text)]);
			for skeleton in skeletons(&classification) {
				assert!(!skeleton.contains("release"), "{text} -> {skeleton}");
				assert!(!skeleton.contains("found"), "{text} -> {skeleton}");
				assert!(!skeleton.contains("sample"), "{text} -> {skeleton}");
			}
		}
	}
}

#[test]
fn unknown_messages_that_differ_only_in_what_they_are_about_count_as_one() {
	let messages = [
		Message::new(
			QUEUE,
			"Example.Show.S01E04.1080p.WEB.h264-GRP.mkv is still being unpacked",
		),
		Message::new(
			QUEUE,
			"/srv/finished/Another Example (2024)/04.mkv is still being unpacked",
		),
		Message::new(QUEUE, "The Example of the Show is still being unpacked"),
		// The same words read somewhere else are counted apart.
		Message::new(IMPORT, "example.show.s01e04.mkv is still being unpacked"),
		Message::new(QUEUE, "Locked file, try again later"),
	];

	let classification = classify(RADARR_7, NO_FILE, &messages);

	let unknown: Vec<(Source, &str, usize)> = classification
		.unknown
		.iter()
		.map(|unknown| (unknown.source, unknown.skeleton.as_str(), unknown.message))
		.collect();
	assert_eq!(
		unknown,
		[
			(QUEUE, "locked file try again later", 4),
			(QUEUE, "{} is still being unpacked", 0),
			(IMPORT, "{} is still being unpacked", 3),
		]
	);
	let fingerprints: BTreeSet<Fingerprint> = classification
		.unknown
		.iter()
		.map(|unknown| unknown.fingerprint)
		.collect();
	assert_eq!(fingerprints.len(), 2);
	assert_eq!(Unknown::CAUSE.id(), "F-C5");
}

#[test]
fn a_fingerprint_is_the_same_on_every_run() {
	let message = Message::new(QUEUE, "Example.Show.S01E04.mkv is still being unpacked");

	let classification = classify(SONARR_4, NO_FILE, &[message]);

	let fingerprints: Vec<String> = classification
		.unknown
		.iter()
		.map(|unknown| unknown.fingerprint.to_string())
		.collect();
	assert_eq!(fingerprints, ["2b2900254884bce9"]);
}

#[test]
fn a_message_with_nothing_to_read_is_passed_over() {
	let messages = [
		Message::new(QUEUE, ""),
		Message::new(QUEUE, "   "),
		Message::new(RELEASE, "..."),
		Message::new(IMPORT, "[] - ()"),
	];

	let classification = classify(SONARR_4, NO_FILE, &messages);
	let nothing = classify(SONARR_4, NO_FILE, &[]);

	assert_eq!(classification.findings, []);
	assert_eq!(classification.unknown, []);
	assert_eq!(nothing.findings, []);
	assert_eq!(nothing.unknown, []);
}

#[test]
fn a_long_message_is_read_up_to_the_cap_and_said_to_be_cut() {
	let known = format!("Unknown Series for file: {}", "example.".repeat(1_000));
	let unknown = format!("{} is still being unpacked", "Example ".repeat(1_000));
	let short = "Sample";

	let classification = classify(
		SONARR_4,
		NO_FILE,
		&[
			Message::new(IMPORT, short),
			Message::new(IMPORT, &known),
			Message::new(QUEUE, &unknown),
		],
	);

	assert_eq!(classification.cut, [1, 2]);
	// A cut message is never read as complete, so the known one is unknown too.
	assert_eq!(families(&classification), [Family::Sample]);
	// The end of the unknown message was never read.
	assert_eq!(skeletons(&classification), ["{}", "{}"]);
}

#[test]
fn a_cut_message_is_never_read_as_if_it_ended_at_the_cut() {
	let pad = |text: &str, words: &str| {
		let spaces = MESSAGE_BYTES - text.len() - words.len();
		format!("{text}{}{words}", " ".repeat(spaces))
	};
	let release = "Release 'Example' from 'Example Indexer' rejected for the following reasons: \
	               Wrong season,";
	let cases = [
		// The cut falls inside "Sampled", leaving "Sample".
		(IMPORT, pad("", "Sample") + "d", vec![], vec!["sample"]),
		(
			RELEASE,
			pad("", "Wrong season") + "s",
			vec![],
			vec!["wrong season"],
		),
		// It falls right after a whole verdict, and the message goes on.
		(IMPORT, pad("", "Sample") + " files", vec![], vec!["sample"]),
		// In a list, the parts before the cut are read, and the last is not.
		(
			LOG,
			pad(release, "Sample") + "d",
			vec![Family::PackShape],
			vec!["sample"],
		),
	];
	for (source, text, expected, unknown) in cases {
		let classification = classify(SONARR_4, NO_FILE, &[Message::new(source, &text)]);

		assert_eq!(classification.cut, [0], "{source}");
		assert_eq!(families(&classification), expected, "{source}");
		assert_eq!(skeletons(&classification), unknown, "{source}");
	}

	let whole = classify(
		SONARR_4,
		NO_FILE,
		&[Message::new(IMPORT, &pad("", "Sample"))],
	);
	assert_eq!(whole.cut, Vec::<usize>::new());
	assert_eq!(families(&whole), [Family::Sample]);
}

#[test]
fn a_quote_after_punctuation_and_a_path_with_spaces_stay_in_their_slots() {
	let cases = [
		// Words of the apps in lower case read as the apps' own wherever they stand loose.
		(
			"Error:\"sample release wanted profile\" is still being unpacked",
			"{} is still being unpacked",
		),
		(
			"Error='not found release' is still being unpacked",
			"{} is still being unpacked",
		),
		(
			"Error:\"Sample Release Wanted Profile\" is still being unpacked",
			"{} is still being unpacked",
		),
		(
			"/srv/release not found wanted/sample.mkv is still being unpacked",
			"{} is still being unpacked",
		),
		(
			"/srv/finished/sample release not found wanted.mkv is still being unpacked",
			"{} is still being unpacked",
		),
		(
			r"C:\Downloads\not found release wanted\Sample.mkv is still being unpacked",
			"{} is still being unpacked",
		),
		// An apostrophe after a letter opens nothing.
		(
			"Example's file is still being unpacked",
			"{} file is still being unpacked",
		),
	];
	for (text, expected) in cases {
		let classification = classify(SONARR_4, NO_FILE, &[Message::new(QUEUE, text)]);

		assert_eq!(skeletons(&classification), [expected], "{text}");
	}
}

#[test]
fn the_debug_output_of_an_unknown_leaves_its_skeleton_and_fingerprint_out() {
	let classification = classify(
		SONARR_4,
		NO_FILE,
		&[Message::new(QUEUE, "Locked file, try again later")],
	);

	let printed = format!("{classification:?}");

	assert_eq!(skeletons(&classification), ["locked file try again later"]);
	assert!(!printed.contains("locked"), "{printed}");
	assert!(!printed.contains("ingerprint"), "{printed}");
	for unknown in &classification.unknown {
		let hash = unknown.fingerprint.as_u64();
		assert!(!printed.contains(&hash.to_string()), "{printed}");
		assert!(!printed.contains(&format!("{hash:x}")), "{printed}");
		assert!(printed.contains("Unknown"), "{printed}");
	}
}

/// The steps a classification of one message takes, with the dictionary already built.
fn steps_for(origin: Origin, source: Source, text: &str) -> usize {
	let warm_up = classify(origin, NO_FILE, &[]);
	assert_eq!(warm_up.findings, []);
	steps::take();
	let classification = classify(origin, NO_FILE, &[Message::new(source, text)]);
	assert!(classification.cut.is_empty(), "{}", text.len());
	steps::take()
}

#[test]
fn the_work_on_a_message_grows_with_its_length_and_not_with_its_square() {
	let release = "Release 'Example' from 'Example Indexer' rejected for the following reasons: ";
	let file = "File rejected for the following reasons: ";
	let torrent = "Torrent for 'Example' rejected: Caution:\n";
	// (who speaks, where, what opens the message, what repeats in it)
	let cases = [
		(SONARR_5, RELEASE, "", "Custom Formats "),
		// Each sentence is a place a template could start, and none of them ends.
		(SONARR_5, RELEASE, "", "Custom Formats. "),
		(RADARR_7, RELEASE, "", "Custom Formats. "),
		(SONARR_5, RELEASE, "", "Custom Formats x have score "),
		(SONARR_5, RELEASE, "", "1 "),
		(SONARR_5, RELEASE, "", "1.4 GB is "),
		(RADARR_7, RELEASE, "", "English is "),
		(SONARR_5, QUEUE, "", "[a "),
		(SONARR_5, QUEUE, "", "a is not a valid local path "),
		(SONARR_5, QUEUE, "", "Sample. "),
		(SONARR_5, IMPORT, "", "'a "),
		(SONARR_5, IMPORT, "", "(a "),
		(SONARR_5, LOG, release, "Wrong season, "),
		(
			SONARR_5,
			LOG,
			release,
			"HDTV-720p is not wanted in profile, ",
		),
		(SONARR_5, LOG, release, "Custom Formats x, "),
		(SONARR_5, LOG, release, "Custom Formats. "),
		(SONARR_5, LOG, release, "Custom Formats x, Wrong season, "),
		(
			SONARR_5,
			LOG,
			release,
			"Custom Formats x, Wrong season have score 1 below ",
		),
		(
			SONARR_5,
			LOG,
			release,
			"Custom Formats x, HDTV is not wanted in profile, ",
		),
		(
			SONARR_5,
			LOG,
			release,
			"Release in queue and Quality Profile 'a, ",
		),
		(RADARR_7, LOG, release, "English is wanted, but found a, "),
		(SONARR_5, QUEUE, "", "a:\"b "),
		(SONARR_5, QUEUE, "", "/a b.c "),
		(
			SONARR_5,
			LOG,
			release,
			"Release in queue and Quality Profile 'x', ",
		),
		(SONARR_5, LOG, file, "Not enough free space, "),
		(SONARR_5, LOG, file, "[a, "),
		(
			SONARR_5,
			LOG,
			torrent,
			"Found executables with extensions: .exe\n",
		),
		(
			SONARR_5,
			LOG,
			"",
			"Release rejected for the following reasons ",
		),
	];
	for (origin, source, opening, repeated) in cases {
		let text = |bytes: usize| {
			let count = (bytes - opening.len()) / repeated.len();
			format!("{opening}{}", repeated.repeat(count))
		};
		let quarter = text(MESSAGE_BYTES / 4);
		let whole = text(MESSAGE_BYTES);

		let few = steps_for(origin, source, &quarter);
		let many = steps_for(origin, source, &whole);

		// Four times the text is about four times the work; its square would be sixteen.
		assert!(many <= few * 5, "{repeated:?}: {few} then {many}");
		assert!(
			many <= whole.len() * 64,
			"{repeated:?}: {many} for {}",
			whole.len()
		);
	}
}

fn any_source() -> impl Strategy<Value = Source> {
	select(vec![QUEUE, RELEASE, IMPORT, LOG])
}

fn any_origin() -> impl Strategy<Value = Origin> {
	let app = select(vec![App::Sonarr, App::Radarr]);
	let version = proptest::option::of(
		(0_u32..10, 0_u32..3, 0_u32..30, any::<u32>())
			.prop_map(|(major, minor, patch, build)| AppVersion::new(major, minor, patch, build)),
	);
	(app, version).prop_map(|(app, version)| Origin { app, version })
}

fn any_facts() -> impl Strategy<Value = Facts> {
	select(vec![HAS_FILE, NO_FILE, UNKNOWN_FILE])
}

/// Any text at all, and now and then a message of the table with something around it or a
/// log line that lists some, so that the known paths are walked too.
fn any_text() -> impl Strategy<Value = String> {
	let anything = ".{0,200}";
	let message = (
		select(CASES.iter().map(|case| case.message).collect::<Vec<_>>()),
		0_usize..3,
	)
		.prop_map(|(message, round)| fill(message, round));
	let around_a_message = (".{0,20}", message.clone(), ".{0,20}")
		.prop_map(|(before, message, after)| format!("{before}{message}{after}"));
	let a_list = (
		select(vec![
			"Release '{release}' from 'Example Indexer' rejected for the following reasons: ",
			"File rejected for the following reasons: ",
		]),
		proptest::collection::vec(message, 1..4),
	)
		.prop_map(|(opening, messages)| fill(&format!("{opening}{}", messages.join(", ")), 0));
	prop_oneof![3 => anything, 1 => around_a_message, 1 => a_list]
}

/// Invented words that are no words of the apps.
const INVENTED: [&str; 8] = [
	"Zorvath", "Quindle", "Ebberton", "Farlow", "Example", "Wexcombe", "Yarrowby", "Tindle",
];

/// Words of the apps, which a title or a path may be made of all the same.
const OF_THE_APPS: [&str; 10] = [
	"Release", "Sample", "Season", "Wanted", "Profile", "Found", "Queue", "Series", "Movie", "Not",
];

/// Pairs of quotes a value may stand between.
const QUOTE_PAIRS: [(&str, &str); 5] = [
	("'", "'"),
	("\"", "\""),
	("\u{ab}", "\u{bb}"),
	("[", "]"),
	("(", ")"),
];

/// Words in other scripts.
const NON_LATIN: [&str; 6] = ["Пример", "Шоу", "例え", "番組", "مثال", "Παράδειγμα"];

/// A word for a title or a path, of any of those kinds.
fn word() -> impl Strategy<Value = &'static str> {
	prop_oneof![
		select(INVENTED.to_vec()),
		select(OF_THE_APPS.to_vec()),
		select(NON_LATIN.to_vec()),
	]
}

/// What a quoted segment may hold: one word or several of any kind, a year, or any text at all
/// that has no double quote in it.
fn quoted() -> impl Strategy<Value = String> {
	prop_oneof![
		proptest::collection::vec(word(), 1..5).prop_map(|words| words.join(" ")),
		(proptest::collection::vec(word(), 1..3), 1950_u32..2030)
			.prop_map(|(words, year)| format!("{} ({year})", words.join(" "))),
		"[^\"]{0,40}",
	]
}

/// A path: segments of any kind of word, joined by dots, underscores or spaces. It ends in a
/// file name or a separator: a folder with spaces in its name at the very end is the one path
/// whose last words cannot be told from the words after it.
fn path() -> impl Strategy<Value = String> {
	(
		select(vec!["/", r"C:\", "/mnt/media/", r"\\server\share\"]),
		proptest::collection::vec(
			(
				proptest::collection::vec(word(), 1..4),
				select(vec![".", "_", " "]),
			),
			1..4,
		),
		select(vec![".mkv", ".mp4", ".S01E04.1080p.WEB-GRP", ""]),
	)
		.prop_map(|(root, segments, end)| {
			let separator = if root.contains('\\') { "\\" } else { "/" };
			let segments: Vec<String> = segments
				.iter()
				.map(|(words, joiner)| words.join(joiner))
				.collect();
			let end = if end.is_empty() { separator } else { end };
			format!("{root}{}{end}", segments.join(separator))
		})
}

fn hash() -> impl Strategy<Value = String> {
	"[0-9a-fA-F]{40}"
}

fn number() -> impl Strategy<Value = String> {
	prop_oneof![
		any::<i32>().prop_map(|number| number.to_string()),
		(
			0_u32..5000,
			0_u32..10,
			select(vec!["MB", "GB", "GiB", "KB"])
		)
			.prop_map(|(whole, tenth, unit)| format!("{whole}.{tenth} {unit}")),
	]
}

/// Unknown messages, with a hole where a value goes: `{q}` for a quoted segment, `{p}` for a
/// path, `{h}` for a hash and `{n}` for a number or a size.
const UNKNOWN_FRAMES: [&str; 8] = [
	"{p} is still being unpacked",
	"Unexpected error processing file \"{q}\"",
	"Unable to process file Error:\"{q}\" is still being unpacked",
	"Unable to process file {p}, is still being unpacked",
	"Has same torrent hash as {h}",
	"Only {n} minutes old, minimum age is {n} minutes",
	"Unable to augment information for file: \"{q}\". Series: \"{q}\" Error: {p}",
	"Failed to download release \"{q}\" from Indexer \"{q}\". Release not available",
];

/// The values for one frame: one of each kind of hole.
fn values() -> impl Strategy<Value = (String, String, String, String)> {
	(quoted(), path(), hash(), number())
}

fn fill_frame(
	frame: &str,
	(quoted, path, hash, number): &(String, String, String, String),
) -> String {
	frame
		.replace("{q}", quoted)
		.replace("{p}", path)
		.replace("{h}", hash)
		.replace("{n}", number)
}

/// Separators between the words of a message, and the punctuation around it.
fn spacing() -> impl Strategy<Value = &'static str> {
	select(vec![
		" ", "  ", " - ", ". ", "; ", ": ", ", ", "\t", " (", ") ", " \"", "\" ",
	])
}

proptest! {
	#[test]
	fn classification_never_panics_and_always_gives_the_same_answer(
		origin in any_origin(),
		facts in any_facts(),
		messages in proptest::collection::vec(
			(any_source(), any_text(), proptest::option::of("[A-Za-z ]{0,24}")),
			0..5,
		),
	) {
		let messages: Vec<Message<'_>> = messages
			.iter()
			.map(|(source, text, reason)| Message {
				source: *source,
				text,
				reason: reason.as_deref(),
			})
			.collect();

		let first = classify(origin, facts, &messages);
		let second = classify(origin, facts, &messages);

		prop_assert_eq!(&first, &second);
		prop_assert_eq!(first.wording.app, origin.app);
		for finding in &first.findings {
			prop_assert!(finding.message < messages.len());
			// Only a rejected release has an outlook, and it has one unless the fact its
			// class turns on is missing.
			prop_assert!(finding.rejection.is_some() || finding.outlook.is_none());
			prop_assert!(
				finding.rejection.is_none() || finding.outlook.is_some() || facts == UNKNOWN_FILE
			);
		}
		for unknown in &first.unknown {
			prop_assert!(unknown.message < messages.len());
			prop_assert_eq!(unknown.fingerprint, Fingerprint::of(&unknown.skeleton));
		}
		prop_assert!(first.cut.is_empty());
	}

	#[test]
	fn the_order_of_the_messages_does_not_change_what_is_found(
		origin in any_origin(),
		facts in any_facts(),
		messages in proptest::collection::vec((any_source(), any_text()), 0..5).prop_shuffle(),
	) {
		let forwards: Vec<Message<'_>> = messages
			.iter()
			.map(|(source, text)| Message::new(*source, text))
			.collect();
		let backwards: Vec<Message<'_>> = forwards.iter().rev().copied().collect();

		let first = classify(origin, facts, &forwards);
		let second = classify(origin, facts, &backwards);

		prop_assert_eq!(without_positions(&first), without_positions(&second));
		prop_assert_eq!(skeletons(&first), skeletons(&second));
	}

	#[test]
	fn a_known_message_is_known_in_any_case_and_between_any_punctuation(
		index in 0..CASES.len(),
		round in 0_usize..3,
		upper in any::<bool>(),
		before in "[ \\[(\"'«-]{0,3}",
		after in "[ \\])\"'».!-]{0,3}",
		between in proptest::collection::vec(spacing(), 64),
	) {
		let case = &CASES[index];
		let text = fill(case.message, round);
		let text = if upper { text.to_uppercase() } else { text.to_lowercase() };
		let mut spaced = String::new();
		for (index, piece) in text.split(' ').enumerate() {
			if index > 0 {
				spaced.push_str(between[index % between.len()]);
			}
			spaced.push_str(piece);
		}
		let text = format!("{before}{spaced}{after}");

		for &origin in case.origins {
			let classification = classify(origin, NO_FILE, &[Message::new(case.source, &text)]);

			prop_assert_eq!(families(&classification), [case.family], "{:?} {}", origin, text);
		}
	}

	#[test]
	fn a_fingerprint_does_not_move_with_what_stands_in_a_quote_a_path_a_number_or_a_hash(
		origin in any_origin(),
		source in any_source(),
		frame in select(UNKNOWN_FRAMES.to_vec()),
		one in values(),
		other in values(),
	) {
		let text = fill_frame(frame, &one);
		let other_text = fill_frame(frame, &other);

		let first = fingerprint_of(origin, source, &text);
		let second = fingerprint_of(origin, source, &other_text);

		prop_assert!(first.is_some(), "{}", text);
		prop_assert_eq!(first, second, "{} | {}", text, other_text);
	}

	#[test]
	fn nothing_quoted_and_no_path_reaches_a_skeleton(
		quoted in proptest::collection::vec(select(OF_THE_APPS.to_vec()), 1..6),
		path in proptest::collection::vec(select(OF_THE_APPS.to_vec()), 1..6),
		folders in proptest::collection::vec(select(OF_THE_APPS.to_vec()), 0..6),
		quote in select(QUOTE_PAIRS.to_vec()),
		lower in any::<bool>(),
	) {
		// Words of the apps in lower case read as the apps' own where they stand loose.
		let case = |words: &[&str], joiner: &str| {
			let joined = words.join(joiner);
			if lower { joined.to_lowercase() } else { joined }
		};
		// The frame holds none of the words the quote and the path are made of. The quote
		// opens right after punctuation, and the path has spaces in its folder and file names.
		let text = format!(
			"Unexpected error processing file:{}{}{} in /srv/{}/{}.mkv is still being unpacked",
			quote.0,
			case(&quoted, " "),
			quote.1,
			case(&folders, " "),
			case(&path, " "),
		);

		let skeleton = skeleton::skeleton(&text);

		for word in quoted.iter().chain(&path).chain(&folders) {
			let word = word.to_lowercase();
			prop_assert!(
				!skeleton.split(' ').any(|kept| kept == word),
				"`{}` of `{}` is in `{}`", word, text, skeleton
			);
		}
	}

	#[test]
	fn a_skeleton_is_bounded_and_holds_only_words_of_the_apps(text in ".{0,600}") {
		let skeleton = skeleton::skeleton(&text);

		let pieces: Vec<&str> = skeleton.split(' ').filter(|piece| !piece.is_empty()).collect();
		prop_assert!(pieces.len() <= skeleton::LONGEST_SKELETON, "{}", skeleton);
		for piece in &pieces {
			let fixed = *piece == skeleton::SLOT
				|| text.split_whitespace().any(|whole| {
					let core = whole.trim_matches(|c: char| !c.is_alphanumeric());
					let core = core.strip_suffix("(s").unwrap_or(core);
					vocabulary::contains(core) && core.to_ascii_lowercase() == *piece
				});
			prop_assert!(fixed, "`{}` in `{}`", piece, skeleton);
			prop_assert!(piece.len() <= 16, "`{}` in `{}`", piece, skeleton);
		}
		let two_in_a_row = [skeleton::SLOT; 2].join(" ");
		prop_assert!(!skeleton.contains(&two_in_a_row));
	}
}
