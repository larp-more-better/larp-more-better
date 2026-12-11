// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from dasidk/bandaid (dsvk/bandaid) and RicerBoy/DropItLikeItsHot lineage;
// modified 2026-12-10 for larp (see THIRD-PARTY.md).

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Off,
    Report,
    On,
}

pub(crate) fn parse_mode(raw: Option<&str>) -> Mode {
    match raw.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("report") => Mode::Report,
        Some("1" | "on" | "true") => Mode::On,
        _ => Mode::Off,
    }
}

pub(crate) fn mode() -> Mode {
    static M: OnceLock<Mode> = OnceLock::new();
    *M.get_or_init(|| {
        let m = parse_mode(std::env::var("LARP_ONE_MAKER").ok().as_deref());
        if m != Mode::Off {
            tracing::info!(
                "LARP_ONE_MAKER={}: {}",
                if m == Mode::On { "1" } else { "report" },
                if m == Mode::On {
                    "one thread makes a new host copy, the others asking for it wait and take it"
                } else {
                    "makes that start while another thread makes the same copy are counted, nothing changes"
                }
            );
        }
        m
    })
}

#[derive(Default)]
pub(crate) struct Stats {
    pub(crate) begun: AtomicU64,
    pub(crate) would_wait: AtomicU64,
    pub(crate) waits: AtomicU64,
    pub(crate) wait_ns: AtomicU64,
    pub(crate) wait_longest_ns: AtomicU64,
    pub(crate) timeouts: AtomicU64,
    pub(crate) nested: AtomicU64,
    pub(crate) avoided: AtomicU64,
    pub(crate) made_after_wait: AtomicU64,
    pub(crate) lost: AtomicU64,
}

impl Stats {
    #[inline]
    pub(crate) fn note_found(&self, waited: bool) {
        if waited {
            self.avoided.fetch_add(1, Relaxed);
        }
    }

    #[inline]
    pub(crate) fn note_making(&self, waited: &mut bool) {
        if std::mem::take(waited) {
            self.made_after_wait.fetch_add(1, Relaxed);
        }
    }
}

struct InFlight {
    first: Option<ThreadId>,
    extra: Vec<ThreadId>,
}

impl InFlight {
    fn new(owner: ThreadId) -> InFlight {
        InFlight { first: Some(owner), extra: Vec::new() }
    }

    fn has(&self, thread: ThreadId) -> bool {
        self.first == Some(thread) || self.extra.contains(&thread)
    }

    fn add(&mut self, owner: ThreadId) {
        if self.first.is_none() {
            self.first = Some(owner);
        } else {
            self.extra.push(owner);
        }
    }

    fn remove(&mut self, owner: ThreadId) -> bool {
        if self.first == Some(owner) {
            self.first = self.extra.pop();
        } else if let Some(pos) = self.extra.iter().position(|&t| t == owner) {
            self.extra.swap_remove(pos);
        }
        self.first.is_none()
    }
}

pub(crate) struct Flights<K> {
    keys: Mutex<HashMap<K, InFlight>>,
    done: Condvar,
    wait_cap: Duration,
    pub(crate) stats: Stats,
}

pub(crate) struct Maker<'a, K: Hash + Eq + Clone> {
    flights: &'a Flights<K>,
    key: K,
    owner: ThreadId,
}

pub(crate) enum Turn<'a, K: Hash + Eq + Clone> {
    Make(Option<Maker<'a, K>>),
    Waited,
}

impl<K: Hash + Eq + Clone> Flights<K> {
    pub(crate) fn new(wait_cap: Duration) -> Flights<K> {
        Flights { keys: Mutex::new(HashMap::new()), done: Condvar::new(), wait_cap, stats: Stats::default() }
    }

