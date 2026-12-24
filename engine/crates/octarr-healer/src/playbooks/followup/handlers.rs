//! The handlers behind the playbooks of the checks after import. Each reads the app before and
//! after its one call, and makes that call only with the permit the kernel lent it.
//!
//! A handler names the app it writes to from its action's parameters, and that instance is the
//! one the permit is bound to: a permit for one Jellyfin sends nothing to another. A handler that
//! moves, removes or deletes acts only on a plan the outcome pass stored, and checks the action
//! against it before its call: parameters the pass did not write are refused.

use std::sync::Arc;
use std::time::Duration;

use octarr_core::actions::{
	Handler, HandlerError, Planned, PreCheck, Replaced, Replacement, Verified, WritePermit,
};
use octarr_core::apps::AppClient;
use octarr_core::db::DbError;
use octarr_core::service::{BoxFuture, Context};
use octarr_tentacles::Instant;
use octarr_tentacles::bazarr::Bazarr;
use octarr_tentacles::download::{DownloadClient, Transfer, TransferId, TransferState};
use octarr_tentacles::http::Error;
use octarr_tentacles::jellyfin::{CollectionType, Item, ItemKind, ItemRefresh, Jellyfin};
use octarr_tentacles::qbittorrent::QBittorrent;
use octarr_tentacles::sonarr::{ImportFile, ImportMode, Sonarr};
use octarr_tentacles::transmission::Transmission;
use serde_json::{Value, json};

use super::job::reason_key;
use super::{Outcomes, store, transfers};
use crate::service::Shared;

/// How long one read or call of a handler may take.
const CALL: Duration = Duration::from_secs(30);

/// How long a read-back goes on looking for the artwork a refresh was asked for, and how long it
/// waits between two looks: the media server only queues the refresh.
const LOOK_FOR: Duration = Duration::from_secs(20);
const LOOK_EVERY: Duration = Duration::from_millis(500);

fn deadline() -> Instant {
	Instant::now() + CALL
}

fn text<'a>(action: &'a Planned, key: &str) -> Result<&'a str, HandlerError> {
	action
		.params
		.get(key)
		.and_then(Value::as_str)
		.ok_or_else(|| HandlerError::not_sent(format!("the action names no {key}")))
}

fn number(action: &Planned, key: &str) -> Result<i64, HandlerError> {
	action
		.params
		.get(key)
		.and_then(Value::as_i64)
		.ok_or_else(|| HandlerError::not_sent(format!("the action names no {key}")))
}

/// The client of the app instance `name` of type `T`, as configured now.
fn client<T: AppClient>(context: &Context, name: &str) -> Result<Arc<T>, HandlerError> {
	context
		.latest_apps()
		.get::<T>(name)
		.ok_or_else(|| HandlerError::not_sent(format!("no such app is configured: {name}")))
}

/// Words for a failed read of the healer's own tables.
fn unread(error: &DbError) -> HandlerError {
	let _ = error;
	HandlerError::not_sent("the healer's database did not answer")
}

fn unsigned(action: &Planned, key: &str) -> Result<u64, HandlerError> {
	u64::try_from(number(action, key)?)
		.map_err(|_| HandlerError::not_sent(format!("the action's {key} is not an id")))
}

/// The merge the pass prepared for the action's series, and its placements; a refusal when there
/// is none.
async fn stored_merge(
	context: &Context,
	action: &Planned,
) -> Result<Result<(String, store::Placements), PreCheck>, HandlerError> {
	let found = store::merge_of(
		context.db(),
		text(action, "app")?.to_owned(),
		unsigned(action, "survivor")?,
		unsigned(action, "source")?,
	)
	.await
	.map_err(|error| unread(&error))?;

	Ok(found.ok_or_else(|| PreCheck::Refuse("The healer prepared no such merge.".to_owned())))
}

/// Words for an app's error that quote nothing it answered.
fn failed(what: &str, error: &Error) -> HandlerError {
	let message = format!("{what}: {:?}", error.class()).to_lowercase();
	match error {
		Error::Invalid(_) | Error::Unsupported(_) => HandlerError::not_sent(message),
		_ => HandlerError::new(message),
	}
}

