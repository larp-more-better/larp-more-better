// SPDX-License-Identifier: GPL-3.0-or-later
//! Port of diesel/Cobalt a47d90d, engine/lamps.rs. The engine's own list
//! insertion replaces the farthest lamp when full. Never expand its storage.
use crate::weather::budget::{self, ACTIVE, LISTED, PLACES, SPARE};
use std::sync::atomic::{
    AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};

static BASE: AtomicUsize = AtomicUsize::new(0);

const LOCK: usize = 0x87b_a8c8;
const TAKE: usize = 0x4b40;
const GIVE: usize = 0x4d9_dab0;
const PUT: usize = 0x22_8860;
const CITY: usize = 0x765_b054;
const CITY_AT: usize = 0x765_b058;
const CITY_FAR: usize = 0x765_a6f8;
const JOINS: usize = 0x3d7_5fa4;
const JOIN: usize = 0x25f_6020;
const ROW: usize = 0x3e0;
const NUMBER: usize = 0x3d0;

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

/// # Safety
/// Called once after the baked hooks are initialized, before the title runs.
pub(super) unsafe fn install(image: &larp_loader::LoadedImage, hash: &str) {
    if std::env::var("LARP_LAMP_OVERFLOW").as_deref() != Ok("1") {
        return;
    }
    if !hash.eq_ignore_ascii_case(larp_game::RETAIL_BLAKE3)
        || image.base() == 0
        || image
            .base()
            .checked_add(image.info().size_of_image as usize)
            .is_none()
    {
        tracing::warn!("lamp overflow: unsupported image, keeping the original join");
        return;
    }
    // The baked critical_lock_hook branch replaces the first five bytes of TAKE.
    // Reject other lock targets before enabling the budget in the globe pass.
    let valid = [
        (LISTED, 4),
        (LOCK, 32),
        (CITY, 4),
        (CITY_AT, 8),
        (CITY_FAR, 8),
    ]
    .iter()
    .all(|&(at, n)| data(image, at, n))
        && code(
            image,
            JOIN,
            [
                0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x8d, 0x0d, 0x9a, 0x48, 0x1c, 0x06,
            ],
        )
        && code(
            image,
            PUT,
            [
                0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x30,
            ],
        )
        && code(
            image,
            TAKE,
            [
                0xe9, 0x8b, 0x25, 0x0f, 0x0b, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28, 0x8b, 0x69,
                0x1c,
            ],
        )
        && code(image, GIVE, [0x48, 0x8b, 0x01, 0xff, 0x49, 0x10]);
    let rel = (JOIN as i32 - JOINS as i32 - 5).to_le_bytes();
    let call = [0xe8, rel[0], rel[1], rel[2], rel[3]];
    if !valid || !code(image, JOINS, call) {
        tracing::warn!("lamp overflow: unexpected image layout, keeping the original join");
        return;
    }
    if BASE
        .compare_exchange(0, image.base(), Release, Relaxed)
        .is_err()
    {
        return;
    }
    // SAFETY: verified the synchronous no-argument call and its exact original
    // target. The mapped image and this callback live for the process lifetime.
    match unsafe {
        larp_loader::call_site(image.base() + JOINS, &call, joins as *const () as usize)
    } {
        Ok(()) => {
            ACTIVE.store(true, Release);
            tracing::info!(
                capacity = PLACES,
                spare = SPARE,
                "lamp overflow protection enabled"
            );
        }
        Err(error) => tracing::warn!("lamp overflow: kept the original join: {error}"),
    }
}

