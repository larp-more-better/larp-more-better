//! Which of the host's processors the title runs on.
//!
//! The console is uniform: eight cores of one kind with two hardware
//! threads each, seven of them the title's, which are the fourteen
//! processors its masks count. The title places its threads by those
//! numbers with `SetThreadGroupAffinity`, its only placement call (the five
//! recording threads share 8 to 12). On the console that only keeps groups
//! of threads apart; it says nothing about which of a host's cores are the
//! better ones, and a host has kinds: cores with a larger shared cache, or
//! cores of a faster class.
//!
//! `LARP_CORES` says what is done:
//! - `fast`, the default: the threads that run the title are bound to the
//!   host's better cores ([`better`]), with the layer's threads that do a
//!   frame's work beside them, and the title's masks are not passed on: the
//!   host's scheduler spreads those threads over those cores. Every other
//!   thread runs on all the processors the process was started with, so
//!   that compiles and writes do not take processors from the title's
//!   threads while the others idle: the layer's pipeline workers, its
//!   writers and watchers, the emulated console units (storage, XMA), and
//!   the host libraries' threads (the host D3D12's, the card driver's, the
//!   host's thread pool). The process itself is not bound: a thread's mask
//!   must lie inside its process's. A new thread starts with its process's
//!   mask, not its creator's (on Windows; Wine's server does the same), so
//!   each thread is bound by itself, before it runs anything of its own:
//!   - the title's main thread first thing (`spawn_main`'s start, [`title_thread`]);
//!   - every thread a title image creates: the title's `CreateThread` is
//!     this module's, which creates it suspended and binds it ([`CreateThread`]);
//!   - the layer's threads that run title code (the task queues' workers,
//!     delayed deliveries and completions, input callbacks, suspend
//!     routines) as each starts ([`title_thread`]);
//!   - the layer's frame threads as each starts (`larp_gpu::on_frame_thread`).
//!
//!   A mask a title image gives a thread with `SetThreadAffinityMask` (the
//!   video library's, for its own threads: one console processor) is not
//!   passed on either ([`SetThreadAffinityMask`]): it would take the thread
//!   off those cores, or put it on one processor of them.
//!
//!   A thread the card driver starts from the host's own side under Proton
//!   is not a Windows thread: it takes its creator's mask (Linux), which is
//!   all of the process's processors unless a bound thread created it. A host
//!   whose cores are all alike to the process binds nothing.
//! - `title`: the process is not bound, and a mask of console processors is
//!   translated: each console processor is one host core, taken in the
//!   host's order, and the thread may run on every hardware thread of the
//!   cores its mask names. (The call as it was put the five recording
//!   threads on two cores and a half on Windows, which numbers a core's two
//!   hardware threads next to each other: the other hardware thread of a
//!   recording thread's core busy for 76 to 84% of its running time, kernel
//!   traces.) A host that cannot give each console processor
//!   a core of its own gets no placement.
//! - `free`: nothing is bound and no mask is passed on.
#![allow(non_snake_case)]
// Title code calls this through its import table, passing pointers the real
// API would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Mutex, OnceLock};

use larp_core::opts::PrioMode;

use crate::modules::files::host;
use crate::{HleModule, hle_export};

pub mod topology;

/// `GROUP_AFFINITY`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GroupAffinity {
    mask: usize,
    group: u16,
    reserved: [u16; 3],
}

/// Processors the console gives a title, numbered from 0.
const CONSOLE_PROCESSORS: usize = 14;

/// Why the host has no core for each console processor.
#[derive(Clone, Copy)]
enum NoCores {
    /// The host would not describe its cores.
    NotTold,
    /// Its processors are in more than one group: a thread's mask names
    /// processors of one group only.
    Groups,
    /// It has this many cores of its fastest kind, fewer than the console
    /// has processors.
    Few(usize),
}

/// The host's cores of its fastest kind in the host's order, as the mask of
/// each core's processors: the first [`CONSOLE_PROCESSORS`] of them, one
/// for each console processor.
fn cores() -> &'static Result<[u64; CONSOLE_PROCESSORS], NoCores> {
    static CORES: OnceLock<Result<[u64; CONSOLE_PROCESSORS], NoCores>> = OnceLock::new();
    CORES.get_or_init(|| {
        let cores = host_cores();
        match &cores {
            Ok(cores) => tracing::info!(
                "thread placement: a console processor is a host core; console processors 0 to {} are the host's \
                 processors {}",
                CONSOLE_PROCESSORS - 1,
                cores.iter().map(|&core| listed(core)).collect::<Vec<_>>().join(", ")
            ),
            Err(why) => tracing::info!(
                "thread placement: the host has no core for each of the console's {CONSOLE_PROCESSORS} processors \
                 ({}); the title's placement of its threads is not passed on",
                match why {
                    NoCores::NotTold => "it would not describe its cores".to_owned(),
                    NoCores::Groups => "its processors are in more than one group".to_owned(),
                    NoCores::Few(cores) => format!("it has {cores} cores of its fastest kind"),
                }
            ),
        }
        cores
    })
}

/// `RelationProcessorCore`.
const CORE: u32 = 0;
/// `RelationCache`.
const CACHE: u32 = 2;

/// The host's description of itself by `relation`
/// (`GetLogicalProcessorInformationEx`): of each entry, its bytes.
fn described(relation: u32) -> Option<Vec<Vec<u8>>> {
    let describe = host!("kernel32.dll", "GetLogicalProcessorInformationEx": extern "system" fn(u32, *mut u8, *mut u32) -> i32);
    let mut len = 0u32;
    describe(relation, std::ptr::null_mut(), &mut len);
    // (In 8-byte words: the entries hold 8-byte masks.)
    let mut words = vec![0u64; (len as usize).div_ceil(8)];
    if len == 0 || describe(relation, words.as_mut_ptr().cast(), &mut len) == 0 {
        return None;
    }
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).take(len as usize).collect();
    let mut entries = Vec::new();
    let mut at = 0;
    while at + 8 <= bytes.len() {
        let size = word(&bytes, at + 4, 4) as usize;
        if size < 8 || at + size > bytes.len() {
            return None;
        }
        if word(&bytes, at, 4) as u32 == relation {
            entries.push(bytes[at..at + size].to_vec());
        }
        at += size;
    }
    Some(entries)
}

/// The `n` bytes of `bytes` at `at` as a number.
fn word(bytes: &[u8], at: usize, n: usize) -> u64 {
    bytes[at..at + n].iter().rev().fold(0u64, |v, &b| v << 8 | u64::from(b))
}

/// The host's cores: of each, its efficiency class and its processors.
fn classed_cores() -> Result<Vec<(u8, u64)>, NoCores> {
    /// A `SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX` of a core with one group:
    /// relationship and size, flags, efficiency class, 20 reserved bytes,
    /// the group count at 30, the group's mask at 32 and its number at 40.
    const ENTRY: usize = 48;
    let mut found = Vec::new();
    for entry in described(CORE).ok_or(NoCores::NotTold)? {
        if entry.len() < ENTRY {
            return Err(NoCores::NotTold);
        }
        if word(&entry, 30, 2) != 1 || word(&entry, 40, 2) != 0 {
            return Err(NoCores::Groups);
        }
        found.push((entry[9], word(&entry, 32, 8)));
    }
    Ok(found)
}

/// The processors under the largest L3 cache(s), restricted to the fastest core class.
///
/// On symmetric multi-CCD CPUs, equally sized L3 domains would otherwise be
/// unioned and disable `fast` placement. Pick the lowest-numbered domain only
/// when it can provide all console processors; otherwise preserve the union.
fn largest_cache_mask(caches: &[(u64, u64)], fast: u64) -> u64 {
    let largest = caches
        .iter()
        .filter(|(_, mask)| *mask & fast != 0)
        .map(|(size, _)| *size)
        .max();
    let Some(largest) = largest else {
        return 0;
    };
    let mut masks: Vec<u64> = caches
        .iter()
        .filter(|(size, mask)| *size == largest && *mask & fast != 0)
        .map(|(_, mask)| *mask & fast)
        .collect();
    masks.sort_unstable();
    masks.dedup();
    masks.sort_unstable_by_key(|mask| mask.trailing_zeros());
    if masks.len() > 1
        && let Some(mask) = masks
            .iter()
            .copied()
            .find(|mask| mask.count_ones() >= CONSOLE_PROCESSORS as u32)
    {
        return mask;
    }
    masks.into_iter().fold(0, |all, mask| all | mask)
}

/// The host's better cores, as a mask of their processors: of its cores of
/// the fastest class, those under the largest third-level cache where cache
/// sizes differ, or one sufficiently large domain when equal-sized L3 caches
/// span multiple CCDs; otherwise all of that class. `None` where the host
/// does not describe its cores or has several processor groups.
fn better() -> Option<u64> {
    /// A cache's entry: its level at 8, its size at 12, its processors'
    /// mask at 40 and their group at 48.
    const ENTRY: usize = 56;
    let cores = classed_cores().ok()?;
    let fastest = cores.iter().map(|core| core.0).max()?;
    let fast = cores.iter().filter(|core| core.0 == fastest).fold(0, |all, core| all | core.1);
    // (size, the processors under it) of each third-level cache over them.
    let caches: Vec<(u64, u64)> = described(CACHE)
        .unwrap_or_default()
        .iter()
        .filter(|entry| entry.len() >= ENTRY && entry[8] == 3 && word(entry, 48, 2) == 0)
        .map(|entry| (word(entry, 12, 4), word(entry, 40, 8)))
        .filter(|cache| cache.1 & fast != 0)
        .collect();
    let under = largest_cache_mask(&caches, fast);
    Some(if under & fast != 0 { under & fast } else { fast })
}

/// What `LARP_CORES` asks for (the module's text).
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Fast,
    Smt,
    Title,
    Free,
}

/// The mode, read when first asked ([`start`]).
fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = match std::env::var("LARP_CORES")
            .ok()
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("smt") => Mode::Smt,
            Some("title") => Mode::Title,
            Some("free") => Mode::Free,
            Some("fast") | None => Mode::Fast,
            Some(other) => {
                tracing::warn!("thread placement: LARP_CORES={other} is none of fast, smt, title and free; fast is used");
                Mode::Fast
            }
        };
        if mode == Mode::Free {
            tracing::info!("thread placement: LARP_CORES=free; nothing is bound");
        }
        mode
    })
}

/// Reads the mode, solves the initial CPU-set topology (including single-CCD
/// single-CCD 3D V-Cache, `LARP_DPC_SHIELD`, and `LARP_CORES=smt`), and hooks host
/// frame and GPU submit threads. Called once, before any title code runs.
pub fn start() {
    let _ = bound_to();
    let dpc = dpc_shield_active();
    let smt = smt_active();
    if let Some(plan) = current_topology_plan(dpc, smt) {
        tracing::info!(
            plan = %plan.summary,
            "thread placement: topology solver initialized"
        );
    }
    larp_gpu::on_frame_thread(frame_thread);
    larp_gpu::on_submit_thread(submit_thread);
    #[cfg(feature = "diagnostics")]
    if bound_to().is_some() || dpc || smt {
        larp_gpu::on_report(report);
    }
}

/// The processors the title's threads and the layer's frame threads are
/// bound to (the module's text): in [`Mode::Fast`] the host's better cores
/// within the process's processors, where they are fewer than those;
/// otherwise none (CPU-set steering handles single-CCD V-Cache, `LARP_DPC_SHIELD`,
/// and `LARP_CORES=smt` without hard-clamping the process affinity mask).
fn bound_to() -> Option<usize> {
    static BOUND: OnceLock<Option<usize>> = OnceLock::new();
    *BOUND.get_or_init(|| if mode() == Mode::Fast { chosen() } else { None })
}

fn chosen() -> Option<usize> {
    let process = host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
    let get = host!("kernel32.dll", "GetProcessAffinityMask": extern "system" fn(*mut c_void, *mut usize, *mut usize) -> i32);
    let (mut allowed, mut system) = (0usize, 0usize);
    if get(process, &mut allowed, &mut system) == 0 {
        tracing::warn!("thread placement: the host would not say the process's processors; nothing is bound");
        return None;
    }
    let Some(better) = better() else {
        tracing::info!("thread placement: the host does not describe its cores in one group; nothing is bound");
        return None;
    };
    // (Inside what the process was started with.)
    let wanted = better & allowed as u64;
    if wanted == 0 || wanted == allowed as u64 {
        tracing::info!(
            processors = listed(allowed as u64),
            "thread placement: the host's cores are all alike to the process; nothing is bound"
        );
        return None;
    }
    tracing::info!(
        bound = listed(wanted),
        free = listed(allowed as u64),
        "thread placement: the title's threads and the layer's frame threads are bound to the host's better cores \
         as each starts; every other thread (pipeline compiles, the layer's writers, storage and XMA, the host \
         libraries' threads) runs on all of the process's processors"
    );
    Some(wanted as usize)
}

/// Whose a bound thread is.
#[derive(Clone, Copy)]
enum Side {
    Title,
    Layer,
}

