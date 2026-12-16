//! What the reader gets out of well-formed Matroska files, however they are laid out.

use std::time::Duration;

use super::ebml::{self, id};
use super::*;

/// A film with one track of each kind and every field written.
fn film() -> Vec<ebml::Track> {
	vec![
		ebml::Track {
			name: Some("Feature".to_owned()),
			language: Some("und"),
			default: Some(true),
			forced: Some(false),
			..ebml::Track::video(1, "V_MPEGH/ISO/HEVC", 3840, 2160)
		},
		ebml::Track {
			name: Some("Surround".to_owned()),
			language: Some("ger"),
			bcp47: Some("de-AT"),
			default: Some(true),
			..ebml::Track::audio(2, "A_EAC3", 6, 48_000.0)
		},
		ebml::Track {
			name: Some("Signs".to_owned()),
			language: Some("fre"),
			default: Some(false),
			forced: Some(true),
			..ebml::Track::subtitle(3, "S_HDMV/PGS")
		},
	]
}

#[test]
fn reads_every_field_of_a_track() {
	let file = ebml::plain(&film());

	let media = complete(&file);

	assert_eq!(media.container, Container::Matroska);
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
				codec_id: "V_MPEGH/ISO/HEVC".to_owned(),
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
				codec_id: "A_EAC3".to_owned(),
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
				codec_id: "S_HDMV/PGS".to_owned(),
				codec: Codec::Pgs,
				language: Some(Language::new("fre", LanguageSource::Iso639)),
				default: false,
				forced: true,
				name: Some("Signs".to_owned()),
				width: None,
				height: None,
				channels: None,
				sample_rate: None,
			},
		]
	);
	assert_eq!(code(track(&media, 1)).as_deref(), Some("und"));
	assert_eq!(code(track(&media, 2)).as_deref(), Some("deu"));
	assert_eq!(code(track(&media, 3)).as_deref(), Some("fra"));
}

#[test]
fn tells_webm_from_matroska_and_from_other_ebml() {
	let segment = ebml::element(id::SEGMENT, &ebml::info(1_000_000, 1000.0));
	let webm = [ebml::header("webm"), segment.clone()].concat();
	let other = [ebml::header("example"), segment.clone()].concat();
	let untyped = [ebml::element(id::EBML, &[]), segment.clone()].concat();
	let long_ids = [
		ebml::element(id::EBML, &ebml::unsigned(id::MAX_ID_LENGTH, 5)),
		segment,
	]
	.concat();

	let readings = [
		reading(&webm),
		reading(&other),
		reading(&untyped),
		reading(&long_ids),
	];

	assert_eq!(
		readings
			.each_ref()
			.map(|reading| reading.media().map(|media| media.container)),
		[Some(Container::WebM), None, Some(Container::Matroska), None]
	);
}

#[test]
fn fills_in_what_the_format_says_an_absent_element_means() {
	let bare = |kind| ebml::Track {
		number: kind,
		kind,
		codec: "X_EXAMPLE",
		..ebml::Track::default()
	};
	let file = ebml::plain(&[bare(1), bare(2), bare(0x11), bare(0x21)]);

	let media = complete(&file);

	let kinds: Vec<TrackKind> = media.tracks.iter().map(|track| track.kind).collect();
	assert_eq!(
		kinds,
		[
			TrackKind::Video,
			TrackKind::Audio,
			TrackKind::Subtitle,
			TrackKind::Other
		]
	);

	for track in &media.tracks {
		assert_eq!(
			track.language,
			Some(Language::new("eng", LanguageSource::Implied))
		);
		assert!(track.default && !track.forced);
		assert_eq!(
			(track.name.as_ref(), track.width, track.height),
			(None, None, None)
		);
		assert_eq!(track.codec, Codec::Unknown);
	}

	// Mono at 8 kHz is the format's default for sound, and for sound only
	assert_eq!(
		(track(&media, 2).channels, track(&media, 2).sample_rate),
		(Some(1), Some(8000))
	);
	assert_eq!(
		(track(&media, 1).channels, track(&media, 1).sample_rate),
		(None, None)
	);
}

