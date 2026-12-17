//! Minimal RAGE native-control bridge for VODKA-style extra keys.
//!
//! Ported in part from VODKA 0.7.7 crates/larp-hle/src/native_actions.rs (GPL-3.0-or-later).
//! Hooks the title input update (build b99f876b..., Xbox 1.0.2.1) and adds KBM
//! synthetic sources to the existing control mappings for two PC-only actions:
//!   SwitchShoulder (X)     -> INPUT_SWITCH_SHOULDER (the X button itself is suppressed while aiming)
//!   Dive (Ctrl)            -> INPUT_DIVE
//!
//! It also publishes the right-stick minigame context scanned from the title
//! control table, used by the mouse layer to switch automatically to a
//! positional virtual right stick in locked-camera minigames.
//! Keys are read from controls.ini (switch_shoulder / dive) with VODKA defaults;
//! native_actions = 0 turns the hook off.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use larp_loader::callhook::{self, Regs};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use crate::modules::gameinput::mouse;

const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

const INPUT_UPDATE: usize = 0x0223_2ff0;
const INPUT_UPDATE_PROLOGUE: [u8; 6] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x48];
const SUBSCRIBE: usize = 0x041c_9310;
const SUBSCRIBE_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x80];
const LOCK_FN: usize = 0x0000_4b40;
const LOCK_FN_PROLOGUE: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57];
const UNLOCK_FN: usize = 0x04d9_dab0;
const UNLOCK_FN_PROLOGUE: [u8; 6] = [0x48, 0x8b, 0x01, 0xff, 0x49, 0x10];
const GAME_ALLOC: usize = 0x04d9_c140;
const GAME_ALLOC_PROLOGUE: [u8; 6] = [0x48, 0x89, 0xc8, 0x48, 0x89, 0xd1];
const MAP_FIND_INSERT: usize = 0x0509_1ff0;
const MAP_FIND_INSERT_PROLOGUE: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x54];
const LIST_APPEND: usize = 0x001d_69d0;
const LIST_APPEND_PROLOGUE: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57];
const KBM_SET_SOURCE: usize = 0x00a7_5a50;
const KBM_SET_SOURCE_PROLOGUE: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x70];

const SYSTEM_LOCK: usize = 0x0ab7_7b98;
const CONTROLS_COUNT: usize = 0x0ab7_7bd4;
const CONTROL_SIZE: usize = 0x160;
const SOURCES_CAP: usize = 0x0ab7_7e80;
const SUB_SLOTS: usize = 0x0ab7_a0c0;
const KBM_DEVICE: usize = 0x09ab_1bc0;
const CLASS_PLAIN: u64 = 0x065b_4c80;
const CLASS_STEPS: u64 = 0x065b_4e00;
const CLASS_THRESHOLD: u64 = 0x065b_4f20;
const NO_SOURCE: u32 = 0xf000;
const LEFT_X: u32 = 0x3010;
const LEFT_Y: u32 = 0x3011;
const RIGHT_X: u32 = 0x3012;
const RIGHT_Y: u32 = 0x3013;
const RADIO_STICK_HASH: u32 = 0x69cf_4b1f;
const MINIGAME_RIGHT_STICK_HASHES: &[u32] = &[
    joaat("INPUT_LOCKPICK_RIGHT_LR"), joaat("INPUT_LOCKPICK_RIGHT_UD"),
    joaat("INPUT_LOCKPICK_LR"), joaat("INPUT_LOCKPICK_UD"),
    joaat("INPUT_LOCKPICK_X"), joaat("INPUT_LOCKPICK_Y"),
    joaat("INPUT_LOCKPICK_AXIS_X"), joaat("INPUT_LOCKPICK_AXIS_Y"),
    joaat("INPUT_LOCKPICK_ROTATE_X"), joaat("INPUT_LOCKPICK_ROTATE_Y"),
    joaat("INPUT_SLIMJIM_LR"), joaat("INPUT_SLIMJIM_UD"),
    joaat("INPUT_SLIMJIM_RIGHT_LR"), joaat("INPUT_SLIMJIM_RIGHT_UD"),
    joaat("INPUT_SLIMJIM_X"), joaat("INPUT_SLIMJIM_Y"),
    joaat("INPUT_VEH_LOCKPICK_LR"), joaat("INPUT_VEH_LOCKPICK_UD"),
    joaat("INPUT_VEH_LOCKPICK_RIGHT_LR"), joaat("INPUT_VEH_LOCKPICK_RIGHT_UD"),
    joaat("INPUT_VEH_SLIMJIM_LR"), joaat("INPUT_VEH_SLIMJIM_UD"),
    joaat("INPUT_VEH_HOTWIRE_LR"), joaat("INPUT_VEH_HOTWIRE_UD"),
    joaat("INPUT_VEH_HOTWIRE_RIGHT_LR"), joaat("INPUT_VEH_HOTWIRE_RIGHT_UD"),
    joaat("INPUT_VEHICLE_LOCKPICK_LR"), joaat("INPUT_VEHICLE_LOCKPICK_UD"),
    joaat("INPUT_CARJACK_LR"), joaat("INPUT_CARJACK_UD"),
    joaat("INPUT_HIJACK_LR"), joaat("INPUT_HIJACK_UD"),
    joaat("INPUT_DOOR_LOCKPICK_LR"), joaat("INPUT_DOOR_LOCKPICK_UD"),
    joaat("INPUT_HOTWIRE_RIGHT_LR"), joaat("INPUT_HOTWIRE_RIGHT_UD"),
    joaat("INPUT_HOTWIRE_LR"), joaat("INPUT_HOTWIRE_UD"),
    joaat("INPUT_SAFE_CRACK_LR"), joaat("INPUT_SAFE_CRACK_UD"),
    joaat("INPUT_SAFE_DIAL_LR"), joaat("INPUT_SAFE_DIAL_UD"),
    joaat("INPUT_MINIGAME_FISHING_RIGHT_AXIS_X"), joaat("INPUT_MINIGAME_FISHING_RIGHT_AXIS_Y"),
    joaat("INPUT_MINIGAME_ROTATE_RIGHT_STICK_X"), joaat("INPUT_MINIGAME_ROTATE_RIGHT_STICK_Y"),
    joaat("INPUT_MINIGAME_RIGHT_AXIS_X"), joaat("INPUT_MINIGAME_RIGHT_AXIS_Y"),
    joaat("INPUT_MINIGAME_RIGHT_LR"), joaat("INPUT_MINIGAME_RIGHT_UD"),
    joaat("INPUT_MINIGAME_RIGHT_STICK_X"), joaat("INPUT_MINIGAME_RIGHT_STICK_Y"),
    joaat("INPUT_MINIGAME_RIGHT_X"), joaat("INPUT_MINIGAME_RIGHT_Y"),
    joaat("INPUT_MINIGAME_STICK_LR"), joaat("INPUT_MINIGAME_STICK_UD"),
    0x8ca2_e22a, 0xbba2_a415,
];
const CAMERA_LOOK_RIGHT_STICK_HASHES: &[u32] = &[
    joaat("INPUT_LOOK_LR"), joaat("INPUT_LOOK_UD"),
    joaat("INPUT_LOOK_UP_ONLY"), joaat("INPUT_LOOK_DOWN_ONLY"),
    joaat("INPUT_LOOK_LEFT_ONLY"), joaat("INPUT_LOOK_RIGHT_ONLY"),
    joaat("INPUT_VEH_LOOK_LR"), joaat("INPUT_VEH_LOOK_UD"),
    joaat("INPUT_VEH_GUN_LR"), joaat("INPUT_VEH_GUN_UD"),
    joaat("INPUT_VEH_TURRET_LR"), joaat("INPUT_VEH_TURRET_UD"),
    joaat("INPUT_VEH_SUB_TURN_LR"), joaat("INPUT_VEH_SUB_PITCH_UD"),
    joaat("INPUT_AIM_LOOK_LR"), joaat("INPUT_AIM_LOOK_UD"),
];
const BUTTON_SRC_BASE: u32 = 0x1020;
const COMBO_SRC_BASE: u32 = 0x2200;
const SCAN_CADENCE: u64 = 30;

