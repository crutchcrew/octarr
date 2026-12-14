//! Files built to break a reader. Each one has to end as a typed [`Reading`], inside the budget:
//! [`reading`] checks the budget from outside on every call.

use super::boxes::{self, atom, ftyp, mdat, moov, mvhd};
use super::ebml::{self, id};
use super::*;

/// The largest size eight bytes of EBML can hold: all ones would mean "unknown".
const LARGEST_EBML_SIZE: u64 = (1 << 56) - 2;

fn film() -> Vec<ebml::Track> {
	vec![
		ebml::Track::video(1, "V_MPEG4/ISO/AVC", 1920, 1080),
		ebml::Track::audio(2, "A_AAC", 2, 48_000.0),
		ebml::Track::subtitle(3, "S_TEXT/UTF8"),
	]
}

fn movie() -> Vec<boxes::Track> {
	vec![
		boxes::Track::video(1, *b"avc1", 1920, 1080),
		boxes::Track::audio(2, *b"mp4a", 2, 48_000),
		boxes::Track::text(3, *b"tx3g", 0),
	]
}

#[test]
fn matroska_sizes_as_large_as_the_format_can_write() {
	let entry = film().first().map_or_default(ebml::Track::fields);
	// Every master on the way down claims all the bytes there could ever be
	let entries = ebml::element(id::TRACK_ENTRY, &entry);
	let tracks = ebml::lying(id::TRACKS, LARGEST_EBML_SIZE - 1000, &entries);
	let segment = ebml::lying(id::SEGMENT, LARGEST_EBML_SIZE, &tracks);
	let nested = [ebml::header("matroska"), segment].concat();
	// The Tracks element alone claims them, inside an honest Segment
	let outgrown = ebml::file(&ebml::lying(id::TRACKS, LARGEST_EBML_SIZE, &[]));
	// A number claims them
	let number = ebml::lying(id::TRACK_NUMBER, LARGEST_EBML_SIZE, &[1]);
	let wide_number = ebml::plain(&[ebml::Track {
		extra: number,
		..ebml::Track::default()
	}]);

	let (nested_media, nested_stop) = partial(&nested);
	let (_, outgrown_stop) = partial(&outgrown);
	let (_, number_stop) = partial(&wide_number);

	// The track that is there is read; then the Tracks element has nowhere to end
	assert_eq!(nested_media.tracks.len(), 1);
	assert_eq!(nested_stop, Stop::UnexpectedEnd);
	assert_eq!(
		nested_media.truncation.len(),
		2,
		"{:?}",
		nested_media.truncation
	);
	assert_eq!(nested_media.why_unread(Part::Tracks), Some(Reason::Stopped));
	assert!(
		matches!(outgrown_stop, Stop::Malformed { .. }),
		"{outgrown_stop:?}"
	);
	assert!(
		matches!(number_stop, Stop::Malformed { .. }),
		"{number_stop:?}"
	);
}

#[test]
fn matroska_ids_and_sizes_no_reader_should_follow() {
	// An id of five bytes, and a size of nine
	let long_id = ebml::file(&[0x08, 0x11, 0x22, 0x33, 0x44, 0x81, 0x00]);
	let long_size = ebml::file(&[0xEC, 0x00, 0x80, 0, 0, 0, 0, 0, 0, 0, 0]);
	// A Void that will not say how long it is
	let unsized_void = ebml::file(&[0xEC, ebml::UNKNOWN_SIZE, 1, 2, 3]);

	for file in [long_id, long_size, unsized_void] {
		let (_, stop) = partial(&file);

		assert!(matches!(stop, Stop::Malformed { .. }), "{stop:?}");
	}
}

#[test]
fn mp4_sizes_of_u64_max() {
	let header = mvhd(0, 1000, 60_000);
	let top = [
		ftyp(*b"isom"),
		boxes::wide_lying(*b"mdat", u64::MAX, &[0; 64]),
	]
	.concat();
	let movie_box = [
		ftyp(*b"isom"),
		boxes::wide_lying(*b"moov", u64::MAX, &header),
	]
	.concat();
	let inside = moov(
		&header,
		&[],
		&boxes::wide_lying(*b"trak", u64::MAX, &[0; 64]),
	);
	let nested = [ftyp(*b"isom"), inside].concat();
	let narrow = [ftyp(*b"isom"), boxes::lying(*b"mdat", u32::MAX, &[0; 64])].concat();

	let (_, top_stop) = partial(&top);
	let (_, movie_stop) = partial(&movie_box);
	let (nested_media, nested_stop) = partial(&nested);
	let narrow_media = complete(&narrow);

	// An end past the largest offset there is is no end, and no sign of a cut either
	assert_eq!(top_stop, Stop::Malformed { offset: 24 });
	assert_eq!(movie_stop, Stop::Malformed { offset: 24 });
	// A box cannot be larger than the box it is in
	assert!(
		matches!(nested_stop, Stop::Malformed { .. }),
		"{nested_stop:?}"
	);
	assert_eq!(
		nested_media.duration,
		Some(std::time::Duration::from_mins(1))
	);
	assert_eq!(
		narrow_media.truncation,
		[Truncation::BoxPastEnd {
			kind: *b"mdat",
			expected_len: 24 + u64::from(u32::MAX)
		}]
	);
}

#[test]
fn mp4_long_sizes_smaller_than_their_own_header() {
	for claimed in [0, 1, 8, 15] {
		let top = [
			ftyp(*b"isom"),
			boxes::wide_lying(*b"mdat", claimed, &[0; 64]),
		]
		.concat();
		let inside = moov(
			&mvhd(0, 1000, 60_000),
			&[],
			&boxes::wide_lying(*b"trak", claimed, &[0; 64]),
		);
		let nested = [ftyp(*b"isom"), inside].concat();

		let (_, top_stop) = partial(&top);
		let (nested_media, nested_stop) = partial(&nested);

		assert_eq!(top_stop, Stop::Malformed { offset: 24 }, "{claimed}");
		assert!(
			matches!(nested_stop, Stop::Malformed { .. }),
			"{claimed}: {nested_stop:?}"
		);
		assert_eq!(nested_media.why_unread(Part::Tracks), Some(Reason::Stopped));
	}
}

