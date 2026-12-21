//! Device thread. Owns every open device so the window never blocks on I/O.
//! The window sends `Cmd`s and receives `Event`s.

use gdeck_core::lighting::{self, Effect, HeadsetEffectRaw};
use gdeck_core::settings::{self, Charging, Value};
use gdeck_core::{Device, Protocol, discover};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Fallback battery re-read; changes normally arrive instantly as device events.
const BATTERY_POLL: Duration = Duration::from_secs(60);
/// Longest wait for device events before checking for window commands again.
const EVENT_WAIT: Duration = Duration::from_millis(100);
/// How often it checks for devices appearing or disappearing (e.g. a cable
/// plugged in switches a mouse from the receiver to a direct USB connection).
const HOTPLUG_POLL: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Mouse,
    Keyboard,
    Headset,
    Other,
}

#[derive(Debug, Clone)]
pub struct SettingView {
    pub key: String,
    pub label: String,
    pub value: Result<Value, String>,
    pub writable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatteryView {
    pub percent: u8,
    /// On external power: charging, almost full, or full while still plugged in.
    pub plugged: bool,
    pub status: &'static str,
}

impl BatteryView {
    pub fn text(&self) -> String {
        if self.status.is_empty() { format!("{}%", self.percent) } else { format!("{}%, {}", self.percent, self.status) }
    }
}

#[derive(Debug, Clone)]
pub struct DeviceView {
    pub node: PathBuf,
    pub name: String,
    pub kind: Kind,
    /// Set when the device could not be opened (asleep, offline).
    pub error: Option<String>,
    pub battery: Option<Result<BatteryView, String>>,
    pub settings: Vec<SettingView>,
    pub has_lighting: bool,
}

pub enum Cmd {
    Refresh,
    Set { node: PathBuf, key: String, value: String },
    Light { node: PathBuf, effect: Effect },
    ReleaseLight { node: PathBuf },
    Shutdown,
}

pub enum Event {
    Devices(Vec<DeviceView>),
    SettingChanged { node: PathBuf, key: String, result: Result<Value, String> },
    Lighting { node: PathBuf, result: Result<String, String> },
    Battery { node: PathBuf, battery: BatteryView },
}

/// What we changed on a device to control its lighting, so it can be undone.
struct Claim {
    headset_effect: Option<HeadsetEffectRaw>,
    dpi: Option<i32>,
}

struct Slot {
    dev: Device,
    claim: Option<Claim>,
}

pub fn spawn(events: async_channel::Sender<Event>) -> (mpsc::Sender<Cmd>, std::thread::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel();
    let handle = std::thread::spawn(move || run(rx, events));
    (tx, handle)
}

fn run(rx: mpsc::Receiver<Cmd>, events: async_channel::Sender<Event>) {
    let mut slots: Vec<Slot> = Vec::new();
    let mut views: Vec<DeviceView> = Vec::new();
    refresh(&mut slots, &mut views);
    let _ = events.send_blocking(Event::Devices(views.clone()));

    let mut nodes = hidraw_nodes();
    let mut next_battery = Instant::now() + BATTERY_POLL;
    let mut next_hotplug = Instant::now() + HOTPLUG_POLL;
    loop {
        // 1. Commands from the window.
        let cmd = match rx.try_recv() {
            Ok(cmd) => Some(cmd),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => break,
        };

        let Some(cmd) = cmd else {
            // 2. Events the devices send by themselves; wait briefly so commands stay responsive.
            let fds: Vec<_> = slots.iter().map(|s| s.dev.raw_fd()).collect();
            let backlog = slots.iter().any(|s| s.dev.has_backlog());
            let wait = if backlog { Duration::ZERO } else { EVENT_WAIT };
            let ready = gdeck_core::hidraw::poll_readable(&fds, wait);
            for (i, ready) in ready.into_iter().enumerate() {
                if ready || slots[i].dev.has_backlog() {
                    handle_device_events(&mut slots[i], &mut views, &events);
                }
            }

            // 3. Fallback timers.
            let now = Instant::now();
            if now >= next_hotplug {
                let current = hidraw_nodes();
                if current != nodes {
                    // Give the kernel a moment to finish setting the new device up.
                    std::thread::sleep(Duration::from_millis(1500));
                    nodes = hidraw_nodes();
                    refresh(&mut slots, &mut views);
                    let _ = events.send_blocking(Event::Devices(views.clone()));
                    next_battery = Instant::now() + BATTERY_POLL;
                }
                next_hotplug = Instant::now() + HOTPLUG_POLL;
            }
            if now >= next_battery {
                poll_batteries(&mut slots, &mut views, &events);
                next_battery = Instant::now() + BATTERY_POLL;
            }
            continue;
        };
        match cmd {
            Cmd::Refresh => {
                refresh(&mut slots, &mut views);
                let _ = events.send_blocking(Event::Devices(views.clone()));
            }
            Cmd::Set { node, key, value } => {
                let result = match slots.iter_mut().find(|s| s.dev.hidraw.node == node) {
                    Some(s) => settings::write(&mut s.dev, &key, &value).map_err(|e| e.to_string()),
                    None => Err("device is no longer connected".into()),
                };
                let _ = events.send_blocking(Event::SettingChanged { node, key, result });
            }
            Cmd::Light { node, effect } => {
                let result = match slots.iter_mut().find(|s| s.dev.hidraw.node == node) {
                    Some(s) => apply_light(s, &effect),
                    None => Err("device is no longer connected".into()),
                };
                let _ = events.send_blocking(Event::Lighting { node, result });
            }
            Cmd::ReleaseLight { node } => {
                let result = match slots.iter_mut().find(|s| s.dev.hidraw.node == node) {
                    Some(s) => release_light(s)
                        .map(|_| "Lighting handed back to the device".to_string())
                        .map_err(|e| e.to_string()),
                    None => Err("device is no longer connected".into()),
                };
                let _ = events.send_blocking(Event::Lighting { node, result });
            }
            Cmd::Shutdown => break,
        }
    }
    // Leave every device the way the firmware expects it.
    for s in &mut slots {
        let _ = release_light(s);
    }
}

/// Process everything a device sent by itself.
fn handle_device_events(slot: &mut Slot, views: &mut [DeviceView], events: &async_channel::Sender<Event>) {
    let node = slot.dev.hidraw.node.clone();
    while let Ok(Some(ev)) = slot.dev.next_event(Duration::ZERO) {
        // Settings changed on the device itself (DPI buttons, brightness key, ...).
        for &key in settings::settings_affected_by(&ev) {
            let Some(v) = views.iter_mut().find(|v| v.node == node) else { break };
            let Some(s) = v.settings.iter_mut().find(|s| s.key == key) else { continue };
            if let Ok(value) = settings::read_one(&mut slot.dev, key) {
                s.value = Ok(value.clone());
                let _ = events.send_blocking(Event::SettingChanged { node: node.clone(), key: key.into(), result: Ok(value) });
            }
        }
        let battery = match &ev {
            gdeck_core::Event::Connection(true) => {
                // Back from deep sleep or reconnected: re-read the battery.
                settings::battery(&mut slot.dev).and_then(|r| r.ok())
            }
            gdeck_core::Event::Connection(false) => None,
            e @ gdeck_core::Event::Feature { .. } => settings::battery_from_event(e),
        };
        if let Some(b) = battery.map(battery_view) {
            if let Some(v) = views.iter_mut().find(|v| v.node == node) {
                if v.battery.as_ref().and_then(|r| r.as_ref().ok()) != Some(&b) {
                    v.battery = Some(Ok(b.clone()));
                    let _ = events.send_blocking(Event::Battery { node: node.clone(), battery: b });
                }
            }
        }
    }
}

/// Logitech hidraw nodes currently present (cheap: reads sysfs only).
fn hidraw_nodes() -> Vec<PathBuf> {
    gdeck_core::hidraw::enumerate(Some(gdeck_core::hidraw::LOGITECH_VID)).into_iter().map(|i| i.node).collect()
}

/// Re-read every battery and report the ones that changed. A device that doesn't
/// answer (asleep) keeps its last known value.
fn poll_batteries(slots: &mut [Slot], views: &mut [DeviceView], events: &async_channel::Sender<Event>) {
    for s in slots.iter_mut() {
        let Some(Ok(b)) = settings::battery(&mut s.dev).map(|r| r.map(battery_view)) else { continue };
        let Some(v) = views.iter_mut().find(|v| v.node == s.dev.hidraw.node) else { continue };
        if v.battery.as_ref().and_then(|r| r.as_ref().ok()) != Some(&b) {
            v.battery = Some(Ok(b.clone()));
            let _ = events.send_blocking(Event::Battery { node: v.node.clone(), battery: b });
        }
    }
}

fn battery_view(b: settings::Battery) -> BatteryView {
    let (plugged, status) = match b.charging {
        Charging::Discharging => (false, ""),
        Charging::Charging => (true, "charging"),
        Charging::SlowCharging => (true, "charging slowly"),
        Charging::AlmostFull => (true, "almost full"),
        Charging::Full => (true, "fully charged"),
        Charging::Error(_) => (false, "battery error"),
    };
    BatteryView { percent: b.percent, plugged, status }
}

fn refresh(slots: &mut Vec<Slot>, views: &mut Vec<DeviceView>) {
    // Hand lighting back before reopening, so nothing stays claimed by a stale handle.
    for s in slots.iter_mut() {
        let _ = release_light(s);
    }
    slots.clear();
    views.clear();
    for p in discover() {
        match p.result {
            Ok(mut dev) => {
                views.push(view(&mut dev));
                slots.push(Slot { dev, claim: None });
            }
            Err(e) => views.push(DeviceView {
                node: p.hidraw.node.clone(),
                name: p.hidraw.name.trim_start_matches("Logitech ").split(" - ").next().unwrap_or_default().to_string(),
                kind: Kind::Other,
                error: Some(e.to_string()),
                battery: None,
                settings: vec![],
                has_lighting: false,
            }),
        }
    }
}

fn kind_of(dev: &Device) -> Kind {
    if dev.protocol() == Protocol::Centurion {
        Kind::Headset
    } else if dev.feature(0x2201).is_some() || dev.feature(0x2202).is_some() {
        Kind::Mouse
    } else if dev.feature(0x4540).is_some() || dev.feature(0x1B05).is_some() || dev.feature(0x40A0).is_some() {
        Kind::Keyboard
    } else {
        Kind::Other
    }
}

fn view(dev: &mut Device) -> DeviceView {
    let battery = settings::battery(dev).map(|b| b.map(battery_view).map_err(|e| e.to_string()));
    let settings = settings::read_all(dev)
        .into_iter()
        .map(|s| SettingView { key: s.key, label: s.label, value: s.value.map_err(|e| e.to_string()), writable: s.writable })
        .collect();
    DeviceView {
        node: dev.hidraw.node.clone(),
        name: dev.name.clone(),
        kind: kind_of(dev),
        error: None,
        battery,
        settings,
        has_lighting: dev.feature(0x8071).is_some() || dev.feature(0x0621).is_some(),
    }
}

fn apply_light(s: &mut Slot, effect: &Effect) -> Result<String, String> {
    let dev = &mut s.dev;
    let headset = dev.feature(0x0621).is_some();
    let zones = if headset { vec![] } else { lighting::zones(dev).map_err(|e| e.to_string())? };

    if s.claim.is_none() {
        // Remember what taking control changes, so release can undo it.
        let headset_effect = if headset { Some(lighting::headset_effect(dev).map_err(|e| e.to_string())?) } else { None };
        let dpi = match settings::read_one(dev, "dpi") {
            Ok(Value::Int { value, .. }) => Some(value),
            _ => None,
        };
        lighting::claim(dev).map_err(|e| e.to_string())?;
        s.claim = Some(Claim { headset_effect, dpi });
    }

    if headset {
        let raw = lighting::encode_headset_effect(effect).map_err(|e| e.to_string())?;
        lighting::set_headset_effect(dev, &raw).map_err(|e| e.to_string())?;
        return Ok(format!("{} applied", effect.name()));
    }
    // Zones that lack the effect (e.g. Wave on a logo) are left as they are.
    let mut skipped = Vec::new();
    let mut applied = 0;
    for z in &zones {
        match lighting::set_zone_effect(dev, z, effect, false) {
            Ok(()) => applied += 1,
            Err(_) => skipped.push(z.location_name()),
        }
    }
    if applied == 0 {
        return Err(format!("{} isn't supported on this device", effect.name()));
    }
    if skipped.is_empty() {
        Ok(format!("{} applied", effect.name()))
    } else {
        Ok(format!("{} applied (not supported on: {})", effect.name(), skipped.join(", ")))
    }
}

fn release_light(s: &mut Slot) -> gdeck_core::Result<()> {
    let Some(claim) = s.claim.take() else { return Ok(()) };
    if let Some(orig) = claim.headset_effect {
        let _ = lighting::set_headset_effect(&mut s.dev, &orig);
    }
    lighting::release(&mut s.dev)?;
    if let Some(dpi) = claim.dpi {
        // Re-entering onboard mode resets the DPI step; put the user's DPI back.
        let _ = settings::set_dpi(&mut s.dev, dpi);
    }
    Ok(())
}
