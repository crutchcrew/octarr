//! What octarr may change in Sonarr, each behind a `WritePermit`: a manual import of a download's
//! files or of one series' files, the release of a queue row with its data kept, a search for one
//! episode and a refresh of one series. And the reads those writes lean on, which are never cached: a caller asks them
//! right before or right after a write, to see the app as it is.

use octarr_core::actions::{WritePermit, WriteSpend};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::{Episode, QueueItem, Sonarr, positive};
use crate::Instant;
use crate::arr::Command;
use crate::http::{Error, Method, Request, or_default};

/// The operations a permit names for Sonarr's writes.
pub mod operation {
	pub use crate::arr::operation::{GRAB, MONITOR_SEASON, REMOVE_FROM_QUEUE};

	/// A manual import of files of one download, or of one series.
	pub const MANUAL_IMPORT: &str = "manual_import";
	/// Taking a series out of Sonarr, its files left on disk.
	pub const REMOVE_SERIES_KEEP_FILES: &str = "remove_series_keep_files";
	/// The removal of one queue row, its data kept in the download client.
	pub const RELEASE: &str = "release";
	/// A search for one episode.
	pub const SEARCH: &str = "search";
	/// A refresh of one series.
	pub const REFRESH: &str = "refresh";
}

/// The kinds of target Sonarr's writes are aimed at.
pub mod target {
	/// A download, by the id Sonarr's queue gives it.
	pub const DOWNLOAD: &str = "download";
	/// An episode, by Sonarr's id.
	pub const EPISODE: &str = "episode";
	/// A series, by Sonarr's id.
	pub const SERIES: &str = "series";
}

/// How a manual import brings the files into the library. `ImportMode` in the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportMode {
	/// As Sonarr does for a finished download: a move, or a hardlink while it seeds.
	Auto,
	/// A copy, which Sonarr makes as a hardlink where it is set to: the download keeps its files
	/// and goes on downloading or seeding.
	Copy,
	/// A move into the series' folder.
	Move,
}

impl ImportMode {
	/// The word Sonarr reads.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Auto => "auto",
			Self::Copy => "copy",
			Self::Move => "move",
		}
	}
}

/// One episode as a manual-import candidate names it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateEpisode {
	/// Sonarr's id of the episode.
	pub id: i64,
}

/// What Sonarr's parser makes of a file's name: the series and the episodes it is, as far as
/// Sonarr and the metadata it keeps can tell.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedName {
	#[serde(default)]
	pub series: Option<CandidateSeries>,
	#[serde(default)]
	pub episodes: Vec<CandidateEpisode>,
}

/// The series a manual-import candidate was matched to.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateSeries {
	/// Sonarr's id of the series.
	pub id: i64,
}

/// Why Sonarr refuses to import a candidate on its own.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateRejection {
	/// The reason, as Sonarr words it.
	#[serde(default)]
	pub reason: Option<String>,
}

/// One file Sonarr offers for manual import. `ManualImportResource` in the API.
///
/// The quality and the languages are kept as Sonarr wrote them, so an import sends back what was
/// read and nothing made up.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManualImportItem {
	/// The full path, as Sonarr sees it.
	#[serde(default)]
	pub path: String,
	/// The path inside the download.
	#[serde(default)]
	pub relative_path: Option<String>,
	/// Its size, in bytes.
	#[serde(default)]
	pub size: i64,
	/// The series Sonarr matched it to.
	#[serde(default)]
	pub series: Option<CandidateSeries>,
	/// The episodes Sonarr read from it.
	#[serde(default, deserialize_with = "or_default")]
	pub episodes: Vec<CandidateEpisode>,
	/// The quality Sonarr read, as it wrote it.
	#[serde(default)]
	pub quality: Option<Value>,
	/// The languages Sonarr read, as it wrote them.
	#[serde(default)]
	pub languages: Option<Value>,
	/// The group that released it.
	#[serde(default)]
	pub release_group: Option<String>,
	/// The download it belongs to.
	#[serde(default)]
	pub download_id: Option<String>,
	/// Why Sonarr refuses it.
	#[serde(default, deserialize_with = "or_default")]
	pub rejections: Vec<CandidateRejection>,
}

/// One file of a manual import: which episodes it is, with what Sonarr read about it.
/// `ManualImportFile` of the command in the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportFile {
	/// The full path, as Sonarr sees it.
	pub path: String,
	/// The series.
	pub series_id: i64,
	/// The episodes the file is.
	pub episode_ids: Vec<i64>,
	/// The quality, as Sonarr's manual import read it (`QualityModel`). Sonarr reads the file
	/// for one when `None`.
	pub quality: Option<Value>,
	/// The languages, as Sonarr's manual import read them. Sonarr reads the file for them when
	/// `None`.
	pub languages: Option<Value>,
	/// The group that released it.
	pub release_group: Option<String>,
}

