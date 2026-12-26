//! DualSense/Edge full input reports, independent of buttons, rumble and triggers.
//! Wire layouts: Linux drivers/hid/hid-playstation.c (dualsense_input_report,
//! dualsense_get_calibration_data); units/axes match SDL_hidapi_ps5.c
//! (HIDAPI_DriverPS5_LoadCalibrationData / ApplyCalibrationData). The raw
//! Sony pitch/yaw/roll and accelerometer x/y/z already have SDL's signs.
use std::time::{Duration, Instant};

pub(super) type Sample = (Instant, [f32; 3], [f32; 3], bool);
const G: f32 = 9.80665;
const AGE_LIMIT: Duration = Duration::from_millis(100);

#[derive(Clone, Copy)]
pub(super) struct Calibration {
    bias: [f32; 6],
    scale: [f32; 6],
}

impl Default for Calibration {
    fn default() -> Self {
        Self {
            bias: [0.; 6],
            scale: [
                1_f32.to_radians() / 16.,
                1_f32.to_radians() / 16.,
                1_f32.to_radians() / 16.,
                G / 8192.,
                G / 8192.,
                G / 8192.,
            ],
        }
    }
}

fn i16_at(report: &[u8], at: usize) -> i16 {
    i16::from_le_bytes([report[at], report[at + 1]])
}

