//! What the reader gets out of well-formed MP4 files, however they are laid out.

use std::time::Duration;

use super::boxes::{self, atom, ftyp, mdat, moov, mvhd, packed};
use super::*;

/// A film with one track of each kind.
fn film() -> Vec<boxes::Track> {
	vec![
		boxes::Track {
			name: Some("Feature".to_owned()),
			..boxes::Track::video(1, *b"hvc1", 3840, 2160)
		},
		boxes::Track {
			language: packed(*b"deu"),
			extended_language: Some("de-AT"),
			name: Some("Surround".to_owned()),
			..boxes::Track::audio(2, *b"ec-3", 6, 48_000)
		},
		boxes::Track {
			language: packed(*b"fra"),
			enabled: false,
			..boxes::Track::text(3, *b"tx3g", 0xC000_0000)
		},
	]
}

#[test]
fn reads_every_field_of_a_track() {
	let file = boxes::file(&film());

	let media = complete(&file);

	assert_eq!(media.container, Container::Mp4);
	assert_eq!(media.duration, Some(Duration::from_mins(1)));
	assert_eq!(media.unread, []);
	assert_eq!(media.truncation, []);
	assert_eq!(media.expected_len, Some(size(file.len())));
	assert_eq!(
		media.tracks,
		[
			Track {
				number: 1,
				kind: TrackKind::Video,
				codec_id: "hvc1".to_owned(),
				codec: Codec::Hevc,
				language: Some(Language::new("und", LanguageSource::Iso639)),
				default: true,
				forced: false,
				name: Some("Feature".to_owned()),
				width: Some(3840),
				height: Some(2160),
				channels: None,
				sample_rate: None,
			},
			Track {
				number: 2,
				kind: TrackKind::Audio,
				codec_id: "ec-3".to_owned(),
				codec: Codec::Eac3,
				language: Some(Language::new("de-AT", LanguageSource::Bcp47)),
				default: true,
				forced: false,
				name: Some("Surround".to_owned()),
				width: None,
				height: None,
				channels: Some(6),
				sample_rate: Some(48_000),
			},
			Track {
				number: 3,
				kind: TrackKind::Subtitle,
				codec_id: "tx3g".to_owned(),
				codec: Codec::TimedText,
				language: Some(Language::new("fra", LanguageSource::Iso639)),
				default: false,
				forced: true,
				name: None,
				width: None,
				height: None,
				channels: None,
				sample_rate: None,
			},
		]
	);
	assert!(
		track(&media, 1)
			.language
			.as_ref()
			.is_some_and(Language::is_undetermined)
	);
	assert_eq!(code(track(&media, 2)).as_deref(), Some("deu"));
}

#[test]
fn reads_both_versions_of_the_headers() {
	let wide: Vec<boxes::Track> = film()
		.into_iter()
		.map(|track| boxes::Track {
			version: 1,
			..track
		})
		.collect();
	// Longer than the four bytes of version 0 can say: about 13 hours at this time scale
	let ticks = u64::from(u32::MAX) + 1000;
	let narrow_file = [ftyp(*b"isom"), moov(&mvhd(0, 600, 3_240_000), &film(), &[])].concat();
	let wide_file = [ftyp(*b"isom"), moov(&mvhd(1, 90_000, ticks), &wide, &[])].concat();

	let narrow = complete(&narrow_file);
	let wide = complete(&wide_file);

	assert_eq!(narrow.duration, Some(Duration::from_mins(90)));
	assert_eq!(
		wide.duration,
		Some(Duration::new(47_721, 869_944_444)),
		"{ticks} ticks of 1/90000 s"
	);
	assert_eq!(wide.tracks, narrow.tracks);
	assert_eq!(wide.tracks.len(), 3);
}

