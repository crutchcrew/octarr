//! Scene-style names, format by format.

use super::*;

fn assert_rows(rows: &[Row]) {
	for (input, expected) in rows {
		let parsed = parse(input);

		assert_eq!(parsed, expected(input), "{input}");
	}
}

#[test]
fn episodes() {
	assert_rows(&[
		("Example.Show.S02E05.1080p.WEB-DL.x264-GROUP", |input| {
			ParsedRelease {
				titles: vec![title(input, "Example.Show", "example show")],
				seasons: field(input, "S02", Seasons::List(vec![2])),
				episodes: field(input, "E05", Episodes::List(vec![5])),
				numbering: Numbering::Seasonal,
				source: field(input, "WEB-DL", Source::WebDl),
				resolution: field(input, "1080p", Resolution::Hd1080),
				codec: field(input, "x264", VideoCodec::H264),
				group: Some(text(input, "GROUP")),
				shape: PackShape::SingleEpisode,
				..blank(Family::Scene)
			}
		}),
		("Example.Show.S02E05-E07.720p.HDTV.x264-GROUP", |input| {
			ParsedRelease {
				titles: vec![title(input, "Example.Show", "example show")],
				seasons: field(input, "S02", Seasons::List(vec![2])),
				episodes: field(input, "E05-E07", Episodes::Range { first: 5, last: 7 }),
				numbering: Numbering::Seasonal,
				source: field(input, "HDTV", Source::Hdtv),
				resolution: field(input, "720p", Resolution::Hd720),
				codec: field(input, "x264", VideoCodec::H264),
				group: Some(text(input, "GROUP")),
				shape: PackShape::MultiEpisode,
				..blank(Family::Scene)
			}
		}),
		("Example.Show.S02E05E06.720p.HDTV.x264-GROUP", |input| {
			ParsedRelease {
				titles: vec![title(input, "Example.Show", "example show")],
				seasons: field(input, "S02", Seasons::List(vec![2])),
				episodes: field(input, "E05E06", Episodes::List(vec![5, 6])),
				numbering: Numbering::Seasonal,
				source: field(input, "HDTV", Source::Hdtv),
				resolution: field(input, "720p", Resolution::Hd720),
				codec: field(input, "x264", VideoCodec::H264),
				group: Some(text(input, "GROUP")),
				shape: PackShape::MultiEpisode,
				..blank(Family::Scene)
			}
		}),
		("example show 2x05 hdtv xvid-grp", |input| ParsedRelease {
			titles: vec![title(input, "example show", "example show")],
			seasons: field(input, "2x05", Seasons::List(vec![2])),
			episodes: field(input, "2x05", Episodes::List(vec![5])),
			numbering: Numbering::Seasonal,
			source: field(input, "hdtv", Source::Hdtv),
			codec: field(input, "xvid", VideoCodec::Xvid),
			group: Some(text(input, "grp")),
			shape: PackShape::SingleEpisode,
			..blank(Family::Scene)
		}),
		("Example Show S2 - 05 [720p]", |input| ParsedRelease {
			titles: vec![title(input, "Example Show", "example show")],
			seasons: field(input, "S2", Seasons::List(vec![2])),
			episodes: field(input, "05", Episodes::List(vec![5])),
			numbering: Numbering::Seasonal,
			resolution: field(input, "720p", Resolution::Hd720),
			shape: PackShape::SingleEpisode,
			..blank(Family::Scene)
		}),
	]);
}

#[test]
fn file_names_with_an_episode_title() {
	assert_rows(&[
		(
			"Example.Show.S01E02.Second.Chances.1080p.WEB-DL.AAC2.0.H.264-GRP.mkv",
			|input| ParsedRelease {
				titles: vec![title(input, "Example.Show", "example show")],
				seasons: field(input, "S01", Seasons::List(vec![1])),
				episodes: field(input, "E02", Episodes::List(vec![2])),
				numbering: Numbering::Seasonal,
				episode_title: Some(title(input, "Second.Chances", "second chances")),
				source: field(input, "WEB-DL", Source::WebDl),
				resolution: field(input, "1080p", Resolution::Hd1080),
				codec: field(input, "H.264", VideoCodec::H264),
				audio_codec: field(input, "AAC2.0", AudioCodec::Aac),
				audio_channels: field(input, "AAC2.0", Channels { main: 2, lfe: 0 }),
				group: Some(text(input, "GRP")),
				shape: PackShape::SingleEpisode,
				container: Some(text(input, "mkv")),
				..blank(Family::Scene)
			},
		),
		("Example's Show! - S01E01 - It Begins, Again.avi", |input| {
			ParsedRelease {
				titles: vec![title(input, "Example's Show!", "examples show")],
				seasons: field(input, "S01", Seasons::List(vec![1])),
				episodes: field(input, "E01", Episodes::List(vec![1])),
				numbering: Numbering::Seasonal,
				episode_title: Some(title(input, "It Begins, Again", "it begins again")),
				shape: PackShape::SingleEpisode,
				container: Some(text(input, "avi")),
				..blank(Family::Scene)
			}
		}),
	]);
}

