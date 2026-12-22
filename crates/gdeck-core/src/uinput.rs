//! A virtual keyboard through /dev/uinput, for playing macros.
//!
//! Key codes are Linux input event codes (linux/input-event-codes.h), not HID
//! usages. [`parse_combo`] and [`char_keys`] turn names and text into them.

use crate::{Error, Result};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::time::Duration;

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_REL: u16 = 0x02;
const SYN_REPORT: u16 = 0;

// ioctl numbers from linux/uinput.h (x86_64 / aarch64 encoding).
const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;
const UI_SET_RELBIT: libc::c_ulong = 0x4004_5566;
const UI_DEV_SETUP: libc::c_ulong = 0x405c_5503;
const UI_DEV_CREATE: libc::c_ulong = 0x5501;
const UI_DEV_DESTROY: libc::c_ulong = 0x5502;

/// Highest key code the virtual keyboard declares (KEY_MICMUTE is 248).
const MAX_KEY: u16 = 248;
/// Mouse buttons a sequence can click: left, right, middle, back, forward.
pub const BTN_LEFT: u16 = 0x110;
const BTN_LAST: u16 = 0x114;
pub const KEY_RIGHTALT: u16 = 100;

#[repr(C)]
struct UinputSetup {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
    name: [u8; 80],
    ff_effects_max: u32,
}

pub struct VirtualKeyboard {
    file: File,
}

impl VirtualKeyboard {
    pub fn open() -> Result<Self> {
        let file = OpenOptions::new().write(true).custom_flags_nonblock().open("/dev/uinput")?;
        let fd = file.as_raw_fd();
        let ioctl = |req: libc::c_ulong, arg: libc::c_ulong| -> Result<()> {
            // SAFETY: fd is an open uinput device; these requests take an int argument.
            if unsafe { libc::ioctl(fd, req, arg) } < 0 { Err(Error::Io(std::io::Error::last_os_error())) } else { Ok(()) }
        };
        ioctl(UI_SET_EVBIT, EV_KEY as libc::c_ulong)?;
        ioctl(UI_SET_EVBIT, EV_SYN as libc::c_ulong)?;
        for code in (1..=MAX_KEY).chain(BTN_LEFT..=BTN_LAST) {
            ioctl(UI_SET_KEYBIT, code as libc::c_ulong)?;
        }
        // Pointer axes, so desktops accept the mouse buttons (they are never moved).
        ioctl(UI_SET_EVBIT, EV_REL as libc::c_ulong)?;
        ioctl(UI_SET_RELBIT, 0 /* REL_X */)?;
        ioctl(UI_SET_RELBIT, 1 /* REL_Y */)?;
        let mut setup = UinputSetup { bustype: 0x06 /* BUS_VIRTUAL */, vendor: 0, product: 0, version: 1, name: [0; 80], ff_effects_max: 0 };
        let name = b"gdeck macro keyboard";
        setup.name[..name.len()].copy_from_slice(name);
        // SAFETY: setup is a valid uinput_setup for the duration of the call.
        if unsafe { libc::ioctl(fd, UI_DEV_SETUP, &setup as *const UinputSetup) } < 0 {
            return Err(Error::Io(std::io::Error::last_os_error()));
        }
        ioctl(UI_DEV_CREATE, 0)?;
        // Give the desktop a moment to notice the new keyboard before it types.
        std::thread::sleep(Duration::from_millis(200));
        Ok(Self { file })
    }

    fn emit(&mut self, kind: u16, code: u16, value: i32) -> Result<()> {
        // struct input_event on 64-bit: timeval (16 bytes), type, code, value.
        let mut ev = [0u8; 24];
        ev[16..18].copy_from_slice(&kind.to_ne_bytes());
        ev[18..20].copy_from_slice(&code.to_ne_bytes());
        ev[20..24].copy_from_slice(&value.to_ne_bytes());
        self.file.write_all(&ev)?;
        Ok(())
    }

    pub fn key(&mut self, code: u16, down: bool) -> Result<()> {
        self.emit(EV_KEY, code, down as i32)?;
        self.emit(EV_SYN, SYN_REPORT, 0)
    }

    /// Press the keys in order, then let go in reverse: ctrl+shift+t.
    pub fn tap(&mut self, codes: &[u16]) -> Result<()> {
        for &c in codes {
            self.key(c, true)?;
            std::thread::sleep(Duration::from_millis(4));
        }
        for &c in codes.iter().rev() {
            self.key(c, false)?;
            std::thread::sleep(Duration::from_millis(4));
        }
        Ok(())
    }

