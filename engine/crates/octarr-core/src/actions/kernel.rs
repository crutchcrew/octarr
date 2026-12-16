//! [`Kernel`]: the one code path every write of every service, page and script goes through.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use serde_json::Value;

use super::guards::{self, Classified, DAY_MS, HOUR_MS, Limits};
use super::handler::{HandlerError, Planned, Playbook, PreCheck, Verified};
use super::model::{
	Actor, ActorKind, Class, Guard, Mode, PlaybookMode, Policy, Preview, Proposal, Status, Target,
};
use super::store::{self, Filter, NewRow};
use super::views::{
	ActionSettings, ActionView, BudgetView, OutageView, Outcome, OutcomeKind, PlaybookView,
};
use super::{WritePermit, metrics::KernelMetrics};
use crate::auth::{Clock, Principal, Role, Scope, Session};
use crate::db::{Database, DbError, unix_ms};
use crate::events::Events;
use crate::log;
use crate::metrics::{RegisterError, Registry};

/// The topic of the ledger and the switches.
pub const ACTIONS_TOPIC: &str = "core.actions";
/// The topic of the decision inbox.
pub const DECISIONS_TOPIC: &str = "core.decisions";

/// The service id the head's own playbooks are recorded under.
pub const CORE_SERVICE: &str = crate::jobs::CORE_OWNER;

/// Why the kernel turned a request down before recording anything.
#[derive(Debug)]
pub enum ActionError {
	Db(DbError),
	/// The request named a pattern, everything, or nothing: 422.
	NotConcrete(String),
	/// No such service or playbook is registered: 404.
	UnknownPlaybook(String),
	/// No such action or decision: 404.
	NotFound,
	/// The request is malformed: 400.
	Invalid(String),
	/// The state does not allow it (answered already, not undoable): 409. The code names why.
	Conflict(&'static str, String),
	/// Whoever asked may not do this: 403. The code names why.
	Forbidden(&'static str, String),
}

impl fmt::Display for ActionError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Db(error) => write!(f, "{error}"),
			Self::NotConcrete(why)
			| Self::UnknownPlaybook(why)
			| Self::Invalid(why)
			| Self::Conflict(_, why)
			| Self::Forbidden(_, why) => f.write_str(why),
			Self::NotFound => f.write_str("There's no such action or decision."),
		}
	}
}

impl std::error::Error for ActionError {}

impl From<DbError> for ActionError {
	fn from(error: DbError) -> Self {
		Self::Db(error)
	}
}

impl From<rusqlite::Error> for ActionError {
	fn from(error: rusqlite::Error) -> Self {
		Self::Db(error.into())
	}
}

/// How far a proposer may let an action run without the owner's answer: the class its scopes
/// cover. It is checked after every rule and mode is resolved, so no Always rule lets a token with
/// `act:a1` run an A2 action; the action waits for the owner instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Authority {
	up_to: Class,
}

impl Authority {
	/// A service's own playbooks, and an admin signed in: up to A2. A3 always waits for the owner.
	pub const FULL: Self = Self { up_to: Class::A2 };

	/// What `principal`'s scopes cover.
	#[must_use]
	pub fn of(principal: &Principal) -> Self {
		let up_to = if principal.allows(Scope::ActA2) {
			Class::A2
		} else if principal.allows(Scope::ActA1) {
			Class::A1
		} else {
			Class::A0
		};

		Self { up_to }
	}

	/// Whether an action of `class` may run on this authority alone.
	#[must_use]
	pub fn covers(self, class: Class) -> bool {
		class <= self.up_to
	}
}

/// The approval a run carries when a decision's answer or an undo started it.
#[derive(Debug, Clone)]
pub(super) struct Approval {
	pub(super) decision_id: Option<String>,
	pub(super) by: Actor,
	/// What the owner saw it would replace. A run whose live read differs asks again.
	pub(super) preview: Option<Preview>,
	/// Whether what the owner approved destroyed something, confirmed in person. An approval of
	/// something that destroyed nothing never lets through a run that now would: the owner is
	/// asked again, and confirms on the page.
	pub(super) destructive: bool,
}

/// How an undo was asked for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UndoRequest {
	/// By an admin signed in, on the Ledger page: never a token, whatever its scopes.
	pub in_person: bool,
	/// The admin confirmed it again, for an undo that destroys something.
	pub confirmed: bool,
}

/// The row an undo changes back, and what was recorded for that.
#[derive(Debug, Clone)]
pub(super) struct Undoing {
	of: String,
	payload: Value,
	class: Class,
	preview: Option<Preview>,
	destructive: bool,
}

/// What the guards made of a proposal.
enum Stage {
	/// A row that will not be sent was written: shadow, blocked or a report.
	Recorded(Outcome),
	/// It waits for the owner.
	Ask,
	/// Every guard let it through; nothing is written yet.
	Proceed,
	/// Every guard let it through, and its row is in the ledger as executing.
	Dispatched(store::Admitted),
	/// An undo found its action no longer as it left it.
	Conflict(&'static str, String),
}

/// The kernel. Cheap to clone: clones share everything.
#[derive(Clone)]
pub struct Kernel {
	pub(super) inner: Arc<Inner>,
}

pub(super) struct Inner {
	pub(super) db: Database,
	pub(super) events: Events,
	pub(super) clock: Clock,
	pub(super) limits: Limits,
	/// By `(service, playbook)`.
	playbooks: RwLock<BTreeMap<(String, String), Playbook>>,
	/// Every permit minted, for the tests and the metrics.
	permits: AtomicU64,
	pub(super) metrics: OnceLock<KernelMetrics>,
}

impl fmt::Debug for Kernel {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Kernel")
			.field("limits", &self.inner.limits)
			.field("permits", &self.permits_minted())
			.finish_non_exhaustive()
	}
}

fn new_id() -> String {
	uuid::Uuid::new_v4().to_string()
}