const SLOT_SWITCH_SHOULDER: usize = 0;
const SLOT_DIVE: usize = 1;
const SLOT_COUNT: usize = 2;

const HASH_SWITCH_SHOULDER: u32 = joaat("INPUT_SWITCH_SHOULDER");
const HASH_DIVE: u32 = joaat("INPUT_DIVE");

const PATCH_TARGETS: [(u32, usize, &str); 2] = [
    (HASH_SWITCH_SHOULDER, SLOT_SWITCH_SHOULDER, "INPUT_SWITCH_SHOULDER"),
    (HASH_DIVE, SLOT_DIVE, "INPUT_DIVE"),
];

const fn joaat(name: &str) -> u32 {
    let bytes = name.as_bytes();
    let mut h: u32 = 0;
    let mut i = 0;
    while i < bytes.len() {
        let mut b = bytes[i];
        if b >= b'A' && b <= b'Z' { b += 32; }
        h = h.wrapping_add(b as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
        i += 1;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

const fn button_src(slot: usize) -> u32 { BUTTON_SRC_BASE + slot as u32 }
const fn combo_src(slot: usize) -> u32 { COMBO_SRC_BASE + slot as u32 }
fn is_stick(src: u32) -> bool { matches!(src, LEFT_X | LEFT_Y | RIGHT_X | RIGHT_Y) }
fn ptr_ok(at: u64) -> bool { at >= 0x1_0000 && (at >> 47) == 0 && (at & 3) == 0 }
fn slot_for_hash(hash: u32) -> Option<usize> { PATCH_TARGETS.iter().find(|&&(h, _, _)| h == hash).map(|&(_, slot, _)| slot) }
fn label_for_hash(hash: u32) -> &'static str { PATCH_TARGETS.iter().find(|&&(h, _, _)| h == hash).map_or("INPUT_?", |&(_, _, lbl)| lbl) }

#[derive(Clone, Copy)]
struct Settings {
    enabled: bool,
    switch_shoulder: u8,
    dive: u8,
}
impl Default for Settings {
    fn default() -> Self { Self { enabled: true, switch_shoulder: b'X', dive: 0x11 } }
}

fn parse_vk(name: &str) -> Option<u8> {
    let s = name.trim().to_ascii_uppercase();
    if s.is_empty() { return Some(0); }
    if s.len() == 1 {
        let b = s.as_bytes()[0];
        if b.is_ascii_alphanumeric() { return Some(b); }
    }
    if let Some(hex) = s.strip_prefix("0X") { if let Ok(v) = u8::from_str_radix(hex, 16) { return Some(v); } }
    match s.as_str() {
        "NONE" | "UNBOUND" => Some(0),
        "MOUSE1" | "LMB" | "LEFTMOUSE" => Some(0x01),
        "MOUSE2" | "RMB" | "RIGHTMOUSE" => Some(0x02),
        "MOUSE3" | "MMB" => Some(0x04),
        "MOUSE4" | "XBUTTON1" => Some(0x05),
        "MOUSE5" | "XBUTTON2" => Some(0x06),
        "SPACE" | "SPACEBAR" => Some(0x20),
        "SHIFT" => Some(0x10),
        "CTRL" | "CONTROL" => Some(0x11),
        "ALT" | "MENU" => Some(0x12),
        "TAB" => Some(0x09),
        "ENTER" | "RETURN" => Some(0x0D),
        "ESC" | "ESCAPE" => Some(0x1B),
        "BACKSPACE" | "BACK" => Some(0x08),
        "UP" | "ARROW_UP" => Some(0x26),
        "DOWN" | "ARROW_DOWN" => Some(0x28),
        "LEFT" | "ARROW_LEFT" => Some(0x25),
        "RIGHT" | "ARROW_RIGHT" => Some(0x27),
        "CAPSLOCK" | "CAPS" => Some(0x14),
        "INSERT" | "INS" => Some(0x2D),
        "DELETE" | "DEL" => Some(0x2E),
        "HOME" => Some(0x24),
        "END" => Some(0x23),
        "PAGEUP" | "PGUP" => Some(0x21),
        "PAGEDOWN" | "PGDN" => Some(0x22),
        _ => None,
    }
}

fn load_settings() -> Settings {
    let mut s = Settings::default();
    if let Ok(text) = std::fs::read_to_string(mouse::controls_path()) {
        let text = text.trim_start_matches('\u{feff}');
        for raw in text.lines() {
            let line = raw.split([';', '#']).next().unwrap_or("").trim();
            if line.is_empty() { continue; }
            let Some((k, v)) = line.split_once('=') else { continue; };
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            match key.as_str() {
                "native_actions" => s.enabled = !matches!(val.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"),
                "switch_shoulder" => if let Some(vk) = parse_vk(val) { s.switch_shoulder = vk; },
                "dive" => if let Some(vk) = parse_vk(val) { s.dive = vk; },
                _ => {}
            }
        }
    }
    if let Ok(v) = std::env::var("LARP_NATIVE_ACTIONS") {
        s.enabled = !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no");
    }
    s
}
static SETTINGS: OnceLock<Settings> = OnceLock::new();
fn settings() -> Settings { *SETTINGS.get_or_init(load_settings) }

static BASE: AtomicUsize = AtomicUsize::new(0);
static KBM_SUBSCRIBED: AtomicBool = AtomicBool::new(false);
static FRAME_COUNT: AtomicU64 = AtomicU64::new(0);
static FORCE_RESCAN: AtomicBool = AtomicBool::new(false);
static SLOT_USES_BUTTON: [AtomicBool; SLOT_COUNT] = [const { AtomicBool::new(false) }; SLOT_COUNT];
static SLOT_USES_COMBO: [AtomicBool; SLOT_COUNT] = [const { AtomicBool::new(false) }; SLOT_COUNT];
static SLOT_BTN_STATE: [AtomicU32; SLOT_COUNT] = [const { AtomicU32::new(0) }; SLOT_COUNT];
static SLOT_COMBO_STATE: [AtomicU32; SLOT_COUNT] = [const { AtomicU32::new(0) }; SLOT_COUNT];

#[derive(Default)]
struct EngineState {
    controls_ptr: u64,
    minigame_ctls: Vec<u16>,
    camera_look_ctls: Vec<u16>,
    wanted: Vec<bool>,
    target_indices: Vec<usize>,
    patched: HashMap<u64, u64>,
    logged_hashes: Vec<u32>,
    sources_registered: bool,
}
fn engine_state() -> std::sync::MutexGuard<'static, EngineState> {
    static STATE: OnceLock<Mutex<EngineState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(EngineState::default())).lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum StickContext { Idle = 0, Inferred = 1, Minigame = 2, Radio = 3 }

impl StickContext {
    fn resolve(code: u8, seat: impl FnOnce() -> crate::vehicle::Seat) -> Self {
        match code {
            c if c == Self::Inferred as u8 => Self::Inferred,
            c if c == Self::Minigame as u8 => Self::Minigame,
            c if c == Self::Radio as u8 => {
                if seat() == crate::vehicle::Seat::None { Self::Minigame } else { Self::Radio }
            }
            _ => Self::Idle,
        }
    }
}
static STICK_CONTEXT: AtomicU8 = AtomicU8::new(StickContext::Idle as u8);

pub(crate) fn right_stick_context(seat: impl FnOnce() -> crate::vehicle::Seat) -> StickContext {
    StickContext::resolve(STICK_CONTEXT.load(Ordering::Acquire), seat)
}
pub(crate) fn shoulder_suppression_vk() -> u8 {
    if BASE.load(Ordering::Acquire) == 0 || !KBM_SUBSCRIBED.load(Ordering::Acquire) { return 0; }
    let cfg = settings();
    if !cfg.enabled { return 0; }
    if SLOT_USES_BUTTON[SLOT_SWITCH_SHOULDER].load(Ordering::Acquire) || SLOT_USES_COMBO[SLOT_SWITCH_SHOULDER].load(Ordering::Acquire) { cfg.switch_shoulder } else { 0 }
}

pub fn install_for(blake3_hex: &str, base: usize) {
    let cfg = settings();
    if !cfg.enabled { tracing::info!("native actions: off (native_actions = 0)"); return; }
    if !blake3_hex.eq_ignore_ascii_case(BUILD) { tracing::info!(hash = blake3_hex, "native actions: off (no hooks for this build)"); return; }
    let checks: &[(&str, usize, &[u8])] = &[
        ("INPUT_UPDATE", INPUT_UPDATE, &INPUT_UPDATE_PROLOGUE),
        ("SUBSCRIBE", SUBSCRIBE, &SUBSCRIBE_PROLOGUE),
        ("LOCK_FN", LOCK_FN, &LOCK_FN_PROLOGUE),
        ("UNLOCK_FN", UNLOCK_FN, &UNLOCK_FN_PROLOGUE),
        ("GAME_ALLOC", GAME_ALLOC, &GAME_ALLOC_PROLOGUE),
        ("MAP_FIND_INSERT", MAP_FIND_INSERT, &MAP_FIND_INSERT_PROLOGUE),
        ("LIST_APPEND", LIST_APPEND, &LIST_APPEND_PROLOGUE),
        ("KBM_SET_SOURCE", KBM_SET_SOURCE, &KBM_SET_SOURCE_PROLOGUE),
    ];
    for &(name, rva, expected) in checks {
        let actual = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) };
        if actual != expected {
            tracing::warn!(func = name, rva = format_args!("{rva:#x}"), "native actions: prologue mismatch; not installed");
            return;
        }
    }
    BASE.store(base, Ordering::Release);
    match unsafe { callhook::hook_entry(base + INPUT_UPDATE, &INPUT_UPDATE_PROLOGUE, input_update) } {
        Ok(()) => tracing::info!(switch_shoulder = cfg.switch_shoulder, dive = cfg.dive, "native actions: hooked input update (SwitchShoulder / Dive)"),
        Err(e) => { BASE.store(0, Ordering::Release); tracing::warn!(error = %e, "native actions: failed to hook input update; off"); }
    }
}

fn our_window_in_front() -> bool {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() { return false; }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        pid == GetCurrentProcessId()
    }
}
fn vk_down(vk: u8) -> bool {
    match vk {
        0 => false,
        0x10 => unsafe { GetAsyncKeyState(0xA0) < 0 || GetAsyncKeyState(0xA1) < 0 },
        0x11 => unsafe { GetAsyncKeyState(0xA2) < 0 || GetAsyncKeyState(0xA3) < 0 },
        0x12 => unsafe { GetAsyncKeyState(0xA4) < 0 || GetAsyncKeyState(0xA5) < 0 },
        _ => unsafe { GetAsyncKeyState(i32::from(vk)) < 0 },
    }
}
fn in_world_now() -> bool {
    if !mouse::mnk_enabled() || !mouse::mouse_captured() { return false; }
    if !our_window_in_front() || larp_gpu::pipeline::holding_input() { return false; }
    if crate::mapmouse::is_map_active() || crate::mousehook::is_ui_or_wheel_active() { return false; }
    matches!(crate::mousehook::pause_state(), larp_ingame_ui::GamePauseState::Playing)
}

