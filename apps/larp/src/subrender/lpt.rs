//! Deadlock-safe ready-first + bounded longest-processing-time (`W5-LPT-PHASE0X4E`)
//! scheduling for the title's parallel subrender worker ring.
//!
//! All ~45 parallel render phases of a frame sit between serial phases `0x3E`
//! (begin of draws) and `0x40` (end of draws). Command-list submission order
//! (`subrender_slot_array[0..batch_len]`) and texture first-use tracking are
//! decoupled from the order workers pop slots from `subrender_work_ring`.
//!
//! Two scheduling hazards exist in the stock FIFO ring:
//! 1. Phase `0x4E` (ray-tracing BVH/TLAS build, ~5.65 ms on one worker) is
//!    enqueued 14th of 19 inside G-buffer (~25th overall), while worker wake
//!    events fire on slot `0`, causing workers to grab slots `0..7` first and
//!    leaving Phase `0x4E` as a solo critical-path tail straggler.
//! 2. Early slots whose draw-packet dependency semaphore is still `>= 0` block
//!    popping workers even when later phases are already ready (`dep == null`
//!    or `< 0`).
//!
//! Command-buffer page budgets donate strictly forward (`slot_idx + 1 .. end`),
//! and the render coordinator sets the privileged head bit (`1 << 25`) on the
//! lowest unfinished slot as it drains `subrender_slot_array` in topological
//! order. Keeping at least two worker lanes strictly draining FIFO head slots
//! (`promoted_in_flight <= workers - 2`) while shifting only promoted entries
//! out of the ring preserves `max(R_head) < min(U)`, making page-budget
//! circular wait unreachable while starting Phase `0x4E` and other heavy ready
//! phases immediately.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use larp_game::subrender::LptSchedule;

pub(crate) const OPT_ID: &str = "W5-LPT-PHASE0X4E";

pub(crate) const RING_CAP: usize = 128;
const SLOT_STRIDE: usize = 0x30;
const SLOT_PHASE_ID_AT: usize = 0x08;
const PHASE_DEP_SEMA_AT: usize = 0x00;
const PHASE_CALLBACK_AT: usize = 0x08;
const PHASE_ARG_AT: usize = 0x18;

/// Flush deferred worker wake events early if a batch ever approaches the
/// 128-entry ring capacity (leaving room for remaining pushes + 8 sentinels).
const WAKE_FLUSH_RING_LEN: u32 = 96;

const FLAG_PROMOTED: u8 = 1 << 0;
const FLAG_IS_0X25: u8 = 1 << 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub is_null: bool,
    pub ready: bool,
    pub weight: u32,
    pub is_0x4e: bool,
    pub is_0x25: bool,
}

struct State {
    lpt: &'static LptSchedule,
    base: usize,
    rank_budget_home: usize,
    slots_base: usize,
    workers: usize,
}

static STATE: OnceLock<State> = OnceLock::new();
static PROMOTED_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
static PHASE_0X25_ACTIVE: AtomicUsize = AtomicUsize::new(0);
static SLOT_FLAGS: [AtomicU8; RING_CAP] = [const { AtomicU8::new(0) }; RING_CAP];

static HAS_PENDING_WAKES: AtomicBool = AtomicBool::new(false);
static PENDING_WAKES: Mutex<([usize; 16], usize)> = Mutex::new(([0; 16], 0));

/// Estimated LPT priority weight for a parallel render phase.
#[inline]
pub(crate) fn phase_weight(
    lpt: &LptSchedule,
    phase_id: u32,
    callback_rva: usize,
    arg: u32,
) -> u32 {
    if phase_id == 0x4E || (lpt.rt_bvh_callbacks.contains(&callback_rva) && (arg as u8) != 0) {
        5650
    } else if lpt.gbuffer_opaque_callbacks.contains(&callback_rva) {
        4210
    } else if phase_id == 0x41 || lpt.depth_prepass_callbacks.contains(&callback_rva) {
        3630
    } else if phase_id == 0x45 || lpt.gbuffer_batch_lod_callbacks.contains(&callback_rva) {
        2830
    } else if phase_id == 0x0B || lpt.scene_water_callbacks.contains(&callback_rva) {
        2700
    } else if (0x17..=0x1A).contains(&phase_id)
        || lpt.cascade_shadow_callbacks.contains(&callback_rva)
    {
        2040
    } else if phase_id == 0x46 || lpt.gbuffer_lod_callbacks.contains(&callback_rva) {
        1840
    } else if phase_id == 0x25
        || (lpt.rt_bvh_callbacks.contains(&callback_rva) && (arg as u8) == 0)
    {
        1800
    } else {
        100
    }
}

