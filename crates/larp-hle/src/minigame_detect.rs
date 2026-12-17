//! Instant (0 ms) read-only GTA VI control-system minigame & radio detector
//! ported from VODKA's `native_actions.rs` for retail build `1.0.2.1` (`b99f876b`).

use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use larp_loader::callhook::{self, Regs};

use crate::vehicle::Seat;

const BUILD_1_0_2_1: &str = "b99f876b74d4a77f";

const INPUT_UPDATE: usize = 0x0223_2ff0;
const INPUT_UPDATE_PROLOGUE: [u8; 6] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x48];

const LOCK_FN: usize = 0x0000_4b40;
const LOCK_FN_PROLOGUE: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57];

const UNLOCK_FN: usize = 0x04d9_dab0;
const UNLOCK_FN_PROLOGUE: [u8; 6] = [0x48, 0x8b, 0x01, 0xff, 0x49, 0x10];

const SYSTEM_LOCK: usize = 0x0ab7_7b98;
const CONTROLS_COUNT: usize = 0x0ab7_7bd4;
const CONTROL_SIZE: usize = 0x160;
const CONTROL_FLAGS_OFFSET: u64 = 0x158;
const CONTROL_ENABLED_BIT: u8 = 0x02;
const SOURCES_CAP: usize = 0x0ab7_7e80;

const RIGHT_X: u32 = 0x3012;
const RIGHT_Y: u32 = 0x3013;
const RADIO_STICK_HASH: u32 = 0x69cf_4b1f;