#[test]
fn finds_moov_behind_the_media_data() {
	let media_len = 3 * 1024 * 1024;
	let movie = moov(&mvhd(0, 1000, 60_000), &film(), &[]);
	let short = [
		ftyp(*b"isom"),
		atom(*b"free", &[0; 8]),
		mdat(media_len),
		movie.clone(),
	]
	.concat();
	let long = [
		ftyp(*b"isom"),
		boxes::wide_atom(*b"mdat", &vec![0x5A; media_len]),
		movie,
	]
	.concat();

	for file in [short, long] {
		let media = complete(&file);

		assert_eq!(media.tracks.len(), 3);
		assert_eq!(media.duration, Some(Duration::from_mins(1)));
		assert_eq!(media.expected_len, Some(size(file.len())));
		// The megabytes in between were jumped over, not read
		assert!(media.usage.bytes_read < 16 * 1024, "{:?}", media.usage);
		assert!(media.usage.seeks <= 2, "{:?}", media.usage);
	}
}

#[test]
fn skips_large_sample_tables_without_reading_them() {
	let tracks: Vec<boxes::Track> = film()
		.into_iter()
		.map(|track| boxes::Track {
			table: 500_000,
			..track
		})
		.collect();

	let media = complete(&boxes::file(&tracks));

	assert_eq!(media.tracks.len(), 3);
	assert!(media.usage.bytes_read < 32 * 1024, "{:?}", media.usage);
	assert!(media.usage.seeks <= 4, "{:?}", media.usage);
}

#[test]
fn tells_quicktime_from_mp4() {
	let movie = moov(&mvhd(0, 1000, 60_000), &film(), &[]);
	let branded = [ftyp(*b"qt  "), movie.clone()].concat();
	let old = [atom(*b"wide", &[]), mdat(100), movie.clone()].concat();
	let apple = [ftyp(*b"M4V "), movie].concat();

	let containers = [&branded, &old, &apple].map(|file| complete(file).container);

	assert_eq!(
		containers,
		[Container::QuickTime, Container::QuickTime, Container::Mp4]
	);
}

#[test]
fn walks_the_fragments_of_a_fragmented_file_only_within_its_budget() {
	let fragment = [atom(*b"moof", &[0; 100]), mdat(1000)].concat();
	let movie = moov(&mvhd(0, 1000, 0), &film(), &atom(*b"mvex", &[0; 32]));
	let file = [ftyp(*b"iso5"), movie, fragment.repeat(5000)].concat();

	let media = complete(&file);

	assert_eq!(media.tracks.len(), 3);
	assert_eq!(media.duration, None);
	assert_eq!(
		media.unread,
		[
			Unread {
				part: Part::ExpectedLen,
				reason: Reason::Budget
			},
			Unread {
				part: Part::Duration,
				reason: Reason::Fragmented
			},
		]
	);
	// The walk past the movie stops at half the budget
	assert!(
		media.usage.elements <= MAX_ELEMENTS / 2 + 1,
		"{:?}",
		media.usage
	);
	assert!(media.usage.seeks <= MAX_SEEKS / 2 + 1, "{:?}", media.usage);
	assert!(
		media.usage.bytes_read <= MAX_BYTES_READ / 2 + 4096,
		"{:?}",
		media.usage
	);
}

#[test]
fn keeps_a_duration_a_fragmented_file_does_write() {
	let movie = moov(&mvhd(0, 1000, 60_000), &film(), &atom(*b"mvex", &[0; 32]));

	let media = complete(&[ftyp(*b"iso5"), movie].concat());

	assert_eq!(media.duration, Some(Duration::from_mins(1)));
}

#[test]
fn says_when_fragments_come_before_any_movie_header() {
	let file = [ftyp(*b"iso5"), atom(*b"moof", &[0; 64]), mdat(64)].concat();

	let media = complete(&file);

	assert_eq!(media.why_unread(Part::Tracks), Some(Reason::NotIndexed));
	assert_eq!(media.why_unread(Part::Duration), Some(Reason::NotIndexed));
}

#[test]
fn reports_media_data_that_runs_past_the_end() {
	let whole = boxes::file(&film());
	let cut = whole.get(..whole.len() - 40).unwrap_or_default();

	let media = complete(cut);

	// The headers came first and are all there
	assert_eq!(media.tracks.len(), 3);
	assert_eq!(
		media.truncation,
		[Truncation::BoxPastEnd {
			kind: *b"mdat",
			expected_len: size(whole.len())
		}]
	);
	assert_eq!(media.expected_len, Some(size(whole.len())));
}

