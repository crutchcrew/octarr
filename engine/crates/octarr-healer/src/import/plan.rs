//! The plan: rows to import, what is left out and why, and the verdict.

use std::collections::{BTreeMap, BTreeSet};

use crate::titles::{EpisodeId, Family, Language, PackShape};

use super::files::{self, Video};
use super::model::{EpisodeKey, ImportInput, Quality, Rejection};
use super::quality::{Provenance, Satisfied, Siblings, Want, resolve, want};
use super::text::natural;
use super::tiers::FUZZY_BUDGET;
use super::tiers::{
	ArrMatch, Confidence, Context, Mapping, MatchReason, Reading, Tier, announced_episodes,
};

/// A file that maps to wanted episodes is truncated when its duration is under this share of
/// their runtime, in percent (`F-I17`). A cut-off episode is usually far shorter than half;
/// cold opens and credits do not move a whole file below it.
pub const TRUNCATED_BELOW_PERCENT: u64 = 50;

/// What told the mapper a file is a sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SampleSign {
	/// Its name, or the folder it is in.
	Name,
	/// It is under the sample share of the median video size.
	Size,
	/// A look at its bytes.
	Hint,
}

/// Why a file is not mapped at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Exclusion {
	/// A sample (`F-I14`).
	Sample(SampleSign),
	/// A trailer, a featurette or another extra (`F-I14`).
	Extra,
	/// A subtitle file.
	Subtitle,
	/// Not a video: text, pictures, programs.
	NotVideo,
	/// An archive or a part of one (`F-I9`).
	Archive,
	/// A disc image (`F-I3`). The owner has to deal with it.
	DiscImage,
	/// A file of a DVD structure. The arr cannot import one, so the owner has to.
	DvdStructure,
	/// A stream of a Blu-ray structure other than its main feature (`F-I3`).
	SecondaryDiscStream,
}

/// A file left out before mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Excluded {
	/// The path inside the download.
	pub path: String,
	/// Why.
	pub reason: Exclusion,
}

/// One row of the proposed import: the approval table.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
	/// The path inside the download.
	pub path: String,
	/// The episodes, by the arr's ids, ascending.
	pub episode_ids: Vec<EpisodeKey>,
	/// The episodes, by season and number.
	pub episodes: Vec<EpisodeId>,
	/// The tier that placed the file.
	pub tier: Tier,
	/// How sure the placement is.
	pub confidence: Confidence,
	/// Why the file maps there.
	pub reason: MatchReason,
	/// The quality the import is made with.
	pub quality: Option<Quality>,
	/// Where the quality came from.
	pub quality_from: Provenance,
	/// The languages the import is made with.
	pub languages: Vec<Language>,
	/// Where the languages came from.
	pub languages_from: Provenance,
	/// Whether the import replaces a file the episode has: a worse one, or one that did not
	/// pass the file check.
	pub replaces_existing: bool,
	/// Set when another row maps to one of the same episodes.
	pub conflict: bool,
	/// Set when the file name announces more episodes than the row maps (`F-I15`). Such a row
	/// is never imported without approval.
	pub announces_more_episodes: bool,
}

/// What showed a file to be truncated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TruncationSign {
	/// A full-size file the arr rules a "Sample".
	ArrSample,
	/// Its duration is far under the episode's runtime.
	ShortDuration {
		/// The file's duration.
		duration_seconds: u32,
		/// The runtime of the episodes it maps to.
		runtime_seconds: u32,
	},
}

/// A full-size file that maps to wanted episodes but is cut off or damaged (`F-I17`). It is not
/// imported: the caller imports the rest, releases these episodes and searches them again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Truncated {
	/// The path inside the download.
	pub path: String,
	/// The episodes it maps to.
	pub episode_ids: Vec<EpisodeKey>,
	/// What showed it.
	pub sign: TruncationSign,
}