/// Threads bound so far: the title's, the layer's frame threads; and binds
/// the host refused.
static BOUND_THREADS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Binds `thread` to [`bound_to`]'s processors, if any.
fn bind(thread: *mut c_void, side: Side) {
    let Some(mask) = bound_to() else { return };
    let set = host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize);
    if set(thread, mask) == 0 {
        if BOUND_THREADS[2].fetch_add(1, Relaxed) == 0 {
            tracing::warn!(
                error = %std::io::Error::last_os_error(),
                "thread placement: the host refused to bind a thread; it runs on all of the process's processors"
            );
        }
        return;
    }
    BOUND_THREADS[side as usize].fetch_add(1, Relaxed);
}

fn current_thread() -> *mut c_void {
    host!("kernel32.dll", "GetCurrentThread": extern "system" fn() -> *mut c_void)()
}

/// Binds the calling thread, one that runs title code, where the title's
/// threads run (the module's text). Called first by such a thread.
pub fn title_thread() {
    let me = current_thread();
    bind(me, Side::Title);
    if mode() != Mode::Free || dpc_shield_active() || smt_active() {
        mark_thread_role_full(me, Role::GuestOther, true);
    }
}

/// [`title_thread`] for a thread of the layer's that does a frame's work
/// (`larp_gpu::on_frame_thread`: `larp-relay`, `larp-land`, `larp-late-wait`).
fn frame_thread() {
    let me = current_thread();
    bind(me, Side::Layer);
    if mode() != Mode::Free || dpc_shield_active() || smt_active() {
        mark_thread_role_full(me, Role::HostFrameCritical, false);
    }
}

/// Registers the guest/host GPU submit & present thread (`larp_gpu::on_submit_thread`).
fn submit_thread() {
    if mode() != Mode::Free || dpc_shield_active() || smt_active() {
        mark_thread_role_full(current_thread(), Role::SubmitThread, false);
    }
}

/// The report's line, when threads were bound since the last one.
#[cfg(feature = "diagnostics")]
fn report() {
    static SAID: Mutex<[u64; 3]> = Mutex::new([0; 3]);
    let now: [u64; 3] = std::array::from_fn(|i| BOUND_THREADS[i].load(Relaxed));
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if *said == now {
        return;
    }
    *said = now;
    tracing::debug!(
        "thread placement: bound to the better cores so far: {} title threads, {} of the layer's frame threads; \
         {} binds refused",
        now[0],
        now[1],
        now[2]
    );
}

/// `CREATE_SUSPENDED`.
const CREATE_SUSPENDED: u32 = 4;

/// A title image's new thread, bound where the title's threads run (the
/// module's text) before it runs: created suspended, bound, then let go
/// unless the title asked for it suspended.
/// Opt-in `W6-POOL3-PRIO`: lowers the title's third worker pool (audio mixer,
/// title+0x6188D58: kind 6, 1 worker, priority 15) from TIME_CRITICAL (15) to
/// `LARP_W6_POOL3_PRIO` (1..=15, default 11) so it stops preempting the P15
/// present thread. Default OFF; activates when `W6-POOL3-PRIO=1` or
/// `LARP_W6_POOL3_PRIO` is set.
mod pool3 {
    pub(super) const CONFIG: usize = 0x6188D58;
    pub(super) const START: usize = 0x2215EA0;
    pub(super) const WORKER: usize = 0x221C1F0;
    pub(super) const POOL: usize = 0x71BFDC0;
    pub(super) const EXPECTED: [i32; 3] = [6, 1, 15];
    pub(super) const TIME_CRITICAL: i32 = 15;
    const IDLE: i32 = -15;
    const DEFAULT_LEVEL: i32 = 11;

    pub(super) fn is_worker(image: usize, start: usize, routine: usize, pool: usize) -> bool {
        start == image + START && routine == image + WORKER && pool == image + POOL
    }

    pub(super) fn level(value: Option<&str>) -> Result<i32, String> {
        match value.map(str::trim) {
            None | Some("") => Ok(DEFAULT_LEVEL),
            Some(text) => match text.parse::<i32>() {
                Ok(level) if (1..=15).contains(&level) => Ok(level),
                _ => Err(format!("LARP_W6_POOL3_PRIO={text} is not a priority level from 1 to 15")),
            },
        }
    }

    pub(super) fn class_base(class: u32) -> Option<i32> {
        match class {
            0x40 => Some(4),
            0x4000 => Some(6),
            0x20 => Some(8),
            0x8000 => Some(10),
            0x80 => Some(13),
            _ => None,
        }
    }

    pub(super) fn thread_priority(level: i32, base: i32) -> i32 {
        if level >= 15 {
            return TIME_CRITICAL;
        }
        let relative = level - base;
        if relative < -2 { IDLE } else { relative.min(2) }
    }

    pub(super) fn effective(priority: i32, base: i32) -> i32 {
        match priority {
            TIME_CRITICAL => 15,
            IDLE => 1,
            relative => base + relative,
        }
    }
}

static POOL3: std::sync::Mutex<Option<(u32, usize)>> = std::sync::Mutex::new(None);
static POOL3_LEVEL: OnceLock<Option<i32>> = OnceLock::new();

fn pool3_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let by_env = std::env::var("LARP_W6_POOL3_PRIO")
            .ok()
            .is_some_and(|v| !v.trim().is_empty() && !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
        let by_opt = std::env::var("LARP_W6_POOL3_PRIO_ON")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes"));
        by_env || by_opt
    })
}

fn pool3_level() -> Option<i32> {
    *POOL3_LEVEL.get_or_init(|| match pool3::level(std::env::var("LARP_W6_POOL3_PRIO").ok().as_deref()) {
        Ok(level) => Some(level),
        Err(why) => {
            tracing::warn!("thread placement: W6-POOL3-PRIO: {why}; the third pool's worker keeps its priority");
            None
        }
    })
}

fn note_pool3(thread: *mut c_void, start: *const c_void, parameter: *mut c_void) {
    let Some(image) = crate::runtime::main_image() else { return };
    if start as usize != image + pool3::START || parameter.is_null() {
        return;
    }
    // SAFETY: parameter points to the title's 2-word thread start pair at CreateThread.
    let (config, routine, argument) = unsafe {
        let config = std::ptr::read_unaligned((image + pool3::CONFIG) as *const [i32; 3]);
        let pair = parameter.cast::<usize>();
        (config, pair.read_unaligned(), pair.add(1).read_unaligned())
    };
    if config != pool3::EXPECTED || routine != image + pool3::WORKER || argument == 0 {
        return;
    }
    // SAFETY: argument is the title's pool worker context with pool pointer at +8.
    let pool = unsafe { ((argument + 8) as *const usize).read_unaligned() };
    if !pool3::is_worker(image, start as usize, routine, pool) {
        return;
    }
    const SYNCHRONIZE: u32 = 0x0010_0000;
    let id = thread_id_of(thread);
    let open = host!("kernel32.dll", "OpenThread": extern "system" fn(u32, i32, u32) -> *mut c_void);
    let watch = open(SYNCHRONIZE, 0, id);
    if id == 0 || watch.is_null() {
        return;
    }
    tracing::info!(thread = id, "thread placement: W6-POOL3-PRIO: third pool worker tracked");
    *POOL3.lock().unwrap_or_else(|e| e.into_inner()) = Some((id, watch as usize));
}

fn is_pool3(thread: *mut c_void) -> bool {
    let Some((id, watch)) = *POOL3.lock().unwrap_or_else(|e| e.into_inner()) else { return false };
    const WAIT_TIMEOUT: u32 = 0x102;
    thread_id_of(thread) == id
        && host!("kernel32.dll", "WaitForSingleObject": extern "system" fn(*mut c_void, u32) -> u32)(watch as *mut c_void, 0)
            == WAIT_TIMEOUT
}

pub extern "system" fn CreateThread(
    attributes: *const c_void,
    stack: usize,
    start: *const c_void,
    parameter: *mut c_void,
    flags: u32,
    id: *mut u32,
) -> *mut c_void {
    let create = host!("kernel32.dll", "CreateThread": extern "system" fn(*const c_void, usize, *const c_void, *mut c_void, u32, *mut u32) -> *mut c_void);
    if bound_to().is_none() {
        let thread = create(attributes, stack, start, parameter, flags, id);
        if pool3_enabled() && !thread.is_null() {
            note_pool3(thread, start, parameter);
        }
        return thread;
    }
    let thread = create(attributes, stack, start, parameter, flags | CREATE_SUSPENDED, id);
    if thread.is_null() {
        return thread;
    }
    if pool3_enabled() {
        note_pool3(thread, start, parameter);
    }
    bind(thread, Side::Title);
    if flags & CREATE_SUSPENDED == 0 {
        host!("kernel32.dll", "ResumeThread": extern "system" fn(*mut c_void) -> u32)(thread);
    }
    thread
}

/// A title image's mask for a thread: in [`Mode::Fast`] not passed on (the
/// module's text; the answer is the mask the thread is taken to have, the
/// better cores); in the other modes the host's call as it is.
pub extern "system" fn SetThreadAffinityMask(thread: *mut c_void, mask: usize) -> usize {
    static SAID: std::sync::Once = std::sync::Once::new();
    match bound_to() {
        Some(bound) => {
            SAID.call_once(|| {
                tracing::debug!(
                    asked = listed(mask as u64),
                    "thread placement: a title image places a thread with SetThreadAffinityMask; not passed on"
                )
            });
            bound
        }
        None => host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize)(thread, mask),
    }
}

fn host_cores() -> Result<[u64; CONSOLE_PROCESSORS], NoCores> {
    // (efficiency class, the core's processors)
    let found = classed_cores()?;
    // On a host with two kinds of core, the faster kind (the higher class).
    let fastest = found.iter().map(|core| core.0).max().ok_or(NoCores::NotTold)?;
    let mut masks: Vec<u64> = found.iter().filter(|core| core.0 == fastest && core.1 != 0).map(|core| core.1).collect();
    masks.sort_unstable_by_key(|mask| mask.trailing_zeros());
    if masks.len() < CONSOLE_PROCESSORS {
        return Err(NoCores::Few(masks.len()));
    }
    Ok(std::array::from_fn(|k| masks[k]))
}

/// The processors of `mask` as text: "8-12", "0-7, 13".
fn listed(mask: u64) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut n = 0;
    while n < 64 {
        if mask >> n & 1 == 0 {
            n += 1;
            continue;
        }
        let first = n;
        while n < 64 && mask >> n & 1 == 1 {
            n += 1;
        }
        out.push(if n - 1 == first { format!("{first}") } else { format!("{first}-{}", n - 1) });
    }
    out.join(", ")
}

/// What the layer does with a mask the title places a thread with, in
/// [`Mode::Title`].
enum Placed {
    /// A mask of console processors: these host processors.
    Host(u64),
    /// A mask of console processors on a host with no core for each: the
    /// thread is not placed.
    Dropped,
    /// Not console processors (no processor, or one past the console's:
    /// the title's mask of "all", which it makes from the host's own
    /// count): to the host as it is.
    AsItIs,
}

fn placed(mask: u64) -> Placed {
    if mask == 0 || mask >> CONSOLE_PROCESSORS != 0 {
        return Placed::AsItIs;
    }
    match cores() {
        Ok(cores) => Placed::Host(
            (0..CONSOLE_PROCESSORS).filter(|k| mask >> k & 1 == 1).fold(0, |host, k| host | cores[k]),
        ),
        Err(_) => Placed::Dropped,
    }
}

/// Says each mask of console processors the title places threads with once,
/// with what became of it.
fn said(mask: u64, host: Option<u64>, done: bool) {
    static SAID: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.contains(&mask) {
        return;
    }
    said.push(mask);
    match host {
        Some(host) => tracing::debug!(
            console = listed(mask),
            host = listed(host),
            accepted = done,
            "thread placement: the title places a thread on console processors; it runs on the host's"
        ),
        None => tracing::debug!(console = listed(mask), "thread placement: the title places a thread on console processors; not passed on"),
    }
}

/// The title's placement of a thread: not passed on, or translated from the
/// console's processors to the host's, by the mode (the module's text).
pub extern "system" fn SetThreadGroupAffinity(
    thread: *mut c_void,
    affinity: *const GroupAffinity,
    previous: *mut GroupAffinity,
) -> i32 {
    let set = host!("kernel32.dll", "SetThreadGroupAffinity": extern "system" fn(*mut c_void, *const GroupAffinity, *mut GroupAffinity) -> i32);
    if affinity.is_null() {
        return set(thread, affinity, previous);
    }
    // SAFETY: the title passes a `GROUP_AFFINITY`.
    let asked = unsafe { affinity.read_unaligned() };
    let all_console = (1usize << CONSOLE_PROCESSORS) - 1;
    if asked.mask == SUBRENDER_CONSOLE_MASK {
        mark_thread_role_full(thread, Role::SubrenderWorker, true);
    } else if asked.mask != 0 && ((asked.mask & !0xFF) == 0 || (asked.mask & all_console) == all_console) {
        mark_thread_role_full(thread, Role::GuestFastPool, true);
    } else if asked.mask != 0
        && (mode() != Mode::Free || dpc_shield_active() || smt_active() || prio_pyramid_active())
    {
        mark_thread_role_full(thread, Role::GuestOther, true);
    }
    let placed = if mode() == Mode::Title { placed(asked.mask as u64) } else { Placed::Dropped };
    match placed {
        Placed::AsItIs => set(thread, affinity, previous),
        Placed::Host(mask) => {
            // (The group as the title has it: it reads the thread's own
            // first, and the cores are all of group 0.)
            let host = GroupAffinity { mask: mask as usize, ..asked };
            let done = set(thread, &host, previous);
            said(asked.mask as u64, Some(mask), done != 0);
            done
        }
        Placed::Dropped => {
            said(asked.mask as u64, None, true);
            if previous.is_null() {
                return 1;
            }
            // What the thread has, as the call would have told it.
            let get = host!("kernel32.dll", "GetThreadGroupAffinity": extern "system" fn(*mut c_void, *mut GroupAffinity) -> i32);
            get(thread, previous)
        }
    }
}

