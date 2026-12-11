//! The host's two queues. The title has one graphics queue and four
//! compute queues, ordered against each other only by its own fences (its
//! value waits and bottom-of-pipe writes, and its queue fences). Its
//! graphics queue's submissions run on host queue [`GRAPHICS`], those of
//! its compute queues on [`COMPUTE`], one host queue for the four, in the
//! order they are submitted.
//!
//! The copies into buffers in the card's memory that a title event says
//! are final and that no list still to run depends on as they were (the
//! fed graphics heap, buffer objects, taken buffers, the pieces' bytes)
//! go to the copy queue (`crate::host::Host::copy_send`, `pieces_send`);
//! every submission's
//! queue goes behind its fence, and neither host queue waits for the other
//! on their account. Everything else of the layer's own that goes to the
//! card ahead of a submission's lists (the readback objects' bytes,
//! textures, the sends to copies in the card's memory, the card copies
//! between host copies) goes to [`GRAPHICS`],
//! whichever queue the lists run on: those sends are numbered and ordered
//! on one queue (`crate::shadow`'s notes on the relay, `QUEUE_ORDER` in `crate::host`),
//! and the relay's fetch of card copies' pieces is ordered among them
//! there. A submission's lists run on its own host queue with their
//! preludes (the fills on the card), the copies behind them and the compare
//! of copies in the card's memory.
//!
//! The two queues are ordered against each other by host fence waits
//! (`ID3D12CommandQueue::Wait` on the other queue's fence, at a value
//! already signalled), each placed by `crate::host::Host::order`, only
//! where something asks ([`WHY_TITLE`] to [`WHY_FETCH`]), the same way
//! round for both queues where the reason is what both lists touch:
//! - a value wait of the title's that a flight's bottom-of-pipe write
//!   meets;
//! - a title list with a wait for earlier work: behind everything sent to
//!   the other queue before it;
//! - a texture or a range of a host copy both touch, one writing it, or
//!   what the layer's copies on the card, its compare or its fills read
//!   and the other writes, or two compares;
//! - a texture a submission does not write that the layer's copy of a
//!   texture read back takes to the copy layout and back: behind a flight
//!   of the other queue that names it, and, as a flight may read it
//!   through a view picked from a heap (not tracked), behind every flight
//!   of the other queue unless the newest names it (`crate::host`
//!   `untold`);
//! - the other way round, a flight of the other queue whose copy back
//!   takes a texture to the copy layout and back, which the submission
//!   does not name and may reach through a view picked from a heap: behind
//!   the whole flight, where the title's waits put the submission behind a
//!   mark inside it (the copy back follows the flight's marks) or the
//!   flight does not write the texture (`crate::host` `bracketed`). The
//!   layout changes the title's barriers state order nothing here: they
//!   stand where they stand on the console (`crate::barriers`), and the
//!   title orders them by its fences;
//! - the layer's sends to the graphics queue: one goes behind every
//!   compute flight the card may still run (what their shaders read
//!   through views picked from a heap is not tracked); compute lists go
//!   behind every send before them (the graphics queue's fence is
//!   signalled behind a submission's sends), so a compute submission with
//!   sends of its own goes behind everything sent to the graphics queue
//!   before it;
//! - the relay's fetch of card copies' pieces (on the graphics queue,
//!   behind every compute flight sent before it): compute lists sent after
//!   it go behind it, so that it never reads a piece a later flight is
//!   writing.
//!
//! Settles and the title's fence waits order the queues on the CPU: what
//! they wait for has run.

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE, D3D12_COMMAND_LIST_TYPE_COMPUTE, D3D12_COMMAND_LIST_TYPE_DIRECT,
};

/// The host queue of the title's graphics queue, of the layer's own sends,
/// presents and synchronous submissions.
pub(crate) const GRAPHICS: usize = 0;
/// The host queue of the title's compute queues.
pub(crate) const COMPUTE: usize = 1;

/// The type of host queue [`COMPUTE`]. A second direct queue takes the
/// host lists as they are made (all direct) and every resource state the
/// layer moves textures to. A compute queue (`D3D12_COMMAND_LIST_TYPE_COMPUTE`)
/// would need the compute queues' host lists and their preludes made of
/// that type, and no move to or from a state of the graphics stages
/// (targets, depth, pixel-shader reads) on them. The waits between the
/// queues are fence waits, which a compute queue takes as they are.
pub(crate) const REAL_COMPUTE_OPT: &str = "W7-REAL-COMPUTE-QUEUE";

