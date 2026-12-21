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
