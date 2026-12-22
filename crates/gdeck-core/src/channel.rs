//! A `Channel` sends one feature request to one device and returns its reply.
//! HID++ 2.0 and Centurion differ in framing, but above this layer every
//! device looks the same: (feature index, function, params) -> reply bytes.

use crate::error::Result;
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    /// HID++ 2.0 (mice, keyboards), usually through a LIGHTSPEED receiver.
    Hidpp20,
    /// Centurion (newer headsets), features reached through the dongle's bridge.
    Centurion,
}

/// Something a device reported on its own, not as a reply.
#[derive(Debug, Clone)]
pub enum Notification {
    /// A feature event: (feature index, function, data).
    Feature { feature_index: u8, function: u8, data: Vec<u8> },
    /// The receiver reports the device connected (true) or disconnected (false).
    Connection(bool),
    /// Keyboard report: HID usages of every key held down now.
    Keys(Vec<u8>),
}

pub trait Channel: Send {
    fn protocol(&self) -> Protocol;

    /// File descriptor to wait on for incoming reports.
    fn raw_fd(&self) -> std::os::fd::RawFd;

    /// Whether reports are already queued (so waiting on the fd isn't needed).
    fn has_backlog(&self) -> bool;

    /// Next notification, waiting at most `timeout`. Non-notification reports are dropped.
    fn next_notification(&mut self, timeout: std::time::Duration) -> Result<Option<Notification>>;

    /// Call `function` (0..=15) of the feature at `feature_index`.
    /// Returns the reply payload that follows the function byte.
    fn request(&mut self, feature_index: u8, function: u8, params: &[u8]) -> Result<Vec<u8>>;
}

static NEXT_SW_ID: AtomicU8 = AtomicU8::new(1);

/// Software ID for the low nibble of the function byte. Rotates through 1..=15
/// so a late reply to an earlier request can't be mistaken for the current one.
/// 0 is reserved: devices use it for unsolicited notifications.
pub(crate) fn next_sw_id() -> u8 {
    loop {
        let cur = NEXT_SW_ID.load(Ordering::Relaxed);
        let next = if cur >= 15 { 1 } else { cur + 1 };
        if NEXT_SW_ID.compare_exchange(cur, next, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
            return cur;
        }
    }
}
