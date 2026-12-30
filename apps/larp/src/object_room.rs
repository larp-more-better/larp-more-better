//! More room for objects of the world that are there in full, and for named
//! engine objects. Ported from TrustNo1/Darner commits `b20897c` & `bc59b57`
//! (`native/crates/darner-pc/src/engine/object_room.rs`, GPL-3.0-or-later).
//!
//! 1. World-object pool (`+0x05BB_10E0`): doubles from `1,500` to `3,000`
//!    places (`+2.7 MiB`), avoiding pool exhaustion traps at `+0x515566b`.
//! 2. Named-object pool (`+0x05DC_1020`): expands from `40,000` to `60,000`
//!    places (`+0.3 MiB`), avoiding pool exhaustion traps at `+0x3e425da`.
//!
//! On by default for build `b99f876b`; set `LARP_OBJECT_ROOM=0` to disable.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed};

const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// Where the engine asks its list of pools how many places the world-object pool has.
const AT: usize = 0x05BB_10E0;
const ASKS: [u8; 5] = [0xE8, 0x5B, 0xDE, 0x51, 0xFF]; // call +0x50cef40
/// How many places there are now. (A handle has 17 bits for the place.)
const PLACES: u32 = 3000;

/// Where the engine asks for the named-object pool's size, and how many places it gets.
const NAMED_AT: usize = 0x05DC_1020;
const NAMED_ASKS: [u8; 5] = [0xE8, 0x1B, 0xDF, 0x30, 0xFF]; // call +0x50cef40
const NAMED_PLACES: u32 = 60_000;

/// Where the engine has the pools' addresses, and in a pool: capacity and active count.
#[cfg_attr(not(test), allow(dead_code))]
const POOL: usize = 0x098F_1478;
#[allow(dead_code)]
const NAMED_POOL: usize = 0x098D_26A0;
const COUNT: usize = 0xC;
const USED: usize = 0x10;

static BASE: AtomicUsize = AtomicUsize::new(0);

/// How many places are in use in the pool whose address is at `pool`, and its capacity.
///
/// # Safety
/// `base` is where the program of this build is mapped.
#[cfg_attr(not(test), allow(dead_code))]
unsafe fn used(base: usize, pool: usize) -> Option<(u32, u32)> {
    // SAFETY: by contract; the engine sets the address once the pool is made, and keeps it.
    unsafe {
        let pool = (*((base + pool) as *const AtomicUsize)).load(Relaxed);
        let at = |field: usize| (*((pool + field) as *const AtomicU32)).load(Relaxed);
        (pool != 0).then(|| (at(USED), at(COUNT)))
    }
}

/// The constant `mov eax, places` replacement for the pool-size lookup call.
const fn says(places: u32) -> [u8; 5] {
    let n = places.to_le_bytes();
    [0xB8, n[0], n[1], n[2], n[3]]
}

fn disabled(raw: Option<&str>) -> bool {
    matches!(
        raw.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "off" | "false" | "no")
    )
}

