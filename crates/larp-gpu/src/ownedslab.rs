//! Standing placed-buffer heaps in GPU-owned default memory (`LARP_OWNED_SLABS`).
//!
//! Host copies of memory the GPU owns outside the title's alias pool
//! (`crate::shadow::Shadow::owned_copy`) of `1 MiB` or less previously called
//! `CreateCommittedResource3` on the title's render thread per buffer.
//!
//! Under `LARP_OWNED_SLABS=1|verify`, buffers of `64 KiB ..= 1024 KiB` (in
//! `64 KiB` steps) are served from pre-placed `D3D12_HEAP_TYPE_DEFAULT` heaps
//! (`ALLOW_ONLY_BUFFERS`, `64 KiB` placement alignment), lazily initialized per
//! size class on first ask and bounded by `LARP_OWNED_SLABS_MB` (default
//! `256 MiB`).
//!
//! Lifecycle and safety mirror `crate::copyslab`:
//! 1. Hand-out pops a clean, sole-owner (`host::references == 1`) piece from
//!    the class's free list.
//! 2. `Shadow` holds `buffer: ID3D12Resource` BEFORE `owned_slab: Option<HostOwnedSlab>`
//!    so Rust drop order releases `Shadow.buffer` before `OwnedSlab::drop`
//!    returns the piece to `parked` and nudges `larp-owned-slabs`.
//! 3. The worker unparks pieces only when `host::references == 1`, then passes
//!    them to `host::retire` behind in-flight submissions.
//! 4. Once submissions finish, `Back::drop` moves the piece to `dirty`, and the
//!    worker zeroes `dirty` pieces on a dedicated `D3D12_COMMAND_LIST_TYPE_COPY`
//!    queue from a standing `1 MiB` zeroed `DEFAULT` buffer before returning
//!    them to `free`.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::Interface;

pub(crate) const STEP: u64 = 64 << 10;
pub(crate) const CLASSES: usize = 16;
const HEAP_TARGET: u64 = 4 << 20;
pub(crate) const PLACEMENT: u64 = D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64;

pub(crate) fn class_of(size: u64) -> Option<usize> {
    if size == 0 || !size.is_multiple_of(STEP) {
        return None;
    }
    let c = (size / STEP) as usize;
    (1..=CLASSES).contains(&c).then_some(c - 1)
}

pub(crate) fn class_bytes(i: usize) -> u64 {
    (i as u64 + 1) * STEP
}

pub(crate) fn pieces_per_heap(i: usize) -> u64 {
    (HEAP_TARGET / class_bytes(i)).max(4)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Off,
    Report,
    Verify,
    On,
}

pub(crate) fn parse_mode(raw: Option<&str>) -> Mode {
    match raw.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("report") => Mode::Report,
        Some("verify") => Mode::Verify,
        Some("1" | "on" | "true") => Mode::On,
        _ => Mode::Off,
    }
}

pub(crate) fn parse_bound_mb(raw: Option<&str>) -> u64 {
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(256)
        .clamp(16, 512)
}

pub(crate) fn mode() -> Mode {
    static M: OnceLock<Mode> = OnceLock::new();
    *M.get_or_init(|| {
        let m = parse_mode(std::env::var("LARP_OWNED_SLABS").ok().as_deref());
        if m != Mode::Off {
            tracing::info!(
                "LARP_OWNED_SLABS={m:?}: small GPU-owned host copies <= 1 MiB {} (bound {} MB, LARP_OWNED_SLABS_MB)",
                if m == Mode::Report {
                    "counted by size class"
                } else {
                    "served from standing DEFAULT placed-buffer heaps"
                },
                bound() >> 20
            );
        }
        m
    })
}

fn bound() -> u64 {
    static B: OnceLock<u64> = OnceLock::new();
    *B.get_or_init(|| parse_bound_mb(std::env::var("LARP_OWNED_SLABS_MB").ok().as_deref()) << 20)
}

pub(crate) trait Backend: Send + Sync + 'static {
    type Piece: Send;
    fn make_heap(&self, piece_bytes: u64, count: u64) -> Vec<Self::Piece>;
    fn gpu(piece: &Self::Piece) -> u64;
    fn sole_owner(piece: &Self::Piece) -> bool;
    fn retire(&self, back: Back<Self>)
    where
        Self: Sized;
    fn submissions(&self) -> (u64, u64);
    fn zero_batch(&self, items: &[(&Self::Piece, u64)]) -> bool;
}

#[derive(Default)]
pub(crate) struct Stats {
    pub(crate) made: AtomicU64,
    pub(crate) made_bytes: AtomicU64,
    pub(crate) served: AtomicU64,
    pub(crate) committed: AtomicU64,
    pub(crate) miss_stock: AtomicU64,
    pub(crate) over_bound: AtomicU64,
    pub(crate) returned: AtomicU64,
    pub(crate) parked: AtomicU64,
    pub(crate) unparked: AtomicU64,
    pub(crate) given_back: AtomicU64,
    pub(crate) zeroed: AtomicU64,
    pub(crate) zero_failed: AtomicU64,
    pub(crate) heaps: AtomicU64,
    pub(crate) heap_bytes: AtomicU64,
    pub(crate) live_bytes: AtomicU64,
    pub(crate) zero_checked: AtomicU64,
    pub(crate) double: AtomicU64,
    pub(crate) back_early: AtomicU64,
    pub(crate) still_referenced: AtomicU64,
    pub(crate) not_zero: AtomicU64,
    pub(crate) misaligned: AtomicU64,
}

