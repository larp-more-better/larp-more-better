use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{
    AtomicBool, AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use larp_shader::emit;
use windows::core::Interface;

use super::Shader;
use super::host::{
    HostPipeline, ROOT_DATA_STATIC_ALL_OPT, ROOT_DATA_STATIC_OPT, RootDataStatic, root_data_static_bank0,
};
use super::superset::{SUPERSET_ROOT_SIG_OPT, superset_root_sig_bank0};
use super::make::Pending;

pub const REPLACE_ENV: &str = "LARP_SHADER_REPLACE_B";
pub const OPTS_ENV: &str = "LARP_OPT_ACTIVE_B";
pub const FORCE_TWINS_ENV: &str = "LARP_DUAL_PSO_FORCE_TWINS";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Bank {
    #[default]
    Unlatched,
    Off,
    A,
    B,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Latched {
    bank: Bank,
    made: u64,
}

impl Latched {
    #[inline]
    pub(crate) fn off(self) -> bool {
        self.bank == Bank::Off
    }

    #[cfg(test)]
    pub(crate) fn of(bank_b: bool, made: u64) -> Latched {
        Latched { bank: if bank_b { Bank::B } else { Bank::A }, made }
    }
}

#[derive(Default)]
pub(crate) struct Latch(Cell<Latched>);

impl Latch {
    #[inline]
    pub(crate) fn get(&self) -> Latched {
        self.get_with(published)
    }

    #[inline]
    pub(crate) fn get_with(&self, published: impl FnOnce() -> Latched) -> Latched {
        let latched = self.0.get();
        if latched.bank != Bank::Unlatched {
            return latched;
        }
        let latched = published();
        self.0.set(latched);
        latched
    }

    pub(crate) fn clear(&self) {
        self.0.set(Latched::default());
    }
}

struct Clock {
    now: AtomicU64,
    turn: Mutex<()>,
}

impl Clock {
    const fn new() -> Self {
        Clock { now: AtomicU64::new(0), turn: Mutex::new(()) }
    }

    #[inline]
    fn now(&self) -> u64 {
        self.now.load(Acquire)
    }
}

static CLOCK: Clock = Clock::new();

static ARMED: AtomicBool = AtomicBool::new(false);
static CONFIG: OnceLock<Result<Config, String>> = OnceLock::new();

struct Config {
    replace: bool,
    force_twins: bool,
    opts: Vec<(usize, bool)>,
    flips: [bool; TRANSLATOR.len()],
    root_data_static: RootDataStatic,
    root_policy_differs: bool,
    superset_root_sig: bool,
    superset_root_sig_differs: bool,
    spec: String,
}

impl Config {
    fn armed(&self) -> bool {
        self.replace
            || self.force_twins
            || self.flips_any()
            || self.root_policy_differs
            || self.superset_root_sig_differs
    }

    fn flips_any(&self) -> bool {
        self.flips.contains(&true)
    }
}

fn flips(opts: &[(usize, bool)]) -> [bool; TRANSLATOR.len()] {
    let mut flips = [false; TRANSLATOR.len()];
    for &(toggle, on) in opts {
        flips[toggle] = on != (TRANSLATOR[toggle].1)();
    }
    flips
}

type Scope = fn(bool, &mut dyn FnMut());

const MESH_F16: usize = 0;
const MESH_FP16_IO: usize = 7;

#[cfg(test)]
const W10_TRANSLATOR_START: usize = 15;
const TRANSLATOR: [(&str, fn() -> bool, Scope); 23] = [
    ("W6-MESH-F16-INTRINSIC-SRAM", emit::mesh_f16_intrinsic_sram_enabled, |on, f| {
        emit::with_mesh_f16_intrinsic_sram(on, f)
    }),
    ("W5-RAYQUERY-DEAD-LDS", emit::rayquery_dead_lds_enabled, |on, f| emit::with_rayquery_dead_lds(on, f)),
    ("W5-T253-BYPASS", emit::t253_bypass_enabled, |on, f| emit::with_t253_bypass(on, f)),
    ("W5-WAVE-ID-FAST", emit::w5_wave_id_fast_enabled, |on, f| emit::with_w5_wave_id_fast(on, f)),
    ("W5-E2-LDS-PRELOAD", emit::w5_e2_lds_preload_enabled, |on, f| emit::with_w5_e2_lds_preload(on, f)),
    ("W5-E3-STRIPPED-GONE", emit::w5_e3_stripped_gone_enabled, |on, f| emit::with_w5_e3_stripped_gone(on, f)),
    ("W5-MESH-ALLOC-V2", emit::mesh_alloc_v2_enabled, |on, f| emit::with_mesh_alloc_v2(on, f)),
    ("W4-MESH-FP16-IO", emit::mesh_fp16_io_enabled, |on, f| emit::with_mesh_fp16_io(on, f)),
    ("W4-FAST-MATH", emit::fast_math_enabled, |on, f| emit::with_fast_math(on, f)),
    ("W7-CS-BARRIER-TGSM", emit::cs_barrier_tgsm_enabled, |on, f| emit::with_cs_barrier_tgsm(on, f)),
    ("W4-LOAD-VECTORIZE-ALIGN", emit::load_vectorize_align_enabled, |on, f| {
        emit::with_load_vectorize_align(on, f)
    }),
    ("W9-PR2692", emit::packed_shifts_enabled, |on, f| emit::with_packed_shifts(on, f)),
    ("W9-PR1635", emit::wave_uniform_enabled, |on, f| emit::with_wave_uniform(on, f)),
    ("W9-PR3145-SEL", emit::dom_loads_waterfall_enabled, |on, f| emit::with_dom_loads_waterfall(on, f)),
    ("W9-PR1511", emit::finite_mul_enabled, |on, f| emit::with_finite_mul(on, f)),
    ("W10-PR3260", emit::w10_pr3260_enabled, |on, f| emit::with_w10_pr3260(on, f)),
    ("W10-PR3854-LINEAR-ATLAS", emit::w10_pr3854_enabled, |on, f| emit::with_w10_pr3854(on, f)),
    ("W10-MESH-DYN-COUNTS", emit::w10_mesh_dyn_counts_enabled, |on, f| emit::with_w10_mesh_dyn_counts(on, f)),
    ("W10-PR3908", emit::w10_pr3908_enabled, |on, f| emit::with_w10_pr3908(on, f)),
    ("W10-PR3510", emit::w10_pr3510_enabled, |on, f| emit::with_w10_pr3510(on, f)),
    ("W10-PR3883", emit::w10_pr3883_enabled, |on, f| emit::with_w10_pr3883(on, f)),
    ("W10-PR3887", emit::w10_pr3887_enabled, |on, f| emit::with_w10_pr3887(on, f)),
    ("W10-PR3825", emit::w10_pr3825_enabled, |on, f| emit::with_w10_pr3825(on, f)),
];

const fn str_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

const _: () = assert!(
    str_eq(TRANSLATOR[10].0, "W4-LOAD-VECTORIZE-ALIGN")
        && str_eq(TRANSLATOR[11].0, "W9-PR2692")
        && str_eq(TRANSLATOR[12].0, "W9-PR1635")
        && str_eq(TRANSLATOR[13].0, "W9-PR3145-SEL")
        && str_eq(TRANSLATOR[14].0, "W9-PR1511")
);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ParsedOpts {
    translator: Vec<(usize, bool)>,
    root_data_static: Option<RootDataStatic>,
    superset_root_sig: Option<bool>,
}

fn parse_opts_full(spec: &str) -> Result<ParsedOpts, String> {
    let named = larp_core::opts::parse(spec).map_err(|e| e.replace(larp_core::opts::ENV, OPTS_ENV))?;
    let mut out = ParsedOpts::default();
    for (id, on) in named {
        if id == ROOT_DATA_STATIC_OPT {
            out.root_data_static = Some(if on { RootDataStatic::Safe } else { RootDataStatic::Off });
            continue;
        }
        if id == ROOT_DATA_STATIC_ALL_OPT {
            out.root_data_static = Some(if on { RootDataStatic::AllReadOnly } else { RootDataStatic::Off });
            continue;
        }
        if id == SUPERSET_ROOT_SIG_OPT {
            out.superset_root_sig = Some(on);
            continue;
        }
        if let Some(i) = TRANSLATOR.iter().position(|t| t.0 == id) {
            out.translator.push((i, on));
        } else {
            let mut known: Vec<&str> = TRANSLATOR.iter().map(|t| t.0).collect();
            known.push(ROOT_DATA_STATIC_OPT);
            known.push(ROOT_DATA_STATIC_ALL_OPT);
            known.push(SUPERSET_ROOT_SIG_OPT);
            return Err(format!(
                "{OPTS_ENV}: `{id}` is not a translator or root-signature toggle of this build, so bank 1 would be bank 0 again; it \
                 takes {}",
                known.join(", ")
            ));
        }
    }
    Ok(out)
}

#[cfg(test)]
fn parse_opts(spec: &str) -> Result<Vec<(usize, bool)>, String> {
    Ok(parse_opts_full(spec)?.translator)
}

fn overridden(set: &[(usize, bool)], f: &mut dyn FnMut()) {
    match set.split_first() {
        None => f(),
        Some((&(toggle, on), rest)) => (TRANSLATOR[toggle].2)(on, &mut || overridden(rest, f)),
    }
}

fn translating<R>(set: &[(usize, bool)], f: impl FnOnce() -> R) -> R {
    let mut f = Some(f);
    let mut out = None;
    overridden(set, &mut || out = f.take().map(|f| f()));
    out.expect("the innermost scope runs once")
}

fn config() -> Option<&'static Config> {
    CONFIG.get().and_then(|c| c.as_ref().ok())
}

fn force_twins_from(value: Option<&std::ffi::OsStr>) -> bool {
    value.and_then(|v| v.to_str()).map(str::trim) == Some("1")
}

fn config_of_with_policy(
    spec: &str,
    replace: bool,
    force_twins: bool,
    bank0_root: RootDataStatic,
    bank0_superset: bool,
) -> Result<Config, String> {
    let parsed = parse_opts_full(spec)?;
    let had_any_opt = !parsed.translator.is_empty()
        || parsed.root_data_static.is_some()
        || parsed.superset_root_sig.is_some();
    let flips = if parsed.translator.is_empty() {
        [false; TRANSLATOR.len()]
    } else {
        flips(&parsed.translator)
    };
    let root_data_static = parsed.root_data_static.unwrap_or(bank0_root);
    let root_policy_differs = root_data_static != bank0_root;
    let superset_root_sig = parsed.superset_root_sig.unwrap_or(bank0_superset);
    let superset_root_sig_differs = superset_root_sig != bank0_superset;
    let config = Config {
        replace,
        force_twins,
        opts: parsed.translator,
        flips,
        root_data_static,
        root_policy_differs,
        superset_root_sig,
        superset_root_sig_differs,
        spec: spec.trim().to_owned(),
    };
    if had_any_opt && !config.flips_any() && !config.root_policy_differs && !config.superset_root_sig_differs {
        return Err(format!(
            "{OPTS_ENV}: `{}` names no toggle whose value differs from {}'s, so bank 1 would be bank 0 again",
            config.spec,
            larp_core::opts::ENV
        ));
    }
    Ok(config)
}

#[cfg(test)]
fn config_of_with_root(
    spec: &str,
    replace: bool,
    force_twins: bool,
    bank0_root: RootDataStatic,
) -> Result<Config, String> {
    config_of_with_policy(spec, replace, force_twins, bank0_root, false)
}

fn config_of(spec: &str, replace: bool, force_twins: bool) -> Result<Config, String> {
    config_of_with_policy(
        spec,
        replace,
        force_twins,
        root_data_static_bank0(),
        superset_root_sig_bank0(),
    )
}

pub fn open() -> Result<(), String> {
    CONFIG
        .get_or_init(|| {
            // `larp-shader` parses these Wave-4/Wave-9 translator toggles directly from
            // `LARP_OPT_ACTIVE` without depending on `larp-core`. Mark any live-enabled one
            // consulted in `larp_core::opts` so warm- and cold-cache boots report no false
            // `toggles_on_not_consulted` entries while genuine unknown toggles remain caught.
            for &(name, enabled, _) in &TRANSLATOR[10..15] {
                let default = matches!(name, "W4-LOAD-VECTORIZE-ALIGN" | "W9-PR2692");
                if enabled() || default {
                    let _ = larp_core::opts::enabled(name, default);
                }
            }
            let spec = std::env::var(OPTS_ENV).unwrap_or_default();
            let replace = crate::shader_replace::open_b(std::env::var_os(REPLACE_ENV).as_deref())?;
            let config = config_of(&spec, replace, force_twins_from(std::env::var_os(FORCE_TWINS_ENV).as_deref()))?;
            if config.armed() {
                ARMED.store(true, Relaxed);
                larp_core::bench::label("pso_bank_b_opts", config.spec.clone());
                larp_core::bench::label(
                    "pso_bank_b_replace",
                    std::env::var(REPLACE_ENV).map_or_else(|_| "(bank 0's)".to_owned(), |v| v.trim().to_owned()),
                );
                larp_core::bench::label("pso_bank_b_force_twins", u8::from(config.force_twins).to_string());
                tracing::info!(
                    replace_b = config.replace,
                    opts_b = %config.spec,
                    force_twins = config.force_twins,
                    "dual_pso: armed, bank 1 is made beside bank 0 and LARP-PSO-BANK picks one at each Present"
                );
            }
            Ok(config)
        })
        .as_ref()
        .map(|_| ())
        .map_err(Clone::clone)
}

#[inline]
pub(crate) fn armed() -> bool {
    ARMED.load(Relaxed)
}

#[inline]
pub(crate) fn bank1_superset_root_sig() -> bool {
    armed() && config().is_some_and(|c| c.superset_root_sig)
}

#[inline]
fn published() -> Latched {
    if !armed() {
        return Latched { bank: Bank::Off, made: 0 };
    }
    let b = larp_core::opts::pso_bank_b();
    LISTS[usize::from(b)].fetch_add(1, Relaxed);
    Latched { bank: if b { Bank::B } else { Bank::A }, made: CLOCK.now() }
}

pub(super) fn in_bank_b<R>(f: impl FnOnce() -> R) -> R {
    scoped(config().map_or(&[][..], |c| &c.opts), f)
}

fn scoped<R>(opts: &[(usize, bool)], f: impl FnOnce() -> R) -> R {
    crate::shader_replace::in_bank_b(|| translating(opts, f))
}

fn rules_move(container: &[u8], opts: &[(usize, bool)]) -> bool {
    emit::rules_for(container) != translating(opts, || emit::rules_for(container))
}

pub(super) fn differs(shader: &Shader) -> bool {
    config().is_some_and(|config| differs_in(config, shader))
}

fn differs_in(config: &Config, shader: &Shader) -> bool {
    if !config.armed() {
        return false;
    }
    if config.force_twins || crate::shader_replace::differs(&shader.hash, shader.stage) {
        return true;
    }
    if (config.flips[MESH_F16] || config.flips[MESH_FP16_IO])
        && crate::shader_replace::replaced_in_bank_b(&shader.hash, shader.stage)
    {
        return true;
    }
    config.flips_any() && rules_move(&shader.container, &config.opts)
}

pub(crate) enum Outcome<P> {
    Made(P),
    /// Bank 1 shader code, interface, and root-signature flags are identical to Bank 0:
    /// serve Bank 0's `HostPipeline` (`ID3D12PipelineState`) directly with zero D3D12 compile.
    ReuseBank0,
    Without,
    Refused,
}

fn outcome_of<P>(quad: bool, translates: bool, made: Option<P>) -> Outcome<P> {
    match made {
        Some(pipeline) => Outcome::Made(pipeline),
        None if quad && !translates => Outcome::Without,
        None => Outcome::Refused,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Served {
    Own,
    Pending,
    Fallback,
}

fn serve<'a, P>(a: &'a P, b: Option<&'a Outcome<P>>, bank: Bank) -> (&'a P, Served) {
    if bank != Bank::B {
        return (a, Served::Own);
    }
    match b {
        Some(Outcome::Made(b)) => (b, Served::Own),
        Some(Outcome::ReuseBank0) => (a, Served::Own),
        Some(Outcome::Without | Outcome::Refused) => (a, Served::Fallback),
        None => (a, Served::Pending),
    }
}

fn serve_quad<'a, P>(
    a: Option<&'a P>,
    main: Option<&'a Outcome<P>>,
    quad: Option<&'a Outcome<P>>,
    bank: Bank,
) -> (Option<&'a P>, Served) {
    if bank != Bank::B {
        return (a, Served::Own);
    }
    if !matches!(main, Some(Outcome::Made(_) | Outcome::ReuseBank0)) {
        return (a, Served::Own);
    }
    match quad {
        Some(Outcome::Made(b)) => (Some(b), Served::Own),
        Some(Outcome::ReuseBank0) => (a, Served::Own),
        Some(Outcome::Without) => (None, Served::Own),
        Some(Outcome::Refused) => (a, Served::Fallback),
        None => (None, Served::Pending),
    }
}

struct Slot<P> {
    wanted: AtomicBool,
    made: OnceLock<Outcome<P>>,
    ready: AtomicU64,
}

impl<P> Slot<P> {
    fn new() -> Self {
        Slot { wanted: AtomicBool::new(false), made: OnceLock::new(), ready: AtomicU64::new(u64::MAX) }
    }

    #[inline]
    fn first_want(&self) -> bool {
        !self.wanted.load(Relaxed) && !self.wanted.swap(true, Relaxed)
    }

    fn publish(&self, outcome: Outcome<P>, clock: &Clock) {
        if self.made.set(outcome).is_err() {
            return;
        }
        let _turn = clock.turn.lock().unwrap_or_else(|e| e.into_inner());
        let next = clock.now.load(Relaxed) + 1;
        self.ready.store(next, Relaxed);
        clock.now.store(next, Release);
    }

    #[inline]
    fn seen_by(&self, list: Latched) -> Option<&Outcome<P>> {
        if self.ready.load(Relaxed) <= list.made { self.made.get() } else { None }
    }
}

pub(crate) struct Alt {
    base: Arc<Pending>,
    of_bank_a: Vec<Arc<Shader>>,
    shaders: Vec<Arc<Shader>>,
    main: Slot<HostPipeline>,
    quad: Slot<HostPipeline>,
}

static ALTS: Mutex<Option<HashMap<String, Arc<Alt>>>> = Mutex::new(None);
static LISTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static FALLBACKS: AtomicU64 = AtomicU64::new(0);
static PENDINGS: AtomicU64 = AtomicU64::new(0);
static WAITING: AtomicU64 = AtomicU64::new(0);
static FINISHED: AtomicU64 = AtomicU64::new(0);
static RUNNING: AtomicUsize = AtomicUsize::new(0);
static MADE: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static IDENTICAL: AtomicU64 = AtomicU64::new(0);
static SAME_OBJECT: AtomicU64 = AtomicU64::new(0);

fn count(served: Served) {
    match served {
        Served::Own => {}
        Served::Pending => {
            PENDINGS.fetch_add(1, Relaxed);
        }
        Served::Fallback => {
            FALLBACKS.fetch_add(1, Relaxed);
        }
    }
}

fn alt_of(shaders: &[Arc<Shader>], base: &Arc<Pending>) -> Option<Arc<Alt>> {
    let root_differs = config().is_some_and(|c| c.root_policy_differs || c.superset_root_sig_differs);
    let twins: Vec<Option<&Arc<Shader>>> = shaders.iter().map(|shader| shader.twin()).collect();
    if !root_differs && twins.iter().all(Option::is_none) {
        return None;
    }
    let of_bank_b = shaders.iter().zip(twins).map(|(a, b)| b.unwrap_or(a).clone()).collect();
    let mut alts = ALTS.lock().unwrap_or_else(|e| e.into_inner());
    let alt = alts.get_or_insert_with(HashMap::new).entry(base.key().to_owned()).or_insert_with(|| {
        Arc::new(Alt {
            base: base.clone(),
            of_bank_a: shaders.to_vec(),
            shaders: of_bank_b,
            main: Slot::new(),
            quad: Slot::new(),
        })
    });
    Some(alt.clone())
}

/// Queue the Bank-1 main twin at listing/creation for every armed second-bank PSO mode
/// (`LARP_OPT_ACTIVE_B`, `LARP_SHADER_REPLACE_B`, `W9-ROOT-DATA-STATIC*`,
/// `W9-SUPERSET-ROOT-SIG`, `LARP_DUAL_PSO_FORCE_TWINS`).
pub(super) fn prequeue(shaders: &[Arc<Shader>], base: &Arc<Pending>) {
    prequeue_with(armed(), shaders, base, queue);
}

fn prequeue_with(
    is_armed: bool,
    shaders: &[Arc<Shader>],
    base: &Arc<Pending>,
    submit: impl FnOnce(Arc<Alt>, bool),
) {
    if is_armed
        && !shaders.is_empty()
        && super::skipped_shader(shaders).is_none()
        && let Some(alt) = alt_of(shaders, base)
    {
        alt.want(false, submit);
    }
}

/// Queue the Bank-1 quad-mask variant twin for an already-registered base pipeline.
pub(super) fn prequeue_quad(base: &Arc<Pending>) {
    prequeue_quad_with(armed(), base, queue);
}

fn prequeue_quad_with(is_armed: bool, base: &Pending, submit: impl FnOnce(Arc<Alt>, bool)) {
    if !is_armed {
        return;
    }
    let alt = ALTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|map| map.get(base.key()).cloned());
    if let Some(alt) = alt {
        alt.want(true, submit);
    }
}

