//! The decision inbox: what the kernel asks or tells the owner, how an answer runs the prepared
//! action, the notification outbox with its reminders, and the default at the deadline.

use rusqlite::{Connection, OptionalExtension as _, Row, params};

use super::guards::{DAY_MS, HOUR_MS};
use super::kernel::{
	ACTIONS_TOPIC, ActionError, Approval, Authority, DECISIONS_TOPIC, Kernel, answerer_kind,
};
use super::model::{Actor, ActorKind, Class, DecisionStatus, Policy, Preview, Proposal, Target};
use super::one_tap;
use super::store;
use super::views::{
	AnswerOutcome, Answerer, Choice, DecisionView, DecisionsAnswer, NotificationView,
	NotificationsAnswer, OneTapAnswer, OneTapLink, Outcome, OutcomeKind,
};
use crate::db::DbError;
use crate::notify::LastDigest;

/// The row of `settings` that keeps the last digest sent: its slot and number.
const LAST_DIGEST_KEY: &str = "notify.last_digest";

/// A kept last digest, `<slot> <number>`.
fn read_last_digest(value: &str) -> Option<LastDigest> {
	let (slot, number) = value.split_once(' ')?;

	Some(LastDigest {
		slot: slot.parse().ok()?,
		number: number.parse().ok()?,
	})
}
use crate::log;

/// The answer that runs the prepared action.
pub const APPROVE: &str = "approve";
/// The answer that changes nothing: the default of every decision that asks.
pub const DENY: &str = "deny";
/// The answer to a decision that only tells: the owner saw it. Its default.
pub const ACKNOWLEDGE: &str = "acknowledge";
/// The answer that starts a playbook's attempt count at a target again.
pub const RESET_ATTEMPTS: &str = "reset_attempts";

/// The longest deadline a proposer may set.
const MAX_DEADLINE_MS: i64 = 30 * DAY_MS;

/// How often a decision still open reminds the owner after the first three days.
const WEEK_MS: i64 = 7 * DAY_MS;

/// The page a one-tap link opens.
pub const ONE_TAP_PAGE: &str = "/decisions/one-tap";

/// The most notifications [`Kernel::unsent_notifications`] hands over at once.
pub const UNSENT_MAX: usize = 200;

/// The wait after a notification's first refused try, doubled for each one after.
const RETRY_FIRST_MS: i64 = 60 * 1000;

/// The longest wait before a refused notification is tried again.
const RETRY_MAX_MS: i64 = 60 * 60 * 1000;

/// A notification of the outbox that is due and not sent yet, with the decision it is about as
/// it stands now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unsent {
	pub id: String,
	/// `created`, `reminder_24h`, `reminder_72h`, `reminder_weekly` or `defaulted`.
	pub kind: String,
	/// When it was due, in Unix milliseconds.
	pub due_at: i64,
	/// When it became a line of the digest, in Unix milliseconds, if it did.
	pub queued_at: Option<i64>,
	/// The answers that destroy nothing, one page each.
	pub links: Vec<OneTapLink>,
	pub decision: DecisionView,
}

/// A page of [`Kernel::queued_notifications`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedPage {
	pub notifications: Vec<Unsent>,
	/// The id the next page starts after, or `None` when this was the last.
	pub next: Option<String>,
}

/// How an answer came in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
	/// The inbox page.
	Page,
	/// `/api/v1/core/decisions/{id}/answer`.
	Api,
	/// A one-tap link.
	OneTap,
}

impl Via {
	const fn as_str(self) -> &'static str {
		match self {
			Self::Page => "page",
			Self::Api => "api",
			Self::OneTap => "one_tap",
		}
	}
}

/// An answer to a decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
	pub choice: String,
	/// Also keep it as a rule for what the decision is about. Only a person signed in makes one.
	pub remember: Option<Policy>,
	/// The answerer confirmed a choice that destroys or replaces something.
	pub confirmed: bool,
	pub via: Via,
}

impl Answer {
	/// Whether it came from an admin, signed in, on the decisions page: the only answer that may
	/// confirm what destroys something, or start a playbook's attempts again. The page's route
	/// takes nothing else, and the kernel holds it to that.
	fn in_person(&self, answerer: &Actor) -> bool {
		self.via == Via::Page && answerer.kind == ActorKind::User
	}
}

fn choices(destructive: bool, in_person: bool) -> Vec<Choice> {
	vec![
		Choice {
			id: APPROVE.to_owned(),
			label: "Approve".to_owned(),
			executes: true,
			destructive,
			in_person,
		},
		Choice {
			id: DENY.to_owned(),
			label: "Deny".to_owned(),
			executes: false,
			destructive: false,
			in_person: false,
		},
	]
}

/// The answers to a decision that only tells: none of them runs anything.
fn told(reset: bool) -> Vec<Choice> {
	let mut choices = Vec::with_capacity(2);

	if reset {
		choices.push(Choice {
			id: RESET_ATTEMPTS.to_owned(),
			label: "Let it try again".to_owned(),
			executes: false,
			destructive: false,
			in_person: false,
		});
	}

	choices.push(Choice {
		id: ACKNOWLEDGE.to_owned(),
		label: "Got it".to_owned(),
		executes: false,
		destructive: false,
		in_person: false,
	});
	choices
}

const COLUMNS: &str = "id, service, playbook, class, title, summary, preview_json, choices_json,
	default_choice, deadline_at, reminded_24h_at, reminded_72h_at, status, proposed_by_kind,
	proposed_by_id, answered_by_kind, answered_by_id, chosen, remember, answered_via,
	one_tap_allowed, action_id, incident_key, created_at, answered_at, proposal_json,
	proposed_by_principal, execution, replaced_by";

/// A decision as stored, with what the view leaves out.
pub(super) struct Stored {
	pub(super) view: DecisionView,
	pub(super) proposal: Proposal,
}