/// A file that maps only to episodes that keep their file (`F-I5`, `F-I8`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redundant {
	/// The path inside the download.
	pub path: String,
	/// The episodes.
	pub episode_ids: Vec<EpisodeKey>,
	/// Why they keep their file.
	pub reason: Satisfied,
}

/// A file that maps only to episodes a forced grab was not for (`F-I11`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutOfScope {
	/// The path inside the download.
	pub path: String,
	/// The episodes outside the request.
	pub episode_ids: Vec<EpisodeKey>,
}

/// Why a video file has no row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnmappedReason {
	/// No tier placed it.
	NoReading,
	/// More than one episode fits.
	Ambiguous {
		/// The episodes that fit.
		episode_ids: Vec<EpisodeKey>,
	},
	/// Its name places episodes the series does not list.
	NotInLibrary {
		/// The episodes.
		episodes: Vec<EpisodeId>,
	},
	/// It covers wanted episodes and others it may not touch: ones that keep a better file or
	/// lie outside a forced grab. Importing it would touch both.
	PartlyUnwanted {
		/// The episodes that want it.
		wanted: Vec<EpisodeKey>,
		/// The episodes that do not.
		unwanted: Vec<EpisodeKey>,
	},
	/// A low-confidence reading of a file that looks truncated.
	SuspectTruncated {
		/// The episodes it was read as.
		episode_ids: Vec<EpisodeKey>,
	},
	/// The release is still downloading and the file does not map cleanly at tiers 1 to 4;
	/// it waits for the whole release (`F-I16`).
	Deferred,
	/// The fuzzy tier ran out of its step budget before it reached the file.
	WorkLimit,
}

/// A video file with no row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unmapped {
	/// The path inside the download.
	pub path: String,
	/// Why.
	pub reason: UnmappedReason,
}

/// Why a plan needs the owner's approval (`A3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ApprovalReason {
	/// A row comes from tier 5, 6 or 7, or is a low-confidence reading.
	WeakTier,
	/// Two rows map to one episode.
	DuplicateTarget,
	/// A video file has no row.
	UnmappedVideo,
	/// A video file of the finished release is still incomplete.
	IncompleteFile,
	/// The download holds a disc image or a DVD structure.
	DiscImage,
}

/// Why a plan goes to the owner with nothing proposed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EscalateReason {
	/// Disc images or DVD structures and no other video (`F-I3`).
	DiscImageOnly,
	/// No video and no archive.
	NoVideo,
}

/// The playbook action class of a verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActionClass {
	/// Observe only.
	A0,
	/// Safe and reversible.
	A1,
	/// Automatic.
	A2,
	/// Needs the owner's approval.
	A3,
	/// The owner has to act.
	Escalate,
}

/// What to do with the plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
	/// Import the rows and release the episodes the plan lists, without asking (`A2`).
	Automatic,
	/// Show the plan to the owner (`A3`).
	Approval(Vec<ApprovalReason>),
	/// Nothing in the download is wanted (`F-I5`, `F-I11`): remove the queue row, keep the data.
	NothingWanted,
	/// Only archives (`F-I9`): blocklist the release and search again; escalate when the search
	/// finds nothing else.
	ArchiveOnly,
	/// The release is still downloading and none of its finished files can be imported yet.
	Wait,
	/// Hand it to the owner.
	Escalate(EscalateReason),
}

impl Verdict {
	/// The action class.
	#[must_use]
	pub const fn class(&self) -> ActionClass {
		match self {
			Self::Automatic | Self::ArchiveOnly => ActionClass::A2,
			Self::Approval(_) => ActionClass::A3,
			Self::NothingWanted => ActionClass::A1,
			Self::Wait => ActionClass::A0,
			Self::Escalate(_) => ActionClass::Escalate,
		}
	}
}

