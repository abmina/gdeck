//! Reading device settings.
//!
//! Wire formats follow Solaar 1.1.20 (GPL-2.0-or-later):
//! settings_templates.py, hidpp20.py, centurion.py, advanced_para_eq.py, logivoice.py.
//! Reads come first; the functions that change a device are at the end of the file.

use crate::device::Device;
use crate::error::{Error, Result};

pub mod id {
    pub const UNIFIED_BATTERY: u16 = 0x1004;
    pub const ADJUSTABLE_DPI: u16 = 0x2201;
    pub const HIRES_WHEEL: u16 = 0x2121;
    pub const REPORT_RATE: u16 = 0x8060;
    pub const ONBOARD_PROFILES: u16 = 0x8100;
    pub const BRIGHTNESS_CONTROL: u16 = 0x8040;
    pub const FULL_KEY_CUSTOMIZATION: u16 = 0x1B05;

    pub const CENTURION_BATTERY_SOC: u16 = 0x0104;
    pub const CENTURION_AUTO_SLEEP: u16 = 0x0108;
    pub const HEADSET_ADVANCED_PARA_EQ: u16 = 0x020D;
    pub const HEADSET_MIC_MUTE: u16 = 0x0601;
    pub const HEADSET_SIDETONE: u16 = 0x0604;
    pub const HEADSET_MIC_GAIN: u16 = 0x0611;
    pub const HEADSET_BATTERY_SAVER: u16 = 0x0618;

