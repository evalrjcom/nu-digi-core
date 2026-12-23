use midly::{
    num::{u15, u24, u28, u4, u7},
    Format, Header, MetaMessage, MidiMessage, PitchBend, Smf, Timing, TrackEvent, TrackEventKind,
};
use std::{
    collections::{HashMap, VecDeque},
    fs, io,
    path::Path,
};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub type Tick = u64;
const MAX_DELTA: Tick = 0x0fff_ffff;

#[derive(Clone, PartialEq)]
enum Event {
    Midi(u8, MidiMessage),
    Meta(MetaMessage<'static>),
    Text(u8, Vec<u8>),
    SysEx(Vec<u8>),
    Escape(Vec<u8>),
}
impl Event {
    fn from_midi(kind: TrackEventKind<'_>) -> Self {
        use MetaMessage::*;
        match kind {
            TrackEventKind::Midi { channel, message } => Self::Midi(channel.as_int(), message),
            TrackEventKind::SysEx(bytes) => Self::SysEx(bytes.to_vec()),
            TrackEventKind::Escape(bytes) => Self::Escape(bytes.to_vec()),
            TrackEventKind::Meta(meta) => match meta {
                Text(b) => Self::Text(1, b.to_vec()),
                Copyright(b) => Self::Text(2, b.to_vec()),
                TrackName(b) => Self::Text(3, b.to_vec()),
                InstrumentName(b) => Self::Text(4, b.to_vec()),
                Lyric(b) => Self::Text(5, b.to_vec()),
                Marker(b) => Self::Text(6, b.to_vec()),
                CuePoint(b) => Self::Text(7, b.to_vec()),
                ProgramName(b) => Self::Text(8, b.to_vec()),
                DeviceName(b) => Self::Text(9, b.to_vec()),
                SequencerSpecific(b) => Self::Text(0x7f, b.to_vec()),
                Unknown(id, b) => Self::Text(id, b.to_vec()),
                _ => Self::Meta(meta.to_static()),
            },
        }
    }

    fn as_midi(&self) -> TrackEventKind<'_> {
        match self {
            Self::Midi(channel, message) => TrackEventKind::Midi {
                channel: u4::from(*channel),
                message: *message,
            },
            Self::Meta(meta) => TrackEventKind::Meta(*meta),
            Self::Text(id, bytes) => TrackEventKind::Meta(MetaMessage::Unknown(*id, bytes)),
            Self::SysEx(bytes) => TrackEventKind::SysEx(bytes),
            Self::Escape(bytes) => TrackEventKind::Escape(bytes),
        }
    }
}

#[derive(Clone, Default)]
pub struct Track {
    pub clips: Vec<crate::wave::Clip>,
    pub bus: std::sync::Arc<crate::bus::Bus>,
    /// PERF: shared copy-on-write. Undo snapshots clone the song; unchanged tracks keep
    /// pointing at the same list and an edit copies only the track it touches
    /// (`Arc::make_mut`), so 32 undo steps no longer hold 32 copies of every track.
    events: std::sync::Arc<Vec<(Tick, Event)>>,
    end: Tick,
    inherited: Option<(u8, [Option<u8>; 4])>,
    pub mute: bool,
    pub solo: bool,
    pub channel: u8,
}
#[derive(Clone)]
pub struct Song {
    pub accompaniment: Option<crate::accompaniment::Group>,
    pub transposed: i32,
    pub ppq: u16,
    pub tracks: Vec<Track>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Note {
    pub on: usize,
    pub off: usize,
    pub start: Tick,
    pub end: Tick,
    pub key: u8,
    pub velocity: u8,
    pub channel: u8,
}

#[derive(Clone, Copy, Debug)]
pub struct Packet {
    pub track: usize,
    pub micros: u64,
    pub bytes: [u8; 3],
    pub len: usize,
}
pub struct Timeline {
    pub clips: Vec<crate::wave::PlaybackClip>,
    pub audio_tracks: Vec<usize>,
    pub instrument_tracks: Vec<usize>,
    pub buses: Vec<std::sync::Arc<crate::bus::Bus>>,
    pub packets: Vec<Packet>,
    pub duration: u64,
}

impl Timeline {
    pub fn wave_only(&self) -> Self {
        Self {
            audio_tracks: self.audio_tracks.clone(),
            clips: self.clips.clone(),
            instrument_tracks: Vec::new(),
            buses: self.buses.clone(),
            packets: Vec::new(),
            duration: self.duration,
        }
    }

    pub fn seek(&mut self, offset: u64) {
        // Clamp a stale cue after edits shorten the arrangement.
        let offset = offset.min(self.duration);
        if offset == 0 {
            return;
        }
        let mut notes: std::collections::BTreeMap<_, VecDeque<u8>> =
            std::collections::BTreeMap::new();
        let mut events = Vec::new();
        for mut event in self
            .packets
            .drain(..self.packets.partition_point(|p| p.micros < offset))
        {
            let [status, key, value] = event.bytes;
            let channel = usize::from(status & 15);
            match status & 0xf0 {
                0x80 | 0x90 if status & 0xf0 == 0x80 || value == 0 => {
                    if let Some(held) = notes.get_mut(&(event.track, channel, key)) {
                        held.pop_front();
                    }
                }
                0x90 => {
                    // Match the note editor's FIFO pairing for overlapping retriggers.
                    notes
                        .entry((event.track, channel, key))
                        .or_default()
                        .push_back(value);
                }
                _ => {
                    if status & 0xf0 == 0xb0 && matches!(key, 120 | 123) {
                        notes.retain(|(_, ch, _), _| *ch != channel);
                    }
                    event.micros = 0;
                    events.push(event);
                }
            }
        }
        // Pair cue-time releases FIFO, like Track::notes: a release at the cue for a
        // pre-cue attack must precede the reconstructed voices, or it would cut a
        // retrigger of the same pitch (and a note that ends at the cue must not sound).
        let boundary = self
            .packets
            .partition_point(|packet| packet.micros == offset);
        let mut at_cue = Vec::new();
        for mut packet in self.packets.drain(..boundary) {
            let [status, key, velocity] = packet.bytes;
            let released = (status & 0xf0 == 0x80 || (status & 0xf0 == 0x90 && velocity == 0))
                && notes
                    .get_mut(&(packet.track, usize::from(status & 15), key))
                    .and_then(VecDeque::pop_front)
                    .is_some();
            packet.micros = 0;
            if released {
                events.push(packet);
            } else {
                at_cue.push(packet);
            }
        }
        for ((track, channel, key), held) in notes {
            for velocity in held {
                events.push(Packet {
                    track,
                    micros: 0,
                    bytes: [0x90 | channel as u8, key, velocity],
                    len: 3,
                });
            }
        }
        events.append(&mut at_cue);
        for event in &mut self.packets {
            event.micros -= offset;
        }
        events.append(&mut self.packets);
        self.packets = events;
        for clip in &mut self.clips {
            clip.micros -= i128::from(offset);
        }
        self.duration -= offset;
    }
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

const INITIAL_SETTINGS: [Option<u8>; 4] = [None, Some(0), Some(7), Some(10)];

fn setting_value(message: MidiMessage, cc: Option<u8>) -> Option<u8> {
    match message {
        MidiMessage::ProgramChange { program } if cc.is_none() => Some(program.as_int()),
        MidiMessage::Controller { controller, value } if cc == Some(controller.as_int()) => {
            Some(value.as_int())
        }
        _ => None,
    }
}

/// Temporary file for an atomic save. FIX: `NamedTempFile` defaults to mode 0600, so
/// every saved song, project and WAV became owner-only; follow the umask instead.
pub(crate) fn new_temp(parent: &Path) -> std::io::Result<tempfile::NamedTempFile> {
    let builder = tempfile::Builder::new();
    // Rebound only on Unix, so other platforms have no unused `mut`.
    #[cfg(unix)]
    let builder = {
        let mut builder = builder;
        builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o666));
        builder
    };
    builder.tempfile_in(parent)
}