pub(crate) struct Held<P> {
    piece: P,
    id: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotState {
    Stock,
    Out,
    Parked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Slot {
    state: SlotState,
    clean: bool,
}

struct Class<P> {
    free: Vec<Held<P>>,
    dirty: Vec<Held<P>>,
    parked: Vec<Held<P>>,
    heaps_made: u64,
}

impl<P> Default for Class<P> {
    fn default() -> Self {
        Self {
            free: Vec::new(),
            dirty: Vec::new(),
            parked: Vec::new(),
            heaps_made: 0,
        }
    }
}

pub(crate) struct Stock<B: Backend> {
    backend: B,
    mode: Mode,
    bound: u64,
    classes: Vec<Mutex<Class<B::Piece>>>,
    init_locks: Vec<Mutex<()>>,
    live: Mutex<Vec<Slot>>,
    bytes: AtomicU64,
    wake: Mutex<bool>,
    woken: Condvar,
    stop: AtomicBool,
    pub(crate) stats: Stats,
}

/// Owned placed buffer handle held by `Shadow`; dropping it returns the piece
/// to `parked` and wakes the recycling worker.
pub(crate) struct OwnedSlab<B: Backend> {
    stock: &'static Stock<B>,
    held: Option<Held<B::Piece>>,
    class: usize,
}

unsafe impl<B: Backend> Send for OwnedSlab<B> {}
unsafe impl<B: Backend> Sync for OwnedSlab<B> {}

impl<B: Backend> OwnedSlab<B> {
    pub(crate) fn piece(&self) -> &B::Piece {
        &self.held.as_ref().expect("an owned slab holds its piece until given back").piece
    }

    #[cfg(test)]
    pub(crate) fn bytes(&self) -> u64 {
        class_bytes(self.class)
    }
}

impl<B: Backend> Drop for OwnedSlab<B> {
    fn drop(&mut self) {
        if let Some(held) = self.held.take() {
            self.stock.return_held(held, self.class);
        }
    }
}

/// Retirement token queued behind GPU submissions via `host::retire`.
pub(crate) struct Back<B: Backend> {
    stock: &'static Stock<B>,
    held: Option<Held<B::Piece>>,
    class: usize,
    started: u64,
}

impl<B: Backend> Drop for Back<B> {
    fn drop(&mut self) {
        if let Some(held) = self.held.take() {
            self.stock.came_back(held, self.class, self.started);
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl<B: Backend> Stock<B> {
    pub(crate) fn new(backend: B, mode: Mode, bound: u64) -> Stock<B> {
        Stock {
            backend,
            mode,
            bound,
            classes: (0..CLASSES).map(|_| Mutex::new(Class::default())).collect(),
            init_locks: (0..CLASSES).map(|_| Mutex::new(())).collect(),
            live: Mutex::new(Vec::new()),
            bytes: AtomicU64::new(0),
            wake: Mutex::new(false),
            woken: Condvar::new(),
            stop: AtomicBool::new(false),
            stats: Stats::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn bytes(&self) -> u64 {
        self.bytes.load(Relaxed)
    }

    fn low_water(i: usize) -> usize {
        (pieces_per_heap(i) / 4).max(1) as usize
    }

    /// Allocates one `DEFAULT` heap for size class `i` if within `self.bound`.
    pub(crate) fn make_heap(&self, i: usize) -> bool {
        let piece = class_bytes(i);
        let n = pieces_per_heap(i);
        let size = piece * n;
        let reserved = self.bytes.fetch_update(Relaxed, Relaxed, |cur| {
            (cur.saturating_add(size) <= self.bound).then_some(cur + size)
        });
        if reserved.is_err() {
            return false;
        }
        let pieces = self.backend.make_heap(piece, n);
        if pieces.is_empty() {
            self.bytes.fetch_sub(size, Relaxed);
            return false;
        }
        let actual = pieces.len() as u64 * piece;
        if actual < size {
            self.bytes.fetch_sub(size - actual, Relaxed);
        }
        let held: Vec<Held<B::Piece>> = {
            let mut live = lock(&self.live);
            pieces
                .into_iter()
                .map(|piece| {
                    if !B::gpu(&piece).is_multiple_of(PLACEMENT) {
                        self.stats.misaligned.fetch_add(1, Relaxed);
                    }
                    live.push(Slot {
                        state: SlotState::Stock,
                        clean: true,
                    });
                    Held {
                        piece,
                        id: (live.len() - 1) as u32,
                    }
                })
                .collect()
        };
        self.stats.heaps.fetch_add(1, Relaxed);
        self.stats.heap_bytes.fetch_add(actual, Relaxed);
        let mut c = lock(&self.classes[i]);
        c.heaps_made += 1;
        c.free.extend(held);
        true
    }

    fn ensure_first_heap(&self, i: usize) {
        if lock(&self.classes[i]).heaps_made > 0 {
            return;
        }
        let _init = lock(&self.init_locks[i]);
        if lock(&self.classes[i]).heaps_made == 0 {
            self.make_heap(i);
        }
    }

    fn nudge(&self) {
        *lock(&self.wake) = true;
        self.woken.notify_one();
    }

    fn pop_clean_sole_owner(&self, i: usize) -> Option<Held<B::Piece>> {
        loop {
            let held = lock(&self.classes[i]).free.pop()?;
            if !B::sole_owner(&held.piece) {
                self.stats.still_referenced.fetch_add(1, Relaxed);
                {
                    let mut live = lock(&self.live);
                    let slot = &mut live[held.id as usize];
                    if slot.state != SlotState::Stock {
                        self.stats.double.fetch_add(1, Relaxed);
                    }
                    slot.state = SlotState::Parked;
                }
                lock(&self.classes[i]).parked.push(held);
                continue;
            }
            return Some(held);
        }
    }

    pub(crate) fn take(&'static self, size: u64) -> Option<OwnedSlab<B>> {
        if self.mode == Mode::Off {
            return None;
        }
        let i = class_of(size)?;
        self.stats.made.fetch_add(1, Relaxed);
        self.stats.made_bytes.fetch_add(size, Relaxed);
        if self.mode == Mode::Report {
            return None;
        }
        let bytes = class_bytes(i);
        let held = match self.pop_clean_sole_owner(i) {
            Some(h) => Some(h),
            None => {
                if lock(&self.classes[i]).heaps_made == 0 {
                    self.ensure_first_heap(i);
                    self.pop_clean_sole_owner(i)
                } else {
                    None
                }
            }
        };
        let Some(held) = held else {
            self.stats.committed.fetch_add(1, Relaxed);
            if self.bytes.load(Relaxed).saturating_add(bytes * pieces_per_heap(i)) > self.bound {
                self.stats.over_bound.fetch_add(1, Relaxed);
            } else {
                self.stats.miss_stock.fetch_add(1, Relaxed);
            }
            self.nudge();
            return None;
        };
        let was_clean = {
            let mut live = lock(&self.live);
            let slot = &mut live[held.id as usize];
            if slot.state != SlotState::Stock {
                self.stats.double.fetch_add(1, Relaxed);
            }
            let clean = slot.clean;
            slot.state = SlotState::Out;
            slot.clean = false;
            clean
        };
        if self.mode == Mode::Verify {
            self.stats.zero_checked.fetch_add(1, Relaxed);
            if !was_clean {
                self.stats.not_zero.fetch_add(1, Relaxed);
            }
        }
        self.stats.live_bytes.fetch_add(bytes, Relaxed);
        self.stats.served.fetch_add(1, Relaxed);
        if lock(&self.classes[i]).free.len() <= Self::low_water(i) {
            self.nudge();
        }
        Some(OwnedSlab {
            stock: self,
            held: Some(held),
            class: i,
        })
    }

    fn return_held(&self, held: Held<B::Piece>, class: usize) {
        {
            let mut live = lock(&self.live);
            let slot = &mut live[held.id as usize];
            if slot.state != SlotState::Out {
                self.stats.double.fetch_add(1, Relaxed);
            }
            slot.state = SlotState::Parked;
            slot.clean = false;
        }
        self.stats.live_bytes.fetch_sub(class_bytes(class), Relaxed);
        self.stats.returned.fetch_add(1, Relaxed);
        lock(&self.classes[class]).parked.push(held);
        self.nudge();
    }

    #[cfg(test)]
    pub(crate) fn give_back(&self, mut slab: OwnedSlab<B>) {
        if let Some(held) = slab.held.take() {
            self.return_held(held, slab.class);
        }
    }

    fn came_back(&self, held: Held<B::Piece>, class: usize, started: u64) {
        let (finished, _) = self.backend.submissions();
        if finished < started {
            self.stats.back_early.fetch_add(1, Relaxed);
        }
        if !B::sole_owner(&held.piece) {
            self.stats.parked.fetch_add(1, Relaxed);
            lock(&self.classes[class]).parked.push(held);
            return;
        }
        {
            let mut live = lock(&self.live);
            let slot = &mut live[held.id as usize];
            if slot.state != SlotState::Parked {
                self.stats.double.fetch_add(1, Relaxed);
            }
            slot.state = SlotState::Stock;
            slot.clean = false;
        }
        self.stats.given_back.fetch_add(1, Relaxed);
        lock(&self.classes[class]).dirty.push(held);
        self.nudge();
    }

    pub(crate) fn turn(&'static self) {
        let mut dirty_batch: Vec<(usize, Held<B::Piece>)> = Vec::new();
        for i in 0..CLASSES {
            let dirty = std::mem::take(&mut lock(&self.classes[i]).dirty);
            for h in dirty {
                dirty_batch.push((i, h));
            }
        }
        if !dirty_batch.is_empty() {
            let refs: Vec<(&B::Piece, u64)> = dirty_batch
                .iter()
                .map(|(i, h)| (&h.piece, class_bytes(*i)))
                .collect();
            if self.backend.zero_batch(&refs) {
                {
                    let mut live = lock(&self.live);
                    for (_, h) in &dirty_batch {
                        live[h.id as usize].clean = true;
                    }
                }
                self.stats.zeroed.fetch_add(dirty_batch.len() as u64, Relaxed);
                for (i, h) in dirty_batch {
                    lock(&self.classes[i]).free.push(h);
                }
            } else {
                self.stats.zero_failed.fetch_add(dirty_batch.len() as u64, Relaxed);
                for (i, h) in dirty_batch {
                    lock(&self.classes[i]).dirty.push(h);
                }
            }
        }
        for i in 0..CLASSES {
            let free_again: Vec<Held<B::Piece>> = {
                let mut c = lock(&self.classes[i]);
                if c.parked.is_empty() {
                    Vec::new()
                } else {
                    let (go, stay): (Vec<_>, Vec<_>) =
                        std::mem::take(&mut c.parked).into_iter().partition(|h| B::sole_owner(&h.piece));
                    c.parked = stay;
                    go
                }
            };
            if !free_again.is_empty() {
                let (_, started) = self.backend.submissions();
                for held in free_again {
                    self.stats.unparked.fetch_add(1, Relaxed);
                    self.backend.retire(Back {
                        stock: self,
                        held: Some(held),
                        class: i,
                        started,
                    });
                }
            }
            let (touched, stock) = {
                let c = lock(&self.classes[i]);
                (c.heaps_made > 0, c.free.len() + c.dirty.len())
            };
            if touched && stock <= Self::low_water(i) {
                self.make_heap(i);
            }
        }
    }

    pub(crate) fn run(&'static self) {
        while !self.stop.load(Relaxed) {
            {
                let mut woken = lock(&self.wake);
                if !*woken {
                    woken = self
                        .woken
                        .wait_timeout(woken, Duration::from_millis(50))
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
                *woken = false;
            }
            self.turn();
        }
    }

    #[cfg(test)]
    pub(crate) fn stop(&self) {
        self.stop.store(true, Relaxed);
        self.nudge();
    }

    #[cfg(test)]
    pub(crate) fn counts(&self, i: usize) -> (usize, usize, usize) {
        let c = lock(&self.classes[i]);
        (c.free.len(), c.dirty.len(), c.parked.len())
    }
}

pub(crate) struct D3d12;

pub(crate) struct Piece {
    resource: ID3D12Resource,
    gpu: u64,
}

unsafe impl Send for Piece {}

impl Piece {
    pub(crate) fn resource(&self) -> &ID3D12Resource {
        &self.resource
    }
}

struct OwnedZeroer {
    queue: ID3D12CommandQueue,
    alloc: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    fence_val: u64,
    signalled: bool,
    event: HANDLE,
    zero_src: ID3D12Resource,
}

unsafe impl Send for OwnedZeroer {}

impl Drop for OwnedZeroer {
    fn drop(&mut self) {
        if !self.event.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.event);
            }
        }
    }
}

impl OwnedZeroer {
    fn create() -> Option<Self> {
        let host = crate::host::host()?;
        unsafe {
            let queue: ID3D12CommandQueue = host
                .device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_COPY,
                    ..Default::default()
                })
                .ok()?;
            let alloc: ID3D12CommandAllocator =
                host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY).ok()?;
            let list: ID3D12GraphicsCommandList =
                host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &alloc, None).ok()?;
            list.Close().ok()?;
            let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
            let event = CreateEventW(None, false, false, None).ok()?;
            let zero_src = host.owned_title_buffer(CLASSES as u64 * STEP, None)?;
            crate::host::name(&zero_src, || "owned slabs standing zero source".to_owned());
            Some(Self {
                queue,
                alloc,
                list,
                fence,
                fence_val: 0,
                signalled: true,
                event,
                zero_src,
            })
        }
    }

    fn settled(&mut self) -> bool {
        unsafe {
            if !self.signalled {
                if self.queue.Signal(&self.fence, self.fence_val).is_err() {
                    return false;
                }
                self.signalled = true;
            }
            self.fence.GetCompletedValue() >= self.fence_val
        }
    }

    fn zero_batch(&mut self, items: &[(&Piece, u64)]) -> bool {
        if items.is_empty() {
            return true;
        }
        if !self.settled() {
            return false;
        }
        unsafe {
            if self.alloc.Reset().is_err() || self.list.Reset(&self.alloc, None).is_err() {
                return false;
            }
            for &(piece, bytes) in items {
                self.list.CopyBufferRegion(&piece.resource, 0, &self.zero_src, 0, bytes);
            }
            if self.list.Close().is_err() {
                return false;
            }
            let Ok(cmd) = self.list.cast::<ID3D12CommandList>() else {
                return false;
            };
            self.queue.ExecuteCommandLists(&[Some(cmd)]);
            self.fence_val += 1;
            self.signalled = self.queue.Signal(&self.fence, self.fence_val).is_ok();
            if !self.signalled {
                return false;
            }
            if self.fence.SetEventOnCompletion(self.fence_val, self.event).is_err() {
                return false;
            }
            if WaitForSingleObject(self.event, 10_000) != WAIT_OBJECT_0 {
                return false;
            }
            self.fence.GetCompletedValue() >= self.fence_val
        }
    }
}

fn zeroer() -> Option<&'static Mutex<OwnedZeroer>> {
    static Z: OnceLock<Option<Mutex<OwnedZeroer>>> = OnceLock::new();
    Z.get_or_init(|| OwnedZeroer::create().map(Mutex::new)).as_ref()
}

