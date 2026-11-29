use crate::song::{Result, Song, Tick, Track};
use fltk::{
    app, button::Button, dialog, frame::Frame, input::Input, menu::Choice, prelude::*,
    window::Window,
};
use std::{cell::RefCell, rc::Rc};

const PROGRESSIONS: &[(&str, &str)] = &[
    ("Pop · I–V–vi–IV", "I V vi IV"),
    ("Pop · vi–IV–I–V", "vi IV I V"),
    ("Folk · I–IV–V–I", "I IV V I"),
    ("Rock · I–bVII–IV–I", "I bVII IV I"),
    ("Doo-wop · I–vi–IV–V", "I vi IV V"),
    ("Jazz · ii–V–I", "iim7 V7 Imaj7:8"),
    ("Jazz · I–vi–ii–V turnaround", "Imaj7 vim7 iim7 V7"),
    ("Jazz · minor ii–V–i", "iim7b5 V7 im7:8"),
    (
        "Blues · twelve bars",
        "I7 I7 I7 I7 IV7 IV7 I7 I7 V7 IV7 I7 V7",
    ),
    (
        "Minor · i–bVI–bIII–bVII (major-key reference)",
        "i bVI bIII bVII",
    ),
    ("Andalusian cadence (major-key reference)", "i bVII bVI V"),
    ("Soul · Imaj7–iii7–IVmaj7–V7", "Imaj7 iiim7 IVmaj7 V7"),
    ("Modal · Dorian i–IV", "im7 IV7"),
    ("Pachelbel · I–V–vi–iii–IV–I–IV–V", "I V vi iii IV I IV V"),
    ("Custom", ""),
];

struct Style {
    name: &'static str,
    tempo: u16,
    meter: u8,
    progression: usize,
    kick: u16,
    snare: u16,
    hats: u16,
    swing: u8,
    bass_program: u8,
    pad_program: u8,
    arp_program: u8,
    comp_program: u8,
    bass_steps: &'static [u8],
    comp_steps: &'static [u8],
    arp_step: u8,
}

const STYLES: &[Style] = &[
    Style {
        name: "Pop",
        tempo: 112,
        meter: 4,
        progression: 0,
        kick: 0x0501,
        snare: 0x1010,
        hats: 0x5555,
        swing: 0,
        bass_program: 33,
        pad_program: 89,
        arp_program: 4,
        comp_program: 0,
        bass_steps: &[0, 6, 8, 14],
        comp_steps: &[4, 12],
        arp_step: 2,
    },
    Style {
        name: "Rock",
        tempo: 132,
        meter: 4,
        progression: 3,
        kick: 0x0701,
        snare: 0x1010,
        hats: 0x5555,
        swing: 0,
        bass_program: 34,
        pad_program: 18,
        arp_program: 27,
        comp_program: 29,
        bass_steps: &[0, 2, 4, 6, 8, 10, 12, 14],
        comp_steps: &[0, 4, 8, 12],
        arp_step: 4,
    },
    Style {
        name: "House",
        tempo: 124,
        meter: 4,
        progression: 1,
        kick: 0x1111,
        snare: 0x1010,
        hats: 0x4444,
        swing: 0,
        bass_program: 38,
        pad_program: 91,
        arp_program: 81,
        comp_program: 90,
        bass_steps: &[2, 6, 10, 14],
        comp_steps: &[2, 10],
        arp_step: 1,
    },
    Style {
        name: "Hip-hop",
        tempo: 90,
        meter: 4,
        progression: 11,
        kick: 0x4221,
        snare: 0x1010,
        hats: 0x5555,
        swing: 24,
        bass_program: 39,
        pad_program: 88,
        arp_program: 10,
        comp_program: 4,
        bass_steps: &[0, 5, 9, 14],
        comp_steps: &[0, 10],
        arp_step: 4,
    },
    Style {
        name: "Trap",
        tempo: 142,
        meter: 4,
        progression: 9,
        kick: 0x0421,
        snare: 0x0100,
        hats: 0xd555,
        swing: 8,
        bass_program: 38,
        pad_program: 91,
        arp_program: 14,
        comp_program: 4,
        bass_steps: &[0, 5, 10, 14],
        comp_steps: &[0, 8],
        arp_step: 2,
    },
    Style {
        name: "Jazz swing",
        tempo: 144,
        meter: 4,
        progression: 5,
        kick: 0x0101,
        snare: 0x1010,
        hats: 0x5454,
        swing: 33,
        bass_program: 32,
        pad_program: 48,
        arp_program: 11,
        comp_program: 0,
        bass_steps: &[0, 4, 8, 12],
        comp_steps: &[2, 7, 10, 15],
        arp_step: 2,
    },
    Style {
        name: "Blues shuffle",
        tempo: 104,
        meter: 4,
        progression: 8,
        kick: 0x0501,
        snare: 0x1010,
        hats: 0x5555,
        swing: 33,
        bass_program: 33,
        pad_program: 17,
        arp_program: 26,
        comp_program: 0,
        bass_steps: &[0, 2, 4, 6, 8, 10, 12, 14],
        comp_steps: &[4, 12],
        arp_step: 2,
    },
    Style {
        name: "Reggae",
        tempo: 80,
        meter: 4,
        progression: 2,
        kick: 0x0100,
        snare: 0x0100,
        hats: 0x5555,
        swing: 12,
        bass_program: 33,
        pad_program: 16,
        arp_program: 4,
        comp_program: 27,
        bass_steps: &[0, 3, 9, 12],
        comp_steps: &[2, 6, 10, 14],
        arp_step: 4,
    },
    Style {
        name: "Ambient",
        tempo: 68,
        meter: 4,
        progression: 12,
        kick: 0x0001,
        snare: 0x0000,
        hats: 0x0100,
        swing: 0,
        bass_program: 39,
        pad_program: 94,
        arp_program: 9,
        comp_program: 98,
        bass_steps: &[0],
        comp_steps: &[0],
        arp_step: 4,
    },
    Style {
        name: "Waltz",
        tempo: 105,
        meter: 3,
        progression: 2,
        kick: 0x0001,
        snare: 0x0110,
        hats: 0x0111,
        swing: 0,
        bass_program: 32,
        pad_program: 48,
        arp_program: 46,
        comp_program: 0,
        bass_steps: &[0],
        comp_steps: &[4, 8],
        arp_step: 2,
    },
];

