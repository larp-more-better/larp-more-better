// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from dasidk/bandaid (dsvk/bandaid) and RicerBoy/DropItLikeItsHot lineage;
// modified 2026-12-10 for larp (see THIRD-PARTY.md).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

pub(crate) const STEP: u64 = 64 << 10;
pub(crate) const CLASSES: usize = 15;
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
    raw.and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(256).clamp(16, 256)
}

pub(crate) fn mode() -> Mode {
    static M: OnceLock<Mode> = OnceLock::new();
    *M.get_or_init(|| {
        let m = parse_mode(std::env::var("LARP_COPY_SLABS").ok().as_deref());
        if m != Mode::Off {
            tracing::info!(
                "LARP_COPY_SLABS={m:?}: host copies under 1 MiB {} (bound {} MB, LARP_COPY_SLABS_MB)",
                if m == Mode::Report { "counted by size class" } else { "cut from standing placed-buffer heaps" },
                bound() >> 20
            );
        }
        m
    })
}

fn bound() -> u64 {
    static B: OnceLock<u64> = OnceLock::new();
    *B.get_or_init(|| parse_bound_mb(std::env::var("LARP_COPY_SLABS_MB").ok().as_deref()) << 20)
}

pub(crate) trait Backend: Send + Sync + 'static {
    type Piece: Send;
    fn make_heap(&self, piece_bytes: u64, count: u64) -> Vec<Self::Piece>;
    fn data(piece: &Self::Piece) -> *mut u8;
    fn gpu(piece: &Self::Piece) -> u64;
    fn sole_owner(piece: &Self::Piece) -> bool;
    fn retire(&self, back: Back<Self>)
    where
        Self: Sized;
    fn submissions(&self) -> (u64, u64);
}

#[derive(Default)]
pub(crate) struct Stats {
    pub(crate) made: AtomicU64,
    pub(crate) made_bytes: AtomicU64,
    pub(crate) served: AtomicU64,
    pub(crate) served_zeroed_here: AtomicU64,
    pub(crate) committed: AtomicU64,
    pub(crate) miss_stock: AtomicU64,
    pub(crate) over_bound: AtomicU64,
    pub(crate) returned: AtomicU64,
    pub(crate) parked: AtomicU64,
    pub(crate) unparked: AtomicU64,
    pub(crate) given_back: AtomicU64,
    pub(crate) zeroed: AtomicU64,
    pub(crate) heaps: AtomicU64,
    pub(crate) heap_bytes: AtomicU64,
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
enum Slot {
    Stock,
    Out,
    Parked,
}

struct Class<P> {
    free: Vec<Held<P>>,
    dirty: Vec<Held<P>>,
    parked: Vec<Held<P>>,
}

pub(crate) struct Stock<B: Backend> {
    backend: B,
    mode: Mode,
    bound: u64,
    classes: Vec<Mutex<Class<B::Piece>>>,
    live: Mutex<Vec<Slot>>,
    bytes: AtomicU64,
    ready: AtomicBool,
    wake: Mutex<bool>,
    woken: Condvar,
    stop: AtomicBool,
    pub(crate) stats: Stats,
}

pub(crate) struct Slab<B: Backend> {
    stock: &'static Stock<B>,
    held: Option<Held<B::Piece>>,
    class: usize,
    data: *mut u8,
}

unsafe impl<B: Backend> Send for Slab<B> {}
unsafe impl<B: Backend> Sync for Slab<B> {}

impl<B: Backend> Slab<B> {
    pub(crate) fn piece(&self) -> &B::Piece {
        &self.held.as_ref().expect("a slab holds its piece until given back").piece
    }

    pub(crate) fn data(&self) -> *mut u8 {
        self.data
    }

