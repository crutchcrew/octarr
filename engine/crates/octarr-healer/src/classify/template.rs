//! Templates: the apps' own wording of a message, with a slot wherever the message varies.
//!
//! A template is written as the app's source writes the message, with `{name}` for each value
//! the app fills in: `{quality} is not wanted in profile`. It is read against the words of a
//! message from the start, and it reads the message only if it reads all of it. Fixed text has
//! to stand word for word, in any case and between any punctuation. What stands in a slot is
//! never looked at beyond what it takes to find where the slot ends, so a title or a path
//! cannot make a message read as something else.
//!
//! A slot ends in one of three ways, depending on what it holds ([`Kind`]):
//!
//! - A value the app formats itself, such as a quality, a size or a score, is a few words at
//!   most. The slot is as short as it can be while the next fixed text still follows it.
//! - A list the app joins with commas, such as the names of custom formats, and anything else
//!   the app does not word, such as a title or a path, may be any length. The slot runs to
//!   the first place the next fixed text stands, or to the end of the part when nothing
//!   follows. A value that itself holds the fixed text after it cuts the slot short; the
//!   template then fails to read the message rather than give it a wrong reading.
//!
//! A message that was cut ([`MESSAGE_BYTES`](super::MESSAGE_BYTES)) has no end: its last word
//! may be the start of a longer one. A template that would end where the cut is does not read
//! it.
//!
//! Some log lines join several messages in a list behind a header the line opens with
//! ([`Envelope`]). Each part of the list is then read as a message of its own, and a separator
//! of the list is where one part may end and the next begin. Inside a part, a separator
//! stands only where the template puts the same one, or inside a slot that holds a list the
//! app joins with that separator and that fixed text closes. A slot at the end of a part runs
//! to the next separator. When it could have held that separator, as a title or a list may
//! hold a comma, the part is read but where it ends is not certain, and the list is read no
//! further. A part no template reads ends the list too: after it, a separator may be part of
//! a value and what follows it is not to be trusted. Whatever of the list is left unread is
//! the caller's to report.

use super::text::{Gap, Separator, Word, step, words};

/// What a slot holds, and so how far it reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
	/// A value the app formats itself, of at most `longest` words. It never holds a separator
	/// of the list it stands in.
	Value { longest: usize, shape: Shape },
	/// Values the app joins with commas, of any length: custom formats, languages, file
	/// extensions, episodes. Closed by fixed text, it may hold the commas of a list it stands
	/// in.
	List,
	/// Something of any length that the app does not word: a title, a path, a name. It never
	/// holds a separator of the list it stands in.
	Free,
}

/// What a value looks like, as far as a slot checks it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Shape {
	/// Any words.
	Any,
	/// Digits only, in one or more words: "-9000" reads as `9000`, "1.5" as `1 5`.
	Number,
	/// A number and a unit, as the apps print a size: "1.4 GB".
	Size,
}

/// The units the apps print a size in.
const UNITS: [&str; 11] = [
	"b", "kb", "mb", "gb", "tb", "pb", "kib", "mib", "gib", "tib", "pib",
];

impl Shape {
	fn fits(self, slot: &[Word]) -> bool {
		let digits = |word: &Word| {
			step(1);
			word.text.bytes().all(|byte| byte.is_ascii_digit())
		};
		match self {
			Self::Any => true,
			Self::Number => slot.iter().all(digits),
			Self::Size => slot.split_last().is_some_and(|(unit, number)| {
				step(1);
				!number.is_empty()
					&& UNITS.contains(&unit.text.as_str())
					&& number.iter().all(digits)
			}),
		}
	}
}

