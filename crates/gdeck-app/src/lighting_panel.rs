//! The Lighting section: effect menu plus the settings each effect has,
//! modeled on G Hub (values and defaults decoded from a G Hub capture of the
//! G915 X). Changes apply live, shortly after the last adjustment.
//!
//! Value ranges are G Hub's (read off its sliders on the G915 X).

use crate::worker::{Cmd, DeviceView};
use adw::prelude::*;
use gdeck_core::lighting::{Effect, EffectKind, Rgb};
use gtk::{gdk, glib};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

/// Changes are sent this long after the last adjustment.
const APPLY_DELAY: Duration = Duration::from_millis(400);

/// Wave directions as the keyboard numbers them, in G Hub's menu order.
const DIRECTIONS: [(&str, u8); 6] = [
    ("Horizontal", 1),
    ("Vertical", 2),
    ("Center out", 3),
    ("Center in", 8),
    ("Reverse horizontal", 6),
    ("Reverse vertical", 7),
];

/// Every setting an effect can have; each effect uses some of them.
#[derive(Debug, Clone, Copy)]
struct Params {
    color: Rgb,
    color2: Rgb,
    rate_ms: u16,
    /// Percent.
    brightness: u8,
    /// Percent (sent as 0-255).
    saturation: u8,
    /// Index into DIRECTIONS.
    direction: usize,
    stars: u16,
    /// Percent: how much an animation does.
    intensity: u8,
}

impl Params {
    /// G Hub's defaults for each effect.
    fn default_for(kind: EffectKind) -> Params {
        let p = Params {
            color: [0x00, 0xE1, 0xFF],
            color2: [0xFF, 0x2F, 0xD2],
            rate_ms: 5000,
            brightness: 100,
            saturation: 100,
            direction: 0,
            stars: 20,
            intensity: 50,
        };
        match kind {
            EffectKind::Breathe => Params { color: [0x00, 0xFF, 0xFF], ..p },
            EffectKind::Ripple => Params { rate_ms: 20, ..p },
            EffectKind::Pulsar => Params { color: [0xFF, 0x00, 0xAB], color2: [0x00, 0xB8, 0xFC], rate_ms: 3000, ..p },
            EffectKind::Starlight => Params { color: [0x00, 0x00, 0xFF], color2: [0xFF, 0xFF, 0x00], ..p },
            EffectKind::Echo => Params { color: [0x00, 0xFF, 0xFF], color2: [0xFF, 0x00, 0x00], rate_ms: 4000, ..p },
            // gdeck's animations start in the app's own colors.
            EffectKind::Aurora => Params { color: [0x00, 0xE1, 0xFF], color2: [0xFF, 0x2F, 0xD2], rate_ms: 8000, ..p },
            EffectKind::Rainfall => Params { color: [0x00, 0xE1, 0xFF], color2: [0x00, 0x04, 0x10], rate_ms: 1500, ..p },
            EffectKind::Campfire => Params { rate_ms: 2500, ..p },
            EffectKind::Scanner => Params { color: [0xFF, 0x2F, 0xD2], color2: [0x0C, 0x00, 0x10], rate_ms: 2500, ..p },
            EffectKind::LavaLamp => Params { color: [0xFF, 0x2F, 0xD2], color2: [0x00, 0x18, 0x30], rate_ms: 12000, ..p },
            EffectKind::Snake => Params { color: [0x00, 0xFF, 0x60], color2: [0x00, 0x08, 0x04], rate_ms: 10000, ..p },
            _ => p,
        }
    }

