//! Device thread. Owns every open device so the window never blocks on I/O.
//! The window sends `Cmd`s and receives `Event`s.

use gdeck_core::lighting::{self, Effect, EffectKind, HeadsetEffectRaw, Rgb, Zone};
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
/// How often to look again for devices that were asleep or powered off.
const OFFLINE_RETRY: Duration = Duration::from_secs(5);
/// After a headset's dongle says it is back, wait this long before asking it.
const RECONNECT_WAIT: Duration = Duration::from_millis(500);
/// Idle dimming while gdeck owns the LEDs: fade to this brightness...
const DIM_PCT: u8 = 30;
/// ...in this many steps...
const DIM_STEPS: u8 = 8;
/// ...this far apart.
const DIM_INTERVAL: Duration = Duration::from_millis(150);
/// Newly applied lighting stays at full brightness at least this long, even if
/// the device was already idle (you pick colors with the mouse, not the keyboard).
const APPLY_GRACE: Duration = Duration::from_secs(15);
/// How long a keyboard needs in onboard mode after `release()` to tear down a
/// painted 0x8081 per-key buffer before `claim()` takes over for an animation.
const PER_KEY_RESET_WAIT: Duration = Duration::from_millis(1500);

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
    /// Receiver, cable, or neither (headset dongle, unknown).
    pub link: gdeck_core::Link,
    /// Individually addressable LEDs (keys on a keyboard), for the per-key painter.
    pub led_ids: Vec<u8>,
    /// Lighting effects this device can show, for the effect menu.
    pub effects: Vec<EffectKind>,
}

pub enum Cmd {
    Refresh,
    Set { node: PathBuf, key: String, value: String },
    Light { node: PathBuf, effect: Effect },
    ReleaseLight { node: PathBuf },
    /// Paint individual LEDs; `colors` is the full map (every LED the painter knows).
    PerKey { node: PathBuf, colors: Vec<(u8, Rgb)> },
    Shutdown,
}

pub enum Event {
    Devices(Vec<DeviceView>),
    SettingChanged { node: PathBuf, key: String, result: Result<Value, String> },
    Lighting { node: PathBuf, result: Result<String, String> },
    Battery { node: PathBuf, battery: BatteryView },
    /// Whether gdeck (host) or the device itself (onboard) controls the lighting.
    LightControl { node: PathBuf, host: bool },
}

/// What we changed on a device to control its lighting, so it can be undone,
/// plus what we show on it, so it can be dimmed and restored.
struct Claim {
    headset_effect: Option<HeadsetEffectRaw>,
    dpi: Option<i32>,
    zones: Vec<Zone>,
    /// Individually addressable LEDs (empty when the device has none).
    led_ids: Vec<u8>,
    effect: Option<Effect>,
    per_key: Vec<(u8, Rgb)>,
    /// Firmware idle and sleep timeouts in seconds (0 = disabled).
    timers: (u16, u16),
    power: Power,
    /// When lighting was last applied from the window.
    applied_at: Instant,
    /// An idle report arrived during the grace period after applying; ask the
    /// device again at this time.
    recheck_idle_at: Option<Instant>,
    /// Host-drawn animation (Starlight, Echo press), when that effect is on.
    anim: Option<Anim>,
}

/// Where a claimed device is in its idle sequence.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Power {
    Active,
    /// Fading out; `step` of DIM_STEPS done, next step due at `next`.
    Dimming { step: u8, next: Instant, sleep_at: Option<Instant> },
    Idle { sleep_at: Option<Instant> },
    Asleep,
}

