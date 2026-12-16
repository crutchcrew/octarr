//! The handlers behind the import playbooks. Each reads the arr right before its one call and
//! reads it back after: an import is done when the episodes have their files, a release when the
//! queue no longer holds the row, a search once the arr took the command, and a refresh once the
//! arr finished it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use octarr_core::actions::{
	Handler, HandlerError, Planned, PreCheck, Replaced, Replacement, Verified, WritePermit,
};
use octarr_core::service::BoxFuture;
use octarr_tentacles::sonarr::{ImportFile, ImportMode};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use sha2::{Digest as _, Sha256};

use super::arr::{Arrs, CommandState, FileId, ImportArr};
use super::review::{hex, replacing_of};
use super::reviews::{ImportRun, Reviews};
use super::verify::{self, Reading};
use super::{IMPORT, IMPORT_EARLY, IMPORT_REVIEWED};

/// One file of an import, as a proposal carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileParams {
	/// The full path, as the arr sees it.
	pub path: String,
	/// The episodes it is.
	pub episodes: Vec<i64>,
	/// The quality, as the arr wrote it for the file.
	#[serde(default)]
	pub quality: Option<Value>,
	/// The languages, as the arr wrote them for the file.
	#[serde(default)]
	pub languages: Option<Value>,
	/// The group that released it.
	#[serde(default)]
	pub release_group: Option<String>,
	/// Whether it replaces a worse file an episode has, or one that failed its check.
	#[serde(default)]
	pub replaces: bool,
	/// The very files it replaces, as the plan found them: another file found there since is
	/// never overwritten.
	#[serde(default)]
	pub replacing: Vec<Replacing>,
}

/// One file of the library an import replaces: the episode's, by the arr's id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Replacing {
	pub episode: i64,
	pub file: FileId,
}

/// What an import playbook's proposal carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportParams {
	/// The arr instance.
	pub app: String,
	/// The series.
	pub series: i64,
	/// The download, by the id the arr's queue gives it.
	pub download: String,
	/// The files and their episodes. Empty for a reviewed import, which takes the mapping the
	/// owner approved.
	#[serde(default)]
	pub files: Vec<FileParams>,
	/// The review whose approved mapping a reviewed import takes.
	#[serde(default)]
	pub review: Option<String>,
	/// The failure causes the plan showed.
	#[serde(default)]
	pub causes: Vec<String>,
}

/// What a release's proposal carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseParams {
	pub app: String,
	pub download: String,
	/// The queue row to take out.
	pub queue: i64,
	/// Whether the release goes on the blocklist.
	pub blocklist: bool,
	/// The episodes it releases, for the record.
	#[serde(default)]
	pub episodes: Vec<i64>,
}

/// What a search's proposal carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchParams {
	pub app: String,
	pub series: i64,
	pub episode: i64,
}

/// What a refresh's proposal carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshParams {
	pub app: String,
	pub series: i64,
}

fn params<T: serde::de::DeserializeOwned>(action: &Planned) -> Result<T, HandlerError> {
	serde_json::from_value(action.params.clone())
		.map_err(|_| HandlerError::not_sent("the action's params are not the playbook's"))
}

fn arr_of(arrs: &dyn Arrs, app: &str) -> Result<Arc<dyn ImportArr>, HandlerError> {
	arrs.arr(app)
		.ok_or_else(|| HandlerError::not_sent("the arr instance is not configured any more"))
}

/// How long a read-back waits for a command, and how often it looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Polling {
	/// How many times it looks.
	pub looks: u32,
	/// How long it waits between two looks.
	pub every: Duration,
}

impl Default for Polling {
	fn default() -> Self {
		Self {
			looks: 30,
			every: Duration::from_secs(2),
		}
	}
}

/// Which import a playbook makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportKind {
	/// The files of a plan the mapper is sure of.
	Mapped,
	/// The finished files of a pack still downloading, linked in place, while `allowed`: the
	/// owner's switch, which no playbook mode overrides.
	Early { allowed: bool },
	/// The mapping the owner approved on a review's page.
	Reviewed,
}

