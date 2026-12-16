//! The kernel's API, behind the gate: `/api/v1/core/actions…` and `/api/v1/core/decisions…`, and
//! the same writes under `/internal/core/…` for the pages, which post with the per-boot secret.
//!
//! Who may do what:
//!
//! - Reading the ledger, the switches and the inbox: anyone who may read.
//! - Proposing: `act:a1` for actions of class A0 and A1 and for anything that only prepares a
//!   decision (A3, ESC, or asked), `act:a2` for A2. An admin's session may do all of it. The
//!   kernel checks the scopes once more after every rule and mode is resolved: what they don't
//!   cover waits for the owner, whatever a rule says.
//! - Undoing: the scope of the action's class; an A3 action only from an admin's session.
//! - Answering a decision: `approve`, never by whoever prepared it or another token of the same
//!   agent. A person who asked for something on a page confirms it there themselves. A standing rule, an answer that destroys or replaces something, and letting a playbook
//!   try again only from an admin signed in, on the decisions page's route.
//! - The switches (modes, safe mode, taking a standing rule away): an admin, signed in. Never a
//!   token.
//! - A one-tap answer, and the notification outbox that holds the links: an admin, signed in.
//!
//! A write from a browser passed the gate's check that it came from octarr's own pages.

use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::routing::{get, post};
use http::{Response, StatusCode, Uri};
use serde::Deserialize;

use super::decisions::{Answer, Via};
use super::kernel::{ActionError, Authority, Kernel, UndoRequest};
use super::model::{Actor, Class, Mode, PlaybookMode, Policy, Proposal, Status};
use super::store::Filter;
use super::views::{LedgerAnswer, ProposeAnswer};
use crate::auth::principal::{api_error, missing_scope};
use crate::auth::{Principal, Role, Scope, Session};
use crate::jobs::{CORE_OWNER, Job, JobError};
use crate::log;
use crate::service::json;

/// The name of the kernel's sweep job.
pub const SWEEP_JOB: &str = "actions-sweep";

/// How often the sweep runs.
const SWEEP_EVERY: Duration = Duration::from_secs(30);

/// The kernel's job: the inbox's reminders and defaults, and a read-back of every row a call or a
/// restart left unsettled.
#[must_use]
pub fn sweep_job(kernel: Kernel) -> Job {
	Job::new(CORE_OWNER, SWEEP_JOB, SWEEP_EVERY, move |_| {
		let kernel = kernel.clone();

		async move {
			kernel.settle().await.map_err(JobError::failed)?;
			kernel.reverify().await.map_err(JobError::failed)?;
			Ok(())
		}
	})
}

fn refusal(error: &ActionError) -> Response<Body> {
	let message = error.to_string();

	match error {
		ActionError::Db(problem) => {
			log::error(format_args!("[actions] {problem}"));
			api_error(
				StatusCode::INTERNAL_SERVER_ERROR,
				"failed",
				"octarr couldn't do that just now. Try again.",
			)
		}
		ActionError::NotConcrete(_) => {
			api_error(StatusCode::UNPROCESSABLE_ENTITY, "not_concrete", &message)
		}
		ActionError::UnknownPlaybook(_) => {
			api_error(StatusCode::NOT_FOUND, "unknown_playbook", &message)
		}
		ActionError::NotFound => api_error(StatusCode::NOT_FOUND, "not_found", &message),
		ActionError::Invalid(_) => api_error(StatusCode::BAD_REQUEST, "invalid", &message),
		ActionError::Conflict(code, _) => api_error(StatusCode::CONFLICT, code, &message),
		ActionError::Forbidden(code, _) => api_error(StatusCode::FORBIDDEN, code, &message),
	}
}

fn answered<T: serde::Serialize>(result: Result<T, ActionError>) -> Response<Body> {
	match result {
		Ok(answer) => json(StatusCode::OK, &answer),
		Err(error) => refusal(&error),
	}
}

/// What a body says, or 400.
fn body<T: serde::de::DeserializeOwned>(bytes: &Bytes) -> Result<T, Response<Body>> {
	serde_json::from_slice(bytes).map_err(|error| {
		api_error(
			StatusCode::BAD_REQUEST,
			"invalid",
			&format!("The request's JSON doesn't fit: {error}"),
		)
	})
}

/// The value of `name` in the query of `uri`, the first time it is given.
fn query_value(uri: &Uri, name: &str) -> Option<String> {
	url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
		.find(|(key, _)| key == name)
		.map(|(_, value)| value.into_owned())
}

