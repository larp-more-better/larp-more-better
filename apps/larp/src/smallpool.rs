//! More elements for a pool of 16-byte elements that the title can run out
//! of (`larp_game::hooks::SmallPool`).
//!
//! The take (title+0x3E42545) reads the pool's free-list head and runs
//! `int3` at title+0x3E425DA when its low 16 bits are 0xFFFE, the empty
//! mark. Two sessions on one PC died so, 61 and 69 minutes in (issue #345),
//! both with 0xFFFE in the low half of rax. The pool is made once at boot
//! with the count the title's config gives; it is not known yet whether
//! that count is short for a long session's peak or whether elements are
//! never given back, so the elements in use are also logged as they grow.
//!
//! `LARP_SMALLPOOL_SCALE=<n>` (2 to 64; unset: 4; `1`, `0`, `off` or
//! empty: as the title has it): the pool is made with n times the count the
//! lookup gives, at most [`MAX_COUNT`]. An element is 16 bytes, so the most
//! this can cost is 512 KB.
//!
//! The size lookup is shared by every pool, so it is not detoured: the one
//! call of it in this pool's maker is retargeted, as `jobpool.rs` does. That
//! call is found here instead of being listed in the table: in the maker, the
//! only `call` whose destination is the lookup, after the pool's hash. If
//! there is not exactly one, nothing is placed.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::Duration;

use crate::jobpool::{Places, read_pool, scale_of};

const SWITCH: &str = "LARP_SMALLPOOL_SCALE";
/// The most elements a scaled pool gets: half of what its 16-bit index can
/// name, well below the 0xFFFE that marks an empty list.
const MAX_COUNT: u32 = 0x8000;
/// How often the elements in use are read.
const LOOK_EVERY: Duration = Duration::from_secs(5);
/// The shares of the pool, in percent, that are logged when first passed.
const MARKS: [u32; 5] = [25, 50, 75, 90, 100];

static LOOKUP: AtomicUsize = AtomicUsize::new(0);
static HASH: AtomicU32 = AtomicU32::new(0);
static SCALE: AtomicU32 = AtomicU32::new(1);
/// The count the title's config gave, for the log.
static STOCK: AtomicU32 = AtomicU32::new(0);

/// The count the pool is made with: `count` times `scale`, at most
/// [`MAX_COUNT`], never fewer than `count`.
fn scaled(count: u32, scale: u32) -> u32 {
    count.saturating_mul(scale).min(MAX_COUNT).max(count)
}

/// Where in `code` (which starts at `start` in the title) the pool's size is
/// looked up: the only `call rel32` that goes to `lookup`, if `hash` stands
/// before it. Its offset in `code` and its bytes.
fn find_call(code: &[u8], start: usize, lookup: usize, hash: u32) -> Result<(usize, [u8; 5]), String> {
    let mut calls = code.windows(5).enumerate().filter_map(|(at, w)| {
        let bytes: [u8; 5] = w.try_into().ok()?;
        let distance = i32::from_le_bytes([w[1], w[2], w[3], w[4]]);
        (w[0] == 0xE8 && (start + at + 5).checked_add_signed(distance as isize) == Some(lookup)).then_some((at, bytes))
    });
    let Some(found) = calls.next() else {
        return Err("no call of the size lookup in the pool's maker".to_owned());
    };
    if calls.next().is_some() {
        return Err("more than one call of the size lookup in the pool's maker".to_owned());
    }
    if !code[..found.0].windows(4).any(|w| w == hash.to_le_bytes()) {
        return Err(format!("the pool's hash {hash:#010x} is not before the size lookup's call"));
    }
    Ok(found)
}