pub(crate) fn waiting() -> u64 {
    drained_by(RUNNING.load(Relaxed), WAITING.load(Relaxed))
}

fn drained_by(running: usize, waiting: u64) -> u64 {
    if running == 0 { 0 } else { waiting }
}

pub(super) fn finished() -> u64 {
    FINISHED.load(Relaxed)
}

pub(super) fn made() -> u64 {
    MADE.load(Relaxed)
}

pub(super) fn pick<'a>(
    alt: &'a OnceLock<Option<Arc<Alt>>>,
    shaders: &[Arc<Shader>],
    base: &Arc<Pending>,
    a: &'a HostPipeline,
    list: Latched,
) -> &'a HostPipeline {
    let Some(alt) = alt.get_or_init(|| alt_of(shaders, base)) else {
        return a;
    };
    alt.want(false, queue);
    let (pipeline, served) = serve(a, alt.main.seen_by(list), list.bank);
    count(served);
    pipeline
}

pub(super) fn pick_quad<'a>(
    alt: &'a OnceLock<Option<Arc<Alt>>>,
    a: Option<&'a HostPipeline>,
    list: Latched,
) -> Option<&'a HostPipeline> {
    let Some(Some(alt)) = alt.get() else {
        return a;
    };
    alt.want(true, queue);
    let (pipeline, served) = serve_quad(a, alt.main.seen_by(list), alt.quad.seen_by(list), list.bank);
    count(served);
    pipeline
}