#[test]
fn mp4_short_sizes_smaller_than_their_own_header() {
	for claimed in 2..8 {
		let top = [ftyp(*b"isom"), boxes::lying(*b"mdat", claimed, &[0; 64])].concat();
		let track = boxes::lying(*b"tkhd", claimed, &[0; 64]);
		let nested = [ftyp(*b"isom"), moov(&[], &[], &atom(*b"trak", &track))].concat();

		let (_, top_stop) = partial(&top);
		let (_, nested_stop) = partial(&nested);

		assert_eq!(top_stop, Stop::Malformed { offset: 24 }, "{claimed}");
		assert!(
			matches!(nested_stop, Stop::Malformed { .. }),
			"{claimed}: {nested_stop:?}"
		);
	}
}

#[test]
fn mp4_boxes_of_size_zero_inside_containers() {
	let tracks = movie();
	let boxed: Vec<u8> = tracks.iter().flat_map(boxes::Track::trak).collect();
	// A box "to the end of its parent", in the middle of the movie: it takes the rest of the
	// movie, the tracks behind it included
	let cut_short = [
		mvhd(0, 1000, 60_000),
		boxes::lying(*b"trak", 0, &[0; 32]),
		boxed.clone(),
	];
	let ended = [
		ftyp(*b"isom"),
		atom(*b"moov", &cut_short.concat()),
		mdat(64),
	]
	.concat();
	// The same deeper down, where the track's own boxes should be
	let hollow = atom(*b"trak", &boxes::lying(*b"mdia", 0, &[0; 64]));
	let around = [mvhd(0, 1000, 60_000), hollow, boxed];
	let skipped = [ftyp(*b"isom"), atom(*b"moov", &around.concat()), mdat(64)].concat();
	// Nothing but zeros where boxes should be
	let zeros = [ftyp(*b"isom"), atom(*b"moov", &[0; 4096])].concat();

	let ended = complete(&ended);
	let skipped = complete(&skipped);
	let zeros = complete(&zeros);

	assert_eq!(ended.tracks.len(), 1);
	assert_eq!(
		ended.tracks.first().map(|track| track.kind),
		Some(TrackKind::Other)
	);
	assert_eq!(ended.duration, Some(std::time::Duration::from_mins(1)));
	assert_eq!(skipped.tracks.len(), 4);
	assert_eq!(
		skipped.tracks.first().map(|track| track.kind),
		Some(TrackKind::Other)
	);
	assert_eq!(zeros.tracks, []);
	assert!(zeros.usage.elements < 8, "{:?}", zeros.usage);
}

#[test]
fn nesting_deeper_than_the_limit() {
	let deep = usize::from(MAX_DEPTH) * 50;
	let entry = film().first().map_or_default(ebml::Track::fields);
	// Tracks in a track in Tracks in a track, four hundred deep
	let matroska_nest = (0..deep).fold(entry, |inside, level| {
		let wrapper = if level % 2 == 0 {
			id::TRACKS
		} else {
			id::TRACK_ENTRY
		};

		ebml::element(wrapper, &inside)
	});
	let matroska = ebml::file(&ebml::element(
		id::TRACKS,
		&ebml::element(id::TRACK_ENTRY, &matroska_nest),
	));
	// A movie in a track in a movie in a track
	let mp4_nest = (0..deep).fold(mvhd(0, 1000, 60_000), |inside, level| {
		atom(if level % 2 == 0 { *b"moov" } else { *b"trak" }, &inside)
	});
	let mp4 = [ftyp(*b"isom"), atom(*b"moov", &atom(*b"trak", &mp4_nest))].concat();
	// The path the reader does follow, with itself at the end of it, again and again
	let path = [*b"trak", *b"mdia", *b"minf", *b"stbl"];
	let spiral = (0..deep).fold(Vec::new(), |inside, level| {
		atom(
			path.get(3 - level % 4).copied().unwrap_or(*b"free"),
			&inside,
		)
	});
	let mp4_spiral = [ftyp(*b"isom"), atom(*b"moov", &spiral)].concat();

	let matroska = complete(&matroska);
	let mp4 = complete(&mp4);
	let mp4_spiral = complete(&mp4_spiral);

	// The nest is one unknown child of the one real track, skipped whole
	assert_eq!(matroska.tracks.len(), 1);
	assert!(matroska.usage.elements < 16, "{:?}", matroska.usage);
	assert_eq!(mp4.tracks.len(), 1);
	assert!(mp4.usage.elements < 8, "{:?}", mp4.usage);
	// The path ends at `stbl`: a `trak` inside one is one more box to skip
	assert_eq!(mp4_spiral.tracks.len(), 1);
	assert!(mp4_spiral.usage.elements < 8, "{:?}", mp4_spiral.usage);
}

#[test]
fn a_million_tracks() {
	let million = 1_000_000;
	let entry = ebml::element(id::TRACK_ENTRY, &ebml::unsigned(id::TRACK_NUMBER, 7));
	let matroska = ebml::file(&ebml::element(id::TRACKS, &entry.repeat(million)));
	let trak = atom(*b"trak", &[]);
	let mp4 = [ftyp(*b"isom"), atom(*b"moov", &trak.repeat(million))].concat();
	// One track that says it has a million sample entries
	let greedy = boxes::Track {
		entries: 1_000_000,
		..boxes::Track::video(1, *b"avc1", 640, 480)
	};
	let declared = boxes::file(&[greedy]);

	let (matroska_media, matroska_stop) = partial(&matroska);
	let (mp4_media, mp4_stop) = partial(&mp4);
	let declared = complete(&declared);

	assert_eq!(matroska_stop, Stop::Budget(Limit::Tracks));
	assert_eq!(matroska_media.tracks.len(), MAX_TRACKS);
	assert_eq!(
		matroska_media.why_unread(Part::Tracks),
		Some(Reason::Stopped)
	);
	assert!(
		matroska_media.usage.bytes_read < 16 * 1024,
		"{:?}",
		matroska_media.usage
	);
	assert_eq!(mp4_stop, Stop::Budget(Limit::Tracks));
	assert_eq!(mp4_media.tracks.len(), MAX_TRACKS);
	assert!(
		mp4_media.usage.bytes_read < 16 * 1024,
		"{:?}",
		mp4_media.usage
	);
	// The count is not followed: the first entry is read and that is all
	assert_eq!(declared.tracks.len(), 1);
	assert_eq!(track(&declared, 1).width, Some(640));
}