impl Sonarr {
	/// Takes one request off `permit` for `operation` at this Sonarr, aimed at `kind`'s `id`.
	pub(super) fn spend(
		&self,
		permit: &WritePermit,
		operation: &str,
		(kind, id): (&str, &str),
	) -> Result<WriteSpend, Error> {
		permit
			.take(operation, &self.base.id().instance, (kind, id))
			.map_err(|refusal| Error::Invalid(refusal.as_str()))
	}

	/// The files Sonarr offers for manual import from the download `download_id`, files it
	/// already imported included. Never cached.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn manual_import_candidates(
		&self,
		download_id: &str,
		deadline: Instant,
	) -> Result<Vec<ManualImportItem>, Error> {
		self.base
			.client()
			.json(
				Request::get("/api/v3/manualimport")
					.query("downloadId", download_id)
					.query("filterExistingFiles", false),
				deadline,
			)
			.await
	}

	/// What Sonarr's parser makes of the name `title`. Sonarr may ask its own metadata source
	/// about it. Never cached.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn parse(&self, title: &str, deadline: Instant) -> Result<ParsedName, Error> {
		self.base
			.client()
			.json(
				Request::get("/api/v3/parse").query("title", title),
				deadline,
			)
			.await
	}

	/// The episodes of one series as Sonarr has them now: what a read-back after an import asks.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn episodes_now(
		&self,
		series_id: i64,
		deadline: Instant,
	) -> Result<Vec<Episode>, Error> {
		self.base
			.client()
			.json(
				Request::get("/api/v3/episode").query("seriesId", series_id),
				deadline,
			)
			.await
	}

	/// The queue rows of the download `download_id`, from a queue read no older than its freshness
	/// window. A download of a pack has a row per episode.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn queue_rows(
		&self,
		download_id: &str,
		deadline: Instant,
	) -> Result<Vec<QueueItem>, Error> {
		let all = self.queue(deadline).await?;

		Ok(all
			.records
			.iter()
			.filter(|row| {
				row.download_id
					.as_deref()
					.is_some_and(|id| id.eq_ignore_ascii_case(download_id))
			})
			.cloned()
			.collect())
	}

	/// The queue rows of the download `download_id` as Sonarr has them now, read past the
	/// freshness window. [`Paged::shift_seen`](crate::paging::Paged::shift_seen) is kept: a read
	/// that saw the queue shift may have missed one of them.
	///
	/// # Errors
	///
	/// Any [`Error`] of a page's request.
	pub async fn queue_rows_now(
		&self,
		download_id: &str,
		deadline: Instant,
	) -> Result<crate::paging::Paged<QueueItem>, Error> {
		let all = self.queue_now(deadline).await?;

		Ok(crate::paging::Paged {
			records: all
				.records
				.iter()
				.filter(|row| {
					row.download_id
						.as_deref()
						.is_some_and(|id| id.eq_ignore_ascii_case(download_id))
				})
				.cloned()
				.collect(),
			shift_seen: all.shift_seen,
			walks: all.walks,
		})
	}

	/// Queues one `ManualImport` command for `files`, which all belong to one series: one `POST
	/// /api/v3/command`. With `download_id` the files are of that download and the permit is for
	/// it ([`target::DOWNLOAD`]); without, the permit is for the series ([`target::SERIES`]).
	/// Sonarr answers with the command as queued; whether the files landed is read from the
	/// episodes after, or [`Sonarr::command`] follows it.
	///
	/// The kept episodes and episode files of the series, and the kept missing episodes, are
	/// dropped.
	///
	/// # Errors
	///
	/// [`Error::Invalid`], and nothing sent, when `files` is empty, its files name more than one
	/// series or an id that is not positive, a file has no path or no episode, or the permit
	/// refuses. Any [`Error`] of the request.
	pub async fn manual_import(
		&self,
		permit: &WritePermit,
		download_id: Option<&str>,
		files: &[ImportFile],
		mode: ImportMode,
		deadline: Instant,
	) -> Result<Command, Error> {
		let series_id = one_series(files)?;
		let series = series_id.to_string();
		let spend = match download_id {
			Some(download) => self.spend(
				permit,
				operation::MANUAL_IMPORT,
				(target::DOWNLOAD, download),
			)?,
			None => self.spend(permit, operation::MANUAL_IMPORT, (target::SERIES, &series))?,
		};
		let files: Vec<Value> = files
			.iter()
			.map(|file| import_file(file, download_id))
			.collect();
		let request = Request::write(spend, Method::POST, "/api/v3/command").json(&json!({
			"name": "ManualImport",
			"importMode": mode.as_str(),
			"files": files,
		}));
		let queued = self.base.client().json(request, deadline).await;

		self.episodes.invalidate(&series_id);
		self.episode_files.invalidate(&series_id);
		self.missing.invalidate(&());
		queued
	}

	/// Removes the queue row `queue_id` of the download `download_id` from Sonarr's queue and
	/// keeps the download and its data in the client. With `blocklist` the release goes on
	/// Sonarr's blocklist. Sonarr does not search on its own after it: a search is its own
	/// action. The row is read first: one that is not of that download is not touched.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] when the permit refuses or the row is not the download's, or any
	/// [`Error`] of the requests.
	pub async fn release(
		&self,
		permit: &WritePermit,
		download_id: &str,
		queue_id: i64,
		blocklist: bool,
		deadline: Instant,
	) -> Result<(), Error> {
		permit
			.check(
				operation::RELEASE,
				&self.base.id().instance,
				(target::DOWNLOAD, download_id),
			)
			.map_err(|refusal| Error::Invalid(refusal.as_str()))?;

		let rows = self.queue_rows(download_id, deadline).await?;

		if !rows.iter().any(|row| row.id == queue_id) {
			return Err(Error::Invalid("the queue row is not of the download"));
		}

		let spend = self.spend(permit, operation::RELEASE, (target::DOWNLOAD, download_id))?;

		self.base
			.client()
			.send(
				Request::write(spend, Method::DELETE, format!("/api/v3/queue/{queue_id}"))
					.query("removeFromClient", false)
					.query("blocklist", blocklist)
					.query("skipRedownload", true),
				deadline,
			)
			.await
			.map(drop)
	}

	/// Asks Sonarr to search for the one episode `episode_id`.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] when the permit refuses, or any [`Error`] of the request.
	pub async fn search_episode(
		&self,
		permit: &WritePermit,
		episode_id: i64,
		deadline: Instant,
	) -> Result<Command, Error> {
		let id = episode_id.to_string();
		let spend = self.spend(permit, operation::SEARCH, (target::EPISODE, &id))?;
		let body = json!({ "name": "EpisodeSearch", "episodeIds": [episode_id] });

		self.base
			.client()
			.json(
				Request::write(spend, Method::POST, "/api/v3/command").json(&body),
				deadline,
			)
			.await
	}

	/// Asks Sonarr to refresh the one series `series_id` from its metadata source.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] when the permit refuses, or any [`Error`] of the request.
	pub async fn refresh_series(
		&self,
		permit: &WritePermit,
		series_id: i64,
		deadline: Instant,
	) -> Result<Command, Error> {
		let id = series_id.to_string();
		let spend = self.spend(permit, operation::REFRESH, (target::SERIES, &id))?;
		let body = json!({ "name": "RefreshSeries", "seriesId": series_id });

		self.base
			.client()
			.json(
				Request::write(spend, Method::POST, "/api/v3/command").json(&body),
				deadline,
			)
			.await
	}
}

