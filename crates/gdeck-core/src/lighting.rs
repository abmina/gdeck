//! Lighting: zone effects, per-key colors, headset effects.
//!
//! Wire formats follow Solaar 1.1.20 (GPL-2.0-or-later): settings_templates.py
//! (RGBControl, RGBEffectSetting, PerKeyLighting, HeadsetOnboardEffect),
//! hidpp20.py (LEDEffects, RGBEffectsInfo), rgb_power.py, headset_rgb.py.
//!
//! Important behavior:
//! - Live lighting needs *software control*: `claim()` takes the LEDs from the
//!   firmware, `release()` hands them back. While claimed, the firmware no
//!   longer dims/sleeps the LEDs by itself; the caller must handle idle.
//! - Devices can't report their current zone effect or per-key buffer
//!   (the headset's onboard effect is the exception). Callers keep the state.

use crate::device::Device;
use crate::error::{Error, Result};

const RGB_EFFECTS: u16 = 0x8071;
const PER_KEY_LIGHTING_V2: u16 = 0x8081;
const ONBOARD_PROFILES: u16 = 0x8100;
const PROFILE_MANAGEMENT: u16 = 0x8101;
const HEADSET_RGB_HOSTMODE: u16 = 0x0620;
const HEADSET_RGB_ONBOARD_EFFECTS: u16 = 0x0621;

pub type Rgb = [u8; 3];

pub fn parse_rgb(s: &str) -> Result<Rgb> {
    let s = s.trim_start_matches('#');
    let v = u32::from_str_radix(s, 16).map_err(|_| Error::BadReply("color must be rrggbb hex"))?;
    if s.len() != 6 {
        return Err(Error::BadReply("color must be rrggbb hex"));
    }
    Ok([(v >> 16) as u8, (v >> 8) as u8, v as u8])
}

/// A lighting effect, independent of how a given device encodes it.
/// `intensity` is brightness in percent, `saturation` 0-255, periods in ms.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Effect {
    Off,
    Static(Rgb),
    Breathe { color: Rgb, period_ms: u16, intensity: u8 },
    Cycle { period_ms: u16, intensity: u8, saturation: u8 },
    /// Directions (G915 X, from a G Hub capture): 1 horizontal, 2 vertical,
    /// 3 center out, 8 center in, 6 reverse horizontal, 7 reverse vertical.
    Wave { period_ms: u16, intensity: u8, saturation: u8, direction: u8 },
    Ripple { color: Rgb, period_ms: u16, saturation: u8 },
    /// Two colors pulsing outward ("Pulsar point" in G Hub).
    Pulsar { primary: Rgb, secondary: Rgb, period_ms: u16, intensity: u8 },
    /// Drawn by the host frame by frame through per-key colors (as G Hub does);
    /// the device itself shows Static `sky`. `stars` new stars per `rate_ms`.
    Starlight { sky: Rgb, star: Rgb, stars: u16, rate_ms: u16 },
    /// Host-drawn too: a pressed key jumps to `press`, fades through white to
    /// `background` over `period_ms` ("Echo press" in G Hub).
    Echo { press: Rgb, background: Rgb, period_ms: u16 },
    /// One of gdeck's own animations (`style` is one of the kinds where
    /// `EffectKind::is_animation`), drawn by the host over the whole keyboard.
    /// `intensity` (1-100) is how much happens: more rain, bigger blobs, ...
    Animation { style: EffectKind, color: Rgb, color2: Rgb, period_ms: u16, brightness: u8, intensity: u8 },
}

/// The kinds of effect, for menus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectKind {
    Off,
    Static,
    Breathe,
    Cycle,
    Wave,
    Ripple,
    Pulsar,
    Starlight,
    Echo,
    // gdeck's own animations (Animations tab).
    Aurora,
    Rainfall,
    Campfire,
    Scanner,
    LavaLamp,
    Snake,
}

impl EffectKind {
    pub fn label(self) -> &'static str {
        match self {
            EffectKind::Off => "Off",
            EffectKind::Static => "Fixed",
            EffectKind::Breathe => "Breathing",
            EffectKind::Cycle => "Color cycle",
            EffectKind::Wave => "Color wave",
            EffectKind::Ripple => "Ripple",
            EffectKind::Pulsar => "Pulsar point",
            EffectKind::Starlight => "Starlight",
            EffectKind::Echo => "Echo press",
            EffectKind::Aurora => "Aurora",
            EffectKind::Rainfall => "Rainfall",
            EffectKind::Campfire => "Campfire",
            EffectKind::Scanner => "Scanner",
            EffectKind::LavaLamp => "Lava lamp",
            EffectKind::Snake => "Snake",
        }
    }

    /// gdeck's own animations, offered in the Animations tab.
    pub const ANIMATIONS: [EffectKind; 6] = [
        EffectKind::Aurora,
        EffectKind::Rainfall,
        EffectKind::Campfire,
        EffectKind::Scanner,
        EffectKind::LavaLamp,
        EffectKind::Snake,
    ];

    pub fn is_animation(self) -> bool {
        Self::ANIMATIONS.contains(&self)
    }
}

