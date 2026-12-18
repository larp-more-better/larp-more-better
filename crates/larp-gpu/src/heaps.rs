//! Host buffers cut from heaps of ours, for the buffers a frame makes and
//! lets go.
//!
//! A committed buffer is an allocation of the graphics kernel's on
//! Microsoft's runtime (`crate::made`): made and freed every frame by the
//! hundred, they keep the card at paging work. A placed buffer is a piece of
//! a heap that stays: making one maps nothing, and letting it go gives its
//! piece back for the next. vkd3d-proton cuts its buffers so by itself.
//!
//! A piece is whole multiples of 64 KiB, the alignment D3D12 places a
//! buffer on; it is given back when the host destroys the buffer, by a
//! private-data object of the buffer's that the host releases then (as
//! `crate::host`'s `Gone`). The layer lets a buffer go only once the
//! submissions that name it have finished (`crate::host::retire`, a list's
//! reset), so a piece is never taken again while the card may use it.
//!
//! What a piece holds when it is taken again is what the buffer before it
//! held: a committed buffer starts zeroed, a placed one does not. So only
//! buffers whose taker writes every byte it reads later are cut here: upload
//! memory the CPU fills, read-back buffers a copy fills, ray tracing's
//! structures, scratch, decoded inputs, instance arrays and compacted sizes
//! (zeroed by their maker), and a list's indirect arguments. Host copies of
//! title memory, which are read where nothing was written, stay committed
//! (the fed graphics heap's is placed over a heap of its own, new and
//! zeroed: `Host::uav_buffer_in_heap`).
//!
//! A piece may also be taken with no buffer in it ([`Tiles`]): the memory
//! that tiles of a reserved buffer are mapped to, ray tracing's structure
//! memory and positions' pool (`crate::sparse`), whose takers write every
//! byte before it is read too.
//!
//! **Heaps go back.** A piece is taken from the fullest heap that has room
//! for it, so that pieces gather in few heaps and the others empty. A heap
//! with every piece free is released, but for one spare of each kind kept
//! empty for the next buffers: made and let go every frame, they would
//! otherwise make and release a heap at the boundary, also while the card's
//! use is past the layer's target, where it stays on a small card. So
//! memory the reserved buffers give back is the card's again, but for one
//! heap. A heap's number stays its own while it lives (pieces name it); a released
//! one's number is taken by the next heap made. Releasing is safe once every
//! piece is free: a buffer's piece is given back when the host destroys the
//! buffer, and a [`Tiles`] only once no tile is mapped to it and no
//! submission may use it.
//!
//! **The lock.** `POOLS` protects the table of heaps and their free pieces.
//! The driver call that makes a heap is made with no lock held; the heap is
//! installed under the lock afterwards, its number looked for again there
//! ([`take`]). A heap is released after the lock is let go ([`put_back`]).

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// A heap's size, and the largest buffer cut from one (larger ones are
/// committed, as before).
const HEAP: u64 = 128 << 20;
const MOST: u64 = 32 << 20;
const LOW_END: u64 = 10 << 30;
pub(crate) const TINY_CARD: u64 = 7 << 30;
const LOW_RAM: u64 = 16 << 30;
const HEAP_RETRY_DELAY: Duration = Duration::from_secs(1);

pub(crate) fn low_end(dedicated: u64) -> bool {
    dedicated != 0 && dedicated < LOW_END
}

/// Avoid initializing the host recursively if a buffer is made during setup.
pub(crate) fn dedicated() -> u64 {
    static DEDICATED: OnceLock<u64> = OnceLock::new();
    if let Some(&bytes) = DEDICATED.get() {
        return bytes;
    }
    crate::host::host_if_initialized().map_or(0, |h| *DEDICATED.get_or_init(|| h.adapter_memory()))
}

fn physical_ram() -> u64 {
    static TOTAL: OnceLock<u64> = OnceLock::new();
    *TOTAL.get_or_init(|| physical_memory().map_or(0, |(total, _)| total))
}

fn low_ram() -> bool {
    (1..=LOW_RAM).contains(&physical_ram())
}

pub(crate) fn idle_pool_ttl() -> Duration {
    Duration::from_secs(if low_ram() { 30 } else { 60 })
}

/// Clamp LARP_PC_HEAP_MB to 32–128 MiB and round up to a supported size.
fn pc_heap_override(raw: Option<&str>) -> Option<u64> {
    let mib = raw?.trim().parse::<u64>().ok()?;
    Some(mib.clamp(32, 128).next_power_of_two() << 20)
}

fn pc_heap_size(dedicated: u64, ram: u64, override_bytes: Option<u64>) -> u64 {
    override_bytes.unwrap_or_else(|| {
        if low_end(dedicated) || (1..=(32 << 30)).contains(&ram) { 64 << 20 } else { HEAP }
    })
}

fn heap_size(kind: Kind, dedicated: u64) -> u64 {
    if kind.on_card() {
        return card_heap_size(kind, dedicated);
    }
    static OVERRIDE: OnceLock<Option<u64>> = OnceLock::new();
    let override_bytes = *OVERRIDE.get_or_init(|| pc_heap_override(std::env::var("LARP_PC_HEAP_MB").ok().as_deref()));
    pc_heap_size(dedicated, physical_ram(), override_bytes)
}

fn physical_memory() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data filled by GlobalMemoryStatusEx.
    let mut memory: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    memory.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    (unsafe { GlobalMemoryStatusEx(&mut memory) } != 0).then_some((memory.ullTotalPhys, memory.ullAvailPhys))
}

fn card_heap_size(kind: Kind, dedicated: u64) -> u64 {
    if !low_end(dedicated) {
        return HEAP;
    }
    match kind {
        Kind::Card if dedicated < TINY_CARD => 32 << 20,
        Kind::Card => 64 << 20,
        Kind::CardTiles => 16 << 20,
        Kind::CardSlabs | Kind::CardRtTiles if dedicated < TINY_CARD => 2 << 20,
        Kind::CardSlabs | Kind::CardRtTiles => 8 << 20,
        _ => unreachable!("PC heaps handled above"),
    }
}

fn piece_len(kind: Kind, size: u64, heap: u64) -> Option<u64> {
    let cap = if kind == Kind::CardSlabs { heap } else { heap / 2 };
    let len = size.max(1).checked_next_multiple_of(STEP)?;
    (len <= MOST.min(cap)).then_some(len)
}

