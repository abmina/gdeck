//! G-key macros, played by gdeck.
//!
//! In onboard mode the G915 X sends G1..G9 as F13..F21 (HID usages
//! 0x68..0x70). gdeck sees those in the keyboard report it already reads, and
//! plays the macro assigned to the key through a virtual keyboard (uinput).
//! Nothing is written to the keyboard.
//!
//! With data/70-gdeck-gkeys.hwdb installed the desktop no longer sees F13..F21
//! from the keyboard; gdeck then sends a G-key's F-key itself when the key has
//! no macro, so the desktop's own uses (F20 mic mute, F21 touchpad) still work.
//!
//! Assignments live in ~/.config/gdeck/gkeys.conf:
//!     [all apps]
//!     G1 = keys ctrl+shift+t
//!     G2 = held keys space
//!     G3 = text Hello there
//!     [app firefox]
//!     G1 = action playpause

use gdeck_core::uinput::{self, Step, VirtualKeyboard};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::Duration;

pub const COUNT: usize = 9;
/// HID usage G1 sends (F13); the others follow in order.
pub const FIRST_USAGE: u8 = 0x68;
/// Linux key code of F13; G<n> sends F<12+n>.
const KEY_F13: u16 = 183;
/// Pause between two plays of a repeating macro.
const REPEAT_GAP: Duration = Duration::from_millis(25);

#[derive(Clone, Debug, PartialEq, Default)]
pub enum Action {
    /// Nothing from gdeck: the key's own F-key (or, in an app profile, the
    /// all-apps assignment).
    #[default]
    None,
    /// A key combination, "ctrl+shift+t". Held as long as the G-key is.
    Keys(String),
    /// One of [`PRESETS`], by id.
    Preset(String),
    /// Text to type, with the desktop's keyboard layout.
    Text(String),
    /// A command line, run with sh -c.
    Run(String),
    /// Recorded keys and clicks with delays, see [`uinput::parse_sequence`].
    Sequence(String),
}

/// How a macro plays while its key is held.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum Repeat {
    /// Once per press (a key combination stays held while the G-key is).
    #[default]
    Once,
    /// Again and again while the G-key is held.
    WhileHeld,
    /// Press to start repeating, press again to stop.
    Toggle,
}

