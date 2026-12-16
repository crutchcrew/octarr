//! Torrent metainfo, read only as far as an addition needs: that the bytes are a bencoded
//! dictionary with an `info` dictionary a client would take, and the info-hash the clients name
//! the torrent by once it is added.
//!
//! A hybrid or v1 torrent is named by the SHA-1 of its `info` bytes, as forty hex digits; a torrent
//! with only v2 metadata by their SHA-256, as sixty-four. A client may list a v2 torrent by the
//! first forty digits of that, which [`names`] accepts.

use sha2::{Digest as _, Sha256};

/// How deep lists and dictionaries may nest: a real torrent nests a few levels, and a deeper file
/// is not one.
const MAX_DEPTH: usize = 64;

/// What a torrent file says about the torrent it adds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Metainfo {
	/// The info-hash, in lower-case hex.
	pub info_hash: String,
}

/// Why bytes are not a torrent file.
pub type Refusal = &'static str;

/// Reads `file` as torrent metainfo. The bencode must be canonical, as a client writes it: the
/// info-hash is taken over the `info` bytes as they are, and two spellings of one dictionary would
/// name two torrents.
///
/// # Errors
///
/// Why the bytes are not a torrent file a client would take.
pub fn read(file: &[u8]) -> Result<Metainfo, Refusal> {
	if file.first() != Some(&b'd') {
		return Err("not a bencoded dictionary");
	}

	let mut reader = Reader { bytes: file, at: 0 };
	let top = reader.value(0)?;

	if reader.at != file.len() {
		return Err("followed by bytes that are no part of it");
	}

	let info = top.get(file, b"info").ok_or("without an info dictionary")?;

	if !matches!(info.kind, Kind::Dict(_)) {
		return Err("with an info entry that is no dictionary");
	}

	let bytes = file.get(info.start..info.end).ok_or("cut short")?;
	let info_hash = if v1(file, info)? {
		hex(&sha1(bytes))
	} else {
		hex(&Sha256::digest(bytes))
	};

	Ok(Metainfo { info_hash })
}

/// Whether the client's id `id` names the torrent of `info_hash`.
#[must_use]
pub fn names(info_hash: &str, id: &str) -> bool {
	id.eq_ignore_ascii_case(info_hash)
		|| (info_hash.len() == 64
			&& id.len() == 40
			&& info_hash
				.get(..40)
				.is_some_and(|prefix| prefix.eq_ignore_ascii_case(id)))
}

/// Checks the `info` dictionary a client would add, and says whether it carries v1 pieces: a v1 or
/// hybrid torrent is named by those, a v2-only one by its file tree. A torrent with no data is
/// refused: there is nothing for a client to fetch, and a v1 one has no piece to hash.
fn v1(file: &[u8], info: &Node) -> Result<bool, Refusal> {
	if !info.get(file, b"name").is_some_and(Node::is_bytes) {
		return Err("with an info dictionary that names no torrent");
	}

	let piece_length = info
		.get(file, b"piece length")
		.and_then(Node::int)
		.and_then(|length| u64::try_from(length).ok())
		.filter(|length| *length > 0)
		.ok_or("with an info dictionary without a piece length")?;

	let v2 = match info.get(file, b"meta version") {
		None => false,
		Some(version) if version.int() == Some(2) => true,
		Some(_) => return Err("with a meta version no client knows"),
	};

	if v2 {
		let tree = info
			.get(file, b"file tree")
			.ok_or("with v2 metadata and no file tree")?;
		let mut walk = Walk::default();
		walk.directory(file, tree)?;

		if walk.files == 0 {
			return Err("with v2 metadata and no file in its file tree");
		}

		if walk.total == 0 {
			return Err("with no data to download");
		}
	}

	let Some(pieces) = info.get(file, b"pieces") else {
		return if v2 {
			Ok(false)
		} else {
			Err("with an info dictionary that holds no pieces")
		};
	};

	let Kind::Bytes(start, end) = pieces.kind else {
		return Err("with pieces that are no list of hashes");
	};
	let total = match (info.get(file, b"length"), info.get(file, b"files")) {
		(Some(length), None) => length
			.int()
			.and_then(|length| u64::try_from(length).ok())
			.ok_or("with a length that is no size")?,
		(None, Some(files)) => files_total(file, files)?,
		_ => return Err("with an info dictionary that lists no files"),
	};

	if total == 0 {
		return Err("with no data to download");
	}

	// One twenty-byte hash a piece, and as many pieces as the data fills
	let hashes = u64::try_from(end - start).map_err(|_| "with pieces past any size")?;

	if Some(hashes) != total.div_ceil(piece_length).checked_mul(20) {
		return Err("with pieces that do not cover its data");
	}

	Ok(true)
}

