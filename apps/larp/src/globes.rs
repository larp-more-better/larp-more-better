//! Night lighting for the globe lamp family in the 1.0.2.1 distant-light atlas.
//! Limit the high-detail lamp to the near field. When streaming is busy, the detailed
//! light can alternate in and out even while the camera is stationary.
//! Only use the static records for the distance-based replacement.
use super::{At, get};
use std::sync::Mutex;

const POOL_END_M: f32 = 850.0;
const POOL_FADE_M: f32 = POOL_END_M - 200.0;

#[inline]
fn pool_fade(distance_sq: f32) -> f32 {
    if distance_sq >= POOL_END_M * POOL_END_M {
        return 0.0;
    }
    if distance_sq <= POOL_FADE_M * POOL_FADE_M {
        return 1.0;
    }
    let v = (POOL_END_M - distance_sq.sqrt()) / (POOL_END_M - POOL_FADE_M);
    v * v * (3.0 - 2.0 * v)
}

#[repr(C, align(16))]
#[derive(Default)]
struct Vector([f32; 4]);

#[derive(Default)]
struct Tile {
    identity: [usize; 4],
    slots: Vec<u16>,
}

// The far atlas does not contain prop model IDs. Match point-light profiles
// observed on globe children (RGB, light power, preset). Exclude unpowered
// variants, spots, traffic signals and non-static lights.
fn profile(rgb: u32, power: f32, preset: u16) -> bool {
    match (rgb, preset) {
        (0xffe5f2ff, 0) => matches!(power, 64.0 | 120.0 | 218.0 | 250.0 | 500.0),
        (0xffffddcb, 0) => (power - 368.63).abs() < 0.01,
        // Amber globes on divided streets and lilac path lamps.
        (0xff0e89ff, 7) => power == 800.0,
        (0xfff2e1ff, 7) => power == 160.0,
        (0xff57a7ff, 7) => power == 636.0,
        (0xff005aff, 6) | (0xffd7fff9, 0) => power == 325.0,
        (0xfff2e1ff, 4) => power == 500.0,
        (0xffd0fff0, 0) => power == 320.0,
        (0xffb5f6ff, 0) => power == 40.0,
        _ => false,
    }
}

impl Tile {
    // All reads take place in the game's synchronous update. Cache indices
    // only. Revalidate each array on registry growth, compaction or reload.
    unsafe fn index(&mut self, data: usize, n: usize, id: usize) {
        unsafe {
            let positions = get::<usize>(data);
            let key = [data, positions, n, id];
            if self.identity == key {
                return;
            }
            self.identity = [0; 4];
            self.slots.clear();
            for a in [0, 1, 2, 6, 8, 9, 10] {
                if get::<u16>(data + 16 * a + 8) as usize != n || get::<usize>(data + 16 * a) == 0 {
                    return;
                }
            }
            let rgb = get::<usize>(data + 16);
            let power = get::<usize>(data + 32);
            let flags = get::<usize>(data + 96);
            let preset = get::<usize>(data + 128);
            let kind = get::<usize>(data + 144);
            let extra = get::<usize>(data + 160);
            for j in 0..n {
                if get::<u8>(kind + j) == 1
                    && get::<u8>(extra + j) == 0
                    && get::<u16>(flags + 2 * j) == 0
                    && profile(get(rgb + 4 * j), get(power + 4 * j), get(preset + 2 * j))
                {
                    self.slots.push(j as u16);
                }
            }
            self.identity = key;
        }
    }
}