pub const fn joaat(name: &str) -> u32 {
    let bytes = name.as_bytes();
    let mut h: u32 = 0;
    let mut i = 0;
    while i < bytes.len() {
        let mut b = bytes[i];
        if b >= b'A' && b <= b'Z' {
            b += 32;
        }
        h = h.wrapping_add(b as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
        i += 1;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

const MINIGAME_RIGHT_STICK_HASHES: &[u32] = &[
    joaat("INPUT_LOCKPICK_RIGHT_LR"),
    joaat("INPUT_LOCKPICK_RIGHT_UD"),
    joaat("INPUT_LOCKPICK_LR"),
    joaat("INPUT_LOCKPICK_UD"),
    joaat("INPUT_LOCKPICK_X"),
    joaat("INPUT_LOCKPICK_Y"),
    joaat("INPUT_LOCKPICK_AXIS_X"),
    joaat("INPUT_LOCKPICK_AXIS_Y"),
    joaat("INPUT_LOCKPICK_ROTATE_X"),
    joaat("INPUT_LOCKPICK_ROTATE_Y"),
    joaat("INPUT_SLIMJIM_LR"),
    joaat("INPUT_SLIMJIM_UD"),
    joaat("INPUT_SLIMJIM_RIGHT_LR"),
    joaat("INPUT_SLIMJIM_RIGHT_UD"),
    joaat("INPUT_SLIMJIM_X"),
    joaat("INPUT_SLIMJIM_Y"),
    joaat("INPUT_VEH_LOCKPICK_LR"),
    joaat("INPUT_VEH_LOCKPICK_UD"),
    joaat("INPUT_VEH_LOCKPICK_RIGHT_LR"),
    joaat("INPUT_VEH_LOCKPICK_RIGHT_UD"),
    joaat("INPUT_VEH_SLIMJIM_LR"),
    joaat("INPUT_VEH_SLIMJIM_UD"),
    joaat("INPUT_VEH_HOTWIRE_LR"),
    joaat("INPUT_VEH_HOTWIRE_UD"),
    joaat("INPUT_VEH_HOTWIRE_RIGHT_LR"),
    joaat("INPUT_VEH_HOTWIRE_RIGHT_UD"),
    joaat("INPUT_VEHICLE_LOCKPICK_LR"),
    joaat("INPUT_VEHICLE_LOCKPICK_UD"),
    joaat("INPUT_CARJACK_LR"),
    joaat("INPUT_CARJACK_UD"),
    joaat("INPUT_HIJACK_LR"),
    joaat("INPUT_HIJACK_UD"),
    joaat("INPUT_DOOR_LOCKPICK_LR"),
    joaat("INPUT_DOOR_LOCKPICK_UD"),
    joaat("INPUT_HOTWIRE_RIGHT_LR"),
    joaat("INPUT_HOTWIRE_RIGHT_UD"),
    joaat("INPUT_HOTWIRE_LR"),
    joaat("INPUT_HOTWIRE_UD"),
    joaat("INPUT_SAFE_CRACK_LR"),
    joaat("INPUT_SAFE_CRACK_UD"),
    joaat("INPUT_SAFE_DIAL_LR"),
    joaat("INPUT_SAFE_DIAL_UD"),
    joaat("INPUT_MINIGAME_FISHING_RIGHT_AXIS_X"),
    joaat("INPUT_MINIGAME_FISHING_RIGHT_AXIS_Y"),
    joaat("INPUT_MINIGAME_ROTATE_RIGHT_STICK_X"),
    joaat("INPUT_MINIGAME_ROTATE_RIGHT_STICK_Y"),
    joaat("INPUT_MINIGAME_RIGHT_AXIS_X"),
    joaat("INPUT_MINIGAME_RIGHT_AXIS_Y"),
    joaat("INPUT_MINIGAME_RIGHT_LR"),
    joaat("INPUT_MINIGAME_RIGHT_UD"),
    joaat("INPUT_MINIGAME_RIGHT_STICK_X"),
    joaat("INPUT_MINIGAME_RIGHT_STICK_Y"),
    joaat("INPUT_MINIGAME_RIGHT_X"),
    joaat("INPUT_MINIGAME_RIGHT_Y"),
    joaat("INPUT_MINIGAME_STICK_LR"),
    joaat("INPUT_MINIGAME_STICK_UD"),
    0x8ca2_e22a,
    0xbba2_a415,
];

const CAMERA_LOOK_RIGHT_STICK_HASHES: &[u32] = &[
    joaat("INPUT_LOOK_LR"),
    joaat("INPUT_LOOK_UD"),
    joaat("INPUT_LOOK_UP_ONLY"),
    joaat("INPUT_LOOK_DOWN_ONLY"),
    joaat("INPUT_LOOK_LEFT_ONLY"),
    joaat("INPUT_LOOK_RIGHT_ONLY"),
    joaat("INPUT_VEH_LOOK_LR"),
    joaat("INPUT_VEH_LOOK_UD"),
    joaat("INPUT_VEH_GUN_LR"),
    joaat("INPUT_VEH_GUN_UD"),
    joaat("INPUT_VEH_TURRET_LR"),
    joaat("INPUT_VEH_TURRET_UD"),
    joaat("INPUT_VEH_SUB_TURN_LR"),
    joaat("INPUT_VEH_SUB_PITCH_UD"),
    joaat("INPUT_AIM_LOOK_LR"),
    joaat("INPUT_AIM_LOOK_UD"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum StickContext {
    Idle = 0,
    Inferred = 1,
    Minigame = 2,
    Radio = 3,
}

static BASE: AtomicUsize = AtomicUsize::new(0);
static STICK_CONTEXT: AtomicU8 = AtomicU8::new(StickContext::Idle as u8);

#[derive(Default)]
struct Cache {
    controls_ptr: u64,
    controls_count: usize,
    minigame_ctls: Vec<u16>,
    camera_look_ctls: Vec<u16>,
}

fn cache() -> std::sync::MutexGuard<'static, Cache> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

fn ptr_ok(at: u64) -> bool {
    at >= 0x1_0000 && (at >> 47) == 0 && (at & 3) == 0
}

pub(crate) fn right_stick_context(seat: Seat) -> StickContext {
    match STICK_CONTEXT.load(Ordering::Acquire) {
        1 => StickContext::Inferred,
        2 => StickContext::Minigame,
        3 => {
            if seat == Seat::None {
                StickContext::Minigame
            } else {
                StickContext::Radio
            }
        }
        _ => StickContext::Idle,
    }
}

/// # Safety
/// `base` is the mapped title image and no title thread runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    if !blake3_hex.to_ascii_lowercase().starts_with(BUILD_1_0_2_1) {
        return;
    }
    let checks: &[(&str, usize, &[u8])] = &[
        ("INPUT_UPDATE", INPUT_UPDATE, &INPUT_UPDATE_PROLOGUE),
        ("LOCK_FN", LOCK_FN, &LOCK_FN_PROLOGUE),
        ("UNLOCK_FN", UNLOCK_FN, &UNLOCK_FN_PROLOGUE),
    ];
    for &(name, rva, expected) in checks {
        let actual = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) };
        if actual != expected {
            tracing::warn!(func = name, "minigame detect: prologue mismatch; off");
            return;
        }
    }
    BASE.store(base, Ordering::Release);
    match unsafe { callhook::hook_entry(base + INPUT_UPDATE, &INPUT_UPDATE_PROLOGUE, input_update) } {
        Ok(()) => tracing::info!("minigame detect: hooked input update (0 ms hotwire/lockpick/radio context)"),
        Err(e) => {
            BASE.store(0, Ordering::Release);
            tracing::warn!(error = %e, "minigame detect: failed to hook input update; off");
        }
    }
}

unsafe fn controls_header(base: u64) -> Option<(usize, u64)> {
    let hdr = (base as usize + CONTROLS_COUNT) as *const u8;
    let count = unsafe { hdr.cast::<u32>().read_unaligned() } as usize;
    let cptr = unsafe { hdr.add(4).cast::<u64>().read_unaligned() };
    if count == 0 || count >= 100_000 || !ptr_ok(cptr) {
        return None;
    }
    Some((count, cptr))
}

unsafe fn control_hash(cptr: u64, idx: usize) -> u32 {
    unsafe { ((cptr + (idx * CONTROL_SIZE) as u64 + 0x128) as *const u32).read_unaligned() }
}

unsafe fn control_enabled(cptr: u64, count: usize, ctl: u16) -> bool {
    if cptr == 0 || usize::from(ctl) >= count {
        return true;
    }
    let flags = unsafe {
        ((cptr + (usize::from(ctl) * CONTROL_SIZE) as u64 + CONTROL_FLAGS_OFFSET) as *const u8).read()
    };
    (flags & CONTROL_ENABLED_BIT) != 0
}

unsafe fn refresh_cache(base: u64, st: &mut Cache) {
    let (count, cptr) = unsafe { controls_header(base) }.unwrap_or((0, 0));
    if st.controls_ptr == cptr && st.controls_count == count {
        return;
    }
    st.controls_ptr = cptr;
    st.controls_count = count;
    st.minigame_ctls.clear();
    st.camera_look_ctls.clear();
    for i in 0..count {
        let h = unsafe { control_hash(cptr, i) };
        if MINIGAME_RIGHT_STICK_HASHES.contains(&h)
            && let Ok(idx) = u16::try_from(i)
        {
            st.minigame_ctls.push(idx);
        }
        if CAMERA_LOOK_RIGHT_STICK_HASHES.contains(&h)
            && let Ok(idx) = u16::try_from(i)
        {
            st.camera_look_ctls.push(idx);
        }
    }
}

unsafe fn scan(base: u64, minigame_ctls: &[u16], camera_look_ctls: &[u16]) -> StickContext {
    if minigame_ctls.is_empty() && camera_look_ctls.is_empty() {
        return StickContext::Idle;
    }
    let (controls_count, controls_ptr) = unsafe { controls_header(base) }.unwrap_or((0, 0));
    let hdr = (base as usize + SOURCES_CAP) as *const u8;
    let groups = (unsafe { hdr.cast::<u32>().read_unaligned() } & 0x0fff_ffff) as usize;
    let gptr = unsafe { hdr.add(8).cast::<u64>().read_unaligned() };
    if groups == 0 || groups >= 4096 || !ptr_ok(gptr) {
        return StickContext::Idle;
    }
    let mut known = false;
    let mut any_camera_look = false;
    let mut radio = false;
    let mut any_non_camera = false;
    for g in 0..groups {
        let blk = gptr + (g * 0x790) as u64;
        for j in 0..16u64 {
            if unsafe { ((blk + j) as *const u8).read() } >= 0x80 {
                continue;
            }
            let rec = blk + 0x10 + j * 0x78;
            let key = unsafe { (rec as *const u32).read_unaligned() };
            if key != RIGHT_X && key != RIGHT_Y {
                continue;
            }
            for (cnt_off, ptr_off) in [(0x0cu64, 0x10u64), (0x1cu64, 0x20u64)] {
                let n = unsafe { ((rec + cnt_off) as *const u32).read_unaligned() } as usize;
                let p = unsafe { ((rec + ptr_off) as *const u64).read_unaligned() };
                if n == 0 || n > 256 || !ptr_ok(p) {
                    continue;
                }
                for q in 0..n {
                    let m = unsafe { ((p + (q * 8) as u64) as *const u64).read_unaligned() };
                    if !ptr_ok(m) || unsafe { ((m + 0x41) as *const u8).read() } != 1 {
                        continue;
                    }
                    let ctl = unsafe { ((m + 0x18) as *const u16).read_unaligned() };
                    if !unsafe { control_enabled(controls_ptr, controls_count, ctl) } {
                        continue;
                    }
                    if minigame_ctls.contains(&ctl) {
                        known = true;
                    } else if camera_look_ctls.contains(&ctl) {
                        any_camera_look = true;
                    } else if !any_camera_look {
                        any_non_camera = true;
                        if controls_ptr != 0
                            && usize::from(ctl) < controls_count
                            && unsafe { control_hash(controls_ptr, usize::from(ctl)) } == RADIO_STICK_HASH
                        {
                            radio = true;
                        }
                    }
                }
            }
        }
    }
    if known {
        StickContext::Minigame
    } else if any_camera_look || camera_look_ctls.is_empty() {
        StickContext::Idle
    } else if radio {
        StickContext::Radio
    } else if any_non_camera {
        StickContext::Inferred
    } else {
        StickContext::Idle
    }
}

unsafe extern "C" fn input_update(_regs: *mut Regs) {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 {
        return;
    }
    let _ = std::panic::catch_unwind(|| unsafe {
        let lock: extern "win64" fn(usize) = std::mem::transmute(base + LOCK_FN);
        let unlock: extern "win64" fn(usize) = std::mem::transmute(base + UNLOCK_FN);
        lock(base + SYSTEM_LOCK);
        let mut st = cache();
        refresh_cache(base as u64, &mut st);
        let ctx = scan(base as u64, &st.minigame_ctls, &st.camera_look_ctls);
        drop(st);
        unlock(base + SYSTEM_LOCK);
        if STICK_CONTEXT.swap(ctx as u8, Ordering::Release) != ctx as u8 {
            tracing::info!(?ctx, "minigame detect: right-stick context changed");
        }
    });
}
