//! Sub-allocator for small CPU-visible VRAM (`GPU_UPLOAD`) buffers.
//!
//! D3D12 committed buffers are rounded up to 64 KiB by the runtime. In dense
//! scenes, the title holds 6,000+ small buffer objects (`Shadow::uploaded_copy`)
//! and write-combined taken buffers (`Shadow::owned_copy`) averaging ~2–8 KiB
//! each, wasting >350 MiB of 64 KiB alignment padding zeroes inside
//! `Pool::Copies`.
//!
//! This module packs eligible buffers (`<= MAX_SLICE`, non-readback, not in
//! the alias pool) into shared `4 MiB` `GPU_UPLOAD` (`ALLOW_UNORDERED_ACCESS`,
//! `COMMON`) slabs aligned to `ALIGN = 1536` bytes:
//!
//! - `1536 = LCM(512, 256, 16, 12, 8, 4, 2, 1)`, so every slice base offset
//!   and rounded slice length simultaneously satisfies CBV 256-byte alignment,
//!   `CopyTextureRegion` 512-byte placed footprint alignment, 12-byte
//!   `R32G32B32` typed views, and 16-byte/4-byte structured/raw views.
//! - Uploaded buffer objects (`PoolKind::Uploaded`) and taken WC buffers
//!   (`PoolKind::Taken`) use separate slab pools so different lifetimes do not
//!   interleave and pin each other's `4 MiB` slabs.
//! - Freed slices are held in a fence-gated retire queue until
//!   `host::finished() >= retired_at` before returning to their slab's free
//!   list. Reused slices are zero-initialized on the CPU (followed by
//!   `_mm_sfence()` for write-combined memory) before handover so D3D12's
//!   zero-initialized buffer invariant holds identically.
//! - Completely empty `4 MiB` slabs (`live == 0 && retiring == 0`) are dropped
//!   immediately outside the pool lock, returning VRAM to WDDM.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;

/// Alignment of every slice base offset and length:
/// `LCM(512, 256, 16, 12, 8, 4, 2, 1) = 1536` bytes.
pub(crate) const ALIGN: u64 = 1536;

/// Size of each backing `GPU_UPLOAD` committed buffer (`4 MiB`, multiple of 64 KiB).
const SLAB_SIZE: u64 = 4 << 20;

/// Largest usable extent inside a slab that is an exact multiple of [`ALIGN`].
const USABLE: u64 = (SLAB_SIZE / ALIGN) * ALIGN;

/// Largest title buffer eligible for sub-allocation (`48 KiB = 32 * 1536`).
/// Larger buffers already achieve >= 75% efficiency in their own 64 KiB committed
/// allocation and would fragment `4 MiB` slabs.
pub(crate) const MAX_SLICE: u64 = 48 << 10;

// memory.rs builds page-wide views with resource and copy bases both at zero.
const _: () = assert!(MAX_SLICE < crate::pager::PAGE as u64);

/// Lifetime-separated pool tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PoolKind {
    Uploaded,
    Taken,
}

/// Statistics for diagnostics / logging: `[live_slabs, slab_bytes, live_slices, slice_bytes]`.
static STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Returns `[live_slabs, slab_bytes, live_slices, slice_bytes]`.
#[allow(dead_code)]
pub(crate) fn stats() -> [u64; 4] {
    std::array::from_fn(|i| STATS[i].load(Ordering::Relaxed))
}

/// Pure free-span tracker for a single slab (coalesces adjacent spans).
#[derive(Default)]
struct FreeRuns {
    /// Offset -> length, strictly disjoint and non-adjacent.
    spans: BTreeMap<u64, u64>,
    bytes: u64,
}

impl FreeRuns {
    fn take(&mut self, len: u64) -> Option<u64> {
        let (&at, &span_len) = self.spans.iter().find(|&(_, &n)| n >= len)?;
        self.spans.remove(&at);
        if span_len > len {
            self.spans.insert(at + len, span_len - len);
        }
        self.bytes -= len;
        Some(at)
    }

    fn give(&mut self, mut at: u64, mut len: u64) {
        let added = len;
        if let Some((&prev_at, &prev_len)) = self.spans.range(..at).next_back()
            && prev_at + prev_len == at
        {
            self.spans.remove(&prev_at);
            at = prev_at;
            len += prev_len;
        }
        if let Some(&next_len) = self.spans.get(&(at + len)) {
            self.spans.remove(&(at + len));
            len += next_len;
        }
        self.spans.insert(at, len);
        self.bytes += added;
    }
}