/// The slots the dictionary's templates use, by name.
const SLOTS: [(&str, Kind); 23] = [
	("date", value(8, Shape::Any)),
	("episodes", Kind::List),
	("extensions", Kind::List),
	("file", Kind::Free),
	("formats", Kind::List),
	("hint", Kind::Free),
	("indexer", Kind::Free),
	("language", value(4, Shape::Any)),
	("languages", Kind::List),
	("mode", value(3, Shape::Any)),
	("movie", Kind::Free),
	("path", Kind::Free),
	("profile", Kind::Free),
	("quality", value(8, Shape::Any)),
	("reasons", Kind::Free),
	("revision", value(4, Shape::Any)),
	("runtime", value(3, Shape::Any)),
	("score", value(2, Shape::Number)),
	("seeders", value(2, Shape::Number)),
	("size", value(3, Shape::Size)),
	("threshold", value(2, Shape::Number)),
	("title", Kind::Free),
	("upgradable", value(4, Shape::Any)),
];

const fn value(longest: usize, shape: Shape) -> Kind {
	Kind::Value { longest, shape }
}

impl Kind {
	/// The kind of the slot with this name.
	pub(super) fn named(name: &str) -> Option<Self> {
		SLOTS
			.iter()
			.find(|(slot, _)| *slot == name)
			.map(|(_, kind)| *kind)
	}

	/// Two slots with nothing fixed between them are one: a list if either is, free if either
	/// is, and a longer value otherwise.
	const fn and(self, other: Self) -> Self {
		match (self, other) {
			(
				Self::Value { longest: first, .. },
				Self::Value {
					longest: second, ..
				},
			) => Self::Value {
				longest: first.saturating_add(second),
				shape: Shape::Any,
			},
			(Self::List, _) | (_, Self::List) => Self::List,
			_ => Self::Free,
		}
	}

	/// Whether what stands in the slot may hold the separator, so that a separator after it
	/// may belong to it.
	const fn may_hold(self, separator: Separator) -> bool {
		matches!(
			(self, separator),
			(Self::List | Self::Free, Separator::Comma)
		)
	}
}

/// One stretch of a template.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Element {
	/// Words that have to stand as they are, each with the separators the template puts before
	/// it. `anchor` names the stretch among every fixed stretch of the dictionary, so where it
	/// stands in a message is looked up only once.
	Fixed {
		words: Vec<String>,
		gaps: Vec<Gap>,
		anchor: usize,
	},
	/// A slot, with the separators the template puts before it.
	Slot { kind: Kind, gap: Gap },
}

/// A template read into words once, so reading a message does not read it again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Template {
	elements: Vec<Element>,
}

/// The pieces of a written template: its literal text, and the names of its slots.
fn pieces(text: &str) -> Vec<(bool, &str)> {
	let mut pieces = Vec::new();
	let mut rest = text;
	while let Some(open) = rest.find('{') {
		let after = rest.get(open + 1..).unwrap_or_default();
		let Some(close) = after.find('}') else {
			break;
		};
		pieces.push((false, rest.get(..open).unwrap_or_default()));
		pieces.push((true, after.get(..close).unwrap_or_default()));
		rest = after.get(close + 1..).unwrap_or_default();
	}
	pieces.push((false, rest));
	pieces
}

/// The names of the slots of a written template.
#[cfg(test)]
pub(super) fn slot_names(text: &str) -> Vec<&str> {
	pieces(text)
		.into_iter()
		.filter_map(|(slot, piece)| slot.then_some(piece))
		.collect()
}

impl Template {
	/// Reads a written template. Each fixed stretch takes the next number of `anchors`. A slot
	/// with an unknown name is taken as free; a test sees that there is none.
	pub(super) fn parse(text: &str, anchors: &mut usize) -> Self {
		let mut elements: Vec<Element> = Vec::new();
		let mut before = Gap::default();
		for (slot, piece) in pieces(text) {
			if slot {
				let kind = Kind::named(piece).unwrap_or(Kind::Free);
				match elements.last_mut() {
					Some(Element::Slot { kind: first, .. }) => *first = first.and(kind),
					_ => elements.push(Element::Slot { kind, gap: before }),
				}
				continue;
			}
			before = super::text::trailing_gap(piece);
			let read = words(piece);
			if read.is_empty() {
				continue;
			}
			let gaps = read.iter().map(|word| word.gap).collect();
			elements.push(Element::Fixed {
				words: read.into_iter().map(|word| word.text).collect(),
				gaps,
				anchor: *anchors,
			});
			*anchors += 1;
		}
		Self { elements }
	}

