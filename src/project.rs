use crate::{
    song::{new_temp, persist, Result, Song},
    wave::{Clip, ClipEdit, Wave},
};
use std::{
    collections::HashMap,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

const MAGIC: &[u8] = b"NDS\x03";

pub fn is_project(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("nds"))
}

pub fn save(song: &Song, path: &Path) -> Result<()> {
    save_with_references(song, path, &HashMap::new())
}

pub fn save_with_media(song: &Song, path: &Path) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let root = parent.canonicalize()?;
    let media = tempfile::Builder::new()
        .prefix("studio-media-")
        .tempdir_in(&root)?;
    let mut references = HashMap::new();
    for clip in song.tracks.iter().flat_map(|track| &track.clips) {
        // FIX: skip only media an earlier portable save gathered (or that sits beside
        // the project). Skipping everything below the folder meant saving into a home
        // folder gathered nothing, so copying the project elsewhere lost its audio.
        if is_gathered(&clip.wave.path, &root) {
            continue;
        }
        let index = references.len();
        if let std::collections::hash_map::Entry::Vacant(entry) =
            references.entry(clip.wave.path.clone())
        {
            let filename = clip
                .wave
                .path
                .file_name()
                .ok_or("Missing media filename.")?;
            let mut name = std::ffi::OsString::from(format!("{index}-"));
            name.push(filename);
            let target = media.path().join(name);
            std::fs::copy(&clip.wave.path, &target)?;
            entry.insert(target);
        }
    }
    save_with_references(song, path, &references)?;
    if !references.is_empty() {
        let _ = media.keep();
    }
    Ok(())
}

fn save_with_references(
    song: &Song,
    path: &Path,
    references: &HashMap<std::path::PathBuf, std::path::PathBuf>,
) -> Result<()> {
    if !is_project(path) {
        return Err("Use the .nds extension for studio projects.".into());
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let root = parent.canonicalize()?;
    // PERF: buffer the many small header/clip/envelope writes into few syscalls.
    let mut file = std::io::BufWriter::new(new_temp(parent)?);
    file.write_all(MAGIC)?;
    let midi = song.encode_project_midi()?;
    write_blob(&mut file, &midi)?;
    for track in &song.tracks {
        file.write_all(&[u8::from(track.mute), u8::from(track.solo)])?;
        file.write_all(&track.bus.get())?;
        file.write_all(&track.bus.effects())?;
        file.write_all(&u32::try_from(track.clips.len())?.to_le_bytes())?;
        for clip in &track.clips {
            let path = references.get(&clip.wave.path).unwrap_or(&clip.wave.path);
            let reference = portable_reference(path, &root)?;
            file.write_all(&clip.start.to_le_bytes())?;
            let edit = &clip.edit;
            for value in [
                edit.first,
                edit.last,
                edit.fade_in,
                edit.fade_out,
                edit.gain,
            ] {
                file.write_all(&value.to_le_bytes())?;
            }
            file.write_all(&u32::try_from(edit.envelope.len())?.to_le_bytes())?;
            for &(frame, gain) in edit.envelope.iter() {
                file.write_all(&frame.to_le_bytes())?;
                file.write_all(&gain.to_le_bytes())?;
            }
            write_blob(&mut file, reference.as_bytes())?;
        }
    }
    if let Some(group) = &song.accompaniment {
        file.write_all(&[1, u8::from(group.enabled)])?;
        file.write_all(&group.start.to_le_bytes())?;
        file.write_all(&group.end.to_le_bytes())?;
        for part in group.parts {
            file.write_all(&part.bytes())?;
        }
    } else {
        file.write_all(&[0])?;
    }
    let file = file.into_inner().map_err(|error| error.into_error())?;
    persist(file, path)
}

fn is_gathered(path: &Path, root: &Path) -> bool {
    path.strip_prefix(root).is_ok_and(|relative| {
        let mut parts = relative.components();
        let first = parts.next();
        parts.next().is_none()
            || first.is_some_and(|part| {
                part.as_os_str()
                    .to_string_lossy()
                    .starts_with("studio-media-")
            })
    })
}

/// FIX: media inside the project folder is stored relative with `/` separators, so a
/// portable project saved on Windows resolves on macOS/Linux (and vice versa).
/// Media elsewhere keeps its absolute path (covered by the outside-folder prompt).
fn portable_reference(path: &Path, root: &Path) -> Result<String> {
    let invalid = || "Media path is not valid UTF-8.";
    match path.strip_prefix(root) {
        Ok(relative) => Ok(relative
            .components()
            .map(|part| part.as_os_str().to_str().ok_or_else(invalid))
            .collect::<std::result::Result<Vec<_>, _>>()?
            .join("/")),
        Err(_) => Ok(path.to_str().ok_or_else(invalid)?.to_owned()),
    }
}

/// Reads a stored media reference. Relative references written on Windows use `\`;
/// map them to `/` elsewhere so older portable projects open across platforms.
fn stored_reference(text: &str) -> std::borrow::Cow<'_, str> {
    if cfg!(windows) || text.starts_with('/') || !text.contains('\\') {
        text.into()
    } else {
        text.replace('\\', "/").into()
    }
}