impl Repeat {
    pub const LABELS: [&'static str; 3] = ["Once", "While held", "Toggle"];
    const WORDS: [&'static str; 3] = ["once", "held", "toggle"];
    pub fn index(self) -> usize {
        self as usize
    }
    pub fn from_index(i: usize) -> Repeat {
        match i {
            1 => Repeat::WhileHeld,
            2 => Repeat::Toggle,
            _ => Repeat::Once,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Binding {
    pub action: Action,
    pub repeat: Repeat,
}

/// Ready-made actions: id, label, and what they do.
pub struct Preset {
    pub id: &'static str,
    pub label: &'static str,
    keys: &'static str,
    command: &'static str,
}

const fn keys(id: &'static str, label: &'static str, keys: &'static str) -> Preset {
    Preset { id, label, keys, command: "" }
}
const fn command(id: &'static str, label: &'static str, command: &'static str) -> Preset {
    Preset { id, label, keys: "", command }
}

pub const PRESETS: &[Preset] = &[
    keys("playpause", "Play / pause", "playpause"),
    keys("next", "Next track", "nexttrack"),
    keys("previous", "Previous track", "prevtrack"),
    keys("stop", "Stop playback", "stop"),
    keys("volumeup", "Volume up", "volumeup"),
    keys("volumedown", "Volume down", "volumedown"),
    keys("mute", "Mute sound", "mute"),
    // The X keyboard layout reads F20 as mic mute and F21 as touchpad toggle
    // (the kernel's own KEY_MICMUTE is out of X's range).
    keys("micmute", "Mute microphone", "f20"),
    keys("touchpad", "Touchpad on / off", "f21"),
    keys("screenshot", "Screenshot", "print"),
    keys("showdesktop", "Show desktop", "super+d"),
    keys("files", "Home folder", "super+e"),
    keys("calculator", "Calculator", "calculator"),
    keys("browser", "Web browser", "browser"),
    keys("mail", "Email", "mail"),
    command("lock", "Lock screen", "loginctl lock-session"),
];

pub fn preset(id: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.id == id)
}

impl Action {
    /// Kinds in the order the page lists them.
    pub const KINDS: [&'static str; 6] = ["Default", "Key combination", "Action", "Type text", "Run command", "Sequence"];

    pub fn kind(&self) -> usize {
        match self {
            Action::None => 0,
            Action::Keys(_) => 1,
            Action::Preset(_) => 2,
            Action::Text(_) => 3,
            Action::Run(_) => 4,
            Action::Sequence(_) => 5,
        }
    }

    pub fn value(&self) -> &str {
        match self {
            Action::None => "",
            Action::Keys(s) | Action::Preset(s) | Action::Text(s) | Action::Run(s) | Action::Sequence(s) => s,
        }
    }

    pub fn from_parts(kind: usize, value: &str) -> Action {
        match kind {
            1 => Action::Keys(value.trim().to_string()),
            2 => Action::Preset(value.trim().to_string()),
            3 => Action::Text(value.to_string()),
            4 => Action::Run(value.trim().to_string()),
            5 => Action::Sequence(value.trim().to_string()),
            _ => Action::None,
        }
    }

    /// Why this action cannot be played, if it cannot.
    pub fn problem(&self) -> Option<String> {
        match self {
            Action::Keys(s) => uinput::parse_combo(s).err(),
            Action::Preset(id) if preset(id).is_none() => Some("choose an action".into()),
            Action::Text(s) if s.is_empty() => Some("no text given".into()),
            Action::Run(s) if s.is_empty() => Some("no command given".into()),
            Action::Sequence(s) => uinput::parse_sequence(s).err(),
            _ => None,
        }
    }

    const WORDS: [&'static str; 6] = ["default", "keys", "action", "text", "run", "seq"];
}

/// The key G<n> sends to programs when gdeck plays nothing for it.
pub fn default_key(index: usize) -> String {
    format!("F{}", 13 + index)
}

/// All assignments: the all-apps profile, then one per app.
#[derive(Clone, Debug, PartialEq)]
pub struct Profiles {
    pub all: Vec<Binding>,
    /// (app name as its window class says, e.g. "firefox"; bindings)
    pub apps: Vec<(String, Vec<Binding>)>,
}

impl Default for Profiles {
    fn default() -> Self {
        Profiles { all: vec![Binding::default(); COUNT], apps: vec![] }
    }
}

impl Profiles {
    fn profile_mut(&mut self, app: Option<&str>) -> &mut Vec<Binding> {
        match app {
            None => &mut self.all,
            Some(name) => {
                if let Some(i) = self.apps.iter().position(|(n, _)| n == name) {
                    &mut self.apps[i].1
                } else {
                    self.apps.push((name.to_string(), vec![Binding::default(); COUNT]));
                    &mut self.apps.last_mut().expect("just pushed").1
                }
            }
        }
    }

    /// What G<index+1> does in the app with this window class.
    fn resolve(&self, index: usize, app: Option<&WindowClass>) -> Binding {
        if let Some(app) = app {
            if let Some((_, b)) = self.apps.iter().find(|(n, _)| app.matches(n)) {
                if b[index].action != Action::None {
                    return b[index].clone();
                }
            }
        }
        self.all[index].clone()
    }

    pub fn parse(text: &str) -> Profiles {
        let mut out = Profiles::default();
        let mut app: Option<String> = None;
        for line in text.lines() {
            let line = line.trim_start();
            if line.starts_with('#') || line.trim().is_empty() {
                continue;
            }
            if let Some(section) = line.trim().strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                app = section.strip_prefix("app ").map(|n| n.trim().to_string());
                if let Some(name) = &app {
                    out.profile_mut(Some(name));
                }
                continue;
            }
            let Some((key, rest)) = line.split_once('=') else { continue };
            let Some(n) = key.trim().strip_prefix(['G', 'g']).and_then(|n| n.parse::<usize>().ok()) else { continue };
            if !(1..=COUNT).contains(&n) {
                continue;
            }
            let mut rest = rest.strip_prefix(' ').unwrap_or(rest);
            let mut repeat = Repeat::Once;
            if let Some((word, after)) = rest.split_once(' ') {
                if let Some(i) = Repeat::WORDS.iter().position(|w| *w == word) {
                    repeat = Repeat::from_index(i);
                    rest = after;
                }
            }
            let (word, value) = rest.split_once(' ').unwrap_or((rest, ""));
            let Some(kind) = Action::WORDS.iter().position(|w| *w == word.trim()) else { continue };
            // Text keeps its spaces; "\n" stands for Enter.
            let value = if kind == 3 { value.replace("\\n", "\n") } else { value.to_string() };
            out.profile_mut(app.as_deref())[n - 1] = Binding { action: Action::from_parts(kind, &value), repeat };
        }
        out
    }

    pub fn to_text(&self) -> String {
        let mut text = String::from(
            "# gdeck G-key macros\n# G<n> = [once|held|toggle] keys <combo> | action <id> | text <text> | run <command> | seq <steps>\n",
        );
        let mut section = |title: String, bindings: &[Binding]| {
            text.push_str(&format!("\n[{title}]\n"));
            for (i, b) in bindings.iter().enumerate() {
                if b.action == Action::None {
                    continue;
                }
                let repeat = if b.repeat == Repeat::Once { String::new() } else { format!("{} ", Repeat::WORDS[b.repeat.index()]) };
                let value = b.action.value().replace('\n', "\\n");
                text.push_str(&format!("G{} = {repeat}{} {value}\n", i + 1, Action::WORDS[b.action.kind()]));
            }
        };
        section("all apps".into(), &self.all);
        for (name, b) in &self.apps {
            section(format!("app {name}"), b);
        }
        text
    }
}

fn path() -> PathBuf {
    gtk::glib::user_config_dir().join("gdeck").join("gkeys.conf")
}

fn profiles() -> &'static Mutex<Profiles> {
    static P: OnceLock<Mutex<Profiles>> = OnceLock::new();
    P.get_or_init(|| Mutex::new(std::fs::read_to_string(path()).map(|t| Profiles::parse(&t)).unwrap_or_default()))
}

fn save(p: &Profiles) -> std::io::Result<()> {
    let file = path();
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(file, p.to_text())
}

/// The app profiles that exist, by name.
pub fn apps() -> Vec<String> {
    profiles().lock().map(|p| p.apps.iter().map(|(n, _)| n.clone()).collect()).unwrap_or_default()
}

/// G<index+1>'s binding in a profile (None = all apps), as stored.
pub fn get(app: Option<&str>, index: usize) -> Binding {
    let Ok(p) = profiles().lock() else { return Binding::default() };
    match app {
        None => p.all[index].clone(),
        Some(name) => p.apps.iter().find(|(n, _)| n == name).map(|(_, b)| b[index].clone()).unwrap_or_default(),
    }
}

pub fn set(app: Option<&str>, index: usize, binding: Binding) -> std::io::Result<()> {
    let mut p = profiles().lock().map_err(|_| std::io::Error::other("G-key settings lock poisoned"))?;
    if p.profile_mut(app)[index] == binding {
        return Ok(());
    }
    p.profile_mut(app)[index] = binding;
    save(&p)
}

pub fn add_app(name: &str) -> std::io::Result<()> {
    let mut p = profiles().lock().map_err(|_| std::io::Error::other("G-key settings lock poisoned"))?;
    p.profile_mut(Some(name));
    save(&p)
}

pub fn remove_app(name: &str) -> std::io::Result<()> {
    let mut p = profiles().lock().map_err(|_| std::io::Error::other("G-key settings lock poisoned"))?;
    p.apps.retain(|(n, _)| n != name);
    save(&p)
}

/// True when data/70-gdeck-gkeys.hwdb is installed, so the desktop no longer
/// sees the G-keys and gdeck has to send their default keys itself.
pub fn remap_installed() -> bool {
    std::path::Path::new("/etc/udev/hwdb.d/70-gdeck-gkeys.hwdb").exists()
}

// ---------------------------------------------------------------- layout

fn layout() -> &'static Mutex<HashMap<char, Vec<u16>>> {
    static L: OnceLock<Mutex<HashMap<char, Vec<u16>>>> = OnceLock::new();
    L.get_or_init(Default::default)
}

/// Learn which keys type each character on the desktop's keyboard layout, so
/// typed text comes out right on any layout. Runs on the GTK thread.
pub fn learn_layout(display: &gtk::gdk::Display) {
    use gtk::gdk::prelude::DisplayExtManual;
    let mut map = HashMap::new();
    let chars = (0x20u32..0x7F).chain(0xA0..0x180).chain([0x20AC]).filter_map(char::from_u32);
    for c in chars {
        // SAFETY: gdk_unicode_to_keyval returns a plain keyval number.
        let keyval: gtk::gdk::Key = unsafe { gtk::glib::translate::from_glib(gtk::gdk::unicode_to_keyval(c as u32)) };
        let Some(keys) = display.map_keyval(keyval) else { continue };
        // The current group, lowest shift level: what a person would press.
        let Some(k) = keys.iter().filter(|k| k.group() == 0).min_by_key(|k| k.level()) else { continue };
        let Some(code) = k.keycode().checked_sub(8).and_then(|c| u16::try_from(c).ok()) else { continue };
        let mods: &[u16] = match k.level() {
            0 => &[],
            1 => &[uinput::KEY_LEFTSHIFT],
            2 => &[uinput::KEY_RIGHTALT],
            3 => &[uinput::KEY_RIGHTALT, uinput::KEY_LEFTSHIFT],
            _ => continue,
        };
        map.insert(c, mods.iter().copied().chain([code]).collect());
    }
    map.insert('\n', vec![28]);
    map.insert('\t', vec![15]);
    if let Ok(mut l) = layout().lock() {
        *l = map;
    }
}

fn keys_for(c: char) -> Option<Vec<u16>> {
    let learned = layout().lock().ok().and_then(|l| if l.is_empty() { None } else { Some(l.get(&c).cloned()) });
    // Before the layout is learned (or with no desktop), assume US.
    learned.unwrap_or_else(|| uinput::char_keys(c))
}

// ---------------------------------------------------------------- app in front

/// The window class of a window: (instance, class), e.g. ("Navigator", "firefox").
pub struct WindowClass(String, String);

impl WindowClass {
    fn matches(&self, name: &str) -> bool {
        self.0.eq_ignore_ascii_case(name) || self.1.eq_ignore_ascii_case(name)
    }
}

fn xprop(args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("xprop").args(args).stderr(std::process::Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn class_of(id: &str) -> Option<WindowClass> {
    // WM_CLASS(STRING) = "Navigator", "firefox"
    let text = xprop(&["-id", id, "WM_CLASS"])?;
    let mut parts = text.split('"').skip(1).step_by(2);
    Some(WindowClass(parts.next()?.to_string(), parts.next()?.to_string()))
}

/// The app in front (X11 only; None elsewhere).
fn active_app() -> Option<WindowClass> {
    let text = xprop(&["-root", "_NET_ACTIVE_WINDOW"])?;
    let id = text.split_whitespace().last()?.trim_end_matches(',');
    class_of(id)
}

/// Apps with a window open now, by class name, for the "add profile" list.
pub fn open_apps() -> Vec<String> {
    let Some(text) = xprop(&["-root", "_NET_CLIENT_LIST"]) else { return vec![] };
    let mut names: Vec<String> = text
        .split(['#', ','])
        .skip(1)
        .filter_map(|id| class_of(id.trim()))
        .map(|c| c.1)
        .filter(|n| !n.is_empty() && n != "gdeck-app")
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup();
    names
}

// ---------------------------------------------------------------- player

/// G-key index (0 = G1) for a HID usage in the keyboard report.
pub fn index_of(usage: u8) -> Option<usize> {
    usage.checked_sub(FIRST_USAGE).map(usize::from).filter(|&i| i < COUNT)
}

/// Bit mask of the G-keys held in a keyboard report.
pub fn held(keys: &[u8]) -> u16 {
    keys.iter().filter_map(|&k| index_of(k)).fold(0, |m, i| m | 1 << i)
}

enum Msg {
    Down(usize),
    Up(usize),
}

fn player_tx() -> &'static Mutex<mpsc::Sender<Msg>> {
    static PLAYER: OnceLock<Mutex<mpsc::Sender<Msg>>> = OnceLock::new();
    PLAYER.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || Player::default().run(rx));
        Mutex::new(tx)
    })
}

/// A G-key went down or up (from the worker's keyboard reports).
pub fn key_changed(index: usize, down: bool) {
    if let Ok(tx) = player_tx().lock() {
        let _ = tx.send(if down { Msg::Down(index) } else { Msg::Up(index) });
    }
}

#[derive(Default)]
struct Player {
    /// Opened on first use and kept, so each macro doesn't add a new keyboard.
    kbd: Option<VirtualKeyboard>,
    /// Keys held for a G-key that is down (combination or default key).
    holding: [Vec<u16>; COUNT],
    /// Macros repeating now, by G-key.
    repeating: Vec<(usize, Action)>,
    /// Whether G-key's repeat is a toggle (keeps going after release).
    toggle: [bool; COUNT],
}

impl Player {
    fn run(mut self, rx: mpsc::Receiver<Msg>) {
        loop {
            let msg = if self.repeating.is_empty() {
                match rx.recv() {
                    Ok(m) => Some(m),
                    Err(_) => return,
                }
            } else {
                match rx.try_recv() {
                    Ok(m) => Some(m),
                    Err(mpsc::TryRecvError::Empty) => None,
                    Err(mpsc::TryRecvError::Disconnected) => return,
                }
            };
            match msg {
                Some(Msg::Down(i)) => self.down(i),
                Some(Msg::Up(i)) => self.up(i),
                None => {
                    for (_, action) in self.repeating.clone() {
                        self.play(&action);
                    }
                    std::thread::sleep(REPEAT_GAP);
                }
            }
        }
    }

