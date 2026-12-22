//! HID++ 2.0 over hidraw.
//!
//! Long report (20 bytes): [0x11, device_index, feature_index, function<<4 | sw_id, params(16)]
//! Error reply:            [0x11, device_index, 0xFF, feature_index, function<<4 | sw_id, code, ...]
//! Receiver error (1.0):   [0x10, device_index, 0x8F, feature_index, function<<4 | sw_id, code, ...]
//!
//! On a LIGHTSPEED receiver, the kernel's hid-logitech-dj driver gives each
//! paired device its own hidraw node and fills in the device index itself, so
//! we always send 0xFF on those nodes.

use crate::channel::{Channel, Notification, Protocol, next_sw_id};
use crate::error::{Error, Result};
use crate::hidraw::Hidraw;
use std::time::Duration;

const SHORT: u8 = 0x10;
const LONG: u8 = 0x11;
const VERY_LONG: u8 = 0x12;
/// Logitech NKRO keyboard input report (G915 X): [0x01, modifiers, bitmap of
/// usages 0x04-0x73 (14 bytes), then 0x87-0x8B and 0x90-0x92 in one byte].
const KEYBOARD: u8 = 0x01;

/// Usages held down in a keyboard report.
pub fn keys_down(r: &[u8]) -> Vec<u8> {
    let mut keys = Vec::new();
    let mut bits = |byte: u8, first: u8, count: u8| {
        for b in 0..count {
            if byte & (1 << b) != 0 {
                keys.push(first + b);
            }
        }
    };
    if let Some(&m) = r.get(1) {
        bits(m, 0xE0, 8);
    }
    for (i, &byte) in r.iter().skip(2).take(14).enumerate() {
        bits(byte, 0x04 + 8 * i as u8, 8);
    }
    if let Some(&b) = r.get(16) {
        bits(b, 0x87, 5);
        bits(b >> 5, 0x90, 3);
    }
    keys
}
// A wireless device that has been quiet for a moment answers its first request
// late (G915 X: ~1.2 s measured), so this must be well above one second.
const TIMEOUT: Duration = Duration::from_millis(2500);

pub struct HidppChannel {
    dev: Hidraw,
    device_index: u8,
}

impl HidppChannel {
    pub fn new(dev: Hidraw, device_index: u8) -> Self {
        Self { dev, device_index }
    }
}

impl Channel for HidppChannel {
    fn protocol(&self) -> Protocol {
        Protocol::Hidpp20
    }

    fn raw_fd(&self) -> std::os::fd::RawFd {
        self.dev.raw_fd()
    }

    fn has_backlog(&self) -> bool {
        self.dev.has_backlog()
    }

    fn next_notification(&mut self, timeout: Duration) -> Result<Option<Notification>> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let Some(r) = self.dev.next_report(left)? else { return Ok(None) };
            if r.first() == Some(&KEYBOARD) && r.len() >= 16 {
                return Ok(Some(Notification::Keys(keys_down(&r))));
            }
            if r.len() < 5 || !matches!(r[0], SHORT | LONG | VERY_LONG) {
                if left.is_zero() && !self.dev.has_backlog() {
                    return Ok(None);
                }
                continue;
            }
            // HID++ 1.0 device connection notification (sub id 0x41): bit 6 of byte 4 = link lost
            if r[2] == 0x41 {
                return Ok(Some(Notification::Connection(r[4] & 0x40 == 0)));
            }
            // HID++ 2.0 events carry software id 0; replies and errors are skipped.
            if r[2] != 0xFF && r[2] != 0x8F && r[2] < 0x80 && r[3] & 0x0F == 0 {
                return Ok(Some(Notification::Feature { feature_index: r[2], function: r[3] >> 4, data: r[4..].to_vec() }));
            }
            if left.is_zero() && !self.dev.has_backlog() {
                return Ok(None);
            }
        }
    }

    fn request(&mut self, feature_index: u8, function: u8, params: &[u8]) -> Result<Vec<u8>> {
        assert!(function < 16 && params.len() <= 16);
        let fn_sw = (function << 4) | next_sw_id();
        let mut msg = [0u8; 20];
        msg[..4].copy_from_slice(&[LONG, self.device_index, feature_index, fn_sw]);
        msg[4..4 + params.len()].copy_from_slice(params);
        self.dev.write(&msg)?;

        self.dev.read_until(TIMEOUT, |r| {
            if r.len() < 6 || !matches!(r[0], SHORT | LONG | VERY_LONG) {
                return None;
            }
            if r[2] == 0xFF && r[3] == feature_index && r[4] == fn_sw {
                return Some(Err(Error::Device { feature_index, function, code: r[5] }));
            }
            if r[2] == 0x8F && r[3] == feature_index && r[4] == fn_sw {
                return Some(Err(Error::Receiver { code: r[5] }));
            }
            if r[2] == feature_index && r[3] == fn_sw {
                return Some(Ok(r[4..].to_vec()));
            }
            None
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn keyboard_report() {
        // From a G Hub capture of the G915 X: F, then J, then nothing.
        let f = [0x01, 0x00, 0x20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(super::keys_down(&f), vec![0x09]);
        let j = [0x01, 0x00, 0x00, 0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(super::keys_down(&j), vec![0x0D]);
        let shift_k = [0x01, 0x02, 0x00, 0x04, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(super::keys_down(&shift_k), vec![0xE1, 0x0E]);
        assert!(super::keys_down(&[0x01; 1]).is_empty());
    }
}
