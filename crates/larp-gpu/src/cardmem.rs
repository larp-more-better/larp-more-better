//! The card's memory as one budget for the whole layer: what the system
//! allows, what the layer aims to stay under, and what each pool may be
//! asked to give up for it.
//!
//! The system accounts a budget of the card's own memory to the process and
//! does not refuse what goes past it: it moves the excess to the PC's
//! memory, the card then reads it from there, and frames take seconds until
//! the device is removed (two release runs on a card with a budget of
//! 7.1 GB, as a Series S: 11.8 and 13.6 GB in use at the removal). Nothing
//! of the title's sizes itself by the host's card (its budgets are constants
//! by console), so the bound is the layer's to keep. `crate::hostmem` is
//! the account of what each pool holds; this module is what is done with it.
//!
//! **The figures.** The system's budget and use ([`figures`]) are asked once
//! a frame and held: every reader in a frame goes by the same figures, and
//! a copy made on a title thread costs no call into the system. The launch
//! may name a lower budget (`larp run --card-budget`, [`ask`]): for a
//! card other programs share, and for a run on a large card that is to
//! behave as a small one.
//!
//! **The target** is the budget less a margin ([`Figures::target`]): the
//! system's budget moves by hundreds of MB while a title runs, and what no
//! pool names (the runtime's and the driver's own) grows with it. The layer
//! aims to keep the use at or under the target.
//!
//! **The classes.** A pool is of one class ([`Class`]), which says what is
//! done with it when the use nears the target, in this order:
//! - a cache is dropped (the kept mip textures, `crate::mips` `Store::trim`;
//!   free space of the layer's heaps);
//! - what can be placed in the PC's memory instead is placed there
//!   ([`may_place`], asked when a copy is made);
//! - the title's own demand is left to the title, which bounds it by its
//!   stream budget: that budget stepped down while the world ran had the
//!   title retry refused loads tens of thousands of times a frame and shed
//!   slowly, so nothing here moves it; the player can ask for coarser
//!   streamed textures (the texture detail, [`ask_texture_drop`]), which the
//!   title then streams by its own level choice;
//! - the rest is required and is never refused.
//!
//! What was given up is counted in every build and said with the account's
//! line ([`line`]).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use crate::hostmem::Pool;

/// What may be done with a pool's memory when the use nears the target
/// (module comment), in the order it is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Class {
    /// Held to save work, made again from what the title or the layer still
    /// has: dropped first.
    Cache = 0,
    /// On the card for speed, with a variant in the PC's memory.
    Placeable,
    /// What the title streams, bounded by its own stream budget.
    TitleDemand,
    /// What the title's frame cannot do without.
    Required,
}

/// Every class, in [`Class`]'s order, with its name in the line.
pub(crate) const CLASSES: [(Class, &str); 4] = [
    (Class::Cache, "cache"),
    (Class::Placeable, "placeable"),
    (Class::TitleDemand, "the title's streaming"),
    (Class::Required, "required"),
];

/// The class of `pool`'s memory on the card. The streamed textures are two
/// classes in one pool: the kept ones are a cache, counted apart by the
/// caller (`crate::mips::kept_bytes`).
pub(crate) fn class(pool: Pool) -> Class {
    match pool {
        Pool::Streamed | Pool::Geometry => Class::TitleDemand,
        Pool::Copies | Pool::Bind => Class::Placeable,
        Pool::Textures
        | Pool::FedHeap
        | Pool::RayTracing
        | Pool::FrameGen
        | Pool::Sharpen
        | Pool::Upload
        | Pool::ReadBack
        | Pool::Diagnostics
        | Pool::AliasPool => Class::Required,
    }
}

/// Share of the card's dedicated memory the budget is held to (`LARP_CARD_BUDGET_PERCENT`,
/// `vram_limit` in settings.ini): 0 = none, else 50..=90.
static PERCENT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Holds the layer's VRAM budget to `percent` of dedicated VRAM (0 = none, else clamped 50..=90).
pub fn ask_percent(percent: u32) {
    let p = if percent == 0 { 0 } else { percent.clamp(50, 90) };
    if PERCENT.swap(p, Relaxed) != p {
        tracing::info!(
            percent = p,
            "card memory: video memory limit (0: none); caps the budget to a share of dedicated VRAM"
        );
    }
}

fn percent_cap() -> u64 {
    let percent = u64::from(PERCENT.load(Relaxed));
    if percent == 0 {
        return 0;
    }
    static TOTAL: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let total = match TOTAL.get() {
        Some(t) => *t,
        None => {
            let Some(t) = crate::host::host().and_then(|h| h.dedicated_video_memory()) else {
                return 0;
            };
            *TOTAL.get_or_init(|| t)
        }
    };
    total / 100 * percent
}

/// The budget the launch asked for, in bytes; 0: the system's.
static ASKED: AtomicU64 = AtomicU64::new(0);

/// The launch names a budget of the card's memory (`larp run
/// --card-budget`), in bytes: it takes the place of the system's where it
/// is lower. Call before the title runs.
pub fn ask(budget: Option<u64>) {
    ASKED.store(budget.unwrap_or(0), Relaxed);
    if let Some(b) = budget {
        tracing::info!("card memory: budget {} MB (--card-budget); the lower of it and the system's holds", b >> 20);
    }
}

/// The card's memory as the layer goes by it, in bytes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Figures {
    /// The budget: the system's, or the launch's where that is lower.
    pub(crate) budget: u64,
    /// The system's own budget.
    pub(crate) system: u64,
    /// The card's own memory in use, by the system's count.
    pub(crate) used: u64,
}

impl Figures {
    /// What the layer aims to stay under: the budget less a sixteenth of
    /// it, at least [`MARGIN_LEAST`].
    pub(crate) fn target(&self) -> u64 {
        self.budget.saturating_sub((self.budget / 16).max(MARGIN_LEAST))
    }