#[test]
fn prefers_the_bcp47_language_and_the_output_sample_rate() {
	let tracks = [
		ebml::Track {
			language: Some("chi"),
			bcp47: Some("zh-Hant"),
			output_rate: Some(48_000.0),
			..ebml::Track::audio(1, "A_AAC/MPEG4/LC/SBR", 2, 24_000.0)
		},
		ebml::Track {
			language: Some("jpn"),
			bcp47: Some(""),
			..ebml::Track::audio(2, "A_DTS/LOSSLESS", 8, 96_000.0)
		},
		ebml::Track {
			language: Some("xx-not-a-language"),
			..ebml::Track::audio(3, "A_PCM/INT/LIT", 2, 44_100.0)
		},
	];

	let media = complete(&ebml::plain(&tracks));

	assert_eq!(
		track(&media, 1).language,
		Some(Language::new("zh-Hant", LanguageSource::Bcp47))
	);
	assert_eq!(code(track(&media, 1)).as_deref(), Some("zho"));
	assert_eq!(track(&media, 1).sample_rate, Some(48_000));
	assert_eq!(track(&media, 1).codec, Codec::Aac);
	// An empty tag says nothing, so the older element speaks
	assert_eq!(
		track(&media, 2).language,
		Some(Language::new("jpn", LanguageSource::Iso639))
	);
	assert_eq!(track(&media, 2).codec, Codec::Dts);
	assert_eq!(track(&media, 2).sample_rate, Some(96_000));
	// What is no language keeps its raw value and gets no code
	assert_eq!(code(track(&media, 3)), None);
	assert_eq!(
		track(&media, 3)
			.language
			.as_ref()
			.map(|language| language.raw.as_str()),
		Some("xx-not-a-language")
	);
	assert_eq!(track(&media, 3).codec, Codec::Pcm);
}

#[test]
fn works_out_the_duration_from_the_time_scale() {
	let with = |info: Vec<u8>| {
		let file = ebml::file(&[info, ebml::tracks(&film())].concat());

		let media = complete(&file);

		(media.duration, media.why_unread(Part::Duration))
	};
	let short_float = ebml::element(id::DURATION, &2500.0_f32.to_be_bytes());

	let rows = [
		(
			with(ebml::info(1_000_000, 5_400_000.0)),
			(Some(Duration::from_mins(90)), None),
		),
		// A scale of 100 ns, as some muxers write for finer timestamps
		(
			with(ebml::info(100_000, 12_345.0)),
			(Some(Duration::from_micros(1_234_500)), None),
		),
		// No scale written means a millisecond; a duration may be a four-byte float
		(
			with(ebml::element(id::INFO, &short_float)),
			(Some(Duration::from_millis(2500)), None),
		),
		(
			with(ebml::element(id::INFO, &[])),
			(None, Some(Reason::Absent)),
		),
		(with(ebml::info(0, 1000.0)), (None, Some(Reason::Invalid))),
		(
			with(ebml::info(1_000_000, f64::NAN)),
			(None, Some(Reason::Invalid)),
		),
		(
			with(ebml::info(1_000_000, -5.0)),
			(None, Some(Reason::Invalid)),
		),
		(
			with(ebml::info(1_000_000, f64::INFINITY)),
			(None, Some(Reason::Invalid)),
		),
		(
			with(ebml::element(
				id::INFO,
				&ebml::element(id::DURATION, &[0; 3]),
			)),
			(None, Some(Reason::Invalid)),
		),
	];

	for (index, (read, expected)) in rows.into_iter().enumerate() {
		assert_eq!(read, expected, "row {index}");
	}
}

#[test]
fn finds_tracks_through_the_seek_head_when_media_data_comes_first() {
	let cluster = ebml::cluster(1024 * 1024);
	let info = ebml::info(1_000_000, 60_000.0);
	let head_len = ebml::seek_head(&[(0, 0), (0, 0)]).len();
	let info_at = size(head_len + cluster.len());
	let tracks_at = info_at + size(info.len());
	let head = ebml::seek_head(&[(id::INFO, info_at), (id::TRACKS, tracks_at)]);
	let file = ebml::file(&[head, cluster, info, ebml::tracks(&film())].concat());

	let media = complete(&file);

	assert_eq!(media.tracks.len(), 3);
	assert_eq!(media.duration, Some(Duration::from_mins(1)));
	assert_eq!(media.unread, []);
	// The megabyte of media data in between was jumped over, not read
	assert!(media.usage.bytes_read < 16 * 1024, "{:?}", media.usage);
	assert!(media.usage.seeks <= 3, "{:?}", media.usage);
}

#[test]
fn follows_a_first_seek_head_to_a_second_one() {
	let cluster = ebml::cluster(64 * 1024);
	let info = ebml::info(1_000_000, 60_000.0);
	let tracks = ebml::tracks(&film());
	let first_len = ebml::seek_head(&[(0, 0), (0, 0)]).len();
	let second_len = ebml::seek_head(&[(0, 0)]).len();
	let info_at = size(first_len);
	let second_at = info_at + size(info.len() + cluster.len());
	let tracks_at = second_at + size(second_len);
	let first = ebml::seek_head(&[(id::INFO, info_at), (id::SEEK_HEAD, second_at)]);
	let second = ebml::seek_head(&[(id::TRACKS, tracks_at)]);
	let file = ebml::file(&[first, info, cluster, second, tracks].concat());

	let media = complete(&file);

	assert_eq!(media.tracks.len(), 3);
	assert_eq!(media.unread, []);
}

