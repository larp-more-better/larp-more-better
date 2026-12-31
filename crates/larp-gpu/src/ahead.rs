//! `LARP_MEMORY_AHEAD=1` (opt-in, off by default): pre-creates D3D12MA
//! texture-pool blocks and `ownedslab` reusable copy-slab heaps on a dedicated
//! background worker (`larp-memory-ahead`) ahead of recording-thread demand.
//!
//! Adapted from libang18's VODKA PR #5192 (`dde82e197`, GPL-3.0-or-later) for
//! `larp-more-better`, keeping `directslab` and `texheap`'s empty-block ceiling
//! intact and rechecking pool demand under lock before publishing background
//! heaps.
//!
//! Only runs while valid VRAM budget telemetry reports usage strictly below
//! target (`room()`), so missing/zero telemetry or tight/over-target budgets
//! never trigger speculative allocations while demand allocations stay
//! unaffected.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::SyncSender;

fn parse_enabled(value: Option<&str>) -> bool {
    matches!(
        value.map(str::trim),
        Some(v) if v == "1" || v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("true")
    )
}

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_enabled(std::env::var("LARP_MEMORY_AHEAD").ok().as_deref());
        if on {
            tracing::info!(
                "card memory ahead of use: background heap refill on (LARP_MEMORY_AHEAD=1)"
            );
        }
        on
    })
}

/// Whether the card has room for an optional speculative reserve: requires a
/// non-tight budget (`>= 10 GiB`), valid non-zero budget telemetry, and usage
/// strictly below target.
pub(crate) fn room() -> bool {
    room_for(crate::cardmem::figures_readonly(false))
}

fn room_for(figures: Option<crate::cardmem::Figures>) -> bool {
    figures.is_some_and(|f| f.budget != 0 && !f.tight_budget() && f.used < f.target())
}

/// Heaps made ahead: `[0]` texture pools, `[1]` ownedslab buffer pools.
static MADE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

pub(crate) fn made(kind: usize) {
    MADE[kind].fetch_add(1, Relaxed);
}

/// Nudges the background refill worker after a texture or slab placement.
/// Rate-limited to at most once every 4 ms and strictly non-blocking.
pub(crate) fn nudge() {
    const EVERY_MS: u64 = 4;
    static LAST: AtomicU64 = AtomicU64::new(0);
    if !on() {
        return;
    }
    let now = crate::host::now_ms();
    let last = LAST.load(Relaxed);
    if now.saturating_sub(last) < EVERY_MS
        || LAST.compare_exchange(last, now, Relaxed, Relaxed).is_err()
    {
        return;
    }
    static WORKER: OnceLock<Option<SyncSender<()>>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("larp-memory-ahead".into())
            .spawn(move || {
                let mut said = std::time::Instant::now();
                while rx.recv().is_ok() {
                    crate::texheap::reserve();
                    crate::ownedslab::reserve();
                    if said.elapsed().as_secs() >= 20 {
                        said = std::time::Instant::now();
                        let [textures, buffers] = [0, 1].map(|i| MADE[i].load(Relaxed));
                        if textures != 0 || buffers != 0 {
                            tracing::info!(
                                textures,
                                buffers,
                                "memory made ahead: heaps since the start (LARP_MEMORY_AHEAD=1)"
                            );
                        }
                    }
                }
            })
            .inspect_err(|error| tracing::warn!(%error, "no thread to make card memory ahead"))
            .ok()
            .map(|_| tx)
    });
    if let Some(tx) = worker {
        let _ = tx.try_send(());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enabled_switch_defaults_off_and_honors_opt_in_values() {
        assert!(!parse_enabled(None));
        assert!(!parse_enabled(Some("")));
        assert!(!parse_enabled(Some("0")));
        assert!(!parse_enabled(Some("off")));
        assert!(parse_enabled(Some("1")));
        assert!(parse_enabled(Some(" on ")));
        assert!(parse_enabled(Some("TRUE")));
    }

    #[test]
    fn room_requires_valid_non_tight_budget_telemetry_strictly_below_target() {
        assert!(!room_for(None));
        let mut f = crate::cardmem::Figures { budget: 0, system: 0, used: 0, non_local: [0, 0] };
        assert!(!room_for(Some(f)));
        // Tight-budget (< 10 GiB) cards must not pre-allocate speculative empty heaps.
        f.budget = 8 << 30;
        f.system = 8 << 30;
        f.used = 2 << 30;
        assert!(!room_for(Some(f)));
        f.budget = 12 << 30;
        f.system = 12 << 30;
        f.used = 4 << 30;
        assert!(room_for(Some(f)));
        f.used = f.target();
        assert!(!room_for(Some(f)));
        f.used = f.target() + (64 << 20);
        assert!(!room_for(Some(f)));
    }
}
