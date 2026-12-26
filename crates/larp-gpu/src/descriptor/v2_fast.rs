#![deny(unsafe_code)]

use std::sync::{
    Mutex, OnceLock,
    atomic::{
        AtomicU8, AtomicU32, AtomicU64,
        Ordering::{Acquire, Relaxed, Release, SeqCst},
        fence,
    },
};

static ENV_STATE: AtomicU8 = AtomicU8::new(0);

#[inline(always)]
pub(crate) fn env_enabled() -> bool {
    match ENV_STATE.load(Relaxed) {
        1 => false,
        2 => true,
        _ => init_env_enabled(),
    }
}

#[cold]
#[inline(never)]
fn init_env_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    let enabled = *ENABLED.get_or_init(|| {
        let enabled = !std::env::var("LARP_V2_DESC_FAST").is_ok_and(|value| {
            let value = value.trim();
            ["0", "false", "off", "no"].iter().any(|off| value.eq_ignore_ascii_case(off))
        });
        tracing::info!(enabled, "descriptors: v2 fast descriptor copy path (LARP_V2_DESC_FAST)");
        enabled
    });
    ENV_STATE.store(if enabled { 2 } else { 1 }, Relaxed);
    enabled
}

#[inline(always)]
pub(crate) fn enabled() -> bool {
    #[cfg(test)]
    match TEST_DESC_FAST_OVERRIDE.load(Relaxed) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    env_enabled()
}

#[cfg(test)]
pub(crate) static TEST_DESC_FAST_OVERRIDE: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(0);

#[cfg(test)]
pub(crate) struct DescFastOverride {
    previous: u8,
    _guard: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl DescFastOverride {
    pub(crate) fn new(enabled: bool) -> Self {
        Self::set(if enabled { 2 } else { 1 })
    }

    pub(crate) fn use_env() -> Self {
        Self::set(0)
    }

    fn set(mode: u8) -> Self {
        static LOCK: Mutex<()> = Mutex::new(());
        let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = TEST_DESC_FAST_OVERRIDE.swap(mode, Relaxed);
        Self { previous, _guard: guard }
    }
}

#[cfg(test)]
impl Drop for DescFastOverride {
    fn drop(&mut self) {
        TEST_DESC_FAST_OVERRIDE.store(self.previous, Relaxed);
    }
}

#[repr(align(64))]
struct CachePaddedCursor(AtomicU32);

/// How many words from its cursor a single slot is found when the cursor follows it there.
const FAR_WORDS: usize = 16;

/// Each claimed bit belongs to its allocator until that owner gives it back.
/// Bits acquired during a multiword claim stay private until the claim succeeds.
pub(crate) struct AtomicSlotPool {
    total: u32,
    bits: Box<[AtomicU64]>,
    kept_mask: Box<[AtomicU64]>,
    cursor: CachePaddedCursor,
    run_cursor: CachePaddedCursor,
    /// Where [`Self::alloc_table`] looks first: the word its last table began in.
    table_cursor: CachePaddedCursor,
    free: AtomicU32,
}

fn low_bits(len: u32) -> u64 {
    if len == 64 { u64::MAX } else { (1 << len) - 1 }
}

/// The mask of a nonempty interval within word `w`.
fn word_mask(w: usize, start: u32, end: u32) -> u64 {
    let base = w as u32 * 64;
    let first = start.saturating_sub(base);
    let last = (end - base).min(64);
    low_bits(last) & !low_bits(first)
}

impl AtomicSlotPool {
    pub(crate) fn new(total: u32) -> Self {
        let words = total.div_ceil(64) as usize;
        let padding = if total.is_multiple_of(64) { 0 } else { !low_bits(total % 64) };
        Self {
            total,
            bits: (0..words)
                .map(|w| AtomicU64::new(if w + 1 == words { padding } else { 0 }))
                .collect(),
            kept_mask: (0..words).map(|_| AtomicU64::new(0)).collect(),
            cursor: CachePaddedCursor(AtomicU32::new(0)),
            run_cursor: CachePaddedCursor(AtomicU32::new(0)),
            table_cursor: CachePaddedCursor(AtomicU32::new(0)),
            free: AtomicU32::new(total),
        }
    }

