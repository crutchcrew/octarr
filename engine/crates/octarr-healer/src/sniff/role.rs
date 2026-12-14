//! What a file is for inside a release folder, from its path alone.

use super::name::{NameClass, inspect_name, split};

/// What a file is for inside a release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
	/// A video that is none of the below: the film or the episode.
	MainFeature,
	/// A short cut of the feature, by its name or its folder. Size is not looked at here; see
	/// [`is_sample_sized`].
	Sample,
	/// Bonus material, by the folders and name suffixes media servers read as extras.
	Extra(ExtraKind),
	/// A file of a Blu-ray or DVD folder structure, which is played as a whole, never alone.
	DiscStructure,
	Subtitle,
	Other,
}

/// The kinds of extras media servers tell apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExtraKind {
	Trailer,
	BehindTheScenes,
	DeletedScene,
	Featurette,
	Interview,
	Scene,
	Short,
	Clip,
	/// `Extras` and `Other`: bonus material of no named kind.
	Other,
}

/// A sample, when the size of the main feature is not known, is under this. Samples run half a
/// minute to two; at the bit rates of 1080p releases that is tens of megabytes, and the shortest
/// feature episodes are hundreds. A 4K remux sample can pass this: give the feature's size.
pub const SAMPLE_MAX_BYTES: u64 = 150 * 1024 * 1024;

/// A sample is at most this fraction of its feature, one eighth: two minutes of a sixteen-minute
/// episode, at the same bit rate.
pub const SAMPLE_FRACTION: u64 = 8;

/// Whether a video of `len` bytes is small enough to be a sample: an eighth of the largest video
/// beside it at most, or under [`SAMPLE_MAX_BYTES`] when there is none to compare with. The
/// caller applies this on top of [`role`], which never looks at sizes.
#[must_use]
pub fn is_sample_sized(len: u64, feature_len: Option<u64>) -> bool {
	match feature_len {
		Some(feature) => len
			.checked_mul(SAMPLE_FRACTION)
			.is_some_and(|scaled| scaled <= feature),
		None => len < SAMPLE_MAX_BYTES,
	}
}

/// Folder names of disc structures: Blu-ray, DVD video and audio, and HD DVD.
const DISC_FOLDERS: [&str; 4] = ["bdmv", "video_ts", "audio_ts", "hvdvd_ts"];

/// Extras folders as Plex, Jellyfin and Emby name them, in lower case with spaces, dashes and
/// underscores taken out.
fn extra_folder(folder: &str) -> Option<ExtraKind> {
	let key: String = folder
		.chars()
		.filter(|character| !matches!(character, ' ' | '-' | '_' | '.'))
		.collect::<String>()
		.to_lowercase();

	Some(match key.as_str() {
		"trailers" | "trailer" => ExtraKind::Trailer,
		"behindthescenes" => ExtraKind::BehindTheScenes,
		"deletedscenes" | "deleted" => ExtraKind::DeletedScene,
		"featurettes" | "featurette" => ExtraKind::Featurette,
		"interviews" | "interview" => ExtraKind::Interview,
		"scenes" => ExtraKind::Scene,
		"shorts" => ExtraKind::Short,
		"clips" => ExtraKind::Clip,
		"extras" | "extra" | "other" | "others" => ExtraKind::Other,
		_ => return None,
	})
}

/// The suffix media servers read after a dash: `Film (2020)-trailer.mkv`.
fn extra_suffix(token: &str) -> Option<ExtraKind> {
	Some(match token {
		"trailer" => ExtraKind::Trailer,
		"behindthescenes" => ExtraKind::BehindTheScenes,
		"deleted" | "deletedscene" => ExtraKind::DeletedScene,
		"featurette" => ExtraKind::Featurette,
		"interview" => ExtraKind::Interview,
		"scene" => ExtraKind::Scene,
		"short" => ExtraKind::Short,
		"clip" => ExtraKind::Clip,
		"extra" | "other" => ExtraKind::Other,
		_ => return None,
	})
}

fn is_delimiter(character: char) -> bool {
	matches!(character, '.' | '-' | '_' | ' ' | '(' | ')' | '[' | ']')
}

/// Whether a name says sample at its start or its end: `sample-title.mkv`, `title.sample.mkv`.
/// The word in the middle of a name is more often part of a title.
fn says_sample(stem: &str) -> bool {
	let stem = stem.to_lowercase();
	let starts = stem
		.strip_prefix("sample")
		.is_some_and(|rest| rest.is_empty() || rest.starts_with(is_delimiter));
	let ends = stem
		.strip_suffix("sample")
		.is_some_and(|rest| rest.is_empty() || rest.ends_with(is_delimiter));

	starts || ends
}

/// What the file at `path` is for in its release. `path` is relative to the release folder, with
/// `/` or `\` between folders, so that every part but the last is a folder inside the release.
#[must_use]
pub fn role(path: &str) -> Role {
	let parts: Vec<&str> = path
		.split(['/', '\\'])
		.filter(|part| !part.is_empty())
		.collect();
	let Some((name, folders)) = parts.split_last() else {
		return Role::Other;
	};
	let report = inspect_name(name);
	// The stem of the same name the extension was read from, trailing dots and spaces gone
	let (stem, _) = split(name);
	let extension = report.extension.as_deref().unwrap_or_default();

	let disc_folder = folders.iter().any(|folder| {
		DISC_FOLDERS
			.iter()
			.any(|disc| folder.eq_ignore_ascii_case(disc))
	});
	let disc_file = extension == "bdmv"
		|| (matches!(extension, "ifo" | "bup" | "vob")
			&& (stem.eq_ignore_ascii_case("video_ts")
				|| stem
					.get(..4)
					.is_some_and(|start| start.eq_ignore_ascii_case("vts_"))));

	if disc_folder || disc_file {
		return Role::DiscStructure;
	}

	let sample_folder = folders.iter().any(|folder| {
		folder.eq_ignore_ascii_case("sample") || folder.eq_ignore_ascii_case("samples")
	});

	if sample_folder || says_sample(stem) {
		return Role::Sample;
	}

	if let Some(kind) = folders.iter().rev().find_map(|folder| extra_folder(folder)) {
		return Role::Extra(kind);
	}

	let suffix = stem
		.rsplit_once('-')
		.and_then(|(_, token)| extra_suffix(&token.trim().to_lowercase()));
	// Jellyfin also takes a file called just `trailer`
	let whole = stem
		.eq_ignore_ascii_case("trailer")
		.then_some(ExtraKind::Trailer);

	if let Some(kind) = suffix.or(whole) {
		return Role::Extra(kind);
	}

	match report.class {
		NameClass::Subtitle => Role::Subtitle,
		NameClass::Video => Role::MainFeature,
		_ => Role::Other,
	}
}
