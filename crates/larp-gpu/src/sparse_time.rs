//! Release timing of selected title shaders (`LARP_TIME_HASH`), full-frame
//! per-phase & per-op attribution (`LARP_TIME_PHASES=1`), and sampled
//! top-N shader profiling (`LARP_TIME_TOP=N`). A pair gets a query slot for
//! the life of the recording and any pending resolve; the slot is never
//! resolved until its list was submitted. A per-queue batch rides the front
//! of the next normal submission, with that submission's existing fence.

pub(crate) mod model;

use std::collections::{HashMap, VecDeque};
use std::fmt::Write;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

use crate::host::HostList;
pub(crate) use model::OpCat;
use model::{
    FenceRing, PhaseKey, PhaseStats, TARGETS, Targets, TopShaderMeta, TopStats, parse_top_config,
    percentile_index,
};

const HASH_ONLY_PAIRS: usize = 1024;
const FULL_PAIRS: usize = 16_384; // 32,768 timestamp query slots
const FLIGHTS: usize = 4;
const QUEUES: usize = 2;
const PAIR_BYTES: usize = 2 * size_of::<u64>();
const MAX_AGE: u64 = 8;
const MAX_SAMPLES_PER_HASH: usize = 128 * 1024;

static ENABLED: AtomicBool = AtomicBool::new(false);
static HASH_ENABLED: AtomicBool = AtomicBool::new(false);
static PHASES_ENABLED: AtomicBool = AtomicBool::new(false);
static TOP_ENABLED: AtomicBool = AtomicBool::new(false);
static TOP_SAMPLE_ACTIVE: AtomicBool = AtomicBool::new(false);

static TIMER: OnceLock<Timer> = OnceLock::new();
static UNRECORDED: AtomicU64 = AtomicU64::new(0);
static PHASE_OVERFLOW: AtomicU64 = AtomicU64::new(0);
static TOP_OVERFLOW: AtomicU64 = AtomicU64::new(0);

static TOP_N_CONFIG: OnceLock<(usize, u64)> = OnceLock::new();
static TOP_CATALOG: std::sync::LazyLock<Mutex<TopCatalog>> = std::sync::LazyLock::new(|| Mutex::new(TopCatalog::new()));

static CUMULATIVE_PHASES: Mutex<Option<(u64, PhaseStats)>> = Mutex::new(None);
static CUMULATIVE_TOP: Mutex<Option<TopStats>> = Mutex::new(None);

struct TopCatalog {
    entries: Vec<TopShaderMeta>,
    by_key: HashMap<(String, &'static str), u32>,
}

impl TopCatalog {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            by_key: HashMap::new(),
        }
    }

    fn intern_short(&mut self, stage: &'static str, hash: &str, replaced: bool) -> u32 {
        let key = (hash.to_owned(), stage);
        if let Some(&id) = self.by_key.get(&key) {
            self.entries[id as usize].replaced |= replaced;
            return id;
        }
        let id = self.entries.len() as u32;
        self.entries
            .push(TopShaderMeta::with_short_stage(stage, hash, replaced));
        self.by_key.insert(key, id);
        id
    }
}

fn top_config() -> (usize, u64) {
    *TOP_N_CONFIG.get_or_init(|| {
        let top_raw = std::env::var("LARP_TIME_TOP").ok();
        let stride_raw = std::env::var("LARP_TIME_TOP_STRIDE").ok();
        parse_top_config(top_raw.as_deref(), stride_raw.as_deref())
    })
}

#[inline]
pub(crate) fn enabled() -> bool {
    ENABLED.load(Relaxed)
}

#[inline]
pub(crate) fn hash_enabled() -> bool {
    HASH_ENABLED.load(Relaxed)
}

#[inline]
pub(crate) fn phases_enabled() -> bool {
    PHASES_ENABLED.load(Relaxed)
}