const QUALITIES: &[(&str, &[u8])] = &[
    ("", &[0, 4, 7]),
    ("maj", &[0, 4, 7]),
    ("m", &[0, 3, 7]),
    ("5", &[0, 7]),
    ("dim", &[0, 3, 6]),
    ("aug", &[0, 4, 8]),
    ("sus2", &[0, 2, 7]),
    ("sus4", &[0, 5, 7]),
    ("add9", &[0, 4, 7, 14]),
    ("6", &[0, 4, 7, 9]),
    ("m6", &[0, 3, 7, 9]),
    ("7", &[0, 4, 7, 10]),
    ("maj7", &[0, 4, 7, 11]),
    ("m7", &[0, 3, 7, 10]),
    ("mMaj7", &[0, 3, 7, 11]),
    ("m7b5", &[0, 3, 6, 10]),
    ("dim7", &[0, 3, 6, 9]),
    ("7sus4", &[0, 5, 7, 10]),
    ("7b5", &[0, 4, 6, 10]),
    ("7#5", &[0, 4, 8, 10]),
    ("7b9", &[0, 4, 7, 10, 13]),
    ("7#9", &[0, 4, 7, 10, 15]),
    ("9", &[0, 4, 7, 10, 14]),
    ("maj9", &[0, 4, 7, 11, 14]),
    ("m9", &[0, 3, 7, 10, 14]),
    ("11", &[0, 7, 10, 14, 17]),
    ("m11", &[0, 3, 7, 10, 14, 17]),
    ("13", &[0, 4, 7, 10, 14, 21]),
    ("maj13", &[0, 4, 7, 11, 14, 21]),
];

struct Chord {
    root: u8,
    bass: u8,
    intervals: Vec<u8>,
    beats: u8,
}

fn note_name(text: &str) -> Option<(u8, &str)> {
    let base = match text.as_bytes().first()?.to_ascii_uppercase() {
        b'C' => 0,
        b'D' => 2,
        b'E' => 4,
        b'F' => 5,
        b'G' => 7,
        b'A' => 9,
        b'B' => 11,
        _ => return None,
    };
    let rest = &text[1..];
    if let Some(rest) = rest.strip_prefix('#').or_else(|| rest.strip_prefix('♯')) {
        Some(((base + 1) % 12, rest))
    } else if let Some(rest) = rest.strip_prefix('b').or_else(|| rest.strip_prefix('♭')) {
        Some(((base + 11) % 12, rest))
    } else {
        Some((base, rest))
    }
}

