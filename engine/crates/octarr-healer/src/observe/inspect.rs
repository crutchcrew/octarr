//! Looks into finished downloads and at the storage, read-only.
//!
//! A finished transfer's folder is walked within a bound: how many files, how deep. Each file
//! gives its size, its link count (a hard link to the library shows as two), and what its first
//! bytes are ([`crate::sniff`]); the largest video's headers are read ([`crate::media`]) to see
//! whether it was cut short. Nothing is opened for writing, and nothing is followed out of the
//! folder: every step is opened from the one above it and a symbolic link is never opened.
//!
//! Every call here blocks on the disk. Run it with `spawn_blocking`.

use std::fs::{self, File};
use std::io::{Seek as _, SeekFrom};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

use nix::dir::Dir;
use nix::fcntl::{OFlag, open, openat};
use nix::sys::stat::{Mode, SFlag, fstat};

use crate::diagnose::Inspection;
use crate::media::{self, Reading};
use crate::sniff::{self, Family, NameClass, Verdict};
use crate::state::{Fact, Timestamp};

/// The most files one download is read for.
pub const MAX_FILES: usize = 256;
/// The deepest folder looked into, below the download's own.
pub const MAX_DEPTH: usize = 6;
/// The most entries read off the listings of one download, whatever they are: a folder of
/// links or sockets ends the walk too.
pub const MAX_ENTRIES: usize = 4 * MAX_FILES;

/// One file of a finished download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileFact {
	/// The path under the download's folder.
	pub path: String,
	pub size: u64,
	/// Hard links to the file, itself included.
	pub links: u64,
	/// What the bytes are: `video`, `archive`, `executable`, `other` and so on.
	pub content: &'static str,
	/// How the bytes and the name compare.
	pub verdict: &'static str,
	/// The length the headers give, for the file whose headers were read.
	pub duration_ms: Option<i64>,
	/// Whether the headers say the file is cut short.
	pub truncated: bool,
}

/// What a finished download holds.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DownloadFacts {
	pub files: Vec<FileFact>,
	/// Whether there were more files than [`MAX_FILES`].
	pub cut: bool,
}

impl DownloadFacts {
	/// What the cause engine reads of it. `finished_at` is when the client says it finished.
	#[must_use]
	pub fn inspection(&self, finished_at: Option<Timestamp>) -> Inspection {
		let video_files = self
			.files
			.iter()
			.filter(|file| file.content == "video")
			.count();

		Inspection {
			dangerous: self
				.files
				.iter()
				.any(|file| file.verdict == "disguised" || file.content == "executable"),
			video_files: u32::try_from(video_files).unwrap_or(u32::MAX),
			expected_files: None,
			archives: u32::try_from(
				self.files
					.iter()
					.filter(|file| file.content == "archive")
					.count(),
			)
			.unwrap_or(u32::MAX),
			disc_structure: self.files.iter().any(|file| {
				let upper = file.path.to_ascii_uppercase();
				upper.contains("BDMV/") || upper.contains("VIDEO_TS/")
			}),
			damaged: self.files.iter().any(|file| file.truncated),
			multi_season: false,
			multi_episode_file: false,
			partly_redundant: false,
			finished_waiting_since: finished_at,
		}
	}

	/// The fewest links any video file has: one means it is in no library yet.
	#[must_use]
	pub fn least_links(&self) -> Option<u32> {
		self.files
			.iter()
			.filter(|file| file.content == "video")
			.map(|file| u32::try_from(file.links).unwrap_or(u32::MAX))
			.min()
	}
}

const fn verdict_name(verdict: Verdict) -> &'static str {
	match verdict {
		Verdict::Consistent => "consistent",
		Verdict::Mismatch => "mismatch",
		Verdict::Disguised => "disguised",
		Verdict::UnknownContent => "unknown",
		Verdict::Empty => "empty",
		Verdict::TooShort => "too_short",
	}
}

const fn family_name(family: Option<Family>, class: NameClass) -> &'static str {
	match (family, class) {
		(Some(Family::Video), _) => "video",
		(Some(Family::Audio), _) => "audio",
		(Some(Family::Image), _) => "image",
		(Some(Family::Executable), _) | (None, NameClass::Executable) => "executable",
		(Some(Family::Archive), _) | (None, NameClass::Archive) => "archive",
		(Some(Family::Subtitle), _) | (None, NameClass::Subtitle) => "subtitle",
		(Some(Family::Text), _) => "text",
		(None, _) => "other",
	}
}

