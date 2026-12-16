//! Sorting the download's files before any mapping: videos to map, files that are not
//! episodes, disc structures and archives.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::model::{ArrCandidate, ContentHint, DownloadFile, ImportInput, Rejection};
use super::plan::{Excluded, Exclusion, SampleSign};
use super::text::{compact, natural, words};

/// A file under this share of the median video size is a sample (`F-I14`), in percent.
pub const SAMPLE_SHARE_PERCENT: u64 = 15;

const VIDEO: &[&str] = &[
	"3gp", "avi", "divx", "flv", "m2ts", "m4v", "mkv", "mov", "mp4", "mpeg", "mpg", "mts", "ogm",
	"ts", "webm", "wmv",
];
const SUBTITLE: &[&str] = &["ass", "idx", "smi", "srt", "ssa", "sub", "sup", "vtt"];
const ARCHIVE: &[&str] = &["7z", "bz2", "gz", "rar", "tar", "tgz", "xz", "zip"];
const DISC_IMAGE: &[&str] = &["img", "iso"];

/// Folders whose videos are extras, compared in compact form.
const EXTRA_FOLDERS: &[&str] = &[
	"behindthescenes",
	"bonus",
	"bonusfeatures",
	"deleted",
	"deletedscenes",
	"extra",
	"extras",
	"featurette",
	"featurettes",
	"interviews",
	"shorts",
	"trailer",
	"trailers",
];

/// Endings of a file name that mark an extra, by the media servers' convention.
const EXTRA_SUFFIXES: &[&str] = &[
	"-behindthescenes",
	"-deleted",
	"-deletedscene",
	"-extra",
	"-featurette",
	"-interview",
	"-scene",
	"-short",
	"-trailer",
];

/// A video file the mapper tries to place.
#[derive(Debug, Clone)]
pub(super) struct Video<'a> {
	/// The path inside the download, with `/` between folders.
	pub path: String,
	/// The file.
	pub file: &'a DownloadFile,
	/// The last part of the path.
	pub name: String,
	/// The name of the folder that stands for this one video, when there is one: the folder a
	/// disc structure sits in, or the parent folder when no other video shares it.
	pub folder: Option<String>,
	/// Whether this is the main stream of a disc structure (`F-I3`).
	pub disc: bool,
	/// Whether its name says sample. It is read only to tell whether it is a cut-off episode
	/// (`F-I17`); otherwise it is left out as a sample.
	pub named_sample: bool,
	/// The arr's candidate for the file.
	pub candidate: Option<&'a ArrCandidate>,
}

impl Video<'_> {
	/// Whether the arr's verdict on the file is "Sample".
	pub fn arr_sample(&self) -> bool {
		self.candidate
			.is_some_and(|candidate| candidate.rejections.contains(&Rejection::Sample))
	}
}

/// The download's files, sorted.
#[derive(Debug, Default)]
pub(super) struct Sorted<'a> {
	/// The videos to map, finished ones only, in natural path order.
	pub videos: Vec<Video<'a>>,
	/// Videos that are still downloading.
	pub pending: Vec<String>,
	/// Files that are not episodes, with the reason.
	pub excluded: Vec<Excluded>,
	/// Disc images and DVD structures: the owner has to deal with them.
	pub disc_images: Vec<String>,
	/// Archives and archive parts.
	pub archives: Vec<String>,
	/// Whether any disc structure was read.
	pub discs: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
	Video,
	BluRayStream,
	DvdPart,
	DiscImage,
	Archive,
	Subtitle,
	Sample,
	Extra,
	Other,
}

/// Normalises a path: `/` between folders, no empty parts.
pub(super) fn clean_path(path: &str) -> String {
	path.split(['/', '\\'])
		.filter(|part| !part.is_empty() && *part != ".")
		.collect::<Vec<_>>()
		.join("/")
}

fn extension(name: &str) -> String {
	name.rsplit_once('.')
		.map_or_else(String::new, |(_, extension)| extension.to_lowercase())
}

