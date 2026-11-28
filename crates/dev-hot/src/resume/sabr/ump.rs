//! UMP, the framing of a SABR response: parts of a type and a size, each a variable length
//! integer whose first byte's leading ones tell how many bytes it takes.

/// The part types read and written.
pub(super) const MEDIA_HEADER: u32 = 20;
pub(super) const MEDIA: u32 = 21;
pub(super) const MEDIA_END: u32 = 22;
pub(super) const FORMAT_INITIALIZATION_METADATA: u32 = 42;

const ONE_BYTE_LIMIT: u8 = 0x80;
const TWO_BYTE_LIMIT: u8 = 0xc0;
const THREE_BYTE_LIMIT: u8 = 0xe0;
const FOUR_BYTE_LIMIT: u8 = 0xf0;
/// The longest form: a marker byte, then the number in four bytes.
const FIVE_BYTE_MARKER: u8 = 0xf0;
/// The first numbers that no longer fit one, two, three and four bytes.
const ONE_BYTE_VALUES: u32 = 1 << 7;
const TWO_BYTE_VALUES: u32 = 1 << 14;
const THREE_BYTE_VALUES: u32 = 1 << 21;
const FOUR_BYTE_VALUES: u32 = 1 << 28;

fn read_number(bytes: &mut &[u8]) -> Option<u32> {
    let (&first, rest) = bytes.split_first()?;
    let extra = match first {
        0..ONE_BYTE_LIMIT => 0,
        ONE_BYTE_LIMIT..TWO_BYTE_LIMIT => 1,
        TWO_BYTE_LIMIT..THREE_BYTE_LIMIT => 2,
        THREE_BYTE_LIMIT..FOUR_BYTE_LIMIT => 3,
        _ => 4,
    };
    let (tail, rest) = rest.split_at_checked(extra)?;
    *bytes = rest;
    let mut little_endian = [0; 4];
    little_endian.get_mut(..extra)?.copy_from_slice(tail);
    let high = u32::from_le_bytes(little_endian);
    Some(match extra {
        0 => u32::from(first),
        1 => u32::from(first & 0x3f) | (high << 6),
        2 => u32::from(first & 0x1f) | (high << 5),
        3 => u32::from(first & 0x0f) | (high << 4),
        _ => high,
    })
}

fn push_number(bytes: &mut Vec<u8>, number: u32) {
    let (marker, low_bits, extra) = match number {
        0..ONE_BYTE_VALUES => (0, 7, 0),
        ONE_BYTE_VALUES..TWO_BYTE_VALUES => (ONE_BYTE_LIMIT, 6, 1),
        TWO_BYTE_VALUES..THREE_BYTE_VALUES => (TWO_BYTE_LIMIT, 5, 2),
        THREE_BYTE_VALUES..FOUR_BYTE_VALUES => (THREE_BYTE_LIMIT, 4, 3),
        _ => (FIVE_BYTE_MARKER, 0, 4),
    };
    let [low, ..] = number.to_le_bytes();
    let mask = u8::MAX.checked_shr(8 - low_bits).unwrap_or_default();
    bytes.push(marker | (low & mask));
    let high = (number >> low_bits).to_le_bytes();
    bytes.extend(high.iter().take(extra));
}

/// The complete parts of `response`, each its type and payload.
pub(super) fn parts(mut response: &[u8]) -> impl Iterator<Item = (u32, &[u8])> {
    std::iter::from_fn(move || {
        let kind = read_number(&mut response)?;
        let size = usize::try_from(read_number(&mut response)?).ok()?;
        let (payload, rest) = response.split_at_checked(size)?;
        response = rest;
        Some((kind, payload))
    })
}

/// Appends one part, its payload given in `pieces`.
pub(super) fn push_part(response: &mut Vec<u8>, kind: u32, pieces: &[&[u8]]) {
    let size: usize = pieces.iter().map(|piece| piece.len()).sum();
    push_number(response, kind);
    push_number(response, u32::try_from(size).unwrap_or(u32::MAX));
    for piece in pieces {
        response.extend_from_slice(piece);
    }
}

#[cfg(test)]
mod tests {
    use super::{parts, push_number, push_part, read_number};

    #[test]
    fn numbers_of_every_length_read_back() {
        let edges = [
            0,
            127,
            128,
            16_383,
            16_384,
            2_097_151,
            2_097_152,
            268_435_455,
            268_435_456,
            u32::MAX,
        ];
        for number in edges {
            let mut bytes = Vec::new();
            push_number(&mut bytes, number);
            let mut read = bytes.as_slice();
            assert_eq!(read_number(&mut read), Some(number));
            assert_eq!(read, [0_u8; 0]);
        }
    }

    #[test]
    fn a_cut_part_is_left_out() {
        let mut response = Vec::new();
        push_part(&mut response, 20, &[b"ab", b"c"]);
        push_part(&mut response, 21, &[&[7; 200]]);
        response.pop();
        let read: Vec<_> = parts(&response).collect();
        assert_eq!(read, [(20, b"abc".as_slice())]);
    }
}