    /// Type text; `keys_for` gives the keys for one character on the current
    /// layout (see [`char_keys`] for US). Characters it cannot type are skipped.
    pub fn type_text(&mut self, text: &str, keys_for: impl Fn(char) -> Option<Vec<u16>>) -> Result<()> {
        for ch in text.chars() {
            if let Some(keys) = keys_for(ch) {
                self.tap(&keys)?;
                std::thread::sleep(Duration::from_millis(6));
            }
        }
        Ok(())
    }
}

impl Drop for VirtualKeyboard {
    fn drop(&mut self) {
        // SAFETY: the fd is still open; destroying the device is always allowed.
        unsafe { libc::ioctl(self.file.as_raw_fd(), UI_DEV_DESTROY, 0) };
    }
}

trait NonBlock {
    fn custom_flags_nonblock(&mut self) -> &mut Self;
}
impl NonBlock for OpenOptions {
    fn custom_flags_nonblock(&mut self) -> &mut Self {
        use std::os::unix::fs::OpenOptionsExt;
        self.custom_flags(libc::O_NONBLOCK)
    }
}

pub const KEY_LEFTCTRL: u16 = 29;
pub const KEY_LEFTSHIFT: u16 = 42;
pub const KEY_LEFTALT: u16 = 56;
pub const KEY_LEFTMETA: u16 = 125;

/// Named keys, lower case. Letters and digits are handled in [`key_code`].
const NAMES: &[(&str, u16)] = &[
    ("ctrl", KEY_LEFTCTRL), ("control", KEY_LEFTCTRL), ("shift", KEY_LEFTSHIFT), ("alt", KEY_LEFTALT),
    ("altgr", 100), ("super", KEY_LEFTMETA), ("win", KEY_LEFTMETA), ("meta", KEY_LEFTMETA),
    ("esc", 1), ("escape", 1), ("backspace", 14), ("tab", 15), ("enter", 28), ("return", 28), ("space", 57),
    ("capslock", 58), ("minus", 12), ("equal", 13), ("leftbrace", 26), ("rightbrace", 27), ("semicolon", 39),
    ("apostrophe", 40), ("grave", 41), ("backslash", 43), ("comma", 51), ("dot", 52), ("period", 52), ("slash", 53),
    ("f1", 59), ("f2", 60), ("f3", 61), ("f4", 62), ("f5", 63), ("f6", 64), ("f7", 65), ("f8", 66), ("f9", 67),
    ("f10", 68), ("f11", 87), ("f12", 88), ("f13", 183), ("f14", 184), ("f15", 185), ("f16", 186), ("f17", 187),
    ("f18", 188), ("f19", 189), ("f20", 190), ("f21", 191), ("f22", 192), ("f23", 193), ("f24", 194),
    ("printscreen", 99), ("print", 99), ("scrolllock", 70), ("pause", 119), ("insert", 110), ("delete", 111),
    ("del", 111), ("home", 102), ("end", 107), ("pageup", 104), ("pagedown", 109),
    ("up", 103), ("down", 108), ("left", 105), ("right", 106), ("menu", 139),
    ("mute", 113), ("volumedown", 114), ("volumeup", 115), ("playpause", 164), ("play", 164),
    ("nexttrack", 163), ("next", 163), ("prevtrack", 165), ("previous", 165), ("stop", 166),
    ("micmute", 248), ("calculator", 140), ("calc", 140), ("mail", 155), ("browser", 150), ("www", 150),
    ("rightctrl", 97), ("rightshift", 54), ("rightalt", 100), ("rightsuper", 126),
    ("kp0", 82), ("kp1", 79), ("kp2", 80), ("kp3", 81), ("kp4", 75), ("kp5", 76), ("kp6", 77), ("kp7", 71),
    ("kp8", 72), ("kp9", 73), ("kpdot", 83), ("kpenter", 96), ("kpplus", 78), ("kpminus", 74),
    ("kpasterisk", 55), ("kpslash", 98), ("numlock", 69),
    ("mouseleft", 0x110), ("mouseright", 0x111), ("mousemiddle", 0x112), ("mouseback", 0x113),
    ("mouseforward", 0x114),
];

/// Name for a key code, as [`key_code`] reads it back: "a", "ctrl", "k183".
pub fn key_name(code: u16) -> String {
    if let Some(i) = LETTERS.iter().position(|&c| c == code) {
        return ((b'a' + i as u8) as char).to_string();
    }
    if let Some(i) = DIGITS.iter().position(|&c| c == code) {
        return i.to_string();
    }
    NAMES.iter().find(|(_, c)| *c == code).map_or_else(|| format!("k{code}"), |(n, _)| n.to_string())
}

/// One step of a recorded sequence.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Down(u16),
    Up(u16),
    Wait(u32),
}

