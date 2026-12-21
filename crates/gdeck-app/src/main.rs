mod painter;
mod theme;
mod worker;

use adw::prelude::*;
use gdeck_core::lighting::Effect;
use gdeck_core::settings::Value;
use gtk::{gdk, glib};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;
use worker::{Cmd, DeviceView, Event, Kind};

const APP_ID: &str = "io.github.gdeck";

enum Control {
    Spin(adw::SpinRow),
    Switch(adw::SwitchRow),
    Text(gtk::Label),
}

struct Ui {
    cmd: mpsc::Sender<Cmd>,
    devices: RefCell<Vec<DeviceView>>,
    selected: Cell<usize>,
    sidebar: gtk::ListBox,
    content: adw::ToolbarView,
    content_page: adw::NavigationPage,
    toasts: adw::ToastOverlay,
    /// Pending debounced writes, keyed by setting key.
    pending: RefCell<Vec<(String, glib::SourceId)>>,
    /// True while the UI updates widgets itself, so their change handlers don't write.
    updating: Cell<bool>,
    /// Sidebar row per device, so battery changes update in place.
    rows: RefCell<Vec<(std::path::PathBuf, adw::ActionRow, gtk::DrawingArea, gtk::LevelBar)>>,
    /// Controls of the device page on screen, by setting key, so device-side
    /// changes (DPI buttons, ...) can update them in place.
    page_controls: RefCell<Vec<(String, Control)>>,
    /// Battery row of the device page on screen.
    page_battery: RefCell<Option<(std::path::PathBuf, gtk::Label, gtk::DrawingArea)>>,
}

static QUIT_REQUESTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn on_quit_signal(_: libc::c_int) {
    QUIT_REQUESTED.store(true, std::sync::atomic::Ordering::Relaxed);
}