impl ImportKind {
	/// The playbook that makes it.
	#[must_use]
	pub const fn playbook(self) -> &'static str {
		match self {
			Self::Mapped => IMPORT,
			Self::Early { .. } => IMPORT_EARLY,
			Self::Reviewed => IMPORT_REVIEWED,
		}
	}

	const fn mode(self) -> ImportMode {
		match self {
			Self::Early { .. } => ImportMode::Copy,
			Self::Mapped | Self::Reviewed => ImportMode::Auto,
		}
	}
}

/// The digest an import plan the healer made is kept by: its playbook and all its proposal
/// carries, so no other files, download or playbook match it.
#[must_use]
pub fn plan_digest(playbook: &str, params: &ImportParams) -> String {
	let mut hasher = Sha256::new();
	hasher.update(playbook.as_bytes());
	hasher.update([0]);
	hasher.update(serde_json::to_vec(params).unwrap_or_default());

	hex(&hasher.finalize())
}

/// A manual import: of a plan's files, of the finished files of a pack still downloading, or of
/// a mapping the owner reviewed. It imports only what the healer planned or the owner approved:
/// never files a proposal names on its own.
pub struct Import {
	arrs: Arc<dyn Arrs>,
	store: Arc<dyn Reviews>,
	kind: ImportKind,
	polling: Polling,
	/// The command each import started, by its action: gone after a restart, when the episodes
	/// alone decide.
	sent: Mutex<BTreeMap<String, i64>>,
}

/// The files an import brings, or why it brings none.
type Files = Result<Vec<FileParams>, String>;

impl Import {
	/// An import of `kind`, whose plans and reviews are in `store`.
	pub fn new(
		arrs: Arc<dyn Arrs>,
		store: Arc<dyn Reviews>,
		kind: ImportKind,
		polling: Polling,
	) -> Self {
		Self {
			arrs,
			store,
			kind,
			polling,
			sent: Mutex::new(BTreeMap::new()),
		}
	}

