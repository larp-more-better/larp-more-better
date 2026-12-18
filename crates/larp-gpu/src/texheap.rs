//! Host textures for the textures the title places, cut from heaps that
//! stay.
//!
//! A committed texture is an allocation of the graphics kernel's on
//! Microsoft's runtime, and the title places textures by the thousand a
//! second while it streams: a capture of a drive had 171,774 of them in
//! 150 s at 0.31 ms each on the title's render thread, 72% of the time of
//! its long frames. A texture placed in a heap that
//! is there already asks the kernel for nothing.
//!
//! The heaps and their pieces are D3D12 Memory Allocator's (`d3d12ma/`,
//! built by `build.rs`), behind the functions here: heaps of [`BLOCK`]
//! bytes in two pools of the layer's, by what they may hold
//! (`d3d12ma/shim.cpp` has why the pools are the layer's and their heaps of
//! one size), and a piece taken back when the host destroys the texture
//! placed in it (the piece is the texture's private data).
//!
//! Whether a heap may be made for a texture is the budget's word
//! (`crate::cardmem::may_grow`): while the card's use with one more heap is
//! at or under the target, it may; from there a texture takes free space of
//! the heaps there are, which `crate::mips` holds free by dropping kept
//! textures. A texture that finds no room there has a heap made all the
//! same, counted: it is one the title shows. A texture larger than a heap
//! has a heap of its own, counted.
//!
//! A texture that takes 128 KiB or less at the default 64 KiB is placed
//! on 4 KiB instead where the host allows it and it then takes less
//! (`d3d12ma/shim.cpp` `on_4k`): the title streams tens of thousands of
//! textures smaller than 64 KiB, and at the default each takes that. They
//! have heaps of their own, so that their coming and going leaves the
//! larger textures' heaps whole spaces.
//! Counted with the budget's line (`crate::cardmem`).
//!
//! The layer lets a texture go only once the submissions that name
//! it have finished, so a piece is not taken again while the card may use
//! it. A piece holds what the texture before it held: the levels a
//! placement shows are uploaded before they are read
//! (`crate::texevents`).

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_DESC, D3D12_RESOURCE_STATES, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4};
use windows::core::{HRESULT, Interface};

unsafe extern "C" {
    fn larp_d3d12ma_set_narrow_search(enabled: i32);
    fn larp_d3d12ma_create(device: *mut c_void, adapter: *mut c_void, block: u64, track: i32, heaps: *mut *mut c_void) -> HRESULT;
    #[allow(dead_code)]
    fn larp_d3d12ma_destroy(heaps: *mut c_void);
    fn larp_d3d12ma_texture(
        heaps: *mut c_void,
        device: *mut c_void,
        desc: *const D3D12_RESOURCE_DESC,
        state: i32,
        check_growth: extern "C" fn(u64) -> i32,
        texture: *mut *mut c_void,
        bytes: *mut u64,
        how: *mut u32,
        saved: *mut u64,
    ) -> HRESULT;
    fn larp_d3d12ma_bytes(heaps: *mut c_void, all: *mut u64, taken: *mut u64);
    fn larp_d3d12ma_blocks(heaps: *mut c_void, count: *mut u64, bytes: *mut u64, spare: *mut u64);
    fn larp_d3d12ma_empty_bytes(heaps: *mut c_void) -> u64;
    fn larp_d3d12ma_oldest_empty_ms(heaps: *mut c_void) -> u64;
    #[allow(dead_code)]
    fn larp_d3d12ma_keep_empty(heaps: *mut c_void, max_bytes: u64);
    fn larp_d3d12ma_keep_empty_ttl(heaps: *mut c_void, max_bytes: u64, min_bytes: u64, max_age_ms: u64);
    fn larp_d3d12ma_best_fit() -> i32;
    fn larp_d3d12ma_where(heaps: *mut c_void, texture: *mut c_void, heap: *mut u64, taken: *mut u64, size: *mut u64);
    fn larp_d3d12ma_sparse(heaps: *mut c_void, most: u64, sparse: *mut u64, cap: u64, count: *mut u64, free: *mut u64);
    fn larp_d3d12ma_relocate(
        heaps: *mut c_void,
        device: *mut c_void,
        old: *mut c_void,
        state: i32,
        texture: *mut *mut c_void,
        bytes: *mut u64,
    ) -> HRESULT;
}

/// The size of a heap of the pools': textures of up to this are cut from
/// such heaps (the allocator's own default size for its heaps).
pub(crate) const BLOCK: u64 = 64 << 20;
pub(crate) const SMALL_CARD_BLOCK: u64 = 32 << 20;
pub(crate) const TINY_CARD_BLOCK: u64 = 16 << 20;
const SMALL_CARD: u64 = 10 << 30;

pub(crate) fn block_for(dedicated: u64) -> u64 {
    match dedicated {
        0 => BLOCK,
        d if d < crate::heaps::TINY_CARD => TINY_CARD_BLOCK,
        d if d < SMALL_CARD => SMALL_CARD_BLOCK,
        _ => BLOCK,
    }
}

