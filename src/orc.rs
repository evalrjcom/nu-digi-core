//! Voyetra Digital Orchestrator (`.orc`) audio-lane layout.
//!
//! An ORC keeps all recorded audio in one WAVE `data` chunk. Its private
//! `voyl` chunk describes how that pool is cut into blocks and where each
//! block plays on the song's audio tracks. Integers are MIDI-style
//! variable-length quantities (VLQ):
//!
//! ```text
//! voyl   := 0x00 version:u8 block_count:vlq block{block_count} 0x00 lane_count:vlq lane{lane_count}
//! block  := pool_frame:vlq frames:vlq peaks:vlq window:vlq peak{peaks}   ; peaks ≈ frames / window + 1
//! peak   := max:i16be min:i16be                                          ; overview only
//! lane   := pair_count:vlq (gap:vlq block_ref:vlq){pair_count}
//! ```
//!
//! Lane *n* belongs to the *n*-th track flagged as an audio lane (sequencer
//! setting 0x14 = 1). Its pairs form a timeline from song start, in pool sample
//! frames: advance by `gap`, then play block `block_ref - 1` (0 = no block).
//! Blocks that continue each other in both time and pool become one clip.
//! Clips are trimmed views of the shared pool (`ClipEdit`), so projects keep
//! referencing the original ORC and need no format change.

use crate::song::{Song, Tick};
use crate::wave::{Clip, ClipEdit, Wave};
use std::{ops::Range, sync::Arc};

/// Voyetra's default audio-track volume; mapped to unity gain.
const ORC_UNITY_VOLUME: u32 = 64;
/// Leading zero byte, then the format version seen in every known file.
const VOYL_MAGIC: u8 = 0x00;
/// More lanes than this is not a real song and would only create junk tracks.
const MAX_LANES: u32 = 256;

/// One clip on a lane: where it plays and which pool frames it plays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Region {
    /// Song position in pool sample frames from the start.
    pub at: u64,
    pub frames: Range<u32>,
}

/// Decoded `voyl` placement: one region list per Voyetra audio lane.
#[derive(Debug, PartialEq, Eq)]
pub struct Layout {
    pub lanes: Vec<Vec<Region>>,
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn byte(&mut self) -> Result<u8, &'static str> {
        let byte = *self.bytes.get(self.at).ok_or("voyl ends early")?;
        self.at += 1;
        Ok(byte)
    }

    /// VLQ limited to 4 bytes (28 bits), as in Standard MIDI Files, so values fit in u32.
    fn vlq(&mut self) -> Result<u32, &'static str> {
        let mut value = 0_u32;
        for _ in 0..4 {
            let byte = self.byte()?;
            value = value << 7 | u32::from(byte & 0x7f);
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err("voyl number is too long")
    }

    fn skip(&mut self, count: usize) -> Result<(), &'static str> {
        let end = self.at.checked_add(count).ok_or("voyl size overflow")?;
        if end > self.bytes.len() {
            return Err("voyl block overview ends early");
        }
        self.at = end;
        Ok(())
    }

    fn remaining(&self) -> usize {
        self.bytes.len() - self.at
    }
}

