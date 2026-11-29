use crate::{audio, song, song::Result};
use midir::{Ignore, MidiInput, MidiInputConnection, MidiInputPort};
use std::{
    collections::BTreeSet,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Arc, Mutex, PoisonError,
    },
    time::Instant,
};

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
        sent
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

    /// Plays a controller message on the routed channel and returns it as played.
    pub fn play(&self, mut bytes: [u8; 3]) -> [u8; 3] {
        let mut live = self.live();
        let kind = bytes[0] & 0xf0;
        bytes[0] = kind | live.channel;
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
        bytes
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

pub struct Recording {
    dropped: Arc<AtomicUsize>,
    started: Instant,
    connection: Option<MidiInputConnection<()>>,
    received: mpsc::Receiver<(u64, [u8; 3])>,
}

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
        let connection = midi
            .connect(
                port,
                "Composer input",
                move |_, bytes, _| {
                    if let Some(message) = channel_message(bytes) {
                        let message = thru.play(message);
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
        assert_eq!(thru.play([0x98, 60, 90]), [0x92, 60, 90]);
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
        assert_eq!(thru.play([0x90, 62, 1]), [0x95, 62, 1]);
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