pub(crate) fn init(device: &ID3D12Device, queues: [&ID3D12CommandQueue; QUEUES]) {
    let targets = match std::env::var_os("LARP_TIME_HASH") {
        None => None,
        Some(spec) => match spec.to_str() {
            None => {
                tracing::warn!("LARP_TIME_HASH: expected UTF-8 hexadecimal shader hashes");
                None
            }
            Some(spec) => match Targets::parse(spec) {
                Ok(t) if t.names().is_empty() => None,
                Ok(t) => Some(t),
                Err(error) => {
                    tracing::warn!(error, "LARP_TIME_HASH: timer disabled");
                    None
                }
            },
        },
    };
    let phases = larp_core::opts::env_on("LARP_TIME_PHASES");
    let (top_n, top_stride) = top_config();
    if targets.is_none() && !phases && top_n == 0 {
        return;
    }

    let pairs = if phases || top_n > 0 {
        FULL_PAIRS
    } else {
        HASH_ONLY_PAIRS
    };
    match Timer::new(device, queues, targets, phases, top_n, top_stride, pairs) {
        Ok(timer) => {
            if let Some(t) = &timer.targets {
                tracing::info!(hashes = ?t.names(), "LARP_TIME_HASH: sparse GPU timer enabled");
                HASH_ENABLED.store(true, Relaxed);
            }
            if timer.phases {
                tracing::info!(
                    query_slots = pairs * 2,
                    "LARP_TIME_PHASES=1: full-frame phase & operation GPU profiler enabled"
                );
                *CUMULATIVE_PHASES.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some((0, PhaseStats::default()));
                PHASES_ENABLED.store(true, Relaxed);
            }
            if timer.top_n > 0 {
                tracing::info!(
                    top_n = timer.top_n,
                    stride = timer.top_stride,
                    query_slots = pairs * 2,
                    "LARP_TIME_TOP: sampled shader GPU profiler enabled"
                );
                *CUMULATIVE_TOP.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(TopStats::default());
                TOP_ENABLED.store(true, Relaxed);
                TOP_SAMPLE_ACTIVE.store(true, Relaxed);
            }
            let _ = TIMER.set(timer);
            ENABLED.store(true, Relaxed);
        }
        Err(error) => tracing::warn!(%error, "sparse_time: timestamp resources unavailable"),
    }
}

pub(crate) fn targets(shaders: &[Arc<crate::pipeline::Shader>]) -> u16 {
    TIMER.get().and_then(|t| t.targets.as_ref()).map_or(0, |t| {
        t.mask(shaders.iter().map(|shader| shader.hash.as_str()))
    })
}

fn register_top_with(
    shaders: &[Arc<crate::pipeline::Shader>],
    stage_of: impl Fn(&crate::pipeline::Shader) -> &'static str,
) -> &'static [u32] {
    if top_config().0 == 0 {
        return &[];
    }
    let mut catalog = TOP_CATALOG.lock().unwrap_or_else(|e| e.into_inner());
    let ids: Vec<u32> = shaders
        .iter()
        .map(|shader| {
            let replaced = shader.translated().is_some_and(|t| t.replaced);
            catalog.intern_short(stage_of(shader), &shader.hash, replaced)
        })
        .collect();
    if ids.is_empty() {
        return &[];
    }
    Box::leak(ids.into_boxed_slice())
}

pub(crate) fn register_top_pipeline(shaders: &[Arc<crate::pipeline::Shader>]) -> &'static [u32] {
    register_top_with(shaders, |shader| model::short_stage(shader.stage))
}

pub(crate) fn register_top_indirect_compute(
    shaders: &[Arc<crate::pipeline::Shader>],
) -> &'static [u32] {
    register_top_with(shaders, |_| "CS_IND")
}

enum StampKind {
    Hash(u16),
    Phase {
        phase: PhaseKey,
        op: OpCat,
        calls: AtomicU32,
        draws: AtomicU32,
    },
    Top {
        shaders: &'static [u32],
        phase_id: Option<u32>,
    },
}

pub(crate) struct Stamp {
    index: u32,
    kind: StampKind,
    // 0: recorded, 1: sent once, 2: recorded list replayed.
    sends: AtomicU8,
}

impl Stamp {
    fn bump_phase(&self, calls: u32, draws: u32) {
        if let StampKind::Phase {
            calls: c, draws: d, ..
        } = &self.kind
        {
            c.fetch_add(calls, Relaxed);
            if draws != 0 {
                d.fetch_add(draws, Relaxed);
            }
        }
    }
}

impl Drop for Stamp {
    fn drop(&mut self) {
        TIMER
            .get()
            .unwrap()
            .free
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(self.index);
    }
}