    pub(crate) fn turn(&self, key: K, mode: Mode) -> Turn<'_, K> {
        if mode == Mode::Off {
            return Turn::Make(None);
        }
        self.stats.begun.fetch_add(1, Relaxed);
        let me = std::thread::current().id();
        let mut keys = self.keys.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(flight) = keys.get(&key) {
            if flight.has(me) {
                self.stats.nested.fetch_add(1, Relaxed);
                return Turn::Make(None);
            }
            if mode == Mode::Report {
                self.stats.would_wait.fetch_add(1, Relaxed);
            } else {
                let began = Instant::now();
                while keys.contains_key(&key) {
                    let left = self.wait_cap.saturating_sub(began.elapsed());
                    if left.is_zero() {
                        break;
                    }
                    keys = self.done.wait_timeout(keys, left).unwrap_or_else(|e| e.into_inner()).0;
                }
                let ns = began.elapsed().as_nanos() as u64;
                self.stats.waits.fetch_add(1, Relaxed);
                self.stats.wait_ns.fetch_add(ns, Relaxed);
                self.stats.wait_longest_ns.fetch_max(ns, Relaxed);
                if !keys.contains_key(&key) {
                    return Turn::Waited;
                }
                self.stats.timeouts.fetch_add(1, Relaxed);
            }
        }
        keys.entry(key.clone()).and_modify(|f| f.add(me)).or_insert_with(|| InFlight::new(me));
        Turn::Make(Some(Maker { flights: self, key, owner: me }))
    }

    #[cfg(test)]
    pub(crate) fn in_flight(&self) -> usize {
        self.keys.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

impl<K: Hash + Eq + Clone> Drop for Maker<'_, K> {
    fn drop(&mut self) {
        let finished = {
            let mut keys = self.flights.keys.lock().unwrap_or_else(|e| e.into_inner());
            let empty = keys.get_mut(&self.key).is_some_and(|flight| flight.remove(self.owner));
            if empty {
                keys.remove(&self.key);
            }
            empty
        };
        if finished {
            self.flights.done.notify_all();
        }
    }
}

pub(crate) type CopyKey = (u64, u64, usize, bool, bool);

pub(crate) fn copies() -> &'static Flights<CopyKey> {
    static F: OnceLock<Flights<CopyKey>> = OnceLock::new();
    F.get_or_init(|| Flights::new(Duration::from_millis(200)))
}

