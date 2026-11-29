//! Microphone and audio-interface capture.
//!
//! The real-time callback never allocates, locks, or touches the disk: it fills
//! preallocated buffers taken from a free list and hands them to a writer thread
//! that streams a 32-bit float WAV. Buffers return to the free list after
//! writing. If the writer falls behind, the callback counts dropped frames
//! instead of blocking the audio driver.

use crate::song::Result;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::{
    io::{BufWriter, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

/// Samples per transfer buffer (interleaved), enough for large driver periods.
const BUFFER_SAMPLES: usize = 16_384;
/// About three seconds of headroom at 48 kHz stereo before frames are dropped.
const BUFFERS: usize = 24;
/// Matches the per-file decode limit in `Wave::decode`.
pub const MAX_FRAMES: u64 = 32 * 1024 * 1024;
const UNSET: i64 = i64::MIN;

pub struct InputDevice {
    pub device: cpal::Device,
    pub name: String,
    /// IMPROVEMENT: position among devices with the same name, so two identical
    /// interfaces stay distinguishable (cpal 0.15 exposes no stable device id).
    pub ordinal: usize,
    pub channels: u16,
}

/// Lists capture devices that report a usable default configuration.
pub fn input_devices() -> Result<Vec<InputDevice>> {
    let mut devices: Vec<InputDevice> = Vec::new();
    for device in cpal::default_host().input_devices()? {
        let Ok(name) = device.name() else { continue };
        let Ok(config) = device.default_input_config() else {
            continue;
        };
        if config.channels() > 0 {
            let ordinal = devices.iter().filter(|other| other.name == name).count();
            devices.push(InputDevice {
                channels: config.channels(),
                device,
                name,
                ordinal,
            });
        }
    }
    Ok(devices)
}

/// Finds the device chosen earlier by name and ordinal.
pub fn find_input(name: &str, ordinal: usize) -> Result<InputDevice> {
    input_devices()?
        .into_iter()
        .find(|device| device.name == name && device.ordinal == ordinal)
        .ok_or_else(|| "The audio input is no longer available. Refresh Devices.".into())
}

/// Settings key for a device's latency compensation.
pub fn latency_key(name: &str, ordinal: usize) -> String {
    format!("input-latency-ms.{name}#{ordinal}")
}

/// IMPROVEMENT: a capture stream that only measures level, so input gain can be set
/// before and during the count-in. It is closed while a take records the device.
pub struct InputMeter {
    _stream: cpal::Stream,
    peak: Arc<AtomicU32>,
}

impl InputMeter {
    pub fn start(device: &cpal::Device, routing: Routing) -> Result<Self> {
        let supported = input_config(device, routing)?;
        let channels = usize::from(supported.channels());
        let peak = Arc::new(AtomicU32::new(0));
        let shared = peak.clone();
        let stream = build_input(device, &supported, move |data| {
            let mut level = 0.0_f32;
            for frame in data.chunks_exact(channels) {
                for &sample in &frame[routing.first()..routing.first() + routing.width()] {
                    level = level.max(sample.abs());
                }
            }
            if level > f32::from_bits(shared.load(Ordering::Relaxed)) {
                shared.store(level.to_bits(), Ordering::Relaxed);
            }
        })?;
        Ok(Self {
            _stream: stream,
            peak,
        })
    }

    /// Peak level since the last call.
    pub fn take_peak(&self) -> f32 {
        f32::from_bits(self.peak.swap(0, Ordering::Relaxed))
    }
}

/// Peak as dBFS text for meters and status lines.
pub fn dbfs(peak: f32) -> String {
    if peak >= 1.0 {
        "CLIP".into()
    } else {
        format!("{:.0} dBFS", 20.0 * peak.max(1e-5).log10())
    }
}

/// Frames before the test click, to settle both streams and measure the noise floor.
const CLICK_DELAY_MICROS: i64 = 500_000;
const CLICK_MICROS: i64 = 10_000;
/// Longest round trip accepted as a measurement rather than a missed click.
const MAX_LATENCY_MICROS: i64 = 1_000_000;

/// Finds the click in `samples` (mono, `rate`), whose first sample was captured at
/// `first` micros, emitted at `click` micros on the same clock. Returns the round trip.
fn detect_click(samples: &[f32], rate: u32, first: i64, click: i64) -> Option<u64> {
    let time = |index: usize| first + (index as i64) * 1_000_000 / i64::from(rate.max(1));
    let before = samples
        .iter()
        .enumerate()
        .take_while(|&(index, _)| time(index) < click)
        .fold(0.0_f32, |floor, (_, sample)| floor.max(sample.abs()));
    let threshold = (before * 4.0).max(0.05);
    let (index, _) = samples
        .iter()
        .enumerate()
        .skip_while(|&(index, _)| time(index) < click)
        .find(|(_, sample)| sample.abs() > threshold)?;
    let latency = time(index) - click;
    (0..=MAX_LATENCY_MICROS)
        .contains(&latency)
        .then_some(latency as u64)
}

/// IMPROVEMENT: measures round-trip latency by playing a click on `output` and listening
/// for it on `input`. Both are timed on the clock recording uses, so the result is the
/// compensation a take needs: output buffering plus capture delay. Blocks for ~1.6 s.
pub fn measure_latency(
    input: &cpal::Device,
    routing: Routing,
    output: Option<&cpal::Device>,
) -> Result<u64> {
    let host = cpal::default_host();
    let default;
    let output = match output {
        Some(device) => device,
        None => {
            default = host
                .default_output_device()
                .ok_or("No audio output is available for the test click.")?;
            &default
        }
    };
    let origin = Instant::now();
    let supported = input_config(input, routing)?;
    let in_rate = supported.sample_rate().0;
    let channels = usize::from(supported.channels());
    let capacity = in_rate as usize * 3;
    let captured = Arc::new(std::sync::Mutex::new((
        Vec::<f32>::with_capacity(capacity),
        UNSET,
    )));
    let sink = captured.clone();
    let _input = build_input(input, &supported, move |data| {
        // A measurement, not a take: a missed lock only skips one buffer.
        let Ok(mut guard) = sink.try_lock() else {
            return;
        };
        let (samples, first) = &mut *guard;
        if *first == UNSET {
            let buffered = (data.len() / channels) as i64 * 1_000_000 / i64::from(in_rate);
            *first = origin.elapsed().as_micros() as i64 - buffered;
        }
        for frame in data.chunks_exact(channels) {
            if samples.len() == samples.capacity() {
                return;
            }
            let picked = &frame[routing.first()..routing.first() + routing.width()];
            samples.push(picked.iter().sum::<f32>() / picked.len() as f32);
        }
    })?;
    let out_config = output.default_output_config()?;
    let out_rate = out_config.sample_rate().0;
    let out_channels = usize::from(out_config.channels()).max(1);
    let click_at = Arc::new(AtomicI64::new(UNSET));
    let emitted = click_at.clone();
    let start_frame = (i64::from(out_rate) * CLICK_DELAY_MICROS / 1_000_000) as u64;
    let length = (i64::from(out_rate) * CLICK_MICROS / 1_000_000) as u64;
    let mut frame = 0_u64;
    let mut render = move |data: &mut [f32]| {
        let now = origin.elapsed().as_micros() as i64;
        for (index, out) in data.chunks_mut(out_channels).enumerate() {
            let position = frame + index as u64;
            if position == start_frame {
                emitted.store(
                    now + index as i64 * 1_000_000 / i64::from(out_rate),
                    Ordering::Relaxed,
                );
            }
            // A 1 kHz burst with a fast decay: easy to detect, short enough to be precise.
            let value = if (start_frame..start_frame + length).contains(&position) {
                let t = (position - start_frame) as f32 / out_rate as f32;
                0.8 * (std::f32::consts::TAU * 1000.0 * t).sin() * (-t * 300.0).exp()
            } else {
                0.0
            };
            out.fill(value);
        }
        frame += (data.len() / out_channels) as u64;
    };
    let config: cpal::StreamConfig = out_config.config();
    let error = |error| eprintln!("Latency test output error: {error}");
    macro_rules! convert {
        ($sample:ty) => {{
            let mut scratch = vec![0.0_f32; BUFFER_SAMPLES];
            output.build_output_stream(
                &config,
                move |data: &mut [$sample], _: &cpal::OutputCallbackInfo| {
                    for part in data.chunks_mut(BUFFER_SAMPLES / out_channels * out_channels) {
                        let scratch = &mut scratch[..part.len()];
                        render(scratch);
                        for (out, &value) in part.iter_mut().zip(scratch.iter()) {
                            *out = <$sample as cpal::Sample>::from_sample(value);
                        }
                    }
                },
                error,
                None,
            )
        }};
    }
    let stream = match out_config.sample_format() {
        cpal::SampleFormat::F32 => output.build_output_stream(
            &config,
            move |data: &mut [f32], _: &cpal::OutputCallbackInfo| render(data),
            error,
            None,
        ),
        cpal::SampleFormat::I16 => convert!(i16),
        cpal::SampleFormat::U16 => convert!(u16),
        cpal::SampleFormat::I32 => convert!(i32),
        cpal::SampleFormat::F64 => convert!(f64),
        other => return Err(format!("Unsupported output sample format {other}.").into()),
    }?;
    stream.play()?;
    thread::sleep(std::time::Duration::from_millis(1600));
    drop(stream);
    drop(_input);
    let click = click_at.load(Ordering::Relaxed);
    let guard = captured
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (samples, first) = &*guard;
    if click == UNSET || *first == UNSET {
        return Err("The test click could not be played or recorded.".into());
    }
    detect_click(samples, in_rate, *first, click).ok_or_else(|| {
        "No click was heard. Loop the output into the selected input, or hold the microphone \
         near a speaker, and raise the volume."
            .into()
    })
}

/// Which device channels a take records. Channels are zero-based.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Routing {
    Mono(u16),
    Stereo(u16),
}

impl Routing {
    pub fn options(channels: u16) -> Vec<Self> {
        let pairs = (0..channels / 2).map(|pair| Self::Stereo(pair * 2));
        pairs.chain((0..channels).map(Self::Mono)).collect()
    }

    pub fn label(self) -> String {
        match self {
            Self::Mono(first) => format!("Input {}", first + 1),
            Self::Stereo(first) => format!("Inputs {}–{}", first + 1, first + 2),
        }
    }

    fn first(self) -> usize {
        match self {
            Self::Mono(first) | Self::Stereo(first) => usize::from(first),
        }
    }

    fn width(self) -> usize {
        match self {
            Self::Mono(_) => 1,
            Self::Stereo(_) => 2,
        }
    }
}

/// Picks the selected channels out of interleaved device frames into `out`.
/// Returns the number of frames consumed from `data`, bounded by `out`'s spare capacity.
fn route(data: &[f32], channels: usize, routing: Routing, out: &mut Vec<f32>) -> usize {
    let width = routing.width();
    let room = (out.capacity() - out.len()) / width;
    let frames = (data.len() / channels).min(room);
    for frame in data.chunks_exact(channels).take(frames) {
        out.extend_from_slice(&frame[routing.first()..routing.first() + width]);
    }
    frames
}

pub struct AudioTake {
    pub path: PathBuf,
    pub rate: u32,
    pub frames: u64,
    pub dropped: u64,
    pub truncated: bool,
    /// Micros from the shared origin to the take's first sample, if any arrived.
    pub first_sample: Option<i64>,
}

struct Shared {
    peak: AtomicU32,
    dropped: AtomicU64,
    first_sample: AtomicI64,
}

pub struct AudioRecorder {
    stream: Option<cpal::Stream>,
    writer: Option<thread::JoinHandle<std::result::Result<(u64, bool), String>>>,
    shared: Arc<Shared>,
    path: PathBuf,
    rate: u32,
}

/// Where new takes go: beside a saved project, otherwise in the user's home folder.
pub fn take_folder(project: Option<&Path>) -> PathBuf {
    if let Some(project) = project {
        let parent = project
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let stem = project.file_stem().unwrap_or_default().to_string_lossy();
        return parent.join(format!("{stem} Audio"));
    }
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(format!("{} Recordings", crate::edition::current().name))
}

/// Creates a new, never-overwritten WAV file in `folder`.
fn create_take(folder: &Path) -> Result<(PathBuf, std::fs::File)> {
    std::fs::create_dir_all(folder)?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs());
    for attempt in 0..1000 {
        let path = folder.join(format!("Audio take {stamp}-{attempt}.wav"));
        match std::fs::File::create_new(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err("Could not choose a new audio take filename.".into())
}

/// State owned by the driver callback.
struct Feed {
    current: Option<Vec<f32>>,
    full_tx: mpsc::SyncSender<Vec<f32>>,
    free_rx: mpsc::Receiver<Vec<f32>>,
    shared: Arc<Shared>,
    routing: Routing,
    channels: usize,
    rate: u32,
    origin: Instant,
}

impl Feed {
    /// Runs on the audio thread: no allocation, locking, or blocking.
    fn push(&mut self, data: &[f32]) {
        let shared = &self.shared;
        if shared.first_sample.load(Ordering::Relaxed) == UNSET {
            // The driver captured this buffer before the callback ran.
            let buffered = (data.len() / self.channels) as i128 * 1_000_000 / i128::from(self.rate);
            let now = self.origin.elapsed().as_micros() as i128;
            let first = (now - buffered).clamp(i128::from(i64::MIN + 1), i128::from(i64::MAX));
            shared.first_sample.store(first as i64, Ordering::Relaxed);
        }
        // Meter only the routed channels, matching InputMeter and the recorded file.
        let (first, width) = (self.routing.first(), self.routing.width());
        let peak = data
            .chunks_exact(self.channels)
            .flat_map(|frame| &frame[first..first + width])
            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
        if peak > f32::from_bits(shared.peak.load(Ordering::Relaxed)) {
            shared.peak.store(peak.to_bits(), Ordering::Relaxed);
        }
        let mut rest = data;
        while rest.len() >= self.channels {
            let Some(mut buffer) = self.current.take().or_else(|| self.free_rx.try_recv().ok())
            else {
                let lost = (rest.len() / self.channels) as u64;
                shared.dropped.fetch_add(lost, Ordering::Relaxed);
                return;
            };
            let frames = route(rest, self.channels, self.routing, &mut buffer);
            rest = &rest[frames * self.channels..];
            if buffer.len() + width <= buffer.capacity() {
                self.current = Some(buffer);
                continue;
            }
            // Only full buffers are queued, so tiny driver periods cannot exhaust the pool.
            match self.full_tx.try_send(buffer) {
                Ok(()) => {}
                Err(mpsc::TrySendError::Full(mut buffer)) => {
                    let lost = (buffer.len() / width) as u64;
                    shared.dropped.fetch_add(lost, Ordering::Relaxed);
                    buffer.clear();
                    self.current = Some(buffer);
                }
                // The writer failed; finish() reports its error.
                Err(mpsc::TrySendError::Disconnected(_)) => return,
            }
        }
    }
}

impl Drop for Feed {
    /// Runs when the stream is dropped (off the audio thread): keep the partial tail.
    fn drop(&mut self) {
        if let Some(buffer) = self.current.take().filter(|buffer| !buffer.is_empty()) {
            let _ = self.full_tx.send(buffer);
        }
    }
}

/// Builds and starts an input stream that hands `f32` samples to `process`.
/// Integer formats are converted in bounded chunks through a scratch buffer that is
/// allocated once, so the driver callback itself never allocates.
fn build_input(
    device: &cpal::Device,
    supported: &cpal::SupportedStreamConfig,
    mut process: impl FnMut(&[f32]) + Send + 'static,
) -> Result<cpal::Stream> {
    let config: cpal::StreamConfig = supported.config();
    let channels = usize::from(supported.channels()).max(1);
    let chunk = (BUFFER_SAMPLES / channels).max(1) * channels;
    let error = |error| eprintln!("Audio input error: {error}");
    macro_rules! convert {
        ($sample:ty) => {{
            let mut scratch: Vec<f32> = Vec::with_capacity(chunk);
            device.build_input_stream(
                &config,
                move |data: &[$sample], _: &cpal::InputCallbackInfo| {
                    for part in data.chunks(chunk) {
                        scratch.clear();
                        scratch.extend(
                            part.iter()
                                .map(|&s| <f32 as cpal::FromSample<$sample>>::from_sample_(s)),
                        );
                        process(&scratch);
                    }
                },
                error,
                None,
            )
        }};
    }
    let stream = match supported.sample_format() {
        cpal::SampleFormat::F32 => device.build_input_stream(
            &config,
            move |data: &[f32], _: &cpal::InputCallbackInfo| process(data),
            error,
            None,
        ),
        cpal::SampleFormat::I16 => convert!(i16),
        cpal::SampleFormat::U16 => convert!(u16),
        cpal::SampleFormat::I32 => convert!(i32),
        cpal::SampleFormat::I8 => convert!(i8),
        cpal::SampleFormat::U8 => convert!(u8),
        cpal::SampleFormat::F64 => convert!(f64),
        other => return Err(format!("Unsupported input sample format {other}.").into()),
    }
    .map_err(|error| format!("Could not open the audio input: {error}"))?;
    stream
        .play()
        .map_err(|error| format!("Could not start the audio input: {error}"))?;
    Ok(stream)
}

/// Checks a device's default configuration against the requested routing.
fn input_config(device: &cpal::Device, routing: Routing) -> Result<cpal::SupportedStreamConfig> {
    let supported = device.default_input_config()?;
    let channels = usize::from(supported.channels());
    if channels == 0 || channels > 256 {
        return Err("The audio input reports an unusable channel count.".into());
    }
    if routing.first() + routing.width() > channels {
        return Err("The selected input channels are not available on this device.".into());
    }
    Ok(supported)
}

/// Streams 32-bit float PCM to a WAV file in whole buffers.
/// IMPROVEMENT: replaces per-sample `hound` writes; sizes are patched in on finish.
struct FloatWav {
    file: BufWriter<std::fs::File>,
    channels: u16,
    bytes: Vec<u8>,
}

impl FloatWav {
    fn new(file: std::fs::File, channels: u16, rate: u32) -> std::io::Result<Self> {
        let mut file = BufWriter::with_capacity(1 << 20, file);
        let align = u32::from(channels) * 4;
        let mut header = Vec::with_capacity(44);
        header.extend(b"RIFF\0\0\0\0WAVEfmt ");
        header.extend(16_u32.to_le_bytes());
        header.extend(3_u16.to_le_bytes()); // WAVE_FORMAT_IEEE_FLOAT
        header.extend(channels.to_le_bytes());
        header.extend(rate.to_le_bytes());
        header.extend((rate * align).to_le_bytes());
        header.extend((align as u16).to_le_bytes());
        header.extend(32_u16.to_le_bytes());
        header.extend(b"data\0\0\0\0");
        file.write_all(&header)?;
        Ok(Self {
            file,
            channels,
            bytes: Vec::with_capacity(BUFFER_SAMPLES * 4),
        })
    }

    fn write(&mut self, samples: &[f32]) -> std::io::Result<()> {
        self.bytes.clear();
        for sample in samples {
            self.bytes.extend_from_slice(&sample.to_le_bytes());
        }
        self.file.write_all(&self.bytes)
    }

    /// Patches the RIFF and data sizes and syncs the file to disk.
    fn finish(mut self, frames: u64) -> std::io::Result<()> {
        let data = u32::try_from(frames * u64::from(self.channels) * 4)
            .map_err(|_| std::io::Error::other("audio take exceeds the WAV size limit"))?;
        self.file.flush()?;
        let mut file = self.file.into_inner().map_err(|error| error.into_error())?;
        file.seek(SeekFrom::Start(4))?;
        file.write_all(&(36 + data).to_le_bytes())?;
        file.seek(SeekFrom::Start(40))?;
        file.write_all(&data.to_le_bytes())?;
        file.sync_all()
    }
}

impl AudioRecorder {
    /// Opens `device`, starts capture, and timestamps the first sample against `origin`.
    pub fn start(
        device: &cpal::Device,
        routing: Routing,
        folder: &Path,
        origin: Instant,
    ) -> Result<Self> {
        let supported = input_config(device, routing)?;
        let channels = usize::from(supported.channels());
        let rate = supported.sample_rate().0;
        let (path, file) = create_take(folder)?;
        let mut wav = match FloatWav::new(file, routing.width() as u16, rate) {
            Ok(wav) => wav,
            Err(error) => {
                let _ = std::fs::remove_file(&path);
                return Err(error.into());
            }
        };
        let (full_tx, full_rx) = mpsc::sync_channel::<Vec<f32>>(BUFFERS);
        let (free_tx, free_rx) = mpsc::sync_channel::<Vec<f32>>(BUFFERS);
        for _ in 0..BUFFERS {
            free_tx
                .send(Vec::with_capacity(BUFFER_SAMPLES))
                .map_err(|_| "Audio buffer setup failed.")?;
        }
        let shared = Arc::new(Shared {
            peak: AtomicU32::new(0),
            dropped: AtomicU64::new(0),
            first_sample: AtomicI64::new(UNSET),
        });
        let width = routing.width() as u64;
        let writer = thread::Builder::new()
            .name("audio-take-writer".into())
            .spawn(move || -> std::result::Result<(u64, bool), String> {
                let mut written = 0_u64;
                let mut truncated = false;
                let failed =
                    |error: std::io::Error| format!("Writing the audio take failed: {error}");
                // Ends when the stream, and with it the callback's sender, is dropped.
                for mut buffer in full_rx {
                    let frames = buffer.len() as u64 / width;
                    let keep = frames.min(MAX_FRAMES - written);
                    wav.write(&buffer[..(keep * width) as usize])
                        .map_err(failed)?;
                    written += keep;
                    truncated |= keep < frames;
                    buffer.clear();
                    let _ = free_tx.try_send(buffer);
                }
                wav.finish(written).map_err(failed)?;
                Ok((written, truncated))
            })?;
        let mut feed = Feed {
            current: None,
            full_tx,
            free_rx,
            shared: shared.clone(),
            routing,
            channels,
            rate,
            origin,
        };
        let stream = match build_input(device, &supported, move |data| feed.push(data)) {
            Ok(stream) => stream,
            Err(error) => {
                // The callback (and its sender) were dropped, so the writer exits.
                let _ = writer.join();
                let _ = std::fs::remove_file(&path);
                return Err(error);
            }
        };
        Ok(Self {
            stream: Some(stream),
            writer: Some(writer),
            shared,
            path,
            rate,
        })
    }

    /// Peak level since the last call, from 0.0 to 1.0 (or above when clipping).
    pub fn take_peak(&self) -> f32 {
        f32::from_bits(self.shared.peak.swap(0, Ordering::Relaxed))
    }

    /// Peak level without resetting it, for a second display of the same reading.
    pub fn peek_peak(&self) -> f32 {
        f32::from_bits(self.shared.peak.load(Ordering::Relaxed))
    }

    pub fn finish(mut self) -> Result<AudioTake> {
        // Dropping the stream stops the driver callback and closes the writer's queue.
        drop(self.stream.take());
        let written = self
            .writer
            .take()
            .ok_or("Audio take writer already finished.")?
            .join()
            .map_err(|_| "The audio take writer stopped unexpectedly.".to_string())
            .and_then(|result| result);
        let (frames, truncated) = match written {
            Ok(written) => written,
            Err(error) => {
                // A failed writer leaves an unreadable header behind.
                let _ = std::fs::remove_file(&self.path);
                return Err(error.into());
            }
        };
        let first = self.shared.first_sample.load(Ordering::Relaxed);
        Ok(AudioTake {
            path: self.path.clone(),
            rate: self.rate,
            frames,
            dropped: self.shared.dropped.load(Ordering::Relaxed),
            truncated,
            first_sample: (first != UNSET).then_some(first),
        })
    }
}

impl Drop for AudioRecorder {
    fn drop(&mut self) {
        drop(self.stream.take());
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

/// Where a finished take belongs on the timeline.
#[derive(Debug, PartialEq, Eq)]
pub struct Placement {
    /// Song time of the clip start, in micros.
    pub start_micros: u64,
    /// Frames trimmed from the take's beginning (count-in and latency).
    pub trim_frames: u32,
}

/// Places a take recorded from `offset` (song micros) after a count-in of `lead`
/// micros. `first_sample` is the first captured sample relative to the moment
/// the count-in started, and `latency` shifts the take earlier.
pub fn place_take(
    offset: u64,
    lead: u64,
    first_sample: i64,
    latency: u64,
    rate: u32,
    frames: u64,
) -> Option<Placement> {
    // Song-relative time of the first captured sample.
    let at = i128::from(first_sample) - i128::from(lead) - i128::from(latency);
    let (start, trim) = if at >= 0 {
        (u128::from(offset) + at as u128, 0)
    } else {
        (
            u128::from(offset),
            (-at) as u128 * u128::from(rate) / 1_000_000,
        )
    };
    if trim >= u128::from(frames) {
        return None;
    }
    Some(Placement {
        start_micros: u64::try_from(start).ok()?,
        trim_frames: u32::try_from(trim).ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn click_is_found_after_the_noise_floor_and_bounded() {
        let rate = 1000; // 1 ms per sample keeps the arithmetic readable
        let mut samples = vec![0.01_f32; 2000];
        samples[700] = 0.6; // echo of the click played at 500 ms
                            // Recording started 100 ms before the clock origin's 0.
        assert_eq!(
            detect_click(&samples, rate, -100_000, 500_000),
            Some(100_000)
        );
        // Silence: nothing above the 0.05 floor.
        assert_eq!(detect_click(&[0.0; 2000], rate, 0, 500_000), None);
        // A loud pre-click floor raises the threshold above a weak echo.
        let mut noisy = vec![0.2_f32; 2000];
        noisy[900] = 0.5;
        assert_eq!(detect_click(&noisy, rate, 0, 500_000), None);
        noisy[900] = 0.9;
        assert_eq!(detect_click(&noisy, rate, 0, 500_000), Some(400_000));
    }

    #[test]
    fn float_wav_writer_output_reopens_with_headroom() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("take.wav");
        let mut wav = FloatWav::new(std::fs::File::create(&path).unwrap(), 2, 48_000).unwrap();
        wav.write(&[0.25, -0.25, 2.0, -3.0]).unwrap();
        wav.write(&[0.5, 0.5]).unwrap();
        wav.finish(3).unwrap();
        let wave = crate::wave::Wave::open(&path).unwrap();
        assert_eq!(wave.rate, 48_000);
        assert_eq!(wave.samples, vec![[0.25, -0.25], [2.0, -3.0], [0.5, 0.5]]);
    }

    #[test]
    fn routing_lists_pairs_then_single_channels() {
        assert_eq!(Routing::options(1), vec![Routing::Mono(0)]);
        assert_eq!(
            Routing::options(4),
            vec![
                Routing::Stereo(0),
                Routing::Stereo(2),
                Routing::Mono(0),
                Routing::Mono(1),
                Routing::Mono(2),
                Routing::Mono(3)
            ]
        );
        assert_eq!(Routing::Stereo(2).label(), "Inputs 3–4");
    }

    #[test]
    fn route_extracts_channels_within_capacity() {
        let data = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0];
        let mut out = Vec::with_capacity(2);
        assert_eq!(route(&data, 3, Routing::Mono(1), &mut out), 2);
        assert_eq!(out, vec![2.0, 5.0]);
        let mut out = Vec::with_capacity(8);
        assert_eq!(route(&data, 3, Routing::Stereo(1), &mut out), 3);
        assert_eq!(out, vec![2.0, 3.0, 5.0, 6.0, 8.0, 9.0]);
    }

    #[test]
    fn count_in_and_latency_trim_the_take_start() {
        // Audio arrived 5 ms after the count-in began; one bar of 2 s count-in; 20 ms latency.
        let placed = place_take(1_000_000, 2_000_000, 5_000, 20_000, 48_000, 500_000).unwrap();
        assert_eq!(placed.start_micros, 1_000_000);
        assert_eq!(placed.trim_frames, 96_720);
        // A late-starting device moves the clip later instead of trimming.
        let placed = place_take(0, 0, 30_000, 10_000, 48_000, 10).unwrap();
        assert_eq!(
            placed,
            Placement {
                start_micros: 20_000,
                trim_frames: 0
            }
        );
        // A take shorter than the count-in has nothing to keep.
        assert!(place_take(0, 2_000_000, 0, 0, 48_000, 1_000).is_none());
    }

    fn feed(buffers: usize, capacity: usize) -> (Feed, mpsc::Receiver<Vec<f32>>) {
        let (full_tx, full_rx) = mpsc::sync_channel(1);
        let (free_tx, free_rx) = mpsc::sync_channel(buffers);
        for _ in 0..buffers {
            free_tx.send(Vec::with_capacity(capacity)).unwrap();
        }
        std::mem::forget(free_tx);
        let shared = Arc::new(Shared {
            peak: AtomicU32::new(0),
            dropped: AtomicU64::new(0),
            first_sample: AtomicI64::new(UNSET),
        });
        let feed = Feed {
            current: None,
            full_tx,
            free_rx,
            shared,
            routing: Routing::Mono(1),
            channels: 2,
            rate: 1_000_000,
            origin: Instant::now(),
        };
        (feed, full_rx)
    }

    #[test]
    fn feed_queues_full_buffers_and_keeps_the_tail() {
        let (mut feed, full) = feed(2, 4);
        feed.push(&[0.0, 0.1, 0.0, -0.5, 0.0, 0.3]);
        assert!(
            full.try_recv().is_err(),
            "partial buffers stay on the audio thread"
        );
        assert_eq!(
            f32::from_bits(feed.shared.peak.load(Ordering::Relaxed)),
            0.5
        );
        assert_ne!(feed.shared.first_sample.load(Ordering::Relaxed), UNSET);
        feed.push(&[0.0, 0.2, 0.0, 0.4]);
        assert_eq!(full.try_recv().unwrap(), vec![0.1, -0.5, 0.3, 0.2]);
        drop(feed);
        assert_eq!(full.try_recv().unwrap(), vec![0.4]);
    }

    #[test]
    fn feed_peak_ignores_unrouted_channels() {
        // Routing::Mono(1) records the second channel; a hot first channel must not show.
        let (mut feed, _full) = feed(2, 4);
        feed.push(&[0.9, 0.2, -1.0, 0.1]);
        assert_eq!(
            f32::from_bits(feed.shared.peak.load(Ordering::Relaxed)),
            0.2
        );
    }

    #[test]
    fn feed_counts_frames_dropped_when_the_writer_lags() {
        let (mut feed, full) = feed(2, 2);
        let shared = feed.shared.clone();
        // Fills the single queue slot, then a second buffer that cannot be queued.
        feed.push(&[0.0, 1.0, 0.0, 2.0, 0.0, 3.0, 0.0, 4.0]);
        assert_eq!(shared.dropped.load(Ordering::Relaxed), 2);
        assert_eq!(full.try_recv().unwrap(), vec![1.0, 2.0]);
        drop(feed);
        assert!(full.try_recv().is_err());
    }

    #[test]
    fn take_files_are_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let (a, _) = create_take(dir.path()).unwrap();
        let (b, _) = create_take(dir.path()).unwrap();
        assert_ne!(a, b);
        assert_eq!(
            take_folder(Some(Path::new("/music/song.nds"))),
            PathBuf::from("/music/song Audio")
        );
    }
}
