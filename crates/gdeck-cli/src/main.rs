use gdeck_core::settings::{self, Charging, Value};
use gdeck_core::lighting::{self, Effect, Rgb};
use gdeck_core::{Device, FeatureInfo, Protocol, discover};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const USAGE: &str = "usage: gdeck <command>
  list [--all]   show connected devices and their features (--all: include hidden ones)
  settings       show battery and current settings of each device (read-only)
  set <device> <setting> <value>
                 change a setting, e.g. `gdeck set g915 brightness 30`
                 <device> is part of the name; settings: brightness, dpi, sidetone
  light <device> info
                 list lighting zones and effects
  light <device> <off|static|breathe|cycle|wave|rainbow> [rrggbb] [--hold SECONDS]
                 show an effect for a while (default 10 s), then give the
                 lighting back to the device. rainbow = per-key/per-LED colors
  raw <device> <feature-id> <function> [param bytes in hex]
                 send one request and print the reply bytes, e.g.
                 `gdeck raw g502 1004 1` (UnifiedBattery.getStatus)
  watch [SECONDS]
                 print events the devices send by themselves (battery,
                 connection, ...) until Ctrl+C or for SECONDS";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("list") => list(args.iter().any(|a| a == "--all")),
        Some("settings") => show_settings(),
        Some("set") if args.len() == 4 => set(&args[1], &args[2], &args[3]),
        Some("light") if args.len() >= 3 => light(&args[1..]),
        Some("raw") if args.len() >= 4 => raw(&args[1..]),
        Some("watch") => watch(args.get(1).and_then(|s| s.parse().ok())),
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    }
}

fn list(show_hidden: bool) {
    let probes = discover();
    if probes.is_empty() {
        println!("No supported Logitech devices found.");
        return;
    }
    for p in probes {
        let node = p.hidraw.node.display();
        let dev = match p.result {
            Ok(d) => d,
            Err(e) => {
                println!("{node}  {}: {e}\n", p.hidraw.name);
                continue;
            }
        };
        let proto = match dev.protocol() {
            Protocol::Hidpp20 => "HID++",
            Protocol::Centurion => "Centurion",
        };
        println!(
            "{}  ({node}, {:04x}:{:04x}, {proto} {}.{}{})",
            dev.name,
            p.hidraw.vendor_id,
            p.hidraw.product_id,
            dev.protocol_version.0,
            dev.protocol_version.1,
            match dev.link() {
                gdeck_core::Link::Cable => ", USB cable",
                gdeck_core::Link::Receiver => ", via receiver",
                gdeck_core::Link::Other => "",
            }
        );
        if !dev.dongle_features.is_empty() {
            println!("  dongle features:");
            print_features(&dev.dongle_features, show_hidden, true);
        }
        println!("  features:");
        print_features(&dev.features, show_hidden, false);
        println!();
    }
}

fn print_features(features: &[FeatureInfo], show_hidden: bool, dongle: bool) {
    let mut hidden = 0;
    for f in features {
        if f.is_hidden() && !show_hidden {
            hidden += 1;
            continue;
        }
        let name = if dongle { gdeck_core::features::centurion_dongle_name(f.id) } else { f.name() };
        println!(
            "    [{:>2}] 0x{:04X} {:<32} v{:<2} {}",
            f.index,
            f.id,
            name.unwrap_or("?"),
            f.version,
            f.flag_names().join(" ")
        );
    }
    if hidden > 0 {
        println!("    (+{hidden} hidden/engineering features, use --all)");
    }
}

fn show_settings() {
    for p in discover() {
        let mut dev = match p.result {
            Ok(d) => d,
            Err(e) => {
                println!("{}  {}: {e}\n", p.hidraw.node.display(), p.hidraw.name);
                continue;
            }
        };
        println!("{}", dev.name);
        match settings::battery(&mut dev) {
            Some(Ok(b)) => {
                let state = match b.charging {
                    Charging::Discharging => "discharging".to_string(),
                    Charging::Charging => "charging".to_string(),
                    Charging::AlmostFull => "almost full".to_string(),
                    Charging::Full => "full".to_string(),
                    Charging::SlowCharging => "charging slowly".to_string(),
                    Charging::Error(c) => format!("battery error {c}"),
                };
                println!("  {:<30} {}% ({state})", "Battery", b.percent);
            }
            Some(Err(e)) => println!("  {:<30} error: {e}", "Battery"),
            None => {}
        }
        for s in settings::read_all(&mut dev) {
            let text = match s.value {
                Ok(Value::Bool(b)) => (if b { "on" } else { "off" }).to_string(),
                Ok(Value::Int { value, min, max, unit }) => format!("{value} {unit}  (range {min}..{max})"),
                Ok(Value::Choice { value, choices }) if choices.is_empty() => value,
                Ok(Value::Choice { value, choices }) => format!("{value}  (options: {})", choices.join(", ")),
                Ok(Value::Eq { bands, min_db, max_db, slot }) => {
                    let mut t = format!("preset slot {slot}, range {min_db:+} to {max_db:+} dB");
                    for b in bands {
                        let kind = if b.filter_type == 0 { "high-pass " } else { "" };
                        t += &format!("\n  {:<30}   {kind}{:>5} Hz  {:+.1} dB", "", b.freq_hz, b.gain_db);
                    }
                    t
                }
                Err(e) => format!("error: {e}"),
            };
            println!("  {:<30} {text}", s.label);
        }
        println!();
    }
}