impl Calibration {
    /// Report 0x05 was already read to put this device in full-report mode.
    /// Broken or partial factory reports use SDL's nominal conversion; no
    /// divide by zero and no partially calibrated coordinate frame.
    pub(super) fn from_feature(report: &[u8]) -> Self {
        let nominal = Self::default();
        if report.len() < 35 || report[0] != 0x05 {
            return nominal;
        }
        let get = |p| f32::from(i16_at(report, p));
        let speed = get(19) + get(21);
        let mut out = nominal;
        for a in 0..3 {
            out.bias[a] = get(1 + 2 * a);
            out.scale[a] = (speed / (get(7 + 4 * a) - get(9 + 4 * a))).to_radians();
            let (max, min) = (get(23 + 4 * a), get(25 + 4 * a));
            out.bias[a + 3] = max - ((max - min) / 2.).trunc();
            out.scale[a + 3] = (2. * G) / (max - min);
        }
        for a in 0..6 {
            let ratio = out.scale[a] / nominal.scale[a];
            if out.bias[a].abs() > 1024. || !(0.5..=1.5).contains(&ratio) {
                return nominal;
            }
        }
        out
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Raw {
    tick: u32,
    axes: [i16; 6],
    touched: bool,
}

impl Raw {
    pub(super) fn read(report: &[u8], bluetooth: bool, touched: bool) -> Option<Self> {
        // BT's compact 0x01 contains sticks/buttons only; do not synthesize
        // motion from its padding. Require a complete full report on either bus.
        let p = match (report.first().copied(), bluetooth, report.len()) {
            (Some(0x01), false, 64..) => 1,
            (Some(0x31), true, 78..) => 2,
            _ => return None,
        };
        Some(Self {
            tick: u32::from_le_bytes(report[p + 27..p + 31].try_into().unwrap()),
            axes: std::array::from_fn(|a| i16_at(report, p + 15 + 2 * a)),
            touched,
        })
    }
}

/// Owned by one HID connection (not by a player slot or a physical MAC).
/// Keep receipt and estimated sampling times separate: packets buffered while
/// a previous rumble write was delayed must not look like post-aim motion.
#[derive(Default)]
pub(super) struct Latest {
    frame: Option<(Instant, Instant, Raw)>,
}

impl Latest {
    pub(super) fn update(&mut self, now: Instant, raw: Option<Raw>) {
        let Some(next) = raw else {
            self.frame = None;
            return;
        };
        let mut sampled = now;
        if let Some((received, prev_sampled, before)) = self.frame {
            // Sony's 32-bit timestamp ticks at 3 MHz. A wrap is forward motion;
            // duplicate or late packets must not refresh a live stream.
            let step = next.tick.wrapping_sub(before.tick);
            if step == 0
                || (step > i32::MAX as u32 && now.saturating_duration_since(received) < AGE_LIMIT)
            {
                return;
            }
            if step <= i32::MAX as u32 {
                // Follow sensor time with at most 0.1% drift correction toward
                // wall time; never date a sample later than it arrived. A
                // delayed queued report may legitimately predate the aim gate.
                let ns = u64::from(step) * 1000 / 3;
                let delta = Duration::from_nanos(ns + ns / 1000);
                sampled = (prev_sampled + delta).min(now);
            }
        }
        self.frame = Some((now, sampled, next));
    }

    pub(super) fn sample(&self, now: Instant, cal: &Calibration) -> Option<Sample> {
        let (_, when, raw) = self.frame?;
        if now.saturating_duration_since(when) >= AGE_LIMIT {
            return None;
        }
        let axis = |i: usize| (f32::from(raw.axes[i]) - cal.bias[i]) * cal.scale[i];
        Some((
            when,
            std::array::from_fn(axis),
            std::array::from_fn(|i| axis(i + 3)),
            raw.touched,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(bt: bool, tick: u32, axes: [i16; 6]) -> Vec<u8> {
        let mut r = vec![0; if bt { 78 } else { 64 }];
        r[0] = if bt { 0x31 } else { 0x01 };
        let base = if bt { 2 } else { 1 };
        for (i, a) in axes.into_iter().enumerate() {
            r[base + 15 + i * 2..base + 17 + i * 2].copy_from_slice(&a.to_le_bytes());
        }
        r[base + 27..base + 31].copy_from_slice(&tick.to_le_bytes());
        r
    }
    fn nominal() -> Vec<u8> {
        let mut f = vec![0; 41];
        f[0] = 5;
        for (i, v) in [
            40i16, -80, 16, 1024, -1024, 1024, -1024, 1024, -1024, 64, 64, 8292, -8092, 8192,
            -8192, 8192, -8192,
        ]
        .into_iter()
        .enumerate()
        {
            f[1 + i * 2..3 + i * 2].copy_from_slice(&v.to_le_bytes());
        }
        f
    }
    fn near(a: f32, b: f32) {
        assert!((a - b).abs() < 0.00005, "{a} vs {b}");
    }

    #[test]
    fn full_usb_bt_agree_on_units_orientation_and_sensor_clock() {
        for bt in [false, true] {
            let r = frame(bt, 0xfedcba98, [1440, -720, 160, 0, 8192, -4096]);
            let raw = Raw::read(&r, bt, true).unwrap();
            assert_eq!(raw.tick, 0xfedcba98);
            let now = Instant::now();
            let mut latest = Latest::default();
            latest.update(now, Some(raw));
            let (when, g, a, touch) = latest.sample(now, &Calibration::default()).unwrap();
            assert_eq!(when, now);
            assert!(touch);
            near(g[0], 90_f32.to_radians());
            near(g[1], (-45_f32).to_radians());
            near(g[2], 10_f32.to_radians());
            near(a[0], 0.);
            near(a[1], G);
            near(a[2], -G * 0.5);
            assert!(Raw::read(&r, !bt, true).is_none());
            assert!(Raw::read(&r[..r.len() - 1], bt, true).is_none());
        }
        assert!(Raw::read(&[0x01; 78], true, false).is_none());
    }
    #[test]
    fn factory_biases_and_invalid_calibration() {
        let now = Instant::now();
        let mut latest = Latest::default();
        latest.update(
            now,
            Raw::read(&frame(false, 1, [40, -80, 16, 100, 8192, 0]), false, false),
        );
        let (_, g, a, _) = latest
            .sample(now, &Calibration::from_feature(&nominal()))
            .unwrap();
        assert_eq!(g, [0.; 3]);
        near(a[0], 0.);
        near(a[1], G);
        let mut zero_range = nominal();
        zero_range[7..11].fill(0);
        let mut bad_bias = nominal();
        bad_bias[1..3].copy_from_slice(&2000i16.to_le_bytes());
        for f in [vec![], vec![5; 20], vec![0; 41], zero_range, bad_bias] {
            assert_eq!(
                Calibration::from_feature(&f).scale,
                Calibration::default().scale
            );
        }
        let mut f = nominal();
        f[19..21].copy_from_slice(&96i16.to_le_bytes());
        let cal = Calibration::from_feature(&f);
        near(cal.scale[2], 1.25 * Calibration::default().scale[2]);
    }
    #[test]
    fn delayed_usb_queue_preserves_real_time_instead_of_replaying_after_aim() {
        let t = Instant::now();
        let g = Calibration::default();
        let mut latest = Latest::default();
        let read = |n| Raw::read(&frame(false, n, [0; 6]), false, false);
        latest.update(t, read(1450));
        // A 90ms wait on unrelated output. The next queued IMU report is
        // genuinely only 4 ms newer, i.e. from BEFORE the current aim gate.
        let arrived = t + Duration::from_millis(90);
        latest.update(arrived, read(13450));
        let sampled = latest.sample(arrived, &g).unwrap().0;
        assert!(sampled >= t + Duration::from_millis(4));
        assert!(sampled <= t + Duration::from_micros(4005));
        assert!(arrived.duration_since(sampled) > Duration::from_millis(50));
        // The next current hardware timestamp catches up without replaying
        // any phantom interval from the queued sample.
        latest.update(arrived, read(271450));
        assert_eq!(latest.sample(arrived, &g).unwrap().0, arrived);
    }
    #[test]
    fn duplicate_late_or_stale_samples_are_not_new_input() {
        let now = Instant::now();
        let after = |ms| now + Duration::from_millis(ms);
        let read = |n| Raw::read(&frame(true, n, [0; 6]), true, false);
        let mut latest = Latest::default();
        let cal = Calibration::default();
        latest.update(now, read(u32::MAX - 1));
        latest.update(after(1), read(2998));
        latest.update(after(9), read(2998));
        latest.update(after(10), read(3));
        assert_eq!(latest.sample(after(20), &cal).unwrap().0, after(1));
        assert!(latest.sample(after(101), &cal).is_none());
        latest.update(after(110), read(4));
        assert_eq!(latest.sample(after(111), &cal).unwrap().0, after(110));
        latest.update(after(114), None);
        assert!(latest.sample(after(114), &cal).is_none());
    }
}
