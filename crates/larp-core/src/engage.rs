//! Counters that prove an option's path ran. Each thread bumps its own cache-line
//! stripe with a relaxed load and store, so totals are lower bounds that never lock.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Engage {
    LockShardGlobalBinds,
    LockShardFeedWrites,
    SubrenderPrioSyncs,
    SubrenderPrioAdjusted,
    LptPops,
    LptPromoted,
    LptWakesDeferred,
    TtasLockCalls,
    TtasLockSpins,
    TtasMpmcPops,
    TtasFrameheapFast,
    W7RealComputeLists,
    W7RealComputeFallbacks,
    W5AsyncMaskPatched,
    DpcShieldApplied,
    CoresSmtCriticalPlaced,
    CoresSmtBgPlaced,
    TransientSleepYielded,
    BuiltEvicted16,
}

pub const COUNT: usize = 19;

/// Log and JSON keys in [`Engage`] order.
pub const NAMES: [&str; COUNT] = [
    "w5_lock_shard_global_binds",
    "w5_lock_shard_feed_writes",
    "w5_subrender_prio_syncs",
    "w5_subrender_prio_adjusted",
    "w5_lpt_pops",
    "w5_lpt_promoted",
    "w5_lpt_wakes_deferred",
    "w5_ttas_lock_calls",
    "w5_ttas_lock_spins",
    "w5_ttas_mpmc_pops",
    "w5_ttas_frameheap_fast",
    "w7_real_compute_lists",
    "w7_real_compute_fallbacks",
    "w5_async_mask_patched",
    "w10c_dpc_shield_applied",
    "w2_cores_smt_critical_placed",
    "w2_cores_smt_bg_placed",
    "w7_transient_sleep_yielded",
    "w7_built_evicted_16",
];

const STRIPES: usize = 64;

#[repr(align(128))]
struct Stripe([AtomicU64; COUNT]);

static COUNTS: [Stripe; STRIPES] = [const { Stripe([const { AtomicU64::new(0) }; COUNT]) }; STRIPES];
static NEXT_STRIPE: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static MINE: Cell<usize> = const { Cell::new(usize::MAX) };
}

#[inline]
fn stripe() -> &'static Stripe {
    let i = MINE
        .try_with(|mine| match mine.get() {
            i if i < STRIPES => i,
            _ => {
                let i = NEXT_STRIPE.fetch_add(1, Relaxed) % STRIPES;
                mine.set(i);
                i
            }
        })
        .unwrap_or(0);
    &COUNTS[i]
}

/// Counts one engagement on the calling thread's stripe.
#[inline]
pub fn add(counter: Engage) {
    let cell = &stripe().0[counter as usize];
    cell.store(cell.load(Relaxed).wrapping_add(1), Relaxed);
}

/// Every counter summed over all stripes, in [`NAMES`] order.
pub fn snapshot() -> [u64; COUNT] {
    std::array::from_fn(|i| COUNTS.iter().fold(0u64, |sum, s| sum.wrapping_add(s.0[i].load(Relaxed))))
}

/// Logs the non-zero engagement counters cleanly at run exit.
pub fn log_summary() {
    let counts = snapshot();
    let mut parts = Vec::new();
    for (name, count) in NAMES.iter().zip(counts) {
        if count > 0 {
            parts.push(format!("{name}={count}"));
        }
    }
    if parts.is_empty() {
        tracing::info!("engage         none");
    } else {
        tracing::info!("engage         {}", parts.join(" "));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_enum_and_stay_unique() {
        assert_eq!(NAMES.len(), Engage::BuiltEvicted16 as usize + 1);
        let mut sorted = NAMES.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), COUNT);
    }

    #[test]
    fn threads_on_their_own_stripes_add_up_exactly() {
        let before = snapshot();
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for _ in 0..10_000 {
                        add(Engage::LptPromoted);
                    }
                    add(Engage::TtasMpmcPops);
                });
            }
        });
        let after = snapshot();
        assert_eq!(after[Engage::LptPromoted as usize] - before[Engage::LptPromoted as usize], 80_000);
        assert_eq!(after[Engage::TtasMpmcPops as usize] - before[Engage::TtasMpmcPops as usize], 8);
        for (i, (a, b)) in after.iter().zip(before).enumerate() {
            if i != Engage::LptPromoted as usize && i != Engage::TtasMpmcPops as usize {
                assert_eq!(*a, b, "{}", NAMES[i]);
            }
        }
    }
}
