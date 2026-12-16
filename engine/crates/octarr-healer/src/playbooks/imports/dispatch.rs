//! From a plan to the actions it takes, in order, and through the kernel one at a time.
//!
//! [`steps`] is pure: it reads the mapper's plan, the download as the arr has it and the policy,
//! and lists the proposals. [`run`] proposes them in order and stops at the first that did not
//! go through, so a release never follows an import that failed and a search never follows a
//! release that did not land. While the playbooks observe, every step is recorded as a shadow
//! and the chain goes on, so the ledger shows the whole plan; but a step that would act never
//! follows one that only observed.
//!
//! How each step went is kept per download: one that went through is not proposed again, one
//! recorded in observe is proposed again once its playbook may act, one whose read-back is still
//! open waits for the kernel to settle it, and one that failed or was blocked is tried again after
//! a while. A refresh ends the pass: the next one plans from what the arr knows after it.
//!
//! The searches that follow a release are kept before the release is sent: the download leaves
//! the queue with it, and [`follow_ups`] makes a search that did not go through again from what
//! was kept, whatever the queue holds.

use std::collections::{BTreeMap, BTreeSet};

use octarr_core::actions::{
	ActionError, DecisionDraft, Outcome, OutcomeKind, PlaybookMode, Proposal, ServiceActions,
	Status, Target,
};
use octarr_core::service::BoxFuture;
use octarr_tentacles::sonarr::target;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use super::arr::{Arrs, FileId, OfferedFile};
use super::handlers::{
	FileParams, ImportParams, RefreshParams, ReleaseParams, Replacing, SearchParams, plan_digest,
};
use super::review::{ReviewDraft, ReviewFile, ReviewTarget, fingerprint, hex};
use super::reviews::{PendingSearch, Reviews, StepRecord};
use super::{IMPORT, IMPORT_EARLY, IMPORT_REVIEWED, REFRESH, RELEASE, SEARCH};
use crate::import::{Confidence, Exclusion, ExistingFile, ImportInput, ImportPlan, Row, Verdict};
use crate::settings::ImportPolicy;

/// What the arr says about one file it offers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ArrFile {
	/// The full path, as the arr sees it.
	pub full_path: String,
	/// The quality it read, as it wrote it.
	pub quality: Option<Value>,
	/// The languages it read, as it wrote them.
	pub languages: Option<Value>,
	/// The group that released it.
	pub release_group: Option<String>,
}

/// The download as the arr has it, beside what the mapper reads.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Download {
	/// The arr instance.
	pub app: String,
	/// The series.
	pub series: i64,
	/// The download, by the id the arr's queue gives it.
	pub id: String,
	/// Its rows in the arr's queue.
	pub queue: Vec<i64>,
	/// The episodes its queue rows are for.
	pub queued_episodes: Vec<i64>,
	/// The messages its queue rows carry.
	pub messages: Vec<String>,
	/// The files the arr offers for import.
	pub offered: Vec<OfferedFile>,
	/// What the arr says about each file, by its path inside the download.
	pub files: BTreeMap<String, ArrFile>,
	/// The file each episode of the series has, by the arr's ids, as the plan was made.
	pub episode_files: BTreeMap<i64, Option<FileId>>,
}

/// One step of a plan.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum Step {
	/// A proposal to the kernel.
	Propose(Proposal),
	/// A review to open for the owner, and the proposal whose decision runs its import.
	Review {
		draft: Box<ReviewDraft>,
		proposal: Proposal,
	},
}

impl Step {
	/// The playbook it proposes.
	#[must_use]
	pub fn playbook(&self) -> &str {
		match self {
			Self::Propose(proposal) | Self::Review { proposal, .. } => &proposal.playbook,
		}
	}
}

/// How long a step that failed or was blocked waits before it is proposed again.
pub const RETRY_AFTER_MS: i64 = 60 * 60 * 1000;

/// How many times a search kept after a release is made before it is given up.
pub const SEARCH_TRIES: u32 = 5;

/// The key a step's progress is kept by: the digest of all it proposes.
#[must_use]
pub fn step_key(step: &Step) -> String {
	hex(&Sha256::digest(
		serde_json::to_vec(step).unwrap_or_default(),
	))
}

