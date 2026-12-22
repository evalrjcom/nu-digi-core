use crate::song::{Packet, Result, Timeline};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use midir::{MidiOutput, MidiOutputPort};
use rustysynth::{SoundFont, Synthesizer, SynthesizerSettings};
use std::{
    fs::File,
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub struct Output {
    pub port: MidiOutputPort,
    pub name: String,
    pub sound_blaster: bool,
}

pub fn outputs() -> Result<Vec<Output>> {
    let midi = MidiOutput::new(crate::edition::current().name)?;
    Ok(midi
        .ports()
        .into_iter()
        .filter_map(|port| {
            let name = midi.port_name(&port).ok()?;
            let sound_blaster = is_sound_blaster(&name);
            Some(Output {
                port,
                name,
                sound_blaster,
            })
        })
        .collect())
}

/// One open MIDI output shared by song playback and the virtual piano. Windows WinMM
/// drivers (including Microsoft GS Wavetable Synth) may refuse a second open of the same
/// port, so the studio keeps a single connection and both users lock it per message.
pub type SharedMidiOut = Arc<std::sync::Mutex<midir::MidiOutputConnection>>;

pub fn connect_output(port: &MidiOutputPort) -> Result<SharedMidiOut> {
    let connection = MidiOutput::new(crate::edition::current().name)?
        .connect(port, "Composer output")
        .map_err(|err| err.to_string())?;
    Ok(Arc::new(std::sync::Mutex::new(connection)))
}

/// Sends one message; a poisoned lock still holds a usable connection.
pub fn send_midi(output: &SharedMidiOut, bytes: &[u8]) -> Result<()> {
    output
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .send(bytes)
        .map_err(|err| err.to_string().into())
}

/// Microsoft's built-in General MIDI synthesizer on Windows.
pub fn is_gs_wavetable(name: &str) -> bool {
    name.to_ascii_lowercase().contains("gs wavetable")
}

pub fn is_sound_blaster(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "sound blaster",
        "soundblaster",
        "sb live",
        "sblive",
        "soundfont",
        "audigy",
        "emu10k",
        "awe32",
        "awe64",
        "ca0106",
        "creative technology",
    ]
    .iter()
    .any(|term| name.contains(term))
}

pub struct SoundDevice {
    pub device: cpal::Device,
    pub name: String,
}

pub fn sound_devices() -> Result<Vec<SoundDevice>> {
    Ok(cpal::default_host()
        .output_devices()?
        .filter_map(|device| {
            let name = device.name().ok()?;
            Some(SoundDevice { device, name })
        })
        .collect())
}

pub fn load_font(path: &Path) -> Result<Arc<SoundFont>> {
    Ok(Arc::new(SoundFont::new(&mut File::open(path)?)?))
}

/// Upper bound on how long a hybrid MIDI worker waits for the audio callback to
/// apply a seek before it trusts the clock again.
const SEEK_ACK_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Default)]
pub struct Progress {
    pub position: AtomicU64,
    pub done: AtomicBool,
    pub paused: AtomicBool,
    loops: AtomicU64,
    // Repositions applied by the audio callback; lets a hybrid MIDI worker tell
    // whether `position` already reflects a seek it requested.
    seeks: AtomicU64,
}

enum Backend {
    Software {
        _stream: cpal::Stream,
    },
    Hardware {
        stop: Arc<AtomicBool>,
        worker: Option<JoinHandle<()>>,
    },
}

pub struct PlaybackEdit {
    pub timeline: Timeline,
    pub messages: Vec<Packet>,
    // Routing or tempo changes need a fresh note/controller state at the same musical tick.
    pub reposition: Option<u64>,
}

/// Memory the audio callback has finished with, returned for deallocation off the RT thread.
struct Retired {
    _timeline: Timeline,
    _messages: Vec<Packet>,
}

/// Retired buffers the callback can hand back without allocating; beyond this the
/// callback frees in place (only if the UI thread stalls for many edits in a row).
const RETIRE_SLOTS: usize = 16;

pub struct Playback {
    pub notes: Option<std::sync::mpsc::Sender<Packet>>,
    edits: std::sync::mpsc::Sender<PlaybackEdit>,
    pub progress: Arc<Progress>,
    pub errors: std::sync::mpsc::Receiver<String>,
    /// FIX: timelines replaced inside the real-time callback come back here so their
    /// memory (packet lists, and possibly the last `Arc<Wave>` of a removed clip) is
    /// freed on the UI thread instead of inside the audio callback.
    retired: Option<std::sync::mpsc::Receiver<Retired>>,
    backend: Backend,
    audio_companion: Option<Box<Playback>>,
}

impl Drop for Playback {
    fn drop(&mut self) {
        if let Backend::Hardware { stop, worker } = &mut self.backend {
            stop.store(true, Ordering::Relaxed);
            if let Some(worker) = worker.take() {
                worker.thread().unpark();
                let _ = worker.join();
            }
        }
    }
}