type Work = (Mutex<VecDeque<(Arc<Alt>, bool)>>, Condvar);
static WORK: Work = (Mutex::new(VecDeque::new()), Condvar::new());
const WORKERS: usize = 2;
const HELD_POLL: Duration = Duration::from_millis(50);

fn worker_threads(while_held: usize) -> usize {
    WORKERS.max(while_held)
}

fn queue(alt: Arc<Alt>, quad: bool) {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let threads = worker_threads(super::make::hold_workers());
        for n in 0..threads {
            let steady = n < WORKERS;
            let spawned = std::thread::Builder::new()
                .name(format!("larp-pso-bank1-{n}"))
                .spawn(move || work(steady));
            match spawned {
                Ok(_) => {
                    RUNNING.fetch_add(1, Relaxed);
                }
                Err(error) => {
                    tracing::error!(%error, "dual_pso: no worker thread, bank 1 pipelines stay pending and bank 0 is drawn");
                }
            }
        }
        tracing::info!(steady = WORKERS, while_held = threads, "dual_pso: bank 1 workers started");
    });
    WAITING.fetch_add(1, Relaxed);
    let (queued, wake) = &WORK;
    queued.lock().unwrap_or_else(|e| e.into_inner()).push_back((alt, quad));
    if super::make::holding_input() {
        wake.notify_all();
    } else {
        wake.notify_one();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Turn {
    Take,
    Wait,
    Leave,
}

fn turn(steady: bool, holding: bool, bank0_waiting: u64) -> Turn {
    match (steady, holding, bank0_waiting) {
        (true, ..) => Turn::Take,
        (false, false, _) => Turn::Leave,
        (false, true, 0) => Turn::Take,
        (false, true, _) => Turn::Wait,
    }
}

fn work(steady: bool) {
    let (queued, wake) = &WORK;
    loop {
        let (alt, quad) = {
            let mut queued = queued.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                match turn(steady, super::make::holding_input(), super::make::waiting()) {
                    Turn::Leave => {
                        RUNNING.fetch_sub(1, Relaxed);
                        wake.notify_one();
                        return;
                    }
                    Turn::Take => {
                        if let Some(next) = queued.pop_front() {
                            break next;
                        }
                    }
                    Turn::Wait => {}
                }
                queued = if steady {
                    wake.wait(queued).unwrap_or_else(|e| e.into_inner())
                } else {
                    wake.wait_timeout(queued, HELD_POLL).unwrap_or_else(|e| e.into_inner()).0
                };
            }
        };
        // A prequeued alternate can reach a worker before Bank 0 has checked
        // its shader exclusions.
        if super::make::left_out(&alt.of_bank_a).is_none() {
            alt.make(quad);
        }
        FINISHED.fetch_add(1, Relaxed);
        WAITING.fetch_sub(1, Relaxed);
    }
}

fn translates(shaders: &[Arc<Shader>], quad: bool) -> bool {
    shaders.iter().all(|s| {
        if quad && s.stage == "pixel" { s.quad_translated().is_some() } else { s.translated().is_some() }
    })
}

fn same_code(a: &Shader, b: &Shader, quad: bool) -> bool {
    fn get(s: &Shader, quad: bool) -> Option<&super::Translated> {
        if quad && s.stage == "pixel" { s.quad_translated() } else { s.translated() }
    }
    match (get(a, quad), get(b, quad)) {
        (Some(ta), Some(tb)) => same_translation(ta, tb),
        (None, None) => true,
        _ => false,
    }
}

fn same_translation(ta: &super::Translated, tb: &super::Translated) -> bool {
    ta.replaced == tb.replaced
        && ta.host.packed_shifts == tb.host.packed_shifts
        && ta.host.slot_views == tb.host.slot_views
        && ta.host.half_views == tb.host.half_views
        && ta.host.user_data_dwords() == tb.host.user_data_dwords()
        && ta.host.root_cbvs == tb.host.root_cbvs
        && ta.host.root_srvs == tb.host.root_srvs
        && ta.host.root_uavs == tb.host.root_uavs
        && ta.host.static_samplers == tb.host.static_samplers
        && ta.host.dxil == tb.host.dxil
}

#[cfg(test)]
mod same_translation_tests {
    use super::same_translation;

    fn translated(slot_views: Vec<(u8, u32)>, half_views: Vec<(u8, u32)>) -> crate::pipeline::Translated {
        crate::pipeline::Translated {
            host: larp_shader::emit::HostShader {
                stage: larp_shader::HwStage::Ms,
                dxil: b"code".to_vec(),
                user_data: Vec::new(),
                samplers: Vec::new(),
                static_samplers: Vec::new(),
                root_cbvs: Vec::new(),
                root_srvs: vec![larp_shader::emit::SLOT_TABLES],
                root_uavs: Vec::new(),
                root_indexed_views: Vec::new(),
                half_views,
                half_accesses: 0,
                lds_meetings: [0; 2],
                constant_reads: Vec::new(),
                slot_views,
                packed_shifts: true,
            },
            used: Vec::new(),
            stores: false,
            stores_by_address: false,
            stores_images: false,
            threads: None,
            replaced: true,
            plan: std::sync::OnceLock::new(),
        }
    }