fn stored(row: &Row<'_>) -> rusqlite::Result<Stored> {
	let class: String = row.get(3)?;
	let preview: Option<String> = row.get(6)?;
	let choices: String = row.get(7)?;
	let status: String = row.get(12)?;
	let proposed_kind: String = row.get(13)?;
	let answered_kind: Option<String> = row.get(15)?;
	let remember: Option<String> = row.get(18)?;
	let proposal: String = row.get(25)?;
	let proposal: Proposal = serde_json::from_str(&proposal).map_err(|error| {
		rusqlite::Error::FromSqlConversionFailure(25, rusqlite::types::Type::Text, Box::new(error))
	})?;

	Ok(Stored {
		view: DecisionView {
			id: row.get(0)?,
			service: row.get(1)?,
			playbook: row.get(2)?,
			class: Class::parse(&class).unwrap_or(Class::A3),
			title: row.get(4)?,
			summary: row.get(5)?,
			target: proposal.target.clone(),
			preview: preview.and_then(|text| serde_json::from_str(&text).ok()),
			choices: serde_json::from_str(&choices).unwrap_or_default(),
			default_choice: row.get(8)?,
			deadline_at: row.get(9)?,
			reminded_24h_at: row.get(10)?,
			reminded_72h_at: row.get(11)?,
			status: DecisionStatus::parse(&status).unwrap_or(DecisionStatus::Open),
			proposed_by: Actor {
				kind: ActorKind::parse(&proposed_kind).unwrap_or(ActorKind::Playbook),
				id: row.get(14)?,
				principal: row.get(26)?,
			},
			answered_by: answered_kind
				.map(|kind| -> rusqlite::Result<Answerer> {
					Ok(Answerer {
						kind,
						id: row.get(16)?,
					})
				})
				.transpose()?,
			chosen: row.get(17)?,
			remember: remember.as_deref().and_then(Policy::parse),
			answered_via: row.get(19)?,
			one_tap_allowed: row.get(20)?,
			action_id: row.get(21)?,
			incident_key: row.get(22)?,
			created_at: row.get(23)?,
			answered_at: row.get(24)?,
			running: row.get::<_, Option<String>>(27)?.as_deref() == Some("pending"),
			replaced_by: row.get(28)?,
		},
		proposal,
	})
}

fn load(connection: &Connection, id: &str) -> Result<Option<(Stored, Option<String>)>, DbError> {
	Ok(connection
		.query_row(
			&format!("SELECT {COLUMNS}, one_tap_token_hash FROM decisions WHERE id = ?1"),
			[id],
			|row| Ok((stored(row)?, row.get::<_, Option<String>>(29)?)),
		)
		.optional()?)
}

/// A decision about to be written.
struct NewDecision {
	id: String,
	service: String,
	class: Class,
	title: String,
	summary: String,
	preview: Option<Preview>,
	choices: Vec<Choice>,
	default_choice: &'static str,
	deadline_at: i64,
	proposed_by: Actor,
	one_tap_hash: Option<String>,
	proposal: Proposal,
	incident_key: Option<String>,
	created_at: i64,
}

fn to_json(value: &impl serde::Serialize) -> Result<String, DbError> {
	serde_json::to_string(value)
		.map_err(|error| DbError::Task(format!("cannot write JSON: {error}")))
}

fn insert(connection: &Connection, row: &NewDecision) -> Result<(), DbError> {
	connection.execute(
		"INSERT INTO decisions (
			id, service, incident_key, playbook, class, title, summary, preview_json,
			choices_json, default_choice, deadline_at, status, proposed_by_kind, proposed_by_id,
			one_tap_allowed, one_tap_token_hash, proposal_json, created_at, proposed_by_principal
		) VALUES (
			?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'open', ?12, ?13, ?14, ?15, ?16, ?17, ?18
		)",
		params![
			row.id,
			row.service,
			row.incident_key,
			row.proposal.playbook,
			row.class.as_str(),
			row.title,
			row.summary,
			row.preview.as_ref().map(to_json).transpose()?,
			to_json(&row.choices)?,
			row.default_choice,
			row.deadline_at,
			row.proposed_by.kind.as_str(),
			row.proposed_by.id,
			row.one_tap_hash.is_some(),
			row.one_tap_hash,
			to_json(&row.proposal)?,
			row.created_at,
			row.proposed_by.principal,
		],
	)?;

	Ok(())
}

/// Puts a notification about `decision` in the outbox, once per kind and due time.
fn notify(
	connection: &Connection,
	decision: &str,
	kind: &str,
	due_at: i64,
	links: &[OneTapLink],
	now: i64,
) -> Result<bool, DbError> {
	Ok(connection.execute(
		"INSERT OR IGNORE INTO decision_notifications
			(id, decision_id, kind, due_at, links_json, created_at)
		VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
		params![
			uuid::Uuid::new_v4().to_string(),
			decision,
			kind,
			due_at,
			to_json(&links)?,
			now
		],
	)? == 1)
}

/// The reminders of every open decision that came due by `now` and fall before its deadline, each
/// with the links of the notification that announced it. A reminder due at the deadline or past
/// it is not sent, nor one of a decision whose deadline passed by `now`, however late the sweep:
/// the default applies then, and says so itself.
fn remind(connection: &Connection, kind: &str, due: &str, now: i64) -> Result<usize, DbError> {
	Ok(connection.execute(
		&format!(
			"INSERT OR IGNORE INTO decision_notifications
				(id, decision_id, kind, due_at, links_json, created_at)
			SELECT lower(hex(randomblob(16))), d.id, ?1, {due},
				coalesce((SELECT n.links_json FROM decision_notifications n
					WHERE n.decision_id = d.id AND n.kind = 'created'), '[]'),
				?2
			FROM decisions d
			WHERE d.status = 'open' AND {due} <= ?2 AND {due} < d.deadline_at AND d.deadline_at > ?2"
		),
		params![kind, now],
	)?)
}