/// Dedicated VRAM threshold for large-card relaxed caching/spare budgets:
/// 19.5 GiB (covers 20/24/32 GB GPUs while keeping 16 GB GPUs — whose DXGI
/// local budget is only ~14.3-14.8 GB — on tight-budget VRAM policies).
const LARGE_CARD_VRAM: u64 = 19_968 << 20;

pub(crate) fn large_card(dedicated_vram: u64) -> bool {
    dedicated_vram >= LARGE_CARD_VRAM
}

pub(crate) fn host_vram() -> Option<u64> {
    crate::host::host().map(|h| h.adapter_memory()).filter(|&v| v > 0)
}

/// What a buffer is placed on (`D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT`).
const STEP: u64 = 64 << 10;

/// Where a buffer's memory is and how it is reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Kind {
    /// The card's memory; shaders may write it.
    Card = 0,
    /// Upload memory, mapped for writing.
    Upload = 1,
    /// Read-back memory.
    ReadBack = 2,
    /// System memory the CPU maps (write-back) and shaders read and write
    /// (`Host::shared_buffer`'s).
    Shared = 3,
    CardSlabs,
    CardTiles,
    CardRtTiles,
}

const CARD_KINDS: [Kind; 4] = [Kind::Card, Kind::CardSlabs, Kind::CardTiles, Kind::CardRtTiles];
const PC_KINDS: [Kind; 3] = [Kind::Upload, Kind::ReadBack, Kind::Shared];
const KIND_COUNT: usize = CARD_KINDS.len() + PC_KINDS.len();

impl Kind {
    fn on_card(self) -> bool {
        matches!(self, Kind::Card | Kind::CardSlabs | Kind::CardTiles | Kind::CardRtTiles)
    }

    fn resolved(self, dedicated: u64) -> Kind {
        if self.on_card() && !low_end(dedicated) { Kind::Card } else { self }
    }

    fn spares(self, dedicated: u64) -> usize {
        match self {
            Kind::Card if !low_end(dedicated) => card_spares(),
            Kind::CardSlabs | Kind::CardRtTiles => 0,
            _ => 1,
        }
    }

    /// Where its heaps lie, for `crate::hostmem`.
    fn place(self) -> crate::hostmem::Place {
        if self.on_card() { crate::hostmem::Place::Card } else { crate::hostmem::Place::Pc }
    }
}

struct Heap {
    heap: ID3D12Heap,
    size: u64,
    /// Free pieces: offset to length, none touching another.
    free: BTreeMap<u64, u64>,
    /// Their bytes.
    free_bytes: u64,
    /// When this heap became empty (for `#3571` 60 s PC-heap hold).
    empty_since: Option<std::time::Instant>,
}

/// How long extra empty PC (`Upload`/`ReadBack`/`Shared`) heaps are
/// retained before release to eliminate `CreateHeap` / OS-zeroing thrash (`#3571`).
/// `LARP_HEAP_HOLD_S=0` restores immediate release.
fn pc_empty_hold() -> std::time::Duration {
    static HOLD: std::sync::OnceLock<std::time::Duration> = std::sync::OnceLock::new();
    *HOLD.get_or_init(|| {
        let secs = std::env::var("LARP_HEAP_HOLD_S")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(60);
        std::time::Duration::from_secs(secs)
    })
}

/// Minimum idle dwell before a periodic soft-pressure sweep releases an empty
/// `Kind::Card` heap (`LARP_CARD_HEAP_HOLD_S`, default 3 s) to avoid 1 Hz
/// `CreateHeap` / destroy thrash across frame-to-frame transient buffers.
fn card_empty_hold() -> std::time::Duration {
    static HOLD: std::sync::OnceLock<std::time::Duration> = std::sync::OnceLock::new();
    *HOLD.get_or_init(|| {
        let secs = std::env::var("LARP_CARD_HEAP_HOLD_S")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(3);
        std::time::Duration::from_secs(secs)
    })
}

#[inline]
fn card_heap_ready_to_trim(
    empty: bool,
    empty_since: Option<std::time::Instant>,
    now: std::time::Instant,
    hold: std::time::Duration,
) -> bool {
    empty && (hold.is_zero() || empty_since.is_some_and(|t| now.saturating_duration_since(t) >= hold))
}

impl Heap {
    fn empty(&self) -> bool {
        self.free_bytes == self.size
    }
}

struct Pool {
    /// By number; `None`: released, the number free for the next heap made.
    heaps: Vec<Option<Heap>>,
    refused_at: Option<Instant>,
}

static POOLS: Mutex<[Pool; KIND_COUNT]> =
    Mutex::new([const { Pool { heaps: Vec::new(), refused_at: None } }; KIND_COUNT]);

/// Serialize growth per kind, without holding the table across CreateHeap.
static CREATE: [Mutex<()>; KIND_COUNT] = [const { Mutex::new(()) }; KIND_COUNT];

/// Buffers placed, buffers given back, pieces lost and heaps released.
static COUNT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static CREATED: [AtomicU64; KIND_COUNT] = [const { AtomicU64::new(0) }; KIND_COUNT];
static RELEASED: [AtomicU64; KIND_COUNT] = [const { AtomicU64::new(0) }; KIND_COUNT];
static PC_RELEASED_BYTES: [AtomicU64; KIND_COUNT] = [const { AtomicU64::new(0) }; KIND_COUNT];
static PC_RELEASE_IMMEDIATELY: AtomicBool = AtomicBool::new(false);
static PC_PRESSURE: Mutex<PcPressure> = Mutex::new(PcPressure { sampled_at: None, consecutive: 0 });

fn pools() -> std::sync::MutexGuard<'static, [Pool; KIND_COUNT]> {
    POOLS.lock().unwrap_or_else(|e| e.into_inner())
}

fn retry_pc_heaps(dedicated: u64) -> bool {
    low_end(dedicated) || low_ram()
}