    #[cfg(test)]
    pub(crate) fn bytes(&self) -> u64 {
        class_bytes(self.class)
    }
}

impl<B: Backend> Drop for Slab<B> {
    fn drop(&mut self) {
        if let Some(held) = self.held.take() {
            self.stock.return_held(held, self.class);
        }
    }
}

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

fn zero(data: *mut u8, bytes: u64) {
    unsafe { std::ptr::write_bytes(data, 0, bytes as usize) };
}

fn all_zero(data: *mut u8, bytes: u64) -> bool {
    words(data, bytes).iter().all(|&w| w == 0)
}

fn words<'a>(data: *mut u8, bytes: u64) -> &'a [u64] {
    unsafe { std::slice::from_raw_parts(data.cast::<u64>(), (bytes / 8) as usize) }
}

impl<B: Backend> Stock<B> {
    pub(crate) fn new(backend: B, mode: Mode, bound: u64) -> Stock<B> {
        Stock {
            backend,
            mode,
            bound,
            classes: (0..CLASSES).map(|_| Mutex::new(Class { free: Vec::new(), dirty: Vec::new(), parked: Vec::new() })).collect(),
            live: Mutex::new(Vec::new()),
            bytes: AtomicU64::new(0),
            ready: AtomicBool::new(false),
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

    pub(crate) fn make_heap(&self, i: usize) -> bool {
        let piece = class_bytes(i);
        let n = pieces_per_heap(i);
        let size = piece * n;
        if self.bytes.load(Relaxed) + size > self.bound {
            return false;
        }
        let pieces = self.backend.make_heap(piece, n);
        if pieces.is_empty() {
            return false;
        }
        let held: Vec<Held<B::Piece>> = {
            let mut live = lock(&self.live);
            pieces
                .into_iter()
                .map(|piece| {
                    if !B::gpu(&piece).is_multiple_of(PLACEMENT) || !(B::data(&piece) as usize).is_multiple_of(PLACEMENT as usize) {
                        self.stats.misaligned.fetch_add(1, Relaxed);
                    }
                    live.push(Slot::Stock);
                    Held { piece, id: (live.len() - 1) as u32 }
                })
                .collect()
        };
        self.bytes.fetch_add(size, Relaxed);
        self.stats.heaps.fetch_add(1, Relaxed);
        self.stats.heap_bytes.fetch_add(size, Relaxed);
        lock(&self.classes[i]).free.extend(held);
        true
    }

    pub(crate) fn stock_all(&self) {
        for i in 0..CLASSES {
            self.make_heap(i);
        }
        self.ready.store(true, Relaxed);
    }

    fn nudge(&self) {
        *lock(&self.wake) = true;
        self.woken.notify_one();
    }

    pub(crate) fn take(&'static self, size: u64) -> Option<Slab<B>> {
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
        let held = loop {
            let (held, here) = {
                let mut c = lock(&self.classes[i]);
                match c.free.pop() {
                    Some(h) => (Some(h), false),
                    None => (c.dirty.pop(), true),
                }
            };
            let Some(held) = held else { break None };
            if !B::sole_owner(&held.piece) {
                self.stats.still_referenced.fetch_add(1, Relaxed);
                {
                    let mut live = lock(&self.live);
                    if live[held.id as usize] != Slot::Stock {
                        self.stats.double.fetch_add(1, Relaxed);
                    }
                    live[held.id as usize] = Slot::Parked;
                }
                lock(&self.classes[i]).parked.push(held);
                continue;
            }
            if here {
                zero(B::data(&held.piece), bytes);
                self.stats.served_zeroed_here.fetch_add(1, Relaxed);
            }
            break Some(held);
        };
        let Some(held) = held else {
            self.stats.committed.fetch_add(1, Relaxed);
            if self.bytes.load(Relaxed) + bytes * pieces_per_heap(i) > self.bound {
                self.stats.over_bound.fetch_add(1, Relaxed);
            } else if self.ready.load(Relaxed) {
                self.stats.miss_stock.fetch_add(1, Relaxed);
            }
            self.nudge();
            return None;
        };
        {
            let mut live = lock(&self.live);
            if live[held.id as usize] != Slot::Stock {
                self.stats.double.fetch_add(1, Relaxed);
            }
            live[held.id as usize] = Slot::Out;
        }
        let data = B::data(&held.piece);
        if self.mode == Mode::Verify {
            self.stats.zero_checked.fetch_add(1, Relaxed);
            if !all_zero(data, bytes) {
                self.stats.not_zero.fetch_add(1, Relaxed);
            }
        }
        self.stats.served.fetch_add(1, Relaxed);
        if lock(&self.classes[i]).free.len() <= Self::low_water(i) {
            self.nudge();
        }
        Some(Slab { stock: self, held: Some(held), class: i, data })
    }

    fn return_held(&self, held: Held<B::Piece>, class: usize) {
        {
            let mut live = lock(&self.live);
            if live[held.id as usize] != Slot::Out {
                self.stats.double.fetch_add(1, Relaxed);
            }
            live[held.id as usize] = Slot::Parked;
        }
        self.stats.returned.fetch_add(1, Relaxed);
        lock(&self.classes[class]).parked.push(held);
        self.nudge();
    }

    #[cfg(test)]
    pub(crate) fn give_back(&self, mut slab: Slab<B>) {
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
            if live[held.id as usize] != Slot::Parked {
                self.stats.double.fetch_add(1, Relaxed);
            }
            live[held.id as usize] = Slot::Stock;
        }
        self.stats.given_back.fetch_add(1, Relaxed);
        lock(&self.classes[class]).dirty.push(held);
        self.nudge();
    }

    pub(crate) fn turn(&'static self) {
        for i in 0..CLASSES {
            let dirty = std::mem::take(&mut lock(&self.classes[i]).dirty);
            if !dirty.is_empty() {
                for h in &dirty {
                    zero(B::data(&h.piece), class_bytes(i));
                }
                self.stats.zeroed.fetch_add(dirty.len() as u64, Relaxed);
                lock(&self.classes[i]).free.extend(dirty);
            }
            let free_again: Vec<Held<B::Piece>> = {
                let mut c = lock(&self.classes[i]);
                let (go, stay): (Vec<_>, Vec<_>) = std::mem::take(&mut c.parked).into_iter().partition(|h| B::sole_owner(&h.piece));
                c.parked = stay;
                go
            };
            let (_, started) = self.backend.submissions();
            for held in free_again {
                self.stats.unparked.fetch_add(1, Relaxed);
                self.backend.retire(Back { stock: self, held: Some(held), class: i, started });
            }
            let stock = {
                let c = lock(&self.classes[i]);
                c.free.len() + c.dirty.len()
            };
            if stock <= Self::low_water(i) {
                self.make_heap(i);
            }
        }
    }

    pub(crate) fn run(&'static self) {
        self.stock_all();
        while !self.stop.load(Relaxed) {
            {
                let mut woken = lock(&self.wake);
                if !*woken {
                    woken = self.woken.wait_timeout(woken, Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner()).0;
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
    data: *mut u8,
    gpu: u64,
}

unsafe impl Send for Piece {}

impl Piece {
    pub(crate) fn resource(&self) -> &ID3D12Resource {
        &self.resource
    }
}

impl Backend for D3d12 {
    type Piece = Piece;

    fn make_heap(&self, piece_bytes: u64, count: u64) -> Vec<Piece> {
        let Some(host) = crate::host::host() else { return Vec::new() };
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: piece_bytes * count,
            Properties: D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            },
            Alignment: PLACEMENT,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let mut heap: Option<ID3D12Heap> = None;
        let made = unsafe { host.device.CreateHeap(&desc, &mut heap) };
        let Some(heap) = made.as_ref().ok().and(heap) else {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(error = ?made.err(), "LARP_COPY_SLABS: a standing heap could not be made"));
            return Vec::new();
        };
        crate::hostmem::heap(crate::hostmem::Pool::Copies, &heap);
        let mut pieces = Vec::with_capacity(count as usize);
        for k in 0..count {
            let rd = D3D12_RESOURCE_DESC {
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
            let mut r: Option<ID3D12Resource> = None;
            let placed =
                unsafe { host.device.CreatePlacedResource(&heap, k * piece_bytes, &rd, D3D12_RESOURCE_STATE_COMMON, None, &mut r) };
            let Some(resource) = placed.ok().and(r) else { break };
            let mut data = std::ptr::null_mut();
            if unsafe { resource.Map(0, None, Some(&mut data)) }.is_err() {
                break;
            }
            let gpu = unsafe { resource.GetGPUVirtualAddress() };
            pieces.push(Piece { resource, data: data.cast(), gpu });
        }
        pieces
    }

    fn data(piece: &Piece) -> *mut u8 {
        piece.data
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
}

pub(crate) type HostSlab = Slab<D3d12>;

fn running(boot: Mode, live: bool) -> Option<Mode> {
    match boot {
        Mode::Report => Some(Mode::Report),
        Mode::Verify => live.then_some(Mode::Verify),
        Mode::On | Mode::Off => live.then_some(Mode::On),
    }
}

fn hands_out_now() -> bool {
    running(mode(), larp_core::opts::LiveCpuOpts::copy_slabs()).is_some()
}

static STOCK: OnceLock<Option<&'static Stock<D3d12>>> = OnceLock::new();

fn stock() -> Option<&'static Stock<D3d12>> {
    *STOCK.get_or_init(|| {
        let Some(m) = running(mode(), true) else {
            return None;
        };
        let s: &'static Stock<D3d12> = Box::leak(Box::new(Stock::new(D3d12, m, bound())));
        if m != Mode::Report
            && let Err(e) = std::thread::Builder::new().name("larp-copy-slabs".into()).spawn(move || s.run())
        {
            tracing::warn!(error = %e, "LARP_COPY_SLABS: no worker thread; copies are committed as before");
            return None;
        }
        Some(s)
    })
}

pub(crate) fn take(size: u64) -> Option<HostSlab> {
    if !hands_out_now() {
        return None;
    }
    stock()?.take(size)
}

pub(crate) fn line() {
    static LINES: AtomicU64 = AtomicU64::new(0);
    let Some(&Some(s)) = STOCK.get() else { return };
    if LINES.fetch_add(1, Relaxed) % 5 != 4 {
        return;
    }
    let t = &s.stats;
    let g = |a: &AtomicU64| a.load(Relaxed);
    tracing::info!(
        "copy slabs (LARP_COPY_SLABS={:?}) since the start: host copies under 1 MiB asked {} ({:.1} MB); served from \
         slabs {} (CreateCommittedResource avoided; {} zeroed by the asker), committed as before {} (stock empty {}, \
         over the {} MB bound {}); heaps {} ({:.1} MB); returned {}, given back {}, zeroed by the worker {}, parked \
         again {}; must be zero: double hand-outs {}, back before its submissions {}, not zero at hand-out {} of {} \
         checked, misaligned {}; still referenced at hand-out {}",
        s.mode,
        g(&t.made),
        g(&t.made_bytes) as f64 / 1048576.0,
        g(&t.served),
        g(&t.served_zeroed_here),
        g(&t.committed),
        g(&t.miss_stock),
        s.bound >> 20,
        g(&t.over_bound),
        g(&t.heaps),
        g(&t.heap_bytes) as f64 / 1048576.0,
        g(&t.returned),
        g(&t.given_back),
        g(&t.zeroed),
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
    use std::alloc::{Layout, alloc_zeroed};
    use std::sync::Arc;
    use std::sync::atomic::AtomicU32;

    struct Fake {
        gpu_next: AtomicU64,
        finished: AtomicU64,
        started: AtomicU64,
        retired: Mutex<Vec<Back<Fake>>>,
        refuse_heaps: AtomicBool,
    }

    struct FakePiece {
        data: *mut u8,
        gpu: u64,
        refs: Arc<AtomicU32>,
    }

    unsafe impl Send for FakePiece {}

    impl Fake {
        fn new() -> Fake {
            Fake {
                gpu_next: AtomicU64::new(1 << 32),
                finished: AtomicU64::new(0),
                started: AtomicU64::new(0),
                retired: Mutex::new(Vec::new()),
                refuse_heaps: AtomicBool::new(false),
            }
        }
    }

    impl Backend for Fake {
        type Piece = FakePiece;

        fn make_heap(&self, piece_bytes: u64, count: u64) -> Vec<FakePiece> {
            if self.refuse_heaps.load(Relaxed) {
                return Vec::new();
            }
            let layout = Layout::from_size_align((piece_bytes * count) as usize, PLACEMENT as usize).unwrap();
            let base = unsafe { alloc_zeroed(layout) };
            assert!(!base.is_null());
            let gpu = self.gpu_next.fetch_add(piece_bytes * count, Relaxed);
            (0..count)
                .map(|k| FakePiece {
                    data: unsafe { base.add((k * piece_bytes) as usize) },
                    gpu: gpu + k * piece_bytes,
                    refs: Arc::new(AtomicU32::new(1)),
                })
                .collect()
        }

        fn data(piece: &FakePiece) -> *mut u8 {
            piece.data
        }

        fn gpu(piece: &FakePiece) -> u64 {
            piece.gpu
        }

        fn sole_owner(piece: &FakePiece) -> bool {
            piece.refs.load(Relaxed) == 1
        }

        fn retire(&self, back: Back<Fake>) {
            lock(&self.retired).push(back);
        }

        fn submissions(&self) -> (u64, u64) {
            (self.finished.load(Relaxed), self.started.load(Relaxed))
        }
    }

    fn stock(mode: Mode, bound_mb: u64) -> &'static Stock<Fake> {
        Box::leak(Box::new(Stock::new(Fake::new(), mode, bound_mb << 20)))
    }

    fn finish_submissions(s: &'static Stock<Fake>) {
        let started = s.backend.started.load(Relaxed);
        s.backend.finished.store(started, Relaxed);
        let backs = std::mem::take(&mut *lock(&s.backend.retired));
        drop(backs);
    }

    fn recycle(s: &'static Stock<Fake>) {
        s.turn();
        finish_submissions(s);
        s.turn();
    }

    #[test]
    fn the_live_slot_gates_hand_outs_while_report_keeps_counting() {
        assert_eq!(running(Mode::Off, false), None);
        assert_eq!(running(Mode::Off, true), Some(Mode::On));
        assert_eq!(running(Mode::On, true), Some(Mode::On));
        assert_eq!(running(Mode::On, false), None);
        assert_eq!(running(Mode::Verify, true), Some(Mode::Verify));
        assert_eq!(running(Mode::Verify, false), None);
        assert_eq!(running(Mode::Report, true), Some(Mode::Report));
        assert_eq!(running(Mode::Report, false), Some(Mode::Report));
    }

    #[test]
    fn a_live_window_turns_slab_hand_outs_off_and_on_without_making_a_stock_while_off() {
        let _serial = crate::live_test::serial();
        assert_eq!(mode(), Mode::Off);
        assert!(!hands_out_now());
        for (id, on) in [(1u64, true), (2, false), (3, true), (4, false)] {
            crate::live_test::window(id, &format!("LARP-COPY-SLABS={}", u8::from(on)));
            assert_eq!(hands_out_now(), on, "window {id}");
        }
        assert!(take(64 << 10).is_none());
        assert!(STOCK.get().is_none());
        crate::live_test::window(5, "");
    }

    #[test]
    fn classes_are_whole_64k_steps_under_1mib() {
        assert_eq!(class_of(0), None);
        assert_eq!(class_of(4096), None);
        assert_eq!(class_of(64 << 10), Some(0));
        assert_eq!(class_of(960 << 10), Some(14));
        assert_eq!(class_of(1 << 20), None);
        assert_eq!(class_of((64 << 10) + 256), None);
        for i in 0..CLASSES {
            assert_eq!(class_of(class_bytes(i)), Some(i));
            assert!(class_bytes(i).is_multiple_of(PLACEMENT));
            assert!(pieces_per_heap(i) >= 4);
        }
        assert_eq!(PLACEMENT, 64 << 10);
    }

    #[test]
    fn modes_and_bound_parse() {
        assert_eq!(parse_mode(None), Mode::Off);
        assert_eq!(parse_mode(Some("0")), Mode::Off);
        assert_eq!(parse_mode(Some("report")), Mode::Report);
        assert_eq!(parse_mode(Some("verify")), Mode::Verify);
        assert_eq!(parse_mode(Some("1")), Mode::On);
        assert_eq!(parse_bound_mb(None), 256);
        assert_eq!(parse_bound_mb(Some("4096")), 256, "commit is capped at 256 MiB");
        assert_eq!(parse_bound_mb(Some("1")), 16);
        assert_eq!(parse_bound_mb(Some("128")), 128);
    }

    #[test]
    fn every_piece_is_placed_on_64k_with_cpu_and_gpu_addresses_aligned() {
        let s = stock(Mode::Verify, 256);
        s.stock_all();
        let mut slabs = Vec::new();
        for i in 0..CLASSES {
            let n = pieces_per_heap(i);
            for _ in 0..n {
                let slab = s.take(class_bytes(i)).expect("stocked");
                assert!((slab.data() as usize).is_multiple_of(PLACEMENT as usize));
                assert!(Fake::gpu(slab.piece()).is_multiple_of(PLACEMENT));
                assert!(Fake::gpu(slab.piece()).is_multiple_of(256), "CBV alignment");
                assert_eq!(slab.bytes(), class_bytes(i));
                slabs.push(slab);
            }
        }
        let mut ranges: Vec<(usize, usize)> = slabs.iter().map(|s| (s.data() as usize, s.bytes() as usize)).collect();
        ranges.sort();
        for w in ranges.windows(2) {
            assert!(w[0].0 + w[0].1 <= w[1].0, "pieces overlap");
        }
        assert_eq!(s.stats.misaligned.load(Relaxed), 0);
        assert_eq!(s.stats.not_zero.load(Relaxed), 0);
        assert_eq!(s.stats.double.load(Relaxed), 0);
    }

    #[test]
    fn the_bound_caps_committed_heap_bytes_at_256_mib() {
        let s = stock(Mode::On, 256);
        let mut heaps = 0;
        while s.make_heap(0) {
            heaps += 1;
            assert!(heaps < 10_000);
        }
        assert!(s.bytes() <= 256 << 20);
        assert!(s.bytes() + class_bytes(0) * pieces_per_heap(0) > 256 << 20);
        assert_eq!(heaps, (256 << 20) / (class_bytes(0) * pieces_per_heap(0)));
        let mut held = Vec::new();
        while let Some(slab) = s.take(64 << 10) {
            held.push(slab);
        }
        assert_eq!(held.len() as u64, heaps * pieces_per_heap(0));
        assert_eq!(s.stats.over_bound.load(Relaxed), 1);
        s.turn();
        assert!(s.bytes() <= 256 << 20, "the worker never grows past the bound");
    }

    #[test]
    fn a_given_back_piece_waits_for_its_owners_and_submissions_then_comes_back_zeroed() {
        let s = stock(Mode::Verify, 256);
        s.make_heap(3);
        let per = pieces_per_heap(3) as usize;
        let slab = s.take(class_bytes(3)).unwrap();
        unsafe { std::ptr::write_bytes(slab.data(), 0xCD, slab.bytes() as usize) };
        let refs = slab.piece().refs.clone();
        refs.store(2, Relaxed);
        s.backend.started.store(5, Relaxed);
        s.give_back(slab);
        assert_eq!(s.counts(3), (per - 1, 0, 1), "parked while a list or view holds it");
        s.turn();
        assert_eq!(s.counts(3), (per - 1, 0, 1), "still held: stays parked");
        refs.store(1, Relaxed);
        s.turn();
        assert_eq!(lock(&s.backend.retired).len(), 1, "retired behind submission 5");
        assert_eq!(s.counts(3).0, per - 1);
        finish_submissions(s);
        assert_eq!(s.counts(3), (per - 1, 1, 0));
        s.turn();
        assert_eq!(s.counts(3), (per, 0, 0));
        for _ in 0..per {
            let slab = s.take(class_bytes(3)).unwrap();
            assert!(all_zero(slab.data(), slab.bytes()));
        }
        assert_eq!(s.stats.not_zero.load(Relaxed), 0);
        assert_eq!(s.stats.back_early.load(Relaxed), 0);
        assert_eq!(s.stats.double.load(Relaxed), 0);
    }

    #[test]
    fn verify_counts_a_piece_back_before_its_submissions_finished() {
        let s = stock(Mode::Verify, 256);
        s.make_heap(0);
        let slab = s.take(64 << 10).unwrap();
        s.give_back(slab);
        s.backend.started.store(9, Relaxed);
        s.turn();
        let backs = std::mem::take(&mut *lock(&s.backend.retired));
        drop(backs);
        assert_eq!(s.stats.back_early.load(Relaxed), 1);
    }

    #[test]
    fn verify_catches_a_dirty_piece_at_hand_out() {
        let s = stock(Mode::Verify, 256);
        s.make_heap(0);
        let slab = s.take(64 << 10).unwrap();
        let data = slab.data();
        s.give_back(slab);
        recycle(s);
        unsafe { *data.add(100) = 1 };
        let n = pieces_per_heap(0);
        for _ in 0..n {
            let _ = s.take(64 << 10).unwrap();
        }
        assert_eq!(s.stats.not_zero.load(Relaxed), 1);
    }

    #[test]
    fn a_dirty_piece_is_zeroed_by_the_asker_when_the_worker_is_behind() {
        let s = stock(Mode::On, 4);
        s.make_heap(0);
        let n = pieces_per_heap(0);
        let all: Vec<_> = (0..n).map(|_| s.take(64 << 10).unwrap()).collect();
        for slab in &all {
            unsafe { std::ptr::write_bytes(slab.data(), 0xEE, slab.bytes() as usize) };
        }
        for slab in all {
            s.give_back(slab);
        }
        s.turn();
        finish_submissions(s);
        assert_eq!(s.counts(0), (0, n as usize, 0));
        let slab = s.take(64 << 10).unwrap();
        assert!(all_zero(slab.data(), slab.bytes()));
        assert_eq!(s.stats.served_zeroed_here.load(Relaxed), 1);
    }

    #[test]
    fn rollover_grows_a_new_heap_when_stock_runs_low_and_misses_fall_back() {
        let s = stock(Mode::On, 256);
        s.stock_all();
        let i = 7;
        let n = pieces_per_heap(i) as usize;
        let mut held: Vec<_> = (0..n).map(|_| s.take(class_bytes(i)).unwrap()).collect();
        assert!(s.take(class_bytes(i)).is_none(), "empty stock: committed as before");
        assert_eq!(s.stats.miss_stock.load(Relaxed), 1);
        s.turn();
        assert_eq!(s.counts(i).0, n, "the worker made the next heap");
        held.extend((0..n).map(|_| s.take(class_bytes(i)).unwrap()));
        let mut ids: Vec<usize> = held.iter().map(|h| h.data() as usize).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 2 * n);
    }

    #[test]
    fn report_mode_counts_and_never_serves() {
        let s = stock(Mode::Report, 256);
        assert!(s.take(64 << 10).is_none());
        assert!(s.take(2 << 20).is_none());
        assert_eq!(s.stats.made.load(Relaxed), 1);
        assert_eq!(s.stats.served.load(Relaxed), 0);
        assert_eq!(s.bytes(), 0);
    }

    #[test]
    fn a_refused_heap_leaves_copies_committed_as_before() {
        let s = stock(Mode::On, 256);
        s.backend.refuse_heaps.store(true, Relaxed);
        s.stock_all();
        assert!(s.take(64 << 10).is_none());
        assert_eq!(s.bytes(), 0);
    }

    #[test]
    fn sixteen_threads_churn_without_double_hand_outs_or_stale_bytes() {
        let s = stock(Mode::Verify, 16);
        s.stock_all();
        let stop = Arc::new(AtomicBool::new(false));
        let worker = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                while !stop.load(Relaxed) {
                    s.turn();
                    finish_submissions(s);
                    std::thread::yield_now();
                }
            })
        };
        let threads: Vec<_> = (0..16)
            .map(|t| {
                std::thread::spawn(move || {
                    let mut served = 0u64;
                    let mine = u64::from_ne_bytes([(t + 1) as u8; 8]);
                    for r in 0..400u64 {
                        let size = class_bytes(((t as u64 * 7 + r) % 4) as usize);
                        if let Some(slab) = s.take(size) {
                            assert!(all_zero(slab.data(), slab.bytes()), "stale bytes at hand-out");
                            unsafe { std::ptr::write_bytes(slab.data(), (t + 1) as u8, slab.bytes() as usize) };
                            std::thread::yield_now();
                            assert!(words(slab.data(), slab.bytes()).iter().all(|&w| w == mine), "another copy wrote this piece");
                            s.give_back(slab);
                            served += 1;
                        }
                    }
                    served
                })
            })
            .collect();
        let served: u64 = threads.into_iter().map(|h| h.join().unwrap()).sum();
        stop.store(true, Relaxed);
        worker.join().unwrap();
        assert!(served > 1000, "served {served}");
        assert_eq!(s.stats.double.load(Relaxed), 0);
        assert_eq!(s.stats.not_zero.load(Relaxed), 0);
        assert_eq!(s.stats.misaligned.load(Relaxed), 0);
        assert!(s.bytes() <= 16 << 20);
    }

