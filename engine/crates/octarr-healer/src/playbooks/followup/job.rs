//! The outcome pass: what happened after each import.
//!
//! It reads the library as the reconcile pass stored it, and the media server, the subtitle
//! manager, the request app and the download clients, and hands each check of
//! [`crate::outcomes`] what it needs. What it finds is kept in the healer's own tables; what it
//! would change goes to the action kernel as a proposal of one of the playbooks, once per fact.
//! It never writes to an app itself.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use octarr_core::actions::{OutcomeKind, Proposal, Target};
use octarr_core::jobs::{JobContext, JobError};
use octarr_core::log;
use octarr_core::service::Context;
use octarr_tentacles::Instant;
use octarr_tentacles::bazarr::Bazarr;
use octarr_tentacles::download::TransferState;
use octarr_tentacles::jellyfin::{Item, ItemKind, Jellyfin};
use octarr_tentacles::seerr::{self as seerr_api, Seerr};
use octarr_tentacles::sonarr::{SeriesStatus, Sonarr};
use serde_json::json;

use super::hook::{HookStatus, event_id};
use super::store::{
	self, ArrFile, Finding, Placements, Proposed, SeenFile, SpaceRow, SwapRow, VerdictRow,
};
use super::transfers;
use super::web::{Link, MergeView, RequestTimeline, SeriesRef, StageStamp};
use super::{
	BAZARR_SEARCH, JELLYFIN_REFRESH, MERGE_IMPORT, MERGE_RETIRE, Outcomes, SPACE_REMOVE,
	SWARM_SWAP, covers, handlers,
};
use crate::media::{Language, LanguageCode, LanguageSource};
use crate::outcomes::{
	ArrRecord, AudioTrack, CompletedImport, DiskStat, EmbeddedTitles, Ending, EpisodeMatch,
	EpisodeNumber, EpisodeRecord, EpisodeSpan, EventKind, Extraction, FileCheck, FileFlag, FileId,
	FileRecord, ImportedFile, ItemProgress, LibraryFile, LibraryFinding, LibrarySnapshot,
	MediaItem, MediaStatus, MediaVisibility, MergePolicy, MigrationStep, OutageReason,
	PresencePolicy, ProviderIds, ReclaimReason, ReplacedFile, RequestEvent, RequestFinding,
	RequestPolicy, RequestScope, RequestSnapshot, RequestStatus, SeriesRecord, Stage, Strikes,
	SubtitleAction, SubtitleManager, SubtitlePolicy, SubtitleRequirement, SubtitleTrack,
	SubtitleVerdict, Superseder, SwapProposal, Timeline, TransferFacts, TransferHash,
	TransferVerdict, check_file, check_library, explain_gaps, import_hook_event, prepare_migration,
	subtitle_coverage, transfer_verdicts, upgrade_follow_up,
};
use crate::service::Shared;
use crate::state::{ItemKey, Timestamp};

/// The job's name.
pub const OUTCOMES_JOB: &str = "outcomes";

/// How often the pass runs. A webhook's import makes the reconcile pass run at once, and it asks
/// for this one as it ends, so an import is followed up within a minute.
pub const OUTCOMES_EVERY: Duration = Duration::from_mins(5);

/// How long the pass may take.
pub const OUTCOMES_TIMEOUT: Duration = Duration::from_mins(4);

/// How long one read of an app may take.
pub(super) const READ: Duration = Duration::from_secs(60);

/// How many imports one pass checks; the rest wait for the next.
const IMPORTS_PER_PASS: usize = 64;

/// How many posts of the import hook one pass makes, and how long it gives them together: a
/// slow listener holds up neither the pass nor the next import for long.
const HOOKS_PER_PASS: usize = 16;
const HOOK_BUDGET: Duration = Duration::from_mins(1);

/// How many times one import is posted before the hook gives up on it, and how long the first
/// retry waits; each one after waits twice as long as the last.
const HOOK_ATTEMPTS: i64 = 5;
const HOOK_RETRY_AFTER: i64 = 5 * 60 * 1000;

/// How many finished transfers one pass reads the files of.
const DETAILS_PER_PASS: usize = 64;

/// How long a proposal that came to nothing waits before the same fact is proposed again.
const PROPOSE_AGAIN_AFTER: i64 = 6 * 60 * 60 * 1000;

/// A transfer that receives nothing collects a strike each this long, and is removed this long
/// after it stopped unless it recovers.
const STRIKE_EVERY: i64 = 6 * 60 * 60 * 1000;
const DEAD_AFTER: i64 = 24 * 60 * 60 * 1000;
const MAX_STRIKES: i64 = 4;

/// The position of a stage named `name` on the way to the library.
#[must_use]
pub fn stage_order(name: &str) -> usize {
	Stage::ALL
		.iter()
		.position(|stage| stage.as_str() == name)
		.unwrap_or(usize::MAX)
}

/// How a proposal about the series `id` of `app` is kept.
#[must_use]
pub fn series_target(app: &str, id: u64) -> String {
	format!("{app}:{id}")
}

/// How a proposal about the transfer `hash` of `client` is kept.
#[must_use]
pub fn transfer_target(client: &str, hash: &str) -> String {
	format!("{client}:{}", hash.to_ascii_lowercase())
}

pub(super) fn timestamp(ms: i64) -> Timestamp {
	Timestamp::from_unix_seconds(ms.div_euclid(1000))
}

fn millis(at: Timestamp) -> i64 {
	at.as_unix_seconds().saturating_mul(1000)
}

const fn outcome_word(kind: OutcomeKind) -> &'static str {
	match kind {
		OutcomeKind::Shadow => "shadow",
		OutcomeKind::Blocked => "blocked",
		OutcomeKind::NeedsDecision => "needs_decision",
		OutcomeKind::AlreadyDone => "already_done",
		OutcomeKind::Succeeded => "succeeded",
		OutcomeKind::Failed => "failed",
		OutcomeKind::Unverified => "unverified",
		OutcomeKind::Escalated => "escalated",
		OutcomeKind::Refused => "refused",
	}
}

/// Whether a fact proposed before, with `last` on record, is proposed again now: not while it
/// waits for its owner or is under way, not once it is done or the owner said no, and otherwise
/// only after a wait.
fn propose_again(last: Option<&Proposed>, now: i64) -> bool {
	last.is_none_or(|last| {
		!store::UNSETTLED.contains(&last.result.as_str())
			&& !matches!(
				last.result.as_str(),
				"succeeded" | "already_done" | "escalated" | "denied"
			)
			&& now - last.at >= PROPOSE_AGAIN_AFTER
	})
}

/// Whether something proposed before, with `last` on record, is proposed again now that it is
/// missing once more: as [`propose_again`], but one that was done was lost since, so it is done
/// again after the same wait.
fn lost_again(last: Option<&Proposed>, now: i64) -> bool {
	last.is_none_or(|last| {
		propose_again(Some(last), now)
			|| (matches!(last.result.as_str(), "succeeded" | "already_done")
				&& now - last.at >= PROPOSE_AGAIN_AFTER)
	})
}

/// Brings each proposal that had not settled up to where the kernel has it now: a decision
/// answered, expired or cancelled, an action carried out or failed.
///
/// # Errors
///
/// When the healer's database can't be read or written.
pub async fn settle(context: &Context) -> Result<(), octarr_core::db::DbError> {
	let db = context.db();
	for (playbook, target, proposed) in store::unsettled(db).await? {
		match context
			.actions()
			.state_of(proposed.decision.as_deref(), proposed.action.as_deref())
			.await
		{
			Ok(Some(now)) if now != proposed.result => {
				store::settle(db, playbook, target, now).await?;
			}
			Ok(_) => {}
			Err(error) => log::warn(format_args!(
				"healer: where a proposal stands was not read: {error}"
			)),
		}
	}
	Ok(())
}

/// What one pass has on hand, and what it proposed.
pub(super) struct Pass<'a> {
	pub(super) context: &'a Context,
	proposals: BTreeMap<(String, String), Proposed>,
	pub(super) now: i64,
}