	/// Whether the template has a fixed word at all. One that has none would read anything.
	#[cfg(test)]
	pub(super) fn has_fixed_words(&self) -> bool {
		self.elements
			.iter()
			.any(|element| matches!(element, Element::Fixed { .. }))
	}

	/// How far the template reads the part from its start, or `None` when it does not read
	/// it. Each element is read once; a slot followed by fixed text finds its end through the
	/// reading's record of where each fixed stretch stands.
	pub(super) fn read(&self, reading: &mut Reading<'_>, part: Part) -> Option<Reach> {
		self.read_from(reading, part, true)
	}

	/// Whether the template reads a stretch that opens at the start of the part, whether or
	/// not the part ends where the template does. A list slot closed by fixed text may hold
	/// commas, and a comma in it is the app's only when no such stretch opens after it.
	pub(super) fn opens(&self, reading: &mut Reading<'_>, part: Part) -> bool {
		self.read_from(reading, part, false).is_some()
	}

	/// Reads the part from its start: all of it when `whole`, or as far as the template goes
	/// otherwise.
	fn read_from(&self, reading: &mut Reading<'_>, part: Part, whole: bool) -> Option<Reach> {
		let mut at = part.start;
		let mut settled = true;
		let mut crossed = Vec::new();
		let mut elements = self.elements.iter().peekable();
		while let Some(element) = elements.next() {
			match element {
				Element::Fixed { words, gaps, .. } => {
					if !reading.stands(at, words, gaps, part) {
						return None;
					}
					at += words.len();
				}
				Element::Slot { kind, gap } => {
					let start = at;
					if start >= part.limit || !reading.allows(start, *gap, part) {
						return None;
					}
					let next = match elements.peek() {
						Some(Element::Fixed {
							words,
							gaps,
							anchor,
						}) => Some((words.as_slice(), gaps.as_slice(), *anchor)),
						_ => None,
					};
					at = match (*kind, next) {
						(Kind::Value { longest, shape }, next) => reading.value(
							start,
							longest,
							shape,
							next.map(|(words, gaps, _)| (words, gaps)),
							part,
							whole,
						)?,
						(_, Some((words, _, anchor))) => {
							reading.next(anchor, words, start + 1, part.limit)?
						}
						(_, None) => {
							let end = reading.rest(start + 1, part);
							settled = end == part.limit
								|| part
									.separator
									.is_none_or(|separator| !kind.may_hold(separator));
							end
						}
					};
					let may_cross = matches!(kind, Kind::List)
						&& part.separator == Some(Separator::Comma)
						&& next.is_some();
					if reading.separated(start + 1, at, part) {
						if !may_cross {
							return None;
						}
						crossed.push((start + 1, at));
					}
				}
			}
		}
		(!whole || reading.ends_part(at, part)).then_some(Reach {
			end: at,
			settled,
			crossed,
		})
	}
}

/// How far a template reads a part: to `end`, and whether the part surely ends there. It
/// does not when a slot at the end could have held the separator after it. `crossed` holds
/// the stretches of list slots that take in a separator of the list, from the word after
/// the slot's first up to the word after its last, for the caller to see that no other part
/// of the list opens after one of those separators.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Reach {
	pub end: usize,
	pub settled: bool,
	pub crossed: Vec<(usize, usize)>,
}

/// The stretch of a message a template has to read: from `start` up to `limit`, or up to a
/// separator when the message is a list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Part {
	pub start: usize,
	pub limit: usize,
	pub separator: Option<Separator>,
}

/// Where one fixed stretch of the dictionary stands in a message, and how far the last
/// lookup got.
#[derive(Debug, Clone)]
struct Occurrences {
	at: Vec<usize>,
	cursor: usize,
}

/// The words of one message, with a record of where the fixed stretches of the dictionary
/// stand in it, filled in as templates ask for them.
pub(super) struct Reading<'a> {
	words: &'a [Word],
	/// Whether the message was cut, so that its last word is not where it ends.
	open: bool,
	occurrences: Vec<Option<Occurrences>>,
	/// For each word, the first word at or after it that follows a comma, and a line break.
	commas: Vec<usize>,
	lines: Vec<usize>,
}