/// Flushes `file` and atomically renames it over `path`, keeping an existing file's
/// permissions. The flush prevents a power loss from leaving an empty file.
pub(crate) fn persist(file: tempfile::NamedTempFile, path: &Path) -> Result<()> {
    #[cfg(unix)]
    if let Ok(existing) = std::fs::metadata(path) {
        file.as_file().set_permissions(existing.permissions())?;
    }
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

/// Unshares copy-on-write data before an edit (see `Track::events`). A free function
/// borrows only the field, so the track's other fields stay usable in the same expression.
fn cow<T: Clone>(shared: &mut std::sync::Arc<T>) -> &mut T {
    std::sync::Arc::make_mut(shared)
}

impl Track {
    pub fn is_audio(&self) -> bool {
        !self.clips.is_empty()
    }

    pub fn set_end(&mut self, tick: Tick) {
        // A conductor track can carry the planned duration past the last sounding note.
        self.end = self.end.max(tick);
    }

    pub fn name(&self) -> String {
        self.events
            .iter()
            .find_map(|(_, event)| match event {
                Event::Text(3, bytes) => {
                    Some(String::from_utf8_lossy(bytes).replace(['\r', '\n', '\t'], " "))
                }
                _ => None,
            })
            .unwrap_or_else(|| "Untitled".into())
    }

    pub fn rename(&mut self, name: &str) {
        cow(&mut self.events).retain(|(_, event)| !matches!(event, Event::Text(3, _)));
        cow(&mut self.events).insert(0, (0, Event::Text(3, name.as_bytes().to_vec())));
    }

    pub fn notes(&self) -> Vec<Note> {
        let mut indexes: Vec<_> = (0..self.events.len()).collect();
        indexes.sort_by_key(|&index| self.events[index].0);
        let mut active: HashMap<(u8, u8), VecDeque<(usize, u8)>> = HashMap::new();
        let mut notes = Vec::new();
        for index in indexes {
            let (tick, Event::Midi(channel, message)) = self.events[index] else {
                continue;
            };
            let (key, velocity) = match message {
                MidiMessage::NoteOn { key, vel } => (key.as_int(), vel.as_int()),
                MidiMessage::NoteOff { key, .. } => (key.as_int(), 0),
                _ => continue,
            };
            if velocity > 0 {
                active
                    .entry((channel, key))
                    .or_default()
                    .push_back((index, velocity));
            } else if let Some((on, velocity)) = active
                .get_mut(&(channel, key))
                .and_then(VecDeque::pop_front)
            {
                notes.push(Note {
                    on,
                    off: index,
                    start: self.events[on].0,
                    end: tick,
                    key,
                    velocity,
                    channel,
                });
            }
        }
        notes
    }

    pub fn add_note(&mut self, start: Tick, end: Tick, key: u8, velocity: u8) -> Note {
        let note = Note {
            on: self.events.len(),
            off: self.events.len() + 1,
            start,
            end,
            key,
            velocity,
            channel: self.channel,
        };
        cow(&mut self.events).push((
            start,
            Event::Midi(
                self.channel,
                MidiMessage::NoteOn {
                    key: key.into(),
                    vel: velocity.into(),
                },
            ),
        ));
        cow(&mut self.events).push((
            end,
            Event::Midi(
                self.channel,
                MidiMessage::NoteOff {
                    key: key.into(),
                    vel: 0.into(),
                },
            ),
        ));
        note
    }

    /// Moving or pasting can put a new attack before the previous release at the
    /// same tick; a note-off there would cut the new attack, so swap the two events.
    pub fn order_retriggers(&mut self, edited: &mut [Note]) {
        let notes = self.notes();
        let releases: HashMap<_, _> = notes
            .iter()
            .filter(|n| n.start < n.end)
            .map(|n| ((n.end, n.channel, n.key), n.off))
            .collect();
        let edited_events: std::collections::HashSet<_> =
            edited.iter().flat_map(|note| [note.on, note.off]).collect();
        let mut moved = HashMap::new();
        for note in notes {
            if let Some(&off) = releases.get(&(note.start, note.channel, note.key)) {
                if note.on < off
                    && !moved.contains_key(&off)
                    && (edited_events.contains(&off) || edited_events.contains(&note.on))
                {
                    cow(&mut self.events).swap(note.on, off);
                    moved.insert(note.on, off);
                    moved.insert(off, note.on);
                }
            }
        }
        for note in edited {
            note.on = moved.get(&note.on).copied().unwrap_or(note.on);
            note.off = moved.get(&note.off).copied().unwrap_or(note.off);
        }
    }

    /// Controller values drawn in the piano-roll automation lane (track channel only).
    pub fn controller_points(&self, cc: u8) -> impl Iterator<Item = (Tick, u8)> + '_ {
        self.events
            .iter()
            .filter_map(move |(tick, event)| match event {
                Event::Midi(channel, MidiMessage::Controller { controller, value })
                    if *channel == self.channel && controller.as_int() == cc =>
                {
                    Some((*tick, value.as_int()))
                }
                _ => None,
            })
    }

    /// Replace the controller values at the painted ticks. Painted events go first
    /// so that, after the stable tick sort, automation precedes a same-tick attack.
    pub fn paint_controller(&mut self, cc: u8, points: &[(Tick, u8)], step: Tick) {
        // FIX: replace everything the stroke covers, not only the painted ticks;
        // denser recorded automation between grid points survived and fought the curve.
        let (Some(first), Some(last)) = (
            points.iter().map(|p| p.0).min(),
            points.iter().map(|p| p.0).max(),
        ) else {
            return;
        };
        let covered = first..=last.saturating_add(step.saturating_sub(1));
        let channel = self.channel;
        cow(&mut self.events).retain(|(tick, event)| {
            !matches!(
                event,
                Event::Midi(ch, MidiMessage::Controller { controller, .. })
                    if *ch == channel && controller.as_int() == cc && covered.contains(tick)
            )
        });
        let mut painted: Vec<_> = points
            .iter()
            .map(|&(tick, value)| {
                (
                    tick,
                    Event::Midi(
                        channel,
                        MidiMessage::Controller {
                            controller: cc.min(127).into(),
                            value: value.min(127).into(),
                        },
                    ),
                )
            })
            .collect();
        painted.append(cow(&mut self.events));
        self.events = painted.into();
        // Keep events in tick order; other editors rely on it (stable, so ties keep order).
        cow(&mut self.events).sort_by_key(|&(tick, _)| tick);
    }

    pub fn change_note(&mut self, note: Note) {
        cow(&mut self.events)[note.on] = (
            note.start,
            Event::Midi(
                note.channel,
                MidiMessage::NoteOn {
                    key: note.key.into(),
                    vel: note.velocity.into(),
                },
            ),
        );
        let release = match self.events[note.off].1 {
            Event::Midi(_, MidiMessage::NoteOff { vel, .. }) => vel,
            _ => 0.into(),
        };
        cow(&mut self.events)[note.off] = (
            note.end,
            Event::Midi(
                note.channel,
                MidiMessage::NoteOff {
                    key: note.key.into(),
                    vel: release,
                },
            ),
        );
    }

    pub fn delete_notes(&mut self, notes: &[Note]) {
        let events: std::collections::HashSet<_> =
            notes.iter().flat_map(|note| [note.on, note.off]).collect();
        let mut index = 0;
        cow(&mut self.events).retain(|_| {
            let keep = !events.contains(&index);
            index += 1;
            keep
        });
    }

    /// Punch-in: removes notes that start inside `range` and cuts notes still sounding
    /// at its start, so a punched take replaces exactly that stretch of the part.
    pub fn clear_notes_in(&mut self, range: std::ops::Range<Tick>) {
        let notes = self.notes();
        let mut removed = Vec::new();
        for note in notes {
            if range.contains(&note.start) {
                removed.push(note);
            } else if note.start < range.start && note.end > range.start {
                cow(&mut self.events)[note.off].0 = range.start;
            }
        }
        // Indexes stay valid until the delete; the stable sort then restores tick order.
        self.delete_notes(&removed);
        cow(&mut self.events).sort_by_key(|&(tick, _)| tick);
    }

    pub fn clear_end(&mut self) {
        self.end = 0;
    }

    pub fn clear_midi(&mut self) {
        cow(&mut self.events).retain(|(_, event)| {
            !matches!(
                event,
                Event::Midi(..) | Event::SysEx(..) | Event::Escape(..)
            )
        });
    }

    pub fn uses_channel(&self, channel: u8) -> bool {
        self.events
            .iter()
            .any(|(_, event)| matches!(event, Event::Midi(ch, _) if *ch == channel))
    }

    pub fn set_channel(&mut self, channel: u8) {
        for (_, event) in cow(&mut self.events).iter_mut() {
            if let Event::Midi(existing, _) = event {
                if *existing == self.channel {
                    *existing = channel;
                }
            }
        }
        self.channel = channel;
    }

    fn first_note(&self) -> Option<(Tick, usize)> {
        self.events
            .iter()
            .enumerate()
            .filter_map(|(index, (tick, event))| match event {
                Event::Midi(channel, MidiMessage::NoteOn { vel, .. })
                    if *channel == self.channel && vel.as_int() > 0 =>
                {
                    Some((*tick, index))
                }
                _ => None,
            })
            .min()
    }

    fn setting_event(&self, cc: Option<u8>) -> Option<(Tick, usize, u8)> {
        let cutoff = self.first_note();
        self.events
            .iter()
            .enumerate()
            .filter_map(|(index, (tick, event))| {
                if cutoff.is_some_and(|first| (*tick, index) >= first) {
                    return None;
                }
                let Event::Midi(channel, message) = event else {
                    return None;
                };
                if *channel != self.channel {
                    return None;
                }
                setting_value(*message, cc).map(|value| (*tick, index, value))
            })
            .max()
    }

    /// A Voyetra sequencer-specific track setting (`FF 7F 04 03 00 key value`) at tick 0.
    pub fn orc_setting(&self, key: u8) -> Option<u8> {
        self.events
            .iter()
            .rev()
            .find_map(|(tick, event)| match event {
                Event::Text(0x7f, bytes) if *tick == 0 => match bytes.as_slice() {
                    [0x03, 0x00, k, value] if *k == key => Some(*value),
                    _ => None,
                },
                _ => None,
            })
    }

    /// Replaces a Voyetra track setting at tick 0 (`FF 7F 03 00 key value…`).
    /// Settings set later are written first, so call in reverse of the desired order.
    pub fn set_orc_setting(&mut self, key: u8, value: &[u8]) {
        cow(&mut self.events).retain(|(tick, event)| {
            !(*tick == 0
                && matches!(event, Event::Text(0x7f, bytes) if bytes.starts_with(&[0x03, 0x00, key])))
        });
        let mut bytes = Vec::with_capacity(3 + value.len());
        bytes.extend_from_slice(&[0x03, 0x00, key]);
        bytes.extend_from_slice(value);
        cow(&mut self.events).insert(0, (0, Event::Text(0x7f, bytes)));
    }

    /// Digital Orchestrator marks its digital-audio lanes with setting 0x14 = 1.
    pub fn is_orc_audio_lane(&self) -> bool {
        !self.has_midi() && self.orc_setting(0x14) == Some(1)
    }

    pub fn has_midi(&self) -> bool {
        self.events
            .iter()
            .any(|(_, event)| matches!(event, Event::Midi(..)))
    }

    pub fn setting(&self, cc: Option<u8>) -> u8 {
        if self.is_audio() {
            return match cc {
                Some(7) => self.bus.get()[2],
                Some(10) => self.bus.get()[3],
                _ => 0,
            };
        }
        self.setting_event(cc)
            .map(|(_, _, value)| value)
            .or_else(|| {
                let (channel, settings) = self.inherited?;
                if channel != self.channel {
                    return None;
                }
                let index = INITIAL_SETTINGS
                    .iter()
                    .position(|candidate| *candidate == cc)?;
                settings[index]
            })
            .unwrap_or(match cc {
                Some(7) => 100,
                Some(10) => 64,
                _ => 0,
            })
    }

    pub fn set_setting(&mut self, cc: Option<u8>, value: u8) {
        let message = match cc {
            None => MidiMessage::ProgramChange {
                program: value.into(),
            },
            Some(controller) => MidiMessage::Controller {
                controller: controller.into(),
                value: value.into(),
            },
        };
        // Edit the program that actually initializes the track and leave later changes intact.
        if let Some((_, index, _)) = self.setting_event(cc) {
            cow(&mut self.events)[index].1 = Event::Midi(self.channel, message);
            return;
        }
        let (tick, index) = if cc == Some(0) {
            self.setting_event(None)
                .map(|(tick, index, _)| (tick, index))
                .or_else(|| self.first_note())
                .unwrap_or((0, 0))
        } else {
            self.first_note().unwrap_or((0, 0))
        };
        cow(&mut self.events).insert(index, (tick, Event::Midi(self.channel, message)));
    }
}

