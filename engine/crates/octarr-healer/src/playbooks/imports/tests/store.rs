//! The healer's own tables behind the reviews, the plans' steps and the searches a plan owes.

use octarr_core::service::Registrar;

use super::super::reviews::{DbReviews, PendingSearch};
use super::*;
use crate::playbooks::imports::review::ReviewStatus;
use crate::service::Healer;

/// The reviews in a migrated database of the test's own.
async fn store(dir: &Scratch) -> Result<(Database, DbReviews), Box<dyn std::error::Error>> {
	let db = Database::open(dir.0.join("octarr.db"), DbOptions::default()).await?;
	let mut registrar = Registrar::new();
	registrar.register(Healer::default())?;
	db.migrate(&registrar.migrations()).await?;
	let reviews = DbReviews(db.confined_for_tests("healer"));

	Ok((db, reviews))
}

/// A search kept for the step `step`.
fn kept(step: &str) -> PendingSearch {
	PendingSearch {
		download: DOWNLOAD.to_owned(),
		step: step.to_owned(),
		app: APP.to_owned(),
		queue_row: QUEUE_ROW,
		proposal: Proposal::new(
			super::super::SEARCH,
			octarr_core::actions::Target::new("episode", "805"),
			"Search for episode 805 on its own.",
		),
		attempts: 0,
		at: 1_000,
	}
}

#[tokio::test]
async fn the_searches_a_plan_owes_are_kept_until_they_go_through_or_run_out() -> TestResult {
	let dir = Scratch::new()?;
	let (db, reviews) = store(&dir).await?;

	reviews.keep_search(kept("one")).await?;
	reviews.keep_search(kept("two")).await?;
	// Kept again by a later pass: the first stays as it was
	reviews
		.keep_search(PendingSearch {
			attempts: 9,
			..kept("one")
		})
		.await?;
	reviews.searched(DOWNLOAD, "one", false, 2, 2_000).await?;
	let once = reviews.kept_search(DOWNLOAD, "one").await?;
	reviews.searched(DOWNLOAD, "one", false, 2, 3_000).await?;
	reviews.searched(DOWNLOAD, "two", true, 2, 3_000).await?;
	let left = reviews.kept_searches().await?;

	assert_eq!(
		once.map(|search| (search.attempts, search.at, search.proposal.playbook)),
		Some((1, 2_000, super::super::SEARCH.to_owned()))
	);
	assert_eq!(left, []);
	db.close().await?;
	Ok(())
}

#[tokio::test]
async fn a_review_follows_a_new_decision_and_a_stale_one_drops_nothing() -> TestResult {
	let dir = Scratch::new()?;
	let (db, reviews) = store(&dir).await?;
	let input = input(
		vec![file("Copperline.S01/reel.mkv", true, Some(1_380))],
		vec![episode(1, 1, "Lamp Oil")],
		"Copperline.S01.1080p.WEB-DL.x264-NOGRP",
		&[1],
		true,
	);
	let download = download(&input, &[]);
	let draft = super::super::dispatch::draft(&crate::import::plan(&input), &input, &download);

	let id = reviews.open(draft, 1_000).await?;
	reviews.attach(&id, "first").await?;
	reviews.approve(&id, Vec::new(), 2_000).await?;
	// A failed submission of an older decision drops nothing
	reviews.reopen(&id, "older", None).await?;
	let kept_approved = reviews.review(&id).await?.map(|review| review.status);
	let moved = reviews.ask_again(&id, "first", "second", None).await?;
	let stale = reviews.ask_again(&id, "first", "third", None).await?;
	let review = reviews.review(&id).await?;
	reviews
		.record_step(DOWNLOAD, "refresh", "unverified", Some("action-1"), 3_000)
		.await?;
	let step = reviews.step(DOWNLOAD, "refresh").await?;

	assert_eq!(kept_approved, Some(ReviewStatus::Approved));
	assert!(moved);
	assert!(!stale);
	assert_eq!(
		review
			.as_ref()
			.and_then(|review| review.decision.as_deref()),
		Some("second")
	);
	assert_eq!(
		review.as_ref().map(|review| review.status),
		Some(ReviewStatus::Open)
	);
	assert!(review.and_then(|review| review.approved).is_none());
	assert_eq!(
		step.and_then(|step| step.action).as_deref(),
		Some("action-1")
	);
	db.close().await?;
	Ok(())
}
