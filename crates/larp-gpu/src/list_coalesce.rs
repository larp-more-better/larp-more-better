//! Host command-list coalescing and empty/barrier-only list elimination (`LARP_COALESCE_HOST_LISTS`).
//!
//! Default OFF (`CoalesceMode::Off`, zero hot-path overhead).
//!
//! Modes (`LARP_COALESCE_HOST_LISTS`):
//! - `0` / `off` / unset (default): disabled.
//! - `empty`: drop truly empty host lists (0 GPU ops, 0 barriers, 0 queries/stamps) from
//!   `ExecuteCommandLists`, preserving all CPU bookkeeping, layout updates, deferred writes,
//!   and `ends_at_write` fence marks.
//! - `1` / `barriers` / `all` / `on` / `true`: empty list dropping + leading/barrier-only
//!   Enhanced/Null-UAV barrier deferral + cross-list barrier-only coalescing (including layer
//!   `sync_list` absorption) + prefix folding into submit-time layer lists (`prelude`,
//!   `copyback::behind`, `card.check`).
//!
//! Telemetry (`LARP_LIST_COALESCE_STATS=1`, default OFF): logs periodic 5s + shutdown
//! per-frame `raw_lists`, `submitted_lists`, `empty_dropped`, `barrier_lists_absorbed`,
//! `barrier_lists_emitted`, `barrier_lists_merged`, `prefix_folded`, `barrier_calls_merged`,
//! and baseline candidate counts (even when `LARP_COALESCE_HOST_LISTS=0`).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_TYPE_UAV, ID3D12GraphicsCommandList,
    ID3D12GraphicsCommandList7,
};
use windows::core::Interface;

use crate::barriers::{
    ACCESS_COMMON, ACCESS_NO_ACCESS, Global, SYNC_ALL, SYNC_ALL_SHADING, SYNC_NONE, SYNC_SPLIT,
    Texture, try_merge_global,
};
use crate::host::HostList;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CoalesceMode {
    Off,
    EmptyOnly,
    All,
    /// Zero-submit-tax coalescing (`LARP_COALESCE_HOST_LISTS=fast` / `LARP_L5_LIST_SURGERY=1`):
    /// drops empty lists, records barriers normally on parallel worker threads (zero work-list
    /// deferral/flush), passes singleton barrier-only lists straight through using the already-closed
    /// worker `ID3D12CommandList` (zero submit-thread Reset/Barrier/Close), merges 2+ consecutive
    /// barrier lists, folds prefixes into layer lists, and elides pure-global barrier-only lists
    /// at ECL boundaries.
    Fast,
}

impl CoalesceMode {
    #[inline]
    pub(crate) fn coalesces_barriers(self) -> bool {
        matches!(self, Self::All | Self::Fast)
    }

    #[inline]
    pub(crate) fn defers_barriers(self) -> bool {
        matches!(self, Self::All)
    }

    #[inline]
    pub(crate) fn is_fast(self) -> bool {
        matches!(self, Self::Fast)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ListDisposition {
    /// Recorded real non-barrier GPU work, opaque legacy barriers, or profiling stamps.
    Work,
    /// Recorded ONLY deferrable barriers in `HostList::deferred_barriers`.
    BarrierOnly,
    /// Recorded ZERO GPU ops, ZERO barriers, ZERO queries/stamps. Safe to drop.
    Empty,
}

/// Pure classification of a closed `HostList`'s recorded GPU activity flags.
/// Guarantees that any list with non-barrier GPU work (draws/dispatches/copies/clears/
/// resolves/queries/RTAS/`WriteBufferImmediate`), opaque legacy barriers, profiling stamps,
/// `away` owned textures, or non-deferred barriers is NEVER dropped as `Empty`.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn classify_list_flags(
    mode: CoalesceMode,
    has_non_barrier_work: bool,
    has_opaque_legacy_barrier: bool,
    has_profiling_stamps: bool,
    has_away: bool,
    has_lead_sync: bool,
    has_deferred_barriers: bool,
    has_barrier: bool,
    has_pending_barriers: bool,
) -> ListDisposition {
    if has_non_barrier_work
        || has_opaque_legacy_barrier
        || has_profiling_stamps
        || has_away
        || has_lead_sync
    {
        return ListDisposition::Work;
    }
    if mode.coalesces_barriers() && has_deferred_barriers {
        return ListDisposition::BarrierOnly;
    }
    if has_barrier || has_pending_barriers {
        return ListDisposition::Work;
    }
    ListDisposition::Empty
}

pub(crate) fn parse_coalesce_mode(raw: Option<&str>) -> CoalesceMode {
    let Some(val) = raw.map(str::trim) else {
        return CoalesceMode::Off;
    };
    if val.is_empty()
        || val.eq_ignore_ascii_case("0")
        || val.eq_ignore_ascii_case("off")
        || val.eq_ignore_ascii_case("false")
        || val.eq_ignore_ascii_case("no")
    {
        return CoalesceMode::Off;
    }
    if val.eq_ignore_ascii_case("empty") {
        return CoalesceMode::EmptyOnly;
    }
    if val.eq_ignore_ascii_case("fast")
        || val.eq_ignore_ascii_case("passthrough")
        || val.eq_ignore_ascii_case("pass_through")
    {
        return CoalesceMode::Fast;
    }
    if val.eq_ignore_ascii_case("1")
        || val.eq_ignore_ascii_case("true")
        || val.eq_ignore_ascii_case("yes")
        || val.eq_ignore_ascii_case("on")
        || val.eq_ignore_ascii_case("barriers")
        || val.eq_ignore_ascii_case("all")
    {
        return CoalesceMode::All;
    }
    CoalesceMode::Off
}

/// Resolves an optional env override with meta-switch fallback (`LARP_L5_LIST_SURGERY=1`).
/// An explicit `0/off/false/no` keeps the lever off even when the meta-switch is on;
/// an explicit `1/on/true/yes` turns it on even when the meta-switch is off.
pub(crate) fn parse_meta_override(raw: Option<&str>, meta_on: bool) -> bool {
    let Some(val) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return meta_on;
    };
    if val.eq_ignore_ascii_case("1")
        || val.eq_ignore_ascii_case("true")
        || val.eq_ignore_ascii_case("yes")
        || val.eq_ignore_ascii_case("on")
    {
        return true;
    }
    if val.eq_ignore_ascii_case("0")
        || val.eq_ignore_ascii_case("false")
        || val.eq_ignore_ascii_case("no")
        || val.eq_ignore_ascii_case("off")
    {
        return false;
    }
    meta_on
}

/// Resolves `LARP_COALESCE_HOST_LISTS` with `LARP_L5_LIST_SURGERY=1` fallback to `CoalesceMode::Fast`.
pub(crate) fn resolve_coalesce_mode(raw: Option<&str>, meta_on: bool) -> CoalesceMode {
    if let Some(val) = raw.map(str::trim).filter(|v| !v.is_empty()) {
        return parse_coalesce_mode(Some(val));
    }
    if meta_on {
        CoalesceMode::Fast
    } else {
        CoalesceMode::Off
    }
}

#[inline]
pub(crate) fn l5_list_surgery_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = larp_core::opts::env_on("LARP_L5_LIST_SURGERY");
        if on {
            tracing::info!(
                "LARP_L5_LIST_SURGERY: active (enables fast list coalescing, ECL start-drain elision, barrier call dedup unless overridden)"
            );
        }
        on
    })
}

#[inline]
pub(crate) fn mode() -> CoalesceMode {
    static MODE: OnceLock<CoalesceMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let m = resolve_coalesce_mode(
            std::env::var("LARP_COALESCE_HOST_LISTS").ok().as_deref(),
            l5_list_surgery_enabled(),
        );
        if m != CoalesceMode::Off {
            tracing::info!(
                mode = ?m,
                "LARP_COALESCE_HOST_LISTS: active (empty/barrier-only host list coalescing)"
            );
        }
        m
    })
}

#[inline]
pub(crate) fn enabled() -> bool {
    mode() != CoalesceMode::Off
}

#[inline]
pub(crate) fn coalesce_barriers_enabled() -> bool {
    mode().coalesces_barriers()
}

/// True only in legacy `CoalesceMode::All` where worker threads withhold barrier recording
/// until first GPU work or submit-time re-recording. False in `Fast` mode.
#[inline]
pub(crate) fn defer_barriers_enabled() -> bool {
    mode().defers_barriers()
}

#[inline]
pub(crate) fn is_fast_mode() -> bool {
    mode().is_fast()
}

/// L5.2 (`LARP_ELIDE_ECL_START_DRAINS=1`, default OFF): elides provably redundant start-of-ECL
/// `UAV(NULL)` drains on layer-owned lists (`readback_up_send`, split `card.check`, ECL-head `prelude`).
#[inline]
pub(crate) fn elide_ecl_start_drains_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_meta_override(
            std::env::var("LARP_ELIDE_ECL_START_DRAINS").ok().as_deref(),
            l5_list_surgery_enabled(),
        );
        if on {
            tracing::info!("LARP_ELIDE_ECL_START_DRAINS: active (eliding redundant start-of-ECL layer UAV drains)");
        }
        on
    })
}

/// L5.3 (`LARP_DEDUP_BARRIER_CALL=1`, default OFF): deduplicates subsumed non-split `Global`
/// barriers in-place within each `title_groups` call and drops no-op same-layout `SYNC_NONE`
/// texture barriers.
#[inline]
pub(crate) fn dedup_barrier_call_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_meta_override(
            std::env::var("LARP_DEDUP_BARRIER_CALL").ok().as_deref(),
            l5_list_surgery_enabled(),
        );
        if on {
            tracing::info!("LARP_DEDUP_BARRIER_CALL: active (in-place per-call global barrier dedup + no-op texture barrier drop)");
        }
        on
    })
}

#[inline]
pub(crate) fn stats_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = larp_core::opts::env_on("LARP_LIST_COALESCE_STATS");
        if on {
            tracing::info!(
                mode = ?mode(),
                "LARP_LIST_COALESCE_STATS: on (periodic 5s + shutdown list coalescing attribution)"
            );
        }
        on
    })
}

pub(crate) fn consult_toggles() {
    let _ = l5_list_surgery_enabled();
    let _ = mode();
    let _ = elide_ecl_start_drains_enabled();
    let _ = dedup_barrier_call_enabled();
    let _ = stats_enabled();
}

/// One deferrable barrier operation captured before any non-barrier GPU op on a `HostList`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DeferredBarrierOp {
    Enhanced {
        globals: Vec<Global>,
        textures: Vec<Texture>,
    },
    /// Legacy `D3D12_RESOURCE_BARRIER_TYPE_UAV` with `pResource == NULL` (no resource pointer).
    LegacyNullUav,
}

/// Leading barriers deferred on a `HostList` until either the first non-barrier GPU op arrives
/// (flushed onto `list.list7`/`list.list` in exact recorded order) or `Host::submit` absorbs
/// them across consecutive barrier-only lists.
#[derive(Default)]
pub(crate) struct DeferredBarriers {
    ops: Vec<DeferredBarrierOp>,
    compute: bool,
}

// SAFETY: Every `Texture::resource` inside `ops` borrows a host `ID3D12Resource` kept alive
// by `HostList::named` / `HostList::entries` for the lifetime of the recording and its flight.
unsafe impl Send for DeferredBarriers {}

