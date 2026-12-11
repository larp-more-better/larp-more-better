use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering::Acquire, Ordering::Release};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;

use windows::Win32::Foundation::E_UNEXPECTED;

const MASTER: &str = "LARP_W10_ZERO_STALL";
const MOST_TEXTURE_WORKERS: usize = 8;
const ZERO_STALL_TEXTURE_WORKERS: usize = 4;

fn parse_toggle(value: Option<&str>) -> Option<bool> {
    let v = value?.trim();
    if ["1", "on", "true", "yes"]
        .iter()
        .any(|t| v.eq_ignore_ascii_case(t))
    {
        Some(true)
    } else if ["0", "off", "false", "no"]
        .iter()
        .any(|t| v.eq_ignore_ascii_case(t))
    {
        Some(false)
    } else {
        None
    }
}

fn resolve(sub: Option<&str>, master: Option<&str>) -> bool {
    parse_toggle(sub)
        .or_else(|| parse_toggle(master))
        .unwrap_or(false)
}

fn toggle(cell: &OnceLock<bool>, var: &str) -> bool {
    *cell.get_or_init(|| {
        let on = resolve(
            std::env::var(var).ok().as_deref(),
            std::env::var(MASTER).ok().as_deref(),
        );
        tracing::info!(on, "zero-stall: {var}");
        on
    })
}

pub(crate) fn stage_sweep_incremental() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    toggle(&ON, "LARP_STAGE_SWEEP_INCREMENTAL")
}

pub(crate) fn async_housekeeping() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    toggle(&ON, "LARP_ASYNC_HOUSEKEEPING")
}

pub(crate) fn submit_async() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    toggle(&ON, "LARP_SUBMIT_ASYNC")
}

fn texture_workers_from(value: Option<&str>, master: Option<&str>) -> usize {
    match value.map(str::trim).and_then(|v| v.parse::<usize>().ok()) {
        Some(n) => n.clamp(1, MOST_TEXTURE_WORKERS),
        None if parse_toggle(master) == Some(true) => ZERO_STALL_TEXTURE_WORKERS,
        None => 1,
    }
}

pub(crate) fn texture_workers() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        let n = texture_workers_from(
            std::env::var("LARP_TEXTURE_WORKERS").ok().as_deref(),
            std::env::var(MASTER).ok().as_deref(),
        );
        tracing::info!(workers = n, "zero-stall: LARP_TEXTURE_WORKERS");
        n
    })
}

pub(crate) fn consult_toggles() {
    let _ = (
        stage_sweep_incremental(),
        async_housekeeping(),
        submit_async(),
        texture_workers(),
    );
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(windows)]
fn set_priority(priority: windows::Win32::System::Threading::THREAD_PRIORITY) {
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), priority) };
}

pub(crate) const LET_GO_IDLE: u32 = 1;
pub(crate) const MEMORY_LINE: u32 = 2;

#[derive(Default)]
struct ChoreState {
    pending: u32,
    running: bool,
    stop: bool,
}

pub(crate) struct Chores {
    state: Mutex<ChoreState>,
    wake: Condvar,
    idle: Condvar,
}

impl Chores {
    pub(crate) const fn new() -> Self {
        Chores {
            state: Mutex::new(ChoreState {
                pending: 0,
                running: false,
                stop: false,
            }),
            wake: Condvar::new(),
            idle: Condvar::new(),
        }
    }

    pub(crate) fn nudge(&self, chore: u32) -> bool {
        let mut state = lock(&self.state);
        if state.stop {
            return false;
        }
        state.pending |= chore;
        drop(state);
        self.wake.notify_one();
        true
    }

    pub(crate) fn work(&self, run: impl Fn(u32)) {
        loop {
            let chores = {
                let mut state = lock(&self.state);
                while state.pending == 0 && !state.stop {
                    state = self.wake.wait(state).unwrap_or_else(|e| e.into_inner());
                }
                if state.pending == 0 {
                    return;
                }
                state.running = true;
                std::mem::take(&mut state.pending)
            };
            if catch_unwind(AssertUnwindSafe(|| run(chores))).is_err() {
                tracing::warn!(chores, "zero-stall: a housekeeping chore panicked");
            }
            lock(&self.state).running = false;
            self.idle.notify_all();
        }
    }