const THREAD_PRIORITY_BELOW_NORMAL: i32 = -1;
const THREAD_PRIORITY_NORMAL: i32 = 0;
const THREAD_PRIORITY_ABOVE_NORMAL: i32 = 1;
const THREAD_PRIORITY_HIGHEST: i32 = 2;
const THREAD_PRIORITY_TIME_CRITICAL: i32 = 15;
const THREAD_PRIORITY_ERROR_RETURN: i32 = 0x7FFF_FFFF;
const DUPLICATE_SAME_ACCESS: u32 = 2;
/// Console processor mask 8..=12 (`0x1F00`), passed by `frame_run_render_phases`
/// when creating each subrender recording worker (`0x1443C3977`).
const SUBRENDER_CONSOLE_MASK: usize = 0x1F00;
const MAX_MANAGED_THREADS: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    GuestOther,
    GuestFastPool,
    RenderCoordinator,
    SubrenderWorker,
    SubmitThread,
    HostFrameCritical,
    /// Real-time host audio threads (`larp XMA`, `larp-opus`, `larp-apu`,
    /// `larp apu decode`, `larp-dsp-ahead`). Never demoted or EcoQoS'd under
    /// `LARP_PRIO_PYRAMID` / `LARP_ECOQOS` so they keep their own
    /// `ABOVE_NORMAL` / `NORMAL` / MMCSS protection (#1970).
    HostAudio,
    HostBackground,
}

impl Role {
    #[inline]
    fn rank(self) -> u8 {
        match self {
            Self::GuestOther => 0,
            Self::HostBackground => 1,
            Self::HostAudio => 2,
            Self::GuestFastPool => 3,
            Self::SubrenderWorker => 4,
            Self::HostFrameCritical => 5,
            Self::SubmitThread => 6,
            Self::RenderCoordinator => 7,
        }
    }
}

struct ManagedThread {
    tid: u32,
    handle: usize,
    role: Role,
    guest_prio: i32,
    touch_prio: bool,
    /// True for `larp-pipelines-<N>` workers that self-manage priority and
    /// EcoQoS around `boost_maker` in `larp_gpu::pipeline::make`.
    self_managed_prio: bool,
}

#[derive(Default)]
struct PrioState {
    entries: Vec<ManagedThread>,
    inspected_host_tids: Vec<u32>,
    host_boot_discovered: bool,
    logged_activation: bool,
    last_logged_pyramid: Option<(usize, usize, usize, usize, usize, usize)>,
    last_logged_placement: Option<(bool, bool, bool)>,
}

static PRIO_STATE: Mutex<PrioState> = Mutex::new(PrioState {
    entries: Vec::new(),
    inspected_host_tids: Vec::new(),
    host_boot_discovered: false,
    logged_activation: false,
    last_logged_pyramid: None,
    last_logged_placement: None,
});
static PRIO_APPLIED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static PRIO_DIRTY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Bounded boot frame counter for late-spawned host thread discovery (`120, 300, 600`).
static PRIO_RESCAN_FRAMES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
#[cfg(test)]
static HOST_DISCOVERY_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Bit 0 = initialized, Bit 1 = `dpc_shield`, Bit 2 = `smt_split`.
static PLACEMENT_APPLIED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
static PLACEMENT_DIRTY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static NEXT_IDEAL_SLOT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
#[cfg(test)]
static TEST_PRIO_OVERRIDE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
#[cfg(test)]
static TEST_PYRAMID_OVERRIDE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
#[cfg(test)]
static TEST_ECOQOS_OVERRIDE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[inline]
fn prio_active() -> bool {
    #[cfg(test)]
    match TEST_PRIO_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    larp_core::opts::subrender_prio_enabled()
}

#[inline]
fn prio_mode_active() -> PrioMode {
    #[cfg(test)]
    match TEST_PYRAMID_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => return PrioMode::Legacy,
        2 => return PrioMode::Pyramid,
        3 => return PrioMode::BgTame,
        _ => {}
    }
    larp_core::opts::prio_mode()
}

#[inline]
fn prio_pyramid_active() -> bool {
    prio_mode_active() == PrioMode::Pyramid
}

#[inline]
fn host_prio_managed() -> bool {
    prio_mode_active() != PrioMode::Legacy
}

#[inline]
fn ecoqos_active() -> bool {
    #[cfg(test)]
    match TEST_ECOQOS_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    larp_core::opts::ecoqos_enabled()
}

#[inline]
fn dpc_shield_active() -> bool {
    #[cfg(test)]
    if TEST_PRIO_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed) != 0 {
        return false;
    }
    larp_core::opts::LiveCpuOpts::dpc_shield()
}

#[inline]
fn smt_active() -> bool {
    #[cfg(test)]
    if TEST_PRIO_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed) != 0 {
        return false;
    }
    larp_core::opts::LiveCpuOpts::cores_smt()
}

#[inline]
fn placement_active() -> bool {
    larp_core::opts::LiveCpuOpts::placement()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Steering {
    place: bool,
    dpc: bool,
    smt: bool,
}

impl Steering {
    fn now() -> Self {
        Self::of(placement_active(), dpc_shield_active(), smt_active())
    }

    fn of(place: bool, dpc: bool, smt: bool) -> Self {
        Self { place, dpc: place && dpc, smt: place && smt }
    }

    fn pack(self) -> u8 {
        1 | (u8::from(self.dpc) << 1) | (u8::from(self.smt) << 2) | (u8::from(!self.place) << 3)
    }
}

#[cfg(test)]
pub fn set_test_subrender_prio_override(on: Option<bool>) {
    let val = match on {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    };
    TEST_PRIO_OVERRIDE.store(val, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(test)]
fn set_test_pyramid_override(on: Option<bool>) {
    set_test_prio_mode_override(on.map(|on| if on { PrioMode::Pyramid } else { PrioMode::Legacy }));
}

#[cfg(test)]
fn set_test_prio_mode_override(mode: Option<PrioMode>) {
    let val = match mode {
        None => 0,
        Some(PrioMode::Legacy) => 1,
        Some(PrioMode::Pyramid) => 2,
        Some(PrioMode::BgTame) => 3,
    };
    TEST_PYRAMID_OVERRIDE.store(val, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(test)]
fn set_test_ecoqos_override(on: Option<bool>) {
    let val = match on {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    };
    TEST_ECOQOS_OVERRIDE.store(val, std::sync::atomic::Ordering::SeqCst);
}

/// Computes the host Win32 thread priority for a managed thread.
///
/// When `pyramid == false`, preserves legacy `W5-SUBRENDER-PRIO` mapping.
/// When `pyramid == true` (`LARP_PRIO_PYRAMID=1` / `LARP_W10_CPU_SPIKE_FIX=1`),
/// enforces the strict un-inverted 4-tier priority pyramid:
/// - `SubmitThread | HostFrameCritical | RenderCoordinator` -> `THREAD_PRIORITY_HIGHEST` (`P10`)
/// - `SubrenderWorker` -> `THREAD_PRIORITY_ABOVE_NORMAL` (`P9`)
/// - `GuestFastPool | GuestOther` -> `THREAD_PRIORITY_NORMAL` (`P8`, capped from `P9/P10`)
/// - `HostAudio` -> untouched (`guest_prio`, never demoted or EcoQoS'd)
/// - `HostBackground` -> `THREAD_PRIORITY_BELOW_NORMAL` (`P7`, preserving `< BELOW_NORMAL` and `>= TIME_CRITICAL`)
#[cfg(test)]
#[inline]
fn effective_priority_for(role: Role, guest_prio: i32, active: bool, pyramid: bool) -> i32 {
    let mode = if pyramid { PrioMode::Pyramid } else { PrioMode::Legacy };
    effective_priority_in(role, guest_prio, active, mode)
}

#[inline]
fn effective_priority_in(role: Role, guest_prio: i32, active: bool, mode: PrioMode) -> i32 {
    if !active {
        return guest_prio;
    }
    match (mode, role) {
        (PrioMode::Legacy, Role::SubmitThread | Role::HostFrameCritical | Role::HostBackground) | (_, Role::HostAudio) => {
            guest_prio
        }
        (PrioMode::Pyramid, Role::SubrenderWorker) => {
            if guest_prio <= THREAD_PRIORITY_HIGHEST {
                THREAD_PRIORITY_ABOVE_NORMAL
            } else {
                guest_prio
            }
        }
        (PrioMode::Pyramid, Role::GuestFastPool | Role::GuestOther) => {
            if guest_prio == THREAD_PRIORITY_HIGHEST || guest_prio == THREAD_PRIORITY_ABOVE_NORMAL {
                THREAD_PRIORITY_NORMAL
            } else {
                guest_prio
            }
        }
        (_, Role::SubmitThread | Role::HostFrameCritical | Role::RenderCoordinator | Role::SubrenderWorker) => {
            if guest_prio < THREAD_PRIORITY_HIGHEST {
                THREAD_PRIORITY_HIGHEST
            } else {
                guest_prio
            }
        }
        (_, Role::GuestFastPool | Role::GuestOther) => {
            if guest_prio == THREAD_PRIORITY_HIGHEST {
                THREAD_PRIORITY_ABOVE_NORMAL
            } else {
                guest_prio
            }
        }
        (_, Role::HostBackground) => {
            if guest_prio > THREAD_PRIORITY_BELOW_NORMAL && guest_prio < THREAD_PRIORITY_TIME_CRITICAL {
                THREAD_PRIORITY_BELOW_NORMAL
            } else {
                guest_prio
            }
        }
    }
}

/// Whether `placement.rs` should apply Windows 11 EcoQoS to a managed thread.
/// Audio threads (`Role::HostAudio`) and self-managed `larp-pipelines-<N>` workers
/// are never EcoQoS'd by `placement.rs`.
#[inline]
fn should_apply_ecoqos(role: Role, ecoqos: bool, self_managed_prio: bool) -> bool {
    ecoqos && role == Role::HostBackground && !self_managed_prio
}

/// Computes the host Win32 thread priority for a managed thread under the active mode.
#[inline]
fn effective_priority(role: Role, guest_prio: i32, active: bool) -> i32 {
    effective_priority_in(role, guest_prio, active, prio_mode_active())
}

struct HostTopologyInfo {
    nodes: Vec<topology::CpuSetNode>,
    allowed: u64,
    has_cpuset_ids: bool,
}

#[cfg(test)]
static TEST_TOPOLOGY: OnceLock<HostTopologyInfo> = OnceLock::new();

fn host_topology() -> Option<&'static HostTopologyInfo> {
    #[cfg(test)]
    if let Some(topo) = TEST_TOPOLOGY.get() {
        return Some(topo);
    }
    static TOPO: OnceLock<Option<HostTopologyInfo>> = OnceLock::new();
    TOPO.get_or_init(query_host_topology).as_ref()
}

fn query_host_topology() -> Option<HostTopologyInfo> {
    use windows_sys::Win32::System::SystemInformation::{
        CpuSetInformation, GetSystemCpuSetInformation, SYSTEM_CPU_SET_INFORMATION,
    };
    let process = host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
    let get_aff = host!("kernel32.dll", "GetProcessAffinityMask": extern "system" fn(*mut c_void, *mut usize, *mut usize) -> i32);
    let (mut allowed_usize, mut system_usize) = (0usize, 0usize);
    let allowed = if get_aff(process, &mut allowed_usize, &mut system_usize) != 0 && allowed_usize != 0 {
        allowed_usize as u64
    } else {
        u64::MAX
    };

    const CACHE_ENTRY: usize = 56;
    let caches: Vec<(u64, u64)> = described(CACHE)
        .unwrap_or_default()
        .iter()
        .filter(|entry| entry.len() >= CACHE_ENTRY && entry[8] == 3 && word(entry, 48, 2) == 0)
        .map(|entry| (word(entry, 12, 4), word(entry, 40, 8)))
        .collect();
    let l3_for_lp = |lp: u8| -> u64 {
        if lp >= 64 {
            return 0;
        }
        let bit = 1u64 << lp;
        caches
            .iter()
            .filter(|&&(_, m)| (m & bit) != 0)
            .map(|&(sz, _)| sz)
            .max()
            .unwrap_or(0)
    };

    let mut bytes = 0u32;
    // SAFETY: standard two-call size query for `GetSystemCpuSetInformation`.
    unsafe {
        GetSystemCpuSetInformation(std::ptr::null_mut(), 0, &mut bytes, std::ptr::null_mut(), 0);
    }
    let mut nodes = Vec::new();
    if bytes > 0 {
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
        if ok != 0 {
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
                    nodes.push(topology::CpuSetNode {
                        id: cs.Id,
                        group: cs.Group,
                        lp: cs.LogicalProcessorIndex,
                        core_index: cs.CoreIndex,
                        llc_index: cs.LastLevelCacheIndex,
                        efficiency_class: cs.EfficiencyClass,
                        l3_bytes: if cs.Group == 0 {
                            l3_for_lp(cs.LogicalProcessorIndex)
                        } else {
                            0
                        },
                    });
                }
                offset += size;
            }
        }
    }

    let mut has_cpuset_ids = nodes.iter().any(|n| n.id != 0);
    if nodes.is_empty()
        && let Ok(cores) = classed_cores()
    {
        has_cpuset_ids = false;
        for (core_idx, (eff, mask)) in cores.into_iter().enumerate() {
            let llc_idx = caches
                .iter()
                .position(|&(_, cm)| (cm & mask) != 0)
                .unwrap_or(0) as u8;
            for lp in 0u8..64 {
                if ((mask >> lp) & 1) == 1 {
                    nodes.push(topology::CpuSetNode {
                        id: 0,
                        group: 0,
                        lp,
                        core_index: core_idx as u8,
                        llc_index: llc_idx,
                        efficiency_class: eff,
                        l3_bytes: l3_for_lp(lp),
                    });
                }
            }
        }
    }

    if nodes.is_empty() {
        return None;
    }
    Some(HostTopologyInfo {
        nodes,
        allowed,
        has_cpuset_ids,
    })
}

