use crate::song::Result;
use std::{
    ffi::OsString,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub enum Input<'a> {
    Effect(&'a Path),
    Instrument(&'a Path, u64),
}

pub fn validate_plugin(path: &Path) -> Result<()> {
    let ext = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("");
    let matches = ["vst3", "vst", "dll", "so"]
        .iter()
        .any(|supported| ext.eq_ignore_ascii_case(supported));
    if !matches || !path.exists() {
        return Err("Choose an installed VST2 binary or VST3 bundle.".into());
    }
    Ok(())
}

pub fn render(plugin: &Path, input: Input<'_>, output: &Path) -> Result<()> {
    validate_plugin(plugin)?;
    if !output
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("wav"))
    {
        return Err("Use the .wav extension for VST output.".into());
    }
    let plugin = plugin.canonicalize()?;
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let temp = tempfile::tempdir_in(parent)?;
    let script = temp.path().join("vst_worker.py");
    let wet = temp.path().join("render.wav");
    let errors = temp.path().join("worker.log");
    std::fs::write(&script, include_str!("vst_worker.py"))?;
    let (mode, input, frames) = match input {
        Input::Effect(wav) => ("effect", wav, 0),
        Input::Instrument(midi, duration) => {
            let frames = duration
                .saturating_add(2_000_000)
                .saturating_mul(44_100)
                .div_ceil(1_000_000);
            ("instrument", midi, frames)
        }
    };
    if output.canonicalize().ok().is_some_and(|target| {
        target == plugin || input.canonicalize().ok().as_ref() == Some(&target)
    }) {
        return Err("Choose a WAV destination different from the plug-in and its source.".into());
    }
    let variable = crate::edition::current().vst_python_env;
    let python = std::env::var_os(variable)
        .unwrap_or_else(|| OsString::from(if cfg!(windows) { "python" } else { "python3" }));
    // Keep native plug-in code out of the GUI and the real-time audio callback.
    let mut child = Command::new(python)
        .arg("-I")
        .arg(&script)
        .arg(mode)
        .arg(&plugin)
        .arg(input)
        .arg(&wet)
        .arg(frames.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(File::create(&errors)?)
        .spawn()
        .map_err(|error| {
            format!(
                "Could not start the VST host Python. Set {variable} to its executable: {error}"
            )
        })?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < Duration::from_secs(300) => {
                std::thread::sleep(Duration::from_millis(50));
            }
            outcome => {
                let _ = child.kill();
                let _ = child.wait();
                return match outcome {
                    Err(error) => Err(error.into()),
                    _ => Err("VST rendering timed out after five minutes.".into()),
                };
            }
        }
    };
    if !status.success() {
        // FIX: read the *tail* of the log; the worker's summary line is printed last,
        // after any traceback, and was cut off when only the first 8 KiB was read.
        let mut log = Vec::new();
        let mut file = File::open(errors)?;
        let length = file.metadata()?.len();
        file.seek(SeekFrom::Start(length.saturating_sub(8192)))?;
        file.take(8192).read_to_end(&mut log)?;
        let log = String::from_utf8_lossy(&log);
        let message = log
            .lines()
            .find(|line| line.starts_with("VST render failed:"))
            .or_else(|| log.lines().rev().find(|line| !line.trim().is_empty()))
            .unwrap_or("The plug-in process exited unexpectedly.");
        return Err(format!("VST host exited with {status}: {message}").into());
    }
    let reader = hound::WavReader::open(&wet)?;
    let spec = reader.spec();
    if reader.duration() == 0
        || spec.channels != 2
        || spec.sample_rate != 44_100
        || spec.sample_format != hound::SampleFormat::Int
        || spec.bits_per_sample != 16
    {
        return Err("VST host returned an invalid stereo WAV.".into());
    }
    drop(reader);
    // PERF: the render already sits in a temp dir beside the destination, so move it
    // into place (atomic replace on one filesystem) instead of copying it a second time.
    // Write access: Windows FlushFileBuffers rejects read-only handles.
    std::fs::OpenOptions::new()
        .write(true)
        .open(&wet)?
        .sync_all()?;
    std::fs::rename(&wet, output)?;
    Ok(())
}