/// Decodes the `voyl` chunk against a pool of `pool_frames` frames.
/// Every count and reference is validated before use; malformed input is an error, never a panic.
pub fn layout(voyl: &[u8], pool_frames: u32) -> Result<Layout, &'static str> {
    let mut read = Reader { bytes: voyl, at: 0 };
    if read.byte()? != VOYL_MAGIC {
        return Err("unrecognized voyl header");
    }
    let _version = read.byte()?;
    let block_count = read.vlq()?;
    // Each block needs at least its four one-byte VLQ fields (an empty block has no
    // peaks), so bound the allocation by the input without rejecting empty blocks.
    if block_count as usize > read.remaining() / 4 {
        return Err("voyl block count exceeds its size");
    }
    let mut blocks = Vec::with_capacity(block_count as usize);
    for _ in 0..block_count {
        let start = read.vlq()?;
        let frames = read.vlq()?;
        let peaks = read.vlq()?;
        let window = read.vlq()?;
        // FIX: shipped files store frames / window + 1 peaks; also accept the exact
        // ceiling so a writer that omits the empty trailing peak is not rejected.
        if window == 0 || !(frames.div_ceil(window)..=frames / window + 1).contains(&peaks) {
            return Err("voyl block overview does not match its length");
        }
        let end = start.checked_add(frames).ok_or("voyl block overflows")?;
        // FIX: an empty block is harmless (it is skipped when placed), so it no longer
        // forces the whole file onto the unplaced fallback track.
        if end > pool_frames {
            return Err("voyl block lies outside the audio pool");
        }
        read.skip(peaks as usize * 4)?;
        blocks.push(start..end);
    }
    if read.byte()? != 0 {
        return Err("voyl lane table is missing");
    }
    let lane_count = read.vlq()?;
    if lane_count > MAX_LANES {
        return Err("voyl lists too many audio lanes");
    }
    let mut lanes = Vec::with_capacity(lane_count as usize);
    for _ in 0..lane_count {
        let pairs = read.vlq()?;
        // A pair is at least two bytes.
        if pairs as usize > read.remaining() / 2 {
            return Err("voyl lane is longer than its data");
        }
        let mut time = 0_u64;
        let mut regions: Vec<Region> = Vec::new();
        for _ in 0..pairs {
            time += u64::from(read.vlq()?);
            let reference = read.vlq()?;
            if reference == 0 {
                continue;
            }
            let block = blocks
                .get(reference as usize - 1)
                .ok_or("voyl lane refers to a missing block")?
                .clone();
            let length = u64::from(block.end - block.start);
            if length == 0 {
                continue;
            }
            match regions.last_mut() {
                // Consecutive blocks of one recording are one clip.
                Some(last)
                    if last.frames.end == block.start
                        && last.at + u64::from(last.frames.end - last.frames.start) == time =>
                {
                    last.frames.end = block.end;
                }
                _ => regions.push(Region {
                    at: time,
                    frames: block,
                }),
            }
            time += length;
        }
        lanes.push(regions);
    }
    Ok(Layout { lanes })
}

fn apply_orc_mix(track: &crate::song::Track) {
    if let Some(volume) = track.orc_setting(0x08) {
        let gain = (u32::from(volume) * 100 / ORC_UNITY_VOLUME).min(127) as u8;
        let [bass, treble, _, _] = track.bus.get();
        track.bus.set(bass as i8 - 12, treble as i8 - 12, gain);
    }
    if let Some(pan) = track.orc_setting(0x09) {
        track.bus.set_pan(pan.min(127));
    }
}

/// Song micros of a pool frame position; saturates instead of overflowing.
pub fn frame_micros(frames: u64, rate: u32) -> u64 {
    let micros = u128::from(frames) * 1_000_000 / u128::from(rate.max(1));
    u64::try_from(micros).unwrap_or(u64::MAX)
}

/// A clip playing `frames` of the pool at song tick `start`.
pub fn clip(wave: &Arc<Wave>, frames: Range<u32>, start: Tick) -> Clip {
    Clip {
        start,
        edit: ClipEdit {
            first: frames.start,
            last: frames.end,
            ..ClipEdit::full(wave)
        },
        wave: wave.clone(),
    }
}