/// A download opened under its folder ([`confined`]): a folder or a single file, held open so
/// that what is read is what was checked, whatever is renamed in the meantime.
#[derive(Debug)]
pub struct Opened {
	fd: OwnedFd,
	/// The last step's name, which a single file is sniffed by.
	name: String,
	is_dir: bool,
}

impl Opened {
	/// The file it holds open, for a reader of its bytes. `None` for a folder.
	#[must_use]
	pub fn into_file(self) -> Option<std::fs::File> {
		(!self.is_dir).then(|| std::fs::File::from(self.fd))
	}
}

/// Flags every open here takes: read only, never through a link, and never waiting on a pipe or
/// a device that would block.
fn flags() -> OFlag {
	OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK
}

/// Whether `part` names one entry of a folder: not empty, not `.` or `..`, and with no
/// separator or nul anywhere in it, a trailing one included.
fn is_entry(part: &str) -> bool {
	!part.is_empty() && part != "." && part != ".." && !part.contains(['/', '\\', '\0'])
}

/// Opens the entry `name` of the folder `dir`, never through a link: a link there fails to
/// open. `None` for anything else that is not a folder or a regular file.
fn open_entry(dir: &impl AsFd, name: &str) -> Option<(OwnedFd, bool)> {
	if !is_entry(name) {
		return None;
	}
	let fd = openat(dir, name, flags(), Mode::empty()).ok()?;
	let kind = SFlag::from_bits_truncate(fstat(&fd).ok()?.st_mode) & SFlag::S_IFMT;
	if kind == SFlag::S_IFDIR {
		Some((fd, true))
	} else if kind == SFlag::S_IFREG {
		Some((fd, false))
	} else {
		None
	}
}

/// The download `parts` names under the folder `root`, opened one step at a time from `root`
/// itself: every part one plain entry (no `..`, `.`, separator or nul, so no trailing `/` that
/// would have a link followed), and no step a link, the last included. The parts come from a
/// download client's save path and transfer name, which octarr does not choose.
#[must_use]
pub fn confined(root: &Path, parts: &[String]) -> Option<Opened> {
	if parts.is_empty() || !parts.iter().all(|part| is_entry(part)) {
		return None;
	}
	let mut at = open(
		root,
		OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC,
		Mode::empty(),
	)
	.ok()?;
	let mut is_dir = true;
	for part in parts {
		// Only a folder has a step below it
		if !is_dir {
			return None;
		}
		let (fd, dir) = open_entry(&at, part)?;
		at = fd;
		is_dir = dir;
	}

	Some(Opened {
		fd: at,
		name: parts.last().cloned().unwrap_or_default(),
		is_dir,
	})
}

/// One regular file found, open, with its path under the download's folder.
struct Found {
	file: File,
	relative: String,
	name: String,
}

/// What a walk did: whether it stopped at a bound, and how many entries it read off the
/// listings, so a test can see it stopped reading when it stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Walked {
	cut: bool,
	entries_read: usize,
}

/// Every regular file under the folder `top`, within the bounds, each opened without following
/// a link. Entries are read off a listing one at a time and opened as they come, so a bound
/// stops the reading at once, whatever the folder holds. A folder below is opened again from
/// `top` one step at a time, so only a few descriptors are open at once however wide the tree
/// is.
fn walk(top: &OwnedFd, mut each: impl FnMut(Found)) -> Walked {
	let mut stack: Vec<Vec<String>> = vec![Vec::new()];
	let mut files = 0_usize;
	let mut folders = 0_usize;
	let mut entries_read = 0_usize;

	while let Some(steps) = stack.pop() {
		let Some(dir) = descend(top, &steps) else {
			continue;
		};
		// The listing takes a descriptor of its own; the entries open from this one
		let Some(mut listing) = dir.try_clone().ok().and_then(|fd| Dir::from_fd(fd).ok()) else {
			continue;
		};

		for entry in listing.iter() {
			entries_read += 1;
			if let Some((name, fd, is_dir)) = entry
				.ok()
				.and_then(|entry| entry.file_name().to_str().ok().map(str::to_owned))
				.filter(|name| is_entry(name))
				.and_then(|name| open_entry(&dir, &name).map(|(fd, is_dir)| (name, fd, is_dir)))
			{
				let mut path = steps.clone();
				path.push(name.clone());
				if !is_dir {
					files += 1;
					each(Found {
						file: File::from(fd),
						relative: path.join("/"),
						name,
					});
				} else if steps.len() < MAX_DEPTH {
					folders += 1;
					stack.push(path);
				}
			}
			// The entry that meets a bound is the last one read: not one more is asked for
			if files >= MAX_FILES || folders >= MAX_FILES || entries_read >= MAX_ENTRIES {
				return Walked {
					cut: true,
					entries_read,
				};
			}
		}
	}

	Walked {
		cut: false,
		entries_read,
	}
}

