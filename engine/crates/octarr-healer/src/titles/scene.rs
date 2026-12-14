//! Scene-style names: `Example.Show.S02E05.1080p.WEB-DL.x264-GROUP`.
//!
//! The title is everything before the first anchor: a season or episode marker, a date, a
//! resolution, a source or a codec. A year ends the title too when it is not the title's first
//! word. Everything after is tags, and the word after the last dash is the group.

use super::lex::TokenKind;
use super::model::{Episodes, ParsedTitle};
use super::parse::Builder;
use super::span::Spanned;
use super::tag::ItemKind;

pub(super) fn assemble(builder: &mut Builder<'_>) {
	let end = tags_end(builder);
	let start = leading_group(builder, end);

	let anchor = (start..end).find(|index| {
		builder
			.item_starting_at(*index)
			.is_some_and(|item| item.anchor && item.last < end)
	});
	let anchor = anchor.and_then(|index| builder.item_starting_at(index));
	let mut title_end = anchor.map_or(end, |item| item.first);
	let episodic = anchor.is_some_and(|item| {
		matches!(
			item.kind,
			ItemKind::Seasons { .. }
				| ItemKind::Episodes(_)
				| ItemKind::CrossSeason
				| ItemKind::Date(_)
		)
	});

	// A year, a dashed episode number or language markers end the title before the anchor does.
	// The first that applies wins: a name with a year is not read for the other two.
	if let Some(year) = title_year(builder, start, title_end) {
		builder.apply(year);
		builder.claim(year.first, year.last);
		title_end = year.first;
	} else if !episodic && let Some(dash) = absolute_episodes(builder, start, title_end) {
		title_end = dash;
	} else {
		title_end = peel_markers(builder, start, title_end);
	}

	push_titles(builder, start, title_end);
	// A name with no tag at all is a title and nothing else: no group, no episode title.
	if title_end < end {
		take_group(builder, title_end, end);
		let names_an_episode = anchor.filter(|item| {
			!matches!(
				item.kind,
				ItemKind::Seasons { episodes: None, .. } | ItemKind::Vocab(_)
			)
		});
		if episodic && let Some(item) = names_an_episode {
			take_episode_title(builder, item.last + 1, end);
		}
	}
}

/// Where the tags end: before the file extension, if the name has one.
fn tags_end(builder: &Builder<'_>) -> usize {
	let len = builder.len();
	if len > 0 && builder.is_claimed(len - 1) {
		len - 1
	} else {
		len
	}
}

/// `[Group] Title - 05`: a leading bracket with no tag inside names the group. Returns where
/// the title starts.
fn leading_group(builder: &mut Builder<'_>, end: usize) -> usize {
	let Some(close) = builder
		.token(0)
		.filter(|token| token.kind == TokenKind::Punct('['))
		.and_then(|token| token.partner)
		.filter(|close| *close < end)
	else {
		return 0;
	};
	let plain = (1..close).all(|index| builder.item_covering(index).is_none());
	if plain && let Some((first, last)) = builder.words_between(1, close) {
		let span = builder.span(first, last);
		builder.out.group = Some(Spanned::new(builder.raw(span), span));
		builder.claim(0, close);
	}
	close + 1
}

/// The year that ends the title: the last year before the first anchor that is not the title's
/// first word. "2050 Example 2019" is the title "2050 Example" from 2019.
///
/// It ends the title only where the tags begin: every word between it and the anchor has to be
/// a tag. With a plain word after it the year is part of the name, and the name keeps it.
fn title_year<'a>(builder: &Builder<'a>, start: usize, end: usize) -> Option<&'a super::tag::Item> {
	let (first_word, _) = builder.words_between(start, end)?;
	let year = (first_word + 1..end).rev().find_map(|index| {
		builder
			.item_starting_at(index)
			.filter(|item| matches!(item.kind, ItemKind::Years(_)) && item.last < end)
	})?;
	let at_the_tags = (year.last + 1..end).all(|index| {
		builder.tokens.word(index).is_none() || builder.item_covering(index).is_some()
	});
	at_the_tags.then_some(year)
}