unsafe extern "C" fn input_update(_regs: *mut Regs) {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 { return; }
    let _ = std::panic::catch_unwind(|| {
        let cfg = settings();
        if !cfg.enabled { return; }
        let frame = FRAME_COUNT.fetch_add(1, Ordering::Relaxed);
        let in_world = in_world_now();
        unsafe { subscribe_keyboard(base) };
        let subscribed = KBM_SUBSCRIBED.load(Ordering::Acquire);
        let due_scan = FORCE_RESCAN.swap(false, Ordering::AcqRel) || frame % SCAN_CADENCE == 0;
        unsafe {
            let lock: extern "win64" fn(usize) = std::mem::transmute(base + LOCK_FN);
            let unlock: extern "win64" fn(usize) = std::mem::transmute(base + UNLOCK_FN);
            lock(base + SYSTEM_LOCK);
            let mut st = engine_state();
            let changed = update_control_indices(base as u64, &mut st);
            let (context, matched_ctl) = scan_minigame_active(base as u64, &st.minigame_ctls, &st.camera_look_ctls);
            if context as u8 != STICK_CONTEXT.swap(context as u8, Ordering::Release) {
                let matched_hash = matched_ctl.and_then(|ctl| {
                    controls_header(base as u64).and_then(|(count, cptr)| {
                        (usize::from(ctl) < count).then(|| control_hash(cptr, usize::from(ctl)))
                    })
                });
                tracing::info!(
                    active = context == StickContext::Minigame,
                    ?context,
                    control_hash = format_args!("{:#010x}", matched_hash.unwrap_or(0)),
                    "native actions: right-stick minigame context switched"
                );
            }
            if subscribed && (due_scan || changed) {
                if let Some((count, cptr)) = controls_header(base as u64) {
                    let candidates = collect_target_mappings(base as u64, count, cptr, &st);
                    bind_actions(base, &mut st, count, cptr, &candidates);
                }
            }
            drop(st);
            unlock(base + SYSTEM_LOCK);
        }
        if subscribed { unsafe { feed_slots(base, cfg, in_world) }; }
    });
}

