//! An optional processing chain for the DualSense's haptics over USB: it
//! keeps loud effects below full without clipping and can raise quiet ones.
//!
//! Opt-in: on with `LARP_DS_USB_FEEL=1`, or when the game starts with
//! `LARP_HAPTICS_BOOST` above `off`; `LARP_DS_USB_FEEL=0` keeps LMB's own
//! chain either way.
//!
//! - The DualSense takes every 16th sample of the 48 kHz stream unfiltered:
//!   each channel is low-passed below 1.3 kHz first (see super::band).
//! - The actuators sound like a small speaker above a few hundred hertz, so a
//!   steady sound above [`SPLIT_HZ`] (the engine's haptics are its sound) is
//!   played as a felt rumble as strong as it was, and hits stay sharp
//!   ([`Felt`]).
//! - The title's +20 dB often goes past full: a look-ahead limit turns the
//!   channel down as a whole instead of cutting the waves' tops off, which
//!   buzzed ([`Limit`], [`fuller`]).
//! - The title's motor effects (hits, shots, the scripts' pad shakes) play in
//!   the same stream as low waves ([`Rumble`]), since a DualSense in haptics
//!   mode does not feel its report's motor bytes.
//! - `LARP_HAPTICS_BOOST`: `off` (default, a PS5's strength), `low`,
//!   `medium`, `high`, `max` (about an Xbox pad's) or a factor 1-10; quiet
//!   effects grow by it, full stays full ([`level`]).
//!
//! Credits: ported from the author's USB chain in recompdev/tequila
//! (`e033ae97`), itself based on GIN TONIC AMERICA and VODKA 0.9.2
//! (`haptics/usb.rs`, `haptics/rumble.rs`), whose filter, gain and split come
//! from Chris346logo/dualsense-ps5-parity 1.3. All GPL-3.0-or-later.

use std::sync::LazyLock;

/// The mixer's and the controller's rate.
const RATE: u32 = 48_000;

fn parse_enabled(raw: Option<&str>, boost: f32) -> bool {
    match raw.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes") => true,
        Some("0" | "off" | "false" | "no") => false,
        _ => boost > 1.0,
    }
}

/// The boost factor from `LARP_HAPTICS_BOOST`: 1 (off) to 10 (max).
fn parse_boost(raw: Option<&str>) -> f32 {
    let Some(val) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return 1.0;
    };
    match val.to_ascii_lowercase().as_str() {
        "off" | "default" | "normal" => 1.0,
        "low" => 3.25,
        "medium" => 5.5,
        "high" => 7.75,
        "max" | "full" => 10.0,
        other => other
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .map_or(1.0, |v| v.clamp(1.0, 10.0)),
    }
}

/// Where the haptics split in two: below, what the actuators play is felt
/// more than heard; above, a steady sound is played as a rumble
/// ([`RUMBLE_HZ`]) as strong as it was, and a hit goes as it is.
const SPLIT_HZ: f64 = 200.0;
const RUMBLE_HZ: [f64; 2] = [55.0, 110.0];
const PITCH_HZ: [f64; 2] = [200.0, 1300.0];
const HIT_RATIO: [f64; 2] = [1.6, 3.0];
const FAST_S: f64 = 0.003;
const SLOW_S: f64 = 0.12;
const LEVEL_S: f64 = 0.015;
const PITCH_S: f64 = 0.04;
const HIT_S: f64 = 0.06;
/// The sound is this far behind its measure (2 ms), so that a hit passes from its very start.
const AHEAD: usize = 96;

/// The part of the way to a new value a one-pole filter goes each sample, for
/// a time constant of `seconds`.
fn pole(seconds: f64) -> f64 {
    1.0 - (-1.0 / (f64::from(RATE) * seconds)).exp()
}

/// A first- or second-order filter section (transposed direct form II).
#[derive(Clone, Copy)]
struct Section {
    b: [f64; 3],
    a: [f64; 2],
    s: [f64; 2],
}