/// Records an answer, the rule it asks for, what it resets, and, for an answer that runs the
/// action, the intent to run it: all in one transaction, and only while the decision is open, its
/// deadline ahead and, for a one-tap answer, the link the one it kept. The caller reads `now`
/// inside the transaction, once the writer is its own, so a wait for the writer can't carry an
/// answer past the deadline. False when any of that no longer holds.
#[expect(
	clippy::too_many_arguments,
	reason = "the answer and everything it is checked against, in one transaction"
)]
fn record_answer(
	connection: &Connection,
	decision: &DecisionView,
	scope: Option<&Target>,
	answer: &Answer,
	executes: bool,
	nonce_hash: Option<&str>,
	by: &Actor,
	now: i64,
) -> Result<bool, DbError> {
	let changed = connection.execute(
		"UPDATE decisions SET status = 'answered', chosen = ?2, answered_by_kind = ?3,
			answered_by_id = ?4, remember = ?5, answered_via = ?6, answered_at = ?7,
			one_tap_token_hash = NULL, execution = ?8
		WHERE id = ?1 AND status = 'open' AND deadline_at > ?7
			AND (?9 IS NULL OR one_tap_token_hash = ?9)",
		params![
			decision.id,
			answer.choice,
			answerer_kind(by),
			by.id,
			answer.remember.map(Policy::as_str),
			answer.via.as_str(),
			now,
			executes.then_some("pending"),
			nonce_hash,
		],
	)?;

	if changed != 1 {
		return Ok(false);
	}

	if let (Some(policy), Some(scope)) = (answer.remember, scope) {
		store::add_rule(
			connection,
			&uuid::Uuid::new_v4().to_string(),
			&decision.service,
			&decision.playbook,
			scope,
			policy,
			&decision.id,
			&by.label(),
			now,
		)?;
	}

	if answer.choice == RESET_ATTEMPTS
		&& let Some(key) = decision
			.incident_key
			.as_deref()
			.and_then(|key| key.strip_prefix("attempt_cap:"))
	{
		store::reset_attempts(connection, key, &by.label(), now)?;
	}

	Ok(true)
}

/// Marks what an answer set out to run as run, with the ledger row it led to.
pub(super) fn mark_run(
	connection: &Connection,
	decision: &str,
	action: Option<&str>,
) -> Result<(), DbError> {
	connection.execute(
		"UPDATE decisions SET execution = 'done', action_id = coalesce(action_id, ?2)
		WHERE id = ?1 AND execution = 'pending'",
		params![decision, action],
	)?;

	Ok(())
}

/// What the kernel's sweep did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Settled {
	/// Reminders put in the outbox.
	pub reminded: usize,
	/// Decisions whose default applied.
	pub defaulted: usize,
}

/// A run that waits for the owner.
pub(super) struct Asked<'a> {
	pub(super) service: &'a str,
	pub(super) proposal: &'a Proposal,
	pub(super) class: Class,
	pub(super) destructive: bool,
	/// Whether its playbook's approvals are given in person.
	pub(super) in_person: bool,
	/// What its handler read it would replace.
	pub(super) preview: Option<Preview>,
	pub(super) actor: &'a Actor,
	/// Why it waits where its class would not.
	pub(super) escalated: Option<&'a str>,
	/// The decision whose approval no longer holds.
	pub(super) replaces_decision: Option<&'a str>,
}

/// What the owner is told, with nothing to run.
pub(super) struct Escalation {
	pub(super) service: String,
	pub(super) playbook: String,
	pub(super) target: Target,
	pub(super) title: String,
	pub(super) summary: String,
	/// One open decision per incident: telling again finds the one there is.
	pub(super) incident_key: String,
	pub(super) proposed_by: Actor,
	/// The attempt key an answer may start counting again.
	pub(super) reset: Option<String>,
}

impl Kernel {
	/// Writes a decision for an action that waits for the owner, and puts its notification in the
	/// outbox, with one-tap links when it destroys nothing. The proposer gets the decision's id,
	/// never a link: a link answers, and the proposer may not.
	pub(super) async fn prepare_decision(&self, asked: Asked<'_>) -> Result<Outcome, ActionError> {
		let now = self.now();
		let limits = *self.limits();
		let proposal = asked.proposal;
		let draft = proposal.decision.clone().unwrap_or_default();
		let deadline = draft
			.deadline_seconds
			.map(|seconds| i64::try_from(seconds.saturating_mul(1000)).unwrap_or(i64::MAX))
			.map_or(limits.decision_deadline_ms, |ms| {
				ms.clamp(limits.min_deadline_ms, MAX_DEADLINE_MS)
			});
		let one_tap =
			matches!(asked.class, Class::A1 | Class::A2) && !asked.destructive && !asked.in_person;
		let mut nonce = [0_u8; 16];

		if one_tap {
			getrandom::fill(&mut nonce)
				.map_err(|error| ActionError::Invalid(format!("no random bytes: {error}")))?;
		}

		let id = uuid::Uuid::new_v4().to_string();
		let choices = choices(asked.destructive, asked.in_person);
		let summary = draft
			.summary
			.clone()
			.unwrap_or_else(|| match asked.escalated {
				Some(why) => format!("This waits for you: {why}."),
				None if asked.class.needs_owner() => {
					"This needs your answer before it runs.".to_owned()
				}
				None => "This was prepared for your answer.".to_owned(),
			});
		let title = draft
			.title
			.clone()
			.unwrap_or_else(|| proposal.description.clone());

		let row = NewDecision {
			id: id.clone(),
			service: asked.service.to_owned(),
			class: asked.class,
			title,
			summary,
			preview: asked.preview,
			choices: choices.clone(),
			default_choice: DENY,
			deadline_at: now + deadline,
			proposed_by: asked.actor.clone(),
			one_tap_hash: one_tap.then(|| one_tap::nonce_hash(&nonce)),
			proposal: proposal.clone(),
			incident_key: draft.incident_key.clone(),
			created_at: now,
		};
		let replaced = asked.replaces_decision.map(str::to_owned);

		self.inner
			.db
			.write(move |tx| {
				insert(tx, &row)?;

				let key = store::settings(tx)?.key;
				let links: Vec<OneTapLink> = if row.one_tap_hash.is_some() {
					choices
						.iter()
						.filter(|choice| !choice.destructive && !choice.in_person)
						.map(|choice| OneTapLink {
							choice: choice.id.clone(),
							path: format!(
								"{ONE_TAP_PAGE}?token={}",
								one_tap::token(&key, &row.id, &choice.id, &nonce)
							),
						})
						.collect()
				} else {
					Vec::new()
				};

				notify(tx, &row.id, "created", now, &links, now)?;

				// The answer that no longer holds ran nothing: this decision asks again
				if let Some(replaced) = &replaced {
					mark_run(tx, replaced, None)?;
					tx.execute(
						"UPDATE decisions SET replaced_by = ?2 WHERE id = ?1",
						params![replaced, row.id],
					)?;
				}

				Ok::<_, DbError>(())
			})
			.await?;

		log::info(format_args!(
			"[actions] decision {id} prepared for the {}/{} playbook ({})",
			asked.service, proposal.playbook, asked.class
		));
		self.publish(&[DECISIONS_TOPIC]);
		self.refresh_waiting_gauge().await?;

		let mut outcome = Outcome::new(OutcomeKind::NeedsDecision)
			.message("This waits for the owner's answer in the decision inbox.");
		outcome.decision_id = Some(id);

		Ok(outcome)
	}

