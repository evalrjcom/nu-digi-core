//! Shared engine and FLTK UI for Nu Digi Orch and Nu-Digi-Studio. Apps call [`run`].

mod accompaniment;
mod audio;
mod audio_input;
mod bus;
pub mod edition;
mod effects;
mod gm;
mod harmony;
mod keyboard;
mod mixer;
mod orc;
mod orc_export;
mod piano;
mod project;
mod punch;
mod recording;
mod rhythm;
#[cfg(test)]
mod robustness_tests;
mod settings;
mod song;
mod song_builder;
mod theme;
mod track_view;
mod vst;
mod wave;
mod wizard;

use fltk::{
    app::{self, MouseButton},
    button::Button,
    dialog, draw,
    enums::{Align, Color, Event, Font, FrameType, Key, Shortcut},
    frame::Frame,
    input::{Input, IntInput},
    menu::{Choice, MenuBar, MenuFlag},
    prelude::*,
    window::Window,
};
use song::{Note, Song, Tick};
use std::{
    cell::RefCell,
    ffi::OsString,
    path::Path,
    path::PathBuf,
    rc::Rc,
    sync::{atomic::Ordering, Arc},
};

const WIDTH: i32 = 1180;
const HEIGHT: i32 = 730;
const LABEL: i32 = 47;
const CHORD_BAND: i32 = 21;
const RULER: i32 = 26 + CHORD_BAND;
const SCROLL: i32 = 16;
const ROWS: i32 = 24;
const BEATS: u64 = 16;
const BG: Color = Color::from_rgb(20, 25, 36);
const PANEL: Color = Color::from_rgb(27, 34, 49);
const TEXT: Color = Color::from_rgb(224, 232, 243);
const SUBTLE: Color = Color::from_rgb(156, 174, 198);
const ACCENT: Color = Color::from_rgb(64, 211, 181);

#[derive(Clone, Copy)]
struct GridPoint {
    tick: Tick,
    key: u8,
}
#[derive(Clone, Copy)]
enum Action {
    Rewind,
    InputLatency,
    PunchIn,
    PunchOut,
    PunchClear,
    MeasureLatency,
    AudioInputChanged,
    MidiInputChanged,
    Devices,
    CleanRecordings,
    ExportStems,
    ExportVstEffect,
    ExportVstInstrument,
    BounceVstTrack,
    NewFromProgression,
    NewFromGenre,
    LinkAccompaniment,
    ShapeAccompaniment(usize),
    FollowAccompaniment,
    PreviewAccompaniment,
    ConvertAccompaniment,

    EditNoteAt(GridPoint),
    RollTool(piano::Tool),
    PatternGrid(bool),
    PatternSpread(bool),
    CommitPattern,
    CancelPattern,
    ChooseLane(piano::Lane),
    PaintLane(usize, piano::Lane, (Tick, u8), (Tick, u8)),
    RollGesture(piano::Gesture, GridPoint, i32),
    EraseNote(GridPoint),
    SelectAllNotes,
    CutNotes,
    CopyNotes,
    PasteNotes,
    DuplicateNotes,
    GroupVelocity,
    SavePattern,
    InsertPattern,
    ProgramDrums,

    GenerateHarmony(u8),
    ToggleGhosts,
    New,
    Demo,
    Open,
    Save,
    SaveAs,
    SaveWithMedia,
    Export,
    ExportMidi,
    ExportOrc,
    ImportMidi,
    ImportWave,
    ImportOrcPool,
    RepeatWave,
    MoveWave(usize, usize, Option<Tick>),
    EditWave,
    WaveEnvelope,
    SplitWave,
    WaveSnap(track_view::Snap),
    DeleteWave(usize, usize),
    Quit,
    Undo,
    Redo,
    AddTrack,
    RemoveTrack,
    Cell(usize, usize),
    Preset,
    BrowsePresets,
    TogglePlayback,
    VirtualKeyboard,
    TrackEffect(usize, usize, u8),
    Jump(i8),
    Tempo,
    View,
    ScrollTime(u64),
    ScrollTracks(usize),
    ScrollPitch(u8),
    ScrollMixer(usize),
    ResizeScrollbars,
    ToggleEditor,
    BusValue(usize, usize, i16),
    MixPreset(bool, i8, i8, u8),
    Effects,
    Shortcuts,
    About,
    MixerValue(usize, usize, u8),
    Seek(Tick),
    Step(usize, usize, i16),
    FocusCell(usize, usize),
    TempoStep(i8),
    Lane(usize, bool),
    Play,
    Record,
    RecordSelected,
    RecordBacking,
    MetronomeChanged,
    CountIn(u8),
    /// Live arpeggiator mode for the hardware controller.
    ArpMode(recording::ArpMode),
    /// Arpeggiator notes per beat (2, 4, 6 or 8).
    ArpRate(u8),
    ArpOctaves(u8),
    CountSound(rhythm::Pattern),
    KeySignature,
    KeyStep(i8),
    TransposeStep(i8),
    Transpose,
    Stop,
    OutputChanged,
    LoadFont,
    Refresh,
    ApplyNote,
    DeleteNote,
    SnapNote,
}

struct Pattern {
    ppq: u16,
    notes: Vec<Note>,
}

struct Model {
    /// Piano-roll selection on the current track (copied notes, refreshed against `notes`).
    note_clipboard: Vec<Note>,
    roll_tool: piano::Tool,
    /// Uncommitted chord-tool or motif notes shown in the roll.
    pattern_preview: Vec<Note>,
    /// Track shown at the last refresh; any track switch drops the selection and preview.
    shown_track: usize,
    pattern_triplet: bool,
    pattern_spread: bool,
    edit_lane: piano::Lane,
    patterns: std::collections::BTreeMap<String, Pattern>,

    ghost_notes: bool,
    wave_snap: track_view::Snap,
    effects: Arc<effects::Levels>,
    song: Song,
    track: usize,
    notes: Vec<Note>,
    selected: Vec<Note>,
    undo: Vec<Song>,
    redo: Vec<Song>,
    path: Option<PathBuf>,
    dirty: bool,
    font: Option<Arc<rustysynth::SoundFont>>,
    outputs: Vec<audio::Output>,
    /// The open MIDI output (port name, connection), shared by playback and the piano.
    midi_out: Option<(String, audio::SharedMidiOut)>,
    sound_devices: Vec<audio::SoundDevice>,
    playback: Option<audio::Playback>,
    recording: Option<recording::Recording>,
    captured: Vec<(u64, [u8; 3])>,
    record_target: Option<usize>,
    record_offset: u64,
    record_lead: u64,
    record_audio_target: Option<usize>,
    audio_recorder: Option<audio_input::AudioRecorder>,
    /// Punch range in ticks; recording into a track replaces only this stretch.
    punch: Option<(Tick, Tick)>,
    /// The punch range of the running take, in song micros.
    record_punch: Option<std::ops::Range<u64>>,
    audio_inputs: Vec<AudioChoice>,
    input_meter: Option<audio_input::InputMeter>,
    settings: settings::Settings,
    input_latency_ms: u32,
    count_beats: u8,
    count_sound: rhythm::Pattern,
    click: Option<rhythm::Pattern>,
    export_in_progress: bool,
    vst_bounce_in_progress: bool,
    inputs: Vec<recording::InputPort>,
    midi_monitor: Option<recording::Recording>,
    /// Name of the open controller, used to notice when it is unplugged.
    midi_input_name: Option<String>,
    /// An unplugged (or not yet plugged in) controller to reopen when it returns.
    midi_lost: Option<String>,
    midi_checked: std::time::Instant,
    /// Controller messages dropped by a full queue, reported once.
    input_dropped: usize,
    view_beat: Tick,
    track_scroll: usize,
    last_beat: Tick,
    follow_playhead: bool,
    mixer_scroll: usize,
    chords: Vec<(Tick, Option<harmony::Chord>)>,
    /// Live arpeggiator: mode, notes per beat and octave span (pushed to `Thru`).
    arp_mode: recording::ArpMode,
    arp_rate: u8,
    arp_octaves: u8,
    keys: Vec<(Tick, (i8, bool))>,
    track_view: bool,
    mixer: bool,
    tracks_only: bool,
    column: usize,
    cue: Tick,
    jump_cue: Option<u64>,
    offset: u64,
    lanes: Vec<Vec<Note>>,
    playhead: Tick,
    tick_at_time: Box<dyn Fn(u64) -> Tick>,
    duration_micros: u64,
    high_key: u8,
    /// Song snapshot that `chords` and `keys` were computed from.
    analysed: Option<Song>,
    step: Tick,
}

impl Model {
    fn new() -> Self {
        let song = Song::new();
        Self {
            note_clipboard: Vec::new(),
            roll_tool: piano::Tool::default(),
            pattern_preview: Vec::new(),
            shown_track: 0,
            pattern_triplet: false,
            pattern_spread: false,
            edit_lane: piano::Lane::default(),
            patterns: Default::default(),
            ghost_notes: false,
            wave_snap: track_view::Snap::Beat,
            step: u64::from(song.ppq) / 4,
            effects: Arc::default(),
            tick_at_time: Box::new(song.tempo_clock()),
            track_view: true,
            mixer: false,
            tracks_only: false,
            column: 2,
            cue: 0,
            jump_cue: None,
            offset: 0,
            lanes: vec![],
            playhead: 0,
            duration_micros: 0,
            song,
            track: 0,
            notes: vec![],
            selected: Vec::new(),
            undo: vec![],
            redo: vec![],
            path: None,
            dirty: false,
            font: None,
            outputs: vec![],
            midi_out: None,
            sound_devices: Vec::new(),
            playback: None,
            recording: None,
            captured: Vec::new(),
            record_target: None,
            record_offset: 0,
            record_lead: 0,
            record_audio_target: None,
            audio_recorder: None,
            punch: None,
            record_punch: None,
            audio_inputs: Vec::new(),
            input_meter: None,
            settings: settings::Settings::load(),
            input_latency_ms: 0,
            count_beats: 0,
            count_sound: rhythm::Pattern::Click,
            click: None,
            export_in_progress: false,
            vst_bounce_in_progress: false,
            inputs: Vec::new(),
            midi_monitor: None,
            midi_input_name: None,
            midi_lost: None,
            midi_checked: std::time::Instant::now(),
            input_dropped: 0,
            view_beat: 0,
            track_scroll: 0,
            last_beat: 0,
            follow_playhead: true,
            mixer_scroll: 0,
            chords: Vec::new(),
            arp_mode: recording::ArpMode::Off,
            arp_rate: 4,
            arp_octaves: 1,
            keys: Vec::new(),
            high_key: 83,
            analysed: None,
        }
    }
    fn checkpoint(&mut self) {
        self.playback = None;
        self.save_undo();
    }
    fn save_undo(&mut self) {
        if self.undo.len() == 32 {
            self.undo.remove(0);
        }
        self.undo.push(self.song.clone());
        self.redo.clear();
        // Any edit can change the detected chords a preview was fitted to.
        self.pattern_preview.clear();
        self.dirty = true;
    }
    fn history(&mut self, redo: bool) {
        let (from, into) = if redo {
            (&mut self.redo, &mut self.undo)
        } else {
            (&mut self.undo, &mut self.redo)
        };
        if let Some(song) = from.pop() {
            self.playback = None;
            into.push(std::mem::replace(&mut self.song, song));
            self.track = self.track.min(self.song.tracks.len() - 1);
            self.selected.clear();
            self.pattern_preview.clear();
            self.dirty = true;
        }
    }
    fn replace(&mut self, song: Song, path: Option<PathBuf>, dirty: bool) {
        self.playback = None;
        self.cue = 0;
        self.jump_cue = None;
        self.playhead = 0;
        self.song = song;
        self.path = path;
        self.dirty = dirty;
        self.track = 0;
        self.selected.clear();
        self.pattern_preview.clear();
        self.undo.clear();
        self.redo.clear();
        self.view_beat = 0;
        self.follow_playhead = true;
        self.track_scroll = 0;
        self.mixer_scroll = 0;
        self.high_key = 83;
        self.fit_pitch();
    }
    fn open(&mut self, path: PathBuf) -> song::Result<String> {
        let (song, status) = if project::is_project(&path) {
            let key = format!(
                "trusted-project.{}",
                path.canonicalize()
                    .unwrap_or_else(|_| path.clone())
                    .display()
            );
            // Trust is bound to the exact set of outside files, not just the path: a
            // different project saved over a trusted one is asked about again.
            let mut remember = None;
            let song = project::open_with(&path, &mut |media| {
                let fingerprint = project::fingerprint(media);
                if self.settings.get(&key) == Some(fingerprint.as_str()) {
                    return true;
                }
                let shown = media
                    .iter()
                    .take(5)
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join("\n");
                let more = media.len().saturating_sub(5);
                let more = if more > 0 {
                    format!("\n…and {more} more")
                } else {
                    String::new()
                };
                let approved = dialog::choice2_default(
                    &format!(
                        "This project uses {} audio file(s) outside its folder:\n{shown}{more}\n\nLoad audio from outside the project folder?",
                        media.len()
                    ),
                    "Cancel",
                    "Load",
                    "",
                ) == Some(1);
                if approved {
                    remember = Some(fingerprint);
                }
                approved
            })?;
            if let Some(fingerprint) = remember {
                // Remember the answer so the user's own projects are not questioned again.
                let _ = self.settings.set(&key, &fingerprint);
            }
            (song, "Project opened.".into())
        } else {
            Song::open_arrangement(&path)?
        };
        self.replace(song, Some(path), false);
        Ok(status)
    }
    /// Recompute detected chords and key signatures used by the rulers and chord tools.
    fn cache_music(&mut self) {
        // PERF: chord and key detection is O(notes) (about 11 ms for 64k notes in a
        // release build); every click refreshes the UI, so only re-run it when the music
        // changed. The exact comparison (not a revision counter) means no edit path can
        // forget to invalidate the cache.
        if self
            .analysed
            .as_ref()
            .is_some_and(|song| song.same_music(&self.song))
        {
            return;
        }
        self.chords = harmony::progression(&self.song);
        self.keys = self.song.key_map();
        self.analysed = Some(self.song.clone());
    }
    fn fit_pitch(&mut self) {
        let notes = self.song.tracks[self.track].notes();
        if let (Some(lowest), Some(highest)) = (
            notes.iter().map(|note| note.key).min(),
            notes.iter().map(|note| note.key).max(),
        ) {
            let midpoint = (u16::from(lowest) + u16::from(highest)) / 2;
            self.high_key = (midpoint + ROWS as u16 / 2).clamp(ROWS as u16 - 1, 127) as u8;
        }
    }

    fn hit(&self, point: GridPoint) -> Option<Note> {
        self.notes.iter().rev().copied().find(|n| {
            n.key == point.key && point.tick >= n.start && point.tick < n.end.max(n.start + 1)
        })
    }
}

fn flat_label(x: i32, y: i32, w: i32, h: i32, label: &str, size: i32, color: Color) -> Frame {
    let mut frame = Frame::new(x, y, w, h, label);
    frame.set_align(Align::Inside | Align::Left);
    frame.set_label_size(size);
    frame.set_label_color(color);
    frame
}

fn button(x: i32, y: i32, w: i32, label: &str, tx: app::Sender<Action>, action: Action) -> Button {
    let mut button = Button::new(x, y, w, 29, label);
    button.emit(tx, action);
    button
}

fn number(x: i32, y: i32, w: i32, value: i32) -> IntInput {
    let mut field = IntInput::new(x, y, w, 26, None);
    field.set_value(&value.to_string());
    field
}

/// Actions that belong to the production feature set (audio-input recording,
/// punch in/out, latency calibration, VST rendering). Editions without
/// `production` neither show nor accept them.
fn production_only(action: &Action) -> bool {
    matches!(
        action,
        Action::InputLatency
            | Action::PunchIn
            | Action::PunchOut
            | Action::PunchClear
            | Action::MeasureLatency
            | Action::AudioInputChanged
            | Action::CleanRecordings
            | Action::ExportVstEffect
            | Action::ExportVstInstrument
            | Action::BounceVstTrack
    )
}

fn menu_item(
    menu: &mut MenuBar,
    path: &str,
    key: Option<char>,
    tx: app::Sender<Action>,
    action: Action,
) {
    if production_only(&action) && !edition::current().production {
        return;
    }
    menu.add(
        path,
        key.map_or(Shortcut::None, |ch| Shortcut::Ctrl | ch),
        MenuFlag::Normal,
        move |_| tx.send(action),
    );
}

struct Ui {
    shortcuts: Window,
    devices: Window,
    effects: Window,
    win: Window,
    arrangement: Frame,
    preset: fltk::browser::HoldBrowser,
    preset_window: Window,
    piano_track: Choice,
    track_choices: Vec<String>,
    add_track: Button,
    remove_track: Button,
    keyboard: keyboard::Keyboard,
    last_stop: Option<std::time::Instant>,
    /// Last piano-routing error shown by `sync`; avoids re-posting it on every action.
    piano_error: Option<String>,
    presets: Vec<(i32, i32)>,
    bpm: Input,
    output: Choice,
    audio_device: Choice,
    midi_input: Choice,
    audio_input: Choice,
    input_level: fltk::misc::Progress,
    font: Frame,
    looping: fltk::button::ToggleButton,
    metronome: fltk::button::ToggleButton,
    rhythm: Choice,
    beat: IntInput,
    pitch: IntInput,
    snap: Choice,
    length: Choice,
    start: IntInput,
    key: IntInput,
    duration: IntInput,
    velocity: IntInput,
    grid: Frame,
    toggle_editor: Choice,
    piano_tools: Vec<fltk::widget::Widget>,
    navigation_tools: Vec<fltk::widget::Widget>,

    status: Frame,
    track_context: Frame,
    commit_pattern: Button,
    clock: Frame,
    play: Button,
    record: Button,
    chord: Frame,
    key_signature: Frame,
    transpose_amount: Frame,
    piano_dock: Button,
    time_scroll: fltk::valuator::Scrollbar,
    track_scroll: fltk::valuator::Scrollbar,
    pitch_scroll: fltk::valuator::Scrollbar,
    mixer_scroll: fltk::valuator::Scrollbar,
}