unsafe fn subscribe_keyboard(base: usize) {
    let slots: [u8; 8] = std::array::from_fn(|n| unsafe { ((base + SUB_SLOTS + n * 0x30 + 0x28) as *const u8).read_volatile() });
    let pad = slots.iter().any(|s| (1..0x20).contains(s));
    if pad && slots.contains(&0) {
        if !KBM_SUBSCRIBED.swap(true, Ordering::AcqRel) {
            FORCE_RESCAN.store(true, Ordering::Release);
            tracing::info!(slots = ?slots, "native actions: KBM device subscribed to control system");
        }
        return;
    }
    if KBM_SUBSCRIBED.swap(false, Ordering::AcqRel) {
        reset_slot_states();
        tracing::info!(slots = ?slots, "native actions: KBM subscription reset by game; re-subscribing");
    }
    if !pad { return; }
    let sub: extern "win64" fn(u8) = unsafe { std::mem::transmute(base + SUBSCRIBE) };
    sub(0);
}
fn reset_slot_states() {
    for s in &SLOT_BTN_STATE { s.store(0, Ordering::Relaxed); }
    for s in &SLOT_COMBO_STATE { s.store(0, Ordering::Relaxed); }
}

unsafe fn controls_header(base: u64) -> Option<(usize, u64)> {
    let hdr = (base as usize + CONTROLS_COUNT) as *const u8;
    let count = unsafe { hdr.cast::<u32>().read_unaligned() } as usize;
    let cptr = unsafe { hdr.add(4).cast::<u64>().read_unaligned() };
    if count == 0 || count >= 100_000 || !ptr_ok(cptr) { return None; }
    Some((count, cptr))
}
unsafe fn control_hash(cptr: u64, idx: usize) -> u32 { unsafe { ((cptr + (idx * CONTROL_SIZE) as u64 + 0x128) as *const u32).read_unaligned() } }
unsafe fn update_control_indices(base: u64, st: &mut EngineState) -> bool {
    let (count, cptr) = unsafe { controls_header(base) }.unwrap_or_default();
    if st.controls_ptr == cptr && st.wanted.len() == count { return false; }
    st.controls_ptr = cptr;
    st.minigame_ctls.clear();
    st.camera_look_ctls.clear();
    st.wanted.clear();
    st.target_indices.clear();
    for i in 0..count {
        let h = unsafe { control_hash(cptr, i) };
        let wanted = slot_for_hash(h).is_some();
        st.wanted.push(wanted);
        if wanted { st.target_indices.push(i); }
        if let Ok(idx) = u16::try_from(i) {
            if MINIGAME_RIGHT_STICK_HASHES.contains(&h) { st.minigame_ctls.push(idx); }
            if CAMERA_LOOK_RIGHT_STICK_HASHES.contains(&h) { st.camera_look_ctls.push(idx); }
        }
    }
    true
}

