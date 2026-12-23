//! Voyetra Digital Orchestrator (`.orc`) export — the inverse of `orc.rs`.
//!
//! Layout written (matches shipped files byte-for-byte in structure):
//!
//! ```text
//! RIFF <size> RMID  data <SMF bytes> [pad]
//! RIFF <size> WAVE  fmt (18 bytes, PCM mono 16-bit)  voyl <placement>  data <pool>
//! ```
//!
//! Every audio clip is rendered through its `ClipEdit` (trim, fades, gain, envelope),
//! down-mixed to mono and resampled to 44.1 kHz into one shared pool. Each audio track
//! becomes a Voyetra audio lane (setting 0x14 = 1) whose `voyl` lane plays its pool
//! blocks at their song positions. Track volume and pan become settings 0x08 / 0x09.

use crate::song::{Song, Tick};
use crate::wave::Clip;
use std::{io::Write, ops::Range, path::Path};

/// Pool sample rate. Digital Orchestrator also reads 22050 Hz, but 44.1 kHz loses nothing.
pub const POOL_RATE: u32 = 44_100;
/// Block length used by shipped files (4 s at 44.1 kHz).
const BLOCK_FRAMES: u32 = 176_400;
/// Frames per overview peak.
const PEAK_WINDOW: u32 = 100;
/// `voyl` format version seen in every known file.
const VOYL_VERSION: u8 = 0x0b;
/// MIDI VLQs in `voyl` are at most four bytes.
const VLQ_MAX: u64 = (1 << 28) - 1;
/// Voyetra's unity audio volume (see `orc::ORC_UNITY_VOLUME`).
const ORC_UNITY_VOLUME: u32 = 64;

type Result<T> = std::result::Result<T, String>;

/// What an export wrote, for the status line.
#[derive(Debug, PartialEq, Eq)]
pub struct Summary {
    pub lanes: usize,
    pub clips: usize,
    pub pool_frames: u32,
}

fn vlq(out: &mut Vec<u8>, value: u64) -> Result<()> {
    if value > VLQ_MAX {
        return Err("The song is too long for the ORC format (about 100 minutes of audio).".into());
    }
    let mut groups = [0_u8; 4];
    let mut count = 0;
    let mut rest = value;
    loop {
        groups[count] = (rest & 0x7f) as u8;
        count += 1;
        rest >>= 7;
        if rest == 0 {
            break;
        }
    }
    for index in (0..count).rev() {
        out.push(groups[index] | if index > 0 { 0x80 } else { 0 });
    }
    Ok(())
}

fn micros_frames(micros: u64) -> u64 {
    (u128::from(micros) * u128::from(POOL_RATE) / 1_000_000) as u64
}

/// Renders `clip` (at most `limit` pool frames) to mono 16-bit at `POOL_RATE`.
/// Linear-interpolation resampling; the clip's own fades/gain/envelope are baked in.
fn render(clip: &Clip, limit: u64, pool: &mut Vec<i16>) -> Result<()> {
    let wave = &clip.wave;
    let last = clip.edit.last.min(wave.samples.len() as u32);
    let first = clip.edit.first.min(last);
    if first >= last || wave.rate == 0 {
        return Ok(());
    }
    let span = u64::from(last - first);
    let step = f64::from(wave.rate) / f64::from(POOL_RATE);
    let frames = (span * u64::from(POOL_RATE))
        .div_ceil(u64::from(wave.rate))
        .min(limit);
    // Check the format limit before requesting memory for unusually slow sources.
    if frames > VLQ_MAX.saturating_sub(pool.len() as u64) {
        return Err("The audio is too long for the ORC format (about 100 minutes).".into());
    }
    pool.try_reserve(frames as usize)
        .map_err(|err| format!("Could not allocate ORC audio pool: {err}"))?;
    for n in 0..frames {
        let position = n as f64 * step;
        let index = first as usize + position as usize;
        if index >= last as usize {
            break;
        }
        let next = (index + 1).min(last as usize - 1);
        let fraction = position.fract() as f32;
        let [a_left, a_right] = wave.samples[index];
        let [b_left, b_right] = wave.samples[next];
        let a = (a_left + a_right) * 0.5;
        let b = (b_left + b_right) * 0.5;
        let value = (a + (b - a) * fraction) * clip.edit.level(position);
        // Float headroom is clipped only here, at the 16-bit boundary.
        pool.push((value.clamp(-1.0, 1.0) * 32767.0).round() as i16);
    }
    Ok(())
}