/// In place of the maker's call of the title's lookup `(table, buckets,
/// hash, default) -> count`: the lookup as it is, then, for this pool's
/// hash, the scale.
extern "system" fn size_looked_up(table: usize, buckets: u32, hash: u32, default: u32) -> u32 {
    // SAFETY: the title's lookup, with its own arguments.
    let lookup: extern "system" fn(usize, u32, u32, u32) -> u32 = unsafe { std::mem::transmute(LOOKUP.load(Ordering::Acquire)) };
    let count = lookup(table, buckets, hash, default);
    if hash != HASH.load(Ordering::Relaxed) {
        return count;
    }
    let made = scaled(count, SCALE.load(Ordering::Relaxed));
    STOCK.store(count, Ordering::Relaxed);
    tracing::info!("small pool: the title's config gives {count} elements (pool {hash:#010x}); made with {made} ({SWITCH})");
    made
}

/// The marks of [`MARKS`] already said.
#[derive(Debug, Default)]
struct Marks(usize);

impl Marks {
    /// The highest mark `in_use` of `count` passes that was not said yet.
    fn pass(&mut self, count: u32, in_use: u32) -> Option<u32> {
        let passed = MARKS.iter().take_while(|&&m| count != 0 && u64::from(in_use) * 100 >= u64::from(count) * u64::from(m)).count();
        if passed <= self.0 {
            return None;
        }
        self.0 = passed;
        Some(MARKS[passed - 1])
    }
}

/// Logs the elements in use as they first pass each mark, until the pool is
/// freed or is not the object the table says.
fn watch(at: Places, element_size: u32) {
    let mut marks = Marks::default();
    let mut seen = false;
    loop {
        std::thread::sleep(LOOK_EVERY);
        match read_pool(at) {
            Some([size, ..]) if size != element_size => {
                tracing::warn!("small pool: its element size is {size:#x}, not {element_size:#x}: not the pool the table names; not watched");
                return;
            }
            Some([_, count, in_use]) => {
                seen = true;
                if let Some(mark) = marks.pass(count, in_use) {
                    let stock = STOCK.load(Ordering::Relaxed);
                    tracing::info!("small pool: {in_use} of {count} elements in use, {mark}% passed for the first time (the title's own count: {stock})");
                }
            }
            None if seen => return,
            None => {}
        }
    }
}