pub(crate) struct OpenPhase {
    index: u32,
    phase: PhaseKey,
    op: OpCat,
    stamp: Arc<Stamp>,
}

pub(crate) struct Span<'a> {
    list: &'a ID3D12GraphicsCommandList,
    index: u32,
    heap: &'static ID3D12QueryHeap,
}

impl Drop for Span<'_> {
    fn drop(&mut self) {
        // SAFETY: the caller's list is still recording, with the slot held by it.
        unsafe {
            self.list
                .EndQuery(self.heap, D3D12_QUERY_TYPE_TIMESTAMP, self.index + 1)
        };
    }
}

#[inline]
pub(crate) fn begin(list: &HostList, targets: u16) -> Option<Span<'_>> {
    if hash_enabled() && targets != 0 {
        record(list, StampKind::Hash(targets))
    } else {
        None
    }
}

#[inline]
pub(crate) fn begin_top<'a>(list: &'a HostList, shaders: &'static [u32]) -> Option<Span<'a>> {
    if TOP_SAMPLE_ACTIVE.load(Relaxed) && !shaders.is_empty() {
        record_top(list, shaders)
    } else {
        None
    }
}

#[cold]
fn record_top<'a>(list: &'a HostList, shaders: &'static [u32]) -> Option<Span<'a>> {
    let timer = TIMER.get()?;
    let index = timer.free.lock().unwrap_or_else(|e| e.into_inner()).pop();
    let Some(index) = index else {
        TOP_OVERFLOW.fetch_add(1, Relaxed);
        UNRECORDED.fetch_add(1, Relaxed);
        return None;
    };
    let (phase_id, _) = crate::cardzones::current_phase();
    list.keep_stamp(Arc::new(Stamp {
        index,
        kind: StampKind::Top { shaders, phase_id },
        sends: AtomicU8::new(0),
    }));
    // SAFETY: an open list, a live query heap, and a slot owned by this recording.
    unsafe {
        list.list
            .EndQuery(&timer.heap, D3D12_QUERY_TYPE_TIMESTAMP, index * 2)
    };
    Some(Span {
        list: &list.list,
        index: index * 2,
        heap: &timer.heap,
    })
}

#[inline]
pub(crate) fn note_phase_op(list: &HostList, op: OpCat, draws: u32) {
    if !phases_enabled() {
        return;
    }
    record_coalesced_phase(list, op, draws);
}

#[cold]
fn record_coalesced_phase(list: &HostList, op: OpCat, draws: u32) {
    let Some(timer) = TIMER.get() else { return };
    let (id, name) = crate::cardzones::current_phase();
    let phase = PhaseKey { id, name };
    let mut guard = list.open_phase.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(open) = guard.as_ref()
        && open.phase == phase
        && open.op == op
    {
        open.stamp.bump_phase(1, draws);
        return;
    }
    if let Some(prev) = guard.take() {
        // SAFETY: the list is still recording and owns `prev.index`.
        unsafe {
            list.list
                .EndQuery(&timer.heap, D3D12_QUERY_TYPE_TIMESTAMP, prev.index * 2 + 1)
        };
    }
    let index = timer.free.lock().unwrap_or_else(|e| e.into_inner()).pop();
    let Some(index) = index else {
        PHASE_OVERFLOW.fetch_add(1, Relaxed);
        UNRECORDED.fetch_add(1, Relaxed);
        return;
    };
    let stamp = Arc::new(Stamp {
        index,
        kind: StampKind::Phase {
            phase,
            op,
            calls: AtomicU32::new(1),
            draws: AtomicU32::new(draws),
        },
        sends: AtomicU8::new(0),
    });
    list.keep_stamp(stamp.clone());
    // SAFETY: an open list, a live query heap, and a slot owned by this recording.
    unsafe {
        list.list
            .EndQuery(&timer.heap, D3D12_QUERY_TYPE_TIMESTAMP, index * 2)
    };
    *guard = Some(OpenPhase {
        index,
        phase,
        op,
        stamp,
    });
}

#[inline]
pub(crate) fn begin_phase_exact(list: &HostList, op: OpCat, draws: u32) -> Option<Span<'_>> {
    if !phases_enabled() {
        return None;
    }
    record_exact_phase(list, op, draws)
}

