//! Custom camera math ported from MagicBeanDev/Longshot, PR #699:
//! host/gyro_aim.h, gyro_aim.c, hos_motion.h and pad_sdl.c (GPL-3.0).
//! The orientation filter in hos_motion.h credits the yuzu Emulator Project
//! (2020, GPL-2.0-or-later) and Eden Emulator Project (2026, GPL-3.0-or-later).
//! See https://git.magicbean.dev/MagicBeanDev/Longshot/pulls/699 .
//!
//! One tracker per physical sensor. Inputs use SDL's unaltered sensor axes;
//! output is camera displacement in radians, positive right/up. This operates
//! on sensor time, not on the game's framerate or stick deadzone.

type V3 = [f32; 3];
const G: f32 = 9.80665;
const TAU: f32 = std::f32::consts::TAU;

fn norm(a: V3) -> f32 {
    (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt()
}

fn game_axes([x, y, z]: V3) -> V3 {
    [x, -z, y] // controller right, top edge, out of face
}

#[derive(Debug, Clone)]
struct Orientation {
    q: [f32; 4],
    accel_only: bool,
    integral: V3,
    error: V3,
    rest_count: u32,
}
impl Default for Orientation {
    fn default() -> Self {
        Self {
            q: [0.0, 0.0, -1.0, 0.0],
            accel_only: true,
            integral: [0.0; 3],
            error: [0.0; 3],
            rest_count: 0,
        }
    }
}
impl Orientation {
    // Third column of Longshot's direction matrix (the controller's axes dotted with world up).
    fn up(&self) -> [f64; 3] {
        let [qy, qx, qw, qz] = self.q;
        [
            (-2.0 * (qx * qz - qw * qy)) as f64,
            (-2.0 * (qy * qz + qw * qx)) as f64,
            (1.0 - 2.0 * (qx * qx + qy * qy)) as f64,
        ]
    }
    fn advance(&mut self, a: V3, g: V3, dt: f32, settle: bool) {
        let [x, y, z, w] = self.q;
        let alen = norm(a);
        let mut v = if self.accel_only || settle {
            [0.0; 3]
        } else {
            [g[1] * TAU, -g[0] * TAU, -g[2] * TAU]
        };
        if (0.75..=1.25).contains(&alen) || settle {
            let (ax, ay, az) = (-a[0] / alen, a[1] / alen, -a[2] / alen);
            let (vx, vy, vz) = (
                2.0 * (x * z - w * y),
                2.0 * (w * x + y * z),
                w * w - x * x - y * y + z * z,
            );
            self.error = [az * vx - ax * vz, ay * vz - az * vy, ax * vy - ay * vx];
            if !settle {
                if norm(self.error) >= 0.05 {
                    for (i, e) in self.integral.iter_mut().zip(self.error) {
                        *i += e;
                    }
                } else {
                    self.integral = [0.0; 3];
                }
            }
            let (kp, ki) = if settle {
                (10., 5.)
            } else if self.accel_only {
                (35., 10.)
            } else {
                (1., 1.)
            };
            for (axis, vel) in v.iter_mut().enumerate() {
                *vel += kp * 0.3 * self.error[axis] + ki * 0.005 * self.integral[axis];
            }
        }
        let [gy, gx, gz] = v;
        let half = 0.5 * dt;
        // Eden's integration updates the scalar component before the vector.
        let nw = w + (-x * gx - y * gy - z * gz) * half;
        let nx = x + (nw * gx + y * gz - z * gy) * half;
        let ny = y + (nw * gy - x * gz + z * gx) * half;
        let nz = z + (nw * gz + x * gy - y * gx) * half;
        let n = (nw * nw + nx * nx + ny * ny + nz * nz).sqrt();
        if n > 0.0 {
            self.q = [nx / n, ny / n, nz / n, nw / n];
        }
    }
    fn update(&mut self, a: V3, mut g: V3, dt: f32) {
        if norm(g) < 0.007 {
            g = [0.0; 3];
        } else {
            self.accel_only = false;
        }
        if norm(self.error) >= 0.1 && !self.accel_only {
            if norm(g) < 0.05 && norm(a) > 0.9 && norm(a) < 1.1 && a[2] <= -0.9 {
                self.rest_count += 1;
                if self.rest_count > 900 {
                    self.q = [0., 0., -1., 0.];
                    self.integral = [0.; 3];
                    for _ in 0..100 {
                        if norm(self.error) < 0.01 {
                            break;
                        }
                        self.advance(a, g, 0.015, true);
                    }
                    self.rest_count = 0;
                }
            } else {
                self.rest_count = 0;
            }
        }
        if dt > 0. && dt <= 0.1 {
            self.advance(a, g, dt, false);
        }
    }
}

#[derive(Clone, Debug, Default)]
struct RestBias {
    ready: bool,
    gyro_mean: V3,
    accel_mean: V3,
    gyro_var: f32,
    accel_var: f32,
    accel_mag: f32,
    still: f32,
    learned: f32,
    value: V3, // turns/second in game axes
}
impl RestBias {
    fn observe(&mut self, g: V3, a: V3, dt: f32) {
        if !self.ready {
            self.ready = true;
            self.gyro_mean = g;
            self.accel_mean = a;
            self.gyro_var = 0.01;
            self.accel_var = 0.01;
            self.accel_mag = norm(a);
        } else if dt > 0. {
            let k = dt / (0.2 + dt);
            let (mut gv, mut av) = (0., 0.);
            for i in 0..3 {
                let dg = (g[i] - self.gyro_mean[i]) * TAU;
                let da = a[i] - self.accel_mean[i];
                self.gyro_mean[i] += (g[i] - self.gyro_mean[i]) * k;
                self.accel_mean[i] += da * k;
                gv += dg * dg;
                av += da * da;
            }
            self.gyro_var += (gv - self.gyro_var) * k;
            self.accel_var += (av - self.accel_var) * k;
            self.accel_mag += (norm(a) - self.accel_mag) * k;
        }
        let still = self.gyro_var < 0.015 * 0.015
            && self.accel_var < 0.0173 * 0.0173
            && self.accel_mag > 0.9
            && self.accel_mag < 1.1;
        self.still = if still { self.still + dt } else { 0. };
        if self.still >= 0.5 && dt > 0. {
            let k = dt / ((if self.learned < 2. { 0.25 } else { 3.0 }) + dt);
            for (i, v) in self.value.iter_mut().enumerate() {
                *v += (self.gyro_mean[i] - *v) * k;
            }
            self.learned += dt;
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct Tracker {
    orientation: Orientation,
    bias: RestBias,
    space: Option<u8>,
    laser_elevation: Option<f64>,
}

fn project(space: u8, w: [f64; 3], up: [f64; 3]) -> ([f64; 2], f64) {
    let n = (up[0] * up[0] + up[1] * up[1] + up[2] * up[2]).sqrt();
    let [a, b, c] = if n > 0. {
        up.map(|k| k / n)
    } else {
        [0., 0., 1.]
    };
    let [x, y, z] = w;
    let p = match space {
        1 => {
            let flat = a.hypot(c);
            let pitch = if flat > 1e-6 {
                (x * c - z * a) / flat
            } else {
                let d = b * b + c * c;
                (x * d - a * (y * b + z * c)) / d.sqrt()
            };
            [-(x * a + y * b + z * c), pitch]
        }
        2 => [-z, x],
        3 => [y, x],
        4 => [y - z, x],
        5 => {
            let flat2 = a * a + c * c;
            [
                if flat2 > 1e-12 {
                    -(x * a + z * c) / flat2
                } else {
                    0.
                },
                0.,
            ]
        }
        _ => {
            let vertical = y * b + z * c;
            [-(2. * vertical.abs()).min(y.hypot(z)).copysign(vertical), x]
        }
    };
    (
        p,
        if space == 5 {
            b.clamp(-1., 1.).asin()
        } else {
            0.
        },
    )
}

impl Tracker {
    /// Drop camera samples across ownership, pause/focus or selection changes;
    /// do not discard orientation and learned sensor bias on an ordinary aim toggle.
    pub(super) fn reset_baseline(&mut self) {
        self.space = None;
        self.laser_elevation = None;
    }
    /// Install a completed calibration, measured in rad/s in SDL coordinates.
    pub(super) fn set_bias(&mut self, mean_sdl: V3) {
        if !mean_sdl.iter().all(|n| n.is_finite()) {
            return;
        }
        self.bias = RestBias {
            value: game_axes(mean_sdl).map(|r| r / TAU),
            learned: 2.,
            ..Default::default()
        };
        self.reset_baseline();
    }
    /// 0 Player, 1 World, 2 Local yaw, 3 Local roll, 4 Local yaw+roll, 5 Laser.
    /// An interrupted reading is a baseline, not a large accumulated camera turn.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn step(
        &mut self,
        space: u8,
        gyro: V3,
        accel: V3,
        dt: f32,
        deadzone: f32,
        tighten: f32,
        paused: bool,
    ) -> [f32; 2] {
        if !gyro.iter().chain(accel.iter()).all(|v| v.is_finite())
            || !dt.is_finite()
            || !deadzone.is_finite()
            || !tighten.is_finite()
        {
            self.reset_baseline();
            return [0.; 2];
        }
        let space = if space <= 5 { space } else { 0 };
        let elapsed = if (0.0..=0.1).contains(&dt) { dt } else { 0. };
        let a = game_axes(accel).map(|r| (-r / G).clamp(-7., 7.));
        let g = game_axes(gyro).map(|r| r / TAU);
        self.bias.observe(g, a, elapsed);
        let corrected = std::array::from_fn::<_, 3, _>(|i| g[i] - self.bias.value[i]);
        self.orientation
            .update(a, corrected.map(|r| r.clamp(-5., 5.)), elapsed);
        let (p, elevation) = project(
            space,
            corrected.map(|r| f64::from(r) * std::f64::consts::TAU),
            self.orientation.up(),
        );
        let seconds = if dt > 0. && dt <= 0.05 && self.space == Some(space) {
            f64::from(dt)
        } else {
            0.
        };
        self.space = Some(space);
        let laser_pitch = if space == 5 {
            self.laser_elevation
                .replace(elevation)
                .map_or(0., |prev| elevation - prev)
        } else {
            self.laser_elevation = None;
            0.
        };
        if paused || seconds == 0. {
            return [0.; 2];
        }
        if space == 5 {
            return [(p[0] * seconds) as f32, laser_pitch as f32];
        }
        let speed = p[0].hypot(p[1]).to_degrees();
        let dz = f64::from(deadzone);
        let mut keep = if dz <= 0. {
            1.
        } else if speed > dz {
            (speed - dz) / speed
        } else {
            0.
        };
        let left = speed * keep;
        if tighten > 0. {
            keep *= (left / f64::from(tighten)).min(1.);
        }
        p.map(|v| (v * keep * seconds) as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const FLAT: V3 = [0., G, 0.];
    fn near(actual: f64, expected: f64, tolerance: f64) {
        assert!(
            (actual - expected).abs() <= tolerance,
            "{actual} differs from {expected}"
        );
    }

    #[test]
    fn world_yaw_is_horizontal_at_90_degree_controller_roll() {
        // Controller's right edge points straight up; turning about true up must not pitch.
        let (w, _) = project(1, [1., 0., 0.], [1., 0., 0.]);
        assert_eq!(w, [-1., 0.]);
        // The top edge points straight up: stable pitch fallback, laser has no azimuth.
        assert_eq!(project(1, [0.5, 1., -0.2], [0., 1., 0.]).0, [-1., 0.5]);
        near(project(5, [1., 0., 5.], [0., -1., 0.]).0[0], 0., 0.);
    }
    #[test]
    fn player_relax_is_limited_to_local_combined_rate() {
        assert_eq!(project(0, [0.3, 0., 2.], [0., 0., 1.]).0, [-2., 0.3]);
        let (p, _) = project(0, [0.3, 2., 0.], [0., 0.1, 0.995]);
        near(p[0], -0.4 / f64::hypot(0.1, 0.995), 1e-10);
    }
    #[test]
    fn local_axes_use_sdl_sensor_coordinates() {
        let sample = [0.4, -0.7, -0.2];
        for (space, yaw) in [(2, 0.7), (3, 0.2), (4, 0.9)] {
            let mut t = Tracker::default();
            assert_eq!(t.step(space, sample, FLAT, 0.01, 0., 0., false), [0.; 2]);
            let d = t.step(space, sample, FLAT, 0.01, 0., 0., false);
            near(d[0] as f64, yaw * 0.01, 1e-8);
            near(d[1] as f64, 0.004, 1e-8);
        }
    }
    #[test]
    fn deadzone_removes_magnitude_before_tightening() {
        let mut t = Tracker::default();
        let g = [0., -4f32.to_radians(), 0.];
        t.step(2, g, FLAT, 0.01, 0., 0., false);
        let v = t.step(2, g, FLAT, 0.01, 2., 4., false);
        near(v[0] as f64, 0.01 * 1f64.to_radians(), 1e-9);
        assert_eq!(t.step(2, g, FLAT, 0.01, 5., 4., false), [0.; 2]);
    }
    #[test]
    fn laser_ignores_soft_zones_and_never_jumps_after_a_pause() {
        let mut t = Tracker::default();
        for _ in 0..10 {
            assert_eq!(
                t.step(5, [0.1, -0.5, 0.], FLAT, 0.01, 100., 100., true),
                [0.; 2]
            );
        }
        let d = t.step(5, [0.1, -0.5, 0.], FLAT, 0.01, 100., 100., false);
        assert!(d[0] > 0.004 && d[0] < 0.006);
        assert!(d[1] > 0. && d[1] < 0.002);
    }
    #[test]
    fn fresh_reading_after_gap_focus_space_or_bad_input_never_turns() {
        let mut t = Tracker::default();
        let g = [0.1, 0.2, 0.3];
        t.step(2, g, FLAT, 0.01, 0., 0., false);
        for dt in [-0.1, 0., 0.055, 0.2, f32::NAN] {
            assert_eq!(t.step(2, g, FLAT, dt, 0., 0., false), [0.; 2]);
        }
        assert_eq!(t.step(2, g, FLAT, 0.01, 0., 0., false), [0.; 2]);
        assert_ne!(t.step(2, g, FLAT, 0.01, 0., 0., false), [0.; 2]);
        t.reset_baseline();
        assert_eq!(t.step(2, g, FLAT, 0.01, 0., 0., false), [0.; 2]);
        assert_eq!(t.step(5, g, FLAT, 0.01, 0., 0., false), [0.; 2]);
    }
    #[test]
    fn stationary_bias_is_removed_in_sdl_axes_and_survives_camera_handoffs() {
        let mut t = Tracker::default();
        let rest = [0.09, -0.02, 0.03];
        t.set_bias(rest);
        for space in 0..=5 {
            t.reset_baseline();
            for _ in 0..7 {
                assert_eq!(t.step(space, rest, FLAT, 0.008, 0., 0., false), [0.; 2]);
            }
        }
        let mut g = rest;
        g[2] -= 1.;
        t.step(3, g, FLAT, 0.008, 0., 0., false);
        near(
            t.step(3, g, FLAT, 0.008, 0., 0., false)[0] as f64,
            0.008,
            1e-8,
        );
        let mut auto = Tracker::default();
        let mut last = [0.; 2];
        for _ in 0..1200 {
            last = auto.step(4, rest, FLAT, 0.008, 0., 0., false);
        }
        assert!(last.iter().all(|d| d.abs() < 0.000002));
    }
    #[test]
    fn six_fused_space_traces_match_longshot_c_reference() {
        // Summed radians from the upstream C hos_motion_update_at, hos_motion_direction and
        // gyro_aim_step for exactly this trace, including its 50 paused samples.
        let reference = [
            [-0.6606271352, -0.8151466765],
            [-0.4859383847, -1.1644198986],
            [-0.6269389373, -0.8148543389],
            [-0.2164425661, -0.8126380968],
            [-0.8367014745, -0.8164375133],
            [-0.4876616240, -0.5345466249],
        ];
        for (space, expected) in reference.into_iter().enumerate() {
            let mut total = [0f64; 2];
            let mut t = Tracker::default();
            for i in 0..500 {
                let (g, a) = if i < 220 {
                    ([0.1, -0.5, -0.2], [0., 9.7, -1.])
                } else {
                    ([-0.4, 0.25, 0.08], [1.3, 9.6, 0.])
                };
                let d = t.step(space as u8, g, a, 0.008, 0.6, 1.5, (200..250).contains(&i));
                total[0] += f64::from(d[0]);
                total[1] += f64::from(d[1]);
            }
            near(total[0], expected[0], 2e-5);
            near(total[1], expected[1], 2e-5);
        }
    }
}