impl Pass<'_> {
	/// Proposes `proposal` once for the fact `key` of `playbook`, unless it was proposed and is
	/// pending or done.
	async fn propose(&mut self, key: String, proposal: Proposal) -> Option<String> {
		let entry = (proposal.playbook.clone(), key.clone());
		if !propose_again(self.proposals.get(&entry), self.now) {
			return self.proposals.get(&entry).map(|known| known.result.clone());
		}

		self.send(key, proposal).await
	}

	/// Whether the thing `key` that `playbook` puts back is missing and due to be proposed: see
	/// [`lost_again`].
	pub(super) fn lost_again(&self, playbook: &str, key: &str) -> bool {
		let entry = (playbook.to_owned(), key.to_owned());
		lost_again(self.proposals.get(&entry), self.now)
	}

	/// Proposes `proposal` for the fact `key` and records what came of it.
	pub(super) async fn send(&mut self, key: String, proposal: Proposal) -> Option<String> {
		let playbook = proposal.playbook.clone();
		let entry = (playbook.clone(), key.clone());
		let proposed = match self.context.actions().propose(proposal).await {
			Ok(outcome) => Proposed {
				result: outcome_word(outcome.result).to_owned(),
				action: outcome.action_id,
				decision: outcome.decision_id,
				at: self.now,
			},
			Err(error) => {
				log::warn(format_args!(
					"healer: a proposal of {playbook} was not taken: {error}"
				));
				return None;
			}
		};
		let result = proposed.result.clone();
		if let Err(error) =
			store::proposed(self.context.db(), playbook, key, proposed.clone()).await
		{
			log::warn(format_args!("healer: a proposal was not recorded: {error}"));
		}
		self.proposals.insert(entry, proposed);
		Some(result)
	}
}

/// The media server as one pass read it.
pub(super) struct Media {
	pub(super) name: String,
	pub(super) items: Vec<Item>,
	snapshot: LibrarySnapshot,
	pub(super) embedded: EmbeddedTitles,
}

impl Media {
	fn by_path(&self, path: &str) -> Option<&Item> {
		self.items
			.iter()
			.find(|item| item.path.as_deref() == Some(path))
	}
}

async fn read_media(context: &Context) -> Option<Media> {
	let jellyfin = context.apps().all::<Jellyfin>().into_iter().next()?;
	let deadline = Instant::now() + READ;
	let embedded = match handlers::embedded_titles(&jellyfin.client, deadline).await {
		Some(false) => EmbeddedTitles::Disabled,
		Some(true) => EmbeddedTitles::Enabled,
		None => EmbeddedTitles::Unknown,
	};
	let (items, snapshot) = match handlers::jellyfin_items(&jellyfin.client, deadline).await {
		Ok(items) => {
			let media = items.iter().filter_map(media_item).collect();
			(
				items,
				LibrarySnapshot::Listed {
					items: media,
					complete: true,
				},
			)
		}
		Err(_) => (Vec::new(), LibrarySnapshot::Unreachable),
	};

	Some(Media {
		name: jellyfin.name.to_string(),
		items,
		snapshot,
		embedded,
	})
}

fn number(value: Option<i64>) -> Option<u32> {
	value.and_then(|value| u32::try_from(value).ok())
}

fn media_item(item: &Item) -> Option<MediaItem> {
	let path = item.path.clone()?;
	let episodes = match item.kind {
		ItemKind::Episode => {
			let first = number(item.index_number)?;
			Some(EpisodeSpan {
				season: number(item.parent_index_number)?,
				first,
				last: number(item.index_number_end).unwrap_or(first),
			})
		}
		_ => None,
	};
	// An episode carries its own ids, not its series': it is matched by path and number only
	let ids = if episodes.is_some() {
		ProviderIds::default()
	} else {
		ProviderIds {
			tvdb: item.provider_id("tvdb").and_then(|id| id.parse().ok()),
			tmdb: item.provider_id("tmdb").and_then(|id| id.parse().ok()),
			imdb: item.provider_id("imdb").map(str::to_owned),
		}
	};

	Some(MediaItem {
		id: item.id.clone(),
		path,
		name: item.name.clone().unwrap_or_default(),
		ids,
		episodes,
		has_primary_image: item.has_primary_image(),
	})
}

fn item_key(file: &ArrFile) -> ItemKey {
	match file.series_id {
		Some(series) if file.kind == "episode" => ItemKey::Episode {
			series,
			episode: file.owner_id,
		},
		_ => ItemKey::Movie {
			movie: file.owner_id,
		},
	}
}

fn item_label(file: &ArrFile) -> String {
	match file.number {
		Some((season, episode)) => format!("{} S{season:02}E{episode:02}", file.title),
		None => file.title.clone(),
	}
}

/// Languages as the arr's media info writes them: codes separated by `/`.
fn languages(raw: Option<&str>) -> Vec<Option<LanguageCode>> {
	raw.map_or_else(Vec::new, |raw| {
		raw.split('/')
			.map(str::trim)
			.filter(|part| !part.is_empty())
			.map(|part| {
				Language::new(part, LanguageSource::Iso639)
					.code
					.filter(|code| *code != LanguageCode::UNDETERMINED)
			})
			.collect()
	})
}

/// A run time as the arr's media info writes it: `h:mm:ss` or `mm:ss`.
fn run_time(raw: Option<&str>) -> Option<Duration> {
	let parts: Vec<u64> = raw?
		.trim()
		.split(':')
		.map(|part| part.parse().ok())
		.collect::<Option<_>>()?;
	let seconds = parts.iter().fold(0_u64, |total, part| {
		total.saturating_mul(60).saturating_add(*part)
	});

	(seconds > 0).then(|| Duration::from_secs(seconds))
}

/// The file `file` as the audit reads it, with the names of the files beside it when its folder
/// can be read from here.
fn imported(file: &ArrFile, seen: &SeenFile, outcomes: &Outcomes) -> ImportedFile {
	let neighbours = outcomes
		.settings
		.local_path(&file.path)
		.and_then(|local| std::fs::read_dir(local.parent()?).ok())
		.map_or_else(Vec::new, |entries| {
			entries
				.filter_map(Result::ok)
				.filter_map(|entry| entry.file_name().into_string().ok())
				.collect()
		});

	ImportedFile {
		item: item_key(file),
		path: file.path.clone(),
		imported_at: timestamp(seen.imported_at),
		audio: languages(file.audio_languages.as_deref())
			.into_iter()
			.enumerate()
			.map(|(position, language)| AudioTrack {
				language,
				default: position == 0,
				channels: 2,
			})
			.collect(),
		subtitles: languages(file.subtitles.as_deref())
			.into_iter()
			.map(|language| SubtitleTrack {
				language,
				text: true,
				forced: false,
			})
			.collect(),
		neighbours,
		runtime: run_time(file.run_time.as_deref()),
		expected_runtime: file.runtime_minutes.map(Duration::from_mins),
		original_language: None,
	}
}

fn flag_word(flag: &FileFlag) -> String {
	match flag {
		FileFlag::OriginalAudioAbsent { original } => format!("original_audio_absent:{original}"),
		FileFlag::ForeignFirstWithoutHomeSubtitles { first } => {
			format!("foreign_first_without_home_subtitles:{first}")
		}
		FileFlag::RuntimeShort { .. } => "runtime_short".to_owned(),
		FileFlag::EffectiveAudioUnknown => "effective_audio_unknown".to_owned(),
		FileFlag::OriginalAudioUnconfirmed => "original_audio_unconfirmed".to_owned(),
	}
}

/// The two-letter code the subtitle manager takes for `code`.
fn two_letters(code: LanguageCode) -> Option<&'static str> {
	const CODES: [(&str, &str); 22] = [
		("eng", "en"),
		("deu", "de"),
		("ger", "de"),
		("fra", "fr"),
		("fre", "fr"),
		("spa", "es"),
		("ita", "it"),
		("rus", "ru"),
		("jpn", "ja"),
		("por", "pt"),
		("nld", "nl"),
		("dut", "nl"),
		("swe", "sv"),
		("nor", "no"),
		("dan", "da"),
		("fin", "fi"),
		("pol", "pl"),
		("ces", "cs"),
		("ukr", "uk"),
		("kor", "ko"),
		("zho", "zh"),
		("chi", "zh"),
	];

	CODES
		.iter()
		.find(|(three, _)| *three == code.as_str())
		.map(|(_, two)| *two)
}

/// What a stat of `path` from here shows: size, links and identity.
pub(super) fn stat(local: Option<&Path>) -> Option<(u64, u32, FileId)> {
	let metadata = std::fs::metadata(local?).ok()?;

	Some((
		metadata.len(),
		u32::try_from(metadata.nlink()).unwrap_or(u32::MAX),
		FileId {
			device: metadata.dev(),
			inode: metadata.ino(),
		},
	))
}

