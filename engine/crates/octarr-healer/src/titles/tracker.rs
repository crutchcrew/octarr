//! Tracker-style names, as forum-type trackers write them:
//! `Title / Title / S1, 2 / : 1-20 [2001-2002, WEB-DL 1080p] [Tag] Dub + Original + Sub Rus`.
//!
//! The head, up to the first square bracket, holds the titles between slashes and then the
//! seasons and episodes. The bracket block holds years and quality among fields the parser does
//! not know. The tail lists audio and subtitle tracks between plus signs; the shared pass reads
//! it.

use super::lex::TokenKind;
use super::parse::Builder;
use super::span::Spanned;
use super::tag::{ItemKind, bare_episodes};

pub(super) fn assemble(builder: &mut Builder<'_>) {
	let head_end = (0..builder.len())
		.find(|index| {
			builder.token(*index).is_some_and(|token| {
				token.kind == TokenKind::Punct('[') && token.depth == 0 && token.partner.is_some()
			})
		})
		.unwrap_or(builder.len());

	take_titles(builder, head_end);
	take_bare_episodes(builder, head_end);
	take_source_tags(builder, head_end);
}

/// Reads the titles at the start of the head. They end at the first season or episode marker,
/// or with the head.
fn take_titles(builder: &mut Builder<'_>, head_end: usize) {
	let mut segment = 0;
	let mut segment_is_empty = true;
	let mut index = 0;
	while index < head_end {
		let Some(token) = builder.token(index) else {
			break;
		};
		let structural = builder.item_starting_at(index).is_some_and(|item| {
			matches!(
				item.kind,
				ItemKind::Seasons { .. }
					| ItemKind::Episodes(_)
					| ItemKind::CrossSeason
					| ItemKind::Date(_)
			)
		});
		// A segment that is nothing but an episode list: `/ : 1-45` or `/ 1-45`.
		let bare = segment_is_empty && segment > 0 && bare_run(builder, index, head_end).is_some();
		if structural || bare {
			builder.push_title(segment, index);
			return;
		}

		match token.kind {
			TokenKind::Word => segment_is_empty = false,
			TokenKind::Punct('/') if token.depth == 0 => {
				builder.push_title(segment, index);
				builder.claim(index, index);
				segment = index + 1;
				segment_is_empty = true;
			}
			TokenKind::Punct('(') if token.depth == 0 => {
				if let Some(close) = token.partner.filter(|close| *close < head_end) {
					// `Title (2019)` keeps its year: it tells this show from its namesakes.
					// Any other bracket ends the title and is read as tags.
					if !is_year_alone(builder, index, close) {
						builder.push_title(segment, index);
						segment = close + 1;
						segment_is_empty = true;
					}
					index = close;
				}
			}
			TokenKind::Punct(_) => {}
		}
		index += 1;
	}
	builder.push_title(segment, head_end);
}

fn is_year_alone(builder: &Builder<'_>, open: usize, close: usize) -> bool {
	close == open + 2
		&& builder.item_starting_at(open + 1).is_some_and(
			|item| matches!(item.kind, ItemKind::Years(years) if years.first == years.last),
		)
}

/// An episode list with no keyword at `index`, after an optional colon, that runs to the end of
/// its segment. Returns the first and last token of the numbers.
fn bare_run(builder: &Builder<'_>, index: usize, head_end: usize) -> Option<(usize, usize)> {
	let first = if builder.tokens.punct(index) == Some(':') {
		index + 1
	} else {
		index
	};
	let (_, last) = bare_episodes(builder.tokens.0, first)?;
	let ends_segment = last + 1 >= head_end
		|| matches!(builder.tokens.punct(last + 1), Some('/' | '(' | ')' | '['));
	(ends_segment && last < head_end).then_some((first, last))
}

/// After the titles: an episode list that lost its keyword. `: 1-45` counts after a slash or
/// right after the seasons, a list with no colon only after a slash.
fn take_bare_episodes(builder: &mut Builder<'_>, head_end: usize) {
	let mut after_seasons = false;
	let mut index = 0;
	while index < head_end {
		if builder.is_claimed(index) {
			after_seasons = false;
			index += 1;
			continue;
		}
		if let Some(item) = builder.item_starting_at(index) {
			after_seasons = matches!(item.kind, ItemKind::Seasons { episodes: None, .. });
			index = item.last + 1;
			continue;
		}
		let after_slash = index > 0 && builder.tokens.punct(index - 1) == Some('/');
		let colon = builder.tokens.punct(index) == Some(':');
		if (after_slash || (colon && after_seasons))
			&& let Some((first, last)) = bare_run(builder, index, head_end)
			&& let Some((episodes, _)) = bare_episodes(builder.tokens.0, first)
		{
			let span = builder.span(first, last);
			builder
				.out
				.episodes
				.get_or_insert(Spanned::new(episodes, span));
			builder.claim(index, last);
			return;
		}
		after_seasons = false;
		index += 1;
	}
}

/// A square bracket block with no tag in it, such as `[Some Service]`, is kept as written.
fn take_source_tags(builder: &mut Builder<'_>, head_end: usize) {
	let mut index = head_end;
	while index < builder.len() {
		let close = builder
			.token(index)
			.filter(|token| token.kind == TokenKind::Punct('[') && token.depth == 0)
			.and_then(|token| token.partner);
		let Some(close) = close else {
			index += 1;
			continue;
		};
		let plain = (index + 1..close).all(|inside| builder.item_covering(inside).is_none());
		if plain && let Some((first, last)) = builder.words_between(index + 1, close) {
			let span = builder.span(first, last);
			builder
				.out
				.source_tags
				.push(Spanned::new(builder.raw(span), span));
			builder.claim(index, close);
		}
		index = close + 1;
	}
}
