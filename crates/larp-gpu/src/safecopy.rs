//! Reads of title memory in place, without a call into the system (x86_64
//! builds), where we know the pages are readable before touching them.
//!
//! A refresh reads title memory through the kernel
//! (`crate::host::copy_mapped`, `ReadProcessMemory` of our own process) so
//! that a page that is not there (the runtime remapping it, a streamed
//! texture's missing mips) makes the read fail instead of faulting. That is
//! a system call per range: 19,592 a frame in the refresh phase of one run,
//! 75.9 ms with their bytes, and under Wine each one also takes the lock
//! over the process's memory map.
//!
//! Here the bytes are copied by one `rep movsb`, only where the source is
//! known readable from our own notes, decided before the copy
//! (`crate::watch::read_only_why`): every 64 KiB block of the range is
//! view memory we made read-only ourselves and the runtime has not remapped
//! since, and the copy runs while the runtime cannot remap it
//! (`crate::watch::title_memory_reading_now`). Only into memory of ours
//! (`crate::host::read_to`). Anything else (write-watched heaps, whose
//! protection is the title's; blocks open for writing; memory that is no
//! title memory, such as the thread stack beside title memory that one run
//! read through its guard page) goes through the kernel, as before.
//!
//! Two kinds of memory are read in place with the guards not asked:
//! - a range that lies whole in one of the title's heaps committed at their
//!   reservation, the write-combined heap and the coherent heaps
//!   (`crate::regions::in_committed_heap`), with nothing asked at all: the
//!   title makes each with one call that reserves and commits it readable
//!   and writable, the runtime answers the call with plain committed memory
//!   and maps no view into it (`larp_hle`, `XMemVirtualAlloc`), the
//!   title has no call that changes a protection, and it frees them only as
//!   it ends. Buffer objects' and taken buffers' bytes are read from them
//!   at every close of a lock;
//! - a range that views the runtime mapped show whole
//!   (`crate::titleviews::shown`), asked while the mapping holds still, for
//!   every reader ([`read`] says why such a view is readable).
//!
//! A vectored handler stays as a backstop: an access violation or in-page
//! error at the routine's one copy instruction sends the thread to the
//! failure return, and the kernel then reads the range. The reads above
//! expect none; one reader relies on it ([`copy_known`] of memory that
//! may be gone). Guard pages and stack overflows are not taken.

#[cfg(target_arch = "x86_64")]
std::arch::global_asm!(
    ".section .text,\"xr\"",
    ".p2align 4",
    ".globl larp_read_in_place",
    ".def larp_read_in_place; .scl 2; .type 32; .endef",
    ".seh_proc larp_read_in_place",
    "larp_read_in_place:",
    "push rdi",
    ".seh_pushreg rdi",
    "push rsi",
    ".seh_pushreg rsi",
    ".seh_endprologue",
    "mov rdi, rcx",
    "mov rsi, rdx",
    "mov rcx, r8",
    ".globl larp_read_in_place_at",
    "larp_read_in_place_at:",
    "rep movsb",
    "xor eax, eax",
    "pop rsi",
    "pop rdi",
    "ret",
    ".globl larp_read_in_place_fault",
    "larp_read_in_place_fault:",
    "mov eax, 1",
    "pop rsi",
    "pop rdi",
    "ret",
    ".seh_endproc",
);


#[cfg(target_arch = "x86_64")]
std::arch::global_asm!(
    ".section .text,\"xr\"",
    ".p2align 4",
    ".globl larp_read_in_place_v",
    ".def larp_read_in_place_v; .scl 2; .type 32; .endef",
    ".seh_proc larp_read_in_place_v",
    "larp_read_in_place_v:",
    ".seh_endprologue",
    ".globl larp_read_in_place_v_start",
    "larp_read_in_place_v_start:",
    "cmp r8, 32",
    "jae .Lv_32",
    "cmp r8, 16",
    "jae .Lv_16",
    "cmp r8, 8",
    "jae .Lv_8",
    "cmp r8, 4",
    "jae .Lv_4",
    "test r8, r8",
    "jz larp_read_in_place_v_end",
    "movzx eax, byte ptr [rdx]",
    "movzx r9d, byte ptr [rdx + r8 - 1]",
    "mov r10, r8",
    "shr r10, 1",
    "movzx r11d, byte ptr [rdx + r10]",
    "mov byte ptr [rcx], al",
    "mov byte ptr [rcx + r10], r11b",
    "mov byte ptr [rcx + r8 - 1], r9b",
    "jmp larp_read_in_place_v_end",
    ".Lv_4:",
    "mov eax, dword ptr [rdx]",
    "mov r9d, dword ptr [rdx + r8 - 4]",
    "mov dword ptr [rcx], eax",
    "mov dword ptr [rcx + r8 - 4], r9d",
    "jmp larp_read_in_place_v_end",
    ".Lv_8:",
    "mov rax, qword ptr [rdx]",
    "mov r9, qword ptr [rdx + r8 - 8]",
    "mov qword ptr [rcx], rax",
    "mov qword ptr [rcx + r8 - 8], r9",
    "jmp larp_read_in_place_v_end",
    ".Lv_16:",
    "vmovdqu xmm0, xmmword ptr [rdx]",
    "vmovdqu xmm1, xmmword ptr [rdx + r8 - 16]",
    "vmovdqu xmmword ptr [rcx], xmm0",
    "vmovdqu xmmword ptr [rcx + r8 - 16], xmm1",
    "jmp larp_read_in_place_v_end",
    ".Lv_32:",
    "cmp r8, 64",
    "ja .Lv_loop",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovdqu ymm1, ymmword ptr [rdx + r8 - 32]",
    "vmovdqu ymmword ptr [rcx], ymm0",
    "vmovdqu ymmword ptr [rcx + r8 - 32], ymm1",
    "jmp larp_read_in_place_v_end",
    ".p2align 4",
    ".Lv_loop:",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovdqu ymm1, ymmword ptr [rdx + 32]",
    "vmovdqu ymmword ptr [rcx], ymm0",
    "vmovdqu ymmword ptr [rcx + 32], ymm1",
    "add rdx, 64",
    "add rcx, 64",
    "sub r8, 64",
    "cmp r8, 64",
    "ja .Lv_loop",
    "vmovdqu ymm0, ymmword ptr [rdx + r8 - 64]",
    "vmovdqu ymm1, ymmword ptr [rdx + r8 - 32]",
    "vmovdqu ymmword ptr [rcx + r8 - 64], ymm0",
    "vmovdqu ymmword ptr [rcx + r8 - 32], ymm1",
    ".globl larp_read_in_place_v_end",
    "larp_read_in_place_v_end:",
    "vzeroupper",
    "xor eax, eax",
    "ret",
    ".globl larp_read_in_place_v_fault",
    "larp_read_in_place_v_fault:",
    "vzeroupper",
    "mov eax, 1",
    "ret",
    ".seh_endproc",
);

