//! The mapping review's API: a review as its page shows it, and the owner's mapping checked
//! against the arr as it is now before it is taken.
//!
//! Taking a mapping and approving the decision it is for happen together, here: the decision's
//! own routes may only decline it. The action kernel then runs the import with the mapping as
//! the owner approved it, under every guard. A mapping whose decision could not be answered is
//! dropped again, so the review never reads as approved while its import waits; the same mapping
//! sent again goes on where a failed attempt stopped. One review takes one mapping at a time, so
//! a submission that failed never drops what another took meanwhile.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::get;
use octarr_core::actions::{
	APPROVE, ActionError, Actor, Answer, AnswerOutcome, DecisionStatus, Kernel, OutcomeKind,
	ServiceActions, Via,
};
use octarr_core::auth::{Principal, Role, api_not_found};
use octarr_core::db::unix_ms;
use octarr_core::log;
use octarr_core::service::{BoxFuture, json};
use serde::Serialize;

use crate::playbooks::imports::arr::{Arrs, ImportArr};
use crate::playbooks::imports::review::{
	MappingAnswer, MappingView, Problem, Review, ReviewStatus, Submission, validate,
};
use crate::playbooks::imports::reviews::Reviews;

/// Where the review page answers the decision a mapping is for: the healer's own way to the
/// kernel, the only one that may approve it.
pub trait Desk: Send + Sync {
	/// Approves `decision` as `answerer`.
	fn approve<'a>(
		&'a self,
		decision: &'a str,
		answerer: Actor,
	) -> BoxFuture<'a, Result<AnswerOutcome, ActionError>>;

	/// Whether `decision` still waits for an answer.
	fn open<'a>(&'a self, decision: &'a str) -> BoxFuture<'a, Result<bool, ActionError>>;
}

/// The answer the page gives: approved, confirmed on the page that said what it replaces.
fn approval() -> Answer {
	Answer {
		choice: APPROVE.to_owned(),
		remember: None,
		confirmed: true,
		via: Via::Page,
	}
}

impl Desk for ServiceActions {
	fn approve<'a>(
		&'a self,
		decision: &'a str,
		answerer: Actor,
	) -> BoxFuture<'a, Result<AnswerOutcome, ActionError>> {
		Box::pin(self.answer(decision, approval(), answerer))
	}

	fn open<'a>(&'a self, decision: &'a str) -> BoxFuture<'a, Result<bool, ActionError>> {
		Box::pin(async move { Ok(self.decision(decision).await?.status == DecisionStatus::Open) })
	}
}

/// The kernel itself on behalf of one service: for the tests, which have no service context.
pub struct KernelDesk(pub Kernel, pub &'static str);

impl Desk for KernelDesk {
	fn approve<'a>(
		&'a self,
		decision: &'a str,
		answerer: Actor,
	) -> BoxFuture<'a, Result<AnswerOutcome, ActionError>> {
		Box::pin(self.0.answer_for(self.1, decision, approval(), answerer))
	}

	fn open<'a>(&'a self, decision: &'a str) -> BoxFuture<'a, Result<bool, ActionError>> {
		Box::pin(async move { Ok(self.0.decision(decision).await?.status == DecisionStatus::Open) })
	}
}

/// One lock per review: a mapping is checked, kept, answered and, when its answer failed, dropped
/// again while no other submission of the same review runs.
#[derive(Debug, Default)]
pub struct Gate(Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>);

impl Gate {
	/// Holds the review `id` until the guard drops, once no other holds it.
	pub async fn hold(&self, id: &str) -> tokio::sync::OwnedMutexGuard<()> {
		let lock = {
			let mut locks = self.0.lock().unwrap_or_else(PoisonError::into_inner);
			// A lock nobody holds or waits on is dropped as the next one is taken
			locks.retain(|_, lock| Arc::strong_count(lock) > 1);
			Arc::clone(locks.entry(id.to_owned()).or_default())
		};

		lock.lock_owned().await
	}
}

/// An answer that is not a review or a mapping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Refusal {
	#[serde(skip)]
	pub status: StatusCode,
	pub error: &'static str,
	pub message: &'static str,
}

const fn refusal(status: StatusCode, error: &'static str, message: &'static str) -> Refusal {
	Refusal {
		status,
		error,
		message,
	}
}

const UNAVAILABLE: Refusal = refusal(
	StatusCode::SERVICE_UNAVAILABLE,
	"unavailable",
	"The healer's database did not answer.",
);

fn refused(refusal: &Refusal) -> Response {
	json(refusal.status, refusal)
}

