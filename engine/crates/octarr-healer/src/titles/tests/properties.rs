//! Properties that hold for every input, checked on generated ones.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::select;

use super::*;

/// The pieces release names are made of, and some that only look like them.
const FRAGMENTS: &[&str] = &[
	"Example",
	"Show",
	"Пример",
	"Шоу",
	"Éxample",
	"Straße",
	"ǅungla",
	"例の番組",
	"The",
	"aka",
	"S01",
	"S1",
	"s02e05",
	"S02E05E06",
	"E07",
	"E1",
	"2x05",
	"Season",
	"Seasons",
	"Сезон",
	"Episodes",
	"Серии",
	"of",
	"из",
	"1",
	"2",
	"05",
	"6",
	"10",
	"12",
	"45",
	"100",
	"2001",
	"2004",
	"2019",
	"03",
	"15",
	"1080p",
	"720p",
	"2160p",
	"WEB",
	"DL",
	"WEBRip",
	"BluRay",
	"DVDRip",
	"HDTV",
	"x264",
	"H",
	"264",
	"DDP5",
	"AAC",
	"DTS",
	"HD",
	"MA",
	"5",
	"0",
	"7",
	"MULTi",
	"GERMAN",
	"Rus",
	"Eng",
	"Dub",
	"MVO",
	"Original",
	"Sub",
	"AI",
	"Upscale",
	"Complete",
	"Series",
	"PROPER",
	"REPACK",
	"GROUP",
	"mkv",
	"/",
	"-",
	"+",
	":",
	",",
	"[",
	"]",
	"(",
	")",
	"'",
	"&",
	"!",
];

/// Separators that leave no token: any run of them reads as one.
const SOFT: &[&str] = &[" ", ".", "_", "  ", "..", " . ", "\t", "\u{a0}", "_ _"];

fn fragment() -> impl Strategy<Value = &'static str> {
	select(FRAGMENTS)
}

/// Names built from the fragments: likely to reach every branch of the parser.
fn name() -> impl Strategy<Value = String> {
	vec((fragment(), prop_oneof![Just(""), select(SOFT)]), 0..24).prop_map(|parts| {
		parts
			.into_iter()
			.flat_map(|(piece, gap)| [piece, gap])
			.collect()
	})
}

/// The same name twice, differing only in what separates the pieces where anything does.
fn respaced_names() -> impl Strategy<Value = (String, String)> {
	let gap = prop_oneof![Just(None), (select(SOFT), select(SOFT)).prop_map(Some)];
	let padding = || prop_oneof![Just(""), select(SOFT)];
	(padding(), padding(), vec((fragment(), gap), 0..24)).prop_map(|(left, right, parts)| {
		let mut one = String::from(left);
		let mut other = String::from(right);
		for (piece, gap) in parts {
			one.push_str(piece);
			other.push_str(piece);
			if let Some((first, second)) = gap {
				one.push_str(first);
				other.push_str(second);
			}
		}
		(one, other)
	})
}

/// A title of a few words in several scripts, with the punctuation titles carry.
fn show_title() -> impl Strategy<Value = String> {
	let word = select(
		&[
			"Example",
			"Show",
			"Placeholder",
			"Harbour",
			"Пример",
			"Ещё",
			"Éxample",
			"Straße",
			"The",
			"A",
			"and",
			"&",
			"2019",
			"2",
			"of",
		][..],
	);
	let joiner = select(&[" ", ": ", " - ", ".", ", ", "'s "][..]);
	vec((word, joiner), 1..6).prop_map(|parts| {
		parts
			.into_iter()
			.flat_map(|(word, joiner)| [word, joiner])
			.collect()
	})
}

