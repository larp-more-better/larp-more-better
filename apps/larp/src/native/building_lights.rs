// SPDX-License-Identifier: GPL-3.0-or-later
//! Port of diesel/Cobalt's building-light and city-lamp visibility fixes.
//! https://git.gtahub.st/diesel/cobalt, a47d90d, crates/hustler-pc/src/engine/hidden_lamps.rs
//! Adapted for LMB's native loader and present counter. Each feature has its
//! own validation and enable switch. No changes to the on-disk executable.

#[path = "city_count.rs"]
mod city_count;
#[path = "lamp_hand.rs"]
mod hand;

use std::sync::atomic::{
    AtomicBool, AtomicU8, AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};

const HIDDEN: usize = 0x4dd42b0;
const ROOMS: usize = 0x1116f10;
const OUTSIDE: usize = 0x8982120;
const KEEP: u32 = 12;
const WAYS: usize = 4;
const BUCKETS: usize = 1 << 14;

static BASE: AtomicUsize = AtomicUsize::new(0);
static LIST_ACTIVE: AtomicBool = AtomicBool::new(false);
static CULL_ACTIVE: AtomicBool = AtomicBool::new(false);

/// A direct call, its expected destination and the replacement with the same ABI.
struct Site(usize, usize, usize);

fn code<const N: usize>(image: &larp_loader::LoadedImage, at: usize, bytes: [u8; N]) -> bool {
    super::read_baked_code::<N>(image, ".text", at as u32) == Some(bytes)
}

fn data(image: &larp_loader::LoadedImage, at: usize, length: usize) -> bool {
    let Some(end) = at.checked_add(length) else {
        return false;
    };
    end <= image.info().size_of_image as usize
        && image.info().sections.iter().any(|s| {
            s.name == ".data"
                && s.characteristics & 0xe000_0000 == 0xc000_0000
                && at >= s.rva as usize
                && end <= s.rva as usize + s.virtual_size as usize
        })
}

impl Site {
    fn original(&self) -> [u8; 5] {
        let rel = (self.1 as i32 - self.0 as i32 - 5).to_le_bytes();
        [0xe8, rel[0], rel[1], rel[2], rel[3]]
    }
}

/// # Safety
/// All sites must have the verified target ABI and be idle at startup.
/// Callbacks forward to the original until the entire group has succeeded.
unsafe fn enable(
    image: &larp_loader::LoadedImage,
    name: &str,
    valid: bool,
    sites: &[Site],
    active: &AtomicBool,
) -> bool {
    if !valid || !sites.iter().all(|s| code(image, s.0, s.original())) {
        tracing::warn!(
            name,
            "building lights: incompatible code or data, leaving group unchanged"
        );
        return false;
    }
    for (i, site) in sites.iter().enumerate() {
        // SAFETY: checked the entire group before installing any call.
        if let Err(error) =
            unsafe { larp_loader::call_site(image.base() + site.0, &site.original(), site.2) }
        {
            tracing::warn!(name, %error, "building lights: group disabled, restoring calls");
            for prev in sites[..i].iter().rev() {
                if let Some(new) = super::read_baked_code::<5>(image, ".text", prev.0 as u32) {
                    // SAFETY: only this function has modified the preceding sites.
                    // Even if restoration fails, their callbacks remain pass-through.
                    if let Err(error) =
                        unsafe { larp_loader::patch(image.base() + prev.0, &new, &prev.original()) }
                    {
                        tracing::warn!(name, %error, "building lights: forwarding original call");
                    }
                }
            }
            return false;
        }
    }
    active.store(true, Release);
    true
}

struct History {
    slots: [[AtomicU64; WAYS]; BUCKETS],
    calls: AtomicU64,
    kept: AtomicU64,
}

static LIST: History = History::new();
static PART: History = History::new();
static SET: History = History::new();

impl History {
    const fn new() -> Self {
        Self {
            slots: [const { [const { AtomicU64::new(0) }; WAYS] }; BUCKETS],
            calls: AtomicU64::new(0),
            kept: AtomicU64::new(0),
        }
    }