impl Section {
    /// The halves of a fifth-order Butterworth split at [`SPLIT_HZ`]: the low
    /// and the high part, all-pass together, their powers adding up.
    fn split() -> ([Section; 3], [Section; 3]) {
        let k = (std::f64::consts::PI * SPLIT_HZ / f64::from(RATE)).tan();
        let section = |b: [f64; 3], a: [f64; 2]| Section { b, a, s: [0.0; 2] };
        let one = 1.0 / (1.0 + k);
        let first = |b: [f64; 3]| section(b, [(k - 1.0) * one, 0.0]);
        let pair = |q: f64, high: bool| {
            let n = 1.0 / (1.0 + k / q + k * k);
            let b = if high {
                [n, -2.0 * n, n]
            } else {
                [k * k * n, 2.0 * k * k * n, k * k * n]
            };
            section(b, [2.0 * (k * k - 1.0) * n, (1.0 - k / q + k * k) * n])
        };
        let q = [
            1.0 / (2.0 * 36f64.to_radians().cos()),
            1.0 / (2.0 * 72f64.to_radians().cos()),
        ];
        (
            [
                first([k * one, k * one, 0.0]),
                pair(q[0], false),
                pair(q[1], false),
            ],
            [first([one, -one, 0.0]), pair(q[0], true), pair(q[1], true)],
        )
    }

    fn both(half: &mut [Section; 3], x: f64) -> f64 {
        half.iter_mut().fold(x, |x, section| section.run(x))
    }

    fn run(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.s[0];
        self.s[0] = self.b[1] * x - self.a[0] * y + self.s[1];
        self.s[1] = self.b[2] * x - self.a[1] * y;
        if y.abs() < 1e-30 && self.s[0].abs() < 1e-30 {
            self.s = [0.0; 2];
        }
        y
    }
}

/// One channel's haptics, as the actuators are felt and not heard.
struct Felt {
    low: [Section; 3],
    high: [Section; 3],
    fast: f64,
    slow: f64,
    level: f64,
    crossings: f64,
    last: f64,
    hit: f64,
    phase: f64,
    late: [[f64; 2]; AHEAD],
    at: usize,
}

impl Felt {
    fn new() -> Felt {
        let (low, high) = Section::split();
        Felt {
            low,
            high,
            fast: 0.0,
            slow: 0.0,
            level: 0.0,
            crossings: 0.0,
            last: 0.0,
            hit: 0.0,
            phase: 0.0,
            late: [[0.0; 2]; AHEAD],
            at: 0,
        }
    }

    /// The low part, the steady upper part as a rumble, and the hits.
    fn push(&mut self, x: f32) -> [f32; 3] {
        static POLES: LazyLock<[f64; 5]> = LazyLock::new(|| {
            [
                pole(FAST_S),
                pole(SLOW_S),
                pole(LEVEL_S),
                pole(PITCH_S),
                1.0 - pole(HIT_S),
            ]
        });
        let [fast, slow, level, pitch, hold] = *POLES;
        let x = f64::from(x);
        let (low, high) = (
            Section::both(&mut self.low, x),
            Section::both(&mut self.high, x),
        );
        let power = high * high;
        self.fast += (power - self.fast) * fast;
        self.slow += (power - self.slow) * slow;
        self.level += (power - self.level) * level;
        let crossed = (high > 0.0) != (self.last > 0.0) && high != 0.0;
        self.crossings += (f64::from(u8::from(crossed)) - self.crossings) * pitch;
        self.last = high;
        let ratio = if self.slow > 1e-18 {
            (self.fast / self.slow).sqrt()
        } else {
            0.0
        };
        let t = ((ratio - HIT_RATIO[0]) / (HIT_RATIO[1] - HIT_RATIO[0])).clamp(0.0, 1.0);
        self.hit = (t * t * (3.0 - 2.0 * t)).max(self.hit * hold);
        if self.hit < 1e-9 {
            self.hit = 0.0;
        }
        if self.fast < 1e-30 && self.slow < 1e-30 && self.level < 1e-30 {
            (self.fast, self.slow, self.level) = (0.0, 0.0, 0.0);
        }
        let [low, high] = std::mem::replace(&mut self.late[self.at], [low, high]);
        self.at = (self.at + 1) % AHEAD;
        let heard = self.crossings * f64::from(RATE) / 2.0;
        let along = ((heard - PITCH_HZ[0]) / (PITCH_HZ[1] - PITCH_HZ[0])).clamp(0.0, 1.0);
        self.phase = (self.phase
            + (RUMBLE_HZ[0] + along * (RUMBLE_HZ[1] - RUMBLE_HZ[0])) / f64::from(RATE))
        .fract();
        let rumble = (2.0 * self.level).sqrt() * (std::f64::consts::TAU * self.phase).sin();
        [
            low as f32,
            ((1.0 - self.hit).sqrt() * rumble) as f32,
            (self.hit.sqrt() * high) as f32,
        ]
    }
}