/// One lane: song tracks' clips placed in time, as pool ranges.
struct Lane {
    placed: Vec<(u64, Range<u32>)>,
}

fn build_lane(clips: &[Clip], clock: &dyn Fn(u64) -> Tick, pool: &mut Vec<i16>) -> Result<Lane> {
    let mut ordered: Vec<(u64, &Clip)> = clips
        .iter()
        .map(|clip| {
            // Use the same tick-to-time range as playback, including late clips.
            (
                micros_frames(crate::tick_time(clock, clip.start, u64::MAX)),
                clip,
            )
        })
        .collect();
    ordered.sort_by_key(|&(at, _)| at);
    let mut placed = Vec::with_capacity(ordered.len());
    for (index, &(at, clip)) in ordered.iter().enumerate() {
        // A lane plays one block at a time: an overlapped clip ends where the next starts.
        let limit = ordered
            .get(index + 1)
            .map_or(u64::MAX, |&(next, _)| next - at);
        let start = pool.len();
        render(clip, limit, pool)?;
        if pool.len() > start {
            placed.push((at, start as u32..pool.len() as u32));
        }
    }
    Ok(Lane { placed })
}

/// Serializes the `voyl` placement chunk for `lanes` over `pool`.
fn voyl(lanes: &[Lane], pool: &[i16]) -> Result<Vec<u8>> {
    let mut blocks: Vec<Range<u32>> = Vec::new();
    let mut lane_bytes = Vec::new();
    vlq(&mut lane_bytes, lanes.len() as u64)?;
    for lane in lanes {
        let mut pairs = Vec::new();
        let mut cursor = 0_u64;
        for (at, frames) in &lane.placed {
            let mut gap = at - cursor;
            let mut from = frames.start;
            while from < frames.end {
                let to = from.saturating_add(BLOCK_FRAMES).min(frames.end);
                blocks.push(from..to);
                pairs.push((gap, blocks.len() as u64));
                gap = 0;
                from = to;
            }
            cursor = at + u64::from(frames.end - frames.start);
        }
        vlq(&mut lane_bytes, pairs.len() as u64)?;
        for (gap, block) in pairs {
            vlq(&mut lane_bytes, gap)?;
            vlq(&mut lane_bytes, block)?;
        }
    }
    let mut out = vec![0x00, VOYL_VERSION];
    vlq(&mut out, blocks.len() as u64)?;
    for block in &blocks {
        let frames = block.end - block.start;
        let peaks = frames / PEAK_WINDOW + 1;
        vlq(&mut out, u64::from(block.start))?;
        vlq(&mut out, u64::from(frames))?;
        vlq(&mut out, u64::from(peaks))?;
        vlq(&mut out, u64::from(PEAK_WINDOW))?;
        out.reserve(peaks as usize * 4);
        for peak in 0..peaks {
            let from = (block.start + peak * PEAK_WINDOW).min(block.end) as usize;
            let to = (block.start + (peak + 1) * PEAK_WINDOW).min(block.end) as usize;
            let window = &pool[from..to];
            let max = window.iter().copied().max().unwrap_or(0);
            let min = window.iter().copied().min().unwrap_or(0);
            out.extend_from_slice(&max.to_be_bytes());
            out.extend_from_slice(&min.to_be_bytes());
        }
    }
    out.push(0x00);
    out.extend_from_slice(&lane_bytes);
    Ok(out)
}

