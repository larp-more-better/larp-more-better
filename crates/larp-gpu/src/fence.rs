//! Fences: a 64-bit value and the events waiting for it. Nothing runs on a
//! GPU yet, so only signals (the title's, later our queues') move one.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::object::{self, E_NOTIMPL, FENCE, HRESULT, Iid, Object, S_OK, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

pub(crate) const FENCE_IIDS: [Iid; 4] = [
    guid(
        0x0a753dcf,
        0xc4d8,
        0x4b91,
        [0xad, 0xf6, 0xbe, 0x5a, 0x60, 0xd9, 0x5a, 0x76],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
struct Fence {
    object: Object,
    /// Titles also read it straight from memory, at the fence's GPU
    /// address.
    value: AtomicU64,
    flags: u32,
    /// Events to set once the value reaches theirs (handles as integers).
    waiters: Mutex<Vec<(u64, usize)>>,
}

fn fence<'a>(this: This) -> &'a Fence {
    // SAFETY: called from fence methods only.
    unsafe { &*this.cast::<Fence>() }
}

pub(crate) extern "system" fn create(
    _: This,
    initial: u64,
    flags: u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    tracing::debug!(initial, flags, "fence: made");
    let fence = Box::new(Fence {
        object: Object::new(&FUNCTIONS),
        value: AtomicU64::new(initial),
        flags,
        waiters: Mutex::new(Vec::new()),
    });
    object::hand_out(FENCE, fence, iid, &FENCE_IIDS, out)
}

fn set_event(event: usize) {
    // SAFETY: the title passed an event handle.
    unsafe { windows_sys::Win32::System::Threading::SetEvent(event as *mut c_void) };
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        FENCE,
        iid,
        object::is(iid, &FENCE_IIDS).then_some(this),
        out,
    )
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Fence>(this)
}

/// An owned COM reference to a [`Fence`], keeping it alive while a queue holds
/// a wait or signal (or a deferred late signal) against it even if the title
/// releases its own reference first.
pub(crate) struct FenceRef(usize);

impl FenceRef {
    /// Retains an additional COM reference to `this` (a live [`Fence`]).
    pub(crate) fn retain(this: This) -> Self {
        object::add_ref(this);
        Self(this as usize)
    }

    pub(crate) fn as_this(&self) -> This {
        self.0 as This
    }

    pub(crate) fn addr(&self) -> usize {
        self.0
    }
}

impl Drop for FenceRef {
    fn drop(&mut self) {
        release(self.as_this());
    }
}
/// The title's call: the value.
extern "system" fn completed(this: This) -> u64 {
    let _zone = larp_tracy::zone_fine!("fence: completed value");
    fence(this).value.load(Ordering::Acquire)
}
/// The value, for the layer's own looks.
pub(crate) fn value(this: This) -> u64 {
    fence(this).value.load(Ordering::Acquire)
}
extern "system" fn set_event_on_completion(this: This, value: u64, event: *mut c_void) -> HRESULT {
    let _zone = larp_tracy::zone!("fence: SetEventOnCompletion");
    let fence = fence(this);
    let mut waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
    if fence.value.load(Ordering::Acquire) >= value {
        if !event.is_null() {
            set_event(event as usize);
        }
        return S_OK;
    }
    if event.is_null() {
        // With submissions sent to the card and not waited for
        // (`crate::host::late`) the signal may be behind them: they are
        // settled, which sets it.
        if crate::host::late() {
            drop(waiters);
            crate::host::settle_for_fence();
            if fence.value.load(Ordering::Acquire) >= value {
                return S_OK;
            }
            tracing::warn!(value, "fence: a blocking wait (no event) is not implemented; refused");
            return E_NOTIMPL;
        }
        // shortcut: a null event means "block until reached"; nothing can
        // reach it while no GPU work runs, so fail instead of hanging.
        tracing::warn!(value, "fence: a blocking wait (no event) is not implemented; refused");
        return E_NOTIMPL;
    }
    waiters.push((value, event as usize));
    #[cfg(feature = "diagnostics")]
    crate::copystat::fence_asked(event as usize);
    S_OK
}
/// Moves the fence to `value` and sets the events that waited for it.
pub(crate) fn set(this: This, value: u64) {
    let fence = fence(this);
    let mut waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
    let effective = fence.value.fetch_max(value, Ordering::AcqRel).max(value);
    crate::framewaits::reached(this as usize, effective);
    waiters.retain(|&(wanted, event)| {
        let reached = wanted <= effective;
        if reached {
            set_event(event);
            #[cfg(feature = "diagnostics")]
            crate::copystat::fence_set(event);
        }
        !reached
    });
}
pub(crate) extern "system" fn signal(this: This, value: u64) -> HRESULT {
    set(this, value);
    // A queue may have waited for it: what it held runs now.
    crate::queue::release_held(false, crate::queue::Releaser::Fence);
    S_OK
}

extern "system" fn creation_flags(this: This) -> u32 {
    fence(this).flags
}
/// Where the value lives (GPU addresses are CPU addresses).
extern "system" fn gpu_address(this: This) -> u64 {
    (&raw const fence(this).value) as u64
}

/// IUnknown 3, object 4, device child 1, fence 3, fence 1 (2, a console
/// one among them).
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<FENCE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    f[8] = completed as *const (); // 0x40
    f[9] = set_event_on_completion as *const (); // 0x48
    f[10] = signal as *const (); // 0x50
    f[11] = creation_flags as *const (); // 0x58
    f[12] = gpu_address as *const (); // 0x60
    Table(f)
};

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

    fn make_fence(initial: u64) -> This {
        let mut out: This = std::ptr::null();
        assert_eq!(create(std::ptr::null(), initial, 0, &FENCE_IIDS[0], &mut out), S_OK);
        out
    }

    fn event(manual: bool) -> *mut c_void {
        let ev = unsafe { CreateEventW(std::ptr::null(), i32::from(manual), 0, std::ptr::null()) };
        assert!(!ev.is_null());
        ev
    }

    fn fired(ev: *mut c_void) -> bool {
        unsafe { WaitForSingleObject(ev, 0) == WAIT_OBJECT_0 }
    }

    fn close(ev: *mut c_void) {
        unsafe { CloseHandle(ev) };
    }

    #[test]
    fn set_never_regresses_and_fires_waiter_exactly_once() {
        let f = make_fence(0);
        let ev = event(false);
        assert_eq!(set_event_on_completion(f, 6, ev), S_OK);
        assert!(!fired(ev));
        set(f, 6);
        assert_eq!(unsafe { WaitForSingleObject(ev, 1000) }, WAIT_OBJECT_0);
        assert_eq!((completed(f), value(f)), (6, 6));
        set(f, 5);
        assert_eq!((completed(f), value(f)), (6, 6));
        assert_eq!(unsafe { WaitForSingleObject(ev, 0) }, WAIT_TIMEOUT);
        close(ev);
        assert_eq!(release(f), 0);
    }

    #[test]
    fn a_wait_registered_after_a_smaller_late_signal_sees_the_larger_value() {
        let f = make_fence(0);
        set(f, 9);
        set(f, 4);
        let ev = event(true);
        assert_eq!(set_event_on_completion(f, 8, ev), S_OK);
        assert!(fired(ev));
        close(ev);
        assert_eq!(release(f), 0);
    }

    #[test]
    fn two_queues_signalling_out_of_order_only_ever_advance_and_fire_every_waiter() {
        const PER_QUEUE: u64 = 20_000;
        const WAITERS: u64 = 16;
        for round in 0..8u64 {
            let f = make_fence(0) as usize;
            let events: Vec<usize> = (1..=WAITERS)
                .map(|i| {
                    let ev = event(true);
                    assert_eq!(set_event_on_completion(f as This, i * 2 * PER_QUEUE / WAITERS, ev), S_OK);
                    ev as usize
                })
                .collect();
            let queues: Vec<_> = [0u64, 1]
                .into_iter()
                .map(|q| {
                    std::thread::spawn(move || {
                        let mut last = 0;
                        for k in 1..=PER_QUEUE {
                            let v = if (k + q + round) % 2 == 0 { 2 * k } else { 2 * k - 1 };
                            set(f as This, v);
                            let now = value(f as This);
                            assert!(now >= last && now >= v, "value went from {last} to {now} after a signal of {v}");
                            last = now;
                        }
                    })
                })
                .collect();
            for q in queues {
                q.join().unwrap();
            }
            assert_eq!(value(f as This), 2 * PER_QUEUE);
            for ev in events {
                assert!(fired(ev as *mut c_void));
                close(ev as *mut c_void);
            }
            assert!(fence(f as This).waiters.lock().unwrap().is_empty());
            assert_eq!(release(f as This), 0);
        }
    }
}