#[test]
fn a_string_that_claims_gigabytes() {
	let gigabytes = 3 * 1024 * 1024 * 1024;
	// The name claims them, and so does everything around it, or the claim would not fit
	let name = ebml::lying(id::NAME, gigabytes, b"short");
	let entry = ebml::lying(id::TRACK_ENTRY, gigabytes + 100, &name);
	let tracks = ebml::lying(id::TRACKS, gigabytes + 200, &entry);
	let claimed = [
		ebml::header("matroska"),
		ebml::lying(id::SEGMENT, gigabytes + 300, &tracks),
	];
	// A megabyte of name that is really there
	let real = ebml::plain(&[ebml::Track {
		name: Some("n".repeat(1024 * 1024)),
		..ebml::Track::video(1, "V_AV1", 1920, 1080)
	}]);
	let boxed = boxes::file(&[boxes::Track {
		name: Some("n".repeat(1024 * 1024)),
		extended_language: Some("en"),
		..boxes::Track::video(1, *b"av01", 1920, 1080)
	}]);

	let (claimed_media, claimed_stop) = partial(&claimed.concat());

	// Nothing was read for the claim: the file is checked to hold a string before it is read
	assert_eq!(claimed_stop, Stop::UnexpectedEnd);
	assert!(
		claimed_media.usage.bytes_read < 200,
		"{:?}",
		claimed_media.usage
	);
	assert_eq!(claimed_media.tracks, []);
	// The real one is refused once it passes the budget, without the rest of it read
	for file in [real, boxed] {
		let (media, stop) = partial(&file);

		assert_eq!(stop, Stop::Budget(Limit::Text));
		assert!(media.usage.bytes_read < 16 * 1024, "{:?}", media.usage);
	}
}

#[test]
fn seek_heads_that_point_in_circles() {
	let head_len = size(ebml::seek_head(&[(0, 0), (0, 0)]).len());
	let cluster = ebml::cluster(8000);
	let second_at = head_len + size(cluster.len());
	// The first points at itself and at the second; the second points back at both
	let first = ebml::seek_head(&[(id::SEEK_HEAD, 0), (id::SEEK_HEAD, second_at)]);
	let second = ebml::seek_head(&[(id::SEEK_HEAD, 0), (id::SEEK_HEAD, second_at)]);
	let pair = ebml::file(&[first, cluster.clone(), second].concat());
	// The entries for Info and Tracks point at the `SeekHead` they are in
	let own = ebml::seek_head(&[(id::INFO, 0), (id::TRACKS, 0)]);
	let selfish = ebml::file(&[own, cluster.clone()].concat());
	// Four thousand entries, every one another `SeekHead` to visit, none of them there
	let many: Vec<(u32, u64)> = (0..4000).map(|n| (id::SEEK_HEAD, 100 + n)).collect();
	let crowd = ebml::file(&[ebml::seek_head(&many), cluster.clone()].concat());
	// A chain of real ones, each pointing at the next, longer than any file needs
	let link_len = size(ebml::seek_head(&[(0, 0)]).len());
	let links: Vec<u8> = (1..=50)
		.flat_map(|n| {
			ebml::seek_head(&[(id::SEEK_HEAD, head_len + size(cluster.len()) + n * link_len)])
		})
		.collect();
	let chain_head = ebml::seek_head(&[(id::SEEK_HEAD, second_at), (id::VOID, 0)]);
	let chain = ebml::file(&[chain_head, cluster, links].concat());

	for file in [pair, selfish] {
		let media = complete(&file);

		assert_eq!(media.tracks, []);
		assert!(media.usage.seeks <= 8, "{:?}", media.usage);
		assert!(media.why_unread(Part::Tracks).is_some());
	}

	// More of them than any file needs is a limit, said as one
	for file in [crowd, chain] {
		let (media, stop) = partial(&file);

		assert_eq!(stop, Stop::Budget(Limit::SeekHeads));
		assert_eq!(media.tracks, []);
		assert!(media.usage.seeks <= 8, "{:?}", media.usage);
	}
}

#[test]
fn a_seek_head_that_sends_the_reader_back_to_what_it_has_read() {
	let info = ebml::info(1_000_000, 60_000.0);
	let tracks = ebml::tracks(&film());
	let head_len = size(ebml::seek_head(&[(0, 0), (0, 0), (0, 0)]).len());
	// Info and Tracks are in front and are read on the way; the index points at them again,
	// and at the Segment's own first byte
	let head = ebml::seek_head(&[
		(id::INFO, head_len),
		(id::TRACKS, head_len + size(info.len())),
		(id::SEEK_HEAD, 0),
	]);
	let file = ebml::file(&[head, info, tracks, ebml::cluster(64)].concat());

	let media = complete(&file);

	assert_eq!(media.tracks.len(), 3);
	assert_eq!(media.unread, []);
	assert_eq!(media.usage.seeks, 1, "{:?}", media.usage);
}

