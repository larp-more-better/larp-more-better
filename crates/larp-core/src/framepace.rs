use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

const SIXTIETH: Duration = Duration::from_micros(16_667);

/// The interval the frame clock ticks at for the interval the title `asked` for: `asked` itself, or with
/// `unlocked` the shorter of it and one frame of `cap` in whole microseconds rounded up. Never longer than `asked`.
pub fn interval(asked: Duration, cap: u32, unlocked: bool) -> Duration {
    if !unlocked || cap == 0 {
        return asked;
    }
    asked.min(Duration::from_micros(1_000_000_u64.div_ceil(u64::from(cap))))
}

/// What the frame clock runs by: the interval the title asked for last, the frame-rate cap and the interval made from both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pace {
    pub asked: Duration,
    pub cap: u32,
    pub interval: Duration,
}

#[derive(Clone, Copy, Debug)]
struct Clock {
    start: Instant,
    interval: Duration,
    first: u64,
    asked: Duration,
}

#[derive(Debug)]
struct State {
    cap: u32,
    clock: Option<Clock>,
}

impl State {
    fn restart(&mut self, asked: Duration, unlocked: bool, now: Instant, last: u64) -> Clock {
        let clock = Clock { start: now, interval: interval(asked, self.cap, unlocked), first: last, asked };
        self.clock = Some(clock);
        clock
    }

    fn pace(&self, unlocked: bool) -> Pace {
        match self.clock {
            Some(c) => Pace { asked: c.asked, cap: self.cap, interval: c.interval },
            None => Pace { asked: SIXTIETH, cap: self.cap, interval: interval(SIXTIETH, self.cap, unlocked) },
        }
    }
}

/// The frame clock: one lock holds the frame-rate cap, the interval the title asked for and the clock made from
/// them, so a change to either is made from the other's latest value. Ticks go on across restarts.
#[derive(Debug)]
pub struct Pacer {
    state: Mutex<State>,
}

impl Default for Pacer {
    fn default() -> Self {
        Self::new()
    }
}