impl Effect {
    pub fn kind(&self) -> EffectKind {
        match self {
            Effect::Off => EffectKind::Off,
            Effect::Static(_) => EffectKind::Static,
            Effect::Breathe { .. } => EffectKind::Breathe,
            Effect::Cycle { .. } => EffectKind::Cycle,
            Effect::Wave { .. } => EffectKind::Wave,
            Effect::Ripple { .. } => EffectKind::Ripple,
            Effect::Pulsar { .. } => EffectKind::Pulsar,
            Effect::Starlight { .. } => EffectKind::Starlight,
            Effect::Echo { .. } => EffectKind::Echo,
            Effect::Animation { style, .. } => *style,
        }
    }

    pub fn name(&self) -> &'static str {
        self.kind().label()
    }

    /// Effects shown through the per-key layer (zone stays Static).
    pub fn uses_per_key(&self) -> bool {
        matches!(self, Effect::Static(_) | Effect::Starlight { .. } | Effect::Echo { .. } | Effect::Animation { .. })
    }

    /// What the zones show for this effect (Starlight: its sky as Static).
    pub fn zone_effect(&self) -> Effect {
        match *self {
            Effect::Starlight { sky, .. } => Effect::Static(sky),
            Effect::Echo { background, .. } => Effect::Static(background),
            Effect::Animation { color2, .. } => Effect::Static(color2),
            e => e,
        }
    }
}

// ---------------------------------------------------------------------------
// Mouse / keyboard: RGB_EFFECTS (0x8071) and PER_KEY_LIGHTING_V2 (0x8081)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ZoneEffectInfo {
    pub index: u8,
    pub id: u16,
    pub capabilities: u16,
    pub default_period: u16,
}

#[derive(Debug, Clone)]
pub struct Zone {
    pub index: u8,
    pub location: u16,
    pub effects: Vec<ZoneEffectInfo>,
}

/// Index of the whole-device zone (G915 X: Wave, Ripple, Pulsar point live here).
pub const GLOBAL_ZONE: u8 = 0xFF;
/// Effect ids gdeck uses from the whole-device zone: only ones seen in a G Hub capture.
const GLOBAL_EFFECT_IDS: [u16; 3] = [0x16, 0x17, 0x18];

impl Zone {
    pub fn is_global(&self) -> bool {
        self.index == GLOBAL_ZONE
    }

    pub fn location_name(&self) -> &'static str {
        if self.is_global() {
            return "Whole device";
        }
        match self.location {
            1 => "Primary",
            2 => "Logo",
            3 => "Left side",
            4 => "Right side",
            5 => "Combined",
            6 => "Primary 1",
            7 => "Primary 2",
            _ => "Unknown",
        }
    }
}

pub fn effect_id_name(id: u16) -> &'static str {
    match id {
        0x00 => "Disabled",
        0x01 => "Static",
        0x02 => "Pulse",
        0x03 | 0x15 => "Cycle",
        0x04 | 0x16 => "Wave",
        0x08 => "Boot",
        0x09 => "Demo",
        0x0A => "Breathe",
        0x0B | 0x17 => "Ripple",
        0x0E => "Decomposition",
        0x0F => "Signature 1",
        0x10 => "Signature 2",
        0x13 => "Host mode",
        0x18 => "Pulsar point",
        0x19 => "Idle (G Hub)",
        _ => "?",
    }
}