/// A piece of `len` bytes of a heap of `kind`: the heap, its number and the
/// offset. Taken from the fullest heap with a free piece that long (module
/// comment, "Heaps go back"), first fit within it; a heap is made when none
/// has room.
///
/// `POOLS` protects the table only: the heap is made with no lock held, so
/// that a creation (a driver call of 128 MiB) never holds up the buffers the
/// host gives back ([`put_back`]) or another take that finds room. The made
/// heap is then installed under the lock, in a free number looked for again
/// (one may have been released meanwhile), with its first piece cut from it.
/// A heap is in `POOLS` only once installed, so nothing cuts from it or
/// releases it before. Concurrent growth for one kind is serialized.
#[track_caller]
fn take(device: &ID3D12Device, kind: Kind, heap_size: u64, len: u64) -> Option<(ID3D12Heap, usize, u64)> {
    let retry_pc = !kind.on_card() && retry_pc_heaps(dedicated());
    take_with(&POOLS, kind, heap_size, len, retry_pc, Instant::now, |desc| {
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: the heap description and output are live across the call.
        unsafe { device.CreateHeap(desc, &mut heap) }.ok()?;
        let heap = heap?;
        CREATED[kind as usize].fetch_add(1, Ordering::Relaxed);
        crate::made::at("heap of placed buffers", heap_size);
        crate::hostmem::heap_of_pieces(kind.place(), heap_size);
        crate::residency::set_heap(
            device,
            &heap,
            if kind.on_card() { crate::residency::Priority::Critical } else { crate::residency::Priority::Low },
        );
        crate::host::name(&heap, || format!("heap of placed buffers ({kind:?})"));
        Some(heap)
    })
}

fn take_with(
    table: &Mutex<[Pool; KIND_COUNT]>,
    kind: Kind,
    heap_size: u64,
    len: u64,
    retry_pc: bool,
    now: impl Fn() -> Instant,
    create: impl FnOnce(&D3D12_HEAP_DESC) -> Option<ID3D12Heap>,
) -> Option<(ID3D12Heap, usize, u64)> {
    let try_existing = || -> Option<Option<(ID3D12Heap, usize, u64)>> {
        let mut pools = table.lock().unwrap_or_else(|e| e.into_inner());
        let pool = &mut pools[kind as usize];
        let fullest = pool
            .heaps
            .iter()
            .enumerate()
            .filter_map(|(i, h)| {
                let h = h.as_ref().filter(|h| h.size == heap_size)?;
                let (&at, &n) = h.free.iter().find(|&(_, &n)| n >= len)?;
                Some((h.free_bytes, i, at, n))
            })
            .min_by_key(|&(free, ..)| free);
        if let Some((_, i, at, n)) = fullest
            && let Some(h) = pool.heaps[i].as_mut()
        {
            h.free.remove(&at);
            if n > len {
                h.free.insert(at + len, n - len);
            }
            h.free_bytes -= len;
            h.empty_since = None;
            return Some(Some((h.heap.clone(), i, at)));
        }
        if pool.refused_at.is_some_and(|when| (!kind.on_card() && !retry_pc) || now().saturating_duration_since(when) < HEAP_RETRY_DELAY) {
            return Some(None);
        }
        None
    };
    if let Some(found) = try_existing() {
        return found;
    }
    // Serialize heap creation per kind and re-check `POOLS` so concurrent
    // misses share the single 128 MiB heap just created instead of allocating
    // N * 128 MiB simultaneously.
    let _creating = CREATE[kind as usize].lock().unwrap_or_else(|e| e.into_inner());
    if let Some(found) = try_existing() {
        return found;
    }
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: heap_size,
        Properties: match kind {
            Kind::Card | Kind::CardSlabs | Kind::CardTiles | Kind::CardRtTiles => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Kind::Upload => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() },
            Kind::ReadBack => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
            Kind::Shared => D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            },
        },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let Some(heap) = create(&desc) else {
        let mut pools = table.lock().unwrap_or_else(|e| e.into_inner());
        let pool = &mut pools[kind as usize];
        if pool.refused_at.is_none() {
            tracing::warn!(?kind, "no heap for placed buffers: committing buffers of this kind");
        }
        pool.refused_at = Some(now());
        return None;
    };
    let mut free = BTreeMap::new();
    if heap_size > len {
        free.insert(len, heap_size - len);
    }
    let made = Heap { heap: heap.clone(), size: heap_size, free, free_bytes: heap_size - len, empty_since: None };
    let mut pools = table.lock().unwrap_or_else(|e| e.into_inner());
    let pool = &mut pools[kind as usize];
    pool.refused_at = None;
    let number = match pool.heaps.iter().position(Option::is_none) {
        Some(i) => {
            pool.heaps[i] = Some(made);
            i
        }
        None => {
            pool.heaps.push(Some(made));
            pool.heaps.len() - 1
        }
    };
    Some((heap, number, 0))
}

/// Gives a placed buffer's piece back ([`put_back`]), counted.
fn give(kind: Kind, heap: usize, at: u64, len: u64) {
    put_back(kind, heap, at, len);
    COUNT[1].fetch_add(1, Ordering::Relaxed);
}

/// A piece free again: joined with the free pieces beside it. A heap it
/// leaves empty is released unless it is its kind's spare (module comment,
/// "Heaps go back").
fn put_back(kind: Kind, heap: usize, mut at: u64, mut len: u64) {
    let card = kind.on_card();
    let immediate = card || PC_RELEASE_IMMEDIATELY.load(Ordering::Relaxed) || pc_empty_hold().is_zero();
    let spares = kind.spares(dedicated());
    let released = {
        let mut pools = pools();
        let pool = &mut pools[kind as usize];
        let Some(Some(h)) = pool.heaps.get_mut(heap) else { return };
        h.free_bytes += len;
        if let Some((&before, &n)) = h.free.range(..at).next_back()
            && before + n == at
        {
            h.free.remove(&before);
            at = before;
            len += n;
        }
        if let Some(&n) = h.free.get(&(at + len)) {
            h.free.remove(&(at + len));
            len += n;
        }
        h.free.insert(at, len);
        let is_empty = h.empty();
        if is_empty {
            h.empty_since = Some(std::time::Instant::now());
        }
        let other_empty =
            || pool.heaps.iter().enumerate().filter(|(i, h)| *i != heap && h.as_ref().is_some_and(Heap::empty)).count();
        if immediate && is_empty && other_empty() >= spares {
            pool.heaps[heap].take()
        } else {
            None
        }
    };
    if let Some(heap) = released {
        release_heap(kind, heap);
    }
}