/// The review routes, under `/api/v1/healer/mapping`.
pub fn routes(reviews: Arc<dyn Reviews>, arrs: Arc<dyn Arrs>, desk: Arc<dyn Desk>) -> Router {
	let (read, lookup) = (Arc::clone(&reviews), Arc::clone(&reviews));
	let (reader, looker) = (Arc::clone(&desk), Arc::clone(&desk));
	let gate = Arc::new(Gate::default());

	Router::new()
		.route(
			"/mapping/by-decision/{decision}",
			get(move |Path(decision): Path<String>| {
				let (reviews, desk) = (Arc::clone(&lookup), Arc::clone(&looker));
				async move { by_decision(reviews.as_ref(), desk.as_ref(), &decision).await }
			}),
		)
		.route(
			"/mapping/{id}",
			get(move |Path(id): Path<String>| {
				let (reviews, desk) = (Arc::clone(&read), Arc::clone(&reader));
				async move { show(reviews.as_ref(), desk.as_ref(), &id).await }
			})
			.post(
				move |principal: Principal, Path(id): Path<String>, body: Bytes| {
					let (reviews, arrs, desk, gate) = (
						Arc::clone(&reviews),
						Arc::clone(&arrs),
						Arc::clone(&desk),
						Arc::clone(&gate),
					);
					async move {
						take(
							Taking {
								reviews: reviews.as_ref(),
								arrs: arrs.as_ref(),
								desk: desk.as_ref(),
								gate: gate.as_ref(),
							},
							&principal,
							&id,
							&body,
						)
						.await
					}
				},
			)
			.layer(DefaultBodyLimit::max(BODY_LIMIT)),
		)
}

/// The largest mapping taken: a few hundred files and their choices.
const BODY_LIMIT: usize = 256 * 1024;

/// Whether the page offers the mapping to approve: an open review, or an approved one whose
/// decision still waits because the answer did not go through.
async fn answerable(desk: &dyn Desk, review: &Review) -> bool {
	match (review.status, review.decision.as_deref()) {
		(ReviewStatus::Open, _) => true,
		(ReviewStatus::Approved, Some(decision)) => desk.open(decision).await.unwrap_or(false),
		_ => false,
	}
}

async fn show(reviews: &dyn Reviews, desk: &dyn Desk, id: &str) -> Response {
	match reviews.review(id).await {
		Ok(Some(review)) => {
			let answerable = answerable(desk, &review).await;
			json(StatusCode::OK, &MappingView::of(&review, answerable))
		}
		Ok(None) => api_not_found(),
		Err(error) => {
			log::warn(format_args!("healer: a review could not be read: {error}"));
			refused(&UNAVAILABLE)
		}
	}
}

async fn by_decision(reviews: &dyn Reviews, desk: &dyn Desk, decision: &str) -> Response {
	match reviews.by_decision(decision).await {
		Ok(Some(id)) => show(reviews, desk, &id).await,
		Ok(None) => api_not_found(),
		Err(error) => {
			log::warn(format_args!("healer: a review could not be read: {error}"));
			refused(&UNAVAILABLE)
		}
	}
}

/// What a submission reaches: the reviews, the arrs, the kernel and the reviews' locks.
#[derive(Clone, Copy)]
pub struct Taking<'a> {
	pub reviews: &'a dyn Reviews,
	pub arrs: &'a dyn Arrs,
	pub desk: &'a dyn Desk,
	pub gate: &'a Gate,
}

async fn take(taking: Taking<'_>, principal: &Principal, id: &str, body: &Bytes) -> Response {
	// A mapping says which file becomes which episode: only an admin, signed in, approves one
	let admin =
		matches!(principal, Principal::Session(session) if session.user.role.allows(Role::Admin));
	if !admin {
		return refused(&refusal(
			StatusCode::FORBIDDEN,
			"forbidden",
			"Only an admin, signed in, approves a mapping.",
		));
	}

	let Ok(submission) = serde_json::from_slice::<Submission>(body) else {
		return refused(&refusal(
			StatusCode::BAD_REQUEST,
			"invalid",
			"The mapping is not one the page sends.",
		));
	};

	match submit(taking, Actor::of(principal), id, &submission, unix_ms()).await {
		Ok(answer) => json(StatusCode::OK, &answer),
		Err(refusal) => refused(&refusal),
	}
}

/// A mapping that was not taken, and why.
fn not_taken(review: &Review, problems: Vec<Problem>) -> MappingAnswer {
	MappingAnswer {
		approved: false,
		decision_id: review.decision.clone(),
		problems,
		outcome: None,
	}
}