    /// Includes in-flight allocations and releases until their accounting is
    /// complete. Callers use the bitmap itself to decide slot ownership.
    pub(crate) fn free(&self) -> u32 {
        let free = self.free.load(Relaxed);
        // A taker can debit a slot before its releaser credits it.
        if free <= self.total { free } else { 0 }
    }

    pub(crate) fn alloc(&self, n: u32) -> Option<u32> {
        if n == 0 || n > self.total {
            return None;
        }
        let words = self.bits.len();
        let cursor = self.cursor.0.load(Relaxed) as usize % words;
        for offset in 0..words {
            let w = (cursor + offset) % words;
            let word = &self.bits[w];
            let mut bits = word.load(Relaxed);
            match n {
                1 => {
                    while bits != u64::MAX {
                        let bit = (!bits).trailing_zeros();
                        let mask = 1 << bit;
                        let prev = word.fetch_or(mask, Acquire);
                        bits = prev | mask;
                        if prev & mask == 0 {
                            self.claimed(n, w, bits == u64::MAX);
                            return Some(w as u32 * 64 + bit);
                        }
                    }
                }
                64 => {
                    if bits == 0 && word.compare_exchange(0, u64::MAX, Acquire, Relaxed).is_ok() {
                        self.claimed(n, w, true);
                        return Some(w as u32 * 64);
                    }
                }
                _ => break,
            }
        }
        if n == 1 {
            return None;
        }

        let hint = self.run_cursor.0.load(Relaxed);
        self.claim_run(hint, n).or_else(|| (hint != 0).then(|| self.claim_run(0, n)).flatten())
    }

    fn claim_run(&self, mut from: u32, n: u32) -> Option<u32> {
        while let Some(start) = self.find_run(from, n) {
            if self.take_run(start, n) {
                self.free.fetch_sub(n, Relaxed);
                self.run_cursor.0.store((start + n) % self.total, Relaxed);
                return Some(start);
            }
            from = start + 1;
        }
        None
    }

    /// Takes `n` slots from `start` on, or none of them. Another thread's change to other slots of a word
    /// does not count as a refusal.
    fn take_run(&self, start: u32, n: u32) -> bool {
        let end = start + n;
        let first = (start / 64) as usize;
        for w in first..=((end - 1) / 64) as usize {
            let mask = word_mask(w, start, end);
            let mut old = self.bits[w].load(Relaxed);
            loop {
                if old & mask != 0 {
                    if w > first {
                        self.untake_run(start, w as u32 * 64 - start);
                    }
                    return false;
                }
                match self.bits[w].compare_exchange_weak(old, old | mask, Acquire, Relaxed) {
                    Ok(_) => break,
                    Err(now) => old = now,
                }
            }
        }
        true
    }

    /// Undoes [`Self::take_run`]: nothing was made at the slots yet.
    fn untake_run(&self, start: u32, n: u32) {
        let end = start + n;
        for w in (start / 64) as usize..=((end - 1) / 64) as usize {
            self.bits[w].fetch_and(!word_mask(w, start, end), Release);
        }
    }