/// List the device's lighting zones and the effects each supports. The
/// whole-device zone, if any, comes last (index `GLOBAL_ZONE`).
pub fn zones(dev: &mut Device) -> Result<Vec<Zone>> {
    // getInfo(0xFF, 0xFF) -> [0xFF, ?, zone_count, caps(2), ?, ?, global_effect_count]
    let r = dev.call(RGB_EFFECTS, 0, &[0xFF, 0xFF, 0x00])?;
    let count = *r.get(2).ok_or(Error::BadReply("zone count"))?;
    let global_count = r.get(7).copied().unwrap_or(0);
    let mut zones = Vec::new();
    for z in 0..count {
        // getInfo(zone, 0xFF) -> [zone, ?, location_hi, location_lo, effect_count, ...]
        let r = dev.call(RGB_EFFECTS, 0, &[z, 0xFF, 0x00])?;
        if r.len() < 5 {
            return Err(Error::BadReply("zone info"));
        }
        let location = u16::from_be_bytes([r[2], r[3]]);
        let mut effects = Vec::new();
        for e in 0..r[4] {
            // getInfo(zone, effect) -> [zone, index, id(2), caps(2), period(2)]
            let r = dev.call(RGB_EFFECTS, 0, &[z, e, 0x00])?;
            if r.len() < 8 {
                return Err(Error::BadReply("effect info"));
            }
            effects.push(ZoneEffectInfo {
                index: r[1],
                id: u16::from_be_bytes([r[2], r[3]]),
                capabilities: u16::from_be_bytes([r[4], r[5]]),
                default_period: u16::from_be_bytes([r[6], r[7]]),
            });
        }
        zones.push(Zone { index: z, location, effects });
    }
    // Whole-device effects: getInfo(0xFF, i) -> [0xFF, i, id(2), caps(2), period(2)]
    let mut effects = Vec::new();
    for e in 0..global_count {
        let Ok(r) = dev.call(RGB_EFFECTS, 0, &[GLOBAL_ZONE, e, 0x00]) else { break };
        if r.len() < 8 {
            break;
        }
        effects.push(ZoneEffectInfo {
            index: r[1],
            id: u16::from_be_bytes([r[2], r[3]]),
            capabilities: u16::from_be_bytes([r[4], r[5]]),
            default_period: u16::from_be_bytes([r[6], r[7]]),
        });
    }
    if !effects.is_empty() {
        zones.push(Zone { index: GLOBAL_ZONE, location: 0xFFFF, effects });
    }
    Ok(zones)
}

/// Effect ids that can show `effect`, best first.
fn effect_ids(effect: &Effect) -> &'static [u16] {
    match effect.zone_effect() {
        Effect::Off => &[0x00],
        Effect::Static(_) => &[0x01],
        Effect::Breathe { .. } => &[0x0A],
        Effect::Cycle { .. } => &[0x15, 0x03],
        Effect::Wave { .. } => &[0x16, 0x04],
        Effect::Ripple { .. } => &[0x17],
        Effect::Pulsar { .. } => &[0x18],
        // Host-drawn: the zones only show their Static base.
        Effect::Starlight { .. } | Effect::Echo { .. } | Effect::Animation { .. } => &[0x01],
    }
}

fn zone_has(zone: &Zone, ids: &[u16]) -> bool {
    zone.effects.iter().any(|e| ids.contains(&e.id) && (!zone.is_global() || GLOBAL_EFFECT_IDS.contains(&e.id)))
}

/// The zones to send `effect` to, the way G Hub does it: every zone that has
/// it, unless some zone lacks it and the whole-device zone has it (Wave on the
/// G915 X: the logo can't wave on its own), then just the whole-device zone.
pub fn effect_targets<'a>(zones: &'a [Zone], effect: &Effect) -> Vec<&'a Zone> {
    let ids = effect_ids(&effect.zone_effect());
    let real: Vec<&Zone> = zones.iter().filter(|z| !z.is_global()).collect();
    let global = zones.iter().find(|z| z.is_global()).filter(|z| zone_has(z, ids));
    let with: Vec<&Zone> = real.iter().copied().filter(|z| zone_has(z, ids)).collect();
    match global {
        Some(g) if with.len() < real.len() => vec![g],
        _ => with,
    }
}

/// Effect kinds these zones can show (Starlight: any zone with Static; the
/// caller still needs per-key lighting for it).
pub fn supported_kinds(zones: &[Zone]) -> Vec<EffectKind> {
    let probe = [
        Effect::Off,
        Effect::Static([0; 3]),
        Effect::Breathe { color: [0; 3], period_ms: 0, intensity: 0 },
        Effect::Cycle { period_ms: 0, intensity: 0, saturation: 0 },
        Effect::Wave { period_ms: 0, intensity: 0, saturation: 0, direction: 0 },
        Effect::Ripple { color: [0; 3], period_ms: 0, saturation: 0 },
        Effect::Pulsar { primary: [0; 3], secondary: [0; 3], period_ms: 0, intensity: 0 },
    ];
    probe.iter().filter(|e| !effect_targets(zones, e).is_empty()).map(|e| e.kind()).collect()
}

