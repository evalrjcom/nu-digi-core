use crate::harmony;
use crate::song::{Song, Tick, Track};

pub const ROLES: [(&str, u8); 3] = [("Bass", 33), ("Pad", 89), ("Arpeggio", 4)];

#[derive(Clone, Copy)]
pub struct Part {
    pub low: u8,
    pub high: u8,
    pub division: u8,
    pub swing: u8,
    pub gate: u8,
    pub velocity: u8,
}

impl Part {
    pub fn bytes(self) -> [u8; 6] {
        [
            self.low,
            self.high,
            self.division,
            self.swing,
            self.gate,
            self.velocity,
        ]
    }

    pub fn from_bytes([low, high, division, swing, gate, velocity]: [u8; 6]) -> Option<Self> {
        (low <= high
            && high <= 127
            && matches!(division, 0 | 1 | 2 | 4 | 8)
            && swing <= 50
            && (1..=100).contains(&gate)
            && (1..=127).contains(&velocity))
        .then_some(Self {
            low,
            high,
            division,
            swing,
            gate,
            velocity,
        })
    }
}

#[derive(Clone)]
pub struct Group {
    pub start: Tick,
    pub end: Tick,
    pub enabled: bool,
    pub parts: [Part; 3],
}

impl Group {
    pub fn new(start: Tick, end: Tick) -> Self {
        Self {
            start,
            end,
            enabled: true,
            parts: [
                Part::from_bytes([28, 47, 1, 0, 80, 94]).unwrap(),
                Part::from_bytes([48, 71, 0, 0, 100, 72]).unwrap(),
                Part::from_bytes([60, 83, 2, 12, 75, 86]).unwrap(),
            ],
        }
    }

    pub fn valid(&self, ppq: u16) -> bool {
        self.start < self.end
            && self.end <= i64::MAX as Tick
            && self.end - self.start <= 256 * Tick::from(ppq)
    }

    pub fn tracks(&self, song: &Song) -> Vec<Track> {
        let progression = harmony::progression(song);
        let mut channels = (0..16).filter(|&channel| {
            channel != 9 && !song.tracks.iter().any(|track| track.uses_channel(channel))
        });
        let solo = song.tracks.iter().any(|track| track.solo);
        let mut tracks = Vec::new();
        for (role, ((name, program), part)) in ROLES.into_iter().zip(self.parts).enumerate() {
            let Some(channel) = channels.next() else {
                break;
            };
            let mut track = Track::default();
            track.set_channel(channel);
            track.rename(&format!("Accompaniment {name}"));
            track.set_setting(None, program);
            track.solo = solo;
            for (index, &(at, chord)) in progression.iter().enumerate() {
                let start = at.max(self.start);
                let end = progression
                    .get(index + 1)
                    .map_or(self.end, |entry| entry.0.min(self.end));
                let Some(chord) = chord.filter(|_| start < end) else {
                    continue;
                };
                let shape = chord.pitches(0, 0);
                let keys: Vec<_> = shape
                    .into_iter()
                    .filter_map(|tone| (part.low..=part.high).find(|key| key % 12 == tone % 12))
                    .collect();
                if keys.is_empty() {
                    continue;
                }
                let step = if part.division == 0 {
                    end - start
                } else {
                    (Tick::from(song.ppq) / Tick::from(part.division)).max(1)
                };
                let mut base = start;
                let mut pulse = 0;
                while base < end {
                    let offset = if pulse % 2 == 1 {
                        step * Tick::from(part.swing) / 100
                    } else {
                        0
                    };
                    let on = base + offset;
                    if on < end {
                        let off = (on + (step * Tick::from(part.gate) / 100).max(1))
                            .min(end)
                            .min(base + step);
                        let voices = match role {
                            0 => &keys[..1],
                            1 => keys.as_slice(),
                            _ => &keys[pulse % keys.len()..][..1],
                        };
                        for &key in voices {
                            track.add_note(on, off, key, part.velocity);
                        }
                    }
                    pulse += 1;
                    base += step;
                }
            }
            tracks.push(track);
        }
        if tracks.len() == ROLES.len() {
            tracks
        } else {
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_share_chord_changes_and_preserve_their_ranges() {
        let mut song = Song::new();
        for (start, pitches) in [(0, [60, 64, 67]), (480, [62, 65, 69])] {
            for pitch in pitches {
                song.tracks[0].add_note(start, start + 480, pitch, 90);
            }
        }
        let group = Group::new(0, 960);
        let tracks = group.tracks(&song);
        assert_eq!(tracks.len(), 3);
        for (track, part) in tracks.iter().zip(group.parts) {
            let notes = track.notes();
            assert!(notes.iter().any(|n| n.start == 480 && n.key % 12 == 2));
            assert!(notes
                .iter()
                .all(|n| (part.low..=part.high).contains(&n.key)));
        }
        assert_eq!(tracks[1].notes().len(), 6);
        assert_eq!(tracks[2].notes().len(), 4);
    }
}