/// The case-folded form of `text`, with every run of soft separators as one space: what is
/// left of a raw string once case and spacing are taken away.
fn squash(text: &str) -> String {
	let folded: String = text
		.to_lowercase()
		.to_uppercase()
		.to_lowercase()
		.chars()
		.map(|c| {
			if c.is_whitespace() || matches!(c, '.' | '_') {
				' '
			} else {
				c
			}
		})
		.collect();
	folded.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn strip<T>(field: &mut Option<Spanned<T>>) {
	if let Some(field) = field {
		field.span = Span::new(0, 0);
	}
}

/// A parse with everything that depends on case, spacing or position removed.
fn essence(mut release: ParsedRelease) -> ParsedRelease {
	let nowhere = Span::new(0, 0);
	let strip_title = |title: &mut ParsedTitle| {
		title.raw = squash(&title.raw);
		title.span = nowhere;
	};
	let strip_text = |text: &mut Spanned<String>| {
		text.value = squash(&text.value);
		text.span = nowhere;
	};

	release.titles.iter_mut().for_each(strip_title);
	release.episode_title.iter_mut().for_each(strip_title);
	strip(&mut release.seasons);
	strip(&mut release.episodes);
	strip(&mut release.air_date);
	strip(&mut release.years);
	strip(&mut release.source);
	strip(&mut release.resolution);
	strip(&mut release.codec);
	strip(&mut release.audio_codec);
	strip(&mut release.audio_channels);
	strip(&mut release.revision);
	for track in &mut release.audio {
		track.span = nowhere;
		track.value.studio = track.value.studio.as_deref().map(squash);
	}
	release.original_audio = release.original_audio.map(|_| nowhere);
	release
		.subtitles
		.iter_mut()
		.for_each(|track| track.span = nowhere);
	release.group.iter_mut().for_each(strip_text);
	release
		.upscale
		.iter_mut()
		.for_each(|signal| signal.span = nowhere);
	for signal in &mut release.dub {
		*signal = match signal {
			DubSignal::Multi(_) => DubSignal::Multi(nowhere),
			DubSignal::Dubbed(_) => DubSignal::Dubbed(nowhere),
			DubSignal::NoOriginalMarker => DubSignal::NoOriginalMarker,
		};
	}
	release.source_tags.iter_mut().for_each(strip_text);
	release
		.markers
		.iter_mut()
		.for_each(|marker| marker.span = nowhere);
	release.container.iter_mut().for_each(strip_text);
	release.unrecognised.iter_mut().for_each(strip_text);
	release.truncated_at = None;
	release
}

/// Every span a parse reports.
fn spans(release: &ParsedRelease) -> Vec<Span> {
	let mut spans: Vec<Span> = [
		release.seasons.as_ref().map(|field| field.span),
		release.episodes.as_ref().map(|field| field.span),
		release.air_date.as_ref().map(|field| field.span),
		release.years.as_ref().map(|field| field.span),
		release.source.as_ref().map(|field| field.span),
		release.resolution.as_ref().map(|field| field.span),
		release.codec.as_ref().map(|field| field.span),
		release.audio_codec.as_ref().map(|field| field.span),
		release.audio_channels.as_ref().map(|field| field.span),
		release.group.as_ref().map(|field| field.span),
		release.revision.as_ref().map(|field| field.span),
		release.container.as_ref().map(|field| field.span),
		release.original_audio,
	]
	.into_iter()
	.flatten()
	.collect();
	spans.extend(
		release
			.titles
			.iter()
			.chain(&release.episode_title)
			.map(|title| title.span),
	);
	spans.extend(release.audio.iter().map(|track| track.span));
	spans.extend(release.subtitles.iter().map(|track| track.span));
	spans.extend(release.upscale.iter().map(|signal| signal.span));
	spans.extend(
		release
			.source_tags
			.iter()
			.chain(&release.unrecognised)
			.map(|text| text.span),
	);
	spans.extend(release.markers.iter().map(|marker| marker.span));
	spans.extend(release.dub.iter().filter_map(|signal| match signal {
		DubSignal::Multi(span) | DubSignal::Dubbed(span) => Some(*span),
		DubSignal::NoOriginalMarker => None,
	}));
	spans
}

fn layout() -> impl Strategy<Value = SeasonLayout> {
	(prop::option::of(0_u32..6), vec(0_u32..30, 0..12)).prop_map(|(specials, counts)| {
		let regular = counts
			.into_iter()
			.zip(1_u32..)
			.map(|(episodes, number)| SeasonInfo {
				number,
				episodes,
				years: u16::try_from(number)
					.ok()
					.map(|offset| YearSpan::single(2000 + offset)),
			});
		let specials = specials.map(|episodes| SeasonInfo {
			number: 0,
			episodes,
			years: None,
		});
		SeasonLayout::new(specials.into_iter().chain(regular))
	})
}

fn range_request() -> impl Strategy<Value = RangeRequest> {
	let years = prop::option::of((1998_u16..2016, 0_u16..4))
		.prop_map(|years| years.map(|(first, length)| YearSpan::new(first, first + length)));
	(
		0_u32..400,
		0_u32..400,
		0_u32..14,
		prop::option::of(0_u32..400),
		years,
	)
		.prop_map(
			|(first, last, anchor_season, declared_total, years)| RangeRequest {
				first,
				last,
				anchor_season,
				declared_total,
				years,
			},
		)
}

/// The regular episodes a count reaches from `anchor`, written out one by one: seasons with
/// consecutive numbers, each with episodes. What `map_range` works out by arithmetic is held
/// against this list.
fn counted_from(layout: &SeasonLayout, anchor: u32) -> Vec<EpisodeId> {
	let mut reached = Vec::new();
	let mut number = anchor;
	while number > 0
		&& let Some(season) = layout.season(number).filter(|season| season.episodes > 0)
	{
		reached.extend((1..=season.episodes).map(|episode| EpisodeId::new(number, episode)));
		number += 1;
	}
	reached
}

/// What a written release carries, decided before its name is.
#[derive(Debug, Clone, Copy)]
enum Carries {
	/// `S02E05`.
	Episode { season: u32, episode: u32 },
	/// `S02E05-E07`.
	Run { season: u32, first: u32, last: u32 },
	/// `S02`.
	Season(u32),
	/// `S01-S03`.
	Seasons { first: u32, last: u32 },
	/// A tracker's `S2 / E1-7 of 9`.
	Part { season: u32, first: u32, last: u32 },
	/// A tracker's count through the seasons it lists: `S2-4 / : 1-30`.
	Count {
		first: u32,
		last: u32,
		episodes: u32,
	},
}

/// An invented show and a release of it, made together: the name is written from the episodes
/// it is meant to carry, so what a correct reading gives is known without reading it.
#[derive(Debug, Clone)]
struct Written {
	/// The episodes of season 1, 2, and so on. Season `n` aired in the year `2000 + n`.
	counts: Vec<u32>,
	title: &'static str,
	carries: Carries,
	/// Whether the name gives the years its episodes aired in.
	dated: bool,
}

impl Written {
	fn count(&self, season: u32) -> u32 {
		usize::try_from(season)
			.ok()
			.and_then(|season| season.checked_sub(1))
			.and_then(|index| self.counts.get(index))
			.copied()
			.unwrap_or(0)
	}

	fn layout(&self) -> SeasonLayout {
		SeasonLayout::new(
			self.counts
				.iter()
				.zip(1_u16..)
				.map(|(episodes, number)| SeasonInfo {
					number: u32::from(number),
					episodes: *episodes,
					years: Some(YearSpan::single(2000 + number)),
				}),
		)
	}

	/// The episodes the release was written to carry, ascending.
	fn episodes(&self) -> BTreeSet<EpisodeId> {
		let whole = |season: u32| {
			(1..=self.count(season)).map(move |episode| EpisodeId::new(season, episode))
		};
		match self.carries {
			Carries::Episode { season, episode } => [EpisodeId::new(season, episode)].into(),
			Carries::Run {
				season,
				first,
				last,
			}
			| Carries::Part {
				season,
				first,
				last,
			} => (first..=last)
				.map(|episode| EpisodeId::new(season, episode))
				.collect(),
			Carries::Season(season) => whole(season).collect(),
			Carries::Seasons { first, last } => (first..=last).flat_map(whole).collect(),
			Carries::Count {
				first,
				last,
				episodes,
			} => (first..=last)
				.flat_map(whole)
				.take(usize::try_from(episodes).unwrap_or(usize::MAX))
				.collect(),
		}
	}

	/// The years the written episodes aired in, when the name gives them.
	fn years(&self) -> Option<YearSpan> {
		let year = |season: u32| u16::try_from(2000 + season).ok();
		let carried = self.episodes();
		let (first, last) = (carried.first()?, carried.last()?);
		let whole_seasons = matches!(self.carries, Carries::Seasons { .. });
		(self.dated && !whole_seasons)
			.then(|| Some(YearSpan::new(year(first.season)?, year(last.season)?)))
			.flatten()
	}

	fn title_as_written(&self) -> String {
		match self.carries {
			Carries::Part { .. } | Carries::Count { .. } => self.title.to_owned(),
			_ => self.title.replace(' ', "."),
		}
	}

	fn name(&self) -> String {
		let title = self.title_as_written();
		let years = self.years().map(|years| {
			if years.first == years.last {
				years.first.to_string()
			} else {
				format!("{}-{}", years.first, years.last)
			}
		});
		let dot_year = years
			.as_ref()
			.map_or_else(String::new, |year| format!(".{year}"));
		let block_year = years
			.as_ref()
			.map_or_else(String::new, |years| format!("{years}, "));
		match self.carries {
			Carries::Episode { season, episode } => {
				format!("{title}{dot_year}.S{season:02}E{episode:02}.1080p.WEB-DL.x264-GRP")
			}
			Carries::Run {
				season,
				first,
				last,
			} => format!(
				"{title}{dot_year}.S{season:02}E{first:02}-E{last:02}.1080p.WEB-DL.x264-GRP"
			),
			Carries::Season(season) => {
				format!("{title}{dot_year}.S{season:02}.1080p.WEB-DL.x264-GRP")
			}
			Carries::Seasons { first, last } => {
				format!("{title}.S{first:02}-S{last:02}.1080p.WEB-DL.x264-GRP")
			}
			Carries::Part {
				season,
				first,
				last,
			} => format!(
				"{title} / S{season} / E{first}-{last} of {} [{block_year}WEB-DL 1080p] Original",
				self.count(season)
			),
			Carries::Count {
				first,
				last,
				episodes,
			} => {
				let seasons = if first == last {
					format!("S{first}")
				} else {
					format!("S{first}-{last}")
				};
				format!("{title} / {seasons} / : 1-{episodes} [{block_year}WEB-DL 1080p] Original")
			}
		}
	}

	/// The seasons, the episodes and the shape a correct reading of the name gives.
	fn structure(&self) -> (Family, Vec<u32>, Option<Episodes>, PackShape) {
		match self.carries {
			Carries::Episode { season, episode } => (
				Family::Scene,
				vec![season],
				Some(Episodes::List(vec![episode])),
				PackShape::SingleEpisode,
			),
			Carries::Run {
				season,
				first,
				last,
			} => (
				Family::Scene,
				vec![season],
				Some(Episodes::Range { first, last }),
				PackShape::MultiEpisode,
			),
			Carries::Season(season) => (Family::Scene, vec![season], None, PackShape::SeasonPack),
			Carries::Seasons { first, last } => (
				Family::Scene,
				(first..=last).collect(),
				None,
				PackShape::MultiSeasonPack,
			),
			Carries::Part {
				season,
				first,
				last,
			} => {
				let of = self.count(season);
				(
					Family::Tracker,
					vec![season],
					Some(Episodes::Partial { first, last, of }),
					if first == 1 && last == of {
						PackShape::SeasonPack
					} else {
						PackShape::MultiEpisode
					},
				)
			}
			Carries::Count {
				first,
				last,
				episodes,
			} => (
				Family::Tracker,
				(first..=last).collect(),
				Some(Episodes::Range {
					first: 1,
					last: episodes,
				}),
				if first == last {
					PackShape::MultiEpisode
				} else {
					PackShape::MultiSeasonPack
				},
			),
		}
	}
}

fn written() -> impl Strategy<Value = Written> {
	let title = select(
		&[
			"Example Show",
			"Placeholder Harbour",
			"Пример Шоу",
			"Sample Winter Meadow",
		][..],
	);
	(
		vec(1_u32..16, 1..7),
		title,
		0_u32..6,
		any::<(u32, u32, u32)>(),
		any::<bool>(),
	)
		.prop_map(|(counts, title, kind, (a, b, c), dated)| {
			let mut written = Written {
				counts,
				title,
				carries: Carries::Season(1),
				dated,
			};
			// A seed becomes a number from 1 to `bound`.
			let pick = |seed: u32, bound: u32| seed % bound.max(1) + 1;
			let seasons = u32::try_from(written.counts.len()).unwrap_or(1);
			let season = pick(a, seasons);
			let other = pick(b, seasons);
			let (first_season, last_season) = (season.min(other), season.max(other));
			let count = written.count(season);
			let (low, high) = (pick(b, count), pick(c, count));
			let (first, last) = (low.min(high), low.max(high));
			let episode = Carries::Episode {
				season,
				episode: first,
			};
			written.carries = match kind {
				1 if first < last => Carries::Run {
					season,
					first,
					last,
				},
				4 if first < last => Carries::Part {
					season,
					first,
					last,
				},
				0 | 1 | 4 => episode,
				3 if first_season < last_season => Carries::Seasons {
					first: first_season,
					last: last_season,
				},
				5 => {
					let total = (first_season..=last_season)
						.map(|season| written.count(season))
						.sum();
					// A count of one episode is not written as a range.
					match pick(c, total) {
						1 => Carries::Season(first_season),
						episodes => Carries::Count {
							first: first_season,
							last: last_season,
							episodes,
						},
					}
				}
				_ => Carries::Season(season),
			};
			written
		})
}

proptest! {
	#[test]
	fn any_string_parses_to_spans_inside_it(input in any::<String>()) {
		let parsed = parse(&input);

		for span in spans(&parsed) {
			prop_assert!(span.start <= span.end && input.get(span.start..span.end).is_some());
		}
	}

	#[test]
	fn any_name_parses_to_spans_inside_it(input in name()) {
		let parsed = parse(&input);

		for span in spans(&parsed) {
			prop_assert!(span.start <= span.end && input.get(span.start..span.end).is_some());
		}
		for title in &parsed.titles {
			prop_assert_eq!(title.span.slice(&input), title.raw.as_str());
		}
	}

	#[test]
	fn parsing_twice_gives_the_same_result(input in prop_oneof![any::<String>(), name()]) {
		let first = parse(&input);
		let second = parse(&input);

		prop_assert_eq!(first, second);
	}

	#[test]
	fn case_does_not_change_what_is_read(input in name()) {
		let as_written = essence(parse(&input));
		let upper = essence(parse(&input.to_uppercase()));
		let lower = essence(parse(&input.to_lowercase()));

		prop_assert_eq!(&as_written, &upper);
		prop_assert_eq!(&as_written, &lower);
	}

	#[test]
	fn case_does_not_change_what_is_read_in_any_script(input in any::<String>()) {
		let upper = essence(parse(&input.to_uppercase()));
		let lower = essence(parse(&input.to_lowercase()));

		prop_assert_eq!(upper, lower);
	}

	#[test]
	fn separator_runs_do_not_change_what_is_read((one, other) in respaced_names()) {
		let first = essence(parse(&one));
		let second = essence(parse(&other));

		prop_assert_eq!(first, second);
	}

	#[test]
	fn a_range_never_leaves_the_show_or_repeats_an_episode(
		layout in layout(),
		request in range_request(),
	) {
		let mapping = map_range(&layout, &request);
		let episodes: Vec<EpisodeId> = mapping.episodes().collect();
		let unplaced: u32 = mapping
			.problems
			.iter()
			.map(|problem| match problem {
				RangeProblem::BeyondShow(count) | RangeProblem::UnknownCount { beyond: count, .. } => *count,
				_ => 0,
			})
			.sum();
		// The same range, taken from the episodes written out one by one.
		let reachable = counted_from(&layout, request.anchor_season);
		let valid = request.first > 0 && request.first <= request.last;
		let asked = if valid { request.last - request.first + 1 } else { 0 };
		let expected: Vec<EpisodeId> = reachable
			.iter()
			.copied()
			.skip(usize::try_from(request.first.saturating_sub(1)).unwrap_or(usize::MAX))
			.take(usize::try_from(asked).unwrap_or(usize::MAX))
			.collect();
		let left_over = if reachable.is_empty() {
			0
		} else {
			asked - u32::try_from(expected.len()).unwrap_or(asked)
		};

		prop_assert_eq!(&episodes, &expected);
		prop_assert_eq!(unplaced, left_over);
		prop_assert_eq!(mapping.fit == RangeFit::Inconsistent, !mapping.problems.is_empty());
		if mapping.fit == RangeFit::Exact {
			prop_assert!(mapping.slices.iter().all(SeasonSlice::is_whole));
		}
	}

	#[test]
	fn a_written_release_reads_back_as_it_was_built(written in written()) {
		let name = written.name();
		let parsed = parse(&name);
		let (family, seasons, episodes, shape) = written.structure();
		let titles: Vec<(String, String)> = parsed
			.titles
			.iter()
			.map(|title| (title.span.slice(&name).to_owned(), title.normalized.key.clone()))
			.collect();

		prop_assert_eq!(parsed.family, family, "{}", name);
		prop_assert_eq!(
			titles,
			[(written.title_as_written(), written.title.to_lowercase())],
			"{}", name
		);
		prop_assert_eq!(parsed.seasons.map(|seasons| seasons.value.numbers()), Some(seasons), "{}", name);
		prop_assert_eq!(parsed.episodes.map(|episodes| episodes.value), episodes, "{}", name);
		prop_assert_eq!(parsed.shape, shape, "{}", name);
		prop_assert_eq!(parsed.years.map(|years| years.value), written.years(), "{}", name);
		prop_assert_eq!(parsed.resolution.map(|field| field.value), Some(Resolution::Hd1080));
		prop_assert_eq!(parsed.source.map(|field| field.value), Some(Source::WebDl));
		prop_assert_eq!(parsed.unrecognised, [], "{}", name);
	}

	#[test]
	fn a_written_release_covers_the_episodes_it_was_built_from(
		written in written(),
		wanted in vec((1_u32..8, 1_u32..18), 0..30),
	) {
		let name = written.name();
		let missing: BTreeSet<EpisodeId> =
			wanted.into_iter().map(|(season, episode)| EpisodeId::new(season, episode)).collect();
		let found = coverage(&parse(&name), &written.layout(), &missing);
		// Every expectation comes from the episodes the name was written from.
		let built = written.episodes();
		let covered: Vec<EpisodeId> = missing.intersection(&built).copied().collect();
		let uncovered: Vec<EpisodeId> = missing.difference(&built).copied().collect();
		let extra: Vec<EpisodeId> = built.difference(&missing).copied().collect();
		let fit = match (covered.is_empty(), uncovered.is_empty(), extra.is_empty()) {
			(true, _, _) => CoverageFit::Disjoint,
			(false, true, true) => CoverageFit::Exact,
			(false, true, false) => CoverageFit::Superset,
			(false, false, _) => CoverageFit::Partial,
		};
		let carried: Option<Vec<EpisodeId>> =
			found.carried.as_ref().ok().map(|carried| carried.episodes().collect());
		let year_check = found.carried.as_ref().ok().map(|carried| carried.year_check);

		prop_assert_eq!(carried, Some(built.iter().copied().collect::<Vec<_>>()), "{}", name);
		prop_assert_eq!(found.fit, fit, "{}", name);
		prop_assert_eq!(found.covered, covered, "{}", name);
		prop_assert_eq!(found.uncovered, uncovered, "{}", name);
		prop_assert_eq!(found.extra, extra, "{}", name);
		if written.years().is_some() {
			prop_assert_eq!(year_check, Some(YearCheck::Consistent), "{}", name);
		}
	}

	#[test]
	fn coverage_of_any_name_splits_the_missing_episodes_and_nothing_else(
		layout in layout(),
		input in name(),
		wanted in vec((0_u32..13, 1_u32..30), 0..40),
	) {
		let missing: BTreeSet<EpisodeId> =
			wanted.into_iter().map(|(season, episode)| EpisodeId::new(season, episode)).collect();
		let found = coverage(&parse(&input), &layout, &missing);
		let covered: BTreeSet<EpisodeId> = found.covered.iter().copied().collect();
		let uncovered: BTreeSet<EpisodeId> = found.uncovered.iter().copied().collect();
		let extra: BTreeSet<EpisodeId> = found.extra.iter().copied().collect();

		prop_assert!(covered.is_disjoint(&uncovered));
		prop_assert_eq!(&covered | &uncovered, missing.clone());
		prop_assert!(extra.is_disjoint(&missing));
		prop_assert_eq!(extra.len(), found.extra.len());
		prop_assert!(extra.iter().all(|id| layout.contains(*id)));
		// What the fit should be is checked on releases whose episodes are known beforehand;
		// an arbitrary name only has to keep an unresolved release from covering anything.
		prop_assert_eq!(found.fit == CoverageFit::Unresolved, found.carried.is_err());
		if found.carried.is_err() {
			prop_assert!(covered.is_empty() && extra.is_empty());
		}
	}

	#[test]
	fn matching_is_symmetric(left in show_title(), right in show_title()) {
		let one = normalize_title(&left);
		let other = normalize_title(&right);
		let table_of = |title: &str| {
			let mut table = AliasTable::new();
			table.upsert_show(Show { id: 1_u8, title: title.to_owned(), years: None, last_season: None });
			table
		};
		let forwards = table_of(&left).match_title(&right, Evidence::default());
		let backwards = table_of(&right).match_title(&left, Evidence::default());

		prop_assert_eq!(same_title(&one, &other), same_title(&other, &one));
		prop_assert_eq!(forwards.matched().is_some(), backwards.matched().is_some());
		prop_assert_eq!(forwards.matched().is_some(), same_title(&one, &other));
	}

	#[test]
	fn a_title_matches_itself_however_it_is_written(title in show_title()) {
		let normalized = normalize_title(&title);
		let shouted = normalize_title(&title.to_uppercase());
		let dotted = normalize_title(&title.replace(' ', "."));
		let again = normalize_title(&format!("{} {}", normalized.key, normalized.year.map_or(String::new(), |year| year.to_string())));

		prop_assert_eq!(&normalized, &shouted);
		prop_assert_eq!(&normalized, &dotted);
		prop_assert_eq!(&normalized, &again);
		prop_assert_eq!(same_title(&normalized, &shouted), !normalized.is_empty());
	}

	#[test]
	fn normalising_any_string_is_stable_under_case(title in any::<String>()) {
		let upper = normalize_title(&title.to_uppercase());
		let lower = normalize_title(&title.to_lowercase());

		prop_assert_eq!(upper, lower);
	}
}

/// Inputs built to make a careless parser slow: deep nesting, endless lists, markers that almost
/// match. Each is far longer than the parser reads.
#[test]
fn adversarial_input_is_read_in_bounded_time() {
	let limit = Duration::from_secs(2);
	let inputs = [
		"[".repeat(200_000),
		"(".repeat(100_000) + &")".repeat(100_000),
		"Dub ".to_owned() + &"(a S1 ".repeat(50_000) + &")".repeat(50_000),
		"S1,".repeat(100_000),
		"S1-".repeat(100_000),
		"Example / : ".to_owned() + &"1,".repeat(100_000),
		"Example / ".to_owned() + &": 1-2 x ".repeat(50_000),
		"/ : ".repeat(100_000),
		"a-".repeat(200_000),
		"S01E01".repeat(50_000),
		"E1".repeat(100_000),
		"e1,2,3 of ".repeat(50_000),
		"Season ".repeat(60_000),
		"DTS-HD-".repeat(60_000),
		"2001-2002-".repeat(40_000),
		"a aka ".repeat(60_000),
		"Example [2001, ".to_owned() + &"x, ".repeat(100_000) + "]",
		"\u{301}".repeat(200_000),
		"ǅ".repeat(200_000),
	];

	for input in inputs {
		let started = Instant::now();
		let parsed = parse(&input);
		let elapsed = started.elapsed();

		assert!(elapsed < limit, "{elapsed:?} for {:?}…", input.get(..24));
		assert!(parsed.truncated_at.is_some());
	}
}

/// The same at the size the parser does read in full, where the work is largest.
#[test]
fn the_largest_input_read_in_full_is_quick() {
	let limit = Duration::from_secs(2);
	let patterns = [
		"[",
		"(a S1 ",
		"S1,",
		"/ : 1,",
		"a-",
		"Dub (S1 (",
		"e1,2 of ",
		"x ",
	];

	let repeated = patterns
		.iter()
		.map(|pattern| pattern.repeat(4096 / pattern.len()));
	// Brackets that all close inside the cap, around a tag: a dub marker in front of them must
	// not look into each one down to the tag.
	let nest =
		|head: &str, depth: usize| head.to_owned() + &"(".repeat(depth) + "S1" + &")".repeat(depth);
	let balanced = [
		nest("Dub ", 2040),
		nest("Example / S1 [2001, WEB-DL] MVO ", 2020),
		"Dub (".repeat(580) + "S1" + &")".repeat(580),
	];

	for input in repeated.chain(balanced) {
		let started = Instant::now();
		let parsed = parse(&input);
		let elapsed = started.elapsed();

		assert!(elapsed < limit, "{elapsed:?} for {:?}…", input.get(..24));
		assert_eq!(parsed.truncated_at, None, "{:?}…", input.get(..24));
	}
}