#[test]
fn passes_cues_tags_void_and_checksums_on_its_way_to_the_tracks() {
	let children = [
		ebml::element(id::CRC32, &[1, 2, 3, 4]),
		ebml::element(id::VOID, &[0; 300]),
		ebml::element(id::CUES, &vec![0x33; 200_000]),
		ebml::element(id::TAGS, &vec![0x44; 9000]),
		// An element no version of the format knows
		ebml::element(0x1A2B_3C4D, &[0x55; 70]),
		ebml::info(1_000_000, 60_000.0),
		ebml::element(id::VOID, &[]),
		ebml::tracks(&film()),
		ebml::cluster(64),
	];

	let media = complete(&ebml::file(&children.concat()));

	assert_eq!(media.tracks.len(), 3);
	assert_eq!(media.duration, Some(Duration::from_mins(1)));
	assert!(media.usage.bytes_read < 32 * 1024, "{:?}", media.usage);
}

#[test]
fn skips_what_it_does_not_know_inside_a_track() {
	let noise = [
		ebml::element(id::VOID, &[0; 12]),
		ebml::element(id::CRC32, &[9, 9, 9, 9]),
		ebml::element(id::CODEC_PRIVATE, &vec![0x77; 40_000]),
		// A master it has no name for, with a track's elements inside: not this track's
		ebml::element(0x6D80, &ebml::string(id::CODEC_ID, "A_OPUS")),
	];
	let tracks = [ebml::Track {
		extra: noise.concat(),
		..ebml::Track::video(1, "V_AV1", 1920, 800)
	}];

	let media = complete(&ebml::plain(&tracks));

	assert_eq!(track(&media, 1).codec, Codec::Av1);
	assert_eq!(
		(track(&media, 1).width, track(&media, 1).height),
		(Some(1920), Some(800))
	);
	assert!(media.usage.bytes_read < 16 * 1024, "{:?}", media.usage);
}

