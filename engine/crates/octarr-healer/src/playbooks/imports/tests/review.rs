//! The review of a mapping, from the decision it opens to the import the owner's answer runs.

use std::sync::atomic::{AtomicU32, Ordering};

use octarr_core::actions::{APPROVE, ActionError, Answer, Via};

use super::super::dispatch::draft;
use super::super::enrich::{Enricher, allowed, enrich};
use super::super::review::{MappingAnswer, ReviewStatus, SKIP, Submission, validate};
use super::*;
use crate::web::mapping::{Desk, KernelDesk, Taking, submit};

fn titleless() -> ImportInput {
	let files = (1..=3)
		.map(|number| {
			file(
				&format!("Copperline.S06/take-{number}.mkv"),
				true,
				Some(1_380),
			)
		})
		.collect();

	input(
		files,
		vec![
			episode(6, 1, "Drift Choir"),
			episode(6, 2, "The Lamplighter Tax"),
			with_file(episode(6, 3, "Fallow")),
			episode(6, 4, "Gull Arithmetic"),
		],
		"Copperline.S06.1080p.WEB-DL.x264-NOGRP",
		&[1, 1, 1, 1, 1, 4],
		true,
	)
}

/// The owner's choice for each file, by the file's position.
fn mapping(review: &super::super::review::Review, choices: &[&str]) -> Submission {
	Submission {
		fingerprint: review.draft.fingerprint.clone(),
		mapping: review
			.draft
			.files
			.iter()
			.zip(choices)
			.map(|(file, choice)| (file.id.clone(), (*choice).to_owned()))
			.collect(),
	}
}

/// The review page's way to the kernel, as the healer's own service.
fn desk(rig: &Rig) -> KernelDesk {
	KernelDesk(rig.kernel.0.clone(), SERVICE)
}

/// The owner's mapping, sent from the review page through `desk`.
async fn submit_with(
	rig: &Rig,
	desk: &dyn Desk,
	id: &str,
	choices: &[&str],
) -> Result<MappingAnswer, Box<dyn std::error::Error>> {
	let Some(review) = rig.reviews.review(id).await? else {
		return Err("no review was opened".into());
	};
	let arrs = MemoryArrs(Arc::clone(&rig.arr));

	submit(
		Taking {
			reviews: rig.reviews.as_ref(),
			arrs: &arrs,
			desk,
			gate: &rig.gate,
		},
		Actor::user("owner"),
		id,
		&mapping(&review, choices),
		2_000,
	)
	.await
	.map_err(|refusal| format!("{refusal:?}").into())
}

/// What became of the import an answer ran.
fn ran(answer: &MappingAnswer) -> Option<OutcomeKind> {
	answer.outcome.as_ref().map(|outcome| outcome.result)
}

#[tokio::test]
async fn an_approved_mapping_imports_through_the_decision() -> TestResult {
	let input = titleless();
	let download = download(&input, &[]);
	let id = draft(&crate::import::plan(&input), &input, &download).id();
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;

	let asked = rig.act(&input, &download).await?;
	let Some(review) = rig.reviews.review(&id).await? else {
		return Err("no review was opened".into());
	};
	let answered = submit_with(&rig, &desk(&rig), &id, &["602", "601", "604"]).await?;
	let arr = rig.arr.state();

	assert_eq!(results(&asked), [OutcomeKind::NeedsDecision]);
	assert_eq!(
		review
			.draft
			.targets
			.iter()
			.map(|target| target.value.as_str())
			.collect::<Vec<_>>(),
		["601", "602", "604"]
	);
	assert!(answered.approved, "{:?}", answered.problems);
	assert_eq!(ran(&answered), Some(OutcomeKind::Succeeded));
	assert_eq!(
		arr.imports[0]
			.0
			.iter()
			.map(|file| file.episode_ids.clone())
			.collect::<Vec<_>>(),
		[vec![602], vec![601], vec![604]]
	);
	assert_eq!(arr.episodes.get(&603), Some(&Some(603)));
	Ok(())
}

/// The answer the inbox and the API give: approve.
fn approve(via: Via) -> Answer {
	Answer {
		choice: APPROVE.to_owned(),
		remember: None,
		confirmed: true,
		via,
	}
}