fn current_topology_plan(dpc_shield: bool, smt_split: bool) -> Option<topology::TopologyPlan> {
    let topo = host_topology()?;
    topology::solve_topology(&topo.nodes, topo.allowed, CONSOLE_PROCESSORS, dpc_shield, smt_split)
}

fn select_cpu_sets(entry: &ManagedThread, ids: &[u32]) -> bool {
    #[cfg(test)]
    CPU_SET_CALLS.lock().unwrap_or_else(|e| e.into_inner()).push((entry.tid, ids.to_vec()));
    let set_sets = host!("kernel32.dll", "SetThreadSelectedCpuSets": extern "system" fn(*mut c_void, *const u32, u32) -> i32);
    let ptr = if ids.is_empty() { std::ptr::null() } else { ids.as_ptr() };
    set_sets(entry.handle as *mut c_void, ptr, ids.len() as u32) != 0
}

#[cfg(test)]
static CPU_SET_CALLS: Mutex<Vec<(u32, Vec<u32>)>> = Mutex::new(Vec::new());

fn apply_entry_cpu_sets(
    entry: &ManagedThread,
    topo: &HostTopologyInfo,
    plan: &topology::TopologyPlan,
    steering: Steering,
) {
    if !topo.has_cpuset_ids {
        return;
    }
    let Steering { place: want_place, dpc: want_dpc, smt: want_smt } = steering;
    let handle = entry.handle as *mut c_void;
    let set_aff = host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize);
    let set_ideal = host!("kernel32.dll", "SetThreadIdealProcessor": extern "system" fn(*mut c_void, u32) -> u32);

    if mode() == Mode::Free && !want_dpc && !want_smt {
        let _ = select_cpu_sets(entry, &[]);
        return;
    }

    // When `CORES=smt` is active, lift any narrower `Mode::Fast` hard affinity
    // mask to `topo.allowed` so sibling/lower CPU sets across CCDs/E-cores apply;
    // when `CORES=smt` turns off, restore `bound_to()` if `Mode::Fast` uses one.
    if !matches!(entry.role, Role::HostBackground | Role::HostAudio) {
        if want_smt && topo.allowed != 0 {
            let _ = set_aff(handle, topo.allowed as usize);
        } else if !want_smt
            && let Some(bound) = bound_to()
        {
            let _ = set_aff(handle, bound);
        }
    }

    let (ids, use_ideal): (&[u32], bool) = if want_smt && plan.smt_split_applied {
        match entry.role {
            Role::RenderCoordinator
            | Role::SubmitThread
            | Role::HostFrameCritical
            | Role::SubrenderWorker
            | Role::GuestFastPool => (&plan.critical_cpu_sets, true),
            Role::GuestOther | Role::HostBackground | Role::HostAudio => (&plan.background_cpu_sets, false),
        }
    } else if want_dpc && plan.dpc_shield_applied {
        match entry.role {
            Role::RenderCoordinator | Role::SubmitThread | Role::HostFrameCritical => {
                (&plan.critical_cpu_sets, true)
            }
            Role::SubrenderWorker | Role::GuestFastPool | Role::GuestOther => {
                (&plan.guest_general_cpu_sets, false)
            }
            Role::HostBackground | Role::HostAudio => (&[], false),
        }
    } else if want_place && mode() == Mode::Fast {
        match entry.role {
            Role::RenderCoordinator | Role::SubmitThread | Role::HostFrameCritical => {
                (&plan.critical_cpu_sets, false)
            }
            Role::SubrenderWorker | Role::GuestFastPool | Role::GuestOther => {
                (&plan.guest_general_cpu_sets, false)
            }
            Role::HostBackground | Role::HostAudio => (&[], false),
        }
    } else {
        (&[], false)
    };

    let ok = select_cpu_sets(entry, ids);
    if ok && use_ideal && !plan.critical_ideal_lps.is_empty() {
        let slot = NEXT_IDEAL_SLOT.fetch_add(1, Relaxed) as usize % plan.critical_ideal_lps.len();
        let _ = set_ideal(handle, u32::from(plan.critical_ideal_lps[slot]));
    }
    if ok {
        if want_dpc
            && plan.dpc_shield_applied
            && matches!(
                entry.role,
                Role::RenderCoordinator | Role::SubmitThread | Role::HostFrameCritical
            )
        {
            larp_core::engage::add(larp_core::engage::Engage::DpcShieldApplied);
        }
        if want_smt && plan.smt_split_applied && !ids.is_empty() {
            match entry.role {
                Role::RenderCoordinator
                | Role::SubmitThread
                | Role::HostFrameCritical
                | Role::SubrenderWorker
                | Role::GuestFastPool => {
                    larp_core::engage::add(larp_core::engage::Engage::CoresSmtCriticalPlaced);
                }
                Role::GuestOther | Role::HostBackground | Role::HostAudio => {
                    larp_core::engage::add(larp_core::engage::Engage::CoresSmtBgPlaced);
                }
            }
        }
    }
}

/// True for the boostable `larp-pipelines-<N>` worker pool (`larp_gpu::pipeline::make`).
/// Those threads self-manage priority (`BELOW_NORMAL` unboosted, `NORMAL` during
/// `boost_maker`/`boost_on_pop`/`raise_in_hold`) and toggle EcoQoS themselves, so
/// `placement.rs` skips priority/EcoQoS overrides on them to avoid clobbering boosts.
fn is_self_managed_pipeline_worker(name: &str) -> bool {
    name.strip_prefix("larp-pipelines-")
        .is_some_and(|rest| rest.bytes().next().is_some_and(|b| b.is_ascii_digit()))
}

fn classify_host_thread_name_for(name: &str, pyramid_or_ecoqos: bool) -> Option<Role> {
    if name.starts_with("D3D Background Thread ") {
        return None;
    }
    // Preserve strict 9b05bec OFF parity: `larp-d3dbg-pin` was excluded from
    // legacy DPC/SMT placement and only classifies as background when pyramid/EcoQoS is ON.
    if name.starts_with("larp-d3dbg") {
        return pyramid_or_ecoqos.then_some(Role::HostBackground);
    }
    if name.starts_with("larp-relay")
        || name.starts_with("larp-land")
        || name.starts_with("larp-late-wait")
        || name.starts_with("larp-value-wait")
        || name.starts_with("larp-textures")
        || name.starts_with("larp-wide-")
        || name.starts_with("larp-card-clock-graphics")
        || name.starts_with("larp-swapchain")
        || name.starts_with("larp-submit")
    {
        return Some(Role::HostFrameCritical);
    }
    if name.starts_with("larp XMA")
        || name.starts_with("larp-opus")
        || name.starts_with("larp-apu")
        || name.starts_with("larp apu decode")
        || name.starts_with("larp-dsp-ahead")
    {
        return Some(Role::HostAudio);
    }
    if name.starts_with("larp-pipelines")
        || name.starts_with("dstorage")
        || name.starts_with("larp-detile")
        || name.starts_with("larp-reaper")
        || name.starts_with("larp-bufahead")
        || name.starts_with("larp dxcache")
    {
        return Some(Role::HostBackground);
    }
    None
}

fn open_host_thread(tid: u32) -> *mut c_void {
    use windows_sys::Win32::System::Threading::{
        OpenThread, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SET_INFORMATION, THREAD_SYNCHRONIZE,
    };
    // SAFETY: opens a thread belonging to our own process.
    unsafe {
        OpenThread(
            THREAD_SET_INFORMATION | THREAD_QUERY_LIMITED_INFORMATION | THREAD_SYNCHRONIZE,
            0,
            tid,
        )
    }
}

fn discover_host_named_threads(state: &mut PrioState, pyramid_or_ecoqos: bool) {
    #[cfg(test)]
    HOST_DISCOVERY_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetThreadDescription};

    // SAFETY: queries our own process ID and takes a local thread table snapshot.
    let pid = unsafe { GetCurrentProcessId() };
    // SAFETY: closed immediately after scanning our PID's TIDs.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snap == INVALID_HANDLE_VALUE || snap.is_null() {
        return;
    }
    let mut live_tids = Vec::new();
    let mut te = THREADENTRY32 {
        dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
        cntUsage: 0,
        th32ThreadID: 0,
        th32OwnerProcessID: 0,
        tpBasePri: 0,
        tpDeltaPri: 0,
        dwFlags: 0,
    };
    // SAFETY: `te.dwSize` initialized; `snap` is a valid ToolHelp handle.
    let mut ok = unsafe { Thread32First(snap, &mut te) };
    while ok != 0 {
        if te.th32OwnerProcessID == pid {
            live_tids.push(te.th32ThreadID);
        }
        te.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        ok = unsafe { Thread32Next(snap, &mut te) };
    }
    // SAFETY: closes snapshot handle.
    unsafe {
        CloseHandle(snap);
    }

    state.inspected_host_tids.retain(|t| live_tids.contains(t));
    for tid in live_tids {
        if state.inspected_host_tids.contains(&tid) || state.entries.iter().any(|e| e.tid == tid) {
            continue;
        }
        let h = open_host_thread(tid);
        if h.is_null() {
            continue;
        }
        let mut ptr: *mut u16 = std::ptr::null_mut();
        // SAFETY: `h` has `THREAD_QUERY_LIMITED_INFORMATION`.
        let hr = unsafe { GetThreadDescription(h, &mut ptr) };
        let mut matched_role = None;
        let mut self_managed_prio = false;
        if hr >= 0 && !ptr.is_null() {
            // SAFETY: `ptr` is NUL-terminated UTF-16 allocated via `LocalAlloc`.
            let name = unsafe {
                let mut len = 0usize;
                while *ptr.add(len) != 0 {
                    len += 1;
                }
                let text = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
                LocalFree(ptr.cast());
                text
            };
            if !name.is_empty() {
                state.inspected_host_tids.push(tid);
                matched_role = classify_host_thread_name_for(&name, pyramid_or_ecoqos);
                self_managed_prio = is_self_managed_pipeline_worker(&name);
            }
        }
        if let Some(role) = matched_role
            && state.entries.len() < MAX_MANAGED_THREADS
        {
            let cur = host_get_priority(h);
            let base_prio = if cur == THREAD_PRIORITY_ERROR_RETURN {
                THREAD_PRIORITY_NORMAL
            } else {
                cur
            };
            state.entries.push(ManagedThread {
                tid,
                handle: h as usize,
                role,
                guest_prio: base_prio,
                touch_prio: false,
                self_managed_prio,
            });
        } else {
            // SAFETY: closes non-enrolled handle.
            unsafe {
                CloseHandle(h);
            }
        }
    }
}

fn host_set_priority(thread: *mut c_void, priority: i32) -> i32 {
    host!("kernel32.dll", "SetThreadPriority": extern "system" fn(*mut c_void, i32) -> i32)(thread, priority)
}

fn host_get_priority(thread: *mut c_void) -> i32 {
    host!("kernel32.dll", "GetThreadPriority": extern "system" fn(*mut c_void) -> i32)(thread)
}

fn thread_id_of(thread: *mut c_void) -> u32 {
    host!("kernel32.dll", "GetThreadId": extern "system" fn(*mut c_void) -> u32)(thread)
}

fn dup_thread_handle(thread: *mut c_void) -> Option<usize> {
    let proc = host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
    let dup_fn = host!(
        "kernel32.dll",
        "DuplicateHandle": extern "system" fn(*mut c_void, *mut c_void, *mut c_void, *mut *mut c_void, u32, i32, u32) -> i32
    );
    let mut out: *mut c_void = std::ptr::null_mut();
    if dup_fn(proc, thread, proc, &mut out, 0, 0, DUPLICATE_SAME_ACCESS) != 0 && !out.is_null() {
        Some(out as usize)
    } else {
        None
    }
}

const WAIT_TIMEOUT_STATUS: u32 = 0x0000_0102;

fn is_thread_handle_alive(handle: usize) -> bool {
    let wait = host!("kernel32.dll", "WaitForSingleObject": extern "system" fn(*mut c_void, u32) -> u32);
    wait(handle as *mut c_void, 0) == WAIT_TIMEOUT_STATUS
}

fn close_thread_handle(handle: usize) {
    let close = host!("kernel32.dll", "CloseHandle": extern "system" fn(*mut c_void) -> i32);
    let _ = close(handle as *mut c_void);
}