fn main() -> glib::ExitCode {
    let app = adw::Application::builder().application_id(APP_ID).build();
    let worker: Rc<RefCell<Option<(mpsc::Sender<Cmd>, std::thread::JoinHandle<()>)>>> = Rc::default();

    let w = worker.clone();
    app.connect_activate(move |app| {
        if let Some(win) = app.active_window() {
            win.present();
            return;
        }
        theme::apply();
        let (ev_tx, ev_rx) = async_channel::unbounded();
        let (cmd, handle) = worker::spawn(ev_tx);
        *w.borrow_mut() = Some((cmd.clone(), handle));
        build_window(app, cmd, ev_rx);
    });

    // On quit, let the device thread hand lighting back before the process exits.
    app.connect_shutdown(move |_| {
        if let Some((cmd, handle)) = worker.borrow_mut().take() {
            let _ = cmd.send(Cmd::Shutdown);
            let _ = handle.join();
        }
    });
    // Quit cleanly on Ctrl+C or `kill`, so lighting is handed back to the devices.
    unsafe {
        libc::signal(libc::SIGINT, on_quit_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
        libc::signal(libc::SIGTERM, on_quit_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
    }
    let a = app.clone();
    glib::timeout_add_local(Duration::from_millis(250), move || {
        if QUIT_REQUESTED.load(std::sync::atomic::Ordering::Relaxed) {
            a.quit();
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    });
    app.run()
}

fn build_window(app: &adw::Application, cmd: mpsc::Sender<Cmd>, events: async_channel::Receiver<Event>) {
    let sidebar = gtk::ListBox::new();
    sidebar.add_css_class("navigation-sidebar");

    let refresh = gtk::Button::from_icon_name("view-refresh-symbolic");
    refresh.set_tooltip_text(Some("Look for devices again"));
    let sidebar_header = adw::HeaderBar::new();
    sidebar_header.pack_start(&refresh);
    let brand = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let mark = gtk::Label::new(Some("GDECK"));
    mark.add_css_class("gd-brand");
    let sub = gtk::Label::new(Some("DEVICE CONTROL"));
    sub.add_css_class("gd-brand-sub");
    brand.append(&mark);
    brand.append(&sub);
    sidebar_header.set_title_widget(Some(&brand));
    let sidebar_view = adw::ToolbarView::new();
    sidebar_view.add_top_bar(&sidebar_header);
    sidebar_view.set_content(Some(&gtk::ScrolledWindow::builder().child(&sidebar).vexpand(true).build()));

    let content = adw::ToolbarView::new();
    content.add_top_bar(&adw::HeaderBar::new());
    content.set_content(Some(&placeholder("Looking for devices…", "This can take a few seconds.")));
    let content_page = adw::NavigationPage::new(&content, "gdeck");

    let split = adw::NavigationSplitView::new();
    split.set_min_sidebar_width(300.0);
    split.set_max_sidebar_width(340.0);
    split.set_sidebar(Some(&adw::NavigationPage::new(&sidebar_view, "Devices")));
    split.set_content(Some(&content_page));

    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&split));

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("gdeck")
        .default_width(960)
        .default_height(700)
        .content(&toasts)
        .build();

    let ui = Rc::new(Ui {
        cmd,
        devices: RefCell::default(),
        selected: Cell::new(0),
        sidebar,
        content,
        content_page,
        toasts,
        pending: RefCell::default(),
        updating: Cell::new(false),
        rows: RefCell::default(),
        page_controls: RefCell::default(),
        page_battery: RefCell::default(),
    });

    let u = ui.clone();
    ui.sidebar.connect_row_selected(move |_, row| {
        if let Some(row) = row {
            u.selected.set(row.index() as usize);
            show_device(&u);
        }
    });
    let u = ui.clone();
    refresh.connect_clicked(move |_| {
        u.content.set_content(Some(&placeholder("Looking for devices…", "This can take a few seconds.")));
        let _ = u.cmd.send(Cmd::Refresh);
    });

    let u = ui.clone();
    glib::spawn_future_local(async move {
        while let Ok(ev) = events.recv().await {
            handle_event(&u, ev);
        }
    });

    window.present();
}

fn placeholder(title: &str, description: &str) -> adw::StatusPage {
    adw::StatusPage::builder().title(title).description(description).icon_name("input-gaming-symbolic").build()
}

fn toast(ui: &Ui, text: &str) {
    ui.toasts.add_toast(adw::Toast::new(&glib::markup_escape_text(text)));
}

fn handle_event(ui: &Rc<Ui>, ev: Event) {
    match ev {
        Event::Devices(list) => {
            *ui.devices.borrow_mut() = list;
            rebuild_sidebar(ui);
        }
        Event::SettingChanged { node, key, result } => {
            let mut devices = ui.devices.borrow_mut();
            let Some(dev) = devices.iter_mut().find(|d| d.node == node) else { return };
            let label = dev.settings.iter().find(|s| s.key == key).map(|s| s.label.clone()).unwrap_or(key.clone());
            match result {
                Ok(v) => {
                    if let Some(s) = dev.settings.iter_mut().find(|s| s.key == key) {
                        s.value = Ok(v.clone());
                    }
                    let on_screen = devices.get(ui.selected.get()).is_some_and(|d| d.node == node);
                    drop(devices);
                    if on_screen {
                        update_control(ui, &key, &v);
                    }
                }
                Err(e) => {
                    drop(devices);
                    toast(ui, &format!("Could not change {label}: {e}"));
                    show_device(ui); // put the widget back to the device's value
                }
            }
        }
        Event::Battery { node, battery } => {
            if let Some(d) = ui.devices.borrow_mut().iter_mut().find(|d| d.node == node) {
                d.battery = Some(Ok(battery.clone()));
            }
            if let Some((_, row, bolt, bar)) = ui.rows.borrow().iter().find(|(n, ..)| *n == node) {
                row.set_subtitle(&format!("Battery {}", battery.text()));
                bolt.set_visible(battery.plugged);
                bar.set_value(battery.percent as f64);
                bar.set_visible(true);
            }
            if let Some((n, label, bolt)) = ui.page_battery.borrow().as_ref() {
                if *n == node {
                    label.set_text(&battery.text());
                    bolt.set_visible(battery.plugged);
                }
            }
        }
        Event::Lighting { node, result } => {
            let name = ui.devices.borrow().iter().find(|d| d.node == node).map(|d| d.name.clone()).unwrap_or_default();
            match result {
                Ok(msg) => toast(ui, &format!("{name}: {msg}")),
                Err(e) => toast(ui, &format!("{name} lighting: {e}")),
            }
        }
    }
}

fn rebuild_sidebar(ui: &Rc<Ui>) {
    while let Some(row) = ui.sidebar.row_at_index(0) {
        ui.sidebar.remove(&row);
    }
    let devices = ui.devices.borrow();
    if devices.is_empty() {
        ui.content.set_content(Some(&placeholder(
            "No devices found",
            "Plug in a receiver or turn a device on, then press refresh.",
        )));
        return;
    }
    let mut rows = ui.rows.borrow_mut();
    rows.clear();
    for d in devices.iter() {
        let (subtitle, plugged, percent) = match (&d.error, &d.battery) {
            (Some(_), _) => ("Asleep or offline".to_string(), false, None),
            (None, Some(Ok(b))) => (format!("Battery {}", b.text()), b.plugged, Some(b.percent)),
            (None, Some(Err(_))) => ("Battery unknown".to_string(), false, None),
            (None, None) => (String::new(), false, None),
        };
        let row = adw::ActionRow::builder().title(&d.name).subtitle(&subtitle).use_markup(false).build();
        let icon = gtk::Image::from_icon_name(icon_for(d.kind));
        icon.set_pixel_size(24);
        row.add_prefix(&icon);
        let bolt = charging_bolt(plugged);
        let bar = battery_bar(percent);
        let suffix = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        suffix.set_valign(gtk::Align::Center);
        suffix.append(&bolt);
        suffix.append(&bar);
        row.add_suffix(&suffix);
        ui.sidebar.append(&row);
        rows.push((d.node.clone(), row, bolt, bar));
    }
    drop(rows);
    let sel = ui.selected.get().min(devices.len() - 1);
    drop(devices);
    ui.sidebar.select_row(ui.sidebar.row_at_index(sel as i32).as_ref());
    ui.selected.set(sel);
    show_device(ui);
}

fn icon_for(kind: Kind) -> &'static str {
    match kind {
        Kind::Mouse => "input-mouse-symbolic",
        Kind::Keyboard => "input-keyboard-symbolic",
        Kind::Headset => "audio-headset-symbolic",
        Kind::Other => "input-gaming-symbolic",
    }
}