/// Show `effect` on the device: sends it to each zone from `effect_targets`.
/// Needs `claim()` first. Starlight sets its sky; the caller draws the stars.
pub fn set_effect(dev: &mut Device, zones: &[Zone], effect: &Effect) -> Result<()> {
    let targets = effect_targets(zones, effect);
    if targets.is_empty() {
        return Err(Error::BadReply("this device doesn't support that effect"));
    }
    for z in targets {
        set_zone_effect(dev, z, &effect.zone_effect())?;
    }
    Ok(())
}

/// Take the LEDs from the firmware (mouse/keyboard: 0x8071, headset: 0x0620).
pub fn claim(dev: &mut Device) -> Result<()> {
    if dev.feature(RGB_EFFECTS).is_some() {
        // If a previous crashed process left software control active, release
        // it and let the firmware settle back to onboard mode first.
        if let Ok(r) = dev.call(RGB_EFFECTS, 5, &[0x00]) {
            if r.get(1).copied().unwrap_or(0) != 0 {
                let _ = release(dev);
                std::thread::sleep(std::time::Duration::from_millis(1500));
            }
        }
        // Stop the firmware's profile-driven lighting / power handling first.
        if dev.feature(PROFILE_MANAGEMENT).is_some() {
            dev.call(PROFILE_MANAGEMENT, 6, &[0x05])?;
        } else if dev.feature(ONBOARD_PROFILES).is_some() {
            dev.call(ONBOARD_PROFILES, 1, &[0x02])?;
        }
        // SetSWControl: [set, mode 3 = host, flags 0x04 = firmware still reports idle]
        dev.call(RGB_EFFECTS, 5, &[0x01, 0x03, 0x04])?;
        // Ensure RGB power mode is Active (1). If the device had been untouched
        // past its onboard idle timeout (e.g. clicking Apply with the mouse while
        // the keyboard is idle), RgbPowerMode is 2 (idle) and firmware animations
        // such as Breathe/Cycle/Wave will not run until set back to 1 after fn 5.
        let _ = dev.call(RGB_EFFECTS, 8, &[0x01, 0x01, 0x00]);
        return Ok(());
    }
    if dev.feature(HEADSET_RGB_HOSTMODE).is_some() {
        dev.call(HEADSET_RGB_HOSTMODE, 8, &[0x01])?;
        return Ok(());
    }
    Err(Error::FeatureNotSupported(RGB_EFFECTS))
}

/// Give the LEDs back to the firmware; the device shows its own lighting again.
pub fn release(dev: &mut Device) -> Result<()> {
    if dev.feature(RGB_EFFECTS).is_some() {
        dev.call(RGB_EFFECTS, 5, &[0x01, 0x00, 0x00])?;
        if dev.feature(PROFILE_MANAGEMENT).is_some() {
            dev.call(PROFILE_MANAGEMENT, 6, &[0x03])?;
        } else if dev.feature(ONBOARD_PROFILES).is_some() {
            dev.call(ONBOARD_PROFILES, 1, &[0x01])?;
        }
        return Ok(());
    }
    if dev.feature(HEADSET_RGB_HOSTMODE).is_some() {
        dev.call(HEADSET_RGB_HOSTMODE, 8, &[0x00])?;
        return Ok(());
    }
    Err(Error::FeatureNotSupported(RGB_EFFECTS))
}

/// Encode `effect` for a 0x8071 zone; returns (effect index in zone, 10 param bytes).
/// Layouts: Solaar's LEDEffects table, confirmed for the G915 X by a G Hub capture.
fn encode_zone_effect(zone: &Zone, effect: &Effect) -> Result<(u8, [u8; 10])> {
    let ids = effect_ids(effect);
    let info = ids
        .iter()
        .find_map(|id| zone.effects.iter().find(|e| e.id == *id))
        .ok_or(Error::BadReply("this zone doesn't support that effect"))?;
    let mut p = [0u8; 10];
    let period = |p: &mut [u8; 10], at: usize, ms: u16| p[at..at + 2].copy_from_slice(&ms.to_be_bytes());
    match (effect.zone_effect(), info.id) {
        (Effect::Static(c), _) => p[0..3].copy_from_slice(&c),
        // color @0, period @3-4, form @5, intensity @6
        (Effect::Breathe { color, period_ms, intensity }, _) => {
            p[0..3].copy_from_slice(&color);
            period(&mut p, 3, period_ms);
            p[6] = intensity;
        }
        // 0x15: saturation @1, period @6-7, intensity @8
        (Effect::Cycle { period_ms, intensity, saturation }, 0x15) => {
            p[1] = saturation;
            period(&mut p, 6, period_ms);
            p[8] = intensity;
        }
        // 0x03: period @5-6, intensity @7
        (Effect::Cycle { period_ms, intensity, .. }, _) => {
            period(&mut p, 5, period_ms);
            p[7] = intensity;
        }
        // 0x16: saturation @1, period @6-7, intensity @8, direction @9
        (Effect::Wave { period_ms, intensity, saturation, direction }, 0x16) => {
            p[1] = saturation;
            period(&mut p, 6, period_ms);
            p[8] = intensity;
            p[9] = direction;
        }
        // 0x04: period @6-7, direction @9
        (Effect::Wave { period_ms, direction, .. }, _) => {
            period(&mut p, 6, period_ms);
            p[9] = direction;
        }
        // 0x17: color @0, saturation @3, period @6-7
        (Effect::Ripple { color, period_ms, saturation }, _) => {
            p[0..3].copy_from_slice(&color);
            p[3] = saturation;
            period(&mut p, 6, period_ms);
        }
        // 0x18: primary @0, secondary @3, period @6-7, intensity @8
        (Effect::Pulsar { primary, secondary, period_ms, intensity }, _) => {
            p[0..3].copy_from_slice(&primary);
            p[3..6].copy_from_slice(&secondary);
            period(&mut p, 6, period_ms);
            p[8] = intensity;
        }
        (Effect::Off, _) | (Effect::Starlight { .. } | Effect::Echo { .. } | Effect::Animation { .. }, _) => {}
    }
    Ok((info.index, p))
}

