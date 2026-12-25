use std::any::Any;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub(super) type Payload = Box<dyn Any + Send>;
const BATCH: usize = 64;
// Only assist when a producer actually encounters pressure. Bound the
// extra in-flight drops even when a stamp contains thousands of items.
const ASSIST_BATCH: usize = 32;
const HIGH_WATER: usize = 4096;
const BYTE_WATERMARK: u128 = 64 * 1024 * 1024;
// Zero is used for opaque batches that can hold buffers or slabs. Charge
// one allocation-granularity unit per payload when its size is unknown.
const UNKNOWN_PAYLOAD_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Default, Debug)]
pub(super) struct Backlog {
    pub(super) ready_bytes: u128,
    pub(super) unresolved_bytes: u128,
    pub(super) estimated_bytes: u128,
}

#[derive(Default)]
struct Submission {
    bytes: u128,
    items: VecDeque<(usize, bool, Payload)>,
}

#[derive(Default)]
struct Pending {
    finished: u64,
    dropping: usize,
    assist_at: Option<Instant>,
    queued: usize,
    ready_items: usize,
    ready_bytes: u128,
    queued_bytes: u128,
    estimated_bytes: u128,
    by_submission: BTreeMap<u64, Submission>,
}

impl Pending {
    fn ready(&self) -> bool {
        self.ready_items != 0
    }

    fn under_pressure(&self) -> bool {
        self.ready_items >= HIGH_WATER || self.ready_bytes >= BYTE_WATERMARK
    }

    fn defer(&mut self, at: u64, bytes: usize, item: Payload) -> bool {
        // Already-ready arrivals join the newest ready stamp, so a steady
        // stream of immediate releases cannot starve an older stamp.
        let at = at.max(self.finished);
        let estimated = bytes == 0;
        let bytes = if estimated { UNKNOWN_PAYLOAD_BYTES } else { bytes };
        let submission = self.by_submission.entry(at).or_default();
        submission.items.push_back((bytes, estimated, item));
        submission.bytes += bytes as u128;
        self.queued_bytes += bytes as u128;
        if estimated {
            self.estimated_bytes += bytes as u128;
        }
        self.queued += 1;
        if at == self.finished {
            self.ready_items += 1;
            self.ready_bytes += bytes as u128;
            true
        } else {
            false
        }
    }

    fn complete(&mut self, at: u64) {
        if at <= self.finished {
            return;
        }
        use std::ops::Bound::{Excluded, Included};

        // Count only newly completed stamps, using their existing totals.
        // The worker remains responsible for moving and dropping payloads.
        for (_, submission) in self.by_submission.range((Excluded(self.finished), Included(at))) {
            self.ready_items += submission.items.len();
            self.ready_bytes += submission.bytes;
        }
        self.finished = at;
    }

    fn take_ready(&mut self, batch: &mut Vec<Payload>, limit: usize) {
        while batch.len() < limit
            && let Some(mut entry) = self.by_submission.first_entry()
            && *entry.key() <= self.finished
        {
            let submission = entry.get_mut();
            let take = submission.items.len().min(limit - batch.len());
            for (bytes, estimated, item) in submission.items.drain(..take) {
                submission.bytes -= bytes as u128;
                self.ready_bytes -= bytes as u128;
                self.queued_bytes -= bytes as u128;
                if estimated {
                    self.estimated_bytes -= bytes as u128;
                }
                batch.push(item);
            }
            self.queued -= take;
            self.ready_items -= take;
            if submission.items.is_empty() {
                entry.remove();
            }
        }
    }

    // A large count backlog can be thousands of cheap, shared refcounts.
    // Give the primary a head start only when even a full primary batch
    // cannot clear the item limit. This runs once per blocked burst.
    fn assist_deadline(&self, now: Instant) -> Instant {
        if self.ready_items >= HIGH_WATER + BATCH {
            now + Duration::from_micros(250)
        } else {
            now
        }
    }

    // Stop at the first item that relieves pressure, even within a stamp.
    // A pressure burst should not turn the helper into a second primary.
    fn take_pressure(&mut self, batch: &mut Vec<Payload>) {
        while batch.len() < ASSIST_BATCH && self.under_pressure() {
            self.take_ready(batch, batch.len() + 1);
        }
    }

