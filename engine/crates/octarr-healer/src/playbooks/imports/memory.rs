//! An arr in memory, for the tests and for the end-to-end suite's rehearsal: it imports, releases
//! and searches as the real one does, spends the permit it is lent as a tentacle would, and can
//! be told to misreport how a command ended.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use octarr_core::actions::WritePermit;
use octarr_core::service::BoxFuture;
use octarr_tentacles::sonarr::{ImportFile, ImportMode, operation, target};

use super::arr::{ArrError, Arrs, CommandState, FileId, ImportArr, OfferedFile, QueueNow};

/// What the arr in memory holds.
#[derive(Debug, Default)]
#[expect(
	clippy::struct_excessive_bools,
	reason = "Each switch is one way a test makes the arr misbehave, set on its own"
)]
pub struct State {
	/// Each episode of every series and its file.
	pub episodes: BTreeMap<i64, Option<FileId>>,
	/// The queue rows of each download.
	pub queue: BTreeMap<String, Vec<i64>>,
	/// An older copy of the queue, which the kept read gives in its place: as a cache that
	/// has not caught up.
	pub queue_kept: Option<BTreeMap<String, Vec<i64>>>,
	/// Reading the queue now sees it shift while paging.
	pub queue_shifts: bool,
	/// What each download offers for import.
	pub offered: BTreeMap<String, Vec<OfferedFile>>,
	/// How each command ended, by id less one.
	pub commands: Vec<CommandState>,
	/// Every import, with its mode.
	pub imports: Vec<(Vec<ImportFile>, ImportMode)>,
	/// Every release: the download, the row and whether it was blocklisted.
	pub released: Vec<(String, i64, bool)>,
	/// Every episode searched.
	pub searched: Vec<i64>,
	/// Every series refreshed.
	pub refreshed: Vec<i64>,
	/// Imports report a failure even though the files land.
	pub imports_report_failure: bool,
	/// Imports report success even though no file lands.
	pub imports_land_nothing: bool,
	/// The id of the last file an import made.
	pub next_file: FileId,
	/// Asking how a command stands fails, as an arr that is restarting answers.
	pub commands_unreadable: bool,
	/// Why an import would copy rather than link; `None` links.
	pub copies: Option<String>,
	/// What the parser makes of each file name: the series and its episodes.
	pub parsed: BTreeMap<String, (i64, Vec<i64>)>,
	/// The files each check of hardlinks was asked about.
	pub link_checks: Vec<Vec<String>>,
	/// How many times the episodes' files were read.
	pub episode_reads: u32,
	/// Another import puts a file on an episode right after that read: as one that lands
	/// between the last check and the call.
	pub install_after: Option<(u32, i64, FileId)>,
	/// An episode leaves the series right after that read.
	pub remove_after: Option<(u32, i64)>,
	/// Searches end in a failure.
	pub searches_fail: bool,
	/// Refreshes keep running until told otherwise.
	pub refreshes_wait: bool,
}

/// One arr instance in memory.
#[derive(Debug)]
pub struct MemoryArr {
	instance: String,
	state: Mutex<State>,
}

impl MemoryArr {
	/// The instance called `instance`, holding `state`.
	#[must_use]
	pub fn new(instance: &str, state: State) -> Arc<Self> {
		Arc::new(Self {
			instance: instance.to_owned(),
			state: Mutex::new(state),
		})
	}

	/// What it holds now.
	pub fn state(&self) -> MutexGuard<'_, State> {
		self.state.lock().unwrap_or_else(PoisonError::into_inner)
	}

	fn spend(
		&self,
		permit: &WritePermit,
		operation: &str,
		(kind, id): (&str, &str),
	) -> Result<(), ArrError> {
		permit
			.take(operation, &self.instance, (kind, id))
			.map(drop)
			.map_err(|refusal| ArrError::not_sent(refusal.as_str()))
	}

	fn command(state: &mut State, ended: CommandState) -> i64 {
		state.commands.push(ended);
		i64::try_from(state.commands.len()).unwrap_or(i64::MAX)
	}
}

