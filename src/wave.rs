use crate::song::{Result, Tick};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub struct Wave {
    pub path: PathBuf,
    pub rate: u32,
    pub samples: Vec<[f32; 2]>,
    pub peaks: Vec<f32>,
}

#[derive(Clone)]
pub struct Clip {
    pub start: Tick,
    pub wave: Arc<Wave>,
    pub edit: ClipEdit,
}

#[derive(Clone)]
pub struct PlaybackClip {
    pub track: usize,
    pub micros: i128,
    pub wave: Arc<Wave>,
    pub edit: ClipEdit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipEdit {
    pub first: u32,
    pub last: u32,
    pub fade_in: u32,
    pub fade_out: u32,
    pub gain: u32,
    pub envelope: Arc<[(u32, u32)]>,
}

impl Clip {
    pub fn new(start: Tick, wave: Arc<Wave>) -> Self {
        let edit = ClipEdit::full(&wave);
        Self { start, wave, edit }
    }

    pub fn length(&self) -> u64 {
        (u64::from(self.edit.last - self.edit.first) * 1_000_000)
            .div_ceil(u64::from(self.wave.rate))
    }
}

impl ClipEdit {
    pub fn full(wave: &Wave) -> Self {
        Self {
            first: 0,
            last: wave.samples.len() as u32,
            fade_in: 0,
            fade_out: 0,
            gain: 100,
            envelope: Arc::default(),
        }
    }

    pub fn valid(&self, wave: &Wave) -> bool {
        self.first < self.last
            && self.last as usize <= wave.samples.len()
            && self.fade_in <= self.last - self.first
            && self.fade_out <= self.last - self.first
            && self.gain <= 400
            && self.envelope.len() <= 1024
            && self
                .envelope
                .iter()
                .all(|&(frame, gain)| frame as usize <= wave.samples.len() && gain <= 400)
            && self.envelope.windows(2).all(|pair| pair[0].0 < pair[1].0)
    }

    pub fn level(&self, frame: f64) -> f32 {
        let fade_in = if self.fade_in == 0 {
            1.0
        } else {
            (frame / f64::from(self.fade_in)).clamp(0., 1.)
        };
        let fade_out = if self.fade_out == 0 {
            1.0
        } else {
            ((f64::from(self.last - self.first) - frame) / f64::from(self.fade_out)).clamp(0., 1.)
        };
        let position = frame + f64::from(self.first);
        let next = self
            .envelope
            .partition_point(|&(frame, _)| f64::from(frame) <= position);
        let envelope = match (
            next.checked_sub(1).and_then(|i| self.envelope.get(i)),
            self.envelope.get(next),
        ) {
            (Some(&(a, gain_a)), Some(&(b, gain_b))) => {
                let ratio = (position - f64::from(a)) / f64::from(b - a);
                (1. - ratio) * f64::from(gain_a) + ratio * f64::from(gain_b)
            }
            (Some(&(_, gain)), None) | (None, Some(&(_, gain))) => f64::from(gain),
            (None, None) => 100.,
        };
        (fade_in.min(fade_out) * f64::from(self.gain) * envelope / 10_000.) as f32
    }
}

/// Float sources may exceed full scale; keep that headroom (the master output limits)
/// but bound it so corrupt files cannot inject huge values into the mix.
const FLOAT_HEADROOM: f32 = 16.0;

/// Session cache of decoded sources. Entries hold weak references, so audio is freed
/// when no clip or undo state uses it; size and modification time detect edits on disk.
type CacheKey = (PathBuf, u64, Option<std::time::SystemTime>);
type CacheEntry = (std::sync::Weak<Wave>, Arc<[u8]>);
static DECODED: std::sync::Mutex<Vec<(CacheKey, CacheEntry)>> = std::sync::Mutex::new(Vec::new());

fn cache_key(path: &Path) -> Result<CacheKey> {
    let path = path.canonicalize()?;
    let meta = std::fs::metadata(&path)?;
    Ok((path, meta.len(), meta.modified().ok()))
}

fn cached(key: &CacheKey) -> Option<(Arc<Wave>, Arc<[u8]>)> {
    let mut entries = DECODED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    entries.retain(|(_, (wave, _))| wave.strong_count() > 0);
    entries
        .iter()
        .find(|(entry, _)| entry == key)
        .and_then(|(_, (wave, voyl))| Some((wave.upgrade()?, voyl.clone())))
}

fn remember(key: CacheKey, wave: &Arc<Wave>, voyl: Arc<[u8]>) {
    let mut entries = DECODED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    entries.retain(|(entry, (wave, _))| wave.strong_count() > 0 && *entry != key);
    entries.push((key, (Arc::downgrade(wave), voyl)));
}

impl Wave {
    pub fn open(path: &Path) -> Result<Arc<Self>> {
        let key = cache_key(path)?;
        if let Some((wave, _)) = cached(&key) {
            return Ok(wave);
        }
        let file = std::fs::File::open(&key.0)?;
        let reader = hound::WavReader::new(BufReader::new(file))?;
        let wave = Self::decode(key.0.clone(), reader)?;
        remember(key, &wave, Arc::from([]));
        Ok(wave)
    }