/// The size of the files a v1 torrent lists, each with a length and a path.
fn files_total(file: &[u8], files: &Node) -> Result<u64, Refusal> {
	let Kind::List(entries) = &files.kind else {
		return Err("with an info dictionary that lists no files");
	};

	if entries.is_empty() {
		return Err("with an info dictionary that lists no files");
	}

	entries.iter().try_fold(0_u64, |total, entry| {
		let length = entry
			.get(file, b"length")
			.and_then(Node::int)
			.and_then(|length| u64::try_from(length).ok())
			.ok_or("with a file that has no size")?;
		let named = entry.get(file, b"path").is_some_and(|path| {
			matches!(&path.kind, Kind::List(parts)
				if !parts.is_empty() && parts.iter().all(Node::is_bytes))
		});

		if !named {
			return Err("with a file that has no path");
		}

		total.checked_add(length).ok_or("with files past any size")
	})
}

/// What a walk of a v2 file tree found.
#[derive(Debug, Default)]
struct Walk {
	files: usize,
	total: u64,
}

impl Walk {
	/// A directory of a v2 file tree: a dictionary of named entries, each a file or another
	/// directory, and never empty.
	fn directory(&mut self, file: &[u8], node: &Node) -> Result<(), Refusal> {
		let Kind::Dict(entries) = &node.kind else {
			return Err("with a file tree entry that is no dictionary");
		};

		if entries.is_empty() {
			return Err("with an empty directory in its file tree");
		}

		for ((start, end), entry) in entries {
			if start == end {
				return Err("with a file tree entry that has no name");
			}

			// A file is a dictionary with one entry under the empty key; anything else under a
			// name is a directory
			match &entry.kind {
				Kind::Dict(inner) if inner.first().is_some_and(|((s, e), _)| s == e) => {
					if inner.len() != 1 {
						return Err("with a file tree entry that is a file and more");
					}
					self.file(file, entry.get(file, b"").ok_or("cut short")?)?;
				}
				_ => self.directory(file, entry)?,
			}
		}

		Ok(())
	}

	/// The description of one file: its length, and the root of its pieces when it has data.
	fn file(&mut self, file: &[u8], node: &Node) -> Result<(), Refusal> {
		if !matches!(node.kind, Kind::Dict(_)) {
			return Err("with a file in its file tree that is no dictionary");
		}

		let length = node
			.get(file, b"length")
			.and_then(Node::int)
			.and_then(|length| u64::try_from(length).ok())
			.ok_or("with a file in its file tree that has no size")?;

		if length > 0
			&& !node.get(file, b"pieces root").is_some_and(
				|root| matches!(root.kind, Kind::Bytes(start, end) if end - start == 32),
			) {
			return Err("with a file in its file tree that has no pieces root");
		}

		self.files += 1;
		self.total = self
			.total
			.checked_add(length)
			.ok_or("with files past any size")?;
		Ok(())
	}
}

/// One bencoded value, and where it starts and ends in the file.
#[derive(Debug)]
struct Node {
	start: usize,
	end: usize,
	kind: Kind,
}