/// Every movie and episode of every movie and show library of `jellyfin`, read fresh.
pub async fn jellyfin_items(jellyfin: &Jellyfin, deadline: Instant) -> Result<Vec<Item>, Error> {
	let mut items = Vec::new();

	for folder in jellyfin.virtual_folders(deadline).await?.iter() {
		let kinds = match folder.collection_type {
			CollectionType::Movies => vec![ItemKind::Movie],
			CollectionType::TvShows => vec![ItemKind::Episode],
			_ => continue,
		};
		let Some(id) = folder.item_id.as_deref() else {
			continue;
		};
		items.extend(
			jellyfin
				.items(id, &kinds, deadline)
				.await?
				.items()
				.iter()
				.cloned(),
		);
	}

	Ok(items)
}

/// Whether every library of `jellyfin` takes item titles from the files' embedded titles: an
/// image refresh would rename the item after its file then. `None` when it can't be told.
pub async fn embedded_titles(jellyfin: &Jellyfin, deadline: Instant) -> Option<bool> {
	let folders = jellyfin.virtual_folders(deadline).await.ok()?;
	let mut any = false;

	for folder in folders.iter() {
		let enabled = folder
			.library_options
			.as_ref()?
			.other
			.get("EnableEmbeddedTitles")?
			.as_bool()?;
		any |= enabled;
	}

	Some(any)
}

fn present(items: &[Item], path: &str) -> bool {
	items.iter().any(|item| item.path.as_deref() == Some(path))
}

/// A path update in the media server, for one file it does not list: `jellyfin-refresh`.
pub struct PathRefresh {
	pub context: Context,
}

impl Handler for PathRefresh {
	fn app(&self, action: &Planned) -> Option<String> {
		text(action, "app").ok().map(str::to_owned)
	}

	fn pre_check<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<PreCheck, HandlerError>> {
		Box::pin(async move {
			let jellyfin = client::<Jellyfin>(&self.context, text(action, "app")?)?;
			let path = text(action, "path")?;
			jellyfin.forget_items();
			let items = jellyfin_items(&jellyfin, deadline())
				.await
				.map_err(|error| failed("the media server's library was not read", &error))?;

			Ok(if present(&items, path) {
				PreCheck::AlreadyDone("The media server lists the file already.".to_owned())
			} else {
				PreCheck::Proceed
			})
		})
	}

	fn execute<'a>(
		&'a self,
		action: &'a Planned,
		permit: &'a WritePermit,
	) -> BoxFuture<'a, Result<(), HandlerError>> {
		Box::pin(async move {
			let jellyfin = client::<Jellyfin>(&self.context, text(action, "app")?)?;
			jellyfin
				.media_updated(permit, text(action, "path")?, deadline())
				.await
				.map_err(|error| failed("the path update was not taken", &error))
		})
	}

	fn verify<'a>(&'a self, action: &'a Planned) -> BoxFuture<'a, Result<Verified, HandlerError>> {
		Box::pin(async move {
			let jellyfin = client::<Jellyfin>(&self.context, text(action, "app")?)?;
			jellyfin.forget_items();
			let items = jellyfin_items(&jellyfin, deadline())
				.await
				.map_err(|error| failed("the media server's library was not read", &error))?;

			Ok(if present(&items, text(action, "path")?) {
				Verified::Landed("The media server lists the file.".to_owned())
			} else {
				Verified::Missing("The media server does not list the file yet.".to_owned())
			})
		})
	}
}

/// An image refresh of one item without a picture, its metadata left alone: `jellyfin-images`.
pub struct ImageRefresh {
	pub context: Context,
}

impl ImageRefresh {
	async fn item(&self, action: &Planned) -> Result<Option<Item>, HandlerError> {
		let jellyfin = client::<Jellyfin>(&self.context, text(action, "app")?)?;
		jellyfin
			.item(text(action, "item")?, deadline())
			.await
			.map_err(|error| failed("the item was not read", &error))
	}
}

impl Handler for ImageRefresh {
	fn app(&self, action: &Planned) -> Option<String> {
		text(action, "app").ok().map(str::to_owned)
	}

	fn snapshot<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<Option<Value>, HandlerError>> {
		Box::pin(async move {
			// The name before the refresh: a refresh that changes it broke what it must not
			Ok(self
				.item(action)
				.await?
				.map(|item| json!({ "name": item.name })))
		})
	}