// SAFETY: game thread only, after the build hash and game clock have been
// verified. This is the live table used by the title's LOD light renderer.
pub(super) unsafe fn draw(t: &At, night: u32) {
    if !t.globe_model || night == 0 {
        return;
    }
    static CACHE: Mutex<Vec<Tile>> = Mutex::new(Vec::new());
    unsafe {
        if get::<u8>(t.g(0x6b526ec)) != 1 {
            return;
        }
        let table = t.g(0x8982230);
        let capacity = get::<u32>(table);
        let count = get::<u32>(table + 4);
        let rows = get::<usize>(table + 8);
        if count == 0 || count > capacity || capacity > 65535 || rows == 0 {
            return;
        }
        let cam: extern "system" fn(&mut Vector) = std::mem::transmute(t.f(0x208dc20));
        let rotation: extern "system" fn(&mut Vector, i32) = std::mem::transmute(t.f(0x3ce1a50));
        let fov: extern "system" fn() -> f32 = std::mem::transmute(t.f(0x3ce1a90));
        let light: extern "system" fn(&Vector, i32, i32, i32, f32, f32) =
            std::mem::transmute(t.f(0x3c34b80));
        let mut eye = Vector::default();
        let mut angles = Vector::default();
        cam(&mut eye);
        rotation(&mut angles, 2);
        let [x, y, z, _] = eye.0;
        let (sp, cp) = angles.0[0].sin_cos();
        let (sy, cy) = angles.0[2].sin_cos();
        let half = (fov().clamp(5.0, 160.0).to_radians() * 0.5).tan();
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        cache.resize_with(count as usize, Tile::default);
        for (i, tile) in cache.iter_mut().enumerate() {
            let row = rows + i * 64;
            let data = get::<usize>(row + 32);
            if data == 0 {
                continue;
            }
            let n = get::<u16>(data + 88) as usize;
            if n == 0 {
                continue;
            }
            tile.index(data, n, get::<u32>(row + 48) as usize);
            for &slot in &tile.slots {
                let j = slot as usize;
                let [a, b, c] = get::<[f32; 3]>(tile.identity[1] + j * 12);
                let (dx, dy, dz) = (a - x, b - y, c - z);
                let ahead = dy * cy - dx * sy;
                let depth = ahead * cp + dz * sp;
                // Conservative view cone including roll, ultrawide and light radius.
                let side = dx * cy + dy * sy;
                let up = dz * cp - ahead * sp;
                if depth < -15.0
                    || side * side + up * up > ((depth + 15.0) * half * 3.0 + 15.0).powi(2)
                {
                    continue;
                }
                // Use the full 3D camera distance. Only the added pool has
                // this cap. The title still owns its distant sprite.
                let d2 = dx * dx + dy * dy + dz * dz;
                let pool = pool_fade(d2);
                if pool == 0.0 {
                    continue;
                }
                // Overlap the 32 m prop handoff. A streaming
                // flag must never switch a whole street on and off.
                let u = ((d2 - 24.0 * 24.0) / (38.0 * 38.0 - 24.0 * 24.0)).clamp(0.0, 1.0);
                let blend = u * u * (3.0 - 2.0 * u);
                if blend == 0.0 {
                    continue;
                }
                let coverage = 1.0 / (1.0 + d2 * half * half / 1300000.0);
                let rgb = get::<u32>(get::<usize>(data + 16) + 4 * j);
                let power = get::<f32>(get::<usize>(data + 32) + 4 * j);
                let gain = night as f32 * blend * pool * coverage / 255.0;
                light(
                    &Vector([a, b, c, 0.0]),
                    (rgb & 255) as i32,
                    ((rgb >> 8) & 255) as i32,
                    ((rgb >> 16) & 255) as i32,
                    12.0,
                    power * 0.65 * gain,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{pool_fade, profile};

    #[test]
    fn globe_pool_uses_a_smooth_850_metre_limit() {
        assert_eq!(pool_fade(650.0 * 650.0), 1.0);
        assert_eq!(pool_fade(750.0 * 750.0), 0.5);
        assert_eq!(pool_fade(510.0 * 510.0 + 680.0 * 680.0), 0.0);
        let mut previous = 1.0;
        for i in 0..=200_000 {
            let metres = i as f32 * 0.005;
            let gain = pool_fade(metres * metres);
            assert!((0.0..=1.0).contains(&gain));
            assert!(gain <= previous + 1e-6 && previous - gain < 0.00004);
            if metres >= 850.0 {
                assert_eq!(gain, 0.0);
            }
            previous = gain;
        }
    }

    #[test]
    fn globe_profiles_require_rgb_power_and_preset() {
        for power in [64.0, 120.0, 218.0, 250.0, 500.0] {
            assert!(profile(0xffe5f2ff, power, 0));
        }
        for (rgb, power, preset) in [
            (0xffffddcb, 368.63, 0),
            (0xff0e89ff, 800.0, 7),
            (0xfff2e1ff, 160.0, 7),
            (0xff57a7ff, 636.0, 7),
            (0xff005aff, 325.0, 6),
            (0xffd7fff9, 325.0, 0),
            (0xfff2e1ff, 500.0, 4),
            (0xffd0fff0, 320.0, 0),
            (0xffb5f6ff, 40.0, 0),
        ] {
            assert!(profile(rgb, power, preset));
            assert!(!profile(rgb, 0.0, preset));
            assert!(!profile(rgb, power, 99));
            assert!(!profile(0, power, preset));
        }
    }
}