impl DeferredBarriers {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.ops.clear();
        self.compute = false;
    }

    pub(crate) fn push(&mut self, op: DeferredBarrierOp, compute: bool) {
        if self.ops.is_empty() {
            self.compute = compute;
        }
        self.ops.push(op);
    }

    pub(crate) fn take(&mut self) -> (Vec<DeferredBarrierOp>, bool) {
        let compute = self.compute;
        self.compute = false;
        (std::mem::take(&mut self.ops), compute)
    }

    /// Non-destructive clone into `out` (handles duplicate appearances of a `HostList` in `runs`).
    pub(crate) fn extend_into(&self, out: &mut Vec<DeferredBarrierOp>) {
        out.extend(self.ops.iter().cloned());
    }
}

/// A single D3D12 barrier call produced by [`coalesce_barrier_ops`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CoalescedBatch {
    Enhanced {
        globals: Vec<Global>,
        textures: Vec<Texture>,
    },
    LegacyNullUav,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CoalesceResult {
    pub(crate) batches: Vec<CoalescedBatch>,
    pub(crate) raw_calls: u64,
    pub(crate) emitted_calls: u64,
    pub(crate) merged_calls: u64,
}

/// Expands composite D3D12 barrier sync bits (`SYNC_DRAW`, `SYNC_ALL_SHADING`,
/// `SYNC_NON_PIXEL_SHADING`) into leaf stage bits so subset checks are exact.
#[inline]
fn expand_sync_leaves(sync: u32) -> u32 {
    if sync & SYNC_ALL != 0 {
        return u32::MAX & !SYNC_SPLIT;
    }
    let mut out = sync;
    // SYNC_DRAW (0x2): INDEX_INPUT | VERTEX | PIXEL | DEPTH_STENCIL | RENDER_TARGET
    if sync & 0x2 != 0 {
        out |= 0x4 | 0x8 | 0x10 | 0x20 | 0x40;
    }
    // SYNC_ALL_SHADING (0x1000): VERTEX | PIXEL | COMPUTE | RAYTRACING
    if sync & SYNC_ALL_SHADING != 0 {
        out |= 0x8 | 0x10 | 0x80 | 0x100;
    }
    // SYNC_NON_PIXEL_SHADING (0x2000): VERTEX | COMPUTE | RAYTRACING
    if sync & 0x2000 != 0 {
        out |= 0x8 | 0x80 | 0x100;
    }
    out & !(0x2 | SYNC_ALL_SHADING | 0x2000)
}

#[inline]
fn access_subsumes(sup: u32, sub: u32) -> bool {
    if sub == ACCESS_NO_ACCESS {
        return true;
    }
    if sup == ACCESS_NO_ACCESS {
        return false;
    }
    if sup == ACCESS_COMMON {
        return true;
    }
    if sub == ACCESS_COMMON {
        return false;
    }
    (sup & sub) == sub
}

/// True iff `sup` covers every sync stage and memory access of `sub` (neither split).
#[inline]
pub(crate) fn global_subsumes(sup: Global, sub: Global) -> bool {
    if ((sup.sync[0] | sup.sync[1] | sub.sync[0] | sub.sync[1]) & SYNC_SPLIT) != 0 {
        return false;
    }
    let s0_sub = expand_sync_leaves(sub.sync[0]);
    let s1_sub = expand_sync_leaves(sub.sync[1]);
    let s0_ok = sub.sync[0] == SYNC_NONE || (expand_sync_leaves(sup.sync[0]) & s0_sub) == s0_sub;
    let s1_ok = sub.sync[1] == SYNC_NONE || (expand_sync_leaves(sup.sync[1]) & s1_sub) == s1_sub;
    s0_ok
        && s1_ok
        && access_subsumes(sup.access[0], sub.access[0])
        && access_subsumes(sup.access[1], sub.access[1])
}

fn insert_global(globals: &mut Vec<Global>, incoming: Global, compute: bool) {
    if globals.iter().any(|&g| global_subsumes(g, incoming)) {
        return;
    }
    globals.retain(|&g| !global_subsumes(incoming, g));
    for existing in globals.iter_mut() {
        if existing.sync == incoming.sync
            && let Some(merged) = try_merge_global(*existing, incoming, compute)
        {
            *existing = merged;
            return;
        }
    }
    globals.push(incoming);
}

/// Coalesces a sequence of back-to-back barrier operations (with ZERO intervening draws,
/// dispatches, copies, clears, resolves, queries, or RTAS builds) into the minimal
/// D3D12-legal sequence of [`CoalescedBatch`] calls.
///
/// Safety invariants preserved:
/// 1. `SYNC_SPLIT` barriers never merge with adjacent barriers.
/// 2. Two `D3D12_TEXTURE_BARRIER`s referencing the same `ID3D12Resource` pointer always flush
///    into separate sequential `Barrier()` calls (preserving multi-step layout transition chains).
/// 3. Unsynchronized texture layout transitions (`layout[0] != layout[1]` with `SyncBefore == NONE`
///    or `SyncAfter == NONE`) never reorder across barriers with non-`NONE` sync scopes.
/// 4. `Global` barriers deduplicate via exact subsumption (`global_subsumes`) and exact-sync
///    access merging (`try_merge_global`), while distinct non-subsuming sync scopes stay as
///    separate entries inside ONE `Barrier()` call (zero false-dependency widening).
/// 5. Consecutive `LegacyNullUav` barriers deduplicate, while remaining ordered relative to
///    Enhanced barrier batches.
pub(crate) fn coalesce_barrier_ops(ops: &[DeferredBarrierOp], compute: bool) -> CoalesceResult {
    let mut batches: Vec<CoalescedBatch> = Vec::new();
    let mut cur_globals: Vec<Global> = Vec::new();
    let mut cur_textures: Vec<Texture> = Vec::new();
    let mut cur_has_unsynced_after_layout = false;
    let mut cur_has_sync_after = false;
    let mut last_was_null_uav = false;
    let mut raw_calls = 0u64;

    let flush_cur = |batches: &mut Vec<CoalescedBatch>,
                     cur_globals: &mut Vec<Global>,
                     cur_textures: &mut Vec<Texture>,
                     cur_has_unsynced_after_layout: &mut bool,
                     cur_has_sync_after: &mut bool| {
        if !cur_globals.is_empty() || !cur_textures.is_empty() {
            batches.push(CoalescedBatch::Enhanced {
                globals: std::mem::take(cur_globals),
                textures: std::mem::take(cur_textures),
            });
            *cur_has_unsynced_after_layout = false;
            *cur_has_sync_after = false;
        }
    };

    for op in ops {
        match op {
            DeferredBarrierOp::LegacyNullUav => {
                raw_calls += 1;
                flush_cur(
                    &mut batches,
                    &mut cur_globals,
                    &mut cur_textures,
                    &mut cur_has_unsynced_after_layout,
                    &mut cur_has_sync_after,
                );
                if !last_was_null_uav {
                    batches.push(CoalescedBatch::LegacyNullUav);
                    last_was_null_uav = true;
                }
            }
            DeferredBarrierOp::Enhanced { globals, textures } => {
                if globals.is_empty() && textures.is_empty() {
                    continue;
                }
                raw_calls += 1;
                last_was_null_uav = false;

                let has_split = globals
                    .iter()
                    .any(|g| (g.sync[0] | g.sync[1]) & SYNC_SPLIT != 0)
                    || textures
                        .iter()
                        .any(|t| (t.sync[0] | t.sync[1]) & SYNC_SPLIT != 0);
                if has_split {
                    flush_cur(
                        &mut batches,
                        &mut cur_globals,
                        &mut cur_textures,
                        &mut cur_has_unsynced_after_layout,
                        &mut cur_has_sync_after,
                    );
                    batches.push(CoalescedBatch::Enhanced {
                        globals: globals.clone(),
                        textures: textures.clone(),
                    });
                    continue;
                }

                if !cur_globals.is_empty() || !cur_textures.is_empty() {
                    let resource_collision = textures
                        .iter()
                        .any(|t| cur_textures.iter().any(|p| p.resource == t.resource));
                    let incoming_has_sync_before = globals.iter().any(|g| g.sync[0] != SYNC_NONE)
                        || textures.iter().any(|t| t.sync[0] != SYNC_NONE);
                    let incoming_has_unsynced_before_layout = textures
                        .iter()
                        .any(|t| t.layout[0] != t.layout[1] && t.sync[0] == SYNC_NONE);

                    if resource_collision
                        || (cur_has_unsynced_after_layout && incoming_has_sync_before)
                        || (cur_has_sync_after && incoming_has_unsynced_before_layout)
                    {
                        flush_cur(
                            &mut batches,
                            &mut cur_globals,
                            &mut cur_textures,
                            &mut cur_has_unsynced_after_layout,
                            &mut cur_has_sync_after,
                        );
                    }
                }

                for &g in globals {
                    insert_global(&mut cur_globals, g, compute);
                }
                cur_textures.extend_from_slice(textures);
                cur_has_unsynced_after_layout |= textures
                    .iter()
                    .any(|t| t.layout[0] != t.layout[1] && t.sync[1] == SYNC_NONE);
                cur_has_sync_after |= globals.iter().any(|g| g.sync[1] != SYNC_NONE)
                    || textures.iter().any(|t| t.sync[1] != SYNC_NONE);
            }
        }
    }

    flush_cur(
        &mut batches,
        &mut cur_globals,
        &mut cur_textures,
        &mut cur_has_unsynced_after_layout,
        &mut cur_has_sync_after,
    );

    let emitted_calls = batches.len() as u64;
    let merged_calls = raw_calls.saturating_sub(emitted_calls);
    CoalesceResult {
        batches,
        raw_calls,
        emitted_calls,
        merged_calls,
    }
}

/// Attempts to defer an enhanced barrier call on `list` when `LARP_COALESCE_HOST_LISTS=all`
/// and `list` has not yet recorded any non-barrier GPU op, opaque legacy barrier, or profiling stamp.
#[inline]
pub(crate) fn try_defer_enhanced(list: &HostList, globals: &[Global], textures: &[Texture]) -> bool {
    if !defer_barriers_enabled() {
        return false;
    }
    if list.has_non_barrier_work.load(Relaxed)
        || list.has_opaque_legacy_barrier.load(Relaxed)
        || list.has_profiling_stamps()
        || list.lead_sync.load(Relaxed)
    {
        return false;
    }
    let mut deferred = list.deferred_barriers.lock().unwrap_or_else(|e| e.into_inner());
    deferred.push(
        DeferredBarrierOp::Enhanced {
            globals: globals.to_vec(),
            textures: textures.to_vec(),
        },
        list.is_compute(),
    );
    true
}

/// Shadow-records a leading enhanced barrier call in `CoalesceMode::Fast` while the worker
/// thread ALSO records normally onto `list.list7`. If the list later receives GPU work, the
/// shadow copy is simply ignored (zero flush, zero mutex lock on `on_gpu_work`). If the list
/// closes barrier-only, submit can pass the already-closed worker list straight through for
/// singletons or replay the shadow ops when merging 2+ barrier lists / folding into a layer list.
#[inline]
pub(crate) fn shadow_enhanced(list: &HostList, globals: &[Global], textures: &[Texture]) {
    if !is_fast_mode() {
        return;
    }
    if list.has_non_barrier_work.load(Relaxed)
        || list.has_opaque_legacy_barrier.load(Relaxed)
        || list.has_profiling_stamps()
        || list.lead_sync.load(Relaxed)
    {
        return;
    }
    let mut deferred = list.deferred_barriers.lock().unwrap_or_else(|e| e.into_inner());
    deferred.push(
        DeferredBarrierOp::Enhanced {
            globals: globals.to_vec(),
            textures: textures.to_vec(),
        },
        list.is_compute(),
    );
}