fn chunk(out: &mut Vec<u8>, id: &[u8; 4], body: &[u8]) -> Result<()> {
    let size = u32::try_from(body.len()).map_err(|_| "An ORC chunk exceeds 4 GiB.".to_string())?;
    out.extend_from_slice(id);
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(body);
    if body.len() % 2 == 1 {
        out.push(0); // RIFF word alignment
    }
    Ok(())
}

fn riff(form: &[u8; 4], body: &[u8]) -> Result<Vec<u8>> {
    let mut inner = Vec::with_capacity(body.len() + 4);
    inner.extend_from_slice(form);
    inner.extend_from_slice(body);
    let mut out = Vec::with_capacity(inner.len() + 8);
    chunk(&mut out, b"RIFF", &inner)?;
    Ok(out)
}

/// Builds the complete `.orc` file for `song`.
pub fn encode(song: &Song) -> Result<(Vec<u8>, Summary)> {
    let mut out_song = song.clone();
    out_song.accompaniment = None;
    out_song.orc_conductor();
    let clock = out_song.tempo_clock();
    let mut pool: Vec<i16> = Vec::new();
    let mut lanes = Vec::new();
    let mut lane_tracks = Vec::new(); // (track index, volume, pan)
    let mut extra = Vec::new(); // MIDI tracks' audio, moved to new lane tracks
    for (index, track) in out_song.tracks.iter().enumerate() {
        let [_, _, gain, pan] = track.bus.get();
        let mix = (
            (u32::from(gain) * ORC_UNITY_VOLUME / 100).min(127) as u8,
            pan.min(127),
        );
        if index > 0 && !track.has_midi() && (track.is_audio() || track.is_orc_audio_lane()) {
            lanes.push(build_lane(&track.clips, &clock, &mut pool)?);
            lane_tracks.push((index, mix));
        } else if track.is_audio() {
            // Digital Orchestrator lanes hold no notes, so the audio gets a track of its own.
            extra.push((format!("{} audio", track.name()), track.clips.clone(), mix));
        }
    }
    for (name, clips, mix) in extra {
        lanes.push(build_lane(&clips, &clock, &mut pool)?);
        let mut track = crate::song::Track::default();
        track.rename(&name);
        out_song.tracks.push(track);
        lane_tracks.push((out_song.tracks.len() - 1, mix));
    }
    let lane_set: std::collections::HashSet<usize> =
        lane_tracks.iter().map(|&(index, _)| index).collect();
    for (index, track) in out_song.tracks.iter_mut().enumerate().skip(1) {
        // Settings are inserted at the front, so write them last-to-first.
        if let Some(&(_, (volume, pan))) = lane_tracks.iter().find(|(i, _)| *i == index) {
            track.set_orc_setting(0x09, &[pan]);
            track.set_orc_setting(0x08, &[volume]);
        } else if track.has_midi() {
            let program = track.setting(None);
            track.set_orc_setting(0x07, &[program.min(127)]);
        }
        track.set_orc_setting(0x02, &[0, 0]);
        // Only real lanes keep the audio flag; a stale flag would shift lane mapping.
        track.set_orc_setting(0x14, &[u8::from(lane_set.contains(&index))]);
        let id = u16::try_from(index - 1).map_err(|_| "Too many tracks for ORC.".to_string())?;
        track.set_orc_setting(0x01, &id.to_be_bytes());
        track.clips.clear();
    }
    out_song.tracks[0].clips.clear();

    let midi = out_song
        .encode_project_midi()
        .map_err(|error| format!("MIDI encoding failed: {error}"))?;
    let mut rmid_body = Vec::with_capacity(midi.len() + 9);
    chunk(&mut rmid_body, b"data", &midi)?;

    let mut fmt = Vec::with_capacity(18);
    fmt.extend_from_slice(&1_u16.to_le_bytes()); // PCM
    fmt.extend_from_slice(&1_u16.to_le_bytes()); // mono
    fmt.extend_from_slice(&POOL_RATE.to_le_bytes());
    fmt.extend_from_slice(&(POOL_RATE * 2).to_le_bytes());
    fmt.extend_from_slice(&2_u16.to_le_bytes());
    fmt.extend_from_slice(&16_u16.to_le_bytes());
    fmt.extend_from_slice(&0_u16.to_le_bytes()); // cbSize, as in shipped files
    let placement = voyl(&lanes, &pool)?;
    let mut data = Vec::with_capacity(pool.len() * 2);
    for sample in &pool {
        data.extend_from_slice(&sample.to_le_bytes());
    }
    let mut wave_body = Vec::with_capacity(data.len() + placement.len() + 64);
    chunk(&mut wave_body, b"fmt ", &fmt)?;
    chunk(&mut wave_body, b"voyl", &placement)?;
    chunk(&mut wave_body, b"data", &data)?;

    let mut file = riff(b"RMID", &rmid_body)?;
    file.extend_from_slice(&riff(b"WAVE", &wave_body)?);
    let summary = Summary {
        lanes: lanes.len(),
        clips: lanes.iter().map(|lane| lane.placed.len()).sum(),
        pool_frames: pool.len() as u32,
    };
    Ok((file, summary))
}