    /// The slots of a table that uses its first `low` slots and `high` more from `gap` past the first on
    /// (`low` <= `gap`; no second run with `high` 0; runs of at most 64): the first's index. What lies between
    /// the two runs is not taken, so other tables' runs go there: a table of 4 and 4 slots 32 apart costs 8
    /// slots, not the 36 of one run. Each run is given back on its own ([`Self::release_with`]).
    pub(crate) fn alloc_table(&self, low: u32, gap: u32, high: u32) -> Option<u32> {
        let whole = if high == 0 { low } else { gap.saturating_add(high) };
        if low == 0 || low > 64 || high > 64 || (high != 0 && low > gap) || whole > self.total {
            return None;
        }
        let words = self.bits.len();
        let cursor = self.table_cursor.0.load(Relaxed) as usize % words;
        for offset in 0..words {
            let w = (cursor + offset) % words;
            let mut starts = self.table_starts(w, low, gap, high);
            while starts != 0 {
                let at = w as u32 * 64 + starts.trailing_zeros();
                if self.take_run(at, low) {
                    if high == 0 || self.take_run(at + gap, high) {
                        self.free.fetch_sub(low + high, Relaxed);
                        if offset != 0 {
                            self.table_cursor.0.store(w as u32, Relaxed);
                        }
                        return Some(at);
                    }
                    self.untake_run(at, low);
                }
                // Another thread took some of them: what is free now, past this start.
                starts &= starts - 1;
                starts &= self.table_starts(w, low, gap, high);
            }
        }
        None
    }

    /// The bits of word `w` at which `n` (1 to 64) free slots begin; the run may end in the next word.
    fn run_starts(&self, w: usize, n: u32) -> u64 {
        let word = |w: usize| self.bits.get(w).map_or(u64::MAX, |bits| bits.load(Relaxed));
        let mut free = !(u128::from(word(w)) | (u128::from(word(w + 1)) << 64));
        // A bit stands for `len` free slots from it on; what is shifted in past the two words is not free.
        let mut len = 1;
        while len < n && free != 0 {
            let step = len.min(n - len);
            free &= free >> step;
            len += step;
        }
        free as u64
    }

    /// The bits of word `w` at which a table of [`Self::alloc_table`] finds both its runs free.
    fn table_starts(&self, w: usize, low: u32, gap: u32, high: u32) -> u64 {
        let first = self.run_starts(w, low);
        if first == 0 || high == 0 {
            return first;
        }
        let (skip, shift) = (w + (gap / 64) as usize, gap % 64);
        let mut second = self.run_starts(skip, high) >> shift;
        if shift != 0 {
            second |= self.run_starts(skip + 1, high) << (64 - shift);
        }
        first & second
    }

    fn claimed(&self, n: u32, word: usize, full: bool) {
        self.free.fetch_sub(n, Relaxed);
        if full {
            self.cursor.0.store(((word + 1) % self.bits.len()) as u32, Relaxed);
        } else if word.abs_diff(self.cursor.0.load(Relaxed) as usize) >= FAR_WORDS {
            // The words between are full of tables: the next one looks here first.
            self.cursor.0.store(word as u32, Relaxed);
        }
    }

    fn find_run(&self, mut at: u32, n: u32) -> Option<u32> {
        let mut len = 0;
        while at < self.total {
            let offset = at % 64;
            let bits = self.bits[(at / 64) as usize].load(Relaxed) >> offset;
            if bits & 1 != 0 {
                at += bits.trailing_ones().min(self.total - at);
                len = 0;
            } else {
                let clear = bits.trailing_zeros().min(64 - offset);
                let start = at - len;
                len += clear;
                if len >= n {
                    return Some(start);
                }
                at += clear;
            }
        }
        None
    }

    pub(crate) fn mark_kept(&self, rel_slot: u32) {
        if rel_slot < self.total {
            self.kept_mask[(rel_slot / 64) as usize].fetch_or(1 << (rel_slot % 64), Release);
        }
    }

