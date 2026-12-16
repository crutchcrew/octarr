//! What the import playbooks need of the arr, as one seam: the reads before and after a write,
//! and the writes themselves, each behind the permit the kernel lent. The live side is Sonarr's
//! tentacle; the tests put an arr of their own behind it.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use octarr_core::actions::{HandlerError, WritePermit};
use octarr_core::service::BoxFuture;
use octarr_tentacles::sonarr::{ImportFile, ImportMode};

/// The arr's id of one episode file.
pub type FileId = i64;

/// Why the arr could not be read or written. The text names what failed, never what the app
/// answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArrError {
	message: String,
	not_sent: bool,
}

impl ArrError {
	/// A failure after which a write may or may not have reached the app.
	pub fn new(message: impl Into<String>) -> Self {
		Self {
			message: message.into(),
			not_sent: false,
		}
	}

	/// A failure before anything left.
	pub fn not_sent(message: impl Into<String>) -> Self {
		Self {
			message: message.into(),
			not_sent: true,
		}
	}
}

impl fmt::Display for ArrError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(&self.message)
	}
}

impl std::error::Error for ArrError {}

impl From<ArrError> for HandlerError {
	fn from(error: ArrError) -> Self {
		if error.not_sent {
			Self::not_sent(error.message)
		} else {
			Self::new(error.message)
		}
	}
}

impl From<octarr_tentacles::http::Error> for ArrError {
	fn from(error: octarr_tentacles::http::Error) -> Self {
		use octarr_tentacles::http::Error;

		let message = format!("the arr did not answer as asked ({:?})", error.class());

		match error {
			Error::Invalid(_)
			| Error::Connect(_)
			| Error::BreakerOpen { .. }
			| Error::Throttled { .. } => Self::not_sent(message),
			_ => Self::new(message),
		}
	}
}

/// Where a command the arr was asked to run stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandState {
	/// Queued or running.
	Waiting,
	/// It ended and says it worked.
	Completed,
	/// It ended and says it failed.
	Failed,
}

/// One file the arr offers for import, as far as a review checks it is still the same.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct OfferedFile {
	/// The full path, as the arr sees it.
	pub path: String,
	/// Its size, in bytes.
	pub size: u64,
}

/// A download's queue rows, read now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueueNow {
	/// The ids of its rows.
	pub rows: Vec<i64>,
	/// Whether the read saw the queue shift while it paged through it: a row may be missing.
	pub shift_seen: bool,
}

impl QueueNow {
	/// Whether the read shows for sure that the queue holds no row of the download.
	#[must_use]
	pub const fn left(&self) -> bool {
		self.rows.is_empty() && !self.shift_seen
	}
}

/// One instance of the arr.
pub trait ImportArr: Send + Sync {
	/// Each episode of `series` and the id of the file it has, `None` for none.
	fn episode_files(
		&self,
		series: i64,
	) -> BoxFuture<'_, Result<BTreeMap<i64, Option<FileId>>, ArrError>>;

	/// The ids of the queue rows of the download `download`.
	fn queue_rows<'a>(&'a self, download: &'a str) -> BoxFuture<'a, Result<Vec<i64>, ArrError>>;

	/// The queue rows of the download `download` as the arr has them now, past any copy kept.
	fn queue_now<'a>(&'a self, download: &'a str) -> BoxFuture<'a, Result<QueueNow, ArrError>>;

	/// The files the arr offers for import from `download`.
	fn offered<'a>(
		&'a self,
		download: &'a str,
	) -> BoxFuture<'a, Result<Vec<OfferedFile>, ArrError>>;

	/// Where the command `id` stands.
	fn command(&self, id: i64) -> BoxFuture<'_, Result<CommandState, ArrError>>;

	/// Starts a manual import of `files` of `download`; the command's id.
	fn import<'a>(
		&'a self,
		permit: &'a WritePermit,
		download: &'a str,
		files: &'a [ImportFile],
		mode: ImportMode,
	) -> BoxFuture<'a, Result<i64, ArrError>>;

	/// Takes the queue row `queue` of `download` out of the queue, its data kept.
	fn release<'a>(
		&'a self,
		permit: &'a WritePermit,
		download: &'a str,
		queue: i64,
		blocklist: bool,
	) -> BoxFuture<'a, Result<(), ArrError>>;

	/// Starts a search for one episode; the command's id.
	fn search<'a>(
		&'a self,
		permit: &'a WritePermit,
		episode: i64,
	) -> BoxFuture<'a, Result<i64, ArrError>>;

	/// Starts a refresh of one series; the command's id.
	fn refresh<'a>(
		&'a self,
		permit: &'a WritePermit,
		series: i64,
	) -> BoxFuture<'a, Result<i64, ArrError>>;

	/// Why an import of the files at `paths`, as the arr names them, into `series` would copy them
	/// rather than link them, or `None` when it is verified to link every one: the arr imports with
	/// hardlinks, and each file and the series' folder are on one filesystem.
	fn hardlink_refusal<'a>(
		&'a self,
		paths: &'a [String],
		series: i64,
	) -> BoxFuture<'a, Result<Option<String>, ArrError>>;

	/// What the arr's own parser, and the metadata it keeps, make of a file named `name`: the
	/// series and its episodes, or `None` when it can't tell.
	fn parsed<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Option<Parsed>, ArrError>>;
}

/// A file name as the arr's parser places it: the series, and the episodes of it.
pub type Parsed = (i64, Vec<i64>);

/// Why an import would copy rather than link, from what the arr says and the filesystem each
/// file to import and the series' folder are on, as the healer sees them: `None` only when every
/// one is known and the same.
#[must_use]
pub fn hardlink_verdict(
	arr_links: bool,
	files: &[Option<u64>],
	library_device: Option<u64>,
) -> Option<String> {
	if !arr_links {
		return Some(
			"The arr copies imported files: hardlinks are off in its media settings.".to_owned(),
		);
	}

	let Some(library) = library_device else {
		return Some("The filesystem of the series' folder can't be read here.".to_owned());
	};

	if files.is_empty() || files.iter().any(Option::is_none) {
		return Some("The filesystem of a file to import can't be read here.".to_owned());
	}

	if files.iter().any(|device| *device != Some(library)) {
		return Some(
			"A file to import is on another filesystem than the series' folder: it would be copied."
				.to_owned(),
		);
	}

	None
}

/// The arr instances, by the names the configuration gives them.
pub trait Arrs: Send + Sync {
	/// The instance called `name`, while it is configured.
	fn arr(&self, name: &str) -> Option<Arc<dyn ImportArr>>;
}