/// The folder `steps` below `top`, each step opened without following a link.
fn descend(top: &OwnedFd, steps: &[String]) -> Option<OwnedFd> {
	let mut at = top.try_clone().ok()?;
	for step in steps {
		let (fd, is_dir) = open_entry(&at, step)?;
		if !is_dir {
			return None;
		}
		at = fd;
	}
	Some(at)
}

/// What the sniff of one open file found, as the facts give it.
fn fact_of(found: &Found) -> Option<(FileFact, u64)> {
	let meta = found.file.metadata().ok()?;
	let sniffed = sniff::sniff(&found.name, &found.file).ok();
	let content = sniffed.as_ref().map_or("other", |sniffed| {
		family_name(
			sniffed.content.map(sniff::Content::family),
			sniffed.name.class,
		)
	});

	Some((
		FileFact {
			path: found.relative.clone(),
			size: meta.len(),
			links: meta.nlink(),
			content,
			verdict: sniffed
				.as_ref()
				.map_or("unknown", |sniffed| verdict_name(sniffed.verdict)),
			duration_ms: None,
			truncated: false,
		},
		meta.len(),
	))
}

/// What the download `opened` holds: a folder, or a single file.
#[must_use]
pub fn inspect(opened: Opened) -> Option<DownloadFacts> {
	let mut facts = DownloadFacts::default();
	// The largest video, still open, to read its headers once the rest is known
	let mut largest: Option<(String, u64, File)> = None;
	let mut take = |found: Found| {
		let Some((fact, size)) = fact_of(&found) else {
			return;
		};
		if fact.content == "video" && largest.as_ref().is_none_or(|(_, most, _)| size > *most) {
			largest = Some((fact.path.clone(), size, found.file));
		}
		facts.files.push(fact);
	};

	if opened.is_dir {
		facts.cut = walk(&opened.fd, &mut take).cut;
	} else {
		take(Found {
			file: File::from(opened.fd),
			relative: opened.name.clone(),
			name: opened.name,
		});
	}

	// The headers of the largest video say whether the download is whole
	if let Some((path, size, mut file)) = largest
		&& file.seek(SeekFrom::Start(0)).is_ok()
		&& let Ok(reading) = media::read(&file, size)
		&& let Some(fact) = facts.files.iter_mut().find(|fact| fact.path == path)
	{
		if let Some(found) = reading.media() {
			fact.truncated = found.is_truncated();
			fact.duration_ms = found
				.duration
				.and_then(|duration| i64::try_from(duration.as_millis()).ok());
		}
		if matches!(reading, Reading::Unrecognised) {
			fact.verdict = "unknown";
		}
	}

	facts.files.sort_by(|a, b| a.path.cmp(&b.path));
	Some(facts)
}

/// Whether the storage's sentinel file is there. Unknown when no sentinel is set.
#[must_use]
pub fn sentinel(path: Option<&Path>) -> Fact<bool> {
	path.map_or(Fact::Unknown, |path| {
		Fact::Known(fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file()))
	})
}

#[cfg(test)]
mod tests {
	use std::path::PathBuf;
	use std::time::SystemTime;

	use super::*;

	/// A folder of the test's own, removed at the end.
	struct Scratch(PathBuf);

