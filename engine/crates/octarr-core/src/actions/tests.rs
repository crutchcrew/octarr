//! The kernel's tests: every guard provoked on its own and together, the decision inbox, and the
//! routes' scopes. They share [`Rig`]: a migrated database, a kernel on a clock the test moves,
//! and a fake app whose handler counts what it was asked.

mod decisions;
mod kernel;
mod routes;

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::json;
use tokio::sync::{Notify, oneshot};

use super::{
	Actor, Class, Handler, HandlerError, Kernel, Limits, Mode, PermitRefusal, Planned, Playbook,
	PreCheck, Proposal, Replaced, Replacement, Status, Target, Verified, WritePermit,
};
use crate::auth::{Role, Scope, Scopes, Session, TokenGrant, User};
use crate::db::testing::{TempDir, ok};
use crate::db::{Database, DbError};
use crate::events::Events;
use crate::service::BoxFuture;

/// The service the rig's playbooks belong to.
pub(super) const SERVICE: &str = "fake";

/// When the rig's clock starts.
pub(super) const START: i64 = 1_800_000_000_000;

/// What the fake app holds and what it was asked.
#[derive(Default)]
pub(super) struct App {
	pub(super) applied: Mutex<BTreeSet<String>>,
	pub(super) executed: AtomicU32,
	pub(super) undone: AtomicU32,
	pub(super) verified: AtomicU32,
	pub(super) pre_checked: AtomicU32,
	/// What the pre-check answers; proceed when unset.
	pub(super) pre_check: Mutex<Option<PreCheck>>,
	/// What the read-back answers; what the app holds when unset.
	pub(super) verdict: Mutex<Option<Result<Verified, HandlerError>>>,
	/// The call fails before anything leaves.
	pub(super) refuse: AtomicBool,
	/// The call fails after the request may have reached the app.
	pub(super) uncertain: AtomicBool,
	/// What the replacement reads answer, one per read; the last one stays. A transfer with a
	/// recycle bin when empty.
	pub(super) replacements: Mutex<Vec<Result<Replacement, HandlerError>>>,
	/// What the playbooks keep track of, when it is known.
	pub(super) library: Mutex<Option<u64>>,
	/// What each call found of its permit.
	pub(super) permits: Mutex<Vec<PermitSeen>>,
	/// What each undo found its permit allows: a `resume`, then a `pause`, of its own target.
	pub(super) undo_permits: Mutex<Vec<[Result<(), PermitRefusal>; 2]>>,
	/// Told once a pre-check started; the pre-check then waits for [`App::pre_check_hold`].
	pub(super) pre_check_entered: Mutex<Option<oneshot::Sender<()>>>,
	pub(super) pre_check_hold: Notify,
	pub(super) pre_check_holding: AtomicBool,
	/// The status of the action's own row, as the call found it in the ledger.
	pub(super) row_during_call: Mutex<Vec<String>>,
	/// Told once a call started; the call then waits for [`App::hold`] forever.
	pub(super) entered: Mutex<Option<oneshot::Sender<()>>>,
	pub(super) hold: Notify,
	pub(super) holding: AtomicBool,
	pub(super) db: Mutex<Option<Database>>,
}

impl App {
	fn key(action: &Planned) -> String {
		format!("{}/{}", action.playbook, action.target.id)
	}

	pub(super) fn holds(&self, playbook: &str, id: &str) -> bool {
		self.applied
			.lock()
			.unwrap_or_else(PoisonError::into_inner)
			.contains(&format!("{playbook}/{id}"))
	}

	pub(super) fn executed(&self) -> u32 {
		self.executed.load(Ordering::Acquire)
	}

	pub(super) fn set_verdict(&self, verdict: Option<Result<Verified, HandlerError>>) {
		*self.verdict.lock().unwrap_or_else(PoisonError::into_inner) = verdict;
	}

	pub(super) fn set_pre_check(&self, answer: Option<PreCheck>) {
		*self
			.pre_check
			.lock()
			.unwrap_or_else(PoisonError::into_inner) = answer;
	}

	/// What the next replacement reads answer, in turn.
	pub(super) fn set_replacements(&self, reads: Vec<Result<Replacement, HandlerError>>) {
		*self
			.replacements
			.lock()
			.unwrap_or_else(PoisonError::into_inner) = reads;
	}

	pub(super) fn set_library(&self, size: Option<u64>) {
		*self.library.lock().unwrap_or_else(PoisonError::into_inner) = size;
	}