#[derive(Debug)]
enum Kind {
	Int(i64),
	/// Where the string's content starts and ends.
	Bytes(usize, usize),
	List(Vec<Node>),
	/// Each key, as where its content starts and ends, with its value, in the file's order.
	Dict(Vec<((usize, usize), Node)>),
}

impl Node {
	/// The value of `key` when this is a dictionary that has it.
	fn get(&self, file: &[u8], key: &[u8]) -> Option<&Self> {
		let Kind::Dict(entries) = &self.kind else {
			return None;
		};

		entries
			.iter()
			.find(|((start, end), _)| file.get(*start..*end) == Some(key))
			.map(|(_, value)| value)
	}

	const fn int(&self) -> Option<i64> {
		match self.kind {
			Kind::Int(value) => Some(value),
			_ => None,
		}
	}

	const fn is_bytes(&self) -> bool {
		matches!(self.kind, Kind::Bytes(..))
	}
}

/// Reads canonical bencode, as a client writes it, and nothing looser.
struct Reader<'a> {
	bytes: &'a [u8],
	at: usize,
}

impl Reader<'_> {
	fn value(&mut self, depth: usize) -> Result<Node, Refusal> {
		if depth > MAX_DEPTH {
			return Err("nested too deep");
		}

		let start = self.at;
		let kind = match self.bytes.get(start) {
			Some(b'i') => Kind::Int(self.int()?),
			Some(b'l') => {
				self.at += 1;
				let mut items = Vec::new();

				while self.bytes.get(self.at) != Some(&b'e') {
					items.push(self.value(depth + 1)?);
				}

				self.at += 1;
				Kind::List(items)
			}
			Some(b'd') => {
				self.at += 1;
				let mut entries: Vec<((usize, usize), Node)> = Vec::new();

				while self.bytes.get(self.at) != Some(&b'e') {
					if !self.bytes.get(self.at).is_some_and(u8::is_ascii_digit) {
						return Err("with a dictionary key that is no string");
					}

					let key = self.string()?;

					// Keys in byte order, each once: otherwise a client reads another dictionary
					if let Some(((last_start, last_end), _)) = entries.last()
						&& self.bytes.get(*last_start..*last_end) >= self.bytes.get(key.0..key.1)
					{
						return Err("with dictionary keys out of order or twice");
					}

					let value = self.value(depth + 1)?;
					entries.push((key, value));
				}

				self.at += 1;
				Kind::Dict(entries)
			}
			Some(byte) if byte.is_ascii_digit() => {
				let (start, end) = self.string()?;
				Kind::Bytes(start, end)
			}
			_ => return Err("with a value bencode has no form for"),
		};

		Ok(Node {
			start,
			end: self.at,
			kind,
		})
	}

	/// The integer at the cursor, written as bencode allows only one way: no leading zero, no
	/// negative zero.
	fn int(&mut self) -> Result<i64, Refusal> {
		let start = self.at + 1;
		let end = self
			.bytes
			.get(start..)
			.and_then(|rest| rest.iter().position(|byte| *byte == b'e'))
			.map(|offset| start + offset)
			.ok_or("cut short")?;
		let text = self.bytes.get(start..end).ok_or("cut short")?;
		let (negative, digits) = match text.strip_prefix(b"-") {
			Some(digits) => (true, digits),
			None => (false, text),
		};

		if !canonical(digits) || (negative && digits == b"0") {
			return Err("with a malformed integer");
		}

		let magnitude = digits.iter().try_fold(0_i64, |value, digit| {
			value
				.checked_mul(10)
				.and_then(|value| value.checked_add(i64::from(digit - b'0')))
		});
		let value = magnitude
			.map(|value| if negative { -value } else { value })
			.ok_or("with an integer too large")?;

		self.at = end + 1;
		Ok(value)
	}

	/// Where the content of the string at the cursor starts and ends.
	fn string(&mut self) -> Result<(usize, usize), Refusal> {
		let at = self.at;
		let colon = self
			.bytes
			.get(at..)
			.and_then(|rest| rest.iter().position(|byte| *byte == b':'))
			.map(|offset| at + offset)
			.ok_or("cut short")?;
		let digits = self.bytes.get(at..colon).ok_or("cut short")?;

		if !canonical(digits) || digits.len() > 12 {
			return Err("with a malformed string length");
		}

		let length = digits.iter().fold(0_usize, |length, digit| {
			length * 10 + usize::from(digit - b'0')
		});
		let end = colon
			.checked_add(1)
			.and_then(|start| start.checked_add(length))
			.filter(|end| *end <= self.bytes.len())
			.ok_or("cut short")?;

		self.at = end;
		Ok((colon + 1, end))
	}
}