    fn effect(&self, kind: EffectKind) -> Effect {
        let sat = (self.saturation as u16 * 255 / 100) as u8;
        match kind {
            EffectKind::Off => Effect::Off,
            EffectKind::Static => Effect::Static(self.color),
            EffectKind::Breathe => Effect::Breathe { color: self.color, period_ms: self.rate_ms, intensity: self.brightness },
            EffectKind::Cycle => Effect::Cycle { period_ms: self.rate_ms, intensity: self.brightness, saturation: sat },
            EffectKind::Wave => Effect::Wave {
                period_ms: self.rate_ms,
                intensity: self.brightness,
                saturation: sat,
                direction: DIRECTIONS[self.direction].1,
            },
            // G Hub has no color for Ripple: it sends white scaled by the
            // brightness (5e5e5e at 37%).
            EffectKind::Ripple => {
                Effect::Ripple { color: scale([0xFF; 3], self.brightness), period_ms: self.rate_ms, saturation: sat }
            }
            // No speed setting in G Hub; it always sends 3000 ms.
            EffectKind::Pulsar => Effect::Pulsar {
                primary: self.color,
                secondary: self.color2,
                period_ms: 3000,
                intensity: self.brightness,
            },
            EffectKind::Starlight => Effect::Starlight {
                sky: scale(self.color, self.brightness),
                star: scale(self.color2, self.brightness),
                stars: self.stars,
                rate_ms: self.rate_ms,
            },
            EffectKind::Echo => {
                Effect::Echo { press: self.color, background: self.color2, period_ms: self.rate_ms }
            }
            style => Effect::Animation {
                style,
                color: self.color,
                color2: self.color2,
                period_ms: self.rate_ms,
                brightness: self.brightness,
                intensity: self.intensity,
            },
        }
    }
}

/// Which controls an effect shows, their labels, and the rate range.
struct Shape {
    color: Option<&'static str>,
    color2: Option<&'static str>,
    /// (min, max, step) in milliseconds.
    rate: Option<(f64, f64, f64)>,
    rate_title: &'static str,
    brightness: bool,
    saturation: bool,
    direction: bool,
    stars: bool,
    intensity: bool,
}

fn shape(kind: EffectKind) -> Shape {
    let none = Shape {
        color: None,
        color2: None,
        rate: None,
        rate_title: "Rate",
        brightness: false,
        saturation: false,
        direction: false,
        stars: false,
        intensity: false,
    };
    let slow = Some((1000.0, 20000.0, 100.0));
    match kind {
        EffectKind::Off => none,
        EffectKind::Static => Shape { color: Some("Color"), ..none },
        EffectKind::Breathe => Shape { color: Some("Color"), rate: slow, brightness: true, ..none },
        EffectKind::Cycle => Shape { rate: slow, brightness: true, saturation: true, ..none },
        EffectKind::Wave => Shape { rate: slow, brightness: true, saturation: true, direction: true, ..none },
        EffectKind::Ripple => Shape { rate: Some((2.0, 200.0, 1.0)), brightness: true, saturation: true, ..none },
        EffectKind::Pulsar => Shape { color: Some("Primary color"), color2: Some("Secondary color"), brightness: true, ..none },
        EffectKind::Starlight => Shape {
            color: Some("Sky color"),
            color2: Some("Star color"),
            rate: Some((100.0, 10000.0, 100.0)),
            rate_title: "Speed",
            brightness: true,
            stars: true,
            ..none
        },
        EffectKind::Echo => Shape {
            color: Some("Key press color"),
            color2: Some("Background color"),
            rate: Some((1000.0, 10000.0, 100.0)),
            rate_title: "Speed",
            ..none
        },
        EffectKind::Aurora => Shape {
            color: Some("First color"),
            color2: Some("Second color"),
            rate: Some((2000.0, 30000.0, 500.0)),
            rate_title: "Cycle time",
            brightness: true,
            intensity: true,
            ..none
        },
        EffectKind::Rainfall => Shape {
            color: Some("Rain color"),
            color2: Some("Background color"),
            rate: Some((400.0, 5000.0, 100.0)),
            rate_title: "Fall time",
            brightness: true,
            intensity: true,
            ..none
        },
        EffectKind::Campfire => {
            Shape { rate: Some((800.0, 8000.0, 100.0)), rate_title: "Flicker time", brightness: true,
            intensity: true, ..none }
        }
        EffectKind::Scanner => Shape {
            color: Some("Beam color"),
            color2: Some("Background color"),
            rate: Some((600.0, 10000.0, 100.0)),
            rate_title: "Sweep time",
            brightness: true,
            intensity: true,
            ..none
        },
        EffectKind::LavaLamp => Shape {
            color: Some("Blob color"),
            color2: Some("Background color"),
            rate: Some((4000.0, 60000.0, 1000.0)),
            rate_title: "Cycle time",
            brightness: true,
            intensity: true,
            ..none
        },
        EffectKind::Snake => Shape {
            color: Some("Snake color"),
            color2: Some("Background color"),
            rate: Some((3000.0, 60000.0, 500.0)),
            rate_title: "Lap time",
            brightness: true,
            intensity: true,
            ..none
        },
    }
}

