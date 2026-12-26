//! Controller-side callback adapter for a native HAL that provides PS5 feel
//! routes. Does not write title memory or infer unverified continuation addresses.
//! Requires the corresponding verified native binding plan and gain boot cell.

use super::feel_rules::{engine_keys, ps5_shake, vehicle_class, wanted};
use std::sync::OnceLock;

pub const XBOX_GAIN_KEY: u32 = 0xf613181b;
pub const PS5_GAIN_KEY: u32 = 0xe42af179;
pub const LOOKUP_RVA: u32 = 0x83ca10;
pub const SHAKE_RVA: u32 = 0x112d920;
pub const TRACKS_RVA: u32 = 0x2234860;

type Lookup = extern "system" fn(u32) -> usize;
type Shake = extern "system" fn(i32, f32, i32) -> usize;
type Tracks = extern "system" fn(i32, f32) -> usize;
type Submit = extern "system" fn(i32, i32, i32, i32) -> usize;

/// Native HAL-owned operations, including stock continuations that must not
/// reenter an installed callback. `submit` receives duration, heavy, light,
/// and delay, and preserves the title's timing for both motors.
#[derive(Clone, Copy)]
pub struct Bindings {
    pub find_engine: Lookup,
    pub stock_lookup: Lookup,
    pub stock_shake: Shake,
    pub stock_tracks: Tracks,
    pub submit: Submit,
}

/// Callbacks to publish together, only after the native HAL has validated all
/// three routes. Gain-asset selection is deliberately separate: the Xbox mix
/// still needs the runtime's existing host gain compensation.
#[derive(Clone, Copy)]
pub struct Callbacks {
    pub lookup: Lookup,
    pub shake: Shake,
    pub tracks: Tracks,
}

fn requested(
    raw: Option<&str>,
    pad_mode: bool,
    at_boot: bool,
    locked: bool,
    external: bool,
) -> bool {
    !locked && !external && pad_mode && at_boot && wanted(raw, || at_boot)
}

#[cfg(windows)]
pub fn requested_at_startup() -> bool {
    let locked = super::script::physical_input_locked();
    if locked
        || super::haptics::yields_to_mod()
        || super::playstation::mode() == super::playstation::Mode::Off
    {
        return false;
    }
    let raw = std::env::var("LARP_DS_PS5_FEEL").ok();
    if !wanted(raw.as_deref(), || true) {
        return false;
    }
    // Preserve 0.8.1 behavior: even On does not replace effects for DS4/Xbox.
    requested(
        raw.as_deref(),
        true,
        super::playstation::dualsense_present(),
        false,
        false,
    )
}

struct Feel {
    bindings: Bindings,
    selected: bool,
}

impl Feel {
    fn active(&self, connected: bool) -> bool {
        self.selected && connected
    }

    fn lookup(&self, connected: bool, class: u32) -> usize {
        if self.active(connected)
            && let Some(index) = vehicle_class(class)
        {
            // Same PS5-first, Xbox-fallback order as legacy feel. Use the
            // untouched stock continuation for all inactive/unknown cases.
            for key in engine_keys(index, true) {
                let effect = (self.bindings.find_engine)(key);
                if effect != 0 {
                    return effect;
                }
            }
            return 0;
        }
        (self.bindings.stock_lookup)(class)
    }

    fn shake(&self, connected: bool, duration: i32, intensity: f32, delay: i32) -> usize {
        if self.active(connected) {
            let (heavy, light) = ps5_shake(intensity);
            (self.bindings.submit)(duration, heavy, light, delay)
        } else {
            (self.bindings.stock_shake)(duration, intensity, delay)
        }
    }

    fn tracks(&self, connected: bool, duration: i32, intensity: f32) -> usize {
        if self.active(connected) {
            // Legacy PS5 feel suppressed the stock track shake contribution.
            0
        } else {
            (self.bindings.stock_tracks)(duration, intensity)
        }
    }
}

static NATIVE_FEEL: OnceLock<Feel> = OnceLock::new();
#[cfg(windows)]
static NATIVE_BASE: OnceLock<usize> = OnceLock::new();

/// Publish validated, non-recursive operations once, and return the native
/// controller callbacks. All three native routes must be available together.
/// No addresses are inferred here; the native boot plan must own and verify
/// them before invoking this function. Do not install these against 0.9.1's
/// original HAL, which lacks the corresponding entries.
#[cfg(windows)]
pub fn bind(bindings: Bindings) -> Option<Callbacks> {
    if !requested_at_startup() {
        return None;
    }
    NATIVE_FEEL
        .set(Feel {
            bindings,
            selected: true,
        })
        .ok()?;
    Some(Callbacks {
        lookup,
        shake,
        tracks,
    })
}

#[cfg(windows)]
extern "system" fn title_find(key: u32) -> usize {
    let Some(base) = NATIVE_BASE.get() else {
        return 0;
    };
    // SAFETY: bind_title checked the pinned native image range and the
    // converter/HAL validates the corresponding non-intercepted helper.
    let find: Lookup = unsafe { std::mem::transmute(base + super::feel::FIND) };
    find(key)
}

#[cfg(windows)]
extern "system" fn title_submit(duration: i32, heavy: i32, light: i32, delay: i32) -> usize {
    let Some(base) = NATIVE_BASE.get() else {
        return 0;
    };
    // SAFETY: same checked native image and exact legacy Win64 ABI.
    let submit: extern "system" fn(usize, i32, i32, i32, i32, i32) -> usize =
        unsafe { std::mem::transmute(base + super::feel::SUBMIT) };
    submit(
        base + super::feel::SHAKE_MANAGER,
        duration,
        heavy,
        duration,
        light,
        delay,
    )
}