impl Ui {
    fn new(tx: app::Sender<Action>, model: &Rc<RefCell<Model>>) -> Self {
        // UI: flat theme shared by both editions (was the glossy Gleam scheme).
        theme::apply();
        let mut win = Window::new(80, 55, WIDTH, HEIGHT, edition::current().name);
        win.set_color(BG);
        // The rightmost controls end at x=1164; keep their full 16 px margin.
        win.size_range(WIDTH, 690, 0, 0);

        let mut menu = MenuBar::new(0, 0, WIDTH, 36, None);
        menu.set_color(PANEL);
        menu.set_frame(FrameType::FlatBox);
        for (path, key, action) in [
            ("File/New", Some('n'), Action::New),
            (
                "File/New Song from Progression…",
                None,
                Action::NewFromProgression,
            ),
            (
                "File/New Song from Genre Template…",
                None,
                Action::NewFromGenre,
            ),
            ("File/Open…", Some('o'), Action::Open),
            ("File/Save Project", Some('s'), Action::Save),
            ("File/Save Project As…", None, Action::SaveAs),
            ("File/Save Project with Media…", None, Action::SaveWithMedia),
            ("File/Import MIDI into Tracks…", None, Action::ImportMidi),
            ("File/Import WAV…", None, Action::ImportWave),
            ("File/Add Audio from ORC…", None, Action::ImportOrcPool),
            ("File/Export MIDI…", None, Action::ExportMidi),
            (
                "File/Export ORC (Digital Orchestrator)…",
                None,
                Action::ExportOrc,
            ),
            (
                "File/Export through VST/Effect…",
                None,
                Action::ExportVstEffect,
            ),
            (
                "File/Export through VST/Instrument…",
                None,
                Action::ExportVstInstrument,
            ),
            ("File/Export WAV…", None, Action::Export),
            ("File/Export WAV Stems…", None, Action::ExportStems),
            ("File/Open Demo", None, Action::Demo),
            ("File/Quit", Some('q'), Action::Quit),
            ("Edit/Undo", Some('z'), Action::Undo),
            ("Edit/Redo", Some('y'), Action::Redo),
            ("Edit/Set key signature…", None, Action::KeySignature),
            ("Edit/Transpose song…", None, Action::Transpose),
            (
                "Playback/Live Arpeggiator/Off",
                None,
                Action::ArpMode(recording::ArpMode::Off),
            ),
            (
                "Playback/Live Arpeggiator/Up",
                None,
                Action::ArpMode(recording::ArpMode::Up),
            ),
            (
                "Playback/Live Arpeggiator/Down",
                None,
                Action::ArpMode(recording::ArpMode::Down),
            ),
            (
                "Playback/Live Arpeggiator/Up-Down",
                None,
                Action::ArpMode(recording::ArpMode::UpDown),
            ),
            (
                "Playback/Live Arpeggiator/Chord Follow",
                None,
                Action::ArpMode(recording::ArpMode::ChordFollow),
            ),
            (
                "Playback/Live Arpeggiator/Rate/Eighth notes",
                None,
                Action::ArpRate(2),
            ),
            (
                "Playback/Live Arpeggiator/Rate/Sixteenth notes",
                None,
                Action::ArpRate(4),
            ),
            (
                "Playback/Live Arpeggiator/Rate/Sixteenth triplets",
                None,
                Action::ArpRate(6),
            ),
            (
                "Playback/Live Arpeggiator/Rate/Thirty-second notes",
                None,
                Action::ArpRate(8),
            ),
            (
                "Playback/Live Arpeggiator/Octaves/1",
                None,
                Action::ArpOctaves(1),
            ),
            (
                "Playback/Live Arpeggiator/Octaves/2",
                None,
                Action::ArpOctaves(2),
            ),
            (
                "Playback/Live Arpeggiator/Octaves/3",
                None,
                Action::ArpOctaves(3),
            ),
            ("Playback/Count-in/Off", None, Action::CountIn(0)),
            ("Playback/Count-in/1 bar", None, Action::CountIn(4)),
            ("Playback/Count-in/2 bars", None, Action::CountIn(8)),
            (
                "Playback/Count-in sound/Click",
                None,
                Action::CountSound(rhythm::Pattern::Click),
            ),
            (
                "Playback/Count-in sound/Cowbell",
                None,
                Action::CountSound(rhythm::Pattern::Cowbell),
            ),
            (
                "Playback/Count-in sound/Side stick",
                None,
                Action::CountSound(rhythm::Pattern::SideStick),
            ),
            (
                "Edit/Piano Roll/Set Selection Velocity…",
                None,
                Action::GroupVelocity,
            ),
            (
                "Edit/Patterns/Save Selection as Pattern…",
                None,
                Action::SavePattern,
            ),
            (
                "Edit/Patterns/Insert Pattern at Playhead…",
                None,
                Action::InsertPattern,
            ),
            (
                "Edit/Patterns/Program Drum Steps…",
                None,
                Action::ProgramDrums,
            ),
            ("Edit/Select All Notes", Some('a'), Action::SelectAllNotes),
            ("Edit/Cut Notes", Some('x'), Action::CutNotes),
            ("Edit/Copy Notes", Some('c'), Action::CopyNotes),
            ("Edit/Paste Notes at Cursor", Some('v'), Action::PasteNotes),
            ("Edit/Duplicate Notes", Some('d'), Action::DuplicateNotes),
            ("Edit/Delete Notes", None, Action::DeleteNote),
            (
                "Edit/Piano Roll/Lane/Hidden",
                None,
                Action::ChooseLane(piano::Lane::Hidden),
            ),
            (
                "Edit/Piano Roll/Lane/Velocity",
                None,
                Action::ChooseLane(piano::Lane::Velocity),
            ),
            (
                "Edit/Piano Roll/Lane/Expression (CC11)",
                None,
                Action::ChooseLane(piano::Lane::Expression),
            ),
            (
                "Edit/Piano Roll/Lane/Sustain (CC64)",
                None,
                Action::ChooseLane(piano::Lane::Sustain),
            ),
            (
                "Edit/Piano Roll/Pattern Rhythm/Snap",
                None,
                Action::PatternGrid(false),
            ),
            (
                "Edit/Piano Roll/Pattern Rhythm/Triplet",
                None,
                Action::PatternGrid(true),
            ),
            (
                "Edit/Piano Roll/Voicing/Close",
                None,
                Action::PatternSpread(false),
            ),
            (
                "Edit/Piano Roll/Voicing/Octave Spread",
                None,
                Action::PatternSpread(true),
            ),
            (
                "Edit/Piano Roll/Commit Preview",
                None,
                Action::CommitPattern,
            ),
            (
                "Edit/Piano Roll/Discard Preview",
                None,
                Action::CancelPattern,
            ),
            (
                "Edit/Harmony/Accompaniment/Link Progression…",
                None,
                Action::LinkAccompaniment,
            ),
            (
                "Edit/Harmony/Accompaniment/Settings/Bass…",
                None,
                Action::ShapeAccompaniment(0),
            ),
            (
                "Edit/Harmony/Accompaniment/Settings/Pad…",
                None,
                Action::ShapeAccompaniment(1),
            ),
            (
                "Edit/Harmony/Accompaniment/Settings/Arpeggio…",
                None,
                Action::ShapeAccompaniment(2),
            ),
            (
                "Edit/Harmony/Accompaniment/Preview Together",
                None,
                Action::PreviewAccompaniment,
            ),
            (
                "Edit/Harmony/Accompaniment/Toggle Follow Chords",
                None,
                Action::FollowAccompaniment,
            ),
            (
                "Edit/Harmony/Accompaniment/Convert to MIDI",
                None,
                Action::ConvertAccompaniment,
            ),
            (
                "Edit/Harmony/Generate Chords…",
                None,
                Action::GenerateHarmony(0),
            ),
            (
                "Edit/Harmony/Generate Arpeggio…",
                None,
                Action::GenerateHarmony(1),
            ),
            (
                "Edit/Harmony/Generate Bass…",
                None,
                Action::GenerateHarmony(2),
            ),
            (
                "Edit/Piano Roll/Toggle Ghost Notes",
                None,
                Action::ToggleGhosts,
            ),
            ("Edit/Quantize Selected Notes", None, Action::SnapNote),
            (
                "Track/Record into selected track",
                Some('r'),
                Action::RecordSelected,
            ),
            (
                "Track/Repeat First Audio Clip at Playhead",
                None,
                Action::RepeatWave,
            ),
            (
                "Track/WAV Snap/Off",
                None,
                Action::WaveSnap(track_view::Snap::Off),
            ),
            (
                "Track/WAV Snap/Beat",
                None,
                Action::WaveSnap(track_view::Snap::Beat),
            ),
            (
                "Track/WAV Snap/Bar",
                None,
                Action::WaveSnap(track_view::Snap::Bar),
            ),
            ("Track/Audio/Edit Clip at Playhead…", None, Action::EditWave),
            (
                "Track/Audio/Edit Clip Gain Automation…",
                None,
                Action::WaveEnvelope,
            ),
            (
                "Track/Audio/Split Clip at Playhead",
                None,
                Action::SplitWave,
            ),
            (
                "Track/Bounce MIDI through VST Instrument…",
                None,
                Action::BounceVstTrack,
            ),
            ("Track/Add Track", None, Action::AddTrack),
            ("Track/Remove Track", None, Action::RemoveTrack),
            (
                "Mixer/Track presets/Flat",
                None,
                Action::MixPreset(false, 0, 0, 100),
            ),
            (
                "Mixer/Track presets/Vocal presence",
                None,
                Action::MixPreset(false, -3, 3, 100),
            ),
            (
                "Mixer/Track presets/Bass weight",
                None,
                Action::MixPreset(false, 4, -2, 100),
            ),
            (
                "Mixer/Track presets/Acoustic sparkle",
                None,
                Action::MixPreset(false, -2, 4, 100),
            ),
            (
                "Mixer/Master presets/Flat unity",
                None,
                Action::MixPreset(true, 0, 0, 100),
            ),
            (
                "Mixer/Master presets/Warm tape EQ",
                None,
                Action::MixPreset(true, 2, -2, 90),
            ),
            (
                "Mixer/Master presets/Gentle smile EQ",
                None,
                Action::MixPreset(true, 2, 2, 80),
            ),
            (
                "Mixer/Master presets/Bright clarity",
                None,
                Action::MixPreset(true, -1, 2, 85),
            ),
            ("Playback/SoundFont effects…", None, Action::Effects),
            (
                "Playback/Virtual piano…",
                Some('k'),
                Action::VirtualKeyboard,
            ),
            ("Playback/Load SoundFont…", None, Action::LoadFont),
            ("Playback/Refresh Devices", None, Action::Refresh),
            ("Playback/Audio input latency…", None, Action::InputLatency),
            (
                "Track/Punch/Set Punch In at Playhead",
                None,
                Action::PunchIn,
            ),
            (
                "Track/Punch/Set Punch Out at Playhead",
                None,
                Action::PunchOut,
            ),
            ("Track/Punch/Clear Punch Range", None, Action::PunchClear),
            (
                "Playback/Measure audio input latency",
                None,
                Action::MeasureLatency,
            ),
            (
                "File/Clean Up Unused Recordings…",
                None,
                Action::CleanRecordings,
            ),
        ] {
            menu_item(&mut menu, path, key, tx, action);
        }
        // UI: discoverable help; F1 is the conventional key.
        for (path, shortcut, action) in [
            (
                "Help/Keyboard Shortcuts",
                Shortcut::from_key(Key::F1),
                Action::Shortcuts,
            ),
            ("Help/About", Shortcut::None, Action::About),
        ] {
            menu.add(path, shortcut, MenuFlag::Normal, move |_| tx.send(action));
        }

        let mut play = button(16, 43, 58, "Play", tx, Action::TogglePlayback);
        play.set_color(ACCENT);
        play.set_label_color(BG);
        button(79, 43, 48, "Stop", tx, Action::Stop)
            .set_tooltip("Stop playback or keep the recording; click twice to rewind");
        play.set_tooltip("Play or pause (Space)");
        let mut looping = fltk::button::ToggleButton::new(187, 43, 51, 29, "Loop");
        looping.set_selection_color(theme::ACTIVE);
        looping.set_tooltip("Loop playback from the cue");
        let clock = flat_label(246, 43, 100, 29, "00:00.0", 17, ACCENT);
        let mut chord = flat_label(344, 43, 68, 29, "—", 13, TEXT);
        chord.set_frame(FrameType::DownBox);
        chord.set_color(PANEL);
        chord.set_tooltip("Chord at the playhead");
        let mut key_signature = flat_label(419, 43, 99, 29, "Key —", 12, TEXT);
        let mut transpose_amount = flat_label(547, 43, 92, 29, "Transpose 0", 12, TEXT);
        for field in [&mut key_signature, &mut transpose_amount] {
            field.set_frame(FrameType::DownBox);
            field.set_color(PANEL);
        }
        for (x, change, hint) in [
            (
                519,
                Action::KeyStep as fn(i8) -> Action,
                "Key signature (circle of fifths)",
            ),
            (
                640,
                Action::TransposeStep as fn(i8) -> Action,
                "Transpose by one semitone",
            ),
        ] {
            for (y, symbol, step) in [(43, "@8>", 1), (58, "@2>", -1)] {
                let mut arrow = fltk::button::Button::new(x, y, 20, 15, symbol);
                arrow.set_label_size(9);
                arrow.set_tooltip(hint);
                arrow.emit(tx, change(step));
            }
        }
        flat_label(665, 43, 34, 29, "BPM", 13, SUBTLE);
        // FIX: 57 px could not show "120.000" (it scrolled to "20.000"); widen into free space.
        let mut bpm = Input::new(701, 43, 69, 30, None);
        bpm.set_trigger(fltk::enums::CallbackTrigger::EnterKey);
        bpm.emit(tx, Action::Tempo);
        for (y, symbol, step, hint) in [
            (43, "@8>", 1, "Increase tempo by 1 BPM"),
            (58, "@2>", -1, "Decrease tempo by 1 BPM"),
        ] {
            let mut arrow = fltk::button::RepeatButton::new(771, y, 20, 15, symbol);
            arrow.set_label_size(9);
            arrow.set_tooltip(hint);
            arrow.emit(tx, Action::TempoStep(step));
        }
        button(804, 43, 125, "Audio / MIDI…", tx, Action::Devices)
            .set_tooltip("MIDI controller, audio devices and SoundFont");

        flat_label(16, 85, 37, 25, "View", 13, SUBTLE);
        let mut add_track = button(232, 83, 68, "+ Add", tx, Action::AddTrack);
        let mut remove_track = button(306, 83, 32, "−", tx, Action::RemoveTrack);
        add_track.set_frame(FrameType::FlatBox);
        add_track.set_color(Color::from_rgb(41, 81, 77));
        add_track.set_tooltip("Add a MIDI track");
        remove_track.set_frame(FrameType::FlatBox);
        remove_track.set_color(PANEL);
        remove_track.set_tooltip("Remove selected track");
        let mut piano_track = Choice::new(232, 83, 106, 29, None);
        piano_track.set_tooltip("Choose the track to edit in the piano roll");
        piano_track.set_callback(move |choice| {
            if let Ok(index) = usize::try_from(choice.value()) {
                tx.send(Action::Lane(index, false));
            }
        });
        piano_track.hide();
        button(16, 633, 100, "Presets…", tx, Action::BrowsePresets)
            .set_tooltip("Choose an instrument for the selected track");
        menu.add(
            "Playback/Play or pause",
            Shortcut::None,
            MenuFlag::Normal,
            move |_| tx.send(Action::TogglePlayback),
        );

        let first_label = flat_label(362, 85, 66, 25, "First beat", 13, SUBTLE);
        let mut beat = number(428, 85, 62, 1);
        let pitch_label = flat_label(574, 85, 62, 25, "Top key", 13, SUBTLE);
        let mut pitch = number(636, 85, 50, 83);
        for field in [&mut beat, &mut pitch] {
            field.set_trigger(fltk::enums::CallbackTrigger::EnterKey);
            field.emit(tx, Action::View);
        }
        let mut go = button(496, 83, 48, "Go", tx, Action::View);
        go.set_tooltip("Jump to the first beat and top key entered here");
        let snap_label = flat_label(710, 85, 42, 25, "Snap", 13, SUBTLE);
        let mut snap = Choice::new(752, 84, 93, 28, None);
        snap.add_choice("Quarter|Eighth|16th|32nd");
        snap.set_value(2);
        snap.set_tooltip("Grid that drawn, moved and quantized notes snap to");
        snap.emit(tx, Action::View);
        let length_label = flat_label(872, 85, 77, 25, "New length", 13, SUBTLE);
        let mut length = Choice::new(951, 84, 93, 28, None);
        length.add_choice("Quarter|Eighth|16th|32nd");
        length.set_value(2);
        length.set_tooltip("Length of a note added with one click");

        let mut arrangement = Frame::new(16, 120, WIDTH - 32, 230, None);
        let preview = Rc::new(std::cell::Cell::new(None));
        let drawn_preview = Rc::clone(&preview);
        let data = Rc::clone(model);
        arrangement.draw(move |f| {
            if let Ok(m) = data.try_borrow() {
                if m.mixer {
                    mixer::paint(f, &m);
                    return;
                }
                track_view::draw_tracks(f, &m, drawn_preview.get());
                track_view::draw_playhead(f, &m, track_view::GUTTER);
            }
        });
        let data = Rc::clone(model);
        let mut mixer_drag = None;
        let mut wave_drag = None;
        arrangement.handle(move |f, e| {
            data.try_borrow().is_ok_and(|m| {
                if m.mixer {
                    mixer::handle(f, &m, e, tx, &mut mixer_drag)
                } else {
                    track_view::handle(f, &m, e, tx, &mut wave_drag, &preview)
                }
            })
        });
        let mut grid = Frame::new(16, 350, WIDTH - 32, 272, None);
        grid.set_frame(FrameType::FlatBox);
        piano::install(&mut grid, model, tx);
        // Studio's Select/Pencil selector, extended with Orch's velocity and chord tools.
        let mut roll_tool = Choice::new(124, 633, 107, 26, None);
        roll_tool.add_choice(
            "Pencil|Select|Velocity|Chord tone|Chord shape|1st inversion|Arp up|Arp down|Strum|Fit motif",
        );
        roll_tool.set_value(0);
        roll_tool.set_tooltip(
            "Piano roll tool. Shift or Ctrl extends the selection; double-click edits a note.",
        );
        roll_tool.set_callback(move |tool| {
            if let Some(&mode) = piano::Tool::OPTIONS.get(tool.value() as usize) {
                tx.send(Action::RollTool(mode));
            }
        });
        let start_label = flat_label(249, 634, 76, 24, "Start tick", 13, SUBTLE);
        let start = number(323, 633, 75, 0);
        let key_label = flat_label(412, 634, 28, 24, "Key", 13, SUBTLE);
        let key = number(445, 633, 49, 60);
        let duration_label = flat_label(510, 634, 84, 24, "Length ticks", 13, SUBTLE);
        let duration = number(593, 633, 70, 120);
        let velocity_label = flat_label(680, 634, 55, 24, "Velocity", 13, SUBTLE);
        let velocity = number(741, 633, 51, 96);
        let apply_note = button(808, 631, 62, "Apply", tx, Action::ApplyNote);
        let quantize = button(879, 631, 76, "Quantize", tx, Action::SnapNote);
        let delete = button(964, 631, 66, "Delete", tx, Action::DeleteNote);
        let mut toggle_editor = Choice::new(55, 83, 158, 29, None);
        toggle_editor.add_choice("Split view|Full track view|Full piano roll|Track mixer");
        toggle_editor.set_value(0);
        toggle_editor.emit(tx, Action::ToggleEditor);
        let mut metronome = fltk::button::ToggleButton::new(945, 43, 116, 29, "Metronome");
        metronome.set_selection_color(theme::ACTIVE);
        metronome.set_tooltip("Toggle the click or drum pattern, including during playback.");
        metronome.emit(tx, Action::MetronomeChanged);
        let mut rhythm = Choice::new(1049, 84, 115, 28, None);
        rhythm.add_choice(rhythm::Pattern::LABELS);
        rhythm.set_value(0);
        rhythm.set_tooltip("Metronome sound or drum pattern");
        rhythm.emit(tx, Action::MetronomeChanged);
        let mut record = button(132, 43, 50, "Rec", tx, Action::Record);
        record.set_label_color(Color::from_rgb(255, 139, 146));
        record.set_tooltip("Start a new MIDI take. Press Stop to keep it.");

        let mut piano_dock = button(1035, 631, 129, "Virtual piano", tx, Action::VirtualKeyboard);
        piano_dock.set_tooltip(
            "Open the piano. Its note keys stay playable in the main window when docked.",
        );
        let mut commit_pattern = button(600, 683, 129, "Commit pattern", tx, Action::CommitPattern);
        commit_pattern.set_tooltip("Add the previewed chord or motif notes. Esc discards them.");
        commit_pattern.hide();
        let mut status = flat_label(
            16,
            682,
            570,
            32,
            "Double-click a MIDI lane to edit notes or a WAV clip to set its start.",
            13,
            SUBTLE,
        );

        status.set_align(Align::Inside | Align::Left | Align::Clip);
        // Full error messages and export paths may be wider than the status strip.
        status.handle(|frame, event| {
            if event == Event::Enter {
                frame.set_tooltip(&frame.label());
            }
            false
        });

        // Keep the active instrument visible in the full piano roll and mixer as well
        // as in the arrangement. The footer remains available in every view.
        let mut track_context = flat_label(746, 682, 418, 32, "", 13, TEXT);
        track_context.set_align(Align::Inside | Align::Right | Align::Clip);

        let piano_tools = vec![
            roll_tool.as_base_widget(),
            pitch_label.as_base_widget(),
            pitch.as_base_widget(),
            snap_label.as_base_widget(),
            snap.as_base_widget(),
            length_label.as_base_widget(),
            length.as_base_widget(),
            start_label.as_base_widget(),
            start.as_base_widget(),
            key_label.as_base_widget(),
            key.as_base_widget(),
            duration_label.as_base_widget(),
            duration.as_base_widget(),
            velocity_label.as_base_widget(),
            velocity.as_base_widget(),
            apply_note.as_base_widget(),
            quantize.as_base_widget(),
            delete.as_base_widget(),
        ];
        let navigation_tools = vec![
            first_label.as_base_widget(),
            beat.as_base_widget(),
            go.as_base_widget(),
        ];
        use fltk::valuator::{Scrollbar, ScrollbarType};
        let mut time_scroll = Scrollbar::new(16, 606, WIDTH - 32, SCROLL, None);
        time_scroll.set_type(ScrollbarType::Horizontal);
        time_scroll.set_callback(move |bar| tx.send(Action::ScrollTime(bar.value() as u64)));
        time_scroll.set_linesize(1);
        let mut track_scroll = Scrollbar::new(WIDTH - 32, 120, SCROLL, 220, None);
        track_scroll.set_linesize(1);
        track_scroll.set_callback(move |bar| tx.send(Action::ScrollTracks(bar.value() as usize)));
        let mut pitch_scroll = Scrollbar::new(WIDTH - 32, 340, SCROLL, 266, None);
        pitch_scroll.set_linesize(1);
        pitch_scroll.set_callback(move |bar| tx.send(Action::ScrollPitch(127 - bar.value() as u8)));
        let mut mixer_scroll = Scrollbar::new(16, 606, WIDTH - 32, SCROLL, None);
        mixer_scroll.set_type(ScrollbarType::Horizontal);
        mixer_scroll.set_linesize(1);
        mixer_scroll.set_callback(move |bar| tx.send(Action::ScrollMixer(bar.value() as usize)));
        win.end();
        let mut devices = Window::new(180, 160, 556, 320, "Audio and MIDI");
        devices.set_color(BG);
        flat_label(18, 14, 520, 25, "Input devices", 16, TEXT);
        flat_label(18, 48, 113, 28, "MIDI controller", 13, SUBTLE);
        let mut audio_input_label = flat_label(18, 86, 113, 28, "Audio input", 13, SUBTLE);
        flat_label(18, 142, 520, 25, "Playback", 16, TEXT);
        flat_label(18, 176, 113, 28, "MIDI output", 13, SUBTLE);
        flat_label(18, 214, 113, 28, "Audio output", 13, SUBTLE);
        let mut output = Choice::new(137, 176, 399, 28, None);
        output.add_choice("Software SoundFont");
        output.set_value(0);
        output.emit(tx, Action::OutputChanged);
        button(137, 251, 93, "Load SF2…", tx, Action::LoadFont);
        let font = flat_label(238, 251, 298, 29, "Choose an SF2 file", 12, SUBTLE);
        let mut audio_input = Choice::new(137, 86, 399, 28, None);
        audio_input.add_choice("Audio input…");
        audio_input.set_value(0);
        audio_input.set_tooltip(
            "Choose a microphone or audio-interface input, then press Record to capture a WAV take.",
        );
        audio_input.emit(tx, Action::AudioInputChanged);
        // IMPROVEMENT: live input level, shown whenever an audio input is selected.
        let mut input_level = fltk::misc::Progress::new(137, 117, 399, 5, None);
        input_level.set_minimum(0.0);
        input_level.set_maximum(100.0);
        input_level.set_value(0.0);
        input_level.set_color(Color::from_rgb(30, 34, 42));
        input_level.set_selection_color(Color::from_rgb(70, 190, 110));
        input_level.set_frame(fltk::enums::FrameType::FlatBox);
        input_level.set_tooltip("Input level of the selected audio input");
        if !edition::current().production {
            // Composer edition: MIDI-only capture, so the audio-input row is hidden.
            audio_input_label.hide();
            audio_input.hide();
            input_level.hide();
        }
        let mut midi_input = Choice::new(137, 48, 399, 28, None);
        midi_input.add_choice("No MIDI controller");
        midi_input.set_value(0);
        midi_input.set_tooltip("Play or record with a MIDI keyboard or controller.");
        midi_input.emit(tx, Action::MidiInputChanged);
        let mut audio_device = Choice::new(137, 214, 399, 28, None);
        audio_device.add_choice("System default");
        audio_device.set_value(0);
        audio_device.set_tooltip("Audio destination for the software SoundFont synthesizer.");
        audio_device.emit(tx, Action::OutputChanged);
        button(18, 279, 112, "Rescan devices", tx, Action::Refresh);
        devices.end();
        if !edition::current().production {
            // FIX: close the gap left by the hidden audio-input row (y 86..142) so the
            // composer edition's dialog has no empty band.
            const ROW: i32 = 56;
            for mut widget in (0..devices.children()).filter_map(|i| devices.child(i)) {
                if widget.y() >= 142 {
                    widget.resize(widget.x(), widget.y() - ROW, widget.w(), widget.h());
                }
            }
            devices.set_size(devices.w(), devices.h() - ROW);
        }
        // Keep controls at native size; only the editor expands across a wide window.
        let anchored: Vec<_> = (0..win.children())
            .filter_map(|i| win.child(i))
            .map(|widget| {
                let bounds = (widget.x(), widget.y(), widget.w(), widget.h());
                (widget, bounds)
            })
            .collect();
        win.resizable(&grid);
        let layout_grid = grid.clone();
        let layout_tracks = arrangement.clone();
        let (mut time_bar, mut track_bar, mut pitch_bar, mut mixer_bar) = (
            time_scroll.clone(),
            track_scroll.clone(),
            pitch_scroll.clone(),
            mixer_scroll.clone(),
        );
        let data = model.clone();
        let footer = track_context.as_widget_ptr() as usize;
        win.resize_callback(move |_, _, _, w, h| {
            for (widget, (x, y, width, height)) in &anchored {
                let mut widget = widget.clone();
                let py = if *y >= 631 { y + h - HEIGHT } else { *y };
                // The right-aligned active-track footer should follow the window edge.
                let px = if widget.as_widget_ptr() as usize == footer {
                    x + w - WIDTH
                } else {
                    *x
                };
                widget.resize(px, py, if *y == 0 { w } else { *width }, *height);
            }
            let mut grid = layout_grid.clone();
            let mut tracks = layout_tracks.clone();
            let height = h - 228 - SCROLL;
            let split = if !grid.visible() {
                height
            } else if tracks.visible() {
                height * 45 / 100
            } else {
                0
            };
            let mixer = data.try_borrow().is_ok_and(|model| model.mixer);
            let width = w - 32 - if mixer { 0 } else { SCROLL };
            tracks.resize(16, 120, width, split.max(1));
            grid.resize(16, 120 + split, width, (height - split).max(1));
            time_bar.resize(16, 120 + height, width, SCROLL);
            mixer_bar.resize(16, 120 + height, width, SCROLL);
            track_bar.resize(16 + width, 120 + RULER, SCROLL, (split - RULER).max(1));
            tx.send(Action::ResizeScrollbars);
            pitch_bar.resize(
                16 + width,
                120 + split + RULER,
                SCROLL,
                (height - split - RULER).max(1),
            );
        });
        // FIX: FLTK turns an unhandled Esc into a window close, which quit the app
        // at once when nothing was unsaved. Esc now only discards a chord preview.
        win.set_callback(move |_| {
            if app::event() == Event::Shortcut && app::event_key() == Key::Escape {
                tx.send(Action::CancelPattern);
            } else {
                tx.send(Action::Quit);
            }
        });
        let mut effects = Window::new(180, 160, 400, 188, "SoundFont effects");
        effects.set_color(BG);
        for (index, label) in ["Reverb", "Chorus", "Delay"].into_iter().enumerate() {
            let y = 14 + index as i32 * 56;
            flat_label(16, y, 75, 32, label, 14, TEXT);
            let mut slider = fltk::valuator::HorNiceSlider::new(96, y, 234, 32, None);
            slider.set_bounds(0., 100.);
            slider.set_step(1., 1);
            let mut readout = flat_label(342, y, 52, 32, "0%", 14, ACCENT);
            let levels = model.borrow().effects.clone();
            slider.set_callback(move |s| {
                let amount = s.value().round() as u8;
                levels.set(index, amount);
                readout.set_label(&format!("{amount}%"));
            });
        }
        effects.end();
        let mut preset_window = Window::new(130, 120, 590, 510, "SoundFont presets · Bank / Patch");
        let preset = fltk::browser::HoldBrowser::new(12, 12, 566, 442, None);
        preset_window.resizable(&preset);
        preset_window.make_modal(true);
        button(12, 466, 150, "Apply to track", tx, Action::Preset);
        button(174, 466, 150, "Load SF2…", tx, Action::LoadFont);
        preset_window.end();
        let shortcuts = theme::shortcuts_window();
        Self {
            shortcuts,
            effects,
            win,
            arrangement,
            preset,
            preset_window,
            piano_track,
            track_choices: Vec::new(),
            add_track,
            remove_track,
            keyboard: keyboard::Keyboard::new(tx),
            last_stop: None,
            piano_error: None,
            presets: Vec::new(),
            bpm,
            output,
            audio_device,
            midi_input,
            devices,
            audio_input,
            input_level,
            font,
            looping,
            metronome,
            rhythm,
            beat,
            pitch,
            snap,
            length,
            start,
            key,
            duration,
            velocity,
            grid,
            toggle_editor,
            navigation_tools,
            piano_tools,

            status,
            track_context,
            commit_pattern,
            clock,
            play,
            record,
            chord,
            key_signature,
            transpose_amount,
            piano_dock,
            time_scroll,
            track_scroll,
            pitch_scroll,
            mixer_scroll,
        }
    }