// Veto unmapped, guarded or non-readable memory. The actual row lifetime
// and table layout are guaranteed by the supported synchronous join site.
fn readable(start: usize, len: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_READONLY, PAGE_READWRITE,
        PAGE_WRITECOPY, VirtualQuery,
    };
    let Some(end) = start.checked_add(len) else {
        return false;
    };
    if start < 0x10000 || !start.is_multiple_of(4) || len == 0 {
        return false;
    }
    // SAFETY: only query the mapping. Do not fault in or unguard a page.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let mut cursor = start;
    let mut allocation = None;
    while cursor < end {
        let got = unsafe {
            VirtualQuery(
                cursor as *const _,
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if got != size_of::<MEMORY_BASIC_INFORMATION>()
            || info.State != MEM_COMMIT
            || info.Protect & PAGE_GUARD != 0
            || !matches!(
                info.Protect & 255,
                PAGE_READONLY | PAGE_READWRITE | PAGE_WRITECOPY
            )
            || allocation.is_some_and(|base| base != info.AllocationBase)
        {
            return false;
        }
        allocation = Some(info.AllocationBase);
        let Some(next) = (info.BaseAddress as usize).checked_add(info.RegionSize) else {
            return false;
        };
        if next <= cursor {
            return false;
        }
        cursor = next;
    }
    true
}

#[derive(Clone, Copy, Default)]
struct Pending {
    row: usize,
    index: u32,
    distance: f32,
}

// The original join consumes valid rows until full, including a first
// insertion attempt when the list is already full. Empty rows do not count.
fn remaining(
    before: usize,
    rows: impl Iterator<Item = (usize, u32)>,
    pending: &mut [Pending; PLACES],
) -> (usize, usize) {
    let skip = PLACES.saturating_sub(before).max(1);
    let mut valid = 0;
    for (row, index) in rows.take(PLACES) {
        if index == u32::MAX {
            continue;
        }
        if valid >= skip {
            pending[valid - skip] = Pending {
                row,
                index,
                distance: 0.,
            };
        }
        valid += 1;
    }
    (valid, valid.saturating_sub(skip))
}

type Join = unsafe extern "system" fn();
type Lock = unsafe extern "system" fn(usize);
type Put = unsafe extern "system" fn(usize, f32) -> i32;

// SAFETY: caller owns both lists and supplies the checked engine functions.
unsafe fn replay(lock: usize, take: Lock, give: Lock, put: Put, pending: &[Pending]) {
    if pending.is_empty() {
        return;
    }
    // Do no logging, allocation, validation or Rust callbacks under the lock.
    unsafe {
        take(lock);
        for p in pending {
            let _ = put(p.row, p.distance);
        }
        give(lock);
    }
}

// Only validated title memory is used here. If unavailable, the original
// join is already complete and the previous demand estimate remains valid until a new count.
unsafe fn complete(base: usize, before: usize) -> Result<usize, &'static str> {
    let many = unsafe { ((base + CITY) as *const u32).read() } as usize;
    if many > PLACES || before > PLACES {
        return Err("invalid counts");
    }
    if many == 0 {
        budget::joined(before, 0);
        return Ok(0);
    }
    let first = unsafe { ((base + CITY_AT) as *const usize).read() };
    if !readable(first, many * ROW) {
        return Err("city row backing");
    }
    let mut pending = [Pending::default(); PLACES];
    let (valid, count) = remaining(
        before,
        (0..many).map(|i| {
            let row = first + i * ROW;
            // SAFETY: checked the entire bounded row array before indexing.
            (row, unsafe { ((row + NUMBER) as *const u32).read() })
        }),
        &mut pending,
    );
    if count > 0 {
        let left = &mut pending[..count];
        let far = unsafe { ((base + CITY_FAR) as *const usize).read() };
        // Distance IDs index the engine's separate array, not the row list.
        let max_id = left
            .iter()
            .map(|p| p.index as usize)
            .max()
            .ok_or("no remaining rows")?;
        let span = max_id
            .checked_add(1)
            .and_then(|n| n.checked_mul(8))
            .ok_or("distance overflow")?;
        if !readable(far, span) {
            return Err("distance backing");
        }
        for p in left.iter_mut() {
            p.distance = unsafe { ((far + p.index as usize * 8 + 4) as *const f32).read() };
            if !p.distance.is_finite() {
                return Err("non-finite distance");
            }
        }
        // SAFETY: validated functions and original ABI. Submit exactly the
        // unprocessed valid rows, never write directly to the fixed list.
        unsafe {
            replay(
                base + LOCK,
                std::mem::transmute::<usize, Lock>(base + TAKE),
                std::mem::transmute::<usize, Lock>(base + GIVE),
                std::mem::transmute::<usize, Put>(base + PUT),
                left,
            );
        }
    }
    budget::joined(before, valid);
    Ok(count)
}

unsafe extern "system" fn joins() {
    let base = BASE.load(Acquire);
    // SAFETY: the supported title performs this join synchronously. Its
    // original function must run exactly once, including on every fallback.
    let original = unsafe { std::mem::transmute::<usize, Join>(base + JOIN) };
    if !ACTIVE.load(Acquire) {
        unsafe { original() };
        return;
    }
    let before = unsafe { ((base + LISTED) as *const u32).read() } as usize;
    unsafe { original() };
    match unsafe { complete(base, before) } {
        Ok(0) => {}
        Ok(count) => {
            static FIRST: std::sync::Once = std::sync::Once::new();
            FIRST.call_once(|| {
                tracing::info!(before, count, "retried city lamps after list filled")
            });
        }
        Err(reason) => {
            budget::uncertain();
            static FIRST: std::sync::Once = std::sync::Once::new();
            FIRST.call_once(|| tracing::warn!(reason, "lamp overflow: kept original join"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_valid_rows_after_engine_cutoff() {
        let mut p = [Pending::default(); PLACES];
        let rows = [(0, u32::MAX), (1, 5), (2, u32::MAX), (3, 2), (4, 7)];
        assert_eq!(remaining(381, rows.into_iter(), &mut p), (3, 0));
        assert_eq!(remaining(382, rows.into_iter(), &mut p), (3, 1));
        assert_eq!((p[0].row, p[0].index), (4, 7));
        assert_eq!(remaining(384, rows.into_iter(), &mut p), (3, 2));
        assert_eq!((p[0].row, p[1].row), (3, 4));
        assert_eq!(remaining(0, std::iter::empty(), &mut p), (0, 0));
    }
    #[test]
    fn hotel_overflow_retries_ninety_six_nearby_lamps() {
        let mut p = [Pending::default(); PLACES];
        let ids = (0..384).map(|i| (i, if i < 150 { (149 - i) as u32 } else { u32::MAX }));
        assert_eq!(remaining(330, ids, &mut p), (150, 96));
        assert_eq!(
            (p[0].row, p[0].index, p[95].row, p[95].index),
            (54, 95, 149, 0)
        );
    }
    #[test]
    fn bounded_retry_on_saturated_list() {
        let mut p = [Pending::default(); PLACES];
        let rows = (0..PLACES + 1).map(|id| (id, id as u32));
        assert_eq!(remaining(PLACES, rows, &mut p), (PLACES, PLACES - 1));
        assert_eq!(p[0].index, 1);
        assert_eq!(p[PLACES - 2].index, 383);
        assert_eq!(
            remaining(PLACES, [(0, u32::MAX)].into_iter(), &mut p),
            (0, 0)
        );
    }

    #[test]
    fn reject_invalid_backing() {
        assert!(!readable(0, 100));
        assert!(!readable(usize::MAX - 3, 10));
        assert!(!readable(0x10000, 0));
        let words = [42u32; 64];
        assert!(readable(
            words.as_ptr() as usize,
            std::mem::size_of_val(&words)
        ));
    }
}