#[cold]
fn record_exact_phase(list: &HostList, op: OpCat, draws: u32) -> Option<Span<'_>> {
    let timer = TIMER.get()?;
    close_open_phase(list, timer);
    let (id, name) = crate::cardzones::current_phase();
    let phase = PhaseKey { id, name };
    let index = timer.free.lock().unwrap_or_else(|e| e.into_inner()).pop();
    let Some(index) = index else {
        PHASE_OVERFLOW.fetch_add(1, Relaxed);
        UNRECORDED.fetch_add(1, Relaxed);
        return None;
    };
    list.keep_stamp(Arc::new(Stamp {
        index,
        kind: StampKind::Phase {
            phase,
            op,
            calls: AtomicU32::new(1),
            draws: AtomicU32::new(draws),
        },
        sends: AtomicU8::new(0),
    }));
    // SAFETY: an open list, a live query heap, and a slot owned by this recording.
    unsafe {
        list.list
            .EndQuery(&timer.heap, D3D12_QUERY_TYPE_TIMESTAMP, index * 2)
    };
    Some(Span {
        list: &list.list,
        index: index * 2,
        heap: &timer.heap,
    })
}

#[inline]
pub(crate) fn close_list(list: &HostList) {
    if !phases_enabled() {
        return;
    }
    if let Some(timer) = TIMER.get() {
        close_open_phase(list, timer);
    }
}

#[inline]
pub(crate) fn clear_list(list: &HostList) {
    if !phases_enabled() {
        return;
    }
    *list.open_phase.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

fn close_open_phase(list: &HostList, timer: &Timer) {
    let mut guard = list.open_phase.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(prev) = guard.take() {
        // SAFETY: the list is still recording and owns `prev.index`.
        unsafe {
            list.list
                .EndQuery(&timer.heap, D3D12_QUERY_TYPE_TIMESTAMP, prev.index * 2 + 1)
        };
    }
}

#[cold]
fn record(list: &HostList, kind: StampKind) -> Option<Span<'_>> {
    let timer = TIMER.get()?;
    let index = timer.free.lock().unwrap_or_else(|e| e.into_inner()).pop();
    let Some(index) = index else {
        UNRECORDED.fetch_add(1, Relaxed);
        return None;
    };
    list.keep_stamp(Arc::new(Stamp {
        index,
        kind,
        sends: AtomicU8::new(0),
    }));
    // SAFETY: an open list, a live query heap, and a slot owned by this recording.
    unsafe {
        list.list
            .EndQuery(&timer.heap, D3D12_QUERY_TYPE_TIMESTAMP, index * 2)
    };
    Some(Span {
        list: &list.list,
        index: index * 2,
        heap: &timer.heap,
    })
}

pub(crate) fn unrecorded() -> u64 {
    UNRECORDED.load(Relaxed)
}

pub(crate) fn phase_overflow() -> u64 {
    PHASE_OVERFLOW.load(Relaxed)
}

pub(crate) fn top_overflow() -> u64 {
    TOP_OVERFLOW.load(Relaxed)
}

#[derive(Default)]
struct HashStats {
    count: u64,
    total: f64,
    distribution: Vec<f64>,
}

#[derive(Default)]
pub(crate) struct Stats {
    hashes: [HashStats; TARGETS],
    phases: PhaseStats,
    top: TopStats,
    queued: u64,
    finished: u64,
    dropped: u64,
}

pub(crate) type Report = Arc<Mutex<Stats>>;

impl Stats {
    fn record_hash(&mut self, mut targets: u16, us: f64) {
        while targets != 0 {
            let i = targets.trailing_zeros() as usize;
            targets &= targets - 1;
            let hash = &mut self.hashes[i];
            hash.count += 1;
            hash.total += us;
            if hash.distribution.len() < MAX_SAMPLES_PER_HASH {
                hash.distribution.push(us);
            }
        }
    }