fn prune_exited_threads(entries: &mut Vec<ManagedThread>) {
    entries.retain(|entry| {
        if is_thread_handle_alive(entry.handle) {
            true
        } else {
            close_thread_handle(entry.handle);
            false
        }
    });
}

fn find_live_entry_mut(entries: &mut Vec<ManagedThread>, tid: u32) -> Option<&mut ManagedThread> {
    if let Some(pos) = entries.iter().position(|e| e.tid == tid) {
        if is_thread_handle_alive(entries[pos].handle) {
            return Some(&mut entries[pos]);
        }
        let stale = entries.swap_remove(pos);
        close_thread_handle(stale.handle);
    }
    None
}

fn mark_thread_role_full(thread: *mut c_void, role: Role, touch_prio: bool) {
    let prio_on = prio_active();
    if !prio_on && !dpc_shield_active() && !smt_active() && mode() == Mode::Free {
        return;
    }
    let tid = thread_id_of(thread);
    if tid == 0 {
        return;
    }
    let mut state = PRIO_STATE.lock().unwrap_or_else(|e| e.into_inner());
    let steering = Steering::now();
    let idx = if let Some(pos) = state.entries.iter().position(|e| e.tid == tid) {
        if is_thread_handle_alive(state.entries[pos].handle) {
            if role.rank() >= state.entries[pos].role.rank() {
                state.entries[pos].role = role;
            }
            if touch_prio {
                state.entries[pos].touch_prio = true;
            }
            Some(pos)
        } else {
            let stale = state.entries.swap_remove(pos);
            close_thread_handle(stale.handle);
            None
        }
    } else {
        None
    };

    let entry_idx = if let Some(pos) = idx {
        Some(pos)
    } else {
        if state.entries.len() >= MAX_MANAGED_THREADS {
            prune_exited_threads(&mut state.entries);
        }
        if state.entries.len() < MAX_MANAGED_THREADS
            && let Some(dup) = dup_thread_handle(thread)
        {
            let cur = host_get_priority(thread);
            let guest_prio = if cur == THREAD_PRIORITY_ERROR_RETURN {
                THREAD_PRIORITY_NORMAL
            } else {
                cur
            };
            state.entries.push(ManagedThread {
                tid,
                handle: dup,
                role,
                guest_prio,
                touch_prio,
                self_managed_prio: false,
            });
            Some(state.entries.len() - 1)
        } else {
            None
        }
    };

    if let Some(pos) = entry_idx {
        let entry = &state.entries[pos];
        if prio_on && entry.touch_prio {
            let prio = effective_priority(entry.role, entry.guest_prio, true);
            let _ = host_set_priority(entry.handle as *mut c_void, prio);
            if matches!(entry.role, Role::SubrenderWorker | Role::RenderCoordinator) {
                PRIO_DIRTY.store(true, std::sync::atomic::Ordering::Release);
            }
        }
        if steering.place {
            if let Some(topo) = host_topology()
                && let Some(plan) = topology::solve_topology(
                    &topo.nodes,
                    topo.allowed,
                    CONSOLE_PROCESSORS,
                    steering.dpc,
                    steering.smt,
                )
            {
                apply_entry_cpu_sets(entry, topo, &plan, steering);
            }
            PLACEMENT_DIRTY.store(true, std::sync::atomic::Ordering::Release);
        }
    }
}

/// Syncs managed thread priorities and live CPU-Set placement (`LARP_DPC_SHIELD`,
/// `LARP_CORES=smt` / `LARP_LIVE_OPT_FILE`) when state or membership changes.
/// Steady-state cost: two relaxed atomic loads (`< 2 ns`).
pub fn sync_subrender_priorities() {
    let want_prio = prio_active();
    let managed = host_prio_managed();
    let ecoqos = ecoqos_active();
    let steering = Steering::now();
    let prio_transition = want_prio != PRIO_APPLIED.load(std::sync::atomic::Ordering::Relaxed);
    let prio_dirty = PRIO_DIRTY.load(std::sync::atomic::Ordering::Relaxed);
    let mut want_host_rescan = false;
    if want_prio && (managed || ecoqos) {
        let seen = PRIO_RESCAN_FRAMES.load(std::sync::atomic::Ordering::Relaxed);
        if seen <= 600 {
            let frame = PRIO_RESCAN_FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if matches!(frame, 120 | 300 | 600) {
                want_host_rescan = true;
            }
        }
    }
    let prio_changed = prio_transition || prio_dirty || want_host_rescan;
    let place_pack = steering.pack();
    let applied_pack = PLACEMENT_APPLIED.load(std::sync::atomic::Ordering::Relaxed);
    let place_changed = if applied_pack == 0 {
        steering.place || steering.dpc || steering.smt || PLACEMENT_DIRTY.load(std::sync::atomic::Ordering::Relaxed)
    } else {
        place_pack != applied_pack || PLACEMENT_DIRTY.load(std::sync::atomic::Ordering::Relaxed)
    };
    if !prio_changed && !place_changed {
        return;
    }
    sync_priorities_and_placement_slow(prio_changed, want_host_rescan, place_changed);
}

/// Called exclusively from `subrender::run_phases` (`frame_run_render_phases`) on the
/// title render coordinator thread (`N3`).
pub fn on_render_thread_frame() {
    static RENDER_SEEN: std::sync::Once = std::sync::Once::new();
    RENDER_SEEN.call_once(|| {
        mark_thread_role_full(current_thread(), Role::RenderCoordinator, true);
    });
    sync_subrender_priorities();
}

#[cold]
fn sync_priorities_and_placement_slow(do_prio: bool, do_host_rescan: bool, do_place: bool) {
    let mut state = PRIO_STATE.lock().unwrap_or_else(|e| e.into_inner());
    let want_prio = prio_active();
    let steering = Steering::now();
    prune_exited_threads(&mut state.entries);

    if do_prio {
        PRIO_DIRTY.store(false, std::sync::atomic::Ordering::Relaxed);
        let mode = prio_mode_active();
        let managed = mode != PrioMode::Legacy;
        let ecoqos = ecoqos_active();
        if want_prio && (managed || ecoqos) {
            // Run ToolHelp discovery ONLY on the initial pyramid boot pass and
            // explicit boot rescan frames (120/300/600), never on PRIO_DIRTY passes.
            if !state.host_boot_discovered || do_host_rescan {
                discover_host_named_threads(&mut state, true);
                state.host_boot_discovered = true;
            }
        } else {
            state.host_boot_discovered = false;
            if !want_prio {
                PRIO_RESCAN_FRAMES.store(0, std::sync::atomic::Ordering::Relaxed);
            }
        }
        let (
            mut subrender_n,
            mut render_n,
            mut submit_n,
            mut host_crit_n,
            mut host_bg_n,
            mut job_n,
            mut ecoqos_ok_n,
            mut ecoqos_attempted_n,
        ) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
        for entry in &state.entries {
            if entry.role == Role::HostAudio || entry.self_managed_prio {
                // Audio threads (`Role::HostAudio`) keep their own ABOVE_NORMAL/MMCSS
                // protection (#1970); `larp-pipelines-<N>` workers self-manage priority
                // and EcoQoS around `boost_maker` in `larp_gpu::pipeline::make`.
                continue;
            }
            let is_host_role = matches!(
                entry.role,
                Role::SubmitThread | Role::HostFrameCritical | Role::HostBackground
            );
            if !entry.touch_prio && !(is_host_role && (managed || ecoqos)) {
                continue;
            }
            if entry.touch_prio || (is_host_role && managed) {
                let eff = effective_priority_in(entry.role, entry.guest_prio, want_prio, mode);
                let _ = host_set_priority(entry.handle as *mut c_void, eff);
                if eff != entry.guest_prio {
                    larp_core::engage::add(larp_core::engage::Engage::SubrenderPrioAdjusted);
                }
            }
            if should_apply_ecoqos(entry.role, ecoqos, entry.self_managed_prio) {
                ecoqos_attempted_n += 1;
                // SAFETY: `entry.handle` is a live thread handle with `THREAD_SET_INFORMATION`.
                if unsafe { larp_core::opts::apply_thread_ecoqos(entry.handle as *mut c_void, want_prio) } {
                    ecoqos_ok_n += 1;
                }
            }
            match entry.role {
                Role::SubrenderWorker => subrender_n += 1,
                Role::RenderCoordinator => render_n += 1,
                Role::SubmitThread => submit_n += 1,
                Role::HostFrameCritical => host_crit_n += 1,
                Role::HostBackground => host_bg_n += 1,
                Role::GuestOther | Role::GuestFastPool
                    if entry.guest_prio == THREAD_PRIORITY_HIGHEST
                        || (mode == PrioMode::Pyramid && entry.guest_prio == THREAD_PRIORITY_ABOVE_NORMAL) =>
                {
                    job_n += 1;
                }
                _ => {}
            }
        }
        PRIO_APPLIED.store(want_prio, std::sync::atomic::Ordering::Release);
        if want_prio {
            larp_core::engage::add(larp_core::engage::Engage::SubrenderPrioSyncs);
        }
        if want_prio && (managed || ecoqos) {
            let summary_key = (host_crit_n, host_bg_n, submit_n, subrender_n, render_n, job_n);
            if !state.logged_activation || state.last_logged_pyramid != Some(summary_key) {
                state.logged_activation = true;
                state.last_logged_pyramid = Some(summary_key);
                let headline = if mode == PrioMode::BgTame {
                    "thread placement: bg_tame priority mode active (submit/host_crit/render/subrender=HIGHEST, guest_jobs=ABOVE_NORMAL, host_bg=BELOW_NORMAL+EcoQoS; zero affinity pinning)"
                } else {
                    "thread placement: priority pyramid active (submit/host_crit/render=HIGHEST, subrender=ABOVE_NORMAL, guest=NORMAL, host_bg=BELOW_NORMAL+EcoQoS; zero affinity pinning)"
                };
                tracing::info!(
                    prio_pyramid = mode == PrioMode::Pyramid,
                    ecoqos = ecoqos,
                    ecoqos_applied = ecoqos_ok_n,
                    ecoqos_attempted = ecoqos_attempted_n,
                    submit_threads = submit_n,
                    host_frame_critical = host_crit_n,
                    render_coordinator = render_n,
                    subrender_workers = subrender_n,
                    guest_capped = job_n,
                    host_background = host_bg_n,
                    placement = steering.place,
                    prio_mode = mode.label(),
                    "{headline}"
                );
            }
        } else if want_prio && !state.logged_activation && subrender_n > 0 {
            state.logged_activation = true;
            tracing::info!(
                subrender_workers = subrender_n,
                render_coordinator = render_n,
                stepped_job_workers = job_n,
                "thread placement: W5-SUBRENDER-PRIO active (subrender+render -> HIGHEST/P10, job workers -> ABOVE_NORMAL/P9)"
            );
        }
    }

    if do_place {
        PLACEMENT_DIRTY.store(false, std::sync::atomic::Ordering::Relaxed);
        if steering.dpc || steering.smt {
            discover_host_named_threads(&mut state, host_prio_managed() || ecoqos_active());
        }
        if let Some(topo) = host_topology()
            && let Some(plan) = topology::solve_topology(
                &topo.nodes,
                topo.allowed,
                CONSOLE_PROCESSORS,
                steering.dpc,
                steering.smt,
            )
        {
            for entry in &state.entries {
                apply_entry_cpu_sets(entry, topo, &plan, steering);
            }
            let logged = (steering.place, steering.dpc, steering.smt);
            if state.last_logged_placement != Some(logged) {
                state.last_logged_placement = Some(logged);
                if steering.place {
                    tracing::info!(
                        managed_threads = state.entries.len(),
                        plan = %plan.summary,
                        "thread placement: applied live CPU-Set topology plan"
                    );
                } else {
                    tracing::info!(
                        managed_threads = state.entries.len(),
                        "thread placement: LARP-PLACEMENT off; CPU sets cleared, OS schedules every managed thread"
                    );
                }
            }
        }
        PLACEMENT_APPLIED.store(steering.pack(), std::sync::atomic::Ordering::Release);
    }
}

/// Intercepts guest `SetThreadPriority` so `W5-SUBRENDER-PRIO` can elevate
/// subrender recording workers above guest job workers while preserving guest
/// expectations via [`GetThreadPriority`].
pub extern "system" fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32 {
    if pool3_enabled() && priority == pool3::TIME_CRITICAL && is_pool3(thread) {
        let process = host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
        let class = host!("kernel32.dll", "GetPriorityClass": extern "system" fn(*mut c_void) -> u32)(process);
        if let (Some(level), Some(base)) = (pool3_level(), pool3::class_base(class)) {
            let lowered = pool3::thread_priority(level, base);
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::info!(
                    requested = level,
                    effective = pool3::effective(lowered, base),
                    class = format!("{class:#x}"),
                    "thread placement: W6-POOL3-PRIO: third pool worker lowered below time-critical"
                )
            });
            return host_set_priority(thread, lowered);
        }
    }
    if !prio_active() {
        return host_set_priority(thread, priority);
    }
    let tid = thread_id_of(thread);
    if tid == 0 {
        return host_set_priority(thread, priority);
    }
    let mut state = PRIO_STATE.lock().unwrap_or_else(|e| e.into_inner());
    let active = prio_active();
    let effective = if let Some(entry) = find_live_entry_mut(&mut state.entries, tid) {
        entry.guest_prio = priority;
        effective_priority(entry.role, entry.guest_prio, active)
    } else {
        if state.entries.len() >= MAX_MANAGED_THREADS {
            prune_exited_threads(&mut state.entries);
        }
        if state.entries.len() < MAX_MANAGED_THREADS
            && let Some(dup) = dup_thread_handle(thread)
        {
            state.entries.push(ManagedThread {
                tid,
                handle: dup,
                role: Role::GuestOther,
                guest_prio: priority,
                touch_prio: true,
                self_managed_prio: false,
            });
        }
        effective_priority(Role::GuestOther, priority, active)
    };
    if effective != priority {
        larp_core::engage::add(larp_core::engage::Engage::SubrenderPrioAdjusted);
    }
    host_set_priority(thread, effective)
}