fn release_heap(kind: Kind, heap: Heap) {
    crate::hostmem::heap_of_pieces_gone(kind.place(), heap.size);
    COUNT[3].fetch_add(1, Ordering::Relaxed);
    RELEASED[kind as usize].fetch_add(1, Ordering::Relaxed);
    if !kind.on_card() {
        PC_RELEASED_BYTES[kind as usize].fetch_add(heap.size, Ordering::Relaxed);
    }
    drop(heap);
}

fn card_spares() -> usize {
    static KEPT: OnceLock<usize> = OnceLock::new();
    if let Some(&n) = KEPT.get() {
        return n;
    }
    let raw = std::env::var("LARP_HEAP_SPARES").ok();
    let vram = dedicated();
    if vram == 0 {
        return card_spares_for(raw.as_deref(), 0);
    }
    *KEPT.get_or_init(|| card_spares_for(raw.as_deref(), vram))
}

const CARD_SPARES_LARGE: usize = 6;

fn card_spares_for(raw: Option<&str>, dedicated_vram: u64) -> usize {
    match raw.and_then(|v| v.trim().parse::<usize>().ok()) {
        Some(n) => n.clamp(1, 32),
        None if large_card(dedicated_vram) => CARD_SPARES_LARGE,
        None => 1,
    }
}

/// How many empty `Kind::Card` heaps to retain during a periodic sweep when
/// VRAM is near or over target (`None`: leave `card_spares()` untouched).
fn card_pressure_spare_limit(figures: Option<crate::cardmem::Figures>) -> Option<usize> {
    let f = figures?;
    if f.used > f.target() {
        Some(0)
    } else if f.used.saturating_add(f.reserve()) >= f.target() {
        Some(1)
    } else {
        None
    }
}

fn trim_card_slots<T>(
    slots: &mut [Option<T>],
    keep: usize,
    now: std::time::Instant,
    soft_hold: std::time::Duration,
    info: impl Fn(&T) -> (bool, Option<std::time::Instant>),
    released: &mut Vec<T>,
) {
    let hold = if keep == 0 {
        std::time::Duration::ZERO
    } else {
        soft_hold
    };
    let mut empty_count = slots
        .iter()
        .filter(|h| h.as_ref().is_some_and(|x| info(x).0))
        .count();
    if empty_count > keep {
        for slot in slots {
            if empty_count <= keep {
                break;
            }
            if slot.as_ref().is_some_and(|x| {
                let (empty, empty_since) = info(x);
                card_heap_ready_to_trim(empty, empty_since, now, hold)
            }) {
                if let Some(h) = slot.take() {
                    released.push(h);
                    empty_count -= 1;
                }
            }
        }
    }
}

const PC_CALM_SAMPLE_INTERVAL: Duration = Duration::from_secs(4);
const PC_PRESSURE_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
const PC_PRESSURE_HOLD: Duration = Duration::from_secs(3);

struct PcPressure {
    sampled_at: Option<Instant>,
    consecutive: u8,
}

impl PcPressure {
    /// A positive sample starts one-second polling until pressure clears.
    /// Hosts with more headroom confirm pressure before shortening the hold.
    fn poll(&mut self, now: Instant, immediate_host: bool, sample: impl FnOnce() -> bool) -> Option<Duration> {
        let interval = if self.consecutive == 0 { PC_CALM_SAMPLE_INTERVAL } else { PC_PRESSURE_SAMPLE_INTERVAL };
        if self.sampled_at.is_none_or(|then| now.saturating_duration_since(then) >= interval) {
            self.sampled_at = Some(now);
            self.consecutive = if sample() { (self.consecutive + 1).min(2) } else { 0 };
        }
        match (immediate_host, self.consecutive) {
            (true, 1..) => Some(Duration::ZERO),
            (false, 2..) => Some(PC_PRESSURE_HOLD),
            _ => None,
        }
    }
}

/// Releases extra empty PC (`Upload`/`ReadBack`/`Shared`) heaps that have
/// remained idle past [`pc_empty_hold`] (`#3571`), keeping one spare per kind;
/// also trims excess empty `Kind::Card` heaps under VRAM pressure (honoring
/// [`card_empty_hold`] near target when `keep > 0`, and releasing immediately
/// over target when `keep == 0`).
pub(crate) fn trim_idle() {
    trim_idle_at(Instant::now(), dedicated(), physical_ram(), pc_under_pressure, || {
        card_pressure_spare_limit(crate::cardmem::figures())
    });
}

fn trim_idle_at(
    now: Instant,
    dedicated: u64,
    ram: u64,
    sample_pc: impl FnOnce() -> bool,
    card_limit: impl FnOnce() -> Option<usize>,
) {
    let immediate_host = low_end(dedicated) || (1..=LOW_RAM).contains(&ram);
    let pressure_hold = {
        let mut pressure = PC_PRESSURE.lock().unwrap_or_else(|e| e.into_inner());
        let hold = pressure.poll(now, immediate_host, sample_pc);
        PC_RELEASE_IMMEDIATELY.store(hold == Some(Duration::ZERO), Ordering::Relaxed);
        hold
    };
    let idle_hold = pc_empty_hold();
    let card_limit = card_limit();
    if pressure_hold.is_none() && idle_hold.is_zero() && card_limit.is_none() {
        return;
    }
    let mut released = Vec::new();
    {
        let mut pools = pools();
        if pressure_hold.is_some() || !idle_hold.is_zero() {
            let hold = pressure_hold.map_or(idle_hold, |hold| hold.min(idle_hold));
            for kind in PC_KINDS {
                let mut heaps = Vec::new();
                trim_card_slots(&mut pools[kind as usize].heaps, 1, now, hold,
                    |h| (h.empty(), h.empty_since), &mut heaps);
                released.extend(heaps.into_iter().map(|heap| (kind, heap)));
            }
        }
        if let Some(keep) = card_limit {
            for kind in CARD_KINDS {
                let mut heaps = Vec::new();
                trim_card_slots(&mut pools[kind as usize].heaps, keep.min(kind.spares(dedicated)),
                    now, card_empty_hold(), |h| (h.empty(), h.empty_since), &mut heaps);
                released.extend(heaps.into_iter().map(|heap| (kind, heap)));
            }
        }
    }
    for (kind, heap) in released {
        release_heap(kind, heap);
    }
    if tracing::enabled!(tracing::Level::DEBUG) {
        for (kind, heaps_created, heaps_released, heaps_live) in card_census() {
            tracing::debug!(?kind, heaps_created, heaps_released, heaps_live, "placed buffer heap census");
        }
    }
}