thread_local! {
    /// Last effect and its settings per device, so they survive page switches.
    /// Keyed by device and tab (true = Animations).
    static CHOSEN: RefCell<HashMap<(PathBuf, bool), (EffectKind, HashMap<u8, Params>)>> = RefCell::default();
    /// Per device: the tab whose lighting was applied last (true = Animations).
    static LAST_ANIM: RefCell<HashMap<PathBuf, bool>> = RefCell::default();
    /// The panels on screen: (presets, animations).
    static PANELS: RefCell<(Option<Rc<Panel>>, Option<Rc<Panel>>)> = RefCell::default();
    /// Devices whose lighting gdeck controls right now (the rest are in onboard mode).
    static HOST: RefCell<HashSet<PathBuf>> = RefCell::default();
    /// The Onboard mode switch on screen, and a flag set while gdeck moves it.
    static ONBOARD_SWITCH: RefCell<Option<(PathBuf, adw::SwitchRow, Rc<Cell<bool>>)>> = RefCell::default();
}

/// The worker reported who controls `node`'s lighting; update the switch.
pub fn set_host(node: &std::path::Path, host: bool) {
    HOST.with(|h| {
        let mut h = h.borrow_mut();
        if host { h.insert(node.to_path_buf()) } else { h.remove(node) }
    });
    ONBOARD_SWITCH.with(|s| {
        if let Some((n, row, moving)) = s.borrow().as_ref() {
            if n == node && row.is_active() == host {
                moving.set(true);
                row.set_active(!host);
                moving.set(false);
            }
        }
    });
}

/// Devices were reopened; gdeck controls nothing until the next change.
pub fn reset_host() {
    HOST.with(|h| h.borrow_mut().clear());
}

struct Panel {
    node: PathBuf,
    /// The Animations tab's panel (else Presets).
    anim: bool,
    cmd: mpsc::Sender<Cmd>,
    kinds: Vec<EffectKind>,
    params: RefCell<HashMap<u8, Params>>,
    /// Set while controls are filled in from saved values, so that isn't sent.
    loading: Cell<bool>,
    pending: RefCell<Option<glib::SourceId>>,
    effect: adw::ComboRow,
    color: (adw::ActionRow, gtk::ColorDialogButton),
    color2: (adw::ActionRow, gtk::ColorDialogButton),
    rate: adw::SpinRow,
    brightness: (adw::ActionRow, gtk::Scale),
    saturation: (adw::ActionRow, gtk::Scale),
    direction: adw::ComboRow,
    stars: adw::SpinRow,
    intensity: (adw::ActionRow, gtk::Scale),
}

impl Panel {
    fn kind(&self) -> EffectKind {
        self.kinds.get(self.effect.selected() as usize).copied().unwrap_or(EffectKind::Off)
    }

    fn params_for(&self, kind: EffectKind) -> Params {
        *self.params.borrow_mut().entry(kind as u8).or_insert_with(|| Params::default_for(kind))
    }

    /// Show the controls of the selected effect, filled with its saved values.
    fn load(&self) {
        let kind = self.kind();
        let p = self.params_for(kind);
        let sh = shape(kind);
        self.loading.set(true);
        self.color.0.set_visible(sh.color.is_some());
        self.color.0.set_title(sh.color.unwrap_or(""));
        self.color.1.set_rgba(&rgba(p.color));
        self.color2.0.set_visible(sh.color2.is_some());
        self.color2.0.set_title(sh.color2.unwrap_or(""));
        self.color2.1.set_rgba(&rgba(p.color2));
        self.rate.set_visible(sh.rate.is_some());
        self.rate.set_title(sh.rate_title);
        if let Some((min, max, step)) = sh.rate {
            self.rate.adjustment().configure(p.rate_ms as f64, min, max, step, step * 10.0, 0.0);
        }
        self.brightness.0.set_visible(sh.brightness);
        self.brightness.1.set_value(p.brightness as f64);
        self.saturation.0.set_visible(sh.saturation);
        self.saturation.1.set_value(p.saturation as f64);
        self.direction.set_visible(sh.direction);
        self.direction.set_selected(p.direction as u32);
        self.stars.set_visible(sh.stars);
        self.stars.set_value(p.stars as f64);
        self.intensity.0.set_visible(sh.intensity);
        self.intensity.1.set_value(p.intensity as f64);
        self.loading.set(false);
    }