impl Song {
    pub fn new() -> Self {
        let mut song = Self {
            accompaniment: None,
            transposed: 0,
            ppq: 480,
            tracks: Vec::new(),
        };
        song.add_track();
        song.set_tempo(120.0);
        song
    }

    pub fn demo() -> Self {
        let mut song = Self::new();
        song.tracks[0].rename("Piano");
        for (index, key) in [60, 64, 67, 72, 71, 67, 64, 62, 60].into_iter().enumerate() {
            let start = index as Tick * 240;
            song.tracks[0].add_note(start, start + 220, key, 94);
        }
        song.add_track();
        let bass = &mut song.tracks[1];
        bass.rename("Bass");
        bass.set_setting(None, 32);
        for (index, key) in [48, 48, 43, 43, 48].into_iter().enumerate() {
            let start = index as Tick * 480;
            bass.add_note(start, start + 420, key, 86);
        }
        song
    }

    pub fn add_track(&mut self) {
        let index = self.tracks.len();
        let mut track = Track {
            channel: (0..16)
                .filter(|&channel| channel != 9)
                .find(|channel| self.tracks.iter().all(|track| track.channel != *channel))
                .unwrap_or(0),
            ..Track::default()
        };
        track.rename(&format!("Track {}", index + 1));
        self.tracks.push(track);
    }

    pub fn add_recording(
        &mut self,
        duration: u64,
        events: Vec<(u64, [u8; 3])>,
        offset: u64,
        target: Option<usize>,
    ) -> usize {
        let index = target.unwrap_or(self.tracks.len());
        let mut track = Track::default();
        track.rename(&format!("Take {}", index + 1));
        track.channel = events[0].1[0] & 15;
        let mut active = [[0_u32; 128]; 16];
        let clock = self.tempo_clock();
        for (micros, [status, a, b]) in events {
            let channel = target.map_or(status & 15, |index| self.tracks[index].channel);
            let a = u7::from(a);
            let b = u7::from(b);
            let count = &mut active[usize::from(channel)][usize::from(a.as_int())];
            let message = match status & 0xf0 {
                0x80 => {
                    *count = count.saturating_sub(1);
                    MidiMessage::NoteOff { key: a, vel: b }
                }
                0x90 => {
                    *count = if b.as_int() > 0 {
                        count.saturating_add(1)
                    } else {
                        count.saturating_sub(1)
                    };
                    MidiMessage::NoteOn { key: a, vel: b }
                }
                0xa0 => MidiMessage::Aftertouch { key: a, vel: b },
                0xb0 => MidiMessage::Controller {
                    controller: a,
                    value: b,
                },
                0xc0 => MidiMessage::ProgramChange { program: a },
                0xd0 => MidiMessage::ChannelAftertouch { vel: a },
                0xe0 => MidiMessage::PitchBend {
                    bend: PitchBend(midly::num::u14::from(
                        (u16::from(b.as_int()) << 7) | u16::from(a.as_int()),
                    )),
                },
                _ => continue,
            };
            track.end = clock(offset.saturating_add(micros));
            cow(&mut track.events).push((track.end, Event::Midi(channel, message)));
        }
        track.end = (track.end + 1).max(clock(offset.saturating_add(duration)));
        // Finish held keys and pedals even when the input is unplugged mid-take.
        let mut used = [false; 16];
        for (_, event) in track.events.iter() {
            if let Event::Midi(channel, _) = event {
                used[usize::from(*channel)] = true;
            }
        }
        for (channel, keys) in active
            .iter()
            .enumerate()
            .filter(|(channel, _)| used[*channel])
        {
            for (key, count) in keys.iter().enumerate() {
                for _ in 0..*count {
                    cow(&mut track.events).push((
                        track.end,
                        Event::Midi(
                            channel as u8,
                            MidiMessage::NoteOff {
                                key: (key as u8).into(),
                                vel: 0.into(),
                            },
                        ),
                    ));
                }
            }
            cow(&mut track.events).push((
                track.end,
                Event::Midi(
                    channel as u8,
                    MidiMessage::Controller {
                        controller: 64.into(),
                        value: 0.into(),
                    },
                ),
            ));
        }
        if let Some(target) = target {
            let existing = &mut self.tracks[target];
            existing.end = existing.end.max(track.end);
            cow(&mut existing.events).extend(
                // Unwraps without copying when this take holds the only reference.
                std::sync::Arc::unwrap_or_clone(track.events)
                    .into_iter()
                    .filter(|(_, event)| matches!(event, Event::Midi(..))),
            );
        } else {
            self.tracks.push(track);
        }
        index
    }

    pub fn beat_micros_at(&self, position: Tick) -> u64 {
        self.tracks
            .iter()
            .flat_map(|track| track.events.iter())
            .filter_map(|(tick, event)| match event {
                Event::Meta(MetaMessage::Tempo(value))
                    if *tick <= position && value.as_int() != 0 =>
                {
                    Some((*tick, u64::from(value.as_int())))
                }
                _ => None,
            })
            .max_by_key(|entry| entry.0)
            .map_or(500_000, |entry| entry.1)
    }

    pub fn snap_audio(&self, tick: Tick, bar: bool) -> Tick {
        let mut meter = (0, 4, 2);
        let mut next = Tick::MAX;
        for (position, event) in self.tracks.iter().flat_map(|track| track.events.iter()) {
            if let Event::Meta(MetaMessage::TimeSignature(count, denominator, ..)) = event {
                if *count == 0 {
                    continue;
                }
                if *position <= tick && *position >= meter.0 {
                    meter = (*position, *count, *denominator);
                } else if *position > tick {
                    next = next.min(*position);
                }
            }
        }
        let (origin, count, denominator) = meter;
        let units = if bar { u64::from(count) } else { 1 };
        let step = (4 * u64::from(self.ppq) * units)
            .checked_shr(u32::from(denominator))
            .unwrap_or(0)
            .max(1);
        let floor = tick - (tick - origin) % step;
        let ceiling = floor.saturating_add(step).min(next);
        if tick - floor < ceiling - tick {
            floor
        } else {
            ceiling
        }
    }

    pub fn end_tick(&self) -> Tick {
        let midi_end = self
            .tracks
            .iter()
            .map(|track| {
                track
                    .events
                    .iter()
                    .map(|(tick, _)| *tick)
                    .max()
                    .unwrap_or(0)
                    .max(track.end)
            })
            .max()
            .unwrap_or(0);
        let clock = self.tempo_clock();
        self.tracks
            .iter()
            .flat_map(|track| &track.clips)
            .map(|clip| {
                let end =
                    super::tick_time(&clock, clip.start, u64::MAX).saturating_add(clip.length());
                clock(end).saturating_add(1)
            })
            .fold(midi_end, Tick::max)
    }