#[test]
fn says_when_the_cut_took_the_movie_header_with_it() {
	let whole = [
		ftyp(*b"isom"),
		mdat(5000),
		moov(&mvhd(0, 1000, 60_000), &film(), &[]),
	]
	.concat();
	let cut = whole.get(..3000).unwrap_or_default();

	let media = complete(cut);

	assert_eq!(media.tracks, []);
	assert!(media.is_truncated());
	assert_eq!(media.why_unread(Part::Tracks), Some(Reason::PastEnd));
	assert_eq!(media.why_unread(Part::Duration), Some(Reason::PastEnd));
}

#[test]
fn has_no_length_to_check_when_the_last_box_runs_to_the_end() {
	let movie = moov(&mvhd(0, 1000, 60_000), &film(), &[]);
	let file = [
		ftyp(*b"isom"),
		movie,
		boxes::lying(*b"mdat", 0, &[0x5A; 900]),
	]
	.concat();

	let media = complete(&file);

	assert_eq!(media.tracks.len(), 3);
	assert_eq!(media.expected_len, None);
	assert_eq!(
		media.unread,
		[Unread {
			part: Part::ExpectedLen,
			reason: Reason::UnknownSize
		}]
	);
	assert_eq!(media.truncation, []);
}

#[test]
fn reports_a_box_header_the_file_ends_inside() {
	let boxes = boxes::file(&film());
	let at = size(boxes.len());
	let rows: [(&[u8], u64); 5] = [
		// Too short for any header
		(&[0; 5], 8),
		(&[0, 0, 0, 0x40, b'f', b'r', b'e'], 8),
		// Short of a base header, with a size that already asks for a large one
		(&[0, 0, 0, 1, b'm', b'd'], 16),
		// A whole base header, and only part of the large size behind it
		(b"\x00\x00\x00\x01mdat\x00\x00\x00", 16),
		// And only part of the extended type of a `uuid` box
		(b"\x00\x00\x00\x40uuid\x11\x11\x11\x11", 24),
	];

	for (tail, header) in rows {
		let file = [boxes.as_slice(), tail].concat();

		let media = complete(&file);

		assert_eq!(media.tracks.len(), 3, "{tail:?}");
		assert_eq!(
			media.truncation,
			[Truncation::HeaderPastEnd {
				offset: at,
				expected_len: at + header
			}],
			"{tail:?}"
		);
		assert_eq!(media.expected_len, None, "{tail:?}");
		assert_eq!(
			media.why_unread(Part::ExpectedLen),
			Some(Reason::PastEnd),
			"{tail:?}"
		);
	}
}

#[test]
fn reads_the_second_version_of_the_sound_entry() {
	let tracks = [
		boxes::Track::audio_v2(1, *b"lpcm", 8, 192_000.0),
		boxes::Track::audio_v2(2, *b"lpcm", 0, f64::NAN),
		// A rate the 16 bits of the old entry cannot hold is written as zero
		boxes::Track::audio(3, *b"fLaC", 2, 0),
	];

	let media = complete(&boxes::file(&tracks));

	assert_eq!(
		(track(&media, 1).channels, track(&media, 1).sample_rate),
		(Some(8), Some(192_000))
	);
	assert_eq!(
		(track(&media, 2).channels, track(&media, 2).sample_rate),
		(None, None)
	);
	assert_eq!(
		(track(&media, 3).channels, track(&media, 3).sample_rate),
		(Some(2), None)
	);
}

