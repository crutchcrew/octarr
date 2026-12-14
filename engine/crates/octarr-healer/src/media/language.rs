//! Track languages in one spelling.
//!
//! Files write a language as an ISO 639-2 code (`ger`, `deu`), as a BCP 47 tag (`de`, `de-AT`) or
//! not at all. [`Language`] keeps what was written and adds one code to compare by.

use std::fmt;

/// ISO 639-1 codes next to their ISO 639-2/T codes, five letters a pair. The common languages of
/// film and television, not the whole standard: a code that is not here keeps its raw value and
/// gets no normalised one.
const TWO_TO_THREE: &str = "\
	afafr sqsqi amamh arara hyhye azaze eueus bebel bnben bsbos bgbul mymya cacat zhzho hrhrv \
	csces dadan nlnld eneng eoepo etest fifin frfra glglg kakat dedeu elell guguj heheb hihin \
	huhun isisl idind gagle itita jajpn knkan kkkaz kmkhm kokor kukur kykir lolao lalat lvlav \
	ltlit mkmkd msmsa mlmal mtmlt mimri mrmar mnmon nenep nonor nbnob nnnno fafas plpol ptpor \
	papan roron rurus srsrp sisin skslk slslv esspa swswa svswe tltgl tatam tetel ththa bobod \
	trtur ukukr ururd uzuzb vivie cycym yiyid zuzul xhxho pspus tgtgk tktuk tttat hahau yoyor \
	igibo sosom lbltz fofao gdgla brbre cocos fyfry mgmlg jvjav susun sasan iwheb inind jiyid";

/// The twenty ISO 639-2 languages with two codes: the bibliographic one next to the terminologic
/// one, six letters a pair. Matroska's older language element uses the bibliographic form.
const BIBLIOGRAPHIC_TO_TERMINOLOGIC: &str = "\
	albsqi armhye baqeus burmya chizho czeces dutnld frefra geokat gerdeu greell iceisl macmkd \
	maomri maymsa perfas rumron sloslk tibbod welcym";

/// The numbered Macintosh language codes that `QuickTime` writes in `mdhd`, from 0 up, as ISO
/// 639-2/T codes. Several numbers name one language in two scripts and share a code.
const MACINTOSH_FROM_0: &str = "\
	eng fra deu ita nld swe spa dan por nor heb jpn ara fin ell isl mlt tur hrv zho urd hin tha \
	kor lit pol hun est lav sme fao fas rus zho nld gle sqi ron ces slk slv yid srp mkd bul ukr \
	bel uzb kaz aze aze hye kat ron kir tgk tuk mon mon pus kur kas snd bod nep san mar ben asm \
	guj pan ori mal kan tam tel sin mya khm lao vie ind tgl msa msa amh tir orm som swa kin run \
	nya mlg epo";

/// The Macintosh language codes from 128 up; 95 to 127 are not assigned.
const MACINTOSH_FROM_128: &str = "\
	cym eus cat lat que grn aym tat uig dzo jav sun glg afr bre iku gla glv gle ton ell kal aze";

/// A language as three lowercase letters: the ISO 639-2/T code, which is also the ISO 639-3 code
/// of the same language.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct LanguageCode([u8; 3]);

impl LanguageCode {
	/// "Undetermined": the file says it does not know.
	pub const UNDETERMINED: Self = Self(*b"und");

	/// The code for three ASCII letters in any case, or `None` for anything else.
	#[must_use]
	pub fn new(letters: &str) -> Option<Self> {
		let bytes: [u8; 3] = letters.as_bytes().try_into().ok()?;

		bytes
			.iter()
			.all(u8::is_ascii_alphabetic)
			.then(|| Self(bytes.map(|byte| byte.to_ascii_lowercase())))
	}

	#[must_use]
	pub fn as_str(&self) -> &str {
		// Three ASCII letters by construction, so the fallback is never taken
		str::from_utf8(&self.0).unwrap_or("und")
	}
}

impl fmt::Debug for LanguageCode {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "LanguageCode({})", self.as_str())
	}
}

impl fmt::Display for LanguageCode {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.as_str())
	}
}

/// Where a track's language came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LanguageSource {
	/// A BCP 47 tag: Matroska's `LanguageBCP47` element or MP4's extended language box.
	Bcp47,
	/// An ISO 639-2 code: Matroska's `Language` element or the packed code of MP4's `mdhd` box.
	Iso639,
	/// The Matroska track has neither element, and the format says that means English. Many
	/// files leave the element out without meaning it, so this is weaker than a written code.
	Implied,
	/// One of the numbered Macintosh language codes of a `QuickTime` `mdhd` box, which
	/// [`Language::raw`] holds in decimal.
	Macintosh,
}