/// Whether the arr says the episode has no title yet (`F-M3`).
fn titleless(messages: &[String]) -> bool {
	messages.iter().any(|message| {
		let lower = message.to_lowercase();
		// The arr refuses an episode whose title is still to be announced
		lower.contains("tba") || lower.contains("have a title")
	})
}

fn download_target(download: &Download) -> Target {
	Target::new(target::DOWNLOAD, download.id.clone())
}

fn file_params(download: &Download, row: &Row) -> FileParams {
	let arr = download.files.get(&row.path).cloned().unwrap_or_default();
	let episodes = ids(&row.episode_ids);
	// The very files a replacement is for: any other found there later is never overwritten
	let replacing = if row.replaces_existing {
		episodes
			.iter()
			.filter_map(|episode| {
				download
					.episode_files
					.get(episode)
					.copied()
					.flatten()
					.map(|file| Replacing {
						episode: *episode,
						file,
					})
			})
			.collect()
	} else {
		Vec::new()
	};

	FileParams {
		path: if arr.full_path.is_empty() {
			row.path.clone()
		} else {
			arr.full_path
		},
		episodes,
		quality: arr.quality,
		languages: arr.languages,
		release_group: arr.release_group,
		replaces: row.replaces_existing,
		replacing,
	}
}

fn ids(keys: &[u64]) -> Vec<i64> {
	keys.iter()
		.filter_map(|id| i64::try_from(*id).ok())
		.collect()
}

/// The failure causes of a plan, as their ids.
fn causes(plan: &ImportPlan) -> Vec<String> {
	plan.causes
		.iter()
		.map(|cause| cause.id().to_owned())
		.collect()
}

fn import(download: &Download, plan: &ImportPlan, early: bool) -> Option<Step> {
	if plan.rows.is_empty() {
		return None;
	}

	let files: Vec<FileParams> = plan
		.rows
		.iter()
		.map(|row| file_params(download, row))
		.collect();
	let params = ImportParams {
		app: download.app.clone(),
		series: download.series,
		download: download.id.clone(),
		files,
		review: None,
		causes: causes(plan),
	};
	let (playbook, what) = if early {
		(
			IMPORT_EARLY,
			"finished file(s) of a pack still downloading, as hardlinks",
		)
	} else {
		(IMPORT, "mapped file(s)")
	};

	Some(Step::Propose(
		Proposal::new(
			playbook,
			download_target(download),
			format!(
				"Import {} {what} of the download as their episodes ({}).",
				params.files.len(),
				params.causes.join(", ")
			),
		)
		.params(serde_json::to_value(&params).unwrap_or(Value::Null)),
	))
}

fn release(download: &Download, blocklist: bool, episodes: &[i64]) -> Option<Step> {
	let queue = *download.queue.first()?;
	let params = ReleaseParams {
		app: download.app.clone(),
		download: download.id.clone(),
		queue,
		blocklist,
		episodes: episodes.to_vec(),
	};
	let how = if blocklist {
		"blocklist the release, keep its data in the client"
	} else {
		"keep its data in the client"
	};

	Some(Step::Propose(
		Proposal::new(
			RELEASE,
			download_target(download),
			format!("Release the download from the queue: {how}."),
		)
		.params(serde_json::to_value(&params).unwrap_or(Value::Null)),
	))
}

fn search(download: &Download, episode: i64) -> Step {
	let params = SearchParams {
		app: download.app.clone(),
		series: download.series,
		episode,
	};

	Step::Propose(
		Proposal::new(
			SEARCH,
			Target::new(target::EPISODE, episode.to_string()),
			format!("Search for episode {episode} on its own."),
		)
		.params(serde_json::to_value(&params).unwrap_or(Value::Null)),
	)
}

fn refresh(download: &Download) -> Step {
	let params = RefreshParams {
		app: download.app.clone(),
		series: download.series,
	};

	Step::Propose(
		Proposal::new(
			REFRESH,
			Target::new(target::SERIES, download.series.to_string()),
			"Refresh the series: an episode the download is for has no title yet (F-M3).",
		)
		.params(serde_json::to_value(&params).unwrap_or(Value::Null)),
	)
}

