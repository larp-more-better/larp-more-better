// SPDX-License-Identifier: GPL-3.0-or-later
// Includes audio decoder integration ported from dasidk/bandaid (dsvk/bandaid);
// modified 2026-12-10 for larp (see THIRD-PARTY.md).

//! The console's audio decoder (`xapu.dll`): Opus packets in, float PCM out,
//! and its sample-rate converter (Opus decoded then converted, or float PCM
//! converted), driven by a pitch that ramps toward a target.
//!
//! A title connects once for one kind of processing, gets a block of memory
//! for its packets and output, and then queues per-stream commands
//! (activate, process, reset, deactivate) and dequeues one result per
//! command. We decode each command when it is queued, so its result is ready
//! at once; the order of results is the order of commands.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::alloc::Layout;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use opus_pure::OpusDecoder;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};

use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
const QUEUE_FULL: HRESULT = 0x8AC8_1000_u32 as i32;
/// No result yet, which titles poll for.
pub(crate) const PENDING_RESULTS: HRESULT = 0x8AC8_1001_u32 as i32;
const INVALID_COMMAND: HRESULT = 0x8AC8_1002_u32 as i32;
const INVALID_STREAM: HRESULT = 0x8AC8_1003_u32 as i32;
const ALREADY_ACTIVE: HRESULT = 0x8AC8_1005_u32 as i32;
const BAD_PACKET: HRESULT = 0x8AC8_1008_u32 as i32;

/// Processing kinds (`XApuProcessType`).
const DECODE_OPUS: u32 = 1;
const DECODE_CONVERT_OPUS: u32 = 2;
const CONVERT_PCM: u32 = 3;

const ACTIVATE: u32 = 1;
const DEACTIVATE: u32 = 2;
const PROCESS: u32 = 3;
const NOTIFY: u32 = 4;
const RESET: u32 = 5;

/// Command options: signal the connection's event when the result is ready;
/// give out converted frames without waiting for a whole output; (with a
/// reset) reset the decoder only.
const SIGNAL: u32 = 1;
const FLUSH: u32 = 2;
const RESET_DECODER: u32 = 4;
/// Connect options.
const DEINTERLEAVED_INPUT: u32 = 2;
const DEINTERLEAVED_OUTPUT: u32 = 4;
const RESULT_EVENT: u32 = 8;

/// The longest Opus packet duration at 48 kHz (120 ms).
const MAX_FRAMES: usize = 5760;

#[repr(C)]
pub struct ConnectInput {
    process: u32,
    streams: u32,
    commands_per_stream: u32,
    memory: u32,
    frames_per_output: u32,
    options: u32,
}

#[repr(C)]
pub struct ConnectOutput {
    memory: *mut c_void,
    result_event: HANDLE,
}

/// What every command starts with, and what its result echoes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct CommandId {
    kind: u32,
    stream: u32,
    sequence: u32,
    options: u32,
    context: u64,
}

#[repr(C, packed)]
struct Activate {
    id: CommandId,
    channels: u32,
    init_length: u32,
    init: *const c_void,
    start_pitch: f32,
    processing_length: u32,
    processing: *mut c_void,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Process {
    id: CommandId,
    pitch_ramp: f32,
    target_pitch: f32,
    first_frame: u32,
    frame_count: u32,
    input_length: u32,
    input: *const u8,
    output_length: u32,
    output: *mut u8,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct ApuResult {
    id: CommandId,
    state: u32,
    state_data: u64,
    usec: u64,
    error: HRESULT,
    frames: u32,
    output_length: u32,
    output: *mut u8,
    pitch: f32,
    input_length: u32,
    input: *const u8,
}

// SAFETY: the raw pointers are title addresses carried through, never
// dereferenced after the result is made.
unsafe impl Send for ApuResult {}

/// Opus backend selection (`LARP_OPUS=pure|lib|check`, default `pure`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpusKind {
    Pure,
    Lib,
    Check,
}

fn parse_opus_kind(raw: Option<&str>) -> OpusKind {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("lib" | "libopus") => OpusKind::Lib,
        Some("check") => OpusKind::Check,
        _ => OpusKind::Pure,
    }
}

fn opus_kind() -> OpusKind {
    static KIND: OnceLock<OpusKind> = OnceLock::new();
    *KIND.get_or_init(|| {
        let kind = parse_opus_kind(std::env::var("LARP_OPUS").ok().as_deref());
        if kind != OpusKind::Pure {
            tracing::info!(?kind, "audio decoder: Opus backend selected (LARP_OPUS)");
        }
        kind
    })
}

enum OpusBackend {
    Pure(OpusDecoder),
    Lib(larp_opus::Decoder),
    Check {
        pure: OpusDecoder,
        lib: larp_opus::Decoder,
        scratch: Vec<f32>,
    },
}

const SPARE_MOST: usize = 32;
static SPARES: Mutex<Vec<OpusBackend>> = Mutex::new(Vec::new());

impl OpusBackend {
    fn kind(&self) -> OpusKind {
        match self {
            Self::Pure(_) => OpusKind::Pure,
            Self::Lib(_) => OpusKind::Lib,
            Self::Check { .. } => OpusKind::Check,
        }
    }

    fn channels(&self) -> usize {
        match self {
            Self::Pure(d) => d.channels(),
            Self::Lib(d) => d.channels(),
            Self::Check { pure, .. } => pure.channels(),
        }
    }

    fn new_with(kind: OpusKind, rate: u32, channels: usize) -> Option<Self> {
        if rate == 48_000 {
            let mut spares = SPARES.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(pos) = spares.iter().position(|d| d.kind() == kind && d.channels() == channels) {
                return Some(spares.swap_remove(pos));
            }
        }
        match kind {
            OpusKind::Pure => OpusDecoder::new(rate as i32, channels).ok().map(Self::Pure),
            OpusKind::Lib => larp_opus::Decoder::new(rate, channels).ok().map(Self::Lib),
            OpusKind::Check => {
                let pure = OpusDecoder::new(rate as i32, channels).ok()?;
                let lib = larp_opus::Decoder::new(rate, channels).ok()?;
                Some(Self::Check {
                    pure,
                    lib,
                    scratch: Vec::new(),
                })
            }
        }
    }

    fn new(rate: u32, channels: usize) -> Option<Self> {
        Self::new_with(opus_kind(), rate, channels)
    }

    fn reset_state(&mut self) {
        match self {
            Self::Pure(d) => {
                let _ = d.reset_state();
            }
            Self::Lib(d) => {
                let _ = d.reset_state();
            }
            Self::Check { pure, lib, .. } => {
                let _ = pure.reset_state();
                let _ = lib.reset_state();
            }
        }
    }

    fn decode(&mut self, packet: &[u8], max_frames: usize, pcm: &mut [f32]) -> Result<usize, ()> {
        match self {
            Self::Pure(d) => d.decode(packet, max_frames, pcm).map_err(|_| ()),
            Self::Lib(d) => d.decode(packet, max_frames, pcm).map_err(|_| ()),
            Self::Check { pure, lib, scratch } => {
                let needed = max_frames * pure.channels();
                if scratch.len() < needed {
                    scratch.resize(needed, 0.0);
                }
                let n_pure = pure.decode(packet, max_frames, pcm).map_err(|_| ())?;
                let n_lib = lib.decode(packet, max_frames, &mut scratch[..needed]).map_err(|_| ())?;
                let samples = n_pure.min(n_lib) * pure.channels();
                let max_diff = pcm[..samples]
                    .iter()
                    .zip(&scratch[..samples])
                    .map(|(a, b)| (a - b).abs())
                    .fold(0.0f32, f32::max);
                if n_pure != n_lib || max_diff > 1e-3 {
                    static WARNED: std::sync::atomic::AtomicBool =
                        std::sync::atomic::AtomicBool::new(false);
                    if !WARNED.swap(true, Relaxed) {
                        tracing::warn!(
                            n_pure,
                            n_lib,
                            max_diff,
                            "audio decoder: LARP_OPUS=check exceeded 1e-3 tolerance"
                        );
                    }
                }
                Ok(n_pure)
            }
        }
    }
}

fn recycle_decoder(mut decoder: OpusBackend) {
    decoder.reset_state();
    let mut spares = SPARES.lock().unwrap_or_else(|e| e.into_inner());
    if spares.len() < SPARE_MOST {
        spares.push(decoder);
    }
}

pub struct Connection {
    memory: *mut u8,
    layout: Layout,
    event: HANDLE,
    options: u32,
    per_stream: u32,
    stream_count: usize,
    /// `XApuProcessType`, and the frames of each converted output.
    process: u32,
    chunk: usize,
    ahead: bool,
    pool: Option<&'static Pool>,
    work: Mutex<AheadWork>,
    result_cv: Condvar,
    state: Mutex<State>,
}

struct AheadWork {
    streams: Vec<Option<Stream>>,
    pcm_scratch: Vec<f32>,
}

#[derive(Clone, Copy)]
enum AheadCmd {
    Activate { channels: u32, start_pitch: f32 },
    Deactivate,
    Reset { decoder_only: bool },
    Notify,
    Process(Process),
}

// SAFETY: raw pointers in `Process` reference title-owned connection memory
// whose lifetime is held by the title until `XApuDequeueResult` or `XApuDisconnect`
// (which drains `work` under lock before freeing `Connection`).
unsafe impl Send for AheadCmd {}

enum Slot {
    Ready(ApuResult),
    Decoding(Arc<Job>),
}

struct State {
    streams: Vec<Option<Stream>>,
    /// Per-stream Opus decode job currently executing on `Pool` (`W6-APU-FAST`).
    lent: Vec<Option<Arc<Job>>>,
    /// Commands/results not yet dequeued, per stream (bounded by `per_stream`).
    queued: Vec<u32>,
    results: VecDeque<Slot>,
    pending: VecDeque<(AheadCmd, ApuResult)>,
    running: bool,
    commands: u32,
    dequeued: u32,
    /// Reusable Opus decode scratch buffer shared across commands on this connection.
    pcm_scratch: Vec<f32>,
}

fn lock(c: &Connection) -> std::sync::MutexGuard<'_, State> {
    c.state.lock().unwrap_or_else(|e| e.into_inner())
}

static FAST: larp_core::opts::Toggle = larp_core::opts::Toggle::new("W6-APU-FAST", false);

struct Work {
    decoder: OpusBackend,
    packet: Vec<u8>,
    command: Process,
    options: u32,
    event: usize,
    result: ApuResult,
}

// SAFETY: `Work` carries `OpusBackend` (`Send` when owning libopus decoder) and
// a copied packet + title output pointer owned by `Connection` until settled in `XApuDisconnect`.
unsafe impl Send for Work {}

enum Stage {
    Queued(Box<Work>),
    Running,
    Done {
        result: Option<ApuResult>,
        decoder: Option<OpusBackend>,
    },
}

struct Job {
    stage: Mutex<Stage>,
    finished: Condvar,
}

