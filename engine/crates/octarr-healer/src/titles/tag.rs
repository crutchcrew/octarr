//! Reads the tokens once, left to right, and marks what each run of them means on its own:
//! seasons, episodes, dates, years and the vocabulary. Where a title ends and what the leftovers
//! are is decided afterwards, per family.
//!
//! Every step looks at most a fixed number of tokens ahead or consumes what it looks at, so the
//! pass is linear in the number of tokens.

use super::lex::{Token, TokenKind};
use super::model::{AirDate, AudioCodec, Channels, Episodes, Family, Seasons, YearSpan};
use super::normalize::parse_year;
use super::vocab::{self, MAX_KEY_BYTES, Tag};

/// A list of seasons or episodes is cut at this many numbers. Ranges are kept as their two ends
/// and are not affected.
const MAX_LIST: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ItemKind {
	Seasons {
		seasons: Seasons,
		/// The last token of the season part.
		seasons_last: usize,
		/// The episodes read with the seasons, and their first token.
		episodes: Option<(Episodes, usize)>,
		/// Where the episodes start inside the first word, when both share it: `S02E05`.
		split_at: Option<usize>,
	},
	Episodes(Episodes),
	/// A range that starts in one season and ends in another: `S01E08-S02E10`. Nothing in the
	/// model holds one, so it is kept apart rather than cut down to either season.
	CrossSeason,
	Date(AirDate),
	Years(YearSpan),
	Audio {
		codec: Option<AudioCodec>,
		channels: Option<Channels>,
	},
	Vocab(Tag),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Item {
	pub kind: ItemKind,
	/// The first token of the item.
	pub first: usize,
	/// The last token of the item.
	pub last: usize,
	/// Whether the item ends a scene-style title.
	pub anchor: bool,
	/// Whether the item may stand between a title and its anchor without being part of the
	/// title.
	pub peelable: bool,
}

pub(super) struct Tagged {
	pub items: Vec<Item>,
	/// For each token, the item it belongs to.
	pub item_of: Vec<Option<usize>>,
}

/// Read-only helpers over the token list. Every accessor takes an index that may be out of range.
#[derive(Clone, Copy)]
pub(super) struct Tokens<'a>(pub &'a [Token]);

impl<'a> Tokens<'a> {
	pub(super) fn word(self, index: usize) -> Option<&'a str> {
		let token = self.0.get(index)?;
		(token.kind == TokenKind::Word).then_some(token.text.as_str())
	}

	pub(super) fn punct(self, index: usize) -> Option<char> {
		match self.0.get(index)?.kind {
			TokenKind::Punct(c) => Some(c),
			TokenKind::Word => None,
		}
	}

	pub(super) fn is_dash(self, index: usize) -> bool {
		self.punct(index) == Some('-')
	}

	/// A word of one to four ASCII digits.
	pub(super) fn number(self, index: usize) -> Option<u32> {
		short_number(self.word(index)?)
	}

	/// The index after `index`, skipping one dash if there is one.
	fn past_dash(self, index: usize) -> usize {
		if self.is_dash(index) {
			index + 1
		} else {
			index
		}
	}
}

fn short_number(word: &str) -> Option<u32> {
	if word.is_empty() || word.len() > 4 || !word.bytes().all(|byte| byte.is_ascii_digit()) {
		return None;
	}
	word.parse().ok()
}

/// Reads one to `max` ASCII digits at `at`; fails when more digits follow.
fn digits(bytes: &[u8], at: usize, max: usize) -> Option<(u32, usize)> {
	let mut value = 0_u32;
	let mut next = at;
	while let Some(digit) = bytes.get(next).filter(|byte| byte.is_ascii_digit()) {
		if next - at == max {
			return None;
		}
		value = value * 10 + u32::from(digit - b'0');
		next += 1;
	}
	(next > at).then_some((value, next))
}

struct SeasonWord {
	season: u32,
	episodes: Vec<u32>,
	/// The byte of the word where the episodes start.
	episodes_at: usize,
}