/// The one series every file of an import belongs to. An import is admitted for one series, so
/// a list that names two, or none, is refused whole.
fn one_series(files: &[ImportFile]) -> Result<i64, Error> {
	let first = files
		.first()
		.ok_or(Error::Invalid("an import of no file"))?;
	let series_id = positive(first.series_id)?;

	for file in files {
		if file.series_id != series_id {
			return Err(Error::Invalid("an import of files of more than one series"));
		}

		if file.path.is_empty() {
			return Err(Error::Invalid("an import of a file without a path"));
		}

		if file.episode_ids.is_empty() {
			return Err(Error::Invalid("an import of a file of no episode"));
		}

		for &episode_id in &file.episode_ids {
			positive(episode_id)?;
		}
	}

	Ok(series_id)
}

/// One file of the command, with only the fields it has, and the download it is of.
fn import_file(file: &ImportFile, download_id: Option<&str>) -> Value {
	let mut fields = Map::new();

	fields.insert("path".to_owned(), json!(file.path));
	fields.insert("seriesId".to_owned(), json!(file.series_id));
	fields.insert("episodeIds".to_owned(), json!(file.episode_ids));

	if let Some(quality) = &file.quality {
		fields.insert("quality".to_owned(), quality.clone());
	}

	if let Some(languages) = &file.languages {
		fields.insert("languages".to_owned(), languages.clone());
	}

	if let Some(group) = &file.release_group {
		fields.insert("releaseGroup".to_owned(), json!(group));
	}

	if let Some(download) = download_id {
		fields.insert("downloadId".to_owned(), json!(download));
	}

	Value::Object(fields)
}
