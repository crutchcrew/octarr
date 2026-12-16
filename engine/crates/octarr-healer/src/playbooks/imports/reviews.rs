//! Where the import playbooks keep what outlives one pass: the reviews waiting for the owner, the
//! import plans the healer made itself, how each step of a download's plan last went, the
//! searches a plan still owes after it released the download's queue row, and what each import
//! sent.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, PoisonError};

use octarr_core::actions::Proposal;
use octarr_core::db::rusqlite::{self, OptionalExtension as _, params};
use octarr_core::db::{DbError, ServiceDatabase};
use octarr_core::service::BoxFuture;

use serde::{Deserialize, Serialize};

use super::arr::FileId;
use super::handlers::FileParams;
use super::review::{Review, ReviewDraft, ReviewStatus};

/// How a step of a plan last went: the outcome the kernel gave it, and when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepRecord {
	/// The outcome, as the kernel names it (`succeeded`, `shadow`, `needs_decision`, …).
	pub outcome: String,
	/// The kernel's action, when the step made one.
	pub action: Option<String>,
	pub at: i64,
}

/// A search a plan owes once it released the download's queue row.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingSearch {
	pub download: String,
	/// The step's key in the plan.
	pub step: String,
	/// The arr instance.
	pub app: String,
	/// The queue row whose release comes first: the search waits while the queue holds it.
	pub queue_row: i64,
	pub proposal: Proposal,
	/// How many times it was proposed and did not go through.
	pub attempts: u32,
	/// When it was kept, or last proposed.
	pub at: i64,
}

/// What an import sent, kept by its action right before the call: the files and the file each
/// episode had then. The read-back reads this alone, whatever happens to the review after.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportRun {
	pub files: Vec<FileParams>,
	pub baseline: BTreeMap<i64, Option<FileId>>,
}

/// The reviews, the plans and the steps.
pub trait Reviews: Send + Sync {
	/// Opens a review of `draft` at `now`, or finds the one open for the same download and files.
	/// Its id.
	fn open(&self, draft: ReviewDraft, now: i64) -> BoxFuture<'_, Result<String, DbError>>;