	fn pre_check<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<PreCheck, HandlerError>> {
		Box::pin(async move {
			let jellyfin = client::<Jellyfin>(&self.context, text(action, "app")?)?;
			if embedded_titles(&jellyfin, deadline()).await != Some(false) {
				return Ok(PreCheck::Refuse(
					"A library may take titles from the files: a refresh could rename the item."
						.to_owned(),
				));
			}

			Ok(match self.item(action).await? {
				None => PreCheck::Refuse("The media server no longer has the item.".to_owned()),
				Some(item) if item.has_primary_image() => {
					PreCheck::AlreadyDone("The item has its artwork.".to_owned())
				}
				Some(_) => PreCheck::Proceed,
			})
		})
	}

	fn execute<'a>(
		&'a self,
		action: &'a Planned,
		permit: &'a WritePermit,
	) -> BoxFuture<'a, Result<(), HandlerError>> {
		Box::pin(async move {
			let jellyfin = client::<Jellyfin>(&self.context, text(action, "app")?)?;
			jellyfin
				.refresh_item(
					permit,
					text(action, "item")?,
					ItemRefresh::IMAGES_ONLY,
					deadline(),
				)
				.await
				.map_err(|error| failed("the image refresh was not taken", &error))
		})
	}

	fn verify<'a>(&'a self, action: &'a Planned) -> BoxFuture<'a, Result<Verified, HandlerError>> {
		Box::pin(async move {
			let before = action
				.params
				.get("name")
				.and_then(Value::as_str)
				.map(str::to_owned);

			let until = Instant::now() + LOOK_FOR;
			loop {
				let Some(item) = self.item(action).await? else {
					return Ok(Verified::Missing("The item is gone.".to_owned()));
				};
				if before.is_some() && item.name != before {
					return Ok(Verified::Violated(
						"The refresh changed the item's title.".to_owned(),
					));
				}
				if item.has_primary_image() {
					return Ok(Verified::Landed(
						"The item has its artwork again.".to_owned(),
					));
				}
				if Instant::now() >= until {
					return Ok(Verified::Missing(
						"The item still has no artwork.".to_owned(),
					));
				}
				tokio::time::sleep(LOOK_EVERY).await;
			}
		})
	}
}

/// An episode's cover, given to an airing of it that has none: `jellyfin-guide-covers`.
pub struct GuideCover {
	pub context: Context,
}

impl GuideCover {
	/// Whether the airing has a picture. `None` once it is out of the guide.
	async fn covered(&self, action: &Planned) -> Result<Option<bool>, HandlerError> {
		let jellyfin = client::<Jellyfin>(&self.context, text(action, "app")?)?;
		jellyfin
			.item(text(action, "item")?, deadline())
			.await
			.map(|item| item.map(|item| item.has_primary_image()))
			.map_err(|error| failed("the programme was not read", &error))
	}
}

impl Handler for GuideCover {
	fn app(&self, action: &Planned) -> Option<String> {
		text(action, "app").ok().map(str::to_owned)
	}

	fn pre_check<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<PreCheck, HandlerError>> {
		Box::pin(async move {
			Ok(match self.covered(action).await? {
				None => PreCheck::Refuse("The programme is no longer in the guide.".to_owned()),
				Some(true) => PreCheck::AlreadyDone("The programme has a picture.".to_owned()),
				Some(false) => PreCheck::Proceed,
			})
		})
	}

	fn execute<'a>(
		&'a self,
		action: &'a Planned,
		permit: &'a WritePermit,
	) -> BoxFuture<'a, Result<(), HandlerError>> {
		Box::pin(async move {
			let jellyfin = client::<Jellyfin>(&self.context, text(action, "app")?)?;
			// A cover that can't be read leaves the programme as it was
			let cover = jellyfin
				.primary_image(text(action, "episode")?, deadline())
				.await
				.map_err(|error| {
					HandlerError::not_sent(format!(
						"the episode's cover was not read: {:?}",
						error.class()
					))
				})?;
			jellyfin
				.set_primary_image(permit, text(action, "item")?, &cover, deadline())
				.await
				.map_err(|error| failed("the cover was not taken", &error))
		})
	}

	fn verify<'a>(&'a self, action: &'a Planned) -> BoxFuture<'a, Result<Verified, HandlerError>> {
		Box::pin(async move {
			Ok(match self.covered(action).await? {
				Some(true) => Verified::Landed("The guide shows the episode's cover.".to_owned()),
				Some(false) => Verified::Missing("The programme still has no picture.".to_owned()),
				None => Verified::Missing("The programme is out of the guide.".to_owned()),
			})
		})
	}
}