/// Whether `name` can name a playbook: a lower-case letter, then lower-case letters, digits and
/// dashes.
fn is_name(name: &str) -> bool {
	let mut bytes = name.bytes();

	name.len() <= 64
		&& bytes.next().is_some_and(|first| first.is_ascii_lowercase())
		&& bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn not_concrete(error: guards::NotConcrete) -> ActionError {
	ActionError::NotConcrete(error.0)
}

impl Kernel {
	/// A kernel over `db`, telling `events` what changed, with the default [`Limits`] and the wall
	/// clock.
	#[must_use]
	pub fn new(db: Database, events: Events) -> Self {
		Self::with(db, events, Limits::default(), Arc::new(unix_ms))
	}

	/// The same with its own limits and clock, for tests.
	#[must_use]
	pub fn with(db: Database, events: Events, limits: Limits, clock: Clock) -> Self {
		Self {
			inner: Arc::new(Inner {
				db,
				events,
				clock,
				limits,
				playbooks: RwLock::new(BTreeMap::new()),
				permits: AtomicU64::new(0),
				metrics: OnceLock::new(),
			}),
		}
	}

	/// Registers the kernel's series: `octarr_actions_total`, `octarr_action_permits_total`,
	/// `octarr_safe_mode` and `octarr_decisions_waiting`.
	///
	/// # Errors
	///
	/// When a series is registered already.
	pub fn register_metrics(&self, registry: &Registry) -> Result<(), RegisterError> {
		let metrics = KernelMetrics::register(registry)?;
		let _ = self.inner.metrics.set(metrics);
		Ok(())
	}

	pub(super) fn now(&self) -> i64 {
		(self.inner.clock)()
	}

	pub(super) fn limits(&self) -> &Limits {
		&self.inner.limits
	}

	/// How many permits the kernel minted since it started. Each one was for a row that every
	/// guard had let through and that was in the ledger before the call.
	#[must_use]
	pub fn permits_minted(&self) -> u64 {
		self.inner.permits.load(Ordering::Acquire)
	}

	pub(super) fn publish(&self, topics: &[&str]) {
		self.inner.events.publish(topics.iter().copied());
	}

	/// Registers `playbook` of `service`. Only the head calls this: a service registers through
	/// its [`ServiceActions`](super::ServiceActions), under its own id.
	///
	/// # Errors
	///
	/// [`ActionError::Invalid`] for a name that can't name a playbook, or one registered already.
	pub fn register(
		&self,
		service: &str,
		name: &str,
		playbook: Playbook,
	) -> Result<(), ActionError> {
		if !is_name(name) {
			return Err(ActionError::Invalid(format!(
				"\"{name}\" can't name a playbook: a lower-case letter, then letters, digits and dashes"
			)));
		}

		let mut playbooks = self
			.inner
			.playbooks
			.write()
			.unwrap_or_else(PoisonError::into_inner);
		let key = (service.to_owned(), name.to_owned());

		if playbooks.contains_key(&key) {
			return Err(ActionError::Invalid(format!(
				"the {service} service registered the playbook {name} twice"
			)));
		}

		playbooks.insert(key, playbook);
		Ok(())
	}

	pub(super) fn playbook(&self, service: &str, name: &str) -> Result<Playbook, ActionError> {
		self.inner
			.playbooks
			.read()
			.unwrap_or_else(PoisonError::into_inner)
			.get(&(service.to_owned(), name.to_owned()))
			.cloned()
			.ok_or_else(|| {
				ActionError::UnknownPlaybook(format!(
					"The {service} service has no playbook called \"{name}\"."
				))
			})
	}

	/// The mode `service`'s playbook `name` follows now: the narrowest of the global mode, the
	/// service's and its own, as the guards will judge its next proposal.
	///
	/// # Errors
	///
	/// [`ActionError::UnknownPlaybook`], or when the database can't be read.
	pub async fn effective_mode(
		&self,
		service: &str,
		name: &str,
	) -> Result<PlaybookMode, ActionError> {
		let starts_in = self.playbook(service, name)?.starts_in;
		let (service, name) = (service.to_owned(), name.to_owned());

		Ok(self
			.inner
			.db
			.read(move |connection| {
				let settings = store::settings(connection)?;
				let overrides = store::overrides(connection)?;

				Ok::<_, DbError>(store::mode_of(
					&overrides,
					settings.mode,
					&service,
					&name,
					starts_in,
				))
			})
			.await?)
	}

	/// The registered playbooks, by service and name.
	fn playbooks(&self) -> Vec<(String, String, Playbook)> {
		self.inner
			.playbooks
			.read()
			.unwrap_or_else(PoisonError::into_inner)
			.iter()
			.map(|((service, name), playbook)| (service.clone(), name.clone(), playbook.clone()))
			.collect()
	}

	/// The class `playbook` of `service` is registered as: the least an action of it runs as. A
	/// replacing playbook's action may run as more, once its handler read what it would replace.
	///
	/// # Errors
	///
	/// [`ActionError::UnknownPlaybook`].
	pub fn class_of(&self, service: &str, proposal: &Proposal) -> Result<Class, ActionError> {
		Ok(self.playbook(service, &proposal.playbook)?.class)
	}

	/// The class whose authority proposing `proposal` takes: its own, and A2 at least for a
	/// playbook that removes something.
	///
	/// # Errors
	///
	/// [`ActionError::UnknownPlaybook`] for a playbook nobody registered.
	pub fn authority_needed(
		&self,
		service: &str,
		proposal: &Proposal,
	) -> Result<Class, ActionError> {
		let playbook = self.playbook(service, &proposal.playbook)?;

		Ok(if playbook.removes {
			playbook.class.max(Class::A2)
		} else {
			playbook.class
		})
	}

	/// Whether `proposal`'s playbook takes something out of an app. Proposing one takes the
	/// authority of A2 even when it only asks the owner: a proposer below that may not put a
	/// removal in front of them at all.
	///
	/// # Errors
	///
	/// [`ActionError::UnknownPlaybook`].
	pub fn removes(&self, service: &str, proposal: &Proposal) -> Result<bool, ActionError> {
		Ok(self.playbook(service, &proposal.playbook)?.removes)
	}

	/// What a standing rule about `proposal` covers, as its playbook's handler names it.
	pub(super) fn rule_scope(
		&self,
		service: &str,
		proposal: &Proposal,
	) -> Result<Target, ActionError> {
		let playbook = self.playbook(service, &proposal.playbook)?;
		let scope = playbook.handler.rule_scope(&Planned {
			id: String::new(),
			service: service.to_owned(),
			playbook: proposal.playbook.clone(),
			class: playbook.class,
			target: proposal.target.clone(),
			params: proposal.params.clone(),
			undoing: None,
			proposed_by: None,
			decision: None,
		});

		guards::concrete(&scope).map_err(not_concrete)?;
		Ok(scope)
	}

	// ── Outages ──

	/// Says that `source` is down (`Some` with why) or back (`None`): destructive actions, retries
	/// and anything of class A2 and up stop everywhere until it is said to be back. It is kept in
	/// the database, so the transaction that admits a write reads it with everything else.
	///
	/// # Errors
	///
	/// When the database can't be written.
	pub async fn outage(&self, source: &str, reason: Option<&str>) -> Result<(), ActionError> {
		let (source, reason, now) = (source.to_owned(), reason.map(str::to_owned), self.now());
		let said = (source.clone(), reason.clone());
		let changed = self
			.inner
			.db
			.write(move |tx| store::set_outage(tx, &source, reason.as_deref(), now))
			.await?;

		if changed {
			match said {
				(source, Some(reason)) => log::warn(format_args!(
					"[actions] {source} is down ({reason}): destructive actions, retries and A2 and up wait"
				)),
				(source, None) => log::info(format_args!("[actions] {source} is back")),
			}

			self.publish(&[ACTIONS_TOPIC]);
		}

		Ok(())
	}

	/// Whether anything is down: a service holds its strikes meanwhile.
	///
	/// # Errors
	///
	/// When the database can't be read.
	pub async fn outage_active(&self) -> Result<bool, ActionError> {
		Ok(!self.outages().await?.is_empty())
	}

	/// What is down now, the oldest first.
	///
	/// # Errors
	///
	/// When the database can't be read.
	pub async fn outages(&self) -> Result<Vec<OutageView>, ActionError> {
		Ok(self.inner.db.read(store::outages).await?)
	}

	/// Says whether the storage sentinel `what` is where it should be. A missing one engages safe
	/// mode: storage that looks wrong stops every write until an owner clears it.
	///
	/// # Errors
	///
	/// When the database can't be written.
	pub async fn sentinel(&self, present: bool, what: &str) -> Result<(), ActionError> {
		if present {
			return Ok(());
		}

		self.engage_safe_mode(
			&format!("The storage sentinel {what} is missing."),
			&Actor::playbook(),
		)
		.await
	}

	// ── Safe mode and the modes ──

	/// Engages safe mode: from now on nothing of class A1 to A3 is sent until an owner clears it.
	///
	/// # Errors
	///
	/// When the database can't be written.
	pub async fn engage_safe_mode(&self, reason: &str, actor: &Actor) -> Result<(), ActionError> {
		let by = by_label(actor);
		let (reason, now, said) = (reason.to_owned(), self.now(), by.clone());
		let engaged = self
			.inner
			.db
			.write(move |tx| store::engage(tx, &reason, &by, now))
			.await?;

		if engaged {
			self.safe_mode_engaged(&said);
		}

		self.refresh_safe_mode_gauge().await
	}

	fn safe_mode_engaged(&self, by: &str) {
		log::warn(format_args!(
			"[actions] safe mode engaged by {by}: every write stops until an owner clears it"
		));
		self.publish(&[ACTIONS_TOPIC]);
	}

	/// Clears safe mode. Only an admin, signed in, can: never a token, never the kernel.
	///
	/// # Errors
	///
	/// [`ActionError::Forbidden`] for anyone but an admin, or when the database can't be written.
	pub async fn clear_safe_mode(&self, owner: &Session) -> Result<bool, ActionError> {
		if !owner.user.role.allows(Role::Admin) {
			return Err(ActionError::Forbidden(
				"owner_only",
				"Only an admin, signed in, can clear safe mode.".to_owned(),
			));
		}

		let (by, now) = (Actor::user(owner.user.id).label(), self.now());
		let cleared = self
			.inner
			.db
			.write(move |tx| store::clear(tx, &by, now))
			.await?;

		if cleared {
			log::info(format_args!(
				"[actions] safe mode cleared by user:{}",
				owner.user.id
			));
			self.publish(&[ACTIONS_TOPIC]);
		}

		self.refresh_safe_mode_gauge().await?;
		Ok(cleared)
	}

	async fn refresh_safe_mode_gauge(&self) -> Result<(), ActionError> {
		if let Some(metrics) = self.inner.metrics.get() {
			let settings = self.inner.db.read(store::settings).await?;
			metrics.safe_mode(settings.safe.engaged);
		}

		Ok(())
	}

	/// Sets the global mode, which no service's or playbook's own mode goes past.
	///
	/// # Errors
	///
	/// When the database can't be written.
	pub async fn set_mode(&self, mode: Mode, by: &Actor) -> Result<(), ActionError> {
		let (by, now) = (by.label(), self.now());
		let changed = self
			.inner
			.db
			.write(move |tx| store::set_mode(tx, mode, &by, now))
			.await?;

		if changed {
			self.publish(&[ACTIONS_TOPIC]);
		}

		Ok(())
	}

	/// Gives a registered playbook (or, with `None`, every playbook of a service) a mode of its
	/// own, which can only narrow the global one; `mode` `None` takes it away again.
	///
	/// # Errors
	///
	/// [`ActionError::UnknownPlaybook`] for a service or playbook nobody registered.
	pub async fn set_playbook_mode(
		&self,
		service: &str,
		playbook: Option<&str>,
		mode: Option<PlaybookMode>,
		by: &Actor,
	) -> Result<(), ActionError> {
		let known = self.playbooks();

		let registered = match playbook {
			Some(name) => known
				.iter()
				.any(|(of, named, _)| of == service && named == name),
			None => known.iter().any(|(of, _, _)| of == service),
		};

		if !registered {
			return Err(ActionError::UnknownPlaybook(format!(
				"No playbook {} of the {service} service is registered.",
				playbook.unwrap_or("at all")
			)));
		}

		let (service, playbook) = (service.to_owned(), playbook.unwrap_or_default().to_owned());
		let (by, now) = (by.label(), self.now());

		self.inner
			.db
			.write(move |tx| store::set_override(tx, &service, &playbook, mode, &by, now))
			.await?;
		self.publish(&[ACTIONS_TOPIC]);

		Ok(())
	}

	/// Gives `playbook` of `service` its own mode, observe, unless the owner set one: a new
	/// playbook watches until someone switches it on. Its actions are shadow rows meanwhile,
	/// whatever the global mode. True when the mode was given.
	///
	/// # Errors
	///
	/// [`ActionError::UnknownPlaybook`] for a playbook nobody registered, or when the database
	/// can't be written.
	pub async fn observe_until_enabled(
		&self,
		service: &str,
		playbook: &str,
	) -> Result<bool, ActionError> {
		let registered = self
			.playbooks()
			.iter()
			.any(|(of, named, _)| of == service && named == playbook);
		if !registered {
			return Err(ActionError::UnknownPlaybook(format!(
				"No playbook {playbook} of the {service} service is registered."
			)));
		}

		let (service, playbook, now) = (service.to_owned(), playbook.to_owned(), self.now());
		let added = self
			.inner
			.db
			.write(move |tx| store::observe_unless_set(tx, &service, &playbook, now))
			.await?;
		if added {
			self.publish(&[ACTIONS_TOPIC]);
		}

		Ok(added)
	}

	/// Takes the standing rule `id` away, so what it covered follows the modes and the guards
	/// again. Only an admin, signed in, can: never a token.
	///
	/// # Errors
	///
	/// [`ActionError::Forbidden`] for anyone but an admin, [`ActionError::NotFound`] for no such
	/// rule, or when the database can't be written.
	pub async fn remove_rule(&self, id: &str, owner: &Session) -> Result<(), ActionError> {
		if !owner.user.role.allows(Role::Admin) {
			return Err(ActionError::Forbidden(
				"owner_only",
				"Only an admin, signed in, can take a rule away.".to_owned(),
			));
		}

		let lookup = id.to_owned();
		let removed = self
			.inner
			.db
			.write(move |tx| store::remove_rule(tx, &lookup))
			.await?;

		if !removed {
			return Err(ActionError::NotFound);
		}

		log::info(format_args!(
			"[actions] rule {id} taken away by user:{}",
			owner.user.id
		));
		self.publish(&[ACTIONS_TOPIC]);

		Ok(())
	}

	/// Every switch, the registered playbooks with the modes they follow, what the budgets have
	/// left, what is down and the standing rules.
	///
	/// # Errors
	///
	/// When the database can't be read.
	pub async fn settings(&self) -> Result<ActionSettings, ActionError> {
		let now = self.now();
		let (settings, overrides, budgets, outages, rules) = self
			.inner
			.db
			.read(move |connection| {
				let settings = store::settings(connection)?;
				let overrides = store::overrides(connection)?;
				let mut budgets = Vec::new();

				for class in [Class::A1, Class::A2, Class::A3] {
					budgets.push((
						class,
						store::sent_since(connection, class, now - HOUR_MS)?,
						store::sent_since(connection, class, now - DAY_MS)?,
					));
				}

				Ok::<_, DbError>((
					settings,
					overrides,
					budgets,
					store::outages(connection)?,
					store::rules(connection)?,
				))
			})
			.await?;
		let limits = self.limits();

		Ok(ActionSettings {
			mode: settings.mode,
			safe_mode: settings.safe,
			playbooks: self
				.playbooks()
				.into_iter()
				.map(|(service, name, playbook)| {
					let own = |wanted: &str| {
						overrides
							.iter()
							.find(|(of, named, _)| *of == service && named == wanted)
							.map(|(_, _, mode)| *mode)
					};

					PlaybookView {
						mode: store::mode_of(
							&overrides,
							settings.mode,
							&service,
							&name,
							playbook.starts_in,
						),
						own: own(&name),
						service_mode: own(""),
						title: playbook.title.clone(),
						class: playbook.class,
						destructive: playbook.destructive,
						service_only: playbook.service_only,
						in_person: playbook.in_person,
						service,
						playbook: name,
					}
				})
				.collect(),
			budgets: budgets
				.into_iter()
				.filter_map(|(class, last_hour, last_day)| {
					limits.budget(class).map(|budget| BudgetView {
						class,
						per_hour: budget.per_hour,
						per_day: budget.per_day,
						last_hour,
						last_day,
					})
				})
				.collect(),
			attempts: limits.attempts,
			outages,
			rules,
		})
	}

	// ── The ledger ──

	/// The ledger, newest first.
	///
	/// # Errors
	///
	/// When the database can't be read.
	pub async fn list(&self, filter: Filter) -> Result<Vec<ActionView>, ActionError> {
		let views = self
			.inner
			.db
			.read(move |connection| store::list(connection, &filter))
			.await?;

		Ok(views.into_iter().map(|view| self.with_undo(view)).collect())
	}

	/// One row of the ledger.
	///
	/// # Errors
	///
	/// [`ActionError::NotFound`], or when the database can't be read.
	pub async fn action(&self, id: &str) -> Result<ActionView, ActionError> {
		let id = id.to_owned();

		self.inner
			.db
			.read(move |connection| store::get(connection, &id))
			.await?
			.map(|view| self.with_undo(view))
			.ok_or(ActionError::NotFound)
	}

	/// The view with what its playbook says of its undo. A playbook no service registers now
	/// keeps the row's own word: its undo destroys as much as it did.
	fn with_undo(&self, mut view: ActionView) -> ActionView {
		if let Ok(playbook) = self.playbook(&view.service, &view.playbook) {
			view.undo_destroys = playbook.undo_destroys(view.destructive);
		}

		view
	}

	// ── Proposals ──

	/// Proposes one action of `service`'s playbook, as `actor` with the full authority of a
	/// service's own playbook, and carries it as far as the guards let it: a shadow row in
	/// observe mode, a blocked row, a decision for the owner, or the call itself, written down
	/// before it is made and read back after.
	///
	/// # Errors
	///
	/// [`ActionError::NotConcrete`] for a pattern, [`ActionError::UnknownPlaybook`], or when the
	/// database can't be written. Anything a guard or the app said is an [`Outcome`].
	pub async fn propose(
		&self,
		service: &str,
		proposal: Proposal,
		actor: Actor,
	) -> Result<Outcome, ActionError> {
		self.propose_as(service, proposal, actor, Authority::FULL)
			.await
	}

	/// The same, for a proposer whose `authority` is less: what it does not cover waits for the
	/// owner.
	///
	/// # Errors
	///
	/// As [`propose`](Self::propose).
	pub async fn propose_as(
		&self,
		service: &str,
		proposal: Proposal,
		actor: Actor,
		authority: Authority,
	) -> Result<Outcome, ActionError> {
		self.may_propose(service, &proposal.playbook, &actor)?;
		self.run(service, proposal, actor, authority, None, None)
			.await
	}

	/// Refuses `actor` a proposal of `service`'s playbook `name` when only the service itself
	/// proposes its actions, before anything is recorded.
	fn may_propose(&self, service: &str, name: &str, actor: &Actor) -> Result<(), ActionError> {
		if self.playbook(service, name)?.service_only && actor.kind != ActorKind::Playbook {
			return Err(ActionError::Forbidden(
				"service_only",
				format!(
					"Only the {service} service proposes actions of its playbook \"{name}\": no token, person or agent does."
				),
			));
		}

		Ok(())
	}

	/// Proposes each of `items`, one by one, each with its own outcome. A list longer than
	/// [`Limits::bulk_max`] is refused whole, and so is one in which any item names a pattern.
	/// A list that names more than a tenth of what a playbook keeps track of is refused whole too,
	/// and the owner is told: a playbook gone wrong looks like that. Past the class's budget the
	/// rest come back blocked.
	///
	/// # Errors
	///
	/// As [`propose`](Self::propose), for the whole list, and [`ActionError::Conflict`] with
	/// `library_blast_radius`.
	pub async fn propose_each(
		&self,
		service: &str,
		items: Vec<Proposal>,
		actor: &Actor,
		authority: Authority,
	) -> Result<Vec<Outcome>, ActionError> {
		self.list_limits(service, &items, actor)?;

		if let Some(over) = self.over_the_library(service, &items).await? {
			self.escalate(super::decisions::Escalation {
				service: service.to_owned(),
				playbook: over.playbook.clone(),
				target: over.first,
				title: format!("The {} playbook asked for too much at once", over.playbook),
				summary: over.why.clone(),
				incident_key: format!("library_blast_radius:{service}/{}", over.playbook),
				proposed_by: actor.clone(),
				reset: None,
			})
			.await?;

			return Err(ActionError::Conflict("library_blast_radius", over.why));
		}

		let mut outcomes = Vec::with_capacity(items.len());

		for item in items {
			outcomes.push(
				self.propose_as(service, item, actor.clone(), authority)
					.await?,
			);
		}

		Ok(outcomes)
	}

	/// Checks `items` as [`propose_each`](Self::propose_each) would, and writes nothing: no row,
	/// no decision. A preview of a list runs it, so what it shows is what a submission would be
	/// let through.
	///
	/// # Errors
	///
	/// As [`propose_each`](Self::propose_each), before any item is proposed.
	pub async fn check_each(
		&self,
		service: &str,
		items: &[Proposal],
		actor: &Actor,
	) -> Result<(), ActionError> {
		self.list_limits(service, items, actor)?;

		match self.over_the_library(service, items).await? {
			Some(over) => Err(ActionError::Conflict("library_blast_radius", over.why)),
			None => Ok(()),
		}
	}

	/// A list's own limits: not empty, not too long, and every item concrete and of a playbook
	/// `actor` may propose.
	fn list_limits(
		&self,
		service: &str,
		items: &[Proposal],
		actor: &Actor,
	) -> Result<(), ActionError> {
		if items.is_empty() {
			return Err(ActionError::Invalid("The list names no items.".to_owned()));
		}

		if items.len() > self.limits().bulk_max {
			return Err(ActionError::Invalid(format!(
				"A list may name at most {} items; this one names {}.",
				self.limits().bulk_max,
				items.len()
			)));
		}

		// The per-item rule, for every item before any is proposed: a list with a pattern in it
		// is refused whole
		for item in items {
			guards::concrete(&item.target).map_err(not_concrete)?;
			self.may_propose(service, &item.playbook, actor)?;
		}

		Ok(())
	}

	/// The first playbook of which a batch names more than one batch may, if any.
	async fn over_the_library(
		&self,
		service: &str,
		items: &[Proposal],
	) -> Result<Option<Over>, ActionError> {
		let mut named: BTreeMap<&str, Vec<&Proposal>> = BTreeMap::new();

		for item in items {
			named.entry(item.playbook.as_str()).or_default().push(item);
		}

		for (name, items) in named {
			let playbook = self.playbook(service, name)?;
			let size = match playbook.handler.library_size().await {
				Ok(Some(size)) => size,
				Ok(None) => continue,
				Err(error) => {
					return Err(ActionError::Conflict(
						"library_blast_radius",
						format!(
							"How much the {name} playbook keeps track of could not be read, so a list of its actions waits: {error}"
						),
					));
				}
			};

			if guards::too_much_of_the_library(self.limits(), items.len(), size) {
				return Ok(Some(Over {
					playbook: name.to_owned(),
					why: format!(
						"A list named {} of the {size} things the {service}/{name} playbook keeps track of: more than one list may. Nothing of it was admitted.",
						items.len()
					),
					first: items
						.first()
						.map_or_else(|| Target::new("playbook", name), |item| item.target.clone()),
				}));
			}
		}

		Ok(None)
	}

	/// Changes a succeeded action back through its handler, under the same guards as any write:
	/// a new row records the undo, and the original becomes `undone` once the read-back finds it.
	/// The handler's pre-check runs first, so a change made since is not overwritten.
	///
	/// # Errors
	///
	/// [`ActionError::NotFound`], or [`ActionError::Conflict`] for an action that can't be undone
	/// or is being undone already.
	pub async fn undo(
		&self,
		id: &str,
		actor: Actor,
		request: UndoRequest,
	) -> Result<Outcome, ActionError> {
		let original = self.action(id).await?;
		let lookup = original.id.clone();
		let (payload, in_flight) = self
			.inner
			.db
			.read(move |connection| {
				Ok::<_, DbError>((
					store::undo_payload(connection, &lookup)?,
					store::undo_in_flight(connection, &lookup)?,
				))
			})
			.await?;

		if original.status != Status::Succeeded || original.undo_of.is_some() {
			return Err(ActionError::Conflict(
				"not_undoable",
				"Only an action that succeeded can be undone.".to_owned(),
			));
		}

		let Some(payload) = payload else {
			return Err(ActionError::Conflict(
				"not_undoable",
				"This action can't be undone.".to_owned(),
			));
		};

		if in_flight {
			return Err(undo_in_flight());
		}

		// The undo is judged as what it does, not as the action it changes back: one that
		// destroys something is a person's, on the page, confirmed again
		let destructive = original.undo_destroys;

		if destructive && !request.in_person {
			return Err(ActionError::Forbidden(
				"page_only",
				"Changing this back destroys something: only an admin on the Ledger page can undo it."
					.to_owned(),
			));
		}

		if destructive && !request.confirmed {
			return Err(ActionError::Conflict(
				"confirmation_required",
				"Changing this back destroys something: confirm the undo.".to_owned(),
			));
		}

		let proposal = Proposal::new(
			original.playbook.clone(),
			original.target.clone(),
			format!("Undo: {}", original.description),
		)
		.params(original.params.clone());
		let approval = Approval {
			decision_id: None,
			by: actor.clone(),
			preview: None,
			destructive,
		};

		self.run(
			&original.service,
			proposal,
			actor,
			Authority::FULL,
			Some(approval),
			Some(Undoing {
				of: original.id,
				payload,
				class: original.class,
				preview: original.preview,
				destructive,
			}),
		)
		.await
	}

	/// The run of one proposal. `approval` is the owner's answer that lets a class that needs one
	/// through; `undoing` makes it an undo.
	#[expect(
		clippy::too_many_lines,
		reason = "the one path of every action, step by step: split up, the order the guards run in would no longer read from top to bottom"
	)]
	pub(super) async fn run(
		&self,
		service: &str,
		proposal: Proposal,
		actor: Actor,
		authority: Authority,
		approval: Option<Approval>,
		undoing: Option<Undoing>,
	) -> Result<Outcome, ActionError> {
		guards::concrete(&proposal.target).map_err(not_concrete)?;

		let playbook = self.playbook(service, &proposal.playbook)?;

		// A playbook only its service proposes takes no proposal from anyone else. An approval
		// carries on what was proposed, and an undo is judged by the handler
		if playbook.service_only
			&& actor.kind != ActorKind::Playbook
			&& approval.is_none()
			&& undoing.is_none()
		{
			return Err(ActionError::Forbidden(
				"service_only",
				format!(
					"Only {service} proposes {}; ask through its own pages.",
					proposal.playbook
				),
			));
		}

		let mut planned = Planned {
			id: new_id(),
			service: service.to_owned(),
			playbook: proposal.playbook.clone(),
			class: playbook.class,
			target: proposal.target.clone(),
			params: proposal.params.clone(),
			undoing: undoing.as_ref().map(|undo| undo.payload.clone()),
			proposed_by: Some(actor.kind),
			decision: approval
				.as_ref()
				.and_then(|approval| approval.decision_id.clone()),
		};

		// Nothing octarr may do itself: whatever the answer, the owner is told and nothing is sent
		if playbook.class == Class::Esc {
			return self.escalated(&proposal, &actor, &planned).await;
		}

		let scope = match &undoing {
			Some(_) => proposal.target.clone(),
			None => playbook.handler.rule_scope(&planned),
		};
		guards::concrete(&scope).map_err(not_concrete)?;

		// What it would replace, as the app lists it now: never what a proposer said
		let evidence = if playbook.replaces && undoing.is_none() {
			Some(playbook.handler.replacement(&planned).await)
		} else {
			None
		};
		let classified = match &undoing {
			Some(undo) => Classified {
				class: undo.class,
				escalated: None,
				preview: undo.preview.clone(),
				replaces: false,
				destructive: undo.destructive,
				refused: None,
			},
			None => guards::classify(playbook.class, evidence.as_ref()),
		};
		planned.class = classified.class;

		let destructive = undoing.as_ref().map_or_else(
			|| playbook.destructive || classified.destructive,
			|undo| undo.destructive,
		);
		let mut row = NewRow {
			id: planned.id.clone(),
			service: service.to_owned(),
			playbook: proposal.playbook.clone(),
			class: classified.class,
			actor: actor.clone(),
			target: proposal.target.clone(),
			description: proposal.description.clone(),
			params: proposal.params.clone(),
			preview: classified.preview.clone(),
			destructive,
			attempt_key: guards::attempt_key(service, &proposal.playbook, &proposal.target),
			undo_of: undoing.as_ref().map(|undo| undo.of.clone()),
			decision_id: approval
				.as_ref()
				.and_then(|approval| approval.decision_id.clone()),
			approved_by: approval.as_ref().map(|approval| approval.by.clone()),
			snapshot: None,
		};
		let asking = Asking {
			service,
			proposal: &proposal,
			actor: &actor,
			classified: &classified,
			destructive,
			in_person: playbook.in_person,
			replaced_decision: approval
				.as_ref()
				.and_then(|approval| approval.decision_id.clone()),
		};

		// A read that failed or a downgrade is refused before anything else: no approval stands
		// in for evidence that isn't there
		if let Some((guard, why)) = &classified.refused {
			let outcome = self.block(&row, *guard, why).await?;
			return Ok(self.counted(&row, outcome));
		}

		// An approval holds for what the owner saw: if the app now lists something else to
		// replace, the owner is asked again
		// and so does one of something that destroyed nothing when it now would
		let approved = match &approval {
			Some(approval) => {
				(undoing.is_some() || approval.preview == classified.preview)
					&& (approval.destructive || !destructive)
			}
			None => false,
		};

		if approval.is_some() && !approved {
			let why = match &approval {
				Some(approval) if destructive && !approval.destructive => {
					"it destroys something now, which it did not when it was approved"
				}
				_ => "what it would replace changed since it was approved",
			};

			return self.ask(&asking, Some(why)).await;
		}

		let judged = Judged {
			scope,
			ask: proposal.ask,
			approved,
			authority,
			standing_allowed: classified.class <= Class::A2 && !destructive && !playbook.in_person,
			sensitive_to_outage: classified.class >= Class::A2 || destructive || playbook.retries,
			removes: playbook.removes,
			starts_in: playbook.starts_in,
			observe: proposal.observe,
		};

		// Every guard, before the app is asked anything
		match self.admit(&row, &judged, false).await? {
			Stage::Recorded(outcome) => return self.recorded(&row, outcome, &actor).await,
			Stage::Ask => return self.ask(&asking, None).await,
			Stage::Conflict(code, why) => return Err(ActionError::Conflict(code, why)),
			Stage::Proceed | Stage::Dispatched(_) => {}
		}

		// The world may have changed since the playbook decided: read it again. An undo is
		// checked too, so it does not overwrite a change made since its action
		if let Some(outcome) = self.pre_check(&playbook, &planned, &row).await? {
			return Ok(self.counted(&row, outcome));
		}

		if undoing.is_none() {
			row.snapshot = match playbook.handler.snapshot(&planned).await {
				Ok(snapshot) => snapshot,
				Err(error) => {
					let why = format!("What it takes to change it back could not be read: {error}");
					let outcome = self.block(&row, Guard::PreCheck, &why).await?;
					return Ok(self.counted(&row, outcome));
				}
			};
		}

		// Read once more what it would replace: a list that changed while it was checked is not
		// the one judged. The owner is asked again about what the app lists now, never about the
		// first read; a read that fails now sends nothing
		if evidence.is_some() {
			let latest = guards::classify(
				playbook.class,
				Some(&playbook.handler.replacement(&planned).await),
			);

			if latest != classified {
				if let Some((guard, why)) = &latest.refused {
					let outcome = self.block(&row, *guard, why).await?;
					return Ok(self.counted(&row, outcome));
				}

				if approved {
					let again = Asking {
						classified: &latest,
						destructive: destructive || playbook.destructive || latest.destructive,
						..asking
					};

					return self
						.ask(
							&again,
							Some("what it would replace changed since it was approved"),
						)
						.await;
				}

				let outcome = self
					.block(
						&row,
						Guard::PreCheck,
						"What it would replace changed while it was checked.",
					)
					.await?;
				return Ok(self.counted(&row, outcome));
			}
		}

		// Once more, atomically with the row going in as executing: the mode, safe mode, what is
		// down, the budgets and the attempts are read again in the transaction that writes it
		let admitted = match self.admit(&row, &judged, true).await? {
			Stage::Dispatched(admitted) => admitted,
			Stage::Recorded(outcome) => return self.recorded(&row, outcome, &actor).await,
			Stage::Ask => return self.ask(&asking, None).await,
			Stage::Conflict(code, why) => return Err(ActionError::Conflict(code, why)),
			Stage::Proceed => {
				return Err(ActionError::Invalid(
					"the kernel admitted a row it did not write".to_owned(),
				));
			}
		};

		let outcome = self
			.call(&playbook, &planned, admitted, undoing.as_ref())
			.await?;

		Ok(self.counted(&row, outcome))
	}

	/// A row a guard recorded instead of a call; a playbook that ran out of attempts tells the
	/// owner too.
	async fn recorded(
		&self,
		row: &NewRow,
		mut outcome: Outcome,
		actor: &Actor,
	) -> Result<Outcome, ActionError> {
		if outcome.guard.as_deref() == Some(Guard::AttemptCap.as_str()) {
			let decision = self
				.escalate(super::decisions::Escalation {
					service: row.service.clone(),
					playbook: row.playbook.clone(),
					target: row.target.clone(),
					title: format!(
						"The {} playbook gave up on {} {}",
						row.playbook, row.target.kind, row.target.id
					),
					summary: format!(
						"It tried {} times without the target recovering, and stops until you start its count again.",
						self.limits().attempts
					),
					incident_key: format!("attempt_cap:{}", row.attempt_key),
					proposed_by: actor.clone(),
					reset: Some(row.attempt_key.clone()),
				})
				.await?;
			outcome.decision_id = Some(decision);
		}

		Ok(self.counted(row, outcome))
	}

	/// An action of an ESC playbook: a blocked row, and the owner told in the inbox.
	async fn escalated(
		&self,
		proposal: &Proposal,
		actor: &Actor,
		planned: &Planned,
	) -> Result<Outcome, ActionError> {
		let row = NewRow {
			id: planned.id.clone(),
			service: planned.service.clone(),
			playbook: planned.playbook.clone(),
			class: Class::Esc,
			actor: actor.clone(),
			target: planned.target.clone(),
			description: proposal.description.clone(),
			params: proposal.params.clone(),
			preview: None,
			destructive: false,
			attempt_key: guards::attempt_key(&planned.service, &planned.playbook, &planned.target),
			undo_of: None,
			decision_id: None,
			approved_by: None,
			snapshot: None,
		};
		let draft = proposal.decision.clone().unwrap_or_default();
		let mut outcome = self
			.block(
				&row,
				Guard::Escalation,
				"Nothing octarr may do itself: the owner is told.",
			)
			.await?;
		let decision = self
			.escalate(super::decisions::Escalation {
				service: row.service.clone(),
				playbook: row.playbook.clone(),
				target: row.target.clone(),
				title: draft.title.unwrap_or_else(|| proposal.description.clone()),
				summary: draft
					.summary
					.unwrap_or_else(|| "octarr can't fix this itself: it needs you.".to_owned()),
				incident_key: draft.incident_key.unwrap_or_else(|| {
					format!(
						"escalation:{}/{}/{}/{}",
						row.service, row.playbook, row.target.kind, row.target.id
					)
				}),
				proposed_by: actor.clone(),
				reset: None,
			})
			.await?;

		outcome.result = OutcomeKind::Escalated;
		outcome.decision_id = Some(decision);
		Ok(self.counted(&row, outcome))
	}

	/// Prepares a decision for what waits for the owner.
	async fn ask(&self, asking: &Asking<'_>, why: Option<&str>) -> Result<Outcome, ActionError> {
		let why = why.or(asking.classified.escalated.as_deref());

		self.prepare_decision(super::decisions::Asked {
			service: asking.service,
			proposal: asking.proposal,
			class: asking.classified.class,
			destructive: asking.destructive,
			in_person: asking.in_person,
			preview: asking.classified.preview.clone(),
			actor: asking.actor,
			escalated: why,
			replaces_decision: asking.replaced_decision.as_deref(),
		})
		.await
	}

	/// The handler's pre-check: `None` to go on, or what was recorded instead.
	async fn pre_check(
		&self,
		playbook: &Playbook,
		planned: &Planned,
		row: &NewRow,
	) -> Result<Option<Outcome>, ActionError> {
		let why = match playbook.handler.pre_check(planned).await {
			Ok(PreCheck::Proceed) => return Ok(None),
			Ok(PreCheck::AlreadyDone(note)) => {
				let (written, recorded, now) = (row.clone(), note.clone(), self.now());

				// Nothing is sent, so it spends no budget and no attempt; an undo that finds the
				// world changed back already settles its action as undone
				self.inner
					.db
					.write(move |tx| {
						store::insert(tx, &written, Status::Succeeded, None, Some(&recorded), now)?;

						if let Some(original) = &written.undo_of {
							store::transition(
								tx,
								original,
								&[Status::Succeeded],
								Status::Undone,
								None,
								None,
								now,
							)?;
						}

						Ok::<_, DbError>(())
					})
					.await?;
				self.publish(&[ACTIONS_TOPIC]);

				return Ok(Some(
					Outcome::new(OutcomeKind::AlreadyDone)
						.action(&row.id)
						.message(note),
				));
			}
			Ok(PreCheck::Refuse(why)) => why,
			Err(error) => format!("The pre-check failed: {error}"),
		};

		Ok(Some(self.block(row, Guard::PreCheck, &why).await?))
	}

	/// Counts what became of a row in `octarr_actions_total`.
	fn counted(&self, row: &NewRow, outcome: Outcome) -> Outcome {
		if let Some(metrics) = self.inner.metrics.get() {
			metrics.action(&row.service, row.class, &row.playbook, outcome.result);
		}

		outcome
	}

	/// Writes `row` as blocked by `guard`.
	async fn block(&self, row: &NewRow, guard: Guard, why: &str) -> Result<Outcome, ActionError> {
		let (written, why, now) = (row.clone(), why.to_owned(), self.now());
		let message = why.clone();

		self.inner
			.db
			.write(move |tx| {
				store::insert(
					tx,
					&written,
					Status::Blocked,
					Some(guard.as_str()),
					Some(&why),
					now,
				)
			})
			.await?;
		self.publish(&[ACTIONS_TOPIC]);

		Ok(blocked(row, guard, message))
	}

	/// Every guard but the pre-check, in one transaction. With `last`, a row every guard let
	/// through goes in as dispatched and executing in that same transaction, and an undo claims
	/// its action: the serialized writer makes this the one moment that decides. Every row that
	/// goes in settles the decision that approved it in the same transaction.
	async fn admit(&self, row: &NewRow, judged: &Judged, last: bool) -> Result<Stage, ActionError> {
		let (written, judged, limits, now) =
			(row.clone(), judged.clone(), *self.limits(), self.now());

		let stage = self
			.inner
			.db
			.write(move |tx| {
				if last && let Some(original) = &written.undo_of {
					if !store::is_status(tx, original, Status::Succeeded)? {
						return Ok::<_, DbError>(Stage::Conflict(
							"not_undoable",
							"The action is no longer as it left things: it can't be undone."
								.to_owned(),
						));
					}

					if store::undo_in_flight(tx, original)? {
						return Ok(Stage::Conflict("undo_in_flight", UNDO_IN_FLIGHT.to_owned()));
					}
				}

				let verdict = judge(tx, &written, &judged, &limits, now)?;

				Ok(match verdict {
					Verdict::Shadow => {
						store::insert(tx, &written, Status::Shadow, None, None, now)?;
						Stage::Recorded(
							Outcome::new(OutcomeKind::Shadow)
								.action(&written.id)
								.message("Recorded in observe mode: nothing was sent."),
						)
					}
					Verdict::Report => {
						store::insert(
							tx,
							&written,
							Status::Succeeded,
							None,
							Some("Reported: a read sends nothing."),
							now,
						)?;
						Stage::Recorded(Outcome::new(OutcomeKind::Succeeded).action(&written.id))
					}
					Verdict::Blocked(guard, why) => {
						store::insert(
							tx,
							&written,
							Status::Blocked,
							Some(guard.as_str()),
							Some(&why),
							now,
						)?;
						Stage::Recorded(blocked(&written, guard, why))
					}
					Verdict::Ask => Stage::Ask,
					Verdict::Proceed if last => {
						Stage::Dispatched(store::dispatch(tx, &written, now)?)
					}
					Verdict::Proceed => Stage::Proceed,
				})
			})
			.await?;

		if matches!(stage, Stage::Recorded(_) | Stage::Dispatched(_)) {
			self.publish(&[ACTIONS_TOPIC]);
		}

		Ok(stage)
	}

	/// The call: the one permit is minted from the executing row, bound to it, and lent to the
	/// handler; then what the app did is read back.
	async fn call(
		&self,
		playbook: &Playbook,
		planned: &Planned,
		admitted: store::Admitted,
		undoing: Option<&Undoing>,
	) -> Result<Outcome, ActionError> {
		let app = playbook.handler.app(planned);
		let executed = {
			// An undo sends the inverse the playbook declared, never the action's own operation
			let operation = match undoing {
				Some(_) => playbook.undo_operation(),
				None => playbook.operation,
			};
			let permit = WritePermit::mint(&admitted, operation, app.as_deref(), playbook.calls);
			self.inner.permits.fetch_add(1, Ordering::AcqRel);

			if let Some(metrics) = self.inner.metrics.get() {
				metrics.permit(&planned.service, planned.class);
			}

			// What changes it back was written with the row before this: nothing the call
			// answers adds to it
			match undoing {
				Some(_) => playbook.handler.undo(planned, &permit).await,
				None => playbook.handler.execute(planned, &permit).await,
			}
		};

		if let Err(error) = executed {
			return self.call_failed(planned, &error).await;
		}

		let verified = playbook.handler.verify(planned).await;

		self.settle_verified(
			planned,
			&[Status::Executing],
			verified,
			undoing.map(|undo| undo.of.as_str()),
		)
		.await
	}

	/// A call that failed: failed when the request certainly never left, otherwise read back
	/// before anything tries again, since the app may have applied it.
	async fn call_failed(
		&self,
		planned: &Planned,
		error: &HandlerError,
	) -> Result<Outcome, ActionError> {
		let (status, why, kind) = if error.was_not_sent() {
			(
				Status::Failed,
				format!("The call was not sent: {error}"),
				OutcomeKind::Failed,
			)
		} else {
			(
				Status::NeedsReverify,
				format!(
					"The call may have reached the app: {error}. It is read back before anything else."
				),
				OutcomeKind::Unverified,
			)
		};
		let (id, now, message) = (planned.id.clone(), self.now(), why.clone());

		self.inner
			.db
			.write(move |tx| {
				store::transition(
					tx,
					&id,
					&[Status::Executing],
					status,
					Some("call"),
					Some(&why),
					now,
				)
			})
			.await?;
		self.publish(&[ACTIONS_TOPIC]);

		Ok(Outcome::new(kind).action(&planned.id).message(message))
	}

	/// Records what a read-back found for `planned`, whose row is in one of `from`. A violated
	/// invariant engages safe mode in the same transaction that records it.
	async fn settle_verified(
		&self,
		planned: &Planned,
		from: &'static [Status],
		verified: Result<Verified, HandlerError>,
		undid: Option<&str>,
	) -> Result<Outcome, ActionError> {
		let (id, now, undid) = (planned.id.clone(), self.now(), undid.map(str::to_owned));
		let (status, reason, result, kind) = match &verified {
			Ok(Verified::Landed(note)) => (
				Status::Succeeded,
				None,
				note.clone(),
				OutcomeKind::Succeeded,
			),
			Ok(Verified::Missing(note)) => (
				Status::Failed,
				Some("post_check"),
				format!("The read-back did not find the change: {note}"),
				OutcomeKind::Failed,
			),
			Ok(Verified::Violated(note)) => (
				Status::Failed,
				Some("invariant"),
				format!("The read-back found what must never happen: {note}"),
				OutcomeKind::Failed,
			),
			Err(error) => (
				Status::NeedsReverify,
				Some("post_check"),
				format!("The read-back could not tell: {error}"),
				OutcomeKind::Unverified,
			),
		};
		let latch = match &verified {
			Ok(Verified::Violated(note)) => Some(format!(
				"The {}/{} playbook found what must never happen: {note}",
				planned.service, planned.playbook
			)),
			_ => None,
		};
		let message = result.clone();
		let latched = latch.is_some();

		let engaged = self
			.inner
			.db
			.write(move |tx| {
				let moved = store::transition(tx, &id, from, status, reason, Some(&result), now)?;

				if moved
					&& status == Status::Succeeded
					&& let Some(original) = &undid
				{
					store::transition(
						tx,
						original,
						&[Status::Succeeded],
						Status::Undone,
						None,
						None,
						now,
					)?;
				}

				match &latch {
					Some(reason) => store::engage(tx, reason, "kernel", now),
					None => Ok(false),
				}
			})
			.await?;
		self.publish(&[ACTIONS_TOPIC]);

		if engaged {
			self.safe_mode_engaged("kernel");
		}

		if latched {
			self.refresh_safe_mode_gauge().await?;
		}

		Ok(Outcome::new(kind).action(&planned.id).message(message))
	}

	// ── After a restart ──

	/// Moves every row a restart interrupted (pending or executing) to `needs_reverify`, reads
	/// each one back, and finishes the answers that were recorded but not yet run. Nothing is sent
	/// again: a row the read-back can't settle stays as it is for the next try, and an answer
	/// whose action is in the ledger is not run a second time.
	///
	/// # Errors
	///
	/// When the database can't be written.
	pub async fn recover(&self) -> Result<Reverified, ActionError> {
		let now = self.now();
		let interrupted = self
			.inner
			.db
			.write(move |tx| store::interrupted(tx, now))
			.await?;

		if !interrupted.is_empty() {
			log::warn(format_args!(
				"[actions] {} action(s) were interrupted by a restart: reading them back, not sending them again",
				interrupted.len()
			));
		}

		let mut reverified = self.reverify().await?;
		reverified.interrupted = interrupted.len();
		reverified.resumed = self.resume_answers().await?;
		self.refresh_safe_mode_gauge().await?;
		self.refresh_waiting_gauge().await?;

		Ok(reverified)
	}

	/// Reads back every row in `needs_reverify`.
	///
	/// # Errors
	///
	/// When the database can't be read or written.
	pub async fn reverify(&self) -> Result<Reverified, ActionError> {
		let rows = self.inner.db.read(store::needing_reverify).await?;
		let mut reverified = Reverified::default();

		for row in rows {
			let Ok(playbook) = self.playbook(&row.service, &row.playbook) else {
				reverified.unsettled += 1;
				continue;
			};
			let undoing = match &row.undo_of {
				Some(original) => {
					let original = original.clone();
					self.inner
						.db
						.read(move |connection| store::undo_payload(connection, &original))
						.await?
				}
				None => None,
			};
			let planned = Planned {
				id: row.id.clone(),
				service: row.service.clone(),
				playbook: row.playbook.clone(),
				class: row.class,
				target: row.target.clone(),
				params: row.params.clone(),
				undoing,
				proposed_by: Some(row.actor.kind),
				decision: row.decision_id.clone(),
			};
			let verified = playbook.handler.verify(&planned).await;
			let outcome = self
				.settle_verified(
					&planned,
					&[Status::NeedsReverify],
					verified,
					row.undo_of.as_deref(),
				)
				.await?;

			match outcome.result {
				OutcomeKind::Succeeded => reverified.landed += 1,
				OutcomeKind::Failed => reverified.missing += 1,
				_ => reverified.unsettled += 1,
			}
		}

		Ok(reverified)
	}

	pub(super) async fn refresh_waiting_gauge(&self) -> Result<(), ActionError> {
		if let Some(metrics) = self.inner.metrics.get() {
			let waiting = self
				.inner
				.db
				.read(|connection| {
					Ok::<i64, DbError>(connection.query_row(
						"SELECT count(*) FROM decisions WHERE status = 'open'",
						[],
						|row| row.get(0),
					)?)
				})
				.await?;
			metrics.waiting(waiting);
		}

		Ok(())
	}
}

