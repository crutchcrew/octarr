//! Tracker-style names, format by format.

use super::*;

fn assert_rows(rows: &[Row]) {
	for (input, expected) in rows {
		let parsed = parse(input);

		assert_eq!(parsed, expected(input), "{input}");
	}
}

#[test]
fn multi_season_packs() {
	assert_rows(&[
		(
			"Пример Шоу / Example Show / S1, 2, 3 / : 1-45 [2001-2004, WEB-DL 1080p] [Some Service] + Original + Sub RUS",
			|input| ParsedRelease {
				titles: vec![
					title(input, "Пример Шоу", "пример шоу"),
					title(input, "Example Show", "example show"),
				],
				seasons: field(input, "S1, 2, 3", Seasons::List(vec![1, 2, 3])),
				episodes: field(input, "1-45", Episodes::Range { first: 1, last: 45 }),
				numbering: Numbering::Seasonal,
				years: field(input, "2001-2004", YearSpan::new(2001, 2004)),
				source: field(input, "WEB-DL", Source::WebDl),
				resolution: field(input, "1080p", Resolution::Hd1080),
				audio: vec![entry(
					input,
					"Original",
					track(AudioKind::Original, None, None),
				)],
				original_audio: Some(at(input, "Original")),
				subtitles: vec![entry(input, "Sub RUS", subtitles(Language::Russian))],
				shape: PackShape::MultiSeasonPack,
				source_tags: vec![text(input, "Some Service")],
				..blank(Family::Tracker)
			},
		),
		(
			"Пример / Example Show / Seasons 1-4 / Episodes 1-44 of 44 [2001-2004, BDRip 1080p] Dub + Original + Sub Rus, Eng",
			|input| ParsedRelease {
				titles: vec![
					title(input, "Пример", "пример"),
					title(input, "Example Show", "example show"),
				],
				seasons: field(input, "Seasons 1-4", Seasons::Range { first: 1, last: 4 }),
				episodes: field(
					input,
					"Episodes 1-44 of 44",
					Episodes::Partial {
						first: 1,
						last: 44,
						of: 44,
					},
				),
				numbering: Numbering::Seasonal,
				years: field(input, "2001-2004", YearSpan::new(2001, 2004)),
				source: field(input, "BDRip", Source::BluRay),
				resolution: field(input, "1080p", Resolution::Hd1080),
				audio: vec![
					entry(input, "Dub", track(AudioKind::Dub, None, None)),
					entry(input, "Original", track(AudioKind::Original, None, None)),
				],
				original_audio: Some(at(input, "Original")),
				subtitles: vec![
					entry(input, "Sub Rus", subtitles(Language::Russian)),
					entry(input, "Eng", subtitles(Language::English)),
				],
				shape: PackShape::MultiSeasonPack,
				..blank(Family::Tracker)
			},
		),
	]);
}

#[test]
fn one_season_whole_and_in_part() {
	assert_rows(&[(
		"Example Show / Пример / Сезон: 2 / Серии: 1-7 из 9 (Some Person) [2020, Country, drama, WEB-DLRip 720p] MVO (Studio One) + Dub (Studio Two) + Original Eng + Sub (Rus, Eng)",
		|input| ParsedRelease {
			titles: vec![
				title(input, "Example Show", "example show"),
				title(input, "Пример", "пример"),
			],
			seasons: field(input, "Сезон: 2", Seasons::List(vec![2])),
			episodes: field(
				input,
				"Серии: 1-7 из 9",
				Episodes::Partial {
					first: 1,
					last: 7,
					of: 9,
				},
			),
			numbering: Numbering::Seasonal,
			years: field(input, "2020", YearSpan::single(2020)),
			source: field(input, "WEB-DLRip", Source::WebRip),
			resolution: field(input, "720p", Resolution::Hd720),
			audio: vec![
				entry(
					input,
					"MVO (Studio One)",
					track(AudioKind::VoiceOver, None, Some("Studio One")),
				),
				entry(
					input,
					"Dub (Studio Two)",
					track(AudioKind::Dub, None, Some("Studio Two")),
				),
				entry(
					input,
					"Original Eng",
					track(AudioKind::Original, Some(Language::English), None),
				),
			],
			original_audio: Some(at(input, "Original")),
			subtitles: vec![
				entry(input, "Sub (Rus", subtitles(Language::Russian)),
				Spanned::new(subtitles(Language::English), nth(input, "Eng", 1)),
			],
			shape: PackShape::MultiEpisode,
			unrecognised: vec![
				text(input, "Some Person"),
				text(input, "Country"),
				text(input, "drama"),
			],
			..blank(Family::Tracker)
		},
	)]);
}