    pub(crate) fn clear_kept(&self, rel_slot: u32) {
        if rel_slot < self.total {
            self.kept_mask[(rel_slot / 64) as usize].fetch_and(!(1 << (rel_slot % 64)), Release);
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn is_kept(&self, rel_slot: u32) -> bool {
        rel_slot < self.total
            && self.kept_mask[(rel_slot / 64) as usize].load(Acquire) & (1 << (rel_slot % 64)) != 0
    }

    /// Gives back slots from an owned allocation. The callback runs before
    /// the slot can be claimed again, so it can take the old resource safely.
    pub(crate) fn release_with(&self, at: u32, n: u32, mut on_taken_kept: impl FnMut(u32)) -> u32 {
        let end = at.saturating_add(n).min(self.total);
        if at >= end {
            return 0;
        }
        let first = (at / 64) as usize;
        let mut freed = 0;
        for w in first..=((end - 1) / 64) as usize {
            let taken = self.bits[w].load(Acquire) & word_mask(w, at, end);
            if taken == 0 {
                continue;
            }
            let kept = self.kept_mask[w].load(Acquire) & taken;
            let mut pending = kept;
            while pending != 0 {
                let bit = pending.trailing_zeros();
                on_taken_kept(w as u32 * 64 + bit);
                pending &= pending - 1;
            }
            if kept != 0 {
                self.kept_mask[w].fetch_and(!kept, Release);
            }
            let prev = self.bits[w].fetch_and(!taken, Release);
            freed += (prev & taken).count_ones();
        }
        if freed != 0 && self.free.fetch_add(freed, Relaxed) == 0 {
            self.cursor.0.store(first as u32, Relaxed);
        }
        freed
    }
}

const CHANGE_RING_CAP: usize = 4096;

#[derive(Default)]
struct ChangeSlot {
    seq_before: AtomicU64,
    start: AtomicU64,
    end: AtomicU64,
    seq_after: AtomicU64,
}

pub(crate) struct AtomicChangeRing {
    slots: Box<[ChangeSlot]>,
    mask: usize,
    write_lock: Mutex<()>,
    head_seq: AtomicU64,
}

impl AtomicChangeRing {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn new() -> Self {
        Self::with_capacity(CHANGE_RING_CAP)
    }

    pub(crate) fn with_capacity(min_cap: usize) -> Self {
        let cap = min_cap.max(CHANGE_RING_CAP).next_power_of_two();
        Self {
            slots: (0..cap).map(|_| ChangeSlot::default()).collect(),
            mask: cap - 1,
            write_lock: Mutex::new(()),
            head_seq: AtomicU64::new(0),
        }
    }

    pub(crate) fn push(&self, start: u64, end: u64) -> u64 {
        self.publish(start, end, None)
    }

    /// Publishes the legacy sequence under the same writer lock as the head.
    pub(crate) fn push_with_seq(&self, start: u64, end: u64, published: &AtomicU64) {
        self.publish(start, end, Some(published));
    }

    fn publish(&self, start: u64, end: u64, published: Option<&AtomicU64>) -> u64 {
        let _writer = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let seq = self.head_seq.load(Relaxed) + 1;
        let slot = &self.slots[seq as usize & self.mask];
        slot.seq_before.store(seq, Relaxed);
        fence(Release);
        slot.start.store(start, Relaxed);
        slot.end.store(end, Relaxed);
        slot.seq_after.store(seq, Release);
        self.head_seq.store(seq, SeqCst);
        if let Some(published) = published {
            published.store(seq, SeqCst);
        }
        seq
    }

    pub(crate) fn seq(&self) -> u64 {
        self.head_seq.load(SeqCst)
    }

    fn read(&self, seq: u64) -> Option<(u64, u64)> {
        let slot = &self.slots[seq as usize & self.mask];
        if slot.seq_after.load(Acquire) != seq {
            return None;
        }
        let start = slot.start.load(Relaxed);
        let end = slot.end.load(Relaxed);
        // If either payload load saw a newer write, these fences synchronize
        // through that atomic and make the newer seq_before visible here.
        fence(Acquire);
        (slot.seq_before.load(Relaxed) == seq).then_some((start, end))
    }

    pub(crate) fn met_since(&self, stamp: u64, range: (u64, u64)) -> bool {
        let head = self.head_seq.load(Acquire);
        if head <= stamp {
            return false;
        }
        let cap = self.slots.len() as u64;
        head - stamp >= cap
            || (stamp + 1..=head).rev().any(|seq| {
                self.read(seq).is_none_or(|(start, end)| start < range.1 && range.0 < end)
            })
    }

    pub(crate) fn changes_in(&self, after: u64, upto: u64) -> Option<Vec<(u64, u64)>> {
        if upto <= after {
            return Some(Vec::new());
        }
        let cap = self.slots.len() as u64;
        if upto - after >= cap || upto > self.head_seq.load(Acquire) {
            return None;
        }
        (after + 1..=upto).rev().map(|seq| self.read(seq)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Barrier, atomic::{AtomicBool, Ordering::AcqRel}};

    #[test]
    fn atomic_slot_pool_packs_runs_that_do_not_divide_a_word() {
        let total = (1 << 17) - 256;
        for n in 2..=80 {
            let pool = AtomicSlotPool::new(total);
            let runs: Vec<_> = std::iter::from_fn(|| pool.alloc(n)).collect();
            assert_eq!(runs.len() as u32, total / n, "runs of {n}");
            for at in runs {
                assert_eq!(pool.release_with(at, n, |_| {}), n);
            }
            assert_eq!(pool.free(), total);
        }
    }

    #[test]
    fn atomic_slot_pool_places_a_long_run_beside_shorter_ones() {
        let pool = AtomicSlotPool::new((1 << 17) - 256);
        for _ in 0..2044 {
            assert!(pool.alloc(34).is_some());
        }
        assert!(pool.alloc(60).is_some());
    }

    #[test]
    fn atomic_slot_pool_finds_a_run_across_the_run_cursor() {
        let pool = AtomicSlotPool::new(256);
        let runs: Vec<_> = (0..7).map(|_| pool.alloc(34).unwrap()).collect();
        assert_eq!(pool.alloc(34), None);
        pool.release_with(runs[2], 34, |_| {});
        pool.release_with(runs[3], 34, |_| {});
        assert_eq!(pool.alloc(60), Some(runs[2]));
    }

    #[test]
    fn atomic_slot_pool_8thread_no_duplicates_and_exact_reclaim() {
        let total = 2048 + 13;
        let pool = AtomicSlotPool::new(total);
        let live: Vec<_> = (0..total).map(|_| AtomicBool::new(false)).collect();
        let barrier = Barrier::new(8);
        std::thread::scope(|scope| {
            for worker in 0..8 {
                let (pool, live, barrier) = (&pool, &live, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    for turn in 0..512 {
                        let n = [1, 16, 34, 47, 60, 64, 80, 128][(turn + worker) % 8];
                        let at = (0..1000).find_map(|_| {
                            let found = pool.alloc(n);
                            if found.is_none() {
                                std::thread::yield_now();
                            }
                            found
                        }).expect("room for all eight owners");
                        assert!(at + n <= total);
                        let mark = |slot: u32| (slot as usize + worker + turn).is_multiple_of(3);
                        for slot in at..at + n {
                            assert!(!live[slot as usize].swap(true, AcqRel), "overlap at {slot}");
                            assert!(!pool.is_kept(slot));
                            if mark(slot) {
                                pool.mark_kept(slot);
                            }
                        }

                        let mut next = (at..at + n).filter(|&slot| mark(slot));
                        for slot in at..at + n {
                            assert!(live[slot as usize].swap(false, AcqRel));
                        }
                        let freed = pool.release_with(at, n, |slot| {
                            assert_eq!(next.next(), Some(slot));
                            assert!(pool.is_kept(slot));
                            assert_ne!(pool.bits[(slot / 64) as usize].load(Acquire) & (1 << (slot % 64)), 0);
                        });
                        assert_eq!(freed, n);
                        assert_eq!(next.next(), None);
                    }
                });
            }
        });
        assert!(live.iter().all(|slot| !slot.load(Relaxed)));
        assert_eq!(pool.free(), total);
        assert_eq!(pool.alloc(total), Some(0));
        assert_eq!(pool.alloc(1), None);
        assert_eq!(pool.release_with(0, u32::MAX, |_| panic!("stale kept bit")), total);
        assert_eq!(pool.release_with(0, total, |_| panic!("already free")), 0);
        assert_eq!(pool.free(), total);

        let short = AtomicSlotPool::new(70);
        assert_eq!(short.alloc(1), Some(0));
        assert_eq!(short.alloc(64), Some(1), "64 slots across the word boundary");
        assert_eq!(short.alloc(16), None, "the last word is padded");
        short.mark_kept(2);
        short.clear_kept(2);
        assert_eq!(short.release_with(1, 64, |_| panic!("cleared kept bit")), 64);
    }

    #[test]
    fn atomic_slot_pool_multiword_alloc_retries_unrelated_word_changes() {
        struct StopOnDrop<'a>(&'a AtomicBool);
        impl Drop for StopOnDrop<'_> {
            fn drop(&mut self) {
                self.0.store(true, Relaxed);
            }
        }

        let pool = AtomicSlotPool::new(128);
        assert_eq!(pool.alloc(128), Some(0));
        // Leave one 34-slot run spanning words 0 and 1 ([50..84]).
        assert_eq!(pool.release_with(50, 34, |_| {}), 34);
        let stop = AtomicBool::new(false);
        let barrier = Barrier::new(5);
        std::thread::scope(|scope| {
            for (word, bit) in [(0usize, 0u32), (0, 1), (1, 62), (1, 63)] {
                let (pool, stop, barrier) = (&pool, &stop, &barrier);
                let mask = 1u64 << bit;
                scope.spawn(move || {
                    barrier.wait();
                    while !stop.load(Relaxed) {
                        pool.bits[word].fetch_xor(mask, Relaxed);
                    }
                });
            }
            let _stop_guard = StopOnDrop(&stop);
            barrier.wait();
            for _ in 0..50_000 {
                let at = pool.alloc(34).expect("unrelated word churn must not skip a free run");
                assert_eq!(at, 50);
                assert_eq!(pool.release_with(at, 34, |_| {}), 34);
            }
        });
    }