    /// True when chord and key analysis of `other` would equal this song's: same
    /// events, timing and track flags. PERF: lets the UI skip re-analysing on refreshes
    /// that did not edit the music (selection, view and transport changes).
    pub fn same_music(&self, other: &Song) -> bool {
        self.ppq == other.ppq
            && self.tracks.len() == other.tracks.len()
            && self.tracks.iter().zip(&other.tracks).all(|(a, b)| {
                a.mute == b.mute
                    && a.solo == b.solo
                    && a.channel == b.channel
                    // PERF: shared (copy-on-write) lists are equal without a scan.
                    && (std::sync::Arc::ptr_eq(&a.events, &b.events) || a.events == b.events)
            })
    }

    pub fn key_map(&self) -> Vec<(Tick, (i8, bool))> {
        let mut keys: Vec<_> = self
            .tracks
            .iter()
            .flat_map(|track| track.events.iter())
            .filter_map(|(tick, event)| match event {
                Event::Meta(MetaMessage::KeySignature(n, minor)) => Some((*tick, (*n, *minor))),
                _ => None,
            })
            .collect();
        keys.sort_by_key(|entry| entry.0);
        keys
    }

    pub fn set_key(&mut self, tick: Tick, key: (i8, bool)) {
        for track in &mut self.tracks {
            cow(&mut track.events).retain(|(at, event)| {
                *at != tick || !matches!(event, Event::Meta(MetaMessage::KeySignature(..)))
            });
        }
        cow(&mut self.tracks[0].events)
            .push((tick, Event::Meta(MetaMessage::KeySignature(key.0, key.1))));
    }

    pub fn transpose(&mut self, semitones: i8) -> Result<()> {
        let pitch = |key: u7| i16::from(key.as_int()) + i16::from(semitones);
        for (_, event) in self.tracks.iter().flat_map(|track| track.events.iter()) {
            if let Event::Midi(
                channel,
                MidiMessage::NoteOn { key, .. }
                | MidiMessage::NoteOff { key, .. }
                | MidiMessage::Aftertouch { key, .. },
            ) = event
            {
                if *channel != 9 && !(0..=127).contains(&pitch(*key)) {
                    return Err(invalid(
                        "Transposition would move a note outside MIDI pitches 0–127.",
                    )
                    .into());
                }
            }
        }
        for (_, event) in self
            .tracks
            .iter_mut()
            .flat_map(|track| cow(&mut track.events).iter_mut())
        {
            match event {
                Event::Midi(
                    channel,
                    MidiMessage::NoteOn { key, .. }
                    | MidiMessage::NoteOff { key, .. }
                    | MidiMessage::Aftertouch { key, .. },
                ) if *channel != 9 => {
                    *key = (pitch(*key) as u8).into();
                }
                Event::Meta(MetaMessage::KeySignature(n, minor)) => {
                    *n = crate::harmony::transpose_key(*n, *minor, semitones);
                }
                _ => {}
            }
        }
        self.transposed = self.transposed.saturating_add(i32::from(semitones));
        Ok(())
    }