fn open_device(device: &str) -> Device {
    let wanted = device.to_lowercase();
    let mut found = discover().into_iter().filter(|p| {
        p.result.as_ref().map_or(p.hidraw.name.as_str(), |d| d.name.as_str()).to_lowercase().contains(&wanted)
    });
    let Some(p) = found.next() else {
        eprintln!("No device matching '{device}'.");
        std::process::exit(1);
    };
    match p.result {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{}: {e}", p.hidraw.name);
            std::process::exit(1);
        }
    }
}

fn set(device: &str, key: &str, value: &str) {
    let mut dev = open_device(device);
    match settings::write(&mut dev, key, value) {
        Ok(Value::Int { value, unit, .. }) => println!("{}: {key} is now {value} {unit}", dev.name),
        Ok(v) => println!("{}: {key} is now {v:?}", dev.name),
        Err(e) => {
            eprintln!("{}: could not set {key}: {e}", dev.name);
            std::process::exit(1);
        }
    }
}

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_sigint(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::SeqCst);
}

fn fail(what: &str, e: impl std::fmt::Display) -> ! {
    eprintln!("{what}: {e}");
    std::process::exit(1);
}

fn hue(h: f32) -> Rgb {
    let x = |n: f32| {
        let k = (n + h * 6.0) % 6.0;
        (255.0 * (1.0 - k.min(4.0 - k).clamp(0.0, 1.0))) as u8
    };
    [x(5.0), x(3.0), x(1.0)]
}

fn light(args: &[String]) {
    let mut dev = open_device(&args[0]);
    let what = args[1].as_str();
    let mut hold = 10u64;
    let mut color: Rgb = [0xFF, 0xFF, 0xFF];
    let mut i = 2;
    while i < args.len() {
        if args[i] == "--hold" {
            hold = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or_else(|| fail("--hold", "expected seconds"));
            i += 2;
        } else {
            color = lighting::parse_rgb(&args[i]).unwrap_or_else(|e| fail("color", e));
            i += 1;
        }
    }
    let headset = dev.feature(0x0621).is_some();

    if what == "info" {
        if headset {
            match lighting::headset_effect(&mut dev) {
                Ok(e) => println!("{}: current effect: {}", dev.name, e.describe()),
                Err(e) => fail("reading headset effect", e),
            }
        } else {
            let zones = lighting::zones(&mut dev).unwrap_or_else(|e| fail("reading zones", e));
            println!("{}: {} zone(s)", dev.name, zones.len());
            for z in &zones {
                let names: Vec<_> = z.effects.iter().map(|e| lighting::effect_id_name(e.id)).collect();
                println!("  zone {} ({}): {}", z.index, z.location_name(), names.join(", "));
            }
            if dev.feature(0x8081).is_some() {
                let ids = lighting::per_key_ids(&mut dev).unwrap_or_else(|e| fail("reading LED ids", e));
                println!("  individually addressable LEDs: {}", ids.len());
            }
        }
        return;
    }

    let effect = match what {
        "off" => Effect::Off,
        "static" | "rainbow" => Effect::Static(color),
        "breathe" => Effect::Breathe { color, period_ms: 3000, intensity: 100 },
        "cycle" => Effect::Cycle { period_ms: 5000, intensity: 100, saturation: 255 },
        "wave" => Effect::Wave { period_ms: 5000, intensity: 100, saturation: 255, direction: 1 },
        "ripple" => Effect::Ripple { color, period_ms: 20, saturation: 255 },
        "pulsar" => Effect::Pulsar { primary: color, secondary: [0x00, 0xB8, 0xFC], period_ms: 3000, intensity: 100 },
        _ => fail("effect", format!("unknown effect '{what}'")),
    };

    // SAFETY: installing a signal handler that only stores to an atomic.
    unsafe { libc::signal(libc::SIGINT, on_sigint as extern "C" fn(libc::c_int) as libc::sighandler_t) };

    // Prepare everything that can fail before taking control of the LEDs.
    let original = if headset { Some(lighting::headset_effect(&mut dev).unwrap_or_else(|e| fail("reading headset effect", e))) } else { None };
    let zones = if headset { vec![] } else { lighting::zones(&mut dev).unwrap_or_else(|e| fail("reading zones", e)) };

    // Leaving and re-entering onboard-profile mode resets a mouse to its profile's
    // default DPI step, so remember the current DPI and put it back afterwards.
    let saved_dpi = match settings::read_all(&mut dev).into_iter().find(|s| s.key == "dpi").map(|s| s.value) {
        Some(Ok(Value::Int { value, .. })) => Some(value),
        _ => None,
    };

    lighting::claim(&mut dev).unwrap_or_else(|e| fail("taking control of the LEDs", e));
    let result = apply(&mut dev, what, &effect, &zones);
    match &result {
        Ok(()) => println!("{}: showing {what} for {hold} s (Ctrl+C to stop early)...", dev.name),
        Err(e) => eprintln!("{}: {e}", dev.name),
    }
    if result.is_ok() {
        let until = Instant::now() + Duration::from_secs(hold);
        while Instant::now() < until && !INTERRUPTED.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    if let Some(orig) = original {
        if let Err(e) = lighting::set_headset_effect(&mut dev, &orig) {
            eprintln!("restoring headset effect: {e}");
        }
    }
    match lighting::release(&mut dev) {
        Ok(()) => println!("{}: lighting handed back to the device.", dev.name),
        Err(e) => fail("handing lighting back", e),
    }
    if let Some(dpi) = saved_dpi {
        if let Err(e) = settings::set_dpi(&mut dev, dpi) {
            eprintln!("{}: restoring DPI {dpi}: {e}", dev.name);
        }
    }
}

fn apply(dev: &mut Device, what: &str, effect: &Effect, zones: &[lighting::Zone]) -> gdeck_core::Result<()> {
    if dev.feature(0x0621).is_some() {
        if what == "rainbow" {
            return Err(gdeck_core::Error::BadReply("rainbow isn't available on the headset yet"));
        }
        let raw = lighting::encode_headset_effect(effect)?;
        return lighting::set_headset_effect(dev, &raw);
    }
    lighting::set_effect(dev, zones, effect)?;
    if what == "rainbow" {
        let ids = lighting::per_key_ids(dev)?;
        if dev.feature(0x8100).is_some() {
            // mouse: stop the firmware effect engine first
            lighting::prepare_mouse_per_key(dev, zones.first().map_or(0, |z| z.effects.len() as u8))?;
        }
        let n = ids.len().max(1) as f32;
        let colors: Vec<_> = ids.iter().enumerate().map(|(i, &id)| (id, hue(i as f32 / n))).collect();
        // The first frame after taking control is sometimes dropped; send it twice.
        lighting::set_per_key(dev, &colors)?;
        lighting::set_per_key(dev, &colors)?;
    }
    Ok(())
}

fn raw(args: &[String]) {
    let mut dev = open_device(&args[0]);
    let feature = u16::from_str_radix(args[1].trim_start_matches("0x"), 16).unwrap_or_else(|e| fail("feature id", e));
    let function: u8 = args[2].parse().unwrap_or_else(|e| fail("function", e));
    let hex: String = args[3..].concat().replace(' ', "");
    let params: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..(i + 2).min(hex.len())], 16))
        .collect::<Result<_, _>>()
        .unwrap_or_else(|e| fail("params", e));
    match dev.call(feature, function, &params) {
        Ok(r) => {
            let bytes: Vec<String> = r.iter().map(|b| format!("{b:02x}")).collect();
            println!("{}", bytes.join(" "));
        }
        Err(e) => fail("request", e),
    }
}