	/// Tells the owner something nothing may fix by itself: a decision whose answers run nothing,
	/// one open per incident. Gives the decision's id.
	pub(super) async fn escalate(&self, escalation: Escalation) -> Result<String, ActionError> {
		let now = self.now();
		let deadline = self.limits().decision_deadline_ms;
		let row = NewDecision {
			id: uuid::Uuid::new_v4().to_string(),
			service: escalation.service,
			class: Class::Esc,
			title: escalation.title,
			summary: escalation.summary,
			preview: None,
			choices: told(escalation.reset.is_some()),
			default_choice: ACKNOWLEDGE,
			deadline_at: now + deadline,
			proposed_by: escalation.proposed_by,
			one_tap_hash: None,
			proposal: Proposal::new(escalation.playbook, escalation.target, "Tell the owner"),
			incident_key: Some(escalation.incident_key),
			created_at: now,
		};

		let (id, new) = self
			.inner
			.db
			.write(move |tx| {
				let open: Option<String> = tx
					.query_row(
						"SELECT id FROM decisions
						WHERE status = 'open' AND service = ?1 AND incident_key = ?2",
						params![row.service, row.incident_key],
						|found| found.get(0),
					)
					.optional()?;

				if let Some(open) = open {
					return Ok::<_, DbError>((open, false));
				}

				insert(tx, &row)?;
				notify(tx, &row.id, "created", now, &[], now)?;
				Ok((row.id, true))
			})
			.await?;

		if new {
			log::warn(format_args!(
				"[actions] the owner is told: decision {id} needs them"
			));
			self.publish(&[DECISIONS_TOPIC]);
			self.refresh_waiting_gauge().await?;
		}

		Ok(id)
	}

	/// The inbox: the open decisions, nearest deadline first, then the rest, newest first.
	///
	/// # Errors
	///
	/// When the database can't be read.
	pub async fn decisions(&self) -> Result<DecisionsAnswer, ActionError> {
		Ok(self
			.inner
			.db
			.read(|connection| {
				let mut open = connection.prepare(&format!(
					"SELECT {COLUMNS} FROM decisions WHERE status = 'open'
					ORDER BY deadline_at, created_at"
				))?;
				let open = open
					.query_map([], stored)?
					.map(|row| row.map(|stored| stored.view))
					.collect::<Result<Vec<_>, _>>()?;
				let mut history = connection.prepare(&format!(
					"SELECT {COLUMNS} FROM decisions WHERE status <> 'open'
					ORDER BY coalesce(answered_at, created_at) DESC LIMIT 100"
				))?;
				let history = history
					.query_map([], stored)?
					.map(|row| row.map(|stored| stored.view))
					.collect::<Result<Vec<_>, _>>()?;

				Ok::<_, DbError>(DecisionsAnswer { open, history })
			})
			.await?)
	}

	/// One decision.
	///
	/// # Errors
	///
	/// [`ActionError::NotFound`], or when the database can't be read.
	pub async fn decision(&self, id: &str) -> Result<DecisionView, ActionError> {
		let id = id.to_owned();

		self.inner
			.db
			.read(move |connection| load(connection, &id))
			.await?
			.map(|(stored, _)| stored.view)
			.ok_or(ActionError::NotFound)
	}

	/// The notification outbox, newest first: what a notification channel sends, with the one-tap
	/// links. Only an admin, signed in, reads it.
	///
	/// # Errors
	///
	/// When the database can't be read.
	pub async fn notifications(&self) -> Result<NotificationsAnswer, ActionError> {
		Ok(self
			.inner
			.db
			.read(|connection| {
				let mut statement = connection.prepare(
					"SELECT id, decision_id, kind, due_at, links_json, created_at, sent_at
					FROM decision_notifications ORDER BY created_at DESC, due_at DESC LIMIT 200",
				)?;
				let notifications = statement
					.query_map([], |row| {
						let links: String = row.get(4)?;

						Ok(NotificationView {
							id: row.get(0)?,
							decision_id: row.get(1)?,
							kind: row.get(2)?,
							due_at: row.get(3)?,
							links: serde_json::from_str(&links).unwrap_or_default(),
							created_at: row.get(5)?,
							sent_at: row.get(6)?,
						})
					})?
					.collect::<Result<Vec<_>, _>>()?;

				Ok::<_, DbError>(NotificationsAnswer { notifications })
			})
			.await?)
	}

	/// The notifications of the outbox due by now and not sent yet, oldest first, at most
	/// `limit` of them and never more than [`UNSENT_MAX`]: what a notification channel sends. One
	/// waiting in the digest, or waiting out its wait after a refused try, is not among them.
	///
	/// # Errors
	///
	/// When the database can't be read.
	pub async fn unsent_notifications(&self, limit: usize) -> Result<Vec<Unsent>, ActionError> {
		let page = self
			.outbox(
				"sent_at IS NULL AND queued_at IS NULL AND due_at <= ?1
				AND (next_attempt_at IS NULL OR next_attempt_at <= ?1) AND id > ?3
				ORDER BY due_at, created_at",
				limit,
				String::new(),
			)
			.await?;

		Ok(page.notifications)
	}

	/// One page of the notifications that wait in the digest and were not sent with one yet, by
	/// id, after the id `after` (the empty string for the first page), at most [`UNSENT_MAX`]:
	/// what a channel that starts afresh puts in its digest again. Its `next` is where the next
	/// page starts, `None` past the last.
	///
	/// # Errors
	///
	/// When the database can't be read.
	pub async fn queued_notifications(&self, after: &str) -> Result<QueuedPage, ActionError> {
		self.outbox(
			"sent_at IS NULL AND queued_at IS NOT NULL AND due_at <= ?1 AND id > ?3 ORDER BY id",
			UNSENT_MAX,
			after.to_owned(),
		)
		.await
	}