/// Set an effect on one zone. Needs `claim()` first.
///
/// The last byte is always 1, as Solaar sends it for every live change and
/// every dim step. With 0 the device keeps showing its per-key layer once
/// per-key colors have been painted, so animations never appear.
pub fn set_zone_effect(dev: &mut Device, zone: &Zone, effect: &Effect) -> Result<()> {
    let (index, params) = encode_zone_effect(zone, effect)?;
    let mut msg = vec![zone.index, index];
    msg.extend_from_slice(&params);
    msg.push(0x01);
    dev.call(RGB_EFFECTS, 1, &msg)?;
    Ok(())
}

/// IDs of the individually addressable LEDs (keys on a keyboard).
pub fn per_key_ids(dev: &mut Device) -> Result<Vec<u8>> {
    // getInfo(0, page) -> [?, ?, 14-byte bitmap]; three pages cover ids 0..=255
    let mut bitmap = Vec::new();
    for page in 0..3u8 {
        let r = dev.call(PER_KEY_LIGHTING_V2, 0, &[0x00, page])?;
        bitmap.extend_from_slice(r.get(2..).ok_or(Error::BadReply("key bitmap"))?);
    }
    Ok((1..=254u16)
        .filter(|&i| bitmap.get(i as usize / 8).is_some_and(|b| b >> (i % 8) & 1 == 1))
        .map(|i| i as u8)
        .collect())
}

/// Paint individual LEDs, then commit the frame. Needs `claim()` and a Static zone effect.
pub fn set_per_key(dev: &mut Device, colors: &[(u8, Rgb)]) -> Result<()> {
    // Group LEDs by color: one "many keys, one color" call per 13 LEDs.
    let mut groups: Vec<(Rgb, Vec<u8>)> = Vec::new();
    for &(id, c) in colors {
        match groups.iter_mut().find(|(gc, _)| *gc == c) {
            Some((_, ids)) => ids.push(id),
            None => groups.push((c, vec![id])),
        }
    }
    let mut singles: Vec<u8> = Vec::new();
    for (c, ids) in &groups {
        if ids.len() >= 4 {
            for chunk in ids.chunks(13) {
                // setRgbZonesSingleValue (fn 6): [r, g, b, ids...]
                let mut msg = c.to_vec();
                msg.extend_from_slice(chunk);
                call_retry(dev, PER_KEY_LIGHTING_V2, 6, &msg)?;
            }
        } else {
            for &id in ids {
                singles.extend_from_slice(&[id, c[0], c[1], c[2]]);
            }
        }
    }
    // setIndividualRgbZones (fn 1): up to four [id, r, g, b] per message
    for chunk in singles.chunks(16) {
        call_retry(dev, PER_KEY_LIGHTING_V2, 1, chunk)?;
    }
    // frameEnd (fn 7) commits everything sent above
    call_retry(dev, PER_KEY_LIGHTING_V2, 7, &[0x00])?;
    Ok(())
}

/// Mice with firmware effect cards (G502 X PLUS) need their effect engine
/// stopped before per-key colors show. Call once after `claim()`.
pub fn prepare_mouse_per_key(dev: &mut Device, zone0_effect_count: u8) -> Result<()> {
    let mut msg = vec![0xFF, zone0_effect_count];
    msg.extend_from_slice(&[0u8; 10]);
    msg.push(0x01);
    dev.call(RGB_EFFECTS, 1, &msg)?;
    Ok(())
}

