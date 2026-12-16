//! The conformance suite of the download-client trait.
//!
//! [`run`] takes any adapter and a [`Fixture`] that can put its client into the states the suite
//! needs, and checks that the adapter keeps the trait's contract: states are named in octarr's
//! words, each action changes its one transfer and no other, and what the client cannot do is
//! refused before anything is sent.
//!
//! The suite knows nothing about any client. An adapter runs it against its mock in `cargo test`,
//! and can run it against a real client by writing a second fixture. A fixture that cannot make a
//! state (a real client cannot be told to lose its files) returns `None`, and the suite marks the
//! checks that need it as skipped.
//!
//! A run against a real client says so in its [`Options`]. The states no client reaches without
//! peers, and the one check whose transfer cannot be made through the trait, are then left out
//! by the suite itself, each by name and with the reason, so a fixture that fails to make one of
//! the others cannot pass for one that was never meant to.

use std::fmt;
use std::time::Duration;

use octarr_core::actions::WritePermit;
use tokio::time::sleep;

use super::{
	AddOptions, Added, Capabilities, DownloadClient, QueueMove, Transfer, TransferId, TransferState,
};
use crate::http::Error;
use crate::{BoxFuture, Instant};

/// Puts a client into the states the suite needs. Written once per client, beside the tests of
/// its adapter.
pub trait Fixture: Send + Sync {
	/// Makes one new transfer that is in `state` and returns its id, or `None` when this fixture
	/// cannot make that state.
	fn transfer_in(&self, state: TransferState) -> BoxFuture<'_, Option<TransferId>>;

	/// An id of the client's form that no transfer has.
	fn absent_id(&self) -> TransferId;

	/// A magnet link the client can add, if it adds magnet links.
	fn magnet(&self) -> Option<String>;

	/// A torrent file the client can add, if it adds torrent files.
	fn torrent_file(&self) -> Option<Vec<u8>>;

	/// An NZB file the client can add, if it adds NZB files.
	fn nzb(&self) -> Option<Vec<u8>>;

	/// A category that exists in the client, if it has categories.
	fn category(&self) -> Option<String>;

	/// Makes one new transfer in `category` that also carries what the client keeps on a
	/// transfer beside its category: qBittorrent's tags, or the further labels of a client
	/// where a label stands in for the category. Returns its id, or `None` when this fixture
	/// cannot make one.
	fn transfer_with_labels<'a>(&'a self, category: &'a str) -> BoxFuture<'a, Option<TransferId>>;

	/// Whether everything [`Fixture::transfer_with_labels`] put on the transfer beside its
	/// category is still on it, or `None` when this fixture cannot tell.
	fn labels_kept<'a>(&'a self, id: &'a TransferId) -> BoxFuture<'a, Option<bool>>;

	/// Whether the data of a removed transfer is still on disk, or `None` when this fixture
	/// cannot tell.
	fn data_kept<'a>(&'a self, id: &'a TransferId) -> BoxFuture<'a, Option<bool>>;

	/// How many requests that change something the client has been sent so far, whether it
	/// carried them out or not, or `None` when this fixture cannot see them. The suite counts
	/// around each action the client cannot do: an error alone does not show that nothing was
	/// sent.
	fn writes_seen(&self) -> Option<u64>;
}

/// Which checks a run includes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Scope {
	/// Every check. For a mock, which can be put into any state.
	#[default]
	Everything,
	/// The checks a real client can be brought to with no peer to download from. The others are
	/// reported as skipped, by name.
	RealClient,
}

impl Scope {
	/// The names of the checks a run of this scope leaves out.
	#[must_use]
	pub fn left_out(self) -> Vec<&'static str> {
		match self {
			Self::Everything => Vec::new(),
			Self::RealClient => STATES
				.iter()
				.filter(|(_, _, without_peers)| without_peers.is_err())
				.map(|(_, name, _)| *name)
				.chain([CLEAR_CATEGORY])
				.collect(),
		}
	}
}

/// How patient the suite is, and how much it checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
	/// The deadline of each call to the adapter.
	pub call_timeout: Duration,
	/// How long a change may take to show in the list.
	pub settle: Duration,
	/// How long to wait between two looks at the list.
	pub poll: Duration,
	/// Which checks the run includes.
	pub scope: Scope,
}