/// Writes `song` to `path` atomically; an existing file survives a failed export.
pub fn export(song: &Song, path: &Path) -> Result<Summary> {
    let (bytes, summary) = encode(song)?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let io = |error: std::io::Error| format!("Could not write {}: {error}", path.display());
    let mut file = crate::song::new_temp(parent).map_err(io)?;
    file.write_all(&bytes).map_err(io)?;
    // FIX: shared atomic save keeps normal file permissions (was owner-only).
    crate::song::persist(file, path)
        .map_err(|error| format!("Could not write {}: {error}", path.display()))?;
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wave::{ClipEdit, Wave};
    use std::sync::Arc;

    fn tone(rate: u32, frames: usize) -> Arc<Wave> {
        let samples = (0..frames)
            .map(|n| {
                let value = ((n % 200) as f32 / 200.0) - 0.5;
                [value, value]
            })
            .collect();
        Arc::new(Wave {
            path: "tone.wav".into(),
            rate,
            samples,
            peaks: Vec::new(),
        })
    }

    fn reopen(song: &Song) -> (Song, String, Summary) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("export.orc");
        let summary = export(song, &path).unwrap();
        let (song, status) = Song::open_arrangement(&path).unwrap();
        (song, status, summary)
    }

    #[test]
    fn vlq_round_trips_the_four_byte_limit() {
        let mut out = Vec::new();
        vlq(&mut out, 176_400).unwrap();
        assert_eq!(out, [0x8a, 0xe2, 0x10]);
        assert!(vlq(&mut Vec::new(), VLQ_MAX + 1).is_err());
    }

    #[test]
    fn exported_clips_reopen_on_their_lanes_at_their_times() {
        let mut song = Song::demo();
        song.add_track();
        let lane = song.tracks.len() - 1;
        song.tracks[lane].rename("Vox");
        let wave = tone(POOL_RATE, 200_000); // longer than one block
        song.tracks[lane].clips.push(Clip::new(960, wave.clone()));
        song.tracks[lane].clips.push(Clip::new(1920 * 4, wave));
        let (reopened, status, summary) = reopen(&song);
        assert_eq!(summary.lanes, 1, "{status}");
        assert_eq!(summary.clips, 2);
        let vox = reopened
            .tracks
            .iter()
            .find(|track| track.name() == "Vox")
            .expect("lane track");
        assert_eq!(vox.name(), "Vox");
        let starts: Vec<Tick> = vox.clips.iter().map(|clip| clip.start).collect();
        assert_eq!(starts, [960, 1920 * 4], "{status}");
        // Blocks split at 176400 frames merge back into one clip each.
        assert!(vox
            .clips
            .iter()
            .all(|clip| clip.edit.last - clip.edit.first == 200_000));
        // MIDI notes survive.
        assert!(reopened
            .tracks
            .iter()
            .any(|track| !track.notes().is_empty()));
    }

    #[test]
    fn overlaps_truncate_resampling_scales_and_midi_track_audio_moves_out() {
        let mut song = Song::demo(); // track 0 has notes: a conductor is inserted
        let slow = tone(22_050, 22_050); // one second at half the pool rate
        song.tracks[1].clips.push(Clip::new(0, slow.clone()));
        song.tracks[1].clips.push(Clip {
            start: 480, // half a second at 120 bpm: truncates the first clip
            wave: slow.clone(),
            edit: ClipEdit::full(&slow),
        });
        let (reopened, status, summary) = reopen(&song);
        assert_eq!(summary.lanes, 1, "{status}");
        assert_eq!(reopened.tracks[0].name(), "Conductor");
        assert!(!reopened.tracks[0].has_midi());
        let lane = reopened
            .tracks
            .iter()
            .find(|track| track.name() == "Bass audio")
            .expect("audio moved to its own lane");
        let lengths: Vec<u32> = lane
            .clips
            .iter()
            .map(|clip| clip.edit.last - clip.edit.first)
            .collect();
        // The truncated first clip (0.5 s) runs straight into the second (1 s, upsampled),
        // so the importer rightly merges the contiguous blocks into one 1.5 s clip.
        assert_eq!(lengths, [22_050 + 44_100], "{status}");
        assert_eq!(summary.pool_frames, 66_150);
    }

    #[test]
    fn peaks_match_shipped_block_header() {
        let pool = vec![1_i16; 250];
        let lanes = [Lane {
            placed: vec![(10, 0..250)],
        }];
        let bytes = voyl(&lanes, &pool).unwrap();
        // version, 1 block: pool 0, 250 frames, 3 peaks, window 100
        assert_eq!(&bytes[..7], &[0x00, 0x0b, 1, 0, 0x81, 0x7a, 3][..]);
        let layout = crate::orc::layout(&bytes, 250).unwrap();
        assert_eq!(layout.lanes[0][0].at, 10);
        assert_eq!(layout.lanes[0][0].frames, 0..250);
    }

    fn placements(song: &Song) -> Vec<(String, Vec<(Tick, u64)>)> {
        song.tracks
            .iter()
            .filter(|track| track.is_audio())
            .map(|track| {
                let clips = track
                    .clips
                    .iter()
                    .map(|clip| {
                        let frames = u64::from(clip.edit.last - clip.edit.first);
                        (clip.start, frames * 1000 / u64::from(clip.wave.rate))
                    })
                    .collect();
                (track.name(), clips)
            })
            .collect()
    }

    fn real_round_trip(var: &str) {
        let Ok(path) = std::env::var(var) else {
            return;
        };
        let (song, _) = Song::open_arrangement(Path::new(&path)).unwrap();
        let (reopened, status, _) = reopen(&song);
        let before = placements(&song);
        let after = placements(&reopened);
        assert_eq!(before.len(), after.len(), "{status}");
        for ((name_a, a), (name_b, b)) in before.iter().zip(&after) {
            assert_eq!(name_a, name_b);
            assert_eq!(a.len(), b.len(), "{name_a}");
            for (&(start_a, ms_a), &(start_b, ms_b)) in a.iter().zip(b) {
                assert!(
                    start_a.abs_diff(start_b) <= 1,
                    "{name_a}: {start_a} vs {start_b}"
                );
                assert!(ms_a.abs_diff(ms_b) <= 1, "{name_a}: {ms_a} ms vs {ms_b} ms");
            }
        }
        let notes = |song: &Song| song.tracks.iter().map(|t| t.notes().len()).sum::<usize>();
        assert_eq!(notes(&song), notes(&reopened));
    }

    #[test]
    #[ignore = "requires southrn1.orc in NU_DIGI_ORC_SOUTHERN"]
    fn southern_round_trips_through_export() {
        real_round_trip("NU_DIGI_ORC_SOUTHERN");
    }

    #[test]
    #[ignore = "requires demo_x.orc in NU_DIGI_ORC_DEMO"]
    fn demo_round_trips_through_export() {
        real_round_trip("NU_DIGI_ORC_DEMO");
    }
}