#[tokio::test]
async fn a_token_never_approves_a_mapping_and_the_review_page_does() -> TestResult {
	let input = titleless();
	let download = download(&input, &[]);
	let id = draft(&crate::import::plan(&input), &input, &download).id();
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;
	let asked = rig.act(&input, &download).await?;
	let decision = asked[0].decision_id.clone().unwrap_or_default();

	let by_token = rig
		.kernel
		.0
		.answer(&decision, approve(Via::Api), Actor::token("agent", "owner"))
		.await;
	let waiting = rig.kernel.0.decision(&decision).await?;
	let answered = submit_with(&rig, &desk(&rig), &id, &["601", "602", "604"]).await?;

	assert!(matches!(
		by_token,
		Err(octarr_core::actions::ActionError::Forbidden(..))
	));
	assert_eq!(waiting.status, octarr_core::actions::DecisionStatus::Open);
	assert_eq!(ran(&answered), Some(OutcomeKind::Succeeded));
	assert_eq!(rig.arr.state().imports.len(), 1);
	Ok(())
}

#[tokio::test]
async fn an_approval_given_before_the_review_imports_nothing() -> TestResult {
	let input = titleless();
	let download = download(&input, &[]);
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;
	let asked = rig.act(&input, &download).await?;
	let decision = asked[0].decision_id.clone().unwrap_or_default();

	let by_inbox = rig
		.kernel
		.0
		.answer(&decision, approve(Via::Page), Actor::user("owner"))
		.await?;

	assert_ne!(
		by_inbox.outcome.map(|outcome| outcome.result),
		Some(OutcomeKind::Succeeded)
	);
	assert_eq!(rig.arr.state().imports.len(), 0);
	Ok(())
}

/// A way to the kernel that fails, as one that went down mid-answer.
struct Down;

impl Desk for Down {
	fn approve<'a>(
		&'a self,
		_decision: &'a str,
		_answerer: Actor,
	) -> BoxFuture<'a, Result<octarr_core::actions::AnswerOutcome, ActionError>> {
		Box::pin(async { Err(ActionError::Invalid("the kernel is away".to_owned())) })
	}

	fn open<'a>(&'a self, _decision: &'a str) -> BoxFuture<'a, Result<bool, ActionError>> {
		Box::pin(async { Ok(true) })
	}
}

#[tokio::test]
async fn a_mapping_sent_again_after_its_answer_failed_is_taken() -> TestResult {
	let input = titleless();
	let download = download(&input, &[]);
	let id = draft(&crate::import::plan(&input), &input, &download).id();
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;
	rig.act(&input, &download).await?;
	let choices = ["601", "602", "604"];

	let failed = submit_with(&rig, &Down, &id, &choices).await?;
	let after_failure = rig.reviews.review(&id).await?.map(|review| review.status);
	// The mapping is kept, then the page goes away before it answers: the owner sends it again
	let Some(review) = rig.reviews.review(&id).await? else {
		return Err("no review was opened".into());
	};
	let files = checked(&rig, &review, &choices)?;
	rig.reviews.approve(&id, files, 2_500).await?;
	let again = submit_with(&rig, &desk(&rig), &id, &choices).await?;
	let once_more = submit_with(&rig, &desk(&rig), &id, &choices).await?;

	assert!(!failed.approved);
	assert_eq!(
		failed.problems.first().map(|problem| problem.kind.as_str()),
		Some("not_answered")
	);
	assert_eq!(after_failure, Some(ReviewStatus::Open));
	assert!(again.approved, "{:?}", again.problems);
	assert_eq!(ran(&again), Some(OutcomeKind::Succeeded));
	// The decision is answered: sending it a third time imports nothing more
	assert!(!once_more.approved);
	assert_eq!(rig.arr.state().imports.len(), 1);
	Ok(())
}

/// The files of the owner's mapping, checked against the arr as it is.
fn checked(
	rig: &Rig,
	review: &super::super::review::Review,
	choices: &[&str],
) -> Result<Vec<super::super::handlers::FileParams>, Box<dyn std::error::Error>> {
	// One guard of the arr's state at a time: it is a plain mutex
	let offered = rig
		.arr
		.state()
		.offered
		.get(DOWNLOAD)
		.cloned()
		.unwrap_or_default();
	let episodes = rig.arr.state().episodes.clone();

	validate(review, &mapping(review, choices), &offered, &episodes)
		.map_err(|problems| format!("{problems:?}").into())
}

/// The kind of the first problem `checked` found.
fn first_problem(
	checked: Result<Vec<super::super::handlers::FileParams>, Vec<super::super::review::Problem>>,
) -> Option<String> {
	checked
		.err()
		.and_then(|problems| problems.first().map(|problem| problem.kind.clone()))
}