    #[test]
    fn the_worker_thread_stops_cleanly() {
        let s = stock(Mode::On, 32);
        let worker = std::thread::spawn(move || s.run());
        let began = std::time::Instant::now();
        while s.bytes() == 0 && began.elapsed() < Duration::from_secs(5) {
            std::thread::yield_now();
        }
        s.stop();
        worker.join().unwrap();
        assert!(s.bytes() > 0);
    }

    #[test]
    fn still_referenced_at_take_parks_and_recycles_without_false_double() {
        let s = stock(Mode::Verify, 256);
        s.make_heap(0);
        let extra = lock(&s.classes[0]).free.last().unwrap().piece.refs.clone();
        extra.store(2, Relaxed);
        let served = s.take(64 << 10).expect("falls through to the next free piece");
        assert_eq!(s.stats.still_referenced.load(Relaxed), 1);
        extra.store(1, Relaxed);
        s.give_back(served);
        recycle(s);
        assert_eq!(s.stats.double.load(Relaxed), 0, "parking a still-referenced piece at take must not trip double");
        assert_eq!(s.counts(0), (pieces_per_heap(0) as usize, 0, 0));
    }

    #[test]
    fn dropping_a_slab_after_its_cloned_buffer_unparks_on_the_first_turn() {
        struct RefClone(Arc<AtomicU32>);
        impl Drop for RefClone {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Relaxed);
            }
        }
        struct ShadowFieldOrder {
            _buffer: RefClone,
            _slab: Slab<Fake>,
        }
        let s = stock(Mode::Verify, 256);
        s.make_heap(0);
        let per = pieces_per_heap(0) as usize;
        let slab = s.take(64 << 10).unwrap();
        let refs = slab.piece().refs.clone();
        refs.fetch_add(1, Relaxed);
        let holder = ShadowFieldOrder { _buffer: RefClone(refs), _slab: slab };
        drop(holder);
        assert_eq!(s.counts(0), (per - 1, 0, 1), "Drop on Slab parks the piece after _buffer releases its ref");
        s.turn();
        assert_eq!(s.counts(0).2, 0, "first worker turn unparks immediately without stranding on self-reference");
        finish_submissions(s);
        s.turn();
        assert_eq!(s.counts(0), (per, 0, 0));
        assert_eq!(s.stats.double.load(Relaxed), 0);
    }
}

