//! Text helpers: the compact form titles are compared in, fuzzy similarity and natural order.

use std::cmp::Ordering;

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

/// The most characters of a title the fuzzy tier compares. It bounds the work of every
/// comparison; no episode title comes near it. Exact comparisons read the whole title.
pub(super) const MAX_COMPACT: usize = 256;

/// The most words of a name that are read.
const MAX_WORDS: usize = 64;

/// The lowest similarity, in thousandths, a fuzzy title match needs (tier 6).
pub const FUZZY_MIN_PERMILLE: u16 = 900;

/// A title as the mapper compares it: only letters and digits, lower-cased, Latin diacritics
/// dropped. The whole title is kept, so two titles that share a long beginning stay apart.
pub(super) fn compact(text: &str) -> String {
	let mut out = String::new();
	for c in text.nfkd() {
		for lower in c.to_lowercase() {
			if lower.is_alphanumeric() && !is_combining_mark(lower) {
				out.push(lower);
			}
		}
	}
	out
}

/// The words of `text` in compact form, split at anything that is not a letter or a digit.
pub(super) fn words(text: &str) -> Vec<String> {
	text.split(|c: char| !c.is_alphanumeric())
		.map(compact)
		.filter(|word| !word.is_empty())
		.take(MAX_WORDS)
		.collect()
}

/// How alike two compact titles are, in thousandths, by edit distance over the longer one:
/// `1000 - 1000 * distance / longer`. Only a similarity of at least [`FUZZY_MIN_PERMILLE`] is
/// worked out; anything lower is `None`.
///
/// The distance is computed in a band around the diagonal as wide as the edits the threshold
/// allows, so the work is linear in the length; `budget` is the number of cells left to spend,
/// and a comparison that would overspend it is not made: that is the only `Err`. A comparison
/// that spends the budget to the last cell is made, and its answer stands.
pub(super) fn similarity(
	a: &[char],
	b: &[char],
	budget: &mut u64,
) -> Result<Option<u16>, OutOfBudget> {
	let longer = a.len().max(b.len());
	if longer == 0 {
		return Ok(None);
	}
	let allowed = longer * usize::from(1000 - FUZZY_MIN_PERMILLE) / 1000;
	if a.len().abs_diff(b.len()) > allowed {
		return Ok(None);
	}
	let cells = u64::try_from((a.len() + 1) * (2 * allowed + 1)).unwrap_or(u64::MAX);
	if cells > *budget {
		*budget = 0;
		return Err(OutOfBudget);
	}
	*budget -= cells;

	let Some(distance) = banded_distance(a, b, allowed) else {
		return Ok(None);
	};
	let lost = distance * 1000 / longer;
	Ok(u16::try_from(1000 - lost)
		.ok()
		.filter(|permille| *permille >= FUZZY_MIN_PERMILLE))
}

/// A fuzzy comparison the budget had no room for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct OutOfBudget;

/// The edit distance of `a` and `b` when it is at most `band`.
fn banded_distance(a: &[char], b: &[char], band: usize) -> Option<usize> {
	let far = usize::MAX / 2;
	let width = b.len() + 1;
	let mut previous: Vec<usize> = (0..width)
		.map(|j| if j <= band { j } else { far })
		.collect();
	let mut current = vec![far; width];

	for (i, left) in a.iter().enumerate() {
		let row = i + 1;
		let low = row.saturating_sub(band).max(1);
		let high = (row + band).min(b.len());
		// Clear what the band of two rows ago left, so the row reads only its own cells.
		for cell in current
			.iter_mut()
			.take((high + 2).min(width))
			.skip(low.saturating_sub(1))
		{
			*cell = far;
		}
		if let Some(first) = current.first_mut() {
			*first = if row <= band { row } else { far };
		}
		let mut best = current.first().copied().unwrap_or(far);
		for j in low..=high {
			let right = b.get(j - 1);
			let cost = usize::from(right != Some(left));
			let diagonal = previous.get(j - 1).copied().unwrap_or(far) + cost;
			let above = previous.get(j).copied().unwrap_or(far) + 1;
			let beside = current.get(j - 1).copied().unwrap_or(far) + 1;
			let value = diagonal.min(above).min(beside);
			if let Some(cell) = current.get_mut(j) {
				*cell = value;
			}
			best = best.min(value);
		}
		if best > band {
			return None;
		}
		std::mem::swap(&mut previous, &mut current);
	}
	previous
		.get(b.len())
		.copied()
		.filter(|distance| *distance <= band)
}