fn roman(text: &str, tonic: u8, minor: bool) -> Option<(u8, &str, bool)> {
    let (shift, text) = if let Some(s) = text.strip_prefix('b') {
        (11, s)
    } else if let Some(s) = text.strip_prefix('#') {
        (1, s)
    } else {
        (0, text)
    };
    let size = text
        .bytes()
        .take_while(|c| matches!(c, b'I' | b'V' | b'i' | b'v'))
        .count();
    let degree = match text[..size].to_ascii_uppercase().as_str() {
        "I" => 0,
        "II" => 1,
        "III" => 2,
        "IV" => 3,
        "V" => 4,
        "VI" => 5,
        "VII" => 6,
        _ => return None,
    };
    let scale = if minor {
        [0, 2, 3, 5, 7, 8, 10]
    } else {
        [0, 2, 4, 5, 7, 9, 11]
    };
    Some((
        (tonic + scale[degree] + shift) % 12,
        &text[size..],
        text.as_bytes()[0].is_ascii_lowercase(),
    ))
}

fn parse_chord(token: &str, tonic: u8, minor: bool, meter: u8) -> Result<Chord> {
    let bad = || format!("Unsupported chord or duration: {token}");
    let (symbol, beats) = match token.split_once(':') {
        Some((symbol, duration)) => (symbol, duration.parse::<u8>().map_err(|_| bad())?),
        None => (token, meter),
    };
    if !(1..=32).contains(&beats) {
        return Err(bad().into());
    }
    let (symbol, inversion) = symbol
        .split_once('/')
        .map_or((symbol, None), |(chord, bass)| (chord, Some(bass)));
    let applied = inversion.and_then(|target| {
        roman(symbol, tonic, minor)?;
        let (root, tail, _) = roman(target, tonic, minor)?;
        tail.is_empty().then_some(root)
    });
    let (root, suffix, roman_minor) =
        roman(symbol, applied.unwrap_or(tonic), minor && applied.is_none())
            .or_else(|| note_name(symbol).map(|(root, suffix)| (root, suffix, false)))
            .ok_or_else(bad)?;
    let quality = match (suffix, roman_minor) {
        ("", true) => "m",
        ("7", true) => "m7",
        ("9", true) => "m9",
        ("11", true) => "m11",
        ("minor" | "min" | "-", _) => "m",
        ("min7" | "-7", _) => "m7",
        ("M7" | "Δ7", _) => "maj7",
        ("o" | "°", _) => "dim",
        ("ø" | "ø7", _) => "m7b5",
        ("+", _) => "aug",
        ("sus", _) => "sus4",
        _ => suffix,
    };
    let intervals = if let Some(shape) = quality
        .strip_prefix('[')
        .and_then(|shape| shape.strip_suffix(']'))
    {
        let pitches = shape
            .split('+')
            .map(str::parse::<u8>)
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|_| bad())?;
        if pitches.is_empty()
            || pitches.len() > 12
            || pitches.iter().any(|&pitch| pitch > 36)
            || pitches.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(bad().into());
        }
        pitches
    } else {
        QUALITIES
            .iter()
            .find(|(name, _)| *name == quality)
            .ok_or_else(bad)?
            .1
            .to_vec()
    };
    let bass = match inversion.filter(|_| applied.is_none()) {
        Some(bass) => note_name(bass)
            .filter(|(_, tail)| tail.is_empty())
            .map(|(root, _)| root)
            .ok_or_else(bad)?,
        None => root,
    };
    Ok(Chord {
        root,
        bass,
        intervals,
        beats,
    })
}

fn track(song: &mut Song, name: &str, program: Option<u8>) -> usize {
    song.add_track();
    let index = song.tracks.len() - 1;
    let lane = &mut song.tracks[index];
    lane.rename(name);
    if let Some(program) = program {
        lane.set_setting(None, program);
    } else {
        lane.set_channel(9);
    }
    index
}

fn hit(track: &mut Track, start: Tick, limit: Tick, length: Tick, key: u8, velocity: u8) {
    if start < limit {
        track.add_note(start, limit.min(start + length.max(1)), key, velocity);
    }
}