    /// Store what the controls show for the selected effect.
    fn store(&self) -> Params {
        let kind = self.kind();
        let p = Params {
            color: to_rgb(&self.color.1.rgba()),
            color2: to_rgb(&self.color2.1.rgba()),
            rate_ms: self.rate.value() as u16,
            brightness: self.brightness.1.value() as u8,
            saturation: self.saturation.1.value() as u8,
            direction: self.direction.selected() as usize,
            stars: self.stars.value() as u16,
            intensity: self.intensity.1.value() as u8,
        };
        // Only overwrite the settings this effect actually shows.
        let mut saved = self.params_for(kind);
        let sh = shape(kind);
        if sh.color.is_some() {
            saved.color = p.color;
        }
        if sh.color2.is_some() {
            saved.color2 = p.color2;
        }
        if sh.rate.is_some() {
            saved.rate_ms = p.rate_ms;
        }
        if sh.brightness {
            saved.brightness = p.brightness;
        }
        if sh.saturation {
            saved.saturation = p.saturation;
        }
        if sh.direction {
            saved.direction = p.direction;
        }
        if sh.stars {
            saved.stars = p.stars;
        }
        if sh.intensity {
            saved.intensity = p.intensity;
        }
        self.params.borrow_mut().insert(kind as u8, saved);
        self.remember();
        saved
    }

    fn remember(&self) {
        let entry = (self.kind(), self.params.borrow().clone());
        CHOSEN.with(|c| c.borrow_mut().insert((self.node.clone(), self.anim), entry));
    }

    /// A control changed: save it and apply shortly.
    fn changed(self: &Rc<Self>) {
        if self.loading.get() {
            return;
        }
        let p = self.store();
        self.schedule(p.effect(self.kind()));
    }

    fn schedule(self: &Rc<Self>, effect: Effect) {
        self.mark_used();
        if let Some(id) = self.pending.take() {
            id.remove();
        }
        let s = self.clone();
        let id = glib::timeout_add_local_once(APPLY_DELAY, move || {
            s.pending.take();
            let _ = s.cmd.send(Cmd::Light { node: s.node.clone(), effect });
        });
        self.pending.replace(Some(id));
    }

    fn mark_used(&self) {
        LAST_ANIM.with(|l| l.borrow_mut().insert(self.node.clone(), self.anim));
    }

    fn apply_now(&self) {
        self.mark_used();
        let effect = self.params_for(self.kind()).effect(self.kind());
        let _ = self.cmd.send(Cmd::Light { node: self.node.clone(), effect });
    }
}

/// `c` at `pct` percent brightness.
fn scale(c: Rgb, pct: u8) -> Rgb {
    c.map(|v| ((v as u16 * pct.min(100) as u16 + 50) / 100) as u8)
}

fn rgba(c: Rgb) -> gdk::RGBA {
    gdk::RGBA::new(c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0, 1.0)
}

fn to_rgb(c: &gdk::RGBA) -> Rgb {
    [(c.red() * 255.0).round() as u8, (c.green() * 255.0).round() as u8, (c.blue() * 255.0).round() as u8]
}

fn color_row() -> (adw::ActionRow, gtk::ColorDialogButton) {
    let button = gtk::ColorDialogButton::new(Some(gtk::ColorDialog::builder().with_alpha(false).build()));
    button.set_valign(gtk::Align::Center);
    let row = adw::ActionRow::new();
    row.add_suffix(&button);
    row.set_activatable_widget(Some(&button));
    (row, button)
}

fn percent_row(title: &str, min: f64) -> (adw::ActionRow, gtk::Scale) {
    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, min, 100.0, 1.0);
    scale.set_draw_value(true);
    scale.set_value_pos(gtk::PositionType::Right);
    scale.set_digits(0);
    scale.set_hexpand(true);
    scale.set_width_request(220);
    scale.set_valign(gtk::Align::Center);
    let row = adw::ActionRow::builder().title(title).build();
    row.add_suffix(&scale);
    (row, scale)
}