impl Job {
    fn wait(&self) -> std::sync::MutexGuard<'_, Stage> {
        let mut stage = self.stage.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(*stage, Stage::Done { .. }) {
            return stage;
        }
        let started = std::time::Instant::now();
        while !matches!(*stage, Stage::Done { .. }) {
            stage = self.finished.wait(stage).unwrap_or_else(|e| e.into_inner());
        }
        STATS[WAITS].fetch_add(1, Relaxed);
        STATS[WAITED_US].fetch_add(started.elapsed().as_micros() as u64, Relaxed);
        stage
    }

    fn take_decoder(&self) -> Option<OpusBackend> {
        match &mut *self.wait() {
            Stage::Done { decoder, .. } => decoder.take(),
            _ => None,
        }
    }

    fn take_result(&self) -> Option<ApuResult> {
        match &mut *self.wait() {
            Stage::Done { result, .. } => result.take(),
            _ => None,
        }
    }
}

pub struct Pool {
    jobs: Mutex<VecDeque<Arc<Job>>>,
    queued: Condvar,
}

fn pool_thread_priority() -> i32 {
    match std::env::var("LARP_W6_APU_PRIO").ok().as_deref().map(str::trim) {
        Some("normal" | "0") => 0,
        _ => -1, // THREAD_PRIORITY_BELOW_NORMAL: never MMCSS 24, never preempts render threads
    }
}

impl Pool {
    fn start(threads: usize) -> Option<&'static Pool> {
        let pool: &'static Pool = Box::leak(Box::new(Pool {
            jobs: Mutex::new(VecDeque::new()),
            queued: Condvar::new(),
        }));
        let mut started = 0;
        for n in 0..threads {
            let spawned = std::thread::Builder::new()
                .name(format!("larp apu decode {n}"))
                .spawn(move || pool.work());
            started += usize::from(spawned.is_ok());
        }
        (started > 0).then_some(pool)
    }

    fn submit(&self, job: Arc<Job>) {
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        jobs.push_back(job);
        let waiting = jobs.len() as u64;
        drop(jobs);
        STATS[MOST_WAITING].fetch_max(waiting, Relaxed);
        self.queued.notify_one();
    }

    fn work(&self) {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
            // SAFETY: keep pooled Opus workers at below-normal/normal priority, never MMCSS prio 24.
            unsafe { SetThreadPriority(GetCurrentThread(), pool_thread_priority()) };
        }
        let mut scratch = vec![0.0f32; 2 * MAX_FRAMES];
        loop {
            let job = {
                let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if let Some(job) = jobs.pop_front() {
                        break job;
                    }
                    jobs = self.queued.wait(jobs).unwrap_or_else(|e| e.into_inner());
                }
            };
            let taken = std::mem::replace(
                &mut *job.stage.lock().unwrap_or_else(|e| e.into_inner()),
                Stage::Running,
            );
            let work = match taken {
                Stage::Queued(work) => work,
                other => {
                    *job.stage.lock().unwrap_or_else(|e| e.into_inner()) = other;
                    continue;
                }
            };
            let started = std::time::Instant::now();
            let Work {
                mut decoder,
                packet,
                command,
                options,
                event,
                mut result,
            } = *work;
            process_packet(
                &mut decoder,
                options,
                &command,
                &packet,
                &mut scratch,
                &mut result,
            );
            let us = started.elapsed().as_micros() as u64;
            let signal = { result.id }.options & SIGNAL != 0 && event != 0;
            let mut stage = job.stage.lock().unwrap_or_else(|e| e.into_inner());
            *stage = Stage::Done {
                result: Some(result),
                decoder: Some(decoder),
            };
            if signal {
                // SAFETY: `event` stays valid until `XApuDisconnect` settles every `lent` job.
                unsafe { SetEvent(event as HANDLE) };
            }
            drop(stage);
            job.finished.notify_all();
            counted(us);
        }
    }
}

const DECODES: usize = 0;
const DECODE_US: usize = 1;
const WAITS: usize = 2;
const WAITED_US: usize = 3;
const MOST_WAITING: usize = 4;
const ACTIVE: usize = 5;
static STATS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
const REPORT_EVERY: u64 = 6000;

fn counted(us: u64) {
    let decodes = STATS[DECODES].fetch_add(1, Relaxed) + 1;
    STATS[DECODE_US].fetch_add(us, Relaxed);
    if decodes.is_multiple_of(REPORT_EVERY) {
        let [_, decode_us, waits, waited_us, most_waiting] =
            [DECODES, DECODE_US, WAITS, WAITED_US, MOST_WAITING].map(|i| STATS[i].swap(0, Relaxed));
        tracing::info!(
            decodes = REPORT_EVERY,
            decode_us,
            average_us = decode_us / REPORT_EVERY,
            dequeue_waits = waits,
            waited_us,
            most_waiting,
            active_streams = STATS[ACTIVE].load(Relaxed),
            "audio decoder: W6-APU-FAST decodes on the pool"
        );
    }
}

fn threads(value: Option<&str>) -> Result<usize, String> {
    match value.map(str::trim) {
        None | Some("") => Ok(4),
        Some(text) => match text.parse::<usize>() {
            Ok(n) if (1..=16).contains(&n) => Ok(n),
            _ => Err(format!("LARP_W6_APU_THREADS={text} is not 1 to 16")),
        },
    }
}

fn pool() -> Option<&'static Pool> {
    static POOL: OnceLock<Option<&'static Pool>> = OnceLock::new();
    *POOL.get_or_init(|| {
        let env_fast = std::env::var("LARP_W6_APU_FAST")
            .ok()
            .is_some_and(|v| parse_apu_ahead(Some(&v)));
        if !FAST.get() && !env_fast {
            return None;
        }
        let n = threads(std::env::var("LARP_W6_APU_THREADS").ok().as_deref()).unwrap_or_else(|why| {
            tracing::warn!("audio decoder: {why}; 4 are used");
            4
        });
        let pool = Pool::start(n);
        match pool {
            Some(_) => tracing::info!(threads = n, "audio decoder: W6-APU-FAST decodes packets on a pool"),
            None => tracing::warn!("audio decoder: W6-APU-FAST: no decode thread could be started; packets decode as queued"),
        }
        pool
    })
}

pub(crate) fn consult() {
    pool();
}

fn settle(state: &mut State, stream: usize) {
    if let Some(job) = state.lent[stream].take()
        && let Some(decoder) = job.take_decoder()
        && let Some(slot) = &mut state.streams[stream]
    {
        slot.decoder = Some(decoder);
    }
}

fn parse_apu_ahead(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"))
}

fn apu_ahead_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_apu_ahead(std::env::var("LARP_APU_AHEAD").ok().as_deref());
        if on {
            tracing::info!(
                "audio decoder: bounded async worker offload enabled (LARP_APU_AHEAD=1)"
            );
        }
        on
    })
}

pub extern "system" fn XApuConnect(
    input: *const ConnectInput,
    output: *mut ConnectOutput,
    handle: *mut *mut Connection,
) -> HRESULT {
    connect_with_mode_and_pool(input, output, handle, apu_ahead_enabled(), pool())
}

#[cfg(test)]
fn connect_with_mode(
    input: *const ConnectInput,
    output: *mut ConnectOutput,
    handle: *mut *mut Connection,
    want_ahead: bool,
) -> HRESULT {
    connect_with_mode_and_pool(input, output, handle, want_ahead, None)
}

fn connect_with_mode_and_pool(
    input: *const ConnectInput,
    output: *mut ConnectOutput,
    handle: *mut *mut Connection,
    want_ahead: bool,
    pool: Option<&'static Pool>,
) -> HRESULT {
    if input.is_null() || output.is_null() || handle.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null.
    let input = unsafe { &*input };
    if !(1..=500).contains(&input.streams)
        || !(1..=16).contains(&input.commands_per_stream)
        || input.memory == 0
    {
        return E_INVALIDARG;
    }
    // Converted outputs come in one of these sizes; decoding alone has none.
    match (input.process, input.frames_per_output) {
        (DECODE_OPUS, 0) => {}
        (DECODE_CONVERT_OPUS | CONVERT_PCM, 256 | 480 | 512 | 960 | 1024) => {}
        (DECODE_OPUS | DECODE_CONVERT_OPUS | CONVERT_PCM, _) => return E_INVALIDARG,
        (process, _) => {
            tracing::warn!(process, "audio decoder: unknown processing kind");
            return E_NOTIMPL;
        }
    }
    let Ok(layout) = Layout::from_size_align(input.memory as usize, 16) else {
        return E_INVALIDARG;
    };
    // SAFETY: non-zero size.
    let memory = unsafe { std::alloc::alloc_zeroed(layout) };
    if memory.is_null() {
        return E_OUTOFMEMORY;
    }
    let event = if input.options & RESULT_EVENT != 0 {
        // SAFETY: plain auto-reset event, no name.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            // SAFETY: allocated above with `layout`.
            unsafe { std::alloc::dealloc(memory, layout) };
            return E_OUTOFMEMORY;
        }
        event
    } else {
        std::ptr::null_mut()
    };
    let streams = input.streams as usize;
    let pool = (input.process == DECODE_OPUS).then_some(pool).flatten();
    let ahead = pool.is_none() && want_ahead && ahead::ensure_worker();
    tracing::info!(
        streams,
        memory = input.memory,
        options = input.options,
        ahead,
        pooled = pool.is_some(),
        "audio decoder connected"
    );
    let (sync_streams, async_streams) = if ahead {
        (Vec::new(), (0..streams).map(|_| None).collect())
    } else {
        ((0..streams).map(|_| None).collect(), Vec::new())
    };
    let connection = Box::new(Connection {
        memory,
        layout,
        event,
        options: input.options,
        per_stream: input.commands_per_stream,
        stream_count: streams,
        process: input.process,
        chunk: input.frames_per_output as usize,
        ahead,
        pool,
        work: Mutex::new(AheadWork {
            streams: async_streams,
            pcm_scratch: Vec::new(),
        }),
        result_cv: Condvar::new(),
        state: Mutex::new(State {
            streams: sync_streams,
            lent: vec![None; streams],
            queued: vec![0; streams],
            results: VecDeque::new(),
            pending: VecDeque::new(),
            running: false,
            commands: 0,
            dequeued: 0,
            pcm_scratch: Vec::new(),
        }),
    });
    let raw = Box::into_raw(connection);
    if ahead {
        ahead::register(raw as usize);
    }
    // SAFETY: checked non-null.
    unsafe {
        output.write(ConnectOutput {
            memory: memory.cast(),
            result_event: event,
        });
        handle.write(raw);
    }
    S_OK
}

pub extern "system" fn XApuDisconnect(handle: *mut Connection) -> HRESULT {
    if handle.is_null() {
        return E_INVALIDARG;
    }
    // Remove from the async scheduler first, then acquire `work` so any in-flight
    // worker execution on this connection has finished before teardown frees memory.
    ahead::unregister(handle as usize);
    // SAFETY: made by `XApuConnect`; disconnected once.
    let connection = unsafe { Box::from_raw(handle) };
    if connection.ahead {
        drop(connection.work.lock().unwrap_or_else(|e| e.into_inner()));
    }
    if connection.pool.is_some() {
        let mut state = lock(&connection);
        for stream in 0..state.lent.len() {
            settle(&mut state, stream);
        }
        let active = state.streams.iter().filter(|s| s.is_some()).count();
        if active > 0 {
            STATS[ACTIVE].fetch_sub(active as u64, Relaxed);
        }
    }
    {
        let mut state = lock(&connection);
        for slot in state.streams.iter_mut() {
            if let Some(mut s) = slot.take()
                && let Some(d) = s.decoder.take()
            {
                recycle_decoder(d);
            }
        }
    }
    if !connection.event.is_null() {
        // SAFETY: our event.
        unsafe { CloseHandle(connection.event) };
    }
    // SAFETY: allocated in `XApuConnect` with this layout.
    unsafe { std::alloc::dealloc(connection.memory, connection.layout) };
    S_OK
}