/// The episodes a file or transfer name gives as `SxxEyy`, `SxxEyyEzz` or `SxxEyy-Ezz`.
#[must_use]
pub fn episodes_named(name: &str) -> Vec<EpisodeNumber> {
	let upper = name.to_ascii_uppercase();
	let bytes = upper.as_bytes();
	let digits = |from: usize| {
		let end = bytes[from..]
			.iter()
			.position(|byte| !byte.is_ascii_digit())
			.map_or(bytes.len(), |length| from + length);
		(end > from && end - from <= 4)
			.then(|| {
				upper[from..end]
					.parse::<u32>()
					.ok()
					.map(|value| (value, end))
			})
			.flatten()
	};

	for (position, byte) in bytes.iter().enumerate() {
		let boundary = position == 0 || !bytes[position - 1].is_ascii_alphanumeric();
		if *byte != b'S' || !boundary {
			continue;
		}
		let Some((season, mut at)) = digits(position + 1) else {
			continue;
		};
		let mut episodes = Vec::new();
		while bytes.get(at) == Some(&b'E')
			|| (bytes.get(at) == Some(&b'-') && bytes.get(at + 1) == Some(&b'E'))
		{
			let start = if bytes[at] == b'-' { at + 2 } else { at + 1 };
			let Some((episode, end)) = digits(start) else {
				break;
			};
			if bytes[at] == b'-'
				&& let Some(last) = episodes.last().copied()
			{
				episodes.extend(last + 1..episode);
			}
			episodes.push(episode);
			at = end;
		}
		if !episodes.is_empty() {
			return episodes
				.into_iter()
				.map(|episode| EpisodeNumber::new(season, episode))
				.collect();
		}
	}

	Vec::new()
}

pub(super) fn words(text: &str) -> String {
	text.chars()
		.map(|letter| {
			if letter.is_alphanumeric() {
				letter.to_ascii_lowercase()
			} else {
				' '
			}
		})
		.collect::<String>()
		.split_whitespace()
		.collect::<Vec<_>>()
		.join(" ")
}

/// One pass.
pub async fn run(
	context: Context,
	shared: Arc<Shared>,
	outcomes: Arc<Outcomes>,
	job: JobContext,
) -> Result<(), JobError> {
	let now = job.now_ms();
	let db = context.db();
	settle(&context).await?;
	store::keep_grabs(db, now).await?;
	let grabs = store::grabs(db).await?;
	let files = store::arr_files(db).await?;
	let (baselined, seen) = store::seen(db).await?;
	let mut pass = Pass {
		context: &context,
		proposals: store::proposals(db).await?,
		now,
	};
	let media = read_media(&context).await;
	let mut findings = Vec::new();

	// Each import since the last pass: traced to its download, audited, followed up, and its
	// post to the hook queued
	let mut hooks = Vec::new();
	let (mut seen, traced) = imports(
		&mut pass,
		&outcomes,
		&files,
		seen,
		(baselined.is_some(), &grabs),
		(&mut findings, &mut hooks),
		media.as_ref(),
	)
	.await;
	let media_outage = presence(
		&mut pass,
		&outcomes,
		&files,
		&mut seen,
		media.as_ref(),
		&mut findings,
	)
	.await;
	store::keep_seen(db, (seen.clone(), hooks), now).await?;
	store::forget_grabs(db, traced).await?;
	store::keep_findings(db, findings, media_outage.clone(), now).await?;
	deliver(&context, &outcomes, now).await;

	timelines(&context, &seen, media_outage.is_some(), now).await?;
	merges(&mut pass, &outcomes).await?;
	space(&mut pass, &shared, &outcomes, &files, &seen).await?;
	// Last: a slow media server can use up the time that is left, and holds up nothing else then
	covers::run(&mut pass, media.as_ref()).await?;

	context.publish(["healer"]);
	Ok(())
}

/// The downloads the arrs' queues named for each item, as [`store::grabs`] gives them.
type Grabs = BTreeMap<store::ItemOf, Vec<(Option<String>, String)>>;

/// Takes in the files as they are now: a file not seen before is an import, and one whose id
/// changed is an upgrade. An import keeps every download the arr's queue named for its item, to
/// be told apart later by what is on disk; the items traced are given back. Each import's post to
/// the hook goes into `hooks`. The first pass takes the library as it is and posts nothing.
async fn imports(
	pass: &mut Pass<'_>,
	outcomes: &Outcomes,
	files: &[ArrFile],
	seen: Vec<SeenFile>,
	(baselined, grabs): (bool, &Grabs),
	(findings, hooks): (&mut Vec<Finding>, &mut Vec<store::HookDelivery>),
	media: Option<&Media>,
) -> (Vec<SeenFile>, Vec<store::ItemOf>) {
	let now = pass.now;
	let home = outcomes.settings.home_language;
	let policy = SubtitlePolicy::new(SubtitleRequirement::AnyOf(vec![home]), home);
	let mut known: HashMap<(String, String, u64), SeenFile> = seen
		.into_iter()
		.map(|file| ((file.app.clone(), file.kind.clone(), file.owner_id), file))
		.collect();
	let mut next = Vec::with_capacity(files.len());
	let mut traced = Vec::new();
	let mut handled = 0;

	for file in files {
		let key = (file.app.clone(), file.kind.clone(), file.owner_id);
		let before = known.remove(&key);
		let grab = grabs.get(&key).filter(|_| baselined);
		let fresh = |replaced: Option<String>| SeenFile {
			app: file.app.clone(),
			kind: file.kind.clone(),
			owner_id: file.owner_id,
			series_id: file.series_id,
			file_id: file.file_id,
			path: file.path.clone(),
			// A file the first pass finds is older than octarr's watch: 0 says so
			imported_at: if baselined { now } else { 0 },
			replaced,
			flags: None,
			checked_at: None,
			in_library_at: None,
			complete_at: None,
			hook_status: None,
			hook_at: None,
			sources: grab.cloned().unwrap_or_default(),
		};
		let mut row = match before {
			Some(before) if before.file_id == file.file_id => {
				let mut kept = before;
				kept.path.clone_from(&file.path);
				kept.series_id = file.series_id;
				kept
			}
			Some(before) => fresh(Some(before.path)),
			None => fresh(None),
		};
		if row.imported_at == now && grab.is_some() {
			traced.push(key);
		}

		// Before the first pass took the library, every file is as old as the library
		if !baselined {
			row.flags.get_or_insert_with(|| "[]".to_owned());
			row.checked_at.get_or_insert(now);
			row.hook_status.get_or_insert_with(|| "before".to_owned());
		}

		if row.checked_at.is_none() && handled < IMPORTS_PER_PASS {
			handled += 1;
			follow_import(pass, outcomes, file, &mut row, &policy, media).await;
			if outcomes.settings.hook.is_some() {
				hooks.push(store::HookDelivery {
					key: event_id(&file.app, &file.kind, file.owner_id, file.file_id),
					app: file.app.clone(),
					kind: file.kind.clone(),
					owner_id: file.owner_id,
					series_id: file.series_id,
					file_id: file.file_id,
					path: file.path.clone(),
					upgraded: row.replaced.is_some(),
					imported_at: row.imported_at,
					status: "pending".to_owned(),
					attempts: 0,
				});
			}
		}
		if let Some(flags) = row.flags.as_deref() {
			for word in serde_json::from_str::<Vec<String>>(flags).unwrap_or_default() {
				findings.push(Finding {
					key: format!("file:{}:{}:{}:{word}", file.app, file.kind, file.owner_id),
					kind: "file_check".to_owned(),
					item: item_label(file),
					path: Some(file.path.clone()),
					message: flag_text(&word, home),
				});
			}
		}
		next.push(row);
	}

	(next, traced)
}

fn flag_text(word: &str, home: LanguageCode) -> String {
	let (name, detail) = word.split_once(':').unwrap_or((word, ""));
	match name {
		"foreign_first_without_home_subtitles" => {
			format!("The first audio track is in {detail} and there are no {home} subtitles.")
		}
		"original_audio_absent" => format!("No audio track in the original language ({detail})."),
		"runtime_short" => "The file is shorter than the title's runtime.".to_owned(),
		"effective_audio_unknown" => "The audio track that plays first has no language.".to_owned(),
		"original_audio_unconfirmed" => {
			"The original language can't be confirmed from the tracks.".to_owned()
		}
		_ => word.to_owned(),
	}
}

