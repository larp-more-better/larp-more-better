// SPDX-License-Identifier: GPL-3.0-or-later
//! Optional shadow-map stability for the supported baked image. Layout
//! reference: diesel/Cobalt, crates/hustler-pc/src/engine/lamp_maps.rs.
//! https://git.gtahub.st/diesel/cobalt
//! Uses the renderer's original sort and the existing LMB loader. No disk
//! edits to the title, shader changes, extra lights or additional maps.

#[path = "lamp_schedule.rs"]
mod schedule;

use schedule::{CACHED, Candidate, MAX_ROWS, SLOTS, Schedule};
use std::sync::{Mutex, OnceLock};

const SORT_CALL: usize = 0x151942c;
const COMPARATOR: usize = 0x327db30;
const SORT_IMPORT: usize = 0x67948b8;
const MAPS: usize = 0x84be240;
const SAVED: usize = 0x84c1d00;
const STRIDE: usize = 0x2f0;
const OWNER: usize = 0x238;
const STATE: usize = 0x240;
const BUDGET: usize = 0x6add8f4;
const EXPECTED: [u8; 6] = [0xff, 0x15, 0x86, 0xb4, 0x27, 0x05];

type Sort = unsafe extern "system" fn(*mut Candidate, usize, usize, usize);

#[derive(Default)]
struct State {
    schedule: Schedule,
    previous: [u64; SLOTS],
    last_present: u64,
    recovered: u64,
    matched: u64,
    turns: u64,
    pressure: u64,
    deferred: u64,
    reordered: u64,
    returned: u64,
    unknown: u64,
    tail: u64,
    unrequested: u64,
    absent: u64,
    aged: u64,
}

struct Runtime {
    base: usize,
    original: Sort,
    record: bool,
    saved: bool,
    state: Mutex<State>,
}

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