#[cfg(test)]
mod d3d12_tests {
    use super::*;
    use std::time::Instant;
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    use windows::core::Interface;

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

    #[test]
    fn d3d12_backend_places_maps_copies_reads_back_and_recycles_cleanly() {
        let Some(host) = crate::host::host() else {
            eprintln!("skip: no D3D12 adapter available");
            return;
        };

        // Check UMA / Architecture1 + custom heap properties alongside Host::shared_buffer.
        let mut arch = D3D12_FEATURE_DATA_ARCHITECTURE1::default();
        let arch_ok = unsafe {
            host.device.CheckFeatureSupport(
                D3D12_FEATURE_ARCHITECTURE1,
                (&raw mut arch).cast(),
                size_of_val(&arch) as u32,
            )
        }
        .is_ok();
        let custom_rb = unsafe { host.device.GetCustomHeapProperties(0, D3D12_HEAP_TYPE_READBACK) };
        eprintln!(
            "D3D12 arch1 ok={arch_ok} uma={} cache_coherent_uma={} isolated_mmu={} custom_rb=({:?},{:?},{:?})",
            arch.UMA.as_bool(),
            arch.CacheCoherentUMA.as_bool(),
            arch.IsolatedMMU.as_bool(),
            custom_rb.Type,
            custom_rb.CPUPageProperty,
            custom_rb.MemoryPoolPreference,
        );

        let s = d3d12_stock(Mode::Verify, 32);
        assert!(s.make_heap(0), "D3d12::make_heap(0) should succeed on D3D12 adapter");
        assert_eq!(s.stats.heaps.load(Relaxed), 1);
        let misaligned = s.stats.misaligned.load(Relaxed);
        eprintln!("D3D12 copyslab make_heap(0): heaps=1 pieces={} misaligned_64k={misaligned}", pieces_per_heap(0));
        let per = pieces_per_heap(0) as usize;
        assert_eq!(s.counts(0), (per, 0, 0));

        let slab = s.take(64 << 10).expect("take 64 KiB D3D12 slab");
        let gpu = D3d12::gpu(slab.piece());
        let data_addr = slab.data() as usize;
        eprintln!("D3D12 slab0 gpu={gpu:#x} (mod64k={}, mod4k={}) data={data_addr:#x} (mod64k={}, mod4k={})", gpu % PLACEMENT, gpu % 4096, data_addr as u64 % PLACEMENT, data_addr % 4096);
        assert_eq!(gpu % 4096, 0, "D3D12 GPU VA must be at least 4 KiB aligned");
        assert_eq!(data_addr % 4096, 0, "D3D12 CPU Map ptr must be at least 4 KiB aligned");
        assert!(all_zero(slab.data(), slab.bytes()), "fresh D3D12 slab must read zero");
        assert_eq!(
            crate::host::references(slab.piece().resource()),
            1,
            "sole owner of newly taken D3D12 slab must have COM refcount 1"
        );

        // Write deterministic pattern through persistent CPU mapping.
        let bytes_len = slab.bytes() as usize;
        let expected: Vec<u8> = (0..bytes_len).map(|i| ((i * 131 + 17) & 0xff) as u8).collect();
        unsafe {
            std::ptr::copy_nonoverlapping(expected.as_ptr(), slab.data(), bytes_len);
        }

        // Simulate Shadow / command list retaining an ID3D12Resource clone.
        let held_ref = slab.piece().resource().clone();
        assert_eq!(crate::host::references(slab.piece().resource()), 2);

        // Create a real READBACK committed buffer, command queue, and HostList, copy & fence.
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
        let mut rb_opt: Option<ID3D12Resource> = None;
        unsafe {
            host.device
                .CreateCommittedResource(
                    &rb_heap,
                    D3D12_HEAP_FLAG_NONE,
                    &rb_desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut rb_opt,
                )
                .expect("CreateCommittedResource readback");
        }
        let rb = rb_opt.expect("readback resource");
        let queue: ID3D12CommandQueue = unsafe {
            host.device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            })
        }
        .expect("CreateCommandQueue");
        let list = host.new_list().expect("Host::new_list");
        unsafe {
            list.list.CopyBufferRegion(&rb, 0, slab.piece().resource(), 0, bytes_len as u64);
        }
        execute_and_wait(&host.device, &queue, &list.list);
        drop(list);

        let mut rb_ptr = std::ptr::null_mut();
        unsafe {
            rb.Map(0, None, Some(&mut rb_ptr)).expect("map readback");
            let actual = std::slice::from_raw_parts(rb_ptr.cast::<u8>(), bytes_len);
            assert_eq!(actual, expected.as_slice(), "GPU CopyBufferRegion readback mismatch");
            rb.Unmap(0, None);
        }
        drop(rb);

        // Drop Slab while held_ref still holds a COM reference: piece must stay parked!
        drop(slab);
        s.turn();
        assert_eq!(s.stats.unparked.load(Relaxed), 0, "cannot unpark while COM refcount > 1");
        assert_eq!(s.counts(0), (per - 1, 0, 1));

        // Drop the cloned ID3D12Resource: references returns to 1, piece retires, zeroes, and returns to free.
        drop(held_ref);
        s.turn();
        assert_eq!(s.stats.unparked.load(Relaxed), 1);
        assert_eq!(s.stats.given_back.load(Relaxed), 1);
        assert_eq!(s.counts(0), (per - 1, 1, 0));

        s.turn();
        assert_eq!(s.stats.zeroed.load(Relaxed), 1);
        assert_eq!(s.counts(0), (per, 0, 0));

        let slab2 = s.take(64 << 10).expect("take recycled D3D12 slab");
        assert!(all_zero(slab2.data(), slab2.bytes()), "recycled D3D12 slab must be zeroed");
        assert_eq!(crate::host::references(slab2.piece().resource()), 1);
        drop(slab2);

        assert_eq!(s.stats.double.load(Relaxed), 0);
        assert_eq!(s.stats.back_early.load(Relaxed), 0);
        assert_eq!(s.stats.not_zero.load(Relaxed), 0);
        assert!(s.stats.zero_checked.load(Relaxed) >= 2);
    }

    #[test]
    #[ignore = "D3D12 benchmark"]
    fn d3d12_bench_committed_vs_copy_slab() {
        let Some(host) = crate::host::host() else {
            eprintln!("skip: no D3D12 adapter available");
            return;
        };

        let shared_heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };

        for (class_idx, size) in [(0usize, 64u64 << 10), (3usize, 256u64 << 10)] {
            let desc = D3D12_RESOURCE_DESC {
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

            // Warmup committed
            for _ in 0..16 {
                let mut r: Option<ID3D12Resource> = None;
                let mut p = std::ptr::null_mut();
                unsafe {
                    host.device
                        .CreateCommittedResource(&shared_heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut r)
                        .expect("CreateCommittedResource warmup");
                    r.as_ref().unwrap().Map(0, None, Some(&mut p)).expect("Map warmup");
                }
                std::hint::black_box(p);
            }

            const N: usize = 512;
            let t0 = Instant::now();
            for _ in 0..N {
                let mut r: Option<ID3D12Resource> = None;
                let mut p = std::ptr::null_mut();
                unsafe {
                    host.device
                        .CreateCommittedResource(&shared_heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut r)
                        .expect("CreateCommittedResource bench");
                    r.as_ref().unwrap().Map(0, None, Some(&mut p)).expect("Map bench");
                }
                std::hint::black_box(p);
                drop(r);
            }
            let committed_us = t0.elapsed().as_secs_f64() * 1e6 / N as f64;

            // Pre-stock COPY_SLABS heaps for class_idx (512 MiB bound for bench headroom).
            let s = d3d12_stock(Mode::On, 512);
            let per = pieces_per_heap(class_idx) as usize;
            let needed_heaps = (N / per) + 1;
            for _ in 0..needed_heaps {
                assert!(s.make_heap(class_idx), "bench make_heap failed");
            }

            // Warmup slabs
            for _ in 0..16 {
                let slab = s.take(size).expect("warmup slab");
                std::hint::black_box(slab.data());
                drop(slab);
            }
            s.turn();
            s.turn();

            // Pure hand-out latency (holding slabs until batch end so take() hits free stock).
            let mut held = Vec::with_capacity(N);
            let t1 = Instant::now();
            for _ in 0..N {
                let slab = s.take(size).expect("bench take slab");
                std::hint::black_box(slab.data());
                held.push(slab);
            }
            let handout_us = t1.elapsed().as_secs_f64() * 1e6 / N as f64;
            drop(held);
            s.turn();
            s.turn();

            // Full hand-out + drop + recycle cycle latency in batches of .
            let t2 = Instant::now();
            let mut done = 0usize;
            while done < N {
                let batch = (N - done).min(per);
                for _ in 0..batch {
                    let slab = s.take(size).expect("cycle take slab");
                    std::hint::black_box(slab.data());
                    drop(slab);
                }
                s.turn();
                s.turn();
                done += batch;
            }
            let cycle_us = t2.elapsed().as_secs_f64() * 1e6 / N as f64;

            eprintln!(
                "COPY_SLABS_D3D12_BENCH size_kib={} n={N} committed_us={committed_us:.3} handout_us={handout_us:.3} cycle_us={cycle_us:.3} speedup_handout={:.2}x speedup_cycle={:.2}x",
                size >> 10,
                committed_us / handout_us,
                committed_us / cycle_us,
            );
        }
    }
}
