use std::collections::BTreeMap;

mod live;
pub use live::{
    BUILT_EVICT_16_ID, CORES_SMT_ID, Command, DPC_SHIELD_ID, LIVE_FILE_ENV, LiveCpuOpts, LiveToggle, PLACEMENT_ID, PSO_BANK,
    RUNTIME, Runtime, TRANSIENT_SLEEP_YIELD_ID, WAIT_SPIN_ID, WindowOpts, apply, close_window, live_epoch, pso_bank_b,
    pso_bank_b_published,
};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

/// The variable holding the toggles: comma-separated `ID=0|1`.
pub const ENV: &str = "LARP_OPT_ACTIVE";

/// Where a toggle's value came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Env,
    Live,
    Default,
}

/// One toggle as a run saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub on: bool,
    pub source: Source,
    /// Whether any code asked for this toggle; an `Env` entry never asked for changes nothing.
    pub consulted: bool,
}

/// Every toggle named in the environment or asked for by code, sorted by id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub spec: String,
    pub error: Option<String>,
    pub entries: Vec<Entry>,
}

/// Parses `ID=0|1[,ID=0|1...]`; an empty spec names no toggle, and any malformed or repeated entry is an error.
pub fn parse(spec: &str) -> Result<BTreeMap<String, bool>, String> {
    let mut named = BTreeMap::new();
    if spec.trim().is_empty() {
        return Ok(named);
    }
    for entry in spec.split(',') {
        let entry = entry.trim();
        let (id, value) = entry.split_once('=').ok_or_else(|| format!("{ENV}: `{entry}` is not ID=0|1"))?;
        let (id, value) = (id.trim(), value.trim());
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')) {
            return Err(format!("{ENV}: `{entry}` has no usable id (letters, digits, `-`, `_`, `.`)"));
        }
        let on = match value {
            "0" => false,
            "1" => true,
            _ => return Err(format!("{ENV}: `{entry}` must end in =0 or =1")),
        };
        if named.insert(id.to_owned(), on).is_some() {
            return Err(format!("{ENV}: `{id}` is named twice"));
        }
    }
    Ok(named)
}

/// Whether a switch variable's value turns it on: exactly `1`.
pub fn is_on(value: Option<&str>) -> bool {
    value == Some("1")
}

/// Whether the environment variable `name` is exactly `1`.
pub fn env_on(name: &str) -> bool {
    is_on(std::env::var(name).ok().as_deref())
}

/// A set of toggles: those a spec named, and the defaults code asked with.
#[derive(Debug, Default)]
pub struct Registry {
    spec: String,
    error: Option<String>,
    named: BTreeMap<String, bool>,
    asked: Mutex<BTreeMap<String, bool>>,
}

impl Registry {
    /// A registry for `spec`; a malformed spec names no toggle and is kept as the error.
    pub fn new(spec: &str) -> Self {
        let (named, error) = match parse(spec) {
            Ok(named) => (named, None),
            Err(error) => (BTreeMap::new(), Some(error)),
        };
        Registry { spec: spec.to_owned(), error, named, asked: Mutex::default() }
    }

    /// Why the spec was refused, if it was.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// The spec's value for `id`, else `default`.
    pub fn enabled(&self, id: &str, default: bool) -> bool {
        self.asked.lock().unwrap_or_else(|e| e.into_inner()).entry(id.to_owned()).or_insert(default);
        self.named.get(id).copied().unwrap_or(default)
    }

    pub fn snapshot(&self) -> Snapshot {
        let asked = self.asked.lock().unwrap_or_else(|e| e.into_inner());
        let from_env = self.named.iter().map(|(id, &on)| Entry {
            id: id.clone(),
            on,
            source: Source::Env,
            consulted: asked.contains_key(id),
        });
        let from_default = asked.iter().filter(|(id, _)| !self.named.contains_key(*id)).map(|(id, &on)| Entry {
            id: id.clone(),
            on,
            source: Source::Default,
            consulted: true,
        });
        let mut entries: Vec<Entry> = from_env.chain(from_default).collect();
        entries.sort_by(|a, b| a.id.cmp(&b.id));
        Snapshot { spec: self.spec.clone(), error: self.error.clone(), entries }
    }
}

static GLOBAL: OnceLock<Registry> = OnceLock::new();

fn global() -> &'static Registry {
    GLOBAL.get_or_init(|| {
        let registry = Registry::new(&std::env::var(ENV).unwrap_or_default());
        live::initialize(&registry);
        registry
    })
}