/// A subtitle search for one episode or movie: `bazarr-search`.
pub struct SubtitleSearch {
	pub context: Context,
}

impl SubtitleSearch {
	/// Whether the subtitle manager lists a subtitle in the action's language for its item.
	async fn has(&self, action: &Planned) -> Result<bool, HandlerError> {
		let bazarr = client::<Bazarr>(&self.context, text(action, "app")?)?;
		let language = text(action, "language")?;
		let matches = |code2: &str, code3: Option<&str>| {
			code2.eq_ignore_ascii_case(language) || code3.is_some_and(|code| code == language)
		};

		if let Ok(movie) = number(action, "movie") {
			let movie = bazarr
				.movie(movie, deadline())
				.await
				.map_err(|error| failed("the movie was not read", &error))?;
			return Ok(movie.is_some_and(|movie| {
				movie
					.subtitles
					.iter()
					.any(|subtitle| matches(&subtitle.code2, subtitle.code3.as_deref()))
			}));
		}

		let series = number(action, "series")?;
		let episode = number(action, "episode")?;
		let episodes = bazarr
			.episodes(series, deadline())
			.await
			.map_err(|error| failed("the episodes were not read", &error))?;

		Ok(episodes
			.iter()
			.filter(|one| one.sonarr_episode_id == episode)
			.flat_map(|one| one.subtitles.iter())
			.any(|subtitle| matches(&subtitle.code2, subtitle.code3.as_deref())))
	}
}

impl Handler for SubtitleSearch {
	fn app(&self, action: &Planned) -> Option<String> {
		text(action, "app").ok().map(str::to_owned)
	}

	fn pre_check<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<PreCheck, HandlerError>> {
		Box::pin(async move {
			Ok(if self.has(action).await? {
				PreCheck::AlreadyDone("The subtitle is there already.".to_owned())
			} else {
				PreCheck::Proceed
			})
		})
	}

	fn execute<'a>(
		&'a self,
		action: &'a Planned,
		permit: &'a WritePermit,
	) -> BoxFuture<'a, Result<(), HandlerError>> {
		Box::pin(async move {
			let bazarr = client::<Bazarr>(&self.context, text(action, "app")?)?;
			let language = text(action, "language")?;
			let sent = if let Ok(movie) = number(action, "movie") {
				bazarr
					.search_movie_subtitles(permit, movie, language, deadline())
					.await
			} else {
				bazarr
					.search_episode_subtitles(
						permit,
						number(action, "series")?,
						number(action, "episode")?,
						language,
						deadline(),
					)
					.await
			};
			sent.map_err(|error| failed("the search was not taken", &error))
		})
	}

	fn verify<'a>(&'a self, action: &'a Planned) -> BoxFuture<'a, Result<Verified, HandlerError>> {
		Box::pin(async move {
			Ok(if self.has(action).await? {
				Verified::Landed("The subtitle is there.".to_owned())
			} else {
				Verified::Missing("The search found no subtitle yet.".to_owned())
			})
		})
	}
}

/// The files of a merge's import, from the action's parameters: `(path, episode)`.
fn placements(action: &Planned) -> Result<Vec<(String, i64)>, HandlerError> {
	let files = action
		.params
		.get("files")
		.and_then(Value::as_array)
		.ok_or_else(|| HandlerError::not_sent("the action names no files"))?;

	files
		.iter()
		.map(|file| {
			let path = file.get("path").and_then(Value::as_str);
			let episode = file.get("episode").and_then(Value::as_i64);
			match (path, episode) {
				(Some(path), Some(episode)) => Ok((path.to_owned(), episode)),
				_ => Err(HandlerError::not_sent("a file of the action is not whole")),
			}
		})
		.collect()
}

/// Whether every placement's episode of `series` has a file now.
async fn placed(
	sonarr: &Sonarr,
	series: i64,
	wanted: &[(String, i64)],
) -> Result<bool, HandlerError> {
	let episodes = sonarr
		.episodes(series, deadline())
		.await
		.map_err(|error| failed("the episodes were not read", &error))?;

	Ok(wanted.iter().all(|(_, episode)| {
		episodes
			.iter()
			.any(|one| one.id == *episode && one.has_file)
	}))
}