	/// The notifications `filter` keeps, in its order, with their decisions as they stand now.
	/// `filter` reads now as `?1` and the id to start after as `?3`.
	async fn outbox(
		&self,
		filter: &'static str,
		limit: usize,
		after: String,
	) -> Result<QueuedPage, ActionError> {
		let now = self.now();
		let size = limit.min(UNSENT_MAX);
		let limit = i64::try_from(size).unwrap_or(0);

		Ok(self
			.inner
			.db
			.read(move |connection| {
				let mut statement = connection.prepare(&format!(
					"SELECT id, decision_id, kind, due_at, links_json, queued_at
					FROM decision_notifications WHERE {filter} LIMIT ?2"
				))?;
				let rows = statement
					.query_map(params![now, limit, after], |row| {
						let links: String = row.get(4)?;

						Ok((
							row.get::<_, String>(0)?,
							row.get::<_, String>(1)?,
							row.get::<_, String>(2)?,
							row.get::<_, i64>(3)?,
							serde_json::from_str::<Vec<OneTapLink>>(&links).unwrap_or_default(),
							row.get::<_, Option<i64>>(5)?,
						))
					})?
					.collect::<Result<Vec<_>, _>>()?;
				// A full page may have more after it: the next starts after its last row, read
				// or not
				let next = rows
					.last()
					.filter(|_| size > 0 && rows.len() == size)
					.map(|row| row.0.clone());
				let mut unsent = Vec::with_capacity(rows.len());

				for (id, decision, kind, due_at, links, queued_at) in rows {
					if let Some((stored, _)) = load(connection, &decision)? {
						unsent.push(Unsent {
							id,
							kind,
							due_at,
							queued_at,
							links,
							decision: stored.view,
						});
					}
				}

				Ok::<_, DbError>(QueuedPage {
					notifications: unsent,
					next,
				})
			})
			.await?)
	}

	/// Marks every notification of `ids` as sent, all of them or none: the members of a digest
	/// that went out. How many were not marked before.
	///
	/// # Errors
	///
	/// When the database can't be written.
	pub async fn mark_notifications_sent(&self, ids: Vec<String>) -> Result<usize, ActionError> {
		let clock = std::sync::Arc::clone(&self.inner.clock);

		Ok(self
			.inner
			.db
			.write(move |tx| {
				let at = clock();
				let mut statement = tx.prepare(
					"UPDATE decision_notifications SET sent_at = ?2 WHERE id = ?1 AND sent_at IS NULL",
				)?;
				let mut marked = 0;

				for id in &ids {
					marked += statement.execute(params![id, at])?;
				}

				Ok::<_, DbError>(marked)
			})
			.await?)
	}

	/// Marks notification `id` of the outbox as sent. `false` when there is no such notification
	/// or it was marked before.
	///
	/// # Errors
	///
	/// When the database can't be written.
	pub async fn mark_notification_sent(&self, id: &str) -> Result<bool, ActionError> {
		self.mark(
			"UPDATE decision_notifications SET sent_at = ?2 WHERE id = ?1 AND sent_at IS NULL",
			id,
		)
		.await
	}

	/// Marks notification `id` as a line of the next digest: it is not sent on its own, and stays
	/// unsent until [`Kernel::mark_notification_sent`] says the digest went out. `false` when
	/// there is no such notification or it was sent or queued before.
	///
	/// # Errors
	///
	/// When the database can't be written.
	pub async fn mark_notification_queued(&self, id: &str) -> Result<bool, ActionError> {
		self.mark(
			"UPDATE decision_notifications SET queued_at = ?2
			WHERE id = ?1 AND sent_at IS NULL AND queued_at IS NULL",
			id,
		)
		.await
	}

	/// Counts a refused try of notification `id`, which is not handed over again until its wait
	/// is over: a minute after the first, twice as long after each one after, an hour at most.
	/// `false` when there is no such notification or it was sent.
	///
	/// # Errors
	///
	/// When the database can't be written.
	pub async fn defer_notification(&self, id: &str) -> Result<bool, ActionError> {
		let id = id.to_owned();
		let clock = std::sync::Arc::clone(&self.inner.clock);

		Ok(self
			.inner
			.db
			.write(move |tx| {
				// The shift stops at a wait past the longest, which the cap then takes
				Ok::<_, DbError>(
					tx.execute(
						"UPDATE decision_notifications SET attempts = attempts + 1,
							next_attempt_at = ?2 + min(?3 << min(attempts, 6), ?4)
						WHERE id = ?1 AND sent_at IS NULL",
						params![id, clock(), RETRY_FIRST_MS, RETRY_MAX_MS],
					)? == 1,
				)
			})
			.await?)
	}

	/// The last digest the outbox's notifier sent, as [`Kernel::keep_last_digest`] kept it.
	/// `None` before the first, or for a value no octarr wrote.
	///
	/// # Errors
	///
	/// When the database can't be read.
	pub async fn last_digest(&self) -> Result<Option<LastDigest>, ActionError> {
		let kept: Option<String> = self
			.inner
			.db
			.read(|connection| {
				Ok::<_, DbError>(
					connection
						.query_row(
							"SELECT value FROM settings WHERE key = ?1",
							[LAST_DIGEST_KEY],
							|row| row.get(0),
						)
						.optional()?,
				)
			})
			.await?;

		Ok(kept.as_deref().and_then(read_last_digest))
	}

	/// Keeps `last` as the last digest sent, so a notifier that starts afresh takes up after
	/// it. Neither its slot nor its number ever goes back: a digest behind the one kept in
	/// either is not kept.
	///
	/// # Errors
	///
	/// When the database can't be written.
	pub async fn keep_last_digest(&self, last: LastDigest) -> Result<(), ActionError> {
		self.mark_digest_sent(last, Vec::new()).await.map(drop)
	}