	impl Scratch {
		fn new(name: &str) -> std::io::Result<Self> {
			let stamp = SystemTime::now()
				.duration_since(SystemTime::UNIX_EPOCH)
				.unwrap_or_default()
				.as_nanos();
			let path = std::env::temp_dir().join(format!(
				"octarr-healer-inspect-{}-{name}-{stamp}",
				std::process::id()
			));
			fs::create_dir_all(&path)?;
			Ok(Self(path))
		}
	}

	/// The download at `path`, opened from its parent folder.
	fn look(path: &Path) -> Option<DownloadFacts> {
		let name = path.file_name()?.to_str()?.to_owned();
		confined(path.parent()?, &[name]).and_then(inspect)
	}

	impl Drop for Scratch {
		fn drop(&mut self) {
			let _ = fs::remove_dir_all(&self.0);
		}
	}

	#[test]
	fn a_program_named_like_a_video_is_dangerous() -> std::io::Result<()> {
		let dir = Scratch::new("program")?;
		let download = dir.0.join("Synthetic.Show.S01E01");
		fs::create_dir_all(&download)?;
		let mut program = b"MZ".to_vec();
		program.resize(512, 0);
		fs::write(download.join("Synthetic.Show.S01E01.mkv.exe"), &program)?;

		let facts = look(&download).ok_or_else(|| std::io::Error::other("no facts"))?;
		let inspection = facts.inspection(None);

		assert_eq!(facts.files.len(), 1);
		assert_eq!(facts.files[0].content, "executable");
		assert!(inspection.dangerous);
		assert_eq!(inspection.video_files, 0);
		Ok(())
	}

	#[test]
	fn counts_links_and_finds_a_disc_folder() -> std::io::Result<()> {
		let dir = Scratch::new("disc")?;
		let download = dir.0.join("Synthetic.Disc");
		let stream = download.join("BDMV").join("STREAM");
		fs::create_dir_all(&stream)?;
		fs::write(stream.join("00000.m2ts"), [0x47; 400])?;
		fs::hard_link(stream.join("00000.m2ts"), dir.0.join("library-copy.m2ts"))?;

		let facts = look(&download).ok_or_else(|| std::io::Error::other("no facts"))?;

		assert_eq!(facts.files[0].links, 2);
		assert!(facts.inspection(None).disc_structure);
		Ok(())
	}

	#[test]
	fn the_sentinel_is_unknown_until_one_is_set() -> std::io::Result<()> {
		let dir = Scratch::new("sentinel")?;
		let file = dir.0.join(".sentinel");

		assert_eq!(sentinel(None), Fact::Unknown);
		assert_eq!(sentinel(Some(&file)), Fact::Known(false));
		fs::write(&file, b"")?;
		assert_eq!(sentinel(Some(&file)), Fact::Known(true));
		Ok(())
	}

	#[test]
	fn a_download_that_climbs_or_links_out_is_not_looked_at() -> std::io::Result<()> {
		let dir = Scratch::new("confined")?;
		let root = dir.0.join("done");
		let outside = dir.0.join("elsewhere");
		fs::create_dir_all(root.join("show/inner"))?;
		fs::create_dir_all(&outside)?;
		fs::write(outside.join("secret.mkv"), b"x")?;
		fs::write(root.join("show/inner/episode.mkv"), b"x")?;
		std::os::unix::fs::symlink(&outside, root.join("leaf"))?;
		std::os::unix::fs::symlink(&outside, root.join("show/middle"))?;
		let parts = |parts: &[&str]| {
			parts
				.iter()
				.map(|part| (*part).to_owned())
				.collect::<Vec<_>>()
		};

		let looks = |given: &[&str]| confined(&root, &parts(given)).is_some();

		assert!(looks(&["show", "inner"]));
		assert!(looks(&["show", "inner", "episode.mkv"]));
		let facts = confined(&root, &parts(&["show"]))
			.and_then(inspect)
			.ok_or_else(|| std::io::Error::other("no facts"))?;
		assert_eq!(facts.files.len(), 1);
		assert_eq!(facts.files[0].path, "inner/episode.mkv");

		for climbs in [
			&["..", "elsewhere"][..],
			&["show", "..", "..", "elsewhere"],
			&["show/../../elsewhere"],
			&["/etc"],
			&["."],
			&[],
			&[""],
			&["show", ""],
			&["show\0"],
			&["show\\inner"],
			&["missing"],
			// A file has no step below it
			&["show", "inner", "episode.mkv", "more"],
		] {
			assert!(!looks(climbs), "{climbs:?}");
		}
		// A link at the last step or on the way, with or without a separator after it: a
		// trailing `/` would have the link followed to the folder it names
		for linked in [
			&["leaf"][..],
			&["leaf/"],
			&["leaf//"],
			&["leaf", "secret.mkv"],
			&["leaf/", "secret.mkv"],
			&["show", "middle"],
			&["show", "middle/"],
			&["show", "middle", "secret.mkv"],
			&["show", "middle/", "secret.mkv"],
		] {
			assert!(!looks(linked), "{linked:?}");
		}
		// Even a folder found by walking does not lead through a link inside it
		std::os::unix::fs::symlink(&outside, root.join("show/inner/away"))?;
		let walked = confined(&root, &parts(&["show"]))
			.and_then(inspect)
			.ok_or_else(|| std::io::Error::other("no facts"))?;
		assert_eq!(
			walked
				.files
				.iter()
				.map(|file| file.path.as_str())
				.collect::<Vec<_>>(),
			["inner/episode.mkv"]
		);
		Ok(())
	}