#[test]
fn more_elements_than_the_budget_allows() {
	let voids = ebml::element(id::VOID, &[]).repeat(100_000);
	let matroska = ebml::file(&[voids, ebml::tracks(&film())].concat());
	let frees = atom(*b"free", &[]).repeat(100_000);
	let mp4 = [
		ftyp(*b"isom"),
		frees,
		moov(&mvhd(0, 1000, 60_000), &movie(), &[]),
	]
	.concat();

	for file in [matroska, mp4] {
		let (media, stop) = partial(&file);

		assert_eq!(stop, Stop::Budget(Limit::Elements));
		assert_eq!(media.usage.elements, MAX_ELEMENTS);
		assert_eq!(media.why_unread(Part::Tracks), Some(Reason::Stopped));
		assert_eq!(media.why_unread(Part::Duration), Some(Reason::Stopped));
	}
}

#[test]
fn more_seeks_than_the_budget_allows() {
	// Every box is two buffers long, so every header costs a seek
	let far_apart = atom(*b"free", &vec![0; 2 * MAX_BUFFER_BYTES]).repeat(2000);
	let mp4 = [
		ftyp(*b"isom"),
		far_apart,
		moov(&mvhd(0, 1000, 60_000), &movie(), &[]),
	]
	.concat();
	let voids = ebml::element(id::VOID, &vec![0; 2 * MAX_BUFFER_BYTES]).repeat(2000);
	let matroska = ebml::file(&[voids, ebml::tracks(&film())].concat());

	for file in [mp4, matroska] {
		let (media, stop) = partial(&file);

		assert_eq!(stop, Stop::Budget(Limit::Seeks));
		assert_eq!(media.usage.seeks, MAX_SEEKS);
		assert!(
			media.usage.bytes_read <= MAX_BYTES_READ / 2,
			"{:?}",
			media.usage
		);
		assert_eq!(media.tracks, []);
	}
}

#[test]
fn more_bytes_than_the_budget_allows() {
	// Small enough to be read in order with no seek, large enough that the bytes run out
	// before the elements do
	let voids = ebml::element(id::VOID, &[0; 400]).repeat(15_000);
	let matroska = ebml::file(&[voids, ebml::tracks(&film())].concat());
	let frees = atom(*b"free", &[0; 400]).repeat(15_000);
	let mp4 = [
		ftyp(*b"isom"),
		frees,
		moov(&mvhd(0, 1000, 60_000), &movie(), &[]),
	]
	.concat();

	for file in [matroska, mp4] {
		let (media, stop) = partial(&file);

		assert_eq!(stop, Stop::Budget(Limit::BytesRead));
		assert_eq!(media.usage.bytes_read, MAX_BYTES_READ);
		assert!(media.usage.seeks <= 2, "{:?}", media.usage);
		assert_eq!(media.tracks, []);
	}
}

#[test]
fn a_file_at_the_track_limit_stays_inside_the_budget() {
	let many: Vec<ebml::Track> = (1..=128)
		.map(|number| ebml::Track {
			name: Some(format!("Track {number}")),
			language: Some("eng"),
			extra: ebml::element(id::CODEC_PRIVATE, &vec![0; 30_000]),
			..ebml::Track::audio(number, "A_FLAC", 2, 48_000.0)
		})
		.collect();
	let boxed: Vec<boxes::Track> = (1..=128)
		.map(|id| boxes::Track {
			name: Some(format!("Track {id}")),
			table: 300_000,
			..boxes::Track::audio(id, *b"fLaC", 2, 48_000)
		})
		.collect();

	let matroska = complete(&ebml::plain(&many));
	let mp4 = complete(&boxes::file(&boxed));

	assert_eq!(matroska.tracks.len(), MAX_TRACKS);
	assert_eq!(mp4.tracks.len(), MAX_TRACKS);
	// Headroom, not a near miss
	for usage in [matroska.usage, mp4.usage] {
		assert!(usage.seeks <= MAX_SEEKS / 2 + 4, "{usage:?}");
		assert!(usage.bytes_read <= MAX_BYTES_READ / 2, "{usage:?}");
		assert!(usage.elements <= MAX_ELEMENTS / 2, "{usage:?}");
	}
}

/// Every way a file can end early: cut at each byte, read once knowing the new length and once
/// believing the old one.
fn cut_everywhere(whole: &[u8]) -> Vec<(Reading, Reading)> {
	(0..whole.len())
		.map(|cut| {
			let file = whole.get(..cut).unwrap_or_default();

			(reading(file), reading_as(file, size(whole.len())))
		})
		.collect()
}

/// What a cut at `cut` shows of the small Cluster that starts at `start` and ends the file at
/// `end`, when the reader knows the new length of the file or believes the old one. Its header is
/// one byte of size behind four of id.
fn cluster_cut(cut: usize, start: usize, end: u64, known: bool) -> Vec<Truncation> {
	let data = start + 4 + 1;
	// With no byte of it there, the header is at least two bytes; with its first, five
	let header = Truncation::HeaderPastEnd {
		offset: size(start),
		expected_len: size(if cut == start { start + 2 } else { data }),
	};

	match (known, cut) {
		// Its header was not reached: the file ends where the element before it does
		(true, cut) if cut == start => vec![],
		(_, cut) if cut < data => vec![header],
		(true, _) => vec![Truncation::ElementPastEnd {
			id: id::CLUSTER,
			expected_len: end,
		}],
		// Believing the file whole, the reader skips the Cluster without a read
		(false, _) => vec![],
	}
}