    /// LogiVoice processing blocks, each with an on/off state.
    pub const LOGIVOICE: &[(u16, &str)] = &[
        (0x0901, "Noise reduction"),
        (0x0902, "Noise gate"),
        (0x0903, "Compressor"),
        (0x0904, "De-esser"),
        (0x0905, "De-popper"),
        (0x0907, "High-pass filter"),
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Charging {
    Discharging,
    Charging,
    AlmostFull,
    Full,
    SlowCharging,
    Error(u8),
}

#[derive(Debug, Clone, Copy)]
pub struct Battery {
    pub percent: u8,
    pub charging: Charging,
}

#[derive(Debug, Clone)]
pub struct EqBand {
    pub freq_hz: u16,
    /// 0x00 = high-pass, otherwise peaking.
    pub filter_type: u8,
    pub gain_db: f32,
}

#[derive(Debug, Clone)]
pub enum Value {
    Bool(bool),
    Int { value: i32, min: i32, max: i32, unit: &'static str },
    Choice { value: String, choices: Vec<String> },
    Eq { bands: Vec<EqBand>, min_db: f32, max_db: f32, slot: u8 },
}

#[derive(Debug)]
pub struct Setting {
    /// Stable identifier, used by `write`.
    pub key: String,
    pub label: String,
    pub value: Result<Value>,
    /// Whether `write` can change this setting.
    pub writable: bool,
}

/// Settings `write` can change. LogiVoice keys are "logivoice-<feature id in hex>".
const WRITABLE: &[&str] = &[
    // report-rate: rejected (InvalidArgument) while the mouse is in onboard-profile mode;
    // it lives in the onboard profile, so it needs profile editing.
    "dpi", "wheel-hires", "wheel-invert", "brightness",
    "sidetone", "mic-gain", "auto-sleep", "eco-mode", "custom-assignment",
];

fn is_writable(key: &str) -> bool {
    WRITABLE.contains(&key) || key.starts_with("logivoice-")
}

/// Battery state carried by a device event (UnifiedBattery or Centurion battery
/// event, function 0), which uses the same layout as the status reply.
pub fn battery_from_event(event: &crate::device::Event) -> Option<Battery> {
    let crate::device::Event::Feature { feature_id, function: 0, data } = event else { return None };
    match *feature_id {
        id::UNIFIED_BATTERY => decode_unified_battery(data).ok(),
        id::CENTURION_BATTERY_SOC => decode_centurion_battery(data).ok(),
        _ => None,
    }
}

/// Settings whose value a device event may have changed, so they should be re-read.
/// For example the DPI buttons send OnboardProfiles events (fn 0 profile change,
/// fn 1 DPI step change, per Solaar's notifications.py).
pub fn settings_affected_by(event: &crate::device::Event) -> &'static [&'static str] {
    let crate::device::Event::Feature { feature_id, .. } = event else { return &[] };
    match *feature_id {
        id::ONBOARD_PROFILES => &["onboard-profile", "dpi"],
        id::ADJUSTABLE_DPI => &["dpi"],
        id::BRIGHTNESS_CONTROL => &["brightness"],
        id::HEADSET_SIDETONE => &["sidetone"],
        id::HEADSET_MIC_GAIN => &["mic-gain"],
        id::HEADSET_BATTERY_SAVER => &["eco-mode"],
        id::CENTURION_AUTO_SLEEP => &["auto-sleep"],
        _ => &[],
    }
}

pub fn battery(dev: &mut Device) -> Option<Result<Battery>> {
    if dev.feature(id::UNIFIED_BATTERY).is_some() {
        return Some(dev.call(id::UNIFIED_BATTERY, 1, &[]).and_then(|r| decode_unified_battery(&r)));
    }
    if dev.feature(id::CENTURION_BATTERY_SOC).is_some() {
        return Some(dev.call(id::CENTURION_BATTERY_SOC, 0, &[]).and_then(|r| decode_centurion_battery(&r)));
    }
    None
}

fn decode_unified_battery(r: &[u8]) -> Result<Battery> {
    // getStatus / event -> [percent, level bits, charging status, external power]
    {
        {
            need(r, 3)?;
            let charging = match r[2] {
                0 => Charging::Discharging,
                1 => Charging::Charging,
                2 => Charging::AlmostFull,
                3 => Charging::Full,
                4 => Charging::SlowCharging,
                e => Charging::Error(e),
            };
            // Some devices only report a level: 8 full, 4 good, 2 low, 1 critical.
            let percent = if r[0] != 0 {
                r[0]
            } else {
                match r[1] {
                    8 => 100,
                    4 => 50,
                    2 => 20,
                    1 => 5,
                    _ => 0,
                }
            };
            // External power (byte 3): 0 none, 1 wired, 2 wireless. A device resting on a
            // charging pad may report "discharging" here while still being powered.
            let charging = match (charging, r.get(3).copied().unwrap_or(0)) {
                (Charging::Discharging, 1 | 2) => Charging::Charging,
                (c, _) => c,
            };
            Ok(Battery { percent, charging })
        }
    }
}

fn decode_centurion_battery(r: &[u8]) -> Result<Battery> {
    // -> [percent, percent, status (0 discharging, 1/2 charging, 3 full)]
    need(r, 3)?;
    let charging = match r[2] {
        0 => Charging::Discharging,
        1 | 2 => Charging::Charging,
        3 => Charging::Full,
        e => Charging::Error(e),
    };
    Ok(Battery { percent: r[0], charging })
}

type Reader = fn(&mut Device) -> Result<Value>;

/// (feature, key, label, reader) for every fixed setting.
const SETTINGS: &[(u16, &str, &str, Reader)] = &[
    // Mouse / keyboard (HID++)
    (id::ONBOARD_PROFILES, "onboard-profile", "Onboard profile", read_onboard_profile),
    (id::ADJUSTABLE_DPI, "dpi", "Sensitivity (DPI)", read_dpi),
    (id::REPORT_RATE, "report-rate", "Report rate", read_report_rate),
    (id::HIRES_WHEEL, "wheel-hires", "Scroll wheel high resolution", |d| read_wheel_bit(d, 0x02)),
    (id::HIRES_WHEEL, "wheel-invert", "Scroll wheel inverted", |d| read_wheel_bit(d, 0x04)),
    (id::BRIGHTNESS_CONTROL, "brightness", "Brightness", read_brightness),
    // G Hub's "Custom assignment" switch: key remapping on/off (decoded from a G Hub capture).
    (id::FULL_KEY_CUSTOMIZATION, "custom-assignment", "Custom assignments", |d| read_bool(d, id::FULL_KEY_CUSTOMIZATION, 1)),
    // Headset (Centurion)
    (id::HEADSET_SIDETONE, "sidetone", "Sidetone", read_sidetone),
    (id::HEADSET_MIC_GAIN, "mic-gain", "Mic gain", read_mic_gain),
    // Mic mute (0x0601) is not readable on the G522: fn 1 answers OutOfRange (Solaar gets nothing
    // either). The device reports mute changes as events instead; handled with notifications later.
    (id::CENTURION_AUTO_SLEEP, "auto-sleep", "Auto sleep", read_auto_sleep),
    (id::HEADSET_BATTERY_SAVER, "eco-mode", "Eco mode (headset restarts when changed)", |d| read_bool(d, id::HEADSET_BATTERY_SAVER, 0)),
    (id::HEADSET_ADVANCED_PARA_EQ, "eq", "Equalizer", read_para_eq),
];

fn logivoice_feature(key: &str) -> Option<u16> {
    u16::from_str_radix(key.strip_prefix("logivoice-")?, 16).ok()
}

/// Read one setting by key.
pub fn read_one(dev: &mut Device, key: &str) -> Result<Value> {
    if let Some(feature) = logivoice_feature(key) {
        return read_bool(dev, feature, 1);
    }
    let &(_, _, _, reader) = SETTINGS.iter().find(|s| s.1 == key).ok_or(Error::BadReply("unknown setting"))?;
    reader(dev)
}

/// Read every setting this library knows for the device.
pub fn read_all(dev: &mut Device) -> Vec<Setting> {
    let mut out = Vec::new();
    for &(feature, key, label, reader) in SETTINGS {
        if dev.feature(feature).is_some() {
            out.push(Setting { key: key.into(), label: label.into(), value: reader(dev), writable: is_writable(key) });
        }
    }
    for &(feature, name) in id::LOGIVOICE {
        if dev.feature(feature).is_some() {
            let key = format!("logivoice-{feature:04x}");
            out.push(Setting { label: format!("Voice: {name}"), value: read_bool(dev, feature, 1), writable: true, key });
        }
    }
    out
}

fn need(r: &[u8], n: usize) -> Result<()> {
    if r.len() < n { Err(Error::BadReply("reply too short")) } else { Ok(()) }
}

fn read_bool(dev: &mut Device, feature: u16, function: u8) -> Result<Value> {
    let r = dev.call(feature, function, &[])?;
    need(&r, 1)?;
    Ok(Value::Bool(r[0] != 0))
}

fn read_onboard_profile(dev: &mut Device) -> Result<Value> {
    // getOnboardMode (fn 2): 1 = onboard, 2 = host
    let mode = dev.call(id::ONBOARD_PROFILES, 2, &[])?;
    need(&mode, 1)?;
    if mode[0] != 1 {
        return Ok(Value::Choice { value: "Disabled (host mode)".into(), choices: vec![] });
    }
    // getCurrentProfile (fn 4) -> [sector_hi, sector_lo]
    let cur = dev.call(id::ONBOARD_PROFILES, 4, &[])?;
    need(&cur, 2)?;
    let sector = u16::from_be_bytes([cur[0], cur[1]]);
    let name = if sector & 0x100 != 0 { format!("Read-only profile {}", sector & 0xFF) } else { format!("Profile {sector}") };
    Ok(Value::Choice { value: name, choices: vec![] })
}

fn read_dpi(dev: &mut Device) -> Result<Value> {
    // getSensorDpiList(sensor 0) (fn 1), possibly over several pages.
    // Values are big-endian u16; 0xE000|step means "every `step` up to the next value"; 0 ends the list.
    let mut raw = Vec::new();
    for page in 0..16u8 {
        let r = dev.call(id::ADJUSTABLE_DPI, 1, &[0, 0, page])?;
        need(&r, 1)?;
        raw.extend_from_slice(&r[1..]);
        if raw.ends_with(&[0, 0]) {
            break;
        }
    }
    let words: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).take_while(|&w| w != 0).collect();
    let mut list: Vec<i32> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let w = words[i];
        if w >> 13 == 0b111 {
            let step = (w & 0x1FFF) as i32;
            let last = *words.get(i + 1).ok_or(Error::BadReply("dpi range"))? as i32;
            let start = *list.last().ok_or(Error::BadReply("dpi range"))?;
            list.extend((start + step..=last).step_by(step.max(1) as usize));
            i += 2;
        } else {
            list.push(w as i32);
            i += 1;
        }
    }
    // getSensorDpi (fn 2) -> [sensor, dpi_hi, dpi_lo, default_hi, default_lo]
    let r = dev.call(id::ADJUSTABLE_DPI, 2, &[0])?;
    need(&r, 5)?;
    let mut dpi = u16::from_be_bytes([r[1], r[2]]) as i32;
    if dpi == 0 {
        dpi = u16::from_be_bytes([r[3], r[4]]) as i32;
    }
    Ok(Value::Int { value: dpi, min: *list.first().unwrap_or(&dpi), max: *list.last().unwrap_or(&dpi), unit: "DPI" })
}