	/// A wide folder of `count` synthetic entries made by `make`, opened as a download, with
	/// how many listing results it takes to come to the `nth` that is neither `.` nor `..`. The
	/// order a listing comes in holds while the folder is left alone.
	fn wide(
		label: &str,
		count: usize,
		make: impl Fn(&Path) -> std::io::Result<()>,
		nth: usize,
	) -> std::io::Result<(Scratch, Opened, usize)> {
		let dir = Scratch::new(label)?;
		let download = dir.0.join("Synthetic.Wide");
		fs::create_dir_all(&download)?;
		for n in 0..count {
			make(&download.join(format!("part-{n:04}")))?;
		}
		let mut listing = Dir::open(&download, OFlag::O_RDONLY, Mode::empty())?;
		let (mut at, mut real) = (0, 0);
		for entry in listing.iter() {
			at += 1;
			let entry = entry?;
			let name = entry.file_name().to_bytes();
			real += usize::from(name != b"." && name != b"..");
			if real == nth {
				break;
			}
		}
		let opened = confined(&dir.0, &["Synthetic.Wide".to_owned()])
			.ok_or_else(|| std::io::Error::other("not opened"))?;
		Ok((dir, opened, at))
	}

	#[test]
	fn a_walk_stops_on_the_file_that_meets_the_bound() -> std::io::Result<()> {
		let (_dir, opened, last) = wide(
			"files",
			MAX_FILES * 4,
			|path| fs::write(path, b"x"),
			MAX_FILES,
		)?;

		let mut found = 0;
		let walked = walk(&opened.fd, |_| found += 1);

		assert_eq!(found, MAX_FILES);
		assert_eq!(
			walked,
			Walked {
				cut: true,
				entries_read: last,
			}
		);
		Ok(())
	}

	#[test]
	fn a_walk_stops_on_the_folder_that_meets_the_bound() -> std::io::Result<()> {
		let (_dir, opened, last) = wide(
			"folders",
			MAX_FILES + 44,
			|path| fs::create_dir(path),
			MAX_FILES,
		)?;

		let mut found = 0;
		let walked = walk(&opened.fd, |_| found += 1);

		assert_eq!(found, 0);
		assert_eq!(
			walked,
			Walked {
				cut: true,
				entries_read: last,
			}
		);
		Ok(())
	}

	#[test]
	fn a_walk_through_links_alone_stops_on_the_entry_bound() -> std::io::Result<()> {
		let outside = Scratch::new("links-outside")?;
		let target = outside.0.join("target.bin");
		fs::write(&target, b"x")?;
		let (_dir, opened, _) = wide(
			"links",
			MAX_ENTRIES + 100,
			|path| std::os::unix::fs::symlink(&target, path),
			1,
		)?;

		let mut found = 0;
		let walked = walk(&opened.fd, |_| found += 1);

		assert_eq!(found, 0);
		assert_eq!(
			walked,
			Walked {
				cut: true,
				entries_read: MAX_ENTRIES,
			}
		);
		Ok(())
	}
}