struct Slab {
    buffer: ID3D12Resource,
    data: *mut u8,
    gpu: u64,
    ranges: SlabRanges,
}

#[derive(Default)]
struct SlabRanges {
    /// Bytes past this offset have never been used.
    bump: u64,
    free: FreeRuns,
    live: u32,
    retiring: u32,
}

impl SlabRanges {
    fn take(&mut self, len: u64) -> Option<(u64, bool)> {
        let slice = if let Some(at) = self.free.take(len) {
            (at, true)
        } else if self.bump + len <= USABLE {
            let at = self.bump;
            self.bump += len;
            (at, false)
        } else {
            return None;
        };
        self.live += 1;
        Some(slice)
    }

    fn retire(&mut self) {
        self.live -= 1;
        self.retiring += 1;
    }

    /// Returns whether the slab is empty, once this retirement is complete.
    fn reclaim(&mut self, offset: u64, len: u64) -> bool {
        self.retiring -= 1;
        self.free.give(offset, len);
        self.live == 0 && self.retiring == 0
    }
}

// SAFETY: D3D12 resources are free-threaded; `data` is a persistent write-combined
// mapping where each live slice owns an exclusively disjoint `[offset..offset+len)`.
unsafe impl Send for Slab {}

struct Retired {
    slab_id: u64,
    offset: u64,
    len: u64,
    retired_at: u64,
}

impl Retired {
    fn ready(&self, finished: u64) -> bool {
        self.retired_at <= finished
    }
}

struct SlabPool {
    next_id: u64,
    slabs: BTreeMap<u64, Slab>,
    retired: VecDeque<Retired>,
}

impl SlabPool {
    const fn new() -> Self {
        Self {
            next_id: 1,
            slabs: BTreeMap::new(),
            retired: VecDeque::new(),
        }
    }

    /// Drains all fence-completed retired slices back into their slabs and
    /// extracts any completely empty slabs to be dropped outside the lock.
    fn drain_retired(&mut self, finished: u64, dropped: &mut Vec<Slab>) {
        if self.retired.is_empty() {
            return;
        }
        for _ in 0..self.retired.len() {
            let item = self.retired.pop_front().expect("queued direct slab slice");
            if !item.ready(finished) {
                self.retired.push_back(item);
                continue;
            }
            let empty = if let Some(slab) = self.slabs.get_mut(&item.slab_id) {
                slab.ranges.reclaim(item.offset, item.len)
            } else {
                false
            };
            if empty && let Some(slab) = self.slabs.remove(&item.slab_id) {
                STATS[0].fetch_sub(1, Ordering::Relaxed);
                STATS[1].fetch_sub(SLAB_SIZE, Ordering::Relaxed);
                dropped.push(slab);
            }
        }
    }

    /// Tries to allocate `alloc_len` from an existing slab (oldest first so
    /// newest slabs empty and release first). Returns `(slab_id, offset,
    /// buffer, data, gpu, needs_zero)`.
    fn try_take(&mut self, alloc_len: u64) -> Option<(u64, u64, ID3D12Resource, *mut u8, u64, bool)> {
        for (&slab_id, slab) in &mut self.slabs {
            if let Some((offset, needs_zero)) = slab.ranges.take(alloc_len) {
                return Some((slab_id, offset, slab.buffer.clone(), slab.data, slab.gpu + offset, needs_zero));
            }
        }
        None
    }
}

static UPLOADED: Mutex<SlabPool> = Mutex::new(SlabPool::new());
static TAKEN: Mutex<SlabPool> = Mutex::new(SlabPool::new());

fn pool_for(kind: PoolKind) -> &'static Mutex<SlabPool> {
    match kind {
        PoolKind::Uploaded => &UPLOADED,
        PoolKind::Taken => &TAKEN,
    }
}

/// Owned lease for a slice inside a `DirectSlab`. When dropped, retires the
/// slice behind the latest started submission so no in-flight GPU work can
/// alias the memory before reuse.
pub(crate) struct DirectLease {
    kind: PoolKind,
    slab_id: u64,
    offset: u64,
    alloc_len: u64,
}