#[tokio::test]
async fn a_mapping_is_checked_before_it_is_taken() -> TestResult {
	let input = titleless();
	let download = download(&input, &[]);
	let id = draft(&crate::import::plan(&input), &input, &download).id();
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;
	rig.act(&input, &download).await?;
	let Some(review) = rig.reviews.review(&id).await? else {
		return Err("no review was opened".into());
	};
	let offered = rig
		.arr
		.state()
		.offered
		.get(DOWNLOAD)
		.cloned()
		.unwrap_or_default();
	let episodes = rig.arr.state().episodes.clone();
	let mut stale = mapping(&review, &["601", "602", "604"]);
	stale.fingerprint = "an older page".to_owned();

	// Two files on one episode; an episode that keeps its file, which is never offered; a page
	// drawn from other files; and no file mapped at all
	let duplicate = validate(
		&review,
		&mapping(&review, &["601", "601", SKIP]),
		&offered,
		&episodes,
	);
	let kept = validate(
		&review,
		&mapping(&review, &["603", SKIP, SKIP]),
		&offered,
		&episodes,
	);
	let stale = validate(&review, &stale, &offered, &episodes);
	let nothing = validate(
		&review,
		&mapping(&review, &[SKIP, SKIP, SKIP]),
		&offered,
		&episodes,
	);

	assert_eq!(first_problem(duplicate).as_deref(), Some("duplicate"));
	assert_eq!(first_problem(kept).as_deref(), Some("unknown_target"));
	assert_eq!(first_problem(stale).as_deref(), Some("stale"));
	assert_eq!(first_problem(nothing).as_deref(), Some("nothing_mapped"));
	Ok(())
}

#[tokio::test]
async fn a_decision_approved_without_a_mapping_imports_nothing() -> TestResult {
	let input = titleless();
	let download = download(&input, &[]);
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;

	let asked = rig.act(&input, &download).await?;
	let answered = desk(&rig)
		.approve(
			asked[0].decision_id.as_deref().unwrap_or_default(),
			Actor::user("owner"),
		)
		.await?;

	assert_ne!(
		answered.outcome.map(|outcome| outcome.result),
		Some(OutcomeKind::Succeeded)
	);
	assert_eq!(rig.arr.state().imports.len(), 0);
	Ok(())
}

#[tokio::test]
async fn a_file_that_arrived_after_the_review_opened_is_not_overwritten() -> TestResult {
	let input = titleless();
	let download = download(&input, &[]);
	let id = draft(&crate::import::plan(&input), &input, &download).id();
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;
	rig.act(&input, &download).await?;
	let Some(review) = rig.reviews.review(&id).await? else {
		return Err("no review was opened".into());
	};
	rig.arr.state().episodes.insert(604, Some(4_444));
	let offered = rig
		.arr
		.state()
		.offered
		.get(DOWNLOAD)
		.cloned()
		.unwrap_or_default();
	let episodes = rig.arr.state().episodes.clone();

	let checked = validate(
		&review,
		&mapping(&review, &["601", "602", "604"]),
		&offered,
		&episodes,
	);

	assert_eq!(first_problem(checked).as_deref(), Some("overwrite"));
	Ok(())
}

/// A provider that counts how often it was asked.
struct Counting(AtomicU32);

impl Enricher for Counting {
	fn lookup<'a>(
		&'a self,
		_app: &'a str,
		_series: i64,
		_name: &'a str,
	) -> BoxFuture<'a, Option<Vec<i64>>> {
		Box::pin(async move {
			self.0.fetch_add(1, Ordering::AcqRel);
			Some(vec![604])
		})
	}
}

#[tokio::test]
async fn the_metadata_provider_is_asked_only_when_its_switch_is_on() {
	let input = titleless();
	let download = download(&input, &[]);
	let plan = crate::import::plan(&input);
	let provider = Arc::new(Counting(AtomicU32::new(0)));
	let on = ImportPolicy {
		metadata: true,
		..ImportPolicy::default()
	};
	let mut off_draft = draft(&plan, &input, &download);
	let mut on_draft = off_draft.clone();
	for file in off_draft.files.iter_mut().chain(on_draft.files.iter_mut()) {
		file.proposed = None;
	}

	enrich(
		&mut off_draft,
		allowed(&ImportPolicy::default(), Some(provider.clone())).as_ref(),
	)
	.await;
	let asked_while_off = provider.0.load(Ordering::Acquire);
	enrich(&mut on_draft, allowed(&on, Some(provider.clone())).as_ref()).await;

	assert_eq!(asked_while_off, 0);
	assert!(off_draft.files.iter().all(|file| file.proposed.is_none()));
	assert!(provider.0.load(Ordering::Acquire) > 0);
	assert!(
		on_draft
			.files
			.iter()
			.any(|file| file.tier == 5 && !file.confident)
	);
}

