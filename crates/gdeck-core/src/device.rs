//! Device discovery and the per-device feature table.

use crate::centurion::{self, CenturionChannel, CenturionLink};
use crate::channel::{Channel, Notification, Protocol};

/// Something a device reported by itself.
#[derive(Debug, Clone)]
pub enum Event {
    Feature { feature_id: u16, function: u8, data: Vec<u8> },
    Connection(bool),
}
use crate::error::{Error, Result};
use crate::features;
use crate::hidpp::HidppChannel;
use crate::hidraw::{self, Hidraw, HidrawInfo};

/// LIGHTSPEED / Unifying receiver product IDs. Their own hidraw nodes are
/// skipped: hid-logitech-dj exposes each paired device on its own node.
const RECEIVER_PIDS: &[u16] = &[
    0xC52B, 0xC532, 0xC534, 0xC539, 0xC53A, 0xC53D, 0xC53F, 0xC541, 0xC545, 0xC547, 0xC548,
];

const ROOT: u16 = 0x0000;
const FEATURE_SET: u16 = 0x0001;
const DEVICE_NAME: u16 = 0x0005;

#[derive(Debug, Clone, Copy)]
pub struct FeatureInfo {
    pub index: u8,
    pub id: u16,
    pub version: u8,
    /// Type bits: 0x80 obsolete, 0x40 hidden, 0x20 engineering,
    /// 0x10 manufacturing-deactivatable, 0x08 compliance-deactivatable.
    pub flags: u8,
}

impl FeatureInfo {
    pub fn name(&self) -> Option<&'static str> {
        features::name(self.id)
    }

    pub fn is_hidden(&self) -> bool {
        self.flags & 0x60 != 0
    }

    pub fn flag_names(&self) -> Vec<&'static str> {
        [(0x80, "obsolete"), (0x40, "hidden"), (0x20, "engineering"), (0x10, "manuf-deactivatable"), (0x08, "compl-deactivatable")]
            .into_iter()
            .filter(|(bit, _)| self.flags & bit != 0)
            .map(|(_, n)| n)
            .collect()
    }
}

pub struct Device {
    pub name: String,
    pub hidraw: HidrawInfo,
    pub protocol_version: (u8, u8),
    pub features: Vec<FeatureInfo>,
    /// Centurion only: the dongle's own features (the headset's are in `features`).
    pub dongle_features: Vec<FeatureInfo>,
    channel: Box<dyn Channel>,
}

impl Device {
    pub fn protocol(&self) -> Protocol {
        self.channel.protocol()
    }

    pub fn feature(&self, id: u16) -> Option<&FeatureInfo> {
        self.features.iter().find(|f| f.id == id)
    }

    /// Call a function of a feature by feature ID.
    pub fn call(&mut self, feature_id: u16, function: u8, params: &[u8]) -> Result<Vec<u8>> {
        let index = self.feature(feature_id).ok_or(Error::FeatureNotSupported(feature_id))?.index;
        let result = self.channel.request(index, function, params);
        if trace_enabled() {
            let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" ");
            let reply = match &result {
                Ok(r) => hex(&r[..r.len().min(8)]),
                Err(e) => format!("ERROR {e}"),
            };
            eprintln!("[{:7.2}] [trace] {} {feature_id:04x} fn{function} [{}] -> {reply}", uptime(), self.name, hex(params));
        }
        result
    }

    /// File descriptor to wait on for this device's reports.
    pub fn raw_fd(&self) -> std::os::fd::RawFd {
        self.channel.raw_fd()
    }

    pub fn has_backlog(&self) -> bool {
        self.channel.has_backlog()
    }

    /// Next thing the device reported by itself, with the feature resolved to its ID.
    pub fn next_event(&mut self, timeout: std::time::Duration) -> Result<Option<Event>> {
        Ok(self.channel.next_notification(timeout)?.map(|n| match n {
            Notification::Connection(online) => Event::Connection(online),
            Notification::Feature { feature_index, function, data } => {
                let feature_id = self.features.iter().find(|f| f.index == feature_index).map_or(0xFFFF, |f| f.id);
                if trace_enabled() {
                    eprintln!("[{:7.2}] [trace] {} event {feature_id:04x} fn{function} {:02x?}", uptime(), self.name, &data[..data.len().min(8)]);
                }
                Event::Feature { feature_id, function, data }
            }
        }))
    }

    /// Raw access for exploration tools.
    pub fn request(&mut self, feature_index: u8, function: u8, params: &[u8]) -> Result<Vec<u8>> {
        self.channel.request(feature_index, function, params)
    }
}

/// Result of trying one hidraw node.
pub struct Probe {
    pub hidraw: HidrawInfo,
    pub result: Result<Device>,
}

/// Find every supported Logitech device and open it.
pub fn discover() -> Vec<Probe> {
    hidraw::enumerate(Some(hidraw::LOGITECH_VID))
        .into_iter()
        .filter_map(|info| {
            let result = if info.has_report(centurion::REPORT_ADDRESSED) || info.has_report(centurion::REPORT_PLAIN) {
                open_centurion(&info)
            } else if (info.has_report(0x10) || info.has_report(0x11)) && !RECEIVER_PIDS.contains(&info.product_id) {
                open_hidpp(&info)
            } else {
                return None;
            };
            Some(Probe { hidraw: info, result })
        })
        .collect()
}