impl Pacer {
    pub const fn new() -> Self {
        Pacer { state: Mutex::new(State { cap: 0, clock: None }) }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The title asked for a frame every `asked`: restarts the clock at `now()` after tick `last` and returns the
    /// interval it ticks at.
    pub fn ask(&self, asked: Duration, unlocked: impl FnOnce() -> bool, now: impl FnOnce() -> Instant, last: u64) -> Duration {
        self.state().restart(asked, unlocked(), now(), last).interval
    }

    /// Notes the frame-rate cap in frames a second (0 is none). A running clock whose interval the cap changes
    /// restarts at `now()` after tick `last`, keeping the interval asked, and its new pace is returned.
    pub fn set_cap(&self, cap: u32, unlocked: impl FnOnce() -> bool, now: impl FnOnce() -> Instant, last: u64) -> Option<Pace> {
        let mut state = self.state();
        let unlocked = unlocked();
        state.cap = cap;
        let clock = state.clock?;
        if interval(clock.asked, cap, unlocked) == clock.interval {
            return None;
        }
        state.restart(clock.asked, unlocked, now(), last);
        Some(state.pace(unlocked))
    }

    /// The next tick after `now()` and after tick `last`, and how long until it. A clock the title has not set an
    /// interval for starts here, at a sixtieth of a second paced by the cap.
    pub fn next_tick(&self, unlocked: impl FnOnce() -> bool, now: impl FnOnce() -> Instant, last: u64) -> (u64, Duration) {
        let mut state = self.state();
        let now = now();
        let unlocked = unlocked();
        let c = match state.clock {
            Some(c) if interval(c.asked, state.cap, unlocked) == c.interval => c,
            Some(c) => {
                // A live policy change starts a new interval without moving the
                // common event clock backwards for another event kind.
                let passed = now.saturating_duration_since(c.start).as_nanos() / c.interval.as_nanos().max(1);
                state.restart(c.asked, unlocked, now, last.max(c.first + passed as u64))
            }
            None => state.restart(SIXTIETH, unlocked, now, 0),
        };
        let elapsed = now.saturating_duration_since(c.start).as_nanos();
        let interval = c.interval.as_nanos().max(1);
        let tick = (c.first + (elapsed / interval + 1) as u64).max(last + 1);
        let at = u128::from(tick - c.first) * interval;
        (tick, Duration::from_nanos(at.saturating_sub(elapsed) as u64))
    }

    /// What the clock runs by now; before its first tick, what it will start by.
    pub fn pace(&self, unlocked: impl FnOnce() -> bool) -> Pace {
        self.state().pace(unlocked())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    const THIRTIETH: Duration = Duration::from_micros(33_333);
    const AT_240: Duration = Duration::from_micros(4_167);
    const AT_120: Duration = Duration::from_micros(8_334);

    fn pace(asked: Duration, cap: u32, interval: Duration) -> Pace {
        Pace { asked, cap, interval }
    }

    #[test]
    fn the_interval_asked_stands_while_locked() {
        for cap in [0, 30, 60, 120, 240, 1000] {
            assert_eq!(interval(SIXTIETH, cap, false), SIXTIETH, "{cap}");
        }
    }

    #[test]
    fn no_cap_leaves_the_interval_asked() {
        assert_eq!(interval(SIXTIETH, 0, true), SIXTIETH);
    }

    #[test]
    fn a_cap_above_the_interval_asked_shortens_it() {
        assert_eq!(interval(SIXTIETH, 240, true), AT_240);
        assert_eq!(interval(SIXTIETH, 120, true), AT_120);
        assert_eq!(interval(SIXTIETH, 144, true), Duration::from_micros(6_945));
        assert_eq!(interval(SIXTIETH, 1000, true), Duration::from_micros(1_000));
    }

    #[test]
    fn a_cap_at_or_under_the_interval_asked_changes_nothing() {
        assert_eq!(interval(SIXTIETH, 60, true), SIXTIETH);
        assert_eq!(interval(SIXTIETH, 40, true), SIXTIETH);
        assert_eq!(interval(SIXTIETH, 30, true), SIXTIETH);
        assert_eq!(interval(THIRTIETH, 30, true), THIRTIETH);
        assert_eq!(interval(Duration::from_micros(25_000), 40, true), Duration::from_micros(25_000));
    }

    #[test]
    fn the_interval_is_never_longer_than_asked() {
        for asked_us in [1_u64, 4_167, 8_333, 16_667, 25_000, 33_333, 100_000] {
            let asked = Duration::from_micros(asked_us);
            for cap in (0..=1000).chain([u32::MAX - 1, u32::MAX]) {
                for unlocked in [false, true] {
                    let made = interval(asked, cap, unlocked);
                    assert!(made <= asked && made >= Duration::from_micros(1), "{asked_us} {cap} {unlocked}");
                }
            }
        }
    }

    #[test]
    fn an_unlocked_240_cap_paces_more_than_sixty_frames_a_second() {
        let frames_a_second = 1.0 / interval(SIXTIETH, 240, true).as_secs_f64();
        assert!(frames_a_second > 239.0 && frames_a_second <= 240.0, "{frames_a_second}");
        assert!(1.0 / interval(SIXTIETH, 240, false).as_secs_f64() < 60.0);
    }

    #[test]
    fn a_cap_noted_before_the_first_wait_paces_the_first_clock() {
        let pacer = Pacer::new();
        let t0 = Instant::now();
        assert_eq!(pacer.set_cap(240, || true, || t0, 0), None);
        assert_eq!(pacer.pace(|| true), pace(SIXTIETH, 240, AT_240));
        assert_eq!(pacer.next_tick(|| true, || t0, 0), (1, AT_240));
        assert_eq!(pacer.pace(|| true), pace(SIXTIETH, 240, AT_240));
        assert_eq!(pacer.next_tick(|| true, || t0 + AT_240 * 3, 1), (4, AT_240));
    }

    #[test]
    fn the_first_clock_is_a_sixtieth_while_locked_or_uncapped() {
        let t0 = Instant::now();
        let locked = Pacer::new();
        assert_eq!(locked.set_cap(240, || false, || t0, 0), None);
        assert_eq!(locked.next_tick(|| false, || t0, 0), (1, SIXTIETH));
        assert_eq!(locked.pace(|| false), pace(SIXTIETH, 240, SIXTIETH));
        let uncapped = Pacer::new();
        assert_eq!(uncapped.next_tick(|| true, || t0, 0), (1, SIXTIETH));
        assert_eq!(uncapped.pace(|| true), pace(SIXTIETH, 0, SIXTIETH));
    }

    #[test]
    fn a_cap_change_keeps_the_interval_the_title_asked_last() {
        let pacer = Pacer::new();
        let t0 = Instant::now();
        assert_eq!(pacer.ask(SIXTIETH, || true, || t0, 0), SIXTIETH);
        assert_eq!(pacer.set_cap(240, || true, || t0, 0), Some(pace(SIXTIETH, 240, AT_240)));
        assert_eq!(pacer.ask(THIRTIETH, || true, || t0, 0), AT_240);
        assert_eq!(pacer.set_cap(120, || true, || t0, 0), Some(pace(THIRTIETH, 120, AT_120)));
        assert_eq!(pacer.set_cap(30, || true, || t0, 0), Some(pace(THIRTIETH, 30, THIRTIETH)));
        assert_eq!(pacer.set_cap(0, || true, || t0, 0), None);
        assert_eq!(pacer.pace(|| true), pace(THIRTIETH, 0, THIRTIETH));
    }

    #[test]
    fn the_cap_outlives_every_interval_the_title_asks_for() {
        let pacer = Pacer::new();
        let t0 = Instant::now();
        pacer.set_cap(240, || true, || t0, 0);
        for asked_us in [16_667_u64, 33_333, 8_333, 16_667, 2_000, 16_667] {
            let asked = Duration::from_micros(asked_us);
            let made = pacer.ask(asked, || true, || t0, 0);
            assert_eq!(made, asked.min(AT_240), "{asked_us}");
            assert_eq!(pacer.pace(|| true), pace(asked, 240, made), "{asked_us}");
        }
    }

    #[test]
    fn noting_the_same_cap_again_leaves_the_clock_running() {
        let pacer = Pacer::new();
        let t0 = Instant::now();
        pacer.ask(SIXTIETH, || true, || t0, 0);
        pacer.set_cap(240, || true, || t0, 0);
        let later = t0 + Duration::from_micros(10_000);
        let before = pacer.next_tick(|| true, || later, 0);
        assert_eq!(before, (3, Duration::from_micros(2_501)));
        assert_eq!(pacer.set_cap(240, || true, || later, 9), None);
        assert_eq!(pacer.next_tick(|| true, || later, 0), before);
    }

    #[test]
    fn a_locked_clock_never_restarts_on_a_cap() {
        let pacer = Pacer::new();
        let t0 = Instant::now();
        assert_eq!(pacer.ask(SIXTIETH, || false, || t0, 0), SIXTIETH);
        let later = t0 + Duration::from_micros(40_000);
        let before = pacer.next_tick(|| false, || later, 0);
        for cap in [240, 30, 0, 1000, 60] {
            assert_eq!(pacer.set_cap(cap, || false, || later, 9), None, "{cap}");
            assert_eq!(pacer.pace(|| false), pace(SIXTIETH, cap, SIXTIETH), "{cap}");
            assert_eq!(pacer.next_tick(|| false, || later, 0), before, "{cap}");
        }
    }

    #[test]
    fn ticks_go_on_across_a_restart() {
        let pacer = Pacer::new();
        let t0 = Instant::now();
        pacer.ask(SIXTIETH, || true, || t0, 0);
        assert_eq!(pacer.next_tick(|| true, || t0 + Duration::from_micros(50_000), 0), (3, Duration::from_micros(1)));
        let t1 = t0 + Duration::from_micros(60_000);
        assert_eq!(pacer.set_cap(240, || true, || t1, 7), Some(pace(SIXTIETH, 240, AT_240)));
        assert_eq!(pacer.next_tick(|| true, || t1, 7), (8, AT_240));
        assert_eq!(pacer.next_tick(|| true, || t1, 11), (12, AT_240 * 5));
    }

    #[test]
    fn a_wait_whose_time_was_read_before_a_restart_takes_the_first_tick() {
        let pacer = Pacer::new();
        let t0 = Instant::now();
        pacer.ask(SIXTIETH, || true, || t0 + Duration::from_micros(500), 0);
        assert_eq!(pacer.next_tick(|| true, || t0, 0), (1, SIXTIETH));
    }

    #[test]
    fn live_policy_retunes_a_running_clock_in_both_directions() {
        let pacer = Pacer::new();
        let t0 = Instant::now();
        pacer.set_cap(240, || false, || t0, 0);
        let mut unlocked = false;
        pacer.ask(THIRTIETH, || unlocked, || t0, 0);
        let t1 = t0 + THIRTIETH * 3;
        assert_eq!(pacer.next_tick(|| unlocked, || t1, 0), (4, THIRTIETH));
        unlocked = true;
        assert_eq!(pacer.next_tick(|| unlocked, || t1, 0), (4, AT_240));
        assert_eq!(pacer.pace(|| unlocked).interval, AT_240);
        let t2 = t1 + AT_240 * 5;
        unlocked = false;
        assert_eq!(pacer.next_tick(|| unlocked, || t2, 4), (9, THIRTIETH));
        assert_eq!(pacer.pace(|| unlocked).interval, THIRTIETH);
    }

    #[test]
    fn concurrent_asks_and_caps_keep_the_clock_made_from_both() {
        const ROUNDS: u64 = 20_000;
        const CAPS: [u32; 5] = [240, 0, 120, 60, 1000];
        for _ in 0..8 {
            let pacer = Arc::new(Pacer::new());
            let done = Arc::new(AtomicBool::new(false));
            let asker = {
                let pacer = Arc::clone(&pacer);
                std::thread::spawn(move || {
                    for i in 0..ROUNDS {
                        pacer.ask(Duration::from_micros(20_000 + i), || true, Instant::now, i);
                    }
                })
            };
            let capper = {
                let pacer = Arc::clone(&pacer);
                std::thread::spawn(move || {
                    for i in 0..ROUNDS {
                        pacer.set_cap(CAPS[i as usize % CAPS.len()], || true, Instant::now, i);
                    }
                })
            };
            let watcher = {
                let pacer = Arc::clone(&pacer);
                let done = Arc::clone(&done);
                std::thread::spawn(move || {
                    let mut asked_before = Duration::ZERO;
                    while !done.load(Ordering::Relaxed) {
                        let seen = pacer.pace(|| true);
                        assert_eq!(seen.interval, interval(seen.asked, seen.cap, true), "{seen:?}");
                        assert!(seen.asked >= asked_before, "{seen:?} after {asked_before:?}");
                        asked_before = seen.asked;
                        pacer.next_tick(|| true, Instant::now, 0);
                    }
                })
            };
            asker.join().unwrap();
            capper.join().unwrap();
            done.store(true, Ordering::Relaxed);
            watcher.join().unwrap();
            let last_asked = Duration::from_micros(20_000 + ROUNDS - 1);
            let last_cap = CAPS[(ROUNDS as usize - 1) % CAPS.len()];
            assert_eq!(pacer.pace(|| true), pace(last_asked, last_cap, interval(last_asked, last_cap, true)));
        }
    }
}