#[test]
fn packs() {
	assert_rows(&[
		("Example.Show.S02.1080p.BluRay.x265-GROUP", |input| {
			ParsedRelease {
				titles: vec![title(input, "Example.Show", "example show")],
				seasons: field(input, "S02", Seasons::List(vec![2])),
				numbering: Numbering::Seasonal,
				source: field(input, "BluRay", Source::BluRay),
				resolution: field(input, "1080p", Resolution::Hd1080),
				codec: field(input, "x265", VideoCodec::H265),
				group: Some(text(input, "GROUP")),
				shape: PackShape::SeasonPack,
				..blank(Family::Scene)
			}
		}),
		("Example Show Season 2 Complete 720p WEB-DL", |input| {
			ParsedRelease {
				titles: vec![title(input, "Example Show", "example show")],
				seasons: field(input, "Season 2", Seasons::List(vec![2])),
				numbering: Numbering::Seasonal,
				source: field(input, "WEB-DL", Source::WebDl),
				resolution: field(input, "720p", Resolution::Hd720),
				shape: PackShape::SeasonPack,
				markers: vec![entry(input, "Complete", Marker::Complete)],
				..blank(Family::Scene)
			}
		}),
		(
			"Example.Show.S01-S03.1080p.WEB-DL.DDP5.1.H.264-GROUP",
			|input| ParsedRelease {
				titles: vec![title(input, "Example.Show", "example show")],
				seasons: field(input, "S01-S03", Seasons::Range { first: 1, last: 3 }),
				numbering: Numbering::Seasonal,
				source: field(input, "WEB-DL", Source::WebDl),
				resolution: field(input, "1080p", Resolution::Hd1080),
				codec: field(input, "H.264", VideoCodec::H264),
				audio_codec: field(input, "DDP5.1", AudioCodec::Eac3),
				audio_channels: field(input, "DDP5.1", Channels { main: 5, lfe: 1 }),
				group: Some(text(input, "GROUP")),
				shape: PackShape::MultiSeasonPack,
				..blank(Family::Scene)
			},
		),
		("Example.Show.S01.S02.S03.720p.WEBRip.x264-GROUP", |input| {
			ParsedRelease {
				titles: vec![title(input, "Example.Show", "example show")],
				seasons: field(input, "S01.S02.S03", Seasons::List(vec![1, 2, 3])),
				numbering: Numbering::Seasonal,
				source: field(input, "WEBRip", Source::WebRip),
				resolution: field(input, "720p", Resolution::Hd720),
				codec: field(input, "x264", VideoCodec::H264),
				group: Some(text(input, "GROUP")),
				shape: PackShape::MultiSeasonPack,
				..blank(Family::Scene)
			}
		}),
		// With no season beside it, "complete" alone announces the whole show; before a disc
		// source it is the whole disc.
		("Example.Show.COMPLETE.720p.WEB-DL.DD+5.1-GRP", |input| {
			ParsedRelease {
				titles: vec![title(input, "Example.Show", "example show")],
				source: field(input, "WEB-DL", Source::WebDl),
				resolution: field(input, "720p", Resolution::Hd720),
				audio_codec: field(input, "DD+5.1", AudioCodec::Eac3),
				audio_channels: field(input, "DD+5.1", Channels { main: 5, lfe: 1 }),
				group: Some(text(input, "GRP")),
				shape: PackShape::CompleteSeries,
				markers: vec![entry(input, "COMPLETE", Marker::Complete)],
				..blank(Family::Scene)
			}
		}),
		("Example.Movie.2019.COMPLETE.BLURAY-GRP", |input| {
			ParsedRelease {
				titles: vec![title(input, "Example.Movie", "example movie")],
				years: field(input, "2019", YearSpan::single(2019)),
				source: field(input, "COMPLETE.BLURAY", Source::BluRay),
				group: Some(text(input, "GRP")),
				..blank(Family::Scene)
			}
		}),
		(
			"Example.Show.COMPLETE.SERIES.720p.WEB-DL.AAC2.0-GRP",
			|input| ParsedRelease {
				titles: vec![title(input, "Example.Show", "example show")],
				source: field(input, "WEB-DL", Source::WebDl),
				resolution: field(input, "720p", Resolution::Hd720),
				audio_codec: field(input, "AAC2.0", AudioCodec::Aac),
				audio_channels: field(input, "AAC2.0", Channels { main: 2, lfe: 0 }),
				group: Some(text(input, "GRP")),
				shape: PackShape::CompleteSeries,
				markers: vec![entry(input, "COMPLETE.SERIES", Marker::Complete)],
				..blank(Family::Scene)
			},
		),
	]);
}