pub fn open(path: &Path) -> Result<Song> {
    open_with(path, &mut |_| true)
}

/// Stable fingerprint of a project's external audio set, so remembered trust applies
/// only while the project reads the same outside files (FNV-1a, 64-bit).
pub fn fingerprint(paths: &[PathBuf]) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in paths
        .iter()
        .flat_map(|path| path.as_os_str().as_encoded_bytes().iter().chain(&[0]))
    {
        hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Opens a project, asking `allow_external` before loading audio that lies outside the
/// project's folder. The callback runs at most once, with every outside file (sorted,
/// resolved), before any audio is read; refusing cancels opening. Missing files are
/// reported as missing instead of asking about them.
pub fn open_with(path: &Path, allow_external: &mut dyn FnMut(&[PathBuf]) -> bool) -> Result<Song> {
    let file = std::fs::read(path)?;
    let (version, mut input) = if let Some(input) = file.strip_prefix(MAGIC) {
        (3, input)
    } else if let Some(input) = file.strip_prefix(b"NDS\x02") {
        (2, input)
    } else if let Some(input) = file.strip_prefix(b"NDS\x01") {
        (1, input)
    } else {
        return Err("Unsupported Nu Digi project version.".into());
    };
    let mut song = Song::decode(read_blob(&mut input)?)?;
    let root = path.parent().unwrap_or(Path::new("."));
    let folder = root.canonicalize()?;
    // Parse every clip first, so consent covers the whole outside set at once.
    let mut pending = Vec::new();
    for (index, track) in song.tracks.iter_mut().enumerate() {
        let mut settings = [0; 9];
        input.read_exact(&mut settings)?;
        let [mute, solo, bass, treble, gain, pan, reverb, chorus, delay] = settings;
        track.mute = mute != 0;
        track.solo = solo != 0;
        track
            .bus
            .set(bass.min(24) as i8 - 12, treble.min(24) as i8 - 12, gain);
        track.bus.set_pan(pan);
        for (index, value) in [reverb, chorus, delay].into_iter().enumerate() {
            track.bus.set_effect(index, value);
        }
        for _ in 0..read_length(&mut input)? {
            let mut tick = [0; 8];
            input.read_exact(&mut tick)?;
            let edit = if version >= 2 {
                let mut edit = ClipEdit {
                    first: read_u32(&mut input)?,
                    last: read_u32(&mut input)?,
                    fade_in: read_u32(&mut input)?,
                    fade_out: read_u32(&mut input)?,
                    gain: read_u32(&mut input)?,
                    envelope: Arc::default(),
                };
                let count = read_u32(&mut input)?;
                if count > 1024 {
                    return Err("Audio clip has too many automation points.".into());
                }
                edit.envelope = (0..count)
                    .map(|_| Ok((read_u32(&mut input)?, read_u32(&mut input)?)))
                    .collect::<Result<Vec<_>>>()?
                    .into();
                Some(edit)
            } else {
                None
            };
            let reference = root.join(&*stored_reference(std::str::from_utf8(read_blob(
                &mut input,
            )?)?));
            let resolved = reference
                .canonicalize()
                .map_err(|_| format!("Missing audio file: {}", reference.display()))?;
            pending.push((index, u64::from_le_bytes(tick), edit, resolved));
        }
    }
    let mut outside: Vec<PathBuf> = pending
        .iter()
        .map(|(.., path)| path)
        .filter(|path| !path.starts_with(&folder))
        .cloned()
        .collect();
    outside.sort();
    outside.dedup();
    if !outside.is_empty() && !allow_external(&outside) {
        return Err("Opening cancelled: the project uses audio outside its folder.".into());
    }
    let mut media = HashMap::new();
    for (index, start, edit, reference) in pending {
        let wave: &Arc<Wave> = match media.entry(reference.clone()) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => entry.insert(
                load_media(&reference).map_err(|err| format!("{}: {err}", reference.display()))?,
            ),
        };
        let edit = edit.unwrap_or_else(|| ClipEdit::full(wave));
        if !edit.valid(wave) {
            return Err("Audio clip settings exceed the source bounds.".into());
        }
        song.tracks[index].clips.push(Clip {
            edit,
            start,
            wave: wave.clone(),
        });
    }
    if version == 3 {
        let mut present = [0];
        input.read_exact(&mut present)?;
        match present[0] {
            0 => {}
            1 => {
                let mut header = [0; 17];
                input.read_exact(&mut header)?;
                let start = u64::from_le_bytes(header[1..9].try_into()?);
                let end = u64::from_le_bytes(header[9..].try_into()?);
                let mut group = crate::accompaniment::Group::new(start, end);
                group.enabled = header[0] != 0;
                for part in &mut group.parts {
                    let mut settings = [0; 6];
                    input.read_exact(&mut settings)?;
                    *part = crate::accompaniment::Part::from_bytes(settings)
                        .ok_or("Invalid accompaniment settings.")?;
                }
                if !group.valid(song.ppq) {
                    return Err("Invalid accompaniment range.".into());
                }
                song.accompaniment = Some(group);
            }
            _ => return Err("Invalid accompaniment flag.".into()),
        }
    }
    if !input.is_empty() {
        return Err("Unexpected data at the end of the studio project.".into());
    }
    Ok(song)
}