    #[test]
    fn banks_whose_table_abi_differs_do_not_share_a_pipeline() {
        let every = vec![(3, larp_shader::emit::EVERY_ENTRY)];
        let kept = vec![(3, 2)];
        let halves = vec![(3, 16)];
        assert!(same_translation(&translated(kept.clone(), halves.clone()), &translated(kept.clone(), halves.clone())));
        assert!(!same_translation(&translated(kept.clone(), Vec::new()), &translated(every, Vec::new())));
        assert!(!same_translation(&translated(kept.clone(), halves), &translated(kept, Vec::new())));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bank1BuildPlan {
    ReuseBank0,
    CompileDistinct,
}

/// Pure decision for whether Bank 1 can short-circuit and directly reuse Bank 0's
/// `ID3D12PipelineState` object with zero D3D12 `CreatePipelineState` call.
///
/// Reuses Bank 0 ONLY when every stage's DXIL & root interface match Bank 0 AND
/// Bank 1's root-signature volatility policy (`RootDataStatic`) equals Bank 0's
/// (and `LARP_DUAL_PSO_FORCE_TWINS` is not forcing distinct A-vs-A twin PSOs).
fn plan_bank1_build(
    identical_shaders: bool,
    bank0_root: RootDataStatic,
    bank1_root: RootDataStatic,
    superset_root_sig_differs: bool,
    force_twins: bool,
) -> Bank1BuildPlan {
    if identical_shaders && bank0_root == bank1_root && !superset_root_sig_differs && !force_twins {
        Bank1BuildPlan::ReuseBank0
    } else {
        Bank1BuildPlan::CompileDistinct
    }
}

/// Pure test-friendly resolution of a Bank 1 build slot, recording whether Bank 0's
/// pipeline object was reused (`same_object == true`) without invoking `compile`.
fn resolve_bank1_outcome<P>(
    quad: bool,
    translates: bool,
    identical_shaders: bool,
    bank0_root: RootDataStatic,
    bank1_root: RootDataStatic,
    superset_root_sig_differs: bool,
    force_twins: bool,
    compile: impl FnOnce() -> Option<P>,
) -> (Outcome<P>, bool) {
    if translates
        && plan_bank1_build(
            identical_shaders,
            bank0_root,
            bank1_root,
            superset_root_sig_differs,
            force_twins,
        ) == Bank1BuildPlan::ReuseBank0
    {
        return (Outcome::ReuseBank0, true);
    }
    let made = translates.then(compile).flatten();
    (outcome_of(quad, translates, made), false)
}

impl Alt {
    fn want(self: &Arc<Self>, quad: bool, submit: impl FnOnce(Arc<Alt>, bool)) {
        let slot = if quad { &self.quad } else { &self.main };
        if slot.first_want() {
            submit(self.clone(), quad);
        }
    }

    fn make(&self, quad: bool) {
        let slot = if quad { &self.quad } else { &self.main };
        if slot.made.get().is_some() {
            return;
        }
        let translates = translates(&self.shaders, quad);
        let identical =
            translates && self.of_bank_a.iter().zip(&self.shaders).all(|(a, b)| same_code(a, b, quad));
        let bank0_root = root_data_static_bank0();
        let bank1_root = config().map_or(bank0_root, |c| c.root_data_static);
        let bank0_superset = superset_root_sig_bank0();
        let bank1_superset = config().map_or(bank0_superset, |c| c.superset_root_sig);
        let superset_root_sig_differs = bank0_superset != bank1_superset;
        let force_twins = config().is_some_and(|c| c.force_twins);
        super::host::take_refusal();
        let (outcome, reused_bank0) = resolve_bank1_outcome(
            quad,
            translates,
            identical,
            bank0_root,
            bank1_root,
            superset_root_sig_differs,
            force_twins,
            || {
                HostPipeline::new_with_policy(
                    &self.shaders,
                    self.base.graphics.as_deref(),
                    quad,
                    bank1_root,
                    bank1_superset,
                )
            },
        );
        match &outcome {
            Outcome::ReuseBank0 => {
                debug_assert!(reused_bank0);
                MADE.fetch_add(1, Relaxed);
                IDENTICAL.fetch_add(1, Relaxed);
                SAME_OBJECT.fetch_add(1, Relaxed);
                tracing::debug!(
                    pipeline = %self.base.key(),
                    quad,
                    "dual_pso: bank 1 matches bank 0 shaders and root-sig flags; short-circuited to reuse bank 0 PSO"
                );
            }
            Outcome::Made(made) => {
                MADE.fetch_add(1, Relaxed);
                if !quad && self.base.made_now().is_some_and(|a| a.pso.as_raw() == made.pso.as_raw()) {
                    SAME_OBJECT.fetch_add(1, Relaxed);
                }
                if identical {
                    IDENTICAL.fetch_add(1, Relaxed);
                }
                if identical && bank0_root == bank1_root && !superset_root_sig_differs && !force_twins {
                    tracing::warn!(
                        pipeline = %self.base.key(),
                        shaders = ?self.shaders,
                        quad,
                        "dual_pso: bank 1 has the same code as bank 0 for this pipeline, an A/B over it measures nothing"
                    );
                }
            }
            Outcome::Without => {}
            Outcome::Refused => {
                REFUSED.fetch_add(1, Relaxed);
                let hresult = super::host::take_refusal().map_or_else(
                    || if translates { "none" } else { "a shader does not translate" }.to_owned(),
                    |code| format!("{:#010x}", code as u32),
                );
                tracing::error!(
                    pipeline = %self.base.key(),
                    shaders = ?self.shaders,
                    quad,
                    hresult = %hresult,
                    "dual_pso: bank 1 refused, its draws keep bank 0's pipeline"
                );
            }
        }
        slot.publish(outcome, &CLOCK);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    lists: [u64; 2],
    fallbacks: u64,
    pendings: u64,
    waiting: u64,
    made: u64,
    refused: u64,
    identical: u64,
    same_object: u64,
}

pub(crate) fn counts() -> Counts {
    Counts {
        lists: [LISTS[0].load(Relaxed), LISTS[1].load(Relaxed)],
        fallbacks: FALLBACKS.load(Relaxed),
        pendings: PENDINGS.load(Relaxed),
        waiting: WAITING.load(Relaxed),
        made: MADE.load(Relaxed),
        refused: REFUSED.load(Relaxed),
        identical: IDENTICAL.load(Relaxed),
        same_object: SAME_OBJECT.load(Relaxed),
    }
}

impl Counts {
    pub(crate) fn window_json(&self, since: &Counts, bank_b: bool) -> String {
        format!(
            concat!(
                "{{\"bank\":{},\"lists_bank0\":{},\"lists_bank1\":{},\"bank0_served_for_refused_bank1\":{},",
                "\"bank0_served_for_pending_bank1\":{},\"bank1_waiting\":{},\"bank1_made\":{},",
                "\"bank1_refused\":{},\"bank1_same_code_as_bank0\":{},\"bank1_same_object_as_bank0\":{}}}"
            ),
            u8::from(bank_b),
            self.lists[0].saturating_sub(since.lists[0]),
            self.lists[1].saturating_sub(since.lists[1]),
            self.fallbacks.saturating_sub(since.fallbacks),
            self.pendings.saturating_sub(since.pendings),
            self.waiting,
            self.made,
            self.refused,
            self.identical,
            self.same_object,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T253: usize = 2;
    const FAST_MATH: usize = 8;
    const LOAD_VECTORIZE_ALIGN: usize = 10;
    const W9_PR2692: usize = 11;
    const W9_PR1635: usize = 12;
    const W9_PR3145_SEL: usize = 13;
    const W9_PR1511: usize = 14;
    const WAVE2B_AST_FINGERPRINT: &str = "f49c4690bc26364f1ae8cc86ba9bbe9784bd0ef7c74a969feec5e99e723f9ad2";
    const BASE_KEYS: [&str; 3] =
        ["fcbbf58271757aad7df17350de53915c", "b830cedb848b602688cb7bfd4183d19d", "90f49dd723b99f1c500de51a2d5195df"];
    const BASE_BLOBS: [&str; 2] = ["f0093c7f14f5dff31b30c20ad5f1e3a3", "9402d2bc73e94e1548e2a550a55f878f"];
    const BASE_CODE: [(&str, &str, &str); 6] = [
        (
            "ms-fp16-pack2",
            "3d2c54ab0db5d9e10216c9b008f9979768a8862df81bc77d8c72087cd77d9103",
            "3d2c54ab0db5d9e10216c9b008f9979768a8862df81bc77d8c72087cd77d9103",
        ),
        (
            "ps-fp16-pack2",
            "d325d83b296847f47011235aeadbabfc06a7ef52e80880bdfd0bfab96173db74",
            "3b813541534fc3ce7078b87070dc8d0c110381f698d2416e7f746d7845dafb55",
        ),
        (
            "vs-fp16-pack2",
            "fa711cd21620167165b561b9a29accbf5a72b9e54930c729298fb98ce384a182",
            "fa711cd21620167165b561b9a29accbf5a72b9e54930c729298fb98ce384a182",
        ),
        (
            "dead_lds_cs",
            "1eee184601c49020848de8eecd7725ebf67e6c7f53c93b3eb6ada16dd4b9119c",
            "1eee184601c49020848de8eecd7725ebf67e6c7f53c93b3eb6ada16dd4b9119c",
        ),
        (
            "sparse_lds_cs",
            "31bfbc8307296a36f54bed85cdff31e19ab2a0371082c40cb29a826c2589be0e",
            "31bfbc8307296a36f54bed85cdff31e19ab2a0371082c40cb29a826c2589be0e",
        ),
        (
            "mesh-alloc-elected",
            "477c7231db507496ca749d6038f53e41d205bbc9a3bedfcf215b53c578d31b79",
            "477c7231db507496ca749d6038f53e41d205bbc9a3bedfcf215b53c578d31b79",
        ),
    ];
    const MOVED: [&str; 48] = [
        "W6-MESH-F16-INTRINSIC-SRAM ms-fp16-pack2 code=true",
        "W5-MESH-ALLOC-V2 ms-fp16-pack2 code=false",
        "W4-MESH-FP16-IO ms-fp16-pack2 code=true",
        "W4-FAST-MATH ms-fp16-pack2 code=false",
        "W4-LOAD-VECTORIZE-ALIGN ms-fp16-pack2 code=false",
        "W9-PR2692 ms-fp16-pack2 code=false",
        "W9-PR1635 ms-fp16-pack2 code=false",
        "W9-PR3145-SEL ms-fp16-pack2 code=false",
        "W9-PR1511 ms-fp16-pack2 code=false",
        "W6-MESH-F16-INTRINSIC-SRAM ps-fp16-pack2 code=true",
        "W4-MESH-FP16-IO ps-fp16-pack2 code=true",
        "W4-FAST-MATH ps-fp16-pack2 code=false",
        "W4-LOAD-VECTORIZE-ALIGN ps-fp16-pack2 code=false",
        "W9-PR2692 ps-fp16-pack2 code=false",
        "W9-PR1635 ps-fp16-pack2 code=false",
        "W9-PR3145-SEL ps-fp16-pack2 code=false",
        "W9-PR1511 ps-fp16-pack2 code=false",
        "W6-MESH-F16-INTRINSIC-SRAM vs-fp16-pack2 code=true",
        "W4-MESH-FP16-IO vs-fp16-pack2 code=true",
        "W4-FAST-MATH vs-fp16-pack2 code=false",
        "W4-LOAD-VECTORIZE-ALIGN vs-fp16-pack2 code=false",
        "W9-PR2692 vs-fp16-pack2 code=false",
        "W9-PR1635 vs-fp16-pack2 code=false",
        "W9-PR3145-SEL vs-fp16-pack2 code=false",
        "W9-PR1511 vs-fp16-pack2 code=false",
        "W6-MESH-F16-INTRINSIC-SRAM dead_lds_cs code=true",
        "W5-RAYQUERY-DEAD-LDS dead_lds_cs code=true",
        "W4-LOAD-VECTORIZE-ALIGN dead_lds_cs code=false",
        "W9-PR2692 dead_lds_cs code=false",
        "W9-PR1635 dead_lds_cs code=false",
        "W9-PR3145-SEL dead_lds_cs code=false",
        "W9-PR1511 dead_lds_cs code=false",
        "W6-MESH-F16-INTRINSIC-SRAM sparse_lds_cs code=true",
        "W5-RAYQUERY-DEAD-LDS sparse_lds_cs code=true",
        "W7-CS-BARRIER-TGSM sparse_lds_cs code=true",
        "W4-LOAD-VECTORIZE-ALIGN sparse_lds_cs code=false",
        "W9-PR2692 sparse_lds_cs code=false",
        "W9-PR1635 sparse_lds_cs code=false",
        "W9-PR3145-SEL sparse_lds_cs code=false",
        "W9-PR1511 sparse_lds_cs code=false",
        "W6-MESH-F16-INTRINSIC-SRAM mesh-alloc-elected code=false",
        "W5-MESH-ALLOC-V2 mesh-alloc-elected code=true",
        "W4-FAST-MATH mesh-alloc-elected code=false",
        "W4-LOAD-VECTORIZE-ALIGN mesh-alloc-elected code=false",
        "W9-PR2692 mesh-alloc-elected code=false",
        "W9-PR1635 mesh-alloc-elected code=false",
        "W9-PR3145-SEL mesh-alloc-elected code=false",
        "W9-PR1511 mesh-alloc-elected code=false",
    ];

    fn fixtures() -> Vec<(&'static str, &'static [u8])> {
        vec![
            ("ms-fp16-pack2", &include_bytes!("../../../larp-shader/tests/mesh-fp16-io/ms-fp16-pack2.bin")[..]),
            ("ps-fp16-pack2", &include_bytes!("../../../larp-shader/tests/mesh-fp16-io/ps-fp16-pack2.bin")[..]),
            ("vs-fp16-pack2", &include_bytes!("../../../larp-shader/tests/mesh-fp16-io/vs-fp16-pack2.bin")[..]),
            ("dead_lds_cs", &include_bytes!("../../../larp-shader/tests/rayquery-dead-lds/dead_lds_cs.bin")[..]),
            ("sparse_lds_cs", &include_bytes!("../../../larp-shader/tests/rayquery-dead-lds/sparse_lds_cs.bin")[..]),
            ("mesh-alloc-elected", &include_bytes!("../../../larp-shader/tests/mesh-alloc/elected.bin")[..]),
        ]
    }

    fn all_off() -> Vec<(usize, bool)> {
        (0..TRANSLATOR.len()).map(|i| (i, false)).collect()
    }

    fn only(toggle: usize) -> Vec<(usize, bool)> {
        (0..TRANSLATOR.len()).map(|i| (i, i == toggle)).collect()
    }

    fn key(container: &[u8], opts: &[(usize, bool)]) -> [u8; 32] {
        translating(opts, || emit::rules_for(container))
    }

    fn hex(code: Option<Vec<u8>>) -> String {
        code.map_or_else(|| "none".to_owned(), |dxil| blake3::hash(&dxil).to_hex().to_string())
    }

    fn code(container: &[u8], opts: &[(usize, bool)]) -> String {
        translating(opts, || hex(emit::translate(container).ok().map(|t| t.dxil)))
    }

    fn quad_code(container: &[u8], opts: &[(usize, bool)]) -> String {
        translating(opts, || hex(emit::translate_quad_masked(container).ok().map(|t| t.dxil)))
    }

    fn named(stage: &'static str, hash: &str) -> Arc<Shader> {
        Arc::new(Shader {
            stage,
            hash: hash.to_owned(),
            container: Vec::new(),
            translated: OnceLock::new(),
            unreplaced: OnceLock::new(),
            quad: OnceLock::new(),
            builder: OnceLock::new(),
            bank_b: false,
            twin: OnceLock::new(),
        })
    }

    #[test]
    fn the_shader_cache_fingerprint_uses_ast_sources_digest_and_wave2b_switches() {
        let mut hash = blake3::Hasher::new();
        hash.update(&crate::shader_cache::ast_sources_digest());
        for name in larp_shader::SWITCHES {
            hash.update(&(name.len() as u64).to_le_bytes());
            hash.update(name.as_bytes());
        }
        assert_eq!(hash.finalize().to_hex().as_str(), WAVE2B_AST_FINGERPRINT);
    }

    #[test]
    fn with_no_second_bank_keys_blob_names_and_code_are_those_of_the_base() {
        assert!(std::env::var_os(REPLACE_ENV).is_none(), "{REPLACE_ENV} must be unset for this test");
        assert!(std::env::var_os(OPTS_ENV).is_none(), "{OPTS_ENV} must be unset for this test");
        open().unwrap();
        let graphics =
            Arc::new(Pending::new(vec![named("vertex", "0123456789abcdef"), named("pixel", "fedcba9876543210")], None));
        let compute = Pending::new(vec![named("compute", "00112233445566ff")], None);
        let quad = Pending::quad_of(&graphics);
        assert_eq!([graphics.key(), quad.key(), compute.key()], BASE_KEYS);
        let blobs = [
            super::super::blobs::name("compute", b"root", &[b"code"], ""),
            super::super::blobs::name("graphics", b"root", &[b"vs", b"ps"], "state"),
        ];
        assert_eq!(blobs, BASE_BLOBS);
        let here: Vec<(&str, String, String)> = fixtures()
            .into_iter()
            .map(|(name, container)| {
                let bank0_key = emit::rules_for(container);
                assert_ne!(bank0_key, [0; 32], "{name} keys default-on W4/W9 toggles");
                assert_eq!(in_bank_b(|| emit::rules_for(container)), bank0_key, "{name}");
                assert_eq!(in_bank_b(|| code(container, &[])), code(container, &[]), "{name}");
                (name, code(container, &[]), quad_code(container, &[]))
            })
            .collect();
        let base: Vec<(&str, String, String)> =
            BASE_CODE.iter().map(|&(name, code, quad)| (name, code.to_owned(), quad.to_owned())).collect();
        assert_eq!(here, base);
    }

    #[test]
    fn an_unarmed_run_has_no_second_bank() {
        assert!(std::env::var_os(REPLACE_ENV).is_none(), "{REPLACE_ENV} must be unset for this test");
        assert!(std::env::var_os(OPTS_ENV).is_none(), "{OPTS_ENV} must be unset for this test");
        open().unwrap();
        assert!(!armed());
        let latch = Latch::default();
        assert!(latch.get().off());
        assert_eq!(latch.get(), Latched { bank: Bank::Off, made: 0 });
        let counted = counts();
        assert_eq!((counted.lists, counted.waiting, counted.made, counted.refused, counted.identical), ([0; 2], 0, 0, 0, 0));
        for (name, container) in fixtures() {
            let shader = super::super::shader("vertex", container);
            assert!(!differs(&shader), "{name}");
            assert!(shader.twin().is_none(), "{name}");
        }
    }

    #[test]
    fn a_toggle_moves_the_code_of_a_program_only_with_its_cache_key() {
        let off = all_off();
        let mut moved = Vec::new();
        for (name, container) in fixtures() {
            for toggle in 0..TRANSLATOR.len() {
                let on = only(toggle);
                let keys_differ = key(container, &off) != key(container, &on);
                let code_differs = code(container, &off) != code(container, &on)
                    || quad_code(container, &off) != quad_code(container, &on);
                assert!(keys_differ || !code_differs, "{} moves the code of {name} and not its key", TRANSLATOR[toggle].0);
                assert_eq!(keys_differ, rules_move_from(container, &off, &[(toggle, true)]), "{name}");
                // MOVED records the pre-W10 toggles on these fixtures.
                if keys_differ && toggle < W10_TRANSLATOR_START {
                    moved.push(format!("{} {name} code={code_differs}", TRANSLATOR[toggle].0));
                }
            }
        }
        assert_eq!(moved, MOVED, "{moved:#?}");
    }

    fn rules_move_from(container: &[u8], bank_a: &[(usize, bool)], bank_b: &[(usize, bool)]) -> bool {
        translating(bank_a, || rules_move(container, bank_b))
    }

    #[test]
    fn the_two_banks_of_a_differing_toggle_have_distinct_keys_and_code() {
        let ms = fixtures()[0].1;
        let bank_a = all_off();
        let bank_b = only(MESH_FP16_IO);
        assert_ne!(key(ms, &bank_a), key(ms, &bank_b));
        assert_ne!(code(ms, &bank_a), code(ms, &bank_b));
        assert_ne!(code(ms, &bank_b), "none");
        assert!(rules_move_from(ms, &bank_a, &[(MESH_FP16_IO, true)]));
        assert!(!rules_move_from(ms, &bank_a, &[(MESH_FP16_IO, false)]));
        assert!(!rules_move_from(ms, &bank_a, &[]));
        let in_scope = |opts: &[(usize, bool)]| {
            translating(&bank_a, || scoped(opts, || (emit::rules_for(ms), hex(emit::translate(ms).ok().map(|t| t.dxil)))))
        };
        assert_eq!(in_scope(&[]), (key(ms, &bank_a), code(ms, &bank_a)));
        assert_eq!(in_scope(&[(MESH_FP16_IO, true)]), (key(ms, &bank_b), code(ms, &bank_b)));
        let cs = fixtures()[3].1;
        assert!(!rules_move_from(cs, &bank_a, &[(MESH_FP16_IO, true)]));
        assert_eq!(code(cs, &bank_a), code(cs, &bank_b));
    }

    #[test]
    fn the_t253_bypass_moves_the_key_and_the_code_of_the_oracle_program() {
        let Some(oracles) = std::env::var_os("LARP_ORACLE_DIR").map(std::path::PathBuf::from) else {
            println!("T253 oracle program: not checked, LARP_ORACLE_DIR is unset");
            return;
        };
        let container = std::fs::read(oracles.join("shaders/desc_waterfall.bin")).unwrap();
        let bank_a = all_off();
        let bank_b = only(T253);
        assert_ne!(key(&container, &bank_a), key(&container, &bank_b));
        assert_ne!(code(&container, &bank_a), code(&container, &bank_b));
        assert_ne!(code(&container, &bank_b), "none");
        assert!(rules_move_from(&container, &bank_a, &[(T253, true)]));
        println!("T253 oracle program: checked, key and code differ between the banks");
    }

    #[test]
    fn the_second_bank_scope_carries_its_toggles_and_its_folder() {
        let before: Vec<bool> = TRANSLATOR.iter().map(|t| (t.1)()).collect();
        let now = || {
            (crate::shader_replace::in_bank_b_now(), TRANSLATOR.iter().map(|t| (t.1)()).collect::<Vec<bool>>())
        };
        assert_eq!(now(), (false, before.clone()));
        let mut expected = before.clone();
        expected[T253] = true;
        expected[FAST_MATH] = true;
        assert_eq!(scoped(&[(T253, true), (FAST_MATH, true)], now), (true, expected.clone()));
        assert_eq!(translating(&[(T253, true), (FAST_MATH, true)], now), (false, expected));
        assert_eq!(scoped(&[], now), (true, before.clone()));
        assert_eq!(scoped(&[(T253, true)], || scoped(&[(T253, false)], now)), (true, before.clone()));
        assert_eq!(now(), (false, before));
    }

    #[test]
    fn the_second_bank_takes_only_translator_toggles_of_this_build() {
        assert_eq!(parse_opts(""), Ok(Vec::new()));
        assert_eq!(parse_opts("W5-T253-BYPASS=1, W4-FAST-MATH=0"), Ok(vec![(FAST_MATH, false), (T253, true)]));
        for id in TRANSLATOR.iter().map(|t| t.0) {
            assert_eq!(parse_opts(&format!("{id}=1")).map(|named| named.len()), Ok(1), "{id}");
        }
        for refused in
            ["W9-UNKNOWN-TOGGLE=1", "W2-UNLOCK-FPS=1", "LARP-PSO-BANK=1", "W5-T253-BYPASS", "W5-T253-BYPASS=2"]
        {
            let why = parse_opts(refused).unwrap_err();
            assert!(why.starts_with(OPTS_ENV), "{refused}: {why}");
        }
    }

    #[test]
    fn the_load_vectorize_align_bank_is_default_on_and_flips_off_in_bank_1() {
        assert_eq!(TRANSLATOR[LOAD_VECTORIZE_ALIGN].0, "W4-LOAD-VECTORIZE-ALIGN");
        assert!((TRANSLATOR[LOAD_VECTORIZE_ALIGN].1)());
        let off = config_of("W4-LOAD-VECTORIZE-ALIGN=0", false, false).unwrap();
        assert!(off.armed());
        assert_eq!(off.opts, vec![(LOAD_VECTORIZE_ALIGN, false)]);
        assert!(config_of("W4-LOAD-VECTORIZE-ALIGN=1", false, false).is_err());
        let kept_on = parse_opts("W4-LOAD-VECTORIZE-ALIGN=1").unwrap();
        for (name, container) in fixtures() {
            let bank_0 = (code(container, &[]), quad_code(container, &[]));
            assert_eq!((code(container, &kept_on), quad_code(container, &kept_on)), bank_0, "{name}");
            assert_ne!(code(container, &off.opts), "none", "{name}");
            assert!(differs_in(&off, &super::super::shader("vertex", container)), "{name}");
        }
        let Some(oracles) = std::env::var_os("LARP_ORACLE_DIR").map(std::path::PathBuf::from) else {
            println!("W4-LOAD-VECTORIZE-ALIGN mesh oracles: not checked, LARP_ORACLE_DIR is unset");
            return;
        };
        let mut meshes: Vec<std::path::PathBuf> = std::fs::read_dir(oracles.join("mesh-shaders"))
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|x| x == "dxbc"))
            .collect();
        meshes.sort();
        assert!(!meshes.is_empty());
        let mut distinct = 0;
        for path in &meshes {
            let container = std::fs::read(path).unwrap();
            let bank_0 = code(&container, &[]);
            assert_eq!(code(&container, &kept_on), bank_0, "{path:?}");
            let bank_1 = code(&container, &off.opts);
            if bank_0 != "none" && bank_1 != "none" && bank_1 != bank_0 {
                distinct += 1;
            }
        }
        assert!(distinct > 0, "W4-LOAD-VECTORIZE-ALIGN gives no mesh oracle its own bank-1 code");
        println!("W4-LOAD-VECTORIZE-ALIGN mesh oracles: {distinct} of {} have their own bank-1 code", meshes.len());
    }

    #[test]
    fn w10_translator_toggles_flip_independently_in_bank_1() {
        let expected = [
            ("W10-PR3260", true),
            ("W10-PR3854-LINEAR-ATLAS", false),
            ("W10-MESH-DYN-COUNTS", false),
            ("W10-PR3908", false),
            ("W10-PR3510", false),
            ("W10-PR3883", false),
            ("W10-PR3887", false),
            ("W10-PR3825", false),
        ];
        larp_core::opts::consult_registered();
        let registry = larp_core::opts::snapshot();
        let current = || TRANSLATOR.map(|(_, enabled, _)| enabled());
        let bank_0 = current();
        assert_eq!(TRANSLATOR.len(), W10_TRANSLATOR_START + expected.len());
        for (idx, (name, default)) in (W10_TRANSLATOR_START..).zip(expected) {
            assert_eq!(TRANSLATOR[idx].0, name);
            assert!(registry.entries.iter().any(|e| e.id == name && e.on == default && e.consulted), "{name}");
            assert_eq!(bank_0[idx], default, "{name}");
            assert!(config_of(&format!("{name}={}", u8::from(default)), false, false).is_err(), "{name} matches Bank 0");

            let config = config_of(&format!("{name}={}", u8::from(!default)), false, false).unwrap();
            assert!(config.armed(), "{name}");
            assert_eq!(config.opts, vec![(idx, !default)]);
            assert_eq!(config.flips.iter().filter(|&&flip| flip).count(), 1);
            assert!(config.flips[idx]);

            let mut bank_1 = bank_0;
            bank_1[idx] = !default;
            assert_eq!(scoped(&config.opts, current), bank_1);
            assert_eq!(current(), bank_0);
        }
    }

    #[test]
    fn the_wave2b_tier_b_toggles_keep_expected_defaults_and_flip_independently_in_bank_1() {
        let expected = [
            (W9_PR2692, "W9-PR2692", true),
            (W9_PR1635, "W9-PR1635", false),
            (W9_PR3145_SEL, "W9-PR3145-SEL", false),
            (W9_PR1511, "W9-PR1511", false),
        ];
        for (idx, name, default) in expected {
            assert_eq!(TRANSLATOR[idx].0, name);
            assert_eq!((TRANSLATOR[idx].1)(), default, "{name} default in Bank 0");
            let flipped = config_of(&format!("{name}={}", u8::from(!default)), false, false).unwrap();
            assert!(flipped.armed(), "{name} flip must arm Bank 1");
            assert_eq!(flipped.opts, vec![(idx, !default)]);
            assert!(config_of(&format!("{name}={}", u8::from(default)), false, false).is_err(), "{name} default matches Bank 0");
            let same = parse_opts(&format!("{name}={}", u8::from(default))).unwrap();
            for (fname, container) in fixtures() {
                let bank_0 = (code(container, &[]), quad_code(container, &[]));
                assert_eq!((code(container, &same), quad_code(container, &same)), bank_0, "{name} {fname}");
                assert_ne!(code(container, &flipped.opts), "none", "{name} {fname}");
                assert!(differs_in(&flipped, &super::super::shader("vertex", container)), "{name} {fname}");
            }
        }
        let Some(oracles) = std::env::var_os("LARP_ORACLE_DIR").map(std::path::PathBuf::from) else {
            println!("Wave 2B Tier-B oracles: not checked, LARP_ORACLE_DIR is unset");
            return;
        };
        let mut containers: Vec<(String, Vec<u8>)> = Vec::new();
        for dir in ["mesh-shaders", "shaders"] {
            let p = oracles.join(dir);
            if let Ok(rd) = std::fs::read_dir(&p) {
                for entry in rd.flatten() {
                    let path = entry.path();
                    if path.extension().is_some_and(|x| x == "dxbc" || x == "bin") {
                        containers.push((path.display().to_string(), std::fs::read(&path).unwrap()));
                    }
                }
            }
        }
        containers.sort_by(|a, b| a.0.cmp(&b.0));
        assert!(!containers.is_empty());
        for (_, name, default) in expected {
            let flipped = config_of(&format!("{name}={}", u8::from(!default)), false, false).unwrap();
            let same = parse_opts(&format!("{name}={}", u8::from(default))).unwrap();
            let mut distinct = 0usize;
            let mut translated = 0usize;
            for (cname, bytes) in &containers {
                let bank_0 = code(bytes, &[]);
                assert_eq!(code(bytes, &same), bank_0, "{name} default mismatch on {cname}");
                let bank_1 = code(bytes, &flipped.opts);
                if bank_0 != "none" {
                    assert_ne!(bank_1, "none", "{name} broke translation on {cname}");
                    translated += 1;
                    if bank_1 != bank_0 {
                        distinct += 1;
                    }
                }
            }
            println!("{name} oracles: {distinct} of {translated} translated oracles have distinct bank-1 code");
            assert!(translated > 0);
        }
    }

    #[test]
    fn forced_twins_give_every_shader_a_second_bank_pipeline_even_with_identical_code() {
        assert!(force_twins_from(Some(std::ffi::OsStr::new("1"))));
        assert!(force_twins_from(Some(std::ffi::OsStr::new(" 1 "))));
        for off in [None, Some(""), Some("0"), Some("true"), Some("yes")] {
            assert!(!force_twins_from(off.map(std::ffi::OsStr::new)), "{off:?}");
        }
        let unarmed = config_of("", false, false).unwrap();
        let identical_folder = config_of("", true, false).unwrap();
        let forced = config_of("", false, true).unwrap();
        let forced_with_folder = config_of("", true, true).unwrap();
        assert!(!unarmed.armed());
        assert!(identical_folder.armed() && forced.armed() && forced_with_folder.armed());
        for (name, container) in fixtures() {
            let shader = super::super::shader("vertex", container);
            assert!(!differs_in(&unarmed, &shader), "{name}");
            assert!(!differs_in(&identical_folder, &shader), "{name}");
            assert!(differs_in(&forced, &shader), "{name}");
            assert!(differs_in(&forced_with_folder, &shader), "{name}");
        }
        assert!(config_of("W5-T253-BYPASS=0", false, true).is_err());
    }

    #[test]
    fn a_list_keeps_the_bank_it_latched_until_it_is_cleared() {
        let a = Latched { bank: Bank::A, made: 3 };
        let b = Latched { bank: Bank::B, made: 4 };
        let published = Cell::new(a);
        let asked = Cell::new(0);
        let read = || {
            asked.set(asked.get() + 1);
            published.get()
        };
        let list = Latch::default();
        assert_eq!(list.get_with(read), a);
        published.set(b);
        for _ in 0..3 {
            assert_eq!(list.get_with(read), a);
        }
        assert_eq!(asked.get(), 1);
        let next = Latch::default();
        assert_eq!(next.get_with(read), b);
        list.clear();
        assert_eq!(list.get_with(read), b);
        published.set(a);
        assert_eq!(list.get_with(read), b);
        assert_eq!(next.get_with(read), b);
        assert_eq!(asked.get(), 3);
    }

    #[test]
    fn a_list_never_takes_up_a_pipeline_made_after_it_latched() {
        let clock = Clock::new();
        let slot = Slot::new();
        let other = Slot::<&str>::new();
        let latch = |clock: &Clock| Latched { bank: Bank::B, made: clock.now() };
        let early = latch(&clock);
        assert!(slot.seen_by(early).is_none());
        slot.publish(Outcome::Made("bank 1"), &clock);
        assert!(slot.seen_by(early).is_none());
        let later = latch(&clock);
        assert!(matches!(slot.seen_by(later), Some(Outcome::Made("bank 1"))));
        other.publish(Outcome::Refused, &clock);
        assert!(other.seen_by(later).is_none());
        assert!(other.seen_by(early).is_none());
        let last = latch(&clock);
        assert!(matches!(other.seen_by(last), Some(Outcome::Refused)));
        assert!(matches!(slot.seen_by(last), Some(Outcome::Made("bank 1"))));
        slot.publish(Outcome::Refused, &clock);
        assert_eq!(latch(&clock), last);
        assert!(matches!(slot.seen_by(last), Some(Outcome::Made("bank 1"))));
        assert!(slot.seen_by(early).is_none());
    }

    #[test]
    fn a_refused_second_bank_draws_with_the_first() {
        let a = "bank 0";
        let refused = outcome_of(false, true, None::<&str>);
        assert!(matches!(refused, Outcome::Refused));
        assert_eq!(serve(&a, Some(&refused), Bank::B), (&a, Served::Fallback));
        let untranslated = outcome_of(false, false, None::<&str>);
        assert!(matches!(untranslated, Outcome::Refused));
        assert_eq!(serve(&a, Some(&untranslated), Bank::B), (&a, Served::Fallback));
        assert_eq!(serve(&a, None, Bank::B), (&a, Served::Pending));
        let made = outcome_of(false, true, Some("bank 1"));
        assert_eq!(serve(&a, Some(&made), Bank::B), (&"bank 1", Served::Own));
        for bank in [Bank::Off, Bank::A, Bank::Unlatched] {
            for b in [None, Some(&made), Some(&refused)] {
                assert_eq!(serve(&a, b, bank), (&a, Served::Own));
            }
        }
    }

    #[test]
    fn a_refusal_is_counted_once_per_lookup_and_a_bank_of_its_own_is_not() {
        let before = counts();
        count(Served::Own);
        assert_eq!(counts(), before);
        count(Served::Fallback);
        count(Served::Pending);
        count(Served::Pending);
        let after = counts();
        assert_eq!(after.fallbacks - before.fallbacks, 1);
        assert_eq!(after.pendings - before.pendings, 2);
    }

    #[test]
    fn a_quad_variant_follows_its_pipeline_bank() {
        let a = "bank 0 variant";
        let made = outcome_of(false, true, Some("bank 1"));
        let refused = outcome_of(false, true, None::<&str>);
        let variant = outcome_of(true, true, Some("bank 1 variant"));
        let without = outcome_of(true, false, None::<&str>);
        assert!(matches!(without, Outcome::Without));
        let variant_refused = outcome_of(true, true, None::<&str>);
        assert!(matches!(variant_refused, Outcome::Refused));
        let b = Bank::B;
        assert_eq!(serve_quad(Some(&a), Some(&made), Some(&variant), b), (Some(&"bank 1 variant"), Served::Own));
        assert_eq!(serve_quad(None, Some(&made), Some(&variant), b), (Some(&"bank 1 variant"), Served::Own));
        assert_eq!(serve_quad(Some(&a), Some(&made), Some(&without), b), (None, Served::Own));
        assert_eq!(serve_quad(Some(&a), Some(&made), Some(&variant_refused), b), (Some(&a), Served::Fallback));
        assert_eq!(serve_quad(Some(&a), Some(&made), None, b), (None, Served::Pending));
        assert_eq!(serve_quad(Some(&a), Some(&refused), Some(&variant), b), (Some(&a), Served::Own));
        assert_eq!(serve_quad(Some(&a), None, Some(&variant), b), (Some(&a), Served::Own));
        for bank in [Bank::Off, Bank::A] {
            assert_eq!(serve_quad(Some(&a), Some(&made), Some(&variant), bank), (Some(&a), Served::Own));
            assert_eq!(serve_quad(None, Some(&made), Some(&variant), bank), (None, Served::Own));
        }
    }

    #[test]
    fn a_slot_is_queued_by_its_first_want_only() {
        let slot = Slot::<u8>::new();
        assert!(slot.first_want());
        assert!(!slot.first_want());
        assert!(!slot.first_want());
    }

    #[test]
    fn a_window_line_counts_what_its_lists_latched() {
        let since = Counts { lists: [10, 4], fallbacks: 2, pendings: 7, ..Counts::default() };
        let now = Counts {
            lists: [10, 9],
            fallbacks: 2,
            pendings: 8,
            waiting: 1,
            made: 30,
            refused: 1,
            identical: 2,
            same_object: 0,
        };
        assert_eq!(
            now.window_json(&since, true),
            concat!(
                "{\"bank\":1,\"lists_bank0\":0,\"lists_bank1\":5,\"bank0_served_for_refused_bank1\":0,",
                "\"bank0_served_for_pending_bank1\":1,\"bank1_waiting\":1,\"bank1_made\":30,",
                "\"bank1_refused\":1,\"bank1_same_code_as_bank0\":2,\"bank1_same_object_as_bank0\":0}"
            )
        );
    }

    #[test]
    fn same_code_short_circuit_reuses_bank0_only_when_root_sig_flags_also_match() {
        // (a) Identical shader + identical root-sig flags -> reuses Bank 0 object with ZERO compile call.
        let mut compiles = 0u32;
        let (outcome, same_object) = resolve_bank1_outcome(
            false,
            true,
            true,
            RootDataStatic::Off,
            RootDataStatic::Off,
            false,
            false,
            || {
                compiles += 1;
                Some("compiled bank 1")
            },
        );
        assert!(matches!(outcome, Outcome::ReuseBank0));
        assert!(same_object);
        assert_eq!(compiles, 0, "short-circuit must not invoke CreatePipelineState");
        let bank0 = "bank 0 pso";
        assert_eq!(serve(&bank0, Some(&outcome), Bank::B), (&bank0, Served::Own));
        assert_eq!(serve_quad(Some(&bank0), Some(&outcome), Some(&Outcome::ReuseBank0), Bank::B), (Some(&bank0), Served::Own));

        // (b) Identical shader + DIFFERENT root-sig flags (W9-ROOT-DATA-STATIC=1) -> builds distinct Bank 1 PSO.
        let mut compiles_distinct = 0u32;
        let (outcome_static, same_object_static) = resolve_bank1_outcome(
            false,
            true,
            true,
            RootDataStatic::Off,
            RootDataStatic::Safe,
            false,
            false,
            || {
                compiles_distinct += 1;
                Some("bank 1 DATA_STATIC PSO")
            },
        );
        assert!(matches!(outcome_static, Outcome::Made("bank 1 DATA_STATIC PSO")));
        assert!(!same_object_static);
        assert_eq!(compiles_distinct, 1, "changed root-sig flags must compile a distinct Bank 1 PSO");
        assert_eq!(
            serve(&bank0, Some(&outcome_static), Bank::B),
            (&"bank 1 DATA_STATIC PSO", Served::Own)
        );

        // (b2) Identical shader + W9-SUPERSET-ROOT-SIG=1 (superset_root_sig_differs=true) -> builds distinct Bank 1 PSO.
        let mut compiles_superset = 0u32;
        let (outcome_superset, same_object_superset) = resolve_bank1_outcome(
            false,
            true,
            true,
            RootDataStatic::Off,
            RootDataStatic::Off,
            true,
            false,
            || {
                compiles_superset += 1;
                Some("bank 1 SUPERSET PSO")
            },
        );
        assert!(matches!(outcome_superset, Outcome::Made("bank 1 SUPERSET PSO")));
        assert!(!same_object_superset);
        assert_eq!(compiles_superset, 1, "superset_root_sig_differs must compile distinct Bank 1 PSO");
        assert_eq!(
            serve(&bank0, Some(&outcome_superset), Bank::B),
            (&"bank 1 SUPERSET PSO", Served::Own)
        );

        // (c) Different shader + identical root-sig flags -> builds distinct Bank 1 PSO.
        let (outcome_diff, same_object_diff) = resolve_bank1_outcome(
            false,
            true,
            false,
            RootDataStatic::Off,
            RootDataStatic::Off,
            false,
            false,
            || Some("bank 1 shader PSO"),
        );
        assert!(matches!(outcome_diff, Outcome::Made("bank 1 shader PSO")));
        assert!(!same_object_diff);

        // (d) force_twins=true overrides short-circuit for explicit A-vs-A null tests.
        let (outcome_forced, same_object_forced) = resolve_bank1_outcome(
            false,
            true,
            true,
            RootDataStatic::Off,
            RootDataStatic::Off,
            false,
            true,
            || Some("bank 1 forced twin"),
        );
        assert!(matches!(outcome_forced, Outcome::Made("bank 1 forced twin")));
        assert!(!same_object_forced);
    }

    #[test]
    fn superset_root_sig_bank1_toggle_arms_only_when_differing_from_bank0() {
        let on = config_of_with_policy("W9-SUPERSET-ROOT-SIG=1", false, false, RootDataStatic::Off, false).unwrap();
        assert!(on.armed());
        assert!(on.superset_root_sig);
        assert!(on.superset_root_sig_differs);
        assert!(!on.flips_any());
        assert!(!on.root_policy_differs);

        // Same as Bank 0 -> refused so an A/B never silently measures nothing.
        assert!(config_of_with_policy("W9-SUPERSET-ROOT-SIG=0", false, false, RootDataStatic::Off, false).is_err());
        assert!(config_of_with_policy("W9-SUPERSET-ROOT-SIG=1", false, false, RootDataStatic::Off, true).is_err());

        // Flipping OFF in Bank 1 when Bank 0 has Superset ON -> armed!
        let off = config_of_with_policy("W9-SUPERSET-ROOT-SIG=0", false, false, RootDataStatic::Off, true).unwrap();
        assert!(off.armed());
        assert!(!off.superset_root_sig);
        assert!(off.superset_root_sig_differs);

        // Combined W9-SUPERSET-ROOT-SIG=1 + W9-ROOT-DATA-STATIC=1 -> both active!
        let combo = config_of_with_policy(
            "W9-SUPERSET-ROOT-SIG=1,W9-ROOT-DATA-STATIC=1",
            false,
            false,
            RootDataStatic::Off,
            false,
        )
        .unwrap();
        assert!(combo.armed());
        assert!(combo.superset_root_sig);
        assert!(combo.superset_root_sig_differs);
        assert_eq!(combo.root_data_static, RootDataStatic::Safe);
        assert!(combo.root_policy_differs);
    }

    #[test]
    fn root_data_static_bank1_toggle_arms_only_when_differing_from_bank0() {
        let on = config_of_with_root("W9-ROOT-DATA-STATIC=1", false, false, RootDataStatic::Off).unwrap();
        assert!(on.armed());
        assert!(on.root_policy_differs);
        assert_eq!(on.root_data_static, RootDataStatic::Safe);
        assert!(!on.flips_any());

        let all = config_of_with_root("W9-ROOT-DATA-STATIC-ALL=1", false, false, RootDataStatic::Off).unwrap();
        assert!(all.armed());
        assert!(all.root_policy_differs);
        assert_eq!(all.root_data_static, RootDataStatic::AllReadOnly);

        // Same as Bank 0 -> refused so an A/B never silently measures nothing.
        assert!(config_of_with_root("W9-ROOT-DATA-STATIC=0", false, false, RootDataStatic::Off).is_err());
        assert!(config_of_with_root("W9-ROOT-DATA-STATIC=1", false, false, RootDataStatic::Safe).is_err());

        // Flipping OFF in Bank 1 when Bank 0 has Safe -> armed!
        let off = config_of_with_root("W9-ROOT-DATA-STATIC=0", false, false, RootDataStatic::Safe).unwrap();
        assert!(off.armed());
        assert!(off.root_policy_differs);
        assert_eq!(off.root_data_static, RootDataStatic::Off);
    }

    #[test]
    fn mesh_alloc_v2_is_default_off_in_bank0_and_cleanly_wired_into_bank1() {
        const MESH_ALLOC_V2: usize = 6;
        assert_eq!(TRANSLATOR[MESH_ALLOC_V2].0, "W5-MESH-ALLOC-V2");
        assert!(!emit::mesh_alloc_v2_enabled(), "W5-MESH-ALLOC-V2 must be default OFF in Bank 0");
        let on = config_of_with_root("W5-MESH-ALLOC-V2=1", false, false, RootDataStatic::Off).unwrap();
        assert!(on.armed());
        assert_eq!(on.opts, vec![(MESH_ALLOC_V2, true)]);
        assert!(config_of_with_root("W5-MESH-ALLOC-V2=0", false, false, RootDataStatic::Off).is_err());

        // Non-mesh fixtures are unaffected; mesh-alloc-elected produces distinct Bank-1 DXIL while ms-fp16-pack2 stays byte-identical (short-circuitable).
        for (name, container) in fixtures() {
            let bank0 = code(container, &[]);
            let bank1 = code(container, &on.opts);
            assert_ne!(bank1, "none", "{name}");
            if name == "mesh-alloc-elected" {
                assert_ne!(bank1, bank0, "{name} must emit distinct Bank-1 DXIL under W5-MESH-ALLOC-V2=1");
            } else {
                assert_eq!(bank1, bank0, "{name} should stay identical to Bank 0 for short-circuit reuse");
            }
        }
    }

    #[test]
    fn prequeue_and_prequeue_quad_queue_once_for_every_armed_mode() {
        let shader = named("pixel", "all-modes-prequeue-test");
        let mut twin = named("pixel", &shader.hash);
        Arc::get_mut(&mut twin).unwrap().bank_b = true;
        assert!(shader.twin.set(Some(twin)).is_ok());
        let shaders = [shader];
        let base = Arc::new(Pending::new(shaders.to_vec(), None));

        // Disarmed: never queues main or quad.
        prequeue_with(false, &shaders, &base, |_, _| panic!("disarmed must not prequeue"));
        prequeue_quad_with(false, &base, |_, _| panic!("disarmed must not prequeue quad"));

        // Armed (covers LARP_OPT_ACTIVE_B, LARP_SHADER_REPLACE_B, W9-ROOT-DATA-STATIC*, force_twins):
        // main and quad each queue exactly once.
        let mut queued = Vec::new();
        prequeue_quad_with(true, &base, |_, _| panic!("quad must not queue before main registers alt"));
        prequeue_with(true, &shaders, &base, |alt, quad| queued.push((alt, quad)));
        prequeue_with(true, &shaders, &base, |_, _| panic!("main prequeue must be idempotent"));
        prequeue_quad_with(true, &base, |alt, quad| queued.push((alt, quad)));
        prequeue_quad_with(true, &base, |_, _| panic!("quad prequeue must be idempotent"));

        assert_eq!(queued.iter().map(|(_, quad)| *quad).collect::<Vec<_>>(), [false, true]);
        assert!(Arc::ptr_eq(&queued[0].0, &queued[1].0));
        assert!(Arc::ptr_eq(&queued[0].0.base, &base));

        // First draw finds the exact prequeued Alt with both slots already wanted.
        let picked = alt_of(&shaders, &base).expect("draw reuses prequeued alt");
        assert!(Arc::ptr_eq(&picked, &queued[0].0));
        assert!(!picked.main.first_want());
        assert!(!picked.quad.first_want());
    }

    #[test]
    fn hold_only_bank1_workers_take_work_after_bank0_drains_and_leave_when_the_hold_ends() {
        assert_eq!(worker_threads(0), WORKERS);
        assert_eq!(worker_threads(1), WORKERS);
        assert_eq!(worker_threads(24), 24);
        for holding in [false, true] {
            for bank0 in [0, 1, 2_600] {
                assert_eq!(turn(true, holding, bank0), Turn::Take);
            }
        }
        assert_eq!(turn(false, true, 0), Turn::Take);
        assert_eq!(turn(false, true, 1), Turn::Wait);
        assert_eq!(turn(false, true, 2_600), Turn::Wait);
        assert_eq!(turn(false, false, 0), Turn::Leave);
        assert_eq!(turn(false, false, 7), Turn::Leave);

        assert_eq!(drained_by(0, 0), 0);
        assert_eq!(drained_by(0, 1_677), 0);
        assert_eq!(drained_by(2, 0), 0);
        assert_eq!(drained_by(2, 1_677), 1_677);
        assert_eq!(drained_by(24, 1), 1);
    }

    #[test]
    fn the_startup_hold_watchdog_and_phase_wait_count_bank1_jobs_beside_bank0() {
        RUNNING.fetch_add(1, Relaxed);
        WAITING.fetch_add(1_677, Relaxed);
        let held = super::super::make::waiting_all();
        WAITING.fetch_sub(1_677, Relaxed);
        RUNNING.fetch_sub(1, Relaxed);
        assert!(held >= 1_677, "bank 1's queue is part of what holds the title: {held}");
    }

    #[test]
    fn open_marks_active_translator_toggles_consulted() {
        const CHILD: &str = "LARP_TEST_TRANSLATOR_CONSULT_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "pipeline::dual::tests::open_marks_active_translator_toggles_consulted",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env(
                    larp_core::opts::ENV,
                    "W4-LOAD-VECTORIZE-ALIGN=1,W9-PR2692=1,UNKNOWN-BOGUS-TOGGLE=1",
                )
                .env_remove(OPTS_ENV)
                .env_remove(REPLACE_ENV)
                .env_remove(FORCE_TWINS_ENV)
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }

        open().unwrap();
        let snap = larp_core::opts::snapshot();
        for name in ["W4-LOAD-VECTORIZE-ALIGN", "W9-PR2692"] {
            let entry = snap
                .entries
                .iter()
                .find(|e| e.id == name)
                .unwrap_or_else(|| panic!("missing entry for {name}"));
            assert!(entry.on && entry.consulted, "{name} must be on and consulted: {entry:?}");
        }
        let unconsulted: Vec<&str> = snap
            .entries
            .iter()
            .filter(|e| e.on && !e.consulted)
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(unconsulted, ["UNKNOWN-BOGUS-TOGGLE"]);
    }
}