/// A failure cause the plan shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Cause {
	/// `F-I2`: names the arr could not read, placed by a later tier.
	UnparsedNames,
	/// `F-I3`: a disc structure.
	DiscStructure,
	/// `F-I4`: the pack lacks episodes it claims.
	IncompletePack,
	/// `F-I5`: nothing in the download is wanted.
	Redundant,
	/// `F-I7`: the arr matched by id or through its grab history.
	ArrMatchedById,
	/// `F-I8`: part of the pack is for episodes that keep their file.
	PartlyRedundant,
	/// `F-I9`: archives and no video.
	ArchiveOnly,
	/// `F-I10`: a pack named in tracker style, or one spanning seasons.
	TrackerPack,
	/// `F-I11`: a forced grab carries more than was requested.
	ForcedGrabExtra,
	/// `F-I14`: samples or extras were left out.
	SamplesOrExtras,
	/// `F-I15`: a file holds several episodes.
	MultiEpisode,
	/// `F-I16`: a pack still downloading, whose done files import early.
	UnfinishedPack,
	/// `F-I17`: a truncated file in the pack.
	Truncated,
}

impl Cause {
	/// The cause's id.
	#[must_use]
	pub const fn id(self) -> &'static str {
		match self {
			Self::UnparsedNames => "F-I2",
			Self::DiscStructure => "F-I3",
			Self::IncompletePack => "F-I4",
			Self::Redundant => "F-I5",
			Self::ArrMatchedById => "F-I7",
			Self::PartlyRedundant => "F-I8",
			Self::ArchiveOnly => "F-I9",
			Self::TrackerPack => "F-I10",
			Self::ForcedGrabExtra => "F-I11",
			Self::SamplesOrExtras => "F-I14",
			Self::MultiEpisode => "F-I15",
			Self::UnfinishedPack => "F-I16",
			Self::Truncated => "F-I17",
		}
	}
}

/// The import plan for one download.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportPlan {
	/// What to do with it.
	pub verdict: Verdict,
	/// The causes it shows, ascending.
	pub causes: Vec<Cause>,
	/// The proposed imports, in path order.
	pub rows: Vec<Row>,
	/// Files that are cut off or damaged (`F-I17`).
	pub truncated: Vec<Truncated>,
	/// Files whose episodes keep their file.
	pub redundant: Vec<Redundant>,
	/// Files a forced grab was not for (`F-I11`).
	pub out_of_scope: Vec<OutOfScope>,
	/// Video files with no row.
	pub unmapped: Vec<Unmapped>,
	/// Files left out before mapping.
	pub excluded: Vec<Excluded>,
	/// Video files still downloading (`F-I16`).
	pub pending: Vec<String>,
	/// Wanted episodes the finished release claims and no file covers (`F-I4`): release them
	/// and search again.
	pub uncovered: Vec<EpisodeKey>,
	/// Disc images and DVD structures (`F-I3`).
	pub disc_images: Vec<String>,
	/// Archives (`F-I9`).
	pub archives: Vec<String>,
}

impl ImportPlan {
	/// The episodes to release and search again: the uncovered ones and those of truncated
	/// files, ascending. An episode that an accepted row imports (a confident one at tiers 1
	/// to 4) is never among them, even when another copy of it is truncated; a guess awaiting
	/// approval does not hold the search back.
	#[must_use]
	pub fn episodes_to_search(&self) -> Vec<EpisodeKey> {
		let mut keys: BTreeSet<EpisodeKey> = self.uncovered.iter().copied().collect();
		for truncated in &self.truncated {
			keys.extend(truncated.episode_ids.iter().copied());
		}
		let accepted = self
			.rows
			.iter()
			.filter(|row| row.tier.is_automatic() && row.confidence == Confidence::High);
		for row in accepted {
			for key in &row.episode_ids {
				keys.remove(key);
			}
		}
		keys.into_iter().collect()
	}
}

/// Maps a download to the episodes of its series and decides what to do with it.
///
/// Pure: it reads what it is given and nothing else. It never panics, and its work is bounded:
/// names are read up to the parser's limit, fuzzy titles are compared in at most a few
/// hundred characters, ranges are looked up rather than walked, and the fuzzy tier stops after
/// a fixed number of steps per download.
#[must_use]
pub fn plan(input: &ImportInput) -> ImportPlan {
	plan_with_budget(input, FUZZY_BUDGET)
}