/// `s02`, `s02e05`, `s02e05e06`.
fn season_word(word: &str) -> Option<SeasonWord> {
	let bytes = word.as_bytes();
	if bytes.first() != Some(&b's') {
		return None;
	}
	let (season, mut at) = digits(bytes, 1, 4)?;
	let episodes_at = at;
	let mut episodes = Vec::new();
	while at < bytes.len() {
		if bytes.get(at) != Some(&b'e') {
			return None;
		}
		let (episode, next) = digits(bytes, at + 1, 4)?;
		episodes.push(episode);
		at = next;
	}
	Some(SeasonWord {
		season,
		episodes,
		episodes_at,
	})
}

/// `e05`, `e05e06`, `ep05`.
fn episode_word(word: &str) -> Option<Vec<u32>> {
	let bytes = word.as_bytes();
	if let Some(rest) = word.strip_prefix("ep") {
		return short_number(rest).map(|episode| vec![episode]);
	}
	let mut at = 0;
	let mut episodes = Vec::new();
	while at < bytes.len() {
		if bytes.get(at) != Some(&b'e') {
			return None;
		}
		let (episode, next) = digits(bytes, at + 1, 4)?;
		episodes.push(episode);
		at = next;
	}
	(!episodes.is_empty()).then_some(episodes)
}

/// `2x05`: a season of one or two digits and an episode of two or three.
fn cross_word(word: &str) -> Option<(u32, u32)> {
	let bytes = word.as_bytes();
	let (season, at) = digits(bytes, 0, 2)?;
	if bytes.get(at) != Some(&b'x') {
		return None;
	}
	let (episode, end) = digits(bytes, at + 1, 3)?;
	(end == bytes.len() && end - at > 2).then_some((season, episode))
}

/// One season and one episode in a single word, in either spelling: `s02e05` or `2x05`.
fn season_episode(word: &str) -> Option<(u32, u32)> {
	cross_word(word).or_else(|| {
		let parsed = season_word(word)?;
		match parsed.episodes.as_slice() {
			[episode] => Some((parsed.season, *episode)),
			_ => None,
		}
	})
}

fn is_season_keyword(word: &str) -> bool {
	matches!(word, "season" | "seasons" | "сезон" | "сезоны" | "сезона")
}

fn is_episode_keyword(word: &str) -> bool {
	matches!(
		word,
		"episode" | "episodes" | "ep" | "eps" | "серия" | "серии" | "эпизод" | "эпизоды"
	)
}

fn is_of(word: &str) -> bool {
	matches!(word, "of" | "из")
}

fn looks_like_year(value: u32) -> bool {
	(1900..=2099).contains(&value)
}

struct Tagger<'a> {
	tokens: Tokens<'a>,
	family: Family,
	items: Vec<Item>,
}

pub(super) fn tag(tokens: &[Token], family: Family) -> Tagged {
	let mut tagger = Tagger {
		tokens: Tokens(tokens),
		family,
		items: Vec::new(),
	};
	let mut index = 0;
	while index < tokens.len() {
		index = match tagger.item_at(index) {
			Some(item) => {
				let next = item.last + 1;
				tagger.items.push(item);
				next
			}
			None => index + 1,
		};
	}

	let mut item_of = vec![None; tokens.len()];
	for (position, item) in tagger.items.iter().enumerate() {
		for slot in item_of.iter_mut().take(item.last + 1).skip(item.first) {
			*slot = Some(position);
		}
	}
	Tagged {
		items: tagger.items,
		item_of,
	}
}