	fn sent(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, i64>> {
		self.sent.lock().unwrap_or_else(PoisonError::into_inner)
	}

	/// The files the import brings: a plan the healer made, or the mapping the owner approved for
	/// the very decision that runs it.
	async fn files(&self, action: &Planned, params: &ImportParams) -> Result<Files, HandlerError> {
		let unread = |_| HandlerError::not_sent("the import's plan could not be read");

		if self.kind != ImportKind::Reviewed {
			let planned = params.review.is_none()
				&& self
					.store
					.authorized(&plan_digest(self.kind.playbook(), params))
					.await
					.map_err(unread)?;

			return Ok(if planned {
				Ok(params.files.clone())
			} else {
				Err("The import is not a plan the healer made: nothing is imported.".to_owned())
			});
		}

		let review = match &params.review {
			Some(id) if params.files.is_empty() => self.store.review(id).await.map_err(unread)?,
			_ => None,
		};
		let Some(review) = review else {
			return Ok(Err("The import names no review of the healer's.".to_owned()));
		};
		let draft = &review.draft;

		if (draft.app.as_str(), draft.series, draft.download.as_str())
			!= (params.app.as_str(), params.series, params.download.as_str())
		{
			return Ok(Err(
				"The import is not for the download its review is about.".to_owned(),
			));
		}

		if review.decision.is_none() || review.decision != action.decision {
			return Ok(Err(
				"The mapping is imported only by the decision its review opened.".to_owned(),
			));
		}

		Ok(review
			.approved
			.ok_or_else(|| "The mapping has not been approved on its review page.".to_owned()))
	}

	/// The library files the import may replace, as the plan or the review found them.
	async fn replacing(
		&self,
		action: &Planned,
		params: &ImportParams,
	) -> Result<Vec<Replacing>, HandlerError> {
		if self.kind == ImportKind::Reviewed {
			// What the owner could map over, whatever they choose: the decision shows the same
			// before and after the mapping is approved
			let review = match &params.review {
				Some(id) => self.store.review(id).await.ok().flatten(),
				None => None,
			};
			let Some(review) = review else {
				return Err(HandlerError::not_sent(
					"the import's review could not be read",
				));
			};
			let episodes: Vec<i64> = review
				.draft
				.targets
				.iter()
				.filter(|target| target.replaces)
				.flat_map(|target| target.episodes.clone())
				.collect();

			return Ok(replacing_of(&review.draft, &episodes));
		}

		match self.files(action, params).await? {
			Ok(files) => Ok(files
				.iter()
				.filter(|file| file.replaces)
				.flat_map(|file| file.replacing.clone())
				.collect()),
			Err(why) => Err(HandlerError::not_sent(why)),
		}
	}
}

/// Why `files` may not be imported as they are: two files for one episode, or none at all.
fn unsound(files: &[FileParams]) -> Option<String> {
	if files.is_empty() || files.iter().any(|file| file.episodes.is_empty()) {
		return Some("The import names a file without an episode, or no file.".to_owned());
	}

	let mut seen = BTreeSet::new();

	for episode in files.iter().flat_map(|file| &file.episodes) {
		if !seen.insert(*episode) {
			return Some(format!(
				"Two files are mapped to episode {episode}: nothing is imported."
			));
		}
	}

	None
}

/// The file each episode of `files` has right before the call, as the plan and its checks hold
/// it: none, or the very one a replacement is for. Kept by the action with the files it sends, so
/// a read-back after a restart never takes the file it replaces for the new one.
fn baseline(files: &[FileParams]) -> BTreeMap<i64, Option<FileId>> {
	files
		.iter()
		.flat_map(|file| {
			file.episodes.iter().map(|episode| {
				let replaced = file
					.replacing
					.iter()
					.find(|replacing| file.replaces && replacing.episode == *episode)
					.map(|replacing| replacing.file);
				(*episode, replaced)
			})
		})
		.collect()
}

/// The episode a file of `files` would overwrite though the plan did not mean it to: one that has
/// a file now that is not the very one the plan replaces.
fn overwritten(files: &[FileParams], now: &BTreeMap<i64, Option<FileId>>) -> Option<i64> {
	files.iter().find_map(|file| {
		file.episodes.iter().copied().find(|episode| {
			now.get(episode).copied().flatten().is_some_and(|current| {
				!file.replaces
					|| !file.replacing.contains(&Replacing {
						episode: *episode,
						file: current,
					})
			})
		})
	})
}

impl Handler for Import {
	fn app(&self, action: &Planned) -> Option<String> {
		params::<ImportParams>(action).ok().map(|params| params.app)
	}

	fn replacement<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<Replacement, HandlerError>> {
		Box::pin(async move {
			let params: ImportParams = params(action)?;
			let replacing = self.replacing(action, &params).await?;
			let arr = arr_of(self.arrs.as_ref(), &params.app)?;
			let now = arr.episode_files(params.series).await?;
			let mut replaces = Vec::new();

			for Replacing { episode, file } in &replacing {
				match now.get(episode).copied().flatten() {
					Some(current) if current == *file => replaces.push(Replaced {
						kind: Replaced::LIBRARY_FILE.to_owned(),
						name: format!("The file of episode {episode} (file {file})"),
						size: None,
					}),
					// Another file came since the plan: it may be as good, and is not judged here
					Some(_) => {
						return Err(HandlerError::not_sent(format!(
							"Episode {episode} has another file than the plan found: nothing is replaced."
						)));
					}
					None => {}
				}
			}

			Ok(Replacement {
				summary: (!replaces.is_empty()).then(|| {
					format!(
						"Imports over {} file(s) of the library the plan judged worse.",
						replaces.len()
					)
				}),
				replaces,
				recycle_bin: false,
				downgrade: false,
			})
		})
	}