/// Places the ORC pool on its Voyetra audio lanes and returns a status line.
pub fn arrange(song: &mut Song, wave: Arc<Wave>, voyl: &[u8]) -> String {
    let lanes = match layout(voyl, wave.samples.len() as u32) {
        Ok(layout) => layout.lanes,
        Err(error) => {
            // Unknown layout: keep all audio reachable rather than guess positions.
            song.add_track();
            let index = song.tracks.len() - 1;
            song.tracks[index].rename("ORC audio pool");
            let all = 0..wave.samples.len() as u32;
            song.tracks[index].clips.push(clip(&wave, all, 0));
            return format!(
                "Opened MIDI. ORC audio placement could not be read ({error}); \
                 the whole audio pool is on one track at the start."
            );
        }
    };
    let clock = song.tempo_clock();
    let mut tracks: Vec<usize> = song
        .tracks
        .iter()
        .enumerate()
        .filter(|(_, track)| track.is_orc_audio_lane())
        .map(|(index, _)| index)
        .collect();
    let mut clips = 0;
    for (number, regions) in lanes.iter().enumerate() {
        if regions.is_empty() {
            continue;
        }
        let index = match tracks.get(number) {
            Some(&index) => index,
            None => {
                song.add_track();
                let index = song.tracks.len() - 1;
                song.tracks[index].rename(&format!("ORC audio lane {}", number + 1));
                tracks.push(index);
                index
            }
        };
        let track = &mut song.tracks[index];
        apply_orc_mix(track);
        for region in regions {
            let start = clock(frame_micros(region.at, wave.rate));
            track.clips.push(clip(&wave, region.frames.clone(), start));
            clips += 1;
        }
    }
    let used = lanes.iter().filter(|lane| !lane.is_empty()).count();
    match (clips, used) {
        (0, _) => "Opened MIDI. The ORC audio pool has no placed clips.".into(),
        (1, _) => "Opened MIDI and placed the ORC audio clip on its track.".into(),
        (clips, 1) => format!("Opened MIDI and placed {clips} ORC audio clips on their track."),
        (clips, used) => {
            format!("Opened MIDI and placed {clips} ORC audio clips on {used} audio tracks.")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vlq(out: &mut Vec<u8>, value: u32) {
        let mut groups = vec![(value & 0x7f) as u8];
        let mut rest = value >> 7;
        while rest > 0 {
            groups.push((rest & 0x7f) as u8 | 0x80);
            rest >>= 7;
        }
        out.extend(groups.iter().rev());
    }

    /// Builds a voyl chunk from `(pool start, frames)` blocks and `(gap, ref)` lanes.
    fn voyl(blocks: &[(u32, u32)], lanes: &[&[(u32, u32)]]) -> Vec<u8> {
        let mut out = vec![0, 0x0b];
        vlq(&mut out, blocks.len() as u32);
        for &(start, frames) in blocks {
            for value in [start, frames, frames / 100 + 1, 100] {
                vlq(&mut out, value);
            }
            out.extend(std::iter::repeat_n(0x11, (frames / 100 + 1) as usize * 4));
        }
        out.push(0);
        vlq(&mut out, lanes.len() as u32);
        for lane in lanes {
            vlq(&mut out, lane.len() as u32);
            for &(gap, reference) in *lane {
                vlq(&mut out, gap);
                vlq(&mut out, reference);
            }
        }
        out
    }

    #[test]
    fn vlq_matches_standard_midi_examples() {
        for (bytes, value) in [
            (&[0x00][..], 0),
            (&[0x7f], 127),
            (&[0x81, 0x00], 128),
            (&[0x8a, 0xe2, 0x10], 176_400),
            (&[0xff, 0xff, 0xff, 0x7f], 0x0fff_ffff),
        ] {
            let mut read = Reader { bytes, at: 0 };
            assert_eq!(read.vlq(), Ok(value));
        }
        let mut read = Reader {
            bytes: &[0x80, 0x80, 0x80, 0x80, 0x00],
            at: 0,
        };
        assert!(read.vlq().is_err());
    }

    #[test]
    fn lanes_follow_gaps_and_merge_continuous_blocks() {
        // Pool is fragmented: block 3 continues block 1 in the pool, block 2 sits elsewhere.
        let blocks = [(0, 500), (900, 100), (500, 400)];
        let bytes = voyl(
            &blocks,
            &[&[(1000, 1), (0, 3), (250, 0), (50, 2)], &[], &[(7, 2)]],
        );
        let layout = layout(&bytes, 1000).unwrap();
        assert_eq!(
            layout.lanes,
            vec![
                vec![
                    Region {
                        at: 1000,
                        frames: 0..900
                    },
                    Region {
                        at: 2200,
                        frames: 900..1000
                    },
                ],
                vec![],
                vec![Region {
                    at: 7,
                    frames: 900..1000
                }],
            ]
        );
    }

    #[test]
    fn malformed_voyl_is_rejected_without_panicking() {
        let good = voyl(&[(0, 300)], &[&[(5, 1)]]);
        assert!(layout(&good, 300).is_ok());
        // Every truncation fails cleanly.
        for end in 0..good.len() {
            assert!(layout(&good[..end], 300).is_err(), "prefix {end}");
        }
        // Block outside the pool, dangling reference, absurd counts.
        assert!(layout(&good, 299).is_err());
        assert!(layout(&voyl(&[(0, 300)], &[&[(0, 2)]]), 300).is_err());
        assert!(layout(&[0, 0x0b, 0xff, 0xff, 0x7f], 300).is_err());
        let mut lanes = voyl(&[(0, 300)], &[]);
        lanes.truncate(lanes.len() - 1);
        lanes.extend([0xff, 0xff, 0x7f]);
        assert!(layout(&lanes, 300).is_err());
        // Overview size inconsistent with the block length.
        let mut bad = good.clone();
        bad[4] ^= 1;
        assert!(layout(&bad, 300).is_err());
    }

    #[test]
    fn exact_ceiling_peaks_and_empty_blocks_are_accepted() {
        // 200 frames: shipped writers store 3 peaks, an exact writer 2; an empty block stores 1.
        let mut bytes = vec![0, 0x0b, 2];
        for (start, frames, peaks) in [(0_u32, 200_u32, 2_u32), (200, 0, 1)] {
            for value in [start, frames, peaks, 100] {
                vlq(&mut bytes, value);
            }
            bytes.extend(std::iter::repeat_n(0, peaks as usize * 4));
        }
        bytes.extend([0, 1, 2, 0, 2, 3, 1]);
        // Three peakless empty blocks take four bytes each; the count bound must allow them.
        let mut empty = vec![0, 0x0b, 3];
        empty.extend([0, 0, 0, 1].repeat(3));
        empty.extend([0, 0]);
        assert!(super::layout(&empty, 0).is_ok());
        let layout = layout(&bytes, 200).unwrap();
        assert_eq!(
            layout.lanes,
            vec![vec![Region {
                at: 3,
                frames: 0..200
            }]]
        );
    }

    #[test]
    fn placement_table_after_the_audio_chunk_is_still_read() {
        let pool: Vec<u8> = (0..300_i16).flat_map(|n| (n * 50).to_le_bytes()).collect();
        let table = voyl(&[(0, 300)], &[&[(5, 1)]]);
        let mut wave = Vec::from(*b"WAVE");
        let mut chunk = |id: &[u8], body: &[u8]| {
            wave.extend(id);
            wave.extend((body.len() as u32).to_le_bytes());
            wave.extend(body);
            if body.len() % 2 == 1 {
                wave.push(0);
            }
        };
        chunk(
            b"fmt ",
            &[1, 0, 1, 0, 0x22, 0x56, 0, 0, 0x44, 0xac, 0, 0, 2, 0, 16, 0],
        );
        chunk(b"data", &pool);
        chunk(b"voyl", &table);
        let mut file = Vec::from(*b"RIFF");
        file.extend((wave.len() as u32).to_le_bytes());
        file.extend(wave);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("late-voyl.orc");
        std::fs::write(&path, file).unwrap();
        let (wave, cache) = Wave::try_orc_pool_with_cache(&path).unwrap().unwrap();
        assert_eq!(wave.samples.len(), 300);
        assert_eq!(cache, table);
        assert_eq!(layout(&cache, 300).unwrap().lanes[0][0].at, 5);
    }

    fn real_layout(var: &str) -> Option<(u32, Layout)> {
        let path = std::env::var_os(var)?;
        let (wave, voyl) = Wave::try_orc_pool_with_cache(std::path::Path::new(&path))
            .unwrap()
            .unwrap();
        Some((wave.rate, layout(&voyl, wave.samples.len() as u32).unwrap()))
    }

    #[test]
    #[ignore = "requires southrn1.orc in NU_DIGI_ORC_SOUTHERN"]
    fn southern_guitars_land_on_their_lanes() {
        let (rate, layout) = real_layout("NU_DIGI_ORC_SOUTHERN").unwrap();
        assert_eq!(rate, 22_050);
        let lanes = &layout.lanes;
        assert_eq!(lanes.len(), 3);
        assert_eq!(
            lanes[0],
            vec![Region {
                at: 24_576,
                frames: 0..1_580_090
            }]
        );
        assert_eq!(lanes[1].len(), 3);
        assert_eq!(lanes[1][0].at, 20_480);
        assert_eq!(
            lanes[2],
            vec![Region {
                at: 432_445,
                frames: 2_530_292..3_193_975
            }]
        );
        let (song, status) = Song::open_arrangement(std::path::Path::new(
            &std::env::var_os("NU_DIGI_ORC_SOUTHERN").unwrap(),
        ))
        .unwrap();
        eprintln!("{status}");
        for track in song.tracks.iter().filter(|t| t.is_orc_audio_lane()) {
            assert!(!track.clips.is_empty(), "{} has no clips", track.name());
        }
    }

    #[test]
    #[ignore = "requires demo_x.orc in NU_DIGI_ORC_DEMO"]
    fn demo_lanes_cover_the_whole_pool_once() {
        let (_, layout) = real_layout("NU_DIGI_ORC_DEMO").unwrap();
        assert_eq!(layout.lanes.len(), 4);
        let mut used: Vec<_> = layout
            .lanes
            .iter()
            .flatten()
            .map(|region| region.frames.clone())
            .collect();
        used.sort_by_key(|range| range.start);
        assert_eq!(used.first().unwrap().start, 0);
        assert!(used.windows(2).all(|pair| pair[0].end == pair[1].start));
        assert_eq!(used.last().unwrap().end, 8_641_869);
        let path = std::env::var_os("NU_DIGI_ORC_DEMO").unwrap();
        let (song, status) = Song::open_arrangement(std::path::Path::new(&path)).unwrap();
        eprintln!("{status}");
        for track in song.tracks.iter().filter(|t| !t.clips.is_empty()) {
            for clip in &track.clips {
                eprintln!(
                    "{:<14} tick {:>7} frames {}..{}",
                    track.name(),
                    clip.start,
                    clip.edit.first,
                    clip.edit.last
                );
            }
        }
    }
}