impl Tagger<'_> {
	fn item_at(&self, index: usize) -> Option<Item> {
		let word = self.tokens.word(index)?;
		self.seasons_at(index, word)
			.or_else(|| self.episodes_at(index, word))
			.or_else(|| self.date_at(index, word))
			.or_else(|| self.years_at(index, word))
			.or_else(|| self.audio_at(index, word))
			.or_else(|| self.vocab_at(index, word))
	}

	fn seasons_at(&self, index: usize, word: &str) -> Option<Item> {
		if let Some((season, _)) = season_episode(word)
			&& self.tokens.is_dash(index + 1)
			&& let Some((end, _)) = self.tokens.word(index + 2).and_then(season_episode)
			&& end != season
		{
			return Some(Item {
				kind: ItemKind::CrossSeason,
				first: index,
				last: index + 2,
				anchor: true,
				peelable: false,
			});
		}

		if let Some((season, episode)) = cross_word(word) {
			let (episodes, last) = self.episode_run(index + 1, vec![episode], Some(season));
			return Some(Item {
				kind: ItemKind::Seasons {
					seasons: Seasons::List(vec![season]),
					seasons_last: index,
					episodes: Some((episodes, index)),
					split_at: None,
				},
				first: index,
				last: last.max(index),
				anchor: true,
				peelable: false,
			});
		}

		if let Some(parsed) = season_word(word) {
			if !parsed.episodes.is_empty() {
				let (episodes, last) =
					self.episode_run(index + 1, parsed.episodes, Some(parsed.season));
				return Some(Item {
					kind: ItemKind::Seasons {
						seasons: Seasons::List(vec![parsed.season]),
						seasons_last: index,
						episodes: Some((episodes, index)),
						split_at: Some(parsed.episodes_at),
					},
					first: index,
					last: last.max(index),
					anchor: true,
					peelable: false,
				});
			}
			return Some(self.season_list_item(index, index + 1, parsed.season, false));
		}

		if is_season_keyword(word) {
			let mut at = index + 1;
			if self.tokens.punct(at) == Some(':') {
				at += 1;
			}
			let first = self.season_number(at)?;
			return Some(self.season_list_item(index, at + 1, first, true));
		}
		None
	}

	/// A season number: plain digits, or a season word without episodes.
	fn season_number(&self, index: usize) -> Option<u32> {
		let word = self.tokens.word(index)?;
		short_number(word).or_else(|| {
			season_word(word)
				.filter(|parsed| parsed.episodes.is_empty())
				.map(|p| p.season)
		})
	}

	/// Continues a season list that began with `first` and builds its item. `next` is the token
	/// after the first number.
	fn season_list_item(&self, start: usize, next: usize, first: u32, keyword: bool) -> Item {
		let mut values = vec![first];
		let mut next = next;
		let mut ranges = 0;
		let mut others = 0;
		let mut range_end = first;
		while values.len() < MAX_LIST {
			let Some(punct) = self.tokens.punct(next) else {
				// `S01 S02 S03`: season words side by side.
				match self.tokens.word(next).and_then(season_word) {
					Some(parsed) if parsed.episodes.is_empty() && !keyword => {
						values.push(parsed.season);
						others += 1;
						next += 1;
						continue;
					}
					_ => break,
				}
			};
			let Some(value) = self.season_number(next + 1) else {
				break;
			};
			let plain = self.tokens.number(next + 1).is_some();
			let previous = values.last().copied().unwrap_or(first);
			match punct {
				// A scene name such as `S2 - 05` is season 2, episode 5; only a tracker name or a
				// "Seasons" keyword makes a bare number after a dash the end of a season range.
				'-' if value > previous
					&& (!plain || keyword || self.family == Family::Tracker) =>
				{
					if values.len() + (value - previous) as usize > MAX_LIST {
						break;
					}
					values.extend(previous + 1..=value);
					range_end = value;
					ranges += 1;
				}
				',' if !(plain && looks_like_year(value)) => {
					values.push(value);
					others += 1;
				}
				_ => break,
			}
			next += 2;
		}

		let seasons = if ranges == 1 && others == 0 {
			Seasons::Range {
				first,
				last: range_end,
			}
		} else {
			Seasons::List(values)
		};
		let seasons_last = next - 1;

		// `S02 E05`, `S02 - 05`: episodes right after a single season.
		let mut episodes = None;
		let mut last = seasons_last;
		if let Seasons::List(single) = &seasons
			&& let [season] = single.as_slice()
		{
			let at = self.tokens.past_dash(next);
			let dashed = at != next;
			let leading = match self.tokens.word(at) {
				Some(word) if !dashed => episode_word(word),
				Some(word) if short_number(word).is_some() && word.len() >= 2 => short_number(word)
					.filter(|value| !looks_like_year(*value))
					.map(|value| vec![value]),
				_ => None,
			};
			if let Some(leading) = leading {
				let (parsed, end) = self.episode_run(at + 1, leading, Some(*season));
				episodes = Some((parsed, at));
				last = end.max(at);
			}
		}

		Item {
			kind: ItemKind::Seasons {
				seasons,
				seasons_last,
				episodes,
				split_at: None,
			},
			first: start,
			last,
			anchor: true,
			peelable: false,
		}
	}

	fn episodes_at(&self, index: usize, word: &str) -> Option<Item> {
		let (leading, at) = if let Some(episodes) = episode_word(word) {
			(episodes, index)
		} else if is_episode_keyword(word) {
			let mut at = index + 1;
			if self.tokens.punct(at) == Some(':') {
				at += 1;
			}
			(vec![self.tokens.number(at)?], at)
		} else {
			return None;
		};
		let (episodes, last) = self.episode_run(at + 1, leading, None);
		Some(Item {
			kind: ItemKind::Episodes(episodes),
			first: index,
			last: last.max(at),
			anchor: true,
			peelable: false,
		})
	}

	/// Continues an episode list that began with `leading`: a range, a comma list, an "of N".
	/// `next` is the token after the leading numbers and `season` the season the list was
	/// written with, when it was. Returns the episodes and the last token read, which is
	/// `next - 1` when nothing followed.
	pub(super) fn episode_run(
		&self,
		next: usize,
		leading: Vec<u32>,
		season: Option<u32>,
	) -> (Episodes, usize) {
		let mut values = leading;
		let mut next = next;
		let first = values.first().copied().unwrap_or(0);
		let mut range_last = None;

		if values.len() == 1 && self.tokens.is_dash(next) {
			let end = self.tokens.word(next + 1).and_then(|word| {
				short_number(word)
					.or_else(|| {
						episode_word(word)
							.filter(|list| list.len() == 1)?
							.first()
							.copied()
					})
					.or_else(|| {
						// `S01E01-S01E04`. An end that names another season is not an end
						// of this list: dropping its season would move the episode.
						season_episode(word)
							.filter(|(named, _)| season == Some(*named))
							.map(|(_, episode)| episode)
					})
			});
			if let Some(end) = end.filter(|end| *end > first && !looks_like_year(*end)) {
				range_last = Some(end);
				next += 2;
			}
		}
		if range_last.is_none() {
			while values.len() < MAX_LIST && self.tokens.punct(next) == Some(',') {
				let Some(value) = self
					.tokens
					.number(next + 1)
					.filter(|value| !looks_like_year(*value))
				else {
					break;
				};
				values.push(value);
				next += 2;
			}
		}

		let last = range_last.or_else(|| (values.len() == 1).then_some(first));
		if let Some(last) = last
			&& self.tokens.word(next).is_some_and(is_of)
			&& let Some(of) = self.tokens.number(next + 1)
		{
			return (Episodes::Partial { first, last, of }, next + 1);
		}
		let episodes = match range_last {
			Some(last) => Episodes::Range { first, last },
			None => Episodes::List(values),
		};
		(episodes, next - 1)
	}

	/// `2024 03 15` or `2024-03-15`.
	fn date_at(&self, index: usize, word: &str) -> Option<Item> {
		let year = parse_year(word)?;
		let month_at = self.tokens.past_dash(index + 1);
		let day_at = self.tokens.past_dash(month_at + 1);
		let month =
			two_digits(self.tokens.word(month_at)?).filter(|month| (1..=12).contains(month))?;
		let day = two_digits(self.tokens.word(day_at)?).filter(|day| (1..=31).contains(day))?;
		Some(Item {
			kind: ItemKind::Date(AirDate { year, month, day }),
			first: index,
			last: day_at,
			anchor: true,
			peelable: false,
		})
	}

	/// `2019` or `2001-2004`.
	fn years_at(&self, index: usize, word: &str) -> Option<Item> {
		let first = parse_year(word)?;
		let end = self
			.tokens
			.is_dash(index + 1)
			.then(|| self.tokens.word(index + 2).and_then(parse_year))
			.flatten()
			.filter(|end| *end >= first);
		Some(Item {
			kind: ItemKind::Years(YearSpan {
				first,
				last: end.unwrap_or(first),
			}),
			first: index,
			last: if end.is_some() { index + 2 } else { index },
			// A year ends a title only by its position, which the scene rules decide.
			anchor: false,
			peelable: false,
		})
	}

	/// An audio codec, a channel layout, or both: `DDP5.1`, `AAC 2.0`, `5.1`.
	fn audio_at(&self, index: usize, word: &str) -> Option<Item> {
		let audio = |codec, channels, last| {
			Some(Item {
				kind: ItemKind::Audio { codec, channels },
				first: index,
				last,
				anchor: false,
				peelable: false,
			})
		};

		// The layout glued to the codec: `ddp5` then `1`.
		if let Some((prefix, main)) = split_trailing_digit(word)
			&& let Some(codec) = audio_codec(prefix)
			&& let Some(channels) = self.channels(main, index + 1)
		{
			return audio(Some(codec), Some(channels), index + 1);
		}
		if let Some((codec, last)) = self
			.joined(index, word)
			.and_then(|(entry, last)| match entry.tag {
				Tag::AudioCodec(codec) => Some((codec, last)),
				_ => None,
			}) {
			// `DD+` is the plus sign's own codec, not Dolby Digital and something else.
			let plus = codec == AudioCodec::Ac3 && self.tokens.punct(last + 1) == Some('+');
			let (codec, last) = if plus {
				(AudioCodec::Eac3, last + 1)
			} else {
				(codec, last)
			};
			let channels = self.channels_at(last + 1);
			return audio(
				Some(codec),
				channels,
				if channels.is_some() { last + 2 } else { last },
			);
		}
		if matches!(word, "2" | "5" | "7") {
			let channels = self.channels_at(index)?;
			return audio(None, Some(channels), index + 1);
		}
		None
	}

	fn channels_at(&self, index: usize) -> Option<Channels> {
		let main = self
			.tokens
			.word(index)
			.filter(|word| word.len() == 1)?
			.bytes()
			.next()?;
		self.channels(main, index + 1)
	}

	/// The layout whose main channel count is the ASCII digit `main` and whose second half is
	/// the word at `lfe_at`.
	fn channels(&self, main: u8, lfe_at: usize) -> Option<Channels> {
		let lfe = match self.tokens.word(lfe_at)? {
			"0" => 0,
			"1" => 1,
			_ => return None,
		};
		let main = main
			.checked_sub(b'0')
			.filter(|main| matches!(main, 1 | 2 | 5 | 6 | 7))?;
		Some(Channels { main, lfe })
	}

	fn vocab_at(&self, index: usize, word: &str) -> Option<Item> {
		let (entry, last) = self.joined(index, word)?;
		Some(Item {
			kind: ItemKind::Vocab(entry.tag),
			first: index,
			last,
			anchor: entry.anchor,
			peelable: entry.peelable,
		})
	}

	/// Looks up the word at `index` joined with the next two, then the next one, then alone.
	/// Words join across nothing or a single dash: `WEB-DL`, `H 264`, `DTS-HD MA`.
	fn joined(&self, index: usize, word: &str) -> Option<(vocab::Entry, usize)> {
		if word.len() > MAX_KEY_BYTES {
			return None;
		}
		let second_at = self.tokens.past_dash(index + 1);
		let second = self
			.tokens
			.word(second_at)
			.filter(|second| second.len() <= MAX_KEY_BYTES);
		if let Some(second) = second {
			let third_at = self.tokens.past_dash(second_at + 1);
			let third = self
				.tokens
				.word(third_at)
				.filter(|third| third.len() <= MAX_KEY_BYTES);
			if let Some(third) = third
				&& let Some(entry) = vocab::lookup(&[word, second, third].concat())
			{
				return Some((entry, third_at));
			}
			if let Some(entry) = vocab::lookup(&[word, second].concat()) {
				return Some((entry, second_at));
			}
		}
		vocab::lookup(word).map(|entry| (entry, index))
	}
}

