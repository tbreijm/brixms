//! Safe raw LZ4-compatible blocks for opaque physical store payloads.
//!
//! This codec follows the raw block syntax in the [LZ4 block format] and is deliberately
//! below semantic serialization: compressed bytes never
//! participate in node ids, Merkle roots, or canonical values. The caller frames a
//! block and may keep the original bytes when compression does not save space.
//!
//! [LZ4 block format]: https://github.com/lz4/lz4/blob/dev/doc/lz4_Block_format.md

use std::io;

const MAX_BLOCK_SIZE: usize = 64 * 1024 * 1024;
const HASH_BITS: usize = 16;
const HASH_SIZE: usize = 1 << HASH_BITS;
const MIN_MATCH: usize = 4;
const LAST_LITERALS: usize = 5;
const MFLIMIT: usize = 12;

fn invalid_data(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[inline]
fn hash4(input: &[u8], position: usize) -> usize {
    let word = u32::from_le_bytes(
        input[position..position + MIN_MATCH]
            .try_into()
            .expect("four-byte slice"),
    );
    (word.wrapping_mul(2_654_435_761) >> (32 - HASH_BITS)) as usize
}

fn write_length(out: &mut Vec<u8>, mut length: usize) {
    while length >= 255 {
        out.push(255);
        length -= 255;
    }
    out.push(length as u8);
}

fn emit_sequence(out: &mut Vec<u8>, literals: &[u8], offset: u16, match_length: usize) {
    debug_assert!(match_length >= MIN_MATCH);
    let literal_nibble = literals.len().min(15);
    let match_code = match_length - MIN_MATCH;
    let match_nibble = match_code.min(15);
    out.push(((literal_nibble as u8) << 4) | match_nibble as u8);
    if literals.len() >= 15 {
        write_length(out, literals.len() - 15);
    }
    out.extend_from_slice(literals);
    out.extend_from_slice(&offset.to_le_bytes());
    if match_code >= 15 {
        write_length(out, match_code - 15);
    }
}

fn emit_last_literals(out: &mut Vec<u8>, literals: &[u8]) {
    let literal_nibble = literals.len().min(15);
    out.push((literal_nibble as u8) << 4);
    if literals.len() >= 15 {
        write_length(out, literals.len() - 15);
    }
    out.extend_from_slice(literals);
}

/// Compress one input block. The output is a raw LZ4 block, with no size header.
///
/// The store's caller uses blocks no larger than 64 MiB. Larger slices are returned
/// unchanged so the fixed-width hash table never truncates position indexes; callers
/// should frame them as raw blocks.
pub(super) fn compress(input: &[u8]) -> Vec<u8> {
    if input.len() > MAX_BLOCK_SIZE || input.len() > u32::MAX as usize {
        return input.to_vec();
    }

    let mut out = Vec::with_capacity(input.len().saturating_add(input.len() / 255 + 16));
    if input.len() < MFLIMIT + 1 {
        emit_last_literals(&mut out, input);
        return out;
    }

    // Zero means empty; stored positions are position + 1.
    let mut table = vec![0u32; HASH_SIZE];
    let match_limit = input.len() - LAST_LITERALS;
    let start_limit = input.len() - MFLIMIT;
    let mut anchor = 0usize;
    let mut position = 0usize;

    while position <= start_limit {
        let hash = hash4(input, position);
        let previous_plus_one = table[hash] as usize;
        table[hash] = (position + 1) as u32;

        let previous = previous_plus_one.wrapping_sub(1);
        let distance = position.saturating_sub(previous);
        let candidate_matches = previous_plus_one != 0
            && previous < position
            && distance <= u16::MAX as usize
            && input[previous..previous + MIN_MATCH] == input[position..position + MIN_MATCH];
        if !candidate_matches {
            position += 1;
            continue;
        }

        let mut match_length = MIN_MATCH;
        while position + match_length < match_limit
            && input[previous + match_length] == input[position + match_length]
        {
            match_length += 1;
        }

        emit_sequence(
            &mut out,
            &input[anchor..position],
            distance as u16,
            match_length,
        );
        let match_end = position + match_length;

        // Remember hashes within the consumed region. This is still one bounded
        // linear pass, and improves matches immediately following long runs.
        let mut update = position + 1;
        while update < match_end && update <= start_limit {
            table[hash4(input, update)] = (update + 1) as u32;
            update += 1;
        }
        position = match_end;
        anchor = position;
    }

    emit_last_literals(&mut out, &input[anchor..]);
    out
}

fn read_extended_length(input: &[u8], cursor: &mut usize, base: usize) -> io::Result<usize> {
    if base != 15 {
        return Ok(base);
    }
    let mut length = base;
    loop {
        let byte = *input
            .get(*cursor)
            .ok_or_else(|| invalid_data("truncated LZ4 length extension"))?;
        *cursor += 1;
        length = length
            .checked_add(byte as usize)
            .ok_or_else(|| invalid_data("LZ4 length overflow"))?;
        if byte != 255 {
            return Ok(length);
        }
    }
}

fn ensure_output_bound(current: usize, addition: usize, limit: usize) -> io::Result<usize> {
    let end = current
        .checked_add(addition)
        .ok_or_else(|| invalid_data("LZ4 output length overflow"))?;
    if end > limit {
        return Err(invalid_data(
            "LZ4 output exceeds declared or configured limit",
        ));
    }
    Ok(end)
}

/// Decompress one raw LZ4 block into exactly `expected_len` bytes.
///
/// Output is always capped at the smaller of `max_output` and 64 MiB, regardless
/// of the caller's value. The decoder accepts standard LZ4 block framing only and
/// rejects incomplete sequences, invalid offsets, noncanonical tail layout, and
/// trailing bytes after the final literal sequence.
pub(super) fn decompress(
    input: &[u8],
    expected_len: usize,
    max_output: usize,
) -> io::Result<Vec<u8>> {
    let output_limit = max_output.min(MAX_BLOCK_SIZE);
    if expected_len > output_limit {
        return Err(invalid_data("declared LZ4 output exceeds configured limit"));
    }
    if input.is_empty() {
        return if expected_len == 0 {
            Ok(Vec::new())
        } else {
            Err(invalid_data("empty LZ4 block for nonempty output"))
        };
    }

    let mut out = Vec::with_capacity(expected_len);
    let mut cursor = 0usize;
    let mut last_match_start = None;

    loop {
        let token = *input
            .get(cursor)
            .ok_or_else(|| invalid_data("truncated LZ4 sequence token"))?;
        cursor += 1;

        let literal_length = read_extended_length(input, &mut cursor, (token >> 4) as usize)?;
        let literal_end = cursor
            .checked_add(literal_length)
            .ok_or_else(|| invalid_data("LZ4 literal length overflow"))?;
        let output_end = ensure_output_bound(out.len(), literal_length, output_limit)?;
        if output_end > expected_len {
            return Err(invalid_data("LZ4 literals exceed declared output length"));
        }
        let literals = input
            .get(cursor..literal_end)
            .ok_or_else(|| invalid_data("truncated LZ4 literals"))?;
        out.extend_from_slice(literals);
        cursor = literal_end;

        // The final sequence has literals only and consumes the entire input.
        if cursor == input.len() {
            if out.len() != expected_len {
                return Err(invalid_data("LZ4 output length does not match declaration"));
            }
            if let Some(match_start) = last_match_start {
                if literal_length < LAST_LITERALS
                    || expected_len < MFLIMIT
                    || match_start > expected_len - MFLIMIT
                {
                    return Err(invalid_data("invalid LZ4 final match/literal layout"));
                }
            }
            return Ok(out);
        }

        let offset_end = cursor
            .checked_add(2)
            .ok_or_else(|| invalid_data("LZ4 offset position overflow"))?;
        let offset_bytes = input
            .get(cursor..offset_end)
            .ok_or_else(|| invalid_data("truncated LZ4 match offset"))?;
        let offset = u16::from_le_bytes([offset_bytes[0], offset_bytes[1]]) as usize;
        cursor = offset_end;
        if offset == 0 || offset > out.len() {
            return Err(invalid_data("invalid LZ4 match offset"));
        }

        let match_code = read_extended_length(input, &mut cursor, (token & 0x0f) as usize)?;
        let match_length = match_code
            .checked_add(MIN_MATCH)
            .ok_or_else(|| invalid_data("LZ4 match length overflow"))?;
        ensure_output_bound(out.len(), match_length, output_limit)?;
        ensure_output_bound(out.len(), match_length, expected_len)?;

        last_match_start = Some(out.len());
        for _ in 0..match_length {
            let byte = out[out.len() - offset];
            out.push(byte);
        }
        if cursor == input.len() {
            return Err(invalid_data("LZ4 block is missing final literals"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{compress, decompress, MAX_BLOCK_SIZE};

    fn roundtrip(input: &[u8]) {
        let compressed = compress(input);
        let decoded = decompress(&compressed, input.len(), MAX_BLOCK_SIZE).unwrap();
        assert_eq!(decoded, input);
    }

    #[test]
    fn roundtrips_empty_literals_repetitions_and_overlapping_matches() {
        roundtrip(&[]);
        roundtrip(b"short payload");
        roundtrip(&vec![b'x'; 65_536]);
        roundtrip(&b"abcabcabca".repeat(8_192));

        let mut structured = Vec::with_capacity(64 * 1024);
        for i in 0..8_192u32 {
            structured.extend_from_slice(&i.to_le_bytes());
        }
        roundtrip(&structured);
    }

    #[test]
    fn matches_hand_built_lz4_overlapping_match_vector() {
        // Three literals, a 9-byte offset-3 overlapping match, then five literals.
        let encoded = b"\x35abc\x03\x00\x5012345";
        let decoded = b"abcabcabcabc12345";
        assert_eq!(
            decompress(encoded, decoded.len(), MAX_BLOCK_SIZE).unwrap(),
            decoded
        );
        assert_eq!(compress(decoded), encoded);

        // The low nibble of the final literal-only sequence is ignored by LZ4.
        let final_low_nibble_set = b"\x35abc\x03\x00\x5f12345";
        assert_eq!(
            decompress(final_low_nibble_set, decoded.len(), MAX_BLOCK_SIZE).unwrap(),
            decoded
        );
    }

    #[test]
    fn roundtrips_incompressible_block_without_assuming_a_size_win() {
        let mut state = 0x4d59_5df4u32;
        let input: Vec<u8> = (0..65_536)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state as u8
            })
            .collect();
        let compressed = compress(&input);
        assert!(compressed.len() >= input.len());
        assert_eq!(
            decompress(&compressed, input.len(), MAX_BLOCK_SIZE).unwrap(),
            input
        );
    }

    #[test]
    fn rejects_truncation_bad_offsets_trailing_data_and_wrong_lengths() {
        let malformed: &[&[u8]] = &[
            &[0xf0],                // missing literal length extension
            &[0x30, b'a', b'b'],    // truncated literals
            &[0x10, b'a'],          // missing offset
            &[0x10, b'a', 0, 0],    // zero offset
            &[0x10, b'a', 2, 0],    // offset exceeds produced bytes
            &[0x1f, b'a', 1, 0],    // missing match-length extension
            &[0x10, b'a', 1, 0, 0], // trailing incomplete sequence
        ];
        for block in malformed {
            assert!(decompress(block, 32, MAX_BLOCK_SIZE).is_err(), "{block:?}");
        }

        let valid_literals = compress(b"abc");
        assert!(decompress(&valid_literals, 2, MAX_BLOCK_SIZE).is_err());
        assert!(decompress(&valid_literals, 4, MAX_BLOCK_SIZE).is_err());
    }

    #[test]
    fn rejects_declared_or_actual_output_over_configured_cap() {
        assert_eq!(decompress(&[], 0, 0).unwrap(), Vec::<u8>::new());
        assert!(decompress(&[0], 1, 0).is_err());
        assert!(decompress(&[0], MAX_BLOCK_SIZE + 1, usize::MAX).is_err());

        let input = vec![b'z'; 128];
        let compressed = compress(&input);
        assert!(decompress(&compressed, input.len(), 64).is_err());
    }
}
