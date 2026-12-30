//! Lossless D3D12 tiled demand-commit for the title's Strand Hair buffer (`hair90`, `0x147c177f0`).
//!
//! Ported from motixo's VODKA PR #4261 (`16b1776c9`, GPL-3.0-or-later), with build-hash /
//! image-bounds signature gating, `sparse::tier()` compliance (`LARP_WINE_NO_SPARSE` /
//! `LARP_RT_WHOLE`), and required-before-headroom allocation ordering.
//!
//! In `game_scarlett_master.exe`, the CPU partitions `hair90` (90 MiB on default tier) into
//! 7 `(offset, len)` regions at `title_base + 0x7c17800..+0x7c17838` every frame:
//! - Lower half (`[0, total / 2)`): active strand payload (median ~2.4 MiB, peak ~32 MiB).
//! - Upper half (`[total / 2, total)`): secondary scratch and previous-frame history tail.
//!
//! Instead of committing all 90 MiB eagerly, `LARP_HAIR_TILED=1` (opt-in, default off) creates a
//! `CreateReservedResource2` buffer and backs only active 2 MiB (`32 x 64 KiB` tile) chunks with
//! `DEFAULT` `ALLOW_ONLY_BUFFERS` `ID3D12Heap`s accounted under `Pool::Copies`, expanding on demand
//! ahead of `ExecuteCommandLists` and unmapping idle chunks to `NULL` after a grace period.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_TILE_MAPPING_FLAG_NONE, D3D12_TILE_RANGE_FLAG_NONE,
    D3D12_TILE_RANGE_FLAG_NULL, D3D12_TILE_RANGE_FLAGS, D3D12_TILE_REGION_SIZE,
    D3D12_TILED_RESOURCE_COORDINATE, D3D12_TILED_RESOURCES_TIER_2, ID3D12Device, ID3D12Heap,
    ID3D12Resource,
};
use windows::core::Interface;

/// Retail build hash whose `hair90` RVAs have been verified.
const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// 2 MiB chunk size = 32 standard 64 KiB D3D12 tiles.
const CHUNK_TILES: u32 = 32;
const CHUNK_BYTES: u64 = (CHUNK_TILES as u64) << 16;
/// Supports buffers up to 128 MiB (covers all engine tiers: 45/60/90/120 MiB).
const MAX_CHUNKS: usize = 64;
/// Minimum plausible `hair90` buffer size (smallest tier is 45 MiB).
const MIN_HAIR_BYTES: u64 = 16 << 20;

/// Verified title RVAs for `game_scarlett_master.exe` (`0x145701e63` writes `0x147c177f0`;
/// `0x140c1eaf5` zeroes `0x147c17800`).
const HAIR_PTR_STORE_RVA: usize = 0x570_1e63;
const HAIR_PTR_STORE: &[u8] = &[0x48, 0x89, 0x05, 0x86, 0x59, 0x51, 0x02];
const HAIR_RANGE_ZERO_RVA: usize = 0x0c1_eaf5;
const HAIR_RANGE_ZERO: &[u8] = &[0xc7, 0x05, 0x01, 0x8d, 0xff, 0x06, 0x00, 0x00, 0x00, 0x00];
const HAIR_BUF_PTR_RVA: usize = 0x7c1_77f0;
const HAIR_RANGES_RVA: usize = 0x7c1_7800;

/// Grace periods before unmapping idle non-pinned chunks.
const IDLE_TRIM_FRAMES_NORMAL: u64 = 300;
const IDLE_TRIM_FRAMES_PRESSURE: u64 = 90;
const TRIM_CHECK_INTERVAL_FRAMES: u64 = 30;
/// Backoff after a failed chunk heap creation to avoid per-submit OOM churn and log spam.
const OOM_BACKOFF_FRAMES: u64 = 30;

static TITLE_BASE: AtomicUsize = AtomicUsize::new(0);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static LAST_OOM_WARN_FRAME: AtomicU64 = AtomicU64::new(0);

static MAPPED_BYTES: AtomicU64 = AtomicU64::new(0);
static RESERVED_BYTES: AtomicU64 = AtomicU64::new(0);
static MAPPED_CHUNKS: AtomicU64 = AtomicU64::new(0);
static TOTAL_CHUNKS: AtomicU64 = AtomicU64::new(0);
static MAPS: AtomicU64 = AtomicU64::new(0);
static UNMAPS: AtomicU64 = AtomicU64::new(0);
static MISSED_REQUIRED: AtomicU64 = AtomicU64::new(0);
static MISSED_PREFETCH: AtomicU64 = AtomicU64::new(0);

fn parse_enabled(value: Option<&str>) -> bool {
    matches!(
        value.map(str::trim),
        Some(v) if v == "1"
            || v.eq_ignore_ascii_case("on")
            || v.eq_ignore_ascii_case("true")
            || v.eq_ignore_ascii_case("yes")
    )
}

/// `LARP_HAIR_TILED` runtime toggle (opt-in, default off).
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_enabled(std::env::var("LARP_HAIR_TILED").ok().as_deref()))
}