/// [`plan`] with the fuzzy tier given `budget` steps.
pub(super) fn plan_with_budget(input: &ImportInput, budget: u64) -> ImportPlan {
	let sorted = files::sort(input);
	let context = Context::new(input);
	let finished = input.release.finished;

	let mut readings: Vec<Reading> = sorted
		.videos
		.iter()
		.map(|video| context.read(video))
		.collect();

	// Tiers 6 and 7 only run on a finished release: a file of an unfinished one imports early
	// only when it maps cleanly at tiers 1 to 4 (`F-I16`).
	if finished {
		let mut budget = budget;
		for (video, reading) in sorted.videos.iter().zip(readings.iter_mut()) {
			// A file named sample is read by its name alone, to tell whether it is cut off.
			if *reading != Reading::None || video.named_sample {
				continue;
			}
			// Once the budget is spent, no file is matched by a guess: each goes to the owner.
			*reading = context
				.fuzzy(video, &mut budget)
				.unwrap_or(Reading::OutOfBudget);
		}
		// A file named sample claims nothing: it either is cut off or is left out, and the real
		// file for its episode may still be placed by order.
		let claimed: BTreeSet<usize> = readings
			.iter()
			.zip(&sorted.videos)
			.filter(|(_, video)| !video.named_sample)
			.flat_map(|(reading, _)| match reading {
				Reading::Mapped(mapping) => mapping.targets.clone(),
				Reading::Ambiguous(targets) => targets.clone(),
				Reading::NotInLibrary(_) | Reading::None | Reading::OutOfBudget => Vec::new(),
			})
			.collect();
		let open: Vec<usize> = (0..readings.len())
			.filter(|index| {
				readings.get(*index) == Some(&Reading::None)
					&& sorted
						.videos
						.get(*index)
						.is_some_and(|video| !video.named_sample)
			})
			.collect();
		let open_videos: Vec<&Video<'_>> = open
			.iter()
			.filter_map(|index| sorted.videos.get(*index))
			.collect();
		let ordered = context.order(&open_videos, &claimed);
		for (index, reading) in open.into_iter().zip(ordered) {
			if let Some(slot) = readings.get_mut(index) {
				*slot = reading;
			}
		}
	}

	let siblings = Siblings::new(
		sorted
			.videos
			.iter()
			.filter(|video| !video.named_sample)
			.filter_map(|video| video.candidate),
	);

	let mut plan = ImportPlan {
		verdict: Verdict::Wait,
		causes: Vec::new(),
		rows: Vec::new(),
		truncated: Vec::new(),
		redundant: Vec::new(),
		out_of_scope: Vec::new(),
		unmapped: Vec::new(),
		excluded: sorted.excluded.clone(),
		pending: sorted.pending.clone(),
		uncovered: Vec::new(),
		disc_images: sorted.disc_images.clone(),
		archives: sorted.archives.clone(),
	};
	let mut causes: BTreeSet<Cause> = BTreeSet::new();

	for (video, reading) in sorted.videos.iter().zip(readings) {
		if video.named_sample {
			place_named_sample(input, &context, video, reading, &siblings, &mut plan);
		} else {
			place(
				input,
				&context,
				video,
				reading,
				&siblings,
				&mut plan,
				&mut causes,
			);
		}
	}
	plan.excluded.sort_by(|a, b| natural(&a.path, &b.path));

	mark_conflicts(&mut plan.rows);
	if !finished {
		defer_unclean(&mut plan);
	}
	if finished {
		plan.uncovered = uncovered(input, &context, &plan);
	}
	plan.verdict = verdict(&sorted.videos, finished, &plan);
	collect_causes(finished, &context, &sorted, &plan, &mut causes);
	plan.causes = causes.into_iter().collect();
	plan
}