/// The review of a plan the mapper is not sure enough of, and its proposal.
fn review(plan: &ImportPlan, input: &ImportInput, download: &Download) -> Step {
	let draft = draft(plan, input, download);
	let id = draft.id();
	let params = ImportParams {
		app: download.app.clone(),
		series: download.series,
		download: download.id.clone(),
		files: Vec::new(),
		review: Some(id.clone()),
		causes: causes(plan),
	};
	let summary = format!(
		"The names of {} file(s) of {} do not say for sure which episodes they are. Check the mapping on its page, then approve it.",
		draft.files.len(),
		draft.release
	);
	let proposal = Proposal::new(
		IMPORT_REVIEWED,
		download_target(download),
		format!(
			"Import the files of the download as the owner maps them ({}).",
			params.causes.join(", ")
		),
	)
	.params(serde_json::to_value(&params).unwrap_or(Value::Null))
	.ask(DecisionDraft {
		title: Some("Review how the files map to episodes".to_owned()),
		summary: Some(summary),
		incident_key: Some(format!("import-review:{id}")),
		deadline_seconds: None,
	});

	Step::Review {
		draft: Box::new(draft),
		proposal,
	}
}

/// One file a review shows, before it is numbered.
struct Shown<'a> {
	path: String,
	row: Option<&'a Row>,
	flags: Vec<String>,
	note: Option<String>,
}

/// Every file of the plan a review shows: rows, files nothing placed, cut-off files, samples and
/// extras.
fn shown(plan: &ImportPlan) -> Vec<Shown<'_>> {
	let mut shown: Vec<Shown<'_>> = Vec::new();

	for row in &plan.rows {
		let mut flags = Vec::new();
		if row.episode_ids.len() > 1 {
			flags.push("multi-episode".to_owned());
		}
		let note = if row.conflict {
			Some("Another file is proposed for the same episode.".to_owned())
		} else if !row.tier.is_automatic() || row.confidence == Confidence::Low {
			Some("Nothing in the name says which episode this is: check it.".to_owned())
		} else {
			None
		};
		shown.push(Shown {
			path: row.path.clone(),
			row: Some(row),
			flags,
			note,
		});
	}

	for unmapped in &plan.unmapped {
		shown.push(Shown {
			path: unmapped.path.clone(),
			row: None,
			flags: Vec::new(),
			note: Some("The mapper could not place this file.".to_owned()),
		});
	}

	for truncated in &plan.truncated {
		shown.push(Shown {
			path: truncated.path.clone(),
			row: None,
			flags: vec!["truncated".to_owned()],
			note: Some("The file plays far shorter than the episode runs.".to_owned()),
		});
	}

	for excluded in &plan.excluded {
		let flag = match excluded.reason {
			Exclusion::Sample(_) => "sample",
			Exclusion::Extra => "extra",
			_ => continue,
		};
		shown.push(Shown {
			path: excluded.path.clone(),
			row: None,
			flags: vec![flag.to_owned()],
			note: None,
		});
	}

	shown
}

