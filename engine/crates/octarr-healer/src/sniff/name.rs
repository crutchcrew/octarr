//! What a file name claims.

/// What a file's extension says it is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum NameClass {
	Video,
	Subtitle,
	Audio,
	/// Pictures, cover art among them.
	Image,
	/// Archives and disc images, split volumes included.
	Archive,
	/// Programs, installers, shortcuts and scripts: anything a double click runs.
	Executable,
	/// The text files releases carry: `.nfo`, `.txt`, checksums, recovery and index files.
	Metadata,
	/// An extension of none of the above, or no extension.
	#[default]
	Other,
}

impl NameClass {
	/// Whether a person would take a file of this class for something to watch, listen to or
	/// read: the classes a disguised program pretends to.
	#[must_use]
	pub fn is_media(self) -> bool {
		matches!(
			self,
			Self::Video | Self::Subtitle | Self::Audio | Self::Image | Self::Metadata
		)
	}
}

/// Something about a name that can mislead a person or a program.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NameIssue {
	/// An extension of media in front of the real one, which is not media: `episode.mkv.exe`,
	/// `episode.mkv.rar`. Two media extensions, as in `Film.mkv.mka`, mislead no one.
	DoubleExtension { inner: NameClass },
	/// Dots or spaces at the end, which Windows drops: `episode.exe.` runs as `episode.exe`.
	TrailingDotsOrSpaces,
	/// Control characters: C0, DEL or C1.
	ControlCharacters,
	/// Characters that change the direction text is shown in. A right-to-left override turns
	/// `episode\u{202E}vkm.exe` into what reads as `episodeexe.mkv`.
	BidiControls,
	/// Characters that show as nothing: zero-width spaces and joiners, the byte-order mark, the
	/// soft hyphen.
	InvisibleCharacters,
	/// A character that looks like a dot and is not one: `episode\u{2024}mkv` has no extension.
	LookalikeDot,
	/// Upper and lower case in one extension: `.MkV`. The extension is read without case; the
	/// mix is reported because no tool writes it.
	MixedCaseExtension,
}

/// What a name claims, and how it might mislead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameReport {
	/// The extension the system goes by, in lower case: after trailing dots and spaces are
	/// dropped, without the dot. `None` when there is none, or it is longer than any real one.
	pub extension: Option<String>,
	/// The class of [`NameReport::extension`]: what the system will treat the file as.
	pub class: NameClass,
	/// The class a person reading the name would take the file for: the class of an extension
	/// in front of an executable or unknown one, or of the extension a right-to-left override
	/// shows. The same as [`NameReport::class`] for an honest name.
	pub apparent: NameClass,
	/// The extension marks one part of an archive split across files: `.r00`, `.001`,
	/// `.part02.rar`, `.zip.001`.
	pub split_volume: bool,
	/// Each issue once, in the order of [`NameIssue`].
	pub issues: Vec<NameIssue>,
}

/// A test of one character of a name.
type CharTest = fn(char) -> bool;

/// The longest extension that is read as one. The longest in the tables is five letters.
const MAX_EXTENSION_CHARS: usize = 12;

fn class_of(extension: &str) -> NameClass {
	match extension {
		"mkv" | "mk3d" | "webm" | "mp4" | "m4v" | "mov" | "avi" | "wmv" | "asf" | "flv" | "ts"
		| "m2ts" | "mts" | "m2t" | "mpg" | "mpeg" | "mpe" | "m2v" | "vob" | "ogv" | "ogm"
		| "3gp" | "divx" | "xvid" | "rm" | "rmvb" | "f4v" => NameClass::Video,
		"srt" | "ass" | "ssa" | "sub" | "idx" | "sup" | "vtt" | "smi" | "sami" | "ttml"
		| "dfxp" | "usf" | "mks" => NameClass::Subtitle,
		"mka" | "mp3" | "flac" | "aac" | "ac3" | "eac3" | "dts" | "thd" | "m4a" | "ogg" | "oga"
		| "opus" | "wav" | "wma" | "alac" | "ape" | "wv" | "mpa" => NameClass::Audio,
		"jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "tbn" | "tif" | "tiff" | "avif"
		| "heic" => NameClass::Image,
		"zip" | "rar" | "7z" | "gz" | "tgz" | "bz2" | "tbz" | "tbz2" | "xz" | "txz" | "tar"
		| "zst" | "lz" | "lzma" | "cab" | "arj" | "lzh" | "ace" | "iso" | "img" | "udf" => {
			NameClass::Archive
		}
		"exe" | "scr" | "bat" | "cmd" | "com" | "msi" | "msp" | "ps1" | "psm1" | "vbs" | "vbe"
		| "js" | "jse" | "wsf" | "wsh" | "hta" | "jar" | "lnk" | "url" | "scf" | "pif" | "cpl"
		| "dll" | "reg" | "sh" | "bash" | "zsh" | "command" | "app" | "apk" | "dmg" | "pkg"
		| "deb" | "rpm" | "run" | "appimage" | "py" | "pl" | "rb" => NameClass::Executable,
		"nfo" | "txt" | "sfv" | "md5" | "sha1" | "sha256" | "sha512" | "srr" | "srs" | "par2"
		| "nzb" | "diz" | "log" => NameClass::Metadata,
		_ if split_extension(extension) => NameClass::Archive,
		_ => NameClass::Other,
	}
}