    #[test]
    fn tables_of_two_runs_lie_inside_each_other_and_leave_no_slot_unused() {
        let pool = AtomicSlotPool::new(4096);
        // 4 and 4 slots 32 apart: eight such tables share 64 slots.
        let tables: Vec<u32> = (0..512).map(|_| pool.alloc_table(4, 32, 4).expect("room")).collect();
        let mut owner = vec![None; 4096];
        for (i, &at) in tables.iter().enumerate() {
            for slot in (at..at + 4).chain(at + 32..at + 36) {
                assert_eq!(owner[slot as usize].replace(i), None, "slot {slot} of two tables");
            }
        }
        assert_eq!(pool.free(), 0, "512 tables of 8 slots fill 4096");
        assert_eq!(pool.alloc_table(4, 32, 4), None);
        assert_eq!(pool.alloc(1), None);
        for &at in &tables {
            assert_eq!(pool.release_with(at, 4, |_| {}), 4);
            assert_eq!(pool.release_with(at + 32, 4, |_| {}), 4, "the second run is still its table's own");
        }
        assert_eq!(pool.free(), 4096);

        // The runs of the graphics programs' tables: 64 slots, then 16 past them, across words.
        assert_eq!(pool.alloc(5), Some(0));
        let first = pool.alloc_table(64, 64, 16).expect("room");
        assert_eq!(first, 5);
        assert_eq!(pool.alloc_table(40, 64, 0), Some(85), "right behind it, across the end of a word");
        assert_eq!(pool.release_with(0, 4096, |_| {}), 5 + 80 + 40);

        // Where only the way between two runs is taken, the table still fits around it.
        let tight = AtomicSlotPool::new(48);
        assert_eq!(tight.alloc_table(32, 32, 16), Some(0));
        assert_eq!(tight.release_with(0, 4, |_| {}), 4);
        assert_eq!(tight.release_with(32, 2, |_| {}), 2);
        assert_eq!(tight.alloc_table(3, 32, 2), Some(0));
        assert_eq!(tight.alloc_table(1, 32, 1), None, "nothing past the end is handed out");
        assert_eq!(tight.alloc_table(1, 32, 0), Some(3));
    }