pub(crate) fn real_compute_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let asked = larp_core::opts::enabled(REAL_COMPUTE_OPT, false);
        let on = asked && crate::host::late() && !one();
        if asked && !on {
            tracing::warn!("{REAL_COMPUTE_OPT}: off: timing mode or LARP_ONE_QUEUE=1 forces DIRECT queue");
        } else if on {
            tracing::info!("host queues: real compute queue enabled ({REAL_COMPUTE_OPT}=1)");
        }
        on
    })
}

pub fn consult_toggles() {
    let _ = real_compute_enabled();
    let _ = async_mask_log_enabled();
    let _ = wait_stats_enabled();
    let _ = relax_send_enabled();
}

/// `LARP_QUEUE_WAIT_STATS=1` (default OFF): release-mode per-reason cross-queue wait,
/// submit, beside-other, and DIRECT-promotion telemetry (periodic + shutdown).
#[inline]
pub fn wait_stats_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = larp_core::opts::env_on("LARP_QUEUE_WAIT_STATS");
        if on {
            tracing::info!("LARP_QUEUE_WAIT_STATS: on (periodic 5s + shutdown cross-queue telemetry)");
        }
        on
    })
}

/// `LARP_ASYNC_RELAX_SEND=1` (default OFF): tightens speculative `WHY_UNTOLD` / `WHY_SEND`
/// stalls on `GRAPHICS` sends when live `COMPUTE` flights have known `Touch` and do not touch
/// the sent resources (waiting only on the latest touching compute flight when touched, while
/// ALWAYS preserving `SEND_TILES` unmap waits, all tracked WAR/RAW hazards, and all title fences).
#[inline]
pub fn relax_send_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = larp_core::opts::env_on("LARP_ASYNC_RELAX_SEND");
        if on {
            tracing::info!(
                "LARP_ASYNC_RELAX_SEND: on (graphics sends wait only on touching compute flights; SEND_TILES unmaps & all title/shared fences preserved)"
            );
        }
        on
    })
}

#[inline]
pub fn async_mask_log_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| larp_core::opts::env_on("LARP_ASYNC_MASK_LOG"))
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct AsyncMaskState {
    pub(crate) async_switch_on: Option<bool>,
    pub(crate) active_mask: Option<u32>,
}

static ASYNC_MASK_STATE: std::sync::Mutex<Option<AsyncMaskState>> = std::sync::Mutex::new(None);
static RELEASE_SUBMITS: [larp_core::CachePadded128<std::sync::atomic::AtomicU64>; 2] =
    [const { larp_core::CachePadded128::new(std::sync::atomic::AtomicU64::new(0)) }; 2];
static RELEASE_EXECUTES: [larp_core::CachePadded128<std::sync::atomic::AtomicU64>; 2] =
    [const { larp_core::CachePadded128::new(std::sync::atomic::AtomicU64::new(0)) }; 2];

pub fn note_async_mask_state(
    w5_opt_enabled: bool,
    async_switch_on: Option<bool>,
    active_mask: Option<u32>,
    stock_mask: u32,
    subrender_workers: Option<usize>,
) {
    let state = AsyncMaskState {
        async_switch_on,
        active_mask,
    };
    *ASYNC_MASK_STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(state);
    if async_mask_log_enabled() {
        let mask_str = active_mask.map_or_else(|| "unknown".to_owned(), |m| format!("{m:#06x}"));
        tracing::info!(
            w5_opt_enabled,
            async_switch_on = ?async_switch_on,
            active_mask = %mask_str,
            stock_mask = format_args!("{stock_mask:#06x}"),
            subrender_workers = ?subrender_workers,
            host_queues = host_queue_count(),
            compute_queue_type = compute_queue_kind(),
            "LARP_ASYNC_MASK_LOG: startup state"
        );
    }
}

pub(crate) fn async_mask_state() -> Option<AsyncMaskState> {
    *ASYNC_MASK_STATE.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn host_queue_count() -> usize {
    if one() { 1 } else { 2 }
}

pub(crate) fn compute_queue_kind() -> &'static str {
    if one() {
        "MERGED_INTO_GRAPHICS"
    } else if real_compute_enabled() {
        "COMPUTE"
    } else {
        "DIRECT"
    }
}

pub(crate) fn release_counts_snapshot() -> ([u64; 2], [u64; 2]) {
    use std::sync::atomic::Ordering::Relaxed;
    (
        [
            RELEASE_SUBMITS[GRAPHICS].load(Relaxed),
            RELEASE_SUBMITS[COMPUTE].load(Relaxed),
        ],
        [
            RELEASE_EXECUTES[GRAPHICS].load(Relaxed),
            RELEASE_EXECUTES[COMPUTE].load(Relaxed),
        ],
    )
}

pub(crate) fn compute_type() -> D3D12_COMMAND_LIST_TYPE {
    if real_compute_enabled() {
        D3D12_COMMAND_LIST_TYPE_COMPUTE
    } else {
        D3D12_COMMAND_LIST_TYPE_DIRECT
    }
}

