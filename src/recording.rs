use crate::{audio, song, song::Result};
use midir::{Ignore, MidiInput, MidiInputConnection, MidiInputPort};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Arc, Mutex, PoisonError, Weak,
    },
    time::{Duration, Instant},
};

/// Order in which the live arpeggiator plays the notes it is fed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ArpMode {
    #[default]
    Off,
    Up,
    Down,
    UpDown,
    /// Chord-aware: plays the song's detected chord at the playhead, voiced upward
    /// from the lowest held key (hold one key to choose the register).
    ChordFollow,
}

/// Live arpeggiator settings; `step` is one note's duration at the song tempo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arp {
    pub mode: ArpMode,
    pub step: Duration,
    /// Octaves the pattern spans (1–3).
    pub octaves: u8,
}

impl Default for Arp {
    fn default() -> Self {
        Self {
            mode: ArpMode::Off,
            step: Duration::from_millis(125),
            octaves: 1,
        }
    }
}

/// Shortest arpeggiator step, so a corrupt tempo cannot spin the timing thread.
const MIN_ARP_STEP: Duration = Duration::from_millis(10);

pub struct InputPort {
    pub port: MidiInputPort,
    pub name: String,
}

pub fn inputs() -> Result<Vec<InputPort>> {
    let midi = MidiInput::new(crate::edition::current().name)?;
    Ok(midi
        .ports()
        .into_iter()
        .filter_map(|port| {
            let name = midi.port_name(&port).ok()?;
            Some(InputPort { port, name })
        })
        .collect())
}

/// True when two port names refer to the same device. ALSA appends "client:port"
/// numbers that can change when a device is replugged, so those are ignored.
pub fn same_device(a: &str, b: &str) -> bool {
    fn base(name: &str) -> &str {
        match name.rsplit_once(' ') {
            Some((head, tail))
                if tail.split_once(':').is_some_and(|(c, p)| {
                    !c.is_empty()
                        && !p.is_empty()
                        && c.bytes().chain(p.bytes()).all(|b| b.is_ascii_digit())
                }) =>
            {
                head
            }
            _ => name,
        }
    }
    base(a) == base(b)
}

// MIDI program change and channel pressure carry one data byte; other channel messages carry two.
fn channel_message(bytes: &[u8]) -> Option<[u8; 3]> {
    let (&status, data) = bytes.split_first()?;
    if !(0x80..0xf0).contains(&status) || data.iter().any(|b| *b >= 128) {
        return None;
    }
    let len = if matches!(status >> 4, 0xc | 0xd) {
        1
    } else {
        2
    };
    if data.len() != len {
        return None;
    }
    Some([status, data[0], data.get(1).copied().unwrap_or(0)])
}

/// Where live notes sound: the SoundFont synth's audition input or a MIDI output.
#[derive(Clone)]
pub enum Target {
    Synth(mpsc::Sender<song::Packet>),
    Midi(audio::SharedMidiOut),
}

impl Target {
    fn send(&self, bytes: [u8; 3]) {
        let len = if matches!(bytes[0] & 0xf0, 0xc0 | 0xd0) {
            2
        } else {
            3
        };
        // A closed stream or port only silences live play; it must never panic.
        match self {
            Self::Synth(sender) => {
                let _ = sender.send(song::Packet {
                    track: 0,
                    micros: 0,
                    bytes,
                    len,
                });
            }
            Self::Midi(output) => {
                let _ = audio::send_midi(output, &bytes[..len]);
            }
        }
    }
}

/// Sounding state of one route, so a route change or unplugged controller never
/// leaves notes, pedals or pitch bend hanging on the old output.
#[derive(Default)]
struct Live {
    target: Option<Target>,
    channel: u8,
    notes: BTreeSet<u8>,
    controllers: BTreeSet<u8>,
    bent: bool,
    arp: Arp,
    /// Keys the player holds while the arpeggiator is on, with their velocities.
    held: BTreeMap<u8, u8>,
    /// Pitch classes of the chord at the playhead (`ArpMode::ChordFollow`).
    chord: Vec<u8>,
    /// Last arpeggiated pitch and the up-down direction; the next note is chosen
    /// relative to them.
    last: Option<u8>,
    falling: bool,
    sounding: Option<u8>,
    /// Set when the first key starts a new phrase, so the thread restarts its clock.
    restart: bool,
    /// The timing thread, once started; woken early when a phrase starts.
    clock: Option<std::thread::Thread>,
    /// Where generated notes are queued for recording, beside controller messages.
    capture: Option<Capture>,
}