struct Stem {
    synth: Synthesizer,
    filter: crate::bus::Filter,
    rack: crate::effects::Rack,
    track: usize,
}
struct Renderer {
    rack: crate::effects::Rack,
    levels: Arc<crate::effects::Levels>,
    meter_master: bool,
    stems: Vec<Stem>,
    audio_buses: Vec<(usize, crate::bus::Filter, crate::effects::Rack)>,
    master: crate::bus::Filter,
    timeline: Timeline,
    index: usize,
    frame: u64,
    rate: u32,
    release_frame: u64,
    end_frame: u64,
    released: bool,
    has_notes: bool,
    looping: bool,
}

fn frames(micros: u64, rate: u32) -> u64 {
    (u128::from(micros) * u128::from(rate) / 1_000_000).min(u128::from(u64::MAX)) as u64
}

// Playback and export share the release window so wet tails sound the same.
fn render_end(release: u64, rate: u32, looping: bool, wet: bool, has_notes: bool) -> u64 {
    release.saturating_add(if looping {
        0
    } else {
        u64::from(rate) * if wet { 4 } else { u64::from(has_notes) }
    })
}

fn has_note_packets(timeline: &Timeline) -> bool {
    timeline
        .packets
        .iter()
        .any(|packet| packet.bytes[0] & 0xf0 == 0x90 && packet.bytes[2] > 0)
}

fn is_track_local(status: u8, controller: u8) -> bool {
    matches!(status & 0xf0, 0x80 | 0x90 | 0xc0)
        || (status & 0xf0 == 0xb0 && matches!(controller, 0 | 7 | 10 | 32))
}

// Events exactly on the loop end still belong to the outgoing iteration.
/// Packets still unsent when a finished (non-looping) audio clock reached `position`.
/// A clock that stopped short of the end (stream failure) sends nothing beyond it.
fn final_tail(timeline: &Timeline, next: usize, position: u64) -> &[Packet] {
    let limit = if position >= timeline.duration {
        u64::MAX
    } else {
        position
    };
    let pending = timeline.packets.get(next..).unwrap_or_default();
    &pending[..pending.partition_point(|packet| packet.micros <= limit)]
}

fn loop_tail(timeline: &Timeline, next: usize) -> &[Packet] {
    let pending = &timeline.packets[next..];
    let end = pending.partition_point(|packet| packet.micros <= timeline.duration);
    &pending[..end]
}

impl Renderer {
    fn new(
        font: Option<&Arc<SoundFont>>,
        timeline: Timeline,
        rate: u32,
        looping: bool,
        levels: Arc<crate::effects::Levels>,
    ) -> Result<Self> {
        let mut settings = SynthesizerSettings::new(rate as i32);
        settings.block_size = 32;
        let mut stems = Vec::new();
        let has_notes = has_note_packets(&timeline);
        if font.is_none() && has_notes {
            return Err("Load an SF2 SoundFont to play the MIDI tracks.".into());
        }
        for (&track, font) in timeline
            .instrument_tracks
            .iter()
            .zip(font.into_iter().cycle())
        {
            {
                stems.push(Stem {
                    synth: Synthesizer::new(font, &settings)?,
                    filter: crate::bus::Filter::new(rate),
                    rack: crate::effects::Rack::new(rate),
                    track,
                });
            }
        }
        // A sub-sample loop still needs one frame to make progress in the callback.
        let release_frame = frames(timeline.duration, rate).max(1);
        let end_frame = render_end(
            release_frame,
            rate,
            looping,
            levels.get() != [0; 3] || timeline.buses.iter().any(|bus| bus.effects() != [0; 3]),
            has_notes,
        );
        let audio_buses = timeline
            .audio_tracks
            .iter()
            .map(|&track| {
                (
                    track,
                    crate::bus::Filter::new(rate),
                    crate::effects::Rack::new(rate),
                )
            })
            .collect();
        Ok(Self {
            audio_buses,
            rack: crate::effects::Rack::new(rate),
            levels,
            meter_master: true,
            stems,
            master: crate::bus::Filter::new(rate),
            timeline,
            index: 0,
            frame: 0,
            rate,
            release_frame,
            end_frame,
            released: false,
            has_notes,
            looping,
        })
    }

    fn dispatch(stems: &mut [Stem], p: Packet) {
        let [status, a, b] = p.bytes.map(i32::from);
        let kind = status & 0xf0;
        let target = stems.binary_search_by_key(&p.track, |stem| stem.track).ok();
        // Notes and mixer parameters on an instrument track belong to its stem.
        // Controller-only tracks still provide shared channel settings for imported MIDI.
        let local = is_track_local(p.bytes[0], p.bytes[1]);
        if let Some(index) = target.filter(|_| local) {
            stems[index]
                .synth
                .process_midi_message(status & 15, kind, a, b);
        } else if !matches!(kind, 0x80 | 0x90) {
            for stem in stems {
                stem.synth.process_midi_message(status & 15, kind, a, b);
            }
        }
    }

    fn update_end(&mut self) {
        self.end_frame = render_end(
            self.release_frame,
            self.rate,
            self.looping,
            self.levels.get() != [0; 3]
                || self
                    .timeline
                    .buses
                    .iter()
                    .any(|bus| bus.effects() != [0; 3]),
            self.has_notes,
        );
    }