/// Attempts to defer a legacy `pResource == NULL` UAV barrier on `list` (`CoalesceMode::All`).
#[inline]
pub(crate) fn try_defer_legacy_null_uav(list: &HostList) -> bool {
    if !defer_barriers_enabled() {
        return false;
    }
    if list.has_non_barrier_work.load(Relaxed)
        || list.has_opaque_legacy_barrier.load(Relaxed)
        || list.has_profiling_stamps()
        || list.lead_sync.load(Relaxed)
    {
        return false;
    }
    list.has_barrier.store(true, Relaxed);
    let mut deferred = list.deferred_barriers.lock().unwrap_or_else(|e| e.into_inner());
    deferred.push(DeferredBarrierOp::LegacyNullUav, list.is_compute());
    true
}

/// Shadow-records a leading legacy `pResource == NULL` UAV barrier in `CoalesceMode::Fast`.
#[inline]
pub(crate) fn shadow_legacy_null_uav(list: &HostList) {
    if !is_fast_mode() {
        return;
    }
    if list.has_non_barrier_work.load(Relaxed)
        || list.has_opaque_legacy_barrier.load(Relaxed)
        || list.has_profiling_stamps()
        || list.lead_sync.load(Relaxed)
    {
        return;
    }
    list.has_barrier.store(true, Relaxed);
    let mut deferred = list.deferred_barriers.lock().unwrap_or_else(|e| e.into_inner());
    deferred.push(DeferredBarrierOp::LegacyNullUav, list.is_compute());
}

/// Flushes any leading deferred barriers on `list` onto `list.list` / `list.list7` in strict
/// order BEFORE a non-barrier GPU op or opaque legacy barrier is recorded (`CoalesceMode::All`).
pub(crate) fn flush_deferred_to_list(list: &HostList) {
    if !defer_barriers_enabled() {
        return;
    }
    let (ops, compute) = {
        let mut deferred = list.deferred_barriers.lock().unwrap_or_else(|e| e.into_inner());
        if deferred.is_empty() {
            return;
        }
        deferred.take()
    };
    let result = coalesce_barrier_ops(&ops, compute);
    record_batches_on_list7(&list.list, &list.list7, &result.batches, result.merged_calls);
    if stats_enabled() {
        LC_STATS[LC_BARRIER_CALLS_RAW].fetch_add(result.raw_calls, Relaxed);
        LC_STATS[LC_BARRIER_CALLS_EMITTED].fetch_add(result.emitted_calls, Relaxed);
        LC_STATS[LC_BARRIER_CALLS_MERGED].fetch_add(result.merged_calls, Relaxed);
    }
}

/// Records `batches` directly onto `list` + `list7`.
pub(crate) fn record_batches_on_list7(
    list: &ID3D12GraphicsCommandList,
    list7: &ID3D12GraphicsCommandList7,
    batches: &[CoalescedBatch],
    merged_calls: u64,
) {
    let mut saved_remaining = merged_calls;
    for batch in batches {
        match batch {
            CoalescedBatch::Enhanced { globals, textures } => {
                crate::barriers::record_coalesced_enhanced(
                    list7,
                    globals,
                    textures,
                    saved_remaining,
                );
                saved_remaining = 0;
            }
            CoalescedBatch::LegacyNullUav => {
                // SAFETY: an open list; NULL-resource UAV barrier has no borrowed pointers.
                unsafe {
                    list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                        ..Default::default()
                    }]);
                }
            }
        }
    }
}

/// Records `batches` onto an open `ID3D12GraphicsCommandList` (casting to `List7` once if needed).
pub(crate) fn record_batches_on(
    list: &ID3D12GraphicsCommandList,
    batches: &[CoalescedBatch],
    merged_calls: u64,
) -> windows::core::Result<()> {
    if batches.is_empty() {
        return Ok(());
    }
    let has_enhanced = batches
        .iter()
        .any(|b| matches!(b, CoalescedBatch::Enhanced { .. }));
    if has_enhanced {
        let list7: ID3D12GraphicsCommandList7 = list.cast()?;
        record_batches_on_list7(list, &list7, batches, merged_calls);
    } else {
        for batch in batches {
            if matches!(batch, CoalescedBatch::LegacyNullUav) {
                // SAFETY: an open list; NULL-resource UAV barrier has no borrowed pointers.
                unsafe {
                    list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                        ..Default::default()
                    }]);
                }
            }
        }
    }
    Ok(())
}

/// Accumulator for consecutive barrier-only lists and `sync_list`s within one `Host::submit`.
/// True iff `ops` is non-empty and contains ONLY pure global execution/memory barriers
/// (zero texture layout transitions and zero `SYNC_SPLIT` barriers), meaning an `ExecuteCommandLists`
/// boundary already provides all ordering they express.
pub(crate) fn ops_are_pure_global_elidable(ops: &[DeferredBarrierOp]) -> bool {
    if ops.is_empty() {
        return false;
    }
    ops.iter().all(|op| match op {
        DeferredBarrierOp::LegacyNullUav => true,
        DeferredBarrierOp::Enhanced { globals, textures } => {
            textures.is_empty()
                && globals
                    .iter()
                    .all(|g| (g.sync[0] | g.sync[1]) & SYNC_SPLIT == 0)
        }
    })
}

/// L5.3: In-place deduplication and same-sync merging of non-split `Global` barriers within a
/// single `ID3D12GraphicsCommandList7::Barrier()` call (zero heap allocation).
/// `SYNC_SPLIT` entries are preserved in order and never merge or subsume.
/// Returns the number of redundant global entries eliminated.
pub(crate) fn dedup_globals_in_place(globals: &mut Vec<Global>, compute: bool) -> u64 {
    let before = globals.len();
    if before <= 1 {
        return 0;
    }
    let mut write = 0usize;
    for read in 0..before {
        let incoming = globals[read];
        if (incoming.sync[0] | incoming.sync[1]) & SYNC_SPLIT != 0 {
            globals[write] = incoming;
            write += 1;
            continue;
        }
        let mut subsumed = false;
        for kept in &globals[..write] {
            if global_subsumes(*kept, incoming) {
                subsumed = true;
                break;
            }
        }
        if subsumed {
            continue;
        }
        let mut dst = 0usize;
        for src in 0..write {
            if !global_subsumes(incoming, globals[src]) {
                globals[dst] = globals[src];
                dst += 1;
            }
        }
        write = dst;
        let mut merged = false;
        for kept in &mut globals[..write] {
            if kept.sync == incoming.sync
                && let Some(m) = try_merge_global(*kept, incoming, compute)
            {
                *kept = m;
                merged = true;
                break;
            }
        }
        if !merged {
            globals[write] = incoming;
            write += 1;
        }
    }
    globals.truncate(write);
    let saved = (before - write) as u64;
    if saved > 0 && stats_enabled() {
        LC_STATS[LC_BARRIER_CALL_DEDUPED].fetch_add(saved, Relaxed);
    }
    saved
}

/// L5.3: True iff `t` is a strict D3D12 no-op texture barrier: no execution sync on either side,
/// no layout transition (`layout[0] == layout[1]`), and no flags (e.g. `DISCARD`).
#[inline]
pub(crate) fn is_noop_texture_barrier(t: &Texture) -> bool {
    t.sync[0] == SYNC_NONE
        && t.sync[1] == SYNC_NONE
        && t.layout[0] == t.layout[1]
        && t.flags == 0
}

/// Layer-owned command list sites with a leading `UAV(NULL)` drain evaluated by L5.2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LayerStartDrainSite {
    /// `Host::readback_up_send` (`host.rs:7578`): always executes either as its own `ahead` ECL or
    /// inside `PreludeSends` ahead of all title lists (only texture copies can precede it).
    ReadbackUp,
    /// `Host::card_before` `plan.check` (`host.rs:8866`): always index 0 of its own ECL when
    /// `LARP_CARD_COMPARE_SPLIT=1` (default ON).
    CardCompare { compare_split: bool },
    /// `HostList::prelude_with_barriers` (`host.rs:12257`): only needs a leading `UAV(NULL)` when
    /// a title work list has already been emitted in the current ECL group.
    Prelude { work_in_current_ecl_group: bool },
}

/// L5.2 pure decision helper: returns `true` iff the leading `UAV(NULL)` at `site` is provably
/// ordered by a prior `ExecuteCommandLists` boundary (or prior explicit transition) and may be elided.
#[inline]
pub(crate) fn should_elide_layer_start_uav(elide_flag: bool, site: LayerStartDrainSite) -> bool {
    if !elide_flag {
        return false;
    }
    match site {
        LayerStartDrainSite::ReadbackUp => true,
        LayerStartDrainSite::CardCompare { compare_split } => compare_split,
        LayerStartDrainSite::Prelude {
            work_in_current_ecl_group,
        } => !work_in_current_ecl_group,
    }
}

#[inline]
pub(crate) fn note_start_drain_elided() {
    if stats_enabled() {
        LC_STATS[LC_START_DRAINS_ELIDED].fetch_add(1, Relaxed);
    }
}

#[inline]
pub(crate) fn note_ecl_global_elided(count: u64) {
    if count > 0 && stats_enabled() {
        LC_STATS[LC_ECL_GLOBAL_ELIDED].fetch_add(count, Relaxed);
    }
}

#[derive(Default)]
pub(crate) struct PendingSubmissionBarriers {
    ops: Vec<DeferredBarrierOp>,
    absorbed_lists: u64,
    compute: bool,
    /// In `CoalesceMode::Fast`, when exactly 1 worker-recorded `BarrierOnly` `HostList` is held
    /// (with no `SyncRepeat` or 2nd list merged), holds its already-closed `ID3D12CommandList`
    /// so flushing before a `Work` list passes it straight through with zero submit-thread recording.
    single_original: Option<windows::Win32::Graphics::Direct3D12::ID3D12CommandList>,
}

