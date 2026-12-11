use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::opts::{Snapshot, Source};


/// A sum that only grows; a report gives it since the start and over the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Counter {
    Draws,
    Dispatches,
    SkippedDraws,
    PsosCompiled,
    LoopCapHits,
    RtMissingBlas,
    SnapshotBytes,
    SnapshotBuffers,
    CardedBytes,
}

impl Counter {
    pub const ALL: [Counter; 9] = [
        Counter::Draws,
        Counter::Dispatches,
        Counter::SkippedDraws,
        Counter::PsosCompiled,
        Counter::LoopCapHits,
        Counter::RtMissingBlas,
        Counter::SnapshotBytes,
        Counter::SnapshotBuffers,
        Counter::CardedBytes,
    ];

    fn place(self) -> (&'static str, &'static str) {
        match self {
            Counter::Draws => ("completeness", "draws"),
            Counter::Dispatches => ("completeness", "dispatches"),
            Counter::SkippedDraws => ("completeness", "skipped_draws"),
            Counter::PsosCompiled => ("completeness", "psos_compiled"),
            Counter::LoopCapHits => ("completeness", "loop_cap_hits"),
            Counter::RtMissingBlas => ("completeness", "rt_missing_blas"),
            Counter::SnapshotBytes => ("shadow", "snapshot_bytes"),
            Counter::SnapshotBuffers => ("shadow", "snapshot_buffers"),
            Counter::CardedBytes => ("shadow", "carded_bytes"),
        }
    }
}

/// Why submissions sent ahead were settled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Settle {
    SyncSubmitOrPresent,
    MemoryValueWait,
    TitleMemoryChanged,
    TitleMemoryRead,
    OwnStep,
    ListsInAir,
    FenceWait,
    Other,
}

impl Settle {
    pub const ALL: [Settle; 8] = [
        Settle::SyncSubmitOrPresent,
        Settle::MemoryValueWait,
        Settle::TitleMemoryChanged,
        Settle::TitleMemoryRead,
        Settle::OwnStep,
        Settle::ListsInAir,
        Settle::FenceWait,
        Settle::Other,
    ];

    fn key(self) -> &'static str {
        match self {
            Settle::SyncSubmitOrPresent => "sync_submit_or_present",
            Settle::MemoryValueWait => "memory_value_wait",
            Settle::TitleMemoryChanged => "title_memory_changed",
            Settle::TitleMemoryRead => "title_memory_read",
            Settle::OwnStep => "own_step",
            Settle::ListsInAir => "lists_in_air",
            Settle::FenceWait => "fence_wait",
            Settle::Other => "other",
        }
    }
}

/// A value as it is now; a report gives the last one set, `null` until one is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Gauge {
    FrameRateCap,
    OutputWidth,
    OutputHeight,
    RenderWidth,
    RenderHeight,
    UpscaleWidth,
    UpscaleHeight,
    GpuUploadHeapSupported,
    PixMarkers,
    TlsWatchInstalled,
    TlsWatchThreadsArmed,
    TlsWatchHits,
    CommitChargeBytes,
    CommitChargePeakBytes,
    CommitChargePeakMib,
    WorkingSetBytes,
    WorkingSetPeakBytes,
    CardPoolBytes,
    PcPoolBytes,
    CardHeapFreeBytes,
    PcHeapFreeBytes,
    CardCopyBytes,
    CardCopyBeforeBytes,
}

impl Gauge {
    pub const ALL: [Gauge; 23] = [
        Gauge::FrameRateCap,
        Gauge::OutputWidth,
        Gauge::OutputHeight,
        Gauge::RenderWidth,
        Gauge::RenderHeight,
        Gauge::UpscaleWidth,
        Gauge::UpscaleHeight,
        Gauge::GpuUploadHeapSupported,
        Gauge::PixMarkers,
        Gauge::TlsWatchInstalled,
        Gauge::TlsWatchThreadsArmed,
        Gauge::TlsWatchHits,
        Gauge::CommitChargeBytes,
        Gauge::CommitChargePeakBytes,
        Gauge::CommitChargePeakMib,
        Gauge::WorkingSetBytes,
        Gauge::WorkingSetPeakBytes,
        Gauge::CardPoolBytes,
        Gauge::PcPoolBytes,
        Gauge::CardHeapFreeBytes,
        Gauge::PcHeapFreeBytes,
        Gauge::CardCopyBytes,
        Gauge::CardCopyBeforeBytes,
    ];

    fn place(self) -> (&'static str, &'static str, bool) {
        match self {
            Gauge::FrameRateCap => ("config", "frame_rate_cap", false),
            Gauge::OutputWidth => ("config", "output_width", false),
            Gauge::OutputHeight => ("config", "output_height", false),
            Gauge::RenderWidth => ("config", "render_width", false),
            Gauge::RenderHeight => ("config", "render_height", false),
            Gauge::UpscaleWidth => ("config", "upscale_width", false),
            Gauge::UpscaleHeight => ("config", "upscale_height", false),
            Gauge::GpuUploadHeapSupported => ("config", "gpu_upload_heap_supported", true),
            Gauge::PixMarkers => ("diagnostics", "pix_markers", true),
            Gauge::TlsWatchInstalled => ("diagnostics", "tls_watch_installed", true),
            Gauge::TlsWatchThreadsArmed => ("diagnostics", "tls_watch_threads_armed", false),
            Gauge::TlsWatchHits => ("diagnostics", "tls_watch_hits", false),
            Gauge::CommitChargeBytes => ("memory", "commit_charge_bytes", false),
            Gauge::CommitChargePeakBytes => ("memory", "commit_charge_peak_bytes", false),
            Gauge::CommitChargePeakMib => ("memory", "commit_charge_peak_mib", false),
            Gauge::WorkingSetBytes => ("memory", "working_set_bytes", false),
            Gauge::WorkingSetPeakBytes => ("memory", "working_set_peak_bytes", false),
            Gauge::CardPoolBytes => ("memory", "card_pool_bytes", false),
            Gauge::PcPoolBytes => ("memory", "pc_pool_bytes", false),
            Gauge::CardHeapFreeBytes => ("memory", "card_heap_free_bytes", false),
            Gauge::PcHeapFreeBytes => ("memory", "pc_heap_free_bytes", false),
            Gauge::CardCopyBytes => ("memory", "card_copy_bytes", false),
            Gauge::CardCopyBeforeBytes => ("memory", "card_copy_before_bytes", false),
        }
    }
}

