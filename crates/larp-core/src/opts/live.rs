//! Runtime policy switches (`LARP_LIVE_OPT_FILE`, `live-1s` & second-bank PSO).
//!
//! A single 128-byte-isolated atomic state word publishes all live toggle values,
//! per-window consultation bits, and the monotonic window epoch at the same
//! instant, even while 8–16 recording and worker threads are active.
//!
//! Bit layout of `Store::state` (`WIDTH <= 24`):
//! - `[0 .. WIDTH)`: active boolean value of each [`Runtime`] policy (`1` = ON)
//! - `[WIDTH .. 2*WIDTH)`: consulted-in-current-window bits
//! - `[2*WIDTH .. 63)`: monotonic Present-boundary window epoch (`>= 15` bits)
//! - `63`: `READY` sentinel (`1 << 63`)

use super::{Entry, Registry, Snapshot, Source, global, parse};
use crate::cache_padded::CachePadded128;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Only policies whose old and new paths can safely overlap at a Present
/// boundary belong here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Runtime {
    UnlockFps = 0,
    PsoBank = 1,
    /// `W10C-DPC-SHIELD-CPUSETS`: keep render/relay/submit off Core 0 (`LP0`/`LP1`).
    DpcShield = 2,
    /// `W2-001` / `LARP_CORES=smt`: primary physical LPs for critical threads,
    /// SMT siblings (+ lower cores, excluding `d3dbg` LP) for background work.
    CoresSmt = 3,
    /// `LARP_WAIT_SPIN_US`: short non-alertable single-object poll before block.
    WaitSpin = 4,
    /// `W7-RE-MEM-SLEEP-ZURK`: bounded short yield on transient-page `Sleep(1)`
    /// exhaustion loops (`0x4B01`, `0x31CE3`) before falling back to `Sleep(1)`.
    TransientSleepYield = 5,
    /// `W7-RE-MEM-SLEEP-ZURK`: 16-reset idle watermark hysteresis for `draw::Built`.
    BuiltEvict16 = 6,
    // Pre-wired Wave 2 runtime-safe CPU hooks (S1 / S2 / S3):
    CopySlabs = 7,
    BufferAhead = 8,
    SafecopyFast = 9,
    CopySpansFast = 10,
    ComQiCache = 11,
    SoundMmcss = 12,
    DstorageNopoll = 13,
    Placement = 14,
    OwnedSlabs = 15,
}

/// Path to Present-boundary option commands.
pub const LIVE_FILE_ENV: &str = "LARP_LIVE_OPT_FILE";

pub const PSO_BANK: &str = "LARP-PSO-BANK";
pub const DPC_SHIELD_ID: &str = "LARP-DPC-SHIELD";
pub const CORES_SMT_ID: &str = "LARP-CORES-SMT";
pub const WAIT_SPIN_ID: &str = "LARP-WAIT-SPIN";
pub const TRANSIENT_SLEEP_YIELD_ID: &str = "W7-TRANSIENT-SLEEP-YIELD";
pub const BUILT_EVICT_16_ID: &str = "W7-BUILT-EVICT-16";
pub const PLACEMENT_ID: &str = "LARP-PLACEMENT";

pub const RUNTIME: [(&str, bool); 16] = [
    ("W2-UNLOCK-FPS", true),
    (PSO_BANK, false),
    (DPC_SHIELD_ID, false),
    (CORES_SMT_ID, false),
    (WAIT_SPIN_ID, false),
    (TRANSIENT_SLEEP_YIELD_ID, false),
    (BUILT_EVICT_16_ID, true),
    ("LARP-COPY-SLABS", false),
    ("LARP-BUFFER-AHEAD", false),
    ("LARP-SAFECOPY-FAST", true),
    ("LARP-COPY-SPANS-FAST", true),
    ("LARP-COM-QI-CACHE", true),
    ("LARP-SOUND-MMCSS", false),
    ("LARP-DSTORAGE-NOPOLL", false),
    (PLACEMENT_ID, false),
    ("LARP-OWNED-SLABS", false),
];

const WIDTH: u32 = RUNTIME.len() as u32;
const _: () = assert!(WIDTH <= 24, "Store::state packs 2*WIDTH + >=15 epoch bits + READY in u64");
const MASK: u64 = (1 << WIDTH) - 1;
const CONSULTED: u32 = WIDTH;
const EPOCH: u32 = 2 * WIDTH;
const READY: u64 = 1 << 63;
const EPOCH_MASK: u64 = (READY - 1) >> EPOCH;