    pub fn tempo_clock(&self) -> impl Fn(u64) -> Tick + 'static {
        let mut tempos: Vec<_> = self
            .tracks
            .iter()
            .flat_map(|track| track.events.iter())
            .filter_map(|(tick, event)| match event {
                Event::Meta(MetaMessage::Tempo(value)) if value.as_int() != 0 => {
                    Some((*tick, value.as_int()))
                }
                _ => None,
            })
            .collect();
        tempos.sort_by_key(|&(tick, _)| tick);
        // Store time in microseconds multiplied by PPQ to retain fractional ticks.
        // A binary search also handles the clock jumping backwards when playback loops.
        let mut segments = vec![(0_u128, 0_u64, 500_000_u32)];
        for (tick, tempo) in tempos {
            let &(time, previous_tick, previous_tempo) = segments.last().unwrap();
            let time = time + u128::from(tick - previous_tick) * u128::from(previous_tempo);
            segments.push((time, tick, tempo));
        }
        let ppq = u128::from(self.ppq);
        move |micros| {
            let target = u128::from(micros) * ppq;
            let index = segments.partition_point(|&(time, _, _)| time <= target) - 1;
            let (time, tick, tempo) = segments[index];
            // Saturate extreme transport times instead of wrapping back into the song.
            (u128::from(tick) + (target - time) / u128::from(tempo)).min(u128::from(Tick::MAX))
                as Tick
        }
    }

    /// Makes track 0 a note-free conductor, as Digital Orchestrator expects, and gives it
    /// the conductor settings every known ORC carries. Used on an export copy only.
    pub fn orc_conductor(&mut self) {
        if self.tracks.first().is_none_or(Track::has_midi) {
            let mut conductor = Track::default();
            if let Some(first) = self.tracks.first_mut() {
                // Timing meta moves to the conductor; notes, ports and names stay put.
                let (timing, rest): (Vec<_>, Vec<_>) =
                    std::sync::Arc::unwrap_or_clone(std::mem::take(&mut first.events))
                        .into_iter()
                        .partition(|(_, event)| {
                            matches!(
                                event,
                                Event::Meta(
                                    MetaMessage::Tempo(_)
                                        | MetaMessage::TimeSignature(..)
                                        | MetaMessage::KeySignature(..)
                                        | MetaMessage::SmpteOffset(_)
                                )
                            )
                        });
                first.events = rest.into();
                conductor.events = timing.into();
                conductor.end = conductor.events.last().map_or(0, |&(tick, _)| tick);
            }
            conductor.rename("Conductor");
            self.tracks.insert(0, conductor);
        }
        let conductor = &mut self.tracks[0];
        // Reverse order: each setting is inserted at the front.
        for (key, value) in [
            (0x0d, &[0x5d][..]),
            (0x0c, &[0x5b]),
            (0x1d, &[0, 0]),
            (0x06, &[6]),
        ] {
            let present = conductor.events.iter().any(|(tick, event)| {
                *tick == 0
                    && matches!(event, Event::Text(0x7f, bytes) if bytes.starts_with(&[0x03, 0x00, key]))
            });
            if !present {
                conductor.set_orc_setting(key, value);
            }
        }
    }

    pub fn remove_track(&mut self, index: usize) {
        let mut removed = self.tracks.remove(index);
        if self.tracks.is_empty() {
            self.add_track();
        }
        cow(&mut removed.events).retain(|(_, event)| {
            matches!(
                event,
                Event::Meta(
                    MetaMessage::Tempo(_)
                        | MetaMessage::TimeSignature(..)
                        | MetaMessage::KeySignature(..)
                )
            )
        });
        cow(&mut self.tracks[0].events).extend(removed.events.iter().cloned());
    }

    pub fn bpm(&self) -> f64 {
        let tempo = self
            .tracks
            .iter()
            .flat_map(|track| track.events.iter())
            .filter_map(|(tick, event)| match event {
                Event::Meta(MetaMessage::Tempo(tempo)) if *tick == 0 && tempo.as_int() != 0 => {
                    Some(tempo.as_int())
                }
                _ => None,
            })
            .next_back()
            .unwrap_or(500_000);
        60_000_000.0 / f64::from(tempo)
    }

    pub fn set_meter(&mut self, beats: u8) {
        cow(&mut self.tracks[0].events)
            .push((0, Event::Meta(MetaMessage::TimeSignature(beats, 2, 24, 8))));
    }

    pub fn set_tempo(&mut self, bpm: f64) {
        for track in &mut self.tracks {
            cow(&mut track.events).retain(|(tick, event)| {
                *tick != 0 || !matches!(event, Event::Meta(MetaMessage::Tempo(_)))
            });
        }
        cow(&mut self.tracks[0].events).insert(
            0,
            (
                0,
                Event::Meta(MetaMessage::Tempo(u24::from(
                    (60_000_000.0 / bpm).round() as u32
                ))),
            ),
        );
    }

    pub fn open(path: &Path) -> Result<Self> {
        Ok(Self::import(path)?.0)
    }

    pub fn import(path: &Path) -> Result<(Self, bool)> {
        let bytes = fs::read(path)?;
        let riff = bytes.starts_with(b"RIFF");
        let midi = if riff { riff_midi(&bytes)? } else { &bytes };
        let mut song = Self::decode(midi)?;
        if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("orc"))
        {
            for track in &mut song.tracks {
                // Voyetra records the zero-based GM patch as a private track setting.
                // Convert it to a local Program Change so playback, edits and saves use it.
                if track.first_note().is_none() || track.setting_event(None).is_some() {
                    continue;
                }
                let program = track
                    .events
                    .iter()
                    .rev()
                    .find_map(|(tick, event)| match event {
                        Event::Text(0x7f, bytes) if *tick == 0 => match bytes.as_slice() {
                            [0x03, 0x00, 0x07, value @ 0..=127] => Some(*value),
                            _ => None,
                        },
                        _ => None,
                    });
                if let Some(program) = program {
                    track.set_setting(None, program);
                }
            }
        }
        Ok((song, riff))
    }

    pub fn open_arrangement(path: &Path) -> Result<(Self, String)> {
        let (mut song, riff) = Self::import(path)?;
        if riff
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("orc"))
        {
            match crate::wave::Wave::try_orc_pool_with_cache(path) {
                Ok(Some((wave, cache))) => {
                    // Place the pool's clips on their Voyetra audio lanes as stored in `voyl`.
                    let status = crate::orc::arrange(&mut song, wave, &cache);
                    return Ok((song, status));
                }
                Ok(None) => {}
                Err(error) => {
                    return Ok((
                        song,
                        format!("Opened MIDI. Embedded WAV could not be decoded: {error}"),
                    ))
                }
            }
        }
        Ok((song, "MIDI opened.".into()))
    }

    pub fn into_import_tracks(self, ppq: u16) -> Result<Vec<Track>> {
        let scale = |tick: Tick| -> Result<Tick> {
            let source = u128::from(self.ppq);
            Ok(Tick::try_from(
                (u128::from(tick) * u128::from(ppq) + source / 2) / source,
            )?)
        };
        let mut tracks = self.tracks;
        for track in &mut tracks {
            let notes = track.notes();
            for (tick, _) in cow(&mut track.events).iter_mut() {
                *tick = scale(*tick)?;
            }
            track.end = scale(track.end)?;
            for note in notes {
                let start = track.events[note.on].0;
                cow(&mut track.events)[note.off].0 =
                    track.events[note.off].0.max(start.saturating_add(1));
            }
            // Imported tracks use the destination project's tempo, meter and key.
            cow(&mut track.events).retain(|(_, event)| {
                !matches!(
                    event,
                    Event::Meta(
                        MetaMessage::Tempo(_)
                            | MetaMessage::TimeSignature(..)
                            | MetaMessage::KeySignature(..)
                    )
                )
            });
        }
        tracks.retain(Track::has_midi);
        Ok(tracks)
    }

    /// Moves imported melodic tracks off MIDI channels that existing tracks already use
    /// with a different instrument (the later program change would retune both).
    /// Drums stay on channel 10. Returns how many clashes had no free channel left.
    pub fn assign_free_channels(existing: &[Track], imported: &mut [Track]) -> usize {
        let patch = |track: &Track| (track.setting(Some(0)), track.setting(None));
        let mut used: std::collections::HashMap<u8, (u8, u8)> = existing
            .iter()
            .filter(|track| !track.is_audio())
            .map(|track| (track.channel, patch(track)))
            .collect();
        let mut unresolved = 0;
        for track in imported.iter_mut().filter(|track| !track.is_audio()) {
            let wanted = patch(track);
            let clash = track.channel != 9
                && used
                    .get(&track.channel)
                    .is_some_and(|&owner| owner != wanted);
            if clash {
                match (0..16).find(|channel| *channel != 9 && !used.contains_key(channel)) {
                    Some(free) => track.set_channel(free),
                    None => unresolved += 1,
                }
            }
            used.entry(track.channel).or_insert(wanted);
        }
        unresolved
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let smf = Smf::parse(bytes)?;
        if smf.header.format == Format::Sequential {
            return Err(invalid(
                "MIDI format 2 stores independent sequences. Open a format 0 or 1 file.",
            )
            .into());
        }
        let Timing::Metrical(ppq) = smf.header.timing else {
            return Err(invalid("SMPTE-timed MIDI files are unsupported.").into());
        };
        if ppq.as_int() == 0 || smf.tracks.is_empty() {
            return Err(invalid("The MIDI file has no usable timing or tracks.").into());
        }
        let mut tracks: Vec<Track> = smf
            .tracks
            .into_iter()
            .map(|events| {
                let mut track = Track::default();
                let mut first_channel = None;
                let mut note_channel = None;
                for event in events {
                    track.end += u64::from(event.delta.as_int());
                    match event.kind {
                        TrackEventKind::Meta(MetaMessage::EndOfTrack) => continue,
                        TrackEventKind::Midi { channel, message } => {
                            first_channel.get_or_insert(channel.as_int());
                            if matches!(message, MidiMessage::NoteOn { vel, .. } if vel.as_int() > 0) {
                                note_channel.get_or_insert(channel.as_int());
                            }
                        }
                        _ => {}
                    }
                    cow(&mut track.events).push((track.end, Event::from_midi(event.kind)));
                }
                track.channel = note_channel.or(first_channel).unwrap_or(0);
                track
            })
            .collect();
        // Format 1 files may put channel initialization on a separate setup track.
        let mut setup = Vec::new();
        for (track_index, track) in tracks.iter().enumerate() {
            let has_notes = track.events.iter().any(|(_, event)| {
                matches!(event, Event::Midi(_, MidiMessage::NoteOn { vel, .. }) if vel.as_int() > 0)
            });
            for (event_index, (tick, event)) in track.events.iter().enumerate() {
                if let Event::Midi(channel, message) = event {
                    for (index, cc) in INITIAL_SETTINGS.into_iter().enumerate() {
                        if let Some(value) = setting_value(*message, cc) {
                            setup.push((
                                (*tick, track_index, event_index),
                                *channel,
                                index,
                                value,
                                has_notes,
                            ));
                        }
                    }
                }
            }
        }
        setup.sort_unstable_by_key(|entry| entry.0);
        for (track_index, track) in tracks.iter_mut().enumerate() {
            let Some((tick, event_index)) = track.first_note() else {
                continue;
            };
            let mut settings = [None; 4];
            for &(position, channel, index, value, has_notes) in &setup {
                if position.0 > tick {
                    break;
                }
                if channel == track.channel
                    && position.1 != track_index
                    && (position < (tick, track_index, event_index) || !has_notes)
                {
                    settings[index] = Some(value);
                }
            }
            track.inherited = Some((track.channel, settings));
        }
        Ok(Self {
            accompaniment: None,
            transposed: 0,
            ppq: ppq.as_int(),
            tracks,
        })
    }

    pub fn vst_track_midi(&self, index: usize) -> Result<(Vec<u8>, u64)> {
        let track = self.tracks.get(index).ok_or("Select a MIDI track first.")?;
        if track.is_audio() || track.notes().is_empty() {
            return Err("Select a MIDI track with notes to bounce.".into());
        }
        let mut song = self.clone();
        song.accompaniment = None;
        for (i, track) in song.tracks.iter_mut().enumerate() {
            track.mute = false;
            track.solo = false;
            if i != index {
                // Keep tempo events from every track, but send MIDI only from the selected one.
                track.clear_midi();
                track.clear_end();
                track.clips.clear();
            }
        }
        Ok((song.encode()?, song.timeline().duration))
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        self.encode_midi(false)
    }

    pub fn encode_project_midi(&self) -> Result<Vec<u8>> {
        self.encode_midi(true)
    }

    fn encode_midi(&self, include_audio_rows: bool) -> Result<Vec<u8>> {
        if self.tracks.len() > u16::MAX as usize {
            return Err(invalid("Too many MIDI tracks.").into());
        }
        let format = if self
            .tracks
            .iter()
            .filter(|track| {
                include_audio_rows
                    || !track.is_audio()
                    || track
                        .events
                        .iter()
                        .any(|(_, event)| matches!(event, Event::Meta(_)))
            })
            .count()
            <= 1
        {
            Format::SingleTrack
        } else {
            Format::Parallel
        };
        let mut smf = Smf::new(Header::new(format, Timing::Metrical(u15::from(self.ppq))));
        for track in self.tracks.iter().filter(|track| {
            include_audio_rows
                || !track.is_audio()
                || track
                    .events
                    .iter()
                    .any(|(_, event)| matches!(event, Event::Meta(_)))
        }) {
            let mut events: Vec<_> = track
                .events
                .iter()
                .map(|(tick, event)| (*tick, event.as_midi()))
                .collect();
            events.sort_by_key(|&(tick, _)| tick);
            let end = track.end.max(events.last().map_or(0, |&(tick, _)| tick));
            events.push((end, TrackEventKind::Meta(MetaMessage::EndOfTrack)));
            let mut previous = 0;
            let mut output = Vec::with_capacity(events.len());
            for (tick, kind) in events {
                let delta = tick - previous;
                if delta > MAX_DELTA {
                    return Err(invalid("The gap between MIDI events is too large to save.").into());
                }
                output.push(TrackEvent {
                    delta: u28::from(delta as u32),
                    kind,
                });
                previous = tick;
            }
            smf.tracks.push(output);
        }
        if smf.tracks.is_empty() {
            smf.tracks.push(vec![TrackEvent {
                delta: 0.into(),
                kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
            }]);
        }
        let mut bytes = Vec::new();
        smf.write_std(&mut bytes)?;
        Ok(bytes)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("orc") || ext.eq_ignore_ascii_case("rmi"))
        {
            return Err(invalid(
                "Save this song as a .mid file to preserve the original container.",
            )
            .into());
        }
        let bytes = self.encode()?;
        // A failed export must leave any existing project file intact.
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut file = new_temp(parent)?;
        std::io::Write::write_all(&mut file, &bytes)?;
        persist(file, path)
    }

    pub fn timeline(&self) -> Timeline {
        if let Some(group) = self.accompaniment.as_ref().filter(|group| group.enabled) {
            let mut rendered = self.clone();
            rendered.accompaniment = None;
            let generated = group.tracks(self);
            let first = rendered.tracks.len();
            rendered.tracks.extend(generated);
            let mut timeline = rendered.timeline();
            // Reserve the same stem IDs across chord changes and temporary silence.
            timeline.instrument_tracks.retain(|&index| index < first);
            timeline
                .instrument_tracks
                .extend(first..rendered.tracks.len());
            return timeline;
        }
        let solo = self.tracks.iter().any(|track| track.solo);
        let mut events = Vec::new();
        let mut end = 0;
        for (index, track) in self.tracks.iter().enumerate() {
            let audible = !track.mute && (!solo || track.solo);
            if audible {
                end = end.max(track.end);
            }
            for (tick, event) in track.events.iter() {
                if matches!(event, Event::Meta(MetaMessage::Tempo(_)))
                    || (audible && matches!(event, Event::Midi(..)))
                {
                    events.push((*tick, index, event));
                    end = end.max(*tick);
                }
            }
        }
        events.sort_by_key(|&(tick, _, _)| tick);
        let ppq = u128::from(self.ppq);
        let mut elapsed = 0_u128;
        let mut previous = 0;
        let mut tempo = 500_000;
        let mut packets = Vec::new();
        let first_notes: Vec<_> = self.tracks.iter().map(Track::first_note).collect();
        for (tick, track, event) in events {
            let source = &self.tracks[track];
            let is_first_note = first_notes[track].is_some_and(|(first_tick, index)| {
                first_tick == tick && std::ptr::eq(event, &source.events[index].1)
            });
            elapsed += u128::from(tick - previous) * u128::from(tempo);
            previous = tick;
            match event {
                Event::Meta(MetaMessage::Tempo(value)) if value.as_int() != 0 => {
                    tempo = value.as_int()
                }
                Event::Midi(channel, message) => {
                    let (status, a, b, len) = match *message {
                        MidiMessage::NoteOff { key, vel } => (0x80, key.as_int(), vel.as_int(), 3),
                        MidiMessage::NoteOn { key, vel } => (0x90, key.as_int(), vel.as_int(), 3),
                        MidiMessage::Aftertouch { key, vel } => {
                            (0xa0, key.as_int(), vel.as_int(), 3)
                        }
                        MidiMessage::Controller { controller, value } => {
                            (0xb0, controller.as_int(), value.as_int(), 3)
                        }
                        MidiMessage::ProgramChange { program } => (0xc0, program.as_int(), 0, 2),
                        MidiMessage::ChannelAftertouch { vel } => (0xd0, vel.as_int(), 0, 2),
                        MidiMessage::PitchBend { bend } => {
                            let value = bend.0.as_int();
                            (0xe0, (value & 127) as u8, (value >> 7) as u8, 3)
                        }
                    };
                    let micros = (elapsed / ppq).min(u128::from(u64::MAX)) as u64;
                    if is_first_note && source.inherited.is_some() {
                        for cc in [Some(0), None] {
                            packets.push(Packet {
                                track,
                                micros,
                                bytes: match cc {
                                    Some(cc) => [0xb0 | channel, cc, source.setting(Some(cc))],
                                    None => [0xc0 | channel, source.setting(None), 0],
                                },
                                len: if cc.is_some() { 3 } else { 2 },
                            });
                        }
                    }
                    packets.push(Packet {
                        track,
                        micros: (elapsed / ppq).min(u128::from(u64::MAX)) as u64,
                        bytes: [status | channel, a, b],
                        len,
                    });
                }
                _ => {}
            }
        }
        elapsed += u128::from(end - previous) * u128::from(tempo);
        let clock = self.tempo_clock();
        let mut duration = (elapsed / ppq).min(u128::from(u64::MAX)) as u64;
        let mut clips = Vec::new();
        let mut audio_tracks = Vec::new();
        for (index, track) in self
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, track)| track.is_audio())
        {
            audio_tracks.push(index);
            for clip in &track.clips {
                let micros = super::tick_time(&clock, clip.start, u64::MAX);
                duration = duration.max(micros.saturating_add(clip.length()));
                if !track.mute && (!solo || track.solo) {
                    clips.push(crate::wave::PlaybackClip {
                        track: index,
                        micros: i128::from(micros),
                        wave: clip.wave.clone(),
                        edit: clip.edit.clone(),
                    });
                }
            }
        }
        Timeline {
            clips,
            audio_tracks,
            // Tracks that actually sound a note get their own instrument bus.
            instrument_tracks: self
                .tracks
                .iter()
                .enumerate()
                .filter(|(_, track)| {
                    track.events.iter().any(|(_, event)| {
                        matches!(
                            event,
                            Event::Midi(_, MidiMessage::NoteOn { vel, .. }) if vel.as_int() > 0
                        )
                    })
                })
                .map(|(index, _)| index)
                .collect(),
            buses: self.tracks.iter().map(|t| t.bus.clone()).collect(),
            packets,
            duration,
        }
    }
}