struct Slot {
    dev: Device,
    /// Cached static lighting metadata (0x8071 / 0x8081), read once while
    /// unclaimed so `apply_light` doesn't hammer `0x8071 fn 0` while claimed.
    zones: Vec<Zone>,
    led_ids: Vec<u8>,
    timers: (u16, u16),
    /// Deadline until which an onboard hand-back is still clearing a painted
    /// keyboard per-key overlay.
    per_key_dirty_until: Option<Instant>,
    claim: Option<Claim>,
    /// A receiver device that lost its link (switched off or deep asleep). It
    /// keeps its slot, and its lighting, until the receiver says it is back.
    offline: bool,
    /// When to ask a device that came back for its state; and how often that failed.
    reconnect_at: Option<Instant>,
    reconnect_tries: u8,
    /// G-keys held in the last keyboard report, one bit each (bit 0 = G1).
    gkeys: u16,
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
    let mut retry: Option<mpsc::Receiver<(DeviceView, Slot)>> = None;
    let mut next_retry = Instant::now() + OFFLINE_RETRY;
    // Headsets that were switched off, kept open to hear their dongle say
    // when they are back, so they can be looked for at once.
    let mut dormant: Vec<Device> = Vec::new();
    loop {
        // 1. Commands from the window.
        let cmd = match rx.try_recv() {
            Ok(cmd) => Some(cmd),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => break,
        };

        let Some(cmd) = cmd else {
            // 2. Events the devices send by themselves; wait briefly so commands stay responsive.
            let mut fds: Vec<_> = slots.iter().map(|s| s.dev.raw_fd()).collect();
            fds.extend(dormant.iter().map(|d| d.raw_fd()));
            let backlog = slots.iter().any(|s| s.dev.has_backlog());
            let next_frame = slots
                .iter()
                .filter_map(|s| s.claim.as_ref()?.anim.as_ref())
                .filter(|a| !a.is_idle())
                .map(|a| a.next)
                .min();
            let until_frame = next_frame.map_or(EVENT_WAIT, |t| t.saturating_duration_since(Instant::now()));
            let wait = if backlog { Duration::ZERO } else { EVENT_WAIT.min(until_frame) };
            let ready = gdeck_core::hidraw::poll_readable(&fds, wait);
            let mut gone = Vec::new();
            let (ready_slots, ready_dormant) = ready.split_at(slots.len());
            for (i, &ready) in ready_slots.iter().enumerate() {
                if (ready || slots[i].dev.has_backlog()) && handle_device_events(&mut slots[i], &mut views, &events) {
                    gone.push(i);
                }
            }
            let mut ready_dormant = ready_dormant.iter();
            dormant.retain_mut(|d| {
                let ready = ready_dormant.next().copied().unwrap_or(false);
                if !ready && !d.has_backlog() {
                    return true;
                }
                loop {
                    match d.next_event(Duration::ZERO) {
                        Ok(Some(gdeck_core::Event::Connection(true))) if retry.is_none() => {
                            // Give the headset a moment to finish connecting.
                            next_retry = Instant::now() + RECONNECT_WAIT;
                        }
                        Ok(Some(_)) => {}
                        Ok(None) => return true,
                        // The dongle was unplugged; the hotplug scan takes it from here.
                        Err(_) => return false,
                    }
                }
            });
            if !gone.is_empty() {
                for i in gone.into_iter().rev() {
                    let s = slots.remove(i);
                    mark_offline(&mut views, &s.dev.hidraw.node, "switched off".into());
                    dormant.push(s.dev);
                }
                let _ = events.send_blocking(Event::Devices(views.clone()));
            }

            // 3. Timers: idle dimming, then fallbacks.
            let now = Instant::now();
            for s in slots.iter_mut() {
                if s.offline {
                    if s.reconnect_at.is_some_and(|at| now >= at) {
                        reconnect(s, &mut views, &events);
                    }
                    continue;
                }
                tick_power(s, now);
                tick_anim(s, now);
            }
            if now >= next_hotplug {
                let current = hidraw_nodes();
                if current != nodes {
                    // Give the kernel a moment to finish setting the new device up.
                    std::thread::sleep(Duration::from_millis(1500));
                    nodes = hidraw_nodes();
                    retry = None;
                    dormant.clear();
                    refresh(&mut slots, &mut views);
                    let _ = events.send_blocking(Event::Devices(views.clone()));
                    next_battery = Instant::now() + BATTERY_POLL;
                }
                next_hotplug = Instant::now() + HOTPLUG_POLL;
            }
            // Devices that were asleep or off: add them as soon as they answer.
            if let Some(rx) = &retry {
                let mut changed = false;
                let mut done = false;
                loop {
                    match rx.try_recv() {
                        Ok((v, slot)) => {
                            let node = v.node.clone();
                            if adopt(&mut slots, &mut views, v, slot) {
                                dormant.retain(|d| d.hidraw.node != node);
                                changed = true;
                            }
                        }
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            done = true;
                            break;
                        }
                    }
                }
                if changed {
                    let _ = events.send_blocking(Event::Devices(views.clone()));
                }
                if done {
                    retry = None;
                    next_retry = Instant::now() + OFFLINE_RETRY;
                }
            } else if now >= next_retry {
                retry = spawn_retry(&views, &slots);
                next_retry = Instant::now() + OFFLINE_RETRY;
            }
            if now >= next_battery {
                poll_batteries(&mut slots, &mut views, &events);
                next_battery = Instant::now() + BATTERY_POLL;
            }
            continue;
        };
        match cmd {
            Cmd::Refresh => {
                retry = None;
                dormant.clear();
                refresh(&mut slots, &mut views);
                let _ = events.send_blocking(Event::Devices(views.clone()));
            }
            Cmd::Set { node, key, value } => {
                let result = match slots.iter_mut().find(|s| s.dev.hidraw.node == node && !s.offline) {
                    Some(s) => settings::write(&mut s.dev, &key, &value).map_err(|e| e.to_string()),
                    None => Err("device is no longer connected".into()),
                };
                let _ = events.send_blocking(Event::SettingChanged { node, key, result });
            }
            Cmd::Light { node, effect } => {
                let result = match slots.iter_mut().find(|s| s.dev.hidraw.node == node && !s.offline) {
                    Some(s) => apply_light(s, &effect),
                    None => Err("device is no longer connected".into()),
                };
                send_control(&slots, &node, &events);
                let _ = events.send_blocking(Event::Lighting { node, result });
            }
            Cmd::PerKey { node, colors } => {
                let result = match slots.iter_mut().find(|s| s.dev.hidraw.node == node && !s.offline) {
                    Some(s) => apply_per_key(s, colors),
                    None => Err("device is no longer connected".into()),
                };
                send_control(&slots, &node, &events);
                // Only failures are worth a message; painting happens on every click.
                if result.is_err() {
                    let _ = events.send_blocking(Event::Lighting { node, result });
                }
            }
            Cmd::ReleaseLight { node } => {
                let result = match slots.iter_mut().find(|s| s.dev.hidraw.node == node && !s.offline) {
                    Some(s) => release_light(s)
                        .map(|_| "Lighting handed back to the device".to_string())
                        .map_err(|e| e.to_string()),
                    None => Err("device is no longer connected".into()),
                };
                send_control(&slots, &node, &events);
                let _ = events.send_blocking(Event::Lighting { node, result });
            }
            Cmd::Shutdown => break,
        }
    }
    // Leave every device the way the firmware expects it.
    for s in slots.iter_mut().filter(|s| !s.offline) {
        let _ = release_light(s);
    }
}

