//! The title's `Sleep`, passed to the host with the call's place in the
//! title noted for the frame's waits (`larp_gpu::framewaits`): its
//! polls sleep where its render thread ends a frame and where one of its
//! pools has run out, and only the place tells those apart.
//!
//! `LARP_WAIT_SPIN_US` (and its live `LARP_LIVE_OPT_FILE` counterpart
//! `LARP-WAIT-SPIN`) lets title-imported non-alertable single-object waits poll
//! briefly before blocking. `W7-TRANSIENT-SLEEP-YIELD` replaces initial passes
//! of the graphics (`0x4B01`) and compute (`0x31CE3`) command transient-page
//! exhaustion `Sleep(1)` retry loops with a bounded short yield before falling
//! back to `Sleep(1)`.
#![allow(non_snake_case)]

use std::cell::Cell;
use std::hint::spin_loop;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HANDLE, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{
    SwitchToThread, WaitForSingleObject as host_wait_for_single_object,
    WaitForSingleObjectEx as host_wait_for_single_object_ex,
};

use crate::{HleModule, hle_export, runtime};

/// Graphics command transient-page allocator function `[0x49B0, 0x4B32)`
/// (`Sleep(1)` at `0x4B01`, return RVA `0x4B07`).
const GFX_TRANSIENT_PAGE_RVA: std::ops::Range<usize> = 0x49B0..0x4B32;
/// Compute command transient-page allocator function `[0x31B90, 0x31D22)`
/// (`Sleep(1)` at `0x31CE3`, return RVA `0x31CE9`).
const CS_TRANSIENT_PAGE_RVA: std::ops::Range<usize> = 0x31B90..0x31D22;
/// Max consecutive micro-yield passes before falling back to OS `Sleep(1)`.
const TRANSIENT_YIELD_MAX_PASSES: u8 = 8;
/// Max wall window of a transient micro-yield streak before OS `Sleep(1)`.
const TRANSIENT_YIELD_WINDOW: Duration = Duration::from_micros(250);
/// Reset threshold separating independent transient exhaustion bursts.
const TRANSIENT_BURST_RESET_GAP: Duration = Duration::from_millis(2);
/// Default spin window (`50 us`, per `docs/faq.md`) when enabled live via
/// `LARP_LIVE_OPT_FILE` (`LARP-WAIT-SPIN=1`) without a startup `LARP_WAIT_SPIN_US`.
const DEFAULT_LIVE_WAIT_SPIN_US: u32 = 50;

#[inline]
pub(crate) fn is_transient_page_sleep_rva(place: usize) -> bool {
    GFX_TRANSIENT_PAGE_RVA.contains(&place) || CS_TRANSIENT_PAGE_RVA.contains(&place)
}

#[derive(Clone, Copy)]
struct TransientBurst {
    place: usize,
    passes: u8,
    started: Instant,
    last: Instant,
}

thread_local! {
    static TRANSIENT_BURST: Cell<Option<TransientBurst>> = const { Cell::new(None) };
}

/// Decides whether a transient-page `Sleep(1)` pass should micro-yield (`true`)
/// or fall back to a blocking OS `Sleep(1)` (`false`).
fn should_micro_yield_transient(place: usize, now: Instant, state: &mut Option<TransientBurst>) -> bool {
    match state {
        Some(b)
            if b.place == place
                && now.saturating_duration_since(b.last) <= TRANSIENT_BURST_RESET_GAP =>
        {
            b.last = now;
            if b.passes < TRANSIENT_YIELD_MAX_PASSES
                && now.saturating_duration_since(b.started) < TRANSIENT_YIELD_WINDOW
            {
                b.passes += 1;
                true
            } else {
                // Reset after one real OS Sleep(1) so subsequent checks stay responsive
                // without ever starving the CPU on a long stall.
                *state = None;
                false
            }
        }
        _ => {
            *state = Some(TransientBurst {
                place,
                passes: 1,
                started: now,
                last: now,
            });
            true
        }
    }
}

/// `Sleep(ms)`: the return address is the place, and it is on the stack
/// only here, before any frame of ours.
#[unsafe(naked)]
extern "system" fn Sleep(_ms: u32) {
    core::arch::naked_asm!("mov rdx, [rsp]", "jmp {from}", from = sym sleep_from)
}