fn audio_codec(key: &str) -> Option<AudioCodec> {
	match vocab::lookup(key)?.tag {
		Tag::AudioCodec(codec) => Some(codec),
		_ => None,
	}
}

fn split_trailing_digit(word: &str) -> Option<(&str, u8)> {
	let digit = *word
		.as_bytes()
		.last()
		.filter(|byte| byte.is_ascii_digit())?;
	Some((word.get(..word.len() - 1)?, digit))
}

fn two_digits(word: &str) -> Option<u8> {
	if word.len() != 2 || !word.bytes().all(|byte| byte.is_ascii_digit()) {
		return None;
	}
	word.parse().ok()
}

/// Reads an episode list that starts with a bare number at `index`: the tracker forms `: 1-45`
/// and `1-7 of 9`. Returns the episodes and the last token read.
pub(super) fn bare_episodes(tokens: &[Token], index: usize) -> Option<(Episodes, usize)> {
	let tagger = Tagger {
		tokens: Tokens(tokens),
		family: Family::Tracker,
		items: Vec::new(),
	};
	let first = tagger
		.tokens
		.number(index)
		.filter(|value| !looks_like_year(*value))?;
	let (episodes, last) = tagger.episode_run(index + 1, vec![first], None);
	Some((episodes, last.max(index)))
}