pub(crate) fn compacting_card(dedicated: u64) -> bool {
    dedicated != 0 && dedicated < SMALL_CARD
}

pub(crate) fn card_vram() -> Option<u64> {
    crate::host::host_if_initialized().map(|h| h.adapter_memory()).filter(|&v| v > 0)
}

pub(crate) fn compacting() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    if let Some(&on) = ON.get() {
        return on;
    }
    card_vram().is_some_and(|dedicated| *ON.get_or_init(|| compacting_card(dedicated)))
}

static CHOSEN: AtomicU64 = AtomicU64::new(BLOCK);

pub(crate) fn block() -> u64 {
    CHOSEN.load(Ordering::Relaxed)
}

const PRESSURE_TRIM_COOLDOWN_MS: u64 = 500;
static LAST_PRESSURE_TRIM_MS: AtomicU64 = AtomicU64::new(0);

fn should_trim_for_pressure(now_ms: u64, last_trim_ms: &AtomicU64, alias_draining: bool) -> bool {
    if alias_draining {
        return false;
    }
    let now = now_ms.max(1);
    loop {
        let prev = last_trim_ms.load(Ordering::Relaxed);
        if prev != 0 && now.saturating_sub(prev) < PRESSURE_TRIM_COOLDOWN_MS {
            return false;
        }
        if last_trim_ms.compare_exchange_weak(prev, now, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
            return true;
        }
    }
}

extern "C" fn check_growth(bytes: u64) -> i32 {
    if crate::cardmem::may_grow(bytes) {
        return 1;
    }
    if should_trim_for_pressure(crate::host::now_ms(), &LAST_PRESSURE_TRIM_MS, crate::poolheap::has_replaced()) {
        crate::mips::try_trim_for_pressure();
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
    use windows::Win32::Graphics::{Direct3D::D3D_FEATURE_LEVEL_11_0, Direct3D12::*, Dxgi::Common::*};

    #[test]
    fn texture_heap_reuse_skips_budget_query() -> windows::core::Result<()> {
        static QUERIES: AtomicU32 = AtomicU32::new(0);
        extern "C" fn count_growth(_: u64) -> i32 {
            QUERIES.fetch_add(1, Relaxed);
            1
        }

        // SAFETY: each call receives valid COM handles, descriptions and out pointers.
        unsafe {
            let factory = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))?;
            let mut device: Option<ID3D12Device> = None;
            let adapter: IDXGIAdapter = match D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device) {
                Ok(()) => {
                    let d = device.as_ref().expect("default D3D12 device");
                    factory.EnumAdapterByLuid(d.GetAdapterLuid())?
                }
                Err(_) => {
                    let warp: IDXGIAdapter = factory.EnumWarpAdapter()?;
                    D3D12CreateDevice(&warp, D3D_FEATURE_LEVEL_11_0, &mut device)?;
                    warp
                }
            };
            let device = device.expect("D3D12 device");
            let mut heaps = std::ptr::null_mut();
            larp_d3d12ma_create(device.as_raw(), adapter.as_raw(), BLOCK, 0, &mut heaps).ok()?;
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 512, Height: 512, DepthOrArraySize: 1, MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                ..Default::default()
            };
            let make = |desc: &D3D12_RESOURCE_DESC| -> windows::core::Result<(ID3D12Resource, u32, u64)> {
                let (mut texture, mut bytes, mut how, mut saved) = (std::ptr::null_mut(), 0, 0, 0);
                larp_d3d12ma_texture(heaps, device.as_raw(), desc, D3D12_RESOURCE_STATE_COMMON.0,
                    count_growth, &mut texture, &mut bytes, &mut how, &mut saved).ok()?;
                assert!(!texture.is_null());
                Ok((ID3D12Resource::from_raw(texture), how, bytes))
            };
            let (_first, first_flags, first_bytes) = make(&desc)?;
            assert_eq!(first_flags & (8 | 16), 0);
            assert_eq!(QUERIES.load(Relaxed), 1);
            let (_second, second_flags, second_bytes) = make(&desc)?;
            assert_eq!(second_flags & (8 | 16), 8 | 16);
            assert_eq!(QUERIES.load(Relaxed), 1);
            assert_eq!(first_bytes, second_bytes);
            let other = D3D12_RESOURCE_DESC { MipLevels: 2, ..desc };
            let (_third, third_flags, third_bytes) = make(&other)?;
            assert_eq!(third_flags & 16, 0);
            assert!(third_bytes > first_bytes);
            let small = D3D12_RESOURCE_DESC { Width: 32, Height: 32, ..desc };
            let (_small, small_flags, small_bytes) = make(&small)?;
            let (_same, hit_flags, hit_bytes) = make(&small)?;
            assert_ne!(hit_flags & 16, 0);
            assert_eq!(small_flags & 4, hit_flags & 4);
            assert_eq!(small_bytes, hit_bytes);
            drop((_first, _second, _third, _small, _same));
            larp_d3d12ma_destroy(heaps);
        }
        Ok(())
    }
}