    fn filter(&self, name: &str, high: [u32; 3], low: [u32; 3], answer: u8, present: u64) -> u8 {
        self.calls.fetch_add(1, Relaxed);
        let key = high
            .into_iter()
            .chain(low)
            .fold(0xcbf2_9ce4_8422_2325, |h: u64, n| {
                let mixed = (h ^ u64::from(n)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                mixed ^ (mixed >> 29)
            });
        let bucket = &self.slots[key as usize % BUCKETS];
        if retain(bucket, key, present as u32, answer != 0) {
            let count = self.kept.fetch_add(1, Relaxed).wrapping_add(1);
            if count.is_power_of_two() {
                tracing::info!(
                    name,
                    count,
                    last_present = present,
                    "building lights: kept visible"
                );
            }
            0
        } else {
            answer
        }
    }
}

/// Restore only a box genuinely visible in the previous 12 presents.
/// A retained result never renews its own history. Each atomic contains
/// both the key tag and the frame, so an eviction cannot mix two owners.
fn retain(bucket: &[AtomicU64; WAYS], key: u64, frame: u32, hidden: bool) -> bool {
    const MASK: u64 = 0xffff_ffff_0000_0000;
    let tag = key & MASK;
    let mut victim = &bucket[0];
    let mut oldest = i32::MIN;
    for cell in bucket {
        let old = cell.load(Relaxed);
        let age = frame.wrapping_sub(old as u32) as i32;
        if old != 0 && old & MASK == tag {
            // A worker recording the next frame may already have seen it.
            if hidden {
                return (-1..=KEEP as i32).contains(&age);
            }
            // A much older entry can look negative across the 32-bit wrap.
            if !(-1..=0).contains(&age) {
                cell.store(tag | u64::from(frame), Relaxed);
            }
            return false;
        }
        let score = if old == 0 || age < -1 { i32::MAX } else { age };
        if score > oldest {
            oldest = score;
            victim = cell;
        }
    }
    if !hidden {
        victim.store(tag | u64::from(frame), Relaxed);
    }
    false
}

type Corner = *const [u32; 4];
type Occluded = unsafe extern "system" fn(Corner, Corner, usize) -> u8;

unsafe fn visibility(
    high: Corner,
    low: Corner,
    camera: usize,
    history: &History,
    active: &AtomicBool,
    name: &str,
) -> u8 {
    // SAFETY: registration checks the original visibility function and every
    // selected caller. Only read the three initialized XYZ words of each
    // caller-owned corner, before invoking the engine with its own arguments.
    let original = unsafe { std::mem::transmute::<usize, Occluded>(BASE.load(Acquire) + HIDDEN) };
    if !active.load(Acquire) || high.is_null() || low.is_null() {
        return unsafe { original(high, low, camera) };
    }
    let (a, b) = unsafe {
        (
            high.cast::<[u32; 3]>().read_unaligned(),
            low.cast::<[u32; 3]>().read_unaligned(),
        )
    };
    let answer = unsafe { original(high, low, camera) };
    history.filter(name, a, b, answer, larp_gpu::qa_remote::present_seq())
}

unsafe extern "system" fn listed(high: Corner, low: Corner, camera: usize) -> u8 {
    unsafe { visibility(high, low, camera, &LIST, &LIST_ACTIVE, "list") }
}
unsafe extern "system" fn part(high: Corner, low: Corner, camera: usize) -> u8 {
    unsafe { visibility(high, low, camera, &PART, &LIST_ACTIVE, "part") }
}
unsafe extern "system" fn set(high: Corner, low: Corner, camera: usize) -> u8 {
    unsafe { visibility(high, low, camera, &SET, &CULL_ACTIVE, "set") }
}

static SEEN_OUTSIDE: AtomicU64 = AtomicU64::new(0);
static ROOM_CALLS: AtomicU64 = AtomicU64::new(0);
static ROOM_KEPT: AtomicU64 = AtomicU64::new(0);

unsafe extern "system" fn rooms() {
    let base = BASE.load(Acquire);
    if CULL_ACTIVE.load(Acquire) {
        // SAFETY: checked counters belong to the previous frame until ROOMS runs.
        unsafe { city_count::observe(base) };
    }
    // SAFETY: this is the original no-argument room classification function.
    unsafe { std::mem::transmute::<usize, unsafe extern "system" fn()>(base + ROOMS)() };
    if !CULL_ACTIVE.load(Acquire) {
        return;
    }
    ROOM_CALLS.fetch_add(1, Relaxed);
    // SAFETY: this job owns the checked byte that controls outdoor lamp sets.
    let outside = unsafe { &*((base + OUTSIDE) as *const AtomicU8) };
    let present = larp_gpu::qa_remote::present_seq();
    if outside.load(Relaxed) != 0 {
        SEEN_OUTSIDE.store(present, Relaxed);
    } else {
        let seen = SEEN_OUTSIDE.load(Relaxed);
        if seen != 0 && present.wrapping_sub(seen) <= u64::from(KEEP) {
            outside.store(1, Relaxed);
            let count = ROOM_KEPT.fetch_add(1, Relaxed).wrapping_add(1);
            if count.is_power_of_two() {
                tracing::info!(
                    count,
                    last_present = present,
                    "lamp cull: kept outside sets"
                );
            }
        }
    }
}

fn report() {
    if LIST_ACTIVE.load(Acquire) {
        tracing::info!(
            list_calls = LIST.calls.load(Relaxed),
            list_kept = LIST.kept.load(Relaxed),
            part_calls = PART.calls.load(Relaxed),
            part_kept = PART.kept.load(Relaxed),
            "building lights: summary"
        );
    }
    if CULL_ACTIVE.load(Acquire) {
        tracing::info!(
            set_calls = SET.calls.load(Relaxed),
            set_kept = SET.kept.load(Relaxed),
            room_calls = ROOM_CALLS.load(Relaxed),
            room_kept = ROOM_KEPT.load(Relaxed),
            "lamp cull: summary"
        );
    }
    hand::report();
    city_count::report();
}

/// # Safety
/// Called once on the direct image before any title thread runs.
pub(super) unsafe fn install(image: &larp_loader::LoadedImage, hash: &str) {
    let on = |key| std::env::var(key).as_deref() == Ok("1");
    let list = on("LARP_BUILDING_LIGHTS");
    let cull = on("LARP_LAMP_CULL");
    let handoff = on("LARP_LAMP_HAND");
    if !list && !cull && !handoff {
        return;
    }
    if !hash.eq_ignore_ascii_case(larp_game::RETAIL_BLAKE3)
        || image.base() == 0
        || image
            .base()
            .checked_add(image.info().size_of_image as usize)
            .is_none()
    {
        tracing::warn!("building lights: unsupported image, using engine defaults");
        return;
    }
    if BASE
        .compare_exchange(0, image.base(), Release, Relaxed)
        .is_err()
    {
        return;
    }
    let hidden = code(
        image,
        HIDDEN,
        [0x56, 0x48, 0x83, 0xec, 0x70, 0xc5, 0xf8, 0x29, 0x7c],
    );
    let list_sites = [
        Site(0x35d2e4c, HIDDEN, listed as *const () as usize),
        Site(0x4dd41bb, HIDDEN, part as *const () as usize),
    ];
    // SAFETY: these two calls have the checked HIDDEN ABI.
    if list && unsafe { enable(image, "lamplist", hidden, &list_sites, &LIST_ACTIVE) } {
        tracing::info!(frames = KEEP, "building lights: installed");
    }
    let set_sites = [
        Site(0x54875a5, HIDDEN, set as *const () as usize),
        Site(0x54878a3, HIDDEN, set as *const () as usize),
        Site(0x545b466, HIDDEN, set as *const () as usize),
        Site(0x545b662, HIDDEN, set as *const () as usize),
        Site(0x1116f04, ROOMS, rooms as *const () as usize),
    ];
    let valid = hidden
        && data(image, OUTSIDE, 1)
        && code(
            image,
            ROOMS,
            [0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56],
        );
    // SAFETY: the four box queries and the single room check use their original ABI.
    if cull && unsafe { enable(image, "lampcull", valid, &set_sites, &CULL_ACTIVE) } {
        tracing::info!(frames = KEEP, "lamp cull: installed");
        city_count::install(image);
    }
    if handoff {
        // SAFETY: direct image remains idle until initialization returns.
        unsafe { hand::install(image) };
    }
    larp_hle::modules::lifecycle::log_at_exit(report);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retaining_a_visible_box_does_not_refresh_its_deadline() {
        let bucket = [const { AtomicU64::new(0) }; WAYS];
        let key = 0xabc0_0000_0000_0001;
        let other = 0xabc1_0000_0000_0001;
        assert!(!retain(&bucket, key, 100, true));
        assert!(!retain(&bucket, key, 100, false));
        assert!(!retain(&bucket, other, 101, true));
        for n in 1..=KEEP {
            assert!(retain(&bucket, key, 100 + n, true));
        }
        assert!(!retain(&bucket, key, 101 + KEEP, true));
    }

    #[test]
    fn age_wraps_and_an_older_worker_cannot_shorten_the_hold() {
        let bucket = [const { AtomicU64::new(0) }; WAYS];
        let key = 0x1000_0000_0000_0001;
        assert!(!retain(&bucket, key, u32::MAX, false));
        assert!(!retain(&bucket, key, u32::MAX - 1, false));
        assert!(retain(&bucket, key, KEEP - 1, true));
        assert!(!retain(&bucket, key, KEEP, true));
    }
}