pub(crate) fn list_alloc_kind(title_kind: u32) -> usize {
    select_list_alloc_kind(title_kind, real_compute_enabled(), one())
}

pub(crate) fn queue_alloc_kind(queue: usize) -> usize {
    select_queue_alloc_kind(queue, real_compute_enabled(), one())
}

/// The title's queue kind (`D3D12_COMMAND_LIST_TYPE`: 2 compute) as the
/// host queue its submissions run on.
pub(crate) fn for_kind(kind: u32) -> usize {
    if kind == 2 && !one() { COMPUTE } else { GRAPHICS }
}

/// `LARP_ONE_QUEUE=1`: the title's compute queues' submissions run on
/// the graphics host queue too, in the order they are submitted, to tell
/// whether a fault needs the two queues.
fn parse_one_queue(value: Option<&str>) -> bool {
    value.is_some_and(|value| value.trim() == "1")
}

fn one() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_one_queue(std::env::var("LARP_ONE_QUEUE").ok().as_deref());
        if on {
            tracing::info!("host queues: one (LARP_ONE_QUEUE=1); the title's compute queues' submissions run on the graphics host queue");
        }
        on
    })
}

/// The other host queue.
pub(crate) const fn other(queue: usize) -> usize {
    1 - queue
}

/// A host queue's name for the log.
pub(crate) fn name(queue: usize) -> &'static str {
    if queue == COMPUTE { "compute" } else { "graphics" }
}

/// Why a host queue was told to wait for the other ([`waited`]): a value
/// wait of the title's met by a flight's bottom-of-pipe write.
pub(crate) const WHY_TITLE: usize = 0;
/// Its lists, or the layer's work in them (copies on the card, the
/// compare of copies in the card's memory, fills on the card), touch a
/// texture or a range of a host copy that a flight of the other queue
/// touches, one of the two writing it (a texture: or taking it to a copy
/// layout and back for a copy back).
pub(crate) const WHY_SHARED: usize = 1;
/// The layer's sends to the graphics queue: there, a send ahead of its
/// lists (readback objects' bytes and textures up, card copies, the
/// relay's fetch, tile mappings) touching what a compute
/// flight names; on
/// the compute queue, the lists behind the sends before them. (The copy
/// queue's are not waits for the other queue.)
pub(crate) const WHY_SEND: usize = 2;
/// A send on the graphics queue, or a texture a submission does not write
/// that the layer takes to a copy layout and back, where the layer cannot
/// tell whether a flight of the other queue
/// reads it (views picked from a heap by a computed index are not
/// tracked): behind every flight of the other queue. Or a texture a flight
/// of the other queue takes to a copy layout and back that the
/// submission may reach so: behind that flight.
pub(crate) const WHY_UNTOLD: usize = 3;
/// A title list with a wait for earlier work (its setup lists, run before
/// a list that reuses a transient page another queue released): behind
/// everything submitted before it on the other host queue.
pub(crate) const WHY_SETUP: usize = 4;
/// On the compute queue: behind the relay's fetch of card copies' pieces
/// on the graphics queue (a wait on the relay's own fence).
pub(crate) const WHY_FETCH: usize = 5;
/// The reasons counted (`WHY_TITLE`..=`WHY_FETCH`).
const WHYS: usize = 6;

/// Release-mode telemetry counters gated by `LARP_QUEUE_WAIT_STATS=1` (zero work when OFF).
static Q_SUBMITS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];
static Q_EXECUTES: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];
static Q_BESIDE: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];
static Q_WAITS: [[std::sync::atomic::AtomicU64; WHYS]; 2] =
    [const { [const { std::sync::atomic::AtomicU64::new(0) }; WHYS] }; 2];
static Q_UNTOLD_SENDS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];
static Q_PROMOTED_TO_DIRECT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static Q_MIXED_SPLITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static Q_RELAX_SEND_SAVED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static Q_RELAX_SEND_NARROWED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static Q_PERIODIC_SECS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Diagnostics, since the last report, per host queue: the title's
/// submissions prepared for it, the `ExecuteCommandLists` of their lists,
/// of them those sent with work of the other queue the card may still run
/// that the queue was not told to wait for, the waits for the other queue
/// it was told by reason.
#[cfg(feature = "diagnostics")]
static COUNTS: [[std::sync::atomic::AtomicU64; 3 + WHYS]; 2] =
    [const { [const { std::sync::atomic::AtomicU64::new(0) }; 3 + WHYS] }; 2];