#[test]
fn reads_what_each_kind_of_handler_and_entry_means() {
	let handled = |id, handler| boxes::Track {
		handler,
		..boxes::Track::text(id, *b"tx3g", 0x4000_0000)
	};
	let tracks = [
		handled(1, *b"sbtl"),
		handled(2, *b"subt"),
		handled(3, *b"text"),
		handled(4, *b"clcp"),
		handled(5, *b"tmcd"),
		handled(6, *b"meta"),
		// The flag belongs to `tx3g`; the same bit of another entry means something else
		boxes::Track::text(7, *b"wvtt", 0x8000_0000),
		boxes::Track {
			entries: 0,
			..boxes::Track::video(8, *b"avc1", 1280, 720)
		},
	];

	let media = complete(&boxes::file(&tracks));

	let kinds: Vec<TrackKind> = media.tracks.iter().map(|track| track.kind).collect();
	assert_eq!(
		kinds,
		[
			TrackKind::Subtitle,
			TrackKind::Subtitle,
			TrackKind::Subtitle,
			TrackKind::Subtitle,
			TrackKind::Other,
			TrackKind::Other,
			TrackKind::Subtitle,
			TrackKind::Video,
		]
	);
	assert!(media.tracks.iter().all(|track| !track.forced));
	assert_eq!(track(&media, 7).codec, Codec::WebVtt);
	// A sample description with no entry names no codec
	assert_eq!(
		(
			track(&media, 8).codec_id.as_str(),
			track(&media, 8).codec,
			track(&media, 8).width
		),
		("", Codec::Unknown, None)
	);
}

#[test]
fn reads_the_language_only_where_it_is_one() {
	let spoken = |id, language, extended_language| boxes::Track {
		language,
		extended_language,
		..boxes::Track::audio(id, *b"mp4a", 2, 44_100)
	};
	let tracks = [
		spoken(1, packed(*b"jpn"), None),
		// One of the numbered codes of old QuickTime files, kept as its number
		spoken(2, 11, None),
		spoken(3, 0x7FFF, None),
		spoken(4, 0x8000 | packed(*b"eng"), None),
		spoken(5, packed(*b"chi"), Some("zh-Hans-CN")),
		spoken(6, packed(*b"eng"), Some("")),
	];

	let media = complete(&boxes::file(&tracks));

	let languages: Vec<Option<(String, LanguageSource)>> = media
		.tracks
		.iter()
		.map(|track| {
			track
				.language
				.as_ref()
				.map(|language| (language.raw.clone(), language.source))
		})
		.collect();
	assert_eq!(
		languages,
		[
			Some(("jpn".to_owned(), LanguageSource::Iso639)),
			Some(("11".to_owned(), LanguageSource::Macintosh)),
			None,
			None,
			Some(("zh-Hans-CN".to_owned(), LanguageSource::Bcp47)),
			Some(("eng".to_owned(), LanguageSource::Iso639)),
		]
	);
	assert_eq!(code(track(&media, 5)).as_deref(), Some("zho"));
}

#[test]
fn says_why_a_duration_is_missing() {
	let with = |header: &[u8]| {
		let media = complete(&[ftyp(*b"isom"), moov(header, &film(), &[])].concat());

		(media.duration, media.why_unread(Part::Duration))
	};
	let unknown_version = boxes::full(*b"mvhd", 7, 0, &[0; 96]);
	let too_short = boxes::full(*b"mvhd", 1, 0, &[0; 20]);

	let rows = [
		(
			with(&mvhd(0, 1000, 1500)),
			(Some(Duration::from_millis(1500)), None),
		),
		(with(&mvhd(0, 1000, 0)), (Some(Duration::ZERO), None)),
		(with(&mvhd(0, 0, 1500)), (None, Some(Reason::Invalid))),
		(
			with(&mvhd(0, 1000, u64::from(u32::MAX))),
			(None, Some(Reason::Invalid)),
		),
		(
			with(&mvhd(1, 1000, u64::MAX)),
			(None, Some(Reason::Invalid)),
		),
		(with(&unknown_version), (None, Some(Reason::Invalid))),
		(with(&too_short), (None, Some(Reason::Invalid))),
		(with(&[]), (None, Some(Reason::Absent))),
	];

	for (index, (read, expected)) in rows.into_iter().enumerate() {
		assert_eq!(read, expected, "row {index}");
	}
}

#[test]
fn says_when_a_file_has_no_movie_header() {
	let media = complete(&[ftyp(*b"isom"), mdat(500)].concat());

	assert_eq!(media.tracks, []);
	assert_eq!(media.why_unread(Part::Tracks), Some(Reason::Absent));
	assert_eq!(media.why_unread(Part::Duration), Some(Reason::Absent));
	assert_eq!(media.truncation, []);
}

