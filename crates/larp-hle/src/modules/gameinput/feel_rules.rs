//! Unchanged controller-effect selection rules from the legacy PS5 feel
//! implementation, shared by the legacy and native callback adapters.
const CLASSES: u32 = 0x17;
const XBOX_KEYS: [u32; 5] = [
    0x4e02_24c1,
    0xe585_9c7d,
    0x27f0_c939,
    0x4e02_24c1,
    0xfcd1_a8e2,
];
const PS5_KEYS: [u32; 5] = [0xb021_20b1, 0x95e6_2057, 0x9fee_c5bd, 0, 0x8097_c4c8];

pub(crate) fn ps5_feel_choice(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" => "on",
        "0" | "off" | "false" | "no" => "off",
        _ => "auto",
    }
}

pub(super) fn wanted(raw: Option<&str>, playstation_present: impl FnOnce() -> bool) -> bool {
    match raw.map(ps5_feel_choice) {
        Some("on") => true,
        Some("off") => false,
        _ => playstation_present(),
    }
}

pub(super) fn vehicle_class(class: u32) -> Option<usize> {
    class
        .checked_sub(1)
        .filter(|&i| i <= 4 && CLASSES & (1 << i) != 0)
        .map(|i| i as usize)
}

pub(super) fn engine_keys(index: usize, playstation: bool) -> impl Iterator<Item = u32> {
    let ps5 = playstation
        .then_some(PS5_KEYS[index])
        .filter(|&key| key != 0);
    ps5.into_iter().chain([XBOX_KEYS[index]])
}

pub(super) fn ps5_shake(v: f32) -> (i32, i32) {
    let level = if v.is_nan() || v <= 0.0 {
        0
    } else {
        v.min(1.0).mul_add(254.0, 1.0) as i32
    };
    (level, level)
}