const LIMIT: [f32; 2] = [0.8, 0.98];
const LAST_LIMIT: [f32; 2] = [0.95, 0.995];
const FULL_FROM: f32 = 0.7;
const LOOK: usize = 48;
const LIMIT_HOLD_S: f64 = 0.03;
const LIMIT_UP_S: f64 = 0.08;

/// Holds a channel below full by turning it down as a whole, as far as its
/// loudest part ahead needs: the waves keep their shape.
struct Limit<const N: usize> {
    knee: f32,
    top: f32,
    late: [[f32; N]; LOOK],
    needs: [f32; LOOK],
    at: usize,
    gain: f32,
    held: u32,
}

impl<const N: usize> Limit<N> {
    fn new([knee, top]: [f32; 2]) -> Self {
        Limit {
            knee,
            top,
            late: [[0.0; N]; LOOK],
            needs: [1.0; LOOK],
            at: 0,
            gain: 1.0,
            held: 0,
        }
    }

    fn bent(&self, level: f32) -> f32 {
        if level <= self.knee {
            return level;
        }
        self.knee + (self.top - self.knee) * ((level - self.knee) / (self.top - self.knee)).tanh()
    }

    fn push(&mut self, x: [f32; N]) -> ([f32; N], f32) {
        static UP: LazyLock<f32> = LazyLock::new(|| pole(LIMIT_UP_S) as f32);
        const DOWN: f32 = 8.0 / LOOK as f32;
        const HOLD: u32 = (LIMIT_HOLD_S * RATE as f64) as u32;
        let level = x.iter().sum::<f32>().abs();
        let need = if level > self.knee {
            self.bent(level) / level
        } else {
            1.0
        };
        let want = self.needs.iter().fold(need, |a, &b| a.min(b));
        let out = std::mem::replace(&mut self.late[self.at], x);
        self.needs[self.at] = need;
        self.at = (self.at + 1) % LOOK;
        if want < self.gain {
            self.gain += (want - self.gain) * DOWN;
            self.held = HOLD;
        } else if want < self.gain * 1.02 {
            self.held = HOLD;
        } else if self.held > 0 {
            self.held -= 1;
        } else {
            self.gain += (want - self.gain) * *UP;
        }
        (out.map(|x| x * self.gain), self.gain)
    }
}

/// The low part `x`, turned down to `gain` by the limit, as strong as a wave
/// can be that stays below full.
fn fuller(x: f32, gain: f32) -> f32 {
    let part = ((1.0 - gain) / (1.0 - FULL_FROM)).clamp(0.0, 1.0);
    let x = x.clamp(-1.0, 1.0);
    let round = 3f32.sqrt() * (x - 4.0 / 9.0 * x * x * x);
    x + (round - x) * part
}

/// The motors as low waves on the actuators: the heavy one on the left, the
/// light one on the right, both felt and not heard.
const RUMBLE_WAVE_HZ: [f64; 2] = [62.0, 150.0];
const RUMBLE_FOLLOW_S: f64 = 0.004;
const STILL: f32 = 1e-3;

#[derive(Default)]
struct Rumble {
    level: [f32; 2],
    phase: [f64; 2],
}

impl Rumble {
    /// `asked` the motors' levels 0 to 1 (heavy, light).
    fn next(&mut self, asked: [f32; 2]) -> [f32; 2] {
        static FOLLOW: LazyLock<f32> = LazyLock::new(|| pole(RUMBLE_FOLLOW_S) as f32);
        std::array::from_fn(|i| {
            let to = asked[i].clamp(0.0, 1.0);
            self.level[i] += (to - self.level[i]) * *FOLLOW;
            if to == 0.0 && self.level[i] < STILL {
                (self.level[i], self.phase[i]) = (0.0, 0.0);
                return 0.0;
            }
            self.phase[i] = (self.phase[i] + RUMBLE_WAVE_HZ[i] / f64::from(RATE)).fract();
            self.level[i] * (std::f64::consts::TAU * self.phase[i]).sin() as f32
        })
    }
}

/// One stream's way to the pad, per channel: low-passed, felt and not heard,
/// held below full.
struct Band {
    filter: super::band::Band,
    felt: Box<[Felt; 2]>,
    limit: Box<[Limit<3>; 2]>,
    last: Box<[Limit<1>; 2]>,
    rumble: Rumble,
    /// Frames still to play after the last sound, so the filter and the limit run out.
    tail: usize,
}