fn stem(name: &str) -> &str {
	name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

fn is_archive(extension: &str) -> bool {
	ARCHIVE.contains(&extension)
		|| (extension.len() == 3
			&& extension.starts_with('r')
			&& extension.chars().skip(1).all(|c| c.is_ascii_digit()))
}

/// Where a disc structure starts in `parts`, and which kind of disc it is.
fn disc_root(parts: &[&str], extension: &str) -> Option<(usize, Kind)> {
	let lower: Vec<String> = parts.iter().map(|part| part.to_lowercase()).collect();
	for (index, part) in lower.iter().enumerate() {
		let next = lower.get(index + 1).map(String::as_str);
		if part == "bdmv" && next == Some("stream") && matches!(extension, "m2ts" | "mts") {
			return Some((index, Kind::BluRayStream));
		}
		if part == "video_ts" && matches!(extension, "vob" | "ifo" | "bup") {
			return Some((index, Kind::DvdPart));
		}
	}
	None
}

/// The path up to a disc structure, plus `extra` more parts: 0 for the folder that holds the
/// disc, 1 to include the disc's own folder.
fn disc_prefix(parts: &[&str], extra: usize) -> Option<String> {
	let name = parts.last().copied().unwrap_or_default();
	let (index, _) = disc_root(parts, &extension(name))?;
	Some(
		parts
			.iter()
			.take(index + extra)
			.copied()
			.collect::<Vec<_>>()
			.join("/"),
	)
}

fn kind_of(parts: &[&str], hint: Option<ContentHint>) -> Kind {
	let name = parts.last().copied().unwrap_or_default();
	let extension = extension(name);
	match hint {
		Some(ContentHint::Sample) => return Kind::Sample,
		Some(ContentHint::Extra) => return Kind::Extra,
		Some(ContentHint::Subtitle) => return Kind::Subtitle,
		Some(ContentHint::Archive) => return Kind::Archive,
		Some(ContentHint::DiscImage) => return Kind::DiscImage,
		Some(ContentHint::Metadata | ContentHint::Executable) => return Kind::Other,
		Some(ContentHint::Video | ContentHint::Unknown) | None => {}
	}
	// A disc image is one whatever a look at its bytes says: its video is inside a file system
	// the arr cannot import from.
	if DISC_IMAGE.contains(&extension.as_str()) {
		return Kind::DiscImage;
	}
	if let Some((_, kind)) = disc_root(parts, &extension) {
		return kind;
	}
	if hint == Some(ContentHint::Video) || VIDEO.contains(&extension.as_str()) {
		Kind::Video
	} else if is_archive(&extension) {
		Kind::Archive
	} else if SUBTITLE.contains(&extension.as_str()) {
		Kind::Subtitle
	} else {
		Kind::Other
	}
}

/// Whether the name or a folder says sample: a folder called that, or a file name that starts
/// or ends with the word. Inside a name it may be part of an episode title, so it is not read
/// there.
fn named_sample(parts: &[&str]) -> bool {
	let (name, folders) = parts.split_last().unwrap_or((&"", &[]));
	let folder = folders
		.iter()
		.any(|folder| matches!(compact(folder).as_str(), "sample" | "samples"));
	let words = words(stem(name));
	folder
		|| words.first().is_some_and(|word| word == "sample")
		|| words.last().is_some_and(|word| word == "sample")
}

fn named_extra(parts: &[&str]) -> bool {
	let (name, folders) = parts.split_last().unwrap_or((&"", &[]));
	let folder = folders
		.iter()
		.any(|folder| EXTRA_FOLDERS.contains(&compact(folder).as_str()));
	let lower = stem(name).to_lowercase();
	folder || EXTRA_SUFFIXES.iter().any(|suffix| lower.ends_with(suffix))
}

fn median(mut sizes: Vec<u64>) -> Option<u64> {
	sizes.sort_unstable();
	let middle = sizes.len() / 2;
	match sizes.len() {
		0 => None,
		len if len % 2 == 1 => sizes.get(middle).copied(),
		_ => {
			let low = sizes.get(middle - 1).copied()?;
			let high = sizes.get(middle).copied()?;
			Some(low.midpoint(high))
		}
	}
}

/// Joins the arr's candidates to the download's files.
///
/// The arr gives absolute paths, the downloader paths inside the download. The folder the
/// download sits in is the one most files place it at, counting only files exactly one
/// candidate fits there; a candidate is first joined to the file at exactly that place.
/// Failing that, it is joined by the end of its path, to the longest file path it ends with,
/// and only when no other candidate ends up on the same file.
fn join<'a>(candidates: &'a [ArrCandidate], paths: &[&str]) -> HashMap<String, &'a ArrCandidate> {
	let mut by_name: HashMap<&str, Vec<&str>> = HashMap::new();
	for path in paths {
		let name = path.rsplit('/').next().unwrap_or(path);
		by_name.entry(name).or_default().push(path);
	}
	// Every (candidate, file, folder the download would sit in) that fits.
	let mut fits: Vec<(usize, &str, String)> = Vec::new();
	for (index, candidate) in candidates.iter().enumerate() {
		let theirs = clean_path(&candidate.path);
		let name = theirs.rsplit('/').next().unwrap_or_default();
		for path in by_name.get(name).into_iter().flatten() {
			let root = if theirs == *path {
				Some(String::new())
			} else {
				theirs
					.strip_suffix(path)
					.and_then(|head| head.strip_suffix('/'))
					.map(str::to_owned)
			};
			if let Some(root) = root {
				fits.push((index, path, root));
			}
		}
	}

	// Each file read against each place is one piece of evidence, and only when exactly one
	// candidate fits it there: candidates that collide on a file say nothing about the root.
	let mut matches: HashMap<(&str, &str), usize> = HashMap::new();
	for (_, path, root) in &fits {
		*matches.entry((path, root.as_str())).or_default() += 1;
	}
	let mut votes: HashMap<&str, usize> = HashMap::new();
	for ((_, root), count) in matches {
		if count == 1 {
			*votes.entry(root).or_default() += 1;
		}
	}
	let most = votes.values().copied().max().unwrap_or(0);
	let mut leaders = votes.iter().filter(|(_, count)| **count == most);
	let root = match (leaders.next(), leaders.next()) {
		(Some((root, _)), None) => Some((*root).to_owned()),
		_ => None,
	};

	let mut joined: HashMap<String, Vec<usize>> = HashMap::new();
	let mut used: Vec<bool> = vec![false; candidates.len()];
	for (index, path, at) in &fits {
		if root.as_deref() == Some(at.as_str()) {
			joined.entry((*path).to_owned()).or_default().push(*index);
			if let Some(flag) = used.get_mut(*index) {
				*flag = true;
			}
		}
	}
	// The rest by the end of their path: each candidate to the longest file path it ends with.
	let mut longest: HashMap<usize, &str> = HashMap::new();
	for (index, path, _) in &fits {
		if used.get(*index).copied().unwrap_or(true) {
			continue;
		}
		let entry = longest.entry(*index).or_insert(path);
		if path.len() > entry.len() {
			*entry = path;
		}
	}
	let mut by_suffix: Vec<(usize, &str)> = longest.into_iter().collect();
	by_suffix.sort_unstable();
	// A file joined at the download's own place keeps that candidate.
	let exact: HashSet<String> = joined.keys().cloned().collect();
	for (index, path) in by_suffix {
		if !exact.contains(path) {
			joined.entry(path.to_owned()).or_default().push(index);
		}
	}

	joined
		.into_iter()
		.filter_map(|(path, found)| match found.as_slice() {
			[only] => candidates.get(*only).map(|candidate| (path, candidate)),
			_ => None,
		})
		.collect()
}