    fn down(&mut self, i: usize) {
        if let Some(pos) = self.repeating.iter().position(|(k, _)| *k == i) {
            // Second press of a toggle: stop.
            self.repeating.remove(pos);
            return;
        }
        let needs_app = profiles().lock().map(|p| !p.apps.is_empty()).unwrap_or(false);
        let app = if needs_app { active_app() } else { None };
        let binding = match profiles().lock() {
            Ok(p) => p.resolve(i, app.as_ref()),
            Err(_) => return,
        };
        let held = match (&binding.action, binding.repeat) {
            (Action::None, _) if remap_installed() => vec![KEY_F13 + i as u16],
            (Action::None, _) => return,
            (Action::Keys(s), Repeat::Once) => uinput::parse_combo(s).unwrap_or_default(),
            (Action::Preset(id), Repeat::Once) => match preset(id) {
                Some(p) if !p.keys.is_empty() => uinput::parse_combo(p.keys).unwrap_or_default(),
                _ => {
                    self.play(&binding.action);
                    return;
                }
            },
            (action, Repeat::Once) => {
                self.play(action);
                return;
            }
            (action, repeat) => {
                self.play(action);
                self.repeating.push((i, action.clone()));
                // Toggles stop on the next press, not on release.
                self.toggle[i] = repeat == Repeat::Toggle;
                return;
            }
        };
        if self.keyboard().is_none() {
            return;
        }
        for &c in &held {
            self.key(c, true);
        }
        self.holding[i] = held;
    }