fn riff_midi(bytes: &[u8]) -> io::Result<&[u8]> {
    if bytes.get(8..12) != Some(b"RMID") {
        return Err(invalid(
            "Expected a RIFF RMID container with a MIDI sequence.",
        ));
    }
    let size = |field: &[u8]| u32::from_le_bytes(field.try_into().unwrap()) as usize;
    // Voyetra ORC files can append a separate WAVE form. Only inspect the RMID form.
    // Some writers overstate the RIFF size; read no further than the file itself.
    let end = 8usize.saturating_add(size(&bytes[4..8])).min(bytes.len());
    let mut chunks = &bytes[12..end];
    // Fewer than eight trailing bytes cannot hold a chunk; treat them as padding.
    while let Some(header) = chunks.get(..8) {
        let len = size(&header[4..8]);
        let body = &chunks[8..];
        let data = body
            .get(..len)
            .ok_or_else(|| invalid("Truncated RMID chunk."))?;
        if &header[..4] == b"data" && data.starts_with(b"MThd") {
            return Ok(data);
        }
        // The last chunk may omit its odd-length pad byte.
        chunks = body.get(len + len % 2..).unwrap_or_default();
    }
    Err(invalid("The RMID container has no MIDI data chunk."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_snapshots_share_untouched_tracks_and_isolate_edits() {
        let mut song = Song::demo();
        song.add_track();
        let snapshot = song.clone();
        let before = snapshot.tracks[0].notes().len();
        song.tracks[0].add_note(0, 10, 61, 90);
        // The edit copied only track 0; the snapshot (undo state) is unchanged.
        assert_eq!(snapshot.tracks[0].notes().len(), before);
        assert_eq!(song.tracks[0].notes().len(), before + 1);
        assert!(!std::sync::Arc::ptr_eq(
            &song.tracks[0].events,
            &snapshot.tracks[0].events
        ));
        assert!(std::sync::Arc::ptr_eq(
            &song.tracks[1].events,
            &snapshot.tracks[1].events
        ));
    }

    #[test]
    fn painting_automation_replaces_points_between_grid_steps() {
        let mut track = Track::default();
        track.paint_controller(11, &[(0, 1), (50, 2), (130, 3), (400, 4)], 1);
        track.paint_controller(11, &[(0, 90), (120, 91)], 120);
        assert_eq!(
            track.controller_points(11).collect::<Vec<_>>(),
            [(0, 90), (120, 91), (400, 4)]
        );
    }

    #[cfg(unix)]
    #[test]
    fn saving_keeps_the_existing_file_permissions() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("song.mid");
        Song::demo().save(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640))?;
        Song::demo().save(&path)?;
        assert_eq!(
            std::fs::metadata(&path)?.permissions().mode() & 0o777,
            0o640
        );
        Ok(())
    }

    #[test]
    fn same_music_tracks_note_and_mix_edits_only() {
        let song = Song::demo();
        let mut copy = song.clone();
        assert!(song.same_music(&copy));
        copy.tracks[0].bus.set_pan(10); // Mix settings do not change the harmony.
        assert!(song.same_music(&copy));
        copy.tracks[0].add_note(0, 10, 61, 90);
        assert!(!song.same_music(&copy));
        let mut muted = song.clone();
        muted.tracks[0].mute = !muted.tracks[0].mute; // Mute changes the analysed set.
        assert!(!song.same_music(&muted));
    }

    #[test]
    fn midi_import_rescales_each_track_and_keeps_short_notes() -> Result<()> {
        let mut source = Song::demo();
        source.ppq = 480;
        let mut lead = Track::default();
        lead.add_note(480, 960, 60, 90);
        cow(&mut lead.events).push((0, Event::Meta(MetaMessage::Tempo(600_000.into()))));
        let mut bass = Track::default();
        bass.add_note(0, 1, 36, 95);
        source.tracks = vec![Track::default(), lead, bass];
        let tracks = source.into_import_tracks(96)?;
        assert_eq!(tracks.len(), 2);
        let lead = tracks[0].notes()[0];
        let bass = tracks[1].notes()[0];
        assert_eq!((lead.start, lead.end), (96, 192));
        assert_eq!((bass.start, bass.end), (0, 1));
        assert_eq!(tracks[0].events.len(), 2);
        Ok(())
    }

    #[test]
    fn imported_tracks_avoid_channels_with_other_instruments() {
        let mut piano = Track::default();
        piano.add_note(0, 96, 60, 90);
        let mut organ = piano.clone();
        organ.set_setting(None, 19);
        let same = piano.clone();
        let mut drums = piano.clone();
        drums.set_channel(9);
        let existing = [piano, drums.clone()];
        let mut imported = vec![organ, same, drums];
        assert_eq!(Song::assign_free_channels(&existing, &mut imported), 0);
        // The organ moves; an identical piano and the drums may share their channels.
        assert_eq!(
            imported
                .iter()
                .map(|track| track.channel)
                .collect::<Vec<_>>(),
            [1, 0, 9]
        );
        assert!(imported[0].notes().iter().all(|note| note.channel == 1));
    }

    #[test]
    fn external_midi_audio_companion_keeps_only_pcm_and_transport() {
        let mut timeline = Song::demo().timeline();
        let wave = std::sync::Arc::new(crate::wave::Wave {
            path: std::path::PathBuf::new(),
            rate: 44100,
            samples: vec![[0.; 2]; 4],
            peaks: vec![0.],
        });
        let clip = crate::wave::Clip::new(0, wave);
        timeline.audio_tracks.push(0);
        timeline.clips.push(crate::wave::PlaybackClip {
            track: 0,
            micros: -12,
            wave: clip.wave,
            edit: clip.edit,
        });
        let audio = timeline.wave_only();
        assert_eq!(audio.duration, timeline.duration);
        assert_eq!(audio.clips[0].micros, -12);
        assert_eq!(audio.audio_tracks, vec![0]);
        assert!(audio.packets.is_empty());
        assert!(audio.instrument_tracks.is_empty());
        assert!(!timeline.packets.is_empty());
    }

    #[test]
    fn punch_clears_notes_starting_inside_and_cuts_notes_held_into_the_range() {
        let mut track = Track::default();
        track.add_note(0, 300, 60, 90); // held into the range: cut at 200
        track.add_note(250, 260, 62, 90); // inside: removed
        track.add_note(400, 500, 64, 90); // after: kept
        track.clear_notes_in(200..400);
        let notes: Vec<_> = track
            .notes()
            .iter()
            .map(|n| (n.start, n.end, n.key))
            .collect();
        assert_eq!(notes, vec![(0, 200, 60), (400, 500, 64)]);
    }

    #[test]
    fn wav_snap_uses_meter_beats_and_bar_boundaries() {
        let mut song = Song::new();
        let quarter = u64::from(song.ppq);
        assert_eq!(song.snap_audio(quarter + 7, false), quarter);
        assert_eq!(song.snap_audio(3 * quarter, true), 4 * quarter);
        cow(&mut song.tracks[0].events).push((
            4 * quarter,
            Event::Meta(MetaMessage::TimeSignature(6, 3, 24, 8)),
        ));
        assert_eq!(
            song.snap_audio(4 * quarter + quarter / 2 + 1, false),
            4 * quarter + quarter / 2
        );
        assert_eq!(song.snap_audio(6 * quarter, true), 7 * quarter);
    }

    #[test]
    fn orc_track_patches_become_editable_gm_program_changes() {
        let mut song = Song::new();
        let metadata = |patch| (0, Event::Text(0x7f, vec![3, 0, 7, patch]));
        for (index, (channel, patch)) in [(4, 73), (4, 40), (5, 127), (3, 255), (9, 0)]
            .into_iter()
            .enumerate()
        {
            if index > 0 {
                song.add_track();
            }
            let track = &mut song.tracks[index];
            cow(&mut track.events).clear();
            track.channel = channel;
            cow(&mut track.events).push(metadata(patch));
            track.add_note(480, 480, 60, 100);
        }
        // An explicit startup program takes precedence over the ORC patch.
        song.tracks[2].set_setting(None, 56);
        // An in-song change remains later than the restored startup patch.
        cow(&mut song.tracks[0].events).push((
            960,
            Event::Midi(4, MidiMessage::ProgramChange { program: 74.into() }),
        ));
        let midi = song.encode().unwrap();
        let mut riff = b"RIFF".to_vec();
        riff.extend((12 + midi.len().next_multiple_of(2) as u32).to_le_bytes());
        riff.extend(b"RMIDdata");
        riff.extend((midi.len() as u32).to_le_bytes());
        riff.extend(midi);
        riff.resize(riff.len().next_multiple_of(2), 0);
        let dir = tempfile::tempdir().unwrap();
        let orc = dir.path().join("instruments.ORC");
        fs::write(&orc, &riff).unwrap();
        let loaded = Song::open(&orc).unwrap();
        assert_eq!(crate::gm::instrument(&loaded.tracks[0]), "Flute");
        assert_eq!(crate::gm::instrument(&loaded.tracks[1]), "Violin");
        assert_eq!(crate::gm::instrument(&loaded.tracks[4]), "Drum Kit");
        let programs = |song: &Song| {
            song.tracks
                .iter()
                .map(|t| t.setting(None))
                .collect::<Vec<_>>()
        };
        assert_eq!(programs(&loaded), [73, 40, 56, 0, 0]);
        assert_eq!(
            programs(&Song::decode(&loaded.encode().unwrap()).unwrap()),
            programs(&loaded)
        );
        let timeline = loaded.timeline();
        let first_note = timeline
            .packets
            .iter()
            .position(|p| p.track == 0 && p.bytes[0] == 0x94)
            .unwrap();
        assert_eq!(timeline.packets[first_note - 1].bytes, [0xc4, 73, 0]);
        assert!(timeline
            .packets
            .iter()
            .skip(first_note)
            .any(|p| p.track == 0 && p.bytes == [0xc4, 74, 0]));

        let rmi = dir.path().join("instruments.rmi");
        fs::write(&rmi, riff).unwrap();
        assert_eq!(programs(&Song::open(&rmi).unwrap()), [0, 0, 56, 0, 0]);
    }

    #[test]
    fn imports_rmid_and_orc_midi_even_with_odd_chunks_and_appended_wave() {
        let midi = Song::demo().encode().unwrap();
        let mut chunks = b"RMIDJUNK\x01\0\0\0X\0data".to_vec();
        chunks.extend((midi.len() as u32).to_le_bytes());
        chunks.extend(&midi);
        if !midi.len().is_multiple_of(2) {
            chunks.push(0);
        }
        let mut riff = b"RIFF".to_vec();
        riff.extend((chunks.len() as u32).to_le_bytes());
        riff.extend(chunks);
        assert_eq!(riff_midi(&riff).unwrap(), midi);
        // A truncated MIDI chunk is still rejected...
        assert!(riff_midi(&riff[..riff.len() - 4]).is_err());
        // ...but an overstated RIFF size and a missing final pad byte are tolerated.
        let mut overstated = riff.clone();
        overstated[4..8].copy_from_slice(&(riff.len() as u32 + 64).to_le_bytes());
        assert_eq!(riff_midi(&overstated).unwrap(), midi);
        if !midi.len().is_multiple_of(2) {
            assert_eq!(riff_midi(&riff[..riff.len() - 1]).unwrap(), midi);
        }
        let mut oversized = riff.clone();
        oversized[26..30].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(riff_midi(&oversized).is_err());
        riff.extend(b"RIFF\x04\0\0\0WAVE");
        let dir = tempfile::tempdir().unwrap();
        for ext in ["rmi", "orc"] {
            let path = dir.path().join(format!("source.{ext}"));
            fs::write(&path, &riff).unwrap();
            let (song, imported) = Song::import(&path).unwrap();
            assert!(imported);
            assert_eq!(song.encode().unwrap(), midi);
            assert!(song.save(&path).is_err());
            assert_eq!(fs::read(path).unwrap(), riff);
        }
    }

    #[test]
    fn transpose_moves_notes_and_keys_but_preserves_drums_and_rejects_overflow() {
        let mut song = Song::new();
        song.tracks[0].add_note(0, 480, 60, 80);
        song.add_track();
        song.tracks[1].set_channel(9);
        song.tracks[1].add_note(0, 480, 36, 80);
        song.set_key(0, (0, false));
        song.transpose(2).unwrap();
        assert_eq!(song.transposed, 2);
        assert_eq!(song.tracks[0].notes()[0].key, 62);
        assert_eq!(song.tracks[1].notes()[0].key, 36);
        assert_eq!(
            Song::decode(&song.encode().unwrap()).unwrap().key_map(),
            vec![(0, (2, false))]
        );
        assert!(song.transpose(100).is_err());
        assert_eq!(song.transposed, 2);
        assert_eq!(song.tracks[0].notes()[0].key, 62);
    }

    #[test]
    fn overdub_uses_selected_channel_and_keeps_existing_notes() {
        let mut song = Song::demo();
        let channel = song.tracks[1].channel;
        let before = song.tracks[1].notes().len();
        let selected = song.add_recording(250_000, vec![(0, [0x90, 72, 90])], 1_000_000, Some(1));
        assert_eq!(selected, 1);
        assert_eq!(song.tracks.len(), 2);
        let notes = song.tracks[1].notes();
        assert_eq!(notes.len(), before + 1);
        let note = notes.iter().find(|note| note.key == 72).unwrap();
        assert_eq!((note.channel, note.start, note.end), (channel, 960, 1200));
    }

    #[test]
    fn imported_patch_follows_first_note_channel_and_setup_events() {
        let mut song = Song::new();
        cow(&mut song.tracks[0].events).push((
            24,
            Event::Midi(4, MidiMessage::ProgramChange { program: 40.into() }),
        ));
        song.add_track();
        let track = &mut song.tracks[1];
        track.channel = 4;
        cow(&mut track.events).push((
            0,
            Event::Midi(0, MidiMessage::ProgramChange { program: 1.into() }),
        ));
        track.add_note(48, 96, 60, 100);
        cow(&mut track.events).push((
            120,
            Event::Midi(4, MidiMessage::ProgramChange { program: 73.into() }),
        ));
        let mut loaded = Song::decode(&song.encode().unwrap()).unwrap();
        assert_eq!(loaded.tracks[1].channel, 4);
        assert_eq!(loaded.tracks[1].setting(None), 40);
        loaded.tracks[1].set_setting(None, 42);
        let loaded = Song::decode(&loaded.encode().unwrap()).unwrap();
        assert_eq!(loaded.tracks[1].setting(None), 42);
        assert!(loaded.tracks[1].events.iter().any(|(tick,event)| {
            *tick == 120 && matches!(event, Event::Midi(4, MidiMessage::ProgramChange { program }) if program.as_int() == 73)
        }));
    }

    #[test]
    fn orc_program_on_later_setup_track_initializes_the_first_note() {
        let mut song = Song::new();
        song.tracks[0].set_channel(3);
        song.tracks[0].add_note(0, 480, 60, 100);
        song.add_track();
        cow(&mut song.tracks[1].events).push((
            0,
            Event::Midi(3, MidiMessage::ProgramChange { program: 73.into() }),
        ));
        let midi = song.encode().unwrap();
        let mut riff = b"RIFF".to_vec();
        riff.extend((12 + midi.len() as u32 + (midi.len() % 2) as u32).to_le_bytes());
        riff.extend(b"RMIDdata");
        riff.extend((midi.len() as u32).to_le_bytes());
        riff.extend(&midi);
        if !midi.len().is_multiple_of(2) {
            riff.push(0);
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("patch.orc");
        fs::write(&path, riff).unwrap();
        let (loaded, _) = Song::import(&path).unwrap();
        assert_eq!(loaded.tracks[0].setting(None), 73);
        assert_eq!(crate::gm::instrument(&loaded.tracks[0]), "Flute");
        let packets = loaded.timeline().packets;
        let change = packets
            .iter()
            .position(|p| p.track == 0 && p.bytes == [0xc3, 73, 0]);
        let note = packets
            .iter()
            .position(|p| p.track == 0 && p.bytes == [0x93, 60, 100]);
        assert!(change.unwrap() < note.unwrap());
    }

    #[test]
    fn imported_delayed_program_before_first_note_is_editable() {
        let mut song = Song::new();
        let track = &mut song.tracks[0];
        cow(&mut track.events).push((
            40,
            Event::Midi(0, MidiMessage::ProgramChange { program: 56.into() }),
        ));
        track.add_note(40, 80, 60, 100);
        let mut song = Song::decode(&song.encode().unwrap()).unwrap();
        assert_eq!(song.tracks[0].setting(None), 56);
        song.tracks[0].set_setting(None, 57);
        assert_eq!(song.tracks[0].setting(None), 57);
    }

    #[test]
    fn vst_track_bounce_retains_tempo_and_only_selected_notes() {
        let mut song = Song::new();
        song.set_tempo(60.0);
        song.tracks[0].add_note(0, 480, 60, 90);
        song.add_track();
        song.tracks[1].mute = true;
        song.tracks[1].add_note(480, 960, 72, 80);
        let (bytes, length) = song.vst_track_midi(1).unwrap();
        let rendered = Song::decode(&bytes).unwrap();
        assert!(rendered.tracks[0].notes().is_empty());
        assert_eq!(rendered.tracks[1].notes()[0].start, 480);
        assert_eq!(rendered.tracks[1].notes()[0].key, 72);
        assert_eq!(length, 2_000_000);
        assert_eq!(rendered.timeline().duration, length);
    }

    #[test]
    fn seeking_keeps_a_retrigger_after_the_first_note_ends() {
        let mut song = Song::new();
        let track = &mut song.tracks[0];
        track.add_note(0, 240, 60, 70);
        track.add_note(120, 480, 60, 100);
        let mut timeline = song.timeline();
        timeline.seek(300_000);
        assert!(timeline
            .packets
            .iter()
            .any(|packet| packet.micros == 0 && packet.bytes == [0x90, 60, 100]));
    }

    #[test]
    fn seek_does_not_retrigger_notes_released_at_the_cue() {
        let mut song = Song::new();
        song.tracks[0].add_note(0, 480, 60, 96);
        song.tracks[0].add_note(480, 960, 60, 110);
        let mut timeline = song.timeline();
        timeline.seek(500_000);
        let attacks = timeline
            .packets
            .iter()
            .filter(|p| p.micros == 0 && p.bytes[0] == 0x90);
        assert_eq!(attacks.map(|p| p.bytes[2]).collect::<Vec<_>>(), [110]);
    }

    #[test]
    fn seek_preserves_later_overlapping_same_pitch_note() {
        let mut song = Song::new();
        song.tracks[0].add_note(0, 480, 60, 96);
        song.tracks[0].add_note(240, 960, 60, 110);
        for (cue, expected) in [
            (375_000, vec![[0x90, 60, 96], [0x90, 60, 110]]),
            (500_000, vec![[0x80, 60, 0], [0x90, 60, 110]]),
            (625_000, vec![[0x90, 60, 110]]),
        ] {
            let mut timeline = song.timeline();
            timeline.seek(cue);
            let at_cue: Vec<_> = timeline
                .packets
                .iter()
                .take_while(|p| p.micros == 0)
                .map(|p| p.bytes)
                .collect();
            assert_eq!(at_cue, expected);
        }
    }

    #[test]
    fn painted_controller_precedes_same_tick_attack_and_replaces_values() {
        let mut song = Song::new();
        song.tracks[0].add_note(0, 480, 60, 96);
        song.tracks[0].paint_controller(11, &[(0, 40), (240, 90)], 1);
        song.tracks[0].paint_controller(11, &[(240, 70)], 1);
        assert_eq!(
            song.tracks[0].controller_points(11).collect::<Vec<_>>(),
            [(0, 40), (240, 70)]
        );
        let timeline = song.timeline();
        let first: Vec<_> = timeline
            .packets
            .iter()
            .filter(|p| p.micros == 0 && p.bytes[0] & 0xf0 != 0xc0)
            .map(|p| p.bytes[0] & 0xf0)
            .collect();
        let cc = first.iter().position(|&s| s == 0xb0).unwrap();
        let on = first.iter().position(|&s| s == 0x90).unwrap();
        assert!(cc < on, "automation must reach the synth before the attack");
    }

    #[test]
    fn seeking_past_end_preserves_zero_remaining_duration() {
        let mut timeline = Song::demo().timeline();
        timeline.seek(u64::MAX);
        assert_eq!(timeline.duration, 0);
        assert!(timeline.packets.iter().all(|p| p.micros == 0));
    }

    #[test]
    fn extreme_time_saturates_instead_of_wrapping() {
        let mut song = Song::new();
        song.ppq = 32767;
        cow(&mut song.tracks[0].events).push((0, Event::Meta(MetaMessage::Tempo(1.into()))));
        assert_eq!(song.tempo_clock()(u64::MAX), Tick::MAX);
    }

    #[test]
    fn playhead_follows_tempo_and_loop_rewind() {
        let mut song = Song::new();
        cow(&mut song.tracks[0].events)
            .push((480, Event::Meta(MetaMessage::Tempo(1_000_000.into()))));
        let clock = song.tempo_clock();
        assert_eq!(clock(500_000), 480);
        assert_eq!(clock(1_000_000), 720);
        assert_eq!(clock(250_000), 240);
        assert_eq!(clock(0), 0);
    }

    #[test]
    fn multitrack_midi_round_trip() {
        let mut song = Song::demo();
        cow(&mut song.tracks[0].events).push((12, Event::SysEx(vec![0x7d, 0xf7])));
        song.tracks[0].end = 3000;
        let bytes = song.encode().unwrap();
        let loaded = Song::decode(&bytes).unwrap();
        assert_eq!(loaded.tracks[0].name(), "Piano");
        assert_eq!(loaded.tracks[0].notes().len(), 9);
        assert_eq!(loaded.tracks[1].setting(None), 32);
        assert_eq!(loaded.tracks[0].end, 3000);
        assert_eq!(loaded.encode().unwrap(), bytes);
    }

    #[test]
    fn tempo_changes_and_muting() {
        let mut song = Song::demo();
        song.tracks[0].mute = true;
        cow(&mut song.tracks[0].events)
            .push((480, Event::Meta(MetaMessage::Tempo(1_000_000.into()))));
        let timeline = song.timeline();
        assert!(timeline
            .packets
            .iter()
            .all(|event| event.bytes[0] & 15 == 1));
        assert!(timeline
            .packets
            .iter()
            .any(|event| event.micros == 1_500_000));
        assert_eq!(timeline.duration, 4_375_000);
    }

    #[test]
    fn edits_update_both_note_events() {
        let mut song = Song::new();
        let track = &mut song.tracks[0];
        let original = track.add_note(0, 120, 60, 80);
        let changed = Note {
            start: 120,
            end: 360,
            key: 61,
            velocity: 100,
            ..original
        };
        track.change_note(changed);
        assert_eq!(track.notes(), [changed]);
        track.delete_notes(&[changed]);
        assert!(track.notes().is_empty());
    }
}