    fn preset_line(&self, track: &song::Track) -> i32 {
        let bank = i32::from(track.setting(Some(0))) + if track.channel == 9 { 128 } else { 0 };
        let program = i32::from(track.setting(None));
        self.presets
            .iter()
            .position(|&(b, p)| b == bank && p == program)
            .map_or(0, |i| i as i32 + 1)
    }

    fn sync(&mut self, model: &mut Model) {
        // Edits move chords and tempo; keep the live arpeggiator current.
        if model.arp_mode != recording::ArpMode::Off {
            push_arp(self, model);
        }
        if self.keyboard.connected() || model.midi_monitor.is_some() {
            match connect_piano(self, model) {
                Ok(()) => self.piano_error = None,
                Err(error) => {
                    self.keyboard.disconnect();
                    // Report only when the failure changes; sync runs after every
                    // action and must not overwrite "Playing", "Saved", etc.
                    let message = error.to_string();
                    if self.piano_error.as_deref() != Some(&message) {
                        self.status.set_label(&message);
                        self.piano_error = Some(message);
                    }
                }
            }
        }
        let path = model
            .path
            .as_ref()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy())
            .unwrap_or_else(|| "Untitled MIDI".into());
        self.win.set_label(&format!(
            "{}{} — {} {}",
            if model.dirty { "* " } else { "" },
            path,
            edition::current().name,
            edition::current().version
        ));
        if model.track_view {
            self.piano_track.hide();
            self.add_track.show();
            self.remove_track.show();
        } else {
            let choices: Vec<_> = model
                .song
                .tracks
                .iter()
                .enumerate()
                .map(|(index, track)| format!("{} {}", index + 1, menu_label(&track.name())))
                .collect();
            if choices != self.track_choices {
                self.piano_track.clear();
                for label in &choices {
                    self.piano_track.add_choice(label);
                }
                self.track_choices = choices;
            }
            self.piano_track.set_value(model.track as i32);
            self.add_track.hide();
            self.remove_track.hide();
            self.piano_track.show();
        }
        let track = &model.song.tracks[model.track];
        let context = format!(
            "Track {} · {} · {}",
            model.track + 1,
            track.name(),
            gm::resolved(track, model.font.as_deref())
        );
        self.track_context.set_label(&context);
        self.track_context.set_tooltip(&context);
        self.preset.select(self.preset_line(track));
        self.bpm.set_value(&bpm_text(model.song.bpm()));
        self.beat.set_value(&(model.view_beat + 1).to_string());
        self.pitch.set_value(&model.high_key.to_string());
        model.step = division(model.song.ppq, self.snap.value());
        if model.mixer {
            model.lanes.clear();
            model.notes.clear();
        } else if model.track_view {
            model.lanes = model
                .song
                .tracks
                .iter()
                .map(|track| track.notes())
                .collect();
            model.notes.clone_from(&model.lanes[model.track]);
        } else {
            model.notes = track.notes();
            model.lanes = if model.ghost_notes {
                model.song.tracks.iter().map(song::Track::notes).collect()
            } else {
                Vec::new()
            };
        }
        let width = self.win.w() - 32 - if model.mixer { 0 } else { SCROLL };
        let height = self.win.h() - 228 - SCROLL;
        let split = if model.tracks_only {
            height
        } else if model.track_view {
            height * 45 / 100
        } else {
            0
        };
        self.arrangement.resize(16, 120, width, split.max(1));
        if model.track_view {
            self.arrangement.show();
        } else {
            self.arrangement.hide();
        }
        self.grid
            .resize(16, 120 + split, width, (height - split).max(1));
        if model.tracks_only {
            self.grid.hide();
        } else {
            self.grid.show();
        }
        self.time_scroll.resize(16, 120 + height, width, SCROLL);
        self.mixer_scroll.resize(16, 120 + height, width, SCROLL);
        self.track_scroll
            .resize(16 + width, 120 + RULER, SCROLL, (split - RULER).max(1));
        self.pitch_scroll.resize(
            16 + width,
            120 + split + RULER,
            SCROLL,
            (height - split - RULER).max(1),
        );
        for (bar, visible) in [
            (&mut self.time_scroll, !model.mixer),
            (&mut self.mixer_scroll, model.mixer),
            (&mut self.track_scroll, model.track_view && !model.mixer),
            (&mut self.pitch_scroll, !model.tracks_only),
        ] {
            if visible {
                bar.show();
            } else {
                bar.hide();
            }
        }
        model.last_beat = model.song.end_tick().div_ceil(u64::from(model.song.ppq));
        self.sync_scrollbars(model);
        for tool in &mut self.piano_tools {
            if model.tracks_only {
                tool.hide()
            } else {
                tool.show()
            }
        }
        for tool in &mut self.navigation_tools {
            if model.mixer {
                tool.hide()
            } else {
                tool.show()
            }
        }
        self.toggle_editor.set_value(if model.mixer {
            3
        } else if model.tracks_only {
            1
        } else if model.track_view {
            0
        } else {
            2
        });
        if model.shown_track != model.track {
            model.shown_track = model.track;
            model.pattern_preview.clear();
            model.selected.clear();
        }
        if !model.selected.is_empty() {
            // Drop selections that an edit, undo or track switch made stale.
            let notes: std::collections::HashSet<_> = model.notes.iter().copied().collect();
            model.selected.retain(|note| notes.contains(note));
        }
        if let Some(note) = model.selected.first() {
            self.start.set_value(&note.start.to_string());
            self.key.set_value(&note.key.to_string());
            self.duration
                .set_value(&(note.end - note.start).to_string());
            self.velocity.set_value(&note.velocity.to_string());
        }
        if !model.tracks_only && !model.pattern_preview.is_empty() {
            self.commit_pattern.show();
        } else {
            self.commit_pattern.hide();
        }
        model.cache_music();
        self.update_music_display(model);
        self.grid.redraw();
        self.arrangement.redraw();
    }

    fn sync_scrollbars(&mut self, model: &Model) {
        let max = model
            .last_beat
            .saturating_sub(BEATS)
            .max(model.view_beat)
            .min(i32::MAX as u64 - BEATS);
        self.time_scroll.scroll_value(
            model.view_beat.min(max) as i32,
            BEATS as i32,
            0,
            (max + BEATS) as i32,
        );
        self.pitch_scroll
            .scroll_value(i32::from(127 - model.high_key), ROWS, 0, 128);
        let rows = track_view::visible_rows(&self.arrangement).min(model.song.tracks.len());
        let strips = mixer::visible_strips(&self.arrangement).min(model.song.tracks.len());
        let count = model.song.tracks.len();
        self.track_scroll.scroll_value(
            model.track_scroll.min(count - rows) as i32,
            rows as i32,
            0,
            count as i32,
        );
        self.mixer_scroll.scroll_value(
            model.mixer_scroll.min(count - strips) as i32,
            strips as i32,
            0,
            count as i32,
        );
    }

    fn update_music_display(&mut self, model: &Model) {
        // Read the transport state here so keyboard actions and natural completion
        // update the same controls as mouse clicks.
        let playing = model.playback.as_ref().is_some_and(|playback| {
            !playback.progress.paused.load(Ordering::Relaxed)
                && !playback.progress.done.load(Ordering::Relaxed)
        });
        let play_label = if playing { "Pause" } else { "Play" };
        if self.play.label() != play_label {
            self.play.set_label(play_label);
            self.play
                .set_color(if playing { theme::ACTIVE } else { ACCENT });
            self.play.set_label_color(if playing { TEXT } else { BG });
        }
        let recording = model.recording.is_some();
        // Playback and a new take are unavailable while recording or bouncing.
        // Mirror the action guards instead of leaving apparently clickable controls.
        let busy = recording || model.vst_bounce_in_progress;
        if self.play.active() == busy {
            if busy {
                self.play.deactivate();
                self.record.deactivate();
            } else {
                self.play.activate();
                self.record.activate();
            }
        }
        let record_label = if recording { "REC ●" } else { "Rec" };
        if self.record.label() != record_label {
            self.record.set_label(record_label);
            self.record.set_color(if recording {
                Color::from_rgb(116, 40, 54)
            } else {
                PANEL
            });
        }
        let key = model
            .keys
            .get(
                model
                    .keys
                    .partition_point(|&(tick, _)| tick <= model.playhead)
                    .wrapping_sub(1),
            )
            .map(|entry| entry.1);
        let chord = model
            .chords
            .get(
                model
                    .chords
                    .partition_point(|&(tick, _)| tick <= model.playhead)
                    .wrapping_sub(1),
            )
            .and_then(|entry| entry.1)
            .map_or_else(
                || "—".to_owned(),
                |chord| chord.label(key.is_some_and(|k| k.0 < 0)),
            );
        if self.chord.label() != chord {
            self.chord.set_label(&chord);
            self.chord.set_tooltip(&chord);
        }
        let signature = key.map_or_else(
            || "Key —".to_owned(),
            |key| format!("Key {}", harmony::key_name(key)),
        );
        if self.key_signature.label() != signature {
            self.key_signature.set_label(&signature);
            self.key_signature.set_tooltip(&signature);
        }
        let amount = format!("Transpose {:+}", model.song.transposed);
        if self.transpose_amount.label() != amount {
            self.transpose_amount.set_label(&amount);
            self.transpose_amount
                .set_tooltip("Cumulative semitone shift since open or new song");
        }
        let dock = if self.keyboard.docked() {
            if model.recording.is_some() {
                "Docked · REC"
            } else if playing {
                "Docked · PLAY"
            } else {
                "Piano docked"
            }
        } else {
            "Virtual piano"
        };
        if self.piano_dock.label() != dock {
            self.piano_dock.set_label(dock);
        }
    }

    fn advance_playhead(&mut self, model: &mut Model, micros: u64) {
        let tick = (model.tick_at_time)(micros);
        if tick != model.playhead {
            model.playhead = tick;
            // Tempo changes and chord changes reach the live arpeggiator as they pass.
            if model.arp_mode != recording::ArpMode::Off {
                push_arp(self, model);
            }
            let beat = tick / u64::from(model.song.ppq);
            if model.follow_playhead && (beat < model.view_beat || beat >= model.view_beat + BEATS)
            {
                model.view_beat = beat / BEATS * BEATS;
                self.beat.set_value(&(model.view_beat + 1).to_string());
                self.sync_scrollbars(model);
            }
            self.grid.redraw();
            self.arrangement.redraw();
        }
    }

    fn set_font(&mut self, model: &mut Model, path: &Path) -> song::Result<()> {
        let font = audio::load_font(path)?;
        self.presets.clear();
        self.preset.clear();
        let mut entries: Vec<_> = font.get_presets().iter().collect();
        entries.sort_by_key(|preset| (preset.get_bank_number(), preset.get_patch_number()));
        for preset in entries {
            let bank = preset.get_bank_number();
            let program = preset.get_patch_number();
            if !(0..=255).contains(&bank) || !(0..=127).contains(&program) {
                continue;
            }
            self.presets.push((bank, program));
            let name = menu_label(preset.get_name());
            self.preset
                .add(&format!("{bank:03} / {program:03}   {name}"));
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        self.font
            .set_label(&name.chars().take(23).collect::<String>());
        self.font.set_tooltip(&name);
        model.playback = None;
        model.font = Some(font);
        self.output.set_value(0);
        Ok(())
    }

    fn audio_choice(&self, model: &Model) -> Option<AudioChoice> {
        self.audio_input
            .value()
            .checked_sub(1)
            .and_then(|index| model.audio_inputs.get(index as usize))
            .cloned()
    }

    /// Reopens the level meter for the selected input and loads its saved latency.
    fn restart_meter(&mut self, model: &mut Model) -> song::Result<()> {
        model.input_meter = None;
        self.input_level.set_value(0.0);
        let Some((name, ordinal, routing)) = self.audio_choice(model) else {
            return Ok(());
        };
        model.input_latency_ms = model
            .settings
            .get_u32(&audio_input::latency_key(&name, ordinal))
            .filter(|ms| *ms <= 1000)
            .unwrap_or(0);
        if model.audio_recorder.is_none() {
            let device = audio_input::find_input(&name, ordinal)?;
            model.input_meter = Some(audio_input::InputMeter::start(&device.device, routing)?);
        }
        Ok(())
    }

    /// Maps a peak to the meter: -60 dBFS..0 dBFS fills the bar, red when clipping.
    fn show_level(&mut self, peak: f32) {
        let db = 20.0 * peak.max(1e-6).log10();
        let value = f64::from(((db + 60.0) / 60.0 * 100.0).clamp(0.0, 100.0));
        self.input_level.set_selection_color(if peak >= 1.0 {
            Color::Red
        } else if db > -6.0 {
            Color::from_rgb(230, 190, 60)
        } else {
            Color::from_rgb(70, 190, 110)
        });
        if (self.input_level.value() - value).abs() >= 0.5 {
            self.input_level.set_value(value);
        }
    }

    fn refresh_outputs(&mut self, model: &mut Model) {
        let prior = self
            .output
            .value()
            .checked_sub(1)
            .and_then(|i| model.outputs.get(i as usize))
            .map(|p| p.name.clone());
        match audio::outputs() {
            Ok(outputs) => model.outputs = outputs,
            Err(error) => {
                model.outputs.clear();
                self.status.set_label(&format!(
                    "MIDI output scan: {error}. SF2 playback is still available."
                ));
            }
        }
        self.output.clear();
        self.output.add_choice("Software SoundFont");
        for device in &model.outputs {
            // Menu paths reserve slash and pipe. Keep each OS device as a single item.
            let name = menu_label(&device.name);
            let label = if device.sound_blaster {
                format!("Sound Blaster · {name}")
            } else {
                name
            };
            self.output.add_choice(&label);
        }
        let index = prior.and_then(|name| model.outputs.iter().position(|port| port.name == name));
        self.output.set_value(index.map_or(0, |i| i as i32 + 1));
        let selected = self.audio_device.value();
        let prior = if selected > 0 {
            model
                .sound_devices
                .get((selected - 1) as usize)
                .map(|port| port.name.clone())
        } else {
            None
        };
        model.sound_devices = audio::sound_devices().unwrap_or_default();
        self.audio_device.clear();
        self.audio_device.add_choice("System default");
        for device in &model.sound_devices {
            let name = menu_label(&device.name);
            let name = if audio::is_sound_blaster(&name) {
                format!("Sound Blaster · {name}")
            } else {
                name
            };
            self.audio_device.add_choice(&name);
        }
        let index = prior.and_then(|name| {
            model
                .sound_devices
                .iter()
                .position(|device| device.name == name)
        });
        self.audio_device
            .set_value(index.map_or(0, |i| i as i32 + 1));
        let prior = model
            .inputs
            .get(self.midi_input.value().saturating_sub(1) as usize)
            .filter(|_| self.midi_input.value() > 0)
            .map(|port| port.name.clone());
        let prior_audio = model
            .audio_inputs
            .get(self.audio_input.value().saturating_sub(1) as usize)
            .filter(|_| self.audio_input.value() > 0)
            .cloned();
        // Release the device before enumerating: some drivers hide devices that are open.
        model.input_meter = None;
        // Composer edition never opens capture devices (no mic permission prompts either).
        model.audio_inputs = if !edition::current().production {
            Vec::new()
        } else {
            audio_input::input_devices().unwrap_or_default()
        }
        .into_iter()
        .flat_map(|device| {
            audio_input::Routing::options(device.channels)
                .into_iter()
                .map(move |routing| (device.name.clone(), device.ordinal, routing))
        })
        .collect();
        self.audio_input.clear();
        self.audio_input.add_choice("Audio input…");
        for (name, ordinal, routing) in &model.audio_inputs {
            // Identical interfaces are numbered so they stay distinguishable.
            let name = if *ordinal > 0 {
                format!("{name} ({})", ordinal + 1)
            } else {
                name.clone()
            };
            self.audio_input
                .add_choice(&menu_label(&format!("{name} · {}", routing.label())));
        }
        let index =
            prior_audio.and_then(|prior| model.audio_inputs.iter().position(|i| *i == prior));
        self.audio_input
            .set_value(index.map_or(0, |i| i as i32 + 1));
        if let Err(error) = self.restart_meter(model) {
            self.status
                .set_label(&format!("Audio input level unavailable · {error}"));
        }
        model.inputs = recording::inputs().unwrap_or_default();
        self.fill_midi_inputs(model, prior.as_deref());
    }

    /// Rebuilds the controller menu and selects `select` if it is present.
    fn fill_midi_inputs(&mut self, model: &Model, select: Option<&str>) {
        self.midi_input.clear();
        self.midi_input.add_choice("No MIDI controller");
        for device in &model.inputs {
            self.midi_input.add_choice(&menu_label(&device.name));
        }
        let index = select.and_then(|name| {
            model
                .inputs
                .iter()
                .position(|port| recording::same_device(&port.name, name))
        });
        self.midi_input.set_value(index.map_or(0, |i| i as i32 + 1));
    }
}