/// Reads `LARP_OPT_ACTIVE` once; call at startup so a malformed spec stops the run.
pub fn init() -> Result<(), String> {
    global().error().map_or(Ok(()), |error| Err(error.to_owned()))
}

/// Whether optimization `id` is on in this process: `LARP_OPT_ACTIVE`'s value for it, else `default`.
/// Takes a lock, so a hot path asks once through a [`Toggle`].
pub fn enabled(id: &str, default: bool) -> bool {
    global().enabled(id, default)
}

/// Every toggle of this process with its effective value.
pub fn snapshot() -> Snapshot {
    live::snapshot(global())
}

const UNREAD: u8 = 0;
const OFF: u8 = 1;
const ON: u8 = 2;

/// A toggle for a hot path: resolved on first use, then one relaxed load.
pub struct Toggle {
    id: &'static str,
    default: bool,
    state: AtomicU8,
}

impl Toggle {
    pub const fn new(id: &'static str, default: bool) -> Self {
        Toggle { id, default, state: AtomicU8::new(UNREAD) }
    }

    #[inline]
    pub fn get(&self) -> bool {
        match self.state.load(Ordering::Relaxed) {
            ON => true,
            OFF => false,
            _ => self.resolve(global()),
        }
    }

    #[cold]
    fn resolve(&self, registry: &Registry) -> bool {
        let on = registry.enabled(self.id, self.default);
        self.state.store(if on { ON } else { OFF }, Ordering::Relaxed);
        on
    }
}

/// Whether `W5-LOCK-SHARD` (sharded heapfeed writer queues and sharded
/// global-table slow-path binds) is enabled. Startup-only (`LARP_OPT_ACTIVE`).
#[inline]
pub fn lock_shard_enabled() -> bool {
    static ENABLED: Toggle = Toggle::new("W5-LOCK-SHARD", true);
    ENABLED.get()
}

/// Whether `W5-SUBRENDER-PRIO` (elevate subrender recording workers and render
/// coordinator above guest job workers) is enabled. Startup-only (`LARP_OPT_ACTIVE`).
#[inline]
pub fn subrender_prio_enabled() -> bool {
    static ENABLED: Toggle = Toggle::new("W5-SUBRENDER-PRIO", true);
    ENABLED.get()
}

/// Whether `W5-LPT-PHASE0X4E` (ready-first bounded-LPT subrender scheduling
/// and deferred worker wakes) is enabled. Startup-only (`LARP_OPT_ACTIVE`).
#[inline]
pub fn lpt_phase0x4e_enabled() -> bool {
    static ENABLED: Toggle = Toggle::new("W5-LPT-PHASE0X4E", false);
    ENABLED.get()
}

/// Whether `W5-TTAS-SPINFIX` (TTAS critical-section lock, MPMC pop pause, and
/// DIV-free frameheap bump) is enabled. Startup-only (`LARP_OPT_ACTIVE`).
#[inline]
pub fn ttas_spinfix_enabled() -> bool {
    static ENABLED: Toggle = Toggle::new("W5-TTAS-SPINFIX", true);
    ENABLED.get()
}

/// Whether `W6-MESH-F16-INTRINSIC-SRAM` (native SM 6.6 `fptrunc` f16 packing,
/// pack/unpack round-trip elimination, and native 16-bit inter-stage signatures)
/// is enabled. Startup-only (`LARP_OPT_ACTIVE`).
#[inline]
pub fn mesh_f16_intrinsic_sram_enabled() -> bool {
    static ENABLED: Toggle = Toggle::new("W6-MESH-F16-INTRINSIC-SRAM", true);
    ENABLED.get()
}

/// Whether `W5-RAYQUERY-DEAD-LDS` (stripping unread/write-only or bounded
/// leftover `groupshared` / `addrspace(3)` allocations in compute shaders)
/// is enabled. Startup-only (`LARP_OPT_ACTIVE`).
pub fn rayquery_dead_lds_enabled() -> bool {
    static ENABLED: Toggle = Toggle::new("W5-RAYQUERY-DEAD-LDS", true);
    ENABLED.get()
}

/// Whether `W5-T253-BYPASS` (sinking `t253` `SLOT_SHIFTS` rawBufferLoad chains
/// into a `!in_heap` conditional branch) is enabled. Startup-only (`LARP_OPT_ACTIVE`).
pub fn t253_bypass_enabled() -> bool {
    static ENABLED: Toggle = Toggle::new("W5-T253-BYPASS", false);
    ENABLED.get()
}