#[test]
fn reads_a_long_name_up_to_the_text_budget() {
	let tracks = [
		boxes::Track {
			// Two bytes each, so the name fills the budget exactly
			name: Some("й".repeat(MAX_TEXT_BYTES / 2)),
			..boxes::Track::video(1, *b"av01", 1280, 720)
		},
		boxes::Track::audio(2, *b"Opus", 2, 48_000),
	];

	let media = complete(&boxes::file(&tracks));

	assert_eq!(track(&media, 1).name, Some("й".repeat(MAX_TEXT_BYTES / 2)));
	assert_eq!(track(&media, 2).codec, Codec::Opus);
}

#[test]
fn names_the_common_codecs() {
	let rows: [(&[u8; 4], Codec); 26] = [
		(b"avc1", Codec::H264),
		(b"avc3", Codec::H264),
		(b"hvc1", Codec::Hevc),
		(b"hev1", Codec::Hevc),
		(b"dvh1", Codec::Hevc),
		(b"av01", Codec::Av1),
		(b"vp08", Codec::Vp8),
		(b"vp09", Codec::Vp9),
		(b"mp4v", Codec::Mpeg4Visual),
		(b"vc-1", Codec::Vc1),
		(b"apch", Codec::ProRes),
		(b"mp4a", Codec::Aac),
		(b"ac-3", Codec::Ac3),
		(b"ec-3", Codec::Eac3),
		(b"mlpa", Codec::TrueHd),
		(b"dtsc", Codec::Dts),
		(b"dtsh", Codec::Dts),
		(b"fLaC", Codec::Flac),
		(b"Opus", Codec::Opus),
		(b".mp3", Codec::Mp3),
		(b"alac", Codec::Alac),
		(b"sowt", Codec::Pcm),
		(b"tx3g", Codec::TimedText),
		(b"wvtt", Codec::WebVtt),
		(b"stpp", Codec::Ttml),
		(b"\xFFxyz", Codec::Unknown),
	];
	let tracks: Vec<boxes::Track> = (1..)
		.zip(rows)
		.map(|(id, (codec, _))| boxes::Track::video(id, *codec, 16, 16))
		.collect();

	let media = complete(&boxes::file(&tracks));

	for (track, (id, codec)) in media.tracks.iter().zip(rows) {
		assert_eq!(
			(track.codec_id.as_str(), track.codec),
			(String::from_utf8_lossy(id).as_ref(), codec)
		);
	}
	assert_eq!(media.tracks.len(), rows.len());
}

#[test]
fn reads_the_extended_type_of_a_uuid_box() {
	let header = mvhd(0, 1000, 60_000);
	let honest = atom(*b"uuid", &[[0x11; 16].as_slice(), &[0; 40]].concat());
	// Long enough for a size and a type, not for the sixteen bytes of the extended type
	let short = atom(*b"uuid", &[0x11; 8]);
	let fine = [ftyp(*b"isom"), moov(&header, &film(), &honest)].concat();
	let nested = [ftyp(*b"isom"), moov(&header, &film(), &short)].concat();
	let top = [
		ftyp(*b"isom"),
		boxes::lying(*b"uuid", 20, &[0x11; 12]),
		moov(&header, &film(), &[]),
	]
	.concat();

	let fine = complete(&fine);
	let (_, nested_stop) = partial(&nested);
	let (_, top_stop) = partial(&top);

	assert_eq!(fine.tracks.len(), 3);
	assert!(
		matches!(nested_stop, Stop::Malformed { .. }),
		"{nested_stop:?}"
	);
	assert_eq!(top_stop, Stop::Malformed { offset: 24 });
}

#[test]
fn a_sample_entry_must_fit_its_sample_description() {
	for claimed in [4, 5000] {
		let track = boxes::Track {
			entry_size: Some(claimed),
			..boxes::Track::video(1, *b"avc1", 1280, 720)
		};

		let (media, stop) = partial(&boxes::file(&[track]));

		assert!(
			matches!(stop, Stop::Malformed { .. }),
			"{claimed}: {stop:?}"
		);
		assert_eq!(media.tracks, [], "{claimed}");
	}
}