	fn pre_check<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<PreCheck, HandlerError>> {
		Box::pin(async move {
			let params: ImportParams = params(action)?;
			let files = match self.files(action, &params).await? {
				Ok(files) => files,
				Err(why) => return Ok(PreCheck::Refuse(why)),
			};

			if let Some(why) = unsound(&files) {
				return Ok(PreCheck::Refuse(why));
			}

			// A file of the library is replaced only on the owner's word, never on the healer's
			if files.iter().any(|file| file.replaces) && action.decision.is_none() {
				return Ok(PreCheck::Refuse(
					"The import replaces a file of the library: it runs only once the owner approves it."
						.to_owned(),
				));
			}

			let arr = arr_of(self.arrs.as_ref(), &params.app)?;

			if let ImportKind::Early { allowed } = self.kind {
				// The owner's switch stands whatever mode the playbook was set to
				if !allowed {
					return Ok(PreCheck::Refuse(
						"Early import is switched off (OCTARR_HEALER_EARLY_IMPORT).".to_owned(),
					));
				}

				// A pack still seeding is linked, never copied: each file it brings is checked
				let paths: Vec<String> = files.iter().map(|file| file.path.clone()).collect();

				if let Some(why) = arr.hardlink_refusal(&paths, params.series).await? {
					return Ok(PreCheck::Refuse(why));
				}
			}

			let now = arr.episode_files(params.series).await?;
			let wanted: Vec<i64> = files
				.iter()
				.flat_map(|file| file.episodes.clone())
				.collect();

			if wanted.iter().any(|episode| !now.contains_key(episode)) {
				return Ok(PreCheck::Refuse(
					"An episode of the import is not in the series any more.".to_owned(),
				));
			}

			let has = |episode: &i64| now.get(episode).copied().flatten().is_some();

			if wanted.iter().all(has) && !files.iter().any(|file| file.replaces) {
				return Ok(PreCheck::AlreadyDone(
					"Every episode of the import has a file already.".to_owned(),
				));
			}

			// A file the plan did not mean to replace is never overwritten: it may be as good
			if let Some(episode) = overwritten(&files, &now) {
				return Ok(PreCheck::Refuse(format!(
					"Episode {episode} has a file the plan did not mean to replace: nothing is imported."
				)));
			}

			Ok(PreCheck::Proceed)
		})
	}