/// Returns the guest-requested priority for live managed threads while
/// `W5-SUBRENDER-PRIO` is active so guest self-checks see what they set.
pub extern "system" fn GetThreadPriority(thread: *mut c_void) -> i32 {
    if pool3_enabled() && pool3_level().is_some() && is_pool3(thread) {
        let got = host_get_priority(thread);
        if got != pool3::TIME_CRITICAL {
            return pool3::TIME_CRITICAL;
        }
        return got;
    }
    if !prio_active() {
        return host_get_priority(thread);
    }
    let tid = thread_id_of(thread);
    if tid != 0 {
        let mut state = PRIO_STATE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = find_live_entry_mut(&mut state.entries, tid) {
            return entry.guest_prio;
        }
    }
    host_get_priority(thread)
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "placement",
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-processtopology-*",
            "api-ms-win-core-processthreads-*",
        ],
        exports: {
            let mut exports = vec![
                hle_export!(SetThreadGroupAffinity),
                hle_export!(SetThreadAffinityMask),
                hle_export!(CreateThread),
            ];
            if larp_core::opts::subrender_prio_enabled() || pool3_enabled() {
                exports.push(hle_export!(SetThreadPriority));
                exports.push(hle_export!(GetThreadPriority));
            }
            exports
        },
    }
}

#[cfg(test)]
mod prio_tests {
    use super::*;

    #[test]
    fn default_off_preserves_every_guest_priority_verbatim() {
        for role in [Role::GuestOther, Role::RenderCoordinator, Role::SubrenderWorker] {
            for prio in [-15, -2, -1, 0, 1, 2, 15] {
                assert_eq!(effective_priority(role, prio, false), prio);
            }
        }
    }

    #[test]
    fn active_establishes_strict_subrender_above_job_worker_hierarchy() {
        let subrender = effective_priority(Role::SubrenderWorker, THREAD_PRIORITY_NORMAL, true);
        let render = effective_priority(Role::RenderCoordinator, THREAD_PRIORITY_ABOVE_NORMAL, true);
        let job = effective_priority(Role::GuestOther, THREAD_PRIORITY_HIGHEST, true);
        let normal = effective_priority(Role::GuestOther, THREAD_PRIORITY_NORMAL, true);
        let submit = effective_priority(Role::GuestOther, 15, true);

        assert_eq!(subrender, THREAD_PRIORITY_HIGHEST);
        assert_eq!(render, THREAD_PRIORITY_HIGHEST);
        assert_eq!(job, THREAD_PRIORITY_ABOVE_NORMAL);
        assert_eq!(normal, THREAD_PRIORITY_NORMAL);
        assert_eq!(submit, 15);
        assert!(submit > subrender);
        assert!(subrender > job);
        assert!(render > job);
        assert!(job > normal);
        assert_eq!(effective_priority(Role::SubrenderWorker, 15, true), 15);
        assert_eq!(effective_priority(Role::SubrenderWorker, THREAD_PRIORITY_NORMAL, false), THREAD_PRIORITY_NORMAL);
        assert_eq!(effective_priority(Role::GuestOther, THREAD_PRIORITY_HIGHEST, false), THREAD_PRIORITY_HIGHEST);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static SERIAL: Mutex<()> = Mutex::new(());

    fn live_placement(window_id: u64, opts: &str) {
        let text = format!("window_id={window_id}\nopts={opts}");
        larp_core::opts::apply(&larp_core::opts::Command::parse(&text).unwrap());
    }

    fn cpu_sets_selected_for(tid: u32) -> Vec<Vec<u32>> {
        CPU_SET_CALLS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(t, _)| *t == tid)
            .map(|(_, ids)| ids.clone())
            .collect()
    }

    #[test]
    fn live_placement_clears_cpu_sets_then_reapplies_the_fast_plan() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        assert!(mode() == Mode::Fast);
        let topo = TEST_TOPOLOGY.get_or_init(|| HostTopologyInfo {
            nodes: (0u8..16)
                .map(|lp| topology::CpuSetNode {
                    id: 0x100 + u32::from(lp),
                    group: 0,
                    lp,
                    core_index: lp / 2,
                    llc_index: 0,
                    efficiency_class: 0,
                    l3_bytes: 96 << 20,
                })
                .collect(),
            allowed: 0xFFFF,
            has_cpuset_ids: true,
        });
        let fast = topology::solve_topology(&topo.nodes, topo.allowed, CONSOLE_PROCESSORS, false, false).unwrap();
        assert_eq!(fast.critical_cpu_sets, (0x100..0x10F).collect::<Vec<u32>>());
        let critical = fast.critical_cpu_sets;