    // An ORC's WAVE form is one pool holding all recorded audio in blocks.
    // `crate::orc` places those blocks on their tracks using Voyetra's `voyl` chunk.
    pub fn open_orc_pool(path: &Path) -> Result<Arc<Self>> {
        Self::try_orc_pool(path)?.ok_or_else(|| "This ORC has no embedded WAVE form.".into())
    }

    pub fn try_orc_pool(path: &Path) -> Result<Option<Arc<Self>>> {
        Ok(Self::try_orc_pool_with_cache(path)?.map(|(wave, _)| wave))
    }

    /// Reads the pool together with the raw `voyl` chunk (empty when absent).
    /// A pool already decoded this session is shared instead of decoded again.
    pub fn try_orc_pool_with_cache(path: &Path) -> Result<Option<(Arc<Self>, Vec<u8>)>> {
        let key = cache_key(path)?;
        if let Some((wave, voyl)) = cached(&key) {
            return Ok(Some((wave, voyl.to_vec())));
        }
        let found = Self::read_orc_pool(path, true)?;
        if let Some((wave, voyl)) = &found {
            remember(key, wave, Arc::from(voyl.as_slice()));
        }
        Ok(found)
    }

    fn read_orc_pool(path: &Path, want_cache: bool) -> Result<Option<(Arc<Self>, Vec<u8>)>> {
        // Bound the private chunk so a corrupt size cannot force a huge allocation.
        const MAX_CACHE: u32 = 64 * 1024 * 1024;
        let path = path.canonicalize()?;
        let mut file = BufReader::new(std::fs::File::open(&path)?);
        let limit = file.get_ref().metadata()?.len();
        let mut start = 0;
        while limit.saturating_sub(start) >= 12 {
            file.seek(SeekFrom::Start(start))?;
            let mut header = [0; 12];
            file.read_exact(&mut header)?;
            if &header[..4] != b"RIFF" {
                break;
            }
            let body = u64::from(u32::from_le_bytes(header[4..8].try_into()?));
            let length = body + 8;
            if body < 4 || length > limit - start {
                return Err("Truncated or invalid RIFF form.".into());
            }
            if &header[8..12] == b"WAVE" {
                // Skip Voyetra's private chunks using RIFF word alignment.
                let mut position = start + 12;
                let end = start + length;
                let mut format = None;
                let mut cache = Vec::new();
                // FIX: `voyl` may follow `data`; remember the audio chunk and decode it
                // after the scan instead of returning before the placement table is read.
                let mut audio: Option<(u64, [u8; 8], u32)> = None;
                while end.saturating_sub(position) >= 8 {
                    file.seek(SeekFrom::Start(position))?;
                    let mut chunk = [0; 8];
                    file.read_exact(&mut chunk)?;
                    let size = u32::from_le_bytes(chunk[4..].try_into()?);
                    let next = position + 8 + u64::from(size);
                    if next > end {
                        return Err("Truncated embedded WAVE chunk.".into());
                    }
                    match &chunk[..4] {
                        b"fmt " if (16..=64).contains(&size) => {
                            let mut bytes = vec![0; size as usize];
                            file.read_exact(&mut bytes)?;
                            format = Some((chunk, bytes));
                        }
                        b"voyl" if want_cache && size <= MAX_CACHE => {
                            cache = vec![0; size as usize];
                            file.read_exact(&mut cache)?;
                        }
                        // A second audio chunk is not part of the ORC layout; keep the first.
                        b"data" if audio.is_none() => audio = Some((position + 8, chunk, size)),
                        _ => {}
                    }
                    position = next + u64::from(size % 2);
                }
                let (offset, chunk, size) =
                    audio.ok_or("Embedded WAVE has no audio data chunk.")?;
                let (fmt, bytes) = format.ok_or("Missing or unsupported embedded WAV format.")?;
                let riff_size = 20_u32
                    .checked_add(bytes.len() as u32)
                    .and_then(|size_of_headers| size_of_headers.checked_add(size))
                    .ok_or("Embedded WAV is too large.")?;
                let mut prefix = Vec::from(*b"RIFF");
                prefix.extend(riff_size.to_le_bytes());
                prefix.extend(b"WAVE");
                prefix.extend(fmt);
                prefix.extend(bytes);
                prefix.extend(chunk);
                file.seek(SeekFrom::Start(offset))?;
                let input = std::io::Cursor::new(prefix).chain(file.take(u64::from(size)));
                let wave = Self::decode(path, hound::WavReader::new(input)?)?;
                return Ok(Some((wave, cache)));
            }
            start = start
                .checked_add(length + length % 2)
                .ok_or("Invalid RIFF size.")?;
        }
        Ok(None)
    }

