//! Punch-in/punch-out: a take replaces existing material only inside a time range.
//!
//! All times here are song microseconds. MIDI is filtered so only notes that start
//! inside the range are kept (cut off at punch-out); audio clips are trimmed so the
//! new take and the surrounding old audio overlap by a short crossfade at each edge.

use crate::wave::ClipEdit;
use std::ops::Range;

/// Length of the crossfade at each punch edge.
pub const CROSSFADE_MICROS: u64 = 10_000;

fn frames(micros: u64, rate: u32) -> u64 {
    (u128::from(micros) * u128::from(rate) / 1_000_000) as u64
}

/// Keeps the recorded MIDI that belongs inside `range`. `events` are timed relative to
/// `offset` (where recording started). A note-on outside the range is dropped together
/// with its note-off; a kept note still held at punch-out is released there.
pub fn filter_midi(
    events: Vec<(u64, [u8; 3])>,
    offset: u64,
    range: &Range<u64>,
) -> Vec<(u64, [u8; 3])> {
    let out = range.end.saturating_sub(offset);
    let mut held = [[0_u16; 128]; 16];
    let mut kept = Vec::with_capacity(events.len());
    for (time, message) in events {
        let at = offset.saturating_add(time);
        let inside = range.contains(&at);
        let [status, key, velocity] = message;
        let (channel, key_index) = (usize::from(status & 15), usize::from(key & 0x7f));
        match status & 0xf0 {
            0x90 if velocity > 0 => {
                if inside {
                    held[channel][key_index] += 1;
                    kept.push((time, message));
                }
            }
            0x80 | 0x90 => {
                let count = &mut held[channel][key_index];
                if *count > 0 {
                    *count -= 1;
                    kept.push((time.min(out), message));
                }
            }
            _ if inside => kept.push((time, message)),
            _ => {}
        }
    }
    // Release notes still held when the punch range closes.
    for (channel, keys) in held.iter().enumerate() {
        for (key, &count) in keys.iter().enumerate() {
            for _ in 0..count {
                kept.push((out, [0x80 | channel as u8, key as u8, 0]));
            }
        }
    }
    kept.sort_by_key(|&(time, _)| time);
    kept
}

/// A clip section to keep: its new start (song micros) and edit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Piece {
    pub start: u64,
    pub edit: ClipEdit,
}

/// Trims a clip that starts at `start` (song micros, `rate` Hz source) to the song-time
/// window `keep`, preserving fades that fall inside it. Returns `None` if nothing remains.
pub fn trim(edit: &ClipEdit, rate: u32, start: u64, keep: Range<u64>) -> Option<Piece> {
    let length = u64::from(edit.last - edit.first);
    let end = start.saturating_add(length * 1_000_000 / u64::from(rate.max(1)));
    let from = keep.start.max(start);
    let to = keep.end.min(end);
    if from >= to {
        return None;
    }
    let skip = frames(from - start, rate).min(length) as u32;
    let first = edit.first + skip;
    let last = (u64::from(first) + frames(to - from, rate)).min(u64::from(edit.last)) as u32;
    if last <= first {
        return None;
    }
    let span = last - first;
    let original_last = edit.last;
    let mut edit = ClipEdit {
        first,
        last,
        ..edit.clone()
    };
    // Original fades only survive on the side that was not cut.
    if skip > 0 {
        edit.fade_in = 0;
    }
    if last < original_last {
        edit.fade_out = 0;
    }
    edit.fade_in = edit.fade_in.min(span);
    edit.fade_out = edit.fade_out.min(span - edit.fade_in);
    Some(Piece { start: from, edit })
}

fn with_fades(mut piece: Piece, rate: u32, fade_in: bool, fade_out: bool) -> Piece {
    let span = piece.edit.last - piece.edit.first;
    let fade = (frames(CROSSFADE_MICROS, rate) as u32).min(span / 2);
    if fade_in {
        piece.edit.fade_in = piece.edit.fade_in.max(fade);
    }
    if fade_out {
        piece.edit.fade_out = piece.edit.fade_out.max(fade);
    }
    piece.edit.fade_out = piece.edit.fade_out.min(span - piece.edit.fade_in.min(span));
    piece
}

/// The part of a new take that plays: the punch range plus half a crossfade each side.
pub fn take_piece(edit: &ClipEdit, rate: u32, start: u64, range: &Range<u64>) -> Option<Piece> {
    let half = CROSSFADE_MICROS / 2;
    let keep = range.start.saturating_sub(half)..range.end.saturating_add(half);
    trim(edit, rate, start, keep).map(|piece| with_fades(piece, rate, true, true))
}