/// Retargets the pool maker's size lookup, in the image at `base`, if it is a
/// build we have the pool for. Call before the title runs.
pub fn install(blake3_hex: &str, base: usize) {
    let scale = match scale_of(SWITCH, std::env::var(SWITCH).ok().as_deref()) {
        Ok(Some(scale)) => scale,
        Ok(None) => return,
        Err(e) => {
            tracing::warn!("small pool: {e}; the pool is made as the title has it");
            return;
        }
    };
    let Some(p) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.small_pool) else {
        tracing::debug!("hook: none for this build (small pool)");
        return;
    };
    // SAFETY: the table is for this exact image (its hash), mapped at `base`.
    let code = unsafe { std::slice::from_raw_parts((base + p.maker) as *const u8, p.maker_end - p.maker) };
    let (at, bytes) = match find_call(code, p.maker, p.lookup, p.hash) {
        Ok(found) => found,
        Err(why) => {
            tracing::warn!("hook: the small pool's size lookup not placed: {why}; the pool is made as the title has it");
            return;
        }
    };
    LOOKUP.store(base + p.lookup, Ordering::Release);
    HASH.store(p.hash, Ordering::Relaxed);
    SCALE.store(scale, Ordering::Relaxed);
    let rva = p.maker + at;
    // SAFETY: a direct call of the lookup in mapped code, its bytes just read; the hook has the
    // lookup's signature; no title code runs yet.
    if let Err(e) = unsafe { larp_loader::call_site(base + rva, &bytes, size_looked_up as *const () as usize) } {
        tracing::warn!("hook: the small pool's size lookup at title+{rva:#x} not placed: {e}; the pool is made as the title has it");
        return;
    }
    tracing::info!("hook: the small pool's size lookup at title+{rva:#x} (scale {scale})");
    let places = Places { global: base + p.pool, element_size_at: p.element_size_at, count_at: p.count_at, in_use_at: p.in_use_at };
    let element_size = p.element_size;
    if let Err(e) = std::thread::Builder::new().name("larp smallpool".into()).spawn(move || watch(places, element_size)) {
        tracing::warn!("small pool: not watched: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: usize = 0x5DC_1000;
    const LOOKUP_AT: usize = 0x50C_EF40;
    const POOL: u32 = 0xFD0C_01EF;

    fn call(at: usize, to: usize) -> [u8; 5] {
        let d = (to as i64 - (START + at + 5) as i64) as i32;
        let d = d.to_le_bytes();
        [0xE8, d[0], d[1], d[2], d[3]]
    }

    /// A maker: nops, `mov r8d, hash`, another function's call, the lookup's.
    fn maker(hash: u32) -> Vec<u8> {
        let mut code = vec![0x90u8; 0x61];
        code[0x10..0x12].copy_from_slice(&[0x41, 0xB8]);
        code[0x12..0x16].copy_from_slice(&hash.to_le_bytes());
        code[0x20..0x25].copy_from_slice(&call(0x20, 0x12_3456));
        code[0x30..0x35].copy_from_slice(&call(0x30, LOOKUP_AT));
        code
    }

    #[test]
    fn the_lookups_call_is_found() {
        assert_eq!(find_call(&maker(POOL), START, LOOKUP_AT, POOL), Ok((0x30, call(0x30, LOOKUP_AT))));
    }

    #[test]
    fn other_code_is_left_alone() {
        // No call of the lookup, another pool's hash, the hash only after the call, two calls.
        assert!(find_call(&[0x90; 0x61], START, LOOKUP_AT, POOL).is_err());
        assert!(find_call(&maker(0x2B86_8553), START, LOOKUP_AT, POOL).is_err());
        let mut late = maker(0);
        late[0x40..0x44].copy_from_slice(&POOL.to_le_bytes());
        assert!(find_call(&late, START, LOOKUP_AT, POOL).is_err());
        let mut two = maker(POOL);
        two[0x50..0x55].copy_from_slice(&call(0x50, LOOKUP_AT));
        assert!(find_call(&two, START, LOOKUP_AT, POOL).is_err());
        // A call cut off by the end of the maker.
        assert!(find_call(&maker(POOL)[..0x34], START, LOOKUP_AT, POOL).is_err());
        assert!(find_call(&[], START, LOOKUP_AT, POOL).is_err());
    }

    #[test]
    fn scaled_stays_within_the_index() {
        let p = larp_game::hooks::hooks("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
            .and_then(|h| h.small_pool)
            .expect("1.0.2.1 small_pool entry");
        assert!(MAX_COUNT < p.empty);
        assert_eq!(scaled(1, 4), 4);
        assert_eq!(scaled(1000, 4), 4000);
        assert_eq!(scaled(20_000, 4), MAX_COUNT);
        assert_eq!(scaled(50_000, 4), 50_000, "never fewer than the title asks for");
        assert_eq!((p.maker, p.lookup, p.hash), (START, LOOKUP_AT, POOL));
        assert_eq!(0x3E4_2545 + 7 + 0x5A9_0154, p.pool, "the take's own load of the pool");
    }

    extern "system" fn a_thousand(_: usize, _: u32, _: u32, _: u32) -> u32 {
        1000
    }

    #[test]
    fn only_this_pool_is_scaled() {
        LOOKUP.store(a_thousand as *const () as usize, Ordering::Release);
        HASH.store(POOL, Ordering::Relaxed);
        SCALE.store(4, Ordering::Relaxed);
        assert_eq!(size_looked_up(0, 0, POOL, 1), 4000);
        assert_eq!(size_looked_up(0, 0, 0x2B86_8553, 1), 1000);
    }

    #[test]
    fn each_mark_is_said_once() {
        let mut m = Marks::default();
        assert_eq!(m.pass(0, 0), None);
        assert_eq!(m.pass(1000, 249), None);
        assert_eq!(m.pass(1000, 250), Some(25));
        assert_eq!(m.pass(1000, 100), None);
        assert_eq!(m.pass(1000, 300), None);
        assert_eq!(m.pass(1000, 800), Some(75), "the marks jumped over are not said late");
        assert_eq!(m.pass(1000, 1000), Some(100));
        assert_eq!(m.pass(1000, 1000), None);
    }
}