/// Verifies the retail build hash, image bounds, and both `hair90` code signatures before
/// registering `base` for `LARP_HAIR_TILED`.
///
/// # Safety
/// The title image (`blake3_hex`) is mapped at `base` for `image_size` bytes.
pub unsafe fn register_if_matched(blake3_hex: &str, base: usize, image_size: usize) -> bool {
    if blake3_hex != BUILD || base == 0 {
        return false;
    }
    let in_bounds = |rva: usize, len: usize| rva.checked_add(len).is_some_and(|end| end <= image_size);
    if !in_bounds(HAIR_PTR_STORE_RVA, HAIR_PTR_STORE.len())
        || !in_bounds(HAIR_RANGE_ZERO_RVA, HAIR_RANGE_ZERO.len())
        || !in_bounds(HAIR_BUF_PTR_RVA, 8)
        || !in_bounds(HAIR_RANGES_RVA, 56)
    {
        return false;
    }
    // SAFETY: both slices lie strictly within the verified mapped image bounds.
    let matched = unsafe {
        std::slice::from_raw_parts((base + HAIR_PTR_STORE_RVA) as *const u8, HAIR_PTR_STORE.len())
            == HAIR_PTR_STORE
            && std::slice::from_raw_parts((base + HAIR_RANGE_ZERO_RVA) as *const u8, HAIR_RANGE_ZERO.len())
                == HAIR_RANGE_ZERO
    };
    if matched {
        TITLE_BASE.store(base, Ordering::Release);
    }
    matched
}

/// Returns the 3 pinned baseline chunks: chunk `0`, the chunk containing `total_bytes / 2`,
/// and the final chunk `(total_bytes - 1) / CHUNK_BYTES`.
fn baseline_mask(total_bytes: u64) -> u64 {
    if total_bytes == 0 {
        return 0;
    }
    let chunk_count = (total_bytes.div_ceil(CHUNK_BYTES) as usize).min(MAX_CHUNKS);
    if chunk_count == 0 {
        return 0;
    }
    let mid = ((total_bytes / 2) / CHUNK_BYTES) as usize;
    let last = chunk_count - 1;
    let mut mask = 1u64;
    if mid < chunk_count {
        mask |= 1u64 << mid;
    }
    mask |= 1u64 << last;
    mask
}

/// Computes `(required, headroom)` 2 MiB chunk masks for the current 7 `(offset, len)` regions:
/// - `required`: `baseline_mask(total_bytes)` plus every chunk covering an active range.
/// - `headroom`: one optional prefetch chunk above the highest active lower-half chunk (below
///   `half_chunk`) and one above the highest active upper-half chunk (clamped to `chunk_count - 1`),
///   excluding bits already in `required`.
fn needed_chunk_masks(pairs: &[(u32, u32); 7], total_bytes: u64) -> (u64, u64) {
    if total_bytes == 0 {
        return (0, 0);
    }
    let chunk_count = (total_bytes.div_ceil(CHUNK_BYTES) as usize).min(MAX_CHUNKS);
    let half_chunk = (((total_bytes / 2) / CHUNK_BYTES) as usize).min(chunk_count);
    let mut required = baseline_mask(total_bytes);
    let mut max_low_chunk: Option<usize> = None;
    let mut max_upper_chunk: Option<usize> = None;

    for &(off, len) in pairs {
        let s = u64::from(off);
        let l = u64::from(len);
        if l == 0 || s >= total_bytes {
            continue;
        }
        let end = s.saturating_add(l).min(total_bytes);
        if end <= s {
            continue;
        }
        let first = (s / CHUNK_BYTES) as usize;
        let last = (((end - 1) / CHUNK_BYTES) as usize).min(chunk_count - 1);
        for c in first..=last {
            required |= 1u64 << c;
            if c < half_chunk {
                max_low_chunk = Some(max_low_chunk.map_or(c, |cur| cur.max(c)));
            } else if c + 1 < chunk_count {
                max_upper_chunk = Some(max_upper_chunk.map_or(c, |cur| cur.max(c)));
            }
        }
    }

    let mut headroom = 0u64;
    if let Some(hi_low) = max_low_chunk {
        let next = hi_low + 1;
        if next < half_chunk {
            headroom |= 1u64 << next;
        }
    }
    if let Some(hi_upper) = max_upper_chunk {
        let next = hi_upper + 1;
        if next < chunk_count {
            headroom |= 1u64 << next;
        }
    }
    (required, headroom & !required)
}

/// Returns `(tile_start, tile_count)` for `chunk` inside a reserved buffer of `total_tiles` tiles.
fn chunk_tile_range(chunk: usize, total_tiles: u32) -> (u32, u32) {
    let tile_start = (chunk as u32).saturating_mul(CHUNK_TILES);
    let tile_count = total_tiles.saturating_sub(tile_start).min(CHUNK_TILES);
    (tile_start, tile_count)
}

/// Returns bitmask of mapped non-pinned chunks idle for at least `idle_frames`.
fn pick_idle_chunks(
    mapped_mask: u64,
    pinned_mask: u64,
    last_used: &[u64; MAX_CHUNKS],
    frame: u64,
    idle_frames: u64,
) -> u64 {
    let mut candidates = mapped_mask & !pinned_mask;
    let mut evict = 0u64;
    while candidates != 0 {
        let c = candidates.trailing_zeros() as usize;
        candidates &= candidates - 1;
        if c < MAX_CHUNKS && frame.saturating_sub(last_used[c]) >= idle_frames {
            evict |= 1u64 << c;
        }
    }
    evict
}

/// Coalesces adjacent `(tile_start, tile_count)` runs, skipping zero-count entries.
fn coalesce_tile_runs(runs: &[(u32, u32)]) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::with_capacity(runs.len());
    for &(start, count) in runs {
        if count == 0 {
            continue;
        }
        if let Some(last) = out.last_mut()
            && start == last.0.saturating_add(last.1)
        {
            last.1 = last.1.saturating_add(count);
        } else {
            out.push((start, count));
        }
    }
    out
}