/// Turns one reading into a row or a finding.
fn place(
	input: &ImportInput,
	context: &Context<'_>,
	video: &Video<'_>,
	reading: Reading,
	siblings: &Siblings<'_>,
	plan: &mut ImportPlan,
	causes: &mut BTreeSet<Cause>,
) {
	let path = video.path.clone();
	let keys = |targets: &[usize]| episode_keys(context, targets);
	let mapping = match reading {
		Reading::Mapped(mapping) => mapping,
		Reading::Ambiguous(targets) => {
			let episode_ids = keys(&targets);
			let reason = UnmappedReason::Ambiguous { episode_ids };
			plan.unmapped.push(Unmapped { path, reason });
			return;
		}
		Reading::NotInLibrary(episodes) => {
			let reason = UnmappedReason::NotInLibrary { episodes };
			plan.unmapped.push(Unmapped { path, reason });
			return;
		}
		Reading::OutOfBudget => {
			let reason = UnmappedReason::WorkLimit;
			plan.unmapped.push(Unmapped { path, reason });
			return;
		}
		Reading::None => {
			let reason = if input.release.finished {
				UnmappedReason::NoReading
			} else {
				UnmappedReason::Deferred
			};
			plan.unmapped.push(Unmapped { path, reason });
			return;
		}
	};

	note_causes(video, &mapping, causes);

	let resolved = resolve(
		video.candidate,
		siblings,
		&context.release,
		video.file.media.as_ref(),
	);
	let Split {
		wanted,
		satisfied,
		outside,
		replaces,
	} = split(input, context, &mapping.targets, resolved.quality.as_ref());

	if wanted.is_empty() {
		nothing_wanted(context, path, &mapping, &satisfied, &outside, plan);
		return;
	}
	if wanted.len() < mapping.targets.len() {
		let unwanted: Vec<usize> = satisfied
			.iter()
			.map(|(index, _)| *index)
			.chain(outside)
			.collect();
		plan.unmapped.push(Unmapped {
			path,
			reason: UnmappedReason::PartlyUnwanted {
				wanted: keys(&wanted),
				unwanted: keys(&unwanted),
			},
		});
		return;
	}

	if let Some(sign) = truncation(context, video, &wanted) {
		let episode_ids = keys(&wanted);
		if mapping.tier.is_automatic() && mapping.confidence == Confidence::High {
			plan.truncated.push(Truncated {
				path,
				episode_ids,
				sign,
			});
		} else {
			plan.unmapped.push(Unmapped {
				path,
				reason: UnmappedReason::SuspectTruncated { episode_ids },
			});
		}
		return;
	}

	let mut episodes: Vec<EpisodeId> = wanted
		.iter()
		.filter_map(|index| context.episodes.get(*index).map(|episode| episode.number))
		.collect();
	episodes.sort_unstable();
	plan.rows.push(Row {
		path,
		episode_ids: keys(&wanted),
		episodes,
		tier: mapping.tier,
		confidence: mapping.confidence,
		reason: mapping.reason,
		quality: resolved.quality,
		quality_from: resolved.quality_from,
		languages: resolved.languages,
		languages_from: resolved.languages_from,
		replaces_existing: replaces,
		conflict: false,
		announces_more_episodes: announced_episodes(&video.name)
			.is_some_and(|announced| (wanted.len() as u64) < announced),
	});
}

/// A file whose name says sample: a cut-off episode when it maps cleanly to wanted episodes and
/// shows a sign of truncation (`F-I17`), a sample otherwise.
fn place_named_sample(
	input: &ImportInput,
	context: &Context<'_>,
	video: &Video<'_>,
	reading: Reading,
	siblings: &Siblings<'_>,
	plan: &mut ImportPlan,
) {
	let path = video.path.clone();
	let truncated = match reading {
		Reading::Mapped(mapping)
			if mapping.tier.is_automatic() && mapping.confidence == Confidence::High =>
		{
			let resolved = resolve(
				video.candidate,
				siblings,
				&context.release,
				video.file.media.as_ref(),
			);
			let split = split(input, context, &mapping.targets, resolved.quality.as_ref());
			let all_wanted = split.wanted.len() == mapping.targets.len();
			truncation(context, video, &split.wanted)
				.filter(|_| all_wanted)
				.map(|sign| Truncated {
					path: path.clone(),
					episode_ids: episode_keys(context, &split.wanted),
					sign,
				})
		}
		_ => None,
	};
	match truncated {
		Some(truncated) => plan.truncated.push(truncated),
		None => plan.excluded.push(Excluded {
			path,
			reason: Exclusion::Sample(SampleSign::Name),
		}),
	}
}