	/// Records that the digest `last` went out holding the notifications `ids`: keeps it as the
	/// last digest sent, as [`Kernel::keep_last_digest`] does, and marks every one of `ids`
	/// sent, in one transaction. Both are written or neither is, so a restart never finds the
	/// digest kept with its lines unmarked, which would send them again under the next one. A
	/// digest behind the one kept, in its slot or its number, writes neither. How many of `ids`
	/// were not marked before.
	///
	/// # Errors
	///
	/// When the database can't be written.
	pub async fn mark_digest_sent(
		&self,
		last: LastDigest,
		ids: Vec<String>,
	) -> Result<usize, ActionError> {
		let clock = std::sync::Arc::clone(&self.inner.clock);

		Ok(self
			.inner
			.db
			.write(move |tx| {
				let at = clock();
				let kept: Option<String> = tx
					.query_row(
						"SELECT value FROM settings WHERE key = ?1",
						[LAST_DIGEST_KEY],
						|row| row.get(0),
					)
					.optional()?;
				let behind = kept
					.as_deref()
					.and_then(read_last_digest)
					.is_some_and(|kept| last.slot < kept.slot || last.number < kept.number);

				// A digest behind the one kept is an old answer: it records nothing, neither
				// itself nor its lines
				if behind {
					return Ok(0);
				}

				tx.execute(
					"INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3)
					 ON CONFLICT (key) DO UPDATE SET value = excluded.value,
						updated_at = excluded.updated_at",
					params![
						LAST_DIGEST_KEY,
						format!("{} {}", last.slot, last.number),
						at
					],
				)?;

				let mut statement = tx.prepare(
					"UPDATE decision_notifications SET sent_at = ?2 WHERE id = ?1 AND sent_at IS NULL",
				)?;
				let mut marked = 0;

				for id in &ids {
					marked += statement.execute(params![id, at])?;
				}

				Ok::<_, DbError>(marked)
			})
			.await?)
	}

	async fn mark(&self, statement: &'static str, id: &str) -> Result<bool, ActionError> {
		let id = id.to_owned();
		let clock = std::sync::Arc::clone(&self.inner.clock);

		Ok(self
			.inner
			.db
			.write(move |tx| Ok::<_, DbError>(tx.execute(statement, params![id, clock()])? == 1))
			.await?)
	}

	/// Answers decision `id` as `answerer`. An answer that approves runs the prepared action
	/// through every guard but the one that asked; the proposer is recorded as who proposed it,
	/// and the answerer as who approved it.
	///
	/// # Errors
	///
	/// - [`ActionError::NotFound`];
	/// - [`ActionError::Conflict`] for a decision that is not open any more or past its deadline,
	///   or a destructive choice that was not confirmed;
	/// - [`ActionError::Forbidden`] when the answerer acts for whoever prepared the decision, for
	///   a one-tap answer the decision does not allow, or for a rule only a person may make or no
	///   one may;
	/// - [`ActionError::Invalid`] for a choice the decision does not offer.
	pub async fn answer(
		&self,
		id: &str,
		answer: Answer,
		answerer: Actor,
	) -> Result<AnswerOutcome, ActionError> {
		self.answer_with(id, answer, answerer, None).await
	}

	/// Answers decision `id` as `answerer` on behalf of `service`, which prepared it, from a page
	/// of the service's that checked what the owner approves first.
	///
	/// # Errors
	///
	/// As [`answer`](Self::answer), and [`ActionError::NotFound`] for a decision of another
	/// service.
	pub async fn answer_for(
		&self,
		service: &str,
		id: &str,
		answer: Answer,
		answerer: Actor,
	) -> Result<AnswerOutcome, ActionError> {
		if self.decision(id).await?.service != service {
			return Err(ActionError::NotFound);
		}

		self.answer_with(id, answer, answerer, None).await
	}

	async fn answer_with(
		&self,
		id: &str,
		answer: Answer,
		answerer: Actor,
		nonce_hash: Option<String>,
	) -> Result<AnswerOutcome, ActionError> {
		let lookup = id.to_owned();
		let (mut stored, _) = self
			.inner
			.db
			.read(move |connection| load(connection, &lookup))
			.await?
			.ok_or(ActionError::NotFound)?;
		self.held_to_its_playbook(&mut stored);
		let decision = &stored.view;

		let choice = may_answer(decision, &answer, &answerer)?;

		let scope = match answer.remember {
			Some(policy) => Some(self.rule_for(&stored, policy, &answerer)?),
			None => None,
		};

		let clock = std::sync::Arc::clone(&self.inner.clock);
		let (view, given, by) = (decision.clone(), answer.clone(), answerer.clone());
		let executes = choice.executes;
		let took = self
			.inner
			.db
			.write(move |tx| {
				let now = clock();

				record_answer(
					tx,
					&view,
					scope.as_ref(),
					&given,
					executes,
					nonce_hash.as_deref(),
					&by,
					now,
				)
			})
			.await?;

		if !took {
			// Past the deadline the default applies; a sweep records it
			self.settle().await?;
			return Err(answered_already());
		}

		log::info(format_args!(
			"[actions] decision {id} answered {} by {} via {}",
			choice.id,
			answerer.label(),
			answer.via.as_str()
		));

		let outcome = if choice.executes {
			Some(self.run_approved(&stored, &answerer).await?)
		} else {
			None
		};

		self.publish(&[DECISIONS_TOPIC, ACTIONS_TOPIC]);
		self.refresh_waiting_gauge().await?;

		Ok(AnswerOutcome {
			decision: self.decision(id).await?,
			outcome,
		})
	}

	/// What a standing rule asked for with an answer covers, once it is one the answerer may
	/// make: a person's, about what the playbook's handler names, and never an Always that would
	/// stand in for a confirmation or for the owner's answer to A3.
	fn rule_for(
		&self,
		stored: &Stored,
		policy: Policy,
		answerer: &Actor,
	) -> Result<Target, ActionError> {
		let decision = &stored.view;

		if answerer.kind != ActorKind::User {
			return Err(ActionError::Forbidden(
				"owner_only",
				"Only a person, signed in, makes a standing rule.".to_owned(),
			));
		}

		let confirms = decision
			.choices
			.iter()
			.any(|choice| choice.destructive || choice.in_person);

		if decision.class == Class::Esc
			|| (policy == Policy::Always && (decision.class > Class::A2 || confirms))
		{
			return Err(ActionError::Forbidden(
				"rule_refused",
				"No standing rule answers this: it needs the owner, or a confirmation, each time."
					.to_owned(),
			));
		}

		self.rule_scope(&decision.service, &stored.proposal)
	}