impl PendingSubmissionBarriers {
    pub(crate) fn new(compute: bool) -> Self {
        Self {
            ops: Vec::new(),
            absorbed_lists: 0,
            compute,
            single_original: None,
        }
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    #[inline]
    pub(crate) fn absorbed_count(&self) -> u64 {
        self.absorbed_lists
    }

    #[inline]
    pub(crate) fn is_pure_global_elidable(&self) -> bool {
        ops_are_pure_global_elidable(&self.ops)
    }

    pub(crate) fn push_sync(&mut self) {
        self.single_original = None;
        let g = if self.compute {
            crate::barriers::FULL.sanitize_for_compute()
        } else {
            crate::barriers::FULL
        };
        self.ops.push(DeferredBarrierOp::Enhanced {
            globals: vec![g],
            textures: Vec::new(),
        });
        self.absorbed_lists += 1;
    }

    pub(crate) fn absorb_list(&mut self, list: &HostList, pass_through: bool) {
        if pass_through && self.absorbed_lists == 0 {
            self.single_original = list.list.cast().ok();
        } else {
            self.single_original = None;
        }
        let deferred = list.deferred_barriers.lock().unwrap_or_else(|e| e.into_inner());
        deferred.extend_into(&mut self.ops);
        self.absorbed_lists += 1;
    }

    #[inline]
    pub(crate) fn take_single_original(
        &mut self,
    ) -> Option<windows::Win32::Graphics::Direct3D12::ID3D12CommandList> {
        if self.absorbed_lists == 1 {
            self.single_original.take()
        } else {
            self.single_original = None;
            None
        }
    }

    #[cfg(test)]
    pub(crate) fn absorb_ops(&mut self, ops: &[DeferredBarrierOp]) {
        self.single_original = None;
        self.ops.extend(ops.iter().cloned());
        self.absorbed_lists += 1;
    }

    pub(crate) fn coalesce(&self) -> CoalesceResult {
        coalesce_barrier_ops(&self.ops, self.compute)
    }

    /// Clears pending state after passing a singleton worker-recorded barrier list straight
    /// through without submit-thread re-recording (`CoalesceMode::Fast`).
    pub(crate) fn clear_after_passthrough(&mut self) {
        if stats_enabled() {
            LC_STATS[LC_SINGLETON_PASSTHROUGH].fetch_add(1, Relaxed);
        }
        self.ops.clear();
        self.absorbed_lists = 0;
        self.single_original = None;
    }

    /// Clears pending state after eliding a pure-global barrier run at an ECL boundary.
    pub(crate) fn clear_after_elide(&mut self) -> u64 {
        let absorbed = self.absorbed_lists;
        if stats_enabled() {
            LC_STATS[LC_BARRIER_LISTS_ABSORBED].fetch_add(absorbed, Relaxed);
            LC_STATS[LC_BARRIER_LISTS_MERGED].fetch_add(absorbed, Relaxed);
            LC_STATS[LC_ECL_GLOBAL_ELIDED].fetch_add(absorbed, Relaxed);
        }
        self.ops.clear();
        self.absorbed_lists = 0;
        self.single_original = None;
        absorbed
    }

    pub(crate) fn clear_after_emit(&mut self, result: &CoalesceResult, folded_into_layer: bool) {
        if stats_enabled() {
            let absorbed = self.absorbed_lists;
            LC_STATS[LC_BARRIER_LISTS_ABSORBED].fetch_add(absorbed, Relaxed);
            if folded_into_layer {
                LC_STATS[LC_PREFIX_FOLDED].fetch_add(1, Relaxed);
                LC_STATS[LC_BARRIER_LISTS_MERGED].fetch_add(absorbed, Relaxed);
            } else if !result.batches.is_empty() {
                LC_STATS[LC_BARRIER_LISTS_EMITTED].fetch_add(1, Relaxed);
                LC_STATS[LC_BARRIER_LISTS_MERGED].fetch_add(absorbed.saturating_sub(1), Relaxed);
            } else {
                LC_STATS[LC_BARRIER_LISTS_MERGED].fetch_add(absorbed, Relaxed);
            }
            LC_STATS[LC_BARRIER_CALLS_RAW].fetch_add(result.raw_calls, Relaxed);
            LC_STATS[LC_BARRIER_CALLS_EMITTED].fetch_add(result.emitted_calls, Relaxed);
            LC_STATS[LC_BARRIER_CALLS_MERGED].fetch_add(result.merged_calls, Relaxed);
        }
        self.ops.clear();
        self.absorbed_lists = 0;
        self.single_original = None;
    }
}

// ----- Telemetry (`LARP_LIST_COALESCE_STATS=1`) -----

const LC_SUBMISSIONS: usize = 0;
const LC_RAW_LISTS: usize = 1;
const LC_SUBMITTED_LISTS: usize = 2;
const LC_EMPTY_DROPPED: usize = 3;
const LC_BARRIER_LISTS_ABSORBED: usize = 4;
const LC_BARRIER_LISTS_EMITTED: usize = 5;
const LC_BARRIER_LISTS_MERGED: usize = 6;
const LC_PREFIX_FOLDED: usize = 7;
const LC_BARRIER_CALLS_RAW: usize = 8;
const LC_BARRIER_CALLS_EMITTED: usize = 9;
const LC_BARRIER_CALLS_MERGED: usize = 10;
const LC_EMPTY_GROUPS_AVOIDED: usize = 11;
const LC_BASELINE_CANDIDATE_EMPTY: usize = 12;
const LC_BASELINE_CANDIDATE_BARRIER_ONLY: usize = 13;
const LC_SINGLETON_PASSTHROUGH: usize = 14;
const LC_ECL_GLOBAL_ELIDED: usize = 15;
const LC_START_DRAINS_ELIDED: usize = 16;
const LC_BARRIER_CALL_DEDUPED: usize = 17;
const LC_COUNT: usize = 18;

static LC_STATS: [AtomicU64; LC_COUNT] = [const { AtomicU64::new(0) }; LC_COUNT];
static LC_PERIODIC_SECS: AtomicU64 = AtomicU64::new(0);

#[inline]
pub(crate) fn note_submission(
    raw_lists: u64,
    submitted_lists: u64,
    empty_dropped: u64,
    empty_groups_avoided: u64,
    baseline_candidate_empty: u64,
    baseline_candidate_barrier_only: u64,
) {
    if !stats_enabled() {
        return;
    }
    LC_STATS[LC_SUBMISSIONS].fetch_add(1, Relaxed);
    LC_STATS[LC_RAW_LISTS].fetch_add(raw_lists, Relaxed);
    LC_STATS[LC_SUBMITTED_LISTS].fetch_add(submitted_lists, Relaxed);
    if empty_dropped > 0 {
        LC_STATS[LC_EMPTY_DROPPED].fetch_add(empty_dropped, Relaxed);
    }
    if empty_groups_avoided > 0 {
        LC_STATS[LC_EMPTY_GROUPS_AVOIDED].fetch_add(empty_groups_avoided, Relaxed);
    }
    if baseline_candidate_empty > 0 {
        LC_STATS[LC_BASELINE_CANDIDATE_EMPTY].fetch_add(baseline_candidate_empty, Relaxed);
    }
    if baseline_candidate_barrier_only > 0 {
        LC_STATS[LC_BASELINE_CANDIDATE_BARRIER_ONLY]
            .fetch_add(baseline_candidate_barrier_only, Relaxed);
    }
}

#[inline]
pub(crate) fn note_empty_group_avoided() {
    if stats_enabled() {
        LC_STATS[LC_EMPTY_GROUPS_AVOIDED].fetch_add(1, Relaxed);
    }
}

fn log_stats(tag: &str, c: &[u64; LC_COUNT], frames: u64) {
    let f = frames.max(1) as f64;
    let raw = c[LC_RAW_LISTS];
    let sub = c[LC_SUBMITTED_LISTS];
    let saved_total = raw.saturating_sub(sub);
    tracing::info!(
        mode = ?mode(),
        frames,
        submissions = c[LC_SUBMISSIONS],
        submissions_pf = format_args!("{:.2}", c[LC_SUBMISSIONS] as f64 / f),
        raw_lists = raw,
        raw_lists_pf = format_args!("{:.2}", raw as f64 / f),
        submitted_lists = sub,
        submitted_lists_pf = format_args!("{:.2}", sub as f64 / f),
        lists_saved = saved_total,
        lists_saved_pf = format_args!("{:.2}", saved_total as f64 / f),
        empty_dropped = c[LC_EMPTY_DROPPED],
        empty_dropped_pf = format_args!("{:.2}", c[LC_EMPTY_DROPPED] as f64 / f),
        barrier_lists_absorbed = c[LC_BARRIER_LISTS_ABSORBED],
        barrier_lists_emitted = c[LC_BARRIER_LISTS_EMITTED],
        barrier_lists_merged = c[LC_BARRIER_LISTS_MERGED],
        barrier_lists_merged_pf = format_args!("{:.2}", c[LC_BARRIER_LISTS_MERGED] as f64 / f),
        prefix_folded = c[LC_PREFIX_FOLDED],
        prefix_folded_pf = format_args!("{:.2}", c[LC_PREFIX_FOLDED] as f64 / f),
        barrier_calls_raw = c[LC_BARRIER_CALLS_RAW],
        barrier_calls_emitted = c[LC_BARRIER_CALLS_EMITTED],
        barrier_calls_merged = c[LC_BARRIER_CALLS_MERGED],
        barrier_calls_merged_pf = format_args!("{:.2}", c[LC_BARRIER_CALLS_MERGED] as f64 / f),
        empty_groups_avoided = c[LC_EMPTY_GROUPS_AVOIDED],
        baseline_empty_pf = format_args!("{:.2}", c[LC_BASELINE_CANDIDATE_EMPTY] as f64 / f),
        baseline_barrier_only_pf = format_args!("{:.2}", c[LC_BASELINE_CANDIDATE_BARRIER_ONLY] as f64 / f),
        singleton_passthrough = c[LC_SINGLETON_PASSTHROUGH],
        singleton_passthrough_pf = format_args!("{:.2}", c[LC_SINGLETON_PASSTHROUGH] as f64 / f),
        ecl_global_elided = c[LC_ECL_GLOBAL_ELIDED],
        ecl_global_elided_pf = format_args!("{:.2}", c[LC_ECL_GLOBAL_ELIDED] as f64 / f),
        start_drains_elided = c[LC_START_DRAINS_ELIDED],
        barrier_call_deduped = c[LC_BARRIER_CALL_DEDUPED],
        "{tag}"
    );
}

pub(crate) fn second() {
    if !stats_enabled() {
        return;
    }
    let tick = LC_PERIODIC_SECS.fetch_add(1, Relaxed) + 1;
    if !tick.is_multiple_of(5) {
        return;
    }
    let frames = crate::frame::current().max(1);
    let mut c = [0u64; LC_COUNT];
    for i in 0..LC_COUNT {
        c[i] = LC_STATS[i].load(Relaxed);
    }
    log_stats("LARP_LIST_COALESCE_STATS periodic (5s)", &c, frames);
}

pub(crate) fn log_shutdown_summary() {
    if !stats_enabled() {
        return;
    }
    let frames = crate::frame::current().max(1);
    let mut c = [0u64; LC_COUNT];
    for i in 0..LC_COUNT {
        c[i] = LC_STATS[i].load(Relaxed);
    }
    log_stats("LARP_LIST_COALESCE_STATS shutdown summary", &c, frames);
}

// ----- Pure submission-level state machine for unit testing & verification -----

#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
enum SimInput {
    SyncRepeat,
    Prelude { has_fills: bool },
    List { disposition: ListDisposition, ops: Vec<DeferredBarrierOp>, ends_at_write: bool },
    Copyback { has_on_queue: bool },
    CardCheck { has_check: bool },
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
enum SimEmitted {
    CoalescedBarriers(Vec<CoalescedBatch>),
    PassThroughBarrierList(usize),
    Prelude { folded: Option<Vec<CoalescedBatch>> },
    WorkList(usize),
    Copyback { folded: Option<Vec<CoalescedBatch>> },
    CardCheck { folded: Option<Vec<CoalescedBatch>> },
}

#[cfg(test)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SimOutput {
    emitted: Vec<SimEmitted>,
    ends: Vec<usize>,
    empty_dropped: u64,
    barrier_lists_absorbed: u64,
    barrier_lists_emitted: u64,
    barrier_lists_merged: u64,
    prefix_folded: u64,
    barrier_calls_merged: u64,
    singleton_passthrough: u64,
    ecl_global_elided: u64,
}

#[cfg(test)]
fn simulate_submission(inputs: &[SimInput], mode: CoalesceMode, compute: bool) -> SimOutput {
    simulate_submission_with_prelude(inputs, mode, compute, false)
}

#[cfg(test)]
fn simulate_submission_with_prelude(
    inputs: &[SimInput],
    mode: CoalesceMode,
    compute: bool,
    has_prelude_sends: bool,
) -> SimOutput {
    let mut out = SimOutput::default();
    let mut pending = PendingSubmissionBarriers::new(compute);
    let active = mode != CoalesceMode::Off;
    let coalesce_barriers = mode.coalesces_barriers();
    let fast = mode.is_fast();
    let mut single_idx: Option<usize> = None;
    let mut head_pure_global_count: u64 = 0;

    let flush_pending = |pending: &mut PendingSubmissionBarriers,
                         single_idx: &mut Option<usize>,
                         head_pure_global_count: &mut u64,
                         out: &mut SimOutput,
                         at_ecl_end: bool| {
        if pending.is_empty() {
            return;
        }
        let at_post_split_start =
            !out.ends.is_empty() && out.emitted.len() == *out.ends.last().unwrap();
        let pure_global = fast && pending.is_pure_global_elidable();
        if pure_global && (at_ecl_end || at_post_split_start) {
            let absorbed = pending.absorbed_lists;
            out.barrier_lists_absorbed += absorbed;
            out.barrier_lists_merged += absorbed;
            out.ecl_global_elided += absorbed;
            pending.ops.clear();
            pending.absorbed_lists = 0;
            *single_idx = None;
            return;
        }
        if fast && pending.absorbed_lists == 1 && single_idx.is_some() {
            let orig = single_idx.take().unwrap();
            if pure_global && out.emitted.is_empty() {
                *head_pure_global_count = 1;
            }
            out.emitted.push(SimEmitted::PassThroughBarrierList(orig));
            out.singleton_passthrough += 1;
            pending.ops.clear();
            pending.absorbed_lists = 0;
            return;
        }
        *single_idx = None;
        let res = pending.coalesce();
        let absorbed = pending.absorbed_lists;
        if !res.batches.is_empty() {
            if pure_global && out.emitted.is_empty() {
                *head_pure_global_count = absorbed;
            }
            out.emitted.push(SimEmitted::CoalescedBarriers(res.batches));
            out.barrier_lists_emitted += 1;
            out.barrier_lists_merged += absorbed.saturating_sub(1);
        } else {
            out.barrier_lists_merged += absorbed;
        }
        out.barrier_lists_absorbed += absorbed;
        out.barrier_calls_merged += res.merged_calls;
        pending.ops.clear();
        pending.absorbed_lists = 0;
    };

    for (idx, item) in inputs.iter().enumerate() {
        match item {
            SimInput::SyncRepeat => {
                if coalesce_barriers {
                    single_idx = None;
                    pending.push_sync();
                } else {
                    let g = if compute {
                        crate::barriers::FULL.sanitize_for_compute()
                    } else {
                        crate::barriers::FULL
                    };
                    out.emitted.push(SimEmitted::CoalescedBarriers(vec![
                        CoalescedBatch::Enhanced {
                            globals: vec![g],
                            textures: Vec::new(),
                        },
                    ]));
                }
            }
            SimInput::Prelude { has_fills } => {
                if *has_fills {
                    if coalesce_barriers && !pending.is_empty() {
                        let at_post_split_start =
                            !out.ends.is_empty() && out.emitted.len() == *out.ends.last().unwrap();
                        if fast && at_post_split_start && pending.is_pure_global_elidable() {
                            let absorbed = pending.absorbed_lists;
                            out.barrier_lists_absorbed += absorbed;
                            out.barrier_lists_merged += absorbed;
                            out.ecl_global_elided += absorbed;
                            pending.ops.clear();
                            pending.absorbed_lists = 0;
                            single_idx = None;
                            out.emitted.push(SimEmitted::Prelude { folded: None });
                        } else {
                            let res = pending.coalesce();
                            let absorbed = pending.absorbed_lists;
                            out.emitted.push(SimEmitted::Prelude {
                                folded: Some(res.batches),
                            });
                            out.prefix_folded += 1;
                            out.barrier_lists_absorbed += absorbed;
                            out.barrier_lists_merged += absorbed;
                            out.barrier_calls_merged += res.merged_calls;
                            pending.ops.clear();
                            pending.absorbed_lists = 0;
                            single_idx = None;
                        }
                    } else {
                        out.emitted.push(SimEmitted::Prelude { folded: None });
                    }
                }
            }
            SimInput::List {
                disposition,
                ops,
                ends_at_write,
            } => {
                match *disposition {
                    ListDisposition::Empty if active => {
                        out.empty_dropped += 1;
                    }
                    ListDisposition::BarrierOnly if coalesce_barriers => {
                        if fast && pending.absorbed_lists == 0 {
                            single_idx = Some(idx);
                        } else {
                            single_idx = None;
                        }
                        pending.absorb_ops(ops);
                    }
                    _ => {
                        flush_pending(&mut pending, &mut single_idx, &mut head_pure_global_count, &mut out, false);
                        out.emitted.push(SimEmitted::WorkList(idx));
                    }
                }
                if *ends_at_write {
                    flush_pending(&mut pending, &mut single_idx, &mut head_pure_global_count, &mut out, true);
                    out.ends.push(out.emitted.len());
                }
            }
            SimInput::Copyback { has_on_queue } => {
                if *has_on_queue {
                    if coalesce_barriers && !pending.is_empty() {
                        let res = pending.coalesce();
                        let absorbed = pending.absorbed_lists;
                        out.emitted.push(SimEmitted::Copyback {
                            folded: Some(res.batches),
                        });
                        out.prefix_folded += 1;
                        out.barrier_lists_absorbed += absorbed;
                        out.barrier_lists_merged += absorbed;
                        out.barrier_calls_merged += res.merged_calls;
                        pending.ops.clear();
                        pending.absorbed_lists = 0;
                        single_idx = None;
                    } else {
                        out.emitted.push(SimEmitted::Copyback { folded: None });
                    }
                }
            }
            SimInput::CardCheck { has_check } => {
                if *has_check {
                    if coalesce_barriers && !pending.is_empty() {
                        let res = pending.coalesce();
                        let absorbed = pending.absorbed_lists;
                        out.emitted.push(SimEmitted::CardCheck {
                            folded: Some(res.batches),
                        });
                        out.prefix_folded += 1;
                        out.barrier_lists_absorbed += absorbed;
                        out.barrier_lists_merged += absorbed;
                        out.barrier_calls_merged += res.merged_calls;
                        pending.ops.clear();
                        pending.absorbed_lists = 0;
                        single_idx = None;
                    } else {
                        out.emitted.push(SimEmitted::CardCheck { folded: None });
                    }
                }
            }
        }
    }
    flush_pending(&mut pending, &mut single_idx, &mut head_pure_global_count, &mut out, true);
    if fast && head_pure_global_count > 0 && !has_prelude_sends && !out.emitted.is_empty() {
        out.emitted.remove(0);
        for end in &mut out.ends {
            *end = end.saturating_sub(1);
        }
        out.ecl_global_elided += head_pure_global_count;
    }
    out.ends.retain(|&end| end < out.emitted.len());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::barriers::{
        ACCESS_COPY_DEST, ACCESS_COPY_SOURCE, ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS,
        FULL, SYNC_COPY, WHOLE,
    };

    const SYNC_COMPUTE: u32 = 0x80;
    const SYNC_PIXEL: u32 = 0x10;
    const SYNC_VERTEX: u32 = 0x8;

    fn tex(ptr: usize, sync: [u32; 2], access: [u32; 2], layout: [u32; 2]) -> Texture {
        Texture {
            sync,
            access,
            layout,
            resource: ptr as *mut core::ffi::c_void,
            sub: WHOLE,
            flags: 0,
        }
    }

    #[test]
    fn parse_mode_default_off_and_variants() {
        assert_eq!(parse_coalesce_mode(None), CoalesceMode::Off);
        assert_eq!(parse_coalesce_mode(Some("")), CoalesceMode::Off);
        assert_eq!(parse_coalesce_mode(Some("0")), CoalesceMode::Off);
        assert_eq!(parse_coalesce_mode(Some("off")), CoalesceMode::Off);
        assert_eq!(parse_coalesce_mode(Some("empty")), CoalesceMode::EmptyOnly);
        assert_eq!(parse_coalesce_mode(Some("EMPTY")), CoalesceMode::EmptyOnly);
        assert_eq!(parse_coalesce_mode(Some("1")), CoalesceMode::All);
        assert_eq!(parse_coalesce_mode(Some("barriers")), CoalesceMode::All);
        assert_eq!(parse_coalesce_mode(Some("all")), CoalesceMode::All);
        assert_eq!(parse_coalesce_mode(Some("invalid")), CoalesceMode::Off);
    }

    #[test]
    fn global_subsumption_and_same_sync_merge() {
        let cs_uav_to_srv = Global {
            sync: [SYNC_COMPUTE, SYNC_COMPUTE],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let cs_uav_to_uav = Global {
            sync: [SYNC_COMPUTE, SYNC_COMPUTE],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
        };
        // FULL subsumes narrower global barrier.
        assert!(global_subsumes(FULL, cs_uav_to_srv));
        assert!(!global_subsumes(cs_uav_to_srv, FULL));

        // Same-sync globals merge cleanly into one global entry with unioned accesses.
        let ops = vec![
            DeferredBarrierOp::Enhanced {
                globals: vec![cs_uav_to_srv],
                textures: vec![],
            },
            DeferredBarrierOp::Enhanced {
                globals: vec![cs_uav_to_uav],
                textures: vec![],
            },
        ];
        let res = coalesce_barrier_ops(&ops, false);
        assert_eq!(res.raw_calls, 2);
        assert_eq!(res.emitted_calls, 1);
        assert_eq!(res.merged_calls, 1);
        assert_eq!(
            res.batches,
            vec![CoalescedBatch::Enhanced {
                globals: vec![Global {
                    sync: [SYNC_COMPUTE, SYNC_COMPUTE],
                    access: [
                        ACCESS_UNORDERED_ACCESS,
                        ACCESS_SHADER_RESOURCE | ACCESS_UNORDERED_ACCESS,
                    ],
                }],
                textures: vec![],
            }]
        );
    }

    #[test]
    fn distinct_sync_globals_pack_into_one_call_without_false_widening() {
        let g1 = Global {
            sync: [SYNC_COMPUTE, SYNC_PIXEL],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let g2 = Global {
            sync: [SYNC_COPY, SYNC_VERTEX],
            access: [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE],
        };
        let ops = vec![
            DeferredBarrierOp::Enhanced {
                globals: vec![g1],
                textures: vec![],
            },
            DeferredBarrierOp::Enhanced {
                globals: vec![g2],
                textures: vec![],
            },
        ];
        let res = coalesce_barrier_ops(&ops, false);
        assert_eq!(res.emitted_calls, 1);
        assert_eq!(res.merged_calls, 1);
        match &res.batches[0] {
            CoalescedBatch::Enhanced { globals, textures } => {
                assert_eq!(globals.as_slice(), &[g1, g2]);
                assert!(textures.is_empty());
            }
            _ => panic!("expected Enhanced batch"),
        }
    }

    #[test]
    fn full_barrier_subsumes_earlier_and_later_globals_across_lists() {
        let narrower = Global {
            sync: [SYNC_COMPUTE, SYNC_PIXEL],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let ops = vec![
            DeferredBarrierOp::Enhanced {
                globals: vec![narrower],
                textures: vec![],
            },
            DeferredBarrierOp::Enhanced {
                globals: vec![FULL],
                textures: vec![],
            },
            DeferredBarrierOp::Enhanced {
                globals: vec![narrower],
                textures: vec![],
            },
            DeferredBarrierOp::Enhanced {
                globals: vec![FULL],
                textures: vec![],
            },
        ];
        let res = coalesce_barrier_ops(&ops, false);
        assert_eq!(res.raw_calls, 4);
        assert_eq!(res.emitted_calls, 1);
        assert_eq!(res.merged_calls, 3);
        assert_eq!(
            res.batches,
            vec![CoalescedBatch::Enhanced {
                globals: vec![FULL],
                textures: vec![],
            }]
        );
    }

    #[test]
    fn texture_barriers_disjoint_merge_same_resource_splits_ordering() {
        let t_a1 = tex(0x1000, [SYNC_ALL, SYNC_ALL], [ACCESS_COMMON, ACCESS_COMMON], [2, 3]);
        let t_b1 = tex(0x2000, [SYNC_ALL, SYNC_ALL], [ACCESS_COMMON, ACCESS_COMMON], [1, 4]);
        let t_a2 = tex(0x1000, [SYNC_ALL, SYNC_ALL], [ACCESS_COMMON, ACCESS_COMMON], [3, 5]);
        let ops = vec![
            DeferredBarrierOp::Enhanced {
                globals: vec![],
                textures: vec![t_a1],
            },
            DeferredBarrierOp::Enhanced {
                globals: vec![],
                textures: vec![t_b1],
            },
            DeferredBarrierOp::Enhanced {
                globals: vec![],
                textures: vec![t_a2],
            },
        ];
        let res = coalesce_barrier_ops(&ops, false);
        assert_eq!(res.raw_calls, 3);
        assert_eq!(res.emitted_calls, 2);
        assert_eq!(res.merged_calls, 1);
        assert_eq!(
            res.batches,
            vec![
                CoalescedBatch::Enhanced {
                    globals: vec![],
                    textures: vec![t_a1, t_b1],
                },
                CoalescedBatch::Enhanced {
                    globals: vec![],
                    textures: vec![t_a2],
                },
            ]
        );
    }

    #[test]
    fn split_and_unsynced_layout_barriers_preserve_strict_ordering() {
        let split_g = Global {
            sync: [SYNC_SPLIT, SYNC_ALL],
            access: [ACCESS_COMMON, ACCESS_COMMON],
        };
        let normal_g = Global {
            sync: [SYNC_COMPUTE, SYNC_COMPUTE],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let res = coalesce_barrier_ops(
            &[
                DeferredBarrierOp::Enhanced {
                    globals: vec![normal_g],
                    textures: vec![],
                },
                DeferredBarrierOp::Enhanced {
                    globals: vec![split_g],
                    textures: vec![],
                },
                DeferredBarrierOp::Enhanced {
                    globals: vec![normal_g],
                    textures: vec![],
                },
            ],
            false,
        );
        assert_eq!(res.emitted_calls, 3);
        assert_eq!(res.merged_calls, 0);

        // Unsynced layout transition (SyncAfter == NONE) must flush before next synced barrier.
        let unsynced_after = tex(
            0x3000,
            [SYNC_COPY, SYNC_NONE],
            [ACCESS_COPY_DEST, ACCESS_NO_ACCESS],
            [8, 0],
        );
        let res2 = coalesce_barrier_ops(
            &[
                DeferredBarrierOp::Enhanced {
                    globals: vec![],
                    textures: vec![unsynced_after],
                },
                DeferredBarrierOp::Enhanced {
                    globals: vec![normal_g],
                    textures: vec![],
                },
            ],
            false,
        );
        assert_eq!(res2.emitted_calls, 2);
        assert_eq!(res2.merged_calls, 0);

        // Synced barrier before unsynced layout transition (SyncBefore == NONE) also splits.
        let unsynced_before = tex(
            0x4000,
            [SYNC_NONE, SYNC_COPY],
            [ACCESS_NO_ACCESS, ACCESS_COPY_SOURCE],
            [0, 9],
        );
        let res3 = coalesce_barrier_ops(
            &[
                DeferredBarrierOp::Enhanced {
                    globals: vec![normal_g],
                    textures: vec![],
                },
                DeferredBarrierOp::Enhanced {
                    globals: vec![],
                    textures: vec![unsynced_before],
                },
            ],
            false,
        );
        assert_eq!(res3.emitted_calls, 2);
        assert_eq!(res3.merged_calls, 0);
    }

    #[test]
    fn consecutive_legacy_null_uav_deduplicates_without_crossing_enhanced() {
        let res = coalesce_barrier_ops(
            &[
                DeferredBarrierOp::LegacyNullUav,
                DeferredBarrierOp::LegacyNullUav,
                DeferredBarrierOp::Enhanced {
                    globals: vec![FULL],
                    textures: vec![],
                },
                DeferredBarrierOp::LegacyNullUav,
                DeferredBarrierOp::LegacyNullUav,
            ],
            false,
        );
        assert_eq!(res.raw_calls, 5);
        assert_eq!(res.emitted_calls, 3);
        assert_eq!(res.merged_calls, 2);
        assert_eq!(
            res.batches,
            vec![
                CoalescedBatch::LegacyNullUav,
                CoalescedBatch::Enhanced {
                    globals: vec![FULL],
                    textures: vec![],
                },
                CoalescedBatch::LegacyNullUav,
            ]
        );
    }

    #[test]
    fn submission_drops_empty_lists_and_collapses_trailing_end_at_write_split() {
        // Classic `end_at_write` pattern: work list ends at write, followed by empty fresh list.
        let inputs = vec![
            SimInput::List {
                disposition: ListDisposition::Work,
                ops: vec![],
                ends_at_write: true,
            },
            SimInput::List {
                disposition: ListDisposition::Empty,
                ops: vec![],
                ends_at_write: false,
            },
        ];

        // Baseline (Off): keeps empty list AND keeps the extra `ends` split at 1!
        let off = simulate_submission(&inputs, CoalesceMode::Off, false);
        assert_eq!(off.emitted.len(), 2);
        assert_eq!(off.ends, vec![1]);

        // EmptyOnly: drops empty trailing list AND eliminates the redundant `ends` split!
        let empty_only = simulate_submission(&inputs, CoalesceMode::EmptyOnly, false);
        assert_eq!(empty_only.emitted, vec![SimEmitted::WorkList(0)]);
        assert!(empty_only.ends.is_empty());
        assert_eq!(empty_only.empty_dropped, 1);
    }

    #[test]
    fn submission_coalesces_consecutive_barrier_lists_never_across_work() {
        let g_cs = Global {
            sync: [SYNC_COMPUTE, SYNC_PIXEL],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let t_a = tex(0x5000, [SYNC_ALL, SYNC_ALL], [ACCESS_COMMON, ACCESS_COMMON], [2, 5]);
        let inputs = vec![
            SimInput::List {
                disposition: ListDisposition::Work,
                ops: vec![],
                ends_at_write: false,
            },
            SimInput::List {
                disposition: ListDisposition::BarrierOnly,
                ops: vec![DeferredBarrierOp::Enhanced {
                    globals: vec![g_cs],
                    textures: vec![],
                }],
                ends_at_write: false,
            },
            SimInput::List {
                disposition: ListDisposition::Empty,
                ops: vec![],
                ends_at_write: false,
            },
            SimInput::SyncRepeat,
            SimInput::List {
                disposition: ListDisposition::BarrierOnly,
                ops: vec![DeferredBarrierOp::Enhanced {
                    globals: vec![],
                    textures: vec![t_a],
                }],
                ends_at_write: false,
            },
            SimInput::List {
                disposition: ListDisposition::Work,
                ops: vec![],
                ends_at_write: false,
            },
            SimInput::List {
                disposition: ListDisposition::BarrierOnly,
                ops: vec![DeferredBarrierOp::Enhanced {
                    globals: vec![g_cs],
                    textures: vec![],
                }],
                ends_at_write: false,
            },
        ];

        let res = simulate_submission(&inputs, CoalesceMode::All, false);
        // 7 raw inputs -> Work(0), 1 CoalescedBarriers(FULL + t_a), Work(5), 1 CoalescedBarriers(g_cs) = 4 lists!
        assert_eq!(res.emitted.len(), 4);
        assert_eq!(res.empty_dropped, 1);
        assert_eq!(res.barrier_lists_absorbed, 4);
        assert_eq!(res.barrier_lists_emitted, 2);
        assert_eq!(res.barrier_lists_merged, 2);
        assert_eq!(res.barrier_calls_merged, 2);
        assert_eq!(res.emitted[0], SimEmitted::WorkList(0));
        assert_eq!(
            res.emitted[1],
            SimEmitted::CoalescedBarriers(vec![CoalescedBatch::Enhanced {
                globals: vec![FULL],
                textures: vec![t_a],
            }])
        );
        assert_eq!(res.emitted[2], SimEmitted::WorkList(5));
        assert_eq!(
            res.emitted[3],
            SimEmitted::CoalescedBarriers(vec![CoalescedBatch::Enhanced {
                globals: vec![g_cs],
                textures: vec![],
            }])
        );
    }

    #[test]
    fn submission_folds_barriers_into_prelude_copyback_and_card_check() {
        let g = Global {
            sync: [SYNC_COMPUTE, SYNC_COMPUTE],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        // Case 1: BarrierOnly + SyncRepeat before Prelude -> folded into Prelude!
        // Plus trailing BarrierOnly before Copyback -> folded into Copyback!
        let inputs = vec![
            SimInput::List {
                disposition: ListDisposition::BarrierOnly,
                ops: vec![DeferredBarrierOp::Enhanced {
                    globals: vec![g],
                    textures: vec![],
                }],
                ends_at_write: false,
            },
            SimInput::SyncRepeat,
            SimInput::Prelude { has_fills: true },
            SimInput::List {
                disposition: ListDisposition::Work,
                ops: vec![],
                ends_at_write: false,
            },
            SimInput::List {
                disposition: ListDisposition::BarrierOnly,
                ops: vec![DeferredBarrierOp::Enhanced {
                    globals: vec![g],
                    textures: vec![],
                }],
                ends_at_write: false,
            },
            SimInput::Copyback { has_on_queue: true },
            SimInput::CardCheck { has_check: true },
        ];
        let res = simulate_submission(&inputs, CoalesceMode::All, false);
        assert_eq!(res.emitted.len(), 4); // Prelude, Work, Copyback, CardCheck (0 standalone barrier lists!)
        assert_eq!(res.barrier_lists_emitted, 0);
        assert_eq!(res.prefix_folded, 2);
        assert_eq!(res.barrier_lists_merged, 3);
        assert_eq!(
            res.emitted[0],
            SimEmitted::Prelude {
                folded: Some(vec![CoalescedBatch::Enhanced {
                    globals: vec![FULL],
                    textures: vec![],
                }]),
            }
        );
        assert_eq!(
            res.emitted[2],
            SimEmitted::Copyback {
                folded: Some(vec![CoalescedBatch::Enhanced {
                    globals: vec![g],
                    textures: vec![],
                }]),
            }
        );
        assert_eq!(res.emitted[3], SimEmitted::CardCheck { folded: None });

        // Case 2: No Copyback, trailing BarrierOnly folds into CardCheck!
        let inputs2 = vec![
            SimInput::List {
                disposition: ListDisposition::Work,
                ops: vec![],
                ends_at_write: false,
            },
            SimInput::List {
                disposition: ListDisposition::BarrierOnly,
                ops: vec![DeferredBarrierOp::Enhanced {
                    globals: vec![g],
                    textures: vec![],
                }],
                ends_at_write: false,
            },
            SimInput::Copyback { has_on_queue: false },
            SimInput::CardCheck { has_check: true },
        ];
        let res2 = simulate_submission(&inputs2, CoalesceMode::All, false);
        assert_eq!(res2.emitted.len(), 2); // Work, CardCheck (folded!)
        assert_eq!(res2.barrier_lists_emitted, 0);
        assert_eq!(res2.prefix_folded, 1);
        assert_eq!(
            res2.emitted[1],
            SimEmitted::CardCheck {
                folded: Some(vec![CoalescedBatch::Enhanced {
                    globals: vec![g],
                    textures: vec![],
                }]),
            }
        );
    }

    #[test]
    fn classify_list_flags_preserves_work_queries_writes_barriers_and_stamps() {
        // Truly empty list -> Empty under EmptyOnly, All, and Fast.
        assert_eq!(
            classify_list_flags(CoalesceMode::EmptyOnly, false, false, false, false, false, false, false, false),
            ListDisposition::Empty
        );
        assert_eq!(
            classify_list_flags(CoalesceMode::All, false, false, false, false, false, false, false, false),
            ListDisposition::Empty
        );
        assert_eq!(
            classify_list_flags(CoalesceMode::Fast, false, false, false, false, false, false, false, false),
            ListDisposition::Empty
        );
        // List with non-barrier GPU work (draws/dispatches/copies/queries/WriteBufferImmediate) -> Work.
        assert_eq!(
            classify_list_flags(CoalesceMode::All, true, false, false, false, false, false, false, false),
            ListDisposition::Work
        );
        // List with opaque legacy barrier -> Work (never dropped or deferred).
        assert_eq!(
            classify_list_flags(CoalesceMode::All, false, true, false, false, false, false, true, false),
            ListDisposition::Work
        );
        // List with profiling/timing stamps -> Work (never dropped).
        assert_eq!(
            classify_list_flags(CoalesceMode::All, false, false, true, false, false, false, false, false),
            ListDisposition::Work
        );
        // List with owned away texture -> Work.
        assert_eq!(
            classify_list_flags(CoalesceMode::All, false, false, false, true, false, false, false, false),
            ListDisposition::Work
        );
        // List with deferred barriers: BarrierOnly under All/Fast, preserved as Work under EmptyOnly.
        assert_eq!(
            classify_list_flags(CoalesceMode::All, false, false, false, false, false, true, true, true),
            ListDisposition::BarrierOnly
        );
        assert_eq!(
            classify_list_flags(CoalesceMode::Fast, false, false, false, false, false, true, true, true),
            ListDisposition::BarrierOnly
        );
        assert_eq!(
            classify_list_flags(CoalesceMode::EmptyOnly, false, false, false, false, false, false, true, false),
            ListDisposition::Work
        );
        // Defensive: has_barrier=true without deferred_barriers -> Work (never dropped!).
        assert_eq!(
            classify_list_flags(CoalesceMode::All, false, false, false, false, false, false, true, false),
            ListDisposition::Work
        );
    }

    #[test]
    fn submission_flushes_barriers_before_end_at_write_fence() {
        let g = Global {
            sync: [SYNC_COMPUTE, SYNC_COMPUTE],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let inputs = vec![
            SimInput::List {
                disposition: ListDisposition::BarrierOnly,
                ops: vec![DeferredBarrierOp::Enhanced {
                    globals: vec![g],
                    textures: vec![],
                }],
                ends_at_write: true,
            },
            SimInput::List {
                disposition: ListDisposition::Work,
                ops: vec![],
                ends_at_write: false,
            },
        ];
        let res = simulate_submission(&inputs, CoalesceMode::All, false);
        assert_eq!(res.emitted.len(), 2);
        assert_eq!(res.ends, vec![1]);
        assert!(matches!(res.emitted[0], SimEmitted::CoalescedBarriers(_)));
        assert_eq!(res.emitted[1], SimEmitted::WorkList(1));
    }
    #[test]
    fn l5_parse_fast_mode_and_meta_switch_precedence() {
        assert_eq!(parse_coalesce_mode(Some("fast")), CoalesceMode::Fast);
        assert_eq!(parse_coalesce_mode(Some("FAST")), CoalesceMode::Fast);
        assert_eq!(parse_coalesce_mode(Some("passthrough")), CoalesceMode::Fast);
        assert_eq!(parse_coalesce_mode(Some("pass_through")), CoalesceMode::Fast);

        // Meta switch off -> defaults off
        assert_eq!(resolve_coalesce_mode(None, false), CoalesceMode::Off);
        assert!(!parse_meta_override(None, false));

        // Meta switch on -> enables Fast + L5.2 + L5.3 unless explicitly overridden
        assert_eq!(resolve_coalesce_mode(None, true), CoalesceMode::Fast);
        assert_eq!(resolve_coalesce_mode(Some("0"), true), CoalesceMode::Off);
        assert_eq!(resolve_coalesce_mode(Some("empty"), true), CoalesceMode::EmptyOnly);
        assert_eq!(resolve_coalesce_mode(Some("all"), true), CoalesceMode::All);

        assert!(parse_meta_override(None, true));
        assert!(!parse_meta_override(Some("0"), true));
        assert!(!parse_meta_override(Some("off"), true));
        assert!(parse_meta_override(Some("1"), false));
        assert!(parse_meta_override(Some("on"), false));
    }

    #[test]
    fn l5_fast_mode_passes_singleton_barrier_lists_through_without_submit_rerecord() {
        // B0 (tex layout) -> W0 -> Empty -> B1 (tex layout) -> W1
        let t1 = tex(
            0x1000,
            [SYNC_COMPUTE, SYNC_PIXEL],
            [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            [3, 1],
        );
        let t2 = tex(
            0x2000,
            [SYNC_COMPUTE, SYNC_PIXEL],
            [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            [3, 1],
        );
        let inputs = vec![
            SimInput::List {
                disposition: ListDisposition::BarrierOnly,
                ops: vec![DeferredBarrierOp::Enhanced {
                    globals: vec![],
                    textures: vec![t1],
                }],
                ends_at_write: false,
            },
            SimInput::List {
                disposition: ListDisposition::Work,
                ops: vec![],
                ends_at_write: false,
            },
            SimInput::List {
                disposition: ListDisposition::Empty,
                ops: vec![],
                ends_at_write: false,
            },
            SimInput::List {
                disposition: ListDisposition::BarrierOnly,
                ops: vec![DeferredBarrierOp::Enhanced {
                    globals: vec![],
                    textures: vec![t2],
                }],
                ends_at_write: false,
            },
            SimInput::List {
                disposition: ListDisposition::Work,
                ops: vec![],
                ends_at_write: false,
            },
        ];

        let out = simulate_submission(&inputs, CoalesceMode::Fast, false);
        assert_eq!(out.empty_dropped, 1);
        assert_eq!(out.singleton_passthrough, 2);
        // Zero submit-thread coalesced barrier lists built!
        assert_eq!(out.barrier_lists_emitted, 0);
        assert_eq!(
            out.emitted,
            vec![
                SimEmitted::PassThroughBarrierList(0),
                SimEmitted::WorkList(1),
                SimEmitted::PassThroughBarrierList(3),
                SimEmitted::WorkList(4),
            ]
        );
    }

    #[test]
    fn l5_fast_mode_merges_multi_barrier_runs_and_folds_singletons_into_layers() {
        let t1 = tex(
            0x1000,
            [SYNC_COMPUTE, SYNC_PIXEL],
            [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            [3, 1],
        );
        let t2 = tex(
            0x2000,
            [SYNC_COMPUTE, SYNC_PIXEL],
            [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            [3, 1],
        );
        let t3 = tex(
            0x3000,
            [SYNC_COMPUTE, SYNC_PIXEL],
            [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            [3, 1],
        );
        let inputs = vec![
            // 2 adjacent barrier lists -> merged into 1 CoalescedBarriers
            SimInput::List {
                disposition: ListDisposition::BarrierOnly,
                ops: vec![DeferredBarrierOp::Enhanced {
                    globals: vec![],
                    textures: vec![t1],
                }],
                ends_at_write: false,
            },
            SimInput::List {
                disposition: ListDisposition::BarrierOnly,
                ops: vec![DeferredBarrierOp::Enhanced {
                    globals: vec![],
                    textures: vec![t2],
                }],
                ends_at_write: false,
            },
            SimInput::List {
                disposition: ListDisposition::Work,
                ops: vec![],
                ends_at_write: false,
            },
            // Singleton barrier list right before Copyback -> folded into Copyback (0 extra list!)
            SimInput::List {
                disposition: ListDisposition::BarrierOnly,
                ops: vec![DeferredBarrierOp::Enhanced {
                    globals: vec![],
                    textures: vec![t3],
                }],
                ends_at_write: false,
            },
            SimInput::Copyback { has_on_queue: true },
        ];

        let out = simulate_submission(&inputs, CoalesceMode::Fast, false);
        assert_eq!(out.singleton_passthrough, 0);
        assert_eq!(out.barrier_lists_emitted, 1);
        assert_eq!(out.prefix_folded, 1);
        assert_eq!(out.emitted.len(), 3);
        assert!(matches!(out.emitted[0], SimEmitted::CoalescedBarriers(_)));
        assert_eq!(out.emitted[1], SimEmitted::WorkList(2));
        assert!(matches!(
            out.emitted[2],
            SimEmitted::Copyback { folded: Some(_) }
        ));
    }

    #[test]
    fn l5_fast_mode_elides_pure_global_barriers_at_ecl_boundaries_only() {
        let g = Global {
            sync: [SYNC_COMPUTE, SYNC_PIXEL],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let inputs = vec![
            // 0: Group 0 head pure-global -> elided when no prelude_sends
            SimInput::List {
                disposition: ListDisposition::BarrierOnly,
                ops: vec![DeferredBarrierOp::Enhanced {
                    globals: vec![FULL],
                    textures: vec![],
                }],
                ends_at_write: false,
            },
            // 1: Work0
            SimInput::List {
                disposition: ListDisposition::Work,
                ops: vec![],
                ends_at_write: false,
            },
            // 2: Mid-group pure-global between Work0 and Work1 -> MUST BE KEPT (passed through!)
            SimInput::List {
                disposition: ListDisposition::BarrierOnly,
                ops: vec![DeferredBarrierOp::Enhanced {
                    globals: vec![g],
                    textures: vec![],
                }],
                ends_at_write: false,
            },
            // 3: Work1
            SimInput::List {
                disposition: ListDisposition::Work,
                ops: vec![],
                ends_at_write: false,
            },
            // 4: Pure-global at ends_at_write -> ELIDED (ECL group end)
            SimInput::List {
                disposition: ListDisposition::BarrierOnly,
                ops: vec![DeferredBarrierOp::LegacyNullUav],
                ends_at_write: true,
            },
            // 5: Pure-global at post-split group start -> ELIDED
            SimInput::SyncRepeat,
            // 6: Work2
            SimInput::List {
                disposition: ListDisposition::Work,
                ops: vec![],
                ends_at_write: false,
            },
            // 7: Pure-global at submission tail -> ELIDED
            SimInput::List {
                disposition: ListDisposition::BarrierOnly,
                ops: vec![DeferredBarrierOp::Enhanced {
                    globals: vec![g],
                    textures: vec![],
                }],
                ends_at_write: false,
            },
        ];

        // Without prelude_sends: all 4 ECL-edge pure-globals elided, mid-group kept as passthrough!
        let out = simulate_submission_with_prelude(&inputs, CoalesceMode::Fast, false, false);
        assert_eq!(out.ecl_global_elided, 4);
        assert_eq!(out.singleton_passthrough, 2); // idx 0 (later removed) + idx 2 (kept)
        assert_eq!(out.barrier_lists_emitted, 0);
        assert_eq!(
            out.emitted,
            vec![
                SimEmitted::WorkList(1),
                SimEmitted::PassThroughBarrierList(2),
                SimEmitted::WorkList(3),
                SimEmitted::WorkList(6),
            ]
        );
        assert_eq!(out.ends, vec![3]);

        // With prelude_sends present: group 0 head MUST NOT be elided!
        let out_pre = simulate_submission_with_prelude(&inputs, CoalesceMode::Fast, false, true);
        assert_eq!(out_pre.ecl_global_elided, 3);
        assert_eq!(
            out_pre.emitted,
            vec![
                SimEmitted::PassThroughBarrierList(0),
                SimEmitted::WorkList(1),
                SimEmitted::PassThroughBarrierList(2),
                SimEmitted::WorkList(3),
                SimEmitted::WorkList(6),
            ]
        );
        assert_eq!(out_pre.ends, vec![4]);
    }

    #[test]
    fn l5_fast_mode_never_elides_texture_transitions_or_split_barriers_at_ecl_edges() {
        let t = tex(
            0x4000,
            [SYNC_COMPUTE, SYNC_PIXEL],
            [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            [3, 1],
        );
        let split_g = Global {
            sync: [SYNC_COMPUTE, SYNC_SPLIT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_NO_ACCESS],
        };
        assert!(!ops_are_pure_global_elidable(&[]));
        assert!(!ops_are_pure_global_elidable(&[DeferredBarrierOp::Enhanced {
            globals: vec![],
            textures: vec![t],
        }]));
        assert!(!ops_are_pure_global_elidable(&[DeferredBarrierOp::Enhanced {
            globals: vec![split_g],
            textures: vec![],
        }]));
        assert!(ops_are_pure_global_elidable(&[
            DeferredBarrierOp::LegacyNullUav,
            DeferredBarrierOp::Enhanced {
                globals: vec![FULL],
                textures: vec![],
            },
        ]));

        let inputs = vec![
            // Texture transition at head -> MUST STAY
            SimInput::List {
                disposition: ListDisposition::BarrierOnly,
                ops: vec![DeferredBarrierOp::Enhanced {
                    globals: vec![],
                    textures: vec![t],
                }],
                ends_at_write: false,
            },
            SimInput::List {
                disposition: ListDisposition::Work,
                ops: vec![],
                ends_at_write: false,
            },
            // Split global at tail -> MUST STAY
            SimInput::List {
                disposition: ListDisposition::BarrierOnly,
                ops: vec![DeferredBarrierOp::Enhanced {
                    globals: vec![split_g],
                    textures: vec![],
                }],
                ends_at_write: false,
            },
        ];
        let out = simulate_submission_with_prelude(&inputs, CoalesceMode::Fast, false, false);
        assert_eq!(out.ecl_global_elided, 0);
        assert_eq!(
            out.emitted,
            vec![
                SimEmitted::PassThroughBarrierList(0),
                SimEmitted::WorkList(1),
                SimEmitted::PassThroughBarrierList(2),
            ]
        );
    }

    #[test]
    fn l5_elide_layer_start_uav_drains_soundness_matrix() {
        // Flag OFF -> never elide any site
        assert!(!should_elide_layer_start_uav(
            false,
            LayerStartDrainSite::ReadbackUp
        ));
        assert!(!should_elide_layer_start_uav(
            false,
            LayerStartDrainSite::CardCompare { compare_split: true }
        ));
        assert!(!should_elide_layer_start_uav(
            false,
            LayerStartDrainSite::Prelude {
                work_in_current_ecl_group: false
            }
        ));

        // Flag ON:
        assert!(should_elide_layer_start_uav(
            true,
            LayerStartDrainSite::ReadbackUp
        ));
        assert!(should_elide_layer_start_uav(
            true,
            LayerStartDrainSite::CardCompare { compare_split: true }
        ));
        // Without compare split, card.check shares ECL with title lists -> MUST KEEP drain!
        assert!(!should_elide_layer_start_uav(
            true,
            LayerStartDrainSite::CardCompare {
                compare_split: false
            }
        ));
        // Prelude at ECL group start -> elide; after title work in same ECL -> MUST KEEP!
        assert!(should_elide_layer_start_uav(
            true,
            LayerStartDrainSite::Prelude {
                work_in_current_ecl_group: false
            }
        ));
        assert!(!should_elide_layer_start_uav(
            true,
            LayerStartDrainSite::Prelude {
                work_in_current_ecl_group: true
            }
        ));
    }

    #[test]
    fn l5_dedup_globals_in_place_collapses_duplicates_subsumes_and_preserves_splits() {
        let g_cs_ps = Global {
            sync: [SYNC_COMPUTE, SYNC_PIXEL],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let g_cs_vs = Global {
            sync: [SYNC_COMPUTE, SYNC_VERTEX],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let g_split = Global {
            sync: [SYNC_COMPUTE, SYNC_SPLIT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_NO_ACCESS],
        };

        // 5 identical buffer-to-global barriers collapse to 1
        let mut dup = vec![g_cs_ps; 5];
        assert_eq!(dedup_globals_in_place(&mut dup, false), 4);
        assert_eq!(dup, vec![g_cs_ps]);

        // Distinct non-subsuming syncs stay separate without false widening
        let mut distinct = vec![g_cs_ps, g_cs_vs, g_cs_ps];
        assert_eq!(dedup_globals_in_place(&mut distinct, false), 1);
        assert_eq!(distinct, vec![g_cs_ps, g_cs_vs]);

        // FULL subsumes narrower earlier & later non-split globals, but NEVER subsumes SYNC_SPLIT
        let mut with_full = vec![g_cs_ps, g_split, FULL, g_cs_vs];
        assert_eq!(dedup_globals_in_place(&mut with_full, false), 2);
        assert_eq!(with_full, vec![g_split, FULL]);

        // Same-sync access merge: COPY_DEST + COPY_SOURCE on same sync merges cleanly
        let g_copy_a = Global {
            sync: [SYNC_COPY, SYNC_COMPUTE],
            access: [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE],
        };
        let g_copy_b = Global {
            sync: [SYNC_COPY, SYNC_COMPUTE],
            access: [ACCESS_COPY_SOURCE, ACCESS_UNORDERED_ACCESS],
        };
        let mut same_sync = vec![g_copy_a, g_copy_b];
        assert_eq!(dedup_globals_in_place(&mut same_sync, false), 1);
        assert_eq!(same_sync.len(), 1);
        assert_eq!(
            same_sync[0].access,
            [
                ACCESS_COPY_DEST | ACCESS_COPY_SOURCE,
                ACCESS_SHADER_RESOURCE | ACCESS_UNORDERED_ACCESS
            ]
        );
    }

    #[test]
    fn l5_noop_texture_barrier_predicate_is_strict() {
        let noop = tex(
            0x5000,
            [SYNC_NONE, SYNC_NONE],
            [ACCESS_NO_ACCESS, ACCESS_NO_ACCESS],
            [1, 1],
        );
        assert!(is_noop_texture_barrier(&noop));

        // Layout change -> NOT a no-op
        let mut layout_chg = noop;
        layout_chg.layout = [1, 3];
        assert!(!is_noop_texture_barrier(&layout_chg));

        // Non-NONE sync before or after -> NOT a no-op
        let mut sync_b = noop;
        sync_b.sync = [SYNC_COMPUTE, SYNC_NONE];
        assert!(!is_noop_texture_barrier(&sync_b));
        let mut sync_a = noop;
        sync_a.sync = [SYNC_NONE, SYNC_PIXEL];
        assert!(!is_noop_texture_barrier(&sync_a));

        // DISCARD flag -> NOT a no-op
        let mut discard = noop;
        discard.flags = 1;
        assert!(!is_noop_texture_barrier(&discard));
    }

    #[test]
    fn l4_lead_sync_list_forces_work_disposition_across_all_coalesce_modes() {
        // F1 regression pin: a promoted compute->DIRECT list carrying an owed L4 lead_sync
        // from bubbles::swap_untouched MUST ALWAYS classify as Work (never Empty or BarrierOnly),
        // across EmptyOnly, All, and Fast coalescing modes, so Host::submit registers Slot::Lead
        // and settle_syncs pays the owed FULL barrier when preceded by work in the same ECL.
        for mode in [CoalesceMode::EmptyOnly, CoalesceMode::All, CoalesceMode::Fast] {
            // Promoted empty list with lead_sync=true -> Work (NEVER dropped as Empty).
            assert_eq!(
                classify_list_flags(mode, false, false, false, false, true, false, false, false),
                ListDisposition::Work,
                "mode={mode:?}: empty list with lead_sync=true must be Work"
            );
            // Promoted barrier-only list with lead_sync=true -> Work (NEVER absorbed as BarrierOnly).
            assert_eq!(
                classify_list_flags(mode, false, false, false, false, true, true, true, false),
                ListDisposition::Work,
                "mode={mode:?}: barrier-only list with lead_sync=true must be Work"
            );
        }

        // Compose with Fast coalescing + L4 plan_syncs:
        // [Work0, Promoted(lead_sync=true, barrier-only -> forced Work)] in one ECL group:
        // Promoted list stays as WorkList(1) and receives full_before=true from plan_syncs.
        let promoted_disp =
            classify_list_flags(CoalesceMode::Fast, false, false, false, false, true, true, true, false);
        assert_eq!(promoted_disp, ListDisposition::Work);
        let sim = simulate_submission_with_prelude(
            &[
                SimInput::List {
                    disposition: ListDisposition::Work,
                    ops: vec![],
                    ends_at_write: false,
                },
                SimInput::List {
                    disposition: promoted_disp,
                    ops: vec![DeferredBarrierOp::Enhanced {
                        globals: vec![],
                        textures: vec![tex(
                            0x7000,
                            [SYNC_COMPUTE, SYNC_PIXEL],
                            [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                            [3, 1],
                        )],
                    }],
                    ends_at_write: false,
                },
            ],
            CoalesceMode::Fast,
            false,
            false,
        );
        assert_eq!(sim.emitted, vec![SimEmitted::WorkList(0), SimEmitted::WorkList(1)]);
        assert_eq!(sim.barrier_lists_absorbed, 0);
        let plan = crate::bubbles::plan_syncs(
            &[
                crate::bubbles::Slot::Plain,
                crate::bubbles::Slot::Lead { empty: false },
            ],
            &[0],
            true,
        );
        assert_eq!(plan.keep, vec![true, true]);
        assert_eq!(plan.full_before, vec![false, true]);
    }

    #[test]
    fn l5_ecl_start_drain_elision_and_l4_settle_syncs_coexist() {
        // Multi-ECL submission where Group 0 has Work0 -> Lead1 (promoted) and Group 1 starts
        // with an ECL-head Prelude (elided leading UAV under L5.2) -> Work2.
        // L4 settle_syncs inserts a FULL before Lead1 inside Group 0 and shifts Group 1 start
        // via moved_start, leaving Group 1 Prelude at index 0 of its ECL (zero prior shaders).
        use crate::bubbles::{Slot, moved_start, plan_syncs};
        let slots = [
            Slot::Plain,                 // idx 0: Work0 (group 0)
            Slot::Lead { empty: false }, // idx 1: Lead1 (group 0 -> gets full_before=true)
            Slot::Plain,                 // idx 2: ECL-head Prelude (group 1 start, elided UAV)
            Slot::Plain,                 // idx 3: Work2 (group 1)
        ];
        let ends = [2usize];
        let mut starts = vec![0];
        starts.extend_from_slice(&ends);
        let plan = plan_syncs(&slots, &starts, true);
        assert_eq!(plan.keep, vec![true, true, true, true]);
        assert_eq!(plan.full_before, vec![false, true, false, false]);
        // After inserting FULL before idx 1, group 1 start shifts from 2 -> 3,
        // which is still the exact index of the ECL-head Prelude.
        assert_eq!(moved_start(&plan, ends[0]), 3);
        assert!(should_elide_layer_start_uav(
            true,
            LayerStartDrainSite::Prelude {
                work_in_current_ecl_group: false
            }
        ));
        assert!(!should_elide_layer_start_uav(
            true,
            LayerStartDrainSite::Prelude {
                work_in_current_ecl_group: true
            }
        ));
    }
}