#[derive(Debug)]
struct LedgerQuery {
	service: Option<String>,
	class: Option<String>,
	status: Option<String>,
	limit: Option<String>,
}

impl LedgerQuery {
	fn of(uri: &Uri) -> Self {
		Self {
			service: query_value(uri, "service"),
			class: query_value(uri, "class"),
			status: query_value(uri, "status"),
			limit: query_value(uri, "limit"),
		}
	}

	fn filter(self) -> Result<Filter, ActionError> {
		let class = match self.class.as_deref().filter(|text| !text.is_empty()) {
			Some(text) => Some(
				Class::parse(text)
					.ok_or_else(|| ActionError::Invalid(format!("\"{text}\" is not a class.")))?,
			),
			None => None,
		};
		let status = match self.status.as_deref().filter(|text| !text.is_empty()) {
			Some(text) => Some(
				Status::parse(text)
					.ok_or_else(|| ActionError::Invalid(format!("\"{text}\" is not a status.")))?,
			),
			None => None,
		};

		Ok(Filter {
			service: self.service.filter(|service| !service.is_empty()),
			class,
			status,
			limit: match self.limit.as_deref().filter(|text| !text.is_empty()) {
				Some(text) => Some(text.parse().map_err(|_| {
					ActionError::Invalid(format!("\"{text}\" is not a number of rows."))
				})?),
				None => None,
			},
		})
	}
}

async fn ledger(State(kernel): State<Kernel>, _: Principal, uri: Uri) -> Response<Body> {
	answered(
		async {
			let filter = LedgerQuery::of(&uri).filter()?;

			Ok(LedgerAnswer {
				actions: kernel.list(filter).await?,
				settings: kernel.settings().await?,
			})
		}
		.await,
	)
}

async fn action(
	State(kernel): State<Kernel>,
	_: Principal,
	Path(id): Path<String>,
) -> Response<Body> {
	answered(kernel.action(&id).await)
}

async fn settings(State(kernel): State<Kernel>, _: Principal) -> Response<Body> {
	answered(kernel.settings().await)
}

/// `POST /api/v1/core/actions`: `{"service": "…", "items": [proposal, …]}`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProposeRequest {
	service: String,
	items: Vec<Proposal>,
}

/// The scope proposing `proposal` takes.
fn scope_to_propose(
	kernel: &Kernel,
	service: &str,
	proposal: &Proposal,
) -> Result<Scope, ActionError> {
	// A removal takes act:a2 even as a question for the owner
	if kernel.removes(service, proposal)? {
		return Ok(Scope::ActA2);
	}

	let class = kernel.authority_needed(service, proposal)?;

	Ok(match class {
		Class::A2 if !proposal.ask => Scope::ActA2,
		_ => Scope::ActA1,
	})
}

async fn propose(
	State(kernel): State<Kernel>,
	principal: Principal,
	bytes: Bytes,
) -> Response<Body> {
	let request: ProposeRequest = match body(&bytes) {
		Ok(request) => request,
		Err(response) => return response,
	};

	// Every item's scope, before any is proposed
	for item in &request.items {
		match scope_to_propose(&kernel, &request.service, item) {
			Ok(scope) if principal.allows(scope) => {}
			Ok(scope) => return missing_scope(scope),
			Err(error) => return refusal(&error),
		}
	}

	let actor = Actor::of(&principal);

	answered(
		kernel
			.propose_each(
				&request.service,
				request.items,
				&actor,
				Authority::of(&principal),
			)
			.await
			.map(|outcomes| ProposeAnswer { outcomes }),
	)
}

/// Whether `principal` may undo an action of `class`.
fn may_undo(principal: &Principal, class: Class) -> Result<(), Response<Body>> {
	let allowed = match class {
		Class::A1 => principal.allows(Scope::ActA1),
		Class::A2 => principal.allows(Scope::ActA2),
		Class::A0 | Class::A3 | Class::Esc => matches!(
			principal,
			Principal::Session(session) if session.user.role.allows(Role::Admin)
		),
	};

	if allowed {
		Ok(())
	} else if let (Principal::Token(_), Class::A1 | Class::A2) = (principal, class) {
		Err(missing_scope(if class == Class::A2 {
			Scope::ActA2
		} else {
			Scope::ActA1
		}))
	} else {
		Err(api_error(
			StatusCode::FORBIDDEN,
			"owner_only",
			"Only an admin, signed in, can undo this action.",
		))
	}
}