/// What the owner sees of a plan: every video file the arr offers, with what the mapper proposes,
/// and the episodes a file may go to. An episode that has a good file is not offered.
#[must_use]
pub fn draft(plan: &ImportPlan, input: &ImportInput, download: &Download) -> ReviewDraft {
	let media: BTreeMap<&str, _> = input
		.files
		.iter()
		.map(|file| (file.path.as_str(), file.media.as_ref()))
		.collect();
	let sizes: BTreeMap<&str, u64> = input
		.files
		.iter()
		.map(|file| (file.path.as_str(), file.size))
		.collect();
	let mut shown = shown(plan);
	shown.retain(|file| download.files.contains_key(&file.path));
	shown.sort_by(|a, b| a.path.cmp(&b.path));

	let files = shown
		.into_iter()
		.enumerate()
		.map(
			|(
				index,
				Shown {
					path,
					row,
					flags,
					note,
				},
			)| {
				let arr = download.files.get(&path).cloned().unwrap_or_default();
				let facts = media.get(path.as_str()).copied().flatten();

				ReviewFile {
					id: format!("f{}", index + 1),
					full_path: arr.full_path,
					size: sizes.get(path.as_str()).copied().unwrap_or(0),
					duration_seconds: facts.and_then(|facts| facts.duration_seconds),
					audio_tracks: facts.and_then(|facts| facts.audio_tracks),
					audio_languages: facts.map_or_default(|facts| {
						facts
							.audio_languages
							.iter()
							.map(|language| format!("{language:?}"))
							.collect()
					}),
					tier: row.map_or(7, |row| row.tier.number()),
					confident: row.is_some_and(|row| {
						row.tier.is_automatic() && row.confidence == Confidence::High
					}),
					proposed: row.map(|row| ReviewTarget::value_of(&ids(&row.episode_ids))),
					flags,
					note,
					quality: arr.quality,
					languages: arr.languages,
					release_group: arr.release_group,
					path,
				}
			},
		)
		.collect();

	let targets = targets(plan, input);
	// The file each replaceable episode has now: only that one may be mapped over
	let existing = targets
		.iter()
		.filter(|target| target.replaces)
		.flat_map(|target| target.episodes.iter())
		.filter_map(|episode| {
			download
				.episode_files
				.get(episode)
				.copied()
				.flatten()
				.map(|file| (*episode, file))
		})
		.collect();

	ReviewDraft {
		app: download.app.clone(),
		series: download.series,
		download: download.id.clone(),
		release: input.release.title.clone(),
		files,
		targets,
		fingerprint: fingerprint(&download.offered),
		existing,
	}
}

/// The episodes a file of the review may go to: the empty ones, those whose present file failed
/// its check, and the groups of episodes a multi-episode row proposes.
fn targets(plan: &ImportPlan, input: &ImportInput) -> Vec<ReviewTarget> {
	let mut targets = Vec::new();
	let mut episodes = input.episodes.clone();
	episodes.sort_by_key(|episode| (episode.number.season, episode.number.episode));
	let open: BTreeMap<u64, bool> = episodes
		.iter()
		.filter_map(|episode| match episode.existing {
			ExistingFile::None => Some((episode.id, false)),
			ExistingFile::Present {
				failed_file_check: true,
				..
			} => Some((episode.id, true)),
			ExistingFile::Present { .. } => None,
		})
		.collect();

	for episode in &episodes {
		let Some(replaces) = open.get(&episode.id) else {
			continue;
		};
		let Ok(id) = i64::try_from(episode.id) else {
			continue;
		};
		let title = if episode.title.is_empty() {
			String::new()
		} else {
			format!(" · {}", episode.title)
		};

		targets.push(ReviewTarget {
			value: ReviewTarget::value_of(&[id]),
			episodes: vec![id],
			label: format!(
				"S{:02}E{:02}{title}",
				episode.number.season, episode.number.episode
			),
			group: format!("Season {}", episode.number.season),
			replaces: *replaces,
		});
	}

	let mut groups = BTreeSet::new();

	for row in plan.rows.iter().filter(|row| row.episode_ids.len() > 1) {
		if !row.episode_ids.iter().all(|id| open.contains_key(id))
			|| !groups.insert(row.episode_ids.clone())
		{
			continue;
		}
		let first = row.episodes.first();
		let last = row.episodes.last();
		let (Some(first), Some(last)) = (first, last) else {
			continue;
		};

		targets.push(ReviewTarget {
			value: ReviewTarget::value_of(&ids(&row.episode_ids)),
			episodes: ids(&row.episode_ids),
			label: format!(
				"S{:02}E{:02}–E{:02}",
				first.season, first.episode, last.episode
			),
			group: format!("Season {}", first.season),
			replaces: row
				.episode_ids
				.iter()
				.any(|id| open.get(id).copied().unwrap_or(false)),
		});
	}

	targets
}