/// Takes `submission` for the review `id`, checked against the arr as it is now, and approves
/// the decision it is for as `answerer` at `now`. A mapping with problems, or whose decision
/// could not be answered, comes back not taken and the review stays the owner's. When the kernel
/// asks again instead, because what the import replaces changed, the review moves to the new
/// decision and waits for the owner once more.
///
/// # Errors
///
/// A [`Refusal`] for a review that is not there, or a store or an arr that did not answer.
pub async fn submit(
	taking: Taking<'_>,
	answerer: Actor,
	id: &str,
	submission: &Submission,
	now: i64,
) -> Result<MappingAnswer, Refusal> {
	let Taking {
		reviews,
		arrs,
		desk,
		gate,
	} = taking;
	// Read, kept, answered and dropped again as one, for this review alone
	let _held = gate.hold(id).await;
	let review = match reviews.review(id).await {
		Ok(Some(review)) => review,
		Ok(None) => {
			return Err(refusal(
				StatusCode::NOT_FOUND,
				"not_found",
				"There is no such review.",
			));
		}
		Err(_) => return Err(UNAVAILABLE),
	};
	let Some(arr) = arrs.arr(&review.draft.app) else {
		return Err(refusal(
			StatusCode::SERVICE_UNAVAILABLE,
			"unavailable",
			"The arr of the review is not configured any more.",
		));
	};
	// The arr as it is now: a mapping drawn from files that changed is not taken
	let (Ok(offered), Ok(episodes)) = (
		arr.offered(&review.draft.download).await,
		arr.episode_files(review.draft.series).await,
	) else {
		return Err(refusal(
			StatusCode::SERVICE_UNAVAILABLE,
			"unavailable",
			"The arr did not answer: the mapping was not checked, nor taken.",
		));
	};

	// A mapping with problems is an answer the page shows beside the table, not a failure
	let files = match validate(&review, submission, &offered, &episodes) {
		Ok(files) => files,
		Err(problems) => return Ok(not_taken(&review, problems)),
	};
	let Some(decision) = review.decision.clone() else {
		return Ok(not_taken(
			&review,
			vec![Problem::new(
				"not_open",
				"The review has no decision to answer yet: try again after the next pass.",
			)],
		));
	};

	match reviews.approve(id, files, now).await {
		Ok(true) => {}
		Ok(false) => {
			return Ok(not_taken(
				&review,
				vec![Problem::new(
					"not_open",
					"The review was answered already, with another mapping or none.",
				)],
			));
		}
		Err(_) => return Err(UNAVAILABLE),
	}

	let ran = desk.approve(&decision, answerer).await;

	answered(reviews, desk, arr.as_ref(), &review, decision, ran).await
}

/// What a submission comes to once its decision was answered, or could not be.
async fn answered(
	reviews: &dyn Reviews,
	desk: &dyn Desk,
	arr: &dyn ImportArr,
	review: &Review,
	decision: String,
	ran: Result<AnswerOutcome, ActionError>,
) -> Result<MappingAnswer, Refusal> {
	let id = review.id.as_str();
	// A review open for the owner again shows the files the episodes have now, not the ones it
	// was opened with; an arr that does not answer leaves the draft as it was
	let refreshed = async {
		arr.episode_files(review.draft.series)
			.await
			.ok()
			.map(|episodes| review.draft.refreshed(&episodes))
	};

	match ran {
		Ok(ran) => {
			let asked = ran.outcome.as_ref().and_then(|outcome| {
				(outcome.result == OutcomeKind::NeedsDecision)
					.then(|| outcome.decision_id.clone())
					.flatten()
					.filter(|asked| *asked != decision)
			});

			let Some(asked) = asked else {
				return Ok(MappingAnswer {
					approved: true,
					decision_id: Some(decision),
					problems: Vec::new(),
					outcome: ran.outcome,
				});
			};

			// What the import replaces changed since the page was drawn: the kernel asks again,
			// and the review follows the new decision, open for the owner to check once more
			let draft = refreshed.await;

			if reviews
				.ask_again(id, &decision, &asked, draft.as_ref())
				.await
				.is_err()
			{
				return Err(UNAVAILABLE);
			}

			Ok(MappingAnswer {
				approved: false,
				decision_id: Some(asked),
				problems: vec![Problem::new(
					"asked_again",
					"What the import would replace changed since the page was drawn: check the mapping again.",
				)],
				outcome: ran.outcome,
			})
		}
		Err(error) => {
			// The import did not start: the review is the owner's again, unless its decision
			// was answered some other way meanwhile
			if desk.open(&decision).await.unwrap_or(false)
				&& let Err(error) = reviews
					.reopen(id, &decision, refreshed.await.as_ref())
					.await
			{
				log::warn(format_args!(
					"healer: a review could not be opened again: {error}"
				));
			}

			Ok(not_taken(
				review,
				vec![Problem::new(
					"not_answered",
					format!("The mapping's decision could not be approved: {error}"),
				)],
			))
		}
	}
}
