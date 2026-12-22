//! gdeck's own keyboard animations, drawn by the host frame by frame through
//! per-key colors (the way G Hub draws its animations).
//!
//! The keyboard takes about one call every 3-4 ms, and one call sets up to 13
//! keys of the same color. So every animation quantizes its colors to a few
//! levels: neighboring keys then share colors, and only keys whose level
//! changed are sent.

use gdeck_core::lighting::{EffectKind, Rgb};
use std::collections::HashMap;
use std::f64::consts::TAU;
use std::time::Instant;

/// Brightness levels per animation (more levels = smoother but more traffic).
const LEVELS: f64 = 8.0;

pub struct Field {
    style: EffectKind,
    color: Rgb,
    color2: Rgb,
    /// Seconds for one cycle (sweep, fall, cool-down...).
    period: f64,
    brightness: f64,
    /// Intensity, 0.01-1: how much of the animation there is (see color_at).
    amount: f64,
    start: Instant,
    /// LED id -> key center in key units.
    pos: HashMap<u8, (f64, f64)>,
    width: f64,
    height: f64,
    rng: u64,
    /// Rainfall: (x, start time, seconds to fall).
    drops: Vec<(f64, f64, f64)>,
    next_drop: f64,
    /// Snake: each LED's place along the snake's path, and the path length.
    path: HashMap<u8, usize>,
    path_len: usize,
}

impl Field {
    pub fn new(
        style: EffectKind,
        color: Rgb,
        color2: Rgb,
        period_ms: u16,
        brightness: u8,
        intensity: u8,
        positions: &[(u8, f64, f64)],
    ) -> Field {
        let pos: HashMap<u8, (f64, f64)> = positions.iter().map(|&(id, x, y)| (id, (x, y))).collect();
        let width = pos.values().map(|p| p.0).fold(1.0, f64::max);
        let height = pos.values().map(|p| p.1).fold(1.0, f64::max);
        let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
        Field {
            style,
            color,
            color2,
            period: (period_ms.max(100) as f64) / 1000.0,
            brightness: brightness.clamp(1, 100) as f64 / 100.0,
            amount: intensity.clamp(1, 100) as f64 / 100.0,
            start: Instant::now(),
            pos,
            width,
            height,
            rng: seed | 1,
            drops: Vec::new(),
            next_drop: 0.0,
            path: HashMap::new(),
            path_len: 0,
        }
        .with_path(positions)
    }

    /// Snake: a path through every key, row by row, turning at each end like
    /// a snake game (left to right, then right to left on the next row).
    fn with_path(mut self, positions: &[(u8, f64, f64)]) -> Field {
        if self.style != EffectKind::Snake {
            return self;
        }
        let mut keys: Vec<(u8, f64, f64)> = positions.to_vec();
        keys.sort_by(|a, b| a.2.total_cmp(&b.2));
        let mut rows: Vec<Vec<(u8, f64, f64)>> = Vec::new();
        for k in keys {
            match rows.last_mut() {
                // Keys within half a key height share a row.
                Some(row) if (k.2 - row[0].2).abs() < 0.5 => row.push(k),
                _ => rows.push(vec![k]),
            }
        }
        let mut order = Vec::new();
        for (i, row) in rows.iter_mut().enumerate() {
            row.sort_by(|a, b| a.1.total_cmp(&b.1));
            if i % 2 == 1 {
                row.reverse();
            }
            order.extend(row.iter().map(|k| k.0));
        }
        self.path_len = order.len();
        self.path = order.into_iter().enumerate().map(|(i, id)| (id, i)).collect();
        self
    }