impl ImportArr for MemoryArr {
	fn episode_files(
		&self,
		_series: i64,
	) -> BoxFuture<'_, Result<BTreeMap<i64, Option<FileId>>, ArrError>> {
		Box::pin(async move {
			let mut state = self.state();
			let read = state.episodes.clone();
			state.episode_reads += 1;

			if let Some((after, episode, file)) = state.install_after
				&& state.episode_reads >= after
			{
				state.episodes.insert(episode, Some(file));
				state.install_after = None;
			}

			if let Some((after, episode)) = state.remove_after
				&& state.episode_reads >= after
			{
				state.episodes.remove(&episode);
				state.remove_after = None;
			}

			Ok(read)
		})
	}

	fn queue_rows<'a>(&'a self, download: &'a str) -> BoxFuture<'a, Result<Vec<i64>, ArrError>> {
		Box::pin(async move {
			let state = self.state();
			let queue = state.queue_kept.as_ref().unwrap_or(&state.queue);

			Ok(queue.get(download).cloned().unwrap_or_default())
		})
	}

	fn queue_now<'a>(&'a self, download: &'a str) -> BoxFuture<'a, Result<QueueNow, ArrError>> {
		Box::pin(async move {
			let state = self.state();

			Ok(QueueNow {
				rows: state.queue.get(download).cloned().unwrap_or_default(),
				shift_seen: state.queue_shifts,
			})
		})
	}

	fn offered<'a>(
		&'a self,
		download: &'a str,
	) -> BoxFuture<'a, Result<Vec<OfferedFile>, ArrError>> {
		Box::pin(async move {
			Ok(self
				.state()
				.offered
				.get(download)
				.cloned()
				.unwrap_or_default())
		})
	}

	fn command(&self, id: i64) -> BoxFuture<'_, Result<CommandState, ArrError>> {
		Box::pin(async move {
			if self.state().commands_unreadable {
				return Err(ArrError::new("the arr did not answer"));
			}

			usize::try_from(id - 1)
				.ok()
				.and_then(|at| self.state().commands.get(at).copied())
				.ok_or_else(|| ArrError::new("the arr does not know the command"))
		})
	}

	fn import<'a>(
		&'a self,
		permit: &'a WritePermit,
		download: &'a str,
		files: &'a [ImportFile],
		mode: ImportMode,
	) -> BoxFuture<'a, Result<i64, ArrError>> {
		Box::pin(async move {
			self.spend(
				permit,
				operation::MANUAL_IMPORT,
				(target::DOWNLOAD, download),
			)?;
			let mut state = self.state();
			state.imports.push((files.to_vec(), mode));

			if !state.imports_land_nothing {
				for episode in files.iter().flat_map(|file| &file.episode_ids) {
					state.next_file += 1;
					let file = state.next_file + 1000;
					state.episodes.insert(*episode, Some(file));
				}
			}

			let ended = if state.imports_report_failure {
				CommandState::Failed
			} else {
				CommandState::Completed
			};

			Ok(Self::command(&mut state, ended))
		})
	}

	fn release<'a>(
		&'a self,
		permit: &'a WritePermit,
		download: &'a str,
		queue: i64,
		blocklist: bool,
	) -> BoxFuture<'a, Result<(), ArrError>> {
		Box::pin(async move {
			self.spend(permit, operation::RELEASE, (target::DOWNLOAD, download))?;
			let mut state = self.state();

			if let Some(rows) = state.queue.get_mut(download) {
				rows.retain(|row| *row != queue);
			}
			state.released.push((download.to_owned(), queue, blocklist));
			Ok(())
		})
	}

	fn search<'a>(
		&'a self,
		permit: &'a WritePermit,
		episode: i64,
	) -> BoxFuture<'a, Result<i64, ArrError>> {
		Box::pin(async move {
			self.spend(
				permit,
				operation::SEARCH,
				(target::EPISODE, &episode.to_string()),
			)?;
			let mut state = self.state();
			state.searched.push(episode);
			let ended = if state.searches_fail {
				CommandState::Failed
			} else {
				CommandState::Waiting
			};
			Ok(Self::command(&mut state, ended))
		})
	}

	fn refresh<'a>(
		&'a self,
		permit: &'a WritePermit,
		series: i64,
	) -> BoxFuture<'a, Result<i64, ArrError>> {
		Box::pin(async move {
			self.spend(
				permit,
				operation::REFRESH,
				(target::SERIES, &series.to_string()),
			)?;
			let mut state = self.state();
			state.refreshed.push(series);
			let ended = if state.refreshes_wait {
				CommandState::Waiting
			} else {
				CommandState::Completed
			};
			Ok(Self::command(&mut state, ended))
		})
	}

	fn hardlink_refusal<'a>(
		&'a self,
		paths: &'a [String],
		_series: i64,
	) -> BoxFuture<'a, Result<Option<String>, ArrError>> {
		Box::pin(async move {
			let mut state = self.state();
			state.link_checks.push(paths.to_vec());
			Ok(state.copies.clone())
		})
	}

	fn parsed<'a>(
		&'a self,
		name: &'a str,
	) -> BoxFuture<'a, Result<Option<super::arr::Parsed>, ArrError>> {
		Box::pin(async move { Ok(self.state().parsed.get(name).cloned()) })
	}
}

/// One arr in memory as the only instance.
#[derive(Debug, Clone)]
pub struct MemoryArrs(pub Arc<MemoryArr>);

impl Arrs for MemoryArrs {
	fn arr(&self, name: &str) -> Option<Arc<dyn ImportArr>> {
		(name == self.0.instance).then(|| Arc::clone(&self.0) as Arc<dyn ImportArr>)
	}
}