/// The body of an undo, which may be left out.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UndoBody {
	#[serde(default)]
	confirmed: bool,
}

async fn undo(
	kernel: Kernel,
	principal: Principal,
	id: String,
	bytes: Bytes,
	via: Via,
) -> Response<Body> {
	let original = match kernel.action(&id).await {
		Ok(original) => original,
		Err(error) => return refusal(&error),
	};

	// Only the page's route is a person's, and only for an admin signed in. An undo that destroys
	// something is refused to anyone else first, whatever their scopes: no scope would let it
	let in_person = via == Via::Page
		&& matches!(
			&principal,
			Principal::Session(session) if session.user.role.allows(Role::Admin)
		);

	if original.undoable && original.undo_destroys && !in_person {
		return refusal(&ActionError::Forbidden(
			"page_only",
			"Changing this back destroys something: only an admin on the Ledger page can undo it."
				.to_owned(),
		));
	}

	if let Err(response) = may_undo(&principal, original.class) {
		return response;
	}

	let body: UndoBody = if bytes.is_empty() {
		UndoBody::default()
	} else {
		match body(&bytes) {
			Ok(body) => body,
			Err(response) => return response,
		}
	};
	let request = UndoRequest {
		in_person,
		confirmed: body.confirmed,
	};

	answered(kernel.undo(&id, Actor::of(&principal), request).await)
}

/// `POST /api/v1/core/actions/mode`.
#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum ModeRequest {
	/// The global mode.
	SetMode {
		mode: Mode,
	},
	/// A service's (no playbook) or a playbook's own mode; `null` takes it away.
	SetPlaybookMode {
		service: String,
		#[serde(default)]
		playbook: Option<String>,
		#[serde(default)]
		mode: Option<PlaybookMode>,
	},
	EngageSafeMode {
		reason: String,
	},
	ClearSafeMode,
	/// Takes a standing Always or Never rule away.
	RemoveRule {
		id: String,
	},
}

/// The switches and the outbox are a person's: a token, whatever its scopes, is refused like a
/// viewer.
fn owner(principal: Principal) -> Result<Session, Response<Body>> {
	match principal {
		Principal::Session(session) if session.user.role.allows(Role::Admin) => Ok(session),
		_ => Err(api_error(
			StatusCode::FORBIDDEN,
			"owner_only",
			"Only an admin, signed in, can do that.",
		)),
	}
}

async fn switch(
	State(kernel): State<Kernel>,
	principal: Principal,
	bytes: Bytes,
) -> Response<Body> {
	let session = match owner(principal) {
		Ok(session) => session,
		Err(response) => return response,
	};
	let request: ModeRequest = match body(&bytes) {
		Ok(request) => request,
		Err(response) => return response,
	};
	let actor = Actor::user(session.user.id);

	answered(
		async {
			match request {
				ModeRequest::SetMode { mode } => kernel.set_mode(mode, &actor).await?,
				ModeRequest::SetPlaybookMode {
					service,
					playbook,
					mode,
				} => {
					kernel
						.set_playbook_mode(
							&service,
							playbook.as_deref().filter(|name| !name.is_empty()),
							mode,
							&actor,
						)
						.await?;
				}
				ModeRequest::EngageSafeMode { reason } => {
					let reason = reason.trim();

					if reason.is_empty() {
						return Err(ActionError::Invalid(
							"Say why safe mode is engaged.".to_owned(),
						));
					}

					kernel.engage_safe_mode(reason, &actor).await?;
				}
				ModeRequest::ClearSafeMode => {
					kernel.clear_safe_mode(&session).await?;
				}
				ModeRequest::RemoveRule { id } => kernel.remove_rule(&id, &session).await?,
			}

			kernel.settings().await
		}
		.await,
	)
}

async fn decisions(State(kernel): State<Kernel>, _: Principal) -> Response<Body> {
	answered(
		async {
			// The deadline job runs every half minute; a read never shows one past it as open
			kernel.settle().await?;
			kernel.decisions().await
		}
		.await,
	)
}