#[test]
fn matroska_cut_in_the_middle_of_every_element() {
	let head_len = ebml::seek_head(&[(0, 0), (0, 0)]).len();
	let info = ebml::info(1_000_000, 60_000.0);
	let void = ebml::element(id::VOID, &[0; 20]);
	let info_at = size(head_len + void.len());
	let head = ebml::seek_head(&[
		(id::INFO, info_at),
		(id::TRACKS, info_at + size(info.len())),
	]);
	let tracks = ebml::tracks(&[
		ebml::Track {
			name: Some("Feature".to_owned()),
			language: Some("und"),
			bcp47: Some("und"),
			default: Some(true),
			forced: Some(false),
			..ebml::Track::video(1, "V_MPEG4/ISO/AVC", 1920, 1080)
		},
		ebml::Track {
			output_rate: Some(48_000.0),
			..ebml::Track::audio(2, "A_AAC", 2, 24_000.0)
		},
	]);
	let children = [
		head.clone(),
		void.clone(),
		info.clone(),
		tracks.clone(),
		ebml::cluster(32),
	];
	let whole = ebml::file(&children.concat());
	// Where the Segment's children begin, and where each one in front of the tracks ends
	let front = whole.len() - children.concat().len();
	let between = [
		front,
		front + head.len(),
		front + head.len() + void.len(),
		front + head.len() + void.len() + info.len(),
	];
	let tracks_end = front + head.len() + void.len() + info.len() + tracks.len();
	// The content of the Void, which the reader skips without a look
	let skipped = front + head.len() + 2..front + head.len() + void.len();

	let readings = cut_everywhere(&whole);

	for (cut, (known, believed)) in readings.iter().enumerate() {
		// The reader is told the old length and finds the file shorter: it stops where the
		// bytes do, unless it was through the headers by then
		match believed {
			Reading::Unrecognised => assert!(cut < 8, "{cut}"),
			Reading::Partial { stop, .. } => {
				assert_eq!(*stop, Stop::UnexpectedEnd, "{cut}");
				assert!(cut < tracks_end, "{cut}");
			}
			// Past the headers, the walk only checks what follows: it finds the bytes missing
			// where they are in the header of the Cluster, and skips the Cluster by its size
			Reading::Complete(media) => {
				assert!(cut >= tracks_end, "{cut}");
				assert_eq!(media.tracks.len(), 2, "{cut}");
				let expected = cluster_cut(cut, tracks_end, size(whole.len()), false);
				assert_eq!(media.truncation, expected, "{cut}");
			}
		}

		// The reader knows the new length: a cut inside an element stops it, and any cut at
		// all shows against the Segment's size
		match known {
			Reading::Unrecognised => assert!(cut < 8, "{cut}"),
			Reading::Partial { media, stop } => {
				assert_eq!(*stop, Stop::UnexpectedEnd, "{cut}");
				assert!(cut < tracks_end && !between.contains(&cut), "{cut}");
				assert!(!skipped.contains(&cut), "{cut}");
				assert!(
					media
						.unread
						.iter()
						.any(|unread| unread.reason == Reason::Stopped),
					"{cut}"
				);
			}
			// Past the headers, the cut shows against the Segment's size, and against the
			// header or the size of the Cluster it falls in
			Reading::Complete(media) if cut >= tracks_end => {
				assert_eq!(media.tracks.len(), 2, "{cut}");
				let segment = Truncation::SegmentPastEnd {
					expected_len: size(whole.len()),
				};
				let cluster = cluster_cut(cut, tracks_end, size(whole.len()), true);
				assert_eq!(media.truncation, [vec![segment], cluster].concat(), "{cut}");
			}
			// A cut between two elements, or inside one that is only skipped, leaves nothing
			// half-read and no tracks
			Reading::Complete(media) => {
				assert!(between.contains(&cut) || skipped.contains(&cut), "{cut}");
				assert!(media.is_truncated(), "{cut}");
				assert_eq!(
					media.why_unread(Part::Tracks),
					Some(Reason::PastEnd),
					"{cut}"
				);
			}
		}
	}
}

#[test]
fn mp4_cut_in_the_middle_of_every_box() {
	let tracks = [
		boxes::Track {
			name: Some("Feature".to_owned()),
			extended_language: Some("en-GB"),
			version: 1,
			..boxes::Track::video(1, *b"avc1", 1920, 1080)
		},
		boxes::Track::audio_v2(2, *b"lpcm", 2, 48_000.0),
		boxes::Track::text(3, *b"tx3g", 0),
	];
	let movie = moov(&mvhd(1, 1000, 60_000), &tracks, &[]);
	let front = [ftyp(*b"isom"), movie.clone(), mdat(32)].concat();
	let back = [ftyp(*b"isom"), mdat(32), movie.clone()].concat();
	let movie_start = ftyp(*b"isom").len();

	for (whole, movie_start) in [(front, movie_start), (back, movie_start + mdat(32).len())] {
		let movie_end = movie_start + movie.len();

		let readings = cut_everywhere(&whole);

		for (cut, (known, believed)) in readings.iter().enumerate() {
			for reading in [known, believed] {
				match reading {
					Reading::Unrecognised => assert!(cut < 8, "{cut}"),
					Reading::Partial { media, stop } => {
						assert_eq!(*stop, Stop::UnexpectedEnd, "{cut}");
						// Inside the movie, or inside the header of the box behind it
						assert!(cut < movie_end + 8, "{cut}");
						// The last box of the last track is a table whose content is never
						// read, so a reader that believes it is there gets through the track
						assert!(media.tracks.len() < 3 || cut + 4 >= movie_end, "{cut}");
					}
					Reading::Complete(media) if cut + 4 >= movie_end => {
						assert_eq!(media.tracks.len(), 3, "{cut}");
					}
					// The movie header is not reached, or not begun: nothing is half-read
					Reading::Complete(media) => {
						assert!(cut <= movie_start + 8, "{cut}");
						assert_eq!(media.tracks, [], "{cut}");
					}
				}
			}

			// Told the true length, the reader sees every cut but one between two boxes, and
			// each sign it gives asks for more than the file has
			if let Reading::Complete(media) = known {
				let boundaries = [ftyp(*b"isom").len(), movie_start, movie_end, whole.len()];
				let between = boundaries.contains(&cut);

				assert!(media.is_truncated() != between, "{cut}: {media:?}");
				for finding in &media.truncation {
					assert!(finding.implied_len() > size(cut), "{cut}: {finding:?}");
				}
				if between {
					assert_eq!(media.expected_len, Some(size(cut)), "{cut}");
				}
			}
		}
	}
}

/// What a test reader was asked to seek to.
struct Recording {
	inner: Cursor<Vec<u8>>,
	seeks: Vec<u64>,
}