const BANK: LiveToggle = LiveToggle::new(Runtime::PsoBank);
const DPC_SHIELD_TOGGLE: LiveToggle = LiveToggle::new(Runtime::DpcShield);
const CORES_SMT_TOGGLE: LiveToggle = LiveToggle::new(Runtime::CoresSmt);
const WAIT_SPIN_TOGGLE: LiveToggle = LiveToggle::new(Runtime::WaitSpin);
const TRANSIENT_SLEEP_TOGGLE: LiveToggle = LiveToggle::new(Runtime::TransientSleepYield);
const BUILT_EVICT_16_TOGGLE: LiveToggle = LiveToggle::new(Runtime::BuiltEvict16);
const COPY_SLABS_TOGGLE: LiveToggle = LiveToggle::new(Runtime::CopySlabs);
const BUFFER_AHEAD_TOGGLE: LiveToggle = LiveToggle::new(Runtime::BufferAhead);
const SAFECOPY_FAST_TOGGLE: LiveToggle = LiveToggle::new(Runtime::SafecopyFast);
const COPY_SPANS_FAST_TOGGLE: LiveToggle = LiveToggle::new(Runtime::CopySpansFast);
const COM_QI_CACHE_TOGGLE: LiveToggle = LiveToggle::new(Runtime::ComQiCache);
const SOUND_MMCSS_TOGGLE: LiveToggle = LiveToggle::new(Runtime::SoundMmcss);
const DSTORAGE_NOPOLL_TOGGLE: LiveToggle = LiveToggle::new(Runtime::DstorageNopoll);
const PLACEMENT_TOGGLE: LiveToggle = LiveToggle::new(Runtime::Placement);
const OWNED_SLABS_TOGGLE: LiveToggle = LiveToggle::new(Runtime::OwnedSlabs);

#[inline]
fn epoch(state: u64) -> u64 {
    (state >> EPOCH) & EPOCH_MASK
}

fn resolve_runtime_index(id: &str) -> Option<usize> {
    if let Some(i) = RUNTIME.iter().position(|&(live, _)| live == id) {
        return Some(i);
    }
    match id {
        "LARP_DPC_SHIELD" | "W10C-DPC-SHIELD-CPUSETS" => Some(Runtime::DpcShield as usize),
        "LARP_CORES_SMT" | "LARP_CORES" | "W2-001" => Some(Runtime::CoresSmt as usize),
        "LARP_WAIT_SPIN_US" | "LARP_WAIT_SPIN" => Some(Runtime::WaitSpin as usize),
        "LARP_TRANSIENT_SLEEP_YIELD" => Some(Runtime::TransientSleepYield as usize),
        "LARP_BUILT_EVICT_16" => Some(Runtime::BuiltEvict16 as usize),
        "LARP_COPY_SLABS" => Some(Runtime::CopySlabs as usize),
        "LARP_BUFFER_AHEAD" => Some(Runtime::BufferAhead as usize),
        "LARP_SAFECOPY_FAST" | "W6-SAFECOPY-FAST" => Some(Runtime::SafecopyFast as usize),
        "LARP_COPY_SPANS_FAST" => Some(Runtime::CopySpansFast as usize),
        "LARP_COM_QI_CACHE" => Some(Runtime::ComQiCache as usize),
        "LARP_SOUND_MMCSS" => Some(Runtime::SoundMmcss as usize),
        "LARP_DSTORAGE_NOPOLL" | "W5-DSTORAGE-NOPOLL" => Some(Runtime::DstorageNopoll as usize),
        "LARP_PLACEMENT" => Some(Runtime::Placement as usize),
        "LARP_OWNED_SLABS" => Some(Runtime::OwnedSlabs as usize),
        _ => None,
    }
}

fn boot_env_seed(registry: &Registry) -> (u64, u64) {
    boot_seed(|name| std::env::var_os(name), registry)
}

