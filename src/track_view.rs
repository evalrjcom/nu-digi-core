use super::*;

pub(super) const GUTTER: i32 = 561;
const LANE: i32 = 29;

const OFFSETS: [i32; 11] = [0, 29, 149, 181, 228, 271, 312, 350, 369, 388, GUTTER];
pub(super) const HEADERS: [&str; 10] = [
    "#",
    "Name",
    "Ch",
    "Prog",
    "Bank",
    "Vol",
    "Pan",
    "M",
    "S",
    "Instrument",
];
pub(super) fn values(i: usize, t: &song::Track) -> [String; 10] {
    let mut labels = [
        (i + 1).to_string(),
        t.name(),
        (t.channel + 1).to_string(),
        t.setting(None).to_string(),
        t.setting(Some(0)).to_string(),
        t.setting(Some(7)).to_string(),
        t.setting(Some(10)).to_string(),
        if t.mute { "M" } else { "·" }.into(),
        if t.solo { "S" } else { "·" }.into(),
        gm::instrument(t).into(),
    ];
    if t.is_audio() {
        labels[2..=4].fill("—".into());
    }
    labels
}
fn cells(x: i32, y: i32, labels: impl IntoIterator<Item = impl AsRef<str>>) {
    for (i, label) in labels.into_iter().enumerate() {
        draw::draw_text2(
            label.as_ref(),
            x + OFFSETS[i] + 2,
            y,
            OFFSETS[i + 1] - OFFSETS[i] - 2,
            LANE,
            Align::Inside | Align::Left | Align::Clip,
        );
    }
}

pub(super) fn visible_rows(frame: &Frame) -> usize {
    ((frame.h() - RULER) / LANE).max(1) as usize
}
fn first_lane(frame: &Frame, model: &Model) -> usize {
    model
        .track_scroll
        .min(model.song.tracks.len().saturating_sub(visible_rows(frame)))
}

pub(super) fn seek_ruler(
    f: &Frame,
    m: &Model,
    e: Event,
    gutter: i32,
    tx: app::Sender<Action>,
) -> bool {
    let x = app::event_x() - f.x() - gutter;
    if e == Event::Push
        && app::event_mouse_button() == MouseButton::Left
        && (0..RULER).contains(&(app::event_y() - f.y()))
        && (0..f.w() - gutter).contains(&x)
    {
        let beat = m.view_beat + x as u64 * BEATS / (f.w() - gutter) as u64;
        tx.send(Action::Seek(beat * u64::from(m.song.ppq)));
        return true;
    }
    false
}
#[derive(Clone, Copy)]
pub(super) enum Snap {
    Off,
    Beat,
    Bar,
}

pub(super) struct WaveDrag {
    track: usize,
    clip: usize,
    anchor: Tick,
    start: Tick,
}

type WavePreview = (usize, usize, Tick);

fn pointer_tick(frame: &Frame, model: &Model, x: i32) -> Tick {
    let ppq = i128::from(model.song.ppq);
    (i128::from(model.view_beat) * ppq
        + i128::from(x - GUTTER) * i128::from(BEATS) * ppq
            / i128::from((frame.w() - GUTTER).max(1)))
    .clamp(0, i128::from(i64::MAX)) as Tick
}