pub(crate) fn line() {
    static LINES: AtomicU64 = AtomicU64::new(0);
    if mode() == Mode::Off || LINES.fetch_add(1, Relaxed) % 5 != 4 {
        return;
    }
    let s = &copies().stats;
    let g = |a: &AtomicU64| a.load(Relaxed);
    let waits = g(&s.waits);
    tracing::info!(
        "one maker (LARP_ONE_MAKER={}) since the start: makes begun {}, would have waited {}, waited {} ({:.3} ms \
         mean, {:.3} ms longest), duplicate makes avoided {}, made after a wait {}, waits over 200 ms {}, nested {}, \
         copies made and lost {}",
        if mode() == Mode::On { "1" } else { "report" },
        g(&s.begun),
        g(&s.would_wait),
        waits,
        g(&s.wait_ns) as f64 / 1e6 / waits.max(1) as f64,
        g(&s.wait_longest_ns) as f64 / 1e6,
        g(&s.avoided),
        g(&s.made_after_wait),
        g(&s.timeouts),
        g(&s.nested),
        g(&s.lost),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::AtomicU32;
    use std::sync::{Arc, Barrier, RwLock};

    struct Table {
        flights: Flights<u32>,
        stored: RwLock<HashMap<u32, u64>>,
        creations: Vec<AtomicU32>,
        attempts: Vec<AtomicU32>,
        fail_first: Vec<AtomicU32>,
        lost: AtomicU32,
    }

    impl Table {
        fn new(keys: usize, wait_cap: Duration) -> Table {
            Table {
                flights: Flights::new(wait_cap),
                stored: RwLock::new(HashMap::new()),
                creations: (0..keys).map(|_| AtomicU32::new(0)).collect(),
                attempts: (0..keys).map(|_| AtomicU32::new(0)).collect(),
                fail_first: (0..keys).map(|_| AtomicU32::new(0)).collect(),
                lost: AtomicU32::new(0),
            }
        }

        fn lookup(&self, key: u32, mode: Mode, make_for: Duration) -> Option<u64> {
            let mut waited = false;
            loop {
                if let Some(v) = self.stored.read().unwrap().get(&key) {
                    self.flights.stats.note_found(waited);
                    return Some(*v);
                }
                let maker = match self.flights.turn(key, mode) {
                    Turn::Waited => {
                        waited = true;
                        continue;
                    }
                    Turn::Make(maker) => maker,
                };
                if maker.is_some() && self.stored.read().unwrap().contains_key(&key) {
                    self.flights.stats.note_found(true);
                    waited = false;
                    continue;
                }
                self.flights.stats.note_making(&mut waited);
                self.attempts[key as usize].fetch_add(1, Relaxed);
                std::thread::sleep(make_for);
                if self.fail_first[key as usize].fetch_update(Relaxed, Relaxed, |n| n.checked_sub(1)).is_ok() {
                    return None;
                }
                self.creations[key as usize].fetch_add(1, Relaxed);
                let made = u64::from(key) * 1000 + u64::from(self.creations[key as usize].load(Relaxed));
                let mut map = self.stored.write().unwrap();
                if let Some(v) = map.get(&key) {
                    self.lost.fetch_add(1, Relaxed);
                    return Some(*v);
                }
                map.insert(key, made);
                drop(map);
                drop(maker);
                return Some(made);
            }
        }
    }

    fn run_contended(mode: Mode, threads: usize, keys: u32, rounds: u32) -> Arc<Table> {
        let table = Arc::new(Table::new(keys as usize, Duration::from_millis(2000)));
        let start = Arc::new(Barrier::new(threads));
        let (tx, rx) = std::sync::mpsc::channel();
        let handles: Vec<_> = (0..threads)
            .map(|t| {
                let (table, start, tx) = (table.clone(), start.clone(), tx.clone());
                std::thread::spawn(move || {
                    start.wait();
                    for r in 0..rounds {
                        for k in 0..keys {
                            let key = (k + t as u32 + r) % keys;
                            assert!(table.lookup(key, mode, Duration::from_millis(3)).is_some());
                        }
                    }
                    tx.send(()).unwrap();
                })
            })
            .collect();
        drop(tx);
        for _ in 0..threads {
            rx.recv_timeout(Duration::from_secs(60)).expect("a thread deadlocked");
        }
        for h in handles {
            h.join().unwrap();
        }
        table
    }

    #[test]
    fn modes_parse() {
        assert_eq!(parse_mode(None), Mode::Off);
        assert_eq!(parse_mode(Some("0")), Mode::Off);
        assert_eq!(parse_mode(Some("junk")), Mode::Off);
        assert_eq!(parse_mode(Some("report")), Mode::Report);
        assert_eq!(parse_mode(Some(" 1 ")), Mode::On);
        assert_eq!(parse_mode(Some("on")), Mode::On);
    }

    #[test]
    fn sixteen_threads_make_each_contended_key_exactly_once() {
        let table = run_contended(Mode::On, 16, 24, 3);
        for (k, c) in table.creations.iter().enumerate() {
            assert_eq!(c.load(Relaxed), 1, "key {k}");
            assert_eq!(table.attempts[k].load(Relaxed), 1, "key {k}");
        }
        assert_eq!(table.lost.load(Relaxed), 0);
        assert_eq!(table.flights.in_flight(), 0);
        assert!(table.flights.stats.waits.load(Relaxed) > 0, "the threads really contended");
        assert_eq!(table.flights.stats.timeouts.load(Relaxed), 0);
    }

    #[test]
    fn positive_control_without_one_maker_the_same_load_makes_duplicates() {
        let table = run_contended(Mode::Off, 16, 24, 1);
        let attempts: u32 = table.attempts.iter().map(|a| a.load(Relaxed)).sum();
        assert!(attempts > 24, "16 threads racing on 24 keys made only {attempts} copies");
        assert!(table.lost.load(Relaxed) > 0);
    }

    #[test]
    fn report_mode_counts_but_never_waits() {
        let table = run_contended(Mode::Report, 16, 8, 1);
        let s = &table.flights.stats;
        assert!(s.would_wait.load(Relaxed) > 0);
        assert_eq!(s.waits.load(Relaxed), 0);
        assert_eq!(table.flights.in_flight(), 0);
    }

    #[test]
    fn a_failed_make_wakes_the_waiters_and_one_of_them_makes_it() {
        let table = Arc::new(Table::new(1, Duration::from_millis(2000)));
        table.fail_first[0].store(1, Relaxed);
        let start = Arc::new(Barrier::new(16));
        let handles: Vec<_> = (0..16)
            .map(|_| {
                let (table, start) = (table.clone(), start.clone());
                std::thread::spawn(move || {
                    start.wait();
                    let mut got = table.lookup(0, Mode::On, Duration::from_millis(20));
                    while got.is_none() {
                        got = table.lookup(0, Mode::On, Duration::from_millis(20));
                    }
                    got.unwrap()
                })
            })
            .collect();
        let values: Vec<u64> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert!(values.iter().all(|&v| v == values[0]), "{values:?}");
        assert_eq!(table.creations[0].load(Relaxed), 1);
        assert_eq!(table.attempts[0].load(Relaxed), 2, "the failed make and one retry");
        assert_eq!(table.flights.stats.timeouts.load(Relaxed), 0);
    }

    #[test]
    fn a_nested_ask_on_the_making_thread_does_not_wait_on_itself() {
        let flights: Flights<u32> = Flights::new(Duration::from_millis(2000));
        let outer = flights.turn(7, Mode::On);
        assert!(matches!(outer, Turn::Make(Some(_))));
        let began = Instant::now();
        let inner = flights.turn(7, Mode::On);
        assert!(matches!(inner, Turn::Make(None)));
        assert!(began.elapsed() < Duration::from_millis(100));
        assert_eq!(flights.stats.nested.load(Relaxed), 1);
        drop(inner);
        drop(outer);
        assert_eq!(flights.in_flight(), 0);
    }

    #[test]
    fn a_stuck_maker_releases_waiters_at_the_wait_cap() {
        let flights: Arc<Flights<u32>> = Arc::new(Flights::new(Duration::from_millis(50)));
        let held = flights.turn(1, Mode::On);
        let f = flights.clone();
        let waiter = std::thread::spawn(move || {
            let began = Instant::now();
            let turn = f.turn(1, Mode::On);
            let made = matches!(turn, Turn::Make(Some(_)));
            drop(turn);
            (made, began.elapsed())
        });
        let (made, waited) = waiter.join().unwrap();
        assert!(made, "after the cap the waiter makes it itself");
        assert!(waited >= Duration::from_millis(50) && waited < Duration::from_secs(2), "{waited:?}");
        assert_eq!(flights.stats.timeouts.load(Relaxed), 1);
        drop(held);
        assert_eq!(flights.in_flight(), 0);
    }

    #[test]
    fn second_maker_after_timeout_handles_nested_asks_and_first_maker_retry_waits() {
        let cap = Duration::from_millis(400);
        let flights: Arc<Flights<u32>> = Arc::new(Flights::new(cap));
        let first = flights.turn(9, Mode::On);
        assert!(matches!(first, Turn::Make(Some(_))));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (step_tx, step_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let f2 = flights.clone();
        let second = std::thread::spawn(move || {
            let turn = f2.turn(9, Mode::On);
            assert!(matches!(turn, Turn::Make(Some(_))), "timed out waiter becomes a second maker");
            ready_tx.send(()).unwrap();
            step_rx.recv().unwrap();
            let began = Instant::now();
            let nested = f2.turn(9, Mode::On);
            let elapsed = began.elapsed();
            assert!(matches!(nested, Turn::Make(None)), "active second maker nested ask must not self-wait");
            assert!(elapsed < cap / 2, "nested ask self-waited {elapsed:?}");
            release_rx.recv().unwrap();
            drop(turn);
        });
        ready_rx.recv().unwrap();
        assert_eq!(flights.stats.timeouts.load(Relaxed), 1);
        drop(first);
        step_tx.send(()).unwrap();
        // While `second` still holds its Maker, `this` thread is no longer an active maker and must wait, not take nested.
        let retry_flights = flights.clone();
        let watched = flights.clone();
        let release_soon = std::thread::spawn(move || {
            let began = Instant::now();
            while watched.stats.begun.load(Relaxed) < 4 {
                assert!(began.elapsed() < Duration::from_secs(10), "the nested ask and the retry never began");
                std::thread::yield_now();
            }
            std::thread::sleep(Duration::from_millis(50));
            release_tx.send(()).unwrap();
        });
        let retry = retry_flights.turn(9, Mode::On);
        assert!(matches!(retry, Turn::Waited), "retired first maker retrying must wait on active second maker");
        release_soon.join().unwrap();
        second.join().unwrap();
        assert_eq!(flights.stats.timeouts.load(Relaxed), 1, "nested ask must not trigger a second timeout");
        assert_eq!(flights.stats.nested.load(Relaxed), 1);
        assert_eq!(flights.in_flight(), 0);
    }

    #[test]
    fn failed_first_maker_counts_made_after_wait_and_exact_avoided() {
        let table = Arc::new(Table::new(1, Duration::from_millis(2000)));
        table.fail_first[0].store(1, Relaxed);
        let start = Arc::new(Barrier::new(8));
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let (table, start) = (table.clone(), start.clone());
                std::thread::spawn(move || {
                    start.wait();
                    table.lookup(0, Mode::On, Duration::from_millis(20))
                })
            })
            .collect();
        let results: Vec<Option<u64>> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(results.iter().filter(|r| r.is_none()).count(), 1, "the first maker failed once");
        assert_eq!(results.iter().filter(|r| r.is_some()).count(), 7, "all 7 waiters succeeded");
        assert_eq!(table.flights.stats.made_after_wait.load(Relaxed), 1, "one woken waiter had to make the copy");
        assert_eq!(table.flights.stats.avoided.load(Relaxed), 6, "the remaining 6 waiters avoided a duplicate make");
    }
}