impl Live {
    /// Silences everything this route started and returns the messages sent.
    fn release(&mut self) -> Vec<[u8; 3]> {
        let channel = self.channel;
        let mut sent: Vec<[u8; 3]> = std::mem::take(&mut self.notes)
            .into_iter()
            .map(|key| [0x80 | channel, key, 0])
            .collect();
        sent.extend(
            std::mem::take(&mut self.controllers)
                .into_iter()
                .map(|cc| [0xb0 | channel, cc, 0]),
        );
        if std::mem::take(&mut self.bent) {
            sent.push([0xe0 | channel, 0, 64]);
        }
        if let Some(target) = &self.target {
            for bytes in &sent {
                target.send(*bytes);
            }
        }
        self.held.clear();
        self.sounding = None;
        sent
    }

    /// Ends the sounding arpeggiator note, in the output and in a running take.
    fn end_step(&mut self) {
        if let Some(key) = self.sounding.take() {
            self.emit([0x80 | self.channel, key, 0]);
        }
    }

    /// Sends and tracks a generated note message, and queues it for capture.
    fn emit(&mut self, bytes: [u8; 3]) {
        match bytes[0] & 0xf0 {
            0x90 => self.notes.insert(bytes[1]),
            _ => self.notes.remove(&bytes[1]),
        };
        if let Some(target) = &self.target {
            target.send(bytes);
        }
        if let Some(capture) = &self.capture {
            capture.send(bytes);
        }
    }

    /// The notes one pass of the pattern visits, lowest first.
    fn pattern(&self) -> Vec<u8> {
        let base: Vec<u8> = if self.arp.mode == ArpMode::ChordFollow {
            let Some(&root) = self.held.keys().next() else {
                return Vec::new();
            };
            if self.chord.is_empty() {
                vec![root] // No detected chord here: repeat the held key.
            } else {
                // Each chord tone at or above the held key, within one octave.
                let mut tones: Vec<u8> = self
                    .chord
                    .iter()
                    .map(|&class| root + (class + 12 - root % 12) % 12)
                    .filter(|&key| key <= 127)
                    .collect();
                tones.sort_unstable();
                tones.dedup();
                tones
            }
        } else {
            self.held.keys().copied().collect()
        };
        let mut keys = Vec::with_capacity(base.len() * usize::from(self.arp.octaves));
        for octave in 0..self.arp.octaves.clamp(1, 3) {
            keys.extend(
                base.iter()
                    .filter_map(|&key| key.checked_add(12 * octave).filter(|&k| k <= 127)),
            );
        }
        keys
    }

    /// Advances one step: ends the sounding note and starts the next one.
    /// FIX: moves relative to the last pitch, not an index, so adding or releasing
    /// keys mid-phrase never repeats or skips a note (an index into a pattern whose
    /// length changed replayed the first note when a second key joined).
    fn step(&mut self) {
        let keys = self.pattern();
        self.end_step();
        let (Some(&low), Some(&high)) = (keys.first(), keys.last()) else {
            self.last = None;
            return;
        };
        let above = |key: u8| keys.iter().copied().find(|&k| k > key);
        let below = |key: u8| keys.iter().rev().copied().find(|&k| k < key);
        let key = match (self.arp.mode, self.last) {
            (ArpMode::Down, None) => high,
            (ArpMode::Down, Some(last)) => below(last).unwrap_or(high),
            (ArpMode::UpDown, Some(last)) => {
                let next = if self.falling {
                    below(last)
                } else {
                    above(last)
                };
                next.unwrap_or_else(|| {
                    // Turn around at either end without repeating the end note.
                    self.falling = !self.falling;
                    let turned = if self.falling {
                        below(last)
                    } else {
                        above(last)
                    };
                    turned.unwrap_or(low)
                })
            }
            (_, None) => low,
            (_, Some(last)) => above(last).unwrap_or(low),
        };
        self.last = Some(key);
        // Velocity of the held key the note derives from (Chord follow: the held key).
        let velocity = self
            .held
            .get(&key)
            .or_else(|| self.held.values().next_back())
            .copied()
            .unwrap_or(100);
        self.emit([0x90 | self.channel, key, velocity]);
        self.sounding = Some(key);
    }
}

