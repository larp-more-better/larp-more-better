use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use larp_shader::emit::sites::sun_shadows::tree_crossfade::{SWITCH, give_up, times};

const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const GET: usize = 0x501_aca0;
const GET_HEAD: [u8; 13] = [0x56, 0x48, 0x83, 0xec, 0x30, 0x89, 0xce, 0xc5, 0xfa, 0x11, 0x4c, 0x24, 0x2c];
const GET_DISPLACED: usize = 5;
const FAR_FADE_LENGTH: &str = "imposter.trees.SLODFadeLength";
const FAR_FADE_LENGTH_HASH: u32 = 0xa810_0a50;
/// Tree-only imposter/SLOD distance multipliers: the title reads them once at start-up.
/// Scaled by `LARP_TREE_LOD_SCALE / lod_scale` so the flat/far tree models keep the same
/// distance as the full model instead of the world `lod_scale` (trees switch to billboards
/// close to the camera otherwise, and billboards turn with the camera).
const SLOD_DISTANCE_SCALE: &str = "imposter.trees.SLODDistanceScale";
const SLOD_DISTANCE_SCALE_HASH: u32 = 0x4325_3e9a;
const IMPOSTER_DIST_SCALE: &str = "imposter.trees.imposterDistScale";
const IMPOSTER_DIST_SCALE_HASH: u32 = 0x7ccc_83af;

static GET_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static TREE_SCALE_BITS: AtomicU32 = AtomicU32::new(0x3f80_0000);
static SAID_SLOD: AtomicBool = AtomicBool::new(false);
static SAID_IMPOSTER: AtomicBool = AtomicBool::new(false);

/// Sets the multiplier applied to the title's tree imposter/SLOD distances (`1.0` = the title's own).
pub fn set_scale(scale: f32) {
    let scale = if scale.is_finite() && scale > 1.0 { scale.min(16.0) } else { 1.0 };
    TREE_SCALE_BITS.store(scale.to_bits(), Ordering::Relaxed);
}

pub fn scale() -> f32 {
    f32::from_bits(TREE_SCALE_BITS.load(Ordering::Relaxed))
}

fn scaled(name: u32, value: f32, times: f32, scale: f32) -> f32 {
    match name {
        FAR_FADE_LENGTH_HASH => value * times,
        SLOD_DISTANCE_SCALE_HASH | IMPOSTER_DIST_SCALE_HASH if scale > 1.0 => value * scale,
        _ => value,
    }
}

extern "system" fn get(name: u32, default: f32) -> f32 {
    let original: extern "system" fn(u32, f32) -> f32 = unsafe { std::mem::transmute(GET_ORIGINAL.load(Ordering::Acquire)) };
    let value = original(name, default);
    let times = times();
    let scale = scale();
    let given = scaled(name, value, times, scale);
    match name {
        FAR_FADE_LENGTH_HASH => tracing::info!("trees: {FAR_FADE_LENGTH} {value} -> {given} m ({SWITCH})"),
        SLOD_DISTANCE_SCALE_HASH if !SAID_SLOD.swap(true, Ordering::Relaxed) => {
            tracing::info!("trees: {SLOD_DISTANCE_SCALE} {value} -> {given} (tree LOD distance x{scale})");
        }
        IMPOSTER_DIST_SCALE_HASH if !SAID_IMPOSTER.swap(true, Ordering::Relaxed) => {
            tracing::info!("trees: {IMPOSTER_DIST_SCALE} {value} -> {given} (tree LOD distance x{scale})");
        }
        _ => {}
    }
    given
}

fn on_image(hash: &str, base: usize) -> bool {
    BUILD.eq_ignore_ascii_case(hash)
        && base != 0
        && unsafe { std::slice::from_raw_parts((base + GET) as *const u8, GET_HEAD.len()) } == GET_HEAD
}

fn place(hash: &str, base: usize) -> Result<(), String> {
    if !on_image(hash, base) {
        return Err(format!("the title's settings getter is not at title+{GET:#x} in this build"));
    }
    let placed = unsafe { larp_loader::detour(base + GET, &GET_HEAD[..GET_DISPLACED], &[], get as *const () as usize, &GET_ORIGINAL) };
    placed.map_err(|e| e.to_string())
}