fn watch(seconds: Option<u64>) {
    // SAFETY: installing a signal handler that only stores to an atomic.
    unsafe { libc::signal(libc::SIGINT, on_sigint as extern "C" fn(libc::c_int) as libc::sighandler_t) };
    let mut devs: Vec<Device> = discover().into_iter().filter_map(|p| p.result.ok()).collect();
    let names: Vec<_> = devs.iter().map(|d| d.name.clone()).collect();
    println!("Watching {} (Ctrl+C to stop)...", names.join(", "));
    let until = seconds.map(|s| Instant::now() + Duration::from_secs(s));
    while !INTERRUPTED.load(Ordering::SeqCst) && until.is_none_or(|u| Instant::now() < u) {
        let fds: Vec<_> = devs.iter().map(|d| d.raw_fd()).collect();
        let ready = gdeck_core::hidraw::poll_readable(&fds, Duration::from_millis(200));
        for (dev, ready) in devs.iter_mut().zip(ready) {
            if !ready && !dev.has_backlog() {
                continue;
            }
            while let Ok(Some(ev)) = dev.next_event(Duration::ZERO) {
                let time = chrono_like_now();
                match &ev {
                    gdeck_core::Event::Connection(online) => {
                        println!("{time} {}: {}", dev.name, if *online { "connected" } else { "disconnected" })
                    }
                    gdeck_core::Event::Feature { feature_id, function, data } => {
                        let name = gdeck_core::features::name(*feature_id).unwrap_or("?");
                        let hex: Vec<String> = data.iter().take(16).map(|b| format!("{b:02x}")).collect();
                        print!("{time} {}: {name} (0x{feature_id:04X}) event {function}: {}", dev.name, hex.join(" "));
                        if let Some(b) = settings::battery_from_event(&ev) {
                            print!("  -> battery {}% {:?}", b.percent, b.charging);
                        }
                        println!();
                    }
                    // Only how many keys are down: never what is typed.
                    gdeck_core::Event::Keys(keys) => println!("{time} {}: keyboard report, {} key(s) down", dev.name, keys.len()),
                }
            }
        }
    }
}

/// HH:MM:SS local time without extra dependencies.
fn chrono_like_now() -> String {
    // SAFETY: localtime_r writes into the provided tm struct.
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
    }
}