/// Everything that follows one import: the hook, the audit, the subtitle rule and, for an
/// upgrade, the item's path update.
async fn follow_import(
	pass: &mut Pass<'_>,
	outcomes: &Outcomes,
	file: &ArrFile,
	row: &mut SeenFile,
	policy: &SubtitlePolicy,
	media: Option<&Media>,
) {
	let now = pass.now;

	// Queued; the pass posts it once the import is kept
	row.hook_status = Some(
		if outcomes.settings.hook.is_some() {
			"pending"
		} else {
			"off"
		}
		.to_owned(),
	);

	let audited = imported(file, row, outcomes);
	let check: FileCheck = check_file(&audited, policy);
	let words: Vec<String> = check.flags.iter().map(flag_word).collect();

	// Subtitles are wanted where the track that plays first is foreign: the subtitle manager
	// is asked for the home language then, and only then
	let foreign = check
		.flags
		.iter()
		.any(|flag| matches!(flag, FileFlag::ForeignFirstWithoutHomeSubtitles { .. }));
	if foreign
		&& let SubtitleVerdict::Missing { work, .. } = subtitle_coverage(
			&audited,
			SubtitleManager::Unknown,
			Extraction::NotRun,
			policy,
			timestamp(now),
		) {
		for missing in work {
			if matches!(missing.action, SubtitleAction::Search { .. }) {
				search_subtitles(pass, file, missing.language).await;
			}
		}
	}
	row.flags = Some(serde_json::to_string(&words).unwrap_or_else(|_| "[]".to_owned()));
	row.checked_at = Some(now);

	// An upgrade: the item's path is reported to the media server at once
	if let (Some(replaced), Some(media)) = (row.replaced.clone(), media) {
		let import = CompletedImport {
			item: item_key(file),
			path: file.path.clone(),
			replaced: Some(ReplacedFile { path: replaced }),
			media_item: media
				.by_path(&outcomes.settings.media_paths.translate(&file.path))
				.map(|item| item.id.clone()),
			at: timestamp(now),
		};
		let follow_up = upgrade_follow_up(
			&import,
			&outcomes.settings.media_paths,
			&PresencePolicy::default(),
			media.embedded,
		);
		for step in follow_up
			.iter()
			.flat_map(|follow_up| follow_up.steps.iter())
		{
			if let crate::outcomes::FollowUpStep::PathUpdate { path } = step {
				refresh_path(pass, &media.name, path, &item_label(file)).await;
			}
		}
	}
}

/// Whether a post that ended as `status` is worth another try.
fn retried(status: &str) -> bool {
	status == "failed"
		|| status
			.strip_prefix("refused ")
			.and_then(|code| code.parse::<u16>().ok())
			.is_some_and(|code| code == 408 || code == 429 || code >= 500)
}

/// How long a post waits after its `attempts`-th try before the next.
fn retry_wait(attempts: i64) -> i64 {
	HOOK_RETRY_AFTER.saturating_mul(1_i64 << (attempts - 1).clamp(0, 16))
}

/// The item a post of the hook is about.
fn hook_item(delivery: &store::HookDelivery) -> ItemKey {
	match (delivery.kind.as_str(), delivery.series_id) {
		("episode", Some(series)) => ItemKey::Episode {
			series,
			episode: delivery.owner_id,
		},
		_ => ItemKey::Movie {
			movie: delivery.owner_id,
		},
	}
}

/// Posts the imports whose hook is due, oldest first, a few at a time and within
/// [`HOOK_BUDGET`]. Each import is a post of its own, so a later import of the same item never
/// takes an earlier one's place.
///
/// A try is recorded before it is sent, and its result as soon as it is known: a post the
/// listener took is never sent again. Should the record of a taken post fail, the post is sent
/// once more after its wait, with the same id for the listener to drop, and never more often than
/// its tries allow.
async fn deliver(context: &Context, outcomes: &Outcomes, now: i64) {
	let db = context.db();
	let due = match store::hooks_due(db, now, HOOK_ATTEMPTS, HOOKS_PER_PASS).await {
		Ok(due) => due,
		Err(error) => {
			log::warn(format_args!(
				"healer: the import hook's posts were not read: {error}"
			));
			return;
		}
	};
	let started = tokio::time::Instant::now();

	for delivery in due {
		let Some(left) = HOOK_BUDGET.checked_sub(started.elapsed()) else {
			break;
		};
		let attempts = delivery.attempts + 1;
		let retry_at = now.saturating_add(retry_wait(attempts));
		let event = import_hook_event(
			hook_item(&delivery),
			&delivery.path,
			delivery.upgraded,
			timestamp(delivery.imported_at),
		);
		let (status, accepted) = match event {
			Err(error) => (format!("not sent: {error}"), false),
			Ok(event) => {
				if let Err(why) = outcomes.settings.contained_path(&delivery.path) {
					(format!("not sent: {why}"), false)
				} else {
					if let Err(error) =
						store::hook_sending(db, delivery.key.clone(), attempts, now, retry_at).await
					{
						// Not sent unless the try is on record
						log::warn(format_args!(
							"healer: an import hook's try was not recorded: {error}"
						));
						continue;
					}
					let status = tokio::time::timeout(
						left,
						outcomes
							.hook
							.post(outcomes.settings.hook.as_ref(), &event, &delivery.key),
					)
					.await
					.unwrap_or(HookStatus::Failed);
					(status.as_word(), status == HookStatus::Sent)
				}
			}
		};
		let retry_at = if retried(&status) { retry_at } else { i64::MAX };
		if let Err(error) = store::hook_settled(db, delivery, status, accepted, now, retry_at).await
		{
			log::warn(format_args!(
				"healer: an import hook's result was not recorded: {error}"
			));
		}
	}
}

async fn search_subtitles(pass: &mut Pass<'_>, file: &ArrFile, language: LanguageCode) {
	let Some(bazarr) = pass.context.apps().all::<Bazarr>().into_iter().next() else {
		return;
	};
	let Some(code) = two_letters(language) else {
		return;
	};
	let (target, params) = match file.series_id {
		Some(series) if file.kind == "episode" => (
			Target::new(
				octarr_tentacles::bazarr::EPISODE_TARGET,
				file.owner_id.to_string(),
			),
			json!({
				"app": bazarr.name.to_string(),
				"series": series,
				"episode": file.owner_id,
				"language": code,
			}),
		),
		_ => (
			Target::new(
				octarr_tentacles::bazarr::MOVIE_TARGET,
				file.owner_id.to_string(),
			),
			json!({
				"app": bazarr.name.to_string(),
				"movie": file.owner_id,
				"language": code,
			}),
		),
	};
	let key = format!("{}:{}:{}", target.kind, target.id, code);
	let proposal = Proposal::new(
		BAZARR_SEARCH,
		target,
		format!("Search {code} subtitles for {}", item_label(file)),
	)
	.params(params);
	pass.propose(key, proposal).await;
}

async fn refresh_path(pass: &mut Pass<'_>, app: &str, path: &str, label: &str) {
	let proposal = Proposal::new(
		JELLYFIN_REFRESH,
		Target::new(octarr_tentacles::jellyfin::PATH_TARGET, path),
		format!("Tell the media server about the file of {label}"),
	)
	.params(json!({ "app": app, "path": path }));
	pass.propose(format!("{app}:{path}"), proposal).await;
}