    pub(crate) fn write(&mut self, out: &mut String, frames: u64) {
        let Some(timer) = TIMER.get() else {
            out.push_str("null");
            return;
        };
        let Some(targets) = &timer.targets else {
            out.push_str("null");
            return;
        };
        let frames = frames.max(1) as f64;
        let unresolved = self.queued - self.finished - self.dropped;
        let _ = write!(
            out,
            "{{\"queued_pairs\":{},\"dropped_pairs\":{},\"unresolved_pairs\":{},\"hashes\":{{",
            self.queued, self.dropped, unresolved
        );
        for (i, (name, hash)) in targets.names().iter().zip(&mut self.hashes).enumerate() {
            if i > 0 {
                out.push(',');
            }
            let shown = |value: Option<f64>| {
                value.map_or_else(|| "null".to_owned(), |us| format!("{us:.3}"))
            };
            let mean = (hash.count != 0).then(|| hash.total / hash.count as f64);
            hash.distribution.sort_unstable_by(f64::total_cmp);
            let percentile = |p| {
                shown(
                    hash.distribution
                        .get(percentile_index(hash.distribution.len(), p))
                        .copied(),
                )
            };
            let _ = write!(
                out,
                "\"{name}\":{{\"count\":{},\"count_per_frame\":{:.3},\"mean_us\":{},\"p50_us\":{},\"p95_us\":{},\"total_us_per_frame\":{:.3},\"percentile_samples\":{}}}",
                hash.count,
                hash.count as f64 / frames,
                shown(mean),
                percentile(50),
                percentile(95),
                hash.total / frames,
                hash.distribution.len()
            );
        }
        out.push_str("}}");
    }

    pub(crate) fn write_extra(
        &mut self,
        out: &mut String,
        frames: u64,
        phase_overflow_drops: u64,
        top_overflow_drops: u64,
    ) {
        let Some(timer) = TIMER.get() else {
            return;
        };
        if timer.phases {
            self.phases.overflow_drops = phase_overflow_drops;
            self.phases.write_json_fields(out, frames);
        }
        if timer.top_n > 0 {
            self.top.overflow_drops = top_overflow_drops;
            let catalog = TOP_CATALOG.lock().unwrap_or_else(|e| e.into_inner());
            self.top.write_json_fields(out, timer.top_n, &catalog.entries);
        }
    }
}

struct Batch {
    frame: u64,
    stamps: Vec<Arc<Stamp>>,
    report: Report,
}

impl Batch {
    fn drop_samples(self) {
        self.report.lock().unwrap_or_else(|e| e.into_inner()).dropped += self.stamps.len() as u64;
    }
}

struct Slot {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    batch: Option<Batch>,
}

struct Queue {
    pending: Vec<Arc<Stamp>>,
    ready: VecDeque<Batch>,
    slots: [Option<Slot>; FLIGHTS],
    ring: FenceRing<FLIGHTS>,
}

impl Queue {
    fn new() -> Self {
        Self {
            pending: Vec::new(),
            ready: VecDeque::new(),
            slots: Default::default(),
            ring: FenceRing::new(),
        }
    }
}

struct Timer {
    device: ID3D12Device,
    heap: ID3D12QueryHeap,
    readback: ID3D12Resource,
    targets: Option<Targets>,
    phases: bool,
    top_n: usize,
    top_stride: u64,
    pairs: usize,
    slice_bytes: usize,
    ticks_hz: [u64; QUEUES],
    free: Mutex<Vec<u32>>,
    queues: Mutex<[Queue; QUEUES]>,
}

