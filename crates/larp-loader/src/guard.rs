//! SEH-guarded calls into title functions and readable-page probes.
//!
//! Follows the x64 SEH stub approach of `0x000NULL/vicehook` (MIT) and
//! `VIctory-xmem` PR #554 (`GPL-3.0-or-later`) so an exception inside a
//! script-native handler stops the benchmark route instead of tearing down the
//! process.

use std::sync::atomic::{AtomicUsize, Ordering};

use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, EXCEPTION_RECORD, RtlUnwindEx};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery,
};

static LAST_FAULT_AT: AtomicUsize = AtomicUsize::new(0);

/// Exception caught during a [`guarded_call`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallFault {
    pub code: u32,
    pub address: usize,
}

std::arch::global_asm!(
    ".globl larp_route_guard",
    ".globl larp_route_landing",
    ".def larp_route_guard",
    ".scl 2",
    ".type 32",
    ".endef",
    ".seh_proc larp_route_guard",
    "larp_route_guard:",
    "push rbx",
    ".seh_pushreg rbx",
    "sub rsp, 32",
    ".seh_stackalloc 32",
    ".seh_endprologue",
    ".seh_handler larp_route_except, @except",
    "mov rbx, r9",
    "mov rax, rcx",
    "mov rcx, rdx",
    "mov rdx, r8",
    "call rax",
    "mov qword ptr [rbx], rax",
    "xor eax, eax",
    "larp_route_landing:",
    "add rsp, 32",
    "pop rbx",
    "ret",
    ".seh_endproc",
);

unsafe extern "system" {
    fn larp_route_guard(f: usize, a: usize, b: usize, out: *mut u64) -> u32;
    fn larp_route_landing();
}

#[unsafe(no_mangle)]
unsafe extern "system" fn larp_route_except(
    record: *mut EXCEPTION_RECORD,
    frame: *mut core::ffi::c_void,
    context: *mut CONTEXT,
    _dispatcher: *mut core::ffi::c_void,
) -> i32 {
    const UNWIND_FLAGS: u32 = 0x66;
    // SAFETY: `record` is supplied by the Windows exception dispatcher.
    let (flags, code, at) = unsafe {
        (
            (*record).ExceptionFlags,
            (*record).ExceptionCode as u32,
            (*record).ExceptionAddress as usize,
        )
    };
    if flags & UNWIND_FLAGS != 0 {
        return 1; // ExceptionContinueSearch
    }
    LAST_FAULT_AT.store(at, Ordering::Relaxed);
    // SAFETY: unwinds to `larp_route_guard`'s establisher `frame` and resumes
    // at `larp_route_landing` with `code` in `rax`. Does not return.
    unsafe {
        RtlUnwindEx(
            frame,
            larp_route_landing as *const core::ffi::c_void,
            record,
            code as usize as *const core::ffi::c_void,
            context,
            std::ptr::null(),
        );
    }
    1
}

/// Calls `f(a, b)` under an x64 SEH handler, returning its `rax` or the
/// exception code and faulting address.
///
/// # Safety
/// `f` must be callable with the Windows x64 ABI taking two integer/pointer
/// arguments `(rcx = a, rdx = b)`.
pub unsafe fn guarded_call(f: usize, a: usize, b: usize) -> Result<u64, CallFault> {
    let mut out = 0u64;
    // SAFETY: forwarded by caller; `out` lives across the call.
    match unsafe { larp_route_guard(f, a, b, &mut out) } {
        0 => Ok(out),
        code => Err(CallFault {
            code,
            address: LAST_FAULT_AT.load(Ordering::Relaxed),
        }),
    }
}

/// True when `[at, at + len)` lies entirely in committed, readable, non-guard
/// pages.
pub fn readable(at: usize, len: usize) -> bool {
    if len == 0 {
        return true;
    }
    let Some(end) = at.checked_add(len).filter(|_| at >= 0x1_0000) else {
        return false;
    };
    let mut page = at & !0xfff;
    while page < end {
        // SAFETY: plain POD struct; zeroed initialization is valid.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: queries virtual memory metadata for `page` into `info`.
        let got = unsafe {
            VirtualQuery(
                page as *const _,
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if got == 0
            || info.State != MEM_COMMIT
            || info.Protect & (PAGE_GUARD | PAGE_NOACCESS) != 0
            || info.Protect & 0xee == 0
        {
            return false;
        }
        let region_end = (info.BaseAddress as usize).saturating_add(info.RegionSize);
        page = region_end.max(page.saturating_add(0x1000));
    }
    true
}

/// Reads an unaligned `T` from `at` if the range is committed and readable.
pub fn read_unaligned<T: Copy>(at: usize) -> Option<T> {
    // SAFETY: `readable` verified `[at, at + size_of::<T>())` is committed and readable.
    readable(at, size_of::<T>()).then(|| unsafe { (at as *const T).read_unaligned() })
}

/// Copies `out.len()` bytes from `at` if the range is committed and readable.
pub fn read_bytes(at: usize, out: &mut [u8]) -> bool {
    if !readable(at, out.len()) {
        return false;
    }
    // SAFETY: `readable` verified `[at, at + out.len())` is committed and readable,
    // and `out` is a unique mutable slice on the Rust side.
    unsafe { std::ptr::copy_nonoverlapping(at as *const u8, out.as_mut_ptr(), out.len()) };
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catches_access_violation_and_returns_value_when_clean() {
        unsafe extern "system" fn ok_fn(a: usize, b: usize) -> u64 {
            (a + b) as u64
        }
        unsafe extern "system" fn fault_fn(_: usize, _: usize) -> u64 {
            // SAFETY: intentionally dereferences an unmapped low address under SEH test.
            unsafe { std::ptr::read_volatile(std::ptr::without_provenance::<u64>(8)) }
        }
        // SAFETY: `ok_fn` and `fault_fn` match the 2-arg `extern "system"` ABI.
        let clean = unsafe { guarded_call(ok_fn as *const () as usize, 19, 23) };
        assert_eq!(clean, Ok(42));
        // SAFETY: `fault_fn` faults deliberately to exercise `larp_route_guard`.
        let caught = unsafe { guarded_call(fault_fn as *const () as usize, 0, 0) };
        assert!(caught.is_err());
    }
}
