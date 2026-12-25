//! UI/UX: one flat, rounded dark style for both editions, plus the Help windows.

use crate::{ACCENT, BG, PANEL, SUBTLE, TEXT};
use fltk::{
    app, draw,
    enums::{Color, FrameType},
    misc::Tooltip,
    prelude::*,
    window::Window,
};

const EDGE: Color = Color::from_rgb(62, 75, 101);
/// Fill of a latched toggle (Loop, Metronome) so "on" reads at a glance.
pub const ACTIVE: Color = Color::from_rgb(33, 112, 99);

fn face(x: i32, y: i32, w: i32, h: i32, fill: Color) {
    let radius = 5.min(w / 2).min(h / 2);
    draw::set_draw_color(fill);
    draw::draw_rounded_rectf(x, y, w, h, radius);
    draw::set_draw_color(EDGE);
    draw::draw_rounded_rect(x, y, w, h, radius);
}

fn raised(x: i32, y: i32, w: i32, h: i32, color: Color) {
    face(x, y, w, h, Color::color_average(color, Color::White, 0.93));
}

fn sunken(x: i32, y: i32, w: i32, h: i32, color: Color) {
    face(x, y, w, h, color);
}

/// Replaces the glossy stock frames. Call once, before any widget is drawn.
pub fn apply() {
    app::set_scheme(app::Scheme::Base);
    app::background(36, 44, 60);
    app::background2(25, 32, 47);
    app::foreground(229, 236, 246);
    app::set_color(Color::Selection, 46, 128, 113);
    for frame in [FrameType::UpBox, FrameType::ThinUpBox] {
        app::set_frame_type_cb(frame, raised, 2, 2, 4, 4);
    }
    for frame in [FrameType::DownBox, FrameType::ThinDownBox] {
        app::set_frame_type_cb(frame, sunken, 2, 2, 4, 4);
    }
    Tooltip::set_color(PANEL);
    Tooltip::set_text_color(TEXT);
    Tooltip::set_font_size(13);
    Tooltip::set_delay(0.5);
}

const SHORTCUTS: &[(&str, &str)] = &[
    ("Space", "Play / pause"),
    ("Ctrl+Left / Right", "Seek backward / forward 5 seconds"),
    ("Double-click Stop", "Return to the beginning"),
    ("Ctrl+R", "Record into the selected track"),
    ("Ctrl+N / O / S", "New, open, save project"),
    ("Ctrl+Z / Y", "Undo / redo"),
    ("Ctrl+A / C / X / V", "Select all, copy, cut, paste notes"),
    ("Ctrl+D", "Duplicate the selected notes"),
    ("Delete", "Delete the selected notes"),
    ("Esc", "Discard a chord or motif preview"),
    ("Ctrl+K", "Virtual piano"),
    ("Ctrl+Q", "Quit"),
    ("F1", "This list"),
    ("Double-click a note", "Edit its values"),
    ("Right-click a note", "Erase it"),
    ("Shift / Ctrl + click", "Extend the selection"),
    ("Drag a note edge", "Resize"),
    ("Mouse wheel", "Scroll the piano roll pitch"),
];

/// Non-modal reference of keyboard and mouse controls, built on first use.
pub fn shortcuts_window() -> Window {
    let mut window = Window::default()
        .with_size(470, 414)
        .with_label("Keyboard & mouse shortcuts");
    window.set_color(BG);
    let mut list = fltk::browser::Browser::new(12, 12, 446, 390, None);
    list.set_color(PANEL);
    list.set_text_size(14);
    list.set_column_char('\t');
    list.set_column_widths(&[190]);
    for (keys, action) in SHORTCUTS {
        list.add(&format!("{keys}\t{action}"));
    }
    window.resizable(&list);
    window.end();
    window
}

/// Text of the About box.
pub fn about() -> String {
    let edition = crate::edition::current();
    format!(
        "{} {}\nMIDI composing and audio studio.\n\nPress F1 for keyboard shortcuts.",
        edition.name, edition.version
    )
}

/// Piano-key strip at the right of the roll's gutter, with note names beside it.
/// Names are drawn for every row when they fit, else only for C and chord tones.
pub fn draw_keys(x: i32, top: i32, gutter: i32, height: i32, key: u8, in_chord: bool) {
    const NAMES: [&str; 12] = [
        "C", "C♯", "D", "D♯", "E", "F", "F♯", "G", "G♯", "A", "A♯", "B",
    ];
    let black = matches!(key % 12, 1 | 3 | 6 | 8 | 10);
    let strip = (gutter - 24).clamp(12, 46);
    let left = x + gutter - strip;
    draw::draw_rect_fill(x, top, gutter - strip, height, PANEL);
    let ivory = Color::from_rgb(214, 221, 232);
    draw::draw_rect_fill(left, top, strip, height, ivory);
    if black {
        draw::draw_rect_fill(left, top, strip * 3 / 5, height, BG);
    }
    if key.is_multiple_of(12) || key % 12 == 5 {
        // The only two places where white keys touch without a black key between.
        draw::set_draw_color(EDGE);
        draw::draw_line(left, top + height - 1, x + gutter, top + height - 1);
    }
    if height >= 13 || key.is_multiple_of(12) || in_chord {
        draw::set_font(fltk::enums::Font::Helvetica, height.clamp(9, 12));
        draw::set_draw_color(if in_chord { ACCENT } else { SUBTLE });
        draw::draw_text2(
            &format!(
                "{}{}",
                NAMES[usize::from(key % 12)],
                i32::from(key / 12) - 1
            ),
            x,
            top,
            gutter - strip - 4,
            height,
            fltk::enums::Align::Inside | fltk::enums::Align::Right,
        );
        draw::set_font(fltk::enums::Font::Helvetica, 12);
    }
}