/// `Sleep(ms)` called from `caller`.
extern "system" fn sleep_from(ms: u32, caller: usize) {
    // An offset past the image's end is a caller above the title, and
    // reads as one.
    let place = runtime::main_image()
        .and_then(|base| caller.checked_sub(base))
        .unwrap_or(0);
    if ms == 1
        && is_transient_page_sleep_rva(place)
        && larp_core::opts::LiveCpuOpts::transient_sleep_yield()
    {
        let micro = TRANSIENT_BURST
            .try_with(|cell| {
                let mut cur = cell.get();
                let yes = should_micro_yield_transient(place, Instant::now(), &mut cur);
                cell.set(cur);
                yes
            })
            .unwrap_or(false);
        if micro {
            larp_core::engage::add(larp_core::engage::Engage::TransientSleepYielded);
            larp_gpu::framewaits::title_sleep(place, ms, || {
                for _ in 0..16 {
                    spin_loop();
                }
                // SAFETY: yields remainder of current quantum to ready threads on this LP.
                unsafe {
                    let _ = SwitchToThread();
                }
            });
            return;
        }
    }
    // SAFETY: plain wait.
    larp_gpu::framewaits::title_sleep(place, ms, || unsafe {
        windows_sys::Win32::System::Threading::Sleep(ms)
    });
}

/// Maximum spin window accepted from the environment. Longer windows
/// have already shown diminishing returns and can steal time from workers.
const MAX_WAIT_SPIN_US: u32 = 200;

/// Poll cadence while the title's wait is in its short spin window.
const WAIT_POLL_INTERVAL: Duration = Duration::from_micros(1);

/// Parse the opt-in spin window, keeping malformed values and unset values off.
fn parse_wait_spin_us(raw: Option<&str>) -> u32 {
    raw.and_then(|value| value.trim().parse::<u32>().ok())
        .unwrap_or(0)
        .min(MAX_WAIT_SPIN_US)
}

/// Configured boot spin window (`0` if unset at startup).
fn configured_boot_spin_us() -> u32 {
    static SPIN_US: OnceLock<u32> = OnceLock::new();
    *SPIN_US.get_or_init(|| {
        let raw = std::env::var("LARP_WAIT_SPIN_US").ok();
        let requested = raw
            .as_deref()
            .and_then(|value| value.trim().parse::<u32>().ok());
        let spin_us = parse_wait_spin_us(raw.as_deref());

        if let Some(requested) = requested {
            if requested > MAX_WAIT_SPIN_US {
                tracing::warn!(
                    requested_us = requested,
                    max_us = MAX_WAIT_SPIN_US,
                    "LARP_WAIT_SPIN_US was clamped"
                );
            }
        } else if raw.is_some() {
            tracing::warn!("invalid LARP_WAIT_SPIN_US; wait polling remains disabled");
        }

        if spin_us != 0 {
            tracing::info!(
                spin_us,
                "opt-in title wait polling enabled (non-alertable single-object waits)"
            );
        }
        spin_us
    })
}

/// Effective runtime spin window in microseconds (`< 1.5 ns` single relaxed load):
/// returns `0` when `LARP-WAIT-SPIN` is off, else the startup `LARP_WAIT_SPIN_US`
/// (`1..=200`) or `50 us` when toggled on live via `LARP_LIVE_OPT_FILE`.
#[inline]
fn effective_wait_spin_us() -> u32 {
    if !larp_core::opts::LiveCpuOpts::wait_spin() {
        return 0;
    }
    let boot = configured_boot_spin_us();
    if boot > 0 {
        boot
    } else {
        DEFAULT_LIVE_WAIT_SPIN_US
    }
}

/// Poll a waitable object briefly before making the requested blocking wait.
///
/// A zero-timeout wait is not a peek: if the object is signaled, the call
/// performs the normal acquisition/auto-reset and that result belongs to
/// the caller. Only WAIT_TIMEOUT is safe to retry. If the object is signaled
/// after the last poll, it remains signaled for the final blocking wait.
///
/// A finite timeout can be extended by the spin window plus one in-flight poll;
/// INFINITE remains infinite because internal WAIT_TIMEOUT results are never returned.
#[inline]
fn wait_with_spin(timeout_ms: u32, spin_us: u32, mut wait: impl FnMut(u32) -> u32) -> u32 {
    if timeout_ms == 0 || spin_us == 0 {
        return wait(timeout_ms);
    }

    let deadline = Instant::now() + Duration::from_micros(u64::from(spin_us));
    let mut first_poll = true;
    loop {
        if !first_poll && Instant::now() >= deadline {
            break;
        }
        first_poll = false;

        let result = wait(0);
        if result != WAIT_TIMEOUT {
            return result;
        }

        let now = Instant::now();
        if now >= deadline {
            break;
        }

        let next_poll = now + WAIT_POLL_INTERVAL;
        while {
            let now = Instant::now();
            now < next_poll && now < deadline
        } {
            spin_loop();
        }
    }

    wait(timeout_ms)
}

