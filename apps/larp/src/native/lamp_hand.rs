// SPDX-License-Identifier: GPL-3.0-or-later
//! Port of diesel/Cobalt's bounded wait for city lights to finish recording.
//! https://git.gtahub.st/diesel/cobalt, a47d90d, crates/hustler-pc/src/engine/lamp_hand.rs
//! The engine still builds and submits all lists itself.

use super::{BASE, Site, code, data, enable};
use std::sync::atomic::{
    AtomicBool, AtomicU32, AtomicU64,
    Ordering::{AcqRel, Acquire, Relaxed, Release},
};
use std::time::{Duration, Instant};

const WANTED: usize = 0x82c660;
const HAND: usize = 0x35cded0;
const RESET: usize = 0xb68f20;
const LAST: usize = 0x35d1840;
const JOB: usize = 0x35d16c0;
const WRITTEN: usize = 0x8d33820;
const LISTS: [usize; 2] = [0x898228c, 0x8abaa94];
const LIMIT: Duration = Duration::from_millis(4);

static ACTIVE: AtomicBool = AtomicBool::new(false);
static BUSY: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicU64 = AtomicU64::new(0);
static FINISHED: AtomicU64 = AtomicU64::new(0);
static EXPECT_JOB: AtomicBool = AtomicBool::new(true);
static WAS_WANTED: AtomicBool = AtomicBool::new(false);
static BEFORE: AtomicU32 = AtomicU32::new(0);
static FOUND: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

static HANDS: AtomicU64 = AtomicU64::new(0);
static LASTS: AtomicU64 = AtomicU64::new(0);
static QUERIES: AtomicU64 = AtomicU64::new(0);
static WAITS: AtomicU64 = AtomicU64::new(0);
static WAIT_US: AtomicU64 = AtomicU64::new(0);
static JOB_TIMEOUTS: AtomicU64 = AtomicU64::new(0);
static LOCK_TIMEOUTS: AtomicU64 = AtomicU64::new(0);
static MISSING: AtomicU64 = AtomicU64::new(0);

/// # Safety
/// Caller must supply a validated aligned game counter, updated as one word.
unsafe fn number(at: usize) -> u32 {
    unsafe { &*((BASE.load(Acquire) + at) as *const AtomicU32) }.load(Relaxed)
}

fn written() -> u32 {
    // SAFETY: installation checks the contiguous span of 16 counters.
    (0..16).fold(0u32, |sum, i| {
        sum.saturating_add(unsafe { number(WRITTEN + 4 * i) })
    })
}

fn wait(mut ready: impl FnMut() -> bool) -> bool {
    if ready() {
        return true;
    }
    let start = Instant::now();
    while start.elapsed() < LIMIT {
        std::thread::yield_now();
        if ready() {
            return true;
        }
    }
    false
}

fn complete() -> bool {
    FINISHED.load(Acquire) == STARTED.load(Acquire)
}

/// # Safety
/// Forward the call only to its original, checked, no-argument function.
unsafe fn original(at: usize) {
    unsafe { std::mem::transmute::<usize, unsafe extern "system" fn()>(BASE.load(Acquire) + at)() }
}

/// The reset and submission cannot overlap under normal conditions. On
/// timeout the original call proceeds, leaving ownership with the other job.
unsafe fn exclusive(at: usize) {
    if !ACTIVE.load(Acquire) {
        return unsafe { original(at) };
    }
    let acquired = wait(|| BUSY.compare_exchange(false, true, AcqRel, Relaxed).is_ok());
    if !acquired {
        LOCK_TIMEOUTS.fetch_add(1, Relaxed);
    }
    unsafe { original(at) };
    if at == RESET {
        STARTED.fetch_add(1, Release);
    } else {
        HANDS.fetch_add(1, Relaxed);
    }
    if acquired {
        BUSY.store(false, Release);
    }
}

unsafe extern "system" fn reset() {
    unsafe { exclusive(RESET) }
}

unsafe extern "system" fn hand() {
    unsafe { exclusive(HAND) }
}

unsafe extern "system" fn job() {
    if ACTIVE.load(Acquire) {
        for (found, at) in FOUND.iter().zip(LISTS) {
            // SAFETY: both aligned list counters are checked at startup.
            found.store(unsafe { number(at) }, Relaxed);
        }
    }
    unsafe { original(JOB) }
}

unsafe extern "system" fn last() {
    unsafe { original(LAST) };
    if ACTIVE.load(Acquire) {
        LASTS.fetch_add(1, Relaxed);
        FINISHED.store(STARTED.load(Acquire), Release);
        EXPECT_JOB.store(true, Release);
    }
}

