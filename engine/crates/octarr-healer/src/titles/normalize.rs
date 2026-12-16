//! Title normalisation: the form in which two titles are compared.

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

/// The years a title suffix is read as a year in, both ends included.
pub(super) const YEARS: std::ops::RangeInclusive<u16> = 1900..=2099;

/// A title reduced to what identifies it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NormalizedTitle {
	/// Lower-case words separated by single spaces: no punctuation, no Latin diacritics, no
	/// leading English article, "&" spelled "and".
	pub key: String,
	/// A year the title ended with, as in "Example Show (2019)". It is not part of the key.
	pub year: Option<u16>,
}

impl NormalizedTitle {
	/// Whether nothing is left to compare. An empty title matches nothing.
	#[must_use]
	pub fn is_empty(&self) -> bool {
		self.key.is_empty()
	}

	/// The words of the key.
	pub(super) fn words(&self) -> impl Iterator<Item = &str> {
		self.key.split(' ').filter(|word| !word.is_empty())
	}
}

/// Appends the case-folded form of `c`. Lower, upper, lower again: the round trip folds the
/// characters whose upper-case form is longer ("ß") or shared (the dotless "ı"), which a single
/// lower-casing leaves apart.
pub(super) fn fold_into(out: &mut String, c: char) {
	for lower in c.to_lowercase() {
		for upper in lower.to_uppercase() {
			out.extend(upper.to_lowercase());
		}
	}
}

/// Latin letters that are single characters in Unicode but two letters, or a plain one, to
/// anyone typing a title.
fn plain_latin(c: char) -> Option<&'static str> {
	Some(match c {
		'æ' => "ae",
		'œ' => "oe",
		'ø' => "o",
		'đ' | 'ð' => "d",
		'ł' => "l",
		'þ' => "th",
		_ => return None,
	})
}

/// Reduces a title to its comparable form: compatibility-decomposed and case-folded, Latin
/// diacritics and the Cyrillic "ё" dots dropped, "&" spelled out, punctuation turned into word
/// breaks (apostrophes into nothing), a trailing year split off, and an English article dropped
/// from the front or from behind a closing comma. An article inside the title stays: it is part
/// of the name.
#[must_use]
pub fn normalize_title(title: &str) -> NormalizedTitle {
	// Folding comes first: case mapping and decomposition do not commute (an upper-cased iota
	// subscript is a letter, and sorts differently among marks), so decomposing first would make
	// the result depend on the case of the input. The second fold is for the letters that only
	// decomposition uncovers, such as the script capitals.
	let mut cased = String::with_capacity(title.len());
	for c in title.chars() {
		fold_into(&mut cased, c);
	}
	let mut folded = String::with_capacity(cased.len());
	for c in cased.nfkd() {
		fold_into(&mut folded, c);
	}

	let mut plain = String::with_capacity(folded.len());
	let mut base: Option<char> = None;
	// Folding can compose again ("İ" lower-cases to "i" and a dot above), hence the second pass.
	for c in folded.nfkd() {
		if is_combining_mark(c) {
			let droppable = match base {
				Some(letter) => letter.is_ascii_alphabetic() || (letter == 'е' && c == '\u{308}'),
				None => true,
			};
			if !droppable {
				plain.push(c);
			}
			continue;
		}
		base = None;
		if let Some(letters) = plain_latin(c) {
			plain.push_str(letters);
			base = Some('a');
		} else if c.is_alphanumeric() {
			plain.push(c);
			base = Some(c);
		} else if c == '&' {
			plain.push_str(" and ");
		} else if c == ',' {
			// Kept for now: the catalogue form of a title hangs its article on one.
			plain.push_str(" , ");
		} else if !matches!(c, '\'' | '’' | '‘' | '`' | 'ʼ') {
			plain.push(' ');
		}
	}

	// An article is dropped only where it is one for sure: at the front, and at the back behind
	// a comma ("Example Show, The"). Anywhere else it tells two titles apart.
	let mut words: Vec<&str> = plain.split_whitespace().collect();
	words.dedup_by(|next, previous| *next == "," && *previous == ",");
	// The catalogue article goes on either side of the year, so that "Example, The (2019)" and
	// "Example 2019, The" both read as the title they would without it.
	drop_catalogue_article(&mut words);
	let mut year = None;
	if words.iter().filter(|word| **word != ",").count() > 1 {
		year = words.last().and_then(|word| parse_year(word));
		if year.is_some() {
			words.pop();
			drop_catalogue_article(&mut words);
		}
	}
	words.retain(|word| *word != ",");
	while words.len() > 1 && words.first().is_some_and(|word| is_article(word)) {
		words.remove(0);
	}

	NormalizedTitle {
		key: words.join(" ").nfc().collect(),
		year,
	}
}