const UNDO_IN_FLIGHT: &str = "This action is being undone already.";

fn undo_in_flight() -> ActionError {
	ActionError::Conflict("undo_in_flight", UNDO_IN_FLIGHT.to_owned())
}

/// Who the switches' "by" columns name: the kernel for its own reasons.
fn by_label(actor: &Actor) -> String {
	if actor.kind == ActorKind::Playbook {
		"kernel".to_owned()
	} else {
		actor.label()
	}
}

/// What a decision about a run is made of.
struct Asking<'a> {
	service: &'a str,
	proposal: &'a Proposal,
	actor: &'a Actor,
	classified: &'a Classified,
	destructive: bool,
	/// Whether an approval is given in person only.
	in_person: bool,
	/// The decision whose approval no longer holds, when there is one.
	replaced_decision: Option<String>,
}

/// What a restart's read-back found.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reverified {
	/// Rows found pending or executing.
	pub interrupted: usize,
	/// Read back and found applied.
	pub landed: usize,
	/// Read back and found not applied.
	pub missing: usize,
	/// Not settled: the read-back failed, or no handler is registered for them now.
	pub unsettled: usize,
	/// Answers recorded before the restart whose action was run now.
	pub resumed: usize,
}

fn blocked(row: &NewRow, guard: Guard, why: String) -> Outcome {
	let mut outcome = Outcome::new(OutcomeKind::Blocked)
		.action(&row.id)
		.message(why);
	outcome.guard = Some(guard.as_str().to_owned());
	outcome
}