impl DirectLease {
    fn retire(&self, retired_at: u64) {
        STATS[2].fetch_sub(1, Ordering::Relaxed);
        STATS[3].fetch_sub(self.alloc_len, Ordering::Relaxed);
        let mut pool = pool_for(self.kind).lock().unwrap_or_else(|e| e.into_inner());
        let slab = pool.slabs.get_mut(&self.slab_id).expect("live direct slab");
        slab.ranges.retire();
        pool.retired.push_back(Retired {
            slab_id: self.slab_id,
            offset: self.offset,
            len: self.alloc_len,
            retired_at,
        });
    }
}

impl Drop for DirectLease {
    fn drop(&mut self) {
        // Always retire behind the NEXT submission (`started() + 1`): a lease
        // dropped while a command list is still being recorded (before
        // `Host::submit` increments `started()`) would otherwise see
        // `retired_at <= finished` and immediately free memory still referenced
        // by an unsubmitted command list.
        self.retire(crate::host::started().saturating_add(1));
    }
}

/// Result of a successful sub-allocation from [`alloc`].
pub(crate) struct DirectAlloc {
    pub(crate) buffer: ID3D12Resource,
    pub(crate) gpu: u64,
    pub(crate) base_offset: u64,
    pub(crate) alloc_len: u64,
    pub(crate) lease: Arc<DirectLease>,
}

// A staged descriptor can outlive its Shadow. Capture the exact lease used
// to form the GPU address, even if resolving the view again finds a new copy.
thread_local! {
    static VIEW_LEASE: RefCell<Option<Option<Arc<DirectLease>>>> = const { RefCell::new(None) };
}

struct ViewLeaseScope(Option<Option<Arc<DirectLease>>>);

impl Drop for ViewLeaseScope {
    fn drop(&mut self) {
        VIEW_LEASE.replace(self.0.take());
    }
}

pub(crate) fn capture_view_lease<R>(make: impl FnOnce() -> R) -> (R, Option<Arc<DirectLease>>) {
    // A known adapter on which slabs cannot be allocated needs no capture.
    let dedicated = crate::heaps::dedicated();
    if dedicated != 0 && !enabled(dedicated) {
        return (make(), None);
    }
    let _scope = ViewLeaseScope(VIEW_LEASE.replace(Some(None)));
    let result = make();
    (result, VIEW_LEASE.take().flatten())
}

pub(crate) fn note_view_lease(lease: &Arc<DirectLease>) {
    VIEW_LEASE.with_borrow_mut(|capture| {
        if let Some(held) = capture {
            if let Some(held) = held {
                assert!(Arc::ptr_eq(held, lease), "a buffer descriptor refers to one direct slab slice");
            } else {
                *held = Some(lease.clone());
            }
        }
    });
}

fn enabled(dedicated: u64) -> bool {
    static OVERRIDE: OnceLock<Option<bool>> = OnceLock::new();
    let asked = *OVERRIDE.get_or_init(|| match std::env::var("LARP_FED_DIRECT").as_deref() {
        Ok("1") => Some(true),
        Ok("0") => Some(false),
        _ => None,
    });
    enabled_for(asked, dedicated)
}

fn enabled_for(asked: Option<bool>, dedicated: u64) -> bool {
    asked.unwrap_or_else(|| crate::heaps::low_end(dedicated))
}

/// Rounded slice length for a title buffer of `len` bytes, or `None` if it
/// exceeds [`MAX_SLICE`] and should use a standalone buffer.
#[inline]
pub(crate) fn slice_len(len: u64) -> Option<u64> {
    if len > MAX_SLICE {
        return None;
    }
    Some(len.max(1).next_multiple_of(ALIGN))
}

/// Sub-allocates a zero-initialized CPU-visible VRAM slice for a small title
/// buffer (`len <= MAX_SLICE`). Returns `None` if `len > MAX_SLICE` or if the
/// host does not expose CPU-visible VRAM (`GPU_UPLOAD`).
pub(crate) fn alloc(kind: PoolKind, len: u64, readback: bool) -> Option<DirectAlloc> {
    let alloc_len = eligible_slice(len, readback)?;
    if !enabled(crate::heaps::dedicated()) || !crate::cardmem::share_pool() {
        return None;
    }
    let host = crate::host::host()?;
    if !gpu_upload(host) {
        return None;
    }
    alloc_slice(host, kind, alloc_len)
}

fn eligible_slice(len: u64, readback: bool) -> Option<u64> {
    (!readback).then(|| slice_len(len)).flatten()
}