impl Read for Recording {
	fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
		self.inner.read(buffer)
	}
}

impl Seek for Recording {
	fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
		if let SeekFrom::Start(position) = to {
			self.seeks.push(position);
		}

		self.inner.seek(to)
	}
}

#[test]
fn a_seek_head_that_points_outside_its_segment() {
	let info = ebml::info(1_000_000, 60_000.0);
	let cluster = ebml::cluster(64);
	let head_len = ebml::seek_head(&[(0, 0)]).len();
	let segment_len = size(head_len + info.len() + cluster.len());
	// A valid Tracks element right behind the Segment, which is no part of it
	let appended = ebml::tracks(&film());

	for position in [segment_len, segment_len + 10_000, u64::MAX] {
		let head = ebml::seek_head(&[(id::TRACKS, position)]);
		let segment = ebml::file(&[head, info.clone(), cluster.clone()].concat());
		let file = [segment, appended.clone()].concat();

		let media = complete(&file);

		assert_eq!(media.tracks, [], "{position}");
		assert_eq!(
			media.why_unread(Part::Tracks),
			Some(Reason::Invalid),
			"{position}"
		);
		assert_eq!(media.truncation, [], "{position}");
	}
}

#[test]
fn an_element_the_index_points_at_must_end_inside_its_segment() {
	let info = ebml::info(1_000_000, 60_000.0);
	let tracks = ebml::tracks(&film());
	// The walk cannot get past a Cluster of unknown size, so only the index leads further
	let cluster = ebml::unsized_master(id::CLUSTER, &[0xA5; 64]);
	let head_len = ebml::seek_head(&[(0, 0)]).len();
	let tracks_at = size(head_len + info.len() + cluster.len());
	let head = ebml::seek_head(&[(id::TRACKS, tracks_at)]);
	let content = [head, info, cluster, tracks].concat();
	// The Segment ends ten bytes into the Tracks element
	let declared = tracks_at + 10;
	let file = [
		ebml::header("matroska"),
		ebml::lying(id::SEGMENT, declared, &content),
	]
	.concat();

	let media = complete(&file);

	assert_eq!(media.tracks, []);
	assert_eq!(media.why_unread(Part::Tracks), Some(Reason::Invalid));
}

#[test]
fn a_chain_of_more_seek_heads_than_the_cap() {
	let info = ebml::info(1_000_000, 60_000.0);
	let cluster = ebml::unsized_master(id::CLUSTER, &[0xA5; 64]);
	let link_len = size(ebml::seek_head(&[(0, 0)]).len());
	let chain_at = link_len + size(info.len() + cluster.len());
	let chain_len = MAX_SEEK_HEADS + 1;
	let tracks_at = chain_at + link_len * size(chain_len);
	// The first points at the chain; each link at the next; the last at the tracks
	let first = ebml::seek_head(&[(id::SEEK_HEAD, chain_at)]);
	let links: Vec<u8> = (1..=chain_len)
		.flat_map(|link| {
			let target = if link == chain_len {
				(id::TRACKS, tracks_at)
			} else {
				(id::SEEK_HEAD, chain_at + link_len * size(link))
			};

			ebml::seek_head(&[target])
		})
		.collect();
	let file = ebml::file(&[first, info, cluster, links, ebml::tracks(&film())].concat());

	let (media, stop) = partial(&file);

	assert_eq!(stop, Stop::Budget(Limit::SeekHeads));
	assert_eq!(media.why_unread(Part::Tracks), Some(Reason::Stopped));
}

#[test]
fn a_seek_head_target_is_tried_once_however_often_it_is_named() {
	let info = ebml::info(1_000_000, 60_000.0);
	let cluster = ebml::unsized_master(id::CLUSTER, &vec![0xA5; 40_000]);
	let head_len = size(ebml::seek_head(&[(0, 0), (0, 0)]).len());
	let cluster_at = head_len + size(info.len());
	// A position in the middle of the media data, where no `SeekHead` is, named twice
	let nowhere = cluster_at + 5 + 10_000;
	let second_at = cluster_at + size(cluster.len());
	let first = ebml::seek_head(&[(id::SEEK_HEAD, second_at), (id::SEEK_HEAD, nowhere)]);
	let second = ebml::seek_head(&[(id::SEEK_HEAD, nowhere)]);
	let children = [first, info, cluster, second].concat();
	let file = ebml::file(&children);
	let origin = size(file.len() - children.len());
	let len = size(file.len());
	let mut reader = Recording {
		inner: Cursor::new(file),
		seeks: Vec::new(),
	};

	let reading = read(&mut reader, len);

	assert!(matches!(reading, Ok(Reading::Complete(_))), "{reading:?}");
	assert_eq!(
		reader
			.seeks
			.iter()
			.filter(|position| **position == origin + nowhere)
			.count(),
		1,
		"{:?}",
		reader.seeks
	);
}

#[test]
fn a_string_longer_than_the_text_budget() {
	let codec = ebml::Track {
		codec: "",
		extra: ebml::string(id::CODEC_ID, &"S".repeat(MAX_TEXT_BYTES + 1)),
		..ebml::Track::subtitle(1, "")
	};
	let name = ebml::Track {
		name: Some("n".repeat(MAX_TEXT_BYTES + 1)),
		..ebml::Track::video(1, "V_AV1", 640, 480)
	};
	// A hundred bytes that are not UTF-8 decode to three hundred
	let undecodable = ebml::Track {
		extra: ebml::element(id::NAME, &[0xFF; 100]),
		..ebml::Track::video(1, "V_AV1", 640, 480)
	};
	let boxed = boxes::Track {
		name: Some("n".repeat(MAX_TEXT_BYTES + 1)),
		..boxes::Track::video(1, *b"avc1", 640, 480)
	};
	let files = [
		ebml::plain(&[codec]),
		ebml::plain(&[name]),
		ebml::plain(&[undecodable]),
		boxes::file(&[boxed]),
	];

	for (index, file) in files.iter().enumerate() {
		let (media, stop) = partial(file);

		assert_eq!(stop, Stop::Budget(Limit::Text), "file {index}");
		assert_eq!(
			media.why_unread(Part::Tracks),
			Some(Reason::Stopped),
			"file {index}"
		);
	}
}