    fn render(&mut self, mut left: &mut [f32], mut right: &mut [f32]) {
        // Capture live effect changes while the song is still playing.
        if !self.released {
            self.update_end();
        }
        while !left.is_empty() {
            if self.looping && self.frame >= self.end_frame {
                for stem in &mut self.stems {
                    stem.synth.reset();
                }
                self.frame = 0;
                self.index = 0;
            } else if self.frame >= self.end_frame {
                left.fill(0.0);
                right.fill(0.0);
                return;
            }

            while let Some(packet) = self.timeline.packets.get(self.index) {
                if frames(packet.micros, self.rate) > self.frame {
                    break;
                }
                Self::dispatch(&mut self.stems, *packet);
                self.index += 1;
            }
            if !self.looping && !self.released && self.frame >= self.release_frame {
                for stem in &mut self.stems {
                    // Clear held pedals before releasing voices at the end of the arrangement.
                    for channel in 0..16 {
                        for controller in [64, 66] {
                            stem.synth
                                .process_midi_message(channel, 0xb0, controller, 0);
                        }
                    }
                    stem.synth.note_off_all(false);
                }
                self.released = true;
            }

            let next_event = self
                .timeline
                .packets
                .get(self.index)
                .map_or(self.end_frame, |packet| frames(packet.micros, self.rate));
            let boundary = if self.released || self.looping {
                self.end_frame
            } else {
                self.release_frame
            };
            let count = (boundary.min(next_event) - self.frame).min(left.len() as u64) as usize;
            let (out_left, rest_left) = left.split_at_mut(count);
            let (out_right, rest_right) = right.split_at_mut(count);
            out_left.fill(0.);
            out_right.fill(0.);
            for stem in &mut self.stems {
                // A transport update may retire a generated track before the stream restarts.
                let Some(bus) = self.timeline.buses.get(stem.track) else {
                    continue;
                };
                for (l, r) in out_left.chunks_mut(256).zip(out_right.chunks_mut(256)) {
                    let mut a = [0.; 256];
                    let mut b = [0.; 256];
                    let n = l.len();
                    stem.synth.render(&mut a[..n], &mut b[..n]);
                    let effects = bus.effects();
                    if effects != [0; 3] {
                        stem.rack.process(&mut a[..n], &mut b[..n], effects);
                    }
                    bus.set_meter(stem.filter.process(&mut a[..n], &mut b[..n], bus));
                    for i in 0..n {
                        l[i] += a[i];
                        r[i] += b[i];
                    }
                }
            }
            for (track, filter, rack) in &mut self.audio_buses {
                let bus = &self.timeline.buses[*track];
                let effects = bus.effects();
                let pan = f32::from(bus.get()[3]);
                let left_gain = ((127. - pan) / 63.).min(1.);
                let right_gain = (pan / 64.).min(1.);
                for (block, (left, right)) in out_left
                    .chunks_mut(256)
                    .zip(out_right.chunks_mut(256))
                    .enumerate()
                {
                    let mut a = [0.; 256];
                    let mut b = [0.; 256];
                    let n = left.len();
                    let frame = self.frame + (block * 256) as u64;
                    for clip in self
                        .timeline
                        .clips
                        .iter()
                        .filter(|clip| clip.track == *track)
                    {
                        let time =
                            frame as f64 / f64::from(self.rate) - clip.micros as f64 / 1_000_000.;
                        if time + n as f64 / f64::from(self.rate) <= 0.
                            || time
                                >= f64::from(clip.edit.last - clip.edit.first)
                                    / f64::from(clip.wave.rate)
                        {
                            continue;
                        }
                        let start = time * f64::from(clip.wave.rate);
                        let step = f64::from(clip.wave.rate) / f64::from(self.rate);
                        for i in 0..n {
                            let frame = start + i as f64 * step;
                            if (0.0..f64::from(clip.edit.last - clip.edit.first)).contains(&frame) {
                                let position = (frame + f64::from(clip.edit.first))
                                    .min(f64::from(clip.edit.last - 1));
                                let [l, r] = clip.wave.sample(position);
                                let gain = clip.edit.level(frame);
                                a[i] += l * gain;
                                b[i] += r * gain;
                            }
                        }
                    }
                    if effects != [0; 3] {
                        rack.process(&mut a[..n], &mut b[..n], effects);
                    }
                    for i in 0..n {
                        a[i] *= left_gain;
                        b[i] *= right_gain;
                    }
                    bus.set_meter(filter.process(&mut a[..n], &mut b[..n], bus));
                    for i in 0..n {
                        left[i] += a[i];
                        right[i] += b[i];
                    }
                }
            }
            self.rack.process(out_left, out_right, self.levels.get());
            let meter = self.master.process(out_left, out_right, &self.levels.1);
            if self.meter_master {
                self.levels.1.set_meter(meter);
            }
            self.frame += count as u64;
            left = rest_left;
            right = rest_right;
        }
    }
}

impl Playback {
    pub fn is_software(&self) -> bool {
        matches!(self.backend, Backend::Software { .. })
    }