const COUNTERS: usize = Counter::ALL.len();
const REASONS: usize = Settle::ALL.len();
const GAUGES: usize = Gauge::ALL.len();
const UNSET: u64 = u64::MAX;

const FINE_NS: u64 = 20_000;
const FINE: usize = 5_000;
const COARSE_NS: u64 = 5_000_000;
const COARSE: usize = 1_980;
const FINE_END_NS: u64 = FINE as u64 * FINE_NS;
/// Frame-time buckets: 20 µs wide below 100 ms, 5 ms wide below 10 s, then one for the rest.
pub const BUCKETS: usize = FINE + COARSE + 1;
const SLOW_NS: u64 = 50_000_000;

static ON: AtomicBool = AtomicBool::new(false);
static EPOCH: OnceLock<Instant> = OnceLock::new();
static COUNTS: [AtomicU64; COUNTERS] = [const { AtomicU64::new(0) }; COUNTERS];
static TRACKED: AtomicU64 = AtomicU64::new(0);
static SETTLES: [[AtomicU64; 2]; REASONS] = [const { [const { AtomicU64::new(0) }; 2] }; REASONS];
static VALUES: [AtomicU64; GAUGES] = [const { AtomicU64::new(UNSET) }; GAUGES];
static FRAME_BUCKETS: [AtomicU64; BUCKETS] = [const { AtomicU64::new(0) }; BUCKETS];
static FRAME_NANOS: AtomicU64 = AtomicU64::new(0);
static SLOW_FRAMES: AtomicU64 = AtomicU64::new(0);
static FIRST_PRESENT: AtomicU64 = AtomicU64::new(0);
static LAST_PRESENT: AtomicU64 = AtomicU64::new(0);
static SAMPLERS: Mutex<Vec<fn()>> = Mutex::new(Vec::new());
static WRITER: Mutex<Option<Writer>> = Mutex::new(None);
static LABELS: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

pub fn label(key: &str, value: String) {
    let mut labels = LABELS.lock().unwrap_or_else(|e| e.into_inner());
    match labels.iter_mut().find(|(known, _)| known == key) {
        Some(label) => label.1 = value,
        None => labels.push((key.to_owned(), value)),
    }
}

fn labelled(of_run: &[(String, String)], since: &[(String, String)]) -> Vec<(String, String)> {
    let kept = of_run.iter().filter(|(key, _)| !since.iter().any(|(newer, _)| newer == key));
    kept.chain(since).cloned().collect()
}

/// Whether a report was asked for; every recording call does nothing until then.
#[inline]
pub fn on() -> bool {
    ON.load(Relaxed)
}

/// Adds `n` to a counter the caller keeps itself.
#[inline]
pub fn add(counter: Counter, n: u64) {
    if on() {
        COUNTS[counter as usize].fetch_add(n, Relaxed);
    }
}

/// Says `counter` is counted in this build, so a report gives its sum and not `null`.
pub fn track(counter: Counter) {
    TRACKED.fetch_or(1 << counter as usize, Relaxed);
}

/// Sets a counter kept elsewhere to its sum so far.
pub fn put(counter: Counter, total: u64) {
    if on() {
        COUNTS[counter as usize].store(total, Relaxed);
        track(counter);
    }
}

/// Counts one settle and the microseconds it waited.
#[inline]
pub fn settled(why: Settle, waited_us: u64) {
    if on() {
        SETTLES[why as usize][0].fetch_add(1, Relaxed);
        SETTLES[why as usize][1].fetch_add(waited_us, Relaxed);
    }
}

/// Sets a gauge.
#[inline]
pub fn set(gauge: Gauge, value: u64) {
    if on() {
        VALUES[gauge as usize].store(value, Relaxed);
    }
}

/// Counts a swap chain present and the time since the one before.
#[inline]
pub fn presented() {
    if on() {
        frame_at(uptime().as_nanos() as u64);
    }
}

fn frame_at(now: u64) {
    let now = now.max(1);
    let last = LAST_PRESENT.swap(now, Relaxed);
    if last == 0 {
        let _ = FIRST_PRESENT.compare_exchange(0, now, Relaxed, Relaxed);
        return;
    }
    let ns = now.saturating_sub(last);
    FRAME_BUCKETS[bucket_of(ns)].fetch_add(1, Relaxed);
    FRAME_NANOS.fetch_add(ns, Relaxed);
    if ns > SLOW_NS {
        SLOW_FRAMES.fetch_add(1, Relaxed);
    }
}

/// Registers a function run before each report, to `put` and `set` what is kept elsewhere.
pub fn sampler(sample: fn()) {
    let mut samplers = SAMPLERS.lock().unwrap_or_else(|e| e.into_inner());
    if !samplers.contains(&sample) {
        samplers.push(sample);
    }
}

fn uptime() -> Duration {
    EPOCH.get().map_or(Duration::ZERO, Instant::elapsed)
}

/// Nanoseconds elapsed on the benchmark monotonic clock (`0` before `start`).
pub fn uptime_ns() -> u64 {
    uptime().as_nanos() as u64
}

fn bucket_of(ns: u64) -> usize {
    if ns < FINE_END_NS {
        (ns / FINE_NS) as usize
    } else {
        (FINE + ((ns - FINE_END_NS) / COARSE_NS) as usize).min(BUCKETS - 1)
    }
}

fn bucket_ms(bucket: usize) -> f64 {
    let ns = if bucket < FINE {
        bucket as u64 * FINE_NS + FINE_NS / 2
    } else if bucket < BUCKETS - 1 {
        FINE_END_NS + (bucket - FINE) as u64 * COARSE_NS + COARSE_NS / 2
    } else {
        FINE_END_NS + COARSE as u64 * COARSE_NS
    };
    ns as f64 / 1e6
}