    /// The free space the streamed textures' heaps are held at while the
    /// use is near the target (`crate::mips` `Store::trim`): what the
    /// textures of the next frames take with no heap made. A sixteenth of
    /// the budget, between [`RESERVE_LEAST`] and [`RESERVE_MOST`].
    pub(crate) fn reserve(&self) -> u64 {
        (self.budget / 16).clamp(RESERVE_LEAST, RESERVE_MOST)
    }
}

/// The least margin between the budget and the target.
const MARGIN_LEAST: u64 = 256 << 20;
/// The bounds of [`Figures::reserve`].
const RESERVE_LEAST: u64 = 256 << 20;
const RESERVE_MOST: u64 = 1 << 30;

/// How long figures are held when no frame begins (a load).
const HELD: Duration = Duration::from_millis(50);

/// The last look at the system: the frame and the time of it, what it
/// gave, and the bytes of the streamed textures' heaps then.
struct Look {
    frame: u64,
    at: Option<Instant>,
    figures: Option<Figures>,
    heaps: u64,
    placed: u64,
}

static LOOK: Mutex<Look> = Mutex::new(Look { frame: 0, at: None, figures: None, heaps: 0, placed: 0 });

/// The card's room under the target at the last look, with the count of
/// looks it is from, in one word ([`room`]): the count in the high 32 bits,
/// the room in the low 32 in [`ROOM_UNIT`]s, [`NO_FIGURES`] where the system
/// reports none.
static ROOM_LOOK: AtomicU64 = AtomicU64::new(NO_FIGURES as u64);
const ROOM_UNIT: u64 = 64 << 10;
const NO_FIGURES: u32 = u32::MAX;

fn publish_room(word: &AtomicU64, room: Option<u64>) {
    let units = room.map_or(NO_FIGURES, |r| (r / ROOM_UNIT).min(u64::from(NO_FIGURES - 1)) as u32);
    let _ = word.fetch_update(std::sync::atomic::Ordering::Release, Relaxed, |w| {
        Some(((w >> 32).wrapping_add(1) & 0xFFFF_FFFF) << 32 | u64::from(units))
    });
}

fn read_room(word: &AtomicU64) -> (u64, Option<u64>) {
    let w = word.load(std::sync::atomic::Ordering::Acquire);
    let units = w as u32;
    (w >> 32, (units != NO_FIGURES).then(|| u64::from(units) * ROOM_UNIT))
}

/// The card's room under the target as of the last look ([`ROOM_LOOK`]),
/// lock-free so `crate::pager`'s loan can read it under title locks.
pub(crate) fn room() -> (u64, Option<u64>) {
    read_room(&ROOM_LOOK)
}

#[cfg(test)]
pub(crate) fn set_room(room: Option<u64>) {
    publish_room(&ROOM_LOOK, room);
}

/// The figures of this frame and the streamed textures' heaps' bytes at the
/// look that gave them; the system is asked at the first call of a frame
/// (and after [`HELD`] where none begins). `None`: the system reports none.
fn look() -> (std::sync::MutexGuard<'static, Look>, Option<Option<Figures>>) {
    let frame = crate::frame::current();
    let mut l = LOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if l.at.is_some_and(|at| l.frame == frame && at.elapsed() < HELD) {
        return (l, None);
    }
    let asked = match (percent_cap(), ASKED.load(Relaxed)) {
        (0, a) => a,
        (p, 0) => p,
        (p, a) => p.min(a),
    };
    l.figures = video_memory().map(|[system, used]| Figures {
        budget: if asked == 0 { system } else { system.min(asked) },
        system,
        used,
    });
    l.heaps = crate::texheap::bytes().map_or(0, |[heaps, _]| heaps);
    publish_room(&ROOM_LOOK, l.figures.map(|f| f.target().saturating_sub(f.used)));
    l.placed = 0;
    (l.frame, l.at) = (frame, Some(Instant::now()));
    add(LOOKS, 1);
    if l.figures.is_some_and(|f| f.used > f.target()) {
        add(LOOKS_OVER, 1);
    }
    let refreshed = l.figures;
    (l, Some(refreshed))
}

/// The WDDM spill guard applies from 7 through 17 GiB of dedicated VRAM.
const SPILL_GUARD_MIN_DEDICATED: u64 = crate::heaps::TINY_CARD;
const SPILL_GUARD_MAX_DEDICATED: u64 = 17 << 30;
const SPILL_SUSTAINED_LOOKS: u32 = 12;
const SPILL_TRIM_COOLDOWN_LOOKS: u32 = 30;
const SPILL_CARD_POOL_KEEP_EMPTY: usize = 2;