    /// Frees memory the audio callback has retired. Called on every edit and error poll.
    fn collect_retired(&self) {
        if let Some(retired) = &self.retired {
            while retired.try_recv().is_ok() {}
        }
        // The WAV companion of a MIDI-hardware playback has its own callback.
        if let Some(audio) = &self.audio_companion {
            audio.collect_retired();
        }
    }

    pub fn update(&self, update: PlaybackEdit) {
        self.collect_retired();
        if let Some(audio) = &self.audio_companion {
            let _ = audio.edits.send(PlaybackEdit {
                timeline: update.timeline.wave_only(),
                messages: Vec::new(),
                reposition: update.reposition,
            });
        }
        let _ = self.edits.send(update);
    }

    pub fn take_error(&self) -> Option<String> {
        self.collect_retired();
        self.errors
            .try_recv()
            .ok()
            .or_else(|| self.audio_companion.as_ref()?.errors.try_recv().ok())
    }

    pub fn has_audio_output(&self) -> bool {
        self.is_software() || self.audio_companion.is_some()
    }

    pub fn software(
        font: Option<&Arc<SoundFont>>,
        timeline: Timeline,
        looping: bool,
        output: Option<&SoundDevice>,
        levels: Arc<crate::effects::Levels>,
        audition: bool,
    ) -> Result<Self> {
        let default;
        let device = match output {
            Some(output) => &output.device,
            None => {
                default = cpal::default_host()
                    .default_output_device()
                    .ok_or("No default audio output is available.")?;
                &default
            }
        };
        let config = device.default_output_config()?;
        let mut renderer = Renderer::new(font, timeline, config.sample_rate().0, looping, levels)?;
        // The separate virtual piano stream must not overwrite the transport meter.
        renderer.meter_master = !audition;
        if renderer.meter_master {
            renderer.levels.1.set_meter(crate::bus::Meter::default());
        }
        for bus in &renderer.timeline.buses {
            bus.set_meter(crate::bus::Meter::default());
        }
        let progress = Arc::new(Progress::default());
        let channels = usize::from(config.channels());
        // FIX: a device reporting zero channels would make `chunks_mut(0)` panic in the callback.
        if channels == 0 {
            return Err("The audio device reports no output channels.".into());
        }
        let (error_tx, errors) = std::sync::mpsc::channel();
        // Bounded (array-backed) channel: `try_send` never allocates on the audio thread.
        let (retire_tx, retired) = std::sync::mpsc::sync_channel::<Retired>(RETIRE_SLOTS);
        let (edits, updates) = std::sync::mpsc::channel::<PlaybackEdit>();
        let (notes, note_rx) = std::sync::mpsc::channel();
        let stream_config = config.config();
        macro_rules! make_stream {
            ($sample:ty) => {{
                let state = Arc::clone(&progress);
                let retire_tx = retire_tx.clone();
                device.build_output_stream(
                    &stream_config,
                    move |out: &mut [$sample], _| {
                        if state.paused.load(Ordering::Acquire) {
                            // Keep the synth, effect history, and sample position frozen.
                            out.fill(<$sample as cpal::Sample>::from_sample(0.0_f32));
                            return;
                        }
                        for packet in note_rx.try_iter() {
                            Renderer::dispatch(&mut renderer.stems, packet);
                        }
                        let mut applied_seeks = 0_u64;
                        for mut update in updates.try_iter() {
                            if let Some(micros) = update.reposition {
                                applied_seeks += 1;
                                for stem in &mut renderer.stems {
                                    stem.synth.reset();
                                }
                                renderer.frame = frames(micros, renderer.rate);
                                renderer.released = false;
                            }
                            for packet in update.messages.drain(..) {
                                Renderer::dispatch(&mut renderer.stems, packet);
                            }
                            let old = std::mem::replace(&mut renderer.timeline, update.timeline);
                            // If every slot is full the value comes back and drops here.
                            let _ = retire_tx.try_send(Retired {
                                _timeline: old,
                                _messages: update.messages,
                            });
                            renderer.index = renderer.timeline.packets.partition_point(|p| {
                                frames(p.micros, renderer.rate) < renderer.frame
                            });
                            renderer.release_frame =
                                frames(renderer.timeline.duration, renderer.rate).max(1);
                            renderer.has_notes |= has_note_packets(&renderer.timeline);
                            renderer.update_end();
                        }
                        let mut left = [0.0; 256];
                        let mut right = [0.0; 256];
                        for chunk in out.chunks_mut(channels * 256) {
                            let count = chunk.len() / channels;
                            let before = renderer.frame;
                            renderer.render(&mut left[..count], &mut right[..count]);
                            if renderer.looping
                                && renderer.frame < before.saturating_add(count as u64)
                            {
                                state.loops.fetch_add(1, Ordering::Relaxed);
                            }
                            for (index, frame) in chunk.chunks_exact_mut(channels).enumerate() {
                                for (channel, sample) in frame.iter_mut().enumerate() {
                                    let value = match (channels, channel) {
                                        (1, _) => (left[index] + right[index]) * 0.5,
                                        (_, 0) => left[index],
                                        (_, 1) => right[index],
                                        _ => 0.0,
                                    };
                                    *sample = <$sample as cpal::Sample>::from_sample(
                                        value.clamp(-1.0, 1.0),
                                    );
                                }
                            }
                        }
                        state.position.store(
                            (u128::from(renderer.frame) * 1_000_000 / u128::from(renderer.rate))
                                as u64,
                            Ordering::Release,
                        );
                        if applied_seeks > 0 {
                            // Published after `position`, so a reader that observes the
                            // new count (Acquire) also observes the post-seek position.
                            state.seeks.fetch_add(applied_seeks, Ordering::Release);
                        }
                        state.done.store(
                            !renderer.looping && renderer.frame >= renderer.end_frame,
                            Ordering::Release,
                        );
                    },
                    move |err| {
                        let _ = error_tx.send(err.to_string());
                    },
                    None,
                )?
            }};
        }
        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => make_stream!(f32),
            cpal::SampleFormat::F64 => make_stream!(f64),
            cpal::SampleFormat::I8 => make_stream!(i8),
            cpal::SampleFormat::I32 => make_stream!(i32),
            cpal::SampleFormat::I64 => make_stream!(i64),
            cpal::SampleFormat::U8 => make_stream!(u8),
            cpal::SampleFormat::U32 => make_stream!(u32),
            cpal::SampleFormat::U64 => make_stream!(u64),
            cpal::SampleFormat::I16 => make_stream!(i16),
            cpal::SampleFormat::U16 => make_stream!(u16),
            format => return Err(format!("Unsupported audio sample format: {format}").into()),
        };
        stream.play()?;
        Ok(Self {
            notes: Some(notes),
            edits,
            progress,
            errors,
            retired: Some(retired),
            backend: Backend::Software { _stream: stream },
            audio_companion: None,
        })
    }

    pub fn hardware(
        connection: SharedMidiOut,
        timeline: Timeline,
        looping: bool,
        output: Option<&SoundDevice>,
        levels: Arc<crate::effects::Levels>,
    ) -> Result<Self> {
        let audio_companion = if timeline.audio_tracks.is_empty() {
            None
        } else {
            Some(Box::new(Self::software(
                None,
                timeline.wave_only(),
                looping,
                output,
                levels,
                false,
            )?))
        };
        let audio_clock = audio_companion.as_ref().map(|audio| audio.progress.clone());
        let (notes, note_rx) = std::sync::mpsc::channel::<Packet>();
        let stop = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::clone(&stop);
        let progress = Arc::new(Progress::default());
        let state = Arc::clone(&progress);
        let (error_tx, errors) = std::sync::mpsc::channel();
        let (edits, updates) = std::sync::mpsc::channel::<PlaybackEdit>();
        let worker = thread::Builder::new()
            .name("midi-output".into())
            .spawn(move || {
                let mut active = [false; 16];
                let silence = |connection: &SharedMidiOut, active: &mut [bool; 16]| {
                    for (channel, used) in active.iter_mut().enumerate().filter(|(_, used)| **used)
                    {
                        for (cc, value) in [(64, 0), (66, 0), (120, 0), (123, 0)] {
                            let _ = send_midi(connection, &[0xb0 | channel as u8, cc, value]);
                        }
                        *used = false;
                    }
                };
                let mut timeline = timeline;
                let mut origin = Instant::now();
                let mut offset = 0_u64;
                let mut index = 0;
                let mut audio_loops = 0;
                // Seeks sent to the audio companion, and the target/time of the newest
                // one not yet applied by its callback.
                let mut requested_seeks = 0_u64;
                let mut pending_seek: Option<(u64, Instant)> = None;
                'play: while !cancelled.load(Ordering::Relaxed) {
                    let mut elapsed = if let Some(clock) = &audio_clock {
                        let acknowledged = clock.seeks.load(Ordering::Acquire) >= requested_seeks;
                        // A stalled/broken stream must not freeze MIDI forever.
                        let stale = pending_seek
                            .is_some_and(|(_, since)| since.elapsed() > SEEK_ACK_TIMEOUT);
                        if let Some((target, _)) = pending_seek.filter(|_| !acknowledged && !stale)
                        {
                            // The callback has not applied the seek yet: the clock still
                            // shows the old position, which would burst every packet in
                            // between (or skip ahead). Hold at the requested target.
                            target
                        } else {
                            if pending_seek.take().is_some() {
                                // Loop wraps counted before the seek belong to the old run.
                                audio_loops = clock.loops.load(Ordering::Relaxed);
                            }
                            // Schedule MIDI from the WAV sample clock to avoid drift across loops.
                            let position = clock.position.load(Ordering::Acquire);
                            let loops = clock.loops.load(Ordering::Relaxed);
                            if loops != audio_loops {
                                // The PCM callback can wrap between MIDI polls. Flush events
                                // from the completed iteration before restarting MIDI at zero.
                                for packet in loop_tail(&timeline, index) {
                                    active[usize::from(packet.bytes[0] & 15)] = true;
                                    if let Err(err) =
                                        send_midi(&connection, &packet.bytes[..packet.len])
                                    {
                                        let _ = error_tx.send(err.to_string());
                                        break 'play;
                                    }
                                }
                                silence(&connection, &mut active);
                                index = 0;
                                audio_loops = loops;
                            }
                            position
                        }
                    } else {
                        offset.saturating_add(origin.elapsed().as_micros() as u64)
                    };
                    // Live notes (virtual piano during playback/recording) go out immediately.
                    for packet in note_rx.try_iter() {
                        active[usize::from(packet.bytes[0] & 15)] = true;
                        if let Err(err) = send_midi(&connection, &packet.bytes[..packet.len]) {
                            let _ = error_tx.send(err.to_string());
                            break 'play;
                        }
                    }
                    for update in updates.try_iter() {
                        if let Some(position) = update.reposition {
                            silence(&connection, &mut active);
                            if audio_clock.is_some() {
                                requested_seeks += 1;
                                pending_seek = Some((position, Instant::now()));
                            }
                            offset = position;
                            origin = Instant::now();
                            elapsed = position;
                        }
                        for packet in update.messages {
                            active[usize::from(packet.bytes[0] & 15)] = true;
                            if let Err(err) = send_midi(&connection, &packet.bytes[..packet.len]) {
                                let _ = error_tx.send(err.to_string());
                                break 'play;
                            }
                        }
                        // Preserve pending events that became due between worker polls.
                        // Only an explicit reposition may discard that interval.
                        let boundary = if update.reposition.is_some() {
                            elapsed
                        } else {
                            timeline
                                .packets
                                .get(index)
                                .map_or(elapsed, |p| p.micros.min(elapsed))
                        };
                        timeline = update.timeline;
                        index = timeline.packets.partition_point(|p| p.micros < boundary);
                    }
                    state.position.store(elapsed, Ordering::Relaxed);
                    while let Some(p) = timeline.packets.get(index).filter(|p| p.micros <= elapsed)
                    {
                        active[usize::from(p.bytes[0] & 15)] = true;
                        if let Err(err) = send_midi(&connection, &p.bytes[..p.len]) {
                            let _ = error_tx.send(err.to_string());
                            break 'play;
                        }
                        index += 1;
                    }
                    if let Some(clock) = &audio_clock {
                        // `done` is stale until a pending seek lands.
                        if pending_seek.is_none() && clock.done.load(Ordering::Acquire) {
                            // FIX (#19): the WAV clock can finish between two polls;
                            // send what became due in that last block before stopping.
                            let end = clock.position.load(Ordering::Acquire);
                            for packet in final_tail(&timeline, index, end) {
                                active[usize::from(packet.bytes[0] & 15)] = true;
                                if let Err(err) =
                                    send_midi(&connection, &packet.bytes[..packet.len])
                                {
                                    let _ = error_tx.send(err.to_string());
                                    break;
                                }
                            }
                            break;
                        }
                        thread::park_timeout(Duration::from_millis(1));
                        continue;
                    }
                    if elapsed >= timeline.duration {
                        if !looping {
                            break;
                        }
                        silence(&connection, &mut active);
                        index = 0;
                        offset = 0;
                        origin = Instant::now();
                        continue;
                    }
                    let next = timeline
                        .packets
                        .get(index)
                        .map_or(timeline.duration, |p| p.micros);
                    thread::park_timeout(Duration::from_micros(
                        next.saturating_sub(elapsed).min(2000),
                    ));
                }
                silence(&connection, &mut active);
                state.done.store(true, Ordering::Relaxed);
            })?;
        Ok(Self {
            notes: Some(notes),
            edits,
            progress,
            errors,
            retired: None,
            audio_companion,
            backend: Backend::Hardware {
                stop,
                worker: Some(worker),
            },
        })
    }
}

