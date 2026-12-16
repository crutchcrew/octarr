//! Splits a name into words and punctuation.
//!
//! Spaces, dots and underscores only separate: they leave no token, so a name reads the same
//! however many of them it has. Every other character that is not part of a word is a token of
//! its own. Two passes over the input, and the only memory is a stack of open brackets.

use unicode_normalization::char::is_combining_mark;

use super::normalize::fold_into;
use super::span::Span;

/// The parser reads this many bytes of a name and reports the rest as cut off. Real names are a
/// few hundred bytes; the cap bounds the work on anything else.
pub(super) const MAX_INPUT_BYTES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TokenKind {
	Word,
	Punct(char),
}

#[derive(Debug, Clone)]
pub(super) struct Token {
	pub kind: TokenKind,
	pub span: Span,
	/// The case-folded text of a word; empty for punctuation.
	pub text: String,
	/// How many paired brackets are open around the token. A bracket carries the depth outside
	/// itself.
	pub depth: u32,
	/// For a bracket with a partner, the index of the partner.
	pub partner: Option<usize>,
}

pub(super) struct Lexed {
	pub tokens: Vec<Token>,
	pub truncated_at: Option<usize>,
}

fn is_soft_separator(c: char) -> bool {
	c.is_whitespace() || matches!(c, '.' | '_')
}

fn is_word_char(c: char) -> bool {
	c.is_alphanumeric() || is_combining_mark(c)
}

fn closer_of(open: char) -> Option<char> {
	Some(match open {
		'[' => ']',
		'(' => ')',
		'{' => '}',
		_ => return None,
	})
}

pub(super) fn lex(input: &str) -> Lexed {
	let (text, truncated_at) = bounded(input);
	let mut tokens: Vec<Token> = Vec::new();
	// Open brackets: the token index and the character that closes it.
	let mut open: Vec<(usize, char)> = Vec::new();
	let mut word: Option<Token> = None;

	for (at, c) in text.char_indices() {
		let end = at + c.len_utf8();
		if is_word_char(c) {
			let token = word.get_or_insert_with(|| Token {
				kind: TokenKind::Word,
				span: Span::new(at, at),
				text: String::new(),
				depth: 0,
				partner: None,
			});
			token.span.end = end;
			fold_into(&mut token.text, c);
			continue;
		}
		tokens.extend(word.take());
		if is_soft_separator(c) {
			continue;
		}

		// Every dash is the same dash.
		let c = if matches!(c, '–' | '—' | '−' | '‐' | '‑') {
			'-'
		} else {
			c
		};
		let index = tokens.len();
		let mut partner = None;
		if let Some(closer) = closer_of(c) {
			open.push((index, closer));
		} else if open.last().is_some_and(|(_, closer)| *closer == c) {
			partner = open.pop().map(|(opener, _)| opener);
		}
		if let Some(opener) = partner.and_then(|opener| tokens.get_mut(opener)) {
			opener.partner = Some(index);
		}
		tokens.push(Token {
			kind: TokenKind::Punct(c),
			span: Span::new(at, end),
			text: String::new(),
			depth: 0,
			partner,
		});
	}
	tokens.extend(word.take());

	// Depth comes second, from the pairs alone: a bracket that never closes is plain
	// punctuation, and nothing after it is "inside".
	let mut depth = 0_u32;
	for (index, token) in tokens.iter_mut().enumerate() {
		match token.partner {
			Some(partner) if partner > index => {
				token.depth = depth;
				depth += 1;
			}
			Some(_) => {
				depth = depth.saturating_sub(1);
				token.depth = depth;
			}
			None => token.depth = depth,
		}
	}

	Lexed {
		tokens,
		truncated_at,
	}
}

/// The part of `input` the parser reads, cut on a character boundary.
fn bounded(input: &str) -> (&str, Option<usize>) {
	if input.len() <= MAX_INPUT_BYTES {
		return (input, None);
	}
	let mut cut = MAX_INPUT_BYTES;
	while cut > 0 && !input.is_char_boundary(cut) {
		cut -= 1;
	}
	(input.get(..cut).unwrap_or(""), Some(cut))
}

#[cfg(test)]
mod tests {
	use super::*;

	fn shapes(input: &str) -> Vec<(String, u32)> {
		lex(input)
			.tokens
			.iter()
			.map(|token| match token.kind {
				TokenKind::Word => (token.text.clone(), token.depth),
				TokenKind::Punct(c) => (c.to_string(), token.depth),
			})
			.collect()
	}

	#[test]
	fn soft_separators_leave_no_tokens() {
		let dotted = shapes("Example.Show_S02E05");
		let spaced = shapes("  Example   Show . S02E05 ");

		assert_eq!(dotted, spaced);
		assert_eq!(dotted.len(), 3);
	}

	#[test]
	fn words_are_folded_and_keep_their_span() {
		let lexed = lex("Ёж STRASSE");
		let first = lexed
			.tokens
			.first()
			.map(|token| (token.text.as_str(), token.span));
		let second = lexed
			.tokens
			.get(1)
			.map(|token| (token.text.as_str(), token.span));

		assert_eq!(first, Some(("ёж", Span::new(0, 4))));
		assert_eq!(second, Some(("strasse", Span::new(5, 12))));
	}

	#[test]
	fn brackets_pair_up_and_count_depth() {
		let lexed = lex("a [b (c)] d");
		let depths: Vec<u32> = lexed.tokens.iter().map(|token| token.depth).collect();
		let partners: Vec<Option<usize>> = lexed.tokens.iter().map(|token| token.partner).collect();

		assert_eq!(depths, [0, 0, 1, 1, 2, 1, 0, 0]);
		assert_eq!(
			partners,
			[None, Some(6), None, Some(5), None, Some(3), Some(1), None]
		);
	}

	#[test]
	fn an_unclosed_bracket_opens_nothing() {
		let lexed = lex("a [b (c] d");
		let depths: Vec<u32> = lexed.tokens.iter().map(|token| token.depth).collect();

		assert_eq!(depths, [0, 0, 0, 0, 0, 0, 0]);
	}

	#[test]
	fn long_input_is_cut_on_a_character_boundary() {
		let input = "ж".repeat(MAX_INPUT_BYTES);
		let lexed = lex(&input);

		assert_eq!(lexed.truncated_at, Some(MAX_INPUT_BYTES));
		assert_eq!(lexed.tokens.len(), 1);
	}
}