/// The allocator and its pools (the shim's `Heaps`), kept for the run.
struct Allocator(*mut c_void);
// SAFETY: D3D12 Memory Allocator's allocator is made for use from any
// thread (its own locks).
unsafe impl Send for Allocator {}
// SAFETY: as above.
unsafe impl Sync for Allocator {}

static ALLOCATOR: OnceLock<Option<Allocator>> = OnceLock::new();

/// The most bytes of empty heaps a look found since the last line
/// ([`empty_bytes`], [`empty_since_line`]).
static EMPTY_MOST: AtomicU64 = AtomicU64::new(0);
/// The ceiling last said to [`keep_empty`].
static EMPTY_CEILING: AtomicU64 = AtomicU64::new(0);

fn allocator(host: &crate::host::Host) -> Option<&'static Allocator> {
    ALLOCATOR
        .get_or_init(|| {
            // SAFETY: plain queries and object creation; the allocator
            // holds the device and the adapter it is given.
            let made = unsafe {
                (|| -> windows::core::Result<Allocator> {
                    let adapter: IDXGIAdapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))?
                        .EnumAdapterByLuid(host.device.GetAdapterLuid())?;
                    let dedicated = adapter.GetDesc().map_or(0, |d| d.DedicatedVideoMemory as u64);
                    let block = block_for(dedicated);
                    CHOSEN.store(block, Ordering::Relaxed);
                    let track = i32::from(compacting_card(host.adapter_memory()));
                    larp_d3d12ma_set_narrow_search(i32::from(crate::perf_flags::texheap_fast_search()));
                    let mut allocator = std::ptr::null_mut();
                    larp_d3d12ma_create(host.device.as_raw(), adapter.as_raw(), block, track, &mut allocator).ok()?;
                    Ok(Allocator(allocator))
                })()
            };
            match made {
                Ok(allocator) => {
                    tracing::info!(
                        // SAFETY: a plain query of the shim's packing choice.
                        best_fit = unsafe { larp_d3d12ma_best_fit() } != 0,
                        vram_mb = host.adapter_memory() >> 20,
                        "placed textures: host textures cut from D3D12 Memory Allocator's heaps of {} MB in the \
                         layer's pools, a heap made while the card's budget allows",
                        block() >> 20
                    );
                    Some(allocator)
                }
                Err(e) => {
                    tracing::error!(error = %e, "placed textures: no allocator for their host textures: none is made");
                    None
                }
            }
        })
        .as_ref()
}

/// A host texture of `desc` (the host's layout) in `state`, placed in a
/// piece of a heap of the allocator's (module comment: whether one may be
/// made for it). `None`, said once, if the allocator or the host refuses
/// it.
#[track_caller]
pub(crate) fn texture(
    host: &crate::host::Host,
    desc: *const D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Option<(ID3D12Resource, u64)> {
    let allocator = allocator(host)?;
    let mut texture = std::ptr::null_mut();
    let (mut bytes, mut how, mut saved) = (0u64, 0u32, 0u64);
    // SAFETY: the allocator and the device are live; `desc` is a whole
    // description the caller holds; the out pointers are ours.
    let made = unsafe {
        larp_d3d12ma_texture(
            allocator.0,
            host.device.as_raw(),
            desc,
            state.0,
            check_growth,
            &mut texture,
            &mut bytes,
            &mut how,
            &mut saved,
        )
    };
    if made.is_err() || texture.is_null() {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::error!(
                error = %windows::core::Error::from(made),
                bytes,
                "placed textures: a host texture could not be placed in a heap: none is made (said once)"
            );
        });
        return None;
    }
    match how & 3 {
        1 => crate::cardmem::add(crate::cardmem::PAST_TARGET, 1),
        2 => crate::cardmem::add(crate::cardmem::OWN_HEAP, 1),
        _ => {}
    }
    crate::cardmem::add(crate::cardmem::PLACED, 1);
    if how & 8 != 0 {
        crate::cardmem::add(crate::cardmem::REUSED_HEAP, 1);
    }
    if how & 16 != 0 {
        crate::cardmem::add(crate::cardmem::REUSED_ALLOCATION_INFO, 1);
    }
    if how & 4 != 0 {
        crate::cardmem::add(crate::cardmem::PLACED_SMALL, 1);
        crate::cardmem::add(crate::cardmem::PLACED_SMALL_SAVED, saved);
    }
    crate::made::at("texture placed in a heap", bytes);
    // SAFETY: a reference the call gave us.
    Some((unsafe { ID3D12Resource::from_raw(texture) }, bytes))
}

/// The bytes of the heaps on the card and, of them, those in pieces taken
/// (the allocator's own counts); `None` before the first texture. A piece
/// given back is free space of its heap, for the next texture: the heap
/// itself goes back to the system only when it is empty, so letting
/// textures go lowers the second figure and, as a rule, not the card's
/// memory in use.
pub(crate) fn bytes() -> Option<[u64; 2]> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let (mut heaps, mut taken) = (0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe { larp_d3d12ma_bytes(allocator.0, &mut heaps, &mut taken) };
    Some([heaps, taken])
}