/// The presence check: every file on disk and in the media server. Returns why the media
/// server's listing is not trusted, when it is not.
#[expect(
	clippy::too_many_lines,
	reason = "One check in its order: the files, the listing, what each file reached, the findings"
)]
async fn presence(
	pass: &mut Pass<'_>,
	outcomes: &Outcomes,
	files: &[ArrFile],
	seen: &mut [SeenFile],
	media: Option<&Media>,
	findings: &mut Vec<Finding>,
) -> Option<String> {
	let media = media?;
	let now = pass.now;
	let by_owner: HashMap<(&str, &str, u64), &ArrFile> = files
		.iter()
		.map(|file| ((file.app.as_str(), file.kind.as_str(), file.owner_id), file))
		.collect();
	let library: Vec<LibraryFile> = seen
		.iter()
		.filter_map(|row| {
			let file = by_owner.get(&(row.app.as_str(), row.kind.as_str(), row.owner_id))?;
			let local = outcomes.settings.local_path(&file.path);
			let disk = match local {
				None => DiskStat::Unread,
				Some(local) => stat(Some(&local))
					.map_or(DiskStat::Missing, |(size, _, _)| DiskStat::Present { size }),
			};
			Some(LibraryFile {
				item: item_key(file),
				path: file.path.clone(),
				size: file.size,
				ids: ProviderIds {
					tvdb: file.tvdb_id.and_then(|id| u64::try_from(id).ok()),
					tmdb: file.tmdb_id.and_then(|id| u64::try_from(id).ok()),
					imdb: None,
				},
				episode: file
					.number
					.map(|(season, episode)| EpisodeNumber::new(season, episode)),
				imported_at: timestamp(row.imported_at),
				disk,
			})
		})
		.collect();
	let report = check_library(
		&library,
		&media.snapshot,
		&outcomes.settings.media_paths,
		&PresencePolicy::default(),
		timestamp(now),
	);

	for row in seen.iter_mut() {
		let Some(file) = by_owner.get(&(row.app.as_str(), row.kind.as_str(), row.owner_id)) else {
			continue;
		};
		let path = outcomes.settings.media_paths.translate(&file.path);
		let item = media.by_path(&path);
		if report.outage.is_none() && item.is_some() {
			row.in_library_at.get_or_insert(now);
		}
		let clean = row.flags.as_deref() == Some("[]");
		if row.in_library_at.is_some() && clean {
			row.complete_at.get_or_insert(now);
		}
	}

	for finding in &report.findings {
		let (kind, message) = match finding {
			LibraryFinding::FileMissingOnDisk { .. } => (
				"missing_on_disk",
				"The file is missing, empty or cut short on disk.",
			),
			LibraryFinding::NotInMediaServer { .. } => (
				"not_in_media_server",
				"The media server does not list the file.",
			),
			LibraryFinding::Misidentified { .. } => (
				"misidentified",
				"The media server matched the file to another title.",
			),
			LibraryFinding::WrongEpisode { .. } => (
				"wrong_episode",
				"The media server matched the file to another episode.",
			),
			LibraryFinding::DuplicateEntries { .. } => (
				"duplicate_entries",
				"The media server lists the file more than once.",
			),
		};
		let (item, path) = match finding {
			LibraryFinding::FileMissingOnDisk { item, path, .. }
			| LibraryFinding::NotInMediaServer { item, path, .. }
			| LibraryFinding::Misidentified { item, path, .. }
			| LibraryFinding::WrongEpisode { item, path, .. }
			| LibraryFinding::DuplicateEntries { item, path, .. } => (*item, path),
		};
		let label = files
			.iter()
			.find(|file| item_key(file) == item)
			.map_or_else(|| crate::store::item_key(item), item_label);
		findings.push(Finding {
			key: format!("{kind}:{}", crate::store::item_key(item)),
			kind: kind.to_owned(),
			item: label.clone(),
			path: Some(path.clone()),
			message: message.to_owned(),
		});
		if let LibraryFinding::NotInMediaServer { plan, .. } = finding {
			refresh_path(pass, &media.name, &plan.path, &label).await;
		}
	}

	report.outage.map(|outage| match outage.reason {
		OutageReason::Unreachable => "The media server does not answer.".to_owned(),
		OutageReason::IncompleteListing => {
			"The media server's listing came back cut short.".to_owned()
		}
		OutageReason::EmptyListing => "The media server's listing came back empty.".to_owned(),
		OutageReason::MassAbsence { absent, checked } => format!(
			"{absent} of {checked} files are absent at once: the listing is taken as broken."
		),
	})
}

fn stage_of(state: &str) -> Option<Stage> {
	Some(match state {
		"not_due" => return None,
		"grabbed" | "no_metadata" => Stage::Grabbed,
		"downloading" | "stalled" | "downloaded" | "import_blocked" => Stage::Downloading,
		"imported" => Stage::Imported,
		"visible" => Stage::InLibrary,
		"complete" => Stage::Complete,
		_ => Stage::Monitored,
	})
}

fn timeline_of(stored: &store::StoredTimeline) -> Timeline {
	let mut timeline = Timeline::new();
	for stage in Stage::ALL {
		if let Some(at) = stored.stages.get(stage.as_str()) {
			timeline.record(stage, timestamp(*at));
		}
	}
	if let Some((ending, at)) = &stored.ending {
		let kind = match ending.as_str() {
			"declined" => Some(EventKind::Ended(Ending::Declined)),
			"failed" => Some(EventKind::Ended(Ending::Failed)),
			_ => None,
		};
		if let Some(kind) = kind {
			timeline.note(RequestEvent {
				at: timestamp(*at),
				kind,
			});
		}
	}
	timeline
}

fn finding_word(finding: &RequestFinding) -> &'static str {
	match finding {
		RequestFinding::NotCreated { .. } => "not_created",
		RequestFinding::NotMonitored => "not_monitored",
		RequestFinding::ShownPending { .. } => "shown_pending",
		RequestFinding::ShownAvailable { .. } => "shown_available",
	}
}

/// When each file the arr holds first showed in the media server, and when it was complete.
type Reached<'a> = BTreeMap<(&'a str, &'a str, u64), (Option<i64>, Option<i64>)>;

/// How far each item of `kind` that `keep` picks has come.
fn progress_of(
	items: &[store::StoredItem],
	reached: &Reached<'_>,
	kind: &str,
	keep: impl Fn(&store::StoredItem) -> bool,
) -> Vec<ItemProgress> {
	items
		.iter()
		.filter(|item| item.kind == kind && keep(item))
		.filter_map(|item| {
			let mut stage = stage_of(&item.state)?;
			if let Some((library, complete)) =
				reached.get(&(item.app.as_str(), kind, item.owner_id))
			{
				if library.is_some() {
					stage = stage.max(Stage::InLibrary);
				}
				if complete.is_some() {
					stage = Stage::Complete;
				}
			}
			Some(ItemProgress {
				season: if kind == "episode" { item.season } else { None },
				stage,
			})
		})
		.collect()
}

/// The request's status and its media's, as the timeline reads them.
fn statuses(
	request: &seerr_api::Request,
	media: &seerr_api::Media,
) -> (RequestStatus, MediaStatus) {
	let status = match request.status {
		seerr_api::RequestStatus::Approved | seerr_api::RequestStatus::Completed => {
			RequestStatus::Approved
		}
		seerr_api::RequestStatus::Declined => RequestStatus::Declined,
		seerr_api::RequestStatus::Failed => RequestStatus::Failed,
		_ => RequestStatus::Pending,
	};
	let media = match media.status {
		seerr_api::MediaStatus::Pending => MediaStatus::Pending,
		seerr_api::MediaStatus::Processing => MediaStatus::Processing,
		seerr_api::MediaStatus::PartiallyAvailable => MediaStatus::PartiallyAvailable,
		seerr_api::MediaStatus::Available => MediaStatus::Available,
		_ => MediaStatus::Unknown,
	};

	(status, media)
}

/// What the page shows of one request's timeline.
fn timeline_row(
	id: u64,
	title: String,
	tv: bool,
	matched: Option<(String, u64)>,
	timeline: &Timeline,
	assessment: crate::outcomes::RequestAssessment,
	now: i64,
) -> RequestTimeline {
	let ending = timeline.ending();
	let (app, media_id) = matched
		.and_then(|(app, id)| Some((app, i64::try_from(id).ok()?)))
		.unzip();

	RequestTimeline {
		request: id,
		app,
		media_id,
		progress: None,
		title,
		media_type: if tv { "tv" } else { "movie" }.to_owned(),
		stages: timeline
			.stages()
			.map(|(stage, when)| StageStamp {
				stage: stage.as_str().to_owned(),
				at: millis(when),
			})
			.collect(),
		stage: timeline.current().map(|stage| stage.as_str().to_owned()),
		ending: ending.map(|(ending, _)| {
			match ending {
				Ending::Declined => "declined",
				Ending::Failed => "failed",
			}
			.to_owned()
		}),
		ending_at: ending.map(|(_, when)| millis(when)),
		next_step: assessment.next_step,
		findings: assessment
			.findings
			.iter()
			.map(|finding| finding_word(finding).to_owned())
			.collect(),
		held: assessment.held,
		updated_at: now,
	}
}

