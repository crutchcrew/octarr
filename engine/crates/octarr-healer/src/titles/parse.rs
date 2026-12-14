//! The parser's entry point and the steps both families share.

use super::lex::{Token, TokenKind, lex};
use super::model::{
	AudioKind, AudioTrack, DubSignal, Episodes, Family, Language, Marker, Numbering, PackShape,
	ParsedRelease, ParsedTitle, Resolution, SubtitleTrack, UpscaleSignal,
};
use super::normalize::{normalize_title, parse_year};
use super::span::{Span, Spanned};
use super::tag::{Item, ItemKind, Tagged, Tokens, tag};
use super::vocab::{self, Tag};
use super::{scene, tracker};

/// Reads a release title, a file name or a folder name.
///
/// It never fails and never panics: whatever it cannot place ends up in
/// [`ParsedRelease::unrecognised`]. The work is linear in the length of the input, and input past
/// a few kilobytes is not read at all (see [`ParsedRelease::truncated_at`]).
///
/// Case, and how many spaces, dots or underscores separate two words, do not change the result
/// apart from spans and the raw text of titles.
#[must_use]
pub fn parse(input: &str) -> ParsedRelease {
	let lexed = lex(input);
	let family = detect_family(&lexed.tokens);
	let tagged = tag(&lexed.tokens, family);
	let mut builder = Builder::new(input, &lexed.tokens, &tagged, family);
	builder.out.truncated_at = lexed.truncated_at;
	builder.take_extension();
	match family {
		Family::Scene => scene::assemble(&mut builder),
		Family::Tracker => tracker::assemble(&mut builder),
	}
	builder.apply_rest();
	builder.finish()
}

/// A name is tracker-style when a slash follows a word outside every bracket, or when a square
/// bracket block lists a year among comma-separated fields.
fn detect_family(tokens: &[Token]) -> Family {
	let mut seen_word = false;
	// The closing bracket of the top-level square block being read, and what it held so far.
	let mut block: Option<(usize, bool, bool)> = None;
	for (index, token) in tokens.iter().enumerate() {
		match token.kind {
			TokenKind::Word => {
				seen_word = true;
				if let Some((_, _, year)) = block.as_mut() {
					*year |= parse_year(&token.text).is_some();
				}
			}
			TokenKind::Punct('/') if token.depth == 0 && seen_word => return Family::Tracker,
			TokenKind::Punct('[') if token.depth == 0 => {
				block = token.partner.map(|close| (close, false, false));
			}
			TokenKind::Punct(',') => {
				if let Some((_, comma, _)) = block.as_mut() {
					*comma = true;
				}
			}
			TokenKind::Punct(']') => {
				if let Some((close, comma, year)) = block
					&& close == index
				{
					if comma && year {
						return Family::Tracker;
					}
					block = None;
				}
			}
			TokenKind::Punct(_) => {}
		}
	}
	Family::Scene
}

/// Whether languages that follow belong to audio tracks or to subtitles.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
	Audio,
	Subtitles,
}

pub(super) struct Builder<'a> {
	pub input: &'a str,
	pub tokens: Tokens<'a>,
	pub tagged: &'a Tagged,
	/// Tokens a family step has already placed. The shared pass leaves them alone.
	pub claimed: Vec<bool>,
	pub out: ParsedRelease,
	complete_series: bool,
	/// A range from one season into another was read.
	cross_season: bool,
	mode: Mode,
	/// Whether the tail is inside a subtitle field: from its marker to the next `+`.
	subtitle_field: bool,
	/// The token right behind a dub or voice-over marker and its language. A bracket that
	/// names the studio opens there and nowhere else.
	studio_at: Option<usize>,
	/// The audio track a language or a studio that follows would complete.
	open_track: Option<usize>,
	/// The subtitle track a language that follows would complete.
	open_subtitles: Option<usize>,
}