#[inline]
const fn spill_guard_eligible(dedicated: u64) -> bool {
    dedicated >= SPILL_GUARD_MIN_DEDICATED && dedicated <= SPILL_GUARD_MAX_DEDICATED
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct WddmSpillAction {
    warn: bool,
    trim: bool,
    sustained: u32,
}

#[derive(Default)]
struct WddmSpillGuard {
    over_streak: u32,
    cooldown: u32,
    warned: bool,
}

impl WddmSpillGuard {
    const fn new() -> Self {
        Self { over_streak: 0, cooldown: 0, warned: false }
    }

    fn observe(&mut self, dedicated: u64, figures: Figures) -> WddmSpillAction {
        if !spill_guard_eligible(dedicated) {
            self.over_streak = 0;
            return WddmSpillAction::default();
        }
        if figures.system > 0 && figures.used > figures.system {
            self.over_streak = self.over_streak.saturating_add(1);
            if self.over_streak >= SPILL_SUSTAINED_LOOKS {
                let warn = !self.warned;
                self.warned = true;
                let trim = self.cooldown == 0;
                if trim {
                    self.cooldown = SPILL_TRIM_COOLDOWN_LOOKS;
                } else {
                    self.cooldown -= 1;
                }
                return WddmSpillAction { warn, trim, sustained: self.over_streak };
            }
        } else {
            self.over_streak = 0;
            self.cooldown = self.cooldown.saturating_sub(1);
        }
        WddmSpillAction { warn: false, trim: false, sustained: self.over_streak }
    }
}

static WDDM_SPILL_GUARD: Mutex<WddmSpillGuard> = Mutex::new(WddmSpillGuard::new());
static SPILL_TRIM_ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SPILL_TRIM_RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
static TEST_CARD: Mutex<Option<[u64; 3]>> = Mutex::new(None);

#[cfg(test)]
pub(crate) fn card_for_test(card: Option<[u64; 3]>) {
    *TEST_CARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = card;
}

#[cfg(test)]
fn test_card() -> Option<[u64; 3]> {
    *TEST_CARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
pub(crate) fn spill_one_look_short(card: [u64; 3]) {
    *TEST_CARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(card);
    for _ in 1..SPILL_SUSTAINED_LOOKS {
        crate::frame::begin_next();
        assert!(figures().is_some());
    }
    crate::frame::begin_next();
}

#[cfg(test)]
pub(crate) fn spill_state() -> (bool, bool) {
    let cooling = WDDM_SPILL_GUARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner).cooldown > 0;
    (cooling, SPILL_TRIM_ASKED.load(std::sync::atomic::Ordering::Acquire))
}

fn video_memory() -> Option<[u64; 2]> {
    #[cfg(test)]
    if let Some([_, system, used]) = test_card() {
        return Some([system, used]);
    }
    crate::host::host().and_then(|h| h.video_memory()).map(|[system, used, ..]| [system, used])
}

fn spill_dedicated() -> u64 {
    #[cfg(test)]
    if let Some([dedicated, ..]) = test_card() {
        return dedicated;
    }
    crate::heaps::dedicated()
}

fn check_wddm_spill_guard(figures: Option<Figures>) {
    let Some(figures) = figures else { return };
    let dedicated = spill_dedicated();
    if !spill_guard_eligible(dedicated) {
        return;
    }
    let action = WDDM_SPILL_GUARD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .observe(dedicated, figures);
    if action.warn {
        tracing::warn!(
            used_mb = figures.used >> 20,
            budget_mb = figures.system >> 20,
            dedicated_mb = dedicated >> 20,
            sustained_looks = action.sustained,
            "WDDM VRAM budget exceeded; consider lowering RT/GI/streaming settings"
        );
    }
    if action.trim {
        SPILL_TRIM_ASKED.store(true, std::sync::atomic::Ordering::Release);
    }
}

pub(crate) fn trim_spill() {
    if !SPILL_TRIM_ASKED.load(Relaxed) || !SPILL_TRIM_ASKED.swap(false, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    trim_spill_caches();
}

fn trim_spill_caches() {
    // Trim only non-required caches; never touch Class::Required or Class::TitleDemand.
    // Preserve SPARE_LEAST on texheap (late-read GPU-fault floor) and match sweep's card_pool floor.
    crate::texheap::keep_empty(SPARE_LEAST);
    crate::rt::trim_spare_slabs();
    crate::mips::trim_if_needed();
    crate::heaps::trim_idle();
    crate::card_pool::trim(SPILL_CARD_POOL_KEEP_EMPTY);
}

struct SpillTrimRunning;

impl Drop for SpillTrimRunning {
    fn drop(&mut self) {
        SPILL_TRIM_RUNNING.store(false, std::sync::atomic::Ordering::Release);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SpillTrim {
    Started,
    StillRunning,
    NoThread,
}

pub(crate) fn trim_spill_now() -> SpillTrim {
    if SPILL_TRIM_RUNNING.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return SpillTrim::StillRunning;
    }
    let running = SpillTrimRunning;
    let spawned = std::thread::Builder::new().name("larp-spill-trim".into()).spawn(move || {
        let _running = running;
        let started = Instant::now();
        trim_spill_caches();
        tracing::info!("card memory: the stalled submission's trim took {} ms", started.elapsed().as_millis());
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "card memory: no thread for the stalled submission's trim");
        return SpillTrim::NoThread;
    }
    SpillTrim::Started
}

#[cfg(test)]
pub(crate) fn spill_trim_running() -> bool {
    SPILL_TRIM_RUNNING.load(std::sync::atomic::Ordering::Acquire)
}

fn near_or_over_budget(system: u64, used: u64) -> bool {
    system > 0 && used > Figures { budget: system, system, used }.target()
}

pub(crate) fn past_target_now() -> Option<bool> {
    #[cfg(test)]
    if let Some([_, system, used]) = test_card() {
        return Some(near_or_over_budget(system, used));
    }
    crate::host::made_host()?.video_memory_groups().map(|[own, _]| near_or_over_budget(own[0], own[1]))
}

fn trim_empty_heaps(refreshed: Option<Option<Figures>>) {
    if let Some(figures) = refreshed {
        crate::texheap::keep_empty(spare_bytes(figures, crate::texheap::empty_bytes()));
        check_wddm_spill_guard(figures);
    }
}

/// The most bytes of empty heaps the streamed textures' pools keep
/// together, however much room the card has.
pub(crate) const SPARE_MOST: u64 = 1 << 30;
/// The bytes of empty heaps the pools keep together however tight the card
/// is, retaining the heaps that emptied most recently.
pub(crate) const SPARE_LEAST: u64 = 2 * crate::texheap::BLOCK;

/// How many bytes of empty heaps the streamed textures' pools keep
/// together, by the card's room: half of what the use other than the
/// `kept` empty heaps leaves under the target, between [`SPARE_LEAST`] and
/// [`SPARE_MOST`]; with no figures, [`SPARE_LEAST`].
pub(crate) fn spare_bytes(figures: Option<Figures>, kept: u64) -> u64 {
    let room = figures.map_or(0, |f| {
        f.target().saturating_sub(f.used.saturating_sub(kept))
    });
    (room / 2).clamp(SPARE_LEAST, SPARE_MOST)
}

/// The card's memory as the layer goes by it this frame; `None`: the
/// system reports no figures.
pub(crate) fn figures() -> Option<Figures> {
    let (l, refreshed) = look();
    let figures = l.figures;
    drop(l);
    trim_empty_heaps(refreshed);
    figures
}

/// The texture detail the player asked for (`larp_game` `settings.rs`
/// `Target::TextureDetail`): how many levels below the title's choice every
/// streamed texture is asked for, 0 to 2. The title's own band choice is
/// replaced whole by one that takes this many bands off its answer
/// (`apps/larp` `hooks.rs` `stream_band`); the title then drops the
/// levels through its own jobs and sets its own views. Textures loaded
/// whole with their resource have no bands and keep every level.
static TEXTURE_DROP: AtomicU64 = AtomicU64::new(0);

/// Whether the title's band choice is the layer's (`stream_band` placed).
static TEXTURE_DROP_PLACED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The player's texture detail: `levels` below the title's choice.
pub fn ask_texture_drop(levels: u32) {
    let levels = levels.min(MOST_TEXTURE_DROP);
    if TEXTURE_DROP.swap(u64::from(levels), Relaxed) != u64::from(levels) {
        tracing::info!("card memory: streamed textures {levels} levels below the title's choice");
    }
}

/// The most levels [`ask_texture_drop`] takes: the bands are four, and the
/// coarsest stays.
const MOST_TEXTURE_DROP: u32 = 2;

/// The levels below the title's choice; read at every band the title
/// chooses.
pub fn texture_drop() -> u32 {
    TEXTURE_DROP.load(Relaxed) as u32
}

/// The title's band choice is the layer's: [`ask_texture_drop`] reaches it.
pub fn texture_drop_placed() {
    TEXTURE_DROP_PLACED.store(true, Relaxed);
}

/// The texture detail's line for the menu: empty when it takes effect.
pub fn texture_drop_status() -> String {
    if TEXTURE_DROP_PLACED.load(Relaxed) {
        String::new()
    } else {
        larp_core::i18n::text("status.texture_drop_inactive").to_owned()
    }
}

/// Whether the streamed textures' heaps may grow by `bytes`: the use, with
/// what those heaps grew by since the frame's look, stays at or under the
/// target. With no figures, they may.
pub(crate) fn may_grow(bytes: u64) -> bool {
    let (l, refreshed) = look();
    let res = match l.figures {
        None => true,
        Some(f) => {
            let grown = crate::texheap::bytes().map_or(0, |[heaps, _]| heaps.saturating_sub(l.heaps));
            bytes <= f.target().saturating_sub(f.used).saturating_sub(l.placed).saturating_sub(grown)
        }
    };
    drop(l);
    trim_empty_heaps(refreshed);
    res
}

/// Extra VRAM headroom reserved under the placement cap on tight-budget
/// GPUs (`< SHARE_UNDER`) while frame generation is active (input copies &
/// runtime working memory not tracked by a named pool; PR #150).
const UPSCALER_ROOM: u64 = 512 << 20;

/// The share of the budget copies of title memory may fill ([`may_place`]), in percent.
const PLACE_PERCENT: u64 = 80;

/// `LARP_CARD_PLACE_PERCENT=<50..90>` in place of [`PLACE_PERCENT`]. More keeps more copies
/// in the card's memory once its textures are there, and leaves less for those still to come.
fn place_percent() -> u64 {
    static ASKED: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| {
        let percent = place_percent_from(std::env::var("LARP_CARD_PLACE_PERCENT").ok().as_deref());
        if percent != PLACE_PERCENT {
            tracing::info!(percent, "card memory: share of the budget for copies of title memory (LARP_CARD_PLACE_PERCENT)");
        }
        percent
    })
}

fn place_percent_from(value: Option<&str>) -> u64 {
    value.and_then(|v| v.trim().parse::<u64>().ok()).map_or(PLACE_PERCENT, |p| p.clamp(50, 90))
}

fn placement_cap(budget: u64, percent: u64, upscaler: bool) -> u64 {
    let cap = budget / 100 * percent;
    if upscaler && budget < SHARE_UNDER { cap.saturating_sub(UPSCALER_ROOM) } else { cap }
}

fn fg_active() -> bool {
    crate::dlssfg::generated_each() > 0 || crate::slfg::shown_per_frame() > 1 || crate::xefg::presents()
}

/// Whether a copy of title memory of `bytes` may be made in the card's
/// memory instead of the PC's (`crate::shadow`): with it the use stays
/// under four fifths of the budget, or the share asked for
/// ([`placement_cap`], [`place_percent`]). Copies are made as
/// the world loads, before its textures and targets are on the card: the
/// fifth is theirs. With no figures, it may. What was allowed since the
/// frame's look is counted with the use: a load makes many copies between
/// two looks.
pub(crate) fn may_place(bytes: u64) -> bool {
    let (mut l, refreshed) = look();
    let res = match l.figures {
        None => true,
        Some(f) => {
            let headroom = placement_cap(f.budget, place_percent(), fg_active()).saturating_sub(f.used);
            if bytes > headroom.saturating_sub(l.placed) {
                false
            } else {
                l.placed += bytes;
                true
            }
        }
    };
    drop(l);
    trim_empty_heaps(refreshed);
    res
}

/// Whether the host copies of the title's alias pool share memory as the
/// title's resources share pages (`crate::poolheap`), as far as is known
/// now: on a UMA host (its card memory is the system's), on a card whose
/// budget is under [`share_under`], and from the first placement of the pool
/// whose members need it ([`share_pool_of`]). Sharing saves memory and
/// nothing else, so a card with room keeps a host copy of its own for each
/// resource. `LARP_ALIAS_SHARE=1` or `0` (also `true`/`on`/`yes` or
/// `false`/`off`/`no`) says it for the run, whatever the card.
pub(crate) fn share_pool() -> bool {
    share_pool_why().is_some()
}

/// As [`share_pool`], with the reason.
pub(crate) fn share_pool_why() -> Option<&'static str> {
    by_card().or_else(|| BY_NEED.get().copied())
}

// By the first figures there are, and then for the run: the budget moves
// while the title runs, and a pool laid out is not taken apart.
static DECIDED: std::sync::OnceLock<Option<&str>> = std::sync::OnceLock::new();

/// Reports the current policy without sampling the budget or making a decision.
pub(crate) fn alias_share_snapshot() -> Option<bool> {
    if BY_NEED.get().is_some() {
        return Some(true);
    }
    DECIDED.get().map(Option::is_some)
}

/// Why the pool shares by the card alone ([`share_decision`]), if it does.
fn by_card() -> Option<&'static str> {
    if let Some(&why) = DECIDED.get() {
        return why;
    }
    let asked = share_asked();
    // The look at the system is taken only when nothing above it decides.
    let uma = asked.is_none() && crate::host::is_uma_if_ready();
    let budget = if asked.is_none() && !uma { figures().map(|f| f.budget) } else { None };
    let decision = share_decision(asked, uma, budget, crate::host::on_wine())?;
    *DECIDED.get_or_init(|| {
        match decision.source {
            ShareSource::Override => tracing::info!(
                "alias pool: host memory sharing {} (LARP_ALIAS_SHARE)",
                if decision.share { "on" } else { "off" }
            ),
            ShareSource::Uma => {
                tracing::info!("alias pool: host memory sharing on (UMA host); LARP_ALIAS_SHARE=0 turns it off");
            }
            ShareSource::Budget { budget, threshold } => tracing::info!(
                "alias pool: host memory sharing {} (card budget {} MB, threshold {} MB, wine {}){};                  LARP_ALIAS_SHARE=1 or 0 sets it",
                if decision.share { "on" } else { "off" },
                budget >> 20,
                threshold >> 20,
                crate::host::on_wine(),
                if !decision.share && shares_by_need(may_share_by_need(), budget, u64::MAX).is_some() {
                    format!("; a pool whose members would take over {SHARE_OVER}% of that budget still shares")
                } else {
                    String::new()
                }
            ),
        }
        decision.share.then(|| decision.source.why())
    })
}

