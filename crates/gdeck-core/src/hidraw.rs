//! Minimal Linux hidraw access: discovery through sysfs, plus blocking
//! read-with-timeout / write on the device node.

use crate::error::Result;
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const LOGITECH_VID: u16 = 0x046D;

/// One /dev/hidrawN node as described by sysfs.
#[derive(Debug, Clone)]
pub struct HidrawInfo {
    pub node: PathBuf,
    pub vendor_id: u16,
    pub product_id: u16,
    pub name: String,
    /// Report IDs declared under a vendor-defined usage page (0xFFxx).
    pub vendor_report_ids: Vec<u8>,
}

impl HidrawInfo {
    pub fn has_report(&self, id: u8) -> bool {
        self.vendor_report_ids.contains(&id)
    }
}

/// List hidraw nodes, optionally only those of one vendor.
pub fn enumerate(vendor: Option<u16>) -> Vec<HidrawInfo> {
    let mut out = Vec::new();
    let Ok(dir) = std::fs::read_dir("/sys/class/hidraw") else { return out };
    for entry in dir.flatten() {
        let sys = entry.path();
        let Some(info) = read_sysfs(&sys) else { continue };
        if vendor.is_none_or(|v| v == info.vendor_id) {
            out.push(info);
        }
    }
    out.sort_by_key(|i| node_number(&i.node));
    out
}

fn node_number(p: &Path) -> u32 {
    p.to_string_lossy().rsplit("hidraw").next().and_then(|n| n.parse().ok()).unwrap_or(u32::MAX)
}

fn read_sysfs(sys: &Path) -> Option<HidrawInfo> {
    let uevent = std::fs::read_to_string(sys.join("device/uevent")).ok()?;
    let mut ids = None;
    let mut name = String::new();
    for line in uevent.lines() {
        if let Some(v) = line.strip_prefix("HID_ID=") {
            let parts: Vec<_> = v.split(':').collect();
            if parts.len() == 3 {
                let vid = u32::from_str_radix(parts[1], 16).ok()? as u16;
                let pid = u32::from_str_radix(parts[2], 16).ok()? as u16;
                ids = Some((vid, pid));
            }
        } else if let Some(v) = line.strip_prefix("HID_NAME=") {
            name = v.trim().to_string();
        }
    }
    let (vendor_id, product_id) = ids?;
    let desc = std::fs::read(sys.join("device/report_descriptor")).unwrap_or_default();
    Some(HidrawInfo {
        node: Path::new("/dev").join(sys.file_name()?),
        vendor_id,
        product_id,
        name,
        vendor_report_ids: vendor_report_ids(&desc),
    })
}

/// Walk a HID report descriptor and collect report IDs that appear while a
/// vendor usage page (0xFF00..=0xFFFF) is the current global usage page.
pub fn vendor_report_ids(desc: &[u8]) -> Vec<u8> {
    let mut ids = Vec::new();
    let (mut page, mut i) = (0u32, 0usize);
    while i < desc.len() {
        let b = desc[i];
        if b == 0xFE {
            // long item: FE, size, tag, data...
            let size = *desc.get(i + 1).unwrap_or(&0) as usize;
            i += 3 + size;
            continue;
        }
        let size = [0, 1, 2, 4][(b & 3) as usize];
        let mut data = 0u32;
        for k in 0..size {
            data |= (*desc.get(i + 1 + k).unwrap_or(&0) as u32) << (8 * k);
        }
        match b & 0xFC {
            0x04 => page = data,                                   // Usage Page
            0x84 if page >= 0xFF00 && !ids.contains(&(data as u8)) => ids.push(data as u8), // Report ID
            _ => {}
        }
        i += 1 + size;
    }
    ids.sort_unstable();
    ids
}

/// Reports kept while waiting for a reply, so notifications aren't lost.
const BACKLOG_LIMIT: usize = 64;

/// An open hidraw node.
pub struct Hidraw {
    file: File,
    pub info: HidrawInfo,
    backlog: VecDeque<Vec<u8>>,
}

/// Wait until at least one of `fds` is readable, or `timeout` passes.
/// Returns which ones are readable.
pub fn poll_readable(fds: &[RawFd], timeout: Duration) -> Vec<bool> {
    let mut pfds: Vec<libc::pollfd> = fds.iter().map(|&fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();
    let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
    // SAFETY: pfds is a valid array of pollfd for the duration of the call.
    let rc = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, ms) };
    if rc <= 0 {
        return vec![false; fds.len()];
    }
    pfds.iter().map(|p| p.revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP) != 0).collect()
}

impl Hidraw {
    pub fn open(info: &HidrawInfo) -> Result<Self> {
        let file = OpenOptions::new().read(true).write(true).open(&info.node)?;
        Ok(Self { file, info: info.clone(), backlog: VecDeque::new() })
    }

    pub fn raw_fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }

    /// True when reports skipped during earlier requests are waiting.
    pub fn has_backlog(&self) -> bool {
        !self.backlog.is_empty()
    }

    /// Next unprocessed report: first anything skipped during a request, then new input.
    pub fn next_report(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>> {
        if let Some(r) = self.backlog.pop_front() {
            return Ok(Some(r));
        }
        self.read_timeout(timeout)
    }

    pub fn write(&mut self, report: &[u8]) -> Result<()> {
        self.file.write_all(report)?;
        Ok(())
    }

    /// Read one input report, waiting at most `timeout`. `Ok(None)` on timeout.
    pub fn read_timeout(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>> {
        let mut pfd = libc::pollfd { fd: self.file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        // SAFETY: pfd is a valid pollfd for the duration of the call.
        let rc = unsafe { libc::poll(&mut pfd, 1, ms) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                return Ok(None);
            }
            return Err(err.into());
        }
        if rc == 0 {
            return Ok(None);
        }
        let mut buf = [0u8; 256];
        let n = self.file.read(&mut buf)?;
        Ok(Some(buf[..n].to_vec()))
    }

    /// Read reports until `matcher` returns Some, or the deadline passes.
    /// Unrelated reports (notifications, other software's replies) are skipped.
    pub fn read_until<T>(
        &mut self,
        timeout: Duration,
        mut matcher: impl FnMut(&[u8]) -> Option<Result<T>>,
    ) -> Result<T> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(crate::Error::Timeout);
            }
            if let Some(report) = self.read_timeout(left)? {
                if let Some(result) = matcher(&report) {
                    return result;
                }
                // Not our reply: keep it for the event reader.
                if self.backlog.len() >= BACKLOG_LIMIT {
                    self.backlog.pop_front();
                }
                self.backlog.push_back(report);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn g522_descriptor_report_ids() {
        // Descriptor captured from the G522 dongle (046d:0b18).
        let hex = "050c0901a101850c1500250109e909ea09e209cd09b509b609b009b175019508\
                   8102c00613ff0901a101150026ff00850609007508953d910285070900750895\
                   3d8102c006a0ff0901a101150026ff00855009017508953f910009028102c0";
        let desc: Vec<u8> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
        assert_eq!(vendor_report_ids(&desc), vec![0x06, 0x07, 0x50]);
    }
}