/// Whether a video is mapped, and whether its name says sample; or why it is left out.
fn screen(
	parts: &[&str],
	file: &DownloadFile,
	sample_sized: bool,
	candidate: Option<&ArrCandidate>,
) -> Result<bool, Exclusion> {
	// A full-size file the arr rules a sample, or one whose duration is known, may be a cut-off
	// episode (`F-I17`) whatever its name says: the mapper reads it first.
	let suspect = !sample_sized
		&& (file
			.media
			.as_ref()
			.is_some_and(|media| media.duration_seconds.is_some())
			|| candidate
				.is_some_and(|candidate| candidate.rejections.contains(&Rejection::Sample)));
	if named_sample(parts) {
		if suspect {
			Ok(true)
		} else {
			Err(Exclusion::Sample(SampleSign::Name))
		}
	} else if named_extra(parts) {
		Err(Exclusion::Extra)
	} else if sample_sized {
		Err(Exclusion::Sample(SampleSign::Size))
	} else {
		Ok(false)
	}
}

/// Sorts the download's files.
pub(super) fn sort(input: &ImportInput) -> Sorted<'_> {
	let mut files: Vec<(String, &DownloadFile)> = input
		.files
		.iter()
		.map(|file| (clean_path(&file.path), file))
		.collect();
	files.sort_by(|(a, _), (b, _)| natural(a, b));
	let paths: Vec<&str> = files.iter().map(|(path, _)| path.as_str()).collect();
	let joined = join(&input.candidates, &paths);

	let kinds: Vec<Kind> = files
		.iter()
		.map(|(path, file)| kind_of(&path.split('/').collect::<Vec<_>>(), file.hint))
		.collect();
	let median = median(
		files
			.iter()
			.zip(&kinds)
			.filter(|(_, kind)| **kind == Kind::Video)
			.map(|((_, file), _)| file.size)
			.collect(),
	);

	let mut sorted = Sorted::default();
	let mut plain: Vec<(String, &DownloadFile, bool)> = Vec::new();
	// Blu-ray streams by the folder that holds the disc.
	let mut discs: BTreeMap<String, Vec<(String, &DownloadFile)>> = BTreeMap::new();
	for ((path, file), kind) in files.into_iter().zip(kinds) {
		let parts: Vec<&str> = path.split('/').collect();
		let reason = match kind {
			Kind::Sample => Exclusion::Sample(SampleSign::Hint),
			Kind::Extra => Exclusion::Extra,
			Kind::Subtitle => Exclusion::Subtitle,
			Kind::Other => Exclusion::NotVideo,
			Kind::Archive => {
				sorted.archives.push(path.clone());
				Exclusion::Archive
			}
			Kind::DiscImage => {
				sorted.disc_images.push(path.clone());
				Exclusion::DiscImage
			}
			Kind::DvdPart => {
				let root = disc_prefix(&parts, 1).unwrap_or_else(|| path.clone());
				if !sorted.disc_images.contains(&root) {
					sorted.disc_images.push(root);
				}
				Exclusion::DvdStructure
			}
			Kind::BluRayStream => {
				let root = disc_prefix(&parts, 0).unwrap_or_default();
				discs.entry(root).or_default().push((path, file));
				continue;
			}
			Kind::Video => {
				let sample_sized = median.is_some_and(|median| {
					u128::from(file.size) * 100
						< u128::from(median) * u128::from(SAMPLE_SHARE_PERCENT)
				});
				match screen(&parts, file, sample_sized, joined.get(&path).copied()) {
					Ok(named_sample) => {
						plain.push((path, file, named_sample));
						continue;
					}
					Err(reason) => reason,
				}
			}
		};
		sorted.excluded.push(Excluded { path, reason });
	}

	// A folder stands for a video only when no other video shares it.
	let mut per_folder: HashMap<String, usize> = HashMap::new();
	for (path, _, _) in &plain {
		if let Some((folder, _)) = path.rsplit_once('/') {
			*per_folder.entry(folder.to_owned()).or_default() += 1;
		}
	}

	for (path, file, named_sample) in plain {
		let folder = path.rsplit_once('/').and_then(|(folder, _)| {
			(per_folder.get(folder) == Some(&1))
				.then(|| folder.rsplit('/').next().unwrap_or(folder).to_owned())
		});
		let shape = Shape {
			folder,
			disc: false,
			named_sample,
		};
		push_video(&mut sorted, &joined, path, file, shape);
	}

	push_discs(&mut sorted, &joined, discs);
	sorted.videos.sort_by(|a, b| natural(&a.path, &b.path));
	sorted.pending.sort_by(|a, b| natural(a, b));
	sorted
}

