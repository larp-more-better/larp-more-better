// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from dasidk/bandaid (dsvk/bandaid); modified 2026-12-10 for larp
// (see THIRD-PARTY.md).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Peek {
    Unregistered,
    Copied,
    Uncopied,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Budget {
    pub(crate) frame_bytes: u64,
    pub(crate) frame_n: u64,
    pub(crate) queue: usize,
}

const MOST_FRAME_MB: u64 = 32;
const MOST_FRAME_N: u64 = 32;
const QUEUE: usize = 1024;
const REHAND: Duration = Duration::from_secs(2);
const MOST_NOTED: usize = 32_768;

pub(crate) fn parse_budget(mb: Option<&str>, n: Option<&str>) -> Budget {
    let num = |v: Option<&str>, most: u64| v.and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(most).clamp(1, most);
    Budget { frame_bytes: num(mb, MOST_FRAME_MB) << 20, frame_n: num(n, MOST_FRAME_N), queue: QUEUE }
}

#[derive(Default)]
pub(crate) struct Stats {
    pub(crate) handed: AtomicU64,
    pub(crate) handed_bytes: AtomicU64,
    pub(crate) deduped: AtomicU64,
    pub(crate) dropped: AtomicU64,
    pub(crate) made: AtomicU64,
    pub(crate) made_bytes: AtomicU64,
    pub(crate) made_ns: AtomicU64,
    pub(crate) made_longest_ns: AtomicU64,
    pub(crate) found_made: AtomicU64,
    pub(crate) unregistered: AtomicU64,
    pub(crate) no_copy: AtomicU64,
    pub(crate) over_frame_n: AtomicU64,
    pub(crate) over_frame_bytes: AtomicU64,
}