fn generate(style: &Style, key: &str, chords: &str, bpm: &str, repeats: &str) -> Result<Song> {
    let (tonic, mode) = note_name(key.trim())
        .filter(|(_, mode)| matches!(*mode, "" | "m"))
        .ok_or("Enter a key such as C, F# or Am.")?;
    let bpm = bpm
        .trim()
        .parse::<f64>()
        .map_err(|_| "Enter a numeric tempo.")?;
    let repeats = repeats
        .trim()
        .parse::<usize>()
        .map_err(|_| "Enter a whole number of repeats.")?;
    if !(30.0..=300.0).contains(&bpm) || !(1..=16).contains(&repeats) {
        return Err("Use a tempo from 30 to 300 BPM and 1 to 16 repeats.".into());
    }
    let chords = chords
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '|'))
        .filter(|token| !token.is_empty())
        .map(|token| parse_chord(token, tonic, mode == "m", style.meter))
        .collect::<Result<Vec<_>>>()?;
    let total_beats = chords
        .iter()
        .map(|chord| usize::from(chord.beats))
        .sum::<usize>()
        * repeats;
    if chords.is_empty() || total_beats > 2048 {
        return Err("Enter a progression of 1 to 2048 total beats including repeats.".into());
    }
    let mut song = Song::new();
    song.tracks[0].rename("Tempo and meter");
    song.set_tempo(bpm);
    song.set_meter(style.meter);
    let relative_major = (tonic + if mode == "m" { 3 } else { 0 }) % 12;
    if let Some(signature) = (-7_i8..=7)
        .filter(|&n| (7 * i16::from(n)).rem_euclid(12) == i16::from(relative_major))
        .min_by_key(|n| n.abs())
    {
        song.set_key(0, (signature, mode == "m"));
    }
    let drums = track(&mut song, "Drums", None);
    let bass = track(&mut song, "Bass", Some(style.bass_program));
    let pad = track(&mut song, "Pad", Some(style.pad_program));
    let arp = track(&mut song, "Arpeggio", Some(style.arp_program));
    let comp = track(&mut song, "Chord accompaniment", Some(style.comp_program));
    let step = Tick::from(song.ppq) / 4;
    let steps_per_bar = usize::from(style.meter) * 4;
    let time = |n: usize| {
        step * n as Tick
            + if n.is_multiple_of(2) {
                0
            } else {
                step * Tick::from(style.swing) / 100
            }
    };
    let limit = total_beats as Tick * 4 * step;
    song.tracks[0].set_end(limit);
    for n in 0..total_beats * 4 {
        let phase = n % steps_per_bar;
        for (mask, key, velocity) in [
            (style.kick, 36, 104),
            (style.snare, 38, 96),
            (style.hats, 42, 66),
        ] {
            if mask & (1 << phase) != 0 {
                hit(
                    &mut song.tracks[drums],
                    time(n),
                    limit,
                    step / 2,
                    key,
                    velocity + if phase == 0 { 8 } else { 0 },
                );
            }
        }
    }
    let mut first_step = 0;
    for chord in chords.iter().cycle().take(chords.len() * repeats) {
        let end_step = first_step + usize::from(chord.beats) * 4;
        let start = time(first_step);
        let end = time(end_step);
        for &tone in &chord.intervals {
            hit(
                &mut song.tracks[pad],
                start,
                end,
                end - start,
                48 + chord.root + tone,
                62,
            );
        }
        for n in first_step..end_step {
            let local = n - first_step;
            let phase = (n % steps_per_bar) as u8;
            let on = time(n);
            if local == 0 || style.bass_steps.contains(&phase) {
                let root = if local == 0 || phase < 8 {
                    chord.bass
                } else {
                    (chord.root + chord.intervals.get(2).copied().unwrap_or(0)) % 12
                };
                hit(
                    &mut song.tracks[bass],
                    on,
                    time(n + 1).min(end),
                    step * 4 / 5,
                    36 + root,
                    94,
                );
            }
            if local.is_multiple_of(usize::from(style.arp_step)) {
                let tone =
                    chord.intervals[(local / usize::from(style.arp_step)) % chord.intervals.len()];
                hit(
                    &mut song.tracks[arp],
                    on,
                    end,
                    step * Tick::from(style.arp_step) * 3 / 4,
                    60 + chord.root + tone,
                    75,
                );
            }
            if style.comp_steps.contains(&phase) {
                for &tone in &chord.intervals {
                    hit(
                        &mut song.tracks[comp],
                        on,
                        end,
                        step * 3 / 4,
                        60 + chord.root + tone,
                        79,
                    );
                }
            }
        }
        first_step = end_step;
    }
    Ok(song)
}