    #[test]
    fn eight_threads_never_share_a_slot_of_their_tables() {
        let total = 2048 + 13;
        let pool = AtomicSlotPool::new(total);
        let live: Vec<_> = (0..total).map(|_| AtomicBool::new(false)).collect();
        let barrier = Barrier::new(8);
        std::thread::scope(|scope| {
            for worker in 0..8u32 {
                let (pool, live, barrier) = (&pool, &live, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    for turn in 0..2048u32 {
                        let (low, gap, high) =
                            [(4, 32, 4), (32, 32, 16), (6, 32, 1), (64, 64, 16), (48, 64, 0), (16, 16, 0)][((turn + worker) % 6) as usize];
                        let at = (0..1000)
                            .find_map(|_| {
                                let found = if gap == 16 { pool.alloc(low) } else { pool.alloc_table(low, gap, high) };
                                if found.is_none() {
                                    std::thread::yield_now();
                                }
                                found
                            })
                            .expect("room for all eight owners");
                        let slots = || (at..at + low).chain(at + gap..at + gap + high);
                        assert!(slots().all(|slot| slot < total));
                        for slot in slots() {
                            assert!(!live[slot as usize].swap(true, AcqRel), "overlap at {slot}");
                        }
                        for slot in slots() {
                            assert!(live[slot as usize].swap(false, AcqRel));
                        }
                        assert_eq!(pool.release_with(at, low, |_| {}), low);
                        if high != 0 {
                            assert_eq!(pool.release_with(at + gap, high, |_| {}), high);
                        }
                    }
                });
            }
        });
        assert_eq!(pool.free(), total);
    }