    fn up(&mut self, i: usize) {
        for c in std::mem::take(&mut self.holding[i]).into_iter().rev() {
            self.key(c, false);
        }
        // Repeat-while-held stops here; toggles keep going.
        if !self.toggle[i] {
            self.repeating.retain(|(k, _)| *k != i);
        }
    }

    fn keyboard(&mut self) -> Option<&mut VirtualKeyboard> {
        if self.kbd.is_none() {
            match VirtualKeyboard::open() {
                Ok(k) => self.kbd = Some(k),
                Err(e) => {
                    eprintln!("gdeck: cannot open /dev/uinput for G-key macros: {e}");
                    return None;
                }
            }
        }
        self.kbd.as_mut()
    }

    fn key(&mut self, code: u16, down: bool) {
        if let Some(k) = self.keyboard() {
            let _ = k.key(code, down);
        }
    }

    fn play(&mut self, action: &Action) {
        let result = match action {
            Action::None => Ok(()),
            Action::Run(cmd) => run(cmd),
            Action::Preset(id) => match preset(id) {
                Some(p) if !p.command.is_empty() => run(p.command),
                Some(p) => self.tap(p.keys),
                None => Ok(()),
            },
            Action::Keys(s) => self.tap(s),
            Action::Text(s) => match self.keyboard() {
                Some(k) => k.type_text(s, keys_for).map_err(|e| e.to_string()),
                None => Ok(()),
            },
            Action::Sequence(s) => match uinput::parse_sequence(s) {
                Ok(steps) => self.sequence(&steps),
                Err(e) => Err(e),
            },
        };
        if let Err(e) = result {
            eprintln!("gdeck: G-key macro failed: {e}");
        }
    }