/// Frame times: how many fell in each bucket, their sum, and those over 50 ms.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Frames {
    pub buckets: Vec<u64>,
    pub nanos: u64,
    pub slow: u64,
}

impl Frames {
    pub fn count(&self) -> u64 {
        self.buckets.iter().sum()
    }

    fn since(&self, base: &Frames) -> Frames {
        let before = |i: usize| base.buckets.get(i).copied().unwrap_or(0);
        Frames {
            buckets: self.buckets.iter().enumerate().map(|(i, n)| n.saturating_sub(before(i))).collect(),
            nanos: self.nanos.saturating_sub(base.nanos),
            slow: self.slow.saturating_sub(base.slow),
        }
    }

    /// The frame time in ms that `share` of the frames were at or under, to the bucket's middle.
    pub fn percentile(&self, share: f64) -> Option<f64> {
        let count = self.count();
        let rank = ((share * count as f64).ceil() as u64).clamp(1, count.max(1));
        let mut seen = 0;
        self.buckets.iter().position(|n| {
            seen += n;
            *n > 0 && seen >= rank
        })
        .map(bucket_ms)
    }

    fn longest(&self) -> Option<f64> {
        self.buckets.iter().rposition(|n| *n > 0).map(bucket_ms)
    }

    fn mean(&self) -> Option<f64> {
        let count = self.count();
        (count > 0).then(|| self.nanos as f64 / count as f64 / 1e6)
    }
}

/// Everything that only grows, as read at one moment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Totals {
    pub counters: [Option<u64>; COUNTERS],
    pub settles: [[u64; 2]; REASONS],
    pub frames: Frames,
}

impl Default for Totals {
    fn default() -> Self {
        Totals { counters: [None; COUNTERS], settles: [[0; 2]; REASONS], frames: Frames::default() }
    }
}

impl Totals {
    /// What was added since `base` was read.
    pub fn since(&self, base: &Totals) -> Totals {
        Totals {
            counters: std::array::from_fn(|i| self.counters[i].map(|now| now.saturating_sub(base.counters[i].unwrap_or(0)))),
            settles: std::array::from_fn(|i| [0, 1].map(|k| self.settles[i][k].saturating_sub(base.settles[i][k]))),
            frames: self.frames.since(&base.frames),
        }
    }
}

fn totals() -> Totals {
    let tracked = TRACKED.load(Relaxed);
    Totals {
        counters: std::array::from_fn(|i| (tracked & (1 << i) != 0).then(|| COUNTS[i].load(Relaxed))),
        settles: std::array::from_fn(|i| [0, 1].map(|k| SETTLES[i][k].load(Relaxed))),
        frames: Frames {
            buckets: FRAME_BUCKETS.iter().map(|b| b.load(Relaxed)).collect(),
            nanos: FRAME_NANOS.load(Relaxed),
            slow: SLOW_FRAMES.load(Relaxed),
        },
    }
}

fn gauges() -> [Option<u64>; GAUGES] {
    std::array::from_fn(|i| Some(VALUES[i].load(Relaxed)).filter(|v| *v != UNSET))
}

/// The measured window: it opens `skip` after the first present and, with a `length`, closes and is kept.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Span {
    pub skip: Duration,
    pub length: Option<Duration>,
}

/// The window's sums: `complete` once its length has passed, after which it no longer changes.
#[derive(Clone, Debug, PartialEq)]
pub struct Window {
    pub seconds: f64,
    pub complete: bool,
    pub totals: Totals,
}

/// Opens and closes the window of a [`Span`] as time passes.
#[derive(Debug, Default)]
pub struct Windowing {
    span: Span,
    base: Option<(Duration, Totals)>,
    done: Option<(Duration, Totals)>,
}

impl Windowing {
    pub fn new(span: Span) -> Self {
        Windowing { span, base: None, done: None }
    }

    /// Takes the time since the first present (`None` before it) and the sums now; true when the window just closed.
    pub fn step(&mut self, since_first_present: Option<Duration>, totals: &Totals) -> bool {
        let Some(at) = since_first_present else {
            return false;
        };
        if self.base.is_none() && at >= self.span.skip {
            self.base = Some((at, totals.clone()));
        }
        match (&self.base, self.span.length) {
            (Some((opened, base)), Some(length)) if self.done.is_none() && at >= self.span.skip + length => {
                self.done = Some((at - *opened, totals.since(base)));
                true
            }
            _ => false,
        }
    }

    /// Freezes an open measurement window early.
    pub fn freeze_early(&mut self, since_anchor: Option<Duration>, totals: &Totals) -> bool {
        match (&self.base, self.done.is_none(), since_anchor) {
            (Some((opened, base)), true, Some(at)) => {
                self.done = Some((at.saturating_sub(*opened), totals.since(base)));
                true
            }
            _ => false,
        }
    }

    /// The window as it stands; `None` until it opens.
    pub fn view(&self, since_first_present: Option<Duration>, totals: &Totals) -> Option<Window> {
        if let Some((lasted, kept)) = &self.done {
            return Some(Window { seconds: lasted.as_secs_f64(), complete: true, totals: kept.clone() });
        }
        let (opened, base) = self.base.as_ref()?;
        let lasted = since_first_present?.saturating_sub(*opened);
        Some(Window { seconds: lasted.as_secs_f64(), complete: false, totals: totals.since(base) })
    }
}

/// One report, ready to be written.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub unix_ms: u64,
    pub uptime_ms: u64,
    pub last: bool,
    pub labels: Vec<(String, String)>,
    pub opts: Snapshot,
    pub gauges: [Option<u64>; GAUGES],
    pub span: Span,
    pub totals: Totals,
    pub window: Option<Window>,
}

enum Json {
    Null,
    Bool(bool),
    Int(u64),
    Real(f64),
    Text(String),
    List(Vec<Json>),
    Map(Vec<(String, Json)>),
}