#[test]
fn reads_a_segment_of_unknown_size() {
	let children = [
		ebml::info(1_000_000, 60_000.0),
		ebml::tracks(&film()),
		ebml::unsized_master(id::CLUSTER, &[0xA5; 500]),
	];
	let file = [
		ebml::header("webm"),
		ebml::unsized_master(id::SEGMENT, &children.concat()),
	];

	let media = complete(&file.concat());

	assert_eq!(media.container, Container::WebM);
	assert_eq!(media.tracks.len(), 3);
	assert_eq!(media.duration, Some(Duration::from_mins(1)));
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
fn says_when_the_tracks_are_behind_media_data_with_no_index() {
	let children = [
		ebml::info(1_000_000, 60_000.0),
		ebml::unsized_master(id::CLUSTER, &[0xA5; 5000]),
		ebml::tracks(&film()),
	];
	let file = [
		ebml::header("matroska"),
		ebml::unsized_master(id::SEGMENT, &children.concat()),
	];

	let media = complete(&file.concat());

	// A Cluster of unknown size ends only where its content does, which the reader does not
	// go through
	assert_eq!(media.tracks, []);
	assert_eq!(media.duration, Some(Duration::from_mins(1)));
	assert_eq!(media.why_unread(Part::Tracks), Some(Reason::NotIndexed));
}

#[test]
fn finds_the_tracks_behind_media_data_of_known_size() {
	let children = [
		ebml::info(1_000_000, 60_000.0),
		ebml::cluster(5000),
		ebml::tracks(&film()),
	];

	let media = complete(&ebml::file(&children.concat()));

	assert_eq!(media.tracks.len(), 3);
	assert_eq!(media.unread, []);
}

#[test]
fn says_when_a_file_has_no_tracks_at_all() {
	let media = complete(&ebml::file(&ebml::element(id::TAGS, &[0; 40])));

	assert_eq!(media.why_unread(Part::Tracks), Some(Reason::Absent));
	assert_eq!(media.why_unread(Part::Duration), Some(Reason::Absent));
}

#[test]
fn says_when_the_index_points_at_something_else() {
	let info = ebml::info(1_000_000, 60_000.0);
	let head_len = ebml::seek_head(&[(0, 0)]).len();
	// The entry for Tracks holds the position of Info
	let head = ebml::seek_head(&[(id::TRACKS, size(head_len))]);
	let file = ebml::file(&[head, info, ebml::cluster(64)].concat());

	let media = complete(&file);

	assert_eq!(media.why_unread(Part::Tracks), Some(Reason::Invalid));
	assert_eq!(media.duration, Some(Duration::from_mins(1)));
}

#[test]
fn reports_a_segment_that_is_longer_than_the_file() {
	let whole = ebml::plain(&film());
	let cut = whole.get(..whole.len() - 40).unwrap_or_default();

	let media = complete(cut);

	// The headers are all there; it is the media data that is short
	assert_eq!(media.tracks.len(), 3);
	assert!(media.is_truncated());
	assert_eq!(
		media.truncation,
		[
			Truncation::SegmentPastEnd {
				expected_len: size(whole.len())
			},
			Truncation::ElementPastEnd {
				id: id::CLUSTER,
				expected_len: size(whole.len())
			}
		]
	);
	assert_eq!(media.expected_len, Some(size(whole.len())));
	assert_eq!(
		media.truncation.first().map(Truncation::implied_len),
		Some(size(whole.len()))
	);
}

#[test]
fn reports_an_index_entry_that_points_past_the_end() {
	let info = ebml::info(1_000_000, 60_000.0);
	let tracks = ebml::tracks(&film());
	let cluster = ebml::cluster(4000);
	let head_len = ebml::seek_head(&[(0, 0)]).len();
	let cues_at = size(head_len + info.len() + tracks.len() + cluster.len());
	let head = ebml::seek_head(&[(id::CUES, cues_at)]);
	// The Segment has no size to go by, and the Cues the index promises never made it to disk
	let children = [head, info, tracks, cluster].concat();
	let file = [
		ebml::header("matroska"),
		ebml::unsized_master(id::SEGMENT, &children),
	]
	.concat();

	let media = complete(&file);

	assert_eq!(media.tracks.len(), 3);
	assert_eq!(
		media.truncation,
		[Truncation::SeekPastEnd {
			id: id::CUES,
			target: size(file.len())
		}]
	);
	assert_eq!(
		media.truncation.first().map(Truncation::implied_len),
		Some(size(file.len()) + 1)
	);
}

#[test]
fn says_when_the_index_points_at_tracks_past_the_end() {
	let cluster = ebml::cluster(3000);
	let head_len = ebml::seek_head(&[(0, 0), (0, 0)]).len();
	let after = size(head_len + cluster.len());
	let head = ebml::seek_head(&[(id::INFO, after), (id::TRACKS, after + 50)]);
	let file = [
		ebml::header("matroska"),
		ebml::unsized_master(id::SEGMENT, &[head, cluster].concat()),
	];

	let media = complete(&file.concat());

	assert_eq!(media.why_unread(Part::Tracks), Some(Reason::PastEnd));
	assert_eq!(media.why_unread(Part::Duration), Some(Reason::PastEnd));
	assert_eq!(media.truncation.len(), 2);
}

#[test]
fn reads_a_long_name_up_to_the_text_budget() {
	let tracks = [
		ebml::Track {
			// Two bytes each, so the name fills the budget exactly
			name: Some("й".repeat(MAX_TEXT_BYTES / 2)),
			..ebml::Track::video(1, "V_VP9", 1280, 720)
		},
		ebml::Track::audio(2, "A_OPUS", 2, 48_000.0),
	];

	let media = complete(&ebml::plain(&tracks));

	assert_eq!(track(&media, 1).name, Some("й".repeat(MAX_TEXT_BYTES / 2)));
	assert_eq!(track(&media, 1).codec, Codec::Vp9);
	assert_eq!(track(&media, 2).codec, Codec::Opus);
}

#[test]
fn names_the_common_codecs() {
	let rows = [
		("V_MPEG4/ISO/AVC", Codec::H264),
		("V_MPEGH/ISO/HEVC", Codec::Hevc),
		("V_AV1", Codec::Av1),
		("V_VP8", Codec::Vp8),
		("V_VP9", Codec::Vp9),
		("V_MPEG1", Codec::Mpeg1Video),
		("V_MPEG2", Codec::Mpeg2Video),
		("V_MPEG4/ISO/ASP", Codec::Mpeg4Visual),
		("V_THEORA", Codec::Theora),
		("V_PRORES", Codec::ProRes),
		("V_MS/VFW/FOURCC", Codec::Unknown),
		("A_AAC", Codec::Aac),
		("A_AAC/MPEG2/LC", Codec::Aac),
		("A_AACX", Codec::Unknown),
		("A_AC3", Codec::Ac3),
		("A_EAC3", Codec::Eac3),
		("A_TRUEHD", Codec::TrueHd),
		("A_MLP", Codec::TrueHd),
		("A_DTS", Codec::Dts),
		("A_DTS/EXPRESS", Codec::Dts),
		("A_FLAC", Codec::Flac),
		("A_OPUS", Codec::Opus),
		("A_VORBIS", Codec::Vorbis),
		("A_MPEG/L3", Codec::Mp3),
		("A_MPEG/L2", Codec::Mp2),
		("A_PCM/INT/BIG", Codec::Pcm),
		("A_PCM/FLOAT/IEEE", Codec::Pcm),
		("A_ALAC", Codec::Alac),
		("S_TEXT/UTF8", Codec::SubRip),
		("S_TEXT/ASS", Codec::Ass),
		("S_TEXT/SSA", Codec::Ass),
		("S_HDMV/PGS", Codec::Pgs),
		("S_VOBSUB", Codec::VobSub),
		("S_DVBSUB", Codec::DvbSubtitle),
		("S_TEXT/WEBVTT", Codec::WebVtt),
		("", Codec::Unknown),
	];
	let tracks: Vec<ebml::Track> = (1..)
		.zip(rows)
		.map(|(number, (codec, _))| ebml::Track::subtitle(number, codec))
		.collect();

	let media = complete(&ebml::plain(&tracks));

	for (track, (id, codec)) in media.tracks.iter().zip(rows) {
		assert_eq!((track.codec_id.as_str(), track.codec), (id, codec));
	}
	assert_eq!(media.tracks.len(), rows.len());
}

#[test]
fn takes_any_nonzero_time_scale_and_only_a_positive_duration() {
	let with = |info: Vec<u8>| {
		let media = complete(&ebml::file(&[info, ebml::tracks(&film())].concat()));

		(media.duration, media.why_unread(Part::Duration))
	};

	// A tick of five seconds is longer than 32 bits of nanoseconds
	assert_eq!(
		with(ebml::info(5_000_000_000, 2.0)),
		(Some(Duration::from_secs(10)), None)
	);
	assert!(with(ebml::info(u64::MAX, 1.0)).0.is_some());
	// The format wants a duration above zero
	assert_eq!(
		with(ebml::info(1_000_000, 0.0)),
		(None, Some(Reason::Invalid))
	);
	assert_eq!(
		with(ebml::info(1_000_000, -0.0)),
		(None, Some(Reason::Invalid))
	);
}

#[test]
fn reads_an_empty_element_as_its_default() {
	let empty = |id| ebml::element(id, &[]);
	let sound = [empty(id::SAMPLING_FREQUENCY), empty(id::CHANNELS)];
	let fields = [
		ebml::unsigned(id::TRACK_NUMBER, 1),
		ebml::unsigned(id::TRACK_TYPE, 2),
		empty(id::FLAG_DEFAULT),
		empty(id::FLAG_FORCED),
		empty(id::LANGUAGE),
		ebml::string(id::CODEC_ID, "A_OPUS"),
		ebml::element(id::AUDIO, &sound.concat()),
	];
	let info = [
		empty(id::TIMESTAMP_SCALE),
		ebml::float(id::DURATION, 2500.0),
	];
	let entry = ebml::element(id::TRACK_ENTRY, &fields.concat());
	let file = ebml::file(
		&[
			ebml::element(id::INFO, &info.concat()),
			ebml::element(id::TRACKS, &entry),
		]
		.concat(),
	);

	let media = complete(&file);

	let read = track(&media, 1);
	assert_eq!(media.duration, Some(Duration::from_millis(2500)));
	assert!(read.default && !read.forced);
	assert_eq!(
		read.language,
		Some(Language::new("eng", LanguageSource::Iso639))
	);
	assert_eq!((read.channels, read.sample_rate), (Some(1), Some(8000)));
}

#[test]
fn reports_a_cluster_cut_short_in_a_segment_of_unknown_size() {
	let front = [ebml::info(1_000_000, 60_000.0), ebml::tracks(&film())].concat();
	let layouts = [
		[front.clone(), ebml::cluster(5000)].concat(),
		[front, ebml::cluster(100), ebml::cluster(5000)].concat(),
	];

	for children in layouts {
		let whole = [
			ebml::header("webm"),
			ebml::unsized_master(id::SEGMENT, &children),
		]
		.concat();
		let cut = whole.get(..whole.len() - 1000).unwrap_or_default();

		let media = complete(cut);

		assert_eq!(media.tracks.len(), 3);
		assert_eq!(
			media.truncation,
			[Truncation::ElementPastEnd {
				id: id::CLUSTER,
				expected_len: size(whole.len())
			}]
		);
	}
}