impl Default for Options {
	fn default() -> Self {
		Self {
			call_timeout: Duration::from_secs(10),
			settle: Duration::from_secs(30),
			poll: Duration::from_millis(500),
			scope: Scope::Everything,
		}
	}
}

impl Options {
	/// Options for a run against a real client: only what such a client can be brought to, and
	/// more time for it, because a real client checks files and writes to a disk.
	#[must_use]
	pub fn real_client() -> Self {
		Self {
			call_timeout: Duration::from_secs(20),
			settle: Duration::from_secs(90),
			poll: Duration::from_millis(500),
			scope: Scope::RealClient,
		}
	}
}

/// How one check ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
	/// The adapter did what the trait asks.
	Passed,
	/// The check did not run, with the reason: the fixture cannot make a state it needs, or the
	/// scope of the run leaves the check out.
	Skipped(String),
	/// The adapter broke the contract, with what was seen.
	Failed(String),
}

/// One check of the suite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
	/// What was checked.
	pub name: &'static str,
	/// How it ended.
	pub verdict: Verdict,
}

/// Every check of one run.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Report {
	/// The checks, in the order they ran.
	pub checks: Vec<Check>,
}

impl Report {
	/// The checks that failed.
	#[must_use]
	pub fn failures(&self) -> Vec<&Check> {
		self.with(|verdict| matches!(verdict, Verdict::Failed(_)))
	}

	/// The checks that could not run.
	#[must_use]
	pub fn skipped(&self) -> Vec<&Check> {
		self.with(|verdict| matches!(verdict, Verdict::Skipped(_)))
	}

	/// The checks that passed.
	#[must_use]
	pub fn passed(&self) -> Vec<&Check> {
		self.with(|verdict| matches!(verdict, Verdict::Passed))
	}

	fn with(&self, keep: impl Fn(&Verdict) -> bool) -> Vec<&Check> {
		self.checks
			.iter()
			.filter(|check| keep(&check.verdict))
			.collect()
	}
}

impl fmt::Display for Report {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		for check in &self.checks {
			match &check.verdict {
				Verdict::Passed => writeln!(f, "passed   {}", check.name)?,
				Verdict::Skipped(why) => writeln!(f, "skipped  {}: {why}", check.name)?,
				Verdict::Failed(what) => writeln!(f, "FAILED   {}: {what}", check.name)?,
			}
		}

		Ok(())
	}
}

/// Why a check stopped before it passed.
enum Stop {
	Skip(String),
	Fail(String),
}

impl From<Error> for Stop {
	fn from(error: Error) -> Self {
		Self::Fail(format!("a call failed: {error}"))
	}
}

type Outcome = Result<(), Stop>;

fn fail<T>(what: impl Into<String>) -> Result<T, Stop> {
	Err(Stop::Fail(what.into()))
}

fn ensure(holds: bool, what: impl FnOnce() -> String) -> Outcome {
	if holds {
		Ok(())
	} else {
		Err(Stop::Fail(what()))
	}
}

/// The name of the check that a cleared category leaves none, or is refused.
const CLEAR_CATEGORY: &str = "clearing a category beside other labels leaves none or is refused";

/// Why a run against a real client leaves [`CLEAR_CATEGORY`] out.
const CLEAR_CATEGORY_NEEDS: &str = "a label beside a category is put on a transfer through the client's own interface, and the fixture of a real client has the trait alone";

/// Every state of the trait's vocabulary, with the name of its check, and whether a real client
/// can be brought to it with no peer to download from: if not, why not.
const STATES: [(TransferState, &str, Result<(), &str>); 11] = [
	(
		TransferState::Queued,
		"a queued transfer reads as queued",
		Err("it takes a queue that is full, which would hold back every other transfer of the run"),
	),
	(
		TransferState::Metadata,
		"a transfer fetching metadata reads as metadata",
		Ok(()),
	),
	(
		TransferState::Downloading,
		"a downloading transfer reads as downloading",
		Err("nothing downloads without a peer to download from"),
	),
	(
		TransferState::Stalled,
		"a stalled transfer reads as stalled",
		Ok(()),
	),
	(
		TransferState::Checking,
		"a transfer being checked reads as checking",
		Err("the check of a file small enough for a test is over before it can be seen"),
	),
	(
		TransferState::Moving,
		"a transfer being moved reads as moving",
		Err("the move of a file small enough for a test is over before it can be seen"),
	),
	(
		TransferState::Paused,
		"a paused transfer reads as paused",
		Ok(()),
	),
	(
		TransferState::Seeding,
		"a seeding transfer reads as seeding",
		Ok(()),
	),
	(
		TransferState::Completed,
		"a finished and stopped transfer reads as completed",
		Ok(()),
	),
	(
		TransferState::Error,
		"a transfer with an error reads as error",
		Err("a client cannot be told to fail"),
	),
	(
		TransferState::MissingFiles,
		"a transfer without its files reads as missing_files",
		Err("a client notices lost files in its own time, not when a test needs it to"),
	),
];