fn execute_cmd(
    connection: &Connection,
    _handle_addr: usize,
    streams: &mut [Option<Stream>],
    pcm_scratch: &mut Vec<f32>,
    cmd: AheadCmd,
    result: &mut ApuResult,
) {
    let id = result.id;
    let stream = id.stream as usize;
    let slot = &mut streams[stream];
    match cmd {
        AheadCmd::Activate {
            channels,
            start_pitch,
        } => {
            tracing::debug!(
                stream,
                channels,
                process = connection.process,
                "audio stream activated"
            );
            result.error = if slot.is_some() {
                ALREADY_ACTIVE
            } else {
                match Stream::new(connection.process, channels, start_pitch) {
                    Some(s) => {
                        *slot = Some(s);
                        S_OK
                    }
                    None => {
                        tracing::warn!(
                            stream,
                            channels,
                            process = connection.process,
                            "audio decoder: a stream of these channels is not taken"
                        );
                        E_INVALIDARG
                    }
                }
            };
        }
        AheadCmd::Deactivate => {
            if let Some(mut old) = slot.take()
                && let Some(d) = old.decoder.take()
            {
                recycle_decoder(d);
            }
            #[cfg(feature = "diagnostics")]
            opus_log(_handle_addr as *const Connection, stream, None);
        }
        AheadCmd::Reset { decoder_only } => {
            if let Some(s) = slot {
                s.reset(decoder_only);
            }
        }
        AheadCmd::Notify => {}
        AheadCmd::Process(command) => {
            match slot {
                Some(Stream {
                    decoder: Some(d),
                    converter: None,
                }) => {
                    process(d, connection.options, &command, pcm_scratch, result);
                }
                Some(s) => s.convert(connection, &command, pcm_scratch, result),
                None => result.error = INVALID_STREAM,
            }
            #[cfg(feature = "diagnostics")]
            opus_log(_handle_addr as *const Connection, stream, Some(result.frames));
        }
    }
    report(&id, connection.process, result);
}

pub extern "system" fn XApuEnqueueCommand(
    handle: *mut Connection,
    command: *const CommandId,
    total: *mut u32,
) -> HRESULT {
    if handle.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a connection from `XApuConnect`; every command starts with an id.
    let (connection, id) = unsafe { (&*handle, command.read_unaligned()) };
    let stream = id.stream as usize;
    if stream >= connection.stream_count {
        return INVALID_STREAM;
    }
    let cmd = match id.kind {
        ACTIVATE => {
            // SAFETY: an activate command is this struct.
            let activate = unsafe { command.cast::<Activate>().read_unaligned() };
            AheadCmd::Activate {
                channels: activate.channels,
                start_pitch: activate.start_pitch,
            }
        }
        DEACTIVATE => AheadCmd::Deactivate,
        RESET => AheadCmd::Reset {
            decoder_only: id.options & RESET_DECODER != 0,
        },
        NOTIFY => AheadCmd::Notify,
        PROCESS => {
            // SAFETY: a process command is this struct.
            AheadCmd::Process(unsafe { command.cast::<Process>().read_unaligned() })
        }
        _ => return INVALID_COMMAND,
    };
    let mut state = lock(connection);
    if state.queued[stream] >= connection.per_stream {
        return QUEUE_FULL;
    }
    let mut result = ApuResult {
        id,
        state: 0,
        state_data: 0,
        usec: 0,
        error: S_OK,
        frames: 0,
        output_length: 0,
        output: std::ptr::null_mut(),
        pitch: 1.0,
        input_length: 0,
        input: std::ptr::null(),
    };
    if connection.ahead {
        state.pending.push_back((cmd, result));
        state.queued[stream] += 1;
        state.commands = state.commands.wrapping_add(1);
        let commands = state.commands;
        drop(state);
        if !total.is_null() {
            // SAFETY: optional out parameter.
            unsafe { total.write(commands) };
        }
        ahead::schedule(handle as usize);
        return S_OK;
    }
    if let Some(pool) = connection.pool {
        settle(&mut state, stream);
        let mut decoding = None;
        let state_ref = &mut *state;
        match cmd {
            AheadCmd::Activate { channels, start_pitch } => {
                execute_cmd(
                    connection,
                    handle as usize,
                    &mut state_ref.streams,
                    &mut state_ref.pcm_scratch,
                    AheadCmd::Activate { channels, start_pitch },
                    &mut result,
                );
                if result.error == S_OK {
                    STATS[ACTIVE].fetch_add(1, Relaxed);
                }
            }
            AheadCmd::Deactivate => {
                let was_active = state_ref.streams[stream].is_some();
                execute_cmd(
                    connection,
                    handle as usize,
                    &mut state_ref.streams,
                    &mut state_ref.pcm_scratch,
                    AheadCmd::Deactivate,
                    &mut result,
                );
                if was_active {
                    STATS[ACTIVE].fetch_sub(1, Relaxed);
                }
            }
            AheadCmd::Process(command) => {
                if let Some(slot) = &mut state_ref.streams[stream]
                    && slot.converter.is_none()
                    && slot.decoder.is_some()
                {
                    let decoder = slot.decoder.take().expect("checked is_some");
                    let packet = packet_of(&command).to_vec();
                    let job = Arc::new(Job {
                        stage: Mutex::new(Stage::Queued(Box::new(Work {
                            decoder,
                            packet,
                            command,
                            options: connection.options,
                            event: connection.event as usize,
                            result,
                        }))),
                        finished: Condvar::new(),
                    });
                    state_ref.lent[stream] = Some(job.clone());
                    pool.submit(job.clone());
                    decoding = Some(job);
                } else {
                    execute_cmd(
                        connection,
                        handle as usize,
                        &mut state_ref.streams,
                        &mut state_ref.pcm_scratch,
                        AheadCmd::Process(command),
                        &mut result,
                    );
                }
            }
            other => {
                execute_cmd(
                    connection,
                    handle as usize,
                    &mut state_ref.streams,
                    &mut state_ref.pcm_scratch,
                    other,
                    &mut result,
                );
            }
        }
        state.queued[stream] += 1;
        state.commands = state.commands.wrapping_add(1);
        let should_signal = decoding.is_none() && id.options & SIGNAL != 0 && !connection.event.is_null();
        state.results.push_back(match decoding {
            Some(job) => Slot::Decoding(job),
            None => Slot::Ready(result),
        });
        if !total.is_null() {
            // SAFETY: optional out parameter.
            unsafe { total.write(state.commands) };
        }
        drop(state);
        if should_signal {
            // SAFETY: our event.
            unsafe { SetEvent(connection.event) };
        }
        return S_OK;
    }
    let state_ref = &mut *state;
    execute_cmd(
        connection,
        handle as usize,
        &mut state_ref.streams,
        &mut state_ref.pcm_scratch,
        cmd,
        &mut result,
    );
    state.queued[stream] += 1;
    state.commands = state.commands.wrapping_add(1);
    state.results.push_back(Slot::Ready(result));
    if !total.is_null() {
        // SAFETY: optional out parameter.
        unsafe { total.write(state.commands) };
    }
    if id.options & SIGNAL != 0 && !connection.event.is_null() {
        // SAFETY: our event.
        unsafe { SetEvent(connection.event) };
    }
    S_OK
}

/// The first commands of each outcome are logged (CodeFloe #243: music silent while voices and
/// effects play, with nothing in the log): the first packet decoded, and the first 16 refused
/// with what they were.
fn report(id: &CommandId, process: u32, result: &ApuResult) {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    static DECODED: AtomicBool = AtomicBool::new(false);
    static REFUSED: AtomicU32 = AtomicU32::new(0);
    let (kind, stream, error) = (id.kind, id.stream, result.error);
    let (frames, bytes, input) = (result.frames, result.input_length, result.input);
    if error == S_OK {
        if kind == PROCESS && frames > 0 && !DECODED.swap(true, Ordering::Relaxed) {
            tracing::info!(process, frames, bytes, "audio decoder: first packet decoded");
        }
        return;
    }
    if REFUSED.fetch_add(1, Ordering::Relaxed) >= 16 {
        return;
    }
    let head: Vec<u8> = if input.is_null() || bytes == 0 {
        Vec::new()
    } else {
        // SAFETY: the title's input in its connection memory, as decoded above.
        unsafe { std::slice::from_raw_parts(input, (bytes as usize).min(8)) }.to_vec()
    };
    tracing::warn!(
        kind,
        stream,
        process,
        error = format_args!("{error:#x}"),
        bytes,
        head = format_args!("{head:02x?}"),
        "audio decoder: command refused (the first 16 are logged)"
    );
}

/// An active stream: its Opus decoder (decoding kinds) and its converter
/// (converting kinds).
struct Stream {
    decoder: Option<OpusBackend>,
    converter: Option<Converter>,
}

impl Stream {
    fn new(process: u32, channels: u32, start_pitch: f32) -> Option<Stream> {
        if !(1..=2).contains(&channels) {
            return None;
        }
        let channels = channels as usize;
        let decoder = match process {
            CONVERT_PCM => None,
            _ => Some(OpusBackend::new(48_000, channels)?),
        };
        let converter = (process != DECODE_OPUS).then(|| Converter::new(channels, start_pitch));
        Some(Stream { decoder, converter })
    }

    /// Back to as activated: the decoder and the converter, or with
    /// `XApuCommandOptions::Decoder` the decoder only.
    fn reset(&mut self, decoder_only: bool) {
        if let Some(d) = &mut self.decoder {
            d.reset_state();
        }
        if let Some(c) = &mut self.converter
            && !decoder_only
        {
            c.reset();
        }
    }