/// The keyboard answers Busy while it is still applying a frame; retry briefly.
fn call_retry(dev: &mut Device, feature: u16, function: u8, params: &[u8]) -> Result<Vec<u8>> {
    let mut delay = 30;
    loop {
        match dev.call(feature, function, params) {
            Err(Error::Device { code: 8, .. }) if delay <= 90 => {
                std::thread::sleep(std::time::Duration::from_millis(delay));
                delay += 30;
            }
            other => return other,
        }
    }
}

// ---------------------------------------------------------------------------
// Headset: HEADSET_RGB_ONBOARD_EFFECTS (0x0621) on cluster 0
// ---------------------------------------------------------------------------

/// Raw headset effect: [effect_id_hi, effect_id_lo, 7 parameter bytes].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeadsetEffectRaw(pub [u8; 9]);

impl HeadsetEffectRaw {
    pub fn describe(&self) -> String {
        let b = &self.0;
        let p = &b[2..];
        let hex = |c: &[u8]| format!("{:02x}{:02x}{:02x}", c[0], c[1], c[2]);
        match u16::from_be_bytes([b[0], b[1]]) {
            0 => format!("static #{}", hex(&p[0..3])),
            1 => format!("color cycle, intensity {}%, period {} ms", p[0], u16::from_be_bytes([p[1], p[2]])),
            2 => format!("color wave, intensity {}%, period {} ms, direction {}", p[0], u16::from_be_bytes([p[1], p[2]]), p[4]),
            3 => format!("breathing #{}, intensity {}%, period {} ms", hex(&p[0..3]), p[3], u16::from_be_bytes([p[4], p[5]])),
            4 => format!("dual color #{} + #{}, intensity {}%", hex(&p[0..3]), hex(&p[3..6]), p[6]),
            5 => "custom".to_string(),
            id => format!("effect {id}"),
        }
    }
}

pub fn headset_effect(dev: &mut Device) -> Result<HeadsetEffectRaw> {
    // getRGBClusterEffect(cluster 0) -> [cluster, effect_id(2), 7 params]
    let r = dev.call(HEADSET_RGB_ONBOARD_EFFECTS, 2, &[0])?;
    let b: [u8; 9] = r.get(1..10).ok_or(Error::BadReply("headset effect"))?.try_into().unwrap();
    Ok(HeadsetEffectRaw(b))
}

pub fn encode_headset_effect(effect: &Effect) -> Result<HeadsetEffectRaw> {
    let mut b = [0u8; 9];
    let p = &mut b[2..];
    let id: u16 = match *effect {
        Effect::Off => {
            // Static black turns the LEDs off.
            0
        }
        Effect::Static(c) => {
            p[0..3].copy_from_slice(&c);
            0
        }
        Effect::Cycle { period_ms, intensity, .. } => {
            p[0] = intensity.min(100);
            p[1..3].copy_from_slice(&period_ms.to_be_bytes());
            p[3] = 255;
            1
        }
        Effect::Wave { period_ms, intensity, direction, .. } => {
            p[0] = intensity.min(100);
            p[1..3].copy_from_slice(&period_ms.to_be_bytes());
            p[3] = 255;
            p[4] = direction.min(3);
            2
        }
        Effect::Breathe { color, period_ms, intensity } => {
            p[0..3].copy_from_slice(&color);
            p[3] = intensity.min(100);
            p[4..6].copy_from_slice(&period_ms.to_be_bytes());
            3
        }
        Effect::Pulsar { .. }
        | Effect::Ripple { .. }
        | Effect::Starlight { .. }
        | Effect::Echo { .. }
        | Effect::Animation { .. } => {
            return Err(Error::BadReply("the headset doesn't support that effect"));
        }
    };
    b[0..2].copy_from_slice(&id.to_be_bytes());
    Ok(HeadsetEffectRaw(b))
}