/// What the guards need beside the row.
#[derive(Debug, Clone)]
#[expect(
	clippy::struct_excessive_bools,
	reason = "each is one fact about the proposal that one guard reads"
)]
struct Judged {
	/// What a standing rule about it covers, as its handler names it.
	scope: Target,
	ask: bool,
	approved: bool,
	authority: Authority,
	/// Whether an Always rule may stand in for the owner's answer: only for A1 and A2 that
	/// destroy and replace nothing, of a playbook whose approvals aren't given in person.
	standing_allowed: bool,
	/// Whether an outage stops it: of class A2 and up, destructive, or a retry.
	sensitive_to_outage: bool,
	/// Whether its playbook removes something: the proposer's authority must cover A2.
	removes: bool,
	/// The mode the playbook follows until the owner sets one.
	starts_in: Option<PlaybookMode>,
	/// Whether the proposer asked for it to be only observed.
	observe: bool,
}

enum Verdict {
	Shadow,
	Report,
	Ask,
	Blocked(Guard, String),
	Proceed,
}

/// Who must say yes: the owner for A3, for what the mode doesn't run on its own and for what the
/// proposer asked about, unless a standing Always rule answers for them; and always for what
/// destroys something, whatever its class and the mode, and for what the proposer's own authority
/// doesn't cover, which no rule answers for.
fn asks_owner(row: &NewRow, judged: &Judged, rule: Option<Policy>, mode: PlaybookMode) -> bool {
	let standing = rule == Some(Policy::Always) && judged.standing_allowed;
	let mode_runs = mode.runs_up_to().is_some_and(|most| row.class <= most);

	row.class.needs_owner()
		|| row.destructive
		|| !judged.authority.covers(if judged.removes {
			row.class.max(Class::A2)
		} else {
			row.class
		})
		|| ((judged.ask || !mode_runs) && !standing)
}