/// Diagnostics, since the last report, per host queue: of the submissions
/// that were told to wait for [`WHY_UNTOLD`] by them, the textures
/// `crate::host`'s `untold` found in the submissions, and those its
/// `bracketed` found in the other queue's flights.
#[cfg(feature = "diagnostics")]
static UNTOLD: [[std::sync::atomic::AtomicU64; 2]; 2] = [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; 2];
/// Diagnostics, since the last report: the graphics queue's waits for
/// [`WHY_UNTOLD`] asked by a send of the layer's, by the send's kind (the
/// `SEND_` places).
#[cfg(feature = "diagnostics")]
static UNTOLD_SENDS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// The kinds of the layer's sends to the graphics queue that go behind the
/// compute flights (`crate::host::Host::graphics_send`): the readback
/// objects' bytes, the texture events' uploads, the mip handles' copies,
/// the uploads into title texture objects, the sends to copies in the
/// card's memory with the card copies between host copies, and the tile
/// mappings of reserved buffers taken out (`crate::sparse`).
pub(crate) const SEND_READBACK: usize = 0;
pub(crate) const SEND_EVENT_TEXTURES: usize = 1;
pub(crate) const SEND_MIP_HANDLES: usize = 2;
pub(crate) const SEND_OBJECT_TEXTURES: usize = 3;
pub(crate) const SEND_COPIES: usize = 4;
pub(crate) const SEND_TILES: usize = 5;

/// Diagnostics, since the last report, per host queue: of its
/// submissions against the flights of the other queue the card may still
/// run that the title's waits leave unordered, the pairs where one writes
/// a texture the other touches, a range of a host copy the other touches,
/// and the pairs that both name a copy of memory the GPU owns or a buffer
/// object.
#[cfg(feature = "diagnostics")]
static UNORDERED: [[std::sync::atomic::AtomicU64; 3]; 2] = [const { [const { std::sync::atomic::AtomicU64::new(0) }; 3] }; 2];
/// Diagnostics, since the last report: settles that waited for compute
/// flights.
#[cfg(feature = "diagnostics")]
static SETTLED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Diagnostics, since the last report, per host queue: title lists
/// submitted again with no reset since their last submission; of them,
/// those with a wait for earlier work; and those whose first submission
/// did work besides (not run again).
#[cfg(feature = "diagnostics")]
static REPEATS: [[std::sync::atomic::AtomicU64; 3]; 2] = [const { [const { std::sync::atomic::AtomicU64::new(0) }; 3] }; 2];