/// Every request's way from the request app to the library.
#[expect(
	clippy::too_many_lines,
	reason = "Each request is matched to its arr record and snapshotted in one place"
)]
async fn timelines(
	context: &Context,
	seen: &[SeenFile],
	outage: bool,
	now: i64,
) -> Result<(), JobError> {
	let Some(seerr) = context.apps().all::<Seerr>().into_iter().next() else {
		return Ok(());
	};
	let Ok(requests) = seerr.client.requests(Instant::now() + READ).await else {
		log::warn(format_args!(
			"healer: the request app's requests were not read"
		));
		return Ok(());
	};
	let db = context.db();
	let series = store::series(db).await?;
	let movies = store::movies(db).await?;
	let items = store::items(db).await?;
	let stored = store::timelines(db).await?;
	let at = timestamp(now);
	let visibility = if outage {
		MediaVisibility::Outage
	} else {
		MediaVisibility::Known
	};
	let reached: Reached<'_> = seen
		.iter()
		.map(|row| {
			(
				(row.app.as_str(), row.kind.as_str(), row.owner_id),
				(row.in_library_at, row.complete_at),
			)
		})
		.collect();
	let mut kept = Vec::new();

	for request in &requests.records {
		let Some(media) = request.media.as_ref() else {
			continue;
		};
		let Ok(id) = u64::try_from(request.id) else {
			continue;
		};
		let tv = matches!(request.media_type, seerr_api::MediaType::Tv);
		let (title, matched, arr, progress) = if tv {
			let found = series.iter().find(|one| {
				media
					.tvdb_id
					.is_some_and(|tvdb| tvdb > 0 && tvdb == one.tvdb_id)
			});
			(
				found.map(|one| one.title.clone()),
				found.map(|one| (one.app.clone(), one.id)),
				found.map_or(ArrRecord::Absent, |one| ArrRecord::Present {
					monitored: one.monitored,
				}),
				found.map_or_else(Vec::new, |one| {
					progress_of(&items, &reached, "episode", |item| {
						item.app == one.app && item.series_id == Some(one.id)
					})
				}),
			)
		} else {
			let found = movies
				.iter()
				.find(|one| one.2 > 0 && one.2 == media.tmdb_id);
			(
				found.map(|one| one.3.clone()),
				found.map(|one| (one.0.clone(), one.1)),
				found.map_or(ArrRecord::Absent, |one| ArrRecord::Present {
					monitored: one.4,
				}),
				found.map_or_else(Vec::new, |one| {
					progress_of(&items, &reached, "movie", |item| {
						item.app == one.0 && item.owner_id == one.1
					})
				}),
			)
		};
		let (status, media_status) = statuses(request, media);
		let seasons: Vec<u32> = request
			.seasons
			.iter()
			.filter_map(|season| u32::try_from(season.season_number).ok())
			.collect();
		let requested_at = request
			.created_at
			.map_or(at, |created| timestamp(created.as_millisecond()));
		let snapshot = RequestSnapshot {
			request: id,
			status,
			media: media_status,
			scope: if tv && !seasons.is_empty() {
				RequestScope::Seasons(seasons)
			} else {
				RequestScope::Title
			},
			requested_at,
			decided_at: (status != RequestStatus::Pending)
				.then(|| {
					request
						.updated_at
						.map(|updated| timestamp(updated.as_millisecond()))
				})
				.flatten(),
			arr,
			items: progress,
			retries: 0,
			observed_at: at,
		};
		let mut timeline = stored.get(&id).map_or_else(Timeline::new, timeline_of);
		timeline.observe(&snapshot, at);
		let assessment = crate::outcomes::assess_request(
			&snapshot,
			&timeline,
			visibility,
			&RequestPolicy::default(),
			at,
		);
		let title = title.unwrap_or_else(|| format!("Request {id}"));
		kept.push(timeline_row(
			id, title, tv, matched, &timeline, assessment, now,
		));
	}

	store::keep_timelines(db, kept).await?;
	Ok(())
}

/// The ids of a series as the arr gives them, and whether its provider removed it.
type SeriesFacts = BTreeMap<u64, (ProviderIds, bool)>;

async fn series_facts(sonarr: &Sonarr) -> Option<SeriesFacts> {
	let list = sonarr.series(Instant::now() + READ).await.ok()?;

	Some(
		list.iter()
			.filter_map(|series| {
				let id = u64::try_from(series.id).ok()?;
				Some((
					id,
					(
						ProviderIds {
							tvdb: u64::try_from(series.tvdb_id).ok().filter(|id| *id > 0),
							tmdb: u64::try_from(series.tmdb_id).ok().filter(|id| *id > 0),
							imdb: series.imdb_id.clone().filter(|id| !id.is_empty()),
						},
						series.status == SeriesStatus::Deleted,
					),
				))
			})
			.collect(),
	)
}

fn record(
	stored: &store::StoredSeries,
	facts: &SeriesFacts,
	outcomes: &Outcomes,
	now: i64,
) -> SeriesRecord {
	let (ids, removed) = facts.get(&stored.id).cloned().unwrap_or_default();

	SeriesRecord {
		id: stored.id,
		title: stored.title.clone(),
		path: stored.path.clone().unwrap_or_default(),
		ids,
		removed_upstream: removed,
		related: Vec::new(),
		episodes: stored
			.episodes
			.iter()
			.map(|episode| EpisodeRecord {
				id: episode.id,
				number: EpisodeNumber::new(episode.season, episode.number),
				title: episode.title.clone().unwrap_or_default(),
				air_date: episode.air_date.map(timestamp),
				aired: episode.air_date.is_some_and(|at| at <= now),
				monitored: episode.monitored,
				file: episode.file.as_ref().map(|(id, path, size)| FileRecord {
					id: *id,
					path: path.clone(),
					size: *size,
					file_id: stat(outcomes.settings.local_path(path).as_deref())
						.map(|(_, _, id)| id),
				}),
			})
			.collect(),
	}
}

fn step_text(step: &MigrationStep, survivor: &str, source: &str) -> String {
	match step {
		MigrationStep::ImportFile {
			file, destination, ..
		} => format!(
			"Import {} from {source} into {survivor} as {destination}, keeping the original",
			crate::outcomes::PathMap::new().translate(&file.path)
		),
		MigrationStep::VerifyPlacements { placements, .. } => {
			format!("Check that {survivor} holds all {} files", placements.len())
		}
		MigrationStep::RemoveSeriesKeepFiles { .. } => {
			format!("Remove {source} from the arr, keeping its files on disk")
		}
	}
}

fn import_proposal(
	app: &str,
	survivor: &SeriesRecord,
	source: &SeriesRecord,
	placements: &Placements,
) -> Proposal {
	Proposal::new(
		MERGE_IMPORT,
		Target::new(
			octarr_tentacles::sonarr::target::SERIES,
			survivor.id.to_string(),
		),
		format!(
			"Import {} files of {} into {}, keeping the originals",
			placements.len(),
			source.title,
			survivor.title
		),
	)
	.params(json!({
		"app": app,
		"survivor": survivor.id,
		"source": source.id,
		"files": placements
			.iter()
			.map(|(path, episode)| json!({ "path": path, "episode": episode }))
			.collect::<Vec<_>>(),
	}))
}