/// Set the headset effect. Needs `claim()` first.
pub fn set_headset_effect(dev: &mut Device, effect: &HeadsetEffectRaw) -> Result<()> {
    // setRGBClusterEffect (fn 3): [cluster, effect_id(2), 7 params]
    let mut msg = vec![0u8];
    msg.extend_from_slice(&effect.0);
    dev.call(HEADSET_RGB_ONBOARD_EFFECTS, 3, &msg)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Idle handling while the host owns the LEDs (RGB_EFFECTS 0x8071).
// Follows Solaar 1.1.20 rgb_power.py. While claimed, the firmware still
// reports user activity (fn1 event) but no longer dims or sleeps by itself.
// ---------------------------------------------------------------------------

/// Firmware idle and sleep timeouts in seconds (0 = disabled).
pub fn power_timers(dev: &mut Device) -> Result<(u16, u16)> {
    let r = dev.call(RGB_EFFECTS, 7, &[0x00])?;
    let b = r.get(3..7).ok_or(Error::BadReply("power timers"))?;
    Ok((u16::from_be_bytes([b[0], b[1]]), u16::from_be_bytes([b[2], b[3]])))
}

/// Re-push idle and sleep timeouts to the firmware so its idle countdown
/// restarts from zero (matches Solaar's `_write_firmware_idle_timeout`).
pub fn reset_power_timers(dev: &mut Device, (idle_s, sleep_s): (u16, u16)) -> Result<()> {
    if idle_s == 0 && sleep_s == 0 {
        return Ok(());
    }
    let [ih, il] = idle_s.to_be_bytes();
    let [sh, sl] = sleep_s.to_be_bytes();
    dev.call(RGB_EFFECTS, 7, &[0x01, 0x00, 0x00, ih, il, sh, sl])?;
    Ok(())
}

/// `Some(true)` for "user is active again", `Some(false)` for "user went idle".
pub fn activity_from_event(ev: &crate::Event) -> Option<bool> {
    match ev {
        crate::Event::Feature { feature_id: RGB_EFFECTS, function: 1, data } => Some(data.first().copied()? != 0),
        _ => None,
    }
}

/// After an idle event: let the firmware watch for activity while we dim.
pub fn enter_idle(dev: &mut Device) -> Result<()> {
    dev.call(RGB_EFFECTS, 5, &[0x01, 0x03, 0x02])?;
    Ok(())
}

/// Power the LEDs down (the firmware fades them out).
pub fn sleep_leds(dev: &mut Device) -> Result<()> {
    dev.call(RGB_EFFECTS, 8, &[0x01, 0x03, 0x00])?;
    Ok(())
}

/// Back to full control after idle or sleep. The caller re-sends its lighting.
pub fn wake(dev: &mut Device, was_asleep: bool) -> Result<()> {
    if was_asleep {
        // The first command after sleep is sometimes lost.
        let mut tries = 0;
        loop {
            match dev.call(RGB_EFFECTS, 5, &[0x01, 0x03, 0x04]) {
                Ok(_) => break,
                Err(e) if tries == 2 => return Err(e),
                Err(_) => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            }
        }
    } else {
        dev.call(RGB_EFFECTS, 5, &[0x01, 0x03, 0x04])?;
    }
    // SetRgbPowerMode(1 = Active) must follow SetSWControl so RgbPowerMode
    // returns to 1 even when woken from software rather than a keypress.
    let _ = dev.call(RGB_EFFECTS, 8, &[0x01, 0x01, 0x00]);
    Ok(())
}

/// Scale a color to `pct` percent brightness.
pub fn dim(c: Rgb, pct: u8) -> Rgb {
    c.map(|v| (v as u16 * pct as u16 / 100) as u8)
}

impl Effect {
    /// The same effect at `pct` percent brightness.
    pub fn dimmed(&self, pct: u8) -> Effect {
        let scale = |i: u8| (i as u16 * pct as u16 / 100) as u8;
        match *self {
            Effect::Off => Effect::Off,
            Effect::Static(c) => Effect::Static(dim(c, pct)),
            Effect::Breathe { color, period_ms, intensity } => {
                Effect::Breathe { color: dim(color, pct), period_ms, intensity }
            }
            Effect::Cycle { period_ms, intensity, saturation } => {
                Effect::Cycle { period_ms, intensity: scale(intensity), saturation }
            }
            Effect::Wave { period_ms, intensity, saturation, direction } => {
                Effect::Wave { period_ms, intensity: scale(intensity), saturation, direction }
            }
            Effect::Ripple { color, period_ms, saturation } => {
                Effect::Ripple { color: dim(color, pct), period_ms, saturation }
            }
            Effect::Pulsar { primary, secondary, period_ms, intensity } => {
                Effect::Pulsar { primary, secondary, period_ms, intensity: scale(intensity) }
            }
            Effect::Starlight { sky, star, stars, rate_ms } => {
                Effect::Starlight { sky: dim(sky, pct), star: dim(star, pct), stars, rate_ms }
            }
            Effect::Echo { press, background, period_ms } => {
                Effect::Echo { press: dim(press, pct), background: dim(background, pct), period_ms }
            }
            Effect::Animation { style, color, color2, period_ms, brightness, intensity } => Effect::Animation {
                style,
                color: dim(color, pct),
                color2: dim(color2, pct),
                period_ms,
                brightness,
                intensity,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zone(index: u8, ids: &[u16]) -> Zone {
        let effects = ids
            .iter()
            .enumerate()
            .map(|(i, &id)| ZoneEffectInfo { index: i as u8, id, capabilities: 0, default_period: 0 })
            .collect();
        Zone { index, location: if index == GLOBAL_ZONE { 0xFFFF } else { index as u16 + 1 }, effects }
    }

    /// The G915 X's zones, as it reports them.
    fn g915x() -> Vec<Zone> {
        vec![
            zone(0, &[0x00, 0x01, 0x0A, 0x15, 0x16, 0x17]),
            zone(1, &[0x00, 0x01, 0x0A, 0x15]),
            zone(GLOBAL_ZONE, &[0x0C, 0x13, 0x16, 0x17, 0x0A, 0x15, 0x18, 0x19]),
        ]
    }

    /// (zone, effect index, params) for each target, as hex like the capture notes.
    fn wire(effect: Effect) -> Vec<String> {
        let zones = g915x();
        effect_targets(&zones, &effect)
            .into_iter()
            .map(|z| {
                let (index, p) = encode_zone_effect(z, &effect).unwrap();
                let mut b = vec![z.index, index];
                b.extend_from_slice(&p);
                b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" ")
            })
            .collect()
    }

    // Expected bytes are copied from the G Hub capture (2026-12-21).
    #[test]
    fn cycle_matches_g_hub() {
        let e = Effect::Cycle { period_ms: 19100, intensity: 100, saturation: 255 };
        assert_eq!(wire(e), ["00 03 00 ff 00 00 00 00 4a 9c 64 00", "01 03 00 ff 00 00 00 00 4a 9c 64 00"]);
        let e = Effect::Cycle { period_ms: 5000, intensity: 100, saturation: 0x3e };
        assert_eq!(wire(e)[0], "00 03 00 3e 00 00 00 00 13 88 64 00");
    }

    #[test]
    fn breathe_matches_g_hub() {
        let e = Effect::Breathe { color: [0x00, 0xFF, 0xFF], period_ms: 14700, intensity: 47 };
        assert_eq!(wire(e), ["00 02 00 ff ff 39 6c 00 2f 00 00 00", "01 02 00 ff ff 39 6c 00 2f 00 00 00"]);
    }

    #[test]
    fn wave_goes_to_whole_keyboard() {
        let e = Effect::Wave { period_ms: 12700, intensity: 44, saturation: 0x6a, direction: 1 };
        assert_eq!(wire(e), ["ff 02 00 6a 00 00 00 00 31 9c 2c 01"]);
        let e = Effect::Wave { period_ms: 5000, intensity: 100, saturation: 255, direction: 8 };
        assert_eq!(wire(e), ["ff 02 00 ff 00 00 00 00 13 88 64 08"]);
    }

    #[test]
    fn ripple_matches_g_hub() {
        let e = Effect::Ripple { color: [0x10, 0x1F, 0xE1], period_ms: 150, saturation: 255 };
        assert_eq!(wire(e), ["ff 03 10 1f e1 ff 00 00 00 96 00 00"]);
    }

    #[test]
    fn pulsar_matches_g_hub() {
        let e = Effect::Pulsar { primary: [0, 0xFF, 0x19], secondary: [0xFC, 0x21, 0], period_ms: 3000, intensity: 100 };
        assert_eq!(wire(e), ["ff 06 00 ff 19 fc 21 00 0b b8 64 00"]);
    }

    #[test]
    fn off_and_fixed_go_to_each_zone() {
        assert_eq!(wire(Effect::Off), ["00 00 00 00 00 00 00 00 00 00 00 00", "01 00 00 00 00 00 00 00 00 00 00 00"]);
        assert_eq!(wire(Effect::Static([0xFF, 0, 0x0F])).len(), 2);
    }

    #[test]
    fn keyboard_effect_menu() {
        use EffectKind::*;
        assert_eq!(supported_kinds(&g915x()), [Off, Static, Breathe, Cycle, Wave, Ripple, Pulsar]);
    }
}

/// Per-key LED id for a HID keyboard usage (G915 X numbering: main keys are
/// usage - 3, the eight modifiers 104-111). None for keys without one here.
pub fn led_for_usage(usage: u8) -> Option<u8> {
    match usage {
        0x04..=0x73 => Some(usage - 3),
        0xE0..=0xE7 => Some(104 + usage - 0xE0),
        _ => None,
    }
}