    /// One command of a converting kind: its frames (an Opus packet decoded,
    /// from `first_frame` on and at most `frame_count`, or the title's float
    /// PCM) go into the converter, and a whole output of converted frames
    /// comes out once there is one (all there is, with `Flush`).
    fn convert(
        &mut self,
        connection: &Connection,
        command: &Process,
        pcm: &mut Vec<f32>,
        result: &mut ApuResult,
    ) {
        let Some(converter) = &mut self.converter else {
            result.error = INVALID_STREAM;
            return;
        };
        let channels = converter.channels;
        let (input, input_length) = (command.input, command.input_length);
        let (output, output_length) = (command.output, command.output_length);
        (result.input, result.input_length, result.output) = (input, input_length, output);
        if output.is_null() || (input_length > 0 && input.is_null()) {
            result.error = E_INVALIDARG;
            return;
        }
        if input_length > 0 {
            // SAFETY: non-null `input` in the title's connection memory with `input_length > 0`.
            let bytes = unsafe { std::slice::from_raw_parts(input, input_length as usize) };
            match &mut self.decoder {
                Some(decoder) => {
                    let Some(kept) = decode_into_scratch(
                        decoder,
                        bytes,
                        pcm,
                        command.first_frame,
                        command.frame_count as usize,
                    ) else {
                        result.error = BAD_PACKET;
                        return;
                    };
                    converter.input.extend_from_slice(kept);
                }
                None => {
                    let chunks = bytes.as_chunks::<4>().0;
                    let count = chunks.len() / channels;
                    converter.input.reserve(count * channels);
                    if connection.options & DEINTERLEAVED_INPUT != 0 && channels == 2 {
                        for i in 0..count {
                            converter.input.push(f32::from_le_bytes(chunks[i]));
                            converter.input.push(f32::from_le_bytes(chunks[count + i]));
                        }
                    } else {
                        converter.input.extend(
                            chunks[..count * channels]
                                .iter()
                                .map(|b| f32::from_le_bytes(*b)),
                        );
                    }
                }
            }
        }
        let total_input_frames = converter.input_frames();
        let used = converter.run(command.target_pitch, command.pitch_ramp);
        let used_here = used.min(total_input_frames);

        let chunk = connection.chunk;
        let deinterleaved = connection.options & DEINTERLEAVED_OUTPUT != 0 && channels == 2;
        let ready = converter.output.len() / channels;
        let flush = command.id.options & FLUSH != 0;
        let mut give = if ready >= chunk { chunk } else if flush { ready } else { 0 };
        // Room: a deinterleaved output has its second channel at `chunk`.
        let room = output_length as usize / 4;
        give = give.min(if deinterleaved { room.saturating_sub(chunk).min(chunk) } else { room / channels });
        // SAFETY: inside the title's output buffer of `output_length` bytes
        // (checked against `room` above), written as bytes: it need not be
        // aligned.
        let write = |at: usize, v: f32| unsafe { output.add(at * 4).cast::<[u8; 4]>().write_unaligned(v.to_le_bytes()) };
        if deinterleaved {
            let mut out = converter.output.drain(..give * 2);
            for i in 0..give {
                if let (Some(l), Some(r)) = (out.next(), out.next()) {
                    write(i, l);
                    write(chunk + i, r);
                }
            }
        } else {
            for (i, sample) in converter.output.drain(..give * channels).enumerate() {
                write(i, sample);
            }
        }
        let left = converter.output.len() / channels;
        result.frames = give as u32;
        result.output_length = match (give, deinterleaved) {
            (0, _) => 0,
            (_, true) => ((chunk + give) * 4) as u32,
            _ => (give * channels * 4) as u32,
        };
        result.pitch = converter.pitch;
        result.state = (u32::from(give > 0) * OUTPUT_READY)
            | if left >= chunk { MORE_OUTPUT_AVAILABLE } else { NEED_MORE_INPUT };
        // As u16s: converted frames kept, input frames converted by this
        // command, an internal value, input frames kept unconverted.
        let kept = converter.input_frames() as u64;
        result.state_data = (left as u64).min(0xffff) | (used_here as u64).min(0xffff) << 16 | kept.min(0xffff) << 48;
    }
}

/// `XApuStateOptions`.
const OUTPUT_READY: u32 = 1;
const NEED_MORE_INPUT: u32 = 2;
const MORE_OUTPUT_AVAILABLE: u32 = 4;

/// The pitches the converter takes (1/8 to 8/1).
const PITCHES: std::ops::RangeInclusive<f32> = 0.125..=8.0;

/// A stream's sample-rate converter: `pitch` input frames per output frame,
/// read between neighbouring input frames (linear), the pitch moving toward
/// each command's target by its ramp rate per output frame.
struct Converter {
    channels: usize,
    start_pitch: f32,
    pitch: f32,
    /// Input frames not used up yet (interleaved, starting at `input_head`),
    /// and where in them the next output frame is read.
    input: Vec<f32>,
    input_head: usize,
    pos: f64,
    /// Converted frames not given out yet (interleaved).
    output: VecDeque<f32>,
}

impl Converter {
    fn new(channels: usize, start_pitch: f32) -> Converter {
        let start_pitch = if start_pitch.is_finite() { start_pitch.clamp(*PITCHES.start(), *PITCHES.end()) } else { 1.0 };
        Converter {
            channels,
            start_pitch,
            pitch: start_pitch,
            input: Vec::new(),
            input_head: 0,
            pos: 0.0,
            output: VecDeque::new(),
        }
    }

    fn reset(&mut self) {
        self.pitch = self.start_pitch;
        self.input.clear();
        self.input_head = 0;
        self.pos = 0.0;
        self.output.clear();
    }

    fn input_frames(&self) -> usize {
        (self.input.len() - self.input_head) / self.channels
    }

    /// Converts as far as the input reaches (an output frame needs the
    /// input frame after its position); the input frames used up.
    // shortcut: linear interpolation, not the hardware's filter.
    fn run(&mut self, target: f32, ramp: f32) -> usize {
        let channels = self.channels;
        let active = &self.input[self.input_head..];
        let frames = active.len() / channels;
        let target = if target.is_finite() { target.clamp(*PITCHES.start(), *PITCHES.end()) } else { self.pitch };
        let ramp = ramp.abs();
        while (self.pos as usize) + 1 < frames {
            let i = self.pos as usize;
            let t = (self.pos - i as f64) as f32;
            for c in 0..channels {
                let (a, b) = (active[i * channels + c], active[(i + 1) * channels + c]);
                self.output.push_back(a + (b - a) * t);
            }
            self.pos += f64::from(self.pitch);
            // No ramp: straight to the target.
            self.pitch = if ramp == 0.0 {
                target
            } else if self.pitch < target {
                (self.pitch + ramp).min(target)
            } else {
                (self.pitch - ramp).max(target)
            };
        }
        let used = (self.pos as usize).min(frames);
        self.input_head += used * channels;
        self.pos -= used as f64;
        self.compact_input();
        used
    }

    /// Reclaims consumed prefix without shifting on every command: clears
    /// immediately when empty, or compacts once at least half of `input` has
    /// been consumed.
    fn compact_input(&mut self) {
        if self.input_head == 0 {
            return;
        }
        let remaining = self.input.len() - self.input_head;
        if remaining == 0 {
            self.input.clear();
            self.input_head = 0;
        } else if self.input_head * 2 >= self.input.len() {
            self.input.copy_within(self.input_head.., 0);
            self.input.truncate(remaining);
            self.input_head = 0;
        }
    }
}

/// `LARP_VOICE_LOG=<ms>`: every `ms`, a line per active stream with the
/// frames decoded for it since it was activated (`None`: deactivated).
#[cfg(feature = "diagnostics")]
fn opus_log(connection: *const Connection, stream: usize, frames: Option<u32>) {
    use std::collections::BTreeMap;
    use std::time::Instant;
    type Log = (Option<Instant>, BTreeMap<(usize, usize), u64>);
    static LOG: Mutex<Log> = Mutex::new((None, BTreeMap::new()));
    let Some(ms) = super::audio::voice_log_ms() else {
        return;
    };
    let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let key = (connection as usize, stream);
    let Some(frames) = frames else {
        log.1.remove(&key);
        return;
    };
    *log.1.entry(key).or_default() += u64::from(frames);
    if log.0.is_some_and(|t| t.elapsed().as_millis() < ms) {
        return;
    }
    log.0 = Some(Instant::now());
    for (&(connection, stream), &frames) in &log.1 {
        tracing::info!(
            connection = format_args!("{connection:#x}"),
            stream,
            frames,
            "Opus stream position"
        );
    }
}

/// Decodes one Opus packet into `pcm`, returning the requested frame slice
/// (`first_frame..`, at most `max_frames` frames), or `None` on a bad packet.
fn packet_of(command: &Process) -> &[u8] {
    let (input, input_length) = (command.input, command.input_length);
    if input.is_null() || input_length == 0 {
        return &[];
    }
    // SAFETY: the title's packet in its connection memory.
    unsafe { std::slice::from_raw_parts(input, input_length as usize) }
}

fn decode_into_scratch<'a>(
    decoder: &mut OpusBackend,
    packet: &[u8],
    pcm: &'a mut Vec<f32>,
    first_frame: u32,
    max_frames: usize,
) -> Option<&'a [f32]> {
    let channels = decoder.channels();
    let needed = MAX_FRAMES * channels;
    if pcm.len() < needed {
        pcm.resize(needed, 0.0);
    }
    let decoded = decoder.decode(packet, MAX_FRAMES, &mut pcm[..needed]).ok()?;
    let first = (first_frame as usize).min(decoded);
    let count = (decoded - first).min(max_frames);
    Some(&pcm[first * channels..(first + count) * channels])
}

fn process(
    decoder: &mut OpusBackend,
    options: u32,
    command: &Process,
    pcm: &mut Vec<f32>,
    result: &mut ApuResult,
) {
    process_packet(decoder, options, command, packet_of(command), pcm, result);
}

/// Decodes `packet` into the command's output buffer, keeping the frames
/// from `first_frame` on, at most `frame_count` of them.
fn process_packet(
    decoder: &mut OpusBackend,
    options: u32,
    command: &Process,
    packet: &[u8],
    pcm: &mut Vec<f32>,
    result: &mut ApuResult,
) {
    let channels = decoder.channels();
    let (input, input_length) = (command.input, command.input_length);
    let (output, output_length) = (command.output, command.output_length);
    result.input = input;
    result.input_length = input_length;
    result.output = output;
    if input.is_null() || output.is_null() || input_length == 0 {
        result.error = E_INVALIDARG;
        return;
    }
    let max_frames = (command.frame_count as usize).min(output_length as usize / (4 * channels));
    let Some(kept) = decode_into_scratch(decoder, packet, pcm, command.first_frame, max_frames) else {
        result.error = BAD_PACKET;
        return;
    };
    let frames = kept.len() / channels;
    let bytes = kept.len() * 4;
    if bytes > 0 {
        // SAFETY: `output` is non-null and holds at least `bytes <= output_length` bytes;
        // writing raw bytes avoids requiring 4-byte alignment on the title's `*mut u8`.
        let out = unsafe { std::slice::from_raw_parts_mut(output, bytes) };
        if options & DEINTERLEAVED_OUTPUT != 0 && channels == 2 {
            let (left, right) = out.split_at_mut(frames * 4);
            let (left, _) = left.as_chunks_mut::<4>();
            let (right, _) = right.as_chunks_mut::<4>();
            for (i, frame) in kept.as_chunks::<2>().0.iter().enumerate() {
                left[i] = frame[0].to_le_bytes();
                right[i] = frame[1].to_le_bytes();
            }
        } else {
            for (dst, &sample) in out.as_chunks_mut::<4>().0.iter_mut().zip(kept) {
                *dst = sample.to_le_bytes();
            }
        }
    }
    result.frames = frames as u32;
    result.output_length = bytes as u32;
}