unsafe extern "system" fn sort(rows: *mut Candidate, n: usize, width: usize, compare: usize) {
    // RUNTIME is published before installing the callback.
    let Some(rt) = RUNTIME.get() else { return };
    // SAFETY: identical arguments and calling convention to the original import.
    unsafe { (rt.original)(rows, n, width, compare) };
    if compare != rt.base + COMPARATOR
        || width != size_of::<Candidate>()
        || n > MAX_ROWS
        || rows.is_null()
        || !rows.is_aligned()
    {
        return;
    }
    // SAFETY: the installed site is the renderer's second local-shadow sort.
    // The calling job owns the sorted span, and updates the previous maps
    // only after this call returns. All fixed spans are validated at startup.
    let budget = unsafe { ((rt.base + BUDGET) as *const u8).read() } as usize;
    let Ok(mut state) = rt.state.try_lock() else {
        return;
    };
    let present = larp_gpu::qa_remote::present_seq();
    let recent = state.turns != 0 && present.wrapping_sub(state.last_present) <= 2;
    if !recent {
        state.schedule.reset();
    }
    let may_recover = rt.saved && recent;
    let mut live_ids = [0u64; SLOTS];
    let mut saved_ids = [0u64; SLOTS];
    let mut live_flags = [0u32; SLOTS];
    let mut saved_flags = [0u32; SLOTS];
    for i in 0..SLOTS {
        let map = rt.base + MAPS + STRIDE * i;
        live_flags[i] = unsafe { ((map + STATE) as *const u32).read() };
        live_ids[i] = unsafe { ((map + OWNER) as *const u64).read() };
        if rt.saved {
            let copy = rt.base + SAVED + STRIDE * i;
            saved_flags[i] = unsafe { ((copy + STATE) as *const u32).read() };
            saved_ids[i] = unsafe { ((copy + OWNER) as *const u64).read() };
        }
    }
    // The shadow job clears the live active bit after use. Recover an assignment
    // only if both banks uniquely agree and the previous sort selected this ID.
    let mut owners = [0u64; SLOTS];
    let mut fresh = [0u64; SLOTS];
    let mut recovered = 0u64;
    for i in 0..SLOTS {
        let id = live_ids[i];
        if live_flags[i] & 1 == 0 {
            if !may_recover
                || id == 0
                || saved_flags[i] & 1 == 0
                || saved_ids[i] != id
                || (saved_flags[i] ^ live_flags[i]) & CACHED != 0
                || !state.previous.contains(&id)
                || live_ids.iter().filter(|&&other| other == id).count() != 1
                || saved_ids.iter().filter(|&&other| other == id).count() != 1
            {
                continue;
            }
            recovered += 1;
        }
        owners[i] = id;
        if live_flags[i] & CACHED == 0 {
            fresh[i] = id;
        }
    }
    let entries = unsafe { std::slice::from_raw_parts_mut(rows, n) };
    let changes = state.schedule.update(entries, budget, &owners, &fresh);
    state.previous = if changes.ambiguous {
        [0; SLOTS]
    } else {
        schedule::selected_ids(entries, budget)
    };
    state.last_present = present;
    state.recovered += recovered;
    state.matched += changes.familiar as u64;
    state.turns += 1;
    state.pressure += u64::from(changes.wanted > budget);
    state.deferred += changes.deferred as u64;
    state.reordered += changes.reordered as u64;
    state.returned += changes.returned as u64;
    state.unknown += u64::from(changes.ambiguous);
    state.tail += changes.tail as u64;
    state.unrequested += changes.unrequested as u64;
    state.absent += changes.absent as u64;
    state.aged += changes.aged as u64;
    let turn = state.turns;
    drop(state);
    if rt.record || turn.is_power_of_two() {
        tracing::info!(
            turn,
            last_present = present,
            live_active = live_flags.iter().filter(|&&flags| flags & 1 != 0).count(),
            saved_active = saved_flags.iter().filter(|&&flags| flags & 1 != 0).count(),
            recovered,
            budget,
            rows = n,
            wanted = changes.wanted,
            known = changes.familiar,
            deferred = changes.deferred,
            swaps = changes.reordered,
            returned = changes.returned,
            tail = changes.tail,
            unrequested = changes.unrequested,
            absent = changes.absent,
            aged = changes.aged,
            ambiguous = changes.ambiguous,
            "lamp stability: shadow sort"
        );
    }
}

fn report() {
    if let Some(rt) = RUNTIME.get()
        && let Ok(s) = rt.state.try_lock()
    {
        tracing::info!(
            turns = s.turns,
            recovered = s.recovered,
            known = s.matched,
            over_budget = s.pressure,
            deferred = s.deferred,
            swaps = s.reordered,
            returned = s.returned,
            tail = s.tail,
            unrequested = s.unrequested,
            absent = s.absent,
            aged = s.aged,
            ambiguous = s.unknown,
            "lamp stability: summary"
        );
    }
}

fn span(image: &larp_loader::LoadedImage, name: &str, at: usize, size: usize) -> bool {
    let Some(end) = at.checked_add(size) else {
        return false;
    };
    end <= image.info().size_of_image as usize
        && image.info().sections.iter().any(|s| {
            s.name == name
                && s.characteristics & 0x4000_0000 != 0
                && at >= s.rva as usize
                && end <= s.rva as usize + s.virtual_size as usize
        })
}

