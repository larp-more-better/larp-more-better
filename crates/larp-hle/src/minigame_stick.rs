use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use larp_loader::callhook::{self, Regs};

const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const INPUT_UPDATE: usize = 0x0223_2ff0;
const INPUT_UPDATE_PROLOGUE: [u8; 6] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x48];
const LOCK_FN: usize = 0x0000_4b40;
const LOCK_FN_PROLOGUE: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57];
const UNLOCK_FN: usize = 0x04d9_dab0;
const UNLOCK_FN_PROLOGUE: [u8; 6] = [0x48, 0x8b, 0x01, 0xff, 0x49, 0x10];
const SYSTEM_LOCK: usize = 0x0ab7_7b98;
const CONTROLS_COUNT: usize = 0x0ab7_7bd4;
const CONTROL_SIZE: usize = 0x160;
const SOURCES_CAP: usize = 0x0ab7_7e80;
const RIGHT_X: u32 = 0x3012;
const RIGHT_Y: u32 = 0x3013;

const MINIGAME_HASHES: &[u32] = &[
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

static BASE: AtomicUsize = AtomicUsize::new(0);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static SEEN: Mutex<Vec<u32>> = Mutex::new(Vec::new());

const fn joaat(name: &str) -> u32 {
    let bytes = name.as_bytes();
    let mut hash: u32 = 0;
    let mut i = 0;
    while i < bytes.len() {
        hash = hash.wrapping_add(bytes[i].to_ascii_lowercase() as u32);
        hash = hash.wrapping_add(hash << 10);
        hash ^= hash >> 6;
        i += 1;
    }
    hash = hash.wrapping_add(hash << 3);
    hash ^= hash >> 11;
    hash.wrapping_add(hash << 15)
}

fn is_minigame(hashes: &[u32]) -> bool {
    hashes.iter().any(|hash| MINIGAME_HASHES.contains(hash))
}

pub(crate) fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

pub fn install(blake3_hex: &str, base: usize) {
    if !blake3_hex.eq_ignore_ascii_case(BUILD) {
        tracing::info!(
            hash = blake3_hex,
            "minigame mouse: off (no hook for this build)"
        );
        return;
    }
    let checks: [(usize, &[u8]); 3] = [
        (INPUT_UPDATE, &INPUT_UPDATE_PROLOGUE),
        (LOCK_FN, &LOCK_FN_PROLOGUE),
        (UNLOCK_FN, &UNLOCK_FN_PROLOGUE),
    ];
    for (rva, expected) in checks {
        let actual =
            unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) };
        if actual != expected {
            tracing::warn!(rva, "minigame mouse: off (prologue differs)");
            return;
        }
    }
    BASE.store(base, Ordering::Release);
    match unsafe { callhook::hook_entry(base + INPUT_UPDATE, &INPUT_UPDATE_PROLOGUE, input_update) }
    {
        Ok(()) => tracing::info!("minigame mouse: on"),
        Err(error) => {
            BASE.store(0, Ordering::Release);
            tracing::warn!(%error, "minigame mouse: off (hook not placed)");
        }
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
        let hashes = right_stick_controls(base);
        unlock(base + SYSTEM_LOCK);
        publish(hashes);
    });
}

fn publish(hashes: Vec<u32>) {
    ACTIVE.store(is_minigame(&hashes), Ordering::Release);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if *seen != hashes {
        tracing::info!(
            controls = ?hashes.iter().map(|hash| format!("{hash:#010x}")).collect::<Vec<_>>(),
            minigame = is_minigame(&hashes),
            "minigame mouse: right-stick controls changed"
        );
        *seen = hashes;
    }
}

fn plausible(address: u64) -> bool {
    address >= 0x1_0000 && (address >> 47) == 0 && (address & 3) == 0
}

unsafe fn read<T: Copy>(address: u64) -> T {
    unsafe { (address as *const T).read_unaligned() }
}

unsafe fn right_stick_controls(base: usize) -> Vec<u32> {
    let mut hashes = Vec::new();
    unsafe {
        let count = read::<u32>((base + CONTROLS_COUNT) as u64) as usize;
        let controls = read::<u64>((base + CONTROLS_COUNT + 4) as u64);
        let groups = (read::<u32>((base + SOURCES_CAP) as u64) & 0x0fff_ffff) as usize;
        let table = read::<u64>((base + SOURCES_CAP + 8) as u64);
        if count == 0
            || count >= 100_000
            || !plausible(controls)
            || groups >= 4096
            || !plausible(table)
        {
            return hashes;
        }
        for group in 0..groups {
            let block = table + (group * 0x790) as u64;
            for slot in 0..16u64 {
                if read::<u8>(block + slot) >= 0x80 {
                    continue;
                }
                let record = block + 0x10 + slot * 0x78;
                if !matches!(read::<u32>(record), RIGHT_X | RIGHT_Y) {
                    continue;
                }
                for (count_offset, list_offset) in [(0x0c_u64, 0x10_u64), (0x1c, 0x20)] {
                    let length = read::<u32>(record + count_offset) as usize;
                    let list = read::<u64>(record + list_offset);
                    if length > 256 || !plausible(list) {
                        continue;
                    }
                    for entry in 0..length {
                        let mapping = read::<u64>(list + (entry * 8) as u64);
                        if !plausible(mapping) || read::<u8>(mapping + 0x41) != 1 {
                            continue;
                        }
                        let index = usize::from(read::<u16>(mapping + 0x18));
                        if index >= count {
                            continue;
                        }
                        let control = controls + (index * CONTROL_SIZE) as u64;
                        if read::<u8>(control + 0x158) & 0x02 == 0 {
                            continue;
                        }
                        hashes.push(read::<u32>(control + 0x128));
                    }
                }
            }
        }
    }
    hashes.sort_unstable();
    hashes.dedup();
    hashes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_minigame_control_among_others_turns_the_mouse_to_the_stick() {
        assert!(is_minigame(&[
            joaat("INPUT_LOOK_LR"),
            joaat("INPUT_LOCKPICK_LR")
        ]));
        assert!(is_minigame(&[0xbba2_a415]));
    }

    #[test]
    fn camera_look_alone_is_not_a_minigame() {
        assert!(!is_minigame(&[
            joaat("INPUT_LOOK_LR"),
            joaat("INPUT_LOOK_UD")
        ]));
        assert!(!is_minigame(&[]));
    }

    #[test]
    fn joaat_ignores_case() {
        assert_eq!(joaat("INPUT_LOOK_LR"), joaat("input_look_lr"));
    }
}