	/// Notes the decision in the inbox that runs the review's import.
	fn attach<'a>(&'a self, id: &'a str, decision: &'a str) -> BoxFuture<'a, Result<(), DbError>>;

	/// One review.
	fn review<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Option<Review>, DbError>>;

	/// The id of the review whose import `decision` runs.
	fn by_decision<'a>(
		&'a self,
		decision: &'a str,
	) -> BoxFuture<'a, Result<Option<String>, DbError>>;

	/// Takes the owner's mapping for a review: true when it is open, or approved already with the
	/// very same mapping, so a page that sends it again after a failure goes on where it stopped.
	fn approve<'a>(
		&'a self,
		id: &'a str,
		files: Vec<FileParams>,
		now: i64,
	) -> BoxFuture<'a, Result<bool, DbError>>;

	/// Opens an approved review again, its mapping dropped, while `decision` is still the one it
	/// is for: the import that decision runs did not start. `draft`, when there is one, is the
	/// review as the arr is now.
	fn reopen<'a>(
		&'a self,
		id: &'a str,
		decision: &'a str,
		draft: Option<&'a ReviewDraft>,
	) -> BoxFuture<'a, Result<(), DbError>>;

	/// Moves a review from decision `from` to `to`, the one the kernel asked instead, and opens it
	/// again for the owner, its mapping dropped and its draft `draft`, when there is one. False
	/// when it is not on `from` any more.
	fn ask_again<'a>(
		&'a self,
		id: &'a str,
		from: &'a str,
		to: &'a str,
		draft: Option<&'a ReviewDraft>,
	) -> BoxFuture<'a, Result<bool, DbError>>;

	/// The mapping the owner approved, once there is one.
	fn approved<'a>(
		&'a self,
		id: &'a str,
	) -> BoxFuture<'a, Result<Option<Vec<FileParams>>, DbError>>;

	/// Keeps the import plan `digest` for `download` as one the healer made.
	fn authorize<'a>(
		&'a self,
		digest: &'a str,
		download: &'a str,
		now: i64,
	) -> BoxFuture<'a, Result<(), DbError>>;

	/// Whether the healer made the import plan `digest`.
	fn authorized<'a>(&'a self, digest: &'a str) -> BoxFuture<'a, Result<bool, DbError>>;

	/// How the step `step` of `download`'s plan last went.
	fn step<'a>(
		&'a self,
		download: &'a str,
		step: &'a str,
	) -> BoxFuture<'a, Result<Option<StepRecord>, DbError>>;

	/// Notes how the step `step` of `download`'s plan went at `now`, and the action it made.
	fn record_step<'a>(
		&'a self,
		download: &'a str,
		step: &'a str,
		outcome: &'a str,
		action: Option<&'a str>,
		now: i64,
	) -> BoxFuture<'a, Result<(), DbError>>;

	/// Keeps `search` until it goes through, unless it is kept already.
	fn keep_search(&self, search: PendingSearch) -> BoxFuture<'_, Result<(), DbError>>;

	/// The search kept for the step `step` of `download`'s plan.
	fn kept_search<'a>(
		&'a self,
		download: &'a str,
		step: &'a str,
	) -> BoxFuture<'a, Result<Option<PendingSearch>, DbError>>;

	/// Every search kept.
	fn kept_searches(&self) -> BoxFuture<'_, Result<Vec<PendingSearch>, DbError>>;

	/// Notes how a kept search went at `now`: one that went through, or that was tried `most`
	/// times, is dropped.
	fn searched<'a>(
		&'a self,
		download: &'a str,
		step: &'a str,
		through: bool,
		most: u32,
		now: i64,
	) -> BoxFuture<'a, Result<(), DbError>>;

	/// Keeps what the import `action` sends, right before it sends it.
	fn keep_run<'a>(
		&'a self,
		action: &'a str,
		run: ImportRun,
	) -> BoxFuture<'a, Result<(), DbError>>;

	/// What the import `action` sent.
	fn run<'a>(&'a self, action: &'a str) -> BoxFuture<'a, Result<Option<ImportRun>, DbError>>;
}

/// The reviews in memory: for the tests and the rehearsal.
#[derive(Debug, Default)]
pub struct MemoryReviews {
	reviews: Mutex<BTreeMap<String, Review>>,
	plans: Mutex<BTreeSet<String>>,
	steps: Mutex<BTreeMap<(String, String), StepRecord>>,
	searches: Mutex<BTreeMap<(String, String), PendingSearch>>,
	runs: Mutex<BTreeMap<String, ImportRun>>,
}

impl MemoryReviews {
	fn reviews(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Review>> {
		self.reviews.lock().unwrap_or_else(PoisonError::into_inner)
	}

	fn plans(&self) -> std::sync::MutexGuard<'_, BTreeSet<String>> {
		self.plans.lock().unwrap_or_else(PoisonError::into_inner)
	}

	fn steps(&self) -> std::sync::MutexGuard<'_, BTreeMap<(String, String), StepRecord>> {
		self.steps.lock().unwrap_or_else(PoisonError::into_inner)
	}

	fn searches(&self) -> std::sync::MutexGuard<'_, BTreeMap<(String, String), PendingSearch>> {
		self.searches.lock().unwrap_or_else(PoisonError::into_inner)
	}

	fn runs(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, ImportRun>> {
		self.runs.lock().unwrap_or_else(PoisonError::into_inner)
	}
}