#[cfg(test)]
mod tests {
	use super::super::lex::lex;
	use super::*;

	fn kinds(input: &str, family: Family) -> Vec<(ItemKind, usize, usize)> {
		let lexed = lex(input);
		tag(&lexed.tokens, family)
			.items
			.into_iter()
			.map(|item| (item.kind, item.first, item.last))
			.collect()
	}

	fn seasons(seasons: Seasons, seasons_last: usize) -> ItemKind {
		ItemKind::Seasons {
			seasons,
			seasons_last,
			episodes: None,
			split_at: None,
		}
	}

	#[test]
	fn season_and_episode_in_one_word() {
		let single = kinds("S02E05", Family::Scene);
		let double = kinds("s02e05e06", Family::Scene);

		assert_eq!(
			single,
			[(
				ItemKind::Seasons {
					seasons: Seasons::List(vec![2]),
					seasons_last: 0,
					episodes: Some((Episodes::List(vec![5]), 0)),
					split_at: Some(3),
				},
				0,
				0
			)]
		);
		assert_eq!(
			double,
			[(
				ItemKind::Seasons {
					seasons: Seasons::List(vec![2]),
					seasons_last: 0,
					episodes: Some((Episodes::List(vec![5, 6]), 0)),
					split_at: Some(3),
				},
				0,
				0
			)]
		);
	}