impl Backend for D3d12 {
    type Piece = Piece;

    fn make_heap(&self, piece_bytes: u64, count: u64) -> Vec<Piece> {
        let Some(host) = crate::host::host() else {
            return Vec::new();
        };
        let Ok(device10) = host.device.cast::<ID3D12Device10>() else {
            return Vec::new();
        };
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: piece_bytes * count,
            Properties: D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            Alignment: PLACEMENT,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let mut heap: Option<ID3D12Heap> = None;
        let made = unsafe { host.device.CreateHeap(&desc, &mut heap) };
        let Some(heap) = made.as_ref().ok().and(heap) else {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(error = ?made.err(), "LARP_OWNED_SLABS: a standing DEFAULT heap could not be made")
            });
            return Vec::new();
        };
        crate::hostmem::heap(crate::hostmem::Pool::Copies, &heap);
        crate::host::name(&heap, || "owned copy slabs (DEFAULT)".to_owned());
        let rd = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: piece_bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut pieces = Vec::with_capacity(count as usize);
        for k in 0..count {
            let mut r: Option<ID3D12Resource> = None;
            let placed = unsafe {
                device10.CreatePlacedResource2(
                    &heap,
                    k * piece_bytes,
                    &rd,
                    D3D12_BARRIER_LAYOUT_UNDEFINED,
                    None,
                    None,
                    &mut r,
                )
            };
            let Some(resource) = placed.ok().and(r) else {
                break;
            };
            if !crate::poolheap::hold(&resource, &heap) {
                break;
            }
            let gpu = unsafe { resource.GetGPUVirtualAddress() };
            pieces.push(Piece { resource, gpu });
        }
        pieces
    }

    fn gpu(piece: &Piece) -> u64 {
        piece.gpu
    }

    fn sole_owner(piece: &Piece) -> bool {
        crate::host::references(&piece.resource) == 1
    }

    fn retire(&self, back: Back<D3d12>) {
        crate::host::retire(back);
    }

    fn submissions(&self) -> (u64, u64) {
        (crate::host::finished(), crate::host::started())
    }

    fn zero_batch(&self, items: &[(&Piece, u64)]) -> bool {
        let Some(z) = zeroer() else {
            return false;
        };
        lock(z).zero_batch(items)
    }
}

