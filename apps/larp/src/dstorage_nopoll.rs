//! Default-off `W5-DSTORAGE-NOPOLL` hook (`78c7b21`): bounded spin -> yield -> Sleep(1).

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use larp_game::dstorage_nopoll::{self as defs, Backoff, NOPOLL_OPT, Wait};
use larp_loader::guard::read_bytes;

static SLEEP: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static BACKOFF: Cell<Backoff> = const { Cell::new(Backoff::new()) };
}

fn now_ns() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

fn enabled() -> bool {
    larp_core::opts::enabled(NOPOLL_OPT, false)
        || std::env::var("LARP_DSTORAGE_NOPOLL")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "on"))
}

fn armed() -> bool {
    enabled() || std::env::var_os(larp_core::opts::LIVE_FILE_ENV).is_some_and(|v| !v.is_empty())
}

fn next_wait(backoff: &mut Backoff, now: u64, on: bool) -> Wait {
    if on { backoff.next(now) } else { Wait::Sleep }
}

extern "system" fn polled_sleep(ms: u32) {
    let mut backoff = BACKOFF.with(Cell::get);
    match next_wait(&mut backoff, now_ns(), larp_core::opts::LiveCpuOpts::dstorage_nopoll()) {
        Wait::Spin(n) => (0..n).for_each(|_| std::hint::spin_loop()),
        Wait::Yield => std::thread::yield_now(),
        Wait::Sleep => {
            // SAFETY: `SLEEP` holds the title's verified `Sleep` thunk address.
            let sleep: extern "system" fn(u32) =
                unsafe { std::mem::transmute(SLEEP.load(Ordering::Acquire)) };
            sleep(ms);
        }
    }
    backoff.returned(now_ns());
    BACKOFF.with(|b| b.set(backoff));
}

pub fn install(blake3_hex: &str, base: usize) {
    if !armed() {
        return;
    }
    if larp_game::identify(blake3_hex).is_none() {
        tracing::warn!("{NOPOLL_OPT}: off: unsupported title build");
        return;
    }
    let reader = |rva: usize, len: usize| -> Option<Vec<u8>> {
        let mut out = vec![0u8; len];
        read_bytes(base.checked_add(rva)?, &mut out).then_some(out)
    };
    if let Err(rva) = defs::verified(reader, &[defs::NOPOLL_LOOP, defs::SLEEP_THUNK]) {
        tracing::warn!("{NOPOLL_OPT}: off: title+{rva:#x} bytes mismatch");
        return;
    }
    SLEEP.store(base + defs::SLEEP_THUNK.rva, Ordering::Release);
    now_ns();
    // SAFETY: verified call site bytes above; target is our `polled_sleep`.
    match unsafe {
        larp_loader::call_site(
            base + defs::NOPOLL_CALL,
            &defs::NOPOLL_CALL_BYTES,
            polled_sleep as *const () as usize,
        )
    } {
        Ok(()) => tracing::info!(
            "{NOPOLL_OPT}: on, DirectStorage wait spins {} us, yields to {} us, then sleeps",
            defs::SPIN_NS / 1000,
            defs::YIELD_NS / 1000
        ),
        Err(e) => tracing::warn!("{NOPOLL_OPT}: off: title+{:#x}: {e}", defs::NOPOLL_CALL),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_live_off_window_forwards_every_poll_to_the_title_sleep() {
        let mut backoff = Backoff::new();
        assert_eq!(next_wait(&mut backoff, 0, false), Wait::Sleep);
        assert_eq!(next_wait(&mut backoff, 1_000, false), Wait::Sleep);
        assert!(matches!(next_wait(&mut backoff, 2_000, true), Wait::Spin(_)));
    }
}