#[cfg(target_arch = "x86_64")]
unsafe extern "C" {
    /// Copies `len` bytes from `src` to `dst`; 0 if done, 1 if a page
    /// faulted (part of `dst` may be written).
    fn larp_read_in_place(dst: *mut u8, src: *const u8, len: usize) -> u32;
    /// The copy instruction, and where a fault in it goes on.
    static larp_read_in_place_at: u8;
    static larp_read_in_place_fault: u8;
    /// The same copy in 32-byte vector loads and stores for disjoint
    /// ranges, touching only `rax`, `rcx`, `rdx`, `r8`-`r11`, `ymm0` and
    /// `ymm1`. Every load and store lies in `[_start, _end)`; a fault
    /// there goes on at `_fault`.
    fn larp_read_in_place_v(dst: *mut u8, src: *const u8, len: usize) -> u32;
    static larp_read_in_place_v_start: u8;
    static larp_read_in_place_v_end: u8;
    static larp_read_in_place_v_fault: u8;
}

const FAST_ID: &str = "W6-SAFECOPY-FAST";
static TIMED_VMCALLS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Reads `W6-SAFECOPY-FAST` and `LARP_TIMED_VMCALLS` at startup. With
/// the switch on, calls are timed only if `LARP_TIMED_VMCALLS=1`.
pub(crate) fn consult() {
    larp_core::opts::enabled(FAST_ID, true);
    TIMED_VMCALLS.store(larp_core::opts::env_on("LARP_TIMED_VMCALLS"), std::sync::atomic::Ordering::Relaxed);
}

/// Whether memory-map calls and the fed heap's lock are timed.
#[inline]
pub(crate) fn timing() -> bool {
    TIMED_VMCALLS.load(std::sync::atomic::Ordering::Relaxed) || !fast_now()
}

#[inline]
fn fast_now() -> bool {
    larp_core::opts::LiveCpuOpts::safecopy_fast()
}

fn disjoint(dst: *mut u8, src: *const u8, len: usize) -> bool {
    let (d, s) = (dst as usize, src as usize);
    d.wrapping_sub(s) >= len && s.wrapping_sub(d) >= len
}

/// From this size `rep movsb` is as fast or faster (Zen 3, best of seven).
const VECTOR_BELOW: usize = 4096;

fn uses_vector(on: bool, avx: bool, dst: *mut u8, src: *const u8, len: usize) -> bool {
    len < VECTOR_BELOW && on && avx && disjoint(dst, src, len)
}

#[cfg(target_arch = "x86_64")]
#[inline]
unsafe fn copy_in_place(dst: *mut u8, src: *const u8, len: usize) -> u32 {
    unsafe { copy_with(fast_now(), dst, src, len) }
}

#[cfg(target_arch = "x86_64")]
#[inline]
unsafe fn copy_with(fast: bool, dst: *mut u8, src: *const u8, len: usize) -> u32 {
    unsafe {
        if uses_vector(fast, std::arch::is_x86_feature_detected!("avx"), dst, src, len) {
            larp_read_in_place_v(dst, src, len)
        } else {
            larp_read_in_place(dst, src, len)
        }
    }
}

#[cfg(target_arch = "x86_64")]
fn install() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, EXCEPTION_IN_PAGE_ERROR, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn on_fault(info: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched and the
        // faulting thread's context.
        unsafe {
            let r = &*(*info).ExceptionRecord;
            let code = r.ExceptionCode;
            if code != EXCEPTION_ACCESS_VIOLATION as NTSTATUS && code != EXCEPTION_IN_PAGE_ERROR as NTSTATUS {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            let context = &mut *(*info).ContextRecord;
            let at = context.Rip as usize;
            let vector = std::ptr::addr_of!(larp_read_in_place_v_start) as usize
                ..std::ptr::addr_of!(larp_read_in_place_v_end) as usize;
            // Not expected (the source is known readable, the destination
            // is ours): the kernel reads the range, as it would have.
            if at == std::ptr::addr_of!(larp_read_in_place_at) as usize {
                context.Rip = std::ptr::addr_of!(larp_read_in_place_fault) as u64;
            } else if vector.contains(&at) {
                context.Rip = std::ptr::addr_of!(larp_read_in_place_v_fault) as u64;
            } else {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            EXCEPTION_CONTINUE_EXECUTION
        }
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: the handler reads the exception and moves only a thread that
    // faulted on our copy instruction to that routine's failure return.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(on_fault));
    });
}