/// Whether `W5-WAVE-ID-FAST` (deterministic `SV_GroupIndex & ~31u` Wave32 `wave_base`
/// prologue in place of LDS `atomicrmw`) is enabled. Startup-only (`LARP_OPT_ACTIVE`).
pub fn w5_wave_id_fast_enabled() -> bool {
    static ENABLED: Toggle = Toggle::new("W5-WAVE-ID-FAST", false);
    ENABLED.get()
}

/// Whether `W5-E2-LDS-PRELOAD` (cooperative SM120 LDS preload of loop-uniform
/// buffer loads) is enabled. Startup-only (`LARP_OPT_ACTIVE`).
pub fn w5_e2_lds_preload_enabled() -> bool {
    static ENABLED: Toggle = Toggle::new("W5-E2-LDS-PRELOAD", true);
    ENABLED.get()
}

/// Whether `W5-E3-STRIPPED-GONE` (generalized `ir::with_gone(true)` on stripped
/// Wave64 compute skips) is enabled. Startup-only (`LARP_OPT_ACTIVE`).
pub fn w5_e3_stripped_gone_enabled() -> bool {
    static ENABLED: Toggle = Toggle::new("W5-E3-STRIPPED-GONE", false);
    ENABLED.get()
}

/// Whether `W5-MESH-ALLOC-V2` (zero-LDS/zero-barrier group-uniform mesh output
/// count lowering, post-election loop support, and `prims == 0` fast-exit) is
/// enabled. Startup-only (`LARP_OPT_ACTIVE`).
pub fn mesh_alloc_v2_enabled() -> bool {
    static ENABLED: Toggle = Toggle::new("W5-MESH-ALLOC-V2", false);
    ENABLED.get()
}

/// Whether `W4-MESH-FP16-IO` (native 16-bit inter-stage signature elements and
/// direct 16-bit attribute loads/stores) is enabled. Startup-only (`LARP_OPT_ACTIVE`).
pub fn mesh_fp16_io_enabled() -> bool {
    static ENABLED: Toggle = Toggle::new("W4-MESH-FP16-IO", false);
    ENABLED.get()
}

/// Whether `W7-BARRIER-MERGE-ADJACENT` (coalescing consecutive enhanced
/// `Barrier()` calls on the same command list with zero intervening GPU work)
/// is enabled. Startup-only (`LARP_OPT_ACTIVE`).
#[inline]
pub fn barrier_merge_adjacent_enabled() -> bool {
    static ENABLED: Toggle = Toggle::new("W7-BARRIER-MERGE-ADJACENT", false);
    ENABLED.get()
}

/// Whether `W7-BARRIER-DROP-ALLBUF-PROBE` (**diagnostic/timing-only ceiling probe**:
/// drops title enhanced barrier calls whose entries are exclusively pure buffer
/// barriers with known backing and no indirect/RT/global fallback) is enabled.
/// Startup-only (`LARP_OPT_ACTIVE`).
#[inline]
pub fn barrier_drop_allbuf_probe_enabled() -> bool {
    static ENABLED: Toggle = Toggle::new("W7-BARRIER-DROP-ALLBUF-PROBE", false);
    ENABLED.get()
}

/// Whether `W7-INDIRECT-NOSPLIT` (skipping `bound_split` clamp + global
/// `ClampAfter` barrier + split executions for `OVER` indirect dispatches whose
/// live dimensions are provably <= 65,535 groups) is enabled. Startup-only (`LARP_OPT_ACTIVE`).
#[inline]
pub fn indirect_nosplit_enabled() -> bool {
    static ENABLED: Toggle = Toggle::new("W7-INDIRECT-NOSPLIT", true);
    ENABLED.get()
}

/// Whether `W4-FAST-MATH` (export-reaching relaxed FP flags and guard removal
/// on graphics stages Ms/Vs/Ps) is enabled. Startup-only (`LARP_OPT_ACTIVE`).
#[inline]
pub fn fast_math_enabled() -> bool {
    static ENABLED: Toggle = Toggle::new("W4-FAST-MATH", false);
    ENABLED.get()
}

/// Whether `W7-CS-BARRIER-TGSM` (compute shader UAV `s_barrier` emits group-scope
/// `1|4|8` instead of device-scope `1|2|8`) is enabled. Startup-only (`LARP_OPT_ACTIVE`).
#[inline]
pub fn cs_barrier_tgsm_enabled() -> bool {
    static ENABLED: Toggle = Toggle::new("W7-CS-BARRIER-TGSM", false);
    ENABLED.get()
}