#[tokio::test(start_paused = true)]
async fn one_review_takes_one_mapping_at_a_time() -> TestResult {
	let input = titleless();
	let download = download(&input, &[]);
	let id = draft(&crate::import::plan(&input), &input, &download).id();
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;
	rig.act(&input, &download).await?;
	let choices = ["601", "602", "604"];
	let desk = desk(&rig);

	// Another submission of the same review is under way: this one waits for it
	let held = rig.gate.hold(&id).await;
	let second = submit_with(&rig, &desk, &id, &choices);
	tokio::pin!(second);
	let waited = tokio::time::timeout(Duration::from_secs(30), &mut second).await;
	let imports_while_held = rig.arr.state().imports.len();
	drop(held);
	let taken = second.await?;
	// A submission that failed earlier, and drops its mapping only now, finds the decision
	// answered by another and leaves the review as that one left it
	rig.reviews.reopen(&id, "an-older-decision", None).await?;
	let review = rig.reviews.review(&id).await?;

	assert!(waited.is_err());
	assert_eq!(imports_while_held, 0);
	assert_eq!(ran(&taken), Some(OutcomeKind::Succeeded));
	assert_eq!(
		review.as_ref().map(|review| review.status),
		Some(ReviewStatus::Approved)
	);
	assert!(review.and_then(|review| review.approved).is_some());
	assert_eq!(rig.arr.state().imports.len(), 1);
	Ok(())
}

#[tokio::test]
async fn a_mapping_asked_about_again_waits_on_the_new_decision() -> TestResult {
	let mut input = titleless();
	// The third episode's file failed its check: the review may map a file over it
	input.episodes[2].existing = crate::import::ExistingFile::Present {
		quality: WEB_1080,
		failed_file_check: true,
	};
	let download = download(&input, &[]);
	let id = draft(&crate::import::plan(&input), &input, &download).id();
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;
	let asked = rig.act(&input, &download).await?;
	let first = asked[0].decision_id.clone().unwrap_or_default();
	// The file the decision said it may replace is gone before the owner sends the mapping
	rig.arr.state().episodes.insert(603, None);

	let answered = submit_with(&rig, &desk(&rig), &id, &["601", "602", "604"]).await?;
	let review = rig.reviews.review(&id).await?;
	let second = answered.decision_id.clone().unwrap_or_default();
	let imports_before_approval = rig.arr.state().imports.len();
	// The owner checks the page again and approves what the new decision says
	let approved = submit_with(&rig, &desk(&rig), &id, &["601", "602", "604"]).await?;

	assert!(!answered.approved);
	assert_eq!(
		answered
			.problems
			.first()
			.map(|problem| problem.kind.as_str()),
		Some("asked_again")
	);
	assert_eq!(ran(&answered), Some(OutcomeKind::NeedsDecision));
	assert_ne!(second, first);
	assert_eq!(
		review.as_ref().and_then(|review| review.decision.clone()),
		Some(second)
	);
	assert_eq!(
		review.as_ref().map(|review| review.status),
		Some(ReviewStatus::Open)
	);
	assert!(review.and_then(|review| review.approved).is_none());
	assert_eq!(imports_before_approval, 0);
	assert_eq!(ran(&approved), Some(OutcomeKind::Succeeded));
	assert_eq!(rig.arr.state().imports.len(), 1);
	Ok(())
}

/// Whether the choice of episode `episode` alone says it replaces a file, as `review` has it.
fn replaces(review: Option<&super::super::review::Review>, episode: i64) -> Option<bool> {
	review?
		.draft
		.targets
		.iter()
		.find(|target| target.episodes == [episode])
		.map(|target| target.replaces)
}