/// Expands both engine object pools before any title thread starts.
///
/// # Safety
/// The title image (`blake3_hex`) is mapped at `base` and no title thread runs yet.
pub(crate) unsafe fn install(blake3_hex: &str, base: usize) {
    if blake3_hex != BUILD {
        return;
    }
    if disabled(std::env::var("LARP_OBJECT_ROOM").ok().as_deref()) {
        tracing::info!("object room: off (LARP_OBJECT_ROOM=0)");
        return;
    }
    let world_patch = says(PLACES);
    // SAFETY: startup only before title threads start; `patch` checks exact expected bytes.
    if let Err(e) = unsafe { larp_loader::patch(base + AT, &ASKS, &world_patch) } {
        tracing::warn!("object room: world-object pool not patched: {e}");
        return;
    }
    let named_patch = says(NAMED_PLACES);
    // SAFETY: as above; roll back the first site if the second fails.
    if let Err(e) = unsafe { larp_loader::patch(base + NAMED_AT, &NAMED_ASKS, &named_patch) } {
        let rollback = unsafe { larp_loader::patch(base + AT, &world_patch, &ASKS) };
        tracing::warn!(?rollback, "object room: named-object pool not patched: {e}");
        return;
    }
    BASE.store(base, Relaxed);
    tracing::info!(
        "object room: expanded world-object pool (1500 -> {PLACES}) and named-object pool (40000 -> {NAMED_PLACES}) (LARP_OBJECT_ROOM=0 disables)"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pool_is_told_its_places() {
        assert_eq!(says(PLACES), [0xB8, 0xB8, 0x0B, 0, 0]);
        // (The last handle's place, 0x1ffff, means none, and the one before it ends the free list.)
        const { assert!(PLACES > 1500 && PLACES < 0x1_FFFE) };
        let by = i32::from_le_bytes(ASKS[1..].try_into().unwrap());
        assert_eq!((AT + 5).wrapping_add_signed(by as isize), 0x050C_EF40);

        // The second pool's: 0xfffe ends the list of its free places.
        assert_eq!(says(NAMED_PLACES), [0xB8, 0x60, 0xEA, 0, 0]);
        const { assert!(NAMED_PLACES > 40_000 && NAMED_PLACES < 0xFFFE) };
        let by = i32::from_le_bytes(NAMED_ASKS[1..].try_into().unwrap());
        assert_eq!((NAMED_AT + 5).wrapping_add_signed(by as isize), 0x050C_EF40);
    }

    #[test]
    fn the_places_in_use_are_read_from_the_pool() {
        let pool = [0u32, 0, 0x730, 3000, 1234, 0];
        let mut address = 0usize;
        // SAFETY: synthetic base so `base + POOL` points to `address`.
        let check = |address: &usize| unsafe {
            used((address as *const usize as usize).wrapping_sub(POOL), POOL)
        };
        assert_eq!(check(&address), None);
        address = pool.as_ptr() as usize;
        assert_eq!(check(&address), Some((1234, 3000)));
    }

    #[test]
    fn switch_defaults_on_unless_zero() {
        assert!(!disabled(None));
        assert!(!disabled(Some("1")));
        assert!(disabled(Some("0")));
        assert!(disabled(Some("off")));
        assert!(disabled(Some("FALSE")));
    }

    #[test]
    fn shipped_title_pe_matches_object_room_sites() {
        let Some(path) = std::env::var_os("LARP_TEST_TITLE_EXE") else { return };
        let bytes = std::fs::read(&path).expect("read title PE");
        // Parse PE32+ section headers to translate RVA -> file offset.
        let pe = u32::from_le_bytes(bytes[0x3c..0x40].try_into().unwrap()) as usize;
        let sections = u16::from_le_bytes(bytes[pe + 6..pe + 8].try_into().unwrap()) as usize;
        let opt_size = u16::from_le_bytes(bytes[pe + 20..pe + 22].try_into().unwrap()) as usize;
        let sec_base = pe + 24 + opt_size;
        let rva_to_off = |rva: usize| -> usize {
            for i in 0..sections {
                let s = sec_base + i * 40;
                let vsize = u32::from_le_bytes(bytes[s + 8..s + 12].try_into().unwrap()) as usize;
                let vaddr = u32::from_le_bytes(bytes[s + 12..s + 16].try_into().unwrap()) as usize;
                let raw_size = u32::from_le_bytes(bytes[s + 16..s + 20].try_into().unwrap()) as usize;
                let raw_ptr = u32::from_le_bytes(bytes[s + 20..s + 24].try_into().unwrap()) as usize;
                if rva >= vaddr && rva < vaddr + vsize.max(raw_size) {
                    return raw_ptr + (rva - vaddr);
                }
            }
            panic!("RVA {rva:#x} not mapped in PE sections");
        };
        assert_eq!(&bytes[rva_to_off(AT)..rva_to_off(AT) + 5], &ASKS);
        assert_eq!(&bytes[rva_to_off(NAMED_AT)..rva_to_off(NAMED_AT) + 5], &NAMED_ASKS);
    }
}