fn oom_backoff_until(frame: u64) -> u64 {
    frame.saturating_add(OOM_BACKOFF_FRAMES)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StepPlan {
    required_missing: u64,
    headroom_missing: u64,
    evict: u64,
}

#[allow(clippy::too_many_arguments)]
fn plan_entry_step(
    frame: u64,
    sample: Option<(u64, u64)>,
    pinned_mask: u64,
    mapped_mask: u64,
    last_used: &[u64; MAX_CHUNKS],
    required_oom_until: u64,
    prefetch_oom_until: u64,
    next_trim_check: &mut u64,
    allow_unmaps: bool,
    under_pressure: bool,
    idle_frames: impl FnOnce() -> u64,
) -> StepPlan {
    let (required, headroom) = sample.unwrap_or((pinned_mask, 0));
    let required_missing = if frame >= required_oom_until {
        required & !mapped_mask
    } else {
        0
    };
    let headroom_missing = if !under_pressure && frame >= prefetch_oom_until {
        headroom & !mapped_mask
    } else {
        0
    };
    let protect = pinned_mask | required | headroom;
    let evict = if allow_unmaps && sample.is_some() && frame >= *next_trim_check {
        *next_trim_check = frame.saturating_add(TRIM_CHECK_INTERVAL_FRAMES);
        pick_idle_chunks(mapped_mask, protect, last_used, frame, idle_frames())
    } else {
        0
    };
    StepPlan { required_missing, headroom_missing, evict }
}

fn trim_idle_frames() -> u64 {
    if crate::cardmem::pressure_level() >= 1 {
        IDLE_TRIM_FRAMES_PRESSURE
    } else {
        IDLE_TRIM_FRAMES_NORMAL
    }
}

struct Entry {
    resource: ID3D12Resource,
    total_bytes: u64,
    total_tiles: u32,
    chunk_count: usize,
    pinned_mask: u64,
    mapped_mask: u64,
    pending_map_mask: u64,
    chunks: [Option<ID3D12Heap>; MAX_CHUNKS],
    last_used: [u64; MAX_CHUNKS],
    next_trim_check: u64,
    required_oom_until: u64,
    prefetch_oom_until: u64,
    dead: bool,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Entry {}

struct State {
    next_id: u64,
    entries: BTreeMap<u64, Entry>,
}

static STATE: Mutex<State> = Mutex::new(State { next_id: 1, entries: BTreeMap::new() });

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Lifetime handle held by `Shadow`'s `Backing`; dropping marks the reserved buffer dead so the
/// next `send(host)` unmaps its tiles to `NULL` before retiring the backing heaps and resource.
pub(crate) struct HairTiledHandle {
    id: u64,
}

impl Drop for HairTiledHandle {
    fn drop(&mut self) {
        let mut s = state();
        if let Some(entry) = s.entries.get_mut(&self.id) {
            entry.dead = true;
            ACTIVE.store(true, Ordering::Release);
        }
    }
}

/// Checks Tier 2+ tiled resource support via `sparse::tier()` so `LARP_WINE_NO_SPARSE`
/// (default on under Wine) and `LARP_RT_WHOLE` are respected consistently.
fn tiled_tier_ok(device: &ID3D12Device) -> bool {
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| {
        let tier = crate::sparse::tier(device);
        let ok = tier >= D3D12_TILED_RESOURCES_TIER_2.0;
        if !ok {
            tracing::warn!(
                tier,
                "LARP_HAIR_TILED: tiled resources tier 2+ unavailable or disabled by sparse policy, keeping committed hair buffer"
            );
        }
        ok
    })
}

fn create_chunk_heap(device: &ID3D12Device, chunk: usize, tile_count: u32, frame: u64) -> Option<ID3D12Heap> {
    let bytes = u64::from(tile_count) << 16;
    if bytes == 0 {
        return None;
    }
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: bytes,
        Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain heap creation with valid descriptor.
    let made = unsafe { device.CreateHeap(&desc, &mut heap) };
    let Some(heap) = made.as_ref().ok().and(heap) else {
        let last = LAST_OOM_WARN_FRAME.load(Ordering::Relaxed);
        if (last == 0 || frame.saturating_sub(last) >= OOM_BACKOFF_FRAMES)
            && LAST_OOM_WARN_FRAME
                .compare_exchange(last, frame.max(1), Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            tracing::warn!(error = ?made.err(), chunk, bytes, "LARP_HAIR_TILED: failed to create chunk heap");
        }
        return None;
    };
    crate::hostmem::heap(crate::hostmem::Pool::Copies, &heap);
    crate::host::name(&heap, || format!("hair90 tiled chunk #{chunk} ({} KiB)", bytes >> 10));
    Some(heap)
}

fn read_u64_title(addr: usize) -> Option<u64> {
    let mut buf = [0u8; 8];
    crate::host::read_title(addr as *const u8, &mut buf).then(|| u64::from_le_bytes(buf))
}

fn read_hair_ranges(base: usize) -> Option<[(u32, u32); 7]> {
    let mut raw = [0u8; 56];
    if !crate::host::read_title((base + HAIR_RANGES_RVA) as *const u8, &mut raw) {
        return None;
    }
    let mut pairs = [(0u32, 0u32); 7];
    for (i, slot) in pairs.iter_mut().enumerate() {
        let o = i * 8;
        let off = u32::from_le_bytes([raw[o], raw[o + 1], raw[o + 2], raw[o + 3]]);
        let len = u32::from_le_bytes([raw[o + 4], raw[o + 5], raw[o + 6], raw[o + 7]]);
        *slot = (off, len);
    }
    Some(pairs)
}

fn update_live_counters(s: &State) {
    let mut mapped_bytes = 0u64;
    let mut reserved_bytes = 0u64;
    let mut mapped_chunks = 0u64;
    let mut total_chunks = 0u64;
    for e in s.entries.values().filter(|e| !e.dead) {
        reserved_bytes += e.total_bytes;
        total_chunks += e.chunk_count as u64;
        let mut live = e.mapped_mask | e.pending_map_mask;
        while live != 0 {
            let c = live.trailing_zeros() as usize;
            live &= live - 1;
            let (_, tc) = chunk_tile_range(c, e.total_tiles);
            mapped_bytes += u64::from(tc) << 16;
            mapped_chunks += 1;
        }
    }
    MAPPED_BYTES.store(mapped_bytes, Ordering::Relaxed);
    RESERVED_BYTES.store(reserved_bytes, Ordering::Relaxed);
    MAPPED_CHUNKS.store(mapped_chunks, Ordering::Relaxed);
    TOTAL_CHUNKS.store(total_chunks, Ordering::Relaxed);
}

/// Attempts to create a reserved tiled buffer for `hair90` if `[start, start + len)` matches
/// the verified `0x147c177f0` buffer object. Returns `None` on mismatch, disabled flag,
/// missing tier 2 support, or baseline heap OOM so `Shadow::allocate` falls back cleanly.
pub(crate) fn try_alloc(start: u64, len: u64) -> Option<(ID3D12Resource, HairTiledHandle)> {
    if !enabled() {
        return None;
    }
    let base = TITLE_BASE.load(Ordering::Acquire);
    if base == 0 || len < MIN_HAIR_BYTES || len > (MAX_CHUNKS as u64) * CHUNK_BYTES {
        return None;
    }
    let buf90_ptr = read_u64_title(base + HAIR_BUF_PTR_RVA)?;
    if buf90_ptr == 0 {
        return None;
    }
    let mem = read_u64_title((buf90_ptr as usize).wrapping_add(0x18))?;
    if mem != start {
        return None;
    }
    // Require a readable initial hair-ranges sample before committing to tiled backing.
    read_hair_ranges(base)?;
    let host = crate::host::host()?;
    if !tiled_tier_ok(&host.device) {
        return None;
    }
    let size = len.next_multiple_of(1 << 16);
    if size > (MAX_CHUNKS as u64) * CHUNK_BYTES {
        return None;
    }
    let resource = host.owned_title_buffer_reserved(size)?;
    let mut total_tiles = 0u32;
    // SAFETY: plain tiling query on a live reserved buffer.
    unsafe {
        host.device.GetResourceTiling(
            &resource,
            Some(&mut total_tiles),
            None,
            None,
            None,
            0,
            std::ptr::null_mut(),
        );
    }
    if total_tiles == 0 || total_tiles > (MAX_CHUNKS as u32) * CHUNK_TILES {
        return None;
    }
    let chunk_count = (total_tiles.div_ceil(CHUNK_TILES) as usize).min(MAX_CHUNKS);
    let pinned_mask = baseline_mask(u64::from(total_tiles) << 16);
    let mut chunks: [Option<ID3D12Heap>; MAX_CHUNKS] = [const { None }; MAX_CHUNKS];
    let mut last_used = [0u64; MAX_CHUNKS];
    let frame = crate::frame::current();
    let mut baseline_bytes = 0u64;
    let mut mask = pinned_mask;
    while mask != 0 {
        let c = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        let (_, tc) = chunk_tile_range(c, total_tiles);
        let Some(heap) = create_chunk_heap(&host.device, c, tc, frame) else {
            return None;
        };
        chunks[c] = Some(heap);
        last_used[c] = frame;
        baseline_bytes += u64::from(tc) << 16;
    }

    let id = {
        let mut s = state();
        let id = s.next_id;
        s.next_id += 1;
        s.entries.insert(
            id,
            Entry {
                resource: resource.clone(),
                total_bytes: u64::from(total_tiles) << 16,
                total_tiles,
                chunk_count,
                pinned_mask,
                mapped_mask: 0,
                pending_map_mask: pinned_mask,
                chunks,
                last_used,
                next_trim_check: frame.saturating_add(TRIM_CHECK_INTERVAL_FRAMES),
                required_oom_until: 0,
                prefetch_oom_until: 0,
                dead: false,
            },
        );
        update_live_counters(&s);
        id
    };
    ACTIVE.store(true, Ordering::Release);
    tracing::info!(
        start = format_args!("{start:#x}"),
        reserved_mb = (u64::from(total_tiles) << 16) >> 20,
        baseline_mb = baseline_bytes >> 20,
        baseline_chunks = pinned_mask.count_ones(),
        total_chunks = chunk_count,
        "hair tiled buffer enabled (LARP_HAIR_TILED)"
    );
    Some((resource, HairTiledHandle { id }))
}

struct MapOp {
    resource: ID3D12Resource,
    tile_start: u32,
    tile_count: u32,
    heap: ID3D12Heap,
}

struct UnmapOp {
    resource: ID3D12Resource,
    tile_start: u32,
    tile_count: u32,
}

/// Applies pending and on-demand chunk mappings ONLY (no `NULL` unmaps and no
/// dead-entry teardown). Safe to call ahead of buffer copy flushes so newly
/// mapped chunks exist before uploads run without unmapping chunks still
/// targeted by queued copies.
pub(crate) fn send_maps(host: &crate::host::Host) {
    send_inner(host, false);
}

/// Applies pending/on-demand chunk mappings and idle/dead `NULL` unmaps ahead
/// of `ExecuteCommandLists`. Call strictly after copy queue uploads are
/// submitted (matching `sparse::send`).
pub(crate) fn send(host: &crate::host::Host) {
    send_inner(host, true);
}

fn allocate_prioritized<H>(
    required: &[(u64, usize, u32)],
    headroom: &[(u64, usize, u32)],
    mut make: impl FnMut(usize, u32) -> Option<H>,
) -> (Vec<(u64, usize, u32, H)>, Vec<u64>, Vec<u64>) {
    let mut created = Vec::with_capacity(required.len() + headroom.len());
    let mut failed_required = Vec::new();
    let mut failed_prefetch = Vec::new();

    for &(id, c, tc) in required {
        if let Some(heap) = make(c, tc) {
            created.push((id, c, tc, heap));
        } else if !failed_required.contains(&id) {
            failed_required.push(id);
        }
    }
    for &(id, c, tc) in headroom {
        if failed_required.contains(&id) {
            continue;
        }
        if let Some(heap) = make(c, tc) {
            created.push((id, c, tc, heap));
        } else if !failed_prefetch.contains(&id) {
            failed_prefetch.push(id);
        }
    }
    (created, failed_required, failed_prefetch)
}

fn send_inner(host: &crate::host::Host, allow_unmaps: bool) {
    if !ACTIVE.load(Ordering::Acquire) {
        return;
    }
    let base = TITLE_BASE.load(Ordering::Acquire);
    let pairs = if base != 0 { read_hair_ranges(base) } else { None };
    let frame = crate::frame::current();
    let under_pressure = crate::cardmem::pressure_level() >= 1;

    let mut to_map: Vec<MapOp> = Vec::new();
    let mut to_unmap: Vec<UnmapOp> = Vec::new();
    let mut retire_heaps: Vec<ID3D12Heap> = Vec::new();
    let mut retire_resources: Vec<ID3D12Resource> = Vec::new();
    let mut to_alloc_required: Vec<(u64, usize, u32)> = Vec::new();
    let mut to_alloc_headroom: Vec<(u64, usize, u32)> = Vec::new();
    let mut cached_idle_frames: Option<u64> = None;

    {
        let mut s = state();
        let mut dead_ids = Vec::new();
        for (&id, entry) in &mut s.entries {
            if entry.dead {
                if !allow_unmaps {
                    continue;
                }
                dead_ids.push(id);
                let mut m = entry.mapped_mask;
                while m != 0 {
                    let c = m.trailing_zeros() as usize;
                    m &= m - 1;
                    let (ts, tc) = chunk_tile_range(c, entry.total_tiles);
                    to_unmap.push(UnmapOp { resource: entry.resource.clone(), tile_start: ts, tile_count: tc });
                    if let Some(h) = entry.chunks[c].take() {
                        retire_heaps.push(h);
                    }
                }
                entry.mapped_mask = 0;
                entry.pending_map_mask = 0;
                for slot in &mut entry.chunks {
                    if let Some(h) = slot.take() {
                        retire_heaps.push(h);
                    }
                }
                retire_resources.push(entry.resource.clone());
                continue;
            }

            let sample = pairs.as_ref().map(|p| needed_chunk_masks(p, entry.total_bytes));
            let active_mask = sample.map_or(entry.pinned_mask, |(req, head)| req | head);
            let mut nm = active_mask;
            while nm != 0 {
                let c = nm.trailing_zeros() as usize;
                nm &= nm - 1;
                if c < MAX_CHUNKS {
                    entry.last_used[c] = frame;
                }
            }

            // Drain any pre-allocated pending maps (e.g. baseline chunks from `try_alloc`).
            let mut pm = entry.pending_map_mask;
            while pm != 0 {
                let c = pm.trailing_zeros() as usize;
                pm &= pm - 1;
                if let Some(heap) = &entry.chunks[c] {
                    let (ts, tc) = chunk_tile_range(c, entry.total_tiles);
                    to_map.push(MapOp {
                        resource: entry.resource.clone(),
                        tile_start: ts,
                        tile_count: tc,
                        heap: heap.clone(),
                    });
                    entry.mapped_mask |= 1u64 << c;
                }
            }
            entry.pending_map_mask = 0;

            let mut plan = plan_entry_step(
                frame,
                sample,
                entry.pinned_mask,
                entry.mapped_mask,
                &entry.last_used,
                entry.required_oom_until,
                entry.prefetch_oom_until,
                &mut entry.next_trim_check,
                allow_unmaps,
                under_pressure,
                || *cached_idle_frames.get_or_insert_with(trim_idle_frames),
            );
            while plan.required_missing != 0 {
                let c = plan.required_missing.trailing_zeros() as usize;
                plan.required_missing &= plan.required_missing - 1;
                let (_, tc) = chunk_tile_range(c, entry.total_tiles);
                to_alloc_required.push((id, c, tc));
            }
            while plan.headroom_missing != 0 {
                let c = plan.headroom_missing.trailing_zeros() as usize;
                plan.headroom_missing &= plan.headroom_missing - 1;
                let (_, tc) = chunk_tile_range(c, entry.total_tiles);
                to_alloc_headroom.push((id, c, tc));
            }
            while plan.evict != 0 {
                let c = plan.evict.trailing_zeros() as usize;
                plan.evict &= plan.evict - 1;
                entry.mapped_mask &= !(1u64 << c);
                let (ts, tc) = chunk_tile_range(c, entry.total_tiles);
                to_unmap.push(UnmapOp { resource: entry.resource.clone(), tile_start: ts, tile_count: tc });
                if let Some(h) = entry.chunks[c].take() {
                    retire_heaps.push(h);
                }
            }
        }
        for id in dead_ids {
            s.entries.remove(&id);
        }
        if s.entries.is_empty() {
            ACTIVE.store(false, Ordering::Release);
        }
        update_live_counters(&s);
    }

    // Create missing chunk heaps off-lock, draining all required chunks strictly
    // ahead of optional headroom prefetch so tight VRAM budgets never starve an
    // active range behind speculative headroom.
    if !to_alloc_required.is_empty() || !to_alloc_headroom.is_empty() {
        let (created, failed_required, failed_prefetch) =
            allocate_prioritized(&to_alloc_required, &to_alloc_headroom, |c, tc| {
                create_chunk_heap(&host.device, c, tc, frame)
            });
        if !failed_required.is_empty() {
            MISSED_REQUIRED.fetch_add(failed_required.len() as u64, Ordering::Relaxed);
        }
        if !failed_prefetch.is_empty() {
            MISSED_PREFETCH.fetch_add(failed_prefetch.len() as u64, Ordering::Relaxed);
        }
        if !created.is_empty() || !failed_required.is_empty() || !failed_prefetch.is_empty() {
            let mut s = state();
            for id in failed_required {
                if let Some(entry) = s.entries.get_mut(&id) {
                    entry.required_oom_until = oom_backoff_until(frame);
                }
            }
            for id in failed_prefetch {
                if let Some(entry) = s.entries.get_mut(&id) {
                    entry.prefetch_oom_until = oom_backoff_until(frame);
                }
            }
            for (id, c, tc, heap) in created {
                if let Some(entry) = s.entries.get_mut(&id)
                    && !entry.dead
                    && entry.chunks[c].is_none()
                {
                    let (ts, _) = chunk_tile_range(c, entry.total_tiles);
                    to_map.push(MapOp {
                        resource: entry.resource.clone(),
                        tile_start: ts,
                        tile_count: tc,
                        heap: heap.clone(),
                    });
                    entry.chunks[c] = Some(heap);
                    entry.mapped_mask |= 1u64 << c;
                    entry.last_used[c] = frame;
                }
            }
            update_live_counters(&s);
        }
    }

    if !to_unmap.is_empty() || !to_map.is_empty() {
        let has_unmaps = !to_unmap.is_empty();
        if has_unmaps {
            to_unmap.sort_by_key(|u| (u.resource.as_raw() as usize, u.tile_start));
        }
        let unmap_count = to_unmap.len() as u64;
        let map_count = to_map.len() as u64;
        host.tiles_send(has_unmaps, |queue| {
            // Issue coalesced NULL unmaps first, then new heap mappings in one barrier batch.
            if has_unmaps {
                for group in to_unmap.chunk_by(|a, b| a.resource.as_raw() == b.resource.as_raw()) {
                    let raw_runs: Vec<(u32, u32)> =
                        group.iter().map(|u| (u.tile_start, u.tile_count)).collect();
                    let runs = coalesce_tile_runs(&raw_runs);
                    let n = runs.len();
                    let coords: Vec<D3D12_TILED_RESOURCE_COORDINATE> = runs
                        .iter()
                        .map(|&(start, _)| D3D12_TILED_RESOURCE_COORDINATE {
                            X: start,
                            Y: 0,
                            Z: 0,
                            Subresource: 0,
                        })
                        .collect();
                    let sizes: Vec<D3D12_TILE_REGION_SIZE> = runs
                        .iter()
                        .map(|&(_, count)| D3D12_TILE_REGION_SIZE {
                            NumTiles: count,
                            UseBox: false.into(),
                            ..Default::default()
                        })
                        .collect();
                    let counts: Vec<u32> = runs.iter().map(|&(_, count)| count).collect();
                    let flags: Vec<D3D12_TILE_RANGE_FLAGS> = vec![D3D12_TILE_RANGE_FLAG_NULL; n];
                    let offsets: Vec<u32> = vec![0u32; n];
                    // SAFETY: NULL unmap on our graphics queue after waiting on earlier GPU flights.
                    unsafe {
                        queue.UpdateTileMappings(
                            &group[0].resource,
                            n as u32,
                            Some(coords.as_ptr()),
                            Some(sizes.as_ptr()),
                            None::<&ID3D12Heap>,
                            n as u32,
                            Some(flags.as_ptr()),
                            Some(offsets.as_ptr()),
                            Some(counts.as_ptr()),
                            D3D12_TILE_MAPPING_FLAG_NONE,
                        );
                    }
                }
            }
            for m in &to_map {
                let coord = [D3D12_TILED_RESOURCE_COORDINATE {
                    X: m.tile_start,
                    Y: 0,
                    Z: 0,
                    Subresource: 0,
                }];
                let size = [D3D12_TILE_REGION_SIZE {
                    NumTiles: m.tile_count,
                    UseBox: false.into(),
                    ..Default::default()
                }];
                let flags = [D3D12_TILE_RANGE_FLAG_NONE];
                let offsets = [0u32];
                let counts = [m.tile_count];
                // SAFETY: live reserved resource and backing chunk heap on our graphics queue.
                unsafe {
                    queue.UpdateTileMappings(
                        &m.resource,
                        1,
                        Some(coord.as_ptr()),
                        Some(size.as_ptr()),
                        &m.heap,
                        1,
                        Some(flags.as_ptr()),
                        Some(offsets.as_ptr()),
                        Some(counts.as_ptr()),
                        D3D12_TILE_MAPPING_FLAG_NONE,
                    );
                }
            }
        });
        // Signal `tiles_fence` on the graphics queue after all hair tile
        // mappings/unmaps so the copy queue (`Host::copies_behind_tiles`)
        // waits before uploading or zero-filling into newly mapped tiles.
        host.geometry_tiles_sent();
        if unmap_count > 0 {
            UNMAPS.fetch_add(unmap_count, Ordering::Relaxed);
        }
        if map_count > 0 {
            MAPS.fetch_add(map_count, Ordering::Relaxed);
        }
    }

    // Retire resources before backing heaps (matching `sparse.rs`).
    for r in retire_resources {
        crate::host::retire(r);
    }
    for h in retire_heaps {
        crate::host::retire(h);
    }
}

/// Compact summary appended to `cardmem::line()` when `LARP_HAIR_TILED` is active.
pub(crate) fn summary_line() -> String {
    let reserved = RESERVED_BYTES.load(Ordering::Relaxed);
    if reserved == 0 {
        return String::new();
    }
    let mapped = MAPPED_BYTES.load(Ordering::Relaxed);
    let chunks = MAPPED_CHUNKS.load(Ordering::Relaxed);
    let total = TOTAL_CHUNKS.load(Ordering::Relaxed);
    let maps = MAPS.load(Ordering::Relaxed);
    let unmaps = UNMAPS.load(Ordering::Relaxed);
    let missed_req = MISSED_REQUIRED.load(Ordering::Relaxed);
    let missed_pre = MISSED_PREFETCH.load(Ordering::Relaxed);
    format!(
        "; hair tiled (LARP_HAIR_TILED): {}/{} MB ({chunks}/{total} chunks, maps={maps}, unmaps={unmaps}, missed_req={missed_req}, missed_prefetch={missed_pre})",
        mapped >> 20,
        reserved >> 20,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enabled_switch_defaults_off_and_honors_opt_in_values() {
        assert!(!parse_enabled(None));
        assert!(!parse_enabled(Some("")));
        assert!(!parse_enabled(Some("0")));
        assert!(!parse_enabled(Some("off")));
        assert!(!parse_enabled(Some("false")));
        assert!(parse_enabled(Some("1")));
        assert!(parse_enabled(Some(" 1 ")));
        assert!(parse_enabled(Some("on")));
        assert!(parse_enabled(Some("TRUE")));
        assert!(parse_enabled(Some("yes")));
    }

    #[test]
    fn baseline_pins_low_mid_and_top_chunks() {
        let total = 90u64 << 20; // 45 chunks: 0..=44, mid = 22 (44 MiB), last = 44 (88 MiB)
        let mask = baseline_mask(total);
        assert_eq!(mask, (1u64 << 0) | (1u64 << 22) | (1u64 << 44));
        assert_eq!(mask.count_ones(), 3);
    }

    #[test]
    fn needed_masks_separate_required_and_headroom() {
        let total = 90u64 << 20;
        let half = (total / 2) as u32;
        let mib = 1u32 << 20;
        let pairs = [
            (0, 3 * mib),              // chunks 0, 1 -> low headroom chunk 2
            (half, 3 * mib),           // 45..48 MiB -> chunks 22, 23 -> upper headroom chunk 24
            (total as u32 - mib, mib), // chunk 44
            (0, 0),
            (0, 0),
            (0, 0),
            (0, 0),
        ];
        let (required, headroom) = needed_chunk_masks(&pairs, total);
        assert_eq!(required, (1u64 << 0) | (1u64 << 1) | (1u64 << 22) | (1u64 << 23) | (1u64 << 44));
        assert_eq!(headroom, (1u64 << 2) | (1u64 << 24));
    }

    #[test]
    fn needed_masks_clamp_headroom_and_handle_oob() {
        let total = 90u64 << 20;
        let low_end = 44u32 << 20; // end of chunk 21; chunk 22 is half_chunk (pinned)
        let pairs = [
            (low_end - 4096, 4096),
            (total as u32 + 4096, 8192),
            (0, 0),
            (0, 0),
            (0, 0),
            (0, 0),
            (0, 0),
        ];
        let (required, headroom) = needed_chunk_masks(&pairs, total);
        assert_eq!(required, (1u64 << 0) | (1u64 << 21) | (1u64 << 22) | (1u64 << 44));
        assert_eq!(headroom, 0);
    }

    #[test]
    fn allocate_prioritized_maps_all_required_before_optional_headroom() {
        // Two active chunks (3, 26) + two headroom chunks (4, 27) with a budget of 2 heaps:
        // required chunks 3 and 26 MUST win both heaps; optional headroom 4 and 27 fail cleanly
        // into `failed_prefetch` without setting `failed_required`.
        let total = 90u64 << 20;
        let pairs = [
            (6u32 << 20, 64 << 10),  // chunk 3 -> headroom 4
            (52u32 << 20, 64 << 10), // chunk 26 -> headroom 27
            (0, 0),
            (0, 0),
            (0, 0),
            (0, 0),
            (0, 0),
        ];
        let pinned = baseline_mask(total);
        let (req, head) = needed_chunk_masks(&pairs, total);
        assert_eq!(req & !pinned, (1u64 << 3) | (1u64 << 26));
        assert_eq!(head, (1u64 << 4) | (1u64 << 27));

        let req_q = vec![(1, 3, 32), (1, 26, 32)];
        let head_q = vec![(1, 4, 32), (1, 27, 32)];
        let mut budget = 2usize;
        let (created, failed_req, failed_pre) = allocate_prioritized(&req_q, &head_q, |c, _| {
            if budget > 0 {
                budget -= 1;
                Some(c)
            } else {
                None
            }
        });
        assert_eq!(created, vec![(1, 3, 32, 3), (1, 26, 32, 26)]);
        assert!(failed_req.is_empty());
        assert_eq!(failed_pre, vec![1]);
    }

    #[test]
    fn failed_prefetch_cooldown_never_blocks_new_active_range() {
        let pinned = baseline_mask(90u64 << 20);
        let last_used = [0u64; MAX_CHUNKS];
        let prefetch_until = oom_backoff_until(100);
        let mut next_trim = u64::MAX;

        // Next frame (101): prefetch is in backoff, but a brand-new required chunk (chunk 7)
        // MUST still be requested immediately.
        let plan = plan_entry_step(
            101,
            Some((pinned | (1u64 << 7), 1u64 << 8)),
            pinned,
            pinned,
            &last_used,
            0,
            prefetch_until,
            &mut next_trim,
            true,
            false,
            || 300,
        );
        assert_eq!(plan.required_missing, 1u64 << 7);
        assert_eq!(plan.headroom_missing, 0);
        assert_eq!(plan.evict, 0);
    }

    #[test]
    fn chunk_tile_range_and_coalesce_tile_runs() {
        let total_tiles = 45 * 32 - 12;
        assert_eq!(chunk_tile_range(0, total_tiles), (0, 32));
        assert_eq!(chunk_tile_range(44, total_tiles), (44 * 32, 20));
        assert_eq!(chunk_tile_range(45, total_tiles), (45 * 32, 0));
        assert_eq!(
            coalesce_tile_runs(&[(0, 32), (32, 32), (64, 0), (64, 32), (160, 32), (224, 16)]),
            vec![(0, 96), (160, 32), (224, 16)]
        );
    }

    #[test]
    fn plan_entry_step_throttles_trim_and_suppresses_eviction_on_unknown_sample() {
        let pinned = (1u64 << 0) | (1u64 << 22) | (1u64 << 44);
        let mapped = pinned | (1u64 << 2) | (1u64 << 5);
        let last_used = [0u64; MAX_CHUNKS];
        let mut next_trim = 400;
        let mut called = false;

        // Unknown sample (`None`) suppresses live-entry eviction and preserves `next_trim`.
        let unknown = plan_entry_step(400, None, pinned, mapped, &last_used, 0, 0, &mut next_trim, true, false, || {
            called = true;
            300
        });
        assert_eq!(unknown, StepPlan { required_missing: 0, headroom_missing: 0, evict: 0 });
        assert!(!called);
        assert_eq!(next_trim, 400);

        // `allow_unmaps = false` (maps-only before copy flushes) emits zero evictions.
        let maps_only = plan_entry_step(
            400,
            Some((pinned | (1u64 << 6), 0)),
            pinned,
            mapped,
            &last_used,
            0,
            0,
            &mut next_trim,
            false,
            false,
            || {
                called = true;
                300
            },
        );
        assert_eq!(maps_only, StepPlan { required_missing: 1u64 << 6, headroom_missing: 0, evict: 0 });
        assert!(!called);

        // Valid sample with `allow_unmaps = true` runs the due trim and keeps active chunk 2.
        let valid = plan_entry_step(
            401,
            Some((pinned | (1u64 << 2), 0)),
            pinned,
            mapped,
            &last_used,
            0,
            0,
            &mut next_trim,
            true,
            false,
            || 300,
        );
        assert_eq!(valid, StepPlan { required_missing: 0, headroom_missing: 0, evict: 1u64 << 5 });
        assert_eq!(next_trim, 401 + TRIM_CHECK_INTERVAL_FRAMES);
    }

    #[test]
    fn shipped_title_pe_matches_hair90_signatures() {
        let Some(path) = std::env::var_os("LARP_TEST_TITLE_EXE") else { return };
        let bytes = std::fs::read(&path).expect("read title PE");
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
        assert_eq!(
            &bytes[rva_to_off(HAIR_PTR_STORE_RVA)..rva_to_off(HAIR_PTR_STORE_RVA) + HAIR_PTR_STORE.len()],
            HAIR_PTR_STORE
        );
        assert_eq!(
            &bytes[rva_to_off(HAIR_RANGE_ZERO_RVA)..rva_to_off(HAIR_RANGE_ZERO_RVA) + HAIR_RANGE_ZERO.len()],
            HAIR_RANGE_ZERO
        );
    }

    #[test]
    #[ignore = "requires a D3D12 hardware device, run alone"]
    fn reserved_hair_buffer_and_chunk_heap_create_cleanly_on_d3d12() {
        let host = crate::host::host().expect("D3D12 device");
        if !tiled_tier_ok(&host.device) {
            return;
        }
        let size = 90u64 << 20;
        let resource = host.owned_title_buffer_reserved(size).expect("CreateReservedResource2");
        let mut total_tiles = 0u32;
        // SAFETY: plain tiling query on live reserved buffer.
        unsafe {
            host.device.GetResourceTiling(
                &resource,
                Some(&mut total_tiles),
                None,
                None,
                None,
                0,
                std::ptr::null_mut(),
            );
        }
        assert_eq!(total_tiles, (size >> 16) as u32);
        let (_, tc) = chunk_tile_range(0, total_tiles);
        let heap = create_chunk_heap(&host.device, 0, tc, 1).expect("2 MiB chunk heap");
        drop(heap);
        drop(resource);
    }
}