/// The import of a removed series' files into the series that took its place, as hardlinks or
/// copies so nothing is moved or deleted: `merge-import`.
pub struct MergeImport {
	pub context: Context,
}

impl Handler for MergeImport {
	fn app(&self, action: &Planned) -> Option<String> {
		text(action, "app").ok().map(str::to_owned)
	}

	fn pre_check<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<PreCheck, HandlerError>> {
		Box::pin(async move {
			let files = placements(action)?;
			// Only files of the merge the pass prepared, into the episodes it chose
			let (status, planned) = match stored_merge(&self.context, action).await? {
				Ok(found) => found,
				Err(refused) => return Ok(refused),
			};
			if status != "prepared" {
				return Ok(PreCheck::Refuse(
					"The merge is not waiting for its import.".to_owned(),
				));
			}
			if files.is_empty() || files.iter().any(|file| !planned.contains(file)) {
				return Ok(PreCheck::Refuse(
					"The files are not the ones the healer placed.".to_owned(),
				));
			}
			let sonarr = client::<Sonarr>(&self.context, text(action, "app")?)?;
			let survivor = number(action, "survivor")?;
			let episodes = sonarr
				.episodes(survivor, deadline())
				.await
				.map_err(|error| failed("the episodes were not read", &error))?;
			let filled = files.iter().filter(|(_, episode)| {
				episodes
					.iter()
					.any(|one| one.id == *episode && one.has_file)
			});

			Ok(match filled.count() {
				0 => PreCheck::Proceed,
				all if all == files.len() => {
					PreCheck::AlreadyDone("Every episode holds its file already.".to_owned())
				}
				// An episode got a file since the plan: the plan is not what was approved
				_ => PreCheck::Refuse("An episode of the plan has a file now.".to_owned()),
			})
		})
	}

	fn execute<'a>(
		&'a self,
		action: &'a Planned,
		permit: &'a WritePermit,
	) -> BoxFuture<'a, Result<(), HandlerError>> {
		Box::pin(async move {
			let sonarr = client::<Sonarr>(&self.context, text(action, "app")?)?;
			let survivor = number(action, "survivor")?;
			let files: Vec<ImportFile> = placements(action)?
				.into_iter()
				.map(|(path, episode)| ImportFile {
					path,
					series_id: survivor,
					episode_ids: vec![episode],
					quality: None,
					languages: None,
					release_group: None,
				})
				.collect();

			sonarr
				.manual_import(permit, None, &files, ImportMode::Copy, deadline())
				.await
				.map(|_| ())
				.map_err(|error| failed("the import was not taken", &error))
		})
	}

	fn verify<'a>(&'a self, action: &'a Planned) -> BoxFuture<'a, Result<Verified, HandlerError>> {
		Box::pin(async move {
			let sonarr = client::<Sonarr>(&self.context, text(action, "app")?)?;
			let done = placed(&sonarr, number(action, "survivor")?, &placements(action)?).await?;

			Ok(if done {
				Verified::Landed("Every episode holds its file.".to_owned())
			} else {
				Verified::Missing("Not every episode holds its file yet.".to_owned())
			})
		})
	}
}

/// The removal of a series removed upstream, once its files are in the series that took its
/// place. Its files stay on disk: `merge-retire`.
pub struct MergeRetire {
	pub context: Context,
}

impl Handler for MergeRetire {
	fn app(&self, action: &Planned) -> Option<String> {
		text(action, "app").ok().map(str::to_owned)
	}

	fn pre_check<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<PreCheck, HandlerError>> {
		Box::pin(async move {
			// Only the series of a merge the pass prepared, once every file it placed is checked
			let (_, planned) = match stored_merge(&self.context, action).await? {
				Ok(found) => found,
				Err(refused) => return Ok(refused),
			};
			let mut files = placements(action)?;
			let mut planned = planned;
			files.sort();
			planned.sort();
			if files.is_empty() || files != planned {
				return Ok(PreCheck::Refuse(
					"The files are not the ones the healer placed.".to_owned(),
				));
			}
			let sonarr = client::<Sonarr>(&self.context, text(action, "app")?)?;
			let source = number(action, "source")?;
			let list = sonarr
				.series(deadline())
				.await
				.map_err(|error| failed("the series were not read", &error))?;
			if !list.iter().any(|series| series.id == source) {
				return Ok(PreCheck::AlreadyDone(
					"The series is gone already.".to_owned(),
				));
			}

			// Removed only once every file it held is placed in the survivor
			Ok(
				if placed(&sonarr, number(action, "survivor")?, &placements(action)?).await? {
					PreCheck::Proceed
				} else {
					PreCheck::Refuse("Not every file is in the surviving series yet.".to_owned())
				},
			)
		})
	}