/// Runs every check against `client` and reports how each ended. It never panics: an adapter that
/// fails a call fails that check.
///
/// The suite adds, changes and removes transfers, so the client behind the adapter must be a mock
/// or a client set aside for tests.
pub async fn run(
	client: &dyn DownloadClient,
	fixture: &dyn Fixture,
	permit: &WritePermit,
	options: Options,
) -> Report {
	let suite = Suite {
		client,
		fixture,
		permit,
		options,
	};
	let mut checks = Vec::new();
	let mut add = |name, outcome: Outcome| {
		let verdict = match outcome {
			Ok(()) => Verdict::Passed,
			Err(Stop::Skip(why)) => Verdict::Skipped(why),
			Err(Stop::Fail(what)) => Verdict::Failed(what),
		};
		checks.push(Check { name, verdict });
	};

	add(
		"capabilities read the same twice",
		suite.capabilities().await,
	);
	add(
		"status describes a client that answers",
		suite.status().await,
	);

	for (state, name, without_peers) in STATES {
		match (options.scope, without_peers) {
			(Scope::RealClient, Err(why)) => add(
				name,
				Err(Stop::Skip(format!(
					"left out of a run against a real client: {why}"
				))),
			),
			_ => add(name, suite.reads_state(state).await),
		}
	}

	add("the list is sound", suite.list_is_sound().await);
	add("detail agrees with the list", suite.detail().await);
	add(
		"detail of a transfer the client does not have is an error",
		suite.detail_of_absent().await,
	);
	add("pause stops one transfer and no other", suite.pause().await);
	add("resume starts a paused transfer", suite.resume().await);
	add(
		"pause of a seeding transfer leaves it completed",
		suite.pause_seeding().await,
	);
	add("recheck is accepted", suite.recheck().await);
	add(
		"force start follows the capability",
		suite.force_start().await,
	);
	add("reorder follows the capability", suite.reorder().await);
	add(
		"set category follows the capability",
		suite.set_category().await,
	);
	add(
		CLEAR_CATEGORY,
		match options.scope {
			Scope::RealClient => Err(Stop::Skip(format!(
				"left out of a run against a real client: {CLEAR_CATEGORY_NEEDS}"
			))),
			Scope::Everything => suite.clear_category().await,
		},
	);
	add(
		"add by magnet follows the capability",
		suite.add_magnet().await,
	);
	add(
		"add by torrent file follows the capability",
		suite.add_torrent_file().await,
	);
	add("add by NZB follows the capability", suite.add_nzb().await);
	add(
		"remove keeping data removes the transfer only",
		suite.remove(false).await,
	);
	add(
		"remove with data removes the transfer and its data",
		suite.remove(true).await,
	);

	Report { checks }
}

struct Suite<'a> {
	client: &'a dyn DownloadClient,
	fixture: &'a dyn Fixture,
	permit: &'a WritePermit,
	options: Options,
}

