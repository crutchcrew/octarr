//! Makes a tiny torrent, for a real client to check against a file the test wrote.
//!
//! The bencoding and the SHA-1 are written out here: a torrent of one file takes a few lines of
//! each, and no crate is pulled in for a test.

use std::fmt::Write as _;

/// The size of a piece: the smallest one clients agree on.
const PIECE: usize = 16 * 1024;

/// A torrent of one file.
pub(super) struct TestTorrent {
	/// The `.torrent` file.
	pub(super) file: Vec<u8>,
	/// The info hash, as forty hex digits in lower case.
	pub(super) hash: String,
	/// The name of the one file.
	pub(super) name: String,
	/// What the file holds.
	pub(super) data: Vec<u8>,
}

/// SHA-1, as FIPS 180-4 writes it.
#[expect(
	clippy::many_single_char_names,
	reason = "the names are the ones the standard gives the working variables"
)]
pub(super) fn sha1(data: &[u8]) -> [u8; 20] {
	let mut state: [u32; 5] = [
		0x6745_2301,
		0xEFCD_AB89,
		0x98BA_DCFE,
		0x1032_5476,
		0xC3D2_E1F0,
	];
	let bits = u64::try_from(data.len())
		.unwrap_or(u64::MAX)
		.wrapping_mul(8);
	let mut message = data.to_vec();

	message.push(0x80);

	while message.len() % 64 != 56 {
		message.push(0);
	}

	message.extend_from_slice(&bits.to_be_bytes());

	for block in message.as_chunks::<64>().0 {
		let mut w = [0_u32; 80];

		for (word, bytes) in w.iter_mut().zip(block.as_chunks::<4>().0) {
			*word = u32::from_be_bytes(*bytes);
		}

		for i in 16..80 {
			w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
		}

		let [mut a, mut b, mut c, mut d, mut e] = state;

		for (i, word) in w.iter().enumerate() {
			let (f, k) = match i {
				0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
				20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
				40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
				_ => (b ^ c ^ d, 0xCA62_C1D6_u32),
			};
			let next = a
				.rotate_left(5)
				.wrapping_add(f)
				.wrapping_add(e)
				.wrapping_add(k)
				.wrapping_add(*word);

			e = d;
			d = c;
			c = b.rotate_left(30);
			b = a;
			a = next;
		}

		for (kept, worked) in state.iter_mut().zip([a, b, c, d, e]) {
			*kept = kept.wrapping_add(worked);
		}
	}

	let mut digest = [0_u8; 20];

	for (bytes, word) in digest.as_chunks_mut::<4>().0.iter_mut().zip(state) {
		*bytes = word.to_be_bytes();
	}

	digest
}

/// Bytes as hex digits in lower case.
pub(super) fn hex(bytes: &[u8]) -> String {
	bytes.iter().fold(String::new(), |mut text, byte| {
		// Writing to a `String` cannot fail
		let _ = write!(text, "{byte:02x}");
		text
	})
}

/// `length` bytes that differ from one `seed` to the next, so every torrent is one of its own.
pub(super) fn noise(seed: u64, length: usize) -> Vec<u8> {
	// Xorshift, which must not start at zero
	let mut state = seed | 1;

	(0..length)
		.map(|_| {
			state ^= state << 13;
			state ^= state >> 7;
			state ^= state << 17;
			state.to_le_bytes()[0]
		})
		.collect()
}

/// A bencoded string.
fn string(out: &mut Vec<u8>, bytes: &[u8]) {
	out.extend_from_slice(bytes.len().to_string().as_bytes());
	out.push(b':');
	out.extend_from_slice(bytes);
}

/// The torrent of one file called `name` that holds `data`. It is marked private and names no
/// tracker, so a client that adds it looks for no peers anywhere.
pub(super) fn torrent(name: &str, data: &[u8]) -> TestTorrent {
	let pieces: Vec<u8> = data.chunks(PIECE).flat_map(sha1).collect();
	// The keys of a dictionary are written in order
	let mut info = b"d".to_vec();
	string(&mut info, b"length");
	info.extend_from_slice(format!("i{}e", data.len()).as_bytes());
	string(&mut info, b"name");
	string(&mut info, name.as_bytes());
	string(&mut info, b"piece length");
	info.extend_from_slice(format!("i{PIECE}e").as_bytes());
	string(&mut info, b"pieces");
	string(&mut info, &pieces);
	string(&mut info, b"private");
	info.extend_from_slice(b"i1ee");

	let mut file = b"d".to_vec();
	string(&mut file, b"info");
	file.extend_from_slice(&info);
	file.push(b'e');

	TestTorrent {
		file,
		hash: hex(&sha1(&info)),
		name: name.to_owned(),
		data: data.to_vec(),
	}
}

#[test]
fn sha1_matches_the_vectors_of_the_standard() {
	let million = vec![b'a'; 1_000_000];

	assert_eq!(hex(&sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
	assert_eq!(
		hex(&sha1(b"abc")),
		"a9993e364706816aba3e25717850c26c9cd0d89d"
	);
	assert_eq!(
		hex(&sha1(
			b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
		)),
		"84983e441c3bd26ebaae4aa1f95129e5e54670f1"
	);
	assert_eq!(
		hex(&sha1(&million)),
		"34aa973cd4c4daa4f61eeb2bdbad27316534016f"
	);
}

#[test]
fn makes_the_torrent_of_one_file() {
	let data: Vec<u8> = (0..40_000_u32)
		.map(|i| u8::try_from(i % 251).unwrap_or(0))
		.collect();

	let made = torrent("example.bin", &data);

	// The hash is the one another implementation gives for the same file
	assert_eq!(made.hash, "18de68949fcac5eff08e1a9f7356eb9d5be04d97");
	assert!(
		made.file
			.starts_with(b"d4:infod6:lengthi40000e4:name11:example.bin")
	);
	assert!(made.file.ends_with(b"7:privatei1eee"));
	// Three pieces of twenty bytes each
	assert!(made.file.windows(10).any(|window| window == b"6:pieces60"));
	assert_eq!(made.data, data);
	assert_ne!(noise(1, 64), noise(2, 64));
	assert_eq!(noise(7, 64), noise(7, 64));
}