/// MIDI thru shared by the controller callback thread and the UI thread.
/// Live controller play goes straight to the output from the MIDI driver thread, so
/// it neither waits for UI polling nor stalls while a dialog is open.
#[derive(Default)]
pub struct Thru(Mutex<Live>);

impl Thru {
    fn live(&self) -> std::sync::MutexGuard<'_, Live> {
        // A panic elsewhere must not mute the controller for the rest of the session.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Plays a controller message on the routed channel and returns it as played,
    /// or `None` when the arpeggiator consumed it (the generated notes are captured
    /// instead, so a take records what was heard).
    pub fn play(&self, mut bytes: [u8; 3]) -> Option<[u8; 3]> {
        let mut live = self.live();
        let kind = bytes[0] & 0xf0;
        bytes[0] = kind | live.channel;
        if live.arp.mode != ArpMode::Off {
            match (kind, bytes[2]) {
                (0x90, velocity) if velocity != 0 => {
                    let first = live.held.is_empty();
                    live.held.insert(bytes[1], velocity);
                    if first {
                        // A new phrase starts on the key press, not on the next tick.
                        live.last = None;
                        live.falling = false;
                        live.step();
                        live.restart = true;
                        if let Some(clock) = &live.clock {
                            clock.unpark();
                        }
                    }
                    return None;
                }
                (0x80 | 0x90, _) => {
                    live.held.remove(&bytes[1]);
                    if live.held.is_empty() {
                        live.end_step();
                    }
                    return None;
                }
                // FIX: a panic (All Sound Off / All Notes Off) must also stop the
                // arpeggiator; it used to keep playing the keys it still held.
                (0xb0, _) if matches!(bytes[1], 120 | 123) => {
                    live.held.clear();
                    live.end_step();
                }
                _ => {}
            }
        }
        match (kind, bytes[1], bytes[2]) {
            (0x90, key, velocity) if velocity != 0 => {
                live.notes.insert(key);
            }
            (0x80 | 0x90, key, _) => {
                live.notes.remove(&key);
            }
            // All sound off / all notes off end every held note.
            (0xb0, 120 | 123, _) => live.notes.clear(),
            // Reset all controllers.
            (0xb0, 121, _) => {
                live.controllers.clear();
                live.bent = false;
            }
            // Modulation, its LSB, and the sustain, sostenuto and soft pedals.
            (0xb0, cc @ (1 | 33 | 64 | 66 | 67), value) => {
                if value == 0 {
                    live.controllers.remove(&cc);
                } else {
                    live.controllers.insert(cc);
                }
            }
            (0xe0, lsb, msb) => live.bent = [lsb, msb] != [0, 64],
            _ => {}
        }
        if let Some(target) = &live.target {
            target.send(bytes);
        }
        Some(bytes)
    }

    /// Changes the arpeggiator. Turning it off or changing the mode releases the
    /// held phrase; the timing thread starts on first use and exits when it is off.
    pub fn set_arp(self: &Arc<Self>, arp: Arp) {
        let arp = Arp {
            step: arp.step.max(MIN_ARP_STEP),
            octaves: arp.octaves.clamp(1, 3),
            ..arp
        };
        let mut live = self.live();
        if live.arp == arp {
            return;
        }
        if live.arp.mode != arp.mode {
            // FIX: `release` does not feed the take, so end the arpeggiated note first
            // or a mode change mid-take left it sustaining to the end of the recording.
            live.end_step();
            live.release();
        }
        live.arp = arp;
        if arp.mode != ArpMode::Off && live.clock.is_none() {
            let thru = Arc::downgrade(self);
            match std::thread::Builder::new()
                .name("live-arpeggiator".into())
                .spawn(move || arpeggiate(thru))
            {
                Ok(handle) => live.clock = Some(handle.thread().clone()),
                Err(error) => eprintln!("Could not start the arpeggiator: {error}"),
            }
        }
    }

    /// Updates the chord at the playhead for `ArpMode::ChordFollow` (pitch classes).
    pub fn set_chord(&self, chord: &[u8]) {
        // FIX: normalise before comparing, so out-of-range input is not rewritten every frame.
        let chord: Vec<u8> = chord.iter().map(|class| class % 12).collect();
        let mut live = self.live();
        if live.chord != chord {
            live.chord = chord;
        }
    }