/// The pools' heaps, their count and bytes, the bytes of all the
/// allocator's heaps (the rest are heaps of one texture), and how many of
/// the pools' heaps are empty and kept; `None` before the first texture. A
/// pass over the heaps: for a line, not a frame.
pub(crate) fn blocks() -> Option<[u64; 4]> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let (mut count, mut pooled, mut spare, mut all, mut taken) = (0u64, 0u64, 0u64, 0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe {
        larp_d3d12ma_blocks(allocator.0, &mut count, &mut pooled, &mut spare);
        larp_d3d12ma_bytes(allocator.0, &mut all, &mut taken);
    }
    Some([count, pooled, all, spare])
}

/// The bytes of the pools' empty heaps together, 0 before the first
/// texture. A count the pools keep as heaps empty and fill, not a pass over
/// the heaps: said once a frame.
pub(crate) fn empty_bytes() -> u64 {
    let Some(allocator) = ALLOCATOR.get().and_then(Option::as_ref) else {
        return 0;
    };
    // SAFETY: the allocator is live for the run.
    let empty = unsafe { larp_d3d12ma_empty_bytes(allocator.0) };
    EMPTY_MOST.fetch_max(empty, Ordering::Relaxed);
    empty
}

/// Gives the pools' empty heaps back to the driver until they hold `most`
/// bytes or fewer together, the heap empty the longest first, whichever
/// pool holds it. The ceiling is `crate::cardmem::spare_bytes`'s, said once
/// a frame. Trims are serialized so two callers cannot both release heaps
/// counted in the same empty reserve.
static EMPTY_TRIM_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[allow(dead_code)]
pub(crate) fn keep_empty(most: u64) {
    let _trim = EMPTY_TRIM_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    EMPTY_CEILING.store(most, Ordering::Relaxed);
    let Some(allocator) = ALLOCATOR.get().and_then(Option::as_ref) else {
        return;
    };
    // SAFETY: the allocator is live for the run.
    unsafe { larp_d3d12ma_keep_empty(allocator.0, most) };
}

/// Like [`keep_empty`], and additionally releases empty heaps above `min_bytes`
/// that have remained empty for at least `max_age_ms` milliseconds.
pub(crate) fn keep_empty_ttl(most: u64, min_bytes: u64, max_age_ms: u64) {
    let _trim = EMPTY_TRIM_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    EMPTY_CEILING.store(most, Ordering::Relaxed);
    let Some(allocator) = ALLOCATOR.get().and_then(Option::as_ref) else {
        return;
    };
    // SAFETY: the allocator is live for the run.
    unsafe { larp_d3d12ma_keep_empty_ttl(allocator.0, most, min_bytes, max_age_ms) };
}

/// For the budget's line: the most bytes of empty heaps a look found since
/// the last line, the ceiling said last, and how long the heap empty the
/// longest has been empty, in ms; `None` before the first texture.
pub(crate) fn empty_since_line() -> Option<[u64; 3]> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
    // SAFETY: the allocator is live for the run.
    let oldest = unsafe { larp_d3d12ma_oldest_empty_ms(allocator.0) };
    Some([
        EMPTY_MOST.swap(0, Ordering::Relaxed),
        EMPTY_CEILING.load(Ordering::Relaxed),
        oldest,
    ])
}

pub(crate) fn heap_of(texture: &ID3D12Resource) -> Option<u64> {
    if !compacting() {
        return None;
    }
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let (mut heap, mut taken, mut size) = (0u64, 0u64, 0u64);
    unsafe { larp_d3d12ma_where(allocator.0, texture.as_raw(), &mut heap, &mut taken, &mut size) };
    (heap != 0).then_some(heap)
}

pub(crate) fn sparse(most_milli: u64, cap: usize) -> Option<(Vec<u64>, u64)> {
    if !compacting() {
        return None;
    }
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let mut heaps = vec![0u64; cap];
    let (mut count, mut free) = (0u64, 0u64);
    unsafe { larp_d3d12ma_sparse(allocator.0, most_milli, heaps.as_mut_ptr(), cap as u64, &mut count, &mut free) };
    heaps.truncate(count as usize);
    Some((heaps, free))
}

pub(crate) fn relocate(host: &crate::host::Host, old: &ID3D12Resource) -> Option<(ID3D12Resource, u64)> {
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_COPY_DEST;
    if !compacting() {
        return None;
    }
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let mut texture = std::ptr::null_mut();
    let mut bytes = 0u64;
    let made = unsafe {
        larp_d3d12ma_relocate(
            allocator.0,
            host.device.as_raw(),
            old.as_raw(),
            D3D12_RESOURCE_STATE_COPY_DEST.0,
            &mut texture,
            &mut bytes,
        )
    };
    if made.is_err() || texture.is_null() {
        return None;
    }
    crate::made::at("texture moved to a fuller heap", bytes);
    Some((unsafe { ID3D12Resource::from_raw(texture) }, bytes))
}