/// Process everything a device sent by itself.
/// True when the device said it went away (the headset was switched off).
fn handle_device_events(slot: &mut Slot, views: &mut [DeviceView], events: &async_channel::Sender<Event>) -> bool {
    let node = slot.dev.hidraw.node.clone();
    while let Ok(Some(ev)) = slot.dev.next_event(Duration::ZERO) {
        // The headset's dongle says at once when the headset is switched off.
        // Receiver devices send the same when they doze off, so they stay.
        if matches!(ev, gdeck_core::Event::Connection(false)) && slot.dev.protocol() == Protocol::Centurion {
            return true;
        }
        // Mouse and keyboard: the receiver says when the link drops and when
        // it is back. Firmware forgets host lighting over a power cycle, so it
        // is applied again on return.
        if slot.dev.protocol() != Protocol::Centurion {
            match ev {
                gdeck_core::Event::Connection(false) if !slot.offline => {
                    slot.offline = true;
                    slot.reconnect_at = None;
                    mark_offline(views, &node, "switched off or asleep".into());
                    let _ = events.send_blocking(Event::Devices(views.to_vec()));
                    continue;
                }
                gdeck_core::Event::Connection(true) if slot.offline => {
                    slot.reconnect_at = Some(Instant::now() + RECONNECT_WAIT);
                    slot.reconnect_tries = 0;
                    continue;
                }
                _ if slot.offline => continue,
                _ => {}
            }
        }
        if let gdeck_core::Event::Keys(keys) = &ev {
            // G-keys: the player sees each press and release.
            let held = crate::gkeys::held(keys);
            let changed = held ^ slot.gkeys;
            slot.gkeys = held;
            for i in (0..crate::gkeys::COUNT).filter(|i| changed & 1 << i != 0) {
                crate::gkeys::key_changed(i, held & 1 << i != 0);
            }
            if let Some(claim) = slot.claim.as_mut() {
                let ids = claim.led_ids.clone();
                if let Some(anim) = claim.anim.as_mut() {
                    anim.keys(keys, &ids, Instant::now());
                }
            }
            continue;
        }
        if let Some(active) = lighting::activity_from_event(&ev) {
            on_activity(slot, active);
            continue;
        }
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
            gdeck_core::Event::Connection(false) | gdeck_core::Event::Keys(_) => None,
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
    false
}

/// A receiver device is back: show it again and restore its lighting.
fn reconnect(s: &mut Slot, views: &mut [DeviceView], events: &async_channel::Sender<Event>) {
    // Root ping: cheap, and tells whether the device really answers yet.
    if s.dev.request(0, 1, &[0, 0, 0x5A]).is_err() {
        s.reconnect_tries += 1;
        s.reconnect_at = (s.reconnect_tries < 3).then(|| Instant::now() + Duration::from_secs(2));
        return;
    }
    s.offline = false;
    s.reconnect_at = None;
    let mut v = view(&mut s.dev);
    v.led_ids = s.led_ids.clone();
    v.effects = effect_kinds(&s.dev, &s.zones, &s.led_ids);
    if let Some(slot_view) = views.iter_mut().find(|o| o.node == v.node) {
        // Keep the name and kind the list already shows.
        v.name = std::mem::take(&mut slot_view.name);
        *slot_view = v;
    }
    let node = s.dev.hidraw.node.clone();
    if let Some(old) = s.claim.take() {
        if let Some(effect) = old.effect {
            if let Err(e) = apply_light(s, &effect) {
                debug(&s.dev, &format!("restoring lighting failed: {e}"));
            } else if effect.uses_per_key() && !matches!(effect, Effect::Animation { .. }) && !old.per_key.is_empty() {
                // Painted keys (Freestyle) go back on top.
                let _ = apply_per_key(s, old.per_key);
            }
        }
    }
    let _ = events.send_blocking(Event::Devices(views.to_vec()));
    send_control(std::slice::from_ref(s), &node, events);
}

/// Show a device as offline until the retry finds it again.
fn mark_offline(views: &mut [DeviceView], node: &std::path::Path, error: String) {
    if let Some(v) = views.iter_mut().find(|v| v.node == node) {
        v.error = Some(error);
        v.battery = None;
        v.settings.clear();
        v.has_lighting = false;
        v.led_ids.clear();
        v.effects.clear();
    }
}

/// Logitech hidraw nodes currently present (cheap: reads sysfs only).
fn hidraw_nodes() -> Vec<PathBuf> {
    gdeck_core::hidraw::enumerate(Some(gdeck_core::hidraw::LOGITECH_VID)).into_iter().map(|i| i.node).collect()
}

/// Re-read every battery and report the ones that changed. A device that doesn't
/// answer (asleep) keeps its last known value.
/// Read every battery. A headset that no longer answers was switched off: it
/// moves to the offline list, and comes back when the retry finds it again.
fn poll_batteries(slots: &mut Vec<Slot>, views: &mut [DeviceView], events: &async_channel::Sender<Event>) {
    let mut gone = false;
    slots.retain_mut(|s| {
        if s.offline {
            return true;
        }
        let b = match settings::battery(&mut s.dev) {
            None => return true,
            Some(Ok(b)) => battery_view(b),
            // Only the headset: a receiver mouse or keyboard that dozes off
            // misses reads too, and must keep its lighting for when it wakes.
            Some(Err(e @ (gdeck_core::Error::Timeout | gdeck_core::Error::Receiver { .. })))
                if s.dev.protocol() == Protocol::Centurion =>
            {
                mark_offline(views, &s.dev.hidraw.node, e.to_string());
                gone = true;
                return false;
            }
            Some(Err(_)) => return true,
        };
        let Some(v) = views.iter_mut().find(|v| v.node == s.dev.hidraw.node) else { return true };
        if v.battery.as_ref().and_then(|r| r.as_ref().ok()) != Some(&b) {
            v.battery = Some(Ok(b.clone()));
            let _ = events.send_blocking(Event::Battery { node: v.node.clone(), battery: b });
        }
        true
    });
    if gone {
        let _ = events.send_blocking(Event::Devices(views.to_vec()));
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
    for s in slots.iter_mut().filter(|s| !s.offline) {
        let _ = release_light(s);
    }
    slots.clear();
    views.clear();
    for p in discover() {
        match p.result {
            Ok(dev) => {
                let (v, slot) = setup(dev);
                views.push(v);
                slots.push(slot);
            }
            Err(e) => views.push(offline_view(&p.hidraw, &e)),
        }
    }
    keep_order(views);
}

/// Read what the window needs to show a device that just answered.
fn setup(mut dev: Device) -> (DeviceView, Slot) {
    let mut v = view(&mut dev);
    let has_rgb = dev.feature(0x8071).is_some();
    let zones = if has_rgb { lighting::zones(&mut dev).unwrap_or_default() } else { vec![] };
    let led_ids = if has_rgb && dev.feature(0x8081).is_some() {
        lighting::per_key_ids(&mut dev).unwrap_or_default()
    } else {
        vec![]
    };
    let timers = if has_rgb { lighting::power_timers(&mut dev).unwrap_or((0, 0)) } else { (0, 0) };
    v.led_ids = led_ids.clone();
    v.effects = effect_kinds(&dev, &zones, &led_ids);
    (v, Slot { dev, zones, led_ids, timers, per_key_dirty_until: None, claim: None, offline: false, reconnect_at: None, reconnect_tries: 0, gkeys: 0 })
}

/// A device whose node exists but which did not answer: asleep or powered off.
fn offline_view(info: &gdeck_core::hidraw::HidrawInfo, e: &gdeck_core::Error) -> DeviceView {
    DeviceView {
        node: info.node.clone(),
        name: info.name.trim_start_matches("Logitech ").split(" - ").next().unwrap_or_default().to_string(),
        // The USB descriptor is readable even while the device sleeps.
        kind: if info.has_report(gdeck_core::centurion::REPORT_ADDRESSED)
            || info.has_report(gdeck_core::centurion::REPORT_PLAIN)
        {
            Kind::Headset
        } else {
            Kind::Other
        },
        error: Some(e.to_string()),
        battery: None,
        settings: vec![],
        has_lighting: false,
        link: gdeck_core::Link::Other,
        led_ids: vec![],
        effects: vec![],
    }
}

/// Probe the offline devices again on a thread of their own: a device that
/// does not answer takes a few seconds to time out, which must not stall the
/// lighting animations. Devices that answer come back fully set up.
fn spawn_retry(views: &[DeviceView], slots: &[Slot]) -> Option<mpsc::Receiver<(DeviceView, Slot)>> {
    // Devices still held in a slot come back through their receiver's message.
    let offline: Vec<PathBuf> = views
        .iter()
        .filter(|v| v.error.is_some() && !slots.iter().any(|s| s.dev.hidraw.node == v.node))
        .map(|v| v.node.clone())
        .collect();
    if offline.is_empty() {
        return None;
    }
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for info in gdeck_core::hidraw::enumerate(Some(gdeck_core::hidraw::LOGITECH_VID)) {
            if !offline.contains(&info.node) {
                continue;
            }
            if let Some(Ok(dev)) = gdeck_core::probe(info).map(|p| p.result) {
                if tx.send(setup(dev)).is_err() {
                    return;
                }
            }
        }
    });
    Some(rx)
}