    #[cfg(test)]
    pub(crate) fn settle(&self) {
        let mut state = lock(&self.state);
        while (state.pending != 0 && !state.stop) || state.running {
            state = self.idle.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    pub(crate) fn stop(&self) {
        lock(&self.state).stop = true;
        self.wake.notify_all();
    }

    pub(crate) fn is_stopped(&self) -> bool {
        lock(&self.state).stop
    }
}

static CHORES: Chores = Chores::new();
static HOUSEKEEPER: Mutex<Keeper> = Mutex::new(Keeper::Unstarted);

enum Keeper {
    Unstarted,
    Running(JoinHandle<()>),
    Gone,
}

fn start_housekeeper(
    chores: &Chores,
    keeper: &Mutex<Keeper>,
    spawn: impl FnOnce() -> std::io::Result<JoinHandle<()>>,
) -> bool {
    let mut keeper = lock(keeper);
    if matches!(*keeper, Keeper::Unstarted) && !chores.is_stopped() {
        *keeper = match spawn() {
            Ok(handle) => Keeper::Running(handle),
            Err(e) => {
                tracing::warn!(
                    "zero-stall: no housekeeping thread, chores stay on the calling thread: {e}"
                );
                Keeper::Gone
            }
        };
    }
    matches!(*keeper, Keeper::Running(_))
}

fn stop_housekeeper(chores: &Chores, keeper: &Mutex<Keeper>) {
    let thread = {
        let mut keeper = lock(keeper);
        chores.stop();
        std::mem::replace(&mut *keeper, Keeper::Gone)
    };
    if let Keeper::Running(handle) = thread {
        let _ = handle.join();
    }
}

fn do_chores(chores: u32) {
    if chores & LET_GO_IDLE != 0 {
        crate::shadow::let_go_idle_chunked();
    }
    if chores & MEMORY_LINE != 0 {
        crate::shadow::write_memory_line_chunked();
    }
}

fn housekeeper_running() -> bool {
    start_housekeeper(&CHORES, &HOUSEKEEPER, || {
        std::thread::Builder::new()
            .name("larp-reaper-housekeep".into())
            .spawn(|| {
                #[cfg(windows)]
                set_priority(windows::Win32::System::Threading::THREAD_PRIORITY_BELOW_NORMAL);
                CHORES.work(do_chores);
            })
    })
}

pub(crate) fn housekeep(chore: u32) -> bool {
    async_housekeeping() && housekeeper_running() && CHORES.nudge(chore)
}

pub(crate) type Job = Box<dyn FnOnce() -> windows::core::Result<()> + Send>;

const RING_MOST: usize = 256;

struct RingState {
    jobs: VecDeque<Job>,
    queued: u64,
    ran: u64,
    failed: Option<windows::core::Error>,
    stop: bool,
}

pub(crate) struct Ring {
    state: Mutex<RingState>,
    more: Condvar,
    ran: Condvar,
}

impl Ring {
    pub(crate) const fn new() -> Self {
        Ring {
            state: Mutex::new(RingState {
                jobs: VecDeque::new(),
                queued: 0,
                ran: 0,
                failed: None,
                stop: false,
            }),
            more: Condvar::new(),
            ran: Condvar::new(),
        }
    }

    fn wait_ran<'a>(
        &self,
        mut state: MutexGuard<'a, RingState>,
        upto: u64,
    ) -> MutexGuard<'a, RingState> {
        while state.ran < upto {
            state = self.ran.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state
    }

    pub(crate) fn push(&self, job: Job) -> windows::core::Result<()> {
        let mut state = lock(&self.state);
        loop {
            if let Some(e) = &state.failed {
                return Err(e.clone());
            }
            if state.stop {
                let upto = state.queued;
                let state = self.wait_ran(state, upto);
                if let Some(e) = &state.failed {
                    return Err(e.clone());
                }
                drop(state);
                return job();
            }
            if state.jobs.len() < RING_MOST {
                break;
            }
            state = self.ran.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state.jobs.push_back(job);
        state.queued += 1;
        drop(state);
        self.more.notify_one();
        Ok(())
    }

    pub(crate) fn flush(&self) -> windows::core::Result<()> {
        let state = lock(&self.state);
        let upto = state.queued;
        let state = self.wait_ran(state, upto);
        state.failed.clone().map_or(Ok(()), Err)
    }

    pub(crate) fn work(&self) {
        loop {
            let (job, failed) = {
                let mut state = lock(&self.state);
                while state.jobs.is_empty() && !state.stop {
                    state = self.more.wait(state).unwrap_or_else(|e| e.into_inner());
                }
                match state.jobs.pop_front() {
                    Some(job) => (job, state.failed.is_some()),
                    None => return,
                }
            };
            let result = if failed {
                drop(job);
                Ok(())
            } else {
                catch_unwind(AssertUnwindSafe(job)).unwrap_or_else(|_| Err(E_UNEXPECTED.into()))
            };
            let mut state = lock(&self.state);
            state.ran += 1;
            if let Err(e) = result
                && state.failed.is_none()
            {
                tracing::error!(
                    "zero-stall: a queued submission failed ({e}); later submissions report it"
                );
                state.failed = Some(e);
            }
            drop(state);
            self.ran.notify_all();
        }
    }

    pub(crate) fn stop(&self) {
        lock(&self.state).stop = true;
        self.more.notify_all();
        self.ran.notify_all();
    }
}

pub(crate) trait Submitter {
    fn queued(&self) -> bool;
    fn later(&self, job: Job) -> Result<windows::core::Result<()>, Job>;
    fn flush(&self) -> windows::core::Result<()>;
}

pub(crate) struct SubmitThread;

impl Submitter for SubmitThread {
    fn queued(&self) -> bool {
        submit_async()
    }

    fn later(&self, job: Job) -> Result<windows::core::Result<()>, Job> {
        submit_later(job)
    }

    fn flush(&self) -> windows::core::Result<()> {
        flush_submits()
    }
}

static RING: Ring = Ring::new();
static SUBMITTER: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);
static SUBMITTER_UP: AtomicBool = AtomicBool::new(false);

fn submitter_running() -> bool {
    static STARTED: OnceLock<bool> = OnceLock::new();
    *STARTED.get_or_init(|| {
        let spawned = std::thread::Builder::new()
            .name("larp-submit".into())
            .spawn(|| {
                #[cfg(windows)]
                set_priority(windows::Win32::System::Threading::THREAD_PRIORITY_HIGHEST);
                RING.work();
            });
        match spawned {
            Ok(handle) => {
                *lock(&SUBMITTER) = Some(handle);
                SUBMITTER_UP.store(true, Release);
                true
            }
            Err(e) => {
                tracing::warn!(
                    "zero-stall: no submit thread, submissions stay on the calling thread: {e}"
                );
                false
            }
        }
    })
}

pub(crate) fn submit_later(job: Job) -> Result<windows::core::Result<()>, Job> {
    if submit_async() && submitter_running() {
        Ok(RING.push(job))
    } else {
        Err(job)
    }
}

pub(crate) fn flush_submits() -> windows::core::Result<()> {
    if SUBMITTER_UP.load(Acquire) {
        RING.flush()
    } else {
        Ok(())
    }
}

pub(crate) fn flush_before(what: &str) {
    if let Err(e) = flush_submits() {
        tracing::warn!("{what}: a queued submission failed before it ({e})");
    }
}

pub(crate) fn shutdown() {
    let flushed = flush_submits();
    RING.stop();
    if let Some(handle) = lock(&SUBMITTER).take() {
        let _ = handle.join();
    }
    stop_housekeeper(&CHORES, &HOUSEKEEPER);
    let [inline, waited, handed_back] = crate::texevents::inline_detile_counts();
    tracing::info!(
        texture_workers = texture_workers(),
        inline_detile_fallbacks = inline,
        inline_detile_waits = waited,
        over_bound_handbacks = handed_back,
        submit_async = submit_async(),
        submit_error = flushed.err().map(|e| e.to_string()),
        "zero-stall shutdown summary"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};

    #[test]
    fn toggles_are_off_unless_set_and_a_sub_toggle_overrides_the_master() {
        assert!(!resolve(None, None));
        assert!(resolve(None, Some("1")));
        assert!(!resolve(Some("0"), Some("1")));
        assert!(resolve(Some("on"), None));
        assert!(!resolve(Some("junk"), Some(" off ")));
        assert!(resolve(Some(" "), Some("yes")));
    }

    #[test]
    fn texture_workers_default_to_one_and_four_under_the_master() {
        assert_eq!(texture_workers_from(None, None), 1);
        assert_eq!(texture_workers_from(None, Some("1")), 4);
        assert_eq!(texture_workers_from(Some("2"), Some("1")), 2);
        assert_eq!(texture_workers_from(Some("1"), Some("1")), 1);
        assert_eq!(texture_workers_from(Some("0"), None), 1);
        assert_eq!(texture_workers_from(Some("64"), None), MOST_TEXTURE_WORKERS);
        assert_eq!(texture_workers_from(Some("x"), None), 1);
    }

    fn spawn_ring(ring: &Arc<Ring>) -> JoinHandle<()> {
        let ring = ring.clone();
        std::thread::spawn(move || ring.work())
    }

    #[test]
    fn the_ring_runs_jobs_in_push_order_across_threads_under_a_shared_lock() {
        let ring = Arc::new(Ring::new());
        let worker = spawn_ring(&ring);
        let order = Arc::new(Mutex::new(Vec::new()));
        let next = Arc::new(Mutex::new(0u64));
        let pushers: Vec<_> = (0..4)
            .map(|_| {
                let (ring, order, next) = (ring.clone(), order.clone(), next.clone());
                std::thread::spawn(move || {
                    for _ in 0..500 {
                        let mut n = lock(&next);
                        let mine = *n;
                        *n += 1;
                        let order = order.clone();
                        ring.push(Box::new(move || {
                            lock(&order).push(mine);
                            Ok(())
                        }))
                        .expect("push");
                    }
                })
            })
            .collect();
        for p in pushers {
            p.join().expect("pusher");
        }
        ring.flush().expect("flush");
        let ran = lock(&order).clone();
        assert_eq!(ran, (0..2000).collect::<Vec<u64>>());
        ring.stop();
        worker.join().expect("worker");
    }

    #[test]
    fn a_flush_returns_only_after_every_job_pushed_before_it_ran() {
        let ring = Arc::new(Ring::new());
        let worker = spawn_ring(&ring);
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let done = Arc::new(AtomicU64::new(0));
        {
            let gate = gate.clone();
            ring.push(Box::new(move || {
                let (open, cv) = &*gate;
                let mut open = lock(open);
                while !*open {
                    open = cv.wait(open).unwrap();
                }
                Ok(())
            }))
            .expect("push");
        }
        for _ in 0..10 {
            let done = done.clone();
            ring.push(Box::new(move || {
                done.fetch_add(1, SeqCst);
                Ok(())
            }))
            .expect("push");
        }
        let flusher = {
            let (ring, done) = (ring.clone(), done.clone());
            std::thread::spawn(move || {
                ring.flush().expect("flush");
                done.load(SeqCst)
            })
        };
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(
            !flusher.is_finished(),
            "flush returned while a job pushed before it was still queued"
        );
        *lock(&gate.0) = true;
        gate.1.notify_all();
        assert_eq!(flusher.join().expect("flusher"), 10);
        ring.stop();
        worker.join().expect("worker");
    }

    #[test]
    fn a_failed_job_is_reported_by_later_pushes_and_flushes_without_hanging() {
        let ring = Arc::new(Ring::new());
        let worker = spawn_ring(&ring);
        ring.push(Box::new(|| Err(windows::Win32::Foundation::E_FAIL.into())))
            .expect("push");
        ring.push(Box::new(|| panic!("a queued job panicked"))).ok();
        assert!(ring.flush().is_err());
        assert!(ring.push(Box::new(|| Ok(()))).is_err());
        ring.stop();
        worker.join().expect("worker");
    }

    #[test]
    fn a_stopped_ring_drains_what_was_queued_then_runs_pushes_inline_in_order() {
        let ring = Arc::new(Ring::new());
        let worker = spawn_ring(&ring);
        let order = Arc::new(Mutex::new(Vec::new()));
        for i in 0..50u32 {
            let order = order.clone();
            ring.push(Box::new(move || {
                lock(&order).push(i);
                Ok(())
            }))
            .expect("push");
        }
        ring.stop();
        let late = order.clone();
        ring.push(Box::new(move || {
            lock(&late).push(50);
            Ok(())
        }))
        .expect("inline push");
        worker.join().expect("worker");
        assert_eq!(*lock(&order), (0..=50).collect::<Vec<u32>>());
        ring.flush().expect("flush after stop");
    }

    type Gate = Arc<(Mutex<bool>, Condvar)>;

    fn push_gate(ring: &Ring) -> (Gate, std::sync::mpsc::Receiver<()>) {
        push_gate_ending(ring, Ok(()))
    }

    fn push_gate_ending(
        ring: &Ring,
        ends: windows::core::Result<()>,
    ) -> (Gate, std::sync::mpsc::Receiver<()>) {
        let gate: Gate = Arc::new((Mutex::new(false), Condvar::new()));
        let (started, held) = std::sync::mpsc::channel();
        let shut = gate.clone();
        ring.push(Box::new(move || {
            started.send(()).expect("gate started");
            let (open, cv) = &*shut;
            let mut open = lock(open);
            while !*open {
                open = cv.wait(open).unwrap();
            }
            ends
        }))
        .expect("push gate");
        (gate, held)
    }

    fn open_gate(gate: &Gate) {
        *lock(&gate.0) = true;
        gate.1.notify_all();
    }

    #[test]
    fn a_push_held_by_a_full_ring_runs_inline_after_the_stop_drains_the_worker() {
        let ring = Arc::new(Ring::new());
        let worker = spawn_ring(&ring);
        let (gate, held) = push_gate(&ring);
        held.recv().expect("the worker holds the gate");
        let ran = Arc::new(Mutex::new(Vec::new()));
        let record = |i: usize| {
            let ran = ran.clone();
            Box::new(move || {
                lock(&ran).push((i, std::thread::current().id()));
                Ok(())
            }) as Job
        };
        for i in 0..RING_MOST {
            ring.push(record(i)).expect("fill the ring");
        }
        let pusher = {
            let (ring, late) = (ring.clone(), record(RING_MOST));
            std::thread::spawn(move || ring.push(late).map(|()| std::thread::current().id()))
        };
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!pusher.is_finished(), "a push into a full ring returned before there was room");
        ring.stop();
        open_gate(&gate);
        worker.join().expect("worker");
        let pusher = pusher.join().expect("pusher").expect("push after the stop");
        let (flushed, flush) = std::sync::mpsc::channel();
        let flusher = ring.clone();
        std::thread::spawn(move || flushed.send(flusher.flush()));
        flush
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("a flush after the stop never returned")
            .expect("flush");
        let ran = lock(&ran).clone();
        assert_eq!(ran.iter().map(|&(i, _)| i).collect::<Vec<_>>(), (0..=RING_MOST).collect::<Vec<_>>());
        assert_eq!(ran[RING_MOST].1, pusher, "the held push went to a stopping worker instead of running inline");
    }