/// What `LARP_ALIAS_SHARE` says, if anything.
fn share_asked() -> Option<bool> {
    static ASKED: std::sync::LazyLock<Option<bool>> =
        std::sync::LazyLock::new(|| parse_alias_share_override(std::env::var_os("LARP_ALIAS_SHARE").as_deref()));
    *ASKED
}

/// Whether [`share_pool`] may still become true by what a placement of the
/// pool needs ([`share_pool_of`]): discrete NVIDIA on native Windows,
/// where 12-16 GB cards benefit from sharing when the alias pool exceeds
/// [`SHARE_OVER`]% of the card budget.
pub(crate) fn may_share_by_need() -> bool {
    static NVIDIA: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    share_asked().is_none()
        && figures().is_some()
        && !crate::host::on_wine()
        && crate::host::host().is_some_and(|h| *NVIDIA.get_or_init(|| h.is_discrete_nvidia()))
}

/// Whether the members of a placement of the pool share memory, whose host
/// copies come to `own` bytes with memory of their own each: the reason, if
/// they do. Once one shares, every later one does.
pub(crate) fn share_pool_of(own: u64, budget: Option<u64>) -> Option<&'static str> {
    share_pool_why().or_else(|| {
        let why = shares_by_need(may_share_by_need(), budget?, own)?;
        Some(*BY_NEED.get_or_init(|| why))
    })
}