impl Json {
    fn int(value: Option<u64>) -> Json {
        value.map_or(Json::Null, Json::Int)
    }

    fn real(value: Option<f64>) -> Json {
        value.map_or(Json::Null, Json::Real)
    }

    fn text(value: &str) -> Json {
        Json::Text(value.to_owned())
    }

    fn map<const N: usize>(entries: [(&str, Json); N]) -> Json {
        Json::Map(entries.into_iter().map(|(key, value)| (key.to_owned(), value)).collect())
    }

    fn write(&self, out: &mut String, depth: usize) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Int(n) => _ = write!(out, "{n}"),
            Json::Real(x) => _ = write!(out, "{x:.3}"),
            Json::Text(text) => quote(text, out),
            Json::List(items) if items.iter().any(|item| matches!(item, Json::Map(_))) => {
                Self::block(out, depth, '[', ']', items.iter().map(|item| (None, item)));
            }
            Json::List(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    item.write(out, depth);
                }
                out.push(']');
            }
            Json::Map(entries) => {
                Self::block(out, depth, '{', '}', entries.iter().map(|(key, value)| (Some(key.as_str()), value)));
            }
        }
    }

    fn block<'a>(out: &mut String, depth: usize, open: char, close: char, items: impl Iterator<Item = (Option<&'a str>, &'a Json)>) {
        out.push(open);
        let mut any = false;
        for (key, value) in items {
            out.push_str(if any { ",\n" } else { "\n" });
            any = true;
            out.push_str(&"  ".repeat(depth + 1));
            if let Some(key) = key {
                quote(key, out);
                out.push_str(": ");
            }
            value.write(out, depth + 1);
        }
        if any {
            out.push('\n');
            out.push_str(&"  ".repeat(depth));
        }
        out.push(close);
    }
}

fn quote(text: &str, out: &mut String) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if u32::from(c) < 0x20 => _ = write!(out, "\\u{:04x}", u32::from(c)),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn section(totals: &Totals, windowed: bool) -> Vec<(String, Json)> {
    let frames = &totals.frames;
    let histogram: Vec<Json> = frames
        .buckets
        .iter()
        .enumerate()
        .filter(|(_, n)| **n > 0)
        .map(|(bucket, n)| Json::List(vec![Json::Int(bucket as u64), Json::Int(*n)]))
        .collect();
    let present = Json::map([
        ("frames", Json::Int(frames.count())),
        ("p50", Json::real(frames.percentile(0.50))),
        ("p99", Json::real(frames.percentile(0.99))),
        ("mean", Json::real(frames.mean())),
        ("max", Json::real(frames.longest())),
        ("slow_over_50ms", Json::Int(frames.slow)),
        ("over_10s", Json::Int(frames.buckets.last().copied().unwrap_or(0))),
        ("gpu_busy_p50", Json::Null),
        ("cpu_busy_p50", Json::Null),
        ("histogram", Json::List(histogram)),
    ]);
    let by_reason: Vec<(String, Json)> = Settle::ALL
        .iter()
        .map(|why| {
            let [count, waited] = totals.settles[*why as usize];
            (why.key().to_owned(), Json::map([("count", Json::Int(count)), ("wait_us", Json::Int(waited))]))
        })
        .collect();
    let settles = Json::map([
        ("total", Json::Int(totals.settles.iter().map(|s| s[0]).sum())),
        ("wait_us", Json::Int(totals.settles.iter().map(|s| s[1]).sum())),
        ("by_reason", Json::Map(by_reason)),
    ]);
    let counted = |part: &str| -> Json {
        let entries = Counter::ALL.iter().filter(|c| c.place().0 == part).map(|c| {
            let key = match (c, windowed) {
                (Counter::PsosCompiled, true) => "psos_compiled_in_window",
                _ => c.place().1,
            };
            (key.to_owned(), Json::int(totals.counters[*c as usize]))
        });
        Json::Map(entries.collect())
    };
    vec![
        ("present_ms".to_owned(), present),
        ("settles".to_owned(), settles),
        ("shadow".to_owned(), counted("shadow")),
        ("completeness".to_owned(), counted("completeness")),
    ]
}

/// The report as JSON text.
pub fn render(report: &Report) -> String {
    let named: Vec<&crate::opts::Entry> = report.opts.entries.iter().filter(|e| e.source != Source::Default).collect();
    let single = if let [only] = named[..] { Some(only) } else { None };
    let toggles: Vec<Json> = report
        .opts
        .entries
        .iter()
        .map(|e| {
            Json::map([
                ("id", Json::text(&e.id)),
                ("on", Json::Bool(e.on)),
                ("source", Json::text(match e.source { Source::Env => "env", Source::Live => "live", Source::Default => "default" })),
                ("consulted", Json::Bool(e.consulted)),
            ])
        })
        .collect();
    let opts = Json::map([
        ("spec", Json::text(&report.opts.spec)),
        ("error", report.opts.error.as_deref().map_or(Json::Null, Json::text)),
        ("toggles", Json::List(toggles)),
    ]);
    let gauged = |part: &str| -> Json {
        let entries = Gauge::ALL.iter().filter(|g| g.place().0 == part).map(|g| {
            let (_, key, flag) = g.place();
            let value = report.gauges[*g as usize];
            (key.to_owned(), if flag { value.map_or(Json::Null, |v| Json::Bool(v != 0)) } else { Json::int(value) })
        });
        Json::Map(entries.collect())
    };
    let seconds = |d: Duration| Json::Real(d.as_secs_f64());
    let window = report.window.as_ref().map_or(Json::Null, |w| {
        let mut entries = vec![("seconds".to_owned(), Json::Real(w.seconds)), ("complete".to_owned(), Json::Bool(w.complete))];
        entries.extend(section(&w.totals, true));
        Json::Map(entries)
    });
    let document = Json::map([
        ("schema", Json::text("larp-bench/1")),
        ("written_unix_ms", Json::Int(report.unix_ms)),
        ("uptime_ms", Json::Int(report.uptime_ms)),
        ("final", Json::Bool(report.last)),
        ("opt_id", single.map_or(Json::Null, |e| Json::text(&e.id))),
        ("opt_on", single.map_or(Json::Null, |e| Json::Bool(e.on))),
        ("scene", report.labels.iter().find(|(key, _)| key == "scene").map_or(Json::Null, |(_, scene)| Json::text(scene))),
        ("run", Json::Map(report.labels.iter().map(|(key, value)| (key.clone(), Json::text(value))).collect())),
        ("opts", opts),
        ("config", gauged("config")),
        ("diagnostics", gauged("diagnostics")),
        ("memory", gauged("memory")),
        (
            "window_span",
            Json::map([("skip_s", seconds(report.span.skip)), ("length_s", report.span.length.map_or(Json::Null, seconds))]),
        ),
        ("totals", Json::Map(section(&report.totals, false))),
        ("window", window),
    ]);
    let mut out = String::new();
    document.write(&mut out, 0);
    out.push('\n');
    out
}