impl Suite<'_> {
	fn deadline(&self) -> Instant {
		Instant::now() + self.options.call_timeout
	}

	async fn caps(&self) -> Result<Capabilities, Stop> {
		Ok(self.client.capabilities(self.deadline()).await?)
	}

	/// A new transfer in `state`, or a skip when the fixture cannot make one.
	async fn seed(&self, state: TransferState) -> Result<TransferId, Stop> {
		match self.fixture.transfer_in(state).await {
			Some(id) => Ok(id),
			None => Err(Stop::Skip(format!(
				"the fixture cannot make a transfer that is {state:?}"
			))),
		}
	}

	/// A new transfer in the first of `states` the fixture can make.
	async fn seed_any(&self, states: &[TransferState]) -> Result<TransferId, Stop> {
		for state in states {
			if let Some(id) = self.fixture.transfer_in(*state).await {
				return Ok(id);
			}
		}

		Err(Stop::Skip(format!(
			"the fixture cannot make a transfer that is any of {states:?}"
		)))
	}

	async fn find(&self, id: &TransferId) -> Result<Option<Transfer>, Stop> {
		let list = self.client.list(self.deadline()).await?;

		Ok(list.into_iter().find(|transfer| &transfer.id == id))
	}

	/// Looks at the list until `holds` is true of the transfer `id` (`None` when it is not
	/// listed), and fails with `what` when the settle time passes first.
	async fn until(
		&self,
		id: &TransferId,
		what: &str,
		holds: impl Fn(Option<&Transfer>) -> bool,
	) -> Result<Option<Transfer>, Stop> {
		let give_up = Instant::now() + self.options.settle;

		loop {
			let found = self.find(id).await?;

			if holds(found.as_ref()) {
				return Ok(found);
			}

			if Instant::now() >= give_up {
				let seen = found.map_or_else(
					|| "it is not listed".to_owned(),
					|transfer| format!("it is {:?} ({})", transfer.state, transfer.raw_state),
				);
				return fail(format!("{what}: after {:?} {seen}", self.options.settle));
			}

			sleep(self.options.poll).await;
		}
	}

	/// Checks that an action the client cannot do was refused before anything was sent: by the
	/// error, and by the writes the fixture saw before and after where it can see them.
	fn refused<T>(&self, before: Option<u64>, result: Result<T, Error>, action: &str) -> Outcome {
		if let (Some(before), Some(after)) = (before, self.fixture.writes_seen())
			&& after != before
		{
			return fail(format!(
				"{action} without the capability sent {} write(s)",
				after.saturating_sub(before)
			));
		}

		match result {
			Err(Error::Unsupported(_)) => Ok(()),
			Err(error) => fail(format!(
				"{action} without the capability failed with {error}"
			)),
			Ok(_) => fail(format!("{action} without the capability was sent")),
		}
	}

	async fn capabilities(&self) -> Outcome {
		let first = self.caps().await?;
		let second = self.caps().await?;

		ensure(first == second, || format!("{first:?} then {second:?}"))
	}

	async fn status(&self) -> Outcome {
		let status = self.client.status(self.deadline()).await;

		ensure(status.reachable, || {
			format!("the client reads as unreachable: {:?}", status.error)
		})?;
		ensure(status.error.is_none(), || {
			format!("a reachable client has an error: {status:?}")
		})?;
		ensure(&status.client == self.client.id(), || {
			"the status names another client".to_owned()
		})?;
		ensure(
			status
				.version
				.as_deref()
				.is_some_and(|version| !version.is_empty()),
			|| "the status has no version".to_owned(),
		)
	}

	async fn reads_state(&self, state: TransferState) -> Outcome {
		let id = self.seed(state).await?;

		self.until(
			&id,
			"the transfer never read as the state it is in",
			|found| found.is_some_and(|transfer| transfer.state == state),
		)
		.await?;

		Ok(())
	}

	async fn list_is_sound(&self) -> Outcome {
		self.seed_any(&[TransferState::Downloading, TransferState::Paused])
			.await?;
		let list = self.client.list(self.deadline()).await?;
		let mut ids: Vec<&TransferId> = list.iter().map(|transfer| &transfer.id).collect();
		ids.sort();
		ids.dedup();

		ensure(ids.len() == list.len(), || {
			"one id is listed twice".to_owned()
		})?;

		for transfer in &list {
			let named = || format!("transfer {}", transfer.id);

			ensure(&transfer.client == self.client.id(), || {
				format!("{} names another client", named())
			})?;
			ensure(!transfer.id.as_str().is_empty(), || {
				"a transfer has no id".to_owned()
			})?;
			ensure(!transfer.raw_state.is_empty(), || {
				format!("{} has no raw state", named())
			})?;
			ensure((0.0..=1.0).contains(&transfer.progress), || {
				format!("{} has progress {}", named(), transfer.progress)
			})?;
			ensure(transfer.ratio.is_none_or(|ratio| ratio >= 0.0), || {
				format!("{} has ratio {:?}", named(), transfer.ratio)
			})?;
			ensure(transfer.queue_position != Some(0), || {
				format!("{} has queue position 0: positions count from 1", named())
			})?;
		}

		Ok(())
	}

	async fn detail(&self) -> Outcome {
		let id = self
			.seed_any(&[TransferState::Downloading, TransferState::Paused])
			.await?;
		let listed = self
			.until(&id, "the new transfer never showed", |found| {
				found.is_some()
			})
			.await?;
		let detail = self.client.detail(&id, self.deadline()).await?;

		ensure(detail.transfer.id == id, || {
			format!("asked for {id} and got {}", detail.transfer.id)
		})?;
		ensure(
			listed.is_some_and(|listed| listed.name == detail.transfer.name),
			|| "the detail and the list disagree on the name".to_owned(),
		)?;

		for file in &detail.files {
			ensure((0.0..=1.0).contains(&file.progress), || {
				format!("file {} has progress {}", file.index, file.progress)
			})?;
		}

		Ok(())
	}

	async fn detail_of_absent(&self) -> Outcome {
		let id = self.fixture.absent_id();

		match self.client.detail(&id, self.deadline()).await {
			Err(Error::Status { code: 404, .. }) => Ok(()),
			Err(error) => fail(format!("expected a 404 status and got {error}")),
			Ok(_) => fail("a transfer the client does not have was described"),
		}
	}

	async fn pause(&self) -> Outcome {
		let states = [
			TransferState::Downloading,
			TransferState::Stalled,
			TransferState::Queued,
		];
		let id = self.seed_any(&states).await?;
		let other = self.seed_any(&states).await?;
		let before = self
			.until(&other, "the second transfer never showed", |found| {
				found.is_some()
			})
			.await?;

		self.client.pause(self.permit, &id, self.deadline()).await?;
		self.until(&id, "the paused transfer never read as paused", |found| {
			found.is_some_and(|transfer| transfer.state == TransferState::Paused)
		})
		.await?;
		let after = self.find(&other).await?;

		ensure(
			before.as_ref().map(|t| (t.state, &t.raw_state))
				== after.as_ref().map(|t| (t.state, &t.raw_state)),
			|| "pausing one transfer changed another".to_owned(),
		)
	}

	async fn resume(&self) -> Outcome {
		let id = self.seed(TransferState::Paused).await?;

		self.client
			.resume(self.permit, &id, self.deadline())
			.await?;
		self.until(&id, "the resumed transfer still reads as paused", |found| {
			found.is_some_and(|transfer| transfer.state != TransferState::Paused)
		})
		.await?;

		Ok(())
	}

	async fn pause_seeding(&self) -> Outcome {
		let id = self.seed(TransferState::Seeding).await?;

		self.client.pause(self.permit, &id, self.deadline()).await?;
		self.until(
			&id,
			"the paused seeding transfer never read as completed",
			|found| found.is_some_and(|transfer| transfer.state == TransferState::Completed),
		)
		.await?;

		Ok(())
	}

	async fn recheck(&self) -> Outcome {
		let id = self
			.seed_any(&[TransferState::Completed, TransferState::Paused])
			.await?;

		self.client
			.recheck(self.permit, &id, self.deadline())
			.await?;
		self.until(&id, "the transfer was lost by the recheck", |found| {
			found.is_some()
		})
		.await?;

		Ok(())
	}

	async fn force_start(&self) -> Outcome {
		let id = self
			.seed_any(&[TransferState::Queued, TransferState::Paused])
			.await?;

		if !self.caps().await?.force_start {
			let before = self.fixture.writes_seen();
			let result = self
				.client
				.force_start(self.permit, &id, true, self.deadline())
				.await;
			return self.refused(before, result, "force start");
		}

		self.client
			.force_start(self.permit, &id, true, self.deadline())
			.await?;
		self.until(&id, "the transfer never read as forced", |found| {
			found.is_some_and(|transfer| transfer.forced == Some(true))
		})
		.await?;
		self.client
			.force_start(self.permit, &id, false, self.deadline())
			.await?;
		self.until(&id, "the transfer still reads as forced", |found| {
			found.is_some_and(|transfer| transfer.forced == Some(false))
		})
		.await?;

		Ok(())
	}

	async fn reorder(&self) -> Outcome {
		let states = [
			TransferState::Queued,
			TransferState::Downloading,
			TransferState::Stalled,
		];
		let first = self.seed_any(&states).await?;
		let second = self.seed_any(&states).await?;

		if !self.caps().await?.reorder {
			let before = self.fixture.writes_seen();
			let result = self
				.client
				.reorder(self.permit, &second, QueueMove::Top, self.deadline())
				.await;
			return self.refused(before, result, "reorder");
		}

		let position = |list: &[Transfer], id: &TransferId| {
			list.iter()
				.find(|transfer| &transfer.id == id)
				.and_then(|t| t.queue_position)
		};

		for (to, ahead) in [(QueueMove::Top, true), (QueueMove::Bottom, false)] {
			self.client
				.reorder(self.permit, &second, to, self.deadline())
				.await?;
			let give_up = Instant::now() + self.options.settle;

			loop {
				let list = self.client.list(self.deadline()).await?;
				let (moved, still) = (position(&list, &second), position(&list, &first));

				if moved.is_some() && still.is_some() && (moved < still) == ahead {
					break;
				}

				if Instant::now() >= give_up {
					return fail(format!(
						"after a move to {to:?} the moved transfer is at {moved:?} and the other at {still:?}"
					));
				}

				sleep(self.options.poll).await;
			}
		}

		Ok(())
	}

	async fn set_category(&self) -> Outcome {
		let id = self
			.seed_any(&[TransferState::Paused, TransferState::Downloading])
			.await?;

		if !self.caps().await?.categories {
			let before = self.fixture.writes_seen();
			let result = self
				.client
				.set_category(self.permit, &id, "any", self.deadline())
				.await;
			return self.refused(before, result, "set category");
		}

		let Some(category) = self.fixture.category() else {
			return Err(Stop::Skip("the fixture has no category".to_owned()));
		};

		self.client
			.set_category(self.permit, &id, &category, self.deadline())
			.await?;
		self.until(&id, "the category never showed", |found| {
			found.is_some_and(|transfer| transfer.category.as_deref() == Some(&category))
		})
		.await?;
		self.client
			.set_category(self.permit, &id, "", self.deadline())
			.await?;
		self.until(&id, "the category was never cleared", |found| {
			found.is_some_and(|transfer| transfer.category.is_none())
		})
		.await?;

		Ok(())
	}

	/// Checks the two answers a client may give when the category of a transfer that carries
	/// more beside it is cleared: no category afterwards, or a refusal that sent no write. Either
	/// way what the transfer carries beside the category is still on it.
	///
	/// A fixture that cannot see what it would take to tell is a skip: nothing was verified.
	async fn clear_category(&self) -> Outcome {
		if !self.caps().await?.categories {
			return Err(Stop::Skip("the client has no categories".to_owned()));
		}

		let Some(category) = self.fixture.category() else {
			return Err(Stop::Skip("the fixture has no category".to_owned()));
		};
		let Some(id) = self.fixture.transfer_with_labels(&category).await else {
			return Err(Stop::Skip(
				"the fixture has no transfer with labels beside its category".to_owned(),
			));
		};
		let in_category = |found: Option<&Transfer>| {
			found.is_some_and(|transfer| transfer.category.as_deref() == Some(&category))
		};

		self.until(&id, "the category never showed", in_category)
			.await?;
		let before = self.fixture.writes_seen();
		let cleared = self
			.client
			.set_category(self.permit, &id, "", self.deadline())
			.await;

		match (cleared, before, self.fixture.writes_seen()) {
			(Ok(()), ..) => {
				self.until(&id, "the category was never cleared", |found| {
					found.is_some_and(|transfer| transfer.category.is_none())
				})
				.await?;
			}
			(Err(Error::Unsupported(_)), Some(before), Some(after)) => {
				ensure(after == before, || {
					format!(
						"the refused clearing sent {} write(s)",
						after.saturating_sub(before)
					)
				})?;
				self.until(
					&id,
					"the refused clearing changed the category",
					in_category,
				)
				.await?;
			}
			(Err(Error::Unsupported(_)), ..) => {
				return Err(Stop::Skip(
					"the fixture cannot see whether the refused clearing sent a write".to_owned(),
				));
			}
			(Err(error), ..) => return Err(error.into()),
		}

		match self.fixture.labels_kept(&id).await {
			Some(true) => Ok(()),
			Some(false) => fail("clearing the category took the other labels with it"),
			None => Err(Stop::Skip(
				"the fixture cannot see whether the other labels stayed".to_owned(),
			)),
		}
	}

	/// Checks that a transfer that was added shows in the list.
	async fn shows(&self, added: Added, known_before: &[Transfer]) -> Outcome {
		let give_up = Instant::now() + self.options.settle;

		loop {
			let list = self.client.list(self.deadline()).await?;
			let shows = match &added.id {
				Some(id) => list.iter().any(|transfer| &transfer.id == id),
				None => list.len() > known_before.len(),
			};

			if shows {
				return Ok(());
			}

			if Instant::now() >= give_up {
				return fail(format!("the added transfer ({:?}) never showed", added.id));
			}

			sleep(self.options.poll).await;
		}
	}

	async fn add_magnet(&self) -> Outcome {
		let options = AddOptions {
			paused: Some(true),
			..AddOptions::default()
		};

		if !self.caps().await?.add_magnet {
			let before = self.fixture.writes_seen();
			let result = self
				.client
				.add_magnet(
					self.permit,
					"magnet:?xt=urn:btih:0",
					&options,
					self.deadline(),
				)
				.await;
			return self.refused(before, result, "add by magnet");
		}

		let Some(magnet) = self.fixture.magnet() else {
			return Err(Stop::Skip("the fixture has no magnet link".to_owned()));
		};
		let before = self.client.list(self.deadline()).await?;
		let added = self
			.client
			.add_magnet(self.permit, &magnet, &options, self.deadline())
			.await?;

		self.shows(added, &before).await
	}

	async fn add_torrent_file(&self) -> Outcome {
		let options = AddOptions {
			paused: Some(true),
			..AddOptions::default()
		};

		if !self.caps().await?.add_torrent_file {
			let before = self.fixture.writes_seen();
			let result = self
				.client
				.add_torrent_file(self.permit, b"d4:infode", &options, self.deadline())
				.await;
			return self.refused(before, result, "add by torrent file");
		}

		let Some(file) = self.fixture.torrent_file() else {
			return Err(Stop::Skip("the fixture has no torrent file".to_owned()));
		};
		let before = self.client.list(self.deadline()).await?;
		let added = self
			.client
			.add_torrent_file(self.permit, &file, &options, self.deadline())
			.await?;

		self.shows(added, &before).await
	}

	async fn add_nzb(&self) -> Outcome {
		let options = AddOptions {
			paused: Some(true),
			..AddOptions::default()
		};

		if !self.caps().await?.add_nzb {
			let before = self.fixture.writes_seen();
			let result = self
				.client
				.add_nzb(self.permit, b"<nzb/>", &options, self.deadline())
				.await;
			return self.refused(before, result, "add by NZB");
		}

		let Some(file) = self.fixture.nzb() else {
			return Err(Stop::Skip("the fixture has no NZB file".to_owned()));
		};
		let before = self.client.list(self.deadline()).await?;
		let added = self
			.client
			.add_nzb(self.permit, &file, &options, self.deadline())
			.await?;

		self.shows(added, &before).await
	}

	async fn remove(&self, with_data: bool) -> Outcome {
		// A finished transfer first: it has data on disk, which is what a fixture of a real client
		// looks at to tell whether the data was kept
		let states = [
			TransferState::Completed,
			TransferState::Paused,
			TransferState::Downloading,
		];
		let id = self.seed_any(&states).await?;
		let other = self.seed_any(&states).await?;
		self.until(&id, "the new transfer never showed", |found| {
			found.is_some()
		})
		.await?;

		if with_data {
			self.client
				.remove_with_data(self.permit, &id, self.deadline())
				.await?;
		} else {
			self.client
				.remove_keeping_data(self.permit, &id, self.deadline())
				.await?;
		}

		self.until(&id, "the removed transfer is still listed", |found| {
			found.is_none()
		})
		.await?;
		ensure(self.find(&other).await?.is_some(), || {
			"removing one transfer removed another".to_owned()
		})?;

		match self.fixture.data_kept(&id).await {
			Some(kept) if kept == with_data => fail(if with_data {
				"the data is still on disk"
			} else {
				"the data was deleted"
			}),
			_ => Ok(()),
		}
	}
}
