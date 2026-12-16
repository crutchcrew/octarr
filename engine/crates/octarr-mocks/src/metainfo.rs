//! The v1 info-hash of a torrent file, as a client names the torrent it adds: the SHA-1 of the
//! bencoded `info` dictionary. Only as much of bencode as finding that dictionary takes.

/// The info-hash of `file`, in lower-case hex, or `None` when it holds no `info` dictionary.
pub(crate) fn info_hash(file: &[u8]) -> Option<String> {
	if file.first() != Some(&b'd') {
		return None;
	}

	let mut at = 1;

	while file.get(at) != Some(&b'e') {
		let (key_start, key_end) = string(file, at)?;
		let value_end = skip(file, key_end, 0)?;

		if file.get(key_start..key_end) == Some(b"info") {
			let info = file.get(key_end..value_end)?;

			return (info.first() == Some(&b'd')).then(|| hex(&sha1(info)));
		}

		at = value_end;
	}

	None
}

fn hex(bytes: &[u8]) -> String {
	use std::fmt::Write as _;

	bytes.iter().fold(String::new(), |mut out, byte| {
		let _ = write!(out, "{byte:02x}");
		out
	})
}

fn string(bytes: &[u8], at: usize) -> Option<(usize, usize)> {
	let colon = at + bytes.get(at..)?.iter().position(|byte| *byte == b':')?;
	let length: usize = std::str::from_utf8(bytes.get(at..colon)?)
		.ok()?
		.parse()
		.ok()?;
	let end = colon.checked_add(1)?.checked_add(length)?;

	(end <= bytes.len()).then_some((colon + 1, end))
}

fn skip(bytes: &[u8], at: usize, depth: usize) -> Option<usize> {
	if depth > 64 {
		return None;
	}

	match bytes.get(at)? {
		b'i' => Some(at + bytes.get(at..)?.iter().position(|byte| *byte == b'e')? + 1),
		b'l' | b'd' => {
			let dictionary = bytes.get(at) == Some(&b'd');
			let mut position = at + 1;

			while bytes.get(position)? != &b'e' {
				if dictionary {
					position = string(bytes, position)?.1;
				}

				position = skip(bytes, position, depth + 1)?;
			}

			Some(position + 1)
		}
		_ => string(bytes, at).map(|(_, end)| end),
	}
}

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

	#[test]
	fn the_info_hash_is_the_sha1_of_the_info_dictionary() {
		assert_eq!(
			hex(&sha1(b"abc")),
			"a9993e364706816aba3e25717850c26c9cd0d89d"
		);
		assert_eq!(
			info_hash(b"d8:announce9:http://x/4:infod4:name7:example6:pieces0:ee"),
			info_hash(b"d4:infod4:name7:example6:pieces0:ee")
		);
		assert_eq!(info_hash(b"not a torrent"), None);
		assert_eq!(info_hash(b"d4:name7:examplee"), None);
	}
}