pub fn export_wav(
    path: &Path,
    font: Option<&Arc<SoundFont>>,
    timeline: Timeline,
    levels: Arc<crate::effects::Levels>,
) -> Result<()> {
    let renderer = Renderer::new(font, timeline, 44_100, false, levels)?;
    let frames = renderer.end_frame;
    write_wav(path, renderer, frames)
}

pub fn export_stems(
    directory: &Path,
    font: Option<&Arc<SoundFont>>,
    timeline: Timeline,
    names: &[String],
) -> Result<(std::path::PathBuf, usize)> {
    let rate = 44_100;
    let mut midi = std::collections::BTreeSet::new();
    for packet in &timeline.packets {
        if packet.bytes[0] & 0xf0 == 0x90 && packet.bytes[2] > 0 {
            midi.insert(packet.track);
        }
    }
    if font.is_none() && !midi.is_empty() {
        return Err("Load an SF2 SoundFont to export MIDI stems.".into());
    }
    let mut tracks = midi.clone();
    tracks.extend(timeline.clips.iter().map(|clip| clip.track));
    if tracks.is_empty() {
        return Err("There are no audible MIDI notes or audio clips to export.".into());
    }
    let common_frames = render_end(
        frames(timeline.duration, rate).max(1),
        rate,
        false,
        tracks
            .iter()
            .any(|&track| timeline.buses[track].effects() != [0; 3]),
        !midi.is_empty(),
    );

    // A fresh directory avoids overwrites, and TempDir cleans up failed batches.
    let output = tempfile::Builder::new()
        .prefix("Stems-")
        .tempdir_in(directory)?;
    for &track in &tracks {
        let instrument = midi.contains(&track);
        let clips: Vec<_> = timeline
            .clips
            .iter()
            .filter(|clip| clip.track == track)
            .cloned()
            .collect();
        let isolated = Timeline {
            audio_tracks: if clips.is_empty() {
                vec![]
            } else {
                vec![track]
            },
            clips,
            instrument_tracks: if instrument { vec![track] } else { vec![] },
            buses: timeline.buses.clone(),
            // Follow the mix renderer's routing. Controller-only tracks can set
            // programs and controllers globally, while notes never cross stems.
            packets: if instrument {
                timeline
                    .packets
                    .iter()
                    .filter(|packet| {
                        let [status, controller, _] = packet.bytes;
                        packet.track == track
                            || (!matches!(status & 0xf0, 0x80 | 0x90)
                                && (timeline
                                    .instrument_tracks
                                    .binary_search(&packet.track)
                                    .is_err()
                                    || !is_track_local(status, controller)))
                    })
                    .copied()
                    .collect()
            } else {
                vec![]
            },
            duration: timeline.duration,
        };
        let fallback = track
            .checked_sub(names.len())
            .and_then(|index| crate::accompaniment::ROLES.get(index))
            .map_or("Track", |(name, _)| *name);
        let name = names.get(track).map_or(fallback, String::as_str);
        let safe: String = name
            .chars()
            .take(64)
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let safe = safe.trim_matches('_');
        let path = output.path().join(format!(
            "{:02}-{}.wav",
            track + 1,
            if safe.is_empty() { "Track" } else { safe }
        ));
        // Individual tracks keep their insert processing. Master FX and gain
        // stay out of the files so the receiving mix applies them only once.
        let renderer = Renderer::new(font, isolated, rate, false, Arc::default())?;
        write_wav(&path, renderer, common_frames)?;
    }
    Ok((output.keep(), tracks.len()))
}