	#[test]
	fn episode_ranges_take_three_spellings() {
		let range = |input| match kinds(input, Family::Scene).into_iter().next() {
			Some((
				ItemKind::Seasons {
					episodes: Some((episodes, _)),
					..
				},
				_,
				last,
			)) => Some((episodes, last)),
			_ => None,
		};
		let expected = Some((Episodes::Range { first: 5, last: 7 }, 2));

		assert_eq!(range("S02E05-E07"), expected);
		assert_eq!(range("S02E05-07"), expected);
		assert_eq!(range("S02E05-S02E07"), expected);
	}

	#[test]
	fn a_range_end_in_another_season_is_not_an_end_of_this_one() {
		let cross = kinds("S01E08-S02E10", Family::Scene);
		let crossed = kinds("1x08-2x10", Family::Scene);
		let same = kinds("1x08-1x10", Family::Scene);
		let read_with = |input| match kinds(input, Family::Scene).into_iter().next() {
			Some((
				ItemKind::Seasons {
					episodes: Some((episodes, _)),
					..
				},
				_,
				last,
			)) => Some((episodes, last)),
			_ => None,
		};
		// The season stands apart from the episodes: the end still has to name the same one.
		let apart = read_with("S01 E05-S01E07");
		let apart_and_cross = read_with("S01 E05-S02E07");

		assert_eq!(apart, Some((Episodes::Range { first: 5, last: 7 }, 3)));
		assert_eq!(apart_and_cross, Some((Episodes::List(vec![5]), 1)));
		assert_eq!(cross, [(ItemKind::CrossSeason, 0, 2)]);
		assert_eq!(crossed, [(ItemKind::CrossSeason, 0, 2)]);
		assert_eq!(
			same,
			[(
				ItemKind::Seasons {
					seasons: Seasons::List(vec![1]),
					seasons_last: 0,
					episodes: Some((Episodes::Range { first: 8, last: 10 }, 0)),
					split_at: None,
				},
				0,
				2
			)]
		);
	}

	#[test]
	fn season_ranges_and_lists() {
		let range = kinds("S01-S03", Family::Scene);
		let keyword = kinds("Seasons 1-4", Family::Scene);
		let list = kinds("S1, 2, 4", Family::Tracker);
		let side_by_side = kinds("S01 S02 S03", Family::Scene);

		assert_eq!(
			range,
			[(seasons(Seasons::Range { first: 1, last: 3 }, 2), 0, 2)]
		);
		assert_eq!(
			keyword,
			[(seasons(Seasons::Range { first: 1, last: 4 }, 3), 0, 3)]
		);
		assert_eq!(list, [(seasons(Seasons::List(vec![1, 2, 4]), 4), 0, 4)]);
		assert_eq!(
			side_by_side,
			[(seasons(Seasons::List(vec![1, 2, 3]), 2), 0, 2)]
		);
	}