fn read_report_rate(dev: &mut Device) -> Result<Value> {
    // getReportRateList (fn 0) -> bit n set = (n+1) ms supported; getReportRate (fn 1) -> ms
    let list = dev.call(id::REPORT_RATE, 0, &[])?;
    let cur = dev.call(id::REPORT_RATE, 1, &[])?;
    need(&list, 1)?;
    need(&cur, 1)?;
    let hz = |ms: u8| format!("{} Hz", 1000 / ms as u32);
    let choices = (0..8).filter(|b| list[0] & (1 << b) != 0).map(|b| hz(b + 1)).collect();
    Ok(Value::Choice { value: hz(cur[0].max(1)), choices })
}

fn read_wheel_bit(dev: &mut Device, mask: u8) -> Result<Value> {
    // getMode (fn 1) -> bits: 0x01 diverted, 0x02 high resolution, 0x04 inverted
    let r = dev.call(id::HIRES_WHEEL, 1, &[])?;
    need(&r, 1)?;
    Ok(Value::Bool(r[0] & mask != 0))
}

fn read_brightness(dev: &mut Device) -> Result<Value> {
    // getInfo (fn 0) -> [max_hi, max_lo, steps/flags, caps, min_hi, min_lo]
    let info = dev.call(id::BRIGHTNESS_CONTROL, 0, &[])?;
    need(&info, 6)?;
    let max = u16::from_be_bytes([info[0], info[1]]) as i32;
    let min = u16::from_be_bytes([info[4], info[5]]) as i32;
    // getBrightness (fn 1) -> [hi, lo]
    let r = dev.call(id::BRIGHTNESS_CONTROL, 1, &[])?;
    need(&r, 2)?;
    Ok(Value::Int { value: u16::from_be_bytes([r[0], r[1]]) as i32, min, max, unit: "" })
}