fn gpu_upload(host: &crate::host::Host) -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
        // SAFETY: the device writes a feature record of the supplied type and size.
        let asked = unsafe {
            host.device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS16,
                (&raw mut options).cast(),
                size_of_val(&options) as u32,
            )
        };
        asked.is_ok() && options.GPUUploadHeapSupported.as_bool()
    })
}

fn create_lock_for(kind: PoolKind) -> &'static Mutex<()> {
    static UPLOADED: Mutex<()> = Mutex::new(());
    static TAKEN: Mutex<()> = Mutex::new(());
    match kind {
        PoolKind::Uploaded => &UPLOADED,
        PoolKind::Taken => &TAKEN,
    }
}

fn alloc_slice(host: &crate::host::Host, kind: PoolKind, alloc_len: u64) -> Option<DirectAlloc> {
    let finished = crate::host::finished();
    let mut dropped = Vec::new();
    let hit = {
        let mut pool = pool_for(kind).lock().unwrap_or_else(|e| e.into_inner());
        pool.drain_retired(finished, &mut dropped);
        pool.try_take(alloc_len)
    };
    drop(dropped);

    let (slab_id, offset, buffer, slab_data, gpu, needs_zero) = match hit {
        Some(h) => h,
        None => {
            // Serialize cold 4 MiB slab creation per pool so concurrent misses
            // share one newly allocated slab instead of bursting N×4 MiB.
            let _creating = create_lock_for(kind).lock().unwrap_or_else(|e| e.into_inner());
            let retry = {
                let mut pool = pool_for(kind).lock().unwrap_or_else(|e| e.into_inner());
                pool.try_take(alloc_len)
            };
            if let Some(h) = retry {
                h
            } else {
                // Allocate a fresh 4 MiB GPU_UPLOAD buffer outside the pool lock.
                let (buf, data) = host.card_mapped_buffer_as(crate::hostmem::Pool::Copies, SLAB_SIZE, true)?;
                crate::host::name(&buf, || match kind {
                    PoolKind::Uploaded => "direct slab: uploaded buffer objects (4 MiB)".into(),
                    PoolKind::Taken => "direct slab: taken WC buffers (4 MiB)".into(),
                });
                // SAFETY: a live buffer.
                let base_gpu = unsafe { buf.GetGPUVirtualAddress() };
                let mut pool = pool_for(kind).lock().unwrap_or_else(|e| e.into_inner());
                let slab_id = pool.next_id;
                pool.next_id += 1;
                let ret_buf = buf.clone();
                pool.slabs.insert(
                    slab_id,
                    Slab {
                        buffer: buf,
                        data,
                        gpu: base_gpu,
                        ranges: SlabRanges { bump: alloc_len, live: 1, ..SlabRanges::default() },
                    },
                );
                STATS[0].fetch_add(1, Ordering::Relaxed);
                STATS[1].fetch_add(SLAB_SIZE, Ordering::Relaxed);
                (slab_id, 0, ret_buf, data, base_gpu, false)
            }
        }
    };

    // SAFETY: `offset + alloc_len <= USABLE <= SLAB_SIZE`; the slice is
    // exclusively owned by this `DirectAlloc` (either fresh from bump or
    // reclaimed only after `finished >= retired_at`).
    if needs_zero {
        let slice_ptr = unsafe { slab_data.add(offset as usize) };
        // SAFETY: exclusively owned write-combined slice; flush WC buffers so
        // the GPU observes zeroes before any shader reads tail padding or
        // untouched bytes.
        unsafe { zero_slice(slice_ptr, alloc_len as usize) };
    }

    STATS[2].fetch_add(1, Ordering::Relaxed);
    STATS[3].fetch_add(alloc_len, Ordering::Relaxed);

    Some(DirectAlloc {
        buffer,
        gpu,
        base_offset: offset,
        alloc_len,
        lease: Arc::new(DirectLease {
            kind,
            slab_id,
            offset,
            alloc_len,
        }),
    })
}

/// SAFETY: the caller owns `len` writable bytes at `data`, with no pending GPU access.
unsafe fn zero_slice(data: *mut u8, len: usize) {
    // SAFETY: by the contract. The fence flushes the write-combined mapping.
    unsafe {
        std::ptr::write_bytes(data, 0, len);
        #[cfg(target_arch = "x86_64")]
        std::arch::x86_64::_mm_sfence();
    }
}