fn missing(now: u32, before: u32) -> bool {
    before >= 40 && now < before / 8
}

unsafe extern "system" fn wanted() -> u8 {
    // SAFETY: this is the original query, returning its boolean in AL.
    let original = unsafe {
        std::mem::transmute::<usize, unsafe extern "system" fn() -> u8>(BASE.load(Acquire) + WANTED)
    };
    let answer = unsafe { original() };
    if !ACTIVE.load(Acquire) {
        return answer;
    }
    QUERIES.fetch_add(1, Relaxed);
    let was_wanted = WAS_WANTED.swap(answer != 0, Relaxed);
    let before = BEFORE.load(Relaxed);
    let first = written();
    let mut waited_us = 0;
    let mut waited = false;
    if answer != 0 && !complete() && before >= 40 && EXPECT_JOB.load(Acquire) {
        let start = Instant::now();
        waited = true;
        if !wait(complete) {
            // Suspend further waits until the producer is observed again.
            EXPECT_JOB.store(false, Release);
            JOB_TIMEOUTS.fetch_add(1, Relaxed);
        }
        waited_us = start.elapsed().as_micros() as u64;
        WAIT_US.fetch_add(waited_us, Relaxed);
        WAITS.fetch_add(1, Relaxed);
    }
    let now = written();
    if answer != 0 {
        BEFORE.store(now, Relaxed);
    }
    let disappeared = if answer == 0 {
        was_wanted && before >= 40
    } else {
        missing(now, before)
    };
    if disappeared {
        MISSING.fetch_add(1, Relaxed);
    }
    if disappeared || waited || (answer != 0 && missing(first, before)) {
        static EVENTS: AtomicU64 = AtomicU64::new(0);
        let count = EVENTS.fetch_add(1, Relaxed).wrapping_add(1);
        if count <= 12 || count.is_power_of_two() {
            let found = FOUND.each_ref().map(|n| n.load(Relaxed));
            tracing::info!(
                count,
                before,
                first,
                now,
                answer,
                waited_us,
                disappeared,
                ?found,
                last_present = larp_gpu::qa_remote::present_seq(),
                "lamp hand: light list"
            );
        }
    }
    answer
}

pub(super) fn report() {
    if ACTIVE.load(Acquire) {
        tracing::info!(
            resets = STARTED.load(Relaxed),
            completions = LASTS.load(Relaxed),
            submissions = HANDS.load(Relaxed),
            queries = QUERIES.load(Relaxed),
            waits = WAITS.load(Relaxed),
            wait_us = WAIT_US.load(Relaxed),
            job_timeouts = JOB_TIMEOUTS.load(Relaxed),
            lock_timeouts = LOCK_TIMEOUTS.load(Relaxed),
            missing = MISSING.load(Relaxed),
            "lamp hand: summary"
        );
    }
}

/// # Safety
/// Called only after checking the title hash, before the first title thread.
pub(super) unsafe fn install(image: &larp_loader::LoadedImage) {
    let sites = [
        Site(0x15b675c, HAND, hand as *const () as usize),
        Site(0xb68f14, RESET, reset as *const () as usize),
        Site(0x3d96574, JOB, job as *const () as usize),
        Site(0x3d96694, LAST, last as *const () as usize),
        Site(0x35cdedb, WANTED, wanted as *const () as usize),
    ];
    let valid = data(image, WRITTEN, 16 * 4)
        && LISTS.into_iter().all(|n| data(image, n, 4))
        && image.base().is_multiple_of(4)
        && code(
            image,
            WANTED,
            [0x48, 0x83, 0xec, 0x28, 0x8b, 0x05, 0xc2, 0xc4],
        )
        && code(
            image,
            HAND,
            [0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xec, 0xe8],
        )
        && code(
            image,
            RESET,
            [0x48, 0x83, 0xec, 0x28, 0xc5, 0xf8, 0x57, 0xc0],
        )
        && code(
            image,
            LAST,
            [0xc5, 0xfe, 0x6f, 0x05, 0xd8, 0x1f, 0x76, 0x05],
        )
        && code(image, JOB, [0x48, 0x83, 0xec, 0x48, 0x8b, 0x15, 0xca, 0x93]);
    // SAFETY: the four work functions and the gate retain their calling conventions.
    if unsafe { enable(image, "lamphand", valid, &sites, &ACTIVE) } {
        tracing::info!(limit_us = LIMIT.as_micros() as u64, "lamp hand: installed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_only_severe_drops_in_previously_populated_lists() {
        assert!(!missing(0, 39));
        assert!(missing(4, 40));
        assert!(!missing(5, 40));
        assert!(missing(9, 80));
        assert!(!missing(10, 80));
    }
}