	fn execute<'a>(
		&'a self,
		action: &'a Planned,
		permit: &'a WritePermit,
	) -> BoxFuture<'a, Result<(), HandlerError>> {
		Box::pin(async move {
			let params: ImportParams = params(action)?;
			let files = self
				.files(action, &params)
				.await?
				.map_err(HandlerError::not_sent)?;
			let arr = arr_of(self.arrs.as_ref(), &params.app)?;

			// The arr's import takes no file it must find in place: read every episode once more
			// right before the call, and send nothing if one changed since it was checked
			let expected = baseline(&files);
			let now = arr.episode_files(params.series).await?;

			// An episode gone from the series is never imported to, whatever file it had
			if let Some(episode) = expected
				.iter()
				.find(|(episode, file)| now.get(*episode) != Some(*file))
				.map(|(episode, _)| *episode)
			{
				return Err(HandlerError::not_sent(format!(
					"Episode {episode} changed since the import was checked: nothing is imported."
				)));
			}

			// What is sent is kept by the action before the call, so the read-back reads it and
			// not a review that may change or a plan that may be read again
			self.store
				.keep_run(
					&action.id,
					ImportRun {
						files: files.clone(),
						baseline: expected,
					},
				)
				.await
				.map_err(|_| {
					HandlerError::not_sent("the import could not be kept before the call")
				})?;

			let request: Vec<ImportFile> = files
				.iter()
				.map(|file| ImportFile {
					path: file.path.clone(),
					series_id: params.series,
					episode_ids: file.episodes.clone(),
					quality: file.quality.clone(),
					languages: file.languages.clone(),
					release_group: file.release_group.clone(),
				})
				.collect();
			let command = arr
				.import(permit, &params.download, &request, self.kind.mode())
				.await?;

			self.sent().insert(action.id.clone(), command);

			Ok(())
		})
	}

	fn verify<'a>(&'a self, action: &'a Planned) -> BoxFuture<'a, Result<Verified, HandlerError>> {
		Box::pin(async move {
			let params: ImportParams = params(action)?;
			let Some(ImportRun {
				files,
				baseline: before,
			}) = self
				.store
				.run(&action.id)
				.await
				.map_err(|_| HandlerError::new("the import that was sent could not be read"))?
			else {
				return Err(HandlerError::new(
					"The import kept nothing of what it sent: it is not read back.",
				));
			};
			let wanted: Vec<i64> = files
				.iter()
				.flat_map(|file| file.episodes.clone())
				.collect();
			let arr = arr_of(self.arrs.as_ref(), &params.app)?;
			let command = self.sent().get(&action.id).copied();

			for look in 0..self.polling.looks.max(1) {
				if look > 0 {
					tokio::time::sleep(self.polling.every).await;
				}

				// The episodes decide. The command only says whether missing files are worth
				// another look: one that can't be read, or none after a restart, is still running
				let state = match command {
					Some(id) => arr.command(id).await.unwrap_or(CommandState::Waiting),
					None => CommandState::Waiting,
				};
				let after = arr.episode_files(params.series).await?;
				let missing = verify::without_new_file(&before, &after, &wanted);

				match verify::judge(state, &missing, wanted.len()) {
					Reading::Landed(why) => {
						self.sent().remove(&action.id);
						return Ok(Verified::Landed(why));
					}
					Reading::Missing(why) => {
						self.sent().remove(&action.id);
						return Ok(Verified::Missing(why));
					}
					Reading::Waiting if command.is_none() => break,
					Reading::Waiting => {}
				}
			}

			Err(HandlerError::new(
				"The import had not finished when octarr stopped waiting; it is read back again.",
			))
		})
	}
}

/// Takes a download's row out of the arr's queue and keeps its data in the client, so a pack
/// goes on seeding.
pub struct Release {
	arrs: Arc<dyn Arrs>,
}

impl Release {
	pub fn new(arrs: Arc<dyn Arrs>) -> Self {
		Self { arrs }
	}
}

impl Handler for Release {
	fn app(&self, action: &Planned) -> Option<String> {
		params::<ReleaseParams>(action)
			.ok()
			.map(|params| params.app)
	}

	fn pre_check<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<PreCheck, HandlerError>> {
		Box::pin(async move {
			let params: ReleaseParams = params(action)?;
			let arr = arr_of(self.arrs.as_ref(), &params.app)?;
			let rows = arr.queue_rows(&params.download).await?;

			Ok(if rows.contains(&params.queue) {
				PreCheck::Proceed
			} else {
				PreCheck::AlreadyDone("The queue no longer holds the row.".to_owned())
			})
		})
	}

	fn execute<'a>(
		&'a self,
		action: &'a Planned,
		permit: &'a WritePermit,
	) -> BoxFuture<'a, Result<(), HandlerError>> {
		Box::pin(async move {
			let params: ReleaseParams = params(action)?;
			let arr = arr_of(self.arrs.as_ref(), &params.app)?;

			Ok(arr
				.release(permit, &params.download, params.queue, params.blocklist)
				.await?)
		})
	}

	fn verify<'a>(&'a self, action: &'a Planned) -> BoxFuture<'a, Result<Verified, HandlerError>> {
		Box::pin(async move {
			let params: ReleaseParams = params(action)?;
			let arr = arr_of(self.arrs.as_ref(), &params.app)?;
			let rows = arr.queue_rows(&params.download).await?;

			Ok(if rows.contains(&params.queue) {
				Verified::Missing("The queue still holds the row.".to_owned())
			} else {
				Verified::Landed(
					"The queue no longer holds the row; the download keeps its data.".to_owned(),
				)
			})
		})
	}
}

/// What a search or a refresh asks the arr for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ask {
	Search,
	Refresh,
}

