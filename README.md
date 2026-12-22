# gdeck

[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg)](LICENSE)
[![gdeck-core: GPL v2+](https://img.shields.io/badge/gdeck--core-GPLv2%2B-blue.svg)](crates/gdeck-core/COPYING)

Control Logitech G keyboards, mice and headsets on Linux: lighting and
animations, G-key macros, battery and device settings. gdeck talks to the
devices directly (HID++ 2.0, and Logitech's newer Centurion protocol for
headsets) over hidraw, so no Logitech software is needed.

gdeck is an independent project. It is not affiliated with or endorsed by
Logitech.

## Devices

Tested on:

| Device | Connection | What works |
|---|---|---|
| G915 X LIGHTSPEED (keyboard) | LIGHTSPEED receiver, USB cable | Battery, brightness, lighting effects, per-key painting, animations, G-key macros (G1–G9) |
| G502 X PLUS (mouse) | LIGHTSPEED receiver | Battery, DPI, lighting effects, per-LED painting |
| G522 LIGHTSPEED (headset) | LIGHTSPEED dongle | Battery, sidetone, mic gain, lighting |

Other HID++ 2.0 Logitech G devices will usually show up with their battery
and the settings gdeck knows. Reports on how they behave are welcome.

## What it does

- **Device list** with battery and charging state. Devices appear and
  disappear by themselves as you switch them on and off.
- **Lighting**: the devices' own effects (fixed, breathing, color cycle,
  color wave, ripple, and more), effects gdeck draws itself (Starlight,
  Echo press), per-key painting, and animations (Aurora, Rainfall,
  Campfire, Scanner, Lava lamp, Snake). While gdeck controls the lighting it
  dims the LEDs when the device is idle. Lighting is handed back to the
  device (onboard mode) when gdeck quits.
- **G-key macros** for the G915 X: key combinations, ready-made actions
  (media keys, volume, mic mute, screenshot, lock screen, ...), typed text,
  commands, and recorded sequences of keys and mouse clicks. Each key can
  play once, repeat while held, or toggle. On X11, profiles can switch the
  macros by the app in front. Macros are played by gdeck; nothing is
  written to the keyboard.
- **Tray icon** with onboard mode, lighting presets and animations per
  device. Closing the window keeps gdeck running in the tray.
- **`gdeck` command** for scripts and debugging: list devices and features,
  read and change settings, try lighting, watch device events.

## Build

You need Rust 1.85 or newer (edition 2024), GTK 4.12 or newer and
libadwaita 1.7 or newer, with their development files.

Install the build dependencies:

```sh
# Debian 13+, Ubuntu 25.04+ and distributions based on them
sudo apt install build-essential pkg-config libgtk-4-dev libadwaita-1-dev

# Fedora 42+
sudo dnf install gcc pkgconf-pkg-config gtk4-devel libadwaita-devel

# Arch Linux
sudo pacman -S --needed base-devel gtk4 libadwaita
```

Install Rust from your distribution or with [rustup](https://rustup.rs),
then build:

```sh
git clone https://github.com/abmina/gdeck.git
cd gdeck
cargo build --release
```

This builds two programs: `target/release/gdeck-app` (the window) and
`target/release/gdeck` (the command-line tool). Run the tests with
`cargo test`.

## Set up

### 1. Let your user talk to the devices

gdeck runs as your normal user. A udev rule gives the logged-in user access
to Logitech HID devices (the same scope as Solaar's rule) and to
`/dev/uinput`, which G-key macros use to type:

```sh
sudo install -m644 data/60-gdeck.rules /etc/udev/rules.d/
sudo udevadm control --reload
sudo udevadm trigger
```

If Solaar is installed, its rule already covers the devices; gdeck's rule
adds `/dev/uinput`. Unplug and replug the receiver (or log out and in) if
`gdeck list` still can't open a device.

Don't run gdeck and Solaar (or another tool that changes lighting) at the
same time: both would fight over the same settings.

### 2. Add gdeck to your menu (optional)

```sh
sh data/install.sh
```

This installs the icon and a menu entry for your user, pointing at the
build in this folder, and starts gdeck in the tray when you log in. Remove
the login start in your desktop's Startup Applications if you don't want it.

### 3. Hide the G-keys from the desktop (optional)

The G915 X sends G1–G9 to the desktop as F13–F21. Most programs ignore
those, but the desktop reads F20 as "mute microphone" and F21 as "touchpad
on/off", so G8 and G9 do that even when they have a macro. To stop it:

```sh
sudo install -m644 data/70-gdeck-gkeys.hwdb /etc/udev/hwdb.d/
sudo systemd-hwdb update
sudo udevadm trigger --subsystem-match=input
```

gdeck still sees the keys (it reads the keyboard directly), and for a G-key
left on "Default" it sends the F-key itself, so G8 and G9 keep their usual
jobs while gdeck runs. To undo, delete the file and run the last two
commands again.

## Use

### The app

```sh
target/release/gdeck-app               # or gdeck from your menu
target/release/gdeck-app --background  # start in the tray only
```

Pick a device on the left. Its page has up to three tabs:

- **Device**: onboard mode (the device runs its own stored lighting; turn it
  off to control lighting from gdeck), custom key assignments, connection,
  battery and settings such as brightness, DPI or sidetone.
- **G-Key Macros** (keyboards): choose what each G-key does. The ⏺ button
  records a key combination or a sequence. Use the profile menu at the top
  to add a profile for an app.
- **Lighting**: Presets (device effects), Freestyle (paint keys or LEDs),
  and Animations.

G-key settings are stored in `~/.config/gdeck/gkeys.conf`, which you can
also edit by hand:

```ini
[all apps]
G1 = keys ctrl+shift+t
G2 = held keys space
G3 = text Hello there\n
G4 = action playpause
G5 = run gnome-calculator
G6 = seq +ctrl +c 40 -c -ctrl

[app firefox]
G1 = action next
```

### The command-line tool

```sh
gdeck list                      # devices and their HID++ features
gdeck settings                  # battery and current settings (read-only)
gdeck set g915 brightness 30    # change a setting
gdeck light g502 info           # lighting zones and effects
gdeck light g915 breathe ff0000 # try an effect for 10 s, then hand it back
gdeck watch 30                  # print device events for 30 s
```

`<device>` is any part of the device name. Run `gdeck` without arguments for
the full list. Set `GDECK_TRACE=1` to log every request and reply.

## Troubleshooting

- **A device shows "isn't answering"**: it is switched off or asleep. Wake
  it up; it appears by itself within a few seconds.
- **No devices at all**: check the udev rule (step 1) and that
  `gdeck list` works.
- **G-key macros don't type**: check that `/dev/uinput` is usable (About →
  Troubleshooting → Debug info shows it). Reinstall the udev rule if not.
- **Reporting a bug**: copy the debug info from About → Troubleshooting and
  describe what you did.

## How it works

- `crates/gdeck-core`: hidraw discovery, the HID++ 2.0 and Centurion
  transports, device features, settings, lighting and the virtual keyboard.
- `crates/gdeck-cli`: the `gdeck` command.
- `crates/gdeck-app`: the GTK 4 / libadwaita app. All device I/O runs on a
  worker thread.

Protocol details follow [Solaar](https://github.com/pwr-Solaar/Solaar)
where it covers them, and USB captures of the devices for the rest.

## License

- `crates/gdeck-app`, `crates/gdeck-cli` and `data/`: GNU GPL version 3 or
  (at your option) any later version, SPDX `GPL-3.0-or-later`. Full text:
  [LICENSE](LICENSE).
- `crates/gdeck-core` (the protocol library): GNU GPL version 2 or (at your
  option) any later version, SPDX `GPL-2.0-or-later`, so its code can be
  reused by GPLv2 projects such as the Linux kernel's HID drivers. Full text:
  [crates/gdeck-core/COPYING](crates/gdeck-core/COPYING).

Copyright (C) 2026 The gdeck contributors.

Logitech, Logitech G, LIGHTSPEED and G HUB are trademarks of Logitech.
