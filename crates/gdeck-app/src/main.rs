mod about;
mod animations;
mod gkeys;
mod gkeys_page;
mod lighting_panel;
mod painter;
mod theme;
mod tray;
mod worker;

use adw::prelude::*;
use gdeck_core::settings::Value;
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;
use worker::{Cmd, DeviceView, Event, Kind};

pub(crate) const APP_ID: &str = "io.github.gdeck";

enum Control {
    Spin(adw::SpinRow),
    Switch(adw::SwitchRow),
    Text(gtk::Label),
}

pub(crate) struct Ui {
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

    // `--background`: start in the tray without opening the window (login).
    let mut args: Vec<String> = std::env::args().collect();
    let background = args.iter().any(|a| a == "--background");
    args.retain(|a| a != "--background");

    let w = worker.clone();
    app.connect_activate(move |app| {
        // Launched again while running (menu, tray, second start): show the window.
        if let Some(win) = app.windows().first() {
            win.present();
            return;
        }
        theme::apply();
        // Typed text (G-key macros) follows the desktop's keyboard layout.
        if let Some(display) = gtk::gdk::Display::default() {
            gkeys::learn_layout(&display);
        }
        start_tray(app);
        let (ev_tx, ev_rx) = async_channel::unbounded();
        let (cmd, handle) = worker::spawn(ev_tx);
        *w.borrow_mut() = Some((cmd.clone(), handle));
        let has_tray = TRAY.with(|t| t.borrow().is_some());
        build_window(app, cmd, ev_rx, !(background && has_tray));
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
    app.run_with_args(&args)
}

thread_local! {
    /// The status area icon, when the desktop has one.
    static TRAY: RefCell<Option<tray::Handle>> = const { RefCell::new(None) };
    /// Keeps the app running while its window is hidden.
    static HOLD: RefCell<Option<gtk::gio::ApplicationHoldGuard>> = const { RefCell::new(None) };
    /// The window's state, for tray actions.
    static UI: RefCell<Option<Rc<Ui>>> = const { RefCell::new(None) };
}

/// Put gdeck in the status area and handle what its menu asks for.
fn start_tray(app: &adw::Application) {
    let (tx, rx) = async_channel::unbounded();
    let Some(handle) = tray::spawn(tx) else { return };
    TRAY.with(|t| t.replace(Some(handle)));
    HOLD.with(|h| h.replace(Some(app.hold())));
    let app = app.clone();
    glib::spawn_future_local(async move {
        while let Ok(cmd) = rx.recv().await {
            let win = app.windows().first().cloned();
            match cmd {
                tray::TrayCmd::Toggle => match win {
                    Some(w) if w.is_visible() && w.is_active() => w.set_visible(false),
                    Some(w) => w.present(),
                    None => {}
                },
                tray::TrayCmd::Show => {
                    if let Some(w) = win {
                        w.present();
                    }
                }
                tray::TrayCmd::Quit => app.quit(),
                tray::TrayCmd::Refresh => {
                    if let Some(ui) = UI.with(|u| u.borrow().clone()) {
                        let _ = ui.cmd.send(Cmd::Refresh);
                    }
                }
                tray::TrayCmd::Onboard { node, on } => {
                    if let Some(ui) = UI.with(|u| u.borrow().clone()) {
                        lighting_panel::set_onboard(&ui.cmd, &node, on);
                    }
                }
                tray::TrayCmd::Effect { node, kind } => {
                    if let Some(ui) = UI.with(|u| u.borrow().clone()) {
                        lighting_panel::choose(&ui.cmd, &node, kind);
                        // The device's page on screen shows the new choice.
                        let shown = ui.devices.borrow().get(ui.selected.get()).is_some_and(|d| d.node == node);
                        if shown {
                            show_device(&ui);
                        }
                    }
                }
            }
        }
    });
}

/// Tell the tray what the device list shows.
fn update_tray(ui: &Ui) {
    let lines: Vec<tray::DeviceLine> = ui
        .devices
        .borrow()
        .iter()
        .map(|d| {
            let lighting = d.has_lighting && d.error.is_none();
            tray::DeviceLine {
                node: d.node.clone(),
                name: d.name.clone(),
                status: match (&d.error, &d.battery) {
                    (Some(_), _) => "asleep or offline".into(),
                    (None, Some(Ok(b))) => format!("battery {}", b.text()),
                    _ => "connected".into(),
                },
                presets: if lighting { d.effects.clone() } else { vec![] },
                animations: if lighting && d.kind == Kind::Keyboard && !d.led_ids.is_empty() {
                    gdeck_core::lighting::EffectKind::ANIMATIONS.to_vec()
                } else {
                    vec![]
                },
                onboard: !lighting_panel::is_host(&d.node),
                current: lighting_panel::current(&d.node),
            }
        })
        .collect();
    TRAY.with(|t| {
        if let Some(h) = t.borrow().as_ref() {
            tray::set_devices(h, lines);
        }
    });
}

fn build_window(app: &adw::Application, cmd: mpsc::Sender<Cmd>, events: async_channel::Receiver<Event>, show: bool) {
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
    let (footer, about_button) = about::footer();
    sidebar_view.add_bottom_bar(&footer);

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

    // Taskbar and window icon: io.github.gdeck from the icon theme
    // (data/icons, installed by data/install.sh).
    gtk::Window::set_default_icon_name(APP_ID);
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("gdeck")
        .icon_name(APP_ID)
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

    UI.with(|u| u.replace(Some(ui.clone())));
    let u = ui.clone();
    about_button.connect_clicked(move |b| about::show(&u, b));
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
            let refresh_tray = matches!(ev, Event::Devices(_) | Event::Battery { .. } | Event::LightControl { .. });
            handle_event(&u, ev);
            if refresh_tray {
                update_tray(&u);
            }
        }
    });

    // With a tray icon, closing the window only hides it; gdeck keeps running.
    window.connect_close_request(|w| {
        if TRAY.with(|t| t.borrow().is_some()) {
            w.set_visible(false);
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });

    if show {
        window.present();
    }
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
            lighting_panel::reset_host();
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
        Event::LightControl { node, host } => lighting_panel::set_host(&node, host),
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
        if d.error.is_none() {
            if let Some(icon) = link_icon(d.link) {
                suffix.append(&icon);
            }
        }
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

pub(crate) fn link_text(link: gdeck_core::Link) -> Option<&'static str> {
    match link {
        gdeck_core::Link::Cable => Some("USB cable"),
        gdeck_core::Link::Receiver => Some("LIGHTSPEED receiver"),
        gdeck_core::Link::Other => None,
    }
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
        let page = placeholder(
            &format!("{} isn't answering", dev.name),
            &format!("It is switched off or asleep. It shows up here by itself once it is on and awake.\n\n({err})"),
        );
        page.set_icon_name(Some(icon_for(dev.kind)));
        ui.content.set_content(Some(&page));
        return;
    }

    ui.updating.set(true);
    ui.page_controls.borrow_mut().clear();
    let settings = adw::PreferencesGroup::builder().title("Settings").valign(gtk::Align::Start).build();
    *ui.page_battery.borrow_mut() = None;
    if let Some(text) = link_text(dev.link) {
        settings.add(&info_row("Connection", text));
    }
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
    // Device control: who runs the device (onboard memory or gdeck) and key remapping.
    let control = adw::PreferencesGroup::builder().title("Device control").valign(gtk::Align::Start).build();
    let mut lighting = None;
    if dev.has_lighting {
        let (group, onboard) = lighting_panel::group(ui.cmd.clone(), dev);
        group.set_valign(gtk::Align::Start);
        control.add(&onboard);
        lighting = Some(group);
    }
    for s in &dev.settings {
        if s.key == "custom-assignment" {
            control.add(&setting_row(ui, dev, s));
        } else {
            settings.add(&setting_row(ui, dev, s));
        }
    }
    // Device control and Settings stack on narrow windows and sit side by side
    // on wide ones; Lighting spans the full width below them.
    let columns = gtk::Box::new(gtk::Orientation::Vertical, 24);
    if dev.has_lighting || dev.settings.iter().any(|s| s.key == "custom-assignment") {
        columns.append(&control);
    }
    columns.append(&settings);
    let body = gtk::Box::new(gtk::Orientation::Vertical, 24);
    body.set_margin_top(24);
    body.set_margin_bottom(24);
    body.set_margin_start(12);
    body.set_margin_end(12);
    // One tab each: Device (control and settings), G-Key Macros, Lighting.
    let stack = adw::ViewStack::new();
    stack.set_vhomogeneous(false);
    stack.add_titled_with_icon(&columns, Some("device"), "Device", "preferences-system-symbolic");
    if dev.kind == Kind::Keyboard {
        stack.add_titled_with_icon(&gkeys_page::page(ui.toasts.clone()), Some("gkeys"), "G-Key Macros", "input-keyboard-symbolic");
    }
    if let Some(presets) = lighting {
        stack.add_titled_with_icon(&lighting_section(ui, dev, presets), Some("lighting"), "Lighting", "weather-clear-night-symbolic");
    }
    let tab = DEVICE_TAB.with(|t| t.borrow().clone());
    if stack.child_by_name(&tab).is_some() {
        stack.set_visible_child_name(&tab);
    }
    stack.connect_visible_child_name_notify(|st| {
        // A page being taken down also changes its visible tab; only clicks count.
        if !st.is_mapped() {
            return;
        }
        if let Some(name) = st.visible_child_name() {
            DEVICE_TAB.with(|t| *t.borrow_mut() = name.to_string());
        }
    });
    if stack.pages().n_items() > 1 {
        let tabs = adw::InlineViewSwitcher::builder()
            .stack(&stack)
            .display_mode(adw::InlineViewSwitcherDisplayMode::Both)
            .halign(gtk::Align::Center)
            .build();
        body.append(&tabs);
    }
    body.append(&stack);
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