unsafe fn record_value(find_insert: extern "win64" fn(usize, *mut u8, *const u32) -> usize, base: usize, key: u32) -> Option<u64> {
    let mut out = [0u8; 0x40];
    find_insert(base + SOURCES_CAP, out.as_mut_ptr(), &key);
    let gbase = u64::from_le_bytes(out[0..8].try_into().ok()?);
    let idx = u64::from(u32::from_le_bytes(out[0xc..0x10].try_into().ok()?));
    if !ptr_ok(gbase) { return None; }
    let val = gbase + (idx >> 4) * 0x790 + (idx & 0xf) * 0x78 + 0x18;
    if !ptr_ok(val - 8) { return None; }
    let stored = unsafe { ((val - 8) as *const u32).read_unaligned() };
    (stored == key).then_some(val)
}
unsafe fn list_has(list: u64, m: u64) -> bool {
    if !ptr_ok(list) { return true; }
    let n = unsafe { ((list + 4) as *const u32).read_unaligned() } as usize;
    let p = unsafe { ((list + 8) as *const u64).read_unaligned() };
    if n == 0 { return false; }
    if n > 4096 || !ptr_ok(p) { return true; }
    for q in 0..n { if unsafe { ((p + (q * 8) as u64) as *const u64).read_unaligned() } == m { return true; } }
    false
}