/// Whether `LARP_BIN_OCCUPANCY=1` (lightweight 1-in-30 frame indirect compute
/// dispatch group-count histogram: 0 vs 1..4 vs >4 groups) is enabled.
#[inline]
pub fn bin_occupancy_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| env_on("LARP_BIN_OCCUPANCY"))
}

/// Whether the DLSS reactive-water hook and bias mask are enabled by the startup setting.
pub fn reactive_water_enabled(value: Option<&str>) -> bool {
    value.map(str::trim).is_none_or(|v| v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on"))
}

// The Wave 10 shader getters resolve the same startup values and apply bank-local overrides.
const W10_TRANSLATOR_DEFAULTS: [(&str, bool); 8] = [
    ("W10-PR3260", true),
    ("W10-PR3854-LINEAR-ATLAS", false),
    ("W10-MESH-DYN-COUNTS", false),
    ("W10-PR3908", false),
    ("W10-PR3510", false),
    ("W10-PR3883", false),
    ("W10-PR3887", false),
    ("W10-PR3825", false),
];

/// Consults all startup-registered toggles so `opts::snapshot()` lists them.
pub fn consult_registered() {
    let _ = (
        lock_shard_enabled(),
        subrender_prio_enabled(),
        lpt_phase0x4e_enabled(),
        ttas_spinfix_enabled(),
        mesh_f16_intrinsic_sram_enabled(),
        rayquery_dead_lds_enabled(),
        t253_bypass_enabled(),
        w5_wave_id_fast_enabled(),
        w5_e2_lds_preload_enabled(),
        w5_e3_stripped_gone_enabled(),
        mesh_alloc_v2_enabled(),
        mesh_fp16_io_enabled(),
        barrier_merge_adjacent_enabled(),
        barrier_drop_allbuf_probe_enabled(),
        indirect_nosplit_enabled(),
        fast_math_enabled(),
        cs_barrier_tgsm_enabled(),
    );
    let registry = global();
    for (id, default) in W10_TRANSLATOR_DEFAULTS {
        registry.enabled(id, default);
    }
}

/// Parses an explicit boolean environment toggle (`1|on|true|yes` => `Some(true)`,
/// `0|off|false|no` => `Some(false)`, unset/empty/unrecognized => `None`).
pub fn parse_bool_toggle(value: Option<&str>) -> Option<bool> {
    let v = value?.trim();
    if v.is_empty() {
        return None;
    }
    if v.eq_ignore_ascii_case("1")
        || v.eq_ignore_ascii_case("on")
        || v.eq_ignore_ascii_case("true")
        || v.eq_ignore_ascii_case("yes")
    {
        Some(true)
    } else if v.eq_ignore_ascii_case("0")
        || v.eq_ignore_ascii_case("off")
        || v.eq_ignore_ascii_case("false")
        || v.eq_ignore_ascii_case("no")
    {
        Some(false)
    } else {
        None
    }
}

/// Resolves an individual sub-toggle (`sub_val`) that inherits a master toggle
/// (`master_val`), defaulting to `false` when both are unset. An explicit
/// `sub_val` (`0`/`off` or `1`/`on`) always overrides `master_val`.
pub fn resolve_sub_toggle(sub_val: Option<&str>, master_val: Option<&str>) -> bool {
    parse_bool_toggle(sub_val)
        .or_else(|| parse_bool_toggle(master_val))
        .unwrap_or(false)
}

/// Master toggle `LARP_W10_CPU_SPIKE_FIX` (default OFF): enables the PR A
/// CPU-spike / GPU-drop fix bundle (4-tier priority pyramid, Windows 11 EcoQoS,
/// DirectStorage worker cap + bounded wake, and `<= 16`-LP subrender/pipeline
/// worker caps) together for clean A/B scoring on the same binary.
#[inline]
pub fn w10_cpu_spike_fix_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        parse_bool_toggle(std::env::var("LARP_W10_CPU_SPIKE_FIX").ok().as_deref()).unwrap_or(false)
    })
}

/// The W10 bundle a run asked for: `LARP_W10_CPU_SPIKE_FIX=1` selects the full
/// bundle; otherwise `BgTame` is on by default unless `LARP_W10_BG_TAME=0|off|false|no`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum W10Bundle {
    Off,
    SpikeFix,
    BgTame,
}

/// Resolves [`W10Bundle`] from raw `LARP_W10_CPU_SPIKE_FIX` and `LARP_W10_BG_TAME` values.
/// Defaults to [`W10Bundle::BgTame`] when both are unset.
pub fn resolve_w10_bundle(spike_fix: Option<&str>, bg_tame: Option<&str>) -> W10Bundle {
    if parse_bool_toggle(spike_fix) == Some(true) {
        W10Bundle::SpikeFix
    } else if parse_bool_toggle(bg_tame) == Some(false) {
        W10Bundle::Off
    } else {
        W10Bundle::BgTame
    }
}

