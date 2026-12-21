//! Centurion transport (G522 and other recent LIGHTSPEED headsets).
//!
//! Protocol notes are derived from Solaar 1.1.20 (GPL-2.0-or-later),
//! lib/logitech_receiver/{base,device,hidpp20}.py.
//!
//! Frame (64 bytes), "addressed" variant with report ID 0x50:
//!   [0x50, device_addr, cpl_len, flags, payload..., zero padding]
//! The plain variant (0x51, PRO X 2) drops device_addr:
//!   [0x51, cpl_len, flags, payload..., zero padding]
//! cpl_len = payload length + 1 (it counts the flags byte).
//!
//! Dongle request payload:  [feature_index, function<<4 | sw_id, params...]
//! Dongle error payload:    [0xFF, feature_index, function<<4 | sw_id, code]
//!
//! The headset itself sits behind the dongle's CentPPBridge feature (0x0003).
//! A bridged request is a dongle request to the bridge's function 1:
//!   [bridge_idx, 0x10 | sw_id, dev_id<<4 | len_hi, len_lo,
//!    0x00 (sub_cpl), sub_feature_index, sub_function<<4 | sw_id, params...]
//! The dongle first ACKs with [bridge_idx, 0x10 | sw_id, ...], then delivers
//! the headset's answer as an event (sw_id 0):
//!   [bridge_idx, 0x10, hdr_hi, hdr_lo, 0x00, sub_feature_index, sub_fn_sw, data...]
//! A headset error replaces sub_feature_index with 0xFF:
//!   [..., 0x00, 0xFF, sub_feature_index, sub_fn_sw, code]
//! Headset notifications carry sub_cpl = 0xFF and are skipped here.

use crate::channel::{Channel, Notification, Protocol, next_sw_id};
use crate::error::{Error, Result};
use crate::hidraw::Hidraw;
use std::time::Duration;

pub const REPORT_ADDRESSED: u8 = 0x50;
pub const REPORT_PLAIN: u8 = 0x51;
const FRAME_SIZE: usize = 64;
const TIMEOUT: Duration = Duration::from_millis(1500);
const PROBE_TIMEOUT: Duration = Duration::from_millis(5);
/// Address the G522 dongle answers on; tried first to skip most of the scan.
const KNOWN_ADDRS: &[u8] = &[0x23];

/// Feature IDs that mean something different on Centurion than on HID++ 2.0.
pub const FEATURE_CENT_PP_BRIDGE: u16 = 0x0003;

pub struct CenturionLink {
    pub(crate) dev: Hidraw,
    report_id: u8,
    device_addr: u8,
}

impl CenturionLink {
    /// Open the link, discovering the dongle's address for the 0x50 variant.
    pub fn connect(mut dev: Hidraw) -> Result<Self> {
        if dev.info.has_report(REPORT_PLAIN) {
            return Ok(Self { dev, report_id: REPORT_PLAIN, device_addr: 0 });
        }
        // The dongle ignores frames sent to the wrong address, so try each
        // address with Root.getProtocolVersion until one answers.
        let probe_order = KNOWN_ADDRS.iter().copied().chain((0..=255u8).filter(|a| !KNOWN_ADDRS.contains(a)));
        for addr in probe_order {
            let mut link = Self { dev, report_id: REPORT_ADDRESSED, device_addr: addr };
            link.send(&[0x00, 0x10, 0, 0, 0], 0)?;
            let answered = matches!(
                link.dev.read_until(PROBE_TIMEOUT, |r| (r.first() == Some(&REPORT_ADDRESSED)).then_some(Ok(r[1]))),
                Ok(_)
            );
            if answered {
                // Use the address the dongle reports, and drain the rest of the reply.
                while let Ok(Some(_)) = link.dev.read_timeout(Duration::from_millis(20)) {}
                return Ok(link);
            }
            dev = link.dev;
        }
        Err(Error::Timeout)
    }

    fn send(&mut self, payload: &[u8], flags: u8) -> Result<()> {
        let mut frame = Vec::with_capacity(FRAME_SIZE);
        frame.push(self.report_id);
        if self.report_id == REPORT_ADDRESSED {
            frame.push(self.device_addr);
        }
        frame.push(payload.len() as u8 + 1);
        frame.push(flags);
        frame.extend_from_slice(payload);
        assert!(frame.len() <= FRAME_SIZE, "multi-fragment sends are not implemented yet");
        frame.resize(FRAME_SIZE, 0);
        self.dev.write(&frame)
    }

}