/// The guards, in order, over the database as one transaction sees it.
fn judge(
	tx: &rusqlite::Connection,
	row: &NewRow,
	judged: &Judged,
	limits: &Limits,
	now: i64,
) -> Result<Verdict, DbError> {
	let settings = store::settings(tx)?;
	let rule = store::rule(tx, &row.service, &row.playbook, &judged.scope)?;
	let undo = row.undo_of.is_some();

	// The owner said never for this, and an undo is never kept from changing something back
	if rule == Some(Policy::Never) && !undo {
		return Ok(Verdict::Blocked(
			Guard::Never,
			format!(
				"The owner said never for {} {} under this playbook.",
				judged.scope.kind, judged.scope.id
			),
		));
	}

	let overrides = store::overrides(tx)?;
	let mode = store::mode_of(
		&overrides,
		settings.mode,
		&row.service,
		&row.playbook,
		judged.starts_in,
	);

	match mode {
		PlaybookMode::Off => {
			return Ok(Verdict::Blocked(
				Guard::Off,
				"This playbook is switched off.".to_owned(),
			));
		}
		PlaybookMode::Observe => return Ok(Verdict::Shadow),
		PlaybookMode::Assist | PlaybookMode::Auto => {}
	}

	// Judged in the same transaction as the mode, so a mode changed meanwhile never lets it act.
	// After the switch and the never rule: what the owner turned off stays blocked
	if judged.observe {
		return Ok(Verdict::Shadow);
	}

	if row.class == Class::A0 {
		return Ok(Verdict::Report);
	}

	if row.class == Class::Esc {
		return Ok(Verdict::Blocked(
			Guard::Escalation,
			"Nothing octarr may do itself: the owner is told.".to_owned(),
		));
	}

	if asks_owner(row, judged, rule, mode) && !judged.approved {
		return Ok(Verdict::Ask);
	}

	if settings.safe.engaged {
		return Ok(Verdict::Blocked(
			Guard::SafeMode,
			format!(
				"Safe mode is engaged: {}",
				settings
					.safe
					.reason
					.as_deref()
					.unwrap_or("every write waits until an owner clears it.")
			),
		));
	}

	if judged.sensitive_to_outage
		&& let Some(outage) = store::outages(tx)?.into_iter().next()
	{
		return Ok(Verdict::Blocked(
			Guard::Outage,
			format!("{} is down: {}", outage.source, outage.reason),
		));
	}

	let last_hour = store::sent_since(tx, row.class, now - HOUR_MS)?;
	let last_day = store::sent_since(tx, row.class, now - DAY_MS)?;

	if let Some(guard) = guards::budget(limits, row.class, last_hour, last_day) {
		let budget = limits.budget(row.class);

		return Ok(Verdict::Blocked(
			guard,
			format!(
				"The {} budget is spent: {last_hour} in the last hour of {}, {last_day} today of {}.",
				row.class,
				budget.map_or(0, |budget| budget.per_hour),
				budget.map_or(0, |budget| budget.per_day),
			),
		));
	}

	if !undo {
		let tried = store::attempts(tx, &row.attempt_key)?;

		if let Some(guard) = guards::attempts(limits, tried) {
			return Ok(Verdict::Blocked(
				guard,
				format!(
					"This playbook tried {} {} {tried} times without it recovering: it stops here until the owner starts the count again.",
					row.target.kind, row.target.id
				),
			));
		}
	}

	Ok(Verdict::Proceed)
}

/// Who answered: kept apart from [`ActorKind`] for the kernel's own answer at a deadline.
pub(super) fn answerer_kind(actor: &Actor) -> &'static str {
	match actor.kind {
		ActorKind::User => "user",
		ActorKind::Token => "token",
		ActorKind::Playbook => "kernel",
	}
}

/// A batch that names more of one playbook's library than a batch may.
struct Over {
	playbook: String,
	why: String,
	first: Target,
}