pub extern "system" fn XApuDequeueResult(handle: *mut Connection, out: *mut ApuResult) -> HRESULT {
    if handle.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a connection from `XApuConnect`.
    let connection = unsafe { &*handle };
    let mut state = lock(connection);
    if connection.ahead && state.results.is_empty() && (state.running || !state.pending.is_empty()) {
        while state.results.is_empty() && (state.running || !state.pending.is_empty()) {
            if let Ok(mut work) = connection.work.try_lock() {
                drop(state);
                let _ = ahead::run_one(connection, handle as usize, &mut work);
                drop(work);
                state = lock(connection);
            } else {
                state = connection
                    .result_cv
                    .wait(state)
                    .unwrap_or_else(|e| e.into_inner());
            }
        }
    }
    let result = match state.results.pop_front() {
        None => return PENDING_RESULTS,
        Some(Slot::Ready(result)) => result,
        Some(Slot::Decoding(job)) => {
            // Drop `state` lock while waiting so concurrent enqueues/queries do not block.
            drop(state);
            let result = job.take_result().expect("a decode's result is taken once");
            state = lock(connection);
            let stream = result.id.stream as usize;
            if state.lent[stream].as_ref().is_some_and(|lent| Arc::ptr_eq(lent, &job)) {
                settle(&mut state, stream);
            }
            result
        }
    };
    let stream = result.id.stream as usize;
    state.queued[stream] -= 1;
    state.dequeued = state.dequeued.wrapping_add(1);
    // SAFETY: the title passes room for one result.
    unsafe { out.write_unaligned(result) };
    S_OK
}

pub extern "system" fn XApuGetResultCount(handle: *mut Connection, total: *mut u32) -> u32 {
    if handle.is_null() {
        return 0;
    }
    // SAFETY: a connection from `XApuConnect`.
    let state = lock(unsafe { &*handle });
    if !total.is_null() {
        // SAFETY: optional out parameter.
        unsafe { total.write(state.dequeued) };
    }
    (state.results.len() + state.pending.len() + usize::from(state.running)) as u32
}

mod ahead {
    use super::*;
    use std::sync::{Condvar, OnceLock};

    struct Scheduler {
        sched: Mutex<SchedState>,
        cv: Condvar,
    }

    struct SchedState {
        live: Vec<usize>,
        ready: VecDeque<usize>,
    }

    static SCHED: OnceLock<Option<&'static Scheduler>> = OnceLock::new();