#[test]
fn daily_and_absolute_numbering() {
	assert_rows(&[
		("Example.Show.2024.03.15.720p.HDTV.x264-GROUP", |input| {
			ParsedRelease {
				titles: vec![title(input, "Example.Show", "example show")],
				air_date: field(
					input,
					"2024.03.15",
					AirDate {
						year: 2024,
						month: 3,
						day: 15,
					},
				),
				numbering: Numbering::Daily,
				source: field(input, "HDTV", Source::Hdtv),
				resolution: field(input, "720p", Resolution::Hd720),
				codec: field(input, "x264", VideoCodec::H264),
				group: Some(text(input, "GROUP")),
				shape: PackShape::SingleEpisode,
				..blank(Family::Scene)
			}
		}),
		(
			"[Fansubs] Example Show - 05 [1080p][ABCD1234].mkv",
			|input| ParsedRelease {
				titles: vec![title(input, "Example Show", "example show")],
				episodes: field(input, "05", Episodes::List(vec![5])),
				numbering: Numbering::Absolute,
				resolution: field(input, "1080p", Resolution::Hd1080),
				group: Some(text(input, "Fansubs")),
				shape: PackShape::SingleEpisode,
				container: Some(text(input, "mkv")),
				unrecognised: vec![text(input, "ABCD1234")],
				..blank(Family::Scene)
			},
		),
		("Example Show - 01-12 [1080p]", |input| ParsedRelease {
			titles: vec![title(input, "Example Show", "example show")],
			episodes: field(input, "01-12", Episodes::Range { first: 1, last: 12 }),
			numbering: Numbering::Absolute,
			resolution: field(input, "1080p", Resolution::Hd1080),
			shape: PackShape::MultiEpisode,
			..blank(Family::Scene)
		}),
		("Example Show Episode 12 720p", |input| ParsedRelease {
			titles: vec![title(input, "Example Show", "example show")],
			episodes: field(input, "Episode 12", Episodes::List(vec![12])),
			numbering: Numbering::Absolute,
			resolution: field(input, "720p", Resolution::Hd720),
			shape: PackShape::SingleEpisode,
			..blank(Family::Scene)
		}),
		// One digit after a dash is a sequel, not an episode.
		("Example Movie - 2 1080p BluRay", |input| ParsedRelease {
			titles: vec![title(input, "Example Movie - 2", "example movie 2")],
			source: field(input, "BluRay", Source::BluRay),
			resolution: field(input, "1080p", Resolution::Hd1080),
			..blank(Family::Scene)
		}),
	]);
}

