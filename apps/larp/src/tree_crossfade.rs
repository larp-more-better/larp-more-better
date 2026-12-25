use std::sync::atomic::{AtomicUsize, Ordering};

use larp_shader::emit::sites::sun_shadows::tree_crossfade::{SWITCH, give_up, times};

const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const GET: usize = 0x501_aca0;
const GET_HEAD: [u8; 13] = [0x56, 0x48, 0x83, 0xec, 0x30, 0x89, 0xce, 0xc5, 0xfa, 0x11, 0x4c, 0x24, 0x2c];
const GET_DISPLACED: usize = 5;
const FAR_FADE_LENGTH: &str = "imposter.trees.SLODFadeLength";
const FAR_FADE_LENGTH_HASH: u32 = 0xa810_0a50;

static GET_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

fn longer(name: u32, value: f32, times: f32) -> f32 {
    if name == FAR_FADE_LENGTH_HASH { value * times } else { value }
}

extern "system" fn get(name: u32, default: f32) -> f32 {
    let original: extern "system" fn(u32, f32) -> f32 = unsafe { std::mem::transmute(GET_ORIGINAL.load(Ordering::Acquire)) };
    let value = original(name, default);
    let given = longer(name, value, times());
    if name == FAR_FADE_LENGTH_HASH {
        tracing::info!("trees: {FAR_FADE_LENGTH} {value} -> {given} m ({SWITCH})");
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
        return;
    }
    match place(hash, base) {
        Ok(()) => tracing::info!("trees: {} times the title's length for the change between full, flat and far ({SWITCH})", times()),
        Err(why) => {
            give_up();
            tracing::warn!("trees: {SWITCH} left off, trees change between full, flat and far as in the title: {why}");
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
        assert_eq!(longer(FAR_FADE_LENGTH_HASH, 25.0, 4.0), 100.0);
        assert_eq!(longer(FAR_FADE_LENGTH_HASH, 25.0, 1.0), 25.0);
        for other in ["imposter.trees.SLODDistanceScale", "imposter.trees.imposterDistScale", "imposter.trees.fadelength", "car.lod.distance.high"] {
            assert_eq!(longer(joaat_lower(other), 25.0, 4.0), 25.0, "{other}");
        }
    }

    #[test]
    fn names_are_hashed_as_the_title_hashes_them() {
        assert_eq!(joaat_lower("imposter.trees.SLODDistanceScale"), 0x4325_3e9a);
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