/// Finishes the running audio take, if any, and places it on the timeline.
/// Returns a status message, or `None` when no audio input was recording.
fn finish_audio_take(model: &mut Model) -> song::Result<Option<String>> {
    let Some(recorder) = model.audio_recorder.take() else {
        return Ok(None);
    };
    let target = model.record_audio_target.take();
    let take = recorder.finish()?;
    let discard = |message: &str| {
        let _ = std::fs::remove_file(&take.path);
        Ok(Some(message.to_string()))
    };
    let Some(first_sample) = take.first_sample else {
        return discard("The audio input delivered no samples.");
    };
    let Some(placed) = audio_input::place_take(
        model.record_offset,
        model.record_lead,
        first_sample,
        u64::from(model.input_latency_ms) * 1000,
        take.rate,
        take.frames,
    ) else {
        return discard("The audio take ended during the count-in.");
    };
    let wave = wave::Wave::open(&take.path)?;
    let mut edit = wave::ClipEdit::full(&wave);
    // Non-destructive trim: the count-in and latency stay in the file.
    edit.first = placed.trim_frames.min(edit.last.saturating_sub(1));
    let clock = model.song.tempo_clock();
    let target = target.filter(|&index| index < model.song.tracks.len());
    let punch = model.record_punch.clone().filter(|_| target.is_some());
    let mut start_micros = placed.start_micros;
    if let Some(range) = &punch {
        // Keep only the punch range (plus crossfade margins) of the new take.
        match punch::take_piece(&edit, wave.rate, start_micros, range) {
            Some(piece) => {
                start_micros = piece.start;
                edit = piece.edit;
            }
            None => return discard("The audio take did not reach the punch range."),
        }
    }
    let clip = wave::Clip {
        start: clock(start_micros),
        wave,
        edit,
    };
    model.checkpoint();
    let index = match target {
        Some(index) => {
            if let Some(range) = &punch {
                // Existing clips are cut around the range so the take replaces them there.
                let old = std::mem::take(&mut model.song.tracks[index].clips);
                for existing in old {
                    let at = tick_time(&clock, existing.start, u64::MAX);
                    for piece in punch::around(&existing.edit, existing.wave.rate, at, range) {
                        model.song.tracks[index].clips.push(wave::Clip {
                            start: clock(piece.start),
                            wave: existing.wave.clone(),
                            edit: piece.edit,
                        });
                    }
                }
            }
            model.song.tracks[index].clips.push(clip);
            index
        }
        None => {
            let number = model
                .song
                .tracks
                .iter()
                .filter(|track| track.name().starts_with("Audio take"))
                .count()
                + 1;
            let mut track = song::Track::default();
            track.rename(&format!("Audio take {number}"));
            track.clips.push(clip);
            model.song.tracks.push(track);
            model.song.tracks.len() - 1
        }
    };
    model.track = index;
    model.track_scroll = index;
    model.mixer_scroll = index;
    model.dirty = true;
    let mut status = format!(
        "Audio take added ({:.1} s at {} Hz) · {}",
        take.frames as f64 / f64::from(take.rate),
        take.rate,
        take.path.display()
    );
    if take.dropped > 0 {
        status.push_str(&format!(
            " · {} frames dropped: the disk could not keep up",
            take.dropped
        ));
    }
    if take.truncated {
        status.push_str(" · stopped at the maximum take length");
    }
    Ok(Some(status))
}

/// Returns the shared connection for MIDI output `index`, opening it on first use.
/// Reusing one connection avoids "device in use" errors from single-client drivers.
fn midi_connection(model: &mut Model, index: usize) -> song::Result<audio::SharedMidiOut> {
    let port = model
        .outputs
        .get(index)
        .ok_or("Refresh MIDI outputs and choose a device.")?;
    if let Some((name, connection)) = &model.midi_out {
        if *name == port.name {
            return Ok(connection.clone());
        }
    }
    // Close the previous port before opening another one.
    model.midi_out = None;
    let connection = audio::connect_output(&port.port)?;
    model.midi_out = Some((port.name.clone(), connection.clone()));
    Ok(connection)
}

/// A piano output plus, when the GS fallback was chosen, a note to show the user.
type PianoRoute = (Option<(String, audio::SharedMidiOut)>, Option<String>);

/// Where the virtual piano sounds: the selected MIDI output, else the SoundFont, else
/// Windows' built-in GS Wavetable Synth. The fallback changes only the piano's route,
/// not the playback output, so WAV-only projects keep playing through software audio.
fn piano_route(ui: &mut Ui, model: &mut Model) -> song::Result<PianoRoute> {
    let index = match ui.output.value().checked_sub(1) {
        Some(index) => index as usize,
        None if model.font.is_some() => return Ok((None, None)),
        None => match model
            .outputs
            .iter()
            .position(|output| audio::is_gs_wavetable(&output.name))
        {
            Some(index) => {
                let note = format!(
                    "No SoundFont loaded · the virtual piano plays through {}.",
                    model.outputs[index].name
                );
                let name = model.outputs[index].name.clone();
                return Ok((Some((name, midi_connection(model, index)?)), Some(note)));
            }
            None => return Ok((None, None)),
        },
    };
    let name = model
        .outputs
        .get(index)
        .map(|output| output.name.clone())
        .ok_or("Refresh MIDI outputs and choose a device.")?;
    Ok((Some((name, midi_connection(model, index)?)), None))
}

/// Settings key holding the last chosen MIDI output name ("" = Software SoundFont).
const OUTPUT_KEY: &str = "midi-output";

/// Selects the startup output: the one chosen last time, otherwise on Windows the
/// built-in Microsoft GS Wavetable Synth. The port is opened now so a missing or busy
/// device is reported at startup instead of on the first note.
fn startup_output(ui: &mut Ui, model: &mut Model) {
    let index = match model.settings.get(OUTPUT_KEY) {
        // The user chose Software SoundFont; respect it.
        Some("") => return,
        // A saved device that is not plugged in leaves the software default in place.
        Some(name) => model.outputs.iter().position(|output| output.name == name),
        // First run: GS cannot play WAV clips, so keep software output for audio projects.
        None if cfg!(windows) && !model.song.tracks.iter().any(|track| track.is_audio()) => model
            .outputs
            .iter()
            .position(|output| audio::is_gs_wavetable(&output.name)),
        None => None,
    };
    let Some(index) = index else {
        return;
    };
    ui.output.set_value(index as i32 + 1);
    let name = model.outputs[index].name.clone();
    match midi_connection(model, index) {
        Ok(_) => ui.status.set_label(&format!("MIDI output: {name}")),
        Err(error) => {
            ui.output.set_value(0);
            model.midi_out = None;
            ui.status.set_label(&format!(
                "{name} is unavailable ({error}); using software output."
            ));
        }
    }
}

/// Points the virtual piano at the current output without showing its window.
fn connect_piano(ui: &mut Ui, model: &mut Model) -> song::Result<()> {
    let (midi, note) = piano_route(ui, model)?;
    let device = ui
        .audio_device
        .value()
        .checked_sub(1)
        .and_then(|index| model.sound_devices.get(index as usize));
    let changed = ui.keyboard.connect(
        model.font.as_ref(),
        midi,
        &model.song.tracks[model.track],
        model.effects.clone(),
        device,
    )?;
    // Announce the GS fallback only when the route actually switches to it.
    if let Some(note) = note.filter(|_| changed) {
        ui.status.set_label(&note);
    }
    Ok(())
}

/// Settings key holding the last chosen MIDI controller name ("" = none).
const INPUT_KEY: &str = "midi-input";

fn connect_midi_input(ui: &mut Ui, model: &mut Model) -> song::Result<()> {
    ui.keyboard.release_controller(false);
    model.midi_monitor = None;
    model.midi_input_name = None;
    model.midi_lost = None;
    let Some(port) = ui
        .midi_input
        .value()
        .checked_sub(1)
        .and_then(|index| model.inputs.get(index as usize))
    else {
        return Ok(());
    };
    // The controller plays through the piano's live route on the MIDI driver thread.
    match recording::Recording::start(&port.port, ui.keyboard.thru()) {
        Ok(input) => {
            ui.status
                .set_label(&format!("MIDI controller: {}", port.name));
            model.midi_input_name = Some(port.name.clone());
            model.midi_monitor = Some(input);
            model.midi_checked = std::time::Instant::now();
            Ok(())
        }
        Err(error) => {
            ui.midi_input.set_value(0);
            Err(error)
        }
    }
}

/// Reopens the controller chosen last session, or waits for it to be plugged in.
fn startup_midi_input(ui: &mut Ui, model: &mut Model) {
    let Some(name) = model
        .settings
        .get(INPUT_KEY)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
    else {
        return;
    };
    ui.fill_midi_inputs(model, Some(&name));
    if ui.midi_input.value() == 0 {
        model.midi_lost = Some(name);
        return;
    }
    if let Err(error) = connect_midi_input(ui, model) {
        ui.status
            .set_label(&format!("MIDI controller {name} is unavailable: {error}"));
    }
}

/// Every two seconds, notices an unplugged controller (releasing its held notes so
/// nothing hangs) and reopens it when it returns. Returns true when the route changed.
fn watch_midi_input(ui: &mut Ui, model: &mut Model) -> bool {
    let Some(name) = model
        .midi_input_name
        .clone()
        .or_else(|| model.midi_lost.clone())
    else {
        return false;
    };
    if model.midi_checked.elapsed() < std::time::Duration::from_secs(2) {
        return false;
    }
    model.midi_checked = std::time::Instant::now();
    // A failed scan proves nothing; try again next time.
    let Ok(inputs) = recording::inputs() else {
        return false;
    };
    let present = inputs
        .iter()
        .any(|port| recording::same_device(&port.name, &name));
    if model.midi_monitor.is_some() && !present {
        // Keep what already arrived, then end held notes, also in a running take.
        poll_midi_input(ui, model);
        ui.keyboard.release_controller(model.recording.is_some());
        model.midi_monitor = None;
        model.midi_input_name = None;
        model.midi_lost = Some(name.clone());
        ui.status.set_label(&format!(
            "MIDI controller {name} disconnected · it reconnects when plugged back in."
        ));
        return true;
    }
    if model.midi_monitor.is_none() && present {
        model.inputs = inputs;
        ui.fill_midi_inputs(model, Some(&name));
        match connect_midi_input(ui, model) {
            Ok(()) => ui
                .status
                .set_label(&format!("MIDI controller {name} reconnected.")),
            Err(error) => {
                model.midi_lost = Some(name.clone());
                ui.status
                    .set_label(&format!("MIDI controller {name} is back but busy: {error}"));
            }
        }
        return true;
    }
    false
}

/// Captures controller messages queued since the last poll. They have already sounded.
fn poll_midi_input(ui: &Ui, model: &mut Model) {
    let Some(input) = &model.midi_monitor else {
        return;
    };
    for (micros, bytes) in input.events() {
        let time = input.origin() + std::time::Duration::from_micros(micros);
        ui.keyboard.controller(bytes, time);
    }
    let dropped = input.take_dropped();
    model.input_dropped += dropped;
}

/// An audio-input menu entry: device name, ordinal among same-named devices, channels.
type AudioChoice = (String, usize, audio_input::Routing);

/// Lists recordings in `folder` that no clip, undo, or redo state refers to.
/// Only regular files named like takes are considered; links are never followed.
fn unused_recordings(model: &Model, folder: &Path) -> Vec<(PathBuf, u64)> {
    let used: std::collections::HashSet<PathBuf> = std::iter::once(&model.song)
        .chain(&model.undo)
        .chain(&model.redo)
        .flat_map(|song| &song.tracks)
        .flat_map(|track| &track.clips)
        .map(|clip| clip.wave.path.clone())
        .collect();
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut unused: Vec<_> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let meta = entry.path().symlink_metadata().ok()?;
            let take =
                name.starts_with("Audio take ") && name.to_ascii_lowercase().ends_with(".wav");
            if !take || !meta.file_type().is_file() {
                return None;
            }
            let path = entry.path().canonicalize().ok()?;
            (!used.contains(&path)).then_some((path, meta.len()))
        })
        .collect();
    unused.sort();
    unused
}

fn menu_label(label: &str) -> String {
    label
        .replace('/', "⁄")
        .replace('\\', "＼")
        .replace('|', "¦")
        .replace('&', "＆")
}

fn division(ppq: u16, choice: i32) -> Tick {
    (u64::from(ppq) / (1 << choice.clamp(0, 3))).max(1)
}

fn roll_gutter(model: &Model) -> i32 {
    if model.track_view {
        track_view::GUTTER
    } else {
        LABEL
    }
}

fn grid_point(grid: &Frame, model: &Model, x: i32, y: i32) -> Option<GridPoint> {
    let x = x - grid.x() - roll_gutter(model);
    let y = y - grid.y() - RULER;
    let width = grid.w() - roll_gutter(model);
    let height = piano::note_height(grid, model);
    if !(0..width).contains(&x) || !(0..height).contains(&y) {
        return None;
    }
    let ppq = u64::from(model.song.ppq);
    Some(GridPoint {
        tick: model.view_beat * ppq + x as u64 * BEATS * ppq / width as u64,
        key: model.high_key - (((y + 1) * ROWS - 1) / height) as u8,
    })
}

fn note_edge(grid: &Frame, model: &Model, point: GridPoint, x: i32) -> Option<(Note, bool)> {
    let width = u64::try_from(grid.w() - roll_gutter(model)).ok()?;
    let first = model.view_beat * u64::from(model.song.ppq);
    let span = BEATS * u64::from(model.song.ppq);
    let last = first + span;
    let pixel = |tick: Tick| {
        grid.x() + roll_gutter(model) + ((tick.clamp(first, last) - first) * width / span) as i32
    };
    model.notes.iter().rev().find_map(|&note| {
        if note.key != point.key || note.start >= last || note.end <= first {
            return None;
        }
        let left = pixel(note.start);
        let right = pixel(note.end);
        let handle = ((right - left) / 3).clamp(1, 5) as u32;
        if note.start >= first && x.abs_diff(left) <= handle && x <= right {
            Some((note, true))
        } else if note.end <= last && x.abs_diff(right) <= handle && x >= left {
            Some((note, false))
        } else {
            None
        }
    })
}

fn draw_grid(grid: &Frame, model: &Model) {
    let (x, y, w, h) = (grid.x(), grid.y(), grid.w(), grid.h());
    let width = w - roll_gutter(model);
    let height = piano::note_height(grid, model);
    draw::push_clip(x, y, w, h);
    draw::draw_rect_fill(x, y, w, h, PANEL);
    draw::set_font(Font::Helvetica, 12);
    let first_tick = model.view_beat * u64::from(model.song.ppq);
    let shown_ticks = BEATS * u64::from(model.song.ppq);
    let chord_tones = model
        .chords
        .iter()
        .rfind(|&&(tick, _)| tick <= model.playhead)
        .and_then(|&(_, chord)| chord)
        .map_or(0u16, |chord| {
            chord
                .pitches(0, 0)
                .into_iter()
                .fold(0, |bits, key| bits | (1 << (key % 12)))
        });
    for row in 0..ROWS {
        let key = model.high_key - row as u8;
        let black = matches!(key % 12, 1 | 3 | 6 | 8 | 10);
        let top = y + RULER + row * height / ROWS;
        let bottom = y + RULER + (row + 1) * height / ROWS;
        draw::draw_rect_fill(
            x + roll_gutter(model),
            top,
            width,
            bottom - top,
            if black {
                Color::from_rgb(24, 30, 43)
            } else {
                Color::from_rgb(33, 42, 57)
            },
        );
        draw::set_draw_color(Color::from_rgb(53, 66, 85));
        draw::draw_line(x + roll_gutter(model), bottom - 1, x + w, bottom - 1);
        // UI: a keyboard in the gutter instead of a wide empty column of names.
        theme::draw_keys(
            x,
            top,
            roll_gutter(model),
            bottom - top,
            key,
            chord_tones & (1 << (key % 12)) != 0,
        );
    }
    let next_step = model.step - first_tick % model.step;
    if model.step < u64::from(model.song.ppq) {
        draw::set_draw_color(Color::from_rgb(41, 52, 67));
        for offset in (next_step..shown_ticks).step_by(model.step as usize) {
            let line = x + roll_gutter(model) + (offset * width as u64 / shown_ticks) as i32;
            draw::draw_line(line, y + RULER, line, y + h);
        }
    }
    for beat in 0..BEATS {
        let line = x + roll_gutter(model) + (beat * width as u64 / BEATS) as i32;
        let beat = model.view_beat + beat;
        draw::set_draw_color(if beat.is_multiple_of(4) {
            SUBTLE
        } else {
            Color::from_rgb(64, 78, 98)
        });
        draw::draw_line(line, y + RULER, line, y + h);
        draw::set_draw_color(TEXT);
        draw::draw_text2(
            &(beat + 1).to_string(),
            line + 4,
            y + CHORD_BAND,
            48,
            RULER - CHORD_BAND,
            Align::Inside | Align::Left,
        );
    }
    let ghosts = model
        .lanes
        .iter()
        .enumerate()
        .filter(|(index, _)| model.ghost_notes && *index != model.track)
        .flat_map(|(_, notes)| notes.iter().map(|note| (note, true)));
    // Drag outlines and chord previews are drawn by piano.rs on top of this grid.
    let notes = model.notes.iter().map(|note| (note, false));
    let selected: std::collections::HashSet<_> =
        model.selected.iter().map(|note| note.on).collect();
    for (note, ghost) in ghosts.chain(notes) {
        if note.key > model.high_key || model.high_key - note.key >= ROWS as u8 {
            continue;
        }
        let end = note.end.max(note.start + 1);
        if end <= first_tick || note.start >= first_tick + shown_ticks {
            continue;
        }
        let left = x
            + roll_gutter(model)
            + ((note.start.max(first_tick) - first_tick) * width as u64 / shown_ticks) as i32;
        let right = x
            + roll_gutter(model)
            + ((end.min(first_tick + shown_ticks) - first_tick) * width as u64 / shown_ticks)
                as i32;
        let row = i32::from(model.high_key - note.key);
        let top = y + RULER + row * height / ROWS;
        let bottom = y + RULER + (row + 1) * height / ROWS;
        let color = if ghost {
            Color::from_rgb(91, 105, 127)
        } else if !ghost && selected.contains(&note.on) {
            Color::from_rgb(255, 204, 111)
        } else {
            ACCENT
        };
        draw::draw_rect_fill(
            left + 1,
            top + 2,
            (right - left - 2).max(1),
            (bottom - top - 4).max(1),
            color,
        );
    }
    harmony::draw_ruler(grid, model, roll_gutter(model));
    draw::pop_clip();
}

fn number_value(field: &IntInput, min: Tick, max: Tick) -> Option<Tick> {
    field
        .value()
        .trim()
        .parse()
        .ok()
        .filter(|value| (min..=max).contains(value))
}

fn choose(kind: dialog::NativeFileChooserType, title: &str, filter: &str) -> Option<PathBuf> {
    let mut chooser = dialog::NativeFileChooser::new(kind);
    chooser.set_title(title);
    chooser.set_filter(filter);
    if kind == dialog::NativeFileChooserType::BrowseSaveFile {
        chooser.set_option(
            dialog::NativeFileChooserOptions::SaveAsConfirm
                | dialog::NativeFileChooserOptions::UseFilterExt,
        );
    }
    // FLTK can retain a filename even when the native dialog fails or is cancelled.
    match chooser.try_show() {
        Ok(dialog::FileDialogAction::Success) => {}
        Ok(_) => return None,
        Err(error) => {
            dialog::alert_default(&format!("Could not open the file chooser. {error}"));
            return None;
        }
    }
    let path = chooser.filename();
    (!path.as_os_str().is_empty()).then_some(path)
}

fn browse_save(title: &str, filter: &str, ext: &str) -> Option<PathBuf> {
    let mut path = choose(dialog::NativeFileChooserType::BrowseSaveFile, title, filter)?;
    if path.extension().is_none() {
        path.set_extension(ext);
        if path.exists()
            && dialog::choice2_default("Replace the existing file?", "Cancel", "Replace", "")
                != Some(1)
        {
            return None;
        }
    }
    Some(path)
}

fn discard_ok(model: &Model) -> bool {
    !model.dirty
        || dialog::choice2_default("Discard unsaved project edits?", "Cancel", "Discard", "")
            == Some(1)
}

fn live_edit(model: &mut Model, messages: Vec<song::Packet>, rebuild: bool) {
    let Some(playback) = &model.playback else {
        return;
    };
    let old_position = model
        .offset
        .saturating_add(playback.progress.position.load(Ordering::Relaxed));
    let tick = (model.tick_at_time)(old_position);
    let end_tick = (model.tick_at_time)(model.duration_micros);
    let clock = model.song.tempo_clock();
    let time_for = |tick| {
        let mut lo = 0;
        // The tempo clock saturates, so long songs can use the full microsecond range.
        let mut hi = u64::MAX;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if clock(mid) < tick {
                lo = mid + 1
            } else {
                hi = mid
            }
        }
        lo
    };
    let mut timeline = model.song.timeline();
    // Keep transport running through silent sections, including when all tracks are muted.
    timeline.duration = timeline.duration.max(if rebuild {
        time_for(end_tick)
    } else {
        model.duration_micros
    });
    model.duration_micros = timeline.duration;
    if rebuild {
        model.offset = time_for(model.cue).min(timeline.duration.saturating_sub(1));
    }
    rhythm::append(&mut timeline, &model.song, model.click);
    timeline.seek(model.offset);
    if model.recording.is_some() && model.record_lead > 0 && model.offset == model.record_offset {
        rhythm::prepend_count_in(
            &mut timeline,
            model.count_beats,
            model.record_lead / u64::from(model.count_beats),
            model.count_sound,
        );
    }
    let position = time_for(tick)
        .saturating_sub(model.offset)
        .min(timeline.duration);
    let mut messages = messages;
    if rebuild && position > 0 {
        let mut chase = song::Timeline {
            clips: vec![],
            audio_tracks: vec![],
            instrument_tracks: vec![],
            buses: timeline.buses.clone(),
            packets: timeline
                .packets
                .iter()
                .copied()
                .take_while(|p| p.micros < position)
                .collect(),
            duration: position,
        };
        chase.seek(position);
        messages.extend(chase.packets);
    }
    model.tick_at_time = Box::new(clock);
    playback.update(audio::PlaybackEdit {
        timeline,
        messages,
        reposition: rebuild.then_some(position),
    });
}

fn mixer_message(track: usize, channel: u8, controller: Option<u8>, value: u8) -> song::Packet {
    let (bytes, len) = match controller {
        Some(cc) => ([0xb0 | channel, cc, value], 3),
        None => ([0xc0 | channel, value, 0], 2),
    };
    song::Packet {
        track,
        micros: 0,
        bytes,
        len,
    }
}