#[test]
fn movies_and_years() {
	assert_rows(&[
		(
			"Example Movie (2019) 2160p UHD BluRay REMUX HDR TrueHD 7.1-GRP",
			|input| ParsedRelease {
				titles: vec![title(input, "Example Movie", "example movie")],
				years: field(input, "2019", YearSpan::single(2019)),
				source: field(input, "BluRay", Source::BluRay),
				resolution: field(input, "2160p", Resolution::Uhd2160),
				audio_codec: field(input, "TrueHD 7.1", AudioCodec::TrueHd),
				audio_channels: field(input, "TrueHD 7.1", Channels { main: 7, lfe: 1 }),
				group: Some(text(input, "GRP")),
				markers: vec![
					entry(input, "REMUX", Marker::Remux),
					entry(input, "HDR", Marker::Hdr),
				],
				..blank(Family::Scene)
			},
		),
		// A year that opens the title, or is followed by another year, belongs to the title.
		("Example.2099.2015.1080p.BluRay.x264-GRP", |input| {
			ParsedRelease {
				titles: vec![dated_title(input, "Example.2099", "example", Some(2099))],
				years: field(input, "2015", YearSpan::single(2015)),
				source: field(input, "BluRay", Source::BluRay),
				resolution: field(input, "1080p", Resolution::Hd1080),
				codec: field(input, "x264", VideoCodec::H264),
				group: Some(text(input, "GRP")),
				..blank(Family::Scene)
			}
		}),
		("2031.Example.Odyssey.1080p.WEBRip.x265", |input| {
			ParsedRelease {
				titles: vec![title(input, "2031.Example.Odyssey", "2031 example odyssey")],
				source: field(input, "WEBRip", Source::WebRip),
				resolution: field(input, "1080p", Resolution::Hd1080),
				codec: field(input, "x265", VideoCodec::H265),
				..blank(Family::Scene)
			}
		}),
		(
			"Example.Show.2019.S01E02.PROPER.1080p.WEB.h264-GRP",
			|input| ParsedRelease {
				titles: vec![title(input, "Example.Show", "example show")],
				seasons: field(input, "S01", Seasons::List(vec![1])),
				episodes: field(input, "E02", Episodes::List(vec![2])),
				numbering: Numbering::Seasonal,
				years: field(input, "2019", YearSpan::single(2019)),
				source: field(input, "WEB", Source::WebDl),
				resolution: field(input, "1080p", Resolution::Hd1080),
				codec: field(input, "h264", VideoCodec::H264),
				group: Some(text(input, "GRP")),
				revision: field(input, "PROPER", Revision::Proper),
				shape: PackShape::SingleEpisode,
				..blank(Family::Scene)
			},
		),
		(
			"Example Show AKA Sample Programme S01E01 REPACK 720p HDTV",
			|input| ParsedRelease {
				titles: vec![
					title(input, "Example Show", "example show"),
					title(input, "Sample Programme", "sample programme"),
				],
				seasons: field(input, "S01", Seasons::List(vec![1])),
				episodes: field(input, "E01", Episodes::List(vec![1])),
				numbering: Numbering::Seasonal,
				source: field(input, "HDTV", Source::Hdtv),
				resolution: field(input, "720p", Resolution::Hd720),
				revision: field(input, "REPACK", Revision::Repack),
				shape: PackShape::SingleEpisode,
				..blank(Family::Scene)
			},
		),
	]);
}