impl Reviews for MemoryReviews {
	fn open(&self, draft: ReviewDraft, now: i64) -> BoxFuture<'_, Result<String, DbError>> {
		Box::pin(async move {
			let id = draft.id();

			self.reviews().entry(id.clone()).or_insert_with(|| Review {
				id: id.clone(),
				decision: None,
				status: ReviewStatus::Open,
				draft,
				approved: None,
				created_at: now,
			});

			Ok(id)
		})
	}

	fn attach<'a>(&'a self, id: &'a str, decision: &'a str) -> BoxFuture<'a, Result<(), DbError>> {
		Box::pin(async move {
			if let Some(review) = self.reviews().get_mut(id) {
				review.decision = Some(decision.to_owned());
			}

			Ok(())
		})
	}

	fn review<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Option<Review>, DbError>> {
		Box::pin(async move { Ok(self.reviews().get(id).cloned()) })
	}

	fn by_decision<'a>(
		&'a self,
		decision: &'a str,
	) -> BoxFuture<'a, Result<Option<String>, DbError>> {
		Box::pin(async move {
			Ok(self
				.reviews()
				.values()
				.find(|review| review.decision.as_deref() == Some(decision))
				.map(|review| review.id.clone()))
		})
	}

	fn approve<'a>(
		&'a self,
		id: &'a str,
		files: Vec<FileParams>,
		_now: i64,
	) -> BoxFuture<'a, Result<bool, DbError>> {
		Box::pin(async move {
			Ok(match self.reviews().get_mut(id) {
				Some(review) if review.status == ReviewStatus::Open => {
					review.status = ReviewStatus::Approved;
					review.approved = Some(files);
					true
				}
				Some(review) if review.status == ReviewStatus::Approved => {
					review.approved.as_ref() == Some(&files)
				}
				_ => false,
			})
		})
	}

	fn reopen<'a>(
		&'a self,
		id: &'a str,
		decision: &'a str,
		draft: Option<&'a ReviewDraft>,
	) -> BoxFuture<'a, Result<(), DbError>> {
		Box::pin(async move {
			if let Some(review) = self.reviews().get_mut(id)
				&& review.status == ReviewStatus::Approved
				&& review.decision.as_deref() == Some(decision)
			{
				review.status = ReviewStatus::Open;
				review.approved = None;

				if let Some(draft) = draft {
					review.draft = draft.clone();
				}
			}

			Ok(())
		})
	}

	fn ask_again<'a>(
		&'a self,
		id: &'a str,
		from: &'a str,
		to: &'a str,
		draft: Option<&'a ReviewDraft>,
	) -> BoxFuture<'a, Result<bool, DbError>> {
		Box::pin(async move {
			Ok(match self.reviews().get_mut(id) {
				Some(review) if review.decision.as_deref() == Some(from) => {
					review.decision = Some(to.to_owned());
					review.status = ReviewStatus::Open;
					review.approved = None;

					if let Some(draft) = draft {
						review.draft = draft.clone();
					}
					true
				}
				_ => false,
			})
		})
	}

	fn approved<'a>(
		&'a self,
		id: &'a str,
	) -> BoxFuture<'a, Result<Option<Vec<FileParams>>, DbError>> {
		Box::pin(async move {
			Ok(self
				.reviews()
				.get(id)
				.and_then(|review| review.approved.clone()))
		})
	}

	fn authorize<'a>(
		&'a self,
		digest: &'a str,
		_download: &'a str,
		_now: i64,
	) -> BoxFuture<'a, Result<(), DbError>> {
		Box::pin(async move {
			self.plans().insert(digest.to_owned());
			Ok(())
		})
	}

	fn authorized<'a>(&'a self, digest: &'a str) -> BoxFuture<'a, Result<bool, DbError>> {
		Box::pin(async move { Ok(self.plans().contains(digest)) })
	}

	fn step<'a>(
		&'a self,
		download: &'a str,
		step: &'a str,
	) -> BoxFuture<'a, Result<Option<StepRecord>, DbError>> {
		Box::pin(async move {
			Ok(self
				.steps()
				.get(&(download.to_owned(), step.to_owned()))
				.cloned())
		})
	}

	fn record_step<'a>(
		&'a self,
		download: &'a str,
		step: &'a str,
		outcome: &'a str,
		action: Option<&'a str>,
		now: i64,
	) -> BoxFuture<'a, Result<(), DbError>> {
		Box::pin(async move {
			self.steps().insert(
				(download.to_owned(), step.to_owned()),
				StepRecord {
					outcome: outcome.to_owned(),
					action: action.map(str::to_owned),
					at: now,
				},
			);
			Ok(())
		})
	}

	fn keep_search(&self, search: PendingSearch) -> BoxFuture<'_, Result<(), DbError>> {
		Box::pin(async move {
			self.searches()
				.entry((search.download.clone(), search.step.clone()))
				.or_insert(search);
			Ok(())
		})
	}

	fn kept_search<'a>(
		&'a self,
		download: &'a str,
		step: &'a str,
	) -> BoxFuture<'a, Result<Option<PendingSearch>, DbError>> {
		Box::pin(async move {
			Ok(self
				.searches()
				.get(&(download.to_owned(), step.to_owned()))
				.cloned())
		})
	}

	fn kept_searches(&self) -> BoxFuture<'_, Result<Vec<PendingSearch>, DbError>> {
		Box::pin(async move { Ok(self.searches().values().cloned().collect()) })
	}

	fn searched<'a>(
		&'a self,
		download: &'a str,
		step: &'a str,
		through: bool,
		most: u32,
		now: i64,
	) -> BoxFuture<'a, Result<(), DbError>> {
		Box::pin(async move {
			let key = (download.to_owned(), step.to_owned());
			let mut searches = self.searches();
			let done = match searches.get_mut(&key) {
				Some(search) if !through => {
					search.attempts += 1;
					search.at = now;
					search.attempts >= most
				}
				_ => true,
			};

			if done {
				searches.remove(&key);
			}
			Ok(())
		})
	}

	fn keep_run<'a>(
		&'a self,
		action: &'a str,
		run: ImportRun,
	) -> BoxFuture<'a, Result<(), DbError>> {
		Box::pin(async move {
			self.runs().insert(action.to_owned(), run);
			Ok(())
		})
	}

	fn run<'a>(&'a self, action: &'a str) -> BoxFuture<'a, Result<Option<ImportRun>, DbError>> {
		Box::pin(async move { Ok(self.runs().get(action).cloned()) })
	}
}