/// Put a device that woke up in place of its offline entry, leaving every
/// other device and its lighting alone. False when there is nothing to add.
fn adopt(slots: &mut Vec<Slot>, views: &mut Vec<DeviceView>, v: DeviceView, slot: Slot) -> bool {
    let Some(i) = views.iter().position(|o| o.node == v.node && o.error.is_some()) else { return false };
    if slots.iter().any(|s| s.dev.hidraw.node == v.node) {
        return false;
    }
    // The same device may already be here over its USB cable.
    let unit = slot.dev.identity.as_ref().map(|id| id.unit_id);
    let duplicate = slots.iter().any(|s| {
        s.dev.identity.as_ref().map(|id| id.unit_id) == unit && unit.is_some()
            || slot.dev.is_same_product(s.dev.hidraw.product_id)
            || s.dev.is_same_product(slot.dev.hidraw.product_id)
    });
    if duplicate {
        return false;
    }
    views[i] = v;
    slots.push(slot);
    keep_order(views);
    true
}

/// Keep the device list in the order devices were first seen. Plugging a
/// device in by cable gives it a new hidraw node, which would otherwise move it
/// to the end of the list. Devices are matched by name, which is the same over
/// cable and receiver (an asleep device shows its USB name, which starts the same).
fn keep_order(views: &mut [DeviceView]) {
    thread_local! {
        static SEEN: std::cell::RefCell<Vec<String>> = Default::default();
    }
    SEEN.with(|seen| {
        let mut seen = seen.borrow_mut();
        let rank = |seen: &[String], name: &str| {
            seen.iter().position(|n| n == name || name.starts_with(n.as_str()) || n.starts_with(name))
        };
        for v in views.iter() {
            if rank(&seen, &v.name).is_none() {
                seen.push(v.name.clone());
            }
        }
        views.sort_by_key(|v| rank(&seen, &v.name).unwrap_or(usize::MAX));
    });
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
        // A headset talks through its own wireless dongle.
        link: if dev.protocol() == Protocol::Centurion { gdeck_core::Link::Receiver } else { dev.link() },
        led_ids: vec![],
        effects: vec![],
    }
}

