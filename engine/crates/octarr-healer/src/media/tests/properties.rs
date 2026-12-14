//! Properties that hold for every input, checked on generated ones: no panic, no hang, and every
//! budget kept. [`reading`] measures the budget from outside on each call, through a counting
//! reader that also records the largest buffer it was handed.

use proptest::collection::vec;
use proptest::prelude::*;

use super::boxes;
use super::ebml;
use super::*;

/// One change to a file.
#[derive(Debug, Clone)]
enum Mutation {
	/// Sets one byte.
	Set { at: usize, byte: u8 },
	/// Writes a size-like number where a size could be: all ones, zero, one, or any.
	Size {
		at: usize,
		bytes: [u8; 8],
		width: usize,
	},
	/// Cuts the file at this point.
	Cut { at: usize },
	/// Takes out a run of bytes.
	Remove { at: usize, len: usize },
	/// Copies a run of the file to somewhere else in it, which repeats headers.
	Copy { from: usize, to: usize, len: usize },
}

fn mutation() -> impl Strategy<Value = Mutation> {
	let size_bytes = prop_oneof![
		Just([0xFF; 8]),
		Just([0; 8]),
		Just([0, 0, 0, 1, 0, 0, 0, 0]),
		Just([0, 0, 0, 0, 0, 0, 0, 1]),
		any::<[u8; 8]>(),
	];

	prop_oneof![
		4 => (any::<usize>(), any::<u8>()).prop_map(|(at, byte)| Mutation::Set { at, byte }),
		3 => (any::<usize>(), size_bytes, 1..=8_usize)
			.prop_map(|(at, bytes, width)| Mutation::Size { at, bytes, width }),
		1 => any::<usize>().prop_map(|at| Mutation::Cut { at }),
		1 => (any::<usize>(), 1..64_usize).prop_map(|(at, len)| Mutation::Remove { at, len }),
		1 => (any::<usize>(), any::<usize>(), 1..128_usize)
			.prop_map(|(from, to, len)| Mutation::Copy { from, to, len }),
	]
}

fn apply(file: &mut Vec<u8>, mutation: &Mutation) {
	if file.is_empty() {
		return;
	}

	let len = file.len();

	match *mutation {
		Mutation::Set { at, byte } => {
			if let Some(target) = file.get_mut(at % len) {
				*target = byte;
			}
		}
		Mutation::Size { at, bytes, width } => {
			let at = at % len;
			let source = bytes.get(8 - width..).unwrap_or_default();

			for (target, byte) in file.iter_mut().skip(at).zip(source) {
				*target = *byte;
			}
		}
		Mutation::Cut { at } => file.truncate(at % (len + 1)),
		Mutation::Remove { at, len: count } => {
			let at = at % len;
			let end = at.saturating_add(count).min(len);
			file.drain(at..end);
		}
		Mutation::Copy {
			from,
			to,
			len: count,
		} => {
			let from = from % len;
			let end = from.saturating_add(count).min(len);
			let run = file.get(from..end).unwrap_or_default().to_vec();
			let to = to % (len + 1);
			file.splice(to..to, run);
		}
	}
}

/// Valid Matroska files of a few shapes.
fn matroska() -> impl Strategy<Value = Vec<u8>> {
	let tracks = vec![
		ebml::Track {
			name: Some("Feature".to_owned()),
			language: Some("ger"),
			bcp47: Some("de"),
			default: Some(true),
			forced: Some(false),
			..ebml::Track::video(1, "V_MPEGH/ISO/HEVC", 1920, 1080)
		},
		ebml::Track::audio(2, "A_EAC3", 6, 48_000.0),
		ebml::Track::subtitle(3, "S_TEXT/UTF8"),
	];
	let head_len = ebml::seek_head(&[(0, 0), (0, 0)]).len();
	let cluster = ebml::cluster(200);
	let info = ebml::info(1_000_000, 60_000.0);
	let info_at = size(head_len + cluster.len());
	let head = ebml::seek_head(&[
		(ebml::id::INFO, info_at),
		(ebml::id::TRACKS, info_at + size(info.len())),
	]);
	let indexed = ebml::file(&[head, cluster, info.clone(), ebml::tracks(&tracks)].concat());
	let children = [
		info,
		ebml::tracks(&tracks),
		ebml::unsized_master(ebml::id::CLUSTER, &[0; 64]),
	];
	let open_ended = [
		ebml::header("webm"),
		ebml::unsized_master(ebml::id::SEGMENT, &children.concat()),
	]
	.concat();

	prop_oneof![Just(ebml::plain(&tracks)), Just(indexed), Just(open_ended)]
}