pub(crate) type HostOwnedSlab = OwnedSlab<D3d12>;

fn running(boot: Mode, live: bool) -> Option<Mode> {
    match boot {
        Mode::Report => Some(Mode::Report),
        Mode::Verify => live.then_some(Mode::Verify),
        Mode::On | Mode::Off => live.then_some(Mode::On),
    }
}

fn hands_out_now() -> bool {
    running(mode(), larp_core::opts::LiveCpuOpts::owned_slabs()).is_some()
}

static STOCK: OnceLock<Option<&'static Stock<D3d12>>> = OnceLock::new();

fn stock() -> Option<&'static Stock<D3d12>> {
    *STOCK.get_or_init(|| {
        let Some(m) = running(mode(), true) else {
            return None;
        };
        let s: &'static Stock<D3d12> = Box::leak(Box::new(Stock::new(D3d12, m, bound())));
        if m != Mode::Report
            && let Err(e) = std::thread::Builder::new()
                .name("larp-owned-slabs".into())
                .spawn(move || s.run())
        {
            tracing::warn!(error = %e, "LARP_OWNED_SLABS: no worker thread; copies are committed as before");
            return None;
        }
        Some(s)
    })
}

pub(crate) fn take(size: u64) -> Option<HostOwnedSlab> {
    if !hands_out_now() {
        return None;
    }
    stock()?.take(size)
}