/// Show a value the device reported, without sending it back to the device.
fn update_control(ui: &Ui, key: &str, value: &Value) {
    let controls = ui.page_controls.borrow();
    let Some((_, control)) = controls.iter().find(|(k, _)| k == key) else { return };
    ui.updating.set(true);
    match (control, value) {
        (Control::Spin(row), Value::Int { value, .. }) => row.set_value(*value as f64),
        (Control::Switch(row), Value::Bool(on)) => row.set_active(*on),
        (Control::Text(label), v) => label.set_text(&value_text(v)),
        _ => {}
    }
    ui.updating.set(false);
}

fn value_text(v: &Value) -> String {
    match v {
        Value::Bool(on) => (if *on { "On" } else { "Off" }).into(),
        Value::Int { value, unit, .. } => format!("{value} {unit}").trim().into(),
        Value::Choice { value, .. } => value.clone(),
        Value::Eq { .. } => String::new(),
    }
}

fn show_device(ui: &Rc<Ui>) {
    let devices = ui.devices.borrow();
    let Some(dev) = devices.get(ui.selected.get()) else { return };
    ui.content_page.set_title(&dev.name);

    if let Some(err) = &dev.error {
        ui.content.set_content(Some(&placeholder(
            &format!("{} isn't answering", dev.name),
            &format!("It is probably asleep. Wake it up (press a key, move it), then press refresh.\n\n({err})"),
        )));
        return;
    }

    ui.updating.set(true);
    ui.page_controls.borrow_mut().clear();
    let settings = adw::PreferencesGroup::builder().title("Settings").valign(gtk::Align::Start).build();
    *ui.page_battery.borrow_mut() = None;
    match &dev.battery {
        Some(Ok(b)) => {
            let row = adw::ActionRow::builder().title("Battery").build();
            let bolt = charging_bolt(b.plugged);
            let label = gtk::Label::new(Some(&b.text()));
            label.add_css_class("dim-label");
            row.add_suffix(&bolt);
            row.add_suffix(&label);
            settings.add(&row);
            *ui.page_battery.borrow_mut() = Some((dev.node.clone(), label, bolt));
        }
        Some(Err(e)) => settings.add(&info_row("Battery", &format!("unavailable ({e})"))),
        None => {}
    }
    for s in &dev.settings {
        settings.add(&setting_row(ui, dev, s));
    }
    // Settings and Lighting stack on narrow windows and sit side by side on wide
    // ones; the per-key painter always spans the full width below them.
    let columns = gtk::Box::new(gtk::Orientation::Vertical, 24);
    columns.append(&settings);
    if dev.has_lighting {
        let lighting = lighting_group(ui, dev);
        lighting.set_valign(gtk::Align::Start);
        columns.append(&lighting);
    }
    let body = gtk::Box::new(gtk::Orientation::Vertical, 24);
    body.set_margin_top(24);
    body.set_margin_bottom(24);
    body.set_margin_start(12);
    body.set_margin_end(12);
    body.append(&columns);
    if !dev.led_ids.is_empty() {
        body.append(&painter::group(ui.cmd.clone(), dev));
    }
    let clamp = adw::Clamp::builder().maximum_size(1500).tightening_threshold(1100).child(&body).build();
    let scroll = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&clamp).build();
    let page = adw::BreakpointBin::new();
    page.set_size_request(360, 200);
    page.set_child(Some(&scroll));
    if let Ok(cond) = adw::BreakpointCondition::parse("min-width: 1000sp") {
        let wide = adw::Breakpoint::new(cond);
        wide.add_setter(&columns, "orientation", Some(&gtk::Orientation::Horizontal.to_value()));
        wide.add_setter(&columns, "homogeneous", Some(&true.to_value()));
        page.add_breakpoint(wide);
    }

    ui.content.set_content(Some(&page));
    ui.updating.set(false);
}