/// The reviews in the healer's tables.
#[derive(Debug, Clone)]
pub struct DbReviews(pub ServiceDatabase);

fn json<T: serde::Serialize>(value: &T) -> Result<String, DbError> {
	serde_json::to_string(value)
		.map_err(|error| DbError::Sqlite(rusqlite::Error::ToSqlConversionFailure(Box::new(error))))
}

fn parsed<T: serde::de::DeserializeOwned>(text: &str) -> Result<T, DbError> {
	serde_json::from_str(text).map_err(|error| {
		DbError::Sqlite(rusqlite::Error::FromSqlConversionFailure(
			0,
			rusqlite::types::Type::Text,
			Box::new(error),
		))
	})
}

impl Reviews for DbReviews {
	fn open(&self, draft: ReviewDraft, now: i64) -> BoxFuture<'_, Result<String, DbError>> {
		Box::pin(async move {
			let id = draft.id();
			let body = json(&draft)?;
			let (row, download, fingerprint) = (
				id.clone(),
				draft.download.clone(),
				draft.fingerprint.clone(),
			);

			self.0
				.write(move |tx| {
					tx.execute(
						"INSERT INTO healer_import_reviews
							(id, download, fingerprint, status, draft, created_at)
						VALUES (?1, ?2, ?3, 'open', ?4, ?5)
						ON CONFLICT (id) DO NOTHING",
						params![row, download, fingerprint, body, now],
					)?;
					Ok::<_, DbError>(())
				})
				.await?;

			Ok(id)
		})
	}

	fn attach<'a>(&'a self, id: &'a str, decision: &'a str) -> BoxFuture<'a, Result<(), DbError>> {
		let (id, decision) = (id.to_owned(), decision.to_owned());

		Box::pin(async move {
			self.0
				.write(move |tx| {
					tx.execute(
						"UPDATE healer_import_reviews SET decision = ?2 WHERE id = ?1",
						params![id, decision],
					)?;
					Ok::<_, DbError>(())
				})
				.await
		})
	}

	fn review<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Option<Review>, DbError>> {
		let id = id.to_owned();

		Box::pin(async move {
			let row = self
				.0
				.read(move |connection| {
					Ok::<_, DbError>(
						connection
							.query_row(
								"SELECT id, decision, status, draft, approved, created_at
								FROM healer_import_reviews WHERE id = ?1",
								[id],
								|row| {
									Ok((
										row.get::<_, String>(0)?,
										row.get::<_, Option<String>>(1)?,
										row.get::<_, String>(2)?,
										row.get::<_, String>(3)?,
										row.get::<_, Option<String>>(4)?,
										row.get::<_, i64>(5)?,
									))
								},
							)
							.optional()?,
					)
				})
				.await?;

			let Some((id, decision, status, draft, approved, created_at)) = row else {
				return Ok(None);
			};

			Ok(Some(Review {
				id,
				decision,
				status: ReviewStatus::parse(&status).unwrap_or(ReviewStatus::Closed),
				draft: parsed(&draft)?,
				approved: approved.as_deref().map(parsed).transpose()?,
				created_at,
			}))
		})
	}

	fn by_decision<'a>(
		&'a self,
		decision: &'a str,
	) -> BoxFuture<'a, Result<Option<String>, DbError>> {
		let decision = decision.to_owned();

		Box::pin(async move {
			self.0
				.read(move |connection| {
					Ok::<_, DbError>(
						connection
							.query_row(
								"SELECT id FROM healer_import_reviews WHERE decision = ?1",
								[decision],
								|row| row.get::<_, String>(0),
							)
							.optional()?,
					)
				})
				.await
		})
	}

	fn approve<'a>(
		&'a self,
		id: &'a str,
		files: Vec<FileParams>,
		now: i64,
	) -> BoxFuture<'a, Result<bool, DbError>> {
		let id = id.to_owned();

		Box::pin(async move {
			let body = json(&files)?;

			self.0
				.write(move |tx| {
					// The same mapping again keeps the review as it is: a retry, not a change
					Ok::<_, DbError>(
						tx.execute(
							"UPDATE healer_import_reviews
							SET status = 'approved', approved = ?2,
								approved_at = coalesce(approved_at, ?3)
							WHERE id = ?1 AND (status = 'open'
								OR (status = 'approved' AND approved = ?2))",
							params![id, body, now],
						)? == 1,
					)
				})
				.await
		})
	}

	fn reopen<'a>(
		&'a self,
		id: &'a str,
		decision: &'a str,
		draft: Option<&'a ReviewDraft>,
	) -> BoxFuture<'a, Result<(), DbError>> {
		let (id, decision) = (id.to_owned(), decision.to_owned());

		Box::pin(async move {
			let body = draft.map(json).transpose()?;

			self.0
				.write(move |tx| {
					tx.execute(
						"UPDATE healer_import_reviews
						SET status = 'open', approved = NULL, approved_at = NULL,
							draft = coalesce(?3, draft)
						WHERE id = ?1 AND status = 'approved' AND decision = ?2",
						params![id, decision, body],
					)?;
					Ok::<_, DbError>(())
				})
				.await
		})
	}

	fn ask_again<'a>(
		&'a self,
		id: &'a str,
		from: &'a str,
		to: &'a str,
		draft: Option<&'a ReviewDraft>,
	) -> BoxFuture<'a, Result<bool, DbError>> {
		let (id, from, to) = (id.to_owned(), from.to_owned(), to.to_owned());

		Box::pin(async move {
			let body = draft.map(json).transpose()?;

			self.0
				.write(move |tx| {
					Ok::<_, DbError>(
						tx.execute(
							"UPDATE healer_import_reviews
							SET decision = ?3, status = 'open', approved = NULL, approved_at = NULL,
								draft = coalesce(?4, draft)
							WHERE id = ?1 AND decision = ?2",
							params![id, from, to, body],
						)? == 1,
					)
				})
				.await
		})
	}

	fn approved<'a>(
		&'a self,
		id: &'a str,
	) -> BoxFuture<'a, Result<Option<Vec<FileParams>>, DbError>> {
		Box::pin(async move { Ok(self.review(id).await?.and_then(|review| review.approved)) })
	}

	fn authorize<'a>(
		&'a self,
		digest: &'a str,
		download: &'a str,
		now: i64,
	) -> BoxFuture<'a, Result<(), DbError>> {
		let (digest, download) = (digest.to_owned(), download.to_owned());

		Box::pin(async move {
			self.0
				.write(move |tx| {
					tx.execute(
						"INSERT INTO healer_import_plans (digest, download, created_at)
						VALUES (?1, ?2, ?3) ON CONFLICT (digest) DO NOTHING",
						params![digest, download, now],
					)?;
					Ok::<_, DbError>(())
				})
				.await
		})
	}

	fn authorized<'a>(&'a self, digest: &'a str) -> BoxFuture<'a, Result<bool, DbError>> {
		let digest = digest.to_owned();

		Box::pin(async move {
			self.0
				.read(move |connection| {
					Ok::<_, DbError>(
						connection
							.query_row(
								"SELECT 1 FROM healer_import_plans WHERE digest = ?1",
								[digest],
								|_| Ok(()),
							)
							.optional()?
							.is_some(),
					)
				})
				.await
		})
	}

	fn step<'a>(
		&'a self,
		download: &'a str,
		step: &'a str,
	) -> BoxFuture<'a, Result<Option<StepRecord>, DbError>> {
		let (download, step) = (download.to_owned(), step.to_owned());

		Box::pin(async move {
			self.0
				.read(move |connection| {
					Ok::<_, DbError>(
						connection
							.query_row(
								"SELECT outcome, action, at FROM healer_import_steps
								WHERE download = ?1 AND step = ?2",
								[download, step],
								|row| {
									Ok(StepRecord {
										outcome: row.get(0)?,
										action: row.get(1)?,
										at: row.get(2)?,
									})
								},
							)
							.optional()?,
					)
				})
				.await
		})
	}

	fn record_step<'a>(
		&'a self,
		download: &'a str,
		step: &'a str,
		outcome: &'a str,
		action: Option<&'a str>,
		now: i64,
	) -> BoxFuture<'a, Result<(), DbError>> {
		let (download, step, outcome) = (download.to_owned(), step.to_owned(), outcome.to_owned());
		let action = action.map(str::to_owned);

		Box::pin(async move {
			self.0
				.write(move |tx| {
					tx.execute(
						"INSERT INTO healer_import_steps (download, step, outcome, action, at)
						VALUES (?1, ?2, ?3, ?4, ?5)
						ON CONFLICT (download, step) DO UPDATE
						SET outcome = excluded.outcome, action = excluded.action, at = excluded.at",
						params![download, step, outcome, action, now],
					)?;
					Ok::<_, DbError>(())
				})
				.await
		})
	}

	fn keep_search(&self, search: PendingSearch) -> BoxFuture<'_, Result<(), DbError>> {
		Box::pin(async move {
			let proposal = json(&search.proposal)?;

			self.0
				.write(move |tx| {
					tx.execute(
						"INSERT INTO healer_import_searches
							(download, step, app, queue_row, proposal, attempts, at)
						VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
						ON CONFLICT (download, step) DO NOTHING",
						params![
							search.download,
							search.step,
							search.app,
							search.queue_row,
							proposal,
							search.attempts,
							search.at
						],
					)?;
					Ok::<_, DbError>(())
				})
				.await
		})
	}

	fn kept_search<'a>(
		&'a self,
		download: &'a str,
		step: &'a str,
	) -> BoxFuture<'a, Result<Option<PendingSearch>, DbError>> {
		let (download, step) = (download.to_owned(), step.to_owned());

		Box::pin(async move {
			let rows = self
				.0
				.read(move |connection| {
					searches_where(
						connection,
						"WHERE download = ?1 AND step = ?2",
						&[&download, &step],
					)
				})
				.await?;

			Ok(rows.into_iter().next())
		})
	}

	fn kept_searches(&self) -> BoxFuture<'_, Result<Vec<PendingSearch>, DbError>> {
		Box::pin(async move {
			self.0
				.read(move |connection| searches_where(connection, "", &[]))
				.await
		})
	}

	fn searched<'a>(
		&'a self,
		download: &'a str,
		step: &'a str,
		through: bool,
		most: u32,
		now: i64,
	) -> BoxFuture<'a, Result<(), DbError>> {
		let (download, step) = (download.to_owned(), step.to_owned());

		Box::pin(async move {
			self.0
				.write(move |tx| {
					if !through {
						tx.execute(
							"UPDATE healer_import_searches SET attempts = attempts + 1, at = ?3
							WHERE download = ?1 AND step = ?2",
							params![download, step, now],
						)?;
					}

					tx.execute(
						"DELETE FROM healer_import_searches
						WHERE download = ?1 AND step = ?2 AND (?3 OR attempts >= ?4)",
						params![download, step, through, most],
					)?;
					Ok::<_, DbError>(())
				})
				.await
		})
	}

	fn keep_run<'a>(
		&'a self,
		action: &'a str,
		run: ImportRun,
	) -> BoxFuture<'a, Result<(), DbError>> {
		let action = action.to_owned();

		Box::pin(async move {
			let body = json(&run)?;

			self.0
				.write(move |tx| {
					tx.execute(
						"INSERT INTO healer_import_runs (action, run) VALUES (?1, ?2)
						ON CONFLICT (action) DO UPDATE SET run = excluded.run",
						[action, body],
					)?;
					Ok::<_, DbError>(())
				})
				.await
		})
	}

	fn run<'a>(&'a self, action: &'a str) -> BoxFuture<'a, Result<Option<ImportRun>, DbError>> {
		let action = action.to_owned();

		Box::pin(async move {
			let body = self
				.0
				.read(move |connection| {
					Ok::<_, DbError>(
						connection
							.query_row(
								"SELECT run FROM healer_import_runs WHERE action = ?1",
								[action],
								|row| row.get::<_, String>(0),
							)
							.optional()?,
					)
				})
				.await?;

			body.as_deref().map(parsed).transpose()
		})
	}
}

/// The searches kept, as `filter` picks them.
fn searches_where(
	connection: &rusqlite::Connection,
	filter: &str,
	values: &[&dyn rusqlite::ToSql],
) -> Result<Vec<PendingSearch>, DbError> {
	let mut statement = connection.prepare(&format!(
		"SELECT download, step, app, queue_row, proposal, attempts, at
		FROM healer_import_searches {filter} ORDER BY at, download, step"
	))?;
	let rows = statement
		.query_map(values, |row| {
			Ok((
				row.get::<_, String>(0)?,
				row.get::<_, String>(1)?,
				row.get::<_, String>(2)?,
				row.get::<_, i64>(3)?,
				row.get::<_, String>(4)?,
				row.get::<_, u32>(5)?,
				row.get::<_, i64>(6)?,
			))
		})?
		.collect::<Result<Vec<_>, _>>()?;

	rows.into_iter()
		.map(|(download, step, app, queue_row, proposal, attempts, at)| {
			Ok(PendingSearch {
				download,
				step,
				app,
				queue_row,
				proposal: parsed(&proposal)?,
				attempts,
				at,
			})
		})
		.collect()
}