async fn decision(
	State(kernel): State<Kernel>,
	_: Principal,
	Path(id): Path<String>,
) -> Response<Body> {
	answered(
		async {
			kernel.settle().await?;
			kernel.decision(&id).await
		}
		.await,
	)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AnswerRequest {
	choice: String,
	#[serde(default)]
	remember: Option<Policy>,
	#[serde(default)]
	confirmed: bool,
}

async fn answer(
	kernel: Kernel,
	principal: Principal,
	id: String,
	bytes: Bytes,
	via: Via,
) -> Response<Body> {
	if !principal.allows(Scope::Approve) {
		return missing_scope(Scope::Approve);
	}

	// The page's route is a person's: an admin signed in, never a token
	let principal = match (via, principal) {
		(Via::Page, principal) => match owner(principal) {
			Ok(session) => Principal::Session(session),
			Err(response) => return response,
		},
		(_, principal) => principal,
	};

	let request: AnswerRequest = match body(&bytes) {
		Ok(request) => request,
		Err(response) => return response,
	};

	answered(
		async {
			// An answer after the deadline finds the default applied
			kernel.settle().await?;
			kernel
				.answer(
					&id,
					Answer {
						choice: request.choice,
						remember: request.remember,
						confirmed: request.confirmed,
						via,
					},
					Actor::of(&principal),
				)
				.await
		}
		.await,
	)
}

/// The outbox holds one-tap links, which answer: an admin's, signed in, and never a token's.
async fn notifications(State(kernel): State<Kernel>, principal: Principal) -> Response<Body> {
	if let Err(response) = owner(principal) {
		return response;
	}

	answered(
		async {
			kernel.settle().await?;
			kernel.notifications().await
		}
		.await,
	)
}

async fn one_tap(State(kernel): State<Kernel>, _: Session, uri: Uri) -> Response<Body> {
	let token = query_value(&uri, "token").unwrap_or_default();

	answered(
		async {
			kernel.settle().await?;
			kernel.one_tap(&token).await
		}
		.await,
	)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OneTapRequest {
	token: String,
}

async fn answer_one_tap(
	State(kernel): State<Kernel>,
	session: Session,
	bytes: Bytes,
) -> Response<Body> {
	// A link is a person's to follow, and only one who may approve answers with it
	if !session.user.role.allows(Role::Admin) {
		return missing_scope(Scope::Approve);
	}

	let request: OneTapRequest = match body(&bytes) {
		Ok(request) => request,
		Err(response) => return response,
	};

	answered(
		async {
			kernel.settle().await?;
			kernel
				.answer_one_tap(&request.token, Actor::user(session.user.id))
				.await
		}
		.await,
	)
}

/// The routes: the API, and the writes again under `/internal/core/` for the pages.
pub fn routes(kernel: Kernel) -> Router {
	Router::new()
		.route("/api/v1/core/actions", get(ledger).post(propose))
		.route("/api/v1/core/actions/mode", get(settings).post(switch))
		.route("/api/v1/core/actions/{id}", get(action))
		.route(
			"/api/v1/core/actions/{id}/undo",
			post(
				|State(kernel): State<Kernel>,
				 principal: Principal,
				 Path(id): Path<String>,
				 bytes: Bytes| undo(kernel, principal, id, bytes, Via::Api),
			),
		)
		.route("/api/v1/core/decisions", get(decisions))
		.route(
			"/api/v1/core/decisions/one-tap",
			get(one_tap).post(answer_one_tap),
		)
		.route("/api/v1/core/decisions/notifications", get(notifications))
		.route("/api/v1/core/decisions/{id}", get(decision))
		.route(
			"/api/v1/core/decisions/{id}/answer",
			post(
				|State(kernel): State<Kernel>,
				 principal: Principal,
				 Path(id): Path<String>,
				 bytes: Bytes| answer(kernel, principal, id, bytes, Via::Api),
			),
		)
		.route("/internal/core/actions", post(propose))
		.route("/internal/core/actions/mode", post(switch))
		.route(
			"/internal/core/actions/{id}/undo",
			post(
				|State(kernel): State<Kernel>,
				 principal: Principal,
				 Path(id): Path<String>,
				 bytes: Bytes| undo(kernel, principal, id, bytes, Via::Page),
			),
		)
		.route("/internal/core/decisions/one-tap", post(answer_one_tap))
		.route(
			"/internal/core/decisions/{id}/answer",
			post(
				|State(kernel): State<Kernel>,
				 principal: Principal,
				 Path(id): Path<String>,
				 bytes: Bytes| answer(kernel, principal, id, bytes, Via::Page),
			),
		)
		.with_state(kernel)
}