fn pc_under_pressure() -> bool {
    let shared = crate::host::host_if_initialized()
        .and_then(|h| h.video_memory())
        .map(|[_, _, budget, used]| (budget, used));
    pc_pressure_for(physical_memory(), shared)
}

fn pc_pressure_for(physical: Option<(u64, u64)>, non_local: Option<(u64, u64)>) -> bool {
    non_local.is_some_and(|(budget, used)| budget != 0 && u128::from(used) * 4 > u128::from(budget) * 3)
        || physical.is_some_and(|(total, available)| available < (total / 16).max(512 << 20))
}

pub(crate) fn card_census() -> [(Kind, u64, u64, usize); CARD_KINDS.len()] {
    let pools = pools();
    CARD_KINDS.map(|kind| {
        let i = kind as usize;
        (kind, CREATED[i].load(Ordering::Relaxed), RELEASED[i].load(Ordering::Relaxed),
            pools[i].heaps.iter().flatten().count())
    })
}

/// On each PC pool, live heaps include empty spares. Released figures are cumulative.
#[derive(Default)]
pub(crate) struct PcCensus {
    pub(crate) live: usize,
    pub(crate) live_bytes: u64,
    pub(crate) empty: usize,
    pub(crate) empty_bytes: u64,
    pub(crate) released: u64,
    pub(crate) released_bytes: u64,
}

pub(crate) fn pc_census() -> [(Kind, PcCensus); PC_KINDS.len()] {
    let pools = pools();
    PC_KINDS.map(|kind| {
        let i = kind as usize;
        let mut census = PcCensus {
            released: RELEASED[i].load(Ordering::Relaxed),
            released_bytes: PC_RELEASED_BYTES[i].load(Ordering::Relaxed),
            ..PcCensus::default()
        };
        for heap in pools[i].heaps.iter().flatten() {
            census.live += 1;
            census.live_bytes += heap.size;
            if heap.empty() {
                census.empty += 1;
                census.empty_bytes += heap.size;
            }
        }
        (kind, census)
    })
}

/// The piece a placed buffer lies in, given back when the host destroys the
/// buffer: private data of the buffer, a minimal COM object (its first
/// field the table of `IUnknown`'s three methods). Its bytes are counted in
/// `pool` (`crate::hostmem`) while it is taken.
#[repr(C)]
struct Piece {
    methods: &'static Methods,
    refs: AtomicU32,
    pool: crate::hostmem::Pool,
    kind: Kind,
    heap: usize,
    at: u64,
    len: u64,
}

#[repr(C)]
struct Methods {
    query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

static METHODS: Methods = Methods { query: Piece::query, add_ref: Piece::add_ref, release: Piece::release };

/// The key of a [`Piece`] in a buffer's private data.
const KEY: GUID = GUID::from_u128(0x8f3a_2c51_6d0b_4e7a_9c14_5b2e_71d8_a6f3);

impl Piece {
    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        if out.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        // SAFETY: the caller's pointers; `this` is a live `Piece`.
        unsafe {
            if !iid.is_null() && *iid == IUnknown::IID {
                Piece::add_ref(this);
                *out = this;
                return windows::Win32::Foundation::S_OK;
            }
            *out = std::ptr::null_mut();
        }
        windows::Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        unsafe { &*this.cast::<Piece>() }.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        let left = unsafe { &*this.cast::<Piece>() }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            // SAFETY: the last reference: made by `Box::into_raw` in `buffer`.
            let piece = unsafe { Box::from_raw(this.cast::<Piece>()) };
            crate::hostmem::piece_back(piece.pool, piece.kind.place(), piece.len);
            give(piece.kind, piece.heap, piece.at, piece.len);
        }
        left
    }
}

/// A buffer of `size` bytes of `kind` for `pool`, placed in a heap of ours,
/// starting in `state` with `flags`; `None` where it is too large for one
/// or no heap can be made (the caller makes a committed one, as before).
/// Its bytes are not zeroed.
#[track_caller]
pub(crate) fn buffer(
    device: &ID3D12Device,
    kind: Kind,
    pool: crate::hostmem::Pool,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS,
) -> Option<ID3D12Resource> {
    let dedicated = dedicated();
    let kind = kind.resolved(dedicated);
    let bytes = heap_size(kind, dedicated);
    let len = piece_len(kind, size, bytes)?;
    let (heap, number, at) = take(device, kind, bytes, len)?;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a heap of ours and a piece of it nothing else lies in.
    let placed = unsafe { device.CreatePlacedResource(&heap, at, &desc, state, None, &mut made) };
    let Some(buffer) = placed.as_ref().ok().and(made) else {
        give(kind, number, at, len);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                error = ?placed.err(),
                size,
                kind = kind as usize,
                "a buffer could not be placed in a heap of ours: committed instead (said once)"
            );
        });
        return None;
    };
    let piece = Box::into_raw(Box::new(Piece {
        methods: &METHODS,
        refs: AtomicU32::new(1),
        pool,
        kind,
        heap: number,
        at,
        len,
    }));
    // SAFETY: a COM object of ours, its first field its method table; the
    // `IUnknown` made here owns the reference it was made with.
    let unknown = unsafe { IUnknown::from_raw(piece.cast()) };
    // SAFETY: a plain call on a live buffer; the host takes a reference of
    // its own, and releases it when it destroys the buffer.
    if unsafe { buffer.SetPrivateDataInterface(&KEY, &unknown) }.is_err() {
        // Drop the freshly created (never GPU-referenced) buffer first, then
        // drop `unknown` so `Piece::Release` returns the slice to the heap
        // instead of leaking the slice and pinning the entire heap forever.
        drop(buffer);
        drop(unknown);
        COUNT[2].fetch_add(1, Ordering::Relaxed);
        return None;
    }
    // Counted while taken; a lost piece stays counted, as it stays taken.
    crate::hostmem::piece(pool, kind.place(), len);
    COUNT[0].fetch_add(1, Ordering::Relaxed);
    Some(buffer)
}