    /// Queues generated notes for recording beside the controller's own messages.
    fn set_capture(&self, capture: Capture) {
        self.live().capture = Some(capture);
    }

    /// Sends a message on the current route without tracking it (virtual keys and
    /// patch changes, which the piano tracks itself).
    pub fn send(&self, bytes: [u8; 3]) {
        if let Some(target) = &self.live().target {
            target.send(bytes);
        }
    }

    /// Releases held controller notes, then switches to `target` on `channel`.
    /// Both happen under one lock, so a note arriving mid-switch cannot hang.
    pub fn route(&self, target: Option<Target>, channel: u8) {
        let mut live = self.live();
        live.release();
        live.target = target;
        live.channel = channel;
    }

    /// Releases held controller notes on the current route; returns what was sent.
    pub fn release(&self) -> Vec<[u8; 3]> {
        self.live().release()
    }
}

/// Arpeggiator clock: steps on absolute deadlines (no drift), restarts its phase when
/// a phrase begins, and exits when the arpeggiator is turned off or the thru is gone.
fn arpeggiate(thru: Weak<Thru>) {
    let mut next: Option<Instant> = None;
    loop {
        match next {
            Some(at) => std::thread::park_timeout(at.saturating_duration_since(Instant::now())),
            None => std::thread::park_timeout(Duration::from_millis(100)),
        }
        let Some(thru) = thru.upgrade() else {
            return;
        };
        let mut live = thru.live();
        if live.arp.mode == ArpMode::Off {
            live.clock = None;
            return;
        }
        let now = Instant::now();
        if std::mem::take(&mut live.restart) {
            next = Some(now + live.arp.step);
            continue;
        }
        if live.held.is_empty() {
            next = None; // Idle until a key press unparks the thread.
            continue;
        }
        match next {
            Some(at) if now < at => continue, // Woken early (spurious unpark).
            _ => {}
        }
        live.step();
        // Keep the grid; after a stall longer than a step, resync instead of bursting.
        let step = live.arp.step;
        next = Some(next.map_or(now + step, |at| (at + step).max(now)));
    }
}

pub struct Recording {
    dropped: Arc<AtomicUsize>,
    started: Instant,
    connection: Option<MidiInputConnection<()>>,
    received: mpsc::Receiver<(u64, [u8; 3])>,
}

#[derive(Clone)]
pub struct Capture {
    send: mpsc::SyncSender<(u64, [u8; 3])>,
    started: Instant,
    dropped: Arc<AtomicUsize>,
}
impl Capture {
    pub fn send(&self, bytes: [u8; 3]) {
        self.send_at(Instant::now(), bytes);
    }

