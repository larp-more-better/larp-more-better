//! Hybrid D3D12 background processing containment & benchmark phase-lock
//! (`LARP_D3D_BG_MODE`).
//!
//! Calling `SetBackgroundProcessingMode(DISABLE_BACKGROUND_WORK)` at device
//! creation blocks even already-cached NVIDIA Tier-2/PGO SASS from attaching
//! (`+0.86..+1.00 ms` GPU penalty on high-end discrete GPUs), whereas leaving all 8
//! `D3D Background Thread 0..7` unpinned lets `nvgpucomp64.dll` occupy all 16
//! SMT threads and cause CPU bursts during gameplay.
//!
//! `LARP_D3D_BG_MODE=hybrid` (default):
//! 1. Boot/loading (`draws/frame <= 500`): threads run unpinned (`ALLOWED`)
//!    so NVIDIA finishes warm Tier-2 SASS attachment in ~1 s while CPU is idle.
//! 2. Gameplay trigger (`draws/frame > 500` on Present): performs ONLY a single
//!    lock-free `AtomicBool::compare_exchange` to signal the pre-spawned
//!    `THREAD_PRIORITY_BELOW_NORMAL` background helper thread (`larp-d3dbg-pin`)
//!    -- zero syscalls, zero mutexes, zero allocations on the Present thread.
//! 3. Background `larp-d3dbg-pin` thread:
//!    - Caches inspected non-matching TIDs (pruning exited TIDs on each snapshot
//!      so already-known non-D3D threads are never re-opened/queried unless new
//!      TIDs appear),
//!    - Pins matching `"D3D Background Thread "` threads to one spare LP
//!      (lowest EfficiencyClass E-core on hybrid CPUs, else secondary SMT
//!      sibling of highest physical core, e.g. Core 7 LP 15 on 8C/16T) via
//!      `SetThreadGroupAffinity` + Win11 EcoQoS
//!      (`SetThreadInformation(ThreadPowerThrottling)`),
//!    - Once `>= 8` D3D background threads are pinned (or after the initial 3
//!      rescans at `2s`, `5s`, `10s`), backs off to a `30s` check interval and
//!      exits cleanly on process shutdown / `Drop`.
//! 4. `Mode::Hybrid` stays strictly pure `pin1` (never calls
//!    `COMMIT_RESULTS_HIGH_PRIORITY` or `DISABLE_BACKGROUND_WORK`, even when
//!    `LARP_BENCH_SKIP_S` or `LARP_D3D_BG_COMMIT_S` is set, because NVIDIA
//!    610.88 reverts Tier-2 SASS / crashes on runtime `DISABLE_BACKGROUND_WORK`).
//!    Phase-lock commit/freeze runs ONLY when explicitly opted in via
//!    `LARP_D3D_BG_MODE=phase` (or `lock`).

use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_BACKGROUND_PROCESSING_MODE_ALLOWED,
    D3D12_BACKGROUND_PROCESSING_MODE_ALLOW_INTRUSIVE_MEASUREMENTS,
    D3D12_BACKGROUND_PROCESSING_MODE_DISABLE_BACKGROUND_WORK,
    D3D12_MEASUREMENTS_ACTION_COMMIT_RESULTS,
    D3D12_MEASUREMENTS_ACTION_COMMIT_RESULTS_HIGH_PRIORITY,
    D3D12_MEASUREMENTS_ACTION_KEEP_ALL, ID3D12Device, ID3D12Device6,
};
use windows::core::{BOOL, Interface};
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE, LocalFree, WAIT_OBJECT_0};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::SystemInformation::{
    CpuSetInformation, GROUP_AFFINITY, GetSystemCpuSetInformation, SYSTEM_CPU_SET_INFORMATION,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcessId, GetCurrentThread, GetCurrentThreadId, GetProcessIdOfThread,
    GetThreadDescription,
    OpenThread, SetEvent, SetThreadGroupAffinity, SetThreadInformation, SetThreadPriority,
    THREAD_POWER_THROTTLING_CURRENT_VERSION, THREAD_POWER_THROTTLING_EXECUTION_SPEED,
    THREAD_POWER_THROTTLING_STATE, THREAD_PRIORITY_BELOW_NORMAL, THREAD_QUERY_LIMITED_INFORMATION,
    THREAD_SET_INFORMATION, ThreadPowerThrottling, WaitForSingleObject,
};

const BG_THREAD_PREFIX: &str = "D3D Background Thread ";
const GAMEPLAY_DRAWS_THRESHOLD: f64 = 500.0;
const BOOT_POLL_INTERVAL: Duration = Duration::from_millis(250);
const INITIAL_RESCAN_DELAYS: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
];
const STEADY_BACKOFF_INTERVAL: Duration = Duration::from_secs(30);
const FULL_PINNED_THREAD_COUNT: usize = 8;
const COMMIT_WAIT_MS: u32 = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Boot-unpinned -> 1-LP + EcoQoS at gameplay start (pure pin1; never calls
    /// `COMMIT_RESULTS_HIGH_PRIORITY` / `DISABLE_BACKGROUND_WORK`).
    Hybrid,
    /// Boot-unpinned -> 1-LP + EcoQoS at gameplay start only (never disables BG work).
    Pin1,
    /// Boot-unpinned -> 2-LP + EcoQoS at gameplay start only.
    Pin2,
    /// Boot `ALLOW_INTRUSIVE_MEASUREMENTS` -> `ALLOWED` at gameplay start ->
    /// `COMMIT_RESULTS_HIGH_PRIORITY` + `DISABLE_BACKGROUND_WORK` at `commit_s`.
    Phase,
    /// Legacy device-creation `DISABLE_BACKGROUND_WORK` (`LARP_DISABLE_D3D_BG_WORK=1`).
    Off,
    /// Untouched driver default (`LARP_DISABLE_D3D_BG_WORK=0`).
    Driver,
}

impl Mode {
    fn label(self) -> &'static str {
        match self {
            Self::Hybrid => "hybrid",
            Self::Pin1 => "pin1",
            Self::Pin2 => "pin2",
            Self::Phase => "phase",
            Self::Off => "disabled",
            Self::Driver => "driver-default",
        }
    }

    fn pin_count(self) -> usize {
        match self {
            Self::Hybrid | Self::Pin1 => 1,
            Self::Pin2 => 2,
            Self::Phase | Self::Off | Self::Driver => 0,
        }
    }
}

fn parse_mode_value(raw: &str) -> Option<Mode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "hybrid" => Some(Mode::Hybrid),
        "pin" | "pin1" => Some(Mode::Pin1),
        "pin2" => Some(Mode::Pin2),
        "phase" | "lock" => Some(Mode::Phase),
        "0" | "false" | "off" | "disable" | "disabled" => Some(Mode::Off),
        "driver" | "default" => Some(Mode::Driver),
        _ => None,
    }
}

fn parse_legacy_disable(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "0" | "false" | "off" | "no" => Some(false),
        "1" | "true" | "on" | "yes" => Some(true),
        _ => None,
    }
}

/// Resolves `Mode` from `LARP_D3D_BG_MODE` and legacy `LARP_DISABLE_D3D_BG_WORK`.
/// Explicit `LARP_D3D_BG_MODE` wins; else explicit `LARP_DISABLE_D3D_BG_WORK`;
/// default when both are unset is `Mode::Hybrid`.
fn resolve_mode(mode_env: Option<&str>, legacy_disable_env: Option<&str>) -> (Mode, Option<String>) {
    if let Some(raw) = mode_env.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(mode) = parse_mode_value(raw) {
            return (mode, None);
        }
        return (Mode::Hybrid, Some(raw.to_owned()));
    }
    if let Some(raw) = legacy_disable_env.map(str::trim).filter(|s| !s.is_empty())
        && let Some(disable) = parse_legacy_disable(raw)
    {
        return (if disable { Mode::Off } else { Mode::Driver }, None);
    }
    (Mode::Hybrid, None)
}