/// Whether two titles are the same title: equal keys, and equal years where both carry one.
#[must_use]
pub fn same_title(a: &NormalizedTitle, b: &NormalizedTitle) -> bool {
	if a.is_empty() || a.key != b.key {
		return false;
	}
	match (a.year, b.year) {
		(Some(left), Some(right)) => left == right,
		_ => true,
	}
}

/// Drops the commas that end the words, and then an article that hangs behind a comma. The
/// pattern asks for a word before that comma, so something is always left.
fn drop_catalogue_article(words: &mut Vec<&str>) {
	while words.last() == Some(&",") {
		words.pop();
	}
	if let [.., _, ",", article] = words.as_slice()
		&& is_article(article)
	{
		words.truncate(words.len() - 2);
	}
}

fn is_article(word: &str) -> bool {
	matches!(word, "a" | "an" | "the")
}

/// Reads four ASCII digits as a year.
pub(super) fn parse_year(word: &str) -> Option<u16> {
	if word.len() != 4 || !word.bytes().all(|byte| byte.is_ascii_digit()) {
		return None;
	}
	word.parse().ok().filter(|year| YEARS.contains(year))
}

#[cfg(test)]
mod tests {
	use super::*;

	fn key(title: &str) -> String {
		normalize_title(title).key
	}

	#[test]
	fn case_punctuation_and_spacing_do_not_matter() {
		let plain = key("example show");

		assert_eq!(key("Example.Show"), plain);
		assert_eq!(key("  EXAMPLE --- show!! "), plain);
		assert_eq!(key("Example: Show"), plain);
	}

	#[test]
	fn latin_diacritics_are_dropped() {
		let composed = key("Éxample Shöw");
		let decomposed = key("E\u{301}xample Sho\u{308}w");

		assert_eq!(composed, "example show");
		assert_eq!(decomposed, "example show");
	}

	#[test]
	fn cyrillic_keeps_its_letters_but_folds_yo() {
		let short_i = key("Пример Зайца");
		let yo = key("Ёмкость");

		assert_eq!(short_i, "пример зайца");
		assert_eq!(yo, "емкость");
	}

	#[test]
	fn a_leading_article_goes_and_ampersand_becomes_and() {
		let with_articles = key("The Example & a Show");
		let trailing = key("Example Show, The");
		let only_articles = key("The A");

		assert_eq!(with_articles, "example and a show");
		assert_eq!(trailing, "example show");
		assert_eq!(only_articles, "a");
	}

	#[test]
	fn an_article_inside_a_title_tells_two_titles_apart() {
		let with = normalize_title("Lift a Lantern");
		let without = normalize_title("Lift Lantern");
		let catalogued = normalize_title("Lift a Lantern, The (2011)");
		let listed = key("Lantern, the Lift");

		assert_eq!(with.key, "lift a lantern");
		assert_eq!(without.key, "lift lantern");
		assert!(!same_title(&with, &without));
		assert_eq!(catalogued.key, "lift a lantern");
		assert_eq!(catalogued.year, Some(2011));
		assert_eq!(listed, "lantern the lift");
	}

	#[test]
	fn apostrophes_join_and_special_letters_spell_out() {
		let possessive = key("Example’s Show");
		let ligature = key("Æxample Straße");

		assert_eq!(possessive, "examples show");
		assert_eq!(ligature, "aexample strasse");
	}

	#[test]
	fn a_trailing_year_is_split_off() {
		let bracketed = normalize_title("Example Show (2019)");
		let bare = normalize_title("Example Show 2019");
		let only_year = normalize_title("2019");
		let not_a_year = normalize_title("Example 3000");

		assert_eq!(
			bracketed,
			NormalizedTitle {
				key: "example show".into(),
				year: Some(2019)
			}
		);
		assert_eq!(bare, bracketed);
		assert_eq!(
			only_year,
			NormalizedTitle {
				key: "2019".into(),
				year: None
			}
		);
		assert_eq!(
			not_a_year,
			NormalizedTitle {
				key: "example 3000".into(),
				year: None
			}
		);
	}

	#[test]
	fn same_title_needs_equal_keys_and_compatible_years() {
		let plain = normalize_title("Example Show");
		let first = normalize_title("Example Show (2019)");
		let second = normalize_title("Example Show (2004)");
		let empty = normalize_title("?!");

		assert!(same_title(&plain, &first));
		assert!(same_title(&first, &plain));
		assert!(!same_title(&first, &second));
		assert!(!same_title(&empty, &empty));
	}
}
