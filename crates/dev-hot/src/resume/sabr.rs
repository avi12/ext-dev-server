//! SABR, `YouTube`'s `POST` streaming: the media segments of every response are kept, and a
//! request that claims to hold less than is kept (as a job started again does) is answered with
//! the segments that follow what it claims, until the kept ones run out and the network goes on.

mod message;
mod protobuf;
mod ump;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Mutex, PoisonError};

use self::message::{FormatKey, Wanted, HEADER_ID};

/// The media held across every format; the oldest other formats make room for newer ones.
const MAX_HELD_BYTES: usize = 1024 * 1024 * 1024;
/// About how much one answer carries of each format; it always carries one segment.
const ANSWER_BYTES: usize = 8 * 1024 * 1024;
/// A new reader needs the initialization segment and the first media segment together.
const FIRST_ANSWER_SEGMENTS: usize = 2;

#[derive(Debug)]
struct Segment {
    header: Vec<u8>,
    media: Vec<u8>,
}

#[derive(Debug, Default)]
struct Track {
    /// The format's description part, as the server sent it.
    description: Vec<u8>,
    end_segment: u64,
    segments: BTreeMap<u64, Segment>,
}

impl Track {
    fn size(&self) -> usize {
        self.segments
            .values()
            .map(|segment| segment.media.len())
            .sum()
    }

    /// The kept segments that follow one another from `first`.
    fn run(&self, first: u64) -> impl Iterator<Item = &Segment> {
        let mut bytes = 0;
        (first..)
            .map_while(|sequence| self.segments.get(&sequence))
            .enumerate()
            .take_while(move |(i, segment)| {
                let is_room = *i < FIRST_ANSWER_SEGMENTS || bytes < ANSWER_BYTES;
                bytes += segment.media.len();
                is_room
            })
            .map(|(_, segment)| segment)
    }
}

#[derive(Debug, Default)]
struct Held {
    tracks: HashMap<FormatKey, Track>,
    /// The formats, oldest first.
    order: VecDeque<FormatKey>,
    bytes: usize,
}

impl Held {
    fn describe(&mut self, format: FormatKey, end_segment: u64, part: &[u8]) {
        if !self.tracks.contains_key(&format) {
            self.order.push_back(format.clone());
        }
        let track = self.tracks.entry(format).or_default();
        track.description = part.to_vec();
        track.end_segment = end_segment;
    }

    /// Keeps a segment of a described format, dropping older formats to make room; a format that
    /// alone fills the cap keeps its first segments, the ones a restarted job asks for first.
    fn keep(&mut self, format: &FormatKey, sequence: u64, segment: Segment) -> bool {
        let size = segment.media.len();
        let is_new = self
            .tracks
            .get(format)
            .is_some_and(|track| !track.segments.contains_key(&sequence));
        if !is_new {
            return false;
        }
        loop {
            let is_over_cap = self.bytes + size > MAX_HELD_BYTES;
            if !is_over_cap {
                break;
            }
            let Some(i_oldest) = self.order.iter().position(|held| held != format) else {
                return false;
            };
            let dropped = self.order.remove(i_oldest);
            let track = dropped.and_then(|dropped| self.tracks.remove(&dropped));
            let freed = track.map_or(0, |track| track.size());
            self.bytes = self.bytes.saturating_sub(freed);
        }
        let Some(track) = self.tracks.get_mut(format) else {
            return false;
        };
        track.segments.insert(sequence, segment);
        self.bytes += size;
        true
    }
}

/// How many segments, and bytes of media, were kept or served.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Tally {
    /// The segments.
    pub segments: usize,
    /// Their media bytes.
    pub bytes: usize,
}

impl Tally {
    fn add(&mut self, bytes: usize) {
        self.segments += 1;
        self.bytes += bytes;
    }
}

/// A response made from kept segments.
#[derive(Debug)]
pub struct Reply {
    /// The UMP response body.
    pub body: Vec<u8>,
    /// What it carries.
    pub tally: Tally,
}

/// Every SABR segment kept.
#[derive(Debug, Default)]
pub struct Segments(Mutex<Held>);

impl Segments {
    /// Keeps the whole segments of a server's `response`, telling what was new.
    pub fn capture(&self, response: &[u8]) -> Tally {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut open: HashMap<u64, (message::SegmentHeader, Segment)> = HashMap::new();
        let mut kept = Tally::default();
        for (kind, payload) in ump::parts(response) {
            match kind {
                ump::FORMAT_INITIALIZATION_METADATA => {
                    if let Some((format, end_segment)) = message::description(payload) {
                        held.describe(format, end_segment, payload);
                    }
                }
                ump::MEDIA_HEADER => {
                    if let Some(header) = message::segment_header(payload) {
                        let segment = Segment {
                            header: payload.to_vec(),
                            media: Vec::new(),
                        };
                        open.insert(header.id, (header, segment));
                    }
                }
                ump::MEDIA => {
                    let Some((&id, media)) = payload.split_first() else {
                        continue;
                    };
                    if let Some((_, segment)) = open.get_mut(&u64::from(id)) {
                        segment.media.extend_from_slice(media);
                    }
                }
                ump::MEDIA_END => {
                    let id = payload.first().copied().map(u64::from);
                    let Some((header, segment)) = id.and_then(|id| open.remove(&id)) else {
                        continue;
                    };
                    let size = segment.media.len();
                    let is_whole = header
                        .content_length
                        .is_none_or(|length| u64::try_from(size) == Ok(length));
                    let is_newly_kept =
                        is_whole && held.keep(&header.format, header.sequence, segment);
                    if is_newly_kept {
                        kept.add(size);
                    }
                }
                _ => {}
            }
        }
        kept
    }

    /// The answer to `request` from the kept segments; none, leaving it to the server, unless
    /// every format it still wants has the segment that comes next.
    pub fn answer(&self, request: &[u8]) -> Option<Reply> {
        let held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut body = Vec::new();
        let mut tally = Tally::default();
        let mut ids = 0_u8..;
        for wanted in message::wanted(request) {
            let Wanted {
                format,
                held: client_end,
                is_selected,
            } = wanted;
            // Told what it is but holding none of it: where it stands can't be known
            let is_position_unknown = client_end.is_none() && is_selected;
            if is_position_unknown {
                return None;
            }
            let track = held.tracks.get(&format)?;
            let first = client_end.map_or(0, |end| end + 1);
            let is_finished = client_end.is_some_and(|end| end >= track.end_segment);
            if is_finished {
                continue;
            }
            let run: Vec<&Segment> = track.run(first).collect();
            let is_enough = client_end.is_some() || run.len() >= FIRST_ANSWER_SEGMENTS;
            let is_short = run.is_empty() || !is_enough;
            if is_short {
                return None;
            }
            if client_end.is_none() {
                let described: &[&[u8]] = &[&track.description];
                ump::push_part(&mut body, ump::FORMAT_INITIALIZATION_METADATA, described);
            }
            for segment in run {
                let id = ids.next()?;
                let mut header = segment.header.clone();
                protobuf::push_number_field(&mut header, HEADER_ID, u64::from(id));
                ump::push_part(&mut body, ump::MEDIA_HEADER, &[&header]);
                ump::push_part(&mut body, ump::MEDIA, &[&[id], &segment.media]);
                ump::push_part(&mut body, ump::MEDIA_END, &[&[id]]);
                tally.add(segment.media.len());
            }
        }
        (tally.segments > 0).then_some(Reply { body, tally })
    }
}