/// The main feature of a disc is its largest stream; the rest are menus and extras.
fn push_discs<'a>(
	sorted: &mut Sorted<'a>,
	joined: &HashMap<String, &'a ArrCandidate>,
	discs: BTreeMap<String, Vec<(String, &'a DownloadFile)>>,
) {
	sorted.discs = !discs.is_empty();
	for (root, streams) in discs {
		let main = streams
			.iter()
			.enumerate()
			.max_by(|(i, (_, a)), (j, (_, b))| a.size.cmp(&b.size).then(j.cmp(i)))
			.map(|(index, _)| index);
		for (index, (path, file)) in streams.into_iter().enumerate() {
			if Some(index) == main {
				let folder = root
					.rsplit('/')
					.next()
					.filter(|name| !name.is_empty())
					.map(str::to_owned);
				let shape = Shape {
					folder,
					disc: true,
					named_sample: false,
				};
				push_video(sorted, joined, path, file, shape);
			} else {
				sorted.excluded.push(Excluded {
					path,
					reason: Exclusion::SecondaryDiscStream,
				});
			}
		}
	}
}

fn push_video<'a>(
	sorted: &mut Sorted<'a>,
	joined: &HashMap<String, &'a ArrCandidate>,
	path: String,
	file: &'a DownloadFile,
	shape: Shape,
) {
	if !file.complete {
		sorted.pending.push(path);
		return;
	}
	let candidate = joined.get(&path).copied();
	let name = path.rsplit('/').next().unwrap_or_default().to_owned();
	sorted.videos.push(Video {
		path,
		file,
		name,
		folder: shape.folder,
		disc: shape.disc,
		named_sample: shape.named_sample,
		candidate,
	});
}

/// Where a video stands, as far as the tiers need it.
struct Shape {
	folder: Option<String>,
	disc: bool,
	named_sample: bool,
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn median_of_even_and_odd_lists() {
		assert_eq!(median(vec![]), None);
		assert_eq!(median(vec![5, 1, 9]), Some(5));
		assert_eq!(median(vec![u64::MAX, u64::MAX]), Some(u64::MAX));
		assert_eq!(median(vec![1, 2]), Some(1));
	}

	#[test]
	fn sample_words_count_only_at_the_ends() {
		assert!(named_sample(&["Pack", "grp-sample.mkv"]));
		assert!(named_sample(&["Pack", "Sample", "anything.mkv"]));
		assert!(!named_sample(&["Pack", "The Sample Collector.mkv"]));
	}

	#[test]
	fn archive_parts_are_archives() {
		assert!(is_archive("r07"));
		assert!(is_archive("rar"));
		assert!(!is_archive("rxx"));
	}
}