static COMPACT_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn compaction_hysteresis(heaps: u64, taken: u64, block: u64, over_target: bool) -> bool {
    let next = compaction_step(COMPACT_ACTIVE.load(Ordering::Relaxed), heaps, taken, block, over_target);
    COMPACT_ACTIVE.store(next, Ordering::Relaxed);
    next
}

pub(crate) fn compaction_cool_down() {
    COMPACT_ACTIVE.store(false, Ordering::Relaxed);
}

fn compaction_step(active: bool, heaps: u64, taken: u64, block: u64, over_target: bool) -> bool {
    if block == 0 || heaps == 0 {
        return false;
    }
    let free = heaps.saturating_sub(taken);
    if active {
        free >= block * COMPACT_STOP_BLOCKS && (over_target || free * 8 >= heaps)
    } else {
        free >= block * COMPACT_SLACK_BLOCKS && (over_target || free * 5 >= heaps)
    }
}

const COMPACT_SLACK_BLOCKS: u64 = 3;
const COMPACT_STOP_BLOCKS: u64 = 2;

#[cfg(test)]
mod compaction_tests {
    use super::*;

    const B: u64 = 32 << 20;

    #[test]
    fn hysteresis_enters_at_a_fifth_and_three_heaps_and_leaves_under_an_eighth_or_two_heaps() {
        let cases: [(bool, u64, u64, bool, bool); 14] = [
            (false, 20 * B, 20 * B, false, false),
            (false, 20 * B, 19 * B, false, false),
            (false, 15 * B, 12 * B, false, true),
            (false, 16 * B, 13 * B, false, false),
            (false, 15 * B, 13 * B, false, false),
            (false, 37 * B, 16 * B, false, true),
            (false, 40 * B, 37 * B, false, false),
            (false, 40 * B, 37 * B, true, true),
            (false, 40 * B, 38 * B, true, false),
            (true, 16 * B, 14 * B, false, true),
            (true, 17 * B, 15 * B, false, false),
            (true, 40 * B, 38 * B, true, true),
            (true, 40 * B, 39 * B, true, false),
            (true, 40 * B, 35 * B, false, true),
        ];
        for (i, (active, heaps, taken, over, want)) in cases.into_iter().enumerate() {
            assert_eq!(compaction_step(active, heaps, taken, B, over), want, "case {i}");
        }
        assert!(!compaction_step(false, 0, 0, B, true));
        assert!(!compaction_step(true, 10 * B, 0, 0, true));
    }

    #[test]
    fn the_stateful_hysteresis_holds_between_the_bars_and_cools_down() {
        compaction_cool_down();
        assert!(!compaction_hysteresis(16 * B, 14 * B, B, false));
        assert!(compaction_hysteresis(15 * B, 12 * B, B, false));
        assert!(compaction_hysteresis(16 * B, 14 * B, B, false));
        compaction_cool_down();
        assert!(!compaction_hysteresis(16 * B, 14 * B, B, false));
        assert!(compaction_hysteresis(15 * B, 12 * B, B, false));
        assert!(!compaction_hysteresis(17 * B, 15 * B, B, false));
        assert!(!compaction_hysteresis(16 * B, 14 * B, B, false));
        compaction_cool_down();
    }

    #[test]
    fn only_a_card_under_ten_gib_tracks_pieces_and_compacts() {
        assert!(!compacting_card(0));
        assert!(!compacting_card(32 << 30));
        assert!(!compacting_card(16 << 30));
        assert!(!compacting_card(10 << 30));
        assert!(compacting_card((10 << 30) - 1));
        assert!(compacting_card(8 << 30));
        assert!(compacting_card(6 << 30));
        for dedicated in [0, 6 << 30, 8 << 30, (10 << 30) - 1, 10 << 30, 16 << 30, 32 << 30] {
            assert_eq!(compacting_card(dedicated), block_for(dedicated) < BLOCK, "{dedicated}");
        }
    }

    #[test]
    fn heap_size_steps_down_at_ten_and_seven_gib() {
        assert_eq!(block_for(0), BLOCK);
        assert_eq!(block_for(32 << 30), BLOCK);
        assert_eq!(block_for(10 << 30), BLOCK);
        assert_eq!(block_for((10 << 30) - 1), SMALL_CARD_BLOCK);
        assert_eq!(block_for(8 << 30), SMALL_CARD_BLOCK);
        assert_eq!(block_for(7 << 30), SMALL_CARD_BLOCK);
        assert_eq!(block_for((7 << 30) - 1), TINY_CARD_BLOCK);
        assert_eq!(block_for(6 << 30), TINY_CARD_BLOCK);
        assert_eq!(block_for(1), TINY_CARD_BLOCK);
        assert_eq!((BLOCK, SMALL_CARD_BLOCK, TINY_CARD_BLOCK), (64 << 20, 32 << 20, 16 << 20));
        assert_eq!(SMALL_CARD_BLOCK % (64 << 10), 0);
        assert_eq!(TINY_CARD_BLOCK % (64 << 10), 0);
    }
}

