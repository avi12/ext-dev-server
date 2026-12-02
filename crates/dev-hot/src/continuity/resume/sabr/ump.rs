//! UMP, the framing of a SABR response: parts of a type and a size, each a variable length
//! integer whose first byte's leading ones tell how many bytes it takes.

/// The part types read and written.
pub(super) const MEDIA_HEADER: u32 = 20;
pub(super) const MEDIA: u32 = 21;
pub(super) const MEDIA_END: u32 = 22;
pub(super) const FORMAT_INITIALIZATION_METADATA: u32 = 42;

/// One length of a variable length integer.
#[derive(Debug, Clone, Copy)]
struct Form {
    /// The smallest first byte of this form.
    marker: u8,
    /// The number's low bits the first byte carries.
    low_bits: u32,
    /// The little endian bytes that follow with the rest.
    extra: u8,
}

impl Form {
    const fn new(marker: u8, low_bits: u32, extra: u8) -> Self {
        Self {
            marker,
            low_bits,
            extra,
        }
    }

    /// The first byte's bits that belong to the number.
    fn mask(self) -> u8 {
        u8::MAX
            .checked_shr(u8::BITS - self.low_bits)
            .unwrap_or_default()
    }

    fn fits(self, number: u32) -> bool {
        let bits = self.low_bits + u8::BITS * u32::from(self.extra);
        number.checked_shr(bits).is_none_or(|beyond| beyond == 0)
    }
}

const ONE_BYTE: Form = Form::new(0, 7, 0);
/// The longest form: a marker byte, then the number in four bytes.
const FIVE_BYTES: Form = Form::new(0xf0, 0, 4);
/// The forms between the shortest and the longest, shortest first.
const MIDDLE_FORMS: [Form; 3] = [
    Form::new(0x80, 6, 1),
    Form::new(0xc0, 5, 2),
    Form::new(0xe0, 4, 3),
];

/// Every form, shortest first.
fn forms() -> impl DoubleEndedIterator<Item = Form> {
    std::iter::once(ONE_BYTE)
        .chain(MIDDLE_FORMS)
        .chain(std::iter::once(FIVE_BYTES))
}

fn read_number(bytes: &mut &[u8]) -> Option<u32> {
    let (&first, rest) = bytes.split_first()?;
    let form = forms().rfind(|form| first >= form.marker)?;
    let extra = usize::from(form.extra);
    let (tail, rest) = rest.split_at_checked(extra)?;
    *bytes = rest;
    let mut little_endian = [0; size_of::<u32>()];
    little_endian.get_mut(..extra)?.copy_from_slice(tail);
    let high = u32::from_le_bytes(little_endian);
    Some(u32::from(first & form.mask()) | (high << form.low_bits))
}

fn push_number(bytes: &mut Vec<u8>, number: u32) {
    let form = forms().find(|form| form.fits(number)).unwrap_or(FIVE_BYTES);
    let [low, ..] = number.to_le_bytes();
    bytes.push(form.marker | (low & form.mask()));
    let high = (number >> form.low_bits).to_le_bytes();
    bytes.extend(high.iter().take(usize::from(form.extra)));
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
    use crate::continuity::resume::sabr::ump::{
        parts, push_number, push_part, read_number, MEDIA, MEDIA_HEADER,
    };

    /// The bits the numbers of one, two, three and four byte forms reach.
    const FORM_BITS: [u32; 4] = [7, 14, 21, 28];
    const LONG_PAYLOAD: [u8; 200] = [0; 200];

    #[test]
    fn numbers_of_every_length_read_back() {
        let edges = FORM_BITS
            .into_iter()
            .flat_map(|bits| [(1_u32 << bits) - 1, 1 << bits]);
        for number in edges.chain([0, u32::MAX]) {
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
        push_part(&mut response, MEDIA_HEADER, &[b"ab", b"c"]);
        push_part(&mut response, MEDIA, &[&LONG_PAYLOAD]);
        response.pop();
        let read: Vec<_> = parts(&response).collect();
        assert_eq!(read, [(MEDIA_HEADER, b"abc".as_slice())]);
    }
}