/// Set by the first placement of the pool that shares by its need
/// ([`share_pool_of`]).
static BY_NEED: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

/// [`share_pool_of`]'s rule past the card's own ([`share_decision`]):
/// shares when `by_need` holds, `budget < SHARE_BY_NEED_UNDER`, and
/// `own > budget / 100 * SHARE_OVER`.
fn shares_by_need(by_need: bool, budget: u64, own: u64) -> Option<&'static str> {
    (by_need && budget < SHARE_BY_NEED_UNDER && own > budget / 100 * SHARE_OVER)
        .then_some("memory of their own each would take too much of the card's budget")
}

/// What decided [`share_pool`], for the log line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShareSource {
    Override,
    Uma,
    Budget { budget: u64, threshold: u64 },
}

impl ShareSource {
    fn why(self) -> &'static str {
        match self {
            ShareSource::Override => "LARP_ALIAS_SHARE",
            ShareSource::Uma => "the card's memory is the system's",
            ShareSource::Budget { threshold: SHARE_UNDER_WINE, .. } => "the card's budget is under 16 GB",
            ShareSource::Budget { .. } => "the card's budget is under 10 GB",
        }
    }
}

/// [`share_pool`]'s answer and what decided it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ShareDecision {
    share: bool,
    source: ShareSource,
}

fn share_decision(asked: Option<bool>, uma: bool, budget: Option<u64>, wine: bool) -> Option<ShareDecision> {
    if let Some(share) = asked {
        return Some(ShareDecision { share, source: ShareSource::Override });
    }
    if uma {
        return Some(ShareDecision { share: true, source: ShareSource::Uma });
    }
    let budget = budget?;
    let threshold = share_under(wine);
    Some(ShareDecision { share: budget < threshold, source: ShareSource::Budget { budget, threshold } })
}

fn parse_alias_share_override(value: Option<&std::ffi::OsStr>) -> Option<bool> {
    match larp_core::switch::word_in("LARP_ALIAS_SHARE", value, &["1", "true", "on", "yes", "0", "false", "off", "no"]) {
        Some("1" | "true" | "on" | "yes") => Some(true),
        Some("0" | "false" | "off" | "no") => Some(false),
        _ => None,
    }
}

/// The budget under which the alias pool's host copies share memory natively
/// ([`share_pool`]): as a Series S, with a host copy each, the layer held
/// 9.4 to 9.7 GB on the card. (The system's budget is under the card's
/// size: a card of 10 GB has about 9.)
const SHARE_UNDER: u64 = 10 << 30;

/// The budget under which the alias pool's host copies share memory under
/// Wine ([`share_pool`]). A 16 GB card's budget is under this line and shares.
const SHARE_UNDER_WINE: u64 = 16 << 30;

/// The percentage of the budget past which the members of the alias pool
/// share memory on a larger discrete NVIDIA card ([`shares_by_need`]).
const SHARE_OVER: u64 = 25;