/// Files whose episodes want nothing from them: redundant, or outside a forced grab.
fn nothing_wanted(
	context: &Context<'_>,
	path: String,
	mapping: &Mapping,
	satisfied: &[(usize, Satisfied)],
	outside: &[usize],
	plan: &mut ImportPlan,
) {
	if outside.is_empty() {
		let reason = if satisfied
			.iter()
			.all(|(_, reason)| *reason == Satisfied::EqualOrBetter)
		{
			Satisfied::EqualOrBetter
		} else {
			Satisfied::Unranked
		};
		plan.redundant.push(Redundant {
			path,
			episode_ids: episode_keys(context, &mapping.targets),
			reason,
		});
	} else {
		plan.out_of_scope.push(OutOfScope {
			path,
			episode_ids: episode_keys(context, outside),
		});
	}
}

fn note_causes(video: &Video<'_>, mapping: &Mapping, causes: &mut BTreeSet<Cause>) {
	if mapping.targets.len() > 1 {
		causes.insert(Cause::MultiEpisode);
	}
	if let MatchReason::Arr(ArrMatch::MatchedById | ArrMatch::GrabHistory) = mapping.reason {
		causes.insert(Cause::ArrMatchedById);
	}
	let unparsed = video
		.candidate
		.is_some_and(|candidate| candidate.rejections.iter().any(Rejection::is_parse_failure));
	if unparsed || (!video.disc && mapping.tier > Tier::Numbers) {
		causes.insert(Cause::UnparsedNames);
	}
}

/// The episodes of a reading, sorted by what they make of the file.
struct Split {
	/// In scope and wanting it.
	wanted: Vec<usize>,
	/// In scope and keeping their file.
	satisfied: Vec<(usize, Satisfied)>,
	/// Outside a forced grab's request.
	outside: Vec<usize>,
	/// Whether a wanted episode has a file the import replaces.
	replaces: bool,
}

fn split(
	input: &ImportInput,
	context: &Context<'_>,
	targets: &[usize],
	quality: Option<&Quality>,
) -> Split {
	let mut out = Split {
		wanted: Vec::new(),
		satisfied: Vec::new(),
		outside: Vec::new(),
		replaces: false,
	};
	for index in targets {
		let Some(episode) = context.episodes.get(*index) else {
			continue;
		};
		let in_scope = input
			.requested_episodes
			.as_ref()
			.is_none_or(|requested| requested.contains(&episode.id));
		match (in_scope, want(episode, quality, &input.profile)) {
			(false, _) => out.outside.push(*index),
			(true, Want::Satisfied(reason)) => out.satisfied.push((*index, reason)),
			(true, wants) => {
				out.replaces |= wants.replaces();
				out.wanted.push(*index);
			}
		}
	}
	out
}

/// The arr's ids of the episodes at `targets`, ascending.
fn episode_keys(context: &Context<'_>, targets: &[usize]) -> Vec<EpisodeKey> {
	let mut keys: Vec<EpisodeKey> = targets
		.iter()
		.filter_map(|index| context.episodes.get(*index).map(|episode| episode.id))
		.collect();
	keys.sort_unstable();
	keys.dedup();
	keys
}