fn read_sidetone(dev: &mut Device) -> Result<Value> {
    let version = dev.feature(id::HEADSET_SIDETONE).map_or(0, |f| f.version);
    // getSidetone (fn 0): v1 [mic_count, mic_id, level], v2 [mic_count, mic_id, reserved, level]
    let r = dev.call(id::HEADSET_SIDETONE, 0, &[])?;
    let skip = if version > 1 { 3 } else { 2 };
    need(&r, skip + 1)?;
    let level = r[skip] as i32;
    // v2: level is a gain step 0..N-1
    let steps = if version > 1 { sidetone_steps(dev) } else { 101 };
    let percent = (level as f32 * 100.0 / (steps - 1) as f32).round() as i32;
    Ok(Value::Int { value: percent, min: 0, max: 100, unit: "%" })
}

fn read_mic_gain(dev: &mut Device) -> Result<Value> {
    // getInfo (fn 0) -> [min (i8), max (i8)]; getMicGain (fn 1) -> [gain (i8)]
    let info = dev.call(id::HEADSET_MIC_GAIN, 0, &[])?;
    need(&info, 2)?;
    let r = dev.call(id::HEADSET_MIC_GAIN, 1, &[])?;
    need(&r, 1)?;
    Ok(Value::Int { value: r[0] as i8 as i32, min: info[0] as i8 as i32, max: info[1] as i8 as i32, unit: "" })
}