/// The process-wide [`W10Bundle`], read once from the environment.
pub fn w10_bundle() -> W10Bundle {
    static BUNDLE: OnceLock<W10Bundle> = OnceLock::new();
    *BUNDLE.get_or_init(|| {
        resolve_w10_bundle(
            std::env::var("LARP_W10_CPU_SPIKE_FIX").ok().as_deref(),
            std::env::var("LARP_W10_BG_TAME").ok().as_deref(),
        )
    })
}

/// Resolves a background-taming sub-toggle: an explicit `sub_val` wins, else either bundle turns it on.
pub fn resolve_bundle_sub_toggle(sub_val: Option<&str>, bundle: W10Bundle) -> bool {
    parse_bool_toggle(sub_val).unwrap_or(bundle != W10Bundle::Off)
}

/// Host thread priority mapping chosen by `LARP_PRIO_PYRAMID` / `LARP_BG_TAME_PRIO` and the W10 bundle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrioMode {
    Legacy,
    Pyramid,
    BgTame,
}

impl PrioMode {
    /// Short name used in startup logs.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Legacy => "legacy",
            Self::Pyramid => "pyramid",
            Self::BgTame => "bg_tame",
        }
    }
}

/// Resolves [`PrioMode`]; `LARP_PRIO_PYRAMID=bg|1|0` wins over `LARP_BG_TAME_PRIO`, which wins over the bundle.
pub fn resolve_prio_mode(pyramid: Option<&str>, bg_tame_prio: Option<&str>, bundle: W10Bundle) -> PrioMode {
    if pyramid.is_some_and(|v| v.trim().eq_ignore_ascii_case("bg")) {
        return PrioMode::BgTame;
    }
    match parse_bool_toggle(pyramid) {
        Some(true) => return PrioMode::Pyramid,
        Some(false) => return PrioMode::Legacy,
        None => {}
    }
    match (parse_bool_toggle(bg_tame_prio), bundle) {
        (Some(true), _) | (None, W10Bundle::BgTame) => PrioMode::BgTame,
        (_, W10Bundle::SpikeFix) => PrioMode::Pyramid,
        (Some(false), _) | (None, W10Bundle::Off) => PrioMode::Legacy,
    }
}

/// The process-wide [`PrioMode`], read once from the environment.
#[inline]
pub fn prio_mode() -> PrioMode {
    static MODE: OnceLock<PrioMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        resolve_prio_mode(
            std::env::var("LARP_PRIO_PYRAMID").ok().as_deref(),
            std::env::var("LARP_BG_TAME_PRIO").ok().as_deref(),
            w10_bundle(),
        )
    })
}

/// Whether Windows 11 EcoQoS (`THREAD_POWER_THROTTLING_EXECUTION_SPEED`) is
/// applied to background host threads (`LARP_ECOQOS`, inherits
/// `LARP_W10_CPU_SPIKE_FIX`, default OFF).
#[inline]
pub fn ecoqos_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| resolve_bundle_sub_toggle(std::env::var("LARP_ECOQOS").ok().as_deref(), w10_bundle()))
}

/// Whether DirectStorage `<= 16`-LP worker cap and bounded exact-count wake
/// (`LARP_DSTORAGE_TAME`, inherits `LARP_W10_CPU_SPIKE_FIX`, default OFF) is enabled.
#[inline]
pub fn dstorage_tame_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        resolve_bundle_sub_toggle(std::env::var("LARP_DSTORAGE_TAME").ok().as_deref(), w10_bundle())
    })
}

/// Returns `(ControlMask, StateMask)` for `THREAD_POWER_THROTTLING_STATE`.
///
/// - `enable == true`: opts the thread into EcoQoS (`ControlMask = EXECUTION_SPEED`,
///   `StateMask = EXECUTION_SPEED`).
/// - `enable == false`: releases throttling control back to the OS (`ControlMask = 0`,
///   `StateMask = 0`) instead of forcing HighQoS (`ControlMask = EXECUTION_SPEED, StateMask = 0`).
#[inline]
pub const fn ecoqos_throttling_masks(enable: bool) -> (u32, u32) {
    const EXECUTION_SPEED: u32 = 1;
    if enable {
        (EXECUTION_SPEED, EXECUTION_SPEED)
    } else {
        (0, 0)
    }
}