/// Since the last frame-rate line, reads of title memory that went through
/// the kernel, by why, as (reads, bytes): 0 into title memory (a title
/// buffer copy), 1 unused, 2 the runtime was changing the
/// range's mapping, 3 the guards' lock was held, 4 view memory the guards
/// know but do not hold read-only now, 5 memory the guards do not keep.
pub(crate) static NOT_IN_PLACE: [[std::sync::atomic::AtomicU64; 2]; 6] =
    [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; 6];

/// Counts a read the kernel does, `why` as in [`NOT_IN_PLACE`].
pub(crate) fn not_in_place(why: usize, len: usize) {
    NOT_IN_PLACE[why][0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    NOT_IN_PLACE[why][1].fetch_add(len as u64, std::sync::atomic::Ordering::Relaxed);
}

/// How a copy or fill step's first read of title memory went
/// ([`step`]); the index of a row of [`STEPS`].
pub(crate) mod how {
    /// In place: views the runtime mapped show every byte ([`super::read`]).
    pub(crate) const VIEWS: u8 = 0;
    /// In place by the guards' rule (blocks read-only by our hand).
    pub(crate) const GUARDS: u8 = 1;
    /// Done on the card (`host::copy_late`, `host::fill_late`): no
    /// read on the CPU.
    #[cfg(feature = "diagnostics")]
    pub(crate) const CARD: u8 = 2;
    /// Through the kernel: the destination is title memory (a title buffer
    /// copy on the CPU), which is only written through it.
    pub(crate) const TITLE_DST: u8 = 3;
    /// Through the kernel: views do not show every byte and the guards'
    /// rule says no.
    pub(crate) const NOT_SHOWN: u8 = 4;
    /// Through the kernel: the runtime was changing the range's mapping.
    pub(crate) const CHANGING: u8 = 5;
    /// Through the kernel: the copy in place faulted (expected never).
    pub(crate) const FAULTED: u8 = 6;
    /// In place: the source lies whole in a heap of the title's committed
    /// at its reservation, for the run ([`super::read`]).
    pub(crate) const HEAPS: u8 = 7;
    /// No read of title memory (nothing to copy, or a diagnostics copy
    /// mode).
    pub(crate) const NONE: u8 = 8;
    #[cfg(feature = "diagnostics")]
    pub(crate) const N: usize = 9;
}

/// Outside a step.
const NOT_STEP: u8 = u8::MAX;

thread_local! {
    /// In a copy or fill step: [`how::NONE`] until its first read says how
    /// it went; [`NOT_STEP`] outside one.
    static STEP: std::cell::Cell<u8> = const { std::cell::Cell::new(NOT_STEP) };
}

/// While it lives, reads of title memory on this thread are a copy or
/// fill step's ([`step`]).
pub(crate) struct Step(());

impl Step {
    /// How the step's first read went ([`how`]).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn how(&self) -> u8 {
        STEP.with(|s| s.get())
    }
}

impl Drop for Step {
    fn drop(&mut self) {
        STEP.with(|s| s.set(NOT_STEP));
    }
}

/// Reads of title memory on this thread are a copy or fill step's until
/// what it returns is dropped.
pub(crate) fn step() -> Step {
    STEP.with(|s| s.set(how::NONE));
    Step(())
}

/// Notes how a read went, if it is a step's first.
pub(crate) fn step_read(how: u8) {
    STEP.with(|s| {
        if s.get() == how::NONE {
            s.set(how);
        }
    });
}

/// Diagnostics: copy and fill steps since the last line, by producer
/// (`crate::host::StepFrom`) and [`how`] their first read went, as
/// (steps, bytes).
#[cfg(feature = "diagnostics")]
static STEPS: [[[std::sync::atomic::AtomicU64; 2]; how::N]; crate::host::StepFrom::N] =
    [const { [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; how::N] }; crate::host::StepFrom::N];

/// Diagnostics: counts a step of `from` of `len` bytes that went `how`.
#[cfg(feature = "diagnostics")]
pub(crate) fn count_step(from: crate::host::StepFrom, how: u8, len: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    let row = &STEPS[from as usize][usize::from(how).min(how::N - 1)];
    row[0].fetch_add(1, Relaxed);
    row[1].fetch_add(len as u64, Relaxed);
}

/// Diagnostics: the steps' lines, one per producer that made steps, per
/// frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn steps_line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    for from in crate::host::StepFrom::ALL {
        let r: Vec<[f64; 2]> = STEPS[from as usize]
            .iter()
            .map(|r| [r[0].swap(0, Relaxed) as f64 / frames, r[1].swap(0, Relaxed) as f64 / 1e6 / frames])
            .collect();
        let (steps, mb) = r.iter().fold((0.0, 0.0), |(n, b), r| (n + r[0], b + r[1]));
        if steps == 0.0 {
            continue;
        }
        let kernel: f64 = [how::TITLE_DST, how::NOT_SHOWN, how::CHANGING, how::FAULTED]
            .iter()
            .map(|&h| r[usize::from(h)][0])
            .sum();
        let f = |h: u8| {
            let r = r[usize::from(h)];
            format!("{:.0} ({:.2} MB)", r[0], r[1])
        };
        tracing::debug!(
            "  copy and fill steps per frame, {}: {steps:.0} steps, {mb:.2} MB; in place by the runtime's views {}, \
             by the guards' rule {}, in a heap committed at its reservation {}; on the card {}; through the kernel {kernel:.0}: the destination title memory {}, \
             views not showing every byte {}, the runtime changing the mapping {}, the copy in place faulted {}; \
             no read {}",
            from.name(),
            f(how::VIEWS),
            f(how::GUARDS),
            f(how::HEAPS),
            f(how::CARD),
            f(how::TITLE_DST),
            f(how::NOT_SHOWN),
            f(how::CHANGING),
            f(how::FAULTED),
            f(how::NONE),
        );
    }
}