/// `Title - 05` and `Title - 01-12`: a number of two digits or more after a dash, at the very end
/// of the title, counts episodes through the whole show. One digit is left to the title, where
/// it is a sequel. Returns the dash, where the title ends.
fn absolute_episodes(builder: &mut Builder<'_>, start: usize, end: usize) -> Option<usize> {
	let (first_word, last_word) = builder.words_between(start, end)?;
	let opening_only =
		(last_word + 1..end).all(|index| matches!(builder.tokens.punct(index), Some('[' | '(')));
	if !opening_only {
		return None;
	}
	let free = |index: usize| builder.item_covering(index).is_none();
	let padded = builder
		.tokens
		.word(last_word)
		.is_some_and(|word| word.len() >= 2);
	let last = builder
		.tokens
		.number(last_word)
		.filter(|value| !is_year(*value))?;
	if !padded || !free(last_word) {
		return None;
	}
	let ranged = last_word >= 2
		&& builder.tokens.is_dash(last_word - 1)
		&& free(last_word - 2)
		&& builder
			.tokens
			.number(last_word - 2)
			.is_some_and(|first| first < last);
	let first_number = if ranged { last_word - 2 } else { last_word };
	let dash = first_number
		.checked_sub(1)
		.filter(|dash| builder.tokens.is_dash(*dash))?;
	if dash <= first_word {
		return None;
	}

	let episodes = match builder.tokens.number(first_number) {
		Some(first) if ranged => Episodes::Range { first, last },
		_ => Episodes::List(vec![last]),
	};
	let span = builder.span(first_number, last_word);
	builder.out.episodes = Some(Spanned::new(episodes, span));
	builder.claim(dash, last_word);
	Some(dash)
}

fn is_year(value: u32) -> bool {
	(1900..=2099).contains(&value)
}

/// `Example.Show.GERMAN.DL.1080p`: language markers, and "complete", between the title and its
/// first anchor are tags, as long as a title is left.
fn peel_markers(builder: &Builder<'_>, start: usize, end: usize) -> usize {
	let Some((first_word, _)) = builder.words_between(start, end) else {
		return end;
	};
	let mut end = end;
	while let Some(item) = end
		.checked_sub(1)
		.and_then(|last| builder.item_covering(last))
	{
		if !item.peelable || item.last + 1 != end || item.first <= first_word {
			break;
		}
		end = item.first;
	}
	end
}

/// One title, or two around an "aka".
fn push_titles(builder: &mut Builder<'_>, start: usize, end: usize) {
	let aka = (start..end).find(|index| builder.tokens.word(*index) == Some("aka"));
	match aka {
		Some(aka)
			if builder.title(start, aka).is_some() && builder.title(aka + 1, end).is_some() =>
		{
			builder.push_title(start, aka);
			builder.claim(aka, aka);
			builder.push_title(aka + 1, end);
		}
		_ => builder.push_title(start, end),
	}
}

/// `…x264-GROUP`, with or without bracketed tags after it.
fn take_group(builder: &mut Builder<'_>, tags_start: usize, end: usize) {
	if builder.out.group.is_some() {
		return;
	}
	let mut end = end;
	while let Some(open) = end
		.checked_sub(1)
		.and_then(|last| builder.token(last))
		.filter(|token| matches!(token.kind, TokenKind::Punct(']' | ')')))
		.and_then(|token| token.partner)
	{
		end = open;
	}
	let Some(word) = end.checked_sub(1).filter(|word| *word > tags_start) else {
		return;
	};
	let plain = builder.tokens.word(word).is_some()
		&& builder.item_covering(word).is_none()
		&& !builder.is_claimed(word)
		&& builder.token(word).is_some_and(|token| token.depth == 0);
	if plain && builder.tokens.is_dash(word - 1) {
		let span = builder.span(word, word);
		builder.out.group = Some(Spanned::new(builder.raw(span), span));
		builder.claim(word - 1, word);
	}
}

/// The words between an episode marker and the next tag: the episode's own title.
fn take_episode_title(builder: &mut Builder<'_>, start: usize, end: usize) {
	// `Show - S01E01 - Episode Title`: the dash is the separator, not part of the title.
	let dashed = builder.tokens.is_dash(start) && !builder.is_claimed(start);
	let start = if dashed { start + 1 } else { start };
	let mut stop = start;
	while stop < end {
		let free = !builder.is_claimed(stop) && builder.item_covering(stop).is_none();
		let part_of_a_title = match builder.token(stop).map(|token| token.kind) {
			Some(TokenKind::Word) => true,
			Some(TokenKind::Punct('\'' | '’' | ',' | '&' | '!' | '?' | ':')) => stop > start,
			_ => false,
		};
		if !free || !part_of_a_title {
			break;
		}
		stop += 1;
	}
	let title: Option<ParsedTitle> = builder.title(start, stop);
	if title.is_some() {
		builder.out.episode_title = title;
		builder.claim(start, stop - 1);
	}
}
