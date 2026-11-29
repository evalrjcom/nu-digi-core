use super::*;

const STRIP: i32 = 132;
const CONTROL: Color = Color::from_rgb(54, 68, 86);

pub(super) fn visible_strips(f: &Frame) -> usize {
    (f.w() / STRIP - 1).max(1) as usize
}
fn page(f: &Frame, m: &Model) -> (usize, usize) {
    let count = visible_strips(f);
    (
        m.mixer_scroll
            .min(m.song.tracks.len().saturating_sub(count)),
        count,
    )
}

fn label(x: i32, y: i32, w: i32, h: i32, text: &str, color: Color) {
    draw::set_draw_color(color);
    draw::draw_text2(
        text,
        x,
        y,
        w,
        h,
        Align::Inside | Align::Center | Align::Clip,
    );
}

fn draw_eq(x: i32, y: i32, bus: &crate::bus::Bus) {
    let [bass, treble, _, _] = bus.get();
    for (row, (name, v)) in [("Bass", bass), ("Treble", treble)].into_iter().enumerate() {
        let top = y + 105 + row as i32 * 28;
        label(
            x + 2,
            top,
            112,
            18,
            &format!("{name} {:+} dB", v as i16 - 12),
            SUBTLE,
        );
        draw::draw_rect_fill(x + 12, top + 20, 92, 2, CONTROL);
        draw::draw_rect_fill(x + 10 + i32::from(v) * 92 / 24, top + 17, 5, 8, ACCENT);
    }
}

const SEGMENTS: i32 = 15;
const AMBER_SEGMENTS: i32 = 3;
const GREEN: Color = Color::from_rgb(70, 230, 151);
const AMBER: Color = Color::from_rgb(255, 207, 86);
const RED: Color = Color::from_rgb(252, 79, 93);
const GREEN_OFF: Color = Color::from_rgb(26, 57, 53);
const AMBER_OFF: Color = Color::from_rgb(67, 54, 34);
const RED_OFF: Color = Color::from_rgb(63, 34, 46);

fn lit_segments(peak: f32) -> i32 {
    let db = 20. * peak.max(0.001).log10();
    (((db + 60.) / 60.).clamp(0., 1.) * SEGMENTS as f32).ceil() as i32
}

fn led_meter(x: i32, top: i32, bottom: i32, meter: crate::bus::Meter) {
    let x = x + 87;
    draw::draw_rect_fill(x, top, 34, 15, if meter.clipping { RED } else { RED_OFF });
    label(
        x,
        top,
        34,
        15,
        "CLIP",
        if meter.clipping { BG } else { SUBTLE },
    );
    let first = top + 18;
    let height = bottom - first;
    let lit = lit_segments(meter.peak);
    for segment in 0..SEGMENTS {
        let color = match (segment < lit, segment >= SEGMENTS - AMBER_SEGMENTS) {
            (true, false) => GREEN,
            (true, true) => AMBER,
            (false, false) => GREEN_OFF,
            (false, true) => AMBER_OFF,
        };
        let start = bottom - (segment + 1) * height / SEGMENTS;
        let end = bottom - segment * height / SEGMENTS;
        draw::draw_rect_fill(x + 4, start, 26, (end - start - 2).max(1), color);
    }
}

pub(super) fn paint(f: &Frame, m: &Model) {
    draw::push_clip(f.x(), f.y(), f.w(), f.h());
    draw::draw_rect_fill(f.x(), f.y(), f.w(), f.h(), BG);
    draw::set_font(Font::Helvetica, 13);
    let (first, count) = page(f, m);
    let bottom = f.y() + f.h() - 60;
    let playing = m.playback.as_ref().is_some_and(|p| {
        p.is_software()
            && !p.progress.paused.load(Ordering::Relaxed)
            && !p.progress.done.load(Ordering::Relaxed)
    });
    let meter = |bus: &crate::bus::Bus| {
        if playing {
            bus.meter()
        } else {
            crate::bus::Meter::default()
        }
    };
    for (n, t) in m.song.tracks.iter().enumerate().skip(first).take(count) {
        let x = f.x() + ((n - first) as i32) * STRIP;
        let y = f.y();
        let w = STRIP - 4;
        draw::draw_rect_fill(x, y, w, f.h(), PANEL);
        if n == m.track {
            draw::draw_rect_fill(x, y, w, 3, ACCENT);
        }
        label(
            x,
            y + 7,
            w,
            23,
            &format!("{:02}  {}", n + 1, t.name()),
            TEXT,
        );
        let channel = if t.is_audio() {
            "Audio".to_string()
        } else {
            format!("Ch {}   Pgm {}", t.channel + 1, t.setting(None))
        };
        label(x, y + 27, w, 17, &channel, SUBTLE);
        draw::set_font(Font::Helvetica, 11);
        label(x, y + 43, w, 16, gm::resolved(t, m.font.as_deref()), TEXT);
        draw::set_font(Font::Helvetica, 13);
        let pan = i32::from(t.setting(Some(10)));
        label(x, y + 60, w, 21, &format!("Pan {pan}"), TEXT);
        draw::draw_rect_fill(x + 12, y + 87, 92, 3, CONTROL);
        draw::draw_rect_fill(x + 10 + pan * 92 / 127, y + 80, 5, 16, ACCENT);
        let volume = i32::from(t.setting(Some(7)));
        draw_eq(x, y, &t.bus);
        led_meter(x, y + 265, bottom, meter(&t.bus));
        for (row, (name, amount)) in ["Reverb", "Chorus", "Delay"]
            .into_iter()
            .zip(t.bus.effects())
            .enumerate()
        {
            let top = y + 161 + row as i32 * 25;
            label(x, top, w, 17, &format!("{name} {amount}%"), SUBTLE);
            draw::draw_rect_fill(x + 12, top + 19, 92, 2, CONTROL);
            draw::draw_rect_fill(
                x + 10 + i32::from(amount) * 92 / 100,
                top + 16,
                5,
                8,
                ACCENT,
            );
        }
        label(x, y + 239, w, 24, &format!("Volume {volume}"), TEXT);
        let top = y + 265;
        let knob = bottom - volume * (bottom - top) / 127;
        draw::draw_rect_fill(x + 55, top, 6, bottom - top + 1, CONTROL);
        draw::draw_rect_fill(x + 55, knob, 6, bottom - knob + 1, ACCENT);
        draw::draw_rect_fill(x + 39, knob - 4, 38, 9, TEXT);
        for (offset, name, on) in [(5, "Mute", t.mute), (60, "Solo", t.solo)] {
            draw::draw_rect_fill(
                x + offset,
                bottom + 19,
                51,
                28,
                if on { ACCENT } else { CONTROL },
            );
            label(
                x + offset,
                bottom + 19,
                51,
                28,
                name,
                if on { BG } else { TEXT },
            );
        }
    }
    let x = f.x() + f.w() - STRIP;
    let y = f.y();
    draw::draw_rect_fill(x, y, STRIP - 4, f.h(), PANEL);
    label(x, y + 9, STRIP - 4, 26, "MASTER", ACCENT);
    label(x, y + 34, STRIP - 4, 20, "SoundFont", SUBTLE);
    draw_eq(x, y, &m.effects.1);
    led_meter(x, y + 265, bottom, meter(&m.effects.1));
    let gain = i32::from(m.effects.1.get()[2]);
    label(x, y + 239, STRIP - 4, 24, &format!("Gain {gain}%"), TEXT);
    let top = y + 265;
    let knob = bottom - gain * (bottom - top) / 127;
    draw::draw_rect_fill(x + 55, top, 6, bottom - top, CONTROL);
    draw::draw_rect_fill(x + 39, knob - 4, 38, 9, ACCENT);
    draw::pop_clip();
}