/// Whether `expected` stands in `words` at `at`, whole, before `limit`.
fn stands_at(words: &[Word], at: usize, expected: &[String], limit: usize) -> bool {
	let end = at.saturating_add(expected.len());
	if end > limit {
		return false;
	}
	let Some(window) = words.get(at..end) else {
		return false;
	};
	window.iter().zip(expected).all(|(word, expected)| {
		step(1);
		word.text == *expected
	})
}

impl<'a> Reading<'a> {
	/// A reading of `words` for a dictionary with `anchors` fixed stretches. `open` says the
	/// message was cut.
	pub(super) fn new(words: &'a [Word], anchors: usize, open: bool) -> Self {
		let following = |separator: Separator| {
			let mut first = vec![words.len(); words.len() + 1];
			for at in (0..words.len()).rev() {
				step(1);
				first[at] = match words.get(at) {
					Some(word) if word.gap.holds(separator) => at,
					_ => first[at + 1],
				};
			}
			first
		};
		Self {
			words,
			open,
			occurrences: vec![None; anchors],
			commas: following(Separator::Comma),
			lines: following(Separator::Line),
		}
	}

	pub(super) const fn words(&self) -> &'a [Word] {
		self.words
	}

	/// Whether `expected` stands at `at`, whole, before `limit`.
	pub(super) fn fixed_at(&self, at: usize, expected: &[String], limit: usize) -> bool {
		stands_at(self.words, at, expected, limit)
	}

	/// The first word at or after `from` that follows the separator, or the end of the
	/// message.
	pub(super) fn following(&self, from: usize, separator: Separator) -> usize {
		let first = match separator {
			Separator::Comma => &self.commas,
			Separator::Line => &self.lines,
		};
		first.get(from).copied().unwrap_or(self.words.len())
	}

	/// Whether the word at `at` may follow what stands before it in the part, given the
	/// separators the template puts there. The first word of a part follows the separator
	/// that opens it.
	fn allows(&self, at: usize, gap: Gap, part: Part) -> bool {
		let Some(separator) = part.separator else {
			return true;
		};
		at == part.start
			|| gap.holds(separator)
			|| self
				.words
				.get(at)
				.is_none_or(|word| !word.gap.holds(separator))
	}

	/// Whether a separator of the part stands before any word from `from` up to `to`.
	fn separated(&self, from: usize, to: usize, part: Part) -> bool {
		part.separator
			.is_some_and(|separator| from < to && self.following(from, separator) < to)
	}

	/// Whether the fixed words `expected` stand at `at` in the part, with no separator before
	/// them that the template does not put there.
	fn stands(&self, at: usize, expected: &[String], gaps: &[Gap], part: Part) -> bool {
		self.fixed_at(at, expected, part.limit)
			&& gaps
				.iter()
				.enumerate()
				.all(|(index, gap)| self.allows(at + index, *gap, part))
	}

	/// The first place at or after `from` where the fixed stretch `anchor`, which is
	/// `expected`, stands whole before `limit`. Every place it stands is found in one pass
	/// over the message the first time it is asked for. A lookup then gallops from where the
	/// last one ended, so a reading that moves forward, as the parts of a list do, costs the
	/// logarithm of how far it moves, and one that goes back starts again from the first
	/// place.
	fn next(
		&mut self,
		anchor: usize,
		expected: &[String],
		from: usize,
		limit: usize,
	) -> Option<usize> {
		let words = self.words;
		let found = self
			.occurrences
			.get_mut(anchor)?
			.get_or_insert_with(|| Occurrences {
				at: (0..words.len())
					.filter(|&at| stands_at(words, at, expected, words.len()))
					.collect(),
				cursor: 0,
			});
		let places = &found.at;
		let behind = found
			.cursor
			.checked_sub(1)
			.and_then(|last| places.get(last))
			.is_some_and(|&last| {
				step(1);
				last < from
			});
		let mut low = if behind { found.cursor } else { 0 };
		// Gallop: double the stride until a place at or after `from`, or the end, is passed.
		let mut stride = 1;
		let mut high = low;
		while let Some(&place) = places.get(high) {
			step(1);
			if place >= from {
				break;
			}
			low = high + 1;
			high = high.saturating_add(stride);
			stride = stride.saturating_mul(2);
		}
		let mut high = high.min(places.len());
		// Then halve: the first place at or after `from` is in `low..=high`.
		while low < high {
			step(1);
			let middle = low + (high - low) / 2;
			if places.get(middle).is_some_and(|&place| place < from) {
				low = middle + 1;
			} else {
				high = middle;
			}
		}
		found.cursor = low;
		let at = *places.get(low)?;
		(at.saturating_add(expected.len()) <= limit).then_some(at)
	}

	/// Where a slot at the end of a part ends: at the next separator of a list, and at the end
	/// of the part otherwise.
	fn rest(&self, from: usize, part: Part) -> usize {
		part.separator.map_or(part.limit, |separator| {
			self.following(from, separator).min(part.limit)
		})
	}

	/// Whether a template that ends at `at` ends the part. The end of a cut message is not an
	/// end: what was cut may go on from there.
	fn ends_part(&self, at: usize, part: Part) -> bool {
		if at == part.limit {
			return !(self.open && part.limit == self.words.len());
		}
		part.separator.is_some_and(|separator| {
			self.words
				.get(at)
				.is_some_and(|word| word.gap.holds(separator))
		})
	}

	/// Where a value slot that starts at `at` ends: as short as it can be while `next`
	/// follows it, or at the end of the part when nothing does.
	fn value(
		&self,
		at: usize,
		longest: usize,
		shape: Shape,
		next: Option<(&[String], &[Gap])>,
		part: Part,
		whole: bool,
	) -> Option<usize> {
		for length in 1..=longest {
			let end = at + length;
			if end > part.limit || self.separated(at + 1, end, part) {
				return None;
			}
			let slot = self.words.get(at..end)?;
			match next {
				Some((fixed, gaps)) => {
					if self.stands(end, fixed, gaps, part) && shape.fits(slot) {
						return Some(end);
					}
				}
				None if !whole || self.ends_part(end, part) => {
					return shape.fits(slot).then_some(end);
				}
				None => {}
			}
		}
		None
	}
}