fn boot_seed(env: impl Fn(&str) -> Option<std::ffi::OsString>, registry: &Registry) -> (u64, u64) {
    let text = |name: &str| env(name).map(|v| v.to_string_lossy().trim().to_ascii_lowercase());
    let switch = |name: &str| env(name).map(|v| crate::switch::value_on(name, Some(&v)));
    let named = |id: &str| registry.named.get(id).copied();
    let seeds = [
        (Runtime::DpcShield, switch("LARP_DPC_SHIELD")),
        (Runtime::CoresSmt, text("LARP_CORES").filter(|v| v == "smt").map(|_| true)),
        (
            Runtime::WaitSpin,
            text("LARP_WAIT_SPIN_US").map(|v| v.parse::<u32>().is_ok_and(|us| us > 0)),
        ),
        (Runtime::TransientSleepYield, switch("LARP_TRANSIENT_SLEEP_YIELD")),
        (Runtime::BuiltEvict16, switch("LARP_BUILT_EVICT_16")),
        (
            Runtime::CopySlabs,
            text("LARP_COPY_SLABS").map(|v| matches!(v.as_str(), "1" | "on" | "true" | "verify")),
        ),
        (
            Runtime::OwnedSlabs,
            text("LARP_OWNED_SLABS").map(|v| matches!(v.as_str(), "1" | "on" | "true" | "verify")),
        ),
        (
            Runtime::BufferAhead,
            text("LARP_BUFFER_AHEAD").map(|v| matches!(v.as_str(), "1" | "on" | "true")),
        ),
        (Runtime::SafecopyFast, named("W6-SAFECOPY-FAST")),
        (
            Runtime::SoundMmcss,
            text("LARP_SOUND_MMCSS").map(|v| {
                matches!(
                    v.as_str(),
                    "low" | "playback" | "capped" | "audio" | "1" | "true" | "on" | "pro" | "pro audio" | "pro_audio"
                        | "pro-audio"
                )
            }),
        ),
        (
            Runtime::DstorageNopoll,
            Some(
                named("W5-DSTORAGE-NOPOLL") == Some(true)
                    || env("LARP_DSTORAGE_NOPOLL")
                        .is_some_and(|v| matches!(v.to_string_lossy().trim(), "1" | "true" | "on")),
            ),
        ),
        (
            Runtime::Placement,
            switch("LARP_PLACEMENT").or_else(|| text("LARP_CORES").filter(|v| v == "free").map(|_| false)),
        ),
    ];
    seeds.into_iter().fold((0, 0), |(mask, on), (policy, seed)| match seed {
        Some(value) => (mask | 1 << policy as u32, on | u64::from(value) << policy as u32),
        None => (mask, on),
    })
}

static STORE: Store = Store::new();

struct Store {
    /// Hot read word: `READY | (epoch << 2*W) | (consulted << W) | values`.
    state: CachePadded128<AtomicU64>,
    /// Monotonic bitmask of policies ever consulted since startup.
    ever: CachePadded128<AtomicU64>,
    /// Policies overridden by the most recent `LARP_LIVE_OPT_FILE` command.
    overridden: AtomicU64,
    /// Boot-time environment defaults (from `LARP_DPC_SHIELD`, `LARP_CORES=smt`, etc.).
    boot_env_mask: AtomicU64,
    boot_env_on: AtomicU64,
}

impl Store {
    const fn new() -> Self {
        Self {
            state: CachePadded128::new(AtomicU64::new(0)),
            ever: CachePadded128::new(AtomicU64::new(0)),
            overridden: AtomicU64::new(0),
            boot_env_mask: AtomicU64::new(0),
            boot_env_on: AtomicU64::new(0),
        }
    }

    #[cfg(test)]
    fn initialize(&self, registry: &Registry) {
        self.boot_env_mask.store(0, Relaxed);
        self.boot_env_on.store(0, Relaxed);
        self.overridden.store(0, Relaxed);
        self.ever.store(0, Relaxed);
        self.state.store(READY | self.values(registry, 0, 0), Relaxed);
    }

    fn initialize_from_env(&self, registry: &Registry) {
        let (env_mask, env_on) = boot_env_seed(registry);
        self.boot_env_mask.store(env_mask, Relaxed);
        self.boot_env_on.store(env_on, Relaxed);
        self.overridden.store(0, Relaxed);
        self.ever.store(0, Relaxed);
        self.state.store(READY | self.values(registry, 0, 0), Relaxed);
    }

    fn values(&self, registry: &Registry, mask: u64, on: u64) -> u64 {
        let env_mask = self.boot_env_mask.load(Relaxed);
        let env_on = self.boot_env_on.load(Relaxed);
        let boot = RUNTIME
            .iter()
            .enumerate()
            .fold(0u64, |bits, (i, &(id, default))| {
                let bit = 1u64 << i;
                let env_default = if env_mask & bit != 0 {
                    env_on & bit != 0
                } else {
                    default
                };
                let effective = registry.named.get(id).copied().unwrap_or(env_default);
                bits | (u64::from(effective) << i)
            });
        (boot & !mask) | on
    }

    #[inline]
    fn consult(&self, bit: u64, state: u64) -> u64 {
        let seen = bit << CONSULTED;
        if state & seen != 0 {
            return state;
        }
        self.consult_cold(bit, state)
    }