pub(super) fn handle(
    frame: &mut Frame,
    model: &Model,
    event: Event,
    tx: app::Sender<Action>,
    drag: &mut Option<WaveDrag>,
    preview: &std::cell::Cell<Option<WavePreview>>,
) -> bool {
    if event == Event::Push {
        *drag = None;
        preview.set(None);
    }
    if let Some(active) = drag.as_ref() {
        if event == Event::Drag {
            let cursor = pointer_tick(frame, model, app::event_x() - frame.x());
            let destination = (i128::from(active.start) + i128::from(cursor)
                - i128::from(active.anchor))
            .clamp(0, i128::from(i64::MAX)) as Tick;
            let destination = match model.wave_snap {
                Snap::Off => destination,
                Snap::Beat => model.song.snap_audio(destination, false),
                Snap::Bar => model.song.snap_audio(destination, true),
            };
            preview.set(Some((active.track, active.clip, destination)));
            frame.redraw();
            return true;
        }
        if event == Event::Released {
            *drag = None;
            if let Some((track, clip, start)) = preview.take() {
                tx.send(Action::MoveWave(track, clip, Some(start)));
                frame.redraw();
            }
            return true;
        }
    }
    if seek_ruler(frame, model, event, GUTTER, tx) {
        return true;
    }
    match event {
        Event::Focus | Event::Unfocus => true,
        Event::KeyDown
            if (2..=6).contains(&model.column)
                && matches!(app::event_key(), Key::Up | Key::Down) =>
        {
            tx.send(Action::Step(
                model.track,
                model.column,
                if app::event_key() == Key::Up { 1 } else { -1 },
            ));
            true
        }
        Event::MouseWheel => {
            let first = first_lane(frame, model)
                .saturating_add_signed(app::event_dy_value() as isize)
                .min(model.song.tracks.len().saturating_sub(visible_rows(frame)));
            tx.send(Action::ScrollTracks(first));
            true
        }
        Event::Push
            if matches!(
                app::event_mouse_button(),
                MouseButton::Left | MouseButton::Right
            ) =>
        {
            let _ = frame.clone().take_focus();
            let y = app::event_y() - frame.y() - RULER;
            if y >= 0 {
                let index = first_lane(frame, model) + (y / LANE) as usize;
                if index < model.song.tracks.len() {
                    let x = app::event_x() - frame.x();
                    let track = &model.song.tracks[index];
                    let right_click = app::event_mouse_button() == MouseButton::Right;
                    if track.is_audio() && x >= GUTTER {
                        let clock = model.song.tempo_clock();
                        let tick = pointer_tick(frame, model, x);
                        if let Some(clip) = track
                            .clips
                            .iter()
                            .rposition(|clip| clip.start <= tick && tick < clip_end(clip, &clock))
                        {
                            if right_click {
                                tx.send(Action::DeleteWave(index, clip));
                            } else if app::event_clicks() {
                                tx.send(Action::MoveWave(index, clip, None));
                            } else {
                                *drag = Some(WaveDrag {
                                    track: index,
                                    clip,
                                    anchor: tick,
                                    start: track.clips[clip].start,
                                });
                                tx.send(Action::Lane(index, false));
                            }
                            return true;
                        }
                    }
                    if right_click {
                        return false;
                    }
                    let col = OFFSETS
                        .partition_point(|&offset| offset <= x)
                        .saturating_sub(1);
                    if (2..=6).contains(&col) && x >= OFFSETS[col + 1] - 12 {
                        tx.send(Action::Step(
                            index,
                            col,
                            if y % LANE < LANE / 2 { 1 } else { -1 },
                        ));
                    } else if col == 3
                        || (7..=8).contains(&col)
                        || ((1..=6).contains(&col) && app::event_clicks())
                    {
                        tx.send(Action::Cell(index, col));
                    } else {
                        if (2..=6).contains(&col) {
                            tx.send(Action::FocusCell(index, col));
                        } else {
                            tx.send(Action::Lane(index, app::event_clicks() && x >= GUTTER));
                        }
                    }
                }
            }
            true
        }
        _ => false,
    }
}

fn clip_end(clip: &wave::Clip, clock: &dyn Fn(u64) -> Tick) -> Tick {
    let start = tick_time(clock, clip.start, u64::MAX);
    clock(start.saturating_add(clip.length())).saturating_add(1)
}