impl Timer {
    fn new(
        device: &ID3D12Device,
        queues: [&ID3D12CommandQueue; QUEUES],
        targets: Option<Targets>,
        phases: bool,
        top_n: usize,
        top_stride: u64,
        pairs: usize,
    ) -> windows::core::Result<Self> {
        let slice_bytes = pairs * PAIR_BYTES;
        // SAFETY: ordinary creation on the runtime's two direct queues.
        unsafe {
            let ticks_hz = [
                queues[0].GetTimestampFrequency()?,
                queues[1].GetTimestampFrequency()?,
            ];
            if ticks_hz.contains(&0) {
                return Err(windows::core::Error::empty());
            }
            let mut heap = None;
            device.CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                    Count: (pairs * 2) as u32,
                    NodeMask: 0,
                },
                &mut heap,
            )?;
            let mut readback = None;
            device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_READBACK,
                    ..Default::default()
                },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: (QUEUES * FLIGHTS * slice_bytes) as u64,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut readback,
            )?;
            Ok(Self {
                device: device.clone(),
                heap: heap.ok_or_else(windows::core::Error::empty)?,
                readback: readback.ok_or_else(windows::core::Error::empty)?,
                targets,
                phases,
                top_n,
                top_stride,
                pairs,
                slice_bytes,
                ticks_hz,
                free: Mutex::new((0..pairs as u32).rev().collect()),
                queues: Mutex::new(std::array::from_fn(|_| Queue::new())),
            })
        }
    }

    fn slice(&self, queue: usize, slot: usize) -> usize {
        (queue * FLIGHTS + slot) * self.slice_bytes
    }

    fn new_slot(&self, queue: usize) -> windows::core::Result<Slot> {
        let kind = if queue == crate::queues::COMPUTE {
            crate::queues::compute_type()
        } else {
            D3D12_COMMAND_LIST_TYPE_DIRECT
        };
        // SAFETY: lane kind matches the queue type and uses our own allocator per in-flight slice.
        unsafe {
            let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(kind)?;
            let list: ID3D12GraphicsCommandList =
                self.device.CreateCommandList(0, kind, &allocator, None)?;
            list.Close()?;
            Ok(Slot {
                allocator,
                list,
                batch: None,
            })
        }
    }

    fn resolve(
        &self,
        slot: &Slot,
        queue: usize,
        index: usize,
        stamps: &[Arc<Stamp>],
    ) -> windows::core::Result<ID3D12CommandList> {
        let offset = self.slice(queue, index);
        let native = slot.list.cast()?;
        // SAFETY: the slot has been consumed or never used, and all queries
        // were issued by work already sent to this same queue. Only adjacent,
        // submitted query indices are joined; gaps may be uninitialized.
        unsafe {
            slot.allocator.Reset()?;
            slot.list.Reset(&slot.allocator, None)?;
            let mut i = 0;
            while i < stamps.len() {
                let first = stamps[i].index;
                let mut end = i + 1;
                while end < stamps.len() && stamps[end].index == first + (end - i) as u32 {
                    end += 1;
                }
                slot.list.ResolveQueryData(
                    &self.heap,
                    D3D12_QUERY_TYPE_TIMESTAMP,
                    2 * first,
                    2 * (end - i) as u32,
                    &self.readback,
                    (offset + i * PAIR_BYTES) as u64,
                );
                i = end;
            }
            slot.list.Close()?;
        }
        Ok(native)
    }

    fn land(&self, queue: usize, index: usize, batch: Batch) -> windows::core::Result<()> {
        let offset = self.slice(queue, index);
        let range = D3D12_RANGE {
            Begin: offset,
            End: offset + batch.stamps.len() * PAIR_BYTES,
        };
        let mut pointer = std::ptr::null_mut();
        // SAFETY: the owning queue fence has passed. Other in-flight
        // resolves write disjoint slices.
        unsafe { self.readback.Map(0, Some(&range), Some(&mut pointer)) }?;
        let mut local_phases = PhaseStats::default();
        let mut local_top = TopStats::default();
        let mut has_phase = false;
        let mut has_top = false;
        {
            let mut report = batch.report.lock().unwrap_or_else(|e| e.into_inner());
            for (i, stamp) in batch.stamps.iter().enumerate() {
                // SAFETY: two aligned u64s inside the completed mapped range.
                let pair =
                    unsafe { pointer.cast::<u64>().add(offset / size_of::<u64>() + i * 2) };
                let (start, end) = unsafe { (*pair, *pair.add(1)) };
                if stamp.sends.load(Relaxed) == 1
                    && let Some(ticks) = end.checked_sub(start)
                {
                    let us = ticks as f64 * 1_000_000.0 / self.ticks_hz[queue] as f64;
                    match &stamp.kind {
                        StampKind::Hash(targets) => report.record_hash(*targets, us),
                        StampKind::Phase {
                            phase,
                            op,
                            calls,
                            draws,
                        } => {
                            let c = u64::from(calls.load(Relaxed));
                            let d = u64::from(draws.load(Relaxed));
                            report.phases.record(*phase, *op, us, c, d);
                            local_phases.record(*phase, *op, us, c, d);
                            has_phase = true;
                        }
                        StampKind::Top { shaders, phase_id } => {
                            report.top.record(shaders, *phase_id, us);
                            local_top.record(shaders, *phase_id, us);
                            has_top = true;
                        }
                    }
                    report.finished += 1;
                } else {
                    report.dropped += 1;
                }
            }
        }
        // SAFETY: paired with Map; the CPU only read the mapped range.
        unsafe { self.readback.Unmap(0, Some(&D3D12_RANGE::default())) };
        if has_phase {
            if let Some((_, cum)) = CUMULATIVE_PHASES
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_mut()
            {
                cum.merge(&local_phases);
            }
        }
        if has_top {
            if let Some(cum) = CUMULATIVE_TOP
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_mut()
            {
                cum.merge(&local_top);
            }
        }
        Ok(())
    }
}