pub fn open_hidpp(info: &HidrawInfo) -> Result<Device> {
    let mut ch = HidppChannel::new(Hidraw::open(info)?, 0xFF);
    // Root.getProtocolVersion (function 1); third param is an echoed ping byte.
    // A wireless device in power-saving mode can miss the first request while
    // its radio wakes up, so try a few times before calling it offline.
    let mut attempt = 0;
    let r = loop {
        match ch.request(0, 1, &[0, 0, 0x5A]) {
            Err(Error::Timeout | Error::Receiver { .. }) if attempt < 1 => attempt += 1,
            other => break other?,
        }
    };
    let protocol_version = (r[0], r[1]);
    let features = read_feature_table(&mut ch, FeatureSetLayout::Hidpp)?;
    let mut dev = Device {
        name: info.name.trim_start_matches("Logitech ").to_string(),
        hidraw: info.clone(),
        protocol_version,
        features,
        dongle_features: Vec::new(),
        channel: Box::new(ch),
    };
    if let Ok(name) = read_device_name(&mut dev) {
        dev.name = name;
    }
    Ok(dev)
}

pub fn open_centurion(info: &HidrawInfo) -> Result<Device> {
    let mut link = CenturionLink::connect(Hidraw::open(info)?)?;
    let dongle_features = read_feature_table(&mut DongleChannel(&mut link), FeatureSetLayout::Centurion)?;
    let bridge = dongle_features
        .iter()
        .find(|f| f.id == centurion::FEATURE_CENT_PP_BRIDGE)
        .ok_or(Error::FeatureNotSupported(centurion::FEATURE_CENT_PP_BRIDGE))?
        .index;
    let mut ch = CenturionChannel { link, bridge_index: bridge };
    let r = ch.request(0, 1, &[0, 0, 0x5A])?;
    let protocol_version = (r[0], r[1]);
    let features = read_feature_table(&mut ch, FeatureSetLayout::Centurion)?;
    let name = info.name.trim_start_matches("Logitech ").split(" - ").next().unwrap_or_default().to_string();
    Ok(Device { name, hidraw: info.clone(), protocol_version, features, dongle_features, channel: Box::new(ch) })
}

/// The dongle-level half of a Centurion link, as a Channel.
struct DongleChannel<'a>(&'a mut CenturionLink);

impl Channel for DongleChannel<'_> {
    fn protocol(&self) -> Protocol {
        Protocol::Centurion
    }
    fn raw_fd(&self) -> std::os::fd::RawFd {
        self.0.dev.raw_fd()
    }
    fn has_backlog(&self) -> bool {
        false
    }
    fn next_notification(&mut self, _: std::time::Duration) -> Result<Option<crate::channel::Notification>> {
        Ok(None)
    }
    fn request(&mut self, feature_index: u8, function: u8, params: &[u8]) -> Result<Vec<u8>> {
        self.0.dongle_request(feature_index, function, params)
    }
}

#[derive(Clone, Copy)]
enum FeatureSetLayout {
    /// getCount excludes Root; getFeatureID(1..=count) -> [id_hi, id_lo, type, version]
    Hidpp,
    /// getCount includes Root; getFeatureID(0..count) -> [remaining, id_hi, id_lo, type, version]
    Centurion,
}

fn read_feature_table(ch: &mut dyn Channel, layout: FeatureSetLayout) -> Result<Vec<FeatureInfo>> {
    // Root.getFeature(FeatureSet) -> [index, type, version]
    let fs = ch.request(0, 0, &FEATURE_SET.to_be_bytes())?;
    let fs_index = fs[0];
    if fs_index == 0 {
        return Err(Error::FeatureNotSupported(FEATURE_SET));
    }
    let count = ch.request(fs_index, 0, &[])?[0];
    let mut table = vec![FeatureInfo { index: 0, id: ROOT, version: 0, flags: 0 }];
    let range = match layout {
        FeatureSetLayout::Hidpp => 1..=count,
        FeatureSetLayout::Centurion => 1..=count.saturating_sub(1),
    };
    for index in range {
        let r = ch.request(fs_index, 1, &[index])?;
        let r = match layout {
            FeatureSetLayout::Hidpp => &r[..],
            FeatureSetLayout::Centurion => r.get(1..).ok_or(Error::BadReply("feature id"))?,
        };
        if r.len() < 4 {
            return Err(Error::BadReply("feature id"));
        }
        table.push(FeatureInfo { index, id: u16::from_be_bytes([r[0], r[1]]), flags: r[2], version: r[3] });
    }
    Ok(table)
}

fn read_device_name(dev: &mut Device) -> Result<String> {
    let len = dev.call(DEVICE_NAME, 0, &[])?[0] as usize;
    let mut name = Vec::new();
    while name.len() < len {
        let chunk = dev.call(DEVICE_NAME, 1, &[name.len() as u8])?;
        if chunk.iter().all(|&b| b == 0) {
            break;
        }
        name.extend_from_slice(&chunk);
    }
    name.truncate(len);
    let s = String::from_utf8_lossy(&name).trim_end_matches('\0').trim().to_string();
    if s.is_empty() { Err(Error::BadReply("empty name")) } else { Ok(s) }
}

/// `GDECK_TRACE=1` prints every feature call, its reply, and every event to stderr.
fn trace_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("GDECK_TRACE").is_some())
}

/// Seconds since the first trace line, for timestamps in debug output.
pub fn uptime() -> f32 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_secs_f32()
}