pub(crate) fn line() {
    static LINES: AtomicU64 = AtomicU64::new(0);
    let Some(&Some(s)) = STOCK.get() else {
        return;
    };
    if LINES.fetch_add(1, Relaxed) % 5 != 4 {
        return;
    }
    let t = &s.stats;
    let g = |a: &AtomicU64| a.load(Relaxed);
    tracing::info!(
        "owned slabs (LARP_OWNED_SLABS={:?}) since the start: GPU-owned copies <= 1 MiB asked {} ({:.1} MB); served \
         from slabs {} (CreateCommittedResource avoided), committed as before {} (stock empty {}, over the {} MB \
         bound {}); heaps {} ({:.1} MB, live {:.1} MB); returned {}, given back {}, GPU-zeroed {}, zero failed {}, \
         parked again {}; must be zero: double hand-outs {}, back before its submissions {}, unzeroed at hand-out {} \
         of {} checked, misaligned {}; still referenced at hand-out {}",
        s.mode,
        g(&t.made),
        g(&t.made_bytes) as f64 / 1048576.0,
        g(&t.served),
        g(&t.committed),
        g(&t.miss_stock),
        s.bound >> 20,
        g(&t.over_bound),
        g(&t.heaps),
        g(&t.heap_bytes) as f64 / 1048576.0,
        g(&t.live_bytes) as f64 / 1048576.0,
        g(&t.returned),
        g(&t.given_back),
        g(&t.zeroed),
        g(&t.zero_failed),
        g(&t.parked),
        g(&t.double),
        g(&t.back_early),
        g(&t.not_zero),
        g(&t.zero_checked),
        g(&t.misaligned),
        g(&t.still_referenced),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    struct FakePiece {
        buf: Mutex<Vec<u8>>,
        gpu: u64,
        refs: Arc<AtomicU64>,
    }

    struct Fake {
        finished: AtomicU64,
        started: AtomicU64,
        retired: Mutex<Vec<Back<Fake>>>,
        next_gpu: AtomicU64,
        refuse: AtomicBool,
        fail_zero: AtomicBool,
    }

    impl Fake {
        fn new() -> Self {
            Self {
                finished: AtomicU64::new(0),
                started: AtomicU64::new(0),
                retired: Mutex::new(Vec::new()),
                next_gpu: AtomicU64::new(0x2000_0000),
                refuse: AtomicBool::new(false),
                fail_zero: AtomicBool::new(false),
            }
        }

        fn finish(&self, n: u64) {
            self.finished.store(n, Relaxed);
            let mut rest = Vec::new();
            let items = std::mem::take(&mut *lock(&self.retired));
            for item in items {
                if item.started <= n {
                    drop(item);
                } else {
                    rest.push(item);
                }
            }
            lock(&self.retired).extend(rest);
        }
    }

    impl Backend for Fake {
        type Piece = FakePiece;

        fn make_heap(&self, piece_bytes: u64, count: u64) -> Vec<FakePiece> {
            if self.refuse.load(Relaxed) {
                return Vec::new();
            }
            (0..count)
                .map(|_| {
                    let gpu = self.next_gpu.fetch_add(piece_bytes, Relaxed);
                    FakePiece {
                        buf: Mutex::new(vec![0u8; piece_bytes as usize]),
                        gpu,
                        refs: Arc::new(AtomicU64::new(1)),
                    }
                })
                .collect()
        }

        fn gpu(piece: &FakePiece) -> u64 {
            piece.gpu
        }

        fn sole_owner(piece: &FakePiece) -> bool {
            piece.refs.load(Relaxed) == 1
        }

        fn retire(&self, back: Back<Fake>) {
            if self.finished.load(Relaxed) >= back.started {
                drop(back);
            } else {
                lock(&self.retired).push(back);
            }
        }

        fn submissions(&self) -> (u64, u64) {
            (self.finished.load(Relaxed), self.started.load(Relaxed))
        }

        fn zero_batch(&self, items: &[(&FakePiece, u64)]) -> bool {
            if self.fail_zero.load(Relaxed) {
                return false;
            }
            for &(p, bytes) in items {
                lock(&p.buf)[..bytes as usize].fill(0);
            }
            true
        }
    }

    fn stock(mode: Mode, bound_mb: u64) -> &'static Stock<Fake> {
        Box::leak(Box::new(Stock::new(Fake::new(), mode, bound_mb << 20)))
    }

    #[test]
    fn classes_cover_64k_to_1mib_inclusive() {
        assert_eq!(class_of(0), None);
        assert_eq!(class_of(1), None);
        assert_eq!(class_of(64 << 10), Some(0));
        assert_eq!(class_of(1 << 20), Some(CLASSES - 1));
        assert_eq!(class_of((1 << 20) + (64 << 10)), None);
        assert_eq!(class_bytes(0), 64 << 10);
        assert_eq!(class_bytes(CLASSES - 1), 1 << 20);
        assert_eq!(pieces_per_heap(0), 64);
        assert_eq!(pieces_per_heap(CLASSES - 1), 4);
    }

    #[test]
    fn lazy_first_heap_avoids_allocating_unused_classes_and_serves_first_ask() {
        let s = stock(Mode::On, 64);
        assert_eq!(s.bytes(), 0);
        let slab = s.take(1 << 20).expect("first 1 MiB ask lazily initializes its class heap");
        assert_eq!(slab.bytes(), 1 << 20);
        assert_eq!(s.stats.heaps.load(Relaxed), 1);
        assert_eq!(s.stats.heap_bytes.load(Relaxed), 4 << 20);
        assert_eq!(s.stats.live_bytes.load(Relaxed), 1 << 20);
        assert_eq!(s.stats.committed.load(Relaxed), 0);
        s.give_back(slab);
        assert_eq!(s.stats.live_bytes.load(Relaxed), 0);
    }

    #[test]
    fn dropping_owned_slab_returns_it_without_explicit_give_back() {
        let s = stock(Mode::Verify, 32);
        let slab = s.take(64 << 10).unwrap();
        drop(slab);
        assert_eq!(s.counts(0), (63, 0, 1));
        s.turn();
        assert_eq!(s.counts(0), (63, 1, 0));
        s.turn();
        assert_eq!(s.counts(0), (64, 0, 0));
        assert_eq!(s.stats.double.load(Relaxed), 0);
        assert_eq!(s.stats.zeroed.load(Relaxed), 1);
    }

    #[test]
    fn parked_piece_waits_for_sole_owner_and_retirement_before_zero_and_reuse() {
        let s = stock(Mode::Verify, 32);
        let slab = s.take(64 << 10).unwrap();
        let refs = slab.piece().refs.clone();
        lock(&slab.piece().buf).fill(0xA5);
        refs.store(2, Relaxed);
        s.backend.started.store(5, Relaxed);
        s.give_back(slab);
        s.turn();
        assert_eq!(s.counts(0), (63, 0, 1));
        refs.store(1, Relaxed);
        s.turn();
        // Retired behind submission 5, not finished yet.
        assert_eq!(s.counts(0), (63, 0, 0));
        s.backend.finish(5);
        assert_eq!(s.counts(0), (63, 1, 0));
        s.turn();
        assert_eq!(s.counts(0), (64, 0, 0));
        assert_eq!(s.stats.double.load(Relaxed), 0);
        assert_eq!(s.stats.back_early.load(Relaxed), 0);
        assert_eq!(s.stats.not_zero.load(Relaxed), 0);
    }

    #[test]
    fn failed_gpu_zero_never_returns_dirty_piece_to_free_list() {
        let s = stock(Mode::Verify, 32);
        let slab = s.take(64 << 10).unwrap();
        lock(&slab.piece().buf).fill(0xCC);
        s.give_back(slab);
        s.turn();
        assert_eq!(s.counts(0), (63, 1, 0));
        s.backend.fail_zero.store(true, Relaxed);
        s.turn();
        assert_eq!(s.counts(0), (63, 1, 0));
        assert_eq!(s.stats.zero_failed.load(Relaxed), 1);
        s.backend.fail_zero.store(false, Relaxed);
        s.turn();
        assert_eq!(s.counts(0), (64, 0, 0));
    }

    #[test]
    fn bound_caps_total_vram_and_report_never_serves() {
        let r = stock(Mode::Report, 32);
        assert!(r.take(64 << 10).is_none());
        assert_eq!(r.stats.made.load(Relaxed), 1);
        assert_eq!(r.stats.heaps.load(Relaxed), 0);

        let b = stock(Mode::On, 4);
        let mut held = Vec::new();
        for _ in 0..70 {
            if let Some(s) = b.take(64 << 10) {
                held.push(s);
            }
        }
        assert_eq!(held.len(), 64);
        assert_eq!(b.bytes(), 4 << 20);
        assert_eq!(b.stats.over_bound.load(Relaxed), 6);
    }

    #[test]
    fn the_live_slot_gates_owned_slabs_while_report_keeps_counting() {
        assert_eq!(running(Mode::Off, false), None);
        assert_eq!(running(Mode::Off, true), Some(Mode::On));
        assert_eq!(running(Mode::On, true), Some(Mode::On));
        assert_eq!(running(Mode::On, false), None);
        assert_eq!(running(Mode::Verify, true), Some(Mode::Verify));
        assert_eq!(running(Mode::Verify, false), None);
        assert_eq!(running(Mode::Report, true), Some(Mode::Report));
        assert_eq!(running(Mode::Report, false), Some(Mode::Report));

        let _serial = crate::live_test::serial();
        assert_eq!(mode(), Mode::Off);
        assert!(!hands_out_now());
        for (id, on) in [(10u64, true), (11, false), (12, true), (13, false)] {
            crate::live_test::window(id, &format!("LARP-OWNED-SLABS={}", u8::from(on)));
            assert_eq!(hands_out_now(), on, "window {id}");
        }
        assert!(take(64 << 10).is_none());
        assert!(STOCK.get().is_none());
        crate::live_test::window(14, "");
    }

    #[test]
    fn sixteen_thread_churn_keeps_zero_double_and_zero_unzeroed_handouts() {
        let s = stock(Mode::Verify, 64);
        s.make_heap(0);
        struct Stop(&'static Stock<Fake>, Option<std::thread::JoinHandle<()>>);
        impl Drop for Stop {
            fn drop(&mut self) {
                self.0.stop();
                if let Some(h) = self.1.take() {
                    let _ = h.join();
                }
            }
        }
        let worker = std::thread::spawn(move || s.run());
        let _stop = Stop(s, Some(worker));
        std::thread::scope(|scope| {
            for t in 0..16u8 {
                scope.spawn(move || {
                    for iter in 0..600u32 {
                        let size = (((iter + u32::from(t)) % 4) as u64 + 1) * STEP;
                        if let Some(slab) = s.take(size) {
                            let mut buf = lock(&slab.piece().buf);
                            assert!(buf.iter().all(|&b| b == 0), "non-zero owned slab handed out");
                            buf[0] = t.wrapping_add(1);
                            drop(buf);
                            drop(slab);
                        }
                        if iter % 50 == 0 {
                            let next = s.backend.started.fetch_add(1, Relaxed) + 1;
                            s.backend.finish(next);
                        }
                    }
                });
            }
        });
        let next = s.backend.started.fetch_add(1, Relaxed) + 1;
        s.backend.finish(next);
        assert_eq!(s.stats.double.load(Relaxed), 0);
        assert_eq!(s.stats.not_zero.load(Relaxed), 0);
        assert_eq!(s.stats.back_early.load(Relaxed), 0);
        assert!(s.stats.served.load(Relaxed) > 0);
    }
}

#[cfg(test)]
mod d3d12_tests {
    use super::*;
    use std::time::Instant;

    fn d3d12_stock(mode: Mode, bound_mb: u64) -> &'static Stock<D3d12> {
        Box::leak(Box::new(Stock::new(D3d12, mode, bound_mb << 20)))
    }

    fn execute_and_wait(
        device: &ID3D12Device,
        queue: &ID3D12CommandQueue,
        list: &ID3D12GraphicsCommandList,
    ) {
        unsafe {
            list.Close().expect("close command list");
            let cmd: ID3D12CommandList = list.cast().expect("cast ID3D12CommandList");
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("CreateFence");
            let event = CreateEventW(None, false, false, None).expect("CreateEventW");
            queue.ExecuteCommandLists(&[Some(cmd)]);
            queue.Signal(&fence, 1).expect("Signal");
            fence.SetEventOnCompletion(1, event).expect("SetEventOnCompletion");
            let waited = WaitForSingleObject(event, 10_000);
            let _ = CloseHandle(event);
            assert_eq!(waited, WAIT_OBJECT_0, "D3D12 fence wait timed out");
            assert_eq!(fence.GetCompletedValue(), 1);
            device.GetDeviceRemovedReason().expect("device removed after submit");
        }
    }

    fn gpu_readback(
        device: &ID3D12Device,
        queue: &ID3D12CommandQueue,
        host: &crate::host::Host,
        src: &ID3D12Resource,
        bytes_len: usize,
    ) -> Vec<u8> {
        let rb_heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };
        let rb_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes_len as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..Default::default()
        };
        let mut rb: Option<ID3D12Resource> = None;
        unsafe {
            device
                .CreateCommittedResource(&rb_heap, D3D12_HEAP_FLAG_NONE, &rb_desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut rb)
                .expect("CreateCommittedResource READBACK");
        }
        let rb = rb.unwrap();
        let list = host.new_list().expect("Host::new_list");
        unsafe {
            list.list.CopyBufferRegion(&rb, 0, src, 0, bytes_len as u64);
        }
        execute_and_wait(device, queue, &list.list);
        let mut ptr = std::ptr::null_mut();
        unsafe {
            rb.Map(0, None, Some(&mut ptr)).expect("Map readback");
        }
        let out = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), bytes_len) }.to_vec();
        unsafe {
            rb.Unmap(0, None);
        }
        out
    }

    #[test]
    fn d3d12_owned_slab_places_copies_reads_back_and_recycles_cleanly() {
        let Some(host) = crate::host::host() else {
            eprintln!("skip: no D3D12 adapter available");
            return;
        };

        let s = d3d12_stock(Mode::Verify, 32);
        let slab = s.take(64 << 10).expect("take 64 KiB DEFAULT slab");
        let gpu = D3d12::gpu(slab.piece());
        let bytes_len = slab.bytes() as usize;
        eprintln!(
            "D3D12 ownedslab0 gpu={gpu:#x} (mod64k={}, mod4k={}) heaps={} misaligned_64k={}",
            gpu % PLACEMENT,
            gpu % 4096,
            s.stats.heaps.load(Relaxed),
            s.stats.misaligned.load(Relaxed),
        );
        assert_eq!(gpu % 4096, 0, "D3D12 DEFAULT GPU VA must be at least 4 KiB aligned");
        assert_eq!(
            crate::host::references(slab.piece().resource()),
            1,
            "sole owner of newly taken DEFAULT slab must have COM refcount 1"
        );

        let queue: ID3D12CommandQueue = unsafe {
            host.device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .expect("CreateCommandQueue")
        };

        // 1. Fresh DEFAULT placed buffer must read zero on GPU.
        let initial = gpu_readback(&host.device, &queue, host, slab.piece().resource(), bytes_len);
        assert!(initial.iter().all(|&b| b == 0), "fresh DEFAULT placed buffer must read zero");

        // 2. Upload deterministic pattern into DEFAULT placed buffer via CopyBufferRegion + fence.
        let up_heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            ..Default::default()
        };
        let up_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes_len as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..Default::default()
        };
        let mut upload: Option<ID3D12Resource> = None;
        unsafe {
            host.device
                .CreateCommittedResource(&up_heap, D3D12_HEAP_FLAG_NONE, &up_desc, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut upload)
                .expect("CreateCommittedResource UPLOAD");
        }
        let upload = upload.unwrap();
        let expected: Vec<u8> = (0..bytes_len).map(|i| ((i * 131 + 17) & 0xff) as u8).collect();
        let mut up_ptr = std::ptr::null_mut();
        unsafe {
            upload.Map(0, None, Some(&mut up_ptr)).expect("Map upload");
            std::ptr::copy_nonoverlapping(expected.as_ptr(), up_ptr.cast(), bytes_len);
            upload.Unmap(0, None);
        }
        let list = host.new_list().expect("Host::new_list");
        unsafe {
            list.list.CopyBufferRegion(slab.piece().resource(), 0, &upload, 0, bytes_len as u64);
        }
        execute_and_wait(&host.device, &queue, &list.list);

        // 3. Readback and verify exact pattern match on DEFAULT placed UAV buffer.
        let got = gpu_readback(&host.device, &queue, host, slab.piece().resource(), bytes_len);
        assert_eq!(got, expected, "GPU CopyBufferRegion readback mismatch on DEFAULT placed slab");

        // 4. Simulate Shadow / HostHeap holding an extra COM reference; piece must stay parked.
        let held_ref = slab.piece().resource().clone();
        assert_eq!(crate::host::references(slab.piece().resource()), 2);
        drop(slab);
        assert_eq!(s.counts(0), (63, 0, 1));
        s.turn();
        assert_eq!(s.counts(0), (63, 0, 1), "held COM ref must prevent unpark");

        // 5. Drop COM ref -> turn() unparks + retires -> turn() GPU-zeroes via COPY queue -> re-take must be all zeros!
        drop(held_ref);
        s.turn();
        assert_eq!(s.counts(0), (63, 1, 0), "unparked & retired piece should move to dirty");
        s.turn();
        assert_eq!(s.counts(0), (64, 0, 0), "GPU zero_batch should move dirty piece back to free");

        let slab2 = s.take(64 << 10).expect("re-take recycled 64 KiB DEFAULT slab");
        assert_eq!(crate::host::references(slab2.piece().resource()), 1);
        let recycled = gpu_readback(&host.device, &queue, host, slab2.piece().resource(), bytes_len);
        assert!(
            recycled.iter().all(|&b| b == 0),
            "recycled DEFAULT slab must be GPU-zeroed before reuse"
        );
        drop(slab2);

        assert_eq!(s.stats.double.load(Relaxed), 0);
        assert_eq!(s.stats.back_early.load(Relaxed), 0);
        assert_eq!(s.stats.not_zero.load(Relaxed), 0);
        assert_eq!(s.stats.zero_failed.load(Relaxed), 0);
        assert!(s.stats.zero_checked.load(Relaxed) >= 2);
        assert!(s.stats.zeroed.load(Relaxed) >= 1);
    }

    #[test]
    fn d3d12_zeroer_submits_nothing_while_its_last_batch_has_not_finished() {
        let Some(host) = crate::host::host() else {
            eprintln!("skip: no D3D12 adapter available");
            return;
        };
        let mut z = OwnedZeroer::create().expect("OwnedZeroer::create");
        let resource = host.owned_title_buffer(STEP, None).expect("owned_title_buffer");
        let piece = Piece {
            gpu: unsafe { resource.GetGPUVirtualAddress() },
            resource,
        };
        assert!(z.zero_batch(&[(&piece, STEP)]));
        let gate: ID3D12Fence = unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.expect("CreateFence");
        unsafe {
            z.queue.Wait(&gate, 1).expect("queue Wait");
            z.fence_val += 1;
            z.queue.Signal(&z.fence, z.fence_val).expect("queue Signal");
        }
        let pending = z.fence_val;
        assert!(unsafe { z.fence.GetCompletedValue() } < pending);
        let started = Instant::now();
        assert!(!z.zero_batch(&[(&piece, STEP)]));
        assert_eq!(z.fence_val, pending, "a batch was recorded and submitted while the last one had not finished");
        assert!(started.elapsed() < Duration::from_secs(5));
        unsafe { gate.Signal(1) }.expect("gate Signal");
        let deadline = Instant::now() + Duration::from_secs(10);
        while unsafe { z.fence.GetCompletedValue() } < pending {
            assert!(Instant::now() < deadline, "the gated batch never finished");
            std::thread::yield_now();
        }
        assert!(z.zero_batch(&[(&piece, STEP)]));
        assert_eq!(z.fence_val, pending + 1);
        assert_eq!(unsafe { z.fence.GetCompletedValue() }, pending + 1);
        unsafe { host.device.GetDeviceRemovedReason() }.expect("device removed");
    }

    #[test]
    #[ignore = "D3D12 benchmark"]
    fn d3d12_bench_committed_vs_owned_slab() {
        let Some(host) = crate::host::host() else {
            eprintln!("skip: no D3D12 adapter available");
            return;
        };
        let Ok(device10) = host.device.cast::<ID3D12Device10>() else {
            eprintln!("skip: no ID3D12Device10");
            return;
        };

        let default_heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };

        for (class_idx, size) in [(0usize, 64u64 << 10), (3usize, 256u64 << 10)] {
            let desc = D3D12_RESOURCE_DESC1 {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: size,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };

            for _ in 0..16 {
                let mut r: Option<ID3D12Resource> = None;
                unsafe {
                    device10
                        .CreateCommittedResource3(
                            &default_heap,
                            D3D12_HEAP_FLAG_NONE,
                            &desc,
                            D3D12_BARRIER_LAYOUT_UNDEFINED,
                            None,
                            None,
                            None,
                            &mut r,
                        )
                        .expect("CreateCommittedResource3 warmup");
                    let _ = r.as_ref().unwrap().GetGPUVirtualAddress();
                }
            }

            const N: usize = 512;
            let t0 = Instant::now();
            for _ in 0..N {
                let mut r: Option<ID3D12Resource> = None;
                unsafe {
                    device10
                        .CreateCommittedResource3(
                            &default_heap,
                            D3D12_HEAP_FLAG_NONE,
                            &desc,
                            D3D12_BARRIER_LAYOUT_UNDEFINED,
                            None,
                            None,
                            None,
                            &mut r,
                        )
                        .expect("CreateCommittedResource3 bench");
                    std::hint::black_box(r.as_ref().unwrap().GetGPUVirtualAddress());
                }
                drop(r);
            }
            let committed_us = t0.elapsed().as_secs_f64() * 1e6 / N as f64;

            let s = d3d12_stock(Mode::On, 512);
            let per = pieces_per_heap(class_idx) as usize;
            let needed_heaps = (N / per) + 1;
            for _ in 0..needed_heaps {
                assert!(s.make_heap(class_idx), "bench make_heap failed");
            }

            for _ in 0..16 {
                let slab = s.take(size).expect("warmup slab");
                std::hint::black_box(D3d12::gpu(slab.piece()));
                drop(slab);
            }
            s.turn();
            s.turn();

            let mut held = Vec::with_capacity(N);
            let t1 = Instant::now();
            for _ in 0..N {
                let slab = s.take(size).expect("bench take slab");
                std::hint::black_box(D3d12::gpu(slab.piece()));
                held.push(slab);
            }
            let handout_us = t1.elapsed().as_secs_f64() * 1e6 / N as f64;
            drop(held);
            s.turn();
            s.turn();

            let t2 = Instant::now();
            let mut done = 0usize;
            while done < N {
                let batch = (N - done).min(per);
                for _ in 0..batch {
                    let slab = s.take(size).expect("cycle take slab");
                    std::hint::black_box(D3d12::gpu(slab.piece()));
                    drop(slab);
                }
                s.turn();
                s.turn();
                done += batch;
            }
            let cycle_us = t2.elapsed().as_secs_f64() * 1e6 / N as f64;

            eprintln!(
                "OWNED_SLABS_D3D12_BENCH size_kib={} n={N} committed_us={committed_us:.3} handout_us={handout_us:.3} cycle_us={cycle_us:.3} speedup_handout={:.2}x speedup_cycle={:.2}x",
                size >> 10,
                committed_us / handout_us,
                committed_us / cycle_us,
            );
        }
    }
}