    #[test]
    fn atomic_change_ring_8thread_no_missed_overlap_and_wrap_conservative() {
        let ring = AtomicChangeRing::new();
        let stamp = ring.seq();
        assert!(!ring.met_since(stamp, (0, 8)));
        assert_eq!(ring.push(0, 8), stamp + 1);
        assert_eq!(ring.push(16, 24), stamp + 2);
        assert!(!ring.met_since(stamp, (8, 16)));
        assert_eq!(ring.changes_in(stamp, stamp + 2), Some(vec![(16, 24), (0, 8)]));

        let barrier = Barrier::new(10);
        std::thread::scope(|scope| {
            for writer in 0..2 {
                let (ring, barrier) = (&ring, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    for i in 0..CHANGE_RING_CAP as u64 {
                        let start = (i * 2 + writer + 2) * 16;
                        ring.push(start, start + 8);
                    }
                });
            }
            for _ in 0..8 {
                let (ring, barrier) = (&ring, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    for _ in 0..2048 {
                        assert!(ring.met_since(stamp, (1, 2)));
                        let head = ring.seq();
                        if let Some(changes) = ring.changes_in(head - 1, head) {
                            let [(start, end)] = changes[..] else { panic!("one change per sequence") };
                            assert_eq!(start % 16, 0);
                            assert_eq!(end, start + 8);
                            assert!(ring.met_since(head - 1, (start, end)));
                        }
                    }
                });
            }
        });
        assert!(ring.met_since(stamp, (u64::MAX - 1, u64::MAX)));
        assert_eq!(ring.changes_in(stamp, ring.seq()), None);
        assert_eq!(ring.changes_in(stamp, stamp + 1), None);
    }

    #[test]
    fn atomic_change_ring_with_capacity_retains_streaming_bursts() {
        let ring = AtomicChangeRing::with_capacity(1 << 14);
        let before = ring.seq();
        for i in 0..8192u64 {
            let start = (i + 1) * 64;
            ring.push(start, start + 32);
        }
        let after = ring.seq();
        let changes = ring.changes_in(before, after).expect("burst within configured capacity must not overflow");
        assert_eq!(changes.len(), 8192);
        assert!(!ring.met_since(before, (0, 64)));
        assert!(ring.met_since(before, (64 * 4000, 64 * 4000 + 4)));
    }
}