/// Reclaims fence-completed retired slices and drops completely empty `4 MiB`
/// slabs across both pools (called periodically from submission trim).
pub(crate) fn reclaim() {
    let finished = crate::host::finished();
    let mut dropped = Vec::new();
    for kind in [PoolKind::Uploaded, PoolKind::Taken] {
        if let Ok(mut pool) = pool_for(kind).try_lock() {
            pool.drain_retired(finished, &mut dropped);
        }
    }
    drop(dropped);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alignment_satisfies_all_d3d12_view_and_footprint_requirements() {
        for req in [512u64, 256, 16, 12, 8, 4, 2, 1] {
            assert_eq!(ALIGN % req, 0, "ALIGN={ALIGN} must divide {req}");
        }
        assert_eq!(MAX_SLICE % ALIGN, 0);
        assert_eq!(USABLE % ALIGN, 0);
        assert!(USABLE <= SLAB_SIZE);
        assert!(SLAB_SIZE - USABLE < ALIGN);
    }

    #[test]
    fn slice_len_rounds_up_and_rejects_oversized_buffers() {
        assert_eq!(slice_len(0), Some(ALIGN));
        assert_eq!(slice_len(1), Some(ALIGN));
        assert_eq!(slice_len(ALIGN), Some(ALIGN));
        assert_eq!(slice_len(ALIGN + 1), Some(2 * ALIGN));
        assert_eq!(slice_len(MAX_SLICE), Some(MAX_SLICE));
        assert_eq!(slice_len(MAX_SLICE + 1), None);
    }

    #[test]
    fn free_runs_coalesce_left_right_and_both_neighbors() {
        let mut f = FreeRuns::default();
        // Give three adjacent spans out of order: left, right, middle.
        f.give(0, ALIGN);
        f.give(2 * ALIGN, ALIGN);
        assert_eq!(f.spans.len(), 2);
        assert_eq!(f.bytes, 2 * ALIGN);

        f.give(ALIGN, ALIGN);
        assert_eq!(f.spans.len(), 1);
        assert_eq!(f.spans.get(&0), Some(&(3 * ALIGN)));
        assert_eq!(f.bytes, 3 * ALIGN);

        // Take a 2-unit slice and verify remainder.
        assert_eq!(f.take(2 * ALIGN), Some(0));
        assert_eq!(f.spans.len(), 1);
        assert_eq!(f.spans.get(&(2 * ALIGN)), Some(&ALIGN));
        assert_eq!(f.bytes, ALIGN);

        // Take the final unit.
        assert_eq!(f.take(ALIGN), Some(2 * ALIGN));
        assert!(f.spans.is_empty());
        assert_eq!(f.bytes, 0);
        assert_eq!(f.take(ALIGN), None);
    }
    #[test]
    fn readback_and_large_copies_do_not_take_a_slice() {
        assert_eq!(eligible_slice(MAX_SLICE, false), Some(MAX_SLICE));
        assert_eq!(eligible_slice(MAX_SLICE, true), None);
        assert_eq!(eligible_slice(MAX_SLICE + 1, false), None);
    }

    #[test]
    fn slab_ranges_reuse_only_fence_retired_slices_and_detect_empty() {
        let mut ranges = SlabRanges::default();
        assert_eq!(ranges.take(ALIGN), Some((0, false)));
        assert_eq!(ranges.take(ALIGN), Some((ALIGN, false)));
        ranges.retire();
        let entry = Retired { slab_id: 1, offset: 0, len: ALIGN, retired_at: 4 };
        assert!(!entry.ready(3));
        assert_eq!(ranges.take(ALIGN), Some((2 * ALIGN, false)));
        assert!(entry.ready(4));
        assert!(!ranges.reclaim(entry.offset, entry.len));
        assert_eq!(ranges.take(ALIGN), Some((0, true)));

        for _ in 0..3 {
            ranges.retire();
        }
        assert!(!ranges.reclaim(2 * ALIGN, ALIGN));
        assert!(!ranges.reclaim(ALIGN, ALIGN));
        assert!(ranges.reclaim(0, ALIGN));
    }

    #[test]
    fn zeroing_a_reused_slice_preserves_its_neighbors() {
        let mut bytes = [0xA5u8; 3 * ALIGN as usize];
        let start = ALIGN as usize;
        // SAFETY: this slice is private to the test.
        unsafe { zero_slice(bytes[start..].as_mut_ptr(), start) };
        assert!(bytes[..start].iter().all(|&value| value == 0xA5));
        assert!(bytes[start..2 * start].iter().all(|&value| value == 0));
        assert!(bytes[2 * start..].iter().all(|&value| value == 0xA5));
    }

    #[test]
    fn default_policy_requires_low_dedicated_vram_with_an_explicit_override() {
        assert!(enabled_for(None, 8 << 30));
        assert!(!enabled_for(None, 10 << 30));
        assert!(!enabled_for(None, 0));
        assert!(enabled_for(Some(true), 24 << 30));
        assert!(!enabled_for(Some(false), 6 << 30));
    }

    fn gpu_reads_pattern(host: &crate::host::Host, slice: &DirectAlloc, byte: u8) {
        let out = host.read_back_buffer(crate::hostmem::Pool::ReadBack, ALIGN).expect("readback buffer");
        let list = host.new_list().expect("copy list");
        list.mark_work();
        // SAFETY: an open list; the source and destination ranges are live.
        unsafe { list.list.CopyBufferRegion(&out, 0, &slice.buffer, slice.base_offset, ALIGN) };
        list.close();
        host.execute(&[&list]);
        let mut data = std::ptr::null_mut();
        // SAFETY: the synchronous submission finished, and the mapped
        // readback buffer is at least ALIGN bytes.
        unsafe {
            out.Map(0, None, Some(&mut data)).expect("map readback");
            assert!(std::slice::from_raw_parts(data.cast::<u8>(), ALIGN as usize).iter().all(|&actual| actual == byte));
            out.Unmap(0, None);
        }
    }

    fn finish_submission(host: &crate::host::Host) {
        let list = host.new_list().expect("advance retirement fence");
        list.close();
        host.execute(&[&list]);
    }

    #[test]
    #[ignore = "requires a D3D12 adapter with GPU_UPLOAD support"]
    fn d3d12_directslab_gpu_upload_zero_and_reclaim() {
        crate::cardmem::isolated_gpu_test(
            concat!(module_path!(), "::d3d12_directslab_gpu_upload_zero_and_reclaim"),
            Some("6144"),
            || {
                crate::cardmem::ask(Some(6 << 30));
                let host = crate::host::host().expect("D3D12 host");
                assert!(gpu_upload(host));
                assert!(crate::cardmem::share_pool());
                let anchor = alloc(PoolKind::Taken, ALIGN, false).expect("anchor slice");
                let first = alloc(PoolKind::Taken, ALIGN, false).expect("slice to recycle");
                let mut properties = D3D12_HEAP_PROPERTIES::default();
                unsafe { first.buffer.GetHeapProperties(Some(&mut properties), None) }.expect("slab heap type");
                assert_eq!(properties.Type, D3D12_HEAP_TYPE_GPU_UPLOAD);
                assert_eq!(first.base_offset, anchor.base_offset + ALIGN);
                assert_eq!(first.gpu - unsafe { first.buffer.GetGPUVirtualAddress() }, first.base_offset);
                let mut data = std::ptr::null_mut();
                // SAFETY: this test owns the disjoint slice, and the slab
                // resource is CPU-visible for writes.
                unsafe {
                    first.buffer.Map(0, None, Some(&mut data)).expect("GPU_UPLOAD mapping");
                    std::ptr::write_bytes(data.cast::<u8>().add(first.base_offset as usize), 0xAF, ALIGN as usize);
                    #[cfg(target_arch = "x86_64")]
                    std::arch::x86_64::_mm_sfence();
                    first.buffer.Unmap(0, None);
                }
                gpu_reads_pattern(host, &first, 0xAF);
                let first_at = first.base_offset;
                let (_, held_view) = capture_view_lease(|| note_view_lease(&first.lease));
                let held_view = held_view.expect("the staged view holds its slice");
                drop(first);
                finish_submission(host);
                let other = alloc(PoolKind::Taken, ALIGN, false).expect("slice while first is still held by a view");
                assert_eq!(other.base_offset, first_at + ALIGN);
                drop(held_view);
                let before_fence = alloc(PoolKind::Taken, ALIGN, false).expect("slice before fence");
                assert_eq!(before_fence.base_offset, first_at + 2 * ALIGN);
                finish_submission(host);
                let reused = alloc(PoolKind::Taken, ALIGN, false).expect("reused slice");
                assert_eq!(reused.base_offset, first_at);
                gpu_reads_pattern(host, &reused, 0);
                drop((anchor, other, before_fence, reused));
                finish_submission(host);
                reclaim();
                assert_eq!(stats(), [0; 4], "the empty slab is released");
            },
        );
    }
}