/// Computes the phase-lock commit delay in seconds from `LARP_D3D_BG_COMMIT_S`
/// and `LARP_BENCH_SKIP_S`. Active ONLY for explicit `Mode::Phase` (`LARP_D3D_BG_MODE=phase`);
/// `Mode::Hybrid` stays pure `pin1` (Core 7 EcoQoS) and never triggers commit/disable.
fn resolve_commit_seconds(mode: Mode, commit_env: Option<&str>, bench_skip_env: Option<&str>) -> Option<u64> {
    if mode != Mode::Phase {
        return None;
    }
    if let Some(secs) = commit_env
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<u64>().ok())
    {
        return Some(secs);
    }
    if let Some(skip_s) = bench_skip_env
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<u64>().ok())
    {
        return Some(skip_s.saturating_sub(15));
    }
    Some(95)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CpuInfo {
    group: u16,
    lp_in_group: u8,
    core_index: u8,
    efficiency_class: u8,
}

/// Picks a target `(group, affinity_mask)` for pinning D3D background threads:
/// prefers the lowest `efficiency_class` (E-cores on hybrid Intel; all equal on
/// homogeneous AMD), then the highest `(group, core_index)` (Core 7 on 8C/16T),
/// then the highest `lp_in_group` (secondary SMT sibling LP 15 on 8C/16T).
fn select_target_lps(cpus: &[CpuInfo], count: usize) -> Option<(u16, usize)> {
    if cpus.is_empty() || count == 0 {
        return None;
    }
    let min_eff = cpus.iter().map(|c| c.efficiency_class).min()?;
    let mut pool: Vec<CpuInfo> = cpus
        .iter()
        .copied()
        .filter(|c| c.efficiency_class == min_eff)
        .collect();
    // Order so the most-preferred spare LP comes last: highest group, highest core_index, highest lp_in_group.
    pool.sort_by_key(|c| (c.group, c.core_index, c.lp_in_group));
    let anchor = *pool.last()?;
    let target_group = anchor.group;
    let in_group: Vec<CpuInfo> = pool
        .into_iter()
        .filter(|c| c.group == target_group)
        .collect();
    let mut mask = 0usize;
    let take = count.min(in_group.len());
    for cpu in in_group.iter().rev().take(take) {
        if usize::from(cpu.lp_in_group) < usize::BITS as usize {
            mask |= 1usize << cpu.lp_in_group;
        }
    }
    (mask != 0).then_some((target_group, mask))
}

fn query_target_affinity(count: usize) -> Option<(u16, usize)> {
    let mut bytes = 0u32;
    // SAFETY: standard two-call size query for `GetSystemCpuSetInformation`.
    unsafe {
        GetSystemCpuSetInformation(std::ptr::null_mut(), 0, &mut bytes, std::ptr::null_mut(), 0);
    }
    if bytes == 0 {
        return None;
    }
    let mut buf = vec![0u8; bytes as usize];
    // SAFETY: `buf` is sized to `bytes` bytes for `GetSystemCpuSetInformation`.
    let ok = unsafe {
        GetSystemCpuSetInformation(
            buf.as_mut_ptr().cast::<SYSTEM_CPU_SET_INFORMATION>(),
            bytes,
            &mut bytes,
            std::ptr::null_mut(),
            0,
        )
    };
    if ok == 0 {
        return None;
    }
    let mut cpus = Vec::new();
    let mut offset = 0usize;
    let limit = (bytes as usize).min(buf.len());
    while offset + std::mem::size_of::<SYSTEM_CPU_SET_INFORMATION>() <= limit {
        // SAFETY: `offset` advances by `info.Size` within `buf[..limit]`.
        let info = unsafe {
            std::ptr::read_unaligned(buf.as_ptr().add(offset).cast::<SYSTEM_CPU_SET_INFORMATION>())
        };
        let size = info.Size as usize;
        if size == 0 || offset + size > limit {
            break;
        }
        if info.Type == CpuSetInformation {
            // SAFETY: union variant selected by `info.Type == CpuSetInformation`.
            let cs = unsafe { info.Anonymous.CpuSet };
            cpus.push(CpuInfo {
                group: cs.Group,
                lp_in_group: cs.LogicalProcessorIndex,
                core_index: cs.CoreIndex,
                efficiency_class: cs.EfficiencyClass,
            });
        }
        offset += size;
    }
    select_target_lps(&cpus, count)
}

#[cfg(test)]
fn is_d3d_bg_thread_name(name: &str) -> bool {
    name.starts_with(BG_THREAD_PREFIX)
}

fn is_d3d_bg_thread_utf16(units: &[u16]) -> bool {
    let prefix = BG_THREAD_PREFIX.as_bytes();
    units.len() >= prefix.len()
        && units[..prefix.len()]
            .iter()
            .copied()
            .eq(prefix.iter().map(|&b| u16::from(b)))
}