fn write_wav(path: &Path, mut renderer: Renderer, total_frames: u64) -> Result<()> {
    if total_frames > u64::from((u32::MAX - 64) / 4) {
        return Err("The arrangement is too long for a stereo 16-bit WAV file.".into());
    }
    let rate = renderer.rate;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = crate::song::new_temp(parent)?;
    let mut output = hound::WavWriter::new(
        // PERF: 1 MiB buffer; stem exports write several long files back to back.
        std::io::BufWriter::with_capacity(1 << 20, temp.as_file_mut()),
        hound::WavSpec {
            channels: 2,
            sample_rate: rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )?;
    let mut left = [0.0; 512];
    let mut right = [0.0; 512];
    let mut remaining = total_frames;
    while remaining > 0 {
        let count = remaining.min(left.len() as u64) as usize;
        remaining -= count as u64;
        renderer.render(&mut left[..count], &mut right[..count]);
        // PERF: hound's block writer encodes each 512-frame block into one buffer
        // instead of a checked call per sample (1.8x faster write path, identical bytes).
        let mut block = output.get_i16_writer(count as u32 * 2);
        for (&l, &r) in left[..count].iter().zip(&right) {
            block.write_sample((l.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16);
            block.write_sample((r.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16);
        }
        block.flush()?;
    }
    output.finalize()?;
    crate::song::persist(temp, path)
}

#[cfg(test)]
mod mix_tests {
    #[test]
    fn gs_wavetable_is_recognized_by_its_windows_names() {
        assert!(is_gs_wavetable("Microsoft GS Wavetable Synth"));
        assert!(is_gs_wavetable("Microsoft GS Wavetable SW Synth"));
        assert!(!is_gs_wavetable("Roland SC-55"));
    }

    use super::*;
    use crate::{effects::Levels, song::Song};

    #[test]
    fn exports_aligned_wav_tracks_without_a_soundfont() {
        use crate::wave::{Clip, Wave};
        let mut song = Song::new();
        song.add_track();
        song.add_track();
        let wave = Arc::new(Wave {
            path: "fixture.wav".into(),
            rate: 44_100,
            samples: vec![[0.2, 0.2]; 441],
            peaks: vec![0.2],
        });
        song.tracks[0].clips.push(Clip::new(0, wave.clone()));
        song.tracks[1].clips.push(Clip::new(480, wave.clone()));
        song.tracks[2].clips.push(Clip::new(0, wave));
        song.tracks[2].mute = true;
        let dir = tempfile::tempdir().unwrap();
        let names = ["same/name".into(), "same/name".into(), "muted".into()];
        let (folder, count) = export_stems(dir.path(), None, song.timeline(), &names).unwrap();
        assert_eq!(count, 2);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 2);
        let samples = |name: &str| {
            let mut wav = hound::WavReader::open(folder.join(name)).unwrap();
            assert_eq!(wav.spec().channels, 2);
            assert_eq!(wav.spec().sample_rate, 44_100);
            wav.samples::<i16>()
                .collect::<std::result::Result<Vec<_>, _>>()
                .unwrap()
        };
        let first = samples("01-same_name.wav");
        let later = samples("02-same_name.wav");
        let middle = 22_050 * 2;
        assert_eq!(first.len(), later.len());
        assert!(first[..middle].iter().any(|&x| x != 0));
        assert!(first[middle..].iter().all(|&x| x == 0));
        assert!(later[..middle].iter().all(|&x| x == 0));
        assert!(later[middle..].iter().any(|&x| x != 0));
        let (second, _) = export_stems(dir.path(), None, song.timeline(), &names).unwrap();
        assert_ne!(second, folder);
    }

    #[test]
    fn midi_export_without_a_soundfont_leaves_no_files() {
        let dir = tempfile::tempdir().unwrap();
        assert!(export_stems(dir.path(), None, Song::demo().timeline(), &[]).is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn tail_matches_playback_and_export() {
        assert_eq!(render_end(44_100, 44_100, false, false, true), 88_200);
        assert_eq!(render_end(44_100, 44_100, false, true, true), 220_500);
        assert_eq!(render_end(44_100, 44_100, true, true, true), 44_100);
        assert_eq!(render_end(u64::MAX, 44_100, false, true, true), u64::MAX);
    }

    #[test]
    #[ignore = "requires an SF2 path in NU_DIGI_SF2"]
    fn soundfont_stems_and_master_process_real_audio() {
        let font = load_font(Path::new(&std::env::var("NU_DIGI_SF2").unwrap())).unwrap();
        let mut song = Song::demo();
        song.tracks[1].set_channel(0);
        let levels = Arc::new(Levels::default());
        let render = |song: &Song| {
            let mut engine =
                Renderer::new(Some(&font), song.timeline(), 44100, false, levels.clone()).unwrap();
            let mut left = vec![0.; 44100];
            let mut right = left.clone();
            engine.render(&mut left, &mut right);
            left
        };
        let dry = render(&song);
        assert!(song.tracks.iter().all(|track| track.bus.meter().peak > 0.));
        assert!(levels.1.meter().peak > 0.);
        song.tracks[1].bus.set(10, -6, 100);
        let shaped = render(&song);
        assert!(dry.iter().zip(shaped).any(|(a, b)| (a - b).abs() > 0.001));
        let piano_level = song.tracks[0].bus.meter().peak;
        let before_fx = render(&song);
        song.tracks[1].bus.set_effect(2, 100);
        let after_fx = render(&song);
        assert!(before_fx
            .iter()
            .zip(after_fx)
            .any(|(a, b)| (a - b).abs() > 0.001));
        assert_eq!(song.tracks[0].bus.meter().peak, piano_level);
        song.tracks[1].set_setting(Some(7), 0);
        render(&song);
        assert_eq!(song.tracks[0].bus.meter().peak, piano_level);
        levels.1.set(0, 0, 0);
        assert!(render(&song).iter().all(|&sample| sample == 0.));
    }
}

#[cfg(test)]
mod loop_tests {
    use super::*;

    #[test]
    fn wav_wrap_restarts_samples_and_midi_tail_includes_the_boundary() -> Result<()> {
        let wave = Arc::new(crate::wave::Wave {
            path: std::path::PathBuf::new(),
            rate: 48_000,
            samples: vec![[0.1; 2], [0.2; 2], [0.3; 2], [0.4; 2]],
            peaks: vec![0.4],
        });
        let clip = crate::wave::Clip::new(0, wave);
        let timeline = Timeline {
            clips: vec![crate::wave::PlaybackClip {
                track: 0,
                micros: 0,
                wave: clip.wave,
                edit: clip.edit,
            }],
            audio_tracks: vec![0],
            instrument_tracks: vec![],
            buses: vec![Arc::new(crate::bus::Bus::default())],
            packets: [0, 70, 84, 85]
                .into_iter()
                .map(|micros| Packet {
                    track: 0,
                    micros,
                    bytes: [0x80, 60, 0],
                    len: 3,
                })
                .collect(),
            duration: 84,
        };
        let levels = Arc::new(crate::effects::Levels::default());
        let mut renderer = Renderer::new(None, timeline.wave_only(), 48_000, true, levels)?;
        let mut left = [0.; 6];
        let mut right = [0.; 6];
        renderer.render(&mut left[..4], &mut right[..4]);
        assert_eq!(renderer.frame, 4);
        renderer.render(&mut left[4..], &mut right[4..]);
        assert_eq!(renderer.frame, 2);
        assert!(left[0] > 0.);
        assert_eq!(left[..2], left[4..]);
        assert_eq!(right[..2], right[4..]);

        let tail = loop_tail(&timeline, 1);
        assert_eq!(tail.len(), 2);
        assert_eq!(tail[0].micros, 70);
        assert_eq!(tail[1].micros, timeline.duration);
        assert!(loop_tail(&timeline, 3).is_empty());
        Ok(())
    }
}