	fn execute<'a>(
		&'a self,
		action: &'a Planned,
		permit: &'a WritePermit,
	) -> BoxFuture<'a, Result<(), HandlerError>> {
		Box::pin(async move {
			let sonarr = client::<Sonarr>(&self.context, text(action, "app")?)?;
			sonarr
				.remove_series_keep_files(permit, number(action, "source")?, deadline())
				.await
				.map_err(|error| failed("the removal was not taken", &error))
		})
	}

	fn verify<'a>(&'a self, action: &'a Planned) -> BoxFuture<'a, Result<Verified, HandlerError>> {
		Box::pin(async move {
			let sonarr = client::<Sonarr>(&self.context, text(action, "app")?)?;
			let source = number(action, "source")?;
			let list = sonarr
				.series(deadline())
				.await
				.map_err(|error| failed("the series were not read", &error))?;

			Ok(if list.iter().any(|series| series.id == source) {
				Verified::Missing("The series is still there.".to_owned())
			} else {
				Verified::Landed("The series is gone and its files stay.".to_owned())
			})
		})
	}
}

/// The download client the action names, whichever kind it is.
fn download_client(context: &Context, name: &str) -> Result<Arc<dyn DownloadClient>, HandlerError> {
	let apps = context.latest_apps();
	if let Some(client) = apps.get::<QBittorrent>(name) {
		return Ok(client);
	}
	if let Some(client) = apps.get::<Transmission>(name) {
		return Ok(client);
	}
	Err(HandlerError::not_sent(format!(
		"no such download client is configured: {name}"
	)))
}

/// The transfers of the client `name`, read from the client itself, past anything kept.
async fn listed(context: &Context, name: &str) -> Result<Vec<Transfer>, HandlerError> {
	let client = download_client(context, name)?;
	let list = client
		.list_now(deadline())
		.await
		.map_err(|error| failed("the transfers were not read", &error))?;

	Ok(Vec::clone(&list))
}

fn find<'a>(list: &'a [Transfer], hash: &str) -> Option<&'a Transfer> {
	list.iter()
		.find(|transfer| transfer.id.as_str().eq_ignore_ascii_case(hash))
}

/// What removing the action's transfer takes away, for the decision.
async fn removed(context: &Context, action: &Planned) -> Result<Replacement, HandlerError> {
	let client = download_client(context, text(action, "app")?)?;
	let id = TransferId::new(text(action, "hash")?);
	let detail = client
		.detail(&id, deadline())
		.await
		.map_err(|error| failed("the transfer was not read", &error))?;
	let mut replaces = vec![Replaced {
		kind: "transfer".to_owned(),
		name: detail.transfer.name.clone(),
		size: Some(detail.transfer.size),
	}];
	replaces.extend(detail.files.iter().map(|file| Replaced {
		kind: "download".to_owned(),
		name: file.name.clone(),
		size: Some(file.size),
	}));

	Ok(Replacement {
		summary: text(action, "reason").ok().map(str::to_owned),
		replaces,
		recycle_bin: false,
		downgrade: false,
	})
}

/// Removes the action's transfer and its data from its own client.
async fn remove(
	context: &Context,
	action: &Planned,
	permit: &WritePermit,
) -> Result<(), HandlerError> {
	let client = download_client(context, text(action, "app")?)?;
	let id = TransferId::new(text(action, "hash")?);
	client
		.remove_with_data(permit, &id, deadline())
		.await
		.map_err(|error| failed("the removal was not taken", &error))
}

/// Whether the action's transfer is gone from its client.
async fn gone(context: &Context, action: &Planned) -> Result<Verified, HandlerError> {
	let list = listed(context, text(action, "app")?).await?;

	Ok(if find(&list, text(action, "hash")?).is_some() {
		Verified::Missing("The transfer is still there.".to_owned())
	} else {
		Verified::Landed("The transfer and its data are gone.".to_owned())
	})
}