/// The budget from which the alias pool no longer shares by what it needs
/// ([`shares_by_need`]): 16 GB cards have budgets under this line; 20/24/32 GB
/// cards are at or above it.
const SHARE_BY_NEED_UNDER: u64 = 16 << 30;

fn share_under(wine: bool) -> u64 {
    if wine { SHARE_UNDER_WINE } else { SHARE_UNDER }
}

// What was given up and what went past the target, since the last line.
const LOOKS: usize = 0;
const LOOKS_OVER: usize = 1;
/// Kept textures dropped for the target, and their bytes.
pub(crate) const KEPT_DROPPED: usize = 2;
pub(crate) const KEPT_DROPPED_BYTES: usize = 3;
/// Textures placed in a heap made past the target (no room in the heaps
/// there were), and textures larger than a heap, given one of their own.
pub(crate) const PAST_TARGET: usize = 4;
pub(crate) const OWN_HEAP: usize = 5;
/// Streamed textures placed; those of them placed on 4 KiB, and the bytes
/// that took less than the default alignment would have
/// (`crate::texheap`).
pub(crate) const PLACED: usize = 6;
pub(crate) const PLACED_SMALL: usize = 7;
pub(crate) const PLACED_SMALL_SAVED: usize = 8;
pub(crate) const REUSED_HEAP: usize = 9;
pub(crate) const REUSED_ALLOCATION_INFO: usize = 10;
const COUNTS: usize = 11;

static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

/// Counts `n` of `what` (one of the constants above).
pub(crate) fn add(what: usize, n: u64) {
    COUNT[what].fetch_add(n, Relaxed);
}

/// The budget's part of the account's line (`crate::hostmem` `line`), with
/// `kept` bytes of kept textures and the account `a`; the counts are since
/// the last call.
pub(crate) fn line(a: &crate::hostmem::Account, kept: u64) -> String {
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].swap(0, Relaxed));
    let mb = |b: u64| b >> 20;
    let Some(f) = figures() else {
        return "; the card's budget: the system reports no figures, so nothing is bounded".to_owned();
    };
    let mut by = [0u64; CLASSES.len()];
    for (pool, bytes) in a.largest(crate::hostmem::Place::Card) {
        by[class(pool) as usize] += bytes;
    }
    // The kept textures are the streamed pool's cache; the heaps' free
    // space is nobody's.
    let kept = kept.min(by[Class::TitleDemand as usize]);
    by[Class::TitleDemand as usize] -= kept;
    by[Class::Cache as usize] += kept + a.free[crate::hostmem::Place::Card as usize];
    let named: u64 = by.iter().sum();
    by[Class::Required as usize] += f.used.saturating_sub(named);
    let classes = CLASSES.iter().map(|&(class, name)| format!("{name} {}", mb(by[class as usize]))).collect::<Vec<_>>().join(", ");
    let heaps = crate::texheap::blocks().zip(crate::texheap::empty_since_line()).map_or(
        String::new(),
        |([blocks, pooled, all, spare], [most, ceiling, oldest])| {
            format!(
                "; the streamed textures' heaps: {blocks} of {} MB, {spare} of them empty and kept (the oldest for {} s; \
                 at most {} MB of empty heaps at a look since the last line, under a ceiling of {} MB now), {} MB in \
                 heaps of one texture",
                mb(crate::texheap::BLOCK),
                oldest / 1000,
                mb(most),
                mb(ceiling),
                mb(all.saturating_sub(pooled))
            )
        },
    );
    format!(
        "; the card's budget: target {} of a budget of {}{}, the use {} it by {}; by class: {classes} (what no pool names \
         is with the required){heaps}; since the last line: {} of {} looks over the target, {} kept textures dropped for \
         it ({} MB), {} textures placed in a heap made past it, {} given a heap of their own; of {} streamed textures \
         placed {} reused existing heaps without a budget check, {} reused allocation requirements, {} on 4 KiB, {} MB less than at 64 KiB",
        mb(f.target()),
        mb(f.budget),
        if f.budget < f.system { " (--card-budget)" } else { "" },
        if f.used > f.target() { "over" } else { "under" },
        mb(f.used.abs_diff(f.target())),
        c[LOOKS_OVER],
        c[LOOKS],
        c[KEPT_DROPPED],
        mb(c[KEPT_DROPPED_BYTES]),
        c[PAST_TARGET],
        c[OWN_HEAP],
        c[PLACED],
        c[REUSED_HEAP],
        c[REUSED_ALLOCATION_INFO],
        c[PLACED_SMALL],
        mb(c[PLACED_SMALL_SAVED]),
    )
}

#[cfg(test)]
mod share_tests {
    use std::ffi::OsStr;

    use super::{parse_alias_share_override, share_decision, shares_by_need};

    #[test]
    fn a_larger_card_shares_its_pool_only_where_the_pool_takes_much_of_it() {
        let mb = |n: u64| n << 20;
        // 12 GB NVIDIA card on Windows: XSX 4K / 1440p shares, XSS 1080p does not.
        assert!(shares_by_need(true, mb(11323), mb(5500)).is_some());
        assert!(shares_by_need(true, mb(11323), mb(3400)).is_some());
        assert!(shares_by_need(true, mb(12200), mb(3400)).is_some());
        assert!(shares_by_need(true, mb(11323), mb(1800)).is_none());
        // 16 GB NVIDIA card (RTX 5060 Ti / 4060 Ti 16 GB, budget ~14.4-15.2 GB):
        // shares when alias pool exceeds 25% of budget (~3.6+ GB), not on 24/32 GB.
        assert!(shares_by_need(true, mb(14400), mb(3800)).is_some());
        assert!(shares_by_need(true, mb(15200), mb(5855)).is_some());
        assert!(shares_by_need(true, mb(16383), mb(5855)).is_some());
        assert!(shares_by_need(true, mb(16384), mb(5855)).is_none());
        assert!(shares_by_need(true, mb(16384), u64::MAX).is_none());
        assert!(shares_by_need(true, mb(23400), mb(5855)).is_none());
        assert!(shares_by_need(true, mb(31000), mb(5855)).is_none());
        // Non-NVIDIA or Wine: decided by budget alone.
        assert!(shares_by_need(false, mb(11323), mb(5500)).is_none());
        assert!(shares_by_need(false, mb(15500), mb(15000)).is_none());
    }