/// Whether `digits` spell a number the one way bencode allows: digits only, no leading zero.
fn canonical(digits: &[u8]) -> bool {
	!digits.is_empty()
		&& digits.iter().all(u8::is_ascii_digit)
		&& (digits.len() == 1 || digits.first() != Some(&b'0'))
}

fn hex(bytes: &[u8]) -> String {
	use std::fmt::Write as _;

	bytes.iter().fold(String::new(), |mut out, byte| {
		let _ = write!(out, "{byte:02x}");
		out
	})
}

/// SHA-1, which only the v1 info-hash needs: the workspace has no crate for it, and a torrent's
/// name is no secret it protects.
fn sha1(message: &[u8]) -> [u8; 20] {
	let mut state: [u32; 5] = [
		0x6745_2301,
		0xEFCD_AB89,
		0x98BA_DCFE,
		0x1032_5476,
		0xC3D2_E1F0,
	];
	let bits = u64::try_from(message.len())
		.unwrap_or(u64::MAX)
		.wrapping_mul(8);
	let mut padded = message.to_vec();
	padded.push(0x80);

	while padded.len() % 64 != 56 {
		padded.push(0);
	}

	padded.extend_from_slice(&bits.to_be_bytes());

	for block in padded.as_chunks::<64>().0 {
		let mut words = [0_u32; 80];

		for (word, bytes) in words.iter_mut().zip(block.as_chunks::<4>().0) {
			*word = u32::from_be_bytes(*bytes);
		}

		for index in 16..80 {
			words[index] =
				(words[index - 3] ^ words[index - 8] ^ words[index - 14] ^ words[index - 16])
					.rotate_left(1);
		}

		let [mut s0, mut s1, mut s2, mut s3, mut s4] = state;

		for (index, word) in words.iter().enumerate() {
			let (mix, constant) = match index {
				0..=19 => ((s1 & s2) | (!s1 & s3), 0x5A82_7999),
				20..=39 => (s1 ^ s2 ^ s3, 0x6ED9_EBA1),
				40..=59 => ((s1 & s2) | (s1 & s3) | (s2 & s3), 0x8F1B_BCDC),
				_ => (s1 ^ s2 ^ s3, 0xCA62_C1D6),
			};
			let next = s0
				.rotate_left(5)
				.wrapping_add(mix)
				.wrapping_add(s4)
				.wrapping_add(constant)
				.wrapping_add(*word);
			s4 = s3;
			s3 = s2;
			s2 = s1.rotate_left(30);
			s1 = s0;
			s0 = next;
		}

		for (value, add) in state.iter_mut().zip([s0, s1, s2, s3, s4]) {
			*value = value.wrapping_add(add);
		}
	}

	let mut digest = [0_u8; 20];

	for (bytes, value) in digest.as_chunks_mut::<4>().0.iter_mut().zip(state) {
		*bytes = value.to_be_bytes();
	}

	digest
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A v1 torrent of one file.
	pub(crate) const V1: &[u8] =
		b"d8:announce9:http://x/4:infod6:lengthi5e4:name7:example12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaaee";

	#[test]
	fn sha1_matches_the_published_vectors() {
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
	}

	#[test]
	fn the_info_hash_is_the_sha1_of_the_info_bytes() -> Result<(), Refusal> {
		let info =
			b"d6:lengthi5e4:name7:example12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaae";

		assert_eq!(read(V1)?.info_hash, hex(&sha1(info)));
		Ok(())
	}

	#[test]
	fn a_v2_only_torrent_is_named_by_its_sha256() -> Result<(), Refusal> {
		let info = b"d9:file treed7:exampled0:d6:lengthi5e11:pieces root32:rrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrreee12:meta versioni2e4:name7:example12:piece lengthi16384ee";
		let mut file = b"d4:info".to_vec();
		file.extend_from_slice(info);
		file.push(b'e');

		let read = read(&file)?;

		assert_eq!(read.info_hash, hex(&Sha256::digest(info)));
		assert!(names(&read.info_hash, &read.info_hash[..40]));
		Ok(())
	}

	#[test]
	fn bytes_that_are_no_torrent_are_refused() {
		for file in [
			&b""[..],
			b"not a torrent",
			b"d4:infod4:name7:examplee",
			b"d4:infoi1ee",
			b"d4:name7:examplee",
			b"d4:infod4:name7:example12:piece lengthi1e6:pieces20:aaaaaaaaaaaaaaaaaaaaeegarbage",
			b"d4:infod4:name7:example12:piece lengthi1e6:pieces99:aaee",
			b"li1e",
		] {
			assert!(read(file).is_err(), "{:?}", String::from_utf8_lossy(file));
		}
	}

	/// A torrent file around `info`.
	fn around(info: &[u8]) -> Vec<u8> {
		let mut file = b"d4:info".to_vec();
		file.extend_from_slice(info);
		file.push(b'e');
		file
	}

	#[test]
	fn a_torrent_of_many_files_and_a_hybrid_one_are_named_by_the_sha1() -> Result<(), Refusal> {
		let many = b"d5:filesld6:lengthi5e4:pathl1:a5:b.mkveed6:lengthi0e4:pathl1:ceee4:name7:example12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaae";
		let hybrid = b"d9:file treed7:exampled0:d6:lengthi5e11:pieces root32:rrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrreee6:lengthi5e12:meta versioni2e4:name7:example12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaae";

		assert_eq!(read(&around(many))?.info_hash, hex(&sha1(many)));
		assert_eq!(read(&around(hybrid))?.info_hash, hex(&sha1(hybrid)));
		Ok(())
	}

	#[test]
	fn a_piece_length_of_zero_is_refused() {
		let file = around(
			b"d6:lengthi5e4:name7:example12:piece lengthi0e6:pieces20:aaaaaaaaaaaaaaaaaaaae",
		);

		assert!(read(&file).is_err());
	}

	#[test]
	fn pieces_that_are_no_string_of_hashes_are_refused() {
		for info in [
			&b"d6:lengthi5e4:name7:example12:piece lengthi16384e6:piecesi1ee"[..],
			b"d6:lengthi5e4:name7:example12:piece lengthi16384e6:pieces19:aaaaaaaaaaaaaaaaaaae",
		] {
			assert!(
				read(&around(info)).is_err(),
				"{}",
				String::from_utf8_lossy(info)
			);
		}
	}

	#[test]
	fn a_number_written_another_way_than_the_one_bencode_allows_is_refused() {
		for info in [
			&b"d6:lengthi05e4:name7:example12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaae"
				[..],
			b"d6:lengthi-0e4:name7:example12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaae",
			b"d6:lengthi5e4:name07:example12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaae",
		] {
			assert!(
				read(&around(info)).is_err(),
				"{}",
				String::from_utf8_lossy(info)
			);
		}
	}

	#[test]
	fn dictionary_keys_twice_or_out_of_order_are_refused() {
		for info in [
			&b"d6:lengthi5e6:lengthi5e4:name7:example12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaae"[..],
			b"d4:name7:example6:lengthi5e12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaae",
		] {
			assert!(read(&around(info)).is_err(), "{}", String::from_utf8_lossy(info));
		}
	}

	#[test]
	fn bytes_after_the_torrent_are_refused() {
		let mut file = V1.to_vec();
		file.extend_from_slice(b"i1e");

		assert_eq!(read(&file), Err("followed by bytes that are no part of it"));
	}

	#[test]
	fn an_info_dictionary_without_what_a_client_needs_is_refused() {
		for info in [
			// Both one length and a list of files
			&b"d5:filesld6:lengthi5e4:pathl1:aeee6:lengthi5e4:name7:example12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaae"[..],
			// A file with no path
			b"d5:filesld6:lengthi5e4:pathleee4:name7:example12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaae",
			// A negative length
			b"d6:lengthi-5e4:name7:example12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaae",
			// v2 metadata of a version no client knows
			b"d9:file treed7:exampled0:d6:lengthi5eeee12:meta versioni3e4:name7:example12:piece lengthi16384ee",
			// v2 metadata with an empty file tree
			b"d9:file treede12:meta versioni2e4:name7:example12:piece lengthi16384ee",
		] {
			assert!(read(&around(info)).is_err(), "{}", String::from_utf8_lossy(info));
		}
	}

	#[test]
	fn v1_pieces_that_do_not_cover_the_data_are_refused() {
		for info in [
			// Data and no piece at all
			&b"d6:lengthi5e4:name7:example12:piece lengthi16384e6:pieces0:e"[..],
			// Two hashes for data that fills one piece
			b"d6:lengthi5e4:name7:example12:piece lengthi16384e6:pieces40:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaae",
			// One hash for files that fill two pieces
			b"d5:filesld6:lengthi3e4:pathl1:aeed6:lengthi3e4:pathl1:beee4:name7:example12:piece lengthi4e6:pieces20:aaaaaaaaaaaaaaaaaaaae",
			// No data at all
			b"d6:lengthi0e4:name7:example12:piece lengthi16384e6:pieces0:e",
		] {
			assert!(read(&around(info)).is_err(), "{}", String::from_utf8_lossy(info));
		}
	}

	#[test]
	fn a_v2_file_tree_without_a_file_a_client_could_fetch_is_refused() {
		for info in [
			// A name for something that is no file and no directory
			&b"d9:file treed7:examplei1ee12:meta versioni2e4:name7:example12:piece lengthi16384ee"[..],
			// A directory holding nothing
			b"d9:file treed7:exampledee12:meta versioni2e4:name7:example12:piece lengthi16384ee",
			// A file with no length
			b"d9:file treed7:exampled0:deee12:meta versioni2e4:name7:example12:piece lengthi16384ee",
			// A file with data and no pieces root
			b"d9:file treed7:exampled0:d6:lengthi5eeee12:meta versioni2e4:name7:example12:piece lengthi16384ee",
			// A file that is also a directory
			b"d9:file treed7:exampled0:d6:lengthi0ee1:xd0:d6:lengthi0eeeee12:meta versioni2e4:name7:example12:piece lengthi16384ee",
			// Only files with no data
			b"d9:file treed7:exampled0:d6:lengthi0eeee12:meta versioni2e4:name7:example12:piece lengthi16384ee",
		] {
			assert!(read(&around(info)).is_err(), "{}", String::from_utf8_lossy(info));
		}
	}

	#[test]
	fn a_v2_file_tree_of_directories_and_files_is_walked_whole() -> Result<(), Refusal> {
		let info = b"d9:file treed1:ad1:bd0:d6:lengthi5e11:pieces root32:rrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrreee1:cd0:d6:lengthi0eeee12:meta versioni2e4:name7:example12:piece lengthi16384ee";

		assert_eq!(read(&around(info))?.info_hash, hex(&Sha256::digest(info)));
		Ok(())
	}

	#[test]
	fn nesting_past_the_limit_is_refused() {
		let mut file = b"d4:info".to_vec();
		file.extend(std::iter::repeat_n(b'l', 200));
		file.extend(std::iter::repeat_n(b'e', 201));

		assert_eq!(read(&file), Err("nested too deep"));
	}
}