/// Whether a full-size file that maps to wanted episodes is cut off (`F-I17`): the arr's verdict
/// on it is "Sample", or its duration is under [`TRUNCATED_BELOW_PERCENT`] of their runtime.
fn truncation(
	context: &Context<'_>,
	video: &Video<'_>,
	wanted: &[usize],
) -> Option<TruncationSign> {
	if video.arr_sample() {
		return Some(TruncationSign::ArrSample);
	}
	let duration = video.file.media.as_ref()?.duration_seconds?;
	let runtime_minutes: u64 = wanted
		.iter()
		.map(|index| {
			context
				.episodes
				.get(*index)
				.and_then(|episode| episode.runtime_minutes)
				.map(u64::from)
		})
		.sum::<Option<u64>>()?;
	let runtime_seconds = runtime_minutes * 60;
	(u64::from(duration) * 100 < runtime_seconds * TRUNCATED_BELOW_PERCENT).then(|| {
		TruncationSign::ShortDuration {
			duration_seconds: duration,
			runtime_seconds: u32::try_from(runtime_seconds).unwrap_or(u32::MAX),
		}
	})
}

fn mark_conflicts(rows: &mut [Row]) {
	let mut count: BTreeMap<EpisodeKey, usize> = BTreeMap::new();
	for row in rows.iter() {
		for key in &row.episode_ids {
			*count.entry(*key).or_default() += 1;
		}
	}
	for row in rows.iter_mut() {
		row.conflict = row
			.episode_ids
			.iter()
			.any(|key| count.get(key).is_some_and(|n| *n > 1));
	}
	rows.sort_by(|a, b| natural(&a.path, &b.path));
}

/// While the release downloads, only rows that map cleanly at tiers 1 to 4 stay (`F-I16`).
fn defer_unclean(plan: &mut ImportPlan) {
	let (clean, unclean): (Vec<Row>, Vec<Row>) =
		std::mem::take(&mut plan.rows).into_iter().partition(|row| {
			row.tier.is_automatic() && row.confidence == Confidence::High && !row.conflict
		});
	plan.rows = clean;
	for row in unclean {
		plan.unmapped.push(Unmapped {
			path: row.path,
			reason: UnmappedReason::Deferred,
		});
	}
	plan.unmapped.sort_by(|a, b| natural(&a.path, &b.path));
}

/// The wanted episodes the release claims that no file covers (`F-I4`). Without a reading of
/// the release, a forced grab's request stands in for it.
fn uncovered(input: &ImportInput, context: &Context<'_>, plan: &ImportPlan) -> Vec<EpisodeKey> {
	let claimed: Vec<EpisodeKey> = match &context.carried {
		Some(carried) => context
			.within(&carried.slices)
			.into_iter()
			.filter_map(|index| context.episodes.get(index).map(|episode| episode.id))
			.collect(),
		None => input.requested_episodes.iter().flatten().copied().collect(),
	};
	let mut covered: BTreeSet<EpisodeKey> = BTreeSet::new();
	for row in &plan.rows {
		covered.extend(row.episode_ids.iter().copied());
	}
	for truncated in &plan.truncated {
		covered.extend(truncated.episode_ids.iter().copied());
	}
	for unmapped in &plan.unmapped {
		match &unmapped.reason {
			UnmappedReason::Ambiguous { episode_ids }
			| UnmappedReason::SuspectTruncated { episode_ids } => {
				covered.extend(episode_ids.iter().copied());
			}
			UnmappedReason::PartlyUnwanted { wanted, .. } => covered.extend(wanted.iter().copied()),
			UnmappedReason::NoReading
			| UnmappedReason::NotInLibrary { .. }
			| UnmappedReason::Deferred
			| UnmappedReason::WorkLimit => {}
		}
	}
	let mut keys: Vec<EpisodeKey> = claimed
		.into_iter()
		.filter(|key| !covered.contains(key))
		.filter(|key| {
			input
				.requested_episodes
				.as_ref()
				.is_none_or(|requested| requested.contains(key))
		})
		.filter(|key| {
			context
				.by_key(*key)
				.and_then(|index| context.episodes.get(index))
				.is_some_and(|episode| match episode.existing {
					super::model::ExistingFile::None => true,
					super::model::ExistingFile::Present {
						failed_file_check, ..
					} => failed_file_check,
				})
		})
		.collect();
	keys.sort_unstable();
	keys.dedup();
	keys
}