/// Per-key painting: a Static zone effect with individual colors on top.
fn apply_per_key(s: &mut Slot, colors: Vec<(u8, Rgb)>) -> Result<String, String> {
    if colors.is_empty() {
        return Err("nothing to paint".into());
    }
    let is_static = s.claim.as_ref().is_some_and(|c| matches!(c.effect, Some(Effect::Static(_))));
    if !is_static {
        // Take control and switch to Static first, using the most common color as
        // the base, so the zones and any LED the map leaves out match.
        let mut counts: Vec<(Rgb, usize)> = Vec::new();
        for &(_, c) in &colors {
            match counts.iter_mut().find(|(k, _)| *k == c) {
                Some((_, n)) => *n += 1,
                None => counts.push((c, 1)),
            }
        }
        let base = counts.iter().max_by_key(|(_, n)| *n).map(|(c, _)| *c).unwrap_or([255; 3]);
        apply_light(s, &Effect::Static(base))?;
    }
    let dev = &mut s.dev;
    let claim = s.claim.as_mut().ok_or("lighting is not under gdeck's control")?;
    wake(dev, claim);
    claim.applied_at = Instant::now();
    claim.recheck_idle_at = None;
    claim.per_key = colors;
    paint(dev, claim, 100, !is_static);
    Ok("Per-key colors applied".into())
}

fn apply_light(s: &mut Slot, effect: &Effect) -> Result<String, String> {
    let headset = s.dev.feature(0x0621).is_some();
    if !headset && s.zones.is_empty() {
        s.zones = lighting::zones(&mut s.dev).map_err(|e| e.to_string())?;
        if s.dev.feature(0x8081).is_some() && s.led_ids.is_empty() {
            s.led_ids = lighting::per_key_ids(&mut s.dev).unwrap_or_default();
        }
        if s.timers == (0, 0) {
            s.timers = lighting::power_timers(&mut s.dev).unwrap_or((0, 0));
        }
    }

    if s.claim.is_none() {
        if !effect.uses_per_key() {
            if let Some(until) = s.per_key_dirty_until.take() {
                let now = Instant::now();
                if until > now {
                    std::thread::sleep(until - now);
                }
            }
        }
        // Remember what taking control changes, so release can undo it.
        let headset_effect =
            if headset { Some(lighting::headset_effect(&mut s.dev).map_err(|e| e.to_string())?) } else { None };
        let dpi = match settings::read_one(&mut s.dev, "dpi") {
            Ok(Value::Int { value, .. }) => Some(value),
            _ => None,
        };
        lighting::claim(&mut s.dev).map_err(|e| e.to_string())?;
        if !headset {
            let _ = lighting::reset_power_timers(&mut s.dev, s.timers);
            drain_stale_idle_events(&mut s.dev);
        }
        s.claim = Some(Claim {
            headset_effect,
            dpi,
            zones: s.zones.clone(),
            led_ids: s.led_ids.clone(),
            effect: None,
            per_key: vec![],
            timers: s.timers,
            power: Power::Active,
            applied_at: Instant::now(),
            recheck_idle_at: None,
            anim: None,
        });
    } else if !headset {
        let claim = s.claim.as_mut().expect("checked above");
        let needs_kbd_reset = !claim.per_key.is_empty() && !effect.uses_per_key() && s.dev.feature(0x8100).is_none();
        let was_asleep = claim.power == Power::Asleep;
        claim.power = Power::Active;
        if !needs_kbd_reset {
            // Always ensure RgbPowerMode is Active (1) and restart the firmware's
            // idle countdown when applying from the UI (mouse clicks don't wake a
            // keyboard whose onboard idle timer had expired).
            let _ = lighting::wake(&mut s.dev, was_asleep);
            let _ = lighting::reset_power_timers(&mut s.dev, claim.timers);
            drain_stale_idle_events(&mut s.dev);
        }
    }

    let dev = &mut s.dev;
    let claim = s.claim.as_mut().expect("claimed above");
    claim.applied_at = Instant::now();
    claim.recheck_idle_at = None;
    if !claim.per_key.is_empty() && !effect.uses_per_key() && dev.feature(0x8100).is_none() {
        // Keyboard: per-key colors stay on top of every zone effect until the
        // LEDs are handed back, allowed to settle in onboard mode, and taken
        // again (verified on the G915 X with 1.5 s in kbd_breathe_test.py).
        // The mouse doesn't need this; its effect engine restarts by itself.
        let reset = lighting::release(dev).and_then(|_| {
            std::thread::sleep(PER_KEY_RESET_WAIT);
            lighting::claim(dev)
        });
        match reset {
            Ok(()) => {
                let _ = lighting::reset_power_timers(dev, claim.timers);
                drain_stale_idle_events(dev);
            }
            Err(e) => debug(dev, &format!("per-key reset failed: {e}")),
        }
    }
    s.per_key_dirty_until = None;
    claim.effect = Some(*effect);
    // With a Static zone effect the per-key layer is what shows, and it still
    // holds whatever was painted last. Fill it with the color too.
    claim.per_key = match (effect, effect.zone_effect()) {
        (Effect::Animation { style, color2, .. }, _) => {
            let c = crate::animations::base_color(*style, *color2);
            claim.led_ids.iter().map(|&id| (id, c)).collect()
        }
        (_, Effect::Static(c)) => claim.led_ids.iter().map(|&id| (id, c)).collect(),
        _ => vec![],
    };
    claim.anim = if claim.led_ids.is_empty() { None } else { Anim::for_effect(effect) };
    if !claim.per_key.is_empty() {
        // Zone effect once (stops any animation), then the per-key frame.
        if let Err(e) = lighting::set_effect(dev, &claim.zones, effect) {
            debug(dev, &format!("{} failed: {e}", effect.name()));
        }
        paint(dev, claim, 100, true);
        return Ok(format!("{} applied", effect.name()));
    }

    if headset {
        let raw = lighting::encode_headset_effect(effect).map_err(|e| e.to_string())?;
        lighting::set_headset_effect(dev, &raw).map_err(|e| e.to_string())?;
        return Ok(format!("{} applied", effect.name()));
    }
    lighting::set_effect(dev, &claim.zones, effect).map_err(|e| e.to_string())?;
    Ok(format!("{} applied", effect.name()))
}