/// Thin glowing battery bar for the device list.
fn battery_bar(percent: Option<u8>) -> gtk::LevelBar {
    let bar = gtk::LevelBar::for_interval(0.0, 100.0);
    bar.add_css_class("gd-battery");
    bar.set_valign(gtk::Align::Center);
    // Only two bands: red below 20 %, gradient above.
    bar.remove_offset_value(Some(gtk::LEVEL_BAR_OFFSET_HIGH));
    bar.remove_offset_value(Some(gtk::LEVEL_BAR_OFFSET_FULL));
    bar.add_offset_value(gtk::LEVEL_BAR_OFFSET_LOW, 20.0);
    match percent {
        Some(p) => bar.set_value(p as f64),
        None => bar.set_visible(false),
    }
    bar
}

/// A small green lightning bolt, shown while a device is on external power.
fn charging_bolt(visible: bool) -> gtk::DrawingArea {
    let bolt = gtk::DrawingArea::builder().content_width(16).content_height(16).valign(gtk::Align::Center).build();
    bolt.set_tooltip_text(Some("Charging"));
    bolt.set_visible(visible);
    bolt.set_draw_func(|_, cr, w, h| {
        // Bolt outline on a 16x16 grid, scaled to the allocated size.
        const POINTS: [(f64, f64); 7] = [(9.5, 0.5), (2.5, 9.0), (7.0, 9.0), (5.5, 15.5), (13.5, 6.5), (9.0, 6.5), (11.0, 0.5)];
        let (sx, sy) = (w as f64 / 16.0, h as f64 / 16.0);
        cr.move_to(POINTS[0].0 * sx, POINTS[0].1 * sy);
        for &(x, y) in &POINTS[1..] {
            cr.line_to(x * sx, y * sy);
        }
        cr.close_path();
        cr.set_source_rgb(0.15, 0.64, 0.41); // Adwaita "success" green
        let _ = cr.fill();
    });
    bolt
}

fn info_row(title: &str, value: &str) -> adw::ActionRow {
    info_row_with_label(title, value).0
}

fn info_row_with_label(title: &str, value: &str) -> (adw::ActionRow, gtk::Label) {
    let row = adw::ActionRow::builder().title(title).use_markup(false).build();
    let label = gtk::Label::new(Some(value));
    label.add_css_class("dim-label");
    row.add_suffix(&label);
    (row, label)
}

fn setting_row(ui: &Rc<Ui>, dev: &DeviceView, s: &worker::SettingView) -> gtk::Widget {
    let value = match &s.value {
        Ok(v) => v,
        Err(e) => return info_row(&s.label, &format!("unavailable ({e})")).upcast(),
    };
    match value {
        Value::Bool(on) if s.writable => {
            let row = adw::SwitchRow::builder().title(&s.label).active(*on).use_markup(false).build();
            ui.page_controls.borrow_mut().push((s.key.clone(), Control::Switch(row.clone())));
            let (u, node, key) = (ui.clone(), dev.node.clone(), s.key.clone());
            row.connect_active_notify(move |row| {
                if !u.updating.get() {
                    let v = if row.is_active() { "on" } else { "off" };
                    let _ = u.cmd.send(Cmd::Set { node: node.clone(), key: key.clone(), value: v.into() });
                }
            });
            row.upcast()
        }
        Value::Bool(_) | Value::Int { .. } | Value::Choice { .. } if !s.writable || matches!(value, Value::Choice { .. }) => {
            let (row, label) = info_row_with_label(&s.label, &value_text(value));
            ui.page_controls.borrow_mut().push((s.key.clone(), Control::Text(label)));
            row.upcast()
        }
        Value::Int { value, min, max, unit } if s.writable => {
            let step = if s.key == "dpi" { 50.0 } else { 1.0 };
            let row = adw::SpinRow::with_range(*min as f64, *max as f64, step);
            row.set_title(&s.label);
            row.set_use_markup(false);
            row.set_value(*value as f64);
            ui.page_controls.borrow_mut().push((s.key.clone(), Control::Spin(row.clone())));
            if !unit.is_empty() {
                row.set_subtitle(unit);
            }
            let (u, node, key) = (ui.clone(), dev.node.clone(), s.key.clone());
            row.connect_value_notify(move |row| {
                if !u.updating.get() {
                    debounce_write(&u, &node, &key, format!("{}", row.value() as i32));
                }
            });
            row.upcast()
        }
        Value::Bool(_) | Value::Int { .. } | Value::Choice { .. } => unreachable!("handled above"),
        Value::Eq { bands, min_db, max_db, slot } => {
            let row = adw::ExpanderRow::builder()
                .title(&s.label)
                .subtitle(format!("Preset {slot}, {min_db:+} to {max_db:+} dB (read-only for now)"))
                .use_markup(false)
                .build();
            for b in bands {
                let name = if b.freq_hz >= 1000 { format!("{:.1} kHz", b.freq_hz as f32 / 1000.0) } else { format!("{} Hz", b.freq_hz) };
                let name = if b.filter_type == 0 { format!("{name} (high-pass)") } else { name };
                row.add_row(&info_row(&name, &format!("{:+.1} dB", b.gain_db)));
            }
            row.upcast()
        }
    }
}