/// Alertable waits are passed straight through so APC delivery remains exactly
/// the host API's responsibility.
#[inline]
fn wait_ex_with_spin(
    timeout_ms: u32,
    spin_us: u32,
    alertable: i32,
    mut wait: impl FnMut(u32, i32) -> u32,
) -> u32 {
    if alertable != 0 {
        return wait(timeout_ms, alertable);
    }

    wait_with_spin(timeout_ms, spin_us, |timeout| wait(timeout, alertable))
}

/// The title's WaitForSingleObject, with the optional poll-before-block path.
extern "system" fn WaitForSingleObject(handle: HANDLE, timeout_ms: u32) -> u32 {
    wait_with_spin(timeout_ms, effective_wait_spin_us(), |timeout| unsafe {
        host_wait_for_single_object(handle, timeout)
    })
}

/// The title's WaitForSingleObjectEx; alertable waits are never polled.
extern "system" fn WaitForSingleObjectEx(handle: HANDLE, timeout_ms: u32, alertable: i32) -> u32 {
    wait_ex_with_spin(
        timeout_ms,
        effective_wait_spin_us(),
        alertable,
        |timeout, alertable| unsafe { host_wait_for_single_object_ex(handle, timeout, alertable) },
    )
}

pub(crate) fn module() -> HleModule {
    let mut exports = vec![hle_export!(Sleep)];
    // Install wait hooks when `LARP_WAIT_SPIN_US` is set, `LARP-WAIT-SPIN=1` is
    // active in `LARP_OPT_ACTIVE`, OR `LARP_LIVE_OPT_FILE` is configured for
    // in-boot `live-1s` hot-swapping. Plain default runs keep zero IAT detour.
    let live_armed = std::env::var_os(larp_core::opts::LIVE_FILE_ENV)
        .is_some_and(|v| !v.is_empty());
    if configured_boot_spin_us() != 0 || live_armed || larp_core::opts::LiveCpuOpts::wait_spin() {
        exports.push(hle_export!(WaitForSingleObject));
        exports.push(hle_export!(WaitForSingleObjectEx));
    }

    HleModule {
        name: "waits",
        dlls: &["kernel32.dll", "kernelbase.dll", "api-ms-win-core-synch-*"],
        exports,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, CreateMutexW, ReleaseMutex, SetEvent,
    };

    #[test]
    fn spin_setting_is_off_by_default_and_bounded() {
        assert_eq!(parse_wait_spin_us(None), 0);
        assert_eq!(parse_wait_spin_us(Some("0")), 0);
        assert_eq!(parse_wait_spin_us(Some(" 50 ")), 50);
        assert_eq!(parse_wait_spin_us(Some("200")), 200);
        assert_eq!(parse_wait_spin_us(Some("201")), MAX_WAIT_SPIN_US);
        assert_eq!(parse_wait_spin_us(Some("not-a-number")), 0);
    }

    #[test]
    fn transient_page_sleep_rvas_match_only_gfx_0x4b01_and_cs_0x31ce3_loops_and_cap_streak() {
        // Return RVAs after 6-byte `call qword ptr [rip + disp32]` at 0x4B01 and 0x31CE3:
        assert!(is_transient_page_sleep_rva(0x4B07));
        assert!(is_transient_page_sleep_rva(0x31CE9));
        // DirectStorage 0xE898D and general title sleeps must NOT match here:
        assert!(!is_transient_page_sleep_rva(0xE8993));
        assert!(!is_transient_page_sleep_rva(0));

        let t0 = Instant::now();
        let mut state = None;
        for pass in 1..=TRANSIENT_YIELD_MAX_PASSES {
            assert!(
                should_micro_yield_transient(0x4B07, t0 + Duration::from_micros(u64::from(pass) * 10), &mut state),
                "pass {pass} should micro-yield"
            );
        }
        // Pass 9 must fall back to OS Sleep(1) and clear burst state so long stalls never spin!
        assert!(!should_micro_yield_transient(
            0x4B07,
            t0 + Duration::from_micros(90),
            &mut state
        ));
        assert!(state.is_none());
    }

    #[test]
    fn signaled_poll_result_is_returned_without_a_second_wait() {
        let mut calls = Vec::new();
        let result = wait_with_spin(100, 50, |timeout| {
            calls.push(timeout);
            WAIT_OBJECT_0
        });

        assert_eq!(result, WAIT_OBJECT_0);
        assert_eq!(calls, [0]);
    }

    #[test]
    fn zero_timeout_is_not_extended_by_the_spin_window() {
        let mut calls = Vec::new();
        let result = wait_with_spin(0, 50, |timeout| {
            calls.push(timeout);
            WAIT_TIMEOUT
        });

        assert_eq!(result, WAIT_TIMEOUT);
        assert_eq!(calls, [0]);
    }

    #[test]
    fn disabled_spin_uses_the_original_timeout_once() {
        let mut calls = Vec::new();
        let result = wait_with_spin(17, 0, |timeout| {
            calls.push(timeout);
            WAIT_TIMEOUT
        });

        assert_eq!(result, WAIT_TIMEOUT);
        assert_eq!(calls, [17]);
    }

    #[test]
    fn final_wait_keeps_the_callers_original_timeout() {
        for original_timeout in [17, u32::MAX] {
            let mut calls = Vec::new();
            let result = wait_with_spin(original_timeout, 1, |timeout| {
                calls.push(timeout);
                if timeout == 0 {
                    WAIT_TIMEOUT
                } else {
                    WAIT_OBJECT_0
                }
            });

            assert_eq!(result, WAIT_OBJECT_0);
            assert_eq!(calls.first(), Some(&0));
            assert_eq!(calls.last(), Some(&original_timeout));
        }
    }

    #[test]
    fn non_timeout_statuses_are_returned_without_retrying() {
        for status in [0x80, u32::MAX] {
            let mut calls = 0;
            let result = wait_with_spin(17, 50, |_| {
                calls += 1;
                status
            });

            assert_eq!(result, status);
            assert_eq!(calls, 1);
        }
    }

    #[test]
    fn alertable_waits_bypass_polling() {
        let mut calls = Vec::new();
        let result = wait_ex_with_spin(17, 50, 1, |timeout, alertable| {
            calls.push((timeout, alertable));
            WAIT_TIMEOUT
        });

        assert_eq!(result, WAIT_TIMEOUT);
        assert_eq!(calls, [(17, 1)]);
    }

    #[test]
    fn auto_reset_event_poll_consumes_the_signal_exactly_once() {
        // SAFETY: create and close an event owned by this test.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        assert!(!event.is_null());
        // SAFETY: event is valid and owned by this test.
        assert_ne!(unsafe { SetEvent(event) }, 0);

        let result = wait_ex_with_spin(u32::MAX, 50, 0, |timeout, alertable| unsafe {
            host_wait_for_single_object_ex(event, timeout, alertable)
        });
        assert_eq!(result, WAIT_OBJECT_0);

        // The successful poll was the caller's wait and consumed the auto-reset
        // signal; it must not be consumed a second time.
        // SAFETY: event remains valid until CloseHandle below.
        assert_eq!(
            unsafe { host_wait_for_single_object(event, 0) },
            WAIT_TIMEOUT
        );
        // SAFETY: close the handle created above.
        assert_ne!(unsafe { CloseHandle(event) }, 0);
    }

    #[test]
    fn abandoned_mutex_result_is_returned_and_ownership_is_granted_once() {
        // SAFETY: create and close a mutex owned by this test.
        let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, std::ptr::null()) };
        assert!(!mutex.is_null());

        let mutex_handle = mutex as usize;
        let owner = std::thread::spawn(move || {
            // SAFETY: the parent keeps the mutex handle open until this thread joins.
            assert_eq!(
                unsafe { host_wait_for_single_object(mutex_handle as HANDLE, u32::MAX) },
                WAIT_OBJECT_0
            );
            // Exiting while owning the mutex deliberately makes it abandoned.
        });
        owner.join().expect("mutex owner thread");

        let mut calls = Vec::new();
        let result = wait_ex_with_spin(1_000, 50, 0, |timeout, alertable| {
            calls.push(timeout);
            // SAFETY: the mutex remains valid and is not owned by another thread.
            unsafe { host_wait_for_single_object_ex(mutex, timeout, alertable) }
        });

        assert_eq!(result, 0x80); // WAIT_ABANDONED_0
        assert_eq!(calls, [0]);
        // SAFETY: WAIT_ABANDONED granted ownership to this thread.
        assert_ne!(unsafe { ReleaseMutex(mutex) }, 0);
        // SAFETY: close the mutex created above.
        assert_ne!(unsafe { CloseHandle(mutex) }, 0);
    }

    #[test]
    fn signal_after_the_spin_window_is_seen_by_the_final_wait() {
        // SAFETY: create an event shared with the signaling test thread.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        assert!(!event.is_null());

        let signal_handle = event as usize;
        let signaler = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            // SAFETY: the parent keeps the event alive until this thread joins.
            assert_ne!(unsafe { SetEvent(signal_handle as HANDLE) }, 0);
        });

        let result = wait_ex_with_spin(1_000, 50, 0, |timeout, alertable| unsafe {
            host_wait_for_single_object_ex(event, timeout, alertable)
        });
        assert_eq!(result, WAIT_OBJECT_0);
        signaler.join().expect("event signaler thread");

        // SAFETY: close the handle created above after the signaler has joined.
        assert_ne!(unsafe { CloseHandle(event) }, 0);
    }
}
