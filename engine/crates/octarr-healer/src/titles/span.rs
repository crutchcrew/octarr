//! Where in the input a parsed field came from.

/// A half-open byte range of the parsed input. Both ends sit on character boundaries, so
/// [`Span::slice`] is always safe on the string the span was made from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Span {
	/// The first byte of the range.
	pub start: usize,
	/// One past the last byte of the range.
	pub end: usize,
}

impl Span {
	/// A span from `start` up to, not including, `end`.
	#[must_use]
	pub const fn new(start: usize, end: usize) -> Self {
		Self { start, end }
	}

	/// The smallest span that covers both.
	#[must_use]
	pub fn join(self, other: Self) -> Self {
		Self {
			start: self.start.min(other.start),
			end: self.end.max(other.end),
		}
	}

	/// The text the span points at, or an empty string when the span does not fit `input`.
	#[must_use]
	pub fn slice(self, input: &str) -> &str {
		input.get(self.start..self.end).unwrap_or("")
	}
}

/// A value together with the part of the input it was read from, so the UI can show why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spanned<T> {
	/// What was read.
	pub value: T,
	/// Where it was read from.
	pub span: Span,
}

impl<T> Spanned<T> {
	/// Pairs a value with its origin.
	#[must_use]
	pub const fn new(value: T, span: Span) -> Self {
		Self { value, span }
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn slice_is_empty_when_the_span_does_not_fit() {
		let outside = Span::new(2, 40).slice("short");
		let inside_a_character = Span::new(1, 2).slice("ёж");

		assert_eq!(outside, "");
		assert_eq!(inside_a_character, "");
	}

	#[test]
	fn join_covers_both_spans() {
		let joined = Span::new(4, 6).join(Span::new(1, 5));

		assert_eq!(joined, Span::new(1, 6));
	}
}
