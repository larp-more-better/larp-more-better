use std::sync::Barrier;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub(crate) enum Read {
    Retry,
    Whole(u64),
    Torn,
}

#[derive(Debug, Default)]
pub(crate) struct Outcome {
    pub(crate) whole: u64,
    pub(crate) retried: u64,
    pub(crate) torn: u64,
    pub(crate) backwards: u64,
}

pub(crate) fn writer_iterations() -> u64 {
    if std::env::var("S2_BENCH").as_deref() == Ok("1") { 2_000_000 } else { 20_000 }
}

pub(crate) fn run(threads: usize, first: u64, last: u64, write: impl Fn(u64) + Sync, read: impl Fn() -> Read + Sync) -> Outcome {
    let readers = threads - 1;
    let done = AtomicBool::new(false);
    let start = Barrier::new(threads);
    let whole = AtomicU64::new(0);
    let retried = AtomicU64::new(0);
    let torn = AtomicU64::new(0);
    let backwards = AtomicU64::new(0);
    std::thread::scope(|scope| {
        for _ in 0..readers {
            scope.spawn(|| {
                start.wait();
                let (mut w, mut r, mut t, mut b, mut last) = (0u64, 0u64, 0u64, 0u64, 0u64);
                while !done.load(Ordering::Acquire) {
                    match read() {
                        Read::Retry => r += 1,
                        Read::Torn => t += 1,
                        Read::Whole(v) => {
                            w += 1;
                            if v < last {
                                b += 1;
                            }
                            last = v;
                        }
                    }
                }
                whole.fetch_add(w, Ordering::Relaxed);
                retried.fetch_add(r, Ordering::Relaxed);
                torn.fetch_add(t, Ordering::Relaxed);
                backwards.fetch_add(b, Ordering::Relaxed);
            });
        }
        start.wait();
        for v in first..=last {
            write(v);
        }
        done.store(true, Ordering::Release);
    });
    Outcome {
        whole: whole.into_inner(),
        retried: retried.into_inner(),
        torn: torn.into_inner(),
        backwards: backwards.into_inner(),
    }
}

pub(crate) fn check(name: &str, write: impl Fn(u64) + Sync + Copy, read: impl Fn() -> Read + Sync + Copy, unchecked: impl Fn() -> Read + Sync + Copy) {
    let iterations = writer_iterations();
    let mut next = 1;
    for threads in [8usize, 16] {
        let sound = run(threads, next, next + iterations - 1, write, read);
        next += iterations;
        println!("LITMUS {name} threads={threads} writer_iterations={iterations} readers={} {sound:?}", threads - 1);
        assert_eq!(sound.torn, 0, "{name}: a torn snapshot got through at {threads} threads");
        assert_eq!(sound.backwards, 0, "{name}: a reader saw an older snapshot after a newer one");
        assert!(sound.whole > 0, "{name}: no reader got a whole snapshot in {} retries", sound.retried);
        let control = run(threads, next, next + iterations - 1, write, unchecked);
        next += iterations;
        println!("LITMUS-CONTROL {name} threads={threads} writer_iterations={iterations} {control:?}");
        assert!(control.torn > 0, "{name}: the unchecked control never tore, so the litmus proves nothing at {threads} threads");
    }
}