/// Writes `text` to `path` through a temporary file beside it, so a reader never sees half a report.
pub fn write_whole(path: &Path, text: &str) -> std::io::Result<()> {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(".tmp");
    let part = path.with_file_name(name);
    std::fs::write(&part, text)?;
    std::fs::rename(&part, path)
}

/// What a run asks of its report.
#[derive(Clone, Debug)]
pub struct Options {
    pub path: PathBuf,
    pub span: Span,
    pub period: Duration,
    pub labels: Vec<(String, String)>,
}

impl Options {
    /// `path` with the window and period the environment gives: `LARP_BENCH_SKIP_S`,
    /// `LARP_BENCH_WINDOW_S` and `LARP_BENCH_PERIOD_MS` (1000 when unset).
    pub fn from_env(path: PathBuf, labels: Vec<(String, String)>) -> Result<Options, String> {
        let read = |name: &str| std::env::var(name).ok();
        let raw_skip = read("LARP_BENCH_SKIP_S");
        let raw_length = read("LARP_BENCH_WINDOW_S");
        let span = span_of(raw_skip.as_deref(), raw_length.as_deref())?;
        let period = match read("LARP_BENCH_PERIOD_MS") {
            None => Duration::from_secs(1),
            Some(ms) => ms
                .parse::<u64>()
                .ok()
                .filter(|ms| *ms > 0)
                .map(Duration::from_millis)
                .ok_or_else(|| format!("LARP_BENCH_PERIOD_MS: `{ms}` is not a whole number of milliseconds above 0"))?,
        };
        Ok(Options { path, span, period, labels })
    }
}

/// The window two variables' values ask for: seconds to skip (0 when unset) and to measure (open when unset).
pub fn span_of(skip: Option<&str>, length: Option<&str>) -> Result<Span, String> {
    let seconds = |name: &str, value: &str| {
        value
            .parse::<f64>()
            .ok()
            .filter(|s| s.is_finite() && *s >= 0.0)
            .map(Duration::from_secs_f64)
            .ok_or_else(|| format!("{name}: `{value}` is not a number of seconds"))
    };
    let skip = skip.map_or(Ok(Duration::ZERO), |s| seconds("LARP_BENCH_SKIP_S", s))?;
    let length = length.map(|s| seconds("LARP_BENCH_WINDOW_S", s)).transpose()?;
    if length == Some(Duration::ZERO) {
        return Err("LARP_BENCH_WINDOW_S: the window must be longer than 0 seconds".to_owned());
    }
    Ok(Span { skip, length })
}

struct Writer {
    options: Options,
    windowing: Windowing,
    written: Option<Duration>,
    failed: bool,
}

impl Writer {
    fn tick(&mut self, last: bool) -> std::io::Result<()> {
        let samplers = SAMPLERS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for sample in samplers {
            sample();
        }
        let now = uptime();
        let first = Some(FIRST_PRESENT.load(Relaxed)).filter(|at| *at != 0).map(Duration::from_nanos);
        let since_anchor = first.map(|at| now.saturating_sub(at));
        let totals = totals();
        let closed = self.windowing.step(since_anchor, &totals);
        let due = self.written.is_none_or(|at| now.saturating_sub(at) >= self.options.period);
        if !(last || closed || due) {
            return Ok(());
        }
        self.written = Some(now);
        let labels = self.options.labels.clone();
        let report = Report {
            unix_ms: SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64),
            uptime_ms: now.as_millis() as u64,
            last,
            labels: labelled(&labels, &LABELS.lock().unwrap_or_else(|e| e.into_inner())),
            opts: crate::opts::snapshot(),
            gauges: gauges(),
            span: self.options.span,
            window: self.windowing.view(since_anchor, &totals),
            totals,
        };
        write_whole(&self.options.path, &render(&report))
    }

    fn tick_or_say(&mut self, last: bool) {
        if let Err(error) = self.tick(last)
            && !std::mem::replace(&mut self.failed, true)
        {
            eprintln!("bench report: {} was not written: {error}", self.options.path.display());
        }
    }
}

const TICK: Duration = Duration::from_millis(100);

/// Turns recording on, writes the first report (so an unwritable path stops the run) and starts
/// the thread that writes one every period and when the window closes.
pub fn start(options: Options) -> std::io::Result<()> {
    let _ = EPOCH.set(Instant::now());
    ON.store(true, Relaxed);
    let mut writer = Writer { windowing: Windowing::new(options.span), options, written: None, failed: false };
    writer.tick(false)?;
    *WRITER.lock().unwrap_or_else(|e| e.into_inner()) = Some(writer);
    std::thread::Builder::new().name("larp-bench".into()).spawn(|| {
        loop {
            std::thread::sleep(TICK);
            if let Some(writer) = WRITER.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                writer.tick_or_say(false);
            }
        }
    })?;
    Ok(())
}