    #[cold]
    fn consult_cold(&self, bit: u64, mut state: u64) -> u64 {
        let seen = bit << CONSULTED;
        self.ever.fetch_or(bit, Relaxed);
        loop {
            if state & seen != 0 {
                return state;
            }
            // A first consultation racing a boundary retries against the new word.
            match self
                .state
                .compare_exchange_weak(state, state | seen, Relaxed, Relaxed)
            {
                Ok(_) => return state | seen,
                Err(now) => state = now,
            }
        }
    }

    #[inline]
    fn get(&self, bit: u64, state: u64) -> bool {
        self.consult(bit, state) & bit != 0
    }

    fn replace(&self, registry: &Registry, command: &Command) -> (u64, u64) {
        let next = self.values(registry, command.mask, command.on);
        let old_overridden = self.overridden.swap(command.mask, Relaxed);
        let old_state = self
            .state
            .fetch_update(Relaxed, Relaxed, |old| {
                let new_epoch = (epoch(old) + 1).min(EPOCH_MASK);
                Some(READY | (new_epoch << EPOCH) | next)
            })
            .unwrap();
        self.ever
            .fetch_or((old_state >> CONSULTED) & MASK, Relaxed);
        (old_state, old_overridden)
    }
}

/// A runtime policy's steady path takes one relaxed load (`< 1.5 ns`). Only its
/// first consultation in a measurement window writes the word, with no locks.
pub struct LiveToggle(u64);

impl LiveToggle {
    pub const fn new(policy: Runtime) -> Self {
        Self(1 << policy as u32)
    }

    #[inline]
    pub fn get(&self) -> bool {
        STORE.get(self.0, live_state())
    }

    /// Reads the published value without marking the policy consulted.
    #[inline]
    pub fn peek(&self) -> bool {
        live_state() & self.0 != 0
    }
}

/// Unified zero-lock runtime CPU toggle table (`< 1.5 ns` relaxed-atomic read).
///
/// Consumed by S4 (`placement.rs`, `waits.rs`, `draw.rs`) and ready for Wave 2
/// integration of S1/S2/S3 runtime-safe switches under `live_abba.py --mode live-1s`.
pub struct LiveCpuOpts;

impl LiveCpuOpts {
    /// Current `LARP_LIVE_OPT_FILE` Present-boundary window epoch (1 relaxed load).
    #[inline]
    pub fn epoch() -> u64 {
        live_epoch()
    }

    #[inline]
    pub fn dpc_shield() -> bool {
        DPC_SHIELD_TOGGLE.get()
    }

    #[inline]
    pub fn dpc_shield_peek() -> bool {
        DPC_SHIELD_TOGGLE.peek()
    }

    #[inline]
    pub fn cores_smt() -> bool {
        CORES_SMT_TOGGLE.get()
    }

    #[inline]
    pub fn cores_smt_peek() -> bool {
        CORES_SMT_TOGGLE.peek()
    }

    #[inline]
    pub fn wait_spin() -> bool {
        WAIT_SPIN_TOGGLE.get()
    }

    #[inline]
    pub fn transient_sleep_yield() -> bool {
        TRANSIENT_SLEEP_TOGGLE.get()
    }

    #[inline]
    pub fn built_evict_16() -> bool {
        BUILT_EVICT_16_TOGGLE.get()
    }

    #[inline]
    pub fn copy_slabs() -> bool {
        COPY_SLABS_TOGGLE.get()
    }

    #[inline]
    pub fn owned_slabs() -> bool {
        OWNED_SLABS_TOGGLE.get()
    }

    #[inline]
    pub fn buffer_ahead() -> bool {
        BUFFER_AHEAD_TOGGLE.get()
    }

    #[inline]
    pub fn safecopy_fast() -> bool {
        SAFECOPY_FAST_TOGGLE.get()
    }

    #[inline]
    pub fn copy_spans_fast() -> bool {
        COPY_SPANS_FAST_TOGGLE.get()
    }

    #[inline]
    pub fn com_qi_cache() -> bool {
        COM_QI_CACHE_TOGGLE.get()
    }

    #[inline]
    pub fn sound_mmcss() -> bool {
        SOUND_MMCSS_TOGGLE.get()
    }

    #[inline]
    pub fn dstorage_nopoll() -> bool {
        DSTORAGE_NOPOLL_TOGGLE.get()
    }

    #[inline]
    pub fn placement() -> bool {
        PLACEMENT_TOGGLE.get()
    }
}

#[inline]
fn live_state() -> u64 {
    let state = STORE.state.load(Relaxed);
    if state & READY == 0 { cold_state() } else { state }
}