#[test]
fn a_string_at_the_text_budget_or_padded_past_it() {
	let exact = ebml::Track {
		name: Some("n".repeat(MAX_TEXT_BYTES)),
		..ebml::Track::video(1, "V_AV1", 640, 480)
	};
	let padded = ebml::Track {
		codec: "",
		extra: ebml::element(id::CODEC_ID, &[b"V_AV1".as_slice(), &[0; 400]].concat()),
		..ebml::Track::video(2, "", 640, 480)
	};

	let media = complete(&ebml::plain(&[exact, padded]));

	assert_eq!(track(&media, 1).name, Some("n".repeat(MAX_TEXT_BYTES)));
	assert_eq!(track(&media, 2).codec, Codec::Av1);
}

#[test]
fn matroska_ids_the_format_reserves_or_spells_too_long() {
	let rows: [(&[u8], bool); 6] = [
		// Reserved: all ones
		(&[0xFF, 0x81, 0x00], false),
		(&[0x7F, 0xFF, 0x81, 0x00], false),
		// The same id as a one-byte 0xBF, written longer
		(&[0x40, 0x3F, 0x81, 0x00], false),
		(&[0x20, 0x00, 0x3F, 0x81, 0x00], false),
		// Matroska's own 0x80, and an id that needs its two bytes
		(&[0x80, 0x81, 0x00], true),
		(&[0x40, 0x7F, 0x81, 0x00], true),
	];

	for (element, valid) in rows {
		let children = [
			element.to_vec(),
			ebml::info(1_000_000, 60_000.0),
			ebml::tracks(&film()),
		];

		let reading = reading(&ebml::file(&children.concat()));

		match reading {
			Reading::Complete(media) => assert!(valid && media.tracks.len() == 3, "{element:?}"),
			Reading::Partial { stop, .. } => {
				assert!(
					!valid && matches!(stop, Stop::Malformed { .. }),
					"{element:?}: {stop:?}"
				);
			}
			Reading::Unrecognised => panic!("{element:?}"),
		}
	}
}

#[test]
fn matroska_unknown_sizes_only_on_segment_and_cluster() {
	let info = ebml::unsized_master(id::INFO, &ebml::float(id::DURATION, 1000.0));
	let entry = ebml::Track::video(1, "V_AV1", 640, 480).fields();
	let tracks = ebml::unsized_master(id::TRACKS, &ebml::element(id::TRACK_ENTRY, &entry));
	let track_entry = ebml::element(id::TRACKS, &ebml::unsized_master(id::TRACK_ENTRY, &entry));
	let layouts = [
		[info, ebml::tracks(&film())].concat(),
		[ebml::info(1_000_000, 60_000.0), tracks, ebml::cluster(64)].concat(),
		[
			ebml::info(1_000_000, 60_000.0),
			track_entry,
			ebml::cluster(64),
		]
		.concat(),
	];

	for (index, children) in layouts.iter().enumerate() {
		let (_, stop) = partial(&ebml::file(children));

		assert!(
			matches!(stop, Stop::Malformed { .. }),
			"layout {index}: {stop:?}"
		);
	}
}

#[test]
fn a_seek_head_target_on_the_last_byte_of_its_segment() {
	let tracks = ebml::tracks(&film());
	// Long enough that every position below takes two bytes, as the placeholder does
	let head_len = ebml::seek_head(&[(id::INFO, 0x1000)]).len();
	// The last byte of the Cluster, of the Segment and of the file starts a four-byte id
	let cluster = ebml::element(id::CLUSTER, &[[0xA5; 400].as_slice(), &[0x15]].concat());
	let last = size(head_len + tracks.len() + cluster.len()) - 1;
	let head = ebml::seek_head(&[(id::INFO, last)]);
	assert_eq!(head.len(), head_len);
	let file = ebml::file(&[head, tracks, cluster].concat());

	let media = complete(&file);

	assert_eq!(media.tracks.len(), 3);
	assert_eq!(media.why_unread(Part::Duration), Some(Reason::Invalid));
	assert_eq!(media.truncation, []);
}

#[test]
fn a_seek_head_behind_the_headers_is_only_skipped() {
	// Ten more `SeekHead` elements to visit than the cap allows, named where nothing reads them
	let many: Vec<(u32, u64)> = (1..=10).map(|n| (id::SEEK_HEAD, n)).collect();
	let children = [
		ebml::info(1_000_000, 60_000.0),
		ebml::tracks(&film()),
		ebml::cluster(64),
		ebml::seek_head(&many),
	];

	let media = complete(&ebml::file(&children.concat()));

	assert_eq!(media.tracks.len(), 3);
	assert_eq!(media.unread, []);
}

#[test]
fn says_when_the_walk_stops_at_its_share_of_the_budget() {
	let clusters = ebml::element(id::CLUSTER, &[]).repeat(10_000);
	let children = [
		ebml::info(1_000_000, 60_000.0),
		ebml::tracks(&film()),
		clusters,
	];

	let media = complete(&ebml::file(&children.concat()));

	assert_eq!(media.tracks.len(), 3);
	assert_eq!(
		media.unread,
		[Unread {
			part: Part::ExpectedLen,
			reason: Reason::Budget
		}]
	);
	assert!(
		media.usage.elements <= MAX_ELEMENTS / 2 + 1,
		"{:?}",
		media.usage
	);
}