/// Applies or clears Windows 11 EcoQoS (`THREAD_POWER_THROTTLING_EXECUTION_SPEED`)
/// on `handle`. Returns `true` if the OS accepted the call, `false` when
/// unsupported (e.g. under Wine or older Windows versions).
///
/// # Safety
/// `handle` must be a valid Windows thread handle (or current-thread
/// pseudo-handle) with `THREAD_SET_INFORMATION` access.
#[cfg(windows)]
pub unsafe fn apply_thread_ecoqos(handle: *mut std::ffi::c_void, enable: bool) -> bool {
    use windows_sys::Win32::System::Threading::{
        SetThreadInformation, THREAD_POWER_THROTTLING_CURRENT_VERSION,
        THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE,
        ThreadPowerThrottling,
    };
    const _: () = assert!(THREAD_POWER_THROTTLING_EXECUTION_SPEED == 1);
    let (control_mask, state_mask) = ecoqos_throttling_masks(enable);
    let state = THREAD_POWER_THROTTLING_STATE {
        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: control_mask,
        StateMask: state_mask,
    };
    // SAFETY: caller guarantees `handle` is a valid thread handle; `state` has
    // exact version and byte size required by `ThreadPowerThrottling`.
    unsafe {
        SetThreadInformation(
            handle,
            ThreadPowerThrottling,
            (&raw const state).cast::<std::ffi::c_void>(),
            std::mem::size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
        ) != 0
    }
}

/// Non-Windows stub for [`apply_thread_ecoqos`].
///
/// # Safety
/// No-op on non-Windows targets.
#[cfg(not(windows))]
pub unsafe fn apply_thread_ecoqos(_handle: *mut std::ffi::c_void, _enable: bool) -> bool {
    false
}