    fn random(&mut self) -> f64 {
        // xorshift64
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Color of every LED at `now`, for the ids given.
    pub fn colors(&mut self, now: Instant, ids: &[u8]) -> Vec<(u8, Rgb)> {
        let t = now.duration_since(self.start).as_secs_f64();
        if self.style == EffectKind::Rainfall {
            self.step_rain(t);
        }
        ids.iter()
            .map(|&id| {
                let c = match self.pos.get(&id) {
                    Some(&(x, y)) => self.color_at(id, x, y, t),
                    None => self.color2,
                };
                (id, scale(c, self.brightness))
            })
            .collect()
    }

    fn step_rain(&mut self, t: f64) {
        // About one drop per two key columns per period at 50% intensity
        // (scaled by intensity), falling in 0.6-1.4 periods.
        let every = self.period / (self.width / 2.0 * 2.0 * self.amount);
        if self.next_drop == 0.0 {
            self.next_drop = t;
        }
        while self.next_drop <= t {
            let x = (self.random() * self.width).floor() + 0.5;
            let fall = self.period * (0.6 + 0.8 * self.random());
            self.drops.push((x, self.next_drop, fall));
            self.next_drop += every * (0.5 + self.random());
        }
        let h = self.height;
        self.drops.retain(|d| (t - d.1) / d.2 * (h + 3.0) < h + 3.0);
    }

    fn color_at(&self, id: u8, x: f64, y: f64, t: f64) -> Rgb {
        let (a, b) = (self.color, self.color2);
        let nx = x / self.width;
        let ny = y / self.height;
        match self.style {
            EffectKind::Aurora => {
                // Two slow waves crossing; the mix drifts sideways and up.
                // Intensity: more, narrower bands.
                let p = TAU * t / self.period;
                let f = 0.4 + 1.2 * self.amount;
                let v = (nx * 5.0 * f - p).sin() * 0.6 + ((ny * 3.0 + nx * 2.0) * f + p * 0.7).sin() * 0.4;
                mix(b, a, quantize(0.5 + 0.5 * v))
            }
            EffectKind::Rainfall => {
                // Head of the drop brightest, a trail of three keys above it.
                let mut v: f64 = 0.0;
                for &(dx, start, fall) in &self.drops {
                    if (x - dx).abs() > 0.55 {
                        continue;
                    }
                    let head = (t - start) / fall * (self.height + 3.0) - 1.0;
                    let behind = head - y;
                    if (-0.5..3.0).contains(&behind) {
                        v = v.max(1.0 - behind.max(0.0) / 3.0);
                    }
                }
                mix(b, a, quantize(v))
            }
            EffectKind::Campfire => {
                // Heat rises from the bottom row; flicker from a few moving waves.
                // Intensity: taller, wilder flames.
                let p = TAU * t / self.period;
                let flicker = (x * 1.3 + p * 1.7).sin() * 0.5
                    + (x * 0.7 - p * 2.3 + y * 0.9).sin() * 0.3
                    + (x * 2.9 + y * 1.7 + p * 3.1).sin() * 0.2;
                let heat = ny * 1.25 - 0.35 + (self.amount - 0.5) * 0.9 + 0.3 * (0.4 + 1.2 * self.amount) * flicker;
                fire(quantize(heat.clamp(0.0, 1.0)))
            }
            EffectKind::Scanner => {
                // Beam bounces across the keyboard, a fading trail behind it.
                // Intensity: wider beam, longer trail.
                let (half, trail) = (0.3 + 0.8 * self.amount, 1.0 + 8.0 * self.amount);
                let phase = (t / self.period).fract();
                let (pos, dir) = if phase < 0.5 { (phase * 2.0, 1.0) } else { (2.0 - phase * 2.0, -1.0) };
                let beam = -1.0 + pos * (self.width + 2.0);
                let d = (beam - x) * dir; // > 0: behind the beam
                let v = if d < -half { 0.0 } else if d < half { 1.0 } else { (1.0 - (d - half) / trail).max(0.0) };
                mix(b, a, quantize(v))
            }
            EffectKind::LavaLamp => {
                // Metaballs: four blobs on slow loops. A key is inside where
                // their summed pull passes a threshold, softened at the edge.
                // Intensity: bigger blobs.
                let p = TAU * t / self.period;
                let strength = (10.0 * self.amount).max(0.5);
                let mut pull = 0.0;
                for (i, (fx, fy, ph)) in [(1.0, 1.3, 0.0), (0.7, 0.9, 2.1), (1.2, 0.6, 4.2), (0.5, 1.1, 5.3)].into_iter().enumerate() {
                    let bx = self.width * (0.5 + 0.42 * (p * fx + ph).sin());
                    let by = self.height * (0.5 + 0.45 * (p * fy + ph * 1.7 + i as f64).cos());
                    let d2 = (x - bx).powi(2) + ((y - by) * 1.4).powi(2);
                    pull += strength / (d2 + 0.5);
                }
                let v = ((pull - 0.7) / 0.6).clamp(0.0, 1.0);
                mix(b, a, quantize(v * v * (3.0 - 2.0 * v)))
            }
            EffectKind::Snake => {
                // Head goes round the path once per period; the tail fades.
                // Intensity: a longer snake (13 keys at 50%).
                let len = 3.0 + 20.0 * self.amount;
                let n = self.path_len.max(1) as f64;
                let Some(&at) = self.path.get(&id) else { return b };
                let head = (t / self.period).fract() * n;
                let behind = (head - at as f64).rem_euclid(n);
                let v = if behind < len { 1.0 - behind / len } else { 0.0 };
                mix(b, a, quantize(v))
            }
            _ => b,
        }
    }
}

/// Round to one of LEVELS steps, so nearby keys share colors.
fn quantize(v: f64) -> f64 {
    (v.clamp(0.0, 1.0) * LEVELS).round() / LEVELS
}

fn mix(a: Rgb, b: Rgb, t: f64) -> Rgb {
    std::array::from_fn(|i| (a[i] as f64 + (b[i] as f64 - a[i] as f64) * t).round() as u8)
}

fn scale(c: Rgb, k: f64) -> Rgb {
    c.map(|v| (v as f64 * k).round() as u8)
}

/// Gradient through `stops`, evenly spaced over 0-1.
fn ramp(stops: &[Rgb], t: f64) -> Rgb {
    let n = stops.len() - 1;
    let f = t.clamp(0.0, 1.0) * n as f64;
    let i = (f.floor() as usize).min(n - 1);
    mix(stops[i], stops[i + 1], f - i as f64)
}

/// Embers to flame tips.
fn fire(t: f64) -> Rgb {
    ramp(&[[0x10, 0x00, 0x00], [0x80, 0x08, 0x00], [0xFF, 0x30, 0x00], [0xFF, 0x90, 0x00], [0xFF, 0xE0, 0x40]], t)
}

/// What the keyboard shows before the first frame (and the zones underneath).
pub fn base_color(style: EffectKind, color2: Rgb) -> Rgb {
    match style {
        EffectKind::Campfire => fire(0.0),
        _ => color2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid() -> Vec<(u8, f64, f64)> {
        (0..120u8).map(|i| (i, (i % 20) as f64 + 0.5, (i / 20) as f64 + 0.5)).collect()
    }

    /// Few distinct colors per frame, or the keyboard can't keep up.
    #[test]
    fn frames_use_few_colors() {
        let ids: Vec<u8> = (0..120).collect();
        for style in EffectKind::ANIMATIONS {
            for intensity in [1, 50, 100] {
            let mut f = Field::new(style, [0, 225, 255], [20, 0, 40], 2000, 100, intensity, &grid());
            let now = Instant::now();
            for ms in [0u64, 300, 700, 1500] {
                let frame = f.colors(now + std::time::Duration::from_millis(ms), &ids);
                let mut colors: Vec<Rgb> = frame.iter().map(|c| c.1).collect();
                colors.sort();
                colors.dedup();
                assert!(colors.len() <= LEVELS as usize + 1, "{style:?}: {} colors", colors.len());
            }
            }
        }
    }

    /// The snake visits every key once per lap.
    #[test]
    fn snake_path_covers_every_key() {
        let f = Field::new(EffectKind::Snake, [0; 3], [0; 3], 1000, 100, 50, &grid());
        assert_eq!(f.path_len, 120);
        let mut places: Vec<usize> = f.path.values().copied().collect();
        places.sort();
        assert_eq!(places, (0..120).collect::<Vec<_>>());
        // Second row runs right to left: its first key comes last in that row.
        assert_eq!(f.path[&20], 39);
    }
}

#[cfg(test)]
mod cost {
    use super::*;

    /// Calls per frame on the real layout, counted like lighting::set_per_key.
    #[test]
    #[ignore]
    fn calls_per_frame() {
        let pos = crate::painter::led_positions();
        let ids: Vec<u8> = pos.iter().map(|p| p.0).collect();
        for style in EffectKind::ANIMATIONS {
            let mut f = Field::new(style, [0, 225, 255], [16, 0, 32], 2000, 100, 100, &pos);
            let t0 = Instant::now();
            let mut shown: HashMap<u8, Rgb> = HashMap::new();
            let (mut total, mut worst, frames) = (0usize, 0usize, 100);
            for n in 0..frames {
                let now = t0 + std::time::Duration::from_millis(50 * n as u64);
                let changed: Vec<(u8, Rgb)> =
                    f.colors(now, &ids).into_iter().filter(|(i, c)| shown.get(i) != Some(c)).collect();
                for &(i, c) in &changed {
                    shown.insert(i, c);
                }
                let mut groups: HashMap<Rgb, usize> = HashMap::new();
                for (_, c) in &changed {
                    *groups.entry(*c).or_default() += 1;
                }
                let mut singles = 0;
                let mut calls = 1; // frame end
                for n in groups.values() {
                    if *n >= 4 { calls += n.div_ceil(13) } else { singles += n }
                }
                calls += singles.div_ceil(4);
                total += calls;
                worst = worst.max(calls);
            }
            println!("{:10} avg {:5.1} calls/frame, worst {}", style.label(), total as f64 / frames as f64, worst);
        }
    }
}