#[test]
fn one_season_in_short_forms() {
	assert_rows(&[
		// No marker for the original audio beside the dub: both `F-D10` signals.
		(
			"Example Show / S2 / E1-7 of 9 [2020, WEB-DL 1080p] Dub",
			|input| ParsedRelease {
				titles: vec![title(input, "Example Show", "example show")],
				seasons: field(input, "S2", Seasons::List(vec![2])),
				episodes: field(
					input,
					"E1-7 of 9",
					Episodes::Partial {
						first: 1,
						last: 7,
						of: 9,
					},
				),
				numbering: Numbering::Seasonal,
				years: field(input, "2020", YearSpan::single(2020)),
				source: field(input, "WEB-DL", Source::WebDl),
				resolution: field(input, "1080p", Resolution::Hd1080),
				audio: vec![entry(input, "Dub", track(AudioKind::Dub, None, None))],
				shape: PackShape::MultiEpisode,
				dub: vec![
					DubSignal::Dubbed(at(input, "Dub")),
					DubSignal::NoOriginalMarker,
				],
				..blank(Family::Tracker)
			},
		),
		(
			"Example Show (Season 2: 1-10 of 10) [2020, WEB-DL 1080p] Original",
			|input| ParsedRelease {
				titles: vec![title(input, "Example Show", "example show")],
				seasons: field(input, "Season 2", Seasons::List(vec![2])),
				episodes: field(
					input,
					"1-10 of 10",
					Episodes::Partial {
						first: 1,
						last: 10,
						of: 10,
					},
				),
				numbering: Numbering::Seasonal,
				years: field(input, "2020", YearSpan::single(2020)),
				source: field(input, "WEB-DL", Source::WebDl),
				resolution: field(input, "1080p", Resolution::Hd1080),
				audio: vec![entry(
					input,
					"Original",
					track(AudioKind::Original, None, None),
				)],
				original_audio: Some(at(input, "Original")),
				shape: PackShape::SeasonPack,
				..blank(Family::Tracker)
			},
		),
		// The year in the title's own bracket stays with the title: it names the show.
		(
			"Example Show (2019) / S1 / E1-8 of 8 [2019, WEB-DL 2160p] MVO + Original",
			|input| ParsedRelease {
				titles: vec![dated_title(
					input,
					"Example Show (2019)",
					"example show",
					Some(2019),
				)],
				seasons: field(input, "S1", Seasons::List(vec![1])),
				episodes: field(
					input,
					"E1-8 of 8",
					Episodes::Partial {
						first: 1,
						last: 8,
						of: 8,
					},
				),
				numbering: Numbering::Seasonal,
				years: Some(Spanned::new(YearSpan::single(2019), nth(input, "2019", 1))),
				source: field(input, "WEB-DL", Source::WebDl),
				resolution: field(input, "2160p", Resolution::Uhd2160),
				audio: vec![
					entry(input, "MVO", track(AudioKind::VoiceOver, None, None)),
					entry(input, "Original", track(AudioKind::Original, None, None)),
				],
				original_audio: Some(at(input, "Original")),
				shape: PackShape::SeasonPack,
				..blank(Family::Tracker)
			},
		),
	]);
}

#[test]
fn counts_with_no_season_and_films() {
	assert_rows(&[
		("Example Show / : 1-24 [2005, HDTVRip 720p] Dub", |input| {
			ParsedRelease {
				titles: vec![title(input, "Example Show", "example show")],
				episodes: field(input, "1-24", Episodes::Range { first: 1, last: 24 }),
				numbering: Numbering::Absolute,
				years: field(input, "2005", YearSpan::single(2005)),
				source: field(input, "HDTVRip", Source::Hdtv),
				resolution: field(input, "720p", Resolution::Hd720),
				audio: vec![entry(input, "Dub", track(AudioKind::Dub, None, None))],
				shape: PackShape::MultiEpisode,
				dub: vec![
					DubSignal::Dubbed(at(input, "Dub")),
					DubSignal::NoOriginalMarker,
				],
				..blank(Family::Tracker)
			}
		}),
		(
			"Пример Фильма / Example Movie (Some Director) [2019, Country, drama, BDRip 1080p] Dub + Original Eng + Sub Rus",
			|input| ParsedRelease {
				titles: vec![
					title(input, "Пример Фильма", "пример фильма"),
					title(input, "Example Movie", "example movie"),
				],
				years: field(input, "2019", YearSpan::single(2019)),
				source: field(input, "BDRip", Source::BluRay),
				resolution: field(input, "1080p", Resolution::Hd1080),
				audio: vec![
					entry(input, "Dub", track(AudioKind::Dub, None, None)),
					entry(
						input,
						"Original Eng",
						track(AudioKind::Original, Some(Language::English), None),
					),
				],
				original_audio: Some(at(input, "Original")),
				subtitles: vec![entry(input, "Sub Rus", subtitles(Language::Russian))],
				unrecognised: vec![
					text(input, "Some Director"),
					text(input, "Country"),
					text(input, "drama"),
				],
				..blank(Family::Tracker)
			},
		),
		// A bracket block alone makes a name tracker-style, slashes or not.
		("Example Movie [2019, BDRip 1080p]", |input| ParsedRelease {
			titles: vec![title(input, "Example Movie", "example movie")],
			years: field(input, "2019", YearSpan::single(2019)),
			source: field(input, "BDRip", Source::BluRay),
			resolution: field(input, "1080p", Resolution::Hd1080),
			dub: vec![DubSignal::NoOriginalMarker],
			..blank(Family::Tracker)
		}),
	]);
}

