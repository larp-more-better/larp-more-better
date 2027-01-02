// SPDX-License-Identifier: GPL-3.0-or-later
//! Read-only port of diesel/Cobalt's Counted (a47d90d, engine/hidden_lamps.rs).
//! Sample just before ROOMS resets the preceding frame's counters. Presents
//! label the observations; the duration counts calls, as in Cobalt.

use std::sync::{
    Mutex,
    atomic::{
        AtomicBool, AtomicU8, AtomicU32, AtomicU64,
        Ordering::{Acquire, Relaxed, Release},
    },
};

// Loaded sets, visible cells and four separate lamp lists. Only the last four
// measure lamp population. These are unrelated to the 16 shadow updates.
const COUNTS: [usize; 6] = [
    0x898_2224, 0x898_2244, 0x898_228c, 0x8ab_aa94, 0x8b0_8c9c, 0x8b2_fda4,
];
const LIMIT: u32 = 6;
static ACTIVE: AtomicBool = AtomicBool::new(false);
static MISSED: AtomicU64 = AtomicU64::new(0);
static HISTORY: Mutex<Counted> = Mutex::new(Counted {
    baseline: [0; 6],
    first: [0; 6],
    outside: false,
    start: 0,
    dark: 0,
    samples: 0,
    recoveries: 0,
});

#[derive(Default)]
struct Counted {
    baseline: [u32; 6],
    first: [u32; 6],
    outside: bool,
    start: u64,
    dark: u32,
    samples: u64,
    recoveries: u64,
}

fn lamps(counts: [u32; 6]) -> u64 {
    counts[2..].iter().map(|&n| u64::from(n)).sum()
}

impl Counted {
    // Match Cobalt's strict comparisons, including integer rounding and
    // accepting a sustained reduction as the new baseline after six calls.
    fn next(&mut self, now: [u32; 6], outside: bool, present: u64) -> u32 {
        self.samples += 1;
        let before = lamps(self.baseline);
        let current = lamps(now);
        if before >= 40 && current < before / 2 && self.dark < LIMIT {
            if self.dark == 0 {
                self.first = now;
                self.outside = outside;
                self.start = present;
            }
            self.dark += 1;
            return 0;
        }
        let recovered = if current > before / 2 { self.dark } else { 0 };
        self.recoveries += u64::from(recovered != 0);
        self.baseline = now;
        self.dark = 0;
        recovered
    }
}

pub(super) fn install(image: &larp_loader::LoadedImage) {
    // The parent has already checked the image base, extent and build hash.
    if !super::data(image, super::OUTSIDE, 1)
        || !COUNTS.iter().all(|&at| {
            super::data(image, at, 4) && (image.base() + at).is_multiple_of(align_of::<AtomicU32>())
        })
    {
        tracing::warn!("city lamps: counters unavailable");
        return;
    }
    ACTIVE.store(true, Release);
    tracing::info!(minimum = 40, max_frames = LIMIT, "city lamps: monitoring");
}

/// # Safety
/// Called at the checked ROOMS site on the same live image passed to install.
pub(super) unsafe fn observe(base: usize) {
    if !ACTIVE.load(Acquire) {
        return;
    }
    let Ok(mut h) = HISTORY.try_lock() else {
        MISSED.fetch_add(1, Relaxed);
        return;
    };
    // SAFETY: startup checked all six aligned words and the outdoor flag.
    // The original job has not yet reset this frame's counts.
    let now = COUNTS.map(|at| unsafe { &*((base + at) as *const AtomicU32) }.load(Relaxed));
    let outside = unsafe { &*((base + super::OUTSIDE) as *const AtomicU8) }.load(Relaxed) != 0;
    let present = larp_gpu::qa_remote::present_seq();
    let before = h.baseline;
    let frames = h.next(now, outside, present);
    if h.samples.is_power_of_two() {
        tracing::info!(samples = h.samples, last_present = present, counters = ?now, lamps = lamps(now), outside, "city lamps: counts");
    }
    if frames > 0 {
        tracing::info!(
            count = h.recoveries, first_present = h.start, last_present = present, frames,
            before = ?before, first = ?h.first, after = ?now, outside = h.outside,
            "city lamps: recovered"
        );
    }
}

pub(super) fn report() {
    if ACTIVE.load(Acquire) {
        let h = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
        tracing::info!(
            samples = h.samples, missed = MISSED.load(Relaxed), recovered = h.recoveries,
            pending = h.dark, baseline = ?h.baseline, "city lamps: summary"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_to_six_missing_samples_report_first_counts_once() {
        for frames in 1..=LIMIT {
            let mut h = Counted::default();
            let full = [1, 2, 10, 10, 10, 10];
            assert_eq!(h.next(full, true, 10), 0);
            for i in 0..frames {
                assert_eq!(h.next([90, 90, i, 0, 0, 0], i != 0, 11 + u64::from(i)), 0);
            }
            assert_eq!(h.next(full, true, 18), frames);
            assert_eq!(h.first, [90, 90, 0, 0, 0, 0]);
            assert_eq!(h.start, 11);
            assert!(!h.outside);
            assert_eq!(h.next(full, true, 19), 0);
            assert_eq!(h.recoveries, 1);
        }
    }

    #[test]
    fn long_loss_resets_the_baseline() {
        let mut h = Counted::default();
        h.next([80; 6], true, 1);
        for i in 2..=8 {
            assert_eq!(h.next([0; 6], false, i), 0);
        }
        assert_eq!(h.dark, 0);
        assert_eq!(h.baseline, [0; 6]);
        assert_eq!(h.next([80; 6], true, 9), 0);
    }

    #[test]
    fn strict_integer_thresholds_and_only_four_lists() {
        let mut h = Counted::default();
        let sample = |n| [999, 999, 0, 0, 0, n];
        for n in [39, 0, 41, 20, 41, 19, 20] {
            assert_eq!(h.next(sample(n), true, 12), 0);
        }
        assert_eq!(h.dark, 0);
        assert_eq!(h.recoveries, 0);
        assert_eq!(lamps([u32::MAX; 6]), 4 * u64::from(u32::MAX));
    }
}