	/// Holds the next pre-check until [`App::pre_check_hold`] is told, and says when it started.
	pub(super) fn hold_pre_check(&self) -> oneshot::Receiver<()> {
		let (entered, started) = oneshot::channel();
		*self
			.pre_check_entered
			.lock()
			.unwrap_or_else(PoisonError::into_inner) = Some(entered);
		self.pre_check_holding.store(true, Ordering::Release);
		started
	}
}

/// What a call found its permit would allow, asked without spending it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PermitSeen {
	/// Its own operation, at its own app and target.
	pub(super) own: Result<(), PermitRefusal>,
	/// Another download.
	pub(super) other_target: Result<(), PermitRefusal>,
	/// Another operation.
	pub(super) other_operation: Result<(), PermitRefusal>,
	/// Another instance of the app.
	pub(super) other_app: Result<(), PermitRefusal>,
	pub(super) remaining: u32,
}

/// The instance of the app every fake playbook's call goes to.
pub(super) const FAKE_APP: &str = "fake-app";

pub(super) struct Fake(pub(super) Arc<App>);

async fn row_status(db: Option<Database>, id: String) -> String {
	let Some(db) = db else {
		return "no database".to_owned();
	};

	ok(db
		.read(move |connection| {
			Ok::<String, DbError>(connection.query_row(
				"SELECT status FROM action_ledger WHERE id = ?1",
				[id],
				|row| row.get(0),
			)?)
		})
		.await)
}

impl Handler for Fake {
	fn replacement<'a>(
		&'a self,
		_: &'a Planned,
	) -> BoxFuture<'a, Result<Replacement, HandlerError>> {
		Box::pin(async move {
			let mut reads = self
				.0
				.replacements
				.lock()
				.unwrap_or_else(PoisonError::into_inner);

			if reads.len() > 1 {
				return reads.remove(0);
			}

			reads
				.first()
				.cloned()
				.unwrap_or_else(|| Ok(replacement("transfer", true)))
		})
	}

	fn rule_scope(&self, action: &Planned) -> Target {
		// The fake app knows which series an episode is in
		action
			.params
			.get("series")
			.and_then(serde_json::Value::as_str)
			.map_or_else(
				|| action.target.clone(),
				|series| Target::new("series", series),
			)
	}

	fn app(&self, _: &Planned) -> Option<String> {
		Some(FAKE_APP.to_owned())
	}

	fn library_size(&self) -> BoxFuture<'_, Result<Option<u64>, HandlerError>> {
		Box::pin(async move {
			Ok(*self
				.0
				.library
				.lock()
				.unwrap_or_else(PoisonError::into_inner))
		})
	}

	fn snapshot<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<Option<serde_json::Value>, HandlerError>> {
		Box::pin(async move { Ok(Some(json!({ "before": App::key(action) }))) })
	}

	fn pre_check<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<PreCheck, HandlerError>> {
		Box::pin(async move {
			self.0.pre_checked.fetch_add(1, Ordering::AcqRel);

			let entered = self
				.0
				.pre_check_entered
				.lock()
				.unwrap_or_else(PoisonError::into_inner)
				.take();

			if let Some(entered) = entered {
				let _ = entered.send(());
			}

			if self.0.pre_check_holding.swap(false, Ordering::AcqRel) {
				self.0.pre_check_hold.notified().await;
			}

			// An undo finds the app as its action left it, or refuses: a change made since is not
			// overwritten
			if action.undoing.is_some()
				&& !self
					.0
					.applied
					.lock()
					.unwrap_or_else(PoisonError::into_inner)
					.contains(&App::key(action))
			{
				return Ok(PreCheck::Refuse("it changed since".to_owned()));
			}

			Ok(self
				.0
				.pre_check
				.lock()
				.unwrap_or_else(PoisonError::into_inner)
				.clone()
				.unwrap_or(PreCheck::Proceed))
		})
	}

	fn execute<'a>(
		&'a self,
		action: &'a Planned,
		permit: &'a WritePermit,
	) -> BoxFuture<'a, Result<(), HandlerError>> {
		Box::pin(async move {
			let (kind, id) = (action.target.kind.as_str(), action.target.id.as_str());
			let operation = action.playbook.as_str();

			self.0
				.permits
				.lock()
				.unwrap_or_else(PoisonError::into_inner)
				.push(PermitSeen {
					own: permit.check(operation, FAKE_APP, (kind, id)),
					other_target: permit.check(operation, FAKE_APP, (kind, "another")),
					other_operation: permit.check("remove", FAKE_APP, (kind, id)),
					other_app: permit.check(operation, "another-app", (kind, id)),
					remaining: permit.remaining(),
				});

			let db = self
				.0
				.db
				.lock()
				.unwrap_or_else(PoisonError::into_inner)
				.clone();
			let status = row_status(db, action.id.clone()).await;

			self.0
				.row_during_call
				.lock()
				.unwrap_or_else(PoisonError::into_inner)
				.push(status);
			self.0.executed.fetch_add(1, Ordering::AcqRel);

			let entered = self
				.0
				.entered
				.lock()
				.unwrap_or_else(PoisonError::into_inner)
				.take();

			if let Some(entered) = entered {
				let _ = entered.send(());
			}

			if self.0.holding.load(Ordering::Acquire) {
				self.0.hold.notified().await;
			}

			if self.0.refuse.load(Ordering::Acquire) {
				return Err(HandlerError::not_sent("the app refused the connection"));
			}

			if self.0.uncertain.load(Ordering::Acquire) {
				return Err(HandlerError::new(
					"the connection dropped after the request went out",
				));
			}

			self.0
				.applied
				.lock()
				.unwrap_or_else(PoisonError::into_inner)
				.insert(App::key(action));

			Ok(())
		})
	}

	fn verify<'a>(&'a self, action: &'a Planned) -> BoxFuture<'a, Result<Verified, HandlerError>> {
		Box::pin(async move {
			self.0.verified.fetch_add(1, Ordering::AcqRel);

			if let Some(verdict) = self
				.0
				.verdict
				.lock()
				.unwrap_or_else(PoisonError::into_inner)
				.clone()
			{
				return verdict;
			}

			let holds = self
				.0
				.applied
				.lock()
				.unwrap_or_else(PoisonError::into_inner)
				.contains(&App::key(action));

			Ok(match (action.undoing.is_some(), holds) {
				(false, true) | (true, false) => Verified::Landed("read back".to_owned()),
				_ => Verified::Missing("not there".to_owned()),
			})
		})
	}

	fn undo<'a>(
		&'a self,
		action: &'a Planned,
		permit: &'a WritePermit,
	) -> BoxFuture<'a, Result<(), HandlerError>> {
		Box::pin(async move {
			let target = (action.target.kind.as_str(), action.target.id.as_str());

			self.0
				.undo_permits
				.lock()
				.unwrap_or_else(PoisonError::into_inner)
				.push([
					permit.check("resume", FAKE_APP, target),
					permit.check("pause", FAKE_APP, target),
				]);
			self.0.undone.fetch_add(1, Ordering::AcqRel);
			self.0
				.applied
				.lock()
				.unwrap_or_else(PoisonError::into_inner)
				.remove(&App::key(action));
			Ok(())
		})
	}
}