/// # Safety
/// Called once after HAL initialization and before starting any title thread.
pub(super) unsafe fn install(image: &larp_loader::LoadedImage, hash: &str) {
    if std::env::var("LARP_LAMP_STABILITY").as_deref() != Ok("1") {
        return;
    }
    let base = image.base();
    if !hash.eq_ignore_ascii_case(larp_game::RETAIL_BLAKE3)
        || base == 0
        || !base.is_multiple_of(align_of::<u64>())
        || base
            .checked_add(image.info().size_of_image as usize)
            .is_none()
        || !span(image, ".data", MAPS, SLOTS * STRIDE)
        || !span(image, ".data", BUDGET, 1)
        || !span(image, ".rdata", SORT_IMPORT, size_of::<Sort>())
        || super::read_baked_code::<6>(image, ".text", SORT_CALL as u32) != Some(EXPECTED)
        || super::read_baked_code::<6>(image, ".text", (SORT_CALL - 6) as u32)
            != Some([0x41, 0xb8, 32, 0, 0, 0])
        || super::read_baked_code::<7>(image, ".text", (SORT_CALL - 21) as u32)
            != Some([0x4c, 0x8d, 0x0d, 0x12, 0x47, 0xd6, 0x01])
    {
        tracing::warn!("lamp stability: incompatible build, using original sort");
        return;
    }
    // SAFETY: this is the resolved qsort IAT entry in the loaded image.
    let address = unsafe { ((base + SORT_IMPORT) as *const usize).read() };
    if address < image.info().size_of_image as usize {
        tracing::warn!("lamp stability: unresolved sort, using original path");
        return;
    }
    let target = base + SORT_CALL;
    let Ok(slot) = larp_loader::near_data(target, size_of::<usize>()) else {
        tracing::warn!("lamp stability: no nearby data slot");
        return;
    };
    let Ok(displacement) = i32::try_from(slot as i64 - (target + 6) as i64) else {
        tracing::warn!("lamp stability: data slot out of range");
        return;
    };
    // SAFETY: the checked import is called with its existing Win64 qsort ABI.
    let original = unsafe { std::mem::transmute::<usize, Sort>(address) };
    let record = std::env::var("LARP_FLICKER_RECORDER").as_deref() == Ok("1");
    // Confirm both addresses, the owner/state copy, its stride and count,
    // and the live bit clear. Fall back to live-only matching on any change.
    let saved = span(image, ".data", SAVED, SLOTS * STRIDE)
        && super::read_baked_code::<14>(image, ".text", 0x1519cf7)
            == Some([
                0x48, 0x8d, 0x05, 0x42, 0x45, 0xfa, 0x06, 0x4c, 0x8d, 0x2d, 0xfb, 0x7f, 0xfa, 0x06,
            ])
        && super::read_baked_code::<8>(image, ".text", 0x1519e5d)
            == Some([0xc5, 0xf8, 0x10, 0x87, 0x38, 0x02, 0, 0])
        && super::read_baked_code::<8>(image, ".text", 0x1519e74)
            == Some([0xc5, 0xf8, 0x11, 0x86, 0x38, 0x02, 0, 0])
        && super::read_baked_code::<5>(image, ".text", 0x1519eab) == Some([0xb8, 0xf0, 0x02, 0, 0])
        && super::read_baked_code::<4>(image, ".text", 0x1519ebe) == Some([0x48, 0x83, 0xfd, 0x14])
        && super::read_baked_code::<8>(image, ".text", 0x200e94e)
            == Some([0x80, 0xa4, 0x08, 0x40, 0x02, 0, 0, 0xfe]);
    if RUNTIME
        .set(Runtime {
            base,
            original,
            record,
            saved,
            state: Mutex::default(),
        })
        .is_err()
    {
        return;
    }
    let mut call = EXPECTED;
    call[2..].copy_from_slice(&displacement.to_le_bytes());
    // SAFETY: the loader allocated this process-lifetime slot. The original
    // call is checked again by patch(), and title recording has not begun.
    unsafe {
        (slot as *mut usize).write_unaligned(sort as *const () as usize);
        if let Err(error) = larp_loader::patch(target, &EXPECTED, &call) {
            tracing::warn!(%error, "lamp stability: using original sort");
            return;
        }
    }
    larp_hle::modules::lifecycle::log_at_exit(report);
    tracing::info!(
        record,
        saved,
        full_priority = true,
        patience = 30,
        "lamp stability: installed"
    );
}