        let (tid_tx, tid_rx) = std::sync::mpsc::channel();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            mark_thread_role_full(current_thread(), Role::HostFrameCritical, false);
            tid_tx.send(thread_id_of(current_thread())).unwrap();
            let _ = stop_rx.recv();
        });
        let tid = tid_rx.recv().unwrap();
        assert!(cpu_sets_selected_for(tid).is_empty());

        live_placement(1, &format!("{}=1", larp_core::opts::PLACEMENT_ID));
        sync_subrender_priorities();
        sync_subrender_priorities();
        assert_eq!(cpu_sets_selected_for(tid), [critical.clone()]);

        live_placement(2, &format!("{}=0", larp_core::opts::PLACEMENT_ID));
        sync_subrender_priorities();
        sync_subrender_priorities();
        assert_eq!(cpu_sets_selected_for(tid), [critical.clone(), vec![]]);

        live_placement(3, "LARP_PLACEMENT=1");
        sync_subrender_priorities();
        live_placement(4, "");
        sync_subrender_priorities();
        assert_eq!(cpu_sets_selected_for(tid), [critical.clone(), vec![], critical, vec![]]);

        stop_tx.send(()).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn only_subrender_and_render_marks_ask_for_a_priority_sweep() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        set_test_subrender_prio_override(Some(true));
        sync_subrender_priorities();
        assert!(!PRIO_DIRTY.load(std::sync::atomic::Ordering::Acquire));

        let (dirty_tx, dirty_rx) = std::sync::mpsc::channel();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            let me = current_thread();
            mark_thread_role_full(me, Role::GuestOther, true);
            mark_thread_role_full(me, Role::GuestFastPool, true);
            dirty_tx.send(PRIO_DIRTY.load(std::sync::atomic::Ordering::Acquire)).unwrap();
            mark_thread_role_full(me, Role::SubrenderWorker, true);
            dirty_tx.send(PRIO_DIRTY.load(std::sync::atomic::Ordering::Acquire)).unwrap();
            let _ = stop_rx.recv();
        });
        let after_guest = dirty_rx.recv().unwrap();
        let after_subrender = dirty_rx.recv().unwrap();
        sync_subrender_priorities();
        stop_tx.send(()).unwrap();
        worker.join().unwrap();
        set_test_subrender_prio_override(None);

        assert!(!after_guest);
        assert!(after_subrender);
    }

    #[test]
    fn steering_off_masks_dpc_and_smt_and_packs_apart_from_every_on_state() {
        let off = Steering::of(false, true, true);
        assert_eq!(off, Steering { place: false, dpc: false, smt: false });
        let packs: Vec<u8> = [(true, false, false), (true, true, false), (true, false, true), (true, true, true)]
            .into_iter()
            .map(|(p, d, s)| Steering::of(p, d, s).pack())
            .collect();
        assert!(!packs.contains(&off.pack()));
        assert!(packs.iter().all(|&p| p != 0));
    }

    #[test]
    fn a_discovered_host_thread_stays_managed_until_it_exits() {
        let (tid_tx, tid_rx) = std::sync::mpsc::channel();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            tid_tx.send(thread_id_of(current_thread())).unwrap();
            let _ = stop_rx.recv();
        });
        let handle = open_host_thread(tid_rx.recv().unwrap());
        assert!(!handle.is_null());
        let mut entries = vec![ManagedThread {
            tid: 0,
            handle: handle as usize,
            role: Role::HostBackground,
            guest_prio: THREAD_PRIORITY_NORMAL,
            touch_prio: false,
            self_managed_prio: false,
        }];
        prune_exited_threads(&mut entries);
        assert_eq!(entries.len(), 1);
        stop_tx.send(()).unwrap();
        worker.join().unwrap();
        prune_exited_threads(&mut entries);
        assert!(entries.is_empty());
    }

    #[test]
    fn host_helper_names_from_audio_and_streaming_are_background() {
        for name in [
            "larp apu decode 0",
            "larp-dsp-ahead",
            "larp-apu-ahead",
            "larp-apu",
            "larp-opus",
            "larp XMA decoder",
        ] {
            assert_eq!(classify_host_thread_name_for(name, true), Some(Role::HostAudio), "{name}");
            assert_eq!(classify_host_thread_name_for(name, false), Some(Role::HostAudio), "{name}");
        }
        for name in [
            "dstorage 3",
            "larp-pipelines-2",
            "larp-detile",
            "larp-reaper",
            "larp-bufahead",
            "larp dxcache trim",
        ] {
            assert_eq!(classify_host_thread_name_for(name, true), Some(Role::HostBackground), "{name}");
        }
        // N1: `larp-d3dbg-pin` stays None when pyramid/EcoQoS are OFF (strict 9b05bec parity)
        assert_eq!(classify_host_thread_name_for("larp-d3dbg-pin", false), None);
        assert_eq!(classify_host_thread_name_for("larp-d3dbg-pin", true), Some(Role::HostBackground));

        // Self-managed boostable pipeline workers vs non-boosted helpers
        assert!(is_self_managed_pipeline_worker("larp-pipelines-0"));
        assert!(is_self_managed_pipeline_worker("larp-pipelines-11"));
        assert!(!is_self_managed_pipeline_worker("larp-pipelines-bg-0"));
        assert!(!is_self_managed_pipeline_worker("larp-pipelines-listed"));
        assert!(!is_self_managed_pipeline_worker("larp-reaper"));

        for name in [
            "larp-relay",
            "larp-land",
            "larp-late-wait",
            "larp-value-wait",
            "larp-textures",
            "larp-wide-0",
            "larp-wide-3",
            "larp-card-clock-graphics",
            "larp-swapchain",
            "larp-submit",
        ] {
            assert_eq!(classify_host_thread_name_for(name, true), Some(Role::HostFrameCritical), "{name}");
        }
        for name in ["D3D Background Thread 0", "title-main"] {
            assert_eq!(classify_host_thread_name_for(name, true), None, "{name}");
            assert_eq!(classify_host_thread_name_for(name, false), None, "{name}");
        }
    }

    #[test]
    fn priority_pyramid_enforces_four_tier_order_and_legacy_preserves_9b05bec() {
        const TIME_CRITICAL: i32 = THREAD_PRIORITY_TIME_CRITICAL;
        const LOWEST: i32 = -2;

        // Pyramid ON: SubmitThread / HostFrameCritical / RenderCoordinator -> HIGHEST (P10)
        for role in [Role::SubmitThread, Role::HostFrameCritical, Role::RenderCoordinator] {
            assert_eq!(effective_priority_for(role, THREAD_PRIORITY_BELOW_NORMAL, true, true), THREAD_PRIORITY_HIGHEST);
            assert_eq!(effective_priority_for(role, THREAD_PRIORITY_NORMAL, true, true), THREAD_PRIORITY_HIGHEST);
            assert_eq!(effective_priority_for(role, THREAD_PRIORITY_ABOVE_NORMAL, true, true), THREAD_PRIORITY_HIGHEST);
            assert_eq!(effective_priority_for(role, THREAD_PRIORITY_HIGHEST, true, true), THREAD_PRIORITY_HIGHEST);
            assert_eq!(effective_priority_for(role, TIME_CRITICAL, true, true), TIME_CRITICAL);
        }

        // Pyramid ON: SubrenderWorker -> ABOVE_NORMAL (P9, demoted from P10)
        assert_eq!(effective_priority_for(Role::SubrenderWorker, THREAD_PRIORITY_NORMAL, true, true), THREAD_PRIORITY_ABOVE_NORMAL);
        assert_eq!(effective_priority_for(Role::SubrenderWorker, THREAD_PRIORITY_ABOVE_NORMAL, true, true), THREAD_PRIORITY_ABOVE_NORMAL);
        assert_eq!(effective_priority_for(Role::SubrenderWorker, THREAD_PRIORITY_HIGHEST, true, true), THREAD_PRIORITY_ABOVE_NORMAL);

        // Pyramid ON: GuestFastPool / GuestOther -> NORMAL (P8, capped from P9/P10; preserves < NORMAL & TIME_CRITICAL)
        for role in [Role::GuestFastPool, Role::GuestOther] {
            assert_eq!(effective_priority_for(role, THREAD_PRIORITY_HIGHEST, true, true), THREAD_PRIORITY_NORMAL);
            assert_eq!(effective_priority_for(role, THREAD_PRIORITY_ABOVE_NORMAL, true, true), THREAD_PRIORITY_NORMAL);
            assert_eq!(effective_priority_for(role, THREAD_PRIORITY_NORMAL, true, true), THREAD_PRIORITY_NORMAL);
            assert_eq!(effective_priority_for(role, THREAD_PRIORITY_BELOW_NORMAL, true, true), THREAD_PRIORITY_BELOW_NORMAL);
            assert_eq!(effective_priority_for(role, TIME_CRITICAL, true, true), TIME_CRITICAL);
        }

        // Pyramid ON: HostAudio -> untouched (never demoted, preserves ABOVE_NORMAL/NORMAL/TIME_CRITICAL)
        for prio in [LOWEST, THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_NORMAL, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST, TIME_CRITICAL] {
            assert_eq!(effective_priority_for(Role::HostAudio, prio, true, true), prio);
        }

        // Pyramid ON: HostBackground -> BELOW_NORMAL (P7, preserves < BELOW_NORMAL and >= TIME_CRITICAL)
        assert_eq!(effective_priority_for(Role::HostBackground, THREAD_PRIORITY_HIGHEST, true, true), THREAD_PRIORITY_BELOW_NORMAL);
        assert_eq!(effective_priority_for(Role::HostBackground, THREAD_PRIORITY_ABOVE_NORMAL, true, true), THREAD_PRIORITY_BELOW_NORMAL);
        assert_eq!(effective_priority_for(Role::HostBackground, THREAD_PRIORITY_NORMAL, true, true), THREAD_PRIORITY_BELOW_NORMAL);
        assert_eq!(effective_priority_for(Role::HostBackground, THREAD_PRIORITY_BELOW_NORMAL, true, true), THREAD_PRIORITY_BELOW_NORMAL);
        assert_eq!(effective_priority_for(Role::HostBackground, LOWEST, true, true), LOWEST);
        assert_eq!(effective_priority_for(Role::HostBackground, TIME_CRITICAL, true, true), TIME_CRITICAL);

        // Inactive returns guest_prio unchanged regardless of pyramid
        for role in [
            Role::SubmitThread,
            Role::HostFrameCritical,
            Role::RenderCoordinator,
            Role::SubrenderWorker,
            Role::GuestFastPool,
            Role::GuestOther,
            Role::HostAudio,
            Role::HostBackground,
        ] {
            assert_eq!(effective_priority_for(role, THREAD_PRIORITY_HIGHEST, false, true), THREAD_PRIORITY_HIGHEST);
            assert_eq!(effective_priority_for(role, THREAD_PRIORITY_NORMAL, false, false), THREAD_PRIORITY_NORMAL);
        }

        // Legacy mode (LARP_PRIO_PYRAMID=0): 100% 9b05bec parity
        assert_eq!(effective_priority_for(Role::SubrenderWorker, THREAD_PRIORITY_NORMAL, true, false), THREAD_PRIORITY_HIGHEST);
        assert_eq!(effective_priority_for(Role::RenderCoordinator, THREAD_PRIORITY_NORMAL, true, false), THREAD_PRIORITY_HIGHEST);
        assert_eq!(effective_priority_for(Role::GuestFastPool, THREAD_PRIORITY_HIGHEST, true, false), THREAD_PRIORITY_ABOVE_NORMAL);
        assert_eq!(effective_priority_for(Role::GuestOther, THREAD_PRIORITY_ABOVE_NORMAL, true, false), THREAD_PRIORITY_ABOVE_NORMAL);
        assert_eq!(effective_priority_for(Role::SubmitThread, THREAD_PRIORITY_NORMAL, true, false), THREAD_PRIORITY_NORMAL);
        assert_eq!(effective_priority_for(Role::HostFrameCritical, THREAD_PRIORITY_NORMAL, true, false), THREAD_PRIORITY_NORMAL);
        assert_eq!(effective_priority_for(Role::HostAudio, THREAD_PRIORITY_ABOVE_NORMAL, true, false), THREAD_PRIORITY_ABOVE_NORMAL);
        assert_eq!(effective_priority_for(Role::HostBackground, THREAD_PRIORITY_NORMAL, true, false), THREAD_PRIORITY_NORMAL);
    }

    #[test]
    fn audio_threads_are_never_demoted_or_ecoqos_under_pyramid_and_boosted_pipelines_are_not_clobbered() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        live_placement(901, "");
        assert!(!Steering::now().place);

        // Policy assertions for every real-time audio prefix:
        for name in [
            "larp XMA decoder",
            "larp-opus",
            "larp-apu",
            "larp apu decode 0",
            "larp-dsp-ahead",
        ] {
            let role = classify_host_thread_name_for(name, true).expect(name);
            assert_eq!(role, Role::HostAudio, "{name} must classify as HostAudio, never HostBackground");
            assert_eq!(
                effective_priority_for(role, THREAD_PRIORITY_ABOVE_NORMAL, true, true),
                THREAD_PRIORITY_ABOVE_NORMAL,
                "{name} must never be demoted under pyramid"
            );
            assert!(
                !should_apply_ecoqos(role, true, false),
                "{name} must never receive EcoQoS"
            );
        }
        assert!(should_apply_ecoqos(Role::HostBackground, true, false));
        assert!(!should_apply_ecoqos(Role::HostBackground, true, true));

        // Live Wine thread test: spawn `larp XMA decoder` at ABOVE_NORMAL and
        // `larp-pipelines-0` boosted at NORMAL; run pyramid + EcoQoS sync and prove
        // neither is demoted/clobbered while `larp-reaper` IS demoted to BELOW_NORMAL.
        let (xma_tx, xma_rx) = std::sync::mpsc::channel();
        let (pipe_tx, pipe_rx) = std::sync::mpsc::channel();
        let (stop_xma_tx, stop_xma_rx) = std::sync::mpsc::channel::<()>();
        let (stop_pipe_tx, stop_pipe_rx) = std::sync::mpsc::channel::<()>();

        let xma_thread = std::thread::Builder::new()
            .name("larp XMA decoder".to_owned())
            .spawn(move || {
                let _ = host_set_priority(current_thread(), THREAD_PRIORITY_ABOVE_NORMAL);
                xma_tx.send(thread_id_of(current_thread())).unwrap();
                let _ = stop_xma_rx.recv();
            })
            .unwrap();
        let pipe_thread = std::thread::Builder::new()
            .name("larp-pipelines-0".to_owned())
            .spawn(move || {
                let _ = host_set_priority(current_thread(), THREAD_PRIORITY_NORMAL);
                pipe_tx.send(thread_id_of(current_thread())).unwrap();
                let _ = stop_pipe_rx.recv();
            })
            .unwrap();

        let xma_tid = xma_rx.recv().unwrap();
        let pipe_tid = pipe_rx.recv().unwrap();

        set_test_subrender_prio_override(Some(false));
        set_test_pyramid_override(Some(true));
        set_test_ecoqos_override(Some(true));
        sync_subrender_priorities();

        set_test_subrender_prio_override(Some(true));
        sync_subrender_priorities();

        let (xma_role, xma_prio, pipe_role, pipe_self_managed, pipe_prio) = {
            let state = PRIO_STATE.lock().unwrap_or_else(|e| e.into_inner());
            let xma = state.entries.iter().find(|e| e.tid == xma_tid).expect("larp XMA decoder discovered");
            let pipe = state.entries.iter().find(|e| e.tid == pipe_tid).expect("larp-pipelines-0 discovered");
            (
                xma.role,
                host_get_priority(xma.handle as *mut c_void),
                pipe.role,
                pipe.self_managed_prio,
                host_get_priority(pipe.handle as *mut c_void),
            )
        };

        assert_eq!(xma_role, Role::HostAudio);
        assert_eq!(
            xma_prio, THREAD_PRIORITY_ABOVE_NORMAL,
            "larp XMA decoder must retain ABOVE_NORMAL under pyramid+EcoQoS (no #1970 starvation)"
        );
        assert_eq!(pipe_role, Role::HostBackground);
        assert!(pipe_self_managed, "larp-pipelines-0 must be marked self-managed");
        assert_eq!(
            pipe_prio, THREAD_PRIORITY_NORMAL,
            "boosted larp-pipelines-0 must not be clobbered to BELOW_NORMAL by placement rescans"
        );

        set_test_subrender_prio_override(Some(false));
        sync_subrender_priorities();
        set_test_pyramid_override(None);
        set_test_ecoqos_override(None);
        set_test_subrender_prio_override(None);

        let _ = stop_xma_tx.send(());
        let _ = stop_pipe_tx.send(());
        xma_thread.join().unwrap();
        pipe_thread.join().unwrap();
    }

    #[test]
    fn prio_dirty_passes_after_boot_do_not_trigger_host_thread_discovery() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        live_placement(902, "");
        assert!(!Steering::now().place);

        // Reset pyramid & discovery state cleanly.
        set_test_subrender_prio_override(Some(false));
        set_test_pyramid_override(Some(true));
        set_test_ecoqos_override(Some(true));
        sync_subrender_priorities();

        HOST_DISCOVERY_CALLS.store(0, std::sync::atomic::Ordering::SeqCst);
        PRIO_RESCAN_FRAMES.store(0, std::sync::atomic::Ordering::SeqCst);

        // 1. Initial pyramid boot pass triggers exactly 1 ToolHelp discovery.
        set_test_subrender_prio_override(Some(true));
        sync_subrender_priorities();
        assert_eq!(
            HOST_DISCOVERY_CALLS.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "initial pyramid boot pass must run discovery once"
        );

        // 2. Repeated PRIO_DIRTY passes on non-rescan frames must NOT run ToolHelp discovery.
        for _ in 0..10 {
            PRIO_DIRTY.store(true, std::sync::atomic::Ordering::Release);
            sync_subrender_priorities();
        }
        assert_eq!(
            HOST_DISCOVERY_CALLS.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "PRIO_DIRTY passes must NEVER trigger discover_host_named_threads / ToolHelp snapshots"
        );

        // 3. Explicit boot rescan frames (120, 300, 600) still run discovery.
        for (target_frame, expected_calls) in [(120u32, 2usize), (300u32, 3usize), (600u32, 4usize)] {
            PRIO_RESCAN_FRAMES.store(target_frame - 1, std::sync::atomic::Ordering::SeqCst);
            sync_subrender_priorities();
            assert_eq!(
                HOST_DISCOVERY_CALLS.load(std::sync::atomic::Ordering::SeqCst),
                expected_calls,
                "boot rescan frame {target_frame} must run discovery"
            );
        }

        // 4. After frame 600, PRIO_DIRTY passes still trigger zero ToolHelp snapshots.
        PRIO_RESCAN_FRAMES.store(601, std::sync::atomic::Ordering::SeqCst);
        for _ in 0..5 {
            PRIO_DIRTY.store(true, std::sync::atomic::Ordering::Release);
            sync_subrender_priorities();
        }
        assert_eq!(
            HOST_DISCOVERY_CALLS.load(std::sync::atomic::Ordering::SeqCst),
            4,
            "post-boot PRIO_DIRTY passes must trigger zero ToolHelp snapshots"
        );

        set_test_subrender_prio_override(Some(false));
        sync_subrender_priorities();
        set_test_pyramid_override(None);
        set_test_ecoqos_override(None);
        set_test_subrender_prio_override(None);
    }

    #[test]
    fn host_thread_discovery_fires_with_placement_off_and_applies_pyramid_without_pinning() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        live_placement(900, "");
        assert!(!Steering::now().place);
        assert!(!Steering::now().dpc);
        assert!(!Steering::now().smt);

        let (crit_tx, crit_rx) = std::sync::mpsc::channel();
        let (bg_tx, bg_rx) = std::sync::mpsc::channel();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let (stop_bg_tx, stop_bg_rx) = std::sync::mpsc::channel::<()>();

        let crit_thread = std::thread::Builder::new()
            .name("larp-textures".to_owned())
            .spawn(move || {
                let tid = thread_id_of(current_thread());
                crit_tx.send(tid).unwrap();
                let _ = stop_rx.recv();
            })
            .unwrap();
        let bg_thread = std::thread::Builder::new()
            .name("larp-reaper".to_owned())
            .spawn(move || {
                let tid = thread_id_of(current_thread());
                bg_tx.send(tid).unwrap();
                let _ = stop_bg_rx.recv();
            })
            .unwrap();

        let crit_tid = crit_rx.recv().unwrap();
        let bg_tid = bg_rx.recv().unwrap();

        CPU_SET_CALLS.lock().unwrap_or_else(|e| e.into_inner()).clear();
        set_test_subrender_prio_override(Some(false));
        set_test_pyramid_override(Some(true));
        set_test_ecoqos_override(Some(true));
        sync_subrender_priorities();

        set_test_subrender_prio_override(Some(true));
        sync_subrender_priorities();

        let (crit_role, crit_prio, bg_role, bg_prio) = {
            let state = PRIO_STATE.lock().unwrap_or_else(|e| e.into_inner());
            let crit = state.entries.iter().find(|e| e.tid == crit_tid).expect("larp-textures discovered with placement off");
            let bg = state.entries.iter().find(|e| e.tid == bg_tid).expect("larp-reaper discovered with placement off");
            (
                crit.role,
                host_get_priority(crit.handle as *mut c_void),
                bg.role,
                host_get_priority(bg.handle as *mut c_void),
            )
        };

        assert_eq!(crit_role, Role::HostFrameCritical);
        assert_eq!(bg_role, Role::HostBackground);
        assert_eq!(crit_prio, THREAD_PRIORITY_HIGHEST);
        assert_eq!(bg_prio, THREAD_PRIORITY_BELOW_NORMAL);
        assert!(cpu_sets_selected_for(crit_tid).is_empty(), "must never pin CPU sets when placement is off");
        assert!(cpu_sets_selected_for(bg_tid).is_empty(), "must never pin CPU sets when placement is off");

        set_test_subrender_prio_override(Some(false));
        sync_subrender_priorities();
        set_test_pyramid_override(None);
        set_test_ecoqos_override(None);
        set_test_subrender_prio_override(None);

        let _ = stop_tx.send(());
        let _ = stop_bg_tx.send(());
        crit_thread.join().unwrap();
        bg_thread.join().unwrap();
    }

    #[test]
    fn bg_tame_keeps_subrender_highest_and_guest_jobs_above_normal_and_tames_host_background() {
        const LOWEST: i32 = -2;
        let grid = [-15, LOWEST, THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_NORMAL, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_TIME_CRITICAL];
        for role in [Role::SubmitThread, Role::HostFrameCritical, Role::RenderCoordinator, Role::SubrenderWorker] {
            for prio in [THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_NORMAL, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST] {
                assert_eq!(effective_priority_in(role, prio, true, PrioMode::BgTame), THREAD_PRIORITY_HIGHEST, "{role:?} {prio}");
            }
            assert_eq!(effective_priority_in(role, THREAD_PRIORITY_TIME_CRITICAL, true, PrioMode::BgTame), THREAD_PRIORITY_TIME_CRITICAL);
        }
        for role in [Role::GuestFastPool, Role::GuestOther] {
            assert_eq!(effective_priority_in(role, THREAD_PRIORITY_HIGHEST, true, PrioMode::BgTame), THREAD_PRIORITY_ABOVE_NORMAL);
            assert_eq!(effective_priority_in(role, THREAD_PRIORITY_ABOVE_NORMAL, true, PrioMode::BgTame), THREAD_PRIORITY_ABOVE_NORMAL);
            for prio in grid {
                assert_eq!(
                    effective_priority_in(role, prio, true, PrioMode::BgTame),
                    effective_priority_in(role, prio, true, PrioMode::Legacy),
                    "{role:?} {prio}"
                );
            }
        }
        for prio in grid {
            assert_eq!(effective_priority_in(Role::HostAudio, prio, true, PrioMode::BgTame), prio);
            assert_eq!(
                effective_priority_in(Role::HostBackground, prio, true, PrioMode::BgTame),
                effective_priority_in(Role::HostBackground, prio, true, PrioMode::Pyramid),
                "{prio}"
            );
            for role in [Role::SubmitThread, Role::HostFrameCritical, Role::RenderCoordinator, Role::SubrenderWorker, Role::GuestFastPool, Role::GuestOther, Role::HostAudio, Role::HostBackground] {
                assert_eq!(effective_priority_in(role, prio, false, PrioMode::BgTame), prio);
            }
        }
        assert_eq!(effective_priority_in(Role::HostBackground, THREAD_PRIORITY_NORMAL, true, PrioMode::BgTame), THREAD_PRIORITY_BELOW_NORMAL);
        assert_eq!(effective_priority_in(Role::HostBackground, THREAD_PRIORITY_TIME_CRITICAL, true, PrioMode::BgTame), THREAD_PRIORITY_TIME_CRITICAL);
        assert!(should_apply_ecoqos(Role::HostBackground, true, false));
        assert!(!should_apply_ecoqos(Role::HostAudio, true, false));
        assert_eq!(classify_host_thread_name_for("larp-reaper-housekeep", true), Some(Role::HostBackground));
        assert_eq!(classify_host_thread_name_for("larp-reaper-housekeep", false), Some(Role::HostBackground));
    }

    #[test]
    fn bg_tame_live_sync_keeps_subrender_p10_guest_jobs_p9_and_demotes_only_host_background() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        live_placement(903, "");
        assert!(!Steering::now().place);

        fn spawn_named(
            name: &str,
            setup: impl FnOnce() + Send + 'static,
        ) -> (u32, std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>) {
            let (tid_tx, tid_rx) = std::sync::mpsc::channel();
            let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
            let thread = std::thread::Builder::new()
                .name(name.to_owned())
                .spawn(move || {
                    setup();
                    tid_tx.send(thread_id_of(current_thread())).unwrap();
                    let _ = stop_rx.recv();
                })
                .unwrap();
            (tid_rx.recv().unwrap(), stop_tx, thread)
        }

        CPU_SET_CALLS.lock().unwrap_or_else(|e| e.into_inner()).clear();
        set_test_subrender_prio_override(Some(false));
        set_test_prio_mode_override(Some(PrioMode::BgTame));
        set_test_ecoqos_override(Some(true));
        sync_subrender_priorities();
        set_test_subrender_prio_override(Some(true));

        let threads = [
            spawn_named("larp-textures", || {}),
            spawn_named("larp-reaper-housekeep", || {}),
            spawn_named("larp XMA decoder", || {
                let _ = host_set_priority(current_thread(), THREAD_PRIORITY_ABOVE_NORMAL);
            }),
            spawn_named("bg-tame-subrender", || {
                let _ = host_set_priority(current_thread(), THREAD_PRIORITY_NORMAL);
                mark_thread_role_full(current_thread(), Role::SubrenderWorker, true);
            }),
            spawn_named("bg-tame-job-above", || {
                let _ = SetThreadPriority(current_thread(), THREAD_PRIORITY_ABOVE_NORMAL);
            }),
            spawn_named("bg-tame-job-highest", || {
                let _ = SetThreadPriority(current_thread(), THREAD_PRIORITY_HIGHEST);
            }),
        ];
        sync_subrender_priorities();

        let observed: Vec<(Role, i32)> = {
            let state = PRIO_STATE.lock().unwrap_or_else(|e| e.into_inner());
            threads
                .iter()
                .map(|(tid, _, _)| {
                    let entry = state.entries.iter().find(|e| e.tid == *tid).expect("managed under bg_tame");
                    (entry.role, host_get_priority(entry.handle as *mut c_void))
                })
                .collect()
        };
        let cpu_sets_untouched = threads.iter().all(|(tid, _, _)| cpu_sets_selected_for(*tid).is_empty());

        set_test_subrender_prio_override(Some(false));
        sync_subrender_priorities();
        set_test_prio_mode_override(None);
        set_test_ecoqos_override(None);
        set_test_subrender_prio_override(None);
        for (_, stop, thread) in threads {
            let _ = stop.send(());
            thread.join().unwrap();
        }

        assert_eq!(
            observed,
            vec![
                (Role::HostFrameCritical, THREAD_PRIORITY_HIGHEST),
                (Role::HostBackground, THREAD_PRIORITY_BELOW_NORMAL),
                (Role::HostAudio, THREAD_PRIORITY_ABOVE_NORMAL),
                (Role::SubrenderWorker, THREAD_PRIORITY_HIGHEST),
                (Role::GuestOther, THREAD_PRIORITY_ABOVE_NORMAL),
                (Role::GuestOther, THREAD_PRIORITY_ABOVE_NORMAL),
            ]
        );
        assert!(cpu_sets_untouched, "bg_tame must never pin CPU sets");
    }

    #[test]
    fn symmetric_l3_domains_choose_one_console_sized_domain() {
        let first = 0xffff;
        let second = 0xffff_0000;
        assert_eq!(
            largest_cache_mask(&[(32, second), (32, first)], first | second),
            first
        );
    }

    #[test]
    fn symmetric_l3_domains_smaller_than_console_keep_the_union() {
        let first = 0x0fff;
        let second = 0x0fff_0000;
        assert_eq!(
            largest_cache_mask(&[(32, first), (32, second)], first | second),
            first | second
        );
    }

    #[test]
    fn symmetric_l3_tie_uses_the_exact_console_processor_threshold() {
        let fourteen = (1u64 << CONSOLE_PROCESSORS) - 1;
        let second_fourteen = fourteen << 16;
        assert_eq!(
            largest_cache_mask(
                &[(32, second_fourteen), (32, fourteen)],
                fourteen | second_fourteen
            ),
            fourteen
        );

        let thirteen = (1u64 << (CONSOLE_PROCESSORS - 1)) - 1;
        let second_thirteen = thirteen << 16;
        assert_eq!(
            largest_cache_mask(
                &[(32, second_thirteen), (32, thirteen)],
                thirteen | second_thirteen
            ),
            thirteen | second_thirteen
        );
    }

    #[test]
    fn unequal_l3_sizes_keep_the_largest_domain() {
        let first = 0xffff;
        let second = 0xffff_0000;
        assert_eq!(
            largest_cache_mask(&[(32, first), (96, second)], first | second),
            second
        );
    }

    #[test]
    fn a_single_largest_l3_domain_keeps_existing_selection() {
        let larger_cache = 0x0fff;
        let smaller_cache = 0xffff_0000;
        assert_eq!(
            largest_cache_mask(
                &[(96, larger_cache), (32, smaller_cache)],
                larger_cache | smaller_cache
            ),
            larger_cache
        );
    }

    #[test]
    fn selected_l3_mask_is_limited_to_the_fastest_class() {
        let first = 0xffff;
        let fastest = 0x00ff;
        assert_eq!(largest_cache_mask(&[(96, first)], fastest), fastest);
    }

    #[test]
    fn no_l3_cache_data_returns_an_empty_mask() {
        assert_eq!(largest_cache_mask(&[], u64::MAX), 0);
    }

    #[test]
    fn priority_sync_counts_only_while_subrender_prio_is_on() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        use larp_core::engage::{Engage, snapshot};
        let syncs = || snapshot()[Engage::SubrenderPrioSyncs as usize];
        let before = syncs();
        set_test_subrender_prio_override(Some(false));
        sync_subrender_priorities();
        assert_eq!(syncs(), before);
        set_test_subrender_prio_override(Some(true));
        sync_subrender_priorities();
        assert!(PRIO_APPLIED.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(syncs(), before + 1);
        sync_subrender_priorities();
        assert_eq!(syncs(), before + 1);
        set_test_subrender_prio_override(Some(false));
        sync_subrender_priorities();
        assert!(!PRIO_APPLIED.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(syncs(), before + 1);
        set_test_subrender_prio_override(None);
    }
}