/// Called under the host submission lock for lists that will run on this queue.
pub(crate) fn submitted(queue: usize, stamps: &[Arc<Stamp>]) {
    if stamps.is_empty() {
        return;
    }
    let timer = TIMER.get().unwrap();
    let mut queues = timer.queues.lock().unwrap_or_else(|e| e.into_inner());
    for stamp in stamps {
        if stamp.sends.compare_exchange(0, 1, Relaxed, Relaxed).is_ok() {
            queues[queue].pending.push(stamp.clone());
        } else {
            // Replay overwrites the same pair. Keep only unambiguous samples.
            stamp.sends.store(2, Relaxed);
            UNRECORDED.fetch_add(1, Relaxed);
        }
    }
}

/// A single resolve batch per queue and frame. Return its native list to
/// prepend to the next existing submission; no separate execution or signal.
pub(crate) fn prepare(queue: usize) -> Option<(usize, ID3D12CommandList)> {
    let timer = TIMER.get()?;
    let mut queues = timer.queues.lock().unwrap_or_else(|e| e.into_inner());
    let q = &mut queues[queue];
    let index = q.ring.vacant()?;
    let mut batch = q.ready.pop_front()?;
    let count = batch.stamps.len();
    batch.stamps.retain(|stamp| stamp.sends.load(Relaxed) == 1);
    batch.report.lock().unwrap_or_else(|e| e.into_inner()).dropped +=
        (count - batch.stamps.len()) as u64;
    if batch.stamps.is_empty() {
        return None;
    }
    if batch.stamps.len() > timer.pairs {
        let excess = batch.stamps.len() - timer.pairs;
        batch.stamps.truncate(timer.pairs);
        batch.report.lock().unwrap_or_else(|e| e.into_inner()).dropped += excess as u64;
    }
    batch.stamps.sort_unstable_by_key(|stamp| stamp.index);
    let slot = &mut q.slots[index];
    let prepared = (|| {
        if slot.is_none() {
            *slot = Some(timer.new_slot(queue)?);
        }
        timer.resolve(slot.as_ref().unwrap(), queue, index, &batch.stamps)
    })();
    match prepared {
        Ok(native) => {
            slot.as_mut().unwrap().batch = Some(batch);
            Some((index, native))
        }
        Err(error) => {
            tracing::warn!(%error, "sparse_time: resolve list unavailable");
            batch.drop_samples();
            *slot = None;
            None
        }
    }
}

pub(crate) fn sent(queue: usize, slot: usize, fence: u64) {
    TIMER.get().unwrap().queues.lock().unwrap_or_else(|e| e.into_inner())[queue]
        .ring
        .sent(slot, fence);
}

pub(crate) fn boundary(frame: u64, report: Option<&Report>, fences: &[ID3D12Fence; QUEUES]) {
    boundary_inner(frame, report, fences, true);
}

pub(crate) fn drain_shutdown(frame: u64, report: Option<&Report>, fences: &[ID3D12Fence; QUEUES]) {
    boundary_inner(frame, report, fences, false);
}