/// A migrated database, a kernel in auto mode on a clock the test moves, and the fake app's
/// playbooks:
///
/// - `fix`: A1, undoable;
/// - `retry`: A1, a retry;
/// - `remove`: A2, destructive;
/// - `tidy`: A2, destroys nothing;
/// - `ask`: A3;
/// - `replace`: A1 that replaces things;
/// - `escalate`: ESC;
/// - `hold`: A1, sends a `pause` and is undone by a `resume`;
/// - `cautious`: A1 that starts in observe;
/// - `reviewed`: A3, proposed only by its service and approved in person;
/// - `own`: A1, proposed only by its service;
/// - `personal`: A3, destroys nothing, approved in person;
/// - `heed`: A1, destroys nothing, approved in person.
pub(super) struct Rig {
	pub(super) _dir: TempDir,
	pub(super) db: Database,
	pub(super) kernel: Kernel,
	pub(super) clock: Arc<AtomicI64>,
	pub(super) app: Arc<App>,
}

impl Rig {
	pub(super) async fn new() -> Self {
		Self::with(Limits::default(), Some(Mode::Auto)).await
	}

	pub(super) async fn with(limits: Limits, mode: Option<Mode>) -> Self {
		let dir = TempDir::new();
		let db = dir.db().await;
		let clock = Arc::new(AtomicI64::new(START));
		let app = Arc::new(App::default());
		*app.db.lock().unwrap_or_else(PoisonError::into_inner) = Some(db.clone());
		let kernel = Self::kernel(&db, &clock, &app, limits);

		if let Some(mode) = mode {
			ok(kernel.set_mode(mode, &Actor::user("owner")).await);
		}

		Self {
			_dir: dir,
			db,
			kernel,
			clock,
			app,
		}
	}