#[cfg(test)]
mod pool3_tests {
    use super::pool3::*;

    const IMAGE: usize = 0x1_4000_0000;

    #[test]
    fn only_the_third_pools_worker_is_matched() {
        assert!(is_worker(IMAGE, IMAGE + START, IMAGE + WORKER, IMAGE + POOL));
        for pool in [0x71BFD00, 0x71BFD40, 0x71BFD80, 0x71BFE00] {
            assert!(!is_worker(IMAGE, IMAGE + START, IMAGE + WORKER, IMAGE + pool), "pool {pool:#x}");
        }
        assert!(!is_worker(IMAGE, IMAGE + START, IMAGE + 0x577FA20, IMAGE + POOL));
        assert!(!is_worker(IMAGE, IMAGE + 0x2215EA1, IMAGE + WORKER, IMAGE + POOL));
        assert!(!is_worker(IMAGE + 0x1000, IMAGE + START, IMAGE + WORKER, IMAGE + POOL));
    }

    #[test]
    fn the_level_is_read_from_1_to_15() {
        assert_eq!(level(None), Ok(11));
        assert_eq!(level(Some("")), Ok(11));
        assert_eq!(level(Some(" 9 ")), Ok(9));
        assert_eq!(level(Some("1")), Ok(1));
        assert_eq!(level(Some("15")), Ok(15));
        for bad in ["0", "16", "-2", "high", "11.0"] {
            assert!(level(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_level_becomes_the_highest_reachable_not_above_it() {
        let normal = class_base(0x20).unwrap();
        assert_eq!(normal, 8);
        let cases = [(15, 15, 15), (14, 2, 10), (11, 2, 10), (10, 2, 10), (9, 1, 9), (8, 0, 8), (6, -2, 6), (5, -15, 1), (1, -15, 1)];
        for (asked, priority, gives) in cases {
            assert_eq!(thread_priority(asked, normal), priority, "level {asked}");
            assert_eq!(effective(priority, normal), gives, "level {asked}");
        }
        let high = class_base(0x80).unwrap();
        assert_eq!((thread_priority(11, high), effective(thread_priority(11, high), high)), (-2, 11));
        assert_eq!((thread_priority(9, high), effective(thread_priority(9, high), high)), (-15, 1));
        let above = class_base(0x8000).unwrap();
        assert_eq!(effective(thread_priority(11, above), above), 11);
        assert_eq!(class_base(0x100), None);
        for class in [0x40, 0x4000, 0x20, 0x8000, 0x80] {
            let base = class_base(class).unwrap();
            for asked in 1..=15 {
                let gives = effective(thread_priority(asked, base), base);
                assert!(gives <= asked, "class {class:#x} level {asked} gives {gives}");
            }
        }
    }
}