/// Tempo for display: up to three decimals without trailing zeros (120, 97.5, 133.333).
fn bpm_text(bpm: f64) -> String {
    let text = format!("{bpm:.3}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn tick_time(clock: &dyn Fn(u64) -> Tick, tick: Tick, duration: u64) -> u64 {
    let mut low = 0;
    let mut high = duration;
    while low < high {
        let mid = low + (high - low) / 2;
        if clock(mid) < tick {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    low
}

/// Pushes the arpeggiator settings, tempo and (for Chord Follow) the chord at the
/// playhead to the live MIDI route. Cheap and idempotent: `Thru` ignores repeats.
fn push_arp(ui: &Ui, model: &Model) {
    let thru = ui.keyboard.thru();
    // The step follows the tempo at the playhead; rate is notes per beat.
    let beat = model.song.beat_micros_at(model.playhead);
    let step = std::time::Duration::from_micros(beat / u64::from(model.arp_rate.max(1)));
    thru.set_arp(recording::Arp {
        mode: model.arp_mode,
        step,
        octaves: model.arp_octaves,
    });
    if model.arp_mode == recording::ArpMode::ChordFollow {
        let index = model
            .chords
            .partition_point(|&(at, _)| at <= model.playhead);
        let chord = index
            .checked_sub(1)
            .and_then(|i| model.chords[i].1)
            .map(harmony::Chord::pitch_classes)
            .unwrap_or_default();
        thru.set_chord(&chord);
    }
}

fn halt_playback(model: &mut Model) {
    if let Some(playback) = model.playback.take() {
        model.jump_cue = None;
        let elapsed = playback.progress.position.load(Ordering::Relaxed);
        let position = model.offset.saturating_add(elapsed);
        // A cursor in the release tail resumes from the opening cue.
        if position < model.duration_micros {
            model.playhead = (model.tick_at_time)(position);
            model.cue = model.playhead;
        } else {
            model.cue = 0;
        }
    }
}

enum Background {
    Export(String),
    VstBounce {
        source: usize,
        result: Result<Arc<wave::Wave>, String>,
    },
}

/// Validate target coordinates even if the UI has changed since the event was queued.
fn valid_track_cell(index: usize, column: usize, count: usize) -> bool {
    index < count && column < track_view::HEADERS.len()
}

fn apply(
    action: Action,
    ui: &mut Ui,
    model: &mut Model,
    background: &std::sync::mpsc::Sender<Background>,
) -> song::Result<bool> {
    // Defence in depth: hidden menu entries can still arrive via stale shortcuts.
    if production_only(&action) && !edition::current().production {
        return Err("Audio recording and VST rendering are part of Nu-Digi-Studio.".into());
    }
    if model.vst_bounce_in_progress
        && !matches!(
            action,
            Action::Stop
                | Action::ScrollTime(..)
                | Action::ScrollTracks(..)
                | Action::ScrollPitch(..)
                | Action::ScrollMixer(..)
                | Action::ResizeScrollbars
        )
    {
        return Err("Wait for the VST track bounce to finish before editing the project.".into());
    }
    if model.recording.is_some()
        && !matches!(
            action,
            Action::Stop
                | Action::RecordBacking
                | Action::ScrollTime(..)
                | Action::ScrollTracks(..)
                | Action::ScrollPitch(..)
                | Action::ScrollMixer(..)
                | Action::ResizeScrollbars
                | Action::VirtualKeyboard
                | Action::Devices
                | Action::MetronomeChanged
                | Action::OutputChanged
                | Action::View
                | Action::Lane(..)
                | Action::ToggleEditor
                // Live performance controls are safe during a take.
                | Action::ArpMode(..)
                | Action::ArpRate(..)
                | Action::ArpOctaves(..)
                | Action::CancelPattern
                | Action::Shortcuts
                | Action::About
        )
    {
        return Err("Press Stop to finish the take first.".into());
    }
    match action {
        Action::Shortcuts => ui.shortcuts.show(),
        Action::About => dialog::message_default(&theme::about()),
        Action::Devices => ui.devices.show(),
        Action::MidiInputChanged => {
            let connected = connect_midi_input(ui, model);
            // Remember the choice (or "none") so the controller reopens next session.
            let chosen = model.midi_input_name.clone().unwrap_or_default();
            if model.settings.get(INPUT_KEY) != Some(chosen.as_str()) {
                if let Err(error) = model.settings.set(INPUT_KEY, &chosen) {
                    eprintln!("Could not save the MIDI controller choice: {error}");
                }
            }
            connected?;
        }
        Action::ArpMode(mode) => {
            model.arp_mode = mode;
            push_arp(ui, model);
            ui.status.set_label(match mode {
                recording::ArpMode::Off => "Live arpeggiator off",
                recording::ArpMode::Up => "Arpeggiator: up (hold keys on the controller)",
                recording::ArpMode::Down => "Arpeggiator: down (hold keys on the controller)",
                recording::ArpMode::UpDown => "Arpeggiator: up-down (hold keys on the controller)",
                recording::ArpMode::ChordFollow => {
                    "Arpeggiator: follows the chord at the playhead (hold a key for the register)"
                }
            });
        }
        Action::ArpRate(rate) => {
            model.arp_rate = rate;
            push_arp(ui, model);
        }
        Action::ArpOctaves(octaves) => {
            model.arp_octaves = octaves;
            push_arp(ui, model);
        }
        Action::CountIn(beats) => {
            model.count_beats = beats;
            ui.status.set_label(if beats == 0 {
                "Count-in off"
            } else if beats == 4 {
                "Count-in: 1 bar"
            } else {
                "Count-in: 2 bars"
            });
        }
        Action::CountSound(sound) => {
            model.count_sound = sound;
            ui.status.set_label(&format!("Count-in sound: {sound:?}"));
        }
        Action::KeyStep(step) => {
            let (accidentals, minor) = model
                .keys
                .iter()
                .rfind(|&&(tick, _)| tick <= model.playhead)
                .map_or((0, false), |entry| entry.1);
            let next = accidentals.saturating_add(step).clamp(-7, 7);
            if next != accidentals {
                model.checkpoint();
                model.song.set_key(model.playhead, (next, minor));
            }
        }
        Action::KeySignature => {
            let current = model
                .song
                .key_map()
                .into_iter()
                .rfind(|&(tick, _)| tick <= model.playhead)
                .map_or_else(|| "C major".to_string(), |(_, key)| harmony::key_name(key));
            if let Some(input) =
                dialog::input_default("Key at playhead (e.g. Bb major or F# minor)", &current)
            {
                let (name, mode) = input
                    .trim()
                    .split_once(' ')
                    .ok_or("Enter a note name followed by major or minor.")?;
                let minor = match mode.trim().to_ascii_lowercase().as_str() {
                    "major" => false,
                    "minor" => true,
                    _ => return Err("Use major or minor.".into()),
                };
                let names = if minor {
                    harmony::MINOR
                } else {
                    harmony::MAJOR
                };
                let index = names
                    .iter()
                    .position(|n| n.eq_ignore_ascii_case(name))
                    .ok_or("Use a standard MIDI key signature with up to seven sharps or flats.")?;
                model.checkpoint();
                model.song.set_key(model.playhead, (index as i8 - 7, minor));
            }
        }
        Action::Transpose | Action::TransposeStep(_) => {
            let shift = if let Action::TransposeStep(step) = action {
                step
            } else {
                let Some(value) = dialog::input_default("Transpose song by semitones", "0") else {
                    return Ok(true);
                };
                value
                    .trim()
                    .parse()
                    .map_err(|_| "Enter a signed semitone count.")?
            };
            if shift != 0 {
                let mut revised = model.song.clone();
                revised.transpose(shift)?;
                model.checkpoint();
                model.song = revised;
                model.selected.clear();
                model.fit_pitch();
            }
        }
        Action::MetronomeChanged => {
            model.click = ui.metronome.value().then(|| {
                rhythm::Pattern::ALL[ui
                    .rhythm
                    .value()
                    .clamp(0, (rhythm::Pattern::ALL.len() - 1) as i32)
                    as usize]
            });
            if let Some(playback) = model
                .playback
                .as_ref()
                .filter(|p| !p.progress.done.load(Ordering::Relaxed))
            {
                // Only the isolated SoundFont stem gets immediate note-offs. On external MIDI,
                // percussion shares channel 10 with the song's own drums.
                let messages = if playback.is_software() {
                    rhythm::NOTES
                        .into_iter()
                        .map(|key| song::Packet {
                            track: model.song.tracks.len(),
                            micros: 0,
                            bytes: [0x89, key, 0],
                            len: 3,
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                live_edit(model, messages, false);
            } else if model.recording.is_some() && model.click.is_some() {
                let micros = model.record_offset.saturating_add(
                    model
                        .recording
                        .as_ref()
                        .map_or(0, |take| take.elapsed())
                        .saturating_sub(model.record_lead),
                );
                model.cue = model.song.tempo_clock()(micros);
                model.jump_cue = Some(micros);
                apply(Action::RecordBacking, ui, model, background)?;
            }
            ui.status.set_label(if model.click.is_some() {
                "Metronome on"
            } else {
                "Metronome off"
            });
        }
        Action::TrackEffect(track, effect, amount) => {
            if let Some(track) = model.song.tracks.get(track) {
                track.bus.set_effect(effect, amount);
                model.dirty = true;
            }
        }
        Action::VirtualKeyboard => {
            connect_piano(ui, model)?;
            ui.keyboard.show();
        }
        Action::BusValue(i, col, v) => {
            let bus = if i == usize::MAX {
                &model.effects.1
            } else {
                let Some(track) = model.song.tracks.get(i) else {
                    return Ok(true);
                };
                &track.bus
            };
            let [b, t, g, _] = bus.get();
            let mut bass = b as i8 - 12;
            let mut treble = t as i8 - 12;
            let mut gain = g;
            match col {
                8 => bass = v as i8,
                9 => treble = v as i8,
                _ => gain = v as u8,
            }
            bus.set(bass, treble, gain);
            model.dirty |= i != usize::MAX;
        }
        Action::MixPreset(master, bass, treble, gain) => {
            let bus = if master {
                &model.effects.1
            } else {
                &model.song.tracks[model.track].bus
            };
            bus.set(bass, treble, gain);
            model.dirty |= !master;
        }
        Action::Effects => {
            ui.effects.show();
        }
        Action::ToggleEditor => {
            model.mixer = ui.toggle_editor.value() == 3;
            model.tracks_only = model.mixer || ui.toggle_editor.value() == 1;
            model.track_view = ui.toggle_editor.value() != 2;
            ui.status.set_label(if model.mixer {
                "Drag volume or pan. Scroll to reach more tracks."
            } else if model.track_view {
                "Double-click a MIDI lane to edit notes or a WAV clip to set its start."
            } else {
                "Click to add or select a note • Drag to move • Right-click to delete"
            });
        }
        Action::Lane(index, edit_notes) => {
            if index < model.song.tracks.len() {
                model.track = index;
                model.selected.clear();
                model.fit_pitch();
                if model.song.tracks[index].is_audio() && !model.mixer {
                    model.track_view = true;
                } else if edit_notes {
                    model.track_view = false;
                    model.tracks_only = false;
                }
            }
        }
        Action::Quit => {
            if model.export_in_progress {
                return Err("Wait for the WAV export to finish before closing.".into());
            }
            if discard_ok(model) {
                model.playback = None;
                ui.win.hide();
                return Ok(false);
            }
        }
        Action::NewFromProgression => {
            // Orch's progression wizard: preset catalog, tonic, style, tempo, repeats.
            if discard_ok(model) {
                if let Some(song) = wizard::show() {
                    model.replace(song, None, true);
                    ui.status.set_label(
                        "Created editable drum, bass, pad, arpeggio, and rhythm tracks.",
                    );
                }
            }
        }
        Action::NewFromGenre => {
            // Studio's builder: genre meters, per-chord durations and custom voicings.
            if let Some(song) = song_builder::show().filter(|_| discard_ok(model)) {
                model.replace(song, None, true);
                model.track_view = true;
                model.tracks_only = true;
                model.mixer = false;
                model.track = 1;
                ui.status
                    .set_label("Generated five editable accompaniment tracks.");
            }
        }
        Action::New | Action::Demo | Action::Open => {
            if discard_ok(model) {
                match action {
                    Action::New => model.replace(Song::new(), None, false),
                    Action::Demo => model.replace(Song::demo(), None, true),
                    _ => {
                        if let Some(path) = choose(
                            dialog::NativeFileChooserType::BrowseFile,
                            "Open Project or MIDI",
                            "Projects and MIDI\t*.{nds,mid,midi,rmi,orc}",
                        ) {
                            ui.status.set_label(&model.open(path)?);
                        }
                    }
                }
            }
        }
        Action::Save | Action::SaveAs => {
            let path = if matches!(action, Action::Save)
                && model.path.as_deref().is_some_and(project::is_project)
            {
                model.path.clone()
            } else {
                browse_save("Save Project", "Nu Digi project\t*.nds", "nds")
            };
            if let Some(path) = path {
                project::save(&model.song, &path)?;
                model.path = Some(path);
                model.dirty = false;
                ui.status.set_label("Project saved.");
            }
        }
        Action::SaveWithMedia => {
            if let Some(path) =
                browse_save("Save Project with Media", "Nu Digi project\t*.nds", "nds")
            {
                if model
                    .path
                    .as_ref()
                    .and_then(|p| p.canonicalize().ok())
                    .zip(path.canonicalize().ok())
                    .is_some_and(|(a, b)| a == b)
                {
                    return Err("Choose a new filename for the portable copy.".into());
                }
                project::save_with_media(&model.song, &path)?;
                ui.status
                    .set_label("Portable project copy saved. Keep its media folder alongside it.");
            }
        }
        Action::ExportMidi => {
            if let Some(path) = browse_save("Export MIDI", "MIDI\t*.mid", "mid") {
                if !path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("mid"))
                {
                    return Err("Use the .mid extension for MIDI export.".into());
                }
                model.song.save(&path)?;
                ui.status.set_label("MIDI tracks exported.");
            }
        }
        Action::ExportOrc => {
            if let Some(path) = browse_save("Export ORC", "Digital Orchestrator\t*.orc", "orc") {
                if !path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("orc"))
                {
                    return Err("Use the .orc extension for Digital Orchestrator export.".into());
                }
                let summary = orc_export::export(&model.song, &path)?;
                ui.status.set_label(&format!(
                    "ORC exported: {} audio lane(s), {} clip(s), {:.1} s of pooled audio.",
                    summary.lanes,
                    summary.clips,
                    f64::from(summary.pool_frames) / f64::from(orc_export::POOL_RATE)
                ));
            }
        }
        Action::ImportMidi => {
            let mut chooser =
                dialog::NativeFileChooser::new(dialog::NativeFileChooserType::BrowseMultiFile);
            chooser.set_title("Import MIDI into Tracks");
            chooser.set_filter("MIDI files\t*.{mid,midi,rmi}");
            if !matches!(chooser.try_show()?, dialog::FileDialogAction::Success) {
                return Ok(true);
            }
            let mut tracks = Vec::new();
            for path in chooser.filenames() {
                let song = Song::open(&path)
                    .map_err(|error| format!("Could not import {}: {error}", path.display()))?;
                tracks.extend(song.into_import_tracks(model.song.ppq)?);
            }
            if tracks.is_empty() {
                return Err("The selected files contain no MIDI tracks.".into());
            }
            if model.song.tracks.len() + tracks.len() > u16::MAX as usize {
                return Err("This import exceeds the MIDI track limit.".into());
            }
            let count = tracks.len();
            let unresolved = Song::assign_free_channels(&model.song.tracks, &mut tracks);
            model.checkpoint();
            model.track = model.song.tracks.len();
            model.song.tracks.extend(tracks);
            model.selected.clear();
            model.track_view = true;
            model.mixer = false;
            model.track_scroll = model.track;
            model.fit_pitch();
            ui.status.set_label(&if unresolved == 0 {
                format!("Imported {count} MIDI tracks at project start.")
            } else {
                format!(
                    "Imported {count} MIDI tracks; {unresolved} share a channel with a different instrument (all 15 melodic channels are in use)."
                )
            });
        }
        Action::ImportWave | Action::ImportOrcPool => {
            let pool = matches!(action, Action::ImportOrcPool);
            let mut chooser =
                dialog::NativeFileChooser::new(dialog::NativeFileChooserType::BrowseMultiFile);
            chooser.set_title(if pool {
                "Add Audio from ORC"
            } else {
                "Import WAV"
            });
            chooser.set_filter(if pool {
                "Digital Orchestrator\t*.orc"
            } else {
                "Wave audio\t*.wav"
            });
            if !matches!(chooser.try_show()?, dialog::FileDialogAction::Success) {
                return Ok(true);
            }
            let paths = chooser.filenames();
            if paths.is_empty() {
                return Ok(true);
            }
            let mut sources: std::collections::HashMap<_, _> = model
                .song
                .tracks
                .iter()
                .flat_map(|track| &track.clips)
                .map(|clip| (clip.wave.path.clone(), clip.wave.clone()))
                .collect();
            let mut tracks = Vec::new();
            let mut pool_note: Option<String> = None;
            for path in paths {
                let path = path.canonicalize()?;
                let name = path
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                if pool {
                    // One track per Voyetra audio lane, keeping the lane's timing from the playhead.
                    let (wave, voyl) = wave::Wave::try_orc_pool_with_cache(&path)
                        .map_err(|err| format!("{}: {err}", path.display()))?
                        .ok_or_else(|| format!("{}: no embedded WAVE form.", path.display()))?;
                    let clock = model.song.tempo_clock();
                    let duration = model.song.timeline().duration;
                    let origin = tick_time(&clock, model.playhead, duration);
                    let lanes = match orc::layout(&voyl, wave.samples.len() as u32) {
                        Ok(layout) => layout.lanes,
                        Err(error) => {
                            // FIX: say why the pool arrived unplaced instead of failing silently.
                            pool_note = Some(format!(
                                "{}: placement table unreadable ({error}); whole pool imported.",
                                path.display()
                            ));
                            vec![vec![orc::Region {
                                at: 0,
                                frames: 0..wave.samples.len() as u32,
                            }]]
                        }
                    };
                    let lanes: Vec<_> = lanes.into_iter().filter(|l| !l.is_empty()).collect();
                    let count = lanes.len();
                    for (number, regions) in lanes.into_iter().enumerate() {
                        let mut track = song::Track::default();
                        track.rename(&if count == 1 {
                            name.clone()
                        } else {
                            format!("{name} lane {}", number + 1)
                        });
                        for region in regions {
                            let micros =
                                origin.saturating_add(orc::frame_micros(region.at, wave.rate));
                            track
                                .clips
                                .push(orc::clip(&wave, region.frames, clock(micros)));
                        }
                        tracks.push(track);
                    }
                    continue;
                }
                let wave = match sources.entry(path.clone()) {
                    std::collections::hash_map::Entry::Occupied(entry) => entry.get().clone(),
                    std::collections::hash_map::Entry::Vacant(entry) => entry
                        .insert(
                            project::load_media(&path)
                                .map_err(|err| format!("{}: {err}", path.display()))?,
                        )
                        .clone(),
                };
                let mut track = song::Track::default();
                track.rename(&name);
                track.clips.push(wave::Clip::new(model.playhead, wave));
                tracks.push(track);
            }
            model.checkpoint();
            model.track = model.song.tracks.len();
            model.track_scroll = model.track;
            model.mixer_scroll = model.track;
            model.song.tracks.extend(tracks);
            model.selected.clear();
            model.track_view = true;
            model.mixer = false;
            match pool_note {
                Some(note) => ui.status.set_label(&note),
                None => ui.status.set_label(if pool {
                    "ORC audio imported at the playhead, one track per Digital Orchestrator audio lane."
                } else {
                    "WAV tracks imported at the playhead."
                }),
            }
        }
        Action::RepeatWave => {
            let mut clip = model.song.tracks[model.track]
                .clips
                .first()
                .cloned()
                .ok_or("Select an audio track first.")?;
            if model.song.tracks[model.track]
                .clips
                .iter()
                .any(|clip| clip.start == model.playhead)
            {
                return Err(
                    "Choose a playhead position without an audio clip start on this track.".into(),
                );
            }
            clip.start = model.playhead;
            model.checkpoint();
            model.song.tracks[model.track].clips.push(clip);
        }
        Action::WaveSnap(snap) => {
            model.wave_snap = snap;
            ui.status.set_label(match snap {
                track_view::Snap::Off => "WAV snap off",
                track_view::Snap::Beat => "WAV snap to beat",
                track_view::Snap::Bar => "WAV snap to bar",
            });
        }
        Action::MoveWave(track, clip, destination) => {
            let Some(previous) = model
                .song
                .tracks
                .get(track)
                .and_then(|t| t.clips.get(clip))
                .map(|clip| clip.start)
            else {
                return Ok(true);
            };
            let start = if let Some(tick) = destination {
                tick
            } else {
                let Some(input) =
                    dialog::input_default("Audio clip start (MIDI ticks)", &previous.to_string())
                else {
                    return Ok(true);
                };
                input
                    .trim()
                    .parse::<Tick>()
                    .map_err(|_| "Enter a nonnegative start tick.")?
            };
            if start > i64::MAX as u64 {
                return Err("The start tick is outside the supported range.".into());
            }
            if start != previous {
                model.checkpoint();
                model.song.tracks[track].clips[clip].start = start;
                model.track = track;
                model.selected.clear();
            }
        }
        Action::EditWave | Action::SplitWave | Action::WaveEnvelope => {
            let clock = model.song.tempo_clock();
            let now = tick_time(&clock, model.playhead, u64::MAX);
            let clips = &model.song.tracks[model.track].clips;
            let (index, clip) = clips
                .iter()
                .enumerate()
                .rfind(|(_, clip)| {
                    let start = tick_time(&clock, clip.start, u64::MAX);
                    now >= start && now - start < clip.length()
                })
                .ok_or("Place the playhead inside an audio clip on the selected track.")?;
            let mut clip = clip.clone();
            if matches!(action, Action::WaveEnvelope) {
                let current = clip
                    .edit
                    .envelope
                    .iter()
                    .map(|(frame, gain)| format!("{frame}:{gain}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                let Some(input) = dialog::input_default(
                    "Gain points as source-frame:percent, separated by spaces. Leave blank to clear.",
                    &current,
                ) else { return Ok(true) };
                let points = input
                    .split_whitespace()
                    .map(|part| {
                        let (frame, gain) = part
                            .split_once(':')
                            .ok_or("Use source-frame:percent pairs.")?;
                        Ok((frame.parse::<u32>()?, gain.parse::<u32>()?))
                    })
                    .collect::<song::Result<Vec<_>>>()?;
                clip.edit.envelope = points.into();
                if !clip.edit.valid(&clip.wave) {
                    return Err(
                        "Use up to 1024 increasing source frames and gains from 0–400%.".into(),
                    );
                }
                model.checkpoint();
                model.song.tracks[model.track].clips[index] = clip;
            } else if matches!(action, Action::EditWave) {
                let edit = &clip.edit;
                let Some(input) = dialog::input_default(
                    "Source start/end frames, fade-in/out frames, and gain percent (0–400)",
                    &format!(
                        "{} {} {} {} {}",
                        edit.first, edit.last, edit.fade_in, edit.fade_out, edit.gain
                    ),
                ) else {
                    return Ok(true);
                };
                let values = input
                    .split_whitespace()
                    .map(str::parse::<u32>)
                    .collect::<Result<Vec<_>, _>>()?;
                let [first, last, fade_in, fade_out, gain] = values.as_slice() else {
                    return Err("Enter five whole numbers.".into());
                };
                clip.edit = wave::ClipEdit {
                    first: *first,
                    last: *last,
                    fade_in: *fade_in,
                    fade_out: *fade_out,
                    gain: *gain,
                    envelope: clip.edit.envelope.clone(),
                };
                if !clip.edit.valid(&clip.wave) {
                    return Err(
                        "Trim and fades must fit within the source and gain must be 0–400%.".into(),
                    );
                }
                model.checkpoint();
                model.song.tracks[model.track].clips[index] = clip;
            } else {
                let micros = now - tick_time(&clock, clip.start, u64::MAX);
                let relative = (u128::from(micros) * u128::from(clip.wave.rate) / 1_000_000) as u32;
                let boundary = clip.edit.first.saturating_add(relative);
                if boundary <= clip.edit.first || boundary >= clip.edit.last {
                    return Err("Move the playhead farther inside the clip.".into());
                }
                let mut right = clip.clone();
                right.start = model.playhead;
                right.edit.first = boundary;
                right.edit.fade_in = 0;
                right.edit.fade_out = right.edit.fade_out.min(right.edit.last - boundary);
                clip.edit.last = boundary;
                clip.edit.fade_in = clip.edit.fade_in.min(boundary - clip.edit.first);
                clip.edit.fade_out = 0;
                model.checkpoint();
                let clips = &mut model.song.tracks[model.track].clips;
                clips[index] = clip;
                clips.insert(index + 1, right);
            }
        }
        Action::DeleteWave(track, clip) => {
            // A queued click may refer to a clip removed by an earlier edit.
            if model
                .song
                .tracks
                .get(track)
                .and_then(|track| track.clips.get(clip))
                .is_none()
            {
                return Ok(true);
            }
            model.checkpoint();
            if model.song.tracks[track].clips.len() == 1 {
                model.song.remove_track(track);
                model.track = model.track.min(model.song.tracks.len() - 1);
            } else {
                model.song.tracks[track].clips.remove(clip);
            }
        }
        Action::ExportStems => {
            if model.export_in_progress {
                return Err("A WAV export is already running.".into());
            }
            let Some(folder) = choose(
                dialog::NativeFileChooserType::BrowseDir,
                "Choose Stem Export Folder",
                "",
            ) else {
                return Ok(true);
            };
            let font = model.font.clone();
            let mut timeline = model.song.timeline();
            timeline.buses = timeline
                .buses
                .iter()
                .map(|bus| Arc::new(bus.snapshot()))
                .collect();
            let names = model
                .song
                .tracks
                .iter()
                .map(song::Track::name)
                .chain(
                    accompaniment::ROLES
                        .iter()
                        .map(|(name, _)| format!("Accompaniment {name}")),
                )
                .collect::<Vec<_>>();
            let background = background.clone();
            std::thread::Builder::new()
                .name("stem-export".into())
                .spawn(move || {
                    let status = match audio::export_stems(&folder, font.as_ref(), timeline, &names)
                    {
                        Ok((path, count)) => {
                            format!("Exported {count} stems to {}", path.display())
                        }
                        Err(error) => format!("Could not export stems: {error}"),
                    };
                    let _ = background.send(Background::Export(status));
                    app::awake();
                })?;
            model.export_in_progress = true;
            ui.status.set_label("Rendering WAV stems…");
        }
        Action::BounceVstTrack => {
            if model.export_in_progress {
                return Err("A WAV export is already running.".into());
            }
            let source = model.track;
            let (midi, duration) = model.song.vst_track_midi(source)?;
            let Some(plugin) =
                dialog::input_default("Installed VST instrument file or bundle path", "")
            else {
                return Ok(true);
            };
            let plugin = PathBuf::from(plugin.trim().trim_matches('"'));
            vst::validate_plugin(&plugin)?;
            let Some(path) = browse_save("Save VST Track Bounce", "Wave audio\t*.wav", "wav")
            else {
                return Ok(true);
            };
            if path.canonicalize().ok().is_some_and(|target| {
                model
                    .song
                    .tracks
                    .iter()
                    .flat_map(|track| &track.clips)
                    .any(|clip| clip.wave.path == target)
            }) {
                return Err(
                    "Choose a different filename to preserve the project's source audio.".into(),
                );
            }
            let background = background.clone();
            std::thread::Builder::new()
                .name("vst-track-bounce".into())
                .spawn(move || {
                    let render = || -> song::Result<Arc<wave::Wave>> {
                        let temp = tempfile::tempdir()?;
                        let input = temp.path().join("track.mid");
                        std::fs::write(&input, midi)?;
                        vst::render(&plugin, vst::Input::Instrument(&input, duration), &path)?;
                        wave::Wave::open(&path)
                    };
                    let _ = background.send(Background::VstBounce {
                        source,
                        result: render().map_err(|error| error.to_string()),
                    });
                    app::awake();
                })?;
            model.playback = None;
            model.export_in_progress = true;
            model.vst_bounce_in_progress = true;
            ui.status
                .set_label("Rendering selected MIDI track through VST…");
        }
        Action::Export | Action::ExportVstEffect | Action::ExportVstInstrument => {
            if model.export_in_progress {
                return Err("A WAV export is already running.".into());
            }
            let plugin = if matches!(action, Action::Export) {
                None
            } else {
                let Some(path) = dialog::input_default("Installed VST file or bundle path", "")
                else {
                    return Ok(true);
                };
                let path = PathBuf::from(path.trim().trim_matches('"'));
                vst::validate_plugin(&path)?;
                Some(path)
            };
            let instrument = matches!(action, Action::ExportVstInstrument);
            let font = model.font.clone();
            if let Some(path) = browse_save("Export WAV", "Wave audio\t*.wav", "wav") {
                if !path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
                {
                    return Err("Use the .wav extension for audio export.".into());
                }
                if path.canonicalize().ok().is_some_and(|path| {
                    model
                        .song
                        .tracks
                        .iter()
                        .flat_map(|track| &track.clips)
                        .any(|clip| clip.wave.path == path)
                }) {
                    return Err("Choose a different filename to preserve the source audio.".into());
                }
                let midi = if instrument {
                    let mut song = model.song.clone();
                    if let Some(group) = song.accompaniment.take().filter(|group| group.enabled) {
                        song.tracks.extend(group.tracks(&song));
                    }
                    let solo = song.tracks.iter().any(|track| track.solo);
                    let keep = |track: &song::Track| {
                        !track.mute && (!solo || track.solo) && !track.is_audio()
                    };
                    if !song
                        .tracks
                        .iter()
                        .filter(|track| keep(track))
                        .any(|track| !track.notes().is_empty())
                    {
                        return Err(
                            "Add MIDI notes to an audible track before exporting a VST instrument."
                                .into(),
                        );
                    }
                    // Keep conductor metadata while silencing muted MIDI and audio tracks.
                    for track in song.tracks.iter_mut().filter(|track| !keep(track)) {
                        track.clear_midi();
                        track.clips.clear();
                        track.clear_end();
                    }
                    Some((song.encode()?, song.timeline().duration))
                } else {
                    None
                };
                let levels = Arc::new(model.effects.snapshot());
                let mut timeline = model.song.timeline();
                timeline.buses = timeline
                    .buses
                    .iter()
                    .map(|b| Arc::new(b.snapshot()))
                    .collect();
                let background = background.clone();
                std::thread::Builder::new()
                    .name("wav-export".into())
                    .spawn(move || {
                        let render = || -> song::Result<()> {
                            let Some(plugin) = plugin.as_deref() else {
                                return audio::export_wav(&path, font.as_ref(), timeline, levels);
                            };
                            let temp = tempfile::tempdir()?;
                            if let Some((midi, duration)) = midi {
                                let source = temp.path().join("source.mid");
                                std::fs::write(&source, midi)?;
                                vst::render(
                                    plugin,
                                    vst::Input::Instrument(&source, duration),
                                    &path,
                                )
                            } else {
                                let source = temp.path().join("source.wav");
                                audio::export_wav(&source, font.as_ref(), timeline, levels)?;
                                vst::render(plugin, vst::Input::Effect(&source), &path)
                            }
                        };
                        let status = match render() {
                            Ok(()) => format!("Exported {}", path.display()),
                            Err(error) => format!("Could not export WAV: {error}"),
                        };
                        let _ = background.send(Background::Export(status));
                        app::awake();
                    })?;
                model.export_in_progress = true;
                ui.status.set_label("Rendering WAV…");
            }
        }
        Action::Undo => model.history(false),
        Action::Redo => model.history(true),
        Action::AddTrack => {
            model.checkpoint();
            model.song.add_track();
            model.track = model.song.tracks.len() - 1;
            model.track_scroll = model.track;
            model.mixer_scroll = model.track;
            model.selected.clear();
        }
        Action::RemoveTrack => {
            model.checkpoint();
            model.song.remove_track(model.track);
            model.track = model.track.min(model.song.tracks.len() - 1);
            model.selected.clear();
        }
        // A queued click may refer to a removed track or a stale column. Validate
        // both before updating focus or indexing the track table.
        Action::FocusCell(index, col)
        | Action::MixerValue(index, col, _)
        | Action::Cell(index, col)
        | Action::Step(index, col, _)
            if !valid_track_cell(index, col, model.song.tracks.len()) =>
        {
            return Ok(true);
        }
        Action::Step(_, col, _) if !(2..=6).contains(&col) => return Ok(true),
        Action::FocusCell(index, col) => {
            model.column = col;
            return apply(Action::Lane(index, false), ui, model, background);
        }
        Action::Cell(index, 3) => {
            apply(Action::Lane(index, false), ui, model, background)?;
            return apply(Action::BrowsePresets, ui, model, background);
        }
        Action::MixerValue(index, col, _)
        | Action::Cell(index, col)
        | Action::Step(index, col, _) => {
            let track = &model.song.tracks[index];
            if track.is_audio() && (2..=4).contains(&col) {
                return Ok(true);
            }
            model.column = col;
            let values = track_view::values(index, track);
            let input = if let Action::MixerValue(_, _, v) = action {
                if values[col] == v.to_string() {
                    return Ok(true);
                }
                v.to_string()
            } else if let Action::Step(_, _, d) = action {
                (values[col].parse::<i16>()? + d)
                    .clamp(
                        if col == 2 { 1 } else { 0 },
                        if col == 2 { 16 } else { 127 },
                    )
                    .to_string()
            } else if col < 7 {
                let Some(text) = dialog::input_default(track_view::HEADERS[col], &values[col])
                else {
                    return Ok(true);
                };
                text
            } else {
                String::new()
            };
            let value = if (2..=6).contains(&col) {
                let n = input
                    .trim()
                    .parse::<u8>()
                    .map_err(|_| "Enter a MIDI value.")?;
                if n > 127 || (col == 2 && !(1..=16).contains(&n)) {
                    return Err("Use channel 1–16 or a MIDI value from 0–127.".into());
                }
                n
            } else {
                0
            };
            model.save_undo();
            model.track = index;
            model.selected.clear();
            let track = &mut model.song.tracks[index];
            match col {
                1 => track.rename(input.trim()),
                2 => track.set_channel(value - 1),
                3 => track.set_setting(None, value),
                4 => track.set_setting(Some(0), value),
                5 if track.is_audio() => {
                    let [bass, treble, ..] = track.bus.get();
                    let bus = track.bus.snapshot();
                    bus.set(bass as i8 - 12, treble as i8 - 12, value);
                    track.bus = Arc::new(bus);
                }
                5 => track.set_setting(Some(7), value),
                6 if track.is_audio() => {
                    let bus = track.bus.snapshot();
                    bus.set_pan(value);
                    track.bus = Arc::new(bus);
                }
                6 => track.set_setting(Some(10), value),
                7 => track.mute = !track.mute,
                8 => track.solo = !track.solo,
                _ => {}
            }
            let channel = track.channel;
            let messages = match col {
                _ if track.is_audio() => Vec::new(),
                3 => vec![mixer_message(index, channel, None, value)],
                4 => vec![
                    mixer_message(index, channel, Some(0), value),
                    mixer_message(index, channel, None, track.setting(None)),
                ],
                5 => vec![mixer_message(index, channel, Some(7), value)],
                6 => vec![mixer_message(index, channel, Some(10), value)],
                _ => Vec::new(),
            };
            if col != 1 {
                if col == 2
                    && model
                        .song
                        .accompaniment
                        .as_ref()
                        .is_some_and(|group| group.enabled)
                {
                    // The selected MIDI channel can change the generated stem layout.
                    halt_playback(model);
                } else {
                    live_edit(model, messages, matches!(col, 2 | 7 | 8));
                }
            }
            model.fit_pitch();
        }
        Action::BrowsePresets => {
            if model.song.tracks[model.track].is_audio() {
                return Err("Select a MIDI track to change its instrument.".into());
            }
            if model.font.is_none() {
                apply(Action::LoadFont, ui, model, background)?;
            }
            if model.font.is_some() {
                ui.preset_window.set_label(&format!(
                    "SoundFont presets · {}",
                    model.song.tracks[model.track].name()
                ));
                let line = ui.preset_line(&model.song.tracks[model.track]);
                ui.preset.select(line);
                if line > 0 {
                    ui.preset.middle_line(line);
                }
                ui.preset_window.show();
            }
        }
        Action::Rewind => {
            model.playback = None;
            model.cue = 0;
            model.jump_cue = None;
            model.playhead = 0;
            model.view_beat = 0;
            ui.last_stop = None;
            ui.clock.set_label("00:00.0");
            ui.status.set_label("Returned to beginning");
        }
        Action::TogglePlayback => {
            if let Some(playback) = model
                .playback
                .as_ref()
                .filter(|p| p.is_software() && !p.progress.done.load(Ordering::Relaxed))
            {
                let was_paused = playback.progress.paused.fetch_xor(true, Ordering::AcqRel);
                ui.status
                    .set_label(if was_paused { "Playing" } else { "Paused" });
            } else if model
                .playback
                .as_ref()
                .is_some_and(|p| !p.progress.done.load(Ordering::Relaxed))
            {
                halt_playback(model);
                ui.status.set_label("Paused");
            } else {
                return apply(Action::Play, ui, model, background);
            }
        }
        Action::Preset => {
            if model.song.tracks[model.track].is_audio() {
                return Err("Select a MIDI track to change its instrument.".into());
            }
            if let Some(&(bank, program)) = ui
                .presets
                .get(ui.preset.value().saturating_sub(1) as usize)
                .filter(|_| ui.preset.value() > 0)
            {
                let channel = model.song.tracks[model.track].channel;
                if (bank >= 128) != (channel == 9) {
                    dialog::alert_default(
                        "Use channel 10 for drum presets. Use another channel for melodic presets.",
                    );
                    return Ok(true);
                }
                model.save_undo();
                let track = &mut model.song.tracks[model.track];
                track.set_setting(Some(0), (bank % 128) as u8);
                track.set_setting(None, program as u8);
                model.selected.clear();
                live_edit(
                    model,
                    vec![
                        mixer_message(model.track, channel, Some(0), (bank % 128) as u8),
                        mixer_message(model.track, channel, None, program as u8),
                    ],
                    false,
                );
                ui.preset_window.hide();
            }
        }
        Action::TempoStep(d) => {
            ui.bpm.set_value(
                // FIX: `to_string` exposed float noise from the µs-per-beat tempo.
                &bpm_text((model.song.bpm() + f64::from(d)).clamp(4., 999.)),
            );
            return apply(Action::Tempo, ui, model, background);
        }
        Action::Tempo => {
            let bpm: f64 = ui
                .bpm
                .value()
                .trim()
                .parse()
                .map_err(|_| "Tempo must be between 4 and 999 BPM.")?;
            if !(4.0..=999.0).contains(&bpm) {
                return Err("Tempo must be between 4 and 999 BPM.".into());
            }
            model.save_undo();
            model.song.set_tempo(bpm);
            live_edit(model, Vec::new(), true);
            model.selected.clear();
        }
        Action::ScrollTime(beat) => {
            model.follow_playhead = false;
            model.view_beat = beat;
        }
        Action::ScrollTracks(first) => model.track_scroll = first,
        Action::ScrollPitch(key) => model.high_key = key.clamp(ROWS as u8 - 1, 127),
        Action::ScrollMixer(first) => model.mixer_scroll = first,
        Action::ResizeScrollbars => {}
        Action::View => {
            model.view_beat = number_value(&ui.beat, 1, 25_000_000)
                .ok_or("First beat must be between 1 and 25,000,000.")?
                - 1;
            model.high_key = number_value(&ui.pitch, 23, 127)
                .ok_or("Top key must be between 23 and 127.")? as u8;
        }
        Action::LoadFont => {
            if let Some(path) = choose(
                dialog::NativeFileChooserType::BrowseFile,
                "Load SoundFont",
                "SoundFont 2\t*.sf2",
            ) {
                ui.set_font(model, &path)?;
                ui.status.set_label("SoundFont loaded.");
                // Loading a font selects software output; the piano follows it.
                model.midi_out = None;
                if ui.keyboard.connected() || model.midi_monitor.is_some() {
                    ui.keyboard.disconnect();
                    if let Err(error) = connect_piano(ui, model) {
                        ui.keyboard.disconnect();
                        ui.status
                            .set_label(&format!("Virtual piano unavailable: {error}"));
                    }
                }
            }
        }
        Action::InputLatency => {
            let Some(value) = dialog::input_default(
                "Audio input latency compensation (milliseconds, 0–1000)",
                &model.input_latency_ms.to_string(),
            ) else {
                return Ok(true);
            };
            let ms = value
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|ms| *ms <= 1000)
                .ok_or("Enter a whole number of milliseconds from 0 to 1000.")?;
            model.input_latency_ms = ms;
            // IMPROVEMENT: remembered per input device across sessions.
            let saved = match ui.audio_choice(model) {
                Some((name, ordinal, _)) => model
                    .settings
                    .set(&audio_input::latency_key(&name, ordinal), &ms.to_string())
                    .map_or_else(
                        |error| format!(" (not saved: {error})"),
                        |()| " for this input".into(),
                    ),
                None => String::new(),
            };
            ui.status.set_label(&format!(
                "Audio takes will be shifted {ms} ms earlier{saved}."
            ));
        }
        Action::PunchIn | Action::PunchOut => {
            let at = model.playhead;
            let bar = 4 * u64::from(model.song.ppq);
            let setting_in = matches!(action, Action::PunchIn);
            // A first edge alone spans one bar, ready to be adjusted.
            let (punch_in, punch_out) = match (setting_in, model.punch) {
                (true, Some((_, out))) => (at, out),
                (false, Some((punch_in, _))) => (punch_in, at),
                (true, None) => (at, at.saturating_add(bar)),
                (false, None) => (at.saturating_sub(bar), at),
            };
            if punch_out <= punch_in {
                return Err("Punch out must come after punch in.".into());
            }
            model.punch = Some((punch_in, punch_out));
            ui.status.set_label(
                "Punch range set · Track → Record into selected track replaces only this range",
            );
        }
        Action::PunchClear => {
            model.punch = None;
            ui.status.set_label("Punch range cleared.");
        }
        Action::AudioInputChanged => {
            ui.restart_meter(model)?;
            if ui.audio_choice(model).is_some() {
                ui.status.set_label(&format!(
                    "Audio input ready · latency compensation {} ms",
                    model.input_latency_ms
                ));
            }
        }
        Action::MeasureLatency => {
            let (name, ordinal, routing) = ui
                .audio_choice(model)
                .ok_or("Choose an audio input to measure.")?;
            model.playback = None;
            model.input_meter = None;
            let device = audio_input::find_input(&name, ordinal)?;
            let output = ui
                .audio_device
                .value()
                .checked_sub(1)
                .and_then(|index| model.sound_devices.get(index as usize))
                .map(|output| &output.device);
            ui.status
                .set_label("Measuring latency · listening for the test click…");
            app::flush();
            let measured = audio_input::measure_latency(&device.device, routing, output);
            ui.restart_meter(model)?;
            let ms = u32::try_from(measured?.div_ceil(1000))
                .unwrap_or(1000)
                .min(1000);
            model.input_latency_ms = ms;
            model
                .settings
                .set(&audio_input::latency_key(&name, ordinal), &ms.to_string())?;
            ui.status.set_label(&format!(
                "Measured {ms} ms round-trip latency; new audio takes are shifted to match."
            ));
        }
        Action::CleanRecordings => {
            let folder = audio_input::take_folder(model.path.as_deref());
            let unused = unused_recordings(model, &folder);
            if unused.is_empty() {
                ui.status.set_label("No unused recordings to clean up.");
                return Ok(true);
            }
            let bytes: u64 = unused.iter().map(|(_, size)| size).sum();
            let question = format!(
                "Delete {} unused audio take(s), {:.1} MB, from\n{}?\nTakes used by the project or its undo history are kept.",
                unused.len(),
                bytes as f64 / 1_048_576.0,
                folder.display()
            );
            if dialog::choice2_default(&question, "Cancel", "Delete", "") != Some(1) {
                return Ok(true);
            }
            let failed = unused
                .iter()
                .filter(|(path, _)| std::fs::remove_file(path).is_err())
                .count();
            ui.status.set_label(&if failed == 0 {
                format!("Deleted {} unused recording(s).", unused.len())
            } else {
                format!(
                    "Deleted {} recording(s); {failed} could not be removed.",
                    unused.len() - failed
                )
            });
        }
        Action::Refresh => {
            model.playback = None;
            // Reopen ports after a rescan: a replugged device needs a fresh connection.
            ui.keyboard.disconnect();
            model.midi_out = None;
            model.midi_monitor = None;
            ui.refresh_outputs(model);
            connect_midi_input(ui, model)?;
        }
        Action::Jump(direction) => {
            let duration = model.song.timeline().duration;
            let clock = model.song.tempo_clock();
            let playback = model.playback.take();
            let running = playback.as_ref().is_some_and(|p| {
                !p.progress.paused.load(Ordering::Acquire)
                    && !p.progress.done.load(Ordering::Relaxed)
            });
            let position = playback
                .as_ref()
                .map_or_else(
                    || {
                        model
                            .jump_cue
                            .filter(|&time| clock(time) == model.playhead)
                            .unwrap_or_else(|| tick_time(&clock, model.playhead, duration))
                    },
                    |p| {
                        model
                            .offset
                            .saturating_add(p.progress.position.load(Ordering::Relaxed))
                    },
                )
                .min(duration);
            // Close the old stream or MIDI connection before opening a replacement.
            drop(playback);
            let target = position
                .saturating_add_signed(i64::from(direction) * 5_000_000)
                .min(duration);
            model.cue = clock(target);
            model.jump_cue = Some(target);
            model.playhead = model.cue;
            let beat = model.cue / u64::from(model.song.ppq);
            if beat < model.view_beat || beat >= model.view_beat.saturating_add(BEATS) {
                model.view_beat = beat / BEATS * BEATS;
            }
            let tenths = target / 100_000;
            ui.clock.set_label(&format!(
                "{:02}:{:02}.{}",
                tenths / 600,
                tenths / 10 % 60,
                tenths % 10
            ));
            ui.last_stop = None;
            if running && target < duration {
                return apply(Action::Play, ui, model, background);
            }
            if running {
                ui.status.set_label("Playback finished.");
            }
        }
        Action::Seek(tick) => {
            model.follow_playhead = true;
            let playing = model.playback.take().is_some();
            model.cue = tick;
            model.jump_cue = None;
            model.playhead = tick;
            if playing {
                return apply(Action::Play, ui, model, background);
            }
        }
        Action::Play | Action::RecordBacking => {
            model.follow_playhead = true;
            ui.last_stop = None;
            if let Some(playback) = &model.playback {
                if playback.progress.paused.swap(false, Ordering::AcqRel) {
                    ui.status.set_label("Playing");
                    return Ok(true);
                }
            }
            let mut timeline = model.song.timeline();
            if model.recording.is_some() && (ui.metronome.value() || model.record_lead > 0) {
                timeline.duration = timeline
                    .duration
                    .max(model.record_offset.saturating_add(3_600_000_000));
            }
            model.click = ui.metronome.value().then(|| {
                rhythm::Pattern::ALL[ui
                    .rhythm
                    .value()
                    .clamp(0, (rhythm::Pattern::ALL.len() - 1) as i32)
                    as usize]
            });
            if model.click.is_some() && timeline.duration == 0 {
                let clock = model.song.tempo_clock();
                timeline.duration = tick_time(&clock, u64::from(model.song.ppq) * 16, u64::MAX);
            }
            rhythm::append(&mut timeline, &model.song, model.click);
            if (timeline.packets.is_empty() && timeline.clips.is_empty() && model.record_lead == 0)
                || timeline.duration == 0
            {
                return Err("Add an audible audio clip or MIDI notes before playing.".into());
            }
            model.playback = None;
            model.tick_at_time = Box::new(model.song.tempo_clock());
            model.duration_micros = timeline.duration;
            let low = model
                .jump_cue
                .filter(|&time| (model.tick_at_time)(time) == model.cue)
                .unwrap_or_else(|| tick_time(&model.tick_at_time, model.cue, timeline.duration));
            if low >= timeline.duration {
                return Err("Choose a beat before the end of the song.".into());
            }
            model.offset = low;
            timeline.seek(low);
            if model.recording.is_some() && model.record_lead > 0 && low == model.record_offset {
                rhythm::prepend_count_in(
                    &mut timeline,
                    model.count_beats,
                    model.record_lead / u64::from(model.count_beats),
                    model.count_sound,
                );
            }
            let looping = ui.looping.value() && model.recording.is_none();
            let midi = if ui.output.value() > 0 {
                Some(midi_connection(model, ui.output.value() as usize - 1)?)
            } else {
                None
            };
            let device = ui
                .audio_device
                .value()
                .checked_sub(1)
                .and_then(|index| model.sound_devices.get(index as usize));
            model.playback = Some(if let Some(connection) = midi {
                audio::Playback::hardware(
                    connection,
                    timeline,
                    looping,
                    device,
                    model.effects.clone(),
                )?
            } else {
                let font = model.font.as_ref();
                audio::Playback::software(
                    font,
                    timeline,
                    looping,
                    device,
                    model.effects.clone(),
                    false,
                )?
            });
            model.playhead = model.cue;
            ui.status.set_label("Playing");
        }
        Action::Record | Action::RecordSelected => {
            let into_track = matches!(action, Action::RecordSelected);
            let audio_choice = ui.audio_choice(model);
            let selected_audio = model.song.tracks[model.track].is_audio();
            if into_track && selected_audio && audio_choice.is_none() {
                return Err(
                    "Choose an audio input to record into an audio track, or select a MIDI track."
                        .into(),
                );
            }
            // MIDI overdubs land on a selected MIDI track; audio on a selected audio track.
            let target = (into_track && !selected_audio).then_some(model.track);
            let audio_target = (into_track && selected_audio).then_some(model.track);
            let clock = model.song.tempo_clock();
            let duration = model.song.timeline().duration;
            let offset = if into_track {
                tick_time(&clock, model.playhead, duration)
            } else {
                0
            };
            let record_tick = clock(offset);
            let lead = model.song.beat_micros_at(record_tick) * u64::from(model.count_beats);
            let has_port = model.midi_monitor.is_some();
            poll_midi_input(ui, model);
            if !has_port && audio_choice.is_none() {
                apply(Action::VirtualKeyboard, ui, model, background)?;
            }
            let (recording, capture) = recording::Recording::virtual_piano();
            let recorder = match &audio_choice {
                Some((name, ordinal, routing)) => {
                    // The take reopens the device, so release the level meter first.
                    model.input_meter = None;
                    let folder = audio_input::take_folder(model.path.as_deref());
                    let started = audio_input::find_input(name, *ordinal).and_then(|device| {
                        audio_input::AudioRecorder::start(
                            &device.device,
                            *routing,
                            &folder,
                            recording.origin(),
                        )
                    });
                    match started {
                        Ok(recorder) => Some(recorder),
                        Err(error) => {
                            let _ = ui.restart_meter(model);
                            return Err(error);
                        }
                    }
                }
                None => None,
            };
            let audio_only = !has_port && recorder.is_some();
            if !audio_only {
                ui.keyboard.capture(Some(capture));
            }
            model.audio_recorder = recorder;
            model.record_audio_target = audio_target;
            model.playback = None;
            model.captured.clear();
            model.record_target = target;
            model.record_offset = offset;
            model.record_lead = lead;
            // Punch applies only to overdubs into a track and only if the range is ahead of
            // or around the start point; a new-take recording ignores it.
            model.record_punch = model
                .punch
                .filter(|_| into_track)
                .map(|(start, end)| {
                    tick_time(&clock, start, u64::MAX)..tick_time(&clock, end, u64::MAX)
                })
                .filter(|range| range.start < range.end && range.end > offset);
            model.cue = clock(offset);
            model.jump_cue = Some(offset);
            model.playhead = model.cue;
            model.tick_at_time = Box::new(clock);
            model.recording = Some(recording);
            // A microphone take can use the arrangement as backing even on a new track.
            let play_arrangement =
                (into_track || model.audio_recorder.is_some()) && offset < duration;
            if lead > 0 || ui.metronome.value() || play_arrangement {
                // A failed backing output must not discard the recording.
                if let Err(error) = apply(Action::RecordBacking, ui, model, background) {
                    model.record_lead = 0;
                    ui.status
                        .set_label(&format!("Recording without backing audio · {error}"));
                    return Ok(true);
                }
            }
            ui.status.set_label(match (audio_only, into_track) {
                (true, true) => "Recording audio into selected track · Stop to keep the take",
                (true, false) => "Recording audio take · Stop to keep it",
                (false, true) => "Recording into selected track · Stop to keep the take",
                (false, false) => "Recording new take · Stop to keep it",
            });
        }
        Action::OutputChanged => {
            if model.playback.take().is_some() {
                ui.clock.set_label("00:00.0");
                ui.status
                    .set_label("Playback stopped after changing the output.");
            }
            // Remember the choice for the next start; a failed save only loses the default.
            let chosen = ui
                .output
                .value()
                .checked_sub(1)
                .and_then(|index| model.outputs.get(index as usize))
                .map_or(String::new(), |output| output.name.clone());
            if model.settings.get(OUTPUT_KEY) != Some(chosen.as_str()) {
                if let Err(error) = model.settings.set(OUTPUT_KEY, &chosen) {
                    eprintln!("Could not save the MIDI output choice: {error}");
                }
            }
            if ui.output.value() == 0 && model.font.is_some() {
                // Release the MIDI port so other programs can use it.
                model.midi_out = None;
            }
            if ui.keyboard.connected() || model.midi_monitor.is_some() {
                ui.keyboard.disconnect();
                // Follow the new output; a failure leaves the piano silent, not the UI stuck.
                if let Err(error) = connect_piano(ui, model) {
                    ui.keyboard.disconnect();
                    ui.status
                        .set_label(&format!("Virtual piano unavailable: {error}"));
                }
            }
        }
        Action::Stop => {
            let now = std::time::Instant::now();
            let rewind = ui
                .last_stop
                .take()
                .is_some_and(|last| now.duration_since(last).as_millis() <= 400);
            if rewind {
                model.playback = None;
                model.playhead = 0;
                model.cue = 0;
                model.jump_cue = None;
                model.view_beat = 0;
                ui.clock.set_label("00:00.0");
            } else {
                halt_playback(model);
                ui.last_stop = Some(now);
            }
            if let Some(recording) = model.recording.take() {
                poll_midi_input(ui, model);
                ui.keyboard.capture(None);
                model.playback = None;
                let (duration, mut events, dropped) =
                    recording.finish(std::mem::take(&mut model.captured));
                // Controller messages lost before capture are also missing from the take.
                let dropped = dropped + std::mem::take(&mut model.input_dropped);
                // Controller callbacks and virtual keys share a take, but may reach the UI out of order.
                events.sort_by_key(|event| event.0);
                let lead = model.record_lead;
                let audio = finish_audio_take(model);
                model.record_lead = 0;
                if let Err(error) = ui.restart_meter(model) {
                    eprintln!("Audio input level unavailable: {error}");
                }
                let audio_status = match audio {
                    Ok(status) => status,
                    Err(error) => Some(format!("Audio take failed: {error}")),
                };
                let mut recorded_keys = [[0_u32; 128]; 16];
                events.retain_mut(|(time, [status, key, velocity])| {
                    let Some(relative) = time.checked_sub(lead) else {
                        return false;
                    };
                    *time = relative;
                    if lead > 0 && matches!(*status & 0xf0, 0x80 | 0x90) {
                        let count =
                            &mut recorded_keys[usize::from(*status & 15)][usize::from(*key)];
                        if *status & 0xf0 == 0x90 && *velocity != 0 {
                            *count += 1;
                        } else if *count == 0 {
                            // A key pressed before the count ended may be released during the take.
                            return false;
                        } else {
                            *count -= 1;
                        }
                    }
                    true
                });
                let mut duration = duration.saturating_sub(lead);
                let punch = model.record_punch.take();
                let mut punch_clear = None;
                if let (Some(range), Some(target)) = (&punch, model.record_target) {
                    // Only notes played inside the punch range replace the old part.
                    events = punch::filter_midi(events, model.record_offset, range);
                    duration = duration.min(range.end.saturating_sub(model.record_offset));
                    if target < model.song.tracks.len() {
                        let clock = model.song.tempo_clock();
                        punch_clear = Some((target, clock(range.start)..clock(range.end)));
                    }
                }
                if events.is_empty() {
                    match &audio_status {
                        Some(status) => ui.status.set_label(status),
                        None => ui.status.set_label("The MIDI take was empty."),
                    }
                    model.record_target = None;
                } else {
                    model.checkpoint();
                    // One undo step: the old notes inside the range go with the new take.
                    if let Some((target, range)) = punch_clear {
                        model.song.tracks[target].clear_notes_in(range);
                    }
                    model.track = model.song.add_recording(
                        duration,
                        events,
                        model.record_offset,
                        model.record_target.take(),
                    );
                    model.fit_pitch();
                    model.selected.clear();
                    model.view_beat = 0;
                    let midi = if dropped == 0 {
                        "MIDI take added.".to_string()
                    } else {
                        format!("Take added. Input queue overflow dropped {dropped} MIDI messages.")
                    };
                    match &audio_status {
                        Some(audio) => ui.status.set_label(&format!("{midi} {audio}")),
                        None => ui.status.set_label(&midi),
                    }
                }
                ui.clock.set_label("00:00.0");
                return Ok(true);
            }
            ui.status.set_label(if rewind {
                "Returned to beginning"
            } else {
                "Stopped"
            });
        }
        Action::ToggleGhosts => model.ghost_notes = !model.ghost_notes,
        Action::LinkAccompaniment => {
            let notes = model.selected.clone();
            let start = notes
                .iter()
                .map(|note| note.start)
                .min()
                .unwrap_or(model.playhead);
            let end = notes
                .iter()
                .map(|note| note.end)
                .max()
                .unwrap_or_else(|| start.saturating_add(4 * Tick::from(model.song.ppq)));
            let Some(input) = dialog::input_default(
                "Progression range in ticks (start end)",
                &format!("{start} {end}"),
            ) else {
                return Ok(true);
            };
            let bounds = input
                .split_whitespace()
                .map(str::parse::<Tick>)
                .collect::<Result<Vec<_>, _>>()?;
            let [start, end] = bounds.as_slice() else {
                return Err("Enter a start tick and end tick.".into());
            };
            let mut group = model
                .song
                .accompaniment
                .clone()
                .unwrap_or_else(|| accompaniment::Group::new(*start, *end));
            group.start = *start;
            group.end = *end;
            group.enabled = true;
            if !group.valid(model.song.ppq) {
                return Err("Choose an increasing range of up to 256 quarter-note beats.".into());
            }
            audible_accompaniment(&group, &model.song)?;
            model.checkpoint();
            model.song.accompaniment = Some(group);
            ui.status
                .set_label("Bass, pad, and arpeggio linked. Use Preview Together to listen.");
        }
        Action::ShapeAccompaniment(index) => {
            let Some(mut group) = model.song.accompaniment.clone() else {
                return Err("Link a progression first.".into());
            };
            let settings = group.parts[index]
                .bytes()
                .map(|value| value.to_string())
                .join(" ");
            let prompt = format!("{}: low/high MIDI pitch, notes per beat (0 = sustained; 1, 2, 4, 8), swing (0–50%), gate (1–100%), velocity (1–127)", accompaniment::ROLES[index].0);
            let Some(input) = dialog::input_default(&prompt, &settings) else {
                return Ok(true);
            };
            let values = input
                .split_whitespace()
                .map(str::parse::<u8>)
                .collect::<Result<Vec<_>, _>>()?;
            let Ok(settings) = values.try_into() else {
                return Err("Enter six whole numbers.".into());
            };
            group.parts[index] =
                accompaniment::Part::from_bytes(settings).ok_or("Invalid part settings.")?;
            model.checkpoint();
            model.song.accompaniment = Some(group);
        }
        Action::FollowAccompaniment => {
            let enabled = !model
                .song
                .accompaniment
                .as_ref()
                .ok_or("Link a progression first.")?
                .enabled;
            model.checkpoint();
            // FIX: no unwrap; the checked borrow above is re-checked after the checkpoint.
            if let Some(group) = model.song.accompaniment.as_mut() {
                group.enabled = enabled;
            }
            ui.status.set_label(if enabled {
                "Accompaniment follows chords."
            } else {
                "Linked accompaniment muted."
            });
        }
        Action::PreviewAccompaniment => {
            let group = model
                .song
                .accompaniment
                .as_ref()
                .ok_or("Link a progression first.")?;
            audible_accompaniment(group, &model.song)?;
            if !group.enabled {
                return Err("Turn Follow Chords on to preview the linked parts.".into());
            }
            let start = group.start;
            model.playback = None;
            model.cue = start;
            model.playhead = start;
            model.jump_cue = None;
            return apply(Action::Play, ui, model, background);
        }
        Action::ConvertAccompaniment => {
            let group = model
                .song
                .accompaniment
                .as_ref()
                .ok_or("Link a progression first.")?;
            let tracks = audible_accompaniment(group, &model.song)?;
            model.checkpoint();
            model.song.accompaniment = None;
            model.track = model.song.tracks.len();
            model.song.tracks.extend(tracks);
            model.selected.clear();
            ui.status
                .set_label("Accompaniment converted to editable MIDI tracks.");
        }
        Action::GenerateHarmony(style) => {
            let track = &model.song.tracks[model.track];
            if track.is_audio() || track.channel == 9 {
                return Err("Select a melodic MIDI track.".into());
            }
            let start = model.playhead;
            let ppq = u64::from(model.song.ppq);
            let Some(options) = dialog::input_default(
                "Enter beats, octave (C4 = middle C), inversion, velocity",
                if style == 2 { "4 2 0 90" } else { "4 4 0 90" },
            ) else {
                return Ok(true);
            };
            let values = options
                .split_whitespace()
                .map(str::parse::<u8>)
                .collect::<Result<Vec<_>, _>>()?;
            let [beats @ 1..=64, octave @ 0..=8, inversion @ 0..=3, velocity @ 1..=127] =
                values.as_slice()
            else {
                return Err(
                    "Enter beats 1–64, octave 0–8, inversion 0–3, and velocity 1–127.".into(),
                );
            };
            let stop = start.saturating_add(ppq * u64::from(*beats));
            let mut tick = start;
            let mut chord_step = 0;
            let mut planned = Vec::new();
            let existing = track.notes();
            while tick < stop {
                let index = model.chords.partition_point(|&(at, _)| at <= tick);
                let boundary = model
                    .chords
                    .get(index)
                    .map_or(stop, |&(at, _)| at.min(stop));
                if let Some(chord) = index.checked_sub(1).and_then(|i| model.chords[i].1) {
                    let keys = chord.pitches(
                        *octave + 1,
                        if style == 2 {
                            0
                        } else {
                            usize::from(*inversion)
                        },
                    );
                    if !keys.is_empty() {
                        let end = if style == 1 {
                            tick.saturating_add(model.step).min(boundary)
                        } else {
                            boundary
                        };
                        let notes = match style {
                            0 => keys.as_slice(),
                            1 => &keys[chord_step % keys.len()..][..1],
                            _ => &keys[..1],
                        };
                        for &key in notes {
                            if !existing.iter().any(|note| {
                                note.channel == track.channel
                                    && note.key == key
                                    && note.start < end
                                    && note.end > tick
                            }) {
                                planned.push((tick, end, key));
                            }
                        }
                        chord_step = if end == boundary { 0 } else { chord_step + 1 };
                        tick = end;
                        continue;
                    }
                }
                chord_step = 0;
                tick = boundary;
            }
            if planned.is_empty() {
                return Err("No detected chords with room for new notes in this range.".into());
            }
            if dialog::choice2_default(
                &format!(
                    "Insert {} editable MIDI notes on {}?",
                    planned.len(),
                    track.name()
                ),
                "Cancel",
                "Insert",
                "",
            ) == Some(1)
            {
                model.checkpoint();
                for (start, end, key) in planned {
                    model.song.tracks[model.track].add_note(start, end, key, *velocity);
                }
                model.selected.clear();
                model.fit_pitch();
            }
        }
        Action::EditNoteAt(point) if !model.tracks_only => {
            if let Some(note) = model.hit(point) {
                model.selected = vec![note];
                let default = format!(
                    "{} {} {} {}",
                    note.start,
                    note.key,
                    note.end.saturating_sub(note.start).max(1),
                    note.velocity
                );
                if let Some(input) =
                    dialog::input_default("Start tick, MIDI key, length, velocity", &default)
                {
                    let values = input
                        .split_whitespace()
                        .map(str::parse::<u64>)
                        .collect::<Result<Vec<_>, _>>()?;
                    let [start, key, length, velocity] = values.as_slice() else {
                        return Err("Enter four whole numbers.".into());
                    };
                    if *start > i64::MAX as u64
                        || *key > 127
                        || !(1..=0x0fff_ffff).contains(length)
                        || !(1..=127).contains(velocity)
                    {
                        return Err("Invalid note start, key, length, or velocity.".into());
                    }
                    piano::update(
                        model,
                        vec![note],
                        vec![Note {
                            start: *start,
                            end: start + length,
                            key: *key as u8,
                            velocity: *velocity as u8,
                            ..note
                        }],
                    )?;
                }
            }
        }
        Action::GroupVelocity => {
            let notes = model.selected.clone();
            if notes.is_empty() {
                return Err("Select one or more notes first.".into());
            }
            if let Some(input) = dialog::input_default("Velocity (1–127)", "96") {
                let velocity = input.trim().parse::<u8>()?;
                if !(1..=127).contains(&velocity) {
                    return Err("Velocity must be from 1 to 127.".into());
                }
                let changed = notes
                    .iter()
                    .map(|&note| Note { velocity, ..note })
                    .collect();
                piano::update(model, notes, changed)?;
            }
        }
        Action::SavePattern => {
            let mut notes = model.selected.clone();
            let start = notes
                .iter()
                .map(|note| note.start)
                .min()
                .ok_or("Select notes to save as a pattern.")?;
            if let Some(name) = dialog::input_default("Pattern name", "Pattern 1") {
                let name = name.trim();
                if name.is_empty() {
                    return Err("Enter a pattern name.".into());
                }
                for note in &mut notes {
                    note.start -= start;
                    note.end -= start;
                }
                model.patterns.insert(
                    name.into(),
                    Pattern {
                        ppq: model.song.ppq,
                        notes,
                    },
                );
                ui.status
                    .set_label(&format!("Saved pattern ‘{name}’ for this session."));
            }
        }
        Action::InsertPattern => {
            if model.song.tracks[model.track].is_audio() {
                return Err("Select a MIDI track.".into());
            }
            let names = model.patterns.keys().cloned().collect::<Vec<_>>();
            let default = names.first().ok_or("Save a pattern first.")?;
            if let Some(name) = dialog::input_default(
                &format!("Available patterns: {}", names.join(", ")),
                default,
            ) {
                let pattern = model
                    .patterns
                    .get(name.trim())
                    .ok_or("Pattern not found.")?;
                let scale = |tick: Tick| {
                    let t = u128::from(tick) * u128::from(model.song.ppq) / u128::from(pattern.ppq);
                    model
                        .playhead
                        .saturating_add(t.min(u128::from(Tick::MAX)) as Tick)
                };
                let notes = pattern
                    .notes
                    .iter()
                    .map(|n| {
                        let start = scale(n.start);
                        (
                            start,
                            scale(n.end).max(start.saturating_add(1)),
                            n.key,
                            n.velocity,
                        )
                    })
                    .collect();
                insert_notes(model, notes)?;
            }
        }
        Action::ProgramDrums => {
            let track = &model.song.tracks[model.track];
            if track.is_audio() || track.channel != 9 {
                return Err("Select a percussion track on MIDI channel 10.".into());
            }
            if let Some(input) = dialog::input_default(
                "Enter 16 steps for kick, snare and closed hat, separated by /. Use x for hit and . for rest.",
                "x...x...x...x.../....x.......x.../x.x.x.x.x.x.x.x."
            ) {
                let rows = input.split('/').map(str::trim).collect::<Vec<_>>();
                if rows.len() != 3 || rows.iter().any(|row| row.len() != 16 || !row.bytes().all(|b| matches!(b, b'x' | b'.'))) {
                    return Err("Use three 16-step rows containing only x and .".into());
                }
                let ppq = u64::from(model.song.ppq);
                let origin = model.playhead;
                let mut notes = Vec::new();
                for (key, row) in [36, 38, 42].into_iter().zip(rows) {
                    for (index, _) in row.bytes().enumerate().filter(|&(_, hit)| hit == b'x') {
                        let start = origin.saturating_add(index as u64 * ppq / 4);
                        notes.push((start, start.saturating_add((ppq / 8).max(1)), key, if key == 42 { 78 } else { 105 }));
                    }
                }
                insert_notes(model, notes)?;
            }
        }
        Action::RollTool(tool) => {
            model.roll_tool = tool;
            model.pattern_preview.clear();
        }
        Action::PatternGrid(triplet) => {
            model.pattern_triplet = triplet;
            model.pattern_preview.clear();
            ui.status.set_label(if triplet {
                "Pattern rhythm: triplet"
            } else {
                "Pattern rhythm: snap grid"
            });
        }
        Action::PatternSpread(spread) => {
            model.pattern_spread = spread;
            model.pattern_preview.clear();
            ui.status.set_label(if spread {
                "Voicing: octave spread"
            } else {
                "Voicing: close"
            });
        }
        Action::ChooseLane(lane) => model.edit_lane = lane,
        Action::CancelPattern => {
            if !model.pattern_preview.is_empty() {
                model.pattern_preview.clear();
                ui.status.set_label("Pattern preview discarded.");
            }
        }
        Action::CommitPattern if !model.tracks_only => {
            if !model.pattern_preview.is_empty() {
                let notes = std::mem::take(&mut model.pattern_preview);
                // A failed commit (overlap) keeps the preview so it can be adjusted.
                if let Err(error) = piano::add(model, notes.clone()) {
                    model.pattern_preview = notes;
                    return Err(error);
                }
                ui.status.set_label("Pattern added.");
            }
        }
        Action::PaintLane(track, lane, from, to)
            if !model.tracks_only
                && track == model.track
                && !model.song.tracks[model.track].is_audio() =>
        {
            piano::paint_lane(model, lane, from, to)?;
        }
        Action::CommitPattern | Action::PaintLane(..) => {}
        Action::RollGesture(gesture, end, velocity_delta) => {
            if model.song.tracks[model.track].is_audio() {
                return Err("Select a MIDI track to edit notes.".into());
            }
            let length = division(model.song.ppq, ui.length.value());
            let velocity = number_value(&ui.velocity, 1, 127).unwrap_or(96) as u8;
            piano::gesture(model, gesture, end, velocity_delta, length, velocity)?;
            if !model.pattern_preview.is_empty() {
                ui.status
                    .set_label("Pattern preview · Commit pattern to add it, Esc to discard.");
            }
        }
        Action::EraseNote(point) if !model.tracks_only => {
            if let Some(note) = model.hit(point) {
                piano::remove(model, &[note]);
            }
        }
        Action::SelectAllNotes if !model.tracks_only => model.selected.clone_from(&model.notes),
        Action::CopyNotes | Action::CutNotes if !model.tracks_only => {
            if !model.selected.is_empty() {
                model.note_clipboard.clone_from(&model.selected);
                if matches!(action, Action::CutNotes) {
                    piano::remove(model, &model.selected.clone());
                }
            }
        }
        Action::PasteNotes | Action::DuplicateNotes if !model.tracks_only => {
            if model.song.tracks[model.track].is_audio() {
                return Err("Select a MIDI track to paste notes.".into());
            }
            let (notes, tick) = if matches!(action, Action::DuplicateNotes) {
                let notes = model.selected.clone();
                let tick = notes.iter().map(|note| note.end).max().unwrap_or(0);
                (notes, tick.div_ceil(model.step).saturating_mul(model.step))
            } else {
                (
                    model.note_clipboard.clone(),
                    piano::snap(model.cue, model.step),
                )
            };
            piano::paste(model, &notes, tick)?;
        }
        Action::ApplyNote | Action::SnapNote if !model.tracks_only => {
            let originals = model.selected.clone();
            let anchor = *originals.first().ok_or("Select notes first.")?;
            let changed = if matches!(action, Action::SnapNote) {
                originals
                    .iter()
                    .map(|&note| {
                        let start = piano::snap(note.start, model.step);
                        Note {
                            start,
                            end: start.saturating_add((note.end - note.start).max(1)),
                            ..note
                        }
                    })
                    .collect()
            } else {
                let start = number_value(&ui.start, 0, i64::MAX as u64)
                    .ok_or("Enter a valid start tick.")?;
                let duration = number_value(&ui.duration, 1, 0x0fff_ffff)
                    .ok_or("Enter a positive MIDI note length.")?;
                let key =
                    number_value(&ui.key, 0, 127).ok_or("Key must be between 0 and 127.")? as u8;
                let velocity = number_value(&ui.velocity, 1, 127)
                    .ok_or("Velocity must be between 1 and 127.")?
                    as u8;
                // The first selected note is the reference; the group moves by the same deltas.
                let timing_delta = i128::from(start) - i128::from(anchor.start);
                let length_delta = i128::from(duration) - i128::from(anchor.end - anchor.start);
                let key_delta = i16::from(key) - i16::from(anchor.key);
                let velocity_delta = i16::from(velocity) - i16::from(anchor.velocity);
                originals
                    .iter()
                    .map(|&note| {
                        let start = Tick::try_from(i128::from(note.start) + timing_delta).map_err(
                            |_| "This edit would move notes before the start of the song.",
                        )?;
                        let end =
                            Tick::try_from(i128::from(note.end) + timing_delta + length_delta)
                                .map_err(|_| {
                                    "This edit would make a note too long or too short."
                                })?;
                        let key = i16::from(note.key) + key_delta;
                        if !(0..=127).contains(&key) {
                            return Err("This edit would move a note outside the MIDI key range.");
                        }
                        Ok(Note {
                            start,
                            end,
                            key: key as u8,
                            velocity: (i16::from(note.velocity) + velocity_delta).clamp(1, 127)
                                as u8,
                            ..note
                        })
                    })
                    .collect::<std::result::Result<Vec<_>, _>>()?
            };
            piano::update(model, originals, changed)?;
        }
        Action::DeleteNote if !model.tracks_only => {
            piano::remove(model, &model.selected.clone());
        }
        Action::EditNoteAt(_)
        | Action::EraseNote(_)
        | Action::SelectAllNotes
        | Action::CopyNotes
        | Action::CutNotes
        | Action::PasteNotes
        | Action::DuplicateNotes
        | Action::ApplyNote
        | Action::SnapNote
        | Action::DeleteNote => {}
    }
    Ok(true)
}

fn audible_accompaniment(
    group: &accompaniment::Group,
    song: &Song,
) -> song::Result<Vec<song::Track>> {
    let tracks = group.tracks(song);
    if tracks.is_empty() {
        return Err("Accompaniment needs three unused melodic MIDI channels.".into());
    }
    if tracks.iter().all(|track| track.notes().is_empty()) {
        return Err("No chord tones fit these settings in the selected range.".into());
    }
    Ok(tracks)
}

fn notes_overlap(a: &Note, b: &Note) -> bool {
    a.channel == b.channel && a.key == b.key && a.start < b.end && b.start < a.end
}

fn insert_notes(model: &mut Model, notes: Vec<(Tick, Tick, u8, u8)>) -> song::Result<()> {
    let mut planned = model.song.tracks[model.track].clone();
    let mut existing = planned.notes();
    for (start, end, key, velocity) in notes {
        if start >= end {
            return Err("The pattern extends beyond the timeline.".into());
        }
        let note = planned.add_note(start, end, key, velocity);
        if existing.iter().any(|other| notes_overlap(&note, other)) {
            return Err("The pattern would overlap notes of the same pitch and channel.".into());
        }
        existing.push(note);
    }
    model.checkpoint();
    model.song.tracks[model.track] = planned;
    model.selected.clear();
    Ok(())
}

struct SpaceShortcut {
    window: usize,
    text_fields: [usize; 7],
    docked_piano: Box<dyn Fn(Event, bool) -> bool>,
    sender: app::Sender<Action>,
    held: bool,
    last_tap: Option<std::time::Instant>,
}

thread_local! {
    static SPACE_SHORTCUT: RefCell<Option<SpaceShortcut>> = const { RefCell::new(None) };
}

fn install_space_shortcut(ui: &Ui, sender: app::Sender<Action>) {
    SPACE_SHORTCUT.with(|slot| {
        *slot.borrow_mut() = Some(SpaceShortcut {
            window: ui.win.as_widget_ptr() as usize,
            text_fields: [
                ui.bpm.as_widget_ptr(),
                ui.beat.as_widget_ptr(),
                ui.pitch.as_widget_ptr(),
                ui.start.as_widget_ptr(),
                ui.key.as_widget_ptr(),
                ui.duration.as_widget_ptr(),
                ui.velocity.as_widget_ptr(),
            ]
            .map(|ptr| ptr as usize),
            sender,
            docked_piano: Box::new(ui.keyboard.docked_keys()),
            held: false,
            last_tap: None,
        });
    });
    // Intercept transport Space before FLTK sends it to the focused button.
    // Forward all other events with the original window pointer supplied by FLTK.
    unsafe {
        app::event_dispatch(|event, window| {
            let consumed = SPACE_SHORTCUT.with(|slot| {
                let mut slot = slot.borrow_mut();
                let Some(shortcut) = slot.as_mut() else {
                    return false;
                };
                if event == Event::KeyUp && app::event_key() == Key::from_char(' ') {
                    return std::mem::take(&mut shortcut.held);
                }
                if window as usize != shortcut.window {
                    return false;
                }
                if event == Event::Unfocus {
                    shortcut.held = false;
                    shortcut.last_tap = None;
                }
                let modifiers = app::event_state();
                let editing_text = app::focus()
                    .is_some_and(|w| shortcut.text_fields.contains(&(w.as_widget_ptr() as usize)));
                // Preserve native Ctrl+arrow navigation inside editable fields.
                if !editing_text
                    && event == Event::KeyDown
                    && modifiers.contains(Shortcut::Ctrl)
                    && !modifiers.intersects(Shortcut::Alt | Shortcut::Meta | Shortcut::Shift)
                {
                    let direction = match app::event_key() {
                        Key::Left => -1,
                        Key::Right => 1,
                        _ => 0,
                    };
                    if direction != 0 {
                        shortcut.sender.send(Action::Jump(direction));
                        return true;
                    }
                }
                if (shortcut.docked_piano)(event, !editing_text) {
                    return true;
                }
                let modified =
                    app::event_state().intersects(Shortcut::Ctrl | Shortcut::Alt | Shortcut::Meta);
                if event != Event::KeyDown || app::event_key() != Key::from_char(' ') || modified {
                    return false;
                }
                if editing_text {
                    return false;
                }
                if !shortcut.held {
                    shortcut.held = true;
                    let now = std::time::Instant::now();
                    let double_tap = shortcut
                        .last_tap
                        .take()
                        .is_some_and(|last| now.duration_since(last).as_millis() <= 400);
                    if double_tap {
                        shortcut.sender.send(Action::Rewind);
                    } else {
                        shortcut.last_tap = Some(now);
                        shortcut.sender.send(Action::TogglePlayback);
                    }
                }
                true
            });
            consumed || app::handle_raw(event, window)
        });
    }
}

/// Runs the application for `edition`: the GUI, or a `--command` from the CLI.
pub fn run(edition: edition::Edition) {
    edition::set(edition);
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    if arguments
        .first()
        .is_some_and(|arg| arg.to_string_lossy().starts_with("--"))
    {
        if let Err(error) = run_command(&arguments) {
            eprintln!("{}: {error}", edition::current().name);
            std::process::exit(1);
        }
        return;
    }
    let _app = app::App::default();
    let (send, receive) = app::channel::<Action>();
    let (background, messages) = std::sync::mpsc::channel();
    let model = Rc::new(RefCell::new(Model::new()));
    let mut ui = Ui::new(send, &model);
    {
        let mut model = model.borrow_mut();
        if let Some(path) = arguments.first().map(PathBuf::from) {
            match model.open(path) {
                Ok(status) => ui.status.set_label(&status),
                Err(error) => ui.status.set_label(&format!("Couldn't open MIDI: {error}")),
            }
        }
        ui.refresh_outputs(&mut model);
        if let Some(path) = default_soundfont() {
            if let Err(error) = ui.set_font(&mut model, &path) {
                ui.status
                    .set_label(&format!("Could not load default SoundFont: {error}"));
            }
        }
        // After the SoundFont: loading one resets the selector to software output.
        startup_output(&mut ui, &mut model);
        startup_midi_input(&mut ui, &mut model);
        ui.sync(&mut model);
    }
    install_space_shortcut(&ui, send);
    ui.win.show();
    while ui.win.shown() {
        // Live controller play no longer waits on this loop; 20 ms only paces capture
        // draining, which keeps each message's own driver timestamp.
        let interval = if model.borrow().midi_monitor.is_some() {
            0.02
        } else {
            0.05
        };
        let _ = app::wait_for(interval);
        while let Some(action) = receive.recv() {
            // Native dialogs can dispatch window events. Grid drawing uses try_borrow while an action runs.
            let mut model = model.borrow_mut();
            match apply(action, &mut ui, &mut model, &background) {
                Ok(false) => return,
                Ok(true) => match action {
                    Action::ScrollTime(..)
                    | Action::ScrollTracks(..)
                    | Action::ScrollPitch(..)
                    | Action::ScrollMixer(..)
                    | Action::ResizeScrollbars => {
                        ui.beat.set_value(&(model.view_beat + 1).to_string());
                        ui.pitch.set_value(&model.high_key.to_string());
                        ui.sync_scrollbars(&model);
                        ui.grid.redraw();
                        ui.arrangement.redraw();
                    }
                    _ => ui.sync(&mut model),
                },
                Err(error) => ui.status.set_label(&error.to_string()),
            }
        }
        let mut model = model.borrow_mut();
        poll_midi_input(&ui, &mut model);
        if watch_midi_input(&mut ui, &mut model) {
            ui.sync(&mut model);
        }
        if model.recording.is_none() && model.input_dropped > 0 {
            let dropped = std::mem::take(&mut model.input_dropped);
            ui.status.set_label(&format!(
                "{dropped} MIDI controller messages arrived faster than the display could follow; live play was unaffected."
            ));
        }
        while let Ok(message) = messages.try_recv() {
            model.export_in_progress = false;
            match message {
                Background::Export(status) => ui.status.set_label(&status),
                Background::VstBounce { source, result } => {
                    model.vst_bounce_in_progress = false;
                    match result {
                        Ok(wave) => {
                            model.checkpoint();
                            // ROBUSTNESS: edits are blocked during a bounce, but never index
                            // with a position captured minutes ago; keep the audio either way.
                            let (name, solo) = match model.song.tracks.get_mut(source) {
                                Some(track) => {
                                    let original = (track.name(), track.solo);
                                    track.mute = true;
                                    track.solo = false;
                                    original
                                }
                                None => ("Track".to_owned(), false),
                            };
                            model.song.add_track();
                            let index = model.song.tracks.len() - 1;
                            let target = &mut model.song.tracks[index];
                            target.rename(&format!("{name} · VST bounce"));
                            target.solo = solo;
                            target.clips.push(wave::Clip::new(0, wave));
                            model.track = index;
                            model.selected.clear();
                            model.track_view = true;
                            model.mixer = false;
                            model.track_scroll = index;
                            ui.sync(&mut model);
                            ui.status.set_label(
                                "VST audio added. The original MIDI track is muted and editable.",
                            );
                        }
                        Err(error) => ui.status.set_label(&format!("VST bounce failed: {error}")),
                    }
                }
            }
        }
        let refresh_meters = model.mixer
            && model
                .playback
                .as_ref()
                .is_some_and(audio::Playback::has_audio_output);
        if model.recording.is_some() {
            let model = &mut *model;
            if let Some(recorder) = &model.audio_recorder {
                // The bar also runs during the count-in, before any take audio is kept.
                ui.show_level(recorder.peek_peak());
            }
            if let Some(recording) = &model.recording {
                recording.drain(&mut model.captured);
                let recorded = recording.elapsed();
                let remaining = model.record_lead.saturating_sub(recorded);
                if remaining > 0 {
                    let interval = model.record_lead / u64::from(model.count_beats);
                    ui.status
                        .set_label(&format!("Count-in · {}", remaining.div_ceil(interval)));
                } else if let Some(recorder) = model
                    .audio_recorder
                    .as_ref()
                    // FIX: keep a backing-audio failure visible instead of overwriting it.
                    .filter(|_| !ui.status.label().starts_with("Recording without backing"))
                {
                    // Show the input peak so levels can be set while recording.
                    let peak = recorder.take_peak();
                    let label = format!(
                        "Recording audio · input {} · Stop to keep the take",
                        audio_input::dbfs(peak)
                    );
                    if ui.status.label() != label {
                        ui.status.set_label(&label);
                    }
                } else if ui.status.label().starts_with("Count-in ·") {
                    ui.status.set_label("Recording · Stop to keep the take");
                }
                let micros = model
                    .record_offset
                    .saturating_add(recorded.saturating_sub(model.record_lead));
                let elapsed = micros / 100_000;
                ui.advance_playhead(model, micros);
                ui.clock.set_label(&format!(
                    "{:02}:{:02}.{}",
                    elapsed / 600,
                    elapsed / 10 % 60,
                    elapsed % 10
                ));
            }
        } else if let Some(playback) = &model.playback {
            let micros = playback
                .progress
                .position
                .load(Ordering::Relaxed)
                .saturating_add(model.offset)
                .min(model.duration_micros);
            let elapsed = micros / 100_000;
            let label = format!(
                "{:02}:{:02}.{}",
                elapsed / 600,
                elapsed / 10 % 60,
                elapsed % 10
            );
            if ui.clock.label() != label {
                ui.clock.set_label(&label);
            }
            if let Some(error) = playback.take_error() {
                model.playback = None;
                ui.status.set_label(&error);
            } else if playback.progress.done.load(Ordering::Relaxed) {
                model.playback = None;
                ui.status.set_label("Playback finished.");
            }
            ui.advance_playhead(&mut model, micros);
        }
        // Keep the meters live during recording and during the synth's release tail.
        if refresh_meters {
            ui.arrangement.redraw();
        }
        if model.recording.is_none() {
            if let Some(meter) = &model.input_meter {
                ui.show_level(meter.take_peak());
            }
        }
        ui.update_music_display(&model);
    }
}

fn default_soundfont() -> Option<PathBuf> {
    if let Some(path) = edition::current()
        .sf2_env
        .iter()
        .find_map(|name| std::env::var_os(name).filter(|value| !value.is_empty()))
    {
        return Some(path.into());
    }
    [
        "/usr/share/sounds/sf2/default-GM.sf2",
        "/usr/share/sounds/sf2/FluidR3_GM.sf2",
        "/usr/share/soundfonts/default.sf2",
        "/usr/share/soundfonts/FluidR3_GM.sf2",
    ]
    .iter()
    .map(PathBuf::from)
    .find(|path| path.is_file())
}

fn run_command(arguments: &[OsString]) -> song::Result<()> {
    match arguments {
        [command] if command == "--help" => {
            {
                let ed = edition::current();
                let b = ed.binary;
                let mut usage = format!("{} {}\n{b} [INPUT.mid]\n{b} --demo-midi OUTPUT.mid\n{b} --render INPUT.mid|INPUT.nds FONT.sf2|- OUTPUT.wav", ed.name, ed.version);
                if ed.production {
                    usage.push_str(&format!("\n{b} --vst-effect INPUT.wav PLUGIN OUTPUT.wav\n{b} --vst-instrument INPUT.mid PLUGIN OUTPUT.wav"));
                }
                println!("{usage}");
            }
            Ok(())
        }
        [command, output] if command == "--demo-midi" => Song::demo().save(Path::new(output)),
        [command, ..]
            if (command == "--vst-effect" || command == "--vst-instrument")
                && !edition::current().production =>
        {
            Err("VST rendering is part of Nu-Digi-Studio.".into())
        }
        [command, source, plugin, output] if command == "--vst-effect" => vst::render(
            Path::new(plugin),
            vst::Input::Effect(Path::new(source)),
            Path::new(output),
        ),
        [command, source, plugin, output] if command == "--vst-instrument" => {
            let source = Path::new(source);
            if !source.extension().is_some_and(|extension| {
                extension.eq_ignore_ascii_case("mid") || extension.eq_ignore_ascii_case("midi")
            }) {
                return Err("Choose a standard .mid or .midi input for a VST instrument.".into());
            }
            let song = Song::open(source)?;
            if !song.tracks.iter().any(|track| !track.notes().is_empty()) {
                return Err("The MIDI file has no notes to render.".into());
            }
            vst::render(
                Path::new(plugin),
                vst::Input::Instrument(source, song.timeline().duration),
                Path::new(output),
            )
        }
        [command, input, font, output] if command == "--render" => {
            let input = Path::new(input);
            let output = Path::new(output);
            let song = if project::is_project(input) {
                project::open(input)?
            } else {
                Song::open(input)?
            };
            if !output
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
            {
                return Err("Use the .wav extension for audio export.".into());
            }
            if let Ok(target) = output.canonicalize() {
                // Check all references, including clips on muted tracks.
                let source_audio = song
                    .tracks
                    .iter()
                    .flat_map(|track| &track.clips)
                    .any(|clip| clip.wave.path == target);
                if source_audio || input.canonicalize()? == target {
                    return Err("Choose an output path different from the source files.".into());
                }
            }
            let font = (font != "-")
                .then(|| audio::load_font(Path::new(font)))
                .transpose()?;
            // Match GUI export, including the saved track mixer settings.
            let timeline = song.timeline();
            audio::export_wav(output, font.as_ref(), timeline, Arc::default())
        }
        _ => Err("Invalid command. Run with --help for usage.".into()),
    }
}