	/// Runs what an approved decision prepared, as its proposer and approved by `answerer`. Every
	/// row the run writes (dispatched, blocked, a shadow, done already) settles the answer in its
	/// own transaction, and a new decision asked in its place settles it too; a run that wrote
	/// nothing at all is settled here, so it is not tried again either.
	async fn run_approved(
		&self,
		stored: &Stored,
		answerer: &Actor,
	) -> Result<Outcome, ActionError> {
		// What the owner approved, as the decision kept it: a restart reads the same
		let approval = Approval {
			decision_id: Some(stored.view.id.clone()),
			by: answerer.clone(),
			preview: stored.view.preview.clone(),
			destructive: stored
				.view
				.choices
				.iter()
				.any(|choice| choice.id == APPROVE && choice.destructive),
		};
		let outcome = self
			.run(
				&stored.view.service,
				stored.proposal.clone(),
				stored.view.proposed_by.clone(),
				Authority::FULL,
				Some(approval),
				None,
			)
			.await;

		if outcome.is_err() {
			let id = stored.view.id.clone();

			self.inner
				.db
				.write(move |tx| mark_run(tx, &id, None))
				.await?;
		}

		outcome
	}

	/// Runs every answer recorded to run an action whose run never reached the ledger: a restart
	/// came between. An answer whose action is in the ledger is only marked as run.
	pub(super) async fn resume_answers(&self) -> Result<usize, ActionError> {
		let pending = self
			.inner
			.db
			.write(|tx| {
				// Those whose run did write its row, whatever became of it: the row settles the answer
				// in its own transaction, so this only finds what that missed
				tx.execute(
					"UPDATE decisions SET execution = 'done', action_id = coalesce(action_id,
						(SELECT l.id FROM action_ledger l
						WHERE l.decision_id = decisions.id ORDER BY l.created_at LIMIT 1))
					WHERE execution = 'pending' AND EXISTS (SELECT 1 FROM action_ledger l
						WHERE l.decision_id = decisions.id)",
					[],
				)?;

				let mut statement = tx.prepare(&format!(
					"SELECT {COLUMNS}, answered_by_kind, answered_by_id FROM decisions
					WHERE execution = 'pending' ORDER BY answered_at"
				))?;
				let rows = statement
					.query_map([], |row| {
						Ok((
							stored(row)?,
							row.get::<_, Option<String>>(29)?,
							row.get::<_, Option<String>>(30)?,
						))
					})?
					.collect::<Result<Vec<_>, _>>()?;

				Ok::<_, DbError>(rows)
			})
			.await?;
		let mut resumed = 0;

		for (stored, kind, id) in pending {
			let answerer = match (kind.as_deref(), id) {
				(Some("user"), Some(id)) => Actor::user(id),
				(Some("token"), Some(id)) => Actor {
					kind: ActorKind::Token,
					id: Some(id),
					principal: None,
				},
				_ => continue,
			};

			log::info(format_args!(
				"[actions] running decision {}'s approved action, which a restart interrupted",
				stored.view.id
			));
			self.run_approved(&stored, &answerer).await?;
			resumed += 1;
		}