pub fn show() -> Option<Song> {
    const LEFT: i32 = 145;
    let mut window = Window::new(0, 0, 570, 315, "New Song from Progression");
    window.make_modal(true);
    let mut style = Choice::new(LEFT, 20, 390, 28, "Genre");
    let mut preset = Choice::new(LEFT, 58, 390, 28, "Progression");
    for genre in STYLES {
        style.add_choice(genre.name);
    }
    for (name, _) in PROGRESSIONS {
        preset.add_choice(name);
    }
    let mut chords = Input::new(LEFT, 96, 390, 28, "Chord sequence");
    let mut key = Input::new(LEFT, 134, 105, 28, "Key");
    let mut tempo = Input::new(LEFT, 172, 105, 28, "BPM");
    let mut repeats = Input::new(LEFT, 210, 105, 28, "Repeats");
    let mut hint = Frame::new(
        24,
        245,
        522,
        22,
        "Examples: I V vi IV  •  Dm7 G7 Cmaj7:8  •  C/E F G7 C",
    );
    hint.set_label_size(13);
    style.set_value(0);
    preset.set_value(STYLES[0].progression as i32);
    chords.set_value(PROGRESSIONS[STYLES[0].progression].1);
    tempo.set_value(&STYLES[0].tempo.to_string());
    key.set_value("C");
    repeats.set_value("2");
    let (mut genre_preset, mut genre_chords, mut genre_tempo) =
        (preset.clone(), chords.clone(), tempo.clone());
    style.set_callback(move |choice| {
        let Some(genre) = STYLES.get(choice.value() as usize) else {
            return;
        };
        genre_preset.set_value(genre.progression as i32);
        genre_chords.set_value(PROGRESSIONS[genre.progression].1);
        genre_tempo.set_value(&genre.tempo.to_string());
    });
    let mut preset_chords = chords.clone();
    preset.set_callback(move |choice| {
        if let Some((_, sequence)) = PROGRESSIONS.get(choice.value() as usize) {
            preset_chords.set_value(sequence);
        }
    });
    let mut cancel = Button::new(337, 275, 90, 28, "Cancel");
    let mut create = Button::new(442, 275, 93, 28, "Create");
    let mut cancel_window = window.clone();
    cancel.set_callback(move |_| cancel_window.hide());
    let result = Rc::new(RefCell::new(None));
    let created = Rc::clone(&result);
    let mut create_window = window.clone();
    create.set_callback(move |_| {
        let Some(genre) = STYLES.get(style.value() as usize) else {
            dialog::alert_default("Choose a genre.");
            return;
        };
        match generate(
            genre,
            &key.value(),
            &chords.value(),
            &tempo.value(),
            &repeats.value(),
        ) {
            Ok(song) => {
                *created.borrow_mut() = Some(song);
                create_window.hide();
            }
            Err(error) => dialog::alert_default(&error.to_string()),
        }
    });
    window.end();
    window.show();
    while window.shown() && app::wait() {}
    // Free the modal and its widgets; each New Song used to leak one window.
    Window::delete(window);
    result.take()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_spelled_roman_and_inverted_chords() {
        let jazz = parse_chord("iim7b5:2", 9, true, 4).unwrap();
        assert_eq!(
            (jazz.root, jazz.beats, jazz.intervals.as_slice()),
            (11, 2, &[0, 3, 6, 10][..])
        );
        let inverted = parse_chord("F#maj9/A#", 0, false, 3).unwrap();
        assert_eq!((inverted.root, inverted.bass, inverted.beats), (6, 10, 3));
        assert_eq!(parse_chord("V7/V", 0, false, 4).unwrap().root, 2);
        assert_eq!(
            parse_chord("C[0+2+7+13]/E", 0, false, 4).unwrap().intervals,
            [0, 2, 7, 13]
        );
        assert!(parse_chord("Dm7:0", 0, false, 4).is_err());
    }

    #[test]
    fn every_genre_and_preset_produces_editable_tracks() {
        for style in STYLES {
            for &(_, progression) in PROGRESSIONS.iter().filter(|(_, value)| !value.is_empty()) {
                let song = generate(style, "C", progression, "120", "1").unwrap();
                assert_eq!(song.tracks.len(), 6);
                assert_eq!(song.tracks[1].channel, 9);
                assert!(song.tracks[1..]
                    .iter()
                    .all(|track| !track.notes().is_empty()));
                assert!(Song::decode(&song.encode().unwrap()).is_ok());
            }
        }
    }
}