/// Bind the three verified native continuations and the unchanged title helpers.
/// Returns None only when the feature is not requested; a requested feature
/// with mismatched bindings is an error rather than writing title code.
/// # Safety
/// The caller must own the validated pinned image and supply the matching
/// nonrecursive HAL continuations for the three exact Win64 signatures.
#[cfg(windows)]
pub unsafe fn bind_title(
    base: usize,
    size: usize,
    originals: [usize; 3],
) -> Result<Option<Callbacks>, &'static str> {
    if !requested_at_startup() {
        return Ok(None);
    }
    let end = base.checked_add(size).ok_or("native feel image overflow")?;
    let valid = |p: usize| p >= base && p < end;
    if base == 0
        || ![
            super::feel::FIND,
            super::feel::SUBMIT,
            super::feel::SHAKE_MANAGER,
        ]
        .into_iter()
        .all(|off| off < size)
        || !originals.into_iter().all(valid)
        || originals
            .into_iter()
            .zip([LOOKUP_RVA, SHAKE_RVA, TRACKS_RVA])
            .any(|(p, r)| p == base + r as usize)
    {
        return Err("invalid native feel continuation/helper range");
    }
    NATIVE_BASE
        .set(base)
        .map_err(|_| "native feel initialized twice")?;
    let bindings = Bindings {
        find_engine: title_find,
        stock_lookup: unsafe { std::mem::transmute(originals[0]) },
        stock_shake: unsafe { std::mem::transmute(originals[1]) },
        stock_tracks: unsafe { std::mem::transmute(originals[2]) },
        submit: title_submit,
    };
    NATIVE_FEEL
        .set(Feel {
            bindings,
            selected: true,
        })
        .map_err(|_| "native feel callbacks already initialized")?;
    Ok(Some(Callbacks {
        lookup,
        shake,
        tracks,
    }))
}

extern "system" fn lookup(class: u32) -> usize {
    NATIVE_FEEL
        .get()
        .map_or(0, |f| f.lookup(super::playstation::connected(), class))
}

extern "system" fn shake(duration: i32, intensity: f32, delay: i32) -> usize {
    NATIVE_FEEL.get().map_or(0, |f| {
        f.shake(super::playstation::connected(), duration, intensity, delay)
    })
}

extern "system" fn tracks(duration: i32, intensity: f32) -> usize {
    NATIVE_FEEL.get().map_or(0, |f| {
        f.tracks(super::playstation::connected(), duration, intensity)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    extern "system" fn stock_lookup(class: u32) -> usize {
        100 + class as usize
    }
    extern "system" fn stock_shake(_: i32, _: f32, _: i32) -> usize {
        7
    }
    extern "system" fn stock_tracks(_: i32, _: f32) -> usize {
        9
    }
    extern "system" fn submit(duration: i32, heavy: i32, light: i32, delay: i32) -> usize {
        assert_eq!((duration, delay), (25, 4));
        assert_eq!(heavy, light);
        heavy as usize
    }
    extern "system" fn find_all(key: u32) -> usize {
        key as usize
    }
    extern "system" fn find_xbox_only(key: u32) -> usize {
        if key == 0x4e02_24c1 { 42 } else { 0 }
    }

    fn make(selected: bool, find_engine: Lookup) -> Feel {
        Feel {
            selected,
            bindings: Bindings {
                find_engine,
                stock_lookup,
                stock_shake,
                stock_tracks,
                submit,
            },
        }
    }

    #[test]
    fn startup_respects_modes_real_dualsense_input_lock_and_external_mod() {
        for value in [None, Some("auto"), Some("on")] {
            assert!(requested(value, true, true, false, false));
            assert!(!requested(value, true, false, false, false));
            assert!(!requested(value, false, true, false, false));
            assert!(!requested(value, true, true, true, false));
            assert!(!requested(value, true, true, false, true));
        }
        assert!(!requested(Some("off"), true, true, false, false));
    }

    #[test]
    fn native_lookup_prefers_ps5_and_falls_back_to_xbox() {
        assert_eq!(make(true, find_all).lookup(true, 1), 0xb021_20b1);
        assert_eq!(make(true, find_xbox_only).lookup(true, 1), 42);
        assert_eq!(make(true, find_all).lookup(true, 5), 0x8097_c4c8);
        assert_eq!(make(true, find_all).lookup(true, 4), 104);
    }

    #[test]
    fn native_shake_preserves_duration_delay_zero_and_clamp() {
        let feel = make(true, find_all);
        for (intensity, expected) in [(0.0, 0), (0.02, 6), (0.5, 128), (2.0, 255), (f32::NAN, 0)] {
            assert_eq!(feel.shake(true, 25, intensity, 4), expected);
        }
        assert_eq!(feel.tracks(true, 25, 0.5), 0);
    }

    #[test]
    fn off_disconnected_and_non_dualsense_keep_stock_effects() {
        for (selected, connected) in [(false, true), (true, false), (false, false)] {
            let feel = make(selected, find_all);
            assert_eq!(feel.lookup(connected, 1), 101);
            assert_eq!(feel.shake(connected, 25, 0.5, 4), 7);
            assert_eq!(feel.tracks(connected, 25, 0.5), 9);
        }
    }
}