pub(crate) struct Ahead {
    budget: Budget,
    queue: Mutex<VecDeque<(u64, u64)>>,
    noted: Mutex<HashMap<u64, (u64, Instant)>>,
    wake: Condvar,
    stop: AtomicBool,
    pub(crate) stats: Stats,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Ahead {
    pub(crate) fn new(budget: Budget) -> Ahead {
        Ahead {
            budget,
            queue: Mutex::new(VecDeque::new()),
            noted: Mutex::new(HashMap::new()),
            wake: Condvar::new(),
            stop: AtomicBool::new(false),
            stats: Stats::default(),
        }
    }

    pub(crate) fn written(&self, address: u64, len: u64) -> bool {
        if address == 0 || len == 0 {
            return false;
        }
        let Some(end) = address.checked_add(len) else {
            return false;
        };
        let now = Instant::now();
        {
            let mut noted = lock(&self.noted);
            if let Some(&(prev_end, at)) = noted.get(&address)
                && prev_end == end
                && now.saturating_duration_since(at) < REHAND
            {
                self.stats.deduped.fetch_add(1, Relaxed);
                return false;
            }
            if noted.len() >= MOST_NOTED {
                noted.clear();
            }
            noted.insert(address, (end, now));
        }
        {
            let mut q = lock(&self.queue);
            if q.len() >= self.budget.queue {
                self.stats.dropped.fetch_add(1, Relaxed);
                return false;
            }
            q.push_back((address, len));
        }
        self.stats.handed.fetch_add(1, Relaxed);
        self.stats.handed_bytes.fetch_add(len, Relaxed);
        self.wake.notify_one();
        true
    }

    fn next(&self) -> Option<(u64, u64)> {
        let mut q = lock(&self.queue);
        loop {
            if self.stop.load(Relaxed) {
                return None;
            }
            if let Some(item) = q.pop_front() {
                return Some(item);
            }
            q = self.wake.wait_timeout(q, Duration::from_millis(100)).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    pub(crate) fn run(&self, peek: impl Fn(u64, u64) -> Peek, make: impl Fn(u64, u64) -> bool, frame: impl Fn() -> u64) {
        let (mut at, mut bytes, mut count) = (u64::MAX, 0u64, 0u64);
        while let Some((address, len)) = self.next() {
            let now = frame();
            if now != at {
                (at, bytes, count) = (now, 0, 0);
            }
            match peek(address, len) {
                Peek::Unregistered => {
                    self.stats.unregistered.fetch_add(1, Relaxed);
                    continue;
                }
                Peek::Copied => {
                    self.stats.found_made.fetch_add(1, Relaxed);
                    continue;
                }
                Peek::Uncopied => {}
            }
            if count >= self.budget.frame_n {
                self.stats.over_frame_n.fetch_add(1, Relaxed);
                continue;
            }
            if bytes.saturating_add(len) > self.budget.frame_bytes {
                self.stats.over_frame_bytes.fetch_add(1, Relaxed);
                continue;
            }
            let began = Instant::now();
            let made = make(address, len);
            let ns = began.elapsed().as_nanos() as u64;
            if !made {
                self.stats.no_copy.fetch_add(1, Relaxed);
                continue;
            }
            bytes += len;
            count += 1;
            self.stats.made.fetch_add(1, Relaxed);
            self.stats.made_bytes.fetch_add(len, Relaxed);
            self.stats.made_ns.fetch_add(ns, Relaxed);
            self.stats.made_longest_ns.fetch_max(ns, Relaxed);
        }
    }

    #[cfg(test)]
    pub(crate) fn stop(&self) {
        self.stop.store(true, Relaxed);
        let _held = lock(&self.queue);
        self.wake.notify_all();
    }

    #[cfg(test)]
    pub(crate) fn queued(&self) -> usize {
        lock(&self.queue).len()
    }
}

#[inline]
pub(crate) fn on() -> bool {
    larp_core::opts::LiveCpuOpts::buffer_ahead()
}

fn budget() -> Budget {
    static B: OnceLock<Budget> = OnceLock::new();
    *B.get_or_init(|| {
        parse_budget(
            std::env::var("LARP_BUFFER_AHEAD_FRAME_MB").ok().as_deref(),
            std::env::var("LARP_BUFFER_AHEAD_FRAME_N").ok().as_deref(),
        )
    })
}

static AHEAD: OnceLock<Option<&'static Ahead>> = OnceLock::new();

fn ahead() -> Option<&'static Ahead> {
    *AHEAD.get_or_init(|| {
        let b = budget();
        tracing::info!(
            "LARP_BUFFER_AHEAD=1: buffer ranges of the title's view writes left for the draw have their host copies \
             made by larp-bufahead (below normal priority) ahead of the draw; at most {} MB / {} copies a frame \
             (LARP_BUFFER_AHEAD_FRAME_MB / _N), {} queued, registered title buffers only",
            b.frame_bytes >> 20,
            b.frame_n,
            b.queue
        );
        let a: &'static Ahead = Box::leak(Box::new(Ahead::new(b)));
        let spawned = std::thread::Builder::new().name("larp-bufahead".into()).spawn(move || {
            below_normal();
            a.run(crate::shadow::peek, crate::shadow::make_ahead, crate::frame::current);
        });
        match spawned {
            Ok(_) => Some(a),
            Err(e) => {
                tracing::warn!(error = %e, "LARP_BUFFER_AHEAD: no worker thread; copies are made at the draw as before");
                None
            }
        }
    })
}

fn below_normal() {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
}

pub(crate) fn written(address: u64, len: u64) {
    if on()
        && let Some(a) = ahead()
    {
        a.written(address, len);
    }
}

pub(crate) fn line() {
    static LINES: AtomicU64 = AtomicU64::new(0);
    let Some(&Some(a)) = AHEAD.get() else { return };
    if LINES.fetch_add(1, Relaxed) % 5 != 4 {
        return;
    }
    let t = &a.stats;
    let g = |x: &AtomicU64| x.load(Relaxed);
    tracing::info!(
        "buffer ahead (LARP_BUFFER_AHEAD=1) since the start: view writes handed over {} ({:.1} MB), seen again within \
         2 s {}, dropped with the queue full {}; made ahead {} ({:.1} MB, {:.3} ms, longest {:.3} ms), found made \
         already {}, not a registered title buffer {}, no copy {}; skipped over the frame's {} copies {} / {} MB {}",
        g(&t.handed),
        g(&t.handed_bytes) as f64 / 1048576.0,
        g(&t.deduped),
        g(&t.dropped),
        g(&t.made),
        g(&t.made_bytes) as f64 / 1048576.0,
        g(&t.made_ns) as f64 / 1e6,
        g(&t.made_longest_ns) as f64 / 1e6,
        g(&t.found_made),
        g(&t.unregistered),
        g(&t.no_copy),
        a.budget.frame_n,
        g(&t.over_frame_n),
        a.budget.frame_bytes >> 20,
        g(&t.over_frame_bytes),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicU32;

    fn budget(mb: u64, n: u64, queue: usize) -> Budget {
        Budget { frame_bytes: mb << 20, frame_n: n, queue }
    }

    struct Stopping<'a>(&'a Ahead);

    impl Drop for Stopping<'_> {
        fn drop(&mut self) {
            self.0.stop();
        }
    }

    fn wait_until(what: impl Fn() -> bool) {
        let began = Instant::now();
        while !what() {
            assert!(began.elapsed() < Duration::from_secs(10), "timed out");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_live_window_starts_the_worker_lazily_and_gates_every_hand_over() {
        let _serial = crate::live_test::serial();
        let handed = || AHEAD.get().copied().flatten().map_or(0, |a| a.stats.handed.load(Relaxed));
        crate::live_test::window(1, "LARP-BUFFER-AHEAD=0");
        written(0x7100_0000, 256);
        assert!(AHEAD.get().is_none());
        crate::live_test::window(2, "LARP-BUFFER-AHEAD=1");
        written(0x7100_1000, 256);
        assert_eq!(handed(), 1);
        crate::live_test::window(3, "LARP-BUFFER-AHEAD=0");
        written(0x7100_2000, 256);
        assert_eq!(handed(), 1);
        crate::live_test::window(4, "LARP-BUFFER-AHEAD=1");
        written(0x7100_3000, 256);
        assert_eq!(handed(), 2);
        crate::live_test::window(5, "");
    }

    #[test]
    fn env_parses_with_the_bounds_clamped() {
        assert_eq!(parse_budget(None, None), budget(32, 32, QUEUE));
        assert_eq!(parse_budget(Some("4096"), Some("999")), budget(32, 32, QUEUE), "never past 32 MiB / 32 copies");
        assert_eq!(parse_budget(Some("8"), Some("4")), budget(8, 4, QUEUE));
        assert_eq!(parse_budget(Some("0"), Some("junk")), budget(1, 32, QUEUE));
    }

    #[test]
    fn a_frame_never_makes_more_than_its_copies_or_bytes() {
        let a = Ahead::new(budget(1, 3, 64));
        for k in 0..10u64 {
            assert!(a.written(0x1000_0000 + k * 0x10_0000, 64 << 10));
        }
        let made = Mutex::new(Vec::new());
        let worker = std::thread::scope(|s| {
            let _stop = Stopping(&a);
            let h = s.spawn(|| {
                a.run(
                    |_, _| Peek::Uncopied,
                    |address, len| {
                        lock(&made).push((address, len));
                        true
                    },
                    || 7,
                )
            });
            wait_until(|| a.queued() == 0 && a.stats.made.load(Relaxed) + a.stats.over_frame_n.load(Relaxed) == 10);
            a.stop();
            h.join()
        });
        worker.unwrap();
        assert_eq!(lock(&made).len(), 3, "32 copies a frame at most, here 3");
        assert_eq!(a.stats.over_frame_n.load(Relaxed), 7);

        let b = Ahead::new(budget(1, 32, 64));
        for k in 0..10u64 {
            b.written(0x2000_0000 + k * 0x10_0000, 300 << 10);
        }
        std::thread::scope(|s| {
            let _stop = Stopping(&b);
            let h = s.spawn(|| b.run(|_, _| Peek::Uncopied, |_, _| true, || 1));
            wait_until(|| b.queued() == 0 && b.stats.made.load(Relaxed) + b.stats.over_frame_bytes.load(Relaxed) == 10);
            b.stop();
            h.join().unwrap();
        });
        assert_eq!(b.stats.made.load(Relaxed), 3, "3 * 300 KiB fit 1 MiB, a fourth does not");
        assert!(b.stats.made_bytes.load(Relaxed) <= 1 << 20);
    }

    #[test]
    fn a_new_frame_refills_the_budget() {
        let a = Ahead::new(budget(32, 2, 64));
        let frame = AtomicU64::new(1);
        let made = AtomicU32::new(0);
        std::thread::scope(|s| {
            let _stop = Stopping(&a);
            let h = s.spawn(|| {
                a.run(
                    |_, _| Peek::Uncopied,
                    |_, _| {
                        made.fetch_add(1, Relaxed);
                        true
                    },
                    || frame.load(Relaxed),
                )
            });
            for k in 0..4u64 {
                a.written(0x3000_0000 + k * 0x1000, 4096);
            }
            wait_until(|| a.queued() == 0 && made.load(Relaxed) + a.stats.over_frame_n.load(Relaxed) as u32 == 4);
            assert_eq!(made.load(Relaxed), 2);
            frame.store(2, Relaxed);
            for k in 4..8u64 {
                a.written(0x3000_0000 + k * 0x1000, 4096);
            }
            wait_until(|| a.queued() == 0 && made.load(Relaxed) + a.stats.over_frame_n.load(Relaxed) as u32 == 8);
            a.stop();
            h.join().unwrap();
        });
        assert_eq!(made.load(Relaxed), 4);
    }

    #[test]
    fn a_full_queue_drops_and_never_blocks_the_writer() {
        let a = Ahead::new(budget(32, 32, 8));
        let began = Instant::now();
        let queued = (0..100u64).filter(|k| a.written(0x4000_0000 + k * 0x1000, 4096)).count();
        assert!(began.elapsed() < Duration::from_secs(1));
        assert_eq!(queued, 8);
        assert_eq!(a.queued(), 8);
        assert_eq!(a.stats.dropped.load(Relaxed), 92);
        assert_eq!(a.stats.handed.load(Relaxed), 8);
    }

    #[test]
    fn a_range_seen_again_soon_is_handed_over_once() {
        let a = Ahead::new(budget(32, 32, 64));
        assert!(a.written(0x5000_0000, 4096));
        assert!(!a.written(0x5000_0000, 4096));
        assert!(a.written(0x5000_0000, 8192), "another length is another range");
        assert!(!a.written(0, 4096));
        assert!(!a.written(0x5000_0000, 0));
        assert_eq!(a.stats.deduped.load(Relaxed), 1);
        assert_eq!(a.queued(), 2);
    }

    #[test]
    fn only_uncopied_registered_buffers_are_made() {
        let a = Ahead::new(budget(32, 32, 64));
        a.written(0x6000_0000, 4096);
        a.written(0x6100_0000, 4096);
        a.written(0x6200_0000, 4096);
        a.written(0x6300_0000, 4096);
        let made = Mutex::new(Vec::new());
        std::thread::scope(|s| {
            let _stop = Stopping(&a);
            let h = s.spawn(|| {
                a.run(
                    |address, _| match address {
                        0x6000_0000 => Peek::Unregistered,
                        0x6100_0000 => Peek::Copied,
                        _ => Peek::Uncopied,
                    },
                    |address, _| {
                        lock(&made).push(address);
                        address != 0x6300_0000
                    },
                    || 1,
                )
            });
            wait_until(|| a.queued() == 0 && a.stats.no_copy.load(Relaxed) == 1);
            a.stop();
            h.join().unwrap();
        });
        assert_eq!(*lock(&made), vec![0x6200_0000, 0x6300_0000], "loose memory never gets a window made ahead");
        assert_eq!(a.stats.unregistered.load(Relaxed), 1);
        assert_eq!(a.stats.found_made.load(Relaxed), 1);
        assert_eq!(a.stats.made.load(Relaxed), 1);
        assert_eq!(a.stats.no_copy.load(Relaxed), 1);
    }

    #[test]
    fn stop_ends_an_idle_worker_and_a_busy_one_after_its_current_make() {
        let a = Arc::new(Ahead::new(budget(32, 32, 64)));
        let idle = {
            let a = a.clone();
            std::thread::spawn(move || a.run(|_, _| Peek::Uncopied, |_, _| true, || 1))
        };
        std::thread::sleep(Duration::from_millis(20));
        let began = Instant::now();
        a.stop();
        idle.join().unwrap();
        assert!(began.elapsed() < Duration::from_secs(1), "idle worker stopped in {:?}", began.elapsed());

        let b = Arc::new(Ahead::new(budget(32, 32, 64)));
        for k in 0..50u64 {
            b.written(0x7000_0000 + k * 0x1000, 4096);
        }
        let entered = Arc::new(AtomicU32::new(0));
        let busy = {
            let (b, entered) = (b.clone(), entered.clone());
            std::thread::spawn(move || {
                b.run(
                    |_, _| Peek::Uncopied,
                    |_, _| {
                        entered.fetch_add(1, Relaxed);
                        std::thread::sleep(Duration::from_millis(30));
                        true
                    },
                    || 1,
                )
            })
        };
        wait_until(|| entered.load(Relaxed) >= 1);
        b.stop();
        busy.join().unwrap();
        assert!(entered.load(Relaxed) <= 2, "made {} after the stop", entered.load(Relaxed));
        assert!(b.queued() >= 48, "the rest is left, not made");
    }

    #[test]
    fn sixteen_writers_and_one_worker_stay_inside_the_bounds() {
        let a = Arc::new(Ahead::new(budget(4, 32, 256)));
        let frame = Arc::new(AtomicU64::new(1));
        let made_now = Arc::new(Mutex::new(HashMap::<u64, (u64, u64)>::new()));
        let seen = Arc::new(AtomicU64::new(0));
        let worker = {
            let (a, frame, made_now, seen) = (a.clone(), frame.clone(), made_now.clone(), seen.clone());
            std::thread::spawn(move || {
                a.run(
                    |_, _| Peek::Uncopied,
                    |_, len| {
                        let f = seen.load(Relaxed);
                        let mut m = lock(&made_now);
                        let e = m.entry(f).or_default();
                        e.0 += 1;
                        e.1 += len;
                        true
                    },
                    || {
                        let f = frame.load(Relaxed);
                        seen.store(f, Relaxed);
                        f
                    },
                )
            })
        };
        let writers: Vec<_> = (0..16u64)
            .map(|t| {
                let (a, frame) = (a.clone(), frame.clone());
                std::thread::spawn(move || {
                    for r in 0..500u64 {
                        a.written(0x1_0000_0000 + (t * 500 + r) * 0x1_0000, ((r % 8) + 1) * 0x8000);
                        if t == 0 && r % 50 == 49 {
                            frame.fetch_add(1, Relaxed);
                        }
                    }
                })
            })
            .collect();
        for w in writers {
            w.join().unwrap();
        }
        wait_until(|| a.queued() == 0);
        a.stop();
        worker.join().unwrap();
        let s = &a.stats;
        let accounted = s.made.load(Relaxed) + s.over_frame_n.load(Relaxed) + s.over_frame_bytes.load(Relaxed);
        assert_eq!(accounted, s.handed.load(Relaxed));
        assert_eq!(s.handed.load(Relaxed) + s.dropped.load(Relaxed), 16 * 500);
        for (f, (n, bytes)) in lock(&made_now).iter() {
            assert!(*n <= 32, "frame {f}: {n} copies");
            assert!(*bytes <= 4 << 20, "frame {f}: {bytes} bytes");
        }
    }

    #[test]
    fn overflowing_guest_ranges_are_rejected_without_panicking() {
        let a = Ahead::new(budget(32, 32, 64));
        assert!(!a.written(u64::MAX - 16, 4096));
        assert!(!a.written(u64::MAX, 1));
        assert_eq!(a.queued(), 0);
    }
}