/// Orders paths as a person would: digit runs by their value, the rest ignoring case.
pub(super) fn natural(a: &str, b: &str) -> Ordering {
	let mut left = Runs::new(a);
	let mut right = Runs::new(b);
	loop {
		match (left.next(), right.next()) {
			(None, None) => return a.cmp(b),
			(None, Some(_)) => return Ordering::Less,
			(Some(_), None) => return Ordering::Greater,
			(Some(one), Some(other)) => {
				let order = match (one, other) {
					(Run::Digits(x), Run::Digits(y)) => {
						let x = x.trim_start_matches('0');
						let y = y.trim_start_matches('0');
						x.len().cmp(&y.len()).then_with(|| x.cmp(y))
					}
					(Run::Digits(_), Run::Text(_)) => Ordering::Less,
					(Run::Text(_), Run::Digits(_)) => Ordering::Greater,
					(Run::Text(x), Run::Text(y)) => x
						.chars()
						.flat_map(char::to_lowercase)
						.cmp(y.chars().flat_map(char::to_lowercase)),
				};
				if order != Ordering::Equal {
					return order;
				}
			}
		}
	}
}

enum Run<'a> {
	Digits(&'a str),
	Text(&'a str),
}

struct Runs<'a> {
	rest: &'a str,
}

impl<'a> Runs<'a> {
	const fn new(text: &'a str) -> Self {
		Self { rest: text }
	}
}

impl<'a> Iterator for Runs<'a> {
	type Item = Run<'a>;

	fn next(&mut self) -> Option<Run<'a>> {
		let first = self.rest.chars().next()?;
		let digits = first.is_ascii_digit();
		let end = self
			.rest
			.char_indices()
			.find(|(_, c)| c.is_ascii_digit() != digits)
			.map_or(self.rest.len(), |(index, _)| index);
		let (run, rest) = self.rest.split_at(end);
		self.rest = rest;
		Some(if digits {
			Run::Digits(run)
		} else {
			Run::Text(run)
		})
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn chars(text: &str) -> Vec<char> {
		compact(text).chars().collect()
	}

	#[test]
	fn compact_keeps_letters_and_digits() {
		assert_eq!(compact("Café: The 2nd Act!"), "cafethe2ndact");
		assert_eq!(compact("Пример — Шоу"), "примершоу");
		assert_eq!(compact(&"a".repeat(1000)).len(), 1000);
	}

	#[test]
	fn similarity_meets_the_threshold_or_says_nothing() {
		let mut budget = u64::MAX;
		let one = chars("The Lantern Keepers Return");
		let typo = chars("The Lantern Keeper Return");
		let other = chars("A Quiet Afternoon Elsewhere");

		assert_eq!(similarity(&one, &one, &mut budget), Ok(Some(1000)));
		assert!(
			similarity(&one, &typo, &mut budget)
				.is_ok_and(|p| p.is_some_and(|p| (900..1000).contains(&p)))
		);
		assert_eq!(similarity(&one, &other, &mut budget), Ok(None));
		assert_eq!(similarity(&[], &[], &mut budget), Ok(None));
	}

	#[test]
	fn similarity_stops_at_the_budget() {
		let one = chars("The Lantern Keepers Return");
		let mut budget = 3;

		assert_eq!(similarity(&one, &one, &mut budget), Err(OutOfBudget));
		assert_eq!(budget, 0);
	}

	#[test]
	fn natural_order_reads_numbers() {
		let mut paths = vec!["Ep 10.mkv", "Ep 2.mkv", "ep 1.mkv", "Ep 02b.mkv"];
		paths.sort_by(|a, b| natural(a, b));

		assert_eq!(paths, ["ep 1.mkv", "Ep 2.mkv", "Ep 02b.mkv", "Ep 10.mkv"]);
	}
}