#[cold]
fn cold_state() -> u64 {
    global();
    STORE.state.load(Relaxed)
}

/// Monotonic Present-boundary command epoch (`0` before the first live command).
#[inline]
pub fn live_epoch() -> u64 {
    epoch(live_state())
}

#[inline]
pub fn pso_bank_b() -> bool {
    BANK.get()
}

pub fn pso_bank_b_published() -> bool {
    live_state() & BANK.0 != 0
}

/// Replace all live overrides with this command. Missing IDs use boot values.
#[derive(Debug)]
pub struct Command {
    pub window_id: u64,
    mask: u64,
    on: u64,
}

impl Command {
    /// Two UTF-8 lines: `window_id=<positive u64>` and `opts=ID=0|1[,ID=0|1...]`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut lines = text.trim_start_matches('\u{feff}').trim().lines();
        let window_id = lines
            .next()
            .and_then(|line| line.strip_prefix("window_id="))
            .and_then(|id| id.parse::<u64>().ok())
            .filter(|&id| id > 0)
            .ok_or("expected window_id=<positive integer>")?;
        let spec = lines
            .next()
            .and_then(|line| line.strip_prefix("opts="))
            .filter(|_| lines.next().is_none())
            .ok_or("expected one opts= line")?;
        let mut command = Self {
            window_id,
            mask: 0,
            on: 0,
        };
        for (id, on) in parse(spec).map_err(|e| e.replace(super::ENV, "opts"))? {
            let i = resolve_runtime_index(&id)
                .ok_or_else(|| format!("{id} is startup-only or unknown"))?;
            let bit = 1u64 << i;
            if command.mask & bit != 0 {
                return Err(format!("opts: `{}` is named twice", RUNTIME[i].0));
            }
            command.mask |= bit;
            command.on |= u64::from(on) << i;
        }
        Ok(command)
    }

    pub fn pso_bank_b(&self) -> Option<bool> {
        (self.mask & BANK.0 != 0).then_some(self.on & BANK.0 != 0)
    }
}

/// The exact consultation state that stood just before a boundary update.
/// Startup-only entries retain their boot-lifetime consultation.
pub struct WindowOpts {
    pub epoch: u64,
    pub entries: Vec<Entry>,
}

/// Applies a command at a Present boundary and returns the preceding window.
pub fn apply(command: &Command) -> WindowOpts {
    let registry = global();
    let (old_state, old_overridden) = STORE.replace(registry, command);
    let consulted_bits = (old_state >> CONSULTED) & MASK;
    WindowOpts {
        epoch: epoch(old_state),
        entries: entries(registry, old_state, consulted_bits, old_overridden, consulted_bits).entries,
    }
}

/// Ends a measurement window while keeping its overrides and CPU policy.
pub fn close_window() -> WindowOpts {
    let registry = global();
    let old_overridden = STORE.overridden.load(Relaxed);
    let old_state = STORE.state.fetch_and(!(MASK << CONSULTED), Relaxed);
    let consulted_bits = (old_state >> CONSULTED) & MASK;
    STORE.ever.fetch_or(consulted_bits, Relaxed);
    WindowOpts {
        epoch: epoch(old_state),
        entries: entries(registry, old_state, consulted_bits, old_overridden, consulted_bits).entries,
    }
}

pub(super) fn initialize(registry: &Registry) {
    STORE.initialize_from_env(registry);
}

pub(super) fn snapshot(registry: &Registry) -> Snapshot {
    let state = STORE.state.load(Relaxed);
    let ever = STORE.ever.load(Relaxed) | ((state >> CONSULTED) & MASK);
    let overridden = STORE.overridden.load(Relaxed);
    entries(registry, state, ever, overridden, ever)
}