/// The steps the plan takes for `download`.
#[must_use]
pub fn steps(
	plan: &ImportPlan,
	input: &ImportInput,
	download: &Download,
	policy: &ImportPolicy,
) -> Vec<Step> {
	let mut steps = Vec::new();
	let finished = input.release.finished;

	// An episode without its title yet: the series is refreshed first, and whatever the files
	// map to is the owner's to check, never imported on its own
	if titleless(&download.messages) {
		steps.push(refresh(download));

		if matches!(plan.verdict, Verdict::Automatic | Verdict::Approval(_)) && finished {
			steps.push(review(plan, input, download));
		}

		return steps;
	}

	match &plan.verdict {
		Verdict::Automatic if !finished => {
			// A pack still downloading: its finished files go in early only when the owner
			// turned that on
			if policy.early_import
				&& let Some(step) = import(download, plan, true)
			{
				steps.push(step);
			}
		}
		Verdict::Automatic => {
			steps.extend(import(download, plan, false));
			let again = ids(&plan.episodes_to_search());

			if !again.is_empty() {
				// Missing or cut-off episodes: release the row with the data kept and the
				// release blocklisted, then search each of them alone
				steps.extend(release(download, true, &again));
				steps.extend(again.iter().map(|episode| search(download, *episode)));
			} else if !plan.redundant.is_empty() {
				// The rest of the pack is for episodes that keep their file: clear the row
				steps.extend(release(download, false, &[]));
			}
		}
		Verdict::Approval(_) if finished => steps.push(review(plan, input, download)),
		Verdict::NothingWanted => steps.extend(release(download, false, &[])),
		Verdict::ArchiveOnly => {
			steps.extend(release(download, true, &download.queued_episodes));
			steps.extend(
				download
					.queued_episodes
					.iter()
					.map(|episode| search(download, *episode)),
			);
		}
		Verdict::Approval(_) | Verdict::Wait | Verdict::Escalate(_) => {}
	}

	steps
}

/// Where proposals go: the service's way to the kernel, or a test's.
pub trait Proposer: Send + Sync {
	fn propose(&self, proposal: Proposal) -> BoxFuture<'_, Result<Outcome, ActionError>>;

	/// The mode the playbook `playbook` follows now.
	fn mode<'a>(&'a self, playbook: &'a str) -> BoxFuture<'a, Result<PlaybookMode, ActionError>>;

	/// Where the action `action` stands now.
	fn status<'a>(&'a self, action: &'a str) -> BoxFuture<'a, Result<Status, ActionError>>;
}

impl Proposer for ServiceActions {
	fn propose(&self, proposal: Proposal) -> BoxFuture<'_, Result<Outcome, ActionError>> {
		Box::pin(ServiceActions::propose(self, proposal))
	}

	fn mode<'a>(&'a self, playbook: &'a str) -> BoxFuture<'a, Result<PlaybookMode, ActionError>> {
		Box::pin(ServiceActions::mode(self, playbook))
	}

	fn status<'a>(&'a self, action: &'a str) -> BoxFuture<'a, Result<Status, ActionError>> {
		Box::pin(async move { Ok(ServiceActions::action(self, action).await?.status) })
	}
}

/// Where a pass's proposals go, where it keeps what outlives it, and the arrs it reads.
#[derive(Clone, Copy)]
pub struct Ways<'a> {
	pub proposer: &'a dyn Proposer,
	pub reviews: &'a dyn Reviews,
	pub arrs: &'a dyn Arrs,
}

/// Whether a chain goes on after `outcome`.
const fn goes_on(outcome: OutcomeKind) -> bool {
	matches!(
		outcome,
		OutcomeKind::Succeeded | OutcomeKind::Shadow | OutcomeKind::AlreadyDone
	)
}

/// The kernel's name for `outcome`, as the steps' progress keeps it.
fn outcome_name(outcome: OutcomeKind) -> String {
	serde_json::to_value(outcome)
		.ok()
		.and_then(|value| value.as_str().map(str::to_owned))
		.unwrap_or_default()
}

/// Whether a playbook in `mode` acts, rather than only observes.
const fn acts(mode: PlaybookMode) -> bool {
	matches!(mode, PlaybookMode::Assist | PlaybookMode::Auto)
}