unsafe fn collect_target_mappings(base: u64, count: usize, cptr: u64, st: &EngineState) -> Vec<u64> {
    let mut out: Vec<u64> = Vec::with_capacity(64);
    let mut push_unique = |m: u64| { if ptr_ok(m) && !out.contains(&m) { out.push(m); } };
    for &i in &st.target_indices {
        if i >= count { continue; }
        let obj = cptr + (i * CONTROL_SIZE) as u64;
        let n = unsafe { ((obj + 4) as *const u32).read_unaligned() } as usize;
        let mptr = unsafe { ((obj + 8) as *const u64).read_unaligned() };
        if n == 0 || n > 16 || !ptr_ok(mptr) { continue; }
        for k in 0..n { push_unique(unsafe { ((mptr + (k * 8) as u64) as *const u64).read_unaligned() }); }
    }
    let hdr = (base as usize + SOURCES_CAP) as *const u8;
    let groups = (unsafe { hdr.cast::<u32>().read_unaligned() } & 0x0fff_ffff) as usize;
    let gptr = unsafe { hdr.add(8).cast::<u64>().read_unaligned() };
    if groups > 0 && groups < 4096 && ptr_ok(gptr) {
        for g in 0..groups {
            let blk = gptr + (g * 0x790) as u64;
            for j in 0..16u64 {
                let ctrl = unsafe { ((blk + j) as *const u8).read() };
                if ctrl >= 0x80 { continue; }
                let rec = blk + 0x10 + j * 0x78;
                let key = unsafe { (rec as *const u32).read_unaligned() };
                if !(0x3000..=0x3013).contains(&key) { continue; }
                for (cnt_off, ptr_off) in [(0x0cu64, 0x10u64), (0x1cu64, 0x20u64)] {
                    let n = unsafe { ((rec + cnt_off) as *const u32).read_unaligned() } as usize;
                    let p = unsafe { ((rec + ptr_off) as *const u64).read_unaligned() };
                    if n == 0 || n > 256 || !ptr_ok(p) { continue; }
                    for q in 0..n {
                        let m = unsafe { ((p + (q * 8) as u64) as *const u64).read_unaligned() };
                        if !ptr_ok(m) { continue; }
                        let ctl = unsafe { ((m + 0x18) as *const u16).read_unaligned() };
                        let idx = usize::from(ctl);
                        if idx >= count { continue; }
                        if st.wanted.get(idx) == Some(&true) { push_unique(m); }
                    }
                }
            }
        }
    }
    out
}

unsafe fn mirror_active_listing(find_insert: extern "win64" fn(usize, *mut u8, *const u32) -> usize, append: extern "win64" fn(usize, usize, usize), base: usize, m: u64, orig_entries: &[(u32, u32, u32)], new_src: u32) {
    let Some(kval) = (unsafe { record_value(find_insert, base, new_src) }) else { return; };
    for &(pad_src, _, _) in orig_entries {
        if !(0x3000..=0x3013).contains(&pad_src) { continue; }
        let Some(pval) = (unsafe { record_value(find_insert, base, pad_src) }) else { continue; };
        for which in 0..2u64 {
            let p_list = pval + which * 0x10;
            let k_list = kval + which * 0x10;
            if unsafe { list_has(p_list, m) && !list_has(k_list, m) } { append(kval as usize, k_list as usize, m as usize); }
        }
    }
}

unsafe fn control_enabled(cptr: u64, count: usize, ctl: u16) -> bool {
    if cptr == 0 || usize::from(ctl) >= count { return true; }
    let flags = unsafe { ((cptr + (usize::from(ctl) * CONTROL_SIZE) as u64 + 0x158) as *const u8).read() };
    (flags & 0x02) != 0
}

unsafe fn scan_minigame_active(base: u64, minigame_ctls: &[u16], camera_look_ctls: &[u16]) -> (StickContext, Option<u16>) {
    let (count, cptr) = unsafe { controls_header(base) }.unwrap_or((0, 0));
    let hdr = (base as usize + SOURCES_CAP) as *const u8;
    let groups = (unsafe { hdr.cast::<u32>().read_unaligned() } & 0x0fff_ffff) as usize;
    let gptr = unsafe { hdr.add(8).cast::<u64>().read_unaligned() };
    if groups == 0 || groups >= 4096 || !ptr_ok(gptr) || (minigame_ctls.is_empty() && camera_look_ctls.is_empty()) {
        return (StickContext::Idle, None);
    }
    let mut known: Option<u16> = None;
    let mut any_camera_look = false;
    let mut radio: Option<u16> = None;
    let mut first_active_non_camera: Option<u16> = None;
    unsafe {
        for g in 0..groups {
            let blk = gptr + (g * 0x790) as u64;
            for j in 0..16u64 {
                let ctrl = ((blk + j) as *const u8).read();
                if ctrl >= 0x80 { continue; }
                let rec = blk + 0x10 + j * 0x78;
                let key = (rec as *const u32).read_unaligned();
                if key != RIGHT_X && key != RIGHT_Y { continue; }
                for (cnt_off, ptr_off) in [(0x0cu64, 0x10u64), (0x1cu64, 0x20u64)] {
                    let n = ((rec + cnt_off) as *const u32).read_unaligned() as usize;
                    let p = ((rec + ptr_off) as *const u64).read_unaligned();
                    if n == 0 || n > 256 || !ptr_ok(p) { continue; }
                    for q in 0..n {
                        let m = ((p + (q * 8) as u64) as *const u64).read_unaligned();
                        if !ptr_ok(m) { continue; }
                        let ctl = ((m + 0x18) as *const u16).read_unaligned();
                        if ((m + 0x41) as *const u8).read() != 1 { continue; }
                        if !control_enabled(cptr, count, ctl) { continue; }
                        if minigame_ctls.contains(&ctl) {
                            known.get_or_insert(ctl);
                            continue;
                        }
                        if camera_look_ctls.contains(&ctl) {
                            any_camera_look = true;
                        } else if !any_camera_look && radio.is_none() {
                            first_active_non_camera.get_or_insert(ctl);
                            if cptr != 0 && usize::from(ctl) < count && control_hash(cptr, usize::from(ctl)) == RADIO_STICK_HASH {
                                radio = Some(ctl);
                            }
                        }
                    }
                }
            }
        }
    }
    if known.is_some() {
        (StickContext::Minigame, known)
    } else if any_camera_look || camera_look_ctls.is_empty() {
        (StickContext::Idle, None)
    } else if radio.is_some() {
        (StickContext::Radio, radio)
    } else if first_active_non_camera.is_some() {
        (StickContext::Inferred, first_active_non_camera)
    } else {
        (StickContext::Idle, None)
    }
}