/// Chooses the ring offset `0..candidates.len()` for the next worker pop while
/// holding the subrender ring lock.
///
/// Invariants:
/// - When `!enabled`, returns `0` (exact stock FIFO behavior).
/// - Never selects or crosses a `NULL` end-of-batch sentinel (`is_null`).
/// - Reserves at least 2 worker lanes (`promoted_in_flight >= workers - 2`)
///   for strict FIFO head drain (`offset == 0`) so forward page-budget
///   donations and privileged head submission can never deadlock.
/// - Never promotes Phase `0x4E` ahead of an unpopped or in-flight Phase `0x25`.
/// - Among remaining lanes, picks the highest-weight ready phase (breaking
///   ties by smallest offset = FIFO order), falling back to `0` if every
///   remaining phase is still waiting on its dependency semaphore.
#[inline]
pub(crate) fn select_ring_offset(
    enabled: bool,
    candidates: &[Candidate],
    worker_count: usize,
    promoted_in_flight: usize,
    phase_0x25_in_flight: bool,
) -> usize {
    if !enabled || candidates.is_empty() || candidates[0].is_null {
        return 0;
    }
    let max_promoted = worker_count.saturating_sub(2);
    if promoted_in_flight >= max_promoted {
        return 0;
    }
    let mut best_offset: Option<usize> = None;
    let mut best_weight: u32 = 0;
    let mut seen_0x25 = phase_0x25_in_flight;

    for (offset, cand) in candidates.iter().enumerate() {
        if cand.is_null {
            break;
        }
        if cand.is_0x25 {
            if cand.ready && cand.weight > best_weight {
                best_weight = cand.weight;
                best_offset = Some(offset);
            }
            seen_0x25 = true;
            continue;
        }
        if !cand.ready {
            continue;
        }
        if cand.is_0x4e && seen_0x25 {
            continue;
        }
        if best_offset.is_none() || cand.weight > best_weight {
            best_weight = cand.weight;
            best_offset = Some(offset);
        }
    }

    best_offset.unwrap_or(0)
}

/// Moves the entry at `(read_idx + 1 + chosen_offset) & 127` to the FIFO head
/// `(read_idx + 1) & 127`, shifting intervening entries right by one so their
/// relative topological `slot_idx` order stays strictly ascending.
#[inline]
pub(crate) fn rotate_ring_to_head(
    ring: &mut [usize; RING_CAP],
    read_idx: u32,
    chosen_offset: usize,
) {
    if chosen_offset == 0 {
        return;
    }
    let mask = RING_CAP - 1;
    let head = (read_idx as usize).wrapping_add(1) & mask;
    let chosen_pos = head.wrapping_add(chosen_offset) & mask;
    let chosen_val = ring[chosen_pos];
    for step in (1..=chosen_offset).rev() {
        let dst = head.wrapping_add(step) & mask;
        let src = head.wrapping_add(step - 1) & mask;
        ring[dst] = ring[src];
    }
    ring[head] = chosen_val;
}

/// Transfers half of ranks `2..workers` pre-reserved command-buffer pages into
/// `subrender_shared_page_reserve`, preserving ranks `0..=1` (for the two
/// guaranteed FIFO head-drain lanes and `0x6CEE310`), conserving total pages,
/// and preserving monotonic non-increasing rank budgets.
#[inline]
pub(crate) fn rebalance_rank_budgets(rank_budgets: &mut [u32], shared_reserve: &mut u32) {
    if rank_budgets.len() <= 2 {
        return;
    }
    let mut moved_total = 0u32;
    for slot_budget in &mut rank_budgets[2..] {
        let cur = *slot_budget;
        let give = cur / 2;
        *slot_budget = cur - give;
        moved_total = moved_total.saturating_add(give);
    }
    *shared_reserve = shared_reserve.saturating_add(moved_total);
}

#[inline]
pub(crate) fn flush_deferred_wakes() {
    if !HAS_PENDING_WAKES.load(Ordering::Relaxed) {
        return;
    }
    let Some(state) = STATE.get() else { return };
    let (events, count) = {
        let mut guard = PENDING_WAKES.lock().unwrap_or_else(|e| e.into_inner());
        let count = guard.1;
        guard.1 = 0;
        HAS_PENDING_WAKES.store(false, Ordering::Release);
        (guard.0, count)
    };
    if count == 0 {
        return;
    }
    // SAFETY: title `SetEvent` IAT thunk at `base + lpt.set_event`.
    let set_event: extern "system" fn(usize) -> i32 =
        unsafe { std::mem::transmute(state.base + state.lpt.set_event) };
    for &ev in &events[..count] {
        set_event(ev);
    }
}

