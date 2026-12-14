//! What a development server hands a visitor who is not signed in.
//!
//! Its sign-in and set-up pages are made of modules it serves one by one, so those have to pass
//! the gate without a session, as the built assets do. But a development server answers for far
//! more than modules. It reads any file of its workspace by its place on the disk (`/@fs/…`), by
//! a module's name tried as a path under the directory it runs in (`/@id/…`), by a path under
//! that directory, and through whatever links lead there. The database and its backups are in
//! that directory by default.
//!
//! So a request passes here only when it is one of the few modules the two pages ask for by a
//! name that is no file's, or when the file it names is, as the disk resolves it, in a source
//! directory and nothing the engine keeps.

use std::ffi::{OsStr, OsString};
use std::fs::Metadata;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use super::canonical::{decode, is_canonical};

/// The modules the sign-in and set-up pages ask for by a name of the server's own: its client,
/// and the two the toolbar Astro adds to every page starts from. These are all there are in
/// `bun run dev`. They are matched whole: a prefix of them would name files.
const NAMED: [&str; 3] = [
	"/@vite/client",
	"/@id/__x00__astro:toolbar:internal",
	"/@id/astro/runtime/client/dev-toolbar/entrypoint.js",
];

/// Where a file is named by its place on the disk.
const BY_PLACE: &str = "/@fs/";

/// Where a module is named, and the name is tried as a path under the server's directory.
const BY_NAME: &str = "/@id/";

/// Where a file is named by its path under the server's directory.
const UNDER_DIRECTORY: [&str; 2] = ["/src/", "/node_modules/"];

/// The directories whose files are modules: a package's source, and what it depends on.
const SOURCE_DIRECTORIES: [&str; 2] = ["src", "node_modules"];

/// What the name of a database ends in by default, and what the copies the backup job writes
/// carry inside theirs.
const DATABASE_SUFFIX: &str = ".db";

/// What SQLite calls the files it keeps beside a database.
const BESIDE_DATABASE: [&str; 3] = ["-wal", "-shm", "-journal"];

/// Characters whose escapes the server's handlers read two ways: one decodes them, another
/// leaves them as they are. A path that holds such an escape names two files.
const READ_TWO_WAYS: &[u8] = b";?:@&=+$,#";

/// A file as the disk knows it, whatever it is called: under a link, by another case of its name
/// or by a second name, it is the same file.
type FileId = (u64, u64);

fn id_of(found: &Metadata) -> FileId {
	(found.dev(), found.ino())
}

fn id_at(path: &Path) -> Option<FileId> {
	path.metadata().ok().as_ref().map(id_of)
}

/// The development server behind the engine: where it runs, and what of the engine's own it
/// could reach from there.
#[derive(Debug, Clone)]
pub struct DevServer {
	dir: PathBuf,
	database: PathBuf,
	backup_dir: PathBuf,
}

impl DevServer {
	/// A server that runs in `dir`, beside an engine that keeps its database at `database` and
	/// the backups of it in `backup_dir`.
	#[must_use]
	pub const fn new(dir: PathBuf, database: PathBuf, backup_dir: PathBuf) -> Self {
		Self {
			dir,
			database,
			backup_dir,
		}
	}

	/// Whether a visitor who is not signed in may have `path`.
	///
	/// This asks the disk, with a few `stat` calls on the thread that serves the request. Only a
	/// development server gets here, on loopback, with its one developer in front.
	#[must_use]
	pub fn opens(&self, path: &str) -> bool {
		if NAMED.contains(&path) {
			return true;
		}

		let Some(named) = self.file_named(path) else {
			return false;
		};
		// Where the name leads: a link in a source directory can lead anywhere
		let Ok(file) = named.canonicalize() else {
			return false;
		};
		let Ok(found) = file.metadata() else {
			return false;
		};

		found.is_file()
			&& !is_database_name(&file)
			&& !self.is_database(&found)
			&& self.is_source(&file)
	}

	/// The file `path` names to the server, when it names one.
	fn file_named(&self, path: &str) -> Option<PathBuf> {
		// The gate has seen to this already. Asked here again because everything below reads the
		// path as the server does, and may only do so for a path with one reading
		if !is_canonical(path) || path.ends_with('/') {
			return None;
		}

		let (base, name) = if let Some(place) = path.strip_prefix(BY_PLACE) {
			(Path::new("/"), place)
		} else if let Some(name) = path.strip_prefix(BY_NAME) {
			(self.dir.as_path(), name)
		} else if UNDER_DIRECTORY
			.iter()
			.any(|prefix| path.starts_with(prefix))
		{
			(self.dir.as_path(), path.trim_start_matches('/'))
		} else {
			return None;
		};
		let name = decode(name, |byte| READ_TWO_WAYS.contains(&byte))?;

		Some(base.join(name))
	}

	/// Whether `found` is the configured database or a file SQLite keeps beside it, whatever
	/// they are called.
	fn is_database(&self, found: &Metadata) -> bool {
		let beside = BESIDE_DATABASE.iter().map(|suffix| {
			let mut name = OsString::from(self.database.as_os_str());
			name.push(suffix);

			PathBuf::from(name)
		});

		std::iter::once(self.database.clone())
			.chain(beside)
			.any(|kept| id_at(&kept) == Some(id_of(found)))
	}

	/// Whether `file` is in a source directory, and not among the backups.
	///
	/// The directories are counted from the file up to the first one the server's own directory
	/// is in, or is: a checkout under `~/src` doesn't make everything in it source.
	fn is_source(&self, file: &Path) -> bool {
		let own: Vec<FileId> = self.dir.ancestors().filter_map(id_at).collect();
		let backups = id_at(&self.backup_dir);
		let mut left = false;
		let mut in_source = false;

		for directory in file.ancestors().skip(1) {
			let Some(id) = id_at(directory) else {
				return false;
			};

			if backups == Some(id) {
				return false;
			}

			left = left || own.contains(&id);

			if !left && is_named(directory, &SOURCE_DIRECTORIES) {
				in_source = true;
			}
		}

		in_source
	}
}

fn is_named(directory: &Path, names: &[&str]) -> bool {
	directory
		.file_name()
		.and_then(OsStr::to_str)
		.is_some_and(|name| names.contains(&name))
}

/// Whether `file` is called like a database, a file SQLite keeps beside one, or a copy of one:
/// the suffix at the end of the name or before anything that isn't a letter or a digit, in any
/// case. This catches a database that is not the configured one: an old copy, one left by a
/// test. `client.dbus.js` is a module still.
fn is_database_name(file: &Path) -> bool {
	let name = file
		.file_name()
		.map_or_default(|name| name.to_string_lossy().to_ascii_lowercase());

	name.match_indices(DATABASE_SUFFIX).any(|(at, suffix)| {
		name.get(at + suffix.len()..)
			.and_then(|rest| rest.chars().next())
			.is_none_or(|next| !next.is_ascii_alphanumeric())
	})
}

#[cfg(test)]
mod tests;