pub fn load_media(path: &Path) -> Result<Arc<Wave>> {
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("orc"))
    {
        Wave::open_orc_pool(path)
    } else {
        Wave::open(path)
    }
}

fn write_blob(output: &mut impl Write, bytes: &[u8]) -> Result<()> {
    output.write_all(&u32::try_from(bytes.len())?.to_le_bytes())?;
    output.write_all(bytes)?;
    Ok(())
}

fn read_length(input: &mut &[u8]) -> Result<usize> {
    Ok(read_u32(input)? as usize)
}

fn read_u32(input: &mut &[u8]) -> Result<u32> {
    let mut length = [0; 4];
    input.read_exact(&mut length)?;
    Ok(u32::from_le_bytes(length))
}

fn read_blob<'a>(input: &mut &'a [u8]) -> Result<&'a [u8]> {
    let length = read_length(input)?;
    let (value, rest) = input
        .split_at_checked(length)
        .ok_or("Truncated studio project.")?;
    *input = rest;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_gathered_or_adjacent_media_is_left_in_place() {
        let root = Path::new("/home/me");
        assert!(is_gathered(&root.join("beside.wav"), root));
        assert!(is_gathered(&root.join("studio-media-x1/0-a.wav"), root));
        assert!(!is_gathered(
            &root.join(".config/recordings/take.wav"),
            root
        ));
        assert!(!is_gathered(Path::new("/mnt/usb/take.wav"), root));
    }

    #[test]
    fn media_references_are_portable_between_platforms() {
        let root = Path::new("/project");
        assert_eq!(
            portable_reference(&root.join("media").join("a.wav"), root).unwrap(),
            "media/a.wav"
        );
        assert_eq!(
            portable_reference(Path::new("/elsewhere/a.wav"), root).unwrap(),
            "/elsewhere/a.wav"
        );
        // A reference written by an older Windows build.
        let expected = if cfg!(windows) {
            "media\\a.wav"
        } else {
            "media/a.wav"
        };
        assert_eq!(stored_reference("media\\a.wav"), expected);
        assert_eq!(stored_reference("media/a.wav"), "media/a.wav");
    }

    #[test]
    fn linked_accompaniment_round_trips_without_baking_midi() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("linked.nds");
        let mut song = Song::new();
        for pitch in [71, 75, 78] {
            song.tracks[0].add_note(0, 480, pitch, 90);
        }
        let mut group = crate::accompaniment::Group::new(0, 480);
        group.parts[1].gate = 65;
        song.accompaniment = Some(group);
        save(&song, &path).unwrap();
        let reopened = open(&path).unwrap();
        assert_eq!(reopened.tracks.len(), 1);
        let linked = reopened.accompaniment.as_ref().unwrap();
        assert_eq!(linked.parts[1].gate, 65);
        assert_eq!(linked.tracks(&reopened)[1].notes().len(), 3);
        assert_eq!(reopened.timeline().instrument_tracks.len(), 4);
    }

    #[test]
    fn audio_outside_the_project_folder_needs_consent() {
        let media = tempfile::tempdir().unwrap();
        let wav = media.path().join("outside.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 22050,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(&wav, spec).unwrap();
        for _ in 0..100 {
            writer.write_sample(1000_i16).unwrap();
        }
        writer.finalize().unwrap();
        let mut song = Song::new();
        let mut track = crate::song::Track::default();
        track.clips.push(Clip::new(0, Wave::open(&wav).unwrap()));
        song.tracks.push(track);
        let project = tempfile::tempdir().unwrap();
        let path = project.path().join("p.nds");
        save(&song, &path).unwrap();
        let mut asked = 0;
        let refused = open_with(&path, &mut |_| {
            asked += 1;
            false
        });
        assert!(refused.is_err(), "refusal must cancel opening");
        assert_eq!(asked, 1);
        let mut asked = 0;
        let allowed = open_with(&path, &mut |_| {
            asked += 1;
            true
        })
        .unwrap();
        assert_eq!(asked, 1, "asked once per project, not per clip");
        assert_eq!(allowed.tracks[1].clips.len(), 1);
        // A missing file is reported as missing, without a consent prompt.
        std::fs::remove_file(&wav).unwrap();
        let mut asked = 0;
        let missing = open_with(&path, &mut |_| {
            asked += 1;
            true
        });
        assert_eq!(asked, 0);
        let error = missing
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert!(error.contains("Missing audio file"), "{error}");
    }

    #[test]
    fn trust_fingerprint_changes_with_the_outside_files() {
        let one = [PathBuf::from("/a/x.wav")];
        let two = [PathBuf::from("/a/x.wav"), PathBuf::from("/b/y.wav")];
        assert_eq!(fingerprint(&one), fingerprint(&one));
        assert_ne!(fingerprint(&one), fingerprint(&two));
        // Separators keep "/a" + "b" distinct from "/ab".
        assert_ne!(
            fingerprint(&[PathBuf::from("/a"), PathBuf::from("b")]),
            fingerprint(&[PathBuf::from("/ab")])
        );
    }

    #[test]
    fn repeated_audio_survives_save_reopen_and_renders_after_seek() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.wav");
        let mut writer = hound::WavWriter::create(
            &path,
            hound::WavSpec {
                channels: 1,
                sample_rate: 22050,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for _ in 0..2205 {
            writer.write_sample(8192_i16).unwrap();
        }
        writer.finalize().unwrap();
        let sample = Wave::open(&path).unwrap();
        let mut song = Song::new();
        let mut track = crate::song::Track::default();
        track.rename("Audio");
        track
            .clips
            .extend([Clip::new(0, sample.clone()), Clip::new(480, sample)]);
        track.bus.set_pan(0);
        song.tracks.push(track);
        let portable_dir = tempfile::tempdir().unwrap();
        let portable_path = portable_dir.path().join("portable.nds");
        save_with_media(&song, &portable_path).unwrap();
        let portable = open(&portable_path).unwrap();
        let copied = &portable.tracks[1].clips;
        assert!(Arc::ptr_eq(&copied[0].wave, &copied[1].wave));
        assert!(copied[0]
            .wave
            .path
            .starts_with(portable_dir.path().canonicalize().unwrap()));
        // Saving the portable project with media again reuses the copies already in
        // its folder instead of creating another studio-media-* folder.
        save_with_media(&portable, &portable_path).unwrap();
        let media_folders = std::fs::read_dir(portable_dir.path())
            .unwrap()
            .filter(|entry| entry.as_ref().unwrap().path().is_dir())
            .count();
        assert_eq!(media_folders, 1);
        // References are stored with `/`, whatever the platform.
        let bytes = std::fs::read(&portable_path).unwrap();
        assert!(bytes.windows(6).any(|window| window == b"/0-sou"));
        // A version 1 project has timing and source paths without clip edits.
        let legacy_path = dir.path().join("legacy.nds");
        let mut legacy = b"NDS\x01".to_vec();
        write_blob(&mut legacy, &song.encode_project_midi().unwrap()).unwrap();
        for track in &song.tracks {
            legacy.extend([0; 9]);
            legacy.extend((track.clips.len() as u32).to_le_bytes());
            for clip in &track.clips {
                legacy.extend(clip.start.to_le_bytes());
                write_blob(&mut legacy, b"source.wav").unwrap();
            }
        }
        std::fs::write(&legacy_path, legacy).unwrap();
        assert_eq!(
            open(&legacy_path).unwrap().tracks[1].clips[0].edit.last,
            2205
        );

        let mut edited = song.clone();
        let edit = &mut edited.tracks[1].clips[0].edit;
        edit.first = 100;
        edit.last = 500;
        edit.fade_in = 50;
        edit.gain = 50;
        edit.envelope = vec![(100, 0), (300, 100)].into();
        let edited_path = dir.path().join("edited.nds");
        save(&edited, &edited_path).unwrap();
        let edited = open(&edited_path).unwrap();
        let clip = &edited.tracks[1].clips[0];
        assert_eq!((clip.edit.first, clip.edit.last), (100, 500));
        assert_eq!(clip.edit.level(0.0), 0.0);
        assert_eq!(clip.edit.level(50.0), 0.125);
        assert_eq!(clip.edit.level(200.0), 0.5);
        let path = dir.path().join("project.nds");
        save(&song, &path).unwrap();
        let output = dir.path().join("cli-mix.wav");
        let render = |target: &Path| {
            crate::run_command(&[
                "--render".into(),
                path.as_os_str().into(),
                "-".into(),
                target.as_os_str().into(),
            ])
        };
        render(&output).unwrap();
        assert_eq!(hound::WavReader::open(&output).unwrap().duration(), 26_460);
        assert!(render(&dir.path().join("source.wav")).is_err());
        let loaded = open(&path).unwrap();
        let clips = &loaded.tracks[1].clips;
        assert_eq!(loaded.tracks[1].name(), "Audio");
        assert_eq!(clips[1].start, 480);
        assert!(Arc::ptr_eq(&clips[0].wave, &clips[1].wave));
        let moved = tempfile::tempdir().unwrap();
        std::fs::rename(&path, moved.path().join("project.nds")).unwrap();
        std::fs::rename(
            dir.path().join("source.wav"),
            moved.path().join("source.wav"),
        )
        .unwrap();
        let reopened = open(&moved.path().join("project.nds")).unwrap();
        assert_eq!(
            reopened.tracks[1].clips[0].wave.path,
            moved.path().join("source.wav").canonicalize().unwrap()
        );
        let mut timeline = loaded.timeline();
        assert_eq!(timeline.duration, 600_000);
        timeline.seek(550_000);
        let output = dir.path().join("mix.wav");
        crate::audio::export_wav(&output, None, timeline, Arc::default()).unwrap();
        let data = hound::WavReader::open(output)
            .unwrap()
            .into_samples::<i16>()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(&data[..4], &[8192, 0, 8192, 0]);
        assert_eq!(data.len(), 4410);
    }
}