/// What to do with a step, given how it last went.
enum Again {
	/// Propose it.
	Propose,
	/// It went through, or was only observed while its playbook still observes: go on to the
	/// next, which follows a shadow when `shadow`.
	Skip { shadow: bool },
	/// Its read-back was settled since, and it went through: go on, and end the pass after a
	/// refresh.
	Settled,
	/// It waits, for the owner, for its read-back or for its retry: the chain stops here.
	Stop,
}

async fn again(
	proposer: &dyn Proposer,
	last: Option<&StepRecord>,
	playbook: &str,
	now: i64,
) -> Result<Again, ActionError> {
	let Some(last) = last else {
		return Ok(Again::Propose);
	};
	let retry = if now - last.at < RETRY_AFTER_MS {
		Again::Stop
	} else {
		Again::Propose
	};

	Ok(match last.outcome.as_str() {
		"succeeded" | "already_done" => Again::Skip { shadow: false },
		"needs_decision" => Again::Stop,
		// Recorded while the playbook only observed: proposed again once it may act
		"shadow" => {
			if acts(proposer.mode(playbook).await?) {
				Again::Propose
			} else {
				Again::Skip { shadow: true }
			}
		}
		// The kernel's sweep reads it back until it can tell: the chain waits for that
		"unverified" => match last.action.as_deref() {
			Some(action) => match proposer.status(action).await? {
				Status::Succeeded => Again::Settled,
				Status::Failed => retry,
				_ => Again::Stop,
			},
			None => retry,
		},
		_ => retry,
	})
}

/// Keeps an import step's plan as one the healer made, so its handler runs it.
async fn authorize(
	reviews: &dyn Reviews,
	download: &str,
	proposal: &Proposal,
	now: i64,
) -> Result<(), ActionError> {
	if proposal.playbook != IMPORT && proposal.playbook != IMPORT_EARLY {
		return Ok(());
	}

	let params: ImportParams = serde_json::from_value(proposal.params.clone())
		.map_err(|_| ActionError::Invalid("an import step carries no import".to_owned()))?;

	Ok(reviews
		.authorize(&plan_digest(&proposal.playbook, &params), download, now)
		.await?)
}

/// Keeps every search of `searches` before the release `release` is sent.
async fn keep_searches(
	reviews: &dyn Reviews,
	download: &str,
	release: &Proposal,
	searches: &[(String, Proposal)],
	now: i64,
) -> Result<(), ActionError> {
	let params: ReleaseParams = serde_json::from_value(release.params.clone())
		.map_err(|_| ActionError::Invalid("a release step carries no release".to_owned()))?;

	for (step, proposal) in searches {
		reviews
			.keep_search(PendingSearch {
				download: download.to_owned(),
				step: step.clone(),
				app: params.app.clone(),
				queue_row: params.queue,
				proposal: proposal.clone(),
				attempts: 0,
				at: now,
			})
			.await?;
	}

	Ok(())
}

/// Makes the kept search `search` at `now`, once it is due, its playbook acts and the download
/// left the arr's queue.
async fn follow(
	ways: Ways<'_>,
	search: &PendingSearch,
	now: i64,
) -> Result<Option<Outcome>, ActionError> {
	let Ways {
		proposer,
		reviews,
		arrs,
	} = ways;

	if search.attempts > 0 && now - search.at < RETRY_AFTER_MS {
		return Ok(None);
	}

	// While any row of the download is queued, a search could grab the release once more: one
	// still waiting, for the owner or its retry, holds every search back. The queue is read now,
	// never from a copy kept, and a read that can't be had or that saw the queue shift while
	// paging holds it back too: a row may be missing from it
	let Some(arr) = arrs.arr(&search.app) else {
		return Ok(None);
	};

	match arr.queue_now(&search.download).await {
		Ok(queue) if queue.left() => {}
		_ => return Ok(None),
	}

	if !acts(proposer.mode(SEARCH).await?) {
		return Ok(None);
	}

	let outcome = proposer.propose(search.proposal.clone()).await?;
	// One the owner is asked about is the owner's now
	let through = matches!(
		outcome.result,
		OutcomeKind::Succeeded | OutcomeKind::AlreadyDone | OutcomeKind::NeedsDecision
	);

	reviews
		.searched(&search.download, &search.step, through, SEARCH_TRIES, now)
		.await?;
	reviews
		.record_step(
			&search.download,
			&search.step,
			&outcome_name(outcome.result),
			outcome.action_id.as_deref(),
			now,
		)
		.await?;

	Ok(Some(outcome))
}