thread_local! {
    /// Device page tab last shown (device, gkeys, lighting).
    static DEVICE_TAB: RefCell<String> = RefCell::new("device".into());
}

thread_local! {
    /// Lighting tab last shown, kept across page switches.
    static LIGHTING_TAB: RefCell<String> = RefCell::new("presets".into());
}

/// Lighting, in G Hub's three tabs when the device has per-key LEDs:
/// Presets (effects), Freestyle (per-key painting), Animations.
fn lighting_section(ui: &Rc<Ui>, dev: &DeviceView, presets: adw::PreferencesGroup) -> gtk::Widget {
    let section = gtk::Box::new(gtk::Orientation::Vertical, 12);
    // Freestyle and Animations draw the keyboard layout: keyboards only.
    if dev.kind != Kind::Keyboard || dev.led_ids.is_empty() {
        section.append(&presets);
        return section.upcast();
    }

    let stack = adw::ViewStack::new();
    stack.set_vhomogeneous(false);
    stack.add_titled(&presets, Some("presets"), "Presets");
    stack.add_titled(&painter::group(ui.cmd.clone(), dev), Some("freestyle"), "Freestyle");
    let animations = lighting_panel::animations_group(ui.cmd.clone(), dev);
    stack.add_titled(&animations, Some("animations"), "Animations");
    LIGHTING_TAB.with(|t| stack.set_visible_child_name(&t.borrow()));
    stack.connect_visible_child_name_notify(|st| {
        if !st.is_mapped() {
            return;
        }
        if let Some(name) = st.visible_child_name() {
            LIGHTING_TAB.with(|t| *t.borrow_mut() = name.to_string());
        }
    });

    let tabs = adw::InlineViewSwitcher::builder().stack(&stack).halign(gtk::Align::Start).build();
    section.append(&tabs);
    section.append(&stack);
    section.upcast()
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
/// How a device is connected, in the theme's cyan-to-magenta gradient (as the
/// battery bars). The shape comes from the user's own picture in
/// ~/.config/gdeck/icons/<lightspeed|usb>.png when there is one (kept out of
/// the repository: gdeck ships no vendor logos); otherwise it is drawn here:
/// signal arcs for wireless, a USB plug for a cable.
fn link_icon(link: gdeck_core::Link) -> Option<gtk::Widget> {
    let (tip, file) = match link {
        gdeck_core::Link::Receiver => ("Wireless (LIGHTSPEED)", "lightspeed.png"),
        gdeck_core::Link::Cable => ("USB cable", "usb.png"),
        gdeck_core::Link::Other => return None,
    };
    let shape = icon_mask(&glib::user_config_dir().join("gdeck").join("icons").join(file));
    let width = match &shape {
        // Keep the picture's aspect at 16 px high.
        Some(m) => (16.0 * m.width() as f64 / m.height().max(1) as f64).round() as i32,
        None => 16,
    };
    let area = gtk::DrawingArea::builder().content_width(width).content_height(16).valign(gtk::Align::Center).build();
    area.set_tooltip_text(Some(tip));
    area.set_draw_func(move |_, cr, w, h| {
        let (w, h) = (w as f64, h as f64);
        let grad = gtk::cairo::LinearGradient::new(0.0, 0.0, w, h);
        grad.add_color_stop_rgb(0.0, 0.0, 0.882, 1.0); // --gd-cyan
        grad.add_color_stop_rgb(1.0, 1.0, 0.184, 0.824); // --gd-magenta
        let _ = cr.set_source(&grad);
        if let Some(mask) = &shape {
            // The picture's alpha decides where the gradient shows.
            let k = (w / mask.width() as f64).min(h / mask.height() as f64);
            cr.translate((w - mask.width() as f64 * k) / 2.0, (h - mask.height() as f64 * k) / 2.0);
            cr.scale(k, k);
            let _ = cr.mask_surface(mask, 0.0, 0.0);
            return;
        }
        // 16x16 grid, scaled to the allocated size.
        cr.scale(w / 16.0, h / 16.0);
        cr.set_line_cap(gtk::cairo::LineCap::Round);
        cr.set_line_width(1.7);
        if link == gdeck_core::Link::Cable {
            // Plug: contacts, body, cord.
            cr.rectangle(5.5, 1.0, 5.0, 4.0);
            let _ = cr.stroke();
            cr.rectangle(4.0, 5.0, 8.0, 5.5);
            let _ = cr.fill();
            cr.move_to(8.0, 10.5);
            cr.line_to(8.0, 15.0);
            let _ = cr.stroke();
        } else {
            use std::f64::consts::PI;
            for r in [3.5, 7.0, 10.5] {
                cr.new_sub_path();
                cr.arc(8.0, 13.5, r, -PI * 0.78, -PI * 0.22);
                let _ = cr.stroke();
            }
            cr.arc(8.0, 13.5, 1.3, 0.0, 2.0 * PI);
            let _ = cr.fill();
        }
    });
    Some(area.upcast())
}

/// A picture as a cairo surface, to use its alpha as a mask. None if missing.
fn icon_mask(path: &std::path::Path) -> Option<gtk::cairo::ImageSurface> {
    if !path.is_file() {
        return None;
    }
    let tex = gtk::gdk::Texture::from_filename(path).ok()?;
    let (w, h) = (tex.width(), tex.height());
    let stride = w as usize * 4;
    let mut data = vec![0u8; stride * h as usize];
    // GDK downloads in cairo's ARGB32 layout.
    tex.download(&mut data, stride);
    gtk::cairo::ImageSurface::create_for_data(data, gtk::cairo::Format::ARgb32, w, h, stride as i32).ok()
}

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