fn entries(
    registry: &Registry,
    state: u64,
    consulted_mask: u64,
    overridden_mask: u64,
    ever_mask: u64,
) -> Snapshot {
    let mut snapshot = registry.snapshot();
    for (i, &(id, _)) in RUNTIME.iter().enumerate() {
        let bit = 1u64 << i;
        let consulted = consulted_mask & bit != 0;
        let overridden = overridden_mask & bit != 0;
        let on = state & bit != 0;
        match snapshot.entries.binary_search_by(|e| e.id.as_str().cmp(id)) {
            Ok(idx) => {
                let entry = &mut snapshot.entries[idx];
                entry.on = on;
                entry.consulted = consulted;
                if overridden {
                    entry.source = Source::Live;
                }
            }
            Err(idx) if consulted || overridden || ever_mask & bit != 0 => {
                let source = if overridden {
                    Source::Live
                } else {
                    Source::Default
                };
                snapshot.entries.insert(
                    idx,
                    Entry {
                        id: id.to_owned(),
                        on,
                        source,
                        consulted,
                    },
                );
            }
            Err(_) => {}
        }
    }
    snapshot
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNLOCK: u64 = LiveToggle::new(Runtime::UnlockFps).0;

    fn now(store: &Store) -> u64 {
        store.state.load(Relaxed)
    }

    fn command(text: &str) -> Command {
        Command::parse(text).unwrap()
    }

    fn window_entries(boot: &Registry, state: u64, overridden: u64) -> Snapshot {
        let consulted = (state >> CONSULTED) & MASK;
        entries(boot, state, consulted, overridden, consulted)
    }

    fn ever_entries(boot: &Registry, store: &Store) -> Snapshot {
        let state = now(store);
        let ever = store.ever.load(Relaxed) | ((state >> CONSULTED) & MASK);
        let overridden = store.overridden.load(Relaxed);
        entries(boot, state, ever, overridden, ever)
    }

    #[test]
    fn reload_clears_omitted_overrides_and_preserves_boot_values() {
        let boot = Registry::new("W2-UNLOCK-FPS=1,LARP-PSO-BANK=0");
        let store = Store::new();
        store.initialize(&boot);
        assert!(store.get(UNLOCK, now(&store)));
        assert!(!store.get(BANK.0, now(&store)));
        store.replace(&boot, &command("window_id=1\nopts=W2-UNLOCK-FPS=0,LARP-PSO-BANK=1"));
        assert!(!store.get(UNLOCK, now(&store)));
        assert!(store.get(BANK.0, now(&store)));
        store.replace(&boot, &command("\u{feff}window_id=2\r\nopts=\r\n"));
        assert!(store.get(UNLOCK, now(&store)));
        assert!(!store.get(BANK.0, now(&store)));
    }

    #[test]
    fn an_old_reader_retries_and_consults_the_new_window() {
        let boot = Registry::new("LARP-PSO-BANK=0,W2-WATCH-FAST=1");
        boot.enabled("W2-WATCH-FAST", false);
        let store = Store::new();
        store.initialize(&boot);
        let stale = now(&store);
        assert!(!store.get(BANK.0, stale));
        let (old_state, old_ovr) = store.replace(
            &boot,
            &command("window_id=1\nopts=LARP-PSO-BANK=1,W2-UNLOCK-FPS=1"),
        );
        let old = window_entries(&boot, old_state, old_ovr);
        assert_eq!(old.entries[0].id, PSO_BANK);
        assert!(old.entries[0].consulted);
        assert!(old.entries[1].consulted);
        let new = window_entries(&boot, now(&store), store.overridden.load(Relaxed));
        assert!(!new.entries[0].consulted);
        assert_eq!(new.entries[0].source, Source::Live);
        assert!(!new.entries[1].consulted);
        assert!(new.entries[2].consulted);
        assert!(store.get(BANK.0, stale));
        let new = window_entries(&boot, now(&store), store.overridden.load(Relaxed));
        assert!(new.entries[0].consulted);
        assert!(!new.entries[1].consulted);
    }

    #[test]
    fn the_bank_changes_only_when_a_boundary_publishes_a_command() {
        let boot = Registry::new("");
        let store = Store::new();
        store.initialize(&boot);
        let flip = command("window_id=1\nopts=LARP-PSO-BANK=1");
        assert_eq!(flip.pso_bank_b(), Some(true));
        assert_eq!(epoch(now(&store)), 0);
        for _ in 0..3 {
            assert!(!store.get(BANK.0, now(&store)));
        }
        store.replace(&boot, &flip);
        assert_eq!(epoch(now(&store)), 1);
        for _ in 0..3 {
            assert!(store.get(BANK.0, now(&store)));
        }
        let back = command("window_id=2\nopts=LARP-PSO-BANK=0");
        assert_eq!(back.pso_bank_b(), Some(false));
        store.replace(&boot, &back);
        assert_eq!(epoch(now(&store)), 2);
        assert!(!store.get(BANK.0, now(&store)));
        assert_eq!(command("window_id=3\nopts=W2-UNLOCK-FPS=1").pso_bank_b(), None);
    }

    #[test]
    fn a_bank_nothing_consulted_is_listed_as_on_and_not_consulted() {
        let boot = Registry::new("");
        let store = Store::new();
        store.initialize(&boot);
        assert_eq!(ever_entries(&boot, &store).entries, []);
        store.replace(&boot, &command("window_id=1\nopts=LARP-PSO-BANK=1"));
        let (window, ovr) = store.replace(&boot, &command("window_id=2\nopts=LARP-PSO-BANK=1"));
        let listed = window_entries(&boot, window, ovr).entries;
        assert_eq!(
            listed,
            [Entry { id: PSO_BANK.to_owned(), on: true, source: Source::Live, consulted: false }]
        );
    }

    #[test]
    fn a_default_run_lists_only_what_it_consulted() {
        let boot = Registry::new("");
        let store = Store::new();
        store.initialize(&boot);
        let expected_defaults = RUNTIME
            .iter()
            .enumerate()
            .fold(0u64, |acc, (i, &(_, d))| acc | (u64::from(d) << i));
        assert_eq!(now(&store), READY | expected_defaults);
        assert!(store.get(UNLOCK, now(&store)));
        assert_eq!(
            ever_entries(&boot, &store).entries,
            [Entry { id: "W2-UNLOCK-FPS".to_owned(), on: true, source: Source::Default, consulted: true }]
        );
    }

    #[test]
    fn cpu_live_switches_and_env_aliases_hot_swap_cleanly_over_many_windows() {
        let boot = Registry::new("");
        let store = Store::new();
        store.initialize(&boot);
        let dpc = DPC_SHIELD_TOGGLE.0;
        let smt = CORES_SMT_TOGGLE.0;
        let spin = WAIT_SPIN_TOGGLE.0;
        assert!(!store.get(dpc, now(&store)));
        assert!(!store.get(smt, now(&store)));
        assert!(!store.get(spin, now(&store)));

        // Both canonical IDs and LARP_* env-style aliases parse and toggle atomically.
        store.replace(
            &boot,
            &command("window_id=1\nopts=LARP_DPC_SHIELD=1,LARP_CORES=1,LARP_WAIT_SPIN_US=1"),
        );
        assert!(store.get(dpc, now(&store)));
        assert!(store.get(smt, now(&store)));
        assert!(store.get(spin, now(&store)));
        assert_eq!(epoch(now(&store)), 1);

        // Run 200 simulated 1-second ABBA flips (> 127, proving wide epoch field never saturates).
        for w in 2..=201 {
            let v = u64::from(w % 2 == 1);
            let cmd = command(&format!(
                "window_id={w}\nopts=LARP-DPC-SHIELD={v},LARP-CORES-SMT={v},W7-BUILT-EVICT-16={v}"
            ));
            store.replace(&boot, &cmd);
            assert_eq!(epoch(now(&store)), w);
            assert_eq!(store.get(dpc, now(&store)), v == 1);
            assert_eq!(store.get(smt, now(&store)), v == 1);
            assert_eq!(store.get(BUILT_EVICT_16_TOGGLE.0, now(&store)), v == 1);
        }
    }

    fn boot_values(env: &[(&str, &str)], spec: &str) -> u64 {
        let registry = Registry::new(spec);
        let (mask, on) = boot_seed(
            |name| env.iter().find(|(k, _)| *k == name).map(|(_, v)| std::ffi::OsString::from(v)),
            &registry,
        );
        let store = Store::new();
        store.boot_env_mask.store(mask, Relaxed);
        store.boot_env_on.store(on, Relaxed);
        store.values(&registry, 0, 0)
    }

    fn on(values: u64, policy: Runtime) -> bool {
        values & 1 << policy as u32 != 0
    }

    #[test]
    fn wave_two_slots_start_where_their_owners_boot_switches_put_them() {
        let unset = boot_values(&[], "");
        assert!(!on(unset, Runtime::CopySlabs));
        assert!(!on(unset, Runtime::OwnedSlabs));
        assert!(!on(unset, Runtime::BufferAhead));
        assert!(!on(unset, Runtime::SoundMmcss));
        assert!(!on(unset, Runtime::DstorageNopoll));
        assert!(on(unset, Runtime::SafecopyFast));

        let asked = boot_values(
            &[("LARP_COPY_SLABS", "1"), ("LARP_BUFFER_AHEAD", "on"), ("LARP_SOUND_MMCSS", "pro")],
            "W5-DSTORAGE-NOPOLL=1,W6-SAFECOPY-FAST=0",
        );
        assert!(on(asked, Runtime::CopySlabs));
        assert!(on(asked, Runtime::BufferAhead));
        assert!(on(boot_values(&[("LARP_BUFFER_AHEAD", " ON ")], ""), Runtime::BufferAhead));
        assert!(!on(boot_values(&[("LARP_BUFFER_AHEAD", "0")], ""), Runtime::BufferAhead));
        assert!(on(asked, Runtime::SoundMmcss));
        assert!(on(asked, Runtime::DstorageNopoll));
        assert!(!on(asked, Runtime::SafecopyFast));

        let not_on = boot_values(
            &[("LARP_COPY_SLABS", "report"), ("LARP_SOUND_MMCSS", "off"), ("LARP_DSTORAGE_NOPOLL", "0")],
            "",
        );
        assert!(!on(not_on, Runtime::CopySlabs));
        assert!(on(boot_values(&[("LARP_COPY_SLABS", " Verify ")], ""), Runtime::CopySlabs));
        assert!(on(boot_values(&[("LARP_OWNED_SLABS", " Verify ")], ""), Runtime::OwnedSlabs));
        assert!(!on(boot_values(&[("LARP_OWNED_SLABS", "report")], ""), Runtime::OwnedSlabs));
        assert!(!on(not_on, Runtime::SoundMmcss));
        assert!(!on(not_on, Runtime::DstorageNopoll));
        assert!(on(boot_values(&[("LARP_DSTORAGE_NOPOLL", "1")], "W5-DSTORAGE-NOPOLL=0"), Runtime::DstorageNopoll));
        assert!(!on(boot_values(&[("LARP_DSTORAGE_NOPOLL", "yes")], ""), Runtime::DstorageNopoll));
    }

    #[test]
    fn cpu_policies_keep_their_startup_switch_seeds() {
        let unset = boot_values(&[], "");
        assert!(!on(unset, Runtime::DpcShield));
        assert!(!on(unset, Runtime::CoresSmt));
        assert!(!on(unset, Runtime::WaitSpin));
        assert!(!on(unset, Runtime::TransientSleepYield));
        assert!(on(unset, Runtime::BuiltEvict16));
        let asked = boot_values(
            &[
                ("LARP_DPC_SHIELD", "1"),
                ("LARP_CORES", " SMT "),
                ("LARP_WAIT_SPIN_US", "15"),
                ("LARP_TRANSIENT_SLEEP_YIELD", "on"),
                ("LARP_BUILT_EVICT_16", "0"),
            ],
            "",
        );
        assert!(on(asked, Runtime::DpcShield));
        assert!(on(asked, Runtime::CoresSmt));
        assert!(on(asked, Runtime::WaitSpin));
        assert!(on(asked, Runtime::TransientSleepYield));
        assert!(!on(asked, Runtime::BuiltEvict16));
        assert!(!on(boot_values(&[("LARP_CORES", "fast"), ("LARP_WAIT_SPIN_US", "0")], ""), Runtime::CoresSmt));
    }

    #[test]
    fn placement_starts_off_unless_its_switch_turns_it_on() {
        assert!(!on(boot_values(&[], ""), Runtime::Placement));
        assert!(!on(boot_values(&[("LARP_CORES", "fast")], ""), Runtime::Placement));
        assert!(!on(boot_values(&[("LARP_CORES", "smt")], ""), Runtime::Placement));
        assert!(!on(boot_values(&[("LARP_CORES", " Free ")], ""), Runtime::Placement));
        assert!(!on(boot_values(&[("LARP_PLACEMENT", "0")], ""), Runtime::Placement));
        assert!(on(boot_values(&[("LARP_PLACEMENT", "1"), ("LARP_CORES", "free")], ""), Runtime::Placement));
        let boot = Registry::new("");
        let store = Store::new();
        store.initialize(&boot);
        assert!(!store.get(PLACEMENT_TOGGLE.0, now(&store)));
        store.replace(&boot, &command("window_id=1\nopts=LARP-PLACEMENT=1"));
        assert!(store.get(PLACEMENT_TOGGLE.0, now(&store)));
        store.replace(&boot, &command("window_id=2\nopts=LARP_PLACEMENT=0"));
        assert!(!store.get(PLACEMENT_TOGGLE.0, now(&store)));
    }

    #[test]
    fn a_bad_command_is_rejected_atomically() {
        for text in [
            "window_id=0\nopts=",
            "window_id=1",
            "window_id=1\nopts=\nextra",
            "window_id=1\nopts=W2-WATCH-FAST=1",
            "window_id=1\nopts=LARP-PSO-BANK=1,typo=0",
            "window_id=1\nopts=LARP-PSO-BANK=1,LARP-PSO-BANK=0",
            "window_id=1\nopts=LARP-DPC-SHIELD=1,LARP_DPC_SHIELD=0",
            "window_id=1\nopts=W2-UNLOCK-FPS=ON",
            "window_id=1\nopts=LARP-PSO-BANK=2",
        ] {
            assert!(Command::parse(text).is_err(), "{text}");
        }
    }
}
