//! The little of protocol buffers SABR needs: reading a message's fields, and appending one.

const CONTINUATION: u8 = 0x80;
const VALUE_BITS: u8 = 0x7f;
const BITS_PER_BYTE: u32 = 7;
const WIRE_TYPE_BITS: u32 = 3;
const WIRE_TYPE_MASK: u64 = 0b111;
const VARINT_WIRE: u64 = 0;
const FIXED64_WIRE: u64 = 1;
const BYTES_WIRE: u64 = 2;
const FIXED32_WIRE: u64 = 5;
const FIXED64_BYTES: usize = 8;
const FIXED32_BYTES: usize = 4;

/// One field's value; fixed width ones are skipped, since nothing read here uses them.
#[derive(Debug, Clone, Copy)]
pub(super) enum Value<'message> {
    Number(u64),
    Bytes(&'message [u8]),
}

fn read_number(bytes: &mut &[u8]) -> Option<u64> {
    let mut number = 0_u64;
    let mut shift = 0;
    loop {
        let (&byte, rest) = bytes.split_first()?;
        *bytes = rest;
        number |= u64::from(byte & VALUE_BITS).checked_shl(shift)?;
        let is_last = byte & CONTINUATION == 0;
        if is_last {
            return Some(number);
        }
        shift += BITS_PER_BYTE;
    }
}

fn read_slice<'message>(bytes: &mut &'message [u8], length: usize) -> Option<&'message [u8]> {
    let (slice, rest) = bytes.split_at_checked(length)?;
    *bytes = rest;
    Some(slice)
}

/// The numbered fields of `message`, in order, up to the first one that can't be read.
pub(super) fn fields(mut message: &[u8]) -> impl Iterator<Item = (u64, Value<'_>)> {
    std::iter::from_fn(move || loop {
        let tag = read_number(&mut message)?;
        let field = tag >> WIRE_TYPE_BITS;
        match tag & WIRE_TYPE_MASK {
            VARINT_WIRE => return Some((field, Value::Number(read_number(&mut message)?))),
            BYTES_WIRE => {
                let length = usize::try_from(read_number(&mut message)?).ok()?;
                return Some((field, Value::Bytes(read_slice(&mut message, length)?)));
            }
            FIXED64_WIRE => read_slice(&mut message, FIXED64_BYTES)?,
            FIXED32_WIRE => read_slice(&mut message, FIXED32_BYTES)?,
            _ => return None,
        };
    })
}

/// The last number in `field`, as protocol buffers read a repeated singular field.
pub(super) fn number(message: &[u8], field: u64) -> Option<u64> {
    fields(message)
        .filter_map(|found| match found {
            (found, Value::Number(number)) if found == field => Some(number),
            _ => None,
        })
        .last()
}

/// Every length delimited value of `field`.
pub(super) fn all_bytes(message: &[u8], field: u64) -> impl Iterator<Item = &[u8]> {
    fields(message).filter_map(move |found| match found {
        (found, Value::Bytes(bytes)) if found == field => Some(bytes),
        _ => None,
    })
}

fn push_number(message: &mut Vec<u8>, mut number: u64) {
    loop {
        let [low, ..] = number.to_le_bytes();
        number >>= BITS_PER_BYTE;
        let is_last = number == 0;
        if is_last {
            message.push(low & VALUE_BITS);
            return;
        }
        message.push(low | CONTINUATION);
    }
}

/// Appends a number field; one appended again replaces the earlier value.
pub(super) fn push_number_field(message: &mut Vec<u8>, field: u64, number: u64) {
    push_number(message, (field << WIRE_TYPE_BITS) | VARINT_WIRE);
    push_number(message, number);
}

/// Appends a length delimited field.
#[cfg(test)]
pub(super) fn push_bytes_field(message: &mut Vec<u8>, field: u64, bytes: &[u8]) {
    push_number(message, (field << WIRE_TYPE_BITS) | BYTES_WIRE);
    push_number(message, u64::try_from(bytes.len()).unwrap_or_default());
    message.extend_from_slice(bytes);
}
