//! Status area (tray) icon, so gdeck keeps running with its window closed:
//! lighting, animations, idle dimming and battery updates stay active.
//!
//! Uses the StatusNotifierItem D-Bus protocol (Cinnamon's xapp-sn-watcher,
//! KDE, and GNOME with the AppIndicator extension). The tray runs on its own
//! thread and talks to the window through a channel.

use gdeck_core::lighting::EffectKind;
use ksni::blocking::TrayMethods;
use ksni::menu::{CheckmarkItem, MenuItem, RadioGroup, RadioItem, StandardItem, SubMenu};
use std::path::PathBuf;

/// What the tray asks the window side to do.
pub enum TrayCmd {
    /// Left click: show the window, or hide it if it is showing.
    Toggle,
    Show,
    Refresh,
    Onboard { node: PathBuf, on: bool },
    Effect { node: PathBuf, kind: EffectKind },
    /// Hand lighting back to every device, then exit.
    Quit,
}

/// One device in the menu and tooltip.
#[derive(Clone)]
pub struct DeviceLine {
    pub node: PathBuf,
    pub name: String,
    pub status: String,
    /// Preset effects it offers (empty: no lighting control).
    pub presets: Vec<EffectKind>,
    /// gdeck's animations, for devices with per-key lighting.
    pub animations: Vec<EffectKind>,
    pub onboard: bool,
    /// What gdeck shows on it, when Onboard mode is off.
    pub current: Option<EffectKind>,
}

pub struct GdeckTray {
    tx: async_channel::Sender<TrayCmd>,
    devices: Vec<DeviceLine>,
}

pub type Handle = ksni::blocking::Handle<GdeckTray>;

/// Start the tray icon. None when the desktop has no status area.
pub fn spawn(tx: async_channel::Sender<TrayCmd>) -> Option<Handle> {
    match (GdeckTray { tx, devices: Vec::new() }).spawn() {
        Ok(h) => Some(h),
        Err(e) => {
            eprintln!("gdeck: no tray icon ({e}); closing the window will quit");
            None
        }
    }
}

/// Show these devices in the menu and tooltip.
pub fn set_devices(handle: &Handle, devices: Vec<DeviceLine>) {
    handle.update(move |t| t.devices = devices);
}

/// Menu labels treat "_" as an access key marker.
fn label(s: &str) -> String {
    s.replace('_', "__")
}

fn send(t: &GdeckTray, cmd: TrayCmd) {
    let _ = t.tx.send_blocking(cmd);
}

/// Radio list of effects; picking one turns Onboard mode off and shows it.
fn effect_group(d: &DeviceLine, kinds: &[EffectKind]) -> MenuItem<GdeckTray> {
    let selected = if d.onboard { None } else { d.current.and_then(|c| kinds.iter().position(|k| *k == c)) };
    let (node, kinds_owned) = (d.node.clone(), kinds.to_vec());
    RadioGroup {
        // Out of range: nothing checked (Onboard mode on, or the other list).
        selected: selected.unwrap_or(usize::MAX),
        select: Box::new(move |t: &mut GdeckTray, i| {
            if let Some(&kind) = kinds_owned.get(i) {
                send(t, TrayCmd::Effect { node: node.clone(), kind });
            }
        }),
        options: kinds.iter().map(|k| RadioItem { label: label(k.label()), ..Default::default() }).collect(),
    }
    .into()
}

fn heading(text: &str) -> MenuItem<GdeckTray> {
    StandardItem { label: text.into(), enabled: false, ..Default::default() }.into()
}

impl ksni::Tray for GdeckTray {
    fn id(&self) -> String {
        "gdeck".into()
    }

    fn title(&self) -> String {
        "gdeck".into()
    }

    fn icon_name(&self) -> String {
        crate::APP_ID.into()
    }

    fn category(&self) -> ksni::Category {
        ksni::Category::Hardware
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        let lines: Vec<String> = self.devices.iter().map(|d| format!("{}: {}", d.name, d.status)).collect();
        ksni::ToolTip {
            title: "gdeck".into(),
            description: if lines.is_empty() { "No devices".into() } else { lines.join("\n") },
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        send(self, TrayCmd::Toggle);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let mut items: Vec<MenuItem<Self>> = vec![
            StandardItem {
                label: "Open gdeck".into(),
                icon_name: crate::APP_ID.into(),
                activate: Box::new(|t: &mut Self| send(t, TrayCmd::Show)),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
        ];

        // A device: its status, and a lighting submenu when gdeck controls its lighting.
        for d in &self.devices {
            let title = label(&format!("{}  ·  {}", d.name, d.status));
            if d.presets.is_empty() {
                items.push(heading(&title));
                continue;
            }
            let node = d.node.clone();
            let onboard = d.onboard;
            let mut sub: Vec<MenuItem<Self>> = vec![
                CheckmarkItem {
                    label: "Onboard mode".into(),
                    checked: d.onboard,
                    activate: Box::new(move |t: &mut Self| send(t, TrayCmd::Onboard { node: node.clone(), on: !onboard })),
                    ..Default::default()
                }
                .into(),
                MenuItem::Separator,
                heading("Presets"),
                effect_group(d, &d.presets),
            ];
            if !d.animations.is_empty() {
                sub.push(MenuItem::Separator);
                sub.push(heading("Animations"));
                sub.push(effect_group(d, &d.animations));
            }
            items.push(SubMenu { label: title, submenu: sub, ..Default::default() }.into());
        }

        items.extend([
            MenuItem::Separator,
            StandardItem {
                label: "Look for devices again".into(),
                icon_name: "view-refresh-symbolic".into(),
                activate: Box::new(|t: &mut Self| send(t, TrayCmd::Refresh)),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Quit gdeck (lighting back to devices)".into(),
                icon_name: "application-exit-symbolic".into(),
                activate: Box::new(|t: &mut Self| send(t, TrayCmd::Quit)),
                ..Default::default()
            }
            .into(),
        ]);
        items
    }
}