    #[test]
    fn a_push_waiting_on_a_stopped_ring_returns_a_failure_that_lands_while_it_waits() {
        let ring = Arc::new(Ring::new());
        let worker = spawn_ring(&ring);
        let (gate, held) = push_gate_ending(&ring, Err(windows::Win32::Foundation::E_FAIL.into()));
        held.recv().expect("the worker holds the failing job");
        ring.stop();
        let ran = Arc::new(AtomicU64::new(0));
        let (pushing, about_to_push) = std::sync::mpsc::channel();
        let pusher = {
            let (ring, ran) = (ring.clone(), ran.clone());
            std::thread::spawn(move || {
                pushing.send(()).expect("about to push");
                ring.push(Box::new(move || {
                    ran.fetch_add(1, SeqCst);
                    Ok(())
                }))
            })
        };
        about_to_push.recv().expect("the pusher started");
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            !pusher.is_finished(),
            "a push on a stopped ring returned before the job ahead of it finished"
        );
        open_gate(&gate);
        worker.join().expect("worker");
        assert!(
            pusher.join().expect("pusher").is_err(),
            "a push on a stopped ring missed a failure that landed while it waited"
        );
        assert_eq!(
            ran.load(SeqCst),
            0,
            "a push on a stopped ring ran its job inline after the ring had failed"
        );
    }

    #[test]
    fn jobs_queued_behind_a_failed_job_are_dropped_without_running() {
        let ring = Arc::new(Ring::new());
        let worker = spawn_ring(&ring);
        let (gate, _held) = push_gate(&ring);
        ring.push(Box::new(|| Err(windows::Win32::Foundation::E_FAIL.into())))
            .expect("push the failing job");
        let ran = Arc::new(AtomicU64::new(0));
        for _ in 0..3 {
            let ran = ran.clone();
            ring.push(Box::new(move || {
                ran.fetch_add(1, SeqCst);
                Ok(())
            }))
            .expect("push behind the failing job");
        }
        open_gate(&gate);
        assert!(ring.flush().is_err());
        assert_eq!(ran.load(SeqCst), 0, "a job queued behind a failed one still ran");
        assert_eq!(Arc::strong_count(&ran), 1, "a skipped job was never dropped");
        ring.stop();
        worker.join().expect("worker");
    }

    #[test]
    fn a_stopped_housekeeper_says_so_and_takes_no_chores() {
        let chores = Chores::new();
        assert!(!chores.is_stopped());
        chores.stop();
        assert!(chores.is_stopped());
        assert!(!chores.nudge(LET_GO_IDLE));
    }

    #[test]
    fn a_housekeeper_starting_across_a_stop_is_joined_and_none_starts_after_it() {
        let chores = Arc::new(Chores::new());
        let keeper = Arc::new(Mutex::new(Keeper::Unstarted));
        let exited = Arc::new(AtomicBool::new(false));
        let (spawning, in_spawn) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let starter = {
            let (chores, keeper, exited) = (chores.clone(), keeper.clone(), exited.clone());
            std::thread::spawn(move || {
                let work = chores.clone();
                start_housekeeper(&chores, &keeper, move || {
                    spawning.send(()).expect("spawning");
                    released.recv().expect("released");
                    Ok(std::thread::spawn(move || {
                        work.work(|_| {});
                        exited.store(true, SeqCst);
                    }))
                })
            })
        };
        in_spawn.recv().expect("the starter is spawning");
        let (stopped, stop_done) = std::sync::mpsc::channel();
        let stopper = {
            let (chores, keeper, exited) = (chores.clone(), keeper.clone(), exited.clone());
            std::thread::spawn(move || {
                stop_housekeeper(&chores, &keeper);
                stopped.send(exited.load(SeqCst)).expect("stopped");
            })
        };
        assert!(
            stop_done
                .recv_timeout(std::time::Duration::from_millis(200))
                .is_err(),
            "the stop finished while a housekeeper was still being spawned"
        );
        release.send(()).expect("release the spawn");
        assert!(
            starter.join().expect("starter"),
            "the housekeeper never started"
        );
        assert!(
            stop_done.recv().expect("the stop finished"),
            "the stop returned before the housekeeper thread exited"
        );
        stopper.join().expect("stopper");
        assert!(
            matches!(*lock(&keeper), Keeper::Gone),
            "a housekeeper handle was left behind after the stop"
        );
        let started_after = start_housekeeper(&chores, &keeper, || {
            panic!("a housekeeper spawned after the stop")
        });
        assert!(
            !started_after,
            "a stopped housekeeper reports itself running"
        );
    }

    #[test]
    fn chores_run_off_the_caller_coalesce_and_drain_before_stop() {
        let chores = Arc::new(Chores::new());
        let ran = Arc::new(Mutex::new(Vec::new()));
        let caller = std::thread::current().id();
        let worker = {
            let (chores, ran) = (chores.clone(), ran.clone());
            std::thread::spawn(move || {
                chores.work(|c| {
                    assert_ne!(std::thread::current().id(), caller);
                    lock(&ran).push(c);
                })
            })
        };
        assert!(chores.nudge(LET_GO_IDLE));
        chores.settle();
        assert!(chores.nudge(MEMORY_LINE));
        assert!(chores.nudge(LET_GO_IDLE));
        chores.settle();
        chores.stop();
        worker.join().expect("worker");
        assert!(
            !chores.nudge(LET_GO_IDLE),
            "a stopped housekeeper takes no chores"
        );
        let ran = lock(&ran).clone();
        assert_eq!(ran.iter().fold(0, |a, c| a | c), LET_GO_IDLE | MEMORY_LINE);
        assert_eq!(ran.iter().filter(|&&c| c & LET_GO_IDLE != 0).count(), 2);
        assert_eq!(ran.iter().filter(|&&c| c & MEMORY_LINE != 0).count(), 1);
    }

    #[test]
    fn a_stopped_housekeeper_still_runs_what_was_asked_before_the_stop() {
        let chores = Chores::new();
        assert!(chores.nudge(LET_GO_IDLE));
        assert!(chores.nudge(MEMORY_LINE));
        chores.stop();
        let ran = Mutex::new(Vec::new());
        chores.work(|c| lock(&ran).push(c));
        assert_eq!(*lock(&ran), [LET_GO_IDLE | MEMORY_LINE]);
    }
}