fn read_auto_sleep(dev: &mut Device) -> Result<Value> {
    // getTimers (fn 0): v3 [reserved, timer], v4+ [timer_a, timer_b, timer_c]; user timer in minutes, 0 = never
    let version = dev.feature(id::CENTURION_AUTO_SLEEP).map_or(0, |f| f.version);
    let r = dev.call(id::CENTURION_AUTO_SLEEP, 0, &[])?;
    let slot = if version == 3 { 1 } else { 0 };
    need(&r, slot + 1)?;
    Ok(Value::Int { value: r[slot] as i32, min: 0, max: 255, unit: "min (0 = never)" })
}

fn read_para_eq(dev: &mut Device) -> Result<Value> {
    let version = dev.feature(id::HEADSET_ADVANCED_PARA_EQ).map_or(0, |f| f.version);
    if version < 2 {
        return Err(Error::BadReply("EQ feature versions below 2 are not decoded yet"));
    }
    // getEQInfos (fn 0), v2: [?, ?, gain_min i8, gain_max i8, steps_hi, steps_lo, format, xy, ?, ro_presets, custom_presets, ...]
    let info = dev.call(id::HEADSET_ADVANCED_PARA_EQ, 0, &[])?;
    need(&info, 11)?;
    let min_db = info[2] as i8 as f32;
    let max_db = info[3] as i8 as f32;
    let steps = u16::from_be_bytes([info[4], info[5]]).max(2) as f32;
    // getActiveEQ (fn 3, direction 0 = playback) -> [slot]
    let slot = dev.call(id::HEADSET_ADVANCED_PARA_EQ, 3, &[0])?;
    need(&slot, 1)?;
    let slot = slot[0];
    // getCustomEQ (fn 1, direction, slot) -> [dir, N x (freq_hi, freq_lo, type, gain_hi, gain_lo)]
    let r = dev.call(id::HEADSET_ADVANCED_PARA_EQ, 1, &[0, slot])?;
    need(&r, 1)?;
    let bands = r[1..]
        .chunks_exact(5)
        .map(|b| (u16::from_be_bytes([b[0], b[1]]), b[2], u16::from_be_bytes([b[3], b[4]])))
        .take_while(|&(freq, _, _)| freq != 0)
        .map(|(freq_hz, filter_type, raw)| EqBand {
            freq_hz,
            filter_type,
            gain_db: min_db + (max_db - min_db) * raw as f32 / (steps - 1.0),
        })
        .collect();
    Ok(Value::Eq { bands, min_db, max_db, slot })
}

// ---------------------------------------------------------------------------
// Writing settings
// ---------------------------------------------------------------------------