#[test]
fn upscales_are_flagged_in_the_block() {
	assert_rows(&[(
		"Example Show / S1 / E1–10 of 10 [2001, DVDRip 1080p, AI Upscale] Original",
		|input| ParsedRelease {
			titles: vec![title(input, "Example Show", "example show")],
			seasons: field(input, "S1", Seasons::List(vec![1])),
			episodes: field(
				input,
				"E1–10 of 10",
				Episodes::Partial {
					first: 1,
					last: 10,
					of: 10,
				},
			),
			numbering: Numbering::Seasonal,
			years: field(input, "2001", YearSpan::single(2001)),
			source: field(input, "DVDRip", Source::Dvd),
			resolution: field(input, "1080p", Resolution::Hd1080),
			audio: vec![entry(
				input,
				"Original",
				track(AudioKind::Original, None, None),
			)],
			original_audio: Some(at(input, "Original")),
			shape: PackShape::SeasonPack,
			upscale: vec![
				entry(input, "AI Upscale", UpscaleSignal::Keyword),
				entry(input, "DVDRip 1080p", UpscaleSignal::SourceBelowResolution),
			],
			..blank(Family::Tracker)
		},
	)]);
}

#[test]
fn spans_stay_on_character_boundaries_in_mixed_scripts() {
	let input = "Ещё один Пример / Éxample Shöw / S1 / : 1-10 [2001, WEB-DL 720p] Original";
	let parsed = parse(input);
	let written: Vec<&str> = parsed
		.titles
		.iter()
		.map(|title| title.span.slice(input))
		.collect();
	let keys: Vec<&str> = parsed
		.titles
		.iter()
		.map(|title| title.normalized.key.as_str())
		.collect();

	assert_eq!(written, ["Ещё один Пример", "Éxample Shöw"]);
	assert_eq!(keys, ["еще один пример", "example show"]);
}

#[test]
fn original_outside_the_audio_fields_does_not_hide_a_dub() {
	let in_the_block = "Example Show / S1 / E1-10 of 10 [2019, WEB-DL 1080p, Original] Dub";
	let in_the_subtitles =
		"Example Show / S1 / E1-10 of 10 [2019, WEB-DL 1080p] Dub + Sub (Rus, Original)";
	let after_the_subtitles =
		"Example Show / S1 / E1-10 of 10 [2019, WEB-DL 1080p] Sub Rus + Original Eng";

	let among_the_subtitles =
		"Example Show / S1 / E1-10 of 10 [2019, WEB-DL 1080p] Dub + Sub Rus, Original";

	for input in [in_the_block, in_the_subtitles, among_the_subtitles] {
		let parsed = parse(input);

		assert_eq!(parsed.original_audio, None, "{input}");
		assert_eq!(
			parsed.audio,
			[entry(input, "Dub", track(AudioKind::Dub, None, None))],
			"{input}"
		);
		assert_eq!(
			parsed.dub,
			[
				DubSignal::Dubbed(at(input, "Dub")),
				DubSignal::NoOriginalMarker
			],
			"{input}"
		);
		assert_eq!(parsed.unrecognised, [text(input, "Original")], "{input}");
	}

	// A `+` ends the subtitle field, so the audio field after it is read as one.
	let parsed = parse(after_the_subtitles);

	assert_eq!(
		parsed.original_audio,
		Some(at(after_the_subtitles, "Original"))
	);
	assert_eq!(parsed.dub, []);
}

#[test]
fn a_studio_is_read_only_from_the_bracket_behind_its_marker() {
	let attached = "Example Show / S1 / E1-10 of 10 [2019, WEB-DL 1080p] Dub Rus (Studio One)";
	let apart = "Example Show / S1 / E1-10 of 10 [2019, WEB-DL 1080p] Dub [HDR] (Studio One)";
	let nested = "Example Show / S1 / E1-10 of 10 [2019, WEB-DL 1080p] Dub ((Studio One))";
	let behind = parse(attached);
	let later = parse(apart);
	let deeper = parse(nested);

	assert_eq!(
		behind.audio,
		[entry(
			attached,
			"Dub Rus (Studio One)",
			track(AudioKind::Dub, Some(Language::Russian), Some("Studio One")),
		)]
	);
	assert_eq!(
		later.audio,
		[entry(apart, "Dub", track(AudioKind::Dub, None, None))]
	);
	assert_eq!(later.unrecognised, [text(apart, "Studio One")]);
	assert_eq!(
		deeper.audio,
		[entry(
			nested,
			"Dub ((Studio One))",
			track(AudioKind::Dub, None, Some("Studio One")),
		)]
	);
}
