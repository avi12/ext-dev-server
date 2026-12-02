//! The SABR messages read: a request's wanted formats and what it holds of them, and a
//! response's format descriptions and segment headers.

use crate::continuity::resume::sabr::protobuf::{all_bytes, number};

pub(super) const FORMAT_ITAG: u64 = 1;
pub(super) const FORMAT_MODIFIED: u64 = 2;
const FORMAT_XTAGS: u64 = 3;

pub(super) const REQUEST_SELECTED: u64 = 2;
pub(super) const REQUEST_BUFFERED: u64 = 3;
pub(super) const REQUEST_PREFERRED_AUDIO: u64 = 16;
pub(super) const REQUEST_PREFERRED_VIDEO: u64 = 17;
pub(super) const BUFFERED_FORMAT: u64 = 1;
pub(super) const BUFFERED_END_SEGMENT: u64 = 5;
/// The end segment a client claims for a format it wants none of.
pub(super) const DISCARDED_END_SEGMENT: u64 = 0x7fff_ffff;

pub(super) const INIT_FORMAT: u64 = 2;
pub(super) const INIT_END_SEGMENT: u64 = 4;

pub(super) const HEADER_ID: u64 = 1;
pub(super) const HEADER_ITAG: u64 = 3;
pub(super) const HEADER_MODIFIED: u64 = 4;
const HEADER_XTAGS: u64 = 5;
pub(super) const HEADER_IS_INIT: u64 = 8;
pub(super) const HEADER_SEQUENCE: u64 = 9;
const HEADER_FORMAT: u64 = 13;
pub(super) const HEADER_CONTENT_LENGTH: u64 = 14;

/// What names one format's content: the same triple in requests and responses.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub(super) struct FormatKey {
    itag: u64,
    modified: u64,
    xtags: Vec<u8>,
}

impl FormatKey {
    fn read(message: &[u8], [itag, modified, xtags]: [u64; 3]) -> Option<Self> {
        Some(Self {
            itag: number(message, itag)?,
            modified: number(message, modified).unwrap_or_default(),
            xtags: all_bytes(message, xtags)
                .last()
                .unwrap_or_default()
                .to_vec(),
        })
    }

    fn from_id(message: &[u8]) -> Option<Self> {
        Self::read(message, [FORMAT_ITAG, FORMAT_MODIFIED, FORMAT_XTAGS])
    }
}

/// One format a request wants more of.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Wanted {
    pub(super) format: FormatKey,
    /// The last segment the client holds, when it says.
    pub(super) held: Option<u64>,
    /// The client has been told what the format is.
    pub(super) is_selected: bool,
}

/// The formats `request` wants: its preferred ones it doesn't discard.
pub(super) fn wanted(request: &[u8]) -> Vec<Wanted> {
    let ranges: Vec<(FormatKey, u64)> = all_bytes(request, REQUEST_BUFFERED)
        .filter_map(|range| {
            let format = FormatKey::from_id(all_bytes(range, BUFFERED_FORMAT).last()?)?;
            Some((format, number(range, BUFFERED_END_SEGMENT)?))
        })
        .collect();
    let selected: Vec<FormatKey> = all_bytes(request, REQUEST_SELECTED)
        .filter_map(FormatKey::from_id)
        .collect();
    all_bytes(request, REQUEST_PREFERRED_VIDEO)
        .chain(all_bytes(request, REQUEST_PREFERRED_AUDIO))
        .filter_map(FormatKey::from_id)
        .filter_map(|format| {
            let held = ranges
                .iter()
                .filter(|(ranged, _)| *ranged == format)
                .map(|(_, end)| *end)
                .max();
            if held.is_some_and(|end| end >= DISCARDED_END_SEGMENT) {
                return None;
            }
            let is_selected = selected.contains(&format);
            Some(Wanted {
                format,
                held,
                is_selected,
            })
        })
        .collect()
}

/// The format a description names, and its last segment's number.
pub(super) fn description(part: &[u8]) -> Option<(FormatKey, u64)> {
    let format = FormatKey::from_id(all_bytes(part, INIT_FORMAT).last()?)?;
    Some((format, number(part, INIT_END_SEGMENT)?))
}

/// What a segment header says about the media that follows it.
#[derive(Debug)]
pub(super) struct SegmentHeader {
    pub(super) id: u64,
    pub(super) format: FormatKey,
    /// 0 for the initialization segment.
    pub(super) sequence: u64,
    pub(super) content_length: Option<u64>,
}

pub(super) fn segment_header(part: &[u8]) -> Option<SegmentHeader> {
    let inline = FormatKey::read(part, [HEADER_ITAG, HEADER_MODIFIED, HEADER_XTAGS]);
    let format = inline.or_else(|| FormatKey::from_id(all_bytes(part, HEADER_FORMAT).last()?))?;
    let is_init = number(part, HEADER_IS_INIT).is_some_and(|flag| flag != 0);
    let sequence = if is_init {
        0
    } else {
        number(part, HEADER_SEQUENCE)?
    };
    Some(SegmentHeader {
        id: number(part, HEADER_ID).unwrap_or_default(),
        format,
        sequence,
        content_length: number(part, HEADER_CONTENT_LENGTH),
    })
}