/// A piece of a heap of ours with no buffer placed in it: memory that tiles of a reserved
/// resource are mapped to (`crate::sparse`). Counted in its pool (`crate::hostmem`) while it is
/// held, and given back when it is dropped: its holder drops it only once no tile is mapped to
/// it and no submission that may use it is running, so a piece is never another buffer's while
/// the card may reach it through a mapping.
/// A piece that was one buffer's is another's only in a later submission: D3D12 needs no
/// aliasing barrier there ("the synchronization definition of ExecuteCommandLists is equivalent
/// to an aliasing barrier", `CreatePlacedResource`), and a buffer needs no initialization.
pub(crate) struct Tiles {
    heap: ID3D12Heap,
    number: usize,
    at: u64,
    len: u64,
    kind: Kind,
    pool: crate::hostmem::Pool,
}

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Tiles {}
// SAFETY: as above.
unsafe impl Sync for Tiles {}

impl Tiles {
    /// The heap it lies in.
    pub(crate) fn heap(&self) -> &ID3D12Heap {
        &self.heap
    }

    /// Its offset in the heap, in bytes (on 64 KiB, a tile's size).
    pub(crate) fn at(&self) -> u64 {
        self.at
    }
}

impl Drop for Tiles {
    fn drop(&mut self) {
        crate::hostmem::piece_back(self.pool, self.kind.place(), self.len);
        put_back(self.kind, self.number, self.at, self.len);
    }
}

/// A piece of `len` bytes (whole 64 KiB tiles, at most the largest piece a buffer is cut from)
/// of a heap of `kind` for `pool`, with no buffer in it; `None` where it is larger or no heap
/// has room and none can be made.
pub(crate) fn tiles(device: &ID3D12Device, kind: Kind, pool: crate::hostmem::Pool, len: u64) -> Option<Tiles> {
    if len == 0 || !len.is_multiple_of(STEP) {
        return None;
    }
    let dedicated = dedicated();
    let kind = kind.resolved(dedicated);
    let bytes = heap_size(kind, dedicated);
    let len = piece_len(kind, len, bytes)?;
    let (heap, number, at) = take(device, kind, bytes, len)?;
    crate::hostmem::piece(pool, kind.place(), len);
    Some(Tiles { heap, number, at, len, kind, pool })
}

/// For the line of `crate::made`: buffers placed and given back since the
/// start, pieces lost, heaps held, heaps released since the start.
pub(crate) fn counts() -> [u64; 5] {
    let heaps = pools().iter().map(|p| p.heaps.iter().flatten().count() as u64).sum();
    [
        COUNT[0].load(Ordering::Relaxed),
        COUNT[1].load(Ordering::Relaxed),
        COUNT[2].load(Ordering::Relaxed),
        heaps,
        COUNT[3].load(Ordering::Relaxed),
    ]
}