/// Discard idle notifications queued before `claim()` / `reset_power_timers()`
/// woke the LED pipeline.
fn drain_stale_idle_events(dev: &mut Device) {
    while let Ok(Some(ev)) = dev.next_event(Duration::ZERO) {
        let _ = ev;
    }
}

fn release_light(s: &mut Slot) -> gdeck_core::Result<()> {
    let Some(mut claim) = s.claim.take() else { return Ok(()) };
    let had_kbd_per_key = !claim.per_key.is_empty() && s.dev.feature(0x8100).is_none();
    if claim.power == Power::Asleep {
        // Power the LEDs back on, or they stay dark after the hand-back.
        let _ = lighting::wake(&mut s.dev, true);
    }
    claim.power = Power::Active;
    if let Some(orig) = claim.headset_effect {
        let _ = lighting::set_headset_effect(&mut s.dev, &orig);
    }
    lighting::release(&mut s.dev)?;
    if had_kbd_per_key {
        s.per_key_dirty_until = Some(Instant::now() + PER_KEY_RESET_WAIT);
    }
    if let Some(dpi) = claim.dpi {
        // Re-entering onboard mode resets the DPI step; put the user's DPI back.
        let _ = settings::set_dpi(&mut s.dev, dpi);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Idle dimming. While gdeck owns the LEDs the firmware no longer dims or
// sleeps them, but it still says when the user goes idle and comes back.
// ---------------------------------------------------------------------------

/// `GDECK_DEBUG=1` prints idle transitions to stderr.
fn debug(dev: &Device, what: &str) {
    if std::env::var_os("GDECK_DEBUG").is_some() {
        eprintln!("[{:7.2}] [gdeck] {}: {what}", gdeck_core::device::uptime(), dev.name);
    }
}

fn on_activity(s: &mut Slot, active: bool) {
    let Some(claim) = s.claim.as_mut() else { return };
    // The firmware repeats each event a few times; only the first counts.
    if active {
        wake(&mut s.dev, claim);
        return;
    }
    if claim.power != Power::Active {
        return;
    }
    let grace_end = claim.applied_at + APPLY_GRACE;
    if Instant::now() < grace_end {
        // Just applied: the device was idle already (you pick colors with the
        // mouse). Leave it alone for now and ask again when the grace ends.
        if claim.recheck_idle_at.is_none() {
            debug(&s.dev, "idle report during grace period, will re-check");
            claim.recheck_idle_at = Some(grace_end);
        }
        return;
    }
    debug(&s.dev, "idle, dimming");
    let _ = lighting::enter_idle(&mut s.dev);
    let (idle_s, sleep_s) = claim.timers;
    let sleep_at =
        (sleep_s > 0).then(|| Instant::now() + Duration::from_secs(sleep_s.saturating_sub(idle_s) as u64));
    claim.power = Power::Dimming { step: 0, next: Instant::now(), sleep_at };
}

/// Advance the dim fade and fire the sleep timer.
fn tick_power(s: &mut Slot, now: Instant) {
    let Some(claim) = s.claim.as_mut() else { return };
    if claim.power == Power::Active && claim.recheck_idle_at.is_some_and(|at| now >= at) {
        // Re-arm idle reporting: the device reports idle again if it still is.
        claim.recheck_idle_at = None;
        debug(&s.dev, "grace period over, re-checking idle");
        let _ = lighting::wake(&mut s.dev, false);
        return;
    }
    match claim.power {
        Power::Dimming { step, next, sleep_at } if now >= next => {
            // Re-sending an animation restarts it, so only static colors fade
            // gradually; animations jump straight to the dim level.
            let smooth = !claim.per_key.is_empty() || claim.effect.is_some_and(|e| e.uses_per_key());
            let step = if smooth { step + 1 } else { DIM_STEPS };
            let pct = 100 - ((100 - DIM_PCT) as u16 * step as u16 / DIM_STEPS as u16) as u8;
            paint(&mut s.dev, claim, pct, false);
            claim.power = if step >= DIM_STEPS {
                Power::Idle { sleep_at }
            } else {
                Power::Dimming { step, next: now + DIM_INTERVAL, sleep_at }
            };
        }
        Power::Dimming { sleep_at: Some(at), .. } | Power::Idle { sleep_at: Some(at) } if now >= at => {
            debug(&s.dev, "sleep timer fired, LEDs off");
            if lighting::sleep_leds(&mut s.dev).is_ok() {
                claim.power = Power::Asleep;
            } else {
                claim.power = Power::Idle { sleep_at: None };
            }
        }
        _ => {}
    }
}

/// Full brightness again, from any idle state.
fn wake(dev: &mut Device, claim: &mut Claim) {
    let was = claim.power;
    if was == Power::Active {
        return;
    }
    claim.power = Power::Active;
    debug(dev, "active again, full brightness");
    let _ = lighting::wake(dev, was == Power::Asleep);
    paint(dev, claim, 100, true);
}

/// Send the remembered lighting at `pct` percent brightness. `fresh` is for
/// the first frame after a claim, an effect change or a wake-up.
///
/// With per-key colors (Static), only the per-key layer is sent: re-sending
/// the zone effect in between can blank the keys until the next frame lands.
fn paint(dev: &mut Device, claim: &Claim, pct: u8, fresh: bool) {
    if !claim.per_key.is_empty() {
        if fresh && dev.feature(0x8100).is_some() {
            // Mouse: stop the firmware effect engine, or per-key colors don't show.
            let n = claim.zones.first().map_or(0, |z| z.effects.len() as u8);
            if let Err(e) = lighting::prepare_mouse_per_key(dev, n) {
                debug(dev, &format!("per-key prep failed: {e}"));
            }
        }
        let colors: Vec<_> = claim.per_key.iter().map(|&(id, c)| (id, lighting::dim(c, pct))).collect();
        // The first frame after a change is sometimes dropped; send it twice.
        for _ in 0..if fresh { 2 } else { 1 } {
            if let Err(e) = lighting::set_per_key(dev, &colors) {
                debug(dev, &format!("per-key frame failed: {e}"));
            }
        }
    } else if let Some(effect) = claim.effect {
        let effect = if pct == 100 { effect } else { effect.dimmed(pct) };
        if let Err(e) = lighting::set_effect(dev, &claim.zones, &effect) {
            debug(dev, &format!("{} failed: {e}", effect.name()));
        }
    }
}

/// Effects to offer for a device. Keyboard: everything its zones support plus
/// host-drawn Starlight. Mouse: kept to what has been verified on it until a
/// G Hub capture of the mouse is decoded.
fn effect_kinds(dev: &Device, zones: &[Zone], led_ids: &[u8]) -> Vec<EffectKind> {
    if dev.feature(0x0621).is_some() {
        return vec![EffectKind::Off, EffectKind::Static, EffectKind::Breathe, EffectKind::Cycle, EffectKind::Wave];
    }
    let mut kinds = lighting::supported_kinds(zones);
    let mouse = dev.feature(0x8100).is_some();
    if mouse {
        kinds.retain(|k| matches!(k, EffectKind::Off | EffectKind::Static | EffectKind::Breathe | EffectKind::Cycle));
    } else if !led_ids.is_empty() && kinds.contains(&EffectKind::Static) {
        kinds.push(EffectKind::Starlight);
        kinds.push(EffectKind::Echo);
    }
    kinds
}

// ---------------------------------------------------------------------------
// Host-drawn effects, done like G Hub does them (decoded from G Hub captures of
// the G915 X): per-key frames about every 50 ms, only keys that changed.
//
// Starlight: stars appear at random keys, `stars` per `rate_ms`, each rising
// from the sky color through white to the star color in 1 s and back in 1 s.
// Echo press: a pressed key jumps to the press color and fades through white
// to the background over `period_ms` (same easing as a rising star).
// ---------------------------------------------------------------------------

const FRAME: Duration = Duration::from_millis(50);
const STAR_HALF: f32 = 1.0;

enum Mode {
    Starlight { sky: Rgb, star: Rgb, spawn_every: Duration, next_spawn: Instant },
    Echo { press: Rgb, background: Rgb, fade: f32 },
    /// gdeck's own animations (whole keyboard, see animations.rs).
    Field(Box<crate::animations::Field>),
}

struct Anim {
    mode: Mode,
    /// Keys held down in the last keyboard report.
    down: Vec<u8>,
    /// Lit keys and when each one started.
    lit: Vec<(u8, Instant)>,
    /// Colors last sent, so a frame only carries keys that changed.
    shown: std::collections::HashMap<u8, Rgb>,
    next: Instant,
    rng: u64,
}

impl Anim {
    fn for_effect(effect: &Effect) -> Option<Anim> {
        let mode = match *effect {
            Effect::Starlight { sky, star, stars, rate_ms } => Mode::Starlight {
                sky,
                star,
                spawn_every: Duration::from_millis(rate_ms as u64 / stars.max(1) as u64),
                next_spawn: Instant::now(),
            },
            Effect::Echo { press, background, period_ms } => {
                Mode::Echo { press, background, fade: period_ms.max(1) as f32 / 1000.0 }
            }
            Effect::Animation { style, color, color2, period_ms, brightness, intensity } => {
                Mode::Field(Box::new(crate::animations::Field::new(
                    style,
                    color,
                    color2,
                    period_ms,
                    brightness,
                    intensity,
                    &crate::painter::led_positions(),
                )))
            }
            _ => return None,
        };
        let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
        Some(Anim {
            mode,
            down: Vec::new(),
            lit: Vec::new(),
            shown: Default::default(),
            next: Instant::now(),
            rng: seed | 1,
        })
    }

    fn random(&mut self, n: usize) -> usize {
        // xorshift64
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng % n.max(1) as u64) as usize
    }

    /// Keyboard report: react to every key that just went down.
    fn keys(&mut self, keys: &[u8], ids: &[u8], now: Instant) {
        let pressed: Vec<u8> = keys
            .iter()
            .filter(|k| !self.down.contains(k))
            .filter_map(|&k| lighting::led_for_usage(k))
            .filter(|id| ids.contains(id))
            .collect();
        self.down = keys.to_vec();
        if pressed.is_empty() {
            return;
        }
        match &mut self.mode {
            Mode::Echo { .. } => {
                for id in pressed {
                    self.lit.retain(|&(k, _)| k != id);
                    self.lit.push((id, now));
                }
            }
            Mode::Field(_) | Mode::Starlight { .. } => return,
        }
        // Draw the press right away instead of waiting for the next frame.
        self.next = now;
    }

    /// The color shown when nothing is lit.
    fn base(&self) -> Rgb {
        match self.mode {
            Mode::Starlight { sky, .. } => sky,
            Mode::Echo { background, .. } => background,
            Mode::Field(_) => [0; 3],
        }
    }

    /// Color of a key lit `age` seconds ago, or None once it is back to the base.
    fn color(&self, age: f32) -> Option<Rgb> {
        let white = [255u8; 3];
        let mix = |a: Rgb, b: Rgb, t: f32| -> Rgb {
            std::array::from_fn(|i| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t).round() as u8)
        };
        // G Hub's easing: speeding up toward white, slowing into the end color.
        let rise = |from: Rgb, to: Rgb, t: f32| {
            if t < 0.5 {
                mix(from, white, (t * 2.0).powf(1.6))
            } else {
                mix(white, to, 1.0 - (1.0 - (t - 0.5) * 2.0).powf(1.6))
            }
        };
        match self.mode {
            Mode::Starlight { sky, star, .. } => match age / STAR_HALF {
                t if t < 1.0 => Some(rise(sky, star, t)),
                t if t < 2.0 => Some(rise(sky, star, 2.0 - t)),
                _ => None,
            },
            Mode::Echo { press, background, fade, .. } => match age / fade {
                t if t < 1.0 => Some(rise(press, background, t)),
                _ => None,
            },
            Mode::Field(_) => None,
        }
    }

    /// Changes for the frame at `now`.
    fn frame(&mut self, now: Instant, ids: &[u8]) -> Vec<(u8, Rgb)> {
        if let Mode::Field(f) = &mut self.mode {
            let want = f.colors(now, ids);
            let changed: Vec<_> = want.into_iter().filter(|(id, c)| self.shown.get(id) != Some(c)).collect();
            for &(id, c) in &changed {
                self.shown.insert(id, c);
            }
            return changed;
        }
        if let Mode::Starlight { spawn_every, next_spawn, .. } = self.mode {
            let mut next_spawn = next_spawn;
            while now >= next_spawn {
                next_spawn += spawn_every;
                let id = ids[self.random(ids.len())];
                if !self.lit.iter().any(|&(k, _)| k == id) {
                    self.lit.push((id, now));
                }
            }
            if let Mode::Starlight { next_spawn: n, .. } = &mut self.mode {
                *n = next_spawn;
            }
        }
        let base = self.base();
        let mut want: Vec<(u8, Rgb)> = Vec::new();
        let mut done = Vec::new();
        for &(id, start) in &self.lit {
            match self.color(now.duration_since(start).as_secs_f32()) {
                Some(c) => want.push((id, c)),
                None => {
                    want.push((id, base));
                    done.push(id);
                }
            }
        }
        self.lit.retain(|(id, _)| !done.contains(id));
        let changed: Vec<_> = want.into_iter().filter(|(id, c)| self.shown.get(id) != Some(c)).collect();
        for &(id, c) in &changed {
            self.shown.insert(id, c);
        }
        changed
    }

    /// Nothing to draw until something happens (Echo with no key fading).
    fn is_idle(&self) -> bool {
        match &self.mode {
            Mode::Echo { .. } => self.lit.is_empty(),
            Mode::Field(_) | Mode::Starlight { .. } => false,
        }
    }
}

/// Draw the next animation frame when one is due (only at full brightness).
fn tick_anim(s: &mut Slot, now: Instant) {
    let Some(claim) = s.claim.as_mut() else { return };
    if claim.power != Power::Active {
        return;
    }
    let ids = claim.led_ids.clone();
    let Some(anim) = claim.anim.as_mut() else { return };
    if now < anim.next || anim.is_idle() {
        return;
    }
    // Skip missed frames instead of catching up.
    anim.next = (anim.next + FRAME).max(now);
    let changes = anim.frame(now, &ids);
    if !changes.is_empty() {
        if let Err(e) = lighting::set_per_key(&mut s.dev, &changes) {
            debug(&s.dev, &format!("animation frame failed: {e}"));
        }
    }
}

/// Tell the window who controls `node`'s lighting now.
fn send_control(slots: &[Slot], node: &std::path::Path, events: &async_channel::Sender<Event>) {
    if let Some(s) = slots.iter().find(|s| s.dev.hidraw.node == node) {
        let _ = events.send_blocking(Event::LightControl { node: node.to_path_buf(), host: s.claim.is_some() });
    }
}