    fn tap(&mut self, combo: &str) -> Result<(), String> {
        let codes = uinput::parse_combo(combo)?;
        match self.keyboard() {
            Some(k) => k.tap(&codes).map_err(|e| e.to_string()),
            None => Ok(()),
        }
    }

    fn sequence(&mut self, steps: &[Step]) -> Result<(), String> {
        let Some(k) = self.keyboard() else { return Ok(()) };
        let mut down: Vec<u16> = Vec::new();
        for step in steps {
            match *step {
                Step::Down(c) => {
                    k.key(c, true).map_err(|e| e.to_string())?;
                    down.push(c);
                }
                Step::Up(c) => {
                    k.key(c, false).map_err(|e| e.to_string())?;
                    down.retain(|&d| d != c);
                }
                Step::Wait(ms) => std::thread::sleep(Duration::from_millis(ms.into())),
            }
        }
        // Never leave a key stuck down if the sequence forgot to let go.
        for c in down {
            let _ = k.key(c, false);
        }
        Ok(())
    }
}

fn run(cmd: &str) -> Result<(), String> {
    let mut child = std::process::Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .stdin(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("could not run \"{cmd}\": {e}"))?;
    // Reap it when it ends, without holding up the next macro.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn g_keys_from_report() {
        assert_eq!(index_of(0x68), Some(0));
        assert_eq!(index_of(0x70), Some(8));
        assert_eq!(index_of(0x71), None);
        assert_eq!(held(&[0x04, 0x69, 0x70]), 0b1_0000_0010);
    }

    #[test]
    fn settings_round_trip() {
        let mut p = Profiles::default();
        p.all[0] = Binding { action: Action::Keys("ctrl+c".into()), repeat: Repeat::Once };
        p.all[1] = Binding { action: Action::Text("Hi there\nbye".into()), repeat: Repeat::WhileHeld };
        p.all[8] = Binding { action: Action::Sequence("+a 30 -a".into()), repeat: Repeat::Toggle };
        p.profile_mut(Some("firefox"))[0] = Binding { action: Action::Preset("playpause".into()), repeat: Repeat::Once };
        p.profile_mut(Some("empty"));
        let back = Profiles::parse(&p.to_text());
        assert_eq!(back, p);
        let ff = WindowClass("Navigator".into(), "firefox".into());
        assert_eq!(back.resolve(0, Some(&ff)).action, Action::Preset("playpause".into()));
        assert_eq!(back.resolve(1, Some(&ff)).action, Action::Text("Hi there\nbye".into()));
    }
}