/// Wait until the user stops changing a value before sending it to the device.
fn debounce_write(ui: &Rc<Ui>, node: &std::path::Path, key: &str, value: String) {
    let mut pending = ui.pending.borrow_mut();
    if let Some(pos) = pending.iter().position(|(k, _)| k == key) {
        pending.remove(pos).1.remove();
    }
    let (u, node, k) = (ui.clone(), node.to_path_buf(), key.to_string());
    let id = glib::timeout_add_local_once(Duration::from_millis(500), move || {
        u.pending.borrow_mut().retain(|(pk, _)| pk != &k);
        let _ = u.cmd.send(Cmd::Set { node, key: k, value });
    });
    pending.push((key.to_string(), id));
}

fn lighting_group(ui: &Rc<Ui>, dev: &DeviceView) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("Lighting")
        .description(
            "While gdeck controls the lighting, it dims the lights when the device is idle \
             and turns them off later, as the device would. Lighting is handed back to the \
             device when you close gdeck.",
        )
        .build();

    const EFFECTS: [&str; 5] = ["Static", "Breathe", "Color cycle", "Wave", "Off"];
    let effect = adw::ComboRow::builder().title("Effect").model(&gtk::StringList::new(&EFFECTS)).build();

    let dialog = gtk::ColorDialog::builder().with_alpha(false).build();
    let color = gtk::ColorDialogButton::new(Some(dialog));
    color.set_rgba(&gdk::RGBA::new(0.0, 0.72, 1.0, 1.0));
    color.set_valign(gtk::Align::Center);
    let color_row = adw::ActionRow::builder().title("Color").build();
    color_row.add_suffix(&color);
    color_row.set_activatable_widget(Some(&color));

    // Color only matters for Static and Breathe.
    let cr = color_row.clone();
    effect.connect_selected_notify(move |e| cr.set_sensitive(e.selected() <= 1));

    let apply = adw::ButtonRow::builder().title("Apply lighting").build();
    apply.add_css_class("suggested-action");
    let (u, node, e, c) = (ui.clone(), dev.node.clone(), effect.clone(), color.clone());
    apply.connect_activated(move |_| {
        let rgba = c.rgba();
        let rgb = [(rgba.red() * 255.0) as u8, (rgba.green() * 255.0) as u8, (rgba.blue() * 255.0) as u8];
        let effect = match e.selected() {
            0 => Effect::Static(rgb),
            1 => Effect::Breathe { color: rgb, period_ms: 3000, intensity: 100 },
            2 => Effect::Cycle { period_ms: 5000, intensity: 100 },
            3 => Effect::Wave { period_ms: 3000, intensity: 100, direction: 1 },
            _ => Effect::Off,
        };
        let _ = u.cmd.send(Cmd::Light { node: node.clone(), effect });
    });

    let release = adw::ButtonRow::builder().title("Give lighting back to the device").build();
    let (u, node) = (ui.clone(), dev.node.clone());
    release.connect_activated(move |_| {
        let _ = u.cmd.send(Cmd::ReleaseLight { node: node.clone() });
    });

    group.add(&effect);
    group.add(&color_row);
    group.add(&apply);
    group.add(&release);
    group
}