    fn backlog(&self) -> Backlog {
        Backlog {
            ready_bytes: self.ready_bytes,
            unresolved_bytes: self.queued_bytes - self.ready_bytes,
            estimated_bytes: self.estimated_bytes,
        }
    }
}

/// A completed fence advances a watermark. The submitter never moves or
/// destroys a batch. The primary takes at most 64 objects under the queue
/// lock. A blocked submission can request a bounded batch of completed
/// objects from the helper. Dequeue stays FIFO. Release-only destructors
/// can overlap outside the lock; completion callbacks never enter this queue.
#[derive(Default)]
pub(super) struct Reaper {
    pending: Mutex<Pending>,
    work: Condvar,
    assist: Condvar,
    changed: Condvar,
    pressure: AtomicBool,
}

impl Reaper {
    #[inline(never)]
    pub(super) fn start() -> Option<Arc<Self>> {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        Self::start_with_assist(crate::perf_flags::env_bool_default_on(
            &ENABLED, "LARP_REAP_ASSIST", "assist blocked completion releases",
        ))
    }

    fn start_with_assist(assist: bool) -> Option<Arc<Self>> {
        let reaper = Arc::new(Self::default());
        let reader = reaper.clone();
        std::thread::Builder::new()
            .name("larp-completion-reap".into())
            .spawn(move || reader.run(false))
            .inspect_err(|error| tracing::warn!(%error, "submit: completion reaper unavailable"))
            .ok()?;
        if assist {
            let helper = reaper.clone();
            if let Err(error) = std::thread::Builder::new()
                .name("larp-completion-assist".into())
                .spawn(move || helper.run(true))
            {
                tracing::warn!(%error, "submit: using the primary completion reaper alone");
            }
        }
        Some(reaper)
    }

