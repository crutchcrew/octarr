//! Tests that read a name end to end. Every title, group, studio and person in them is invented;
//! only the structure of the names is real.

mod coverage;
mod matching;
mod properties;
mod scene;
mod tracker;

use super::*;

/// A table row: a name, and the structure it has to parse to.
type Row = (&'static str, fn(&str) -> ParsedRelease);

/// Where `needle` first stands in `input`. A needle that is not there gives a span no parse
/// produces, so the assertion that uses it fails.
fn at(input: &str, needle: &str) -> Span {
	nth(input, needle, 0)
}

/// Where `needle` stands in `input` for the `skip + 1`-th time.
fn nth(input: &str, needle: &str, skip: usize) -> Span {
	input
		.match_indices(needle)
		.nth(skip)
		.map_or(Span::new(usize::MAX, usize::MAX), |(start, found)| {
			Span::new(start, start + found.len())
		})
}

/// A field read from the first `needle` in `input`.
#[expect(
	clippy::unnecessary_wraps,
	reason = "every field it fills is an `Option`, and the rows read better without a `Some` each"
)]
fn field<T>(input: &str, needle: &str, value: T) -> Option<Spanned<T>> {
	Some(Spanned::new(value, at(input, needle)))
}

/// An entry of a list field, read from the first `needle` in `input`.
fn entry<T>(input: &str, needle: &str, value: T) -> Spanned<T> {
	Spanned::new(value, at(input, needle))
}

fn text(input: &str, needle: &str) -> Spanned<String> {
	entry(input, needle, needle.to_owned())
}

fn title(input: &str, raw: &str, key: &str) -> ParsedTitle {
	dated_title(input, raw, key, None)
}

fn dated_title(input: &str, raw: &str, key: &str, year: Option<u16>) -> ParsedTitle {
	ParsedTitle {
		raw: raw.to_owned(),
		normalized: NormalizedTitle {
			key: key.to_owned(),
			year,
		},
		span: at(input, raw),
	}
}

fn track(kind: AudioKind, language: Option<Language>, studio: Option<&str>) -> AudioTrack {
	AudioTrack {
		kind,
		language,
		studio: studio.map(str::to_owned),
	}
}

fn subtitles(language: Language) -> SubtitleTrack {
	SubtitleTrack {
		language: Some(language),
	}
}

/// A release with nothing read: the base every expected structure is written on.
fn blank(family: Family) -> ParsedRelease {
	ParsedRelease {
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
	}
}

fn season(number: u32, episodes: u32, first: u16, last: u16) -> SeasonInfo {
	SeasonInfo {
		number,
		episodes,
		years: Some(YearSpan::new(first, last)),
	}
}

/// An invented show: 3 specials, then seasons of 10, 12, 8 and 14 episodes from 2001 to 2004.
fn example_layout() -> SeasonLayout {
	SeasonLayout::new([
		season(0, 3, 2001, 2004),
		season(1, 10, 2001, 2001),
		season(2, 12, 2002, 2003),
		season(3, 8, 2003, 2003),
		season(4, 14, 2004, 2004),
	])
}