/// A log line that joins several messages in a list: the words it opens with, the header the
/// list follows, and what closes the line after the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Envelope {
	/// The words the line opens with, when a title or a name stands between them and the
	/// header. `None` when the header itself opens the line.
	lead: Option<Vec<String>>,
	header: Vec<String>,
	trailer: Option<Vec<String>>,
}

/// The slot an envelope's list stands in.
pub(super) const LIST: &str = "{reasons}";

impl Envelope {
	/// Reads a written envelope: a template with `{reasons}` where the list stands. `None`
	/// when it has no list, or no fixed words right before it.
	pub(super) fn parse(text: &str) -> Option<Self> {
		let (before, after) = text.split_once(LIST)?;
		let mut anchors = 0;
		let opening = Template::parse(before, &mut anchors).elements;
		let Some(Element::Fixed { words: header, .. }) = opening.last() else {
			return None;
		};
		let lead = match opening.first() {
			Some(Element::Fixed { words, .. }) if opening.len() > 1 => Some(words.clone()),
			_ => None,
		};
		let trailer: Vec<String> = words(after).into_iter().map(|word| word.text).collect();
		Some(Self {
			lead,
			header: header.clone(),
			trailer: (!trailer.is_empty()).then_some(trailer),
		})
	}

	/// Where the list stands in the line, as the first word of it and the word after it, when
	/// the line is one of these. What stands between the lead and the header is a title or a
	/// name and is never read. The header has to stand in the line once: where it stands
	/// twice, a title or a value holds it and the line cannot be told apart. A trailer has to
	/// close the line, and a cut line has no close.
	pub(super) fn list(&self, reading: &Reading<'_>) -> Option<(usize, usize)> {
		let length = reading.words().len();
		// The line opens with the lead, and a title stands between it and the header; or it
		// opens with the header itself.
		let (opening, earliest) = match &self.lead {
			Some(lead) => (lead, lead.len() + 1),
			None => (&self.header, 0),
		};
		if !reading.fixed_at(0, opening, length) {
			return None;
		}
		let latest = length.checked_sub(self.header.len())?;
		let mut headers =
			(earliest..=latest).filter(|&at| reading.fixed_at(at, &self.header, length));
		let header = headers.next()?;
		if headers.next().is_some() {
			return None;
		}
		let start = header + self.header.len();
		let end = match &self.trailer {
			Some(_) if reading.open => return None,
			Some(trailer) => {
				let at = length.checked_sub(trailer.len())?;
				reading.fixed_at(at, trailer, length).then_some(at)?
			}
			None => length,
		};
		(start < end).then_some((start, end))
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// How far `template` reads `message`, and whether the end is certain. `open` reads the
	/// message as cut.
	fn reach(
		template: &str,
		message: &str,
		separator: Option<Separator>,
		open: bool,
	) -> Option<(usize, bool)> {
		let mut anchors = 0;
		let template = Template::parse(template, &mut anchors);
		let words = words(message);
		let mut reading = Reading::new(&words, anchors, open);
		template
			.read(
				&mut reading,
				Part {
					start: 0,
					limit: words.len(),
					separator,
				},
			)
			.map(|reach| (reach.end, reach.settled))
	}

	fn read(template: &str, message: &str, separator: Option<Separator>) -> Option<usize> {
		reach(template, message, separator, false).map(|(end, _)| end)
	}

	#[test]
	fn a_template_reads_a_message_only_whole_and_from_its_start() {
		let cases = [
			("Sample", "Sample", Some(1)),
			("Sample", "sample.", Some(1)),
			("Sample", "Sample files found", None),
			("Sample", "This is not a Sample", None),
			(
				"{quality} is not wanted in profile",
				"WEBDL-1080p is not wanted in profile",
				Some(7),
			),
			(
				"{quality} is not wanted in profile",
				"is not wanted in profile",
				None,
			),
			(
				"{size} is smaller than minimum allowed {size} (for {title})",
				"1.4 GB is smaller than minimum allowed 2.0 GB (for Example Show)",
				Some(14),
			),
			// A size is a number and a unit, so a title cannot stand in for one.
			(
				"{size} is smaller than minimum allowed {size} (for {title})",
				"Example is smaller than minimum allowed 2.0 GB (for Example Show)",
				None,
			),
			(
				"Custom Formats {formats} have score {score} below Series profile minimum \
				 {score}",
				"Custom Formats x265, Example Format have score -9000 below Series profile \
				 minimum 0",
				Some(13),
			),
			(
				"No files found are eligible for import in {path}",
				"No files found are eligible for import in",
				None,
			),
		];
		for (template, message, expected) in cases {
			assert_eq!(
				read(template, message, None),
				expected,
				"{template} | {message}"
			);
		}
	}

	#[test]
	fn slots_with_nothing_fixed_between_them_are_one() {
		let mut anchors = 0;
		let template = Template::parse("New: [{formats}] ({score}) do not improve", &mut anchors);
		let values = Template::parse("{size} ({score})", &mut anchors);
		let titles = Template::parse("{title} {path}", &mut anchors);

		assert_eq!(
			template.elements,
			[
				Element::Fixed {
					words: vec!["new".to_owned()],
					gaps: vec![Gap::default()],
					anchor: 0,
				},
				Element::Slot {
					kind: Kind::List,
					gap: Gap::default(),
				},
				Element::Fixed {
					words: vec!["do".to_owned(), "not".to_owned(), "improve".to_owned()],
					gaps: vec![Gap::default(); 3],
					anchor: 1,
				},
			]
		);
		assert_eq!(
			values.elements,
			[Element::Slot {
				kind: value(5, Shape::Any),
				gap: Gap::default(),
			}]
		);
		assert_eq!(
			titles.elements,
			[Element::Slot {
				kind: Kind::Free,
				gap: Gap::default(),
			}]
		);
		assert_eq!(anchors, 2);
	}

	#[test]
	fn a_template_keeps_the_separators_it_puts_between_its_words() {
		let mut anchors = 0;
		let template = Template::parse("{language} is wanted, but found {languages}", &mut anchors);
		let before = Template::parse("Episode wasn't requested, {episodes}", &mut anchors);
		let comma = Gap {
			comma: true,
			line: false,
		};

		let Some(Element::Fixed { gaps, .. }) = template.elements.get(1) else {
			panic!("{:?}", template.elements);
		};
		assert_eq!(
			gaps,
			&[Gap::default(), Gap::default(), comma, Gap::default()]
		);
		assert_eq!(
			before.elements.get(1),
			Some(&Element::Slot {
				kind: Kind::List,
				gap: comma,
			})
		);
	}

	#[test]
	fn in_a_list_a_separator_stands_only_where_the_template_allows_it() {
		let comma = Some(Separator::Comma);
		let line = Some(Separator::Line);
		let score =
			"Custom Formats {formats} have score {score} below Series profile minimum {score}";
		let cases = [
			// A part ends at the separator, and it is certain to.
			("Sample", "Sample, Wrong season", comma, Some((1, true))),
			(
				"Wrong season",
				"Wrong season, Sample",
				comma,
				Some((2, true)),
			),
			(
				"{quality} is not wanted in profile",
				"HDTV-720p is not wanted in profile, Sample",
				comma,
				Some((7, true)),
			),
			// No value or fixed text takes in a separator the template does not put there.
			(
				"{quality} is not wanted in profile",
				"Sample, HDTV-720p is not wanted in profile",
				comma,
				None,
			),
			("Wrong season", "Wrong, season", comma, None),
			("Wrong season", "Wrong, season", None, Some((2, true))),
			(
				"Release in queue and Quality Profile '{profile}' does not allow upgrades",
				"Release in queue and Quality Profile 'Example, Wrong season' does not allow \
				 upgrades",
				comma,
				None,
			),
			// The formats are a list the app joins with commas, closed by fixed text; the
			// comma before that text is not the app's.
			(
				score,
				"Custom Formats x, Wrong season, have score -1 below Series profile minimum 0",
				comma,
				None,
			),
			(
				score,
				"Custom Formats x265, Example Format have score -1 below Series profile minimum 0, \
				 Wrong season",
				comma,
				Some((13, true)),
			),
			// A comma the template puts in its own text may stand.
			(
				"{language} is wanted, but found {languages}",
				"English is wanted, but found French",
				comma,
				Some((6, true)),
			),
			// A slot at the end of a part ends at the next separator. Where it could have held
			// that separator, where the part ends is not certain.
			(
				"Unknown Series for file: {file}",
				"Unknown Series for file: Example, Sample",
				comma,
				Some((5, false)),
			),
			(
				"{language} is wanted, but found {languages}",
				"English is wanted, but found French, German",
				comma,
				Some((6, false)),
			),
			(
				"Found executables with extensions: {extensions}",
				"Found executables with extensions: .exe, .scr\nSample",
				line,
				Some((6, true)),
			),
			(
				"Not enough seeders: {seeders}. Minimum seeders: {seeders}",
				"Not enough seeders: 0. Minimum seeders: 1, Sample",
				comma,
				Some((7, true)),
			),
		];
		for (template, message, separator, expected) in cases {
			assert_eq!(
				reach(template, message, separator, false),
				expected,
				"{template} | {message}"
			);
		}
	}

	#[test]
	fn a_cut_message_has_no_end_to_read_up_to() {
		let comma = Some(Separator::Comma);
		let cases = [
			("Sample", "Sample", None, Some(1), None),
			(
				"Unknown Series for file: {file}",
				"Unknown Series for file: example",
				None,
				Some(5),
				None,
			),
			(
				"Not enough seeders: {seeders}. Minimum seeders: {seeders}",
				"Not enough seeders: 0. Minimum seeders: 1",
				None,
				Some(7),
				None,
			),
			// A part that ends at a separator before the cut is read either way.
			(
				"Wrong season",
				"Wrong season, Sample",
				comma,
				Some(2),
				Some(2),
			),
			("Sample", "Sample", comma, Some(1), None),
		];
		for (template, message, separator, whole, cut) in cases {
			let ends = |open| reach(template, message, separator, open).map(|(end, _)| end);

			assert_eq!(ends(false), whole, "{template} | {message}");
			assert_eq!(ends(true), cut, "{template} | {message}");
		}
	}

	#[test]
	fn a_lookup_of_fixed_text_finds_the_first_place_from_any_start() {
		let words = words("a x b x c x d x e x f x g");
		let expected = vec!["x".to_owned()];
		let mut reading = Reading::new(&words, 1, false);
		let naive = |from: usize| {
			(from..words.len()).find(|&at| words.get(at).is_some_and(|word| word.text == "x"))
		};

		for from in [0, 1, 2, 5, 6, 12, 13, 3, 0, 9, 4, 11, 1] {
			let found = reading.next(0, &expected, from, words.len());

			assert_eq!(found, naive(from), "from {from}");
		}
	}

	#[test]
	fn an_envelope_finds_its_list_after_its_one_header_and_before_its_trailer() {
		let release = Envelope::parse(
			"Release '{title}' from '{indexer}' rejected for the following reasons: {reasons}",
		);
		let file = Envelope::parse("File rejected for the following reasons: {reasons}");
		let torrent = Envelope::parse(
			"Torrent for '{title}' rejected: Caution:\n{reasons}. Blocklisting release.",
		);
		let cases = [
			(
				&release,
				"Release 'Example' from 'Indexer' rejected for the following reasons: Wrong season",
				false,
				Some(("wrong", 2)),
			),
			// A title that holds the header makes the line one that cannot be told apart.
			(
				&release,
				"Release 'Example rejected for the following reasons: Sample' from 'Indexer' \
				 rejected for the following reasons: Wrong season",
				false,
				None,
			),
			(
				&file,
				"File rejected for the following reasons: Sample",
				false,
				Some(("sample", 1)),
			),
			(
				&file,
				"File rejected for the following reasons: Episode 1x04 was not found in the \
				 grabbed release: Example File rejected for the following reasons: Sample",
				false,
				None,
			),
			(
				&file,
				"A File rejected for the following reasons: Sample",
				false,
				None,
			),
			(
				&torrent,
				"Torrent for 'Example. Blocklisting release.' rejected: Caution:\nFound \
				 executables with extensions: .exe. Blocklisting release.",
				false,
				Some(("found", 5)),
			),
			// The trailer has to close the line, and a cut line has no close.
			(
				&torrent,
				"Torrent for 'Example' rejected: Caution:\nFound executables with extensions: .exe",
				false,
				None,
			),
			(
				&torrent,
				"Torrent for 'Example' rejected: Caution:\nFound executables with extensions: \
				 .exe. Blocklisting release. Sample",
				false,
				None,
			),
			(
				&torrent,
				"Torrent for 'Example' rejected: Caution:\nFound executables with extensions: \
				 .exe. Blocklisting release.",
				true,
				None,
			),
			(
				&release,
				"Release 'Example' from 'Indexer' rejected for the following reasons:",
				false,
				None,
			),
		];
		for (envelope, line, open, expected) in cases {
			let Some(envelope) = envelope else {
				panic!("the envelope does not parse");
			};
			let words = words(line);
			let reading = Reading::new(&words, 0, open);

			let list = envelope.list(&reading).map(|(start, end)| {
				(
					words.get(start).map_or("", |word| word.text.as_str()),
					end - start,
				)
			});

			assert_eq!(list, expected, "{line}");
		}
	}

	#[test]
	fn every_slot_name_is_in_order() {
		let names: Vec<&str> = SLOTS.iter().map(|(name, _)| *name).collect();
		let mut sorted = names.clone();
		sorted.sort_unstable();

		assert_eq!(names, sorted);
	}
}