/// How many finished transfers a removal reads the files of to judge again.
const RECHECK_DETAILS: usize = 256;

/// The removal of one transfer the library no longer needs, with its data, once the owner
/// approved it: `space-remove`. Right before the call the space report is made again from what
/// the clients, the disk and the arrs' queues show now, and the removal goes ahead only if it
/// still names the transfer, on the same client and for the same reason.
pub struct SpaceRemoval {
	pub context: Context,
	pub shared: Arc<Shared>,
	pub outcomes: Arc<Outcomes>,
}

impl SpaceRemoval {
	/// Why the transfer `hash` of `client` can no longer go for the reason `why` the owner
	/// approved, if it can't. Every client and every arr's queue is read from the app itself, and
	/// any of them not answering refuses the removal: a report made without one could be wrong.
	async fn changed(
		&self,
		client: &str,
		hash: &str,
		why: &Value,
	) -> Result<Option<String>, HandlerError> {
		let db = self.context.db();
		let now = octarr_core::db::unix_ms();
		let files = store::arr_files(db).await.map_err(|error| unread(&error))?;
		let (_, seen) = store::seen(db).await.map_err(|error| unread(&error))?;
		let stored = store::transfers(db).await.map_err(|error| unread(&error))?;
		let series = store::series(db).await.map_err(|error| unread(&error))?;
		let links = transfers::links_of(&stored);
		let listed = transfers::list(
			&self.context,
			&self.shared,
			(&links, &series),
			RECHECK_DETAILS,
			transfers::Read::Live,
			now,
		)
		.await;
		if !listed.whole {
			return Err(HandlerError::not_sent(
				"a download client did not answer in full",
			));
		}
		let Some(queued) = transfers::queued(&self.context).await else {
			return Err(HandlerError::not_sent(
				"the arrs' queues were not read whole",
			));
		};
		if queued.contains(&hash.to_ascii_lowercase()) {
			return Ok(Some("An arr's queue names the transfer now.".to_owned()));
		}
		let reports = transfers::reports(
			&listed,
			&files,
			&seen,
			&self.outcomes,
			transfers::storage(&self.shared),
			now,
		);
		let candidate = reports
			.iter()
			.filter(|(name, _)| name == client)
			.flat_map(|(_, report)| report.candidates.iter())
			.find(|candidate| candidate.hash.as_str().eq_ignore_ascii_case(hash));
		let Some(candidate) = candidate else {
			return Ok(Some(
				"The library or the client changed: the transfer is no longer unneeded.".to_owned(),
			));
		};
		if reason_key(&candidate.reason) != *why {
			return Ok(Some(
				"The transfer is unneeded for another reason than the one approved.".to_owned(),
			));
		}

		Ok(None)
	}
}

impl Handler for SpaceRemoval {
	fn app(&self, action: &Planned) -> Option<String> {
		text(action, "app").ok().map(str::to_owned)
	}

	fn replacement<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<Replacement, HandlerError>> {
		Box::pin(removed(&self.context, action))
	}

	fn pre_check<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<PreCheck, HandlerError>> {
		Box::pin(async move {
			let client = text(action, "app")?;
			let hash = text(action, "hash")?;
			// The reason the owner approved, as the pass wrote it into the action
			let why = action
				.params
				.get("why")
				.filter(|why| why.is_object())
				.ok_or_else(|| HandlerError::not_sent("the action names no reason"))?;
			let row = store::space_row(self.context.db(), client.to_owned(), hash.to_owned())
				.await
				.map_err(|error| unread(&error))?;
			if row.is_none() {
				return Ok(PreCheck::Refuse(
					"The space report does not name the transfer on that client.".to_owned(),
				));
			}
			if find(&listed(&self.context, client).await?, hash).is_none() {
				return Ok(PreCheck::AlreadyDone(
					"The transfer is gone already.".to_owned(),
				));
			}

			Ok(match self.changed(client, hash, why).await? {
				Some(why) => PreCheck::Refuse(why),
				None => PreCheck::Proceed,
			})
		})
	}

	fn execute<'a>(
		&'a self,
		action: &'a Planned,
		permit: &'a WritePermit,
	) -> BoxFuture<'a, Result<(), HandlerError>> {
		Box::pin(remove(&self.context, action, permit))
	}

	fn verify<'a>(&'a self, action: &'a Planned) -> BoxFuture<'a, Result<Verified, HandlerError>> {
		Box::pin(gone(&self.context, action))
	}
}