unsafe fn bind_actions(base: usize, st: &mut EngineState, count: usize, cptr: u64, cands: &[u64]) {
    let alloc: extern "win64" fn(usize, usize) -> usize = unsafe { std::mem::transmute(base + GAME_ALLOC) };
    let find_insert: extern "win64" fn(usize, *mut u8, *const u32) -> usize = unsafe { std::mem::transmute(base + MAP_FIND_INSERT) };
    let append: extern "win64" fn(usize, usize, usize) = unsafe { std::mem::transmute(base + LIST_APPEND) };
    if !st.sources_registered {
        for slot in 0..SLOT_COUNT {
            for key in [button_src(slot), combo_src(slot)] {
                let mut out = [0u8; 0x40];
                find_insert(base + SOURCES_CAP, out.as_mut_ptr(), &key);
            }
        }
        st.sources_registered = true;
    }
    let mut newly_patched = 0u32;
    for &m in cands {
        let ctl = usize::from(unsafe { ((m + 0x18) as *const u16).read_unaligned() });
        if ctl >= count { continue; }
        let hash = unsafe { control_hash(cptr, ctl) };
        let Some(slot) = slot_for_hash(hash) else { continue; };
        let cur_set = unsafe { ((m + 0x10) as *const u64).read_unaligned() };
        if !ptr_ok(cur_set) { continue; }
        if st.patched.get(&m) == Some(&cur_set) { continue; }
        let cap = unsafe { (cur_set as *const u32).read_unaligned() } as usize;
        let cnt = unsafe { ((cur_set + 4) as *const u32).read_unaligned() } as usize;
        let eptr = unsafe { ((cur_set + 8) as *const u64).read_unaligned() };
        if cnt == 0 || cnt > 32 || cap < cnt || !ptr_ok(eptr) { continue; }
        let mut entries: Vec<(u32, u32, u32)> = Vec::with_capacity(cnt);
        for j in 0..cnt {
            let at = eptr + (j * 12) as u64;
            let a = unsafe { (at as *const u32).read_unaligned() };
            let b = unsafe { ((at + 4) as *const u32).read_unaligned() };
            let c = unsafe { ((at + 8) as *const u32).read_unaligned() };
            entries.push((a, b, c));
        }
        let vt = unsafe { (m as *const u64).read_unaligned() }.wrapping_sub(base as u64);
        let active = unsafe { ((m + 0x41) as *const u8).read() } == 1;
        match vt {
            CLASS_PLAIN => {
                let bsrc = button_src(slot);
                if entries.iter().any(|e| e.0 == bsrc || e.1 == bsrc) {
                    st.patched.insert(m, cur_set);
                    SLOT_USES_BUTTON[slot].store(true, Ordering::Release);
                    continue;
                }
                let st_cnt = unsafe { ((m + 0x4c) as *const u32).read_unaligned() } as usize;
                let st_ptr = unsafe { ((m + 0x50) as *const u64).read_unaligned() };
                let rs_cnt = unsafe { ((m + 0x2c) as *const u32).read_unaligned() } as usize;
                let owner = unsafe { ((m + 0x08) as *const u64).read_unaligned() };
                if st_cnt != cnt || st_cnt > 32 || rs_cnt != cnt || !ptr_ok(st_ptr) || !ptr_ok(owner) { continue; }
                let fresh = u64::from(unsafe { ((owner + 0x10) as *const u32).read_unaligned() });
                let total = cnt + 1;
                let pad_mode = entries.iter().find(|e| e.0 >= 0x3000 && !is_stick(e.0)).map_or(0, |e| e.2);
                let states = alloc(8, total * 8);
                let new_set = alloc(8, 0x10 + total * 12);
                if states == 0 || new_set == 0 { continue; }
                unsafe {
                    std::ptr::copy_nonoverlapping(st_ptr as *const u8, states as *mut u8, st_cnt * 8);
                    ((states + st_cnt * 8) as *mut u64).write_unaligned(fresh);
                    let hdr = new_set as *mut u32;
                    hdr.write_unaligned(total as u32);
                    hdr.add(1).write_unaligned(total as u32);
                    ((new_set + 8) as *mut u64).write_unaligned((new_set + 0x10) as u64);
                    let ents = new_set + 0x10;
                    std::ptr::copy_nonoverlapping(eptr as *const u8, ents as *mut u8, cnt * 12);
                    let extra = (ents + cnt * 12) as *mut u32;
                    extra.write_unaligned(bsrc);
                    extra.add(1).write_unaligned(NO_SOURCE);
                    extra.add(2).write_unaligned(pad_mode);
                    std::sync::atomic::fence(Ordering::Release);
                    ((m + 0x50) as *mut u64).write_volatile(states as u64);
                    ((m + 0x48) as *mut u32).write_volatile(total as u32);
                    ((m + 0x4c) as *mut u32).write_volatile(total as u32);
                    std::sync::atomic::fence(Ordering::Release);
                    ((m + 0x10) as *mut u64).write_volatile(new_set as u64);
                }
                if active { unsafe { mirror_active_listing(find_insert, append, base, m, &entries, bsrc) }; }
                SLOT_USES_BUTTON[slot].store(true, Ordering::Release);
                st.patched.insert(m, new_set as u64);
                newly_patched += 1;
                if !st.logged_hashes.contains(&hash) {
                    st.logged_hashes.push(hash);
                    tracing::info!(action = label_for_hash(hash), source = format_args!("{bsrc:#x}"), kind = "plain", active, "native actions: bound action");
                }
            }
            CLASS_STEPS | CLASS_THRESHOLD => {
                let csrc = combo_src(slot);
                if entries.iter().any(|e| e.1 == csrc) {
                    st.patched.insert(m, cur_set);
                    SLOT_USES_COMBO[slot].store(true, Ordering::Release);
                    continue;
                }
                let mut changed = false;
                let mut new_entries = entries.clone();
                for entry in &mut new_entries {
                    if entry.1 == NO_SOURCE && entry.0 >= 0x3000 && !is_stick(entry.0) { entry.1 = csrc; changed = true; }
                }
                if !changed { continue; }
                let new_set = alloc(8, 0x10 + cnt * 12);
                if new_set == 0 { continue; }
                unsafe {
                    let hdr = new_set as *mut u32;
                    hdr.write_unaligned(cnt as u32);
                    hdr.add(1).write_unaligned(cnt as u32);
                    ((new_set + 8) as *mut u64).write_unaligned((new_set + 0x10) as u64);
                    for (j, &(a, b, c)) in new_entries.iter().enumerate() {
                        let at = (new_set + 0x10 + j * 12) as *mut u32;
                        at.write_unaligned(a);
                        at.add(1).write_unaligned(b);
                        at.add(2).write_unaligned(c);
                    }
                    std::sync::atomic::fence(Ordering::Release);
                    ((m + 0x10) as *mut u64).write_volatile(new_set as u64);
                }
                if active { unsafe { mirror_active_listing(find_insert, append, base, m, &entries, csrc) }; }
                SLOT_USES_COMBO[slot].store(true, Ordering::Release);
                st.patched.insert(m, new_set as u64);
                newly_patched += 1;
                if !st.logged_hashes.contains(&hash) {
                    st.logged_hashes.push(hash);
                    tracing::info!(action = label_for_hash(hash), source = format_args!("{csrc:#x}"), kind = if vt == CLASS_STEPS { "steps" } else { "threshold" }, active, "native actions: bound action");
                }
            }
            _ => {}
        }
    }
    if newly_patched > 0 { tracing::debug!(newly_patched, total = st.patched.len(), "native actions: mapping scan updated"); }
}