/// The Lighting section for a device, and its Onboard mode switch (placed
/// by the caller in the Device control section).
pub fn group(cmd: mpsc::Sender<Cmd>, dev: &DeviceView) -> (adw::PreferencesGroup, adw::SwitchRow) {
    let kinds = if dev.effects.is_empty() { vec![EffectKind::Off, EffectKind::Static] } else { dev.effects.clone() };
    let (group, panel) = build(
        cmd,
        dev,
        kinds,
        false,
        "Changes apply right away and turn Onboard mode off. While gdeck controls the \
         lighting, it dims the lights when the device is idle and turns them off later, as \
         the device would. Lighting is handed back to the device when you close gdeck.",
    );
    // A new page: the Animations panel (if any) is built after this one.
    PANELS.with(|p| *p.borrow_mut() = (Some(panel.clone()), None));
    let host = HOST.with(|h| h.borrow().contains(&dev.node));
    let onboard = adw::SwitchRow::builder()
        .title("Onboard mode")
        .subtitle("The device uses the lighting stored in its memory. Turn off to control it from gdeck.")
        .active(!host)
        .build();
    let moving = Rc::new(Cell::new(false));
    let (p, m) = (panel.clone(), moving.clone());
    onboard.connect_active_notify(move |row| {
        if m.get() {
            return;
        }
        if row.is_active() {
            if let Some(id) = p.pending.take() {
                id.remove();
            }
            PANELS.with(|ps| {
                if let Some(a) = &ps.borrow().1 {
                    if let Some(id) = a.pending.take() {
                        id.remove();
                    }
                }
            });
            let _ = p.cmd.send(Cmd::ReleaseLight { node: p.node.clone() });
        } else {
            // Back to whatever gdeck showed last: a preset or an animation.
            let anim = LAST_ANIM.with(|l| l.borrow().get(&p.node).copied().unwrap_or(false));
            let target = if anim { PANELS.with(|ps| ps.borrow().1.clone()) } else { None };
            target.unwrap_or_else(|| p.clone()).apply_now();
        }
    });
    ONBOARD_SWITCH.with(|s| s.replace(Some((dev.node.clone(), onboard.clone(), moving))));
    (group, onboard)
}

/// The Animations tab: gdeck's own host-drawn animations (keyboards).
pub fn animations_group(cmd: mpsc::Sender<Cmd>, dev: &DeviceView) -> adw::PreferencesGroup {
    let (group, panel) = build(
        cmd,
        dev,
        EffectKind::ANIMATIONS.to_vec(),
        true,
        "Animations made for gdeck, drawn key by key while gdeck runs. Starting one \
         turns Onboard mode off.",
    );
    PANELS.with(|p| p.borrow_mut().1 = Some(panel));
    group
}

