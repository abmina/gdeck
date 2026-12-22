//! Version line under the device list, and the About window.

use crate::Ui;
use adw::prelude::*;
use std::rc::Rc;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const YEAR: &str = "2026";

/// "gdeck 0.1.0 · 2026 · About", for the bottom of the device list.
pub fn footer() -> (gtk::Box, gtk::Button) {
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    bar.set_halign(gtk::Align::Center);
    bar.set_margin_top(6);
    bar.set_margin_bottom(6);
    let label = gtk::Label::new(Some(&format!("gdeck {VERSION} \u{b7} {YEAR}")));
    label.add_css_class("dim-label");
    label.add_css_class("caption");
    let about = gtk::Button::with_label("About");
    about.add_css_class("flat");
    about.add_css_class("caption");
    about.set_tooltip_text(Some("About gdeck"));
    bar.append(&label);
    bar.append(&about);
    (bar, about)
}

pub fn show(ui: &Rc<Ui>, parent: &impl IsA<gtk::Widget>) {
    let dialog = adw::AboutDialog::builder()
        .application_name("gdeck")
        .application_icon(crate::APP_ID)
        .version(VERSION)
        .developer_name("The gdeck contributors")
        .copyright(format!("\u{a9} {YEAR} The gdeck contributors"))
        .license_type(gtk::License::Gpl30)
        .comments(
            "Control Logitech G keyboards, mice and headsets on Linux: lighting and animations, \
             G-key macros, battery, and device settings.\n\n\
             gdeck talks to the devices directly (HID++ 2.0 and Centurion over hidraw), \
             so no Logitech software is needed. Lighting goes back to the devices when gdeck quits.",
        )
        .debug_info(debug_info(ui))
        .debug_info_filename("gdeck-debug-info.txt")
        .build();
    dialog.add_legal_section(
        "Trademarks",
        None,
        gtk::License::Custom,
        Some(
            "Logitech, Logitech G, LIGHTSPEED and G HUB are trademarks of Logitech. \
             gdeck is an independent project and is not affiliated with or endorsed by Logitech.",
        ),
    );
    dialog.present(Some(parent));
}

/// Plain-text facts that help when something doesn't work.
fn debug_info(ui: &Rc<Ui>) -> String {
    let mut out = format!("gdeck {VERSION}\n");
    let read = |p: &str| std::fs::read_to_string(p).map(|s| s.trim().to_string()).unwrap_or_else(|_| "?".into());
    out += &format!("Kernel: {}\n", read("/proc/sys/kernel/osrelease"));
    let os = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let pretty = os.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=")).unwrap_or("?").trim_matches('"').to_string();
    out += &format!("System: {pretty}\n");
    let env = |k: &str| std::env::var(k).unwrap_or_else(|_| "?".into());
    out += &format!("Desktop: {} ({})\n", env("XDG_CURRENT_DESKTOP"), env("XDG_SESSION_TYPE"));
    out += &format!(
        "GTK {}.{}.{}, libadwaita {}.{}.{}\n",
        gtk::major_version(),
        gtk::minor_version(),
        gtk::micro_version(),
        adw::major_version(),
        adw::minor_version(),
        adw::micro_version()
    );
    let exists = |p: &str| if std::path::Path::new(p).exists() { "installed" } else { "not installed" };
    out += &format!("udev rule 60-gdeck.rules: {}\n", exists("/etc/udev/rules.d/60-gdeck.rules"));
    out += &format!("G-key remap 70-gdeck-gkeys.hwdb: {}\n", exists("/etc/udev/hwdb.d/70-gdeck-gkeys.hwdb"));
    let uinput = std::fs::OpenOptions::new().write(true).open("/dev/uinput").is_ok();
    out += &format!("Virtual keyboard (/dev/uinput): {}\n", if uinput { "usable" } else { "no access" });
    out += &format!("Settings: {}\n", gtk::glib::user_config_dir().join("gdeck").display());

    out += "\nDevices:\n";
    let devices = ui.devices.borrow();
    if devices.is_empty() {
        out += "  none found\n";
    }
    for d in devices.iter() {
        let link = crate::link_text(d.link).map(|l| format!(", {l}")).unwrap_or_default();
        out += &format!("  {} ({:?}, {}{link})", d.name, d.kind, d.node.display());
        match (&d.error, &d.battery) {
            (Some(e), _) => out += &format!(": offline, {e}"),
            (None, Some(Ok(b))) => out += &format!(": battery {}", b.text()),
            _ => {}
        }
        if !d.led_ids.is_empty() {
            out += &format!(", {} LEDs", d.led_ids.len());
        }
        out += "\n";
    }
    out
}