// Keep the original strip and control captured until the mouse is released.
pub(super) fn handle(
    f: &Frame,
    m: &Model,
    e: Event,
    tx: app::Sender<Action>,
    drag: &mut Option<(usize, usize, i32)>,
) -> bool {
    let (first, count) = page(f, m);
    let x = app::event_x() - f.x();
    let y = app::event_y() - f.y();
    let bottom = f.h() - 60;
    match e {
        Event::MouseWheel => {
            let index = first
                .saturating_add_signed(app::event_dy_value() as isize)
                .min(m.song.tracks.len().saturating_sub(count));
            tx.send(Action::ScrollMixer(index));
            return true;
        }
        Event::Released => {
            return drag.take().is_some();
        }
        Event::Push if app::event_mouse_button() == MouseButton::Left && x >= 0 => {
            let strip = x as usize / STRIP as usize;
            let master = x >= f.w() - STRIP;
            let i = if master { usize::MAX } else { first + strip };
            if !master && (strip >= count || i >= m.song.tracks.len()) {
                return false;
            }
            let local = x % STRIP;
            if !master
                && (bottom + 19..bottom + 47).contains(&y)
                && ((5..56).contains(&local) || (60..111).contains(&local))
            {
                tx.send(Action::Cell(i, if local < 56 { 7 } else { 8 }));
                return true;
            }
            let col = if (105..133).contains(&y) {
                8
            } else if (133..161).contains(&y) {
                9
            } else if !master && (161..236).contains(&y) {
                10 + ((y - 161) / 25) as usize
            } else if !master && (73..103).contains(&y) {
                6
            } else if (258..=bottom + 6).contains(&y) {
                5
            } else {
                if !master {
                    tx.send(Action::Lane(i, false));
                }
                return true;
            };
            // Preserve the strip origin if scrolling or resizing occurs during the gesture.
            let origin = if master {
                f.w() - STRIP
            } else {
                strip as i32 * STRIP
            };
            *drag = Some((i, col, origin));
        }
        Event::Drag if drag.is_some() => {}
        _ => return false,
    }
    if let Some((i, col, origin)) = *drag {
        let local = x - origin;
        if col >= 10 {
            tx.send(Action::TrackEffect(
                i,
                col - 10,
                (100 * (local - 12).clamp(0, 92) / 92) as u8,
            ));
            return true;
        }
        if col == 8 || col == 9 {
            tx.send(Action::BusValue(
                i,
                col,
                (24 * (local - 12).clamp(0, 92) / 92 - 12) as i16,
            ));
            return true;
        }
        let value = if col == 5 {
            127 * (bottom - y).clamp(0, bottom - 265) / (bottom - 265)
        } else {
            127 * (local - 12).clamp(0, 92) / 92
        };
        if i == usize::MAX {
            tx.send(Action::BusValue(i, col, value as i16));
        } else {
            tx.send(Action::MixerValue(i, col, value as u8));
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peak_scale_separates_silence_green_and_amber() {
        assert_eq!(lit_segments(0.), 0);
        assert!(lit_segments(0.1) <= SEGMENTS - AMBER_SEGMENTS);
        assert!(lit_segments(0.5) > SEGMENTS - AMBER_SEGMENTS);
        assert_eq!(lit_segments(1.), SEGMENTS);
    }
}