fn build(
    cmd: mpsc::Sender<Cmd>,
    dev: &DeviceView,
    kinds: Vec<EffectKind>,
    anim: bool,
    description: &str,
) -> (adw::PreferencesGroup, Rc<Panel>) {
    let group = adw::PreferencesGroup::builder().description(description).build();
    let labels: Vec<&str> = kinds.iter().map(|k| k.label()).collect();
    let effect = adw::ComboRow::builder()
        .title(if anim { "Animation" } else { "Effect" })
        .model(&gtk::StringList::new(&labels))
        .build();
    let directions: Vec<&str> = DIRECTIONS.iter().map(|d| d.0).collect();
    let direction = adw::ComboRow::builder().title("Direction").model(&gtk::StringList::new(&directions)).build();
    let rate = adw::SpinRow::builder()
        .title("Rate")
        .subtitle("milliseconds")
        .adjustment(&gtk::Adjustment::new(5000.0, 1000.0, 20000.0, 100.0, 1000.0, 0.0))
        .build();
    let stars = adw::SpinRow::builder()
        .title("Number of stars")
        .adjustment(&gtk::Adjustment::new(20.0, 5.0, 100.0, 1.0, 10.0, 0.0))
        .build();

    let (saved_kind, saved_params) = CHOSEN
        .with(|c| c.borrow().get(&(dev.node.clone(), anim)).cloned())
        .unwrap_or_else(|| (kinds.iter().copied().find(|k| *k == EffectKind::Static).unwrap_or(kinds[0]), HashMap::new()));

    let panel = Rc::new(Panel {
        node: dev.node.clone(),
        anim,
        cmd,
        kinds: kinds.clone(),
        params: RefCell::new(saved_params),
        loading: Cell::new(false),
        pending: RefCell::default(),
        effect,
        color: color_row(),
        color2: color_row(),
        rate,
        brightness: percent_row("Brightness", 1.0),
        saturation: percent_row("Saturation", 0.0),
        direction,
        stars,
        intensity: percent_row("Intensity", 1.0),
    });
    panel.loading.set(true);
    panel.effect.set_selected(kinds.iter().position(|k| *k == saved_kind).unwrap_or(0) as u32);
    panel.loading.set(false);
    panel.load();

    // Effect choice: show its controls, then apply it.
    let p = panel.clone();
    panel.effect.connect_selected_notify(move |_| {
        if p.loading.get() {
            return;
        }
        p.load();
        p.remember();
        p.schedule(p.params_for(p.kind()).effect(p.kind()));
    });
    let p = panel.clone();
    panel.color.1.connect_rgba_notify(move |_| p.changed());
    let p = panel.clone();
    panel.color2.1.connect_rgba_notify(move |_| p.changed());
    let p = panel.clone();
    panel.rate.connect_value_notify(move |_| p.changed());
    let p = panel.clone();
    panel.brightness.1.connect_value_changed(move |_| p.changed());
    let p = panel.clone();
    panel.saturation.1.connect_value_changed(move |_| p.changed());
    let p = panel.clone();
    panel.direction.connect_selected_notify(move |_| p.changed());
    let p = panel.clone();
    panel.stars.connect_value_notify(move |_| p.changed());
    let p = panel.clone();
    panel.intensity.1.connect_value_changed(move |_| p.changed());

    let apply = adw::ButtonRow::builder().title("Apply lighting").build();
    apply.add_css_class("suggested-action");
    let p = panel.clone();
    apply.connect_activated(move |_| p.apply_now());

    group.add(&panel.effect);
    group.add(&panel.color.0);
    group.add(&panel.color2.0);
    group.add(&panel.rate);
    group.add(&panel.brightness.0);
    group.add(&panel.saturation.0);
    group.add(&panel.direction);
    group.add(&panel.stars);
    group.add(&panel.intensity.0);
    group.add(&apply);
    (group, panel)
}

// ---------------------------------------------------------------------------
// For the tray menu: the same choices as the tabs, without a page on screen.
// ---------------------------------------------------------------------------

/// True while gdeck controls `node`'s lighting (Onboard mode off).
pub fn is_host(node: &std::path::Path) -> bool {
    HOST.with(|h| h.borrow().contains(node))
}

/// The effect or animation gdeck shows (or last showed) on `node`.
pub fn current(node: &std::path::Path) -> Option<EffectKind> {
    let anim = LAST_ANIM.with(|l| l.borrow().get(node).copied())?;
    CHOSEN.with(|c| c.borrow().get(&(node.to_path_buf(), anim)).map(|e| e.0))
}

/// Show `kind` on `node` with its last-used settings, and remember it as the
/// choice of its tab (Presets or Animations).
pub fn choose(cmd: &mpsc::Sender<Cmd>, node: &std::path::Path, kind: EffectKind) {
    let anim = kind.is_animation();
    let key = (node.to_path_buf(), anim);
    let params = CHOSEN.with(|c| {
        let mut c = c.borrow_mut();
        let entry = c.entry(key).or_insert_with(|| (kind, HashMap::new()));
        entry.0 = kind;
        *entry.1.entry(kind as u8).or_insert_with(|| Params::default_for(kind))
    });
    LAST_ANIM.with(|l| l.borrow_mut().insert(node.to_path_buf(), anim));
    let _ = cmd.send(Cmd::Light { node: node.to_path_buf(), effect: params.effect(kind) });
}

/// Onboard mode on: hand lighting back. Off: show what gdeck showed last.
pub fn set_onboard(cmd: &mpsc::Sender<Cmd>, node: &std::path::Path, on: bool) {
    if on {
        let _ = cmd.send(Cmd::ReleaseLight { node: node.to_path_buf() });
    } else {
        choose(cmd, node, current(node).unwrap_or(EffectKind::Static));
    }
}