		Ok(resumed)
	}

	/// What a one-tap `token` would answer, without answering.
	///
	/// # Errors
	///
	/// [`ActionError::Forbidden`] for a token that does not check out, is used, or is for an
	/// answer that destroys something.
	pub async fn one_tap(&self, token: &str) -> Result<OneTapAnswer, ActionError> {
		self.opened(token).await.map(|(answer, _)| answer)
	}

	async fn opened(&self, token: &str) -> Result<(OneTapAnswer, String), ActionError> {
		let token = token.to_owned();
		let now = self.now();
		let found = self
			.inner
			.db
			.read(move |connection| {
				let key = store::settings(connection)?.key;
				let Some(opened) = one_tap::open(&key, &token) else {
					return Ok::<_, DbError>(None);
				};

				Ok(load(connection, &opened.decision)?.map(|found| (opened, found)))
			})
			.await?;
		let refused = || {
			ActionError::Forbidden(
				"one_tap_refused",
				"This link doesn't answer anything any more. Open the decisions page.".to_owned(),
			)
		};
		let Some((opened, (mut stored, hash))) = found else {
			return Err(refused());
		};
		self.held_to_its_playbook(&mut stored);

		let fresh = hash
			.as_deref()
			.is_some_and(|hash| one_tap::same(hash, &opened.nonce_hash));
		let choice = stored
			.view
			.choices
			.iter()
			.find(|choice| choice.id == opened.choice)
			.cloned();

		match choice {
			Some(choice)
				if fresh
					&& stored.view.status == DecisionStatus::Open
					&& stored.view.deadline_at > now
					&& stored.view.one_tap_allowed
					&& !choice.destructive
					&& !choice.in_person =>
			{
				Ok((
					OneTapAnswer {
						decision: stored.view,
						choice,
					},
					opened.nonce_hash,
				))
			}
			_ => Err(refused()),
		}
	}

	/// Marks the answers of `stored` that run its action as given in person when its playbook,
	/// as registered now, says so: a decision kept from before the playbook said it is held to
	/// what it says now, not to what its row recorded.
	fn held_to_its_playbook(&self, stored: &mut Stored) {
		let in_person = self
			.playbook(&stored.view.service, &stored.proposal.playbook)
			.is_ok_and(|playbook| playbook.in_person);

		if in_person {
			for choice in &mut stored.view.choices {
				choice.in_person |= choice.executes;
			}
		}
	}

	/// Answers with a one-tap `token`, as `answerer`, who is signed in. The answer is recorded
	/// only while the decision still keeps the link's nonce.
	///
	/// # Errors
	///
	/// As [`one_tap`](Self::one_tap) and [`answer`](Self::answer).
	pub async fn answer_one_tap(
		&self,
		token: &str,
		answerer: Actor,
	) -> Result<AnswerOutcome, ActionError> {
		let (opened, nonce_hash) = self.opened(token).await?;

		self.answer_with(
			&opened.decision.id,
			Answer {
				choice: opened.choice.id,
				remember: None,
				confirmed: false,
				via: Via::OneTap,
			},
			answerer,
			Some(nonce_hash),
		)
		.await
	}

	/// Puts the reminders of open decisions that came due in the outbox (after a day, after three
	/// days, then weekly, each only while the deadline is ahead), and applies the default of every
	/// decision at or past its deadline. A decision whose default applied stays in the history.
	///
	/// # Errors
	///
	/// When the database can't be written.
	pub async fn settle(&self) -> Result<Settled, ActionError> {
		let clock = std::sync::Arc::clone(&self.inner.clock);
		let settled = self
			.inner
			.db
			.write(move |tx| {
				// Read once the writer is the sweep's own: a sweep that waited for it past a
				// deadline applies the default, and sends no reminder that came due before it
				let now = clock();
				let day = format!("d.created_at + {DAY_MS}");
				let three_days = format!("d.created_at + {}", 72 * HOUR_MS);
				// The last whole week since it was made, from the first week on
				let week = format!(
					"(CASE WHEN ?2 - d.created_at >= {WEEK_MS}
						THEN d.created_at + ((?2 - d.created_at) / {WEEK_MS}) * {WEEK_MS} END)"
				);
				let mut reminded = remind(tx, "reminder_24h", &day, now)?;
				reminded += remind(tx, "reminder_72h", &three_days, now)?;
				reminded += remind(tx, "reminder_weekly", &week, now)?;

				tx.execute(
					"UPDATE decisions SET reminded_24h_at = ?1
					WHERE status = 'open' AND reminded_24h_at IS NULL AND EXISTS (
						SELECT 1 FROM decision_notifications n
						WHERE n.decision_id = decisions.id AND n.kind = 'reminder_24h')",
					[now],
				)?;
				tx.execute(
					"UPDATE decisions SET reminded_72h_at = ?1
					WHERE status = 'open' AND reminded_72h_at IS NULL AND EXISTS (
						SELECT 1 FROM decision_notifications n
						WHERE n.decision_id = decisions.id AND n.kind = 'reminder_72h')",
					[now],
				)?;

				// The default is an answer that changes nothing, so applying it runs nothing
				let defaulted = {
					let mut statement = tx.prepare(
						"UPDATE decisions SET status = 'default_applied', chosen = default_choice,
							answered_by_kind = 'kernel', answered_by_id = NULL,
							answered_via = 'deadline', answered_at = ?1, one_tap_token_hash = NULL
						WHERE status = 'open' AND deadline_at <= ?1 RETURNING id, deadline_at",
					)?;
					statement
						.query_map([now], |row| Ok((row.get::<_, String>(0)?, row.get(1)?)))?
						.collect::<Result<Vec<(String, i64)>, _>>()?
				};

				for (decision, deadline) in &defaulted {
					notify(tx, decision, "defaulted", *deadline, &[], now)?;
				}

				Ok::<_, DbError>(Settled {
					reminded,
					defaulted: defaulted.len(),
				})
			})
			.await?;

		if settled.reminded > 0 || settled.defaulted > 0 {
			self.publish(&[DECISIONS_TOPIC]);
			self.refresh_waiting_gauge().await?;
		}

		if settled.defaulted > 0 {
			log::info(format_args!(
				"[actions] {} decision(s) passed their deadline: their default applied",
				settled.defaulted
			));
		}

		Ok(settled)
	}
}

/// Whether `answerer` may give `answer` to `decision`, and the choice it names: never whoever
/// prepared it, never a playbook, a one-tap answer only for what destroys nothing, and what
/// destroys something or lets a playbook try again only from an admin on the decisions page.
fn may_answer(
	decision: &DecisionView,
	answer: &Answer,
	answerer: &Actor,
) -> Result<Choice, ActionError> {
	if decision.status != DecisionStatus::Open {
		return Err(answered_already());
	}

	if answerer.kind == ActorKind::Playbook {
		return Err(ActionError::Forbidden(
			"not_an_owner",
			"Only a person or an approving token answers a decision.".to_owned(),
		));
	}

	// One agent holding two tokens, one to propose and one to approve, is still the proposer. A
	// person who asked on a page for what needs their confirmation gives it there, in person
	let own_confirmation =
		decision.proposed_by.kind == ActorKind::User && answer.in_person(answerer);

	if decision.proposed_by.same_as(answerer) && !own_confirmation {
		return Err(ActionError::Forbidden(
			"proposer_cannot_answer",
			"Whoever prepared a decision can't answer it, with this token or another of theirs."
				.to_owned(),
		));
	}

	let Some(choice) = decision
		.choices
		.iter()
		.find(|choice| choice.id == answer.choice)
		.cloned()
	else {
		return Err(ActionError::Invalid(format!(
			"\"{}\" is not one of this decision's answers.",
			answer.choice
		)));
	};

	if answer.via == Via::OneTap
		&& (!decision.one_tap_allowed || choice.destructive || choice.in_person)
	{
		return Err(ActionError::Forbidden(
			"one_tap_refused",
			"This answer destroys or replaces something: give it on the decisions page.".to_owned(),
		));
	}

	// What destroys something is a person's to confirm, on the page: never a token's, never
	// over the API, whatever it says it confirmed
	if choice.destructive && !answer.in_person(answerer) {
		return Err(ActionError::Forbidden(
			"page_only",
			"This answer destroys or replaces something: an admin gives it on the decisions page."
				.to_owned(),
		));
	}

	// An approval its playbook wants given in person is a person's too, on the page, though it
	// destroys nothing and needs no confirmation
	if choice.in_person && !answer.in_person(answerer) {
		return Err(ActionError::Forbidden(
			"page_only",
			"This playbook's actions are approved in person: an admin gives this answer on the decisions page."
				.to_owned(),
		));
	}

	if choice.destructive && !answer.confirmed {
		return Err(ActionError::Conflict(
			"confirmation_required",
			"This answer destroys or replaces something: confirm it first.".to_owned(),
		));
	}

	if choice.id == RESET_ATTEMPTS && !answer.in_person(answerer) {
		return Err(ActionError::Forbidden(
			"page_only",
			"Only an admin, on the decisions page, lets a playbook try again.".to_owned(),
		));
	}

	Ok(choice)
}

fn answered_already() -> ActionError {
	ActionError::Conflict(
		"already_answered",
		"This decision was answered already, or its deadline passed.".to_owned(),
	)
}