impl<'a> Builder<'a> {
	fn new(input: &'a str, tokens: &'a [Token], tagged: &'a Tagged, family: Family) -> Self {
		Self {
			input,
			tokens: Tokens(tokens),
			tagged,
			claimed: vec![false; tokens.len()],
			out: ParsedRelease {
				family,
				titles: Vec::new(),
				seasons: None,
				episodes: None,
				air_date: None,
				numbering: Numbering::None,
				episode_title: None,
				years: None,
				source: None,
				resolution: None,
				codec: None,
				audio_codec: None,
				audio_channels: None,
				audio: Vec::new(),
				original_audio: None,
				subtitles: Vec::new(),
				group: None,
				revision: None,
				shape: PackShape::Movie,
				upscale: Vec::new(),
				dub: Vec::new(),
				source_tags: Vec::new(),
				markers: Vec::new(),
				container: None,
				unrecognised: Vec::new(),
				truncated_at: None,
			},
			complete_series: false,
			cross_season: false,
			subtitle_field: false,
			studio_at: None,
			mode: Mode::Audio,
			open_track: None,
			open_subtitles: None,
		}
	}

	pub(super) fn len(&self) -> usize {
		self.tokens.0.len()
	}

	pub(super) fn token(&self, index: usize) -> Option<&'a Token> {
		self.tokens.0.get(index)
	}

	/// The item that starts at `index`, if one does.
	pub(super) fn item_starting_at(&self, index: usize) -> Option<&'a Item> {
		self.item_covering(index).filter(|item| item.first == index)
	}

	pub(super) fn item_covering(&self, index: usize) -> Option<&'a Item> {
		let position = (*self.tagged.item_of.get(index)?)?;
		self.tagged.items.get(position)
	}

	pub(super) fn is_claimed(&self, index: usize) -> bool {
		self.claimed.get(index).copied().unwrap_or(true)
	}

	pub(super) fn claim(&mut self, first: usize, last: usize) {
		for slot in self.claimed.iter_mut().take(last + 1).skip(first) {
			*slot = true;
		}
	}

	/// The span from the start of token `first` to the end of token `last`.
	pub(super) fn span(&self, first: usize, last: usize) -> Span {
		match (self.token(first), self.token(last)) {
			(Some(first), Some(last)) => first.span.join(last.span),
			(Some(only), None) | (None, Some(only)) => only.span,
			(None, None) => Span::new(0, 0),
		}
	}

	pub(super) fn raw(&self, span: Span) -> String {
		span.slice(self.input).to_owned()
	}

	/// The first and last word among the tokens `first..end`.
	pub(super) fn words_between(&self, first: usize, end: usize) -> Option<(usize, usize)> {
		let is_word = |index: &usize| self.tokens.word(*index).is_some();
		let end = end.min(self.len());
		let head = (first..end).find(is_word)?;
		let tail = (first..end).rev().find(is_word)?;
		Some((head, tail))
	}

	/// Builds a title from the tokens `first..end`: from its first word to its last, plus the
	/// brackets and marks that close it.
	pub(super) fn title(&self, first: usize, end: usize) -> Option<ParsedTitle> {
		let (head, tail) = self.words_between(first, end)?;
		let mut last = tail;
		for index in tail + 1..end.min(self.len()) {
			let closes = match self.tokens.punct(index) {
				Some('!' | '?') => true,
				Some(')' | ']') => self
					.token(index)
					.and_then(|token| token.partner)
					.is_some_and(|partner| partner >= head),
				_ => false,
			};
			if !closes {
				break;
			}
			last = index;
		}
		let span = self.span(head, last);
		let raw = self.raw(span);
		let normalized = normalize_title(&raw);
		Some(ParsedTitle {
			raw,
			normalized,
			span,
		})
	}

	/// Records the tokens `first..end` as a title and claims them.
	pub(super) fn push_title(&mut self, first: usize, end: usize) {
		if let Some(title) = self.title(first, end) {
			self.out.titles.push(title);
		}
		if end > first {
			self.claim(first, end - 1);
		}
	}

	/// Sets a file extension aside when one ends the name.
	fn take_extension(&mut self) {
		let Some(last) = self.len().checked_sub(1).filter(|last| *last > 0) else {
			return;
		};
		let Some(word) = self
			.tokens
			.word(last)
			.filter(|word| vocab::is_extension(word))
		else {
			return;
		};
		let span = self.span(last, last);
		self.out.container = Some(Spanned::new(word.to_owned(), span));
		self.claim(last, last);
	}

	/// Places an item's values in the result. An item that repeats a field already set is
	/// reported as unrecognised: the first reading stands.
	pub(super) fn apply(&mut self, item: &Item) {
		let span = self.span(item.first, item.last);
		let mut mode = Mode::Audio;
		let placed = match &item.kind {
			ItemKind::Seasons {
				seasons,
				seasons_last,
				episodes,
				split_at,
			} => {
				let unset = self.out.seasons.is_none();
				// `…E09-S02E10`: episodes already read, then a dash and an episode of another
				// season. The tagger refused it as the end of a range; it is still one.
				let another = self
					.out
					.seasons
					.as_ref()
					.is_none_or(|read| read.value != *seasons);
				let dashed = item
					.first
					.checked_sub(1)
					.is_some_and(|before| self.tokens.is_dash(before));
				if episodes.is_some() && self.out.episodes.is_some() && another && dashed {
					self.cross_season = true;
				}
				if unset {
					let (season_span, episode_span) =
						self.split_spans(item, *seasons_last, *split_at);
					self.out.seasons = Some(Spanned::new(seasons.clone(), season_span));
					if let Some((episodes, first)) = episodes
						&& self.out.episodes.is_none()
					{
						let span = episode_span.unwrap_or_else(|| self.span(*first, item.last));
						self.out.episodes = Some(Spanned::new(episodes.clone(), span));
					}
				}
				unset
			}
			ItemKind::Episodes(episodes) => {
				set_once(&mut self.out.episodes, episodes.clone(), span)
			}
			ItemKind::CrossSeason => {
				// Reported as unrecognised too, so the text nothing could hold stays in sight.
				self.cross_season = true;
				false
			}
			ItemKind::Date(date) => set_once(&mut self.out.air_date, *date, span),
			ItemKind::Years(years) => set_once(&mut self.out.years, *years, span),
			ItemKind::Audio { codec, channels } => {
				let codec =
					codec.is_none_or(|codec| set_once(&mut self.out.audio_codec, codec, span));
				let channels = channels
					.is_none_or(|channels| set_once(&mut self.out.audio_channels, channels, span));
				codec && channels
			}
			ItemKind::Vocab(tag) => {
				let (placed, next_mode) = self.apply_tag(*tag, item, span);
				mode = next_mode;
				placed
			}
		};
		self.mode = mode;
		if mode == Mode::Audio {
			self.open_subtitles = None;
		}
		if !placed {
			self.out
				.unrecognised
				.push(Spanned::new(self.raw(span), span));
		}
	}

	/// The season and episode spans of an item. `S02E05` is one word holding both: where the
	/// folded word is as long as the written one, the word is split between them.
	fn split_spans(
		&self,
		item: &Item,
		seasons_last: usize,
		split_at: Option<usize>,
	) -> (Span, Option<Span>) {
		let seasons = self.span(item.first, seasons_last);
		let Some(word) = self.token(item.first) else {
			return (seasons, None);
		};
		let Some(split) = split_at.filter(|_| word.text.len() == word.span.end - word.span.start)
		else {
			return (seasons, None);
		};
		let middle = word.span.start + split;
		let end = self.span(item.first, item.last).end;
		(
			Span::new(word.span.start, middle),
			Some(Span::new(middle, end)),
		)
	}

	#[expect(clippy::too_many_lines, reason = "one arm per tag, each a few lines")]
	fn apply_tag(&mut self, tag: Tag, item: &Item, span: Span) -> (bool, Mode) {
		let mut mode = Mode::Audio;
		let placed = match tag {
			Tag::Resolution(resolution) => set_once(&mut self.out.resolution, resolution, span),
			Tag::Source(source) => set_once(&mut self.out.source, source, span),
			Tag::SourceRemux(source) => {
				self.out.markers.push(Spanned::new(Marker::Remux, span));
				set_once(&mut self.out.source, source, span)
			}
			Tag::Codec(codec) => set_once(&mut self.out.codec, codec, span),
			Tag::AudioCodec(codec) => set_once(&mut self.out.audio_codec, codec, span),
			Tag::Language(language) => {
				mode = self.mode;
				let open_subtitles = self
					.open_subtitles
					.take()
					.and_then(|index| self.out.subtitles.get_mut(index));
				let open_track = self
					.open_track
					.and_then(|index| self.out.audio.get_mut(index))
					.filter(|track| track.value.language.is_none());
				if self.mode == Mode::Subtitles {
					if let Some(track) = open_subtitles {
						track.value.language = Some(language);
						track.span = track.span.join(span);
					} else {
						let track = SubtitleTrack {
							language: Some(language),
						};
						self.out.subtitles.push(Spanned::new(track, span));
					}
				} else if let Some(track) = open_track {
					track.value.language = Some(language);
					track.span = track.span.join(span);
					self.studio_at = Some(item.last + 1);
				} else {
					self.push_audio(AudioKind::Unspecified, Some(language), span);
				}
				true
			}
			Tag::Multi => {
				self.out.dub.push(DubSignal::Multi(span));
				true
			}
			Tag::DualLanguage => {
				let after_language = item.first.checked_sub(1).is_some_and(|before| {
					matches!(
						self.item_covering(before).map(|item| &item.kind),
						Some(ItemKind::Vocab(Tag::Language(_) | Tag::Dubbed))
					)
				});
				if after_language {
					self.out.markers.push(Spanned::new(Marker::DualAudio, span));
				}
				after_language
			}
			Tag::Dubbed => {
				self.push_audio(AudioKind::Dub, None, span);
				self.studio_at = Some(item.last + 1);
				true
			}
			Tag::VoiceOver => {
				self.push_audio(AudioKind::VoiceOver, None, span);
				self.studio_at = Some(item.last + 1);
				true
			}
			// "Original" is a marker only among the audio fields of a tracker tail. In a scene
			// name it is a word, and in a bracket block or a subtitle field it describes
			// something else: read there, it would hide a dub.
			Tag::Original => {
				let top_level = self.token(item.first).is_some_and(|token| token.depth == 0);
				let marker =
					self.out.family == Family::Tracker && top_level && !self.subtitle_field;
				if marker {
					self.out.original_audio.get_or_insert(span);
					self.push_audio(AudioKind::Original, None, span);
				} else {
					mode = self.mode;
				}
				marker
			}
			Tag::Subs => {
				mode = Mode::Subtitles;
				self.subtitle_field = true;
				self.open_track = None;
				self.open_subtitles = Some(self.out.subtitles.len());
				self.out
					.subtitles
					.push(Spanned::new(SubtitleTrack { language: None }, span));
				true
			}
			Tag::OriginalWithSubs(language) => {
				self.out.original_audio.get_or_insert(span);
				let track = SubtitleTrack {
					language: Some(language),
				};
				self.out.subtitles.push(Spanned::new(track, span));
				true
			}
			Tag::Revision(revision) => set_once(&mut self.out.revision, revision, span),
			Tag::Upscale => {
				self.out
					.upscale
					.push(Spanned::new(UpscaleSignal::Keyword, span));
				true
			}
			Tag::Marker(marker) => {
				// "Complete" with no season beside it announces the whole show.
				self.complete_series |= marker == Marker::Complete;
				self.out.markers.push(Spanned::new(marker, span));
				true
			}
			Tag::CompleteSeries => {
				self.complete_series = true;
				self.out.markers.push(Spanned::new(Marker::Complete, span));
				true
			}
		};
		(placed, mode)
	}

	fn push_audio(&mut self, kind: AudioKind, language: Option<Language>, span: Span) {
		self.open_track = Some(self.out.audio.len());
		self.out.audio.push(Spanned::new(
			AudioTrack {
				kind,
				language,
				studio: None,
			},
			span,
		));
	}

	/// Walks every token no family step claimed: items go to their fields, and words nothing
	/// knows are collected, run by run, as unrecognised.
	fn apply_rest(&mut self) {
		let mut run: Option<(usize, usize)> = None;
		let mut index = 0;
		while index < self.len() {
			let item = self
				.item_starting_at(index)
				.filter(|item| (item.first..=item.last).all(|covered| !self.is_claimed(covered)));
			if let Some(item) = item {
				self.flush(&mut run);
				self.apply(item);
				index = item.last + 1;
				continue;
			}
			let claimed = self.is_claimed(index);
			match self.token(index).map(|token| token.kind) {
				Some(TokenKind::Word) if !claimed => {
					run = Some(run.map_or((index, index), |(first, _)| (first, index)));
				}
				// An apostrophe inside a word does not end the run.
				Some(TokenKind::Punct('\'' | '’')) if !claimed && run.is_some() => {}
				Some(TokenKind::Punct('(')) if !claimed => {
					self.flush(&mut run);
					// Only the bracket right behind the marker is looked into, so no bracket
					// is scanned twice however deep they nest.
					if self.studio_at == Some(index)
						&& let Some(close) = self.take_studio(index)
					{
						index = close;
					}
				}
				Some(TokenKind::Punct('+')) => {
					self.flush(&mut run);
					self.open_track = None;
					if self.token(index).is_some_and(|token| token.depth == 0) {
						self.subtitle_field = false;
					}
				}
				_ => self.flush(&mut run),
			}
			index += 1;
		}
		self.flush(&mut run);
	}

	fn flush(&mut self, run: &mut Option<(usize, usize)>) {
		if let Some((first, last)) = run.take() {
			let span = self.span(first, last);
			self.out
				.unrecognised
				.push(Spanned::new(self.raw(span), span));
			self.open_track = None;
		}
	}

	/// Reads a bracket that follows a dub or voice-over marker as the studio that made it:
	/// `MVO (Studio Name)`. Returns the closing bracket when it did.
	fn take_studio(&mut self, open: usize) -> Option<usize> {
		let close = self.token(open)?.partner?;
		let track = self.out.audio.get(self.open_track?)?;
		let dubbed = matches!(track.value.kind, AudioKind::Dub | AudioKind::VoiceOver);
		if !dubbed || track.value.studio.is_some() {
			return None;
		}
		let plain = (open + 1..close)
			.all(|inside| !self.is_claimed(inside) && self.item_covering(inside).is_none());
		if !plain {
			return None;
		}
		let (first, last) = self.words_between(open + 1, close)?;
		let studio = self.raw(self.span(first, last));
		let closing = self.span(close, close);
		let track = self.out.audio.get_mut(self.open_track?)?;
		track.value.studio = Some(studio);
		track.span = track.span.join(closing);
		self.claim(open, close);
		Some(close)
	}

	fn finish(mut self) -> ParsedRelease {
		let out = &mut self.out;
		if self.cross_season {
			// Whatever else was read describes one season, and the name does not.
			out.seasons = None;
			out.episodes = None;
		}
		out.numbering = if self.cross_season {
			Numbering::CrossSeason
		} else if out.seasons.is_some() {
			Numbering::Seasonal
		} else if out.episodes.is_some() {
			Numbering::Absolute
		} else if out.air_date.is_some() {
			Numbering::Daily
		} else {
			Numbering::None
		};

		let seasons = out
			.seasons
			.as_ref()
			.map_or(0, |seasons| seasons.value.numbers().len());
		let episodes = out.episodes.as_ref().map(|episodes| &episodes.value);
		out.shape = match (seasons, episodes) {
			_ if self.cross_season => PackShape::MultiEpisode,
			(2.., _) => PackShape::MultiSeasonPack,
			(1, None) => PackShape::SeasonPack,
			(1, Some(Episodes::Partial { first: 1, last, of })) if last == of && *of > 1 => {
				PackShape::SeasonPack
			}
			(_, Some(episodes)) if episodes.count() == 1 => PackShape::SingleEpisode,
			(_, Some(_)) => PackShape::MultiEpisode,
			(_, None) if out.air_date.is_some() => PackShape::SingleEpisode,
			(_, None) if self.complete_series => PackShape::CompleteSeries,
			(_, None) => PackShape::Movie,
		};

		if let (Some(source), Some(resolution)) = (&out.source, &out.resolution)
			&& source.value.is_standard_definition()
			&& resolution.value >= Resolution::Hd720
		{
			let span = source.span.join(resolution.span);
			out.upscale
				.push(Spanned::new(UpscaleSignal::SourceBelowResolution, span));
		}

		if out.original_audio.is_none() {
			let dubbed = out
				.audio
				.iter()
				.filter(|track| matches!(track.value.kind, AudioKind::Dub | AudioKind::VoiceOver))
				.map(|track| DubSignal::Dubbed(track.span));
			out.dub.extend(dubbed);
			if out.family == Family::Tracker {
				out.dub.push(DubSignal::NoOriginalMarker);
			}
		}
		self.out
	}
}

/// Sets a field that holds one value. A second, different value is refused; the same value
/// again is fine.
fn set_once<T: PartialEq>(slot: &mut Option<Spanned<T>>, value: T, span: Span) -> bool {
	if let Some(existing) = slot {
		return existing.value == value;
	}
	*slot = Some(Spanned::new(value, span));
	true
}