/// Writes the last report, marked final; nothing if none was asked for.
pub fn finish() {
    if let Some(writer) = WRITER.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        writer.tick_or_say(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opts::Registry;

    #[test]
    fn labels_set_since_the_start_join_the_run_labels_and_none_leaves_them_as_given() {
        let pair = |key: &str, value: &str| (key.to_owned(), value.to_owned());
        let of_run = vec![pair("scene", "city"), pair("pso_bank", "0")];
        assert_eq!(labelled(&of_run, &[]), of_run);
        assert_eq!(
            labelled(&of_run, &[pair("pso_bank", "1"), pair("pso_bank_flips", "w1:f90:b1")]),
            vec![pair("scene", "city"), pair("pso_bank", "1"), pair("pso_bank_flips", "w1:f90:b1")]
        );
    }

    fn frames(times_ns: &[u64]) -> Frames {
        let mut buckets = vec![0; BUCKETS];
        for ns in times_ns {
            buckets[bucket_of(*ns)] += 1;
        }
        Frames { buckets, nanos: times_ns.iter().sum(), slow: times_ns.iter().filter(|ns| **ns > SLOW_NS).count() as u64 }
    }

    fn totals_with(draws: u64, psos: u64, settles: u64, times_ns: &[u64]) -> Totals {
        let mut totals = Totals::default();
        totals.counters[Counter::Draws as usize] = Some(draws);
        totals.counters[Counter::SkippedDraws as usize] = Some(0);
        totals.counters[Counter::PsosCompiled as usize] = Some(psos);
        totals.settles[Settle::TitleMemoryRead as usize] = [settles, settles * 10];
        totals.frames = frames(times_ns);
        totals
    }

    #[test]
    fn buckets_cover_every_frame_time_in_order() {
        assert_eq!(bucket_of(0), 0);
        assert_eq!(bucket_of(19_999), 0);
        assert_eq!(bucket_of(20_000), 1);
        assert_eq!(bucket_of(4_166_666), 208);
        assert_eq!(bucket_of(99_999_999), FINE - 1);
        assert_eq!(bucket_of(100_000_000), FINE);
        assert_eq!(bucket_of(104_999_999), FINE);
        assert_eq!(bucket_of(105_000_000), FINE + 1);
        assert_eq!(bucket_of(9_999_999_999), BUCKETS - 2);
        assert_eq!(bucket_of(10_000_000_000), BUCKETS - 1);
        assert_eq!(bucket_of(u64::MAX), BUCKETS - 1);
        let middles: Vec<f64> = (0..BUCKETS).map(bucket_ms).collect();
        assert!(middles.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(bucket_ms(208), 4.17);
        assert_eq!(bucket_ms(FINE), 102.5);
        assert_eq!(bucket_ms(BUCKETS - 1), 10_000.0);
    }

    #[test]
    fn percentiles_come_from_the_whole_histogram() {
        let mut times: Vec<u64> = vec![4_170_000; 98];
        times.extend([8_330_000, 60_010_000]);
        let frames = frames(&times);
        assert_eq!(frames.count(), 100);
        assert_eq!(frames.percentile(0.50), Some(4.17));
        assert_eq!(frames.percentile(0.98), Some(4.17));
        assert_eq!(frames.percentile(0.99), Some(8.33));
        assert_eq!(frames.percentile(1.0), Some(60.01));
        assert_eq!(frames.longest(), Some(60.01));
        assert_eq!(frames.slow, 1);
        assert_eq!(frames.mean(), Some(4.77));
        assert_eq!(Frames::default().percentile(0.5), None);
        assert_eq!(Frames::default().longest(), None);
        assert_eq!(Frames::default().mean(), None);
    }

    #[test]
    fn a_difference_keeps_untracked_counters_untracked() {
        let base = totals_with(100, 7, 3, &[4_170_000; 10]);
        let mut now = totals_with(350, 7, 5, &[4_170_000; 25]);
        now.counters[Counter::RtMissingBlas as usize] = Some(4);
        let mut expected = totals_with(250, 0, 2, &[4_170_000; 15]);
        expected.counters[Counter::RtMissingBlas as usize] = Some(4);
        assert_eq!(now.since(&base), expected);
        assert_eq!(now.since(&base).counters[Counter::LoopCapHits as usize], None);
    }

    #[test]
    fn the_window_opens_after_the_skip_and_freezes_at_its_length() {
        let span = Span { skip: Duration::from_secs(15), length: Some(Duration::from_secs(25)) };
        let mut windowing = Windowing::new(span);
        let at = |s: u64| Some(Duration::from_secs(s));
        let loading = totals_with(10, 900, 1, &[]);
        assert!(!windowing.step(None, &loading));
        assert_eq!(windowing.view(None, &loading), None);
        assert!(!windowing.step(at(14), &loading));
        assert_eq!(windowing.view(at(14), &loading), None);

        let opened = totals_with(1_000, 950, 4, &[4_170_000; 100]);
        assert!(!windowing.step(at(15), &opened));
        let running = totals_with(3_000, 950, 6, &[4_170_000; 300]);
        assert!(!windowing.step(at(30), &running));
        let part = Window { seconds: 15.0, complete: false, totals: totals_with(2_000, 0, 2, &[4_170_000; 200]) };
        assert_eq!(windowing.view(at(30), &running), Some(part));

        let closing = totals_with(7_000, 951, 9, &[4_170_000; 700]);
        assert!(windowing.step(at(40), &closing));
        let kept = Window { seconds: 25.0, complete: true, totals: totals_with(6_000, 1, 5, &[4_170_000; 600]) };
        assert_eq!(windowing.view(at(40), &closing), Some(kept.clone()));

        let later = totals_with(90_000, 990, 70, &[4_170_000; 9_000]);
        assert!(!windowing.step(at(300), &later));
        assert_eq!(windowing.view(at(300), &later), Some(kept));
    }

    #[test]
    fn a_window_without_a_length_stays_open() {
        let mut windowing = Windowing::new(Span::default());
        let first = totals_with(5, 2, 0, &[]);
        assert!(!windowing.step(Some(Duration::ZERO), &first));
        let later = totals_with(105, 2, 0, &[4_170_000; 50]);
        assert!(!windowing.step(Some(Duration::from_secs(3_600)), &later));
        let open = Window { seconds: 3_600.0, complete: false, totals: totals_with(100, 0, 0, &[4_170_000; 50]) };
        assert_eq!(windowing.view(Some(Duration::from_secs(3_600)), &later), Some(open));
    }

    #[test]
    fn reads_the_window_from_its_two_variables() {
        assert_eq!(span_of(None, None), Ok(Span::default()));
        let asked = Span { skip: Duration::from_secs(15), length: Some(Duration::from_millis(25_500)) };
        assert_eq!(span_of(Some("15"), Some("25.5")), Ok(asked));
        assert_eq!(span_of(Some("soon"), None), Err("LARP_BENCH_SKIP_S: `soon` is not a number of seconds".to_owned()));
        assert_eq!(span_of(Some("-1"), None), Err("LARP_BENCH_SKIP_S: `-1` is not a number of seconds".to_owned()));
        assert_eq!(span_of(None, Some("inf")), Err("LARP_BENCH_WINDOW_S: `inf` is not a number of seconds".to_owned()));
        assert_eq!(span_of(None, Some("0")), Err("LARP_BENCH_WINDOW_S: the window must be longer than 0 seconds".to_owned()));
    }

    fn report() -> Report {
        let registry = Registry::new("W1-002=1");
        registry.enabled("W1-002", false);
        registry.enabled("W2-003", true);
        let mut gauges = [None; GAUGES];
        for (gauge, value) in [
            (Gauge::FrameRateCap, 240),
            (Gauge::OutputWidth, 3840),
            (Gauge::OutputHeight, 2160),
            (Gauge::RenderWidth, 2560),
            (Gauge::RenderHeight, 1440),
            (Gauge::UpscaleWidth, 3840),
            (Gauge::UpscaleHeight, 2160),
            (Gauge::GpuUploadHeapSupported, 1),
            (Gauge::PixMarkers, 0),
            (Gauge::CommitChargeBytes, 20 << 30),
            (Gauge::CommitChargePeakBytes, 21 << 30),
            (Gauge::CommitChargePeakMib, 21 << 10),
            (Gauge::CardPoolBytes, 9 << 30),
            (Gauge::PcPoolBytes, 3 << 30),
        ] {
            gauges[gauge as usize] = Some(value);
        }
        let mut totals = totals_with(7_000, 951, 9, &[4_170_000, 4_170_000, 4_190_000, 60_010_000]);
        totals.counters[Counter::Dispatches as usize] = Some(800);
        totals.counters[Counter::RtMissingBlas as usize] = Some(2);
        totals.counters[Counter::SnapshotBytes as usize] = Some(1 << 20);
        totals.counters[Counter::SnapshotBuffers as usize] = Some(3);
        totals.counters[Counter::CardedBytes as usize] = Some(5 << 20);
        totals.settles[Settle::SyncSubmitOrPresent as usize] = [4, 1_200];
        let mut inside = totals_with(6_000, 0, 5, &[4_170_000, 4_190_000]);
        inside.counters[Counter::Dispatches as usize] = Some(700);
        Report {
            unix_ms: 1_796_500_000_123,
            uptime_ms: 61_250,
            last: false,
            labels: vec![("console".to_owned(), "Series X".to_owned()), ("scene".to_owned(), "city \"night\"".to_owned())],
            opts: registry.snapshot(),
            gauges,
            span: Span { skip: Duration::from_secs(15), length: Some(Duration::from_secs(25)) },
            totals,
            window: Some(Window { seconds: 25.1, complete: true, totals: inside }),
        }
    }

    const RENDERED: &str = r#"{
  "schema": "larp-bench/1",
  "written_unix_ms": 1796500000123,
  "uptime_ms": 61250,
  "final": false,
  "opt_id": "W1-002",
  "opt_on": true,
  "scene": "city \"night\"",
  "run": {
    "console": "Series X",
    "scene": "city \"night\""
  },
  "opts": {
    "spec": "W1-002=1",
    "error": null,
    "toggles": [
      {
        "id": "W1-002",
        "on": true,
        "source": "env",
        "consulted": true
      },
      {
        "id": "W2-003",
        "on": true,
        "source": "default",
        "consulted": true
      }
    ]
  },
  "config": {
    "frame_rate_cap": 240,
    "output_width": 3840,
    "output_height": 2160,
    "render_width": 2560,
    "render_height": 1440,
    "upscale_width": 3840,
    "upscale_height": 2160,
    "gpu_upload_heap_supported": true
  },
  "diagnostics": {
    "pix_markers": false,
    "tls_watch_installed": null,
    "tls_watch_threads_armed": null,
    "tls_watch_hits": null
  },
  "memory": {
    "commit_charge_bytes": 21474836480,
    "commit_charge_peak_bytes": 22548578304,
    "commit_charge_peak_mib": 21504,
    "working_set_bytes": null,
    "working_set_peak_bytes": null,
    "card_pool_bytes": 9663676416,
    "pc_pool_bytes": 3221225472,
    "card_heap_free_bytes": null,
    "pc_heap_free_bytes": null,
    "card_copy_bytes": null,
    "card_copy_before_bytes": null
  },
  "window_span": {
    "skip_s": 15.000,
    "length_s": 25.000
  },
  "totals": {
    "present_ms": {
      "frames": 4,
      "p50": 4.170,
      "p99": 60.010,
      "mean": 18.135,
      "max": 60.010,
      "slow_over_50ms": 1,
      "over_10s": 0,
      "gpu_busy_p50": null,
      "cpu_busy_p50": null,
      "histogram": [[208, 2], [209, 1], [3000, 1]]
    },
    "settles": {
      "total": 13,
      "wait_us": 1290,
      "by_reason": {
        "sync_submit_or_present": {
          "count": 4,
          "wait_us": 1200
        },
        "memory_value_wait": {
          "count": 0,
          "wait_us": 0
        },
        "title_memory_changed": {
          "count": 0,
          "wait_us": 0
        },
        "title_memory_read": {
          "count": 9,
          "wait_us": 90
        },
        "own_step": {
          "count": 0,
          "wait_us": 0
        },
        "lists_in_air": {
          "count": 0,
          "wait_us": 0
        },
        "fence_wait": {
          "count": 0,
          "wait_us": 0
        },
        "other": {
          "count": 0,
          "wait_us": 0
        }
      }
    },
    "shadow": {
      "snapshot_bytes": 1048576,
      "snapshot_buffers": 3,
      "carded_bytes": 5242880
    },
    "completeness": {
      "draws": 7000,
      "dispatches": 800,
      "skipped_draws": 0,
      "psos_compiled": 951,
      "loop_cap_hits": null,
      "rt_missing_blas": 2
    }
  },
  "window": {
    "seconds": 25.100,
    "complete": true,
    "present_ms": {
      "frames": 2,
      "p50": 4.170,
      "p99": 4.190,
      "mean": 4.180,
      "max": 4.190,
      "slow_over_50ms": 0,
      "over_10s": 0,
      "gpu_busy_p50": null,
      "cpu_busy_p50": null,
      "histogram": [[208, 1], [209, 1]]
    },
    "settles": {
      "total": 5,
      "wait_us": 50,
      "by_reason": {
        "sync_submit_or_present": {
          "count": 0,
          "wait_us": 0
        },
        "memory_value_wait": {
          "count": 0,
          "wait_us": 0
        },
        "title_memory_changed": {
          "count": 0,
          "wait_us": 0
        },
        "title_memory_read": {
          "count": 5,
          "wait_us": 50
        },
        "own_step": {
          "count": 0,
          "wait_us": 0
        },
        "lists_in_air": {
          "count": 0,
          "wait_us": 0
        },
        "fence_wait": {
          "count": 0,
          "wait_us": 0
        },
        "other": {
          "count": 0,
          "wait_us": 0
        }
      }
    },
    "shadow": {
      "snapshot_bytes": null,
      "snapshot_buffers": null,
      "carded_bytes": null
    },
    "completeness": {
      "draws": 6000,
      "dispatches": 700,
      "skipped_draws": 0,
      "psos_compiled_in_window": 0,
      "loop_cap_hits": null,
      "rt_missing_blas": null
    }
  }
}
"#;

    #[test]
    fn renders_the_whole_report() {
        assert_eq!(render(&report()), RENDERED);
    }

    #[test]
    fn several_named_toggles_leave_the_single_toggle_fields_empty() {
        let mut report = report();
        report.opts = Registry::new("W1-002=1,W2-003=0").snapshot();
        report.window = None;
        let text = render(&report);
        assert!(text.contains("  \"opt_id\": null,\n  \"opt_on\": null,\n"));
        assert!(text.ends_with("  \"window\": null\n}\n"));
    }

    #[test]
    fn a_report_replaces_the_one_before_and_leaves_no_part_file() {
        let folder = std::env::temp_dir().join(format!("larp-bench-test-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("bench.json");
        write_whole(&path, "first").unwrap();
        write_whole(&path, "second").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "second");
        let left: Vec<_> = std::fs::read_dir(&folder).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, ["bench.json"]);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn nothing_is_recorded_until_a_report_is_asked_for_and_everything_after() {
        fn sample() {
            put(Counter::Draws, 42);
            set(Gauge::FrameRateCap, 240);
        }
        add(Counter::SkippedDraws, 5);
        settled(Settle::FenceWait, 9);
        set(Gauge::OutputWidth, 3840);
        presented();
        presented();
        assert_eq!(totals(), Totals { frames: Frames { buckets: vec![0; BUCKETS], nanos: 0, slow: 0 }, ..Totals::default() });
        assert_eq!(gauges(), [None; GAUGES]);

        let folder = std::env::temp_dir().join(format!("larp-bench-start-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("bench.json");
        sampler(sample);
        track(Counter::SkippedDraws);
        let labels = vec![("scene".to_owned(), "test".to_owned())];
        start(Options { path: path.clone(), span: Span::default(), period: Duration::from_secs(3_600), labels }).unwrap();
        add(Counter::SkippedDraws, 5);
        settled(Settle::FenceWait, 9);
        frame_at(1_000_000);
        frame_at(5_170_000);
        frame_at(65_180_000);
        finish();

        let mut expected = Totals::default();
        expected.counters[Counter::Draws as usize] = Some(42);
        expected.counters[Counter::SkippedDraws as usize] = Some(5);
        expected.settles[Settle::FenceWait as usize] = [1, 9];
        expected.frames = frames(&[4_170_000, 60_010_000]);
        assert_eq!(totals(), expected);
        assert_eq!(gauges()[Gauge::FrameRateCap as usize], Some(240));
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("\"final\": true"));
        assert!(written.contains("\"skipped_draws\": 5"));
        assert!(written.contains("\"draws\": 42"));
        assert!(written.contains("\"frames\": 2"));
        assert!(written.contains("\"scene\": \"test\""));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn freeze_early_caps_an_open_route_window_and_ignores_unopened_ones() {
        let span = Span { skip: Duration::from_secs(30), length: Some(Duration::from_secs(60)) };
        let mut unopened = Windowing::new(span);
        let start_totals = totals_with(100, 10, 1, &[4_170_000; 10]);
        assert!(!unopened.freeze_early(Some(Duration::from_secs(12)), &start_totals));
        assert_eq!(unopened.view(Some(Duration::from_secs(12)), &start_totals), None);

        let mut open = Windowing::new(span);
        assert!(!open.step(Some(Duration::from_secs(30)), &start_totals));
        let mid_totals = totals_with(600, 10, 3, &[4_170_000; 110]);
        assert!(open.freeze_early(Some(Duration::from_secs(42)), &mid_totals));
        let frozen = open.view(Some(Duration::from_secs(55)), &totals_with(9_000, 20, 9, &[4_170_000; 900])).unwrap();
        assert!(frozen.complete);
        assert_eq!(frozen.seconds, 12.0);
        assert_eq!(frozen.totals.frames.count(), 100);
    }
}