#[test]
fn checks_the_end_of_the_segment_before_the_budget() {
	// No Tracks anywhere: the walk goes on looking for them, behind the Cluster
	let front = [ebml::info(1_000_000, 60_000.0), ebml::cluster(8)].concat();
	let probe = complete(&ebml::file(&front));
	let room = MAX_ELEMENTS / 2 - probe.usage.elements;
	let voids = ebml::element(id::VOID, &[]).repeat(usize::try_from(room).unwrap_or_default());
	let void = ebml::element(id::VOID, &[]);

	let exact = complete(&ebml::file(&[front.clone(), voids.clone()].concat()));
	let over = complete(&ebml::file(&[front, voids, void].concat()));

	// The last element takes the walk to its share of the budget and to the Segment's end
	assert_eq!(exact.usage.elements, MAX_ELEMENTS / 2);
	assert_eq!(exact.why_unread(Part::Tracks), Some(Reason::Absent));
	assert_eq!(exact.why_unread(Part::ExpectedLen), None);
	assert_eq!(over.why_unread(Part::Tracks), Some(Reason::Budget));
	assert_eq!(over.why_unread(Part::ExpectedLen), Some(Reason::Budget));
}

#[test]
fn a_cut_inside_a_header_implies_a_longer_file() {
	let whole = ebml::plain(&film());
	let cluster_at = whole.len() - ebml::cluster(64).len();

	// One to four bytes of the Cluster's four-byte id
	for cut_len in cluster_at + 1..=cluster_at + 4 {
		let cut = whole.get(..cut_len).unwrap_or_default();

		let media = complete(cut);

		assert!(
			media.truncation.contains(&Truncation::HeaderPastEnd {
				offset: size(cluster_at),
				expected_len: size(cluster_at + 5),
			}),
			"{cut_len}: {:?}",
			media.truncation
		);
		for finding in &media.truncation {
			assert!(
				finding.implied_len() > size(cut_len),
				"{cut_len}: {finding:?}"
			);
		}
	}
}

/// Where the content of the Segment begins in a file [`indexed_to`] builds: behind the EBML
/// header, the Segment's id and its eight-byte size.
fn segment_front() -> usize {
	ebml::header("matroska").len() + 4 + 8
}

/// A Matroska file whose Segment claims `declared` bytes and holds `content`, which is a
/// `SeekHead` with one entry for Info at `position`, the tracks of a film, and `cluster`.
fn indexed_to(position: u64, cluster: &[u8], declared: impl Fn(usize) -> u64) -> Vec<u8> {
	let head = ebml::seek_head(&[(id::INFO, position)]);
	let content = [head, ebml::tracks(&film()), cluster.to_vec()].concat();

	[
		ebml::header("matroska"),
		ebml::lying(id::SEGMENT, declared(content.len()), &content),
	]
	.concat()
}

#[test]
fn a_seek_head_target_with_no_room_for_a_header_in_its_segment() {
	// Long enough that every position below takes two bytes, as the placeholder does
	let content_len = indexed_to(0x1000, &ebml::cluster(400), size).len() - segment_front();
	// The target is the end of the file, one byte short of the end of the Segment
	let file = indexed_to(size(content_len), &ebml::cluster(400), |len| size(len) + 1);
	let segment_end = size(file.len()) + 1;

	let media = complete(&file);

	assert_eq!(media.tracks.len(), 3);
	assert_eq!(media.why_unread(Part::Duration), Some(Reason::Invalid));
	assert_eq!(
		media.truncation,
		[Truncation::SegmentPastEnd {
			expected_len: segment_end
		}]
	);
}

#[test]
fn a_seek_head_target_whose_header_the_file_cuts() {
	// The last byte of the file starts a four-byte id, and the Segment has room for the rest
	let cluster = ebml::element(id::CLUSTER, &[[0xA5; 400].as_slice(), &[0x15]].concat());
	let content_len = indexed_to(0x1000, &cluster, size).len() - segment_front();
	let last = size(content_len) - 1;
	let file = indexed_to(last, &cluster, |len| size(len) + 100);
	let target = size(file.len()) - 1;

	let media = complete(&file);

	assert_eq!(media.tracks.len(), 3);
	assert_eq!(media.why_unread(Part::Duration), Some(Reason::PastEnd));
	assert_eq!(
		media.truncation,
		[
			Truncation::SegmentPastEnd {
				expected_len: size(file.len()) + 100
			},
			Truncation::HeaderPastEnd {
				offset: target,
				expected_len: target + 5
			}
		]
	);
}

#[test]
fn says_when_the_walk_stops_in_a_segment_of_unknown_size() {
	let children = [
		ebml::info(1_000_000, 60_000.0),
		ebml::tracks(&film()),
		ebml::element(id::CLUSTER, &[]).repeat(10_000),
	];
	let file = [
		ebml::header("webm"),
		ebml::unsized_master(id::SEGMENT, &children.concat()),
	];

	let media = complete(&file.concat());

	assert_eq!(media.tracks.len(), 3);
	assert_eq!(
		media.unread,
		[Unread {
			part: Part::ExpectedLen,
			reason: Reason::Budget
		}]
	);
}

#[test]
fn a_segment_of_unknown_size_inside_one_of_known_size() {
	let front = [ebml::info(1_000_000, 60_000.0), ebml::tracks(&film())].concat();
	let nested = ebml::unsized_master(id::SEGMENT, &ebml::cluster(64));
	let nested_at = size(ebml::header("matroska").len() + 4 + 8 + front.len());
	let inside = [
		ebml::header("matroska"),
		ebml::lying(
			id::SEGMENT,
			size(front.len() + nested.len()),
			&[front.clone(), nested].concat(),
		),
	]
	.concat();
	// Two Segments of unknown size in a row: the second ends the first
	let one = ebml::unsized_master(id::SEGMENT, &[front.clone(), ebml::cluster(64)].concat());
	let consecutive = [ebml::header("matroska"), one.clone(), one].concat();

	let (_, stop) = partial(&inside);
	let consecutive = complete(&consecutive);

	assert_eq!(stop, Stop::Malformed { offset: nested_at });
	assert_eq!(consecutive.tracks.len(), 3);
	assert_eq!(
		consecutive.unread,
		[Unread {
			part: Part::ExpectedLen,
			reason: Reason::UnknownSize
		}]
	);
}