/// Checks whether `handle`'s thread description begins with `"D3D Background Thread "`
/// without allocating a heap `String`. Returns `None` only if `GetThreadDescription`
/// itself failed (`hr < 0`).
fn read_thread_is_d3d_bg(handle: *mut c_void) -> Option<bool> {
    let mut ptr: *mut u16 = std::ptr::null_mut();
    // SAFETY: `handle` is an open thread handle with `THREAD_QUERY_LIMITED_INFORMATION`.
    let hr = unsafe { GetThreadDescription(handle, &mut ptr) };
    if hr < 0 {
        return None;
    }
    if ptr.is_null() {
        return Some(false);
    }
    // SAFETY: `ptr` is a NUL-terminated UTF-16 buffer allocated via `LocalAlloc`.
    let matched = unsafe {
        let mut len = 0usize;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        let ok = is_d3d_bg_thread_utf16(slice);
        LocalFree(ptr.cast());
        ok
    };
    Some(matched)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InspectOutcome {
    /// Matched `"D3D Background Thread "` and pinned to spare LP + EcoQoS.
    Pinned,
    /// Matched `"D3D Background Thread "` but setting affinity failed; retry later.
    MatchedPinFailed,
    /// Successfully queried description (including unnamed `""`) and confirmed non-D3D.
    NonD3d,
    /// Transient `OpenThread` / `GetThreadDescription` failure; do not cache as non-D3D.
    Unreadable,
}

trait ThreadOps {
    fn snapshot_process_tids(&mut self, out: &mut Vec<u32>) -> bool;
    fn inspect_and_pin(&mut self, tid: u32, group: u16, mask: usize) -> InspectOutcome;
}

struct Win32ThreadOps {
    pid: u32,
}

impl Win32ThreadOps {
    fn new() -> Self {
        Self {
            // SAFETY: always valid for the current process.
            pid: unsafe { GetCurrentProcessId() },
        }
    }
}

impl ThreadOps for Win32ThreadOps {
    fn snapshot_process_tids(&mut self, out: &mut Vec<u32>) -> bool {
        // SAFETY: captures thread table snapshot; closed immediately after copying our PID's TIDs.
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return false;
        }
        let mut entry = THREADENTRY32 {
            dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
            cntUsage: 0,
            th32ThreadID: 0,
            th32OwnerProcessID: 0,
            tpBasePri: 0,
            tpDeltaPri: 0,
            dwFlags: 0,
        };
        // SAFETY: `entry.dwSize` initialized and `snap` is a valid ToolHelp snapshot handle.
        let mut ok = unsafe { Thread32First(snap, &mut entry) };
        while ok != 0 {
            if entry.th32OwnerProcessID == self.pid {
                out.push(entry.th32ThreadID);
            }
            entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
            ok = unsafe { Thread32Next(snap, &mut entry) };
        }
        // SAFETY: closes the ToolHelp snapshot before inspecting any thread handles.
        unsafe {
            CloseHandle(snap);
        }
        true
    }

    fn inspect_and_pin(&mut self, tid: u32, group: u16, mask: usize) -> InspectOutcome {
        let mut can_set = true;
        // SAFETY: opens a thread belonging to our own process.
        let mut h = unsafe {
            OpenThread(
                THREAD_SET_INFORMATION | THREAD_QUERY_LIMITED_INFORMATION,
                0,
                tid,
            )
        };
        if h.is_null() {
            can_set = false;
            h = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, tid) };
        }
        if h.is_null() {
            return InspectOutcome::Unreadable;
        }
        // SAFETY: h is a valid thread handle opened with THREAD_QUERY_LIMITED_INFORMATION.
        if unsafe { GetProcessIdOfThread(h) } != self.pid {
            // SAFETY: closes the foreign thread handle before returning.
            unsafe {
                CloseHandle(h);
            }
            return InspectOutcome::Unreadable;
        }
        let outcome = match read_thread_is_d3d_bg(h) {
            None => InspectOutcome::Unreadable,
            Some(false) => InspectOutcome::NonD3d,
            Some(true) if !can_set => InspectOutcome::MatchedPinFailed,
            Some(true) => {
                let aff = GROUP_AFFINITY {
                    Mask: mask,
                    Group: group,
                    Reserved: [0; 3],
                };
                let throttle = THREAD_POWER_THROTTLING_STATE {
                    Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
                    ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
                    StateMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
                };
                // SAFETY: valid thread handle opened with `THREAD_SET_INFORMATION`.
                let aff_ok = unsafe { SetThreadGroupAffinity(h, &aff, std::ptr::null_mut()) };
                let _ = unsafe {
                    SetThreadInformation(
                        h,
                        ThreadPowerThrottling,
                        (&raw const throttle).cast::<c_void>(),
                        std::mem::size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
                    )
                };
                if aff_ok != 0 {
                    InspectOutcome::Pinned
                } else {
                    InspectOutcome::MatchedPinFailed
                }
            }
        };
        // SAFETY: closes the thread handle opened above.
        unsafe {
            CloseHandle(h);
        }
        outcome
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ScanReport {
    newly_pinned: usize,
    total_pinned: usize,
    matched: usize,
    cached_non_d3d: usize,
    inspected_new: usize,
}

#[derive(Default)]
struct PinScanner {
    pinned_tids: HashSet<u32>,
    non_d3d_tids: HashSet<u32>,
    ignored_tids: HashSet<u32>,
    live_tids_buf: Vec<u32>,
    live_tids_set: HashSet<u32>,
}

impl PinScanner {
    fn ignore_tid(&mut self, tid: u32) {
        self.ignored_tids.insert(tid);
    }