pub fn install(hash: &str, base: usize) {
    if times() == 1.0 {
        if let Some(asked) = std::env::var(SWITCH).ok().filter(|v| !matches!(v.trim(), "" | "0" | "1" | "off")) {
            tracing::warn!("trees: {SWITCH}={asked} is neither 2 nor 4; trees change between full, flat and far as in the title");
        }
        if scale() <= 1.0 {
            return;
        }
    }
    match place(hash, base) {
        Ok(()) => {
            if times() > 1.0 {
                tracing::info!("trees: {} times the title's length for the change between full, flat and far ({SWITCH})", times());
            }
            if scale() > 1.0 {
                tracing::info!("trees: tree imposter/SLOD distance scales set to x{}", scale());
            }
        }
        Err(why) => {
            if times() > 1.0 {
                give_up();
                tracing::warn!("trees: {SWITCH} left off, trees change between full, flat and far as in the title: {why}");
            } else {
                tracing::warn!("trees: tree imposter/SLOD distance scales left as in the title: {why}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench_route::joaat_lower;

    #[test]
    fn only_the_far_trees_fade_length_grows() {
        assert_eq!(joaat_lower(FAR_FADE_LENGTH), FAR_FADE_LENGTH_HASH);
        assert_eq!(scaled(FAR_FADE_LENGTH_HASH, 25.0, 4.0, 1.0), 100.0);
        assert_eq!(scaled(FAR_FADE_LENGTH_HASH, 25.0, 1.0, 1.0), 25.0);
        for other in ["imposter.trees.SLODDistanceScale", "imposter.trees.imposterDistScale", "imposter.trees.fadelength", "car.lod.distance.high"] {
            assert_eq!(scaled(joaat_lower(other), 25.0, 4.0, 1.0), 25.0, "{other}");
        }
    }

    #[test]
    fn only_the_tree_distance_scales_grow_with_the_scale() {
        assert_eq!(joaat_lower(SLOD_DISTANCE_SCALE), SLOD_DISTANCE_SCALE_HASH);
        assert_eq!(joaat_lower(IMPOSTER_DIST_SCALE), IMPOSTER_DIST_SCALE_HASH);
        assert_eq!(scaled(SLOD_DISTANCE_SCALE_HASH, 1.0, 1.0, 4.0), 4.0);
        assert_eq!(scaled(IMPOSTER_DIST_SCALE_HASH, 1.0, 1.0, 4.0), 4.0);
        assert_eq!(scaled(SLOD_DISTANCE_SCALE_HASH, 1.0, 2.0, 1.0), 1.0);
        assert_eq!(scaled(IMPOSTER_DIST_SCALE_HASH, 1.0, 2.0, 1.0), 1.0);
        assert_eq!(scaled(FAR_FADE_LENGTH_HASH, 25.0, 2.0, 4.0), 50.0);
        assert_eq!(scaled(joaat_lower("car.lod.distance.high"), 25.0, 4.0, 4.0), 25.0);
    }

    #[test]
    fn names_are_hashed_as_the_title_hashes_them() {
        assert_eq!(joaat_lower("imposter.trees.SLODDistanceScale"), 0x4325_3e9a);
        assert_eq!(joaat_lower("imposter.trees.imposterDistScale"), 0x7ccc_83af);
    }

    #[test]
    fn the_hook_goes_only_into_the_1_0_2_1_image() {
        let image = GET_HEAD;
        let base = image.as_ptr() as usize - GET;
        assert!(on_image(BUILD, base));
        assert!(on_image(&BUILD.to_ascii_uppercase(), base));
        assert!(!on_image("another image", base));
        assert!(!on_image(&BUILD[..16], base));
        assert!(!on_image(BUILD, 0));
        for at in 0..GET_HEAD.len() {
            let mut other = GET_HEAD;
            other[at] ^= 1;
            assert!(!on_image(BUILD, other.as_ptr() as usize - GET), "byte {at}");
        }
    }
}
