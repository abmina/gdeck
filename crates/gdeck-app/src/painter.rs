//! Per-key lighting painter: a keyboard drawn from LED ids, click a key to
//! paint it with the brush color. Every change sends the full color map.
//!
//! LED ids on HID++ 0x8081 keyboards: the main keys are USB HID usage minus 3
//! (A = 1, Enter = 37, Esc = 38, F1 = 55, keypad 80-96), modifiers 104-111,
//! media keys 153-158, G-keys 180+, logo 210. Names follow Solaar's KEYCODES
//! table, corrected where it disagrees with the HID usage (69 is Pause).

use crate::worker::{Cmd, DeviceView};
use adw::prelude::*;
use gdeck_core::lighting::Rgb;
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

/// Mouse LED button size and gap in pixels.
const U: f64 = 27.0;
const GAP: f64 = 3.0;
/// Changes are sent this long after the last click, so fast painting coalesces.
const SEND_DELAY: Duration = Duration::from_millis(120);

/// One key: LED id, label, and its box in key units (x, y, width, height).
struct Key {
    id: u8,
    label: &'static str,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

/// Where the main block starts, right of the G1-G5 column.
const M: f64 = 1.3;
/// Rows: top strip, function row, then five main rows.
const TOP: f64 = 0.0;
const FN_ROW: f64 = 1.15;
const ROW1: f64 = 2.4;
/// Nav cluster and numpad, from the left of the main block.
const NAV: f64 = M + 15.3;
const PAD: f64 = M + 18.65;

/// Layout of the full-size G915 X, measured from a photo of the keyboard.
/// Keys without an LED (LIGHTSPEED, Bluetooth, game mode, volume roller) are left out.
/// Where each LED sits on the drawn G915 X layout: (id, center x, center y) in
/// key units (x grows to the right, y downward). For host-drawn animations.
pub fn led_positions() -> Vec<(u8, f64, f64)> {
    g915x_layout().iter().map(|k| (k.id, k.x + k.w / 2.0, k.y + k.h / 2.0)).collect()
}

fn g915x_layout() -> Vec<Key> {
    let mut keys = Vec::new();
    let mut k = |id, label, x, y, w, h| keys.push(Key { id, label, x, y, w, h });

    k(210, "Logo", 0.0, TOP, 1.0, 1.0);
    for (i, (id, label)) in [(185, "G6"), (186, "G7"), (187, "G8"), (188, "G9")].into_iter().enumerate() {
        k(id, label, M + 1.7 + i as f64, TOP, 1.0, 1.0);
    }
    k(153, "@sun", M + 9.2, TOP, 1.0, 1.0);

    k(38, "Esc", M, FN_ROW, 1.0, 1.0);
    let fkeys = ["F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12"];
    for (i, label) in fkeys.into_iter().enumerate() {
        let group_x = [1.6, 6.3, 10.95][i / 4];
        k(55 + i as u8, label, M + group_x + (i % 4) as f64, FN_ROW, 1.0, 1.0);
    }
    for (i, (id, label)) in [(67, "PrtSc"), (68, "Lock"), (69, "P/B")].into_iter().enumerate() {
        k(id, label, NAV + i as f64, FN_ROW, 1.0, 1.0);
    }
    for (i, (id, label)) in [(158, "@prev"), (155, "@play"), (157, "@next"), (156, "@mute")].into_iter().enumerate() {
        k(id, label, PAD + i as f64, FN_ROW, 1.0, 1.0);
    }

    for (i, label) in ["G1", "G2", "G3", "G4", "G5"].into_iter().enumerate() {
        k(180 + i as u8, label, 0.0, ROW1 + i as f64, 1.0, 1.0);
    }

    // Main block: (id, label, width) left to right.
    let main: [&[(u8, &'static str, f64)]; 5] = [
        &[
            (50, "`", 1.0), (27, "1", 1.0), (28, "2", 1.0), (29, "3", 1.0), (30, "4", 1.0), (31, "5", 1.0),
            (32, "6", 1.0), (33, "7", 1.0), (34, "8", 1.0), (35, "9", 1.0), (36, "0", 1.0), (42, "-", 1.0),
            (43, "=", 1.0), (39, "Bksp", 2.0),
        ],
        &[
            (40, "Tab", 1.5), (17, "Q", 1.0), (23, "W", 1.0), (5, "E", 1.0), (18, "R", 1.0), (20, "T", 1.0),
            (25, "Y", 1.0), (21, "U", 1.0), (9, "I", 1.0), (15, "O", 1.0), (16, "P", 1.0), (44, "[", 1.0),
            (45, "]", 1.0), (46, "\\", 1.5),
        ],
        &[
            (54, "Caps", 1.75), (1, "A", 1.0), (19, "S", 1.0), (4, "D", 1.0), (6, "F", 1.0), (7, "G", 1.0),
            (8, "H", 1.0), (10, "J", 1.0), (11, "K", 1.0), (12, "L", 1.0), (48, ";", 1.0), (49, "'", 1.0),
            (37, "Enter", 2.25),
        ],
        &[
            (105, "Shift", 2.25), (26, "Z", 1.0), (24, "X", 1.0), (3, "C", 1.0), (22, "V", 1.0), (2, "B", 1.0),
            (14, "N", 1.0), (13, "M", 1.0), (51, ",", 1.0), (52, ".", 1.0), (53, "/", 1.0), (109, "Shift", 2.75),
        ],
        &[
            (104, "Ctrl", 1.25), (107, "Win", 1.25), (106, "Alt", 1.25), (41, "", 6.25), (110, "Alt", 1.25),
            (111, "Fn", 1.25), (98, "Menu", 1.25), (108, "Ctrl", 1.25),
        ],
    ];
    for (r, row) in main.iter().enumerate() {
        let mut x = M;
        for &(id, label, w) in row.iter() {
            k(id, label, x, ROW1 + r as f64, w, 1.0);
            x += w;
        }
    }

    // Navigation cluster.
    for (i, (id, label)) in [(70, "Ins"), (71, "Home"), (72, "PgUp")].into_iter().enumerate() {
        k(id, label, NAV + i as f64, ROW1, 1.0, 1.0);
    }
    for (i, (id, label)) in [(73, "Del"), (74, "End"), (75, "PgDn")].into_iter().enumerate() {
        k(id, label, NAV + i as f64, ROW1 + 1.0, 1.0, 1.0);
    }
    k(79, "@up", NAV + 1.0, ROW1 + 3.0, 1.0, 1.0);
    for (i, (id, label)) in [(77, "@left"), (78, "@down"), (76, "@right")].into_iter().enumerate() {
        k(id, label, NAV + i as f64, ROW1 + 4.0, 1.0, 1.0);
    }

    // Numpad.
    let pad: [&[(u8, &'static str)]; 4] = [
        &[(80, "Num"), (81, "/"), (82, "*"), (83, "-")],
        &[(92, "7"), (93, "8"), (94, "9")],
        &[(89, "4"), (90, "5"), (91, "6")],
        &[(86, "1"), (87, "2"), (88, "3")],
    ];
    for (r, row) in pad.iter().enumerate() {
        for (i, &(id, label)) in row.iter().enumerate() {
            k(id, label, PAD + i as f64, ROW1 + r as f64, 1.0, 1.0);
        }
    }
    k(84, "+", PAD + 3.0, ROW1 + 1.0, 1.0, 2.0);
    k(85, "Ent", PAD + 3.0, ROW1 + 3.0, 1.0, 2.0);
    k(95, "0", PAD, ROW1 + 4.0, 2.0, 1.0);
    k(96, ".", PAD + 2.0, ROW1 + 4.0, 1.0, 1.0);
    keys
}

/// Quick colors next to the brush.
const SWATCHES: [Rgb; 8] = [
    [0x00, 0xE1, 0xFF],
    [0xFF, 0x2F, 0xD2],
    [0xFF, 0x00, 0x00],
    [0xFF, 0x80, 0x00],
    [0xFF, 0xE0, 0x00],
    [0x00, 0xFF, 0x40],
    [0xFF, 0xFF, 0xFF],
    [0x00, 0x00, 0x00],
];

thread_local! {
    /// What was painted per device, so it survives switching pages.
    static PAINTED: RefCell<HashMap<PathBuf, BTreeMap<u8, Rgb>>> = RefCell::default();
    /// One style sheet for the key colors of whichever device page is shown.
    static KEY_CSS: gtk::CssProvider = {
        let css = gtk::CssProvider::new();
        if let Some(display) = gtk::gdk::Display::default() {
            gtk::style_context_add_provider_for_display(&display, &css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1);
        }
        css
    };
}

struct State {
    node: PathBuf,
    cmd: mpsc::Sender<Cmd>,
    colors: RefCell<BTreeMap<u8, Rgb>>,
    brush: Cell<Rgb>,
    /// Key under the pointer on the drawn keyboard.
    hover: Cell<Option<u8>>,
    /// Redraws the drawn keyboard after a color change.
    redraw: RefCell<Option<gtk::DrawingArea>>,
    pending: RefCell<Option<glib::SourceId>>,
}

impl State {
    /// Paint one LED with the brush; returns whether anything changed.
    fn paint_key(self: &Rc<Self>, id: u8) {
        let c = self.brush.get();
        if self.colors.borrow_mut().insert(id, c) != Some(c) {
            self.changed();
        }
    }

    fn restyle(&self) {
        let mut css = String::new();
        for (id, c) in self.colors.borrow().iter() {
            css += &format!("#gdk{id} {{ background: {}; color: {}; }}\n", hex(*c), text_on(*c));
        }
        for (i, c) in SWATCHES.iter().enumerate() {
            css += &format!("#gdsw{i} {{ background: {}; }}\n", hex(*c));
        }
        KEY_CSS.with(|p| p.load_from_string(&css));
    }

    /// Remember the map and send it shortly, coalescing quick clicks.
    fn changed(self: &Rc<Self>) {
        self.restyle();
        if let Some(area) = self.redraw.borrow().as_ref() {
            area.queue_draw();
        }
        let map = self.colors.borrow().clone();
        PAINTED.with(|p| p.borrow_mut().insert(self.node.clone(), map));
        if let Some(id) = self.pending.take() {
            id.remove();
        }
        let s = self.clone();
        let id = glib::timeout_add_local_once(SEND_DELAY, move || {
            s.pending.take();
            let colors: Vec<_> = s.colors.borrow().iter().map(|(&id, &c)| (id, c)).collect();
            let _ = s.cmd.send(Cmd::PerKey { node: s.node.clone(), colors });
        });
        self.pending.replace(Some(id));
    }
}

fn hex(c: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

/// Black or white label, whichever reads better on `c`.
fn text_on(c: Rgb) -> &'static str {
    let luma = 0.299 * c[0] as f32 + 0.587 * c[1] as f32 + 0.114 * c[2] as f32;
    if luma > 140.0 { "#000000" } else { "#ffffff" }
}

fn to_rgb(c: &gtk::gdk::RGBA) -> Rgb {
    [(c.red() * 255.0).round() as u8, (c.green() * 255.0).round() as u8, (c.blue() * 255.0).round() as u8]
}

/// The "Per-key colors" section for a device with addressable LEDs.
pub fn group(cmd: mpsc::Sender<Cmd>, dev: &DeviceView) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("Per-key colors")
        .description("Click a key to paint it with the brush color. Switches the lighting to Static.")
        .build();

    let initial = PAINTED.with(|p| p.borrow().get(&dev.node).cloned()).unwrap_or_else(|| {
        dev.led_ids.iter().map(|&id| (id, SWATCHES[0])).collect()
    });
    let state = Rc::new(State {
        node: dev.node.clone(),
        cmd,
        colors: RefCell::new(initial),
        brush: Cell::new(SWATCHES[1]),
        hover: Cell::new(None),
        redraw: RefCell::default(),
        pending: RefCell::default(),
    });
    state.restyle();

    // Brush row: color button, quick colors, fill all.
    let dialog = gtk::ColorDialog::builder().with_alpha(false).build();
    let brush = gtk::ColorDialogButton::new(Some(dialog));
    let b = state.brush.get();
    brush.set_rgba(&gtk::gdk::RGBA::new(b[0] as f32 / 255.0, b[1] as f32 / 255.0, b[2] as f32 / 255.0, 1.0));
    brush.set_valign(gtk::Align::Center);
    brush.set_tooltip_text(Some("Brush color"));
    let s = state.clone();
    brush.connect_rgba_notify(move |btn| s.brush.set(to_rgb(&btn.rgba())));

    let tools = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    tools.append(&brush);
    for (i, c) in SWATCHES.iter().enumerate() {
        let sw = gtk::Button::new();
        sw.set_widget_name(&format!("gdsw{i}"));
        sw.add_css_class("gd-swatch");
        sw.set_valign(gtk::Align::Center);
        sw.set_tooltip_text(Some(&hex(*c)));
        let br = brush.clone();
        let c = *c;
        sw.connect_clicked(move |_| {
            br.set_rgba(&gtk::gdk::RGBA::new(c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0, 1.0));
        });
        tools.append(&sw);
    }
    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    tools.append(&spacer);
    let fill = gtk::Button::with_label("Fill all");
    fill.add_css_class("suggested-action");
    let s = state.clone();
    fill.connect_clicked(move |_| {
        let c = s.brush.get();
        s.colors.borrow_mut().values_mut().for_each(|v| *v = c);
        s.changed();
    });
    tools.append(&fill);

    let board = if dev.led_ids.contains(&38) && dev.led_ids.contains(&41) {
        keyboard(&state, &dev.led_ids)
    } else {
        led_row(&state, &dev.led_ids)
    };
    board.add_css_class("gd-painter");

    let col = gtk::Box::new(gtk::Orientation::Vertical, 10);
    col.append(&tools);
    col.append(&board);
    group.add(&col);
    group
}

fn key_button(state: &Rc<State>, id: u8, label: &str) -> gtk::Button {
    let btn = gtk::Button::with_label(label);
    btn.set_widget_name(&format!("gdk{id}"));
    btn.add_css_class("gd-key");
    btn.set_tooltip_text(Some(&format!("LED {id}")));
    let s = state.clone();
    btn.connect_clicked(move |_| s.paint_key(id));
    btn
}

/// Full-size keyboard drawn to fit the page width. Click or drag to paint;
/// only keys the device reports are shown.
fn keyboard(state: &Rc<State>, ids: &[u8]) -> gtk::Widget {
    let keys: Rc<Vec<Key>> = Rc::new(g915x_layout().into_iter().filter(|k| ids.contains(&k.id)).collect());
    let (width_u, height_u) = keys.iter().fold((0.0f64, 0.0f64), |(w, h), k| (w.max(k.x + k.w), h.max(k.y + k.h)));

    let area = gtk::DrawingArea::new();
    area.set_hexpand(true);
    area.set_content_height(200);
    // Keep the keyboard's proportions at any width. GTK ignores size changes made
    // during layout (e.g. when the page is rebuilt), so apply it right after.
    area.connect_resize(move |area, w, _| {
        let want = (w as f64 * height_u / width_u).round() as i32;
        if area.content_height() != want {
            let area = area.clone();
            glib::idle_add_local_once(move || area.set_content_height(want));
        }
    });

    // Key unit and offset that fit the whole keyboard in the allocated size,
    // centered, so nothing is ever cut off even before the height catches up.
    let fit = move |w: i32, h: i32| {
        let u = (w as f64 / width_u).min(h as f64 / height_u);
        (u, (w as f64 - u * width_u) / 2.0, (h as f64 - u * height_u) / 2.0)
    };
    let s = state.clone();
    let k = keys.clone();
    area.set_draw_func(move |_, cr, w, h| {
        let (u, ox, oy) = fit(w, h);
        cr.translate(ox, oy);
        let gap = (u * 0.08).max(1.5);
        let colors = s.colors.borrow();
        let hover = s.hover.get();
        cr.select_font_face("Sans", gtk::cairo::FontSlant::Normal, gtk::cairo::FontWeight::Bold);
        for key in k.iter() {
            let (x, y) = (key.x * u + gap / 2.0, key.y * u + gap / 2.0);
            let (kw, kh) = (key.w * u - gap, key.h * u - gap);
            let c = colors.get(&key.id).copied().unwrap_or([40, 40, 40]);
            rounded(cr, x, y, kw, kh, u * 0.14);
            cr.set_source_rgb(c[0] as f64 / 255.0, c[1] as f64 / 255.0, c[2] as f64 / 255.0);
            let _ = cr.fill_preserve();
            if hover == Some(key.id) {
                cr.set_source_rgb(1.0, 1.0, 1.0);
                cr.set_line_width(2.0);
            } else {
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.12);
                cr.set_line_width(1.0);
            }
            let _ = cr.stroke();
            let dark = text_on(c) == "#000000";
            let v = if dark { 0.0 } else { 1.0 };
            cr.set_source_rgb(v, v, v);
            if let Some(icon) = key.label.strip_prefix('@') {
                draw_icon(cr, icon, x + kw / 2.0, y + kh / 2.0, (u * 0.42).min(kh * 0.6));
            } else if !key.label.is_empty() {
                cr.set_font_size((u * 0.3).clamp(6.0, 12.0));
                if let Ok(ext) = cr.text_extents(key.label) {
                    cr.move_to(x + (kw - ext.width()) / 2.0 - ext.x_bearing(), y + (kh - ext.height()) / 2.0 - ext.y_bearing());
                    let _ = cr.show_text(key.label);
                }
            }
        }
    });

    let key_at = {
        let keys = keys.clone();
        move |a: &gtk::DrawingArea, px: f64, py: f64| {
            let (u, ox, oy) = fit(a.width(), a.height());
            let (px, py) = (px - ox, py - oy);
            keys.iter().find(|k| px >= k.x * u && px < (k.x + k.w) * u && py >= k.y * u && py < (k.y + k.h) * u).map(|k| k.id)
        }
    };

    // Click or drag across keys to paint them.
    let drag = gtk::GestureDrag::new();
    let (s, a, f) = (state.clone(), area.clone(), key_at.clone());
    drag.connect_drag_begin(move |_, x, y| {
        if let Some(id) = f(&a, x, y) {
            s.paint_key(id);
        }
    });
    let (s, a, f) = (state.clone(), area.clone(), key_at.clone());
    drag.connect_drag_update(move |g, dx, dy| {
        if let Some((x0, y0)) = g.start_point() {
            if let Some(id) = f(&a, x0 + dx, y0 + dy) {
                s.paint_key(id);
            }
        }
    });
    area.add_controller(drag);

    // Outline the key under the pointer.
    let motion = gtk::EventControllerMotion::new();
    let (s, a, f) = (state.clone(), area.clone(), key_at.clone());
    motion.connect_motion(move |_, x, y| {
        let id = f(&a, x, y);
        if s.hover.replace(id) != id {
            a.queue_draw();
            a.set_tooltip_text(id.map(|id| format!("LED {id}")).as_deref());
        }
    });
    let (s, a) = (state.clone(), area.clone());
    motion.connect_leave(move |_| {
        s.hover.set(None);
        a.queue_draw();
    });
    area.add_controller(motion);

    state.redraw.replace(Some(area.clone()));
    area.upcast()
}

/// Symbols the plain cairo font can't show, drawn as shapes centered on (cx, cy).
fn draw_icon(cr: &gtk::cairo::Context, name: &str, cx: f64, cy: f64, size: f64) {
    use std::f64::consts::PI;
    let h = size / 2.0;
    // Triangle pointing right (dir 1) or left (dir -1), its tip at x.
    let tri = |x: f64, dir: f64, w: f64| {
        cr.move_to(x, cy);
        cr.line_to(x - dir * w, cy - h);
        cr.line_to(x - dir * w, cy + h);
        cr.close_path();
    };
    let bar = |x: f64, w: f64| cr.rectangle(x, cy - h, w, size);
    match name {
        "prev" => {
            bar(cx - h, size * 0.14);
            tri(cx - h + size * 0.14, -1.0, h * 0.9);
            tri(cx - h + size * 0.14 + h * 0.9, -1.0, h * 0.9);
        }
        "next" => {
            tri(cx, 1.0, h * 0.9);
            tri(cx + h * 0.9, 1.0, h * 0.9);
            bar(cx + h * 0.9, size * 0.14);
        }
        "play" => {
            tri(cx + size * 0.05, 1.0, h * 0.95);
            bar(cx + size * 0.15, size * 0.12);
            bar(cx + size * 0.35, size * 0.12);
        }
        "mute" => {
            // Speaker with a cross.
            cr.rectangle(cx - h, cy - h * 0.35, size * 0.2, h * 0.7);
            cr.move_to(cx - h + size * 0.2, cy - h * 0.35);
            cr.line_to(cx - h * 0.1, cy - h);
            cr.line_to(cx - h * 0.1, cy + h);
            cr.line_to(cx - h + size * 0.2, cy + h * 0.35);
            cr.close_path();
            let _ = cr.fill();
            cr.set_line_width((size * 0.1).max(1.0));
            cr.move_to(cx + h * 0.2, cy - h * 0.4);
            cr.line_to(cx + h, cy + h * 0.4);
            cr.move_to(cx + h, cy - h * 0.4);
            cr.line_to(cx + h * 0.2, cy + h * 0.4);
            let _ = cr.stroke();
            return;
        }
        "sun" => {
            cr.arc(cx, cy, size * 0.22, 0.0, 2.0 * PI);
            let _ = cr.fill();
            cr.set_line_width((size * 0.09).max(1.0));
            for i in 0..8 {
                let a = i as f64 * PI / 4.0;
                cr.move_to(cx + a.cos() * size * 0.33, cy + a.sin() * size * 0.33);
                cr.line_to(cx + a.cos() * h, cy + a.sin() * h);
            }
            let _ = cr.stroke();
            return;
        }
        arrow => {
            // Arrow keys: a filled triangle pointing that way.
            let (dx, dy) = match arrow {
                "up" => (0.0, -1.0),
                "down" => (0.0, 1.0),
                "left" => (-1.0, 0.0),
                _ => (1.0, 0.0),
            };
            let s = h * 0.75;
            cr.move_to(cx + dx * s, cy + dy * s);
            cr.line_to(cx - dx * s - dy * s, cy - dy * s + dx * s);
            cr.line_to(cx - dx * s + dy * s, cy - dy * s - dx * s);
            cr.close_path();
        }
    }
    let _ = cr.fill();
}

fn rounded(cr: &gtk::cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    use std::f64::consts::PI;
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -PI / 2.0, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, PI / 2.0);
    cr.arc(x + r, y + h - r, r, PI / 2.0, PI);
    cr.arc(x + r, y + r, r, PI, 3.0 * PI / 2.0);
    cr.close_path();
}

/// Devices without a keyboard layout (mouse): one button per LED.
fn led_row(state: &Rc<State>, ids: &[u8]) -> gtk::Widget {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, GAP as i32);
    for (n, &id) in ids.iter().enumerate() {
        let btn = key_button(state, id, &(n + 1).to_string());
        btn.set_size_request((U * 1.4) as i32, (U * 1.4) as i32);
        row.append(&btn);
    }
    row.upcast()
}