    #[test]
    fn a_sharing_decision_gives_its_reason_in_words() {
        let gib = |n: u64| n << 30;
        let why = |asked, uma, budget, wine| {
            share_decision(asked, uma, budget, wine).filter(|d| d.share).map(|d| d.source.why())
        };
        assert_eq!(why(Some(true), false, None, false), Some("LARP_ALIAS_SHARE"));
        assert_eq!(why(None, true, None, false), Some("the card's memory is the system's"));
        assert_eq!(why(None, false, Some(gib(8)), false), Some("the card's budget is under 10 GB"));
        assert_eq!(why(None, false, Some(gib(12)), true), Some("the card's budget is under 16 GB"));
        assert_eq!(why(None, false, Some(gib(12)), false), None);
        assert_eq!(why(Some(false), true, Some(gib(8)), true), None);
    }

    #[test]
    fn alias_share_override_parses_words_case_insensitively() {
        assert_eq!(parse_alias_share_override(Some(OsStr::new("1"))), Some(true));
        assert_eq!(parse_alias_share_override(Some(OsStr::new(" On "))), Some(true));
        assert_eq!(parse_alias_share_override(Some(OsStr::new("0"))), Some(false));
        assert_eq!(parse_alias_share_override(Some(OsStr::new("FALSE"))), Some(false));
        assert_eq!(parse_alias_share_override(Some(OsStr::new("auto"))), None);
        assert_eq!(parse_alias_share_override(None), None);
    }

    #[test]
    fn wddm_spill_guard_covers_seven_through_seventeen_gib() {
        use super::{SPARE_LEAST, SPILL_CARD_POOL_KEEP_EMPTY, spill_guard_eligible};
        const GIB: u64 = 1 << 30;
        const MIB: u64 = 1 << 20;

        assert_eq!(SPARE_LEAST, 2 * crate::texheap::BLOCK);
        assert_eq!(SPARE_LEAST, 4 * crate::texheap::SMALL_CARD_BLOCK);
        assert_eq!(SPILL_CARD_POOL_KEEP_EMPTY, 2);

        let min = 7 * GIB;
        let max = 17 * GIB;
        for dedicated in [0, 4 * GIB, 6 * GIB, min - 1, max + 1, 18 * GIB, 24 * GIB, 32 * GIB] {
            assert!(!spill_guard_eligible(dedicated), "{dedicated} bytes");
        }
        for dedicated in [
            min, 8017 * MIB, 8 * GIB, 9 * GIB + 512 * MIB, 10 * GIB,
            12 * GIB, 16 * GIB, 16_048 * MIB, max,
        ] {
            assert!(spill_guard_eligible(dedicated), "{dedicated} bytes");
        }
    }

    #[test]
    fn copies_fill_four_fifths_of_the_budget_unless_another_share_is_asked_for() {
        use super::{Figures, PLACE_PERCENT, UPSCALER_ROOM, place_percent_from, placement_cap};
        for (value, percent) in [
            (None, PLACE_PERCENT), (Some("much"), PLACE_PERCENT), (Some(" 88 "), 88), (Some("0"), 50), (Some("100"), 90),
        ] {
            assert_eq!(place_percent_from(value), percent, "{value:?}");
        }
        // The 8 GB card of a report: 5606 MB of 7035 in use is at the default's edge.
        const MIB: u64 = 1 << 20;
        let budget = 7035 * MIB;
        let room = |percent| (placement_cap(budget, percent, false) - 5606 * MIB) / MIB;
        assert_eq!((room(80), room(88)), (21, 584));
        assert_eq!(placement_cap(budget, 80, false) - placement_cap(budget, 80, true), UPSCALER_ROOM);
        // The most that can be asked for stays under what the layer aims for.
        let target = Figures { budget, system: budget, used: 0 }.target();
        assert!(placement_cap(budget, 90, false) < target);
    }

    #[test]
    fn pressure_is_the_use_past_the_target_under_the_system_budget() {
        use super::near_or_over_budget;
        const MIB: u64 = 1 << 20;
        let budget = 6860 * MIB;
        assert!(!near_or_over_budget(0, 1));
        assert!(!near_or_over_budget(budget, budget - 512 * MIB));
        assert!(!near_or_over_budget(budget, budget - 429 * MIB));
        assert!(near_or_over_budget(budget, budget - 428 * MIB));
        assert!(near_or_over_budget(budget, budget + 256 * MIB));
    }

    #[test]
    fn wddm_spill_guard_waits_for_sustained_spill_and_honors_cooldown() {
        use super::{
            Figures, SPILL_SUSTAINED_LOOKS, SPILL_TRIM_COOLDOWN_LOOKS, WddmSpillAction, WddmSpillGuard,
        };
        const MIB: u64 = 1 << 20;
        for (card, budget) in [(8017 * MIB, 6860 * MIB), (16_048 * MIB, 15 << 30)] {
            let over = Figures { budget, system: budget, used: budget + 256 * MIB };
            let under = Figures { used: budget, ..over };
            let mut guard = WddmSpillGuard::new();
            let mut excluded = WddmSpillGuard::new();

            for _ in 0..(SPILL_SUSTAINED_LOOKS - 1) {
                let action = guard.observe(card, over);
                assert!(!action.warn && !action.trim);
            }
            assert_eq!(guard.observe(card, under), WddmSpillAction::default());

            for sustained in 1..SPILL_SUSTAINED_LOOKS {
                let action = guard.observe(card, over);
                assert_eq!(action, WddmSpillAction { sustained, ..WddmSpillAction::default() });
            }
            assert_eq!(
                guard.observe(card, over),
                WddmSpillAction { warn: true, trim: true, sustained: SPILL_SUSTAINED_LOOKS }
            );
            for _ in 0..SPILL_TRIM_COOLDOWN_LOOKS {
                let action = guard.observe(card, over);
                assert!(!action.warn && !action.trim);
                assert_eq!(excluded.observe(6 << 30, over), WddmSpillAction::default());
                assert_eq!(excluded.observe(32 << 30, over), WddmSpillAction::default());
            }
            let next_trim = guard.observe(card, over);
            assert!(!next_trim.warn && next_trim.trim);
        }
    }
}