fn boundary_inner(
    frame: u64,
    report: Option<&Report>,
    fences: &[ID3D12Fence; QUEUES],
    count_frame: bool,
) {
    let timer = TIMER.get().unwrap();
    if count_frame && timer.phases {
        if let Some((frames, _)) = CUMULATIVE_PHASES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            *frames += 1;
        }
    }
    if count_frame && timer.top_n > 0 {
        let was_sampled = TOP_SAMPLE_ACTIVE.load(Relaxed);
        if was_sampled {
            if let Some(report) = report {
                report.lock().unwrap_or_else(|e| e.into_inner()).top.sampled_frames += 1;
            }
            if let Some(cum) = CUMULATIVE_TOP
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_mut()
            {
                cum.sampled_frames += 1;
            }
        }
        TOP_SAMPLE_ACTIVE.store(frame % timer.top_stride == 0, Relaxed);
    }

    let mut queues = timer.queues.lock().unwrap_or_else(|e| e.into_inner());
    for (queue, q) in queues.iter_mut().enumerate() {
        // SAFETY: nonblocking query of this queue's normal fence.
        let done = unsafe { fences[queue].GetCompletedValue() };
        for index in 0..FLIGHTS {
            if q.ring.readable(index, done) {
                let batch = q.slots[index].as_mut().unwrap().batch.take().unwrap();
                let count = batch.stamps.len() as u64;
                let report = batch.report.clone();
                if let Err(error) = timer.land(queue, index, batch) {
                    report.lock().unwrap_or_else(|e| e.into_inner()).dropped += count;
                    tracing::warn!(%error, "sparse_time: readback failed");
                }
                q.ring.consumed(index);
            }
        }
        while q
            .ready
            .front()
            .is_some_and(|b| frame.saturating_sub(b.frame) >= MAX_AGE)
        {
            q.ready.pop_front().unwrap().drop_samples();
        }
        if let Some(report) = report
            && !q.pending.is_empty()
        {
            let stamps = std::mem::take(&mut q.pending);
            report.lock().unwrap_or_else(|e| e.into_inner()).queued += stamps.len() as u64;
            q.ready.push_back(Batch {
                frame,
                stamps,
                report: report.clone(),
            });
        } else {
            q.pending.clear();
        }
    }
}

pub(crate) fn log_shutdown_summary() {
    let Some(timer) = TIMER.get() else {
        return;
    };
    if timer.phases {
        let mut guard = CUMULATIVE_PHASES.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((frames, stats)) = guard.as_mut() {
            stats.overflow_drops = PHASE_OVERFLOW.load(Relaxed);
            let frames = (*frames).max(1);
            tracing::info!(
                frames,
                overflow_drops = stats.overflow_drops,
                "LARP_TIME_PHASES shutdown summary:"
            );
            for (phase, ms, calls, draws) in stats.top_phases(frames, 40) {
                tracing::info!(
                    phase = %phase,
                    ms_per_frame = format_args!("{ms:.4}"),
                    calls_per_frame = format_args!("{calls:.2}"),
                    draws_per_frame = format_args!("{draws:.2}"),
                    "  gpu_phase"
                );
            }
            for (op, ms, calls, draws) in stats.top_ops(frames) {
                tracing::info!(
                    op,
                    ms_per_frame = format_args!("{ms:.4}"),
                    calls_per_frame = format_args!("{calls:.2}"),
                    draws_per_frame = format_args!("{draws:.2}"),
                    "  gpu_op"
                );
            }
        }
    }
    if timer.top_n > 0 {
        let mut guard = CUMULATIVE_TOP.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(stats) = guard.as_mut() {
            stats.overflow_drops = TOP_OVERFLOW.load(Relaxed);
            let catalog = TOP_CATALOG.lock().unwrap_or_else(|e| e.into_inner());
            let total_ms = stats.total_us / (1_000.0 * stats.sampled_frames.max(1) as f64);
            tracing::info!(
                sampled_frames = stats.sampled_frames,
                gpu_top_total_ms = format_args!("{total_ms:.4}"),
                overflow_drops = stats.overflow_drops,
                "LARP_TIME_TOP shutdown summary (top {}):",
                timer.top_n
            );
            for (rank, (meta, ms, calls, mean_us, dominant_phase)) in
                stats.ranked(timer.top_n, &catalog.entries).into_iter().enumerate()
            {
                let phase_str = match dominant_phase {
                    Some(id) => id.to_string(),
                    None => "none".to_owned(),
                };
                tracing::info!(
                    rank = rank + 1,
                    shader = %meta.key,
                    phase = %phase_str,
                    replaced = meta.replaced,
                    ms_per_frame = format_args!("{ms:.4}"),
                    calls_per_frame = format_args!("{calls:.2}"),
                    mean_us = format_args!("{mean_us:.2}"),
                    "  gpu_top_shader"
                );
            }
        }
    }
}