/// "+ctrl +c 40 -c -ctrl": + presses, - lets go, a number waits that many ms.
pub fn parse_sequence(s: &str) -> std::result::Result<Vec<Step>, String> {
    let steps: Vec<Step> = s
        .split_whitespace()
        .map(|t| {
            if let Some(k) = t.strip_prefix('+') {
                key_code(k).map(Step::Down).ok_or_else(|| format!("unknown key \"{k}\""))
            } else if let Some(k) = t.strip_prefix('-') {
                key_code(k).map(Step::Up).ok_or_else(|| format!("unknown key \"{k}\""))
            } else {
                t.parse().map(Step::Wait).map_err(|_| format!("\"{t}\" is not +key, -key or a delay in ms"))
            }
        })
        .collect::<std::result::Result<_, _>>()?;
    if steps.is_empty() {
        return Err("the sequence is empty".into());
    }
    Ok(steps)
}

pub fn format_sequence(steps: &[Step]) -> String {
    let parts: Vec<String> = steps
        .iter()
        .map(|s| match *s {
            Step::Down(c) => format!("+{}", key_name(c)),
            Step::Up(c) => format!("-{}", key_name(c)),
            Step::Wait(ms) => ms.to_string(),
        })
        .collect();
    parts.join(" ")
}

const LETTERS: [u16; 26] =
    [30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, 21, 44];
const DIGITS: [u16; 10] = [11, 2, 3, 4, 5, 6, 7, 8, 9, 10];

/// Key code of one key name: "a", "5", "f13", "ctrl", "playpause", ...
pub fn key_code(name: &str) -> Option<u16> {
    let n = name.trim().to_ascii_lowercase();
    let mut chars = n.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        if c.is_ascii_lowercase() {
            return Some(LETTERS[(c as u8 - b'a') as usize]);
        }
        if c.is_ascii_digit() {
            return Some(DIGITS[(c as u8 - b'0') as usize]);
        }
    }
    if let Some(code) = n.strip_prefix('k').and_then(|c| c.parse().ok()) {
        return Some(code);
    }
    NAMES.iter().find(|(k, _)| *k == n).map(|(_, c)| *c)
}

/// "ctrl+shift+t" -> codes in press order. Err names the part it did not know.
pub fn parse_combo(s: &str) -> std::result::Result<Vec<u16>, String> {
    let s = s.trim();
    if s.is_empty() {
        return Err("no keys given".into());
    }
    s.split('+').map(|p| key_code(p).ok_or_else(|| format!("unknown key \"{}\"", p.trim()))).collect()
}

/// Keys that type one character on a US layout (with shift when needed).
pub fn char_keys(c: char) -> Option<Vec<u16>> {
    const SHIFTED: &str = ")!@#$%^&*(";
    let plain = |code| Some(vec![code]);
    let shifted = |code| Some(vec![KEY_LEFTSHIFT, code]);
    match c {
        'a'..='z' => plain(LETTERS[(c as u8 - b'a') as usize]),
        'A'..='Z' => shifted(LETTERS[(c as u8 - b'A') as usize]),
        '0'..='9' => plain(DIGITS[(c as u8 - b'0') as usize]),
        ' ' => plain(57),
        '\n' => plain(28),
        '\t' => plain(15),
        '-' => plain(12),
        '_' => shifted(12),
        '=' => plain(13),
        '+' => shifted(13),
        '[' => plain(26),
        '{' => shifted(26),
        ']' => plain(27),
        '}' => shifted(27),
        ';' => plain(39),
        ':' => shifted(39),
        '\'' => plain(40),
        '"' => shifted(40),
        '`' => plain(41),
        '~' => shifted(41),
        '\\' => plain(43),
        '|' => shifted(43),
        ',' => plain(51),
        '<' => shifted(51),
        '.' => plain(52),
        '>' => shifted(52),
        '/' => plain(53),
        '?' => shifted(53),
        _ => SHIFTED.find(c).map(|i| vec![KEY_LEFTSHIFT, DIGITS[i]]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combos() {
        assert_eq!(parse_combo("Ctrl+Shift+T"), Ok(vec![29, 42, 20]));
        assert_eq!(parse_combo("f13"), Ok(vec![183]));
        assert!(parse_combo("ctrl+nope").is_err());
        assert_eq!(char_keys('!'), Some(vec![42, 2]));
        assert_eq!(char_keys('Z'), Some(vec![42, 44]));
        assert_eq!(std::mem::size_of::<UinputSetup>(), 92);
        let seq = parse_sequence("+ctrl +c 40 -c -ctrl +mouseleft -mouseleft +k183").unwrap();
        assert_eq!(seq[2], Step::Wait(40));
        assert_eq!(format_sequence(&seq), "+ctrl +c 40 -c -ctrl +mouseleft -mouseleft +f13");
        assert!(parse_sequence("+ctrl x").is_err());
    }
}