/// Extract the CPL payload from a received frame, or None for other reports.
fn unwrap_frame(r: &[u8]) -> Option<Vec<u8>> {
    let (len_at, start) = match r.first()? {
        &REPORT_ADDRESSED => (2, 4),
        &REPORT_PLAIN => (1, 3),
        _ => return None,
    };
    let cpl_len = *r.get(len_at)? as usize;
    let end = (start + cpl_len.saturating_sub(1)).min(r.len());
    Some(r[start..end].to_vec())
}

impl CenturionLink {
    /// Request a feature on the dongle itself.
    pub fn dongle_request(&mut self, feature_index: u8, function: u8, params: &[u8]) -> Result<Vec<u8>> {
        let fn_sw = (function << 4) | next_sw_id();
        let mut payload = vec![feature_index, fn_sw];
        payload.extend_from_slice(params);
        self.send(&payload, 0)?;
        self.dev.read_until(TIMEOUT, |r| {
            let p = unwrap_frame(r)?;
            if p.len() >= 4 && p[0] == 0xFF && p[1] == feature_index && p[2] == fn_sw {
                return Some(Err(Error::Device { feature_index, function, code: p[3] }));
            }
            (p.len() >= 2 && p[0] == feature_index && p[1] == fn_sw).then(|| Ok(p[2..].to_vec()))
        })
    }

    /// Request a feature on the headset behind the dongle's bridge.
    pub fn bridge_request(&mut self, bridge_idx: u8, feature_index: u8, function: u8, params: &[u8]) -> Result<Vec<u8>> {
        let sw = next_sw_id();
        let sub_fn_sw = (function << 4) | sw;
        let mut sub = vec![0x00, feature_index, sub_fn_sw];
        sub.extend_from_slice(params);
        let len = sub.len();
        let mut payload = vec![bridge_idx, 0x10 | sw, ((len >> 8) & 0x0F) as u8, (len & 0xFF) as u8];
        payload.extend_from_slice(&sub);
        self.send(&payload, 0)?;

        self.dev.read_until(TIMEOUT, |r| {
            let p = unwrap_frame(r)?;
            // The ACK ([bridge_idx, 0x10 | sw]) is skipped: we wait for the event.
            if p.len() < 7 || p[0] != bridge_idx || p[1] != 0x10 || p[4] != 0x00 {
                return None;
            }
            if p[5] == 0xFF && p.len() >= 9 && p[6] == feature_index && p[7] == sub_fn_sw {
                return Some(Err(Error::Device { feature_index, function, code: p[8] }));
            }
            (p[5] == feature_index && p[6] == sub_fn_sw).then(|| Ok(p[7..].to_vec()))
        })
    }
}

/// Channel to the headset, through the dongle's bridge.
pub struct CenturionChannel {
    pub link: CenturionLink,
    pub bridge_index: u8,
}

impl Channel for CenturionChannel {
    fn protocol(&self) -> Protocol {
        Protocol::Centurion
    }

    fn request(&mut self, feature_index: u8, function: u8, params: &[u8]) -> Result<Vec<u8>> {
        self.link.bridge_request(self.bridge_index, feature_index, function, params)
    }

    fn raw_fd(&self) -> std::os::fd::RawFd {
        self.link.dev.raw_fd()
    }

    fn has_backlog(&self) -> bool {
        self.link.dev.has_backlog()
    }

    fn next_notification(&mut self, timeout: Duration) -> Result<Option<Notification>> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let Some(r) = self.link.dev.next_report(left)? else { return Ok(None) };
            // Bridge events carry sw id 0 (source: Solaar's listener, _handle_centurion_notification):
            // - function 0, ConnectionStateChangedEvent: [bridge_idx, 0x00, type<<4|len_hi, len_lo, ...];
            //   length 0 = headset disconnected, otherwise connected.
            // - function 1, MessageEvent wrapping a headset notification:
            //   [bridge_idx, 0x10, hdr_hi, hdr_lo, sub_cpl, sub_feature_index, sub_fn<<4 | 0, data...]
            //   (sub sw id 0 marks a notification; replies to our requests carry our sw id).
            if let Some(p) = unwrap_frame(&r) {
                if p.len() >= 4 && p[0] == self.bridge_index && p[1] == 0x00 {
                    let len = (((p[2] & 0x0F) as usize) << 8) | p[3] as usize;
                    return Ok(Some(Notification::Connection(len > 0)));
                }
                if p.len() >= 7 && p[0] == self.bridge_index && p[1] == 0x10 && p[5] != 0xFF && p[6] & 0x0F == 0 {
                    return Ok(Some(Notification::Feature { feature_index: p[5], function: p[6] >> 4, data: p[7..].to_vec() }));
                }
            }
            if left.is_zero() && !self.link.dev.has_backlog() {
                return Ok(None);
            }
        }
    }
}
