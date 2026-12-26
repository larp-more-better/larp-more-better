//! Optional Streamline driving correction. Use the title-thread pose already
//! captured for this dispatch. No present-thread entity reads or GPU readback.
use super::{FgCameraMode, OnceLock, View};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

static DRIVER: OnceLock<fn() -> bool> = OnceLock::new();

pub fn set_driver_source(read: fn() -> bool) {
    let _ = DRIVER.set(read);
}

fn mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| {
        let value = match (
            super::fg_camera_mode(),
            std::env::var("LARP_DRIVE_FG").as_deref(),
        ) {
            (FgCameraMode::Projection, Ok("2")) => 2,
            (FgCameraMode::Projection, Ok("1")) => 1,
            _ => 0,
        };
        tracing::info!(
            mode = value,
            "DriveFG Orbit: 0 stock, 1 translation, 2 rotation + translation"
        );
        value
    })
}

fn enabled() -> bool {
    mode() != 0
}

type Axis = [f64; 3];
fn dot(a: Axis, b: Axis) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: Axis, b: Axis) -> Axis {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn unit(v: Axis) -> Option<Axis> {
    let n = dot(v, v);
    (0.95..=1.05).contains(&n).then(|| v.map(|a| a / n.sqrt()))
}

// The title basis may be reflected (left-handed camera). Keep its handedness
// while removing f32 roundoff before using transpose as inverse.
fn basis(view: &View) -> Option<[Axis; 3]> {
    let axis = |i: usize| std::array::from_fn(|k| view.to_world[i][k]);
    let x = unit(axis(0))?;
    let y = unit(axis(1))?;
    let z = unit(axis(2))?;
    let normal = unit(cross(x, y))?;
    let alignment = dot(normal, z);
    if alignment.abs() < 0.999 {
        return None;
    }
    Some([x, cross(normal, x), normal.map(|v| v * alignment.signum())])
}

fn rotation_size(view: &View) -> f64 {
    (0..3)
        .map(|i| 1.0 - view.to_world[i][i])
        .sum::<f64>()
        .max(0.0)
}

// Both rotations and eye displacement are required for a chase camera
// orbit. Use row vectors. R = B_prev * transpose(B_now), t = (p_prev -
// p_now) * transpose(B_now). Inverse translation is -t * transpose(R).
fn orbit(current: &View, prior: &View, mut projection: View) -> Option<View> {
    let original = projection;
    let current_axes = basis(current)?;
    let prior_axes = basis(prior)?;
    let delta: Axis = std::array::from_fn(|k| prior.to_world[3][k] - current.to_world[3][k]);
    let distance = dot(delta, delta).sqrt();
    if !(0.0..=6.0).contains(&distance)
        || (current.fov - prior.fov).abs() > 0.05
        || (current.aspect - prior.aspect).abs() > 0.01
    {
        return None;
    }
    let r = prior_axes.map(|axis| current_axes.map(|b| dot(axis, b)));
    if dot(cross(r[0], r[1]), r[2]) < 0.9999 {
        return None;
    }
    for i in 0..3 {
        for j in 0..3 {
            projection.to_world[i][j] = r[i][j];
            projection.from_world[j][i] = r[i][j];
        }
    }
    // trace(R) = 1 + 2 cos(angle). Reject camera cuts over 35 degrees
    // per rendered frame; retain quick stick pans beyond v1's ~8 degrees.
    let spin = rotation_size(&projection);
    if spin > 2.0 * (1.0 - 35.0_f64.to_radians().cos()) {
        return None;
    }
    if spin < 1e-10 {
        return translation(current, prior, original);
    }
    // During an orbit use all translation, even at low vehicle speed.
    // Otherwise the camera rotates around its eye instead of the car.
    let offset = current_axes.map(|axis| dot(delta, axis));
    for i in 0..3 {
        projection.to_world[3][i] = offset[i];
        projection.from_world[3][i] = -dot(offset, r[i]);
    }
    Some(projection)
}

pub(super) fn previous_eye(current: &View, prior: &View, projection: View) -> Option<View> {
    if mode() == 2 {
        orbit(current, prior, projection)
    } else {
        translation(current, prior, projection)
    }
}

pub(super) fn driving() -> bool {
    enabled() && DRIVER.get().is_some_and(|read| read())
}

// Positions and basis from validated, matching title views. Retain the projection
// lens and origin. Express the previous eye relative to the present eye in
// current camera coordinates. No absolute world coordinates in the f32 matrices.
fn translation(current: &View, prior: &View, mut projection: View) -> Option<View> {
    let delta: [f64; 3] = std::array::from_fn(|i| prior.to_world[3][i] - current.to_world[3][i]);
    let dot = |a: &[f64], b: &[f64]| (0..3).map(|i| a[i] * b[i]).sum::<f64>();
    let distance = dot(&delta, &delta).sqrt();
    // Reject cuts, rapid camera orbits and sudden zooms. Fade in at low
    // speeds so small changes from idle camera movement stay in Projection.
    if !(0.05..=6.0).contains(&distance)
        || (current.fov - prior.fov).abs() > 0.05
        || (current.aspect - prior.aspect).abs() > 0.01
        || (0..3).any(|i| dot(&prior.to_world[i], &current.to_world[i]) < 0.99)
    {
        return None;
    }
    let t = ((distance - 0.05) / 0.30).min(1.0);
    let gain = t * t * (3.0 - 2.0 * t);
    for i in 0..3 {
        let displacement = gain * dot(&delta, &current.to_world[i]);
        projection.to_world[3][i] = displacement;
        projection.from_world[3][i] = -displacement;
    }
    Some(projection)
}

pub(super) fn report(driver: bool, valid: bool, correction: Option<&View>) {
    if !enabled() || !driver {
        return;
    }
    let used = correction.is_some();
    let rotated = correction.is_some_and(|v| rotation_size(v) > 1e-10);
    static ROTATED: AtomicU64 = AtomicU64::new(0);
    let pans = ROTATED.fetch_add(rotated as u64, Relaxed) + rotated as u64;
    static FRAMES: AtomicU64 = AtomicU64::new(0);
    static VALID: AtomicU64 = AtomicU64::new(0);
    static ACTIVE: AtomicU64 = AtomicU64::new(0);
    let frames = FRAMES.fetch_add(1, Relaxed) + 1;
    let valid = VALID.fetch_add(valid as u64, Relaxed) + valid as u64;
    let active = ACTIVE.fetch_add(used as u64, Relaxed) + used as u64;
    if frames == 1 || (rotated && pans == 1) || (used && active == 1) || frames.is_multiple_of(300)
    {
        tracing::info!(
            frames,
            valid,
            active,
            pans,
            "DriveFG Orbit: driver frames, valid poses, corrected pairs, rotating pairs"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::super::{FG_IDENTITY, fg_reprojection, mul};
    use super::*;

    fn lens() -> View {
        View::projection_only([0.15, 10000.0], 0.66, [1712, 960], true).unwrap()
    }

    #[test]
    fn forward_motion_has_correct_sign_and_inverse_for_reversed_z() {
        let mut prior = lens();
        prior.to_world[3] = [3600.0, -1290.0, 4210.0, 1.0];
        let mut now = prior;
        now.to_world[3][2] += 1.5;
        let old = previous_eye(&now, &prior, lens()).unwrap();
        assert_eq!(old.to_world[3], [0.0, 0.0, -1.5, 1.0]);
        let [a, b] = fg_reprojection(&lens(), Some(&old), false);
        let a = a.map(|r| r.map(f64::from));
        let b = b.map(|r| r.map(f64::from));
        for (i, row) in mul(&a, &b).iter().enumerate() {
            for (j, x) in row.iter().enumerate() {
                assert!((x - if i == j { 1.0 } else { 0.0 }).abs() < 1.0e-5);
            }
        }
        // A static road point at z=6 is farther away in the previous frame.
        let point = [0.0, -1.0, 6.0, 1.0];
        let clip = mul(&[point; 4], &lens().to_clip);
        let p = mul(&clip, &a)[0];
        assert!((p[3] - 7.5).abs() < 1.0e-5);
        assert!(p[1].abs() / p[3] < clip[0][1].abs() / clip[0][3]);
        assert_eq!(fg_reprojection(&lens(), Some(&old), true), [FG_IDENTITY; 2]);
    }

    #[test]
    fn rejects_idle_cuts_invalid_and_orbit() {
        for step in [0.0, 0.03, 6.1, f64::NAN, f64::INFINITY] {
            let mut now = lens();
            now.to_world[3][2] = step;
            assert!(previous_eye(&now, &lens(), lens()).is_none());
        }
        let mut now = lens();
        now.to_world[3][2] = 1.0;
        now.to_world[2][2] = -1.0;
        assert!(previous_eye(&now, &lens(), lens()).is_none());
        now.to_world[2][2] = 1.0;
        now.fov += 0.1;
        assert!(previous_eye(&now, &lens(), lens()).is_none());
    }

    #[test]
    fn local_direction_and_low_speed_fade() {
        let mut prior = lens();
        prior.to_world.swap(0, 2);
        prior.to_world[0][2] = -1.0;
        let mut now = prior;
        now.to_world[3][0] = 0.2;
        let p = previous_eye(&now, &prior, lens()).unwrap();
        assert!((p.to_world[3][2] + 0.1).abs() < 1e-8);
        assert_eq!(p.to_world[3][0], 0.0);
        assert_eq!(p.to_clip, lens().to_clip);
    }

    // A reflected title camera pitched and yawed around the same fixed
    // point on the car. The point should stay centered through the orbit.
    fn chase(yaw: f64, pitch: f64, radius: f64) -> View {
        let mut view = lens();
        let (sy, cy) = yaw.to_radians().sin_cos();
        let (sp, cp) = pitch.to_radians().sin_cos();
        let right = [cy, 0.0, sy];
        let up = [-sy * sp, cp, cy * sp];
        let forward = [sy * cp, sp, -cy * cp];
        let target = [5072.1, 300.4, -8210.2];
        for (i, axis) in [right, up, forward].into_iter().enumerate() {
            view.to_world[i][..3].copy_from_slice(&axis);
            for k in 0..3 {
                view.from_world[k][i] = axis[k];
            }
        }
        let eye: Axis = std::array::from_fn(|k| target[k] - radius * forward[k]);
        view.to_world[3][..3].copy_from_slice(&eye);
        view.from_world[3] = [-dot(eye, right), -dot(eye, up), -dot(eye, forward), 1.0];
        view
    }

    #[test]
    fn orbit_keeps_chase_target_centered_in_both_directions() {
        let a = chase(42.0, -11.0, 7.0);
        for (dy, dp) in [(13.0, 0.0), (-12.0, 7.0), (0.0, -10.0), (0.12, 0.08)] {
            let b = chase(42.0 + dy, -11.0 + dp, 7.0);
            let old = orbit(&b, &a, lens()).unwrap();
            let center = mul(&[[0.0, 0.0, 7.0, 1.0]; 4], &lens().to_clip);
            let transforms = fg_reprojection(&lens(), Some(&old), false);
            for m in transforms {
                let clip = mul(&center, &m.map(|r| r.map(f64::from)))[0];
                assert!((clip[0] / clip[3]).abs() * 1280.0 < 0.001);
                assert!((clip[1] / clip[3]).abs() * 720.0 < 0.001);
            }
            // Independently compare against full camera reprojection for
            // off-axis points as well as the centered chase target.
            let actual = lens().clip_to_clip_of(&old);
            let expected = b.clip_to_clip_of(&a);
            for i in 0..4 {
                for j in 0..4 {
                    assert!((actual[i][j] - expected[i][j]).abs() < 1.0e-8);
                }
            }
        }
    }

    #[test]
    fn orbit_handles_stationary_eye_and_rejects_camera_cuts() {
        let a = chase(0.0, 0.0, 0.0);
        let b = chase(16.0, 0.0, 0.0);
        assert!(translation(&b, &a, lens()).is_none());
        let old = orbit(&b, &a, lens()).unwrap();
        assert!(rotation_size(&old) > 0.01);
        assert_eq!(old.to_world[3], [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(fg_reprojection(&lens(), Some(&old), true), [FG_IDENTITY; 2]);
        assert!(orbit(&chase(40.0, 0.0, 0.0), &a, lens()).is_none());
        assert!(orbit(&chase(0.0, 0.0, 10.0), &a, lens()).is_none());
        let mut corrupt = b;
        corrupt.to_world[0][1] = f64::NAN;
        assert!(orbit(&corrupt, &a, lens()).is_none());
        assert!(orbit(&a, &lens(), lens()).is_none());
    }

    #[test]
    fn orbit_matches_v1_exactly_on_straights() {
        let a = chase(15.0, 6.0, 5.0);
        for x in [0.0, 0.01, 0.18, 1.5, 4.5] {
            let mut b = a;
            b.to_world[3][0] += x;
            let project = |v: Option<View>| fg_reprojection(&lens(), v.as_ref(), false);
            assert_eq!(
                project(translation(&b, &a, lens())),
                project(orbit(&b, &a, lens()))
            );
        }
    }
}