/// Series folded into another upstream: explained, taken out of the search, and a migration
/// prepared that moves the files over and deletes none. Each step waits for the owner.
#[expect(
	clippy::too_many_lines,
	reason = "Explaining, preparing and retiring share the series read once per arr"
)]
async fn merges(pass: &mut Pass<'_>, outcomes: &Outcomes) -> Result<(), JobError> {
	let context = pass.context;
	let db = context.db();
	let stored = store::series(db).await?;
	let before = store::stored_merges(db).await?;
	let mut kept: Vec<(MergeView, Placements)> = Vec::new();

	for sonarr in context.apps().all::<Sonarr>() {
		let app = sonarr.name.to_string();
		let Some(facts) = series_facts(&sonarr.client).await else {
			continue;
		};
		let records: Vec<SeriesRecord> = stored
			.iter()
			.filter(|series| series.app == app && facts.contains_key(&series.id))
			.map(|series| record(series, &facts, outcomes, pass.now))
			.collect();
		let removed: Vec<SeriesRecord> = records
			.iter()
			.filter(|series| series.removed_upstream)
			.cloned()
			.collect();
		if removed.is_empty() {
			continue;
		}
		let disk: BTreeSet<String> = records
			.iter()
			.flat_map(|series| series.episodes.iter())
			.filter_map(|episode| episode.file.as_ref().map(|file| file.path.clone()))
			.collect();
		let mut explained: BTreeSet<(u64, u64)> = BTreeSet::new();

		for survivor in records.iter().filter(|series| !series.removed_upstream) {
			let Some(explanation) = explain_gaps(survivor, &removed, &MergePolicy::default())
			else {
				continue;
			};
			let Some(source) = removed
				.iter()
				.find(|series| series.id == explanation.source)
			else {
				continue;
			};
			explained.insert((survivor.id, source.id));
			let placements: Placements = explanation
				.filled
				.iter()
				.chain(explanation.already_placed.iter())
				.filter_map(|filled: &EpisodeMatch| {
					Some((
						filled.file.path.clone(),
						i64::try_from(filled.survivor_episode).ok()?,
					))
				})
				.collect();
			let (steps, completes, deletes, status) =
				match prepare_migration(&explanation, survivor, source, &disk) {
					Ok(plan) => {
						let imports: Placements = plan
							.steps
							.iter()
							.filter_map(|step| match step {
								MigrationStep::ImportFile {
									file, to_episode, ..
								} => Some((file.path.clone(), i64::try_from(*to_episode).ok()?)),
								_ => None,
							})
							.collect();
						let status = if imports.is_empty() {
							"blocked"
						} else {
							let proposal = import_proposal(&app, survivor, source, &imports);
							pass.propose(series_target(&app, survivor.id), proposal)
								.await;
							"prepared"
						};
						(
							plan.steps
								.iter()
								.map(|step| step_text(step, &survivor.title, &source.title))
								.collect(),
							plan.completes_survivor,
							plan.deletes_files(),
							status,
						)
					}
					Err(_) => (Vec::new(), false, false, "blocked"),
				};
			kept.push((
				MergeView {
					key: format!("{app}:{}:{}", source.id, survivor.id),
					app: app.clone(),
					survivor: SeriesRef {
						id: survivor.id,
						title: survivor.title.clone(),
					},
					source: SeriesRef {
						id: source.id,
						title: source.title.clone(),
					},
					suppressed: explanation.suppressed().into_iter().collect(),
					unexplained: explanation.unexplained.clone(),
					steps,
					completes_survivor: completes,
					deletes_files: deletes,
					status: status.to_owned(),
					proposal: None,
					decision: None,
				},
				placements,
			));
		}

		// A merge whose files are in the survivor now: the old series goes, its files stay
		for (key, (merge_app, survivor_id, source_id, placements)) in &before {
			if *merge_app != app || explained.contains(&(*survivor_id, *source_id)) {
				continue;
			}
			let (Some(survivor), Some(source)) = (
				records.iter().find(|series| series.id == *survivor_id),
				removed.iter().find(|series| series.id == *source_id),
			) else {
				continue;
			};
			// Only once the survivor holds every file the migration placed
			let placed = !placements.is_empty()
				&& placements.iter().all(|(_, episode)| {
					survivor.episodes.iter().any(|ours| {
						i64::try_from(ours.id).ok() == Some(*episode) && ours.file.is_some()
					})
				});
			if !placed {
				continue;
			}
			let proposal = Proposal::new(
				MERGE_RETIRE,
				Target::new(
					octarr_tentacles::sonarr::target::SERIES,
					source.id.to_string(),
				),
				format!(
					"Remove {} from the arr now that {} holds its files; no file is deleted",
					source.title, survivor.title
				),
			)
			.params(json!({
				"app": app,
				"survivor": survivor.id,
				"source": source.id,
				"files": placements
					.iter()
					.map(|(path, episode)| json!({ "path": path, "episode": episode }))
					.collect::<Vec<_>>(),
			}));
			let result = pass.propose(series_target(&app, source.id), proposal).await;
			let done = matches!(result.as_deref(), Some("succeeded" | "already_done"));
			kept.push((
				MergeView {
					key: key.clone(),
					app: app.clone(),
					survivor: SeriesRef {
						id: survivor.id,
						title: survivor.title.clone(),
					},
					source: SeriesRef {
						id: source.id,
						title: source.title.clone(),
					},
					suppressed: Vec::new(),
					unexplained: Vec::new(),
					steps: vec![step_text(
						&MigrationStep::RemoveSeriesKeepFiles { series: source.id },
						&survivor.title,
						&source.title,
					)],
					completes_survivor: survivor.gaps().is_empty(),
					deletes_files: false,
					status: if done { "done" } else { "retiring" }.to_owned(),
					proposal: None,
					decision: None,
				},
				placements.clone(),
			));
		}
	}

	store::keep_merges(db, kept, pass.now).await?;
	Ok(())
}