/// Makes every kept search that is due at `now` once the queue holds no row of its download.
/// Independent of the queue's pass, so a download that left the queue still gets the searches its
/// plan owes. The outcome of each search proposed.
///
/// # Errors
///
/// When the kernel or the reviews' store fails.
pub async fn follow_ups(ways: Ways<'_>, now: i64) -> Result<Vec<Outcome>, ActionError> {
	let mut outcomes = Vec::new();

	for search in ways.reviews.kept_searches().await? {
		outcomes.extend(follow(ways, &search, now).await?);
	}

	Ok(outcomes)
}

/// Proposes `steps` of `download`'s plan in order, at `now`, from where the last pass left them,
/// and stops at the first that did not go through or that waits. The outcome of each step
/// proposed.
///
/// # Errors
///
/// When the kernel or the reviews' store fails.
pub async fn run(
	ways: Ways<'_>,
	download: &str,
	steps: Vec<Step>,
	now: i64,
) -> Result<Vec<Outcome>, ActionError> {
	let Ways {
		proposer, reviews, ..
	} = ways;
	let mut outcomes = Vec::new();
	// Whether a step before this one was only observed: a step that would act never follows it
	let mut shadowed = false;
	let searches: Vec<(String, Proposal)> = steps
		.iter()
		.filter_map(|step| match step {
			Step::Propose(proposal) if proposal.playbook == SEARCH => {
				Some((step_key(step), proposal.clone()))
			}
			_ => None,
		})
		.collect();

	for step in steps {
		let key = step_key(&step);
		let playbook = step.playbook().to_owned();

		// A search kept with its release is made from what was kept, once it is due
		if playbook == SEARCH
			&& !shadowed
			&& let Some(search) = reviews.kept_search(download, &key).await?
		{
			outcomes.extend(follow(ways, &search, now).await?);
			continue;
		}

		let last = reviews.step(download, &key).await?;

		match again(proposer, last.as_ref(), &playbook, now).await? {
			Again::Skip { shadow } => {
				shadowed |= shadow;
				continue;
			}
			Again::Settled => {
				reviews
					.record_step(
						download,
						&key,
						"succeeded",
						last.as_ref().and_then(|last| last.action.as_deref()),
						now,
					)
					.await?;

				if playbook == REFRESH {
					break;
				}
				continue;
			}
			Again::Stop => break,
			Again::Propose => {}
		}

		let live = acts(proposer.mode(&playbook).await?);

		// What an earlier step only observed is not done: nothing that would act goes on from it
		if shadowed && live {
			break;
		}

		// And the kernel holds to that, whatever the mode is by the time it judges the step
		let observed = |proposal: Proposal| {
			if shadowed {
				proposal.observe_only()
			} else {
				proposal
			}
		};
		let outcome = match step {
			Step::Propose(proposal) => {
				let proposal = observed(proposal);
				authorize(reviews, download, &proposal, now).await?;

				if live && proposal.playbook == RELEASE {
					keep_searches(reviews, download, &proposal, &searches, now).await?;
				}

				proposer.propose(proposal).await?
			}
			Step::Review { draft, proposal } => {
				let id = reviews.open(*draft, now).await?;
				let outcome = proposer.propose(observed(proposal)).await?;

				if let Some(decision) = &outcome.decision_id {
					reviews.attach(&id, decision).await?;
				}

				outcome
			}
		};
		let result = outcome.result;

		reviews
			.record_step(
				download,
				&key,
				&outcome_name(result),
				outcome.action_id.as_deref(),
				now,
			)
			.await?;
		outcomes.push(outcome);
		shadowed |= result == OutcomeKind::Shadow;

		// After a refresh the next pass plans again from what the arr knows then
		if !goes_on(result) || playbook == REFRESH {
			break;
		}
	}

	Ok(outcomes)
}