	#[test]
	fn a_bare_number_after_a_dash_depends_on_the_family() {
		let scene = kinds("S2 - 05", Family::Scene);
		let tracker = kinds("S2-5", Family::Tracker);

		assert_eq!(
			scene,
			[(
				ItemKind::Seasons {
					seasons: Seasons::List(vec![2]),
					seasons_last: 0,
					episodes: Some((Episodes::List(vec![5]), 2)),
					split_at: None,
				},
				0,
				2
			)]
		);
		assert_eq!(
			tracker,
			[(seasons(Seasons::Range { first: 2, last: 5 }, 2), 0, 2)]
		);
	}

	#[test]
	fn cross_notation_needs_a_two_digit_episode() {
		let episode = kinds("2x05", Family::Scene);
		let frame_size = kinds("1920x1080", Family::Scene);
		let too_short = kinds("5x5", Family::Scene);

		assert!(matches!(
			episode.first(),
			Some((ItemKind::Seasons { .. }, 0, 0))
		));
		assert!(matches!(
			frame_size.first(),
			Some((ItemKind::Vocab(Tag::Resolution(_)), 0, 0))
		));
		assert_eq!(too_short, []);
	}

	#[test]
	fn partial_packs_keep_the_whole() {
		let english = kinds("E1-7 of 9", Family::Tracker);
		let russian = kinds("Серии: 1-7 из 9", Family::Tracker);
		let expected = ItemKind::Episodes(Episodes::Partial {
			first: 1,
			last: 7,
			of: 9,
		});

		assert_eq!(english, [(expected.clone(), 0, 4)]);
		assert_eq!(russian, [(expected, 0, 6)]);
	}

	#[test]
	fn dates_and_years() {
		let dotted = kinds("2024.03.15", Family::Scene);
		let dashed = kinds("2024-03-15", Family::Scene);
		let span = kinds("2001-2004", Family::Tracker);
		let not_a_date = kinds("2024.13.15", Family::Scene);
		let date = ItemKind::Date(AirDate {
			year: 2024,
			month: 3,
			day: 15,
		});

		assert_eq!(dotted, [(date.clone(), 0, 2)]);
		assert_eq!(dashed, [(date, 0, 4)]);
		assert_eq!(
			span,
			[(
				ItemKind::Years(YearSpan {
					first: 2001,
					last: 2004
				}),
				0,
				2
			)]
		);
		assert_eq!(
			not_a_date.first(),
			Some(&(ItemKind::Years(YearSpan::single(2024)), 0, 0))
		);
	}

	#[test]
	fn audio_codec_and_channels_join() {
		let glued = kinds("DDP5.1", Family::Scene);
		let apart = kinds("DTS-HD MA 7.1", Family::Scene);
		let bare = kinds("5.1", Family::Scene);
		let surround = Some(Channels { main: 5, lfe: 1 });

		assert_eq!(
			glued,
			[(
				ItemKind::Audio {
					codec: Some(AudioCodec::Eac3),
					channels: surround
				},
				0,
				1
			)]
		);
		assert_eq!(
			apart,
			[(
				ItemKind::Audio {
					codec: Some(AudioCodec::DtsHd),
					channels: Some(Channels { main: 7, lfe: 1 })
				},
				0,
				5
			)]
		);
		assert_eq!(
			bare,
			[(
				ItemKind::Audio {
					codec: None,
					channels: surround
				},
				0,
				1
			)]
		);
	}

	#[test]
	fn vocabulary_joins_across_separators_and_one_dash() {
		let dashed = kinds("WEB-DL", Family::Scene);
		let dotted = kinds("H.264", Family::Scene);
		let plain = kinds("BluRay", Family::Scene);

		assert_eq!(dashed.len(), 1);
		assert!(matches!(
			dashed.first(),
			Some((ItemKind::Vocab(Tag::Source(_)), 0, 2))
		));
		assert!(matches!(
			dotted.first(),
			Some((ItemKind::Vocab(Tag::Codec(_)), 0, 1))
		));
		assert!(matches!(
			plain.first(),
			Some((ItemKind::Vocab(Tag::Source(_)), 0, 0))
		));
	}
}