/// A verdict as it is stored: its word, its sentence, and its strikes with their deadline.
type VerdictWords = (&'static str, String, Option<(u32, i64)>);

/// The words and the strikes a verdict is shown with.
fn verdict_words(verdict: &TransferVerdict) -> Option<VerdictWords> {
	Some(match verdict {
		// A transfer with nothing to say about it gets no verdict, and no badge
		TransferVerdict::Untracked | TransferVerdict::Healthy => return None,
		TransferVerdict::Importing => (
			"importing",
			"Finished, and being imported.".to_owned(),
			None,
		),
		TransferVerdict::Superseded(Superseder::Pack { name, .. }) => {
			("superseded", format!("Replaced by pack {name}."), None)
		}
		TransferVerdict::Superseded(Superseder::LibraryFiles) => (
			"superseded",
			"Every episode in it has since been replaced in the library.".to_owned(),
			None,
		),
		TransferVerdict::Orphan => (
			"orphan",
			"Nothing in the library comes from it.".to_owned(),
			None,
		),
		TransferVerdict::Copied => (
			"copied",
			"Imported as a copy, so its data is on disk twice.".to_owned(),
			None,
		),
		TransferVerdict::SlowSwarm { .. } => (
			"slow_swarm",
			"Slow on a thin swarm while a faster release exists.".to_owned(),
			None,
		),
		TransferVerdict::Dead {
			strikes,
			deadline_at,
		} => (
			"dead",
			format!("Receives nothing: strike {strikes} of {MAX_STRIKES}."),
			Some((u32::from(*strikes), millis(*deadline_at))),
		),
		TransferVerdict::Fake => (
			"fake",
			"Its content is not what its name says.".to_owned(),
			None,
		),
		TransferVerdict::BlockedImport => (
			"blocked_import",
			"Finished, and the arr refuses to import it.".to_owned(),
			None,
		),
	})
}

/// The reason a candidate is stored under, and the pack that replaced it.
#[must_use]
pub fn reason_words(reason: &ReclaimReason) -> (&'static str, Option<String>) {
	match reason {
		ReclaimReason::Orphan => ("orphan", None),
		ReclaimReason::Superseded(Superseder::Pack { name, .. }) => {
			("superseded", Some(name.clone()))
		}
		ReclaimReason::Superseded(Superseder::LibraryFiles) => ("superseded", None),
	}
}

/// Why a transfer can go, exactly, as a removal's action carries it: the removal is carried out
/// only for this same reason, whatever the report says by then.
#[must_use]
pub fn reason_key(reason: &ReclaimReason) -> serde_json::Value {
	match reason {
		ReclaimReason::Orphan => json!({ "reason": "orphan" }),
		ReclaimReason::Superseded(Superseder::LibraryFiles) => {
			json!({ "reason": "superseded", "by": "library" })
		}
		ReclaimReason::Superseded(Superseder::Pack { hash, .. }) => {
			json!({ "reason": "superseded", "by": "pack", "pack": hash.as_str() })
		}
	}
}

/// What healer knows of the transfer `hash` of `client`, as the verdicts read it.
fn facts_of(
	hash: TransferHash,
	link: &store::TransferLinks,
	starved: Option<i64>,
	now: i64,
) -> TransferFacts {
	let strikes = starved.map(|since| {
		let count = (1 + (now - since) / STRIKE_EVERY).clamp(1, MAX_STRIKES);
		Strikes {
			count: u8::try_from(count).unwrap_or(u8::MAX),
			deadline_at: timestamp(since + DEAD_AFTER),
		}
	});

	TransferFacts {
		items: link
			.items
			.iter()
			.map(|(kind, series, owner, _)| match (kind.as_str(), series) {
				("episode", Some(series)) => ItemKey::Episode {
					series: *series,
					episode: *owner,
				},
				_ => ItemKey::Movie { movie: *owner },
			})
			.collect(),
		strikes,
		fake: false,
		import_blocked: link.import_blocked,
		importing: link.importing,
		incident: None,
		decision: None,
		hash,
	}
}

/// The space the library no longer needs, the slow transfers a faster one could replace, and
/// healer's verdict on each transfer. Every transfer is judged on its own client.
#[expect(
	clippy::too_many_lines,
	reason = "One report in its order: read the transfers, judge, keep, propose, give verdicts"
)]
async fn space(
	pass: &mut Pass<'_>,
	shared: &Shared,
	outcomes: &Outcomes,
	files: &[ArrFile],
	seen: &[SeenFile],
) -> Result<(), JobError> {
	let context = pass.context;
	let db = context.db();
	let now = pass.now;
	let stored = store::transfers(db).await?;
	let series = store::series(db).await?;
	let links = transfers::links_of(&stored);
	let starved: HashMap<(String, String), i64> = stored
		.iter()
		.filter_map(|(known, _)| {
			Some((
				(known.client.clone(), known.id.to_ascii_lowercase()),
				known.starved_since?,
			))
		})
		.collect();
	// Read from the clients, so what is offered rests on what they hold now
	let listed = transfers::list(
		context,
		shared,
		(&links, &series),
		DETAILS_PER_PASS,
		transfers::Read::Live,
		now,
	)
	.await;
	let reports = transfers::reports(
		&listed,
		files,
		seen,
		outcomes,
		transfers::storage(shared),
		now,
	);
	let watched = store::swarm_watch(db).await?;
	let (swaps, watched) = transfers::swaps(&listed.listings, &links, &watched, now);
	store::keep_swarm_watch(db, watched).await?;

	let mut rows = Vec::new();
	let mut whys = Vec::new();
	let (mut held, mut copies) = (0, 0);
	for (client, report) in &reports {
		held += report.held.len();
		copies += report.copies.len();
		for candidate in &report.candidates {
			let (reason, pack) = reason_words(&candidate.reason);
			rows.push(SpaceRow {
				client: client.clone(),
				hash: candidate.hash.as_str().to_owned(),
				name: candidate.name.clone(),
				bytes: candidate.bytes,
				reason: reason.to_owned(),
				pack,
				explanation: candidate.explain(),
			});
			whys.push(reason_key(&candidate.reason));
		}
	}
	// The plan is kept before anything is proposed: a removal is only carried out for a transfer
	// the report still names
	store::keep_space(db, rows.clone(), held, copies).await?;
	let swap_rows: Vec<SwapRow> = swaps
		.iter()
		.map(|swap| SwapRow {
			client: swap.client.clone(),
			hash: swap.proposal.hash.as_str().to_owned(),
			replacement_client: swap.replacement_client.clone(),
			replacement_hash: swap.replacement.as_str().to_owned(),
			explanation: swap.proposal.explain(),
		})
		.collect();
	store::keep_swaps(db, swap_rows.clone(), now).await?;

	for (row, why) in rows.iter().zip(whys) {
		let proposal = Proposal::new(
			SPACE_REMOVE,
			Target::new(octarr_tentacles::download::TRANSFER, row.hash.as_str()),
			format!("Remove {} and its data: {}", row.name, row.explanation),
		)
		.params(json!({
			"app": row.client,
			"hash": row.hash,
			"reason": row.explanation,
			"why": why,
		}));
		pass.propose(transfer_target(&row.client, &row.hash), proposal)
			.await;
	}
	for (swap, row) in swaps.iter().zip(&swap_rows) {
		let proposal = Proposal::new(
			SWARM_SWAP,
			Target::new(octarr_tentacles::download::TRANSFER, row.hash.as_str()),
			format!(
				"Remove {} and its data for {}: {}",
				swap.proposal.name, swap.proposal.alternative.title, row.explanation
			),
		)
		.params(json!({
			"app": row.client,
			"hash": row.hash,
			"replacement": {
				"client": row.replacement_client,
				"hash": row.replacement_hash,
			},
			"reason": row.explanation,
		}));
		pass.propose(transfer_target(&row.client, &row.hash), proposal)
			.await;
	}

	// The verdicts: what healer knows of each transfer, with what its client's report says
	let mut kept = Vec::new();
	for listing in &listed.listings {
		let Some((_, report)) = reports.iter().find(|(client, _)| *client == listing.client) else {
			continue;
		};
		let facts: Vec<TransferFacts> = listing
			.transfers
			.iter()
			.filter_map(|transfer| {
				let hash = TransferHash::parse(transfer.id.as_str())?;
				let key = (listing.client.clone(), hash.as_str().to_owned());
				let link = links.get(&key).cloned().unwrap_or_default();
				let stalled = transfer.state == TransferState::Stalled;
				let starved = starved.get(&key).copied().filter(|_| stalled);
				Some(facts_of(hash, &link, starved, now))
			})
			.collect();
		let own: Vec<SwapProposal> = swaps
			.iter()
			.filter(|swap| swap.client == listing.client)
			.map(|swap| swap.proposal.clone())
			.collect();
		for summary in transfer_verdicts(&facts, report, &own) {
			let Some((word, text, strikes)) = verdict_words(&summary.verdict) else {
				continue;
			};
			let link = links
				.get(&(listing.client.clone(), summary.hash.as_str().to_owned()))
				.cloned()
				.unwrap_or_default();
			kept.push(VerdictRow {
				client: listing.client.clone(),
				hash: summary.hash.as_str().to_owned(),
				verdict: word.to_owned(),
				summary: text,
				items: link
					.items
					.iter()
					.filter_map(|(_, _, _, title)| Link::new(title.clone(), "/healer/library"))
					.collect(),
				strikes,
				incident: link.incident.clone(),
			});
		}
	}
	store::keep_verdicts(db, kept, now).await?;

	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn reads_the_episodes_a_name_gives() {
		assert_eq!(
			episodes_named("Lantern.Bay.S01E02.1080p.mkv"),
			vec![EpisodeNumber::new(1, 2)]
		);
		assert_eq!(
			episodes_named("Lantern Bay - S02E03E04.mkv"),
			vec![EpisodeNumber::new(2, 3), EpisodeNumber::new(2, 4)]
		);
		assert_eq!(
			episodes_named("lantern.bay.s01e01-e03.mkv"),
			vec![
				EpisodeNumber::new(1, 1),
				EpisodeNumber::new(1, 2),
				EpisodeNumber::new(1, 3)
			]
		);
		assert_eq!(episodes_named("Lantern.Bay.S01.Complete"), Vec::new());
		assert_eq!(episodes_named("CLASSES01E01"), Vec::new());
	}

	#[test]
	fn reads_run_times_and_languages_as_the_arr_writes_them() {
		assert_eq!(run_time(Some("1:02:03")), Some(Duration::from_secs(3723)));
		assert_eq!(run_time(Some("42:10")), Some(Duration::from_secs(2530)));
		assert_eq!(run_time(Some("soon")), None);
		let codes: Vec<Option<String>> = languages(Some("fre/eng/und"))
			.into_iter()
			.map(|code| code.map(|code| code.as_str().to_owned()))
			.collect();
		assert_eq!(
			codes,
			vec![Some("fra".to_owned()), Some("eng".to_owned()), None]
		);
	}

	#[test]
	fn a_fact_is_proposed_again_only_after_it_came_to_nothing_and_waited() {
		let at = |result: &str, at| Proposed {
			result: result.to_owned(),
			action: None,
			decision: None,
			at,
		};
		assert!(propose_again(None, 0));
		assert!(!propose_again(
			Some(&at("needs_decision", 0)),
			PROPOSE_AGAIN_AFTER * 9
		));
		assert!(!propose_again(
			Some(&at("failed", 0)),
			PROPOSE_AGAIN_AFTER - 1
		));
		assert!(propose_again(Some(&at("failed", 0)), PROPOSE_AGAIN_AFTER));
		assert!(propose_again(Some(&at("shadow", 0)), PROPOSE_AGAIN_AFTER));
	}

	#[test]
	fn the_stages_keep_their_order() {
		assert!(stage_order("requested") < stage_order("approved"));
		assert!(stage_order("in_library") < stage_order("complete"));
		assert_eq!(stage_order("elsewhere"), usize::MAX);
	}
}