#[cfg(test)]
pub(crate) fn simulated_dedicated_vram(real: u64) -> u64 {
    std::env::var("LARP_SIM_VRAM_MB")
        .ok()
        .and_then(|mb| mb.parse::<u64>().ok())
        .and_then(|mb| mb.checked_mul(1 << 20))
        .unwrap_or(real)
}

/// Run a test that changes GPU policy in a fresh process with its own globals.
#[cfg(test)]
pub(crate) fn isolated_gpu_test(name: &str, simulated_mb: Option<&str>, test: impl FnOnce()) {
    const CHILD: &str = "LARP_TEST_GPU_POLICY_CHILD";
    // libtest names omit the crate prefix included by module_path!().
    let name = name.split_once("::").expect("fully qualified test name").1;
    if std::env::var(CHILD).as_deref() == Ok(name) {
        test();
        return;
    }
    let mut child = std::process::Command::new(std::env::current_exe().expect("test executable"));
    child.args(["--exact", name, "--include-ignored", "--nocapture"]).env(CHILD, name);
    child.env_remove("LARP_SIM_VRAM_MB");
    if let Some(mb) = simulated_mb {
        child.env("LARP_SIM_VRAM_MB", mb);
    }
    let output = child.output().expect("run isolated GPU policy test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{name}: {}\n{stdout}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
    );
}

#[cfg(test)]
mod sim_vram_tests {
    use super::*;

    #[test]
    fn sim_vram_unset_preserves_real_bytes() {
        isolated_gpu_test(concat!(module_path!(), "::sim_vram_unset_preserves_real_bytes"), None, || {
            assert_eq!(simulated_dedicated_vram((96 << 30) + 159), (96 << 30) + 159);
        });
    }

    #[test]
    fn sim_vram_set_uses_exact_mib_in_bytes() {
        isolated_gpu_test(concat!(module_path!(), "::sim_vram_set_uses_exact_mib_in_bytes"), Some("6144"), || {
            assert_eq!(simulated_dedicated_vram(96 << 30), 6144 << 20);
        });
    }
}

#[cfg(test)]
mod share_hardware_tests {
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC};
    use windows::core::{IUnknown, Interface};

    const PART: usize = 1 << 30;
    const BASE: usize = 0x7000_0000_0000;

    fn same_pages(from: usize, to: usize, out: &mut Vec<(usize, [usize; 2])>) -> bool {
        out.extend((from..to).step_by(64 << 10).map(|at| (at, [1, (at - BASE) % PART])));
        true
    }

    fn title_texture(device: &ID3D12Device, address: usize, side: u32) -> IUnknown {
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(side), Height: side, DepthOrArraySize: 1, MipLevels: 1,
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut raw = std::ptr::null();
        assert_eq!(crate::resource::create_at_address(
            device.as_raw().cast_const().cast(), address as u64, (&raw const desc).cast(),
            crate::barriers::LAYOUT_UNDEFINED, std::ptr::null(),
            &crate::resource::PAGEABLE_IIDS[0], &mut raw,
        ), crate::object::S_OK);
        assert!(!raw.is_null());
        // SAFETY: the successful title call handed back an owning interface.
        unsafe { IUnknown::from_raw(raw.cast_mut().cast()) }
    }

    #[test]
    #[ignore = "requires a discrete NVIDIA D3D12 adapter with a DXGI budget above 16 GiB"]
    fn d3d12_alias_pool_shares_by_need_under_12gb_budget() {
        crate::cardmem::isolated_gpu_test(
            concat!(module_path!(), "::d3d12_alias_pool_shares_by_need_under_12gb_budget"), None, || {
                // SAFETY: changes belong to this isolated child, before host setup.
                unsafe { std::env::remove_var("LARP_ALIAS_SHARE") };
                crate::cardmem::ask(Some(12 << 30));
                let host = crate::host::host().expect("real D3D12 host");
                let figures = crate::cardmem::figures().expect("DXGI video-memory info");
                assert!((10 << 30..16 << 30).contains(&figures.budget), "effective budget {}", figures.budget);
                assert_eq!(figures.budget, 12 << 30);
                assert!(host.video_memory().unwrap()[0] > 16 << 30);
                assert!(crate::cardmem::may_share_by_need());

                let many = (figures.budget / 3).div_ceil(512 << 20) as usize;
                let (kind, flags, protect) = crate::regions::POOL;
                let place = || crate::regions::reserved(BASE, (many + 2) * PART, kind, flags, protect, false);
                crate::regions::mapped_pages_from(same_pages);
                place();
                let small = title_texture(&host.device, BASE, 64);
                let copy = crate::resource::host_copy(small.as_raw().cast()).expect("small texture");
                assert!(!copy.pooled() && !crate::cardmem::share_pool());
                let large: Vec<_> = (2..many + 2).map(|i| title_texture(&host.device, BASE + i * PART, 8192)).collect();
                let second = title_texture(&host.device, BASE + PART, 64);
                let second_copy = crate::resource::host_copy(second.as_raw().cast()).expect("second texture");
                assert!(!second_copy.pooled() && !crate::cardmem::share_pool(), "late members preserve first placement");
                drop((small, copy, second, second_copy));

                place();
                let small = title_texture(&host.device, BASE, 64);
                let copy = crate::resource::host_copy(small.as_raw().cast()).expect("shared texture");
                assert!(copy.pooled() && crate::cardmem::share_pool());
                drop((small, copy, large));

                place();
                let small = title_texture(&host.device, BASE, 64);
                let copy = crate::resource::host_copy(small.as_raw().cast()).expect("next shared texture");
                assert!(copy.pooled() && crate::cardmem::share_pool());
            },
        );
    }
}