/// How long the chain takes to run out (filter, look-ahead and limit: about 8 ms; kept at 20).
const TAIL: usize = 960;

impl Band {
    fn new() -> Band {
        Band {
            filter: super::band::Band::new(),
            felt: Box::new([Felt::new(), Felt::new()]),
            limit: Box::new([Limit::new(LIMIT), Limit::new(LIMIT)]),
            last: Box::new([Limit::new(LAST_LIMIT), Limit::new(LAST_LIMIT)]),
            rumble: Rumble::default(),
            tail: 0,
        }
    }

    /// The pad's sample for the next frame; `motors` the title's (heavy, light), 0 to 1.
    fn push(&mut self, frame: [f32; 2], motors: [f32; 2]) -> [f32; 2] {
        if frame != [0.0; 2] || motors != [0.0; 2] {
            self.tail = TAIL;
        } else {
            self.tail = self.tail.saturating_sub(1);
        }
        let filtered = self.filter.filter(frame, 1000.0);
        let motors = self.rumble.next(motors);
        let mut out = [0.0; 2];
        for (channel, out) in out.iter_mut().enumerate() {
            let below = filtered[channel];
            let [low, engine, hit] = self.felt[channel].push(below);
            let ([low, engine, hit], gain) =
                self.limit[channel].push([low + motors[channel], engine, hit]);
            let ([sum], _) = self.last[channel].push([fuller(low, gain) + engine + hit]);
            *out = sum.clamp(-1.0, 1.0);
        }
        out
    }

    /// Whether it still has something to play out.
    fn busy(&self) -> bool {
        self.tail > 0 || self.rumble.level != [0.0; 2]
    }
}

/// Louder than this the levels made stronger bend.
const KNEE: f32 = 0.5;
const HOLD: f32 = 1.0 - 1.0 / 4800.0;

/// The level `x` (0 to 1) made `strength` times stronger: exact up to
/// [`KNEE`], bent from there so that full stays full and what was apart stays
/// apart. At 1 and below it is `x * strength`.
fn level(x: f32, strength: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    if strength <= 1.0 || x * strength <= KNEE {
        return x * strength.max(0.0);
    }
    let from = KNEE / strength;
    let part = (x - from) / (1.0 - from);
    let slope = (strength - KNEE) / (1.0 - KNEE);
    KNEE + (1.0 - KNEE) * slope * part / (1.0 + (slope - 1.0) * part)
}

/// Makes the haptics stronger or weaker by turning each channel up or down as
/// a whole, by how loud it has just been: the waves keep their shape.
#[derive(Default)]
struct Strength {
    peak: [f32; 2],
}

impl Strength {
    fn push(&mut self, frame: [f32; 2], strength: f32) -> [f32; 2] {
        let mut out = frame;
        for (x, peak) in out.iter_mut().zip(&mut self.peak) {
            *peak = x.abs().max(*peak * HOLD);
            if strength != 1.0 {
                *x *= if *peak > 1e-9 {
                    level(*peak, strength) / *peak
                } else {
                    strength
                };
            }
        }
        out
    }
}

/// Brings in the first effect of a connection from silence (10 ms).
#[derive(Default)]
struct Rise(u16);

impl Rise {
    const FRAMES: u16 = 480;

    fn push(&mut self, frame: [f32; 2]) -> [f32; 2] {
        if self.0 == Self::FRAMES || self.0 == 0 && frame == [0.0; 2] {
            return frame;
        }
        self.0 += 1;
        frame.map(|x| x * f32::from(self.0) / f32::from(Self::FRAMES))
    }
}

/// The chain of one USB stream. Reset it when feedback stops, so no delayed
/// sample plays after.
pub(super) struct UsbFeel {
    band: Band,
    rise: Rise,
    settle: Rise,
    strength: Strength,
    boost: f32,
}

impl UsbFeel {
    pub(super) fn from_env() -> Option<Self> {
        let boost = parse_boost(std::env::var("LARP_HAPTICS_BOOST").ok().as_deref());
        parse_enabled(std::env::var("LARP_DS_USB_FEEL").ok().as_deref(), boost)
            .then(|| Self::new(boost))
    }