/// Starts a command in the arr: a search for one episode, or a refresh of one series. It is done
/// once the arr took the command and it did not fail.
pub struct Command {
	arrs: Arc<dyn Arrs>,
	ask: Ask,
	sent: Mutex<BTreeMap<String, i64>>,
}

impl Command {
	/// A search for one episode.
	pub fn search(arrs: Arc<dyn Arrs>) -> Self {
		Self {
			arrs,
			ask: Ask::Search,
			sent: Mutex::new(BTreeMap::new()),
		}
	}

	/// A refresh of one series.
	pub fn refresh(arrs: Arc<dyn Arrs>) -> Self {
		Self {
			arrs,
			ask: Ask::Refresh,
			sent: Mutex::new(BTreeMap::new()),
		}
	}

	fn app_of(&self, action: &Planned) -> Result<String, HandlerError> {
		Ok(match self.ask {
			Ask::Search => params::<SearchParams>(action)?.app,
			Ask::Refresh => params::<RefreshParams>(action)?.app,
		})
	}

	fn sent(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, i64>> {
		self.sent.lock().unwrap_or_else(PoisonError::into_inner)
	}
}

impl Handler for Command {
	fn app(&self, action: &Planned) -> Option<String> {
		self.app_of(action).ok()
	}

	fn pre_check<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<PreCheck, HandlerError>> {
		Box::pin(async move {
			if self.ask == Ask::Refresh {
				return Ok(PreCheck::Proceed);
			}

			let params: SearchParams = params(action)?;
			let arr = arr_of(self.arrs.as_ref(), &params.app)?;
			let files = arr.episode_files(params.series).await?;

			Ok(match files.get(&params.episode) {
				None => PreCheck::Refuse("The episode is not in the series any more.".to_owned()),
				Some(Some(_)) => PreCheck::AlreadyDone("The episode has a file now.".to_owned()),
				Some(None) => PreCheck::Proceed,
			})
		})
	}

	fn execute<'a>(
		&'a self,
		action: &'a Planned,
		permit: &'a WritePermit,
	) -> BoxFuture<'a, Result<(), HandlerError>> {
		Box::pin(async move {
			let arr = arr_of(self.arrs.as_ref(), &self.app_of(action)?)?;
			let command = match self.ask {
				Ask::Search => {
					let params: SearchParams = params(action)?;
					arr.search(permit, params.episode).await?
				}
				Ask::Refresh => {
					let params: RefreshParams = params(action)?;
					arr.refresh(permit, params.series).await?
				}
			};

			self.sent().insert(action.id.clone(), command);
			Ok(())
		})
	}

	fn verify<'a>(&'a self, action: &'a Planned) -> BoxFuture<'a, Result<Verified, HandlerError>> {
		Box::pin(async move {
			let arr = arr_of(self.arrs.as_ref(), &self.app_of(action)?)?;
			let Some(command) = self.sent().get(&action.id).copied() else {
				// A refresh whose end can't be read is done again later, never taken as done
				return match self.ask {
					Ask::Refresh => Ok(Verified::Missing(
						"Which refresh the arr started is not known after a restart.".to_owned(),
					)),
					Ask::Search => Err(HandlerError::new(
						"Which command the arr started is not known after a restart.",
					)),
				};
			};

			let verified = match (self.ask, arr.command(command).await?) {
				(_, CommandState::Failed) => {
					Verified::Missing("The arr's command failed.".to_owned())
				}
				(Ask::Search, CommandState::Waiting | CommandState::Completed) => {
					Verified::Landed("The arr took the command.".to_owned())
				}
				(Ask::Refresh, CommandState::Completed) => {
					Verified::Landed("The arr finished the refresh.".to_owned())
				}
				// The episodes' titles come in once the refresh ends: until then it is read back
				// again, and nothing that waits on it goes on
				(Ask::Refresh, CommandState::Waiting) => {
					return Err(HandlerError::new("The arr is still refreshing the series."));
				}
			};

			self.sent().remove(&action.id);
			Ok(verified)
		})
	}
}