/// Applies Windows 11 EcoQoS to the calling thread when [`ecoqos_enabled`] is active.
pub fn apply_current_thread_ecoqos_if_enabled() -> bool {
    if !ecoqos_enabled() {
        return false;
    }
    #[cfg(windows)]
    {
        // SAFETY: `GetCurrentThread()` returns a valid pseudo-handle for this thread.
        unsafe { apply_thread_ecoqos(windows_sys::Win32::System::Threading::GetCurrentThread(), true) }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proven_defaults_respect_startup_overrides() {
        const IDS: [&str; 8] = [
            "W2-UNLOCK-FPS", "W5-LOCK-SHARD", "W5-SUBRENDER-PRIO", "W5-TTAS-SPINFIX",
            "W6-MESH-F16-INTRINSIC-SRAM", "W5-RAYQUERY-DEAD-LDS", "W5-E2-LDS-PRELOAD",
            "W7-INDIRECT-NOSPLIT",
        ];
        let marker = "LARP_TEST_PROVEN_DEFAULTS";
        if let Ok(expected) = std::env::var(marker) {
            live::LiveToggle::new(live::Runtime::UnlockFps).get();
            consult_registered();
            let entries = snapshot().entries;
            for id in IDS {
                assert_eq!(entries.iter().find(|e| e.id == id).unwrap().on, expected == "1", "{id}");
            }
            return;
        }

        let overrides = IDS.map(|id| format!("{id}=0")).join(",");
        for (expected, spec) in [("1", None), ("0", Some(overrides.as_str()))] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", "opts::tests::proven_defaults_respect_startup_overrides"])
                .env(marker, expected)
                .env_remove(ENV);
            if let Some(spec) = spec {
                child.env(ENV, spec);
            }
            assert!(child.status().unwrap().success());
        }
    }

    fn entry(id: &str, on: bool, source: Source, consulted: bool) -> Entry {
        Entry { id: id.to_owned(), on, source, consulted }
    }

    #[test]
    fn parses_every_entry_of_a_spec() {
        let named = parse("W1-002=1, W2-003=0 ,w3_a.b=1").unwrap();
        let expected: BTreeMap<String, bool> =
            [("W1-002".to_owned(), true), ("W2-003".to_owned(), false), ("w3_a.b".to_owned(), true)].into();
        assert_eq!(named, expected);
    }

    #[test]
    fn an_empty_spec_names_nothing() {
        assert_eq!(parse(""), Ok(BTreeMap::new()));
        assert_eq!(parse("  "), Ok(BTreeMap::new()));
    }

    #[test]
    fn refuses_malformed_specs() {
        let refused = [
            ("W1-002", "LARP_OPT_ACTIVE: `W1-002` is not ID=0|1"),
            ("W1-002=2", "LARP_OPT_ACTIVE: `W1-002=2` must end in =0 or =1"),
            ("W1-002=true", "LARP_OPT_ACTIVE: `W1-002=true` must end in =0 or =1"),
            ("W1-002=", "LARP_OPT_ACTIVE: `W1-002=` must end in =0 or =1"),
            ("=1", "LARP_OPT_ACTIVE: `=1` has no usable id (letters, digits, `-`, `_`, `.`)"),
            ("W1 002=1", "LARP_OPT_ACTIVE: `W1 002=1` has no usable id (letters, digits, `-`, `_`, `.`)"),
            ("W1-002=1,", "LARP_OPT_ACTIVE: `` is not ID=0|1"),
            ("W1-002=1,,W2-003=0", "LARP_OPT_ACTIVE: `` is not ID=0|1"),
            ("W1-002=1;W2-003=0", "LARP_OPT_ACTIVE: `W1-002=1;W2-003=0` must end in =0 or =1"),
            ("W1-002=1,W1-002=0", "LARP_OPT_ACTIVE: `W1-002` is named twice"),
        ];
        for (spec, why) in refused {
            assert_eq!(parse(spec), Err(why.to_owned()), "{spec}");
        }
    }

    #[test]
    fn the_spec_overrides_either_default() {
        let registry = Registry::new("W1-002=1,W2-003=0");
        assert!(registry.enabled("W1-002", false));
        assert!(registry.enabled("W1-002", true));
        assert!(!registry.enabled("W2-003", true));
        assert!(!registry.enabled("W2-003", false));
    }

    #[test]
    fn an_unnamed_toggle_takes_its_default() {
        let registry = Registry::new("W1-002=1");
        assert!(registry.enabled("W9-001", true));
        assert!(!registry.enabled("W9-002", false));
    }

    #[test]
    fn ids_are_case_sensitive() {
        let registry = Registry::new("w1-002=1");
        assert!(!registry.enabled("W1-002", false));
    }

    #[test]
    fn the_snapshot_lists_every_toggle_with_its_effective_value() {
        let registry = Registry::new("W2-003=0,W1-002=1,W7-typo=1");
        registry.enabled("W1-002", false);
        registry.enabled("W2-003", true);
        registry.enabled("W9-001", true);
        registry.enabled("W9-002", false);
        let expected = Snapshot {
            spec: "W2-003=0,W1-002=1,W7-typo=1".to_owned(),
            error: None,
            entries: vec![
                entry("W1-002", true, Source::Env, true),
                entry("W2-003", false, Source::Env, true),
                entry("W7-typo", true, Source::Env, false),
                entry("W9-001", true, Source::Default, true),
                entry("W9-002", false, Source::Default, true),
            ],
        };
        assert_eq!(registry.snapshot(), expected);
    }

    #[test]
    fn a_malformed_spec_turns_nothing_on_and_is_reported() {
        let registry = Registry::new("W1-002=1,W2-003");
        assert_eq!(registry.error(), Some("LARP_OPT_ACTIVE: `W2-003` is not ID=0|1"));
        assert!(!registry.enabled("W1-002", false));
        let expected = Snapshot {
            spec: "W1-002=1,W2-003".to_owned(),
            error: Some("LARP_OPT_ACTIVE: `W2-003` is not ID=0|1".to_owned()),
            entries: vec![entry("W1-002", false, Source::Default, true)],
        };
        assert_eq!(registry.snapshot(), expected);
    }

    #[test]
    fn a_toggle_resolves_once_and_keeps_its_value() {
        let registry = Registry::new("W1-002=1");
        let named = Toggle::new("W1-002", false);
        let unnamed = Toggle::new("W9-001", false);
        assert!(named.resolve(&registry));
        assert!(!unnamed.resolve(&registry));
        assert_eq!(named.state.load(Ordering::Relaxed), ON);
        assert_eq!(unnamed.state.load(Ordering::Relaxed), OFF);
        assert!(named.get());
        assert!(!unnamed.get());
    }

    #[test]
    fn a_switch_is_on_only_for_exactly_one() {
        assert!(is_on(Some("1")));
        for off in [None, Some(""), Some("0"), Some("true"), Some("yes"), Some(" 1"), Some("11")] {
            assert!(!is_on(off), "{off:?}");
        }
    }

    #[test]
    fn w10_cpu_spike_fix_sub_toggles_inherit_master_and_allow_explicit_overrides() {
        assert!(!resolve_sub_toggle(None, None));
        assert!(!resolve_sub_toggle(None, Some("0")));
        assert!(!resolve_sub_toggle(None, Some("off")));
        assert!(resolve_sub_toggle(None, Some("1")));
        assert!(resolve_sub_toggle(None, Some("on")));
        assert!(resolve_sub_toggle(Some("1"), None));
        assert!(resolve_sub_toggle(Some("true"), Some("0")));
        assert!(!resolve_sub_toggle(Some("0"), Some("1")));
        assert!(!resolve_sub_toggle(Some("off"), Some("on")));
        assert!(resolve_sub_toggle(Some(""), Some("1")));
        assert_eq!(parse_bool_toggle(Some("maybe")), None);
    }

    #[test]
    fn w10_bg_tame_bundle_resolves_and_spike_fix_keeps_strict_parity() {
        assert_eq!(resolve_w10_bundle(None, None), W10Bundle::BgTame);
        assert_eq!(resolve_w10_bundle(None, Some("0")), W10Bundle::Off);
        assert_eq!(resolve_w10_bundle(None, Some("off")), W10Bundle::Off);
        assert_eq!(resolve_w10_bundle(None, Some("false")), W10Bundle::Off);
        assert_eq!(resolve_w10_bundle(Some("0"), Some("0")), W10Bundle::Off);
        assert_eq!(resolve_w10_bundle(None, Some("1")), W10Bundle::BgTame);
        assert_eq!(resolve_w10_bundle(Some("0"), Some("on")), W10Bundle::BgTame);
        assert_eq!(resolve_w10_bundle(Some("1"), None), W10Bundle::SpikeFix);
        assert_eq!(resolve_w10_bundle(Some("1"), Some("0")), W10Bundle::SpikeFix);
        assert_eq!(resolve_w10_bundle(Some("1"), Some("1")), W10Bundle::SpikeFix);

        let values = [None, Some(""), Some("0"), Some("1"), Some("off"), Some("on"), Some("maybe")];
        for spike in values {
            for sub in values {
                let bundle = resolve_w10_bundle(spike, Some("0"));
                assert_eq!(resolve_bundle_sub_toggle(sub, bundle), resolve_sub_toggle(sub, spike), "{spike:?} {sub:?}");
                let legacy_pyramid = resolve_sub_toggle(sub, spike);
                let mode = resolve_prio_mode(sub, None, bundle);
                assert_eq!(mode == PrioMode::Pyramid, legacy_pyramid, "{spike:?} {sub:?}");
                assert_ne!(mode, PrioMode::BgTame, "{spike:?} {sub:?}");
            }
        }

        let bg = resolve_w10_bundle(None, Some("1"));
        assert!(resolve_bundle_sub_toggle(None, bg));
        assert!(!resolve_bundle_sub_toggle(Some("0"), bg));
        assert!(!resolve_bundle_sub_toggle(None, W10Bundle::Off));
        assert_eq!(resolve_prio_mode(None, None, bg), PrioMode::BgTame);
        assert_eq!(resolve_prio_mode(Some("0"), None, bg), PrioMode::Legacy);
        assert_eq!(resolve_prio_mode(Some("1"), None, bg), PrioMode::Pyramid);
        assert_eq!(resolve_prio_mode(None, Some("0"), bg), PrioMode::Legacy);

        assert_eq!(resolve_prio_mode(Some("bg"), None, W10Bundle::Off), PrioMode::BgTame);
        assert_eq!(resolve_prio_mode(Some(" BG "), None, W10Bundle::SpikeFix), PrioMode::BgTame);
        assert_eq!(resolve_prio_mode(None, Some("1"), W10Bundle::Off), PrioMode::BgTame);
        assert_eq!(resolve_prio_mode(None, Some("1"), W10Bundle::SpikeFix), PrioMode::BgTame);
        assert_eq!(resolve_prio_mode(None, Some("0"), W10Bundle::SpikeFix), PrioMode::Pyramid);
        assert_eq!(resolve_prio_mode(Some("0"), Some("1"), W10Bundle::Off), PrioMode::Legacy);
        assert_eq!(resolve_prio_mode(None, None, W10Bundle::Off), PrioMode::Legacy);
        assert_eq!(resolve_prio_mode(None, None, W10Bundle::SpikeFix), PrioMode::Pyramid);
        assert_eq!(PrioMode::BgTame.label(), "bg_tame");
    }

    #[test]
    fn ecoqos_throttling_masks_release_control_back_to_os_on_disable() {
        assert_eq!(ecoqos_throttling_masks(true), (1, 1));
        assert_eq!(ecoqos_throttling_masks(false), (0, 0));
    }
}