pub(crate) fn driving_counts() -> [u64; 5] {
    let [placed, given_back, lost, released] = COUNT.each_ref().map(|c| c.load(Ordering::Relaxed));
    [placed, given_back, lost, CREATED.iter().map(|n| n.load(Ordering::Relaxed)).sum(), released]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pc_heap_size_follows_physical_ram_and_override() {
        let vram = 24 << 30;
        for (ram, mib) in [(15, 64), (23, 64), (31, 64), (32, 64), (47, 128), (63, 128)] {
            assert_eq!(pc_heap_size(vram, ram << 30, None), mib << 20);
        }
        assert_eq!(pc_heap_size(8 << 30, 63 << 30, None), 64 << 20);
        assert_eq!(pc_heap_size(vram, 0, None), 128 << 20);
        for (value, mib) in [(" 32 ", 32), ("64", 64), ("128", 128), ("1", 32), ("256", 128)] {
            let bytes = pc_heap_override(Some(value));
            assert_eq!(pc_heap_size(vram, 63 << 30, bytes), mib << 20);
            assert_eq!(pc_heap_size(8 << 30, 15 << 30, bytes), mib << 20);
        }
        assert_eq!(pc_heap_override(Some("bad")), None);
        for kind in PC_KINDS {
            assert_eq!(piece_len(kind, 32 << 20, 64 << 20), Some(32 << 20));
            assert_eq!(piece_len(kind, 32 << 20, 32 << 20), None);
        }
    }

    #[test]
    fn heap_size_reads_pc_override_for_all_pc_kinds_without_resizing_card_heaps() {
        // The override is read once per process. Test each value in a fresh libtest instance.
        const EXPECTED_MIB: &str = "LARP_TEST_PC_HEAP_EXPECTED_MIB";
        let name = concat!(module_path!(), "::heap_size_reads_pc_override_for_all_pc_kinds_without_resizing_card_heaps")
            .split_once("::").unwrap().1;
        if let Ok(mib) = std::env::var(EXPECTED_MIB) {
            let bytes = mib.parse::<u64>().unwrap() << 20;
            for vram in [8 << 30, 24 << 30] {
                for kind in PC_KINDS {
                    assert_eq!(heap_size(kind, vram), bytes);
                }
            }
            assert_eq!(heap_size(Kind::Card, 8 << 30), 64 << 20);
            assert_eq!(heap_size(Kind::Card, 24 << 30), 128 << 20);
            return;
        }
        for (value, mib) in [("32", "32"), ("64", "64"), ("128", "128")] {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name, "--nocapture"])
                .env(EXPECTED_MIB, mib)
                .env("LARP_PC_HEAP_MB", value)
                .output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "LARP_PC_HEAP_MB={value}: {}
{stdout}
{}",
                output.status,
                String::from_utf8_lossy(&output.stderr),
            );
        }
    }

    #[test]
    fn idle_sweep_samples_pc_pressure_on_large_hosts_and_limits_the_calm_rate() {
        crate::cardmem::isolated_gpu_test(
            concat!(module_path!(), "::idle_sweep_samples_pc_pressure_on_large_hosts_and_limits_the_calm_rate"),
            None,
            || {
                let start = Instant::now();
                let calls = std::cell::Cell::new(0);
                let sweep = |seconds, pressured| trim_idle_at(
                    start + Duration::from_secs(seconds), 24 << 30, 32 << 30,
                    || {
                        calls.set(calls.get() + 1);
                        pressured
                    },
                    || None,
                );
                sweep(0, false);
                for second in 1..4 {
                    sweep(second, true);
                }
                assert_eq!(calls.get(), 1);
                sweep(4, true);
                assert_eq!(calls.get(), 2);
                assert_eq!(PC_PRESSURE.lock().unwrap().consecutive, 1);
                sweep(5, true);
                assert_eq!(calls.get(), 3);
                assert_eq!(PC_PRESSURE.lock().unwrap().consecutive, 2);
                assert!(!PC_RELEASE_IMMEDIATELY.load(Ordering::Relaxed));
                sweep(6, false);
                sweep(7, true);
                assert_eq!(calls.get(), 4);
                assert_eq!(PC_PRESSURE.lock().unwrap().consecutive, 0);
            },
        );
    }

    #[test]
    fn pc_pressure_confirmation_keeps_a_three_second_hold_on_large_hosts() {
        let start = Instant::now();
        let second = Duration::from_secs(1);
        let mut monitor = PcPressure { sampled_at: None, consecutive: 0 };
        assert_eq!(monitor.poll(start, false, || true), None);
        assert_eq!(monitor.poll(start + second, false, || false), None);
        assert_eq!(monitor.poll(start + second * 5, false, || true), None);
        assert_eq!(monitor.poll(start + second * 6, false, || true), Some(second * 3));
        assert_eq!(monitor.poll(start + second * 7, false, || false), None);

        let mut monitor = PcPressure { sampled_at: None, consecutive: 0 };
        assert_eq!(monitor.poll(start, true, || true), Some(Duration::ZERO));
    }

    #[test]
    fn pc_pressure_applies_to_32_and_64_gib_hosts() {
        for ram in [32_u64 << 30, 64 << 30] {
            let threshold = ram / 16;
            let budget = ram / 2;
            assert!(pc_pressure_for(Some((ram, threshold - 1)), None));
            assert!(!pc_pressure_for(Some((ram, threshold)), None));
            assert!(pc_pressure_for(Some((ram, ram / 2)), Some((budget, budget * 3 / 4 + 1))));
            assert!(!pc_pressure_for(Some((ram, ram / 2)), Some((budget, budget * 3 / 4))));
        }
        assert!(pc_pressure_for(Some((4 << 30, (512 << 20) - 1)), Some((0, 1))));
        assert!(!pc_pressure_for(None, Some((0, 1))));
    }

    #[test]
    fn card_spares_are_six_from_a_20_gb_class_card_and_follow_the_switch() {
        const GIB: u64 = 1 << 30;
        assert_eq!(card_spares_for(None, 0), 1);
        assert_eq!(card_spares_for(None, 12 * GIB), 1);
        assert_eq!(card_spares_for(None, 16_376 << 20), 1);
        assert_eq!(card_spares_for(None, 16 * GIB), 1);
        assert_eq!(card_spares_for(None, 20 * GIB), 6);
        assert_eq!(card_spares_for(None, 24 * GIB), 6);
        assert_eq!(card_spares_for(None, 32 * GIB), 6);
        assert_eq!(card_spares_for(Some("x"), 32 * GIB), 6);
        assert_eq!(card_spares_for(Some("6"), 8 * GIB), 6);
        assert_eq!(card_spares_for(Some(" 2 "), 32 * GIB), 2);
        assert_eq!(card_spares_for(Some("0"), 32 * GIB), 1);
        assert_eq!(card_spares_for(Some("99"), 32 * GIB), 32);
        assert!(!large_card(16 * GIB));
        assert!(large_card(20 * GIB));
        assert!(large_card(24 * GIB));
    }

    #[test]
    fn card_pressure_spare_limit_tightens_near_and_over_target() {
        let f = |budget: u64, used: u64| Some(crate::cardmem::Figures { budget, system: budget, used });
        let budget = 14_400 << 20;
        let target = crate::cardmem::Figures { budget, system: budget, used: 0 }.target();
        let reserve = crate::cardmem::Figures { budget, system: budget, used: 0 }.reserve();
        assert_eq!(card_pressure_spare_limit(None), None);
        assert_eq!(card_pressure_spare_limit(f(budget, target - reserve - 1)), None);
        assert_eq!(card_pressure_spare_limit(f(budget, target - reserve)), Some(1));
        assert_eq!(card_pressure_spare_limit(f(budget, target)), Some(1));
        assert_eq!(card_pressure_spare_limit(f(budget, target + 1)), Some(0));
    }

    #[test]
    fn soft_card_trim_requires_three_second_empty_hold() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let hold = Duration::from_secs(3);
        assert!(!card_heap_ready_to_trim(false, Some(t0), t0 + Duration::from_secs(10), hold));
        assert!(!card_heap_ready_to_trim(true, None, t0 + Duration::from_secs(10), hold));
        assert!(!card_heap_ready_to_trim(true, Some(t0), t0 + Duration::from_millis(2_999), hold));
        assert!(card_heap_ready_to_trim(true, Some(t0), t0 + Duration::from_secs(3), hold));
        assert!(card_heap_ready_to_trim(true, None, t0, Duration::ZERO));
    }

    #[test]
    fn one_second_old_empty_card_heap_retained_near_target_and_released_over_target() {
        use std::time::{Duration, Instant};

        #[derive(Debug, Clone, PartialEq, Eq)]
        struct FakeCardHeap {
            id: u32,
            empty: bool,
            empty_since: Option<Instant>,
        }

        let budget = 14_400 << 20;
        let target = crate::cardmem::Figures { budget, system: budget, used: 0 }.target();
        let t0 = Instant::now();
        let t_1s = t0 + Duration::from_secs(1);
        let t_3s = t0 + Duration::from_secs(3);
        let soft_hold = Duration::from_secs(3);

        // Near-target tier (`used == target` -> `keep == 1`):
        // Even with two 1-second-old empty heaps (`empty_count > keep`), `keep > 0`
        // keeps the 3-second dwell so neither trims at 1 s; at 3 s one spare trims.
        let near_keep = card_pressure_spare_limit(Some(crate::cardmem::Figures {
            budget,
            system: budget,
            used: target,
        }))
        .expect("near-target limit");
        assert_eq!(near_keep, 1);
        let mut near_slots = vec![
            Some(FakeCardHeap { id: 0, empty: true, empty_since: Some(t0) }),
            Some(FakeCardHeap { id: 1, empty: true, empty_since: Some(t0) }),
        ];
        let mut near_released = Vec::new();
        trim_card_slots(
            &mut near_slots,
            near_keep,
            t_1s,
            soft_hold,
            |h| (h.empty, h.empty_since),
            &mut near_released,
        );
        assert!(near_released.is_empty(), "keep > 0 must retain 1s-old empty card heaps");
        assert_eq!(near_slots.iter().flatten().count(), 2);

        trim_card_slots(
            &mut near_slots,
            near_keep,
            t_3s,
            soft_hold,
            |h| (h.empty, h.empty_since),
            &mut near_released,
        );
        assert_eq!(near_released.len(), 1);
        assert_eq!(near_slots.iter().flatten().count(), 1);

        // Over-target tier (`used == target + 1` -> `keep == 0`):
        // Zero-spare pressure uses `Duration::ZERO`, releasing a 1-second-old empty
        // card heap immediately while leaving any non-empty card heap untouched.
        let over_keep = card_pressure_spare_limit(Some(crate::cardmem::Figures {
            budget,
            system: budget,
            used: target + 1,
        }))
        .expect("over-target limit");
        assert_eq!(over_keep, 0);
        let mut over_slots = vec![
            Some(FakeCardHeap { id: 10, empty: true, empty_since: Some(t0) }),
            Some(FakeCardHeap { id: 11, empty: false, empty_since: None }),
        ];
        let mut over_released = Vec::new();
        trim_card_slots(
            &mut over_slots,
            over_keep,
            t_1s,
            soft_hold,
            |h| (h.empty, h.empty_since),
            &mut over_released,
        );
        assert_eq!(over_released.len(), 1);
        assert_eq!(over_released[0].id, 10);
        assert!(over_slots[0].is_none());
        assert!(over_slots[1].is_some());
    }
}