#[test]
fn languages_and_candidate_markers() {
	assert_rows(&[
		(
			"The.Example.2019.GERMAN.DL.1080p.BluRay.x265-GRP",
			|input| ParsedRelease {
				titles: vec![title(input, "The.Example", "example")],
				years: field(input, "2019", YearSpan::single(2019)),
				source: field(input, "BluRay", Source::BluRay),
				resolution: field(input, "1080p", Resolution::Hd1080),
				codec: field(input, "x265", VideoCodec::H265),
				audio: vec![entry(
					input,
					"GERMAN",
					track(AudioKind::Unspecified, Some(Language::German), None),
				)],
				group: Some(text(input, "GRP")),
				markers: vec![entry(input, "DL", Marker::DualAudio)],
				..blank(Family::Scene)
			},
		),
		// A language name between the title and the episode is a tag, not a title word.
		("Example.Show.FRENCH.S01E02.720p.WEBRip.x264-GRP", |input| {
			ParsedRelease {
				titles: vec![title(input, "Example.Show", "example show")],
				seasons: field(input, "S01", Seasons::List(vec![1])),
				episodes: field(input, "E02", Episodes::List(vec![2])),
				numbering: Numbering::Seasonal,
				source: field(input, "WEBRip", Source::WebRip),
				resolution: field(input, "720p", Resolution::Hd720),
				codec: field(input, "x264", VideoCodec::H264),
				audio: vec![entry(
					input,
					"FRENCH",
					track(AudioKind::Unspecified, Some(Language::French), None),
				)],
				group: Some(text(input, "GRP")),
				shape: PackShape::SingleEpisode,
				..blank(Family::Scene)
			}
		}),
		("Example.Show.S02E05.VOSTFR.1080p.WEB.H264-GRP", |input| {
			ParsedRelease {
				titles: vec![title(input, "Example.Show", "example show")],
				seasons: field(input, "S02", Seasons::List(vec![2])),
				episodes: field(input, "E05", Episodes::List(vec![5])),
				numbering: Numbering::Seasonal,
				source: field(input, "WEB", Source::WebDl),
				resolution: field(input, "1080p", Resolution::Hd1080),
				codec: field(input, "H264", VideoCodec::H264),
				original_audio: Some(at(input, "VOSTFR")),
				subtitles: vec![entry(input, "VOSTFR", subtitles(Language::French))],
				group: Some(text(input, "GRP")),
				shape: PackShape::SingleEpisode,
				..blank(Family::Scene)
			}
		}),
		// `F-D8` and `F-D10` in one name: an upscale by keyword and by source, and a "MULTi".
		(
			"Example.Show.S01E01.DVDRip.1080p.AI.Upscale.DDP5.1.MULTi-GRP",
			|input| ParsedRelease {
				titles: vec![title(input, "Example.Show", "example show")],
				seasons: field(input, "S01", Seasons::List(vec![1])),
				episodes: field(input, "E01", Episodes::List(vec![1])),
				numbering: Numbering::Seasonal,
				source: field(input, "DVDRip", Source::Dvd),
				resolution: field(input, "1080p", Resolution::Hd1080),
				audio_codec: field(input, "DDP5.1", AudioCodec::Eac3),
				audio_channels: field(input, "DDP5.1", Channels { main: 5, lfe: 1 }),
				group: Some(text(input, "GRP")),
				shape: PackShape::SingleEpisode,
				upscale: vec![
					entry(input, "AI.Upscale", UpscaleSignal::Keyword),
					entry(input, "DVDRip.1080p", UpscaleSignal::SourceBelowResolution),
				],
				dub: vec![DubSignal::Multi(at(input, "MULTi"))],
				..blank(Family::Scene)
			},
		),
		(
			"Example.Show.S03.RUSSIAN.DUBBED.720p.HDTV.XviD-GRP",
			|input| ParsedRelease {
				titles: vec![title(input, "Example.Show", "example show")],
				seasons: field(input, "S03", Seasons::List(vec![3])),
				numbering: Numbering::Seasonal,
				source: field(input, "HDTV", Source::Hdtv),
				resolution: field(input, "720p", Resolution::Hd720),
				codec: field(input, "XviD", VideoCodec::Xvid),
				audio: vec![
					entry(
						input,
						"RUSSIAN",
						track(AudioKind::Unspecified, Some(Language::Russian), None),
					),
					entry(input, "DUBBED", track(AudioKind::Dub, None, None)),
				],
				group: Some(text(input, "GRP")),
				shape: PackShape::SeasonPack,
				dub: vec![DubSignal::Dubbed(at(input, "DUBBED"))],
				..blank(Family::Scene)
			},
		),
	]);
}

#[test]
fn folders_fragments_and_leftovers() {
	assert_rows(&[
		("Season 2", |input| ParsedRelease {
			seasons: field(input, "Season 2", Seasons::List(vec![2])),
			numbering: Numbering::Seasonal,
			shape: PackShape::SeasonPack,
			..blank(Family::Scene)
		}),
		("Example Show", |input| ParsedRelease {
			titles: vec![title(input, "Example Show", "example show")],
			..blank(Family::Scene)
		}),
		("Éxample Shöw S01E01", |input| ParsedRelease {
			titles: vec![title(input, "Éxample Shöw", "example show")],
			seasons: field(input, "S01", Seasons::List(vec![1])),
			episodes: field(input, "E01", Episodes::List(vec![1])),
			numbering: Numbering::Seasonal,
			shape: PackShape::SingleEpisode,
			..blank(Family::Scene)
		}),
		// A second resolution and a word nothing knows are reported, not dropped.
		(
			"Example.Show.S01E01.720p.1080p.HDTV.Qwfp.Zxcv-GRP",
			|input| ParsedRelease {
				titles: vec![title(input, "Example.Show", "example show")],
				seasons: field(input, "S01", Seasons::List(vec![1])),
				episodes: field(input, "E01", Episodes::List(vec![1])),
				numbering: Numbering::Seasonal,
				source: field(input, "HDTV", Source::Hdtv),
				resolution: field(input, "720p", Resolution::Hd720),
				group: Some(text(input, "GRP")),
				shape: PackShape::SingleEpisode,
				unrecognised: vec![text(input, "1080p"), text(input, "Qwfp.Zxcv")],
				..blank(Family::Scene)
			},
		),
		("", |_| blank(Family::Scene)),
		("-- [] ((", |_| blank(Family::Scene)),
	]);
}

