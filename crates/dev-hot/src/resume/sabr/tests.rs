use crate::resume::sabr::protobuf::{push_bytes_field, push_number_field};
use crate::resume::sabr::{message, ump, Segments, Tally};

const VIDEO: u64 = 137;
const AUDIO: u64 = 140;
const MODIFIED: u64 = 1_700_000_000_000_000;
const DISCARDED: u64 = 0x7fff_ffff;

fn format_id(itag: u64) -> Vec<u8> {
    let mut id = Vec::new();
    push_number_field(&mut id, 1, itag);
    push_number_field(&mut id, 2, MODIFIED);
    id
}

/// A server response describing the video and carrying its `sequences`, 0 the initialization.
fn response(sequences: &[u64]) -> Vec<u8> {
    let mut body = Vec::new();
    let mut description = Vec::new();
    push_bytes_field(&mut description, 2, &format_id(VIDEO));
    push_number_field(&mut description, 4, 3);
    ump::push_part(
        &mut body,
        ump::FORMAT_INITIALIZATION_METADATA,
        &[&description],
    );
    for (id, &sequence) in (5_u8..).zip(sequences) {
        let mut header = Vec::new();
        push_number_field(&mut header, 1, u64::from(id));
        push_number_field(&mut header, 3, VIDEO);
        push_number_field(&mut header, 4, MODIFIED);
        push_number_field(&mut header, 8, u64::from(sequence == 0));
        push_number_field(&mut header, 9, sequence);
        push_number_field(&mut header, 14, 4);
        ump::push_part(&mut body, ump::MEDIA_HEADER, &[&header]);
        let [low, ..] = sequence.to_le_bytes();
        ump::push_part(&mut body, ump::MEDIA, &[&[id], &[low; 2]]);
        ump::push_part(&mut body, ump::MEDIA, &[&[id], &[low; 2]]);
        ump::push_part(&mut body, ump::MEDIA_END, &[&[id]]);
    }
    body
}

/// A video only request holding the video up to `held`.
fn request(held: Option<u64>) -> Vec<u8> {
    let mut request = Vec::new();
    push_bytes_field(&mut request, 17, &format_id(VIDEO));
    push_bytes_field(&mut request, 16, &format_id(AUDIO));
    let mut range = |itag, end| {
        let mut range = Vec::new();
        push_bytes_field(&mut range, 1, &format_id(itag));
        push_number_field(&mut range, 5, end);
        push_bytes_field(&mut request, 3, &range);
    };
    range(AUDIO, DISCARDED);
    if let Some(end) = held {
        range(VIDEO, end);
        push_bytes_field(&mut request, 2, &format_id(VIDEO));
    }
    request
}

/// The part types of a reply, and the sequence numbers of its segments.
fn read(body: &[u8]) -> (Vec<u32>, Vec<u64>) {
    let kinds = ump::parts(body).map(|(kind, _)| kind).collect();
    let sequences = ump::parts(body)
        .filter(|(kind, _)| *kind == ump::MEDIA_HEADER)
        .filter_map(|(_, header)| message::segment_header(header))
        .map(|header| header.sequence)
        .collect();
    (kinds, sequences)
}

#[test]
fn a_restarted_job_is_given_the_kept_segments_then_left_to_the_server() {
    let segments = Segments::default();
    assert!(segments.answer(&request(None)).is_none());
    let kept = segments.capture(&response(&[0, 1, 2]));
    assert_eq!(
        kept,
        Tally {
            segments: 3,
            bytes: 12
        }
    );
    assert_eq!(segments.capture(&response(&[2])), Tally::default());

    let first = segments
        .answer(&request(None))
        .expect("kept from the start");
    assert_eq!(first.tally, kept);
    let (kinds, sequences) = read(&first.body);
    assert_eq!(kinds.first(), Some(&ump::FORMAT_INITIALIZATION_METADATA));
    assert_eq!(sequences, [0, 1, 2]);
    // Served again, the reply captures as what is already kept
    assert_eq!(segments.capture(&first.body), Tally::default());

    let rest = segments.answer(&request(Some(1))).expect("one more kept");
    assert_eq!(read(&rest.body).1, [2]);
    assert!(!read(&rest.body)
        .0
        .contains(&ump::FORMAT_INITIALIZATION_METADATA));
    assert!(segments.answer(&request(Some(2))).is_none());
}

#[test]
fn a_segment_cut_short_or_following_a_gap_is_not_served() {
    let segments = Segments::default();
    let mut cut = response(&[0, 1]);
    cut.truncate(cut.len() - 1);
    assert_eq!(segments.capture(&cut).segments, 1);
    // The initialization segment alone doesn't start a job
    assert!(segments.answer(&request(None)).is_none());
    segments.capture(&response(&[3]));
    assert!(segments.answer(&request(Some(1))).is_none());
}