pub(super) fn draw_tracks(frame: &Frame, model: &Model, preview: Option<WavePreview>) {
    let (x, y, w, h) = (frame.x(), frame.y(), frame.w(), frame.h());
    let left = x + GUTTER;
    let width = w - GUTTER;
    let ppq = u64::from(model.song.ppq);
    let start = model.view_beat * ppq;
    let span = BEATS * ppq;
    let end = start + span;
    let pos = |tick: Tick| left + ((tick - start) * width as u64 / span) as i32;
    draw::push_clip(x, y, w, h);
    draw::draw_rect_fill(x, y, w, h, PANEL);
    draw::set_font(Font::Helvetica, 12);
    draw::set_draw_color(SUBTLE);
    cells(x, y + CHORD_BAND, HEADERS);
    let first = first_lane(frame, model);
    let visible = ((h - RULER + LANE - 1) / LANE) as usize;
    let has_audio = model.song.tracks.iter().any(song::Track::is_audio);
    let clock = has_audio.then(|| model.song.tempo_clock());
    let solo = model.song.tracks.iter().any(|track| track.solo);
    for (row, track) in model
        .song
        .tracks
        .iter()
        .skip(first)
        .take(visible)
        .enumerate()
    {
        let index = first + row;
        let top = y + RULER + row as i32 * LANE;
        let fill = if index == model.track {
            Color::from_rgb(42, 56, 74)
        } else if row % 2 == 0 {
            BG
        } else {
            PANEL
        };
        draw::draw_rect_fill(x, top, w, LANE - 1, fill);
        draw::set_draw_color(TEXT);
        let colors = [
            ACCENT,
            Color::from_rgb(125, 169, 247),
            Color::from_rgb(203, 152, 230),
            Color::from_rgb(242, 177, 107),
        ];
        let color = colors[index % colors.len()];
        draw::draw_rect_fill(x, top, 3, LANE - 1, color);
        draw::set_draw_color(TEXT);
        let mut labels = values(index, track);
        labels[9] = gm::resolved(track, model.font.as_deref()).into();
        cells(x, top, labels);
        let arrows = if track.is_audio() {
            &OFFSETS[6..=7]
        } else {
            &OFFSETS[3..=7]
        };
        for right in arrows {
            let cx = x + right - 6;
            draw::draw_polygon(cx - 3, top + 9, cx + 3, top + 9, cx, top + 5);
            draw::draw_polygon(cx - 3, top + 15, cx + 3, top + 15, cx, top + 19);
        }
        let ink = if track.mute || (solo && !track.solo) {
            SUBTLE
        } else {
            color
        };
        if let Some(clock) = &clock {
            for (clip_index, source) in track.clips.iter().enumerate() {
                let mut clip = source.clone();
                if let Some((_, _, tick)) =
                    preview.filter(|&(row, item, _)| row == index && item == clip_index)
                {
                    clip.start = tick;
                }
                let stop = clip_end(&clip, clock);
                if clip.start >= end || stop <= start {
                    continue;
                }
                let a = pos(clip.start.max(start));
                let b = pos(stop.min(end)).max(a + 1);
                draw::draw_rect_fill(a, top + 3, b - a, LANE - 6, fill);
                draw::set_draw_color(ink);
                draw::draw_rect(a, top + 3, b - a, LANE - 6);
                let begin = clip.start.max(start) - clip.start;
                let visible = stop.min(end) - clip.start - begin;
                for x in a..b {
                    let tick = begin + visible * (x - a) as u64 / (b - a) as u64;
                    let frame = u128::from(tick) * u128::from(clip.edit.last - clip.edit.first)
                        / u128::from(stop - clip.start);
                    let peak_index = (u128::from(clip.edit.first) + frame) as usize / 256;
                    let peak = clip.wave.peaks[peak_index.min(clip.wave.peaks.len() - 1)];
                    let height = (peak * 10.).ceil() as i32;
                    draw::draw_line(x, top + LANE / 2 - height, x, top + LANE / 2 + height);
                }
            }
        }
        for note in &model.lanes[index] {
            let stop = note.end.max(note.start + 1);
            if note.start >= end || stop <= start {
                continue;
            }
            let a = pos(note.start.max(start));
            let b = pos(stop.min(end));
            let height = i32::from(127 - note.key) * (LANE - 10) / 127;
            draw::draw_rect_fill(a, top + 3 + height, (b - a).max(2), 4, ink);
        }
    }
    for beat in 0..BEATS {
        let line = pos(start + beat * ppq);
        draw::set_draw_color(Color::from_rgb(63, 78, 98));
        draw::draw_line(line, y + RULER, line, y + h - 1);
        draw::set_draw_color(TEXT);
        draw::draw_text2(
            &(model.view_beat + beat + 1).to_string(),
            line + 3,
            y + CHORD_BAND,
            55,
            RULER - CHORD_BAND,
            Align::Inside | Align::Left,
        );
    }
    // FEATURE: punch range, as red edges joined by a band in the ruler.
    if let Some((punch_in, punch_out)) = model.punch {
        if punch_in < end && punch_out > start {
            let a = pos(punch_in.max(start));
            let b = pos(punch_out.min(end));
            let red = Color::from_rgb(220, 70, 70);
            draw::draw_rect_fill(a, y + RULER - 4, (b - a).max(1), 3, red);
            draw::set_draw_color(red);
            for (tick, x) in [(punch_in, a), (punch_out, b)] {
                if (start..end).contains(&tick) {
                    draw::draw_line(x, y + RULER - 4, x, y + h - 1);
                }
            }
        }
    }
    harmony::draw_ruler(frame, model, GUTTER);
    draw::pop_clip();
}

pub(super) fn draw_playhead(frame: &Frame, model: &Model, gutter: i32) {
    let ppq = u64::from(model.song.ppq);
    let start = model.view_beat * ppq;
    let span = BEATS * ppq;
    if !(start..start + span).contains(&model.playhead) {
        return;
    }
    let width = frame.w() - gutter;
    let x = frame.x() + gutter + ((model.playhead - start) * width as u64 / span) as i32;
    let y = frame.y();
    draw::push_clip(frame.x() + gutter, y, width, frame.h());
    let color = Color::from_rgb(255, 192, 90);
    draw::draw_rect_fill(x, y + RULER - 7, 2, frame.h() - RULER + 7, color);
    draw::set_draw_color(color);
    draw::draw_polygon(
        x - 4,
        y + RULER - 10,
        x + 5,
        y + RULER - 10,
        x,
        y + RULER - 4,
    );
    draw::pop_clip();
}