	/// A kernel over `db` with the fake playbooks registered: what a restart builds again.
	pub(super) fn kernel(
		db: &Database,
		clock: &Arc<AtomicI64>,
		app: &Arc<App>,
		limits: Limits,
	) -> Kernel {
		let time = Arc::clone(clock);
		let kernel = Kernel::with(
			db.clone(),
			Events::new(0),
			limits,
			Arc::new(move || time.load(Ordering::Acquire)),
		);
		let playbook = |title: &str, class| Playbook::new(title, class, Fake(Arc::clone(app)));

		ok(kernel.register(SERVICE, "fix", playbook("Fix", Class::A1).writes("fix")));
		ok(kernel.register(SERVICE, "retry", playbook("Retry", Class::A1).retries()));
		ok(kernel.register(
			SERVICE,
			"remove",
			playbook("Remove", Class::A2).destructive(),
		));
		ok(kernel.register(SERVICE, "tidy", playbook("Tidy", Class::A2)));
		ok(kernel.register(SERVICE, "drop", playbook("Drop", Class::A1).removes()));
		ok(kernel.register(SERVICE, "ask", playbook("Ask", Class::A3)));
		ok(kernel.register(
			SERVICE,
			"replace",
			playbook("Replace", Class::A1).replaces(),
		));
		ok(kernel.register(SERVICE, "escalate", playbook("Escalate", Class::Esc)));
		ok(kernel.register(
			SERVICE,
			"fresh",
			playbook("Fresh", Class::A1).starts_in(super::PlaybookMode::Observe),
		));
		ok(kernel.register(
			SERVICE,
			"hold",
			playbook("Hold", Class::A1)
				.writes("pause")
				.undone_by("resume", false),
		));
		ok(kernel.register(
			SERVICE,
			"cautious",
			playbook("Cautious", Class::A1).starts_in(super::PlaybookMode::Observe),
		));
		ok(kernel.register(
			SERVICE,
			"reviewed",
			playbook("Reviewed", Class::A3)
				.service_only()
				.approved_in_person(),
		));
		ok(kernel.register(SERVICE, "own", playbook("Own", Class::A1).service_only()));
		ok(kernel.register(
			SERVICE,
			"personal",
			playbook("Personal", Class::A3).approved_in_person(),
		));
		ok(kernel.register(
			SERVICE,
			"heed",
			playbook("Heed", Class::A1).approved_in_person(),
		));
		kernel
	}

	pub(super) fn advance(&self, ms: i64) {
		self.clock.fetch_add(ms, Ordering::AcqRel);
	}

	pub(super) async fn propose(&self, playbook: &str, id: &str) -> super::Outcome {
		ok(self
			.kernel
			.propose(SERVICE, proposal(playbook, id), Actor::playbook())
			.await)
	}

	pub(super) async fn status(&self, id: &str) -> Status {
		ok(self.kernel.action(id).await).status
	}

	pub(super) async fn count(&self, sql: &'static str) -> i64 {
		ok(self
			.db
			.read(move |connection| {
				Ok::<i64, DbError>(connection.query_row(sql, [], |row| row.get(0))?)
			})
			.await)
	}
}

pub(super) fn proposal(playbook: &str, id: &str) -> Proposal {
	Proposal::new(
		playbook,
		Target::new("download", id),
		format!("{playbook} {id}"),
	)
}

/// What the fake app says a replacement would replace: one thing of `kind`, with a recycle bin
/// or not.
pub(super) fn replacement(kind: &str, recycle_bin: bool) -> Replacement {
	Replacement {
		summary: Some(format!("Replaces one {kind}")),
		replaces: vec![Replaced {
			kind: kind.to_owned(),
			name: format!("/media/show/episode.{kind}"),
			size: Some(1_000),
		}],
		recycle_bin,
		downgrade: false,
	}
}

pub(super) fn user(role: Role) -> User {
	User {
		id: uuid::Uuid::new_v4(),
		username: "owner".to_owned(),
		role,
	}
}

pub(super) fn session(role: Role) -> Session {
	Session {
		user: user(role),
		id: format!("session-{}", uuid::Uuid::new_v4()),
	}
}

pub(super) fn token(scopes: &[Scope]) -> TokenGrant {
	token_of(user(Role::Admin), scopes)
}

/// A token `owner` made for no agent but itself.
pub(super) fn token_of(owner: User, scopes: &[Scope]) -> TokenGrant {
	let id = format!("tok{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);

	agent_token(&format!("token:{id}"), &id, owner, scopes)
}

/// A token `owner` made for the agent `agent`: every token of one agent is one principal.
pub(super) fn agent_token(agent: &str, id: &str, owner: User, scopes: &[Scope]) -> TokenGrant {
	TokenGrant {
		id: id.to_owned(),
		name: "agent".to_owned(),
		scopes: scopes
			.iter()
			.fold(Scopes::empty(), |scopes, scope| scopes.with(*scope)),
		created_by: owner,
		agent: agent.to_owned(),
	}
}