    fn new(boost: f32) -> Self {
        Self {
            band: Band::new(),
            rise: Rise::default(),
            settle: Rise::default(),
            strength: Strength::default(),
            boost,
        }
    }

    pub(super) fn reset(&mut self) {
        *self = Self::new(self.boost);
    }

    pub(super) fn draining(&self) -> bool {
        self.band.busy()
    }

    pub(super) fn apply(&mut self, frames: &mut [[f32; 2]], gain: f32, motors: (f32, f32)) {
        for frame in frames {
            let input = self.rise.push(frame.map(|x| x * gain));
            let out = self.band.push(input, [motors.0, motors.1]);
            *frame = self
                .settle
                .push(self.strength.push(out, self.boost))
                .map(|x| x.clamp(-1.0, 1.0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boost_preserves_silence_on_the_other_actuator() {
        let mut normal = UsbFeel::new(1.0);
        let mut boosted = UsbFeel::new(3.25);
        let mut a = [[0.01, 0.0]; 2048];
        let mut b = a;
        normal.apply(&mut a, 1.0, (0.0, 0.0));
        boosted.apply(&mut b, 1.0, (0.0, 0.0));
        assert!(b.iter().all(|v| v[1] == 0.0));
        let base = a.iter().map(|v| v[0].abs()).sum::<f32>();
        let raised = b.iter().map(|v| v[0].abs()).sum::<f32>();
        assert!(base > 0.0 && (raised / base - 3.25).abs() < 0.001);
    }

    #[test]
    fn reset_discards_the_delayed_effect_and_motor_tail() {
        let mut usb = UsbFeel::new(10.0);
        let mut frames = [[0.1, -0.1]; 1024];
        usb.apply(&mut frames, 2.0, (0.25, 0.1));
        assert!(usb.draining());
        assert!(frames.iter().flatten().any(|v| v.abs() > 0.01));
        usb.reset();
        frames.fill([0.0; 2]);
        usb.apply(&mut frames, 1.0, (0.0, 0.0));
        assert!(!usb.draining());
        assert!(frames.iter().flatten().all(|&x| x == 0.0));
    }

    #[test]
    fn the_chain_is_opt_in() {
        assert!(!parse_enabled(None, 1.0));
        assert!(parse_enabled(None, 7.75));
        assert!(parse_enabled(Some("1"), 1.0));
        assert!(parse_enabled(Some(" On "), 1.0));
        assert!(!parse_enabled(Some("0"), 10.0));
        assert!(!parse_enabled(Some("off"), 10.0));
        assert!(!parse_enabled(Some("maybe"), 1.0));
    }

    #[test]
    fn boost_words_and_numbers() {
        assert_eq!(parse_boost(None), 1.0);
        assert_eq!(parse_boost(Some("max")), 10.0);
        assert_eq!(parse_boost(Some(" High ")), 7.75);
        assert_eq!(parse_boost(Some("4")), 4.0);
        assert_eq!(parse_boost(Some("40")), 10.0);
        assert_eq!(parse_boost(Some("nonsense")), 1.0);
    }

    #[test]
    fn stronger_keeps_full_at_full_and_order() {
        for s in [1.0, 3.25, 10.0] {
            assert!((level(1.0, s) - 1.0).abs() < 1e-5 || s == 1.0);
            let mut last = 0.0;
            for i in 0..=100 {
                let y = level(i as f32 / 100.0, s);
                assert!(y >= last - 1e-6 && y <= 1.0 + 1e-6, "{s} {i} {y}");
                last = y;
            }
        }
        assert!((level(0.04, 10.0) - 0.4).abs() < 1e-5);
    }

    #[test]
    fn the_band_never_goes_past_full_and_runs_out() {
        let mut band = Band::new();
        // A loud engine tone (far past full) and a motor at once.
        let mut most = 0f32;
        for i in 0..48_000 {
            let x =
                3.0 * (std::f64::consts::TAU * 400.0 * f64::from(i) / f64::from(RATE)).sin() as f32;
            let out = band.push([x, x], [0.5, 0.0]);
            most = most.max(out[0].abs()).max(out[1].abs());
            assert!(out.iter().all(|v| v.is_finite() && v.abs() <= 1.0));
        }
        assert!(most > 0.5, "{most}");
        assert!(band.busy());
        for _ in 0..(TAIL + 4800) {
            band.push([0.0; 2], [0.0; 2]);
        }
        assert!(!band.busy());
    }
}