/// Copies `len` bytes of title memory at `src` to `dst` with the routine's
/// one instruction and nothing asked first: for a source the caller knows
/// committed (the fed heap's memory, `crate::heapfeed`, shown whole by the
/// runtime's views when its card buffer was made, and reserved for the
/// run), or for one that may be gone, where a failed read is the answer
/// (a piece's system copy in the streaming allocator's arena, read by the
/// rectangle expansion at submission: `crate::draw`). False if a page
/// faulted (the vectored handler's backstop; part of `dst` may be
/// written): the caller then reads through the kernel or gives up. `dst`
/// is mapped writable memory of ours of `len` bytes.
pub(crate) fn copy_known(src: *const u8, dst: *mut u8, len: usize) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        install();
        // SAFETY: `dst` is the caller's mapped writable memory of `len`
        // bytes; a fault reading the source goes to the failure return.
        unsafe { copy_in_place(dst, src, len) == 0 }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (src, dst, len);
        false
    }
}

/// Copies `len` bytes of title memory at `src` to `dst` in place; false if
/// it did not (the source is not known readable, the runtime is changing
/// the range's mapping, or reads in place are off): the caller then reads
/// through the kernel. `dst` is mapped writable memory of ours of `len`
/// bytes.
///
/// A source that views the runtime mapped show whole is read in place,
/// whoever reads it. The guards' rule
/// ([`crate::watch::read_only_why`]) knows readable only what they made
/// read-only themselves; memory nothing guards would go to the kernel. A
/// view the runtime mapped and told of (`crate::titleviews::title_memory_view`) is
/// committed (`xmem` commits a reserved section's pages before it tells;
/// under Wine the section is committed whole) and read-write, or read-only
/// by the guards' hand; it stays so until the runtime changes the mapping,
/// which it does only under [`crate::watch::title_memory_remapping`] and
/// after taking the view out of the table
/// ([`crate::watch::title_memory_remapped`]). The read holds
/// [`crate::watch::title_memory_reading_now`] across the question and the
/// copy, so a view found there stays mapped until the bytes are read.
///
/// What it assumes, as the guards do: the title changes view memory's
/// mapping and protection only through the runtime. If not, the copy
/// faults, the vectored handler sends it to the failure return, and the
/// kernel reads the range (counted as "the copy faulted").
pub(crate) fn read(src: *const u8, dst: *mut u8, len: usize) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        install();
        // A heap the title committed at its reservation: no view of the
        // runtime's, so nothing there is remapped or guarded and neither is
        // asked.
        if crate::regions::in_committed_heap(src as usize, len) {
            // SAFETY: `dst` is the caller's mapped writable memory of `len`
            // bytes; the source is committed readable memory of the
            // title's for the run (a fault goes to the failure return).
            let done = crate::vmcalls::timed(
                || unsafe { copy_in_place(dst, src, len) } == 0,
                |_| crate::vmcalls::Vm::ReadInPlace,
            );
            step_read(if done { how::HEAPS } else { how::FAULTED });
            return done;
        }
        // While the runtime cannot change what the range shows; if it is
        // changing it now, the kernel reads it (and waits for it there).
        let Some(_held) = crate::watch::title_memory_reading_now(src as usize, len) else {
            not_in_place(2, len);
            step_read(how::CHANGING);
            return false;
        };
        // A source that views the runtime mapped show whole, asked while
        // the mapping holds still: a step's or any other reader's.
        let shown = crate::titleviews::shown(src as usize, len);
        let taken = if shown {
            how::VIEWS
        } else {
            // Known readable, asked while the mapping holds still.
            let why = crate::watch::read_only_why(src as usize, len);
            if why != 0 {
                not_in_place(2 + usize::from(why), len);
                step_read(how::NOT_SHOWN);
                return false;
            }
            how::GUARDS
        };
        // SAFETY: `dst` is the caller's mapped writable memory of `len`
        // bytes; the source's pages are committed and read-only by our
        // hand, or shown by views the runtime mapped committed, and stay
        // committed while `_held` is held.
        let done = crate::vmcalls::timed(
            || unsafe { copy_in_place(dst, src, len) } == 0,
            |_| crate::vmcalls::Vm::ReadInPlace,
        );
        step_read(if done { taken } else { how::FAULTED });
        done
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (src, dst, len);
        false
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect,
    };

    std::arch::global_asm!(
        ".section .text,\"xr\"",
        ".p2align 4",
        ".globl w6_abi_probe",
        ".def w6_abi_probe; .scl 2; .type 32; .endef",
        ".seh_proc w6_abi_probe",
        "w6_abi_probe:",
        "push rbx",
        ".seh_pushreg rbx",
        "push rbp",
        ".seh_pushreg rbp",
        "push rdi",
        ".seh_pushreg rdi",
        "push rsi",
        ".seh_pushreg rsi",
        "push r12",
        ".seh_pushreg r12",
        "push r13",
        ".seh_pushreg r13",
        "push r14",
        ".seh_pushreg r14",
        "push r15",
        ".seh_pushreg r15",
        "sub rsp, 232",
        ".seh_stackalloc 232",
        "movaps xmmword ptr [rsp + 48], xmm6",
        ".seh_savexmm xmm6, 48",
        "movaps xmmword ptr [rsp + 64], xmm7",
        ".seh_savexmm xmm7, 64",
        "movaps xmmword ptr [rsp + 80], xmm8",
        ".seh_savexmm xmm8, 80",
        "movaps xmmword ptr [rsp + 96], xmm9",
        ".seh_savexmm xmm9, 96",
        "movaps xmmword ptr [rsp + 112], xmm10",
        ".seh_savexmm xmm10, 112",
        "movaps xmmword ptr [rsp + 128], xmm11",
        ".seh_savexmm xmm11, 128",
        "movaps xmmword ptr [rsp + 144], xmm12",
        ".seh_savexmm xmm12, 144",
        "movaps xmmword ptr [rsp + 160], xmm13",
        ".seh_savexmm xmm13, 160",
        "movaps xmmword ptr [rsp + 176], xmm14",
        ".seh_savexmm xmm14, 176",
        "movaps xmmword ptr [rsp + 192], xmm15",
        ".seh_savexmm xmm15, 192",
        ".seh_endprologue",
        "mov qword ptr [rsp + 216], rsp",
        "mov rbx, 0x5a00000101010101",
        "mov rbp, 0x5a00000202020202",
        "mov rdi, 0x5a00000303030303",
        "mov rsi, 0x5a00000404040404",
        "mov r12, 0x5a00000505050505",
        "mov r13, 0x5a00000606060606",
        "mov r14, 0x5a00000707070707",
        "mov r15, 0x5a00000808080808",
        "mov r10, 0x3c00000202020202",
        "movq xmm6, r10",
        "mov r10, 0xc300000202020203",
        "pinsrq xmm6, r10, 1",
        "mov r10, 0x3c00000404040404",
        "movq xmm7, r10",
        "mov r10, 0xc300000404040405",
        "pinsrq xmm7, r10, 1",
        "mov r10, 0x3c00000606060606",
        "movq xmm8, r10",
        "mov r10, 0xc300000606060607",
        "pinsrq xmm8, r10, 1",
        "mov r10, 0x3c00000808080808",
        "movq xmm9, r10",
        "mov r10, 0xc300000808080809",
        "pinsrq xmm9, r10, 1",
        "mov r10, 0x3c00000a0a0a0a0a",
        "movq xmm10, r10",
        "mov r10, 0xc300000a0a0a0a0b",
        "pinsrq xmm10, r10, 1",
        "mov r10, 0x3c00000c0c0c0c0c",
        "movq xmm11, r10",
        "mov r10, 0xc300000c0c0c0c0d",
        "pinsrq xmm11, r10, 1",
        "mov r10, 0x3c00000e0e0e0e0e",
        "movq xmm12, r10",
        "mov r10, 0xc300000e0e0e0e0f",
        "pinsrq xmm12, r10, 1",
        "mov r10, 0x3c00001010101010",
        "movq xmm13, r10",
        "mov r10, 0xc300001010101011",
        "pinsrq xmm13, r10, 1",
        "mov r10, 0x3c00001212121212",
        "movq xmm14, r10",
        "mov r10, 0xc300001212121213",
        "pinsrq xmm14, r10, 1",
        "mov r10, 0x3c00001414141414",
        "movq xmm15, r10",
        "mov r10, 0xc300001414141415",
        "pinsrq xmm15, r10, 1",
        "call r9",
        "mov r10d, eax",
        "xor r11d, r11d",
        "mov rax, 0x5a00000101010101",
        "cmp rbx, rax",
        "je 2f",
        "bts r11, 0",
        "2:",
        "mov rax, 0x5a00000202020202",
        "cmp rbp, rax",
        "je 2f",
        "bts r11, 1",
        "2:",
        "mov rax, 0x5a00000303030303",
        "cmp rdi, rax",
        "je 2f",
        "bts r11, 2",
        "2:",
        "mov rax, 0x5a00000404040404",
        "cmp rsi, rax",
        "je 2f",
        "bts r11, 3",
        "2:",
        "mov rax, 0x5a00000505050505",
        "cmp r12, rax",
        "je 2f",
        "bts r11, 4",
        "2:",
        "mov rax, 0x5a00000606060606",
        "cmp r13, rax",
        "je 2f",
        "bts r11, 5",
        "2:",
        "mov rax, 0x5a00000707070707",
        "cmp r14, rax",
        "je 2f",
        "bts r11, 6",
        "2:",
        "mov rax, 0x5a00000808080808",
        "cmp r15, rax",
        "je 2f",
        "bts r11, 7",
        "2:",
        "pextrq rax, xmm6, 0",
        "mov rcx, 0x3c00000202020202",
        "cmp rax, rcx",
        "je 2f",
        "bts r11, 8",
        "2:",
        "pextrq rax, xmm6, 1",
        "mov rcx, 0xc300000202020203",
        "cmp rax, rcx",
        "je 2f",
        "bts r11, 9",
        "2:",
        "pextrq rax, xmm7, 0",
        "mov rcx, 0x3c00000404040404",
        "cmp rax, rcx",
        "je 2f",
        "bts r11, 10",
        "2:",
        "pextrq rax, xmm7, 1",
        "mov rcx, 0xc300000404040405",
        "cmp rax, rcx",
        "je 2f",
        "bts r11, 11",
        "2:",
        "pextrq rax, xmm8, 0",
        "mov rcx, 0x3c00000606060606",
        "cmp rax, rcx",
        "je 2f",
        "bts r11, 12",
        "2:",
        "pextrq rax, xmm8, 1",
        "mov rcx, 0xc300000606060607",
        "cmp rax, rcx",
        "je 2f",
        "bts r11, 13",
        "2:",
        "pextrq rax, xmm9, 0",
        "mov rcx, 0x3c00000808080808",
        "cmp rax, rcx",
        "je 2f",
        "bts r11, 14",
        "2:",
        "pextrq rax, xmm9, 1",
        "mov rcx, 0xc300000808080809",
        "cmp rax, rcx",
        "je 2f",
        "bts r11, 15",
        "2:",
        "pextrq rax, xmm10, 0",
        "mov rcx, 0x3c00000a0a0a0a0a",
        "cmp rax, rcx",
        "je 2f",
        "bts r11, 16",
        "2:",
        "pextrq rax, xmm10, 1",
        "mov rcx, 0xc300000a0a0a0a0b",
        "cmp rax, rcx",
        "je 2f",
        "bts r11, 17",
        "2:",
        "pextrq rax, xmm11, 0",
        "mov rcx, 0x3c00000c0c0c0c0c",
        "cmp rax, rcx",
        "je 2f",
        "bts r11, 18",
        "2:",
        "pextrq rax, xmm11, 1",
        "mov rcx, 0xc300000c0c0c0c0d",
        "cmp rax, rcx",
        "je 2f",
        "bts r11, 19",
        "2:",
        "pextrq rax, xmm12, 0",
        "mov rcx, 0x3c00000e0e0e0e0e",
        "cmp rax, rcx",
        "je 2f",
        "bts r11, 20",
        "2:",
        "pextrq rax, xmm12, 1",
        "mov rcx, 0xc300000e0e0e0e0f",
        "cmp rax, rcx",
        "je 2f",
        "bts r11, 21",
        "2:",
        "pextrq rax, xmm13, 0",
        "mov rcx, 0x3c00001010101010",
        "cmp rax, rcx",
        "je 2f",
        "bts r11, 22",
        "2:",
        "pextrq rax, xmm13, 1",
        "mov rcx, 0xc300001010101011",
        "cmp rax, rcx",
        "je 2f",
        "bts r11, 23",
        "2:",
        "pextrq rax, xmm14, 0",
        "mov rcx, 0x3c00001212121212",
        "cmp rax, rcx",
        "je 2f",
        "bts r11, 24",
        "2:",
        "pextrq rax, xmm14, 1",
        "mov rcx, 0xc300001212121213",
        "cmp rax, rcx",
        "je 2f",
        "bts r11, 25",
        "2:",
        "pextrq rax, xmm15, 0",
        "mov rcx, 0x3c00001414141414",
        "cmp rax, rcx",
        "je 2f",
        "bts r11, 26",
        "2:",
        "pextrq rax, xmm15, 1",
        "mov rcx, 0xc300001414141415",
        "cmp rax, rcx",
        "je 2f",
        "bts r11, 27",
        "2:",
        "cmp qword ptr [rsp + 216], rsp",
        "je 2f",
        "bts r11, 28",
        "2:",
        "shl r10, 32",
        "lea rax, [r11 + r10]",
        "movaps xmm6, xmmword ptr [rsp + 48]",
        "movaps xmm7, xmmword ptr [rsp + 64]",
        "movaps xmm8, xmmword ptr [rsp + 80]",
        "movaps xmm9, xmmword ptr [rsp + 96]",
        "movaps xmm10, xmmword ptr [rsp + 112]",
        "movaps xmm11, xmmword ptr [rsp + 128]",
        "movaps xmm12, xmmword ptr [rsp + 144]",
        "movaps xmm13, xmmword ptr [rsp + 160]",
        "movaps xmm14, xmmword ptr [rsp + 176]",
        "movaps xmm15, xmmword ptr [rsp + 192]",
        "add rsp, 232",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop rsi",
        "pop rdi",
        "pop rbp",
        "pop rbx",
        "ret",
        ".seh_endproc",
        ".p2align 4",
        ".globl w6_abi_clobbers",
        ".def w6_abi_clobbers; .scl 2; .type 32; .endef",
        "w6_abi_clobbers:",
        "xor ebx, ebx",
        "pxor xmm7, xmm7",
        "mov eax, 7",
        "ret",
    );

    unsafe extern "C" {
        fn w6_abi_probe(dst: *mut u8, src: *const u8, len: usize, f: unsafe extern "C" fn(*mut u8, *const u8, usize) -> u32) -> u64;
        fn w6_abi_clobbers(dst: *mut u8, src: *const u8, len: usize) -> u32;
    }

    type Copy = unsafe extern "C" fn(*mut u8, *const u8, usize) -> u32;
    const ROUTINES: [(&str, Copy); 2] = [("rep movsb", larp_read_in_place), ("vector", larp_read_in_place_v)];
    const LENGTHS: [usize; 13] = [0, 1, 7, 15, 31, 32, 63, 64, 65, 128, 255, 4096, 16384];
    const PAGE: usize = 4096;

    fn pattern(n: usize, seed: u8) -> Vec<u8> {
        (0..n).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed) ^ (i >> 8) as u8).collect()
    }

    #[test]
    fn every_length_and_alignment_copies_exactly_its_bytes() {
        install();
        const PAD: usize = 64;
        let mut lengths: Vec<usize> = (0..=300).collect();
        lengths.extend(LENGTHS);
        for (name, routine) in ROUTINES {
            for &len in &lengths {
                for src_align in 0..32 {
                    for dst_align in [0, 1, 7, 8, 15, 16, 31] {
                        let src = pattern(len + src_align + PAD, 3);
                        let mut dst = vec![0xEEu8; len + dst_align + 2 * PAD];
                        let mut expected = dst.clone();
                        expected[PAD + dst_align..PAD + dst_align + len]
                            .copy_from_slice(&src[src_align..src_align + len]);
                        let r = unsafe { routine(dst.as_mut_ptr().add(PAD + dst_align), src.as_ptr().add(src_align), len) };
                        assert_eq!(r, 0, "{name} len {len} src+{src_align} dst+{dst_align}");
                        assert!(dst == expected, "{name} len {len} src+{src_align} dst+{dst_align}");
                    }
                }
            }
        }
    }

    struct Fence(*mut u8);

    impl Fence {
        fn new() -> Self {
            unsafe {
                let base = VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE).cast::<u8>();
                assert!(!base.is_null());
                let mut old = 0;
                assert_ne!(VirtualProtect(base.add(PAGE).cast(), PAGE, PAGE_NOACCESS, &mut old), 0);
                let bytes = pattern(PAGE, 9);
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), base, PAGE);
                Fence(base)
            }
        }

        fn end(&self) -> *const u8 {
            unsafe { self.0.add(PAGE) }
        }
    }

    impl Drop for Fence {
        fn drop(&mut self) {
            unsafe { VirtualFree(self.0.cast(), 0, MEM_RELEASE) };
        }
    }

    #[test]
    fn a_source_ending_at_an_unreadable_page_is_read_and_one_past_it_faults() {
        install();
        let fence = Fence::new();
        for (name, routine) in ROUTINES {
            for len in LENGTHS.into_iter().filter(|&n| n <= PAGE) {
                let mut dst = vec![0u8; len + 1];
                let r = unsafe { routine(dst.as_mut_ptr(), fence.end().sub(len), len) };
                assert_eq!(r, 0, "{name}: {len} bytes up to the unreadable page");
                let want = unsafe { std::slice::from_raw_parts(fence.end().sub(len), len) };
                assert_eq!(&dst[..len], want, "{name}: {len} bytes");
                if len == 0 {
                    continue;
                }
                let r = unsafe { routine(dst.as_mut_ptr(), fence.end().sub(len - 1), len) };
                assert_eq!(r, 1, "{name}: {len} bytes over the unreadable page");
            }
        }
    }

    const PRESERVED: u64 = (1 << 29) - 1;

    #[test]
    fn the_routines_keep_every_register_the_caller_owns() {
        install();
        let fence = Fence::new();
        let source = pattern(PAGE, 5);
        for (name, routine) in ROUTINES {
            for len in LENGTHS.into_iter().filter(|&n| n <= PAGE) {
                let mut dst = vec![0u8; len + 1];
                let done = unsafe { w6_abi_probe(dst.as_mut_ptr(), source.as_ptr(), len, routine) };
                assert_eq!(done, 0, "{name} {len}: clobbered {:#x}", done & PRESERVED);
                if len > 0 {
                    let faulted = unsafe { w6_abi_probe(dst.as_mut_ptr(), fence.end().sub(len - 1), len, routine) };
                    assert_eq!(faulted, 1 << 32, "{name} {len} faulting: clobbered {:#x}", faulted & PRESERVED);
                }
            }
        }
    }

    #[test]
    fn the_register_probe_sees_a_clobber() {
        let mut dst = [0u8; 1];
        let src = [0u8; 1];
        let r = unsafe { w6_abi_probe(dst.as_mut_ptr(), src.as_ptr(), 1, w6_abi_clobbers) };
        assert_eq!(r, (7 << 32) | (1 << 0) | (1 << (8 + 2)) | (1 << (8 + 3)));
    }

    #[test]
    fn the_vector_copy_is_taken_only_when_on_small_and_disjoint() {
        let (a, b) = (0x10_000 as *mut u8, 0x20_000 as *const u8);
        assert!(uses_vector(true, true, a, b, 0));
        assert!(uses_vector(true, true, a, b, VECTOR_BELOW - 1));
        assert!(!uses_vector(true, true, a, b, VECTOR_BELOW));
        assert!(!uses_vector(false, true, a, b, 64));
        assert!(!uses_vector(true, false, a, b, 64));
        assert!(!uses_vector(true, true, a, a.wrapping_add(8), 64));
    }

    #[test]
    fn overlapping_ranges_are_told_apart() {
        let base = 0x1000 as *mut u8;
        assert!(disjoint(base, base.wrapping_add(16), 16));
        assert!(disjoint(base.wrapping_add(16), base, 16));
        assert!(!disjoint(base, base.wrapping_add(15), 16));
        assert!(!disjoint(base.wrapping_add(15), base, 16));
        assert!(!disjoint(base, base, 1));
        assert!(disjoint(base, base, 0));
    }

    struct XorShift(u64);

    impl XorShift {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }

    #[test]
    fn the_switched_copy_leaves_every_byte_as_the_rep_movsb_copy_does() {
        install();
        const SPAN: usize = 3 * 4096;
        let mut rng = XorShift(0x9E37_79B9_7F4A_7C15);
        let base = pattern(SPAN, 11);
        let mut cases: Vec<(usize, usize, usize)> = Vec::new();
        for len in [0usize, 1, 3, 4, 8, 15, 16, 31, 32, 33, 63, 64, 65, 127, 128, 129, 255, 256, 4095, 4096] {
            for (d, s) in [(0, 4096), (4096, 0), (100, 4196), (4196, 100), (0, 1), (1, 0), (64, 96), (96, 64), (7, 7)] {
                cases.push((d, s, len));
            }
        }
        for _ in 0..20_000 {
            let len = rng.below(4200);
            let d = rng.below(SPAN - len + 1);
            let s = if rng.below(2) == 0 {
                rng.below(SPAN - len + 1)
            } else {
                let lo = d.saturating_sub(len);
                (lo + rng.below(2 * len + 1)).min(SPAN - len)
            };
            cases.push((d, s, len));
        }
        let (mut overlapping, mut vector) = (0usize, 0usize);
        for &(d, s, len) in &cases {
            let mut want = base.clone();
            let mut got = base.clone();
            let r_want = unsafe { larp_read_in_place(want.as_mut_ptr().add(d), want.as_ptr().add(s), len) };
            let (dst, src) = unsafe { (got.as_mut_ptr().add(d), got.as_ptr().add(s)) };
            vector += usize::from(uses_vector(true, true, dst, src, len));
            overlapping += usize::from(!disjoint(dst, src, len));
            let r_got = unsafe { copy_with(true, dst, src, len) };
            assert_eq!((r_got, r_want), (0, 0), "dst+{d} src+{s} len {len}");
            assert!(got == want, "dst+{d} src+{s} len {len}: the switched copy left other bytes");
        }
        assert!(overlapping > 1_000 && vector > 1_000, "{overlapping} overlapping, {vector} vector cases");
    }

    struct Reserved(*mut u8);

    impl Reserved {
        fn new() -> Self {
            unsafe {
                let base = VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_RESERVE, PAGE_NOACCESS).cast::<u8>();
                assert!(!base.is_null());
                assert!(!VirtualAlloc(base.cast(), PAGE, MEM_COMMIT, PAGE_READWRITE).is_null());
                let bytes = pattern(PAGE, 21);
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), base, PAGE);
                Reserved(base)
            }
        }
    }

    impl Drop for Reserved {
        fn drop(&mut self) {
            unsafe { VirtualFree(self.0.cast(), 0, MEM_RELEASE) };
        }
    }

    #[test]
    fn a_source_running_into_reserved_memory_takes_the_failure_return_on_both_switch_settings() {
        install();
        let reserved = Reserved::new();
        let end = unsafe { reserved.0.add(PAGE) };
        for fast in [false, true] {
            for len in [1usize, 2, 5, 16, 17, 32, 64, 65, 128, 256, 1000, 4095, 4096] {
                let mut dst = vec![0u8; len];
                let r = unsafe { copy_with(fast, dst.as_mut_ptr(), end.sub(len), len) };
                assert_eq!(r, 0, "fast {fast}: {len} bytes ending at the reserved page");
                assert_eq!(&dst[..], unsafe { std::slice::from_raw_parts(end.sub(len), len) });
                for over in [1usize, len.min(31), len] {
                    let src = unsafe { end.sub(len).add(over) };
                    let r = unsafe { copy_with(fast, dst.as_mut_ptr(), src, len) };
                    assert_eq!(r, 1, "fast {fast}: {len} bytes reaching {over} into the reserved page");
                }
                assert!(!copy_known(unsafe { end.sub(len - 1) }, dst.as_mut_ptr(), len));
            }
        }
    }

    #[test]
    fn a_live_window_flips_the_vector_copy_and_vmcall_timing_together() {
        let _serial = crate::live_test::serial();
        install();
        let fence = Fence::new();
        let window = crate::live_test::window;
        let timed_by_env = TIMED_VMCALLS.load(std::sync::atomic::Ordering::Relaxed);
        for (id, on) in [(1u64, false), (2, true), (3, false)] {
            window(id, &format!("{FAST_ID}={}", u8::from(on)));
            assert_eq!(fast_now(), on, "window {id}");
            assert_eq!(timing(), timed_by_env || !on, "window {id}");
            for len in [1usize, 64, 4096] {
                let mut dst = vec![0u8; len];
                assert!(copy_known(unsafe { fence.end().sub(len) }, dst.as_mut_ptr(), len));
                assert_eq!(&dst[..], unsafe { std::slice::from_raw_parts(fence.end().sub(len), len) });
            }
        }
        window(4, "");
    }

    #[test]
    fn copy_known_through_the_switch_copies_or_reports_the_fault() {
        install();
        let fence = Fence::new();
        for len in [1usize, 31, 64, 128, 256, 4096] {
            let mut dst = vec![0u8; len];
            assert!(copy_known(unsafe { fence.end().sub(len) }, dst.as_mut_ptr(), len));
            assert_eq!(&dst[..], unsafe { std::slice::from_raw_parts(fence.end().sub(len), len) });
            assert!(!copy_known(unsafe { fence.end().sub(len - 1) }, dst.as_mut_ptr(), len));
        }
    }

    #[test]
    fn copy_speed_by_size() {
        if std::env::var("W6_BENCH").as_deref() != Ok("1") {
            return;
        }
        let src = pattern(16384 + 64, 1);
        let mut dst = vec![0u8; 16384 + 64];
        for len in [8usize, 24, 48, 64, 128, 256, 512, 1024, 2048, 4096, 8192, 16384] {
            let mut line = format!("w6 copy {len:>5} B:");
            for (name, routine) in ROUTINES {
                let rounds = (64 << 20) / len.max(64);
                let mut best = f64::MAX;
                for _ in 0..7 {
                    let started = std::time::Instant::now();
                    for i in 0..rounds {
                        let skew = (i * 7) & 31;
                        unsafe { routine(dst.as_mut_ptr().add(skew), src.as_ptr().add(skew), len) };
                    }
                    best = best.min(started.elapsed().as_nanos() as f64 / rounds as f64);
                }
                line.push_str(&format!(" {name} {best:.1} ns ({:.1} GB/s)", len as f64 / best));
            }
            println!("{line}");
            std::hint::black_box(&dst);
        }
    }
}
