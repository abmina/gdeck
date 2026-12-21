//! Device thread. Owns every open device so the window never blocks on I/O.
//! The window sends `Cmd`s and receives `Event`s.

use gdeck_core::lighting::{self, Effect, HeadsetEffectRaw, Rgb, Zone};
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
    /// Individually addressable LEDs (keys on a keyboard), for the per-key painter.
    pub led_ids: Vec<u8>,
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

            // 3. Timers: idle dimming, then fallbacks.
            let now = Instant::now();
            for s in slots.iter_mut() {
                tick_power(s, now);
            }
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
            Cmd::PerKey { node, colors } => {
                let result = match slots.iter_mut().find(|s| s.dev.hidraw.node == node) {
                    Some(s) => apply_per_key(s, colors),
                    None => Err("device is no longer connected".into()),
                };
                // Only failures are worth a message; painting happens on every click.
                if result.is_err() {
                    let _ = events.send_blocking(Event::Lighting { node, result });
                }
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
                views.push(v);
                slots.push(Slot { dev, zones, led_ids, timers, per_key_dirty_until: None, claim: None });
            }
            Err(e) => views.push(DeviceView {
                node: p.hidraw.node.clone(),
                name: p.hidraw.name.trim_start_matches("Logitech ").split(" - ").next().unwrap_or_default().to_string(),
                kind: Kind::Other,
                error: Some(e.to_string()),
                battery: None,
                settings: vec![],
                has_lighting: false,
                led_ids: vec![],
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
        led_ids: vec![],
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
        if !matches!(effect, Effect::Static(_)) {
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
        });
    } else if !headset {
        let claim = s.claim.as_mut().expect("checked above");
        let needs_kbd_reset =
            !claim.per_key.is_empty() && !matches!(effect, Effect::Static(_)) && s.dev.feature(0x8100).is_none();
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
    if !claim.per_key.is_empty() && !matches!(effect, Effect::Static(_)) && dev.feature(0x8100).is_none() {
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
    claim.per_key = match effect {
        Effect::Static(c) => claim.led_ids.iter().map(|&id| (id, *c)).collect(),
        _ => vec![],
    };
    if !claim.per_key.is_empty() {
        // Zone effect once (stops any animation), then the per-key frame.
        for z in &claim.zones {
            if let Err(e) = lighting::set_zone_effect(dev, z, effect) {
                debug(dev, &format!("zone {} static failed: {e}", z.index));
            }
        }
        paint(dev, claim, 100, true);
        return Ok(format!("{} applied", effect.name()));
    }

    if headset {
        let raw = lighting::encode_headset_effect(effect).map_err(|e| e.to_string())?;
        lighting::set_headset_effect(dev, &raw).map_err(|e| e.to_string())?;
        return Ok(format!("{} applied", effect.name()));
    }
    // Zones that lack the effect (e.g. Wave on a logo) are left as they are.
    let mut skipped = Vec::new();
    let mut applied = 0;
    for z in &claim.zones {
        match lighting::set_zone_effect(dev, z, effect) {
            Ok(()) => applied += 1,
            Err(e) => {
                debug(dev, &format!("zone {} {} failed: {e}", z.index, effect.name()));
                skipped.push(z.location_name())
            }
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
            let smooth = !claim.per_key.is_empty() || matches!(claim.effect, Some(Effect::Static(_)));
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
        for z in &claim.zones {
            if let Err(e) = lighting::set_zone_effect(dev, z, &effect) {
                debug(dev, &format!("zone {} {} failed: {e}", z.index, effect.name()));
            }
        }
    }
}