#[tokio::test]
async fn a_mapping_kept_over_a_file_that_vanished_is_approved_again() -> TestResult {
	let mut input = titleless();
	// The third episode's file failed its check: the review may map a file over it
	input.episodes[2].existing = crate::import::ExistingFile::Present {
		quality: WEB_1080,
		failed_file_check: true,
	};
	let download = download(&input, &[]);
	let id = draft(&crate::import::plan(&input), &input, &download).id();
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;
	rig.act(&input, &download).await?;
	let opened = rig.reviews.review(&id).await?;
	// The file the review would replace is gone before the owner sends the mapping
	rig.arr.state().episodes.insert(603, None);

	let answered = submit_with(&rig, &desk(&rig), &id, &["601", "602", "603"]).await?;
	let reopened = rig.reviews.review(&id).await?;
	// The owner keeps the episode whose file is gone, and approves once more
	let approved = submit_with(&rig, &desk(&rig), &id, &["601", "602", "603"]).await?;
	let arr = rig.arr.state();
	let imported: Vec<i64> = arr
		.imports
		.iter()
		.flat_map(|(files, _)| files.iter().flat_map(|file| file.episode_ids.clone()))
		.collect();

	assert!(
		opened
			.as_ref()
			.is_some_and(|review| review.draft.existing.contains_key(&603))
	);
	assert_eq!(ran(&answered), Some(OutcomeKind::NeedsDecision));
	assert!(
		reopened
			.as_ref()
			.is_some_and(|review| !review.draft.existing.contains_key(&603))
	);
	// Nor does the page it draws warn that a file of the episode is replaced
	assert_eq!(replaces(opened.as_ref(), 603), Some(true));
	assert_eq!(replaces(reopened.as_ref(), 603), Some(false));
	assert!(reopened.as_ref().is_some_and(|review| {
		super::super::review::MappingView::of(review, true)
			.targets
			.iter()
			.any(|target| target.value == "603" && !target.replaces)
	}));
	assert_eq!(ran(&approved), Some(OutcomeKind::Succeeded));
	assert_eq!(imported, [601, 602, 603]);
	assert!(arr.episodes.get(&603).copied().flatten().is_some());
	Ok(())
}

#[tokio::test]
async fn a_read_back_reads_what_the_import_sent_whatever_its_review_became() -> TestResult {
	let input = titleless();
	let download = download(&input, &[]);
	let id = draft(&crate::import::plan(&input), &input, &download).id();
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;
	rig.act(&input, &download).await?;
	// The import is sent, but its files land only after the read-back gave up, the arr too busy
	// to say how its command stands
	{
		let mut arr = rig.arr.state();
		arr.imports_land_nothing = true;
		arr.commands_unreadable = true;
	}

	let answered = submit_with(&rig, &desk(&rig), &id, &["601", "602", "604"]).await?;
	let action = answered
		.outcome
		.as_ref()
		.and_then(|outcome| outcome.action_id.clone())
		.unwrap_or_default();
	let decision = answered.decision_id.clone().unwrap_or_default();
	{
		let mut arr = rig.arr.state();
		arr.commands_unreadable = false;

		for (episode, file) in [(601, 7_001), (602, 7_002), (604, 7_004)] {
			arr.episodes.insert(episode, Some(file));
		}
	}
	// The review moves on before the sweep reads the import back
	let moved = rig
		.reviews
		.ask_again(&id, &decision, "a-later-decision", None)
		.await?;
	rig.kernel.0.reverify().await?;
	let status = rig.kernel.0.action(&action).await?.status;

	assert_eq!(ran(&answered), Some(OutcomeKind::Unverified));
	assert!(moved);
	assert_eq!(status, Status::Succeeded);
	Ok(())
}

#[tokio::test]
async fn a_file_gone_since_the_review_opened_is_not_one_the_mapping_replaces() -> TestResult {
	let mut input = titleless();
	// The third episode's file failed its check: the review may map a file over it
	input.episodes[2].existing = crate::import::ExistingFile::Present {
		quality: WEB_1080,
		failed_file_check: true,
	};
	let download = download(&input, &[]);
	let id = draft(&crate::import::plan(&input), &input, &download).id();
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;
	rig.act(&input, &download).await?;
	let Some(review) = rig.reviews.review(&id).await? else {
		return Err("no review was opened".into());
	};
	// The file goes while the page is open, with nothing to tell the review
	rig.arr.state().episodes.insert(603, None);

	let files = checked(&rig, &review, &["601", "602", "603"])?;
	let over = files.iter().find(|file| file.episodes == [603]);

	assert!(review.draft.existing.contains_key(&603));
	assert!(over.is_some_and(|file| file.replacing.is_empty()));
	Ok(())
}