/// `.r00` to `.r99` and `.s00` on for RAR, `.z01` for ZIP, `.001` for any archive cut in parts.
fn split_extension(extension: &str) -> bool {
	match extension.as_bytes() {
		[letter, tens, ones] => {
			(matches!(letter, b'r' | b's' | b'z') || letter.is_ascii_digit())
				&& tens.is_ascii_digit()
				&& ones.is_ascii_digit()
		}
		_ => false,
	}
}

/// `name.part01` in front of `.rar`.
fn part_marker(segment: &str) -> bool {
	segment.strip_prefix("part").is_some_and(|number| {
		!number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
	})
}

fn is_bidi_control(character: char) -> bool {
	matches!(
		character,
		'\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
	)
}

fn is_invisible(character: char) -> bool {
	matches!(
		character,
		'\u{00AD}' | '\u{180E}' | '\u{200B}'..='\u{200D}' | '\u{2060}'..='\u{2064}' | '\u{FEFF}'
	)
}

fn is_lookalike_dot(character: char) -> bool {
	matches!(
		character,
		'\u{2024}' | '\u{FE52}' | '\u{FF0E}' | '\u{3002}' | '\u{FF61}' | '\u{0701}' | '\u{0702}'
	)
}

/// The extension and the rest of a name, without the trailing dots and spaces Windows drops.
pub(super) fn split(name: &str) -> (&str, Option<&str>) {
	let name =
		name.trim_end_matches(|character: char| character == '.' || character.is_whitespace());

	match name.rsplit_once('.') {
		Some((stem, extension)) if !extension.is_empty() => (stem, Some(extension)),
		_ => (name, None),
	}
}

/// The extension in lower case, if it is short enough to be one.
fn lower(extension: Option<&str>) -> Option<String> {
	extension
		.filter(|extension| extension.chars().count() <= MAX_EXTENSION_CHARS)
		.map(str::to_ascii_lowercase)
}

/// The name as a right-to-left override shows it: what follows the override, up to the
/// character that ends it, reads backwards. Other direction controls are dropped. `None` when
/// the name has no override.
fn displayed(name: &str) -> Option<String> {
	let (before, after) = name.split_once('\u{202E}')?;
	let (turned, rest) = after.split_once('\u{202C}').unwrap_or((after, ""));
	let shown = [before, &turned.chars().rev().collect::<String>(), rest].concat();

	Some(
		shown
			.chars()
			.filter(|character| !is_bidi_control(*character))
			.collect(),
	)
}

/// Reads what `name`, a file name without its folders, claims.
#[must_use]
pub fn inspect_name(name: &str) -> NameReport {
	let mut issues = Vec::new();
	let (stem, raw_extension) = split(name);
	let extension = lower(raw_extension);
	let class = extension.as_deref().map_or(NameClass::Other, class_of);

	// The extension in front of this one, and whether it marks a part of a split archive
	let (inner_stem, inner) = split(stem);
	let inner = if inner_stem.is_empty() {
		None
	} else {
		lower(inner)
	};
	// A number in front of the extension is part of the title or the quality far more often
	// than the number of an archive part: `Episode.720.mkv`
	let inner_class = inner
		.as_deref()
		.filter(|inner| !split_extension(inner))
		.map_or(NameClass::Other, class_of);
	let split_volume = (class == NameClass::Archive
		&& extension.as_deref().is_some_and(split_extension))
		|| (extension.as_deref() == Some("rar") && inner.as_deref().is_some_and(part_marker));

	let doubled = inner_class.is_media() && !class.is_media() && inner_class != class;

	if doubled {
		issues.push(NameIssue::DoubleExtension { inner: inner_class });
	}

	if name.ends_with(|character: char| character == '.' || character.is_whitespace()) {
		issues.push(NameIssue::TrailingDotsOrSpaces);
	}

	let checks: [(CharTest, NameIssue); 4] = [
		(char::is_control, NameIssue::ControlCharacters),
		(is_bidi_control, NameIssue::BidiControls),
		(is_invisible, NameIssue::InvisibleCharacters),
		(is_lookalike_dot, NameIssue::LookalikeDot),
	];

	for (check, issue) in checks {
		if name.chars().any(check) {
			issues.push(issue);
		}
	}

	let mixed = raw_extension.is_some_and(|extension| {
		extension
			.chars()
			.any(|character| character.is_ascii_uppercase())
			&& extension
				.chars()
				.any(|character| character.is_ascii_lowercase())
	});

	if mixed {
		issues.push(NameIssue::MixedCaseExtension);
	}

	let shown_class = displayed(name)
		.and_then(|shown| lower(split(&shown).1))
		.map(|extension| class_of(&extension));

	let apparent = match shown_class {
		Some(shown) if shown != NameClass::Other => shown,
		_ if doubled && matches!(class, NameClass::Executable | NameClass::Other) => inner_class,
		_ => class,
	};

	NameReport {
		extension,
		class,
		apparent,
		split_volume,
		issues,
	}
}