/// What remains of an existing clip around the punch range, with crossfades into the take.
pub fn around(edit: &ClipEdit, rate: u32, start: u64, range: &Range<u64>) -> Vec<Piece> {
    let length = u64::from(edit.last - edit.first) * 1_000_000 / u64::from(rate.max(1));
    if start.saturating_add(length) <= range.start || start >= range.end {
        // Untouched by the punch: keep the clip exactly as it was.
        return vec![Piece {
            start,
            edit: edit.clone(),
        }];
    }
    let half = CROSSFADE_MICROS / 2;
    let before = trim(edit, rate, start, 0..range.start.saturating_add(half))
        .map(|piece| with_fades(piece, rate, false, true));
    let after = trim(edit, rate, start, range.end.saturating_sub(half)..u64::MAX)
        .map(|piece| with_fades(piece, rate, true, false));
    before.into_iter().chain(after).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn edit(first: u32, last: u32) -> ClipEdit {
        ClipEdit {
            first,
            last,
            fade_in: 0,
            fade_out: 0,
            gain: 100,
            envelope: Arc::default(),
        }
    }

    #[test]
    fn midi_outside_the_range_is_dropped_and_held_notes_end_at_punch_out() {
        // Recording starts at 1 s; punch range is 2 s..3 s.
        let events = vec![
            (500_000, [0x90, 60, 100]),   // 1.5 s: before punch-in
            (1_200_000, [0x80, 60, 0]),   // its release, inside the range: dropped too
            (1_100_000, [0x90, 62, 90]),  // 2.1 s: kept
            (1_500_000, [0xb0, 64, 127]), // pedal inside: kept
            (2_500_000, [0x80, 62, 0]),   // released after punch-out: moved to 3 s
            (1_900_000, [0x90, 64, 80]),  // 2.9 s: kept, never released
            (2_200_000, [0x90, 65, 80]),  // 3.2 s: after punch-out
        ];
        let kept = filter_midi(events, 1_000_000, &(2_000_000..3_000_000));
        assert_eq!(
            kept,
            vec![
                (1_100_000, [0x90, 62, 90]),
                (1_500_000, [0xb0, 64, 127]),
                (1_900_000, [0x90, 64, 80]),
                (2_000_000, [0x80, 62, 0]),
                (2_000_000, [0x80, 64, 0]),
            ]
        );
    }

    #[test]
    fn take_and_old_audio_overlap_by_one_crossfade() {
        let rate = 10_000; // 100 µs per frame keeps the arithmetic readable.
        let range = 2_000_000..3_000_000;
        // A take from 1 s to 4 s.
        let take = take_piece(&edit(0, 30_000), rate, 1_000_000, &range).unwrap();
        assert_eq!(take.start, 1_995_000);
        assert_eq!((take.edit.first, take.edit.last), (9_950, 20_050));
        assert_eq!((take.edit.fade_in, take.edit.fade_out), (100, 100));
        // An old clip from 0 s to 5 s, source frames 1000..51000.
        let old = around(&edit(1_000, 51_000), rate, 0, &range);
        assert_eq!(old.len(), 2);
        assert_eq!(
            (old[0].start, old[0].edit.first, old[0].edit.last),
            (0, 1_000, 21_050)
        );
        assert_eq!((old[0].edit.fade_in, old[0].edit.fade_out), (0, 100));
        assert_eq!(
            (old[1].start, old[1].edit.first, old[1].edit.last),
            (2_995_000, 30_950, 51_000)
        );
        assert_eq!((old[1].edit.fade_in, old[1].edit.fade_out), (100, 0));
    }

    #[test]
    fn clips_inside_the_range_disappear_and_original_fades_survive_on_uncut_sides() {
        let rate = 10_000;
        let range = 2_000_000..3_000_000;
        assert!(around(&edit(0, 5_000), rate, 2_200_000, &range).is_empty());
        let mut faded = edit(0, 50_000);
        faded.fade_in = 300;
        faded.fade_out = 400;
        let pieces = around(&faded, rate, 0, &range);
        assert_eq!(pieces[0].edit.fade_in, 300);
        assert_eq!(pieces[1].edit.fade_out, 400);
        assert!(take_piece(&edit(0, 100), rate, 5_000_000, &range).is_none());
        let outside = around(&faded, rate, 9_000_000, &range);
        assert_eq!(
            outside,
            vec![Piece {
                start: 9_000_000,
                edit: faded.clone()
            }]
        );
    }
}