    fn scheduler() -> Option<&'static Scheduler> {
        *SCHED.get_or_init(|| {
            let s: &'static Scheduler = Box::leak(Box::new(Scheduler {
                sched: Mutex::new(SchedState {
                    live: Vec::new(),
                    ready: VecDeque::new(),
                }),
                cv: Condvar::new(),
            }));
            std::thread::Builder::new()
                .name("larp-apu-ahead".into())
                .spawn(move || worker_loop(s))
                .ok()
                .map(|_| s)
        })
    }

    pub(super) fn ensure_worker() -> bool {
        scheduler().is_some()
    }

    pub(super) fn register(addr: usize) {
        let Some(s) = scheduler() else { return };
        let mut st = s.sched.lock().unwrap_or_else(|e| e.into_inner());
        if !st.live.contains(&addr) {
            st.live.push(addr);
        }
    }

    pub(super) fn unregister(addr: usize) {
        let Some(s) = SCHED.get().copied().flatten() else {
            return;
        };
        let mut st = s.sched.lock().unwrap_or_else(|e| e.into_inner());
        st.live.retain(|&c| c != addr);
        st.ready.retain(|&c| c != addr);
    }

    pub(super) fn schedule(addr: usize) {
        let Some(s) = scheduler() else { return };
        let mut st = s.sched.lock().unwrap_or_else(|e| e.into_inner());
        if st.live.contains(&addr) && !st.ready.contains(&addr) {
            st.ready.push_back(addr);
            s.cv.notify_one();
        }
    }

    fn worker_loop(s: &'static Scheduler) {
        #[cfg(windows)]
        let _mmcss = {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
            // SAFETY: below-normal baseline priority keeps background Opus decode from
            // preempting command-list recording threads unless Pro Audio MMCSS is enabled.
            unsafe { SetThreadPriority(GetCurrentThread(), -1) };
            super::super::audio::sound_threads()
                .then(super::super::audio::sound_class)
                .flatten()
        };
        loop {
            let mut st = s.sched.lock().unwrap_or_else(|e| e.into_inner());
            let addr = loop {
                if let Some(a) = st.ready.pop_front() {
                    break a;
                }
                st = s.cv.wait(st).unwrap_or_else(|e| e.into_inner());
            };
            if !st.live.contains(&addr) {
                continue;
            }
            // SAFETY: `addr` is in `live`; `XApuDisconnect` removes `addr` from `live`
            // first and then blocks on `connection.work`, acquired here before releasing `st`.
            // Release `work` after each single command so `XApuDequeueResult` never stalls
            // behind an entire batch.
            let connection = unsafe { &*(addr as *const Connection) };
            let mut work = connection.work.lock().unwrap_or_else(|e| e.into_inner());
            drop(st);
            let more = run_one(connection, addr, &mut work) && !lock(connection).pending.is_empty();
            drop(work);
            if more {
                let mut st = s.sched.lock().unwrap_or_else(|e| e.into_inner());
                if st.live.contains(&addr) && !st.ready.contains(&addr) {
                    st.ready.push_back(addr);
                }
            }
        }
    }

    pub(super) fn run_one(
        connection: &Connection,
        handle_addr: usize,
        work: &mut AheadWork,
    ) -> bool {
        let Some((cmd, mut result)) = ({
            let mut st = lock(connection);
            let next = st.pending.pop_front();
            st.running = next.is_some();
            next
        }) else {
            return false;
        };
        let options = result.id.options;
        execute_cmd(
            connection,
            handle_addr,
            &mut work.streams,
            &mut work.pcm_scratch,
            cmd,
            &mut result,
        );
        std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
        {
            let mut st = lock(connection);
            st.results.push_back(Slot::Ready(result));
            st.running = false;
            connection.result_cv.notify_all();
        }
        if options & SIGNAL != 0 && !connection.event.is_null() {
            // SAFETY: `connection.event` remains valid until `XApuDisconnect` acquires `work`.
            unsafe { SetEvent(connection.event) };
        }
        true
    }
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "apu",
        dlls: &["xapu.dll"],
        exports: vec![
            hle_export!(XApuConnect),
            hle_export!(XApuDisconnect),
            hle_export!(XApuEnqueueCommand),
            hle_export!(XApuDequeueResult),
            hle_export!(XApuGetResultCount),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opus_pure::{Application, OpusEncoder};

    fn id(kind: u32, stream: u32) -> CommandId {
        CommandId {
            kind,
            stream,
            sequence: 7,
            options: 0,
            context: 0x1234,
        }
    }

    #[test]
    fn the_converter_follows_its_pitch() {
        // Pitch 1: the input as it is (behind by the one frame it needs).
        let mut c = Converter::new(1, 1.0);
        c.input.extend((0..100).map(|i| i as f32));
        assert_eq!(c.run(1.0, 0.0), 99);
        assert_eq!(c.output.iter().copied().collect::<Vec<_>>(), (0..99).map(|i| i as f32).collect::<Vec<_>>());
        // Pitch 2: every other frame; half as many.
        let mut c = Converter::new(2, 2.0);
        c.input.extend((0..200).flat_map(|i| [i as f32, -(i as f32)]));
        c.run(2.0, 0.0);
        assert_eq!(c.output.len() / 2, 100);
        assert_eq!((c.output[2], c.output[3]), (2.0, -2.0));
        // Pitch 0.5: between frames, twice as many.
        let mut c = Converter::new(1, 0.5);
        c.input.extend([0.0, 1.0, 2.0]);
        c.run(0.5, 0.0);
        assert_eq!(c.output.iter().copied().collect::<Vec<_>>(), [0.0, 0.5, 1.0, 1.5]);
        // A ramp moves the pitch by its rate per output frame, up to the target.
        let mut c = Converter::new(1, 1.0);
        c.input.extend(std::iter::repeat_n(0.0, 50));
        c.run(1.5, 0.01);
        assert!((c.pitch - 1.4).abs() < 0.02 || c.pitch == 1.5, "{}", c.pitch);
        c.input.extend(std::iter::repeat_n(0.0, 500));
        c.run(1.5, 0.01);
        assert_eq!(c.pitch, 1.5);
        // Pitches outside 1/8 to 8 are taken to the nearest.
        assert_eq!(Converter::new(1, 20.0).pitch, 8.0);
    }

    fn connect(process: u32, chunk: u32, options: u32) -> (*mut Connection, *mut u8) {
        let input = ConnectInput { process, streams: 2, commands_per_stream: 4, memory: 0x4_0000, frames_per_output: chunk, options };
        let mut output = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
        let mut handle = std::ptr::null_mut();
        assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
        (handle, output.memory.cast())
    }

    fn run(handle: *mut Connection, command: *const CommandId) -> ApuResult {
        assert_eq!(XApuEnqueueCommand(handle, command, std::ptr::null_mut()), S_OK);
        let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        unsafe { result.assume_init() }
    }

    fn activate(stream: u32, channels: u32, pitch: f32) -> Activate {
        Activate {
            id: id(ACTIVATE, stream),
            channels,
            init_length: 0,
            init: std::ptr::null(),
            start_pitch: pitch,
            processing_length: 0,
            processing: std::ptr::null_mut(),
        }
    }

    /// Float PCM converted at pitch 1 comes out in whole outputs of the
    /// connection's size, the rest kept; `Flush` gives out what there is.
    #[test]
    fn pcm_converts_in_whole_outputs() {
        // A converting kind needs an output size; decoding alone has none.
        let bad = ConnectInput { process: CONVERT_PCM, streams: 1, commands_per_stream: 1, memory: 0x1000, frames_per_output: 300, options: 0 };
        let mut out = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
        let mut h = std::ptr::null_mut();
        assert_eq!(XApuConnect(&bad, &mut out, &mut h), E_INVALIDARG);

        for deinterleaved in [false, true] {
            let options = if deinterleaved { DEINTERLEAVED_OUTPUT } else { 0 };
            let (handle, base) = connect(CONVERT_PCM, 256, options);
            let start = activate(0, 2, 1.0);
            let error = run(handle, (&raw const start).cast()).error;
            assert_eq!(error, S_OK);
            // 200 stereo frames: left counts up, right down.
            let frames = 200usize;
            let samples: Vec<f32> = (0..frames).flat_map(|i| [i as f32, -(i as f32)]).collect();
            // SAFETY: inside the connection memory.
            unsafe { std::ptr::copy_nonoverlapping(samples.as_ptr().cast::<u8>(), base, samples.len() * 4) };
            let mut command = Process {
                id: id(PROCESS, 0),
                pitch_ramp: 0.0,
                target_pitch: 1.0,
                first_frame: 0,
                frame_count: frames as u32,
                input_length: (samples.len() * 4) as u32,
                input: base,
                output_length: 256 * 2 * 4,
                output: base.wrapping_add(0x1_0000),
            };
            // 199 converted: less than an output, kept.
            let first = run(handle, (&raw const command).cast());
            let (error, given, state, data) = (first.error, first.frames, first.state, first.state_data);
            assert_eq!((error, given, state & NEED_MORE_INPUT), (S_OK, 0, NEED_MORE_INPUT));
            assert_eq!(data & 0xffff, 199, "converted and kept");
            // 399 converted: one output of 256 frames, 143 kept.
            let second = run(handle, (&raw const command).cast());
            let (given, state, data) = (second.frames, second.state, second.state_data);
            assert_eq!((given, state & OUTPUT_READY), (256, OUTPUT_READY));
            assert_eq!(data & 0xffff, 143);
            // SAFETY: the output just written.
            let pcm = unsafe { std::slice::from_raw_parts(base.wrapping_add(0x1_0000).cast::<f32>(), 512) };
            let frame = |i: usize| if deinterleaved { (pcm[i], pcm[256 + i]) } else { (pcm[2 * i], pcm[2 * i + 1]) };
            for i in [0, 1, 199, 200, 255] {
                assert_eq!(frame(i), ((i % 200) as f32, -((i % 200) as f32)), "frame {i}");
            }
            // Flush: the 143 kept (and what this command adds) at once.
            command.id.options = FLUSH;
            command.input_length = 0;
            let flushed = run(handle, (&raw const command).cast());
            let given = flushed.frames;
            assert_eq!(given, 143);
            assert_eq!(XApuDisconnect(handle), S_OK);
        }
    }

    /// Opus decoded and converted at pitch 2: half the frames, in outputs.
    #[test]
    fn decoded_opus_converts_at_its_pitch() {
        let tone: Vec<f32> = (0..960).map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5).collect();
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();
        let (handle, base) = connect(DECODE_CONVERT_OPUS, 480, 0);
        let start = activate(1, 1, 2.0);
        let error = run(handle, (&raw const start).cast()).error;
        assert_eq!(error, S_OK);
        // SAFETY: inside the connection memory.
        unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
        let command = Process {
            id: id(PROCESS, 1),
            pitch_ramp: 0.0,
            target_pitch: 2.0,
            first_frame: 0,
            frame_count: u32::MAX,
            input_length: n as u32,
            input: base,
            output_length: 480 * 4,
            output: base.wrapping_add(0x1_0000),
        };
        // 960 frames at pitch 2: 480 out, one whole output.
        let result = run(handle, (&raw const command).cast());
        let (error, frames, pitch) = (result.error, result.frames, result.pitch);
        assert_eq!((error, frames, pitch), (S_OK, 480, 2.0));
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn decode_convert_opus_drains_and_flushes_empty_input_without_plc() {
        let tone: Vec<f32> = (0..960)
            .map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();

        let (handle, base) = connect(DECODE_CONVERT_OPUS, 256, 0);
        let start = activate(1, 1, 1.0);
        let error = run(handle, (&raw const start).cast()).error;
        assert_eq!(error, S_OK);
        // SAFETY: inside the connection memory.
        unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
        let mut command = Process {
            id: id(PROCESS, 1),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: u32::MAX,
            input_length: n as u32,
            input: base,
            output_length: 256 * 4,
            output: base.wrapping_add(0x1_0000),
        };
        // First call decodes 960 frames: emits 256, keeps 703 (1 frame held for interpolation).
        let first = run(handle, (&raw const command).cast());
        let (error, frames, state, kept_after_first) = (
            first.error,
            first.frames,
            first.state,
            (first.state_data & 0xffff) as u32,
        );
        assert_eq!((error, frames), (S_OK, 256));
        assert_ne!(state & MORE_OUTPUT_AVAILABLE, 0);
        assert!(kept_after_first >= 512, "expected multiple buffered chunks, got {kept_after_first}");

        // Drain with null input and `input_length == 0` must succeed without `E_INVALIDARG` or PLC.
        command.input = std::ptr::null();
        command.input_length = 0;
        let drain_null = run(handle, (&raw const command).cast());
        let (error, frames, kept_after_second) = (
            drain_null.error,
            drain_null.frames,
            (drain_null.state_data & 0xffff) as u32,
        );
        assert_eq!((error, frames), (S_OK, 256));
        assert_eq!(kept_after_second, kept_after_first - 256);

        // Drain with non-null input and `input_length == 0` must NOT invoke Opus PLC.
        command.input = base;
        let drain_empty = run(handle, (&raw const command).cast());
        let (error, frames, kept_after_third) = (
            drain_empty.error,
            drain_empty.frames,
            (drain_empty.state_data & 0xffff) as u32,
        );
        assert_eq!((error, frames), (S_OK, 256));
        assert_eq!(kept_after_third, kept_after_second - 256);

        // FLUSH with null empty input drains the exact tail and leaves 0 buffered frames.
        command.id.options = FLUSH;
        command.input = std::ptr::null();
        let flushed = run(handle, (&raw const command).cast());
        let (error, frames, left) = (
            flushed.error,
            flushed.frames,
            (flushed.state_data & 0xffff) as u32,
        );
        assert_eq!((error, frames, left), (S_OK, kept_after_third, 0));

        // Non-zero length with null input is still rejected.
        command.id.options = 0;
        command.input_length = 4;
        let bad = run(handle, (&raw const command).cast());
        assert_eq!({ bad.error }, E_INVALIDARG);

        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn decodes_opus_as_the_title_drives_it() {
        assert_eq!(size_of::<ApuResult>(), 0x50);
        // 256 mono/stereo streams, two commands each, as the title connects.
        let input = ConnectInput {
            process: DECODE_OPUS,
            streams: 256,
            commands_per_stream: 2,
            memory: 0x10_4000,
            frames_per_output: 0,
            options: 1,
        };
        let mut output = ConnectOutput {
            memory: std::ptr::null_mut(),
            result_event: std::ptr::null_mut(),
        };
        let mut handle = std::ptr::null_mut();
        assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
        let base = output.memory.cast::<u8>();

        let activate = Activate {
            id: id(ACTIVATE, 3),
            channels: 2,
            init_length: 0,
            init: std::ptr::null(),
            start_pitch: 1.0,
            processing_length: 0,
            processing: std::ptr::null_mut(),
        };
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const activate).cast(), std::ptr::null_mut()),
            S_OK
        );

        // A 20 ms stereo packet of a 440 Hz tone.
        let tone: Vec<f32> = (0..960 * 2)
            .map(|i| ((i / 2) as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();
        // SAFETY: inside the connection memory.
        unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
        let process = Process {
            id: id(PROCESS, 3),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: 960,
            input_length: n as u32,
            input: base,
            output_length: 0xf00 * 2,
            output: base.wrapping_add(0x14000),
        };
        let mut total = 0;
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const process).cast(), &mut total),
            S_OK
        );
        assert_eq!(total, 2);
        // Two results queued for stream 3: its queue is full.
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const process).cast(), &mut total),
            QUEUE_FULL
        );
        assert_eq!(XApuGetResultCount(handle, std::ptr::null_mut()), 2);

        let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let first = unsafe { result.assume_init() };
        let (kind, error, context) = (first.id.kind, first.error, first.id.context);
        assert_eq!((kind, error, context), (ACTIVATE, S_OK, 0x1234));
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let decoded = unsafe { result.assume_init() };
        let (kind, error, frames, length) = (
            decoded.id.kind,
            decoded.error,
            decoded.frames,
            decoded.output_length,
        );
        assert_eq!((kind, error, frames, length), (PROCESS, S_OK, 960, 960 * 8));
        // SAFETY: the decoder wrote 960 stereo frames there.
        let pcm =
            unsafe { std::slice::from_raw_parts(base.wrapping_add(0x14000).cast::<f32>(), 1920) };
        let energy: f32 = pcm.iter().map(|s| s * s).sum::<f32>() / 1920.0;
        assert!(energy > 0.01, "decoded a tone, energy {energy}");
        assert_eq!(
            XApuDequeueResult(handle, result.as_mut_ptr()),
            PENDING_RESULTS
        );
        let mut dequeued = 0;
        assert_eq!(XApuGetResultCount(handle, &mut dequeued), 0);
        assert_eq!(dequeued, 2);

        // A process on a stream that was never activated fails in its result.
        let mut stray = process;
        stray.id.stream = 4;
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const stray).cast(), &mut total),
            S_OK
        );
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let error = unsafe { result.assume_init() }.error;
        assert_eq!(error, INVALID_STREAM);
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn decodes_into_unaligned_output_interleaved_and_deinterleaved() {
        let tone: Vec<f32> = (0..960 * 2)
            .map(|i| {
                let phase = (i / 2) as f32 * std::f32::consts::TAU / 48_000.0;
                if i % 2 == 0 {
                    (phase * 440.0).sin() * 0.5
                } else {
                    (phase * 880.0).sin() * 0.25
                }
            })
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();

        for (options, deinterleaved) in [(0u32, false), (DEINTERLEAVED_OUTPUT, true)] {
            let input = ConnectInput {
                process: DECODE_OPUS,
                streams: 4,
                commands_per_stream: 4,
                memory: 0x4_0000,
                frames_per_output: 0,
                options,
            };
            let mut output = ConnectOutput {
                memory: std::ptr::null_mut(),
                result_event: std::ptr::null_mut(),
            };
            let mut handle = std::ptr::null_mut();
            assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
            let base = output.memory.cast::<u8>();

            // Invalid channel counts fail cleanly without activating the stream.
            for bad_channels in [0u32, 3, u32::MAX] {
                let bad = Activate {
                    id: id(ACTIVATE, 0),
                    channels: bad_channels,
                    init_length: 0,
                    init: std::ptr::null(),
                    start_pitch: 1.0,
                    processing_length: 0,
                    processing: std::ptr::null_mut(),
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const bad).cast(), std::ptr::null_mut()),
                    S_OK
                );
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
                // SAFETY: written by `XApuDequeueResult`.
                let err = unsafe { res.assume_init() }.error;
                assert_eq!(err, E_INVALIDARG, "channels={bad_channels}");
            }

            // Activate two identical stereo decoders so aligned and unaligned outputs match bit-for-bit.
            for stream in [0u32, 1] {
                let activate = Activate {
                    id: id(ACTIVATE, stream),
                    channels: 2,
                    init_length: 0,
                    init: std::ptr::null(),
                    start_pitch: 1.0,
                    processing_length: 0,
                    processing: std::ptr::null_mut(),
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const activate).cast(), std::ptr::null_mut()),
                    S_OK
                );
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
                // SAFETY: written by `XApuDequeueResult`.
                let err = unsafe { res.assume_init() }.error;
                assert_eq!(err, S_OK);
            }

            // SAFETY: inside the connection memory.
            unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
            let aligned_out = base.wrapping_add(0x10000);
            let unaligned_out = base.wrapping_add(0x20001); // 1 mod 4: misaligned for f32

            for (stream, out_ptr, frame_count) in [
                (0u32, aligned_out, 960u32),
                (1u32, unaligned_out, 960u32),
                (1u32, base.wrapping_add(0x30003), 0u32), // zero frames at misaligned ptr
            ] {
                let proc_cmd = Process {
                    id: id(PROCESS, stream),
                    pitch_ramp: 0.0,
                    target_pitch: 1.0,
                    first_frame: 0,
                    frame_count,
                    input_length: n as u32,
                    input: base,
                    output_length: 960 * 8,
                    output: out_ptr,
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const proc_cmd).cast(), std::ptr::null_mut()),
                    S_OK
                );
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
                // SAFETY: written by `XApuDequeueResult`.
                let decoded = unsafe { res.assume_init() };
                let (err, frames, len) = (decoded.error, decoded.frames, decoded.output_length);
                assert_eq!((err, frames, len), (S_OK, frame_count, frame_count * 8));
            }

            // SAFETY: both output regions are inside connection memory and hold 960 * 8 bytes.
            let (aligned_bytes, unaligned_bytes) = unsafe {
                (
                    std::slice::from_raw_parts(aligned_out, 960 * 8),
                    std::slice::from_raw_parts(unaligned_out, 960 * 8),
                )
            };
            assert_eq!(
                unaligned_bytes, aligned_bytes,
                "unaligned output must match aligned output (deinterleaved={deinterleaved})"
            );
            let samples: Vec<f32> = unaligned_bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| f32::from_le_bytes(*c))
                .collect();
            let energy: f32 = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
            assert!(
                energy > 0.01,
                "expected decoded tone (deinterleaved={deinterleaved}), energy={energy}"
            );
            assert_eq!(XApuDisconnect(handle), S_OK);
        }
    }

    #[test]
    fn converter_compacts_input_lazily_and_reuses_capacity() {
        let mut conv = Converter::new(2, 1.0);
        for f in 0..8 {
            conv.input.push(f as f32);
            conv.input.push(-(f as f32));
        }
        let cap_before = conv.input.capacity();
        // Advance halfway: input_head < len / 2 until consumed >= len / 2.
        let used = conv.run(1.0, 0.0);
        assert_eq!(used, 7);
        assert_eq!(conv.input_head, 0, ">= half consumed should trigger compaction");
        assert_eq!(conv.input_frames(), 1);
        assert_eq!(&conv.input, &[7.0, -7.0]);
        assert_eq!(conv.input.capacity(), cap_before);

        // Append lots so remaining keeps input_head < half, then check output consistency.
        for f in 8..20 {
            conv.input.push(f as f32);
            conv.input.push(-(f as f32));
        }
        conv.input_head = 0;
        // Consume only 2 of 13 frames by temporarily checking compact_input threshold directly.
        conv.input_head = 4; // 4 < 26 / 2
        conv.compact_input();
        assert_eq!(conv.input_head, 4, "prefix under half stays unshifted");
        assert_eq!(conv.input_frames(), 11);

        conv.reset();
        assert_eq!(conv.input_head, 0);
        assert_eq!(conv.input_frames(), 0);
        assert!(conv.output.is_empty());
    }

    #[test]
    fn decode_into_scratch_reuses_buffer_without_shrinking() {
        let tone: Vec<f32> = (0..960)
            .map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();

        let mut decoder = OpusBackend::Pure(OpusDecoder::new(48_000, 1).unwrap());
        let mut scratch = Vec::new();
        let first_len = decode_into_scratch(&mut decoder, &packet[..n], &mut scratch, 0, 960)
            .expect("first decode")
            .len();
        assert_eq!(first_len, 960);
        let cap = scratch.capacity();
        let ptr = scratch.as_ptr();
        assert!(cap >= MAX_FRAMES);

        let second = decode_into_scratch(&mut decoder, &packet[..n], &mut scratch, 10, 100)
            .expect("second decode");
        assert_eq!(second.len(), 100);
        assert_eq!(scratch.capacity(), cap);
        assert_eq!(scratch.as_ptr(), ptr, "scratch buffer should be reused in place");
    }

    #[test]
    fn apu_ahead_defaults_off_and_matches_sync_order_flush_reset_and_teardown() {
        use windows_sys::Win32::System::Threading::WaitForSingleObject;

        assert!(!parse_apu_ahead(None));
        assert!(!parse_apu_ahead(Some("")));
        assert!(!parse_apu_ahead(Some("0")));
        assert!(parse_apu_ahead(Some("1")));
        assert!(parse_apu_ahead(Some(" true ")));

        let tone: Vec<f32> = (0..960)
            .map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();

        let run_session = |ahead: bool| -> Vec<f32> {
            let input = ConnectInput {
                process: DECODE_CONVERT_OPUS,
                streams: 4,
                commands_per_stream: 3,
                memory: 0x4_0000,
                frames_per_output: 256,
                options: RESULT_EVENT,
            };
            let mut output = ConnectOutput {
                memory: std::ptr::null_mut(),
                result_event: std::ptr::null_mut(),
            };
            let mut handle = std::ptr::null_mut();
            assert_eq!(
                connect_with_mode(&input, &mut output, &mut handle, ahead),
                S_OK
            );
            assert!(!output.result_event.is_null());
            let base = output.memory.cast::<u8>();
            // SAFETY: within connection memory.
            unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };

            let act = activate(1, 1, 1.0);
            let proc0 = Process {
                id: id(PROCESS, 1),
                pitch_ramp: 0.0,
                target_pitch: 1.0,
                first_frame: 0,
                frame_count: u32::MAX,
                input_length: n as u32,
                input: base,
                output_length: 256 * 4,
                output: base.wrapping_add(0x1_0000),
            };
            let mut proc_flush = proc0;
            proc_flush.id.sequence = 8;
            proc_flush.id.options = FLUSH | SIGNAL;
            proc_flush.input = std::ptr::null();
            proc_flush.input_length = 0;
            proc_flush.output = base.wrapping_add(0x1_1000);

            assert_eq!(
                XApuEnqueueCommand(handle, (&raw const act).cast(), std::ptr::null_mut()),
                S_OK
            );
            assert_eq!(
                XApuEnqueueCommand(handle, (&raw const proc0).cast(), std::ptr::null_mut()),
                S_OK
            );
            assert_eq!(
                XApuEnqueueCommand(handle, (&raw const proc_flush).cast(), std::ptr::null_mut()),
                S_OK
            );
            // Per-stream queue bound (3) enforced identically when ahead=true.
            assert_eq!(
                XApuEnqueueCommand(handle, (&raw const proc0).cast(), std::ptr::null_mut()),
                QUEUE_FULL
            );
            assert_eq!(XApuGetResultCount(handle, std::ptr::null_mut()), 3);

            // Wait for background worker event signal (or immediate signal in sync mode).
            // SAFETY: valid auto-reset event created by `connect_with_mode`.
            let wait = unsafe { WaitForSingleObject(output.result_event, 2000) };
            assert_eq!(wait, 0);

            let mut results = Vec::new();
            for _ in 0..3 {
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
                // SAFETY: initialized by `XApuDequeueResult`.
                results.push(unsafe { res.assume_init() });
            }
            let (r0_kind, r0_err) = (results[0].id.kind, results[0].error);
            let (r1_seq, r1_frames) = (results[1].id.sequence, results[1].frames);
            let (r2_seq, r2_frames) = (results[2].id.sequence, results[2].frames);
            assert_eq!((r0_kind, r0_err), (ACTIVATE, S_OK));
            assert_eq!((r1_seq, r1_frames), (7, 256));
            assert_eq!(r2_seq, 8);
            assert!(r2_frames > 0);

            // Reset + immediate synchronous fallback dequeue + disconnect with in-flight work.
            let rst = CommandId {
                kind: RESET,
                stream: 1,
                sequence: 9,
                options: 0,
                context: 0x55,
            };
            assert_eq!(
                XApuEnqueueCommand(handle, &raw const rst, std::ptr::null_mut()),
                S_OK
            );
            let mut rst_out = std::mem::MaybeUninit::<ApuResult>::zeroed();
            assert_eq!(XApuDequeueResult(handle, rst_out.as_mut_ptr()), S_OK);
            // SAFETY: initialized above.
            let rst_seq = unsafe { rst_out.assume_init() }.id.sequence;
            assert_eq!(rst_seq, 9);

            // Queue one more command and immediately disconnect to exercise teardown drain.
            let mut proc_teardown = proc0;
            proc_teardown.output = base.wrapping_add(0x1_2000);
            assert_eq!(
                XApuEnqueueCommand(
                    handle,
                    (&raw const proc_teardown).cast(),
                    std::ptr::null_mut()
                ),
                S_OK
            );

            let n1 = results[1].frames as usize;
            let n2 = results[2].frames as usize;
            // SAFETY: decoded float samples inside connection memory prior to disconnect.
            let mut pcm = unsafe {
                std::slice::from_raw_parts(base.wrapping_add(0x1_0000).cast::<f32>(), n1).to_vec()
            };
            // SAFETY: flushed float samples inside connection memory prior to disconnect.
            pcm.extend_from_slice(unsafe {
                std::slice::from_raw_parts(base.wrapping_add(0x1_1000).cast::<f32>(), n2)
            });
            assert_eq!(XApuDisconnect(handle), S_OK);
            pcm
        };

        let sync_pcm = run_session(false);
        let ahead_pcm = run_session(true);
        assert_eq!(sync_pcm.len(), ahead_pcm.len());
        for (i, (a, b)) in sync_pcm.iter().zip(&ahead_pcm).enumerate() {
            assert_eq!(
                a.to_bits(),
                b.to_bits(),
                "sample {i} differed between sync and ahead: {a} vs {b}"
            );
        }
    }

    #[test]
    fn pooled_decode_sets_the_result_event_for_signal_commands() {
        use windows_sys::Win32::System::Threading::WaitForSingleObject;

        let tone: Vec<f32> = (0..960)
            .map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();

        let input = ConnectInput {
            process: DECODE_OPUS,
            streams: 2,
            commands_per_stream: 4,
            memory: 0x4_0000,
            frames_per_output: 0,
            options: RESULT_EVENT,
        };
        let mut output = ConnectOutput {
            memory: std::ptr::null_mut(),
            result_event: std::ptr::null_mut(),
        };
        let mut handle = std::ptr::null_mut();
        let pool = Pool::start(2).expect("pool started");
        assert_eq!(
            connect_with_mode_and_pool(&input, &mut output, &mut handle, false, Some(pool)),
            S_OK
        );
        assert!(!output.result_event.is_null());
        let base = output.memory.cast::<u8>();
        unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };

        let act = activate(1, 1, 1.0);
        assert_eq!(XApuEnqueueCommand(handle, (&raw const act).cast(), std::ptr::null_mut()), S_OK);
        let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
        assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);

        let mut command = Process {
            id: id(PROCESS, 1),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: 960,
            input_length: n as u32,
            input: base,
            output_length: 960 * 4,
            output: base.wrapping_add(0x1_0000),
        };
        command.id.options = SIGNAL;
        assert_eq!(XApuEnqueueCommand(handle, (&raw const command).cast(), std::ptr::null_mut()), S_OK);
        assert!(matches!(lock(unsafe { &*handle }).results.back(), Some(Slot::Decoding(_))));
        let wait = unsafe { WaitForSingleObject(output.result_event, 5000) };
        assert_eq!(wait, 0, "a pooled SIGNAL decode must set the result event");

        let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
        assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
        let res = unsafe { res.assume_init() };
        assert_eq!(({ res.error }, { res.frames }), (S_OK, 960));
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn pooled_opus_matches_sync_and_libopus_within_tolerance() {
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packets = Vec::new();
        for p in 0..8usize {
            let pcm: Vec<f32> = (0..960)
                .flat_map(|i| {
                    let t = (p * 960 + i) as f32 * 440.0 * std::f32::consts::TAU / 48_000.0;
                    [0.4 * t.sin(), 0.4 * (t * 1.25).cos()]
                })
                .collect();
            let mut out = vec![0u8; 1500];
            let n = encoder.encode(&pcm, 960, &mut out).unwrap();
            out.truncate(n);
            packets.push(out);
        }

        // 1. Verify libopus 1.5.2 matches opus-pure within 1e-3 max_abs_err.
        let mut pure = OpusBackend::new_with(OpusKind::Pure, 48_000, 2).unwrap();
        let mut lib = OpusBackend::new_with(OpusKind::Lib, 48_000, 2).unwrap();
        let mut pcm_pure = vec![0.0f32; 2 * MAX_FRAMES];
        let mut pcm_lib = vec![0.0f32; 2 * MAX_FRAMES];
        let mut worst_diff = 0.0f32;
        for pkt in &packets {
            let np = pure.decode(pkt, MAX_FRAMES, &mut pcm_pure).unwrap();
            let nl = lib.decode(pkt, MAX_FRAMES, &mut pcm_lib).unwrap();
            assert_eq!(np, nl);
            for (&a, &b) in pcm_pure[..np * 2].iter().zip(&pcm_lib[..nl * 2]) {
                worst_diff = worst_diff.max((a - b).abs());
            }
        }
        assert!(worst_diff <= 1e-3, "libopus vs opus-pure max_abs_err={worst_diff}");

        // 2. Verify W6-APU-FAST pooled decode matches sync decode bit-for-bit.
        let run_decode = |pool: Option<&'static Pool>| -> Vec<f32> {
            let input = ConnectInput {
                process: DECODE_OPUS,
                streams: 8,
                commands_per_stream: 4,
                memory: 2 << 20,
                frames_per_output: 0,
                options: RESULT_EVENT,
            };
            let mut output = ConnectOutput {
                memory: std::ptr::null_mut(),
                result_event: std::ptr::null_mut(),
            };
            let mut handle = std::ptr::null_mut();
            assert_eq!(
                connect_with_mode_and_pool(&input, &mut output, &mut handle, false, pool),
                S_OK
            );
            let base = output.memory.cast::<u8>();
            for stream in 0..8u32 {
                let act = Activate {
                    id: CommandId { kind: ACTIVATE, stream, sequence: stream, options: 0, context: 0 },
                    channels: 2,
                    init_length: 0,
                    init: std::ptr::null(),
                    start_pitch: 1.0,
                    processing_length: 0,
                    processing: std::ptr::null_mut(),
                };
                assert_eq!(XApuEnqueueCommand(handle, (&raw const act).cast(), std::ptr::null_mut()), S_OK);
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
            }
            let mut decoded = Vec::new();
            for round in 0..4u32 {
                for stream in 0..8u32 {
                    let pkt = &packets[(round as usize + stream as usize) % packets.len()];
                    let in_ptr = base.wrapping_add((stream as usize) * 4096);
                    let out_ptr = base.wrapping_add(0x4_0000 + ((round as usize * 8 + stream as usize) * 960 * 8));
                    unsafe { std::ptr::copy_nonoverlapping(pkt.as_ptr(), in_ptr, pkt.len()) };
                    let cmd = Process {
                        id: CommandId { kind: PROCESS, stream, sequence: 100 + round * 8 + stream, options: SIGNAL, context: 0 },
                        pitch_ramp: 0.0,
                        target_pitch: 1.0,
                        first_frame: 0,
                        frame_count: 960,
                        input_length: pkt.len() as u32,
                        input: in_ptr,
                        output_length: 960 * 8,
                        output: out_ptr,
                    };
                    assert_eq!(XApuEnqueueCommand(handle, (&raw const cmd).cast(), std::ptr::null_mut()), S_OK);
                }
                for _ in 0..8u32 {
                    let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                    assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
                    let res = unsafe { res.assume_init() };
                    assert_eq!({ res.error }, S_OK);
                    assert_eq!({ res.frames }, 960);
                    let out = unsafe { std::slice::from_raw_parts(res.output.cast::<f32>(), 960 * 2) };
                    decoded.extend_from_slice(out);
                }
            }
            assert_eq!(XApuDisconnect(handle), S_OK);
            decoded
        };

        let sync_out = run_decode(None);
        let pool = Pool::start(4).expect("pool started");
        let fast_out = run_decode(Some(pool));
        assert_eq!(sync_out.len(), fast_out.len());
        for (i, (a, b)) in sync_out.iter().zip(&fast_out).enumerate() {
            assert_eq!(a.to_bits(), b.to_bits(), "pooled sample {i} differed");
        }
    }

    #[test]
    #[ignore = "benchmark"]
    fn apu_pooled_and_libopus_benchmark() {
        const VOICES: u32 = 32;
        const TICKS: usize = 120;
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let packets: Vec<Vec<u8>> = (0..VOICES)
            .map(|stream| {
                let pcm: Vec<f32> = (0..960)
                    .flat_map(|i| {
                        let t = (stream as usize * 131 + i) as f32 * 440.0 * std::f32::consts::TAU / 48_000.0;
                        [0.4 * t.sin(), 0.4 * (t * 1.1).cos()]
                    })
                    .collect();
                let mut out = vec![0u8; 1500];
                let n = encoder.encode(&pcm, 960, &mut out).unwrap();
                out.truncate(n);
                out
            })
            .collect();

        // Single-packet decoder throughput: opus-pure vs libopus 1.5.2.
        let mut pure = OpusBackend::new_with(OpusKind::Pure, 48_000, 2).unwrap();
        let mut lib = OpusBackend::new_with(OpusKind::Lib, 48_000, 2).unwrap();
        let mut scratch = vec![0.0f32; 2 * MAX_FRAMES];
        let t_pure = std::time::Instant::now();
        for tick in 0..TICKS {
            for pkt in &packets {
                let _ = pure.decode(pkt, MAX_FRAMES, &mut scratch).unwrap();
                std::hint::black_box(&scratch[..1920]);
            }
            let _ = tick;
        }
        let pure_us = t_pure.elapsed().as_secs_f64() * 1e6 / TICKS as f64;

        let t_lib = std::time::Instant::now();
        for tick in 0..TICKS {
            for pkt in &packets {
                let _ = lib.decode(pkt, MAX_FRAMES, &mut scratch).unwrap();
                std::hint::black_box(&scratch[..1920]);
            }
            let _ = tick;
        }
        let lib_us = t_lib.elapsed().as_secs_f64() * 1e6 / TICKS as f64;

        // Full title-tick enqueue+dequeue (32 voices/tick): sync vs W6-APU-FAST 4-worker pool.
        let run_ticks = |pool: Option<&'static Pool>, kind: OpusKind| -> f64 {
            let input = ConnectInput {
                process: DECODE_OPUS,
                streams: VOICES,
                commands_per_stream: 4,
                memory: 4 << 20,
                frames_per_output: 0,
                options: 0,
            };
            let mut output = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
            let mut handle = std::ptr::null_mut();
            assert_eq!(connect_with_mode_and_pool(&input, &mut output, &mut handle, false, pool), S_OK);
            let conn = unsafe { &*handle };
            {
                let mut st = lock(conn);
                for stream in 0..VOICES as usize {
                    let d = OpusBackend::new_with(kind, 48_000, 2).unwrap();
                    st.streams[stream] = Some(Stream { decoder: Some(d), converter: None });
                }
            }
            let base = output.memory.cast::<u8>();
            let mut times = Vec::with_capacity(TICKS);
            let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
            for tick in 0..TICKS {
                let t0 = std::time::Instant::now();
                if tick > 0 {
                    while XApuDequeueResult(handle, res.as_mut_ptr()) == S_OK {}
                }
                for stream in 0..VOICES {
                    let pkt = &packets[stream as usize];
                    let in_ptr = base.wrapping_add(stream as usize * 2048);
                    let out_ptr = base.wrapping_add(0x10_0000 + stream as usize * 960 * 8);
                    unsafe { std::ptr::copy_nonoverlapping(pkt.as_ptr(), in_ptr, pkt.len()) };
                    let cmd = Process {
                        id: CommandId { kind: PROCESS, stream, sequence: tick as u32, options: 0, context: 0 },
                        pitch_ramp: 0.0,
                        target_pitch: 1.0,
                        first_frame: 0,
                        frame_count: 960,
                        input_length: pkt.len() as u32,
                        input: in_ptr,
                        output_length: 960 * 8,
                        output: out_ptr,
                    };
                    assert_eq!(XApuEnqueueCommand(handle, (&raw const cmd).cast(), std::ptr::null_mut()), S_OK);
                }
                if tick > 0 {
                    times.push(t0.elapsed().as_secs_f64() * 1e6);
                }
                std::thread::sleep(std::time::Duration::from_micros(4000));
            }
            while XApuDequeueResult(handle, res.as_mut_ptr()) == S_OK {}
            assert_eq!(XApuDisconnect(handle), S_OK);
            times.sort_by(f64::total_cmp);
            times[times.len() / 2]
        };

        let sync_pure_us = run_ticks(None, OpusKind::Pure);
        let pool4 = Pool::start(4).expect("pool");
        let fast_pure_us = run_ticks(Some(pool4), OpusKind::Pure);
        let fast_lib_us = run_ticks(Some(pool4), OpusKind::Lib);
        println!(
            "OPUS_BENCH 32_voices: pure_decode_us={pure_us:.1} libopus_decode_us={lib_us:.1} sync_tick_us={sync_pure_us:.1} w6_pool4_pure_tick_us={fast_pure_us:.1} w6_pool4_libopus_tick_us={fast_lib_us:.1}"
        );
    }
}

/// Sizes and offsets as the console lays them out.
#[cfg(test)]
mod abi {
    use super::*;

    #[test]
    fn layouts_match_the_console() {
        assert_layout!(ConnectInput, 24, {
            process: 0, streams: 4, commands_per_stream: 8, memory: 12, frames_per_output: 16, options: 20,
        });
        assert_layout!(ConnectOutput, 16, { memory: 0, result_event: 8 });
        assert_layout!(CommandId, 24, { kind: 0, stream: 4, sequence: 8, options: 12, context: 16 });
        assert_layout!(Activate, 56, {
            id: 0, channels: 24, init_length: 28, init: 32, start_pitch: 40, processing_length: 44,
            processing: 48,
        });
        assert_layout!(Process, 64, {
            id: 0, pitch_ramp: 24, target_pitch: 28, first_frame: 32, frame_count: 36,
            input_length: 40, input: 44, output_length: 52, output: 56,
        });
        assert_layout!(ApuResult, 80, {
            id: 0, state: 24, state_data: 28, usec: 36, error: 44, frames: 48, output_length: 52,
            output: 56, pitch: 64, input_length: 68, input: 72,
        });
    }
}