    pub fn send_at(&self, time: Instant, bytes: [u8; 3]) {
        let micros = time.saturating_duration_since(self.started).as_micros() as u64;
        if let Err(mpsc::TrySendError::Full(_)) = self.send.try_send((micros, bytes)) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl Recording {
    pub fn virtual_piano() -> (Self, Capture) {
        let (send, received) = mpsc::sync_channel(8192);
        let started = Instant::now();
        let dropped = Arc::new(AtomicUsize::new(0));
        let capture = Capture {
            send,
            started,
            dropped: dropped.clone(),
        };
        (
            Self {
                dropped,
                started,
                connection: None,
                received,
            },
            capture,
        )
    }

    /// Opens a controller. Messages play through `thru` on the driver thread and are
    /// also queued, already rechannelled, for capture by the UI thread.
    pub fn start(port: &MidiInputPort, thru: Arc<Thru>) -> Result<Self> {
        let mut midi = MidiInput::new(crate::edition::current().name)?;
        midi.ignore(Ignore::All);
        let (send, received) = mpsc::sync_channel(8192);
        let dropped = Arc::new(AtomicUsize::new(0));
        let lost = dropped.clone();
        let started = Instant::now();
        thru.set_capture(Capture {
            send: send.clone(),
            started,
            dropped: dropped.clone(),
        });
        let connection = midi
            .connect(
                port,
                "Composer input",
                move |_, bytes, _| {
                    if let Some(message) = channel_message(bytes).and_then(|m| thru.play(m)) {
                        // Never block the MIDI input callback; report queue overruns when the take ends.
                        if let Err(mpsc::TrySendError::Full(_)) =
                            send.try_send((started.elapsed().as_micros() as u64, message))
                        {
                            lost.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                },
                (),
            )
            .map_err(|error| error.to_string())?;
        Ok(Self {
            dropped,
            started,
            connection: Some(connection),
            received,
        })
    }

    /// The instant all take timestamps are measured from.
    pub fn origin(&self) -> Instant {
        self.started
    }

    pub fn elapsed(&self) -> u64 {
        self.started.elapsed().as_micros() as u64
    }

    pub fn events(&self) -> impl Iterator<Item = (u64, [u8; 3])> + '_ {
        self.received.try_iter()
    }

    pub fn drain(&self, into: &mut Vec<(u64, [u8; 3])>) {
        into.extend(self.events());
    }

    /// Messages lost to a full queue since the last call.
    pub fn take_dropped(&self) -> usize {
        self.dropped.swap(0, Ordering::Relaxed)
    }

    pub fn finish(self, mut events: Vec<(u64, [u8; 3])>) -> (u64, Vec<(u64, [u8; 3])>, usize) {
        let elapsed = self.elapsed();
        if let Some(connection) = self.connection {
            connection.close();
        }
        events.extend(self.received.try_iter());
        (elapsed, events, self.dropped.load(Ordering::Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A thru whose generated notes land in a channel instead of an output.
    fn arp_thru(mode: ArpMode, octaves: u8) -> (Arc<Thru>, mpsc::Receiver<(u64, [u8; 3])>) {
        let thru = Arc::new(Thru::default());
        let (send, received) = mpsc::sync_channel(1024);
        thru.set_capture(Capture {
            send,
            started: Instant::now(),
            dropped: Arc::default(),
        });
        let mut live = thru.live();
        live.arp = Arp {
            mode,
            octaves,
            ..Arp::default()
        };
        drop(live);
        (thru, received)
    }

    fn started(received: &mpsc::Receiver<(u64, [u8; 3])>) -> Vec<u8> {
        received
            .try_iter()
            .filter(|(_, bytes)| bytes[0] & 0xf0 == 0x90)
            .map(|(_, bytes)| bytes[1])
            .collect()
    }

    #[test]
    fn panic_and_mode_change_end_the_arpeggiated_note() {
        for stop in [None, Some(123_u8), Some(120)] {
            let (thru, received) = arp_thru(ArpMode::Up, 1);
            thru.play([0x90, 60, 90]);
            match stop {
                Some(cc) => drop(thru.play([0xb0, cc, 0])),
                None => thru.set_arp(Arp::default()),
            }
            let events: Vec<_> = received.try_iter().map(|(_, b)| (b[0], b[1])).collect();
            assert_eq!(events, [(0x90, 60), (0x80, 60)], "{stop:?}");
            assert!(thru.live().held.is_empty());
        }
    }

    #[test]
    fn arpeggiator_patterns_follow_held_keys() {
        for (mode, octaves, expected) in [
            // The first key pressed (67) sounds at once; steps continue from it.
            (ArpMode::Up, 1, vec![60, 64, 67, 60, 64]),
            (ArpMode::Down, 1, vec![64, 60, 67, 64, 60]),
            (ArpMode::UpDown, 1, vec![64, 60, 64, 67, 64, 60]),
            (ArpMode::Up, 2, vec![72, 76, 79, 60, 64, 67, 72]),
        ] {
            let (thru, received) = arp_thru(mode, octaves);
            // Keys arrive out of order; the pattern is by pitch. Notes are consumed.
            for key in [67, 60, 64] {
                assert_eq!(thru.play([0x90, key, 100]), None);
            }
            // The first press sounded at once; the clock thread supplies the rest.
            let mut live = thru.live();
            for _ in 0..expected.len() {
                live.step();
            }
            drop(live);
            let played = started(&received);
            assert_eq!(
                played[0], 67,
                "{mode:?}: the first press sounds immediately"
            );
            assert_eq!(played[1..], expected[..], "{mode:?} x{octaves}");
        }
    }

    #[test]
    fn chord_follow_voices_the_playhead_chord_from_the_held_key() {
        let (thru, received) = arp_thru(ArpMode::ChordFollow, 1);
        thru.set_chord(&[0, 4, 7]); // C major
        assert_eq!(thru.play([0x90, 62, 90]), None);
        let mut live = thru.live();
        live.step();
        live.step();
        drop(live);
        // From D4: the next E, G and C above, first one on the key press.
        assert_eq!(started(&received), [64, 67, 72]);
        // Releasing the key ends the sounding note.
        assert_eq!(thru.play([0x80, 62, 0]), None);
        assert!(thru.live().notes.is_empty());
    }

    #[test]
    fn arpeggiator_clock_runs_and_stops() {
        let thru = Arc::new(Thru::default());
        let (send, received) = mpsc::sync_channel(1024);
        thru.set_capture(Capture {
            send,
            started: Instant::now(),
            dropped: Arc::default(),
        });
        thru.set_arp(Arp {
            mode: ArpMode::Up,
            step: Duration::from_millis(10),
            octaves: 1,
        });
        thru.play([0x90, 60, 100]);
        thru.play([0x90, 64, 100]);
        std::thread::sleep(Duration::from_millis(120));
        let notes = started(&received);
        assert!(notes.len() >= 5, "clock produced {notes:?}");
        assert!(notes.windows(2).all(|pair| pair[0] != pair[1]), "{notes:?}");
        thru.set_arp(Arp::default());
        // Turning it off releases the phrase and lets the thread exit.
        std::thread::sleep(Duration::from_millis(150));
        assert!(thru.live().notes.is_empty());
        assert!(thru.live().clock.is_none());
        // Plain thru again: notes pass and are returned for capture.
        assert_eq!(thru.play([0x90, 60, 100]), Some([0x90, 60, 100]));
    }
    #[test]
    fn validates_message_lengths_and_data_bytes() {
        assert_eq!(channel_message(&[0xc2, 12]), Some([0xc2, 12, 0]));
        assert_eq!(channel_message(&[0x92, 60, 90]), Some([0x92, 60, 90]));
        for bytes in [&[0x90, 60][..], &[0xc0, 4, 5], &[0x90, 128, 9], &[]] {
            assert!(channel_message(bytes).is_none());
        }
    }

    #[test]
    fn device_names_ignore_alsa_client_numbers() {
        assert!(same_device(
            "Keystation 49:Keystation 49 MIDI 1 20:0",
            "Keystation 49:Keystation 49 MIDI 1 24:0"
        ));
        assert!(same_device("Port 1", "Port 1"));
        assert!(!same_device("Port 1", "Port 2"));
        assert!(!same_device("Synth A 20:0", "Synth B 20:0"));
    }

    fn synth() -> (Target, mpsc::Receiver<song::Packet>) {
        let (send, receive) = mpsc::channel();
        (Target::Synth(send), receive)
    }

    fn sent(receive: &mpsc::Receiver<song::Packet>) -> Vec<[u8; 3]> {
        receive.try_iter().map(|packet| packet.bytes).collect()
    }

    #[test]
    fn thru_rechannels_and_releases_the_old_route_on_switch() {
        let thru = Thru::default();
        let (old, old_out) = synth();
        thru.route(Some(old), 2);
        assert_eq!(thru.play([0x98, 60, 90]), Some([0x92, 60, 90]));
        thru.play([0xb8, 64, 127]);
        thru.play([0xe8, 0, 80]);
        thru.play([0xb8, 1, 40]);
        thru.play([0xb8, 1, 0]);
        assert_eq!(sent(&old_out).len(), 5);
        let (new, new_out) = synth();
        thru.route(Some(new), 5);
        // Note, sustain and bend are released on the old route and channel only.
        assert_eq!(
            sent(&old_out),
            [[0x82, 60, 0], [0xb2, 64, 0], [0xe2, 0, 64]]
        );
        assert!(sent(&new_out).is_empty());
        assert_eq!(thru.play([0x90, 62, 1]), Some([0x95, 62, 1]));
        assert_eq!(sent(&new_out), [[0x95, 62, 1]]);
    }

    #[test]
    fn thru_forgets_notes_ended_by_the_controller() {
        let thru = Thru::default();
        let (target, out) = synth();
        thru.route(Some(target), 0);
        thru.play([0x90, 60, 90]);
        thru.play([0x90, 60, 0]);
        thru.play([0x90, 64, 90]);
        thru.play([0xb0, 123, 0]);
        thru.play([0xe0, 0, 90]);
        thru.play([0xb0, 121, 0]);
        let _ = sent(&out);
        assert!(thru.release().is_empty());
        // Program change and channel pressure keep their two-byte length.
        thru.play([0xc3, 7, 0]);
        assert_eq!(out.try_recv().unwrap().len, 2);
    }
}