    fn scan_and_pin(&mut self, ops: &mut impl ThreadOps, group: u16, mask: usize) -> ScanReport {
        self.live_tids_buf.clear();
        if !ops.snapshot_process_tids(&mut self.live_tids_buf) {
            return ScanReport {
                newly_pinned: 0,
                total_pinned: self.pinned_tids.len(),
                matched: self.pinned_tids.len(),
                cached_non_d3d: self.non_d3d_tids.len(),
                inspected_new: 0,
            };
        }

        self.live_tids_set.clear();
        self.live_tids_set.extend(self.live_tids_buf.iter().copied());
        // Prune exited threads so caches stay bounded and recycled Windows TIDs get inspected.
        self.pinned_tids.retain(|tid| self.live_tids_set.contains(tid));
        self.non_d3d_tids.retain(|tid| self.live_tids_set.contains(tid));

        let mut newly_pinned = 0usize;
        let mut matched = 0usize;
        let mut inspected_new = 0usize;

        for &tid in &self.live_tids_buf {
            if self.ignored_tids.contains(&tid) || self.non_d3d_tids.contains(&tid) {
                continue;
            }
            if self.pinned_tids.contains(&tid) {
                matched += 1;
                continue;
            }
            inspected_new += 1;
            match ops.inspect_and_pin(tid, group, mask) {
                InspectOutcome::Pinned => {
                    matched += 1;
                    if self.pinned_tids.insert(tid) {
                        newly_pinned += 1;
                    }
                }
                InspectOutcome::MatchedPinFailed => {
                    matched += 1;
                }
                InspectOutcome::NonD3d => {
                    self.non_d3d_tids.insert(tid);
                }
                InspectOutcome::Unreadable => {}
            }
        }

        ScanReport {
            newly_pinned,
            total_pinned: self.pinned_tids.len(),
            matched,
            cached_non_d3d: self.non_d3d_tids.len(),
            inspected_new,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct WorkerSchedule {
    boot_poll: Duration,
    initial_rescans: [Duration; 3],
    steady_backoff: Duration,
    full_pinned_threads: usize,
}

impl WorkerSchedule {
    const DEFAULT: Self = Self {
        boot_poll: BOOT_POLL_INTERVAL,
        initial_rescans: INITIAL_RESCAN_DELAYS,
        steady_backoff: STEADY_BACKOFF_INTERVAL,
        full_pinned_threads: FULL_PINNED_THREAD_COUNT,
    };

    /// Once `>= 8` D3D background threads are pinned (or after the initial 3
    /// rescans at `2s`, `5s`, `10s`), backs off to a `30s` check interval.
    fn next_scan_interval(&self, pinned_count: usize, rescans_completed: usize) -> Duration {
        if pinned_count >= self.full_pinned_threads {
            return self.steady_backoff;
        }
        self.initial_rescans
            .get(rescans_completed)
            .copied()
            .unwrap_or(self.steady_backoff)
    }
}

/// Lock-free single-shot signal from the Present thread to `larp-d3dbg-pin`.
struct GameplayTrigger {
    armed: AtomicBool,
    triggered: AtomicBool,
    draws_bits: AtomicU64,
}

impl GameplayTrigger {
    const fn new() -> Self {
        Self {
            armed: AtomicBool::new(false),
            triggered: AtomicBool::new(false),
            draws_bits: AtomicU64::new(0),
        }
    }

    fn arm(&self) {
        self.draws_bits.store(0, Ordering::Relaxed);
        self.triggered.store(false, Ordering::Relaxed);
        self.armed.store(true, Ordering::Release);
    }

    fn disarm(&self) {
        self.armed.store(false, Ordering::Release);
    }

    /// Pure lock-free Present-thread trigger: zero syscalls, zero mutexes, zero allocations.
    #[inline]
    fn on_present_second(&self, draws_per_frame: f64) -> bool {
        if !(draws_per_frame > GAMEPLAY_DRAWS_THRESHOLD) {
            return false;
        }
        if !self.armed.load(Ordering::Relaxed) {
            return false;
        }
        if self
            .armed
            .compare_exchange(true, false, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        {
            self.draws_bits
                .store(draws_per_frame.to_bits(), Ordering::Relaxed);
            self.triggered.store(true, Ordering::Release);
            true
        } else {
            false
        }
    }

    #[inline]
    fn is_triggered(&self) -> bool {
        self.triggered.load(Ordering::Acquire)
    }

    #[inline]
    fn draws_per_frame(&self) -> f64 {
        f64::from_bits(self.draws_bits.load(Ordering::Relaxed))
    }
}

struct StopSignal {
    stop: AtomicBool,
    event: *mut c_void,
}

// SAFETY: Win32 manual-reset event HANDLE is kernel-synchronized across threads.
unsafe impl Send for StopSignal {}
unsafe impl Sync for StopSignal {}

impl StopSignal {
    fn new() -> Self {
        // SAFETY: manual-reset unnamed Win32 event, initially non-signaled.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        Self {
            stop: AtomicBool::new(false),
            event,
        }
    }

    fn signal(&self) {
        self.stop.store(true, Ordering::Release);
        if !self.event.is_null() {
            // SAFETY: `self.event` remains valid until `StopSignal::drop`.
            unsafe {
                let _ = SetEvent(self.event);
            }
        }
    }

    fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    fn wait_timeout(&self, duration: Duration) -> bool {
        if self.is_stopped() {
            return true;
        }
        if !self.event.is_null() {
            let wait_ms = duration.as_millis().min(u128::from(u32::MAX - 1)) as u32;
            // SAFETY: `self.event` is open for the lifetime of all `Arc<StopSignal>` owners.
            let rc = unsafe { WaitForSingleObject(self.event, wait_ms) };
            return rc == WAIT_OBJECT_0 || self.is_stopped();
        }
        let deadline = Instant::now() + duration;
        while !self.is_stopped() {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            std::thread::sleep((deadline - now).min(Duration::from_millis(50)));
        }
        true
    }
}

impl Drop for StopSignal {
    fn drop(&mut self) {
        if !self.event.is_null() {
            // SAFETY: last `Arc<StopSignal>` reference is dropping.
            unsafe {
                CloseHandle(self.event);
            }
        }
    }
}

struct PinWorker {
    stop: Arc<StopSignal>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl PinWorker {
    fn spawn<O, F, D>(
        mode: Mode,
        schedule: WorkerSchedule,
        trigger: Arc<GameplayTriggerRef>,
        mut resolve_affinity: F,
        mut ops: O,
        defer: D,
    ) -> Option<Self>
    where
        O: ThreadOps + Send + 'static,
        F: FnMut() -> Option<(u16, usize)> + Send + 'static,
        D: Fn() -> bool + Send + 'static,
    {
        let stop = Arc::new(StopSignal::new());
        let worker_stop = Arc::clone(&stop);
        let handle = std::thread::Builder::new()
            .name("larp-d3dbg-pin".to_owned())
            .spawn(move || {
                // SAFETY: lowers helper thread priority so background scans never preempt game/render work.
                unsafe {
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                }
                let mut scanner = PinScanner::default();
                // SAFETY: always valid for the current thread.
                scanner.ignore_tid(unsafe { GetCurrentThreadId() });
                run_pin_worker_loop(
                    mode,
                    schedule,
                    &trigger,
                    &worker_stop,
                    &mut resolve_affinity,
                    &mut scanner,
                    &mut ops,
                    &defer,
                );
            })
            .ok()?;
        Some(Self {
            stop,
            handle: Some(handle),
        })
    }

    fn shutdown(&mut self) {
        self.stop.signal();
        if let Some(handle) = self.handle.take()
            && handle.thread().id() != std::thread::current().id()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for PinWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

enum GameplayTriggerRef {
    Global,
    #[cfg(test)]
    Local(GameplayTrigger),
}

impl GameplayTriggerRef {
    fn get(&self) -> &GameplayTrigger {
        match self {
            Self::Global => &GLOBAL_TRIGGER,
            #[cfg(test)]
            Self::Local(t) => t,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_pin_worker_loop<O, F>(
    mode: Mode,
    schedule: WorkerSchedule,
    trigger_ref: &GameplayTriggerRef,
    stop: &StopSignal,
    resolve_affinity: &mut F,
    scanner: &mut PinScanner,
    ops: &mut O,
    defer: &dyn Fn() -> bool,
) where
    O: ThreadOps,
    F: FnMut() -> Option<(u16, usize)>,
{
    let trigger = trigger_ref.get();
    while !trigger.is_triggered() {
        if stop.wait_timeout(schedule.boot_poll) {
            return;
        }
    }
    if stop.is_stopped() {
        return;
    }
    let deferred_from = Instant::now();
    let mut deferred = false;
    while defer() {
        deferred = true;
        if stop.wait_timeout(schedule.boot_poll) {
            return;
        }
    }
    if deferred {
        tracing::info!(
            mode = mode.label(),
            deferred_ms = deferred_from.elapsed().as_millis() as u64,
            "d3dbg: pinning waited for the pipeline hold to end and bank 1 to drain"
        );
    }

    let Some((group, mask)) = resolve_affinity() else {
        tracing::warn!(
            mode = mode.label(),
            pin_lps = mode.pin_count(),
            "d3dbg: spare LP affinity unavailable; skipping D3D Background Thread pinning"
        );
        return;
    };

    let mut logged_first_pin = false;
    let mut rescans_completed = 0usize;
    loop {
        if stop.is_stopped() {
            break;
        }
        let report = scanner.scan_and_pin(ops, group, mask);
        let delay = schedule.next_scan_interval(report.total_pinned, rescans_completed);
        if report.newly_pinned > 0 || !logged_first_pin {
            logged_first_pin = true;
            tracing::info!(
                mode = mode.label(),
                newly_pinned = report.newly_pinned,
                total_pinned = report.total_pinned,
                matched = report.matched,
                cached_non_d3d = report.cached_non_d3d,
                inspected_new = report.inspected_new,
                next_rescan_s = delay.as_secs(),
                group,
                mask = format_args!("{mask:#x}"),
                draws_per_frame = format_args!("{:.0}", trigger.draws_per_frame()),
                "d3dbg: pinned D3D Background Thread(s) to spare LP + Win11 EcoQoS"
            );
        }
        if stop.wait_timeout(delay) {
            break;
        }
        rescans_completed = rescans_completed.saturating_add(1);
    }
}

struct SendDevice6(ID3D12Device6);
// SAFETY: `ID3D12Device6` methods are free-threaded per D3D12 specification.
unsafe impl Send for SendDevice6 {}
unsafe impl Sync for SendDevice6 {}

fn spawn_phase_worker(
    mode: Mode,
    d6: Option<SendDevice6>,
    mut intrusive_active: bool,
    commit_s: Option<u64>,
) -> Option<PinWorker> {
    let started = Instant::now();
    let stop = Arc::new(StopSignal::new());
    let worker_stop = Arc::clone(&stop);
    let handle = std::thread::Builder::new()
        .name("larp-d3dbg-pin".to_owned())
        .spawn(move || {
            // SAFETY: background helper runs below normal priority.
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            }
            let mut gameplay_handled = false;
            loop {
                if worker_stop.is_stopped() {
                    break;
                }
                if !gameplay_handled && GLOBAL_TRIGGER.is_triggered() {
                    gameplay_handled = true;
                    if intrusive_active
                        && let Some(ref dev6) = d6
                    {
                        let _ = unsafe {
                            dev6.0.SetBackgroundProcessingMode(
                                D3D12_BACKGROUND_PROCESSING_MODE_ALLOWED,
                                D3D12_MEASUREMENTS_ACTION_KEEP_ALL,
                                None,
                                None,
                            )
                        };
                        intrusive_active = false;
                    }
                }
                if let Some(target_s) = commit_s
                    && started.elapsed().as_secs() >= target_s
                {
                    run_phase_commit_freeze(mode, d6.as_ref());
                    break;
                }
                if commit_s.is_none() && gameplay_handled {
                    break;
                }
                if worker_stop.wait_timeout(BOOT_POLL_INTERVAL) {
                    break;
                }
            }
        })
        .ok()?;
    Some(PinWorker {
        stop,
        handle: Some(handle),
    })
}

fn run_phase_commit_freeze(mode: Mode, d6: Option<&SendDevice6>) {
    let Some(d6) = d6 else {
        tracing::warn!("d3dbg: ID3D12Device6 unavailable for phase commit+freeze");
        return;
    };
    let started = Instant::now();
    // SAFETY: manual-reset unnamed Win32 event closed before returning.
    let raw_event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    let event_opt = (!raw_event.is_null()).then_some(HANDLE(raw_event));
    let mut further = BOOL(0);
    // SAFETY: `SetBackgroundProcessingMode` is explicitly safe mid-flight per DirectX spec.
    let res = unsafe {
        d6.0.SetBackgroundProcessingMode(
            D3D12_BACKGROUND_PROCESSING_MODE_DISABLE_BACKGROUND_WORK,
            D3D12_MEASUREMENTS_ACTION_COMMIT_RESULTS_HIGH_PRIORITY,
            event_opt,
            Some(&mut further),
        )
    };
    match res {
        Ok(()) => {
            if !raw_event.is_null() {
                let _ = unsafe { WaitForSingleObject(raw_event, COMMIT_WAIT_MS) };
            }
            let commit_ms = started.elapsed().as_millis();
            larp_core::bench::label("d3d_bg_work", "phase-frozen".to_owned());
            tracing::info!(
                commit_ms,
                further_desired = further.as_bool(),
                "d3dbg: COMMIT_RESULTS_HIGH_PRIORITY + DISABLE_BACKGROUND_WORK completed (phase-frozen)"
            );
        }
        Err(error) => {
            let hresult = format!("{:#010x}", error.code().0 as u32);
            // Retail fallback (e.g. Developer Mode off -> 0x887A002D): commit retail-safe results and keep containment active.
            let _ = unsafe {
                d6.0.SetBackgroundProcessingMode(
                    D3D12_BACKGROUND_PROCESSING_MODE_ALLOWED,
                    D3D12_MEASUREMENTS_ACTION_COMMIT_RESULTS,
                    event_opt,
                    Some(&mut further),
                )
            };
            if !raw_event.is_null() {
                let _ = unsafe { WaitForSingleObject(raw_event, COMMIT_WAIT_MS) };
            }
            let fallback = if mode == Mode::Hybrid {
                "hybrid-pin1-fallback"
            } else {
                "phase-fallback"
            };
            larp_core::bench::label("d3d_bg_work", fallback.to_owned());
            tracing::warn!(
                %hresult,
                %error,
                fallback,
                "d3dbg: phase commit+freeze refused (Developer Mode off?); fell back to retail COMMIT_RESULTS + containment"
            );
        }
    }
    if !raw_event.is_null() {
        unsafe { CloseHandle(raw_event) };
    }
}

static GLOBAL_TRIGGER: GameplayTrigger = GameplayTrigger::new();

fn pin_deferred() -> bool {
    defers_pin(
        crate::pipeline::dual::armed(),
        crate::pipeline::holding_input(),
        crate::pipeline::dual::waiting(),
    )
}

fn defers_pin(dual_armed: bool, holding_input: bool, bank1_waiting: u64) -> bool {
    dual_armed && (holding_input || bank1_waiting > 0)
}
static WORKER: OnceLock<Mutex<Option<PinWorker>>> = OnceLock::new();

fn install_worker(worker: Option<PinWorker>) {
    let lock = WORKER.get_or_init(|| Mutex::new(None));
    let mut slot = lock.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(mut prev) = slot.take() {
        prev.shutdown();
    }
    *slot = worker;
}

/// Initializes D3D12 background-processing policy right after device creation.
pub(crate) fn init(device: &ID3D12Device) {
    let mode_env = std::env::var("LARP_D3D_BG_MODE").ok();
    let legacy_env = std::env::var("LARP_DISABLE_D3D_BG_WORK").ok();
    let (mode, bad) = resolve_mode(mode_env.as_deref(), legacy_env.as_deref());
    if let Some(bad) = bad {
        tracing::warn!(
            value = %bad,
            "d3dbg: unrecognised LARP_D3D_BG_MODE (expected hybrid|pin1|pin2|phase|off|driver); defaulting to hybrid"
        );
    }

    let commit_s = resolve_commit_seconds(
        mode,
        std::env::var("LARP_D3D_BG_COMMIT_S").ok().as_deref(),
        std::env::var("LARP_BENCH_SKIP_S").ok().as_deref(),
    );

    match mode {
        Mode::Driver => {
            GLOBAL_TRIGGER.disarm();
            install_worker(None);
            larp_core::bench::label("d3d_bg_work", mode.label().to_owned());
            tracing::info!(
                "d3d12: SetBackgroundProcessingMode not called, driver default kept (LARP_D3D_BG_MODE=driver)"
            );
        }
        Mode::Off => {
            GLOBAL_TRIGGER.disarm();
            install_worker(None);
            let set = device.cast::<ID3D12Device6>().and_then(|d6| unsafe {
                d6.SetBackgroundProcessingMode(
                    D3D12_BACKGROUND_PROCESSING_MODE_DISABLE_BACKGROUND_WORK,
                    D3D12_MEASUREMENTS_ACTION_KEEP_ALL,
                    None,
                    None,
                )
            });
            match set {
                Ok(()) => {
                    larp_core::bench::label("d3d_bg_work", "disabled".to_owned());
                    tracing::info!(
                        "d3d12: SetBackgroundProcessingMode(DISABLE_BACKGROUND_WORK) -> ok (legacy off mode)"
                    );
                }
                Err(error) => {
                    let hresult = format!("{:#010x}", error.code().0 as u32);
                    larp_core::bench::label("d3d_bg_work", format!("failed {hresult}"));
                    tracing::warn!(
                        %hresult,
                        %error,
                        "d3d12: SetBackgroundProcessingMode(DISABLE_BACKGROUND_WORK) -> failed, driver background work stays on"
                    );
                }
            }
        }
        Mode::Phase => {
            let d6 = device.cast::<ID3D12Device6>().ok().map(SendDevice6);
            let mut intrusive_active = false;
            if let Some(ref dev6) = d6 {
                // Retail-safe warmup profiling until 3D rendering begins.
                let res = unsafe {
                    dev6.0.SetBackgroundProcessingMode(
                        D3D12_BACKGROUND_PROCESSING_MODE_ALLOW_INTRUSIVE_MEASUREMENTS,
                        D3D12_MEASUREMENTS_ACTION_KEEP_ALL,
                        None,
                        None,
                    )
                };
                if res.is_ok() {
                    intrusive_active = true;
                }
            }
            GLOBAL_TRIGGER.arm();
            let worker = spawn_phase_worker(mode, d6, intrusive_active, commit_s);
            install_worker(worker);
            larp_core::bench::label("d3d_bg_work", "phase-warmup".to_owned());
            tracing::info!(
                commit_s = ?commit_s,
                intrusive_active,
                "d3dbg: phase-lock mode armed (boot unpinned -> commit+freeze at t+{}s)",
                commit_s.unwrap_or(95)
            );
        }
        Mode::Hybrid | Mode::Pin1 | Mode::Pin2 => {
            // `Mode::Hybrid` is strictly pure `pin1` (never touches `ID3D12Device6` or
            // `COMMIT_RESULTS_HIGH_PRIORITY` / `DISABLE_BACKGROUND_WORK`).
            let pin_count = mode.pin_count();
            GLOBAL_TRIGGER.arm();
            let worker = PinWorker::spawn(
                mode,
                WorkerSchedule::DEFAULT,
                Arc::new(GameplayTriggerRef::Global),
                move || query_target_affinity(pin_count),
                Win32ThreadOps::new(),
                pin_deferred,
            );
            install_worker(worker);
            larp_core::bench::label("d3d_bg_work", mode.label().to_owned());
            tracing::info!(
                mode = mode.label(),
                pin_lps = pin_count,
                commit_s = ?commit_s,
                "d3dbg: boot-unpinned ALLOWED; will pin D3D Background Threads to {} spare LP(s) + EcoQoS at gameplay start (background larp-d3dbg-pin)",
                pin_count
            );
        }
    }
}

/// Called once per second from `Meter::frame` on the Present thread with the
/// last second's `draws_per_frame`.
///
/// Strictly lock-free, mutex-free, allocation-free, and syscall-free: executes
/// only a single `AtomicBool::compare_exchange` at gameplay transition to signal
/// the pre-spawned `larp-d3dbg-pin` helper thread.
#[inline(never)]
pub(crate) fn second(draws_per_frame: f64) {
    let _ = GLOBAL_TRIGGER.on_present_second(draws_per_frame);
}

/// Signals `larp-d3dbg-pin` to stop and joins it cleanly on shutdown.
pub(crate) fn shutdown() {
    GLOBAL_TRIGGER.disarm();
    install_worker(None);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Barrier;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn env_parsing_handles_all_modes_aliases_and_legacy_overrides() {
        assert_eq!(resolve_mode(None, None), (Mode::Hybrid, None));
        assert_eq!(resolve_mode(Some(""), None), (Mode::Hybrid, None));
        assert_eq!(resolve_mode(Some("hybrid"), None), (Mode::Hybrid, None));
        assert_eq!(resolve_mode(Some("pin"), None), (Mode::Pin1, None));
        assert_eq!(resolve_mode(Some("pin1"), None), (Mode::Pin1, None));
        assert_eq!(resolve_mode(Some("pin2"), None), (Mode::Pin2, None));
        assert_eq!(resolve_mode(Some("phase"), None), (Mode::Phase, None));
        assert_eq!(resolve_mode(Some("lock"), None), (Mode::Phase, None));
        assert_eq!(resolve_mode(Some("off"), None), (Mode::Off, None));
        assert_eq!(resolve_mode(Some("0"), None), (Mode::Off, None));
        assert_eq!(resolve_mode(Some("driver"), None), (Mode::Driver, None));
        assert_eq!(resolve_mode(Some("default"), None), (Mode::Driver, None));

        // Legacy LARP_DISABLE_D3D_BG_WORK honored when LARP_D3D_BG_MODE unset
        assert_eq!(resolve_mode(None, Some("1")), (Mode::Off, None));
        assert_eq!(resolve_mode(None, Some("true")), (Mode::Off, None));
        assert_eq!(resolve_mode(None, Some("0")), (Mode::Driver, None));
        assert_eq!(resolve_mode(None, Some("false")), (Mode::Driver, None));

        // Explicit LARP_D3D_BG_MODE overrides legacy env var
        assert_eq!(resolve_mode(Some("pin1"), Some("1")), (Mode::Pin1, None));
        assert_eq!(resolve_mode(Some("hybrid"), Some("0")), (Mode::Hybrid, None));

        // Unknown falls back to Hybrid with warning payload
        assert_eq!(
            resolve_mode(Some("bogus"), None),
            (Mode::Hybrid, Some("bogus".to_owned()))
        );
    }

    #[test]
    fn commit_timing_resolves_only_for_explicit_phase_mode() {
        // Mode::Hybrid (default) MUST stay pure pin1 and NEVER auto-trigger commit/disable
        // from LARP_BENCH_SKIP_S or LARP_D3D_BG_COMMIT_S.
        assert_eq!(resolve_commit_seconds(Mode::Hybrid, None, None), None);
        assert_eq!(resolve_commit_seconds(Mode::Hybrid, None, Some("110")), None);
        assert_eq!(
            resolve_commit_seconds(Mode::Hybrid, Some("80"), Some("110")),
            None
        );
        // Only explicit LARP_D3D_BG_MODE=phase opts into commit/phase-lock.
        assert_eq!(resolve_commit_seconds(Mode::Phase, None, None), Some(95));
        assert_eq!(
            resolve_commit_seconds(Mode::Phase, None, Some("110")),
            Some(95)
        );
        assert_eq!(
            resolve_commit_seconds(Mode::Phase, Some("80"), Some("110")),
            Some(80)
        );
        assert_eq!(
            resolve_commit_seconds(Mode::Pin1, Some("80"), Some("110")),
            None
        );
        assert_eq!(
            resolve_commit_seconds(Mode::Off, Some("80"), Some("110")),
            None
        );
    }

    #[test]
    fn target_lp_picks_lp15_on_8c16t_and_last_ecore_on_hybrid_intel() {
        // Homogeneous AMD 8C/16T: 8 cores, 16 LPs (0..15), all efficiency_class = 0
        let amd: Vec<CpuInfo> = (0u8..16)
            .map(|lp| CpuInfo {
                group: 0,
                lp_in_group: lp,
                core_index: lp / 2,
                efficiency_class: 0,
            })
            .collect();
        assert_eq!(select_target_lps(&amd, 1), Some((0, 1usize << 15)));
        assert_eq!(
            select_target_lps(&amd, 2),
            Some((0, (1usize << 14) | (1usize << 15)))
        );

        // Hybrid Intel 8P (eff=1, LPs 0..15) + 8E (eff=0, LPs 16..23)
        let mut intel = Vec::new();
        for lp in 0u8..16 {
            intel.push(CpuInfo {
                group: 0,
                lp_in_group: lp,
                core_index: lp / 2,
                efficiency_class: 1,
            });
        }
        for i in 0u8..8 {
            intel.push(CpuInfo {
                group: 0,
                lp_in_group: 16 + i,
                core_index: 8 + i,
                efficiency_class: 0,
            });
        }
        assert_eq!(select_target_lps(&intel, 1), Some((0, 1usize << 23)));
        assert_eq!(
            select_target_lps(&intel, 2),
            Some((0, (1usize << 22) | (1usize << 23)))
        );
    }

    #[test]
    fn matches_d3d_background_thread_prefix_only() {
        assert!(is_d3d_bg_thread_name("D3D Background Thread 0"));
        assert!(is_d3d_bg_thread_name("D3D Background Thread 7"));
        assert!(!is_d3d_bg_thread_name("D3D12 Worker"));
        assert!(!is_d3d_bg_thread_name("larp-relay"));

        let to_utf16 = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        assert!(is_d3d_bg_thread_utf16(&to_utf16("D3D Background Thread 0")));
        assert!(is_d3d_bg_thread_utf16(&to_utf16("D3D Background Thread 15")));
        assert!(!is_d3d_bg_thread_utf16(&to_utf16("")));
        assert!(!is_d3d_bg_thread_utf16(&to_utf16("D3D Background Thread")));
        assert!(!is_d3d_bg_thread_utf16(&to_utf16("larp-d3dbg-pin")));
    }

    #[test]
    fn present_trigger_is_lock_free_single_shot_and_threshold_gated() {
        let trigger = Arc::new(GameplayTrigger::new());

        // Unarmed (before init or Mode::Off / Mode::Driver): never fires.
        assert!(!trigger.on_present_second(2400.0));
        assert!(!trigger.is_triggered());

        // Armed: draws <= 500 or NaN do not fire.
        trigger.arm();
        assert!(!trigger.on_present_second(0.0));
        assert!(!trigger.on_present_second(499.9));
        assert!(!trigger.on_present_second(500.0));
        assert!(!trigger.on_present_second(-10.0));
        assert!(!trigger.on_present_second(f64::NAN));
        assert!(!trigger.is_triggered());

        // 8 threads racing `on_present_second` concurrently: AtomicBool::compare_exchange
        // elects exactly 1 winner without blocking.
        let barrier = Arc::new(Barrier::new(8));
        let winners = Arc::new(AtomicUsize::new(0));
        let mut joins = Vec::new();
        for _ in 0..8 {
            let t = Arc::clone(&trigger);
            let b = Arc::clone(&barrier);
            let w = Arc::clone(&winners);
            joins.push(std::thread::spawn(move || {
                b.wait();
                if t.on_present_second(1850.5) {
                    w.fetch_add(1, Ordering::Relaxed);
                }
            }));
        }
        for j in joins {
            j.join().unwrap();
        }
        assert_eq!(winners.load(Ordering::Relaxed), 1);
        assert!(trigger.is_triggered());
        assert_eq!(trigger.draws_per_frame(), 1850.5);

        // Subsequent Present ticks take the relaxed fast-exit without re-triggering.
        assert!(!trigger.on_present_second(3200.0));
        assert_eq!(trigger.draws_per_frame(), 1850.5);
    }

    #[derive(Clone)]
    struct MockEntry {
        name: Option<String>,
        pin_succeeds: bool,
    }

    struct MockThreadOps {
        threads: Vec<(u32, MockEntry)>,
        inspect_calls: HashMap<u32, usize>,
        total_inspects: usize,
        pinned_affinities: HashMap<u32, (u16, usize)>,
    }

    impl MockThreadOps {
        fn new(threads: Vec<(u32, MockEntry)>) -> Self {
            Self {
                threads,
                inspect_calls: HashMap::new(),
                total_inspects: 0,
                pinned_affinities: HashMap::new(),
            }
        }
    }

    impl ThreadOps for MockThreadOps {
        fn snapshot_process_tids(&mut self, out: &mut Vec<u32>) -> bool {
            out.extend(self.threads.iter().map(|(tid, _)| *tid));
            true
        }

        fn inspect_and_pin(&mut self, tid: u32, group: u16, mask: usize) -> InspectOutcome {
            self.total_inspects += 1;
            *self.inspect_calls.entry(tid).or_insert(0) += 1;
            let Some((_, entry)) = self.threads.iter().find(|(id, _)| *id == tid) else {
                return InspectOutcome::Unreadable;
            };
            let Some(ref desc) = entry.name else {
                return InspectOutcome::Unreadable;
            };
            if is_d3d_bg_thread_name(desc) {
                if entry.pin_succeeds {
                    self.pinned_affinities.insert(tid, (group, mask));
                    InspectOutcome::Pinned
                } else {
                    InspectOutcome::MatchedPinFailed
                }
            } else {
                InspectOutcome::NonD3d
            }
        }
    }

    #[test]
    fn tid_cache_skips_known_non_d3d_and_pinned_threads_and_handles_tid_reuse() {
        let non_d3d = |s: &str| MockEntry {
            name: Some(s.to_owned()),
            pin_succeeds: true,
        };
        let d3d_bg = |i: u32| MockEntry {
            name: Some(format!("D3D Background Thread {i}")),
            pin_succeeds: true,
        };

        let mut ops = MockThreadOps::new(vec![
            (10, non_d3d("")),
            (11, non_d3d("main")),
            (12, non_d3d("larp-reaper")),
            (13, non_d3d("DirectStorage")),
            (99, non_d3d("larp-d3dbg-pin")),
            (100, d3d_bg(0)),
            (101, d3d_bg(1)),
            (102, d3d_bg(2)),
            (103, d3d_bg(3)),
            (104, d3d_bg(4)),
        ]);
        let mut scanner = PinScanner::default();
        scanner.ignore_tid(99);

        // Scan 1: inspects 4 non-D3D + 5 D3D BG = 9 TIDs (skips ignored self TID 99).
        let r1 = scanner.scan_and_pin(&mut ops, 0, 1usize << 15);
        assert_eq!(
            r1,
            ScanReport {
                newly_pinned: 5,
                total_pinned: 5,
                matched: 5,
                cached_non_d3d: 4,
                inspected_new: 9,
            }
        );
        assert_eq!(ops.total_inspects, 9);
        assert!(!ops.inspect_calls.contains_key(&99));

        // Scan 2 with identical thread table: ZERO `OpenThread` / `GetThreadDescription` calls!
        let r2 = scanner.scan_and_pin(&mut ops, 0, 1usize << 15);
        assert_eq!(
            r2,
            ScanReport {
                newly_pinned: 0,
                total_pinned: 5,
                matched: 5,
                cached_non_d3d: 4,
                inspected_new: 0,
            }
        );
        assert_eq!(ops.total_inspects, 9);

        // Scan 3: 1 new non-D3D TID (14), 3 new D3D BG TIDs (105..107), and 1 transiently
        // unreadable TID (200) -> inspects ONLY the 5 new TIDs; previously known 9 stay cached.
        ops.threads.push((14, non_d3d("XAudio2")));
        ops.threads.push((105, d3d_bg(5)));
        ops.threads.push((106, d3d_bg(6)));
        ops.threads.push((107, d3d_bg(7)));
        ops.threads.push((
            200,
            MockEntry {
                name: None,
                pin_succeeds: true,
            },
        ));
        let r3 = scanner.scan_and_pin(&mut ops, 0, 1usize << 15);
        assert_eq!(
            r3,
            ScanReport {
                newly_pinned: 3,
                total_pinned: 8,
                matched: 8,
                cached_non_d3d: 5,
                inspected_new: 5,
            }
        );
        assert_eq!(ops.total_inspects, 14);
        for tid in [10u32, 11, 12, 13, 100, 101, 102, 103, 104] {
            assert_eq!(
                ops.inspect_calls[&tid], 1,
                "known TID {tid} must not be re-opened"
            );
        }

        // Scan 4: TID 12 exits, and transiently unreadable TID 200 becomes readable as BG thread 8.
        ops.threads.retain(|(tid, _)| *tid != 12);
        ops.threads
            .iter_mut()
            .find(|(tid, _)| *tid == 200)
            .unwrap()
            .1 = d3d_bg(8);
        let r4 = scanner.scan_and_pin(&mut ops, 0, 1usize << 15);
        assert_eq!(
            r4,
            ScanReport {
                newly_pinned: 1,
                total_pinned: 9,
                matched: 9,
                cached_non_d3d: 4,
                inspected_new: 1,
            }
        );

        // Scan 5: Windows recycles exited TID 12 for a new D3D Background Thread -> inspected & pinned!
        ops.threads.push((12, d3d_bg(9)));
        let r5 = scanner.scan_and_pin(&mut ops, 0, 1usize << 15);
        assert_eq!(r5.newly_pinned, 1);
        assert_eq!(r5.total_pinned, 10);
        assert_eq!(r5.inspected_new, 1);
        assert_eq!(ops.pinned_affinities[&12], (0, 1usize << 15));
    }

    #[test]
    fn backoff_schedule_steps_2s_5s_10s_then_30s_or_immediately_30s_at_8_pinned() {
        let sched = WorkerSchedule::DEFAULT;

        // Fewer than 8 D3D BG threads pinned: 3 initial rescans at 2s, 5s, 10s, then 30s steady.
        for pinned in [0usize, 4, 7] {
            assert_eq!(sched.next_scan_interval(pinned, 0), Duration::from_secs(2));
            assert_eq!(sched.next_scan_interval(pinned, 1), Duration::from_secs(5));
            assert_eq!(sched.next_scan_interval(pinned, 2), Duration::from_secs(10));
            assert_eq!(sched.next_scan_interval(pinned, 3), Duration::from_secs(30));
            assert_eq!(sched.next_scan_interval(pinned, 4), Duration::from_secs(30));
        }

        // Once >= 8 D3D BG threads are pinned, immediately backs off to 30s even on scan 0.
        for pinned in [8usize, 9, 16] {
            for rescan in 0..=4 {
                assert_eq!(
                    sched.next_scan_interval(pinned, rescan),
                    Duration::from_secs(30)
                );
            }
        }
    }

    struct SharedMockOps {
        scans: Arc<AtomicUsize>,
        pinned_total: Arc<AtomicUsize>,
        caller_tids: Arc<Mutex<Vec<u32>>>,
    }

    impl ThreadOps for SharedMockOps {
        fn snapshot_process_tids(&mut self, out: &mut Vec<u32>) -> bool {
            // SAFETY: queries background worker thread's own Win32 TID.
            let me = unsafe { GetCurrentThreadId() };
            self.caller_tids.lock().unwrap().push(me);
            let scan_idx = self.scans.fetch_add(1, Ordering::AcqRel);
            out.extend([500u32, 501, 502]);
            // First scan sees 4 BG threads; first rescan sees all 8 BG threads -> triggers 10s steady backoff.
            let bg_count = if scan_idx == 0 { 4u32 } else { 8u32 };
            for i in 0..bg_count {
                out.push(1000 + i);
            }
            true
        }

        fn inspect_and_pin(&mut self, tid: u32, _group: u16, _mask: usize) -> InspectOutcome {
            if tid >= 1000 {
                self.pinned_total.fetch_add(1, Ordering::AcqRel);
                InspectOutcome::Pinned
            } else {
                InspectOutcome::NonD3d
            }
        }
    }

    #[test]
    fn background_pin_worker_runs_off_present_backs_off_and_exits_cleanly_on_drop() {
        // SAFETY: current test thread's Win32 TID (simulating Present thread).
        let present_tid = unsafe { GetCurrentThreadId() };
        let trigger_ref = Arc::new(GameplayTriggerRef::Local(GameplayTrigger::new()));
        trigger_ref.get().arm();

        let scans = Arc::new(AtomicUsize::new(0));
        let pinned_total = Arc::new(AtomicUsize::new(0));
        let caller_tids = Arc::new(Mutex::new(Vec::new()));

        let schedule = WorkerSchedule {
            boot_poll: Duration::from_millis(10),
            initial_rescans: [
                Duration::from_millis(15),
                Duration::from_millis(20),
                Duration::from_millis(25),
            ],
            // Multi-second steady backoff proves `Drop` wakes `WaitForSingleObject` immediately.
            steady_backoff: Duration::from_secs(10),
            full_pinned_threads: 8,
        };

        let worker = PinWorker::spawn(
            Mode::Hybrid,
            schedule,
            Arc::clone(&trigger_ref),
            || Some((0, 1usize << 15)),
            SharedMockOps {
                scans: Arc::clone(&scans),
                pinned_total: Arc::clone(&pinned_total),
                caller_tids: Arc::clone(&caller_tids),
            },
            || false,
        )
        .expect("spawn larp-d3dbg-pin");

        // Sub-threshold Present ticks never wake the worker.
        assert!(!trigger_ref.get().on_present_second(120.0));
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(scans.load(Ordering::Acquire), 0);

        // Gameplay Present tick signals worker via single lock-free compare_exchange.
        assert!(trigger_ref.get().on_present_second(2450.0));

        let wait_start = Instant::now();
        while pinned_total.load(Ordering::Acquire) < 8 {
            assert!(
                wait_start.elapsed() < Duration::from_secs(2),
                "timed out waiting for background worker to pin all 8 threads"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        // Worker completed scan 0 (4 pinned) + rescan 1 (4 newly pinned = 8 total) and is now
        // parked inside the 10-second steady backoff wait.
        assert_eq!(scans.load(Ordering::Acquire), 2);
        {
            let tids = caller_tids.lock().unwrap();
            assert!(!tids.is_empty());
            for &tid in tids.iter() {
                assert_ne!(tid, present_tid, "scans must never execute on Present thread");
            }
        }

        // Dropping `PinWorker` signals `StopSignal` and joins immediately out of the 10s sleep.
        let drop_start = Instant::now();
        drop(worker);
        assert!(
            drop_start.elapsed() < Duration::from_millis(500),
            "PinWorker::drop must interrupt steady backoff sleep immediately"
        );
    }

    #[test]
    fn pinning_waits_while_the_hold_or_bank1_compiles_and_never_without_dual_pso() {
        assert!(!defers_pin(false, true, 0));
        assert!(!defers_pin(false, true, 1_677));
        assert!(!defers_pin(false, false, 9));
        assert!(defers_pin(true, true, 0));
        assert!(defers_pin(true, false, 1_498));
        assert!(defers_pin(true, true, 1_677));
        assert!(!defers_pin(true, false, 0));
    }

    #[test]
    fn a_triggered_worker_pins_only_once_the_deferral_clears() {
        let trigger_ref = Arc::new(GameplayTriggerRef::Local(GameplayTrigger::new()));
        trigger_ref.get().arm();
        let scans = Arc::new(AtomicUsize::new(0));
        let pinned_total = Arc::new(AtomicUsize::new(0));
        let caller_tids = Arc::new(Mutex::new(Vec::new()));
        let held = Arc::new(AtomicBool::new(true));
        let schedule = WorkerSchedule {
            boot_poll: Duration::from_millis(5),
            initial_rescans: [Duration::from_millis(5); 3],
            steady_backoff: Duration::from_secs(10),
            full_pinned_threads: 8,
        };
        let defer = {
            let held = Arc::clone(&held);
            move || held.load(Ordering::Acquire)
        };
        let worker = PinWorker::spawn(
            Mode::Hybrid,
            schedule,
            Arc::clone(&trigger_ref),
            || Some((0, 1usize << 15)),
            SharedMockOps {
                scans: Arc::clone(&scans),
                pinned_total: Arc::clone(&pinned_total),
                caller_tids: Arc::clone(&caller_tids),
            },
            defer,
        )
        .expect("spawn larp-d3dbg-pin");

        assert!(trigger_ref.get().on_present_second(2450.0));
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(scans.load(Ordering::Acquire), 0, "no scan while the hold or bank 1 defers pinning");
        assert_eq!(pinned_total.load(Ordering::Acquire), 0);

        held.store(false, Ordering::Release);
        let wait_start = Instant::now();
        while pinned_total.load(Ordering::Acquire) < 8 {
            assert!(wait_start.elapsed() < Duration::from_secs(2), "pinning never resumed after the deferral cleared");
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(worker);
    }
}