#[test]
fn a_box_of_size_zero_runs_to_the_end_of_its_parent() {
	let video = boxes::Track::video(1, *b"avc1", 1280, 720);
	let mut trak = video.trak();
	// `mdia` is the last box of the track; it says size 0
	let mdia_at = trak.len() - video.mdia().len();
	for byte in trak.iter_mut().skip(mdia_at).take(4) {
		*byte = 0;
	}
	let file = [
		ftyp(*b"isom"),
		atom(*b"moov", &[mvhd(0, 1000, 60_000), trak].concat()),
	]
	.concat();

	let media = complete(&file);

	assert_eq!(media.tracks.len(), 1);
	assert_eq!(track(&media, 1).kind, TrackKind::Video);
	assert_eq!(track(&media, 1).codec, Codec::H264);
	assert_eq!(track(&media, 1).width, Some(1280));
}

#[test]
fn ends_user_data_at_its_terminator_of_zeros() {
	let video = boxes::Track::video(1, *b"avc1", 1280, 720);
	let user_data = atom(*b"udta", &[atom(*b"name", b"Feature"), vec![0; 8]].concat());
	let trak = atom(*b"trak", &[user_data, video.mdia()].concat());
	let file = [
		ftyp(*b"isom"),
		atom(*b"moov", &[mvhd(0, 1000, 60_000), trak].concat()),
	]
	.concat();

	let media = complete(&file);

	assert_eq!(track(&media, 0).name.as_deref(), Some("Feature"));
	assert_eq!(track(&media, 0).codec, Codec::H264);
}

#[test]
fn reads_the_macintosh_language_codes_of_quicktime() {
	let spoken = |id, language, extended_language| boxes::Track {
		language,
		extended_language,
		..boxes::Track::audio(id, *b"mp4a", 2, 44_100)
	};
	let tracks = [
		spoken(1, 0, None),
		spoken(2, 11, None),
		spoken(3, 2, None),
		spoken(4, 0x7FFF, None),
		spoken(5, 0, Some("de")),
	];

	let media = complete(&boxes::file(&tracks));

	let mac = |raw: &str, code: &str| {
		Some(Language {
			code: LanguageCode::new(code),
			raw: raw.to_owned(),
			source: LanguageSource::Macintosh,
		})
	};
	assert_eq!(track(&media, 1).language, mac("0", "eng"));
	assert_eq!(track(&media, 2).language, mac("11", "jpn"));
	assert_eq!(track(&media, 3).language, mac("2", "deu"));
	assert_eq!(track(&media, 4).language, None);
	assert_eq!(
		track(&media, 5).language,
		Some(Language::new("de", LanguageSource::Bcp47))
	);
}

#[test]
fn walks_the_fragments_of_a_fragmented_file_for_a_cut() {
	let movie = moov(&mvhd(0, 1000, 0), &film(), &atom(*b"mvex", &[0; 32]));
	let front = [
		ftyp(*b"iso5"),
		movie,
		atom(*b"moof", &[0; 32]),
		mdat(100),
		atom(*b"moof", &[0; 32]),
	]
	.concat();
	// The last media data says it holds 5000 bytes; 100 made it to disk
	let file = [front.clone(), boxes::lying(*b"mdat", 5008, &[0; 100])].concat();

	let media = complete(&file);

	assert_eq!(media.tracks.len(), 3);
	assert_eq!(
		media.truncation,
		[Truncation::BoxPastEnd {
			kind: *b"mdat",
			expected_len: size(front.len()) + 5008
		}]
	);
}

#[test]
fn reads_the_forced_flags_of_a_text_track() {
	let rows = [
		(0xC000_0000, true),
		(0x8000_0000, true),
		(0x4000_0000, false),
		(0, false),
	];
	let tracks: Vec<boxes::Track> = (1..)
		.zip(rows)
		.map(|(id, (flags, _))| boxes::Track::text(id, *b"tx3g", flags))
		.collect();

	let media = complete(&boxes::file(&tracks));

	for (read, (flags, forced)) in media.tracks.iter().zip(rows) {
		assert_eq!(read.forced, forced, "{flags:#x}");
	}
}