fn verdict(videos: &[Video<'_>], finished: bool, plan: &ImportPlan) -> Verdict {
	// A file named sample is video only when it turned out to be a cut-off episode.
	let has_video = videos.iter().any(|video| !video.named_sample)
		|| !plan.truncated.is_empty()
		|| !plan.pending.is_empty();
	if !finished {
		return match (plan.rows.is_empty(), plan.disc_images.is_empty()) {
			(true, _) => Verdict::Wait,
			(false, true) => Verdict::Automatic,
			(false, false) => Verdict::Approval(vec![ApprovalReason::DiscImage]),
		};
	}
	if !has_video {
		return if !plan.disc_images.is_empty() {
			Verdict::Escalate(EscalateReason::DiscImageOnly)
		} else if !plan.archives.is_empty() {
			Verdict::ArchiveOnly
		} else {
			Verdict::Escalate(EscalateReason::NoVideo)
		};
	}

	let mut reasons: BTreeSet<ApprovalReason> = BTreeSet::new();
	if plan
		.rows
		.iter()
		.any(|row| !row.tier.is_automatic() || row.confidence == Confidence::Low)
	{
		reasons.insert(ApprovalReason::WeakTier);
	}
	if plan.rows.iter().any(|row| row.conflict) {
		reasons.insert(ApprovalReason::DuplicateTarget);
	}
	if !plan.unmapped.is_empty() {
		reasons.insert(ApprovalReason::UnmappedVideo);
	}
	if !plan.pending.is_empty() {
		reasons.insert(ApprovalReason::IncompleteFile);
	}
	if !plan.disc_images.is_empty() {
		reasons.insert(ApprovalReason::DiscImage);
	}
	if !reasons.is_empty() {
		return Verdict::Approval(reasons.into_iter().collect());
	}
	let acts = !plan.rows.is_empty() || !plan.truncated.is_empty() || !plan.uncovered.is_empty();
	if acts {
		Verdict::Automatic
	} else {
		Verdict::NothingWanted
	}
}

fn collect_causes(
	finished: bool,
	context: &Context<'_>,
	sorted: &files::Sorted<'_>,
	plan: &ImportPlan,
	causes: &mut BTreeSet<Cause>,
) {
	if sorted.discs || !plan.disc_images.is_empty() {
		causes.insert(Cause::DiscStructure);
	}
	if !plan.uncovered.is_empty() {
		causes.insert(Cause::IncompletePack);
	}
	if !plan.redundant.is_empty() {
		causes.insert(if plan.rows.is_empty() {
			Cause::Redundant
		} else {
			Cause::PartlyRedundant
		});
	}
	if plan.verdict == Verdict::ArchiveOnly {
		causes.insert(Cause::ArchiveOnly);
	}
	let release = &context.release;
	if release.family == Family::Tracker
		|| matches!(
			release.shape,
			PackShape::MultiSeasonPack | PackShape::CompleteSeries
		) {
		causes.insert(Cause::TrackerPack);
	}
	if !plan.out_of_scope.is_empty() {
		causes.insert(Cause::ForcedGrabExtra);
	}
	if plan
		.excluded
		.iter()
		.any(|excluded| matches!(excluded.reason, Exclusion::Sample(_) | Exclusion::Extra))
	{
		causes.insert(Cause::SamplesOrExtras);
	}
	if plan
		.unmapped
		.iter()
		.any(|unmapped| matches!(&unmapped.reason, UnmappedReason::PartlyUnwanted { .. }))
	{
		causes.insert(Cause::MultiEpisode);
	}
	if !finished && !plan.pending.is_empty() {
		causes.insert(Cause::UnfinishedPack);
	}
	if !plan.truncated.is_empty() {
		causes.insert(Cause::Truncated);
	}
}