    pub fn sample(&self, frame: f64) -> [f32; 2] {
        if frame < 0.0 {
            return [0.; 2];
        }
        let index = frame as usize;
        let Some(&a) = self.samples.get(index) else {
            return [0.; 2];
        };
        let b = self.samples.get(index + 1).copied().unwrap_or(a);
        let fraction = (frame - index as f64) as f32;
        std::array::from_fn(|ch| a[ch] + (b[ch] - a[ch]) * fraction)
    }

    fn decode<R: std::io::Read>(
        path: PathBuf,
        mut reader: hound::WavReader<R>,
    ) -> Result<Arc<Self>> {
        let spec = reader.spec();
        if !matches!(spec.channels, 1 | 2) || spec.sample_rate == 0 || reader.duration() == 0 {
            return Err("Expected a nonempty mono or stereo WAV.".into());
        }
        let frames = reader.duration() as usize;
        if frames > 32 * 1024 * 1024 {
            return Err("The WAV exceeds the 256 MiB decoded audio limit per file.".into());
        }
        let mut samples = Vec::new();
        samples.try_reserve_exact(frames)?;
        let stereo = spec.channels == 2;
        let mut read = |mut next: Box<dyn FnMut() -> Result<f32> + '_>| -> Result<()> {
            for _ in 0..frames {
                let left = next()?;
                let right = if stereo { next()? } else { left };
                samples.push([left, right]);
            }
            Ok(())
        };
        let missing = || std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "Truncated WAV");
        match spec.sample_format {
            hound::SampleFormat::Float => {
                let mut input = reader.samples::<f32>();
                read(Box::new(move || {
                    let value = input.next().ok_or_else(missing)??;
                    Ok(if value.is_finite() {
                        value.clamp(-FLOAT_HEADROOM, FLOAT_HEADROOM)
                    } else {
                        0.
                    })
                }))?;
            }
            hound::SampleFormat::Int => {
                let scale = 2_f32.powi(i32::from(spec.bits_per_sample) - 1);
                let mut input = reader.samples::<i32>();
                read(Box::new(move || {
                    Ok(input.next().ok_or_else(missing)?? as f32 / scale)
                }))?;
            }
        }
        let peaks = samples
            .chunks(256)
            .map(|chunk| {
                chunk
                    .iter()
                    .flatten()
                    .map(|v| v.abs())
                    .fold(0_f32, f32::max)
            })
            .collect();
        Ok(Arc::new(Self {
            path,
            rate: spec.sample_rate,
            samples,
            peaks,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires the rb2.orc sample path in NU_DIGI_ORC_TEST"]
    fn opens_rb2_midi_and_guitar_in_one_pass() {
        let input = std::env::var_os("NU_DIGI_ORC_TEST").unwrap();
        let (song, status) = crate::song::Song::open_arrangement(Path::new(&input)).unwrap();
        assert!(
            status.starts_with("Opened MIDI and embedded WAV"),
            "{status}"
        );
        assert_eq!(song.tracks.len(), 17);
        let track = &song.tracks[16];
        assert_eq!(track.name(), "Guitar");
        assert_eq!(track.clips.len(), 1);
        assert_eq!(track.clips[0].wave.samples.len(), 1_513_979);
        assert_eq!(track.clips[0].wave.rate, 22_050);
        assert!(!song.timeline().packets.is_empty());
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("converted.nds");
        crate::project::save(&song, &project).unwrap();
        assert_eq!(
            crate::project::open(&project).unwrap().tracks[16]
                .clips
                .len(),
            1
        );
    }

    #[test]
    fn reads_embedded_orc_wave_form_with_voyetra_chunk() {
        let mut wav = std::io::Cursor::new(Vec::new());
        let mut writer = hound::WavWriter::new(
            &mut wav,
            hound::WavSpec {
                channels: 1,
                sample_rate: 8000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        writer.write_sample(16384_i16).unwrap();
        writer.finalize().unwrap();
        let mut wav = wav.into_inner();
        wav.splice(36..36, *b"voyl\x03\0\0\0abc\0");
        let length = (wav.len() as u32 - 8).to_le_bytes();
        wav[4..8].copy_from_slice(&length);
        let mut orc = b"RIFF\x04\0\0\0RMID".to_vec();
        orc.extend(wav);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audio.orc");
        std::fs::write(&path, orc).unwrap();
        let recovered = Wave::open_orc_pool(&path).unwrap();
        assert_eq!(recovered.samples, vec![[0.5, 0.5]]);
        assert_eq!(Clip::new(0, recovered).length(), 125);
    }
}