#[test]
fn input_past_the_cap_is_reported_as_cut_off() {
	let input = format!("Example.Show.S01E01.{}", "x".repeat(5000));
	let parsed = parse(&input);

	assert_eq!(parsed.truncated_at, Some(4096));
	assert_eq!(
		parsed.seasons.map(|seasons| seasons.value),
		Some(Seasons::List(vec![1]))
	);
}

#[test]
fn a_year_with_title_words_after_it_stays_in_the_title() {
	assert_rows(&[
		("Example.2041.Part.2.1080p.WEB-DL.x264-GRP", |input| {
			ParsedRelease {
				titles: vec![title(input, "Example.2041.Part.2", "example 2041 part 2")],
				source: field(input, "WEB-DL", Source::WebDl),
				resolution: field(input, "1080p", Resolution::Hd1080),
				codec: field(input, "x264", VideoCodec::H264),
				group: Some(text(input, "GRP")),
				..blank(Family::Scene)
			}
		}),
		// Tags between the year and the anchor are no title words: the year still ends it.
		("Example.Show.2041.GERMAN.S01.1080p.WEB.x264-GRP", |input| {
			ParsedRelease {
				titles: vec![title(input, "Example.Show", "example show")],
				seasons: field(input, "S01", Seasons::List(vec![1])),
				numbering: Numbering::Seasonal,
				years: field(input, "2041", YearSpan::single(2041)),
				source: field(input, "WEB", Source::WebDl),
				resolution: field(input, "1080p", Resolution::Hd1080),
				codec: field(input, "x264", VideoCodec::H264),
				audio: vec![entry(
					input,
					"GERMAN",
					track(AudioKind::Unspecified, Some(Language::German), None),
				)],
				group: Some(text(input, "GRP")),
				shape: PackShape::SeasonPack,
				..blank(Family::Scene)
			}
		}),
	]);
}

#[test]
fn a_range_across_seasons_is_kept_whole_and_unplaced() {
	assert_rows(&[
		(
			"Example.Show.S01E08-S02E10.1080p.WEB-DL.x264-GRP",
			|input| ParsedRelease {
				titles: vec![title(input, "Example.Show", "example show")],
				numbering: Numbering::CrossSeason,
				source: field(input, "WEB-DL", Source::WebDl),
				resolution: field(input, "1080p", Resolution::Hd1080),
				codec: field(input, "x264", VideoCodec::H264),
				group: Some(text(input, "GRP")),
				shape: PackShape::MultiEpisode,
				unrecognised: vec![text(input, "S01E08-S02E10")],
				..blank(Family::Scene)
			},
		),
		// A range whose start the tagger read on its own is no less of one.
		(
			"Example.Show.S01E08E09-S02E10.720p.HDTV.x264-GRP",
			|input| ParsedRelease {
				titles: vec![title(input, "Example.Show", "example show")],
				numbering: Numbering::CrossSeason,
				source: field(input, "HDTV", Source::Hdtv),
				resolution: field(input, "720p", Resolution::Hd720),
				codec: field(input, "x264", VideoCodec::H264),
				group: Some(text(input, "GRP")),
				shape: PackShape::MultiEpisode,
				unrecognised: vec![text(input, "S02E10")],
				..blank(Family::Scene)
			},
		),
		("example show 1x08-2x10 hdtv xvid-grp", |input| {
			ParsedRelease {
				titles: vec![title(input, "example show", "example show")],
				numbering: Numbering::CrossSeason,
				source: field(input, "hdtv", Source::Hdtv),
				codec: field(input, "xvid", VideoCodec::Xvid),
				group: Some(text(input, "grp")),
				shape: PackShape::MultiEpisode,
				unrecognised: vec![text(input, "1x08-2x10")],
				..blank(Family::Scene)
			}
		}),
	]);
}