extern "system" fn rank_budget_init_hook(total_pages: u32, num_workers: u32) {
    let Some(state) = STATE.get() else { return };
    // SAFETY: title `subrender_rank_budget_init` at `base + lpt.rank_budget_init`.
    let original: extern "system" fn(u32, u32) =
        unsafe { std::mem::transmute(state.base + state.lpt.rank_budget_init) };
    original(total_pages, num_workers);

    let count = (num_workers as usize).min(16);
    if count > 2 {
        // SAFETY: `rank_budget_home` points to the moved (or built-in) `u32`
        // rank-budget array of at least `count` entries, and `shared_page_reserve`
        // is owned exclusively by `frame_run_render_phases` here before workers wake.
        unsafe {
            let budgets = std::slice::from_raw_parts_mut(state.rank_budget_home as *mut u32, count);
            let shared = &mut *((state.base + state.lpt.shared_page_reserve) as *mut u32);
            rebalance_rank_budgets(budgets, shared);
        }
    }
}

extern "system" fn defer_worker_wake(event: usize) -> i32 {
    let Some(state) = STATE.get() else { return 0 };
    let mut guard = PENDING_WAKES.lock().unwrap_or_else(|e| e.into_inner());
    let idx = guard.1;
    if idx < guard.0.len() {
        guard.0[idx] = event;
        guard.1 = idx + 1;
        HAS_PENDING_WAKES.store(true, Ordering::Release);
        larp_core::engage::add(larp_core::engage::Engage::LptWakesDeferred);
        1
    } else {
        drop(guard);
        // SAFETY: fallback to immediate `SetEvent` if buffer is full.
        let set_event: extern "system" fn(usize) -> i32 =
            unsafe { std::mem::transmute(state.base + state.lpt.set_event) };
        set_event(event)
    }
}

extern "system" fn push_ring_lock_hook(lock: usize) {
    let Some(state) = STATE.get() else { return };
    if HAS_PENDING_WAKES.load(Ordering::Relaxed) {
        // SAFETY: `ring_len` is a valid `u32` global in the mapped title image.
        let approx_len = unsafe { ((state.base + state.lpt.ring_len) as *const u32).read_volatile() };
        if approx_len >= WAKE_FLUSH_RING_LEN {
            flush_deferred_wakes();
        }
    }
    // SAFETY: title `ring_lock_acquire` at `base + lpt.ring_lock_acquire`.
    let acquire: extern "system" fn(usize) =
        unsafe { std::mem::transmute(state.base + state.lpt.ring_lock_acquire) };
    acquire(lock);
}

extern "system" fn drain_ring_lock_hook(lock: usize) {
    flush_deferred_wakes();
    let Some(state) = STATE.get() else { return };
    // SAFETY: title `ring_lock_acquire` at `base + lpt.ring_lock_acquire`.
    let acquire: extern "system" fn(usize) =
        unsafe { std::mem::transmute(state.base + state.lpt.ring_lock_acquire) };
    acquire(lock);
}

extern "system" fn pop_ring_lock_hook(lock: usize) {
    let Some(state) = STATE.get() else { return };
    // SAFETY: title `ring_lock_acquire` at `base + lpt.ring_lock_acquire`.
    let acquire: extern "system" fn(usize) =
        unsafe { std::mem::transmute(state.base + state.lpt.ring_lock_acquire) };
    acquire(lock);
    larp_core::engage::add(larp_core::engage::Engage::LptPops);

    // SAFETY: `ring_lock` is now held exclusively by this worker thread;
    // `ring_read_idx`, `ring_len`, `work_ring`, and the queued slot/phase
    // structs in `subrender_slot_array` are valid while unpopped.
    unsafe {
        let read_idx = *((state.base + state.lpt.ring_read_idx) as *const u32);
        let ring_len = *((state.base + state.lpt.ring_len) as *const u32);
        let len = (ring_len as usize).min(RING_CAP);
        if len == 0 {
            return;
        }
        let ring = &mut *((state.base + state.lpt.work_ring) as *mut [usize; RING_CAP]);
        let mask = RING_CAP - 1;
        let head = (read_idx as usize).wrapping_add(1) & mask;
        if ring[head] == 0 {
            return;
        }

        let mut candidates = [Candidate::default(); RING_CAP];
        let mut scanned = 0usize;
        for offset in 0..len {
            let slot_ptr = ring[head.wrapping_add(offset) & mask];
            if slot_ptr == 0 {
                candidates[offset] = Candidate { is_null: true, ..Candidate::default() };
                scanned = offset + 1;
                break;
            }
            let phase_ptr = *(slot_ptr as *const usize);
            let phase_id = *((slot_ptr + SLOT_PHASE_ID_AT) as *const u32);
            let dep_sema = *((phase_ptr + PHASE_DEP_SEMA_AT) as *const usize);
            let callback_va = *((phase_ptr + PHASE_CALLBACK_AT) as *const usize);
            let arg = *((phase_ptr + PHASE_ARG_AT) as *const u32);

            let ready = dep_sema == 0
                || (*(dep_sema as *const AtomicI32)).load(Ordering::Acquire) < 0;
            let callback_rva = callback_va.wrapping_sub(state.base);
            let weight = phase_weight(state.lpt, phase_id, callback_rva, arg);
            let is_0x4e = phase_id == 0x4E
                || (state.lpt.rt_bvh_callbacks.contains(&callback_rva) && (arg as u8) != 0);
            let is_0x25 = phase_id == 0x25
                || (state.lpt.rt_bvh_callbacks.contains(&callback_rva) && (arg as u8) == 0);

            candidates[offset] = Candidate {
                is_null: false,
                ready,
                weight,
                is_0x4e,
                is_0x25,
            };
            scanned = offset + 1;
        }

        let chosen = select_ring_offset(
            true,
            &candidates[..scanned],
            state.workers,
            PROMOTED_IN_FLIGHT.load(Ordering::Acquire),
            PHASE_0X25_ACTIVE.load(Ordering::Acquire) != 0,
        );
        let chosen_slot = ring[head.wrapping_add(chosen) & mask];
        if chosen_slot == 0 {
            return;
        }

        let mut flags = 0u8;
        if candidates[chosen].is_0x25 {
            PHASE_0X25_ACTIVE.fetch_add(1, Ordering::AcqRel);
            flags |= FLAG_IS_0X25;
        }
        if chosen > 0 {
            rotate_ring_to_head(ring, read_idx, chosen);
            PROMOTED_IN_FLIGHT.fetch_add(1, Ordering::AcqRel);
            larp_core::engage::add(larp_core::engage::Engage::LptPromoted);
            flags |= FLAG_PROMOTED;
        }
        if let Some(slot_idx) = slot_index(state.slots_base, chosen_slot) {
            SLOT_FLAGS[slot_idx].store(flags, Ordering::Release);
        }
    }
}