#[cfg(test)]
mod lifetime_heap_tests {
    use super::*;

    #[test]
    fn card_take_retries_growth_after_a_transient_heap_refusal() {
        let table = Mutex::new([const { Pool { heaps: Vec::new(), refused_at: None } }; KIND_COUNT]);
        let start = Instant::now();
        for kind in CARD_KINDS {
            let calls = std::cell::Cell::new(0);
            let take_at = |now| {
                let size = card_heap_size(kind, 6 << 30);
                take_with(&table, kind, size, STEP, false, || now, |desc| {
                    assert_eq!(desc.SizeInBytes, size);
                    calls.set(calls.get() + 1);
                    None
                })
            };
            assert!(take_at(start).is_none());
            assert_eq!(calls.get(), 1, "{kind:?} first CreateHeap");
            assert!(take_at(start + HEAP_RETRY_DELAY - Duration::from_millis(1)).is_none());
            assert_eq!(calls.get(), 1, "{kind:?} cooling down");
            assert!(take_at(start + HEAP_RETRY_DELAY).is_none());
            assert_eq!(calls.get(), 2, "{kind:?} retries CreateHeap");
        }
    }

    #[test]
    fn heap_sizes_and_piece_limits_follow_physical_vram() {
        let tiny = 6 << 30;
        let small = 8 << 30;
        for (kind, tiny_mib, small_mib) in [
            (Kind::Card, 32, 64), (Kind::CardSlabs, 2, 8),
            (Kind::CardTiles, 16, 16), (Kind::CardRtTiles, 2, 8),
        ] {
            assert_eq!(kind.resolved(tiny), kind);
            assert_eq!(card_heap_size(kind, tiny), tiny_mib << 20);
            assert_eq!(card_heap_size(kind, small), small_mib << 20);
            let cap = if kind == Kind::CardSlabs { tiny_mib << 20 } else { tiny_mib << 19 };
            assert_eq!(piece_len(kind, cap, card_heap_size(kind, tiny)), Some(cap));
            assert_eq!(piece_len(kind, cap + 1, card_heap_size(kind, tiny)), None);
        }
    }

    #[test]
    fn high_vram_uses_the_legacy_card_heap_and_spare_policy() {
        for vram in [10 << 30, 16 << 30, 20 << 30, 96 << 30] {
            for kind in CARD_KINDS {
                assert_eq!(kind.resolved(vram), Kind::Card);
                assert_eq!(card_heap_size(kind, vram), 128 << 20);
                assert_eq!(piece_len(kind, 32 << 20, card_heap_size(kind, vram)), Some(32 << 20));
            }
            assert_eq!(card_spares_for(None, vram), if vram >= 20 << 30 { 6 } else { 1 });
        }
    }

    #[test]
    #[ignore = "requires a real D3D12 adapter"]
    fn d3d12_lowend_heaps_split_and_trim_under_6gb_budget() {
        crate::cardmem::isolated_gpu_test(
            concat!(module_path!(), "::d3d12_lowend_heaps_split_and_trim_under_6gb_budget"), Some("6144"), || {
                crate::cardmem::ask(Some(6 << 30));
                let host = crate::host::host().expect("D3D12 host");
                assert_eq!(host.adapter_memory(), 6 << 30);
                assert_eq!(crate::cardmem::figures().expect("DXGI budget").budget, 6 << 30);
                let card = tiles(&host.device, Kind::Card, crate::hostmem::Pool::Copies, STEP).expect("transient");
                let slab = tiles(&host.device, Kind::CardSlabs, crate::hostmem::Pool::RayTracing, STEP).expect("slab");
                let rt = tiles(&host.device, Kind::CardRtTiles, crate::hostmem::Pool::RayTracing, STEP).expect("RT tiles");
                let tile = tiles(&host.device, Kind::CardTiles, crate::hostmem::Pool::Geometry, STEP).expect("geometry tiles");
                let pieces = [&card, &slab, &rt, &tile];
                for (i, a) in pieces.iter().enumerate() {
                    for b in &pieces[i + 1..] {
                        assert_ne!(a.heap(), b.heap());
                    }
                    assert_eq!(unsafe { a.heap().GetDesc().SizeInBytes }, card_heap_size(a.kind, 6 << 30));
                }
                let used = host.video_memory().expect("live heap usage")[1];
                drop((card, slab, rt, tile));
                trim_idle();
                let census = card_census();
                for kind in [Kind::CardSlabs, Kind::CardRtTiles] {
                    let (_, created, released, live) = census.iter().copied().find(|e| e.0 == kind).unwrap();
                    assert_eq!((created, released, live), (1, 1, 0));
                }
                let trimmed = host.video_memory().expect("trimmed heap usage")[1];
                assert!(used.saturating_sub(trimmed) >= 2 << 20, "DXGI usage {used} -> {trimmed}");
            },
        );
    }
}