/// The language of a track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Language {
	/// The language to compare by: the primary language of the tag as an ISO 639-2/T code. `None`
	/// when the raw value is not a language this reader can place.
	pub code: Option<LanguageCode>,
	/// The value as the file writes it, cut to [`MAX_TEXT_BYTES`](super::MAX_TEXT_BYTES): region,
	/// script and private subtags are only here.
	pub raw: String,
	pub source: LanguageSource,
}

impl Language {
	/// Reads a language tag or code in any of the spellings files use.
	#[must_use]
	pub fn new(raw: &str, source: LanguageSource) -> Self {
		Self {
			code: normalise(raw),
			raw: raw.to_owned(),
			source,
		}
	}

	/// A numbered Macintosh language code. One without a language assigned keeps its number
	/// and gets no code.
	#[must_use]
	pub(super) fn macintosh(number: u16) -> Self {
		let (table, index) = match number {
			0..128 => (MACINTOSH_FROM_0, number),
			_ => (MACINTOSH_FROM_128, number.saturating_sub(128)),
		};
		let code = table
			.split_ascii_whitespace()
			.nth(usize::from(index))
			.and_then(LanguageCode::new);

		Self {
			code,
			raw: number.to_string(),
			source: LanguageSource::Macintosh,
		}
	}

	/// Whether the file says the language is not known (`und`).
	#[must_use]
	pub fn is_undetermined(&self) -> bool {
		self.code == Some(LanguageCode::UNDETERMINED)
	}
}

/// The value after `key` in a table of fixed-width pairs.
fn lookup(table: &'static str, key: &str, width: usize) -> Option<&'static str> {
	table
		.split_ascii_whitespace()
		.filter(|pair| pair.len() == width)
		.find_map(|pair| pair.strip_prefix(key))
}

fn normalise(raw: &str) -> Option<LanguageCode> {
	let primary = raw
		.trim()
		.split(['-', '_'])
		.next()
		.unwrap_or_default()
		.to_ascii_lowercase();

	match primary.len() {
		2 => LanguageCode::new(lookup(TWO_TO_THREE, &primary, 5)?),
		3 => LanguageCode::new(
			lookup(BIBLIOGRAPHIC_TO_TERMINOLOGIC, &primary, 6).unwrap_or(&primary),
		),
		_ => None,
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn every_spelling_of_a_language_gives_one_code() {
		let rows = [
			("en", "eng"),
			("EN", "eng"),
			("eng", "eng"),
			("en-US", "eng"),
			("en_GB", "eng"),
			("de", "deu"),
			("ger", "deu"),
			("deu", "deu"),
			("fr-CA", "fra"),
			("fre", "fra"),
			("zh-Hans", "zho"),
			("chi", "zho"),
			("pt-BR", "por"),
			("es-419", "spa"),
			("he", "heb"),
			("iw", "heb"),
			("hi", "hin"),
			("in", "ind"),
			("id", "ind"),
			("und", "und"),
			("fil", "fil"),
			(" jpn ", "jpn"),
		];

		for (raw, code) in rows {
			let language = Language::new(raw, LanguageSource::Bcp47);

			assert_eq!(
				language.code.map(|code| code.to_string()).as_deref(),
				Some(code),
				"{raw}"
			);
			assert_eq!(language.raw, raw);
		}
	}

	#[test]
	fn keeps_what_it_cannot_place_without_a_code() {
		for raw in ["", "x", "zz", "english", "e1", "日本語", "-", "en\u{0}g"] {
			assert_eq!(
				Language::new(raw, LanguageSource::Iso639).code,
				None,
				"{raw}"
			);
		}
	}

	#[test]
	fn every_table_entry_is_a_pair_of_codes() {
		for (table, width) in [(TWO_TO_THREE, 5), (BIBLIOGRAPHIC_TO_TERMINOLOGIC, 6)] {
			for pair in table.split_ascii_whitespace() {
				assert_eq!(pair.len(), width, "{pair}");
				assert!(pair.bytes().all(|byte| byte.is_ascii_lowercase()), "{pair}");
			}
		}
	}

	#[test]
	fn every_macintosh_language_code_has_a_place() {
		let rows = [
			(0, Some("eng")),
			(2, Some("deu")),
			(94, Some("epo")),
			(95, None),
		];
		let more = [
			(127, None),
			(128, Some("cym")),
			(150, Some("aze")),
			(151, None),
		];

		for (number, code) in rows.into_iter().chain(more) {
			let language = Language::macintosh(number);

			assert_eq!(
				language.code.map(|code| code.to_string()).as_deref(),
				code,
				"{number}"
			);
			assert_eq!(language.raw, number.to_string());
		}
		assert_eq!(MACINTOSH_FROM_0.split_ascii_whitespace().count(), 95);
		assert_eq!(MACINTOSH_FROM_128.split_ascii_whitespace().count(), 23);
	}

	#[test]
	fn undetermined_is_a_code_of_its_own() {
		assert!(Language::new("und", LanguageSource::Iso639).is_undetermined());
		assert!(!Language::new("eng", LanguageSource::Iso639).is_undetermined());
	}
}