    #[inline(never)]
    pub(super) fn defer(&self, at: u64, bytes: usize, item: Payload) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if pending.defer(at, bytes, item) {
            self.pressure.store(pending.under_pressure(), Ordering::Relaxed);
            self.work.notify_one();
        }
    }

    #[inline(never)]
    pub(super) fn defer_batch(
        &self,
        at: u64,
        items: impl IntoIterator<Item = (usize, Payload)>,
    ) -> usize {
        let mut iter = items.into_iter().peekable();
        if iter.peek().is_none() {
            return 0;
        }
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let mut count = 0usize;
        let mut any_ready = false;
        for (bytes, item) in iter {
            if pending.defer(at, bytes, item) {
                any_ready = true;
            }
            count += 1;
        }
        if any_ready {
            self.pressure.store(pending.under_pressure(), Ordering::Relaxed);
            self.work.notify_one();
        }
        count
    }

    #[inline(never)]
    pub(super) fn complete(&self, at: u64) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.complete(at);
        if pending.ready() {
            self.pressure.store(pending.under_pressure(), Ordering::Relaxed);
            self.work.notify_one();
        }
    }

    pub(super) fn waiting(&self) -> usize {
        let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.queued
    }

    pub(super) fn backlog(&self) -> Backlog {
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).backlog()
    }

    /// Called before the global submission lock. A large backlog of completed
    /// objects slows producers without making a sender destroy them. Work
    /// waiting on an uncompleted stamp never gates submission.
    #[inline(never)]
    pub(super) fn wait_for_room(&self, on_pressure: impl FnOnce()) {
        if !self.pressure.load(Ordering::Relaxed) {
            return;
        }
        on_pressure();
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        while pending.under_pressure() {
            if pending.assist_at.is_none() {
                pending.assist_at = Some(pending.assist_deadline(Instant::now()));
                self.assist.notify_one();
            }
            pending = self.changed.wait(pending).unwrap_or_else(|e| e.into_inner());
        }
    }

    pub(super) fn flush_ready(&self, budget: Duration) -> bool {
        let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let (pending, _) = self.changed.wait_timeout_while(pending, budget, |p| p.ready() || p.dropping != 0)
            .unwrap_or_else(|e| e.into_inner());
        !pending.ready() && pending.dropping == 0
    }

    fn run(&self, assisting: bool) {
        let mut batch = Vec::with_capacity(if assisting { ASSIST_BATCH } else { BATCH });
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if assisting {
                // Recheck under the queue lock if the primary caught up
                // or another burst replaced the original request.
                loop {
                    if let Some(at) = pending.assist_at {
                        let delay = at.saturating_duration_since(Instant::now());
                        if delay.is_zero() {
                            break;
                        }
                        drop(pending);
                        std::thread::sleep(delay);
                        pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
                    } else {
                        pending = self.assist.wait(pending).unwrap_or_else(|e| e.into_inner());
                    }
                }
            } else {
                pending = self.work.wait_while(pending, |p| !p.ready()).unwrap_or_else(|e| e.into_inner());
            }
            let was_full = pending.under_pressure();
            if assisting {
                pending.take_pressure(&mut batch);
            } else {
                pending.take_ready(&mut batch, BATCH);
            }
            pending.dropping += 1;
            if was_full && !pending.under_pressure() {
                pending.assist_at = None;
                self.pressure.store(false, Ordering::Relaxed);
                self.changed.notify_all();
            }
            drop(pending);
            let started = super::slow_submit::info_start();
            for item in batch.drain(..) {
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(item))).is_err() {
                    tracing::error!("submit: a completed resource panicked during release");
                }
            }
            super::slow_submit::record_worker_reap(started);
            pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            pending.dropping -= 1;
            if !pending.ready() && pending.dropping == 0 {
                self.changed.notify_all();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    struct CountDrop(Arc<AtomicUsize>);

    impl Drop for CountDrop {
        fn drop(&mut self) {
            self.0.fetch_add(1, Relaxed);
        }
    }

    #[test]
    fn reaps_multiple_batches_with_one_completion_and_accepts_already_finished_work() {
        let reaper = Reaper::start().unwrap();
        let drops = Arc::new(AtomicUsize::new(0));
        for stamp in std::iter::repeat_n(2, BATCH * 3 + 1).chain([3]) {
            reaper.defer(stamp, 0, Box::new(CountDrop(drops.clone())));
        }
        reaper.complete(1);
        assert_eq!(drops.load(Relaxed), 0);
        reaper.complete(2);
        assert!(reaper.flush_ready(Duration::from_secs(5)));
        assert_eq!(drops.load(Relaxed), BATCH * 3 + 1);
        reaper.defer(1, 0, Box::new(CountDrop(drops.clone())));
        reaper.complete(1);
        assert!(reaper.flush_ready(Duration::from_secs(5)));
        assert_eq!(drops.load(Relaxed), BATCH * 3 + 2);
        reaper.complete(3);
        assert!(reaper.flush_ready(Duration::from_secs(5)));
        assert_eq!(drops.load(Relaxed), BATCH * 3 + 3);
        assert_eq!(reaper.waiting(), 0);
    }

    #[test]
    fn batch_size_is_bounded_even_if_a_single_stamp_fills_all_batches() {
        let queued = BATCH * 2 + 1;
        let mut pending = Pending::default();
        for i in 0..queued {
            pending.defer(0, 0, Box::new(i));
        }
        let mut batch = Vec::new();
        for expected in [BATCH, BATCH, 1] {
            pending.take_ready(&mut batch, BATCH);
            assert_eq!(batch.len(), expected);
            batch.clear();
        }
        assert!(!pending.ready());
    }

    #[test]
    fn backpressure_counts_only_completed_items_and_charges_unknown_bytes() {
        let mut pending = Pending::default();
        let bytes = BYTE_WATERMARK as usize;
        let unknown_to_fill = bytes / UNKNOWN_PAYLOAD_BYTES;
        assert!(unknown_to_fill < HIGH_WATER);
        pending.defer(1, 0, Box::new(()));
        pending.defer(2, bytes, Box::new(()));
        for _ in 0..unknown_to_fill {
            pending.defer(3, 0, Box::new(()));
        }
        assert!(!pending.under_pressure());
        assert_eq!(pending.backlog().unresolved_bytes, BYTE_WATERMARK * 2 + UNKNOWN_PAYLOAD_BYTES as u128);

        pending.complete(1);
        assert!(pending.ready());
        assert!(!pending.under_pressure());
        pending.complete(2);
        assert!(pending.under_pressure());

        let mut batch = Vec::new();
        pending.take_ready(&mut batch, BATCH);
        assert_eq!(batch.len(), 2);
        assert!(!pending.ready());
        assert!(!pending.under_pressure());

        pending.complete(3);
        pending.complete(2);
        pending.complete(3);
        assert!(pending.under_pressure());
        assert_eq!(pending.ready_items, unknown_to_fill);
        assert_eq!(pending.backlog().ready_bytes, BYTE_WATERMARK);
        assert_eq!(pending.backlog().estimated_bytes, BYTE_WATERMARK);
        assert_eq!(pending.backlog().unresolved_bytes, 0);
        batch.clear();
        pending.take_ready(&mut batch, BATCH);
        assert_eq!(batch.len(), BATCH);
        assert_eq!(pending.ready_items, unknown_to_fill - BATCH);
        assert_eq!(pending.backlog().estimated_bytes, BYTE_WATERMARK - (BATCH * UNKNOWN_PAYLOAD_BYTES) as u128);
        assert!(!pending.under_pressure());
    }

    #[test]
    fn immediate_arrivals_do_not_jump_a_completed_submission() {
        let reaper = Reaper::default();
        reaper.defer(1, 0, Box::new(1u32));
        reaper.defer(2, 0, Box::new(2u32));
        reaper.complete(2);
        reaper.defer(0, 0, Box::new(3u32));
        let mut batch = Vec::new();
        reaper.pending.lock().unwrap().take_ready(&mut batch, BATCH);
        let order: Vec<u32> = batch.into_iter().map(|item| *item.downcast::<u32>().unwrap()).collect();
        assert_eq!(order, [1, 2, 3]);
    }

    #[test]
    fn only_large_completed_count_bursts_delay_assistance() {
        let now = Instant::now();
        let mut pending = Pending::default();
        pending.defer(0, BYTE_WATERMARK as usize, Box::new(()));
        for _ in 1..(HIGH_WATER + BATCH - 1) {
            pending.defer(1, 1, Box::new(()));
        }
        pending.defer(2, 1, Box::new(()));
        assert_eq!(pending.assist_deadline(now), now);
        pending.complete(1);
        assert_eq!(pending.assist_deadline(now), now);
        pending.complete(2);
        assert_eq!(pending.assist_deadline(now), now + Duration::from_micros(250));
    }

    #[test]
    fn assistant_only_claims_the_bounded_ready_prefix_needed_for_room() {
        let mut pending = Pending::default();
        let n = HIGH_WATER + ASSIST_BATCH + 2;
        for i in 0..n {
            pending.defer(1, 1, Box::new(i));
        }
        pending.defer(2, BYTE_WATERMARK as usize, Box::new(n));
        let mut batch = Vec::new();
        pending.take_pressure(&mut batch);
        assert!(batch.is_empty());
        pending.complete(1);
        for (first, len) in [(0, ASSIST_BATCH), (ASSIST_BATCH, 3)] {
            pending.take_pressure(&mut batch);
            assert_eq!(batch.len(), len);
            for (i, payload) in batch.drain(..).enumerate() {
                assert_eq!(*payload.downcast::<usize>().unwrap(), first + i);
            }
        }
        assert_eq!(pending.ready_items, HIGH_WATER - 1);
        assert_eq!(pending.ready_bytes, (HIGH_WATER - 1) as u128);
        assert_eq!(pending.backlog().unresolved_bytes, BYTE_WATERMARK);
        pending.take_pressure(&mut batch);
        assert!(batch.is_empty());
    }

    #[test]
    fn blocked_release_can_be_assisted_without_crossing_a_fence_or_finishing_flush_early() {
        use std::sync::mpsc::{Receiver, Sender, channel};
        struct Gate(Sender<()>, Receiver<()>);
        impl Drop for Gate {
            fn drop(&mut self) {
                let _ = self.0.send(());
                let _ = self.1.recv_timeout(Duration::from_secs(10));
            }
        }
        let reaper = Reaper::start_with_assist(true).unwrap();
        let budget = Duration::from_secs(3);
        let (first, started) = channel();
        let (resume, pause) = channel();
        reaper.defer(0, 1, Box::new(Gate(first, pause)));
        started.recv_timeout(budget).unwrap();

        let later = Arc::new(AtomicUsize::new(0));
        let (second, assisting) = channel();
        let (finish, hold) = channel();
        // A slow destructor ahead of the watermark-crossing item must
        // not keep the sender blocked while both workers are in Drop.
        reaper.defer(1, 1, Box::new(Gate(second, hold)));
        reaper.defer(1, BYTE_WATERMARK as usize, Box::new(()));
        reaper.defer(2, BYTE_WATERMARK as usize, Box::new(CountDrop(later.clone())));
        reaper.wait_for_room(|| panic!("unfinished stamps cannot block submission"));
        reaper.complete(1);
        assert!(reaper.pressure.load(Relaxed));
        let (sent, unblocked) = channel();
        let sender = reaper.clone();
        let thread = std::thread::spawn(move || {
            sender.wait_for_room(|| {});
            sent.send(()).unwrap();
        });
        assisting.recv_timeout(budget).unwrap();
        unblocked.recv_timeout(budget).unwrap();
        thread.join().unwrap();
        assert_eq!(reaper.waiting(), 1);
        assert_eq!(reaper.backlog().unresolved_bytes, BYTE_WATERMARK);
        assert_eq!(reaper.pending.lock().unwrap().dropping, 2);
        resume.send(()).unwrap();
        assert!(!reaper.flush_ready(Duration::from_millis(10)));
        finish.send(()).unwrap();
        assert!(reaper.flush_ready(budget));
        assert_eq!(later.load(Relaxed), 0);
        reaper.complete(2);
        assert!(reaper.flush_ready(budget));
        assert_eq!(later.load(Relaxed), 1);
        assert!(reaper.pending.lock().unwrap().assist_at.is_none());
    }

    #[test]
    fn primary_alone_drains_pressure_and_releases_every_item() {
        let reaper = Reaper::start_with_assist(false).unwrap();
        let drops = Arc::new(AtomicUsize::new(0));
        reaper.defer_batch(1, (0..HIGH_WATER).map(|_| {
            (1, Box::new(CountDrop(drops.clone())) as Payload)
        }));
        reaper.complete(1);
        reaper.wait_for_room(|| {});
        assert!(reaper.flush_ready(Duration::from_secs(5)));
        assert_eq!(drops.load(Relaxed), HIGH_WATER);
    }

    #[test]
    fn unwinding_one_payload_does_not_strand_the_rest() {
        struct PanicOnDrop;
        impl Drop for PanicOnDrop {
            fn drop(&mut self) {
                panic!("fixture retirement panic");
            }
        }
        let reaper = Reaper::start().unwrap();
        let drops = Arc::new(AtomicUsize::new(0));
        reaper.defer(1, 0, Box::new(PanicOnDrop));
        reaper.defer(1, 0, Box::new(CountDrop(drops.clone())));
        reaper.complete(1);
        assert!(reaper.flush_ready(Duration::from_secs(5)));
        assert_eq!(drops.load(Relaxed), 1);
    }

    #[test]
    fn defer_batch_enqueues_all_under_one_lock_and_tracks_bytes_and_pressure() {
        let reaper = Reaper::start().unwrap();
        let drops = Arc::new(AtomicUsize::new(0));
        let n = BATCH * 2 + 7;
        let enqueued = reaper.defer_batch(
            5,
            (0..n).map(|_| (1024usize, Box::new(CountDrop(drops.clone())) as Payload)),
        );
        assert_eq!(enqueued, n);
        assert_eq!(reaper.waiting(), n);
        assert_eq!(drops.load(Relaxed), 0);

        // Empty batch is a no-op.
        assert_eq!(reaper.defer_batch(5, std::iter::empty()), 0);
        assert_eq!(reaper.waiting(), n);

        reaper.complete(5);
        assert!(reaper.flush_ready(Duration::from_secs(5)));
        assert_eq!(drops.load(Relaxed), n);
        assert_eq!(reaper.waiting(), 0);
    }
}
