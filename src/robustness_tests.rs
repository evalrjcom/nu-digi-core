//! Deterministic mutation tests: malformed project, MIDI, ORC and WAV files must be
//! rejected with an error, never a panic (a panic in the GUI loses unsaved work).

use crate::song::Song;
use std::path::Path;

/// xorshift64: a fixed seed keeps every CI run identical and failures reproducible.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// Flips, overwrites, inserts, truncates, or plants a huge little-endian length.
fn mutate(rng: &mut Rng, base: &[u8]) -> Vec<u8> {
    let mut bytes = base.to_vec();
    for _ in 0..1 + rng.below(6) {
        match rng.below(5) {
            0 if !bytes.is_empty() => {
                let i = rng.below(bytes.len());
                bytes[i] = rng.next() as u8;
            }
            1 if !bytes.is_empty() => {
                let i = rng.below(bytes.len());
                bytes[i] ^= 1 << rng.below(8);
            }
            2 => bytes.truncate(rng.below(bytes.len() + 1)),
            3 if bytes.len() > 4 => {
                let i = rng.below(bytes.len() - 4);
                bytes[i..i + 4].copy_from_slice(&[0xff, 0xff, 0xff, 0x7f]);
            }
            _ => {
                let i = rng.below(bytes.len() + 1);
                bytes.insert(i, rng.next() as u8);
            }
        }
    }
    bytes
}

/// Writes `cases` mutants of `base` to `path` and opens each; reports any panic.
fn survive(seed: u64, base: &[u8], path: &Path, cases: usize, open: impl Fn(&Path)) {
    let mut rng = Rng(seed);
    for case in 0..cases {
        let bytes = mutate(&mut rng, base);
        std::fs::write(path, &bytes).unwrap();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| open(path)));
        assert!(
            outcome.is_ok(),
            "{} mutant {case} (seed {seed}) panicked; bytes: {bytes:02x?}",
            path.display()
        );
    }
}

fn sample_wav(path: &Path) {
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 8000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec).unwrap();
    for i in 0..400_i16 {
        writer.write_sample(i * 50).unwrap();
    }
    writer.finalize().unwrap();
}

#[test]
fn malformed_files_are_errors_not_panics() {
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("a.wav");
    sample_wav(&wav);
    let wav_bytes = std::fs::read(&wav).unwrap();

    let mut song = Song::demo();
    song.tracks[0].clips.push(crate::wave::Clip::new(
        0,
        crate::wave::Wave::open(&wav).unwrap(),
    ));
    let project = dir.path().join("p.nds");
    crate::project::save(&song, &project).unwrap();
    let project_bytes = std::fs::read(&project).unwrap();
    let (orc, _) = crate::orc_export::encode(&song).unwrap();
    let midi = Song::demo().encode().unwrap();

    // Each opener also exercises what the UI does next with a loaded song.
    survive(1, &midi, &dir.path().join("m.mid"), 600, |path| {
        if let Ok((song, _)) = Song::open_arrangement(path) {
            let _ = song.timeline();
            let _ = crate::harmony::progression(&song);
            let _ = song.encode();
        }
    });
    survive(2, &wav_bytes, &dir.path().join("w.wav"), 600, |path| {
        let _ = crate::wave::Wave::open(path);
    });
    // Next to a.wav, so mutants that keep the reference also load real media.
    survive(3, &project_bytes, &dir.path().join("m.nds"), 600, |path| {
        if let Ok(song) = crate::project::open(path) {
            let _ = song.timeline();
            let _ = crate::orc_export::encode(&song);
        }
    });
    survive(4, &orc, &dir.path().join("m.orc"), 600, |path| {
        if let Ok((song, _)) = Song::open_arrangement(path) {
            let _ = song.timeline();
        }
    });
}

#[test]
fn tempo_display_fits_the_toolbar_field() {
    assert_eq!(crate::bpm_text(120.0), "120");
    assert_eq!(crate::bpm_text(97.5), "97.5");
    assert_eq!(crate::bpm_text(60_000_000.0 / 450_000.0), "133.333");
    assert_eq!(crate::bpm_text(120.000_000_000_1), "120");
}

/// Prints undo snapshot cost (`cargo test --release undo_snapshot -- --ignored --nocapture`).
#[test]
#[ignore = "benchmark"]
fn undo_snapshot_cost() {
    let mut song = Song::demo();
    for t in 0..16 {
        if song.tracks.len() <= t {
            song.add_track();
        }
        for i in 0..4000_u64 {
            song.tracks[t].add_note(i * 120, i * 120 + 100, 40 + ((i * 7) % 40) as u8, 90);
        }
    }
    let start = std::time::Instant::now();
    let mut undo = Vec::new();
    for i in 0..32_u64 {
        undo.push(song.clone());
        song.tracks[(i % 16) as usize].add_note(i, i + 10, 60, 90); // One edited track per step.
    }
    eprintln!("BENCH 32 undo steps: {:?}", start.elapsed());
}

/// Delayed mouse events must not address a removed row or a non-existent column.
#[test]
fn stale_track_cells_are_ignored() {
    let count = 3;
    assert!(crate::valid_track_cell(2, 9, count));
    assert!(!crate::valid_track_cell(2, 10, count));
    assert!(!crate::valid_track_cell(3, 0, count));
    assert!(!crate::valid_track_cell(2, 3, count - 1));
    assert!(!crate::valid_track_cell(0, 0, 0));
    assert!(!crate::valid_track_cell(usize::MAX, usize::MAX, count));
}