/// Valid MP4 files of a few shapes.
fn mp4() -> impl Strategy<Value = Vec<u8>> {
	let tracks = vec![
		boxes::Track {
			name: Some("Feature".to_owned()),
			extended_language: Some("en-GB"),
			..boxes::Track::video(1, *b"avc1", 1920, 1080)
		},
		boxes::Track {
			version: 1,
			..boxes::Track::audio(2, *b"mp4a", 2, 48_000)
		},
		boxes::Track::audio_v2(3, *b"lpcm", 8, 96_000.0),
		boxes::Track::text(4, *b"tx3g", 0xC000_0000),
	];
	let movie = boxes::moov(&boxes::mvhd(1, 1000, 60_000), &tracks, &[]);
	let back = [boxes::ftyp(*b"isom"), boxes::mdat(200), movie.clone()].concat();
	let fragmented = [
		boxes::ftyp(*b"iso5"),
		boxes::moov(
			&boxes::mvhd(0, 1000, 0),
			&tracks,
			&boxes::atom(*b"mvex", &[0; 16]),
		),
		boxes::atom(*b"moof", &[0; 32]),
		boxes::mdat(64),
	]
	.concat();

	prop_oneof![Just(boxes::file(&tracks)), Just(back), Just(fragmented)]
}

/// Reads `file` and checks every budget; [`reading`] does the checking.
fn read_within_budget(file: &[u8]) {
	let _ = reading(file);
	// A reader told the file is longer than it is must not go looking for the rest
	let _ = reading_as(
		file,
		size(file.len()).saturating_mul(2).saturating_add(4096),
	);
}

proptest! {
	#![proptest_config(ProptestConfig { cases: 512, ..ProptestConfig::default() })]

	#[test]
	fn any_bytes_read_inside_the_budget(file in vec(any::<u8>(), 0..2048)) {
		read_within_budget(&file);
	}

	#[test]
	fn any_bytes_behind_either_magic_read_inside_the_budget(
		matroska_first in any::<bool>(),
		rest in vec(any::<u8>(), 0..2048),
	) {
		let magic: &[u8] = if matroska_first { b"\x1A\x45\xDF\xA3" } else { b"\x00\x00\x00\x20ftyp" };

		read_within_budget(&[magic, &rest].concat());
	}

	#[test]
	fn mutated_matroska_reads_inside_the_budget(
		mut file in matroska(),
		mutations in vec(mutation(), 1..8),
	) {
		for mutation in &mutations {
			apply(&mut file, mutation);
		}

		read_within_budget(&file);
	}

	#[test]
	fn mutated_mp4_reads_inside_the_budget(
		mut file in mp4(),
		mutations in vec(mutation(), 1..8),
	) {
		for mutation in &mutations {
			apply(&mut file, mutation);
		}

		read_within_budget(&file);
	}

	#[test]
	fn reading_twice_gives_the_same_report(mut file in prop_oneof![matroska(), mp4()], mutation in mutation()) {
		apply(&mut file, &mutation);

		prop_assert_eq!(reading(&file), reading(&file));
	}

	#[test]
	fn a_cut_never_adds_tracks(file in prop_oneof![matroska(), mp4()], at in any::<usize>()) {
		let cut = file.get(..at % (file.len() + 1)).unwrap_or_default();
		let tracks = |reading: &Reading| reading.media().map_or(0, |media| media.tracks.len());

		prop_assert!(tracks(&reading(cut)) <= tracks(&reading(&file)));
	}
}