/// Change one setting, identified by the key `read_all` reports.
/// `value` is text: a number ("1600", "20%"), "on"/"off", or a choice like "500 Hz".
/// Returns the value read back from the device after the write.
pub fn write(dev: &mut Device, key: &str, value: &str) -> Result<Value> {
    let int = |v: &str| {
        v.trim().trim_end_matches('%').trim_end_matches("Hz").trim().parse::<i32>().map_err(|_| Error::BadReply("expected a number"))
    };
    let flag = |v: &str| match v.trim().to_lowercase().as_str() {
        "on" | "true" | "1" | "yes" => Ok(true),
        "off" | "false" | "0" | "no" => Ok(false),
        _ => Err(Error::BadReply("expected on or off")),
    };
    match key {
        "brightness" => set_brightness(dev, int(value)?)?,
        "dpi" => set_dpi(dev, int(value)?)?,
        "report-rate" => set_report_rate(dev, int(value)?)?,
        "wheel-hires" => set_wheel_bit(dev, 0x02, flag(value)?)?,
        "wheel-invert" => set_wheel_bit(dev, 0x04, flag(value)?)?,
        "sidetone" => set_sidetone(dev, int(value)?)?,
        "mic-gain" => set_mic_gain(dev, int(value)?)?,
        "auto-sleep" => set_auto_sleep(dev, int(value)?)?,
        "eco-mode" => set_flag(dev, id::HEADSET_BATTERY_SAVER, 0, 1, flag(value)?)?,
        "custom-assignment" => {
            // Exactly what G Hub sends: fn1 [01, on] then fn3 [01, on]; fn1 [] reads it back.
            let on = flag(value)? as u8;
            dev.call(id::FULL_KEY_CUSTOMIZATION, 1, &[0x01, on])?;
            dev.call(id::FULL_KEY_CUSTOMIZATION, 3, &[0x01, on])?;
        }
        k => match logivoice_feature(k) {
            // LogiVoice: getState is fn 1, setState is fn 0
            Some(feature) => set_flag(dev, feature, 1, 0, flag(value)?)?,
            None => return Err(Error::BadReply("this setting can't be changed")),
        },
    }
    // Read back; a device that just restarted (G522 eco mode) may need a moment.
    let mut attempts = 0;
    loop {
        match read_one(dev, key) {
            Err(Error::Timeout) if attempts < 3 => {
                attempts += 1;
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            other => return other,
        }
    }
}

fn check_range(value: i32, min: i32, max: i32) -> Result<()> {
    if value < min || value > max { Err(Error::BadReply("value out of range")) } else { Ok(()) }
}

pub fn set_brightness(dev: &mut Device, value: i32) -> Result<()> {
    let Value::Int { min, max, .. } = read_brightness(dev)? else { unreachable!() };
    check_range(value, min, max)?;
    // setBrightness (fn 2) <- [hi, lo]
    dev.call(id::BRIGHTNESS_CONTROL, 2, &(value as u16).to_be_bytes())?;
    Ok(())
}

pub fn set_dpi(dev: &mut Device, value: i32) -> Result<()> {
    let Value::Int { min, max, .. } = read_dpi(dev)? else { unreachable!() };
    check_range(value, min, max)?;
    // setSensorDpi (fn 3) <- [sensor, hi, lo]
    let [hi, lo] = (value as u16).to_be_bytes();
    dev.call(id::ADJUSTABLE_DPI, 3, &[0, hi, lo])?;
    Ok(())
}

pub fn set_sidetone(dev: &mut Device, percent: i32) -> Result<()> {
    check_range(percent, 0, 100)?;
    let version = dev.feature(id::HEADSET_SIDETONE).map_or(0, |f| f.version);
    if version > 1 {
        let steps = sidetone_steps(dev);
        let level = ((steps - 1) as f32 * percent as f32 / 100.0).round() as u8;
        let r = dev.call(id::HEADSET_SIDETONE, 0, &[])?;
        need(&r, 4)?;
        if r[3] == level {
            return Ok(()); // the G522 rejects writes that change nothing
        }
        // setSidetone (fn 1) <- [mic_id, 0xFF, level]
        dev.call(id::HEADSET_SIDETONE, 1, &[0x01, 0xFF, level])?;
    } else {
        // v1: level is the percentage; setSidetone <- [mic_id, level]
        dev.call(id::HEADSET_SIDETONE, 1, &[0x01, percent as u8])?;
    }
    Ok(())
}

fn sidetone_steps(dev: &mut Device) -> i32 {
    // getSidetoneLevelSettings (fn 2): byte 2 = number of gain steps (v2 only)
    match dev.call(id::HEADSET_SIDETONE, 2, &[]) {
        Ok(s) if s.len() >= 3 && s[2] > 1 => s[2] as i32,
        _ => 101,
    }
}

pub fn set_report_rate(dev: &mut Device, hz: i32) -> Result<()> {
    if !(125..=1000).contains(&hz) || 1000 % hz != 0 {
        return Err(Error::BadReply("report rate must be 125, 250, 500 or 1000 Hz"));
    }
    let ms = (1000 / hz) as u8;
    let list = dev.call(id::REPORT_RATE, 0, &[])?;
    need(&list, 1)?;
    if list[0] & (1 << (ms - 1)) == 0 {
        return Err(Error::BadReply("the device doesn't support that report rate"));
    }
    // setReportRate (fn 2) <- [ms]
    dev.call(id::REPORT_RATE, 2, &[ms])?;
    Ok(())
}

pub fn set_wheel_bit(dev: &mut Device, mask: u8, on: bool) -> Result<()> {
    // read-modify-write getMode (fn 1) / setMode (fn 2)
    let r = dev.call(id::HIRES_WHEEL, 1, &[])?;
    need(&r, 1)?;
    let mode = if on { r[0] | mask } else { r[0] & !mask };
    if mode != r[0] {
        dev.call(id::HIRES_WHEEL, 2, &[mode])?;
    }
    Ok(())
}

pub fn set_mic_gain(dev: &mut Device, gain: i32) -> Result<()> {
    let Value::Int { value, min, max, .. } = read_mic_gain(dev)? else { unreachable!() };
    check_range(gain, min, max)?;
    if value != gain {
        // setMicGain (fn 2) <- [gain as i8]
        dev.call(id::HEADSET_MIC_GAIN, 2, &[gain as i8 as u8])?;
    }
    Ok(())
}

pub fn set_auto_sleep(dev: &mut Device, minutes: i32) -> Result<()> {
    check_range(minutes, 0, 255)?;
    // read-modify-write: only the user's timer slot changes, other slots are kept
    let version = dev.feature(id::CENTURION_AUTO_SLEEP).map_or(0, |f| f.version);
    let (len, slot) = match version {
        v if v >= 4 => (3, 0),
        3 => (2, 1),
        _ => (1, 0),
    };
    let r = dev.call(id::CENTURION_AUTO_SLEEP, 0, &[])?;
    need(&r, len)?;
    let mut payload = r[..len].to_vec();
    if payload[slot] == minutes as u8 {
        return Ok(()); // the G522 rejects writes that change nothing
    }
    payload[slot] = minutes as u8;
    dev.call(id::CENTURION_AUTO_SLEEP, 1, &payload)?;
    Ok(())
}

/// On/off feature with a get function and a set function taking one byte.
fn set_flag(dev: &mut Device, feature: u16, get_fn: u8, set_fn: u8, on: bool) -> Result<()> {
    let r = dev.call(feature, get_fn, &[])?;
    need(&r, 1)?;
    if (r[0] != 0) == on {
        return Ok(());
    }
    match dev.call(feature, set_fn, &[on as u8]) {
        // The G522 applies eco mode but never answers the set; check the result instead.
        // Switching G522 eco mode restarts the headset, so the set never gets a reply.
        // Wait for it to come back (up to ~15 s), then confirm the new state.
        Err(Error::Timeout) => {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
            while std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(1000));
                if let Ok(Value::Bool(now)) = read_bool(dev, feature, get_fn) {
                    return if now == on { Ok(()) } else { Err(Error::BadReply("the device ignored the change")) };
                }
            }
            Err(Error::Timeout)
        }
        other => other.map(|_| ()),
    }
}