#[cfg(test)]
mod relocate_tests {
    use super::*;
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

    const SIDE: u32 = 1024;

    fn side_desc() -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(SIDE),
            Height: SIDE,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        }
    }

    fn buffer(host: &crate::host::Host, kind: D3D12_HEAP_TYPE, len: u64, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: len,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        unsafe {
            host.device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    state,
                    None,
                    &mut made,
                )
                .expect("CreateCommittedResource");
        }
        made.expect("buffer")
    }

    fn mapped(buffer: &ID3D12Resource) -> *mut u8 {
        let mut at = std::ptr::null_mut();
        unsafe { buffer.Map(0, None, Some(&mut at)) }.expect("Map");
        at.cast()
    }

    fn footprint(host: &crate::host::Host, texture: &ID3D12Resource) -> (D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u64) {
        let mut row = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut total = 0u64;
        unsafe {
            host.device.GetCopyableFootprints(&texture.GetDesc(), 0, 1, 0, Some(&mut row), None, None, Some(&mut total));
        }
        (row, total)
    }

    fn placed(buffer: &ID3D12Resource, row: D3D12_PLACED_SUBRESOURCE_FOOTPRINT) -> D3D12_TEXTURE_COPY_LOCATION {
        D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { std::mem::transmute_copy(buffer) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: row },
        }
    }

    fn whole(texture: &ID3D12Resource) -> D3D12_TEXTURE_COPY_LOCATION {
        D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        }
    }

    fn on_own_queue(host: &crate::host::Host, record: impl FnOnce(&ID3D12GraphicsCommandList)) {
        unsafe {
            let allocator: ID3D12CommandAllocator =
                host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("CreateCommandAllocator");
            let list: ID3D12GraphicsCommandList = host
                .device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None::<&ID3D12PipelineState>)
                .expect("CreateCommandList");
            record(&list);
            list.Close().expect("close");
            let queue: ID3D12CommandQueue = host
                .device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .expect("CreateCommandQueue");
            queue.ExecuteCommandLists(&[Some(list.cast().expect("cast"))]);
            let done: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("CreateFence");
            queue.Signal(&done, 1).expect("Signal");
            let event = CreateEventW(None, false, false, None).expect("CreateEventW");
            done.SetEventOnCompletion(1, event).expect("SetEventOnCompletion");
            let waited = WaitForSingleObject(event, 10_000);
            let _ = CloseHandle(event);
            assert_eq!(waited, WAIT_OBJECT_0, "the queue never finished");
            host.device.GetDeviceRemovedReason().expect("device removed");
        }
    }

    fn rows_of(at: *const u8, row: D3D12_PLACED_SUBRESOURCE_FOOTPRINT) -> Vec<u8> {
        let tight = SIDE as usize * 4;
        let pitch = row.Footprint.RowPitch as usize;
        (0..SIDE as usize)
            .flat_map(|y| unsafe { std::slice::from_raw_parts(at.add(row.Offset as usize + y * pitch), tight) }.to_vec())
            .collect()
    }

    fn fill(host: &crate::host::Host, texture: &ID3D12Resource, pattern: &[u8]) {
        let (row, total) = footprint(host, texture);
        let upload = buffer(host, D3D12_HEAP_TYPE_UPLOAD, total, D3D12_RESOURCE_STATE_GENERIC_READ);
        let at = mapped(&upload);
        let (tight, pitch) = (SIDE as usize * 4, row.Footprint.RowPitch as usize);
        for (y, line) in pattern.chunks_exact(tight).enumerate() {
            unsafe { std::ptr::copy_nonoverlapping(line.as_ptr(), at.add(row.Offset as usize + y * pitch), tight) };
        }
        unsafe { upload.Unmap(0, None) };
        on_own_queue(host, |l| unsafe {
            l.CopyTextureRegion(&whole(texture), 0, 0, 0, &placed(&upload, row), None);
            l.ResourceBarrier(&[crate::host::transition(
                texture,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
        });
    }

    fn copied_and_read(host: &crate::host::Host, from: &ID3D12Resource, into: &ID3D12Resource) -> Vec<u8> {
        let (row, total) = footprint(host, into);
        let readback = buffer(host, D3D12_HEAP_TYPE_READBACK, total, D3D12_RESOURCE_STATE_COPY_DEST);
        on_own_queue(host, |l| unsafe {
            l.CopyResource(into, from);
            l.ResourceBarrier(&[crate::host::transition(
                into,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            l.CopyTextureRegion(&placed(&readback, row), 0, 0, 0, &whole(into), None);
        });
        let bytes = rows_of(mapped(&readback), row);
        unsafe { readback.Unmap(0, None) };
        bytes
    }

    struct Own(*mut c_void);

    impl Own {
        fn new(host: &crate::host::Host, block: u64) -> Self {
            let adapter: IDXGIAdapter = unsafe {
                CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
                    .and_then(|f| f.EnumAdapterByLuid(host.device.GetAdapterLuid()))
            }
            .expect("the host's adapter");
            let mut heaps = std::ptr::null_mut();
            unsafe { larp_d3d12ma_create(host.device.as_raw(), adapter.as_raw(), block, 1, &mut heaps) }.ok().expect("an allocator");
            Self(heaps)
        }

        fn place(&self, host: &crate::host::Host, desc: &D3D12_RESOURCE_DESC) -> ID3D12Resource {
            self.placed(host, desc).0
        }

        fn placed(&self, host: &crate::host::Host, desc: &D3D12_RESOURCE_DESC) -> (ID3D12Resource, u32) {
            extern "C" fn grow(_: u64) -> i32 {
                1
            }
            let (mut texture, mut bytes, mut how, mut saved) = (std::ptr::null_mut(), 0u64, 0u32, 0u64);
            unsafe {
                larp_d3d12ma_texture(self.0, host.device.as_raw(), desc, D3D12_RESOURCE_STATE_COPY_DEST.0, grow,
                    &mut texture, &mut bytes, &mut how, &mut saved)
            }
            .ok()
            .expect("a placed texture");
            assert_eq!(how & 3, 0, "pooled, within the budget");
            (unsafe { ID3D12Resource::from_raw(texture) }, how)
        }

        fn heap_of(&self, texture: &ID3D12Resource) -> u64 {
            let (mut heap, mut taken, mut size) = (0u64, 0u64, 0u64);
            unsafe { larp_d3d12ma_where(self.0, texture.as_raw(), &mut heap, &mut taken, &mut size) };
            assert_ne!(heap, 0, "a tracked piece");
            heap
        }

        fn blocks(&self) -> [u64; 3] {
            let (mut count, mut bytes, mut spare) = (0u64, 0u64, 0u64);
            unsafe { larp_d3d12ma_blocks(self.0, &mut count, &mut bytes, &mut spare) };
            [count, bytes, spare]
        }

        fn card_bytes(&self) -> u64 {
            let (mut all, mut taken) = (0u64, 0u64);
            unsafe { larp_d3d12ma_bytes(self.0, &mut all, &mut taken) };
            all
        }

        fn relocate(&self, host: &crate::host::Host, old: &ID3D12Resource) -> ID3D12Resource {
            self.try_relocate(host, old).expect("a piece in a fuller heap")
        }

        fn try_relocate(&self, host: &crate::host::Host, old: &ID3D12Resource) -> windows::core::Result<ID3D12Resource> {
            let (mut texture, mut bytes) = (std::ptr::null_mut(), 0u64);
            unsafe {
                larp_d3d12ma_relocate(self.0, host.device.as_raw(), old.as_raw(), D3D12_RESOURCE_STATE_COPY_DEST.0,
                    &mut texture, &mut bytes)
            }
            .ok()?;
            assert!(bytes > 0 && !texture.is_null());
            Ok(unsafe { ID3D12Resource::from_raw(texture) })
        }

        fn two_heaps(&self, host: &crate::host::Host, desc: &D3D12_RESOURCE_DESC) -> (Vec<ID3D12Resource>, ID3D12Resource, u64, u64) {
            let mut ours: Vec<(ID3D12Resource, u64)> = Vec::new();
            let (lone, sparse_heap) = loop {
                let made = self.place(host, desc);
                let heap = self.heap_of(&made);
                if self.blocks()[0] == 2 {
                    break (made, heap);
                }
                ours.push((made, heap));
                assert!(ours.len() < 8192, "a second heap was never made");
            };
            assert!(ours.len() >= 3, "a heap holds at least three textures");
            let dense_heap = ours[0].1;
            assert!(ours.iter().all(|&(_, heap)| heap == dense_heap), "the first heap fills before the second is made");
            assert_ne!(dense_heap, sparse_heap);
            drop(ours.pop());
            (ours.into_iter().map(|(t, _)| t).collect(), lone, dense_heap, sparse_heap)
        }

        fn sparse(&self) -> Vec<u64> {
            let mut heaps = vec![0u64; 64];
            let (mut count, mut free) = (0u64, 0u64);
            unsafe { larp_d3d12ma_sparse(self.0, 500, heaps.as_mut_ptr(), 64, &mut count, &mut free) };
            heaps.truncate(count as usize);
            heaps
        }
    }

    #[test]
    #[ignore = "requires D3D12"]
    fn d3d12_spill_trim_keeps_four_reusable_small_card_blocks() {
        let host = crate::host::host().expect("a D3D12 device");
        let own = Own::new(host, SMALL_CARD_BLOCK);
        let desc = D3D12_RESOURCE_DESC { Width: 2048, Height: 2048, ..side_desc() };
        let mut textures = Vec::new();
        while own.blocks()[0] < 8 {
            textures.push(own.place(host, &desc));
            assert!(textures.len() < 64, "eight small blocks were never made");
        }
        drop(textures);
        assert_eq!(own.blocks(), [8, 8 * SMALL_CARD_BLOCK, 8]);

        for _ in 0..2 {
            unsafe { larp_d3d12ma_keep_empty(own.0, crate::cardmem::SPARE_LEAST) };
            assert_eq!(own.blocks(), [4, 4 * SMALL_CARD_BLOCK, 4]);
        }
        let (_texture, how) = own.placed(host, &desc);
        assert_ne!(how & 8, 0, "the allocation reuses a kept block");
        assert_eq!(own.blocks(), [4, 4 * SMALL_CARD_BLOCK, 3]);
    }

    #[test]
    #[ignore = "requires D3D12"]
    fn d3d12_texheap_relocate_preserves_pixels_and_frees_sparse_block() {
        larp_core::logging::init();
        let host = crate::host::host().expect("a D3D12 device");
        let own = Own::new(host, TINY_CARD_BLOCK);
        let desc = side_desc();
        assert_eq!(own.blocks(), [0, 0, 0], "an allocator of the test's own");
        let (ours, lone, dense_heap, sparse_heap) = own.two_heaps(host, &desc);
        assert_eq!(own.blocks(), [2, 2 * TINY_CARD_BLOCK, 0]);
        assert_eq!(own.sparse(), vec![sparse_heap], "the lone texture's heap is the one sparse heap");

        let pattern: Vec<u8> = (0..SIDE as usize * SIDE as usize * 4).map(|i| (i as u8).wrapping_mul(29).wrapping_add(7)).collect();
        fill(host, &lone, &pattern);

        let moved = own.relocate(host, &lone);
        assert_eq!(own.heap_of(&moved), dense_heap, "moved into the dense heap, never the one it leaves");
        assert_eq!(copied_and_read(host, &lone, &moved), pattern, "every pixel survives the move");

        drop(lone);
        assert_eq!(own.blocks(), [2, 2 * TINY_CARD_BLOCK, 1], "the sparse heap is empty and kept");
        assert!(own.sparse().is_empty(), "an empty heap is never a sparse one to move from");
        let card = own.card_bytes();
        unsafe { larp_d3d12ma_keep_empty(own.0, 0) };
        assert_eq!(own.blocks(), [1, TINY_CARD_BLOCK, 0], "the empty heap goes back to the driver");
        assert_eq!(own.card_bytes(), card - TINY_CARD_BLOCK, "its memory leaves the card");
        drop((moved, ours));
        unsafe { larp_d3d12ma_keep_empty(own.0, 0) };
        assert_eq!(own.blocks(), [0, 0, 0]);
        assert_eq!(own.card_bytes(), 0);
    }

    #[test]
    #[ignore = "requires D3D12"]
    fn d3d12_texheap_relocates_a_4k_placed_texture_and_refuses_with_nowhere_denser() {
        larp_core::logging::init();
        let host = crate::host::host().expect("a D3D12 device");
        let small = D3D12_RESOURCE_DESC { Width: 32, Height: 32, ..side_desc() };

        let own = Own::new(host, TINY_CARD_BLOCK);
        let (first, how) = own.placed(host, &small);
        assert_ne!(how & 4, 0, "placed on 4 KiB");
        let before = (own.blocks(), own.card_bytes());
        assert!(own.try_relocate(host, &first).is_err(), "no other heap to move into");
        assert_eq!((own.blocks(), own.card_bytes()), before, "a refused move makes and frees nothing");
        drop(first);

        let own = Own::new(host, TINY_CARD_BLOCK);
        let (ours, lone, dense_heap, sparse_heap) = own.two_heaps(host, &small);
        assert_eq!(own.sparse(), vec![sparse_heap]);
        let moved = own.relocate(host, &lone);
        assert_eq!(own.heap_of(&moved), dense_heap, "a 4 KiB texture moves into its own pool's denser heap");
        drop(lone);
        assert_eq!(own.blocks(), [2, 2 * TINY_CARD_BLOCK, 1]);
        unsafe { larp_d3d12ma_keep_empty(own.0, 0) };
        assert_eq!(own.blocks(), [1, TINY_CARD_BLOCK, 0], "the 4 KiB pool's sparse heap is released");
        drop((moved, ours));
    }

    #[test]
    fn pressure_trim_respects_cooldown_and_alias_drain() {
        let last = AtomicU64::new(0);
        // Suppressed while a replaced alias pool is draining; does not consume cooldown.
        assert!(!should_trim_for_pressure(1_000, &last, true));
        assert_eq!(last.load(Ordering::Relaxed), 0);

        // Fires once normal pressure is observed, then enforces the 500 ms cooldown.
        assert!(should_trim_for_pressure(1_000, &last, false));
        assert!(!should_trim_for_pressure(1_000, &last, false));
        assert!(!should_trim_for_pressure(1_499, &last, false));

        // Fires again once the cooldown expires, unless an alias pool is draining.
        assert!(!should_trim_for_pressure(1_500, &last, true));
        assert!(should_trim_for_pressure(1_500, &last, false));
        assert!(!should_trim_for_pressure(1_999, &last, false));
        assert!(should_trim_for_pressure(2_000, &last, false));
    }
}