/// A title list is submitted to host queue `queue` again with no reset
/// since; whether it holds a wait for earlier work, and whether its first
/// submission did other work (diagnostics).
pub(crate) fn repeated(queue: usize, syncs: bool, worked: bool) {
    #[cfg(feature = "diagnostics")]
    for (i, on) in [true, syncs, worked].into_iter().enumerate() {
        if on {
            REPEATS[queue][i].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (queue, syncs, worked);
}

#[cfg(feature = "diagnostics")]
fn count(queue: usize, at: usize) {
    COUNTS[queue][at].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// A submission is prepared for host queue `queue`.
pub(crate) fn submitted(queue: usize) {
    if async_mask_log_enabled() {
        RELEASE_SUBMITS[queue].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    if wait_stats_enabled() {
        Q_SUBMITS[queue].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    #[cfg(feature = "diagnostics")]
    count(queue, 0);
}

/// A submission's lists went to host queue `queue`.
pub(crate) fn executed(queue: usize) {
    if async_mask_log_enabled() {
        RELEASE_EXECUTES[queue].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    if wait_stats_enabled() {
        Q_EXECUTES[queue].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

pub(crate) fn sent(queue: usize, beside: bool) {
    if wait_stats_enabled() && beside {
        Q_BESIDE[queue].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    #[cfg(feature = "diagnostics")]
    {
        count(queue, 1);
        if beside {
            count(queue, 2);
        }
    }
}

/// Host queue `queue` was told to wait for the other, for `why`.
pub(crate) fn waited(queue: usize, why: usize) {
    if wait_stats_enabled() && why < WHYS {
        Q_WAITS[queue][why].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    #[cfg(feature = "diagnostics")]
    count(queue, 3 + why);
}

/// A `COMPUTE` command list was promoted to `DIRECT` due to graphics-only ops/barriers.
pub(crate) fn promoted_to_direct() {
    if wait_stats_enabled() {
        Q_PROMOTED_TO_DIRECT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// A mixed `COMPUTE`+`DIRECT` submission was split across host queues.
pub(crate) fn mixed_split() {
    if wait_stats_enabled() {
        Q_MIXED_SPLITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// `LARP_ASYNC_RELAX_SEND=1` skipped a speculative `!named` graphics-send wait on compute.
pub(crate) fn relax_send_saved() {
    if wait_stats_enabled() {
        Q_RELAX_SEND_SAVED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// `LARP_ASYNC_RELAX_SEND=1` narrowed a graphics-send wait from `latest` to `latest_touching`.
pub(crate) fn relax_send_narrowed() {
    if wait_stats_enabled() {
        Q_RELAX_SEND_NARROWED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Pure helper deciding whether `LARP_ASYNC_RELAX_SEND=1` may skip an untouched send wait
/// (`SEND_TILES` unmaps are NEVER relaxed because compute shaders may access unmapped VAs).
#[inline]
pub(crate) fn can_relax_untouched_send(kind: usize, relax_enabled: bool) -> bool {
    relax_enabled
        && matches!(
            kind,
            SEND_READBACK | SEND_OBJECT_TEXTURES | SEND_COPIES
        )
}

/// The textures `crate::host`'s `untold` and `bracketed` found for a
/// submission to host queue `queue`; `waited`: the queue was told to wait
/// for [`WHY_UNTOLD`] by them (diagnostics).
pub(crate) fn untold_textures(queue: usize, found: [u32; 2], waited: bool) {
    #[cfg(feature = "diagnostics")]
    if waited {
        for (c, n) in UNTOLD[queue].iter().zip(found) {
            c.fetch_add(u64::from(n), std::sync::atomic::Ordering::Relaxed);
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (queue, found, waited);
}

/// The graphics queue was told to wait for [`WHY_UNTOLD`] by a send of the
/// layer's of `kind` (a `SEND_` place).
pub(crate) fn untold_send(kind: usize) {
    if wait_stats_enabled() && kind < 6 {
        Q_UNTOLD_SENDS[kind].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    #[cfg(feature = "diagnostics")]
    UNTOLD_SENDS[kind].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

fn log_wait_stats_line(tag: &str) {
    use std::sync::atomic::Ordering::Relaxed;
    let direct_submits = Q_SUBMITS[GRAPHICS].load(Relaxed);
    let compute_submits = Q_SUBMITS[COMPUTE].load(Relaxed);
    let direct_execs = Q_EXECUTES[GRAPHICS].load(Relaxed);
    let compute_execs = Q_EXECUTES[COMPUTE].load(Relaxed);
    let direct_beside = Q_BESIDE[GRAPHICS].load(Relaxed);
    let compute_beside = Q_BESIDE[COMPUTE].load(Relaxed);
    let gw: [u64; WHYS] = std::array::from_fn(|i| Q_WAITS[GRAPHICS][i].load(Relaxed));
    let cw: [u64; WHYS] = std::array::from_fn(|i| Q_WAITS[COMPUTE][i].load(Relaxed));
    let us: [u64; 6] = std::array::from_fn(|i| Q_UNTOLD_SENDS[i].load(Relaxed));
    let promoted_to_direct = Q_PROMOTED_TO_DIRECT.load(Relaxed);
    let mixed_splits = Q_MIXED_SPLITS.load(Relaxed);
    let relax_saved = Q_RELAX_SEND_SAVED.load(Relaxed);
    let relax_narrowed = Q_RELAX_SEND_NARROWED.load(Relaxed);
    tracing::info!(
        compute_queue_type = compute_queue_kind(),
        direct_submits,
        compute_submits,
        direct_execs,
        compute_execs,
        direct_beside,
        compute_beside,
        promoted_to_direct,
        mixed_splits,
        gfx_why_title = gw[WHY_TITLE],
        gfx_why_shared = gw[WHY_SHARED],
        gfx_why_send = gw[WHY_SEND],
        gfx_why_untold = gw[WHY_UNTOLD],
        gfx_why_alias_setup = gw[WHY_SETUP],
        gfx_why_fetch = gw[WHY_FETCH],
        cmp_why_title = cw[WHY_TITLE],
        cmp_why_shared = cw[WHY_SHARED],
        cmp_why_send = cw[WHY_SEND],
        cmp_why_untold = cw[WHY_UNTOLD],
        cmp_why_alias_setup = cw[WHY_SETUP],
        cmp_why_fetch = cw[WHY_FETCH],
        untold_send_readback = us[SEND_READBACK],
        untold_send_event_tex = us[SEND_EVENT_TEXTURES],
        untold_send_mip_handles = us[SEND_MIP_HANDLES],
        untold_send_obj_tex = us[SEND_OBJECT_TEXTURES],
        untold_send_copies = us[SEND_COPIES],
        untold_send_tiles = us[SEND_TILES],
        relax_send_saved = relax_saved,
        relax_send_narrowed = relax_narrowed,
        "{tag}"
    );
}

/// Called once per second from `host.rs`; emits periodic cross-queue stats every 5 seconds
/// when `LARP_QUEUE_WAIT_STATS=1`.
pub(crate) fn second() {
    if !wait_stats_enabled() {
        return;
    }
    let tick = Q_PERIODIC_SECS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if tick.is_multiple_of(5) {
        log_wait_stats_line("LARP_QUEUE_WAIT_STATS periodic");
    }
}

pub(crate) fn log_shutdown_summary() {
    if !wait_stats_enabled() {
        return;
    }
    log_wait_stats_line("LARP_QUEUE_WAIT_STATS shutdown summary");
}

/// A settle waited while compute flights were in the air (diagnostics).
pub(crate) fn settled() {
    #[cfg(feature = "diagnostics")]
    SETTLED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Pairs of a submission to host queue `queue` and flights of the other
/// queue that the title's waits leave unordered: one writing a texture the
/// other touches, one writing a range of a host copy the other touches,
/// both naming a copy of memory the GPU owns or a buffer object
/// (diagnostics).
pub(crate) fn unordered(queue: usize, pairs: [u64; 3]) {
    #[cfg(feature = "diagnostics")]
    for (c, n) in UNORDERED[queue].iter().zip(pairs) {
        c.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (queue, pairs);
}

/// Kinds of the title's bottom-of-pipe writes ([`write`]): a value of 32
/// or 64 bits, the GPU clock, the system clock.
pub(crate) const WRITE_VALUE32: usize = 0;
pub(crate) const WRITE_VALUE64: usize = 1;
pub(crate) const WRITE_GPU_CLOCK: usize = 2;
pub(crate) const WRITE_SYSTEM_CLOCK: usize = 3;
/// What became of a value write ([`write`]): at memory a value wait has
/// named; of those, the host list ended at it, the write joined to the
/// host list before (nothing recorded between), left to its flight's end
/// for want of a host list.
pub(crate) const WRITE_WAITED: usize = 4;
pub(crate) const WRITE_ENDED: usize = 5;
pub(crate) const WRITE_JOINED: usize = 6;
pub(crate) const WRITE_NO_LIST: usize = 7;

/// Diagnostics, since the last report: the title's bottom-of-pipe writes by
/// kind and what became of them (the `WRITE_` places); per host queue, the
/// groups its submissions were sent in beyond one each (each an
/// `ExecuteCommandLists` and a fence signal: a list ending at a value
/// write); waits for memory values met by a flight's write at a mark
/// before the flight's end, and at its end.
#[cfg(feature = "diagnostics")]
static WRITES: [std::sync::atomic::AtomicU64; 12] = [const { std::sync::atomic::AtomicU64::new(0) }; 12];

/// A bottom-of-pipe write of the title's, or what became of one (a
/// `WRITE_` place; diagnostics).
pub(crate) fn write(what: usize) {
    #[cfg(feature = "diagnostics")]
    WRITES[what].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = what;
}

/// A submission to host queue `queue` was sent in one more group
/// (diagnostics).
pub(crate) fn marked(queue: usize) {
    #[cfg(feature = "diagnostics")]
    WRITES[8 + queue].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = queue;
}

/// A wait for a memory value was met by the write of a flight in the air;
/// `early`: from a mark before the flight's end (diagnostics).
pub(crate) fn met_at(early: bool) {
    #[cfg(feature = "diagnostics")]
    WRITES[if early { 10 } else { 11 }].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = early;
}

/// The diagnostics report's line of the bottom-of-pipe writes, per frame.
#[cfg(feature = "diagnostics")]
fn writes_line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    let w = WRITES.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames);
    tracing::debug!(
        "  bottom-of-pipe writes of the title per frame: values of 32 bits {:.1}, of 64 bits {:.1}, the GPU clock \
         {:.1}, the system clock {:.1}; of the values, {:.1} at memory a value wait has named: their host list \
         ended there {:.1}, joined to the host list before with nothing between {:.1}, left to their flight's end \
         for want of a host list {:.1}; groups the submissions were sent in beyond one each (an \
         ExecuteCommandLists and a fence signal each): graphics {:.1}, compute {:.1}; waits for memory values met \
         by a flight's write: from a mark before the flight's end {:.1}, from its end {:.1}",
        w[WRITE_VALUE32],
        w[WRITE_VALUE64],
        w[WRITE_GPU_CLOCK],
        w[WRITE_SYSTEM_CLOCK],
        w[WRITE_WAITED],
        w[WRITE_ENDED],
        w[WRITE_JOINED],
        w[WRITE_NO_LIST],
        w[8 + GRAPHICS],
        w[8 + COMPUTE],
        w[10],
        w[11],
    );
}

/// The diagnostics report's line, per frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    writes_line(frames);
    use std::sync::atomic::Ordering::Relaxed;
    let c = COUNTS.each_ref().map(|q| q.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames));
    let u = UNORDERED.each_ref().map(|q| q.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames));
    let settled = SETTLED.swap(0, Relaxed) as f64 / frames;
    let r = REPEATS.each_ref().map(|q| q.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames));
    let (g, k) = (&c[GRAPHICS], &c[COMPUTE]);
    let why = |q: &[f64; 3 + WHYS], why: usize| q[3 + why];
    let t = UNTOLD.each_ref().map(|q| q.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames));
    let sends = UNTOLD_SENDS.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames);
    let untold = |q: usize| {
        format!(
            "{:.1} textures of the submissions told to wait by theirs, taken to a copy layout for a copy back and not \
             written, {:.1} of the flights they were told to wait for, taken to a copy layout for a copy back behind \
             the flight and not named by the submission",
            t[q][0], t[q][1]
        )
    };
    let (untold_g, untold_k) = (untold(GRAPHICS), untold(COMPUTE));
    tracing::debug!(
        "  host queues per frame: graphics {:.1} submissions prepared, {:.1} sent with their lists, {:.1} of them \
         with compute work on the card they were not told to wait for; {:.1} waits for compute flights (the title's \
         value waits {:.1}, a texture or range both touch {:.1}, a send touching what a flight names {:.1}, could \
         not tell {:.1} ({untold_g}; of the waits, asked by the layer's sends: {:.1} readback objects' bytes, {:.1} \
         the texture events' uploads, {:.1} the mip handles' copies, {:.1} uploads into texture objects, {:.1} sends \
         to copies in the card's memory and card copies, {:.1} tile mappings taken out), a title list's wait for \
         earlier work {:.1}); {settled:.1} settles with compute flights in the air; compute {:.1} prepared, {:.1} \
         sent, {:.1} of them with graphics work on the card they were not told to wait for; {:.1} waits for the \
         graphics queue, each by what asked the furthest (the title's value waits {:.1}, the sends ahead of them \
         {:.1}, a texture or range both touch {:.1}, could not tell {:.1} ({untold_k}), a title list's wait for earlier work {:.1}, the relay's fetch of card \
         copies' pieces {:.1}); title lists submitted again with no reset since: graphics {:.1} ({:.1} with a wait \
         for earlier work, {:.1} whose first submission did other work, not run again), compute {:.1} ({:.1}, \
         {:.1}); pairs the title's waits leave unordered, one writing what the other touches (0 if the title's \
         fences order all it shares between its queues; the layer orders those it sees): a graphics submission \
         against compute flights {:.1} by textures, {:.1} by ranges of host copies, a compute submission against \
         graphics flights {:.1}, {:.1}; such pairs that both name a copy of memory the GPU owns or a buffer object \
         (reads and writes not told apart; the layer does nothing to those in a list and leaves them to the \
         title's fences): {:.1}, {:.1}",
        g[0],
        g[1],
        g[2],
        g[3..].iter().sum::<f64>(),
        why(g, WHY_TITLE),
        why(g, WHY_SHARED),
        why(g, WHY_SEND),
        why(g, WHY_UNTOLD),
        sends[SEND_READBACK],
        sends[SEND_EVENT_TEXTURES],
        sends[SEND_MIP_HANDLES],
        sends[SEND_OBJECT_TEXTURES],
        sends[SEND_COPIES],
        sends[SEND_TILES],
        why(g, WHY_SETUP),
        k[0],
        k[1],
        k[2],
        k[3..].iter().sum::<f64>(),
        why(k, WHY_TITLE),
        why(k, WHY_SEND),
        why(k, WHY_SHARED),
        why(k, WHY_UNTOLD),
        why(k, WHY_SETUP),
        why(k, WHY_FETCH),
        r[GRAPHICS][0],
        r[GRAPHICS][1],
        r[GRAPHICS][2],
        r[COMPUTE][0],
        r[COMPUTE][1],
        r[COMPUTE][2],
        u[GRAPHICS][0],
        u[GRAPHICS][1],
        u[COMPUTE][0],
        u[COMPUTE][1],
        u[GRAPHICS][2],
        u[COMPUTE][2],
    );
}

/// Pure routing decision for a title list's allocator kind (`allocators::DIRECT`
/// or `allocators::COMPUTE`), given `(title_kind, real_compute, one_queue)`.
pub(crate) fn select_list_alloc_kind(title_kind: u32, real_compute: bool, one_queue: bool) -> usize {
    if title_kind == 2 && real_compute && !one_queue {
        crate::allocators::COMPUTE
    } else {
        crate::allocators::DIRECT
    }
}

/// Pure routing decision for a host queue's allocator kind.
pub(crate) fn select_queue_alloc_kind(queue: usize, real_compute: bool, one_queue: bool) -> usize {
    if queue == COMPUTE && real_compute && !one_queue {
        crate::allocators::COMPUTE
    } else {
        crate::allocators::DIRECT
    }
}

/// Pure split planner for mixed `COMPUTE` + `DIRECT` detached lists: groups
/// contiguous runs of identical `alloc_kind` into `(host_queue, indices)` slices
/// so cross-queue fence order is preserved across every fallback boundary.
pub(crate) fn plan_mixed_queue_runs(kinds: &[usize]) -> Vec<(usize, Vec<usize>)> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < kinds.len() {
        let kind = kinds[pos];
        let mut end = pos + 1;
        while end < kinds.len() && kinds[end] == kind {
            end += 1;
        }
        let q = if kind == crate::allocators::COMPUTE { COMPUTE } else { GRAPHICS };
        out.push((q, (pos..end).collect()));
        pos = end;
    }
    out
}

#[cfg(test)]
mod w7_tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D12::{D3D12_COMMAND_LIST_TYPE_COMPUTE, D3D12_COMMAND_LIST_TYPE_DIRECT};

    #[test]
    fn off_parity_routes_everything_to_direct() {
        assert_eq!(select_list_alloc_kind(2, false, false), crate::allocators::DIRECT);
        assert_eq!(select_list_alloc_kind(0, false, false), crate::allocators::DIRECT);
        assert_eq!(select_queue_alloc_kind(COMPUTE, false, false), crate::allocators::DIRECT);
        assert_eq!(select_queue_alloc_kind(GRAPHICS, false, false), crate::allocators::DIRECT);
        assert!(!real_compute_enabled());
        assert_eq!(compute_type(), D3D12_COMMAND_LIST_TYPE_DIRECT);
        assert_eq!(list_alloc_kind(2), crate::allocators::DIRECT);
        assert_eq!(queue_alloc_kind(COMPUTE), crate::allocators::DIRECT);
    }

    #[test]
    fn on_routing_separates_compute_and_direct_and_respects_one_queue() {
        assert_eq!(select_list_alloc_kind(2, true, false), crate::allocators::COMPUTE);
        assert_eq!(select_list_alloc_kind(0, true, false), crate::allocators::DIRECT);
        assert_eq!(select_list_alloc_kind(3, true, false), crate::allocators::DIRECT);
        assert_eq!(select_queue_alloc_kind(COMPUTE, true, false), crate::allocators::COMPUTE);
        assert_eq!(select_queue_alloc_kind(GRAPHICS, true, false), crate::allocators::DIRECT);
        assert_eq!(select_list_alloc_kind(2, true, true), crate::allocators::DIRECT);
        assert_eq!(select_queue_alloc_kind(COMPUTE, true, true), crate::allocators::DIRECT);
        assert_ne!(D3D12_COMMAND_LIST_TYPE_COMPUTE, D3D12_COMMAND_LIST_TYPE_DIRECT);
    }

    #[test]
    fn mixed_fallback_runs_split_at_every_kind_transition_in_order() {
        let c = crate::allocators::COMPUTE;
        let d = crate::allocators::DIRECT;
        assert_eq!(
            plan_mixed_queue_runs(&[c, c, d, c]),
            vec![(COMPUTE, vec![0, 1]), (GRAPHICS, vec![2]), (COMPUTE, vec![3])]
        );
        assert_eq!(plan_mixed_queue_runs(&[d, d]), vec![(GRAPHICS, vec![0, 1])]);
        assert_eq!(plan_mixed_queue_runs(&[]), vec![]);
    }
}

#[cfg(test)]
mod tests {
    use super::parse_one_queue;

    #[test]
    fn one_queue_flag_trims_environment_whitespace() {
        assert!(parse_one_queue(Some("1")));
        assert!(parse_one_queue(Some(" 1 \r\n")));
        assert!(!parse_one_queue(None));
        assert!(!parse_one_queue(Some("0 ")));
        assert!(!parse_one_queue(Some("true")));
    }

    #[test]
    fn relax_send_never_relaxes_sparse_tile_unmaps_or_when_disabled() {
        use super::*;
        for kind in 0..6 {
            assert!(!can_relax_untouched_send(kind, false));
        }
        assert!(can_relax_untouched_send(SEND_READBACK, true));
        assert!(can_relax_untouched_send(SEND_OBJECT_TEXTURES, true));
        assert!(can_relax_untouched_send(SEND_COPIES, true));
        // Tile unmaps and untracked event/mip sends stay strictly ordered.
        assert!(!can_relax_untouched_send(SEND_TILES, true));
        assert!(!can_relax_untouched_send(SEND_EVENT_TEXTURES, true));
        assert!(!can_relax_untouched_send(SEND_MIP_HANDLES, true));
    }
}