unsafe fn feed_slots(base: usize, cfg: Settings, in_world: bool) {
    let desired: [bool; SLOT_COUNT] = [
        in_world && vk_down(cfg.switch_shoulder),
        in_world && vk_down(cfg.dive),
    ];
    let set: extern "win64" fn(usize, *mut f32, u32, *const u32, f32) = unsafe { std::mem::transmute(base + KBM_SET_SOURCE) };
    for (slot, &down) in desired.iter().enumerate() {
        let value = if down { 1.0f32 } else { 0.0f32 };
        if SLOT_USES_BUTTON[slot].load(Ordering::Acquire) {
            let mut state = f32::from_bits(SLOT_BTN_STATE[slot].load(Ordering::Relaxed));
            if state != value {
                let flags: u32 = if down { 7 } else { 0xb };
                set(base + KBM_DEVICE, &mut state, button_src(slot), &flags, value);
                SLOT_BTN_STATE[slot].store(value.to_bits(), Ordering::Relaxed);
            }
        }
        if SLOT_USES_COMBO[slot].load(Ordering::Acquire) {
            let mut state = f32::from_bits(SLOT_COMBO_STATE[slot].load(Ordering::Relaxed));
            if state != value {
                let flags: u32 = 3;
                set(base + KBM_DEVICE, &mut state, combo_src(slot), &flags, value);
                SLOT_COMBO_STATE[slot].store(value.to_bits(), Ordering::Relaxed);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vehicle::Seat;

    #[test]
    fn stick_context_resolves_radio_on_foot_to_minigame() {
        assert_eq!(StickContext::resolve(StickContext::Radio as u8, || Seat::None), StickContext::Minigame);
        assert_eq!(StickContext::resolve(StickContext::Radio as u8, || Seat::Driver), StickContext::Radio);
        assert_eq!(StickContext::resolve(StickContext::Minigame as u8, || Seat::None), StickContext::Minigame);
        assert_eq!(StickContext::resolve(StickContext::Inferred as u8, || Seat::None), StickContext::Inferred);
        assert_eq!(StickContext::resolve(255, || Seat::None), StickContext::Idle);
    }

    #[test]
    fn minigame_hash_tables_cover_known_controls() {
        assert_eq!(joaat("INPUT_LOCKPICK_RIGHT_LR"), 0xbd20_44f6);
        assert!(MINIGAME_RIGHT_STICK_HASHES.contains(&0xbd20_44f6));
        assert!(MINIGAME_RIGHT_STICK_HASHES.contains(&joaat("INPUT_MINIGAME_FISHING_RIGHT_AXIS_X")));
        assert!(CAMERA_LOOK_RIGHT_STICK_HASHES.contains(&joaat("INPUT_LOOK_LR")));
        assert_eq!(slot_for_hash(HASH_SWITCH_SHOULDER), Some(SLOT_SWITCH_SHOULDER));
    }
}