extern "system" fn worker_run_slot_hook(slot: usize, gctx: usize, cctx: usize) {
    let Some(state) = STATE.get() else { return };
    // SAFETY: title `subrender_worker_run_slot` at `base + lpt.worker_run_slot`.
    let run_slot: extern "system" fn(usize, usize, usize) =
        unsafe { std::mem::transmute(state.base + state.lpt.worker_run_slot) };
    run_slot(slot, gctx, cctx);

    if let Some(slot_idx) = slot_index(state.slots_base, slot) {
        let flags = SLOT_FLAGS[slot_idx].swap(0, Ordering::AcqRel);
        if flags & FLAG_IS_0X25 != 0 {
            PHASE_0X25_ACTIVE.fetch_sub(1, Ordering::AcqRel);
        }
        if flags & FLAG_PROMOTED != 0 {
            PROMOTED_IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

#[inline]
fn slot_index(slots_base: usize, slot_ptr: usize) -> Option<usize> {
    let byte_off = slot_ptr.checked_sub(slots_base)?;
    if byte_off % SLOT_STRIDE != 0 {
        return None;
    }
    let idx = byte_off / SLOT_STRIDE;
    (idx < RING_CAP).then_some(idx)
}

/// Installs the six `E8` call-site hooks for `W5-LPT-PHASE0X4E=1` atomically:
/// every target site's 5-byte signature is verified first, and any partial
/// patch is rolled back if an error occurs.
pub(crate) fn install(
    lpt: &'static LptSchedule,
    base: usize,
    rank_budget_home: usize,
    workers: usize,
) {
    let sites: [(&str, &larp_game::mips::CallSite, usize); 6] = [
        ("rank_budget_init", &lpt.call_rank_budget_init, rank_budget_init_hook as *const () as usize),
        ("wake_worker", &lpt.call_wake_worker, defer_worker_wake as *const () as usize),
        ("push_ring_lock", &lpt.call_push_ring_lock, push_ring_lock_hook as *const () as usize),
        ("drain_ring_lock", &lpt.call_drain_ring_lock, drain_ring_lock_hook as *const () as usize),
        ("pop_ring_lock", &lpt.call_pop_ring_lock, pop_ring_lock_hook as *const () as usize),
        ("worker_run_slot", &lpt.call_worker_run_slot, worker_run_slot_hook as *const () as usize),
    ];

    for &(name, site, _) in &sites {
        // SAFETY: mapped title code at `base + site.rva`.
        let current = unsafe { std::slice::from_raw_parts((base + site.rva) as *const u8, 5) };
        if current != site.bytes {
            tracing::warn!(
                "subrender lpt ({OPT_ID}): {name} at title+{:#x} does not match expected call bytes; leaving LPT off",
                site.rva
            );
            return;
        }
    }

    let _ = STATE.set(State {
        lpt,
        base,
        rank_budget_home,
        slots_base: base + lpt.slot_array,
        workers,
    });

    let mut applied = Vec::with_capacity(sites.len());
    for &(name, site, hook) in &sites {
        // SAFETY: verified 5-byte `E8` call site in mapped code before title runs.
        let now_before = unsafe { *((base + site.rva) as *const [u8; 5]) };
        match unsafe { larp_loader::call_site(base + site.rva, &site.bytes, hook) } {
            Ok(()) => {
                // SAFETY: read the newly written 5 bytes so rollback can match them.
                let now_after = unsafe { *((base + site.rva) as *const [u8; 5]) };
                applied.push((site.rva, now_after, now_before));
            }
            Err(e) => {
                tracing::warn!(
                    "subrender lpt ({OPT_ID}): {name} at title+{:#x} not patched: {e}; rolling back",
                    site.rva
                );
                for (rva, written, orig) in applied.into_iter().rev() {
                    // SAFETY: restoring verified bytes just written above.
                    let _ = unsafe { larp_loader::patch(base + rva, &written, &orig) };
                }
                return;
            }
        }
    }

    tracing::info!(
        workers,
        max_promoted = workers.saturating_sub(2),
        "subrender lpt ({OPT_ID}): ready-first bounded-LPT active (Phase 0x4E promoted)"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_schedule() -> &'static LptSchedule {
        &larp_game::hooks::hooks("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
            .expect("scarlett hooks")
            .subrender
            .expect("subrender table")
            .lpt
    }

    fn cand(lpt: &LptSchedule, phase_id: u32, cb: usize, arg: u32, ready: bool) -> Candidate {
        Candidate {
            is_null: false,
            ready,
            weight: phase_weight(lpt, phase_id, cb, arg),
            is_0x4e: phase_id == 0x4E || (lpt.rt_bvh_callbacks.contains(&cb) && (arg as u8) != 0),
            is_0x25: phase_id == 0x25 || (lpt.rt_bvh_callbacks.contains(&cb) && (arg as u8) == 0),
        }
    }

    #[test]
    fn phase_0x4e_promotes_first_ahead_of_lighter_ready_and_skips_unready() {
        let lpt = test_schedule();
        // Build realistic G-buffer batch where Phase 0x4E is enqueued 14th of 19 (~index 24),
        // early slots 0..2 are blocked on unready dep_sema, and lighter phases sit ahead of 0x4E.
        let mut batch = Vec::new();
        // Slots 0..2: unready early phases (dep_sema >= 0)
        batch.push(cand(lpt, 0x21, 0x200000, 0, false));
        batch.push(cand(lpt, 0x17, 0x111C540, 0, false));
        batch.push(cand(lpt, 0x18, 0x111C540, 1, false));
        // Slot 3: ready cascade shadow (~2.04 ms)
        batch.push(cand(lpt, 0x19, 0x111C540, 2, true));
        // Slot 4: ready depth prepass (~3.63 ms)
        batch.push(cand(lpt, 0x41, 0x1353D40, 0, true));
        // Slots 5..17: 13 lighter G-buffer sub-phases (including small 0x43 sub-phases and primary 0x43)
        batch.push(cand(lpt, 0x43, 0xFD2D80, 0, true)); // primary opaque (4.21 ms) at index 5
        for i in 0..12 {
            batch.push(cand(lpt, 0x43, 0xFC5720 + i * 0x10, 0, true)); // small 0x43 sub-phase (weight 100)
        }
        // Slot 18: Phase 0x4E (5.65 ms RT BVH/TLAS monster!)
        batch.push(cand(lpt, 0x4E, 0x93CD10, 1, true));
        // Trailing NULL sentinels
        batch.push(Candidate { is_null: true, ..Candidate::default() });

        // Worker 0 pops FIRST -> must pick Phase 0x4E (index 18) immediately!
        let pick0 = select_ring_offset(true, &batch, 8, 0, false);
        assert_eq!(pick0, 18, "Phase 0x4E must start 1st instead of late in G-buffer");

        // Remove Phase 0x4E; Worker 1 pops -> must pick primary G-buffer opaque 0xFD2D80 (index 5),
        // NOT a small 0x43 sub-phase and NOT an unready early phase!
        batch.remove(pick0);
        let pick1 = select_ring_offset(true, &batch, 8, 1, false);
        assert_eq!(pick1, 5, "Primary G-buffer opaque (0xFD2D80) must promote 2nd");

        // Remove primary opaque; Worker 2 pops -> must pick depth prepass 0x41 (index 4)!
        batch.remove(pick1);
        let pick2 = select_ring_offset(true, &batch, 8, 2, false);
        assert_eq!(pick2, 4, "Depth prepass (0x41) must promote 3rd");

        // Remove depth prepass; Worker 3 pops -> must pick ready cascade 0x19 (index 3), skipping unready 0..2!
        batch.remove(pick2);
        let pick3 = select_ring_offset(true, &batch, 8, 3, false);
        assert_eq!(pick3, 3, "Ready cascade shadow must skip unready dep_sema slots 0..2");

        // Once 6 promoted workers are in flight (workers - 2 == 6), Workers 6 & 7 MUST drain FIFO head (0)!
        let head_lane = select_ring_offset(true, &batch, 8, 6, false);
        assert_eq!(head_lane, 0, "Reserved head-drain lanes must strictly pop FIFO head");
    }

    #[test]
    fn phase_0x4e_respects_0x25_ordering_when_present() {
        let lpt = test_schedule();
        let batch = [
            cand(lpt, 0x42, 0xCEF7E0, 0, true),
            cand(lpt, 0x25, 0x93CD10, 0, true), // RT pre-pass 0x25 at index 1
            cand(lpt, 0x4E, 0x93CD10, 1, true), // RT BVH 0x4E at index 2
        ];
        // While 0x25 is unpopped ahead of 0x4E, 0x25 is picked before 0x4E.
        assert_eq!(select_ring_offset(true, &batch, 8, 0, false), 1);
        // While 0x25 is in-flight on another worker, 0x4E is held until 0x25 completes.
        let after_0x25_pop = [batch[0], batch[2]];
        assert_eq!(select_ring_offset(true, &after_0x25_pop, 8, 1, true), 0);
        // Once 0x25 completes (phase_0x25_in_flight = false), 0x4E promotes immediately.
        assert_eq!(select_ring_offset(true, &after_0x25_pop, 8, 1, false), 1);
    }

    #[test]
    fn default_off_is_byte_identical_fifo_and_never_touches_ring() {
        let lpt = test_schedule();
        let batch = [
            cand(lpt, 0x21, 0x200000, 0, false),
            cand(lpt, 0x4E, 0x93CD10, 1, true),
            cand(lpt, 0x43, 0xFD2D80, 0, true),
            Candidate { is_null: true, ..Candidate::default() },
        ];
        for promoted in 0..=8 {
            assert_eq!(select_ring_offset(false, &batch, 8, promoted, false), 0);
        }

        // Verify ring rotation across 128-slot wrap-around preserves exact ascending order
        // for non-promoted entries, and offset 0 leaves ring byte-identical.
        let mut ring = [0usize; RING_CAP];
        let read_idx = 120u32;
        for i in 0..20usize {
            ring[(read_idx as usize + 1 + i) & 127] = 0x1000 + i * SLOT_STRIDE;
        }
        let snapshot = ring;
        rotate_ring_to_head(&mut ring, read_idx, 0);
        assert_eq!(ring, snapshot, "offset 0 must leave ring byte-identical");

        // Promote offset 14 (0x1000 + 14*0x30) across the 127->0 wrap boundary.
        rotate_ring_to_head(&mut ring, read_idx, 14);
        assert_eq!(ring[(read_idx as usize + 1) & 127], 0x1000 + 14 * SLOT_STRIDE);
        let remaining: Vec<usize> = (1..20)
            .map(|i| ring[(read_idx as usize + 1 + i) & 127])
            .collect();
        let expected: Vec<usize> = (0..20)
            .filter(|&i| i != 14)
            .map(|i| 0x1000 + i * SLOT_STRIDE)
            .collect();
        assert_eq!(remaining, expected, "remaining ring slots must stay in strict topological order");
    }

    #[test]
    fn page_budget_forward_donation_and_submission_order_invariants_hold() {
        let lpt = test_schedule();

        // 1. Verify rank-budget rebalance conserves 100% of pages, keeps ranks 0..1 intact,
        // and preserves monotonic non-increasing order.
        let orig_ranks = [22u32, 18, 15, 13, 11, 9, 7, 5];
        let orig_shared = 25u32;
        let orig_total: u32 = orig_ranks.iter().sum::<u32>() + orig_shared;
        let mut ranks = orig_ranks;
        let mut shared = orig_shared;
        rebalance_rank_budgets(&mut ranks, &mut shared);
        assert_eq!(ranks[0], orig_ranks[0]);
        assert_eq!(ranks[1], orig_ranks[1]);
        assert_eq!(ranks.iter().sum::<u32>() + shared, orig_total);
        assert!(shared > orig_shared);
        for w in ranks.windows(2) {
            assert!(w[0] >= w[1], "rank budgets must remain monotonically non-increasing: {ranks:?}");
        }

        // 2. Adversarial forward-donation deadlock & submission-order simulation:
        // 24 phases across 8 workers, shared_reserve = 2 (tiny!), every phase >= 8 needs 2 pages,
        // so promoted phases exhaust shared_reserve immediately and MUST be woken by FIFO head
        // slots 0, 1, 2... completing and submitting in strict topological order 0..24!
        #[derive(Clone, Debug)]
        struct SimSlot {
            cand: Candidate,
            active_rank: usize,
            budget: u32,
            used: u32,
            pages_needed: u32,
            privileged_head: bool,
            done: bool,
            submitted: bool,
        }

        let n_slots = 24usize;
        let workers = 8usize;
        let mut rank_table = [4u32, 4, 2, 2, 2, 1, 1, 1];
        let mut shared_pool = 2u32;
        rebalance_rank_budgets(&mut rank_table, &mut shared_pool);

        let mut slots: Vec<SimSlot> = (0..n_slots)
            .map(|idx| {
                let (phase_id, cb, arg) = match idx {
                    18 => (0x4E, 0x93CD10, 1),
                    12 => (0x43, 0xFD2D80, 0),
                    9 => (0x41, 0x1353D40, 0),
                    14 => (0x45, 0xDC0120, 0),
                    16 => (0x0B, 0x1258AD0, 0),
                    20 => (0x17, 0x111C540, 0),
                    _ => (0x31, 0x200000, 0),
                };
                SimSlot {
                    cand: cand(lpt, phase_id, cb, arg, true),
                    active_rank: idx,
                    budget: if idx < workers { rank_table[idx] } else { 0 },
                    used: 0,
                    pages_needed: 3,
                    privileged_head: idx == 0,
                    done: false,
                    submitted: false,
                }
            })
            .collect();

        let mut unpopped: Vec<usize> = (0..n_slots).collect();
        // (slot_idx, was_promoted)
        let mut running: Vec<Option<(usize, bool)>> = vec![None; workers];
        let mut promoted_in_flight = 0usize;
        let mut pop_order = Vec::new();
        let mut submit_order = Vec::new();
        let mut next_submit = 0usize;

        for step in 0..500 {
            // Free workers pop using exact production `select_ring_offset` + `max(R_head) < min(U)` check.
            for lane in &mut running {
                if lane.is_none() && !unpopped.is_empty() {
                    let cands: Vec<Candidate> = unpopped.iter().map(|&i| slots[i].cand).collect();
                    let off = select_ring_offset(true, &cands, workers, promoted_in_flight, false);
                    let slot_idx = unpopped.remove(off);
                    let was_promoted = off > 0;
                    if was_promoted {
                        promoted_in_flight += 1;
                    }
                    // Check invariant: unpopped stays strictly sorted ascending!
                    assert!(unpopped.windows(2).all(|w| w[0] < w[1]));
                    // Check invariant: every non-promoted running slot has idx < min(unpopped)!
                    if !was_promoted && let Some(&min_u) = unpopped.first() {
                        assert!(slot_idx < min_u);
                    }
                    pop_order.push(slot_idx);
                    *lane = Some((slot_idx, was_promoted));
                }
            }

            // Advance running workers by 1 page or finish if all pages acquired.
            let mut progressed = false;
            for lane in &mut running {
                let Some((s_idx, was_promoted)) = *lane else { continue };
                if slots[s_idx].used < slots[s_idx].pages_needed {
                    if slots[s_idx].used < slots[s_idx].budget {
                        slots[s_idx].used += 1;
                        progressed = true;
                    } else if shared_pool > 0 {
                        shared_pool -= 1;
                        slots[s_idx].budget += 1;
                        slots[s_idx].used += 1;
                        progressed = true;
                    } else if slots[s_idx].privileged_head {
                        // Privileged head flushes partial command list (`0x55ACF10` / `0x49B0`).
                        slots[s_idx].budget += 1;
                        slots[s_idx].used += 1;
                        progressed = true;
                    }
                }
                if slots[s_idx].used == slots[s_idx].pages_needed {
                    // Complete slot (`0x4DEB5A0`): donate unused pages strictly forward to j > s_idx!
                    slots[s_idx].done = true;
                    let mut donate = slots[s_idx].budget.saturating_sub(slots[s_idx].used);
                    for j in (s_idx + 1)..n_slots {
                        if !slots[j].done {
                            slots[j].active_rank = slots[j].active_rank.saturating_sub(1);
                            let cap = if slots[j].active_rank < workers {
                                rank_table[slots[j].active_rank]
                            } else {
                                0
                            };
                            if slots[j].budget < cap && donate > 0 {
                                let give = donate.min(cap - slots[j].budget);
                                slots[j].budget += give;
                                donate -= give;
                            }
                        }
                    }
                    shared_pool += donate;
                    if was_promoted {
                        promoted_in_flight -= 1;
                    }
                    *lane = None;
                    progressed = true;
                }
            }

            // Render coordinator drains `subrender_slot_array[0..n_slots]` strictly in topological order!
            while next_submit < n_slots && slots[next_submit].done {
                slots[next_submit].submitted = true;
                submit_order.push(next_submit);
                // `0x50BB3F0`: donate used pages strictly forward to j > next_submit!
                let mut donate = slots[next_submit].used;
                for j in (next_submit + 1)..n_slots {
                    if !slots[j].done {
                        let cap = if slots[j].active_rank < workers {
                            rank_table[slots[j].active_rank]
                        } else {
                            0
                        };
                        if slots[j].budget < cap && donate > 0 {
                            let give = donate.min(cap - slots[j].budget);
                            slots[j].budget += give;
                            donate -= give;
                        }
                    }
                }
                shared_pool += donate;
                next_submit += 1;
                if next_submit < n_slots {
                    slots[next_submit].privileged_head = true;
                    progressed = true;
                }
            }

            if next_submit == n_slots {
                break;
            }
            assert!(progressed, "deadlock detected at step {step}: next_submit={next_submit}");
        }

        assert_eq!(pop_order[0], 18, "Phase 0x4E (slot 18) must be popped 1st");
        assert_eq!(
            submit_order,
            (0..n_slots).collect::<Vec<_>>(),
            "GPU command-list submission order must remain 100% invariant (0..N)"
        );
        assert_eq!(promoted_in_flight, 0);
    }

    static WAKE_SERIAL: Mutex<()> = Mutex::new(());
    static RECEIVED: Mutex<Vec<usize>> = Mutex::new(Vec::new());
    static SET_EVENT_UNDER_LOCK: AtomicBool = AtomicBool::new(false);
    static PRIO_SYNCS_AT_SET_EVENT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);

    extern "system" fn record_set_event(event: usize) -> i32 {
        if PENDING_WAKES.try_lock().is_err() {
            SET_EVENT_UNDER_LOCK.store(true, Ordering::Relaxed);
        }
        PRIO_SYNCS_AT_SET_EVENT.store(prio_syncs(), Ordering::Relaxed);
        RECEIVED.lock().unwrap_or_else(|e| e.into_inner()).push(event);
        1
    }

    fn title_with_recorded_set_event() -> std::sync::MutexGuard<'static, ()> {
        let serial = WAKE_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let lpt = test_schedule();
        STATE.get_or_init(|| State {
            lpt,
            base: record_set_event as *const () as usize - lpt.set_event,
            rank_budget_home: 0,
            slots_base: 0,
            workers: 8,
        });
        RECEIVED.lock().unwrap_or_else(|e| e.into_inner()).clear();
        SET_EVENT_UNDER_LOCK.store(false, Ordering::Relaxed);
        PRIO_SYNCS_AT_SET_EVENT.store(u64::MAX, Ordering::Relaxed);
        serial
    }

    fn prio_syncs() -> u64 {
        larp_core::engage::snapshot()[larp_core::engage::Engage::SubrenderPrioSyncs as usize]
    }

    fn deferred_wakes() -> u64 {
        larp_core::engage::snapshot()[larp_core::engage::Engage::LptWakesDeferred as usize]
    }

    #[test]
    fn render_frame_end_releases_deferred_wakes_once_in_order_outside_the_wake_lock() {
        let _serial = title_with_recorded_set_event();
        let before = deferred_wakes();
        let events = [0x11, 0x22, 0x33, 0x44, 0x55];
        for event in events {
            assert_eq!(defer_worker_wake(event), 1);
        }
        assert!(RECEIVED.lock().unwrap().is_empty());
        assert_eq!(deferred_wakes() - before, 5);

        super::super::render_frame_end();
        assert_eq!(*RECEIVED.lock().unwrap(), events);
        assert!(!HAS_PENDING_WAKES.load(Ordering::Acquire));
        assert!(!SET_EVENT_UNDER_LOCK.load(Ordering::Relaxed));

        super::super::render_frame_end();
        assert_eq!(*RECEIVED.lock().unwrap(), events);
        assert_eq!(deferred_wakes() - before, 5);
    }

    #[test]
    fn wakes_deferred_while_the_render_thread_ends_frames_are_each_delivered_once() {
        let _serial = title_with_recorded_set_event();
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(Ordering::Acquire) {
                    super::super::render_frame_end();
                }
            });
            for event in 1..=2000usize {
                defer_worker_wake(event);
            }
            done.store(true, Ordering::Release);
        });
        super::super::render_frame_end();
        let mut received = RECEIVED.lock().unwrap().clone();
        received.sort_unstable();
        assert_eq!(received, (1..=2000).collect::<Vec<usize>>());
    }

    #[test]
    fn render_frame_end_releases_wakes_before_the_priority_sync_runs() {
        let _serial = title_with_recorded_set_event();
        let before = prio_syncs();
        for event in [0x61, 0x62] {
            assert_eq!(defer_worker_wake(event), 1);
        }
        super::super::render_frame_end_with(|| {
            assert_eq!(*RECEIVED.lock().unwrap(), [0x61, 0x62]);
            larp_core::engage::add(larp_core::engage::Engage::SubrenderPrioSyncs);
        });
        let synced = prio_syncs();
        assert_eq!(*RECEIVED.lock().unwrap(), [0x61, 0x62]);
        assert_eq!(PRIO_SYNCS_AT_SET_EVENT.load(Ordering::Relaxed), before);
        assert_eq!(synced, before + 1, "priority sync did not run after wakes were released");
    }
}