/// Whether `transfer` has taken over: finished, or receiving data now.
fn taking_over(transfer: &Transfer) -> bool {
	match transfer.state {
		TransferState::Completed | TransferState::Seeding => true,
		TransferState::Downloading => transfer.downloaded > 0 && transfer.download_speed > 0,
		_ => false,
	}
}

/// The removal of a slow transfer once a faster one of the same items took its place:
/// `swarm-swap`. It goes ahead only for the swap the pass offered, and only once the replacement
/// is on its client and finished or receiving data; the slow one is never dropped first.
pub struct SwarmSwap {
	pub context: Context,
}

impl Handler for SwarmSwap {
	fn app(&self, action: &Planned) -> Option<String> {
		text(action, "app").ok().map(str::to_owned)
	}

	fn replacement<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<Replacement, HandlerError>> {
		Box::pin(removed(&self.context, action))
	}

	fn pre_check<'a>(
		&'a self,
		action: &'a Planned,
	) -> BoxFuture<'a, Result<PreCheck, HandlerError>> {
		Box::pin(async move {
			let client = text(action, "app")?;
			let hash = text(action, "hash")?;
			let replacement = action.params.get("replacement");
			let wanted = (
				replacement
					.and_then(|one| one.get("client"))
					.and_then(Value::as_str),
				replacement
					.and_then(|one| one.get("hash"))
					.and_then(Value::as_str),
			);
			let swap = store::swap_of(self.context.db(), client.to_owned(), hash.to_owned())
				.await
				.map_err(|error| unread(&error))?;
			let Some(swap) = swap.filter(|swap| {
				wanted.0 == Some(swap.replacement_client.as_str())
					&& wanted
						.1
						.is_some_and(|one| one.eq_ignore_ascii_case(&swap.replacement_hash))
			}) else {
				return Ok(PreCheck::Refuse(
					"The healer offered no such swap.".to_owned(),
				));
			};
			if find(&listed(&self.context, client).await?, hash).is_none() {
				return Ok(PreCheck::AlreadyDone(
					"The slow transfer is gone already.".to_owned(),
				));
			}
			let Some(queued) = transfers::queued_on(&self.context).await else {
				return Err(HandlerError::not_sent(
					"the arrs' queues or the clients' lists were not read whole",
				));
			};
			let (slow, covering) = (
				(client.to_owned(), hash.to_ascii_lowercase()),
				(
					swap.replacement_client.clone(),
					swap.replacement_hash.to_ascii_lowercase(),
				),
			);
			if queued.unplaced.contains(&slow.1) || queued.unplaced.contains(&covering.1) {
				return Ok(PreCheck::Refuse(
					"An arr's queue names a transfer of the swap on no one client: the slow \
					 transfer stays."
						.to_owned(),
				));
			}
			// The arrs may have moved items, or downloads between clients, since the pass
			// offered the swap
			let covered = match (queued.items.get(&slow), queued.items.get(&covering)) {
				(Some(slow), Some(covering)) => !slow.is_empty() && slow.is_subset(covering),
				_ => false,
			};
			if !covered {
				return Ok(PreCheck::Refuse(
					"The arrs no longer queue the replacement for every item of the slow \
					 transfer: it stays."
						.to_owned(),
				));
			}
			let replacements = listed(&self.context, &swap.replacement_client).await?;

			Ok(match find(&replacements, &swap.replacement_hash) {
				None => PreCheck::Refuse(
					"The replacement is not on its client: the slow transfer stays.".to_owned(),
				),
				Some(one) if !taking_over(one) => PreCheck::Refuse(
					"The replacement is neither finished nor receiving data: the slow transfer \
					 stays."
						.to_owned(),
				),
				Some(_) => PreCheck::Proceed,
			})
		})
	}

	fn execute<'a>(
		&'a self,
		action: &'a Planned,
		permit: &'a WritePermit,
	) -> BoxFuture<'a, Result<(), HandlerError>> {
		Box::pin(remove(&self.context, action, permit))
	}

	fn verify<'a>(&'a self, action: &'a Planned) -> BoxFuture<'a, Result<Verified, HandlerError>> {
		Box::pin(gone(&self.context, action))
	}
}
