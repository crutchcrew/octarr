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
//! name that is no file's, or when the file it names is, as the disk resolves it, inside the
//! workspace and in a source directory of it, and is nothing the engine keeps.

use std::ffi::OsString;
use std::fs::Metadata;
use std::io::{ErrorKind, Read as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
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

/// Files whose presence makes a directory a workspace's root, as the development server looks
/// for one. A `package.json` with a `workspaces` field does too.
const WORKSPACE_FILES: [&str; 2] = ["pnpm-workspace.yaml", "lerna.json"];

/// How deep the walk of the backup directory goes below it. The backup job writes its copies
/// straight into it; the room below is for what an operator keeps there.
const BACKUP_DEPTH: usize = 4;

/// How many entries the walk of the backup directory reads before it gives up and takes the file
/// for a backup.
const BACKUP_ENTRIES: usize = 4096;

/// What the name of a database ends in by default, and what the copies the backup job writes
/// carry inside theirs.
const DATABASE_SUFFIX: &str = ".db";

/// How a SQLite database starts, whatever its file is called.
const SQLITE_DATABASE: &[u8; 16] = b"SQLite format 3\0";

/// How a SQLite write-ahead log starts: the two byte orders its checksums may be in.
const SQLITE_WAL: [[u8; 4]; 2] = [[0x37, 0x7f, 0x06, 0x82], [0x37, 0x7f, 0x06, 0x83]];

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
	/// The workspace the server's directory is in, as the disk resolves it. `None` when the
	/// directory isn't there: then no file is a module.
	root: Option<PathBuf>,
	database: PathBuf,
	backup_dir: PathBuf,
}

impl DevServer {
	/// A server that runs in `dir`, beside an engine that keeps its database at `database` and
	/// the backups of it in `backup_dir`.
	#[must_use]
	pub fn new(dir: PathBuf, database: PathBuf, backup_dir: PathBuf) -> Self {
		let root = dir
			.canonicalize()
			.ok()
			.map(|dir| workspace_root(&dir).to_path_buf());

		Self {
			dir,
			root,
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
			&& !self.is_backup(&file, &found)
			&& self.is_source(&file)
			&& !holds_sqlite(&file)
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

	/// Whether `file`, as the disk resolves it, is inside the workspace and in a source
	/// directory of it. Only the directories between the workspace's root and the file count:
	/// a checkout under `~/src` doesn't make everything in it source, and a link that leads out
	/// of the workspace, into a `src` of some other checkout, leads to no module.
	fn is_source(&self, file: &Path) -> bool {
		let Some(inside) = self
			.root
			.as_deref()
			.and_then(|root| file.strip_prefix(root).ok())
		else {
			return false;
		};

		inside.parent().is_some_and(|directories| {
			directories.components().any(|directory| {
				directory
					.as_os_str()
					.to_str()
					.is_some_and(|name| SOURCE_DIRECTORIES.contains(&name))
			})
		})
	}

	/// Whether `file` is a backup: in the backup directory, or, under another name, the same
	/// file as one in it, including those the backup job wrote after the engine started.
	fn is_backup(&self, file: &Path, found: &Metadata) -> bool {
		let backups = match std::fs::metadata(&self.backup_dir) {
			Ok(backups) => id_of(&backups),
			// No backup directory, no backups
			Err(error) if error.kind() == ErrorKind::NotFound => return false,
			// One that is there and can't be seen may hold anything
			Err(_) => return true,
		};

		if file
			.ancestors()
			.skip(1)
			.any(|directory| id_at(directory) == Some(backups))
		{
			return true;
		}

		// A file with one name has no other, and its one name is not in the backup directory
		found.nlink() > 1 && holds(&self.backup_dir, id_of(found))
	}
}

/// Whether `file` starts the way a SQLite database or its write-ahead log does. That holds for a
/// copy, a renamed backup or the database of some other program, which no setting and no name
/// gives away. A file that can't be read may be one.
///
/// The file is opened without waiting, and what was opened is asked again whether it is a file:
/// one swapped for a named pipe since it was looked at would otherwise hold the request until
/// something writes to the pipe. Such a thing is no module either.
fn holds_sqlite(file: &Path) -> bool {
	let mut start = Vec::with_capacity(SQLITE_DATABASE.len());
	let read = std::fs::OpenOptions::new()
		.read(true)
		.custom_flags(nix::libc::O_NONBLOCK)
		.open(file)
		.and_then(|opened| {
			if !opened.metadata()?.is_file() {
				return Err(ErrorKind::InvalidInput.into());
			}

			opened
				.take(u64::try_from(SQLITE_DATABASE.len()).unwrap_or(u64::MAX))
				.read_to_end(&mut start)
		});

	read.is_err()
		|| start.starts_with(SQLITE_DATABASE)
		|| SQLITE_WAL.iter().any(|magic| start.starts_with(magic))
}

/// Whether the directory `dir`, or one under it, holds the file `wanted` under some name.
///
/// The walk follows no link, goes [`BACKUP_DEPTH`] directories down and reads at most
/// [`BACKUP_ENTRIES`] entries. Where it can't see everything (a directory it can't read, more
/// than that to read) the answer is yes: a module is refused rather than a backup handed out.
fn holds(dir: &Path, wanted: FileId) -> bool {
	let mut left = BACKUP_ENTRIES;
	let mut pending = vec![(dir.to_path_buf(), 0)];

	while let Some((directory, depth)) = pending.pop() {
		let Ok(entries) = std::fs::read_dir(&directory) else {
			return true;
		};

		for entry in entries {
			let Some(next) = left.checked_sub(1) else {
				return true;
			};
			left = next;

			let Ok(entry) = entry else {
				return true;
			};
			// Of the entry itself: a link is not followed
			let Ok(metadata) = entry.metadata() else {
				return true;
			};

			if metadata.is_file() && id_of(&metadata) == wanted {
				return true;
			}

			if metadata.is_dir() {
				if depth >= BACKUP_DEPTH {
					return true;
				}

				pending.push((entry.path(), depth + 1));
			}
		}
	}

	false
}

/// The root of the workspace `dir` is in, the way the development server finds it: the nearest
/// directory, `dir` included, with a workspace file or a `package.json` that lists workspaces.
/// Without one it is `dir` itself.
fn workspace_root(dir: &Path) -> &Path {
	dir.ancestors()
		.find(|directory| {
			WORKSPACE_FILES
				.iter()
				.any(|name| directory.join(name).is_file())
				|| lists_workspaces(&directory.join("package.json"))
		})
		.unwrap_or(dir)
}

/// Whether the `package.json` at `manifest` has a `workspaces` field that JavaScript takes for
/// true, as the development server asks: `false`, `null`, `0` and `""` don't count.
fn lists_workspaces(manifest: &Path) -> bool {
	std::fs::read(manifest)
		.ok()
		.and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
		.and_then(|manifest| manifest.get("workspaces").map(is_truthy))
		.unwrap_or(false)
}

fn is_truthy(value: &serde_json::Value) -> bool {
	use serde_json::Value;

	match value {
		Value::Null => false,
		Value::Bool(value) => *value,
		Value::Number(number) => number.as_f64().is_some_and(|number| number.abs() > 0.0),
		Value::String(text) => !text.is_empty(),
		Value::Array(_) | Value::Object(_) => true,
	}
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
